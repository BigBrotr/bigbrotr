//! The relay equals HTTP (docs/spec/api.md#relay-equals-http): 1,000 filters over every read path that a NIP-01 filter
//! can take, on a record with each case that the relay leaves out by rule. The file of the filters is a fixed input.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::LazyLock;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Digest, Kind, Level, Sha256};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::testkit::TempDb;
use futures_util::future::{join, join_all};
use serde_json::{Value, json};

use super::{Client, common, serve};
use crate::record::fixture::quote;
use crate::record::{ALL, INS, T0, database, rebuild, run};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/filters-1000.jsonl");
const EVENTS: usize = 2_000;
/// The clients at once.
const CLIENTS: usize = 8;
/// The kind that this installation keeps without its content.
const LEAN: u16 = 30_315;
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
/// versions, a kind that is kept `lean`, direct messages and data of applications, and three whose author, or whose own tag, asks for their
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
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
                rows.join(", ")
            ),
        )
        .await;
    }
    let deletion = |(n, e): (usize, &Ev)| {
        let tags = format!("[['e', '{}']]", e.id);
        (format!("request {n}"), 5, e.pubkey.clone(), tags)
    };
    let of_all = "[['relay', 'ALL_RELAYS']]".to_owned();
    let vanish = vanished(&record).pubkey.clone();
    let requests = deleted(&record).into_iter().enumerate().map(deletion);
    for (name, kind, author, tags) in
        requests.chain([("request of all".to_owned(), 62, vanish, of_all)])
    {
        let id = hashed(&name);
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES \
                 ({kind}, unhex('{author}'), {T0}, unhex('{id}'), unhex(repeat('{id}', 2)), {tags}, '', 0, 'full', {INS})"
            ),
        )
        .await;
    }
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

fn filters() -> Vec<Value> {
    let text = std::fs::read_to_string(FILE).unwrap();
    let filters = text.lines().map(|line| serde_json::from_str(line).unwrap());
    filters.collect()
}

// Property (`conformance::filters_cover_read_paths`): the file holds 1,000 filters, at least 50 of each read path that a
// NIP-01 filter can take, each with a `limit` that the relay gives; and it is of the record of this module: each value and
// time that a filter names is one of the record, but for one id that nobody has. Source of truth: `record`,
// docs/spec/api.md#read-paths and #relay-equals-http.
#[test]
fn filters_cover_read_paths() {
    let record = record();
    let ids: BTreeSet<&str> = record.iter().map(|e| e.id.as_str()).collect();
    let authors: BTreeSet<&str> = record.iter().map(|e| e.pubkey.as_str()).collect();
    let pages: BTreeSet<&str> = record.iter().map(Ev::d).collect();
    let words = BTreeSet::from(WORDS);
    let filters = filters();
    let mut paths: BTreeMap<&str, usize> = BTreeMap::new();
    for filter in &filters {
        *paths.entry(path(filter)).or_default() += 1;
        let limit = filter.get("limit");
        assert!(limit.is_none_or(|n| n.as_u64().unwrap() <= 500), "{filter}");
        for (name, known) in [
            ("ids", &ids),
            ("#e", &ids),
            ("authors", &authors),
            ("#p", &authors),
            ("#d", &pages),
            ("#t", &words),
        ] {
            let values = filter.get(name).and_then(Value::as_array);
            let values = values.into_iter().flatten().map(|v| v.as_str().unwrap());
            let strangers = values.filter(|value| !known.contains(value)).count();
            assert!(strangers <= usize::from(name == "ids"), "{name}: {filter}");
        }
        let since = filter.get("since").map(|at| at.as_u64().unwrap());
        assert!(
            since.is_none_or(|since| record.iter().any(|e| e.at == since)),
            "{filter}"
        );
    }
    assert_eq!(filters.len(), 1_000);
    let named: Vec<&str> = paths.keys().copied().collect();
    let tested = [
        "addresses",
        "authors",
        "authors and kinds",
        "ids",
        "kinds and time",
        "tag",
        "time",
    ];
    assert_eq!(named, tested, "each has its test in `relay_equals_http`");
    assert!(paths.values().all(|n| *n >= 50), "{paths:?}");
}

/// What one filter gave: the events that both have, and the ids that HTTP lists and the relay leaves out, by the reason.
#[derive(Default)]
struct Seen {
    events: usize,
    left_out: BTreeMap<&'static str, usize>,
}

/// The events of the record that a newer version has replaced: of two of one second the one with the lower id stays.
fn replaced(record: &[Ev]) -> BTreeSet<String> {
    let place = |e: &Ev| (e.at, Reverse(e.id.clone()));
    let is_old = |e: &&Ev| {
        let of = e.address();
        of.is_some()
            && record
                .iter()
                .any(|other| other.address() == of && place(other) > place(e))
    };
    record.iter().filter(is_old).map(|e| e.id.clone()).collect()
}

/// Why the relay does not serve an event of HTTP; `None`: it does.
fn reason(event: &Value, replaced: &BTreeSet<String>) -> Option<&'static str> {
    if event["content"].is_null() {
        Some("level")
    } else if replaced.contains(event["id"].as_str().unwrap()) {
        Some("version")
    } else {
        None
    }
}

