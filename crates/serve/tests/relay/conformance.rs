//! The relay equals HTTP (docs/spec/api.md#relay-equals-http): 1,000 filters over every read path that a NIP-01 filter
//! can take, on a record with each case that the relay leaves out by rule.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::net::SocketAddr;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Digest, Kind, Level, Sha256};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::testkit::TempDb;
use futures_util::future::{join, join_all};
use serde_json::{Value, json};

use super::{Client, common, serve};
use crate::record::fixture::quote;
use crate::record::{ALL, INS, T0, database, done, rebuild, run};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/filters-1000.jsonl");
const EVENTS: usize = 2_000;
/// The clients at once.
const CLIENTS: usize = 8;
/// The kind that this installation keeps without its content.
const LEAN: u16 = 30_315;
const RESTRICTED: [u16; 4] = [4, 78, 1_059, 30_078];
const WORDS: [&str; 6] = [
    "nostr",
    "bitcoin",
    "art",
    "photography",
    "introductions",
    "zap",
];
/// The seeds of docs/spec/nip85.md#kind-0: keys that the record of an installation has too, so that the same filters find
/// events there.
const KNOWN: [&str; 10] = [
    "02d9f5676fffc339ffe94dfab38bebe21ce117c6f1509d9922a82d454f420da2",
    "3743244390be53473a7e3b3b8d04dce83f6c9514b81a997fb3b123c072ef9f78",
    "7d2473f4eb255262f97f8bc5cb431997503f2ed3d0b133b1b5e45229fa3b00ff",
    "99894d7779521334cb49913e23381e196a1bb10e5be3eded8e1e9e0803fd866d",
    "aa55a479ad6934d0fd78f3dbd88515cd1ca0d7a110812e711380d59df7598935",
    "c6f7077f1699d50cf92a9652bfebffac05fc6842b9ee391089d959b8ad5d48fd",
    "d77db3ea22bd8416d3221584f38fe32bdf9eaf3d0d1aeeec93840906b357bdc1",
    "dd49ba31ece4327b6b66f052a4fdcf193a2f78b8ea70a6de9d2ff9f1b5cf2771",
    "ddf03aca85ade039e6742d5bef3df352df199d0d31e22b9858e7eda85cb3bbbe",
    "dfcf6ae4111c1bb29d8cd96df8793aeded34f78764b5089da32e0f3edf7a9e2f",
];

/// Numbers that are the same in each run (SplitMix64).
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap()).unwrap()
    }

    fn one<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }

    /// Between 1 and `most` of them, each once.
    fn some<T: Clone + PartialEq>(&mut self, of: &[T], most: usize) -> Vec<T> {
        let mut some = Vec::new();
        for _ in 0..=self.below(most) {
            let one = self.one(of);
            if !some.contains(one) {
                some.push(one.clone());
            }
        }
        some
    }
}

struct Ev {
    id: String,
    pubkey: String,
    kind: u16,
    at: u64,
    level: &'static str,
    tags: Vec<[String; 2]>,
    content: String,
}

impl Ev {
    fn d(&self) -> &str {
        let d = self.tags.iter().find(|tag| tag[0] == "d");
        d.map_or("", |tag| &tag[1])
    }

    /// The address of a kind with versions (NIP-01).
    fn address(&self) -> Option<(u16, &str, &str)> {
        match self.kind {
            0 | 3 | 10_000..=19_999 => Some((self.kind, &self.pubkey, "")),
            30_000..=39_999 => Some((self.kind, &self.pubkey, self.d())),
            _ => None,
        }
    }
}

