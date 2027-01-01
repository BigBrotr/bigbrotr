//! The addresses that wait for a first answer, in PostgreSQL, and who lists which address, in ClickHouse.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::named::NamedIn;
use bigbrotr_core::same_relay::{Compared, Seen};
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::named_url::{self, New, Waits};
use bigbrotr_store::pg::rows::relay_compared::Beside;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use tokio_postgres::{Client, NoTls};

/// 2026-12-09 00:00:00 UTC, and `s` seconds.
fn at(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_796_774_400 + s)
}

fn url(text: &str) -> RelayUrl {
    canonical(text).unwrap()
}

fn new(text: &str, named_in: NamedIn) -> New {
    New {
        url: url(text),
        named_in,
        named_by: None,
    }
}

fn until(since: u64, next: u64, reason: &str) -> Waits<'_> {
    Waits {
        since: at(since),
        next_at: at(next),
        reason,
    }
}

async fn due(c: &Coordination, s: u64) -> Vec<String> {
    let mut due = next(c, s, &HashMap::new(), 100).await;
    due.sort();
    due
}

async fn next(c: &Coordination, s: u64, had: &HashMap<String, i64>, most: u32) -> Vec<String> {
    let due = c.names_next(at(s), &[Network::Clearnet], had, most);
    let due = due.await.unwrap();
    due.iter().map(|d| d.url.as_str().to_owned()).collect()
}

// Property: a door gives one of its addresses, a door that is shut holds all of them and no other, one address holds itself alone, and an answer makes a
// relay of one and leaves the others. Source of truth: the hours that the test gives.
#[tokio::test]
async fn a_door_holds_its_addresses_and_an_answer_makes_a_relay() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut pg = connect(&db).await;
    let (a, b, other) = (
        "wss://one.example/a",
        "wss://one.example/b",
        "wss://two.example",
    );
    let names = [a, b, other].map(|u| new(u, NamedIn::Tag));
    assert_eq!(named_url::add(&mut pg, &names, at(0)).await.unwrap(), 3);
    let again = [new(a, NamedIn::Person)];
    assert_eq!(named_url::add(&mut pg, &again, at(5)).await.unwrap(), 0);
    let [a, b, other] = [a, b, other].map(url);
    let text = |urls: &[&RelayUrl]| -> Vec<String> {
        urls.iter().map(|u| u.as_str().to_owned()).collect()
    };
    assert_eq!(due(&c, 0).await, text(&[&a, &other]));

    c.door_shut(&a, until(10, 3_610, "port-closed"))
        .await
        .unwrap();
    assert_eq!(due(&c, 3_609).await, text(&[&other]));
    assert_eq!(due(&c, 3_610).await, text(&[&a, &other]));

    c.name_waits(&a, until(3_610, 7_210, "no-answer"))
        .await
        .unwrap();
    assert_eq!(due(&c, 3_611).await, text(&[&b, &other]));

    c.name_answered(&b, at(3_620)).await.unwrap();
    assert_eq!(due(&c, 9_000).await, text(&[&a, &other]));
    let is_relay = |u: &RelayUrl| {
        format!(
            "SELECT count(*) FROM relay_url WHERE url = '{}'",
            u.as_str()
        )
    };
    let relays = async |u: &RelayUrl| -> i64 {
        db.postgres()
            .query_one(&is_relay(u), &[])
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!((relays(&a).await, relays(&b).await), (0, 1));
    let found = "SELECT discovered_source FROM relay_url WHERE url = $1";
    let found = db.postgres().query_one(found, &[&b.as_str()]).await;
    assert_eq!(found.unwrap().get::<_, &str>(0), NamedIn::Tag.word());
    // A person excluded it while it waited.
    c.relay_block(&other, &Wall).await.unwrap();
    assert_eq!(due(&c, 9_000).await, text(&[&a]));
    // A relay is no name any more.
    let named = [new(b.as_str(), NamedIn::Tag)];
    assert_eq!(named_url::add(&mut pg, &named, at(9_000)).await.unwrap(), 0);
}

async fn connect(db: &TempDb) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// `names` addresses of one domain, each with a host of its own, named before all others.
async fn flood(pg: &Client, names: i32) {
    let sql = "INSERT INTO named_url (url, host, port, domain, network, named_at, named_in, next_at) \
         SELECT 'wss://h' || i || '.flood.example', 'h' || i || '.flood.example', 443, 'flood.example', 'clearnet', \
           $2::timestamptz + i * interval '1 ms', 'tag', $2 FROM generate_series(1, $1) i";
    pg.execute(sql, &[&names, &at(0)]).await.unwrap();
}

