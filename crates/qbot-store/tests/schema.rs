#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

async fn rejected(db: &common::TestDb, sql: &str) -> bool {
    sqlx::query(sql).execute(db.pool()).await.is_err()
}

#[tokio::test]
async fn migrations_are_idempotent_and_the_expected_tables_exist() {
    let db = db!();
    db.store.migrate().await.unwrap();
    db.store.migrate().await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' \
         AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations' ORDER BY table_name",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "account",
            "account_link",
            "chat_line",
            "episode",
            "episode_embedding",
            "group_admin",
            "group_block",
            "group_state",
            "history_window",
            "link_invitation",
            "media_cache",
            "media_ref",
            "member_number",
            "memory",
            "observation",
            "run",
            "run_item",
            "slice_skip",
            "suppression",
            "timer",
            "usage_event"
        ]
    );
    db.drop_db().await;
}

#[tokio::test]
async fn constraints_reject_invalid_rows() {
    let db = db!();
    // chat_line: a member needs an account, the bot must not have one; speaker is closed.
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 1, 1, 'member', 0, 'x')").await);
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, account_id, at_ms, text) VALUES (1, 1, 2, 'bot', 5, 0, 'x')").await);
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 1, 3, 'robot', 0, 'x')").await);
    sqlx::query("INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 1, 4, 'bot', 0, 'ok')").execute(db.pool()).await.unwrap();
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 2, 4, 'bot', 0, 'dup')").await, "unique message id per group");

    // member numbers are positive and unique per group.
    assert!(rejected(&db, "INSERT INTO member_number VALUES (1, 10, 0)").await);
    sqlx::query("INSERT INTO member_number VALUES (1, 10, 1)")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(rejected(&db, "INSERT INTO member_number VALUES (1, 11, 1)").await);
    // ... and, once assigned, never changed or removed.
    assert!(
        rejected(
            &db,
            "UPDATE member_number SET number = 2 WHERE account_id = 10"
        )
        .await
    );
    assert!(
        rejected(
            &db,
            "UPDATE member_number SET account_id = 11 WHERE number = 1"
        )
        .await
    );
    assert!(rejected(&db, "DELETE FROM member_number WHERE account_id = 10").await);
    assert!(rejected(&db, "TRUNCATE member_number").await);

    // run: ended_ms and end_reason are set together; items need a run.
    assert!(rejected(&db, "INSERT INTO run (group_id, trigger_kind, trigger, started_ms, ended_ms) VALUES (1, 'addressed', '{}', 0, 5)").await);
    assert!(rejected(&db, "INSERT INTO run (group_id, trigger_kind, trigger, started_ms) VALUES (1, 'other', '{}', 0)").await);
    assert!(
        rejected(
            &db,
            "INSERT INTO run_item (run_id, seq, kind, payload) VALUES (999, 0, 'meta', '{}')"
        )
        .await
    );

    // timer: wakes need their fields, jobs need a kind, done needs an outcome, leases only when claimed.
    assert!(
        rejected(
            &db,
            "INSERT INTO timer (kind, due_ms, state, created_ms) VALUES ('wake', 0, 'pending', 0)"
        )
        .await
    );
    assert!(
        rejected(
            &db,
            "INSERT INTO timer (kind, due_ms, state, created_ms) VALUES ('job', 0, 'pending', 0)"
        )
        .await
    );
    assert!(rejected(&db, "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind) VALUES ('job', 0, 'done', 0, 'nightly')").await);
    assert!(rejected(&db, "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind, lease_until_ms) VALUES ('job', 0, 'pending', 0, 'nightly', 5)").await);
    assert!(rejected(&db, "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind) VALUES ('job', 0, 'pending', 0, 'mystery')").await);
    // A stage of the nightly run is not a job by itself.
    assert!(rejected(&db, "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind) VALUES ('job', 0, 'pending', 0, 'backup')").await);
    sqlx::query("INSERT INTO timer (kind, due_ms, state, created_ms, job_kind) VALUES ('job', 0, 'pending', 0, 'nightly')").execute(db.pool()).await.unwrap();

    // Repeat rules: each kind has exactly its own fields and a zone; a last run only on a
    // repeating timer, ended as its kind of timer ends.
    let wake = "INSERT INTO timer (kind, due_ms, state, created_ms, group_id, intent, chain_id, chain_depth, origin";
    let values = "VALUES ('wake', 0, 'pending', 0, 1, 'x', 1, 0, 'model'";
    for bad in [
        "repeat_kind, repeat_zone) {v}, 'interval', 'UTC')",
        "repeat_kind, repeat_interval_ms) {v}, 'interval', 3600000)",
        "repeat_kind, repeat_interval_ms, repeat_zone) {v}, 'interval', 90000, 'UTC')",
        "repeat_kind, repeat_interval_ms, repeat_minute, repeat_zone) {v}, 'interval', 3600000, 60, 'UTC')",
        "repeat_kind, repeat_minute, repeat_zone) {v}, 'daily', 1440, 'UTC')",
        "repeat_kind, repeat_minute, repeat_days, repeat_zone) {v}, 'daily', 60, 1, 'UTC')",
        "repeat_kind, repeat_minute, repeat_zone) {v}, 'weekly', 60, 'UTC')",
        "repeat_kind, repeat_minute, repeat_days, repeat_zone) {v}, 'weekly', 60, 128, 'UTC')",
        "repeat_kind, repeat_minute, repeat_zone) {v}, 'monthly', 60, 'UTC')",
        "repeat_zone) {v}, 'UTC')",
        "last_due_ms, last_outcome) {v}, 0, 'ran')",
        "repeat_kind, repeat_minute, repeat_zone, last_due_ms) {v}, 'daily', 60, 'UTC', 0)",
        "repeat_kind, repeat_minute, repeat_zone, last_due_ms, last_outcome) {v}, 'daily', 60, 'UTC', 0, 'job_ok')",
    ] {
        let sql = format!("{wake}, {}", bad.replace("{v}", values));
        assert!(rejected(&db, &sql).await, "{sql}");
    }
    // A job repeats by a rule too (a maintenance schedule), and its last occurrence ends as a job.
    let job = "INSERT INTO timer (kind, due_ms, state, created_ms, job_kind, repeat_kind, repeat_minute, repeat_zone";
    assert!(
        rejected(
            &db,
            &format!("{job}) VALUES ('job', 0, 'pending', 0, 'nightly', 'daily', 60, NULL)")
        )
        .await
    );
    assert!(rejected(&db, &format!("{job}, last_due_ms, last_outcome) VALUES ('job', 0, 'pending', 0, 'nightly', 'daily', 60, 'UTC', 0, 'ran')")).await);
    sqlx::query(&format!("{job}, last_due_ms, last_outcome, last_outcome_detail) VALUES ('job', 0, 'pending', 0, 'report', 'daily', 60, 'UTC', 0, 'job_failed', 'no owner reachable')"))
        .execute(db.pool())
        .await
        .unwrap();
    for good in [
        "repeat_kind, repeat_interval_ms, repeat_zone) {v}, 'interval', 3600000, 'UTC')",
        "repeat_kind, repeat_minute, repeat_zone, last_due_ms, last_outcome, last_outcome_detail) {v}, 'daily', 0, 'Asia/Shanghai', 0, 'ran', 'completed')",
        "repeat_kind, repeat_minute, repeat_days, repeat_zone) {v}, 'weekly', 1439, 127, 'UTC')",
    ] {
        let sql = format!("{wake}, {}", good.replace("{v}", values));
        sqlx::query(&sql).execute(db.pool()).await.unwrap();
    }

    // Ordinals are unique per group and start at 1.
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 1, 5, 'bot', 0, 'same ordinal')").await);
    assert!(rejected(&db, "INSERT INTO chat_line (group_id, ordinal, message_id, speaker, at_ms, text) VALUES (1, 0, 6, 'bot', 0, 'zero')").await);

    // memories: a name is a member's, a term the group's; a memory entered by hand says who
    // entered it; the state's time and replacement agree with it; two current memories of one
    // subject and kind never share a key.
    sqlx::query("INSERT INTO account (account_id, first_seen_ms) VALUES (7, 0), (77, 0)")
        .execute(db.pool())
        .await
        .unwrap();
    let memory = |rest: &str| {
        format!(
            "INSERT INTO memory (group_id, subject_account, kind, with_account, term, text, key, durability, origin, set_by, state, replaced_by, closed_ms, first_ms, last_ms) VALUES {rest}"
        )
    };
    for (row, why) in [
        (
            "(1, 7, 'statement', NULL, 'GG', 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "a term is the group's",
        ),
        (
            "(1, NULL, 'name', NULL, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "the group has no names",
        ),
        (
            "(1, 7, 'fact', NULL, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "closed set of kinds",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'guess', NULL, 'current', NULL, NULL, 0, 0)",
            "closed set of origins",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'hand', NULL, 'current', NULL, NULL, 0, 0)",
            "who entered it by hand",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'chat', 7, 'current', NULL, NULL, 0, 0)",
            "only by hand",
        ),
        (
            "(1, 7, 'statement', 7, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "a second member is another member",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'forever', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "closed set of durabilities",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'chat', NULL, 'ended', NULL, NULL, 0, 0)",
            "an end has its time",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, 5, 0, 0)",
            "a current memory has none",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 5, 0)",
            "first before last",
        ),
        (
            "(1, 7, 'statement', NULL, NULL, '', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
            "empty text",
        ),
    ] {
        assert!(rejected(&db, &memory(row)).await, "{why}");
    }
    sqlx::query(&memory(
        "(1, 7, 'statement', 77, NULL, 't', 'k', 'lasting', 'chat', NULL, 'current', NULL, NULL, 0, 0)",
    ))
    .execute(db.pool())
    .await
    .unwrap();
    assert!(
        rejected(
            &db,
            &memory("(1, 7, 'statement', NULL, NULL, 'T', 'k', 'lasting', 'hand', 7, 'current', NULL, NULL, 0, 0)")
        )
        .await,
        "the same memory twice"
    );
    sqlx::query(&memory(
        "(1, 7, 'name', NULL, NULL, 'k', 'k', 'lasting', 'hand', 8, 'current', NULL, NULL, 0, 0)",
    ))
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(&memory(
        "(1, 7, 'statement', NULL, NULL, 'T', 'k', 'lasting', 'chat', NULL, 'ended', NULL, 3, 0, 0)",
    ))
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(&memory(
        "(1, NULL, 'statement', NULL, 'GG', 't', 'k', 'ongoing', 'ruling', NULL, 'current', NULL, NULL, 0, 0)",
    ))
    .execute(db.pool())
    .await
    .unwrap();
    assert!(rejected(&db, &memory("(1, 7, 'statement', NULL, NULL, 'u', 'u', 'lasting', 'chat', NULL, 'ended', (SELECT min(memory_id) FROM memory), 3, 0, 0)")).await, "only a replaced memory has a replacement");

    // What was forgotten: once per subject, kind and key.
    let forgotten = "INSERT INTO suppression (group_id, subject_account, kind, text, key, messages, by_account, at_ms) VALUES";
    assert!(
        rejected(
            &db,
            &format!("{forgotten} (1, 7, 'fact', 't', 'k', '{{}}', 7, 0)")
        )
        .await
    );
    sqlx::query(&format!(
        "{forgotten} (1, 7, 'statement', 't', 'k', '{{1,2}}', 7, 0)"
    ))
    .execute(db.pool())
    .await
    .unwrap();
    assert!(
        rejected(
            &db,
            &format!("{forgotten} (1, 7, 'statement', 'T', 'k', '{{}}', 8, 1)")
        )
        .await,
        "once"
    );

    // episodes: ranges are valid and never overlap within a group; embeddings match their width.
    let episode = |first: i64, last: i64, group: i64| {
        format!(
            "INSERT INTO episode (group_id, first_ordinal, last_ordinal, first_message, last_message, started_ms, ended_ms, line_count, participants, title, summary, evidence, method, model, created_ms) \
         VALUES ({group}, {first}, {last}, 1, 2, 0, 0, 5, '{{}}', 't', 's', '[]', 'm', 'm', 0)"
        )
    };
    assert!(rejected(&db, &episode(10, 5, 1)).await, "reversed range");
    sqlx::query(&episode(1, 30, 1))
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        rejected(&db, &episode(30, 40, 1)).await,
        "touching the last ordinal overlaps"
    );
    assert!(rejected(&db, &episode(10, 20, 1)).await, "inside overlaps");
    sqlx::query(&episode(31, 60, 1))
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(&episode(1, 30, 2))
        .execute(db.pool())
        .await
        .unwrap();
    assert!(rejected(&db, "INSERT INTO episode_embedding (episode_id, model, dims, embedding) VALUES ((SELECT min(episode_id) FROM episode), 'm', 3, '[1,2]')").await, "width must match dims");
    sqlx::query("INSERT INTO episode_embedding (episode_id, model, dims, embedding) VALUES ((SELECT min(episode_id) FROM episode), 'm', 2, '[1,2]')").execute(db.pool()).await.unwrap();

    // observations: about a member names the member, about a name names it; a name's use says
    // how it was used, a statement how long it lasts; each cites an episode.
    let observation = |rest: &str| {
        format!(
            "INSERT INTO observation (group_id, episode_id, message_id, ordinal, author_account, quote, at_ms, about, about_account, about_name, kind, text, basis, grounds, anchored, durability) VALUES {rest}"
        )
    };
    for (row, why) in [
        (
            "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'member', NULL, NULL, 'statement', 't', NULL, NULL, NULL, 'lasting')",
            "a member is named",
        ),
        (
            "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'name', NULL, NULL, 'statement', 't', NULL, NULL, NULL, 'lasting')",
            "a name is named",
        ),
        (
            "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'member', 7, NULL, 'name', 't', NULL, 'self', false, NULL)",
            "a use says how",
        ),
        (
            "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'member', 7, NULL, 'name', 't', 'set', 'self', false, NULL)",
            "closed set of uses",
        ),
        (
            "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'group', NULL, NULL, 'statement', 't', NULL, NULL, NULL, NULL)",
            "a statement says how long it lasts",
        ),
        (
            "(1, 999999, 1, 1, 7, 'q', 0, 'group', NULL, NULL, 'statement', 't', NULL, NULL, NULL, 'lasting')",
            "an episode that exists",
        ),
    ] {
        assert!(rejected(&db, &observation(row)).await, "{why}");
    }
    sqlx::query(&observation(
        "(1, (SELECT min(episode_id) FROM episode), 1, 1, 7, 'q', 0, 'name', NULL, 'Old Ray', 'name', 'Old Ray', 'about', 'none', false, NULL)",
    ))
    .execute(db.pool())
    .await
    .unwrap();
    assert!(rejected(&db, "INSERT INTO episode_embedding (episode_id, model, dims, embedding) VALUES ((SELECT min(episode_id) FROM episode), 'm', 2, '[3,4]')").await, "one vector per episode and model");

    // links: stored once, lower account first, between known accounts.
    sqlx::query("INSERT INTO account (account_id, first_seen_ms) VALUES (8, 0), (9, 0)")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO account_link (group_id, low_account, high_account, created_ms) VALUES (1, 7, 8, 0)").execute(db.pool()).await.unwrap();
    assert!(rejected(&db, "INSERT INTO account_link (group_id, low_account, high_account, created_ms) VALUES (1, 7, 8, 1)").await, "once");
    assert!(rejected(&db, "INSERT INTO account_link (group_id, low_account, high_account, created_ms) VALUES (1, 8, 7, 0)").await, "lower first");
    assert!(rejected(&db, "INSERT INTO account_link (group_id, low_account, high_account, created_ms) VALUES (1, 7, 7, 0)").await, "no self-link");
    assert!(rejected(&db, "INSERT INTO account_link (group_id, low_account, high_account, created_ms) VALUES (1, 7, 99, 0)").await, "known accounts");

    // invitations: no self-links; one pending per account and group on each side.
    assert!(rejected(&db, "INSERT INTO link_invitation (group_id, initiator, target, created_by, created_ms, initiator_linked, target_linked, state) VALUES (1, 7, 7, 1, 0, '{}', '{}', 'pending')").await);
    sqlx::query("INSERT INTO link_invitation (group_id, initiator, target, created_by, created_ms, initiator_linked, target_linked, state) VALUES (1, 7, 8, 1, 0, '{}', '{}', 'pending')").execute(db.pool()).await.unwrap();
    assert!(rejected(&db, "INSERT INTO link_invitation (group_id, initiator, target, created_by, created_ms, initiator_linked, target_linked, state) VALUES (1, 7, 9, 1, 0, '{}', '{}', 'pending')").await);
    assert!(rejected(&db, "INSERT INTO link_invitation (group_id, initiator, target, created_by, created_ms, initiator_linked, target_linked, state) VALUES (1, 9, 8, 1, 0, '{}', '{}', 'pending')").await);
    assert!(rejected(&db, "INSERT INTO link_invitation (group_id, initiator, target, created_by, created_ms, initiator_linked, target_linked, state, confirmed_by) VALUES (2, 7, 8, 1, 0, '{}', '{}', 'pending', 5)").await, "confirmed only when applied");
    db.drop_db().await;
}
