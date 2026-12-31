//! The states of the pages that no other test draws (docs/spec/web.md#states), one test for each kind of page. Each test
//! makes a state by hand, with rows, a configuration or a document, and the page has to say it in its own sentence. With
//! `BB_PAGES` a person can look at them (`common::keep_page`).

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_core::doc::{Source, StatusDoc};
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::url::Network;
use bigbrotr_core::{Kind, Level, PubKey, unix_ms};
use bigbrotr_query::status::roles::ENGINE_DOWN;
use bigbrotr_query::status::{Rule, ScreenLine, Severity};
use bigbrotr_query::{Collect, Query, Relays, Shown};
use bigbrotr_serve::web::{Context, Reader, status};
use bigbrotr_serve::{http, web};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{
    Answer, OPS, app, asked, get, keep_page, private, public, public_over, query, query_of,
    query_over, query_storing, send, shown, start, tick, visitor, with_proxy,
};
use crate::markup::{said, tags};
use crate::questions::a_year;
use crate::rank::ranking;
use crate::recorded::{D, canon_loader, world_with};
use crate::status::{ROLES, collect};
use crate::story::{MADE, MESSAGE, event, id, story};
use crate::watched::watched;
use crate::world::{self, ch, pg};

/// The second at which the insert day `D` begins.
#[allow(clippy::as_conversions)] // from u16, in a const
const DAY: u64 = D as u64 * 86_400;

/// What of `sentences` is not on the page `html`. A tag inside a sentence can be a space or none, so no space counts.
fn lacks(name: &str, html: &str, sentences: &[&str]) -> Vec<String> {
    let solid = |text: &str| text.split_whitespace().collect::<String>();
    let page = solid(&said(&tags(html)));
    let lacking = sentences.iter().filter(|text| !page.contains(&solid(text)));
    lacking.map(|text| format!("{name}: {text}")).collect()
}

/// The pages of one test. It ends with every sentence that is on none of its pages, not with the first one.
struct Pages {
    addr: SocketAddr,
    lacking: Vec<String>,
}

impl Pages {
    async fn of(app: Arc<http::App>) -> Pages {
        let pages = web::with_api(web::pages());
        Pages {
            addr: start(app, http::api(), pages).await,
            lacking: Vec::new(),
        }
    }

    fn see(&mut self, target: &str, answer: &Answer, status: u16, sentences: &[&str]) {
        if answer.status != status {
            self.lacking
                .push(format!("{target}: {} and not {status}", answer.status));
        }
        self.lacking.extend(lacks(target, answer.text(), sentences));
    }

    /// `target` for an operator has `sentences`.
    async fn shows(&mut self, target: &str, sentences: &[&str]) {
        let answer = asked(self.addr, target, OPS).await;
        self.see(target, &answer, 200, sentences);
    }

    fn end(self) {
        assert!(self.lacking.is_empty(), "{:#?}", self.lacking);
    }
}

/// The rows of `ROLES`, whatever the database has of these roles.
async fn roles(db: &TempDb) {
    pg(db, &format!("DELETE FROM role_status; {ROLES}")).await;
}

/// A sighting of the event `n`, made at `at`, on each of the relays `from` to `to`, `ms` later on each than on the one
/// before.
fn sighted(
    n: u32,
    at: u64,
    method: &str,
    (from, to): (u32, u32),
    first_ms: u64,
    ms: u64,
) -> String {
    let src = u8::from(method == "import");
    format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT {at}, unhex('{}'), number, '{method}', {src}, fromUnixTimestamp64Milli(toInt64({first_ms} + (number - {from}) * {ms})), \
                {D}, 1 FROM numbers({from}, {to} - {from} + 1)",
        id(n)
    )
}

/// The list of relays of `key`, `(url, marker)`, from `at` on, as the job of the lists writes it.
fn listed(key: &str, n: u32, at: u64, relays: &[(&str, &str)]) -> String {
    let row = |(url, marker): &(&str, &str)| {
        format!(
            "(unhex('{key}'), '{url}', '{marker}', {at}, unhex('{}'), 18446744073709551615, 1)",
            id(n)
        )
    };
    let rows: Vec<String> = relays.iter().chain(&[("", "")]).map(row).collect();
    format!(
        "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known) VALUES {}",
        rows.join(", ")
    )
}

const STATUS: &str = include_str!("../../../core/tests/golden/status-1.json");

/// The page of the status document of docs/spec/api.md#res-status after `change`, with no socket.
fn status_page(name: &str, change: impl Fn(&mut Value), lines: &[ScreenLine]) -> String {
    let mut doc: Value = serde_json::from_str(STATUS).unwrap();
    change(&mut doc);
    let doc: StatusDoc = serde_json::from_value(doc).unwrap();
    let context = Context {
        reader: Reader::Token {
            public: false,
            ops: true,
        },
        ..Context::default()
    };
    let page = status::page(context, &doc, lines, &status::Shown::default());
    keep_page(&format!("/status ({name})"), 200, page.as_str().as_bytes());
    page.as_str().to_owned()
}

fn line(label: &str, facts: &[&str]) -> ScreenLine {
    ScreenLine {
        label: label.to_owned(),
        groups: vec![facts.iter().map(|fact| (*fact).to_owned()).collect()],
        ..ScreenLine::default()
    }
}

/// A quiet installation: no rule fires.
fn calm(doc: &mut Value) {
    doc["verdict"] = json!({ "state": "ok", "reason": null, "value": null, "fix": [] });
    for list in ["alerts", "warnings", "pending"] {
        doc[list] = json!([]);
    }
    doc["roles"]["collect"]["state"] = json!("running");
}

