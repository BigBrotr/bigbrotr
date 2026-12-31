//! `backup verify` against the service s3 of compose.yaml and the engines (docs/spec/deploy.md#backup-verify). The
//! truths: the record written here, the manifests at the target, damage planted in the files of a piece with the
//! target's own reads and writes, the `governor` row written here, and `system.parts` and `system.tables` read during
//! and after a step.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{Bulk, Disk};
use bigbrotr_store::ops::backup::list;
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::proof::Trust;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{
    self, Ended, Point, SAMPLE, Scope, Verify, VerifyDoc, Wait, Way,
};
use bigbrotr_store::ops::backup::{self, Report};
use bigbrotr_store::ops::backup::{run, run_with};
use bigbrotr_store::ops::{Hooks, OpsReport};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::job::{self, BackupFacts, BackupRun, Cycle, State};
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use super::backup::{
    DEC, NOV, OwnCollection, SECRET, all_manifests, clean, entry, files, insert, manifest, plan,
    restored, start, target, today_alone,
};
use super::governor::{at_guard, with_go_ahead};
use super::record;
use super::restore::through;

/// 2024-10-01 UTC.
const OCT: u64 = 1_727_740_800;

/// A record as collect writes it with 20 signed events in each of 2024-10, 2024-11 and 2024-12: three partitions of
/// `events` and of `presence_changes`.
async fn seed(db: &TempDb) {
    let mut events = Vec::new();
    for month in [OCT, NOV, DEC] {
        events.extend(synthetic_at(20, month + 1_000));
    }
    record(db, &events).await;
}

/// The verify of a test: a guard of 1 byte, so the disk of the test engine always has room.
pub(crate) fn v() -> Verify {
    Verify {
        disk_free_min: DiskFreeMin::Bytes(1),
        lock_wait: Duration::from_secs(5),
        sample: SAMPLE,
        time: Duration::ZERO,
        daily: false,
    }
}

pub(crate) async fn done(
    db: &TempDb,
    collect: &CollectLock,
    target: &Target,
    id: Option<&str>,
    scope: Scope,
) -> VerifyDoc {
    match with_go_ahead(
        db,
        collect,
        verify::run(db.store(), target, id, scope, &v()),
    )
    .await
    .unwrap()
    {
        Ended::Done(doc) => doc,
        Ended::Waits { wait, .. } => panic!("{wait}"),
    }
}

fn scratch(db: &TempDb) -> String {
    format!("{}_verify", db.name())
}

/// The tables in the scratch database of `db`.
async fn scratch_tables(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.tables WHERE database = ?")
        .bind(scratch(db))
        .fetch_one()
        .await
        .unwrap()
}

/// The scratch schema of PostgreSQL exists.
async fn scratch_schema(db: &TempDb) -> bool {
    db.postgres()
        .query_one(
            "SELECT count(*) > 0 FROM pg_namespace WHERE nspname = 'bigbrotr_verify'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// What `status` shows of the proofs of the newest backup, and of what the last verify waited for.
async fn shown(db: &TempDb) -> (Cycle, Option<String>) {
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let status = c.backup_status(std::time::SystemTime::now()).await.unwrap();
    let mut ended = status.runs.into_iter().filter(|r| r.ended.is_some());
    let verify = ended.find(|r| r.by == "backup verify");
    let waits = verify.and_then(|r| {
        assert_eq!((r.state, r.error), (State::Done, None));
        r.waits
    });
    (status.cycle.unwrap(), waits)
}

/// The start of a backup an hour ago, where `start` is one ahead: a proof on a backup that is later than the clock has the
/// age of the next one, not its own.
fn started_before() -> i64 {
    start() - 7_200
}

/// The start of the backup made at `at`, by its id: the minute, in Unix ms.
fn started(at: i64) -> i64 {
    at.div_euclid(60) * 60_000
}

/// The `backup_proof` row of a record partition: result, piece, chain_bad.
async fn proof(db: &TempDb, table: &str, partition: &str) -> Option<(String, String, bool)> {
    db.postgres()
        .query_opt(
            "SELECT result, piece, chain_bad FROM backup_proof WHERE tbl = $1 AND partition = $2",
            &[&table, &partition],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
}

async fn proofs(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT count(*) FROM backup_proof", &[])
        .await
        .unwrap()
        .get(0)
}

/// The partitions of `m` whose piece the backup `id` wrote.
fn written_by(m: &Manifest, id: &str) -> BTreeSet<(String, String)> {
    m.tables
        .iter()
        .filter(|e| e.piece.ends_with(&format!("/{id}")))
        .map(|e| (e.table.clone(), e.partition.clone()))
        .collect()
}

/// The partitions that `doc` proved, in the order of their proofs.
fn proven(doc: &VerifyDoc) -> Vec<(String, String)> {
    let of = |p: &verify::PartitionProof| (p.table.clone(), p.partition.clone());
    doc.partitions.iter().map(of).collect()
}

// Property (test `backup::verify_order`, docs/spec/deploy.md#backup-verify step 2): after every partition was proven
// once, a month changes and a new month comes. Each step without more time proves a thirtieth of the partitions, here
// one: those with no proof first, then the one whose proof is oldest, also when another one changed since; each step
// writes one `ok` row and leaves no table in the scratch database and no scratch schema. `--all` then proves every
// partition, the oldest proof first; a step with time does not (`a_passed_proof_is_not_made_again`). Source of truth: the manifests at the target and the `proven_at` of the rows of the
// first pass, read before the steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_order() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let all = done(&db, &collect, &target, None, Scope::All).await;
    let m1 = manifest(&target, &first.id).await;
    assert!(all.ok, "{all:?}");
    assert_eq!(all.partitions.len(), m1.tables.len());
    let n = u64::try_from(m1.tables.len()).unwrap();
    assert!(n <= 30, "{n}");
    assert_eq!((all.cycle, all.cycle_done, all.cycle_total), (1, n, n));
    assert!(
        all.postgres.iter().all(|p| p.ok) && !all.postgres.is_empty(),
        "{all:?}"
    );
    let events_dec = all
        .partitions
        .iter()
        .find(|p| p.table == "events" && p.partition == "202412")
        .unwrap();
    assert_eq!(
        events_dec.sampled, 20,
        "every signed event of the month is in the sample"
    );

    const SEP: u64 = 1_725_148_800;
    insert(&db, NOV, 3, 5_000).await;
    insert(&db, SEP, 3, 0).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let m2 = manifest(&target, &second.id).await;
    let pairs = |month: &str| {
        ["events", "presence_changes"]
            .map(|t| (t.to_owned(), month.to_owned()))
            .into()
    };
    let new: BTreeSet<(String, String)> = pairs("202409");
    assert_eq!(
        written_by(&m2, &second.id),
        &new | &pairs("202411"),
        "the partitions of the second backup"
    );
    let oldest = proven(&all);
    let mut steps = Vec::new();
    for _ in 0..4 {
        let doc = done(&db, &collect, &target, None, Scope::Next).await;
        assert_eq!(doc.backup, second.id);
        assert_eq!(doc.partitions.len(), 1, "{doc:?}");
        let p = &doc.partitions[0];
        assert!(p.ok && doc.ok, "{doc:?}");
        assert_eq!(p.restored, Some(entry(&m2, &p.table, &p.partition).rows));
        let row = proof(&db, &p.table, &p.partition).await.unwrap();
        assert_eq!(row, ("ok".to_owned(), p.piece.clone(), false));
        assert_eq!(scratch_tables(&db).await, 0);
        assert!(!scratch_schema(&db).await);
        steps.extend(proven(&doc));
    }
    assert_eq!(steps[..2].iter().cloned().collect::<BTreeSet<_>>(), new);
    assert_eq!(steps[2..], oldest[..2]);

    let doc = done(&db, &collect, &target, None, Scope::All).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(proven(&doc), [&oldest[2..], &steps[..]].concat());
    // The two new ones ended the cycle 1. The two after them began the cycle 2, which ended before those two came again.
    let cycle = (doc.cycle, doc.cycle_done, doc.cycle_total);
    assert_eq!(cycle, (3, 2, n + 2));
    clean(&target).await;
}

// verify::every_partition_gets_a_turn (the bound at 200 partitions: the unit test `a_turn_within_the_cycle`). Property
// (hostile): with a month that changes each day and one proof a day, the partition whose proof is older goes before that
// month. A data file that is damaged at the target in the base under the increments of the month is found in its turn,
// with the step that fails; the backups until then chain on it and pass. The next backup copies the month as a new base,
// and the next step proves that one first, beside the partition whose turn it is. Source of truth: the byte flipped here
// at the target, the manifests, and the order of the first pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_partition_gets_a_turn() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let all = done(&db, &collect, &target, None, Scope::All).await;
    assert!(all.ok, "{all:?}");
    let order = proven(&all);
    let month = ("presence_changes".to_owned(), "202411".to_owned());
    let place = order.iter().position(|p| *p == month).unwrap();
    let before = &order[..place];
    assert!(!before.is_empty(), "{order:?}");
    // A merge would take the damaged part out of the backups of the next days.
    let stop = format!("SYSTEM STOP MERGES {}.{}", db.name(), month.0);
    db.clickhouse().query(&stop).execute().await.unwrap();
    let base = entry(&manifest(&target, &first.id).await, &month.0, &month.1)
        .piece
        .clone();
    damage(&target, &data_file(&target, &base).await, |b| {
        let at = b.len() / 2;
        b[at] ^= 0xFF;
    })
    .await;

    let mut day = 0;
    let mut step = async || {
        day += 1;
        insert(&db, NOV, 1, 10_000 + 10 * day).await;
        let at = t0 + 60 * i64::try_from(day).unwrap();
        let backup = run(db.store(), &target, plan(at)).await.unwrap();
        let of = backup.tables.into_iter().find(|t| t.table == month.0);
        let of = of.unwrap();
        let step = done(&db, &collect, &target, None, Scope::Next).await;
        ((of.bases, of.increments), step)
    };
    let changed = || vec![month.1.clone()];
    for older in before {
        let (copied, doc) = step().await;
        assert_eq!(copied, (Vec::new(), changed()));
        assert_eq!((proven(&doc), doc.ok), (vec![older.clone()], true));
    }
    let (copied, doc) = step().await;
    assert_eq!(copied, (Vec::new(), changed()));
    assert_eq!((proven(&doc), doc.ok), (vec![month.clone()], false));
    let bad = &doc.partitions[0];
    assert_eq!(usize::try_from(bad.chain).unwrap(), place + 1);
    let detail = bad.detail.as_deref().unwrap();
    assert!(detail.starts_with("file: "), "{bad:?}");

    let (copied, doc) = step().await;
    assert_eq!(copied, (changed(), Vec::new()));
    let both = order[place..place + 2].to_vec();
    assert_eq!((proven(&doc), doc.ok), (both, true));
    clean(&target).await;
}

// Property (docs/spec/deploy.md#proof-ways): with more than 30 partitions a day has two turns. A partition whose files
// this engine restored before is proven by a read of them, which restores nothing, but for one a day, the one whose
// restore is the oldest. So a disk with no room for a restore holds none of them back. The read finds a changed byte, and
// after another version of ClickHouse each turn is a restore again. Source of truth: the order of the first pass, the
// byte changed here, and the rows of `backup_proof`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_piece_is_restored_once() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    db.clickhouse()
        .query(
            "INSERT INTO events (created_at) \
             SELECT toUnixTimestamp(addMonths(toDateTime('2022-01-01 00:00:00', 'UTC'), number % 31)) + number \
             FROM numbers(62)",
        )
        .execute()
        .await
        .unwrap();
    let first = run(db.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &first.id).await;
    let all = done(&db, &collect, &target, None, Scope::All).await;
    assert!(all.ok, "{all:?}");
    let order = proven(&all);
    assert!((31..=60).contains(&order.len()), "{order:?}");
    let ways = |doc: &VerifyDoc| -> Vec<(Way, bool)> {
        doc.partitions.iter().map(|p| (p.way, p.ok)).collect()
    };
    assert!(ways(&all).iter().all(|w| *w == (Way::Restore, true)));

    let (restored, read) = ((Way::Restore, true), (Way::Read, true));
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!(
        (proven(&doc), ways(&doc)),
        (order[..2].to_vec(), vec![restored, read])
    );
    let p = &doc.partitions[1];
    assert_eq!((p.restored, p.bytes, p.sampled), (None, 0, 0));

    // The manifest says that no partition has room.
    let path = format!("backups/{}/BACKUP.json", first.id);
    let as_written = target.get(&path).await.unwrap().unwrap();
    let mut huge = m.clone();
    huge.tables.iter_mut().for_each(|e| e.bytes = u64::MAX / 2);
    target
        .put(&path, serde_json::to_vec(&huge).unwrap())
        .await
        .unwrap();
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!(
        (proven(&doc), ways(&doc)),
        (order[2..4].to_vec(), vec![read; 2])
    );
    assert_eq!(doc.no_room, []);
    target.put(&path, as_written).await.unwrap();

    let piece = &entry(&m, &order[5].0, &order[5].1).piece;
    damage(&target, &data_file(&target, piece).await, |b| {
        let at = b.len() / 2;
        b[at] ^= 0xFF;
    })
    .await;
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!(proven(&doc), order[4..6]);
    assert_eq!(ways(&doc), [restored, (Way::Read, false)]);
    let detail = doc.partitions[1].detail.as_deref().unwrap();
    assert!(detail.starts_with(&format!("file: {piece}/")), "{detail}");
    let pg = db.postgres();
    let of = "SELECT restored, restored_at FROM backup_proof WHERE result = 'fail'";
    let row = pg.query_one(of, &[]).await.unwrap();
    assert_eq!(row.get::<_, Option<String>>(0), None);
    assert_eq!(row.get::<_, Option<std::time::SystemTime>>(1), None);

    pg.batch_execute(
        "UPDATE backup_proof SET restored = 'another version' WHERE restored IS NOT NULL",
    )
    .await
    .unwrap();
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!(
        (proven(&doc), ways(&doc)),
        (order[6..8].to_vec(), vec![restored; 2])
    );
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-verify, step 2): in the hour of a daily run each partition with no passed proof
// is proven, and beyond them only the part of the day, one of these, so a partition is not downloaded again each day. A
// partition whose proof failed is proven beside that part, on its new piece. Hostile: a proof of next year, by a clock
// that was ahead, takes no turn away: its partition is the next one. Source of truth: the 30 days of the cycle for the
// partitions counted here, the damage planted at the target, and the row that the test puts ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passed_proof_is_not_made_again() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m = manifest(&target, &first.id).await;
    let hour = Verify {
        time: Duration::from_secs(3_600),
        ..v()
    };
    let step = async || done_with(&db, &collect, &target, &hour).await;
    let bad = entry(&m, "events", "202411").clone();
    let file = data_file(&target, &bad.piece).await;
    damage(&target, &file, |b| {
        let at = b.len() / 2;
        b[at] ^= 0xFF;
    })
    .await;
    let doc = step().await;
    assert_eq!((proven(&doc).len(), doc.ok), (m.tables.len(), false));

    run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let doc = step().await;
    let again = ("events".to_owned(), "202411".to_owned());
    assert_eq!((proven(&doc).len(), doc.ok), (2, true), "{doc:?}");
    assert_eq!(proven(&doc)[0], again);
    assert_eq!(proven(&step().await).len(), 1);

    let ahead = "UPDATE backup_proof SET proven_at = now() + interval '1 year' \
                 WHERE tbl = 'events' AND partition = '202411'";
    assert_eq!(db.postgres().execute(ahead, &[]).await.unwrap(), 1);
    assert_eq!(proven(&step().await), [again]);
    clean(&target).await;
}

