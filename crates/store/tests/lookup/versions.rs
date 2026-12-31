//! The current version of a coordinate with more versions than one read of arrivals takes, and the lists of long relay
//! URLs: each statement stays inside `max_query_size` of the reader (docs/spec/data.md#current-state).

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{EventDoc, WriteRelayCounts};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::url::canonical;
use bigbrotr_store::Store;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self, EventRelayFilter, LookupError};
use bigbrotr_store::testkit;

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

// Property: an addressable event of an author with 300,000 other addresses of its kind, as a key that signs an assertion
// for each user, costs no read of them, by its id and by its address; its versions are those of its whole `d` tag: one
// of 201 bytes, not the one that differs in the last byte. While `tags` waits for its whole rebuild, and for the empty
// `d`, which can have no tag, all of the kind is read and the answer is the same. Source of truth: the rows below, and
// `read_rows` of ClickHouse's own `system.query_log`.
#[tokio::test]
async fn other_addresses_cost_nothing() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let long = |last: &str| format!("{}{last}", "k".repeat(200));
    let of = |n: u64, created_at: u64, tags: &[&str]| {
        let mut e = Ev::new(&hex_of(1, n), &author, 30_382, created_at);
        e.tags = tags
            .iter()
            .map(|d| vec!["d".to_owned(), (*d).to_owned()])
            .collect();
        e
    };
    let (one, two) = (long("1"), long("2"));
    let events = [
        of(1, C0, &["user"]),
        of(2, C0 + 9_000, &["user", "x"]),
        of(3, C0 + 1, &[&one]),
        of(4, C0 + 9_001, &[&one]),
        of(5, C0 + 9_002, &[&two]),
        // the first tag is the address
        of(6, C0 + 9_003, &["x", "user"]),
        of(7, C0 + 2, &[]),
        of(8, C0 + 9_004, &[""]),
    ];
    let rec = Rec {
        relays: vec![super::relay(1)],
        sightings: events.iter().map(|e| Sg::of(e, 1, "live", S0)).collect(),
        events: events.to_vec(),
        ..Rec::default()
    };
    rec.write(&db).await;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 30382, unhex('{author}'), {C0} + number % 9000, SHA256(toString(number)), \
                    toFixedString('', 64), [['d', lower(hex(SHA256(concat('d', toString(number)))))]], '', 0, 'full', 20000 \
             FROM numbers(300000)"
        ),
        "INSERT INTO tags SELECT 'd', tags[1][2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
         FROM events WHERE ins = 20000"
            .to_owned(),
        "OPTIMIZE TABLE events FINAL".to_owned(),
        "OPTIMIZE TABLE tags FINAL".to_owned(),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let ask = async |n: usize, input: &Input, count, replaced| {
        let doc = event(&store, input).await.unwrap();
        let want = (events[n].id.as_str(), Some(count), replaced);
        assert_eq!(facts(&doc), want, "{input:?}");
    };
    let named = async || {
        for (n, d, count, replaced) in [
            (0, "user", 2, true),
            (1, "user", 2, false),
            (2, &one, 2, true),
            (3, &one, 2, false),
            (4, &two, 1, false),
            (5, "x", 1, false),
        ] {
            let by_id = Input::Event(id(&events[n].id));
            ask(n, &by_id, count, replaced).await;
            if !replaced {
                ask(n, &address(30_382, &author, d), count, false).await;
            }
        }
    };
    named().await;
    let asked = "SELECT read_rows FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                 AND query_kind = 'Select' AND query LIKE '%count() OVER (PARTITION%30382%' AND query NOT LIKE '%query_log%'";
    // six ids and four addresses, each once
    let read: Vec<u64> = db.query_log(asked, 10).await;
    assert_eq!(read.len(), 10, "{read:?}");
    assert!(read.iter().all(|rows| *rows < 60_000), "{read:?}");

    ask(6, &Input::Event(id(&events[6].id)), 2, true).await;
    ask(7, &Input::Event(id(&events[7].id)), 2, false).await;
    ask(7, &address(30_382, &author, ""), 2, false).await;
    testkit::is_whole(db.postgres(), Locator::Tags, false).await;
    db.clickhouse()
        .query("TRUNCATE TABLE tags")
        .execute()
        .await
        .unwrap();
    named().await;
}

