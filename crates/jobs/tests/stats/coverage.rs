//! The coverage of the sessions and the denominators of a count by month (docs/spec/statistics.md#coverage).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::failed;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::sql;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::coverage::{Count, CoverageAt, Denominators, denominators};

use crate::rig::{D, DAY, Ev, Numbers, ONE, Rig, Seen, T, TABLES, after, hex32};
use crate::run::{Sent, limited, memory, sent};

const HOUR: u64 = 3_600;
/// 2025-03-01 00:00 UTC.
const MARCH: u64 = 1_740_787_200;
const APRIL: u64 = MARCH + 31 * DAY;
const SEPTEMBER: u64 = 1_756_684_800;
const OCTOBER: u64 = SEPTEMBER + 30 * DAY;

/// The kinds that a default configuration skips, as a session notes them.
const EPHEMERAL: &str = r#""skipped":[[20000,29999]]"#;

/// The filter of the `req` session of the events before the `EOSE` of a live `REQ`: it asks no time.
const EARLY: &str = r#"{"limit":0,"skipped":[[20000,29999]]}"#;

/// A closed history session.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Walk {
    pub(crate) relay: u32,
    pub(crate) access: &'static str,
    pub(crate) method: &'static str,
    /// `[from, to)`, as every window here.
    pub(crate) asked: (u64, u64),
    pub(crate) written: (u64, u64),
    /// The member of `filter` with the kinds, or `""`.
    pub(crate) note: &'static str,
    pub(crate) status: &'static str,
    /// The insert day on which it ended.
    pub(crate) day: i32,
}

impl Walk {
    /// An `ok` session that covered all it asked.
    pub(crate) fn ok(relay: u32, asked: (u64, u64)) -> Walk {
        Walk {
            relay,
            access: "anon",
            method: "req",
            asked,
            written: asked,
            note: EPHEMERAL,
            status: "ok",
            day: D,
        }
    }

    /// A session that ended as `status` and covered nothing of what it asked.
    fn failed(relay: u32, method: &'static str, asked: (u64, u64), status: &'static str) -> Walk {
        Walk {
            method,
            written: (asked.0, asked.0),
            status,
            ..Walk::ok(relay, asked)
        }
    }

