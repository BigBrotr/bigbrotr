//! The current version of a coordinate with more versions than one read of arrivals takes, and the lists of long relay
//! URLs: each statement stays inside `max_query_size` of the reader (docs/spec/data.md#current-state).

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{EventDoc, Sighting, WriteRelayCounts};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::url::canonical;
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, LookupError, Word};

use super::fixture::{self, DAY, Ev, HOUR, NOW_MS, Rec, S0, Sg, Ss, hex_of, instant, n64};
use super::{C0, id, key, r_tag};

const AT: i64 = S0 + 5 * DAY;

async fn event(store: &Store, input: &Input) -> Result<EventDoc, LookupError> {
    lookup::event(store, input, Some(AT), NOW_MS)
        .await
        .map(|f| f.doc)
}

fn address(kind: u16, author: &str, d: &str) -> Input {
    Input::Address(Coordinate {
        kind: Kind(kind),
        pubkey: key(author),
        d: d.to_owned(),
    })
}

/// A sighting of `e` two days before its `created_at`: `e` does not compete. Its insert day alone would let it
/// compete, so a lookup that misses the sighting takes `e` for the current version.
fn early(e: &Ev) -> Sg {
    Sg::of(
        e,
        1,
        "live",
        i64::try_from(e.created_at).unwrap() * 1_000 - 2 * DAY,
    )
}

/// The id, `versions` and `marks.replaced` of an answer.
fn facts(doc: &EventDoc) -> (&str, Option<u64>, bool) {
    (
        doc.event.id.as_str(),
        doc.versions.map(|v| v.get()),
        doc.marks.replaced,
    )
}

// Property: for an author with 3,000 versions of one addressable coordinate, whose newest 1,200 do not compete, the
// lookup by address gives the winner of the SQL below, the lookup by id gives each asked version with
// `marks.replaced`, and both give the number of versions of that SQL; a version of another `d` or another author is
// not counted. Source of truth: the current-state rule of docs/spec/data.md#current-state, as one statement of the
// admin user on `events` and `sightings`.
#[tokio::test]
async fn author_with_3000_versions() {
    let db = fixture::database().await;
    let (author, other) = (hex_of(2, 1), hex_of(2, 2));
    let of = |n: u64, author: &str, d: &str| {
        let mut e = Ev::new(&hex_of(1, n), author, 30_166, C0 + n / 2);
        e.tags = vec![vec!["d".to_owned(), d.to_owned()]];
        e
    };
    // two versions a second: each `created_at` is a tie of two ids
    let versions: Vec<Ev> = (0..3_000).map(|n| of(n, &author, "x")).collect();
    let (y, foreign) = (of(9_000, &author, "y"), of(9_001, &other, "x"));
    let mut rec = Rec {
        relays: vec![super::relay(1)],
        events: versions.clone(),
        ..Rec::default()
    };
    for (n, e) in versions.iter().enumerate() {
        rec.sightings.push(if n < 1_800 {
            Sg::of(e, 1, "live", S0)
        } else {
            early(e)
        });
    }
    rec.sightings.push(Sg::of(&y, 1, "live", S0));
    rec.sightings.push(Sg::of(&foreign, 1, "live", S0));
    rec.events.extend([y.clone(), foreign.clone()]);
    rec.write(&db).await;
    let (winner, count): (String, u64) = db
        .clickhouse()
        .query(
            "SELECT argMinIf(lower(hex(e.id)), (-toInt64(e.created_at), e.id), \
                 toInt64(e.created_at) * 1000 <= toUnixTimestamp64Milli(s.arrival) + 86400000), uniqExact(e.id) \
             FROM events AS e INNER JOIN (SELECT id, min(first_seen) AS arrival FROM sightings GROUP BY id) AS s \
               ON s.id = e.id \
             WHERE e.kind = 30166 AND e.pubkey = unhex(?) AND e.tags[1][2] = 'x'",
        )
        .bind(&author)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(count, 3_000);
    let store = db.store_as(&db.reader().await).await;
    let current = event(&store, &address(30_166, &author, "x")).await.unwrap();
    assert_eq!(facts(&current), (winner.as_str(), Some(count), false));
    let by_id = event(&store, &Input::Event(id(&winner))).await.unwrap();
    assert_eq!(facts(&by_id), (winner.as_str(), Some(count), false));
    for n in [0, 1_799, 1_800, 2_999] {
        let asked = versions
            .get(n)
            .filter(|e| e.id != winner)
            .unwrap_or(&versions[1_798]);
        let doc = event(&store, &Input::Event(id(&asked.id))).await.unwrap();
        assert_eq!(facts(&doc), (asked.id.as_str(), Some(count), true));
    }
    for e in [&y, &foreign] {
        let doc = event(&store, &Input::Event(id(&e.id))).await.unwrap();
        assert_eq!(facts(&doc), (e.id.as_str(), Some(1), false));
    }
}

