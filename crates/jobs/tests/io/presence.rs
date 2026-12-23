//! What the document of an event says of its references and marks once an import has stored events with no tags
//! (docs/spec/api.md#res-event; docs/spec/data.md#import-meta-kinds).

use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_core::doc::{EventDoc, MissingWord, References, Source};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::{KindPolicy, Level};
use bigbrotr_query::{Budget, Collect, Filter, Query, Relays};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer};
use bigbrotr_store::ops::rebuild;
use bigbrotr_store::pg::rows::marked_day::Locator;
use tokio::sync::oneshot;

use crate::fixture::{CUT, Dir, NOV, OCT, Stored, exec, stored};
use crate::import::{Here, folder_of, line, write_dump};

/// No limit of the test's own: a statement on the shared server can wait for the disk.
const ANSWER: Budget = Budget {
    max_time: Duration::from_secs(3_600),
    max_rows_to_read: 1_000_000_000,
};

/// The fields of the document of an event that are `null` while the record can hold a kind 7, a kind 5 and a kind 62 with
/// no tags.
const MARKS: [&str; 4] = [
    "marks.deletion_requested",
    "marks.vanish_requested",
    "deletion_request",
    "vanish_request",
];

/// The note of these tests, by the author with the key 1.
fn note(at: u64) -> Stored {
    stored(1, at, 1, &[], "a note", CUT)
}

/// The reaction of `key` to `to`, and the requests of its author that mark it.
fn reaction(key: u8, to: &Stored) -> Stored {
    let at = to.event.created_at + u64::from(key);
    stored(key, at, 7, &[&["e", &to.id()]], "+", CUT)
}

fn deletion(of: &Stored) -> Stored {
    stored(1, of.event.created_at + 1, 5, &[&["e", &of.id()]], "", CUT)
}

fn vanish(of: &Stored) -> Stored {
    let all: &[&[&str]] = &[&["relay", "ALL_RELAYS"]];
    stored(1, of.event.created_at + 2, 62, all, "", CUT)
}

/// `e` as a source at `level` holds it, `full` or `meta`.
fn at(level: Level, e: Stored) -> Stored {
    match level {
        Level::Meta => e.at_meta(&[]),
        _ => e,
    }
}

/// The folder of `events`, each seen on relay 1.
async fn folder(events: Vec<Stored>) -> (Dir, PathBuf) {
    let events: Vec<(Stored, u32)> = events.into_iter().map(|e| (e, 1)).collect();
    folder_of(&events).await
}

/// An installation whose collect started once, with every kind at `full`.
async fn at_full() -> Here {
    let here = Here::new().await;
    let start = "INSERT INTO config_log (at, provenance, levels) VALUES (now64(3), 'all', '{\"default\":\"full\"}')";
    exec(&here.db, start).await;
    here
}

/// The core as the reader of the installation, with every kind at `full` in the file of today.
async fn core(here: &Here) -> Query {
    let reader = here.db.reader().await;
    let coordination = Coordination::connect(&here.db.postgres_url())
        .await
        .unwrap();
    let collect = Collect {
        runs: true,
        relays: Relays::Discovered,
    };
    let source = Source {
        name: None,
        npub: None,
    };
    Query::new(
        here.db.store_as(&reader).await,
        here.db.clickhouse_as(&reader),
        coordination,
        collect,
        KindPolicy::all(Level::Full),
        source,
    )
    .await
    .unwrap()
}

/// `deletion` as the job leaves it once it has read every request of the record: its own statement, and the requests to
/// vanish.
async fn requests_read(here: &Here) {
    let sql = include_str!("../../sql/deletion.sql")
        .replace("INSERT INTO deletion_next", "INSERT INTO deletion")
        .replace(
            "FROM day_new",
            "FROM (SELECT *, 0 AS readded FROM events FINAL)",
        );
    for sql in [
        "TRUNCATE TABLE deletion",
        &sql,
        "INSERT INTO deletion SELECT 'v', toString(pubkey), pubkey, '', max(created_at) FROM events FINAL \
         WHERE kind = 62 AND has(tags, ['relay', 'ALL_RELAYS']) GROUP BY pubkey",
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         VALUES ('deletion', 65535, 1, 1, [], 'ok', now64(3))",
    ] {
        exec(&here.db, sql).await;
    }
}

/// What the document of an event says that needs the tags of others: the references, the two marks by a request, and the
/// fields that `missing` names.
type Said = (Option<References>, [Option<bool>; 2], Vec<String>);