    fn filter(&self) -> String {
        let note = if self.note.is_empty() {
            String::new()
        } else {
            format!(",{}", self.note)
        };
        let until = self.asked.1 - 1;
        format!(r#"{{"since":{},"until":{until}{note}}}"#, self.asked.0)
    }
}

/// An event of the insert day `day`: the record has days to close only between two of its events.
async fn an_event(rig: &Rig, day: i32) {
    let at = u64::try_from(day).unwrap() * DAY;
    rig.write(&[Ev::new(1, &hex32(0xa2, 1), at, &hex32(0x20, at), day)])
        .await;
}

/// The event `n` of the insert day `ins`, created at `at` and seen that day on each of `relays`.
pub(crate) fn on(ins: i32, n: u64, at: u64, relays: &[u32]) -> Ev {
    let mut ev = Ev::new(1, &hex32(0xa1, 1), at, &hex32(0x10, n), ins);
    let seen = ev.seen[0];
    ev.seen = relays.iter().map(|&relay| Seen { relay, ..seen }).collect();
    ev
}

/// The sessions, each with its row at open and its final row, 10 s apart around noon of its day.
pub(crate) async fn walks(rig: &Rig, first_id: usize, walks: &[Walk]) {
    let rows: Vec<String> = walks
        .iter()
        .enumerate()
        .flat_map(|(i, w)| {
            let id = first_id + i;
            let start = u64::try_from(w.day).unwrap() * DAY + 12 * HOUR;
            let head = format!(
                "{id}, {}, '{}', '{}', '{}'",
                w.relay,
                w.access,
                w.method,
                w.filter()
            );
            [
                format!("({head}, 0, 0, {start}, 0, 'open')"),
                format!(
                    "({head}, {}, {}, {start}, {}, '{}')",
                    w.written.0,
                    w.written.1,
                    start + 10,
                    w.status
                ),
            ]
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// A start of collect at the second `at` with the `since` and the levels of its file.
pub(crate) async fn config(rig: &Rig, at: u64, since: u64, levels: &str) {
    rig.ch(&format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES ({at}, 'all', '{levels}', {since})"
    ))
    .await;
}

const LEVELS: &str = r#"{"7":"skip","default":"full","encrypted":"lean"}"#;

/// The kinds that tell the notes of `equals_sessions` apart: both ends of every run, their neighbours and both ends of
/// all kinds.
const KINDS: [u16; 10] = [0, 1, 2, 6, 7, 8, 19_999, 20_000, 29_999, 65_535];

fn skips(note: &str, kind: u16) -> bool {
    match note {
        "" => false,
        EPHEMERAL => (20_000..30_000).contains(&kind),
        r#""skipped":[[7,7],[20000,29999]]"# => kind == 7 || (20_000..30_000).contains(&kind),
        r#""skipped":[[0,1],[7,7]]"# => kind <= 1 || kind == 7,
        r#""kept":[[1,1],[7,7]]"# => kind != 1 && kind != 7,
        r#""kept":[]"# => true,
        _ => panic!("{note}"),
    }
}

/// The relay, the access and the method of a coverage row.
type Key = (u32, &'static str, &'static str);

/// `walks` by the key of their coverage row: the canonical relay of 3 is 1.
fn by_key(walks: &[Walk]) -> BTreeMap<Key, Vec<Walk>> {
    let mut keys: BTreeMap<Key, Vec<Walk>> = BTreeMap::new();
    for w in walks {
        let relay = if w.relay == 3 { 1 } else { w.relay };
        keys.entry((relay, w.access, w.method))
            .or_default()
            .push(*w);
    }
    keys
}

fn hours((from, to): (u64, u64)) -> impl Iterator<Item = u64> {
    (from..to).step_by(3_600)
}

// Property: after each of two days, both tables say of every hour, kind, month and status what the sessions that ended
// up to that day say: a kind of an hour is covered when one session wrote the hour and did not skip the kind; an hour
// is in `failed` with a status when a session of that status asked it and covered less than it asked; a month has the
// seconds that some session wrote, the kinds that one of its sessions skipped, and its sessions by status, and is
// written again only on a day with a session that asked it; an address counts for its canonical relay, and access and
// method stay apart. The spans are sorted and disjoint, two that touch differ in their kinds, and the runs of kinds are
// sorted and never touch. A relay with no session on the second day keeps its row. Repeat: the second day done again
// gives the same rows. Odd input: a session still open at the cut, one that ended after it, a live one, the events
// before the `EOSE` of a live `REQ`, whose filter has no `until`, a kept list with no kind.
// Then the denominators: a relay whose first event is younger than the month and one whose horizons take more than 10% of
// it, also for a kind that their audits did not ask, are collected and not covered, one whose horizons take 10% of it is
// covered; many small relays that covered it keep the plain ratio at 0.8 or more, and the large one that refused it takes
// the weighted share below: `low_coverage`, until the relays that covered it have more of the events.
// Source of truth: the walks as written here, tested hour by hour and kind by kind; the counts by hand.
#[tokio::test]
async fn coverage_tables_equal_sessions() {
    let rig = Rig::new().await;
    let all = sessions(&rig).await;

    for day in [D, D + 1] {
        rig.run(day).await;
        equals_sessions(&rig, &all, day, SINCE).await;
    }
    let rows = "SELECT (SELECT groupArray(tuple(* EXCEPT as_of)) FROM (SELECT * FROM coverage_span FINAL ORDER BY ALL)), \
                (SELECT groupArray(tuple(* EXCEPT as_of)) FROM (SELECT * FROM coverage_month FINAL ORDER BY ALL))";
    let before = rig.read(rows).await;
    rig.checkpoint("coverage_span", D, "ok").await;
    rig.checkpoint("coverage_month", D, "ok").await;
    let report = rig.run(D + 1).await;
    assert!(
        report.days[0].pass.is_none(),
        "the coverage reads no working table"
    );
    assert_eq!(rig.read(rows).await, before);

    let reader = rig.db.store_as(&rig.db.reader().await).await;
    let cut = u16::try_from(D + 1).unwrap();
    let of = async |kind| {
        let count = (202_509, kind);
        let found = denominators(&reader, &[count], cut).await.unwrap();
        found.get(&count).copied()
    };
    // Collected: 1, 2, 5, 6, 10 to 14 and the 41 small ones. Covered: 1 and the small ones, 100 but for its kinds and
    // 140 but for the kind 3. The plain ratio is 0.8 or more with 40 of 50. The weights: 100 of the relay 10, and 1 of
    // each of 44 others.
    let want = |covered: u32, weight: f64| {
        Some(Denominators {
            relays_collected: 50,
            relays_covered: covered.into(),
            weighted_share: Some(weight / 144.0),
            low_coverage: true,
        })
    };
    assert_eq!(of(None).await, want(40, 40.0));
    assert_eq!(of(Some(1)).await, want(41, 41.0));
    assert_eq!(of(Some(2)).await, want(42, 42.0));
    assert_eq!(of(Some(3)).await, want(41, 41.0));
    // Every session but the one of 100 skipped it.
    assert_eq!(of(Some(20_000)).await, want(1, 1.0));
    // The same of the relay 140 alone, for a count of now, from the windows of the whole time.
    let now = UNIX_EPOCH + Duration::from_secs(T + 2 * DAY);
    let windows = CoverageAt::read(&reader, (0, u64::MAX), None, now, usize::MAX).await;
    let windows = windows.unwrap().unwrap();
    for (kinds, covered) in [(&[][..], 0), (&[1], 1), (&[3], 0), (&[1, 3], 0)] {
        let month = (SEPTEMBER, OCTOBER - 1);
        let found = windows.covered(month, kinds, Some(140)).unwrap();
        assert_eq!(
            (found.relays_collected, found.relays_covered),
            (1, covered),
            "{kinds:?}"
        );
    }
    // With 429 events more in August the covered relay 101 brings the weighted share to 469 of 573, 0.82: both are over
    // the limit.
    rig.ch(&format!(
        "INSERT INTO relay_day (relay, day, ins, n) VALUES (101, {}, {D}, 429)",
        (SEPTEMBER - DAY) / DAY
    ))
    .await;
    let enough = Denominators {
        relays_collected: 50,
        relays_covered: 40,
        weighted_share: Some(469.0 / 573.0),
        low_coverage: false,
    };
    assert_eq!(of(None).await, Some(enough));
}

/// The start of the time that history asks for in `sessions`.
pub(crate) const SINCE: u64 = MARCH + 10 * DAY;

/// The start of collect and the closed history sessions of `coverage_tables_equal_sessions`, with rows on the relay 2
/// that are none.
pub(crate) async fn sessions(rig: &Rig) -> Vec<Walk> {
    config(rig, T - DAY, SINCE, LEVELS).await;

    // Every window is of whole hours, in the 90 days from 2025-02-01.
    let start = MARCH - 28 * DAY;
    let notes = [
        "",
        EPHEMERAL,
        r#""skipped":[[7,7],[20000,29999]]"#,
        r#""skipped":[[0,1],[7,7]]"#,
        r#""kept":[[1,1],[7,7]]"#,
        r#""kept":[]"#,
    ];
    let statuses = [
        "ok",
        "saturated",
        "interrupted",
        "refused",
        "no_credit",
        "violation",
    ];
    let mut all = Vec::new();
    for i in 0..90_u64 {
        // A fixed spread of windows, notes and statuses, with no number of its own to read anything from.
        let pick = |n: u64, of: u64| (i * 7_919 + n * 104_729) / 13 % of;
        let at = |n: u64, of: usize| usize::try_from(pick(n, u64::try_from(of).unwrap())).unwrap();
        let from = start + pick(1, 80 * 24) * HOUR;
        let asked = (from, from + (1 + pick(2, 10 * 24)) * HOUR);
        let status = statuses[at(3, statuses.len())];
        let written = match status {
            "ok" | "saturated" => asked,
            // A walk goes back from its end, so a part is the end of the window; the others cover nothing.
            "violation" => (asked.0, asked.0),
            _ => (
                asked.0 + pick(4, (asked.1 - asked.0) / HOUR) * HOUR,
                asked.1,
            ),
        };
        all.push(Walk {
            relay: [1, 2, 3, 5][at(5, 4)],
            access: ["anon", "auth"][at(6, 5) / 4],
            method: ["req", "neg"][at(7, 3) / 2],
            asked,
            written,
            note: notes[at(8, notes.len())],
            status,
            day: D + i32::from(i % 3 == 0),
        });
    }
    // Relay 6 has sessions on the first day only.
    all.push(Walk::ok(6, (MARCH, MARCH + HOUR)));
    all.extend(september(rig).await);
    walks(rig, 1, &all).await;
    // On relay 2: a session open since before the cut, one that ends on the day after both, a live one, and the events
    // before its `EOSE`.
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (501, 2, 'anon', 'req', '{{\"since\":0}}', 0, 0, {T}, 0, 'open'), \
         (502, 2, 'anon', 'req', '{{\"since\":0}}', 0, {MARCH}, {T}, {}, 'ok'), \
         (503, 2, 'anon', 'live', '{{}}', 0, {MARCH}, {T}, {}, 'ok'), \
         (504, 2, 'anon', 'req', '{EARLY}', 0, 0, {T}, {}, 'interrupted')",
        T + 2 * DAY,
        T + HOUR,
        T + 60
    ))
    .await;
    all
}

/// The confounding case, for 2025-09, on the first day: the sessions, written by the caller. With an event of July each,
/// the relay 10 with 100: 41 small relays (100 to 140) that covered the month, the last with a horizon of its kind 3
/// over it and one of its kind 4 over 3 days; 1 by two addresses, one half each; 10, refused; 12, with two horizons
/// over 3 days and a second of the month, by audits that did not ask kind 1, where 101 has one of 3 days; 14, one half by
/// `req` and the other by `neg`. The first event of 11 is of October. The relay 13 has a check of collect alone.
async fn september(rig: &Rig) -> Vec<Walk> {
    let month = (SEPTEMBER, OCTOBER);
    let half = SEPTEMBER + 15 * DAY;
    let july = SEPTEMBER - 50 * DAY;
    let mut events: Vec<Ev> = (0..100).map(|n| on(D, n, july + n, &[10])).collect();
    events.push(on(
        D,
        100,
        july,
        &(100..141).chain([3, 12, 14]).collect::<Vec<u32>>(),
    ));
    events.push(on(D, 101, OCTOBER, &[11]));
    rig.write(&events).await;
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
         (12, {}, 1, 'anon', {}, {}, 5, [(1, 1)]), (12, {}, 2, 'anon', {}, {}, 5, [(1, 1)]), \
         (101, {}, 2, 'anon', {}, {}, 5, []), (100, {}, 1, 'anon', {}, {SEPTEMBER}, 5, []), \
         (101, {}, 1, 'anon', {OCTOBER}, {}, 5, [])",
        T + HOUR,
        SEPTEMBER - DAY,
        SEPTEMBER + 2 * DAY,
        T + HOUR,
        SEPTEMBER + DAY,
        SEPTEMBER + 3 * DAY + 1,
        T + HOUR,
        SEPTEMBER - DAY,
        SEPTEMBER + 3 * DAY,
        T + HOUR,
        SEPTEMBER - DAY,
        T + HOUR,
        OCTOBER + DAY,
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
         (140, {at}, 3, 'anon', {SEPTEMBER}, {OCTOBER}, 5, [(0, 2), (4, 65535)]), \
         (140, {at}, 3, 'anon', {SEPTEMBER}, {}, 5, [(0, 3), (5, 65535)])",
        SEPTEMBER + 3 * DAY,
        at = T + HOUR,
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, method, status) VALUES \
         ('open', 13, 13, {T}, 128, 'fail'), ('open', 15, 15, {T}, 1, 'ok'), ('dns', 16, 0, {T}, 128, 'fail'), \
         ('open', 17, 17, {}, 128, 'ok')",
        SEPTEMBER - 1
    ))
    .await;
    let mut all: Vec<Walk> = (101..141).map(|relay| Walk::ok(relay, month)).collect();
    all.extend([
        Walk {
            note: r#""skipped":[[0,1],[7,7]]"#,
            ..Walk::ok(100, month)
        },
        Walk::ok(1, (SEPTEMBER, half)),
        Walk::ok(3, (half, OCTOBER)),
        Walk::failed(10, "neg", month, "refused_age"),
        Walk::ok(11, (SEPTEMBER, OCTOBER + DAY)),
        Walk::ok(12, month),
        Walk::ok(14, (SEPTEMBER, half)),
        Walk {
            method: "neg",
            ..Walk::ok(14, (half, OCTOBER))
        },
    ]);
    all
}

