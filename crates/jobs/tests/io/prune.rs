//! `prune` beside a real import and after one (docs/spec/collect.md#prune-pause; docs/spec/data.md#prune, "One import
//! run").

use std::cell::Cell;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::{KindPolicy, Level};
use bigbrotr_jobs::io::import::Said;
use bigbrotr_store::ops::doctor::{self, Finding};
use bigbrotr_store::ops::prune::{self, Action, History, Month};
use bigbrotr_store::ops::{Hooks, OpsReport};
use bigbrotr_store::pg::rows::governor::Bulk;
use bigbrotr_store::pg::rows::seen;

use crate::fixture::{CUT, NOV, OCT, Stored, stored};
use crate::import::{
    Here, collect, folder_of, line, refused, session, waits_for_go_ahead, write_dump,
};
use crate::s3;

/// What `doctor --full` finds: no day job checks the days of these tests. It exits 0.
async fn findings(here: &Here) -> Vec<Finding> {
    let args = doctor::Args {
        full: true,
        ..doctor::Args::waiting(Duration::ZERO)
    };
    let doc = doctor::run_with(here.db.store(), args).await.unwrap();
    let found = doc.findings.clone();
    assert_eq!(OpsReport::Doctor(Box::new(doc)).exit_code(), 0, "{found:?}");
    found
}

/// `doctor --full` finds nothing.
async fn doctor_clean(here: &Here) {
    assert_eq!(findings(here).await, []);
    here.db.known_by_the_rule().await;
}

// Property: an import that waits for the go-ahead under a disk guard does not hold up `prune --before`, the way out of a
// full disk: with no block written it frees its job lock for the prune, which removes the month and ends `done`, and then
// takes the lock again and writes every row. The test plays collect: its ticks say `stop` until the import waits for the
// go-ahead, and it frees its own lock once the import has given way. Source of truth: docs/spec/flow.md#disk,
// docs/spec/collect.md#prune-pause (step 3), the locks of `pg_locks` and the lines written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passes_an_import_that_waits() {
    let here = Here::new().await;
    here.db.make_views().await;
    let [old, new] = ["old.jsonl", "new.jsonl"].map(|name| here.file(name));
    let e = |at| line(&stored(1, at, 1, &[], "a line", CUT));
    write_dump(&old, &[e(OCT), e(OCT + 1)]);
    write_dump(&new, &[e(NOV), e(NOV + 1)]);
    here.import(&old, Some("old")).await.unwrap();

    let guarded = collect(&here.db).await;
    let watcher = session(&here.db).await;
    let lock_free = async {
        let sql = "SELECT NOT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = hashtext('import:2')::bigint)";
        while !watcher.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let awaited = Cell::new("the import waits for the go-ahead");
    let pruned = async {
        waits_for_go_ahead(&guarded, Bulk::Stop, 2).await;
        awaited.set("the import frees its job lock for the prune");
        let month = Month::parse("2026-11").unwrap();
        let prune = prune::before(
            here.db.store(),
            month,
            History::LiveOnly,
            Some("2026-11"),
            false,
        );
        let given_way = async {
            lock_free.await;
            let blocks = "SELECT count(*)::text FROM batch WHERE writer = 'import:2'";
            assert_eq!(here.pg(blocks).await, ["0"]);
            awaited.set("the prune ends once collect is gone");
            drop(guarded);
        };
        let pruned = tokio::join!(prune, given_way).0.unwrap();
        awaited.set("the import ends after the prune");
        pruned
    };
    let both = async { tokio::join!(here.import(&new, Some("new")), pruned) };
    let (import, pruned) = tokio::time::timeout(Duration::from_secs(120), Box::pin(both))
        .await
        .unwrap_or_else(|_| panic!("not in 120 s: {}", awaited.get()));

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
    here.db.known_by_the_rule().await;
}

