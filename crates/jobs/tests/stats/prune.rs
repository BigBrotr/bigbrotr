//! `prune --import` and `prune --author` and the statistics (docs/spec/statistics.md#rebuild, "When a table is rebuilt",
//! docs/spec/data.md#stays-removed).

use std::collections::BTreeSet;
use std::num::NonZeroU16;
use std::time::Duration;

use bigbrotr_core::policy::PRESENT;
use bigbrotr_core::{Kind, PubKey};
use bigbrotr_jobs::graph::{self, Outcome};
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::{Session, place};
use bigbrotr_store::Error;
use bigbrotr_store::governor::Turns;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::prune::author::{BESIDE, OF_AUTHOR};
use bigbrotr_store::ops::prune::{self, Action, PruneDoc};

use crate::month::answered;
use crate::overlap::{MONTH, table};
use crate::rebuild::{every_row, every_table, months, prune_before, rig, rows, trigger};
use crate::rig::{self, A, B, D, DAY, Ev, ONE, Rig, Seen, T, after, hex32};
use crate::run::during;

/// What import 2 brings on the insert day `D + 1`: events of its own, of the kinds that the tables read, in a month of the
/// others and in one that no other source has, and a sighting of an event of October that collect has.
async fn import_two(rig: &Rig) {
    let [author, other] = [hex32(0xa1, 1), hex32(0xc1, 1)];
    let (october, may) = (T - 60 * DAY, T - 200 * DAY);
    let two = |relay: u32| Seen {
        relay,
        method: "req",
        src: 2,
        at: october,
        ins: D + 1,
    };
    let own = |kind: u16, author: &str, at: u64, n: u64, relays: &[u32]| {
        let mut event = Ev::new(kind, author, at, &hex32(0xc0, n), D + 1);
        event.seen = relays.iter().map(|relay| two(*relay)).collect();
        event
    };
    rig.write(&[
        own(1, &author, october, 1, &[1, 2]),
        own(1, &other, may, 2, &[2]),
        own(0, &other, may, 3, &[4]),
        own(3, &author, october + 9, 4, &[1]).tag(&["p", &other]),
        own(10_002, &other, october, 5, &[2]).tag(&["r", A]),
        own(5, &author, october + 9, 6, &[1]).tag(&["e", &hex32(0xb0, 7)]),
        own(7, &other, T, 7, &[1, 3]).tag(&["e", &hex32(0xb0, 7)]),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
         ({}, unhex('{}'), 2, 'req', 2, toDateTime64({october}, 3, 'UTC'), {}, 1)",
        october + 1,
        hex32(0xb0, 7),
        D + 1
    ))
    .await;
    rig.ch("INSERT INTO imports (id, source) VALUES (1, 'jsonl:corpus'), (2, 'export:unnamed')")
        .await;
}

// Property: after `prune --import 2` and the rebuild that it queued, each statistics table equals the one of an
// installation that never ran import 2, though its rows were counted before: events of its own on relays and authors that
// others have and on some that only it has, and one more relay of an event of collect. No job is left, and import 1 is the
// one run that a cut names (`imports`). Source of truth: a twin record written with no import 2 and the rows that its
// jobs count, docs/spec/data.md#prune ("What a prune does not remove"), docs/spec/api.md#cut (`imports`).
#[tokio::test]
async fn import_rebuilds_statistics() {
    let counted_with = async |two: bool| {
        let rig = rig().await;
        every_table(&rig).await;
        if two {
            import_two(&rig).await;
        }
        rig.run(D + 2).await;
        months(&rig).await;
        let rows = every_row(&rig).await;
        (rig, rows)
    };
    let ((_, want), (rig, counted)) = tokio::join!(counted_with(false), counted_with(true));
    for table in [
        "kind_day",
        "relay_day",
        "author_kind",
        "replication",
        "deletion",
        "seen_only_here",
    ] {
        assert_ne!(counted[table], want[table], "{table}");
    }

    let run = Action::Import(NonZeroU16::new(2).unwrap());
    let doc = prune::apply(rig.db.store(), run, Some("2"), false)
        .await
        .unwrap();
    assert_eq!(doc.events, Some(7));
    for table in want.keys() {
        let job = format!("rebuild:{table}");
        assert!(doc.rebuilds.contains(&job), "{job}");
    }
    let report = trigger(&rig, D + 2).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let after = every_row(&rig).await;
    for (table, rows) in &want {
        assert_eq!(&after[table], rows, "{table}");
    }
    assert!(trigger(&rig, D + 2).await.is_none());
    let imports = "SELECT toString(id) FROM imports FINAL ORDER BY id";
    assert_eq!(rig.read(imports).await, ["1"]);
}

