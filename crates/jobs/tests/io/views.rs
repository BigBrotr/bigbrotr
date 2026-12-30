//! The statistics, coverage and current-state views of `bb` (docs/spec/data.md#views) after the jobs that fill their
//! tables: on ClickHouse as the user `reader`, and in DuckDB with `views.sql` over the export of the same record. Each
//! expected answer is a query of this file over the raw record, or rows written here.

use std::path::Path;

use bigbrotr_core::kinds::{self, Line};
use bigbrotr_jobs::stats::monthly;
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::coverage;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::{LOCATORS, rebuild};

use crate::fixture::{Dir, command, duckdb, export_at, rows, sorted};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, hex32};

/// The first second of 2026-11 and of 2026-12.
pub(crate) const NOV: u64 = 1_793_491_200;
pub(crate) const DEC: u64 = 1_796_083_200;
/// The last insert day of the job, 2026-12-10, and its first second.
pub(crate) const LAST: i32 = D + 1;
pub(crate) const NEXT: u64 = T + DAY;
/// The cut as the views show it.
pub(crate) const AS_OF: &str = "2026-12-10";
/// A relay that only an import names.
const C: &str = "wss://c.example";
/// The ids of the marks: one with a last byte of zero.
const ZERO_ID: u64 = 0x100;

pub(crate) fn author(n: u8) -> String {
    hex32(0xa0 + n, u64::from(n))
}

pub(crate) fn id(n: u64) -> String {
    hex32(0x10 + u8::try_from(n % 7).unwrap(), n)
}

/// The events of the record. The author 1 is `a`, 2 is `b`, and so on; an event with no other word came live from the
/// relay `A` on the insert day `D`.
pub(crate) fn events() -> Vec<Ev> {
    let [a, b, v, w, gift] = [1, 2, 3, 4, 5].map(author);
    let ev = |kind: u16, author: &str, at: u64, n: u64| Ev::new(kind, author, at, &id(n), D);
    let on_b = |e: Ev| e.unseen().seen(2, "req", T, D);
    let list = |e: Ev, tags: &[&[&str]]| tags.iter().fold(e, |e, tag| e.tag(tag));
    vec![
        // the ends of two months, UTC; the first came from both addresses of A, and from B on the next insert day
        ev(1, &a, NOV, 1)
            .seen(3, "req", T + 9, D)
            .seen(2, "req", NEXT, LAST),
        ev(1, &a, DEC - 1, 2).content(70),
        on_b(ev(1, &a, DEC, 3)),
        ev(7, &a, NOV - 1, 4),
        // one that only the alias served, one that only an import named, one from the pseudo relay of an import
        ev(1, &b, NOV + 5 * DAY, 5).unseen().seen(3, "live", T, D),
        ev(1, &b, NOV + 7 * DAY, 6)
            .unseen()
            .seen(5, "import", T - 9 * DAY, D),
        ev(1, &b, NOV + 8 * DAY, 7).unseen().seen(4, "import", T, D),
        // the oldest and the newest time, before 2020 and after 2040
        on_b(ev(1, &b, 5, 8)).seen(1, "req", T, D),
        ev(1, &b, 1_500_000_000, 9),
        on_b(ev(1, &b, 2_300_000_000, 10)).seen(1, "req", T, D),
        on_b(ev(1, &a, u64::MAX, 11)),
        // no author, a restricted kind, an event with no sighting, and the second insert day
        ev(1059, &gift, NOV + 6 * DAY, 12).seen(2, "req", T, D),
        ev(445, &gift, NOV + 7 * DAY, 17).seen(2, "req", T, D),
        on_b(ev(4, &b, NOV + 9 * DAY, 13)),
        ev(1, &b, NOV + 9 * DAY, 14).unseen(),
        Ev::new(7, &a, NEXT + 60, &id(15), LAST),
        Ev::new(1, &w, NOV + DAY, &id(16), LAST).seen(2, "req", NEXT, LAST),
        // profiles: a replaced one, one that competes with no other because it is dated over a day after its arrival
        ev(0, &a, NOV + 1, 20),
        ev(0, &a, DEC + 100, 21).seen(2, "req", T, D),
        ev(0, &a, T + DAY + 1, 22).arrives(T),
        ev(0, &b, NOV + 2, 23),
        // follow lists: a key twice, the author, and three texts that are no key
        list(
            ev(3, &a, DEC + 200, 24),
            &[
                &["p", &b],
                &["p", &v, "wss://x.example"],
                &["p", &b],
                &["p", &a],
                &["p", "xyz"],
                &["p", &"0".repeat(64)],
                &["p", &b.to_uppercase()],
                &["e", &w],
            ],
        ),
        // relay lists: two versions of a, and one of b whose tags are not kept
        list(ev(10_002, &a, NOV - 9 * DAY, 25), &[&["r", A]]),
        list(
            ev(10_002, &a, DEC + 300, 26),
            &[
                &["r", ALIAS, "write"],
                &["r", B, "read"],
                &["r", "wss://new.example"],
            ],
        ),
        ev(10_002, &b, NOV - 8 * DAY, 27).level("meta"),
        // an addressable event, two versions, the older one last
        list(
            ev(30_023, &b, NOV + 10, 28),
            &[&["d", "post"], &["title", "x"]],
        ),
        Ev::new(30_023, &b, NOV + 9, &id(29), LAST).tag(&["d", "post"]),
        list(ev(30_023, &b, NOV + 11, 30), &[&["d", "kept"]]),
        // asked to delete: by the author, one with an id that ends in a zero byte that the record keeps at meta since
        // then, and by another key
        ev(1, &v, NOV + 20, 31),
        ev(1, &v, NOV + 21, ZERO_ID).level("meta"),
        ev(1, &b, NOV + 22, 32),
        list(
            ev(5, &v, NOV + 30, 33),
            &[
                &["e", &id(31)],
                &["e", &id(ZERO_ID)],
                &["e", &id(32)],
                &["e", "no id"],
            ],
        ),
        // a deletion of a deletion marks nothing, nor one of a request to vanish
        ev(5, &v, NOV + 31, 34)
            .tag(&["e", &id(33)])
            .tag(&["e", &id(46)]),
        list(
            Ev::new(5, &b, NOV + 40, &id(35), LAST),
            &[
                &["e", &id(23)],
                &["a", &format!("30023:{b}:post")],
                &["a", &format!("0:{a}:")],
            ],
        ),
        // the expiration: past, the largest number, zero, one stored at meta, one to come
        ev(1, &b, NOV + 50, 36).tag(&["expiration", "1000"]),
        ev(1, &b, NOV + 51, 37).tag(&["expiration", "18446744073709551615"]),
        ev(1, &b, NOV + 52, 38).tag(&["expiration", "0"]),
        ev(1, &b, NOV + 53, 39)
            .tag(&["expiration", "1000"])
            .level("meta"),
        ev(1, &b, NOV + 54, 40).tag(&["expiration", "9999999999"]),
        // the vanish of w marks what it wrote up to that second; a request that names a relay marks nothing
        ev(1, &w, NOV + 60, 41),
        ev(1, &w, NOV + 70, 42),
        ev(1, &w, NOV + 71, 43),
        ev(62, &w, NOV + 70, 44).tag(&["relay", "ALL_RELAYS"]),
        ev(62, &b, DEC, 45)
            .tag(&["relay", B])
            .tag(&["relay", "wss://A.example/"]),
        ev(62, &v, NOV, 46),
    ]
}

/// The record of `events`, and an event and a sighting of the day after `LAST`, which is not closed.
pub(crate) async fn record() -> Rig {
    let mut events = events();
    let second = events.iter_mut().find(|e| e.id == id(2)).unwrap();
    *second = second.clone().seen(2, "req", NEXT + DAY, LAST + 1);
    events.push(Ev::new(1, &author(2), DEC, &id(50), LAST + 1));
    record_of(&events).await
}

