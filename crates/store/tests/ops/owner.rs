//! The installation of a backup target (docs/spec/deploy.md#target-owner), against the service s3 of compose.yaml. The
//! truths: the files at the target, read and listed here, and the rows of each pair.

use std::collections::BTreeMap;

use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, Scope};
use bigbrotr_store::ops::backup::{Point, Run, run, run_with};
use bigbrotr_store::pg::rows::job::{BACKUP_RUN, BACKUP_VERIFY, State};
use bigbrotr_store::testkit::TempDb;

use super::backup::{
    DEC, NOV, clean, entry, ids_at, insert, manifest, plan, start, target, today_alone,
};
use super::governor::with_go_ahead;
use super::restore::onto;

const OWNER: &str = "INSTALLATION.json";

/// Every file at the target with its bytes.
async fn all(target: &Target) -> BTreeMap<String, Vec<u8>> {
    let mut all: BTreeMap<_, _> = super::backup::files(target).await.into_iter().collect();
    let owner = target.get(OWNER).await.unwrap();
    all.extend(owner.map(|bytes| (OWNER.to_owned(), bytes)));
    all
}

/// `run` that takes the target over.
fn over(at: i64) -> Run {
    Run {
        take_over: true,
        ..plan(at)
    }
}

/// The refusal of a target of another installation: exit 2, and the text has both ways on and no id.
fn refused(e: &Error) {
    let Error::BackupRefused { reason, fix } = e else {
        panic!("{e:?}");
    };
    assert!(
        reason.ends_with("holds the backups of another installation"),
        "{reason}"
    );
    assert!(fix.contains("bigbrotr backup run --take-over"), "{fix}");
    assert!(fix.contains("BIGBROTR_BACKUP_URL"), "{fix}");
    assert_eq!(e.exit_code(), 2);
}

async fn events(db: &TempDb, month: &str) -> u64 {
    let sql = "SELECT count() FROM events WHERE _partition_id = ?";
    let count = db.clickhouse().query(sql).bind(month).fetch_one();
    count.await.unwrap()
}

// Property (docs/spec/deploy.md#target-owner): the first backup of an empty target makes it the one of its installation,
// and the manifest names it. Another installation is refused by `backup run` and `backup verify`, exit 2 with both ways
// on, and changes no byte there. Both ways work: a target of its own, and `--take-over`, after which the first
// installation is the one refused: its run that would expire everything removes no file, and its run that was in hand
// ends with no manifest and no piece of the other touched. A partition of the new owner is never the piece of the old
// one, although a count says that nothing changed. A restored record is another installation than the one of the backup.
// Restricted and hostile: without `INSTALLATION.json`, and with one that a hand changed, both installations are refused:
// the one that wrote the newest backup reads that the file of its own target is gone, the other one that the target is of
// another installation. Source of truth: the bytes of every file at the target before and after, and the rows of each
// pair after a restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn target_of_another_installation() {
    let (a, b) = (TempDb::with_views().await, TempDb::with_views().await);
    let target = target(&a).await;
    insert(&a, NOV, 4, 0).await;
    insert(&b, NOV, 4, 9_000).await;
    insert(&b, DEC, 3, 0).await;
    let t0 = start();
    let first = run(a.store(), &target, plan(t0)).await.unwrap().id;
    let ours = manifest(&target, &first).await.installation;
    let before = all(&target).await;
    let doc: serde_json::Value = serde_json::from_slice(&before[OWNER]).unwrap();
    assert_eq!(doc["id"], ours.as_str());

    // Refused, also a run whose expiry would leave only the newest backup.
    let day = 86_400;
    for at in [t0 + 60, t0 + 2 * day] {
        refused(&run(b.store(), &target, today_alone(at)).await.unwrap_err());
    }
    let v = super::verify::v();
    refused(
        &verify::run(b.store(), &target, None, Scope::Next, &v)
            .await
            .unwrap_err(),
    );
    assert_eq!(all(&target).await, before);

    // The one way: a target of its own.
    let own = super::backup::target(&b).await;
    assert!(run(b.store(), &own, plan(t0)).await.unwrap().ok);
    clean(&own).await;

    // The other: the run of A that is in hand when B takes the target over ends with no manifest.
    let taken = Hooks::awaiting(Point::Checked, async {
        run(b.store(), &target, over(t0 + 120)).await.unwrap();
    });
    insert(&a, DEC, 2, 0).await;
    let e = run_with(a.store(), &target, plan(t0 + 60), taken)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("another installation took"), "{e}");
    let ids = target.children("backups").await.unwrap();
    let second = ids.last().unwrap().clone();
    let m = manifest(&target, &second).await;
    assert_ne!(m.installation, ours);
    let nov = entry(&m, "events", "202411");
    assert!(
        nov.piece.ends_with(&second),
        "never the piece of the other: {nov:?}"
    );
    assert!(m.tables.iter().all(|e| e.piece.ends_with(&second)));
    let before = all(&target).await;
    for at in [t0 + 180, t0 + 2 * day] {
        refused(&run(a.store(), &target, today_alone(at)).await.unwrap_err());
    }
    assert_eq!(all(&target).await, before);

    let c = TempDb::unmigrated().await;
    let doc = onto(&c, &target, &second).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(
        (events(&c, "202411").await, events(&c, "202412").await),
        (4, 3)
    );
    refused(&run(c.store(), &target, plan(t0 + 240)).await.unwrap_err());

    // No file, or not the file of an installation: a person decides, and reads whose the backups are.
    for owner in [None, Some(b"{}".to_vec()), Some(b"../x".to_vec())] {
        match owner {
            None => target.delete(OWNER).await.unwrap(),
            Some(bytes) => target.put(OWNER, bytes).await.unwrap(),
        }
        refused(&run(a.store(), &target, plan(t0 + 300)).await.unwrap_err());
        let e = run(b.store(), &target, plan(t0 + 300)).await.unwrap_err();
        let Error::BackupRefused { reason, fix } = &e else {
            panic!("{e:?}");
        };
        assert!(
            reason.contains("of this installation") && reason.ends_with("is gone or damaged"),
            "{reason}"
        );
        assert!(fix.starts_with("bigbrotr backup run --take-over"), "{fix}");
        assert!(!fix.contains("BIGBROTR_BACKUP_URL"), "{fix}");
        assert_eq!(e.exit_code(), 2);
    }
    let last = run(b.store(), &target, over(t0 + 300)).await.unwrap();
    let m = manifest(&target, &last.id).await;
    let nov = entry(&m, "events", "202411");
    assert!(
        nov.piece.ends_with(&second),
        "its own piece, which did not change: {nov:?}"
    );
    clean(&target).await;
}

