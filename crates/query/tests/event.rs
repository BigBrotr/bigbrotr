//! The event document of the core: the marks of the event and the counts of the events that cite it
//! (docs/spec/api.md#res-event).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::doc::{
    EventDoc, EventRequest, GroupBy, Marks, MissingWord, PresenceWord, References,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{EventId, Kind, Level, PubKey};
use bigbrotr_query::{Newest, Query, ReadError, in_a_slot};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::testkit::{self, TempDb};

use common::whole::Whole as _;
use common::{
    A1, ALL, ANSWER, INS, T0, acknowledge, acknowledge_of, anonymous, bodies, budget, database,
    done, filter, query, query_storing, rebuild, run,
};

const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// A time of the insert day `INS` at the latest a day after it, so a version of this time can be the current one.
const AT: u64 = T0 - 86_400;

fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn bytes(hex: &str) -> [u8; 32] {
    hex::decode(hex).unwrap().try_into().unwrap()
}

fn input(n: u8) -> Input {
    Input::Event(EventId(bytes(&id(n))))
}

/// The bodies (n, kind, author, created_at, tags), one insert of one row each, with their rows in every locator.
async fn events(db: &TempDb, events: &[(u8, u16, &str, u64, String)]) {
    let rows: Vec<String> = events
        .iter()
        .map(|(n, kind, author, at, tags)| {
            format!(
                "({kind}, unhex('{author}'), {at}, unhex('{}'), unhex(repeat('00', 64)), {tags}, 'x', 1, 'full', {INS})",
                id(*n)
            )
        })
        .collect();
    let columns = "kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins";
    run(
        db,
        &format!("INSERT INTO events ({columns}) VALUES {}", rows.join(", ")),
    )
    .await;
    rebuild(db, &ALL).await;
}

fn marks(deletion: bool, expired: bool, vanish: bool, replaced: bool) -> Marks {
    Marks {
        deletion_requested: Some(deletion),
        expired: Some(expired),
        vanish_requested: Some(vanish),
        replaced,
    }
}

/// The kinds that `references` counts, from two direct queries that have to agree: over the rows of `tags`, each key
/// once, and over the tags of the stored bodies.
async fn direct(db: &TempDb, id: &str) -> References {
    let kinds = "kind IN (1, 6, 7, 16, 9735)";
    let mut answers = Vec::new();
    for sql in [
        format!(
            "SELECT kind, count() FROM (SELECT DISTINCT kind, created_at, pk4, id4 FROM tags \
             WHERE name = 'e' AND value = '{id}' AND {kinds}) GROUP BY kind"
        ),
        format!(
            "SELECT kind, uniqExact(id) FROM events \
             WHERE arrayExists(t -> t[1] = 'e' AND t[2] = '{id}', tags) AND {kinds} GROUP BY kind"
        ),
    ] {
        let rows: Vec<(u16, u64)> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
        let of = |kinds: &[u16]| {
            let of = rows.iter().filter(|(kind, _)| kinds.contains(kind));
            of.map(|(_, n)| n).sum()
        };
        answers.push(References {
            cited_by_notes: of(&[1]),
            reactions: of(&[7]),
            reposts: of(&[6, 16]),
            zaps: of(&[9735]),
        });
    }
    assert_eq!(answers[0], answers[1]);
    answers[0]
}

/// The words of the marks and of `references` in `missing`.
fn missing(doc: &EventDoc) -> Vec<(&str, MissingWord)> {
    let of = doc.missing.0.iter();
    of.map(|(field, word)| (field.as_str(), *word)).collect()
}

/// The parts of an event that a scan does not read, in every answer of it.
const NOT_SCANNED: [(&str, MissingWord); 3] = [
    ("sightings", MissingWord::NotScanned),
    ("presence", MissingWord::NotScanned),
    ("write_relays", MissingWord::NotScanned),
];

async fn get(q: &Query, n: u8) -> EventDoc {
    q.event(&input(n), None, ANSWER).await.unwrap()
}