/// The record with these events and the sessions of A and B, written three times as a replayed epoch is, with the job run
/// up to `LAST`.
pub(crate) async fn record_of(events: &[Ev]) -> Rig {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES (5, '{C}', 'clearnet', 5)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'all', '{{\"default\":\"full\"}}', 0)",
        T - 40 * DAY
    ))
    .await;
    let skipped = r#""skipped":[[20000,29999]]"#;
    let walk = |n: u32,
                relay: u32,
                method: &str,
                from: u64,
                to: u64,
                asked: u64,
                note: &str,
                status: &str| {
        let start = T + u64::from(n);
        format!(
            "({n}, {relay}, 'anon', '{method}', '{{\"since\":{from},\"until\":{},{note}}}', {from}, {to}, {start}, \
             {}, '{status}')",
            asked - 1,
            start + 5
        )
    };
    let sessions = [
        // A had November and December, by its two addresses; B the first half of November, and with no kind 7 all of
        // October; the last one asked and got nothing
        walk(1, 1, "req", NOV, DEC, DEC, skipped, "ok"),
        walk(2, 3, "req", DEC, NEXT, NEXT, skipped, "ok"),
        walk(
            3,
            2,
            "req",
            NOV,
            NOV + 15 * DAY,
            NOV + 15 * DAY,
            skipped,
            "ok",
        ),
        walk(
            4,
            2,
            "req",
            NOV - 31 * DAY,
            NOV,
            NOV,
            r#""skipped":[[7,7],[20000,29999]]"#,
            "ok",
        ),
        walk(5, 2, "neg", NOV, NOV, DEC, skipped, "refused_age"),
    ];
    for _ in 0..3 {
        rig.write(events).await;
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES {}",
            sessions.join(", ")
        ))
        .await;
    }
    locators(&rig).await;
    rig.run(LAST).await;
    rig
}

/// Fills the locators from the stored events, as `rebuild` does.
async fn locators(rig: &Rig) {
    for locator in LOCATORS {
        let free = DiskFreeMin::Bytes(1);
        rebuild::run(rig.db.store(), locator, free, &mut |_| {})
            .await
            .unwrap();
    }
}

/// Runs the months that are due for the monthly tables of the views.
async fn months(rig: &Rig) {
    let session = Session::open(rig.job()).await.unwrap();
    let names = ["overlap", "seen_only_here", "replication_month"];
    let tables = monthly::tables().unwrap();
    for table in tables.iter().filter(|t| names.contains(&t.name)) {
        rig.checkpoint(table.name, LAST, "ok").await;
    }
    for (month, tables) in monthly::waiting(rig.job(), &session).await.unwrap() {
        let ran = monthly::run(rig.job(), &session, &tables, month, ONE).await;
        let ran = ran.unwrap();
        assert!(ran.failed.is_empty() && ran.busy.is_empty(), "{ran:?}");
    }
}

/// The rows of `sql` on ClickHouse as the user `reader`, sorted. `bb.` is this database.
pub(crate) async fn read(rig: &Rig, sql: &str) -> Vec<String> {
    sorted(read_in_order(rig, sql).await)
}

/// The same rows in the order of the answer.
pub(crate) async fn read_in_order(rig: &Rig, sql: &str) -> Vec<String> {
    let sql = sql.replace("bb.", &format!("{}.bb_", rig.db.name()));
    let bytes = rig
        .db
        .clickhouse_as(&rig.db.reader().await)
        .query_raw(&sql)
        .fetch_bytes("TSVRaw")
        .unwrap()
        .collect()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    text.lines().map(|l| l.replace('\t', " ")).collect()
}

/// What the direct queries share: an event with an insert day of the job, a pair of an event and a canonical relay (3 is
/// an alias of 1, and 4 stands for an import) with its first insert day, the URL of a relay, the day of a `created_at`,
/// the month of a monthly table, and the words of the kind registry.
pub(crate) fn direct(sql: &str) -> String {
    sql.replace(
        "{events}",
        "(SELECT * FROM events FINAL WHERE ins <= {last})",
    )
    .replace(
        "{pairs}",
        "(SELECT created_at, id, any(kind) AS kind, if(relay = 3, 1, relay) AS r, min(ins) AS mi, \
                     min(first_seen) AS fs, minIfOrNull(first_seen, src = 0) AS fl \
              FROM sightings WHERE relay != 4 AND ins <= {last} GROUP BY created_at, id, r)",
    )
    .replace("{last}", &LAST.to_string())
    .replace(
        "{url}",
        &format!("transform(r, [1, 2, 5], ['{A}', '{B}', '{C}'], '')"),
    )
    .replace(
        "{month}",
        "if(created_at < 1577836800, toDate('1970-01-01'), toStartOfMonth({day}))",
    )
    .replace("{day}", "toDate(toDateTime(least(created_at, 4294967295)))")
    .replace("{as_of}", &format!("'{AS_OF}'"))
    .replace("{name}", &registry(|l| l.name))
    .replace("{nip}", &registry(|l| l.nip))
    .replace("{family}", &registry(|l| l.family.as_str()))
}

/// What `config/kinds.tsv` says of the column `kind`, as the core reads the file; NULL for nothing.
fn registry(of: impl Fn(&Line) -> &'static str) -> String {
    let rows = kinds::rows(&kinds::LINES);
    let kinds: Vec<String> = rows.keys().map(|k| k.0.to_string()).collect();
    let words: Vec<String> = rows
        .values()
        .map(|l| format!("'{}'", of(l).replace('\'', "''")))
        .collect();
    format!(
        "nullIf(transform(kind, [{}], [{}], ''), '')",
        kinds.join(", "),
        words.join(", ")
    )
}

/// A view, the columns to read, the same in DuckDB where a word differs, and the direct query.
struct Case {
    view: &'static str,
    columns: &'static str,
    duck: Option<&'static str>,
    direct: &'static str,
}

const fn case(view: &'static str, columns: &'static str, direct: &'static str) -> Case {
    Case {
        view,
        columns,
        duck: None,
        direct,
    }
}

/// The name of a view in a read of all its rows: one that takes a relay gives every relay with `''`, in ClickHouse with
/// `sign` `=` and in DuckDB with `:=`.
pub(crate) fn every(view: &str, sign: &str) -> String {
    match view {
        "relay_day" | "relay_kind_month" => format!("{view}(relay {sign} '')"),
        _ => view.to_owned(),
    }
}

/// The views that both engines have.
const BOTH: [Case; 10] = [
    case(
        "kind_day",
        "day, kind, name, nip, family, events, received_bytes, as_of",
        "SELECT {day} AS day, kind, {name} AS n, {nip}, if(n IS NULL, 'other', {family}), count(), sum(content_len), {as_of} \
         FROM {events} GROUP BY day, kind",
    ),
    case(
        "relay_day",
        "relay, day, events, as_of",
        "SELECT {url} AS relay, {day} AS day, count(), {as_of} FROM {pairs} GROUP BY relay, day",
    ),
    case(
        "relay_kind_month",
        "relay, month, kind, events, as_of",
        "SELECT {url} AS relay, toStartOfMonth({day}) AS month, kind, count(), {as_of} FROM {pairs} \
         GROUP BY relay, month, kind",
    ),
    Case {
        view: "relay_span",
        columns: "relay, first_created_at, last_created_at, toUnixTimestamp64Milli(first_seen), \
                  toUnixTimestamp64Milli(last_seen), as_of",
        duck: Some(
            "relay, first_created_at, last_created_at, epoch_ms(first_seen), epoch_ms(last_seen), as_of",
        ),
        direct: "SELECT {url} AS relay, min(created_at), max(created_at), toUnixTimestamp64Milli(min(fl)), \
                        toUnixTimestamp64Milli(max(fl)), {as_of} FROM {pairs} GROUP BY relay",
    },
    case(
        "author_kind",
        "pubkey, kind, events, first_created_at, last_created_at, first_insert_day, as_of",
        "SELECT lower(hex(pubkey)) AS a, kind, count(), min(created_at), max(created_at), toDate(min(ins)), {as_of} \
         FROM {events} GROUP BY a, kind",
    ),
    case(
        "author_day",
        "day, pubkey_prefix, as_of",
        "SELECT DISTINCT {day}, substring(lower(hex(pubkey)), 1, 16), {as_of} FROM {events} WHERE kind NOT IN (445, 1059)",
    ),
    case(
        "active_authors",
        "period, start, authors, as_of",
        "SELECT p.1, p.2, uniqExact(pubkey), {as_of} FROM {events} \
         ARRAY JOIN [('day', {day}), ('week', toMonday({day})), ('month', toStartOfMonth({day}))] AS p \
         WHERE kind NOT IN (445, 1059) GROUP BY p.1, p.2",
    ),
    case(
        "author_relay",
        "pubkey_prefix, relay, events, first_insert_day, as_of",
        "SELECT substring(lower(hex(e.pubkey)), 1, 16) AS a, {url} AS relay, count(), toDate(min(p.mi)), {as_of} \
         FROM {pairs} AS p INNER JOIN {events} AS e ON e.created_at = p.created_at AND e.id = p.id \
         WHERE e.kind NOT IN (445, 1059) GROUP BY a, relay",
    ),
    // the months that ended; the ratios as whole millionths
    case(
        "overlap",
        "month, relay_a, relay_b, shared, events_a, events_b, CAST(round(jaccard * 1000000) AS BIGINT), \
         CAST(round(a_in_b * 1000000) AS BIGINT), CAST(round(b_in_a * 1000000) AS BIGINT), as_of",
        "WITH p AS (SELECT {month} AS month, id, r, {url} AS url FROM {pairs}),
              n AS (SELECT month, url, count() AS events FROM p GROUP BY month, url)
         SELECT a.month AS m, a.url AS x, b.url AS y, count() AS s, any(na.events) AS ea, any(nb.events) AS eb,
                toInt64(round(s / (ea + eb - s) * 1000000)), toInt64(round(s / ea * 1000000)),
                toInt64(round(s / eb * 1000000)), {as_of}
         FROM p AS a INNER JOIN p AS b ON b.month = a.month AND b.id = a.id
         INNER JOIN n AS na ON na.month = a.month AND na.url = a.url
         INNER JOIN n AS nb ON nb.month = a.month AND nb.url = b.url
         WHERE a.r != b.r AND a.month < '2026-12-01' GROUP BY m, x, y",
    ),
    // the versions that compete: not dated over a day after their arrival, the end of the insert day with no sighting
    case(
        "current",
        "kind, pubkey, d, created_at, id, versions, as_of",
        "SELECT kind, lower(hex(pubkey)), d, created_at, lower(hex(id)), n, {as_of} FROM (
           SELECT *, count() OVER (PARTITION BY kind, pubkey, d) AS n,
                  row_number() OVER (PARTITION BY kind, pubkey, d ORDER BY created_at DESC, id) AS place
           FROM (SELECT e.kind AS kind, e.pubkey AS pubkey, e.created_at AS created_at, e.id AS id,
                        if(e.kind >= 30000, arrayFirst(t -> t[1] = 'd', e.tags)[2], '') AS d,
                        if(p.n = 0, (toUInt64(e.ins) + 1) * 86400, toUInt64(toUnixTimestamp(p.fs))) AS arrival
                 FROM {events} AS e
                 LEFT JOIN (SELECT created_at, id, min(fs) AS fs, count() AS n FROM {pairs} GROUP BY created_at, id) AS p
                        ON p.created_at = e.created_at AND p.id = e.id
                 WHERE e.kind IN (0, 3, 10002, 30023))
           WHERE created_at <= arrival + 86400) WHERE place = 1",
    ),
];