// Property: the page says that a first start has no number yet, that collect waits for a prune and its numbers are the
// last ones, and what a job waits for, has left or did not get. Source of truth: the document of docs/spec/api.md#res-status
// with the fields that each case sets.
#[test]
fn the_status_page() {
    let rank = |more: Value| {
        let mut rank = json!({ "state": "no_converged_run", "in_force": null, "last": null, "over": null, "due_ms": null });
        rank.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        rank
    };
    let mut lacking = Vec::new();
    let mut see = |name: &str, page: String, sentences: &[&str]| {
        lacking.extend(lacks(name, &page, sentences));
    };

    let first = |doc: &mut Value| {
        calm(doc);
        doc["verdict"]["state"] = json!("starting");
        doc["roles"]["maintain"]["rank"] = rank(json!({ "state": "computed_anew" }));
        for field in ["stored", "seen", "disk", "alerts_ended"] {
            doc[field] = Value::Null;
        }
    };
    let lines = [
        line("verdict", &["starting"]),
        line("collect", &["12 of 1,812 relays connected"]),
        line("try", &["bigbrotr status"]),
        line("", &["bigbrotr open"]),
    ];
    see(
        "first",
        status_page("first", first, &lines),
        &[
            "Welcome. Collection has started.",
            "No event is stored yet. The first events usually arrive within seconds of the first live subscription, and are \
             queryable about 2 to 4 s after they arrive.",
            "not known yet : it comes with the first numbers.",
            "How it went over time cannot be read now.",
            "its keys are gone, it is computed anew · back some minutes after the statistics are complete",
        ],
    );

    // The words of the build of the document: crates/bigbrotr/src/status/tests.rs, a_prune_has_collect_wait.
    let waits = "collect waits for a prune: no relay is read until it ends";
    let prune = |doc: &mut Value| {
        calm(doc);
        doc["verdict"] = json!({ "state": "warn", "reason": null, "value": waits, "fix": [] });
        let collect = &mut doc["roles"]["collect"];
        (collect["state"], collect["held_by"]) = (json!("paused"), json!("prune"));
        collect["heartbeat_age_s"] = json!(5_400);
        doc["roles"]["maintain"]["statistics_held_by"] = json!("prune");
    };
    let lines = [
        line("verdict", &["warn", waits]),
        line("collect", &["waits for a prune"]),
    ];
    see(
        "prune",
        status_page("prune", prune, &lines),
        &[
            "paused for a prune: these are the last values.",
            "ago · waits for a prune",
            "daily statistics wait for a prune",
        ],
    );

    let full = |doc: &mut Value| {
        let collect = &mut doc["roles"]["collect"];
        collect["governor"]["delayed_inserts"] = json!(3);
        collect["history"]["days_left"] = json!(0);
        collect["history"]["end"] = json!("wss://slow.example");
        collect["history"]["present"] =
            json!({ "before": "2024-03-01", "relays": 214, "alone": false });
        doc["disk"]["days_to_history_guard"] = json!(12);
        let at = doc["as_of_ms"].as_i64().unwrap();
        let maintain = &mut doc["roles"]["maintain"];
        maintain["migration"] = json!({
            "name": "0007_events_order", "state": "waiting", "partitions": 84, "partitions_done": 12,
            "bytes": 212_004_118_000_u64, "missing_free_bytes": 171_000_000_000_u64
        });
        maintain["waits_for_space"] = json!({
            "table": "replication_month", "need_bytes": 61_000_000_000_u64, "missing_free_bytes": 20_000_000_000_u64
        });
        maintain["counting"] = json!([{ "table": "arrival_spread", "done": 14, "months": 38 }]);
        maintain["failed"] = json!([{
            "table": "overlap", "waits_for": null, "why": "memory", "reason": "there was not enough memory for it",
            "months": ["2026-10", "2026-11"], "since_ms": at - 90_000_000, "tries": 3, "tried_ms": at - 60_000,
            "next_ms": null
        }]);
        maintain["rank"] = rank(json!({
            "over": { "as_of": "2027-07-08", "nodes": 4_120_332, "edges": 312_404_118,
                      "need_bytes": 5_100_000_000_u64, "bound_bytes": 1_000_000_000 }
        }));
    };
    let lines = [
        line("verdict", &["fail", "CollectionPaused"]),
        line("disk", &["! 38 GB free", "live stops below 41 GB"]),
    ];
    see(
        "full",
        status_page("full", full, &lines),
        &[
            "what ended, and the delivery: alerts",
            "3 in the last tick",
            "less than a day est",
            "then the profiles and lists from before 2024-03-01: 214 relays give them already",
            "at the growth of the last week",
            "more free space",
            "waits for space",
            "from the whole record: 14 of 38 months",
            "· the next try runs now, or after this run",
            "not computed: the graph of 2027-07-08 needs",
            "no run in force",
            "past its threshold",
        ],
    );
    assert!(lacking.is_empty(), "{lacking:#?}");
}

