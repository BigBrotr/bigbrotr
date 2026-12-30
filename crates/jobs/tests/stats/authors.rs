//! The tables that read authors: `author_kind`, `author_day`, `active_authors`, the lists, `author_relay`,
//! `author_counts`.

use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::graph::open;
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, after, hex32};

const AUTHOR_KIND: &str = "SELECT lower(hex(pubkey)), kind, sum(n), min(first_ca), max(last_ca), min(first_ins) \
                           FROM author_kind GROUP BY pubkey, kind ORDER BY pubkey, kind";
const AUTHOR_KIND_DIRECT: &str = "SELECT lower(hex(pubkey)), kind, count(), min(created_at), max(created_at), min(ins) \
                                  FROM events FINAL GROUP BY pubkey, kind ORDER BY pubkey, kind";

const AUTHOR_DAY: &str = "SELECT day, lower(hex(pk8)) FROM author_day FINAL ORDER BY day, pk8";
const AUTHOR_DAY_DIRECT: &str = "SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day, \
                                 lower(hex(substring(pubkey, 1, 8))) AS author \
                                 FROM events FINAL WHERE kind NOT IN (445, 1059) ORDER BY day, author";

const ACTIVE: &str = "SELECT period, start, n FROM active_authors FINAL ORDER BY period, start";
const ACTIVE_DIRECT: &str = "\
WITH a AS (SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day, pubkey
           FROM events FINAL WHERE kind NOT IN (445, 1059))
SELECT p, start, n FROM (
  SELECT 1 AS o, 'day' AS p, day AS start, uniqExact(pubkey) AS n FROM a GROUP BY start
  UNION ALL SELECT 2, 'week', toMonday(day) AS start, uniqExact(pubkey) FROM a GROUP BY start
  UNION ALL SELECT 3, 'month', toStartOfMonth(day) AS start, uniqExact(pubkey) FROM a GROUP BY start)
ORDER BY o, start";

const AUTHOR_RELAY: &str =
    "SELECT lower(hex(pk8)), relay, ins, n FROM author_relay FINAL ORDER BY pk8, relay, ins";
/// Relay 3 is an alias of 1, and 4 a pseudo relay.
const AUTHOR_RELAY_DIRECT: &str = "\
SELECT lower(hex(substring(e.pubkey, 1, 8))) AS author, p.r, p.mi, count()
FROM (SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS mi
      FROM sightings WHERE relay != 4 GROUP BY created_at, id, r) AS p
INNER JOIN (SELECT DISTINCT kind, pubkey, created_at, id FROM events) AS e
  ON e.created_at = p.created_at AND e.id = p.id
WHERE e.kind NOT IN (445, 1059)
GROUP BY author, p.r, p.mi ORDER BY author, p.r, p.mi";

/// Three insert days of eight authors: on each day events of six kinds, with times at the first and the last second of
/// a day, before 2020, after 2039 and at the last second that a relay can send; a second sighting on another relay, on
/// an alias, on a later day and on a pseudo relay; an event with no sighting; and a copy of an event of the first day on
/// each later one. Each day has two group messages, of an author and of a key of their own.
pub(crate) fn three_days() -> Vec<Ev> {
    let times = [
        T,
        T + DAY - 1,
        T - DAY - 1,
        T - 70 * DAY,
        1_500_000_000,
        2_300_000_000,
        u64::MAX,
    ];
    let mut events = Vec::new();
    for day in 0..3_u8 {
        for n in 0..42_u8 {
            let kind = [1, 7, 1059, 0, 5, 30_023][usize::from(n % 6)];
            let author = hex32((n % 8) * 36, u64::from(n % 8) + 1);
            let at = times[usize::from(n % 7)];
            let id = hex32(n, u64::from(day) * 1_000 + 7);
            let ins = D + i32::from(day);
            let mut e = Ev::new(kind, &author, at, &id, ins);
            if n % 3 == 0 {
                e = e.seen(2, "req", T, ins);
            }
            if n % 4 == 0 {
                e = e.seen(3, "live", T, ins + 1);
            }
            if n % 5 == 0 {
                e = e.seen(4, "import", 1, ins).seen(2, "neg", T, D + 2);
            }
            events.push(if n == 41 { e.unseen() } else { e });
        }
        // A group message of an author on a day of its own, and one of a key that signs nothing else.
        for (n, author) in [(0, hex32(0, 1)), (1, hex32(200 + day, 9))] {
            let (at, id) = (T - (100 + n) * DAY, hex32(day, 9_000 + n));
            events.push(Ev::new(445, &author, at, &id, D + i32::from(day)));
        }
    }
    events
}