/// The first byte of the authors that a test removes: no other event of these tests has one of them.
const GONE: u8 = 0xf7;

/// The author `n` of `GONE`, in hex: the first 8 bytes, which some tables keep alone, are of no other `n`.
fn gone(n: u64) -> String {
    format!("{GONE:02x}{n:02x}{n:060x}")
}

/// Events of the author `gone(n)` for a row in every table of an author, from the insert day `ins` on: of October and of
/// December, a zap receipt with `zap`. Somebody else reacts to a note of the author, and reports the author.
fn of_a_removed_author(n: u64, ins: i32, zap: bool) -> Vec<Ev> {
    let october = T - 60 * DAY;
    let [gone, other] = [gone(n), hex32(0xa1, 1)];
    let id = |i: u64| hex32(GONE, 1_000 * n + i);
    let own = |kind: u16, at: u64, i: u64, ins: i32| Ev::new(kind, &gone, at, &id(i), ins);
    let mut events = vec![
        own(1, october, 1, ins),
        own(1, T, 2, ins).tag(&["e", &id(1), "", "root"]),
        own(0, october, 3, ins),
        own(0, T, 4, ins + 1),
        own(3, october, 5, ins).tag(&["p", &other]),
        own(10_002, october, 6, ins).tag(&["r", A]),
        own(10_002, T, 7, ins + 1).tag(&["r", B]),
        own(5, T, 8, ins).tag(&["e", &id(1)]),
        own(1_984, T, 9, ins).tag(&["p", &other]),
        Ev::new(7, &other, T, &id(20), ins)
            .tag(&["e", &id(1)])
            .tag(&["p", &gone]),
        Ev::new(1_984, &other, T, &id(21), ins + 1).tag(&["p", &gone]),
    ];
    if zap {
        let request = format!(r#"{{"kind":9734,"pubkey":"","tags":[["p","{other}"]]}}"#);
        events.push(
            own(9_735, october, 10, ins)
                .tag(&["p", &other])
                .tag(&["bolt11", "lnbc20n1pvjluez"])
                .tag(&["description", &request]),
        );
    }
    events
}

/// The tables whose rows no job of these tests writes for the removed authors: a cell of a month in which the author stands
/// out, and a key of the ranking.
async fn by_hand(rig: &Rig, n: u64) {
    let gone = format!("unhex('{}')", gone(n));
    rig.ch(&format!(
        "INSERT INTO selective_absence_author VALUES (202611, 1, {gone}, 1, 20, 9, 20, 0, 0, {D})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO rank VALUES (7, 0, {gone}, {n}, 0.5, 90, {n}, 3, {T}, 2, 1, 4, 5, 6), \
                                 (8, 0, {gone}, {n}, 0.5, 90, {n}, 3, {T}, 2, 1, 4, 5, 6)"
    ))
    .await;
}

/// The rows of each table of an author with one of `GONE`, as `table rows`.
async fn left(rig: &Rig) -> Vec<String> {
    left_of(rig, &format!("{GONE:02x}")).await
}

/// `left` of the authors whose key begins with `prefix`.
async fn left_of(rig: &Rig, prefix: &str) -> Vec<String> {
    let mut left = Vec::new();
    for (table, column) in OF_AUTHOR {
        let sql = format!(
            "SELECT '{table}', count() FROM {table} WHERE startsWith({column}, unhex('{prefix}')) HAVING count() > 0"
        );
        left.extend(rig.read(&sql).await);
    }
    for table in BESIDE {
        let sql = format!(
            "SELECT '{table}', count() FROM {table} WHERE startsWith(pubkey, unhex('{prefix}')) \
             AND (first_ca != 18446744073709551615 OR posts + replies + reports_sent > 0) HAVING count() > 0"
        );
        left.extend(rig.read(&sql).await);
    }
    left
}

/// The rows of each table that `left` reads, without those of the authors of `GONE`.
async fn of_others(rig: &Rig) -> Vec<(&'static str, Vec<String>)> {
    let mut all = Vec::new();
    for (table, column) in OF_AUTHOR.into_iter().chain([("author_counts", "pubkey")]) {
        let from = match table {
            "list_span" => "SELECT * EXCEPT (written, gone) FROM list_span FINAL",
            "deletion" => "SELECT * EXCEPT hit FROM deletion FINAL",
            "selective_absence_author" => "SELECT * FROM selective_absence_author",
            _ => &format!("SELECT * FROM {table} FINAL"),
        };
        let sql = format!(
            "SELECT toString(cityHash64(*)) AS r FROM ({from}) WHERE NOT startsWith({column}, unhex('{GONE:02x}')) \
             ORDER BY r"
        );
        all.push((table, rig.read(&sql).await));
    }
    all
}

/// What others wrote about the authors of `GONE`, in `author_counts` and `rank`.
const ABOUT: &str = "SELECT * FROM ( \
      SELECT 'author_counts' AS t, lower(hex(pubkey)) AS key, 0 AS run, toUInt64(sum(reactions_recd)), toUInt64(sum(reports_recd)) \
      FROM author_counts FINAL WHERE startsWith(pubkey, unhex('f7')) GROUP BY pubkey UNION ALL \
      SELECT 'rank', lower(hex(pubkey)), run, reactions_recd, reports_recd FROM rank WHERE startsWith(pubkey, unhex('f7'))) \
    ORDER BY ALL";

fn removal(n: u64) -> Action {
    let key = hex::decode(gone(n)).unwrap();
    Action::Author(PubKey(key.try_into().unwrap()))
}

async fn remove(rig: &Rig, n: u64) -> Result<PruneDoc, Error> {
    let action = removal(n);
    let name = action.name();
    prune::apply(rig.db.store(), action, Some(&name), false).await
}

/// The states of the rows of `prune_log`, in the order of the actions.
async fn states(rig: &Rig) -> Vec<String> {
    let sql = "SELECT toString(state), step FROM prune_log FINAL ORDER BY id";
    rig.read(sql).await
}

// Property: each statistics table with a column for an author is in one of the lists by which a removal takes the author
// out, and no other table is. Source of truth: the columns of the engine by their names.
#[tokio::test]
async fn every_table_of_an_author() {
    let rig = Rig::new().await;
    let built = rebuild::names().unwrap();
    let sql = "SELECT DISTINCT table FROM system.columns WHERE database = currentDatabase() \
               AND name IN ('pubkey', 'author', 'pk8', 'signer') ORDER BY table";
    let of_the_engine = rig.read(sql).await;
    let of_the_engine = (of_the_engine.iter().map(String::as_str))
        .filter(|table| built.contains(table) || *table == "rank");
    let named = OF_AUTHOR.map(|(table, _)| table).into_iter().chain(BESIDE);
    assert_eq!(
        of_the_engine.collect::<BTreeSet<_>>(),
        named.collect::<BTreeSet<_>>()
    );
}

// Property: at the end of `prune --author` no statistics table has a row of the author, also of events that were counted
// on another day, and the counts of the author's own events are 0 where a row stays for what others wrote about the key;
// the rows of every other author and the counts of others are as before. The tables of the zap receipts are queued when
// the author signed one, and then count without it; for an author who signed none nothing of the statistics is rebuilt,
// not the tables of the lists either. Source of truth: the rows before the removal, and the events written here.
#[tokio::test]
async fn a_removed_author_leaves_the_statistics() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.write(&of_a_removed_author(1, D, true)).await;
    rig.write(&of_a_removed_author(2, D, false)).await;
    rig.run(D + 2).await;
    months(&rig).await;
    for n in [1, 2] {
        by_hand(&rig, n).await;
    }
    let tables: Vec<&str> = OF_AUTHOR
        .map(|(table, _)| table)
        .into_iter()
        .chain(BESIDE)
        .collect();
    let held = left(&rig).await;
    let of = |rows: &[String]| -> Vec<String> {
        rows.iter()
            .map(|r| r.split(' ').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(of(&held), tables, "{held:?}");
    let (others, about) = (of_others(&rig).await, rig.read(ABOUT).await);
    assert_eq!(about.len(), 6, "{about:?}");

    let doc = remove(&rig, 2).await.unwrap();
    assert_eq!(doc.events, Some(9));
    let locators = [
        "rebuild:by_author",
        "rebuild:by_time",
        "rebuild:id_index",
        "rebuild:tags",
    ];
    assert_eq!(doc.rebuilds, locators);
    assert!(trigger(&rig, D + 2).await.is_none());
    let doc = remove(&rig, 1).await.unwrap();
    assert_eq!(doc.events, Some(10));
    assert!(
        doc.rebuilds.contains(&"rebuild:zap_month".to_owned()),
        "{:?}",
        doc.rebuilds
    );

    assert_eq!(left(&rig).await, Vec::<String>::new());
    assert_eq!(of_others(&rig).await, others);
    assert_eq!(rig.read(ABOUT).await, about);

    let signed =
        "SELECT toUInt64(sum(receipts + repeated)) FROM zap_month FINAL WHERE target_type = 'p'";
    assert_eq!(rig.read(signed).await, ["3"]);
    let report = trigger(&rig, D + 2).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let built: BTreeSet<&str> = report.ended.iter().map(|ended| ended.table).collect();
    assert_eq!(
        built,
        BTreeSet::from(["zap_invoice", "zap_month", "zap_signer_month"])
    );
    assert_eq!(rig.read(signed).await, ["2"]);
    assert_eq!(left(&rig).await, Vec::<String>::new());
    assert_eq!(states(&rig).await, ["done 3", "done 3"]);
}

// Property: the rows that `prune --before` and `keep` kept of a removed month come back in a rebuild without those of an
// author who was removed after the copy: of the author 1, whose profile and lists of that month stayed as the newest, and
// of the author 2, of whom no event was stored any more; what an author dated after the removal is in a later copy, and
// comes back. Source of truth: the rows of the tables before the removals, and the events written here.
#[tokio::test]
async fn a_removed_author_is_left_out_of_a_copy() {
    let kept = [
        "author_day",
        "selective_absence_author",
        "write_relay_span",
        "zap_signer_month",
    ];
    let rig = rig().await;
    every_table(&rig).await;
    for (n, zap) in [(1, true), (2, false)] {
        let mut october = of_a_removed_author(n, D, zap);
        october.retain(|e| e.at < T && (n == 1 || !PRESENT.contains(&Kind(e.kind))));
        rig.write(&october).await;
    }
    rig.run(D + 2).await;
    months(&rig).await;
    for n in [1, 2] {
        by_hand(&rig, n).await;
    }
    rig.ch(&format!(
        "INSERT INTO selective_absence_author VALUES (202611, 1, unhex('{}'), 1, 20, 9, 20, 0, 0, {D})",
        hex32(0xa1, 1)
    ))
    .await;
    prune_before(&rig, "2026-12").await;
    let held = left(&rig).await;
    for table in kept {
        assert!(
            held.iter().any(|row| row.starts_with(table)),
            "{table}: {held:?}"
        );
    }

    for table in ["author_day", "selective_absence_author"] {
        let held = left_of(&rig, &gone(2)[..16]).await;
        assert!(held.contains(&format!("{table} 1")), "{table}: {held:?}");
    }

    let doc = remove(&rig, 1).await.unwrap();
    // its profile, its contact list and its relay list
    assert_eq!((doc.events, doc.id), (Some(3), Some(2)));
    let doc = remove(&rig, 2).await.unwrap();
    assert_eq!((doc.events, doc.id), (Some(0), Some(3)));
    assert_eq!(left(&rig).await, Vec::<String>::new());
    let mut before = Vec::new();
    for table in kept {
        before.push(rows(&rig, table).await);
    }
    assert!(before.iter().all(|rows| !rows.is_empty()), "{before:?}");
    let again = async || {
        let run = rebuild::run(rig.job(), &kept, Removed::Keep, after(D + 2), ONE);
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    again().await;
    assert_eq!(left(&rig).await, Vec::<String>::new());
    for (table, before) in kept.into_iter().zip(before) {
        assert_eq!(rows(&rig, table).await, before, "{table}");
    }

    // As if the first of them had ended on the day D, before every copy: what the author dates since is stored.
    rig.ch("ALTER TABLE prune_log DELETE WHERE id = 2 SETTINGS mutations_sync = 1")
        .await;
    rig.ch("TRUNCATE TABLE prune_stats").await;
    let key = gone(1);
    rig.ch(&format!(
        "INSERT INTO prune_log VALUES (2, {T}, 'author', '\"{key}\"', ['events'], 'done', 3, 0, {T})"
    ))
    .await;
    let since = Ev::new(1, &key, T + 3 * DAY, &hex32(GONE, 99), D + 3);
    rig.write(&[since]).await;
    rig.locate().await;
    rig.run(D + 3).await;
    let of_the_author = [
        "author_day 1",
        "author_kind 1",
        "author_relay 1",
        "author_counts 1",
    ];
    assert_eq!(left(&rig).await, of_the_author);
    prune_before(&rig, "2027-01").await;
    let run = rebuild::run(rig.job(), &["author_day"], Removed::Keep, after(D + 3), ONE);
    rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
    assert_eq!(left(&rig).await, of_the_author);
}

// Property (race): a removal waits for no day of the statistics, and the day that read the record before it brings no row
// of the author back: with the day held between the fill of its tables and their places, two authors are removed one
// after the other, and no table has a row of them, neither then nor after the day. The rows of every other author are
// those of an installation where nobody was removed. Source of truth: that second record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_removals_while_a_day_is_counted() {
    let (rig, alone) = tokio::join!(rig(), rig());
    for rig in [&rig, &alone] {
        every_table(rig).await;
        for n in [1, 2] {
            rig.write(&of_a_removed_author(n, D, n == 1)).await;
        }
        rig.run(D).await;
    }
    alone.run(D + 2).await;

    let mut holder = crate::day_job::session(&rig).await;
    let held = holder.transaction().await.unwrap();
    held.execute(
        "SELECT 1 FROM derived WHERE tbl = 'author_kind' FOR UPDATE",
        &[],
    )
    .await
    .unwrap();
    let day = Box::pin(day::run(rig.job(), after(D + 2), ONE));
    let removals = async {
        let waits = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' AND query ILIKE '%derived%'";
        loop {
            let waiting: i64 = rig
                .db
                .postgres()
                .query_one(waits, &[])
                .await
                .unwrap()
                .get(0);
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let filled =
            "SELECT count() > 0 FROM author_kind_next WHERE startsWith(pubkey, unhex('f7'))";
        assert_eq!(rig.read(filled).await, ["1"]);
        for n in [1, 2] {
            remove(&rig, n).await.unwrap();
        }
        assert_eq!(states(&rig).await, ["done 3", "done 3"]);
        assert_eq!(left(&rig).await, Vec::<String>::new());
        held.rollback().await.unwrap();
    };
    let (report, ()) = tokio::join!(day, removals);
    all_but_deletion_log(&report.unwrap().unwrap().failed);
    assert_eq!(left(&rig).await, Vec::<String>::new());
    for (of, want) in of_others(&rig)
        .await
        .into_iter()
        .zip(of_others(&alone).await)
    {
        assert_eq!(of, want);
    }
}

/// No table failed: `deletion_log` waits for the rebuild of `id_index` that a removal queues.
fn all_but_deletion_log(failed: &[day::Failure]) {
    let failed: Vec<_> = (failed.iter())
        .filter(|f| f.table != "deletion_log")
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
}

/// Runs `job`, which takes `turns`, up to the first of its statements at which `read` gives 1: it has read the record,
/// and no row of it is in place. There the author `key` is removed: `first`, the removal ends before the job goes on, else
/// the job ends inside the last step of the removal. `named`, the rows that name the author in what the job writes, is 0
/// at the end of each of the two.
async fn beside<T>(
    rig: &Rig,
    turns: &Turns,
    job: impl Future<Output = T>,
    read: &str,
    (key, named): (&str, &str),
    first: bool,
) -> T {
    let mut job = Box::pin(job);
    let turn = during(job.as_mut(), async {
        loop {
            // The next turn after this one is of the job.
            let turn = turns.take().await;
            if rig.read(read).await == ["1"] {
                break turn;
            }
        }
    })
    .await;
    let removal = Action::Author(PubKey(hex::decode(key).unwrap().try_into().unwrap()));
    let named = async || assert_eq!(rig.read(named).await, ["0"], "{named}");
    if first {
        let done = prune::apply_with(rig.db.store(), removal, Hooks::default()).await;
        assert!(done.unwrap().events > Some(0));
        named().await;
        drop(turn);
        let ended = job.await;
        named().await;
        return ended;
    }
    let (tell, job_ended) = tokio::sync::oneshot::channel();
    let hooks = Hooks::awaiting(3, async move {
        drop(turn);
        job_ended.await.unwrap();
    });
    let job = async {
        let ended = job.await;
        named().await;
        tell.send(()).unwrap();
        ended
    };
    let (ended, done) = tokio::join!(job, prune::apply_with(rig.db.store(), removal, hooks));
    assert!(done.unwrap().events > Some(0));
    named().await;
    ended
}

/// Whether a working table that the job of a test makes new holds a row of an author of `GONE`.
const DAY_READ: &str = "SELECT count() > 0 FROM day_new WHERE startsWith(pubkey, unhex('f7'))";

// Property (race): a day, a rebuild and a ranking that read the record before a removal and write after it put no row of
// the author in place, whether the removal ends just before their rows go in or just after; and the ranking has the
// follows of the others alone, with their number in the row of its run. Source of truth: the lists written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_beside_a_job() {
    for first in [true, false] {
        let rig = rig().await;
        for n in 1..=3 {
            rig.write(&of_a_removed_author(n, D, false)).await;
        }
        // Another key follows the author 3, whom the seed does not follow.
        let [seed, other] = [0xa1, 0xa2].map(|key| hex32(key, 1));
        let list = |author: &str, n: u64| Ev::new(3, author, T, &hex32(0xa3, n), D);
        rig.write(&[
            list(&seed, 1).tag(&["p", &other]),
            list(&other, 2).tag(&["p", &seed]).tag(&["p", &gone(3)]),
        ])
        .await;
        rig.run(D).await;
        let turns = Turns::default();
        let job = rig.in_turns(&turns);

        rig.ch("TRUNCATE TABLE day_new").await;
        let key = gone(1);
        let named = format!(
            "SELECT count() FROM author_kind WHERE startsWith(pubkey, unhex('{}'))",
            &key[..16]
        );
        let day = day::run(job, after(D + 1), ONE);
        let day = beside(&rig, &turns, day, DAY_READ, (&key, &named), first).await;
        all_but_deletion_log(&day.unwrap().unwrap().failed);
        assert_eq!(left_of(&rig, &key[..16]).await, Vec::<String>::new());

        rig.ch("TRUNCATE TABLE day_new").await;
        let key = gone(2);
        let named = format!(
            "SELECT count() FROM author_day WHERE pk8 = unhex('{}')",
            &key[..16]
        );
        let built = rebuild::run(job, &["author_day"], Removed::Keep, after(D + 1), ONE);
        let built = beside(&rig, &turns, built, DAY_READ, (&key, &named), first).await;
        all_but_deletion_log(&built.unwrap().unwrap().failed);
        assert_eq!(left_of(&rig, &key[..16]).await, Vec::<String>::new());

        let key = gone(3);
        let named = format!(
            "SELECT countIf(first_ca != 18446744073709551615) FROM rank WHERE pubkey = unhex('{key}')"
        );
        let session = Session::open(rig.job()).await.unwrap();
        let view = crate::rank::view(&[seed]);
        let cut = (D + 1).try_into().unwrap();
        let run = graph::run(job, &session, &view, cut, ONE);
        let scored = "SELECT count() > 0 FROM rank_scores";
        let run = beside(&rig, &turns, run, scored, (&key, &named), first).await;
        assert!(matches!(run, Ok(Some(Outcome::Converged(_)))), "{run:?}");
        assert_eq!(left(&rig).await, Vec::<String>::new());
        let edges = "SELECT lower(hex(s.pubkey)), lower(hex(t.pubkey)) FROM rank_edges AS e \
                     INNER JOIN rank AS s ON s.node = e.source INNER JOIN rank AS t ON t.node = e.target ORDER BY ALL";
        let follows = [
            format!("{} {}", hex32(0xa1, 1), hex32(0xa2, 1)),
            format!("{} {}", hex32(0xa2, 1), hex32(0xa1, 1)),
            format!("{} {key}", hex32(0xa2, 1)),
        ];
        assert_eq!(rig.read(edges).await, follows);
        let said = "SELECT edges FROM rank_runs FINAL";
        assert_eq!(rig.read(said).await, ["3"]);
    }
}

// Property (race): the same of a month. Source of truth: the row of the author in the month before the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_beside_a_month() {
    for first in [true, false] {
        let rig = answered().await;
        let key = hex32(0xc0, 1);
        let named = format!(
            "SELECT count() > 0 FROM selective_absence_author WHERE author = unhex('{key}')"
        );
        assert_eq!(rig.read(&named).await, ["1"]);
        let turns = Turns::default();
        let session = Session::open(rig.job()).await.unwrap();
        let month = rig::month(
            rig.in_turns(&turns),
            &session,
            table("selective_absence_author"),
            MONTH,
            ONE,
        );
        let read = "SELECT count() > 0 FROM absence_pairs";
        beside(&rig, &turns, month, read, (&key, &named), first)
            .await
            .unwrap();
    }
}

// Property (race): a removal that begins and ends between the look of a job for the removed authors and the statement
// that puts its rows in place leaves no row either, for each way in which a table gets its rows. The delete of an author
// who was removed before the look waits here for the test, and with it the job. The last statement that writes the rows of
// a step before they go in place is the merge that syncs them, also when a removed author went out of them, whose number
// that others gave is written again in `author_counts`. Source of truth: the rows of the two authors in the table that the
// job puts in place, and the statements in the log of the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_between_the_look_and_the_place() {
    let rig = rig().await;
    for n in [1, 2] {
        rig.write(&of_a_removed_author(n, D, false)).await;
    }
    rig.run(D + 1).await;
    for n in [1, 2] {
        by_hand(&rig, n).await;
    }
    let store = rig.db.store();
    let of = [
        ("author_kind", "pubkey"),
        ("author_day", "pk8"),
        ("selective_absence_author", "author"),
        ("author_counts", "pubkey"),
    ];
    let mut nexts = Vec::new();
    for (table, column) in of {
        let next = place::next(store, table).await.unwrap();
        rig.ch(&format!(
            "INSERT INTO {table}_next SELECT * FROM {table} WHERE startsWith({column}, unhex('{GONE:02x}'))"
        ))
        .await;
        nexts.push(next);
        rig.ch(&format!("SYSTEM STOP MERGES {table}_next")).await;
    }
    remove(&rig, 1).await.unwrap();
    let [kind, day, absence, counts] = <[_; 4]>::try_from(nexts).unwrap();
    let settled = |next| place::settle(store, next, D + 1);
    let jobs = async {
        tokio::join!(
            async { place::attach(store, settled(kind).await?).await },
            async { place::exchange(store, settled(day).await?).await },
            async { place::replace_partition(store, settled(absence).await?, MONTH).await },
            async { place::exchange(store, settled(counts).await?).await }
        )
    };
    let removal = async {
        let waits = "SELECT count() FROM system.mutations WHERE database = currentDatabase() \
                     AND endsWith(table, '_next') AND NOT is_done";
        while rig.read(waits).await != ["4"] {}
        remove(&rig, 2).await.unwrap();
        for (table, _) in of {
            rig.ch(&format!("SYSTEM START MERGES {table}_next")).await;
        }
    };
    let ((kind, day, absence, counts), ()) = tokio::join!(jobs, removal);
    for placed in [kind, day, absence, counts] {
        placed.unwrap();
    }
    assert_eq!(left(&rig).await, Vec::<String>::new());
    let writes: Vec<(String, String)> = (rig.db)
        .query_log(
            "SELECT extract(query, '([a-z_0-9]+)_next') AS of, argMax(toString(query_kind), event_time_microseconds) \
             FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
               AND match(query, '^(INSERT INTO|DELETE FROM|OPTIMIZE TABLE) [a-z_0-9]+_next') \
               AND of IN ('author_kind', 'author_day', 'selective_absence_author', 'author_counts') \
             GROUP BY of ORDER BY of",
            4,
        )
        .await;
    assert_eq!(writes.len(), 4, "{writes:?}");
    assert!(writes.iter().all(|w| w.1 == "Optimize"), "{writes:?}");
}