/// The items of HTTP for `filter` that a relay serves, up to `limit`.
async fn of_http(addr: SocketAddr, filter: &Value, limit: usize, seen: &mut Seen) -> Vec<Value> {
    static REPLACED: LazyLock<BTreeSet<String>> = LazyLock::new(|| replaced(&record()));
    let mut body = filter.clone();
    if limit == 0 {
        body["limit"] = json!(1);
    }
    let token = format!("authorization: Bearer {}", common::OPS);
    let (mut events, mut target) = (Vec::new(), "/v1/events".to_owned());
    loop {
        let headers = [token.as_str(), "content-type: application/json"];
        let answer = common::send(addr, "POST", &target, &headers, &body.to_string()).await;
        let text = String::from_utf8(answer.body).unwrap();
        assert_eq!(answer.status, 200, "{filter}: {text}");
        let page: Value = serde_json::from_str(&text).unwrap();
        for row in page["events"]["rows"].as_array().unwrap() {
            let event = &row["event"];
            if events.len() == limit {
                return events;
            }
            match reason(event, &REPLACED) {
                Some(reason) => *seen.left_out.entry(reason).or_default() += 1,
                None => events.push(event.clone()),
            }
        }
        match page["events"]["next"].as_str() {
            Some(next) if events.len() < limit => {
                target = format!("/v1/events?after={next}");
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

/// The app over `db`, a private installation that keeps `LEAN` without its content.
async fn served(db: &TempDb) -> SocketAddr {
    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(LEAN)), Level::Lean)], Level::Full);
    let store = db.store_as(&db.reader().await).await;
    let core = common::query_storing(db, store, kinds.unwrap()).await;
    let app = common::private(db, core).await;
    serve(app, &[Surface::Api, Surface::Relay]).await
}

async fn client(addr: SocketAddr) -> Client {
    let token = format!("Bearer {}", common::OPS);
    let headers = [("authorization", token.as_str())];
    Client::with(addr, &headers).await.unwrap()
}

/// Compares the filters of the read path `of`: of `parts` equal parts of them, in the order of the file, the one of the
/// number `part`. Of the items of HTTP the relay leaves some out for each of `reasons` and for no other one.
async fn equal(of: &str, (part, parts): (usize, usize), reasons: &[&str]) {
    let filters: Vec<Value> = filters().into_iter().filter(|f| path(f) == of).collect();
    let filters = filters.chunks(filters.len().div_ceil(parts)).nth(part);
    let filters = filters.unwrap();
    let db = world().await;
    let addr = served(&db).await;
    let clients = (0..CLIENTS).map(|n| async move {
        let mut client = client(addr).await;
        let mut all = Seen::default();
        for filter in filters.iter().skip(n).step_by(CLIENTS) {
            let seen = compared(&mut client, addr, filter).await;
            all.events += seen.events;
            for (reason, n) in seen.left_out {
                *all.left_out.entry(reason).or_default() += n;
            }
        }
        all
    });
    let mut left_out: BTreeMap<&str, usize> = BTreeMap::new();
    let mut events = 0;
    for seen in join_all(clients).await {
        events += seen.events;
        for (reason, n) in seen.left_out {
            *left_out.entry(reason).or_default() += n;
        }
    }
    let met: Vec<&str> = left_out.keys().copied().collect();
    assert_eq!(met, reasons, "{left_out:?}");
    assert!(events > 2 * filters.len(), "{events} events");
}

/// `conformance::relay_equals_http`. Property of its tests, one or two for each read path: for each filter of the file the
/// events of the relay before `EOSE` are the items of HTTP that it serves, field by field and in the same order, up to the
/// `limit`; an item that it leaves out is not stored whole or has a newer version; a deleted, a
/// vanished and an expired event is in the answers of both. Source of truth: `POST /v1/events`,
/// docs/spec/api.md#relay-equals-http.
mod relay_equals_http {
    use super::*;

    const ALL: [&str; 2] = ["level", "version"];

    #[tokio::test(flavor = "multi_thread")]
    async fn of_addresses_one() {
        equal("addresses", (0, 2), &["level", "version"]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_addresses_two() {
        equal("addresses", (1, 2), &["level", "version"]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_authors_one() {
        equal("authors", (0, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_authors_two() {
        equal("authors", (1, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_authors_and_kinds_one() {
        equal("authors and kinds", (0, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_authors_and_kinds_two() {
        equal("authors and kinds", (1, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_ids() {
        equal("ids", (0, 1), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_kinds_and_time() {
        equal("kinds and time", (0, 1), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_tags_one() {
        equal("tag", (0, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_tags_two() {
        equal("tag", (1, 2), &ALL).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_time() {
        equal("time", (0, 1), &ALL).await;
    }

    /// The confounding cases, by their own marks.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_marked_events() {
        let db = world().await;
        let addr = served(&db).await;
        let record = record();
        let [whole, lowered] = deleted(&record)[..] else {
            panic!("two deleted notes")
        };
        let expired = record.iter().find(|e| {
            let is_expired = e.tags.iter().any(|tag| tag[0] == "expiration");
            is_expired && e.address().is_none() && e.level == "full"
        });
        let mut client = client(addr).await;
        for (mark, e, is_asked_to_go, is_served) in [
            ("deleted", whole, true, true),
            ("deleted and lowered", lowered, true, false),
            ("expired", expired.unwrap(), false, true),
            ("vanished", vanished(&record), true, true),
        ] {
            let answer = common::asked(addr, &format!("/v1/event/{}", e.id), common::OPS).await;
            let doc: Value = serde_json::from_slice(&answer.body).unwrap();
            assert_eq!(doc["event"]["id"], e.id, "{mark}: {doc}");
            let requests = doc["deletion_requests"].as_array();
            let has_requests = requests.is_some_and(|all| !all.is_empty());
            assert_eq!(has_requests, is_asked_to_go, "{mark}: {doc}");
            let (got, _) = client.req(&[json!({ "ids": [e.id] })]).await;
            assert_eq!(got.len(), usize::from(is_served), "{mark}");
        }
    }
}