// Property: after the job over three insert days, `author_kind` holds the events of each key and kind, kinds 445 and 1059 too,
// with the first and the last `created_at` and the first insert day; a second run leaves its rows as they are. Source of
// truth: the direct query over `events`.
#[tokio::test]
async fn author_kind_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&three_days()).await;
    let direct = rig.read(AUTHOR_KIND_DIRECT).await;
    assert!(direct.len() > 20, "{direct:?}");
    // One pass for the three days, then the whole tables.
    assert_eq!(rig.run(D + 2).await.days.len(), 2);
    assert_eq!(rig.read(AUTHOR_KIND).await, direct);
    assert!(rig.run(D + 2).await.days.is_empty());
    assert_eq!(rig.read(AUTHOR_KIND).await, direct);
}

// Property: after the same three days `author_day` holds each author on each day of `created_at` with an event that is
// no gift wrap and no group message, and `active_authors` the number of them per day, week from Monday and month; `author_relay` holds the
// new pairs of each author and canonical relay per insert day. Source of truth: the direct queries over `events` and
// `sightings`, and the edges of 2026-12-09, a Wednesday.
#[tokio::test]
async fn author_day_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&three_days()).await;
    rig.run(D + 2).await;
    let days = rig.read(AUTHOR_DAY_DIRECT).await;
    assert!(days.iter().any(|d| d.starts_with("2106-02-07")), "{days:?}");
    assert_eq!(rig.read(AUTHOR_DAY).await, days);
    let active = rig.read(ACTIVE_DIRECT).await;
    let starts = |line: &str| active.iter().any(|a| a.starts_with(line));
    assert!(starts("week 2026-12-07") && starts("month 2026-12-01"));
    assert_eq!(rig.read(ACTIVE).await, active);
    let pairs = rig.read(AUTHOR_RELAY_DIRECT).await;
    assert!(pairs.len() > 20, "{pairs:?}");
    assert_eq!(rig.read(AUTHOR_RELAY).await, pairs);
}

// Property: a key whose every stored event is a gift wrap, and one with a group message only, are the keys of the read of
// one-time keys and no authors: they are in no row of `author_day`, `active_authors`, `author_relay` or the new authors; a
// key with both kinds and a note is an author counted by its note only. Source of truth:
// docs/spec/statistics.md#claim-tests, the two reads of its section #author-kind, and the rows written here.
#[tokio::test]
async fn authors_exclude_one_time_keys() {
    let rig = Rig::new().await;
    let [wrap, both, group] = [hex32(1, 1), hex32(2, 2), hex32(3, 3)];
    let old = T - 40 * DAY;
    rig.write(&[
        Ev::new(1059, &wrap, T, &hex32(1, 1), D),
        Ev::new(1059, &wrap, T + 1, &hex32(2, 2), D).seen(2, "req", T, D),
        Ev::new(1059, &both, old, &hex32(3, 3), D),
        Ev::new(445, &both, old, &hex32(5, 5), D).seen(2, "req", T, D),
        Ev::new(445, &group, T, &hex32(6, 6), D),
        Ev::new(1, &both, T, &hex32(4, 4), D),
    ])
    .await;
    rig.run(D).await;
    let kinds = [
        format!("{wrap} 1059 2 {T} {} {D}", T + 1),
        format!("{both} 1 1 {T} {T} {D}"),
        format!("{both} 445 1 {old} {old} {D}"),
        format!("{both} 1059 1 {old} {old} {D}"),
        format!("{group} 445 1 {T} {T} {D}"),
    ];
    assert_eq!(rig.read(AUTHOR_KIND).await, kinds);
    let parts =
        "SELECT DISTINCT _partition_id, kind IN (4, 78, 1059, 30078) FROM author_kind ORDER BY ALL";
    assert_eq!(rig.read(parts).await, ["0 0", "1 1"]);
    let one_time = "SELECT count() AS one_time_keys FROM (SELECT pubkey FROM author_kind \
                    GROUP BY pubkey HAVING countIf(kind NOT IN one_time_kinds) = 0)";
    assert_eq!(rig.read(one_time).await, ["2"]);
    let new = "SELECT toYYYYMM(toDateTime(least(first_ca, 4294967295))) AS month, count() AS new_authors \
               FROM (SELECT pubkey, min(first_ca) AS first_ca FROM author_kind WHERE kind NOT IN one_time_kinds GROUP BY pubkey) \
               GROUP BY month";
    assert_eq!(rig.read(new).await, ["202612 1"]);
    let author = &both[..16];
    let day = [format!("2026-12-09 {author}")];
    assert_eq!(rig.read(AUTHOR_DAY).await, day);
    let active = [
        "day 2026-12-09 1",
        "week 2026-12-07 1",
        "month 2026-12-01 1",
    ];
    assert_eq!(rig.read(ACTIVE).await, active);
    assert_eq!(rig.read(AUTHOR_RELAY).await, [format!("{author} 1 {D} 1")]);
}