// Property: two removals at the same time end both: the one that finds the other at work is refused and changes nothing,
// and goes on when it is asked again. Source of truth: docs/spec/data.md#prune-restart; `prune_log`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_authors_at_once() {
    let rig = rig().await;
    for n in [1, 2] {
        rig.write(&of_a_removed_author(n, D, false)).await;
    }
    rig.run(D + 1).await;
    let (one, two) = tokio::join!(remove(&rig, 1), remove(&rig, 2));
    let refused: Vec<u64> = (1..)
        .zip([&one, &two])
        .filter(|(_, r)| r.is_err())
        .map(|(n, _)| n)
        .collect();
    assert!(refused.len() < 2, "{one:?} {two:?}");
    for (n, r) in [(1, one), (2, two)] {
        if let Err(error) = r {
            assert!(matches!(error, Error::PruneRunning { .. }), "{error:?}");
            remove(&rig, n).await.unwrap();
        }
    }
    assert_eq!(states(&rig).await, ["done 3", "done 3"]);
    assert_eq!(left(&rig).await, Vec::<String>::new());
}

// Property (kill): with a removal that a kill stopped before or after its events went, the next day of the statistics
// leaves no row of the author, and the look of maintain, or with none the next removal of any author, ends the action.
// Source of truth: `prune_log`, the events written here.
#[tokio::test]
async fn a_killed_removal_ends_later() {
    for step in [1, 3] {
        let rig = rig().await;
        rig.write(&of_a_removed_author(1, D, true)).await;
        rig.run(D).await;
        assert!(left(&rig).await.len() > 5);
        let killed = prune::apply_with(rig.db.store(), removal(1), Hooks::killed(step)).await;
        killed.unwrap();
        assert_eq!(states(&rig).await, [format!("running {step}")]);
        rig.run(D + 1).await;
        assert_eq!(left(&rig).await, Vec::<String>::new(), "step {step}");
        assert!(prune::stopped(rig.db.store()).await.unwrap());
        if step == 1 {
            assert_eq!(prune::finish_running(rig.db.store()).await.unwrap(), [1]);
        } else {
            assert_eq!(remove(&rig, 2).await.unwrap().finished, [1]);
        }
        assert!(!prune::stopped(rig.db.store()).await.unwrap());
        assert_eq!(left(&rig).await, Vec::<String>::new());
        assert_eq!(states(&rig).await[0], "done 3");
    }
}