// Property (docs/spec/deploy.md#proofs): a `PROOF.json` that the target did not take, or lost, costs one run and no proof:
// `backup list` knows nothing of the backup, and the next run writes beside its own proof every one that PostgreSQL has.
// Source of truth: the file at the target, which the test deletes, and the parts of the manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proofs_come_back_to_the_target() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let id = run(db.store(), &target, plan(start())).await.unwrap().id;
    let m = manifest(&target, &id).await;
    let parts = u64::try_from(m.tables.len() + m.postgres.len()).unwrap();
    let known = async || {
        let list = list::page(&target, 10, None).await.unwrap();
        (list.items[0].trust, list.items[0].proven)
    };
    let doc = done(&db, &collect, &target, Some(&id), Scope::All).await;
    assert!(doc.ok && doc.unwritten.is_none(), "{doc:?}");
    assert_eq!(known().await, (Trust::Proven, parts));

    let file = format!("backups/{id}/PROOF.json");
    target.delete(&file).await.unwrap();
    assert_eq!(known().await, (Trust::NotProven, 0));
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!((doc.partitions.len(), doc.ok), (1, true), "{doc:?}");
    assert_eq!(known().await, (Trust::Proven, parts));
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-verify, step 2): after 40 days with no backup and no verify every partition is
// late. One daily run on the next backup proves each of them again, not a thirtieth of them, so `BackupLate` ends with
// it. The run after it proves the part of the day alone. Hostile: a run on the old
// backup itself, the newest of a target that gets no new one, proves no partition of it twice. Source of truth: the
// days written here, the partitions of the manifest and the ids at the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_is_caught_up() {
    const DAY: i64 = 86_400;
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let now = start() - 3_600;
    let hour = Verify {
        time: Duration::from_secs(3_600),
        ..v()
    };
    let step = async || proven(&done_with(&db, &collect, &target, &hour).await).len();
    let old = run(db.store(), &target, plan(now - 40 * DAY))
        .await
        .unwrap();
    let n = manifest(&target, &old.id).await.tables.len();
    assert_eq!((step().await, step().await), (n, 1));

    insert(&db, DEC, 2, 9_000).await;
    run(db.store(), &target, plan(now)).await.unwrap();
    assert_eq!(shown(&db).await.0.late, u64::try_from(n).unwrap());
    assert_eq!(step().await, n);
    let (cycle, _) = shown(&db).await;
    assert_eq!((cycle.late, cycle.proven_ms()), (0, Some(started(now))));
    assert_eq!(step().await, 1);
    run(db.store(), &target, today_alone(now + 60))
        .await
        .unwrap();
    let all = all_manifests(&target).await;
    assert!(all.iter().all(|m| m.id != old.id));
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-verify step 4): a partition with no room above the history guard holds back no
// other one: the run names it with its size in `no_room`, and proves the next one in its place; with
// `--all` the run proves the others and then ends with the wait. The `job` row of each names that partition and what it
// needs, and counts it as not proven since the backup that names it first, so the backup as a whole is not proven,
// whatever the other proofs say. Source of truth: the size that this test writes into the manifest at the target,
// 10^17 bytes, more than any disk holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partition_with_no_room_holds_back_no_other() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = started_before();
    let backup = run(db.store(), &target, plan(t0)).await.unwrap();
    let mut m = manifest(&target, &backup.id).await;
    const HUGE: u64 = 100_000_000_000_000_000;
    // With no proof yet the order is that of the names, from the last one.
    let large = m
        .tables
        .iter_mut()
        .max_by_key(|e| (e.table.clone(), e.partition.clone()))
        .unwrap();
    large.bytes = HUGE;
    let name = (large.table.clone(), large.partition.clone());
    let bytes = serde_json::to_vec(&m).unwrap();
    let path = format!("backups/{}/BACKUP.json", backup.id);
    target.put(&path, bytes).await.unwrap();

    let step = done(&db, &collect, &target, None, Scope::Next).await;
    assert!(step.ok && step.partitions.len() == 1, "{step:?}");
    assert_ne!(proven(&step)[0], name);
    let [no_room] = &step.no_room[..] else {
        panic!("{step:?}")
    };
    assert_eq!((no_room.table.clone(), no_room.partition.clone()), name);
    assert_eq!(no_room.bytes, HUGE);
    let n = u64::try_from(m.tables.len()).unwrap();
    let text = format!(
        "{}/{} needs 100,000,000.0 GB above the history guard (",
        name.0, name.1
    );
    let (cycle, waits) = shown(&db).await;
    assert!(waits.as_ref().unwrap().starts_with(&text), "{waits:?}");
    assert_eq!((cycle.done, cycle.unproven), (1, n - 1));

    let all = with_go_ahead(
        &db,
        &collect,
        verify::run(db.store(), &target, Some(&backup.id), Scope::All, &v()),
    )
    .await
    .unwrap();
    let Ended::Waits {
        wait: Wait::Room { needs, .. },
        done,
    } = all
    else {
        panic!("{all:?}")
    };
    assert_eq!((needs, done.partitions.len()), (HUGE, m.tables.len() - 1));
    let (cycle, waits) = shown(&db).await;
    assert!(waits.as_ref().unwrap().starts_with(&text), "{waits:?}");
    assert_eq!((cycle.unproven, cycle.oldest_ms), (1, started(t0)));
    assert_eq!(cycle.proven_ms(), None);
    clean(&target).await;
}