/// The keys of the authors of this module.
fn key(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

// Property: the page of an event says by which way it came when no relay gave it live, which relays did not return it and
// on which proof, and what a level, a prune or a switch of provenance has taken from the answer. Source of truth: the
// events, the sightings, the audits and the logs that this test writes.
#[tokio::test]
async fn the_event_page() {
    // the events: one that history found, one that an import brought, one that 20 relays gave, one that its author asked
    // to delete, one without its tags, and one whose author declares 25 relays
    const FOUND: u32 = 201;
    const BROUGHT: u32 = 202;
    const WIDE: u32 = 203;
    const DELETED: u32 = 204;
    const BARE: u32 = 205;
    const LISTED: u32 = 206;
    const CARRIED: u32 = 209;
    let (one, other) = (key(0xa1), key(0xa2));
    let writes = (1..=25).map(|n| format!("['r', 'wss://write{n}.example']"));
    let writes = format!("[{}]", writes.collect::<Vec<_>>().join(", "));
    let asked_at = MADE + 86_400;
    let gone = |n: u32, (from, to): (u32, u32)| {
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
             SELECT {MADE}, unhex('{}'), number, toDateTime64({DAY} + number, 3), toDateTime64({DAY} + 60 + number, 3), 'gone', \
                    900 + number FROM numbers({from}, {to} - {from} + 1)",
            id(n)
        )
    };
    let since = (asked_at + 3_600) * 1_000;
    let db = world_with(&[
        event(&one, FOUND, 1, MADE, "[]", "found", "full"),
        event(&one, BROUGHT, 1, MADE, "[]", "brought", "full"),
        event(&one, WIDE, 1, MADE, "[]", "on 20 relays", "full"),
        event(&one, CARRIED, 1, MADE, "[]", "still on 20 relays", "full"),
        sighted(CARRIED, MADE, "live", (1, 20), MADE * 1_000 + 300, 1_900),
        event(&one, DELETED, 1, MADE, "[]", "a mistake", "full"),
        event(&one, BARE, 1, MADE, "[]", "", "meta"),
        event(&one, 207, 5, asked_at, &format!("[['e', '{}']]", id(DELETED)), "", "full"),
        event(&other, LISTED, 1, MADE, "[]", "declared", "full"),
        event(&other, 208, 10_002, MADE - 86_400, &writes, "", "full"),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{one}'), '', {asked_at})",
            id(DELETED)
        ),
        sighted(FOUND, MADE, "req", (3, 3), MADE * 1_000 + 7_200_000, 0),
        sighted(BROUGHT, MADE, "import", (4, 4), MADE * 1_000 + 7_200_000, 0),
        sighted(WIDE, MADE, "live", (1, 20), MADE * 1_000 + 300, 1_900),
        sighted(DELETED, MADE, "req", (1, 1), since, 0),
        sighted(DELETED, MADE, "neg", (2, 2), since, 0),
        sighted(DELETED, MADE, "live", (3, 3), MADE * 1_000 + 700, 0),
        gone(DELETED, (3, 3)),
        gone(WIDE, (1, 12)),
        format!(
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n) \
             VALUES (13, toDateTime64({DAY}, 3), toDateTime64({DAY} + 60, 3), 950, 'anon', 0, {}, 400)",
            MADE + 86_400
        ),
    ])
    .await;
    let mut pages = Pages::of(app(&db).await).await;
    let of = |n: u32| format!("/events/{}", id(n));
    pages
        .shows(&of(FOUND), &["never seen live: history found it"])
        .await;
    pages
        .shows(&of(BROUGHT), &["never seen live: it came with an import"])
        .await;
    // the times of relays stand on one axis where two of them gave it live
    let axis = "When each relay had it";
    for (event, is_drawn) in [
        (FOUND, false),
        (BROUGHT, false),
        (DELETED, false),
        (WIDE, true),
    ] {
        let page = asked(pages.addr, &of(event), OPS).await;
        assert_eq!(
            page.text().contains(axis),
            is_drawn,
            "{event}: {}",
            page.text()
        );
    }
    pages
        .shows(
            &of(WIDE),
            &[
                "more sightings",
                "Not returned when asked again: 13 relays",
                "an audit after a sighting",
                "all the absent relays",
                "unexplained: no cause in the record",
            ],
        )
        .await;
    let all = [
        "20 of 20 relays had it",
        "All the relays that still have it, with each sighting",
    ];
    pages.shows(&of(CARRIED), &all).await;
    pages
        .shows(
            &format!("{}?presence=absent", of(WIDE)),
            &[
                "not returned at the audit session 901",
                "older than the oldest event that the relay holds, of",
                ": audit session 950, cause retention",
            ],
        )
        .await;
    pages
        .shows(
            &of(DELETED),
            &["· still served by 1", "· still announced by 1"],
        )
        .await;
    pages.shows(&of(BARE), &["· tags not kept"]).await;
    pages
        .shows(&of(LISTED), &["more declared relays are not on this page."])
        .await;

    // the month is removed here
    let prune = format!(
        "INSERT INTO prune_log VALUES (1, toDateTime64({DAY}, 3), 'provenance', '[202611]', ['sightings'], 'done', 3, 9, \
         toDateTime64({DAY}, 3))"
    );
    ch(&db, &prune).await;
    pages.shows(&of(FOUND), &["removed here"]).await;
    pages
        .shows(
            &format!("{}?presence=unknown", of(FOUND)),
            &["the sessions of that time were removed here by prune or keep"],
        )
        .await;
    // and the day kept no sightings
    let off = format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (toDateTime64({DAY} + 60, 3), 'off', '{{\"default\":\"full\"}}', 0)"
    );
    ch(&db, &off).await;
    pages
        .shows(
            &of(BROUGHT),
            &["arrivals kept no: which relays had it is not known"],
        )
        .await;
    pages
        .shows(
            &format!("{}?presence=unknown", of(BROUGHT)),
            &["not recorded : this installation did not store which relays had this event."],
        )
        .await;
    pages.end();
}

/// 2100-01-01 00:00:00 UTC.
const AHEAD: u64 = 4_102_444_800;

