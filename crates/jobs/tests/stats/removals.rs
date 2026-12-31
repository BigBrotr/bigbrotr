//! What the audits found gone, by cause: `relay_removal_month` (docs/spec/statistics.md#relay-removal-month).

use std::collections::BTreeMap;

use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::overlap::{MONTH, START, monthly_rows, run};
use crate::rebuild::prune_before;
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, TABLES, after, hex32};

const ROWS: &str = "SELECT relay, month, w_month, ins, retention, superseded, deleted, expired, unexplained, back, \
                           audited \
                    FROM relay_removal_month FINAL ORDER BY relay, month, w_month, ins";
const HOUR: u64 = 3_600;

/// A row of `transitions`: `address` gave the event `of` no more (`gone`), or again (`back`), in a session of a minute
/// that ended at the second `ended`.
fn moved(of: &Ev, address: u32, ended: u64, state: &str) -> String {
    format!(
        "({}, unhex('{}'), {address}, toDateTime64({ended} - 60, 3, 'UTC'), toDateTime64({ended}, 3, 'UTC'), '{state}', 1, \
         toUInt16(intDiv({ended}, 86400)))",
        of.at, of.id
    )
}

async fn transitions(rig: &Rig, rows: &[String]) {
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, ended, state, session, ins) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// An audit of `address` over `[from, to)` that ended at the second `ended`, with `compared` ids of the local set.
async fn audit(
    rig: &Rig,
    address: u32,
    (from, to): (u64, u64),
    ended: u64,
    status: &str,
    compared: u64,
) {
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) VALUES \
         (cityHash64({ended}, {address}, {from}), {address}, 'anon', 'neg', {from}, {to}, {ended} - 60, {ended}, '{status}', \
          {compared})"
    ))
    .await;
}

async fn rebuild(rig: &Rig, day: i32) {
    let report = rebuild::run(
        rig.job(),
        &["relay_removal_month"],
        Removed::Keep,
        after(day),
        ONE,
    );
    let report = report.await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

/// bb.presence says the rule for one event in its own words: each copy, which its relay gave once before the audit, is
/// absent with the cause of the table. One is below the horizon of its relay, and that cause comes before any other. The
/// one of a restricted kind has no removal, so its relay served it.
async fn presence_says_the_same(rig: &Rig, dropped: &[(Ev, u32, &str)], audited: u64) {
    rig.ch(
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT t.created_at, t.id, t.relay, 'req', 0, t.at - toIntervalSecond(60), {D} + 1, 1 \
         FROM transitions AS t WHERE t.state = 'gone'"
    ))
    .await;
    let (mut reads, mut expected) = (Vec::new(), Vec::new());
    for (e, address, cause) in dropped {
        let url = [A, B, ALIAS][usize::try_from(*address).unwrap() - 1];
        reads.push(format!(
            "SELECT id, presence, ifNull(cause, '') \
             FROM bb_presence(relay = '{url}', id = '{}', at = toDateTime64({audited}, 3))",
            e.id
        ));
        let cause = if *address != 2 && e.at < T {
            "retention"
        } else {
            cause
        };
        let presence = if cause.is_empty() { "served" } else { "absent" };
        expected.push(format!("{} {presence} {cause}", e.id));
    }
    let mut found = Vec::new();
    for reads in reads.chunks(7) {
        found.extend(rig.read(&reads.join(" UNION ALL ")).await);
    }
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    // While the audit ran nothing said that they are gone.
    let during = reads[0].replace(&audited.to_string(), &(audited - 1).to_string());
    assert_eq!(
        rig.read(&during).await,
        [format!("{} served ", dropped[0].0.id)]
    );
}

