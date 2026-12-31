//! `backup list` against the service s3 of compose.yaml (docs/spec/cli.md#backup). The truths: the manifests and the
//! files at the target, read with the target's own reads, and the `backup_proof` rows written here.

use std::collections::BTreeSet;

use bigbrotr_store::ops::backup::list::{self, ListDoc, NOT_ITS_CURSOR, Unreadable};
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::proof::Trust;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::Scope;
use bigbrotr_store::ops::backup::{Point, Report, Run, run, run_with};
use bigbrotr_store::ops::{Hooks, OpsReport};
use bigbrotr_store::testkit::TempDb;
use tokio::sync::oneshot;

use super::backup::{
    DEC, NOV, clean, entry, files, ids_at, insert, manifest, plan, start, target, target_url,
    today_alone,
};
use super::restore::{Folder, User, command, facts, onto, seeded, tables};
use super::verify::done;

/// Writes passed proofs of `pieces` beside the backup `id`, as another machine left them.
async fn proven(target: &Target, id: &str, pieces: &[&str]) {
    proofs(target, id, pieces, (1, true)).await;
}

/// Writes the proofs of `pieces`, made at `at_ms`, beside the backup `id`: they passed, or failed.
async fn proofs(target: &Target, id: &str, pieces: &[&str], (at_ms, ok): (i64, bool)) {
    let detail = (!ok).then_some("count: 1 rows restored, the manifest names 4");
    let proof =
        |p: &&str| serde_json::json!({"piece": p, "at_ms": at_ms, "ok": ok, "detail": detail});
    let doc = serde_json::json!({
        "format": "bigbrotr.backup.proof/1", "id": id, "proofs": pieces.iter().map(proof).collect::<Vec<_>>(),
    });
    let path = format!("backups/{id}/PROOF.json");
    target
        .put(&path, serde_json::to_vec(&doc).unwrap())
        .await
        .unwrap();
}

/// The bytes at the target of the files that backup `id` wrote: its pieces and its folder, the manifest aside.
async fn written(files: &[(String, Vec<u8>)], id: &str) -> u64 {
    files
        .iter()
        .filter(|(p, _)| {
            (p.starts_with("pieces/") && p.split('/').nth(3) == Some(id))
                || (p.starts_with(&format!("backups/{id}/"))
                    && !p.ends_with("/BACKUP.json")
                    && !p.ends_with("/PROOF.json"))
        })
        .map(|(_, b)| u64::try_from(b.len()).unwrap())
        .sum()
}

fn pieces(m: &Manifest) -> BTreeSet<&str> {
    m.tables.iter().map(|e| e.piece.as_str()).collect()
}

