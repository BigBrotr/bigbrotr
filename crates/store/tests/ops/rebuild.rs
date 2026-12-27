//! `rebuild <locator>` (docs/spec/statistics.md#rebuild, "Locators"; docs/spec/cli.md#rebuild): each locator
//! equals a build from `events` written here, while the writer commits epochs, after a kill of the role, after a stop of
//! ClickHouse and a refusal of the engine in the middle, under the go-ahead of the governor, and as the SQL users with
//! their grants. The record is planted through the writer and with SQL written here.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::Store;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::governor::{Bulk, Disk, Turns};
use bigbrotr_store::ops::prune::{Month, Poorer};
use bigbrotr_store::ops::rebuild::{self, Lacking, MonthDone, Rebuild, RebuildDoc, Step};
use bigbrotr_store::ops::{Hooks, LOCATORS, REBUILT};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::{self, TempDb};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::compact::ROOM;
use super::doctor::within;
use super::governor::{Held, with_go_ahead};
use super::repair::clear_marks;
use super::{copy, relays};

const DAY_MS: i64 = 86_400_000;

/// Noon of the insert day `ins`: the seal of an epoch whose rows get that day.
pub(crate) fn noon(ins: i32) -> i64 {
    i64::from(ins) * DAY_MS + DAY_MS / 2
}

/// The first second of the month `YYYY-MM`.
fn month_start(text: &str) -> u64 {
    Month::parse(text).unwrap().start_s()
}

/// Commits `events` through the writer of collect in epoch `number`, sealed at noon of `ins`, so their rows get that
/// insert day; the chain writes their locator rows too.
pub(crate) async fn commit(db: &TempDb, number: u64, events: &[Event], ins: i32) {
    let relay = relays(db, 1).await[0];
    let mut epoch = testkit::epoch(number);
    for e in events {
        epoch.push(copy(e, relay, noon(ins) - 1_000), Seen::New);
    }
    testkit::seal(&mut epoch, noon(ins), noon(ins) - 300_000);
    db.writer().await.commit(&epoch).await.unwrap();
}

/// Body rows written with SQL, as no relay sends them: the edges of `tags` (a tag of one element, a name of more than
/// one letter, a digit, an upper-case letter, a letter of two bytes, an empty value), a `meta` row, which keeps `d` and
/// `expiration`, one row in each overflow partition (before 2020 and from 2040), and two rows of restricted kinds, on
/// the insert day `ins`.
async fn edge_rows(db: &TempDb, ins: i32) {
    let tags = "[['e'], ['p', 'x'], ['client', 'y'], ['1', 'z'], ['T', 'w'], ['é', 'v'], ['p', ''], ['t', 'u', 'hint']]";
    for (byte, kind, created_at, tags, level) in [
        (0xe1_u8, 1_u16, month_start("2024-12") + 50, tags, "full"),
        (
            0xe2,
            30_007,
            month_start("2024-12") + 60,
            "[['d', 'k'], ['expiration', '9']]",
            "meta",
        ),
        (0xe3, 1, 1_500_000_000, "[['p', 'old']]", "full"),
        (0xe4, 1, 2_300_000_000, "[['p', 'new']]", "lean"),
        (
            0xe5,
            4,
            month_start("2024-12") + 70,
            "[['p', 'party']]",
            "lean",
        ),
        (0xe6, 1059, 1_500_000_001, "[['p', 'party']]", "full"),
    ] {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT ?, unhex(repeat(?, 32)), ?, unhex(repeat(?, 32)), unhex(repeat('00', 64)), {tags}, '', 0, ?, ?"
            ))
            .bind(kind)
            .bind(format!("{:02x}", byte ^ 0xff))
            .bind(created_at)
            .bind(format!("{byte:02x}"))
            .bind(level)
            .bind(ins)
            .execute()
            .await
            .unwrap();
    }
}

/// A record of three months and both overflow partitions, written by the writer and with SQL: 6 events in each of
/// 2024-11, 2024-12 and 2025-01, on the insert days 20796 and 20797, and the edge rows.
pub(crate) async fn record(db: &TempDb) {
    let mut number = 1;
    for m in ["2024-11", "2024-12", "2025-01"] {
        let events = synthetic_at(6, month_start(m) + 100);
        commit(db, number, &events[..3], 20_796).await;
        commit(db, number + 1, &events[3..], 20_797).await;
        number += 2;
    }
    edge_rows(db, 20_797).await;
}

