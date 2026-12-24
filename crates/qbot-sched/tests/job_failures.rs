#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Jobs that go wrong while they run: a lease extension that fails once, and a job that panics.

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::*;
use qbot_core::{GroupId, TimerId, UnixMillis};
use qbot_sched::{
    JobKind, MemoryTimerStore, NewWake, Origin, Recovery, Repeat, Rule, Scheduler, SchedulerConfig,
    StoreError, TaskLimits, TaskService, Timer, TimerOutcome, TimerState, TimerStore, WakeEdit,
    Zone,
};
use tokio::time::sleep;

/// The memory store, except that the first `fail` lease extensions and the first `fail_finish`
/// recordings of a repeating task's occurrence fail (a database blip).
struct FlakyLease {
    inner: Arc<MemoryTimerStore>,
    fail: AtomicUsize,
    fail_finish: AtomicUsize,
    /// The outcomes recorded for occurrences.
    ended: Mutex<Vec<TimerOutcome>>,
}

fn take(counter: &AtomicUsize) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

#[async_trait]
impl TimerStore for FlakyLease {
    async fn insert_wake(&self, d: UnixMillis, n: NewWake, m: usize) -> Result<Timer, StoreError> {
        self.inner.insert_wake(d, n, m).await
    }
    async fn get(&self, id: TimerId) -> Result<Option<Timer>, StoreError> {
        self.inner.get(id).await
    }
    async fn list_active_wakes(
        &self,
        g: GroupId,
        o: usize,
        l: usize,
    ) -> Result<Vec<Timer>, StoreError> {
        self.inner.list_active_wakes(g, o, l).await
    }
    async fn edit_pending_wake(
        &self,
        g: GroupId,
        id: TimerId,
        e: WakeEdit,
    ) -> Result<Timer, StoreError> {
        self.inner.edit_pending_wake(g, id, e).await
    }
    async fn cancel_wake(&self, g: GroupId, id: TimerId) -> Result<Timer, StoreError> {
        self.inner.cancel_wake(g, id).await
    }
    async fn claim_due_wake(
        &self,
        now: UnixMillis,
        ex: &HashSet<GroupId>,
    ) -> Result<Option<Timer>, StoreError> {
        self.inner.claim_due_wake(now, ex).await
    }
    async fn claim_due_job(
        &self,
        now: UnixMillis,
        lease: Duration,
    ) -> Result<Option<Timer>, StoreError> {
        self.inner.claim_due_job(now, lease).await
    }
    async fn finish(&self, id: TimerId, o: TimerOutcome) -> Result<(), StoreError> {
        self.inner.finish(id, o).await
    }
    async fn finish_occurrence(
        &self,
        id: TimerId,
        occurrence: UnixMillis,
        o: TimerOutcome,
        next: UnixMillis,
    ) -> Result<(), StoreError> {
        if take(&self.fail_finish) {
            return Err(StoreError::Backend("connection reset".into()));
        }
        self.ended.lock().unwrap().push(o.clone());
        self.inner.finish_occurrence(id, occurrence, o, next).await
    }
    async fn retry_job(&self, id: TimerId, at: UnixMillis) -> Result<(), StoreError> {
        self.inner.retry_job(id, at).await
    }
    async fn extend_lease(&self, id: TimerId, until: UnixMillis) -> Result<(), StoreError> {
        if take(&self.fail) {
            return Err(StoreError::Backend("pool timed out".into()));
        }
        self.inner.extend_lease(id, until).await
    }
    async fn schedule_job(&self, k: JobKind, r: &Repeat, f: UnixMillis) -> Result<(), StoreError> {
        self.inner.schedule_job(k, r, f).await
    }
    async fn next_due(&self) -> Result<Option<UnixMillis>, StoreError> {
        self.inner.next_due().await
    }
    async fn recover(&self, now: UnixMillis) -> Result<Recovery, StoreError> {
        self.inner.recover(now).await
    }
}

#[tokio::test(start_paused = true)]
async fn one_failed_lease_extension_does_not_let_a_running_job_start_again() {
    let cfg = SchedulerConfig {
        job_lease: Duration::from_secs(30),
        ..SchedulerConfig::default()
    };
    let r = rig_with(vec![], 4, cfg.clone());
    // A long job: a nightly pass or a backup.
    *r.jobs.hold.lock().unwrap() = Duration::from_secs(300);
    let flaky = Arc::new(FlakyLease {
        inner: r.store.clone(),
        fail: AtomicUsize::new(1),
        fail_finish: AtomicUsize::new(0),
        ended: Mutex::default(),
    });
    daily_job(&*flaky, JobKind::Nightly, UnixMillis::new(START)).await;
    let scheduler = Arc::new(Scheduler::new(
        flaky.clone(),
        r.supervisor.clone(),
        r.clock.clone(),
        r.jobs.clone(),
        cfg,
        Arc::new(tokio::sync::Notify::new()),
    ));
    let handle = tokio::spawn({
        let (scheduler, shutdown) = (scheduler.clone(), r.shutdown.clone());
        async move { scheduler.run(shutdown).await }
    });
    sleep(Duration::from_secs(120)).await;
    let runs = r.jobs.runs.lock().unwrap().len();
    r.shutdown.cancel();
    handle.await.unwrap();
    // The first run is still inside its 300 s hold, yet the job was started again.
    assert_eq!(
        runs, 1,
        "the job was started {runs} times while its first run was still going"
    );
}