// Property (test `backup::list_reads_manifests`): after two backups, one backup interrupted before its manifest and a
// folder that is no backup, `backup list --json` gives the two complete ones, newest first, with `pieces`,
// `pieces_shared` and `parts` as their manifests name them, `bytes_written` equal to the bytes of the files each
// wrote at the target, and `proven` from the passed proofs on the pieces each names; the newest is the one to take. A
// `BACKUP.json` that is cut, or of another build, ends no list: that backup is named, once in the walk of the pages, and
// the one to take is the newest that reads. Source of truth: the manifests and files at the target, the proofs written
// here, and the two manifests changed here.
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
    // A proof of another piece counts for no backup.
    proven(
        &target,
        &first.id,
        &[&nov.piece, "pieces/sightings/202412/other"],
    )
    .await;
    proven(&target, &second.id, &[&dec2.piece]).await;

    let doc: ListDoc = list::page(&target, usize::MAX, None).await.unwrap();
    let all = files(&target).await;
    let ids: Vec<&str> = doc.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [second.id.as_str(), first.id.as_str()]);
    for (item, m, proven) in [(&doc.items[0], &m2, 2), (&doc.items[1], &m1, 1)] {
        let named = pieces(m);
        let shared = named
            .iter()
            .filter(|p| !p.ends_with(&format!("/{}", m.id)))
            .count();
        assert_eq!(item.pieces, u64::try_from(named.len()).unwrap());
        assert_eq!(item.pieces_shared, u64::try_from(shared).unwrap());
        let parts = m.tables.len() + m.postgres.len();
        assert_eq!(item.parts, u64::try_from(parts).unwrap());
        assert_eq!(
            (item.proven, item.trust),
            (proven, Trust::InPart),
            "{item:?}"
        );
        assert_eq!(
            (item.take, item.damaged.len()),
            (m.id == second.id, 0),
            "{item:?}"
        );
        assert_eq!(item.bytes_written, written(&all, &m.id).await, "{item:?}");
        assert_eq!(item.bytes_written, m.bytes_written);
    }
    assert!(doc.items[0].pieces_shared > 0 && doc.items[1].pieces_shared == 0);
    // With no flag of the page, the page of the command is that list.
    let page = list::page(&target, 100, None).await.unwrap();
    assert_eq!(page, doc);
    let report = OpsReport::Backup(Report::List(doc));
    assert_eq!(report.exit_code(), 0);
    let json: serde_json::Value = serde_json::from_str(&super::json(&report)).unwrap();
    assert_eq!(json["format"], "bigbrotr.backups/1");
    assert_eq!(json["next"], serde_json::Value::Null);

    let path = format!("backups/{}/BACKUP.json", second.id);
    let of_another =
        serde_json::json!({ "format": "bigbrotr.backup/1", "id": second.id, "bigbrotr": "0.0.1" });
    let of_another = serde_json::to_vec(&of_another).unwrap();
    for (bytes, build) in [
        (b"{\"format\":".to_vec(), None),
        (of_another, Some("0.0.1".to_owned())),
    ] {
        target.put(&path, bytes).await.unwrap();
        let bad = [Unreadable {
            id: second.id.clone(),
            bigbrotr: build,
        }];
        let doc = list::page(&target, usize::MAX, None).await.unwrap();
        assert_eq!(doc.unreadable, bad);
        let [item] = &doc.items[..] else {
            panic!("{doc:?}")
        };
        assert_eq!((&item.id, item.take), (&first.id, true));
        let one = list::page(&target, 1, None).await.unwrap();
        assert_eq!((one.items.len(), &one.unreadable[..]), (0, &bad[..]));
        let last = list::page(&target, 1, one.next.as_deref()).await.unwrap();
        assert_eq!(
            (last.items, last.unreadable, last.next),
            (doc.items, vec![], None)
        );
    }
    target.remove("backups/notes").await.unwrap();
    clean(&target).await;
}

// Property (docs/spec/deploy.md#proofs): expiry takes no knowledge away. The proofs beside the newest backup alone say that
// a month which it shares with an older, tagged one is damaged, and that its own piece on the December of that one failed
// after that December passed. Once the newest is 36 days old and gone, the list says the same of the tagged one: November
// damaged, December not proven, the rest proven. The run that removes it has no mark in PostgreSQL, as after
// `--take-over`, and copies both months whole all the same. Source of truth: the proofs written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proof_outlives_its_backup() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 4, 0).await;
    insert(&db, DEC, 4, 0).await;
    let t0 = start();
    let tagged = Run {
        tag: Some("mine".to_owned()),
        ..plan(t0)
    };
    let first = run(db.store(), &target, tagged).await.unwrap().id;
    insert(&db, DEC, 2, 100).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap().id;
    let (m1, m2) = (
        manifest(&target, &first).await,
        manifest(&target, &second).await,
    );
    let nov = &entry(&m2, "events", "202411").piece;
    let dec = &entry(&m2, "events", "202412").piece;
    assert_eq!(nov, &entry(&m1, "events", "202411").piece);
    let passed: Vec<String> = m1.pieces().map(|(_, piece)| piece).collect();
    let passed: Vec<&str> = passed.iter().map(String::as_str).collect();
    let all = u64::try_from(passed.len()).unwrap();
    proofs(&target, &first, &passed, (1, true)).await;
    proofs(&target, &second, &[nov, dec], (2, false)).await;
    let says = async || {
        let doc = list::page(&target, usize::MAX, None).await.unwrap();
        let item = doc.items.into_iter().find(|i| i.id == first).unwrap();
        let damaged: Vec<String> = item.damaged.into_iter().map(|d| d.name).collect();
        (item.trust, item.proven, damaged)
    };
    let bad = vec!["events November 2024".to_owned()];
    let known = (Trust::Damaged, all - 2, bad);
    assert_eq!(says().await, known);

    let later = today_alone(t0 + 86_400);
    let doc = run(db.store(), &target, later).await.unwrap();
    assert_eq!(doc.expiry_after.backups, 1, "{doc:?}");
    let events = doc.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202411", "202412"]);
    assert_eq!(ids_at(&target).await, [first.clone(), doc.id]);
    assert_eq!(says().await, known);
    clean(&target).await;
}

