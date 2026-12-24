//! One agent run: the loop from trigger to end.
//!
//! The loop is deliberately small. It projects the transcript into the model's view, asks the
//! provider, appends the answer, executes the requested tools, appends the results, folds in new
//! chat, and repeats. It ends when the model stops calling tools or asks for the end and nothing
//! in that turn failed, a limit is hit, the deadline passes, the provider fails, or the run is
//! cancelled.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use qbot_context::{
    ChatBatch, ChatLine, Item, Meta, Outcome, Part, RunEnd, Summary, ToolCall, Transcript, Trim,
    project,
};
use qbot_core::{Clock, GroupId, ItemSeq, RunId};
use qbot_llm::{
    Attribution, Conversation, ForcedToolChoice, LlmError, Provider, Purpose, ReasoningEffort,
    Renderer, Request, ToolChoice, Usage, attributed,
};
use qbot_wording::{Text, say};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::env::{
    Archive, ArchiveCursor, OpenedContext, RunLog, RunSummary, Trigger, UsageDetail, UsageEvent,
    UsageSink,
};
use crate::executor::{Executed, RunLimits, execute_turn, refuse_turn};
use crate::tool::{ChatView, Effect, RunState, ToolCx, ToolSet};

/// Shared, immutable collaborators of every run.
pub struct RunDeps {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolSet,
    pub archive: Arc<dyn Archive>,
    pub log: Arc<dyn RunLog>,
    pub sink: Arc<dyn UsageSink>,
    pub renderer: Arc<dyn Renderer>,
    pub clock: Arc<dyn Clock>,
    pub limits: RunLimits,
    /// The reasoning effort of a reply's model calls.
    pub reasoning: ReasoningEffort,
    /// Where image bytes for `Part::Image` keys in the conversation come from (pictures a tool
    /// opened). `None` when nothing can produce images.
    pub media: Option<Arc<dyn qbot_llm::MediaStore>>,
}

impl std::fmt::Debug for RunDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunDeps")
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct RunInput {
    pub run: RunId,
    pub group: GroupId,
    pub trigger: Trigger,
    pub context: OpenedContext,
    pub deadline: Instant,
}

/// What a finished run reports. The transcript is the complete, inspectable record.
#[derive(Debug)]
pub struct RunReport {
    pub run: RunId,
    pub group: GroupId,
    pub end: RunEnd,
    /// The provider error behind `RunEnd::ModelError`.
    pub error: Option<LlmError>,
    pub usage: Usage,
    pub turns: u32,
    pub tool_calls: u32,
    pub sends: u32,
    /// Responses whose calls were not executed because of text outside a tool call.
    pub rejected: u32,
    /// Where the run left the group's raw part starting (an archive ordinal), when the provider
    /// found it too long: later runs start there too.
    pub cut: Option<u64>,
    pub transcript: Transcript,
}

struct Run<'a> {
    deps: &'a RunDeps,
    input: &'a RunInput,
    cancel: &'a CancellationToken,
    transcript: Transcript,
    logged: usize,
    view: ChatView,
    state: RunState,
    cursor: ArchiveCursor,
    usage: Usage,
    turns: u32,
    tool_calls: u32,
    error: Option<LlmError>,
    /// The last calls executed only sent messages, and all of them went out: the reply is there,
    /// and what is left is to end.
    replied: bool,
    /// Responses rejected for text outside a tool call, and whether the last one was.
    rejected: u32,
    just_rejected: bool,
    /// Reasoning was switched off for a forced turn; it stays off for the rest of the run, as
    /// `ForcedToolChoice::WithoutReasoning` requires.
    reasoning_off: bool,
    /// The chat item holding the window's raw part, and how many of its lines are left out.
    raw_item: Option<ItemSeq>,
    trimmed: u32,
}

