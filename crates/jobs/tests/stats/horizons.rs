//! The horizons of `retention` as the monthly tables read them (docs/spec/data.md#views, "Helper views"): what they say, and
//! what they cost with relays that drop many kinds.

use bigbrotr_jobs::stats::monthly::Run;
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::coverage::{Count, denominators};

use crate::coverage::config;
use crate::month::TABLES;
use crate::overlap::{MONTH, START, monthly_rows, table};
use crate::rig::{self, D, DAY, Rig, T};
use crate::run::{limited, memory, sent};

/// The highest kind.
const LAST: u16 = u16::MAX;

/// The runs of `retention.skipped` that leave the kind `kind` alone.
fn alone(kind: u16) -> String {
    let below = kind.checked_sub(1).map(|last| format!("(0, {last})"));
    let above = kind
        .checked_add(1)
        .map(|first| format!("({first}, {LAST})"));
    let runs: Vec<String> = below.into_iter().chain(above).collect();
    format!("[{}]", runs.join(", "))
}

// Property: the last horizon above an event, of every audit and of the authenticated ones, and the times of all of them,
// are the same through the views of the horizons and by the rows of `retention`, at each end of a horizon and beside it:
// with lists that name kinds alone, runs and the first and the last kind, two addresses of one relay, a horizon after
// the last insert day, one that a later one covers and one that it does not. Source of truth: the join of each point with
// each row of `retention`, by the rule of docs/spec/data.md#transitions.
#[tokio::test]
async fn the_views_say_the_rows() {
    let rig = Rig::new().await;
    let lists = [
        "[]".to_owned(),
        "[(4, 4)]".to_owned(),
        "[(1, 1), (4, 7)]".to_owned(),
        "[(0, 0), (7, 65535)]".to_owned(),
        alone(0),
        alone(1),
        alone(7),
        alone(LAST),
    ];
    let h = |of: &str| format!("cityHash64('{of}', number)");
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
         SELECT 1 + {} % 5, toDateTime64({T} + {} % (20 * {DAY}), 3, 'UTC'), number, if({} % 12 = 0, 'auth', 'anon'), \
                {START} + [0, 0, 0, 5, 9][1 + {} % 5] * {DAY} AS t_from, t_from + 1 + {} % (15 * {DAY}), 1, \
                CAST([{}], 'Array(Array(Tuple(UInt16, UInt16)))')[1 + {} % {}] \
         FROM numbers(300)",
        h("relay"),
        h("at"),
        h("access"),
        h("from"),
        h("min"),
        lists.join(", "),
        h("list"),
        lists.len(),
    ))
    .await;
    // The ends of each horizon and the seconds beside them, for each kind at an end of a run, on each relay and on one
    // with no horizon.
    let points = format!(
        "SELECT r, k, ca FROM (SELECT DISTINCT arrayJoin([t_from, toUInt64(t_min - 1), t_min]) AS ca FROM retention) AS c \
         CROSS JOIN (SELECT arrayJoin([1, 2, 4, 5, 9]) AS r) AS relays \
         CROSS JOIN (SELECT toUInt16(arrayJoin([0, 1, 2, 3, 4, 5, 7, 8, 65534, 65535])) AS k) AS kinds \
         WHERE ca BETWEEN {a} AND {b}",
        a = START + 2 * DAY,
        b = START + 12 * DAY
    );
    let of = format!(
        "a = {}, b = {}, d = {}",
        START + 2 * DAY,
        START + 12 * DAY,
        D + 15
    );
    let found = rig
        .read(&format!(
            "WITH points AS ({points}), \
             said AS (SELECT p.r AS r, p.k AS k, p.ca AS ca, toUnixTimestamp64Milli(s.last) AS last, \
                             toUnixTimestamp64Milli(s.last_auth) AS last_auth, \
                             arraySort(arrayMap(x -> toUnixTimestamp64Milli(x.1), arrayFilter(x -> x.2 <= p.ca AND p.ca < x.3, t.rows))) AS times \
                      FROM points AS p \
                      ASOF LEFT JOIN horizon_kinds({of}) AS q ON q.r = p.r AND q.k_from <= p.k \
                      ASOF LEFT JOIN horizon_steps({of}) AS s ON s.r = p.r AND s.k_from = q.k_from AND s.t_from <= p.ca \
                      LEFT JOIN (SELECT r, k_from, groupArray((at, t_from, t_min, auth)) AS rows \
                                 FROM horizon_ranges({of}, every = 1) GROUP BY r, k_from) AS t \
                        ON t.r = p.r AND t.k_from = q.k_from), \
             direct AS (SELECT p.r AS r, p.k AS k, p.ca AS ca, max(toUnixTimestamp64Milli(h.at)) AS last, \
                               maxIf(toUnixTimestamp64Milli(h.at), h.access = 'auth') AS last_auth, \
                               arraySort(groupArray(toUnixTimestamp64Milli(h.at))) AS times \
                        FROM points AS p CROSS JOIN retention AS h \
                        WHERE if(h.relay = 3, 1, h.relay) = p.r AND h.t_from <= p.ca AND p.ca < h.t_min \
                          AND h.ins <= {day} AND NOT arrayExists(x -> x.1 <= p.k AND p.k <= x.2, h.skipped) \
                        GROUP BY r, k, ca) \
             SELECT count() > 5000, countIf(d.last > 0) > 1000, countIf(d.last > 0 AND d.last_auth = 0) > 1000, countIf(d.last_auth > 0) > 1000, \
                    countIf(length(d.times) > 1) > 1000, countIf((s.last, s.last_auth, s.times) != (d.last, d.last_auth, d.times)) \
             FROM said AS s LEFT JOIN direct AS d ON d.r = s.r AND d.k = s.k AND d.ca = s.ca",
            day = D + 15
        ))
        .await;
    assert_eq!(found, ["1 1 1 1 1 0"]);
}

