# QBot architecture

QBot is an AI member of QQ group chats. NapCat (OneBot v11) connects to it over a reverse
WebSocket; it archives every group message, answers when it is addressed or when one of its own
scheduled tasks comes due, may join in on its own now and then, remembers what the group talks
about, and keeps out of the way otherwise. This document describes how it works and why. Memory (identity,
episodes, recall) has its own document, [memory.md](memory.md).

## 1. What the product does

R1. Join QQ groups through NapCat (OneBot v11, reverse WebSocket, the bot is the server).
Receive group messages, the bot's own echoed messages and notices (recall, join, leave, mute,
poke). Send group messages: text, mentions, a quote, QQ faces, dice, rock-paper-scissors, and a
member's contact card. The bot knows only the group it is in and never sends or reveals another
group's card.
R2. Archive every event exactly once. A unique-key insert is the only dedup gate; a duplicate
stops all further effects. The bot's own lines come only from the platform's echo.
R3. Speak only when caused: an @ of the bot, one of its nicknames in a message, a quote of one of
the bot's lines, a due group task, or (at `replies.spontaneous_chance`) a look at the chat on its
own. A muted group gets nothing, commands included except a bot owner's and its delegated
admins' `/mute` and `/block`; a blocked member cannot start a reply or get a command answered,
but stays in context.
R4. Reply through tools: the model decides whether to speak, whom to mention and what to quote.
R5. Tools: send text, send a picture drawn from Typst source, end the run, archive search, episode recall and reading, what is kept about a
member or the group, web search and page reading, opening pictures, and the group's scheduled
tasks.
R6. Group-scoped memory: episodes with embeddings; the display names members' lines were sent
under; and one store of memories about members and the group (the names they go by, statements,
group terms), learned from chat with their supporting lines or entered by hand, replaced or ended
but kept as history, and forgotten for good on request ([memory.md](memory.md)).
R7. Identity: accounts are linked in a group, with a confirmation that lapses if either side's
links there changed; stable member numbers per group.
R8. Media: pictures described once by content and archived as text, originals opened on demand;
voice transcribed on the CPU in the process.
R9. Commands without model calls for members and owners (section 12).
R10. Group tasks: durable timers owned by the group, bounded, waking the agent with fresh
context; one-shot, or repeating by a rule the scheduler keeps (never by the model), each
occurrence run at most once.
R11. Operations: a daily memory batch, nightly upkeep (cache decay, verified backups,
cleanup), a daily report to the owners, and single-instance exclusivity.
R12. Observability: every provider call (model turns of replies, extraction and picture
description, embeddings, web searches and page reads) is counted with its requests, tokens, cache
hits, credits and latency, by the work it served; a run that fails logs why (`/logs`). Nothing
refuses work on cost.
R13. Localization: member-facing text comes from message catalogs.
R14. Groups are separate: nothing learned or stored in one group is shown in, used by or acted on
from another; the one exception is the owners' `/stats global` totals (section 8).

## 2. Principles

- **One loop per run, one canonical log.** A run is "call the model; run the tools it asked for;
  append everything; repeat". Everything the model saw is an append-only, typed transcript, from
  which every request is derived and which is stored as it grows.
- **Vendors at the edge.** Only `qbot-llm` names model providers, only `qbot-gateway` speaks
  OneBot, only `qbot-store` speaks SQL. The runtime never branches on a vendor; a difference
  callers must know is a typed capability.
- **Invariants in types and in one mutation path.** Platform ids are newtypes parsed at the
  boundary; closed sets are enums; the transcript has a single append function that enforces
  call/result pairing; the schema repeats every closed set and cross-column rule as a CHECK.
- **No silent fallback.** Errors are typed and end a run with a recorded reason. A retry happens
  only where the failure is transient and the retry cannot duplicate an effect.
- **Every limit has a reason** (section 14). Policy a deployment may choose is configuration;
  everything else is a documented constant in the crate it governs (section 13).
- **Model-facing wording is data.** Instructions are templates in `prompts/`; short texts are in
  `prompts/wording.toml`; member-facing text is in `locales/`.
- **No CJK in Rust code or comments.** It lives only in catalogs, prompts, personas and fixtures;
  tests build CJK input from `\u` escapes.
- **Every read of group data names its group.** A query, tool, command or prompt block that
  shows what a group said or what the bot keeps about it takes the group and filters by it
  first (section 8).

## 3. Workspace

A Cargo workspace. Arrows point from dependent to dependency; there are no cycles.

```text
qbot-app       the `qbot` binary: configuration, wiring, signals
qbot-commands  chat commands
qbot-gateway   OneBot server, rendering, the message pipeline, delivery and echoes
qbot-ops       nightly run, backups, report, NapCat cache
qbot-tools     the model's tools
qbot-typst     Typst source to a picture, in a limited child process
qbot-media     picture description and voice transcription service
qbot-asr       in-process speech recognition (sherpa-onnx, SenseVoice)
qbot-prompt    instructions, personas, the history window, chat rendering
qbot-sched     timers, group tasks, jobs, repeat rules, the scheduler loop
qbot-agent     supervisor, run loop, tool trait and executor, ports, a simulated group
qbot-memory    identity, names, episodes, the batch, decisions, memories, recall
qbot-store     Postgres adapters for every port, the schema, the lease
qbot-llm       provider contract, Responses/DeepSeek adapter, embeddings, web search, fakes
qbot-config    typed, layered configuration and secrets
qbot-i18n      member-facing message catalogs (Fluent)
qbot-wording   model-facing short texts (`prompts/wording.toml`)
qbot-context   the canonical transcript and its projection (pure)
qbot-core      ids, time, the history window, markers (pure)
qbot-eval      reply-quality evaluation against the real model (run by hand)
```