// Property (bounded space, docs/spec/deploy.md#backup-verify: "The space needed is one partition, never the whole
// backup"): while a step holds its restored partition, the scratch database holds one table with the parts of one
// partition: its bytes on the disk are those of that partition in the record, at most the `bytes` that the manifest
// names for it (what the room check asks for), and under half of the record; after the step it holds none. Source of
// truth: `system.parts` read during the step, and the same query on the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_restores_one_partition_at_a_time() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let first = run(db.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &first.id).await;
    let sizes = |database: String| {
        let ch = db.clickhouse().clone();
        async move {
            ch.query(
                "SELECT count(DISTINCT table), count(DISTINCT partition_id), sum(bytes_on_disk) FROM system.parts \
                 WHERE database = ? AND active",
            )
            .bind(database)
            .fetch_one::<(u64, u64, u64)>()
            .await
            .unwrap()
        }
    };
    let (_, _, record) = sizes(db.name().to_owned()).await;
    let (tx, rx) = oneshot::channel();
    let measure = {
        let name = scratch(&db);
        async move {
            tx.send(sizes(name).await).unwrap();
        }
    };
    let ended = with_go_ahead(
        &db,
        &collect,
        verify::run_with(
            db.store(),
            &target,
            None,
            Scope::Next,
            &v(),
            Hooks::awaiting(Point::Restored, measure),
        ),
    )
    .await
    .unwrap();
    let Ended::Done(doc) = ended else {
        panic!("{ended:?}")
    };
    let (tables, partitions, bytes) = rx.await.unwrap();
    let p = &doc.partitions[0];
    let named = entry(&m, &p.table, &p.partition).bytes;
    assert_eq!((tables, partitions), (1, 1), "{doc:?}");
    assert_eq!(p.bytes, bytes);
    let source: u64 = db
        .clickhouse()
        .query(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE database = currentDatabase() AND active \
             AND table = ? AND partition_id = ?",
        )
        .bind(&p.table)
        .bind(&p.partition)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        bytes, source,
        "the restored partition is the partition of the record"
    );
    assert!(
        bytes > 0 && bytes <= named,
        "{bytes} on the disk, {named} named: the room check never asks too little"
    );
    assert!(bytes * 2 < record, "{bytes} of a record of {record}");
    assert_eq!(scratch_tables(&db).await, 0);
    clean(&target).await;
}

// Property (test `backup::verify_cleans_first`): a step killed after its RESTORE leaves its table in the scratch
// database and writes no proof; a scratch schema left in PostgreSQL by a killed load is there too. The next step drops
// both, proves its partition and leaves neither. Source of truth: system.tables, pg_namespace and backup_proof read
// here; the kill is the drop of the step's future at its pause, which ends its session and its job lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_cleans_first() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let (tx, rx) = oneshot::channel();
    let v = v();
    let killed = with_go_ahead(
        &db,
        &collect,
        verify::run_with(
            db.store(),
            &target,
            None,
            Scope::Next,
            &v,
            Hooks::awaiting(Point::Restored, async move {
                tx.send(()).unwrap();
                std::future::pending::<()>().await;
            }),
        ),
    );
    tokio::select! {
        ended = killed => panic!("the step ended: {ended:?}"),
        _ = rx => {}
    }
    assert_eq!(scratch_tables(&db).await, 1);
    assert_eq!(proofs(&db).await, 0);
    db.postgres()
        .batch_execute(
            "CREATE SCHEMA bigbrotr_verify; CREATE TABLE bigbrotr_verify.relay (id integer)",
        )
        .await
        .unwrap();
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert!(doc.ok && doc.partitions.len() == 1, "{doc:?}");
    assert_eq!(scratch_tables(&db).await, 0);
    assert!(!scratch_schema(&db).await);
    clean(&target).await;
}

/// Replaces the file `path` at the target by `f` of its bytes.
pub(crate) async fn damage(target: &Target, path: &str, f: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = target.get(path).await.unwrap().unwrap();
    f(&mut bytes);
    target.put(path, bytes).await.unwrap();
}

/// The first data file of a part in `piece`.
pub(crate) async fn data_file(target: &Target, piece: &str) -> String {
    files(target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.starts_with(&format!("{piece}/data/")) && p.ends_with("/data.bin"))
        .unwrap()
}

/// The proof of `table`/`partition` in `doc`.
fn of<'a>(doc: &'a VerifyDoc, table: &str, partition: &str) -> &'a verify::PartitionProof {
    doc.partitions
        .iter()
        .find(|p| p.table == table && p.partition == partition)
        .unwrap()
}

