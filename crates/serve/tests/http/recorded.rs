//! A small installation, written by hand: 20 relays, 40 events of one author, two sightings, sessions, checks, and one
//! closed day of every statistics table that a route reads.

use std::time::SystemTime;

use bigbrotr_store::ops::{Hooks, repair};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;

use crate::world::{self, R};

/// The insert day of every row, 2026-12-09, the newest closed one.
pub(crate) const D: u16 = 20_796;
pub(crate) const AUTHOR: &str = "1111111111111111111111111111111111111111111111111111111111111111";
/// The time of the last acknowledged batch: the `as_of_ms` of an answer that reads the record.
pub(crate) const AS_OF: u64 = 1_796_860_000_000;

const DAILY: [&str; 24] = [
    "arrival_spread",
    "id_checks",
    "relay_reach",
    "relay_census_day",
    "kind_day",
    "seen_day",
    "relay_day",
    "relay_kind_month",
    "replication",
    "coverage_month",
    "coverage_span",
    "active_authors",
    "author_kind",
    "deletion",
    "current",
    "relay_span",
    "delay_first",
    "relay_lag",
    "relay_removal_month",
    "headline_log",
    "deletion_log",
    "cited_day",
    "zap_month",
    "zap_signer_month",
];
const MONTHLY: [&str; 10] = [
    "holder_month",
    "deletion_compliance",
    "no_holder_left",
    "selective_absence",
    "selective_absence_author",
    "author_volume_month",
    "overlap",
    "replication_month",
    "seen_only_here",
    "author_dist",
];

async fn run(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The id of the event `n`. Its first 8 bytes are of no other event: `bb.event_by_id` reads 8 events of one prefix.
pub(crate) fn id(n: u32) -> String {
    format!("{n:016x}{n:048x}")
}

/// The events `1` to `n` of `AUTHOR`, one second apart from 2026-11-28 on, with their locators and their arrival. The
/// event 40 is an article, `30023:<AUTHOR>:a,b`; every other one is of kind 1 with the tag `t` = `a,b`.
pub(crate) async fn events(db: &TempDb, n: u32) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT if(number = 40, 30023, 1), unhex('{AUTHOR}'), 1795824000 + number, \
                    unhex(concat(leftPad(lower(hex(number)), 16, '0'), leftPad(lower(hex(number)), 48, '0'))), \
                    unhex(repeat('00', 64)), \
                    [[if(number = 40, 'd', 't'), 'a,b']], 'text', 4, 'full', {D} \
             FROM numbers(1, {n})"
        ),
    )
    .await;
    located(db).await;
}

/// The locators and the arrival of the events of `db`, all of the insert day `D`.
pub(crate) async fn located(db: &TempDb) {
    run(
        db,
        &format!(
            "INSERT INTO by_arrival SELECT {AS_OF}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events"
        ),
    )
    .await;
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO batch VALUES ({AS_OF}, 'live', to_timestamp({AS_OF} / 1000.0), {D}, 0, 0)"
        ))
        .await
        .unwrap();
    for l in [
        Locator::IdIndex,
        Locator::Tags,
        Locator::ByTime,
        Locator::ByAuthor,
    ] {
        marked_day::mark(db.postgres(), l, D.into(), SystemTime::now())
            .await
            .unwrap();
    }
    repair::rebuild_marked_with(db.store(), None, Hooks::default())
        .await
        .unwrap();
}

/// The user that loads the dictionary of the canonical relays, which a write of the registry needs.
pub(crate) async fn canon_loader(db: &TempDb) {
    let user = "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'";
    run(db, user).await;
    let grant = format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name());
    run(db, &grant).await;
}

/// The relays `wss://r<n>.example` 1 to 20: the first 18 are active, the last two dormant. 1 and 2 have a sighting of
/// the event 1, a session of 2026-11 and 2026-12, and two checks.
async fn relays(db: &TempDb) {
    let day = u64::from(D) * 86_400;
    canon_loader(db).await;
    for sql in [
        format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES ({day}, 'all', '{{\"default\":\"full\"}}', 0)"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, number, 'req', 0, fromUnixTimestamp64Milli({}), {D}, kind \
             FROM events, numbers(1, 2) AS n WHERE id = unhex('{}')",
            (day + 3_600) * 1_000,
            id(1)
        ),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT number, number, 'anon', 'req', '{{\"since\":1793491200,\"until\":1796859999}}', 1793491200, \
                    1796860000, {day} + 100, {day} + 200, 'ok' \
             FROM numbers(1, 2)"
        ),
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ms, events) \
             SELECT t, number, number, fromUnixTimestamp64Milli({}), 1, 1, 1, 'ok', 120, if(t = 'read', 5, NULL) \
             FROM numbers(1, 2) ARRAY JOIN ['open', 'read'] AS t",
            (day + 7_200) * 1_000
        ),
    ] {
        run(db, &sql).await;
    }
    let relays: Vec<R> = (1..=20)
        .map(|n| {
            let relay = R::active(n, &format!("wss://r{n}.example"), n, "up");
            if n > 18 {
                relay.state("dormant")
            } else {
                relay
            }
        })
        .collect();
    world::registry(db, &relays).await;
}

