# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

QBot is an AI member for QQ group chats: a Rust service (`qbot run`) that NapCat (OneBot v11)
connects to over a reverse WebSocket, backed by PostgreSQL 17 + pgvector. Read
`docs/architecture.md` before larger changes; it is the authoritative design doc, with
`docs/memory.md` for identity, names, episodes, the daily batch, memories and recall
(`docs/memory-design.md` records why). Develop on `dev`; `main` is the
released line. The earlier Python implementation is kept on the `py` branch for reference only.

## Commands

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                       # the full suite needs the database below
cargo test -p qbot-memory                    # one crate
cargo test -p qbot-commands --test commands name   # one test
cargo run -p qbot-eval -- --repeat 3         # reply-quality evaluation; calls the real model
cargo run -p qbot-eval -- --only NAME        # one scenario from eval/scenarios/NAME.toml
```

CI (`.github/workflows/ci.yml`) runs exactly the fmt, clippy and full test commands above against
a pgvector service, plus the Docker image build. `qbot-eval` reads the text key from
`deploy/secrets/text_api_key` (or `QBOT_EVAL_SECRETS_DIR`).

Database tests (`qbot-store`, `qbot-app`'s end-to-end test and others) need a disposable pgvector
Postgres; without `QBOT_TEST_DATABASE_URL` they fail on purpose (`QBOT_SKIP_DB_TESTS=1` skips
them, which is not a full run). Each test creates and drops its own database, whose name must start
with `qbot_test`:

```bash
docker run -d --name qbot-pgtest \
  -e POSTGRES_USER=qbot_test -e POSTGRES_PASSWORD=testpw -e POSTGRES_DB=qbot_test_admin \
  -p 127.0.0.1:15432:5432 --tmpfs /var/lib/postgresql/data \
  pgvector/pgvector:0.8.5-pg17 -c fsync=off -c synchronous_commit=off -c max_connections=400
