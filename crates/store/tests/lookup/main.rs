//! `store::lookup` as the user `reader`: one event, its relays and its presence words (docs/spec/api.md#res-event,
//! docs/spec/api.md#res-event-relays, docs/spec/data.md#presence, docs/spec/data.md#current-state), the addresses of
//! the relay counts (docs/spec/api.md#res-relays), and the relay documents (docs/spec/api.md#res-relay).
#![allow(clippy::unwrap_used, clippy::panic)]

mod addresses;
mod checks;
mod choice;
mod fixture;
mod names;
mod nip11;
mod relays;
#[path = "../../../bigbrotr/tests/common/schema.rs"]
mod schema;
mod versions;
mod world;

use bigbrotr_core::doc::{
    EventDoc, EventRelaysDoc, MissingWord, PresenceWord, Provenance, Stored, WriteRelayCounts,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::time::{Axis, End};
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self, EventRelayFilter, LookupError, Plan};
use bigbrotr_store::ops::{Hooks, rebuild};
use bigbrotr_store::testkit;
use serde_json::{Value, json};

use fixture::{DAY, Ev, HOUR, INS, NOW_MS, Rd, Rec, S0, Sg, hex_of, instant};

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
    // w1 served the event; a reading of w2 covered its time without it; w4 is not in the registry; w3 is `read`
    rec.sightings.push(Sg::of(&e, 1, "live", S0));
    rec.sightings
        .push(Sg::of(&list, 1, "live", (1_795_799_000 * 1_000) + 500));
    rec.readings.push(Rd::live(1, S0 - HOUR, S0 + HOUR));
    rec.readings
        .push(Rd::ok(2, "req", C0 - 10, C0 + 10, S0 + HOUR));
    rec.readings
        .push(Rd::ok(3, "req", C0 - 10, C0 + 10, S0 + HOUR));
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