// Property (hostile; docs/spec/deploy.md#backup-verify, "The files first"): each damage of a chain that a target can show
// fails the proof of its partition, and only that one, with the path of the file: a data file that is cut, gone or has
// one changed byte, one changed byte in the list of columns, one digit of a checksum in `.backup`, and a `.backup` of a
// base that is gone or cut. A PostgreSQL file whose bytes differ from the manifest fails its BLAKE3 and loads nothing.
// After each, the file is put back and the next proof passes. Source of truth: the damage planted here with the target's
// own reads and writes. The files whose damage can end the server: `deploy::backup::a_damaged_file_ends_no_server`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_fails_on_each_damage() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = start();
    run(db.store(), &target, plan(t0)).await.unwrap();
    insert(&db, DEC, 2, 9_000).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let m = manifest(&target, &second.id).await;
    let inc = entry(&m, "events", "202412").clone();
    assert_eq!(inc.chain.len(), 1, "{inc:?}");
    let base = inc.chain[0].clone();
    let oct = entry(&m, "events", "202410").clone();
    let data = data_file(&target, &oct.piece).await;
    let relay = format!("backups/{}/postgres/relay.copy.zst", second.id);

    type Damage = Box<dyn FnOnce(&mut Vec<u8>)>;
    let cases: Vec<(&str, String, Option<Damage>, &str, &str)> = vec![
        (
            "events",
            data.clone(),
            Some(Box::new(|b: &mut Vec<u8>| b.truncate(b.len() / 2))),
            "202410",
            "file: ",
        ),
        ("events", data.clone(), None, "202410", "file: "),
        (
            "events",
            format!("{base}/.backup"),
            None,
            "202412",
            "file: ",
        ),
        (
            "events",
            format!("{base}/.backup"),
            Some(Box::new(|b: &mut Vec<u8>| b.truncate(b.len() / 2))),
            "202412",
            "file: ",
        ),
        // One changed byte: in the data, in the list of columns, in the list of the files of the piece.
        (
            "events",
            data.clone(),
            Some(Box::new(|b: &mut Vec<u8>| {
                let at = b.len() / 2;
                b[at] ^= 1;
            })),
            "202410",
            "file: ",
        ),
        (
            "events",
            data.replace("data.bin", "columns.txt"),
            Some(Box::new(|b: &mut Vec<u8>| {
                let at = b.windows(4).position(|w| w == b"UInt").unwrap();
                b[at + 1] ^= 1;
            })),
            "202410",
            "file: ",
        ),
        // ClickHouse answers these two with errors that no list of codes names (a byte that is no UTF-8, `1^1` in the name
        // of a part), and it gets neither.
        (
            "events",
            data.replace("data.bin", "serialization.json"),
            Some(Box::new(|b: &mut Vec<u8>| b[0] ^= 0x80)),
            "202410",
            "file: ",
        ),
        (
            "events",
            format!("{}/.backup", oct.piece),
            Some(Box::new(|b: &mut Vec<u8>| {
                let at = b.windows(8).position(|w| w == b"/202410_").unwrap() + 8;
                let next = b[at..].iter().position(|c| *c == b'_').unwrap();
                b[at + next] ^= 1;
            })),
            "202410",
            "file: ",
        ),
        (
            "events",
            format!("{}/.backup", oct.piece),
            Some(Box::new(|b: &mut Vec<u8>| {
                let at = b.windows(10).position(|w| w == b"<checksum>").unwrap();
                b[at + 10] = if b[at + 10] == b'0' { b'1' } else { b'0' };
            })),
            "202410",
            "file: ",
        ),
        (
            "pg:relay",
            relay.clone(),
            Some(Box::new(|b: &mut Vec<u8>| b.push(0))),
            "",
            "blake3: ",
        ),
    ];
    for (table, path, change, partition, step) in cases {
        let original = target.get(&path).await.unwrap().unwrap();
        match change {
            Some(f) => damage(&target, &path, f).await,
            None => target.delete(&path).await.unwrap(),
        }
        let doc = done(&db, &collect, &target, Some(&second.id), Scope::All).await;
        assert!(!doc.ok, "{path}");
        if table == "pg:relay" {
            // `relay` fails its BLAKE3 and loads nothing; the two tables with rows whose foreign key names `relay`
            // (docs/spec/data.md#postgresql) fail with it, as a restore of this backup would: `cursor`, and
            // `relay_state_log`, which holds the entry of each listed URL (reason `listed`, docs/spec/data.md#relays).
            let bad: Vec<_> = doc.postgres.iter().filter(|p| !p.ok).collect();
            let names: Vec<&str> = bad.iter().map(|p| p.table.as_str()).collect();
            assert_eq!(
                names,
                ["cursor", "relay", "relay_state_log"],
                "{path}: {doc:?}"
            );
            assert!(bad.iter().all(|p| p.loaded.is_none()), "{bad:?}");
            assert!(
                bad[1].detail.as_deref().unwrap().starts_with(step),
                "{bad:?}"
            );
            for p in [bad[0], bad[2]] {
                let detail = p.detail.as_deref().unwrap();
                assert!(
                    detail.starts_with("load: ") && detail.contains("foreign key"),
                    "{}: {detail}",
                    p.table
                );
            }
            assert!(doc.partitions.iter().all(|p| p.ok), "{doc:?}");
        } else {
            let bad: Vec<_> = doc.partitions.iter().filter(|p| !p.ok).collect();
            assert_eq!(bad.len(), 1, "{path}: {doc:?}");
            assert_eq!(
                (bad[0].table.as_str(), bad[0].partition.as_str()),
                (table, partition)
            );
            // The step, then the file itself.
            let detail = bad[0].detail.as_deref().unwrap();
            assert!(detail.starts_with(&format!("{step}{path} ")), "{detail}");
            assert!(doc.postgres.iter().all(|p| p.ok), "{doc:?}");
        }
        target.put(&path, original).await.unwrap();
        let again = done(&db, &collect, &target, Some(&second.id), Scope::All).await;
        assert!(again.ok, "{path}: {again:?}");
    }
    assert_eq!(scratch_tables(&db).await, 0);
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-verify, "A failed proof"): after the first proof of a run the target goes away
// in three ways: it refuses the connection, it refuses the key, and it holds nothing of the backup any more. Each time
// the run ends there with an error that says so and names what it did not prove: the proof before it stays, no other
// partition gets a row and no chain is marked, so the next backup starts no base. Back again, the target proves whole.
// Source of truth: the named collection and the files that the test changes, `backup_proof` and the manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_goes_away_damages_nothing() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let own = OwnCollection::new(&db);
    let target = own.target(&db, SECRET).await;
    seed(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m = manifest(&target, &first.id).await;
    let mut lists: Vec<String> = m
        .tables
        .iter()
        .map(|e| format!("{}/.backup", e.piece))
        .collect();
    lists.push(format!("backups/{}/BACKUP.json", first.id));
    let mut held = Vec::new();
    for file in &lists {
        held.push(target.get(file).await.unwrap().unwrap());
    }
    let marked = || async {
        let sql = "SELECT count(*), count(*) FILTER (WHERE chain_bad OR result = 'fail') FROM backup_proof";
        let row = db.postgres().query_one(sql, &[]).await.unwrap();
        (row.get::<_, i64>(0), row.get::<_, i64>(1))
    };

    for (n, (away, words)) in [
        (
            "url = 'http://127.0.0.1:1/bigbrotr-test/'",
            "Connection refused",
        ),
        ("secret_access_key = 'another'", "ACCESS_DENIED"),
        ("", "is no longer at the target"),
    ]
    .into_iter()
    .enumerate()
    {
        let goes = async {
            if away.is_empty() {
                for file in &lists {
                    target.delete(file).await.unwrap();
                }
            } else {
                own.set(away).await;
            }
        };
        let hooks = Hooks::awaiting(Point::Proven(1), goes);
        let ended = with_go_ahead(
            &db,
            &collect,
            verify::run_with(db.store(), &target, None, Scope::All, &v(), hooks),
        )
        .await;
        let error = ended.unwrap_err().to_string();
        assert!(error.contains(words), "{error}");
        assert!(error.contains("no backup chain is marked"), "{error}");
        // One more partition than the run before.
        let proven = i64::try_from(n).unwrap() + 1;
        assert_eq!(marked().await, (proven, 0), "{error}");
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        let status = c.backup_status(std::time::SystemTime::now()).await.unwrap();
        let verify = status
            .runs
            .iter()
            .find(|r| r.by == "backup verify")
            .unwrap();
        assert_eq!(verify.state, State::Failed);
        assert!(verify.error.as_ref().unwrap().contains(words), "{verify:?}");
    }

    for (file, bytes) in lists.iter().zip(held) {
        target.put(file, bytes).await.unwrap();
    }
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    assert!(
        second.tables.iter().all(|t| t.bases.is_empty()),
        "{second:?}"
    );
    assert!(done(&db, &collect, &target, None, Scope::All).await.ok);
    assert_eq!(marked().await.1, 0);
    clean(&target).await;
}

// Property (test `backup::verify_waits_for_room`, docs/spec/deploy.md#backup-verify step 4): with `bulk = pause`, or
// with free space minus the partition at or under the history guard, nothing is restored, no proof is written, and the
// step names what it waits for, the space in GB; with the guard 1 GB lower than that edge the same step runs. The
// command exits 1 on a wait. Source of truth: the governor row written here, and the free space of the disk as
// `system.disks` gives it, read here; the edge is set 1 GB away on each side, more than the writes of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_waits_for_room() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    // Written once: a `pause` row gives `pause` also once it is older than 30 s.
    row::upsert(db.postgres(), &at_guard(Disk::History, Bulk::Pause))
        .await
        .unwrap();
    let ended = verify::run(db.store(), &target, None, Scope::Next, &v())
        .await
        .unwrap();
    let Ended::Waits { wait, done } = ended.clone() else {
        panic!("{ended:?}")
    };
    assert_eq!(wait, Wait::Governor(Bulk::Pause));
    assert_eq!(shown(&db).await.1, Some(wait.to_string()));
    assert!(done.partitions.is_empty());
    let e = ended.into_doc().unwrap_err();
    assert_eq!(e.exit_code(), 1);
    assert!(e.to_string().contains("bulk = pause"), "{e}");

    let huge = Verify {
        disk_free_min: DiskFreeMin::Bytes(u64::MAX / 4),
        ..v()
    };
    let ended = with_go_ahead(
        &db,
        &collect,
        verify::run(db.store(), &target, None, Scope::Next, &huge),
    )
    .await
    .unwrap();
    let Ended::Waits {
        wait: Wait::Room { needs, .. },
        done,
    } = ended.clone()
    else {
        panic!("{ended:?}")
    };
    assert!(needs > 0 && done.partitions.is_empty());
    let text = ended.into_doc().unwrap_err().to_string();
    assert!(
        text.contains("verify waits: needs ") && text.contains(" GB above the history guard"),
        "{text}"
    );
    assert_eq!(scratch_tables(&db).await, 0);
    assert_eq!(proofs(&db).await, 0);

    // The edge: the history guard at free − needs ± 1 GB. `disk_free_min` is 3/5 of the guard.
    let free: u64 = db
        .clickhouse()
        .query("SELECT min(free_space) FROM system.disks WHERE name = 'default'")
        .fetch_one()
        .await
        .unwrap();
    let at = |guard: u64| Verify {
        disk_free_min: DiskFreeMin::Bytes(guard / 5 * 3),
        ..v()
    };
    let over = with_go_ahead(
        &db,
        &collect,
        verify::run(
            db.store(),
            &target,
            None,
            Scope::Next,
            &at(free - needs + 1_000_000_000),
        ),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            over,
            Ended::Waits {
                wait: Wait::Room { .. },
                ..
            }
        ),
        "{over:?}"
    );
    let under = done_with(&db, &collect, &target, &at(free - needs - 1_000_000_000)).await;
    assert!(under.ok && under.partitions.len() == 1, "{under:?}");
    clean(&target).await;
}

async fn done_with(db: &TempDb, collect: &CollectLock, target: &Target, v: &Verify) -> VerifyDoc {
    match with_go_ahead(
        db,
        collect,
        verify::run(db.store(), target, None, Scope::Next, v),
    )
    .await
    .unwrap()
    {
        Ended::Done(doc) => doc,
        Ended::Waits { wait, .. } => panic!("{wait}"),
    }
}