/// The rows of the jobs of the day `D`, of the relays 1 and 2 and of the kinds 1 and 5.
async fn statistics(db: &TempDb) {
    for (table, rows) in [
        (
            "kind_day (day, kind, ins, n, bytes, readded)",
            format!("(20785, 1, {D}, 10, 100, 0), (20785, 5, {D}, 3, 0, 0)"),
        ),
        ("seen_day (ins, month, events)", format!("({D}, 20758, 13)")),
        (
            "relay_day (relay, day, ins, n, readded)",
            format!("(1, 20785, {D}, 10, 0), (2, 20785, {D}, 4, 0)"),
        ),
        (
            "relay_kind_month (relay, month, kind, ins, n)",
            format!("(1, 202611, 1, {D}, 10), (2, 202611, 1, {D}, 4)"),
        ),
        (
            "relay_span (relay, first_ca, last_ca)",
            "(1, 1793491200, 1796256000), (2, 1793491200, 1796256000)".to_owned(),
        ),
        (
            "replication (month, kind, k, ins, delta)",
            format!("(202611, 1, 1, {D}, 6), (202611, 1, 2, {D}, 4)"),
        ),
        (
            "active_authors (period, start, n, as_of)",
            format!("('day', 20785, 3, {D}), ('month', 20758, 5, {D})"),
        ),
        (
            // the event 1, and one that is not stored
            "cited_day (ins, ref, target, authors, replies, quotes, reactions, reposts, zaps)",
            format!(
                "({D}, 'any', unhex('{stored}'), 4, 3, 0, 2, 0, 0), ({D}, 'any', unhex('{other}'), 6, 0, 0, 6, 0, 0), \
                 ({D}, 'reply', unhex('{stored}'), 3, 3, 0, 2, 0, 0)",
                stored = id(1),
                other = id(99)
            ),
        ),
        (
            "author_dist (metric, b, authors, as_of)",
            "('one_time_keys', 0, 41, 20787), ('events', 0, 6, 20787)".to_owned(),
        ),
        (
            "overlap (r1, month, r2, n, as_of)",
            format!(
                "(1, 202611, 1, 10, {D}), (2, 202611, 2, 4, {D}), (1, 202611, 2, 3, {D}), (2, 202611, 1, 3, {D})"
            ),
        ),
        (
            "replication_month (month, kind, count_by, k, n, as_of)",
            format!("(202611, 1, 'content_groups', 1, 7, {D})"),
        ),
        (
            "author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of)",
            // 4 authors of 10 events: one of 1 event, two of 2 and 3, one of 4
            format!(
                "('2026-11-01', 'kind', 1, '', 0, 4, 10, 2, [4, 3, 2, 1], {D}), \
                 ('2026-11-01', 'kind', 1, '', 1, 1, 1, 0, [], {D}), \
                 ('2026-11-01', 'kind', 1, '', 2, 2, 5, 0, [], {D}), \
                 ('2026-11-01', 'kind', 1, '', 3, 1, 4, 0, [], {D})"
            ),
        ),
        (
            "delay_first (month, kind, b, late, ins, n)",
            format!("(202611, 1, 0, 'no', {D}, 6), (202611, 1, 3, 'no', {D}, 1)"),
        ),
        (
            "relay_lag (relay, month, b, ins, n)",
            format!("(1, 202611, 0, {D}, 3), (1, 202611, 11, {D}, 1)"),
        ),
        (
            "relay_removal_month (relay, month, w_month, ins, retention, superseded, deleted, expired, unexplained, \
             back, audited)",
            format!(
                "(1, 202611, 202610, 20780, 2, 1, 0, 0, 5, 1, 1000), (1, 202612, 202610, {D}, 0, 0, 3, 0, 1, 0, 990)"
            ),
        ),
        (
            "headline_log",
            format!("({D}, 'events_month', '2026-11-01', 10, 2, 2, 0, now64(3))"),
        ),
        (
            "deletion_log",
            format!("({D}, 3, 1, 1, 1, 0, 1, 2, now64(3))"),
        ),
        (
            "seen_only_here (relay, month, declared, n, as_of)",
            format!("(1, 202611, 'yes', 2, {D})"),
        ),
        (
            "coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of)",
            format!(
                "(1, 202611, 'anon', 'req', 2592000, 2592000, [], {D}), (2, 202611, 'anon', 'req', 1000, 2592000, [], {D})"
            ),
        ),
        (
            "coverage_span",
            format!("(1, 'anon', 'req', [(1793491200, 1796860000, [])], [], [], {D})"),
        ),
        (
            "arrival_spread (month, kind, kb, b, ins, n)",
            format!("(202611, 1, 2, 4, {D}, 9), (202611, 1, 3, 6, {D}, 5)"),
        ),
        (
            "id_checks (relay, month, claim, ins, served, not_served, not_checkable)",
            // the last row is of the targets of deletion requests: in no answer
            format!(
                "(1, 202611, 'announced', {D}, 18, 2, 1), (1, 202611, 'known', {D}, 3, 16, 0), \
                 (2, 202611, 'deleted_target', {D}, 1, 1, 0)"
            ),
        ),
        (
            "deletion_compliance (month, relay, kind, told, still_served, still_announced, removed, as_of)",
            format!("(202611, 1, 1, 5, 0, 1, 2, {D}), (202611, 2, 1, 4, 0, 0, 4, {D})"),
        ),
        (
            "no_holder_left (month, kind, events, not_audited, caused, none_left, as_of)",
            format!("(202611, 1, 9, 3, 1, 2, {D}), (202611, 5, 2, 2, 0, 0, {D})"),
        ),
        (
            "selective_absence (month, relay, kind, expected, refused_or_never, removed, audited, as_of)",
            format!("(202611, 1, 1, 1000, 20, 0, 900, {D}), (202611, 2, 1, 4, 0, 0, 0, {D})"),
        ),
        (
            "selective_absence_author (month, relay, author, kind, expected, days, refused_or_never, removed, audited, as_of)",
            format!("(202611, 1, unhex('{AUTHOR}'), 1, 20, 5, 19, 0, 20, {D})"),
        ),
        (
            "relay_reach (relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms)",
            format!(
                "(1, {D}, 86000, 400, 0, 0, 6, [80, 90], [120]), (2, {D}, 0, 0, 86400, 0, 0, [], [])"
            ),
        ),
        (
            "relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn)",
            format!(
                "({D}, 'answered', 'all', '', 2, 2, 2, 0), ({D}, 'known', 'software', 'strfry', 1, 2, 1, 0), \
                 ({D}, 'answered', 'software', 'strfry', 1, 1, 1, 0)"
            ),
        ),
        (
            "holder_month (month, dim, key, position, events, notes, on_one_relay, as_of)",
            format!(
                "('2026-11-01', 'cover', '1', 1, 12, 9, 3, {D}), \
                 ('2026-11-01', 'no_other_country', 'DE', 0, 7, 5, 2, {D}), \
                 ('2026-11-01', 'no_other_country', 'relay:2', 0, 1, 1, 1, {D})"
            ),
        ),
        (
            "zap_month (month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, self_n, \
             self_msat, recv_n, recv_msat)",
            ["'p'", "'P'"]
                .map(|of| {
                    format!(
                        "(202611, {of}, unhex('{AUTHOR}'), {D}, 3, 24000, [21000, 1000, 2000], 1, 0, 0, 0, 0, 0, 0)"
                    )
                })
                .join(", "),
        ),
        (
            "zap_signer_month (month, signer, ins, receipts, invalid, repeated, implausible, self_n, recv_n, unknown)",
            format!("(202611, repeat('a', 32), {D}, 3, 1, 0, 0, 0, 0, 2)"),
        ),
    ] {
        run(db, &format!("INSERT INTO {table} VALUES {rows}")).await;
    }
    run(
        db,
        "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
         FROM events GROUP BY pubkey, kind",
    )
    .await;
    for table in DAILY.into_iter().chain(MONTHLY) {
        run(
            db,
            &format!(
                "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
                 SELECT '{table}', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
            ),
        )
        .await;
    }
}

/// The whole installation.
pub(crate) async fn world() -> TempDb {
    world_with(&[]).await
}

/// `world` with the rows of `more`, written before every table that is made from the record.
pub(crate) async fn world_with(more: &[String]) -> TempDb {
    let db = TempDb::new().await;
    for sql in more {
        run(&db, sql).await;
    }
    events(&db, 40).await;
    relays(&db).await;
    statistics(&db).await;
    db
}