// Property: an author who was removed and writes again counts once in the authors of a relay, as a rebuild counts: the
// day after the removal takes no number of `relay_declared` over from before it. Source of truth: a rebuild, and the
// authors written here.
#[tokio::test]
async fn a_removed_author_who_writes_again_counts_once() {
    let rig = rig().await;
    let [gone, other] = [gone(1), hex32(0xa1, 1)];
    let note = |author: &str, day: i32, n: u64| {
        let at = u64::try_from(day).unwrap() * DAY;
        Ev::new(1, author, at, &hex32(GONE, n), day)
    };
    let list = Ev::new(10_002, &gone, T, &hex32(GONE, 3), D).tag(&["r", A]);
    rig.write(&[note(&gone, D, 1), note(&other, D, 2), list])
        .await;
    rig.run(D).await;
    rig.write(&[note(&other, D + 1, 4)]).await;
    rig.run(D + 1).await;
    let counted =
        "SELECT relay, events, authors_seen, declared_authors FROM relay_declared ORDER BY relay";
    assert_eq!(rig.read(counted).await, ["1 4 2 1"]);

    remove(&rig, 1).await.unwrap();
    // As if it had ended on the day D + 1: what the author dates since is stored.
    rig.ch("ALTER TABLE prune_log DELETE WHERE id = 1 SETTINGS mutations_sync = 1")
        .await;
    let ended = T + DAY + DAY / 2;
    rig.ch(&format!(
        "INSERT INTO prune_log VALUES (1, {ended}, 'author', '\"{gone}\"', ['events'], 'done', 3, 3, {ended})"
    ))
    .await;
    rig.locate().await;
    rig.write(&[note(&gone, D + 2, 5)]).await;
    rig.run(D + 2).await;
    let of_day = rig.read(counted).await;
    let again = rebuild::run(
        rig.job(),
        &["relay_declared"],
        Removed::Keep,
        after(D + 2),
        ONE,
    );
    let again = rig.beside_collect(Box::pin(again)).await.unwrap().unwrap();
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert_eq!(rig.read(counted).await, ["1 3 2 0"]);
    assert_eq!(of_day, ["1 3 2 0"]);
}

