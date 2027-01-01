//! `backup verify` against the service s3 of compose.yaml and the engines (docs/spec/deploy.md#backup-verify). The
//! truths: the record written here, the manifests at the target, damage planted in the files of a piece with the
//! target's own reads and writes, the `governor` row written here, and `system.parts` and `system.tables` read during
//! and after a step.

use std::time::Duration;

use bigbrotr_replay::fixtures::synthetic_at;

use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::backup::run;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, Ended, SAMPLE, Scope, Verify, VerifyDoc};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::testkit::TempDb;

use super::backup::{DEC, NOV, clean, entry, files, insert, manifest, plan, start, target};
use super::governor::with_go_ahead;
use super::record;

/// 2024-10-01 UTC.
const OCT: u64 = 1_727_740_800;

/// A record as collect writes it with 20 signed events in each of 2024-10, 2024-11 and 2024-12: three partitions of
/// `events` and of `copy_changes`.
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
    let relay = format!("backups/{}/postgres/relay_url.copy.zst", second.id);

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
            "pg:relay_url",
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
        if table == "pg:relay_url" {
            // `relay_url` fails its BLAKE3 and loads nothing; the one table with rows whose foreign key names `relay_url`
            // (docs/spec/data.md#postgresql) fails with it, as a restore of this backup would:
            // `relay_state_log`, which holds the entry of each listed URL (reason `listed`, docs/spec/data.md#relays).
            let bad: Vec<_> = doc.postgres.iter().filter(|p| !p.ok).collect();
            let names: Vec<&str> = bad.iter().map(|p| p.table.as_str()).collect();
            assert_eq!(names, ["relay_state_log", "relay_url"], "{path}: {doc:?}");
            assert!(bad.iter().all(|p| p.loaded.is_none()), "{bad:?}");
            assert!(
                bad[1].detail.as_deref().unwrap().starts_with(step),
                "{bad:?}"
            );
            let detail = bad[0].detail.as_deref().unwrap();
            assert!(
                detail.starts_with("load: ") && detail.contains("foreign key"),
                "{detail}"
            );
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