/// The relays, the kinds that each drops and the audits of a month of the test below.
const RELAYS: u32 = 200;
const KINDS: u32 = 20;
const AUDITS: u32 = 30;

/// A statement of a job at `memory = "3GB"`, the smallest installation: a third of the part of ClickHouse
/// (docs/spec/config.md#shares), bytes.
pub(crate) const STATEMENT: u64 = 454 << 20;

/// A month of 40,000 events of `KINDS` kinds, each on five of `RELAYS` relays, whose audits found every day another
/// horizon of the whole relay and, with `by_kind`, one of each kind; each day the row of the whole relay leaves out other
/// kinds. A twentieth of the 500 authors asked every relay to vanish, after it gave their events.
async fn drops(by_kind: bool) -> Rig {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D, "ok").await;
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network) SELECT 100 + number, concat('wss://d', toString(number), '.example'), 'clearnet' \
         FROM numbers({RELAYS})"
    ))
    .await;
    let event = format!(
        "{START} + number * 64 AS created_at, sipHash128(number) || sipHash128(number + 1) AS id, \
         toUInt16(1000 + number % {KINDS}) AS kind FROM numbers(40000)"
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT kind, toFixedString(toString(cityHash64(id) % 500), 32), created_at, id, 'full', {D} FROM (SELECT {event})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 100 + (cityHash64(id) + n * 37) % {RELAYS}, 'live', 0, toDateTime64({T}, 3, 'UTC'), {D}, kind \
         FROM (SELECT {event}) ARRAY JOIN range(5) AS n"
    ))
    .await;
    let request = format!(
        "toFixedString(toString(number), 32) AS author, {START} + 29 * {DAY} AS at, \
         sipHash128('v', number) || sipHash128(number) AS request FROM numbers(25)"
    );
    for sql in [
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
             SELECT 'v', substring(author, 1, 32), author, '', at, (at, request) FROM (SELECT {request})"
        ),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 62, author, at, request, 'full', {D} FROM (SELECT {request})"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT at, request, 100 + r, 'live', 0, toDateTime64({T} + 7200, 3, 'UTC'), {D}, 62 \
             FROM (SELECT {request}) ARRAY JOIN range({RELAYS}) AS r"
        ),
    ] {
        rig.ch(&sql).await;
    }
    let audits = format!(
        "SELECT 100 + number % {RELAYS} AS relay, intDiv(number, {RELAYS}) AS i, \
                toDateTime64({T} + i * 600 + relay, 3, 'UTC') AS at, number + 1 AS session \
         FROM numbers({RELAYS} * {AUDITS})"
    );
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) \
         SELECT session, relay, 'anon', 'neg', {START}, {START} + 30 * {DAY}, at - 5, at, 'ok', 1000 FROM ({audits})"
    ))
    .await;
    // Of each kind but one a day.
    let kinds =
        format!("arrayFilter(k -> k != 1000 + (i + relay) % {KINDS}, range(1000, 1000 + {KINDS}))");
    let whole = if by_kind {
        format!("arrayMap(k -> (toUInt16(k), toUInt16(k)), {kinds})")
    } else {
        "[]".to_owned()
    };
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
         SELECT relay, at, session, 'anon', {START}, {START} + (i + 1) * 3600, 1, {whole} FROM ({audits})"
    ))
    .await;
    if by_kind {
        rig.ch(&format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
             SELECT relay, at, session, 'anon', {START}, {START} + (i + 1) * 43200 + k, 1, \
                    [(0, toUInt16(k - 1)), (toUInt16(k + 1), {LAST})] \
             FROM ({audits}) ARRAY JOIN {kinds} AS k"
        ))
        .await;
    }
    rig
}

