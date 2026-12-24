#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The whole bot in one process: the real composition root against a real Postgres, a mock
//! Responses server reached over HTTP, and a simulated NapCat on the reverse WebSocket.
//!
//! Needs `QBOT_TEST_DATABASE_URL` like the store tests (and is skipped under
//! `QBOT_SKIP_DB_TESTS=1`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use futures_util::{SinkExt, StreamExt};
use qbot_app::{Options, run};
use qbot_config::{Layout, MapEnv, load_in};
use qbot_llm::fake::FakeReply;
use qbot_llm::responses::Transport;
use qbot_llm::responses::sim::{SimServer, SimStep};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct Database {
    host: String,
    port: u16,
    user: String,
    password: String,
    name: String,
    url: String,
    admin: sqlx::PgPool,
}

async fn database() -> Option<Database> {
    let base = match std::env::var("QBOT_TEST_DATABASE_URL") {
        Ok(url) => url,
        Err(_) if std::env::var("QBOT_SKIP_DB_TESTS").is_ok() => {
            eprintln!("SKIPPED: QBOT_TEST_DATABASE_URL is not set");
            return None;
        }
        Err(_) => panic!("QBOT_TEST_DATABASE_URL is not set (or set QBOT_SKIP_DB_TESTS=1)"),
    };
    // postgres://user:password@host:port/database
    let rest = base.strip_prefix("postgres://").expect("a postgres:// URL");
    let (credentials, location) = rest.split_once('@').expect("credentials in the URL");
    let (user, password) = credentials.split_once(':').expect("a password in the URL");
    let (hostport, admin_db) = location.split_once('/').expect("a database in the URL");
    let (host, port) = hostport.split_once(':').expect("a port in the URL");
    assert!(
        admin_db.starts_with("qbot_test"),
        "refusing to run against {admin_db:?}"
    );
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&base)
        .await
        .unwrap();
    let name = format!(
        "qbot_test_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&admin)
        .await
        .unwrap();
    Some(Database {
        host: host.into(),
        port: port.parse().unwrap(),
        user: user.into(),
        password: password.into(),
        url: format!("postgres://{user}:{password}@{host}:{port}/{name}"),
        name,
        admin,
    })
}

impl Database {
    async fn pool(&self) -> sqlx::PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .connect(&self.url)
            .await
            .unwrap()
    }

    async fn drop(self) {
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
            self.name
        ))
        .execute(&self.admin)
        .await;
    }
}

/// Embeddings of width 4 (the test deployment's `providers.embedding.dims`), all pointing the
/// same way, which is enough to store and find an episode.
async fn embeddings(axum::Json(body): axum::Json<Value>) -> axum::Json<Value> {
    let inputs = body["input"].as_array().map_or(0, Vec::len);
    let data: Vec<Value> = (0..inputs)
        .map(|i| json!({"index": i, "embedding": [1.0, 0.0, 0.0, 0.0]}))
        .collect();
    axum::Json(json!({"data": data, "usage": {"total_tokens": inputs}}))
}

/// A Responses endpoint over real HTTP, answering from the adapter test simulator.
async fn mock_llm(sim: Arc<SimServer>) -> SocketAddr {
    mock_llm_counting(sim).await.0
}

/// [`mock_llm`], also counting the embedding requests it answers (the simulator records the
/// Responses requests).
async fn mock_llm_counting(sim: Arc<SimServer>) -> (SocketAddr, Arc<AtomicUsize>) {
    #[derive(Clone)]
    struct Mock {
        sim: Arc<SimServer>,
        embedded: Arc<AtomicUsize>,
    }
    async fn handle(State(mock): State<Mock>, axum::Json(body): axum::Json<Value>) -> Response {
        let answer = mock.sim.post("/responses", &body).await.unwrap();
        Response::builder()
            .status(StatusCode::from_u16(answer.status).unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(answer.body))
            .unwrap()
    }
    /// The Files API: whatever is posted is one uploaded picture.
    async fn upload(State(mock): State<Mock>, body: axum::body::Bytes) -> Response {
        let upload = qbot_llm::responses::Upload {
            file_name: "image".into(),
            mime: "image/png".into(),
            bytes: body.to_vec(),
            fields: Vec::new(),
        };
        let answer = mock.sim.upload("/files", &upload).await.unwrap();
        Response::builder()
            .status(StatusCode::from_u16(answer.status).unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(answer.body))
            .unwrap()
    }
    async fn embed(State(mock): State<Mock>, body: axum::Json<Value>) -> axum::Json<Value> {
        mock.embedded.fetch_add(1, Ordering::SeqCst);
        embeddings(body).await
    }
    let embedded = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/responses", post(handle))
        .route("/files", post(upload))
        .route("/embeddings", post(embed))
        .route(
            "/pic",
            axum::routing::get(|| async { b"\x89PNG\r\n\x1a\nfake-pixels".to_vec() }),
        )
        .with_state(Mock {
            sim,
            embedded: embedded.clone(),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, embedded)
}

/// The usage records account for every request the mock providers answered, no more and no
/// fewer, each attributed to its work: `expected` lists `(purpose, kind)` pairs with calls.
async fn assert_usage_complete(
    pool: &sqlx::PgPool,
    responses: usize,
    embedded: usize,
    expected: &[(&str, &str)],
) {
    let recorded = |kind: &'static str| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(sum(requests), 0)::bigint FROM usage_event WHERE kind = $1",
        )
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    // The writer stores events a moment after they happen.
    eventually("the usage records to catch up", || async {
        recorded("model").await == i64::try_from(responses).unwrap()
            && recorded("embedding").await == i64::try_from(embedded).unwrap()
    })
    .await;
    let unattributed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_event WHERE kind NOT IN ('tool', 'run') AND purpose IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        unattributed, 0,
        "every provider call says which work it served"
    );
    let mut seen: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT purpose, kind FROM usage_event WHERE purpose IS NOT NULL ORDER BY 1, 2",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut expected: Vec<(String, String)> = expected
        .iter()
        .map(|(p, k)| ((*p).to_owned(), (*k).to_owned()))
        .collect();
    seen.sort();
    expected.sort();
    assert_eq!(seen, expected);
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qbot-app-e2e-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

