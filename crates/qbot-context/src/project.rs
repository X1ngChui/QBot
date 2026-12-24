use qbot_core::CallId;
use serde::Serialize;

use crate::chat::ChatBatch;
use crate::error::ProjectError;
use crate::item::{AssistantTurn, Instruction, Item, ToolResult};
use crate::transcript::Transcript;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ViewItem {
    Instruction(Instruction),
    Chat(ChatBatch),
    Summary(String),
    /// How many lines a trim left out before the chat that follows.
    Trimmed(u32),
    Assistant(AssistantTurn),
    ToolResult(ToolResult),
}

/// Exactly what the model is shown, before provider serialization.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct View {
    pub items: Vec<ViewItem>,
}

/// Derive the model's view. Calls are emitted with their results immediately after, in call
/// order, regardless of the order the results were appended in.
pub fn project(transcript: &Transcript) -> Result<View, ProjectError> {
    if !transcript.is_quiescent() {
        return Err(ProjectError::PendingCalls {
            pending: transcript.pending().len(),
        });
    }
    let mut out = Vec::new();
    for (index, item) in transcript.items().iter().enumerate() {
        match item {
            Item::Instruction(instruction) => out.push(ViewItem::Instruction(instruction.clone())),
            Item::Chat(batch) => match transcript.trimmed(index) {
                0 => out.push(ViewItem::Chat(batch.clone())),
                cut => {
                    out.push(ViewItem::Trimmed(cut));
                    let kept = &batch.lines()[cut as usize..];
                    if !kept.is_empty() {
                        out.push(ViewItem::Chat(ChatBatch::new(kept.to_vec())));
                    }
                }
            },
            Item::Assistant(turn) => {
                out.push(ViewItem::Assistant(turn.clone()));
                for call in turn.calls() {
                    out.push(ViewItem::ToolResult(
                        result_for(transcript, &call.id).clone(),
                    ));
                }
            }
            Item::Summary(summary) => out.push(ViewItem::Summary(summary.text.clone())),
            Item::ToolResult(_) | Item::Meta(_) | Item::Trim(_) => {}
        }
    }
    Ok(View { items: out })
}

fn result_for<'a>(transcript: &'a Transcript, id: &CallId) -> &'a ToolResult {
    // A quiescent transcript has a result for every call, so this lookup always succeeds.
    transcript
        .result_seq(id)
        .and_then(|seq| match &transcript.items()[seq.index()] {
            Item::ToolResult(result) => Some(result),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("quiescent transcript has a result for every call"))
}
