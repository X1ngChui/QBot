#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use qbot_agent::{OutSegment, RunLimits, RunReport, UsageDetail};
use qbot_context::{ErrorKind, Item, Meta, Outcome, Part, RefusalReason, RunEnd};
use qbot_llm::fake::{FakeReply, Step};
use qbot_llm::{Content, ConvItem, FinishReason, LlmError, Provider};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn tool_results(report: &RunReport) -> Vec<(&qbot_context::ToolResult,)> {
    report
        .transcript
        .items()
        .iter()
        .filter_map(|i| {
            if let Item::ToolResult(r) = i {
                Some((r,))
            } else {
                None
            }
        })
        .collect()
}

fn text_of(result: &qbot_context::ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|p| {
            if let Part::Text(t) = p {
                Some(t.as_str())
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn a_send_ends_the_run_with_a_single_model_call() {
    let h = harness(vec![reply_ok(say("hi"))]);
    h.world.say(1, 1, "hello bot");
    let report = run_once(&h, addressed(1, 101)).await;

    assert_eq!(report.end, RunEnd::Delivered);
    assert_eq!(report.turns, 1);
    assert_eq!(report.sends, 1);
    assert_eq!(
        h.fake.recorded().len(),
        1,
        "no extra round just to say finish"
    );
    assert_eq!(h.world.sent().len(), 1);
    assert!(matches!(
        report.transcript.items().last(),
        Some(Item::Meta(Meta::RunEnded(RunEnd::Delivered)))
    ));
}

const NOTE: &str = "Your text was not delivered.";

/// A run over `script` in which text without a call gets [`NOTE`].
async fn run_script(script: Vec<FakeReply>) -> (Harness, RunReport) {
    let h = harness(script.into_iter().map(reply_ok).collect());
    h.world.set_undelivered_note(NOTE);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    (h, report)
}

fn end() -> FakeReply {
    FakeReply::new().call("end_turn", json!({}))
}

fn refused(report: &RunReport, index: usize) -> bool {
    let results = tool_results(report);
    let result = results[index].0;
    matches!(result.outcome, Outcome::Refused(_))
        && text_of(result).contains("nothing in this response was executed")
}

#[tokio::test]
async fn text_beside_a_send_sends_nothing_and_the_retry_sends_once() {
    let (h, report) = run_script(vec![
        say("the answer").text("the answer"),
        say("the answer"),
    ])
    .await;
    assert_eq!((report.end, report.turns), (RunEnd::Delivered, 2));
    assert!(
        refused(&report, 0) && refused(&report, 1),
        "every call is told"
    );
    assert_eq!(h.world.sent().len(), 1);
    assert_eq!((report.sends, report.rejected), (1, 1));
}

#[tokio::test]
async fn rejected_sends_leave_the_message_limit_alone() {
    let h = harness_from(
        qbot_llm::fake::FakeProvider::new(vec![
            reply_ok(say("one").text("x")),
            reply_ok(say("one").text("x")),
            reply_ok(say("one")),
        ]),
        RunLimits::default(),
        1,
    );
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!((report.end, report.sends), (RunEnd::Delivered, 1));
}

#[tokio::test]
async fn text_beside_end_turn_does_not_end_the_run() {
    // Whether or not something was sent before: a reaction to a dice roll is lost the same way.
    for first in [
        None,
        Some(FakeReply::new().call("say", json!({ "dice": true }))),
    ] {
        let sent = usize::from(first.is_some()) + 1;
        let mut script: Vec<_> = first.into_iter().collect();
        script.extend([end().text("you win"), say("you win")]);
        let (h, report) = run_script(script).await;
        assert_eq!((report.end, report.rejected), (RunEnd::Delivered, 1));
        assert_eq!(h.world.sent().len(), sent);
    }
}

#[tokio::test]
async fn text_after_a_send_gets_the_note_like_any_other() {
    let (h, report) = run_script(vec![say_only("one"), FakeReply::new().text("done"), end()]).await;
    assert_eq!((report.end, report.turns), (RunEnd::Delivered, 3));
    assert_eq!(
        h.fake.recorded()[2].tool_choice,
        qbot_llm::ToolChoice::Required
    );
    assert_eq!(h.world.sent().len(), 1);
}

#[tokio::test]
async fn a_model_that_keeps_adding_text_stops_at_max_turns_having_sent_nothing() {
    let noisy = || reply_ok(say("hi").text("hi"));
    let h = harness_with(
        vec![noisy(), noisy(), noisy()],
        RunLimits { max_turns: 3 },
        4,
    );
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!((report.end, report.turns), (RunEnd::StepLimit, 3));
    assert_eq!((report.rejected, report.sends), (3, 0));
    assert!(h.world.sent().is_empty());
}

#[tokio::test]
async fn text_alone_gets_the_note_every_time() {
    let text = || FakeReply::new().text("hi");
    let lookup = FakeReply::new().call("echo", json!({ "text": "x" }));
    let (h, report) = run_script(vec![text(), lookup, text(), say("hi")]).await;
    assert_eq!((report.end, report.rejected), (RunEnd::Delivered, 2));
    let forced = h
        .fake
        .recorded()
        .iter()
        .map(|r| r.tool_choice == qbot_llm::ToolChoice::Required)
        .collect::<Vec<_>>();
    assert_eq!(forced, [false, true, false, true]);
}

#[tokio::test]
async fn end_turn_alone_sends_nothing_and_says_it_ended() {
    let h = harness(vec![reply_ok(FakeReply::new().call("end_turn", json!({})))]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!((report.end, report.turns), (RunEnd::Completed, 1));
    assert!(h.world.sent().is_empty());
    assert_eq!(text_of(tool_results(&report)[0].0), "the run has ended");
}

#[tokio::test]
async fn a_failure_in_the_same_turn_cancels_the_end_and_the_result_says_why() {
    // Whatever failed, and wherever end_turn stands among the calls.
    let failing_send = FakeReply::new()
        .call("end_turn", json!({}))
        .call("say", json!({ "text": "lost" }));
    let failing_read = say_only("fine")
        .call("echo", json!({ "wrong": 1 }))
        .call("end_turn", json!({}));
    for (turn, failed, index, sent) in [(failing_send, "say", 0, 1), (failing_read, "echo", 2, 2)] {
        let h = harness(vec![reply_ok(turn), reply_ok(say("again"))]);
        h.world.say(1, 1, "hello");
        if failed == "say" {
            h.world
                .fail_next_send(qbot_agent::DeliveryError::Rejected("muted".into()));
        }
        let report = run_once(&h, addressed(1, 101)).await;
        assert_eq!((report.end, report.turns), (RunEnd::Delivered, 2));
        let results = tool_results(&report);
        let told = text_of(results[index].0);
        assert!(
            told.contains("has not ended") && told.contains(failed),
            "{told}"
        );
        assert_eq!(h.world.sent().len(), sent);
    }
}

#[tokio::test(start_paused = true)]
async fn a_closing_turn_that_fails_leaves_a_delivered_run() {
    // The model call after the reply fails.
    let h = harness(vec![
        reply_ok(say_only("the answer")),
        Step::Fail(LlmError::Timeout),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::Delivered);
    assert!(report.error.is_none(), "not recorded as a failed reply");
    assert_eq!(h.world.sent().len(), 1, "nothing else reached the group");

    // Without a reply it is a failure as before.
    let h = harness(vec![Step::Fail(LlmError::Timeout)]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::ModelError);

    // So is one that failed after the run went on to something else.
    let h = harness(vec![
        reply_ok(say_only("let me look")),
        reply_ok(FakeReply::new().call("echo", json!({ "text": "x" }))),
        Step::Fail(LlmError::Timeout),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::ModelError);
}

#[tokio::test]
async fn a_tool_free_turn_ends_silently() {
    let h = harness(vec![reply_ok(FakeReply::new().text("I will not reply"))]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::Completed);
    assert!(h.world.sent().is_empty());
    assert_eq!(report.sends, 0);
}

#[tokio::test(start_paused = true)]
async fn reads_run_concurrently_and_sends_run_after_them_in_call_order() {
    let turn = FakeReply::new()
        .call("say", json!({ "text": "first" }))
        .call("slow", json!({ "ms": 1000 }))
        .call("say", json!({ "text": "second" }))
        .call("slow", json!({ "ms": 1000 }))
        .call("echo", json!({ "text": "x" }));
    let h = harness(vec![
        reply_ok(turn),
        reply_ok(FakeReply::new().text("done")),
    ]);
    h.world.say(1, 1, "hello");
    let started = tokio::time::Instant::now();
    let report = run_once(&h, addressed(1, 101)).await;

    assert_eq!(
        started.elapsed(),
        Duration::from_secs(1),
        "two 1s reads overlap"
    );
    let order = h.order.lock().unwrap().clone();
    let first_say = order.iter().position(|s| s == "say").unwrap();
    assert!(
        order[..first_say].len() == 3,
        "all three reads start before the first send: {order:?}"
    );
    assert_eq!(order[first_say..], ["say", "say"]);

    // Results come back in call order whatever the execution order was.
    let results: Vec<String> = tool_results(&report)
        .iter()
        .map(|(r,)| text_of(r))
        .collect();
    assert!(results[0].starts_with("sent"), "{results:?}");
    assert_eq!(results[1], "slept");
    assert!(results[2].starts_with("sent"));
    assert_eq!(results[4], "echo: x");
    let sent: Vec<_> = h.world.sent();
    assert_eq!(sent[0], [qbot_agent::OutSegment::Text("first".into())]);
    assert_eq!(sent[1], [qbot_agent::OutSegment::Text("second".into())]);
}

#[tokio::test]
async fn bad_calls_get_their_own_results_and_never_reject_the_batch() {
    let turn = FakeReply::new()
        .call("echo", json!({ "text": "ok" }))
        .call("echo", json!({ "wrong": 1 }))
        .call("slow", json!({ "ms": "not a number" }));
    let h = harness(vec![
        reply_ok(turn),
        reply_ok(FakeReply::new().text("done")),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;

    let results = tool_results(&report);
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].0.outcome, Outcome::Ok);
    assert_eq!(
        results[1].0.outcome,
        Outcome::Error(ErrorKind::InvalidArguments)
    );
    assert_eq!(
        results[2].0.outcome,
        Outcome::Error(ErrorKind::InvalidArguments)
    );
    assert_eq!(
        report.end,
        RunEnd::Completed,
        "the model saw every result and carried on"
    );
    assert_eq!(report.turns, 2);
}

#[tokio::test]
async fn every_requested_call_runs_with_no_local_count_cap() {
    let mut turn = FakeReply::new();
    for i in 0..40 {
        turn = turn.call("echo", json!({ "text": i.to_string() }));
    }
    let h = harness(vec![
        reply_ok(turn),
        reply_ok(FakeReply::new().text("done")),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.tool_calls, 40);
    assert!(
        tool_results(&report)
            .iter()
            .all(|(r,)| r.outcome == Outcome::Ok)
    );
}

#[tokio::test]
async fn a_large_tool_result_is_passed_through_untouched() {
    // Tools bound their own output when it matters; the loop does not second-guess them.
    let big = "x".repeat(200_000);
    let h = harness(vec![
        reply_ok(FakeReply::new().call("echo", json!({ "text": big }))),
        reply_ok(FakeReply::new().text("done")),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    let results = tool_results(&report);
    assert_eq!(text_of(results[0].0).len(), 200_000 + "echo: ".len());
}

#[tokio::test]
async fn a_send_beyond_the_limit_is_refused_by_the_tool_not_the_loop() {
    let h = harness_with(
        vec![
            reply_ok(
                FakeReply::new()
                    .call("say", json!({"text":"a"}))
                    .call("say", json!({"text":"b"})),
            ),
            reply_ok(FakeReply::new().text("done")),
        ],
        RunLimits::default(),
        1,
    );
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    let results = tool_results(&report);
    assert_eq!(results[0].0.outcome, Outcome::Ok);
    assert_eq!(
        results[1].0.outcome,
        Outcome::Refused(RefusalReason::LimitReached)
    );
    assert_eq!(report.sends, 1);
}

#[tokio::test]
async fn new_chat_is_folded_in_between_turns_without_duplicating_the_echo() {
    let first = FakeReply::new().call("say", json!({ "text": "hello back" }));
    let h = harness(vec![
        reply_ok(first),
        reply_ok(FakeReply::new().text("done")),
    ]);
    h.world.say(1, 1, "hello");
    h.world.chatter_after_next_send(2, 2, "me too");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::Delivered);

    let second_request = &h.fake.recorded()[1].conversation;
    let rendered: Vec<String> = second_request
        .items()
        .iter()
        .filter_map(|i| match i {
            ConvItem::Message(m) => m.content.iter().find_map(|c| {
                if let Content::Text(t) = c {
                    Some(t.clone())
                } else {
                    None
                }
            }),
            _ => None,
        })
        .collect();
    let joined = rendered.join("\n");
    assert!(
        joined.contains("member:2: me too"),
        "the arrival is shown: {joined}"
    );
    assert!(
        !joined.contains("bot: hello back"),
        "the bot's own echo is not shown a second time"
    );
    let acknowledged = second_request.items().iter().any(|i| match i {
        ConvItem::ToolResult(o) => format!("{o:?}").contains("sent [msg:"),
        _ => false,
    });
    assert!(acknowledged, "the tool result already reported the echo");
}

#[tokio::test]
async fn dice_results_are_observed_through_the_echo() {
    let first = FakeReply::new().call("say", json!({ "dice": true }));
    let h = harness(vec![
        reply_ok(first),
        reply_ok(FakeReply::new().text("nice roll")),
    ]);
    h.world.say(1, 1, "roll a dice");
    let report = run_once(&h, addressed(1, 101)).await;
    let results = tool_results(&report);
    let text = text_of(results[0].0);
    assert!(
        text.contains("[dice result:"),
        "the model learns the real result: {text}"
    );
    assert_eq!(
        h.world.sent()[0],
        [OutSegment::Dice],
        "the request has no result"
    );
    assert_eq!(report.end, RunEnd::Delivered);
}

#[tokio::test]
async fn a_blocked_members_lines_stay_in_the_chat() {
    let h = harness(vec![reply_ok(say("hi"))]);
    h.world.block(9);
    h.world.say(9, 9, "spam from blocked");
    h.world.say(1, 1, "hello bot");
    run_once(&h, addressed(1, 102)).await;
    let conv = &h.fake.recorded()[0].conversation;
    let chat = conv.items().iter().find_map(|i| match i {
        ConvItem::Message(m) => m.content.iter().find_map(|c| match c {
            Content::Text(t) if t.contains("[msg:") => Some(t.clone()),
            _ => None,
        }),
        _ => None,
    });
    let chat = chat.unwrap();
    assert!(chat.contains("member:9: spam from blocked"), "{chat}");
}

#[tokio::test(start_paused = true)]
async fn the_deadline_ends_a_hung_model_call_with_a_valid_transcript() {
    let mut h = harness(vec![]);
    let info = h.fake.info().clone();
    let deps = Arc::get_mut(&mut h.deps).unwrap();
    deps.provider = Arc::new(Hang(info));
    h.world.say(1, 1, "hello");
    let report = run_with_deadline(
        &h,
        addressed(1, 101),
        Duration::from_secs(30),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(report.end, RunEnd::Deadline);
    assert!(report.transcript.is_quiescent());
}

#[tokio::test]
async fn a_provider_error_ends_the_run_and_is_reported() {
    let h = harness(vec![Step::Fail(LlmError::RateLimited {
        retry_after: None,
    })]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::ModelError);
    assert_eq!(
        report.error,
        Some(LlmError::RateLimited { retry_after: None })
    );
    let calls = h.meter.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].error, Some("rate_limited"));
}

#[tokio::test]
async fn the_step_limit_ends_a_run_that_never_stops_calling_tools() {
    let limits = RunLimits { max_turns: 3 };
    let script = (0..5)
        .map(|i| reply_ok(FakeReply::new().call("echo", json!({ "text": i.to_string() }))))
        .collect();
    let h = harness_with(script, limits, 4);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::StepLimit);
    assert_eq!(report.turns, 3);
    assert_eq!(h.fake.recorded().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn cancelling_mid_tool_closes_pending_calls_as_interrupted() {
    let turn = FakeReply::new().call("slow", json!({ "ms": 10_000 }));
    let h = harness(vec![reply_ok(turn)]);
    h.world.say(1, 1, "hello");
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        canceller.cancel();
    });
    let report = run_with_deadline(&h, addressed(1, 101), Duration::from_secs(600), &cancel).await;
    assert_eq!(report.end, RunEnd::Cancelled);
    assert!(report.transcript.is_quiescent());
    let results = tool_results(&report);
    assert_eq!(results[0].0.outcome, Outcome::Interrupted);
}

#[tokio::test]
async fn the_run_log_mirrors_the_transcript_and_a_log_failure_ends_the_run() {
    let h = harness(vec![reply_ok(say("hi"))]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    let logged = h.world.logged(report.run);
    let items: Vec<_> = logged.iter().map(|(_, i)| i.clone()).collect();
    assert_eq!(items, report.transcript.items());
    assert!(
        logged
            .iter()
            .enumerate()
            .all(|(i, (seq, _))| seq.index() == i),
        "dense sequence numbers"
    );

    let h = harness(vec![reply_ok(say("hi"))]);
    h.world.fail_run_log(true);
    h.world.say(1, 1, "hello");
    assert_eq!(
        run_once(&h, addressed(1, 101)).await.end,
        RunEnd::Environment
    );
}

#[tokio::test]
async fn the_prefix_and_tools_stay_identical_across_turns() {
    let script = vec![
        reply_ok(FakeReply::new().call("echo", json!({"text":"a"}))),
        reply_ok(FakeReply::new().call("echo", json!({"text":"b"}))),
        reply_ok(FakeReply::new().text("done")),
    ];
    let h = harness(script);
    h.world.say(1, 1, "hello");
    run_once(&h, addressed(1, 101)).await;

    let recorded = h.fake.recorded();
    assert_eq!(recorded.len(), 3);
    assert!(
        recorded
            .iter()
            .all(|r| r.tool_names == recorded[0].tool_names),
        "tools never change mid-run"
    );
    for pair in recorded.windows(2) {
        let n = pair[0].conversation.len();
        assert_eq!(
            pair[0].conversation.items(),
            &pair[1].conversation.items()[..n],
            "append-only prefix"
        );
    }
}

#[tokio::test]
async fn earlier_turns_are_never_rewritten_so_every_request_extends_the_last() {
    let script = vec![
        reply_ok(FakeReply::new().call("say", json!({"text":"hello"}))),
        reply_ok(FakeReply::new().call("echo", json!({"text":"x"}))),
        reply_ok(FakeReply::new().call("echo", json!({"text":"y"}))),
        reply_ok(FakeReply::new().text("done")),
    ];
    let h = harness(script);
    h.world.say(1, 1, "hello");
    run_once(&h, addressed(1, 101)).await;

    let recorded = h.fake.recorded();
    for pair in recorded.windows(2) {
        let n = pair[0].conversation.len();
        assert_eq!(
            pair[0].conversation.items(),
            &pair[1].conversation.items()[..n],
            "an earlier request is an exact prefix of the next, so the provider cache keeps hitting"
        );
    }
    let last = &recorded[3].conversation;
    let all_ok = last.items().iter().all(|i| match i {
        ConvItem::ToolResult(o) => o.status == qbot_llm::ToolStatus::Ok,
        _ => true,
    });
    assert!(all_ok);
}

#[tokio::test]
async fn usage_events_cover_models_tools_and_the_run() {
    let h = harness(vec![
        reply_ok(FakeReply::new().call("echo", json!({"text":"a"}))),
        reply_ok(say("hi")),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    let events = h.sink.events();
    // Model calls are recorded by the provider, attributed to the run and the turn they were.
    let calls = h.meter.calls();
    let turns: Vec<_> = calls
        .iter()
        .map(|c| {
            let by = c.attribution.unwrap();
            assert_eq!(
                (by.purpose, by.group, by.run),
                (qbot_llm::Purpose::Reply, group(), Some(report.run))
            );
            by.turn
        })
        .collect();
    assert_eq!(turns, [Some(1), Some(2)]);
    let models = calls.len();
    let tools: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let UsageDetail::Tool { name, .. } = &e.detail {
                Some(name.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(models, 2);
    assert_eq!(tools, ["echo", "say", "end_turn"]);
    match &events.last().unwrap().detail {
        UsageDetail::RunEnded {
            end,
            usage,
            turns,
            tool_calls,
        } => {
            assert_eq!((*end, *turns, *tool_calls), (RunEnd::Delivered, 2, 3));
            assert_eq!(*usage, report.usage);
            assert!(usage.input_tokens > 0);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(FinishReason::ToolCalls, FinishReason::ToolCalls);
}

#[tokio::test]
async fn a_wake_trigger_carries_its_intent_as_a_lower_trust_note() {
    let h = harness(vec![reply_ok(FakeReply::new().text("nothing to say"))]);
    h.world.say(1, 1, "hello");
    let wake = qbot_agent::Trigger::Wake {
        timer: qbot_core::TimerId::new(7),
        intent: "check on the build".into(),
        chain: qbot_agent::Chain {
            id: qbot_core::ChainId::new(1),
            depth: 0,
        },
        repeats: false,
    };
    run_once(&h, wake).await;
    let conv = &h.fake.recorded()[0].conversation;
    let note = conv.items().iter().find_map(|i| match i {
        ConvItem::Message(m) if m.role == qbot_llm::Role::User => {
            m.content.iter().find_map(|c| match c {
                Content::Text(t) if t.contains("stored intent") => Some(t.clone()),
                _ => None,
            })
        }
        _ => None,
    });
    assert!(note.unwrap().contains("check on the build"));
}

fn too_long(limit: Option<u64>, requested: Option<u64>) -> Step {
    Step::Fail(LlmError::ContextTooLong { limit, requested })
}

/// Two summarized lines, then a raw part of four lines of equal size; the last one addresses the
/// bot.
fn summarized_and_raw(h: &Harness) {
    for text in ["old one", "old two", "line 1", "line 2", "line 3", "line 4"] {
        h.world.say(1, 1, text);
    }
    h.world.set_recaps(vec![qbot_agent::Recap {
        lines: 0..2,
        text: "they planned a picnic".into(),
    }]);
}

#[tokio::test]
async fn a_too_long_request_leaves_out_the_older_half_of_the_raw_part_and_later_runs_start_there() {
    let h = harness(vec![too_long(None, None), reply_ok(say("hi"))]);
    summarized_and_raw(&h);
    let report = run_once(&h, addressed(1, 106)).await;
    assert_eq!(report.end, RunEnd::Delivered);

    let recorded = h.fake.recorded();
    assert_eq!(recorded.len(), 2, "one retry after leaving lines out");
    let (first, second) = (
        format!("{:?}", recorded[0].conversation),
        format!("{:?}", recorded[1].conversation),
    );
    assert!(first.contains("line 1") && first.contains("picnic"));
    assert!(
        second.contains("picnic"),
        "the summaries are never cut: {second}"
    );
    assert!(!second.contains("line 1") && !second.contains("line 2"));
    assert!(second.contains("line 3") && second.contains("line 4"));
    assert!(second.contains("2 earlier lines left out"), "{second}");

    // The originals stay in the transcript; the run reports where the raw part now starts, for
    // later runs (the supervisor records it): the window's lines are ordinals 1 to 6, the raw
    // part began at 3 and now begins at 5.
    let items = report.transcript.items();
    assert!(
        items
            .iter()
            .any(|i| matches!(i, Item::Trim(t) if t.lines == 2))
    );
    assert_eq!(report.cut, Some(5));
}

#[tokio::test]
async fn a_stated_limit_and_size_cut_to_half_the_room_at_once() {
    // Four raw lines of about 15 tokens each: 60 shown. The request is 20 over a 1000-token
    // limit, so 40 fit beside the rest, and half of that (one line) is kept.
    let h = harness(vec![too_long(Some(1000), Some(1020)), reply_ok(say("hi"))]);
    summarized_and_raw(&h);
    let report = run_once(&h, addressed(1, 106)).await;
    assert_eq!(report.end, RunEnd::Delivered);
    let second = format!("{:?}", h.fake.recorded()[1].conversation);
    assert!(
        !second.contains("line 3") && second.contains("line 4"),
        "{second}"
    );
    assert_eq!(report.cut, Some(6));
}

#[tokio::test]
async fn cutting_halves_again_until_the_raw_part_is_gone_and_then_the_run_ends() {
    let h = harness(vec![
        too_long(None, None),
        too_long(None, None),
        too_long(None, None),
        too_long(None, None),
        reply_ok(say("never")),
    ]);
    summarized_and_raw(&h);
    let report = run_once(&h, addressed(1, 106)).await;
    assert_eq!(report.end, RunEnd::ModelError);
    assert!(matches!(
        report.error,
        Some(LlmError::ContextTooLong { .. })
    ));
    // Four lines: two left out, then one more, then the last; the fourth rejection has nothing
    // left to cut.
    assert_eq!(h.fake.recorded().len(), 4);
    assert_eq!(report.cut, Some(7), "every raw line left out");

    // Without a raw part there is nothing to cut at all.
    let h = harness(vec![too_long(None, None)]);
    h.world.say(1, 1, "hello bot");
    h.world.set_raw(1);
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::ModelError);
    assert_eq!(h.fake.recorded().len(), 1);
    assert_eq!(report.cut, None);
}

#[tokio::test]
async fn older_batches_are_shown_as_their_summaries_from_the_first_request() {
    let h = harness(vec![reply_ok(say("hi"))]);
    for text in ["old one", "old two", "recent", "hello bot"] {
        h.world.say(1, 1, text);
    }
    h.world.set_recaps(vec![qbot_agent::Recap {
        lines: 0..2,
        text: "they argued about lunch".into(),
    }]);
    let report = run_once(&h, addressed(1, 103)).await;
    assert_eq!(report.end, RunEnd::Delivered);

    let recorded = h.fake.recorded();
    assert_eq!(recorded.len(), 1, "no error was needed to apply the policy");
    let seen = format!("{:?}", recorded[0].conversation);
    assert!(seen.contains("argued about lunch"), "{seen}");
    assert!(!seen.contains("old one") && !seen.contains("old two"));
    assert!(seen.contains("recent") && seen.contains("hello bot"));

    // The summarized lines are still in the transcript, hidden behind the summary.
    let items = report.transcript.items();
    assert!(
        items
            .iter()
            .any(|i| matches!(i, Item::Chat(c) if c.lines().iter().any(|l| l.text == "old one")))
    );
    assert_eq!(
        items
            .iter()
            .filter(|i| matches!(i, Item::Summary(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn text_without_a_tool_call_is_pointed_out_once_and_the_next_turn_must_call_a_tool() {
    let h = harness(vec![
        reply_ok(FakeReply::new().text("sure, see you at eight")),
        reply_ok(say("sure, see you at eight")),
    ]);
    h.world.set_undelivered_note("Your text was not delivered.");
    h.world.say(1, 1, "are we meeting tonight?");
    let report = run_once(&h, addressed(1, 101)).await;

    assert_eq!(report.end, RunEnd::Delivered);
    assert_eq!(h.world.sent().len(), 1, "the reply reached the group");
    let recorded = h.fake.recorded();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].tool_choice, qbot_llm::ToolChoice::Auto);
    assert_eq!(
        recorded[1].tool_choice,
        qbot_llm::ToolChoice::Required,
        "the follow-up turn must call a tool"
    );
    assert!(
        format!("{:?}", recorded[1].conversation).contains("Your text was not delivered."),
        "the model is told why"
    );
}

#[tokio::test]
async fn a_blank_response_without_calls_is_plain_silence() {
    let (h, report) = run_script(vec![FakeReply::new().text("  ")]).await;
    assert_eq!((report.end, report.rejected), (RunEnd::Completed, 0));
    assert_eq!(h.fake.recorded().len(), 1, "no note");
}

#[tokio::test]
async fn a_provider_that_forces_tools_only_without_reasoning_keeps_reasoning_off_afterwards() {
    use qbot_llm::{ForcedToolChoice, ReasoningEffort};
    let fake = qbot_llm::fake::FakeProvider::new(vec![
        reply_ok(FakeReply::new().text("the answer, as text")),
        reply_ok(FakeReply::new().call("echo", json!({ "text": "x" }))),
        reply_ok(say("the answer")),
    ])
    .forced_tool_choice(ForcedToolChoice::WithoutReasoning);
    let h = harness_from(fake, RunLimits::default(), 4);
    h.world.set_undelivered_note("Your text was not delivered.");
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!(report.end, RunEnd::Delivered);
    let reasoning: Vec<_> = h.fake.recorded().iter().map(|r| r.reasoning).collect();
    assert_eq!(
        reasoning,
        [
            ReasoningEffort::Low,
            ReasoningEffort::Off,
            ReasoningEffort::Off
        ],
        "off for the forced turn and for the rest of the run"
    );
}

/// A tool that asks a model itself, as recall asks the embedder and web search the search
/// provider.
struct Ask(Arc<qbot_llm::fake::FakeProvider>);

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct AskArgs {}

#[async_trait::async_trait]
impl qbot_agent::Tool for Ask {
    type Args = AskArgs;
    const NAME: &'static str = "ask";
    fn description(&self) -> String {
        "Ask another model".into()
    }
    fn effect(&self) -> qbot_agent::Effect {
        qbot_agent::Effect::Read
    }
    async fn call(
        &self,
        _cx: &qbot_agent::ToolCx<'_>,
        _args: AskArgs,
    ) -> Result<qbot_agent::ToolOutput, qbot_agent::ToolError> {
        let conversation =
            qbot_llm::Conversation::new(vec![ConvItem::Message(qbot_llm::Message {
                role: qbot_llm::Role::User,
                content: vec![Content::Text("q".into())],
            })]);
        let request = qbot_llm::Request {
            conversation: &conversation,
            tools: &[],
            tool_choice: qbot_llm::ToolChoice::Auto,
            parallel_tool_calls: false,
            reasoning: qbot_llm::ReasoningEffort::Off,
            media: None,
        };
        self.0.respond(request).await.unwrap();
        Ok(qbot_agent::ToolOutput::text("asked"))
    }
}

#[tokio::test]
async fn provider_calls_a_tool_makes_are_attributed_to_the_run_and_its_turn() {
    let h = harness(vec![
        reply_ok(FakeReply::new().call("echo", json!({"text": "a"}))),
        reply_ok(FakeReply::new().call("ask", json!({}))),
        reply_ok(say("done")),
    ]);
    let inner = Arc::new(
        qbot_llm::fake::FakeProvider::new([Step::Reply(FakeReply::new().text("answer"))])
            .with_meter(h.meter.clone()),
    );
    let tools = tool_set(&h.world, &h.order, 4).with(Ask(inner)).unwrap();
    let h = Harness {
        deps: Arc::new(qbot_agent::RunDeps {
            provider: h.deps.provider.clone(),
            tools,
            archive: h.deps.archive.clone(),
            log: h.deps.log.clone(),
            sink: h.deps.sink.clone(),
            renderer: h.deps.renderer.clone(),
            clock: h.deps.clock.clone(),
            limits: h.deps.limits,
            reasoning: h.deps.reasoning,
            media: None,
        }),
        ..h
    };
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    let turns: Vec<_> = h
        .meter
        .calls()
        .iter()
        .map(|c| {
            let by = c.attribution.expect("attributed");
            assert_eq!(by.run, Some(report.run));
            by.turn
        })
        .collect();
    // Three model turns, and the tool's own call during the second.
    assert_eq!(turns, [Some(1), Some(2), Some(2), Some(3)]);
}

#[tokio::test]
async fn a_tool_call_the_provider_could_not_read_ends_the_run() {
    // The adapter asks again by itself; what still comes back unreadable is a model error.
    let h = harness(vec![
        Step::Fail(LlmError::MalformedCall(
            "send_messages arguments are not JSON".into(),
        )),
        reply_ok(say("hi")),
    ]);
    h.world.say(1, 1, "hello");
    let report = run_once(&h, addressed(1, 101)).await;
    assert_eq!((report.end, report.sends), (RunEnd::ModelError, 0));
    assert_eq!(h.meter.calls().len(), 1, "the run does not repeat the call");
}
