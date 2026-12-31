//! The tables of the arrival times (docs/spec/statistics.md#delay-first, #relay-lag): `delay_first` and `relay_lag`.

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_store::ops::prune::{self, Month};

use crate::rebuild::prune_before;
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, TABLES, after, hex32};
use crate::run::{apart, limited, memory, sent, slice};

const HOUR: u64 = 3_600;
pub(crate) const C: &str = "wss://c.example";
/// 2026-12-09 12:00 UTC.
const NOON: u64 = T + 12 * HOUR;
/// 2026-05-23, which no session covers but those that a test names.
const OLD: u64 = T - 200 * DAY;

const DELAYS: &str =
    "SELECT kind, month, b, toString(late) AS l, ins, n FROM delay_first FINAL ORDER BY ALL";

/// The definition over the record, by address: 4 is a pseudo relay. The bucket of a delay is the number of
/// its binary digits. Each late arrival is compared with every session.
const DELAYS_DIRECT: &str = "\
WITH
new AS (SELECT any(kind) AS kind, created_at, id, min(ins) AS day FROM events GROUP BY created_at, id),
live AS (SELECT created_at, id, relay, first_seen, ins FROM sightings
         WHERE src = 0 AND method IN ('live', 'live_auth') AND relay != 4),
first AS (SELECT new.kind AS kind, new.created_at AS at, new.id AS id, new.day AS day,
                 argMin((live.relay, live.first_seen), (live.first_seen, live.relay)) AS one,
                 toInt128(toUnixTimestamp(one.2)) - toInt128(at) AS delay
          FROM new INNER JOIN live ON live.created_at = new.created_at AND live.id = new.id
          WHERE live.ins <= new.day AND new.kind != 1059 GROUP BY kind, at, id, day),
late AS (SELECT kind, at, id, day, one.1 AS relay,
                count() OVER (PARTITION BY day, one.1, toStartOfMinute(one.2)) AS together
         FROM first WHERE delay >= 3600),
asked AS (SELECT relay, t_from, t_to, filter, toUnixTimestamp(ended) AS ended
          FROM sessions FINAL WHERE method != 'live' AND status != 'open'),
known AS (SELECT DISTINCT late.id AS id FROM late CROSS JOIN asked
          WHERE asked.relay != late.relay AND asked.t_from <= late.at AND late.at < asked.t_to
            AND asked.ended < 86400 * late.day AND late.kind NOT IN (4, 78, 30078)
            AND position(asked.filter, concat('\"second\":', toString(late.at), ',')) = 0
            AND NOT arrayExists(run -> run[1] <= late.kind AND late.kind <= run[2],
                                JSONExtract(asked.filter, 'skipped', 'Array(Array(UInt32))'))
            AND (NOT JSONHas(asked.filter, 'kept')
                 OR arrayExists(run -> run[1] <= late.kind AND late.kind <= run[2],
                                JSONExtract(asked.filter, 'kept', 'Array(Array(UInt32))'))))
SELECT kind, toYYYYMM(toDateTime(least(at, 4294967295))) AS month,
       multiIf(delay < 0, -1, delay = 0, 0, toInt8(length(trimLeft(bin(toUInt64(delay)), '0')))) AS b,
       multiIf(delay < 3600, 'no', id IN (SELECT id FROM late WHERE together >= 20), 'sync',
               id IN (SELECT id FROM known), 'backdated', 'unclassified') AS l,
       day, count()
FROM first GROUP BY kind, month, b, l, day ORDER BY ALL";

pub(crate) const LAGS: &str = "SELECT relay, month, b, ins, n FROM relay_lag FINAL ORDER BY ALL";

/// The definition over the record, where relay 3 is an alias of 1, and 4 a pseudo relay: of each pair that arrived live
/// on its first insert day, the milliseconds after the first live arrival of the event up to that day, when the
/// author's last list up to `created_at` among those stored up to that day names an address of the relay with no marker
/// or `write`.
pub(crate) const LAGS_DIRECT: &str = "\
WITH
seen AS (SELECT created_at AS at, id, if(relay = 3, 1, relay) AS relay, ins, toUnixTimestamp64Milli(first_seen) AS ms,
                src = 0 AND method IN ('live', 'live_auth') AS live
         FROM sightings WHERE relay != 4),
pair AS (SELECT at, id, relay, min(ins) AS day FROM seen GROUP BY at, id, relay),
came AS (SELECT pair.at AS at, pair.id AS id, pair.relay AS relay, pair.day AS day, min(seen.ms) AS ms
         FROM pair INNER JOIN seen ON seen.at = pair.at AND seen.id = pair.id AND seen.relay = pair.relay
         WHERE seen.live AND seen.ins = pair.day GROUP BY at, id, relay, day),
lag AS (SELECT came.at AS at, came.id AS id, came.relay AS relay, came.day AS day, any(came.ms) - min(seen.ms) AS lag
        FROM came INNER JOIN seen ON seen.at = came.at AND seen.id = came.id
        WHERE seen.live AND seen.ins <= came.day GROUP BY at, id, relay, day),