// Property: a missing id is IndexIncomplete while id_index waits for its whole rebuild, and NotFound after it; the
// rebuild of another locator changes nothing. Provenance off for the insert day gives null sightings, presence and
// write_relays with the token `not_recorded`, a page of its relays with no item and no summary, never 0, and none for
// one relay, not even an `absent` from a reading that covered the event; an insert day with an off period and a
// sighting of this installation written on it reads all, also after a later day wrote the same sighting key again. A
// body with no sighting yet (an epoch between its steps) has null sighting counts, never 0.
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
    testkit::is_whole(db.postgres(), Locator::Tags, false).await;
    assert!(matches!(
        lookup::event(&store, &missing, Some(S0), NOW_MS).await,
        Err(LookupError::NotFound)
    ));
    testkit::is_whole(db.postgres(), Locator::IdIndex, false).await;
    let got = lookup::event(&store, &missing, Some(S0), NOW_MS).await;
    assert!(
        matches!(got, Err(LookupError::IndexIncomplete(_))),
        "{got:?}"
    );
    assert_eq!(err(got), Some(1));
    let seen = EventRelayFilter::default();
    let no_id = id(&hex_of(9, 9));
    let got = fixture::event_relays(&store, &no_id, instant(S0), NOW_MS, &seen, 10, None);
    assert!(matches!(got.await, Err(LookupError::IndexIncomplete(_))));
    testkit::is_whole(db.postgres(), Locator::IdIndex, true).await;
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
    seen_on.insert_day = INS + 2;
    let rec = Rec {
        relays: vec![relay(1)],
        events: vec![off.clone(), on.clone(), pending.clone()],
        sightings: vec![seen_on],
        readings: vec![Rd::ok(1, "req", C0 - 10, C0 + 10, S0)],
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
    // no item and no summary, also for one relay: a reading covered the event, but no sighting was recorded, so it
    // proves no absence
    let one = EventRelayFilter::Relay(w1());
    for filter in [fixture::words(&[PresenceWord::Absent]), one] {
        let page = fixture::event_relays(
            &store,
            &id(&off.id),
            instant(S0 + DAY),
            NOW_MS,
            &filter,
            10,
            None,
        )
        .await
        .unwrap();
        assert_eq!(page.provenance, Provenance::Off);
        assert!(page.items.is_empty() && page.presence.is_none());
        let not_recorded = |f: &str| (f.to_owned(), MissingWord::NotRecorded);
        assert_eq!(page.missing.0, ["presence", "items"].map(not_recorded));
    }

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
    again.insert_day = INS + 3;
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
        readings: vec![Rd::ok(1, "req", C0 + 100, C0 + 200, S0)],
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
        readings: vec![Rd::ok(1, "req", C0 - 10, C0 + 10, S0)],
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
        let seen = EventRelayFilter::default();
        let page = fixture::event_relays(&store, &id(&e.id), at, now_ms, &seen, 10, None)
            .await
            .unwrap();
        let on = fixture::on_relay(&store, &id(&e.id), "wss://w1.example", at_ms, now_ms).await;
        (doc.presence.unwrap().at_ms, page.at_ms, on.is_some())
    };
    let batch = async |epoch: i64, w_ms: i64| {
        db.postgres()
            .execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ($1, 'live', to_timestamp($2::bigint / 1000.0), $3, 1, 1)",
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
    let found = lookup::event_scan(&store, &id(&late.id), since)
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
        lookup::event_scan(&store, &id(&early.id), since).await,
        Err(LookupError::NotFound)
    ));
    let found = lookup::event_scan(&store, &id(&early.id), 1_790_812_800)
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
    assert_eq!(plain.links.relays, format!("/v1/events/{}/relays", x.id));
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
        readings: vec![
            Rd::ok(1, "req", C0 + 1, C0 + 2, S0),
            Rd::ok(2, "req", C0 + 1, C0 + 2, S0),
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

// Property: the default page has one item per relay that served or announced the event up to `at`, in the order of its
// first sighting, then by its URL, with one sighting per method, access and import run, by first time seen: the first
// over the rows of its key, its delay (live only) and the alias URL when it came by one; the changes of the relay, and the
// change that its word stands on. A walk of 1 item a page, and a page of 0 items followed by one of 10, give the same
// items. `absent,unknown` gives the others with their proofs: a relay where it vanished, with its cause, one that was read
// without it, one that refused and one that nobody asked. The summary counts each of them. A relay asked for by an alias is
// the item of its canonical relay. Source of truth: the rows below (docs/spec/api.md#res-event-relays).
#[tokio::test]
async fn event_relays_items() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let at = S0 + DAY;
    let mut import = Sg::of(&e, 2, "import", S0 + 20);
    import.import_id = 7;
    let (from, to) = (C0 - 10, C0 + 10);
    let refused = Rd::ok(8, "req", from, to, S0 + 2 * HOUR).cut(to, "refused", "auth-required");
    let rec = Rec {
        relays: (1..=8).map(relay).collect(),
        events: vec![e.clone()],
        sightings: vec![
            Sg::of(&e, 1, "live", S0 + 500),
            Sg::of(&e, 1, "live", S0 + 10),
            import,
            Sg::of(&e, 1, "req", S0 + 3 * HOUR + 5),
            Sg::of(&e, 1, "req_auth", S0 + 3 * HOUR + 6),
            Sg::of(&e, 3, "live", S0 + 2 * DAY),
            // relay 5 is an alias of 4, which has the event by its own URL later; by both in one millisecond on `neg`
            Sg::of(&e, 5, "live", S0 + 20),
            Sg::of(&e, 4, "live", S0 + 30),
            Sg::of(&e, 5, "neg", S0 + 40),
            Sg::of(&e, 4, "neg", S0 + 40),
            Sg::of(&e, 4, "neg_auth", S0 + 50),
            // it went from relay 7, came back and went again
            Sg::of(&e, 7, "req", S0),
            Sg::of(&e, 7, "req", S0 + HOUR).seq(1),
            Sg::of(&e, 7, "live", S0 + 2 * HOUR).seq(2),
            Sg::of(&e, 7, "neg", S0 + 3 * HOUR).seq(3),
        ],
        readings: vec![
            Rd::live(1, S0 - HOUR, S0 + 2 * HOUR),
            Rd::ok(3, "req", from, to, S0 + HOUR),
            Rd::ok(6, "req", C0 + 100, C0 + 200, S0 + HOUR),
            refused,
        ],
        ..Rec::default()
    };
    rec.write(&db).await;
    let sql = format!(
        "INSERT INTO {}.relay_canon VALUES (5, 4, 1, now64(3), 'alias-test')",
        db.name()
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    let sql = format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name());
    db.clickhouse().query(&sql).execute().await.unwrap();
    let store = db.store_as(&db.reader().await).await;
    let created = 1_000 * i64::try_from(C0).unwrap();
    let sighting = |method: &str, access: &str, first: i64| {
        let delay = (method == "live").then_some(first - created);
        json!({ "method": method, "access": access, "import_id": null, "first_seen_ms": first, "delay_ms": delay })
    };
    let appeared = |at: i64, method: &str| json!({ "change": "appeared", "at_ms": at, "cause": null, "method": method });
    let vanished = |at: i64| json!({ "change": "vanished", "at_ms": at, "cause": "unexplained", "method": null });
    let proof = |method: &str, import: Option<u16>, at: i64| json!({ "change": { "method": method, "access": "anon", "import_id": import, "noticed_ms": at } });
    let served = |relay: &str, first: i64, sightings: Value, moves: Value, proof: Value| {
        json!({ "relay": relay, "presence": "served", "reason": null, "absent_as_of_ms": null, "first_seen_ms": first,
                "sightings": sightings, "transitions": moves, "proof": proof })
    };
    let mut by_alias = sighting("live", "anon", S0 + 20);
    by_alias["alias"] = "wss://w5.example".into();
    let want = [
        served(
            "wss://w1.example",
            S0 + 10,
            json!([
                sighting("live", "anon", S0 + 10),
                sighting("req", "anon", S0 + 3 * HOUR + 5),
                sighting("req", "auth", S0 + 3 * HOUR + 6),
            ]),
            json!([appeared(S0 + 10, "live")]),
            proof("live", None, S0 + 10),
        ),
        served(
            "wss://w2.example",
            S0 + 20,
            json!([{ "method": "import", "access": "anon", "import_id": 7, "first_seen_ms": S0 + 20,
                     "delay_ms": null }]),
            json!([]),
            proof("import", Some(7), S0 + 20),
        ),
        served(
            "wss://w4.example",
            S0 + 20,
            json!([
                by_alias,
                sighting("neg", "anon", S0 + 40),
                sighting("neg", "auth", S0 + 50)
            ]),
            json!([appeared(S0 + 20, "live")]),
            proof("live", None, S0 + 30),
        ),
    ];
    let id = id(&e.id);
    let seen = EventRelayFilter::default();
    let page = async |filter: &EventRelayFilter, limit: usize, after: Option<String>| {
        let after = after.as_deref();
        fixture::event_relays(&store, &id, instant(at), NOW_MS, filter, limit, after)
            .await
            .unwrap()
    };
    let items = |page: &EventRelaysDoc| -> Vec<Value> {
        let items = page.items.iter();
        items.map(|i| serde_json::to_value(i).unwrap()).collect()
    };
    let (mut got, mut after) = (Vec::new(), None);
    loop {
        let one = page(&seen, 1, after).await;
        got.extend(items(&one));
        after = one.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(got, want);
    // a limit of 0 gives the page of 1: a page of no item would give a next that a walk follows for ever
    let first = page(&seen, 0, None).await;
    assert_eq!(items(&first), want[..1]);
    let rest = page(&seen, 10, first.next).await;
    assert_eq!(items(&rest), want[1..]);
    assert_eq!(rest.next, None);

    let others = fixture::words(&[PresenceWord::Unknown, PresenceWord::Absent]);
    let others = page(&others, 10, None).await;
    let of = |url: &str, word: &str, reason: Option<&str>, as_of: Option<i64>, proof: Value| {
        json!({ "relay": url, "presence": word, "reason": reason, "absent_as_of_ms": as_of, "first_seen_ms": null,
                "sightings": [], "transitions": [], "proof": proof })
    };
    let reading = |started: i64, reached: u64, outcome: &str, reason: &str| {
        json!({ "reading": { "method": "req", "access": "anon", "started_ms": started, "ended_ms": started + HOUR,
                             "t_from": from, "t_to": to, "reached": reached, "outcome": outcome, "reason": reason } })
    };
    let mut gone = of(
        "wss://w7.example",
        "absent",
        None,
        Some(S0 + 3 * HOUR),
        proof("neg", None, S0 + 3 * HOUR),
    );
    gone["first_seen_ms"] = json!(S0);
    gone["sightings"] = json!([
        sighting("req", "anon", S0),
        // a delay is of the first copy alone
        { "method": "live", "access": "anon", "import_id": null, "first_seen_ms": S0 + 2 * HOUR, "delay_ms": null },
    ]);
    gone["transitions"] = json!([
        appeared(S0, "req"),
        vanished(S0 + HOUR),
        appeared(S0 + 2 * HOUR, "live"),
        vanished(S0 + 3 * HOUR),
    ]);
    let without = [
        gone,
        // seen only after the instant, and read before it
        of(
            "wss://w3.example",
            "absent",
            None,
            Some(S0),
            reading(S0, from, "complete", ""),
        ),
        of(
            "wss://w6.example",
            "unknown",
            Some("not_asked"),
            None,
            Value::Null,
        ),
        of(
            "wss://w8.example",
            "unknown",
            Some("refused"),
            None,
            reading(S0 + HOUR, to, "refused", "auth-required"),
        ),
    ];
    assert_eq!(items(&others), without);
    assert_eq!(
        serde_json::to_value(others.presence.unwrap()).unwrap(),
        json!({ "relays": 7, "served": 3, "announced": 0, "absent": 2, "gone": 1, "unknown": 2,
                "gone_by_cause": { "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 1 },
                "unknown_by_reason": { "not_asked": 1, "refused": 1, "not_provable": 0, "restricted_kind": 0,
                                       "removed": 0 } })
    );
    for (url, item) in [
        ("wss://w5.example", &want[2]),
        ("wss://w1.example", &want[0]),
        ("wss://w8.example", &without[3]),
    ] {
        let one = fixture::on_relay(&store, &id, url, Some(at), NOW_MS).await;
        assert_eq!(serde_json::to_value(one.unwrap()).unwrap(), *item);
    }

    // a prune of the month takes the word and the summary with it, and names itself
    let prune = Rec {
        prunes: vec![(9, at - HOUR, vec![202_611])],
        ..Rec::default()
    };
    prune.write(&db).await;
    let one = fixture::on_relay(&store, &id, "wss://w1.example", Some(at), NOW_MS).await;
    let one = serde_json::to_value(one.unwrap()).unwrap();
    assert_eq!(
        (&one["presence"], &one["reason"]),
        (&json!("unknown"), &json!("removed"))
    );
    assert_eq!(
        one["proof"],
        json!({ "prune": { "id": 9, "what": "months", "at_ms": at - HOUR } })
    );
}

// Property: a rebuild of the id index that ends between the look of a lookup and its read of the id gives the event,
// never NotFound (docs/spec/cli.md#exit-codes: with an incomplete id index a command never says "not found"): the
// lookup looks first. Source of truth: the rows below, and the end of a rebuild written in the hook between the two
// reads.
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
    testkit::is_whole(db.postgres(), Locator::IdIndex, false).await;
    let reader = db.store_as(&db.reader().await).await;
    let input = Input::Event(id(&e.id));
    let repaired = async {
        testkit::locate(db.store(), &[Locator::IdIndex], "1").await;
        testkit::is_whole(db.postgres(), Locator::IdIndex, true).await;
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
    // a rebuild that ended before the look, with no index row: NotFound
    let other = Input::Event(id(&hex_of(1, 2)));
    let got = lookup::event(&reader, &other, Some(S0 + DAY), NOW_MS).await;
    assert!(matches!(got, Err(LookupError::NotFound)), "{got:?}");
}

// Property: while the id index waits for its whole rebuild, an event with no sighting is found by its address as by
// its id when the index holds its row: `prune --provenance` leaves such events for good. Without the row the address gives
// IndexIncomplete, as its sightings can be hidden, and after the rebuild the event is found again. An address that no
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
    testkit::is_whole(db.postgres(), Locator::IdIndex, false).await;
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
        matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.progress == Some(0)),
        "{got:?}"
    );
    testkit::is_whole(db.postgres(), Locator::IdIndex, true).await;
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
            matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.progress.is_some()),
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
// words and the instant when one is given. A cursor of another event, word or instant, one beside the filter of one
// relay and one whose key has another form give `Cursor`, a text that is no cursor `NoCursor`, never a page. Source of
// truth: the spec text, computed here with the blake3 crate and a second base64url form; the rows below.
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
        readings: (1..=3)
            .map(|r| Rd::ok(r, "req", C0 - 10, C0 + 10, S0))
            .collect(),
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let at = S0 + DAY;
    let (ia, ib) = (id(&a.id), id(&b.id));
    let (seen, absent) = (
        EventRelayFilter::default(),
        fixture::words(&[PresenceWord::Absent]),
    );
    let page =
        async |e: EventId, at: Option<i64>, filter: &EventRelayFilter, after: Option<String>| {
            let at = at.and_then(instant);
            fixture::event_relays(&store, &e, at, NOW_MS, filter, 1, after.as_deref())
                .await
                .map(|p| (p.items.len(), p.next))
        };
    let next = page(ia, Some(at), &seen, None).await.unwrap().1.unwrap();
    let filter = format!(
        "{{\"at_ms\":{at},\"id\":\"{}\",\"presence\":[\"served\",\"announced\"]}}",
        a.id
    );
    let f = hex::encode(&blake3::hash(filter.as_bytes()).as_bytes()[..8]);
    let k = format!("[{},\"wss://w1.example\"]", S0 + 5 * HOUR);
    assert_eq!(
        next,
        b64_bits(format!("{{\"k\":{k},\"f\":\"{f}\"}}").as_bytes())
    );
    // the same words in another order, one of them twice, are the same filter
    let same = fixture::words(&[
        PresenceWord::Announced,
        PresenceWord::Served,
        PresenceWord::Announced,
    ]);
    for filter in [&seen, &same] {
        let last = page(ia, Some(at), filter, Some(next.clone())).await;
        assert_eq!(last.unwrap(), (1, None));
    }
    let other_form = b64_bits(format!("{{\"k\":\"wss://w1.example\",\"f\":\"{f}\"}}").as_bytes());
    let one = EventRelayFilter::Relay(w1());
    let is_other: fn(&LookupError) -> bool = |e| matches!(e, LookupError::Cursor);
    let is_none: fn(&LookupError) -> bool = |e| matches!(e, LookupError::NoCursor);
    for (is, e, at, filter, cursor) in [
        (is_other, ib, Some(at), &seen, next.clone()),
        (is_other, ia, Some(at), &absent, next.clone()),
        (is_other, ia, Some(at), &one, next.clone()),
        (is_other, ia, Some(at + 1), &seen, next.clone()),
        (is_other, ia, None, &seen, next.clone()),
        (is_other, ia, Some(at), &seen, other_form),
        (is_none, ia, Some(at), &seen, next[1..].to_owned()),
        (is_none, ia, Some(at), &seen, format!("{next}=")),
        (is_none, ia, Some(at), &seen, b64_bits(b"not json")),
        (is_none, ia, Some(at), &seen, String::new()),
    ] {
        let got = page(e, at, filter, Some(cursor.clone())).await;
        assert!(got.as_ref().is_err_and(is), "{cursor}: {got:?}");
    }
    // with no instant, the cursor binds none: a walk at as_of, the W of the newest batch row of collect
    db.postgres()
        .execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'live', to_timestamp($1::bigint), $2, 1, 1)",
            &[&((S0 + DAY) / 1000), &i32::from(INS + 1)],
        )
        .await
        .unwrap();
    let next = page(ib, None, &seen, None).await.unwrap().1;
    let (n, next) = page(ib, None, &seen, next).await.unwrap();
    assert_eq!(n, 1);
    assert_eq!(page(ib, None, &seen, next).await.unwrap(), (1, None));
}