/// The complete backups of the list in its order, the one to take, and how many are later than the clock of this host.
async fn takes(target: &Target) -> (Vec<String>, String, u64) {
    let doc = list::page(target, usize::MAX, None).await.unwrap();
    let mut take = doc.items.iter().filter(|i| i.take);
    let one = take.next().unwrap().id.clone();
    assert_eq!(take.count(), 0, "{:?}", doc.items);
    (
        doc.items.into_iter().map(|i| i.id).collect(),
        one,
        doc.ahead,
    )
}

// Property (docs/spec/deploy.md#backup-order): a backup made while the clock was 400 days ahead is not the newest one once
// others were made after it. The list names it as later than the clock, and the one to take is the last one made, which
// has every event; `backup verify` proves that one, the next backup is an increment on its piece, and a restore of it can
// take a damaged month from the one of the wrong clock. Source of truth: the order and the rows of the backups made here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_that_was_ahead() {
    let db = TempDb::with_views().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    let now = start() - 3_600;
    insert(&db, DEC, 3, 0).await;
    let ahead = run(db.store(), &target, plan(now + 400 * 86_400)).await;
    let ahead = ahead.unwrap().id;
    assert_eq!(
        takes(&target).await,
        (vec![ahead.clone()], ahead.clone(), 1)
    );
    let mut made = vec![ahead.clone()];
    for at in [now - 180, now - 120] {
        insert(&db, DEC, 2, 100 * u64::try_from(made.len()).unwrap()).await;
        let done = run(db.store(), &target, plan(at)).await.unwrap();
        assert_eq!(done.expiry_after.backups, 0, "{done:?}");
        made.push(done.id);
    }
    let [_, second, third] = &made[..] else {
        panic!("{made:?}")
    };
    let listed = vec![ahead.clone(), third.clone(), second.clone()];
    assert_eq!(takes(&target).await, (listed, third.clone(), 1));

    let m = manifest(&target, third).await;
    let dec = entry(&m, "events", "202412");
    let on = |id: &str| format!("pieces/events/202412/{id}");
    assert_eq!((dec.rows, &dec.piece), (7, &on(third)));
    assert_eq!(dec.chain, [on(&ahead), on(second)]);
    let doc = done(&db, &collect, &target, None, Scope::Next).await;
    assert_eq!(&doc.backup, third);

    // The month is damaged in the last one and in the one before it.
    for id in [second, third] {
        let of = target.files(&on(id)).await.unwrap();
        target.delete(of.keys().next().unwrap()).await.unwrap();
    }
    let new = TempDb::unmigrated().await;
    let doc = onto(&new, &target, third).await.unwrap();
    let instead: Vec<_> = doc.damaged.iter().map(|d| d.instead.as_ref()).collect();
    assert_eq!(instead, [Some(&ahead)], "{doc:?}");
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-order): on a host whose clock is 12 days behind, some of the good backups are later
// than its clock and one is not. The list names how many, and the one to take is still the last one made. A backup of this
// clock removes nothing and stands on that one, and is then the one to take, though its time is between the others; the next
// backup with the right time removes nothing either. Source of truth: the order and the rows of the backups made here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_that_is_behind() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let now = start() - 3_600;
    let day = 86_400;
    let mut made = Vec::new();
    // In the order of the times that they get: the fourth is the one of the clock that is behind.
    for (n, at) in [
        now - day,
        now + 10 * day,
        now + 11 * day,
        now,
        now + 12 * day,
    ]
    .into_iter()
    .enumerate()
    {
        let n = u64::try_from(n).unwrap();
        insert(&db, DEC, 1, 100 * n).await;
        let done = run(db.store(), &target, plan(at)).await.unwrap();
        let gone = [done.expiry_before, done.expiry_after].map(|e| (e.backups, e.pieces));
        assert_eq!(gone, [(0, 0); 2], "{done:?}");
        let m = manifest(&target, &done.id).await;
        let dec = entry(&m, "events", "202412");
        assert_eq!((m.number, dec.rows), (n + 1, n + 1), "{m:?}");
        assert_eq!(
            dec.chain.last(),
            made.last()
                .map(|id| format!("pieces/events/202412/{id}"))
                .as_ref()
        );
        made.push(done.id);
        let mut listed = made.clone();
        listed.sort_by(|a, b| b.cmp(a));
        let later = [0, 1, 2, 2, 3][made.len() - 1];
        let last = made.last().unwrap().clone();
        assert_eq!(takes(&target).await, (listed, last, later));
    }
    clean(&target).await;
}

