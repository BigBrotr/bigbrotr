//! What the document of an event says of its references and marks once an import has stored events with no tags
//! (docs/spec/api.md#res-event; docs/spec/data.md#import-meta-kinds).

use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_core::doc::{EventDoc, MissingWord, References, Source};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::{KindPolicy, Level};
use bigbrotr_query::{Budget, Collect, Filter, Newest, Query, Relays};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer};
use bigbrotr_store::ops::rebuild;
use tokio::sync::oneshot;

use crate::fixture::{CUT, Dir, NOV, OCT, Stored, exec, stored};
use crate::import::{Here, folder_of, line, write_dump};

/// No limit of the test's own: a statement on the shared server can wait for the disk.
const ANSWER: Budget = Budget {
    max_time: Duration::from_secs(3_600),
    max_rows_to_read: 1_000_000_000,
};

/// The fields of the document of an event that are `null` while the record can hold a kind 7, a kind 5 and a kind 62
/// with no tags.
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

/// The reaction of `key` to `to`.
fn reaction(key: u8, to: &Stored) -> Stored {
    let at = to.event.created_at + u64::from(key);
    stored(key, at, 7, &[&["e", &to.id()]], "+", CUT)
}

/// The requests of `key`, the author of `of`, that mark it.
fn deletion(key: u8, of: &Stored) -> Stored {
    stored(
        key,
        of.event.created_at + 1,
        5,
        &[&["e", &of.id()]],
        "",
        CUT,
    )
}

fn vanish(key: u8, of: &Stored) -> Stored {
    let all: &[&[&str]] = &[&["relay", "ALL_RELAYS"]];
    stored(key, of.event.created_at + 2, 62, all, "", CUT)
}

/// The folder of `events`, each seen on relay 1.
async fn folder(events: Vec<Stored>) -> (Dir, PathBuf) {
    let events: Vec<(Stored, u32)> = events.into_iter().map(|e| (e, 1)).collect();
    folder_of(&events).await
}

/// An installation whose collect started once, with every kind at `full`.
async fn at_full() -> Here {
    let here = Here::new().await;
    here.db.make_views().await;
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
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let source = Source {
        name: None,
        npub: None,
    };
    Query::new(
        here.db.store_as(&reader).await,
        coordination,
        collect,
        KindPolicy::all(Level::Full),
        source,
    )
    .await
    .unwrap()
}

/// `deletion` as the job leaves it once it has read every request of the record: its own statement for one slice of all
/// of them, and the requests to vanish.
async fn requests_read(here: &Here) {
    exec(&here.db, "TRUNCATE TABLE deletion").await;
    let sql = include_str!("../../sql/deletion.sql")
        .replace("INSERT INTO deletion_slice", "INSERT INTO deletion")
        .replace("FROM day_new", "FROM (SELECT * FROM events FINAL)");
    (here.db.clickhouse().query(&sql))
        .param("a", 0)
        .param("b", u64::MAX)
        .param("i", "00".repeat(32))
        .param("j", "ff".repeat(32))
        .execute()
        .await
        .unwrap();
    for sql in [
        "INSERT INTO deletion (tk, target, author, scope, del_ca) \
         SELECT 'v', toString(pubkey), pubkey, '', max(created_at) FROM events FINAL WHERE kind = 62 \
         AND has(tags, ['relay', 'ALL_RELAYS']) GROUP BY pubkey",
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         VALUES ('deletion', 65535, 1, 1, [], 'ok', now64(3))",
    ] {
        exec(&here.db, sql).await;
    }
}

/// What the document of an event says that needs the tags of others: the references, the two marks by a request, and
/// the fields that `missing` names.
type Said = (Option<References>, [Option<bool>; 2], Vec<String>);

async fn doc_of(q: &Query, of: &Stored) -> EventDoc {
    let input = Input::Event(of.event.id);
    let found = q.event_found(&input, None, ANSWER).await.unwrap();
    q.event_marked(&found).await.unwrap()
}

