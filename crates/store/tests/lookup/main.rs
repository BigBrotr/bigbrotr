//! `store::lookup` as the user `reader`: one event, its sightings and its presence words (docs/spec/api.md#res-event,
//! docs/spec/api.md#res-sightings, docs/spec/data.md#presence, docs/spec/data.md#current-state), the addresses of
//! the relay counts (docs/spec/api.md#res-relays), and the relay documents (docs/spec/api.md#res-relay).
#![allow(clippy::unwrap_used, clippy::panic)]

mod addresses;
mod checks;
mod fixture;
mod names;
mod presence;
mod relays;
#[path = "../../../bigbrotr/tests/common/schema.rs"]
mod schema;
mod versions;
mod world;

use bigbrotr_core::doc::{
    EventDoc, MissingWord, Provenance, SeenWord, Sighting, Stored, WriteRelayCounts,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::time::{Axis, End};
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::lookup::{self, LookupError, Plan, Word};
use bigbrotr_store::migrations::Target;
use bigbrotr_store::ops::{Hooks, rebuild, repair};
use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::testkit::TempDb;

use fixture::{DAY, Ev, HOUR, INS, NOW_MS, Rec, S0, Sg, Ss, hex_of, instant};

/// `sql` with the names of the views of `db`, as migrate names them.
fn views(db: &TempDb, sql: &str) -> String {
    Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    }
    .statement(sql)
}

fn id(hex: &str) -> EventId {
    EventId(hex::decode(hex).unwrap().try_into().unwrap())
}

fn key(hex: &str) -> PubKey {
    PubKey(hex::decode(hex).unwrap().try_into().unwrap())
}

/// created_at of the events of these tests: 2026-11-27 07:20 UTC.
const C0: u64 = 1_795_800_000;

fn relay(n: u32) -> (u32, String) {
    (n, format!("wss://w{n}.example"))
}

fn r_tag(url: &str, marker: Option<&str>) -> Vec<String> {
    let mut t = vec!["r".to_owned(), url.to_owned()];
    t.extend(marker.map(str::to_owned));
    t
}

async fn write_relays(store: &bigbrotr_store::Store, e: &Ev) -> Option<WriteRelayCounts> {
    lookup::event(store, &Input::Event(id(&e.id)), Some(S0 + 5 * DAY), NOW_MS)
        .await
        .unwrap()
        .doc
        .write_relays
        .map(Into::into)
}

// Property: the write relays of an event come from the author's kind 10002 version that held at its created_at: a
// newer version does not change the answer, a version dated more than a day after its arrival does not compete, and
// a version stored at meta gives null. Its relays with no marker or `write`, once per canonical relay, each with the
// presence word of the event; a `read` relay, a URL the rules refuse and a second spelling of one relay are not
// counted again; a declared relay that is not collected counts unknown. Source of truth: docs/spec/api.md#res-event
// and docs/spec/data.md#current-state, read by hand against the rows below.
#[tokio::test]
async fn write_relays_at_created_at() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let e = Ev::new(&hex_of(1, 1), &author, 1, C0);
    let mut list = Ev::new(&hex_of(1, 2), &author, 10_002, C0 - 1_000);
    list.tags = vec![
        r_tag("wss://w1.example", None),
        r_tag("WSS://W1.example/", None),
        r_tag("wss://w2.example", Some("write")),
        r_tag("wss://w3.example", Some("read")),
        r_tag("wss://w4.example", None),
        r_tag("not a relay", None),
        vec!["p".to_owned(), author.clone()],
    ];
    let mut rec = Rec {
        relays: vec![relay(1), relay(2), relay(3)],
        events: vec![e.clone(), list.clone()],
        ..Rec::default()
    };
    // w1 served the event; an ok session of w2 covered its time without it; w4 is not in the registry; w3 is `read`
    rec.sightings.push(Sg::of(&e, 1, "live", S0));
    rec.sightings
        .push(Sg::of(&list, 1, "live", (1_795_799_000 * 1_000) + 500));
    let mut live = Ss::ok(2_000, 1, "live", 0, 1, S0 + HOUR);
    (live.t_to, live.started) = (0, S0 - HOUR);
    rec.sessions.push(live);
    rec.sessions
        .push(Ss::ok(2_001, 2, "req", C0 - 10, C0 + 10, S0 + HOUR));
    rec.sessions
        .push(Ss::ok(2_002, 3, "req", C0 - 10, C0 + 10, S0 + HOUR));
    rec.sightings.push(Sg::of(&e, 3, "req", S0));
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let want = WriteRelayCounts {
        relay_list: list.id.clone(),
        list_created_at: list.created_at,
        declared: 3,
        served: 1,
        announced: 0,
        absent: 1,
        unknown: 1,
    };
    assert_eq!(write_relays(&store, &e).await, Some(want.clone()));

    // a newer version, and a version at or before created_at whose created_at is two days after its arrival
    let mut newer = Ev::new(&hex_of(1, 3), &author, 10_002, C0 + 1_000);
    newer.tags = vec![r_tag("wss://w3.example", None)];
    let mut future = Ev::new(&hex_of(1, 4), &author, 10_002, C0 - 10);
    future.tags = vec![r_tag("wss://w3.example", None)];
    let later = Rec {
        events: vec![newer.clone(), future.clone()],
        sightings: vec![
            Sg::of(&newer, 1, "live", S0),
            Sg::of(
                &future,
                1,
                "live",
                i64::try_from(C0 - 10).unwrap() * 1_000 - 2 * DAY,
            ),
        ],
        ..Rec::default()
    };
    later.write(&db).await;
    assert_eq!(write_relays(&store, &e).await, Some(want));

    // an author whose list that held is stored at meta; an author with no list
    let other = hex_of(2, 2);
    let e2 = Ev::new(&hex_of(1, 5), &other, 1, C0);
    let mut meta = Ev::new(&hex_of(1, 6), &other, 10_002, C0 - 5);
    meta.level = "meta";
    let e3 = Ev::new(&hex_of(1, 7), &hex_of(2, 3), 1, C0);
    let last = Rec {
        events: vec![e2.clone(), meta.clone(), e3.clone()],
        sightings: vec![
            Sg::of(&e2, 1, "live", S0),
            Sg::of(&meta, 1, "live", S0 - DAY),
            Sg::of(&e3, 1, "live", S0),
        ],
        ..Rec::default()
    };
    last.write(&db).await;
    assert_eq!(write_relays(&store, &e2).await, None);
    assert_eq!(write_relays(&store, &e3).await, None);
}