held AS (SELECT lag.id AS id, lag.day AS day, argMax(list.tags, (list.created_at, bitNot(list.id))) AS tags
         FROM lag INNER JOIN events AS e ON e.id = lag.id INNER JOIN events AS list ON list.pubkey = e.pubkey
         WHERE list.kind = 10002 AND list.created_at <= e.created_at AND list.ins <= lag.day GROUP BY id, day),
named AS (SELECT DISTINCT held.id AS id, held.day AS day, if(relays.id = 3, 1, relays.id) AS relay
          FROM (SELECT id, day, arrayJoin(tags) AS tag FROM held) AS held INNER JOIN relays ON relays.url = held.tag[2]
          WHERE held.tag[1] = 'r' AND held.tag[3] IN ('', 'write'))
SELECT lag.relay AS relay, toYYYYMM(toDateTime(least(lag.at, 4294967295))) AS month,
       if(lag.lag = 0, 0, length(trimLeft(bin(toUInt64(lag.lag)), '0'))) AS b, lag.day AS day, count()
FROM lag INNER JOIN named ON named.id = lag.id AND named.day = lag.day AND named.relay = lag.relay
GROUP BY relay, month, b, day ORDER BY ALL";

/// The rows that a test adds to the record, written at once.
#[derive(Default)]
pub(crate) struct Rows {
    pub(crate) events: Vec<Ev>,
    copies: Vec<String>,
}

/// An event of `Rows`: its kind, its `created_at` and its id.
pub(crate) type Key = (u16, u64, String);

impl Rows {
    /// A new event of the insert day `ins` with its copies on that day.
    pub(crate) fn event(
        &mut self,
        author: u8,
        kind: u16,
        at: u64,
        ins: i32,
        copies: &[Copied],
    ) -> Key {
        let n = u64::try_from(self.events.len()).unwrap();
        let id = hex32(u8::try_from(ins - D + 1).unwrap(), n);
        let author = hex32(author, 1);
        self.events
            .push(Ev::new(kind, &author, at, &id, ins).unseen());
        let key = (kind, at, id);
        self.copies(&key, ins, copies);
        key
    }

    /// Copies of an event that came on the insert day `ins`.
    pub(crate) fn copies(&mut self, (kind, at, id): &Key, ins: i32, copies: &[Copied]) {
        for (relay, method, ms) in copies {
            let src = u8::from(*method == "import");
            self.copies.push(format!(
                "({at}, unhex('{id}'), {relay}, '{method}', {src}, fromUnixTimestamp64Milli({ms}), {ins}, {kind})"
            ));
        }
    }

    pub(crate) async fn write(self, rig: &Rig) {
        if !self.events.is_empty() {
            rig.write(&self.events).await;
        }
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            self.copies.join(", ")
        ))
        .await;
    }
}

/// A copy of an event: the relay, the method and its `first_seen` in Unix milliseconds.
pub(crate) type Copied = (u32, &'static str, u64);

/// The step of `relay_lag` and those that it waits for.
const LAG_STEPS: [&str; 3] = ["current", "write_relay_span", "relay_lag"];
const BOTH_STEPS: [&str; 4] = ["delay_first", "current", "write_relay_span", "relay_lag"];

/// A rig with the relay 5 (`C`) too. Up to the insert day `last` the job runs the steps of `tables` alone: the
/// checkpoint of each other table is there already.
pub(crate) async fn rig(tables: &[&str], last: i32) -> Rig {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES (5, '{C}', 'clearnet', 5)"
    ))
    .await;
    for table in TABLES.iter().filter(|table| !tables.contains(table)) {
        rig.checkpoint(table, last, "ok").await;
    }
    rig
}

/// A closed session: the relay, the method, the window `[from, to)`, the note of the filter and the end in Unix
/// milliseconds.
type Asked<'a> = (u32, &'a str, (u64, u64), &'a str, u64);