// Property: an address whose `d` is one that everybody uses, as `general` of NIP-38, costs the events of its own author and
// not the 300,000 of the others: alone, and beside another address in one read. Source of truth: the rows below, and
// `read_rows` of ClickHouse's own `system.query_log`.
#[tokio::test]
async fn a_d_that_everybody_uses_costs_nothing() {
    let db = fixture::database().await;
    let of = |n: u64, author: u64, created_at: u64| {
        let mut e = Ev::new(&hex_of(1, n), &hex_of(2, author), 30_315, created_at);
        e.tags = vec![vec!["d".to_owned(), "general".to_owned()]];
        e
    };
    let events = [of(1, 1, C0), of(2, 1, C0 + 9_000), of(3, 2, C0 + 1)];
    let rec = Rec {
        relays: vec![super::relay(1)],
        sightings: events.iter().map(|e| Sg::of(e, 1, "live", S0)).collect(),
        events: events.to_vec(),
        ..Rec::default()
    };
    rec.write(&db).await;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 30315, SHA256(toString(number)), {C0} + number % 9000, SHA256(concat('s', toString(number))), \
                    toFixedString('', 64), [['d', 'general']], '', 0, 'full', 20000 \
             FROM numbers(300000)"
        ),
        "INSERT INTO tags SELECT 'd', tags[1][2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
         FROM events WHERE ins = 20000"
            .to_owned(),
        "OPTIMIZE TABLE events FINAL".to_owned(),
        "OPTIMIZE TABLE tags FINAL".to_owned(),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let door = lookup::Door::from(&store);
    let of = |author: u64| Coordinate {
        kind: Kind(30_315),
        pubkey: key(&hex_of(2, author)),
        d: "general".to_owned(),
    };
    let mut read = Vec::new();
    for (asked, want) in [
        (vec![of(1)], vec![(2, 2)]),
        (vec![of(2), of(1)], vec![(1, 3), (2, 2)]),
    ] {
        let (versions, rows) = door.versions(&asked).await.unwrap();
        let got = versions
            .iter()
            .map(|v| (v.stored, v.current.map(|c| hex::encode(c.id.0))));
        let want = want.iter().map(|(n, e)| (*n, Some(hex_of(1, *e))));
        assert_eq!(got.collect::<Vec<_>>(), want.collect::<Vec<_>>());
        read.push(rows);
    }
    assert!(read.iter().all(|rows| *rows < 60_000), "{read:?}");
}

// Property: a version that an epoch has stored and not acknowledged, so that `tags` has no row of it yet, does not leave its
// address out, alone or beside one that is there. An address that nobody wrote is absent all the while. Source of truth:
// docs/spec/flow.md#epoch (the order of the steps), the rows written here; with the epoch acknowledged and still no row,
// a state that collect never leaves, the address is missed, so the read did go through `tags`.
#[tokio::test]
async fn an_address_that_is_being_stored_is_there() {
    const NUMBER: u64 = 1_000;
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let late = hex_of(1, 1);
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 30382, unhex('{author}'), {C0} + number, SHA256(toString(number)), toFixedString('', 64), \
                    [['d', concat('d', toString(number))]], '', 0, 'full', 20000 FROM numbers(30000)"
        ),
        "INSERT INTO tags SELECT 'd', tags[1][2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) FROM events"
            .to_owned(),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (30382, unhex('{author}'), {C0}, unhex('{late}'), unhex(repeat('00', 64)), [['d', 'late']], '', 0, 'full', 20000)"
        ),
        format!(
            "INSERT INTO by_arrival SELECT {NUMBER}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events WHERE id = unhex('{late}')"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let asked = ["late", "d7", "nobody"].map(|d| Coordinate {
        kind: Kind(30_382),
        pubkey: key(&author),
        d: d.to_owned(),
    });
    let stored = async |of: &[Coordinate]| {
        let (versions, _) = lookup::Door::from(&store).versions(of).await.unwrap();
        versions.iter().map(|v| v.stored).collect::<Vec<_>>()
    };
    let pg = async |sql: String| db.postgres().batch_execute(&sql).await.unwrap();
    pg(format!(
        "INSERT INTO open_epoch (epoch, writer) VALUES ({NUMBER}, 'live')"
    ))
    .await;
    for state in ["open", "taken after the look"] {
        assert_eq!(stored(&asked[..1]).await, [1], "{state}");
        assert_eq!(stored(&asked).await, [1, 1, 0], "{state}");
        pg("DELETE FROM open_epoch".to_owned()).await;
    }
    pg(format!(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({NUMBER}, 'live', now(), 20000, 1, 1)"
    ))
    .await;
    assert_eq!(stored(&asked).await, [0, 1, 0]);
}