// Property: a missing id is IndexIncomplete while an id_index day is marked, and NotFound once the mark is gone; a
// mark of another locator changes nothing. Provenance off for the insert day gives null sightings, presence and
// write_relays with the token `not_recorded`, a sightings page with no item and no summary, never 0, and no word on one
// relay, not even an `absent` from a session that covered the event; an insert day
// with an off period and a sighting of this installation written on it reads all, also after a later day wrote the
// same sighting key again. A body with no sighting yet (an epoch between its steps) has null sighting counts, never 0.
// Source of truth: docs/spec/api.md#res-event and docs/spec/flow.md#epoch.
#[tokio::test]
async fn miss_is_index_incomplete() {
    let db = fixture::database().await;
    let store = db.store_as(&db.reader().await).await;
    let missing = Input::Event(id(&hex_of(9, 9)));
    let err = |r: Result<lookup::Found, LookupError>| r.err().map(|e| e.exit_code());
    assert_eq!(
        err(lookup::event(&store, &missing, Some(S0), NOW_MS).await),
        Some(4)
    );
    db.postgres()
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ('tags', $1, now())",
            &[&i32::from(INS)],
        )
        .await
        .unwrap();
    assert!(matches!(
        lookup::event(&store, &missing, Some(S0), NOW_MS).await,
        Err(LookupError::NotFound)
    ));
    db.postgres()
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ('id_index', $1, now())",
            &[&i32::from(INS)],
        )
        .await
        .unwrap();
    let got = lookup::event(&store, &missing, Some(S0), NOW_MS).await;
    assert!(
        matches!(got, Err(LookupError::IndexIncomplete(_))),
        "{got:?}"
    );
    assert_eq!(err(got), Some(1));
    assert!(matches!(
        lookup::sightings(
            &store,
            &id(&hex_of(9, 9)),
            instant(S0),
            NOW_MS,
            Word::Seen,
            10,
            None
        )
        .await,
        Err(LookupError::IndexIncomplete(_))
    ));
    db.postgres()
        .execute("DELETE FROM marked_day", &[])
        .await
        .unwrap();
    assert!(matches!(
        lookup::event(&store, &missing, Some(S0), NOW_MS).await,
        Err(LookupError::NotFound)
    ));

    // provenance off from the day before the insert day; on again later on the insert day of e_on
    let day = i64::from(INS) * DAY;
    let off = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let mut on = Ev::new(&hex_of(1, 2), &hex_of(2, 1), 1, C0);
    on.ins = INS + 2;
    let pending = Ev::new(&hex_of(1, 3), &hex_of(2, 1), 1, C0);
    let mut seen_on = Sg::of(&on, 1, "live", day + 2 * DAY + 5 * HOUR);
    seen_on.ins = INS + 2;
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![off.clone(), on.clone(), pending.clone()],
        sightings: vec![seen_on],
        sessions: vec![Ss::ok(2_001, 1, "req", C0 - 10, C0 + 10, S0)],
        config: vec![(day - HOUR, "off"), (day + 2 * DAY + 4 * HOUR, "all")],
        ..Rec::default()
    };
    rec.write(&db).await;
    let doc = lookup::event(&store, &Input::Event(id(&off.id)), Some(S0 + DAY), NOW_MS)
        .await
        .unwrap()
        .doc;
    assert_eq!(doc.provenance, Provenance::Off);
    assert_eq!(
        (doc.sightings, doc.presence, doc.write_relays),
        (None, None, None)
    );
    let words: Vec<(String, MissingWord)> = ["sightings", "presence", "write_relays"]
        .iter()
        .map(|f| ((*f).to_owned(), MissingWord::NotRecorded))
        .collect();
    assert_eq!(doc.missing.0, words);
    let page = lookup::sightings(
        &store,
        &id(&off.id),
        instant(S0 + DAY),
        NOW_MS,
        Word::Absent,
        10,
        None,
    )
    .await
    .unwrap();
    assert_eq!(page.provenance, Provenance::Off);
    assert!(page.items.is_empty() && page.presence.is_none());
    assert_eq!(
        page.missing.0,
        [("presence".to_owned(), MissingWord::NotRecorded)]
    );
    // one relay: session 2001 covered the event, but no sighting was recorded, so it proves no absence
    let w1 = bigbrotr_core::url::canonical("wss://w1.example").unwrap();
    assert_eq!(
        lookup::presence(&store, &id(&off.id), &w1, Some(S0 + DAY), NOW_MS)
            .await
            .unwrap(),
        lookup::OnRelay::NotRecorded
    );

    let doc = lookup::event(
        &store,
        &Input::Event(id(&on.id)),
        Some(S0 + 5 * DAY),
        NOW_MS,
    )
    .await
    .unwrap()
    .doc;
    assert_eq!(doc.provenance, Provenance::All);
    assert_eq!(doc.sightings.map(|s| s.rows), Some(1));
    assert_eq!(doc.presence.map(|p| p.counts.served), Some(1));
    // the same sighting key written again on a later day, in a part of its own: the key keeps its first insert day,
    // so the insert day of `on` still has its recorded sighting
    let mut again = Sg::of(&on, 1, "live", day + 3 * DAY + 5 * HOUR);
    again.ins = INS + 3;
    let copy = Rec {
        sightings: vec![again],
        ..Rec::default()
    };
    copy.write(&db).await;
    let doc = lookup::event(
        &store,
        &Input::Event(id(&on.id)),
        Some(S0 + 5 * DAY),
        NOW_MS,
    )
    .await
    .unwrap()
    .doc;
    assert_eq!(doc.provenance, Provenance::All);
    assert_eq!(doc.sightings.map(|s| s.rows), Some(1));

    // the insert day of `pending` holds the off period too, but read as all after a later sighting of another day
    // would be wrong: it has none, so it is off
    let doc = lookup::event(
        &store,
        &Input::Event(id(&pending.id)),
        Some(S0 + DAY),
        NOW_MS,
    )
    .await
    .unwrap()
    .doc;
    assert_eq!(doc.provenance, Provenance::Off);

    // with provenance all and no sighting yet: null counts, never 0
    let db2 = fixture::database().await;
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![off.clone()],
        sessions: vec![Ss::ok(2_001, 1, "req", C0 + 100, C0 + 200, S0)],
        ..Rec::default()
    };
    rec.write(&db2).await;
    let store2 = db2.store_as(&db2.reader().await).await;
    let doc = lookup::event(&store2, &Input::Event(id(&off.id)), Some(S0 + DAY), NOW_MS)
        .await
        .unwrap()
        .doc;
    assert_eq!(doc.provenance, Provenance::All);
    assert_eq!(doc.sightings, None);
    assert_eq!(
        doc.presence.map(|p| (p.counts.relays, p.counts.unknown)),
        Some((1, 1))
    );
}