/// The views that only ClickHouse has: the folder does not hold what they read.
const INSTANCE: [Case; 3] = [
    case(
        "relay_declared",
        "relay, events, declared_events, CAST(round(declared_share * 1000000) AS BIGINT), authors, declared_authors, \
         as_of",
        // the current list of `a` names A and B, that of `b` is stored with no tags
        "SELECT {url} AS relay, count() AS n, countIf(listed) AS l, toInt64(round(l / n * 1000000)), \
                uniqExact(e.pubkey), uniqExactIf(e.pubkey, listed), {as_of} \
         FROM {pairs} AS p INNER JOIN {events} AS e ON e.created_at = p.created_at AND e.id = p.id \
         WHERE e.kind NOT IN (445, 1059) AND ignore((hex(substring(e.pubkey, 1, 1)) = 'A1' AND r IN (1, 2)) AS listed) = 0 \
         GROUP BY relay",
    ),
    // no two relays share 10,000 events, so each relay is a group of its own; no audit found an event gone
    case(
        "replication_month",
        "month, kind, count_by, relays, events, as_of",
        "SELECT month, kind, arrayJoin(['content_groups', 'held_at_last_audit']) AS counted, holders, count(), {as_of} \
         FROM (SELECT {month} AS month, kind, count() AS holders FROM {pairs} GROUP BY month, created_at, id, kind) \
         WHERE month < '2026-12-01' GROUP BY month, kind, counted, holders",
    ),
    case(
        "seen_on_no_other",
        "month, relay, declared, events, as_of",
        "SELECT month, relay, \
                multiIf(hex(substring(e.pubkey, 1, 1)) != 'A1' OR e.created_at < 1792713600, 'unknown', \
                        relay = 'wss://a.example', 'yes', 'no') AS declared, count(), {as_of} \
         FROM (SELECT {month} AS month, created_at, id, any({url}) AS relay FROM {pairs} \
               GROUP BY month, created_at, id HAVING count() = 1) AS p \
         INNER JOIN {events} AS e ON e.created_at = p.created_at AND e.id = p.id \
         WHERE month < '2026-12-01' AND kind NOT IN (4, 78, 1059, 30078) GROUP BY month, relay, declared",
    ),
];

/// The views whose rows are few enough to write here.
fn written() -> Vec<(&'static str, &'static str, Vec<String>)> {
    let [a, b, v] = [1, 2, 3].map(author);
    let none = r"\N";
    vec![
        (
            "follows",
            "followed, follower, as_of",
            vec![format!("{b} {a} {AS_OF}"), format!("{v} {a} {AS_OF}")],
        ),
        (
            "current_profile",
            CURRENT,
            vec![
                format!("{a} {} {} false ", DEC + 100, id(21)),
                format!("{b} {} {} true ", NOV + 2, id(23)),
            ],
        ),
        (
            "current_follows",
            CURRENT,
            vec![format!("{a} {} {} false ", DEC + 200, id(24))],
        ),
        (
            "current_relay_list",
            CURRENT,
            vec![
                format!("{a} {} {} false ", DEC + 300, id(26)),
                format!("{b} {} {} false {none}", NOV - 8 * DAY, id(27)),
            ],
        ),
    ]
}

const CURRENT: &str = "pubkey, created_at, id, deletion_requested, content";

/// The same for the views that only ClickHouse has.
fn written_instance() -> Vec<(&'static str, &'static str, Vec<String>)> {
    let [a, b, v, w] = [1, 2, 3, 4].map(author);
    let none = r"\N";
    let (first, second, unknown) = (NOV - 9 * DAY, DEC + 300, NOV - 8 * DAY);
    vec![
        (
            "coverage_month",
            "relay, month, access, method, covered_s, window_s, kinds_skipped, statuses, as_of",
            vec![
                format!(
                    "{A} 2026-11-01 anon req {m} {m} [(20000,29999)] {{'ok':1}} 2026-12-09",
                    m = 30 * DAY
                ),
                format!(
                    "{A} 2026-12-01 anon req {m} {m} [(20000,29999)] {{'ok':1}} 2026-12-09",
                    m = 9 * DAY
                ),
                format!(
                    "{B} 2026-10-01 anon req {m} {m} [(7,7),(20000,29999)] {{'ok':1}} 2026-12-09",
                    m = 31 * DAY
                ),
                format!(
                    "{B} 2026-11-01 anon neg 0 {} [] {{'refused_age':1}} 2026-12-09",
                    30 * DAY
                ),
                format!(
                    "{B} 2026-11-01 anon req {} {} [(20000,29999)] {{'ok':1}} 2026-12-09",
                    15 * DAY,
                    30 * DAY
                ),
            ],
        ),
        (
            "deletion",
            "asked, target, pubkey, scope, created_at, as_of",
            vec![
                format!("event {} {v} {none} {} {AS_OF}", id(31), NOV + 30),
                format!("event {} {v} {none} {} {AS_OF}", id(ZERO_ID), NOV + 30),
                format!("event {} {v} {none} {} {AS_OF}", id(32), NOV + 30),
                format!("event {} {v} {none} {} {AS_OF}", id(33), NOV + 31),
                format!("event {} {v} {none} {} {AS_OF}", id(46), NOV + 31),
                format!("event {} {b} {none} {} {AS_OF}", id(23), NOV + 40),
                format!("coordinate 30023:{b}:post {b} {none} {} {AS_OF}", NOV + 40),
                format!("coordinate 0:{a}: {b} {none} {} {AS_OF}", NOV + 40),
                format!("vanish {w} {w} ALL_RELAYS {} {AS_OF}", NOV + 70),
                format!("vanish {b} {b} {A} {B} {DEC} {AS_OF}"),
                format!("vanish {v} {v} none {NOV} {AS_OF}"),
            ],
        ),
        (
            "relay_list",
            "pubkey, url, relay, marker, as_of",
            vec![
                format!("{a} {ALIAS} {A} write {AS_OF}"),
                format!("{a} {B} {B} read {AS_OF}"),
                format!("{a} wss://new.example wss://new.example {none} {AS_OF}"),
            ],
        ),
        (
            "write_relay_span",
            "pubkey, url, relay, t_from, t_to, list_id, tags_known, as_of",
            vec![
                format!("{a} {none} {none} {first} {second} {} true {AS_OF}", id(25)),
                format!("{a} {A} {A} {first} {second} {} true {AS_OF}", id(25)),
                format!("{a} {none} {none} {second} {none} {} true {AS_OF}", id(26)),
                format!("{a} {ALIAS} {A} {second} {none} {} true {AS_OF}", id(26)),
                format!(
                    "{a} wss://new.example wss://new.example {second} {none} {} true {AS_OF}",
                    id(26)
                ),
                format!(
                    "{b} {none} {none} {unknown} {none} {} false {AS_OF}",
                    id(27)
                ),
            ],
        ),
    ]
}