// Property (race): while a step holds the job lock `backup`, `backup run` waits for it, then exits 1 and names
// `backup verify` as the holder, with nothing written; `backup list` reads the target meanwhile and lists the backup
// once. Source of truth: the lock of the paused step, the target listing, and the error text of docs/spec/cli.md#backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_waits_while_verify_runs() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let (reached, at_pause) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let v = v();
    let step = with_go_ahead(
        &db,
        &collect,
        verify::run_with(
            db.store(),
            &target,
            None,
            Scope::Next,
            &v,
            Hooks::awaiting(Point::Restored, async move {
                reached.send(()).unwrap();
                let _ = released.await;
            }),
        ),
    );
    let during = async {
        at_pause.await.unwrap();
        let mut short = plan(t0 + 60);
        short.lock_wait = Duration::from_secs(1);
        let e = run(db.store(), &target, short).await.unwrap_err();
        let listed = list::page(&target, usize::MAX, None).await.unwrap();
        release.send(()).unwrap();
        (e, listed)
    };
    let (ended, (e, listed)) = tokio::join!(step, during);
    assert!(matches!(ended.unwrap(), Ended::Done(d) if d.ok));
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(
        e.to_string()
            .contains("busy: backup verify holds the job lock backup"),
        "{e}"
    );
    let ids: Vec<&str> = listed.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [first.id.as_str()]);
    assert_eq!(
        target.children("backups").await.unwrap(),
        std::slice::from_ref(&first.id)
    );
    clean(&target).await;
}

// Property (restricted): the SQL user `collect` cannot verify: its write of the named collection is refused before
// any RESTORE, so no proof row is written and no chain is marked (a failed collection write proves nothing about a
// chain). Source of truth: the grants of migration 0001 and backup_proof read here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_user_cannot_verify() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let collect = db.store_as("collect").await;
    let e = with_go_ahead(
        &db,
        &lock,
        verify::run(&collect, &target, None, Scope::Next, &v()),
    )
    .await
    .unwrap_err();
    assert!(
        e.to_string().contains("ACCESS_DENIED") || e.to_string().contains("Not enough privileges"),
        "{e}"
    );
    assert_eq!(proofs(&db).await, 0);
    clean(&target).await;
}

// Property (#1530, docs/spec/cli.md#doctor): with a backup target, `doctor` has a `backup` section: the kind of the
// target and never its URL, `last_ok_ms` of the newest manifest, and the cycle of `backup verify`; a failed proof of a
// piece that the newest backup names is a problem `backup.verify` whose fix is `backup run`, exit 3; once the next
// backup starts a new base for it the problem is gone and `last_failure_ms` stays. A file of the newest backup that is
// not at the target is a problem `backup.files`, a target that this installation may not write to a warning
// `backup.installation`, and so is `backup.manifest`: the manifest of an older backup that does not read, which the
// section leaves out, or of every one, and then it says that the target restores nothing. A target that cannot be read is a problem `backup`, and the rest of the document still comes.
// Each document validates against the committed schema.
// The failed proof is that of one byte changed in a data file of a piece, which passes RESTORE and count() and fails at
// its checksum: `result = 'fail'` with `chain_bad`, and `backup verify <id> --all` exits 3 while every other partition
// passes. The next `backup run` writes a new base for that partition and clears the mark; the next step proves the new
// piece first, and passes. Nothing is deleted at the target. Source of truth: the manifests at the target, the byte
// flipped here, `backup_proof`, and crates/store/schemas/doctor-1.json.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_reports_the_cycle() {
    use bigbrotr_store::ops::doctor::{Args, DoctorDoc, Severity, run_with};
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = started_before();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    let n = u64::try_from(m1.tables.len()).unwrap();
    let mut t = Cases::default();
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/schemas/doctor-1.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let doctor = |t: Option<Result<Target, bigbrotr_store::Error>>| {
        let (db, schema) = (&db, &schema);
        async move {
            let doc: DoctorDoc = run_with(
                db.store(),
                Args {
                    target: t,
                    ..Args::waiting(Duration::ZERO)
                },
            )
            .await
            .unwrap();
            let report = OpsReport::Doctor(Box::new(doc.clone()));
            let value: serde_json::Value = serde_json::from_str(&super::json(&report)).unwrap();
            assert_eq!(
                super::schema_errors(schema, schema, &value, "doctor"),
                Vec::<String>::new()
            );
            // A test names its target after its database. The path of a file in a piece has that name too, as the folder
            // of the tables.
            let shown = super::json(&report).replace(&format!("/data/{}/", db.name()), "/data/");
            assert!(
                !shown.contains(db.name()),
                "the URL of the target is never shown: {shown}"
            );
            (report.exit_code(), doc)
        }
    };

    t.case("doctor before any proof");
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    let b = doc.backup.clone().unwrap();
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(b.target, "s3");
    assert_eq!(b.last_ok_ms, Some(started(t0)));
    assert_eq!((b.verify.last_proven_ms, b.verify.unproven), (None, n));
    assert_eq!(
        (
            b.verify.cycle_done,
            b.verify.cycle_total,
            b.verify.last_failure_ms
        ),
        (0, n, None)
    );

    t.case("the proof of a piece with one byte changed");
    let bad = entry(&m1, "events", "202412").clone();
    let file = data_file(&target, &bad.piece).await;
    damage(&target, &file, |b| {
        let at = b.len() / 2;
        b[at] ^= 0xFF;
    })
    .await;
    let before = files(&target).await.len();
    let all = done(&db, &collect, &target, Some(&first.id), Scope::All).await;
    let p = of(&all, "events", "202412");
    t.ok(!p.ok && p.restored.is_none(), format!("{p:?}"));
    let detail = p.detail.as_deref().unwrap_or_default();
    t.ok(
        detail.starts_with(&format!("file: {file} ")),
        format!("{p:?}"),
    );
    t.eq(all.partitions.iter().filter(|p| !p.ok).count(), 1);
    t.ok(!all.ok, "the proof of the backup passed");
    t.eq(OpsReport::Backup(Report::Verify(all)).exit_code(), 3);
    t.eq(
        proof(&db, "events", "202412").await,
        Some(("fail".to_owned(), bad.piece.clone(), true)),
    );
    let after = files(&target).await.len();
    t.ok(
        after == before + 1,
        "more than PROOF.json changed at the target",
    );

    t.case("doctor after the failed proof");
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    let b = doc.backup.clone().unwrap();
    assert_eq!(code, 3, "{doc:?}");
    assert_eq!((b.verify.cycle_done, b.verify.cycle_total), (n - 1, n));
    assert_eq!((b.verify.last_proven_ms, b.verify.unproven), (None, 1));
    assert!(b.verify.last_failure_ms.is_some());
    let f = doc
        .findings
        .iter()
        .find(|f| f.key == "backup.verify")
        .unwrap();
    assert_eq!(f.severity, Severity::Problem);
    assert!(f.detail.contains("events/202412 (file: "), "{f:?}");
    assert!(f.fix[0].starts_with("bigbrotr backup run"), "{f:?}");

    t.case("the next backup");
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    t.eq(events.bases.as_slice(), ["202412"]);
    let new = entry(&manifest(&target, &second.id).await, "events", "202412").clone();
    t.ok(
        new.chain.is_empty() && new.piece != bad.piece,
        format!("{new:?}"),
    );
    let mark = proof(&db, "events", "202412").await.unwrap().2;
    t.ok(!mark, "the mark stays");

    t.case("doctor after the next backup");
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    assert_eq!(code, 0, "{doc:?}");
    assert!(
        doc.findings.iter().all(|f| !f.key.starts_with("backup")),
        "{doc:?}"
    );
    assert!(doc.backup.unwrap().verify.last_failure_ms.is_some());

    t.case("doctor with a file of the newest backup gone");
    let kept = target.get(&file).await.unwrap().unwrap();
    let of_new = data_file(&target, &new.piece).await;
    let good = target.get(&of_new).await.unwrap().unwrap();
    target.delete(&of_new).await.unwrap();
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    assert_eq!(code, 3, "{doc:?}");
    let f = doc.findings.iter().find(|f| f.key == "backup.files");
    let f = f.unwrap();
    assert!(f.detail.contains(&new.piece), "{f:?}");
    assert!(f.detail.contains("lacks 1 of its "), "{f:?}");
    assert!(f.fix[0].starts_with("bigbrotr backup run"), "{f:?}");
    target.put(&of_new, good).await.unwrap();
    // The piece of the first backup is damaged too, and the newest one does not name it.
    target.delete(&file).await.unwrap();
    assert_eq!(
        doctor(Some(Ok(super::backup::target(&db).await))).await.0,
        0
    );
    target.put(&file, kept).await.unwrap();

    t.case("doctor with a manifest that does not read");
    let path = format!("backups/{}/BACKUP.json", first.id);
    let whole = target.get(&path).await.unwrap().unwrap();
    target.put(&path, whole[1..].to_vec()).await.unwrap();
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    assert_eq!(code, 0, "{doc:?}");
    let f = doc.findings.iter().find(|f| f.key == "backup.manifest");
    let f = f.unwrap();
    assert_eq!(f.severity, Severity::Warning);
    assert!(
        f.detail.contains(&path) && f.fix[0].contains(&first.id),
        "{f:?}"
    );
    assert!(
        f.detail.contains("Every command goes on with the others"),
        "{f:?}"
    );
    assert_eq!(doc.backup.unwrap().last_ok_ms, Some(started(t0 + 60)));

    t.case("doctor with no manifest that reads");
    let newest = format!("backups/{}/BACKUP.json", second.id);
    let of_newest = target.get(&newest).await.unwrap().unwrap();
    target.put(&newest, of_newest[1..].to_vec()).await.unwrap();
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    assert_eq!(code, 0, "{doc:?}");
    let f = doc.findings.iter().find(|f| f.key == "backup.manifest");
    let f = f.unwrap();
    assert!(f.detail.contains("the target restores nothing"), "{f:?}");
    assert!(f.detail.contains(&newest), "{f:?}");
    assert!(f.fix[0].starts_with("bigbrotr backup run: "), "{f:?}");
    assert_eq!(doc.backup.unwrap().last_ok_ms, None);
    target.put(&newest, of_newest).await.unwrap();
    target.put(&path, whole).await.unwrap();

    t.case("doctor on a target that lost its installation");
    let own = target.get("INSTALLATION.json").await.unwrap().unwrap();
    target
        .put("INSTALLATION.json", b"{}".to_vec())
        .await
        .unwrap();
    let (code, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    assert_eq!(code, 0, "{doc:?}");
    let f = doc
        .findings
        .iter()
        .find(|f| f.key == "backup.installation")
        .unwrap();
    assert_eq!(f.severity, Severity::Warning);
    assert!(f.detail.contains("INSTALLATION.json is gone"), "{f:?}");
    assert!(f.fix[0].contains("--take-over"), "{f:?}");
    assert_eq!(doc.backup.unwrap().last_ok_ms, None);
    target.put("INSTALLATION.json", own).await.unwrap();

    t.case("the next proof");
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    let p = &doc.partitions[0];
    t.eq(
        (p.table.as_str(), p.partition.as_str(), p.piece.as_str()),
        ("events", "202412", new.piece.as_str()),
    );
    t.ok(p.ok && doc.ok, format!("{doc:?}"));
    let (_, doc) = doctor(Some(Ok(super::backup::target(&db).await))).await;
    let b = doc.backup.unwrap();
    // The other partitions were proven on the first backup alone.
    assert_eq!(
        (b.last_ok_ms, b.verify.last_proven_ms, b.verify.unproven),
        (Some(started(t0 + 60)), Some(started(t0)), 0)
    );

    t.case("a target that cannot be read");
    let unreadable = Target::parse("s3://bb/x?endpoint=http://127.0.0.1:1", || {
        Err(bigbrotr_store::Error::BackupFailed {
            detail: "the credentials file cannot be read".to_owned(),
            fix: String::new(),
        })
    });
    let (code, doc) = doctor(Some(unreadable)).await;
    assert_eq!(code, 3, "{doc:?}");
    assert_eq!(doc.backup.unwrap().target, "unknown");
    let f = doc.findings.iter().find(|f| f.key == "backup").unwrap();
    assert!(
        f.detail.starts_with("the backup target cannot be read"),
        "{f:?}"
    );
    assert!(doc.invariants.is_some());
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup, step 1): a piece of the second day is damaged at the target and fails its
// proof, the others pass, and no verify runs on the third day. 40 days after the first one a run that keeps no day before
// its own takes the backup of the third day; the first one, the last proven one of the damaged month, and the second one,
// the last proven one of the others, stay, and the month restores from the first. The proof of the newest backup lets both
// go, and it stays as the last proven one beside the next. `status` shows the first one as the last proven one all the
// while. Source of truth: the days and the damage written here, the rows counted by hand, ClickHouse's RESTORE, and the
// ids at the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_proven_backup_stays() {
    const DAY: i64 = 86_400;
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let t0 = started_before() - 50 * DAY;
    let day = async |n: i64| {
        insert(&db, DEC, 2, 9_000 + 10 * u64::try_from(n).unwrap()).await;
        let at = t0 + n * DAY;
        let run_of = if n < 40 { plan(at) } else { today_alone(at) };
        run(db.store(), &target, run_of).await.unwrap()
    };
    let ids = async || -> Vec<String> {
        let all = all_manifests(&target).await;
        all.into_iter().map(|m| m.id).collect()
    };
    let first = day(0).await;
    assert!(done(&db, &collect, &target, None, Scope::All).await.ok);
    assert_eq!(shown(&db).await.0.proven_ms(), Some(started(t0)));

    let second = day(1).await;
    let piece = entry(&manifest(&target, &second.id).await, "events", "202412").clone();
    assert_eq!(piece.chain.len(), 1, "{piece:?}");
    let file = data_file(&target, &piece.piece).await;
    damage(&target, &file, |b| {
        let at = b.len() / 2;
        b[at] ^= 0xFF;
    })
    .await;
    assert!(!done(&db, &collect, &target, None, Scope::All).await.ok);
    let third = day(2).await;
    assert_eq!(ids().await, [&*first.id, &*second.id, &*third.id]);

    let late = day(40).await;
    assert_eq!(late.expiry_after.backups, 1, "{late:?}");
    assert_eq!(ids().await, [&*first.id, &*second.id, &*late.id]);
    let good = entry(&manifest(&target, &first.id).await, "events", "202412").clone();
    // 20 events of the seed and the 2 rows of the first day.
    assert_eq!(good.rows, 22);
    assert_eq!(restored(&db, &good.piece, "r_first").await, 22);
    let (cycle, _) = shown(&db).await;
    assert_eq!((cycle.unproven, cycle.proven_ms()), (0, Some(started(t0))));

    assert!(done(&db, &collect, &target, None, Scope::All).await.ok);
    let (cycle, _) = shown(&db).await;
    assert_eq!(cycle.proven_ms(), Some(started(t0 + 40 * DAY)));
    let last = day(41).await;
    assert_eq!(ids().await, [&*late.id, &*last.id]);
    clean(&target).await;
}

