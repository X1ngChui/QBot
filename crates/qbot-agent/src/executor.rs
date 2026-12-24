//! Runs the tool calls of one model turn with deterministic ordering.
//!
//! Reads run concurrently, and one that fails affects nothing else. Writes then run one at a time
//! in call order and stop at the first that does not succeed, or that names no tool: the later ones
//! are skipped. Each call gets its own result, so the model always sees what happened to
//! everything it asked for.

use qbot_wording::{Text, say};
use std::time::Duration;

use futures_util::future::join_all;
use qbot_context::{ErrorKind, Outcome, Part, RefusalReason, ToolCall, ToolResult};
use tokio::time::Instant;

use crate::tool::{Effect, ErasedTool, ToolCx, ToolError, ToolOutput, ToolSet};

/// Bounds on one run. Only `max_turns` is local: it stops a model that never stops calling
/// tools from looping for the whole deadline. Output size, call counts and context size are the
/// provider's and the tools' concern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLimits {
    pub max_turns: u32,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self { max_turns: 20 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Executed {
    pub name: String,
    pub result: ToolResult,
    /// What the tool does; `None` for a tool that does not exist.
    pub effect: Option<Effect>,
    /// The call asked the run to end.
    pub ends_run: bool,
    pub latency: Duration,
}

pub async fn execute_turn(tools: &ToolSet, calls: &[ToolCall], cx: &ToolCx<'_>) -> Vec<Executed> {
    let mut slots: Vec<Option<Executed>> = vec![None; calls.len()];
    let lookup = |call: &ToolCall| tools.get(&call.name).filter(|t| t.effect() == Effect::Read);
    let reads = calls.iter().enumerate().filter_map(|(index, call)| {
        let tool = lookup(call)?;
        Some(async move { (index, run_one(tool.as_ref(), call, cx).await) })
    });
    for (index, executed) in join_all(reads).await {
        slots[index] = Some(executed);
    }
    // The first call here that did not succeed: a later write may have been made for its effect
    // (the text beside a picture), so none of them runs.
    let mut stopped_by: Option<usize> = None;
    for (index, call) in calls.iter().enumerate() {
        if slots[index].is_some() {
            continue;
        }
        let executed = match (tools.get(&call.name), stopped_by) {
            (None, _) => failed(
                call,
                ErrorKind::InvalidArguments,
                say(Text::OutcomeUnknownTool {
                    name: call.name.clone(),
                }),
            ),
            (Some(_), Some(at)) => result(
                call,
                Outcome::Skipped,
                say(Text::OutcomeSkippedAfter {
                    n: (at + 1).to_string(),
                    name: calls[at].name.clone(),
                }),
            ),
            (Some(tool), None) => run_one(tool.as_ref(), call, cx).await,
        };
        if executed.result.outcome != Outcome::Ok {
            stopped_by = stopped_by.or(Some(index));
        }
        slots[index] = Some(executed);
    }
    slots.into_iter().flatten().collect()
}

/// The results of calls that were not executed, each refused with `why`.
pub fn refuse_turn(calls: &[ToolCall], why: &str) -> Vec<Executed> {
    let refused = Outcome::Refused(RefusalReason::NotAllowed);
    calls
        .iter()
        .map(|call| result(call, refused, why.to_owned()))
        .collect()
}

async fn run_one(tool: &dyn ErasedTool, call: &ToolCall, cx: &ToolCx<'_>) -> Executed {
    let started = Instant::now();
    let outcome = tool.call(cx, call.arguments.clone()).await;
    let latency = started.elapsed();
    let mut executed = match outcome {
        Ok(output) => success(call, output),
        Err(ToolError::InvalidArguments(message)) => {
            failed(call, ErrorKind::InvalidArguments, message)
        }
        Err(ToolError::Refused { reason, message }) => {
            result(call, Outcome::Refused(reason), message)
        }
        Err(ToolError::Failed(message)) => failed(call, ErrorKind::Execution, message),
        Err(ToolError::Unavailable(message)) => failed(call, ErrorKind::Unavailable, message),
    };
    executed.latency = latency;
    executed.effect = Some(tool.effect());
    executed
}

fn result(call: &ToolCall, outcome: Outcome, text: String) -> Executed {
    Executed {
        name: call.name.clone(),
        result: ToolResult {
            call_id: call.id.clone(),
            outcome,
            content: vec![Part::Text(text)],
        },
        effect: None,
        ends_run: false,
        latency: Duration::ZERO,
    }
}

fn failed(call: &ToolCall, kind: ErrorKind, text: String) -> Executed {
    result(call, Outcome::Error(kind), text)
}

fn success(call: &ToolCall, output: ToolOutput) -> Executed {
    Executed {
        name: call.name.clone(),
        result: ToolResult {
            call_id: call.id.clone(),
            outcome: Outcome::Ok,
            content: output.content,
        },
        effect: None,
        ends_run: output.ends_run,
        latency: Duration::ZERO,
    }
}