// Property: for each write relay the page says why its check counted nothing, one thing is written as one, and what the
// record keeps no more is said so and is no zero. Source of truth: the five authors that this test writes.
#[tokio::test]
async fn the_author_page() {
    // 10,000 expired events since its list; a list alone, older than 90 days; an event of 2100 alone; one of each thing;
    // a list without its tags
    let [busy, quiet, ahead, single, bare] = [0xb1, 0xb2, 0xb3, 0xb4, 0xb5].map(key);
    let r1 = [("wss://r1.example", "write")];
    let r2 = [("wss://r2.example", "write")];
    let list = |relay: &str| format!("[['r', '{relay}', 'write']]");
    let (long_ago, before) = (DAY - 200 * 86_400, DAY - 60 * 86_400);
    let targets = (0..13).map(|n| format!("['e', '{}']", id(700 + n)));
    let targets = format!("[{}]", targets.collect::<Vec<_>>().join(", "));
    let pk8 = &single[..16];
    let mut rows = vec![
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, unhex('{busy}'), {DAY} - 100000 + number, unhex(concat(leftPad(lower(hex(1000000 + number)), 16, '0'), repeat('0', 48))), \
                    unhex(repeat('00', 64)), [['expiration', '1796000000']], 'text', 4, 'full', {D} FROM numbers(10050)"
        ),
        event(&busy, 501, 10_002, before, &list(r1[0].0), "", "full"),
        listed(&busy, 501, before, &r1),
        event(&quiet, 502, 10_002, long_ago, &list(r1[0].0), "", "full"),
        listed(&quiet, 502, long_ago, &r1),
        event(&ahead, 503, 1, AHEAD, "[]", "from 2100", "full"),
        event(&single, 504, 10_002, before, &list(r2[0].0), "", "full"),
        listed(&single, 504, before, &r2),
        event(&single, 505, 1, MADE, "[]", "one note", "full"),
        sighted(505, MADE, "live", (1, 1), MADE * 1_000 + 900, 0),
        event(
            &single,
            506,
            0,
            MADE - 9,
            "[]",
            "{\"name\":\"ada\"}",
            "full",
        ),
        event(&single, 507, 5, MADE + 9, &targets, "", "full"),
        event(&single, 508, 4, MADE + 19, "[]", "c2VjcmV0?iv=YQ==", "full"),
        event(&single, 509, 7, MADE + 29, "[]", "", "meta"),
        format!("INSERT INTO author_relay VALUES (unhex('{pk8}'), 1, {D}, 0, 1)"),
        event(&bare, 510, 10_002, before, "[]", "", "meta"),
        event(&bare, 511, 1, MADE, "[]", "a note", "full"),
    ];
    for of in [&quiet, &busy, &single] {
        rows.push(format!(
            "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 1 FROM events \
             WHERE kind IN (0, 10002) AND pubkey = unhex('{of}') GROUP BY kind, pubkey"
        ));
    }
    let db = world_with(&rows).await;
    let counted = format!(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         SELECT arrayJoin(['author_counts', 'author_relay', 'list_span', 'relay_declared', 'write_relay_span']), {D}, 1, \
                max(version), [], 'ok', now64(3) FROM relay_canon"
    );
    ch(&db, &counted).await;
    let mut pages = Pages::of(app(&db).await).await;
    let of = |key: &str| {
        let key = bigbrotr_core::PubKey(hex::decode(key).unwrap().try_into().unwrap());
        let input = bigbrotr_core::nip19::Input::Author(key);
        format!("/authors/{}", bigbrotr_core::nip19::encode(&input))
    };
    pages
        .shows(
            &of(&busy),
            &["none of these events is one that this relay has to hold"],
        )
        .await;
    pages
        .shows(
            &of(&quiet),
            &[
                "no event of the 90 days that this relay has to hold",
                "No relay was seen with an event of this key.",
            ],
        )
        .await;
    pages
        .shows(
            &of(&ahead),
            &[
                "No event of this key is dated up to now.",
                "No event of this key is dated up to now: an author can write any date.",
            ],
        )
        .await;
    pages
        .shows(
            &of(&single),
            &[
                "1 relay had one or more",
                "1 write relay declared",
                "1 event of 90 days on one relay only",
                "1 event on no relay that it declared",
                "The profile has no text about its author.",
                "The requests name 3 more, after the first ten of each: what followed is not looked up for them.",
                "Kept as id, kind and time: kind 7",
                "The ciphertext is kept as it was signed.",
            ],
        )
        .await;
    pages
        .shows(
            &of(&bare),
            &["The relay list of this key: not measured here"],
        )
        .await;
    let lacking = pages.lacking;

    // an installation that keeps no deletion requests
    let rule = [(Selector::Kind(Kind(5)), Level::Skip)];
    let kinds = KindPolicy::new(&rule, Level::Full).unwrap();
    let store = db.store_as(&db.reader().await).await;
    let app = private(&db, query_storing(&db, store, kinds).await).await;
    let mut pages = Pages::of(app).await;
    pages.lacking = lacking;
    let no_requests = ["what followed its deletion requests"];
    pages.shows(&of(&bare), &no_requests).await;
    pages.end();
}

/// A core of the installation that keeps the kinds as `kinds` says and reads `relays`.
async fn core(db: &TempDb, kinds: Level, relays: Relays, source: Source) -> Query {
    let store = db.store_as(&db.reader().await).await;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let collect = Collect {
        runs: kinds != Level::Skip,
        networks: Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays,
    };
    let kinds = KindPolicy::all(kinds);
    Query::new(store, coordination, collect, kinds, source)
        .await
        .unwrap()
}

fn began(at: u64, since: u64) -> String {
    format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (toDateTime64({at}, 3), 'all', '{{\"default\":\"full\"}}', {since})"
    )
}

