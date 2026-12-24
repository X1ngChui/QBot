//! Short model-facing wording: tool and parameter descriptions, tool results and error
//! explanations, and the small texts the prompt layer and memory extraction write. The texts are
//! in `prompts/wording.toml`; this crate is the closed set of them with their slots, so code names
//! a text by a typed variant and a test keeps the file and the code in step. Long prompts are
//! templates in `qbot-prompt`; markers the code writes and parses stay in code.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The wording file, compiled in.
pub const SOURCE: &str = include_str!("../../../prompts/wording.toml");

/// How to write Typst, part of the text of `send_typst`. Appended as it is, since Typst is full of
/// braces.
pub const TYPST_REFERENCE: &str = include_str!("../../../prompts/typst.md");

static TEXTS: LazyLock<HashMap<String, String>> = LazyLock::new(|| flatten(SOURCE));

/// Every string in the file under its dotted key. A file that does not parse yields nothing; the
/// tests make that impossible to ship.
fn flatten(source: &str) -> HashMap<String, String> {
    fn walk(prefix: &str, table: &toml::Table, out: &mut HashMap<String, String>) {
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match value {
                toml::Value::Table(inner) => walk(&path, inner, out),
                toml::Value::String(text) => {
                    out.insert(path, text.clone());
                }
                _ => {}
            }
        }
    }
    let mut out = HashMap::new();
    if let Ok(table) = source.parse::<toml::Table>() {
        walk("", &table, &mut out);
    }
    out
}

macro_rules! wording {
    ($( $key:literal => $name:ident { $( $field:ident ),* $(,)? } ),* $(,)?) => {
        /// One model-facing text, with the values for its slots.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Text {
            $( $name { $( $field: String ),* } ),*
        }

        impl Text {
            /// The text's key in the wording file.
            pub fn key(&self) -> &'static str {
                match self {
                    $( Text::$name { .. } => $key ),*
                }
            }

            fn slots(&self) -> Vec<(&'static str, &str)> {
                match self {
                    $( Text::$name { $( $field ),* } => vec![ $( (stringify!($field), $field.as_str()) ),* ] ),*
                }
            }

            /// Every key with the slots its text must use, for the consistency tests.
            pub fn schema() -> Vec<(&'static str, Vec<&'static str>)> {
                vec![ $( ($key, vec![ $( stringify!($field) ),* ]) ),* ]
            }
        }
    };
}