async fn count(pg: &Client, which: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM named_url WHERE {which}");
    pg.query_one(&sql, &[]).await.unwrap().get(0)
}

const OTHERS: [&str; 4] = [
    "wss://relay.a.example",
    "wss://relay.b.example",
    "wss://relay.c.example",
    "wss://relay.d.example",
];

// Property: a domain with more names than the table has room for, all of them named first, takes one place in each turn: a read
// gives no more than it is asked for, the other domains are in it, and they come first once the domain had looks. A new
// name makes the room that it needs, and only the domain that has most of them pays. Source of truth: the names of the test.
#[tokio::test]
async fn a_domain_with_many_names_takes_no_turn_and_no_room_of_others() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut pg = connect(&db).await;
    flood(&pg, 100_000).await;
    let others = OTHERS.map(|u| new(u, NamedIn::Tag));
    named_url::add(&mut pg, &others, at(1_000)).await.unwrap();

    let nobody = HashMap::new();
    let first = next(&c, 1_000, &nobody, 50).await;
    assert_eq!(first.len(), 50, "no more than the read asked for");
    assert_eq!(
        first[..6],
        [
            &["wss://h1.flood.example"],
            &OTHERS[..],
            &["wss://h2.flood.example"]
        ]
        .concat()
    );
    let had = HashMap::from([("flood.example".to_owned(), 7)]);
    assert_eq!(next(&c, 1_000, &had, 4).await, OTHERS);

    // The most trusted one of the domain is its first, and a new order takes the old one away.
    let trusted = |url: &str| [(url.to_owned(), 0.5)];
    for url in ["wss://h70000.flood.example", "wss://h90000.flood.example"] {
        c.names_trust(&trusted(url)).await.unwrap();
        assert_eq!(next(&c, 1_000, &nobody, 1).await, [url]);
    }
    assert_eq!(count(&pg, "trust > 0").await, 1);

    let room = i64::from(named_url::ROOM);
    let more = "INSERT INTO named_url (url, host, port, domain, network, named_at, named_in, next_at) \
         SELECT url || '/' || i, host, port, domain, network, named_at + interval '1 h', 'tag', next_at \
         FROM named_url, generate_series(1, 2) i WHERE domain = 'flood.example'";
    pg.execute(more, &[]).await.unwrap();
    assert!(count(&pg, "true").await > room);
    let new = [new("wss://relay.e.example", NamedIn::Tag)];
    assert_eq!(named_url::add(&mut pg, &new, at(2_000)).await.unwrap(), 1);
    assert_eq!(count(&pg, "true").await, room - room / 10);
    assert_eq!(count(&pg, "domain <> 'flood.example'").await, 5);
    // The first ones named are left of the domain.
    assert_eq!(
        count(&pg, "url ~ '^wss://h[0-9]+.flood.example$'").await,
        100_000
    );
}

