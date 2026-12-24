#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use qbot_agent::{GroupPolicy, RunLog, RunSummary, Trigger};
use qbot_context::RunEnd;
use qbot_core::{AccountId, GroupId, MessageId, UnixMillis};
use qbot_llm::{CallKind, Purpose, Usage};
use qbot_store::{NewLine, NewSpeaker, PgAdmin, PgArchive, PgGroupPolicy, PgRunLog};

fn group(n: i64) -> GroupId {
    GroupId::new(n).unwrap()
}

fn account(n: i64) -> AccountId {
    AccountId::new(n).unwrap()
}

async fn say(archive: &PgArchive, g: GroupId, message: i64, who: i64) {
    archive
        .append(NewLine {
            group: g,
            message: MessageId::new(message).unwrap(),
            platform_seq: None,
            speaker: NewSpeaker::Member(account(who)),
            at: UnixMillis::new(T0),
            text: format!("m{message}"),
            sender_name: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn blocks_roster_and_mute_state_are_readable() {
    let db = db!();
    let clock = ManualClock::new(T0);
    let admin = PgAdmin::new(db.pool().clone(), clock.clone());
    let policy = PgGroupPolicy::new(db.pool().clone(), clock.clone());
    let archive = PgArchive::new(db.pool().clone());
    let g = group(10);

    assert!(!policy.is_muted(g).await.unwrap());
    policy.set_muted(g, true).await.unwrap();
    assert!(policy.is_muted(g).await.unwrap());

    for (m, who) in [(1, 501), (2, 502), (3, 502), (4, 502), (5, 503)] {
        say(&archive, g, m, who).await;
    }
    let (total, rows) = admin.roster(g, 2).await.unwrap();
    assert_eq!(total, 3);
    assert_eq!(
        rows.iter()
            .map(|r| (r.account.get(), r.messages))
            .collect::<Vec<_>>(),
        [(502, 3), (501, 1)]
    );
    assert_eq!(
        admin
            .message_count(g, &[account(501), account(503)])
            .await
            .unwrap(),
        2
    );
    assert_eq!(admin.member_number(g, account(502)).await.unwrap(), Some(2));
    assert_eq!(admin.member_number(g, account(999)).await.unwrap(), None);

    policy.block(g, account(501), None).await.unwrap();
    policy
        .block(g, account(502), Some(UnixMillis::new(T0 + 60_000)))
        .await
        .unwrap();
    assert_eq!(admin.blocks(g).await.unwrap().len(), 2);
    clock.advance(Duration::from_secs(120));
    let remaining = admin.blocks(g).await.unwrap();
    assert_eq!(remaining.len(), 1, "an expired block is no longer listed");
    assert_eq!(remaining[0].account, account(501));
    db.drop_db().await;
}

#[tokio::test]
async fn usage_and_top_requesters_aggregate_runs() {
    let db = db!();
    let clock = ManualClock::new(T0);
    let admin = PgAdmin::new(db.pool().clone(), clock.clone());
    let log = PgRunLog::new(db.pool().clone(), clock.clone());
    let g = group(11);
    let summary = |tokens: u32| RunSummary {
        end: RunEnd::Delivered,
        error: None,
        usage: Usage {
            input_tokens: tokens,
            output_tokens: tokens / 10,
            ..Usage::ZERO
        },
        turns: 1,
        tool_calls: 1,
        sends: 1,
    };
    for (sender, tokens) in [(501, 1000), (501, 2000), (502, 500)] {
        let trigger = Trigger::Addressed {
            message: MessageId::new(1).unwrap(),
            sender: account(sender),
        };
        let run = log.begin(g, &trigger).await.unwrap();
        log.finish(g, run, &summary(tokens)).await.unwrap();
    }
    let top = admin
        .top_requesters(g, UnixMillis::new(0), 5)
        .await
        .unwrap();
    assert_eq!(
        top.iter()
            .map(|t| (t.account.get(), t.runs, t.input_tokens))
            .collect::<Vec<_>>(),
        [(501, 2, 3000), (502, 1, 500)]
    );
    assert!(
        admin
            .top_requesters(group(12), UnixMillis::new(0), 5)
            .await
            .unwrap()
            .is_empty()
    );
    // Runs are counted where they are recorded; with no call recorded the rest is zero.
    assert_eq!(
        admin
            .usage(Some(g), UnixMillis::new(0), UnixMillis::new(i64::MAX))
            .await
            .unwrap(),
        qbot_store::UsageSummary {
            runs: 3,
            ..Default::default()
        }
    );
    db.drop_db().await;
}

#[tokio::test]
async fn the_daily_report_and_housekeeping_read_what_happened() {
    use qbot_agent::Trigger as T;
    use qbot_core::TimerId;
    let db = db!();
    let clock = ManualClock::new(T0);
    let admin = PgAdmin::new(db.pool().clone(), clock.clone());
    let archive = PgArchive::new(db.pool().clone());
    let log = PgRunLog::new(db.pool().clone(), clock.clone());
    let (g1, g2) = (group(21), group(22));

    say(&archive, g1, 1, 501).await;
    say(&archive, g2, 2, 502).await;

    let finish = |end: RunEnd, error: Option<&'static str>| RunSummary {
        end,
        error,
        usage: Usage {
            input_tokens: 100,
            output_tokens: 10,
            ..Usage::ZERO
        },
        turns: 1,
        tool_calls: 0,
        sends: 0,
    };
    for (g, end, error) in [
        (g1, RunEnd::Delivered, None),
        (g1, RunEnd::ModelError, Some("timeout")),
        (g2, RunEnd::Delivered, None),
    ] {
        let trigger = T::Addressed {
            message: MessageId::new(1).unwrap(),
            sender: account(501),
        };
        let run = log.begin(g, &trigger).await.unwrap();
        log.finish(g, run, &finish(end, error)).await.unwrap();
    }
    sqlx::query("INSERT INTO usage_event (at_ms, group_id, run_id, turn, kind, purpose, status, input_tokens, cached_tokens, output_tokens, requests, latency_ms) VALUES ($1, 21, 1, 0, 'model', 'reply', 'ok', 100, 60, 10, 1, 5), ($1, 21, 1, 0, 'model', 'reply', 'timeout', NULL, NULL, NULL, 3, 5), ($1, 22, NULL, NULL, 'model', 'extraction', 'ok', 900, NULL, 90, 2, 5)")
        .bind(T0)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO usage_event (at_ms, group_id, run_id, turn, kind, tool, status, latency_ms) VALUES ($1, 21, 1, 0, 'tool', 'send_messages', 'ok', 1), ($1, 21, 1, 0, 'tool', 'search_history', 'error', 1)")
        .bind(T0)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO timer (kind, due_ms, state, created_ms, job_kind, outcome, outcome_detail) VALUES ('job', 0, 'done', $1, 'extract', 'job_failed', 'disk full'), ('job', $1, 'pending', $1, 'extract', NULL, NULL)")
        .bind(T0)
        .execute(db.pool())
        .await
        .unwrap();
    // A schedule waiting for its next occurrence is not queued work; its last occurrence, given
    // up on within the day, is a failed job.
    sqlx::query("INSERT INTO timer (kind, due_ms, state, created_ms, job_kind, repeat_kind, repeat_minute, repeat_zone, last_due_ms, last_outcome, last_outcome_detail) VALUES ('job', $1 + 86400000, 'pending', 0, 'nightly', 'daily', 150, 'UTC', $1, 'job_failed', 'disk full')")
        .bind(T0)
        .execute(db.pool())
        .await
        .unwrap();

    let report = admin
        .report(UnixMillis::new(T0 - 1000), UnixMillis::new(T0 + 1_000_000))
        .await
        .unwrap();
    assert_eq!(
        (
            report.runs,
            report.runs_addressed,
            report.runs_wake,
            report.groups_active
        ),
        (3, 3, 0, 2)
    );
    assert_eq!(
        report.run_ends,
        [("delivered".to_owned(), 2), ("model_error".to_owned(), 1)]
    );
    assert_eq!(report.usage.runs, 3);
    let one = (UnixMillis::new(T0 - 1000), UnixMillis::new(T0 + 1_000_000));
    let usage = admin.usage(Some(g1), one.0, one.1).await.unwrap();
    assert_eq!((usage.runs, usage.tool_calls), (2, 2), "one group's own");
    let reply = report.usage.line(Purpose::Reply, CallKind::Model).unwrap();
    assert_eq!(
        (
            reply.calls,
            reply.requests,
            reply.failed,
            reply.input_tokens,
            reply.cached_tokens
        ),
        (2, 4, 1, 100, Some(60))
    );
    let memory = report
        .usage
        .line(Purpose::Extraction, CallKind::Model)
        .unwrap();
    assert_eq!(
        (memory.calls, memory.input_tokens, memory.cached_tokens),
        (1, 900, None),
        "background work is counted beside replies; an unreported cache stays unreported"
    );
    assert_eq!(
        (
            report.usage.tool_calls,
            report.usage.tool_calls_not_ok,
            report.messages
        ),
        (2, 1, 2)
    );
    assert_eq!(
        (report.groups_new, report.jobs_pending, report.jobs_failed),
        (2, 1, 2)
    );
    // Outside the window nothing is counted as activity.
    let empty = admin
        .report(
            UnixMillis::new(T0 + 5_000_000),
            UnixMillis::new(T0 + 6_000_000),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            empty.runs,
            empty.usage.calls.len() as u64,
            empty.messages,
            empty.groups_new
        ),
        (0, 0, 0, 0)
    );

    // Housekeeping removes only what is over and old.
    assert_eq!(
        admin
            .delete_finished_timers(UnixMillis::new(T0 - 1))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        admin
            .delete_finished_timers(UnixMillis::new(T0 + 1))
            .await
            .unwrap(),
        1,
        "the finished job; the pending one stays"
    );
    assert_eq!(admin.delete_runs(UnixMillis::new(T0 - 1)).await.unwrap(), 0);
    assert_eq!(
        admin
            .delete_runs(UnixMillis::new(T0 + 1_000_000))
            .await
            .unwrap(),
        3
    );
    let _ = TimerId::new(1);
    db.drop_db().await;
}

#[tokio::test]
async fn delegated_admins_are_granted_and_revoked_per_group_and_per_account() {
    let db = db!();
    let clock = ManualClock::new(T0);
    let admin = PgAdmin::new(db.pool().clone(), clock.clone());
    let policy = PgGroupPolicy::new(db.pool().clone(), clock.clone());
    let archive = PgArchive::new(db.pool().clone());
    let (g, h) = (group(70), group(71));
    for (n, who) in [(1, 701), (2, 702), (3, 703)] {
        say(&archive, g, n, who).await;
    }
    let owner = account(1);
    assert!(admin.admins(g).await.unwrap().is_empty());
    assert!(policy.grant_admin(g, account(702), owner).await.unwrap());
    clock.advance(Duration::from_secs(1));
    assert!(policy.grant_admin(g, account(701), owner).await.unwrap());
    assert!(
        !policy.grant_admin(g, account(702), owner).await.unwrap(),
        "already one"
    );
    assert_eq!(
        admin.admins(g).await.unwrap(),
        [account(702), account(701)],
        "oldest grant first"
    );
    assert!(admin.is_admin(g, account(702)).await.unwrap());
    assert!(!admin.is_admin(g, account(703)).await.unwrap());
    assert!(
        !admin.is_admin(h, account(702)).await.unwrap(),
        "a grant is one group's"
    );
    assert!(admin.admins(h).await.unwrap().is_empty());
    assert!(
        policy.grant_admin(g, account(99), owner).await.is_err(),
        "only a known account"
    );
    assert!(policy.revoke_admin(g, account(702)).await.unwrap());
    assert!(!policy.revoke_admin(g, account(702)).await.unwrap());
    assert_eq!(admin.admins(g).await.unwrap(), [account(701)]);
    db.drop_db().await;
}

/// Who set the account's block in force, and until when.
async fn block_of(
    admin: &PgAdmin,
    g: GroupId,
    who: i64,
) -> Option<(qbot_store::BlockedBy, Option<UnixMillis>)> {
    admin
        .blocks(g)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.account.get() == who)
        .map(|r| (r.by, r.until))
}

