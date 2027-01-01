//! A small installation, written by hand: 20 relays, 40 events of one author, one of them on two relays, the readings and
//! the checks of these two, and one closed day of the tables that the job of a day keeps.

use crate::world::{self, R};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::{self, TempDb};

/// The insert day of every row, 2026-12-09, the newest closed one.
pub(crate) const D: u16 = 20_796;
pub(crate) const AUTHOR: &str = "1111111111111111111111111111111111111111111111111111111111111111";
/// The time of the last acknowledged batch: the `as_of_ms` of an answer that reads the record.
pub(crate) const AS_OF: u64 = 1_796_860_000_000;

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
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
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
    testkit::locate(
        db.store(),
        &[
            Locator::IdIndex,
            Locator::Tags,
            Locator::ByTime,
            Locator::ByAuthor,
        ],
        "1",
    )
    .await;
}

/// The user that loads the dictionary of the canonical relays, which a write of the registry needs.
pub(crate) async fn canon_loader(db: &TempDb) {
    let user = "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'";
    run(db, user).await;
    let grant = format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name());
    run(db, &grant).await;
}

/// The relays `wss://r<n>.example` 1 to 20: the first 18 are active, the last two dormant. 1 and 2 have the event 1,
/// a reading of 2026-11 and 2026-12, and two checks.
async fn relays(db: &TempDb) {
    let day = u64::from(D) * 86_400;
    canon_loader(db).await;
    for sql in [
        format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES ({day}, 'all', '{{\"default\":\"full\"}}', 0)"
        ),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, noticed_at, insert_day, kind) \
             SELECT created_at, id, number, 'req', fromUnixTimestamp64Milli({}), {D}, kind \
             FROM events, numbers(1, 2) AS n WHERE id = unhex('{}')",
            (day + 3_600) * 1_000,
            id(1)
        ),
        format!(
            "INSERT INTO readings (relay_url_id, started_at, looks_at, with_login, kinds, created_from, created_to, read_back_to, ended_at, outcome) \
             SELECT number, {day} + 100, 'past', false, [(0, 65535)], 1793491200, 1796860000, 1793491200, {day} + 200, 'complete' \
             FROM numbers(1, 2)"
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, ms, events) \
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

/// The job of a day has counted up to the day `D`.
async fn counted(db: &TempDb) {
    run(
        db,
        "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(insert_day) \
         FROM events GROUP BY pubkey, kind",
    )
    .await;
    for table in [
        "author_counts",
        "author_kind",
        "current",
        "deletion",
        "list_span",
        "write_relay_span",
    ] {
        run(
            db,
            &format!(
                "INSERT INTO derived_state (tbl, done_insert_day, epoch, map_version, kept_months, state, updated) \
                 SELECT '{table}', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_of_url"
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
    counted(&db).await;
    db
}
