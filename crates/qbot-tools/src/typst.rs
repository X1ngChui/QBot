//! `send_typst`: a picture drawn from Typst source the model writes, for what plain text shows
//! badly. The drawing itself is behind [`Typesetter`].

use std::sync::Arc;

use async_trait::async_trait;
use qbot_agent::{Delivery, Drawing, Effect, OutSegment, Tool, ToolCx, ToolError, ToolOutput};
use qbot_wording::{TYPST_REFERENCE, Text, say};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::send::{SendFailure, Sender, failed, problem, quote};

/// One thing wrong with a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// The line of the source, from 1, when the error belongs to one.
    pub line: Option<usize>,
    pub message: String,
    pub hints: Vec<String>,
}

/// Why a source gave no picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum TypesetError {
    #[error("the source does not compile")]
    Source(Vec<Diagnostic>),
    #[error("the source makes {0} pages")]
    Pages(usize),
    #[error("the source sets the page's background")]
    Background,
    #[error("nothing is drawn")]
    Blank,
    /// Sizes in points.
    #[error("{width} x {height} pt is larger than {max_width} x {max_height} pt")]
    TooLarge {
        width: u32,
        height: u32,
        max_width: u32,
        max_height: u32,
    },
    #[error("drawing took longer than {seconds} s")]
    TooSlow { seconds: u64 },
    /// The drawing process died, which running out of its memory looks like.
    #[error("the drawing process died: {0}")]
    Died(String),
    /// Not the source's fault.
    #[error("drawing is unavailable: {0}")]
    Unavailable(String),
}

#[async_trait]
pub trait Typesetter: Send + Sync {
    /// Draw `source` as one PNG. The source is untrusted: whatever it does, this returns, and
    /// harms nothing else.
    async fn draw(&self, source: &str) -> Result<Vec<u8>, TypesetError>;
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SendTypstArgs {
    pub source: String,
    // The message to quote.
    pub reply_to: Option<i64>,
}

#[derive(Clone)]
pub struct SendTypst {
    sender: Sender,
    typesetter: Arc<dyn Typesetter>,
}

impl std::fmt::Debug for SendTypst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendTypst")
            .field("max_sends", &self.sender.max_sends)
            .finish_non_exhaustive()
    }
}

impl SendTypst {
    pub fn new(
        delivery: Arc<dyn Delivery>,
        max_sends: u32,
        typesetter: Arc<dyn Typesetter>,
    ) -> Self {
        Self {
            sender: Sender {
                delivery,
                max_sends,
            },
            typesetter,
        }
    }
}

fn explain(error: TypesetError) -> ToolError {
    let text = match error {
        TypesetError::Unavailable(problem) => {
            // The model can do nothing about it; an operator can.
            tracing::warn!(%problem, "a Typst source could not be drawn");
            return ToolError::Unavailable(say(Text::SendTypstUnavailable {}));
        }
        TypesetError::Source(diagnostics) => say(Text::SendTypstInvalid {
            diagnostics: diagnostics
                .iter()
                .map(diagnostic)
                .collect::<Vec<_>>()
                .join("\n"),
        }),
        TypesetError::Pages(pages) => say(Text::SendTypstPages {
            pages: pages.to_string(),
        }),
        TypesetError::Background => say(Text::SendTypstBackground {}),
        TypesetError::Blank => say(Text::SendTypstBlank {}),
        TypesetError::TooLarge {
            width,
            height,
            max_width,
            max_height,
        } => say(Text::SendTypstTooLarge {
            width: width.to_string(),
            height: height.to_string(),
            max_width: max_width.to_string(),
            max_height: max_height.to_string(),
        }),
        TypesetError::TooSlow { seconds } => say(Text::SendTypstTooSlow {
            seconds: seconds.to_string(),
        }),
        TypesetError::Died(problem) => {
            tracing::warn!(%problem, "the process drawing a Typst source died");
            say(Text::SendTypstDied {})
        }
    };
    ToolError::InvalidArguments(text)
}

fn diagnostic(diagnostic: &Diagnostic) -> String {
    let mut text = match diagnostic.line {
        Some(line) => say(Text::SendTypstLine {
            line: line.to_string(),
            message: diagnostic.message.clone(),
        }),
        None => diagnostic.message.clone(),
    };
    for hint in &diagnostic.hints {
        text.push_str(&say(Text::SendTypstHint { hint: hint.clone() }));
    }
    text
}

#[async_trait]
impl Tool for SendTypst {
    type Args = SendTypstArgs;
    const NAME: &'static str = "send_typst";

    fn description(&self) -> String {
        say(Text::SendTypstDescription {
            max: self.sender.max_sends.to_string(),
        })
    }

    fn parameters(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "source",
                format!(
                    "{}\n\n{TYPST_REFERENCE}",
                    say(Text::SendTypstParamSource {})
                ),
            ),
            ("reply_to", say(Text::SendTypstParamReplyTo {})),
        ]
    }

    fn effect(&self) -> Effect {
        Effect::Send
    }

    /// Everything that can be wrong with the call is found before anything is sent.
    async fn call(&self, cx: &ToolCx<'_>, args: SendTypstArgs) -> Result<ToolOutput, ToolError> {
        let mut segments = Vec::with_capacity(2);
        if let Some(id) = args.reply_to {
            segments.push(quote(cx, id)?);
        }
        self.sender.check_left(cx, 1)?;
        let png = self.typesetter.draw(&args.source).await.map_err(explain)?;
        segments.push(OutSegment::Drawing(Drawing {
            png,
            source: args.source,
        }));
        match self.sender.send(cx, segments).await {
            // The model has just written the source, so the result does not repeat it.
            Ok(delivered) => Ok(ToolOutput::text(say(Text::SendTypstSent {
                id: delivered.echo.message.get().to_string(),
            }))),
            Err(SendFailure::Limit(error)) => Err(error),
            Err(SendFailure::Delivery(error)) => Err(failed(&error, problem(&error))),
        }
    }
}