/// The rows that `tbl` must hold for the rows of `events` that `filter` keeps, each as text, built here from
/// docs/spec/data.md#locators: the prefixes of the id and the pubkey, for `tags` each tag of at least two elements
/// whose name is one letter a to z or A to Z, and for `by_arrival` the last epoch of
/// `batch` with the insert day of the event, or the last one of all.
pub(crate) async fn expected(db: &TempDb, tbl: Locator, filter: &str) -> BTreeSet<String> {
    let sql = match tbl {
        Locator::IdIndex => format!(
            "SELECT DISTINCT concat(hex(left(id, 8)), '/', toString(created_at), '/', toString(kind), '/', \
             hex(left(pubkey, 4))) FROM events WHERE {filter}"
        ),
        Locator::Tags => format!(
            "SELECT DISTINCT concat(t[1], '/', t[2], '/', toString(created_at), '/', toString(kind), '/', \
             hex(left(pubkey, 4)), '/', hex(left(id, 4))) FROM events \
             ARRAY JOIN arrayFilter(t -> length(t) > 1 AND length(t[1]) = 1 \
               AND ((t[1] >= 'a' AND t[1] <= 'z') OR (t[1] >= 'A' AND t[1] <= 'Z')), tags) AS t WHERE {filter}"
        ),
        Locator::ByTime => format!(
            "SELECT DISTINCT concat(toString(kind), '/', toString(created_at), '/', hex(left(id, 8)), '/', \
             hex(left(pubkey, 4))) FROM events WHERE {filter}"
        ),
        Locator::ByAuthor => format!(
            "SELECT DISTINCT concat(hex(left(pubkey, 8)), '/', toString(created_at), '/', toString(kind), '/', \
             hex(left(id, 8))) FROM events WHERE {filter}"
        ),
        Locator::ByArrival => return arrivals(db, filter).await,
    };
    db.clickhouse()
        .query(&sql)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// `expected` of `by_arrival`: the epochs are read here in PostgreSQL, and each row of `events` gets its own.
async fn arrivals(db: &TempDb, filter: &str) -> BTreeSet<String> {
    let last: BTreeMap<i32, i64> = db
        .postgres()
        .query(
            "SELECT DISTINCT ON (ins) ins, epoch FROM batch ORDER BY ins, epoch DESC",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let highest = last.values().max().copied().unwrap_or(1);
    db.clickhouse()
        .query(&format!(
            "SELECT toInt32(ins), concat(hex(left(id, 8)), '/', toString(kind), '/', toString(created_at), '/', \
             hex(left(pubkey, 4))) FROM events WHERE {filter}"
        ))
        .fetch_all::<(i32, String)>()
        .await
        .unwrap()
        .into_iter()
        .map(|(ins, rest)| format!("{}/{rest}", last.get(&ins).unwrap_or(&highest)))
        .collect()
}

/// The rows of `tbl`, each as text in the form of `expected`, each key once.
pub(crate) async fn actual(db: &TempDb, tbl: Locator) -> BTreeSet<String> {
    let row = match tbl {
        Locator::IdIndex => {
            "concat(hex(id8), '/', toString(created_at), '/', toString(kind), '/', hex(pk4))"
        }
        Locator::Tags => {
            "concat(toString(name), '/', value, '/', toString(created_at), '/', toString(kind), '/', hex(pk4), '/', \
             hex(id4))"
        }
        Locator::ByTime => {
            "concat(toString(kind), '/', toString(created_at), '/', hex(id8), '/', hex(pk4))"
        }
        Locator::ByAuthor => {
            "concat(hex(pk8), '/', toString(created_at), '/', toString(kind), '/', hex(id8))"
        }
        Locator::ByArrival => {
            "concat(toString(epoch), '/', hex(id8), '/', toString(kind), '/', toString(created_at), '/', hex(pk4))"
        }
    };
    db.clickhouse()
        .query(&format!("SELECT DISTINCT {row} FROM {}", tbl.as_str()))
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// Takes rows out of `tbl` and adds a row that no event has, so a rebuild has rows to add and a row to remove.
async fn damage(db: &TempDb, tbl: Locator) {
    let name = tbl.as_str();
    for sql in [
        format!(
            "ALTER TABLE {name} DELETE WHERE cityHash64(created_at, kind) % 2 = 0 SETTINGS mutations_sync = 2"
        ),
        format!(
            "INSERT INTO {name} SELECT * REPLACE (created_at + 7 AS created_at) FROM {name} LIMIT 1"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// `state` of the `derived` row of `tbl` in PostgreSQL, and of its copy in `derived_state`; `None` with no row.
pub(crate) async fn states(db: &TempDb, tbl: Locator) -> (Option<String>, Option<String>) {
    let pg = db
        .postgres()
        .query_opt("SELECT state FROM derived WHERE tbl = $1", &[&tbl.as_str()])
        .await
        .unwrap()
        .map(|r| r.get(0));
    let ch = db
        .clickhouse()
        .query("SELECT toString(state) FROM derived_state FINAL WHERE tbl = ?")
        .bind(tbl.as_str())
        .fetch_optional::<String>()
        .await
        .unwrap();
    (pg, ch)
}

/// The states of the `job` rows `rebuild:<tbl>`, by id.
async fn jobs(db: &TempDb, tbl: Locator) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT state FROM job WHERE name = $1 ORDER BY id",
            &[&format!("rebuild:{}", tbl.as_str())],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// Waits until no session holds the job lock `rebuild:<tbl>`: a run that stopped drops its session, and the server
/// frees the lock when that backend ends.
pub(crate) async fn lock_free(db: &TempDb, tbl: Locator) {
    let name = format!("rebuild:{}", tbl.as_str());
    within("the rebuild lock is free", async {
        loop {
            let held: bool = db
                .postgres()
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted \
                       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                       AND ((classid::bigint << 32) | objid::bigint) = hashtext($1)::bigint)",
                    &[&name],
                )
                .await
                .unwrap()
                .get(0);
            if !held {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// `states` of a locator whose two rows say `s`.
pub(crate) fn ok(s: &str) -> (Option<String>, Option<String>) {
    (Some(s.to_owned()), Some(s.to_owned()))
}

/// The rebuild of `tbl` on `store` with `hooks`; its progress lines are the months it read.
async fn rebuild_on(store: &Store, tbl: Locator, hooks: Hooks<'_, Step>) -> Rebuild {
    let mut lines = Vec::new();
    // Boxed: a run that awaits another run in its hook is a future too large for the stack of a test.
    let done = Box::pin(rebuild::run_with(
        store,
        tbl,
        ROOM,
        &mut |m| lines.push(m.month.clone()),
        hooks,
    ))
    .await
    .unwrap();
    if let Rebuild::Done(doc) = &done {
        let months: Vec<String> = doc.months.iter().map(|m| m.month.clone()).collect();
        assert_eq!(lines, months);
    }
    done
}

fn months(done: &Rebuild) -> Vec<String> {
    match done {
        Rebuild::Done(RebuildDoc { months, .. }) => {
            months.iter().map(|m| m.month.clone()).collect()
        }
        Rebuild::Busy | Rebuild::HistoryGuard => panic!("{done:?}"),
    }
}

/// The months of `record`, in the order of a rebuild.
fn all_months() -> Vec<String> {
    ["before 2020", "2024-11", "2024-12", "2025-01", "from 2040"]
        .map(str::to_owned)
        .to_vec()
}

// Property: `rebuild` of each locator, run while the writer commits an epoch between two months (bodies in a
// month already read, in a month not yet read, and in a month that did not exist at the start), leaves the locator
// equal to a build from all of `events`: the rows taken out come back, the row that no event has is gone, every tag
// edge is as NIP-01 says, a `meta` row has its `d` alone, and the rows of the restricted kinds, and they alone, are the
// partition 1 of `tags` and `by_author`. `state` is `rebuilding` during the run and `ok` after it, in
// PostgreSQL and in `derived_state`, and the job row is `done`. A record table is refused. Source of truth: the build
// from `events` by the SQL of this file (`expected`), written from docs/spec/data.md#locators, and
// docs/spec/statistics.md#rebuild, "Locators".
#[tokio::test]
async fn locator_equals_events() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    for (i, tbl) in LOCATORS.into_iter().enumerate() {
        damage(&db, tbl).await;
        assert_ne!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
        let n = u64::try_from(i).unwrap();
        let writer = async {
            assert_eq!(states(&db, tbl).await, ok("rebuilding"));
            let mut events = synthetic_at(1, month_start("2024-11") + 500 + n);
            events.extend(synthetic_at(1, month_start("2025-01") + 500 + n));
            events.extend(synthetic_at(1, month_start("2025-03") + 500 + n));
            commit(&db, 100 + n, &events, 20_798).await;
        };
        let done = with_go_ahead(
            &db,
            &collect,
            rebuild_on(db.store(), tbl, Hooks::awaiting(Step::Month(2), writer)),
        )
        .await;
        // The epoch of the first run made the month 2025-03, which the later runs read.
        let mut want = all_months();
        if i > 0 {
            want.insert(4, "2025-03".to_owned());
        }
        assert_eq!(months(&done), want, "{tbl:?}");
        assert_eq!(
            actual(&db, tbl).await,
            expected(&db, tbl, "1").await,
            "{tbl:?}"
        );
        assert_eq!(states(&db, tbl).await, ok("ok"), "{tbl:?}");
        assert_eq!(jobs(&db, tbl).await, ["done"], "{tbl:?}");
    }
    // The edges: the tags of the edge row are p/x, T/w and p/'' and t/u; of the meta row d/k.
    let tags = actual(&db, Locator::Tags).await;
    let edge: Vec<&String> = tags
        .iter()
        .filter(|t| t.ends_with("/1/1E1E1E1E/E1E1E1E1"))
        .collect();
    assert_eq!(edge.len(), 4, "{edge:?}");
    let meta: Vec<&String> = tags
        .iter()
        .filter(|t| t.contains("/30007/1D1D1D1D/"))
        .collect();
    assert_eq!(meta.len(), 1, "{meta:?}");
    assert!(meta[0].starts_with("d/k/"), "{meta:?}");
    for tbl in [Locator::IdIndex, Locator::Tags, Locator::ByAuthor] {
        let sql = format!(
            "SELECT DISTINCT concat(_partition_id, ' ', toString(kind IN (4, 78, 1059, 30078))) AS p FROM {} ORDER BY p",
            tbl.as_str()
        );
        let of = db.clickhouse().query(&sql).fetch_all::<String>().await;
        assert_eq!(of.unwrap(), ["0 0", "1 1"], "{tbl:?}");
    }
}

// rebuild::tags_reads_winner. Property: after `--marked --to meta` a rebuild of `tags` leaves of a lowered event the
// row of its
// `d` alone, and none of an event of a kind that is not addressable, although the old rows are still in `events`; the
// rows of every other event stay. Source of truth: docs/spec/data.md#marked-gone and #levels, and the events written
// here.
#[tokio::test]
async fn tags_reads_winner() {
    let db = TempDb::new().await;
    let event = |n: u64, kind: u16| {
        let tags = [["d", "name"], ["t", "topic"], ["p", "aa"]];
        let tags = tags.map(|t| t.map(str::to_owned).to_vec()).to_vec();
        let key = &bigbrotr_replay::fixtures::keys()[0];
        let at = month_start("2024-12") + n;
        bigbrotr_replay::fixtures::signed(key, at, bigbrotr_core::Kind(kind), tags, String::new())
    };
    let events = [event(1, 30_023), event(2, 1), event(3, 30_023), event(4, 1)];
    commit(&db, 1, &events, 20_796).await;
    let merges = "SYSTEM STOP MERGES events";
    db.clickhouse().query(merges).execute().await.unwrap();
    db.lower_to(&[events[0].id, events[1].id], Poorer::Meta)
        .await;
    let rows = async || -> Vec<(u16, u64, String)> {
        let sql = "SELECT kind, created_at, arrayStringConcat(arraySort(groupUniqArray(toString(name))), '') FROM tags \
                   GROUP BY kind, created_at ORDER BY created_at";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let of = |e: &Event, names: &str| (e.kind.0, e.created_at, names.to_owned());
    assert_eq!(rows().await, events.each_ref().map(|e| of(e, "dpt")));
    rebuild_on(db.store(), Locator::Tags, Hooks::default()).await;
    let want = [
        of(&events[0], "d"),
        of(&events[2], "dpt"),
        of(&events[3], "dpt"),
    ];
    assert_eq!(rows().await, want);
}

// Property: a whole rebuild of a locator closes the marks of that locator, and of no other, before it reads `events`:
// it gives the rows of every day. A skip of the chain while the rebuild runs marks its day again, also a day marked
// before the rebuild: that mark stays open after it, as the rows of the skipped insert can be in a month that was read
// before them. Source of truth: docs/spec/data.md#locators ("Written in the chain"), docs/spec/statistics.md#rebuild,
// the marks written here with the function of the chain.
#[tokio::test]
async fn whole_rebuild_closes_its_marks() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    // The writer marks a day of its own when a loaded engine takes more than the deadline of a locator insert.
    clear_marks(&db).await;
    let mark = async |tbl: Locator, ins: i32| {
        marked_day::mark(db.postgres(), tbl, ins, std::time::SystemTime::now())
            .await
            .unwrap()
    };
    let marks = async || -> Vec<(Locator, i32)> {
        let marks = marked_day::list(db.postgres()).await.unwrap();
        marks.into_iter().map(|m| (m.tbl, m.ins)).collect()
    };
    for (tbl, ins) in [
        (Locator::IdIndex, 20_796),
        (Locator::IdIndex, 20_797),
        (Locator::Tags, 20_797),
    ] {
        assert!(mark(tbl, ins).await);
    }
    let skip = async {
        assert_eq!(marks().await, [(Locator::Tags, 20_797)]);
        assert!(mark(Locator::IdIndex, 20_797).await);
    };
    let run = rebuild_on(
        db.store(),
        Locator::IdIndex,
        Hooks::awaiting(Step::Month(2), skip),
    );
    with_go_ahead(&db, &collect, run).await;
    assert_eq!(states(&db, Locator::IdIndex).await, ok("ok"));
    assert_eq!(
        marks().await,
        [(Locator::IdIndex, 20_797), (Locator::Tags, 20_797)]
    );
}

// Property: what the locators lack is each locator whose `state` is not `ok` and each one whose newest job row
// `rebuild:<locator>` is `queued` or `running`, in the order of `REBUILT`, and whether a day of another locator is
// marked; a row that ended, the state `ok`, and the rows of another table or job count for nothing. Source of truth:
// docs/spec/code.md#maintain-jobs (the jobs `locators` and `marked_days`), the rows written here.
#[tokio::test]
async fn lacking_names_each_open_locator() {
    let db = TempDb::new().await;
    let lacking = async || rebuild::lacking(db.store()).await.unwrap();
    let write = async |sql: &str| db.postgres().batch_execute(sql).await.unwrap();
    write(
        "INSERT INTO job (name, state) VALUES ('rebuild:tags', 'queued'), ('backup', 'queued'), \
           ('rebuild:relay_day', 'queued'), ('rebuild:id_index', 'running'); \
         UPDATE job SET state = 'done' WHERE name IN ('rebuild:tags', 'rebuild:id_index'); \
         INSERT INTO derived (tbl, done_ins, epoch, canon, rolled, state, updated) \
           VALUES ('id_index', 0, 1, 0, 0, 'ok', now()), ('relay_day', 0, 1, 0, 0, 'rebuilding', now())",
    )
    .await;
    assert_eq!(lacking().await, Lacking::default());
    marked_day::mark(
        db.postgres(),
        Locator::ByTime,
        20_797,
        std::time::SystemTime::now(),
    )
    .await
    .unwrap();
    let whole = Vec::new();
    assert_eq!(lacking().await, Lacking { whole, days: true });
    write("INSERT INTO job (name, state) VALUES ('rebuild:by_time', 'queued')").await;
    let whole = vec![Locator::ByTime];
    assert_eq!(lacking().await, Lacking { whole, days: false });
    write(
        "INSERT INTO job (name, state) VALUES ('rebuild:tags', 'running'), ('rebuild:id_index', 'queued'); \
         INSERT INTO derived (tbl, done_ins, epoch, canon, rolled, state, updated) \
           VALUES ('by_author', 0, 1, 0, 0, 'failed', now()), ('by_time', 0, 1, 0, 0, 'rebuilding', now()), \
             ('by_arrival', 0, 1, 0, 0, 'rebuilding', now())",
    )
    .await;
    assert_eq!(lacking().await.whole, REBUILT);
}

// Property: a rebuild killed between two months leaves `state` `rebuilding` (a miss answers "index incomplete") and its
// job row `running`; while it held the lock, a second rebuild of the same table was `Busy` and changed nothing. The next
// run takes the job row over, starts again from step 1 and leaves the table equal to the build from `events`, one job
// row `done`. Source of truth: docs/spec/statistics.md#rebuild ("A rebuild that stops is started again from step 1"),
// docs/spec/data.md#postgresql ("Job lock": a second runner exits; a running row whose lock nobody holds is taken
// over), and `expected`.
#[tokio::test]
async fn rebuild_restarts_after_a_kill() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let tbl = Locator::ByAuthor;
    let busy = AtomicBool::new(false);
    let second = async {
        let before = actual(&db, tbl).await;
        assert_eq!(
            rebuild_on(db.store(), tbl, Hooks::default()).await,
            Rebuild::Busy
        );
        assert_eq!(actual(&db, tbl).await, before);
        assert_eq!(jobs(&db, tbl).await, ["running"]);
        busy.store(true, Ordering::SeqCst);
    };
    let killed = with_go_ahead(&db, &collect, async {
        let busy = rebuild_on(db.store(), tbl, Hooks::awaiting(Step::Month(1), second));
        assert_eq!(months(&busy.await), all_months());
        rebuild_on(db.store(), tbl, Hooks::killed(Step::Month(1))).await
    })
    .await;
    assert!(
        busy.load(Ordering::SeqCst),
        "the second run ran beside the first"
    );
    assert_eq!(months(&killed), ["before 2020"]);
    assert_eq!(states(&db, tbl).await, ok("rebuilding"));
    assert_eq!(jobs(&db, tbl).await, ["done", "running"]);
    assert_ne!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
    lock_free(&db, tbl).await;
    let done = with_go_ahead(&db, &collect, rebuild_on(db.store(), tbl, Hooks::default())).await;
    assert_eq!(months(&done), all_months());
    assert_eq!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
    assert_eq!(states(&db, tbl).await, ok("ok"));
    assert_eq!(jobs(&db, tbl).await, ["done", "done"]);
}

// Property: a locator and the job row of its rebuild end together, so a run that stops at its end leaves none that is
// whole and is made again: when the row cannot end, the locator is not `ok`, and the next run ends both. Source of truth:
// the two rows of PostgreSQL.
#[tokio::test]
async fn a_locator_ends_with_its_row() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let tbl = Locator::ByAuthor;
    let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
                    $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
                  CREATE TRIGGER refuse BEFORE UPDATE ON job FOR EACH ROW \
                    WHEN (NEW.state = 'done') EXECUTE FUNCTION refuse()";
    db.postgres().batch_execute(refuse).await.unwrap();
    let mut quiet = |_: &MonthDone| {};
    let run = rebuild::run(db.store(), tbl, ROOM, &mut quiet);
    let error = with_go_ahead(&db, &collect, run).await.unwrap_err();
    assert!(format!("{error:?}").contains("refused"), "{error:?}");
    assert_eq!(states(&db, tbl).await.0.as_deref(), Some("rebuilding"));
    assert_eq!(jobs(&db, tbl).await, ["running"]);

    let allow = "DROP TRIGGER refuse ON job";
    db.postgres().batch_execute(allow).await.unwrap();
    lock_free(&db, tbl).await;
    let done = with_go_ahead(&db, &collect, rebuild_on(db.store(), tbl, Hooks::default())).await;
    assert_eq!(months(&done), all_months());
    assert_eq!(states(&db, tbl).await, ok("ok"));
    assert_eq!(jobs(&db, tbl).await, ["done"]);
}

/// Acknowledges the epoch `number` of `writer` with the insert day `ins`, as a writer does.
async fn acknowledge(db: &TempDb, number: i64, writer: &str, ins: i32) {
    db.postgres()
        .batch_execute(&format!(
            "BEGIN; INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
               VALUES ({number}, '{writer}', now(), {ins}, 1, 1); \
             DELETE FROM open_epoch WHERE epoch = {number}; COMMIT"
        ))
        .await
        .unwrap();
}

/// The body rows of `events`, written with SQL on the insert day `ins`, and no other row.
async fn bodies(db: &TempDb, events: &[Event], ins: i32) {
    for e in events {
        db.clickhouse()
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT ?, unhex(?), ?, unhex(?), unhex(repeat('00', 64)), [], '', 0, 'full', ?",
            )
            .bind(e.kind.0)
            .bind(hex::encode(e.pubkey.0))
            .bind(e.created_at)
            .bind(hex::encode(e.id.0))
            .bind(ins)
            .execute()
            .await
            .unwrap();
    }
}

// Property: after 3 insert days, two of them with two epochs of collect and one of these with a later epoch of an import,
// an emptied `by_arrival` comes back with one row per body: the number is the last acknowledged one of the insert day of
// the body, of any writer, and the last one of all for a day that holds only bodies of a cut epoch. Each month gives one
// progress line, `state` ends `ok` and the job row `done`, and a second runner beside it is `Busy` and changes nothing.
// With no acknowledged epoch at all the rebuild ends too. Source of truth: docs/spec/data.md#locators (`by_arrival`: "it
// keys each row with the last epoch of its insert day"), the numbers written here, `events`.
#[tokio::test]
async fn by_arrival_rebuild_epochs() {
    let db = TempDb::new().await;
    let tbl = Locator::ByArrival;
    let collect = db.store().collect_lock().await.unwrap();
    let cut = synthetic_at(2, month_start("2024-12") + 900);
    bodies(&db, &cut, 20_799).await;
    let run = with_go_ahead(&db, &collect, rebuild_on(db.store(), tbl, Hooks::default())).await;
    assert_eq!(months(&run), ["2024-12"]);

    record(&db).await;
    commit(
        &db,
        7,
        &synthetic_at(2, month_start("2025-01") + 900),
        20_798,
    )
    .await;
    acknowledge(&db, 9, "import:4", 20_796).await;
    let mut want = BTreeSet::new();
    for (ins, epoch) in [(20_796, 9), (20_797, 6), (20_798, 7), (20_799, 9)] {
        let ids: Vec<String> = db
            .clickhouse()
            .query("SELECT DISTINCT hex(left(id, 8)) FROM events WHERE ins = ?")
            .bind(ins)
            .fetch_all()
            .await
            .unwrap();
        assert!(!ids.is_empty(), "{ins}");
        want.extend(ids.into_iter().map(|id| format!("{epoch}/{id}/")));
    }
    db.clickhouse()
        .query("TRUNCATE TABLE by_arrival")
        .execute()
        .await
        .unwrap();
    let busy = AtomicBool::new(false);
    let second = async {
        let before = actual(&db, tbl).await;
        let ran = rebuild_on(db.store(), tbl, Hooks::default()).await;
        assert_eq!(ran, Rebuild::Busy);
        assert_eq!(actual(&db, tbl).await, before);
        assert_eq!(jobs(&db, tbl).await, ["done", "running"]);
        busy.store(true, Ordering::SeqCst);
    };
    let run = rebuild_on(db.store(), tbl, Hooks::awaiting(Step::Month(1), second));
    let done = with_go_ahead(&db, &collect, run).await;
    assert!(busy.load(Ordering::SeqCst));
    assert_eq!(months(&done), all_months());
    let rows = actual(&db, tbl).await;
    let keys: BTreeSet<String> = rows
        .iter()
        .map(|r| r.splitn(3, '/').take(2).map(|p| format!("{p}/")).collect())
        .collect();
    assert_eq!(keys, want);
    assert_eq!(rows, expected(&db, tbl, "1").await);
    assert_eq!(states(&db, tbl).await, ok("ok"));
    assert_eq!(jobs(&db, tbl).await, ["done", "done"]);
}

// rebuild::arrivals_keep_a_window. Property: the weeks of `by_arrival` that ended before the window go, each other row
// and all of `events` stay, a second run removes nothing, the newest week with rows stays at any age, and a rebuild
// brings no removed day back. Source of truth: docs/spec/data.md#arrival-window, and the rows that SQL gives before and
// after.
#[tokio::test]
async fn arrivals_keep_a_window() {
    // The first day of a week of epoch numbers: 7 × 2,971.
    const FIRST: i32 = 20_797;
    let db = TempDb::new().await;
    let tbl = Locator::ByArrival;
    let collect = db.store().collect_lock().await.unwrap();
    let day = |ins: i32| UNIX_EPOCH + Duration::from_secs(u64::try_from(ins).unwrap() * 86_400);
    let trim = async |today: i32| {
        rebuild::trim_arrivals(db.store(), 7, day(today))
            .await
            .unwrap()
    };
    assert_eq!(trim(FIRST).await, 0, "an empty table");
    for (n, ins) in [FIRST - 8, FIRST - 1, FIRST, FIRST + 7]
        .into_iter()
        .enumerate()
    {
        let at = month_start("2025-01") + 100 * u64::try_from(n).unwrap();
        commit(
            &db,
            u64::try_from(noon(ins)).unwrap(),
            &synthetic_at(3, at),
            ins,
        )
        .await;
    }
    let bodies = "SELECT count(), toString(groupBitXor(cityHash64(*))) FROM events FINAL";
    let bodies =
        async || -> (u64, String) { db.clickhouse().query(bodies).fetch_one().await.unwrap() };
    let before = bodies().await;
    let all = expected(&db, tbl, "1").await;
    assert_eq!((all.len(), before.0), (12, 12));

    assert_eq!(
        trim(FIRST - 1).await,
        0,
        "the week of FIRST - 8 has a day of the window"
    );
    assert_eq!(actual(&db, tbl).await, all);
    assert_eq!(trim(FIRST + 7).await, 2);
    let left = expected(&db, tbl, &format!("ins >= {FIRST}")).await;
    assert_eq!((left.len(), actual(&db, tbl).await), (6, left.clone()));
    assert_eq!(trim(FIRST + 7).await, 0);
    let run = rebuild_on(db.store(), tbl, Hooks::default());
    with_go_ahead(&db, &collect, run).await;
    assert_eq!(actual(&db, tbl).await, left);
    assert_eq!(states(&db, tbl).await, ok("ok"));

    assert_eq!(trim(FIRST + 700).await, 1);
    let newest = expected(&db, tbl, &format!("ins = {}", FIRST + 7)).await;
    assert_eq!(actual(&db, tbl).await, newest);
    assert_eq!(bodies().await, before);
}

// Property (race): a writer puts the `by_arrival` row of a body before the body, and the rebuild empties the table between
// the two: the body is in a month of its own, which the rebuild reads all the same, as it waits for the number that was
// open when the table was empty. The open number of a writer that has stopped holds no rebuild: no body of it lands any
// more. Source of truth: docs/spec/flow.md#epoch (the order of the inserts), docs/spec/data.md#writer-stopped, the rows
// written here in the order of a writer that holds its lock.
#[tokio::test]
async fn by_arrival_waits_for_an_epoch_in_flight() {
    let db = TempDb::new().await;
    let tbl = Locator::ByArrival;
    record(&db).await;
    let late = synthetic_at(1, month_start("2025-06") + 100);
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch (epoch, writer) VALUES (20, 'import:4'), (21, 'import:5'); \
             SELECT pg_advisory_lock(hashtext('import:4')::bigint)",
        )
        .await
        .unwrap();
    let collect = db.store().collect_lock().await.unwrap();
    let writer = async {
        assert!(actual(&db, tbl).await.is_empty());
        bodies(&db, &late, 20_798).await;
        acknowledge(&db, 20, "import:4", 20_798).await;
    };
    let run = rebuild_on(db.store(), tbl, Hooks::awaiting(Step::Open, writer));
    let done = with_go_ahead(&db, &collect, run).await;
    let mut want = all_months();
    want.insert(4, "2025-06".to_owned());
    assert_eq!(months(&done), want);
    let rows = actual(&db, tbl).await;
    let row = format!("20/{}/", hex::encode_upper(&late[0].id.0[..8]));
    assert!(rows.iter().any(|r| r.starts_with(&row)), "{row} {rows:?}");
    assert_eq!(rows, expected(&db, tbl, "1").await);
}

/// A ClickHouse that a test stops: a TCP proxy to the engine of compose.yaml. `die` closes every connection and
/// refuses each new one, as a stopped server is to its clients; the shared engine itself goes on for the other tests.
pub(crate) struct Mortal {
    url: String,
    dead: watch::Sender<bool>,
}

impl Mortal {
    pub(crate) async fn new(db: &TempDb) -> Mortal {
        let base = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
        let (credentials, host) = base.trim_end_matches('/').rsplit_once('@').unwrap();
        let target = host.to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "{credentials}@{}/{}",
            listener.local_addr().unwrap(),
            db.name()
        );
        let (dead, watch) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                if *watch.borrow() {
                    continue;
                }
                let (mut watch, target) = (watch.clone(), target.clone());
                tokio::spawn(async move {
                    let Ok(mut engine) = TcpStream::connect(target).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut engine) => {}
                        _ = watch.wait_for(|d| *d) => {}
                    }
                });
            }
        });
        Mortal { url, dead }
    }

    /// A store of the pair of `db` whose ClickHouse is this one.
    pub(crate) async fn store(&self, db: &TempDb) -> Store {
        let pg = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
        Store::connect(
            &self.url,
            &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
        )
        .await
        .unwrap()
    }

    pub(crate) fn die(&self) {
        self.dead.send_replace(true);
    }
}