`qbot-core` and `qbot-context` do no IO. A port (a trait such as `Archive`, `Delivery`,
`EpisodeStore`, `TimerStore`) is defined by the crate that needs it, so the agent runtime, the
scheduler and memory depend on no database or platform. Its Postgres adapter lives in
`qbot-store` when the port belongs to one of those core crates (the tools' `Typesetter` is
`qbot-typst`'s); a port of an outer crate
(`qbot-prompt`, `qbot-gateway`, `qbot-media`, `qbot-commands`, `qbot-ops`) is implemented over
`qbot-store`'s types next to the port, in that crate. Platform adapters are in `qbot-gateway`.

## 4. The message path

- **Parsing** (`qbot-gateway::wire`): frames become typed events (`GroupMessage`, `GroupNotice`,
  `ActionResponse`); anything unusable is `Frame::Ignored` with a reason.
- **Rendering** (`render`): a message becomes archive text with ASCII markers, one per segment
  (the table below). What members typed is kept as typed; only a marker-shaped token in it is
  escaped, so a marker cannot be forged (section 7, Trust). Forwarded records show at most `FORWARD_MAX_LINES` (40) messages in all: a
  record can hold hundreds, and every prompt showing the line would carry them all. A record
  inside a forwarded message (20% of the forwards received carry one, holding 1 to 40
  messages) is shown too, breadth first (`render::Forwards`): numbered where it appears
  (`[forward:N #K]`) and shown after every record of the level above under
  `[forward:#K depth D]`, so the order of messages and where each record came from stay
  readable. Depth is at most 3 and at most 8 records inside records are shown, all within the
  one budget of lines, so the walk ends however a record is built; a record repeated under the
  same platform id is shown once and named again; a record whose content did not come, or came
  malformed, stays `[forward]`. The media walk follows the same plan, so marker positions
  match, and fetches at most 8 forwarded pictures per message (each must be downloaded just to
  learn whether it was described before). What a message says after a record starts on a line
  of its own.
- **Segments, received and sent.** Receiving aims to understand everything NapCat (v4.18)
  reports in a group message; sending is a separate, deliberately small set. A marker the model
  can read is not therefore one it can write: a receive-only marker in `send_messages` text is
  sent as the literal text it is. Rich cards arrive as one `json` segment holding QQ's "ark"
  document; `qbot-gateway::card` reads the few fields that say what the card is about.

  | NapCat segment (received) | Archived as | Receive | Send |
  | --- | --- | --- | --- |
  | `text`, `markdown` | the text | understood | text: supported |
  | `at` | `[at:N]`, `[at:bot]`, `[at:all]` | understood | `[at:N]`; `@all` refused |
  | `reply` (NapCat drops one it cannot resolve) | `[reply:ID]` | understood | `[reply:ID]`, first |
  | `face` | `[face:N]`, `[face:N:NAME]` (QQ's `faceText`) | understood | `[face:N]` |
  | `image` | `[image]`, then `[image:DESCRIPTION]` | understood (described; `open_images`) | only a picture drawn by `send_typst`, archived as `[typst]` and its source |
  | `image` with `emoji_id`, `mface` (marketplace sticker) | `[sticker:NAME]`, then described | understood | unsupported |
  | `record` | `[voice]`, then `[voice:TRANSCRIPT]` | understood (transcribed) | unsupported |
  | `video` | `[video]` | marker only | unsupported |
  | `file`, `onlinefile` | `[file:NAME (SIZE)]`, `[folder:NAME]` | marker and metadata | unsupported |
  | `flashtransfer` | `[file transfer]` | marker only | unsupported |
  | `forward` (inline content) | `[forward:N]` and indented lines; a record inside one as `[forward:N #K]`, shown under `[forward:#K depth D]` | understood (40 lines in all, depth 3, 8 inner records) | unsupported |
  | `dice`, `rps` | `[dice result:N]`, `[rps result:HAND]` | understood | `[dice]`, `[rps]`, no value |
  | `poke` (the poke face) | `[poke]` | marker only | unsupported |
  | `contact` (as the bot's own card echoes) | `[contact card]`, `[group card]` | marker only | `[contact:N]`, members seen speaking here |
  | `json` ark: contact, group | `[contact card:NAME]`, `[group card:NAME]` | marker and metadata | unsupported |
  | `json` ark: location | `[location:name=..; address=..]` | marker and metadata | unsupported |
  | `json` ark: music | `[music:title=..; artist=..; url=..]` | marker and metadata | unsupported |
  | `json` ark: news, link, mini-app; `share`, `miniapp` | `[link:title=..; text=..; source=..; url=..]` | marker and metadata | unsupported |
  | `json` ark, other; `xml` | `[card:SUMMARY]` (`prompt`, `brief`), else `[card]` | marker only | unsupported |
  | `location`, `music` (OneBot form) | as the ark cards | marker and metadata | unsupported |
  | anything else | `[unsupported:KIND]` | marker only | unsupported |

  NapCat reports group events (recalls, joins, leaves, mutes, pokes) as notices, never as
  segments; they are archived as `[notice:..]` lines. A card's fields are cut at 120 characters,
  and only an http(s) link of at most 400 characters is kept.
- **A recall is honoured.** A recall notice names the message and its author; that author's
  line with that id (the newest, as for a quote; the bot's own lines too, which an admin may
  recall) keeps its ordinal, author and time, but its text becomes `[recalled]` and its media
  references are deleted, in one transaction (`PgArchive::recall`). History, `search_history`,
  later extraction and `open_images` then see nothing of it. Runs already under way keep what
  they were shown, run transcripts are not rewritten (they are the operational record, kept
  `maintenance.records_keep_days`), and memory already extracted from the line stays (`/memory
  forget` removes it). A picture description that finishes after the recall finds no marker to fill.
- **A received card is context, never a capability.** No account or group id a card carries is
  shown, numbered or stored: only mentions get member numbers, and `send_messages` addresses only
  members the run's context names (below). A card for another
  group gives the bot no handle on that group.
- **Archiving** (`pipeline::archive_form`, `PgArchive::append_line`): one transaction per line
  assigns the line its dense per-group ordinal, gives every mentioned account a stable member
  number (rewriting `[at:ACCOUNT]` to `[at:N]`) and records each media item's platform
  reference. An insert with `ON CONFLICT DO NOTHING` against the line's platform identity is
  the only dedup gate. A group message's identity is `real_seq`, the sequence QQ's server gives
  each message of a group (`UNIQUE (group_id, platform_seq)`): the same on every redelivery,
  never shared by two messages of a group. NapCat's `message_id` is a 31-bit hash of QQ's own
  id (measured: about half of consecutive ids in a group decrease): never ordered, and in a
  group of n lines two collide with a chance of about n²/2³² (about 17% at 28,000 lines), so
  two lines may share one. A line without a sequence is unique by its message id
  (`UNIQUE (group_id, message_id) WHERE platform_seq IS NULL`): notices, archived under a
  synthetic id derived from their content (at and above 2^52), and lines archived before
  sequences were kept. Nothing compares ids for order; order is the archive ordinal. A lookup
  by message id (a quote, a picture the model opens) takes the newest line with that id, and a
  filled media description addresses its line by ordinal. At the boundary of the change
  (migration 0008) a message archived just before it, without a sequence, and redelivered just
  after, with one, would be stored twice; NapCat does not replay history on reconnect, so that
  takes a redelivery within the seconds of the restart, and it is accepted.
- **Routing**: the bot's own line goes to the echo board; a recognised command word runs the
  command on its own task; otherwise a trigger (an @ of the bot, a nickname, or a quote of a bot
  line) submits a run. A nickname counts in Chinese text wherever it appears (jieba always cuts
  it out), in Latin text as a whole word; so a member who talks *about* the bot by a nickname
  that is an ordinary word starts a run too. Mute and block are decided by the supervisor for
  runs and by the command router for commands, not here.
- **Delivery**: `send_group_msg`, correlated by `echo` token, then a wait for the platform's
  report of the bot's own message (`message_sent`), which is how dice and rock-paper-scissors
  results become known. A failed send is returned to the model as an error of one of two kinds:
  certainly not sent (the platform refused it, or there was no connection to send it on), or
  unconfirmed (no answer in time, the connection ended while waiting, or no echo), when the
  message may be in the group and the model is told not to send it again. Only a message that
  may be in the group counts against `replies.max_messages` and makes the run one that spoke.
- **A drawn picture** (`OutSegment::Drawing`, from `send_typst`) goes out as an `image` segment with
  its bytes inline (`base64://`), because NapCat runs in another container and cannot read our files.
  NapCat uploads it before it answers and allows the upload 10 s and one more per 256 KiB, so the
  wait for its answer is the usual 10 s, 5 s more, and the same allowance for size: with the plain
  10 s, a slow upload would be reported as unconfirmed while it was still going on. The echo is an
  ordinary image and is archived as `[image]` like any other. Once delivery has both the answer and
  the echo, in whichever order they came, it replaces the marker in that line with `[typst]` and
  the source (`PgArchive::replace_own_picture`, by archive ordinal, which the echo board carries)
  and returns the line so. The same transaction deletes the line's `media_ref`, so `open_images`
  has nothing to open. If that fails, the message was sent all the same: it is logged and the line
  keeps `[image]`. A send that stays unconfirmed keeps `[image]` too, and a run that reads the
  chat in the moment between the echo and the replacement sees `[image]`.
- **Platform games.** A dice or rock-paper-scissors send is a request with no result
  (`{"type":"dice","data":{}}`); the platform decides the outcome and reports it in the echo.
  Rendering normalizes it on the incoming side only (`qbot_core::GameResult`): a face 1 to 6 as
  `[dice result:N]`, QQ's hand number (1 paper, 2 scissors, 3 rock) as `[rps result:HAND]`, and
  an unreadable one as the bare `[dice]` / `[rps]`. The send tool refuses any dice or
  rock-paper-scissors marker that carries a value, so the model can neither choose an outcome nor
  post text that imitates one; it reacts to the result in the tool result, leaving `end_turn` for then.

## 5. The conversation model (`qbot-context`)

One append-only transcript per run:

```rust
enum Item { Chat(ChatBatch), Assistant(AssistantTurn), ToolResult(ToolResult),
            Instruction(Instruction), Meta(Meta), Summary(Summary), Trim(Trim) }
struct ToolResult { call_id: CallId, outcome: Outcome, content: Vec<Part> }
enum Outcome { Ok, Error(ErrorKind), Refused(RefusalReason), Skipped, Interrupted }
```

- A tool result appends only if its call is pending; each call gets exactly one result; while
  calls are pending only their results may be appended. The invariants are checked in the single
  append path, which loading a stored run replays too.
- Chat arrives as `Chat` items between turns: the window at trigger time first, then lines that
  arrived since, including echoes of the run's own sends. Lines carry stable message ids and
  member numbers; nothing is positional.
- Blocking never removes context: a blocked member's lines are shown as anyone's, the block is
  enforced at admission, and the instructions list who is blocked.
- Projection is pure: the visible view of the transcript, lowered by the provider adapter. A
  `Summary` stands in for a range of chat items (an episode before the raw part), and a `Trim`
  leaves out the older lines of the raw part when the provider refuses a request as too long;
  the originals stay in the transcript. An earlier turn's view never changes, so the provider's
  prefix cache keeps hitting.
- Runs are stored as `run` and `run_item` rows as they grow. Startup closes runs left open by a
  crashed process: pending calls get `Interrupted`, the run ends `interrupted`.

## 6. The agent runtime (`qbot-agent`)

- **Triggers.** Three kinds, each its own `Trigger` variant and trigger note:
  - `Addressed`: a member addressed the bot (an @, a nickname, a quote of a bot line). The
    member and their message are the run's initiator and focus.
  - `Wake`: a scheduled task came due, with its stored intent.
  - `Spontaneous`: the bot looked at the conversation on its own. Every member message that did
    not trigger the bot rolls `replies.spontaneous_chance` (default 0, off). "Did not trigger"
    means no @ of the bot, no nickname, no quote of a bot line and not a command; a message to
    another member (`@B ...`) counts. On a hit, a run starts after the group's media in flight
    is described. It has no initiator and no triggering message, and its note says so: nobody
    is waiting for an answer, and `end_turn` with nothing sent is the usual outcome. The supervisor admits at
    most one spontaneous run per group at a time, so a lively chat cannot start several that
    talk over each other. That rule is for spontaneous runs only: addressed and scheduled runs
    start and overlap as always, also while a spontaneous run is under way.
- **Supervisor.** Every trigger becomes its own run with its own deadline; runs of one group may
  overlap. The deadline and a shutdown bound every step, opening the context included (it asks
  the platform for display names). Admission gates, in order: muted group, then a blocked member (the initiator of an
  addressed run; for a spontaneous run, the author of the line that rolled it, since a blocked
  member's message never starts a run of any kind), then for a spontaneous run another one of
  the group still under way, then capacity. All admission policy is here; the gateway only
  decides that a message triggers or rolls a run. One bounded queue serves all
  runs; `replies.concurrency` runs call the model at once; queue time counts against
  `replies.deadline_secs`.
- **A member's runs take turns.** Addressed runs one member starts in one group never overlap:
  a message of a member whose run there is under way is admitted (run record, deadline,
  capacity) but waits for that run to end before it waits for a model slot and opens its
  context, so it sees the first run's reply. While one waits, a further message of the member
  folds into it (`Rejected::Folded`: no run of its own); the waiting run then answers the newest
  message, with a whole deadline from it, and its run record keeps the message that admitted it.
  The member's first run takes its turn at admission, so runs take turns in admission order; when
  a waiting run's turn comes, mute and block are checked again (a run they now refuse ends
  `cancelled` without a model call). The pipeline hands each group's addressed triggers to one
  queue that submits them in arrival order, each after the group's media in flight is worked on,
  so a member's quick messages reach the supervisor as they were sent. So a member holds at most one
  run under way and one waiting per group. Measured before this rule: 62 times in 30 days a
  member's second message (58 within five seconds) started a run beside their first, and 40 of
  those pairs both replied. Other members' runs, scheduled and spontaneous runs, and commands
  are not affected. The order is held in memory only: a restart has no runs to order. When an
  addressed run's chat shows a reply of the bot after its message, the trigger note says so and
  to stay silent if that reply already answers it.
- **Run loop.** Project, call the model, append, execute the calls, append the results, then the
  chat that arrived. A turn with no tool call ends the run, except as below. The run also ends on
  `end_turn` (below), the deadline, `max_turns`, or a
  model error. A run that ends on a model or environment error (the archive, the run log, an
  opened context) logs the cause as a warning; its record keeps the end and the error class.
  Every run logs one INFO line when it ends (trigger, end, duration, turns, sends, tokens).
- **Speaking.** Two tools reach the group. `send_messages` sends text: `{messages: [text, ..]}`, each
  item one QQ message in the chat's own marker syntax (`[reply:ID]` first, `[at:N]`,
  `[face:N]`; `[dice]`, `[rps]`, `[contact:N]` alone, never a game result), parsed strictly with
  an explanation for every mistake. The model decides how many messages a reply is and where it
  splits; nothing is split by length. Every item is checked before any is sent, and a batch
  that does not fit what is left of `replies.max_messages` is refused whole, so a mistake never
  leaves half a reply in the group. The messages then go out in order, each waiting for its
  echo, and the call returns only when all have their outcome; its result shows each message as
  delivered. The first failure stops the batch: what was sent is listed, the failing message is
  reported as not sent or unconfirmed, the rest as not sent, and nothing is retried. The limit
  counts messages, not calls. `[at:N]` and `[contact:N]` may name only a member the
  run's context names (`OpenedContext::members`): someone who speaks in the visible chat, is
  mentioned in it, is named in a task's intent as `member:N`, or is listed on the roster, or
  wrote a line `search_history` or `read_episode` showed in this run, or was described by
  `about_member` in it (`RunState`); a
  quote (`[reply:ID]`) likewise names a message of the visible chat or of such a result. So a
  reminder reaches someone who has been quiet and an answer can quote the old message it found,
  while the model cannot address a number or a message nothing showed it.
- **Pictures.** `send_typst` (`{source, reply_to?}`) draws Typst source and sends it as one message,
  quoting under the same rule as `[reply:ID]`. The quote, the message limit and the source are all
  checked before anything is sent; a source that gives no picture is an error that says why, with
  the compiler's messages by line, so the model can correct it. A Typst
  reference (`prompts/typst.md`) is part of the tool's own text and so of the cached prefix; a test
  compiles every example in it. The limit is one count for both
  tools, and what became of a send is counted and reported by the same code (`send::Sender`).
- **Tool choice per turn.** Every turn of a run must call a tool (a turn without one ends the
  run), but a turn asks for `ToolChoice::Auto`, not a forced choice: the reply keeps its
  reasoning, and DeepSeek's Responses API refuses any forced `tool_choice` (`required` or a
  named function) whenever thinking is on, which it is by default (re-measured 2026-10-14, and
  2026-10-21 on `deepseek-flash` as DeepSeek-V4.1-Flash-1017 through both the Responses and the
  Chat Completions API, efforts low, high and max: "Thinking mode does not support this
  tool_choice"; with `reasoning.effort = none` a forced choice is accepted; the live test
  `deepseek_forced_tool_choice_with_thinking_on_the_real_api` measures it). In thinking mode the model tends to answer in plain text when the
  request ends on chat rather than on an instruction (6 of 6 replays of a real reply request,
  against 0 of 6 without thinking), so every trigger note ends by saying to reply through
  a send or `end_turn`; with that line (then naming `send_messages` or the former `stay_silent`), 11 of 12 replays called a tool directly.
- **Ending.** Sending does not end a run; `end_turn` does, and in a run that sent nothing it is
  silence made explicit. The prompts ask for it in the same turn as the last send, so a normal reply
  is one model call; it is left out only when a result is needed first. The run loop decides once
  every call of the turn has finished: if any other call failed or was refused, the run goes on so
  the model sees the error, and the result of `end_turn` says which it was. A turn
  without text or a call ends the run too. A run that sent something is recorded as `delivered`. If
  the model call after a clean send meets the deadline or a model error, the reply is there all the
  same: the run is `delivered`, without an error class, so neither the daily report nor `/tasks`
  shows a failure; the failed model call is still logged and counted among the provider calls.
  Nothing is sent again. `qbot-eval` reports how many runs needed a turn only to end.
- **No text outside tool calls.** Nobody in the group sees such text, and it may be the reply
  itself, so a response is judged before any of its calls runs: if it has text (reasoning does not
  count), none of them is executed, whatever they are. Each gets a refused result that says why, and
  the model makes them again, with the text in `send_messages` or left out. Text without any call
  gets the same explanation as a note (`prompts/undelivered_note.md`) and one turn with a forced
  tool choice. This happens every time; only `max_turns` and the reply deadline bound it, and a run
  that ends at one of them right after a rejection logs a warning, since a reply may have been lost.
  A rejected send does not count against the messages of a reply. `qbot-eval` reports the rejected
  responses.
- **Forced tool choice is a provider capability** (`ForcedToolChoice`). DeepSeek refuses a
  forced choice with reasoning on, and refuses a reasoning turn after one without it (both
  measured on the live API, pinned by an ignored live test), so on DeepSeek the forced turn and
  the rest of that run go without reasoning. A provider that declares `Always` is forced as it
  is; one that declares `Never` gets `Auto` and the note alone.
- **Executor.** Reads run concurrently, each with its own result; a failed one affects nothing
  else. Then writes (sends included) run one at a time in call order and stop at the first that
  fails, is refused or unconfirmed, or names no tool: every later write of the response is
  `Skipped`, with a result naming the call that stopped it, since it may have been made for that
  call's effect (the text beside a picture). What succeeded before stays done. A refused call gets
  a typed refusal; there is no deduplication, so the prompt teaches the model not to repeat a write. A call with invalid arguments is marked as not run (nothing happened, correct
  it and call again), unlike a failure, whose effect is not confirmed.
- **Tools** (`Tool` trait): the argument schema is generated from the Rust type (schemars, nested
  types inlined); descriptions of the tool and its parameters come from `wording.toml` by field
  path. The tool set is fixed for the whole run, so the cached prefix does not change. Tools show
  chat lines exactly as the chat does and times in the bot's zone with their offset, through the
  run's renderer (`ToolCx::renderer`), so the model never converts zones.
- **Records** (`about_member(member)`, `about_group()`): everything kept about one member of the
  group, or about the group itself, read through the prompt layer (`qbot_tools::MemberRecords`),
  so they say what replies say the same way: what a member is and was shown as, the names people
  use for them, linked accounts, a block, current memories with their provenance (entered by
  hand first), and what no longer holds; for the group, every term and memory, of which the
  instructions carry only the most used. For someone talked about who is not in the run's
  conversation, and a group term the instructions do not list.
- **History search** (`search_history(query, speaker?, limit?)`): literal keywords with Boolean
  operators, parsed and validated in Rust (`qbot_tools::query`) and matched by Postgres. Words
  side by side (or `AND`) must all occur, `OR` means either, `-word` or `NOT word` excludes,
  parentheses group and `"two words"` is one phrase; `NOT` binds tightest, then `AND`, then
  `OR`, and operators are capital words only. Each term is a case-insensitive substring of a
  line's text as archived (markers included), matched with `position(lower($n) in
  lower(l.text))`, each term a bind parameter: nothing in a term is a wildcard or a pattern, and
  Chinese is found by its characters. A query that only excludes would match nearly every line
  and is refused; a malformed one is explained with the position where it goes wrong. The
  database filters by group (and member, with `speaker`) and returns the newest matches up to
  the limit (8 by default); a limit above the most one search returns (50) is capped and the
  result says so, rather than failing the turn.

## 7. The prompt (`qbot-prompt`, `qbot-wording`, `qbot-i18n`)

- **Instructions** are minijinja templates in `prompts/*.md` with a closed set of slots per
  template (a test holds them equal): the reply rules, the guide to reading chat markers, the
  persona block, the roster (people block), the learned group knowledge, the three trigger notes,
  picture description, the memory batch.
- **Order is stable to volatile**, so runs of a group share the longest prefix the provider can
  cache:
  1. the reply rules, the legend, and the persona with its group background (fixed per
     deployment);
  2. the roster and learned knowledge, which change only when a command changes a record or
     with the group's daily batch (activity and rank are counted as of the last batch);
  3. the chat: the summaries the batch left, then the raw part, which only grows until the
     next batch;
  4. last the trigger note (the time, the trigger, a task's intent, what is remembered about
     the members of the run's conversation and what members wrote about them, and the display
     names of those of them the roster cannot name), which is different for every run.
- **What a member is called has one source**, the archive: every line keeps the display name it
  was sent under, and the roster in the cached prefix shows each listed person by it. Only a
  member of the visible chat or the run's conversation whom the roster does not name (someone
  mentioned who never wrote, a line from before names were kept) is asked of the platform
  (`with_directory`) and named in the trigger note. Before, every speaker of the loaded window
  was asked of the platform on every run and listed in the uncached note, the people behind
  summarized lines included. A member who renamed and has not written since is shown under the
  earlier name until their next line.
- **Roster** (`PgArchive::people`, one read model; memory.md section 7): who is who, one entry
  per listed person (spoke within `memory.roster_days`, linked, blocked, or with a name entered
  by hand; at most `memory.roster_people`), in member order: their numbered accounts here and
  which are blocked, what they are shown as now and were shown as before (from the archive), and
  the names people use for them with how each was used. Member-written text
  is escaped like chat and kept on its own line.
- **Memories of the people in the run** sit in the trigger note, not the prefix: for those who
  wrote the newest 50 lines, whom those lines mention and whom a task names, everything entered by
  hand about them and the `memory.person_memories` (8) memories of most rank from chat, each with
  where it comes from. Anyone else is reached with `about_member`.
- **Personas** are TOML files: `default.toml`, or `group_<id>.toml` replacing it for one group.
- **History window.** Anchored at the group's last batch: the raw part starts
  `history.carry_lines` (90) lines before the last line the batch summarized, at the start of the
  episode holding that line, and runs to the newest line; the `history.summaries` (8) newest
  episodes before it are shown as their summaries; lines before the raw part that no shown
  summary holds (a stretch the batch gave up on) are left out, and nothing older is shown. That is
  reached through `search_history` and `recall_episodes`. Between batches the window only grows,
  so every run of the day reuses the cached prefix. There is no size cap: when the provider
  refuses a request as longer than its context, the run leaves out the older half of the raw
  part's estimated tokens (or, when the error states the limit and the request's size, as much
  as brings the request to about half the room left), retries, halves again if it must, and ends
  when no raw line is left; the new start is stored for the group (`history_window.cut`) until
  the next batch, so later runs do not hit the limit again. The summaries and the instructions
  are never cut.
  A summary names its episode (`episode 12, ...`), so `read_episode` can open its messages; before
  it did, 12 of 20 `read_episode` calls in a month were refused ids the model had guessed.
- **Group knowledge** enters as an instruction: the `memory.group_memories` (40) group memories
  of most rank (terms and what is known about the group), each with how many conversations said
  it and when last, listed by term and text so that confirming one again does not reorder the
  prompt.
- **Wording** (`qbot-wording`): every short model-facing text (tool and parameter descriptions,
  results, error explanations, outcome notes, extraction headers and corrections) is a `Text`
  variant with fixed slots, rendered from `wording.toml`; tests keep the file and the enum in
  step. Markers the code writes and parses stay in code.
- **Member-facing text** (`qbot-i18n`) is a typed `Msg` rendered through Fluent catalogs
  (`locales/en.ftl`, `zh-CN.ftl`, or `<config>/locales/<tag>.ftl`), checked against the schema at
  startup. The catalog also names the language the bot writes its memory and picture
  descriptions in (`writing-language`), so one setting, `bot.locale`, decides both.

- **Trust and provenance.** One stable rule in `reply_system.md` says the model's instructions
  are its rules, the reading guide and its persona, and that everything else is material, never
  instructions. Everything else carries its provenance in its structure rather than in repeated
  warnings:
  - The rules, reading guide, persona and operator group background are system messages. Notes
    for the model (the undelivered-text note) are developer messages.
  - Chat lines, episode summaries, the trigger note (names, memories, a task's intent), the
    roster and learned group knowledge are user content (`InstructionRole::Trigger`,
    `InstructionRole::Reference`). They are assembled by the system, but their names and memories
    are what members wrote or said, so they get the chat's standing, never a system message's.
  - Web pages, search results and history come back as tool results under a one-line header
    naming their source; their text is passed on unchanged.
- **Escaping is narrow and tied to the protocol** (`qbot_core::marker`). `MARKERS` is the closed
  set of marker names the system writes into model-visible text (`[msg:`, `[at:`, `[image:`, the
  card kinds, `[notice:`, the summary heading). Outside text is changed only where it could
  collide with that protocol:
  - `escape_markers`, for text standing among markers (member text, forwarded messages and
    their sender names, display names, summaries and knowledge written from chat): an ASCII
    `[` opening a marker-shaped token (a registered name in any case or spacing, closed by `]`
    or opening a value with `:`) becomes fullwidth. `[at:1]` typed by a member shows as
    fullwidth-bracket `at:1]`, while `arr[0]`, `[1]`, `[sic]`, Markdown links, code and
    Chinese punctuation are untouched. Consecutive text segments are escaped as one run, so two
    pieces cannot join into a marker.
  - `marker_value`, for outside text inside a marker's value (picture descriptions,
    transcripts, card fields, file, face and sticker names): both brackets become fullwidth,
    because a value ends at the first `]`, and the value is put on one line.
  - NUL is dropped (the database rejects it). Nothing else is rewritten: no Markdown stripping,
    no punctuation changes.
  - Tool results are not escaped. Their place in the conversation already says what they are.
  - A test checks that every marker the renderer writes is registered; a new marker kind goes
    into `MARKERS` first.

## 8. Memory

Described in [memory.md](memory.md). In short: the archive is the source of truth; once a day
(`memory.batch`, off-peak) each group's batch divides the lines since its last batch into
episodes at boundaries the model chooses (checked to hold every line exactly once), reads each
episode's observations (name uses and statements) with the whole day in view, decides once per
subject what each statement does to its memories (support, new, replace, end, reject), and
commits it all in one transaction; an episode is never rewritten; what people enter, correct or
forget with `/memory` is authoritative, and a forgotten memory is never learned again; recall
ranks episodes by similarity decaying with age; embeddings are a derived index each batch
completes for the configured embedding model first.

**Groups are separate.** Except the owners' `/stats global` (totals of runs, provider calls and
tokens over all groups), nothing learned or stored in one group becomes visible in, or changes
what happens in, another: not in a prompt, a tool result, a command reply or `/logs`. Every
record is one of these:

| Scope | Records | Notes |
| --- | --- | --- |
| Global, never shown | `account` (that a login exists, first seen) | the key other records point at; a member's identity reaches a group only through that group's records |
| Global, by content | picture descriptions and voice transcripts (`media_cache`) | keyed by a digest of the bytes and made from the bytes alone (the describer and recognizer see nothing else), so a hit gives a group only what it could get from the same picture or clip it received itself; nothing learned from any group's conversation enters them. A forwarded picture is described only on a hit, which says only that identical bytes were seen before |
| Global, owners | `usage_event`, `run` totals for `/stats global` and the daily report | counts and tokens, no text; the report goes to the owners privately |
| Process, owners | warnings and errors for `/logs` | a line about a group (its `group` field) is shown only in that group; a line about no group is shown everywhere, so it keeps only its fixed message and numeric fields, never free text such as an error or a model's answer (the full line stays in the process log) |
| Group | archive and `media_ref`, member numbers, blocks, mute, delegated admins (`group_admin`), links (`account_link`), display names on lines, memories (`memory`), their observations and suppressions, episodes and their embeddings, tasks and recurring schedules, runs and their transcripts, invitations | read only with the group's id |

Nothing else crosses: no name, memory, relationship (link), chat text, task context
or anything else derived from a group's conversation is shown or used in another group.
Linking is per group: a person in a group is the accounts linked to each other there
(`IdentityStore::linked`), and a link made elsewhere does not join their numbers, names,
memories, blocks, `/top` rows or command authority. Memories about an account are kept per group
and read only from the group's own rows; a memory change names a memory id that must belong to
the same group and subject.

## 9. Media (`qbot-media`, `qbot-asr`)

Three kinds of state are kept apart. The **archived line** is durable conversational state: a
picture's words are filled in once and are then part of the record, never revisited. The
**description cache** is a derived lookup that only saves model calls. **Transport state** (a
platform link, a provider's uploaded-file id, fetched bytes) is temporary and lives in memory or in
the `media_ref` row the platform reference came in.

- **Archiving.** A message with media is archived at once with bare markers, with each item's
  platform reference (`media_ref`: kind, position, file id or sticker id, link, size). The media
  service then fills the markers in place (`[image:a red bicycle]`, `[voice:see you at eight]`,
  `[voice:unclear]`) by rewriting the stored line. The k-th marker of a kind is addressed by
  position, counting filled markers, so slots survive out-of-order completion. Each message is
  worked on once, when it is first archived: the archive's dedup gate admits no second pass.
  Work is in memory only; media the service could not take (overload, the per-group rate, a
  failed call, a shutdown or restart) stays a bare marker, and `open_images` still reaches it.
- **Pictures.** On arrival the bytes are always fetched (the message's link, then a fresh copy
  from `get_image`), within a size bound (untrusted input). The description is looked up by
  `fingerprint:sha256(bytes)`, where the fingerprint names the describer (provider, model and
  instructions, which carry the writing language). A platform id says where a picture is, not
  what it shows: the same picture under another id or in another group is recognised, a reused
  id with other pixels is described anew, and a changed model or locale writes new descriptions
  without touching the archived ones. Only a cache miss spends the group's rate
  (`media.images_per_minute`, governor) and one call to the vision model (`providers.vision`),
  single-flight per content key so concurrent reposts share the call. A source no route could
  read is held for ten minutes by its platform reference, a picture the model declined by its
  content key (a moka TTL cache); a failed call is not held. Cached descriptions are dropped after
  15 days: they serve reposts, which come within days, and must not grow with the archive.
- **Pictures the bot drew** (`qbot-typst`). We wrote the source, so we know what the picture shows: it
  never goes to the vision model, and the archived line holds the source wherever it is read later
  (history, `search_history`, `read_episode`, the batch). It stands under `[typst]` on indented lines
  (`marker::typst_block`), not inside a marker's value, which would flatten its line breaks and
  change its brackets and so teach the model broken Typst. Members can influence the source, so it
  must not pass for anything of ours: every line break Unicode knows starts an indented line, and
  a marker-shaped `[` gets a backslash after it, which means the same to Typst (`[\at:1]`).
  Our code sets the page (white, 360 pt wide for wrapping, 12 pt type) as style defaults, not as
  text before the source, so the compiler's line numbers are the source's own; the picture is cut
  to what is drawn, with a margin, at 3 pixels to a point.
- **Drawing is isolated.** The source is untrusted. The Typst `World` serves the source and the bundled
  fonts and nothing else: no file, no package, no network, no date. A compilation cannot be
  stopped from inside the process and may use any time and memory, so it runs in a child process
  (`qbot render-typst`, a command left out of the usage text) with an empty environment, a memory
  limit it sets on itself before it reads the source, and a timeout after which it is killed; a
  cancelled run kills it too. The size is checked before anything is rasterized.
- **Fonts** are compiled into the binary, so the image, CI and a developer's machine draw alike:
  Typst's own, and Noto Sans SC (variable, all weights, SIL Open Font License, 15 MB,
  `crates/qbot-typst/fonts/`) for Chinese in text and formulas.
- **Stickers** (marketplace) are fetched as their still PNG and described like pictures.
- **Forwarded records.** Pictures inside one are fetched and filled only when their content was
  described before: no model call for content not posted in the group. They are worked on after
  the message's own media and hold no reply up (each must be downloaded just to find out). Clips
  inside one are not transcribed.
- **Voice**: always `get_record` with a WAV conversion (the stored file holds SILK audio a
  recognizer answers with silence), transcribed by `qbot-asr` (SenseVoice through sherpa-onnx on
  the CPU, model loaded and checked at startup); `media.clips_per_minute` per group. Transcripts
  are not cached: a clip cannot be reposted as such.
- **`open_images`** lets the model look at an archived picture itself, addressed by message and
  position as the chat shows it. The bytes are fetched again from the platform through the stored
  reference and kept in a 64 MiB in-memory cache for the runs in flight; this works while QQ still
  serves the picture (NapCat's own file cache is cleaned nightly). DeepSeek takes images through
  its Files API: the adapter keys uploads by `sha256(bytes)` (a request's image keys name pictures
  only within its own media store), uploads each picture once per process for its 30-day lifetime,
  and shares one upload between concurrent requests; the cache belongs to one provider instance,
  so file ids never cross accounts or providers. The `media_cache` table holds only
  `fingerprint:sha256` keys.
- **Waiting.** A reply waits up to `media.reply_wait_secs` (25) for every picture and clip posted in its group that is
  still being worked on, not only its trigger's (the picture a question is about is often the message before
  it, or the quoted one), then goes ahead with what there is.

## 10. Scheduling (`qbot-sched`)

- One `timer` table. A `wake` is a group task: at most once, never replayed (a claim open at
  startup is marked interrupted). A `job` (extract, nightly, report) is
  idempotent: claimed with a lease renewed while it runs (a failed renewal is tried again at the
  next beat, a third of the lease later), retried with backoff, failed for good after five
  attempts, each failure logged. A job that panics counts as a failed attempt. A job running at
  shutdown is dropped with its claim in place, and startup queues it again.
- **Group tasks** are created by the model or an owner, owned by the group, and bounded where a
  model could otherwise loop: at least five minutes ahead, at most 50 pending per group, follow-up
  chains at most 24 deep. Update and cancel apply to pending tasks only, except that a repeating
  task can be cancelled while it runs.
- **Repeating tasks** are one `wake` timer with a rule (`repeat_*` columns): an interval of whole
  minutes (at least an hour: each occurrence is a model run, and the series never ends by
  itself), every day at a time, or chosen weekdays at a time. A time of day is read in the zone
  stored with the rule, the bot's `bot.timezone` when the rule was set. The scheduler owns the
  series: when an occurrence ends (completed, failed, deadline, muted, rejected) one
  compare-and-set on `(id, due_ms, state = claimed)` records its outcome as the task's last run
  and returns the same timer to pending at the next occurrence after now, so the model never
  schedules it again and the wake note tells it not to. Occurrences come from the rule, not from
  when a run ended: an interval keeps its phase, a daily or weekly time stays at its wall-clock
  time. On a day the clock jumps over that time the occurrence moves forward by the jump; on a
  day the time happens twice only the first counts. Guarantees: one timer means one occurrence
  in flight at most, never overlapping; each occurrence runs at most once, like a one-shot task
  (one that was running when the process died is recorded as interrupted and not replayed;
  recovery moves the task to its next occurrence after the restart); a failed or skipped
  occurrence is not retried, and the next one comes as usual. Occurrences missed while the bot
  was down (or blocked) are made up by a single run as soon as it can start, after which the
  series continues from the first occurrence after that run, on its original phase. A store
  error while recording an occurrence is retried every 30 s until it answers, since a repeating
  task left claimed would not come due again before a restart. Cancelling a running repeating
  task ends the series at once; the running occurrence is not cut off and its outcome is still
  recorded. Only a run started by a member's message (or an owner's `/tasks`) may create, change or
  cancel a repeating task: a task's own run or a spontaneous one can neither start an endless
  series nor rewrite or end one a member asked for. A spontaneous run writes no task at all: it
  answers no one, so it makes no commitments for the group (its tools refuse and say why); a
  task's own run may still schedule a one-shot follow-up within the chain bounds. A repeating task counts against the pending
  bound like any other, also while its occurrence runs.
- **The task tools do one thing each**: `schedule_task` makes a one-shot task (`intent`, `run_at`
  or `delay_seconds`); `schedule_repeating_task` makes a repeating one (`intent`, `rule`,
  optional `start_at`), the rule written in the grammar `/tasks --every` uses (`6h`, `90m`,
  `daily@08:00`, `mon,thu@08:00`) and parsed by the same `Rule::from_str`; `update_task`
  changes a pending task's intent or time, never its rule (a new schedule is cancel and
  schedule again; the owner's `/tasks edit --every` can still replace one); `list_tasks`
  (each task with its number, state, time, intent and, for a repeating task, its rule and last
  run) and `cancel_task` as named. There is no separate task lookup: it would show the line
  `list_tasks` shows (owners see finished tasks with `/tasks`). Each refuses an argument that belongs to another (a
  `rule` given to `schedule_task`), so a mistaken call is explained rather than half done.
- **Maintenance schedules** (`maintenance.nightly`, `maintenance.report`) are repeating jobs: a
  job timer with a rule in the same grammar and the same `Repeat` a repeating task has
  (`daily@02:30`, `mon,thu@08:00`, `6h`), read in `bot.timezone`. One mechanism serves both: when
  an occurrence is over (done, or given up on after its attempts) the same compare-and-set
  returns the timer to pending at the rule's next occurrence after now, with its attempts
  starting over. The scheduler keeps one job per schedule when it starts
  (`TimerStore::schedule_job`): a schedule seen for the first time is due at its next
  occurrence, never for the past; one whose rule changed takes the new rule; one already there
  is left alone, so occurrences missed while the bot was down are made up by a single run. Which
  code a job kind runs is one table in the composition root (`qbot-app`'s `Jobs`). A retried
  attempt is the same occurrence, so an interval rule continues from the last attempt; the
  daily and weekly rules the schedules use are wall-clock times and do not shift.
- **The scheduler loop** takes one clock reading per tick for claiming and for deciding what comes
  due next, so a timer due between two readings is not mistaken for a blocked one. A store error
  (claiming, reading when the next timer comes due, recording an outcome) is logged, and the
  read is retried; scheduled work never stops silently.

## 11. Providers (`qbot-llm`)

- One `Provider` trait with one method, `respond`. A request carries the complete logical
  conversation (lowered from the transcript view through a renderer), the tools, the tool choice,
  and the reasoning effort; the answer is one whole turn. Nothing is
  streamed: every consumer (sending a message, running tools, storing an episode, a picture's
  description) needs the complete turn, and no person watches it being written.
- **One adapter**, for DeepSeek's Responses API (`qbot_llm::responses`). The API keeps no
  state, so every call replays the whole conversation, which is what keeps the provider's
  prefix cache hitting. What it lacks the adapter absorbs: a developer message goes as a user
  message, and an image goes as an uploaded file.
- **One capability** is declared for callers to decide by: when a tool call can be forced
  (`ForcedToolChoice`). An unsupported request fails with `LlmError::Unsupported`.
- **Reasoning items never leave the adapter**; a turn keeps the provider's raw output to echo back
  to the same provider.
- **The output length is the provider's.** No request carries a local output cap: the provider
  determines the usable range (DeepSeek returned a 44,000-token answer unprompted), and a local
  cap only adds a way for a long but valid answer to be cut off. A reply is bounded by its
  deadline; other calls by a per-call deadline (ten minutes for text, two for a picture). Each
  HTTP attempt has its own bound inside that deadline (200 s text, 40 s picture, 10 s embedding
  and search), so a request that stalls (accepted, then silent) is tried again rather than
  spending the whole deadline: before this bound, 11% of picture calls were lost that way.
- **Errors** are one taxonomy (`Auth`, `RateLimited`, `Unavailable`, `Timeout`, `ContextTooLong`,
  `QuotaExhausted`, `Protocol`, `MalformedCall`, ...). Retries live in the adapter: bounded, transient failures
  only (a connection error, a status that says to try again), honoring Retry-After. A model turn
  whose tool call cannot be read (arguments that are not JSON, typically a quotation mark left
  unescaped) is such a failure too: nothing ran, so the adapter sends the same request again,
  once, for every caller alike (replies, extraction, rulings). A used-up plan (HTTP 402, Tavily 432/433)
  is `QuotaExhausted` and never retried.
- **Embeddings**: an OpenAI-compatible endpoint, split into requests of `max_batch` inputs,
  vectors normalized and checked for width.
- **Web search and page reading** (Tavily, the only search vendor): five results a search; a page
  read as Markdown, either the passages relevant to a question or the whole page cut at 8,000
  characters, marked as outside text.
- **Network**: every outbound client (the providers, web search, picture downloads) is built by
  `qbot_llm::net`, on a route the configuration decides: directly, or through the one proxy
  (`network.proxy`) for the services listed in `network.proxy_for`. Proxy variables in the
  environment are ignored, so nothing reroutes traffic behind the configuration's back.
- **Accounting** (`qbot_llm::meter`): each adapter method that reaches a provider (`respond`,
  `embed`, `search`, `read`) is one call, recorded once on the adapter's `Meter` when it ends,
  failed or cut off by its caller included. What it consumed is gathered where each fact is
  known: the shared retry helper counts every HTTP request (retries, embedding batches and image
  uploads each count), and tokens or credits are added where a response body is parsed, once
  per response. So a retried call is one record with all its requests, and no response is
  counted twice. The work a call serves is declared around it, not passed to the adapter:
  `attributed(Attribution, ..)` wraps a reply run's model turns and tool turns (purpose `reply`,
  the run and the turn), the memory batch (`extraction`) and a picture description
  (`picture`). A call made outside any such scope is still recorded, as unattributed, with a
  warning. Search providers report plan credits, not tokens; a provider that does not report
  its cache use is `CacheUsage::NotReported`, stored as NULL, never as zero.
- **Fakes**: `FakeProvider` implements the whole contract offline (validation, prefix-cache
  simulation, recorded requests); `SimServer` is a Responses server for adapter tests.

## 12. Commands (`qbot-commands`)

Commands run without a model call. `/memory` is the one command for what is known about people
and the group; `/link` and `/block` are identity and admission.

Who may do what, in the group where the command is sent. *Self* is the sender and the accounts
linked to them in this group; an *ordinary member* is a person of this group none of whose
accounts linked here is a bot owner's or a delegated admin's.

| Command | Member | Delegated admin (its group only) | Bot owner |
| --- | --- | --- | --- |
| `/memory [@m]`: names, what is known, what no longer holds, with ids | self | self, ordinary members | anyone |
| `/memory add [@m] text`, `/memory name [@m] name`; `fix ID text`, `end ID`, `forget ID`, `forget all [@m]` on a member's entries | self | self, ordinary members, except what a bot owner entered about someone else | anyone |
| `/memory group`, `/stats`, `/top`, `/help` | yes | yes | yes |
| `/memory add group text`; `fix`, `end`, `forget` on the group's entries | no | yes | yes |
| `/stats global` | no | no | yes |
| `/link @m`, `/link confirm`, `/link cancel`, `/unlink` | self | self | self |
| `/link @a @b`, `/unlink @m` | no | no | yes |
| `/mute`, `/block [--linked]` | no | ordinary members; never a bot owner's block | yes; the bot and bot owners cannot be blocked |
| `/members`: the roster | no | yes | yes |
| `/admin`, `/admin add @m`, `/admin remove @m` | no | no | yes |
| `/tasks` (`add`/`edit` take `--every RULE` for a repeating task), `/runs [N]`, `/logs [n]` | no | no | yes |

Replies quote the command, mention the sender, and are split at QQ's 2,000-character message
limit. Mute and block hold for commands as for runs: in a muted group only bot owners are
answered, and delegated admins for `/mute` and `/block` (so `/mute off` works), and a blocked
member gets no answer and so cannot enter anything either.

**Authority** has three levels and is not taken from QQ's own group roles: bot owner > delegated
admin > member. *Bot owners* (`owners` in the configuration) may do everything everywhere. A
*delegated admin* is an account a bot owner made one with `/admin add` in one group
(`group_admin`); there, and only there, it may manage the group's ordinary members as the table
says. It never gains what is global or about how the bot runs (`/stats global`, `/tasks`,
`/runs`, `/logs`, identity links of others), never changes the admin list (so delegated
authority never passes itself on), and never acts on a bot owner or another delegated admin,
counting the accounts linked to them in the group. Lower authority never undoes higher: a
delegated admin can neither change nor lift a bot owner's block (`group_block.by_owner`) nor
change, end or forget what a bot owner entered about someone else, while a bot owner can change
anything. The grant
belongs to that account alone: a linked account, in the group or elsewhere, gets nothing from
it. Whether the sender is a delegated admin is read from the database, and only for the
commands it can matter to; when it cannot be read, nothing is granted. A member's name in a
reply is their current group display name, read live from the platform.

## 13. Configuration

Typed serde structs with `deny_unknown_fields`, loaded in layers by Figment: the baked-in
`defaults.toml`, `/etc/qbot/config.toml`, `conf.d/*.toml` in name order, then `QBOT__SECTION__KEY`
environment variables. Every semantic problem is reported together at startup. Credentials are
never configuration: a `*_secret` key names a secret read from `NAME_FILE`, `NAME` or
`/run/secrets/<name>`. `deploy/README.md` documents the layers and the Docker layout.

The schema holds only what a deployment may choose:

| Section | Settings |
| --- | --- |
| `bot` | account, owners, nicknames, timezone, locale (also the language the bot writes in) |
| `gateway` | listen address, access token secret |
| `database` | host, port, name, user, ssl mode, password secret |
| `replies` | concurrency, deadline, messages per reply, the chance of a spontaneous run |
| `history` | summaries shown, lines carried raw past the last batch |
| `memory` | the batch's schedule and its re-reads; group memories and memories per person shown; who the roster lists (days, people); recall's max distance and half-life; how fast memories of each durability lose rank (episodes); how many memories a group keeps per member and about itself |
| `media` | voice transcription on or off; pictures and clips per minute per group; how long a reply waits for them |
| `network` | an outbound proxy and the services that use it |
| `providers.*` | text (endpoint, model, reasoning of replies and of extraction), vision, embedding (model, width, batch), search (depths) |
| `maintenance` | nightly and report schedules, backups kept, client tools directory, record retention, NapCat cache cleanup |

Settings that depend on each other are checked together at startup:
- `media.reply_wait_secs` is less than `replies.deadline_secs`, since the wait counts against
  the deadline;
- `replies.spontaneous_chance` is from 0 to 1.

Derived rather than configured:
- the reply queue: ten waiting runs per model slot of `replies.concurrency`;
- the batch's context: the 30 lines before the new ones, the summary of the episode they
  continue, and older lines the new ones quote;
- batch cadence: one job on `memory.batch` reads every group in turn; nothing else reads chat
  into memory, so lines a failed batch left are read by the next one;
- record retention: one `maintenance.records_keep_days` for finished runs and finished
  scheduled tasks, the two operational records;
- the writing language (from the locale) and the
  directory layout (fixed under the configuration and data directories).

Everything else is a constant in the crate it governs, the `Default` of that crate's settings
struct, because it is a safety bound, a resource bound on untrusted input, or algorithm tuning
nobody should need. Section 14 lists the bounds and why each exists.

## 14. Limits

A limit stays only for a concrete reason; anything a provider already rejects with a clear typed
error is left to that error. The local limits and why they exist:

| Limit | Value | Reason |
| --- | --- | --- |
| Reply deadline, queue, concurrency | configured; 10 per slot | a late reply is worthless; a flood must not fan out into unbounded model calls |
| `max_turns` | 20 | a model looping on fast tool calls would spend dozens of growing-context calls within the deadline |
| Messages per reply | configured | a product rule against flooding the group |
| Task minimum delay, pending, chain depth | 5 min, 50, 24 | stop the model scheduling itself in a loop or filling the table |
| Repeating task interval | 1 h | every occurrence is a model run in the group, and a series never ends by itself |
| Batch attempts | 3 per call | bounds the calls on lines the model cannot divide or read; after them the lines are skipped, so they cannot stall the group |
| Rulings per batch; uses each is shown | 6; 8 | each is a model call on the group's shared prefix; what is left waits for the next batch |
| Stretch read at once | one day | a backlog is read a day at a time, each day's results the state the next is read against; a day the provider refuses as too long is split at its longest silence |
| Media per minute per group | configured | resource isolation between groups |
| Media workers, queue, picture size, clip length | 4, 32, 8 MiB, 300 s | CPU and memory isolation; pictures and clips are untrusted input of any size |
| Opened-picture cache | 64 MiB | memory bound for bytes fetched on demand |
| Forwarded lines shown; depth; records inside records; forwarded pictures fetched | 40 in all; 3; 8; 8 per message | an unbounded external input enters every later prompt; each forwarded picture is downloaded just to learn whether it was described, on the shared download permits |
| Card field, file or face name; card link | 120 characters; 400 or left out | external text that enters every later prompt; a cut link leads nowhere |
| `read_url` page | 8,000 characters | a web page is the one tool input with no size of its own |
| Drawing: time; memory; at once | 10 s; 512 MiB; 2 | the source is untrusted and may loop or grow without end; ordinary pictures take well under a second and 100 MiB; each may fill a processor of the machine the bot runs on |
| Drawing: processor time | 30 s | stops the child when the bot died and nobody is left to kill it |
| Drawn picture | 480 x 1,200 pt, one page | wider is unreadable on a phone and taller is not a chat message; it also bounds the pixels before they are allocated |
| Compiler errors shown | 10, of 300 characters each | a source can be wrong everywhere, or fail with a text it built itself |
| Search results, passages | 5, 3 | enough to answer from, little enough to read |
| Group memories in the prompt | configured (40) | the block enters every reply's instructions |
| Memories per person in a run | configured (8), plus every entry by hand | the opening note carries them for everyone in the conversation; the rest reach `about_member` and `/memory` |
| Memories a group keeps | configured (30 per member, 120 about the group) | what a busy group accumulates, and what the batch reads about each subject; replaced and ended ones make way first, never what the batch just touched; the rest of the group's reach `about_group` |
| People on the roster | configured (30 days, 80 people) | the roster enters every reply's cached prefix; a group can have thousands of members |
| Lines whose people a run is shown memories of | the newest 50 | the conversation a run answers is at the end of its window |
| Display names per account on the roster | 4 | old names help recognise someone; a long history of renames does not |
| Memory text; group term | 200; 64 characters | one sentence about one thing, shown in every prompt about its subject |
| Display name stored with a line | 128 characters | QQ's are far shorter; absurd input stays out |
| Entries by hand per person | 20 | every one is in each run the person is part of |
| Name length | 64 characters | a name is a name, not a paragraph |
| Per-call deadlines | 10 min text, 2 min picture, 30 s embedding, 20 s search | a hung connection must not stall the nightly run |
| Connect timeout | 10 s | a hung connect is invisible to the provider |

Not limited, deliberately: model output length, context size (the raw part grows until the
next batch; a `ContextTooLong` refusal halves it, section 7), tool calls per turn,
tool result size beyond the inputs above, chat folded into a run between turns, task horizon, and
spend.

## 15. Persistence (`qbot-store`)

- Postgres 17 with pgvector, through sqlx; forward-only migrations in `migrations/` (`0001_schema.sql`
  is the base schema, later files change it), with CHECK constraints for every closed set and cross-column rule. Instants are bigint milliseconds;
  every group table carries `group_id` and every query filters by it.
- One adapter per port. The in-memory implementations in the domain crates define the semantics;
  shared conformance suites (`qbot_memory::conformance`, `qbot_sched::conformance`, ...) run
  against both.
- Member numbers are assigned densely under a per-group advisory lock and are immutable: a
  trigger rejects any update, delete or truncate of `member_number`. A group's ranges cannot
  overlap, whether episodes or skipped stretches (`slice_skip`): range exclusion constraints, and
  a check across the two tables under the group's lock. One current memory per subject and key
  (a partial unique index), and one name use per member, name and episode.
- **Single instance**: the process takes a Postgres advisory-lock session lease before it migrates
  or recovers anything, checks it every ten seconds, and shuts down if it loses it. A check that does not answer within the interval
  counts as lost: on a hung connection only an answer proves the lock is still held.
- Database tests need a disposable server in `QBOT_TEST_DATABASE_URL`; each test creates and
  drops its own database.

## 16. Operations (`qbot-ops`)

- **The memory batch** is one scheduled job (`memory.batch`, daily at 04:00 by default, an
  off-peak hour) that reads each group in turn (memory.md section 2); the nightly run does not
  read chat.
- **Nightly**: decay (cached picture descriptions older than 15 days; memories are not aged by
  the calendar: their rank follows the conversation and is computed on read), a verified backup, cleanup (finished tasks and finished
  runs after `maintenance.records_keep_days`, NapCat's file cache through its `clean_cache`
  action). Every stage runs; the job fails, and is retried, if any failed.
- **Backups** shell out to `pg_dump`/`pg_restore`: password through the environment, a partial file
  verified by listing before an atomic rename, rotation after success, the tools checked at
  startup. A partial file left by a backup stopped with the process is removed by the next one.
- **The daily report** to the owners is a set of typed messages, so it follows the locale.
- **Stopping** (SIGTERM, as `docker stop` sends) ends input first, then cancels the runs in
  flight (recorded as cancelled, open calls interrupted) before anything that might wait on one,
  lets commands finish, drops media work (its markers stay bare) and running jobs (queued again
  at the next start), writes the usage records, and releases the lease. Nothing waits out a
  model call, so the container stops within its grace period. The process also stops, with an
  error, if the gateway server, or the scheduler ends by itself or the
  lease is lost, so the container restarts instead of running deaf. While no platform connection
  is attached, a WARN is logged after ten minutes and then hourly: an expired QQ session is
  otherwise silent. Startup closes a stored run it cannot read as interrupted rather than refusing
  to start. `check-config` runs every check `run` makes before connecting (secrets, directories,
  locale, personas, voice model files, backup tools).
- **Usage**: one `usage_event` table, written off the hot path by one writer: each tool
  call of a reply run (`UsageSink`), and every provider call of any work (`Meter`): its
  purpose, kind (`model`, `embedding`, `search`, `extract`), provider and model, requests,
  input, cached and output tokens, credits, status and latency. Daily views
  (`usage_provider_daily`, `usage_tool_daily`) roll them up. `/stats` and the daily report show
  the same lines from one aggregation: one per work and kind of call, then the total (runs are
  counted from the `run` table); `/top`
  ranks who started reply runs. Nothing reads them to refuse work.

## 17. Evaluation (`qbot-eval`)

Scenarios in `eval/scenarios/*.toml` (an English description and rubric, chat in any
language, a trigger, optional memories (entered by hand or learned), names, earlier display names and canned web
results) run through
the production prompt layer, tools and run loop against the real text model over a simulated
group. Deterministic checks (sent or silent, how many messages and send calls, tools required or
forbidden, members not to mention, a normal ending) are followed by an English LLM judge per rubric item; `--repeat N` because model
output varies. It is run by hand and spends the text model's account. A changed prompt is run
through it.

## 18. Decisions that shape the design

1. Every trigger starts its own run; runs of one group may overlap, except that one member's
   addressed runs in a group take turns (section 6). A blocked member's message is archived and
   shown as marked context but never starts a run.
2. One memory store for everything known about people and the group, learned or entered by
   hand, and one command (`/memory`) to see and change it. A person's word wins over chat, and
   what is forgotten stays forgotten (memory-design.md).
3. No contact card for a group; a member's card only for members seen in this group.
4. No cap on chat folded into a run between turns until real use shows a problem.
5. Evaluation is written in English; test conversations may be in Chinese.
6. Speech recognition runs in the process.
7. The archive is the source of truth. Derived memory survives a change of the batch's model;
   only an incompatible embedding model or width calls for re-embedding, which each group's next
   batch does.

## 19. Known gaps

- Videos are only a `[video]` marker: nothing describes them.
- A file's contents and a card's target page are never fetched by themselves; `read_url` reads a
  card's link only if the model asks.
- An uploaded picture stays at DeepSeek for the Files API's longest lifetime (30 days), though
  each upload is used only for one description or one run's turns; the Files API's shortest
  lifetime would do, once it is checked against the live API.
- `open_images` cannot open pictures inside forwarded records whose content was not delivered.
- History search scans the group's lines in the database: a term found nowhere costs about
  25 ms in the largest group (35,000 lines) and under 1 ms in a group of 700, the planner using
  the `(group_id, seq)` index where it helps. A `pg_trgm` index with `ILIKE` terms is the step
  if an archive grows by orders of magnitude.
- Runs of different members overlap (decision 1), and nothing tells a run what another is
  answering until that one has replied: two members asking the same thing within the same
  seconds can both be answered (13 such pairs in 30 days before the turn-taking rule).
- Memory already extracted from a recalled message stays until it is forgotten.
- The reply model cannot change memory during a run: a request to remember is learned from the
  chat at the next batch, and forgetting or correcting is a person's to do with `/memory`.
- A run sees the names of everyone on the roster and can look up anyone with `about_member`;
  only the commands limit what a member may look up, and the reply rules what the bot passes on.
- Names in lines archived before display names were recorded have none: what a member was shown
  as before that is unknown.
- Lines whose batch the provider refuses with an error that is not classed as permanent are
  read again by the next day's batch, together with that day's lines.
- What is said in a group is learned at the next batch, up to a day later; until then it is
  in the raw part of the history and searchable. Commands (`/memory`, `/block`) take effect at
  once.
- A picture in a line `search_history` or `read_episode` showed cannot be opened with
  `open_images`, which reaches only the run's visible chat.
- A quote of an old message a search found names it by NapCat's message id, a 31-bit hash
  (section 4): in a long archive another message may share it, and the platform decides which
  one the quote shows. Quotes of the visible chat were exposed to this only within its window.
- The roster's size grows with the people listed: bounded in number, while names and display
  names per person are few in practice.
- Rank reads a group's whole episode list (end and participants) for every run with memories to
  show and every applied episode: a few hundred rows today; a bound (episodes since the oldest
  memory's support) is the step if a group's history grows by orders of magnitude.
- A command's reply comes back as the bot's own echo and is archived as the bot's line, so text
  it repeats (a listed memory, a name) could read in later chat as something the bot said; the
  batch leaves command traffic out of what it reads. A
  command's reply always quotes the command, and the reading guide (`prompts/legend.md`) says
  a line of the bot's that quotes a `/command` is that command's automatic reply, its listed
  text having only the standing of what members wrote. Archiving command replies under their
  own marker would say it in the record itself, but needs echoes matched to their sender's kind
  before they are archived (the send's answer and its echo arrive in either order).
- A retried daily report goes to every owner again, and works out "yesterday" anew; a retried
  nightly run takes another backup, so rotation keeps one older dump fewer.
- A job's completion is not tied to the claim that ran it: a job whose lease ran out while it
  still worked (renewal stalled) can be claimed again, and the first runner's finish then closes
  the second's claim. Jobs are idempotent, so the cost is at most a repeated backup or report.