// Property: with no instant, the presence of an event is read at W, the `w` of the newest `batch` row of collect;
// before collect gave a W (a record of imports alone, or only a `batch` row of `w` 0) at the time of the caller, never
// at 1970; a given instant wins over both. Source of truth: docs/spec/cli.md#event (`--at`: "the default is now"),
// docs/spec/api.md#res-event (`at`, default `as_of`), and the instants that the test gives.
#[tokio::test]
async fn presence_defaults_to_now_before_collect() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![e.clone()],
        sightings: vec![Sg::of(&e, 1, "live", S0)],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let input = Input::Event(id(&e.id));
    let at = async |at_ms: Option<i64>, now_ms: i64| {
        let doc = lookup::event(&store, &input, at_ms, now_ms)
            .await
            .unwrap()
            .doc;
        let at = at_ms.and_then(instant);
        let page = lookup::sightings(&store, &id(&e.id), at, now_ms, Word::Seen, 10, None)
            .await
            .unwrap();
        let on = lookup::presence(&store, &id(&e.id), &w1(), at_ms, now_ms)
            .await
            .unwrap();
        (
            doc.presence.unwrap().at_ms,
            page.at_ms,
            matches!(on, lookup::OnRelay::Item(_)),
        )
    };
    let batch = async |epoch: i64, w_ms: i64| {
        db.postgres()
            .execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ($1, 'collect', to_timestamp($2::bigint / 1000.0), $3, 1, 1)",
                &[&epoch, &w_ms, &i32::from(INS + 1)],
            )
            .await
            .unwrap();
    };
    assert_eq!(at(None, NOW_MS).await, (NOW_MS, NOW_MS, true));
    batch(1, 0).await;
    assert_eq!(at(None, NOW_MS + 1).await, (NOW_MS + 1, NOW_MS + 1, true));
    batch(2, S0 + DAY).await;
    assert_eq!(at(None, NOW_MS).await, (S0 + DAY, S0 + DAY, true));
    assert_eq!(
        at(Some(S0 + 2 * DAY), NOW_MS).await,
        (S0 + 2 * DAY, S0 + 2 * DAY, true)
    );
}

/// The canonical URL of relay 1.
fn w1() -> bigbrotr_core::url::RelayUrl {
    bigbrotr_core::url::canonical("wss://w1.example").unwrap()
}

// Property: with no id_index row, the id lookup misses, and event_scan(id, since) finds an event stored at or after
// since by reading events from there on, with the plan scan and null sections that need the index; an event whose
// created_at is before since is not found. Source of truth: docs/spec/cli.md#event (`--scan --since`).
#[tokio::test]
async fn event_scan() {
    let db = fixture::database().await;
    let late = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    // 2026-10-04: a month before the partition of `late`
    let early = Ev::new(&hex_of(1, 2), &hex_of(2, 1), 1, 1_791_100_000);
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![late.clone(), early.clone()],
        unindexed: vec![late.id.clone(), early.id.clone()],
        sightings: vec![Sg::of(&late, 1, "live", S0), Sg::of(&early, 1, "live", S0)],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    assert!(matches!(
        lookup::event(&store, &Input::Event(id(&late.id)), None, NOW_MS).await,
        Err(LookupError::NotFound)
    ));
    // since: 2026-11-01, the first second of the partition of `late`
    let since = 1_793_491_200;
    let found = lookup::event_scan(&store, &id(&late.id), since, None, NOW_MS)
        .await
        .unwrap();
    assert_eq!(found.plan, Plan::Scan);
    assert_eq!(found.plan.as_str(), "scan");
    assert_eq!(found.doc.event.id, late.id);
    assert_eq!(found.doc.event.content.as_deref(), Some("text"));
    assert_eq!(
        (
            found.doc.sightings,
            found.doc.presence,
            found.doc.write_relays
        ),
        (None, None, None)
    );
    assert!(matches!(
        lookup::event_scan(&store, &id(&early.id), since, None, NOW_MS).await,
        Err(LookupError::NotFound)
    ));
    let found = lookup::event_scan(&store, &id(&early.id), 1_790_812_800, None, NOW_MS)
        .await
        .unwrap();
    assert_eq!(found.doc.event.created_at, early.created_at);
}

