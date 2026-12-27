//! The v0.3 coordination row functions of `store::pg::rows` on a migrated `TempDb` (docs/spec/data.md#postgresql):
//! what each one writes, what a hostile input leaves (a typed error and no row changed), and what two writers of one
//! row at once leave. The checks read the rows with SQL written here, never with the functions under test.

use std::future::Future;
use std::pin::{Pin, pin};
use std::time::SystemTime;

use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::relay_state::Outcome;
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::alert_state::{self, Alert, Severity};
use bigbrotr_store::pg::rows::backup_proof::{self, Proof};
use bigbrotr_store::pg::rows::candidate::{self, Attempt, Candidate, Status};
use bigbrotr_store::pg::rows::derived::{self, Derived};
use bigbrotr_store::pg::rows::endpoint::{self, Endpoint, Random, Scheme, Step1};
use bigbrotr_store::pg::rows::epoch_journal::{self, Journal, Sample};
use bigbrotr_store::pg::rows::invariant_day::{self, Check, Invariant};
use bigbrotr_store::pg::rows::level_raise;
use bigbrotr_store::pg::rows::migration_announce::{self, Announce};
use bigbrotr_store::pg::rows::part_snapshot::{self, Part};
use bigbrotr_store::pg::rows::relay_state::{self, Change, Judged, Judgement};
use bigbrotr_store::pg::rows::repeats::{self, Repeats, Table};
use bigbrotr_store::testkit::TempDb;

use crate::rows::{DAY_START, entry, host, marks_read_back, sample, t};