// Property: a source whose run wrote a checkpoint that this version cannot read is never read under a second number beside
// the rows of the first. When that run ended, there is nothing to do, and the refusal says so; when it did not, it names
// the way on, and that way leads to a whole import. Source of truth: the lines written here, a checkpoint without one of
// its counts, and the job rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checkpoint_of_another_version() {
    let e = |at| line(&stored(1, NOV + at, 1, &[], "a line", CUT));
    let here = Here::new().await;
    here.db.make_views().await;
    let file = here.file("dump.jsonl");
    write_dump(&file, &[e(1), e(2)]);
    here.import(&file, Some("dump")).await.unwrap();
    let pg = here.db.postgres();
    let prunes = "bigbrotr prune --import 1 takes out what it wrote";
    for (older, says) in [
        (
            "checkpoint = checkpoint #- '{events,known}'",
            [
                "import 1 brought this source to its end with another version of bigbrotr; its report is imports/1.json",
                "nothing to do: the record has its events",
                prunes,
            ],
        ),
        (
            "state = 'running'",
            [
                "import 1 read a part of this source",
                "another version of bigbrotr wrote how far it came",
                prunes,
            ],
        ),
    ] {
        let older = format!("UPDATE job SET {older} WHERE name = 'import:1'");
        pg.batch_execute(&older).await.unwrap();
        let refusal = refused(here.import(&file, Some("dump")).await);
        for part in says {
            assert!(refusal.contains(part), "{refusal}");
        }
    }
    let runs = "SELECT count(*) FROM job WHERE name LIKE 'import:%'";
    let runs: i64 = pg.query_one(runs, &[]).await.unwrap().get(0);
    assert_eq!(runs, 1);

    let run = Action::Import(NonZeroU16::MIN);
    prune::apply(here.db.store(), run, Some("1"), false)
        .await
        .unwrap();
    let (report, _) = here.import(&file, Some("dump")).await.unwrap();
    assert_eq!((report.import_id, report.events.new), (2, 2));
}

// Property: once `prune --import 2` has removed an import, the same command imports the same file again, as a new run that
// writes every row: the run that is gone does not answer "nothing to do". An event that import 1 brought too was never
// away. The report of the run that is gone stays in the install folder. Source of truth: docs/spec/cli.md#import ("A stop
// and a repeat"), docs/spec/data.md#prune, the lines written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_again_after_its_prune() {
    let e = |at| line(&stored(1, NOV + at, 1, &[], "a line", CUT));
    let here = Here::new().await;
    here.db.make_views().await;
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
    here.db.known_by_the_rule().await;
}

// Property (race): a `prune --before` that takes its pause when a folder import has written its events takes those of
// October, and the import, which reads its next file only once the prune has ended, writes no sighting of them. A file of
// sightings, read before the prune, would bring them back; so would the search for the events that no file names, which
// get one on the relay of the import. The report counts the sightings left out, and `doctor` exits 0. Source of truth:
// docs/spec/collect.md#prune-pause (step 3), the rows of the folder written here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_beside_a_prune_leaves_no_sighting_alone() {
    // The relay of the October events, 0 for none; the phase whose end the prune meets; the sightings left out.
    for (relay, phase, left_out) in [(2, "events", 2), (0, "sightings", 0)] {
        let of = |at, relay| (stored(1, at, 1, &[], "text", CUT), relay);
        let events = [
            (OCT + 1, relay),
            (OCT + 2, relay),
            (NOV + 1, 1),
            (NOV + 2, 1),
        ];
        let (_dir, folder) = folder_of(&events.map(|(at, relay)| of(at, relay))).await;
        let here = Arc::new(Here::new().await);
        here.db.make_views().await;
        let mut pruning = None;
        let mut said = |line: &Said<'_>| {
            let ends = matches!(line, Said::Progress { phase: p, done, of: Some(all) } if *p == phase && done == all);
            if !ends || pruning.is_some() {
                return;
            }
            let beside = here.clone();
            pruning = Some(tokio::spawn(async move {
                let (month, store) = (Month::parse("2026-11").unwrap(), beside.db.store());
                let prune = prune::before(store, month, History::LiveOnly, Some("2026-11"), false);
                Box::pin(prune).await
            }));
            // The import goes on once the prune holds its pause.
            let paused = async { while !prune::pause_held(here.db.store()).await.unwrap() {} };
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(tokio::time::timeout(Duration::from_secs(60), paused))
                    .expect("the prune holds its pause");
            });
        };
        let (cmd, policy) = (here.cmd(&folder, None), KindPolicy::all(Level::Full));
        let (report, _) = here.run_as(cmd, &policy, &mut said).await.unwrap();
        let pruned = pruning.unwrap().await.unwrap().unwrap();
        assert_eq!(pruned.months, [202_610]);

        assert_eq!(report.events.new, 4);
        let sightings = &report.sightings;
        assert_eq!(
            (sightings.written, sightings.placeholder, sightings.left_out),
            (2, 0, left_out)
        );
        let november = [NOV + 1, NOV + 2].map(|at| at.to_string());
        for table in ["events", "sightings"] {
            let times = format!("SELECT toString(created_at) FROM {table} FINAL");
            assert_eq!(here.ch(&times).await, november, "{table}, {phase}");
        }
        doctor_clean(&here).await;
    }
}

