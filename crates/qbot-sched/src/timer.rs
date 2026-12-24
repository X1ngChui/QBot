//! The timer model: one durable concept for group tasks and background jobs. Either may repeat
//! by a rule: the timer then returns to pending at its next occurrence after each run.

use qbot_agent::Chain;
use qbot_context::RunEnd;
use qbot_core::{GroupId, TimerId, UnixMillis};

use crate::repeat::Repeat;

/// Who created a group task. Recorded for observability; it grants nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Model,
    Owner,
}

/// A group task: wake the agent with fresh context at `due_at`. A repeating task is one timer
/// that returns to pending at its next occurrence after each run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeSpec {
    pub group: GroupId,
    pub intent: String,
    pub chain: Chain,
    pub origin: Origin,
    pub repeat: Option<Repeat>,
    /// The latest occurrence of a repeating task that is over.
    pub last: Option<LastRun>,
}

/// How one occurrence of a repeating task ended. An occurrence the process died during is
/// `Ran(RunEnd::Interrupted)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastRun {
    pub due_at: UnixMillis,
    pub outcome: TimerOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// The whole nightly pipeline, in order: decay, backup, cleanup.
    Nightly,
    /// The memory batch: every group's new lines become episodes, names and memories.
    Extract,
    /// The daily report to the owners.
    Report,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerKind {
    Wake(WakeSpec),
    Job {
        kind: JobKind,
        /// The rule the job comes due by again after each occurrence. Every job has one; rows
        /// of finished one-off jobs from before that have none.
        repeat: Option<Repeat>,
    },
}

/// What happens if the process dies while a timer is claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// A duplicate would be visible to users (a QQ send), so a claim is never replayed; the
    /// timer is marked interrupted instead.
    AtMostOnce,
    /// Safe to run again; the lease expires and the job is retried.
    Idempotent,
}

impl TimerKind {
    pub fn delivery(&self) -> Delivery {
        match self {
            TimerKind::Wake(_) => Delivery::AtMostOnce,
            TimerKind::Job { .. } => Delivery::Idempotent,
        }
    }

    pub fn group(&self) -> Option<GroupId> {
        match self {
            TimerKind::Wake(spec) => Some(spec.group),
            TimerKind::Job { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerOutcome {
    Ran(RunEnd),
    /// The group was muted when the task came due; nothing ran.
    SkippedMuted,
    JobOk,
    JobFailed(String),
}

impl TimerOutcome {
    pub fn is_failure(&self) -> bool {
        match self {
            TimerOutcome::Ran(end) => matches!(
                end,
                RunEnd::Deadline
                    | RunEnd::ModelError
                    | RunEnd::Cancelled
                    | RunEnd::Environment
                    | RunEnd::Interrupted
            ),
            TimerOutcome::JobFailed(_) => true,
            TimerOutcome::SkippedMuted | TimerOutcome::JobOk => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerState {
    Pending,
    /// Running. Jobs also carry the lease deadline after which another worker may take over.
    Claimed {
        lease_until: Option<UnixMillis>,
    },
    Done(TimerOutcome),
    Cancelled,
    /// The process died while the timer was claimed. Terminal for at-most-once timers.
    Interrupted,
}

impl TimerState {
    pub fn is_pending(&self) -> bool {
        matches!(self, TimerState::Pending)
    }

    pub fn is_active(&self) -> bool {
        matches!(self, TimerState::Pending | TimerState::Claimed { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub id: TimerId,
    pub due_at: UnixMillis,
    pub kind: TimerKind,
    pub state: TimerState,
    /// Claims so far (retries of idempotent jobs count).
    pub attempts: u32,
}

impl Timer {
    pub fn wake(&self) -> Option<&WakeSpec> {
        match &self.kind {
            TimerKind::Wake(spec) => Some(spec),
            TimerKind::Job { .. } => None,
        }
    }

    /// The rule a repeating task or job comes due by.
    pub fn repeat(&self) -> Option<&Repeat> {
        match &self.kind {
            TimerKind::Wake(spec) => spec.repeat.as_ref(),
            TimerKind::Job { repeat, .. } => repeat.as_ref(),
        }
    }
}

/// A new group task. `chain: None` starts a new chain rooted at the task itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWake {
    pub group: GroupId,
    pub intent: String,
    pub chain: Option<Chain>,
    pub origin: Origin,
    pub repeat: Option<Repeat>,
}

/// A change to a pending task. `repeat` makes the task repeat by that rule (a rule is replaced,
/// never removed: cancelling ends a repeating task).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WakeEdit {
    pub intent: Option<String>,
    pub due_at: Option<UnixMillis>,
    pub repeat: Option<Repeat>,
}