async fn sessions(rig: &Rig, rows: &[Asked<'_>]) {
    let rows: Vec<String> = (1..)
        .zip(rows)
        .map(|(id, (relay, method, (from, to), note, ended))| {
            let filter = format!(r#"{{"since":{from},"until":{},{note}}}"#, to - 1);
            format!(
                "({id}, {relay}, 'anon', '{method}', '{filter}', {from}, {to}, fromUnixTimestamp64Milli({}), \
                 fromUnixTimestamp64Milli({ended}), 'ok')",
                ended - 1
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

const EPHEMERAL: &str = r#""skipped":[[20000,29999]]"#;

/// Runs the step of `table` for the days from `D` on again, in slices of `k` rows, then rebuilds it: no row changes. With
/// the `k` of a test the events of one burst, or of one bucket, lie in two slices or more.
pub(crate) async fn runs_again(rig: &Rig, table: &str, rows: &str, last: i32, k: u64) {
    let before = rig.read(rows).await;
    rig.checkpoint(table, D - 1, "ok").await;
    let report = rig.run_k(last, k).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(rig.read(rows).await, before, "a second run");
    rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    rebuilt(rig, &[table], last).await;
    assert_eq!(rig.read(rows).await, before, "a rebuild");
}

async fn rebuilt(rig: &Rig, tables: &[&str], last: i32) {
    let report = rebuild::run(rig.job(), tables, Removed::Keep, after(last), ONE).await;
    let report = report.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

// Property: each new event with a live arrival is in the bucket of its first one, in whole seconds, and an arrival of 1
// h or more has its class: `sync` with 20 or more of one address in one UTC minute and one insert day, also when they
// are of two months, and not with 19 or by two addresses of a relay; `backdated` when a history session of another
// address, also one of the same relay, covered its second for its kind and ended before the insert day; else
// `unclassified`: after a session that ended at the first instant of that day, of the address itself, open, live, that
// skipped the kind, that was saturated in the second, or outside its window, and for a kind whose absence no session
// proves. An arrival before `created_at` is -1, also for the last second that a relay can send. A gift wrap, an event
// with no live row and one stored before are in no row. A second run of the days, when the table of the coverage holds
// them already, and a rebuild write the same rows. Source of truth: the rows by hand, one kind per case, and the direct
// query.
#[tokio::test]
async fn delay_first_late_classes() {
    let rig = rig(&["delay_first", "coverage_span", "coverage_month"], D + 1).await;
    let mut rows = Rows::default();
    // Each case has minutes of its own, so it makes no burst with another one.
    let mut minute = NOON;
    let mut next = || {
        minute += 60;
        minute * 1_000
    };
    let mut one = |kind, at, relay| {
        rows.event(1, kind, at, D, &[(relay, "live", next())]);
    };
    // The window of relay 2 that ended the day before.
    let known = T - 30 * DAY;
    one(1010, known, 1);
    one(1011, known, 2);
    one(4, known, 1);
    for (kind, day) in [
        (1012, 1),
        (1013, 2),
        (1014, 3),
        (1015, 4),
        (1016, 4),
        (1017, 5),
        (1018, 5),
    ] {
        one(kind, OLD + day * DAY, 1);
    }
    for at in [-1, 0, 99, 100] {
        one(1019, (OLD + 6 * DAY).checked_add_signed(at).unwrap(), 1);
    }
    for second in [4, 5, 6] {
        one(1020, OLD + 7 * DAY + second, 1);
    }
    one(1021, OLD + 8 * DAY + 5, 1);
    one(1022, OLD + 9 * DAY, 1);
    one(1023, 1_500_000_000, 1);
    // The last second of November and the first one of December.
    one(1024, T - 8 * DAY - 1, 1);
    one(1024, T - 8 * DAY, 1);

    let at = next() / 1_000;
    let last_ms = at * 1_000 + 999;
    let mut live = |kind, created_at, copies: &[Copied]| rows.event(1, kind, created_at, D, copies);
    live(1059, T - 2 * DAY, &[(1, "live", last_ms)]);
    live(1030, at - 3_600, &[(1, "live", last_ms)]);
    live(1030, at - 3_599, &[(1, "live", last_ms)]);
    for created_at in [at + 1, 1 << 63, u64::MAX] {
        live(1031, created_at, &[(1, "live", last_ms)]);
    }
    for delay in 0..5 {
        live(1032, at - delay, &[(1, "live", last_ms)]);
    }
    live(
        1033,
        at,
        &[
            (1, "req", last_ms),
            (2, "neg", last_ms),
            (5, "import", last_ms),
            (4, "import", 1),
        ],
    );
    live(
        1034,
        at,
        &[
            (5, "import", 1),
            (2, "req", at * 1_000),
            (1, "live_auth", at * 1_000 + 8_000),
        ],
    );
    // In one millisecond the relay with the lowest id is the first: 1 with the session of 2, then 2 alone with its own.
    live(1035, known, &[(2, "live", last_ms), (1, "live", last_ms)]);
    live(
        1036,
        known,
        &[(5, "live", last_ms + 1), (2, "live", last_ms + 1)],
    );

    let mut burst = |kind, relays: &[u32], n: u64, created_at: &dyn Fn(u64) -> u64| {
        let start = next();
        for i in 0..n {
            let relay = relays[usize::try_from(i).unwrap() % relays.len()];
            rows.event(
                1,
                kind,
                created_at(i),
                D,
                &[(relay, "live", start + i * 2_800)],
            );
        }
        start
    };
    burst(1001, &[5], 20, &|i| {
        if i < 10 {
            T - 60 * DAY + i
        } else {
            T - 20 * DAY + i
        }
    });
    burst(1003, &[5], 21, &|i| OLD + i);
    burst(1004, &[1, 3], 20, &|i| OLD + i);
    burst(1005, &[1, 5], 20, &|i| OLD + i);
    let start = burst(1002, &[5], 19, &|i| OLD + i);
    // The minute of the 19 has 5 more arrivals that are not late, and the first one of the next minute is late.
    for i in 0..5 {
        rows.event(
            1,
            1002,
            start / 1_000 - 10 + i,
            D,
            &[(5, "live", start + i * 1_000)],
        );
    }
    rows.event(1, 1002, OLD + 19, D, &[(5, "live", start + 60_000)]);
    // Stored the day before with no live copy.
    let stored = Ev::new(1040, &hex32(1, 1), T - 9 * HOUR, &hex32(9, 1), D - 1).unseen();
    rig.write(std::slice::from_ref(&stored)).await;
    rows.copies(
        &(1040, stored.at, stored.id),
        D,
        &[(2, "live", NOON * 1_000)],
    );
    // The last minute of the day, one half of it written after midnight.
    let midnight = (T + DAY) * 1_000;
    for i in 0..10 {
        rows.event(1, 1041, OLD + i, D, &[(5, "live", midnight - 60_000 + i)]);
    }
    rows.write(&rig).await;

    let day = |n: u64| (OLD + n * DAY, OLD + n * DAY + 100);
    let saturated = |at: u64| {
        format!(
            r#"{EPHEMERAL},"saturated":[{{"second":{},"kinds":[1]}}]"#,
            at + 5
        )
    };
    let before = T * 1_000 - 1;
    sessions(
        &rig,
        &[
            (2, "req", (T - 90 * DAY, T - DAY), EPHEMERAL, before - 9_000),
            (3, "neg", day(1), EPHEMERAL, before),
            (5, "req", day(2), EPHEMERAL, before + 1),
            (5, "neg", day(3), EPHEMERAL, before),
            (
                5,
                "req",
                day(4),
                r#""skipped":[[1015,1015],[20000,29999]]"#,
                before,
            ),
            (
                5,
                "req",
                day(5),
                r#""kept":[[1017,1017],[2000,2001]]"#,
                before,
            ),
            (5, "req", day(6), EPHEMERAL, before),
            (5, "req", day(7), &saturated(day(7).0), before),
            (5, "req", day(8), &saturated(day(8).0), before),
            (2, "req", day(8), EPHEMERAL, before),
            (5, "live", day(9), EPHEMERAL, before),
        ],
    )
    .await;
    let (from, to) = day(9);
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (90, 5, 'anon', 'req', '{{\"since\":{from},\"until\":{to}}}', {from}, {to}, {}, 0, 'open'), \
         (91, 2, 'anon', 'req', '{{\"since\":{from},\"until\":{to}}}', {from}, {from}, {}, {}, 'refused')",
        T - 9,
        T - 9,
        T - 8
    ))
    .await;

    rig.run(D).await;
    let of = |row: &str| format!("{row} {D} 1");
    let many = |row: &str, n: u32| format!("{row} {D} {n}");
    let mut expected = [
        "4 202611 22 unclassified",
        "1010 202611 22 backdated",
        "1011 202611 22 unclassified",
        "1012 202605 25 backdated",
        "1013 202605 25 unclassified",
        "1014 202605 25 backdated",
        "1015 202605 25 unclassified",
        "1016 202605 25 backdated",
        "1017 202605 25 backdated",
        "1018 202605 25 unclassified",
        "1021 202605 24 backdated",
        "1022 202606 24 unclassified",
        "1023 201707 29 unclassified",
        "1024 202611 20 backdated",
        "1024 202612 20 backdated",
        "1030 202612 12 no",
        "1030 202612 12 unclassified",
        "1031 202612 -1 no",
        "1032 202612 0 no",
        "1032 202612 1 no",
        "1032 202612 3 no",
        "1034 202612 4 no",
        "1035 202611 22 backdated",
        "1036 202611 22 unclassified",
    ]
    .map(of)
    .to_vec();
    expected.extend([
        many("1001 202610 23 sync", 10),
        many("1001 202611 21 sync", 10),
        many("1002 202605 25 unclassified", 20),
        many("1002 202612 4 no", 5),
        many("1003 202605 25 sync", 21),
        many("1004 202605 25 unclassified", 20),
        many("1005 202605 25 unclassified", 20),
        many("1019 202605 25 backdated", 2),
        many("1019 202605 25 unclassified", 2),
        many("1020 202605 24 backdated", 2),
        many("1020 202605 24 unclassified", 1),
        many("1031 210602 -1 no", 2),
        many("1032 202612 2 no", 2),
        many("1041 202605 25 unclassified", 10),
    ]);
    expected.sort();
    let sorted = async || {
        let mut rows = rig.read(DELAYS).await;
        rows.sort();
        rows
    };
    assert_eq!(sorted().await, expected);
    assert_eq!(rig.read(DELAYS).await, rig.read(DELAYS_DIRECT).await);

    // The session that ended on the insert day before is known now, and the other half of the minute is a day of its own.
    let mut rows = Rows::default();
    rows.event(1, 1013, OLD + 2 * DAY, D + 1, &[(1, "live", midnight + 9)]);
    for i in 10..20 {
        rows.event(
            1,
            1041,
            OLD + i,
            D + 1,
            &[(5, "live", midnight - 60_000 + i)],
        );
    }
    rows.write(&rig).await;
    rig.run(D + 1).await;
    expected.extend([
        format!("1013 202605 25 backdated {} 1", D + 1),
        format!("1041 202605 25 unclassified {} 10", D + 1),
    ]);
    expected.sort();
    assert_eq!(sorted().await, expected);
    assert_eq!(rig.read(DELAYS).await, rig.read(DELAYS_DIRECT).await);
    runs_again(&rig, "delay_first", DELAYS, D + 1, 40).await;
}

/// A relay list of the author with its entries `(url, marker)`, which no live copy brought.
pub(crate) fn list(rows: &mut Rows, author: u8, at: u64, ins: i32, entries: &[(&str, &str)]) {
    rows.event(author, 10_002, at, ins, &[(2, "req", (at + 9) * 1_000)]);
    let list = rows.events.pop().unwrap();
    let list = entries
        .iter()
        .fold(list, |list, (url, marker)| match *marker {
            "" => list.tag(&["r", url]),
            marker => list.tag(&["r", url, marker]),
        });
    rows.events.push(list);
}

// Property: a copy that comes live on the day its pair is new counts once for its canonical relay, in the bucket of the
// milliseconds after the first live arrival of the event anywhere, when the list that the author held at `created_at`
// names the relay for writes: 0 for the first one and for one of the same millisecond, the powers of two and their
// neighbours below 1 s and above it. A list that names two addresses of a relay counts it once. No row for a `read`
// relay, one with a marker that NIP-65 does not know, a relay of a later list only, one that the list in force at
// `created_at` names no more, an author with no list or a later one only, a list that came on a day after the pair, also
// in a rebuild, and for a pair that came by a request, an
// import or on a day before its live copy, whose times are no arrival either. A live copy of a later day, with an
// earlier time too, changes no row of the day before. A second run of the days and a rebuild write the same rows.
// Source of truth: the rows by hand, and the direct query.
#[tokio::test]
async fn relay_lag_declared_only() {
    let rig = rig(&LAG_STEPS, D + 1).await;
    let x = NOON * 1_000;
    let mut rows = Rows::default();
    let nowhere = "wss://nowhere.example";
    let first = [
        (A, ""),
        (ALIAS, "write"),
        (C, "write"),
        (B, "read"),
        (B, "both"),
        (nowhere, ""),
    ];
    list(&mut rows, 1, T - 10 * DAY, D, &first);
    list(&mut rows, 1, T + 100, D, &[(B, "write")]);
    list(&mut rows, 3, T + 500, D, &[(A, "")]);
    let mut live = |at, copies: &[Copied]| rows.event(1, 1, at, D, copies);
    for lag in [0, 1, 2, 3, 999, 1_000, 1_023, 1_024] {
        live(T + 1, &[(1, "live", x), (5, "live", x + lag)]);
    }
    live(
        T + 2,
        &[(5, "live", x), (1, "live", x + 9), (3, "live_auth", x + 4)],
    );
    live(T + 3, &[(2, "live", x), (1, "live", x + 16)]);
    live(T + 99, &[(1, "live", x), (2, "live", x)]);
    live(T + 100, &[(1, "live", x), (2, "live", x)]);
    // Before the first list.
    live(T - 10 * DAY - 1, &[(1, "live", x)]);
    live(
        T + 4,
        &[
            (2, "req", x - 5_000),
            (5, "import", x - 9_000),
            (4, "import", 1),
            (1, "live", x),
        ],
    );
    live(
        T + 5,
        &[(1, "live", x), (5, "req", x - 10), (5, "live", x + 128)],
    );
    let asked = live(T + 6, &[(1, "live", x), (5, "req", x)]);
    let alone = live(T + 7, &[(1, "live", x)]);
    let later = live(T + 8, &[(5, "live", x + 64)]);
    rows.event(2, 1, T + 1, D, &[(1, "live", x)]);
    rows.event(3, 1, T + 1, D, &[(1, "live", x)]);
    rows.write(&rig).await;

    rig.run(D).await;
    let row =
        |relay: u32, month: u32, b: u32, ins: i32, n: u32| format!("{relay} {month} {b} {ins} {n}");
    let mut expected = vec![
        // The eight lags, T + 99, T + 4 to T + 7.
        row(1, 202_612, 0, D, 13),
        row(1, 202_612, 3, D, 1),
        row(1, 202_612, 5, D, 1),
        row(2, 202_612, 0, D, 1),
        // The lag 0, T + 2 and T + 8.
        row(5, 202_612, 0, D, 3),
        row(5, 202_612, 1, D, 1),
        row(5, 202_612, 2, D, 2),
        row(5, 202_612, 8, D, 1),
        row(5, 202_612, 10, D, 3),
        row(5, 202_612, 11, D, 1),
    ];
    assert_eq!(rig.read(LAGS).await, expected);
    assert_eq!(rig.read(LAGS_DIRECT).await, expected);

    let mut rows = Rows::default();
    let day = DAY * 1_000;
    rows.copies(&asked, D + 1, &[(5, "live", x + day)]);
    rows.copies(&alone, D + 1, &[(5, "live", x + day), (1, "live", x + day)]);
    rows.copies(&later, D + 1, &[(1, "live", x)]);
    rows.event(1, 1, T + 9, D + 1, &[(1, "live", x + day)]);
    // They hold for the pairs of `D`, and none of these counts by them.
    list(&mut rows, 1, T - 5 * DAY, D + 1, &[(A, ""), (B, "")]);
    list(&mut rows, 2, T - DAY, D + 1, &[(A, "")]);
    rows.event(2, 1, T + 2, D + 1, &[(1, "live", x + day)]);
    rows.write(&rig).await;
    rig.run(D + 1).await;
    // The two new events and T + 8 on the relay 1; the list in force names the relay 5 no more, so T + 7 does not count.
    expected.insert(1, row(1, 202_612, 0, D + 1, 3));
    assert_eq!(rig.read(LAGS).await, expected);
    assert_eq!(rig.read(LAGS_DIRECT).await, expected);
    runs_again(&rig, "relay_lag", LAGS, D + 1, 20).await;
}

// Property: a day with events and no live copy leaves both tables as they are and is done for them, as a day with no
// event. Source of truth: the rows written here, and the checkpoints.
#[tokio::test]
async fn no_live_arrival() {
    let rig = rig(&BOTH_STEPS, D + 1).await;
    let mut rows = Rows::default();
    list(&mut rows, 1, T - DAY, D, &[(B, "")]);
    rows.event(1, 1, T, D, &[(2, "req", NOON * 1_000)]);
    rows.write(&rig).await;
    // An event of a later day, so that the day between has none.
    rig.write(&[Ev::new(1059, &hex32(1, 1), T, &hex32(9, 9), D + 2)])
        .await;
    rig.run(D + 1).await;
    let count = "SELECT (SELECT count() FROM delay_first), (SELECT count() FROM relay_lag)";
    assert_eq!(rig.read(count).await, ["0 0"]);
    assert_eq!(rig.checkpoints().await, crate::day_job::all_at(D + 1));
}

// Property: on the last day of a year and the first one of the next, a row has the month of `created_at` and the insert
// day of its copy, though the first arrival of an event was a day, a month and a year before its next copy. Source of
// truth: the rows by hand, and the two direct queries.
#[tokio::test]
async fn at_the_end_of_a_month() {
    // 2027-01-01.
    let day = D + 23;
    let new_year = T + 23 * DAY;
    let rig = rig(&BOTH_STEPS, day).await;
    for table in BOTH_STEPS {
        rig.checkpoint(table, day - 2, "ok").await;
    }
    let ms = new_year * 1_000;
    let mut rows = Rows::default();
    list(&mut rows, 1, T, day - 1, &[(A, ""), (C, "")]);
    let old = rows.event(1, 1, new_year - 1, day - 1, &[(1, "live", ms - 1)]);
    rows.copies(&old, day, &[(5, "live", ms)]);
    rows.event(1, 1, new_year, day, &[(5, "live", ms)]);
    // Dated in the new year, and it came before it.
    rows.event(1, 1, new_year, day - 1, &[(1, "live", ms - 1)]);
    rows.write(&rig).await;
    rig.run(day).await;
    let (last, first) = (day - 1, day);
    let delays = [
        format!("1 202612 0 no {last} 1"),
        format!("1 202701 -1 no {last} 1"),
        format!("1 202701 0 no {first} 1"),
    ];
    assert_eq!(rig.read(DELAYS).await, delays);
    assert_eq!(rig.read(DELAYS_DIRECT).await, delays);
    let lags = [
        format!("1 202612 0 {last} 1"),
        format!("1 202701 0 {last} 1"),
        format!("5 202612 1 {first} 1"),
        format!("5 202701 0 {first} 1"),
    ];
    assert_eq!(rig.read(LAGS).await, lags);
    assert_eq!(rig.read(LAGS_DIRECT).await, lags);
}

// Property: when `prune --before` removed October, the next day job and a rebuild keep its rows of both tables. An event of
// it that comes again live, with a new relay and a new event of that month beside it, is in no row; the months after it
// count. Property (a stated limit): a burst of 10 events of October and 10 of November is `sync` in both months, also
// after the next day ran. In a rebuild the 10 of November, which are no burst alone, are `unclassified`: the record cannot
// say that there were more. Property (a stated limit): the pairs of an author whose one list is of October count in October
// and in December. The lists of a removed month still hold: a new pair of that author counts by them, and a rebuild has
// the same rows. Source of truth: the rows by hand, one kind per case, and docs/spec/statistics.md#delay-first,
// #relay-lag and #write-relay-span.
#[tokio::test]
async fn a_removed_month() {
    let rig = rig(&BOTH_STEPS, D + 1).await;
    let (october, november) = (T - 43 * DAY, T - 20 * DAY);
    // Each case has a minute of its own, so it makes no burst with another one.
    let [old, burst, listed] = [0, 60, 120].map(|second| (NOON + second) * 1_000);
    let day = DAY * 1_000;
    let mut rows = Rows::default();
    list(&mut rows, 1, T - 90 * DAY, D, &[(A, ""), (C, "")]);
    let copies = [(1, "live", old), (5, "live", old + 1)];
    let removed = rows.event(1, 1, october, D, &copies);
    for i in 0..20 {
        let at = if i < 10 { october } else { november };
        rows.event(4, 2, at, D, &[(1, "live", burst + i)]);
    }
    let copies = [(5, "live", listed), (1, "live", listed + 64)];
    for (author, at) in [(2, october), (3, november)] {
        list(&mut rows, author, at, D, &[(A, ""), (C, "")]);
        rows.event(author, 3, T, D, &copies);
    }
    rows.event(2, 3, october, D, &copies);
    rows.write(&rig).await;
    rig.run(D).await;
    let lines = |rows: &[(&str, i32, u32)]| {
        let lines = rows.iter().map(|(row, ins, n)| format!("{row} {ins} {n}"));
        lines.collect::<Vec<_>>()
    };
    let delays = lines(&[
        ("1 202610 22 unclassified", D, 1),
        ("2 202610 22 sync", D, 10),
        ("2 202611 21 sync", D, 10),
        ("3 202610 22 unclassified", D, 1),
        ("3 202612 16 unclassified", D, 2),
    ]);
    let lags = lines(&[
        ("1 202610 0", D, 1),
        ("1 202610 7", D, 1),
        ("1 202612 7", D, 2),
        ("5 202610 0", D, 1),
        ("5 202610 1", D, 1),
        ("5 202612 0", D, 2),
    ]);
    assert_eq!(rig.read(DELAYS).await, delays);
    assert_eq!(rig.read(LAGS).await, lags);

    prune_before(&rig, "2026-11").await;
    rebuilt(&rig, &["write_relay_span"], D).await;
    let mut rows = Rows::default();
    list(&mut rows, 1, T - 30 * DAY, D + 1, &[(A, "")]);
    rows.event(1, 1, october, D + 1, &[]);
    rows.events.last_mut().unwrap().id.clone_from(&removed.2);
    let copies = [1, 5, 2].map(|relay| (relay, "live", old + day));
    rows.copies(&removed, D + 1, &copies);
    rows.event(1, 1, october + 1, D + 1, &[(1, "live", old + day)]);
    let copies = [(2, "live", old + day), (1, "live", old + day + 2)];
    rows.event(1, 1, T, D + 1, &copies);
    rows.event(4, 2, T + DAY, D + 1, &[(1, "live", (T + DAY) * 1_000)]);
    for author in [2, 3] {
        rows.event(author, 3, T + 1, D + 1, &[(1, "live", listed + day)]);
    }
    rows.write(&rig).await;
    rig.run(D + 1).await;
    let next = D + 1;
    let delays = |burst: &str| {
        lines(&[
            ("1 202610 22 unclassified", D, 1),
            ("1 202612 17 unclassified", next, 1),
            ("2 202610 22 sync", D, 10),
            (&format!("2 202611 21 {burst}"), D, 10),
            ("2 202612 0 no", next, 1),
            ("3 202610 22 unclassified", D, 1),
            ("3 202612 16 unclassified", D, 2),
            ("3 202612 17 unclassified", next, 2),
        ])
    };
    let lags = lines(&[
        ("1 202610 0", D, 1),
        ("1 202610 7", D, 1),
        ("1 202612 0", next, 2),
        ("1 202612 2", next, 1),
        ("1 202612 7", D, 2),
        ("5 202610 0", D, 1),
        ("5 202610 1", D, 1),
        ("5 202612 0", D, 2),
    ]);
    assert_eq!(rig.read(DELAYS).await, delays("sync"));
    assert_eq!(rig.read(LAGS).await, lags);
    rebuilt(&rig, &["delay_first", "relay_lag"], next).await;
    assert_eq!(rig.read(DELAYS).await, delays("unclassified"));
    assert_eq!(rig.read(LAGS).await, lags);
}

// Property: an author has a list of June that names A and one of July that names C. After a round of `keep` that removes
// July alone, the list of July stays, as the newest of its author, and still holds: a new pair counts on C and not on A,
// and so do both after a rebuild of the lists and of the lag. A list that comes then ends it. Source of truth: the rows by
// hand, docs/spec/statistics.md#write-relay-span and docs/spec/data.md#present-state.
#[tokio::test]
async fn a_list_holds_after_its_month_is_removed() {
    let rig = rig(&LAG_STEPS, D + 1).await;
    rig.db.make_views().await;
    let x = NOON * 1_000;
    let mut rows = Rows::default();
    list(&mut rows, 1, T - 177 * DAY, D, &[(A, "")]);
    list(&mut rows, 1, T - 147 * DAY, D, &[(C, "")]);
    rows.event(1, 1, T, D, &[(1, "live", x), (5, "live", x + 64)]);
    // `keep` leaves the three newest months of the record: with these two, of an author with no list, July is not one.
    for days in [90, 60] {
        rows.event(2, 1, T - days * DAY, D, &[(1, "live", x)]);
    }
    rows.write(&rig).await;
    rig.run(D).await;
    let on_c = format!("5 202612 7 {D} 1");
    assert_eq!(rig.read(LAGS).await, [on_c.as_str()]);

    prune::keep(rig.db.store(), Month::parse("2026-07").unwrap())
        .await
        .unwrap();
    rig.locate().await;
    let months = "SELECT toYYYYMM(toDateTime(created_at)) AS month FROM events WHERE kind = 10002 ORDER BY month";
    assert_eq!(rig.read(months).await, ["202606", "202607"]);
    rebuilt(&rig, &["write_relay_span"], D).await;
    let mut next = Rows::default();
    let y = x + DAY * 1_000;
    next.event(1, 1, T + 1, D + 1, &[(1, "live", y), (5, "live", y + 64)]);
    list(&mut next, 1, T + 2, D + 1, &[(A, "")]);
    next.event(1, 1, T + 3, D + 1, &[(1, "live", y), (5, "live", y + 64)]);
    next.write(&rig).await;
    rig.run(D + 1).await;
    let new_on_a = format!("1 202612 0 {} 1", D + 1);
    let new_on_c = format!("5 202612 7 {} 1", D + 1);
    let lags = [new_on_a, on_c, new_on_c];
    assert_eq!(rig.read(LAGS).await, lags);
    let ends = "SELECT t_from, t_to FROM write_relay_span FINAL WHERE url = '' ORDER BY t_from";
    let ends = rig.read(ends).await;
    let [june, july] = [T - 177 * DAY, T - 147 * DAY];
    let spans = [(june, july), (july, T + 2), (T + 2, u64::MAX)];
    assert_eq!(ends, spans.map(|(from, to)| format!("{from} {to}")));
    rebuilt(&rig, &["write_relay_span", "relay_lag"], D + 1).await;
    assert_eq!(rig.read(LAGS).await, lags);
}

// Property: a day with one note reads the lists of its author and not those of 15,000 others, whose 90,000 rows are in
// `write_relay_span`: the statements of the two tables that say what an author declared read under half of these rows
// each. Source of truth: `system.query_log`, and the one row of each table by hand.
#[tokio::test]
async fn a_day_reads_the_lists_of_its_authors() {
    let rig = rig(&["write_relay_span", "relay_lag", "relay_first"], D).await;
    rig.ch(&format!(
        "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins) \
         SELECT SHA256(toString(number)) AS author, if(r = 0, '', concat('wss://r', toString(r), '.example')), '', {OLD}, \
                author, {}, 1, {D} - 1 FROM numbers(15000) ARRAY JOIN range(6) AS r",
        u64::MAX
    ))
    .await;
    let mut rows = Rows::default();
    list(&mut rows, 1, T - DAY, D, &[(A, "")]);
    rows.event(1, 1, T, D, &[(1, "live", NOON * 1_000)]);
    rows.write(&rig).await;
    rig.run(D).await;
    assert_eq!(rig.read(LAGS).await, [format!("1 202612 0 {D} 1")]);
    let first = "SELECT relay, declared, arrived_first, arrived_live FROM relay_first FINAL";
    assert_eq!(rig.read(first).await, ["1 yes 1 1"]);
    let read = "SELECT extract(query_id, '^bulk:[^:]+:([a-z_]+)[.]') AS kind, sum(read_rows) FROM system.query_log \
                WHERE type = 'QueryFinish' AND current_database = ? AND kind IN ('relay_first', 'relay_lag') \
                GROUP BY kind ORDER BY kind";
    let read: Vec<(String, u64)> = rig.db.query_log(read, 2).await;
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(read.iter().all(|(_, rows)| *rows < 45_000), "{read:?}");
}

// Property: a day of 100,000 events, whose join of the working tables does not fit one statement, gives both tables the
// rows of a run with no limit: the whole slice is refused its memory, and the statements that end well name parts that do
// not overlap. Source of truth: the run with no limit, the two direct queries, and `system.query_log`.
#[tokio::test]
async fn a_join_over_the_limit_is_cut() {
    let rig = rig(&BOTH_STEPS, D).await;
    rig.write(&[Ev::new(10_002, &hex32(1, 1), OLD, &hex32(1, 1), D)
        .tag(&["r", A])
        .tag(&["r", C])])
        .await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, unhex('{}'), {T} - 40 * (number % 9000), toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {D} \
         FROM numbers(100000)",
        hex32(1, 1)
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin(if(id < unhex('80'), [1, 5], [1])) AS relay, 'live', 0, \
                fromUnixTimestamp64Milli(toInt64({T} * 1000 + cityHash64(id, relay) % 86400000)), {D}, 1 \
         FROM events WHERE kind = 1"
    ))
    .await;
    rig.run(D).await;
    let tables = [("delay_first", DELAYS), ("relay_lag", LAGS)];
    let mut whole = Vec::new();
    for ((table, rows), direct) in tables.into_iter().zip([DELAYS_DIRECT, LAGS_DIRECT]) {
        let rows = rig.read(rows).await;
        assert_eq!(rows, rig.read(direct).await, "{table}");
        assert_eq!(sent(&rig, table, 1).await.len(), 1);
        rig.checkpoint(table, D - 1, "ok").await;
        whole.push(rows);
    }

    // Measured: the whole slice of either table fails in each run up to 30 MB, and that of `delay_first` ends well at 34. A
    // slice of one event of `relay_lag` takes 22 MB. A refusal can come as code 734 in place of 241, and the step cuts the
    // slice for either. Most of the time goes to the cuts of the day pass, whose `day_pairs` takes 85 MB: a lower limit
    // makes more of them.
    let store = limited(&rig, &memory(27_000_000)).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let failed = report.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    for ((table, rows), whole) in tables.into_iter().zip(whole) {
        assert_eq!(rig.read(rows).await, whole, "{table}");
        let sent = sent(&rig, table, 4).await;
        assert!(sent[1].code != 0 && sent[1].whole_or_cut(), "{table}");
        let done = sent[1..].iter().filter(|s| s.code == 0);
        let parts: Vec<_> = done.map(|s| slice(&s.query)).collect();
        assert!(parts.len() > 1, "{table}");
        apart(&parts);
    }
}