// Property: the open rows of kind 3 are the edges of the current kind 3 of each author only: each valid key once, no
// self-follow, no key of 32 zero bytes, no key in upper case, too short or no hex, and no follow of an older version; a
// version that comes later replaces the edges of its author and leaves those of the others. Source of truth: the edges
// written here.
#[tokio::test]
async fn follows_equals_direct() {
    let rig = Rig::new().await;
    let [a, b] = [hex32(1, 1), hex32(0xff, 2)];
    let to = |n: u64| hex32(0xab, n);
    rig.write(&[
        Ev::new(3, &a, T + 1, &hex32(1, 1), D).tag(&["p", &to(9)]),
        Ev::new(3, &a, T + 2, &hex32(1, 2), D)
            .tag(&["p", &to(1), "wss://hint.example", "name"])
            .tag(&["p", &to(2)])
            .tag(&["p", &to(1)])
            .tag(&["p", &a])
            .tag(&["p", &to(3).to_uppercase()])
            .tag(&["p", &to(4)[..62]])
            .tag(&["p", &"g".repeat(64)])
            .tag(&["p", &"0".repeat(64)])
            .tag(&["p"])
            .tag(&["e", &to(5)]),
        Ev::new(3, &b, T + 1, &hex32(1, 3), D).tag(&["p", &a]),
        Ev::new(1, &b, T + 9, &hex32(1, 4), D).tag(&["p", &to(6)]),
    ])
    .await;
    rig.run(D).await;
    let edge = |from: &str, to: &str| format!("{from} {to}");
    let first = [edge(&a, &to(1)), edge(&a, &to(2)), edge(&b, &a)];
    assert_eq!(rig.read(&open(3)).await, first);

    rig.write(&[
        Ev::new(3, &a, T + DAY, &hex32(1, 5), D + 1).tag(&["p", &to(7)]),
        // An older version of the other author comes late.
        Ev::new(3, &b, T, &hex32(1, 6), D + 1).tag(&["p", &to(8)]),
    ])
    .await;
    rig.run(D + 1).await;
    let second = [edge(&a, &to(7)), edge(&b, &a)];
    assert_eq!(rig.read(&open(3)).await, second);
}

const LISTS: &str =
    "SELECT lower(hex(pubkey)), url, marker FROM relay_list ORDER BY pubkey, url, marker";