fn hashed(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// The record: `EVENTS` events of 40 authors and 90 days, a tenth of them in one second with another, with replaced
/// versions, a kind that is kept `lean`, the restricted kinds, and three whose author, or whose own tag, asks for their
/// end: two are stored whole and one was lowered to `lean`.
fn record() -> Vec<Ev> {
    const KINDS: [u16; 20] = [
        1, 1, 1, 1, 1, 1, 1, 7, 7, 7, 7, 0, 3, 30_023, 30_023, 9_735, 1_984, LEAN, 4, 30_078,
    ];
    let mut dice = Dice(865);
    let mut authors: Vec<String> = KNOWN.iter().map(|key| (*key).to_owned()).collect();
    authors.extend((0..30).map(|n| hashed(&format!("author {n}"))));
    let mut events: Vec<Ev> = Vec::new();
    for n in 0..EVENTS {
        let kind = match n % 50 {
            49 => 1_059,
            _ => *dice.one(&KINDS),
        };
        let at = match events.last() {
            Some(last) if n % 10 == 0 => last.at,
            _ => T0 - dice.next() % (90 * 86_400),
        };
        let tag = |name: &str, value: &str| [name.to_owned(), value.to_owned()];
        let mut tags = Vec::new();
        if kind >= 30_000 {
            tags.push(tag("d", &format!("page-{}", dice.below(4))));
        }
        if n % 2 == 0 {
            tags.push(tag("p", dice.one(&authors)));
        }
        if n % 3 == 0 && n > 0 {
            tags.push(tag("e", &dice.one(&events).id));
        }
        for word in dice.some(&WORDS, 2) {
            tags.push(tag("t", word));
        }
        if n % 97 == 0 {
            tags.push(tag("expiration", "1700000000"));
        }
        events.push(Ev {
            id: hashed(&format!("event {n}")),
            pubkey: authors[dice.below(40).min(dice.below(40))].clone(),
            kind,
            at,
            level: if kind == LEAN { "lean" } else { "full" },
            tags,
            content: format!("text {n} é \"/\\"),
        });
    }
    let lowered = events.iter_mut().filter(|e| e.kind == 1).nth(1).unwrap();
    lowered.level = "lean";
    events
}

/// The first two notes, for which their author asks a deletion: the second one is stored `lean`.
fn deleted(record: &[Ev]) -> Vec<&Ev> {
    record.iter().filter(|e| e.kind == 1).take(2).collect()
}

/// An event of the author who asks every relay to vanish.
fn vanished(record: &[Ev]) -> &Ev {
    record.iter().find(|e| e.kind == 7).unwrap()
}

async fn world() -> TempDb {
    let db = database().await;
    let record = record();
    for part in record.chunks(500) {
        let rows = part.iter().map(|e| {
            let tags = e.tags.iter().map(|[name, value]| {
                let value = quote(value);
                format!("['{name}', {value}]")
            });
            let tags: Vec<String> = tags.collect();
            let content = if e.level == "full" { &e.content } else { "" };
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('{}', 2)), [{}], {}, {}, '{}', {INS})",
                e.kind,
                e.pubkey,
                e.at,
                e.id,
                e.id,
                tags.join(", "),
                quote(content),
                e.content.len(),
                e.level
            )
        });
        let rows: Vec<String> = rows.collect();
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
                rows.join(", ")
            ),
        )
        .await;
    }
    let mut winners: BTreeMap<_, &Ev> = BTreeMap::new();
    for e in &record {
        if let Some(address) = e.address() {
            let best = winners.entry(address).or_insert(e);
            if (e.at, Reverse(&e.id)) > (best.at, Reverse(&best.id)) {
                *best = e;
            }
        }
    }
    let rows = winners.iter().map(|((kind, pubkey, d), e)| {
        format!(
            "({kind}, unhex('{pubkey}'), '{d}', ({}, bitNot(toFixedString(unhex('{}'), 32))), 2)",
            e.at, e.id
        )
    });
    let rows: Vec<String> = rows.collect();
    run(
        &db,
        &format!("INSERT INTO current VALUES {}", rows.join(", ")),
    )
    .await;
    let requests = deleted(&record)
        .into_iter()
        .map(|e| ("e", &e.id, &e.pubkey));
    let vanished = &vanished(&record).pubkey;
    for (tk, target, author) in requests.chain([("v", vanished, vanished)]) {
        let row = format!("'{tk}', unhex('{target}'), unhex('{author}'), '', 1900000000");
        let asked = "INSERT INTO deletion (tk, target, author, scope, del_ca)";
        run(&db, &format!("{asked} SELECT {row}")).await;
    }
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    db
}