#[tokio::test(start_paused = true)]
async fn a_store_failure_while_recording_an_occurrence_does_not_stop_a_repeating_task() {
    let r = rig((0..3).map(|_| done()).collect(), 4);
    let flaky = Arc::new(FlakyLease {
        inner: r.store.clone(),
        fail: AtomicUsize::new(0),
        fail_finish: AtomicUsize::new(2),
        ended: Mutex::default(),
    });
    let wake = Arc::new(tokio::sync::Notify::new());
    let service = TaskService::new(
        flaky.clone(),
        r.clock.clone(),
        TaskLimits::default(),
        wake.clone(),
        Zone::get("UTC").unwrap(),
    );
    let hour = Duration::from_secs(3600);
    let id = service
        .create_repeating(
            group(),
            "post the hourly status",
            Rule::interval(hour).unwrap(),
            None,
            None,
            Origin::Owner,
        )
        .await
        .unwrap()
        .id;
    let scheduler = Arc::new(Scheduler::new(
        flaky.clone(),
        r.supervisor.clone(),
        r.clock.clone(),
        r.jobs.clone(),
        SchedulerConfig::default(),
        wake,
    ));
    let handle = tokio::spawn({
        let (scheduler, shutdown) = (scheduler.clone(), r.shutdown.clone());
        async move { scheduler.run(shutdown).await }
    });
    // The first occurrence runs; recording it fails twice and is tried again.
    sleep(hour + mins(3)).await;
    let timer = r.timer(id).await;
    assert_eq!(
        (timer.state.clone(), timer.due_at),
        (TimerState::Pending, UnixMillis::new(START).plus(2 * hour)),
        "the task is pending at its next occurrence once the store answers"
    );
    assert_eq!(
        timer.wake().unwrap().last.as_ref().map(|l| l.due_at),
        Some(UnixMillis::new(START).plus(hour))
    );
    sleep(hour).await;
    let runs = r.fake.recorded().len();
    r.shutdown.cancel();
    handle.await.unwrap();
    assert_eq!(runs, 2, "the next occurrence ran on schedule");
}

/// A job that panics (a bug on one group's data, say).
struct Panicking(AtomicUsize);

#[async_trait]
impl qbot_sched::JobRunner for Panicking {
    async fn run(&self, _: JobKind) -> Result<(), qbot_sched::JobError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("a bug in the job");
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicking_job_fails_like_an_error_and_is_given_up_on() {
    let cfg = SchedulerConfig {
        job_lease: Duration::from_secs(30),
        ..SchedulerConfig::default()
    };
    let r = rig_with(vec![], 4, cfg.clone());
    let store = Arc::new(FlakyLease {
        inner: r.store.clone(),
        fail: AtomicUsize::new(0),
        fail_finish: AtomicUsize::new(0),
        ended: Mutex::default(),
    });
    let id = daily_job(&*store, JobKind::Extract, UnixMillis::new(START)).await;
    let jobs = Arc::new(Panicking(AtomicUsize::new(0)));
    let scheduler = Arc::new(Scheduler::new(
        store.clone(),
        r.supervisor.clone(),
        r.clock.clone(),
        jobs.clone(),
        cfg,
        Arc::new(tokio::sync::Notify::new()),
    ));
    let handle = tokio::spawn({
        let (scheduler, shutdown) = (scheduler.clone(), r.shutdown.clone());
        async move { scheduler.run(shutdown).await }
    });
    // The backoff before the fifth attempt adds up to well under three hours.
    sleep(Duration::from_secs(3 * 3600)).await;
    let runs = jobs.0.load(Ordering::SeqCst);
    let over = r.waits_for_tomorrow(id).await;
    r.shutdown.cancel();
    handle.await.unwrap();
    assert_eq!(runs, 5, "retried up to the attempt limit, then given up");
    assert!(
        over && matches!(&store.ended.lock().unwrap()[..], [TimerOutcome::JobFailed(why)] if why.contains("panicked")),
        "{:?}",
        store.ended
    );
}