/// Compares both tables with `all`, the sessions with whole hours, as the last insert day `cut` leaves them.
async fn equals_sessions(rig: &Rig, all: &[Walk], cut: i32, since: u64) {
    let ended: Vec<Walk> = all.iter().filter(|w| w.day <= cut).copied().collect();
    let keys = by_key(&ended);
    let row_key = "relay, toString(access), toString(method)";
    let kinds = format!("[{}]", KINDS.map(|k| k.to_string()).join(", "));

    let mut spans: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut months: Vec<String> = Vec::new();
    for ((relay, access, method), of_key) in &keys {
        let key = format!("{relay} {access} {method}");
        let mut covered: BTreeSet<(u64, u16)> = BTreeSet::new();
        let mut missed: BTreeSet<(u64, &str)> = BTreeSet::new();
        for w in of_key {
            for h in hours(w.written) {
                covered.extend(
                    KINDS
                        .iter()
                        .filter(|&&k| !skips(w.note, k))
                        .map(|&k| (h, k)),
                );
            }
            if w.written != w.asked {
                missed.extend(hours(w.asked).map(|h| (h, w.status)));
            }
        }
        spans.extend(covered.iter().map(|(h, k)| format!("{key} {h} {k}")));
        failed.extend(missed.iter().map(|(h, s)| format!("{key} {h} {s}")));

        for (name, from, to) in [
            (202_502, MARCH - 28 * DAY, MARCH),
            (202_503, MARCH, APRIL),
            (202_504, APRIL, APRIL + 30 * DAY),
            (202_505, APRIL + 30 * DAY, APRIL + 61 * DAY),
            (202_509, SEPTEMBER, OCTOBER),
            (202_510, OCTOBER, OCTOBER + 31 * DAY),
        ] {
            let inside = |h: &u64| (from..to).contains(h);
            let asked: Vec<&Walk> = of_key
                .iter()
                .filter(|w| hours(w.asked).any(|h| inside(&h)))
                .collect();
            if asked.is_empty() {
                continue;
            }
            let wrote: Vec<&&Walk> = asked
                .iter()
                .filter(|w| hours(w.written).any(|h| inside(&h)))
                .collect();
            let seconds = wrote
                .iter()
                .flat_map(|w| hours(w.written).filter(inside))
                .collect::<BTreeSet<u64>>()
                .len()
                * 3_600;
            let window = to.saturating_sub(from.max(since)).min(to - from);
            let skipped: Vec<String> = KINDS
                .iter()
                .filter(|&&k| wrote.iter().any(|w| skips(w.note, k)))
                .map(u16::to_string)
                .collect();
            let mut statuses: BTreeMap<&str, u32> = BTreeMap::new();
            for w in &asked {
                *statuses.entry(w.status).or_default() += 1;
            }
            let statuses: Vec<String> = statuses.iter().map(|(s, n)| format!("{s}={n}")).collect();
            let last = asked.iter().map(|w| w.day).max().unwrap_or_default();
            months.push(format!(
                "{key} {name} {seconds} {window} [{}] {} {last}",
                skipped.join(","),
                statuses.join(",")
            ));
        }
    }
    let of = |sql: String| async move {
        let mut rows = rig.read(&sql).await;
        rows.sort();
        rows
    };
    spans.sort();
    failed.sort();
    months.sort();
    assert_eq!(
        of(format!(
            "SELECT {row_key}, arrayJoin(range(s.1, s.2, 3600)) AS h, k FROM coverage_span FINAL \
             ARRAY JOIN spans AS s ARRAY JOIN {kinds} AS k WHERE NOT arrayExists(r -> r.1 <= k AND k <= r.2, s.3)"
        ))
        .await,
        spans,
        "the spans at {cut}"
    );
    assert_eq!(
        of(format!(
            "SELECT DISTINCT {row_key}, arrayJoin(range(f.1, f.2, 3600)) AS h, f.3 FROM coverage_span FINAL \
             ARRAY JOIN failed AS f"
        ))
        .await,
        failed,
        "the failed windows at {cut}"
    );
    assert_eq!(
        of(format!(
            "SELECT {row_key}, month, covered_s, window_s, \
             arrayFilter(k -> arrayExists(r -> r.1 <= k AND k <= r.2, kinds_skipped), {kinds}), \
             arrayStringConcat(arraySort(arrayMap((s, n) -> concat(s, '=', toString(n)), mapKeys(statuses), \
             mapValues(statuses))), ','), as_of FROM coverage_month FINAL"
        ))
        .await,
        months,
        "the months at {cut}"
    );
    let touch = "arrayExists(r -> arrayExists((x, y) -> x.2 + 1 >= y.1, arrayPopBack(r), arrayPopFront(r)), k)";
    let loose = format!(
        "SELECT (SELECT count() FROM (SELECT arrayPopBack(spans) AS a, arrayPopFront(spans) AS b, spans.3 AS k \
         FROM coverage_span FINAL) WHERE arrayExists((x, y) -> x.2 > y.1 OR (x.2 = y.1 AND x.3 = y.3), a, b) OR {touch}), \
         (SELECT count() FROM (SELECT [kinds_skipped] AS k FROM coverage_month FINAL) WHERE {touch})"
    );
    assert_eq!(
        rig.read(&loose).await,
        ["0 0"],
        "spans that overlap, or spans or runs of kinds that should be one"
    );
}

// Property: a session that covered less than it asked puts its whole asked window into `failed` with its final status:
// one that the relay refused, one that timed out before the first page and one that timed out halfway, which has its
// part in the spans too. Windows of one status that touch are one. `statuses` of each month that they asked counts them,
// also a month of which nothing came. A session that covered all it asked is in no failed window; a live recovery,
// which writes an empty window at its end, is in one; a relay of which only the events before an `EOSE` came was asked
// no window and has no row. Source of truth: the windows as asked here, docs/spec/collect.md#live, #sessions.
#[tokio::test]
async fn failed_windows_with_status() {
    let rig = Rig::new().await;
    an_event(&rig, D).await;
    let next = (APRIL, APRIL + DAY);
    let noon = T + 12 * HOUR;
    walks(
        &rig,
        1,
        &[
            Walk::failed(1, "neg", (MARCH - DAY, APRIL), "refused_age"),
            Walk::failed(1, "req", (MARCH, MARCH + DAY), "interrupted"),
            Walk {
                written: (APRIL + HOUR, APRIL + DAY),
                status: "interrupted",
                ..Walk::ok(1, next)
            },
            Walk::ok(1, next),
            // The same relay under its other address: it touches the first one.
            Walk::failed(3, "req", (MARCH + DAY, MARCH + 2 * DAY), "interrupted"),
            Walk::failed(1, "req", (MARCH + DAY, MARCH + 3 * DAY), "refused"),
            Walk::ok(2, (MARCH, APRIL)),
            // A recovery of the hour before it.
            Walk {
                written: (noon, noon),
                status: "interrupted",
                ..Walk::ok(6, (noon - HOUR, noon))
            },
        ],
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (50, 5, 'anon', 'req', '{EARLY}', 0, 0, {T}, {}, 'interrupted')",
        T + 60
    ))
    .await;
    rig.run(D).await;

    let failed = rig
        .read("SELECT relay, method, failed FROM coverage_span FINAL ORDER BY relay, method")
        .await;
    let want = [
        format!(
            "1 req [({MARCH},{},'interrupted'),({},{},'refused'),({APRIL},{},'interrupted')]",
            MARCH + 2 * DAY,
            MARCH + DAY,
            MARCH + 3 * DAY,
            APRIL + DAY
        ),
        format!("1 neg [({},{APRIL},'refused_age')]", MARCH - DAY),
        "2 req []".to_owned(),
        format!("6 req [({},{noon},'interrupted')]", noon - HOUR),
    ];
    assert_eq!(failed, want);
    let months = rig
        .read(
            "SELECT relay, method, month, covered_s, mapSort(statuses) FROM coverage_month FINAL \
             ORDER BY relay, method, month",
        )
        .await;
    assert_eq!(
        months,
        [
            "1 req 202503 0 {'interrupted':2,'refused':1}",
            &format!("1 req 202504 {DAY} {{'interrupted':1,'ok':1}}"),
            "1 neg 202502 0 {'refused_age':1}",
            "1 neg 202503 0 {'refused_age':1}",
            &format!("2 req 202503 {} {{'ok':1}}", 31 * DAY),
            "6 req 202612 0 {'interrupted':1}",
        ]
    );
    // The record has no start of collect, so history asked for nothing.
    let windows = "SELECT DISTINCT window_s FROM coverage_month FINAL";
    assert_eq!(rig.read(windows).await, ["0"]);
    let spans =
        "SELECT spans.1, spans.2 FROM coverage_span FINAL WHERE relay = 1 AND method = 'req'";
    assert_eq!(
        rig.read(spans).await,
        [format!("[{APRIL}] [{}]", APRIL + DAY)]
    );
}