// Property: a deleted, a vanished, an expired and a replaced event have their mark and no other, by id and, for the
// current version, by address; an event with none has four times false, also when its author asked one relay alone to
// forget him. `references` counts each stored note, reaction, repost of either kind and zap that cites the event with
// an `e` tag once: not twice for two such tags or for rows that the engine did not merge, and never an event of another
// kind, with another tag or that cites another event. Cited by none is four times 0. The scan, which has neither
// sightings nor presence, gives the same marks and references. A reader with a budget that holds the document and not
// the rows of a popular event gets the document with `references` null, and does not say that nobody asked to delete it. Source of truth: the events and the requests
// written here by the rules of docs/spec/data.md#current-state, the counts by hand, and `direct`.
#[tokio::test]
async fn marks_and_references() {
    let db = database().await;
    let none = "[]".to_owned();
    let cites = |n: u8| format!("[['e', '{}']]", id(n));
    let d = "[['d', 'a']]".to_owned();
    events(
        &db,
        &[
            (1, 1, A1, AT, none.clone()),
            (2, 1, A2, AT, none.clone()),
            (3, 1, A1, AT, "[['expiration', '1600000000']]".to_owned()),
            (4, 30023, A1, AT, d.clone()),
            (5, 30023, A1, AT + 1, d),
            (6, 1, A1, AT, none),
            // two notes, one of them with the tag twice, a reaction by each author and a second one, a repost of
            // each kind, two of the second, and a zap
            (20, 1, A2, AT + 1, cites(6)),
            (
                21,
                1,
                A2,
                AT + 2,
                format!(
                    "[['e', '{0}', '', 'root'], ['e', '{0}', '', 'reply'], ['e', '{1}']]",
                    id(6),
                    id(1)
                ),
            ),
            (22, 7, A1, AT + 1, cites(6)),
            (23, 7, A2, AT + 1, cites(6)),
            (24, 7, A2, AT + 2, cites(6)),
            (25, 6, A2, AT + 1, cites(6)),
            (26, 16, A2, AT + 1, cites(6)),
            (27, 16, A2, AT + 2, cites(6)),
            (28, 9735, A2, AT + 1, cites(6)),
            // an article and a deletion that cite it, a note that quotes it in another tag, a reaction to another event
            (30, 30024, A2, AT + 1, cites(6)),
            (31, 5, A2, AT + 1, cites(6)),
            (
                32,
                1,
                A2,
                AT + 1,
                format!("[['q', '{0}'], ['E', '{0}']]", id(6)),
            ),
            (33, 7, A2, AT + 1, cites(1)),
            // the requests of the two marked events
            (40, 5, A1, AT, cites(1)),
            (41, 62, A2, AT, "[['relay', 'ALL_RELAYS']]".to_owned()),
        ],
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{A1}'), '', {AT}), \
             ('e', unhex('{}'), unhex('{A2}'), '', {AT}), ('v', unhex('{A2}'), unhex('{A2}'), '', {AT}), \
             ('v', unhex('{A1}'), unhex('{A1}'), 'wss://r1.example.com', {AT})",
            id(1),
            id(6)
        ),
    )
    .await;
    run(&db, "SYSTEM STOP MERGES tags").await;
    run(&db, "INSERT INTO tags SELECT * FROM tags").await;
    done(&db, "deletion", 20_786, "ok").await;
    let q = query(&db).await;

    for (n, want) in [
        (1, marks(true, false, false, false)),
        (2, marks(false, false, true, false)),
        (3, marks(false, true, false, false)),
        (4, marks(false, false, false, true)),
        (5, marks(false, false, false, false)),
        (6, marks(false, false, false, false)),
    ] {
        let doc = get(&q, n).await;
        assert_eq!((doc.marks, missing(&doc)), (want, vec![]), "event {n}");
        assert_eq!(doc.references, Some(direct(&db, &id(n)).await), "event {n}");
        let scan = q.event_scan(&EventId(bytes(&id(n))), AT).await.unwrap();
        assert!(scan.sightings.is_none() && scan.presence.is_none());
        assert_eq!(
            (scan.marks, scan.references, missing(&scan)),
            (want, doc.references, NOT_SCANNED.to_vec()),
            "scan of event {n}"
        );
    }
    let address = Input::Address(Coordinate {
        kind: Kind(30_023),
        pubkey: PubKey(bytes(A1)),
        d: "a".to_owned(),
    });
    let current = q.event(&address, None, ANSWER).await.unwrap();
    assert_eq!(current.event.id, id(5));
    assert_eq!(current.marks, marks(false, false, false, false));
    let of = |cited_by_notes, reactions, reposts, zaps| {
        Some(References {
            cited_by_notes,
            reactions,
            reposts,
            zaps,
        })
    };
    assert_eq!(get(&q, 6).await.references, of(2, 3, 3, 1));
    assert_eq!(get(&q, 1).await.references, of(1, 1, 0, 0));
    assert_eq!(get(&q, 2).await.references, of(0, 0, 0, 0));

    // 50,000 reactions more
    run(
        &db,
        &format!(
            "INSERT INTO tags SELECT 'e', '{}', {AT} + number, 7, 'aaaa', 'bbbb' FROM numbers(50000)",
            id(6)
        ),
    )
    .await;
    assert_eq!(get(&q, 6).await.references, of(2, 50_003, 3, 1));
    let cut = q.event(&input(6), None, budget(20_000)).await.unwrap();
    assert_eq!(missing(&cut), [("references", MissingWord::OverBudget)]);
    let whole = get(&q, 6).await;
    assert_eq!((cut.references, cut.marks), (None, whole.marks));
    assert_eq!(
        (cut.event, cut.presence.map(|p| p.counts)),
        (whole.event, whole.presence.map(|p| p.counts))
    );
}