/// The engines of `compose.yaml`, as `tools/gate` sets them in `BB_TEST_POSTGRES`.
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// A second connection to the PostgreSQL database of `db`: with the one of `db`, the 2 of a test.
pub(crate) async fn second(db: &TempDb) -> tokio_postgres::Client {
    let url = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let mut config: tokio_postgres::Config = url.parse().unwrap();
    config.dbname(db.name());
    let (client, connection) = config.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

/// The SQLSTATE of a PostgreSQL error, else `None`.
pub(crate) fn sqlstate<T: std::fmt::Debug>(r: &Result<T, Error>) -> Option<String> {
    match r {
        Err(Error::Postgres { source, .. }) => source.code().map(|c| c.code().to_owned()),
        _ => None,
    }
}

/// Every row of `table` as text, times in UTC, in byte order: what a failed call must leave as it was.
pub(crate) async fn dump(pg: &tokio_postgres::Client, table: &str) -> Vec<String> {
    pg.batch_execute("SET TimeZone = 'UTC'").await.unwrap();
    pg.query(
        &format!("SELECT t::text FROM {table} t ORDER BY t::text COLLATE \"C\""),
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// Waits until a backend of this database other than `pg` waits on a lock that the open transaction of `pg` holds, and
/// returns its pid. No sleep: each round is one query. Panics if `call` ends first. A test that ends the backend takes
/// this pid and does not look again: PostgreSQL shows no wait for an instant each time a signal wakes the backend.
pub(crate) async fn until_blocked<T: std::fmt::Debug>(
    pg: &tokio_postgres::Client,
    call: &mut Pin<&mut impl Future<Output = T>>,
) -> i32 {
    loop {
        let waiting = async {
            // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            pg.query(
                "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
                 AND pid <> pg_backend_pid() AND wait_event_type = 'Lock'",
                &[],
            )
            .await
            .unwrap()
            .first()
            .map(|r| r.get(0))
        };
        tokio::select! {
            r = call.as_mut() => panic!("the call ended before it waited: {r:?}"),
            blocked = waiting => if let Some(pid) = blocked { return pid },
        }
    }
}

fn change(relay: i32, at: SystemTime, state: RelayState, health: Health) -> Change {
    Change {
        relay,
        at,
        state,
        health,
        alias_of: None,
        round_outcome: None,
        reason: "round".to_owned(),
        round: None,
    }
}

/// `change`, judged from a row in `from_state` and `from_health`; no `recheck_at`.
fn judged(change: Change, from_state: RelayState, from_health: Health) -> Judged {
    Judged {
        change,
        from_state,
        from_health,
        recheck_at: None,
    }
}

/// `relay` as (state, health, alias_of, state_at).
async fn relay_row(
    pg: &tokio_postgres::Client,
    relay: i32,
) -> (String, String, Option<i32>, SystemTime) {
    let r = pg
        .query_one(
            "SELECT state, health, alias_of, state_at FROM relay WHERE id = $1",
            &[&relay],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

/// The log rows of `relay` as (at, from_state, to_state, health, round_outcome, alias_of, reason, round), by time.
type LogRow = (
    SystemTime,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<i32>,
    String,
    Option<i32>,
);

async fn log_rows(pg: &tokio_postgres::Client, relay: i32) -> Vec<LogRow> {
    pg.query(
        "SELECT at, from_state, to_state, health, round_outcome, alias_of, reason, round FROM relay_state_log \
         WHERE relay = $1 ORDER BY at",
        &[&relay],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get(0),
            r.get(1),
            r.get(2),
            r.get(3),
            r.get(4),
            r.get(5),
            r.get(6),
            r.get(7),
        )
    })
    .collect()
}

fn s(text: &str) -> String {
    text.to_owned()
}

// Property: a change of a relay and its log row are written together or not at all, and only while the row has the
// state and health that the change was judged from. A clean call writes both, with the state before it as from_state
// and round_outcome NULL when no round wrote it; state_at moves only with the state. A backend killed inside the call,
// a log row of the same relay and time and a text the engine refuses each leave neither, with a typed error; an
// unknown relay and a row in another state or health are Stale and leave neither. Two changes of one relay at once:
// the second, judged from the row before the first, waits on it and is Stale; judged from the row the first wrote, it
// logs that state. Source of truth: the rules of docs/spec/data.md#relays and #postgresql ("the census writes the
// PostgreSQL row in the transaction of the change"; "round_outcome NULL when no round wrote the row"),
// docs/spec/census.md#registry-writes ("holds only while the row has the state and health that the census judged
// from") and the rows read here with SQL.
#[tokio::test]
async fn relay_state_apply_is_atomic() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (_, relays) = host(&db, "state.example.com", 1).await;
    let r = relays[0];

    // Clean: active to dormant, no round.
    let to_dormant = Change {
        reason: s("down-7d"),
        ..change(r, t(DAY_START), RelayState::Dormant, Health::Unknown)
    };
    // Judged from a health the row does not have: nothing is written.
    let before = (dump(pg, "relay").await, dump(pg, "relay_state_log").await);
    assert_eq!(
        relay_state::apply(
            pg,
            &judged(to_dormant.clone(), RelayState::Active, Health::Down)
        )
        .await
        .unwrap(),
        Judgement::Stale
    );
    assert_eq!(
        (dump(pg, "relay").await, dump(pg, "relay_state_log").await),
        before
    );
    assert_eq!(
        relay_state::apply(pg, &judged(to_dormant, RelayState::Active, Health::Unknown))
            .await
            .unwrap(),
        Judgement::Written
    );
    assert_eq!(
        relay_row(pg, r).await,
        (s("dormant"), s("unknown"), None, t(DAY_START))
    );
    let first = (
        t(DAY_START),
        Some(s("active")),
        s("dormant"),
        Some(s("unknown")),
        None,
        None,
        s("down-7d"),
        None,
    );
    assert_eq!(log_rows(pg, r).await, [first]);

    // A round that answers: the state moves; a second answered round changes only the health, so state_at stays.
    let back = Change {
        round_outcome: Some(Outcome::Answered),
        round: Some(7),
        ..change(r, t(DAY_START + 60), RelayState::Active, Health::Up)
    };
    assert_eq!(
        relay_state::apply(pg, &judged(back, RelayState::Dormant, Health::Unknown))
            .await
            .unwrap(),
        Judgement::Written
    );
    let failed_one = Change {
        round_outcome: Some(Outcome::Failed),
        round: Some(8),
        ..change(r, t(DAY_START + 120), RelayState::Active, Health::Down)
    };
    assert_eq!(
        relay_state::apply(pg, &judged(failed_one, RelayState::Active, Health::Up))
            .await
            .unwrap(),
        Judgement::Written
    );
    assert_eq!(
        relay_row(pg, r).await,
        (s("active"), s("down"), None, t(DAY_START + 60))
    );
    let logged = log_rows(pg, r).await;
    assert_eq!(logged.len(), 3);
    assert_eq!(
        logged[2],
        (
            t(DAY_START + 120),
            Some(s("active")),
            s("active"),
            Some(s("down")),
            Some(s("failed")),
            None,
            s("round"),
            Some(8)
        )
    );

    // Hostile: the same relay and time again, a NUL byte in the reason: each fails typed. An unknown relay is Stale.
    // None writes anything.
    let (relay_before, log_before) = (dump(pg, "relay").await, dump(pg, "relay_state_log").await);
    let again = change(r, t(DAY_START + 120), RelayState::Dormant, Health::Unknown);
    assert_eq!(
        sqlstate(&relay_state::apply(pg, &judged(again, RelayState::Active, Health::Down)).await),
        Some(s("23505"))
    );
    let nul = Change {
        reason: s("round\0"),
        ..change(r, t(DAY_START + 180), RelayState::Dormant, Health::Unknown)
    };
    assert_eq!(
        sqlstate(&relay_state::apply(pg, &judged(nul, RelayState::Active, Health::Down)).await),
        Some(s("22021"))
    );
    let unknown = change(r + 1000, t(DAY_START + 180), RelayState::Active, Health::Up);
    assert_eq!(
        relay_state::apply(pg, &judged(unknown, RelayState::Active, Health::Up))
            .await
            .unwrap(),
        Judgement::Stale
    );
    assert_eq!(dump(pg, "relay").await, relay_before);
    assert_eq!(dump(pg, "relay_state_log").await, log_before);

    // A kill inside the call: an open transaction of the test holds a log row of the same key, so the call has
    // updated the relay and waits at its insert; its backend is ended there.
    let held = t(DAY_START + 240);
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "INSERT INTO relay_state_log (relay, at, to_state, reason) VALUES ($1, $2, 'active', 'held')",
        &[&r, &held],
    )
    .await
    .unwrap();
    {
        let killed = second(&db).await;
        let gone = judged(
            change(r, held, RelayState::Dormant, Health::Unknown),
            RelayState::Active,
            Health::Down,
        );
        let mut call = pin!(relay_state::apply(&killed, &gone));
        let pid = until_blocked(pg, &mut call).await;
        let ended: bool = pg
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap()
            .get(0);
        assert!(ended, "backend {pid} was not there");
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(dump(pg, "relay").await, relay_before);
    assert_eq!(dump(pg, "relay_state_log").await, log_before);

    // Two changes at once: the first holds the relay row in an open transaction; the second, judged from the row
    // before it, waits on it and then is Stale; judged again from the row the first wrote, it logs that state.
    let other = second(&db).await;
    pg.batch_execute("BEGIN").await.unwrap();
    let up = change(r, t(DAY_START + 300), RelayState::Active, Health::Up);
    assert_eq!(
        relay_state::apply(pg, &judged(up, RelayState::Active, Health::Down))
            .await
            .unwrap(),
        Judgement::Written
    );
    let dormant = change(r, t(DAY_START + 301), RelayState::Dormant, Health::Unknown);
    let late = judged(dormant.clone(), RelayState::Active, Health::Down);
    let mut call = pin!(relay_state::apply(&other, &late));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    assert_eq!(call.await.unwrap(), Judgement::Stale);
    assert_eq!(
        relay_row(pg, r).await,
        (s("active"), s("up"), None, t(DAY_START + 60))
    );
    assert_eq!(
        relay_state::apply(&other, &judged(dormant, RelayState::Active, Health::Up))
            .await
            .unwrap(),
        Judgement::Written
    );
    let logged = log_rows(pg, r).await;
    assert_eq!(
        logged[logged.len() - 2..]
            .iter()
            .map(|l| (l.1.clone(), l.2.clone(), l.3.clone()))
            .collect::<Vec<_>>(),
        [
            (Some(s("active")), s("active"), Some(s("up"))),
            (Some(s("active")), s("dormant"), Some(s("unknown")))
        ]
    );
    assert_eq!(
        relay_row(pg, r).await,
        (s("dormant"), s("unknown"), None, t(DAY_START + 301))
    );
}

/// `repeats` as (tbl, part, rows, pruned_at), by key.
async fn repeat_rows(pg: &tokio_postgres::Client) -> Vec<(String, i32, i64, Option<SystemTime>)> {
    pg.query(
        "SELECT tbl, part, rows, pruned_at FROM repeats ORDER BY tbl, part",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect()
}

// Property: `repeats::add` inside an epoch transaction that rolls back adds nothing, and inside one that commits, and
// on a plain connection, adds to the sum; two adds at once both count; `mark_pruned` sets pruned_at; `reset` clears
// rows and pruned_at. A sum or a value past bigint fails typed and leaves the row. Source of truth: the rules of
// docs/spec/data.md#postgresql (repeats: "added in the epoch transaction", "rows and pruned_at are reset when the
// partition is compacted") and the rows read here with SQL.
#[tokio::test]
async fn repeats_in_epoch_transaction() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut own = second(&db).await;

    let tx = own.transaction().await.unwrap();
    repeats::add(&tx, Table::Events, 202_612, 5).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(repeat_rows(pg).await, []);

    let tx = own.transaction().await.unwrap();
    repeats::add(&tx, Table::Events, 202_612, 5).await.unwrap();
    tx.commit().await.unwrap();
    repeats::add(&own, Table::Events, 202_612, 3).await.unwrap();
    repeats::add(&own, Table::Sightings, 0, 2).await.unwrap();
    assert_eq!(
        repeat_rows(pg).await,
        [
            (s("events"), 202_612, 8, None),
            (s("sightings"), 0, 2, None)
        ]
    );

    // Two adds at once: the second waits on the row lock of the first and adds to its sum.
    pg.batch_execute("BEGIN").await.unwrap();
    repeats::add(pg, Table::Events, 202_612, 3).await.unwrap();
    let mut call = pin!(repeats::add(&own, Table::Events, 202_612, 4));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    call.await.unwrap();
    assert_eq!(repeat_rows(pg).await[0].2, 15);

    // Hostile: past bigint as a value, and as a sum.
    let before = repeat_rows(pg).await;
    assert_eq!(
        sqlstate(&repeats::add(pg, Table::Events, 202_612, u64::MAX).await),
        Some(s("22003"))
    );
    let max = u64::try_from(i64::MAX).unwrap();
    assert_eq!(
        sqlstate(&repeats::add(pg, Table::Events, 202_612, max).await),
        Some(s("22003"))
    );
    assert_eq!(repeat_rows(pg).await, before);

    repeats::mark_pruned(pg, Table::Events, 202_612, t(DAY_START))
        .await
        .unwrap();
    repeats::mark_pruned(pg, Table::Transitions, 1, t(DAY_START))
        .await
        .unwrap();
    assert_eq!(
        repeat_rows(pg).await,
        [
            (s("events"), 202_612, 15, Some(t(DAY_START))),
            (s("sightings"), 0, 2, None),
            (s("transitions"), 1, 0, Some(t(DAY_START)))
        ]
    );
    // A compaction read the row, then the writer added 3 rows and a prune marked the partition again: both stay.
    let read = repeats::list(pg).await.unwrap().remove(0);
    assert_eq!((read.rows, read.pruned_at), (15, Some(t(DAY_START))));
    repeats::add(pg, Table::Events, 202_612, 3).await.unwrap();
    repeats::mark_pruned(pg, Table::Events, 202_612, t(DAY_START + 60))
        .await
        .unwrap();
    let at = t(DAY_START + 90);
    let reset = |r: &Repeats| repeats::reset(pg, r.table, r.part, r.rows, r.pruned_at, at);
    reset(&read).await.unwrap();
    let after = |rows, pruned_at| (s("events"), 202_612, rows, pruned_at);
    assert_eq!(repeat_rows(pg).await[0], after(3, Some(t(DAY_START + 60))));
    // The next one takes the rest; a reset that repeats leaves 0, never less, and a partition with no row gets the
    // time.
    let read = repeats::list(pg).await.unwrap().remove(0);
    for _ in 0..2 {
        reset(&read).await.unwrap();
        assert_eq!(repeat_rows(pg).await[0], after(0, None));
    }
    let unknown = Repeats {
        part: 202_601,
        ..read
    };
    reset(&unknown).await.unwrap();
    let ended: Vec<_> = (repeats::list(pg).await.unwrap().iter())
        .map(|r| (r.table, r.part, r.rows, r.compacted_at))
        .collect();
    assert_eq!(
        ended,
        [
            (Table::Events, 202_601, 0, Some(at)),
            (Table::Events, 202_612, 0, Some(at)),
            (Table::Sightings, 0, 2, None),
            (Table::Transitions, 1, 0, None)
        ]
    );
}

// Property: two writers of one `epoch_journal` row at once: the second waits on the first, takes the row as its own
// only when it holds the same entries and samples, and leaves the row of the first as it is when only the samples
// differ; its `delete` of that content then leaves the row too. Source of truth: docs/spec/data.md#postgresql (the
// samples columns) and the rows read here with SQL.
#[tokio::test]
async fn epoch_journal_second_writer() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (mut mine, mut other) = (second(&db).await, second(&db).await);
    let journal = |samples: &[Sample]| Journal {
        epoch: 9,
        ins: 20_796,
        entries: vec![entry(3, 0)],
        samples: samples.to_vec(),
    };
    let found = [sample(1, 7), sample(2, 7)];
    for (theirs, own) in [(&found[..1], false), (&found[..], true)] {
        // What the second writer would hold, from a row under another number.
        let mut elsewhere = journal(theirs);
        elsewhere.epoch = 8;
        let held = epoch_journal::write(&mut other, &elsewhere).await.unwrap();
        let mut held = held.unwrap();
        held.epoch = 9;
        pg.batch_execute("DELETE FROM epoch_journal").await.unwrap();

        let mut tx = mine.transaction().await.unwrap();
        let first = epoch_journal::write(&mut tx, &journal(&found)).await;
        assert!(first.unwrap().is_some());
        let first = dump(tx.client(), "epoch_journal").await;
        let theirs = journal(theirs);
        let mut call = pin!(epoch_journal::write(&mut other, &theirs));
        until_blocked(pg, &mut call).await;
        tx.commit().await.unwrap();
        assert_eq!(call.await.unwrap(), own.then_some(held.clone()));
        assert_eq!(dump(pg, "epoch_journal").await, first);
        assert_eq!(epoch_journal::delete(pg, &held).await.unwrap(), own);
        let left = if own { vec![] } else { first };
        assert_eq!(dump(pg, "epoch_journal").await, left);
        pg.batch_execute("DELETE FROM epoch_journal").await.unwrap();
    }
}

