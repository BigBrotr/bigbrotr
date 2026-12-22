//! `backup list` against the service s3 of compose.yaml (docs/spec/cli.md#backup). The truths: the manifests and the
//! files at the target, read with the target's own reads, and the `backup_proof` rows written here.

use std::collections::BTreeSet;

use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::backup::list::{self, ListDoc};
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::{Point, Report, run, run_with};
use bigbrotr_store::ops::{Marks, OpsReport};
use bigbrotr_store::testkit::TempDb;
use tokio::sync::oneshot;

use super::backup::{DEC, NOV, clean, files, insert, manifest, plan, start, target};

/// Writes a passed proof of `table`/`partition` on `piece`.
async fn proven(db: &TempDb, table: &str, partition: &str, piece: &str) {
    db.postgres()
        .execute(
            "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result) \
             VALUES ($1, $2, 'x', $3, 1, now(), 'ok')",
            &[&table, &partition, &piece],
        )
        .await
        .unwrap();
}

/// The bytes at the target of the files that backup `id` wrote: its pieces and its folder, the manifest aside.
async fn written(files: &[(String, Vec<u8>)], id: &str) -> u64 {
    files
        .iter()
        .filter(|(p, _)| {
            (p.starts_with("pieces/") && p.split('/').nth(3) == Some(id))
                || (p.starts_with(&format!("backups/{id}/")) && !p.ends_with("/BACKUP.json"))
        })
        .map(|(_, b)| u64::try_from(b.len()).unwrap())
        .sum()
}

fn pieces(m: &Manifest) -> BTreeSet<&str> {
    m.tables.iter().map(|e| e.piece.as_str()).collect()
}

// Property (test `backup::list_reads_manifests`): after two backups, one backup interrupted before its manifest and a
// folder that is no backup, `backup list --json` gives the two complete ones, newest first, with `pieces`,
// `pieces_shared` and `partitions` as their manifests name them, `bytes_written` equal to the bytes of the files each
// wrote at the target, and `verified_partitions` from the passed proofs on the pieces each names; a damaged
// `BACKUP.json` ends the command with exit 1. Source of truth: the manifests and files at the target, and the proofs
// written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_reads_manifests() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 4, 0).await;
    insert(&db, DEC, 4, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    insert(&db, DEC, 2, 100).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    // A third backup killed between its pieces and its manifest.
    let (tx, rx) = oneshot::channel();
    let killed = run_with(
        db.store(),
        &target,
        plan(t0 + 120),
        Hooks::awaiting(Point::Checked, async move {
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }),
    );
    tokio::select! {
        ended = killed => panic!("the backup ended: {ended:?}"),
        _ = rx => {}
    }
    target
        .put("backups/notes/readme.txt", b"not a backup".to_vec())
        .await
        .unwrap();

    let (m1, m2) = (
        manifest(&target, &first.id).await,
        manifest(&target, &second.id).await,
    );
    let dec2 = m2
        .tables
        .iter()
        .find(|e| e.table == "events" && e.partition == "202412")
        .unwrap();
    let nov = m2
        .tables
        .iter()
        .find(|e| e.table == "events" && e.partition == "202411")
        .unwrap();
    assert!(dec2.piece.ends_with(&second.id) && nov.piece.ends_with(&first.id));
    proven(&db, "events", "202412", &dec2.piece).await;
    proven(&db, "events", "202411", &nov.piece).await;
    // A proof of another piece counts for no backup that names a different one.
    proven(&db, "sightings", "202412", "pieces/sightings/202412/other").await;

    let doc: ListDoc = list::run(db.store(), &target).await.unwrap();
    let all = files(&target).await;
    let ids: Vec<&str> = doc.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [second.id.as_str(), first.id.as_str()]);
    for (item, m, verified) in [(&doc.items[0], &m2, 2), (&doc.items[1], &m1, 1)] {
        let named = pieces(m);
        let shared = named
            .iter()
            .filter(|p| !p.ends_with(&format!("/{}", m.id)))
            .count();
        assert_eq!(item.pieces, u64::try_from(named.len()).unwrap());
        assert_eq!(item.pieces_shared, u64::try_from(shared).unwrap());
        assert_eq!(item.partitions, u64::try_from(m.tables.len()).unwrap());
        assert_eq!(item.verified_partitions, verified, "{item:?}");
        assert_eq!(item.bytes_written, written(&all, &m.id).await, "{item:?}");
        assert_eq!(item.bytes_written, m.bytes_written);
    }
    assert!(doc.items[0].pieces_shared > 0 && doc.items[1].pieces_shared == 0);
    let report = OpsReport::Backup(Report::List(doc));
    assert_eq!(report.exit_code(), 0);
    let json: serde_json::Value = serde_json::from_str(&super::json(&report)).unwrap();
    assert_eq!(json["format"], "bigbrotr.backup.list/1");
    assert_eq!(json["next"], serde_json::Value::Null);
    let OpsReport::Backup(backup) = &report else {
        unreachable!()
    };
    let text = backup.render(Marks::PIPE);
    assert!(text.starts_with("backups at s3://"), "{text}");

    target
        .put(
            &format!("backups/{}/BACKUP.json", first.id),
            b"{\"format\":".to_vec(),
        )
        .await
        .unwrap();
    let e = list::run(db.store(), &target).await.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(
        e.to_string()
            .contains(&format!("backups/{}/BACKUP.json", first.id)),
        "{e}"
    );
    target.remove("backups/notes").await.unwrap();
    clean(&target).await;
}