/// The read path of a filter by its fields (docs/spec/api.md#read-paths).
fn path(filter: &Value) -> &'static str {
    let has = |name: &str| filter.get(name).is_some();
    let is_tagged = |name: &str| has(&format!("#{name}"));
    if has("ids") {
        "ids"
    } else if has("authors") && has("kinds") && is_tagged("d") {
        "addresses"
    } else if ["e", "p", "t"].into_iter().any(is_tagged) {
        "tag"
    } else if has("authors") {
        if has("kinds") {
            "authors and kinds"
        } else {
            "authors"
        }
    } else if has("kinds") {
        "kinds and time"
    } else {
        "time"
    }
}

/// How many filters of each path there are.
const PATHS: [(&str, usize); 7] = [
    ("addresses", 120),
    ("authors", 140),
    ("authors and kinds", 200),
    ("ids", 140),
    ("kinds and time", 140),
    ("tag", 200),
    ("time", 60),
];

/// The 1,000 filters, drawn from the values of `record`.
fn drawn(record: &[Ev]) -> String {
    const HOUR: usize = 3_600;
    let mut dice = Dice(1_000);
    let ids: Vec<&str> = record.iter().map(|e| e.id.as_str()).collect();
    let authors: Vec<&str> = record.iter().map(|e| e.pubkey.as_str()).collect();
    let addressed: Vec<&Ev> = record
        .iter()
        .filter(|e| e.kind == 30_023 || e.kind == LEAN)
        .collect();
    let mut lines = String::new();
    for (path, n) in PATHS {
        for i in 0..n {
            // of some filters every kind is restricted, or kept without content
            let kinds = match i % 20 {
                7 => vec![*dice.one(&RESTRICTED)],
                13 => vec![LEAN],
                _ => dice.some(&[1, 7, 0, 3, 30_023, 9_735, 1_984, LEAN], 3),
            };
            let mut filter = match path {
                "ids" => {
                    let mut ids = dice.some(&ids, 30);
                    let nobodys = hashed(&format!("no event {i}"));
                    if i % 5 == 0 {
                        ids.push(&nobodys);
                    }
                    json!({ "ids": ids })
                }
                "addresses" => {
                    let e = dice.one(&addressed);
                    let mut authors = dice.some(&authors, 2);
                    authors.push(&e.pubkey);
                    authors.dedup();
                    json!({ "authors": authors, "kinds": [e.kind, 30_023], "#d": [e.d(), "page-0"] })
                }
                "authors and kinds" => json!({ "authors": dice.some(&authors, 4), "kinds": kinds }),
                "authors" => json!({ "authors": dice.some(&authors, 4) }),
                "tag" => {
                    let mut filter = match i % 4 {
                        0 => json!({ "#e": dice.some(&ids, 40) }),
                        1 => json!({ "#p": dice.some(&authors, 3) }),
                        2 => json!({ "#t": dice.some(&WORDS, 2) }),
                        _ => json!({ "#t": [dice.one(&WORDS)], "#p": dice.some(&authors, 20) }),
                    };
                    if i % 3 == 0 {
                        filter["kinds"] = json!(kinds);
                    }
                    filter
                }
                "kinds and time" => json!({ "kinds": kinds }),
                _ => json!({}),
            };
            let is_timed = path == "time" || path == "kinds and time" || i % 4 == 0;
            if is_timed && path != "ids" {
                let from = dice.one(record).at;
                let hours = 1 + dice.below(if path == "time" { 24 } else { 24 * 30 });
                let to = from + u64::try_from(hours * HOUR).unwrap();
                filter["since"] = json!(from);
                // some have no end
                if i % 7 != 0 {
                    filter["until"] = json!(to);
                }
            }
            match i % 10 {
                0 => {}
                1 => filter["limit"] = json!(500),
                2 if i % 20 == 2 => filter["limit"] = json!(0),
                _ => filter["limit"] = json!(1 + dice.below(60)),
            }
            lines.push_str(&filter.to_string());
            lines.push('\n');
        }
    }
    lines
}