pub async fn execute(deps: &RunDeps, input: &RunInput, cancel: &CancellationToken) -> RunReport {
    let mut run = Run {
        deps,
        input,
        cancel,
        transcript: Transcript::new(),
        logged: 0,
        view: ChatView::default(),
        state: RunState::default(),
        cursor: input.context.cursor,
        usage: Usage::ZERO,
        turns: 0,
        tool_calls: 0,
        error: None,
        raw_item: None,
        trimmed: 0,
        replied: false,
        rejected: 0,
        just_rejected: false,
        reasoning_off: false,
    };
    let mut end = run.drive().await.unwrap_or_else(|end| end);
    if run.just_rejected && matches!(end, RunEnd::StepLimit | RunEnd::Deadline) {
        tracing::warn!(
            group = input.group.get(),
            run = input.run.get(),
            end = end.as_str(),
            "the run ended right after a response was rejected; a reply may have been lost"
        );
    }
    // The reply was out and only the turn to end the run was missing: the run did its work, so
    // it is recorded as delivered, not as a failure. The failed call itself is logged and
    // accounted where it happened.
    if run.replied && matches!(end, RunEnd::Deadline | RunEnd::ModelError) {
        tracing::info!(
            group = input.group.get(),
            run = input.run.get(),
            end = end.as_str(),
            "the closing turn failed after the reply was sent"
        );
        end = RunEnd::Delivered;
        run.error = None;
    }

    // Whatever happened, leave a well-formed transcript: unresolved calls are interrupted.
    run.transcript.close_interrupted();
    let _ = run.transcript.append(Item::Meta(Meta::RunEnded(end)));
    if run.persist().await.is_err() {
        end = RunEnd::Environment;
    }
    let summary = RunSummary {
        end,
        error: run.error.as_ref().map(LlmError::class),
        usage: run.usage,
        turns: run.turns,
        tool_calls: run.tool_calls,
        sends: run.state.sends(),
    };
    if let Err(error) = deps.log.finish(input.group, input.run, &summary).await {
        end = run.environment("recording the run's end", &error);
    }
    deps.sink.record(UsageEvent {
        group: input.group,
        run: input.run,
        turn: run.turns,
        latency: Duration::ZERO,
        detail: UsageDetail::RunEnded {
            end,
            usage: run.usage,
            turns: run.turns,
            tool_calls: run.tool_calls,
        },
    });
    RunReport {
        run: input.run,
        group: input.group,
        end,
        error: run.error,
        usage: run.usage,
        turns: run.turns,
        tool_calls: run.tool_calls,
        sends: run.state.sends(),
        rejected: run.rejected,
        cut: (run.trimmed > 0).then(|| input.context.raw_ordinal + u64::from(run.trimmed)),
        transcript: run.transcript,
    }
}

