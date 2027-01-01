//! Each read command and its HTTP request give one document (docs/spec/api.md#documents).

use std::fmt::Debug;
use std::time::SystemTime;

use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::Value;

use super::common::role::wait_until;
use super::record::{self, DAY, HOUR, MIN, R};
use super::{Folder, installed, ops, page, serving, status_of};

/// A document of the table, the command that prints it and the request that gives it.
pub(super) struct Pair {
    pub(super) schema: &'static str,
    pub(super) args: Vec<String>,
    pub(super) path: String,
    /// The value at a pointer of the document: the fixture is in the answer, so two empty ones are no proof.
    holds: (&'static str, Value),
}

const HOST: &str = "relay.example.com";
/// A seed is a point of the curve, which the keys of the record here are not.
const SEED: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";

pub(super) fn sha256(byte: &str) -> String {
    byte.repeat(32)
}

/// The row that collect writes at each tick, without which there is no status.
pub(super) async fn tick(db: &TempDb) {
    let row = Governor {
        at: SystemTime::now(),
        credit: 1 << 29,
        cap: 1 << 30,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "calm: credit up".to_owned(),
        stages: serde_json::json!({ "store": { "tables_bytes": 312_004_118_u64,
            "volume_bytes": 500_000_000_000_u64, "disk_free_min_bytes": 10_000_000_000_u64 } }),
    };
    governor::upsert(db.postgres(), &row).await.unwrap();
}

/// The `recorded` installation, with the tables of the last day that ended and a run of the ranking.
pub(super) async fn world(db: &TempDb) -> [String; 2] {
    let [event, author] = recorded(db).await;
    let day = record::now_ms() / DAY - 1;
    record::closed(db, u64::try_from(day).unwrap()).await;
    let kinds = format!(
        "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), {day} FROM events \
         GROUP BY pubkey, kind"
    );
    record::ch(db, &kinds).await;
    ranking(db, &author, u16::try_from(day).unwrap()).await;
    [event, author]
}

/// Three relays, one of them collected, with rounds, checks, a session and two versions of its NIP-11 document; and four
/// events, of which one is on two relays and one on none that is collected. Nothing is counted yet.
pub(super) async fn recorded(db: &TempDb) -> [String; 2] {
    let now = record::now_ms();
    let relays = [
        R::active(1, "wss://relay.example.com", 1, "up"),
        R::active(2, "wss://quiet.example.com", 2, "down"),
        R::active(3, "wss://third.example.com", 3, "up"),
    ];
    record::registry(db, &relays, now).await;
    tick(db).await;
    record::rounds(db, now - DAY, now).await;
    let rounds = [
        record::answered(1, 1, now - 5 * MIN),
        record::answered(1, 1, now - 2 * HOUR),
        record::refused_round(2, 2, now - 5 * MIN, 503),
        // it answers now and then: up, with a failed check
        [
            record::Chk::census("open", 3, 3, now - 2 * HOUR, "fail").reason("timeout"),
            record::Chk::census("read", 3, 3, now - 2 * HOUR, "skip").reason("dependency"),
        ],
        record::answered(3, 3, now - 5 * MIN),
    ];
    record::checks(db, &rounds.concat()).await;
    // the health and the reach of a relay are known while the census runs
    db.postgres()
        .batch_execute("INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')")
        .await
        .unwrap();
    record::status(db, 1, ("connected", now), None, None).await;
    let seconds = |ms: i64| u64::try_from(ms / 1000).unwrap();
    record::reading(
        db,
        1,
        (seconds(now - 9 * DAY), seconds(now)),
        now - MIN,
        None,
    )
    .await;
    for (byte, hours, body) in [("aa", 9, r#"{"name":"a"}"#), ("bb", 3, "<html>")] {
        let at = (now - hours * HOUR) / 1000;
        let doc = format!(
            "INSERT INTO docs (sha256, body, first_at) VALUES (unhex('{}'), {}, {at})",
            sha256(byte),
            record::quote(body)
        );
        record::ch(db, &doc).await;
        let check = format!(
            "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, doc) \
             VALUES ('nip11', 1, 1, {at}, 1, 1, 1, 'ok', unhex('{}'))",
            sha256(byte)
        );
        record::ch(db, &check).await;
    }
    let author = record::hex_of(2, 1);
    for (n, kind, relays) in [
        (1, 1, &[1, 2][..]),
        (2, 1, &[1]),
        (3, 7, &[1]),
        (4, 1, &[3]),
    ] {
        let at = now - i64::from(kind) * DAY - i64::try_from(n).unwrap() * HOUR;
        let e = record::Ev {
            id: record::hex_of(1, n),
            pubkey: author.clone(),
            kind,
            created_at: seconds(at),
            tags: vec![vec!["t".into(), "nostr".into()]],
            content: format!("\u{1b}[31m {n} \u{202e}"),
        };
        record::event(db, &e).await;
        for relay in relays {
            record::change(db, &e, *relay, at + 250).await;
        }
    }
    [record::hex_of(1, 1), author]
}

/// A run at the insert day `day` in which two keys follow `author`, one of them for a week, and one did before; and the
/// counts of the author.
pub(super) async fn ranking(db: &TempDb, author: &str, day: u16) {
    let author: [u8; 32] = hex::decode(author).unwrap().try_into().unwrap();
    let of = |pubkey, score, rank| Ranked {
        pubkey,
        score,
        rank,
    };
    let keys = vec![
        of([1; 32], 0.5, 100),
        of(author, 0.3, 40),
        of([2; 32], 0.2, 0),
    ];
    let edges = vec![([1; 32], author), ([2; 32], author), (author, [1; 32])];
    let run = Ranking {
        as_of: day,
        ..Ranking::of(41, keys, edges)
    };
    run.write(db).await;
    let at = |days: u64| (u64::from(day) - days) * 86_400;
    let key = |n: u8| format!("unhex(repeat('{n:02x}', 32))");
    let to = format!("unhex('{}')", hex::encode(author));
    let now = u64::MAX;
    let spans = format!(
        "list_span VALUES (3, {to}, {}, {}, {}, {now}, {day}, 1, {day}, 0), (3, {to}, {}, {}, {}, {now}, {day}, 1, {day}, 0), \
             (3, {to}, {}, {}, {}, {}, {day}, 1, {day}, 0), \
             (3, toFixedString('', 32), {}, {}, {}, {}, {day}, 1, {day}, 0), \
             (3, toFixedString('', 32), {}, {}, {}, {now}, {day}, 1, {day}, 0)",
        key(1),
        at(90),
        key(0x21),
        key(2),
        at(7),
        key(0x22),
        key(3),
        at(90),
        key(0x23),
        at(9),
        // the list of the key 2 before the one that names the author: a first list gains nobody
        key(2),
        at(60),
        key(0x24),
        at(7),
        // the list of the key 3 that names the author no more
        key(3),
        at(9),
        key(0x25)
    );
    record::ch(db, &format!("INSERT INTO {spans}")).await;
}

/// The month of the numbers that this file writes.
pub(super) const MONTH: &str = "2026-11";

/// Every row of the table with a command and a route, the presence of the event at the second `at`, a question about a
/// month at `month`. The arguments of a command are cut at its spaces.
pub(super) fn pairs(event: &str, author: &str, at: i64, _month: &str) -> Vec<Pair> {
    let relay = "/v1/relays/wss/relay.example.com";
    let of = |schema, args: &str, path: String, pointer, value: Value| Pair {
        schema,
        args: args.split(' ').map(str::to_owned).collect(),
        path,
        holds: (pointer, value),
    };
    let page = "scope=known&sort=relay&limit=1";
    vec![
        of(
            "status",
            "status",
            "/v1/status".to_owned(),
            "/roles/serve/state",
            "running".into(),
        ),
        of(
            "meta",
            "meta",
            "/v1/meta".to_owned(),
            "/access_mode",
            "private".into(),
        ),
        of(
            "event",
            &format!("event {event} --at {at}"),
            format!("/v1/events/{event}?at={at}"),
            "/event/id",
            event.into(),
        ),
        of(
            "event_relays",
            &format!("event {event} --relays --at {at}"),
            format!("/v1/events/{event}/relays?at={at}"),
            "/items/0/relay",
            // both relays that have a sighting are in the list, by URL; collect read the other one alone
            "wss://quiet.example.com".into(),
        ),
        of(
            "events",
            // for a person the command ends its list at now, and the API at the end that it is told
            r#"query {"kinds":[1],"until":4102444800} --limit 1"#,
            "/v1/events?kinds=1&until=4102444800&limit=1".to_owned(),
            "/items/0/event/id",
            event.into(),
        ),
        of(
            "count",
            r#"query {"kinds":[1]} --count"#,
            "/v1/events/count?kinds=1".to_owned(),
            "/count",
            3.into(),
        ),
        of(
            "relays",
            "relay list --scope known --sort relay --limit 1",
            format!("/v1/relays?{page}"),
            "/matching",
            3.into(),
        ),
        of(
            "relay_counts",
            "relay list --scope known --count-by health",
            "/v1/relays/count?by=health&scope=known".to_owned(),
            "/total",
            3.into(),
        ),
        of(
            "relay",
            &format!("relay show {HOST}"),
            relay.to_owned(),
            "/relay_id",
            1.into(),
        ),
        of(
            "readings",
            &format!("relay show {HOST} --readings --limit 1"),
            format!("{relay}/-/readings?limit=1"),
            "/items/0/received",
            12.into(),
        ),
        of(
            "checks",
            &format!("relay show {HOST} --checks --limit 2"),
            format!("{relay}/-/checks?limit=2"),
            "/items/0/type",
            "open".into(),
        ),
        of(
            "nip11",
            &format!("relay show {HOST} --nip11 --limit 1"),
            format!("{relay}/-/nip11?limit=1"),
            "/items/0/sha256",
            sha256("bb").into(),
        ),
        of(
            "author",
            &format!("author {author}"),
            format!("/v1/authors/{author}"),
            "/rank/run/run",
            41.into(),
        ),
        of(
            "coverage",
            "coverage",
            "/v1/coverage".to_owned(),
            "/items/0/relay",
            "wss://relay.example.com".into(),
        ),
        of(
            "kinds",
            "kinds",
            "/v1/kinds".to_owned(),
            "/items/0/kind_min",
            0.into(),
        ),
        of(
            "rank",
            "rank --limit 2",
            "/v1/rank?limit=2".to_owned(),
            "/run",
            41.into(),
        ),
        of(
            "rank_estimate",
            &format!("rank --from {author}"),
            format!("/v1/rank?from={author}"),
            "/run/run",
            41.into(),
        ),
    ]
}

/// What only the install folder says, which serve does not see: null over HTTP (docs/spec/api.md#documents).
const OF_THE_FOLDER: [&str; 4] = [
    "config_applied",
    "config_fix",
    "config_hash",
    "generated_current",
];

/// The JSON `text` with `null` for the value of every key `name`, and those values.
pub(super) fn blanked(text: &str, name: &str) -> (String, Vec<Value>) {
    let key = format!("\"{name}\":");
    let (mut out, mut values, mut rest) = (String::new(), Vec::new(), text);
    while let Some(at) = rest.find(&key) {
        let (head, tail) = rest.split_at(at + key.len());
        let mut read = serde_json::Deserializer::from_str(tail).into_iter::<Value>();
        values.push(read.next().unwrap().unwrap());
        out.push_str(head);
        out.push_str("null");
        rest = &tail[read.byte_offset()..];
    }
    (out + rest, values)
}

/// The JSON `text` with each hidden character that the command writes as an escape for the terminal
/// (docs/spec/security.md#output) as that character, as HTTP sends it. A C0 control is an escape on both.
fn unescaped(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = rest.find('\\') {
        let hex = rest
            .get(at + 2..at + 6)
            .filter(|_| rest[at + 1..].starts_with('u'));
        let code = hex.and_then(|hex| u32::from_str_radix(hex, 16).ok());
        let hidden = code.filter(|c| *c > 0x7e).and_then(char::from_u32);
        out.push_str(&rest[..at]);
        let end = match hidden {
            Some(c) => {
                out.push(c);
                at + 6
            }
            None => {
                out.push_str(&rest[at..at + 2]);
                at + 2
            }
        };
        rest = &rest[end..];
    }
    out + rest
}

/// The text of a document without the values that change between two reads of one state.
pub(super) fn settled(text: &str) -> String {
    let (text, _) = blanked(text.trim_end(), "as_of_ms");
    let (text, _) = blanked(&text, "cost");
    unescaped(&blanked(&text, "heartbeat_age_s").0)
}

pub(super) fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// The first path at which two documents are not the same.
fn differs(a: &Value, b: &Value, at: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) if x.keys().eq(y.keys()) => x
            .iter()
            .find_map(|(key, value)| differs(value, &y[key], &format!("{at}/{key}"))),
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .find_map(|(i, (x, y))| differs(x, y, &format!("{at}/{i}"))),
        _ => (a != b).then(|| format!("{at}: {a} and {b}")),
    }
}