// Property: each event that an audit found gone counts once under the first cause that holds, on the canonical relay,
// the day of the audit and the month of its created_at. A relay drops an older profile, an older addressable version,
// and versions dated more than a day after their arrival, beside an older one, alone, and with no sighting
// (superseded); a note that its author named by id, one whose id ends with a zero byte, an addressable version named by
// its coordinate, also one stored at `meta`, the notes of authors who vanished for that relay, one by the URL of its
// other address, and a request to vanish itself, for another relay (deleted); and two events past their expiration, one
// at `meta` that ends with the audit, which began before (expired). Not a cause: a request of another author, a request older than the
// version, a coordinate of kind 1, which has none, a request that names a request, a vanish for another relay, an
// expiration after the audit, a date one day after the arrival, and an older sighting of an import. The ids below a
// horizon are `retention` in the month where its window begins, a return is `back`, and nothing counts for a restricted
// kind. bb.presence gives the same cause for each. A rebuild gives the same rows, and leaves those of a removed month.
// Source of truth: the cause written beside each event here (docs/spec/statistics.md#removal-causes), counted in this
// test.
#[tokio::test]
async fn removal_causes_equal_direct() {
    let rig = Rig::with_views().await;
    let author = |n: u64| hex32(u8::try_from(n).unwrap(), n);
    let (a, other, gone_here, gone_there, gone_alias) =
        (author(1), author(2), author(3), author(4), author(5));
    // No two begin with the same 8 bytes, as with real ids: a read by id looks at 8 locators of one prefix.
    let id = |n: u64| format!("{:04x}{}", 0x7000 + n, "11".repeat(30));
    let november = T - 20 * DAY;
    let audited = T + DAY + DAY / 2;
    let past = (T + HOUR).to_string();
    let future = (audited + 1).to_string();
    let coordinate = |d: &str| format!("30023:{a}:{d}");
    let ev = |kind: u16, author: &str, at: u64, n: u64| Ev::new(kind, author, at, &id(n), D);
    let long = |at: u64, n: u64, d: &str| ev(30_023, &a, at, n).tag(&["d", d]);
    let ends_with_zero = format!("71{}00", "11".repeat(30));
    let dropped = [
        (ev(0, &a, november, 1), 2, "superseded"),
        (long(november, 2, "x"), 2, "superseded"),
        (ev(1, &a, T, 3), 2, "deleted"),
        (Ev::new(1, &a, T, &ends_with_zero, D), 2, "deleted"),
        (long(november, 4, "y"), 2, "deleted"),
        (long(november, 5, "meta").level("meta"), 2, "deleted"),
        (ev(1, &gone_here, november, 6), 2, "deleted"),
        (ev(1, &gone_alias, november, 7), 1, "deleted"),
        (ev(1, &a, T, 8).tag(&["expiration", &past]), 2, "expired"),
        (
            ev(1, &a, T, 9)
                .tag(&["expiration", &audited.to_string()])
                .level("meta"),
            2,
            "expired",
        ),
        (ev(1, &a, T, 10), 2, "unexplained"),
        (long(T + 5, 11, "z"), 2, "unexplained"),
        (ev(1, &gone_there, november, 12), 2, "unexplained"),
        (
            ev(1, &a, T, 13).tag(&["expiration", &future]),
            2,
            "unexplained",
        ),
        (ev(1, &a, T, 14), 2, "unexplained"),
        (ev(1, &a, T, 15), 3, "unexplained"),
        // The oldest and the newest created_at: a month before 2020, and one past the last DateTime.
        (ev(1, &a, 0, 16), 2, "unexplained"),
        (ev(1, &a, u64::MAX, 17), 2, "unexplained"),
        (ev(4, &a, T, 18), 2, ""),
        (ev(3, &a, T + DAY + 1, 19).arrives(T), 2, "superseded"),
        (ev(10_002, &a, T + DAY + 1, 20).arrives(T), 2, "superseded"),
        (
            ev(10_003, &a, T + 2 * DAY + 1, 21).unseen(),
            2,
            "superseded",
        ),
        (ev(10_004, &a, T + DAY, 22).arrives(T), 2, "unexplained"),
        (
            ev(10_005, &a, T + DAY, 23)
                .arrives(T)
                .seen(4, "import", T - DAY, D),
            2,
            "unexplained",
        ),
        (ev(5, &a, T, 24), 2, "unexplained"),
        (
            ev(62, &gone_there, T, 25).tag(&["relay", "wss://other.example"]),
            2,
            "deleted",
        ),
    ];
    let returned = ev(1, &a, T, 30);
    let vanish = |author: &str, n: u64, relay: &str| ev(62, author, T, n).tag(&["relay", relay]);
    let mut events: Vec<Ev> = dropped.iter().map(|d| d.0.clone()).collect();
    events.extend([
        returned.clone(),
        ev(0, &a, T, 40),
        ev(3, &a, T, 47),
        long(T, 41, "x"),
        ev(5, &a, T + 1, 42)
            .tag(&["e", &id(3)])
            .tag(&["e", &ends_with_zero])
            .tag(&["a", &coordinate("y")])
            .tag(&["a", &coordinate("meta")])
            .tag(&["a", &coordinate("z")])
            .tag(&["a", &format!("1:{a}:")])
            .tag(&["e", &id(24)]),
        ev(5, &other, T + 1, 43).tag(&["e", &id(10)]),
        vanish(&gone_here, 44, "wss://b.example"),
        vanish(&gone_alias, 46, ALIAS),
    ]);
    rig.write(&events).await;
    let mut rows: Vec<String> = dropped
        .iter()
        .map(|(e, address, _)| moved(e, *address, audited, "gone"))
        .collect();
    rows.push(moved(&returned, 2, audited, "back"));
    rows.push(moved(&dropped[18].0, 2, audited + 60, "back"));
    transitions(&rig, &rows).await;
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES \
         (3, toDateTime64({audited} - 60, 3, 'UTC'), 1, 'anon', {november}, {T}, 5)"
    ))
    .await;
    // Each can be there twice (docs/spec/data.md#equal-rows).
    for table in ["retention", "transitions"] {
        rig.ch(&format!("SYSTEM STOP MERGES {table}")).await;
        rig.ch(&format!("INSERT INTO {table} SELECT * FROM {table}"))
            .await;
    }
    rig.run(D + 1).await;

    let causes = "SELECT lower(hex(id)), cause FROM gone_causes(a = 0, b = 18446744073709551615, i = repeat('00', 32), \
                  j = repeat('ff', 32), d1 = 0, d2 = 65535) ORDER BY id";
    let mut by_hand: Vec<String> = dropped
        .iter()
        .filter(|d| !d.2.is_empty())
        .map(|(e, _, cause)| format!("{} {cause}", e.id))
        .collect();
    by_hand.sort();
    assert_eq!(rig.read(causes).await, by_hand);
    presence_says_the_same(&rig, &dropped, audited).await;
    assert_eq!(rig.read(causes).await, by_hand);

    // The columns after the key: retention, superseded, deleted, expired, unexplained, back, audited.
    let mut cells: BTreeMap<(u32, u32), [u64; 7]> = BTreeMap::new();
    let words = [
        "retention",
        "superseded",
        "deleted",
        "expired",
        "unexplained",
    ];
    for (e, address, cause) in &dropped {
        let Some(column) = words.iter().position(|w| w == cause) else {
            continue;
        };
        let month = match e.at {
            0 => 197_001,
            u64::MAX => 210_602,
            at if at < T - 9 * DAY => 202_611,
            _ => 202_612,
        };
        let relay = if *address == 3 { 1 } else { *address };
        cells.entry((relay, month)).or_default()[column] += 1;
    }
    cells.entry((1, 202_611)).or_default()[0] += 5;
    cells.entry((2, 202_612)).or_default()[5] += 1;
    let expected: Vec<String> = cells
        .iter()
        .map(|((relay, month), n)| {
            let n = n.map(|n| n.to_string()).join(" ");
            format!("{relay} 202612 {month} {} {n}", D + 1)
        })
        .collect();
    assert_eq!(rig.read(ROWS).await, expected);

    rig.ch("TRUNCATE TABLE relay_removal_month").await;
    rebuild(&rig, D + 1).await;
    assert_eq!(rig.read(ROWS).await, expected);
    prune_before(&rig, "2026-12").await;
    rebuild(&rig, D + 1).await;
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property: `audited` is one pass and not a sum of passes: a relay audited on each of the 30 days, over a window of
// November and one of December, has the ids of the largest pass of each window in the view, and one row per day in the
// table. An audit that was not `ok`, one that compared nothing and a walk give no `audited`; a paged relay with rows of
// spot checks alone has its counts, `audited` 0 and no share; the rows of a restricted kind count for nothing. Source
// of truth: the audits written here.
#[tokio::test]
async fn removal_table_equals_audit_rows() {
    let rig = Rig::with_views().await;
    let last = D + 29;
    for table in TABLES {
        rig.checkpoint(table, last, "ok").await;
    }
    rig.checkpoint("relay_removal_month", D - 1, "ok").await;
    let december = 20_788 * DAY;
    let (one, two) = ((december - 30 * DAY, december), (december, T));
    let mut expected = Vec::new();
    for n in 0..30 {
        let noon = T + n * DAY + DAY / 2;
        // Days 0 to 22 are in December.
        let month = if n < 23 { 202_612 } else { 202_701 };
        // The address asked changes, and the counts stay with the relay.
        audit(
            &rig,
            if n % 2 == 0 { 1 } else { 3 },
            one,
            noon,
            "ok",
            100 + n,
        )
        .await;
        audit(&rig, 1, two, noon, "ok", 50 - n).await;
        let day = u64::try_from(D).unwrap() + n;
        expected.push(format!("1 {month} 202611 {day} 0 0 0 0 0 0 {}", 100 + n));
        expected.push(format!("1 {month} 202612 {day} 0 0 0 0 0 0 {}", 50 - n));
    }
    audit(&rig, 2, one, T + 7, "inconsistent", 900).await;
    audit(&rig, 2, one, T + 8, "ok", 0).await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, found) VALUES \
         (5, 2, 'anon', 'req', {}, {}, {T}, {T} + 9, 'ok', 900)",
        one.0, one.1
    ))
    .await;
    let note = Ev::new(1, &hex32(1, 1), T - 20 * DAY, &hex32(0x70, 1), D);
    let direct_message = Ev::new(4, &hex32(1, 1), T - 20 * DAY, &hex32(0x70, 2), D);
    rig.write(&[note.clone(), direct_message.clone()]).await;
    transitions(
        &rig,
        &[
            moved(&note, 2, T + HOUR, "gone"),
            moved(&direct_message, 2, T + HOUR, "gone"),
            moved(&direct_message, 2, T + 2 * HOUR, "back"),
        ],
    )
    .await;
    rig.run(last).await;
    expected.push(format!("2 202612 202611 {D} 0 0 0 0 1 0 0"));
    expected.sort();
    let mut rows = rig.read(ROWS).await;
    rows.sort();
    assert_eq!(rows, expected);

    let view = "SELECT relay, month, unexplained, audited, ifNull(toString(unexplained_share), 'none') \
                FROM bb_relay_removal_month ORDER BY relay, month";
    let shown = [
        format!("{A} 2026-12-01 0 {} 0", 122 + 50),
        format!("{A} 2027-01-01 0 {} 0", 129 + 27),
        "wss://b.example 2026-12-01 1 0 none".to_owned(),
    ];
    assert_eq!(rig.read(view).await, shown);
}