// Property: the page says what the configuration asks for: a list, a census alone, an archive of imports; and it still
// answers when the record does not. Source of truth: the configuration and the rows that this test gives.
#[tokio::test]
async fn the_about_page() {
    let db = world_with(&[]).await;
    roles(&db).await;
    crate::search::index_says(&db, "ready", 100, None).await;
    let round = format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, vantage_asn) \
         VALUES (77, 1, toDateTime64({DAY}, 3), toDateTime64({DAY} + 60, 3), 'ok', 'ok', 20, 'v4v6', 'u0', 3269)"
    );
    ch(&db, &round).await;
    let import = format!(
        "INSERT INTO imports (id, source, started, ended) VALUES (7, 'export:Alice archive', toDateTime64({DAY}, 3), toDateTime64({DAY} + 60, 3))"
    );
    ch(&db, &import).await;
    // history from 2026-11-01 on
    ch(&db, &began(DAY + 60, 1_793_491_200)).await;
    let one = Relays::List(vec![
        bigbrotr_core::url::canonical("wss://r1.example").unwrap(),
        bigbrotr_core::url::canonical("wss://r2.example").unwrap(),
    ]);
    let source = Source {
        name: Some("Example Observatory".to_owned()),
        npub: Some("npub1wj67tmnqhygmhl5dyfzkg26rwmckjj5gdmvsn7y0yk5fqxu7vgqq7gemf6".to_owned()),
    };
    let app = private(&db, core(&db, Level::Full, one, source).await).await;
    let mut pages = Pages::of(app).await;
    pages
        .shows(
            "/about",
            &[
                "the identity key signs the exports of this installation",
                "the place that every latency and every “does not answer” is a fact of",
                "those that its operator chose: Relays",
                "events from 2026-11-01 on",
                "What an import says of a relay stands apart: it never counts as seen by this installation.",
                "a search reads the kinds",
            ],
        )
        .await;
    let mut lacking = pages.lacking;

    // only a census, and a collect that asked for no past when it ran
    ch(&db, &began(DAY + 120, u64::MAX)).await;
    let checks = core(&db, Level::Skip, Relays::Discovered, Source::default()).await;
    let mut pages = Pages::of(private(&db, checks).await).await;
    let checks_only = [
        "it checks relays and collects no event",
        "only what relays send from now on",
    ];
    pages.shows("/about", &checks_only).await;
    lacking.extend(pages.lacking);

    // an archive of imports
    let none = core(
        &db,
        Level::Skip,
        Relays::List(Vec::new()),
        Source::default(),
    )
    .await;
    let mut pages = Pages::of(private(&db, none).await).await;
    let asks_none = ["it asks no relay: the record holds what was imported"];
    pages.shows("/about", &asks_none).await;
    lacking.extend(pages.lacking);

    let (proxy, mut clickhouse) = with_proxy(&db).await;
    let store = db.store_through(&db.reader().await, proxy).await;
    let policy = KindPolicy::all(Level::Full);
    let app = private(&db, query_of(&db, store, policy, Source::default()).await).await;
    let mut pages = Pages::of(app).await;
    clickhouse.shutdown().await;
    let away = [
        "not known now the record does not answer",
        "not known now : the record does not answer.",
    ];
    pages.shows("/about", &away).await;
    pages.lacking.extend(lacking);
    pages.end();
}

