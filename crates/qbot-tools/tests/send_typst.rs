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
    for refused in &r.last_run_results()[2..] {
        assert_eq!(
            refused.outcome,
            Outcome::Refused(RefusalReason::LimitReached)
        );
    }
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