// Property: with as many versions as the reads take, the second one up to the 17th and the third up to the 273rd, and of the
// fourth one as many as a statement of arrivals takes, one less, one more and two more, every version has its own arrival:
// all but the oldest two do not compete, and one that missed its arrival would win. The two are a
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
    for count in [
        16, 17, 18, 19, 272, 273, 274, 275, 1_272, 1_273, 1_274, 1_275_u64,
    ] {
        let author = hex_of(2, count);
        // n 0 and 1 have one `created_at`
        let versions: Vec<Ev> = (0..count)
            .map(|n| Ev::new(&hex_of(1, count * 10_000 + n), &author, 0, C0 + n.max(1)))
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
    let future: Vec<Ev> = (0..273)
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
    assert_eq!(facts(&doc), (future[0].id.as_str(), Some(273), false));
}

// Property: one read gives the versions of each asked coordinate in the order of the question. Of those that compete the
// highest `created_at` wins, at a tie the lowest id; a version more than a day after its arrival does not compete, its
// arrival is its first sighting or else the end of its insert day; an addressable coordinate takes only the versions of its
// `d`, also of one that shares its first 128 bytes, and a replaceable one takes every version, whatever its `d`. Source of
// truth: the table of docs/spec/data.md#current-state, applied by hand to the versions below.
#[tokio::test]
async fn versions_of_many() {
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let end = (u64::from(fixture::INS) + 1) * 86_400;
    let of = |n: u64, kind: u16, created_at: u64, d: &str| {
        let mut e = Ev::new(&hex_of(1, n), &author, kind, created_at);
        e.tags = vec![vec!["d".to_owned(), d.to_owned()]];
        e
    };
    let whole = "k".repeat(128);
    let longer = format!("{whole}k");
    let events = [
        of(1, 0, end - 10, ""),
        of(2, 0, end - 10, "x"),
        // more than a day after the end of its insert day, no sighting
        of(3, 0, end + 86_401, ""),
        // a day after its first sighting, the last instant that competes
        of(4, 3, end + 200_000, ""),
        of(5, 30_023, end - 5, "a"),
        of(6, 30_023, end - 1, ""),
        // a second more than a day after its first sighting
        of(7, 30_023, end - 2, "b"),
        of(8, 30_023, end - 8, &whole),
        of(9, 30_023, end - 7, &longer),
        of(10, 30_023, end - 6, "a"),
        of(11, 30_024, end - 4, "a"),
    ];
    let seen =
        |n: usize, s: u64| Sg::of(&events[n - 1], 1, "live", i64::try_from(s).unwrap() * 1_000);
    let rec = Rec {
        relays: vec![super::relay(1)],
        sightings: vec![seen(4, end + 200_000 - 86_400), seen(7, end - 2 - 86_401)],
        events: events.to_vec(),
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let asked = [
        (30_023, "b", 1, None),
        // of two at one instant the id of the second is the lower one: 3c… and 9e…
        (0, "", 3, Some(2)),
        (30_023, "a", 2, Some(5)),
        (30_023, &whole, 1, Some(8)),
        (3, "", 1, Some(4)),
        (30_023, "none", 0, None),
        (30_023, &longer, 1, Some(9)),
        (30_023, "", 1, Some(6)),
        (10_002, "", 0, None),
        (30_024, "a", 1, Some(11)),
    ];
    let coordinates = asked.map(|(kind, d, ..)| Coordinate {
        kind: Kind(kind),
        pubkey: key(&author),
        d: d.to_owned(),
    });
    let door = lookup::Door::from(&store);
    let (versions, read) = door.versions(&coordinates).await.unwrap();
    let got = versions
        .iter()
        .map(|v| (v.stored, v.current.map(|c| hex::encode(c.id.0))));
    let want = asked.map(|(.., stored, n)| (stored, n.map(|n| hex_of(1, n))));
    assert_eq!(got.collect::<Vec<_>>(), want);
    assert!(read > 0);
    // before the first closed day all of them are read from `events`
    let (current, _) = door.current(0, &coordinates).await.unwrap();
    let got = current.iter().map(|v| v.map(|v| hex::encode(v.id.0)));
    let want = asked.map(|(.., n)| n.map(|n| hex_of(1, n)));
    assert_eq!(got.collect::<Vec<_>>(), want);
}

// Property: after a closed day the current version is the winner of the table `current` and of what is stored since: a
// version that came later and is dated later, one of the same second with the lower id, one dated ahead that does not
// compete, one dated ahead whose arrival lets it compete, a version of an address that is new, and an older one that came
// late. The 20,000 versions of the closed days are not read. Source of truth: the table of
// docs/spec/data.md#current-state, applied by hand to the versions below, and `read_rows` of the engine.
#[tokio::test]
async fn current_since_the_last_closed_day() {
    let db = fixture::database().await;
    let today = u64::from(fixture::INS) * 86_400;
    let (yesterday, end) = (today - 10, today + 86_400);
    let of = |n: u64, author: u64, kind: u16, created_at: u64, d: &str| {
        let mut e = Ev::new(&hex_of(1, n), &hex_of(2, author), kind, created_at);
        e.tags = vec![vec!["d".to_owned(), d.to_owned()]];
        e
    };
    let long = "k".repeat(300);
    let events = [
        of(1, 1, 0, today + 5, ""),
        // 9e… and 3c…: the second is the lower id
        of(2, 2, 0, yesterday, ""),
        // no sighting, a second more than a day after the end of its insert day
        of(3, 3, 0, end + 86_401, ""),
        // a day after its first sighting, and a second more
        of(4, 4, 0, end + 80_000, ""),
        of(5, 5, 0, end + 80_001, ""),
        of(6, 6, 30_023, today + 1, "a"),
        of(7, 6, 30_023, today + 2, &long),
        of(8, 7, 0, yesterday - 5, ""),
        of(9, 8, 1, today + 3, ""),
    ];
    let seen =
        |n: usize, s: u64| Sg::of(&events[n - 1], 1, "live", i64::try_from(s).unwrap() * 1_000);
    let rec = Rec {
        relays: vec![super::relay(1)],
        sightings: vec![seen(4, end - 6_400), seen(5, end - 6_400)],
        events: events.to_vec(),
        ..Rec::default()
    };
    rec.write(&db).await;
    // the version of the closed days of each author, and 20,000 older ones of the first
    let old = |author: u64| hex_of(5, author);
    let mut sql = vec![format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 0, unhex('{}'), {yesterday} - number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, \
                'full', {} FROM numbers(1, 20000)",
        hex_of(2, 1),
        fixture::INS - 1
    )];
    for (author, kind, d) in [(1, 0, ""), (2, 0, ""), (3, 0, ""), (4, 0, ""), (5, 0, "")]
        .into_iter()
        .chain([(6, 30_023, "a"), (6, 30_023, "b"), (7, 0, "")])
    {
        sql.push(format!(
            "INSERT INTO current SELECT {kind}, unhex('{}'), '{d}', ({yesterday}, bitNot(unhex('{}'))), 1",
            hex_of(2, author),
            old(author)
        ));
    }
    for sql in &sql {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let low = hex_of(1, 2).min(old(2));
    let asked = [
        (1, 0, "", Some(hex_of(1, 1))),
        (2, 0, "", Some(low)),
        (3, 0, "", Some(old(3))),
        (4, 0, "", Some(hex_of(1, 4))),
        (5, 0, "", Some(old(5))),
        (6, 30_023, "a", Some(hex_of(1, 6))),
        (6, 30_023, "b", Some(old(6))),
        (6, 30_023, long.as_str(), Some(hex_of(1, 7))),
        (6, 30_023, "none", None),
        (7, 0, "", Some(old(7))),
        (8, 0, "", None),
    ];
    let coordinates = asked.clone().map(|(author, kind, d, _)| Coordinate {
        kind: Kind(kind),
        pubkey: key(&hex_of(2, author)),
        d: d.to_owned(),
    });
    let (current, read) = lookup::Door::from(&store)
        .current(fixture::INS - 1, &coordinates)
        .await
        .unwrap();
    let got = current.iter().map(|v| v.map(|v| hex::encode(v.id.0)));
    assert_eq!(got.collect::<Vec<_>>(), asked.map(|(.., want)| want));
    assert!(read < 5_000, "{read}");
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
// list that names them all, and a page of the relays of an event that they all served, still give each relay its
// answer and each item its session. No statement of the two reads the log of the states of the relays, which grows with
// every round of the census. Source of truth: the rows below (docs/spec/api.md#res-event,
// docs/spec/api.md#res-event-relays), and `read_rows` of ClickHouse's own `system.query_log`.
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
    let log = "INSERT INTO relay_state_log SELECT 1 + number % 140, 1 + number, 'active', 'active', 'up', 'answered', 0, \
               '', 1 FROM numbers(300000)";
    db.clickhouse().query(log).execute().await.unwrap();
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
    let filter = EventRelayFilter::default();
    let page = fixture::event_relays(&store, &id(&e.id), instant(AT), NOW_MS, &filter, 200, None)
        .await
        .unwrap();
    let mut got: Vec<(String, u64)> = page
        .items
        .iter()
        .map(|i| (i.relay.clone(), i.sightings[0].session.unwrap()))
        .collect();
    let mut want: Vec<(String, u64)> = relays
        .iter()
        .map(|(n, u)| (u.clone(), u64::from(*n) + 2_000))
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    let asked = "SELECT read_rows FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                 AND query_kind = 'Select' AND query NOT LIKE '%query_log%'";
    let read: Vec<u64> = db.query_log(asked, 15).await;
    assert!(read.iter().all(|rows| *rows < 100_000), "{read:?}");
}

// Property: the sessions that prove the sightings of an event cost no read of the months before them: with 300,000 of
// 1,500 relays in one part with the later ones, the page of an event on 200 of these relays names the session of each
// sighting. Source of truth: the rows below, and `read_rows` of ClickHouse's own `system.query_log`.
#[tokio::test]
async fn older_sessions_cost_nothing() {
    let db = fixture::database().await;
    let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, C0);
    let on: Vec<u32> = (1..=200).map(|n| n * 7).collect();
    let rec = Rec {
        relays: on.iter().map(|n| super::relay(*n)).collect(),
        events: vec![e.clone()],
        sightings: on.iter().map(|n| Sg::of(&e, *n, "req", S0)).collect(),
        ..Rec::default()
    };
    rec.write(&db).await;
    let of = |first: u64, at: &str, rows: u32| {
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT {first} + number, 1 + number % 1500, 'anon', 'req', '{{}}', 0, 1, {at} AS s, s + 5, 'ok' FROM numbers({rows})"
        )
    };
    let second = S0 / 1_000;
    for sql in [
        of(
            10_000,
            &format!("{} + number * 86", second - 300 * 86_400),
            300_000,
        ),
        of(1_000_000, &format!("{second} - 1"), 1_500),
        "OPTIMIZE TABLE sessions FINAL".to_owned(),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let filter = EventRelayFilter::default();
    let page = fixture::event_relays(&store, &id(&e.id), instant(AT), NOW_MS, &filter, 200, None)
        .await
        .unwrap();
    let mut got: Vec<(String, Option<u64>)> = page
        .items
        .iter()
        .map(|i| (i.relay.clone(), i.sightings[0].session))
        .collect();
    let mut want: Vec<(String, Option<u64>)> = on
        .iter()
        .map(|n| (super::relay(*n).1, Some(1_000_000 + u64::from(*n) - 1)))
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    let asked = "SELECT read_rows FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                 AND query_kind = 'Select' AND query LIKE '%FROM %sessions FINAL WHERE has(address.1, relay)%' \
                 AND query NOT LIKE '%query_log%'";
    let read: Vec<u64> = db.query_log(asked, 1).await;
    assert!(matches!(read[..], [rows] if rows < 60_000), "{read:?}");
}

