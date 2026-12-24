//! `send_messages`, how the model speaks, and what it shares with `send_typst`. One call sends one
//! or more QQ messages, in order, so a reply can come as a few chat bubbles split where the model
//! chooses. The model writes the same markers it reads in the chat; this module turns them into
//! message segments, strictly, and explains any mistake.

use std::sync::Arc;

use async_trait::async_trait;
use qbot_agent::{
    Delivered, Delivery, DeliveryError, Effect, OutSegment, Tool, ToolCx, ToolError, ToolOutput,
};
use qbot_context::RefusalReason;
use qbot_core::{MemberNo, MessageId};
use qbot_wording::{Text, say};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SendArgs {
    // The messages, in order, each in the chat's marker syntax.
    pub messages: Vec<String>,
}

/// Sending as every tool that speaks does it: one count of messages for the run, and one way to
/// report what went wrong.
#[derive(Clone)]
pub(crate) struct Sender {
    pub(crate) delivery: Arc<dyn Delivery>,
    /// Messages one run may send. A product rule against flooding the group.
    pub(crate) max_sends: u32,
}

/// Why one message did not go out, or perhaps did not.
pub(crate) enum SendFailure {
    /// The run may send no more; the message was not tried.
    Limit(ToolError),
    Delivery(DeliveryError),
}

impl Sender {
    /// Refuse a call with more messages than the run may still send, before it sends any.
    pub(crate) fn check_left(&self, cx: &ToolCx<'_>, messages: usize) -> Result<(), ToolError> {
        let left = self.max_sends.saturating_sub(cx.state.sends());
        if messages > left as usize {
            return Err(self.over_limit(left));
        }
        Ok(())
    }

    fn over_limit(&self, left: u32) -> ToolError {
        ToolError::refused(
            RefusalReason::LimitReached,
            say(Text::SendMessagesLimit {
                max: self.max_sends.to_string(),
                left: left.to_string(),
            }),
        )
    }

    /// Send one message and wait for its echo. The count is always the messages that may be in
    /// the group: one that never reached it neither counts against the limit nor makes the run
    /// one that spoke.
    pub(crate) async fn send(
        &self,
        cx: &ToolCx<'_>,
        segments: Vec<OutSegment>,
    ) -> Result<Delivered, SendFailure> {
        if !cx.state.try_claim_send(self.max_sends) {
            return Err(SendFailure::Limit(self.over_limit(0)));
        }
        match self.delivery.send(cx.group, segments).await {
            Ok(delivered) => {
                cx.state.note_observed(delivered.echo.message);
                Ok(delivered)
            }
            Err(error) => {
                if error.not_sent() {
                    cx.state.release_send();
                }
                Err(SendFailure::Delivery(error))
            }
        }
    }
}

/// What the model is told about a message that failed.
pub(crate) fn problem(error: &DeliveryError) -> String {
    match error {
        DeliveryError::Rejected(reason) => say(Text::SendMessagesRejected {
            reason: reason.clone(),
        }),
        DeliveryError::Unavailable(message) => message.clone(),
        DeliveryError::Unconfirmed(_) => say(Text::SendMessagesUnconfirmed {}),
    }
}

/// The tool error for a send that failed, saying `text`.
pub(crate) fn failed(error: &DeliveryError, text: String) -> ToolError {
    match error {
        DeliveryError::Unavailable(_) => ToolError::Unavailable(text),
        DeliveryError::Rejected(_) | DeliveryError::Unconfirmed(_) => ToolError::Failed(text),
    }
}

/// The message `id` as something to quote: only one this run has seen.
pub(crate) fn quote(cx: &ToolCx<'_>, id: i64) -> Result<OutSegment, ToolError> {
    let message = MessageId::new(id).map_err(|_| {
        ToolError::InvalidArguments(say(Text::SendMessagesNotMessageId { id: id.to_string() }))
    })?;
    if !cx.view.has_message(message) && !cx.state.was_shown(message) {
        return Err(refused(say(Text::SendMessagesNoMessage {
            id: id.to_string(),
        })));
    }
    Ok(OutSegment::Reply(message))
}

#[derive(Clone)]
pub struct SendMessages(Sender);

impl std::fmt::Debug for SendMessages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendMessages")
            .field("max_sends", &self.0.max_sends)
            .finish_non_exhaustive()
    }
}

impl SendMessages {
    pub fn new(delivery: Arc<dyn Delivery>, max_sends: u32) -> Self {
        Self(Sender {
            delivery,
            max_sends,
        })
    }
}

