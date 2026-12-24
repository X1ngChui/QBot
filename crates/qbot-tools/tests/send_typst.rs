#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use qbot_agent::{DeliveryError, Drawing, OutSegment};
use qbot_context::{ErrorKind, Outcome, RefusalReason, RunEnd};
use qbot_llm::fake::FakeReply;
use serde_json::json;

fn picture(source: &str) -> OutSegment {
    OutSegment::Drawing(Drawing {
        png: source.as_bytes().to_vec(),
        source: source.to_owned(),
    })
}

fn draw(source: &str) -> FakeReply {
    call("send_typst", json!({ "source": source }))
}

#[tokio::test]
async fn a_picture_goes_out_as_one_message_that_may_quote_one() {
    let r = rig(vec![]);
    let hello = r.world.say(2, 2, "what is the formula?");
    r.fake.push(reply(
        call(
            "send_typst",
            json!({ "source": "$ x $", "reply_to": hello.message.get() }),
        )
        .call("end_turn", json!({})),
    ));
    let report = r.ask(1, 1, "show it").await;
    assert_eq!((report.end, report.turns), (RunEnd::Delivered, 1));
    assert_eq!(
        r.world.sent(),
        [vec![OutSegment::Reply(hello.message), picture("$ x $")]]
    );
    let result = &r.last_run_results()[0];
    assert!(
        text_of(result).starts_with("sent [msg:"),
        "{}",
        text_of(result)
    );
    // Later runs read the source.
    assert_eq!(
        r.world.lines().last().unwrap().text,
        format!("[reply:{}][typst]\n    $ x $", hello.message.get())
    );
}

#[tokio::test]
async fn a_message_the_run_has_not_seen_cannot_be_quoted() {
    let r = rig(vec![]);
    r.fake.push(reply(call(
        "send_typst",
        json!({ "source": "$ x $", "reply_to": 77 }),
    )));
    r.fake.push(done());
    r.ask(1, 1, "show it").await;
    assert!(r.world.sent().is_empty());
    assert_eq!(
        r.last_run_results()[0].outcome,
        Outcome::Refused(RefusalReason::NotAllowed)
    );
}

#[tokio::test]
async fn a_source_that_does_not_compile_sends_nothing_and_keeps_the_run_going() {
    let r = rig(vec![]);
    // Text and picture in one turn, with the end: the text goes out, the picture does not.
    r.fake.push(reply(
        call("send_messages", send("here it is"))
            .call("send_typst", json!({ "source": "#bad" }))
            .call("end_turn", json!({})),
    ));
    r.fake
        .push(reply(draw("$ x $").call("end_turn", json!({}))));
    let report = r.ask(1, 1, "show it").await;
    assert_eq!(
        (report.end, report.turns, report.sends),
        (RunEnd::Delivered, 2, 2)
    );
    assert_eq!(
        r.world.sent(),
        [
            vec![OutSegment::Text("here it is".into())],
            vec![picture("$ x $")]
        ]
    );
    let results = r.last_run_results();
    assert_eq!(
        results[1].outcome,
        Outcome::Error(ErrorKind::InvalidArguments)
    );
    let told = text_of(&results[1]);
    assert!(
        told.contains("nothing was sent")
            && told.contains("line 1: unknown variable: bad (hint: if you meant text"),
        "{told}"
    );
    assert!(
        text_of(&results[2]).contains("send_typst"),
        "why it goes on"
    );
}

#[tokio::test]
async fn pictures_and_text_share_the_message_limit() {
    // The rig allows four messages a run.
    let r = rig(vec![]);
    r.fake.push(reply(
        call("send_messages", json!({ "messages": ["a", "b", "c"] }))
            .call("send_typst", json!({ "source": "one" }))
            .call("send_typst", json!({ "source": "two" }))
            .call("send_messages", send("d")),
    ));
    r.fake.push(done());
    let report = r.ask(1, 1, "talk").await;
    assert_eq!(report.sends, 4);
    assert_eq!(r.world.sent()[3], [picture("one")]);
    let results = r.last_run_results();
    assert_eq!(
        results[2].outcome,
        Outcome::Refused(RefusalReason::LimitReached)
    );
    assert_eq!(results[3].outcome, Outcome::Skipped);
}