// Property: a version that an epoch has stored and not acknowledged is the current one also where the author has an older
// version. Source of truth: the rows of `events` written here.
#[tokio::test]
async fn a_newer_version_that_is_being_stored_is_the_current_one() {
    const NUMBER: u64 = 1_000;
    let db = fixture::database().await;
    let author = hex_of(2, 1);
    let of = |n: u64, at: u64| Ev::new(&hex_of(1, n), &author, 0, at);
    let (old, new) = (of(1, C0), of(2, C0 + 60));
    let events = vec![old, new.clone()];
    let rec = Rec {
        relays: vec![super::relay(1)],
        sightings: events.iter().map(|e| Sg::of(e, 1, "live", S0)).collect(),
        events,
        ..Rec::default()
    };
    rec.write(&db).await;
    let of_new = format!("substring(unhex('{}'), 1, 8)", new.id);
    for sql in [
        format!("DELETE FROM by_author WHERE id8 = {of_new}"),
        "DELETE FROM by_arrival WHERE 1".to_owned(),
        format!(
            "INSERT INTO by_arrival SELECT {NUMBER}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events WHERE substring(id, 1, 8) = {of_new}"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let open = format!("INSERT INTO open_epoch (epoch, writer) VALUES ({NUMBER}, 'live')");
    db.postgres().batch_execute(&open).await.unwrap();
    let store = db.store_as(&db.reader().await).await;
    let Input::Address(of) = address(0, &author, "") else {
        unreachable!()
    };
    let (versions, _) = lookup::Door::from(&store)
        .versions(std::slice::from_ref(&of))
        .await
        .unwrap();
    let got = versions[0].current.map(|v| v.id);
    assert_eq!((versions[0].stored, got), (2, Some(id(&new.id))));
}

// Property: a list that is longer than the text of one statement is read in several, and each current version is found: 700
// addresses with a `d` of 0 to 299 bytes, and one kind of 2,000 authors. A page of 500 with short ones is one statement.
// Source of truth: the events written here, one for each address, and the limit of the engine, which refuses a longer text.
#[tokio::test]
async fn a_list_is_cut_by_the_length_of_its_text() {
    let db = fixture::database().await;
    let day = u64::from(fixture::INS) * 86_400;
    let addresses = (0..700).map(|n| {
        (
            30_023,
            hex_of(2, n % 7),
            format!(
                "{n}{}",
                &"k".repeat(295)[usize::try_from(n % 296).unwrap()..]
            ),
        )
    });
    let authors = (0..2_000).map(|n| (0, hex_of(3, n), String::new()));
    for (asked, reads) in [
        (addresses.collect::<Vec<_>>(), 3..=4),
        (authors.collect(), 2..=2),
    ] {
        let events: Vec<Ev> = (0..)
            .zip(&asked)
            .map(|(n, (kind, author, d))| {
                let mut e = Ev::new(&hex_of(1, n), author, *kind, day + n);
                e.tags = vec![vec!["d".to_owned(), d.clone()]];
                e
            })
            .collect();
        let rec = Rec {
            events: events.clone(),
            ..Rec::default()
        };
        rec.write(&db).await;
        let of: Vec<Coordinate> = asked
            .iter()
            .map(|(kind, author, d)| Coordinate {
                kind: Kind(*kind),
                pubkey: key(author),
                d: d.clone(),
            })
            .collect();
        let store = db.store_as(&db.reader().await).await;
        let (mut rest, mut got, mut n) = (of.as_slice(), Vec::new(), 0);
        while !rest.is_empty() {
            let part;
            (part, rest) = rest.split_at(lookup::at_once(rest));
            let door = lookup::Door::from(&store);
            let (current, _) = door.current(fixture::INS - 1, part).await.unwrap();
            got.extend(current.into_iter().map(|v| v.map(|v| hex::encode(v.id.0))));
            n += 1;
        }
        let want: Vec<_> = events.into_iter().map(|e| Some(e.id)).collect();
        assert_eq!(got, want);
        assert!(reads.contains(&n), "{n}");
    }
    let short: Vec<Coordinate> = (0..500)
        .map(|n| Coordinate {
            kind: Kind(30_023),
            pubkey: key(&hex_of(2, n)),
            d: format!("article-{n}"),
        })
        .collect();
    assert_eq!(lookup::at_once(&short), 500);
}
