#![allow(clippy::unwrap_used, clippy::expect_used)]

//! A simulated NapCat talking to the real gateway, pipeline, supervisor, run loop and
//! `send_messages` tool. Only the database (archive, run log) and the model are stand-ins.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use qbot_agent::sim::{MemorySink, SimWorld, renderer};
use qbot_agent::{
    Archive, ContextSource, Delivery, DeliveryError, EnvError, GroupPolicy, OutSegment, RunDeps,
    RunLimits, RunLog, Supervisor, SupervisorConfig, ToolSet,
};
use qbot_context::{ChatLine, RunEnd, Speaker};
use qbot_core::{AccountId, GroupId, MemberNo, MessageId, SystemClock};
use qbot_gateway::bridge::Bridge;
use qbot_gateway::delivery::{DeliveryTimeouts, OneBotDelivery};
use qbot_gateway::echo::EchoBoard;
use qbot_gateway::intake::{Incoming, Intake, Stored};
use qbot_gateway::pipeline::{CommandRequest, Commands, Pipeline, PipelineConfig};
use qbot_gateway::server::{GatewayServer, serve};
use qbot_gateway::trigger::Nicknames;
use qbot_llm::ReasoningEffort;
use qbot_llm::fake::{FakeProvider, FakeReply, Step};
use qbot_tools::{EndTurn, SendMessages, SendTypst, TypesetError, Typesetter};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

const BOT: i64 = 100;
const GROUP: i64 = 900;

#[derive(Default)]
struct MemoryIntake {
    lines: Mutex<Vec<Incoming>>,
    /// Make replacing a picture fail.
    fail_pictures: Mutex<bool>,
}

#[async_trait]
impl Intake for MemoryIntake {
    async fn append(&self, line: Incoming) -> Result<Stored, EnvError> {
        let mut lines = self.lines.lock().unwrap();
        if lines.iter().any(|l| {
            l.group == line.group
                && match (l.platform_seq, line.platform_seq) {
                    (Some(a), Some(b)) => a == b,
                    (None, None) => l.message == line.message,
                    _ => false,
                }
        }) {
            return Ok(Stored::Duplicate);
        }
        let speaker = line.author.map_or(Speaker::Bot, |account| Speaker::Member {
            account,
            number: MemberNo::new(1),
        });
        let stored = ChatLine {
            message: line.message,
            speaker,
            at: line.at,
            text: line.text.clone(),
        };
        lines.push(line);
        let ordinal = lines.len() as u64;
        Ok(Stored::New {
            line: stored,
            ordinal,
        })
    }

    async fn quoted_author(
        &self,
        group: GroupId,
        message: MessageId,
    ) -> Result<Option<Option<AccountId>>, EnvError> {
        Ok(self
            .lines
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|l| l.group == group && l.message == message)
            .map(|l| l.author))
    }

    async fn recall(
        &self,
        group: GroupId,
        message: MessageId,
        author: Option<AccountId>,
    ) -> Result<bool, EnvError> {
        let mut lines = self.lines.lock().unwrap();
        let Some(line) = lines
            .iter_mut()
            .rev()
            .find(|l| l.group == group && l.message == message && l.author == author)
        else {
            return Ok(false);
        };
        line.text = qbot_core::marker::RECALLED.to_owned();
        line.media.clear();
        Ok(true)
    }

    async fn replace_own_picture(
        &self,
        group: GroupId,
        ordinal: u64,
        replacement: &str,
    ) -> Result<Option<String>, EnvError> {
        if *self.fail_pictures.lock().unwrap() {
            return Err(EnvError("the database is away".into()));
        }
        let mut lines = self.lines.lock().unwrap();
        let line = &mut lines[ordinal as usize - 1];
        assert!(line.group == group && line.author.is_none());
        let Some(text) = qbot_core::marker::fill(&line.text, "image", 0, replacement) else {
            return Ok(None);
        };
        line.text = text.clone();
        line.media.clear();
        Ok(Some(text))
    }
}