// Property (race; docs/spec/deploy.md#target-owner): two installations that start on one empty target at the same time
// leave one owner, one complete backup, of that owner, and it restores with the rows of the owner alone. Source of
// truth: the manifests at the target and the rows of the two pairs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_installations_at_once() {
    let (a, b) = (TempDb::with_views().await, TempDb::with_views().await);
    let target = target(&a).await;
    insert(&a, NOV, 4, 0).await;
    insert(&b, DEC, 3, 0).await;
    let t0 = start();
    let (of_a, of_b) = tokio::join!(
        run(a.store(), &target, plan(t0)),
        run(b.store(), &target, plan(t0 + 60))
    );
    let (id, want) = match (of_a, of_b) {
        (Ok(doc), Err(_)) => (doc.id, (4, 0)),
        (Err(_), Ok(doc)) => (doc.id, (0, 3)),
        both => panic!("{both:?}"),
    };
    let c = TempDb::unmigrated().await;
    assert!(onto(&c, &target, &id).await.unwrap().ok);
    assert_eq!(
        (events(&c, "202411").await, events(&c, "202412").await),
        want
    );
    clean(&target).await;
}

// Property (race; docs/spec/deploy.md#target-owner): an installation that takes the target over in the middle of the
// expiry of another one loses no backup from then on: the run of the other ends at its next delete. Source of truth: the
// folders at the target; of the two that the expiry would remove, the one before the take-over is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn taken_over_in_an_expiry() {
    let (a, b) = (TempDb::new().await, TempDb::new().await);
    let target = target(&a).await;
    insert(&a, NOV, 4, 0).await;
    insert(&b, DEC, 3, 0).await;
    let t0 = start();
    let mut ids = Vec::new();
    let next = t0 + 86_400;
    for at in [t0, next, next + 60] {
        ids.push(run(a.store(), &target, plan(at)).await.unwrap().id);
    }
    let taken = Hooks::awaiting(Point::Removed, async {
        let doc = run(b.store(), &target, over(next + 120)).await.unwrap();
        ids.push(doc.id);
    });
    let e = run_with(a.store(), &target, today_alone(next + 86_400), taken).await;
    let e = e.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("another installation took"), "{e}");
    assert_eq!(ids_at(&target).await, ids[1..]);
    clean(&target).await;
}