// Property (#2655): a pass over a month that ends after midnight counts whole: the row of its last day has the ids of all
// its parts, that of the day before the parts that it had by then, and the view takes the whole pass. Of two passes that
// have a part on one day the larger one counts, not their sum. A rebuild gives the same rows. Source of truth: the audits
// written here, three visits of 300,000 ids. Race: midnight comes between two parts of a pass. Hostile: the next pass
// begins on the day on which this one ends.
#[tokio::test]
async fn a_pass_over_midnight_counts_whole() {
    let rig = Rig::with_views().await;
    let last = D + 1;
    for table in TABLES {
        rig.checkpoint(table, last, "ok").await;
    }
    rig.checkpoint("relay_removal_month", D - 1, "ok").await;
    let december = 20_788 * DAY;
    let november = december - 30 * DAY;
    let part = |of: std::ops::Range<u64>| (november + of.start * DAY, november + of.end * DAY);
    let midnight = T + DAY;
    let parts = [
        (part(20..30), midnight - 40 * 60),
        (part(10..20), midnight - 20 * 60),
        (part(0..10), midnight + 60),
        // The next pass, as far as its first part.
        (part(15..30), midnight + 12 * HOUR),
    ];
    for (window, ended) in parts {
        audit(&rig, 1, window, ended, "ok", 300_000).await;
    }
    // A day with no row of the record has no statistics.
    let note = Ev::new(1, &hex32(1, 1), T - 20 * DAY, &hex32(0x70, 1), D);
    rig.write(&[note]).await;
    rig.run(last).await;
    let row = |month: u32, day: i32, ids: u32| format!("1 {month} 202611 {day} 0 0 0 0 0 0 {ids}");
    let expected = [row(202_612, D, 600_000), row(202_612, D + 1, 900_000)];
    assert_eq!(rig.read(ROWS).await, expected);
    let view = "SELECT audited FROM bb_relay_removal_month";
    assert_eq!(rig.read(view).await, ["900000"]);
    rebuild(&rig, last).await;
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property: the month of a removal is the month of its denominator: an audit that begins on the last day of a month and
// ends in the next one is one row, with the ids that it found gone and those that it compared. Source of truth: the audit
// written here, whose rows have the time of its start as collect writes them (docs/spec/data.md#transitions).
#[tokio::test]
async fn an_audit_over_the_end_of_a_month_is_one_row() {
    let rig = Rig::new().await;
    let january = 20_819 * DAY;
    let day = i32::try_from(january / DAY).unwrap();
    for table in TABLES {
        rig.checkpoint(table, day, "ok").await;
    }
    rig.checkpoint("relay_removal_month", day - 1, "ok").await;
    let november = 20_758 * DAY;
    let note = Ev::new(1, &hex32(1, 1), november + 5 * DAY, &hex32(0x70, 1), D);
    rig.write(std::slice::from_ref(&note)).await;
    // From 23:59:30 to 00:00:30: `audit` begins 60 s before its end.
    let ended = january + 30;
    audit(&rig, 1, (november, november + 30 * DAY), ended, "ok", 900).await;
    transitions(&rig, &[moved(&note, 1, ended, "gone")]).await;
    rig.run(day).await;
    assert_eq!(
        rig.read(ROWS).await,
        [format!("1 202612 202611 {day} 0 0 0 0 1 0 900")]
    );
}

// Property: an event that expired by the end of the session that found it gone has the cause `expired`, also when it
// expired after the start, which is the time of the row: the relay can have said what it holds as late as that. One that
// expires a second after the end is `unexplained`. `gone_causes`, bb.presence and the events of a month say the same.
// Source of truth: docs/spec/statistics.md#removal-causes (NIP-40), the times written here.
#[tokio::test]
async fn an_event_that_expires_during_the_audit_is_expired() {
    let rig = Rig::with_views().await;
    let (started, ended) = (T + DAY, T + DAY + 1_200);
    let id = |n: u64| format!("{:04x}{}", 0x7000 + n, "11".repeat(30));
    let until = |n: u64, at: u64| {
        Ev::new(1, &hex32(1, 1), START + n, &id(n), D).tag(&["expiration", &at.to_string()])
    };
    let events = [
        (until(1, started), "expired"),
        (until(2, started + 600), "expired"),
        (until(3, ended), "expired"),
        (until(4, ended + 1), "unexplained"),
    ];
    let bodies: Vec<Ev> = events.iter().map(|(e, _)| e.clone()).collect();
    rig.write(&bodies).await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) VALUES \
         (77, 2, 'anon', 'neg', {START}, {START} + 100, {started}, {ended}, 'ok', 4)"
    ))
    .await;
    let rows: Vec<String> = (events.iter())
        .map(|(e, _)| {
            format!(
                "({}, unhex('{}'), 2, toDateTime64({started}, 3, 'UTC'), toDateTime64({ended}, 3, 'UTC'), 'gone', 77, \
                  toUInt16(intDiv({ended}, 86400)))",
                e.at, e.id
            )
        })
        .collect();
    transitions(&rig, &rows).await;
    let by_hand: Vec<String> = events
        .iter()
        .map(|(e, c)| format!("{} {c}", e.id))
        .collect();
    let causes = "SELECT lower(hex(id)), cause FROM gone_causes(a = 0, b = 18446744073709551615, i = repeat('00', 32), \
                  j = repeat('ff', 32), d1 = 0, d2 = 65535) ORDER BY id";
    assert_eq!(rig.read(causes).await, by_hand);
    let dropped: Vec<(Ev, u32, &str)> = events.into_iter().map(|(e, c)| (e, 2, c)).collect();
    presence_says_the_same(&rig, &dropped, ended).await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 2, "ok").await;
    run(&rig, "no_holder_left", MONTH, ONE).await.unwrap();
    // The other relay of each event was never audited.
    let month = "SELECT kind, events, not_audited, caused, none_left FROM no_holder_left";
    assert_eq!(rig.read(month).await, ["1 4 1 3 0"]);
}