/// The relays, the denominators and the mark of a view with a count by month, one line per month and kind.
async fn denominators(rig: &Rig, view: &str, kind: &str) -> Vec<String> {
    read(
        rig,
        &format!(
            "SELECT DISTINCT month, {kind}, relays_collected, relays_covered, weighted_share, low_coverage FROM bb.{view}"
        ),
    )
    .await
}

// Property: after the epoch is written three times and the job has run over two insert days, each statistics view gives
// one row per key with the names and types of the documents: counts summed over the insert days, months and days in
// UTC at both ends of a month and of the time that a table holds, a canonical relay for a pair that an alias brought,
// none for the pseudo relay of an import, NULL for no value, and the last insert day of the job as `as_of`; an event
// and a sighting of a day that is not closed are in none. The denominators are those of the store for each
// month and kind, and NULL in the row of every month before 2020 and while the weights lack a day. A day whose checkpoint is not written yet is in no
// count. After a new relay map the views name the relays that the tables counted, until they count by it. Source of
// truth: the direct queries over `events` and `sightings`, the rows written here, and the sessions of the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_views_exact_after_replay() {
    let rig = record().await;
    months(&rig).await;
    let names = "SELECT count() FROM system.columns WHERE database = currentDatabase() AND startsWith(table, 'bb_') \
                 AND (name IN ('n', 'k', 'b', 'ins') OR name IN ('month', 'day') AND type != 'Date')";
    assert_eq!(rig.read(names).await, ["0"]);
    for case in BOTH.iter().chain(&INSTANCE) {
        let got = read(
            &rig,
            &format!("SELECT {} FROM bb.{}", case.columns, every(case.view, "=")),
        )
        .await;
        assert_eq!(
            got,
            sorted(rig.read(&direct(case.direct)).await),
            "{}",
            case.view
        );
        assert!(got.len() > 1, "{}: {got:?}", case.view);
    }
    for (view, columns, rows) in written().into_iter().chain(written_instance()) {
        let got = read(&rig, &format!("SELECT {columns} FROM bb.{view}")).await;
        assert_eq!(got, sorted(rows), "{view}");
    }
    let holders = "SELECT toStartOfMonth({day}) AS month, kind, holders, count(), {as_of} \
                   FROM (SELECT created_at, id, any(kind) AS kind, count() AS holders FROM {pairs} GROUP BY created_at, id) \
                   GROUP BY month, kind, holders";
    assert_eq!(
        read(
            &rig,
            "SELECT month, kind, relays, events, as_of FROM bb.replication"
        )
        .await,
        sorted(rig.read(&direct(holders)).await)
    );

    // The denominators: A covered November, B the half of it, and B all of October but the kind 7. Before November A
    // had three events of the last three months and B none.
    let by_kind = denominators(&rig, "replication", "kind").await;
    for line in [
        "2026-11-01 1 2 1 1 true",
        "2026-10-01 7 2 0 \\N true",
        "2026-10-01 10002 2 1 \\N true",
        "2042-11-01 1 \\N \\N \\N \\N",
    ] {
        assert!(by_kind.iter().any(|l| l == line), "{line}: {by_kind:?}");
    }
    let reader = rig.db.store_as(&rig.db.reader().await).await;
    let cut = u16::try_from(LAST).unwrap();
    rig.ch(&format!(
        "INSERT INTO holder_month SELECT DISTINCT toDateOrZero(toString(r.month * 100 + 1)), 'no_other_network', \
                'clearnet', 0, 1, 0, 1, {LAST} FROM replication AS r WHERE r.month BETWEEN 202001 AND 203912"
    ))
    .await;
    for (view, kind) in [
        ("replication", "kind"),
        ("replication_month", "kind"),
        ("replication_summary", "kind"),
        ("seen_on_no_other", "'-'"),
        ("holder_month", "'-'"),
    ] {
        let lines = denominators(&rig, view, kind).await;
        assert!(lines.len() > 2, "{view}: {lines:?}");
        for line in lines {
            let cells: Vec<&str> = line.splitn(3, ' ').collect();
            let month: u32 = cells[0][..7].replace('-', "").parse().unwrap();
            // the row of every month before 2020
            let many = !["replication", "replication_summary"].contains(&view) && month == 197_001;
            let count = (month, cells[1].parse().ok());
            let store = coverage::denominators(&reader, &[count], cut).await;
            let want = match store.unwrap().get(&count) {
                Some(d) if !many => format!(
                    "{} {} {} {}",
                    d.relays_collected,
                    d.relays_covered,
                    d.weighted_share.map_or(r"\N".to_owned(), |s| s.to_string()),
                    d.low_coverage
                ),
                _ => r"\N \N \N \N".to_owned(),
            };
            assert_eq!(cells[2], want, "{view} {line}");
        }
    }

    // While the table of the weights lacks a day that the coverage has, no denominator is known.
    copied(&rig, "relay_kind_month", LAST - 1, "failed").await;
    for line in denominators(&rig, "replication", "kind").await {
        assert!(line.ends_with(r"\N \N \N \N"), "{line}");
    }
    copied(&rig, "relay_kind_month", LAST, "ok").await;
    assert_eq!(denominators(&rig, "replication", "kind").await, by_kind);

    // A day that the job has written and not yet ended, so `as_of` does not name it, is in no count.
    for (table, keys) in [
        ("kind_day", "day, kind"),
        ("relay_day", "relay, day"),
        ("relay_kind_month", "relay, month, kind"),
        ("author_relay", "pk8, relay"),
    ] {
        let sum = format!("SELECT count(), sum(events) FROM bb.{}", every(table, "="));
        let before = read(&rig, &sum).await;
        rig.ch(&format!(
            "INSERT INTO {table} ({keys}, ins, n) SELECT {keys}, {}, 7 FROM {table}",
            LAST + 1
        ))
        .await;
        assert_eq!(read(&rig, &sum).await, before, "{table}");
    }
    let sum = "SELECT count(), sum(events) FROM bb.replication";
    let before = read(&rig, sum).await;
    rig.ch(&format!(
        "INSERT INTO replication (month, kind, k, ins, delta) SELECT month, kind, k, {}, 7 FROM replication",
        LAST + 1
    ))
    .await;
    assert_eq!(read(&rig, sum).await, before, "replication");

    // B becomes an address of A: its rows stay as they were counted.
    let relays = "SELECT relay, sum(events) FROM bb.relay_day(relay = '') GROUP BY relay";
    let before = read(&rig, relays).await;
    rig.ch("INSERT INTO relay_canon VALUES (3, 1, 2, now64(3), 'alias-test'), (2, 1, 2, now64(3), 'alias-test')")
        .await;
    rig.ch(&format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()))
        .await;
    assert_eq!(read(&rig, relays).await, before);
    assert!(before.iter().any(|l| l.starts_with(B)), "{before:?}");
}