// Property: the days one after the other leave the rows that a rebuild makes from every session, in one range of days and in
// ranges of a few sessions: with windows that overlap, touch and repeat over the days, other skipped kinds, sessions that
// covered less than they asked, and a month that a prune removed between two days and a session covered again. A session that
// ended before midnight, and whose row came after it, is of the insert day of its row: the day before does not have it, and it
// is not lost. A day whose rows stand, done again, counts no session twice. Source of truth: the same sessions, read
// whole, which `coverage_tables_equal_sessions` compares with the walks; the late one by hand.
#[tokio::test]
async fn days_equal_a_rebuild() {
    const ROWS: &str = "SELECT (SELECT groupArray(tuple(* EXCEPT as_of)) FROM (SELECT * FROM coverage_span FINAL ORDER BY ALL)), \
         (SELECT groupArray(tuple(*)) FROM (SELECT * FROM coverage_month FINAL ORDER BY ALL))";
    const LATE: &str = "SELECT month, as_of, windows.1, covered_s FROM coverage_month FINAL WHERE relay = 6 ORDER BY month";
    let rig = Rig::new().await;
    let notes = [
        EPHEMERAL,
        r#""skipped":[[0,1],[7,7]]"#,
        r#""kept":[[1,1],[7,7]]"#,
    ];
    let mut numbers = Numbers(2_795);
    let mut all = Vec::new();
    for day in D..D + 4 {
        an_event(&rig, day).await;
        for _ in 0..40 {
            let mut pick = |n: u64| numbers.below(n);
            let from = MARCH - 28 * DAY + pick(80 * 24) * HOUR;
            let asked = (from, from + (1 + pick(5 * 24)) * HOUR);
            let status = ["ok", "ok", "interrupted", "refused"][usize::try_from(pick(4)).unwrap()];
            let written = match status {
                "ok" => asked,
                "refused" => (asked.1, asked.1),
                _ => (asked.0 + pick((asked.1 - asked.0) / HOUR) * HOUR, asked.1),
            };
            all.push(Walk {
                relay: [1, 2, 3, 5][usize::try_from(pick(4)).unwrap()],
                access: ["anon", "auth"][usize::from(pick(5) == 4)],
                method: ["req", "neg"][usize::from(pick(3) == 2)],
                asked,
                written,
                note: notes[usize::try_from(pick(3)).unwrap()],
                status,
                day,
            });
        }
    }
    walks(&rig, 1, &all).await;
    let next = T + DAY;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, status) VALUES \
         (900, 6, 'anon', 'req', '{{\"since\":{MARCH},\"until\":{}}}', {MARCH}, {}, {}, {}, {}, 'ok')",
        MARCH + HOUR - 1,
        MARCH + HOUR,
        next - 60,
        next - 1,
        D + 1
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
         (1, {at}, 'months', '[202503]', ['events'], 'done', 3, 0, {at})",
        at = next + DAY + HOUR
    ))
    .await;

    rig.run(D).await;
    assert!(rig.read(LATE).await.is_empty());
    for day in D + 1..D + 4 {
        rig.run(day).await;
        assert_eq!(
            rig.read(LATE).await,
            [format!("202503 {} [{MARCH}] 3600", D + 1)]
        );
    }
    let rows = rig.read(ROWS).await;
    for table in ["coverage_span", "coverage_month"] {
        rig.checkpoint(table, D + 2, "ok").await;
    }
    rig.run(D + 3).await;
    assert_eq!(rig.read(ROWS).await, rows, "the last day done again");

    for k in [1_000, 25] {
        let tables = ["coverage_span", "coverage_month"];
        let run = rebuild::run(rig.job(), &tables, Removed::Keep, after(D + 3), k);
        assert!(run.await.unwrap().unwrap().failed.is_empty());
        assert_eq!(
            rig.read(ROWS).await,
            rows,
            "a rebuild, {k} sessions a statement"
        );
    }
}

/// The settings of an insert of `n` rows of `numbers` that leave it as eight parts.
fn in_parts(n: u64) -> String {
    let rows = n.div_ceil(8);
    format!(
        "max_block_size = {rows}, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 1, max_insert_threads = 1"
    )
}

/// A database whose `sessions` keeps the parts of its inserts, as on the day itself, and whose dictionary `canon` is loaded:
/// the engine does not hold a statement that loads it itself to its memory limit.
async fn unmerged() -> Rig {
    let rig = Rig::new().await;
    rig.ch("SYSTEM STOP MERGES sessions").await;
    rig.ch(&format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()))
        .await;
    rig
}

async fn has_its_parts(rig: &Rig) {
    let sql = "SELECT count() >= 8 FROM system.parts \
               WHERE database = currentDatabase() AND table = 'sessions' AND active";
    assert_eq!(rig.read(sql).await, ["1"]);
}

// Property: the coverage fits the least memory that a statement of a job has, 256 MiB: that of a relay with 20,000 windows
// that touch no other, beside 60 more relays, takes one statement a table. At a limit at which it does not fit, its parts,
// by relay and then by insert day, give the same rows. Source of truth: the number and the length of the windows as written
// here, the rows with the higher limit, `system.query_log`; docs/spec/flow.md#jobs-limits.
#[tokio::test]
async fn coverage_fits_the_least_memory() {
    const TABLES: [&str; 2] = ["coverage_span", "coverage_month"];
    const ROWS: &str = "SELECT (SELECT (count(), sum(cityHash64(* EXCEPT as_of))) FROM coverage_span FINAL), \
         (SELECT (count(), sum(cityHash64(*))) FROM coverage_month FINAL)";
    const PIECES: &str = "SELECT (SELECT length(spans) FROM coverage_span FINAL WHERE relay = 1), \
         (SELECT sum(covered_s) FROM coverage_month FINAL WHERE relay = 1)";
    let rig = unmerged().await;
    for day in D..D + 4 {
        an_event(&rig, day).await;
    }
    // an hour of every two of relay 1, and an hour of every day of the others, asked in no order on four days
    for (id, relay, n, every) in [
        (1, "1", 20_000, 7_200),
        (20_001, "5 + number % 60", 60_000, 1_440),
    ] {
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, status) \
             SELECT {id} + number, {relay}, 'anon', 'req', \
                    concat('{{\"since\":', toString(t_from), ',\"until\":', toString(t_to - 1), \
                           ',\"skipped\":[[', toString(number % 7), ',', toString(number % 7), ']]}}'), \
                    1580000000 + number * {every} AS t_from, t_from + 3600 AS t_to, ended, \
                    toDateTime64({T} + number % 4 * {DAY} + 60, 3, 'UTC') AS ended, {D} + number % 4, 'ok' \
             FROM numbers({n}) SETTINGS {}",
            in_parts(n)
        ))
        .await;
    }
    has_its_parts(&rig).await;
    let mut rows = Vec::new();
    let mut before = [0, 0];
    for (bytes, is_cut) in [(256 << 20, false), (40_000_000, true)] {
        let store = limited(&rig, &memory(bytes)).await;
        let run = rebuild::run(
            rig.job_on(&store),
            &TABLES,
            Removed::Keep,
            after(D + 3),
            1_000_000,
        );
        let failed = Box::pin(run).await.unwrap().unwrap().failed;
        assert!(failed.is_empty(), "{bytes} bytes: {failed:?}");
        for (table, before) in TABLES.into_iter().zip(&mut before) {
            let all = sent(&rig, table, *before + 1).await;
            let now = &all[*before..];
            assert!(now.iter().all(Sent::whole_or_cut), "{now:?}");
            assert!(now.iter().all(Sent::kept_its_limit), "{now:?}");
            assert_eq!(now.len() > 1, is_cut, "{table} at {bytes} bytes");
            *before = all.len();
        }
        assert_eq!(rig.read(PIECES).await, ["20000 72000000"]);
        rows.push(rig.read(ROWS).await);
    }
    assert_eq!(rows[0], rows[1]);
}