// Property: a walk of the relays of an event at a span back from now has on every page the instant of page 1: page 2,
// asked one hour later, neither gains the relay that was read after that instant nor drops one. A cursor holds for the
// span as page 1 had it: not for the instant that the span meant, for another span, or with no instant or two of them;
// one with another instant only moves the instant of its own walk. Source of truth: docs/spec/api.md#pagination ("All
// pages of a walk have one window"), and the readings written here.
#[tokio::test]
async fn one_instant_of_a_span() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let read = |relay, ended| Rd::ok(relay, "req", C0 - 10, C0 + 10, ended);
    let late = NOW_MS - 12 * HOUR + HOUR / 2;
    Rec {
        relays: (1..=4)
            .map(|r| (r, format!("wss://w{r}.example")))
            .collect(),
        events: vec![e.clone()],
        readings: vec![
            read(1, NOW_MS - DAY),
            read(2, late),
            read(3, NOW_MS - DAY),
            read(4, NOW_MS - DAY),
        ],
        ..Rec::default()
    }
    .write(&db)
    .await;
    let store = db.store_as(&db.reader().await).await;
    let id = id(&e.id);
    let absent = fixture::words(&[PresenceWord::Absent]);
    let page = async |at: &str, now_ms: i64, after: Option<&str>| {
        let at = bigbrotr_core::time::parse(at, Axis::Clock, End::First).unwrap();
        fixture::event_relays(&store, &id, Some(at), now_ms, &absent, 1, after)
            .await
            .map(|p| {
                let relays: Vec<String> = p.items.into_iter().map(|i| i.relay).collect();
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
            "{{\"at_ms\":{at},\"id\":\"{}\",\"presence\":[\"absent\"]}}",
            e.id
        );
        hex::encode(&blake3::hash(filter.as_bytes()).as_bytes()[..8])
    };
    let cursor = |f: &str, b: &str| {
        b64_bits(format!("{{\"k\":[null,\"wss://w1.example\"],\"f\":\"{f}\"{b}}}").as_bytes())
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