struct Bot {
    addr: SocketAddr,
    stop: CancellationToken,
    finished: tokio::task::JoinHandle<Result<(), qbot_app::RunError>>,
}

fn deployment(db: &Database, llm: SocketAddr, root: &Path, asr_dir: Option<&Path>) {
    deployment_with(db, llm, root, asr_dir, "[maintenance]\nbackups = 0\n");
}

/// `extra` is more TOML appended to the configuration (for example a `[maintenance]` section).
fn deployment_with(
    db: &Database,
    llm: SocketAddr,
    root: &Path,
    asr_dir: Option<&Path>,
    extra: &str,
) {
    write(
        &root.join("etc/config.toml"),
        &(format!(
            r#"
[bot]
account = 100
owners = [1]
nicknames = ["Bobo"]
timezone = "Asia/Shanghai"

[gateway]
listen = "127.0.0.1:0"

[database]
host = "{}"
port = {}
name = "{}"
user = "{}"
ssl_mode = "disable"

[providers.text]
endpoint = "http://{llm}"

[providers.vision]
enabled = true
endpoint = "http://{llm}"

[media]
transcribe_voice = {asr_enabled}

[providers.embedding]
endpoint = "http://{llm}"
dims = 4
"#,
            db.host,
            db.port,
            db.name,
            db.user,
            asr_enabled = asr_dir.is_some(),
        ) + extra),
    );
    // The voice model has a fixed place under the data directory.
    if let Some(model) = asr_dir {
        let place = root.join("data/models/asr");
        std::fs::create_dir_all(&place).unwrap();
        std::os::unix::fs::symlink(model, place.join("sense-voice")).unwrap();
    }
    write(
        &root.join("etc/personas/default.toml"),
        "name = \"Bobo\"\nsystem_prompt = \"You are Bobo, a cheerful member.\"\n",
    );
    write(&root.join("secrets/database_password"), &db.password);
    write(&root.join("secrets/text_api_key"), "text-key");
    write(&root.join("secrets/embedding_api_key"), "embedding-key");
    write(&root.join("secrets/onebot_access_token"), "sesame");
    write(&root.join("secrets/vision_api_key"), "vision-key");
}

fn layout(root: &Path) -> Layout {
    Layout {
        config_dir: root.join("etc"),
        data_dir: root.join("data"),
        secrets_dir: root.join("secrets"),
    }
}

async fn start(db: &Database, llm: SocketAddr, root: &Path, asr_dir: Option<&Path>) -> Bot {
    deployment(db, llm, root, asr_dir);
    launch(db, root).await
}

async fn launch(_db: &Database, root: &Path) -> Bot {
    let env = Arc::new(MapEnv::default());
    let loaded = load_in(layout(root)).unwrap();
    let stop = CancellationToken::new();
    let (ready_tx, ready_rx) = oneshot::channel();
    let options = Options {
        env,
        shutdown: stop.clone(),
        ready: Some(ready_tx),
        logs: None,
        program: env!("CARGO_BIN_EXE_qbot").into(),
    };
    let finished = tokio::spawn(run(loaded, options));
    let addr = match tokio::time::timeout(Duration::from_secs(30), ready_rx)
        .await
        .expect("the bot to start")
    {
        Ok(addr) => addr,
        // The bot stopped before it was ready: say why.
        Err(_) => panic!("the bot failed to start: {:?}", finished.await),
    };
    Bot {
        addr,
        stop,
        finished,
    }
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(
    addr: SocketAddr,
    token: &str,
) -> Result<Client, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{addr}/onebot/v11/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("x-self-id", "100".parse().unwrap());
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(c, _)| c)
}

fn group_message(id: i64, user: i64, segments: Value) -> Message {
    Message::text(
        json!({"post_type": "message", "message_type": "group", "time": 1_800_000_000, "self_id": 100,
               "user_id": user, "group_id": 900, "message_id": id, "message": segments,
               "sender": {"user_id": user, "card": format!("Tester {user}"), "nickname": "x"}})
        .to_string(),
    )
}

async fn next_action(client: &mut Client) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(30), client.next())
        .await
        .expect("an action in time")
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