// Property: `relay_list` holds the relays of the current kind 10002 of each author in canonical form: a URL that the
// rules refuse is left out, two forms of one URL are one row, one URL as `read` and as `write` two, an alias keeps its
// own address, which joins `relays`, and a marker other than `read` and `write` is ''. An author with an empty newest
// list has no row. Source of truth: the rows written here from docs/spec/census.md#url-rules.
#[tokio::test]
async fn relay_list_equals_direct() {
    let rig = Rig::new().await;
    let [a, b, c] = [hex32(1, 1), hex32(2, 2), hex32(3, 3)];
    let list = |author: &str, at: u64, n: u64| Ev::new(10_002, author, at, &hex32(1, n), D);
    rig.write(&[
        list(&a, T + 1, 1).tag(&["r", "wss://old.example"]),
        list(&a, T + 2, 2)
            .tag(&["r", "WSS://A.Example:443/", "write"])
            .tag(&["r", A, "write"])
            .tag(&["r", A, "read"])
            .tag(&["r", ALIAS, "both"])
            .tag(&["r", B])
            .tag(&["r", "https://b.example"])
            .tag(&["r", "wss://it's \\ no relay"])
            .tag(&["r", ""])
            .tag(&["r"])
            .tag(&["relay", "wss://other.example"]),
        list(&b, T + 1, 3).tag(&["r", A]),
        list(&b, T + 2, 4),
        // `{b:UInt8}` and `?` in a URL are text for every statement that carries it.
        list(&c, T + 1, 5).tag(&["r", "wss://c.example/x?y={b:UInt8}"]),
    ])
    .await;
    rig.run(D).await;
    let row = |author: &str, url: &str, marker: &str| format!("{author} {url} {marker}");
    let c_url = bigbrotr_core::url::canonical("wss://c.example/x?y={b:UInt8}").unwrap();
    let rows = [
        row(&a, A, "read"),
        row(&a, A, "write"),
        row(&a, ALIAS, ""),
        row(&a, B, ""),
        row(&c, c_url.as_str(), ""),
    ];
    assert_eq!(rig.read(LISTS).await, rows);
    let joined = "SELECT count() FROM relay_list WHERE url IN (SELECT url FROM relays)";
    assert_eq!(rig.read(joined).await, ["4"]);
}

// Property: `list_span` and `write_relay_span` made in parts of few authors equal the lists that one statement reads
// over all winners, with authors at the first and the last key of a part, at 0x00 and at 0xff; the parts of
// `write_relay_span` have at most K rows and those of `list_span` half of K, each first byte above that alone. Source of
// truth: the test's own statement over all winners (each URL here is canonical already), and `system.query_log`.
#[tokio::test]
async fn lists_in_parts() {
    let rig = Rig::new().await;
    let mut events = Vec::new();
    let mut n = 0;
    for first in [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff_u8] {
        for rest in ["00", "ff"] {
            let author = format!("{first:02x}{}", rest.repeat(31));
            n += 1;
            events.push(
                Ev::new(3, &author, T + n, &hex32(3, n), D)
                    .tag(&["p", &hex32(5, 1)])
                    .tag(&["p", &hex32(6, n)]),
            );
            events.push(Ev::new(3, &author, T, &hex32(4, n), D).tag(&["p", &hex32(7, 1)]));
            events.push(
                Ev::new(10_002, &author, T + n, &hex32(5, n), D)
                    .tag(&["r", A, "read"])
                    .tag(&["r", B]),
            );
            events.push(Ev::new(10_002, &author, T, &hex32(6, n), D).tag(&["r", ALIAS]));
        }
    }
    rig.write(&events).await;
    // One first byte has 10 rows of a kind, versions and what they name: two of them are under K, and one is under its half.
    let report = rig.run_k(D, 24).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let one = |kind: u16, columns: &str, name: &str| {
        format!(
            "SELECT DISTINCT lower(hex(pubkey)) AS author, {columns} \
             FROM (SELECT * FROM events WHERE kind = {kind} ORDER BY created_at DESC, id ASC LIMIT 1 BY pubkey) \
             ARRAY JOIN tags AS t WHERE t[1] = '{name}' ORDER BY ALL"
        )
    };
    let follows = rig.read(&one(3, "t[2]", "p")).await;
    assert_eq!(follows.len(), 24);
    assert_eq!(rig.read(&open(3)).await, follows);
    let lists = rig.read(&one(10_002, "t[2], t[3]", "r")).await;
    assert_eq!(lists.len(), 24);
    assert_eq!(rig.read(LISTS).await, lists);
    let kinds: Vec<(String, u64)> = rig
        .db
        .query_log(
            "SELECT extract(query_id, '^bulk:[^:]+:(.+)[.]') AS k, count() FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND k IN ('list_span', 'write_relay_span') \
             GROUP BY k HAVING count() >= 3 ORDER BY k",
            2,
        )
        .await;
    assert_eq!(
        kinds,
        [
            ("list_span".to_owned(), 6),
            ("write_relay_span".to_owned(), 3)
        ]
    );
}

