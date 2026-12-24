//! The concrete tools the model can call, built on the tool contract in `qbot_agent` and the
//! task service in `qbot_sched`.

mod memory;
mod query;
mod search;
mod send;
mod tasks;
mod typst;
mod web;

use std::sync::Arc;

use qbot_agent::{Archive, Delivery, ToolSet, ToolSetError};
use qbot_sched::TaskService;

pub use memory::{
    AboutGroup, AboutGroupArgs, AboutMember, AboutMemberArgs, MemberRecord, MemberRecords,
    ReadEpisode, ReadEpisodeArgs, RecallArgs, RecallEpisodes, add_memory_tools,
};
pub use query::parse_query;
pub use search::{SearchArgs, SearchHistory, SearchSettings};
pub use send::{EndTurn, EndTurnArgs, SendArgs, SendMessages};
pub use tasks::{
    CancelScheduledTask, ListArgs, ListScheduledTasks, ScheduleArgs, ScheduleRepeatingArgs,
    ScheduleRepeatingTask, ScheduleTask, TaskRef, UpdateArgs, UpdateScheduledTask,
};
pub use typst::{Diagnostic, SendTypst, SendTypstArgs, TypesetError, Typesetter};
pub use web::{READ_URL_MAX_CHARS, ReadUrl, ReadUrlArgs, WebSearchArgs, WebSearchTool};

/// Deployment settings of the standard tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSettings {
    /// Messages one run may send: a product rule against flooding the group.
    pub max_sends_per_run: u32,
    pub search: SearchSettings,
}

/// The tool set of a normal run. Fixed for the whole run.
pub fn standard_tools(
    delivery: Arc<dyn Delivery>,
    typesetter: Arc<dyn Typesetter>,
    archive: Arc<dyn Archive>,
    tasks: TaskService,
    settings: ToolSettings,
) -> Result<ToolSet, ToolSetError> {
    ToolSet::new()
        .with(SendMessages::new(
            delivery.clone(),
            settings.max_sends_per_run,
        ))?
        .with(SendTypst::new(
            delivery,
            settings.max_sends_per_run,
            typesetter,
        ))?
        .with(EndTurn)?
        .with(SearchHistory::new(archive, settings.search))?
        .with(ScheduleTask(tasks.clone()))?
        .with(ScheduleRepeatingTask(tasks.clone()))?
        .with(ListScheduledTasks(tasks.clone()))?
        .with(UpdateScheduledTask(tasks.clone()))?
        .with(CancelScheduledTask(tasks))
}