// Property: with ClickHouse away every page that reads it is one page, 503 with `Retry-After`, which names the engine and
// what still answers, for a visitor and for the operator; the pages that read PostgreSQL and the file answer. It says when
// the engine had stopped only while maintain says so. Source of truth: "ClickHouse down" of docs/spec/web.md#states, and the
// pages that the catalogue links.
#[tokio::test]
async fn the_pages_without_clickhouse() {
    let db = world_with(&crate::home::numbers()).await;
    roles(&db).await;
    let (proxy, mut clickhouse) = with_proxy(&db).await;
    let mut queries = Vec::new();
    for user in [db.reader().await, visitor(&db).await] {
        let store = db.store_through(&user, proxy).await;
        queries.push(query_over(&db, store).await);
    }
    let anonymous = queries.pop().unwrap();
    let app = public_over(&db, queries.pop().unwrap(), anonymous).await;
    let mut next = shown();
    next.limits.rules = Box::leak(Box::new([Rule {
        name: ENGINE_DOWN,
        severity: Severity::Critical,
        fix: Vec::new(),
        doc: String::new(),
    }]));
    app.installation.show(next);
    let addr = Pages::of(Arc::new(app)).await.addr;
    let catalogue = asked(addr, "/stats", OPS).await;
    let mut reads: Vec<String> = tags(catalogue.text())
        .iter()
        .filter_map(|tag| tag.get("href"))
        .filter(|href| href.starts_with("/stats/"))
        .map(str::to_owned)
        .collect();
    assert!(reads.len() > 10, "{reads:?}");
    let author = encode(&Input::Author(PubKey([0x11; 32])));
    reads.extend([
        "/".to_owned(),
        "/kinds".to_owned(),
        "/kinds/1".to_owned(),
        "/coverage".to_owned(),
        "/events".to_owned(),
        format!("/events/{}", id(1)),
        format!("/authors/{author}"),
        "/relays".to_owned(),
        "/relays/wss/r1.example".to_owned(),
        "/map".to_owned(),
        "/stats".to_owned(),
    ]);
    clickhouse.shutdown().await;

    let mut wrong = Vec::new();
    for target in &reads {
        let answer = asked(addr, target, OPS).await;
        let lacks = lacks(
            target,
            answer.text(),
            &[
                "ClickHouse does not answer",
                "the database of the events and of the statistics, did not answer the read. Try again in 60",
                "unknown now , not zero",
                "About still answers, and so do Status and Configuration",
            ],
        );
        if answer.status != 503 || answer.header("retry-after") != Some("60") || !lacks.is_empty() {
            wrong.push((answer.status, lacks));
        }
        assert!(!answer.text().contains("stopped answering"), "{target}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    for target in ["/about", "/status", "/config", "/docs/methods"] {
        assert_eq!(asked(addr, target, OPS).await.status, 200, "{target}");
    }

    // maintain has said that it is away, 60 s after the last answer
    pg(
        &db,
        "INSERT INTO alert_state (alert, severity, state, since, value) \
         VALUES ('EngineDown', 'critical', 'firing', '2026-12-09 10:36:41+00', 'no answer')",
    )
    .await;
    for target in ["/", "/events"] {
        let answer = get(addr, target).await;
        assert_eq!(answer.status, 503, "{target}");
        let sentences = [
            "It had stopped answering before 2026-12-09 10:36 UTC.",
            "About still answers.",
        ];
        assert_eq!(lacks(target, answer.text(), &sentences), [""; 0]);
        // a visitor gets no way to a page that asks for a token
        assert!(!answer.text().contains("and so do"), "{target}");
    }
    pg(
        &db,
        "UPDATE role_status SET at = now() - interval '1 day' WHERE role = 'maintain'",
    )
    .await;
    let page = get(addr, "/").await;
    assert!(
        !page.text().contains("stopped answering"),
        "{}",
        page.text()
    );
}

// Property: each value that the file sets stands with what it does, and what `serve` cannot know is said so. Source of
// truth: the configuration that this test loads.
#[tokio::test]
async fn the_configuration_page() {
    let db = TempDb::new().await;
    let mut row = tick();
    row.stages["collect"] = collect(unix_ms(row.at));
    row.stages["collect"]["config_loaded"] = json!("5e1d07c2".repeat(8));
    governor::upsert(db.postgres(), &row).await.unwrap();
    roles(&db).await;
    pg(
        &db,
        &format!(
            "UPDATE role_status SET fields = fields || jsonb_build_object('config_loaded', '{}')",
            "5e1d07c2".repeat(8)
        ),
    )
    .await;
    let mut app = private(&db, query(&db, "bigbrotr").await).await;
    let serve = Arc::get_mut(&mut app).unwrap();
    serve.installation.about.contact = None;
    let with = |change: &dyn Fn(&mut Shown)| {
        let mut next = shown();
        change(&mut next);
        app.installation.show(next);
    };
    with(&|next| {
        next.loaded.collect.as_mut().unwrap().discovered = false;
        next.loaded.traffic.bandwidth_bytes_per_s = Some(25_000_000);
        next.loaded.traffic.transfer_per_month_bytes = Some(6_000_000_000_000);
        next.loaded.traffic.live_relays = Some(412);
        next.loaded.history_from = "2026-11-01".to_owned();
        let marked = bigbrotr_query::config::KeyValue {
            key: "collect.marked".to_owned(),
            value: "lean".into(),
        };
        next.loaded.values.push(marked);
    });
    let mut pages = Pages::of(Arc::clone(&app)).await;
    pages
        .shows(
            "/config",
            &[
                "the relays that the file names",
                "history at most",
                "the month leaves about 412 relays live",
                "events dated from this day on",
                "is lean : a marked event keeps at most that level",
                "nobody can reach you: set",
                "Hash loaded by each role",
            ],
        )
        .await;
    with(&|next| {
        next.loaded.collect = None;
        next.loaded.history_from = "none".to_owned();
    });
    pages
        .shows(
            "/config",
            &[
                "has no seed list, whose rates size the connections and the buffers of collect: this build ships none, and",
                "names none that it can read",
                "no relay is asked for its past",
            ],
        )
        .await;
    pages.end();
}

// Property: a time that no relay was asked for is said so and is not drawn as absence. Source of truth: a record of one
// hour, and the sessions of a year (`a_year`).
#[tokio::test]
async fn the_coverage_page() {
    // before the first count, with no relay to ask for its past
    let db = crate::first_day::first_hour().await;
    let mut row = tick();
    let mut of_collect = collect(unix_ms(row.at));
    of_collect["relays"]["history"] = json!(0);
    of_collect["relays"]["history_begun"] = json!(0);
    row.stages["collect"] = of_collect;
    governor::upsert(db.postgres(), &row).await.unwrap();
    let mut pages = Pages::of(app(&db).await).await;
    pages
        .shows("/coverage", &["No relay is asked for its past yet."])
        .await;
    let lacking = pages.lacking;

    let db = a_year().await;
    let mut pages = Pages::of(app(&db).await).await;
    pages.lacking = lacking;
    pages.shows("/coverage", &["The earlier months"]).await;
    pages
        .shows(
            "/coverage?since=2019-01-01&until=2019-12-31",
            &["No relay was asked for its past there up to the last counted day."],
        )
        .await;
    pages.end();
}

// Property: a list with nothing in it says why: the end of the data, a kind that a token opens, a tag that is not kept, a
// kind that is not collected. A visitor who names a stored private message reads the words of an id that is not here.
// Source of truth: the events of `story`, and the levels that this test gives.
#[tokio::test]
async fn the_events_page() {
    let db = story("mara", "a text").await;
    let mut pages = Pages::of(app(&db).await).await;
    pages
        .shows("/events?month=2026-11&kinds=1", &["Created in month"])
        .await;
    // by arrival to the end of the data: its next page is itself
    let mut at = "/events?sort=arrived_ms&limit=500".to_owned();
    for _ in 0..3 {
        let answer = asked(pages.addr, &at, OPS).await;
        let page = tags(answer.text());
        let next = page
            .iter()
            .filter(|tag| ["Next page", "Check for new events"].contains(&tag.text.as_str()))
            .find_map(|tag| tag.get("href"));
        at = next.unwrap_or(&at).to_owned();
    }
    let ends = [
        "Check for new events",
        "No new event since this cursor.",
        "the end of the data at",
    ];
    pages.shows(&at, &ends).await;
    let mut lacking = pages.lacking;

    // a visitor names a private message
    let mut pages = Pages::of(Arc::new(public(&db).await)).await;
    let target = format!("/events?ids={}", id(MESSAGE));
    let stored = get(pages.addr, &target).await;
    pages.see(&target, &stored, 200, &["left out, stored or not"]);
    // an id of the same first and last digits, the ones that the page prints
    let other = MESSAGE + 0x1_0000;
    let not_here = get(pages.addr, &format!("/events?ids={}", id(other))).await;
    let without = |answer: &Answer, n| said(&tags(answer.text())).replace(&id(n), "ID");
    assert_eq!(without(&stored, MESSAGE), without(&not_here, other));
    let target = format!("/events?coordinates=30078:{}:settings", key(0xa1));
    let answer = get(pages.addr, &target).await;
    pages.see(&target, &answer, 200, &["Shown only with a token: "]);
    lacking.extend(pages.lacking);

    // kinds that are kept without their tags, and one that is not kept
    let of = |kind, level| (Selector::Kind(Kind(kind)), level);
    let rules = [of(1, Level::Meta), of(7, Level::Meta), of(6, Level::Skip)];
    let kinds = KindPolicy::new(&rules, Level::Full).unwrap();
    let store = db.store_as(&db.reader().await).await;
    let app = private(&db, query_storing(&db, store, kinds).await).await;
    let mut pages = Pages::of(app).await;
    pages.lacking = lacking;
    let none = [
        "Not measured here",
        "There is no count and no list of the events with this tag: “0 events” would say something else.",
    ];
    pages.shows("/events?kinds=7&%23t=nostr", &none).await;
    let some = [
        "There can be more events with this tag",
        "The list has those that are stored with their tags.",
    ];
    pages.shows("/events?kinds=1&%23t=nostr", &some).await;
    let others =
        ["The list has no event of this kind. It has those of the other kinds of the filter."];
    pages.shows("/events?kinds=5,6", &others).await;
    pages.end();
}

// Property: a search that finds nothing, a token that is not one and a map without a country say what was tried and what
// to do. Source of truth: a registry of three relays, and no event.
#[tokio::test]
async fn the_box_the_login_and_the_map() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let relays: Vec<world::R> = (1..=3)
        .map(|n| world::R::active(n, &format!("wss://r{n}.example"), n, "up"))
        .collect();
    world::registry(&db, &relays).await;
    let mut app = private(&db, query(&db, "bigbrotr").await).await;
    Arc::get_mut(&mut app).unwrap().installation.about.geo = true;
    let mut pages = Pages::of(app).await;

    let url = "/go?q=wss%3A%2F%2Fnowhere.example%2Fnostr%2F%3Ftoken%3D1%23top";
    let answer = asked(pages.addr, url, OPS).await;
    let rules = ["the path in its one form", "the query and the fragment go"];
    pages.see(url, &answer, 404, &rules);
    let no_id = format!("/go?q={}", "5e".repeat(32));
    let answer = asked(pages.addr, &no_id, OPS).await;
    let nothing = ["no stored event has this id, and no stored event is by this key"];
    pages.see(&no_id, &answer, 404, &nothing);

    let form = "content-type: application/x-www-form-urlencoded";
    let answer = send(pages.addr, "POST", "/login", &[form], "token=bbt_0b6").await;
    let refused = ["This token was not accepted: it is not a token of"];
    pages.see("/login", &answer, 401, &refused);

    pages
        .shows(
            "/map",
            &[
                "No relay has a country yet",
                "The census looks up an address after the relay answered on it. An address that is not in the database of the \
                 operator has no country.",
            ],
        )
        .await;
    pages.end();
}

