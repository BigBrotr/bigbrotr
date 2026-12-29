//! The worst that a stranger can put into an event (docs/spec/statistics.md#harm): each table is made, at the memory of
//! the smallest installation.

use std::num::NonZeroUsize;

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::Stop;
use bigbrotr_jobs::graph::{self, View};
use bigbrotr_jobs::stats::monthly;
use bigbrotr_jobs::stats::monthly::whole;
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_jobs::stats::{day, rebuild};
use bigbrotr_store::Store;
use bigbrotr_store::discover::{Arrived, Events};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::prune::{self, Action};
use bigbrotr_store::ops::rebuild as locators;
use bigbrotr_store::pg::rows::marked_day::Locator;

use crate::horizons::STATEMENT;
use crate::overlap::{MONTH, START};
use crate::rebuild::rig as whole_rig;
use crate::rig::{D, DAY, Ev, Rig, T, after, hex32};
use crate::run::{limited, memory};

/// K at `memory = "3GB"`, the smallest installation (docs/spec/statistics.md#slices).
const K: u64 = 1_200_000;

/// The relays that the installation knows, from the id 100 on.
const REGISTRY: u32 = 19_000;

/// The author who means harm.
const HARM: u8 = 0xba;

/// The address of the relay `n` of the registry.
fn url(n: &str) -> String {
    format!("concat('wss://m', toString({n}), '.io')")
}

/// The 32 bytes in hex that `n` gives.
fn some(n: &str) -> String {
    format!("lower(hex(SHA256(toString({n}))))")
}

/// Events of the author who means harm: the expressions of ClickHouse over the number of each.
struct Worst {
    /// The first byte of the author.
    author: u8,
    n: u64,
    /// How many relays gave each.
    relays: u32,
    kind: u16,
    /// Seconds after the first one.
    second: &'static str,
    tags: String,
    content: &'static str,
}

impl Worst {
    /// An event of `kind` on 2,000 relays, with `tags` and no content.
    fn one(kind: u16, tags: String) -> Worst {
        Worst {
            relays: 2_000,
            ..Worst::many(1, kind, tags)
        }
    }

    /// `n` events of `kind`, each a second after the one before, on 20 relays, with `tags` and no content.
    fn many(n: u64, kind: u16, tags: String) -> Worst {
        Worst {
            author: HARM,
            n,
            relays: 20,
            kind,
            second: "number",
            tags,
            content: "''",
        }
    }

    async fn write(&self, rig: &Rig, nth: usize) {
        let Worst {
            author,
            n,
            relays,
            kind,
            second,
            tags,
            content,
        } = self;
        let author = hex32(*author, 1);
        let from = START + 10 * DAY + 1_000 * u64::try_from(nth).unwrap();
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
             SELECT {kind}, unhex('{author}'), {from} + {second}, \
                    toFixedString(unhex({}), 32), {tags} AS tags, {content} AS content, length(content), 'full', {D} \
             FROM numbers({n}) SETTINGS max_block_size = {}, max_threads = 2",
            some(&format!("({nth}, number)")),
            if *n > 5_000 { 5_000 } else { 4 },
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {from} + {second}, toFixedString(unhex({}), 32), 100 + relay, if(relay % 2 = 0, 'live', 'req'), 0, \
                    toDateTime64({T} + 60 + relay, 3, 'UTC'), {D}, {kind} \
             FROM numbers({n}) ARRAY JOIN range({relays}) AS relay",
            some(&format!("({nth}, number)")),
        ))
        .await;
    }
}

/// The record of one author who means harm, with two notes of the month beside it: one of the same author and one of
/// another, whose counts are the source of truth. It has a registry of 19,000 relays and the memory of the smallest
/// installation.
async fn harmed() -> (Rig, Store) {
    let rig = whole_rig().await;
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network) SELECT 100 + number, {}, 'clearnet' FROM numbers({REGISTRY})",
        url("number")
    ))
    .await;
    let [own, other] = [hex32(HARM, 1), hex32(0xa1, 1)];
    rig.write(&[
        Ev::new(1, &own, START, &hex32(1, 1), D),
        Ev::new(1, &other, START, &hex32(1, 2), D),
    ])
    .await;
    // `requests` first: one of them names its notes by their place.
    let worst = [
        requests(),
        long_tags(),
        long_values(),
        one_second(),
        lists(),
    ];
    for (nth, events) in worst.iter().flatten().enumerate() {
        events.write(&rig, nth).await;
    }
    let store = limited(&rig, &memory(STATEMENT)).await;
    (rig, store)
}