// Property: ClickHouse stops between two months of a rebuild: the run ends with an engine error, `state` stays
// `rebuilding` and the job row `running`, so no reader takes the half table for a whole one; the next rebuild, with the
// engine back, leaves the table equal to the build from `events`. Then the engine refuses in the middle (the user of the
// run loses INSERT on the table): the same. The user of these runs has both drop limits at 1 byte, and each `TRUNCATE`
// passes them. Source of truth: docs/spec/statistics.md#rebuild, docs/spec/data.md#drop-limits (a locator rebuild
// passes 1-byte limits), the engine's refusal of a `TRUNCATE` by that user, and `expected`.
#[tokio::test]
async fn rebuild_survives_a_stop_of_the_engine() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let tbl = Locator::IdIndex;
    let engine = Mortal::new(&db).await;
    let mortal = engine.store(&db).await;
    let stopped = with_go_ahead(&db, &collect, async {
        rebuild::run_with(
            &mortal,
            tbl,
            ROOM,
            &mut |_| {},
            Hooks::awaiting(Step::Month(1), async { engine.die() }),
        )
        .await
    })
    .await;
    assert!(
        matches!(stopped, Err(bigbrotr_store::Error::ClickHouse { .. })),
        "{stopped:?}"
    );
    assert_eq!(states(&db, tbl).await, ok("rebuilding"));
    assert_eq!(jobs(&db, tbl).await, ["running"]);

    let user = db.own("limits");
    let ch = db.clickhouse();
    for sql in [
        format!(
            "CREATE SETTINGS PROFILE {user} SETTINGS max_partition_size_to_drop = 1, max_table_size_to_drop = 1"
        ),
        format!(
            "CREATE USER {user} IDENTIFIED WITH sha256_password BY '{}' SETTINGS PROFILE {user}",
            db.clickhouse_password()
        ),
        format!("GRANT ALL ON {}.* TO {user}", db.name()),
        format!("GRANT SELECT ON system.parts TO {user}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let limited = db.store_as(&user).await;
    lock_free(&db, tbl).await;
    let own = db
        .clickhouse_as(&user)
        .query("TRUNCATE TABLE by_time")
        .execute()
        .await;
    let done = with_go_ahead(&db, &collect, rebuild_on(&limited, tbl, Hooks::default())).await;
    let revoke = format!(
        "REVOKE INSERT ON {}.{} FROM {user}",
        db.name(),
        tbl.as_str()
    );
    let refused = with_go_ahead(&db, &collect, async {
        rebuild::run_with(
            &limited,
            tbl,
            ROOM,
            &mut |_| {},
            Hooks::awaiting(Step::Month(1), async {
                ch.query(&revoke).execute().await.unwrap();
            }),
        )
        .await
    })
    .await;
    let after_refusal = (states(&db, tbl).await, actual(&db, tbl).await.len());
    lock_free(&db, tbl).await;
    let again = with_go_ahead(&db, &collect, rebuild_on(db.store(), tbl, Hooks::default())).await;
    for sql in [
        format!("DROP USER {user}"),
        format!("DROP SETTINGS PROFILE {user}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let own = own.unwrap_err().to_string();
    assert!(
        own.contains("TABLE_SIZE_EXCEEDS_MAX_DROP_SIZE_LIMIT"),
        "{own}"
    );
    assert_eq!(months(&done), all_months());
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("ACCESS_DENIED"), "{refused}");
    assert_eq!(after_refusal.0, ok("rebuilding"));
    assert!(after_refusal.1 < expected(&db, tbl, "1").await.len());
    assert_eq!(months(&again), all_months());
    assert_eq!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
    assert_eq!(states(&db, tbl).await, ok("ok"));
    assert_eq!(jobs(&db, tbl).await, ["done", "done"]);
}

// Property: under the history guard (`bulk = days`) a rebuild empties the table, says `rebuilding`, and reads no month
// until the governor gives the go-ahead; then it reads every month. Source of truth: docs/spec/cli.md#rebuild ("waits
// for the governor between months; rebuilds stop at the history guard"), the `governor` rows written here, and the
// table read while the run waits.
#[tokio::test]
async fn rebuild_waits_for_the_go_ahead() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let tbl = Locator::Tags;
    let held = Held::new(&db, &collect, Disk::History, Bulk::Days).await;
    let paused = AtomicBool::new(false);
    let waited = async {
        assert!(actual(&db, tbl).await.is_empty());
        assert_eq!(states(&db, tbl).await, ok("rebuilding"));
        paused.store(true, Ordering::SeqCst);
        held.set(Disk::None, Bulk::MayStart).await;
    };
    let done = held
        .during(rebuild_on(
            db.store(),
            tbl,
            Hooks::awaiting(Step::Waiting, waited),
        ))
        .await;
    assert!(
        paused.load(Ordering::SeqCst),
        "the run waited for the go-ahead"
    );
    assert_eq!(months(&done), all_months());
    assert_eq!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
}

// Property: the rebuild of maintain, which takes turns, ends at the history guard before its next month, for the daily
// statistics go on there and wait for its place: the lock is free, the state stays `rebuilding`, and the next run
// makes the table whole. While the engine is busy (`pause`) it waits. Source of truth: docs/spec/code.md#maintain-jobs,
// the `governor` rows written here, and `expected`.
#[tokio::test]
async fn a_rebuild_in_turns_ends_at_the_history_guard() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let (tbl, turns) = (Locator::Tags, Turns::default());
    let mut done = |_: &MonthDone| {};
    let mut run = async || rebuild::run_in_turns(db.store(), tbl, ROOM, &turns, &mut done).await;
    let held = Held::new(&db, &collect, Disk::History, Bulk::Pause).await;
    let ran = {
        let mut ran = pin!(held.during(run()));
        let busy = tokio::time::timeout(Duration::from_secs(3), &mut ran).await;
        assert!(busy.is_err(), "a busy engine ended the run: {busy:?}");
        held.set(Disk::History, Bulk::Days).await;
        ran.await.unwrap()
    };
    assert_eq!(ran, Rebuild::HistoryGuard);
    lock_free(&db, tbl).await;
    assert_eq!(states(&db, tbl).await, ok("rebuilding"));
    assert!(actual(&db, tbl).await.is_empty());
    held.set(Disk::None, Bulk::MayStart).await;
    let ran = held.during(run()).await.unwrap();
    assert!(matches!(ran, Rebuild::Done(_)), "{ran:?}");
    assert_eq!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
    assert_eq!(states(&db, tbl).await, ok("ok"));
}