/// A typesetter whose picture is the source's bytes.
struct Sketch;

#[async_trait]
impl Typesetter for Sketch {
    async fn draw(&self, source: &str) -> Result<Vec<u8>, TypesetError> {
        Ok(source.as_bytes().to_vec())
    }
}

#[derive(Default)]
struct RecordedCommands(Mutex<Vec<CommandRequest>>);

#[async_trait]
impl Commands for RecordedCommands {
    fn recognizes(&self, word: &str) -> bool {
        word == "/ping"
    }
    async fn run(&self, request: CommandRequest) {
        self.0.lock().unwrap().push(request);
    }
}

struct Rig {
    url: String,
    world: Arc<SimWorld>,
    intake: Arc<MemoryIntake>,
    commands: Arc<RecordedCommands>,
    delivery: Arc<OneBotDelivery>,
    fake: Arc<FakeProvider>,
    cancel: CancellationToken,
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn rig(script: Vec<Step>) -> Rig {
    rig_with(script, Duration::from_secs(5)).await
}

async fn rig_with(script: Vec<Step>, echo: Duration) -> Rig {
    rig_full(script, echo, 0.0).await
}

async fn rig_full(script: Vec<Step>, echo: Duration, spontaneous_chance: f64) -> Rig {
    let group = GroupId::new(GROUP).unwrap();
    let world = SimWorld::new(group);
    let bridge = Arc::new(Bridge::new());
    let echoes = Arc::new(EchoBoard::new());
    let timeouts = DeliveryTimeouts {
        action: Duration::from_secs(5),
        echo,
    };
    let intake = Arc::new(MemoryIntake::default());
    let delivery = Arc::new(OneBotDelivery::new(
        bridge.clone(),
        echoes.clone(),
        intake.clone(),
        timeouts,
    ));
    let fake = Arc::new(FakeProvider::new(script));
    let deps = Arc::new(RunDeps {
        provider: fake.clone(),
        tools: ToolSet::new()
            .with(SendMessages::new(delivery.clone(), 4))
            .unwrap()
            .with(SendTypst::new(delivery.clone(), 4, Arc::new(Sketch)))
            .unwrap()
            .with(EndTurn)
            .unwrap(),
        archive: world.clone() as Arc<dyn Archive>,
        log: world.clone() as Arc<dyn RunLog>,
        sink: MemorySink::new(),
        renderer: renderer(),
        clock: Arc::new(SystemClock),
        limits: RunLimits::default(),
        reasoning: ReasoningEffort::Low,
        media: None,
    });
    let supervisor = Arc::new(Supervisor::new(
        SupervisorConfig {
            capacity: 8,
            concurrency: 4,
            reply_deadline: Duration::from_secs(30),
        },
        deps,
        world.clone() as Arc<dyn ContextSource>,
        world.clone() as Arc<dyn GroupPolicy>,
    ));
    let commands = Arc::new(RecordedCommands::default());
    let pipeline = Arc::new(Pipeline::new(
        PipelineConfig {
            bot: AccountId::new(BOT).unwrap(),
            spontaneous_chance,
            echo_keep: echo,
            forward_max_lines: 30,
        },
        intake.clone(),
        commands.clone(),
        supervisor,
        Nicknames::new(&["Bobo"]),
        echoes,
    ));
    let cancel = CancellationToken::new();
    let server = GatewayServer {
        pipeline,
        bridge,
        bot: AccountId::new(BOT).unwrap(),
        access_token: Some("sesame".into()),
        path: "/onebot/v11/ws".into(),
        cancel: cancel.clone(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/onebot/v11/ws", listener.local_addr().unwrap());
    tokio::spawn(serve(listener, server, cancel.clone()));
    Rig {
        url,
        world,
        intake,
        commands,
        delivery,
        fake,
        cancel,
    }
}

async fn connect(
    rig: &Rig,
    token: Option<&str>,
) -> Result<Client, tokio_tungstenite::tungstenite::Error> {
    let mut request = rig.url.clone().into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-self-id", BOT.to_string().parse().unwrap());
    if let Some(token) = token {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
    }
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(client, _)| client)
}

fn group_message(id: i64, user: i64, segments: Value) -> Message {
    Message::text(
        json!({"post_type": "message", "message_type": "group", "time": 1_700_000_000, "self_id": BOT,
               "user_id": user, "group_id": GROUP, "message_id": id, "message": segments})
        .to_string(),
    )
}

async fn next_action(client: &mut Client) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(5), client.next())
        .await
        .expect("an action in time")
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

async fn settle(rig: &Rig) {
    for _ in 0..200 {
        if let Some(run) = rig.world.logged_runs().first().copied()
            && rig.world.summary(run).is_some()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the run did not finish");
}

fn send_script(text: &str) -> Vec<Step> {
    vec![Step::Reply(
        FakeReply::new()
            .call("send_messages", json!({ "messages": [text] }))
            .call("end_turn", json!({})),
    )]
}

#[tokio::test(flavor = "multi_thread")]
async fn an_at_runs_the_agent_and_its_send_round_trips_through_the_platform() {
    let rig = rig(send_script("hello there")).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();

    napcat
        .send(group_message(
            1,
            200,
            json!([{"type": "at", "data": {"qq": BOT.to_string()}}, {"type": "text", "data": {"text": " hi"}}]),
        ))
        .await
        .unwrap();

    let action = next_action(&mut napcat).await;
    assert_eq!(action["action"], "send_group_msg");
    assert_eq!(action["params"]["group_id"], GROUP);
    assert_eq!(
        action["params"]["message"][0],
        json!({"type": "text", "data": {"text": "hello there"}})
    );

    // The platform accepts the send, then reports the bot's own message.
    let echo = action["echo"].as_str().unwrap();
    napcat
        .send(Message::text(
            json!({"status": "ok", "retcode": 0, "data": {"message_id": 9001}, "echo": echo})
                .to_string(),
        ))
        .await
        .unwrap();
    napcat
        .send(Message::text(
            json!({"post_type": "message_sent", "message_type": "group", "time": 1_700_000_001, "self_id": BOT,
                   "user_id": BOT, "group_id": GROUP, "message_id": 9001,
                   "message": [{"type": "text", "data": {"text": "hello there"}}]})
            .to_string(),
        ))
        .await
        .unwrap();

    settle(&rig).await;
    let run = rig.world.logged_runs()[0];
    let summary = rig.world.summary(run).unwrap();
    assert_eq!(summary.sends, 1);
    let texts: Vec<String> = rig
        .intake
        .lines
        .lock()
        .unwrap()
        .iter()
        .map(|l| l.text.clone())
        .collect();
    assert_eq!(texts, ["[at:bot] hi", "hello there"]);
    rig.cancel.cancel();
}

/// The platform accepts the send and reports the bot's own message back with `segments`.
async fn ack_and_echo(napcat: &mut Client, action: &Value, id: i64, segments: Value) {
    let echo = action["echo"].as_str().unwrap();
    napcat
        .send(Message::text(
            json!({"status": "ok", "retcode": 0, "data": {"message_id": id}, "echo": echo})
                .to_string(),
        ))
        .await
        .unwrap();
    napcat
        .send(Message::text(
            json!({"post_type": "message_sent", "message_type": "group", "time": 1_700_000_001, "self_id": BOT,
                   "user_id": BOT, "group_id": GROUP, "message_id": id, "message": segments})
            .to_string(),
        ))
        .await
        .unwrap();
}

/// Ask for a picture, let NapCat answer `echo_first` or not, and return the frame it was asked to
/// send with the archived line.
async fn picture_round(source: &str, echo_first: bool, fail: bool) -> (Value, String, String) {
    let rig = rig(vec![]).await;
    *rig.intake.fail_pictures.lock().unwrap() = fail;
    // The rig's run reads its own simulated chat, so the quoted message is there too.
    let quoted = rig.world.say(200, 200, "the formula please");
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    let quoted = quoted.message.get();
    rig.fake.push(Step::Reply(
        FakeReply::new()
            .call(
                "send_typst",
                json!({ "source": source, "reply_to": quoted }),
            )
            .call("end_turn", json!({})),
    ));
    napcat
        .send(group_message(
            1,
            200,
            json!([{"type": "at", "data": {"qq": BOT.to_string()}}, {"type": "text", "data": {"text": " the formula"}}]),
        ))
        .await
        .unwrap();
    let action = next_action(&mut napcat).await;
    let segments = json!([
        {"type": "reply", "data": {"id": quoted.to_string()}},
        {"type": "image", "data": {"file": "ABC.png", "url": "https://example.org/abc", "summary": ""}}
    ]);
    let echo = Message::text(
        json!({"post_type": "message_sent", "message_type": "group", "time": 1_700_000_001, "self_id": BOT,
               "user_id": BOT, "group_id": GROUP, "message_id": 9001, "message": segments})
        .to_string(),
    );
    let ack = Message::text(
        json!({"status": "ok", "retcode": 0, "data": {"message_id": 9001}, "echo": action["echo"]})
            .to_string(),
    );
    let (first, second) = if echo_first { (echo, ack) } else { (ack, echo) };
    napcat.send(first).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    napcat.send(second).await.unwrap();
    settle(&rig).await;
    let run = rig.world.logged_runs()[0];
    let summary = rig.world.summary(run).unwrap();
    assert_eq!(
        (summary.end, summary.sends, summary.turns),
        (RunEnd::Delivered, 1, 1),
        "sent, whatever became of its line"
    );
    let line = rig.intake.lines.lock().unwrap().last().unwrap().clone();
    rig.cancel.cancel();
    (action, line.text, quoted.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drawn_picture_is_sent_inline_and_its_line_keeps_the_source_whichever_answer_is_first() {
    use base64::Engine;
    let source = "= Area\n#table(columns: 2, [a], [b])\n$ x_1 $";
    for echo_first in [true, false] {
        let (action, line, quoted) = picture_round(source, echo_first, false).await;
        let sent = &action["params"]["message"];
        assert_eq!(sent[0]["type"], "reply");
        let file = sent[1]["data"]["file"].as_str().unwrap();
        let png = base64::engine::general_purpose::STANDARD
            .decode(file.strip_prefix("base64://").unwrap())
            .unwrap();
        assert_eq!(png, source.as_bytes(), "the bytes, not a path");
        assert_eq!(
            line,
            format!(
                "[reply:{quoted}][typst]\n    = Area\n    #table(columns: 2, [a], [b])\n    $ x_1 $"
            ),
            "echo first: {echo_first}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_whose_source_cannot_be_kept_was_still_sent() {
    let (_, line, quoted) = picture_round("$ x $", false, true).await;
    assert_eq!(line, format!("[reply:{quoted}][image]"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dice_roll_is_requested_without_a_result_and_the_run_continues_from_the_platforms() {
    let rig = rig(vec![
        // A numbered marker is refused before anything reaches the platform...
        Step::Reply(FakeReply::new().call("send_messages", json!({ "messages": ["[dice:6]"] }))),
        // ...so the model asks the platform to roll and waits for what it came up with...
        Step::Reply(FakeReply::new().call("send_messages", json!({ "messages": ["[dice]"] }))),
        // ...and reacts to it.
        Step::Reply(
            FakeReply::new()
                .call("send_messages", json!({ "messages": ["two, you win"] }))
                .call("end_turn", json!({})),
        ),
    ])
    .await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            200,
            json!([{"type": "at", "data": {"qq": BOT.to_string()}}, {"type": "text", "data": {"text": " roll, odd I win"}}]),
        ))
        .await
        .unwrap();

    // The first action the platform sees is the bare request: no result in it.
    let roll = next_action(&mut napcat).await;
    assert_eq!(roll["action"], "send_group_msg");
    assert_eq!(
        roll["params"]["message"],
        json!([{"type": "dice", "data": {}}])
    );
    // The platform rolls a 2, whatever the model would have liked.
    ack_and_echo(
        &mut napcat,
        &roll,
        9001,
        json!([{"type": "dice", "data": {"result": "2"}}]),
    )
    .await;

    let reaction = next_action(&mut napcat).await;
    assert_eq!(
        reaction["params"]["message"][0]["data"]["text"],
        "two, you win"
    );
    ack_and_echo(
        &mut napcat,
        &reaction,
        9002,
        reaction["params"]["message"].clone(),
    )
    .await;
    settle(&rig).await;

    let requests = rig.fake.recorded();
    let seen = |i: usize| format!("{:?}", requests[i].conversation);
    assert!(
        seen(1).contains("cannot choose the result"),
        "the refused marker is explained"
    );
    assert!(!seen(1).contains("result:6"));
    assert!(
        seen(2).contains("sent [msg:9001] [dice result:2]"),
        "the follow-up turn sees the platform's roll: {}",
        seen(2)
    );
    let archived: Vec<String> = rig
        .intake
        .lines
        .lock()
        .unwrap()
        .iter()
        .map(|l| l.text.clone())
        .collect();
    assert_eq!(
        archived,
        [
            "[at:bot] roll, odd I win",
            "[dice result:2]",
            "two, you win"
        ]
    );
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn nicknames_trigger_but_blocked_members_and_plain_chatter_do_not() {
    let rig = rig(send_script("hi")).await;
    rig.world.block(300);
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();

    napcat
        .send(group_message(
            1,
            200,
            json!([{"type": "text", "data": {"text": "just chatting"}}]),
        ))
        .await
        .unwrap();
    napcat
        .send(group_message(
            2,
            300,
            json!([{"type": "text", "data": {"text": "hey bobo, answer me"}}]),
        ))
        .await
        .unwrap();
    // A redelivered event must not start a second run or a second line.
    napcat
        .send(group_message(
            2,
            300,
            json!([{"type": "text", "data": {"text": "hey bobo, answer me"}}]),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        rig.world.logged_runs().is_empty(),
        "no run for chatter or for a blocked member"
    );
    assert_eq!(
        rig.intake.lines.lock().unwrap().len(),
        2,
        "both lines are archived; the duplicate is not"
    );

    napcat
        .send(group_message(
            3,
            200,
            json!([{"type": "text", "data": {"text": "BOBO are you there"}}]),
        ))
        .await
        .unwrap();
    let action = next_action(&mut napcat).await;
    assert_eq!(action["action"], "send_group_msg");
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_recognised_exactly_and_never_reach_the_agent() {
    let rig = rig(send_script("unused")).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            200,
            json!([{"type": "text", "data": {"text": "/ping  one two "}}, {"type": "at", "data": {"qq": "300"}}, {"type": "at", "data": {"qq": BOT.to_string()}}]),
        ))
        .await
        .unwrap();
    napcat
        .send(group_message(
            2,
            200,
            json!([{"type": "text", "data": {"text": "/PING"}}]),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = rig.commands.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "only the exact lower-case word is a command");
    assert_eq!(seen[0].word, "/ping");
    assert_eq!(seen[0].args, "one two");
    assert_eq!(
        seen[0].mentions.iter().map(|a| a.get()).collect::<Vec<_>>(),
        [300],
        "the bot is not a mention target"
    );
    assert!(rig.world.logged_runs().is_empty());
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_need_the_token_and_the_right_account() {
    let rig = rig(vec![]).await;
    assert!(connect(&rig, None).await.is_err());
    assert!(connect(&rig, Some("wrong")).await.is_err());
    assert!(connect(&rig, Some("sesame")).await.is_ok());
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_without_a_connection_or_after_a_rejection_reports_why() {
    let rig = rig_with(vec![], Duration::from_millis(300)).await;
    let group = GroupId::new(GROUP).unwrap();
    let nowhere = rig
        .delivery
        .send(group, vec![OutSegment::Text("x".into())])
        .await;
    assert!(
        matches!(nowhere, Err(DeliveryError::Unavailable(_))),
        "{nowhere:?}"
    );

    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    let delivery = rig.delivery.clone();
    let send = tokio::spawn(async move { delivery.send(group, vec![OutSegment::Dice]).await });
    let action = next_action(&mut napcat).await;
    assert_eq!(
        action["params"]["message"][0],
        json!({"type": "dice", "data": {}})
    );
    napcat
        .send(Message::text(json!({"status": "failed", "retcode": 1200, "wording": "bot is muted", "echo": action["echo"]}).to_string()))
        .await
        .unwrap();
    assert_eq!(
        send.await.unwrap(),
        Err(DeliveryError::Rejected("bot is muted".into()))
    );

    // Accepted but never reported back.
    let delivery = rig.delivery.clone();
    let send = tokio::spawn(async move {
        delivery
            .send(group, vec![OutSegment::Text("y".into())])
            .await
    });
    let action = next_action(&mut napcat).await;
    napcat.send(Message::text(json!({"status": "ok", "retcode": 0, "data": {"message_id": 5}, "echo": action["echo"]}).to_string())).await.unwrap();
    assert!(
        matches!(send.await.unwrap(), Err(DeliveryError::Unconfirmed(_))),
        "accepted, so perhaps sent"
    );

    // The connection ends while the send waits for its answer: the action went out, so the
    // message may have been sent.
    let delivery = rig.delivery.clone();
    let send = tokio::spawn(async move {
        delivery
            .send(group, vec![OutSegment::Text("z".into())])
            .await
    });
    next_action(&mut napcat).await;
    drop(napcat);
    let lost = send.await.unwrap();
    assert!(
        matches!(lost, Err(DeliveryError::Unconfirmed(_))),
        "{lost:?}"
    );
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_received_contact_or_group_card_is_archived_as_context_only() {
    let rig = rig(vec![]).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    let card = json!({"app": "com.tencent.troopsharecard",
        "meta": {"contact": {"nickname": "Another Group", "contact": "group 7777"}}});
    napcat
        .send(group_message(
            1,
            7,
            json!([
                {"type": "contact", "data": {"type": "qq", "id": "4242"}},
                {"type": "json", "data": {"data": card.to_string()}}
            ]),
        ))
        .await
        .unwrap();
    for _ in 0..200 {
        if !rig.intake.lines.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let lines = rig.intake.lines.lock().unwrap();
    assert_eq!(lines[0].text, "[contact card][group card:Another Group]");
    assert!(
        lines[0].mentions.is_empty() && lines[0].media.is_empty(),
        "no account gets a member number and nothing is kept to fetch or address"
    );
    drop(lines);
    rig.cancel.cancel();
}

/// Whether `run`'s transcript holds the simulator's note for a spontaneous wake.
fn spontaneous(rig: &Rig, run: qbot_core::RunId) -> bool {
    rig.world.logged(run).iter().any(|(_, item)| {
        matches!(item, qbot_context::Item::Instruction(i) if i.text.contains("on your own"))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_addressed_to_no_one_can_wake_the_bot_on_its_own() {
    let rig = rig_full(
        vec![Step::Reply(FakeReply::new().text("nothing to add"))],
        Duration::from_secs(5),
        1.0,
    )
    .await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            7,
            json!([{"type": "text", "data": {"text": "nice weather today"}}]),
        ))
        .await
        .unwrap();
    settle(&rig).await;
    let runs = rig.world.logged_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        spontaneous(&rig, runs[0]),
        "a spontaneous run, not an addressed one"
    );
    assert!(
        rig.world.sent().is_empty(),
        "waking up does not force a reply"
    );
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_members_line_never_wakes_the_bot() {
    let rig = rig_full(vec![], Duration::from_secs(5), 1.0).await;
    rig.world.block(7);
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            7,
            json!([{"type": "text", "data": {"text": "buy now"}}]),
        ))
        .await
        .unwrap();
    for _ in 0..40 {
        if !rig.intake.lines.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.world.logged_runs().is_empty());
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_chance_set_unaddressed_lines_start_nothing() {
    let rig = rig(vec![]).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            7,
            json!([{"type": "text", "data": {"text": "hello all"}}]),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rig.world.logged_runs().is_empty());
    rig.cancel.cancel();
}

async fn runs_become(rig: &Rig, n: usize) {
    for _ in 0..200 {
        if rig.world.logged_runs().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {n} runs, saw {}", rig.world.logged_runs().len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_another_member_did_not_trigger_the_bot_so_it_can_roll() {
    // "@B what's for dinner?": addressed to someone, but not to the bot.
    let rig = rig_full(
        vec![Step::Reply(FakeReply::new().text("nothing to add"))],
        Duration::from_secs(5),
        1.0,
    )
    .await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            7,
            json!([{"type": "at", "data": {"qq": "8"}}, {"type": "text", "data": {"text": " what's for dinner?"}}]),
        ))
        .await
        .unwrap();
    settle(&rig).await;
    let runs = rig.world.logged_runs();
    assert_eq!(runs.len(), 1);
    assert!(spontaneous(&rig, runs[0]));
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_spontaneous_runs_are_one_per_group_and_other_runs_still_overlap_them() {
    let rig = rig_full(
        vec![
            // The spontaneous run speaks; its send is left unanswered, so it stays in flight.
            Step::Reply(
                FakeReply::new()
                    .call("send_messages", json!({ "messages": ["oh nice"] }))
                    .call("end_turn", json!({})),
            ),
            // The addressed run that starts meanwhile.
            Step::Reply(FakeReply::new().text("hello")),
        ],
        Duration::from_secs(5),
        1.0,
    )
    .await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    napcat
        .send(group_message(
            1,
            7,
            json!([{"type": "text", "data": {"text": "nice weather"}}]),
        ))
        .await
        .unwrap();
    let action = next_action(&mut napcat).await;
    assert_eq!(
        action["action"], "send_group_msg",
        "the spontaneous run is mid-send"
    );

    // Another line that did not trigger the bot: no second spontaneous run while one is under way.
    napcat
        .send(group_message(
            2,
            8,
            json!([{"type": "text", "data": {"text": "very nice"}}]),
        ))
        .await
        .unwrap();
    // A message that does trigger the bot starts its own run alongside.
    napcat
        .send(group_message(
            3,
            8,
            json!([{"type": "at", "data": {"qq": BOT.to_string()}}, {"type": "text", "data": {"text": " hi"}}]),
        ))
        .await
        .unwrap();
    runs_become(&rig, 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let runs = rig.world.logged_runs();
    assert_eq!(
        runs.len(),
        2,
        "one spontaneous run and the addressed run, overlapping"
    );
    assert!(spontaneous(&rig, runs[0]));
    assert!(
        !spontaneous(&rig, runs[1]),
        "the second is the addressed run"
    );
    assert!(
        rig.world.summary(runs[0]).is_none(),
        "the spontaneous run is still in flight while the addressed one runs"
    );
    rig.cancel.cancel();
}

/// A command sent as a reply: QQ puts the quote first and then an @ of the quoted message's
/// author. That @ is metadata of the reply; only mentions the sender chose are targets.
#[tokio::test(flavor = "multi_thread")]
async fn the_at_a_reply_inserts_is_not_a_command_target_but_chosen_mentions_are() {
    let rig = rig(send_script("unused")).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    // Alice (300) and Bob (400) each said something earlier.
    for (id, who) in [(10, 300), (11, 400)] {
        napcat
            .send(group_message(
                id,
                who,
                json!([{"type": "text", "data": {"text": "earlier"}}]),
            ))
            .await
            .unwrap();
    }
    let at = |qq: i64| json!({"type": "at", "data": {"qq": qq.to_string()}});
    let reply = json!({"type": "reply", "data": {"id": "10"}});
    let text = |t: &str| json!({"type": "text", "data": {"text": t}});
    let cases = [
        // The owner replies to Alice's message with a command: only the inserted @ of Alice.
        json!([reply, at(300), text(" /ping 2")]),
        // ... and also names Bob: Bob is the target.
        json!([reply, at(300), text(" /ping "), at(400)]),
        // ... and names Alice again on purpose: Alice is the target.
        json!([reply, at(300), text(" /ping "), at(300)]),
        // The inserted @ was deleted and Bob named right after the quote: Bob is the target.
        json!([reply, at(400), text(" /ping")]),
    ];
    for (n, segments) in cases.into_iter().enumerate() {
        napcat
            .send(group_message(20 + n as i64, 200, segments))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Commands run concurrently: order what they saw by message.
    let mut requests = rig.commands.0.lock().unwrap().clone();
    requests.sort_by_key(|r| r.message.get());
    let seen: Vec<Vec<i64>> = requests
        .iter()
        .map(|r| r.mentions.iter().map(|a| a.get()).collect())
        .collect();
    assert_eq!(seen, [vec![], vec![400], vec![300], vec![400]]);
    rig.cancel.cancel();
}

#[tokio::test]
async fn messages_are_archived_by_their_group_sequence_not_their_hashed_id() {
    let rig = rig(vec![]).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    let sequenced = |id: i64, seq: i64, text: &str| {
        Message::text(
            json!({"post_type": "message", "message_type": "group", "time": 1_700_000_000,
                   "self_id": BOT, "user_id": 7, "group_id": GROUP, "message_id": id,
                   "real_seq": seq.to_string(),
                   "message": [{"type": "text", "data": {"text": text}}]})
            .to_string(),
        )
    };
    for frame in [
        sequenced(9, 11, "one"),
        sequenced(9, 12, "two"),
        sequenced(9, 12, "two"),
        sequenced(10, 13, "end"),
    ] {
        napcat.send(frame).await.unwrap();
    }
    for _ in 0..200 {
        if rig
            .intake
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.text == "end")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let lines = rig.intake.lines.lock().unwrap();
    let archived: Vec<_> = lines
        .iter()
        .map(|l| (l.message.get(), l.platform_seq, l.text.as_str()))
        .collect();
    assert_eq!(
        archived,
        [
            (9, Some(11), "one"),
            (9, Some(12), "two"),
            (10, Some(13), "end")
        ],
        "a colliding id is a new message; a replayed sequence is not"
    );
    drop(lines);
    rig.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recalled_message_keeps_its_place_but_not_its_words() {
    let rig = rig(vec![]).await;
    let mut napcat = connect(&rig, Some("sesame")).await.unwrap();
    for (id, user, text) in [(1, 7, "my phone number is 555-0100"), (2, 8, "ok")] {
        napcat
            .send(group_message(
                id,
                user,
                json!([{"type": "text", "data": {"text": text}}]),
            ))
            .await
            .unwrap();
    }
    let recall = |user: i64, operator: i64, id: i64| {
        Message::text(
            json!({"post_type": "notice", "notice_type": "group_recall", "time": 1_700_000_002,
                   "self_id": BOT, "group_id": GROUP, "user_id": user, "operator_id": operator,
                   "message_id": id})
            .to_string(),
        )
    };
    // Someone else's recall notice for that id names a line they did not write: nothing changes.
    napcat.send(recall(8, 8, 1)).await.unwrap();
    // The author recalls it; the notice is archived as before.
    napcat.send(recall(7, 7, 1)).await.unwrap();
    let texts = || -> Vec<String> {
        rig.intake
            .lines
            .lock()
            .unwrap()
            .iter()
            .map(|l| l.text.clone())
            .collect()
    };
    for _ in 0..200 {
        if texts().len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        texts(),
        [
            "[recalled]",
            "ok",
            "[notice:recalled_own_message]",
            "[notice:recalled_own_message]"
        ]
    );
    rig.cancel.cancel();
}