// Property (docs/spec/flow.md#alerts, `BackupLate`): the largest partition has no room on the disk and its data is gone
// at the target, while the daily backups and proofs of the others end well: no failed proof, no bad chain. It is counted
// from the first backup that names it, 34 days ago, by the backup and by the verify, and `doctor` has a problem with the
// way to its cause; one whose last proof is on a backup of 34 days ago is counted too, until its next proof. Source of
// truth: the times of the backups and the size that this test writes, more than any disk holds, the files it deletes,
// and the 33 days of that rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partition_never_proven_is_late() {
    use bigbrotr_store::ops::doctor::{Args, Finding, Severity, run_with};
    const DAY: i64 = 86_400;
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    seed(&db).await;
    let facts = async || {
        let facts = c.backup_facts(std::time::SystemTime::now()).await.unwrap();
        assert_eq!(facts.bad_chains, 0);
        let cycle = facts.cycle.unwrap();
        (cycle.late, cycle.unproven, cycle.oldest_ms)
    };
    let of_doctor = async || -> Vec<Finding> {
        let args = Args {
            target: Some(Ok(super::backup::target(&db).await)),
            ..Args::waiting(Duration::ZERO)
        };
        let doc = run_with(db.store(), args).await.unwrap();
        let of_backup = |f: &Finding| f.key.starts_with("backup");
        doc.findings.into_iter().filter(of_backup).collect()
    };
    let hour = Verify {
        time: Duration::from_secs(3_600),
        ..v()
    };

    let now = start() - 3_600;
    let old = now - 34 * DAY;
    // Writes the size of the largest partition into the manifest of a backup, and gives its piece there.
    let has_no_room = async |id: &str| {
        let mut m = manifest(&target, id).await;
        let large = m.tables.iter_mut().find(|e| e.table == "events").unwrap();
        large.bytes = 100_000_000_000_000_000;
        let (name, piece) = (
            format!("{}/{}", large.table, large.partition),
            large.piece.clone(),
        );
        let path = format!("backups/{id}/BACKUP.json");
        let bytes = serde_json::to_vec(&m).unwrap();
        target.put(&path, bytes).await.unwrap();
        (name, piece)
    };

    let first = run(db.store(), &target, plan(old)).await.unwrap();
    let n = manifest(&target, &first.id).await.tables.len();
    let n = u64::try_from(n).unwrap();
    assert_eq!(facts().await, (n, n, started(old)));
    let (name, piece) = has_no_room(&first.id).await;
    target.remove(&format!("{piece}/data")).await.unwrap();

    for (day, late) in [(34, n), (1, 1), (0, 1)] {
        if day < 34 {
            let new = run(db.store(), &target, plan(now - day * DAY))
                .await
                .unwrap();
            has_no_room(&new.id).await;
            // A cycle went by: the others have their proof on this backup.
            let turns = "UPDATE backup_proof SET ok_backup = $1";
            db.postgres().execute(turns, &[&new.id]).await.unwrap();
        }
        let doc = done_with(&db, &collect, &target, &hour).await;
        assert!(doc.ok && doc.no_room.len() == 1, "{doc:?}");
        // On day 34 the proofs of the others are of a backup as old as that.
        assert_eq!(facts().await, (late, 1, started(old)), "day {day}");
        assert!(shown(&db).await.1.unwrap().starts_with(&name));
    }
    let [late] = &of_doctor().await[..] else {
        panic!("one problem of the backup")
    };
    assert_eq!(
        (late.key.as_str(), late.severity, late.detail.as_str()),
        (
            "backup.proven",
            Severity::Problem,
            "1 partition of the backup has had no passed proof for 34 days"
        )
    );
    assert!(
        late.fix[0].starts_with("bigbrotr status backup"),
        "{late:?}"
    );
    clean(&target).await;
}