/// The manifest of a complete backup with no table, the one of this `number` at its target.
fn empty_manifest(id: &str, number: u64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "format": "bigbrotr.backup/1", "id": id, "number": number, "tag": null, "bigbrotr": "0.3.0", "database": "bigbrotr",
        "installation": "5e4fb6bc-0b2f-4f0e-a8b9-3c0f4f0f9a11", "files": {},
        "bytes_written": 1, "rebuilt_bytes": 0, "schema": {"clickhouse": 1, "postgres": 1},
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
        let page = list::page(&target, limit, after).await?;
        let ids: Vec<String> = page.items.into_iter().map(|i| i.id).collect();
        Ok::<_, bigbrotr_store::Error>((ids, page.next))
    };
    assert_eq!(read(2, None).await.unwrap(), (Vec::new(), None));
    let put = async |id: &str| {
        let path = format!("backups/{id}/BACKUP.json");
        target.put(&path, empty_manifest(id, 1)).await.unwrap();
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
        let e = list::page(target, 2, Some(cursor)).await.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{cursor}: {e}");
        assert!(e.to_string().starts_with(NOT_ITS_CURSOR), "{cursor}: {e}");
    }
    clean(&target).await;
}

/// Each backup of the list in one line, as `backup list --json` of an installation gives it: what is known of it, the
/// damaged parts in words, and whether it is the one to take.
fn told(report: &OpsReport) -> Vec<(String, Trust, u64, u64, Vec<String>, bool)> {
    let OpsReport::Backup(Report::List(doc)) = report else {
        panic!("{report:?}");
    };
    let item = |i: &list::Item| {
        let damaged = i.damaged.iter().map(|d| d.name.clone()).collect();
        (i.id.clone(), i.trust, i.proven, i.parts, damaged, i.take)
    };
    doc.items.iter().map(item).collect()
}