// Property: an addressable event stored at `meta` keeps its address: the address finds the newest of its three versions,
// each version counts the three and the two older ones have `marks.replaced`, a version of another `d` of the same
// author and kind is not one of them, and a `["d"]` with no value is the address with an empty `d`. The fields that the
// level drops stay null. Source of truth: docs/spec/data.md#levels and #current-state, read by hand against the rows
// below.
#[tokio::test]
async fn meta_address() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let of = |n: u64, d: &[&str]| {
        let mut e = Ev::new(&hex_of(1, n), &author, 30_023, C0 + n);
        e.level = "meta";
        e.tags = vec![
            vec!["t".to_owned(), "x".to_owned()],
            d.iter().map(|s| (*s).to_owned()).collect(),
        ];
        e
    };
    let versions = [
        of(1, &["d", "x"]),
        of(2, &["d", "x"]),
        of(3, &["d", "x", "y"]),
    ];
    let (other, bare) = (of(4, &["d", "y"]), of(5, &["d"]));
    let mut rec = Rec {
        relays: vec![relay(1)],
        ..Rec::default()
    };
    for e in versions.iter().chain([&other, &bare]) {
        rec.sightings.push(Sg::of(e, 1, "live", S0));
        rec.events.push(e.clone());
    }
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let doc = async |input: Input| {
        lookup::event(&store, &input, None, NOW_MS)
            .await
            .unwrap()
            .doc
    };
    let facts = |doc: &EventDoc| {
        assert_eq!(doc.level, Stored::Meta);
        assert_eq!(
            (&doc.event.tags, &doc.event.content, &doc.event.sig),
            (&None, &None, &None)
        );
        (
            doc.event.id.clone(),
            doc.versions.map(|v| v.get()),
            doc.marks.replaced,
        )
    };
    for (d, newest, count) in [("x", &versions[2], 3), ("y", &other, 1), ("", &bare, 1)] {
        let address = Input::Address(Coordinate {
            kind: Kind(30_023),
            pubkey: key(&author),
            d: d.to_owned(),
        });
        assert_eq!(
            facts(&doc(address).await),
            (newest.id.clone(), Some(count), false),
            "{d:?}"
        );
    }
    for (e, replaced) in versions.iter().zip([true, true, false]) {
        let got = facts(&doc(Input::Event(id(&e.id))).await);
        assert_eq!(got, (e.id.clone(), Some(3), replaced));
    }
}

// Property: an address gives the current version of its coordinate: the highest created_at, at equal created_at the
// lowest id, with no version dated more than a day after its arrival; `versions` counts every stored version of the
// coordinate, and an older version asked by its id has marks.replaced. An addressable coordinate is its kind, author
// and d; levels show as null fields; an author reference is no event. Source of truth:
// docs/spec/data.md#current-state and docs/spec/api.md#res-event, read by hand against the rows below.
#[tokio::test]
async fn address_gives_the_current_version() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let old = Ev::new(&hex_of(1, 1), &author, 0, C0);
    let mut tie_high = Ev::new(&format!("ff{}", &hex_of(1, 2)[2..]), &author, 0, C0 + 100);
    tie_high.level = "lean";
    let mut tie_low = Ev::new(&format!("00{}", &hex_of(1, 3)[2..]), &author, 0, C0 + 100);
    tie_low.level = "meta";
    let future = Ev::new(&hex_of(1, 4), &author, 0, C0 + 400_000);
    let mut x = Ev::new(&hex_of(1, 5), &author, 30_023, C0);
    x.tags = vec![vec!["d".to_owned(), "x".to_owned()]];
    let mut y = Ev::new(&hex_of(1, 6), &author, 30_023, C0 + 50);
    y.tags = vec![vec!["d".to_owned(), "y".to_owned()]];
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![
            old.clone(),
            tie_high.clone(),
            tie_low.clone(),
            future.clone(),
            x.clone(),
            y.clone(),
        ],
        sightings: vec![
            Sg::of(&old, 1, "live", S0),
            Sg::of(&tie_high, 1, "live", S0),
            Sg::of(&tie_low, 1, "live", S0),
            // arrived 32 h before its created_at: it does not compete
            Sg::of(&future, 1, "live", S0),
            Sg::of(&x, 1, "live", S0),
            Sg::of(&y, 1, "live", S0),
        ],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let address = |kind: u16, d: &str| {
        Input::Address(Coordinate {
            kind: Kind(kind),
            pubkey: key(&author),
            d: d.to_owned(),
        })
    };
    let found = lookup::event(&store, &address(0, ""), None, NOW_MS)
        .await
        .unwrap();
    assert_eq!(found.plan, Plan::Address);
    let doc = found.doc;
    assert_eq!(doc.event.id, tie_low.id);
    assert_eq!(doc.level, Stored::Meta);
    assert_eq!(
        (
            doc.event.tags.as_ref(),
            doc.event.content.as_ref(),
            doc.event.sig.as_ref()
        ),
        (None, None, None)
    );
    assert_eq!(doc.versions.map(|v| v.get()), Some(4));
    assert!(!doc.marks.replaced);
    for e in [&old, &tie_high, &future] {
        let doc = lookup::event(&store, &Input::Event(id(&e.id)), None, NOW_MS)
            .await
            .unwrap()
            .doc;
        assert!(doc.marks.replaced, "{}", e.id);
        assert_eq!(doc.versions.map(|v| v.get()), Some(4));
    }
    let lean = lookup::event(&store, &Input::Hex(id(&tie_high.id)), None, NOW_MS)
        .await
        .unwrap()
        .doc;
    assert_eq!(
        (lean.level, lean.event.content, lean.event.tags.is_some()),
        (Stored::Lean, None, true)
    );
    let doc = lookup::event(&store, &address(30_023, "x"), None, NOW_MS)
        .await
        .unwrap()
        .doc;
    assert_eq!(
        (
            doc.event.id,
            doc.versions.map(|v| v.get()),
            doc.marks.replaced
        ),
        (x.id.clone(), Some(1), false)
    );
    assert!(matches!(
        lookup::event(&store, &address(30_023, "z"), None, NOW_MS).await,
        Err(LookupError::NotFound)
    ));
    let plain = lookup::event(&store, &Input::Event(id(&x.id)), None, NOW_MS)
        .await
        .unwrap()
        .doc;
    assert_eq!(plain.insert_day, "2026-11-28");
    assert_eq!(
        plain.links.sightings,
        format!("/v1/events/{}/sightings", x.id)
    );
    assert!(matches!(
        lookup::event(&store, &Input::Author(key(&author)), None, NOW_MS).await,
        Err(LookupError::NotAnEvent)
    ));
}