// Property: a number that is not counted up to the last complete day is named, and a read that failed takes only its own
// part of the page. Source of truth: the headline rows that this test takes away.
#[tokio::test]
async fn the_home_page() {
    let db = world_with(&crate::home::numbers()).await;
    let gone = format!(
        "ALTER TABLE headline_log DELETE WHERE insert_day = toDate({D}) AND name IN ('events_month', 'events_day') SETTINGS mutations_sync = 1"
    );
    ch(&db, &gone).await;
    for (name, start, value) in [
        ("events_month", "2026-11-01", 11),
        ("events_day", "2026-12-08", 5_300),
    ] {
        ch(
            &db,
            &format!("INSERT INTO headline_log VALUES ({D} - 1, '{name}', '{start}', {value}, 2, 2, 0, now64(3))"),
        )
        .await;
    }
    let run = format!(
        "DELETE FROM job WHERE name = 'headline'; INSERT INTO job (name, state, checkpoint) \
         VALUES ('headline', 'done', '{{\"day\": {D}, \"written\": []}}')"
    );
    pg(&db, &run).await;
    let mut pages = Pages::of(app(&db).await).await;
    let to_come = ["the events of the months", "the events of the days"];
    pages.shows("/", &to_come).await;
    let lacking = pages.lacking;

    // a census alone reads one list of days: here that read fails
    roles(&db).await;
    ch(&db, "DROP TABLE headline_log").await;
    let checks = core(&db, Level::Skip, Relays::Discovered, Source::default()).await;
    let mut pages = Pages::of(private(&db, checks).await).await;
    pages.lacking = lacking;
    pages
        .shows(
            "/",
            &["The relays that answered in the last 30 days could not be read this time."],
        )
        .await;
    pages.end();
}