// Property: a removed author leaves the ranking and the counts also when its row there has the time of a key with no
// event: a key that is in the graph by a contact list of a removed month that came again, which counts in nothing, and an
// author whose one note has the largest time there is. Source of truth: the events written here.
#[tokio::test]
async fn a_removed_author_with_no_first_time_leaves() {
    let rig = rig().await;
    let [seed, other] = [0xa1, 0xa2].map(|key| hex32(key, 1));
    rig.write(&[
        Ev::new(1, &other, T - 60 * DAY, &hex32(0xa3, 2), D),
        Ev::new(3, &seed, T, &hex32(0xa3, 1), D).tag(&["p", &other]),
    ])
    .await;
    rig.run(D).await;
    prune_before(&rig, "2026-12").await;
    let lists = rebuild::run(rig.job(), &["list_span"], Removed::Keep, after(D), ONE);
    let lists = rig.beside_collect(Box::pin(lists)).await.unwrap().unwrap();
    assert!(lists.failed.is_empty(), "{:?}", lists.failed);
    rig.write(&[
        Ev::new(3, &gone(1), T - 60 * DAY, &hex32(GONE, 1), D + 1).tag(&["p", &other]),
        Ev::new(1, &gone(2), u64::MAX, &hex32(GONE, 2), D + 1),
        Ev::new(7, &other, T + DAY, &hex32(0xa3, 3), D + 1).tag(&["p", &gone(2)]),
    ])
    .await;
    rig.run(D + 1).await;
    let session = Session::open(rig.job()).await.unwrap();
    let view = crate::rank::view(&[seed]);
    let cut = (D + 1).try_into().unwrap();
    let run = Box::pin(graph::run(rig.job(), &session, &view, cut, ONE));
    let run = rig.beside_collect(run).await;
    assert!(matches!(run, Ok(Some(Outcome::Converged(_)))), "{run:?}");
    let named = "SELECT * FROM ( \
                 SELECT 'rank' AS t, lower(hex(pubkey)), posts, reactions_recd FROM rank \
                 WHERE startsWith(pubkey, unhex('f7')) UNION ALL \
                 SELECT 'author_counts', lower(hex(pubkey)), posts, reactions_recd FROM author_counts FINAL \
                 WHERE startsWith(pubkey, unhex('f7'))) ORDER BY ALL";
    let held = [
        format!("author_counts {} 1 1", gone(2)),
        format!("rank {} 0 0", gone(1)),
    ];
    assert_eq!(rig.read(named).await, held);
    for n in [1, 2] {
        remove(&rig, n).await.unwrap();
    }
    assert_eq!(
        rig.read(named).await,
        [format!("author_counts {} 0 1", gone(2))]
    );
    let edges =
        "SELECT edges, assumeNotNull((SELECT count() FROM rank_edges)) FROM rank_runs FINAL";
    assert_eq!(rig.read(edges).await, ["1 1"]);
}