fn said(doc: &EventDoc) -> Said {
    let words = doc.missing.0.iter();
    // where it was seen needs no tags: a scan does not read it, and says so with a word of its own
    let missing = words
        .filter(|(_, word)| *word != MissingWord::NotScanned)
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

/// Two imports at the time `at`, into a month that `prune --before` removed when `removed`. The first brings a
/// reaction, a deletion and a vanish at `full`, and a report at `meta`: every value is known, the numbers of the test's
/// own SQL. The second brings the three kinds at `meta`, the requests by the author of another note: each value that
/// needs them is `null`, in the document, in its scan and in a page of events, with its word in `missing`. A request
/// that was found before still marks its note.
async fn values_of_two_imports(at: u64, removed: bool) {
    let note = note(at);
    let other = stored(5, at, 1, &[], "another note", CUT);
    let own = [&note, &other, &reaction(3, &note)].map(line);
    let meta = |e: Stored| e.at_meta(&[]);
    let first = vec![
        note.clone(),
        other.clone(),
        reaction(2, &note),
        deletion(1, &note),
        vanish(1, &note),
        meta(stored(3, at + 9, 1984, &[], "a report", CUT)),
    ];
    let second = vec![
        meta(reaction(4, &note)),
        meta(deletion(5, &other)),
        meta(vanish(5, &other)),
    ];
    let (here, (_first, first), (_second, second)) =
        tokio::join!(at_full(), folder(first), folder(second));
    let dump = here.file("own.jsonl");
    write_dump(&dump, &own);
    imported(&here, &dump, Some("own")).await;
    let q = core(&here).await;
    if removed {
        let (month, confirm) = (Month::parse("2026-11").unwrap(), Some("2026-11"));
        let pruned = prune::before(here.db.store(), month, History::LiveOnly, confirm, false);
        assert_eq!(pruned.await.unwrap().months, [202_610]);
        rebuilt(&here).await;
    } else {
        requests_read(&here).await;
        let known = counted(&here, &note).await;
        assert_eq!((known.0.unwrap().reactions, known.1), (1, [Some(false); 2]));
        assert_eq!(said(&doc_of(&q, &note).await), known);
    }

    let n = imported(&here, &first, None).await;
    assert_eq!(named(&here, n).await, ["[1984]"]);
    requests_read(&here).await;
    let known = counted(&here, &note).await;
    let reactions = if removed { 1 } else { 2 };
    assert_eq!(
        (known.0.unwrap().reactions, known.1),
        (reactions, [Some(true); 2])
    );
    assert_eq!(said(&doc_of(&q, &note).await), known);
    let of_other = counted(&here, &other).await;
    assert_eq!(of_other.1, [Some(false); 2]);
    assert_eq!(said(&doc_of(&q, &other).await), of_other);
    assert_eq!(in_a_page(&q, &other).await, (of_other.1, vec![]));

    let n = imported(&here, &second, None).await;
    assert_eq!(named(&here, n).await, ["[5,7,62]"]);
    requests_read(&here).await;
    let marked = (None, known.1, vec!["references".to_owned()]);
    assert_eq!(said(&doc_of(&q, &note).await), marked);
    let scan = q.event_scan(&other.event.id, at).await.unwrap();
    for doc in [doc_of(&q, &other).await, scan] {
        assert_eq!(said(&doc), unknown());
    }
    let of_items = [
        "items.marks.deletion_requested",
        "items.marks.vanish_requested",
    ];
    assert_eq!(
        in_a_page(&q, &other).await,
        ([None; 2], of_items.map(str::to_owned).to_vec())
    );
}

/// The marks by a request of `of` in a page of events, and the fields that `missing` of the page names.
async fn in_a_page(q: &Query, of: &Stored) -> ([Option<bool>; 2], Vec<String>) {
    let by_id = format!(r#"{{"ids": ["{}"]}}"#, of.id());
    let filter = Filter::parse(by_id.as_bytes(), 0).unwrap();
    let page = q
        .events(&filter, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    let marks = &page.items.as_ref().unwrap()[0].marks;
    let words = page.missing.0.iter().map(|(field, _)| field.clone());
    let marks = [marks.deletion_requested, marks.vanish_requested];
    (marks, words.collect())
}

// Property: with every period at `full`, an import of a kind 7, a kind 5 and a kind 62 at `meta` leaves the references
// and both marks `null`, never 0 or false; the same kinds at `full`, and a kind at `meta` that no value reads, leave
// them known. Source of truth: docs/spec/api.md#res-event, and direct SQL over the bodies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta() {
    Box::pin(values_of_two_imports(NOV, false)).await;
}

// Property: an import into a month that `prune --before` removed says the same: its rows are in no row of `facet_month`
// (`readded`), and the answer needs none. Source of truth: as in `import_at_meta`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta_removed_month() {
    Box::pin(values_of_two_imports(OCT, true)).await;
}

// Property: the values come back once no import has left an event of the kind at `meta`, and not before. The prune of
// an import at `full` of the same kind changes nothing. After the prune of the one at `meta` a kind is known again when
// none of its events is at `meta` any more, as one that another import brought in full; an event at `meta` that another
// import has too stays, so its kind stays unknown, though no `imports` row names it now; with that import it goes.
// Source of truth: the bodies that the prunes leave, by direct SQL, and docs/spec/data.md#import-meta-kinds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_at_meta_pruned() {
    let note = note(NOV);
    let meta = |e: Stored| e.at_meta(&[]);
    let first = vec![
        meta(reaction(2, &note)),
        meta(reaction(3, &note)),
        meta(deletion(1, &note)),
        meta(vanish(1, &note)),
    ];
    let second = vec![meta(deletion(1, &note))];
    let (here, (_first, first), (_second, second)) =
        tokio::join!(at_full(), folder(first), folder(second));
    let [own, richer, third] = ["own.jsonl", "richer.jsonl", "third.jsonl"].map(|f| here.file(f));
    write_dump(&own, &[line(&note)]);
    write_dump(&richer, &[line(&reaction(2, &note))]);
    write_dump(&third, &[line(&reaction(4, &note))]);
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
            r#"2 {"import":2,"meta":[5],"unread":[62]}"#,
            r#"3 {"import":4,"meta":[],"unread":[5]}"#,
        ]
    );
}