async fn doc_of(q: &Query, of: &Stored) -> EventDoc {
    q.event(&Input::Event(of.event.id), None, ANSWER)
        .await
        .unwrap()
}

fn said(doc: &EventDoc) -> Said {
    let words = doc.missing.0.iter();
    let missing = words
        .map(|(field, word)| {
            assert_eq!(*word, MissingWord::NotMeasured, "{field}");
            field.clone()
        })
        .collect();
    let marks = [doc.marks.deletion_requested, doc.marks.vanish_requested];
    (doc.references, marks, missing)
}

/// Nothing is known: each value is `null`, and `missing` names it.
fn unknown() -> Said {
    let missing = MARKS.iter().chain(&["references"]);
    let missing = missing.map(|field| (*field).to_owned()).collect();
    (None, [None; 2], missing)
}

/// The numbers and the marks of `of` by direct SQL over the bodies of the record.
async fn counted(here: &Here, of: &Stored) -> Said {
    let (id, author) = (of.id(), hex::encode(of.event.pubkey.0));
    let cites = format!("arrayExists(t -> t[1] = 'e' AND t[2] = '{id}', tags)");
    let sql = format!(
        "SELECT countIf(kind = 1 AND {cites}), countIf(kind = 7 AND {cites}), countIf(kind IN (6, 16) AND {cites}), \
           countIf(kind = 9735 AND {cites}), countIf(kind = 5 AND lower(hex(pubkey)) = '{author}' AND {cites}) > 0, \
           countIf(kind = 62 AND lower(hex(pubkey)) = '{author}' AND created_at >= {} \
             AND has(tags, ['relay', 'ALL_RELAYS'])) > 0 \
         FROM events FINAL",
        of.event.created_at
    );
    let row = here.db.clickhouse().query(&sql).fetch_one().await;
    let (cited_by_notes, reactions, reposts, zaps, deleted, vanished) = row.unwrap();
    let references = References {
        cited_by_notes,
        reactions,
        reposts,
        zaps,
    };
    let marks = [Some(deleted), Some(vanished)];
    (Some(references), marks, Vec::new())
}

/// `tags` holds the events of the record alone again, as once maintain has run the rebuild that a prune queued.
async fn rebuilt(here: &Here) {
    let free = DiskFreeMin::Bytes(0);
    rebuild::run(here.db.store(), Locator::Tags, free, &mut |_| {})
        .await
        .unwrap();
}

/// `prune --import n`, with the work that maintain does after it.
async fn import_pruned(here: &Here, n: u16) {
    let run = Action::Import(n.try_into().unwrap());
    let confirm = n.to_string();
    let doc = prune::apply(here.db.store(), run, Some(&confirm), false).await;
    assert!(doc.unwrap().id.is_some());
    rebuilt(here).await;
    requests_read(here).await;
}

/// The kinds at `meta` that the `imports` row of the run `n` names.
async fn named(here: &Here, n: u16) -> Vec<String> {
    let sql = format!("SELECT toString(arraySort(meta_kinds)) FROM imports FINAL WHERE id = {n}");
    here.ch(&sql).await
}

async fn imported(here: &Here, path: &Path, source: Option<&str>) -> u16 {
    here.import(path, source).await.unwrap().0.import_id
}