// Property: migration_announce holds at most one row, `id = 1`: a second write replaces it, also when two writes
// come at once; `read` gives it back; `delete` leaves the table empty and says whether there was a row. Source of
// truth: docs/spec/data.md#postgresql (`id smallint PRIMARY KEY CHECK (id = 1)`, "migrate deletes the row") and the
// rows read here with SQL.
#[tokio::test]
async fn announce_is_one_row() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let rows = || async {
        pg.query("SELECT id, version, at FROM migration_announce", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get::<_, i16>(0),
                    r.get::<_, String>(1),
                    r.get::<_, SystemTime>(2),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(migration_announce::read(pg).await.unwrap(), None);
    let first = Announce {
        version: s("0004_census"),
        at: t(DAY_START),
    };
    let next = Announce {
        version: s("0005_relay_alias"),
        at: t(DAY_START + 60),
    };
    migration_announce::write(pg, &first).await.unwrap();
    migration_announce::write(pg, &next).await.unwrap();
    assert_eq!(
        rows().await,
        [(1, s("0005_relay_alias"), t(DAY_START + 60))]
    );
    assert_eq!(migration_announce::read(pg).await.unwrap(), Some(next));

    // Two writes at once: the second waits on the first and replaces its row.
    let other = second(&db).await;
    pg.batch_execute("BEGIN").await.unwrap();
    migration_announce::delete(pg).await.unwrap();
    migration_announce::write(pg, &first).await.unwrap();
    let later = Announce {
        version: s("0006_reader"),
        at: t(DAY_START + 120),
    };
    let mut call = pin!(migration_announce::write(&other, &later));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    call.await.unwrap();
    assert_eq!(rows().await, [(1, s("0006_reader"), t(DAY_START + 120))]);

    assert!(migration_announce::delete(pg).await.unwrap());
    assert_eq!(rows().await, []);
    assert!(!migration_announce::delete(pg).await.unwrap());
    assert_eq!(migration_announce::read(pg).await.unwrap(), None);
}

/// A Tor candidate.
const B: &str = "ws://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.onion";

fn cand(url: &str, mentioned: u64) -> Candidate {
    Candidate {
        url: canonical(url).unwrap(),
        discovered_at: t(DAY_START),
        discovered_source: s("event"),
        discovered_from: Some([7; 32]),
        last_mentioned_at: t(mentioned),
        attempts: 0,
        next_attempt_at: Some(t(DAY_START)),
        last_reason: None,
        status: Status::Waiting,
    }
}

/// `candidate` as (url, network, discovered_at, discovered_source, discovered_from, last_mentioned_at, attempts,
/// next_attempt_at, last_reason, status), by URL.
type CandRow = (
    String,
    String,
    SystemTime,
    String,
    Option<Vec<u8>>,
    SystemTime,
    i16,
    Option<SystemTime>,
    Option<String>,
    String,
);

async fn cand_rows(pg: &tokio_postgres::Client) -> Vec<CandRow> {
    pg.query(
        "SELECT url, network, discovered_at, discovered_source, discovered_from, last_mentioned_at, attempts, \
           next_attempt_at, last_reason, status FROM candidate ORDER BY url COLLATE \"C\"",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get(0),
            r.get(1),
            r.get(2),
            r.get(3),
            r.get(4),
            r.get(5),
            r.get(6),
            r.get(7),
            r.get(8),
            r.get(9),
        )
    })
    .collect()
}