// Property: a request at `meta` that a second import brought in full marks nothing in `deletion` until its next rebuild:
// after the prune of the first import the marks of a page stay `null`, and are true once the rebuild that the prune
// queued is done. The document of the event finds the request in the record, so its marks are true all the time. Source
// of truth: the bodies, by direct SQL, docs/spec/data.md#import-meta-kinds and docs/spec/api.md#res-event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raised_request_after_the_prune() {
    let note = note(NOV);
    let (request, vanish) = (deletion(1, &note), vanish(1, &note));
    let at_meta = [&request, &vanish].map(|e| e.clone().at_meta(&[]));
    let (here, (_dir, first)) = tokio::join!(at_full(), folder(at_meta.to_vec()));
    let pg = async |sql: &str| here.db.postgres().batch_execute(sql).await.unwrap();
    pg("INSERT INTO derived (tbl, done_ins, epoch, canon, state, updated) VALUES ('deletion', 20000, 1, 0, 'ok', now())")
        .await;
    let [own, richer] = ["own.jsonl", "richer.jsonl"].map(|f| here.file(f));
    write_dump(&own, &[line(&note)]);
    write_dump(&richer, &[line(&request), line(&vanish)]);
    imported(&here, &own, Some("own")).await;
    assert_eq!(imported(&here, &first, None).await, 2);
    requests_read(&here).await;
    imported(&here, &richer, Some("richer")).await;
    let run = Action::Import(2.try_into().unwrap());
    let doc = prune::apply(here.db.store(), run, Some("2"), false).await;
    let rebuilds = doc.unwrap().rebuilds;
    assert!(rebuilds.contains(&"rebuild:deletion".to_owned()));
    rebuilt(&here).await;

    let q = core(&here).await;
    let known = counted(&here, &note).await;
    assert_eq!(known.1, [Some(true); 2]);
    for state in ["queued", "running", "failed"] {
        pg(&format!(
            "UPDATE job SET state = '{state}' WHERE name = 'rebuild:deletion'"
        ))
        .await;
        assert_eq!(said(&doc_of(&q, &note).await), known, "{state}");
        assert_eq!(in_a_page(&q, &note).await.0, [None; 2], "{state}");
    }
    requests_read(&here).await;
    pg("UPDATE job SET state = 'done' WHERE name = 'rebuild:deletion'").await;
    assert_eq!(said(&doc_of(&q, &note).await), known);
    assert_eq!(in_a_page(&q, &note).await, (known.1, vec![]));
}

// Property: `prune --kinds 7 --to meta` takes the tags of the stored reactions, so the references are `null` from
// there, also with the file back at `full` and no start of collect in between, so no period at `meta`; `--to lean`
// keeps the tags, and the numbers. The marks, of other kinds, stay known.
// Source of truth: docs/spec/data.md#prune ("Order of `--to`"), docs/spec/api.md#res-event, and direct SQL over the
// bodies.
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
        let reaction = reaction(key, &note);
        if key % 2 == 0 {
            reaction.at_meta(&[])
        } else {
            reaction
        }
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