fn refused(message: impl Into<String>) -> ToolError {
    ToolError::refused(RefusalReason::NotAllowed, message)
}

/// What a marker the model wrote stands for.
enum Marker {
    At(u32),
    Reply(i64),
    Face(u32),
    Contact(u32),
    Dice,
    Rps,
}

/// The marker in `[inner]`: `None` when it is not one of the send markers (ordinary bracketed
/// text), an error when it names one but is malformed.
fn marker(inner: &str) -> Option<Result<Marker, String>> {
    let (name, value) = match inner.split_once(':') {
        Some((name, value)) => (name, Some(value)),
        None => (inner, None),
    };
    let number = |needs: fn(String) -> Text| {
        value
            .and_then(|v| v.trim().parse::<u64>().ok())
            .ok_or_else(|| say(needs(name.to_owned())))
    };
    let too_large = || {
        say(Text::SendMessagesTooLarge {
            name: name.to_owned(),
        })
    };
    let small = |n: u64| u32::try_from(n).map_err(|_| too_large());
    let member: fn(String) -> Text = |name| Text::SendMessagesNeedsMember { name };
    Some(match (name, value) {
        ("at", Some("all")) => Err(say(Text::SendMessagesAtAll {})),
        ("at", _) => number(member).and_then(small).map(Marker::At),
        ("contact", _) => number(member).and_then(small).map(Marker::Contact),
        // The chat shows a face with its name (`[face:14:smile]`); the name is only a label.
        ("face", Some(value)) => value
            .split(':')
            .next()
            .and_then(|id| id.trim().parse::<u64>().ok())
            .ok_or_else(|| {
                say(Text::SendMessagesNeedsFace {
                    name: name.to_owned(),
                })
            })
            .and_then(small)
            .map(Marker::Face),
        ("face", None) => Err(say(Text::SendMessagesNeedsFace {
            name: name.to_owned(),
        })),
        ("reply", _) => number(|name| Text::SendMessagesNeedsMessage { name })
            .and_then(|n| i64::try_from(n).map_err(|_| too_large()))
            .map(Marker::Reply),
        ("dice", None) => Ok(Marker::Dice),
        ("rps", None) => Ok(Marker::Rps),
        // A game's result is the platform's to decide and only ever comes back in the echo; a
        // marker carrying one would otherwise go out as text that looks like a real result.
        ("dice" | "dice result", _) => Err(say(Text::SendMessagesChosenResult {
            name: "dice".to_owned(),
        })),
        ("rps" | "rps result", _) => Err(say(Text::SendMessagesChosenResult {
            name: "rps".to_owned(),
        })),
        _ => return None,
    })
}

/// A piece of the message the model wrote.
enum Piece {
    Text(String),
    Marker(Marker),
}

