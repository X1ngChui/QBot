#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use qbot_agent::sim::{MemorySink, SimWorld, renderer};
use qbot_agent::{
    Archive, ContextSource, Delivery, GroupPolicy, OutSegment, RunDeps, RunLimits, RunLog,
    RunReport, Supervisor, SupervisorConfig, Trigger, TriggerRequest,
};
use qbot_context::{Item, ToolResult};
use qbot_core::{AccountId, GroupId, MessageId, TimerId, UnixMillis};
use qbot_llm::ReasoningEffort;
use qbot_llm::fake::{FakeProvider, FakeReply, Step};
use qbot_llm::search::FakeSearch;
use qbot_sched::{
    JobError, JobKind, JobRunner, MemoryTimerStore, Scheduler, SchedulerConfig, TaskLimits,
    TaskService, Timer, TimerStore, TokioClock, Zone,
};
use qbot_tools::{Diagnostic, TypesetError, Typesetter, WebSearchTool, standard_tools};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub const START: i64 = 1_800_000_000_000; // 2027-01-15T08:00:00Z

/// The bot's time zone in these tests: 2027-01-15T08:00:00Z is 16:00 there.
pub const ZONE: &str = "Asia/Shanghai";

/// A typesetter that draws nothing: the "picture" is the source's bytes, and a source that starts
/// with `#bad` does not compile.
pub struct Sketch;

#[async_trait::async_trait]
impl Typesetter for Sketch {
    async fn draw(&self, source: &str) -> Result<Vec<u8>, TypesetError> {
        if source.starts_with("#bad") {
            return Err(TypesetError::Source(vec![Diagnostic {
                line: Some(1),
                message: "unknown variable: bad".into(),
                hints: vec!["if you meant text, remove the hash".into()],
            }]));
        }
        Ok(source.as_bytes().to_vec())
    }
}

pub fn group() -> GroupId {
    GroupId::new(555).unwrap()
}

pub fn other_group() -> GroupId {
    GroupId::new(777).unwrap()
}

struct NoJobs;

#[async_trait::async_trait]
impl JobRunner for NoJobs {
    async fn run(&self, _: JobKind) -> Result<(), JobError> {
        Ok(())
    }
}

pub struct Rig {
    pub world: Arc<SimWorld>,
    pub fake: Arc<FakeProvider>,
    pub store: Arc<MemoryTimerStore>,
    pub service: TaskService,
    pub supervisor: Supervisor,
    pub scheduler: Arc<Scheduler>,
    pub shutdown: CancellationToken,
}

pub fn rig(script: Vec<Step>) -> Rig {
    build(script, None)
}

/// A rig that also offers `web_search`.
pub fn rig_with_search(script: Vec<Step>, search: Arc<FakeSearch>) -> Rig {
    build(script, Some(search))
}

fn build(script: Vec<Step>, search: Option<Arc<FakeSearch>>) -> Rig {
    let world = SimWorld::new(group());
    let fake = Arc::new(FakeProvider::new(script));
    let clock = Arc::new(TokioClock::new(UnixMillis::new(START)));
    let store = Arc::new(MemoryTimerStore::new());
    let wake = Arc::new(Notify::new());
    let service = TaskService::new(
        store.clone(),
        clock.clone(),
        TaskLimits::default(),
        wake.clone(),
        Zone::get(ZONE).unwrap(),
    );
    let mut tools = standard_tools(
        world.clone() as Arc<dyn Delivery>,
        Arc::new(Sketch),
        world.clone() as Arc<dyn Archive>,
        service.clone(),
        qbot_tools::ToolSettings {
            max_sends_per_run: 4,
            search: qbot_tools::SearchSettings {
                default_limit: 8,
                max_limit: 50,
            },
        },
    )
    .unwrap();
    if let Some(search) = search {
        tools = tools.with(WebSearchTool::new(search)).unwrap();
    }
    let deps = Arc::new(RunDeps {
        provider: fake.clone(),
        tools,
        archive: world.clone() as Arc<dyn Archive>,
        log: world.clone() as Arc<dyn RunLog>,
        sink: MemorySink::new(),
        renderer: renderer(),
        clock: clock.clone(),
        limits: RunLimits::default(),
        reasoning: ReasoningEffort::Low,
        media: None,
    });
    let supervisor = Supervisor::new(
        SupervisorConfig {
            capacity: 8,
            concurrency: 4,
            reply_deadline: Duration::from_secs(3600),
        },
        deps,
        world.clone() as Arc<dyn ContextSource>,
        world.clone() as Arc<dyn GroupPolicy>,
    );
    let scheduler = Arc::new(Scheduler::new(
        store.clone(),
        supervisor.clone(),
        clock,
        Arc::new(NoJobs),
        SchedulerConfig::default(),
        wake,
    ));
    Rig {
        world,
        fake,
        store,
        service,
        supervisor,
        scheduler,
        shutdown: CancellationToken::new(),
    }
}

impl Rig {
    pub fn start(&self) -> tokio::task::JoinHandle<()> {
        let (scheduler, shutdown) = (self.scheduler.clone(), self.shutdown.clone());
        tokio::spawn(async move { scheduler.run(shutdown).await })
    }

    /// Run one addressed trigger to completion.
    pub async fn ask(&self, sender: i64, number: u32, text: &str) -> RunReport {
        let line = self.world.say(sender, number, text);
        let request = TriggerRequest {
            group: group(),
            trigger: Trigger::Addressed {
                message: line.message,
                sender: AccountId::new(sender).unwrap(),
            },
        };
        self.supervisor
            .submit(request)
            .await
            .unwrap()
            .finished()
            .await
            .unwrap()
    }

    pub async fn timer(&self, id: u64) -> Timer {
        self.store.get(TimerId::new(id)).await.unwrap().unwrap()
    }

    /// Tool results of the most recently started run, from the durable run log.
    pub fn last_run_results(&self) -> Vec<ToolResult> {
        let run = *self.world.logged_runs().last().unwrap();
        results_of(
            &self
                .world
                .logged(run)
                .into_iter()
                .map(|(_, i)| i)
                .collect::<Vec<_>>(),
        )
    }
}

pub fn results_of(items: &[Item]) -> Vec<ToolResult> {
    items
        .iter()
        .filter_map(|i| {
            if let Item::ToolResult(r) = i {
                Some(r.clone())
            } else {
                None
            }
        })
        .collect()
}

pub fn text_of(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|p| {
            if let qbot_context::Part::Text(t) = p {
                Some(t.as_str())
            } else {
                None
            }
        })
        .collect()
}

pub fn call(tool: &str, args: Value) -> FakeReply {
    FakeReply::new().call(tool, args)
}

pub fn reply(r: FakeReply) -> Step {
    Step::Reply(r)
}

pub fn done() -> Step {
    // Nothing said and nothing called: the run ends.
    Step::Reply(FakeReply::new().text(" "))
}

pub fn send(text: &str) -> Value {
    json!({ "messages": [text] })
}

/// A turn that sends these messages and ends the run.
pub fn send_and_end(messages: &[&str]) -> FakeReply {
    call("send_messages", json!({ "messages": messages })).call("end_turn", json!({}))
}

pub fn msg(id: i64) -> MessageId {
    MessageId::new(id).unwrap()
}

/// What was sent, texts as they are.
pub fn texts(r: &Rig) -> Vec<String> {
    r.world
        .sent()
        .iter()
        .map(|segments| match segments.as_slice() {
            [OutSegment::Text(text)] => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}