// Property (race): `prune --import 1` beside a folder import that was stopped between its events and its sightings, and
// that found its four events stored by import 1. They go; the same command of import 2 then reads the folder from the
// start and brings them again, each with its sighting, under its own number: the record is that of the folder alone, and
// `doctor` exits 0. Source of truth: docs/spec/data.md#prune-import, the rows of the folder written here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_brings_back_what_a_prune_took() {
    let copies: [Stored; 4] = [1, 2, 3, 4].map(|at| stored(1, NOV + at, 1, &[], "text", CUT));
    let (_dir, folder) = folder_of(&copies.clone().map(|e| (e, 1))).await;
    let here = Here::new().await;
    here.db.make_views().await;
    let wrong = here.file("wrong.jsonl");
    write_dump(&wrong, &copies.iter().map(line).collect::<Vec<_>>());
    here.import(&wrong, Some("wrong")).await.unwrap();
    // The lines of progress of a folder: the relays, the events, the sightings.
    let stopped = here.stopped_at(2, here.cmd(&folder, None)).await;
    assert_eq!(stopped, None);
    let read = "SELECT concat_ws('|', state, checkpoint->'events'->>'known') FROM job WHERE name = 'import:2'";
    assert_eq!(here.pg(read).await, ["running|4"]);

    let run = Action::Import(1.try_into().unwrap());
    let doc = Box::pin(prune::apply(here.db.store(), run, Some("1"), false))
        .await
        .unwrap();
    assert_eq!(
        (doc.events, doc.import.unwrap().start_over),
        (Some(4), vec![2])
    );

    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(report.import_id, 2);
    let events = &report.events;
    assert_eq!((events.read, events.new, events.known), (4, 4, 0));
    assert_eq!(
        (report.sightings.written, report.sightings.left_out),
        (4, 0)
    );
    let times = "SELECT toString(created_at) FROM events FINAL";
    let sightings = "SELECT toString((created_at, src)) FROM sightings FINAL";
    let want = |of: &dyn Fn(u64) -> String| [1, 2, 3, 4].map(|at| of(NOV + at));
    assert_eq!(here.ch(times).await, want(&|at| at.to_string()));
    assert_eq!(here.ch(sightings).await, want(&|at| format!("({at},2)")));
    let jobs = "SELECT name || ' ' || state FROM job WHERE name LIKE 'import:%'";
    assert_eq!(here.pg(jobs).await, ["import:2 done"]);
    doctor_clean(&here).await;
}