/// The platform accepts a send and reports the bot's own message back.
async fn accept(client: &mut Client, action: &Value, message_id: i64) {
    let echo = action["echo"].as_str().unwrap();
    client
        .send(Message::text(
            json!({"status": "ok", "retcode": 0, "data": {"message_id": message_id}, "echo": echo})
                .to_string(),
        ))
        .await
        .unwrap();
    client
        .send(Message::text(
            json!({"post_type": "message_sent", "message_type": "group", "time": 1_800_000_001, "self_id": 100,
                   "user_id": 100, "group_id": 900, "message_id": message_id, "message": action["params"]["message"]})
            .to_string(),
        ))
        .await
        .unwrap();
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_platform_message_becomes_a_stored_reply_and_commands_change_behaviour() {
    let Some(db) = database().await else { return };
    let root = scratch();
    let sim = Arc::new(SimServer::new([SimStep::Reply(
        FakeReply::new()
            .call(
                "send_messages",
                json!({ "messages": ["hello from the model"] }),
            )
            .call("end_turn", json!({})),
    )]));
    let llm = mock_llm(sim.clone()).await;
    let bot = start(&db, llm, &root, None).await;
    let pool = db.pool().await;

    // Authentication is enforced end to end.
    assert!(connect(bot.addr, "wrong").await.is_err());
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();

    // 1. A member @s the bot: the run starts, the model answers through send_messages, the
    //    platform echoes it, and the run ends delivered.
    napcat
        .send(group_message(1, 2, json!([{"type": "at", "data": {"qq": "100"}}, {"type": "text", "data": {"text": " are you there?"}}])))
        .await
        .unwrap();
    // The run asks the platform what the members in its chat are called, and tells the model.
    let action = serve_until_send(&mut napcat, None).await;
    assert!(
        sim.requests()[0].to_string().contains("member:1: Tester 2"),
        "the trigger note names the member"
    );
    assert_eq!(
        action["params"]["message"][0],
        json!({"type": "text", "data": {"text": "hello from the model"}})
    );
    accept(&mut napcat, &action, 9001).await;
    eventually("the run to end delivered", || async {
        sqlx::query_scalar::<_, Option<String>>("SELECT end_reason FROM run")
            .fetch_optional(&pool)
            .await
            .unwrap()
            .flatten()
            .as_deref()
            == Some("delivered")
    })
    .await;

    // The model saw the persona, the rules and the chat line, with a member number and an id.
    let sent_to_model = sim.requests()[0].to_string();
    assert!(
        sent_to_model.contains("You are Bobo, a cheerful member."),
        "{sent_to_model}"
    );
    assert!(
        sent_to_model.contains("[msg:1]")
            && sent_to_model.contains("member:1")
            && sent_to_model.contains("[at:bot] are you there?"),
        "{sent_to_model}"
    );
    let lines: Vec<(String, String)> =
        sqlx::query_as("SELECT speaker, text FROM chat_line ORDER BY ordinal")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        lines,
        [
            ("member".into(), "[at:bot] are you there?".into()),
            ("bot".into(), "hello from the model".into())
        ]
    );

    // 2. The owner mutes the group by command. The reply quotes the command and mentions the sender.
    napcat
        .send(group_message(
            2,
            1,
            json!([{"type": "text", "data": {"text": "/mute on"}}]),
        ))
        .await
        .unwrap();
    let action = next_action(&mut napcat).await;
    assert_eq!(
        action["params"]["message"][0],
        json!({"type": "reply", "data": {"id": "2"}})
    );
    assert_eq!(
        action["params"]["message"][1],
        json!({"type": "at", "data": {"qq": "1"}})
    );
    assert_eq!(
        action["params"]["message"][2],
        json!({"type": "text", "data": {"text": " This group is now muted."}})
    );
    accept(&mut napcat, &action, 9002).await;

    // 3. A muted group starts no run and makes no model call, but still archives the line.
    eventually("the mute to be stored", || async {
        sqlx::query_scalar::<_, bool>("SELECT muted FROM group_state WHERE group_id = 900")
            .fetch_optional(&pool)
            .await
            .unwrap()
            == Some(true)
    })
    .await;
    napcat
        .send(group_message(3, 2, json!([{"type": "at", "data": {"qq": "100"}}, {"type": "text", "data": {"text": " hello?"}}])))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sim.requests().len(), 1, "no model call while muted");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM run")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);
    let archived: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_line WHERE message_id = 3")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(archived, 1);

    // 4. In a muted group a member's command gets no answer either; only owners are answered.
    napcat
        .send(group_message(
            4,
            2,
            json!([{"type": "text", "data": {"text": "/mute off"}}]),
        ))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(800), napcat.next())
            .await
            .is_err(),
        "the bot said nothing in the muted group"
    );

    // Graceful shutdown ends with Ok and flushes usage.
    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    let usage: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_event WHERE kind = 'model'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(usage, 1);
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_instance_on_the_same_database_refuses_to_start() {
    let Some(db) = database().await else { return };
    let root = scratch();
    let llm = mock_llm(Arc::new(SimServer::new([]))).await;
    let first = start(&db, llm, &root, None).await;

    // Same database, same lease key: the second must fail before serving anything.
    let second_root = scratch();
    deployment(&db, llm, &second_root, None);
    let env = Arc::new(MapEnv::default());
    let loaded = load_in(layout(&second_root)).unwrap();
    let options = Options {
        env,
        shutdown: CancellationToken::new(),
        ready: None,
        logs: None,
        program: env!("CARGO_BIN_EXE_qbot").into(),
    };
    let refused = tokio::time::timeout(Duration::from_secs(30), run(loaded, options))
        .await
        .expect("a prompt refusal")
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("another instance holds the runtime lease"),
        "{refused}"
    );

    first.stop.cancel();
    first.finished.await.unwrap().unwrap();
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&second_root).ok();
}

/// Await `until` while answering the display-name requests the bot makes meanwhile (extraction
/// asks who the people in a slice are), as NapCat would.
async fn answering_names<F: std::future::Future>(napcat: &mut Client, until: F) -> F::Output {
    tokio::pin!(until);
    loop {
        tokio::select! {
            out = &mut until => return out,
            Some(Ok(frame)) = napcat.next() => {
                let Ok(action) = serde_json::from_str::<Value>(frame.to_text().unwrap_or("")) else {
                    continue;
                };
                if action["action"] == "get_group_member_info" {
                    let card = format!("Tester {}", action["params"]["user_id"]);
                    let answer = json!({"status": "ok", "retcode": 0, "data": {"card": card}, "echo": action["echo"]});
                    napcat.send(Message::text(answer.to_string())).await.unwrap();
                }
            }
        }
    }
}