/// The most memory that one statement of the kind `kind` held.
async fn most(rig: &Rig, kind: &str) -> u64 {
    sent(rig, kind, 1).await;
    let peak = format!(
        "SELECT max(memory_usage) FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
         AND match(query_id, '^bulk:[^:]+:{kind}[.][0-9a-f]{{16}}$')"
    );
    let peak: Vec<u64> = rig.db.query_log(&peak, 1).await;
    peak[0]
}

// Property: the monthly tables of a month in which 200 relays drop 20 kinds each, with 30 audits a relay, are made at the
// memory of the smallest installation with no statement cut in two, and what a pair of an event and a relay carries does
// not grow with the kinds: the fill holds no more than twice what it holds with a horizon of the whole relay alone.
// Source of truth: `system.query_log`.
#[tokio::test]
async fn relays_that_drop_kinds_fit() {
    let mut held = Vec::new();
    for by_kind in [false, true] {
        let rig = drops(by_kind).await;
        let store = limited(&rig, &memory(STATEMENT)).await;
        let session = Session::open(rig.job()).await.unwrap();
        for name in &TABLES[..3] {
            let ran = rig::month(rig.job_on(&store), &session, table(name), MONTH, 1_200_000).await;
            assert!(matches!(ran.unwrap(), Some(Run::Done { .. })), "{name}");
        }
        for kind in ["month_events", "absence_pairs", "deletion_compliance"] {
            let all = sent(&rig, kind, 1).await;
            assert!(all.iter().all(|s| s.code == 0), "{kind}: {all:?}");
            let rows: u64 = all.iter().map(|s| s.rows).sum();
            assert!(rows > 100, "{kind}: {rows} rows");
            held.push((by_kind, kind, most(&rig, kind).await));
        }
    }
    eprintln!("{held:?}");
    let (whole, kinds) = held.split_at(3);
    for ((_, kind, before), (_, _, now)) in whole.iter().zip(kinds) {
        assert!(
            *now <= 2 * before,
            "{kind}: {now} B, {before} B with no kind"
        );
    }
}

/// One read of the smallest installation (docs/spec/flow.md#reader-limits), bytes.
const READ: u64 = 256 << 20;

// Property: the denominators of the last 12 months, the range of an answer that names none, are read at the memory of the
// smallest installation when 50 relays drop 20 kinds each, with a horizon of each kind on each of 30 days. The relays
// covered every month, but for these kinds in the one of the audits, where the horizon of each takes 12 days. Source of
// truth: the counts by hand.
#[tokio::test]
async fn denominators_with_dropped_kinds_fit() {
    const OF: u32 = 50;
    let rig = Rig::new().await;
    let since = START - 335 * DAY;
    config(&rig, since, since, r#"{"default":"full"}"#).await;
    for sql in [
        format!(
            "INSERT INTO relays (id, url, network) SELECT 100 + number, concat('wss://d', toString(number), '.example'), 'clearnet' \
             FROM numbers({OF})"
        ),
        format!(
            "INSERT INTO relay_day (relay, day, ins, n) SELECT 100 + number, toDate(toDateTime({since}) - 86400), {D}, 1 FROM numbers({OF})"
        ),
        format!(
            "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) \
             SELECT number + 1, 100 + number, 'anon', 'neg', {since}, {START} + 30 * {DAY}, \
                    toDateTime64({T} + 60, 3, 'UTC'), toDateTime64({T} + 120, 3, 'UTC'), 'ok', 1000 FROM numbers({OF})"
        ),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
             SELECT 100 + r, toDateTime64({T} + i * 600, 3, 'UTC'), 1000 + i * {OF} + r, 'anon', {START}, \
                    {START} + if(k = 0, 3600, 12 * {DAY}), 1, \
                    if(k = 0, arrayMap(x -> (toUInt16(1000 + x), toUInt16(1000 + x)), range(1, {KINDS} + 1)), \
                       [(0, toUInt16(1000 + k - 1)), (toUInt16(1000 + k + 1), {LAST})]) \
             FROM (SELECT number % {OF} AS r, intDiv(number, {OF}) AS i FROM numbers({OF} * {AUDITS})) \
             ARRAY JOIN range({KINDS} + 1) AS k"
        ),
    ] {
        rig.ch(&sql).await;
    }
    let store = limited(&rig, &memory(READ)).await;
    let months: Vec<u32> = std::iter::once(202_512).chain(202_601..=MONTH).collect();
    let counts: Vec<Count> = (months.iter())
        .flat_map(|month| [(*month, None), (*month, Some(1)), (*month, Some(1_001))])
        .collect();
    let found = denominators(&store, &counts, u16::try_from(D).unwrap()).await;
    let found = found.unwrap();
    for (month, kind) in counts {
        let of = found[&(month, kind)];
        let lost = month == MONTH && kind != Some(1);
        let covered = if lost { 0 } else { OF.into() };
        assert_eq!(
            (of.relays_collected, of.relays_covered),
            (OF.into(), covered),
            "{month} {kind:?}"
        );
    }
}