// Property: as `collect` (INSERT and SELECT on the database, no TRUNCATE) the engine refuses the `TRUNCATE`: the table
// keeps its rows, `state` says `rebuilding`, so a miss answers "index incomplete" until a run as `admin` ends with the
// table equal to `events`. As `census` (no INSERT on `derived_state` or the locators) the run fails at its first write
// of the state and PostgreSQL keeps the state it had. Source of truth: the grants of the migrations, the engine's
// refusals, and `expected`.
#[tokio::test]
async fn rebuild_as_the_sql_users() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let tbl = Locator::ByTime;
    let rows = actual(&db, tbl).await;
    let store = db.store_as("census").await;
    let census = with_go_ahead(&db, &lock, rebuild::run(&store, tbl, ROOM, &mut |_| {})).await;
    lock_free(&db, tbl).await;
    let census = census.unwrap_err().to_string();
    assert!(census.contains("ACCESS_DENIED"), "{census}");
    assert_eq!(states(&db, tbl).await, (None, None));
    assert_eq!(actual(&db, tbl).await, rows);
    let store = db.store_as("collect").await;
    let collect = with_go_ahead(&db, &lock, rebuild::run(&store, tbl, ROOM, &mut |_| {})).await;
    lock_free(&db, tbl).await;
    let collect = collect.unwrap_err().to_string();
    assert!(collect.contains("ACCESS_DENIED"), "{collect}");
    assert_eq!(states(&db, tbl).await, ok("rebuilding"));
    assert_eq!(actual(&db, tbl).await, rows);
    let done = with_go_ahead(&db, &lock, rebuild_on(db.store(), tbl, Hooks::default())).await;
    assert_eq!(months(&done), all_months());
    assert_eq!(actual(&db, tbl).await, expected(&db, tbl, "1").await);
    assert_eq!(states(&db, tbl).await, ok("ok"));
}
