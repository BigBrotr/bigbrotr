//! `backup list` against the service s3 of compose.yaml (docs/spec/cli.md#backup). The truths: the manifests and the
//! files at the target, read with the target's own reads, and the `backup_proof` rows written here.

use std::collections::BTreeSet;

use bigbrotr_store::ops::backup::list::{self, ListDoc, NOT_ITS_CURSOR};
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::{Point, Report, run, run_with};
use bigbrotr_store::ops::{Hooks, OpsReport};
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

    let doc: ListDoc = list::page(db.store(), &target, usize::MAX, None)
        .await
        .unwrap();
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
    // With no flag of the page, the page of the command is that list.
    let page = list::page(db.store(), &target, 100, None).await.unwrap();
    assert_eq!(page, doc);
    let report = OpsReport::Backup(Report::List(doc));
    assert_eq!(report.exit_code(), 0);
    let json: serde_json::Value = serde_json::from_str(&super::json(&report)).unwrap();
    assert_eq!(json["format"], "bigbrotr.backups/1");
    assert_eq!(json["next"], serde_json::Value::Null);

    target
        .put(
            &format!("backups/{}/BACKUP.json", first.id),
            b"{\"format\":".to_vec(),
        )
        .await
        .unwrap();
    let e = list::page(db.store(), &target, usize::MAX, None)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(
        e.to_string()
            .contains(&format!("backups/{}/BACKUP.json", first.id)),
        "{e}"
    );
    target.remove("backups/notes").await.unwrap();
    clean(&target).await;
}

/// The manifest of a complete backup with no table.
fn empty_manifest(id: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "format": "bigbrotr.backup/1", "id": id, "tag": null, "bigbrotr": "0.3.0", "database": "bigbrotr",
        "bytes_written": 1, "schema": {"clickhouse": 1, "postgres": 1},
        "epoch": {"last_acked": 1, "insert_day": "2026-12-09"}, "tables": [], "postgres": [], "config": []
    }))
    .unwrap()
}

// Property: the pages of a target are its complete backups, newest first, each once: `next` is null on the last page,
// also when that page is full or when only folders with no manifest are older; a backup that ends between two pages is
// newer than the cursor, so the walk goes on unchanged; an empty target is one empty page. A cursor of another target,
// or any other text, is refused with exit 2 and never read as the first page. Source of truth: the manifests written
// here and docs/spec/api.md#pagination.
#[tokio::test]
async fn pages_of_a_target() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let read = async |limit: usize, after: Option<&str>| {
        let page = list::page(db.store(), &target, limit, after).await?;
        let ids: Vec<String> = page.items.into_iter().map(|i| i.id).collect();
        Ok::<_, bigbrotr_store::Error>((ids, page.next))
    };
    assert_eq!(read(2, None).await.unwrap(), (Vec::new(), None));
    let put = async |id: &str| {
        let path = format!("backups/{id}/BACKUP.json");
        target.put(&path, empty_manifest(id)).await.unwrap();
    };
    for id in [
        "2027-01-02T0000Z",
        "2027-01-04T0000Z",
        "2027-01-05T0000Z",
        "2027-01-06T0000Z",
    ] {
        put(id).await;
    }
    for id in ["2027-01-01T0000Z", "2027-01-03T0000Z"] {
        let path = format!("backups/{id}/postgres/relay.copy.zst");
        target.put(&path, b"x".to_vec()).await.unwrap();
    }
    let (first, next) = read(2, None).await.unwrap();
    assert_eq!(first, ["2027-01-06T0000Z", "2027-01-05T0000Z"]);
    let next = next.unwrap();
    put("2027-01-07T0000Z").await;
    let (second, end) = read(2, Some(&next)).await.unwrap();
    assert_eq!(second, ["2027-01-04T0000Z", "2027-01-02T0000Z"]);
    assert_eq!(end, None);
    let (one, more) = read(1, Some(&next)).await.unwrap();
    assert_eq!(one, ["2027-01-04T0000Z"]);
    let (last, end) = read(1, more.as_deref()).await.unwrap();
    assert_eq!((last, end), (vec!["2027-01-02T0000Z".to_owned()], None));

    let other = TempDb::new().await;
    let elsewhere = super::backup::target(&other).await;
    for (target, cursor) in [(&elsewhere, next.as_str()), (&target, ""), (&target, "e30")] {
        let e = list::page(db.store(), target, 2, Some(cursor))
            .await
            .unwrap_err();
        assert_eq!(e.exit_code(), 2, "{cursor}: {e}");
        assert!(e.to_string().starts_with(NOT_ITS_CURSOR), "{cursor}: {e}");
    }
    clean(&target).await;
}