// Property (race; docs/spec/deploy.md#target-owner): an installation that takes the target over while another one proves
// its backup there gets no byte of the other from then on: the run ends with exit 1 at its next proof, which stays in the
// PostgreSQL of the other. Source of truth: the bytes of every file at the target after the take-over and after the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn taken_over_in_a_verify() {
    let (a, b) = (TempDb::new().await, TempDb::new().await);
    let collect = a.store().collect_lock().await.unwrap();
    let target = target(&a).await;
    insert(&a, NOV, 4, 0).await;
    insert(&a, DEC, 4, 0).await;
    insert(&b, DEC, 3, 0).await;
    let t0 = start();
    let first = run(a.store(), &target, plan(t0)).await.unwrap().id;
    let mut there = BTreeMap::new();
    let taken = Hooks::awaiting(verify::Point::Proven(1), async {
        run(b.store(), &target, over(t0 + 60)).await.unwrap();
        there = all(&target).await;
    });
    let v = super::verify::v();
    let of_a = verify::run_with(a.store(), &target, Some(&first), Scope::All, &v, taken);
    let e = with_go_ahead(&a, &collect, of_a).await.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("another installation took"), "{e}");
    assert!(there.contains_key(&format!("backups/{first}/PROOF.json")));
    assert!(
        all(&target).await == there,
        "a file changed after the take-over"
    );
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup, "A refused run"): a `backup run` at a target of another installation is refused
// with exit 2, also in the minute of a complete backup there: it does not wait for the next minute first. It is no failed
// backup: the last run is the complete one, the refusal stands apart with its reason and its ways on, no alert sees a
// change, and the next complete run ends it. Source of truth: the row of the first run and the error of the command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_run_is_no_failure() {
    let a = TempDb::with_views().await;
    let target = target(&a).await;
    insert(&a, NOV, 4, 0).await;
    let c = Coordination::connect(&a.postgres_url()).await.unwrap();
    let now = std::time::SystemTime::now;
    let t0 = start();
    let first = run(a.store(), &target, plan(t0)).await.unwrap();
    let good = c.backup_status(now()).await.unwrap();
    let facts = c.backup_facts(now()).await.unwrap();
    assert_eq!((good.refused.clone(), good.room), (None, Some(first.room)));
    assert_eq!(good.runs[0].state, State::Done);

    let elsewhere = TempDb::with_views().await;
    let of_b = super::backup::target(&elsewhere).await;
    run(elsewhere.store(), &of_b, plan(t0)).await.unwrap();
    let no_wait = Hooks::awaiting(Point::NextMinute, async { panic!("it waits") });
    let e = run_with(a.store(), &of_b, plan(t0), no_wait).await;
    let e = e.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("another installation"), "{e}");
    let got = c.backup_status(now()).await.unwrap();
    let refusal = got.refused.clone().unwrap();
    assert_eq!(refusal.by, BACKUP_RUN);
    assert!(
        refusal.error.contains("another installation"),
        "{refusal:?}"
    );
    assert!(refusal.fix[0].contains("--take-over"), "{refusal:?}");
    assert_eq!(
        (&got.runs, &got.last_ok, &got.cycle, got.failures),
        (&good.runs, &good.last_ok, &good.cycle, 0)
    );
    assert_eq!(c.backup_facts(now()).await.unwrap(), facts);

    // The same of `backup verify`.
    let v = super::verify::v();
    refused(
        &verify::run(a.store(), &of_b, None, Scope::Next, &v)
            .await
            .unwrap_err(),
    );
    let got = c.backup_status(now()).await.unwrap();
    let refusal = got.refused.clone().unwrap();
    assert_eq!(refusal.by, BACKUP_VERIFY);
    assert!(refusal.fix[0].contains("--take-over"), "{refusal:?}");
    assert_eq!((&got.runs, &got.cycle), (&good.runs, &good.cycle));
    assert_eq!(c.backup_facts(now()).await.unwrap(), facts);

    // The refusal of the check stays until a check ends.
    run(a.store(), &target, plan(t0 + 120)).await.unwrap();
    let left = c.backup_status(now()).await.unwrap().refused.unwrap();
    assert_eq!(left.by, BACKUP_VERIFY);
    clean(&of_b).await;
    clean(&target).await;
}