// Property (`conformance::filters_cover_read_paths`): the file holds 1,000 filters, at least 50 of each read path that a
// NIP-01 filter can take, and it is the one that `drawn` makes of the record of this module; with
// `BIGBROTR_FILTERS=write` the test writes it first. Source of truth:
// docs/spec/api.md#read-paths and #relay-equals-http.
#[test]
fn filters_cover_read_paths() {
    let drawn = drawn(&record());
    match std::env::var("BIGBROTR_FILTERS").as_deref() {
        Err(_) => {}
        Ok("write") => std::fs::write(FILE, &drawn).unwrap(),
        Ok(other) => panic!("BIGBROTR_FILTERS={other}: its one value is `write`"),
    }
    let filters = std::fs::read_to_string(FILE).unwrap();
    assert!(
        drawn == filters,
        "the file is not what this module draws; BIGBROTR_FILTERS=write with this test writes it"
    );
    let mut paths: BTreeMap<&str, usize> = BTreeMap::new();
    for line in filters.lines() {
        let filter: Value = serde_json::from_str(line).unwrap();
        assert!(
            filter
                .get("limit")
                .is_none_or(|n| n.as_u64().unwrap() <= 500)
        );
        *paths.entry(path(&filter)).or_default() += 1;
    }
    assert_eq!(filters.lines().count(), 1_000);
    assert_eq!(paths, BTreeMap::from(PATHS));
    assert!(paths.values().all(|n| *n >= 50), "{paths:?}");
}

/// What one filter gave: the events that both have, and the ids that HTTP lists and the relay leaves out, by the reason.
#[derive(Default)]
struct Seen {
    events: usize,
    left_out: BTreeMap<&'static str, usize>,
}

/// Why the relay does not serve an item of HTTP; `None`: it does.
fn reason(item: &Value) -> Option<&'static str> {
    let kind = item["event"]["kind"].as_u64().unwrap();
    if RESTRICTED.map(u64::from).contains(&kind) {
        Some("restricted")
    } else if item["level"] != "full" {
        Some("level")
    } else if item["marks"]["replaced"] == true {
        Some("version")
    } else {
        None
    }
}

/// The items of HTTP for `filter` that a relay serves, up to `limit`.
async fn of_http(addr: SocketAddr, filter: &Value, limit: usize, seen: &mut Seen) -> Vec<Value> {
    let mut body = filter.clone();
    // a list over HTTP ends near now, the relay has no end
    if body.get("until").is_none() {
        body["until"] = json!(u64::MAX);
    }
    if limit == 0 {
        body["limit"] = json!(1);
    }
    let token = format!("authorization: Bearer {}", common::OPS);
    let (mut events, mut target) = (Vec::new(), "/v1/events/query".to_owned());
    loop {
        let headers = [token.as_str(), "content-type: application/json"];
        let answer = common::send(addr, "POST", &target, &headers, &body.to_string()).await;
        let text = String::from_utf8(answer.body).unwrap();
        assert_eq!(answer.status, 200, "{filter}: {text}");
        let page: Value = serde_json::from_str(&text).unwrap();
        for item in page["items"].as_array().unwrap() {
            if events.len() == limit {
                return events;
            }
            match reason(item) {
                Some(reason) => *seen.left_out.entry(reason).or_default() += 1,
                None => events.push(item["event"].clone()),
            }
        }
        match page["next"].as_str() {
            Some(next) if events.len() < limit => {
                target = format!("/v1/events/query?cursor={next}");
            }
            _ => return events,
        }
    }
}