// Property: a relay that takes only lists of kinds notes a list with each session, and a list can be 1,000 runs or more.
// 700 windows of it, and a third of them again by the list of the next day, which has one kind more, fit the least memory of
// a statement whole, in the day step and in a rebuild: the memory follows the runs, not the runs times the runs. Source of
// truth: the spans, the runs and the seconds as written here; `system.query_log`; docs/spec/statistics.md#coverage-memory.
#[tokio::test]
async fn a_long_list_of_kinds_fits_the_least_memory() {
    const TABLES: [&str; 2] = ["coverage_span", "coverage_month"];
    let rig = unmerged().await;
    // the odd kinds under 2,000; two hours in each window
    for (day, first, every, more) in [(D, 1, 1, ""), (D + 1, 1_001, 3, ",[60001,60001]")] {
        an_event(&rig, day).await;
        let at = u64::try_from(day).unwrap() * DAY + HOUR;
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             WITH (SELECT arrayStringConcat(groupArray(format('[{{0}},{{0}}]', toString(2 * number + 1))), ',') \
                   FROM numbers(1000)) AS kinds \
             SELECT {first} + number, 5, 'anon', 'req', \
                    concat('{{\"since\":', toString(t_from), ',\"until\":', toString(t_to - 1), ',\"kept\":[', kinds, '{more}]}}'), \
                    {MARCH} + number * {every} * 7200 AS t_from, t_from + 7200 AS t_to, {at}, {at}, 'ok' \
             FROM numbers(700) WHERE number * {every} < 700 SETTINGS {}",
            in_parts(700)
        ))
        .await;
    }
    has_its_parts(&rig).await;
    // An hour of each three windows asked the kind 60001 too, so the spans are 234 of one window and 233 of two.
    let rows = format!(
        "WITH arrayMap(i -> (toUInt16(2 * i), toUInt16(2 * i)), range(1000)) AS even, \
              arrayConcat(even, [(2000, 65535)]) AS first, arrayConcat(even, [(2000, 60000), (60002, 65535)]) AS second \
         SELECT (SELECT (length(spans), countEqual(spans.3, second), countEqual(spans.3, first), \
                         arrayAll((s, i) -> s.1 = {MARCH} + intDiv(i, 2) * 21600 + i % 2 * 7200 \
                                            AND s.2 - s.1 = if(i % 2 = 0, 7200, 14400) \
                                            AND length(s.3) = if(i % 2 = 0, 1002, 1001), \
                                  spans, range(length(spans)))) FROM coverage_span FINAL), \
                (SELECT groupArray((month, covered_s, length(windows), kinds_skipped = first)) \
                 FROM (SELECT * FROM coverage_month FINAL ORDER BY month))"
    );
    let want = format!(
        "(467,234,233,1) [(202503,{},1,1),(202504,{},1,1)]",
        31 * DAY,
        700 * 7_200 - 31 * DAY
    );
    let store = limited(&rig, &memory(256 << 20)).await;
    for day in [D, D + 1] {
        let run = Box::pin(day::run(rig.job_on(&store), after(day), ONE));
        let report = run.await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{report:?}");
    }
    assert_eq!(rig.read(&rows).await, [want.as_str()], "by the day steps");
    let run = rebuild::run(
        rig.job_on(&store),
        &TABLES,
        Removed::Keep,
        after(D + 1),
        1_000_000,
    );
    assert!(Box::pin(run).await.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.read(&rows).await, [want.as_str()], "by a rebuild");
    for table in TABLES {
        let all = sent(&rig, table, 3).await;
        assert!(all.iter().all(|sent| sent.code == 0), "{table}: {all:?}");
        assert!(all.iter().all(Sent::kept_its_limit), "{table}: {all:?}");
    }
}

const COVERAGE: [&str; 2] = ["coverage_span", "coverage_month"];

/// Relay 1 has more than a statement holds at `SMALL`, alone and for the day D, and the others have a little.
struct TooLarge {
    rig: Rig,
}

impl TooLarge {
    // a statement of any relay reads the filters that stand beside its own: 47 MiB at most here
    const SMALL: u64 = 96 << 20;
    const ENOUGH: u64 = 256 << 20;
    /// Of relay 1 alone.
    const SAYS: &str = "coverage_span failed: there was not enough memory for relay 1 alone: it has its numbers up to an \
                        earlier day, or none, and the others go on";

    async fn new() -> TooLarge {
        // relay 1: hours that two lists asked in turn, so each is a span with its list
        TooLarge::with(9_000, 3).await
    }

    /// Relay 1 has `n` sessions of the day D, each of the `others` ten, and all of them a few of the two days after it: hours
    /// that touch no other, with a short list for the others, so they are far below the limit.
    async fn with(n: u64, others: u64) -> TooLarge {
        let rig = unmerged().await;
        for (day, first, n, of_others) in [
            (D, 1_u64, n, 10 * others),
            (D + 1, 100_001, 3, others),
            (D + 2, 200_001, 3, others),
        ] {
            an_event(&rig, day).await;
            TooLarge::asked(&rig, day, first, n).await;
            TooLarge::asked_a_little(&rig, day, first + 50_000, others, of_others).await;
        }
        // every other table of the day has its days: a step works on these two alone
        for table in TABLES.into_iter().filter(|table| !COVERAGE.contains(table)) {
            rig.checkpoint(table, D + 2, "ok").await;
        }
        TooLarge { rig }
    }

    /// `n` sessions of relay 1 on `day`, hours that touch no other, each with one of two lists of 640 runs.
    async fn asked(rig: &Rig, day: i32, id: u64, n: u64) {
        TooLarge::sessions(rig, day, (id, "1", n), 639, 1_500_000_000 + id * 3_600).await;
    }

    /// `n` of the relays 5 to `4 + others` together, with a list of 10 runs.
    async fn asked_a_little(rig: &Rig, day: i32, id: u64, others: u64, n: u64) {
        let relay = format!("5 + number % {others}");
        TooLarge::sessions(rig, day, (id, &relay, n), 9, 1_400_000_000 + id * 60).await;
    }

    async fn sessions(rig: &Rig, day: i32, (id, relay, n): (u64, &str, u64), runs: u32, from: u64) {
        let at = u64::try_from(day).unwrap() * DAY + HOUR;
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             WITH (SELECT arrayStringConcat(groupArray(format('[{{0}},{{0}}]', toString(2 * number + 1))), ',') \
                   FROM numbers({runs})) AS kinds \
             SELECT {id} + number, {relay}, 'anon', 'req', \
                    concat('{{\"since\":', toString(t_from), ',\"until\":', toString(t_to - 1), ',\"kept\":[', kinds, \
                           if(number % 2 = 0, ',[2001,2001]', ',[2601,2601]'), ']}}'), \
                    {from} + number * 3600 AS t_from, t_from + 3600 AS t_to, {at}, {at}, 'ok' FROM numbers({n}) \
             SETTINGS {}",
            in_parts(n)
        ))
        .await;
    }

    async fn day(&self, day: i32, limit: u64) {
        let store = limited(&self.rig, &memory(limit)).await;
        // a run with rows of another day to write can leave the day to the next one
        for _ in 0..3 {
            let run = Box::pin(day::run(self.rig.job_on(&store), after(day), ONE));
            let report = run.await.unwrap().unwrap();
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            if !report.waits {
                return;
            }
        }
        panic!("the day {day} waits");
    }

    /// The tables that failed.
    async fn rebuild(&self, tables: &[&str], day: i32, limit: u64) -> Vec<String> {
        let store = limited(&self.rig, &memory(limit)).await;
        let run = rebuild::run(
            self.rig.job_on(&store),
            tables,
            Removed::Keep,
            after(day),
            1_000_000,
        );
        let failed = Box::pin(run).await.unwrap().unwrap().failed;
        failed.iter().map(|f| f.table.to_string()).collect()
    }

    /// The rows of the others, those of relay 1, and the spans of the others.
    async fn spans(&self) -> Vec<String> {
        const SPANS: &str = "SELECT countIf(relay != 1), countIf(relay = 1), sumIf(length(spans), relay != 1) FROM coverage_span FINAL";
        self.rig.read(SPANS).await
    }

    async fn rows(&self) -> Vec<String> {
        const ROWS: &str = "SELECT (SELECT (count(), sum(cityHash64(* EXCEPT as_of))) FROM coverage_span FINAL), \
             (SELECT (count(), sum(cityHash64(* EXCEPT as_of))) FROM coverage_month FINAL)";
        self.rig.read(ROWS).await
    }

    /// What the status says of `coverage_span`, with the tries.
    async fn said(&self) -> Vec<(u32, String)> {
        let url = self.rig.db.postgres_url();
        let coordination = Coordination::connect(&url).await.unwrap();
        let standing = failed::standing(&coordination, after(D)).await.unwrap();
        let of_span = standing
            .into_iter()
            .filter(|f| f.table.table == "coverage_span");
        of_span.map(|f| (f.table.tries, f.table.says())).collect()
    }

    /// Each statement of the three steps and the rebuild, or of the two steps and the two rebuilds: one of the months for each
    /// of them, and of the spans those that were refused too.
    async fn kept_the_limits(&self) {
        for (table, n) in COVERAGE.into_iter().zip([6, 4]) {
            let all = sent(&self.rig, table, n).await;
            assert!(all.len() >= n, "{table}: {all:?}");
            assert!(all.iter().all(Sent::kept_its_limit), "{table}: {all:?}");
        }
    }
}

// Property: a relay that has more than a statement holds, alone and for one insert day, stops no other relay: each of them has
// its day, and the status names the table, why, and the relay, with the tries since the first one. The relay is asked again
// at each later step from the first day that it lacks: once it fits, it has every day, and both tables are those of a
// rebuild. Source of truth: the rows of a rebuild with enough memory; the relays, the days and the limits as written here;
// docs/spec/statistics.md#left-out, #failed.
#[tokio::test]
async fn a_relay_that_does_not_fit_fails_alone() {
    let of = TooLarge::new().await;
    let says = TooLarge::SAYS.to_owned();
    of.day(D, TooLarge::SMALL).await;
    assert_eq!(of.spans().await, ["3 0 30"]);
    assert_eq!(of.said().await, [(1, says.clone())]);
    of.day(D + 1, TooLarge::SMALL).await;
    assert_eq!(of.spans().await, ["3 0 33"]);
    assert_eq!(of.said().await, [(2, says)]);
    of.day(D + 2, TooLarge::ENOUGH).await;
    assert_eq!(of.spans().await, ["3 1 36"]);
    assert_eq!(of.said().await, []);
    let days = of.rows().await;
    let failed = of.rebuild(&COVERAGE, D + 2, TooLarge::ENOUGH).await;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(of.rows().await, days, "the days that it lacked");
    of.kept_the_limits().await;
}