// Property: what the installation cannot know is null, with its word, and never false or 0. The job of the day is not
// needed to say that nobody asked. While `tags` can lack rows there is no count, and no request to delete found is no
// answer; after its rebuild there are both. A mark that the job has read holds then too. Where the installation stores no
// request, none found is no answer, but one that it has from before still marks its event; where it stores no reaction, or
// zaps without their tags, there is no count. A period that stored a kind at `meta` leaves its events with no tags after a
// raise too: a reaction and a request of that time are stored and in no count, so the answer is as while the kind is at
// `meta`. A period at `lean` or `skip` changes nothing. The scan says the same. Source of truth:
// docs/spec/api.md#conventions ("Missing words"), docs/spec/data.md#current-state ("Levels") and
// docs/spec/config.md#change-level.
#[tokio::test]
async fn not_known_is_null() {
    let db = database().await;
    let none = "[]".to_owned();
    events(
        &db,
        &[
            (1, 1, A1, AT, none.clone()),
            (2, 1, A1, AT, none),
            (3, 7, A2, AT, format!("[['e', '{}']]", id(1))),
        ],
    )
    .await;
    let q = query(&db).await;
    let unmarked = |deletion_requested, vanish_requested| Marks {
        deletion_requested,
        expired: Some(false),
        vanish_requested,
        replaced: false,
    };
    let (deletion, vanish) = ("marks.deletion_requested", "marks.vanish_requested");
    let one = Some(References {
        cited_by_notes: 0,
        reactions: 1,
        reposts: 0,
        zaps: 0,
    });
    let new = get(&q, 1).await;
    let no = Some(false);
    assert_eq!((new.marks, new.references), (unmarked(no, no), one));
    assert_eq!(missing(&new), []);
    let not_measured = MissingWord::NotMeasured;
    let (by_deletion, by_vanish) = ("deletion_request", "vanish_request");

    run(
        &db,
        &format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{A1}'), '', {AT})",
            id(1)
        ),
    )
    .await;
    done(&db, "deletion", 20_785, "ok").await;
    testkit::is_whole(db.postgres(), Locator::Tags, false).await;
    let gap = get(&q, 1).await;
    let marked = unmarked(Some(true), Some(false));
    assert_eq!((gap.marks, gap.references), (marked, None));
    // the record has no request of that mark
    let no_request = (by_deletion, not_measured);
    assert_eq!(missing(&gap), [no_request, ("references", not_measured)]);
    let gap = get(&q, 2).await;
    assert_eq!(gap.marks, unmarked(None, no));
    assert_eq!(
        missing(&gap),
        [deletion, by_deletion, "references"].map(|field| (field, not_measured))
    );
    testkit::is_whole(db.postgres(), Locator::Tags, true).await;
    assert_eq!(get(&q, 1).await.references, one);
    assert_eq!(get(&q, 2).await.marks, unmarked(no, no));

    let storing = async |kind: u16, level: Level| {
        let kinds = KindPolicy::new(&[(Selector::Kind(Kind(kind)), level)], Level::Full);
        query_storing(&db, kinds.unwrap()).await
    };
    let not_collected = MissingWord::NotCollected;
    let q = storing(5, Level::Skip).await;
    let doc = get(&q, 1).await;
    assert_eq!((doc.marks, missing(&doc)), (marked, vec![no_request]));
    let doc = get(&q, 2).await;
    assert_eq!(doc.marks, unmarked(None, Some(false)));
    assert_eq!(
        missing(&doc),
        [(deletion, not_collected), (by_deletion, not_collected)]
    );
    let doc = get(&storing(62, Level::Meta).await, 2).await;
    assert_eq!(doc.marks, unmarked(Some(false), None));
    assert_eq!(
        missing(&doc),
        [(vanish, not_measured), (by_vanish, not_measured)]
    );
    for (kind, level, word) in [
        (7, Level::Skip, not_collected),
        (9735, Level::Meta, not_measured),
    ] {
        let doc = get(&storing(kind, level).await, 1).await;
        assert_eq!((doc.references, doc.marks), (None, marked));
        assert_eq!(missing(&doc), [no_request, ("references", word)]);
    }

    let period = async |levels: &str| {
        run(
            &db,
            &format!("INSERT INTO config_log (at, provenance, levels) VALUES (now64(3), 'all', '{levels}')"),
        )
        .await;
    };
    let q = query(&db).await;
    period(r#"{"5":"skip","6":"lean","7":"skip","default":"full"}"#).await;
    let doc = get(&q, 2).await;
    assert_eq!(doc.marks, unmarked(Some(false), Some(false)));
    assert_eq!((get(&q, 1).await.references, missing(&doc)), (one, vec![]));
    // a reaction to event 1, and a request of its author to delete event 2, as `meta` stores them
    let bodies =
        [(4, 7, A2), (5, 5, A1)].map(|(n, kind, author)| (n, kind, author, AT, "[]".to_owned()));
    events(&db, &bodies).await;
    period(r#"{"7":"meta","default":"full"}"#).await;
    let doc = get(&q, 1).await;
    assert_eq!((doc.references, doc.marks), (None, marked));
    let no_references = ("references", not_measured);
    assert_eq!(missing(&doc), [no_request, no_references]);
    period(r#"{"default":"meta"}"#).await;
    period(r#"{"default":"full"}"#).await;
    let doc = get(&q, 1).await;
    assert_eq!(doc.marks, unmarked(Some(true), None));
    let unknown =
        [deletion, vanish, by_deletion, by_vanish, "references"].map(|field| (field, not_measured));
    assert_eq!(missing(&doc), unknown[1..]);
    let scan = q.event_scan(&EventId(bytes(&id(2))), AT).await.unwrap();
    for (doc, parts) in [(get(&q, 2).await, &[][..]), (scan, &NOT_SCANNED)] {
        assert_eq!((doc.references, doc.marks), (None, unmarked(None, None)));
        assert_eq!(missing(&doc), [parts, &unknown].concat());
    }
}

// Property: with every period at `full`, the rows of `imports` and `prune_log` say which kinds the record can hold with
// no tags: the references are `null` for a kind that they count, and each mark for the kind of its request, and no
// value of another kind. A run from before the list, and a done prune of an import that names none, stand for every
// kind; so does a list with an unknown part. The last prune of an import counts alone, before its end too once it names
// its kinds; a prune to `lean`, and a kind that no value reads, change nothing. Source of truth:
// docs/spec/data.md#import-meta-kinds, docs/spec/data.md#small-record (the `prune_log` row) and
// docs/spec/api.md#res-event.
#[tokio::test]
async fn kinds_with_no_tags() {
    let db = database().await;
    events(&db, &[(1, 1, A1, AT, "[]".to_owned())]).await;
    done(&db, "deletion", 20_786, "ok").await;
    run(
        &db,
        r#"INSERT INTO config_log (at, provenance, levels) VALUES (now64(3), 'all', '{"default":"full"}')"#,
    )
    .await;
    let q = query(&db).await;
    let import = |list: &str| format!("INSERT INTO imports (id, meta_kinds) VALUES (1, {list})");
    let pruned = |rows: &[(&str, &str, &str)]| {
        let row = |(id, (what, arg, state)): (usize, &(&str, &str, &str))| {
            format!("({}, '{what}', '{arg}', '{state}')", id + 1)
        };
        let rows: Vec<String> = rows.iter().enumerate().map(row).collect();
        let columns = "id, what, arg, state";
        format!(
            "INSERT INTO prune_log ({columns}) VALUES {}",
            rows.join(", ")
        )
    };
    let kinds = |list: &str| format!(r#"{{"kinds":{list},"to":"meta"}}"#);
    let (seven, five) = (kinds("[7]"), kinds("[5]"));
    // (rows, whether the references, the mark of a deletion and that of a vanish are known)
    for (sql, known) in [
        (import("[]"), [true; 3]),
        (import("[0, 30023]"), [true; 3]),
        (import("[9735, 30023]"), [false, true, true]),
        (import("[5]"), [true, false, true]),
        (import("[62, 1]"), [false, true, false]),
        (import("[NULL, 0]"), [false; 3]),
        ("INSERT INTO imports (id) VALUES (1)".to_owned(), [false; 3]),
        (pruned(&[("import", r#"{"import":1}"#, "done")]), [false; 3]),
        // it has not looked yet, and the `imports` row still names the kinds
        (
            pruned(&[("import", r#"{"import":1}"#, "running")]),
            [true; 3],
        ),
        (
            pruned(&[("import", r#"{"import":1,"meta":[5]}"#, "running")]),
            [true, false, true],
        ),
        // no rebuild of `deletion` waits
        (
            pruned(&[("import", r#"{"import":1,"meta":[],"unread":[5]}"#, "done")]),
            [true; 3],
        ),
        (
            pruned(&[
                ("import", r#"{"import":1,"meta":[5,7]}"#, "done"),
                ("import", r#"{"import":2,"meta":[7]}"#, "done"),
                ("months", "[202411]", "done"),
            ]),
            [false, true, true],
        ),
        (
            pruned(&[
                ("level", &seven, "running"),
                ("level", &five, "done"),
                ("level", r#"{"kinds":[62],"to":"lean"}"#, "done"),
            ]),
            [false, false, true],
        ),
        // the marked events alone lost their tags
        (
            pruned(&[("level", r#"{"marked":true,"to":"meta"}"#, "done")]),
            [true; 3],
        ),
    ] {
        run(&db, &sql).await;
        let doc = get(&q, 1).await;
        let marks = [doc.marks.deletion_requested, doc.marks.vanish_requested];
        let zero = known[0].then_some(References {
            cited_by_notes: 0,
            reactions: 0,
            reposts: 0,
            zaps: 0,
        });
        let no = |is_known: bool| is_known.then_some(false);
        assert_eq!(
            (doc.references, marks),
            (zero, [no(known[1]), no(known[2])]),
            "{sql}"
        );
        for table in ["imports", "prune_log"] {
            run(&db, &format!("TRUNCATE TABLE {table}")).await;
        }
    }
}

// Property: the values of a kind that a period, an import or a prune left with no tags are known again once a refetch
// of the kind that started after the end of each of them has left no event at `meta`: the newest `done` row of
// `refetch:<kind>` says it. An import or a prune that has not ended holds them `null`. A mark waits for a rebuild of
// `deletion` that started after the end of the refetch too, as the table has the tags of a raised request from there
// on. Source of truth: docs/spec/collect.md#refetch, "What says that a raise is served",
// docs/spec/statistics.md#richer-rows and docs/spec/api.md#res-event.
#[tokio::test]
async fn known_again_after_a_refetch() {
    // (name, state, started, ended, the end of the checkpoint)
    type Row<'a> = (&'a str, &'a str, u32, u32, &'a str);
    type Case<'a> = (Vec<Row<'a>>, [bool; 5]);
    const NONE: &str = r#"{"left":{}}"#;
    const LEAN: &str = r#"{"left":{"lean":4}}"#;
    const META: &str = r#"{"left":{"lean":4,"meta":1}}"#;

    // known in the document alone: the requests are in the record, and not in the table of the job yet
    const DELETION: [bool; 5] = [false, true, false, false, false];

    let db = database().await;
    events(&db, &[(1, 1, A1, AT, "[]".to_owned())]).await;
    done(&db, "deletion", 20_786, "ok").await;
    let q = query(&db).await;
    let full = r#"INSERT INTO config_log (at, provenance, levels) VALUES
        (toDateTime64(100, 3), 'all', '{"default":"full"}')"#;
    // `meta` for the three kinds from the second 100 to 200
    let raised = r#"INSERT INTO config_log (at, provenance, levels) VALUES
        (toDateTime64(100, 3), 'all', '{"5":"meta","62":"meta","7":"meta","default":"full"}'),
        (toDateTime64(200, 3), 'all', '{"default":"full"}')"#;
    let import = format!("{full}; INSERT INTO imports (id, meta_kinds) VALUES (3, [7])");
    let prune = |state: &str| {
        let row = format!(
            r#"(1, 'level', '{{"kinds":[7],"to":"meta"}}', '{state}', toDateTime64(200, 3))"#
        );
        format!("{full}; INSERT INTO prune_log (id, what, arg, state, updated) VALUES {row}")
    };
    let refetch = |started, end| ("refetch:7", "done", started, started + 50, end);
    let of_import = |state| ("import:3", state, 100, 200, "{}");
    let raised_5 = ("refetch:5", "done", 201, 250, NONE);
    let rebuilt = |state, started| ("rebuild:deletion", state, started, started + 50, "{}");
    // the rows of the record, and for them: job rows, and whether the references, the mark of a deletion and that of a
    // vanish are known, then the two marks of an item of a list
    let cases: [(&str, Vec<Case>); 4] = [
        (
            raised,
            vec![
                (vec![], [false; 5]),
                (vec![refetch(201, NONE)], [true, false, false, false, false]),
                (vec![refetch(201, LEAN)], [true, false, false, false, false]),
                (vec![refetch(201, META)], [false; 5]),
                (vec![refetch(201, "{}")], [false; 5]),
                (vec![refetch(199, NONE)], [false; 5]),
                (vec![("refetch:7", "failed", 201, 250, NONE)], [false; 5]),
                (
                    vec![refetch(201, META), refetch(300, NONE)],
                    [true, false, false, false, false],
                ),
                (vec![refetch(201, NONE), refetch(300, META)], [false; 5]),
                (
                    vec![refetch(201, NONE), ("refetch:7", "running", 300, 300, "{}")],
                    [true, false, false, false, false],
                ),
                (vec![raised_5], DELETION),
                (vec![raised_5, rebuilt("done", 249)], DELETION),
                (vec![raised_5, rebuilt("running", 251)], DELETION),
                (
                    vec![raised_5, rebuilt("done", 251)],
                    [false, true, false, true, false],
                ),
                (
                    vec![("refetch:62", "done", 201, 250, LEAN), rebuilt("done", 251)],
                    [false, false, true, false, true],
                ),
            ],
        ),
        (
            &import,
            vec![
                (vec![refetch(201, NONE)], [false, true, true, true, true]),
                (
                    vec![of_import("running"), refetch(201, NONE)],
                    [false, true, true, true, true],
                ),
                (
                    vec![of_import("done"), refetch(199, NONE)],
                    [false, true, true, true, true],
                ),
                (vec![of_import("done"), refetch(201, NONE)], [true; 5]),
            ],
        ),
        (
            &prune("done"),
            vec![
                (vec![refetch(199, NONE)], [false, true, true, true, true]),
                (vec![refetch(201, NONE)], [true; 5]),
            ],
        ),
        (
            &prune("running"),
            vec![(vec![refetch(201, NONE)], [false, true, true, true, true])],
        ),
    ];
    for (record, cases) in cases {
        for table in ["config_log", "imports", "prune_log"] {
            run(&db, &format!("TRUNCATE TABLE {table}")).await;
        }
        for sql in record.split("; ") {
            run(&db, sql).await;
        }
        for (jobs, known) in cases {
            let mut sql = "DELETE FROM job".to_owned();
            for (name, state, started, ended, end) in &jobs {
                sql += &format!(
                    "; INSERT INTO job (name, state, started, ended, checkpoint) VALUES ('{name}', '{state}', \
                     to_timestamp({started}), to_timestamp({ended}), '{{\"end\":{end}}}')"
                );
            }
            db.postgres().batch_execute(&sql).await.unwrap();
            let doc = get(&q, 1).await;
            let marks = [doc.marks.deletion_requested, doc.marks.vanish_requested];
            let list = filter(&format!(r#"{{"ids": ["{}"]}}"#, id(1)));
            let page = q
                .events(&list, Newest::OfAnyDate, None, ANSWER)
                .await
                .unwrap();
            let item = page.items.unwrap()[0].marks;
            let is_known = [
                doc.references.is_some(),
                marks[0].is_some(),
                marks[1].is_some(),
                item.deletion_requested.is_some(),
                item.vanish_requested.is_some(),
            ];
            assert_eq!(is_known, known, "{record}\n{jobs:?}");
        }
    }
}

// Property: the reads of one request run one statement at a time, in the one slot that it has: the event with its marks
// and its references, each of the two parts of an event page, a count with its coverage and its citation, a list with the
// marks of its items, an author. Source of truth: `reading::in_a_slot`, which stops at a second statement; that it does is
// seen with two counts at once.
#[tokio::test]
async fn one_slot_has_one_statement() {
    let db = database().await;
    let rows = [
        (1, 1, A1, AT, "[]".to_owned()),
        (2, 5, A1, AT + 1, format!("[['e', '{}']]", id(1))),
        (3, 1, A2, AT + 2, format!("[['e', '{}']]", id(1))),
    ];
    events(&db, &rows).await;
    acknowledge(&db, &[T0 * 1_000 + 7]).await;
    let q = query(&db).await;
    let f = filter(&format!(r#"{{"authors": ["{A1}"]}}"#));
    let in_turn = in_a_slot(async {
        let doc = get(&q, 1).await;
        assert_eq!(doc.deletion_request.unwrap().id, id(2));
        assert_eq!(doc.references.unwrap().cited_by_notes, 1);
        for by in [None, Some(GroupBy::Kind)] {
            let doc = q.count(&f, by, ANSWER).await.unwrap();
            assert_eq!(doc.count, Some(2));
        }
        let doc = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(doc.items.unwrap().len(), 2);
        let found = q.event_found(&input(1), None, ANSWER).await.unwrap();
        q.event_marked(&found).await.unwrap();
        q.event_seen(&found, Some((&PresenceWord::ALL, 5)))
            .await
            .unwrap();
        q.author(&PubKey(bytes(A1)), ANSWER).await.unwrap();
    });
    Box::pin(in_turn).await;
    let two = in_a_slot(async move {
        let count = || q.count(&f, None, ANSWER);
        tokio::join!(count(), count())
    });
    assert!(tokio::spawn(two).await.unwrap_err().is_panic());
}

// Property: a request of the author that came with its event, or a second later, marks the event at once: before the job
// has closed a day, and after it closed one that does not have the request; the document names the request, and says up to
// when no request found is none. One of another author changes nothing, also where the two public keys begin alike, nor
// one whose address begins as that of the event or names another kind, author or `d`. The view of one event in SQL says
// the same; where it finds none it is null before the first closed day. A visitor gets the same document of each, and of
// a private message whose deletion was asked the answer of an id that nothing has. An author of 60,000 requests costs
// the rows of one. Source of truth: docs/spec/data.md#current-state, the requests written here, and `system.query_log`.
#[tokio::test]
async fn deletion_of_today() {
    let db = database().await;
    let like_a1 = format!("{}{}", &A1[..8], &A2[8..]);
    let d = |d: &str| format!("[['d', '{d}']]");
    let of = |tag: &str, value: &str| format!("[['{tag}', '{value}']]");
    let rows = [
        (1, 1, A1, AT, "[]".to_owned()),
        (2, 1, A1, AT, "[]".to_owned()),
        (3, 30_023, A1, AT, d("a")),
        (4, 30_023, A1, AT, d("ab")),
        (5, 0, A1, AT, "[]".to_owned()),
        (6, 1, A2, AT, "[]".to_owned()),
        (7, 4, A1, AT, of("p", A2)),
        (19, 5, A1, AT + 98, of("e", &id(7))),
        // the requests: of the author, of another one, of one whose key begins as that of the author
        (10, 5, A1, AT + 98, of("e", &id(1))),
        (11, 5, A2, AT + 98, of("e", &id(2))),
        (12, 5, &like_a1, AT + 98, of("e", &id(2))),
        (13, 5, A1, AT + 1, of("a", &format!("30023:{A1}:a"))),
        (14, 5, A1, AT + 1, of("a", &format!("30024:{A1}:ab"))),
        (15, 5, A1, AT + 1, of("a", &format!("30023:{A2}:ab"))),
        (16, 5, A1, AT + 1, of("a", &format!("0:{A2}:"))),
        (17, 62, A2, AT, of("relay", "ALL_RELAYS")),
        (18, 62, A1, AT - 1, of("relay", "ALL_RELAYS")),
    ];
    events(&db, &rows).await;
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    assert_eq!(get(&q, 1).await.marks_as_of_ms, None);
    // each lane has rows that the other has passed, so the document is whole up to the lane that is behind
    let w = T0 * 1_000 + 7;
    acknowledge(&db, &[w + 60_000]).await;
    let of_live = i64::try_from(w + 60_000).ok();
    assert_eq!(
        get(&q, 1).await.marks_as_of_ms,
        of_live,
        "no epoch of history"
    );
    acknowledge_of(&db, "bulk", &[w]).await;
    // the job has closed no day, then one before the requests
    for day in [None, Some(INS - 1)] {
        if let Some(day) = day {
            done(&db, "deletion", day, "ok").await;
        }
        for (n, deletion, vanish) in [
            (1, Some((10, AT + 98)), None),
            (2, None, None),
            (3, Some((13, AT + 1)), None),
            (4, None, None),
            (5, None, None),
            (6, None, Some((17, AT))),
        ] {
            let doc = get(&q, n).await;
            assert_eq!(get(&visitor, n).await, doc, "{n}");
            let of = |request: Option<EventRequest>| request.map(|r| (r.id, r.created_at));
            let want = |request: Option<(u8, u64)>| request.map(|(n, at)| (id(n), at));
            let marks = [doc.marks.deletion_requested, doc.marks.vanish_requested];
            assert_eq!(
                marks,
                [Some(deletion.is_some()), Some(vanish.is_some())],
                "{n}"
            );
            assert_eq!(
                (
                    of(doc.deletion_request.clone()),
                    of(doc.vanish_request.clone())
                ),
                (want(deletion), want(vanish)),
                "{n}"
            );
            assert_eq!(missing(&doc), [], "{n}");
            assert_eq!(doc.marks_as_of_ms, i64::try_from(w).ok(), "{n}");
            let sql = format!(
                "SELECT deletion_requested, vanish_requested FROM bb.event_by_id(id = '{}')",
                id(n)
            );
            let sql = db.clickhouse().query(&target.statement(&sql));
            let of_view: (Option<bool>, Option<bool>) = sql.fetch_one().await.unwrap();
            let want = |is_found: bool| (is_found || day.is_some()).then_some(is_found);
            assert_eq!(
                of_view,
                (want(deletion.is_some()), want(vanish.is_some())),
                "{n}"
            );
        }
    }
    assert!(get(&q, 7).await.deletion_request.is_some());
    for hidden_or_none in [7, 99] {
        let refused = visitor.event(&input(hidden_or_none), None, ANSWER).await;
        assert!(matches!(refused, Err(ReadError::NotShown)), "{refused:?}");
    }
    let asked = get(&q, 1).await.asked();
    let said = format!(
        "its author asked for its deletion 2026-11-29 00:54:58 UTC, request {}…",
        &id(10)[..8]
    );
    assert!(asked.len() == 1 && asked[0].starts_with(&said), "{asked:?}");
    let asked = get(&q, 2).await.asked();
    assert_eq!(
        asked,
        ["no stored request of its author to delete it up to 2026-11-30 00:53:20 UTC"]
    );
    acknowledge_of(&db, "bulk", &[w + 120_000]).await;
    assert_eq!(
        get(&q, 2).await.marks_as_of_ms,
        of_live,
        "live behind history"
    );

    let author = format!("unhex('{A1}')");
    let at = format!("{AT} + number");
    let other = "[['e', lower(hex(SHA256(toString(number))))]]";
    bodies(&db, "r", 60_000, ["5", &author, &at, other]).await;
    rebuild(&db, &ALL).await;
    assert!(get(&q, 1).await.deletion_request.is_some());
    let read: Vec<u64> = db
        .query_log(
            "SELECT max(read_rows) FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND (query LIKE '%SELECT \\'deletion\\', lower(hex(id))%' OR query LIKE '%SELECT DISTINCT created_at FROM (%')",
            1,
        )
        .await;
    assert!(read[0] < 60_000 / 2, "{read:?}");
}

mod lookup {
    use super::*;

    /// The kind 5 of the stored events as the job reads them: its own statement for one slice of all of them, as this
    /// crate may not depend on the crate of the jobs. The vanish requests with `ALL_RELAYS` beside them.
    async fn requests(db: &TempDb) {
        let sql = include_str!("../../jobs/sql/deletion.sql")
            .replace("INSERT INTO deletion_slice", "INSERT INTO deletion")
            .replace("FROM day_new", "FROM (SELECT *, 0 AS readded FROM events)");
        (db.clickhouse().query(&sql))
            .param("a", 0)
            .param("b", u64::MAX)
            .param("i", "00".repeat(32))
            .param("j", "ff".repeat(32))
            .execute()
            .await
            .unwrap();
        let vanish = "INSERT INTO deletion (tk, target, author, scope, del_ca) \
                      SELECT 'v', toString(pubkey), pubkey, '', max(created_at) FROM events \
                      WHERE kind = 62 AND has(tags, ['relay', 'ALL_RELAYS']) GROUP BY pubkey";
        run(db, vanish).await;
        let scoped = "INSERT INTO deletion (tk, target, author, scope, del_ca) \
                      SELECT 'v', toString(pubkey), pubkey, 'wss://r1.example', max(created_at) \
                      FROM events WHERE kind = 62 AND NOT has(tags, ['relay', 'ALL_RELAYS']) GROUP BY pubkey";
        run(db, scoped).await;
        done(db, "deletion", INS, "ok").await;
    }

    fn request(n: u8, created_at: u64) -> Option<EventRequest> {
        let id = id(n);
        Some(EventRequest { id, created_at })
    }

    // Property: a marked event names the request that marks it, a kind 5 of its author by its id or by its coordinate
    // and a kind 62 with `ALL_RELAYS`: the newest of two valid ones, the lowest id of two in one second. An event that
    // only another author asked to delete has no mark and no request; one with a request older than itself by its
    // coordinate, or a vanish of some relays, has none either. A coordinate whose `d` is hostile text of 200,000 bytes,
    // more than a parameter of a statement can hold, finds its request too, and the scan says the same. A request that
    // the record holds no more leaves its mark and a `null` with `not_measured`. Source of truth: the events written
    // here and the rules of docs/spec/data.md#current-state.
    #[tokio::test]
    async fn marked_event_names_its_request() {
        let db = database().await;
        let e = |n: u8| format!("['e', '{}']", id(n));
        let list = |tags: &[String]| format!("[{}]", tags.join(", "));
        let none = "[]".to_owned();
        let long = "\\'%{}\\\\ ".repeat(40_000);
        let long_d = format!("['d', '{long}']");
        let all_relays = "[['relay', 'wss://r1.example'], ['relay', 'ALL_RELAYS']]".to_owned();
        const A3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
        events(
            &db,
            &[
                (1, 1, A1, AT, none.clone()),
                (2, 1, A1, AT, none.clone()),
                (3, 30_023, A1, AT, "[['d', 'a']]".to_owned()),
                (4, 30_023, A1, AT, list(&[long_d])),
                (5, 0, A1, AT, none.clone()),
                (6, 1, A3, AT, none.clone()),
                (7, 1, A2, AT, none.clone()),
                (8, 30_023, A1, AT, "[['d', 'old']]".to_owned()),
                // event 1: an old request, two in one second, one of another author, one that names another event
                (20, 5, A1, AT - 9, list(&[e(1)])),
                (23, 5, A1, AT + 5, list(&[e(9), e(1)])),
                (22, 5, A1, AT + 5, list(&[e(1)])),
                (21, 5, A2, AT + 7, list(&[e(1), e(2)])),
                (24, 5, A1, AT + 5, list(&[e(9)])),
                // by the id at one time and by the coordinate at a later one
                (25, 5, A1, AT + 1, list(&[e(3)])),
                (26, 5, A1, AT + 2, format!("[['a', '30023:{A1}:a']]")),
                (27, 5, A1, AT + 3, format!("[['a', '30023:{A1}:{long}']]")),
                (28, 5, A1, AT, format!("[['a', '0:{A1}:']]")),
                (29, 5, A1, AT - 1, format!("[['a', '30023:{A1}:old']]")),
                // a vanish of every relay, twice, and one of a relay alone
                (30, 62, A3, AT, all_relays.clone()),
                (31, 62, A3, AT + 4, all_relays),
                (
                    32,
                    62,
                    A3,
                    AT + 6,
                    "[['relay', 'wss://r1.example']]".to_owned(),
                ),
                // the request to vanish that a kind 5 names stays: NIP-62
                (33, 5, A3, AT + 9, list(&[e(32)])),
            ],
        )
        .await;
        requests(&db).await;
        let (q, visitor) = (query(&db).await, anonymous(&db).await);
        let check = async |n: u8, deletion: Option<EventRequest>, vanish: Option<EventRequest>| {
            let scan = q.event_scan(&EventId(bytes(&id(n))), AT).await.unwrap();
            let docs = [
                (get(&q, n).await, &[][..]),
                (get(&visitor, n).await, &[]),
                (scan, &NOT_SCANNED),
            ];
            for (doc, parts) in docs {
                let marks = (doc.marks.deletion_requested, doc.marks.vanish_requested);
                assert_eq!(
                    marks,
                    (Some(deletion.is_some()), Some(vanish.is_some())),
                    "event {n}"
                );
                assert_eq!(
                    (&doc.deletion_request, &doc.vanish_request),
                    (&deletion, &vanish),
                    "event {n}"
                );
                assert_eq!(missing(&doc), parts, "event {n}");
            }
        };
        check(1, request(22, AT + 5), None).await;
        check(2, None, None).await;
        check(3, request(26, AT + 2), None).await;
        check(4, request(27, AT + 3), None).await;
        check(5, request(28, AT), None).await;
        check(6, None, request(31, AT + 4)).await;
        check(7, None, None).await;
        check(8, None, None).await;
        check(32, None, None).await;

        let remove = async |n: u8| {
            let sql = format!("DELETE FROM events WHERE id = unhex('{}')", id(n));
            run(&db, &sql).await;
        };
        remove(31).await;
        check(6, None, request(30, AT)).await;
        remove(30).await;
        let gone = get(&q, 6).await;
        assert_eq!(
            (gone.marks.vanish_requested, gone.vanish_request.clone()),
            (Some(true), None)
        );
        assert_eq!(
            missing(&gone),
            [("vanish_request", MissingWord::NotMeasured)]
        );
    }

    // Property: a budget that holds the document and not the rows of the events that cite it leaves `references` null and
    // named `over_budget`, and the marks as they are; the budget of an answer gives the count. Requests of so many keys
    // that begin as the author that the read cannot look at each leave the mark null, never `false`, but one that the job
    // has read. A budget of one row holds no event, so the whole document is refused. Source of truth: the rows of `tags`
    // written here.
    #[tokio::test]
    async fn over_budget_names_the_part() {
        let db = database().await;
        events(&db, &[(1, 1, A1, AT, "[]".to_owned())]).await;
        let citing = |kind: u16, author: &str| {
            format!(
                "INSERT INTO tags SELECT 'e', '{}', {AT} + number, {kind}, {author}, 'bbbb' FROM numbers(50000)",
                id(1)
            )
        };
        run(&db, &citing(7, "'aaaa'")).await;
        done(&db, "deletion", INS, "ok").await;
        let q = query(&db).await;
        let cut = q.event(&input(1), None, budget(20_000)).await.unwrap();
        let over_budget = |field| (field, MissingWord::OverBudget);
        assert_eq!(missing(&cut), [over_budget("references")]);
        assert_eq!(
            (cut.references, cut.marks.deletion_requested),
            (None, Some(false))
        );
        let whole = get(&q, 1).await;
        assert_eq!(missing(&whole), []);
        assert_eq!(whole.references.unwrap().reactions, 50_000);

        run(&db, &citing(5, &format!("substring(unhex('{A1}'), 1, 4)"))).await;
        let (mark, request) = ("marks.deletion_requested", "deletion_request");
        let many = get(&q, 1).await;
        assert_eq!(many.marks.deletion_requested, None);
        assert_eq!(missing(&many), [mark, request].map(over_budget));
        let asked = "INSERT INTO deletion (tk, target, author, scope, del_ca) \
                     SELECT 'e', substring(id, 1, 32), pubkey, '', created_at FROM events";
        run(&db, asked).await;
        let many = get(&q, 1).await;
        assert_eq!(many.marks.deletion_requested, Some(true));
        assert_eq!(missing(&many), [over_budget(request)]);
        common::too_broad(&q.event(&input(1), None, budget(1)).await.unwrap_err());
    }
}