// Property: two stored events whose ids share their first 8 bytes (one id_index prefix) are each found by their own
// id with their own body and sightings, and a third id of that prefix that is not stored is not found. Source of
// truth: the rows below (docs/spec/data.md#locators: prefixes collide, the full id decides).
#[tokio::test]
async fn prefix_twins_are_told_apart() {
    let db = fixture::database().await;
    let a = Ev::new(
        &format!("{}{}", "77".repeat(8), "a1".repeat(24)),
        &hex_of(2, 1),
        1,
        C0,
    );
    let mut b = Ev::new(
        &format!("{}{}", "77".repeat(8), "b2".repeat(24)),
        &hex_of(2, 1),
        7,
        C0 + 5,
    );
    b.content = "+".to_owned();
    let rec = Rec {
        relays: vec![relay(1), relay(2)],
        events: vec![a.clone(), b.clone()],
        sightings: vec![Sg::of(&a, 1, "live", S0), Sg::of(&b, 2, "req", S0 + HOUR)],
        sessions: vec![
            Ss::ok(2_001, 1, "req", C0 + 1, C0 + 2, S0),
            Ss::ok(2_002, 2, "req", C0 + 1, C0 + 2, S0),
        ],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    for (e, method) in [(&a, "live"), (&b, "req")] {
        let doc = lookup::event(&store, &Input::Event(id(&e.id)), Some(S0 + DAY), NOW_MS)
            .await
            .unwrap()
            .doc;
        assert_eq!(
            (doc.event.id.as_str(), doc.event.kind),
            (e.id.as_str(), e.kind)
        );
        let s = doc.sightings.unwrap();
        assert_eq!(s.rows, 1);
        assert_eq!(serde_json::to_value(s.by_method).unwrap()[method], 1);
        assert_eq!(doc.presence.map(|p| p.counts.served), Some(1));
    }
    let third = Input::Event(id(&format!("{}{}", "77".repeat(8), "c3".repeat(24))));
    assert!(matches!(
        lookup::event(&store, &third, None, NOW_MS).await,
        Err(LookupError::NotFound)
    ));
}

// Property: the served page lists one item per relay, method and source of the sightings seen up to `at`, in the
// order of first time seen, each with its first time seen over the rows of its key, its delay (live only) and the
// session of its relay and method that was open then (0 for an imported sighting); a cursor walk of 1 item a page,
// and a page of 0 items followed by one of 10, give the same items. `lookup::presence` gives the item of the proof.
// Source of truth: the rows below (docs/spec/api.md#res-sightings).
#[tokio::test]
async fn served_page_items() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let at = S0 + DAY;
    let mut import = Sg::of(&e, 2, "import", S0 + 20);
    import.src = 7;
    let mut live = Ss::ok(2_000, 1, "live", 0, 1, S0 + 2 * HOUR);
    (live.t_to, live.started) = (0, S0 - HOUR);
    let mut late = Ss::ok(2_002, 1, "req", C0 - 10, C0 + 10, S0 + 4 * HOUR);
    late.started = S0 + 3 * HOUR;
    let rec = Rec {
        relays: vec![relay(1), relay(2), relay(3)],
        events: vec![e.clone()],
        sightings: vec![
            Sg::of(&e, 1, "live", S0 + 500),
            Sg::of(&e, 1, "live", S0 + 10),
            import,
            Sg::of(&e, 1, "req", S0 + 3 * HOUR + 5),
            Sg::of(&e, 3, "live", S0 + 2 * DAY),
        ],
        sessions: vec![
            live,
            Ss::ok(2_001, 1, "req", C0 - 10, C0 + 10, S0 + 2 * HOUR),
            late,
            Ss::ok(2_003, 2, "req", C0 - 10, C0 + 10, S0 + HOUR),
            Ss::ok(2_004, 3, "req", C0 - 10, C0 + 10, S0 + HOUR),
        ],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let want = [
        (
            "wss://w1.example",
            "live",
            0,
            S0 + 10,
            Some(S0 + 10 - 1000 * i64::try_from(C0).unwrap()),
            2_000,
        ),
        ("wss://w2.example", "import", 7, S0 + 20, None, 0),
        ("wss://w1.example", "req", 0, S0 + 3 * HOUR + 5, None, 2_002),
    ];
    let item = |s: &Sighting| match s {
        Sighting::Seen {
            relay,
            presence,
            method,
            src,
            first_seen_ms,
            delay_ms,
            session,
            ..
        } => {
            assert_eq!(*presence, SeenWord::Served);
            (
                relay.clone(),
                method.as_str(),
                *src,
                *first_seen_ms,
                *delay_ms,
                *session,
            )
        }
        other => panic!("not a served item: {other:?}"),
    };
    let want: Vec<_> = want
        .iter()
        .map(|(r, m, s, f, d, x)| (r.to_string(), *m, *s, *f, *d, *x))
        .collect();
    let id = id(&e.id);
    let (mut got, mut after) = (Vec::new(), None);
    loop {
        let page = lookup::sightings(
            &store,
            &id,
            instant(at),
            NOW_MS,
            Word::Seen,
            1,
            after.as_deref(),
        )
        .await
        .unwrap();
        got.extend(page.items.iter().map(item));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(got, want);
    // a limit of 0 gives the page of 1: a page of no item would give a next that a walk follows for ever
    let first = lookup::sightings(&store, &id, instant(at), NOW_MS, Word::Seen, 0, None)
        .await
        .unwrap();
    assert_eq!(first.items.iter().map(item).collect::<Vec<_>>(), want[..1]);
    let rest = lookup::sightings(
        &store,
        &id,
        instant(at),
        NOW_MS,
        Word::Seen,
        10,
        first.next.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(rest.items.iter().map(item).collect::<Vec<_>>(), want[1..]);
    assert_eq!(rest.next, None);
    let r1 = bigbrotr_core::url::canonical("wss://w1.example").unwrap();
    let one = fixture::recorded(
        lookup::presence(&store, &id, &r1, Some(at), NOW_MS)
            .await
            .unwrap(),
    );
    assert_eq!(item(&one), want[0]);
    let absent = lookup::sightings(&store, &id, instant(at), NOW_MS, Word::Absent, 10, None)
        .await
        .unwrap();
    assert_eq!(
        absent.items.len(),
        1,
        "w3: seen only after the instant, covered by session 2004"
    );
}

// Property: a rebuild of the id index that ends between the look of a lookup and its read of the id gives the event,
// never NotFound (docs/spec/cli.md#exit-codes: with an incomplete id index a command never says "not found"): the
// lookup looks first. Source of truth: the rows below and `ops::repair::rebuild_marked_with`, the rebuild of
// maintain, run in the hook between the two reads.
#[tokio::test]
async fn rebuild_between_the_reads() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![e.clone()],
        unindexed: vec![e.id.clone()],
        sightings: vec![Sg::of(&e, 1, "live", S0)],
        ..Rec::default()
    };
    rec.write(&db).await;
    db.postgres()
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ('id_index', $1, now())",
            &[&i32::from(e.ins)],
        )
        .await
        .unwrap();
    let reader = db.store_as(&db.reader().await).await;
    let input = Input::Event(id(&e.id));
    let repaired = async {
        assert_eq!(
            repair::rebuild_marked_with(db.store(), None, Hooks::default())
                .await
                .unwrap()
                .len(),
            1
        );
    };
    let found = lookup::event_with(
        &reader,
        &input,
        Some(S0 + DAY),
        NOW_MS,
        Hooks::awaiting((), repaired),
    )
    .await
    .unwrap();
    assert_eq!(found.doc.event.id, e.id);
    // a mark that is gone before the look, with no index row: NotFound
    let other = Input::Event(id(&hex_of(1, 2)));
    let got = lookup::event(&reader, &other, Some(S0 + DAY), NOW_MS).await;
    assert!(matches!(got, Err(LookupError::NotFound)), "{got:?}");
}