export QBOT_TEST_DATABASE_URL=postgres://qbot_test:testpw@127.0.0.1:15432/qbot_test_admin
```

The recognizer tests run only when `QBOT_ASR_MODEL_DIR` points at the SenseVoice bundle
(`deploy/fetch_asr_model.sh` fetches it); otherwise they say SKIPPED. The first build downloads
sherpa-onnx's native library, so it needs network access. `crates/qbot-app/tests/run_e2e.rs` runs
the whole service against real Postgres, a mock Responses server and a simulated NapCat. Tests ignored with "calls
paid provider APIs" are live tests run by hand with `-- --ignored`; nothing else talks to QQ or a
paid API. Build the image with `docker build -f deploy/Dockerfile .`; deployment is described in
`deploy/README.md`.

## Architecture

- **Composition root:** `crates/qbot-app/src/run.rs` builds every part from one loaded
  configuration: database and the single-instance Postgres lease (losing it shuts the process
  down), providers, tools, prompt context, supervisor, scheduler, media service, commands, the
  gateway pipeline and server. No globals: settings and ports are passed explicitly.
- **Message path:** `qbot-gateway` parses OneBot frames, renders a message to archive text with
  ASCII markers, archives it (QQ's per-group `real_seq`, else the message id, is the only dedup
  gate; NapCat's message ids are hashes two messages can share), then routes the bot's own line
  to the echo board, a command word to `qbot-commands`, or a trigger (@, a nickname (effectively
  anywhere in Chinese text, a whole word in Latin), a quote of a bot line) to the supervisor.
- **Runs:** `qbot-agent`. Every trigger or due task is its own run with its own deadline over an
  append-only transcript (`qbot-context`). The model speaks only through `send_messages`
  (`{messages}`: QQ messages sent in order in the chat's marker syntax, each waiting for its
  echo) and `send_typst` (one picture, drawn from Typst source by `qbot-typst` in a limited child
  process and archived as that source under `[typst]`), and ends the run with `end_turn`,
  normally in the same turn (alone, it is silence); another call of that turn failing keeps the
  run going. Text outside a tool call reaches nobody, so no call of a response with it is
  executed: they are refused, or, without calls, the model gets the same explanation as a note.
  Otherwise lookups run together, then writes in call order until one fails; later writes are
  skipped (no dedup). Tools live in `qbot-tools` (and `open_images` in `qbot-media`).
- **Providers:** `qbot-llm` is the only place vendors are named: text and vision through the
  Responses API (one adapter, for DeepSeek, which keeps no state), embeddings, Tavily search.
  No local output-token caps; reasoning items never leave the adapter.
- **Memory:** `qbot-memory`. The archive is the source of truth (each member line keeps the display
  name it was sent under). One store (`memory`) holds everything known about members and the
  group: names and statements, learned from chat or entered by hand, each current, replaced or
  ended, with its supporting observations. Once a day each group's batch reads the new lines, a day
  at a time and without command traffic, over one shared prompt prefix: episodes at boundaries the
  model chooses (checked to hold every line once), each episode's observations (name uses and
  statements), rulings on names nobody could place, and one decision per subject (support, new,
  replace, end, reject; code enforces who may close what); then one transaction commits it all.
  `/memory` is authoritative: what it forgets is a suppression, never learned again. The cached
  prefix shows who is who; a run's opening note shows the memories of the people in its chat;
  `about_member` and `about_group` reach the rest. Recall ranks episodes by similarity decaying
  with age; embeddings are an index each group's batch completes for the configured model.
  Replies show history as of the last batch: its newest summaries, then raw lines from just before
  what it summarized; a request the provider refuses as too long halves the raw part.
- **Durable work:** one `timer` table in `qbot-sched`: group tasks (at most once, interrupted on
  restart, never replayed) and jobs (leased, retried). Either may repeat by a rule: one timer
  that returns to pending at its next occurrence. The memory batch (`memory.batch`, off-peak),
  the nightly decay, backup and cleanup and the daily report (`qbot-ops`) are scheduled jobs;
  `qbot-app` maps each job kind to its code.
- **Layering:** `qbot-core`/`qbot-context` are pure; a port is defined by the crate that needs it.
  Ports of the core crates (agent, sched, memory, tools) are implemented by `qbot-store`
  (Postgres) or `qbot-gateway` (OneBot); an outer crate implements its own port over
  `qbot-store`'s types beside it. All admission policy (mute, block, capacity, one spontaneous
  run per group) is in the supervisor.

## Conventions that bite

- **Ids are newtypes** (`AccountId`, `GroupId`, `MessageId`, ...) parsed at the boundary; don't pass
  raw integers around. Closed sets are enums, and the schema repeats them as CHECK constraints.
- **Outside text never forms a marker.** Text from members or the outside world that the model
  reads among markers goes through `qbot_core::marker::escape_markers` (or `marker_value` inside
  a marker's value); a new marker name is added to `MARKERS`. Tool results are passed on as is.
- **No CJK in Rust code or comments.** It lives only in `locales/`, `prompts/`, persona files and
  test fixtures; tests build CJK input from `\u` escapes.
- **Wording is data.** Instruction templates are `prompts/*.md` (closed slot sets, tested); every
  short model-facing text is in `prompts/wording.toml` behind `qbot-wording`'s `Text` enum;
  member-facing text is a typed `Msg` in `qbot-i18n` with Fluent catalogs. The Typst reference in
  `send_typst`'s text is `prompts/typst.md`; a test compiles its examples. Markers the code writes
  and parses stay in code. Run a changed prompt through `qbot-eval`.
- **Configuration holds only what a deployment may choose** (`crates/qbot-config/defaults.toml` is
  the whole schema; unknown keys are rejected). Internal tuning is the `Default` of the owning
  crate's settings. A new setting goes in `defaults.toml` with a comment, the example config if
  operators need it, and the conversion in `qbot-config`; credentials are never configuration.
- **Provider calls are accounted in `qbot_llm::meter`.** A new adapter method that reaches a
  provider runs through `meter::measured`, sends HTTP through the shared retry helper (which
  counts requests) and adds tokens or credits where it parses a response. New work that calls a
  provider wraps the calls in `attributed(..)` with its purpose; the app end-to-end test checks
  that the usage rows match the mock servers' requests and that none is unattributed.
- **Every local limit needs a concrete reason** and must not duplicate a provider-side or
  already-implied bound; `docs/architecture.md` section 14 lists them.
- **Schema:** `crates/qbot-store/migrations/`, forward-only: production runs it, so a change is a
  new numbered file, never an edit to an applied one. The in-memory store implementations
  define the semantics, and shared conformance suites run against both.
- **New command:** catalog in `qbot-commands/src/catalog.rs`, handler, `Msg` texts in both catalogs
  (each written natively for its language, not translated word for word), a test in
  `crates/qbot-commands/tests/commands.rs`, and the table in `docs/architecture.md`.
- Comments describe the present, not history. Tests, docs and examples use invented names and
  group numbers.
- Commit messages: one line saying what changed (and why if not obvious), naming the crate,
  command or setting.