/// The row of `url` in `rows`.
fn cand_row<'a>(rows: &'a [CandRow], url: &str) -> &'a CandRow {
    rows.iter().find(|r| r.0 == url).unwrap()
}

/// The attempt columns and status of a row: (attempts, next_attempt_at, last_reason, status).
fn attempt_cols(r: &CandRow) -> (i16, Option<SystemTime>, Option<String>, String) {
    (r.6, r.7, r.8.clone(), r.9.clone())
}

/// The URLs of the candidates of `networks` that are due at `at`, in the order of the read.
async fn due_urls(
    pg: &tokio_postgres::Client,
    at: u64,
    networks: &[Network],
    limit: i64,
) -> Vec<String> {
    let rows = candidate::due(pg, t(at), networks, &[], limit)
        .await
        .unwrap();
    rows.iter().map(|c| c.url.as_str().to_owned()).collect()
}

// Property: `due` gives the candidates of the networks it is asked for and of no other, so no network keeps another out
// of a pass: with 1,000 onion candidates, all older than the one clearnet candidate, a read of 1,000 on clearnet gives
// that one and a read on Tor the 1,000, where a read of both at once has no place for clearnet. Source of truth:
// docs/spec/census.md#validation ("Who validates"), the rows written here.
#[tokio::test]
async fn candidate_networks_apart() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    const A: &str = "wss://a.example.com";
    let a = Candidate {
        next_attempt_at: Some(t(DAY_START + 600)),
        ..cand(A, DAY_START)
    };
    assert!(candidate::upsert(pg, &a).await.unwrap());
    // A base32 name has the digits 2 to 7: the digits of n are written with letters.
    pg.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
           next_attempt_at, status) \
         SELECT 'ws://' || lpad(translate(n::text, '0123456789', 'cdefghijkl'), 56, 'b') || '.onion', 'tor', day, \
           'event', day, 0, day + n * interval '1 ms', 'waiting' \
         FROM generate_series(1, 1000) AS n, (SELECT $1::timestamptz AS day) AS d",
        &[&t(DAY_START)],
    )
    .await
    .unwrap();
    let due = |networks: &'static [Network]| due_urls(pg, DAY_START + 600, networks, 1_000);
    assert_eq!(due(&[Network::Clearnet]).await, [A]);
    let tor = due(&[Network::Tor]).await;
    assert_eq!(tor.len(), 1_000);
    assert!(tor.iter().all(|url| url.ends_with(".onion")));
    assert_eq!(due(&[Network::Clearnet, Network::Tor]).await, tor);
    assert_eq!(due(&[]).await, Vec::<String>::new());
}