/// The ids that `mark` is true for in `bb.event`, and those of the events that an export has.
pub(crate) fn marked() -> [(&'static str, Vec<String>); 3] {
    let ids = |of: &[u64]| sorted(of.iter().map(|&n| id(n)).collect());
    [
        ("deletion_requested", ids(&[31, ZERO_ID, 23, 28, 29])),
        ("expired", ids(&[36, 39])),
        ("vanish_requested", ids(&[41, 42, 44])),
    ]
}

// Property: `bb.event`, `bb.event_by_id`, `bb.events_of` and `bb.feed` give each event its marks: `deletion_requested`
// for a request of its own author by id, also an id that ends in a zero byte, and by coordinate for each version up to
// the request, never for a request of another key, for a deletion or for a request to vanish; `expired` for an `expiration` in the past, also at
// `meta`, never for 0, a time to come or the largest number; `vanish_requested` up to the time of an ALL_RELAYS
// request, never for one that names relays or none. `bb.current_profile` shows a winner with `deletion_requested`. Before
// the first run of the job a request is not known: NULL, and not false; and each view of a table that no job has filled
// has no row. Source of truth: the events written here and the rules of docs/spec/data.md#current-state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_marks() {
    let rig = record().await;
    for (mark, ids) in marked() {
        assert_eq!(
            read(&rig, &format!("SELECT id FROM bb.event WHERE {mark}")).await,
            ids,
            "{mark}"
        );
        assert_eq!(
            read(
                &rig,
                &format!("SELECT count() FROM bb.event WHERE {mark} IS NULL")
            )
            .await,
            ["0"]
        );
    }
    let marks = "id, deletion_requested, expired, vanish_requested";
    let all = read(&rig, &format!("SELECT {marks} FROM bb.event")).await;
    let mut by_id = Vec::new();
    for line in &all {
        let of = format!("SELECT {marks} FROM bb.event_by_id(id = '{}')", &line[..64]);
        by_id.extend(read(&rig, &of).await);
    }
    assert_eq!(by_id, all);
    for (scan, lookup) in [
        (
            format!("bb.event WHERE pubkey = '{}'", author(2)),
            format!("bb.events_of(author = '{}', kinds = [])", author(2)),
        ),
        (
            "bb.event WHERE kind = 1".to_owned(),
            "bb.feed(kind = 1)".to_owned(),
        ),
    ] {
        let got = read(&rig, &format!("SELECT {marks} FROM {lookup}")).await;
        assert!(got.len() > 10, "{lookup}: {got:?}");
        assert_eq!(
            got,
            read(&rig, &format!("SELECT {marks} FROM {scan}")).await,
            "{lookup}"
        );
    }

    let new = Rig::new().await;
    new.write(&events()).await;
    let asked = "SELECT DISTINCT deletion_requested, vanish_requested FROM bb.event";
    assert_eq!(read(&new, asked).await, [r"\N \N"]);
    let expired = "SELECT id FROM bb.event WHERE expired";
    assert_eq!(read(&new, expired).await, marked()[1].1);
    // and a view whose job has not run has no row
    let views = BOTH.iter().chain(&INSTANCE).map(|c| c.view);
    let written = written().into_iter().chain(written_instance());
    for view in views.chain(written.map(|w| w.0)).chain(["replication"]) {
        assert_eq!(
            read(
                &new,
                &format!("SELECT count() FROM bb.{}", every(view, "="))
            )
            .await,
            ["0"],
            "{view}"
        );
    }
}

/// The copy of the checkpoint of `table` that a view reads says this.
async fn copied(rig: &Rig, table: &str, done: i32, state: &str) {
    rig.ch(&format!(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         VALUES ('{table}', {done}, 1, 0, [], '{state}', now64(3))"
    ))
    .await;
}

// Property: a mark by a request is NULL, and not false, while one that the record does not show can be there: of each
// event whose author has a kind 5 (for `vanish_requested` a kind 62) stored at `meta`, with no tags, and of every event
// while `deletion` is built again. A request that is found makes it true all the same, one at `meta` of which a richer copy
// came hides nothing, and that of another author neither. The four views and an export say the same. Source of truth:
// the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mark_is_null_while_a_request_can_be_missing() {
    let [a, b, c, d] = [1, 2, 3, 4].map(author);
    let ev = |kind: u16, author: &str, at: u64, n: u64| Ev::new(kind, author, at, &id(n), D);
    let raised = ev(5, &c, NOV + 9, 6);
    let events = [
        ev(1, &a, NOV, 1),
        ev(1, &a, NOV + 1, 2),
        ev(5, &a, NOV + 9, 3).tag(&["e", &id(1)]),
        ev(5, &a, NOV + 8, 4).level("meta"),
        ev(1, &b, NOV, 7),
        ev(62, &b, NOV + 9, 8).level("meta"),
        ev(1, &c, NOV, 5),
        raised.clone().level("meta"),
        raised.tag(&["e", &id(9)]),
        ev(1, &d, NOV, 10),
        ev(62, &d, NOV + 9, 11).tag(&["relay", "ALL_RELAYS"]),
        ev(1, &d, NOV + 10, 12),
    ];
    let rig = Rig::new().await;
    // no merge takes the row of the raised request at `meta`
    rig.ch("SYSTEM STOP MERGES events").await;
    rig.write(&events).await;
    locators(&rig).await;
    rig.run(LAST).await;
    let want =
        |marks: [(u64, &str); 6]| sorted(marks.map(|(n, m)| format!("{} {m}", id(n))).to_vec());
    let known = want([
        (1, "true false"),
        (2, r"\N false"),
        (7, r"false \N"),
        (5, "false false"),
        (10, "false true"),
        (12, "false false"),
    ]);
    let marks = "id, deletion_requested, vanish_requested";
    let all = async || {
        let scan = format!("SELECT {marks} FROM bb.event WHERE kind = 1");
        let feed = format!("SELECT {marks} FROM bb.feed(kind = 1)");
        let of =
            |view: &str, arg: &str| format!("SELECT {marks} FROM bb.{view}({arg}) WHERE kind = 1");
        let by_id = [1, 2, 7, 5, 10, 12].map(|n| of("event_by_id", &format!("id = '{}'", id(n))));
        let by_author =
            [&a, &b, &c, &d].map(|a| of("events_of", &format!("author = '{a}', kinds = []")));
        [
            read(&rig, &scan).await,
            read(&rig, &feed).await,
            read(&rig, &by_id.join(" UNION ALL ")).await,
            read(&rig, &by_author.join(" UNION ALL ")).await,
        ]
    };
    for (n, got) in all().await.into_iter().enumerate() {
        assert_eq!(got, known, "view {n}");
    }
    let dir = Dir::new(&rig.db);
    let folder = dir.join("whole");
    let noon = (i64::from(LAST) + 1) * 86_400_000 + 43_200_000;
    let done = export_at(&rig.db, command(&folder), noon).await.unwrap();
    assert!(done.0.is_some());
    let notes: Vec<String> = duck(&folder, "UTC", "event", marks)
        .into_iter()
        .filter(|line| known.iter().any(|k| k[..64] == line[..64]))
        .collect();
    assert_eq!(notes, known, "the export");

    copied(&rig, "deletion", LAST, "rebuilding").await;
    let unknown = want([
        (1, r"true \N"),
        (2, r"\N \N"),
        (7, r"\N \N"),
        (5, r"\N \N"),
        (10, r"\N true"),
        (12, r"\N \N"),
    ]);
    for (n, got) in all().await.into_iter().enumerate() {
        assert_eq!(got, unknown, "view {n}, built again");
    }
}

/// The rows of `columns` of `view` in DuckDB over `folder`, as ClickHouse prints them, in a session with the time zone
/// `zone`.
fn duck(folder: &Path, zone: &str, view: &str, columns: &str) -> Vec<String> {
    sorted(duck_in_order(folder, zone, view, columns))
}

/// The same rows in the order of the answer.
fn duck_in_order(folder: &Path, zone: &str, view: &str, columns: &str) -> Vec<String> {
    let cells: Vec<String> = columns
        .split(", ")
        .map(|c| format!(r"coalesce(CAST({c} AS VARCHAR), '\N')"))
        .collect();
    duckdb(
        folder,
        &format!(
            "SET TimeZone = '{zone}'; SELECT concat_ws(' ', {}) FROM bb.{}",
            cells.join(", "),
            every(view, ":=")
        ),
    )
}

// Property: `views.sql` over the export of the same record gives in DuckDB the rows of the two tests above: of each
// statistics and current-state view that a folder can give, and the three marks of the events of the folder, whatever
// the time zone of the session. Source of truth: the same direct queries over the raw record, the same rows written
// here and the same marks, never the ClickHouse view.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn views_on_duckdb() {
    let rig = record().await;
    let dir = Dir::new(&rig.db);
    let folder = dir.join("whole");
    let noon = (i64::from(LAST) + 1) * 86_400_000 + 43_200_000;
    let done = export_at(&rig.db, command(&folder), noon).await.unwrap();
    assert_eq!(done.0.unwrap().cut.as_of.to_string(), AS_OF);
    // midnight in these zones is another day in UTC
    for zone in ["UTC", "Pacific/Kiritimati", "America/Los_Angeles"] {
        for case in &BOTH {
            let got = duck(&folder, zone, case.view, case.duck.unwrap_or(case.columns));
            assert_eq!(
                got,
                sorted(rig.read(&direct(case.direct)).await),
                "{zone} {}",
                case.view
            );
        }
        for (view, columns, rows) in written() {
            assert_eq!(
                duck(&folder, zone, view, columns),
                sorted(rows),
                "{zone} {view}"
            );
        }
    }
    for (mark, ids) in marked() {
        let sql = format!("SELECT id FROM bb.event WHERE {mark}");
        assert_eq!(rows(&folder, &sql), ids, "{mark}");
    }
    let tags = "SELECT to_json(tags) FROM bb.current_relay_list ORDER BY created_at";
    let tags = duckdb(
        &folder,
        &format!("SELECT replace(t, '\"', '') FROM ({tags}) AS x(t)"),
    );
    assert_eq!(
        tags,
        [
            "[]".to_owned(),
            format!("\"[[r,{ALIAS},write],[r,{B},read],[r,wss://new.example]]\"")
        ]
    );
}