fn none(faults: &[String]) {
    let faults: Vec<String> = faults
        .iter()
        .map(|f| f.chars().take(900).collect())
        .collect();
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

// Property: the pass of the day, the tables of the month, the rebuild of each locator, the discovery and the ranking end
// with every table `ok`, and each view of `bb` answers a visitor.
#[tokio::test]
async fn the_day_and_the_month_end() {
    let (rig, store) = Box::pin(harmed()).await;
    let mut faults = days(&rig, &store).await;
    faults.extend(months(&rig, &store).await);
    faults.extend(right(&rig, "the pass of the day", 2).await);
    faults.extend(others(&rig, &store).await);
    faults.extend(visits(&rig).await);
    none(&faults);
}

// Property: a rebuild of every table and the repair after a prune of the author end with every table `ok`.
#[tokio::test]
async fn a_rebuild_and_a_prune_end() {
    let (rig, store) = Box::pin(harmed()).await;
    rig.pg("DELETE FROM derived").await;
    let mut faults = again(&rig, &store).await;
    faults.extend(right(&rig, "the rebuild", 2).await);

    let action = Action::Author(key());
    let name = action.name();
    if let Err(e) = Box::pin(prune::apply(&store, action, Some(&name), false)).await {
        faults.push(format!("prune: {e}"));
    }
    faults.extend(again(&rig, &store).await);
    faults.extend(months(&rig, &store).await);
    faults.extend(right(&rig, "the prune", 1).await);
    none(&faults);
}

fn key() -> PubKey {
    PubKey(hex::decode(hex32(HARM, 1)).unwrap().try_into().unwrap())
}

/// The views that a visitor of the smallest installation can be refused, by the limit that says so: two list whole
/// events, 100 of 500 KB; the third has 2.9 million rows of one author (not built yet: #2794).
const REFUSED: [&str; 3] = ["bb_event", "bb_events_of", "bb_write_relay_span"];

/// The reads of a visitor: each view of `bb`, for the author, a relay, each kind, the event of the most bytes and
/// the one of the most tags.
async fn visits(rig: &Rig) -> Vec<String> {
    let own = hex32(HARM, 1);
    let mut reads = Vec::new();
    let columns = "SELECT table, arrayStringConcat(groupArray(name), ' ') FROM system.columns \
                   WHERE database = currentDatabase() AND startsWith(table, 'bb_') GROUP BY table ORDER BY table";
    const OF_PARAMETERS: [&str; 10] = [
        "bb_coverage",
        "bb_relay_reach",
        "bb_feed",
        "bb_tagged",
        "bb_events_of",
        "bb_sightings_of",
        "bb_event_by_id",
        "bb_presence",
        "bb_presence_of",
        "bb_help",
    ];
    for row in rig.read(columns).await {
        let mut words = row.split(' ');
        let view = words.next().unwrap();
        let columns: Vec<&str> = words.collect();
        if OF_PARAMETERS.contains(&view) {
            continue;
        }
        let of = |name: &str| columns.contains(&name);
        reads.push(format!("SELECT * FROM {view} LIMIT 100"));
        for (column, value) in [
            ("pubkey", own.as_str()),
            ("author", &own),
            ("relay", "wss://m7.io"),
        ] {
            if of(column) {
                reads.push(format!(
                    "SELECT * FROM {view} WHERE {column} = '{value}' LIMIT 100"
                ));
            }
        }
    }
    let of_author = format!("FROM events WHERE pubkey = unhex('{own}')");
    let ids = format!(
        "SELECT arrayJoin([argMax(id, byteSize(tags, content)), argMax(id, length(tags))]) AS id {of_author}"
    );
    for id in rig
        .read(&format!("SELECT lower(hex(id)) FROM ({ids})"))
        .await
    {
        let at = format!("at = toDateTime64({T} + {DAY}, 3)");
        reads.extend([
            format!("SELECT * FROM bb_event_by_id(id = '{id}')"),
            format!("SELECT * FROM bb_sightings_of(id = '{id}') LIMIT 100"),
            format!("SELECT * FROM bb_presence(relay = 'wss://m7.io', id = '{id}', {at})"),
            format!("SELECT * FROM bb_presence_of(id = '{id}', {at}) LIMIT 100"),
        ]);
    }
    let kinds = format!("SELECT DISTINCT kind {of_author} ORDER BY kind");
    for kind in rig.read(&kinds).await {
        reads.extend([
            format!("SELECT * FROM bb_events_of(author = '{own}', kinds = [{kind}]) LIMIT 100"),
            format!("SELECT * FROM bb_feed(kind = {kind}) LIMIT 100"),
        ]);
    }
    for (name, value) in [("t", "one"), ("d", "x"), ("p", &own)] {
        reads.push(format!(
            "SELECT * FROM bb_tagged(name = '{name}', value = '{value}') LIMIT 100"
        ));
    }
    reads.push("SELECT * FROM bb_relay_reach(days = 30)".to_owned());
    let mut faults = Vec::new();
    for read in reads {
        let sql = format!(
            "{read} FORMAT Null SETTINGS max_memory_usage = 268435456, max_threads = 2, max_untracked_memory = 0, \
             max_execution_time = 600"
        );
        let went = rig.db.clickhouse().query_raw(&sql).execute().await;
        if let Err(e) = went.map_err(|e| e.to_string()) {
            let view = read.split([' ', '(']).nth(3).unwrap();
            if !(REFUSED.contains(&view) && e.contains("Code: 241")) {
                faults.push(format!("{read}: {e}"));
            }
        }
    }
    faults
}

/// The runs of the day job until no day and no log waits: what failed.
async fn days(rig: &Rig, store: &Store) -> Vec<String> {
    loop {
        let run = Box::pin(day::run(rig.job_on(store), after(D), K));
        match rig.beside_collect(run).await {
            Ok(Some(report)) if report.waits && report.failed.is_empty() => {}
            Ok(Some(report)) => {
                return report
                    .failed
                    .iter()
                    .map(|f| format!("day: {f:?}"))
                    .collect();
            }
            Ok(None) => return vec!["day: another run".to_owned()],
            Err(e) => return vec![format!("day: {e}")],
        }
    }
}

/// The other jobs that read the events: the rebuild of each locator, a pass of the discovery and the ranking.
async fn others(rig: &Rig, store: &Store) -> Vec<String> {
    let mut faults = Vec::new();
    for tbl in [
        Locator::IdIndex,
        Locator::Tags,
        Locator::ByAuthor,
        Locator::ByTime,
        Locator::ByArrival,
    ] {
        let mut quiet = |_: &_| {};
        let run = Box::pin(locators::run(store, tbl, DiskFreeMin::Bytes(0), &mut quiet));
        if let Err(e) = run.await {
            faults.push(format!("locator {tbl:?}: {e}"));
        }
    }
    let arrived = Arrived {
        days: (D, D),
        epochs: None,
    };
    for source in [
        Events::RelayLists,
        Events::Contacts,
        Events::Monitors,
        Events::Links,
    ] {
        match store.arrived_of(&[source], arrived, 10_000).await {
            Err(e) => faults.push(format!("discovery {source:?}: {e}")),
            Ok(cuts) => {
                for cut in cuts {
                    if let Err(e) = store.mentions(arrived, &cut).await {
                        faults.push(format!("discovery {cut:?}: {e}"));
                    }
                }
            }
        }
    }
    let (nodes, edges) = (1_000_000, 1_000_000);
    let view = View {
        seeds: vec![key()],
        publish: None,
        bound: 4 * edges + 24 * nodes,
        threads: NonZeroUsize::MIN,
        stop: Stop::RUN,
    };
    let session = Session::open(rig.job()).await.unwrap();
    let cut = D.try_into().unwrap();
    let run = Box::pin(graph::run(rig.job_on(store), &session, &view, cut, K));
    match rig.beside_collect(run).await {
        Ok(_) => {}
        Err(e) => faults.push(format!("rank: {e}")),
    }
    faults
}

/// The rebuild of each table that asks for one: what failed.
async fn again(rig: &Rig, store: &Store) -> Vec<String> {
    let run = Box::pin(rebuild::trigger(rig.job_on(store), after(D), K));
    match rig.beside_collect(run).await {
        Ok(report) => report
            .iter()
            .flat_map(|r| &r.failed)
            .map(|f| format!("rebuild: {f:?}"))
            .collect(),
        Err(e) => vec![format!("rebuild: {e}")],
    }
}

/// The tables of the month end: what failed.
async fn months(rig: &Rig, store: &Store) -> Vec<String> {
    let mut faults = Vec::new();
    let session = Session::open(rig.job()).await.unwrap();
    let tables = monthly::tables().unwrap();
    let run = Box::pin(monthly::run(rig.job_on(store), &session, &tables, MONTH, K));
    match rig.beside_collect(run).await {
        Ok(ran) => faults.extend(ran.failed.iter().map(|f| format!("month: {f:?}"))),
        Err(e) => faults.push(format!("month: {e}")),
    }
    for table in whole::TABLES {
        let run = Box::pin(whole::run(rig.job_on(store), &session, table, &[], K));
        if let Err(e) = rig.beside_collect(run).await {
            faults.push(format!("{}: {e}", table.name));
        }
    }
    faults
}

/// What is wrong `after` a step: a table that is not `ok`, or a count of the `notes`.
async fn right(rig: &Rig, after: &str, notes: u64) -> Vec<String> {
    let sql = "SELECT coalesce(string_agg(tbl || ' ' || state, ', '), '') FROM derived WHERE state != 'ok'";
    let bad: String = rig.db.postgres().query_one(sql, &[]).await.unwrap().get(0);
    let mut faults = Vec::new();
    if !bad.is_empty() {
        faults.push(format!("after {after}: {bad}"));
    }
    if notes == 2 {
        // A row for each relay of the 151 lists of 19,000, and one for each list; the list of the long values has one
        // relay that is no URL and one with a marker that is no marker.
        let rows = "SELECT count(), uniqExact(list) FROM write_relay_span FINAL";
        let found = rig.read(rows).await;
        if found != ["2869153 152"] {
            faults.push(format!(
                "after {after}: the rows and the lists are {found:?}"
            ));
        }
    }
    let day = format!("toDate(toDateTime({START}))");
    for (what, sql) in [
        (
            "kind_day",
            format!("SELECT sum(n) FROM kind_day FINAL WHERE kind = 1 AND day = {day}"),
        ),
        (
            "relay_day",
            format!("SELECT sum(n) FROM relay_day FINAL WHERE relay = 1 AND day = {day}"),
        ),
        (
            "seen_only_here",
            "SELECT sum(n) FROM seen_only_here WHERE relay = 1".to_owned(),
        ),
    ] {
        let found = rig.read(&sql).await;
        // A count of a day keeps what a prune took, and a month is counted from the record.
        let notes = if what == "seen_only_here" { notes } else { 2 };
        if found != [notes.to_string()] {
            faults.push(format!("after {after}: {what} has {found:?}, not {notes}"));
        }
    }
    faults
}

/// The tags `[name, value]`, one for each number of `range(n)`, `i`.
fn tags(n: u64, name: &str, value: &str) -> String {
    format!("arrayMap(i -> ['{name}', {value}], range({n}))")
}

fn requests() -> Vec<Worst> {
    let addresses = format!("concat('30023:', {}, ':x')", some("(number, i)"));
    vec![
        // To vanish from every relay of the registry, by name, and from one of them 10,000 times.
        Worst::many(20, 62, tags(REGISTRY.into(), "relay", &url("i"))),
        Worst::one(62, tags(10_000, "relay", &url("7"))),
        // Each from other relays.
        Worst::many(20, 62, tags(18_000, "relay", &url("(i + 1000 + number)"))),
        Worst::one(5, tags(7_000, "e", &some("(number, i)"))),
        Worst::one(5, tags(6_000, "a", &addresses)),
        // Of the notes below, and of one id 7,000 times.
        Worst::one(5, tags(7_000, "e", &some("(6, i)"))),
        Worst {
            relays: 2,
            ..Worst::many(1_000, 1, "[]".to_owned())
        },
        Worst::one(5, tags(7_000, "e", &some("'one'"))),
    ]
}

fn lists() -> Vec<Worst> {
    vec![
        Worst::many(100, 3, tags(7_000, "p", &some("(number, i)"))),
        Worst::one(10_002, tags(REGISTRY.into(), "r", &url("i"))),
        Worst::many(
            150,
            10_002,
            tags(REGISTRY.into(), "r", &url("((i + number * 127) % 38000)")),
        ),
    ]
}

fn long_tags() -> Vec<Worst> {
    let mut worst = Vec::new();
    let named = format!(
        "arrayMap(i -> ['e', {}, {}], range(5500))",
        some("i"),
        url("i")
    );
    for kind in [1, 7, 1984] {
        worst.extend([
            Worst::one(kind, tags(7_000, "e", &some("(number, i)"))),
            Worst::one(kind, tags(7_000, "p", &some("(number, i)"))),
            Worst::one(kind, tags(37_000, "t", "toString(i + number * 37000)")),
            Worst::one(kind, tags(37_000, "t", "'one'")),
            Worst::one(
                kind,
                "arrayMap(i -> emptyArrayString(), range(170000))".to_owned(),
            ),
            Worst::one(kind, "arrayMap(i -> [''], range(100000))".to_owned()),
            Worst::one(kind, named.clone()),
        ]);
    }
    worst.extend([
        Worst::many(100, 1, tags(7_000, "p", &some("(number, i)"))),
        Worst::one(1, tags(30_000, "imeta", "'m a/b'")),
        Worst::one(1, tags(25_000, "client", "toString(i)")),
        Worst::one(1, tags(7_000, "q", &some("(number, i)"))),
    ]);
    worst
}

/// Zaps, and texts as long as an event in each place that a table reads.
fn long_values() -> Vec<Worst> {
    let zap = |request: &str| {
        let (p, e) = (some("1"), some("2"));
        format!(
            "[['p', {p}], ['e', {e}], ['bolt11', 'lnbc10u1p3unwfusp5t9r3yymhpfqculx78u027lxspgxcr2n2987mx2j55nnfs95nxnzqpp5jmrh92'], \
              ['description', {request}]]"
        )
    };
    let of_tags = format!(
        "concat('{{\"kind\":9734,\"pubkey\":\"', {}, '\",\"content\":\"\",\"tags\":[', \
         arrayStringConcat(arrayMap(i -> concat('[\"p\",\"', {}, '\"]'), range(7000)), ','), ']}}')",
        some("number"),
        some("i")
    );
    let content = |kind, content| Worst {
        content,
        ..Worst::one(kind, "[]".to_owned())
    };
    let long = "concat(toString(number), repeat('d', 500000))";
    // Several of them in one event.
    let part = "concat(toString(number), repeat('d', 100000))";
    let own = hex32(HARM, 1);
    vec![
        Worst::one(9735, tags(7_000, "p", &some("(number, i)"))),
        Worst::one(9735, tags(7_000, "e", &some("(number, i)"))),
        Worst::one(9735, zap(&of_tags)),
        Worst::one(9735, zap("repeat('[', 500000)")),
        Worst::one(9735, zap("repeat('{\"a\":', 100000)")),
        Worst::one(9735, zap("repeat('x', 500000)")),
        content(1, "repeat('#a ', 170000)"),
        content(1, "repeat('\\0', 500000)"),
        content(0, "concat('{\"name\":\"', repeat('n', 500000), '\"}')"),
        content(0, "concat('{\"nip05\":\"a@', repeat('n', 500000), '\"}')"),
        // An address as long as an event, and the request to delete it.
        Worst::one(30_023, format!("[['d', {long}]]")),
        Worst::one(
            5,
            format!("[['a', concat('30023:', '{own}', ':', {long})]]"),
        ),
        Worst::one(30_023, "[['d', repeat('d', 500000)]]".to_owned()),
        Worst::one(
            1,
            format!(
                "[['t', {part}], ['e', {part}], ['p', {part}], ['q', {part}], ['client', {part}]]"
            ),
        ),
        Worst::one(
            1,
            format!("[['expiration', {part}], ['r', {part}], ['proxy', '', {part}]]"),
        ),
        Worst::one(
            10_002,
            format!("[['r', concat('wss://', {part})], ['r', 'wss://a.io', {part}]]"),
        ),
    ]
}

/// Of an author of their own: `month_events` holds the relays of the list in force beside each event of its author, so
/// so many events under a list of 19,000 relays end, but in many small slices (not built yet: #2794).
fn one_second() -> Vec<Worst> {
    let author = 0xbb;
    vec![
        Worst {
            author,
            second: "0",
            relays: 2,
            ..Worst::many(20_000, 1, "[]".to_owned())
        },
        // The versions of one address.
        Worst {
            author,
            relays: 2,
            second: "number % 1000",
            ..Worst::many(10_000, 30_023, "[['d', 'x']]".to_owned())
        },
    ]
}