#[tokio::test]
async fn a_delegated_admin_never_replaces_or_lifts_a_bot_owners_block() {
    use qbot_store::BlockedBy::{DelegatedAdmin, Owner};
    let db = db!();
    let clock = ManualClock::new(T0);
    let admin = PgAdmin::new(db.pool().clone(), clock.clone());
    let policy = PgGroupPolicy::new(db.pool().clone(), clock.clone());
    let g = group(80);
    policy.block(g, account(801), None).await.unwrap();
    assert!(
        !policy
            .block_as(
                g,
                account(801),
                Some(UnixMillis::new(T0 + 1)),
                DelegatedAdmin
            )
            .await
            .unwrap()
    );
    assert!(
        !policy
            .unblock_as(g, account(801), DelegatedAdmin)
            .await
            .unwrap()
    );
    assert_eq!(
        block_of(&admin, g, 801).await,
        Some((Owner, None)),
        "untouched"
    );

    // A delegated admin's block is theirs to change, and a bot owner takes it over.
    assert!(
        policy
            .block_as(g, account(802), None, DelegatedAdmin)
            .await
            .unwrap()
    );
    assert_eq!(block_of(&admin, g, 802).await, Some((DelegatedAdmin, None)));
    assert!(policy.block_as(g, account(802), None, Owner).await.unwrap());
    assert_eq!(block_of(&admin, g, 802).await, Some((Owner, None)));
    assert!(
        !policy
            .unblock_as(g, account(802), DelegatedAdmin)
            .await
            .unwrap()
    );
    assert!(policy.unblock(g, account(802)).await.unwrap());

    // A bot owner's block that ran out no longer stands in the way.
    policy
        .block(g, account(803), Some(UnixMillis::new(T0 + 1_000)))
        .await
        .unwrap();
    clock.advance(Duration::from_secs(2));
    assert!(
        policy
            .block_as(g, account(803), None, DelegatedAdmin)
            .await
            .unwrap()
    );
    assert_eq!(block_of(&admin, g, 803).await, Some((DelegatedAdmin, None)));
    db.drop_db().await;
}