/// Whether an answer says that its time ended. While the shared server stalls, a read of 10 s says nothing else.
pub(super) fn is_late(said: &str) -> bool {
    said.contains("the time of the request ended")
}

/// Whether a page or a document is no answer: its time ended, or the graph of the ranking is still on its way (`busy`).
pub(super) fn is_none((status, _, body): &(u16, String, String)) -> bool {
    is_late(body) || *status == 503 && body.contains("problems#busy")
}

/// The answer of `ask`, the request `of`, which is asked again while `is_none` says that it is none.
pub(super) fn again<T: Debug>(of: &str, ask: impl Fn() -> T, is_none: impl Fn(&T) -> bool) -> T {
    let mut answer = ask();
    for _ in 1..30 {
        if !is_none(&answer) {
            break;
        }
        answer = ask();
    }
    assert!(!is_none(&answer), "{of}, asked 30 times: {answer:?}");
    answer
}

/// Property: a command with `--json` and its request with an `ops` token give one document, byte for byte but for the
/// escapes of the terminal, and each page after the first with the same cursor, to the last. Two answers of the command
/// that are equal have the answer of the route between them, so what a role writes meanwhile is no difference. What is
/// not here exits 4 and is `404` alike. Source of truth: the two surfaces, each against the other, and the rows written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_equals_http() {
    let db = record::database().await;
    let [event, author] = world(&db).await;
    let (folder, env) = installed(&db, &format!("[rank]\nseeds = [\"{SEED}\"]")).await;
    let (role, addr, _) = serving(&env).await;
    // the first heartbeat of the role is a row of the status document
    wait_until("serve has its row", &role, || async {
        super::status_row(&db).await.is_some()
    })
    .await;
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let bearer = format!("Authorization: Bearer {}", ops());
    let shown = |folder: &Folder, args: &[String]| {
        let args: Vec<&str> = args.iter().map(String::as_str).chain(["--json"]).collect();
        let of = args.join(" ");
        again(&of, || folder.run(&args, &env), |out| is_late(&out.2))
    };
    let page =
        |addr, path: &str, headers: &[&str]| again(path, || page(addr, path, headers), is_none);
    let same = |schema: &str, args: &[String], path: &str| {
        let mut last = None;
        for _ in 0..20 {
            let (exit, before, stderr) = shown(&folder, args);
            assert_eq!(exit, Some(0), "{args:?}: {before}{stderr}");
            let (status, _, body) = page(addr, path, &[&bearer]);
            assert_eq!(status, 200, "{path}: {body}");
            let [mut before, mut body, mut after] =
                [&before, &body, &shown(&folder, args).1].map(|t| settled(t));
            if schema == "relay" {
                // the two keys of the command, which stand after those of the route
                for said in [&mut before, &mut after] {
                    let at = said.rfind(",\"now\":").unwrap();
                    assert!(said[at..].contains(",\"collect\":"), "{said}");
                    said.replace_range(at.., "}");
                }
            }
            if schema == "status" {
                for name in OF_THE_FOLDER {
                    let (text, served) = blanked(&body, name);
                    assert!(served.iter().all(Value::is_null), "{name}: {served:?}");
                    body = text;
                    before = blanked(&before, name).0;
                    after = blanked(&after, name).0;
                }
            }
            let doc = parsed(&before);
            last = differs(&doc, &parsed(&after), "");
            if last.is_none() {
                assert_eq!(doc["format"], format!("bigbrotr.{schema}/1"));
                let found = differs(&doc, &parsed(&body), "");
                assert_eq!(found, None, "{args:?} and {path}");
                assert_eq!(before, body, "{args:?} and {path}: the order of the keys");
                return doc;
            }
        }
        panic!("{args:?} never gives one document twice: {last:?}");
    };

    for pair in pairs(&event, &author, record::now_ms() / 1000, MONTH) {
        let Pair {
            schema,
            args,
            path,
            holds: (at, value),
        } = pair;
        let mut doc = same(schema, &args, &path);
        assert_eq!(doc.pointer(at), Some(&value), "{schema} {at}: {doc}");
        let mut pages = 1;
        while let Some(next) = doc["next"].as_str() {
            assert!(pages < 20, "{schema}: no end");
            pages += 1;
            let mut args = args.clone();
            args.extend(["--cursor".to_owned(), next.to_owned()]);
            doc = same(schema, &args, &format!("{path}&cursor={next}"));
        }
        let has_more = ["checks", "events", "nip11", "rank", "relays"].contains(&schema);
        assert_eq!(pages > 1, has_more, "{schema}: {pages} pages");
    }

    // one key of the ranking, and the counts beside its rank
    let one = ["rank", &author].map(str::to_owned);
    let doc = same("rank", &one, &format!("/v1/rank?pubkey={author}"));
    assert_eq!(doc["items"][0]["position"], 2, "{doc}");
    let one = ["author", &author].map(str::to_owned);
    let doc = same("author", &one, &format!("/v1/authors/{author}"));
    assert_eq!(
        (&doc["counts"]["followers"], &doc["rank"]["position"]),
        (&2.into(), &2.into())
    );
    assert_eq!(
        (
            &doc["follows_change"]["gained"],
            &doc["follows_change"]["lost"]
        ),
        (&1.into(), &1.into())
    );

    // a relay with no version has an empty list, and is no unknown relay
    let quiet = ["relay", "show", "quiet.example.com", "--nip11"].map(str::to_owned);
    let none = same("nip11", &quiet, "/v1/relays/wss/quiet.example.com/-/nip11");
    assert_eq!(none["items"], Value::Array(Vec::new()));

    for (args, path) in [
        (
            vec!["relay", "show", "nowhere.example.com", "--nip11"],
            "/v1/relays/wss/nowhere.example.com/-/nip11".to_owned(),
        ),
        (vec!["event", &author], format!("/v1/events/{author}")),
    ] {
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let (exit, ..) = shown(&folder, &args);
        let status = page(addr, &path, &[&bearer]).0;
        assert_eq!((exit, status), (Some(4), 404), "{args:?}");
    }
    // a version that another relay gave is none of this one
    let nip11 = |relay: &str| format!("/v1/relays/wss/{relay}/-/nip11/{}", sha256("aa"));
    let (status, _, body) = page(addr, &nip11(HOST), &[&bearer]);
    assert_eq!(
        (status, &parsed(&body)["document"]["name"]),
        (200, &"a".into())
    );
    assert_eq!(status_of(addr, &nip11("quiet.example.com"), &ops()), 404);
    drop(role);
}