// Property: of domains with one name each, those leave first that nobody trusts and that gave no answer, then the last ones
// named; what a person gave stays, and a door with no address goes. Source of truth: the rows of the test.
#[tokio::test]
async fn who_leaves_a_full_table() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut pg = connect(&db).await;
    let of = |name: &str| format!("wss://{name}.example");
    let names = [
        ("person", NamedIn::Person),
        ("trusted", NamedIn::Tag),
        ("first", NamedIn::Tag),
        ("second", NamedIn::Tag),
        ("third", NamedIn::Tag),
        ("shut", NamedIn::Tag),
        ("silent", NamedIn::Tag),
    ];
    for (s, (name, named_in)) in (0..).zip(names) {
        // The silent and the shut one were named before all others.
        let s = if s > 4 { 0 } else { s + 10 };
        let name = [new(&of(name), named_in)];
        named_url::add(&mut pg, &name, at(s)).await.unwrap();
    }
    c.names_trust(&[(of("trusted"), 0.1)]).await.unwrap();
    let (shut, silent) = (url(&of("shut")), url(&of("silent")));
    c.door_shut(&shut, until(20, 30, "port-closed"))
        .await
        .unwrap();
    c.name_waits(&silent, until(20, 30, "no-answer"))
        .await
        .unwrap();
    let left = async |pg: &Client| -> BTreeSet<String> {
        let rows = pg.query("SELECT url FROM named_url", &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let some = |names: &[&str]| -> BTreeSet<String> { names.iter().map(|n| of(n)).collect() };

    named_url::make_room(&mut pg, 7).await.unwrap();
    assert_eq!(left(&pg).await.len(), 7, "there is room");
    for (most, want) in [
        (5, &["person", "trusted", "first", "second", "third"][..]),
        (3, &["person", "trusted", "first"]),
        (0, &["person"]),
    ] {
        named_url::make_room(&mut pg, most).await.unwrap();
        assert_eq!(left(&pg).await, some(want), "{most}");
    }
    let doors = pg.query_one("SELECT count(*) FROM door", &[]).await;
    assert_eq!(doors.unwrap().get::<_, i64>(0), 0);
}

// Property: with a ranking a thousand pubkeys that nobody knows weigh nothing, and without one each pubkey weighs the same.
// Source of truth: the lists and the scores of the test.
#[tokio::test]
async fn pubkeys_that_nobody_knows_add_no_trust() {
    let db = TempDb::new().await;
    let lists = "INSERT INTO write_relay_span (pubkey, url, marker, valid_from, list, valid_to, insert_day) ";
    let now = u64::MAX;
    for sql in [
        // 1,000 pubkeys invented for one address, one known pubkey that lists another with both markers, and an old list.
        format!(
            "{lists} SELECT toFixedString(concat('bot', toString(number)), 32), 'wss://bot.example', '', 1, '', {now}, 1 FROM numbers(1000)"
        ),
        format!(
            "{lists} SELECT unhex(repeat('01', 32)), 'wss://good.example', arrayJoin(['read', 'write']), 1, '', {now}, 1"
        ),
        format!("{lists} SELECT unhex(repeat('01', 32)), 'wss://old.example', '', 0, '', 1, 1"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let trust = db.store().relay_trust().await.unwrap();
    let of = |url: &str, trust: f64| (format!("wss://{url}.example"), trust);
    assert_eq!(trust, [of("bot", 1000.0), of("good", 1.0)]);

    let ranked = |n: u8, score| Ranked {
        pubkey: [n; 32],
        score,
        rank: 50,
    };
    let keys = vec![ranked(1, 0.75), ranked(2, 0.25)];
    Ranking::of(1, keys, Vec::new()).write(&db).await;
    assert_eq!(db.store().relay_trust().await.unwrap(), [of("good", 0.75)]);
}

// Property: of each host and port one address counts before any comparison, the root, else the one with TLS, else the one
// known first; one that counts already stays. The others wait for their own look and for that at the first one. Source of
// truth: the table.
#[tokio::test]
async fn one_address_of_each_host_counts_at_once() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let pg = connect(&db).await;
    let of = [
        ("wss://root.example/a", None, false),
        ("ws://root.example", None, false),
        ("wss://root.example", None, true),
        ("wss://root.example:4848/b", None, true),
        ("wss://paths.example/b", None, true),
        ("wss://paths.example/a", None, false),
        ("wss://known.example/a", Some("relay"), true),
        ("wss://known.example", None, false),
        ("wss://alone.example/a", None, true),
    ];
    for (url, counts_as, _) in of {
        let host = url.split(['/', ':']).nth(3).unwrap();
        let sql = "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') \
                     ON CONFLICT (name) DO UPDATE SET network = EXCLUDED.network RETURNING id) \
                   INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, \
                                          discovered_source, counts_as) \
                   SELECT $2, 1, id, 'clearnet', 'active', now(), now(), 'event', $3 FROM h";
        pg.execute(sql, &[&host, &url, &counts_as]).await.unwrap();
    }
    let counted = async || -> HashMap<String, bool> {
        let sql = "SELECT url, counts_as IS NOT NULL FROM relay_url WHERE id >= 0";
        let rows = pg.query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let all = c.addresses_to_compare().await.unwrap();
    let want = of.map(|(url, _, is_counted)| (url.to_owned(), is_counted));
    assert_eq!(counted().await, HashMap::from(want));

    let same = Compared::after(None, Some(Seen::Same), 0);
    for (url, is_counted) in [
        ("wss://root.example/a", false),
        ("wss://root.example", true),
    ] {
        let of = all.iter().find(|a| a.url.as_str() == url).unwrap();
        let rows = [(Beside::AnyPath, same, String::new())];
        c.compared(of, &rows, at(0)).await.unwrap();
        assert_eq!(counted().await["wss://root.example/a"], is_counted);
    }
}