wording! {
    "tools.send_messages.description" => SendMessagesDescription { max },
    "tools.send_messages.param_messages" => SendMessagesParamMessages {},
    "tools.send_messages.sent" => SendMessagesSent { id, text },
    "tools.send_messages.limit" => SendMessagesLimit { max, left },
    "tools.send_messages.rejected" => SendMessagesRejected { reason },
    "tools.send_messages.unconfirmed" => SendMessagesUnconfirmed {},
    "tools.send_messages.empty" => SendMessagesEmpty {},
    "tools.send_messages.none" => SendMessagesNone {},
    "tools.send_messages.item" => SendMessagesItem { n, problem },
    "tools.send_messages.failed" => SendMessagesFailed { n, problem },
    "tools.send_messages.stopped" => SendMessagesStopped { from, to },
    "tools.send_messages.alone" => SendMessagesAlone {},
    "tools.send_messages.chosen_result" => SendMessagesChosenResult { name },
    "tools.send_messages.reply_first" => SendMessagesReplyFirst {},
    "tools.send_messages.no_member" => SendMessagesNoMember { member },
    "tools.send_messages.no_message" => SendMessagesNoMessage { id },
    "tools.send_messages.not_message_id" => SendMessagesNotMessageId { id },
    "tools.send_messages.needs_member" => SendMessagesNeedsMember { name },
    "tools.send_messages.needs_face" => SendMessagesNeedsFace { name },
    "tools.send_messages.needs_message" => SendMessagesNeedsMessage { name },
    "tools.send_messages.too_large" => SendMessagesTooLarge { name },
    "tools.send_messages.at_all" => SendMessagesAtAll {},
    "tools.send_typst.description" => SendTypstDescription { max },
    "tools.send_typst.param_source" => SendTypstParamSource {},
    "tools.send_typst.param_reply_to" => SendTypstParamReplyTo {},
    "tools.send_typst.sent" => SendTypstSent { id },
    "tools.send_typst.invalid" => SendTypstInvalid { diagnostics },
    "tools.send_typst.line" => SendTypstLine { line, message },
    "tools.send_typst.hint" => SendTypstHint { hint },
    "tools.send_typst.pages" => SendTypstPages { pages },
    "tools.send_typst.background" => SendTypstBackground {},
    "tools.send_typst.blank" => SendTypstBlank {},
    "tools.send_typst.too_large" => SendTypstTooLarge { width, height, max_width, max_height },
    "tools.send_typst.too_slow" => SendTypstTooSlow { seconds },
    "tools.send_typst.died" => SendTypstDied {},
    "tools.send_typst.unavailable" => SendTypstUnavailable {},
    "tools.end_turn.description" => EndTurnDescription {},
    "tools.end_turn.ended" => EndTurnEnded {},
    "tools.end_turn.not_ended" => EndTurnNotEnded { calls },
    "tools.search_history.description" => SearchHistoryDescription {},
    "tools.search_history.param_query" => SearchHistoryParamQuery {},
    "tools.search_history.param_speaker" => SearchHistoryParamSpeaker {},
    "tools.search_history.param_limit" => SearchHistoryParamLimit {},
    "tools.search_history.no_matches" => SearchHistoryNoMatches {},
    "tools.search_history.limit_range" => SearchHistoryLimitRange {},
    "tools.search_history.capped" => SearchHistoryCapped { max },
    "tools.search_history.query_unreadable" => SearchHistoryQueryUnreadable { at },
    "tools.search_history.query_expected" => SearchHistoryQueryExpected { at, expected },
    "tools.search_history.query_only_excludes" => SearchHistoryQueryOnlyExcludes {},
    "tools.search_history.query_too_deep" => SearchHistoryQueryTooDeep { max },
    "tools.search_history.expect_operand" => SearchHistoryExpectOperand {},
    "tools.search_history.expect_after_or" => SearchHistoryExpectAfterOr {},
    "tools.search_history.expect_after_minus" => SearchHistoryExpectAfterMinus {},
    "tools.search_history.expect_after_not" => SearchHistoryExpectAfterNot {},
    "tools.search_history.expect_phrase_text" => SearchHistoryExpectPhraseText {},
    "tools.search_history.expect_closing_quote" => SearchHistoryExpectClosingQuote {},
    "tools.search_history.expect_closing_paren" => SearchHistoryExpectClosingParen {},
    "tools.search_history.expect_end" => SearchHistoryExpectEnd {},
    "tools.recall_episodes.description" => RecallEpisodesDescription {},
    "tools.recall_episodes.param_question" => RecallEpisodesParamQuestion {},
    "tools.recall_episodes.empty_question" => RecallEpisodesEmptyQuestion {},
    "tools.recall_episodes.no_matches" => RecallEpisodesNoMatches {},
    "tools.recall_episodes.episode" => RecallEpisodesEpisode { id, start, end, count, title, summary },
    "tools.about_member.description" => AboutMemberDescription {},
    "tools.about_member.param_member" => AboutMemberParamMember {},
    "tools.about_member.no_such" => AboutMemberNoSuch { member },
    "tools.about_member.shown" => AboutMemberShown { names },
    "tools.about_member.called" => AboutMemberCalled { names },
    "tools.about_member.linked" => AboutMemberLinked { members },
    "tools.about_member.blocked" => AboutMemberBlocked {},
    "tools.about_member.remembered" => AboutMemberRemembered {},
    "tools.about_member.history" => AboutMemberHistory {},
    "tools.about_member.replaced" => AboutMemberReplaced { text, date },
    "tools.about_member.ended" => AboutMemberEnded { text, date },
    "tools.about_member.nothing" => AboutMemberNothing {},
    "tools.about_group.description" => AboutGroupDescription {},
    "tools.about_group.nothing" => AboutGroupNothing {},
    "tools.read_episode.description" => ReadEpisodeDescription {},
    "tools.read_episode.param_id" => ReadEpisodeParamId {},
    "tools.read_episode.no_such" => ReadEpisodeNoSuch { id },
    "tools.schedule_task.description" => ScheduleTaskDescription {},
    "tools.schedule_task.param_intent" => ScheduleTaskParamIntent {},
    "tools.schedule_task.param_run_at" => ScheduleTaskParamRunAt {},
    "tools.schedule_task.param_delay_seconds" => ScheduleTaskParamDelaySeconds {},
    "tools.schedule_task.scheduled" => ScheduleTaskScheduled { task },
    "tools.schedule_repeating_task.description" => ScheduleRepeatingTaskDescription {},
    "tools.schedule_repeating_task.param_intent" => ScheduleRepeatingTaskParamIntent {},
    "tools.schedule_repeating_task.param_rule" => ScheduleRepeatingTaskParamRule { min },
    "tools.schedule_repeating_task.param_start_at" => ScheduleRepeatingTaskParamStartAt {},
    "tools.list_tasks.description" => ListTasksDescription {},
    "tools.list_tasks.param_page" => ListTasksParamPage {},
    "tools.list_tasks.none" => ListTasksNone {},
    "tools.list_tasks.empty_page" => ListTasksEmptyPage {},
    "tools.list_tasks.more" => ListTasksMore { page },
    "tools.update_task.description" => UpdateTaskDescription {},
    "tools.update_task.param_id" => UpdateTaskParamId {},
    "tools.update_task.param_intent" => UpdateTaskParamIntent {},
    "tools.update_task.param_run_at" => UpdateTaskParamRunAt {},
    "tools.update_task.param_delay_seconds" => UpdateTaskParamDelaySeconds {},
    "tools.update_task.updated" => UpdateTaskUpdated { task },
    "tools.cancel_task.description" => CancelTaskDescription {},
    "tools.cancel_task.param_id" => CancelTaskParamId {},
    "tools.cancel_task.cancelled" => CancelTaskCancelled { task },
    "tools.cancel_task.cancelled_repeating" => CancelTaskCancelledRepeating { task },
    "tools.web_search.description" => WebSearchDescription {},
    "tools.web_search.param_query" => WebSearchParamQuery {},
    "tools.web_search.empty_query" => WebSearchEmptyQuery {},
    "tools.web_search.allowance" => WebSearchAllowance {},
    "tools.web_search.no_results" => WebSearchNoResults { query },
    "tools.web_search.header" => WebSearchHeader { query },
    "tools.web_search.published" => WebSearchPublished { date },
    "tools.read_url.description" => ReadUrlDescription {},
    "tools.read_url.param_url" => ReadUrlParamUrl {},
    "tools.read_url.param_question" => ReadUrlParamQuestion {},
    "tools.read_url.invalid_url" => ReadUrlInvalidUrl { error },
    "tools.read_url.scheme" => ReadUrlScheme {},
    "tools.read_url.no_host" => ReadUrlNoHost {},
    "tools.read_url.credentials" => ReadUrlCredentials {},
    "tools.read_url.allowance" => ReadUrlAllowance {},
    "tools.read_url.failed" => ReadUrlFailed { url, reason },
    "tools.read_url.no_text" => ReadUrlNoText { url },
    "tools.read_url.about_question" => ReadUrlAboutQuestion { url, question },
    "tools.read_url.about_page" => ReadUrlAboutPage { url },
    "tools.read_url.header" => ReadUrlHeader { what },
    "tools.read_url.cut" => ReadUrlCut { total, shown },
    "tools.open_images.description" => OpenImagesDescription {},
    "tools.open_images.param_pictures" => OpenImagesParamPictures {},
    "tools.open_images.param_message" => OpenImagesParamMessage {},
    "tools.open_images.param_position" => OpenImagesParamPosition {},
    "tools.open_images.param_sticker" => OpenImagesParamSticker {},
    "tools.open_images.none" => OpenImagesNone {},
    "tools.open_images.not_message_id" => OpenImagesNotMessageId { id },
    "tools.open_images.not_in_chat" => OpenImagesNotInChat { id },
    "tools.open_images.position" => OpenImagesPosition {},
    "tools.open_images.no_such" => OpenImagesNoSuch {},
    "tools.open_images.too_large" => OpenImagesTooLarge {},
    "tools.open_images.gone" => OpenImagesGone {},
    "tasks.line" => TasksLine { id, state, due, intent },
    "tasks.line_repeating" => TasksLineRepeating { id, state, rule, due, intent },
    "tasks.last_run" => TasksLastRun { due, result },
    "tasks.repeat_interval" => TasksRepeatInterval { interval },
    "tasks.repeat_daily" => TasksRepeatDaily { time, zone },
    "tasks.repeat_weekly" => TasksRepeatWeekly { days, time, zone },
    "tasks.skipped_muted" => TasksSkippedMuted {},
    "tasks.pending" => TasksPending {},
    "tasks.running" => TasksRunning {},
    "tasks.done" => TasksDone {},
    "tasks.cancelled" => TasksCancelled {},
    "tasks.interrupted" => TasksInterrupted {},
    "tasks.rule_format" => TasksRuleFormat { text },
    "tasks.interval_too_short" => TasksIntervalTooShort { min },
    "tasks.not_asked" => TasksNotAsked {},
    "tasks.repeat_not_requested" => TasksRepeatNotRequested {},
    "tasks.run_at_format" => TasksRunAtFormat { text },
    "tasks.both_times" => TasksBothTimes {},
    "tasks.no_time" => TasksNoTime {},
    "tasks.empty_intent" => TasksEmptyIntent {},
    "tasks.too_soon" => TasksTooSoon { earliest },
    "tasks.too_many" => TasksTooMany { limit },
    "tasks.chain_deep" => TasksChainDeep { limit },
    "tasks.not_found" => TasksNotFound {},
    "tasks.not_pending" => TasksNotPending {},
    "tasks.nothing_to_change" => TasksNothingToChange {},
    "tasks.storage" => TasksStorage {},
    "outcome.failed" => OutcomeFailed { why },
    "outcome.not_run" => OutcomeNotRun {},
    "outcome.invalid_arguments" => OutcomeInvalidArguments {},
    "outcome.execution" => OutcomeExecution {},
    "outcome.unavailable" => OutcomeUnavailable {},
    "outcome.timeout" => OutcomeTimeout {},
    "outcome.refused" => OutcomeRefused { why },
    "outcome.limit_reached" => OutcomeLimitReached {},
    "outcome.not_allowed" => OutcomeNotAllowed {},
    "outcome.conflict" => OutcomeConflict {},
    "outcome.interrupted" => OutcomeInterrupted {},
    "outcome.text_outside" => OutcomeTextOutside {},
    "outcome.skipped" => OutcomeSkipped {},
    "outcome.skipped_after" => OutcomeSkippedAfter { n, name },
    "outcome.unknown_tool" => OutcomeUnknownTool { name },
    "prompt.group_term" => PromptGroupTerm { term, text, count, date },
    "prompt.group_memory" => PromptGroupMemory { text, count, date },
    "prompt.member_name" => PromptMemberName { member, name },
    "prompt.member_name_unavailable" => PromptMemberNameUnavailable { member },
    "prompt.person" => PromptPerson { members },
    "prompt.person_linked" => PromptPersonLinked { members },
    "prompt.person_blocked" => PromptPersonBlocked { members },
    "prompt.person_shown" => PromptPersonShown { name },
    "prompt.person_shown_before" => PromptPersonShownBefore { names },
    "prompt.person_called" => PromptPersonCalled { names },
    "prompt.name_entry" => PromptNameEntry { name, how },
    "prompt.name_set" => PromptNameSet {},
    "prompt.name_own" => PromptNameOwn { count },
    "prompt.name_others" => PromptNameOthers { count, date },
    "prompt.name_ruled" => PromptNameRuled {},
    "prompt.people_here" => PromptPeopleHere { entries },
    "prompt.memory_person" => PromptMemoryPerson { member },
    "prompt.memory_item" => PromptMemoryItem { text, source, count, date },
    "prompt.memory_own" => PromptMemoryOwn {},
    "prompt.memory_others" => PromptMemoryOthers {},
    "prompt.memory_both" => PromptMemoryBoth {},
    "prompt.memory_members" => PromptMemoryMembers {},
    "prompt.recap" => PromptRecap { id, start, end, title, summary },
    "prompt.trimmed" => PromptTrimmed { count },
    "extract.background_people" => ExtractBackgroundPeople { entries },
    "extract.background_member" => ExtractBackgroundMember { member, details },
    "extract.background_member_plain" => ExtractBackgroundMemberPlain { member },
    "extract.background_shown" => ExtractBackgroundShown { names },
    "extract.background_called" => ExtractBackgroundCalled { names },
    "extract.background_linked" => ExtractBackgroundLinked { members },
    "extract.background_blocked" => ExtractBackgroundBlocked {},
    "extract.background_others" => ExtractBackgroundOthers { entries },
    "extract.background_open" => ExtractBackgroundOpen { names },
    "extract.background_remembered" => ExtractBackgroundRemembered {},
    "extract.background_memory" => ExtractBackgroundMemory { id, durability, text, source, count, date },
    "extract.background_group" => ExtractBackgroundGroup { text },
    "extract.background_group_remembered" => ExtractBackgroundGroupRemembered {},
    "extract.background_bot" => ExtractBackgroundBot { names },
    "extract.quoted" => ExtractQuoted {},
    "extract.param_references" => ExtractParamReferences {},
    "extract.param_reference_line" => ExtractParamReferenceLine {},
    "extract.param_reference_text" => ExtractParamReferenceText {},
    "extract.param_reference_refers" => ExtractParamReferenceRefers {},
    "extract.param_reference_role" => ExtractParamReferenceRole {},
    "extract.param_reference_basis" => ExtractParamReferenceBasis {},
    "extract.param_reference_shown_by" => ExtractParamReferenceShownBy {},
    "extract.param_line" => ExtractParamLine {},
    "extract.param_quote" => ExtractParamQuote {},
    "extract.context_before" => ExtractContextBefore {},
    "extract.context_after" => ExtractContextAfter {},
    "extract.no_call" => ExtractNoCall { tool },
    "extract.bad_arguments" => ExtractBadArguments { error },
    "extract.call_once" => ExtractCallOnce { tool },
    "extract.rejected" => ExtractRejected { problems, tool },
    "extract.problem" => ExtractProblem { problem },
    "extract.empty_title" => ExtractEmptyTitle {},
    "extract.empty_summary" => ExtractEmptySummary {},
    "extract.evidence_count" => ExtractEvidenceCount { count },
    "extract.evidence_quote" => ExtractEvidenceQuote { line },
    "extract.findings_rejected" => ExtractFindingsRejected { problems, tool },
    "extract.finding" => ExtractFinding { list, item, reason },
    "extract.finding_line" => ExtractFindingLine { line },
    "extract.finding_bot_line" => ExtractFindingBotLine { line },
    "extract.finding_event" => ExtractFindingEvent { line },
    "extract.finding_quote" => ExtractFindingQuote { line },
    "extract.finding_no_member" => ExtractFindingNoMember { member },
    "extract.finding_not_subject" => ExtractFindingNotSubject { member },
    "extract.finding_name_not_written" => ExtractFindingNameNotWritten { name, line },
    "extract.finding_name_empty" => ExtractFindingNameEmpty {},
    "extract.finding_name_too_long" => ExtractFindingNameTooLong {},
    "extract.finding_refers" => ExtractFindingRefers { refers },
    "extract.finding_name_own_not_author" => ExtractFindingNameOwnNotAuthor { member },
    "extract.finding_name_not_addressed" => ExtractFindingNameNotAddressed { member },
    "extract.finding_name_no_answer" => ExtractFindingNameNoAnswer { member },
    "extract.finding_name_no_basis" => ExtractFindingNameNoBasis { member },
    "extract.finding_name_shown_as" => ExtractFindingNameShownAs { name, other },
    "extract.finding_name_not_recorded" => ExtractFindingNameNotRecorded { name },
    "extract.finding_about" => ExtractFindingAbout { about },
    "extract.finding_term_for_member" => ExtractFindingTermForMember {},
    "extract.finding_term_too_long" => ExtractFindingTermTooLong {},
    "extract.finding_empty_text" => ExtractFindingEmptyText {},
    "extract.finding_text_too_long" => ExtractFindingTextTooLong { max },
    "extract.finding_term_not_written" => ExtractFindingTermNotWritten { term },
    "batch.episodes_tool" => BatchEpisodesTool {},
    "batch.findings_tool" => BatchFindingsTool {},
    "batch.param_episodes" => BatchParamEpisodes {},
    "batch.param_first_line" => BatchParamFirstLine {},
    "batch.param_last_line" => BatchParamLastLine {},
    "batch.param_title" => BatchParamTitle {},
    "batch.param_summary" => BatchParamSummary {},
    "batch.param_evidence" => BatchParamEvidence {},
    "batch.param_evidence_line" => BatchParamEvidenceLine {},
    "batch.param_evidence_quote" => BatchParamEvidenceQuote {},
    "batch.no_state" => BatchNoState {},
    "batch.stretch" => BatchStretch { from, to, zone },
    "batch.no_lines" => BatchNoLines {},
    "batch.task_episodes" => BatchTaskEpisodes { last },
    "batch.task_findings" => BatchTaskFindings { index, title, first, last },
    "batch.task_ruling" => BatchTaskRuling { case },
    "batch.episodes_none" => BatchEpisodesNone {},
    "batch.episode_problem" => BatchEpisodeProblem { index, problem },
    "batch.episode_start" => BatchEpisodeStart { first, expected },
    "batch.episode_reversed" => BatchEpisodeReversed {},
    "batch.episode_beyond" => BatchEpisodeBeyond { last, max },
    "batch.episode_evidence_outside" => BatchEpisodeEvidenceOutside { line, first, last },
    "batch.episodes_uncovered" => BatchEpisodesUncovered { from, to },
    "rule.tool_description" => RuleToolDescription {},
    "rule.param_verdict" => RuleParamVerdict {},
    "rule.param_lines" => RuleParamLines {},
    "rule.param_reason" => RuleParamReason {},
    "rule.case" => RuleCase { name, count },
    "rule.use" => RuleUse { index },
    "extract.background_hand" => ExtractBackgroundHand { id, text, source },
    "prompt.group_hand_term" => PromptGroupHandTerm { term, text, date },
    "prompt.group_hand" => PromptGroupHand { text, date },
    "prompt.memory_hand_others" => PromptMemoryHandOthers {},
    "prompt.memory_hand_own" => PromptMemoryHandOwn {},
    "prompt.memory_hand" => PromptMemoryHand { text, source, date },
    "decide.merge" => DecideMerge { from, into },
    "decide.support_target" => DecideSupportTarget {},
    "decide.no_reason" => DecideNoReason {},
    "decide.name_own_word" => DecideNameOwnWord { id },
    "decide.own_word" => DecideOwnWord { id },
    "decide.hand" => DecideHand { id },
    "decide.not_statement" => DecideNotStatement { id },
    "decide.merged_away" => DecideMergedAway { id, into },
    "decide.unknown_memory" => DecideUnknownMemory { id },
    "decide.unknown_statement" => DecideUnknownStatement { label },
    "decide.twice" => DecideTwice {},
    "decide.undecided" => DecideUndecided {},
    "decide.problem" => DecideProblem { label, problem },
    "decide.how_group" => DecideHowGroup {},
    "decide.how_others" => DecideHowOthers {},
    "decide.how_own" => DecideHowOwn {},
    "decide.statement" => DecideStatement { label, line, author, how, durability, text, with, quote },
    "decide.statements" => DecideStatements {},
    "decide.forgotten_item" => DecideForgottenItem { text },
    "decide.forgotten" => DecideForgotten {},
    "decide.closed_item" => DecideClosedItem { id, text, date },
    "decide.closed" => DecideClosed {},
    "decide.someone" => DecideSomeone {},
    "decide.source_members" => DecideSourceMembers {},
    "decide.source_both" => DecideSourceBoth {},
    "decide.source_others" => DecideSourceOthers {},
    "decide.source_own" => DecideSourceOwn {},
    "decide.source_chat" => DecideSourceChat { said, count, date },
    "decide.source_ruling" => DecideSourceRuling {},
    "decide.source_hand" => DecideSourceHand { member, date },
    "decide.with" => DecideWith { member },
    "decide.name" => DecideName { id, name, source },
    "decide.memory" => DecideMemory { id, durability, text, with, source },
    "decide.known_none" => DecideKnownNone {},
    "decide.known" => DecideKnown {},
    "decide.subject_group" => DecideSubjectGroup {},
    "decide.subject_member" => DecideSubjectMember { member },
    "decide.param_merge_into" => DecideParamMergeInto {},
    "decide.param_merge_memory" => DecideParamMergeMemory {},
    "decide.param_merges" => DecideParamMerges {},
    "decide.param_reason" => DecideParamReason {},
    "decide.param_durability" => DecideParamDurability {},
    "decide.param_text" => DecideParamText {},
    "decide.param_memory" => DecideParamMemory {},
    "decide.param_action" => DecideParamAction {},
    "decide.param_statement" => DecideParamStatement {},
    "decide.param_decisions" => DecideParamDecisions {},
    "decide.tool" => DecideTool {},
    "rule.param_meaning" => RuleParamMeaning {},
    "batch.task_decide" => BatchTaskDecide { case },
    "batch.earlier_item" => BatchEarlierItem { title, summary },
    "batch.earlier" => BatchEarlier {},
    "extract.finding_term_names_member" => ExtractFindingTermNamesMember {},
    "extract.finding_with_self" => ExtractFindingWithSelf {},
    "extract.finding_with_not_member" => ExtractFindingWithNotMember {},
    "extract.param_statement_with" => ExtractParamStatementWith {},
    "extract.param_statement_term" => ExtractParamStatementTerm {},
    "extract.param_statement_durability" => ExtractParamStatementDurability {},
    "extract.param_statement_text" => ExtractParamStatementText {},
    "extract.param_statement_about" => ExtractParamStatementAbout {},
    "extract.param_statements" => ExtractParamStatements {},
}