// Property: a question that cannot be asked is refused with its reason, and the numbers of a table that failed, is built
// again or has nothing in the period stand with that state. Source of truth: the numbers of `a_year`, and the states that
// this test writes.
#[tokio::test]
async fn the_pages_of_the_questions() {
    let db = a_year().await;
    let mut pages = Pages::of(app(&db).await).await;
    let target = "/stats/spot-checks?relay=wss%3A%2F%2Fnowhere.example";
    let answer = asked(pages.addr, target, OPS).await;
    pages.see(target, &answer, 404, &[]);
    assert!(answer.text().contains("nowhere.example"));
    let target = "/stats/delay?kinds=1,2,3,4,5,6,7";
    let answer = asked(pages.addr, target, OPS).await;
    pages.see(
        target,
        &answer,
        400,
        &["more than 6 kinds beside each other"],
    );
    let target = "/stats/arrival-spread?kinds=1,7";
    let answer = asked(pages.addr, target, OPS).await;
    let one = ["more than one kind: this page has a chart for each number of relays"];
    pages.see(target, &answer, 400, &one);

    // more than ten billion sats in a month
    let zaps = format!(
        "INSERT INTO zap_month (month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, self_n, \
           self_msat, recv_n, recv_msat) \
         SELECT 202609 + number, 'p', unhex(repeat('cd', 32)), {D}, 900, 17000000000000 + number * 2000000000000, \
                [21000, 1000, 2000], 0, 0, 0, 0, 0, 0, 0 FROM numbers(2)"
    );
    ch(&db, &zaps).await;
    let signers = format!(
        "INSERT INTO zap_signer_month (month, signer, ins, receipts, invalid, repeated, implausible, self_n, recv_n, unknown) \
         SELECT 202609 + number, repeat('b', 32), {D}, 900, 0, 0, 0, 0, 0, 0 FROM numbers(2)"
    );
    ch(&db, &signers).await;
    pages.shows("/stats/zaps", &["B is a billion"]).await;

    // no day after the last counted one is over
    let ahead = [
        "No period to draw.",
        ": the question names no day or month that is over.",
    ];
    pages.shows("/stats/authors?since=2026-12-10", &ahead).await;

    roles(&db).await;
    let failed = json!([{
        "table": "kind_day", "waits_for": null, "why": "memory", "reason": "there was not enough memory for it",
        "months": ["2026-03"], "since_ms": 1_796_785_200_000_i64, "tries": 3, "tried_ms": 1_796_792_820_000_i64,
        "next_ms": 4_076_008_200_000_i64
    }]);
    let says = format!(
        "UPDATE role_status SET fields = fields || jsonb_build_object('failed', '{failed}'::jsonb) WHERE role = 'maintain'"
    );
    pg(&db, &says).await;
    pages
        .shows(
            "/stats/events?period=month&since=2026-01",
            &[
                "The last count of March 2026 failed",
                "A number of that month lacks what this count was to add; those of the other months are right.",
            ],
        )
        .await;
    pg(&db, "UPDATE role_status SET fields = fields - 'failed'").await;
    let again = format!(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         SELECT 'kind_day', {D} - 1, 1, max(version), [], 'rebuilding', now64(3) FROM relay_canon"
    );
    ch(&db, &again).await;
    pages
        .shows(
            "/stats/events",
            &[
                "The numbers are being counted again",
                "UTC. Until it ends, the page has the numbers of 8 December 2026.",
            ],
        )
        .await;
    let done = again.replace("- 1, 1,", ", 1,").replace("rebuilding", "ok");
    ch(&db, &done).await;
    // no relay was collected in the months; a new process, which has kept no answer
    for table in ["coverage_month", "coverage_span", "sessions"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let lacking = pages.lacking;
    let mut pages = Pages::of(app(&db).await).await;
    pages.lacking = lacking;
    let nobody = ["No relay was collected in"];
    let months = "/stats/events?period=month&since=2026-01";
    pages.shows(months, &nobody).await;
    pages.end();
}

// Property: the seeds that the page leaves out are counted, and a rank that no key has is said so. Source of truth: a run
// of 60 keys with 24 seeds, none ranked above 80.
#[tokio::test]
async fn the_ranking_page() {
    let db = TempDb::new().await;
    let mut run = ranking(412, 60);
    run.seeds = run.keys.iter().take(24).map(|key| key.pubkey).collect();
    for key in &mut run.keys {
        key.rank = key.rank.min(80);
    }
    run.write(&db).await;
    let addr = crate::rank::serve(&db, 1 << 30, |_| {}).await;
    let mut pages = Pages {
        addr,
        lacking: Vec::new(),
    };
    pages.shows("/rank", &["and 4 more, in the JSON"]).await;
    pages
        .shows("/rank?min_rank=99", &["No key of the run has this rank."])
        .await;
    pages.end();
}

// Property: a filter that leaves no session says so, and sessions with no count of their months are no month without
// coverage. Source of truth: the sessions that this test writes.
#[tokio::test]
async fn the_page_of_a_relay() {
    let db = watched().await;
    let mut pages = Pages::of(app(&db).await).await;
    pages
        .shows(
            "/relays/wss/r1.example?view=sessions&status=refused_auth",
            &["No session of this relay is in this filter."],
        )
        .await;
    let from = DAY - 7 * 86_400;
    let session = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (978, 1, 'anon', 'req', '{{\"since\":{from},\"until\":{DAY}}}', {from}, {DAY}, \
          toDateTime64({DAY} + 60, 3), toDateTime64({DAY} + 260, 3), 'ok')"
    );
    ch(&db, &session).await;
    // the sessions are there, the first count of their months is not
    ch(
        &db,
        "ALTER TABLE derived_state DELETE WHERE tbl = 'coverage_span' SETTINGS mutations_sync = 1",
    )
    .await;
    pages
        .shows(
            "/relays/wss/r1.example?view=collection",
            &["The months are drawn after the next count."],
        )
        .await;
    pages.end();
}