/// Split the text into text and markers, in order. Brackets that are not send markers stay text;
/// a malformed send marker is an error saying how to write it.
fn parse(text: &str) -> Result<Vec<Piece>, String> {
    let mut out: Vec<Piece> = Vec::new();
    let push_text = |out: &mut Vec<Piece>, text: &str| match out.last_mut() {
        Some(Piece::Text(t)) => t.push_str(text),
        _ if text.is_empty() => {}
        _ => out.push(Piece::Text(text.to_owned())),
    };
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find(']').map(|c| open + c) else {
            break;
        };
        match marker(&rest[open + 1..close]) {
            Some(found) => {
                push_text(&mut out, &rest[..open]);
                out.push(Piece::Marker(found?));
                rest = &rest[close + 1..];
            }
            None => {
                push_text(&mut out, &rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    push_text(&mut out, rest);
    Ok(out)
}

fn blank(piece: &Piece) -> bool {
    matches!(piece, Piece::Text(t) if t.trim().is_empty())
}

fn lower(cx: &ToolCx<'_>, text: &str) -> Result<Vec<OutSegment>, ToolError> {
    let invalid = ToolError::InvalidArguments;
    let pieces = parse(text).map_err(invalid)?;
    // Whom the run's context names, or a line a tool showed in this run was written by.
    let member = |n: u32| {
        let number = MemberNo::new(n);
        cx.view
            .account_of(number)
            .or_else(|| cx.state.shown_author(number))
            .ok_or_else(|| {
                refused(say(Text::SendMessagesNoMember {
                    member: n.to_string(),
                }))
            })
    };
    let meaningful = pieces.iter().filter(|p| !blank(p)).count();
    if meaningful == 0 {
        return Err(invalid(say(Text::SendMessagesEmpty {})));
    }
    let lone = pieces.iter().any(|p| {
        matches!(
            p,
            Piece::Marker(Marker::Dice | Marker::Rps | Marker::Contact(_))
        )
    });
    if lone && meaningful != 1 {
        return Err(invalid(say(Text::SendMessagesAlone {})));
    }
    let mut out = Vec::with_capacity(pieces.len());
    for (i, piece) in pieces.iter().enumerate() {
        out.push(match piece {
            // Whitespace around a lone special message is not part of it.
            Piece::Text(_) if lone => continue,
            Piece::Text(text) => OutSegment::Text(text.clone()),
            Piece::Marker(Marker::At(n)) => OutSegment::At(member(*n)?),
            Piece::Marker(Marker::Face(id)) => OutSegment::Face(*id),
            Piece::Marker(Marker::Reply(id)) => {
                if !pieces[..i].iter().all(blank) {
                    return Err(invalid(say(Text::SendMessagesReplyFirst {})));
                }
                quote(cx, *id)?
            }
            Piece::Marker(Marker::Dice) => OutSegment::Dice,
            Piece::Marker(Marker::Rps) => OutSegment::Rps,
            // Only members seen in this group's chat: the card can never point outside it.
            Piece::Marker(Marker::Contact(n)) => OutSegment::Contact(member(*n)?),
        });
    }
    Ok(out)
}

/// How sending a batch went wrong after it started: the messages before the failing one were
/// sent, the failing one was not or perhaps was, and the rest were not tried.
fn stopped(error: &DeliveryError, sent: Vec<String>, at: usize, total: usize) -> ToolError {
    let mut lines = sent;
    lines.push(say(Text::SendMessagesFailed {
        n: (at + 1).to_string(),
        problem: problem(error),
    }));
    if at + 1 < total {
        lines.push(say(Text::SendMessagesStopped {
            from: (at + 2).to_string(),
            to: total.to_string(),
        }));
    }
    failed(error, lines.join("\n"))
}

#[async_trait]
impl Tool for SendMessages {
    type Args = SendArgs;
    const NAME: &'static str = "send_messages";

    fn description(&self) -> String {
        say(Text::SendMessagesDescription {
            max: self.0.max_sends.to_string(),
        })
    }

    fn parameters(&self) -> Vec<(&'static str, String)> {
        vec![("messages", say(Text::SendMessagesParamMessages {}))]
    }

    fn effect(&self) -> Effect {
        Effect::Send
    }

    /// Every message is checked before any is sent, so a mistake in one never leaves the group
    /// with half a reply. Then they go out one at a time, each waiting for its echo; the first
    /// that fails stops the batch, and nothing is sent again.
    async fn call(&self, cx: &ToolCx<'_>, args: SendArgs) -> Result<ToolOutput, ToolError> {
        if args.messages.is_empty() {
            return Err(ToolError::InvalidArguments(say(Text::SendMessagesNone {})));
        }
        let mut batch = Vec::with_capacity(args.messages.len());
        for (i, text) in args.messages.iter().enumerate() {
            let item = |problem: String| {
                say(Text::SendMessagesItem {
                    n: (i + 1).to_string(),
                    problem,
                })
            };
            batch.push(lower(cx, text).map_err(|error| match error {
                ToolError::InvalidArguments(m) => ToolError::InvalidArguments(item(m)),
                ToolError::Refused { reason, message } => ToolError::refused(reason, item(message)),
                other => other,
            })?);
        }
        self.0.check_left(cx, batch.len())?;
        let total = batch.len();
        let mut sent = Vec::with_capacity(total);
        for (i, segments) in batch.into_iter().enumerate() {
            match self.0.send(cx, segments).await {
                Ok(delivered) => sent.push(say(Text::SendMessagesSent {
                    id: delivered.echo.message.get().to_string(),
                    text: delivered.echo.text,
                })),
                Err(SendFailure::Limit(error)) => return Err(error),
                Err(SendFailure::Delivery(error)) => return Err(stopped(&error, sent, i, total)),
            }
        }
        Ok(ToolOutput::text(sent.join("\n")))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EndTurnArgs {}

/// Asks the run to end. In a run that sent nothing, that is choosing to stay silent.
#[derive(Debug, Clone, Copy)]
pub struct EndTurn;

#[async_trait]
impl Tool for EndTurn {
    type Args = EndTurnArgs;
    const NAME: &'static str = "end_turn";

    fn description(&self) -> String {
        say(Text::EndTurnDescription {})
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    /// Whether the run ends depends on the turn's other calls, so the run loop writes the result.
    async fn call(&self, _cx: &ToolCx<'_>, _args: EndTurnArgs) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::default().ends_run(true))
    }
}