// Property: while a day of the id index is marked, an event with no sighting is found by its address as by its id when
// the index holds its row: `prune --provenance` leaves such events for good. Without the row the address gives
// IndexIncomplete, as its sightings can be hidden, and once no day is marked the event is found again. An address that no
// event has is NotFound at any state of the index: its body comes from the key of `events`. Source of truth:
// docs/spec/api.md#res-event, the rows written here.
#[tokio::test]
async fn address_while_the_index_is_incomplete() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 0, C0);
    let rec = Rec {
        events: vec![e.clone()],
        ..Rec::default()
    };
    rec.write(&db).await;
    let reader = db.store_as(&db.reader().await).await;
    let address = |pubkey: &str| {
        Input::Address(Coordinate {
            kind: Kind(0),
            pubkey: key(pubkey),
            d: String::new(),
        })
    };
    let (of_event, of_none) = (address(&e.pubkey), address(&hex_of(2, 2)));
    let answer = async |input: &Input| {
        let got = lookup::event(&reader, input, None, NOW_MS).await;
        got.map(|found| (found.doc.event.id, found.doc.sightings.is_none()))
    };
    let another_day = i32::from(INS) + 1;
    db.postgres()
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ('id_index', $1, now())",
            &[&another_day],
        )
        .await
        .unwrap();
    for input in [&of_event, &Input::Event(id(&e.id))] {
        assert_eq!(answer(input).await.unwrap(), (e.id.clone(), true));
    }
    let got = answer(&of_none).await;
    assert!(matches!(got, Err(LookupError::NotFound)), "{got:?}");

    db.clickhouse()
        .query("TRUNCATE TABLE id_index")
        .execute()
        .await
        .unwrap();
    let got = answer(&of_event).await;
    assert!(
        matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.days == [another_day]),
        "{got:?}"
    );
    db.postgres()
        .execute("DELETE FROM marked_day", &[])
        .await
        .unwrap();
    assert_eq!(answer(&of_event).await.unwrap(), (e.id.clone(), true));
}