// Property: `bb.transition` and `bb.retention` give the same rows on the instance and in DuckDB over the export: a key
// written twice once, the rows of an alias address under its canonical relay, and none of an audit that ended after the
// cut on the folder; `bb.session` has the ids that an audit compared. A folder of one kind and one month has the
// changes of the events of that kind and month, and the horizons whose window meets the month. The other views of the
// removals need what a folder does not hold (docs/spec/data.md#views, "Not in a folder"). Source of truth: the rows
// written here, mapped by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v05_on_duckdb() {
    let rig = record().await;
    // two events of 2026-11 with the kinds 1 and 30023, and one of 2026-10
    let of = async |filter: &str| -> (String, u64) {
        let row = rig
            .read(&format!(
                "SELECT lower(hex(id)), created_at FROM events FINAL WHERE ins <= {LAST} AND {filter} \
                 ORDER BY created_at, id LIMIT 1"
            ))
            .await;
        let (id, ca) = row[0].split_once(' ').unwrap();
        (id.to_owned(), ca.parse().unwrap())
    };
    let note = of(&format!(
        "kind = 1 AND created_at BETWEEN {NOV} AND {DEC} - 1"
    ))
    .await;
    let post = of(&format!(
        "kind = 30023 AND created_at BETWEEN {NOV} AND {DEC} - 1"
    ))
    .await;
    let old = of(&format!("kind = 1 AND created_at < {NOV}")).await;
    let ms = |s: u64| format!("fromUnixTimestamp64Milli({}250)", s);
    let row = |e: &(String, u64), relay: u32, at: u64, state: &str, session: u64| {
        format!(
            "({}, unhex('{}'), {relay}, {}, {}, '{state}', {session})",
            e.1,
            e.0,
            ms(at),
            ms(at + 59)
        )
    };
    // address 3 is an alias of relay 1; NEXT + DAY is after the cut
    let rows = [
        row(&note, 3, NEXT, "gone", 11),
        row(&note, 1, NEXT + 60, "back", 12),
        row(&post, 2, NEXT, "gone", 13),
        row(&old, 1, NEXT, "gone", 11),
        row(&note, 2, NEXT + DAY, "gone", 14),
    ];
    for _ in 0..2 {
        rig.ch(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES {}",
            rows.join(", ")
        ))
        .await;
    }
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) VALUES \
         (3, {a}, 11, 'auth', {NOV}, {NOV} + 9, 3, [(4, 4), (20000, 29999)]), \
         (2, {a}, 13, 'anon', {NOV} - 9, {NOV}, 0, []), (2, {}, {}, 14, 'anon', {NOV}, {NOV} + 9, 0, []), \
         (2, {a}, 15, 'anon', {NOV}, {NOV} + 9, 4, [(0, 6), (8, 65535)]), \
         (2, {a}, 16, 'anon', {NOV}, {NOV} + 9, 5, [(1, 65535)]), (2, {a}, 17, 'anon', {NOV}, {NOV} + 9, 6, [(0, 65534)])",
        ms(NEXT + DAY),
        ms(NEXT + DAY + 59),
        a = format!("{}, {}", ms(NEXT), ms(NEXT + 59))
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) VALUES \
         (11, 3, 'auth', 'neg', {NOV}, {DEC}, {NEXT}, {NEXT}, 'ok', 77)"
    ))
    .await;

    let change = |e: &(String, u64), relay: &str, at: &str, change: &str, session: u64| {
        // each session ran for 59 s from the start of a minute
        let ended = at.strip_suffix("00").unwrap();
        format!(
            "{} {} {relay} {change} {at}.250 {ended}59.250 {session}",
            e.0, e.1
        )
    };
    let transitions = [
        change(&note, A, "2026-12-10 00:00:00", "gone", 11),
        change(&note, A, "2026-12-10 00:01:00", "back", 12),
        change(&post, B, "2026-12-10 00:00:00", "gone", 13),
        change(&old, A, "2026-12-10 00:00:00", "gone", 11),
    ];
    let of_kind = |session: u64, n: u64, kind: u16, skipped: &str| {
        let to = NOV + 9;
        format!(
            "{B} anon 2026-12-10 00:00:00.250 2026-12-10 00:00:59.250 {session} {NOV} {to} {n} {kind} {skipped}"
        )
    };
    let horizons = [
        format!(
            "{A} auth 2026-12-10 00:00:00.250 2026-12-10 00:00:59.250 11 {NOV} {} 3 \\N [(4,4),(20000,29999)]",
            NOV + 9
        ),
        format!(
            "{B} anon 2026-12-10 00:00:00.250 2026-12-10 00:00:59.250 13 {} {NOV} 0 \\N []",
            NOV - 9
        ),
        of_kind(15, 4, 7, "[(0,6),(8,65535)]"),
        of_kind(16, 5, 0, "[(1,65535)]"),
        of_kind(17, 6, u16::MAX, "[(0,65534)]"),
    ];
    let late = [
        change(&note, B, "2026-12-11 00:00:00", "gone", 14),
        format!(
            "{B} anon 2026-12-11 00:00:00.250 2026-12-11 00:00:59.250 14 {NOV} {} 0 \\N []",
            NOV + 9
        ),
    ];
    let views = [
        ("transition", &transitions[..], &late[0]),
        ("retention", &horizons[..], &late[1]),
    ];
    for (view, want, late) in views {
        let mut all = want.to_vec();
        all.push(late.clone());
        let got = read(&rig, &format!("SELECT * FROM bb.{view}")).await;
        assert_eq!(got, sorted(all), "{view}");
    }

    let dir = Dir::new(&rig.db);
    let noon = (i64::from(LAST) + 1) * 86_400_000 + 43_200_000;
    let folder = dir.join("whole");
    export_at(&rig.db, command(&folder), noon).await.unwrap();
    let mut november = command(&dir.join("november"));
    november.kinds = vec![1];
    november.month = Some("2026-11".to_owned());
    let part = november.out.clone();
    export_at(&rig.db, november, noon).await.unwrap();
    let [at, ended] = ["observed_at", "ended"]
        .map(|column| format!("strftime({column}, '%Y-%m-%d %H:%M:%S.%g')"));
    let columns = [
        format!("id, created_at, relay, change, {at}, {ended}, session"),
        format!(
            "relay, access, {at}, {ended}, session, t_from, t_min, gone_events, coalesce(CAST(kind AS VARCHAR), '\\N'), \
             concat('[', array_to_string(list_transform(kinds_skipped, \
                                                        lambda r: concat('(', r.first, ',', r.last, ')')), ','), ']')"
        ),
    ];
    let of = |folder: &Path, view: usize| {
        let sql = format!(
            "SELECT concat_ws(' ', {}) FROM bb.{}",
            columns[view], views[view].0
        );
        // a value with a comma has quotes in the lines of DuckDB
        let lines = duckdb(folder, &sql).into_iter();
        sorted(lines.map(|l| l.trim_matches('"').to_owned()).collect())
    };
    assert_eq!(of(&folder, 0), sorted(transitions.to_vec()));
    assert_eq!(of(&folder, 1), sorted(horizons.to_vec()));
    assert_eq!(of(&part, 0), sorted(transitions[..2].to_vec()));
    // the second one ends where the month starts
    let meet = [&horizons[..1], &horizons[2..]].concat();
    assert_eq!(of(&part, 1), sorted(meet));
    assert_eq!(
        duckdb(
            &folder,
            "SELECT id, compared FROM bb.session WHERE compared IS NOT NULL"
        ),
        ["11,77"]
    );
}