// Property: a rebuild that cannot hold a relay leaves it out as a step does: the others have every day, the status names it,
// and the next step that holds it gives it every day. Source of truth: as above.
#[tokio::test]
async fn a_rebuild_leaves_out_a_relay_that_does_not_fit() {
    let of = TooLarge::new().await;
    of.day(D, TooLarge::ENOUGH).await;
    assert_eq!(of.spans().await, ["3 1 30"]);
    let failed = of.rebuild(&COVERAGE, D, TooLarge::SMALL).await;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(of.spans().await, ["3 0 30"]);
    assert_eq!(of.said().await, [(1, TooLarge::SAYS.to_owned())]);
    of.day(D + 1, TooLarge::ENOUGH).await;
    let days = of.rows().await;
    let failed = of.rebuild(&COVERAGE, D + 1, TooLarge::ENOUGH).await;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(of.rows().await, days, "after a rebuild that left it out");
    assert_eq!(of.said().await, []);
    of.kept_the_limits().await;
}

// Property: a relay is left out only where its own days do not fit: one whose first row was made earlier in the same run, and
// that has no session of the later days, has its row of these days too, on which months were removed. Source of truth: the
// relays, the days and the limit as written here; docs/spec/statistics.md#left-out.
#[tokio::test]
async fn a_relay_beside_one_that_does_not_fit_has_every_day() {
    let rig = unmerged().await;
    an_event(&rig, D).await;
    an_event(&rig, D + 1).await;
    TooLarge::asked_a_little(&rig, D, 1, 3, 30).await;
    TooLarge::asked(&rig, D + 1, 100_001, 9_000).await;
    let at = u64::try_from(D + 1).unwrap() * DAY + HOUR;
    rig.ch(&format!(
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
         (1, {at}, 'months', '[202503]', ['events'], 'done', 3, 0, {at})"
    ))
    .await;
    let of = TooLarge { rig };
    // a first fill, whose slice of 1,000 sessions takes the two days one after the other
    let store = limited(&of.rig, &memory(TooLarge::SMALL)).await;
    let run = rebuild::run(
        of.rig.job_on(&store),
        &COVERAGE[..1],
        Removed::Keep,
        after(D + 1),
        1_000,
    );
    let failed = Box::pin(run).await.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    let rows = "SELECT relay, as_of FROM coverage_span FINAL ORDER BY relay";
    assert_eq!(
        of.rig.read(rows).await,
        [5, 6, 7].map(|relay| format!("{relay} {}", D + 1))
    );
    assert_eq!(of.said().await, [(1, TooLarge::SAYS.to_owned())]);
}

// Property: where not even a part with no relay has the memory, a rebuild fails whole: no relay is named, and every row stays.
// Source of truth: the rows before it, the relays and the limit as written here; docs/spec/statistics.md#left-out.
#[tokio::test]
async fn a_rebuild_with_room_for_no_relay_fails_whole() {
    let of = TooLarge::with(3, 16).await;
    of.day(D, TooLarge::ENOUGH).await;
    assert_eq!(of.spans().await, ["16 1 160"]);
    let rows = of.rows().await;
    // the other statements of the rebuild take 5.6 MiB at most
    let failed = of.rebuild(&COVERAGE[..1], D, 6 << 20).await;
    assert_eq!(failed, ["coverage_span"]);
    let said = of.said().await;
    assert!(!said[0].1.contains("alone"), "{said:?}");
    assert_eq!(of.rows().await, rows);
}

// Property: sessions of a relay with one and the same window count it once: one window of the month with its seconds, and
// one failed window. A row that an earlier release wrote with a window twice, and its seconds twice, is right after the
// next session of that month, and after a rebuild in any case. Source of truth: the window as written here.
#[tokio::test]
async fn equal_windows_count_once() {
    const RELAYS: u64 = 1_000;
    let rig = Rig::new().await;
    let (from, to) = (MARCH + DAY, MARCH + 16 * DAY);
    an_event(&rig, D).await;
    an_event(&rig, D + 1).await;
    // each relay: three sessions that covered the window and three that were refused it; the next day, for the first half of
    // the relays, one more that was refused
    let filter = format!(r#"{{"since":{from},"until":{},{EPHEMERAL}}}"#, to - 1);
    for (first, day, n, covered) in [(0, D, 6 * RELAYS, 3), (100_000, D + 1, RELAYS / 2, 0)] {
        let at = u64::try_from(day).unwrap() * DAY + HOUR;
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT {first} + number, 1000 + number % {RELAYS}, 'anon', 'req', '{filter}', {from}, \
                    if(number < {covered} * {RELAYS}, {to}, {from}), {at}, {at}, \
                    if(number < {covered} * {RELAYS}, 'ok', 'refused') FROM numbers({n})"
        ))
        .await;
    }
    let right = format!(
        "SELECT count(), countIf(windows = [({from}, {to})] AND covered_s = {}) FROM coverage_month FINAL",
        to - from
    );
    let failed = format!(
        "SELECT count(), countIf(failed = [({from}, {to}, 'refused')]) FROM coverage_span FINAL"
    );
    rig.run(D).await;
    assert_eq!(rig.read(&right).await, ["1000 1000"]);
    assert_eq!(rig.read(&failed).await, ["1000 1000"]);

    rig.ch(
        "ALTER TABLE coverage_month UPDATE windows = arrayConcat(windows, windows), covered_s = 2 * covered_s WHERE true \
         SETTINGS mutations_sync = 1",
    )
    .await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(&right).await, ["1000 500"]);
    let run = rebuild::run(
        rig.job(),
        &["coverage_month"],
        Removed::Keep,
        after(D + 1),
        1_000_000,
    );
    assert!(run.await.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.read(&right).await, ["1000 1000"]);
}