// Property (race): a rebuild of the id index that empties the table between the look of a lookup and its read gives
// IndexIncomplete for a stored event, never NotFound, and so does a whole rebuild there for an id that no event has,
// because the lookup cannot tell the two; with no rebuild beside it that id is NotFound. Source of truth:
// docs/spec/cli.md#exit-codes and `ops::rebuild`, the code of `bigbrotr rebuild`, run in the hook between the two.
#[tokio::test]
async fn rebuild_begins_between_the_reads() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![e.clone()],
        sightings: vec![Sg::of(&e, 1, "live", S0)],
        ..Rec::default()
    };
    rec.write(&db).await;
    let reader = db.store_as(&db.reader().await).await;
    let unknown = hex_of(1, 2);
    for (hex, stop) in [
        (&e.id, Hooks::killed(rebuild::Step::Truncated)),
        (&unknown, Hooks::default()),
    ] {
        let beside = async {
            let (free, mut months) = (DiskFreeMin::Bytes(1), |_: &_| {});
            let run = rebuild::run_with(db.store(), Locator::IdIndex, free, &mut months, stop);
            Box::pin(run).await.unwrap();
        };
        let input = Input::Event(id(hex));
        let hook = Hooks::awaiting((), beside);
        let got = lookup::event_with(&reader, &input, Some(S0 + DAY), NOW_MS, hook).await;
        assert!(
            matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.days.is_empty()),
            "{got:?}"
        );
    }
    let got = lookup::event(&reader, &Input::Event(id(&unknown)), None, NOW_MS).await;
    assert!(matches!(got, Err(LookupError::NotFound)), "{got:?}");
    let found = lookup::event(&reader, &Input::Event(id(&e.id)), None, NOW_MS).await;
    assert_eq!(found.unwrap().doc.event.id, e.id);
}

/// base64url with no padding through a text of bits: a plain second form of RFC 4648 section 5.
fn b64_bits(bytes: &[u8]) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let bits: String = bytes.iter().map(|b| format!("{b:08b}")).collect();
    bits.as_bytes()
        .chunks(6)
        .map(|c| {
            let six = format!("{:0<6}", std::str::from_utf8(c).unwrap());
            char::from(alphabet[usize::from_str_radix(&six, 2).unwrap()])
        })
        .collect()
}

// Property: `next` is the cursor of docs/spec/api.md#pagination, base64url with no padding of {"k": the sort key of
// the last item, "f": the first 8 bytes of BLAKE3 over the canonical JSON of the filter}; the filter is the event, the
// word and the instant when one is given. A cursor of another event, word or instant and a cursor that names an item
// of the other form give `Cursor`, a text that is no cursor `NoCursor`, never a page. Source of truth: the spec text,
// computed here with the blake3 crate and a second base64url form; the rows below.
#[tokio::test]
async fn cursor_is_bound_to_its_page() {
    let db = fixture::database().await;
    let a = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let b = Ev::new(&hex_of(1, 2), &hex_of(2, 1), 1, C0);
    let rec = Rec {
        relays: vec![relay(1), relay(2), relay(3)],
        events: vec![a.clone(), b.clone()],
        sightings: vec![
            Sg::of(&a, 1, "req", S0 + 5 * HOUR),
            Sg::of(&a, 2, "req", S0 + 6 * HOUR),
            Sg::of(&b, 1, "req", S0 + HOUR),
            Sg::of(&b, 2, "req", S0 + 2 * HOUR),
            Sg::of(&b, 3, "req", S0 + 3 * HOUR),
        ],
        sessions: (1..=3)
            .map(|r| Ss::ok(2_000 + u64::from(r), r, "req", C0 - 10, C0 + 10, S0))
            .collect(),
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let at = S0 + DAY;
    let (ia, ib) = (id(&a.id), id(&b.id));
    let page = |e, at: Option<i64>, word, after: Option<String>| {
        let store = &store;
        async move {
            let at = at.and_then(instant);
            lookup::sightings(store, &e, at, NOW_MS, word, 1, after.as_deref())
                .await
                .map(|p| (p.items.len(), p.next))
        }
    };
    let next = page(ia, Some(at), Word::Seen, None)
        .await
        .unwrap()
        .1
        .unwrap();
    let filter = format!(
        "{{\"at_ms\":{at},\"id\":\"{}\",\"presence\":\"seen\"}}",
        a.id
    );
    let f = hex::encode(&blake3::hash(filter.as_bytes()).as_bytes()[..8]);
    let k = format!("[{},\"wss://w1.example\",\"req\",0]", S0 + 5 * HOUR);
    assert_eq!(
        next,
        b64_bits(format!("{{\"k\":{k},\"f\":\"{f}\"}}").as_bytes())
    );
    assert_eq!(
        page(ia, Some(at), Word::Seen, Some(next.clone()))
            .await
            .unwrap(),
        (1, None)
    );
    let other_form = b64_bits(format!("{{\"k\":\"wss://w1.example\",\"f\":\"{f}\"}}").as_bytes());
    let is_other: fn(&LookupError) -> bool = |e| matches!(e, LookupError::Cursor);
    let is_none: fn(&LookupError) -> bool = |e| matches!(e, LookupError::NoCursor);
    for (is, e, at, word, cursor) in [
        (is_other, ib, Some(at), Word::Seen, next.clone()),
        (is_other, ia, Some(at), Word::Absent, next.clone()),
        (is_other, ia, Some(at + 1), Word::Seen, next.clone()),
        (is_other, ia, None, Word::Seen, next.clone()),
        (is_other, ia, Some(at), Word::Seen, other_form),
        (is_none, ia, Some(at), Word::Seen, next[1..].to_owned()),
        (is_none, ia, Some(at), Word::Seen, format!("{next}=")),
        (is_none, ia, Some(at), Word::Seen, b64_bits(b"not json")),
        (is_none, ia, Some(at), Word::Seen, String::new()),
    ] {
        let got = page(e, at, word, Some(cursor.clone())).await;
        assert!(got.as_ref().is_err_and(is), "{cursor}: {got:?}");
    }
    // with no instant, the cursor binds none: a walk at as_of, the W of the newest batch row of collect
    db.postgres()
        .execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'collect', to_timestamp($1::bigint), $2, 1, 1)",
            &[&((S0 + DAY) / 1000), &i32::from(INS + 1)],
        )
        .await
        .unwrap();
    let next = page(ib, None, Word::Seen, None).await.unwrap().1;
    let (n, next) = page(ib, None, Word::Seen, next).await.unwrap();
    assert_eq!(n, 1);
    assert_eq!(page(ib, None, Word::Seen, next).await.unwrap(), (1, None));
}