/// The counts of each key at the cut `{x}`, by the direct query over `events`: the first event that is no group message
/// and of no restricted kind, the kind 1 events without and with an `e` tag that is no mention, the reactions of others
/// whose last `p` tag with a key is the key, the reports of others that name it, and its own. A kind at `meta` has no tag
/// to say so. The events of May 2026, that came again after their month was removed, count in nothing.
const AUTHOR_COUNTS_DIRECT: &str = "\
WITH e AS (SELECT kind, pubkey, created_at, level, tags,
                  arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'p' AND match(t[2], '^[0-9a-f]{64}$'), tags)) AS keys,
                  arrayCount(t -> t[1] = 'e' AND t[4] != 'mention', tags) > 0 AS replies
           FROM events FINAL
           WHERE ins <= {x} AND kind NOT IN (445, 1059) AND level != 'meta'
             AND toYYYYMM(toDateTime(least(created_at, 4294967295))) != 202605)
SELECT key, min(first), sum(a), sum(b), sum(c), sum(d), sum(s) FROM (
  SELECT lower(hex(pubkey)) AS key, created_at AS first, 0 AS a, 0 AS b, 0 AS c, 0 AS d, 0 AS s
  FROM events FINAL WHERE ins <= {x} AND kind NOT IN (4, 78, 445, 1059, 30078) AND toYYYYMM(toDateTime(least(created_at, 4294967295))) != 202605
  UNION ALL SELECT lower(hex(pubkey)), 18446744073709551615, NOT replies, replies, 0, 0, 0 FROM e WHERE kind = 1
  UNION ALL SELECT keys[-1], 18446744073709551615, 0, 0, 1, 0, 0 FROM e
            WHERE kind = 7 AND notEmpty(keys) AND keys[-1] != lower(hex(pubkey))
  UNION ALL SELECT arrayJoin(arrayDistinct(keys)) AS k, 18446744073709551615, 0, 0, 0, 1, 0 FROM e
            WHERE kind = 1984 AND k != lower(hex(pubkey))
  UNION ALL SELECT lower(hex(pubkey)), 18446744073709551615, 0, 0, 0, 0, 1 FROM e WHERE kind = 1984)
GROUP BY key ORDER BY key";

const AUTHOR_COUNTS: &str = "\
SELECT lower(hex(pubkey)), min(first_ca), sum(posts), sum(replies), sum(reactions_recd), sum(reports_recd), sum(reports_sent)
FROM author_counts FINAL WHERE ins <= {x} GROUP BY pubkey ORDER BY pubkey";