// Property: the ends of what a session can say. A list with no kind skips every kind and still covers its seconds; the
// kinds 0 and 65535 are kinds as any other, kept or skipped; a second that two lists asked skips what neither has; a month
// that was removed leaves a span in two parts; the last month of the tables, 2106-02, holds what comes after it too, up to
// its own end. Source of truth: the windows and the kinds as written here.
#[tokio::test]
async fn the_ends_of_kinds_and_time() {
    // 2106-02-01 00:00 UTC.
    const LAST: u64 = 4_294_425_600;
    let rig = Rig::new().await;
    an_event(&rig, D).await;
    let of = |relay, note, asked| Walk {
        note,
        ..Walk::ok(relay, asked)
    };
    walks(
        &rig,
        1,
        &[
            of(10, r#""kept":[]"#, (100, 200)),
            of(11, r#""kept":[[0,0],[65535,65535]]"#, (100, 200)),
            of(12, r#""kept":[[0,65535]]"#, (100, 200)),
            of(13, r#""skipped":[[0,0],[65535,65535]]"#, (100, 200)),
            of(14, r#""kept":[]"#, (100, 200)),
            of(14, r#""kept":[[65535,65535]]"#, (150, 250)),
            of(15, "", (MARCH - DAY, APRIL + DAY)),
            of(16, "", (LAST - DAY, LAST + 28 * DAY + 1)),
        ],
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
         (1, {T}, 'months', '[202503]', ['events'], 'done', 3, 0, {T})"
    ))
    .await;
    rig.run(D).await;
    let spans = "SELECT relay, spans FROM coverage_span FINAL ORDER BY relay";
    assert_eq!(
        rig.read(spans).await,
        [
            "10 [(100,200,[(0,65535)])]".to_owned(),
            "11 [(100,200,[(1,65534)])]".to_owned(),
            "12 [(100,200,[])]".to_owned(),
            "13 [(100,200,[(0,0),(65535,65535)])]".to_owned(),
            "14 [(100,150,[(0,65535)]),(150,250,[(0,65534)])]".to_owned(),
            format!(
                "15 [({},{MARCH},[]),({APRIL},{},[])]",
                MARCH - DAY,
                APRIL + DAY
            ),
            format!("16 [({},{},[])]", LAST - DAY, LAST + 28 * DAY + 1),
        ]
    );
    let months = "SELECT relay, month, covered_s, kinds_skipped FROM coverage_month FINAL ORDER BY relay, month";
    assert_eq!(
        rig.read(months).await,
        [
            "10 197001 100 [(0,65535)]".to_owned(),
            "11 197001 100 [(1,65534)]".to_owned(),
            "12 197001 100 []".to_owned(),
            "13 197001 100 [(0,0),(65535,65535)]".to_owned(),
            // a kind that one of the sessions skipped
            "14 197001 150 [(0,65535)]".to_owned(),
            format!("15 202502 {DAY} []"),
            format!("15 202503 {} []", 31 * DAY),
            format!("15 202504 {DAY} []"),
            format!("16 210601 {DAY} []"),
            format!("16 210602 {} []", 28 * DAY),
        ]
    );
}

// Property: to the second, the spans join two windows that overlap or touch with the same kinds, keep apart two with
// other kinds or a gap of one second, and in an overlap skip only the kinds that both skipped; with a list of kept
// kinds the skipped ones are all others. A saturated second is a hole while it is inside the spans. The largest window
// and the first second are windows as any other. A removed month is cut out of the spans, also of a relay with no
// session since: its row is written again on the day of the removal; the seconds of `coverage_month` stay.
// Source of truth: the windows as written here, and docs/spec/statistics.md#coverage.
#[tokio::test]
async fn spans_to_the_second() {
    let rig = Rig::new().await;
    an_event(&rig, D).await;
    an_event(&rig, D + 1).await;
    let seven = r#""skipped":[[7,7],[20000,29999]]"#;
    let end = MARCH + 1_000;
    walks(
        &rig,
        1,
        &[
            Walk::ok(1, (100, 200)),
            Walk::ok(1, (200, 300)),
            Walk::ok(1, (301, 400)),
            Walk {
                note: seven,
                ..Walk::ok(1, (350, 500))
            },
            Walk {
                note: r#""kept":[[1,1],[7,7]]"#,
                ..Walk::ok(1, (500, 600))
            },
            Walk::ok(2, (MARCH - DAY, end)),
            Walk {
                note: "",
                ..Walk::ok(5, (0, u64::MAX))
            },
        ],
    )
    .await;
    // The seconds 250 and 700 saturated, the second one outside of what the walk wrote.
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (50, 1, 'anon', 'req', '{{\"since\":240,\"until\":799,{},\"saturated\":[{{\"second\":250,\"kinds\":[1]}},\
         {{\"second\":700,\"kinds\":[1]}}]}}', 240, 260, {T}, {}, 'interrupted')",
        EPHEMERAL,
        T + HOUR
    ))
    .await;
    rig.run(D).await;

    let eph = "(20000,29999)";
    let read = "SELECT relay, spans, holes, as_of FROM coverage_span FINAL ORDER BY relay";
    let first = format!(
        "1 [(100,300,[{eph}]),(301,400,[{eph}]),(400,500,[(7,7),{eph}]),(500,600,[(0,0),(2,6),(8,65535)])] [250] {D}"
    );
    let whole = format!("5 [(0,{},[])] [] {D}", u64::MAX);
    let second = format!("2 [({},{end},[{eph}])] [] {D}", MARCH - DAY);
    assert_eq!(rig.read(read).await, [first, second, whole]);
    let months = "SELECT month, covered_s FROM coverage_month FINAL WHERE relay = 2 ORDER BY month";
    let seconds = [format!("202502 {DAY}"), "202503 1000".to_owned()];
    assert_eq!(rig.read(months).await, seconds);

    // The next day removes 2025-02 and every month before 2020, while nothing else happens.
    let removal = |id: u32, what: &str, months: &str, at: u64| {
        format!(
            "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
             ({id}, {at}, '{what}', '{months}', ['sightings'], 'running', 1, 0, {at})"
        )
    };
    let next = T + DAY + HOUR;
    rig.ch(&removal(1, "months", "[202502]", next)).await;
    rig.ch(&removal(2, "keep", "[0]", next)).await;
    rig.ch(&removal(3, "author", "\"00\"", next)).await;
    rig.run(D + 1).await;
    let day = D + 1;
    let y2020 = 1_577_836_800_u64;
    let feb = MARCH - 28 * DAY;
    assert_eq!(
        rig.read(read).await,
        [
            format!("1 [] [] {day}"),
            format!("2 [({MARCH},{end},[{eph}])] [] {day}"),
            format!("5 [({y2020},{feb},[]),({MARCH},{},[])] [] {day}", u64::MAX),
        ]
    );
    assert_eq!(rig.read(months).await, seconds);
}

// Property: the denominators of a month at an earlier cut are those that the installation gave when that cut was its
// last day, whatever came after: a session that ended later or was still open, a horizon, a check, an event of an older
// day, a new configuration. At the later cut each of them counts. The month that still runs is judged up to the cut. A
// kind at `skip` in the configuration of the cut takes no relay out of a count with no kind, and neither does an
// ephemeral kind that the file keeps, which no history session asks for; a kind that the configuration stores by then
// does. A month outside the asked window, a month after the cut and a cut before the first start of collect have no
// denominator. Restricted: the user `collect`, which reads no statistics table, gets its refusal and never "no
// denominator". The counts of several months and kinds asked together get what each gets alone. Source of truth: the
// same call while the cut was the last day, and the counts by hand.
#[tokio::test]
async fn denominators_at_cut() {
    let rig = Rig::new().await;
    let march = (MARCH, APRIL);
    let half = MARCH + 15 * DAY;
    let seven = r#""skipped":[[7,7],[20000,29999]]"#;
    let levels = r#"{"20001":"full","7":"skip","default":"full","encrypted":"lean"}"#;
    config(&rig, T - DAY, 0, levels).await;
    rig.write(&[on(D, 1, MARCH - 10 * DAY, &[1, 2, 5, 6])])
        .await;
    let december = T - 8 * DAY;
    walks(
        &rig,
        1,
        &[
            Walk::ok(1, march),
            Walk::ok(1, (december, T + 12 * HOUR)),
            Walk {
                note: seven,
                ..Walk::ok(2, march)
            },
            Walk::failed(5, "neg", march, "refused_age"),
            Walk::ok(6, (MARCH, half)),
            Walk::ok(7, march),
        ],
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (50, 9, 'anon', 'req', '{{\"since\":{MARCH}}}', 0, 0, {T}, 0, 'open')"
    ))
    .await;
    rig.run(D).await;

    let reader = &rig.db.store_as(&rig.db.reader().await).await;
    let at = |month: u32, kind: Option<u16>, cut: i32| async move {
        let cut = u16::try_from(cut).unwrap();
        let found = denominators(reader, &[(month, kind)], cut).await.unwrap();
        found.get(&(month, kind)).copied()
    };
    let all = |cut: i32| async move {
        let counts: Vec<Count> = [202_412, 202_503, 202_612, 202_701]
            .into_iter()
            .flat_map(|month| [None, Some(1), Some(7)].map(|kind| (month, kind)))
            .collect();
        let cut_day = u16::try_from(cut).unwrap();
        let found = denominators(reader, &counts, cut_day).await.unwrap();
        let mut got = Vec::new();
        for (month, kind) in counts {
            let alone = at(month, kind, cut).await;
            assert_eq!(
                found.get(&(month, kind)).copied(),
                alone,
                "{month} {kind:?}"
            );
            got.push(alone);
        }
        got
    };
    let want = |relays_collected: u64, relays_covered: u64, weighted_share: Option<f64>| {
        Some(Denominators {
            relays_collected,
            relays_covered,
            weighted_share,
            low_coverage: true,
        })
    };
    // Collected: 1, 2, 5, 6, 7, which covered the month and has no event yet, and 9, whose session is open. The relay 1
    // covered 8.5 of the 9 days of 2026-12.
    let first = [
        want(6, 0, None),
        want(6, 0, None),
        want(6, 0, None),
        want(6, 2, Some(0.5)),
        want(6, 2, Some(0.5)),
        want(6, 1, Some(0.25)),
        want(6, 1, None),
        want(6, 1, None),
        want(6, 1, None),
        None,
        None,
        None,
    ];
    assert_eq!(all(D).await, first);
    let running = "SELECT covered_s, window_s FROM coverage_month FINAL WHERE month = 202612";
    let (covered, window) = (17 * DAY / 2, 9 * DAY);
    assert_eq!(rig.read(running).await, [format!("{covered} {window}")]);
    // A table that is not built yet is no table without coverage.
    rig.ch("TRUNCATE TABLE coverage_month").await;
    assert_eq!(at(202_503, None, D).await, first[3]);
    rig.checkpoint("coverage_month", D - 1, "ok").await;
    rig.run(D).await;

    let next = T + DAY;
    config(&rig, next, MARCH + 10 * DAY, r#"{"default":"full"}"#).await;
    rig.write(&[
        on(D + 1, 2, MARCH - 5 * DAY, &[5, 7, 8]),
        on(D + 1, 3, MARCH - 6 * DAY, &[5, 8]),
    ])
    .await;
    walks(
        &rig,
        10,
        &[
            Walk::ok(5, march),
            Walk::ok(6, (half, APRIL)),
            Walk::ok(8, march),
        ]
        .map(|w| Walk { day: D + 1, ..w }),
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (50, 9, 'anon', 'req', '{{\"since\":{MARCH}}}', {MARCH}, {APRIL}, {T}, {next}, 'ok')"
    ))
    .await;
    // The audit began on the day before: the end of that day does not know its horizon.
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n) VALUES \
         (1, {next} - 60, {next}, 1, 'anon', {MARCH}, {APRIL}, 5)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, method, status) VALUES ('open', 13, 13, {next}, 128, 'fail')"
    ))
    .await;
    rig.run(D + 1).await;
    assert_eq!(all(D).await, first, "the cut before the last day");

    // Collected: 8 and 13 too. The relay 1 has a horizon, 2 skipped the kind 7, which the configuration stores now, and
    // 9 never had an event. The weights: 1 of each of 1, 2, 6 and 7, 3 of 5, 2 of 8. The relay 1 covered 8.5 of 10 days.
    assert_eq!(
        all(D + 1).await,
        [
            None,
            None,
            None,
            want(8, 4, Some(7.0 / 9.0)),
            want(8, 5, Some(8.0 / 9.0)),
            want(8, 4, Some(7.0 / 9.0)),
            want(8, 0, None),
            want(8, 0, None),
            want(8, 0, None),
            None,
            None,
            None,
        ]
    );
    assert_eq!(at(202_503, None, D - 2).await, None, "no configuration yet");

    config(&rig, next + 1, u64::MAX, r#"{"default":"full"}"#).await;
    assert_eq!(at(202_503, None, D + 1).await, None, "live only");

    let collect = rig.db.store_as("collect").await;
    let cut = u16::try_from(D).unwrap();
    let refused = denominators(&collect, &[(202_503, None)], cut).await;
    let text = refused.unwrap_err().to_string();
    assert!(text.contains("ACCESS_DENIED"), "{text}");
}