// Property: with every period at `full`, an import of a kind 7, a kind 5 and a kind 62 at `meta` leaves the references
// and both marks of the event that they name `null`, with the word in `missing`, never 0 or false: in the document, in its
// scan and in a page of events. The same import at `full` gives the numbers of the test's own SQL. Before the import, and
// after one at `full` alone, the values are known. An import of a kind at `meta` that no reference or mark reads changes
// nothing. Source of truth: docs/spec/api.md#res-event, and direct SQL over the bodies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta() {
    for level in [Level::Meta, Level::Full] {
        let here = at_full().await;
        let note = note(NOV);
        let own = here.file("own.jsonl");
        let other = stored(3, NOV + 9, 1984, &[], "a report", CUT);
        write_dump(&own, &[line(&note), line(&reaction(3, &note))]);
        imported(&here, &own, Some("own")).await;
        requests_read(&here).await;
        let q = core(&here).await;
        let before = said(&doc_of(&q, &note).await);
        assert_eq!(before, counted(&here, &note).await);
        assert_eq!(before.0.unwrap().reactions, 1);

        let (_dir, beside) = folder(vec![other.at_meta(&[])]).await;
        imported(&here, &beside, None).await;
        assert_eq!(said(&doc_of(&q, &note).await), before);

        let brought = vec![
            at(level, reaction(2, &note)),
            at(level, deletion(&note)),
            at(level, vanish(&note)),
        ];
        let (_dir, folder) = folder(brought).await;
        let n = imported(&here, &folder, None).await;
        requests_read(&here).await;
        let now = doc_of(&q, &note).await;
        let scan = q.event_scan(&note.event.id, NOV).await.unwrap();
        let by_id = format!(r#"{{"ids": ["{}"]}}"#, note.id());
        let page = q
            .events(&Filter::parse(by_id.as_bytes()).unwrap(), None, ANSWER)
            .await
            .unwrap();
        let item = &page.items.as_ref().unwrap()[0].marks;
        let of_item = [item.deletion_requested, item.vanish_requested];
        let want = if level == Level::Meta {
            assert_eq!(named(&here, n).await, ["[5,7,62]"]);
            let words: Vec<&str> = page.missing.0.iter().map(|(field, _)| &**field).collect();
            assert_eq!(
                words,
                [
                    "items.marks.deletion_requested",
                    "items.marks.vanish_requested"
                ]
            );
            unknown()
        } else {
            assert_eq!(named(&here, n).await, ["[]"]);
            let counted = counted(&here, &note).await;
            assert_eq!(counted.0.unwrap().reactions, 2);
            assert_eq!(counted.1, [Some(true); 2]);
            counted
        };
        assert_eq!((said(&now), said(&scan)), (want.clone(), want.clone()));
        assert_eq!(of_item, want.1);
    }
}

// Property: an import into a month that `prune --before` removed says the same: its rows are in no row of `facet_month`
// (`readded`), and the answer needs none. Source of truth: as in `import_at_meta`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta_removed_month() {
    for level in [Level::Meta, Level::Full] {
        let here = at_full().await;
        let note = note(OCT);
        let own = here.file("own.jsonl");
        write_dump(&own, &[line(&note)]);
        imported(&here, &own, Some("own")).await;
        let month = Month::parse("2026-11").unwrap();
        let confirm = Some("2026-11");
        let pruned = prune::before(here.db.store(), month, History::LiveOnly, confirm, false);
        assert_eq!(pruned.await.unwrap().months, [202_610]);
        rebuilt(&here).await;

        let brought = vec![
            note.clone(),
            at(level, reaction(2, &note)),
            at(level, deletion(&note)),
            at(level, vanish(&note)),
        ];
        let (_dir, folder) = folder(brought).await;
        imported(&here, &folder, None).await;
        requests_read(&here).await;
        let want = if level == Level::Meta {
            unknown()
        } else {
            counted(&here, &note).await
        };
        assert_eq!(said(&doc_of(&core(&here).await, &note).await), want);
    }
}