// Property: at each cut the counts of a key are those of the events stored up to it: a note whose only `e` tag is a
// mention, and a quote, are posts; a marked and a positional reply are replies; a reaction counts once, for the last
// key that it names, whatever its content; a report counts once for each key that it names, and two reports of one
// author against one key count twice; nobody reacts to or reports himself; an event of a restricted kind, a group
// message and an event of a removed month that came again count in nothing, and a key that only others name has no first
// time. A rebuild gives the same rows, one per key and insert day though the events of a key lie in several months.
// Source of truth: the direct query over `events`, which reads the keys in hex, and the rows written here.
#[tokio::test]
async fn author_counts_equals_direct() {
    let rig = Rig::new().await;
    rig.ch(
        "INSERT INTO prune_log VALUES (1, now64(3), 'keep', '[202605]', ['events', 'sightings'], 'done', 1, 1, now64(3))",
    )
    .await;
    // a ends with a zero byte; it signs, and others name it, on one insert day
    let a = hex32(1, 0x100);
    let [b, c, named] = [2_u8, 3, 0xab].map(|n| hex32(n, u64::from(n)));
    let id = hex32(4, 4);
    let mut events: Vec<Ev> = Vec::new();
    let mut add = |ev: Ev| {
        let n = u64::try_from(events.len()).unwrap();
        events.push(Ev {
            id: hex32(0xe0, n),
            ..ev
        });
    };
    for (ins, at) in [(D, T), (D + 1, T - 40 * DAY), (D + 1, T + DAY), (D + 2, 5)] {
        let ev = |kind: u16, by: &str| Ev::new(kind, by, at + 7, "", ins);
        add(ev(1, &a).tag(&["e", &id, "", "root"]));
        add(ev(1, &a).tag(&["e", &id]).tag(&["p", &b]));
        add(ev(1, &a).tag(&["e", &id, "", "mention"]));
        add(ev(1, &a).tag(&["q", &id]));
        add(ev(1, &c).tag(&["e", &id]).level("meta"));
        add(ev(7, &a).tag(&["p", &c]).tag(&["p", &b]).text("-"));
        add(ev(7, &a).tag(&["p", &named]).tag(&["p", "npub1"]));
        add(ev(7, &a).tag(&["p", &b]).tag(&["p", &a]));
        add(ev(7, &a));
        add(ev(1984, &b)
            .tag(&["p", &a, "spam"])
            .tag(&["p", &a])
            .tag(&["p", &b]));
        add(ev(1984, &b).tag(&["p", &a, "spam"]).tag(&["p", &named]));
        add(ev(1984, &c).tag(&["p", &a]).level("meta"));
        for kind in [445, 1059] {
            add(ev(kind, &hex32(9, ins.unsigned_abs().into())).tag(&["p", &b]));
        }
    }
    // its first events are a group message and one of each restricted kind, which give it no first time; a key with a
    // private message alone has no row
    for kind in RESTRICTED {
        add(Ev::new(kind.0, &a, 1, "", D));
    }
    add(Ev::new(445, &a, 2, "", D));
    add(Ev::new(4, &hex32(7, 7), 1, "", D));
    // the month of these was removed
    for by in [&a, &hex32(8, 8)] {
        add(Ev::new(1, by, T - 200 * DAY, "", D + 1));
        add(Ev::new(7, by, T - 200 * DAY, "", D + 1).tag(&["p", &b]));
    }
    rig.write(&events).await;
    rig.run(D + 2).await;

    let at = |sql: &str, cut: i32| sql.replace("{x}", &cut.to_string());
    let mut cuts = Vec::new();
    for cut in [D, D + 1, D + 2] {
        let direct = rig.read(&at(AUTHOR_COUNTS_DIRECT, cut)).await;
        assert_eq!(rig.read(&at(AUTHOR_COUNTS, cut)).await, direct, "{cut}");
        cuts.push(direct);
    }
    let of_the_first = [
        format!("{a} {} 2 2 0 2 0", T + 7),
        format!("{b} {} 0 0 1 0 2", T + 7),
        format!("{c} {} 0 0 0 0 0", T + 7),
        format!("{named} {} 0 0 1 1 0", u64::MAX),
    ];
    assert_eq!(cuts[0], of_the_first);

    let every = "SELECT hex(pubkey), * EXCEPT pubkey FROM author_counts FINAL ORDER BY ALL";
    let of_the_job = rig.read(every).await;
    let ran = rebuild::run(
        rig.job(),
        &["author_counts"],
        Removed::Keep,
        after(D + 2),
        ONE,
    )
    .await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.read(every).await, of_the_job);
    let rows = "SELECT count() = uniqExact(pubkey, ins) FROM author_counts";
    assert_eq!(rig.read(rows).await, ["1"]);
}

// Property: a key that ends with a zero byte keeps its own events and those that name it, in the day job as in a rebuild.
// Source of truth: the events written here.
#[tokio::test]
async fn author_counts_of_a_key_that_ends_with_zero() {
    let rig = Rig::new().await;
    let (key, other) = (hex32(1, 0x100), hex32(2, 2));
    let ev = |kind: u16, by: &str, n: u64| Ev::new(kind, by, T + n, &hex32(0xe0, n), D);
    rig.write(&[
        ev(1, &key, 1),
        ev(7, &other, 2).tag(&["p", &key]),
        ev(1984, &other, 3).tag(&["p", &key]),
    ])
    .await;
    rig.run(D).await;
    let want = [
        format!("{key} {} 1 0 1 1 0", T + 1),
        format!("{other} {} 0 0 0 0 1", T + 2),
    ];
    let rows = AUTHOR_COUNTS.replace("{x}", &D.to_string());
    let of_the_job = rig.read(&rows).await;
    let ran = rebuild::run(rig.job(), &["author_counts"], Removed::Keep, after(D), ONE).await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.read(&rows).await, want, "a rebuild");
    assert_eq!(of_the_job, want, "the day job");
}