/// Answers the actions the bot sends before a reply (display names, media), until the reply. Every
/// member is shown as "Tester <account>".
async fn serve_until_send(napcat: &mut Client, wav: Option<&[u8]>) -> Value {
    use base64::Engine;
    loop {
        let action = next_action(napcat).await;
        match action["action"].as_str().unwrap() {
            "get_record" => {
                let data = match wav {
                    Some(bytes) => {
                        json!({"base64": base64::engine::general_purpose::STANDARD.encode(bytes)})
                    }
                    None => panic!("an unexpected get_record"),
                };
                let echo = action["echo"].clone();
                napcat
                    .send(Message::text(
                        json!({"status": "ok", "retcode": 0, "data": data, "echo": echo})
                            .to_string(),
                    ))
                    .await
                    .unwrap();
            }
            "get_group_member_info" => {
                let echo = action["echo"].clone();
                let card = format!("Tester {}", action["params"]["user_id"]);
                napcat
                    .send(Message::text(
                        json!({"status": "ok", "retcode": 0, "data": {"card": card}, "echo": echo})
                            .to_string(),
                    ))
                    .await
                    .unwrap();
            }
            "send_group_msg" => return action,
            other => panic!("unexpected action {other}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_and_voice_reach_the_model_as_words() {
    let Some(db) = database().await else { return };
    // The real recogniser takes part when a model directory is supplied.
    let asr_dir = std::env::var("QBOT_ASR_MODEL_DIR").ok().map(PathBuf::from);
    let root = scratch();
    let mut script = vec![SimStep::Reply(
        FakeReply::new().text("A red bicycle leaning against a brick wall"),
    )];
    script.push(SimStep::Reply(
        FakeReply::new()
            .call("send_messages", json!({ "messages": ["nice bike"] }))
            .call("end_turn", json!({})),
    ));
    script.push(SimStep::Reply(
        FakeReply::new()
            .call("send_messages", json!({ "messages": ["got it"] }))
            .call("end_turn", json!({})),
    ));
    // Used only when the voice part runs.
    script.push(SimStep::Reply(
        FakeReply::new()
            .call("send_messages", json!({ "messages": ["heard you"] }))
            .call("end_turn", json!({})),
    ));
    let sim = Arc::new(SimServer::new(script));
    let llm = mock_llm(sim.clone()).await;
    let bot = start(&db, llm, &root, asr_dir.as_deref()).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();

    // A picture with an @: described first, then the reply sees the description in the line.
    napcat
        .send(group_message(
            1,
            2,
            json!([
                {"type": "at", "data": {"qq": "100"}},
                {"type": "text", "data": {"text": " look at this"}},
                {"type": "image", "data": {"file": "BIKE.png", "url": format!("http://{llm}/pic")}}
            ]),
        ))
        .await
        .unwrap();
    let action = serve_until_send(&mut napcat, None).await;
    accept(&mut napcat, &action, 9001).await;

    let requests = sim.requests();
    assert!(
        requests[0].to_string().contains("input_image")
            && requests[0].to_string().contains("\"file_id\":\"file-1\""),
        "the vision call carries the picture, as the file uploaded for it"
    );
    assert_eq!(sim.uploads().len(), 1, "the picture was uploaded once");
    assert!(
        requests[0]
            .to_string()
            .contains("Write the description in English"),
        "instructions come from the template"
    );
    let main = requests[1].to_string();
    assert!(
        main.contains("[image:A red bicycle leaning against a brick wall]"),
        "{main}"
    );
    let stored: String = sqlx::query_scalar("SELECT text FROM chat_line WHERE message_id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stored,
        "[at:bot] look at this[image:A red bicycle leaning against a brick wall]"
    );
    let cached: i64 = sqlx::query_scalar("SELECT count(*) FROM media_cache")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(cached, 1, "cached by describer and content");

    // The same picture again costs no vision call (the next model call is the reply).
    napcat
        .send(group_message(
            2,
            3,
            json!([
                {"type": "at", "data": {"qq": "100"}},
                {"type": "image", "data": {"file": "BIKE.png", "url": format!("http://{llm}/pic")}}
            ]),
        ))
        .await
        .unwrap();
    let action = serve_until_send(&mut napcat, None).await;
    accept(&mut napcat, &action, 9002).await;
    assert!(
        sim.requests()[2]
            .to_string()
            .contains("[image:A red bicycle leaning against a brick wall]")
    );
    assert_eq!(sim.requests().len(), 3, "one vision call, two replies");
    // An upload is a request of the call it serves.
    assert_usage_complete(
        &pool,
        sim.requests().len() + sim.uploads().len(),
        0,
        &[("picture", "model"), ("reply", "model")],
    )
    .await;

    // Voice, through the real recogniser, when a model is available.
    if let Some(dir) = &asr_dir {
        let wav = std::fs::read(dir.join("test_wavs/en.wav")).unwrap();
        napcat
            .send(group_message(3, 2, json!([{"type": "at", "data": {"qq": "100"}}, {"type": "record", "data": {"file": "clip.amr"}}])))
            .await
            .unwrap();
        let action = serve_until_send(&mut napcat, Some(&wav)).await;
        accept(&mut napcat, &action, 9003).await;
        let heard = sim.requests()[3].to_string().to_lowercase();
        assert!(
            heard.contains("[voice:") && heard.contains("tribal chieftain"),
            "{heard}"
        );
    } else {
        eprintln!("voice part SKIPPED: QBOT_ASR_MODEL_DIR is not set");
    }

    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(unix)]
fn fake_pg_tools(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = |name: &str, body: &str| {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(
        "pg_dump",
        "[ \"$1\" = --version ] && { echo pg_dump 17; exit 0; }; out=\"\"; while [ $# -gt 0 ]; do case \"$1\" in -f) out=\"$2\";; esac; shift; done; printf 'PGDMP' > \"$out\"",
    );
    script(
        "pg_restore",
        "[ \"$1\" = --version ] && { echo pg_restore 17; exit 0; }; echo '215; 1259 16401 TABLE public chat_line qbot'",
    );
}

/// A maintenance schedule as an earlier run of the bot left it: its job with the default rule
/// (`minute` of the day, in the deployment's zone), whose occurrence comes due `seconds` from
/// now. Starting the bot keeps a job whose rule is the configured one, so it runs then.
async fn schedule_in(db: &Database, kind: &str, minute: i32, seconds: i64) {
    let due = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds);
    let store = qbot_store::Store::connect(&db.url).await.unwrap();
    store.migrate().await.unwrap();
    sqlx::query(
        "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind, repeat_kind, repeat_minute, repeat_zone) \
         VALUES ('job', $1, 'pending', 0, $2, 'daily', $3, 'Asia/Shanghai')",
    )
    .bind(due.as_millisecond())
    .bind(kind)
    .bind(minute)
    .execute(store.pool())
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_nightly_pipeline_and_the_daily_report_run_on_schedule() {
    let Some(db) = database().await else { return };
    let (root, tools) = (scratch(), scratch());
    fake_pg_tools(&tools);
    let llm = mock_llm(Arc::new(SimServer::new([]))).await;
    // The defaults: the nightly run at 02:30, the report at midnight.
    schedule_in(&db, "nightly", 150, 3).await;
    schedule_in(&db, "report", 0, 5).await;
    deployment_with(
        &db,
        llm,
        &root,
        None,
        &format!(
            "[maintenance]\nbackups = 2\npostgres_bin_dir = \"{}\"\n",
            tools.display()
        ),
    );
    let bot = launch(&db, &root).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();

    // The nightly cleanup asks NapCat to clean its own cache (answered here), and the report
    // arrives as a private message to the owner; the two jobs may come in either order.
    let mut cleaned = 0;
    let action = loop {
        let action = tokio::time::timeout(Duration::from_secs(30), next_action(&mut napcat))
            .await
            .expect("the report");
        if action["action"] != "clean_cache" {
            break action;
        }
        cleaned += 1;
        napcat
            .send(Message::text(
                json!({"status": "ok", "retcode": 0, "data": null, "echo": action["echo"]})
                    .to_string(),
            ))
            .await
            .unwrap();
    };
    assert_eq!(action["action"], "send_private_msg");
    assert_eq!(action["params"]["user_id"], 1);
    let text = action["params"]["message"][0]["data"]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.starts_with("Daily report | "), "{text}");
    // Whether the backup exists yet depends on how the two jobs interleave under load; the
    // backup itself is checked below.
    assert!(text.contains("Last backup:"), "{text}");
    let echo = action["echo"].clone();
    napcat
        .send(Message::text(
            json!({"status": "ok", "retcode": 0, "data": {}, "echo": echo}).to_string(),
        ))
        .await
        .unwrap();

    // The cache request may also come after the report.
    while cleaned == 0 {
        let action = tokio::time::timeout(Duration::from_secs(30), next_action(&mut napcat))
            .await
            .expect("the cache cleanup");
        if action["action"] == "clean_cache" {
            cleaned += 1;
            napcat
                .send(Message::text(
                    json!({"status": "ok", "retcode": 0, "data": null, "echo": action["echo"]})
                        .to_string(),
                ))
                .await
                .unwrap();
        }
    }
    assert_eq!(
        cleaned, 1,
        "NapCat is asked to clean its cache once a night"
    );
    // Both occurrences ended well and each job waits for its next one, the dump is in the
    // backups directory, and each schedule still has the one job.
    let jobs_ok = || async {
        let done: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM timer WHERE kind = 'job' AND state = 'pending' AND attempts = 0 \
               AND last_outcome = 'job_ok' AND due_ms > last_due_ms + 3600000",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        done == 2
    };
    for _ in 0..200 {
        if jobs_ok().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !jobs_ok().await {
        let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT job_kind, state, last_outcome, last_outcome_detail FROM timer WHERE kind = 'job' ORDER BY job_kind",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        panic!("both jobs did not finish ok: {rows:?}");
    }
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT job_kind FROM timer WHERE kind = 'job' ORDER BY job_kind")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        kinds,
        ["extract", "nightly", "report"],
        "the configured schedules, the memory batch among them"
    );
    let dumps: Vec<_> = std::fs::read_dir(root.join("data/backups"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(dumps.len(), 1, "{dumps:?}");
    assert!(dumps[0].starts_with("qbot-") && dumps[0].ends_with(".dump"));
    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&tools).ok();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_backup_tool_stops_startup_with_a_clear_error() {
    let Some(db) = database().await else { return };
    let (root, tools) = (scratch(), scratch());
    let llm = mock_llm(Arc::new(SimServer::new([]))).await;
    deployment_with(
        &db,
        llm,
        &root,
        None,
        &format!(
            "[maintenance]\nbackups = 14\npostgres_bin_dir = \"{}\"\n",
            tools.display()
        ),
    );
    let env = Arc::new(MapEnv::default());
    let loaded = load_in(layout(&root)).unwrap();
    let options = Options {
        env,
        shutdown: CancellationToken::new(),
        ready: None,
        logs: None,
        program: env!("CARGO_BIN_EXE_qbot").into(),
    };
    let error = tokio::time::timeout(Duration::from_secs(30), run(loaded, options))
        .await
        .expect("a prompt refusal")
        .unwrap_err();
    assert!(error.to_string().contains("pg_dump"), "{error}");
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&tools).ok();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_scheduled_batch_turns_archived_chat_into_stored_episodes() {
    let Some(db) = database().await else { return };
    let root = scratch();
    let findings =
        |args: serde_json::Value| SimStep::Reply(FakeReply::new().call("submit_findings", args));
    let sim = Arc::new(SimServer::new([
        // The first batch: one episode of the three lines, with a quote copied exactly from the
        // first; the member who wrote it gives a name and is remembered for something.
        SimStep::Reply(FakeReply::new().call(
            "submit_episodes",
            json!({"episodes": [{"first_line": 1, "last_line": 3, "title": "Planning a trip",
                   "summary": "Members discussed planning a trip together.",
                   "evidence": [{"line": 1, "quote": "plan the trip"}]}]}),
        )),
        findings(
            json!({"references": [{"line": 1, "text": "Tess", "refers": "member:1", "role": "self",
                                        "basis": "self", "shown_by": []}],
                        "statements": [{"about": "member:1", "text": "likes planning trips",
                                      "durability": "ongoing", "line": 1, "quote": "plan the trip"}]}),
        ),
        // What was said about the member, decided against what is known about them.
        SimStep::Reply(FakeReply::new().call(
            "submit_decisions",
            json!({"decisions": [{"statement": "o1", "action": "new"}]}),
        )),
        // The reply run looks and stays silent.
        SimStep::Reply(FakeReply::new().call("end_turn", json!({}))),
        // The second batch, numbering its own lines from 1.
        SimStep::Reply(FakeReply::new().call(
            "submit_episodes",
            json!({"episodes": [{"first_line": 1, "last_line": 4, "title": "Packing",
                   "summary": "Members talked about what to pack.",
                   "evidence": [{"line": 1, "quote": "pack light"}]}]}),
        )),
        findings(json!({})),
    ]));
    let (llm, embedded) = mock_llm_counting(sim.clone()).await;
    // The batch's schedule (the default, 04:00) is due a few seconds after the start; replies
    // carry no summarized line, so they show every episode as its summary.
    schedule_in(&db, "extract", 240, 6).await;
    deployment_with(
        &db,
        llm,
        &root,
        None,
        "[history]\ncarry_lines = 0\n[maintenance]\nbackups = 0\n",
    );
    let bot = launch(&db, &root).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();
    for (id, text) in [
        (1, "call me Tess, we should plan the trip together"),
        (2, "good idea, where to?"),
        (3, "somewhere warm"),
    ] {
        napcat
            .send(group_message(
                id,
                2 + id % 2,
                json!([{"type": "text", "data": {"text": text}}]),
            ))
            .await
            .unwrap();
    }

    answering_names(
        &mut napcat,
        // Stored and applied: its findings are consolidated once every call of the batch is done.
        eventually("the batch to store and apply the episode", || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM episode")
                .fetch_one(&pool)
                .await
                .unwrap()
                == 1
        }),
    )
    .await;
    let (group, first, last, title, quote): (i64, i64, i64, String, String) = sqlx::query_as(
        "SELECT group_id, first_ordinal, last_ordinal, title, evidence->0->>'quote' FROM episode",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (group, first, last, title.as_str(), quote.as_str()),
        (900, 1, 3, "Planning a trip", "plan the trip")
    );
    let vectors: i64 = sqlx::query_scalar("SELECT count(*) FROM episode_embedding")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(vectors, 1, "the episode is searchable");
    // The line keeps the name it was sent under; the findings became a reference and a memory with
    // its evidence, all of the group and the account that wrote the line.
    let shown: Option<String> =
        sqlx::query_scalar("SELECT sender_name FROM chat_line WHERE message_id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(shown.as_deref(), Some("Tester 3"));
    let name: (i64, i64, String, String, String) = sqlx::query_as(
        "SELECT m.group_id, m.subject_account, m.key, m.origin, o.basis \
         FROM memory m JOIN observation o USING (memory_id) WHERE m.kind = 'name'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        name,
        (
            900,
            3,
            "tess".to_owned(),
            "chat".to_owned(),
            "own".to_owned()
        )
    );
    let memory: (i64, i64, String, String, Option<i64>) = sqlx::query_as(
        "SELECT m.memory_id, m.subject_account, m.text, m.state, o.author_account \
         FROM memory m JOIN observation o USING (memory_id) \
         WHERE m.group_id = 900 AND m.kind = 'statement'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (memory.1, memory.2.as_str(), memory.3.as_str(), memory.4),
        (3, "likes planning trips", "current", Some(3))
    );
    // The job is done and waits for its next occurrence; the window remembers the batch.
    answering_names(
        &mut napcat,
        eventually("the batch job to wait for tomorrow", || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM timer WHERE job_kind = 'extract' AND state = 'pending' \
                   AND last_outcome = 'job_ok' AND due_ms > last_due_ms",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
                == 1
        }),
    )
    .await;
    let windows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM history_window WHERE group_id = 900 AND cut = 0")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(windows, 1);
    assert_eq!(
        sim.requests().len(),
        3,
        "the episodes, their findings, then the decision about the member"
    );
    let decided = sim.requests()[2].to_string();
    assert!(
        decided.contains("Task: decide") && decided.contains("likes planning trips"),
        "{decided}"
    );

    // Three more lines, then a mention starts a reply. The batch is made due now: the scheduler
    // looks again when the reply's run ends, so the second batch reads lines 4-7 after it.
    for (id, text) in [(4, "pack light"), (5, "sunscreen too"), (6, "and a hat")] {
        napcat
            .send(group_message(
                id,
                2 + id % 2,
                json!([{"type": "text", "data": {"text": text}}]),
            ))
            .await
            .unwrap();
    }
    sqlx::query("UPDATE timer SET due_ms = $1 WHERE job_kind = 'extract' AND state = 'pending'")
        .bind(jiff::Timestamp::now().as_millisecond())
        .execute(&pool)
        .await
        .unwrap();
    napcat
        .send(group_message(7, 2, json!([{"type": "at", "data": {"qq": "100"}}, {"type": "text", "data": {"text": " any tips?"}}])))
        .await
        .unwrap();
    // The reply asks for the display names of the members it shows, as every run does.
    answering_names(
        &mut napcat,
        eventually("the second episode", || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM episode")
                .fetch_one(&pool)
                .await
                .unwrap()
                == 2
        }),
    )
    .await;
    let seen = sim.requests()[3]["input"].to_string();
    assert!(
        seen.contains("Members discussed planning a trip together."),
        "the summarized lines are shown as their summary: {seen}"
    );
    assert!(
        !seen.contains("we should plan the trip together"),
        "and not verbatim: {seen}"
    );
    assert!(
        seen.contains("pack light") && seen.contains("any tips?"),
        "{seen}"
    );
    let asked = sim.requests()[0].to_string();
    assert!(
        asked.contains("we should plan the trip together") && asked.contains("submit_episodes"),
        "{asked}"
    );
    // The next batch saw the member as their lines were sent and what is remembered about them,
    // with the id a later statement can name.
    let next = sim.requests()[4].to_string();
    assert!(
        next.contains("lines sent as \\\"Tester 3\\\"")
            && next.contains(&format!("m{} (ongoing) likes planning trips", memory.0))
            && next.contains("any tips?"),
        "{next}"
    );
    // The reply's opening note carries what is remembered about the people in its chat.
    assert!(
        seen.contains("likes planning trips (they said so; 1 conversation(s)"),
        "{seen}"
    );
    // The batch (its model calls and the episodes' embeddings) is accounted for beside the
    // reply, request for request.
    answering_names(
        &mut napcat,
        assert_usage_complete(
            &pool,
            sim.requests().len(),
            embedded.load(Ordering::SeqCst),
            &[
                ("extraction", "embedding"),
                ("extraction", "model"),
                ("reply", "model"),
            ],
        ),
    )
    .await;
    assert_eq!(
        embedded.load(Ordering::SeqCst),
        2,
        "one embedding per episode"
    );

    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drawn_picture_is_remembered_as_its_source_and_never_looked_at() {
    use base64::Engine;
    let Some(db) = database().await else { return };
    let root = scratch();
    let source = "= \u{9762}\u{79EF}\n#table(columns: 2, [a], [b])\n$ S = a b $";
    let endless = "#for a in range(100000) { for b in range(100000) { for c in range(100000) { let x = a } } }";
    let sim = Arc::new(SimServer::new([
        // A source that never finishes is stopped, and the run and the bot go on.
        SimStep::Reply(
            FakeReply::new()
                .call("send_typst", json!({ "source": endless }))
                .call("end_turn", json!({})),
        ),
        SimStep::Reply(
            FakeReply::new()
                .call("send_typst", json!({ "source": source, "reply_to": 1 }))
                .call("end_turn", json!({})),
        ),
        // The next run asks to see the picture anyway.
        SimStep::Reply(FakeReply::new().call(
            "open_images",
            json!({"pictures": [{"message": 9001, "position": 1}]}),
        )),
        SimStep::Reply(
            FakeReply::new()
                .call("send_messages", json!({ "messages": ["a times b"] }))
                .call("end_turn", json!({})),
        ),
    ]));
    let llm = mock_llm(sim.clone()).await;
    let bot = start(&db, llm, &root, None).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();
    let ask = |id: i64| {
        group_message(
            id,
            2,
            json!([{"type": "at", "data": {"qq": "100"}}, {"type": "text", "data": {"text": " the area?"}}]),
        )
    };
    napcat.send(ask(1)).await.unwrap();
    let mut action = serve_until_send(&mut napcat, None).await;
    let file = action["params"]["message"][1]["data"]["file"]
        .as_str()
        .unwrap();
    let png = base64::engine::general_purpose::STANDARD
        .decode(file.strip_prefix("base64://").unwrap())
        .unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    // The platform reports it as it does any picture: a file to fetch.
    action["params"]["message"][1]["data"] =
        json!({"file": "DRAWN.png", "url": format!("http://{llm}/pic")});
    accept(&mut napcat, &action, 9001).await;
    let expected = "[reply:1][typst]\n    = \u{9762}\u{79EF}\n    #table(columns: 2, [a], [b])\n    $ S = a b $";
    eventually("the line to hold the source", || async {
        sqlx::query_scalar::<_, String>("SELECT text FROM chat_line WHERE message_id = 9001")
            .fetch_optional(&pool)
            .await
            .unwrap()
            .as_deref()
            == Some(expected)
    })
    .await;
    let references: i64 = sqlx::query_scalar("SELECT count(*) FROM media_ref")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(references, 0, "nothing left to open");

    napcat.send(ask(2)).await.unwrap();
    let action = serve_until_send(&mut napcat, None).await;
    accept(&mut napcat, &action, 9002).await;
    let requests = sim.requests();
    assert_eq!(requests.len(), 4, "no call to describe the picture");
    assert!(
        requests[1].to_string().contains("more than 10 seconds"),
        "the model is told why nothing was sent"
    );
    // As JSON writes them inside a text: line breaks as they are, brackets untouched.
    assert!(
        requests[2]
            .to_string()
            .contains(&expected.replace('\n', "\\n")),
        "{}",
        requests[2]
    );
    for request in &requests {
        assert!(!request.to_string().contains("input_image"));
    }
    assert!(sim.uploads().is_empty());

    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_can_open_a_picture_and_mentions_become_member_numbers() {
    let Some(db) = database().await else { return };
    let root = scratch();
    let sim = Arc::new(SimServer::new([
        // The vision model describes the picture on arrival.
        SimStep::Reply(FakeReply::new().text("A street sign")),
        // The reply model wants the detail, opens the picture, then answers.
        SimStep::Reply(FakeReply::new().call(
            "open_images",
            json!({"pictures": [{"message": 1, "position": 1}]}),
        )),
        SimStep::Reply(
            FakeReply::new()
                .call("send_messages", json!({ "messages": ["it says Elm St"] }))
                .call("end_turn", json!({})),
        ),
    ]));
    let llm = mock_llm(sim.clone()).await;
    deployment(&db, llm, &root, None);
    let bot = launch(&db, &root).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();

    napcat
        .send(group_message(
            1,
            2,
            json!([
                {"type": "at", "data": {"qq": "100"}},
                {"type": "text", "data": {"text": " what does this say? asking for "}},
                {"type": "at", "data": {"qq": "777"}},
                {"type": "image", "data": {"file": "SIGN.png", "url": format!("http://{llm}/pic")}}
            ]),
        ))
        .await
        .unwrap();
    let action = serve_until_send(&mut napcat, None).await;
    assert_eq!(
        action["params"]["message"][0]["data"]["text"],
        "it says Elm St"
    );
    accept(&mut napcat, &action, 9001).await;

    let requests = sim.requests();
    assert_eq!(requests.len(), 3, "describe, then two reply turns");
    let tools = requests[1]["tools"].to_string();
    assert!(
        tools.contains("open_images"),
        "offered, since the model takes images: {tools}"
    );
    let second = requests[2].to_string();
    assert!(
        second.contains("input_image") && second.contains("\"file_id\":\"file-"),
        "the opened picture went to the model as an uploaded file: {second}"
    );

    // The mentioned account got a member number, and its id never reached the archive.
    let stored: String = sqlx::query_scalar("SELECT text FROM chat_line WHERE message_id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        stored.starts_with("[at:bot] what does this say? asking for [at:")
            && !stored.contains("777"),
        "{stored}"
    );
    let numbered: i64 =
        sqlx::query_scalar("SELECT count(*) FROM member_number WHERE account_id = 777")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(numbered, 1);

    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeating_task_runs_through_the_service_and_comes_due_again_as_the_same_task() {
    let Some(db) = database().await else { return };
    let root = scratch();
    let sim = Arc::new(SimServer::new([SimStep::Reply(
        FakeReply::new()
            .call("send_messages", json!({ "messages": ["hourly status"] }))
            .call("end_turn", json!({})),
    )]));
    let llm = mock_llm(sim.clone()).await;
    // A repeating task due in two seconds, and a one-shot task written as before the repeat
    // columns existed, due tomorrow.
    let store = qbot_store::Store::connect(&db.url).await.unwrap();
    store.migrate().await.unwrap();
    let due = jiff::Timestamp::now().as_millisecond() + 2_000;
    let repeating: i64 = sqlx::query_scalar(
        "INSERT INTO timer (kind, due_ms, state, created_ms, group_id, intent, chain_id, chain_depth, origin, \
                            repeat_kind, repeat_interval_ms, repeat_zone) \
         VALUES ('wake', $1, 'pending', $1, 900, 'post the hourly status', 1, 0, 'owner', 'interval', 3600000, 'UTC') \
         RETURNING id",
    )
    .bind(due)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let one_shot: i64 = sqlx::query_scalar(
        "INSERT INTO timer (kind, due_ms, state, created_ms, group_id, intent, chain_id, chain_depth, origin) \
         VALUES ('wake', $1, 'pending', $1, 900, 'tomorrow', 2, 0, 'model') RETURNING id",
    )
    .bind(due + 86_400_000)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let bot = start(&db, llm, &root, None).await;
    let pool = db.pool().await;
    let mut napcat = connect(bot.addr, "sesame").await.unwrap();

    let action = serve_until_send(&mut napcat, None).await;
    assert_eq!(
        action["params"]["message"][0],
        json!({"type": "text", "data": {"text": "hourly status"}})
    );
    let note = sim.requests()[0].to_string();
    assert!(
        note.contains("post the hourly status") && note.contains("This task repeats by itself"),
        "{note}"
    );
    accept(&mut napcat, &action, 9101).await;
    eventually("the occurrence to be recorded", || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT last_outcome_detail FROM timer WHERE id = $1",
        )
        .bind(repeating)
        .fetch_one(&pool)
        .await
        .unwrap()
        .as_deref()
            == Some("delivered")
    })
    .await;
    let (state, due_ms, last_due): (String, i64, Option<i64>) =
        sqlx::query_as("SELECT state, due_ms, last_due_ms FROM timer WHERE id = $1")
            .bind(repeating)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), due_ms, last_due),
        ("pending", due + 3_600_000, Some(due)),
        "the same task is pending one interval after the occurrence"
    );
    let (count, untouched): (i64, String) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM timer WHERE kind = 'wake'), \
                (SELECT state FROM timer WHERE id = $1)",
    )
    .bind(one_shot)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((count, untouched.as_str()), (2, "pending"));

    bot.stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), bot.finished)
        .await
        .expect("shutdown in time")
        .unwrap()
        .unwrap();
    pool.close().await;
    db.drop().await;
    std::fs::remove_dir_all(&root).ok();
}