// Property: a candidate URL has one row. Its first write sets the discovery columns for good. A later mention moves
// only last_mentioned_at, to the later of the two: it never changes the attempt columns or the status, also of an
// expired row. `attempt` writes only the attempt columns and the status, and writes nothing for an unknown URL. `due`
// gives the waiting rows whose attempt is due, oldest first, and never an expired row or one with no attempt planned;
// `expire` changes only a waiting row. Two first writes of one URL at once give one row, and a mention racing an
// attempt on one row keeps both, in either order. A NUL byte in a reason fails typed and changes nothing; a stored URL
// that is not canonical fails the read. Source of truth: docs/spec/census.md#sources ("a URL already in the
// candidate table only updates last_mentioned_at") and #validation (the attempt ladder, expired after the fifth
// failure), the DDL of docs/spec/data.md#postgresql, and the rows read here with SQL.
#[tokio::test]
async fn candidate_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    const A: &str = "wss://a.example.com";
    let a = cand(A, DAY_START + 100);
    assert!(candidate::upsert(pg, &a).await.unwrap());
    let failed = Attempt {
        attempts: 1,
        next_attempt_at: Some(t(DAY_START + 600)),
        last_reason: Some(s("timeout")),
        status: Status::Waiting,
    };
    assert!(candidate::attempt(pg, &a.url, &failed).await.unwrap());
    let none = canonical("wss://none.example.com").unwrap();
    assert!(!candidate::attempt(pg, &none, &failed).await.unwrap());

    // A mention from another source, older than the stored one, with the columns of a fresh candidate: nothing moves.
    let mention = Candidate {
        discovered_at: t(DAY_START + 50),
        discovered_source: s("nip66"),
        discovered_from: None,
        last_mentioned_at: t(DAY_START + 10),
        ..cand(A, DAY_START)
    };
    assert!(!candidate::upsert(pg, &mention).await.unwrap());
    let a_row = (
        s(A),
        s("clearnet"),
        t(DAY_START),
        s("event"),
        Some(vec![7; 32]),
        t(DAY_START + 100),
        1,
        Some(t(DAY_START + 600)),
        Some(s("timeout")),
        s("waiting"),
    );
    assert_eq!(cand_rows(pg).await, std::slice::from_ref(&a_row));
    // A newer mention moves last_mentioned_at alone.
    let newer = Candidate {
        last_mentioned_at: t(DAY_START + 200),
        ..mention.clone()
    };
    assert!(!candidate::upsert(pg, &newer).await.unwrap());
    assert_eq!(
        cand_rows(pg).await,
        [(
            s(A),
            s("clearnet"),
            t(DAY_START),
            s("event"),
            Some(vec![7; 32]),
            t(DAY_START + 200),
            1,
            Some(t(DAY_START + 600)),
            Some(s("timeout")),
            s("waiting"),
        )]
    );

    let b = Candidate {
        next_attempt_at: Some(t(DAY_START + 300)),
        ..cand(B, DAY_START)
    };
    let c = Candidate {
        next_attempt_at: None,
        ..cand("wss://c.example.com", DAY_START)
    };
    candidate::upsert(pg, &b).await.unwrap();
    candidate::upsert(pg, &c).await.unwrap();
    let both = [Network::Clearnet, Network::Tor];
    let due = |at: u64, limit: i64| due_urls(pg, at, &both, limit);
    assert_eq!(due(DAY_START + 299, 10).await, Vec::<String>::new());
    assert_eq!(due(DAY_START + 600, 10).await, [B, A]);
    assert_eq!(due(DAY_START + 600, 1).await, [B]);
    // A host is that of the URL rules, whatever port or path follows it.
    for url in ["ws://[2606:4700::1111]:81/a", "ws://1.1.1.1:81"] {
        let d = Candidate {
            next_attempt_at: Some(t(DAY_START + 100)),
            ..cand(url, DAY_START)
        };
        candidate::upsert(pg, &d).await.unwrap();
        let host = [d.url.host().to_owned()];
        assert_eq!(due(DAY_START + 100, 10).await, [url]);
        let rest = candidate::due(pg, t(DAY_START + 100), &[Network::Clearnet], &host, 10);
        assert_eq!(rest.await.unwrap(), []);
        let sql = "DELETE FROM candidate WHERE url = $1";
        pg.execute(sql, &[&url]).await.unwrap();
    }
    let read = candidate::due(pg, t(DAY_START + 600), &[Network::Clearnet], &[], 10)
        .await
        .unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(
        read[0],
        Candidate {
            last_mentioned_at: t(DAY_START + 200),
            attempts: 1,
            next_attempt_at: Some(t(DAY_START + 600)),
            last_reason: Some(s("timeout")),
            ..a.clone()
        }
    );
    assert_eq!(cand_row(&cand_rows(pg).await, B).1, "tor");

    // An expired row stays expired when it is mentioned again: only the census makes it waiting.
    assert!(candidate::expire(pg, &b.url).await.unwrap());
    assert!(!candidate::expire(pg, &b.url).await.unwrap());
    assert!(!candidate::expire(pg, &none).await.unwrap());
    let b_again = Candidate {
        last_mentioned_at: t(DAY_START + 500),
        ..b.clone()
    };
    assert!(!candidate::upsert(pg, &b_again).await.unwrap());
    let b_row = cand_row(&cand_rows(pg).await, B).clone();
    assert_eq!((b_row.5, b_row.9.as_str()), (t(DAY_START + 500), "expired"));
    assert_eq!(due(DAY_START + 600, 10).await, [A]);

    // Hostile: a NUL byte from a relay's answer in the reason of an attempt, and of a new row.
    let before = cand_rows(pg).await;
    let nul = Attempt {
        last_reason: Some(s("CLOSED\0")),
        ..failed.clone()
    };
    assert_eq!(
        sqlstate(&candidate::attempt(pg, &a.url, &nul).await),
        Some(s("22021"))
    );
    let nul_new = Candidate {
        last_reason: Some(s("CLOSED\0")),
        ..cand("wss://nul.example.com", DAY_START)
    };
    assert_eq!(
        sqlstate(&candidate::upsert(pg, &nul_new).await),
        Some(s("22021"))
    );
    assert_eq!(cand_rows(pg).await, before);

    // Two first writes of one URL at once: the second waits on the first and moves only the mention.
    let other = second(&db).await;
    pg.batch_execute("BEGIN").await.unwrap();
    let d = cand("wss://d.example.com", DAY_START + 5);
    assert!(candidate::upsert(pg, &d).await.unwrap());
    let d2 = Candidate {
        discovered_source: s("seed"),
        attempts: 2,
        ..cand("wss://d.example.com", DAY_START + 9)
    };
    let mut call = pin!(candidate::upsert(&other, &d2));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    assert!(!call.await.unwrap());
    let rows = cand_rows(pg).await;
    assert_eq!(
        rows.iter().filter(|r| r.0 == "wss://d.example.com").count(),
        1
    );
    let d_row = cand_row(&rows, "wss://d.example.com");
    assert_eq!(
        (&d_row.3, d_row.5, d_row.6),
        (&s("event"), t(DAY_START + 9), 0)
    );

    // A mention racing an attempt on one row, in both orders: the second waits on the row lock of the first, and the
    // row keeps the attempt of one and the mention of the other.
    let second_try = Attempt {
        attempts: 2,
        next_attempt_at: Some(t(DAY_START + 3_600)),
        last_reason: Some(s("dns")),
        status: Status::Waiting,
    };
    pg.batch_execute("BEGIN").await.unwrap();
    assert!(candidate::attempt(pg, &a.url, &second_try).await.unwrap());
    let at_300 = Candidate {
        last_mentioned_at: t(DAY_START + 300),
        ..mention.clone()
    };
    let mut call = pin!(candidate::upsert(&other, &at_300));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    assert!(!call.await.unwrap());
    let a_now = cand_row(&cand_rows(pg).await, A).clone();
    assert_eq!(a_now.5, t(DAY_START + 300));
    assert_eq!(
        attempt_cols(&a_now),
        (2, Some(t(DAY_START + 3_600)), Some(s("dns")), s("waiting"))
    );

    let third_try = Attempt {
        attempts: 3,
        next_attempt_at: Some(t(DAY_START + 86_400)),
        last_reason: Some(s("tls")),
        status: Status::Waiting,
    };
    pg.batch_execute("BEGIN").await.unwrap();
    let at_400 = Candidate {
        last_mentioned_at: t(DAY_START + 400),
        ..mention.clone()
    };
    assert!(!candidate::upsert(pg, &at_400).await.unwrap());
    let mut call = pin!(candidate::attempt(&other, &a.url, &third_try));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    assert!(call.await.unwrap());
    let a_now = cand_row(&cand_rows(pg).await, A).clone();
    assert_eq!(a_now.5, t(DAY_START + 400));
    assert_eq!(
        attempt_cols(&a_now),
        (3, Some(t(DAY_START + 86_400)), Some(s("tls")), s("waiting"))
    );
    assert_eq!((a_now.2, &a_now.3), (a_row.2, &a_row.3));

    // A row that is no canonical URL, written by hand, fails the read.
    pg.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, \
           next_attempt_at, status) VALUES ('WSS://E.example.com', 'clearnet', $1, 'seed', $1, $1, 'waiting')",
        &[&t(DAY_START)],
    )
    .await
    .unwrap();
    assert!(matches!(
        candidate::due(pg, t(DAY_START + 600), &[Network::Clearnet], &[], 10).await,
        Err(Error::Postgres { .. })
    ));
}