// Property: a walk of the relays of an event at a span back from now has on every page the instant of page 1: page 2,
// asked one hour later, neither gains the relay that was read after that instant nor drops one. A cursor holds for the
// span as page 1 had it: not for the instant that the span meant, for another span, or with no instant or two of them;
// one with another instant only moves the instant of its own walk. Source of truth: docs/spec/api.md#pagination ("All
// pages of a walk have one window"), and the sessions written here.
#[tokio::test]
async fn one_instant_of_a_span() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let read = |id, relay, ended| Ss::ok(id, relay, "req", C0 - 10, C0 + 10, ended);
    let late = NOW_MS - 12 * HOUR + HOUR / 2;
    Rec {
        relays: (1..=4)
            .map(|r| (r, format!("wss://w{r}.example")))
            .collect(),
        events: vec![e.clone()],
        sessions: vec![
            read(2001, 1, NOW_MS - DAY),
            read(2002, 2, late),
            read(2003, 3, NOW_MS - DAY),
            read(2004, 4, NOW_MS - DAY),
        ],
        ..Rec::default()
    }
    .write(&db)
    .await;
    let store = db.store_as(&db.reader().await).await;
    let id = id(&e.id);
    let page = async |at: &str, now_ms: i64, after: Option<&str>| {
        let at = bigbrotr_core::time::parse(at, Axis::Clock, End::First).unwrap();
        lookup::sightings(&store, &id, Some(at), now_ms, Word::Absent, 1, after)
            .await
            .map(|p| {
                let relays: Vec<String> = p.items.iter().map(|i| absent_relay(i)).collect();
                (p.at_ms, relays, p.next)
            })
    };
    let first = page("12h", NOW_MS, None).await.unwrap();
    let at_ms = NOW_MS - 12 * HOUR;
    assert_eq!(
        (first.0, &first.1[..]),
        (at_ms, &["wss://w1.example".to_owned()][..])
    );
    let next = first.2.unwrap();
    let second = page("12h", NOW_MS + HOUR, Some(&next)).await.unwrap();
    assert_eq!(
        (second.0, &second.1[..]),
        (at_ms, &["wss://w3.example".to_owned()][..])
    );
    let third = page("12h", NOW_MS + DAY, second.2.as_deref())
        .await
        .unwrap();
    assert_eq!(third, (at_ms, vec!["wss://w4.example".to_owned()], None));
    // a walk that starts one hour later has the relay
    let fresh = page("12h", NOW_MS + HOUR, None).await.unwrap();
    let fresh = page("12h", NOW_MS + HOUR, fresh.2.as_deref())
        .await
        .unwrap();
    assert_eq!(fresh.1, ["wss://w2.example"]);

    let f = |at: &str| {
        let filter = format!(
            "{{\"at_ms\":{at},\"id\":\"{}\",\"presence\":\"absent\"}}",
            e.id
        );
        hex::encode(&blake3::hash(filter.as_bytes()).as_bytes()[..8])
    };
    let cursor = |f: &str, b: &str| {
        b64_bits(format!("{{\"k\":\"wss://w1.example\",\"f\":\"{f}\"{b}}}").as_bytes())
    };
    let span = f("\"12h\"");
    assert_eq!(next, cursor(&span, &format!(",\"b\":[{at_ms}]")));
    let seconds = (at_ms / 1000).to_string();
    for (at, cursor) in [
        ("11h", next.clone()),
        (&seconds, next.clone()),
        ("12h", cursor(&f(&at_ms.to_string()), "")),
        ("12h", cursor(&span, "")),
        ("12h", cursor(&span, ",\"b\":[]")),
        ("12h", cursor(&span, ",\"b\":[1,2]")),
        (&seconds, cursor(&f(&at_ms.to_string()), ",\"b\":[1]")),
    ] {
        let got = page(at, NOW_MS, Some(&cursor)).await;
        assert!(matches!(got, Err(LookupError::Cursor)), "{at}: {got:?}");
    }
    // What holds no instants is no cursor.
    for b in ["[-1]", "\"' OR 1=1\""] {
        let cursor = cursor(&span, &format!(",\"b\":{b}"));
        let got = page("12h", NOW_MS, Some(&cursor)).await;
        assert!(matches!(got, Err(LookupError::NoCursor)), "{b}: {got:?}");
    }
    for (b, relays) in [("0", 0), ("18446744073709551615", 1)] {
        let got = page(
            "12h",
            NOW_MS,
            Some(&cursor(&span, &format!(",\"b\":[{b}]"))),
        )
        .await;
        assert_eq!(got.unwrap().1.len(), relays, "{b}");
    }
}

fn absent_relay(item: &Sighting) -> String {
    match item {
        Sighting::Absent { relay, .. } => relay.clone(),
        other => panic!("{other:?}"),
    }
}