// Property: `doctor` counts no event of a folder import that was stopped between its events and its sightings as one that
// lost its own: it exits 0 and names the import. A backup of that installation, restored into new engines, though live
// was a day further: no event is there that nothing says who saw, and the same command reads the folder from the start and
// brings the whole record; `doctor` names the locators that wait for their rebuild, and nothing else. Source of truth: the
// four events of the folder written here, and `doctor`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_comes_whole_after_a_restore() {
    let copies: [Stored; 4] = [1, 2, 3, 4].map(|at| stored(1, NOV + at, 1, &[], "text", CUT));
    let (_dir, folder) = folder_of(&copies.map(|e| (e, 1))).await;
    let here = Here::new().await;
    here.db.make_views().await;
    let stopped = here.stopped_at(2, here.cmd(&folder, None)).await;
    assert_eq!(stopped, None);
    let events = "SELECT toString(count()) FROM events";
    assert_eq!(here.ch(events).await, ["4"]);
    let [found] = <[Finding; 1]>::try_from(findings(&here).await).unwrap();
    assert!(
        found.detail.starts_with("import:1 has not ended"),
        "{found:?}"
    );
    let live = "INSERT INTO batch SELECT epoch + 1, 'live', w, ins + 1, 0, 1 FROM batch ORDER BY epoch DESC LIMIT 1";
    here.db.postgres().execute(live, &[]).await.unwrap();

    let target = s3::target(&s3::url(&format!("folder-{}", here.db.name()))).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let id = s3::backup(&here.db, &target, now.as_secs() + 3_600).await;
    let (new, doc) = s3::restored(&target, &id).await;
    assert_eq!(doc.orphans_removed, 4, "{doc:?}");
    let here = Here::of(new).await;
    assert_eq!(here.ch(events).await, ["0"]);

    let (report, _) = here.import(&folder, None).await.unwrap();
    let sightings = &report.sightings;
    assert_eq!(
        (report.events.new, sightings.written, sightings.left_out),
        (4, 4, 0)
    );
    let found = findings(&here).await;
    assert!(found.iter().all(|f| f.key == "derived"), "{found:?}");
    here.db.known_by_the_rule().await;
}

/// Where an import of a test reads its events.
#[derive(Clone, Copy, Debug)]
enum Source {
    /// A file of events.
    File,
    /// A folder of `folder_of`, with this relay for each event.
    Folder(u32),
}

// Property: an event that two imports brought has a sighting of each, so it stays when one of them goes, whichever came
// first: a file of events, or a folder with its sightings on a relay, with none, or on an address that the URL rules
// refuse. An event that one of them alone brought goes with it, and the import that is left takes the rest. `doctor`
// exits 0 after each prune. Source of truth: the table of docs/spec/data.md#prune-import-events, the events written here,
// and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_keeps_what_another_one_holds() {
    use Source::{File, Folder};
    let copies: [Stored; 4] = [1, 2, 3, 4].map(|at| stored(1, NOV + at, 1, &[], "text", CUT));
    // Import 1 brings the events 1 to 3, import 2 the events 2 to 4.
    let brought = [&copies[..3], &copies[1..]];
    // The sources of the imports, and the one that goes first.
    for (sources, first) in [
        ([File, Folder(0)], 0),
        ([Folder(1), Folder(0)], 0),
        ([Folder(0), Folder(9)], 0),
        ([Folder(0), File], 1),
    ] {
        let here = Here::new().await;
        here.db.make_views().await;
        for (source, events) in sources.into_iter().zip(brought) {
            let (report, _) = match source {
                File => {
                    let dump = here.file("events.jsonl");
                    write_dump(&dump, &events.iter().map(line).collect::<Vec<_>>());
                    here.import(&dump, Some("events")).await.unwrap()
                }
                Folder(relay) => {
                    let of: Vec<_> = events.iter().map(|e| (e.clone(), relay)).collect();
                    let (_dir, folder) = folder_of(&of).await;
                    here.import(&folder, None).await.unwrap()
                }
            };
            let sightings = report.sightings;
            assert_eq!(sightings.written + sightings.placeholder, 3, "{sources:?}");
        }
        for (n, gone, left) in [(first, 1, brought[1 - first]), (1 - first, 3, &[])] {
            let run = u16::try_from(n + 1).unwrap();
            let (action, confirm) = (Action::Import(run.try_into().unwrap()), run.to_string());
            let doc = Box::pin(prune::apply(here.db.store(), action, Some(&confirm), false))
                .await
                .unwrap();
            assert_eq!(doc.events, Some(gone), "{sources:?}, import {run}");
            let left: Vec<String> = left
                .iter()
                .map(|e| e.event.created_at.to_string())
                .collect();
            for table in ["events", "sightings"] {
                let sql = format!("SELECT DISTINCT toString(created_at) FROM {table} FINAL");
                assert_eq!(
                    here.ch(&sql).await,
                    left,
                    "{sources:?}, {table}, import {run}"
                );
            }
            doctor_clean(&here).await;
        }
    }
}