// Property: a session that asked the present state of people alone changes no coverage: the tables, the sessions by which
// a month table says that a relay was asked, what makes a month run again, the windows of the days that no table has
// closed yet, the windows of the relay and the denominators, at the last cut and at an earlier one, are those of a twin
// record without such sessions, also in the month that holds `since`, for a count of any kind and of kind 0. Source of
// truth: the twin.
#[tokio::test]
async fn present_state_covers_no_count() {
    const PRESENT: &str = r#""kept":[[0,0],[3,3],[62,62],[10002,10002]],"present":true"#;
    let since = MARCH + 10 * DAY;
    let mut found = Vec::new();
    for is_asked in [false, true] {
        let rig = Rig::new().await;
        config(&rig, T - DAY, since, LEVELS).await;
        rig.write(&[on(D, 1, MARCH - 10 * DAY, &[1, 2, 5])]).await;
        let walk = |relay, method, day| Walk {
            method,
            day,
            ..Walk::ok(relay, (since, APRIL))
        };
        // The present state of relay 5 is refused below; that it was read is known from a session of the history.
        let read = Walk::failed(5, "req", (0, 1), "interrupted");
        let mut all = vec![walk(1, "req", D), walk(2, "neg", D + 1), read];
        if is_asked {
            let present = |w: Walk| Walk {
                asked: (0, since),
                written: (0, since),
                note: PRESENT,
                ..w
            };
            let refused = Walk::failed(5, "req", (0, since), "refused_age");
            all.extend([present(all[0]), present(all[1]), present(refused)]);
            all[5].written = (0, 0);
        }
        walks(&rig, 1, &all).await;
        rig.run(D).await;
        let reader = rig.db.store_as(&rig.db.reader().await).await;
        let mut of = Vec::new();
        for table in ["coverage_span", "coverage_month"] {
            let rows = format!("SELECT * FROM {table} FINAL ORDER BY ALL");
            of.push(rig.read(&rows).await);
        }
        let asked = format!(
            "SELECT * FROM ok_windows(a = 0, b = {APRIL}, d = {}) ORDER BY ALL",
            D + 1
        );
        of.push(rig.read(&asked).await);
        let changed = sql::load("month_audited")
            .unwrap()
            .replace("{d:UInt16}", &D.to_string())
            .replace("{runs:Array(UInt16)}", "[0]")
            .replace("{months:Array(UInt32)}", "[202502]");
        of.push(rig.read(&changed).await);
        let (from, to) = (MARCH, APRIL - 1);
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(T + 2 * DAY);
        let every = (0, u64::MAX);
        let read = CoverageAt::read(rig.db.store(), every, None, now, usize::MAX).await;
        let windows = read.unwrap().unwrap();
        for (kinds, relay) in [(vec![], None), (vec![0], None), (vec![0], Some(2))] {
            of.push(vec![format!(
                "{:?}",
                windows.covered((from, to), &kinds, relay)
            )]);
        }
        for day in [D, D + 1] {
            let cut = u16::try_from(day).unwrap();
            let counts = [(202_503, None), (202_503, Some(0)), (202_503, Some(1))];
            let relays = denominators(&reader, &counts, cut).await.unwrap();
            of.push(vec![format!("{relays:?}")]);
        }
        found.push(of);
    }
    assert_eq!(found[0], found[1]);
    assert!(found[0].iter().all(|rows| !rows.is_empty()), "{found:?}");
}

// Property: a walk of the kinds that joined a list of its relay (docs/spec/collect.md#joined-kinds) asks those few kinds
// alone, so it changes no coverage, however it ends: the tables, the kinds that history does not ask at the cut and the relays
// that covered a month are those of a twin record without such walks. Failing input: their rows with an `until`. Source of
// truth: the twin.
#[tokio::test]
async fn joined_kinds_cover_no_count() {
    let mut found = Vec::new();
    for is_asked in [false, true] {
        let rig = Rig::new().await;
        config(&rig, T - DAY, 0, LEVELS).await;
        rig.write(&[
            on(D, 1, MARCH - 10 * DAY, &[1, 2]),
            on(D, 2, MARCH + DAY, &[1, 2]),
        ])
        .await;
        // Relay 2 was asked under a configuration that skipped kind 7.
        let lacks = Walk {
            note: r#""skipped":[[7,7],[20000,29999]]"#,
            ..Walk::ok(2, (MARCH, APRIL))
        };
        walks(&rig, 1, &[lacks, Walk::ok(1, (MARCH, APRIL))]).await;
        if is_asked {
            let at = u64::try_from(D).unwrap() * DAY + 13 * HOUR;
            for (i, status) in [
                "ok",
                "saturated",
                "interrupted",
                "no_credit",
                "refused_auth",
            ]
            .into_iter()
            .enumerate()
            {
                let filter = format!(
                    r#"{{"since":{MARCH},"listed":"aa","kept":[[39123,39123]],"revisit":true,"joined":1}}"#
                );
                rig.ch(&format!(
                    "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, status) \
                     VALUES ({}, 1, 'anon', 'req', '{filter}', {at}, {at}, {at}, {}, 1, '{status}')",
                    10 + i,
                    at + 10
                ))
                .await;
            }
        }
        rig.run(D).await;
        let mut of = Vec::new();
        for read in [
            "SELECT * FROM coverage_span FINAL ORDER BY ALL",
            "SELECT * FROM coverage_month FINAL ORDER BY ALL",
            "SELECT * FROM month_relays ORDER BY ALL",
            "SELECT * FROM month_coverage ORDER BY ALL",
        ] {
            of.push(rig.read(read).await);
        }
        found.push(of);
    }
    let [without, with] = &found[..] else {
        unreachable!()
    };
    let differ: Vec<_> = without.iter().zip(with).filter(|(a, b)| a != b).collect();
    assert!(differ.is_empty(), "{differ:#?}");
    assert!(without.iter().all(|rows| !rows.is_empty()), "{without:?}");
}

// Property: the row that a restore writes for a lost month sent no request, so of a relay with that row alone no month
// says that it was read: not the denominators, not the table `collect_span`. Failing input: the end of the lost month,
// which counted. Source of truth: the rows written here, docs/spec/statistics.md#coverage.
#[tokio::test]
async fn a_lost_month_is_no_read() {
    let rig = Rig::new().await;
    config(&rig, T - DAY, 0, LEVELS).await;
    rig.write(&[on(D, 1, MARCH - 10 * DAY, &[1, 2, 5])]).await;
    let march = (MARCH, APRIL);
    let of = |relay, note| Walk {
        note,
        ..Walk::ok(relay, march)
    };
    let all = [of(1, EPHEMERAL), of(5, r#""lost":true"#)];
    walks(&rig, 1, &all).await;
    rig.run(D).await;
    let spans = rig
        .read("SELECT DISTINCT relay FROM collect_span ORDER BY relay")
        .await;
    assert_eq!(spans, ["1"]);
    let reader = rig.db.store_as(&rig.db.reader().await).await;
    let cut = u16::try_from(D).unwrap();
    let count = (202_503, Some(1));
    let found = denominators(&reader, &[count], cut).await.unwrap();
    let relays = found[&count];
    assert_eq!((relays.relays_collected, relays.relays_covered), (1, 1));
}