// Property: with as many versions as one read of arrivals takes (500), one less, one more and two more, every version
// has its own arrival: all but the oldest two do not compete, and one that missed its arrival would win. The two are a
// tie, so the winner, the lower id, is the last version of a read or the first of the next. With no version that
// competes the address is not found, and the version asked by its id is not replaced. Source of truth:
// docs/spec/data.md#current-state against the rows below.
#[tokio::test]
async fn each_version_has_its_arrival() {
    let db = fixture::database().await;
    let mut rec = Rec {
        relays: vec![super::relay(1)],
        ..Rec::default()
    };
    let mut want = Vec::new();
    for count in [499, 500, 501, 502_u64] {
        let author = hex_of(2, count);
        // n 0 and 1 have one `created_at`
        let versions: Vec<Ev> = (0..count)
            .map(|n| Ev::new(&hex_of(1, count * 1_000 + n), &author, 0, C0 + n.max(1)))
            .collect();
        rec.sightings
            .extend(versions.iter().enumerate().map(|(n, e)| {
                if n < 2 {
                    Sg::of(e, 1, "live", S0)
                } else {
                    early(e)
                }
            }));
        want.push((
            count,
            author,
            versions[0].id.clone().min(versions[1].id.clone()),
        ));
        rec.events.extend(versions);
    }
    let none = hex_of(2, 9);
    let future: Vec<Ev> = (0..501)
        .map(|n| Ev::new(&hex_of(1, 9_000_000 + n), &none, 0, C0 + n))
        .collect();
    rec.sightings.extend(future.iter().map(early));
    rec.events.extend(future.clone());
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    for (count, author, winner) in &want {
        let doc = event(&store, &address(0, author, "")).await.unwrap();
        assert_eq!(facts(&doc), (winner.as_str(), Some(*count), false));
    }
    assert!(matches!(
        event(&store, &address(0, &none, "")).await,
        Err(LookupError::NotFound)
    ));
    let doc = event(&store, &Input::Event(id(&future[0].id)))
        .await
        .unwrap();
    assert_eq!(facts(&doc), (future[0].id.as_str(), Some(501), false));
}

// Property: for an author with 3,000 relay lists, the write relays of an event are those of the list that held at its
// `created_at`: 1,000 lists are newer than the event, the next 1,200 do not compete. Source of truth:
// docs/spec/api.md#res-event and docs/spec/data.md#current-state against the rows below.
#[tokio::test]
async fn write_relays_of_3000_lists() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let e = Ev::new(&hex_of(3, 1), &author, 1, C0);
    let lists: Vec<Ev> = (0..3_000)
        .map(|n| {
            let mut list = Ev::new(&hex_of(1, n), &author, 10_002, C0 - 1_999 + n);
            list.tags = (0..=n % 3)
                .map(|r| r_tag(&format!("wss://l{n}-{r}.example"), None))
                .collect();
            list
        })
        .collect();
    let mut rec = Rec {
        relays: vec![super::relay(1)],
        events: lists.clone(),
        ..Rec::default()
    };
    rec.sightings
        .extend(lists.iter().enumerate().map(|(n, list)| {
            if (800..2_000).contains(&n) {
                early(list)
            } else {
                Sg::of(list, 1, "live", S0)
            }
        }));
    rec.sightings.push(Sg::of(&e, 1, "live", S0));
    rec.events.push(e.clone());
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let doc = event(&store, &Input::Event(id(&e.id))).await.unwrap();
    let held = &lists[799];
    assert_eq!(
        doc.write_relays.map(Into::into),
        Some(WriteRelayCounts {
            relay_list: held.id.clone(),
            list_created_at: held.created_at,
            // 799 mod 3 is 1
            declared: 2,
            served: 0,
            announced: 0,
            absent: 0,
            unknown: 2,
        })
    );
}

// Property (hostile): relay URLs of 2,000 characters, 140 of them, are more text than one statement takes. An author's
// list that names them all, and a page of the sightings of an event that they all served, still give each relay its
// answer and each item its session. Source of truth: the rows below (docs/spec/api.md#res-event,
// docs/spec/api.md#res-sightings).
#[tokio::test]
async fn long_relay_urls() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let e = Ev::new(&hex_of(1, 1), &author, 1, C0);
    let mut list = Ev::new(&hex_of(1, 2), &author, 10_002, C0 - 10);
    let relays: Vec<(u32, String)> = (1..=140)
        .map(|n| {
            let url = format!("wss://w{n}.example/{}", "path/".repeat(396));
            (n, canonical(&url).unwrap().as_str().to_owned())
        })
        .collect();
    assert!(relays.iter().map(|(_, u)| u.len()).sum::<usize>() > 262_144);
    list.tags = relays.iter().map(|(_, u)| r_tag(u, None)).collect();
    let mut rec = Rec {
        relays: relays.clone(),
        events: vec![e.clone(), list.clone()],
        sightings: vec![Sg::of(&list, 1, "live", S0)],
        ..Rec::default()
    };
    for (n, _) in &relays {
        rec.sightings.push(Sg::of(&e, *n, "req", S0));
        rec.sessions.push(Ss::ok(
            u64::from(*n) + 2_000,
            *n,
            "req",
            C0 - 10,
            C0 + 10,
            S0 + HOUR,
        ));
    }
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let doc = event(&store, &Input::Event(id(&e.id))).await.unwrap();
    let all = n64(relays.len());
    assert_eq!(
        doc.write_relays.map(Into::into),
        Some(WriteRelayCounts {
            relay_list: list.id.clone(),
            list_created_at: list.created_at,
            declared: all,
            served: all,
            announced: 0,
            absent: 0,
            unknown: 0,
        })
    );
    let page = lookup::sightings(
        &store,
        &id(&e.id),
        instant(AT),
        NOW_MS,
        Word::Seen,
        200,
        None,
    )
    .await
    .unwrap();
    let mut got: Vec<(String, u64)> = page
        .items
        .iter()
        .map(|i| match i {
            Sighting::Seen { relay, session, .. } => (relay.clone(), *session),
            other => panic!("not a served item: {other:?}"),
        })
        .collect();
    let mut want: Vec<(String, u64)> = relays
        .iter()
        .map(|(n, u)| (u.clone(), u64::from(*n) + 2_000))
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
}