// Property: an endpoint row holds the result of step 1 and only a catch-all endpoint holds the answers of its random
// path; a second write replaces the row; an endpoint of a host that the registry lacks fails typed and writes
// nothing. Source of truth: the DDL and rule of docs/spec/data.md#postgresql ("all NULL when catch_all is not true,
// random_doc_norm also with no document") and the rows read here with SQL.
#[tokio::test]
async fn endpoint_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (h, _) = host(&db, "path.example.com", 0).await;
    let rows = || async {
        pg.query(
            "SELECT host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event, \
               random_doc_norm FROM endpoint",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.get::<_, i32>(0),
                r.get::<_, String>(1),
                r.get::<_, i32>(2),
                r.get::<_, String>(3),
                r.get::<_, Option<bool>>(4),
                r.get::<_, Option<SystemTime>>(5),
                r.get::<_, Option<String>>(6),
                r.get::<_, Option<bool>>(7),
                r.get::<_, Option<Vec<u8>>>(8),
            )
        })
        .collect::<Vec<_>>()
    };
    let e = Endpoint {
        host: h,
        scheme: Scheme::Wss,
        port: 443,
        parent: s("/relay"),
        step1: Step1::NoResult,
        catch_all_at: Some(t(DAY_START)),
    };
    endpoint::upsert(pg, &e).await.unwrap();
    assert_eq!(
        rows().await,
        [(
            h,
            s("wss"),
            443,
            s("/relay"),
            None,
            Some(t(DAY_START)),
            None,
            None,
            None
        )]
    );
    let catch_all = Endpoint {
        step1: Step1::CatchAll(Random {
            access: s("auth"),
            event: true,
            doc_norm: Some([3; 32]),
        }),
        catch_all_at: Some(t(DAY_START + 60)),
        ..e.clone()
    };
    endpoint::upsert(pg, &catch_all).await.unwrap();
    assert_eq!(
        rows().await,
        [(
            h,
            s("wss"),
            443,
            s("/relay"),
            Some(true),
            Some(t(DAY_START + 60)),
            Some(s("auth")),
            Some(true),
            Some(vec![3; 32])
        )]
    );
    let by_path = Endpoint {
        step1: Step1::ByPath,
        ..e.clone()
    };
    endpoint::upsert(pg, &by_path).await.unwrap();
    assert_eq!(
        rows().await,
        [(
            h,
            s("wss"),
            443,
            s("/relay"),
            Some(false),
            Some(t(DAY_START)),
            None,
            None,
            None
        )]
    );

    let before = rows().await;
    let unknown = Endpoint {
        host: h + 1000,
        ..e.clone()
    };
    assert_eq!(
        sqlstate(&endpoint::upsert(pg, &unknown).await),
        Some(s("23503"))
    );
    assert_eq!(rows().await, before);
}