// Property: the values come back once no import has left an event of the kind at `meta`, and not before. The prune of an
// import at `full` of the same kind changes nothing. After the prune of the one at `meta` a kind is known again when none
// of its events is at `meta` any more, as one that another import brought in full; an event at `meta` that another import
// has too stays, so its kind stays unknown, though no `imports` row names it now; with that import it goes. Source of
// truth: the bodies that the prunes leave, by direct SQL, and docs/spec/data.md#import-meta-kinds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta_pruned() {
    let here = at_full().await;
    let note = note(NOV);
    let [own, richer, third] = ["own.jsonl", "richer.jsonl", "third.jsonl"].map(|f| here.file(f));
    write_dump(&own, &[line(&note)]);
    write_dump(&richer, &[line(&reaction(2, &note))]);
    write_dump(&third, &[line(&reaction(4, &note))]);
    let meta = |e: Stored| at(Level::Meta, e);
    let (_first, first) = folder(vec![
        meta(reaction(2, &note)),
        meta(reaction(3, &note)),
        meta(deletion(&note)),
        meta(vanish(&note)),
    ])
    .await;
    let (_second, second) = folder(vec![meta(deletion(&note))]).await;
    for (n, (path, source)) in (1..).zip([
        (&own, Some("own")),
        (&first, None),
        (&richer, Some("richer")),
        (&second, None),
        (&third, Some("third")),
    ]) {
        assert_eq!(imported(&here, path, source).await, n);
    }
    // the second folder brought no row: the record had its event at that level
    for (n, kinds) in [(2, "[5,7,62]"), (3, "[]"), (4, "[]"), (5, "[]")] {
        assert_eq!(named(&here, n).await, [kinds], "import {n}");
    }
    requests_read(&here).await;
    let q = core(&here).await;
    assert_eq!(said(&doc_of(&q, &note).await), unknown());

    import_pruned(&here, 5).await;
    assert_eq!(said(&doc_of(&q, &note).await), unknown());

    import_pruned(&here, 2).await;
    let (references, [_, vanished], _) = counted(&here, &note).await;
    assert_eq!(references.unwrap().reactions, 1);
    let missing = [MARKS[0], MARKS[2]].map(str::to_owned).to_vec();
    assert_eq!(
        said(&doc_of(&q, &note).await),
        (references, [None, vanished], missing)
    );

    import_pruned(&here, 4).await;
    let known = counted(&here, &note).await;
    assert_eq!(known.1, [Some(false); 2]);
    assert_eq!(said(&doc_of(&q, &note).await), known);
    // import 5 brought no event at `meta`, and the row of import 2 names those of that one
    let left = "SELECT concat(toString(id), ' ', arg) FROM prune_log FINAL ORDER BY id";
    assert_eq!(
        here.ch(left).await,
        [
            r#"1 {"import":5,"meta":[]}"#,
            r#"2 {"import":2,"meta":[5]}"#,
            r#"3 {"import":4,"meta":[]}"#,
        ]
    );
}

// Property: `prune --kinds 7 --to meta` takes the tags of the stored reactions, so the references are `null` from there,
// also with the file back at `full` and no start of collect in between, so no period at `meta`; `--to lean` keeps the
// tags, and the numbers. The marks, of other kinds, stay known.
// Source of truth: docs/spec/data.md#prune ("Order of `--to`"), docs/spec/api.md#res-event, and direct SQL over the bodies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kind_pruned_to_meta() {
    let here = at_full().await;
    let note = note(NOV);
    let own = here.file("own.jsonl");
    write_dump(&own, &[line(&note), line(&reaction(2, &note))]);
    imported(&here, &own, Some("own")).await;
    requests_read(&here).await;
    let q = core(&here).await;
    for (to, stores) in [(Poorer::Lean, Level::Lean), (Poorer::Meta, Level::Meta)] {
        let before = counted(&here, &note).await;
        assert_eq!(before.0.unwrap().reactions, 1);
        let action = Action::Kinds {
            list: KindList::parse("7").unwrap(),
            to: Some(to),
            before: None,
            stores: vec![stores],
        };
        let name = action.name();
        let doc = prune::apply(here.db.store(), action, Some(&name), false).await;
        assert_eq!(doc.unwrap().events, Some(1));
        rebuilt(&here).await;
        let now = said(&doc_of(&q, &note).await);
        match to {
            Poorer::Lean => assert_eq!(now, before),
            Poorer::Meta => assert_eq!(now, (None, before.1, vec!["references".to_owned()])),
        }
    }
}

// Property (race): an answer beside an import that brings reactions with their tags and without them, in one block, has
// the count from before the import or `null`, at any moment: never a count of some of them. Source of truth: the folder
// written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_beside_an_import() {
    let here = at_full().await;
    let note = note(NOV);
    let own = here.file("own.jsonl");
    write_dump(&own, &[line(&note)]);
    imported(&here, &own, Some("own")).await;
    let reactions = (2..60).map(|key| {
        let level = if key % 2 == 0 {
            Level::Meta
        } else {
            Level::Full
        };
        at(level, reaction(key, &note))
    });
    let (_dir, folder) = folder(reactions.collect()).await;
    let q = core(&here).await;
    let (end, mut ended) = oneshot::channel();
    let answers = async {
        let mut counts = Vec::new();
        while ended.try_recv().is_err() {
            let references = doc_of(&q, &note).await.references;
            counts.push(references.map(|r| r.reactions));
        }
        counts
    };
    let import = async {
        // the first answers are from before the import
        doc_of(&q, &note).await;
        imported(&here, &folder, None).await;
        end.send(()).unwrap();
    };
    let (counts, ()) = tokio::join!(answers, import);
    assert!(counts.iter().flatten().all(|n| *n == 0), "{counts:?}");
    assert_eq!(doc_of(&q, &note).await.references, None);
}