impl Text {
    /// The text with its slots filled.
    pub fn render(&self) -> String {
        let Some(template) = TEXTS.get(self.key()) else {
            return self.key().to_owned();
        };
        // One pass over the template: a value is never read again as a slot, so text a member
        // wrote that happens to contain `{date}` stays as written.
        let slots = self.slots();
        let mut out = String::with_capacity(template.len());
        let mut rest = template.as_str();
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let filled = after.find('}').and_then(|close| {
                let name = &after[..close];
                slots
                    .iter()
                    .find(|(slot, _)| *slot == name)
                    .map(|(_, value)| (close, value))
            });
            match filled {
                Some((close, value)) => {
                    out.push_str(value);
                    rest = &after[close + 1..];
                }
                None => {
                    out.push('{');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

/// Shorthand for `text.render()`.
pub fn say(text: Text) -> String {
    text.render()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn slots_in(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else {
                break;
            };
            let name = &rest[open + 1..open + close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.insert(name.to_owned());
            }
            rest = &rest[open + close + 1..];
        }
        out
    }

    #[test]
    fn the_file_and_the_code_name_the_same_texts_with_the_same_slots() {
        let table: toml::Table = SOURCE.parse().unwrap();
        assert!(!table.is_empty());
        let file = flatten(SOURCE);
        let schema = Text::schema();
        let code: BTreeSet<&str> = schema.iter().map(|(k, _)| *k).collect();
        let in_file: BTreeSet<&str> = file.keys().map(String::as_str).collect();
        assert_eq!(
            in_file.difference(&code).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "texts in the file that no code uses"
        );
        assert_eq!(
            code.difference(&in_file).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "texts the code names that the file lacks"
        );
        for (key, slots) in schema {
            let declared: BTreeSet<String> = slots.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(slots_in(&file[key]), declared, "{key}");
        }
    }

    #[test]
    fn texts_are_english_and_render_their_slots() {
        for text in flatten(SOURCE).values() {
            assert!(
                text.chars()
                    .all(|c| !('\u{2E80}'..='\u{9FFF}').contains(&c)),
                "{text}"
            );
        }
        assert_eq!(
            Text::SendMessagesLimit {
                max: "4".into(),
                left: "1".into()
            }
            .render(),
            "at most 4 messages can be sent per run, so only 1 more now; nothing was sent"
        );
        assert_eq!(say(Text::EndTurnEnded {}), "the run has ended");
        // A value is filled in once and never read again as a slot.
        let shown = say(Text::PromptGroupHand {
            text: "bring the {date} cake".to_owned(),
            date: "2026-10-01".to_owned(),
        });
        assert!(
            shown.contains("bring the {date} cake") && shown.contains("2026-10-01"),
            "{shown}"
        );
    }
}