// Property: the checkpoint rows of maintain and the jobs come back as written, one row per key, and a second write
// replaces it: derived (with its month list), invariant_day, alert_state. A backup proof sets chain_bad
// when it fails and keeps it when it passes, until end_marks. The part snapshot is replaced whole, and a snapshot
// with two parts of one key keeps the old one whole. A key past the size the index takes fails typed and writes
// nothing. Source of truth: the DDL and rules of docs/spec/data.md#postgresql (backup_proof, part_snapshot) and the
// rows read here with SQL.
#[tokio::test]
async fn checkpoint_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();

    // derived
    assert_eq!(derived::get(pg, "relay_day").await.unwrap(), None);
    let d = Derived {
        tbl: s("relay_day"),
        done_ins: 20_796,
        epoch: 2,
        canon: 3,
        canon_removed: Some(0),
        kept_months: vec![202_611, 202_612],
        moved_months: vec![202_610],
        rolled: 20_700,
        state: derived::State::Rebuilding,
        updated: t(DAY_START),
    };
    derived::put(pg, &d).await.unwrap();
    // `since` is the first of the writes that are not `ok`.
    let again = Derived {
        state: derived::State::Failed,
        updated: t(DAY_START + 60),
        ..d.clone()
    };
    derived::put(pg, &again).await.unwrap();
    assert_eq!(
        dump(pg, "derived").await,
        [
            "(relay_day,20796,2,3,0,\"{202611,202612}\",{202610},20700,failed,\"2026-12-09 00:00:00+00\",\"2026-12-09 \
             00:01:00+00\")"
        ]
    );
    let done = Derived {
        canon_removed: None,
        kept_months: vec![],
        moved_months: vec![],
        state: derived::State::Ok,
        ..d.clone()
    };
    derived::put(pg, &done).await.unwrap();
    assert_eq!(derived::get(pg, "relay_day").await.unwrap(), Some(done));
    assert_eq!(
        dump(pg, "derived").await,
        ["(relay_day,20796,2,3,,{},{},20700,ok,,\"2026-12-09 00:00:00+00\")"]
    );

    // invariant_day
    let check = Check {
        ins: 20_796,
        name: Invariant::SightingsWithoutEvent,
        value: 4,
        checked_at: t(DAY_START),
        ms: 1_200,
    };
    invariant_day::put(pg, &check).await.unwrap();
    invariant_day::put(
        pg,
        &Check {
            value: 0,
            ..check.clone()
        },
    )
    .await
    .unwrap();
    invariant_day::put(
        pg,
        &Check {
            name: Invariant::EventsWithoutSighting,
            ..check.clone()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        dump(pg, "invariant_day").await,
        [
            "(20796,events_without_sighting,4,\"2026-12-09 00:00:00+00\",1200)",
            "(20796,sightings_without_event,0,\"2026-12-09 00:00:00+00\",1200)"
        ]
    );

    // alert_state
    let firing = Alert {
        alert: s("DiskLow"),
        severity: Severity::Critical,
        state: alert_state::State::Firing,
        since: Some(t(DAY_START)),
        value: Some(s("4% free")),
        resolved_at: None,
        notified_at: None,
        notify_error: Some(s("connection refused")),
        reading: None,
    };
    alert_state::put(pg, &firing).await.unwrap();
    alert_state::put(
        pg,
        &Alert {
            state: alert_state::State::Resolved,
            resolved_at: Some(t(DAY_START + 60)),
            notified_at: Some(t(DAY_START + 61)),
            notify_error: None,
            reading: Some(12),
            ..firing.clone()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        dump(pg, "alert_state").await,
        [
            "(DiskLow,critical,resolved,\"2026-12-09 00:00:00+00\",\"4% free\",\"2026-12-09 00:01:00+00\",\
             \"2026-12-09 00:01:01+00\",,12)"
        ]
    );

    // backup_proof: a failed proof marks the chain and a passing one keeps the mark; the mark of a PostgreSQL file ends
    // with a good copy of it; the next backup ends every mark.
    let chain_bad = || async {
        pg.query_one(
            "SELECT result, chain_bad FROM backup_proof WHERE tbl = 'events' AND partition = '202612'",
            &[],
        )
        .await
        .unwrap()
    };
    let proof = Proof {
        tbl: s("events"),
        partition: s("202612"),
        backup: s("2026-12-09"),
        piece: s("events-202612-3"),
        cycle: 4,
        proven_at: t(DAY_START),
        result: backup_proof::Outcome::Fail,
        detail: Some(s("count")),
        record_bad: false,
        of_an_older: false,
        restored: None,
    };
    backup_proof::put(pg, &proof).await.unwrap();
    let r = chain_bad().await;
    assert_eq!(
        (r.get::<_, String>(0), r.get::<_, bool>(1)),
        (s("fail"), true)
    );
    let ok = Proof {
        result: backup_proof::Outcome::Ok,
        detail: None,
        cycle: 5,
        ..proof.clone()
    };
    backup_proof::put(pg, &ok).await.unwrap();
    let r = chain_bad().await;
    assert_eq!(
        (r.get::<_, String>(0), r.get::<_, bool>(1)),
        (s("ok"), true)
    );
    let file = Proof {
        tbl: s("pg:job"),
        partition: String::new(),
        ..proof.clone()
    };
    let marks = || async {
        pg.query_one(
            "SELECT string_agg(tbl, ',' ORDER BY tbl) FROM backup_proof WHERE chain_bad",
            &[],
        )
        .await
        .unwrap()
        .get::<_, Option<String>>(0)
    };
    backup_proof::put(pg, &file).await.unwrap();
    assert_eq!(marks().await.as_deref(), Some("events,pg:job"));
    let good = Proof {
        result: backup_proof::Outcome::Ok,
        ..file.clone()
    };
    backup_proof::put(pg, &good).await.unwrap();
    assert_eq!(marks().await.as_deref(), Some("events"));
    backup_proof::put(pg, &file).await.unwrap();
    backup_proof::end_marks(pg, (&[], &[])).await.unwrap();
    assert_eq!(marks().await, None);
    backup_proof::put(pg, &ok).await.unwrap();
    assert_eq!(marks().await, None);
    assert_eq!(dump(pg, "backup_proof").await.len(), 2);

    // A partition that is damaged in the record gets the other mark, no chain. The mark stays through a backup that names
    // the partition, and ends with one that does not, or with a proof that says otherwise.
    let bad = Proof {
        partition: s("202610"),
        record_bad: true,
        ..proof.clone()
    };
    let of_record = || async {
        let read = "SELECT record_bad, chain_bad FROM backup_proof WHERE partition = '202610'";
        let r = pg.query_one(read, &[]).await.unwrap();
        (r.get::<_, bool>(0), r.get::<_, bool>(1))
    };
    let named = async |table: &str, partition: &str| {
        backup_proof::end_marks(pg, (&[table], &[partition]))
            .await
            .unwrap();
        of_record().await
    };
    backup_proof::put(pg, &bad).await.unwrap();
    assert_eq!(of_record().await, (true, false));
    assert_eq!(named("events", "202610").await, (true, false));
    assert_eq!(named("sightings", "202610").await, (false, false));
    backup_proof::put(pg, &bad).await.unwrap();
    let elsewhere = Proof {
        record_bad: false,
        ..bad
    };
    backup_proof::put(pg, &elsewhere).await.unwrap();
    assert_eq!(of_record().await, (false, true));
    pg.batch_execute("DELETE FROM backup_proof WHERE partition = '202610'")
        .await
        .unwrap();

    // The newest backup with a passed proof stays through a proof of an older backup and through a failed one of another
    // piece; a failed proof of the piece that passed, on whatever backup, leaves none.
    let (ok, fail) = (backup_proof::Outcome::Ok, backup_proof::Outcome::Fail);
    for ((backup, of_an_older), piece, result, want) in [
        (("b1", false), "p1", fail, None),
        (("b2", false), "p2", ok, Some("b2")),
        (("b1", true), "p1", ok, Some("b2")),
        (("b3", false), "p3", fail, Some("b2")),
        (("b3", false), "p3", fail, Some("b2")),
        (("b2", true), "p2", fail, None),
        (("b4", false), "p4", ok, Some("b4")),
        (("b5", false), "p4", fail, None),
        // Its clock was behind: the order is the one that the caller knows, never that of the ids.
        (("b6", false), "p6", ok, Some("b6")),
        (("a7", false), "p7", ok, Some("a7")),
    ] {
        let next = Proof {
            partition: s("202501"),
            backup: s(backup),
            piece: s(piece),
            of_an_older,
            result,
            ..proof.clone()
        };
        backup_proof::put(pg, &next).await.unwrap();
        let read = "SELECT ok_backup FROM backup_proof WHERE partition = '202501'";
        let row = pg.query_one(read, &[]).await.unwrap();
        assert_eq!(row.get::<_, Option<&str>>(0), want, "{backup} {piece}");
    }

    // Hostile: a partition id of 10,000 bytes that do not compress is past the largest key that the index takes.
    let before = dump(pg, "backup_proof").await;
    let mut x: u32 = 1;
    let long: String = (0..10_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            char::from(b'a' + u8::try_from(x % 26).unwrap())
        })
        .collect();
    let huge = Proof {
        partition: long,
        ..proof.clone()
    };
    assert_eq!(
        sqlstate(&backup_proof::put(pg, &huge).await),
        Some(s("54000"))
    );
    assert_eq!(dump(pg, "backup_proof").await, before);

    // part_snapshot
    let part = |partition: &str, min: i64| Part {
        tbl: s("events"),
        partition: s(partition),
        min_block: min,
        max_block: min + 9,
        rows: 100,
    };
    let first = [part("202611", 1), part("202612", 1), part("202612", 11)];
    assert_eq!(
        part_snapshot::replace(pg, t(DAY_START), &first)
            .await
            .unwrap(),
        3
    );
    // The next day: one part kept its key, the others merged into one new range.
    let next = [part("202612", 1), part("202612", 21)];
    assert_eq!(
        part_snapshot::replace(pg, t(DAY_START + 86_400), &next)
            .await
            .unwrap(),
        2
    );
    let snapshot = [
        "(events,202612,1,10,100,\"2026-12-10 00:00:00+00\")",
        "(events,202612,21,30,100,\"2026-12-10 00:00:00+00\")",
    ];
    assert_eq!(dump(pg, "part_snapshot").await, snapshot);
    let twice = [part("202612", 31), part("202612", 31)];
    assert_eq!(
        sqlstate(&part_snapshot::replace(pg, t(DAY_START + 2 * 86_400), &twice).await),
        Some(s("23505"))
    );
    assert_eq!(dump(pg, "part_snapshot").await, snapshot);
    assert_eq!(
        part_snapshot::replace(pg, t(DAY_START + 2 * 86_400), &[])
            .await
            .unwrap(),
        0
    );
    assert_eq!(dump(pg, "part_snapshot").await, Vec::<String>::new());
}