// Property: an id or a tag that names no backup is not found: exit 4, an error that names it and the command that lists
// the backups, with no proof row and no scratch schema; a tag of two backups names the newer one, as in `restore`.
// Source of truth: docs/spec/cli.md#exit-codes (4: not found), the ids of the two backups made here, and
// `backup_proof`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_names_its_backup() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    seed(&db).await;
    let mut ids = Vec::new();
    for at in [start(), start() + 60] {
        let tagged = bigbrotr_store::ops::backup::Run {
            tag: Some("pre-0.3.0".to_owned()),
            ..plan(at)
        };
        ids.push(run(db.store(), &target, tagged).await.unwrap().id);
    }
    for id in ["2020-01-01T0000Z", "pre-0.2.0"] {
        let e = verify::run(db.store(), &target, Some(id), Scope::Next, &v())
            .await
            .unwrap_err();
        assert_eq!(e.exit_code(), 4, "{e}");
        let Error::BackupNotFound { detail, fix } = &e else {
            panic!("{e}")
        };
        assert!(
            detail.starts_with(&format!("no complete backup {id} at s3://")),
            "{detail}"
        );
        assert_eq!(fix, "bigbrotr backup list names the complete backups");
    }
    assert_eq!(proofs(&db).await, 0);
    assert!(!scratch_schema(&db).await);

    let collect = db.store().collect_lock().await.unwrap();
    let doc = done(&db, &collect, &target, Some("pre-0.3.0"), Scope::Next).await;
    assert_eq!(doc.backup, ids[1], "the newer of {ids:?}");
    clean(&target).await;
}

/// The key of the schema lock as #624 names it, 0x6262736368656d61 ("bbschema").
const SCHEMA_LOCK: i64 = 0x6262_7363_6865_6d61;

// Property (must-fix 1 of the review of PR #2054 at a3b18946): the fence of the live `batch`
// (migrations/postgres/0001_record.sql) does not act on the copy of `batch` that the PostgreSQL proof of
// `backup verify` loads into its scratch schema, which the same migrations make. So a good backup passes `pg:batch`
// while another session holds the schema lock in exclusive mode, as a `migrate` that applies. The copy never asks for
// that lock in any mode: beside the hold a try would be refused and a wait would hang; so a verify never holds a
// `migrate` off either. Hostile: the exclusive hold through the whole verify. Source of truth: the `batch` rows that
// the writer wrote, counted by SQL; the manifest of the backup; the `backup_proof` row of `pg:batch`; the hold of the
// test, still its own at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_beside_an_exclusive_schema_hold() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let batch: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert!(batch > 0, "a copy with rows, so a row trigger fires");
    let backup = run(db.store(), &target, plan(start())).await.unwrap();
    let (hold, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let held: bool = hold
        .query_one("SELECT pg_try_advisory_lock($1)", &[&SCHEMA_LOCK])
        .await
        .unwrap()
        .get(0);
    assert!(held);
    let doc = done(&db, &collect, &target, Some(&backup.id), Scope::Next).await;
    let copy = doc.postgres.iter().find(|p| p.table == "batch").unwrap();
    assert!(copy.ok && doc.ok, "{doc:?}");
    assert_eq!(copy.rows, u64::try_from(batch).unwrap());
    assert_eq!(copy.loaded, Some(copy.rows));
    assert_eq!(
        proof(&db, "pg:batch", "").await.map(|p| p.0),
        Some("ok".to_owned())
    );
    let released: bool = hold
        .query_one("SELECT pg_advisory_unlock($1)", &[&SCHEMA_LOCK])
        .await
        .unwrap()
        .get(0);
    assert!(released, "the hold was the test's to the end");
    clean(&target).await;
}

/// The `ended` of the job row `backup` that the command `by` wrote last.
async fn ended_by(db: &TempDb, by: &str) -> std::time::SystemTime {
    db.postgres()
        .query_one(
            "SELECT ended FROM job WHERE name = 'backup' AND args ->> 'by' = $1 ORDER BY id DESC LIMIT 1",
            &[&by],
        )
        .await
        .unwrap()
        .get(0)
}

// Property (docs/spec/flow.md#alerts, `BackupLate` and `BackupVerifyFailed`): `Coordination::backup_facts` on the rows
// that real commands write. A target with no backup yet gives the first sight alone, a run gives its end, and a run
// that fails keeps the end of the run before it. A verify that finds a damaged piece gives one bad chain; its own
// job row, `done` and newer, is no backup. The next run ends the marks: of a partition by a new base, of a month that
// left the record since its failed proof, and of a PostgreSQL file by the new file. Source of truth: the commands run
// here, the bytes flipped at the target, the month dropped here, and the job rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_facts_of_real_runs() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let seen = std::time::UNIX_EPOCH + Duration::from_secs(1_796_774_400);
    assert!(c.backup_target_seen(seen).await.unwrap());
    let t0 = started_before();
    // No verify passes, so the oldest proof counts from the first backup, once there is one.
    let facts = |done_at: Option<_>, bad_chains| {
        let facts = BackupFacts {
            done_at,
            target_at: Some(seen),
            began_ms: None,
            moved_ms: None,
            bad_chains,
            record_bad: 0,
            cycle: None,
        };
        (facts, done_at.map(|_| started(t0)))
    };
    let read = async || {
        let now = std::time::SystemTime::now();
        let mut facts = c.backup_facts(now).await.unwrap();
        let cycle = facts.cycle.take();
        (facts, cycle.map(|c| c.oldest_ms))
    };
    assert_eq!(read().await, facts(None, 0));

    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let first_end = ended_by(&db, "backup run").await;
    assert_eq!(read().await, facts(Some(first_end), 0));
    assert!(!c.backup_target_seen(seen).await.unwrap());

    let m = manifest(&target, &first.id).await;
    let job = m.postgres.iter().find(|f| f.table == "job").unwrap();
    let mut bad = vec![format!("backups/{}/{}", first.id, job.file)];
    for partition in ["202411", "202412"] {
        bad.push(data_file(&target, &entry(&m, "events", partition).piece).await);
    }
    for file in &bad {
        damage(&target, file, |b| {
            let at = b.len() / 2;
            b[at] ^= 0xFF;
        })
        .await;
    }
    let doc = done(&db, &collect, &target, Some(&first.id), Scope::All).await;
    assert!(!doc.ok);
    assert!(ended_by(&db, "backup verify").await > first_end);
    // `status` shows the same of the rows as the verify itself.
    let shown = c.backup_status(std::time::SystemTime::now()).await.unwrap();
    assert_eq!(shown.last_ok, Some((first_end, Some(first.id.clone()))));
    let cycle = shown.cycle.unwrap();
    assert_eq!(
        (cycle.cycle, cycle.done, cycle.total),
        (doc.cycle, doc.cycle_done, doc.cycle_total)
    );
    assert_eq!(shown.failures, 3);
    let failed: Vec<_> = shown
        .failed
        .iter()
        .map(|f| (f.tbl.as_str(), f.partition.as_str(), f.backup.as_str()))
        .collect();
    for name in [("events", "202411"), ("events", "202412"), ("pg:job", "")] {
        assert!(failed.contains(&(name.0, name.1, &first.id)), "{failed:?}");
    }
    assert_eq!(read().await, facts(Some(first_end), 3));

    // A run fails: the file of its target goes while it runs.
    let of_target = "INSTALLATION.json";
    let own = target.get(of_target).await.unwrap().unwrap();
    let gone = Hooks::awaiting(backup::Point::Checked, async {
        target.delete(of_target).await.unwrap();
    });
    let failed = run_with(db.store(), &target, plan(t0 + 60), gone).await;
    assert_eq!(failed.unwrap_err().exit_code(), 1);
    target.put(of_target, own).await.unwrap();
    assert!(ended_by(&db, "backup run").await > first_end);
    assert_eq!(read().await, facts(Some(first_end), 3));

    db.clickhouse()
        .query("ALTER TABLE events DROP PARTITION ID '202411'")
        .execute()
        .await
        .unwrap();
    run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let second_end = ended_by(&db, "backup run").await;
    assert_eq!(read().await, facts(Some(second_end), 0));
    // `status` ends the damage with the marks, as the alert does, and the month that left is not proven again.
    let failures = async || {
        let now = std::time::SystemTime::now();
        let shown = c.backup_status(now).await.unwrap();
        (shown.failures, shown.last_failure.is_some())
    };
    let of_run = failures().await;
    assert!(done(&db, &collect, &target, None, Scope::All).await.ok);
    assert_eq!([of_run, failures().await], [(0, false); 2]);
    clean(&target).await;
}

