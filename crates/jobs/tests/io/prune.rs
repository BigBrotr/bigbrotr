//! `prune --import` after a real import (docs/spec/data.md#prune, "One import run").

use bigbrotr_store::ops::prune::{self, Action};

use crate::fixture::{CUT, NOV, stored};
use crate::import::{Here, line, write_dump};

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