/// The rows of one tick of maintain: `DiskLow`, `InsertRejected` and `heartbeat`, each with `value` as the tick's mark.
fn tick(mark: &str, at: u64) -> Vec<Alert> {
    ["DiskLow", "InsertRejected", "heartbeat"]
        .map(|alert| Alert {
            alert: alert.to_owned(),
            severity: Severity::Warn,
            state: alert_state::State::Firing,
            since: Some(t(at)),
            value: Some(mark.to_owned()),
            resolved_at: None,
            notified_at: Some(t(at + 1)),
            notify_error: None,
            reading: i64::try_from(at).ok(),
        })
        .to_vec()
}

/// The `value` of each `alert_state` row by rule name, read with SQL.
async fn alert_values(pg: &tokio_postgres::Client) -> Vec<(String, Option<String>)> {
    pg.query(
        "SELECT alert, value FROM alert_state ORDER BY alert COLLATE \"C\"",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

// Property: `Coordination::put_alerts` writes the rows of one tick in one transaction and `Coordination::alerts`
// reads every row: a read while a tick is half written sees every row of the tick before, none of the new one, and a
// read after its commit sees every row of the new one; each row comes back whole. Race: the new tick is held at its
// last row by a session that locks that row, so its first rows are written and not committed when the read runs. An
// empty tick writes nothing; a row that no rule can write (a severity outside the check, planted past it) fails the
// read, never gives a row without it. Source of truth: the rows written here, read with SQL, and the lock that the
// test holds.
#[tokio::test]
async fn alert_rows_of_one_tick() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let writer = Coordination::connect(&db.postgres_url()).await.unwrap();
    let reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(reader.alerts().await.unwrap(), []);

    let one = tick("1", DAY_START);
    writer.put_alerts(&one).await.unwrap();
    let mut by_name = one.clone();
    by_name.sort_by(|a, b| a.alert.cmp(&b.alert));
    assert_eq!(reader.alerts().await.unwrap(), by_name);
    writer.put_alerts(&[]).await.unwrap();
    assert_eq!(reader.alerts().await.unwrap(), by_name);

    let two = tick("2", DAY_START + 10);
    let last = &two.last().unwrap().alert;
    pg.batch_execute("BEGIN").await.unwrap();
    pg.query(
        "SELECT 1 FROM alert_state WHERE alert = $1 FOR UPDATE",
        &[last],
    )
    .await
    .unwrap();
    {
        let mut call = pin!(writer.put_alerts(&two));
        until_blocked(pg, &mut call).await;
        assert_eq!(reader.alerts().await.unwrap(), by_name, "half a tick");
        pg.batch_execute("COMMIT").await.unwrap();
        call.await.unwrap();
    }
    let mut by_name = two.clone();
    by_name.sort_by(|a, b| a.alert.cmp(&b.alert));
    assert_eq!(reader.alerts().await.unwrap(), by_name);
    assert_eq!(
        alert_values(pg).await,
        [
            ("DiskLow".to_owned(), Some("2".to_owned())),
            ("InsertRejected".to_owned(), Some("2".to_owned())),
            ("heartbeat".to_owned(), Some("2".to_owned())),
        ]
    );

    pg.batch_execute(
        "ALTER TABLE alert_state DROP CONSTRAINT alert_state_severity_check; \
         UPDATE alert_state SET severity = 'info' WHERE alert = 'DiskLow'",
    )
    .await
    .unwrap();
    let read = reader.alerts().await;
    assert!(
        matches!(&read, Err(Error::Postgres { at, .. }) if at == "read the alert state"),
        "{read:?}"
    );
}

// Property: an import run gets an id that fits `sightings.src`: two sessions at once get two ids, a transaction that
// rolls back gives its id to nobody, the 65,535th id is the last, and the next `nextval` fails, now and at the next
// try, and never starts again at 1. Source of truth: docs/spec/data.md#small-record ("an installation has at most
// 65,535 import runs", "never reused") and u16::MAX.
#[tokio::test]
async fn import_id_bounds() {
    let db = TempDb::postgres_only().await;
    let next = |pg| async move {
        let row = tokio_postgres::Client::query_one(pg, "SELECT nextval('import_id')", &[]).await?;
        Ok::<i64, tokio_postgres::Error>(row.get(0))
    };
    let (other, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let (a, b) = tokio::join!(next(db.postgres()), next(&other));
    let mut both = [a.unwrap(), b.unwrap()];
    both.sort_unstable();
    assert_eq!(both, [1, 2]);

    other.batch_execute("BEGIN").await.unwrap();
    assert_eq!(next(&other).await.unwrap(), 3);
    other.batch_execute("ROLLBACK").await.unwrap();

    let last: i64 = db
        .postgres()
        .query_one(
            "SELECT max(nextval('import_id')) FROM generate_series(4, 65535)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(last, i64::from(u16::MAX));
    for pg in [db.postgres(), &other] {
        let e = next(pg).await.unwrap_err();
        assert_eq!(
            e.code(),
            Some(&tokio_postgres::error::SqlState::SEQUENCE_GENERATOR_LIMIT_EXCEEDED),
            "{e}"
        );
    }
}

// Property: a level raise marks facet_day and cited_day beside facet_month: all are words of `level_raise.tbl` and names of migrated
// tables, and their rows of one kind read back with the kind and the state. Source of truth: the table of
// docs/spec/statistics.md#level-raise and the catalog of the engine.
#[tokio::test]
async fn level_raise_facet_day() {
    marks_read_back([
        (level_raise::Table::CitedDay, "cited_day", 9735),
        (level_raise::Table::FacetDay, "facet_day", 1),
        (level_raise::Table::FacetDay, "facet_day", 65_535),
        (level_raise::Table::FacetMonth, "facet_month", 1),
    ])
    .await;
}