/// An id with a first half of its own, as an id of the network has: the locators hold its first 8 bytes only.
fn spread(n: u64) -> String {
    format!("{:016x}{n:048x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

// Property: each of the seven lookup views gives the same rows on the instance and as a macro of `views.sql` over the
// export of the same record. `bb.events_of` and `bb.feed` are newest first, by id inside a second; when the page of
// `bb.feed` ends inside a second, it holds the highest ids of it. `bb.tagged` knows the tags of NIP-01, a name of one
// letter with a value: not `["-"]`, not a digit, and `["d"]` is not `["d", ""]`. An id or an author in upper case is
// the same one, and an unknown one has no row. `bb.relay_day` and `bb.relay_kind_month` take any address of a relay,
// and every relay with an empty one. Source of truth: the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lookup_views_same_on_both() {
    let rig = Rig::new().await;
    let note = |at: u64, n: u64| {
        Ev::new(
            1,
            &author(1 + u8::try_from(n % 3).unwrap()),
            at,
            &spread(n),
            D,
        )
    };
    let mut events: Vec<Ev> = (2..=150).map(|n| note(DEC, n)).collect();
    events.extend([
        note(DEC, 1)
            .arrives(T + 5)
            .seen(1, "req", T + 9, D)
            .seen(3, "req", T + 7, D)
            .seen(2, "import", T - 9 * DAY, D),
        note(DEC + 1, 151),
        note(DEC - 1, 152),
    ]);
    let tags: [&[&[&str]]; 8] = [
        &[&["-"]],
        &[&["1", "x"]],
        &[&["d"]],
        &[&["d", ""]],
        &[&["t", "x"]],
        &[&["T", "x"]],
        &[&["t", "y", "x"], &["t", "x", "z"]],
        &[&["title", "x"]],
    ];
    for (n, tags) in (201..).zip(tags) {
        let bare = Ev::new(7, &author(1), DEC + 9, &spread(n), D);
        events.push(tags.iter().fold(bare, |e, tag| e.tag(tag)));
    }
    rig.write(&events).await;
    locators(&rig).await;
    rig.run(D).await;
    let dir = Dir::new(&rig.db);
    let folder = dir.join("whole");
    let noon = (i64::from(D) + 1) * 86_400_000 + 43_200_000;
    let done = export_at(&rig.db, command(&folder), noon).await.unwrap();
    assert_eq!(done.0.unwrap().cut.as_of.to_string(), "2026-12-09");

    let columns = "id, pubkey, kind, created_at, level, received_bytes, insert_day";
    let row = |e: &Ev| {
        format!(
            "{} {} {} {} full 1 2026-12-09",
            e.id, e.author, e.kind, e.at
        )
    };
    let newest_first = |mut of: Vec<&Ev>| {
        of.sort_by(|x, y| y.at.cmp(&x.at).then(x.id.cmp(&y.id)));
        of.into_iter().map(row).collect::<Vec<String>>()
    };
    let mut ordered = Vec::new();
    for kind in [1, 7, 9] {
        let mut page: Vec<&Ev> = events.iter().filter(|e| e.kind == kind).collect();
        page.sort_by(|x, y| (y.at, &y.id).cmp(&(x.at, &x.id)));
        page.truncate(100);
        ordered.push((format!("feed(kind = {kind})"), newest_first(page)));
    }
    for (of, kinds) in [
        (author(1), vec![]),
        (author(1).to_uppercase(), vec![7]),
        (author(2), vec![1, 7]),
        (author(9), vec![]),
    ] {
        let mine = |e: &&Ev| {
            e.author == of.to_lowercase() && (kinds.is_empty() || kinds.contains(&e.kind))
        };
        ordered.push((
            format!("events_of(author = '{of}', kinds = {kinds:?})"),
            newest_first(events.iter().filter(mine).collect()),
        ));
    }
    assert_eq!(ordered[0].1.len(), 100);
    // a parameter is `name = value` on ClickHouse and `name := value` in DuckDB
    let macro_of = |call: &str| call.replace(" = ", " := ");
    for (call, want) in ordered {
        let got = read_in_order(&rig, &format!("SELECT {columns} FROM bb.{call}")).await;
        assert_eq!(got, want, "{call}");
        let got = duck_in_order(&folder, "UTC", &macro_of(&call), columns);
        assert_eq!(got, want, "{call} in DuckDB");
    }

    let mut calls = Vec::new();
    for (of, want) in [
        (spread(1), Some(1)),
        (spread(150).to_uppercase(), Some(150)),
        (spread(999), None),
    ] {
        let want = want.map(|n| row(events.iter().find(|e| e.id == spread(n)).unwrap()));
        let call = format!("event_by_id(id = '{of}')");
        calls.push((call, columns, columns, Vec::from_iter(want)));
    }
    let seen = |relay: &str, how: &str, at: u64, delay: &str| {
        format!("{} {relay} {how} {}000 {delay}", spread(1), at)
    };
    let sightings = sorted(vec![
        seen(
            A,
            r"live anon \N",
            T + 5,
            &((T + 5 - DEC) * 1_000).to_string(),
        ),
        // the older one of the two addresses of A
        seen(A, r"req anon \N", T + 7, r"\N"),
        seen(B, "import anon 1", T - 9 * DAY, r"\N"),
    ]);
    for (of, want) in [
        (spread(1), sightings.clone()),
        (spread(1).to_uppercase(), sightings),
        (spread(999), vec![]),
    ] {
        calls.push((
            format!("sightings_of(id = '{of}')"),
            "id, relay, method, access, import_id, toUnixTimestamp64Milli(first_seen), delay_ms",
            "id, relay, method, access, import_id, epoch_ms(first_seen), delay_ms",
            want,
        ));
    }
    for (name, value, want) in [
        ("-", "", vec![]),
        ("1", "x", vec![]),
        ("d", "", vec![204]),
        ("t", "x", vec![205, 207]),
        ("t", "y", vec![207]),
        ("T", "x", vec![206]),
        ("t", "z", vec![]),
    ] {
        let columns = "id, kind, pubkey, created_at";
        let want = want.into_iter().map(|n| {
            let head = spread(n);
            format!("{head} 7 {} {}", author(1), DEC + 9)
        });
        let call = format!("tagged(name = '{name}', value = '{value}')");
        calls.push((call, columns, columns, sorted(want.collect())));
    }
    // the address of a relay, an alias of it, an unknown one, and every relay
    let on = |relay: &str, rows: &[&str]| -> Vec<String> {
        rows.iter()
            .map(|r| format!("{relay} {r} 2026-12-09"))
            .collect()
    };
    let days = on(A, &["2026-11-30 1", "2026-12-01 159"]);
    let months = on(A, &["2026-11-01 1 1", "2026-12-01 1 151", "2026-12-01 7 8"]);
    let every = |of_a: &[String], on_b: &str| [of_a, &on(B, &[on_b])].concat();
    for (of, days, months) in [
        (A, days.clone(), months.clone()),
        (ALIAS, days.clone(), months.clone()),
        ("wss://no.example", vec![], vec![]),
        (
            "",
            every(&days, "2026-12-01 1"),
            every(&months, "2026-12-01 1 1"),
        ),
    ] {
        let columns = "relay, day, events, as_of";
        let call = format!("relay_day(relay = '{of}')");
        calls.push((call, columns, columns, sorted(days)));
        let columns = "relay, month, kind, events, as_of";
        let call = format!("relay_kind_month(relay = '{of}')");
        calls.push((call, columns, columns, sorted(months)));
    }
    for (call, columns, cells, want) in calls {
        let got = read(&rig, &format!("SELECT {columns} FROM bb.{call}")).await;
        assert_eq!(got, want, "{call}");
        let got = duck(&folder, "UTC", &macro_of(&call), cells);
        assert_eq!(got, want, "{call} in DuckDB");
    }
}

/// `bb.coverage` as v0.3 had it, over `sessions`, for the relay of the addresses {of}, one method and one access: the
/// union of the written windows, each less its own saturated seconds and the removed months. {cut}: the end of the
/// last insert day of the job, which is `as_of`.
const FROM_SESSIONS: &str = "\
WITH removed AS (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m FROM prune_log FINAL
                 WHERE what IN ('months', 'provenance', 'keep')),
     cuts AS (SELECT groupArray((toUnixTimestamp(toDateTime(makeDate(intDiv(m, 100), m % 100, 1), 'UTC')),
                                 toUnixTimestamp(toDateTime(addMonths(makeDate(intDiv(m, 100), m % 100, 1), 1), 'UTC')))) AS c
              FROM removed),
     -- the window of a session, and what is not covered in it
     windows AS (
       SELECT id, t_from, t_to, arraySort(arrayConcat(
                (SELECT c FROM cuts),
                arrayMap(x -> (x, x + 1), JSONExtract(filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second))) AS cut
       FROM sessions FINAL
       WHERE relay IN ({of}) AND method = '{method}' AND access = '{access}' AND status != 'open' AND t_from < t_to
         AND toUInt64(ins) * 86400 < {cut}),
     pieces AS (
       SELECT id, arrayJoin(arrayFilter(p -> p.1 < p.2, arrayMap((f, t) -> (greatest(f, t_from), least(t, t_to)),
                arrayPushFront(arrayMap((x, i) -> arrayMax(arraySlice(cut, 1, i)).2, cut, arrayEnumerate(cut)), t_from),
                arrayPushBack(cut.1, t_to)))) AS p, p.1 AS a, p.2 AS b
       FROM windows),
     ends AS (SELECT *, max(b) OVER (ORDER BY a, b ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach FROM pieces),
     numbered AS (SELECT *, sum(a > reach) OVER (ORDER BY a, b ROWS UNBOUNDED PRECEDING) AS w FROM ends)
SELECT min(a), max(b), uniqExact(id), toDate(toDateTime({cut} - 1, 'UTC')) FROM numbered GROUP BY w";

// Property: `bb.coverage` gives from `coverage_span` the windows and the number of their sessions that v0.3 read from
// the sessions: windows that overlap or touch are one, also of two addresses of a relay; a saturated second is a hole,
// but not where another session covered it; an open session, a refused one, the `req` session of a live `REQ`, another
// method and another access add nothing, and a session whose row came after midnight is of the day of its row. `as_of` is
// the last day with a session of the relay, by any method and access, or a removed month: also for a method with no session
// of that day. A month that is removed is out of the windows from its row in `prune_log` on,
// before the next run of the job and after it. `bb.presence_of` gives the same answers before the first run of the job,
// when it reads every session, and after it. Source of truth: the query over `sessions` above, the windows and the
// answers written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coverage_view_from_spans() {
    const HOUR: u64 = 3_600;
    let rig = Rig::new().await;
    let october = NOV - 31 * DAY;
    // each session: relay, access, method, what it asked, what it covered, the rest of its filter, status, insert day
    let mut n = 0;
    let mut walk = |relay: u32,
                    by: &str,
                    asked: (u64, u64),
                    got: (u64, u64),
                    more: &str,
                    status: &str,
                    day: i32| {
        n += 1;
        let start = u64::try_from(day).unwrap() * DAY + n;
        let (access, method) = by.split_once(' ').unwrap();
        let end = if status == "open" { 0 } else { start + 5 };
        format!(
            "({n}, {relay}, '{access}', '{method}', '{{\"since\":{},\"until\":{}{more}}}', {}, {}, {start}, {end}, '{status}')",
            asked.0,
            asked.1 - 1,
            got.0,
            got.1
        )
    };
    let full = |second: u64| format!(r#","saturated":[{{"second":{second},"kinds":[1]}}]"#);
    let of = |a: u64, b: u64| (NOV + a * HOUR, NOV + b * HOUR);
    let sessions = [
        walk(
            1,
            "anon req",
            of(0, 10),
            of(0, 10),
            &full(NOV + HOUR),
            "saturated",
            D,
        ),
        walk(3, "anon req", of(8, 20), of(8, 20), "", "ok", D),
        walk(
            1,
            "anon req",
            of(20, 30),
            of(20, 30),
            &full(NOV + 21 * HOUR),
            "saturated",
            LAST,
        ),
        walk(1, "anon req", of(21, 22), of(21, 22), "", "ok", LAST),
        walk(
            1,
            "anon req",
            of(40, 50),
            of(45, 50),
            "",
            "interrupted",
            LAST,
        ),
        walk(
            1,
            "anon req",
            (october, NOV),
            (NOV - 2 * DAY, NOV),
            "",
            "interrupted",
            D,
        ),
        walk(
            1,
            "anon neg",
            of(100, 110),
            of(100, 110),
            r#","skipped":[[7,7]]"#,
            "ok",
            D,
        ),
        walk(1, "auth req", of(200, 210), of(200, 210), "", "ok", D),
        walk(1, "anon req", of(300, 310), of(300, 310), "", "open", D),
        walk(2, "anon req", of(0, 10), of(0, 0), "", "refused_auth", D),
        walk(2, "anon req", of(5, 15), of(5, 15), "", "ok", LAST),
    ];
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES {}, \
         (90, 1, 'anon', 'req', '{{\"limit\":0}}', 0, 0, {T}, {end}, 'ok'), \
         (91, 2, 'anon', 'req', '{{\"limit\":0}}', 0, 0, {T}, {end}, 'refused_auth')",
        sessions.join(", "),
        end = T + 9
    ))
    .await;
    // the row of a session that ended on D came after midnight
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, status) VALUES \
         (92, 1, 'anon', 'neg', '{{\"since\":{},\"until\":{}}}', {}, {}, {T}, {}, {LAST}, 'ok')",
        NOV + 107 * HOUR,
        NOV + 109 * HOUR - 1,
        NOV + 107 * HOUR,
        NOV + 109 * HOUR,
        T + 9
    ))
    .await;
    let ev = |kind: u16, at: u64, n: u64, day: i32| Ev::new(kind, &author(1), at, &id(n), day);
    let covered = NOV + 9 * HOUR;
    rig.write(&[
        ev(1, covered, 1, D),
        ev(1, NOV + HOUR, 2, D).unseen().seen(2, "live", T, D),
        ev(1, NOV + 42 * HOUR, 3, D).unseen().seen(2, "live", T, D),
        ev(7, NOV + 105 * HOUR, 4, D).unseen().seen(2, "live", T, D),
        ev(1, NOV + 21 * HOUR, 5, LAST)
            .unseen()
            .seen(2, "live", NEXT, LAST),
        ev(1, NOV - DAY, 6, D).unseen().seen(2, "live", T, D),
        ev(1, NOV + 2 * HOUR, 9, D),
        ev(1, NOV + 60 * HOUR, 10, D),
    ])
    .await;
    locators(&rig).await;
    let presence = async || {
        let mut out = Vec::new();
        for n in [1, 2, 3, 4, 5, 6, 9, 10] {
            let columns = "id, relay, presence, reason, absent_as_of, proof";
            let of = format!(
                "SELECT {columns} FROM bb.presence_of(id = '{}', at = '2027-01-01 00:00:00.000')",
                id(n)
            );
            out.extend(read(&rig, &of).await);
        }
        out
    };
    let coverage = async |relay: &str, by: &str| {
        let (access, method) = by.split_once(' ').unwrap();
        let of = format!(
            "SELECT t_from, t_to, sessions, as_of FROM bb.coverage(relay = '{relay}', method = '{method}', access = '{access}')"
        );
        read(&rig, &of).await
    };
    let direct = async |of: &str, by: &str, last: i32| {
        let (access, method) = by.split_once(' ').unwrap();
        let sql = FROM_SESSIONS
            .replace("{of}", of)
            .replace("{method}", method)
            .replace("{access}", access)
            .replace(
                "{cut}",
                &((u64::try_from(last).unwrap() + 1) * DAY).to_string(),
            );
        sorted(rig.read(&sql).await)
    };
    let every = async |last: i32| {
        for (url, of, by) in [
            (A, "1, 3", "anon req"),
            (ALIAS, "1, 3", "anon req"),
            (B, "2", "anon req"),
            (A, "1, 3", "anon neg"),
            (A, "1, 3", "auth req"),
            (A, "1, 3", "anon live"),
        ] {
            assert_eq!(
                coverage(url, by).await,
                direct(of, by, last).await,
                "{url} {by} {last}"
            );
        }
    };

    assert_eq!(
        coverage(A, "anon req").await,
        Vec::<String>::new(),
        "no run yet"
    );
    let answers = presence().await;
    rig.run(D).await;
    every(D).await;
    assert_eq!(
        presence().await,
        answers,
        "one day of the sessions is in the spans"
    );
    rig.run(LAST).await;
    every(LAST).await;
    assert_eq!(presence().await, answers);
    let line = |a: u64, b: u64, sessions: u64| format!("{a} {b} {sessions} {AS_OF}");
    let first = [
        line(NOV - 2 * DAY, NOV + HOUR, 2),
        line(NOV + HOUR + 1, NOV + 30 * HOUR, 4),
        line(NOV + 45 * HOUR, NOV + 50 * HOUR, 1),
    ];
    assert_eq!(coverage(A, "anon req").await, first);
    let said = |n: u64, relay: &str, what: &str| {
        let head = format!("{} {relay} {what}", id(n));
        assert!(
            answers.iter().any(|l| l.starts_with(&head)),
            "{head}: {answers:?}"
        );
    };
    said(1, B, "absent");
    said(2, A, "unknown not_provable");
    said(3, A, "unknown not_asked");
    said(9, B, "unknown refused");
    // the refused session of a live REQ asked no window
    said(10, B, "unknown not_asked");
    said(5, A, "absent");

    // the prune of October, and its insert day
    rig.ch(&format!(
        "INSERT INTO prune_log VALUES (1, {}, 'months', '[202610]', ['sightings', 'samples', 'events'], 'done', 2, 2, now64(3))",
        NEXT + DAY + 60
    ))
    .await;
    let mut cut = first.clone();
    cut[0] = line(NOV, NOV + HOUR, 1);
    assert_eq!(coverage(A, "anon req").await, cut);
    every(LAST).await;
    rig.write(&[
        ev(1, covered + 1, 7, LAST + 1),
        ev(1, covered + 2, 8, LAST + 2),
    ])
    .await;
    rig.run(LAST + 1).await;
    let cut: Vec<String> = cut.iter().map(|l| l.replace(AS_OF, "2026-12-11")).collect();
    assert_eq!(coverage(A, "anon req").await, cut);
    every(LAST + 1).await;
}