async fn compared(client: &mut Client, addr: SocketAddr, filter: &Value) -> Seen {
    let mut seen = Seen::default();
    let limit = filter.get("limit").map_or(100, |n| n.as_u64().unwrap());
    let limit = usize::try_from(limit).unwrap();
    let of_relay = async {
        client.ask("REQ", std::slice::from_ref(filter)).await;
        let mut got = Vec::new();
        loop {
            let mut message = client.next().await;
            if message[0] != "EVENT" {
                client.send(&json!(["CLOSE", "s"])).await;
                return (got, message);
            }
            got.push(message[2].take());
        }
    };
    let (want, (got, end)) = join(of_http(addr, filter, limit, &mut seen), of_relay).await;
    let kinds = filter.get("kinds").and_then(Value::as_array);
    let kinds: Vec<u64> = kinds
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    let refused = if kinds == [u64::from(LEAN)] {
        Some("unsupported:")
    } else if RESTRICTED
        .iter()
        .any(|kind| kinds.contains(&(*kind).into()))
    {
        Some("auth-required:")
    } else {
        None
    };
    match refused {
        Some(prefix) => {
            assert_eq!(end[0], "CLOSED", "{filter}");
            assert!(
                end[2].as_str().unwrap().starts_with(prefix),
                "{filter}: {end}"
            );
            assert_eq!((got.len(), want.len()), (0, 0), "{filter}");
        }
        None => {
            assert_eq!(end[0], "EOSE", "{filter}: {end}");
            assert!(
                got == want,
                "{filter}: {} and {} events",
                got.len(),
                want.len()
            );
        }
    }
    seen.events = got.len();
    seen
}

// Property (`conformance::relay_equals_http`): for each of the 1,000 filters the events of the relay before `EOSE` are the
// items of HTTP that it serves, field by field and in the same order, up to the `limit`; an item that it leaves out is not
// stored whole, has a newer version or is of a restricted kind, and each of these reasons is met; a deleted, a vanished and
// an expired event is in the answers of both. Source of truth: `POST /v1/events/query`, docs/spec/api.md#relay-equals-http.
#[tokio::test(flavor = "multi_thread")]
async fn relay_equals_http() {
    let db = world().await;
    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(LEAN)), Level::Lean)], Level::Full);
    let store = db.store_as(&db.reader().await).await;
    let core = common::query_storing(&db, store, kinds.unwrap()).await;
    let app = common::private(&db, core).await;
    let addr = serve(app, &[Surface::Api, Surface::Relay]).await;
    let token = format!("Bearer {}", common::OPS);
    let filters: Vec<Value> = std::fs::read_to_string(FILE)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let clients = (0..CLIENTS).map(|n| {
        let (filters, token) = (&filters, &token);
        async move {
            let headers = [("authorization", token.as_str())];
            let mut client = Client::with(addr, &headers).await.unwrap();
            let mut all = Seen::default();
            for filter in filters.iter().skip(n).step_by(CLIENTS) {
                let seen = compared(&mut client, addr, filter).await;
                all.events += seen.events;
                for (reason, n) in seen.left_out {
                    *all.left_out.entry(reason).or_default() += n;
                }
            }
            all
        }
    });
    let mut left_out: BTreeMap<&str, usize> = BTreeMap::new();
    let mut events = 0;
    for seen in join_all(clients).await {
        events += seen.events;
        for (reason, n) in seen.left_out {
            *left_out.entry(reason).or_default() += n;
        }
    }
    let reasons: Vec<&str> = left_out.keys().copied().collect();
    assert_eq!(reasons, ["level", "restricted", "version"], "{left_out:?}");
    assert!(events > 5_000, "{events}");

    // the confounding cases, by their own marks
    let record = record();
    let [whole, lowered] = deleted(&record)[..] else {
        panic!("two deleted notes")
    };
    let expired = record.iter().find(|e| {
        let is_expired = e.tags.iter().any(|tag| tag[0] == "expiration");
        is_expired && e.address().is_none() && !RESTRICTED.contains(&e.kind) && e.level == "full"
    });
    let headers = [("authorization", token.as_str())];
    let mut client = Client::with(addr, &headers).await.unwrap();
    for (mark, e, is_served) in [
        ("deletion_requested", whole, true),
        ("deletion_requested", lowered, false),
        ("expired", expired.unwrap(), true),
        ("vanish_requested", vanished(&record), true),
    ] {
        let answer = common::asked(addr, &format!("/v1/events/{}", e.id), common::OPS).await;
        let doc: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(doc["marks"][mark], true, "{mark}: {doc}");
        let (got, _) = client.req(&[json!({ "ids": [e.id] })]).await;
        assert_eq!(got.len(), usize::from(is_served), "{mark}");
    }
}