#[tokio::test]
async fn a_picture_that_fails_to_send_is_reported_like_text() {
    for (error, says, counted, outcome) in [
        (
            DeliveryError::Rejected("muted".into()),
            "muted",
            0,
            ErrorKind::Execution,
        ),
        (
            DeliveryError::Unconfirmed("no echo".into()),
            "do not send it again",
            1,
            ErrorKind::Execution,
        ),
        (
            DeliveryError::Unavailable("gateway down".into()),
            "gateway down",
            0,
            ErrorKind::Unavailable,
        ),
    ] {
        let r = rig(vec![]);
        r.world.fail_next_send(error);
        r.fake
            .push(reply(draw("$ x $").call("end_turn", json!({}))));
        r.fake.push(done());
        let report = r.ask(1, 1, "show it").await;
        let result = &r.last_run_results()[0];
        assert_eq!(result.outcome, Outcome::Error(outcome));
        assert!(text_of(result).contains(says), "{}", text_of(result));
        assert_eq!((report.sends, report.turns), (counted, 2));
    }
}

fn say_text(turn: FakeReply, text: &str) -> FakeReply {
    turn.call("send_messages", send(text))
}

#[tokio::test]
async fn a_failed_picture_holds_back_the_text_after_it_and_the_retry_sends_both_once_in_order() {
    let r = rig(vec![]);
    let both = |source| say_text(draw(source), "as the picture shows").call("end_turn", json!({}));
    r.fake.push(reply(both("#bad")));
    r.fake.push(reply(both("$ x $")));
    let report = r.ask(1, 1, "prove it").await;
    assert_eq!((report.end, report.turns), (RunEnd::Delivered, 2));
    assert_eq!(
        r.world.sent(),
        [
            vec![picture("$ x $")],
            vec![OutSegment::Text("as the picture shows".into())]
        ]
    );
    let results = r.last_run_results();
    assert_eq!(
        results[0].outcome,
        Outcome::Error(ErrorKind::InvalidArguments)
    );
    assert_eq!(results[1].outcome, Outcome::Skipped);
    let skipped = text_of(&results[1]);
    assert!(
        skipped.contains("not executed")
            && skipped.contains("call 1 of the same response (send_typst)"),
        "{skipped}"
    );
    // The run goes on because of the call that failed, not because of the one it held back.
    let end = text_of(&results[2]);
    assert!(
        end.contains("send_typst") && !end.contains("send_messages"),
        "{end}"
    );
}

#[tokio::test]
async fn whatever_write_fails_the_later_ones_are_skipped_and_the_earlier_ones_stand() {
    let cancel = |turn: FakeReply| turn.call("cancel_task", json!({ "id": 99 }));
    let unknown = |turn: FakeReply| turn.call_undeclared("send_sticker", json!({}));
    for fail in [&cancel as &dyn Fn(FakeReply) -> FakeReply, &unknown] {
        let r = rig(vec![]);
        let turn = say_text(fail(say_text(FakeReply::new(), "before")), "after");
        r.fake.push(reply(say_text(turn, "later still")));
        r.fake.push(done());
        r.ask(1, 1, "do it").await;
        assert_eq!(texts(&r), ["before"]);
        let results = r.last_run_results();
        assert_eq!(results[0].outcome, Outcome::Ok);
        assert!(!matches!(
            results[1].outcome,
            Outcome::Ok | Outcome::Skipped
        ));
        for skipped in &results[2..4] {
            assert_eq!(skipped.outcome, Outcome::Skipped);
            assert!(
                text_of(skipped).contains("call 2 of the same response"),
                "{}",
                text_of(skipped)
            );
        }
    }
}

#[tokio::test]
async fn an_unconfirmed_send_stops_the_writes_and_still_warns_against_sending_it_again() {
    let r = rig(vec![]);
    r.world
        .fail_next_send(DeliveryError::Unconfirmed("no echo".into()));
    r.fake
        .push(reply(say_text(say_text(FakeReply::new(), "one"), "two")));
    r.fake.push(done());
    r.ask(1, 1, "talk").await;
    assert!(r.world.sent().is_empty());
    let results = r.last_run_results();
    assert!(text_of(&results[0]).contains("do not send it again"));
    assert_eq!(results[1].outcome, Outcome::Skipped);
}

#[tokio::test]
async fn a_failed_lookup_stops_nothing() {
    let r = rig(vec![]);
    let lookups = call("search_history", json!({ "query": "(" })).call("list_tasks", json!({}));
    r.fake.push(reply(say_text(lookups, "hello")));
    r.fake.push(done());
    r.ask(1, 1, "talk").await;
    let results = r.last_run_results();
    assert_ne!(results[0].outcome, Outcome::Ok);
    assert_eq!(results[1].outcome, Outcome::Ok);
    assert_eq!(results[2].outcome, Outcome::Ok);
    assert_eq!(texts(&r), ["hello"]);
}

#[test]
fn the_reference_is_part_of_the_tool_text() {
    let tool =
        qbot_tools::SendTypst::new(rig(vec![]).world.clone(), 4, std::sync::Arc::new(Sketch));
    let source = &qbot_agent::Tool::parameters(&tool)[0].1;
    assert!(source.ends_with(qbot_wording::TYPST_REFERENCE), "{source}");
}