impl Run<'_> {
    /// `Ok` is a normal ending; `Err` is an abnormal one. Both are a [`RunEnd`].
    async fn drive(&mut self) -> Result<RunEnd, RunEnd> {
        self.open().await?;
        let specs = self.deps.tools.specs();
        let mut choice = ToolChoice::Auto;
        loop {
            self.turns += 1;
            let calls = self.model_turn(&specs, &choice).await?;
            choice = ToolChoice::Auto;
            // Decided before any call runs: nobody in the group sees text outside a tool call, and
            // it may be the reply itself, which acting on the calls beside it would lose.
            if self.wrote_text() {
                if calls.is_empty() && self.input.context.undelivered_note.is_none() {
                    return Ok(self.spoke());
                }
                self.reject(&calls).await?;
                if self.turns >= self.deps.limits.max_turns {
                    return Ok(RunEnd::StepLimit);
                }
                if calls.is_empty() {
                    choice = ToolChoice::Required;
                } else {
                    self.fold_arrivals().await?;
                }
                continue;
            }
            if calls.is_empty() {
                return Ok(self.spoke());
            }
            let ends_run = self.tool_turn(&calls).await?;
            if ends_run {
                return Ok(self.spoke());
            }
            if self.turns >= self.deps.limits.max_turns {
                return Ok(RunEnd::StepLimit);
            }
            self.fold_arrivals().await?;
        }
    }

    /// Execute none of the response's calls and tell the model why.
    async fn reject(&mut self, calls: &[ToolCall]) -> Result<(), RunEnd> {
        self.rejected += 1;
        self.just_rejected = true;
        tracing::info!(
            group = self.input.group.get(),
            run = self.input.run.get(),
            turn = self.turns,
            calls = calls.len(),
            "a response with text outside a tool call was rejected; none of its calls ran"
        );
        if !calls.is_empty() {
            self.record(refuse_turn(calls, &say(Text::OutcomeTextOutside {})))?;
        } else if let Some(note) = &self.input.context.undelivered_note {
            self.append(Item::Instruction(note.clone()))?;
        }
        self.persist().await
    }

    /// How a run that ends normally is recorded: whether it said anything.
    fn spoke(&self) -> RunEnd {
        if self.state.sends() > 0 {
            RunEnd::Delivered
        } else {
            RunEnd::Completed
        }
    }

    async fn open(&mut self) -> Result<(), RunEnd> {
        let context = &self.input.context;
        for instruction in &context.instructions {
            self.append(Item::Instruction(instruction.clone()))?;
        }
        self.view.absorb(&context.window);
        self.view.know(&context.members);
        // Lines an episode may stand in for get their own chat item, so a summary can later
        // replace exactly them.
        let mut start = 0;
        for recap in &context.recaps {
            if recap.lines.start > start {
                let lines = context.window[start..recap.lines.start].to_vec();
                self.append(Item::Chat(ChatBatch::new(lines)))?;
            }
            let lines = context.window[recap.lines.clone()].to_vec();
            let seq = self.append(Item::Chat(ChatBatch::new(lines)))?;
            self.append(Item::Summary(Summary {
                from: seq,
                to: ItemSeq::new(seq.get() + 1),
                text: recap.text.clone(),
            }))?;
            start = recap.lines.end;
        }
        // The raw part is a chat item of its own, so a provider that finds the request too long
        // can have lines left out at its start.
        let raw = context.raw.clamp(start, context.window.len());
        if raw > start {
            let lines = context.window[start..raw].to_vec();
            self.append(Item::Chat(ChatBatch::new(lines)))?;
        }
        if raw < context.window.len() || context.window.is_empty() {
            let lines = context.window[raw..].to_vec();
            let seq = self.append(Item::Chat(ChatBatch::new(lines)))?;
            self.raw_item = (raw < context.window.len()).then_some(seq);
        }
        if let Some(note) = &context.trigger_note {
            self.append(Item::Instruction(note.clone()))?;
        }
        self.persist().await
    }

    /// Whether the last model turn wrote any text.
    fn wrote_text(&self) -> bool {
        self.transcript
            .items()
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Assistant(turn) => Some(!turn.text().trim().is_empty()),
                _ => None,
            })
            == Some(true)
    }

    async fn model_turn(
        &mut self,
        specs: &[qbot_llm::ToolSpec],
        choice: &ToolChoice,
    ) -> Result<Vec<ToolCall>, RunEnd> {
        let info = self.deps.provider.info();
        // A provider that forces tools only without reasoning gets this one turn without it.
        let mut reasoning = self.deps.reasoning;
        if *choice != ToolChoice::Auto
            && info.capabilities.forced_tool_choice == ForcedToolChoice::WithoutReasoning
        {
            self.reasoning_off = true;
        }
        if self.reasoning_off {
            reasoning = ReasoningEffort::Off;
        }
        let choice = if *choice != ToolChoice::Auto
            && info.capabilities.forced_tool_choice == ForcedToolChoice::Never
        {
            ToolChoice::Auto
        } else {
            choice.clone()
        };
        let answer = loop {
            let view = project(&self.transcript)
                .map_err(|e| self.environment("projecting the transcript", &e))?;
            let conversation = Conversation::lower(&view, &*self.deps.renderer);
            let request = Request {
                conversation: &conversation,
                tools: specs,
                tool_choice: choice.clone(),
                parallel_tool_calls: true,
                reasoning,
                media: self.deps.media.as_deref(),
            };
            // The provider records the call itself (`qbot_llm::meter`), attributed to this turn.
            let call = attributed(self.attribution(), self.deps.provider.respond(request));
            let answer = self.bounded(call).await?;
            if let Err(LlmError::ContextTooLong { limit, requested }) = &answer
                && self.trim(*limit, *requested).await?
            {
                continue;
            }
            break answer;
        };
        let response = match answer {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    group = self.input.group.get(),
                    run = self.input.run.get(),
                    turn = self.turns,
                    %error,
                    "run ended: the model call failed"
                );
                self.error = Some(error);
                return Err(RunEnd::ModelError);
            }
        };
        self.usage += response.usage;

        let calls: Vec<ToolCall> = response.turn.calls().cloned().collect();
        if let Err(error) = self.transcript.append(Item::Assistant(response.turn)) {
            // The provider produced a turn the transcript cannot hold (for example a duplicate
            // call id). That is a contract violation by the provider, not by us.
            tracing::warn!(
                group = self.input.group.get(),
                run = self.input.run.get(),
                %error,
                "run ended: the model's turn breaks the transcript"
            );
            self.error = Some(LlmError::Protocol(error.to_string()));
            return Err(RunEnd::ModelError);
        }
        self.persist().await?;
        Ok(calls)
    }

    /// Execute the turn's calls. Returns whether the run ends: a call asked for it and no other
    /// call of the turn failed or was refused, so the model never misses an error.
    async fn tool_turn(&mut self, calls: &[ToolCall]) -> Result<bool, RunEnd> {
        self.just_rejected = false;
        self.replied = false;
        let cx = ToolCx {
            group: self.input.group,
            run: self.input.run,
            trigger: &self.input.trigger,
            view: &self.view,
            state: &self.state,
            clock: &*self.deps.clock,
            renderer: &*self.deps.renderer,
        };
        let mut executed = {
            // Tools that reach a provider (recall, web search) are this turn's calls too.
            let fut = attributed(
                self.attribution(),
                execute_turn(&self.deps.tools, calls, &cx),
            );
            // Cancellation or the deadline drops the futures; the calls stay pending and are
            // closed as interrupted when the run ends.
            let deadline = self.input.deadline;
            let cancel = self.cancel;
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(RunEnd::Cancelled),
                result = tokio::time::timeout_at(deadline, fut) => result.map_err(|_| RunEnd::Deadline)?,
            }
        };
        let ok = |item: &Executed| item.result.outcome == Outcome::Ok;
        let failed: Vec<&str> = executed
            .iter()
            .filter(|item| !ok(item) && item.result.outcome != Outcome::Skipped)
            .map(|item| item.name.as_str())
            .collect();
        let ends_run = failed.is_empty() && executed.iter().any(|item| item.ends_run);
        let end_result = if ends_run {
            say(Text::EndTurnEnded {})
        } else {
            say(Text::EndTurnNotEnded {
                calls: failed.join(", "),
            })
        };
        self.replied = executed
            .iter()
            .all(|item| ok(item) && item.effect == Some(Effect::Send));
        for item in executed.iter_mut().filter(|item| item.ends_run) {
            item.result.content = vec![Part::Text(end_result.clone())];
        }
        self.record(executed)?;
        self.persist().await?;
        Ok(ends_run)
    }

    /// Put the results of a turn's calls into the transcript and account for them.
    fn record(&mut self, executed: Vec<Executed>) -> Result<(), RunEnd> {
        for item in executed {
            self.tool_calls = self.tool_calls.saturating_add(1);
            self.deps.sink.record(UsageEvent {
                group: self.input.group,
                run: self.input.run,
                turn: self.turns,
                latency: item.latency,
                detail: UsageDetail::Tool {
                    name: item.name.clone(),
                    outcome: item.result.outcome,
                },
            });
            self.append(Item::ToolResult(item.result))?;
        }
        Ok(())
    }

    /// Fold group lines archived since the last look into the run, except messages the model
    /// has already been told about through a tool result (such as the echo of its own send).
    async fn fold_arrivals(&mut self) -> Result<(), RunEnd> {
        let arrived = self
            .bounded(self.deps.archive.since(self.input.group, self.cursor))
            .await?
            .map_err(|e| self.environment("reading new chat", &e))?;
        let Some(last) = arrived.last() else {
            return Ok(());
        };
        self.cursor = last.seq;
        let lines: Vec<_> = arrived
            .into_iter()
            .map(|a| a.line)
            .filter(|line| !self.state.is_observed(line.message))
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        self.view.absorb(&lines);
        self.append(Item::Chat(ChatBatch::new(lines)))?;
        self.persist().await
    }

    /// The provider found the request too long: leave out lines at the start of the raw part
    /// so it keeps about half the room it has. With the provider's limit and the request's size,
    /// the raw part keeps half of what fits beside the rest of the request; without them, half of
    /// itself. Halving rather than cutting to just under the limit leaves room to grow: the next
    /// cut, and the full-price re-send of what follows it, can come only after as many new tokens
    /// as were kept. Returns whether anything was left out; nothing is when the raw part is gone
    /// already, and the error then ends the run.
    async fn trim(&mut self, limit: Option<u64>, requested: Option<u64>) -> Result<bool, RunEnd> {
        let Some(item) = self.raw_item else {
            return Ok(false);
        };
        let lines = &self.input.context.window[self.input.context.raw..];
        let trimmed = self.trimmed as usize;
        if trimmed >= lines.len() {
            return Ok(false);
        }
        let sizes: Vec<u64> = lines[trimmed..].iter().map(estimated_tokens).collect();
        let shown: u64 = sizes.iter().sum();
        let keep = match (limit, requested) {
            // What fits beside the rest of the request is limit - (requested - shown).
            (Some(limit), Some(requested)) if requested > limit => {
                (limit + shown).saturating_sub(requested) / 2
            }
            _ => shown / 2,
        }
        .min(shown / 2);
        let mut kept = 0;
        let mut sum = 0;
        for size in sizes.iter().rev() {
            if sum + size > keep {
                break;
            }
            sum += size;
            kept += 1;
        }
        let cut = (lines.len() - kept).max(trimmed + 1);
        let cut = u32::try_from(cut).unwrap_or(u32::MAX);
        tracing::info!(
            group = self.input.group.get(),
            run = self.input.run.get(),
            limit,
            requested,
            left_out = cut,
            kept = lines.len() - cut as usize,
            "the request was too long; earlier raw lines are left out"
        );
        self.append(Item::Trim(Trim { item, lines: cut }))?;
        self.trimmed = cut;
        self.persist().await?;
        Ok(true)
    }

    fn append(&mut self, item: Item) -> Result<ItemSeq, RunEnd> {
        match self.transcript.append(item) {
            Ok(seq) => Ok(seq),
            Err(error) => Err(self.environment("appending to the transcript", &error)),
        }
    }

    async fn persist(&mut self) -> Result<(), RunEnd> {
        while self.logged < self.transcript.len() {
            let seq = ItemSeq::new(
                u32::try_from(self.logged)
                    .map_err(|e| self.environment("numbering the transcript", &e))?,
            );
            let item = &self.transcript.items()[self.logged];
            if let Err(error) = self
                .deps
                .log
                .append(self.input.group, self.input.run, seq, item)
                .await
            {
                return Err(self.environment("recording the transcript", &error));
            }
            self.logged += 1;
        }
        Ok(())
    }

    /// End the run for a failure of its environment (the archive, the run log, an invariant),
    /// saying what failed: the run record keeps only that it was the environment.
    fn environment(&self, doing: &str, error: &dyn std::fmt::Display) -> RunEnd {
        tracing::warn!(
            group = self.input.group.get(),
            run = self.input.run.get(),
            doing,
            %error,
            "run ended: its environment failed"
        );
        RunEnd::Environment
    }

    /// The run's provider calls, attributed to it and its current turn.
    fn attribution(&self) -> Attribution {
        Attribution {
            purpose: Purpose::Reply,
            group: self.input.group,
            run: Some(self.input.run),
            turn: Some(self.turns),
        }
    }

    /// Await `future` unless the run is cancelled or past its deadline.
    async fn bounded<F: Future>(&self, future: F) -> Result<F::Output, RunEnd> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(RunEnd::Cancelled),
            result = tokio::time::timeout_at(self.input.deadline, future) => result.map_err(|_| RunEnd::Deadline),
        }
    }
}

/// About how many tokens a chat line takes: providers' rule of thumb is about 0.6 tokens for a
/// CJK character and 0.3 for any other, and the line's header (`[msg:ID] MM-DD HH:MM member:N:`)
/// adds about 14.
fn estimated_tokens(line: &ChatLine) -> u64 {
    let (mut wide, mut other) = (0u64, 0u64);
    for c in line.text.chars() {
        if matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}')
        {
            wide += 1;
        } else {
            other += 1;
        }
    }
    (wide * 6 + other * 3) / 10 + 14
}
