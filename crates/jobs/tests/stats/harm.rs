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
use bigbrotr_store::canon::{self, Change};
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
    /// `n` events of `kind`, each a second after the one before, on 300 relays, with `tags` and no content.
    fn new(n: u64, kind: u16, tags: String) -> Worst {
        Worst {
            n,
            relays: 300,
            kind,
            second: "number",
            tags,
            content: "''",
        }
    }

    async fn write(&self, rig: &Rig, nth: usize) {
        let Worst {
            n,
            relays,
            kind,
            second,
            tags,
            content,
        } = self;
        let author = hex32(HARM, 1);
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

// Property of each test here: with the worst events of one author in the record, a registry of 19,000 relays and the
// memory of the smallest installation, every step that maintain takes ends with every table `ok`: the pass of the day, the
// tables of the month, the locators, the discovery, the ranking, another relay map, a rebuild of every table and a prune
// of the author. Each view of `bb` answers a visitor. Source of truth: two notes of the month, one of the same author and
// one of another, whose counts are written here.

async fn harms_nothing(worst: &[Worst]) {
    harms_nothing_and(worst, &[]).await;
}

/// The same, and each statement of `also` has its answer until the prune.
async fn harms_nothing_and(worst: &[Worst], also: &[(&str, &str)]) {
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
    for (nth, events) in worst.iter().enumerate() {
        events.write(&rig, nth).await;
    }
    let store = limited(&rig, &memory(STATEMENT)).await;
    let mut faults: Vec<String> = Vec::new();
    faults.extend(days(&rig, &store).await);
    faults.extend(months(&rig, &store).await);
    faults.extend(right(&rig, "the pass of the day", 2, also).await);
    faults.extend(visits(&rig).await);
    faults.extend(others(&rig, &store).await);

    // Another relay map: the relay 108 is one with 107.
    let change = Change {
        relay: 108,
        canonical: 107,
        since_ms: 0,
    };
    canon::reload(rig.db.store(), &[change], "operator", 1)
        .await
        .unwrap();
    faults.extend(again(&rig, &store).await);
    faults.extend(right(&rig, "the relay map", 2, also).await);

    rig.pg("DELETE FROM derived").await;
    faults.extend(again(&rig, &store).await);
    faults.extend(right(&rig, "the rebuild", 2, also).await);

    let key = hex::decode(&own).unwrap().try_into().unwrap();
    let action = Action::Author(PubKey(key));
    let name = action.name();
    if let Err(e) = Box::pin(prune::apply(&store, action, Some(&name), false)).await {
        faults.push(format!("prune: {e}"));
    }
    faults.extend(again(&rig, &store).await);
    faults.extend(right(&rig, "the prune", 1, &[]).await);
    let faults: Vec<String> = faults
        .iter()
        .map(|f| f.chars().take(900).collect())
        .collect();
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

/// The views that list whole events: 100 of 500 KB do not fit a visitor of the smallest installation, and the limit says
/// so.
const OF_WHOLE_EVENTS: [&str; 2] = ["bb_event", "bb_events_of"];

/// The reads of a visitor: each view of `bb`, for the author, the relays and an event of each kind.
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
    let ids = format!(
        "SELECT kind, lower(hex(max(id))) FROM events WHERE pubkey = unhex('{own}') GROUP BY kind, length(tags) ORDER BY kind"
    );
    for row in rig.read(&ids).await {
        let (kind, id) = row.split_once(' ').unwrap();
        for read in [
            format!("bb_event_by_id(id = '{id}')"),
            format!("bb_sightings_of(id = '{id}')"),
            format!(
                "bb_presence(relay = 'wss://m7.io', id = '{id}', at = toDateTime64({T} + {DAY}, 3))"
            ),
            format!("bb_presence_of(id = '{id}', at = toDateTime64({T} + {DAY}, 3))"),
            format!("bb_events_of(author = '{own}', kinds = [{kind}])"),
            format!("bb_feed(kind = {kind})"),
        ] {
            reads.push(format!("SELECT * FROM {read} LIMIT 100"));
        }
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
            if !(OF_WHOLE_EVENTS.contains(&view) && e.contains("Code: 241")) {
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
        days: (D.try_into().unwrap(), D.try_into().unwrap()),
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
        seeds: vec![PubKey(
            hex::decode(hex32(HARM, 1)).unwrap().try_into().unwrap(),
        )],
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

/// The rebuild of each table that asks for one, and the tables of the month after it: what failed.
async fn again(rig: &Rig, store: &Store) -> Vec<String> {
    let run = Box::pin(rebuild::trigger(rig.job_on(store), after(D), K));
    let mut faults: Vec<String> = match rig.beside_collect(run).await {
        Ok(Some(report)) => report
            .failed
            .iter()
            .map(|f| format!("rebuild: {f:?}"))
            .collect(),
        Ok(None) => Vec::new(),
        Err(e) => vec![format!("rebuild: {e}")],
    };
    faults.extend(months(rig, store).await);
    faults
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

/// What is wrong `after` a step: a table that is not `ok`, a count of the `notes`, or an answer of `also`.
async fn right(rig: &Rig, after: &str, notes: u64, also: &[(&str, &str)]) -> Vec<String> {
    let sql = "SELECT coalesce(string_agg(tbl || ' ' || state, ', '), '') FROM derived WHERE state != 'ok'";
    let bad: String = rig.db.postgres().query_one(sql, &[]).await.unwrap().get(0);
    let mut faults = Vec::new();
    if !bad.is_empty() {
        faults.push(format!("after {after}: {bad}"));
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
            "overlap",
            "SELECT sum(n) FROM overlap WHERE r1 = 1 AND r2 = 1".to_owned(),
        ),
    ] {
        let found = rig.read(&sql).await;
        // A count of a day keeps what a prune took, and a month is counted from the record.
        let notes = if what == "overlap" { notes } else { 2 };
        if found != [notes.to_string()] {
            faults.push(format!("after {after}: {what} has {found:?}, not {notes}"));
        }
    }
    for (sql, answer) in also {
        let found = rig.read(sql).await;
        if found != [*answer] {
            faults.push(format!("after {after}: {found:?}, not {answer}: {sql}"));
        }
    }
    faults
}

/// The tags `[name, value]`, one for each number of `range(n)`, `i`.
fn tags(n: u64, name: &str, value: &str) -> String {
    format!("arrayMap(i -> ['{name}', {value}], range({n}))")
}

#[tokio::test]
async fn requests() {
    let addresses = format!("concat('30023:', {}, ':x')", some("(number, i)"));
    harms_nothing(&[
        // To vanish from every relay of the registry, by name, and from one of them 10,000 times.
        Worst::new(3, 62, tags(REGISTRY.into(), "relay", &url("i"))),
        Worst::new(1, 62, tags(10_000, "relay", &url("7"))),
        // Each from other relays.
        Worst::new(3, 62, tags(18_000, "relay", &url("(i + 1000 + number)"))),
        Worst::new(2, 5, tags(7_000, "e", &some("(number, i)"))),
        Worst::new(2, 5, tags(6_000, "a", &addresses)),
        // Of the notes below, and of one id 7,000 times.
        Worst::new(2, 5, tags(7_000, "e", &some("(6, i)"))),
        Worst {
            relays: 3,
            ..Worst::new(7_000, 1, "[]".to_owned())
        },
        Worst::new(1, 5, tags(7_000, "e", &some("'one'"))),
    ])
    .await;
}

// The 101 lists of relays have a row for each of their 19,000 relays and one for themselves, and only the last list has no
// end.
#[tokio::test]
async fn lists() {
    let rows = "SELECT count(), uniqExact(list), countIf(t_to = 18446744073709551615) FROM write_relay_span FINAL";
    let worst = [
        Worst::new(100, 3, tags(7_000, "p", &some("(number, i)"))),
        Worst::new(1, 10_002, tags(REGISTRY.into(), "r", &url("i"))),
        Worst::new(
            100,
            10_002,
            tags(REGISTRY.into(), "r", &url("((i + number * 190) % 38000)")),
        ),
    ];
    harms_nothing_and(&worst, &[(rows, "1919101 101 19001")]).await;
}

#[tokio::test]
async fn long_tags() {
    let mut worst = Vec::new();
    let named = format!(
        "arrayMap(i -> ['e', {}, {}], range(5500))",
        some("i"),
        url("i")
    );
    for kind in [1, 7, 1984] {
        worst.extend([
            Worst::new(2, kind, tags(7_000, "e", &some("(number, i)"))),
            Worst::new(2, kind, tags(7_000, "p", &some("(number, i)"))),
            Worst::new(2, kind, tags(37_000, "t", "toString(i + number * 37000)")),
            Worst::new(2, kind, tags(37_000, "t", "'one'")),
            Worst::new(
                2,
                kind,
                "arrayMap(i -> emptyArrayString(), range(170000))".to_owned(),
            ),
            Worst::new(2, kind, "arrayMap(i -> [''], range(100000))".to_owned()),
            Worst::new(2, kind, named.clone()),
        ]);
    }
    worst.extend([
        Worst::new(100, 1, tags(7_000, "p", &some("(number, i)"))),
        Worst::new(2, 1, tags(30_000, "imeta", "'m a/b'")),
        Worst::new(2, 1, tags(25_000, "client", "toString(i)")),
        Worst::new(2, 1, tags(7_000, "q", &some("(number, i)"))),
    ]);
    harms_nothing(&worst).await;
}

#[tokio::test]
async fn zaps_and_long_values() {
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
        ..Worst::new(2, kind, "[]".to_owned())
    };
    let long = "concat(toString(number), repeat('d', 500000))";
    // Several of them in one event.
    let part = "concat(toString(number), repeat('d', 100000))";
    let own = hex32(HARM, 1);
    harms_nothing(&[
        Worst::new(2, 9735, tags(7_000, "p", &some("(number, i)"))),
        Worst::new(2, 9735, tags(7_000, "e", &some("(number, i)"))),
        Worst::new(2, 9735, zap(&of_tags)),
        Worst::new(2, 9735, zap("repeat('[', 500000)")),
        Worst::new(2, 9735, zap("repeat('{\"a\":', 100000)")),
        Worst::new(2, 9735, zap("repeat('x', 500000)")),
        content(1, "repeat('#a ', 170000)"),
        content(1, "repeat('\\0', 500000)"),
        content(0, "concat('{\"name\":\"', repeat('n', 500000), '\"}')"),
        content(0, "concat('{\"nip05\":\"a@', repeat('n', 500000), '\"}')"),
        // An address as long as an event, new each time and with versions.
        Worst::new(2, 30_023, format!("[['d', {long}]]")),
        Worst::new(2, 30_023, "[['d', repeat('d', 500000)]]".to_owned()),
        Worst::new(
            2,
            5,
            format!("[['a', concat('30023:', '{own}', ':', {long})]]"),
        ),
        Worst::new(
            2,
            1,
            format!(
                "[['t', {part}], ['e', {part}], ['p', {part}], ['q', {part}], ['client', {part}]]"
            ),
        ),
        Worst::new(
            2,
            1,
            format!("[['expiration', {part}], ['r', {part}], ['proxy', '', {part}]]"),
        ),
        Worst::new(
            2,
            10_002,
            format!("[['r', concat('wss://', {part})], ['r', 'wss://a.io', {part}]]"),
        ),
    ])
    .await;
}

#[tokio::test]
async fn one_second() {
    harms_nothing(&[
        Worst {
            second: "0",
            relays: 2,
            ..Worst::new(100_000, 1, "[]".to_owned())
        },
        // The versions of one address.
        Worst {
            relays: 2,
            second: "number % 1000",
            ..Worst::new(10_000, 30_023, "[['d', 'x']]".to_owned())
        },
    ])
    .await;
}