/// The number that the row `recount` names before a delete of October, by which the prune sees that it ran.
const TOP: &str = "SELECT toString(max(data_version)) FROM system.parts WHERE active AND rows > 0 \
                   AND database = currentDatabase() AND table = 'events' AND partition_id = '202610'";

// Property (docs/spec/data.md#recount): the number of `status` is that of the record when a `prune --import 1` goes on
// after a stop and other imports brought its events of October back meanwhile: a folder that has not written its sightings
// yet, whose events go again, or a file. The stop is between the two months, in the delete of October, or just before it.
// Source of truth: the ids of `events`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undone_import_beside_another_one_counts_once() {
    let of = |at| stored(1, at, 1, &[], "text", CUT);
    let october = [OCT + 1, OCT + 2].map(of);
    let november = (1..=60).map(|at| of(NOV + at));
    let all: Vec<String> = october
        .iter()
        .cloned()
        .chain(november)
        .map(|e| line(&e))
        .collect();
    let mut found = Vec::new();
    // The month whose delete ran and was not counted, if any; who brings October back, and how many of its events.
    let cases = [
        (Some(202_611), "folder", 2),
        (Some(202_611), "file", 2),
        (Some(202_610), "folder", 1),
        (Some(202_610), "file", 2),
        (None, "file", 1),
        (None, "file", 2),
    ];
    for (month, by, back) in cases {
        let here = Here::new().await;
        here.db.make_views().await;
        let [wrong, file] = ["wrong.jsonl", "file.jsonl"].map(|name| here.file(name));
        write_dump(&wrong, &all);
        here.import(&wrong, Some("wrong")).await.unwrap();
        let pg = here.db.postgres();
        let run = Action::Import(1.try_into().unwrap());
        if let Some(month) = month {
            // `delete_marked` writes this row right after its delete.
            let stops = format!(
                "CREATE FUNCTION stops() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'stop'; END $$; \
                 CREATE TRIGGER stops BEFORE INSERT ON repeats FOR EACH ROW \
                   WHEN (NEW.tbl = 'events' AND NEW.part = {month} AND NEW.pruned_at IS NOT NULL) EXECUTE FUNCTION stops()"
            );
            pg.batch_execute(&stops).await.unwrap();
            let stopped = Box::pin(prune::apply(here.db.store(), run, Some("1"), false)).await;
            assert!(stopped.is_err());
            let go_on = "DROP TRIGGER stops ON repeats; DROP FUNCTION stops()";
            pg.batch_execute(go_on).await.unwrap();
        } else {
            prune::apply_with(here.db.store(), run, Hooks::killed(2))
                .await
                .unwrap();
            let top = here.ch(TOP).await.concat();
            let goes = format!(
                "UPDATE job SET args = args || '{{\"going\": [202610, 2, 0, {top}]}}' WHERE name = 'recount'"
            );
            assert_eq!(pg.execute(&goes, &[]).await.unwrap(), 1);
        }

        let october = &october[..back];
        if by == "folder" {
            let of: Vec<_> = october.iter().map(|e| (e.clone(), 1)).collect();
            let (_dir, folder) = folder_of(&of).await;
            assert_eq!(here.stopped_at(2, here.cmd(&folder, None)).await, None);
            assert_eq!(prune::finish_running(here.db.store()).await.unwrap(), [1]);
            here.import(&folder, None).await.unwrap();
        } else {
            write_dump(&file, &october.iter().map(line).collect::<Vec<_>>());
            here.import(&file, Some("file")).await.unwrap();
            assert_eq!(prune::finish_running(here.db.store()).await.unwrap(), [1]);
        }
        let events = here.ch("SELECT toString(uniqExact(id)) FROM events").await;
        assert_eq!(events, [back.to_string()], "{month:?}, {by}");
        found.push(seen::stored(pg).await.unwrap());
    }
    assert_eq!(found, cases.map(|(_, _, back)| u64::try_from(back).ok()));
}