// Property (test `backup::verify_all_goes_on`): `backup verify <id> --all` stopped after 2 of 5 partitions ends with
// exit 130, says 2 and that their proofs stay, and leaves those two rows of `backup_proof`; the same command then
// proves the 3 others first, then those 2 again, the older proof first, and is whole. The step that was stopped in the
// middle (its partition restored, not yet counted) leaves no proof and no table once the next run has ended. Source of
// truth: docs/spec/deploy.md#backup-verify (step 2, the order), docs/spec/cli.md#output (`stop`), the rows of
// `backup_proof`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_all_goes_on() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    insert(&db, OCT, 3, 0).await;
    insert(&db, NOV, 3, 10).await;
    let backup = run(db.store(), &target, plan(start())).await.unwrap();
    let mut m = manifest(&target, &backup.id).await;
    // The five partitions of the box: the months of `events` and `presence_changes`, and one more.
    let of_events = |t: &str| t == "events" || t == "presence_changes";
    let one = m.tables.iter().position(|e| !of_events(&e.table)).unwrap();
    let mut i = 0;
    m.tables.retain(|e| {
        let kept = of_events(&e.table) || i == one;
        i += 1;
        kept
    });
    assert_eq!(m.tables.len(), 5);
    let path = format!("backups/{}/BACKUP.json", backup.id);
    let bytes = serde_json::to_vec(&m).unwrap();
    target.put(&path, bytes).await.unwrap();

    let (reached, stop) = oneshot::channel();
    let e = with_go_ahead(
        &db,
        &collect,
        verify::run_until(
            db.store(),
            &target,
            Some(&backup.id),
            Scope::All,
            &v(),
            Hooks::awaiting(Point::Proven(2), async move {
                reached.send(()).unwrap();
                std::future::pending::<()>().await;
            }),
            async { stop.await.unwrap() },
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(e.exit_code(), 130, "{e}");
    assert!(
        e.to_string().contains(&format!(
            "this run proved 2 partitions of backup {}",
            backup.id
        )),
        "{e}"
    );
    let first: Vec<(String, String)> = db
        .postgres()
        .query(
            "SELECT tbl, partition FROM backup_proof WHERE result = 'ok' ORDER BY proven_at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(first.len(), 2);

    let doc = done(&db, &collect, &target, Some(&backup.id), Scope::All).await;
    assert!(doc.ok, "{doc:?}");
    let order: Vec<(String, String)> = doc
        .partitions
        .iter()
        .map(|p| (p.table.clone(), p.partition.clone()))
        .collect();
    assert_eq!(order.len(), 5);
    assert!(order[..3].iter().all(|p| !first.contains(p)), "{order:?}");
    assert_eq!(order[3..], first);
    assert_eq!(scratch_tables(&db).await, 0);
    clean(&target).await;
}

// Property: a verify that is stopped inside the transaction of its PostgreSQL proof ends its `job` row as failed with the
// text of the command, and nothing of the transaction stays. Another session makes the scratch schema first, so the
// proof waits for it at a known place. Source of truth: the row as `status backup` reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verify_stopped_in_its_transaction_ends_its_row() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    insert(&db, NOV, 3, 0).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let other = db.postgres_beside().await;
    let made = format!("BEGIN; CREATE SCHEMA {}", verify::PG_SCRATCH);
    other.batch_execute(&made).await.unwrap();
    let stop = async {
        let waits = "SELECT EXISTS (SELECT FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock')";
        let waiting = async || -> bool {
            let row = db.postgres().query_one(waits, &[]).await;
            row.unwrap().get(0)
        };
        while !waiting().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        other.batch_execute("ROLLBACK").await.unwrap();
    };
    let how = v();
    let work = verify::run_until(
        db.store(),
        &target,
        None,
        Scope::Next,
        &how,
        Hooks::default(),
        stop,
    );
    let e = Box::pin(with_go_ahead(&db, &collect, work))
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 130, "{e}");
    let status = Coordination::connect(&db.postgres_url()).await.unwrap();
    let status = status.backup_status(SystemTime::now()).await.unwrap();
    let of = |r: &&BackupRun| r.by == job::BACKUP_VERIFY;
    let runs: Vec<&BackupRun> = status.runs.iter().filter(of).collect();
    let [run] = runs[..] else { panic!("{runs:?}") };
    assert_eq!(
        (run.state, run.ended.is_some()),
        (State::Failed, true),
        "{run:?}"
    );
    let error = run.error.as_deref().unwrap();
    assert!(error.contains("this run proved"), "{error}");
    assert!(!scratch_schema(&db).await);
    clean(&target).await;
}

/// The PostgreSQL URL of `db` through a proxy that reads the messages of its clients, and the bytes of the largest
/// message of rows (`CopyData`) that a client sent.
async fn metered(db: &TempDb) -> (String, Arc<AtomicU32>) {
    let url = db.postgres_url();
    let (login, rest) = url.rsplit_once('@').unwrap();
    let (server, database) = rest.split_once('/').unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let through = format!("{login}@{}/{database}", listener.local_addr().unwrap());
    let largest = Arc::new(AtomicU32::new(0));
    let (server, seen) = (server.to_owned(), Arc::clone(&largest));
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = TcpStream::connect(&server).await.unwrap();
            let (mut asks, mut hears) = client.into_split();
            let (mut answers, mut takes) = server.into_split();
            tokio::spawn(async move { tokio::io::copy(&mut answers, &mut hears).await });
            let seen = Arc::clone(&seen);
            tokio::spawn(async move { requests(&mut asks, &mut takes, &seen).await });
        }
    });
    (through, largest)
}

/// Hands on what a client of PostgreSQL sends, message by message: a byte for the kind, which the first has not, and the
/// length of the rest, its own 4 bytes in it.
async fn requests(
    client: &mut OwnedReadHalf,
    server: &mut OwnedWriteHalf,
    largest: &AtomicU32,
) -> std::io::Result<()> {
    let mut kind = None;
    loop {
        let length = client.read_u32().await?;
        if let Some(kind) = kind {
            if kind == b'd' {
                largest.fetch_max(length - 4, Ordering::SeqCst);
            }
            server.write_u8(kind).await?;
        }
        server.write_u32(length).await?;
        let mut rest = (&mut *client).take(u64::from(length - 4));
        tokio::io::copy(&mut rest, server).await?;
        kind = Some(client.read_u8().await?);
    }
}

// Property (#2774): the copy of a PostgreSQL table, its proof and its restore hold a part of its text in memory, not the
// whole table: maintain, which makes the first two, has 64 MiB, and PostgreSQL takes a message of rows whole into the
// memory of its session. Of `refetch` with 150,000 rows, about 13 MB of text, each file at the target holds at most 4 MiB
// and one row, and so does the largest message that the proof and the restore send. Both load every row, and a changed
// byte of the last file fails `refetch` alone, by its BLAKE3. Source of truth: the rows written here, the bytes at the
// target, and the messages to PostgreSQL, whose form is that of its protocol, version 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_table_is_copied_in_parts() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    seed(&db).await;
    let rows = 150_000_i32;
    let sql = "INSERT INTO refetch (job, id, relays) SELECT 1, sha256(g::text::bytea), ARRAY[1, 2, 3, 4, 5, 6, 7, 8] \
               FROM generate_series(1, $1) g";
    db.postgres().execute(sql, &[&rows]).await.unwrap();

    let backup = run(db.store(), &target, plan(start())).await.unwrap();
    let folder = format!("backups/{}/postgres", backup.id);
    let there = target.files(&folder).await.unwrap();
    let mut files: Vec<_> = there
        .iter()
        .filter(|(path, _)| path.contains("/refetch.copy.zst"))
        .collect();
    files.sort_by_key(|(path, _)| path.len());
    assert!(files.len() > 3, "{files:?}");
    let (mut text, mut row) = (Vec::new(), 0);
    for (path, _) in &files {
        let part = target.get(path).await.unwrap().unwrap();
        let part = zstd::decode_all(part.as_slice()).unwrap();
        row = row.max(
            part.split_inclusive(|b| *b == b'\n')
                .map(<[u8]>::len)
                .max()
                .unwrap(),
        );
        text.push(part.len());
    }
    let most = (4 << 20) + row;
    assert!(
        row < 200 && text.iter().all(|bytes| *bytes <= most),
        "{text:?}"
    );

    let (url, largest) = metered(&db).await;
    let store = db.store_on("bigbrotr", &url).await;
    let plan = v();
    let proof = verify::run(&store, &target, Some(&backup.id), Scope::Next, &plan);
    let Ended::Done(doc) = with_go_ahead(&db, &collect, proof).await.unwrap() else {
        panic!("the proof waits");
    };
    let sent = usize::try_from(largest.load(Ordering::SeqCst)).unwrap();
    assert!(
        sent > 1 << 20 && sent <= most,
        "{sent} bytes in a message of the proof"
    );
    let proof = doc.postgres.iter().find(|p| p.table == "refetch").unwrap();
    let rows = u64::try_from(rows).unwrap();
    assert_eq!((proof.rows, proof.loaded), (rows, Some(rows)), "{doc:?}");
    assert!(doc.ok, "{doc:?}");

    let other = TempDb::unmigrated().await;
    let (url, largest) = metered(&other).await;
    let store = other.store_on("bigbrotr", &url).await;
    let doc = Box::pin(through(&other, &store, &target, &backup.id)).await;
    assert!(doc.unwrap().ok);
    let sent = usize::try_from(largest.load(Ordering::SeqCst)).unwrap();
    assert!(
        sent > 1 << 20 && sent <= most,
        "{sent} bytes in a message of the restore"
    );
    let sql = "SELECT count(*) FROM refetch";
    let there: i64 = other.postgres().query_one(sql, &[]).await.unwrap().get(0);
    assert_eq!(u64::try_from(there).unwrap(), rows);

    let (last, _) = files.last().unwrap();
    damage(&target, last, |b| b.push(0)).await;
    let doc = done(&db, &collect, &target, Some(&backup.id), Scope::Next).await;
    let bad: Vec<_> = doc.postgres.iter().filter(|p| !p.ok).collect();
    let [bad] = &bad[..] else {
        panic!("{doc:?}");
    };
    let detail = bad.detail.as_deref().unwrap();
    assert!(
        bad.table == "refetch" && detail.starts_with("blake3: "),
        "{bad:?}"
    );
    clean(&target).await;
}
