//! `prune` beside a real import and after one (docs/spec/collect.md#prune-pause; docs/spec/data.md#prune, "One import
//! run").

use std::time::Duration;

use bigbrotr_store::ops::prune::{self, Action, History, Month};
use bigbrotr_store::pg::rows::governor::Bulk;

use crate::fixture::{CUT, NOV, OCT, stored};
use crate::import::{Here, collect, governor, line, session, write_dump};

// Property: an import that waits for the go-ahead under a disk guard does not hold up `prune --before`, the way out of a
// full disk: with no block written it frees its job lock for the prune, which removes the month and ends `done`, and then
// takes the lock again and writes every row. Collect plays its part of the pause here: once the import has given way it
// frees its own lock. Source of truth: docs/spec/flow.md#disk, docs/spec/collect.md#prune-pause (step 3), the locks of
// `pg_locks` and the lines written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passes_an_import_that_waits() {
    let here = Here::new().await;
    let [old, new] = ["old.jsonl", "new.jsonl"].map(|name| here.file(name));
    let e = |at| line(&stored(1, at, 1, &[], "a line", CUT));
    write_dump(&old, &[e(OCT), e(OCT + 1)]);
    write_dump(&new, &[e(NOV), e(NOV + 1)]);
    here.import(&old, Some("old")).await.unwrap();

    let guarded = collect(&here.db).await;
    governor(&guarded, Bulk::Stop).await;
    let watcher = session(&here.db).await;
    let import_lock = async |held: bool| {
        let sql = "SELECT count(*) > 0 FROM pg_locks WHERE locktype = 'advisory' AND granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = hashtext('import:2')::bigint";
        while watcher.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) != held {}
    };
    let pruned = async {
        import_lock(true).await;
        let month = Month::parse("2026-11").unwrap();
        let prune = prune::before(
            here.db.store(),
            month,
            History::LiveOnly,
            Some("2026-11"),
            false,
        );
        let given_way = async {
            import_lock(false).await;
            let blocks = "SELECT count(*)::text FROM batch WHERE writer = 'import:2'";
            assert_eq!(here.pg(blocks).await, ["0"]);
            drop(guarded);
        };
        tokio::join!(prune, given_way).0.unwrap()
    };
    let both = async { tokio::join!(here.import(&new, Some("new")), pruned) };
    let (import, pruned) = tokio::time::timeout(Duration::from_secs(120), Box::pin(both))
        .await
        .expect("the import gives way and the prune ends");

    assert_eq!((pruned.id, pruned.months), (Some(1), vec![202_610]));
    let (report, _) = import.unwrap();
    assert_eq!((report.import_id, report.events.new), (2, 2));
    let events = "SELECT toString(created_at) FROM events FINAL";
    assert_eq!(
        here.ch(events).await,
        [NOV, NOV + 1].map(|at| at.to_string())
    );
    let log = "SELECT concat(what, ' ', state) FROM prune_log FINAL";
    assert_eq!(here.ch(log).await, ["months done"]);
}

// Property: once `prune --import 2` has removed an import, the same command imports the same file again, as a new run that
// writes every row: the run that is gone does not answer "nothing to do". An event that import 1 brought too was never
// away. The report of the run that is gone stays in the install folder. Source of truth: docs/spec/cli.md#import ("A stop
// and a repeat"), docs/spec/data.md#prune, the lines written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_again_after_its_prune() {
    let e = |at| line(&stored(1, NOV + at, 1, &[], "a line", CUT));
    let here = Here::new().await;
    let [first, second] = ["first.jsonl", "second.jsonl"].map(|name| here.file(name));
    write_dump(&first, &[e(1), e(2)]);
    write_dump(&second, &[e(2), e(3), e(4)]);
    here.import(&first, Some("first")).await.unwrap();
    let (before, _) = here.import(&second, Some("second")).await.unwrap();
    assert_eq!((before.import_id, before.events.new), (2, 2));

    let run = Action::Import(before.import_id.try_into().unwrap());
    let doc = prune::apply(here.db.store(), run, Some("2"), false)
        .await
        .unwrap();
    let source = doc.import.unwrap().source;
    assert_eq!(
        (doc.events, source.as_deref()),
        (Some(2), Some("jsonl:second"))
    );
    let events = "SELECT toString(created_at) FROM events FINAL";
    assert_eq!(
        here.ch(events).await,
        [NOV + 1, NOV + 2].map(|at| at.to_string())
    );

    let (again, text) = here.import(&second, Some("second")).await.unwrap();
    assert!(!text.contains("nothing to do"), "{text}");
    assert_eq!(
        (again.import_id, again.events.new, again.events.known),
        (3, 2, 1)
    );
    assert_eq!(again.sightings.written, 3);
    let runs = "SELECT toString((id, source)) FROM imports FINAL";
    assert_eq!(
        here.ch(runs).await,
        ["(1,'jsonl:first')", "(3,'jsonl:second')"]
    );
    assert!(here.file("imports/2.json").exists());
}