// Property (docs/spec/deploy.md#proofs): what the list says of a backup is known from the target alone, so the command
// on a machine with empty engines and only the URL of the target gives the document of the machine that made the
// backups and proved them: not proven yet, proven in part, proven, damaged with the month in words; and it marks the
// one to take: the newest whose damage, if any, is one of months. The proofs of a piece that
// two backups share count for both, and they stay when the backup that they were made on is gone. A `PROOF.json`
// changed by hand proves nothing and stops nothing. Source of truth: the proofs that `backup verify` gives here, the
// files that the test changes, and the document of the old machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proofs_on_an_empty_host() {
    let a = seeded().await;
    let collect = a.store().collect_lock().await.unwrap();
    let target = target(&a).await;
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let url = target_url(&a);
    let at_a = facts(Some(url.clone()), &out, &secrets, &user);
    let at_b = facts(None, &out, &secrets, &user);
    // The list of both machines, equal as documents.
    let list = async || {
        let here = command(a.store(), &["backup", "list"], &at_a)
            .await
            .unwrap();
        let from = ["backup", "list", "--from", &url];
        let there = command(b.store(), &from, &at_b).await.unwrap();
        assert_eq!(super::json(&here), super::json(&there));
        assert_eq!(tables(&b).await, (0, 0), "the list writes into no engine");
        told(&there)
    };

    let t0 = start();
    let first = run(a.store(), &target, plan(t0)).await.unwrap().id;
    let m = manifest(&target, &first).await;
    let parts = u64::try_from(m.tables.len() + m.postgres.len()).unwrap();
    let line = |id: &str, trust, proven, damaged: &[&str], take| {
        let damaged: Vec<String> = damaged.iter().map(|d| (*d).to_owned()).collect();
        (id.to_owned(), trust, proven, parts, damaged, take)
    };
    assert_eq!(list().await, [line(&first, Trust::NotProven, 0, &[], true)]);

    let step = done(&a, &collect, &target, None, Scope::Next).await;
    let proven = u64::try_from(step.partitions.len() + step.postgres.len()).unwrap();
    assert!(step.ok && proven < parts, "{step:?}");
    assert_eq!(
        list().await,
        [line(&first, Trust::InPart, proven, &[], true)]
    );
    assert!(
        done(&a, &collect, &target, Some(&first), Scope::All)
            .await
            .ok
    );
    assert_eq!(
        list().await,
        [line(&first, Trust::Proven, parts, &[], true)]
    );

    // The next backup shares the pieces of the other months and has PostgreSQL files of its own.
    insert(&a, DEC, 2, 9_000).await;
    let second = run(a.store(), &target, plan(t0 + 60)).await.unwrap().id;
    let m = manifest(&target, &second).await;
    let shared = m
        .tables
        .iter()
        .filter(|e| e.piece.ends_with(&first))
        .count();
    let shared = u64::try_from(shared).unwrap();
    assert!(shared > 0);
    let both = [
        line(&second, Trust::InPart, shared, &[], true),
        line(&first, Trust::Proven, parts, &[], false),
    ];
    assert_eq!(list().await, both);

    // A month that is damaged in the newest backup alone: a restore of it takes that month from the first one, so the
    // first one, proven as it is, has nothing more and lacks what came after it.
    let own = entry(&m, "events", "202412").piece.clone();
    assert!(own.ends_with(&second), "{own}");
    let lost = target.files(&own).await.unwrap().into_keys().next();
    let lost = lost.unwrap();
    let bytes = target.get(&lost).await.unwrap().unwrap();
    target.delete(&lost).await.unwrap();
    let bad = ["events December 2024"];
    let damaged = [
        line(&second, Trust::Damaged, shared, &bad, true),
        line(&first, Trust::Proven, parts, &[], false),
    ];
    assert_eq!(list().await, damaged);
    target.put(&lost, bytes).await.unwrap();

    // A month that lost a file is damaged in both, whatever its proof said; it is still the way with the least loss.
    let events = entry(&m, "events", "202411").piece.clone();
    let lost = target
        .files(&events)
        .await
        .unwrap()
        .into_keys()
        .next()
        .unwrap();
    let bytes = target.get(&lost).await.unwrap().unwrap();
    target.delete(&lost).await.unwrap();
    let bad = ["events November 2024"];
    let damaged = [
        line(&second, Trust::Damaged, shared - 1, &bad, true),
        line(&first, Trust::Damaged, parts - 1, &bad, false),
    ];
    assert_eq!(list().await, damaged);
    target.put(&lost, bytes).await.unwrap();

    // A table that every restore needs: the older backup is the one to take.
    let relay = m.postgres.iter().find(|f| f.table == "relay").unwrap();
    let path = m.path_of(relay);
    let bytes = target.get(&path).await.unwrap().unwrap();
    target.put(&path, bytes[1..].to_vec()).await.unwrap();
    let damaged = [
        line(
            &second,
            Trust::Damaged,
            shared,
            &["the PostgreSQL table relay"],
            false,
        ),
        line(&first, Trust::Proven, parts, &[], true),
    ];
    assert_eq!(list().await, damaged);
    target.put(&path, bytes).await.unwrap();

    // The proofs of the shared pieces are in the file of the second backup too, but for those that it wrote.
    let of_first = target
        .get(&format!("backups/{first}/PROOF.json"))
        .await
        .unwrap()
        .unwrap();
    target
        .delete(&format!("backups/{first}/PROOF.json"))
        .await
        .unwrap();
    let own = line(&first, Trust::InPart, shared, &[], false);
    assert_eq!(list().await, [both[0].clone(), own.clone()]);
    for (hand, why) in [
        (b"{\"format\":".to_vec(), "cut"),
        (of_first.clone(), "of another backup"),
    ] {
        let path = format!("backups/{second}/PROOF.json");
        target.put(&path, hand).await.unwrap();
        let none = [
            line(&second, Trust::NotProven, 0, &[], true),
            line(&first, Trust::NotProven, 0, &[], false),
        ];
        assert_eq!(list().await, none, "{why}");
    }
    clean(&target).await;
}
