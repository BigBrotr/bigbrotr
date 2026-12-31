//! `seen_day`, `facet_month` and `facet_day`: what each insert day brought per month of `created_at`, and the events of a
//! month or a day by a property of the event.

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Limits;

use crate::authors::three_days;
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

/// 23:30 UTC on Sunday 2026-12-06.
const SUNDAY: u64 = T - 3 * DAY + 84_600;

/// The events of `three_days`, with an alias address, the pseudo relay of an import and sightings that come on a later
/// day, and the edges of a size, a time and a level.
fn edges() -> Vec<Ev> {
    let ev = |n: u64, at: u64, ins: i32| Ev::new(1, &hex32(9, 9), at, &hex32(0xe0, n), ins);
    let mut events = three_days();
    let sizes = [0, 1, 2, 255, 256, 1 << 31, u32::MAX];
    events.extend(
        (1..)
            .zip(sizes)
            .map(|(n, bytes)| ev(n, T, D).content(bytes)),
    );
    events.extend([
        ev(10, SUNDAY, D),
        ev(11, SUNDAY + 1_800, D),
        ev(12, 0, D + 1).content(0),
        ev(13, u64::MAX, D + 1),
        ev(14, 1_577_836_799, D + 1),
        ev(15, 1_577_836_800, D + 1),
        ev(16, 2_208_988_799, D + 2),
        ev(17, 2_208_988_800, D + 2),
        ev(18, SUNDAY, D).level("lean"),
        ev(19, SUNDAY, D + 1).level("meta"),
        // The last insert day brings a pair of May, and no event of it.
        ev(20, T - 200 * DAY, D).seen(2, "req", T, D + 2),
    ]);
    events
}

/// The month of `created_at` as a `Date`, by its year and month, with one value for the time before 2020 and one for that
/// from 2040.
const MONTH: &str = "multiIf(created_at < 1577836800, makeDate(1970, 1, 1), created_at >= 2208988800, makeDate(2040, 1, 1), \
                     makeDate(toYear(toDateTime(created_at)), toMonth(toDateTime(created_at)), 1))";

// Property: after the job over three insert days each row of `seen_day` holds the events first stored on the insert day
// with a `created_at` in the month, their content bytes, and the (event, relay) pairs first known on it, in a month with
// no new event too; the time before 2020 and that from 2040 are one month each. A copy, a second address of a relay and
// the pseudo relay of an import count for nothing. The sums over the table are those of `kind_day` and of `relay_day`.
// Source of truth: the direct query over `events` and `sightings`.
#[tokio::test]
async fn seen_day_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    // Relay 3 is an alias of 1, and 4 a pseudo relay.
    let direct = format!(
        "SELECT ins, {MONTH} AS m, sum(e), sum(b), sum(p) FROM ( \
           SELECT ins, created_at, 1 AS e, content_len AS b, 0 AS p FROM events FINAL \
           UNION ALL \
           SELECT min(ins), created_at, 0, 0, 1 FROM sightings WHERE relay != 4 \
           GROUP BY created_at, id, if(relay = 3, 1, relay)) \
         GROUP BY ins, m ORDER BY ins, m"
    );
    let direct = rig.read(&direct).await;
    assert!(direct.len() > 10, "{direct:?}");
    rig.run(D + 2).await;
    let rows = "SELECT ins, month, events, received_bytes, events_on_relays FROM seen_day FINAL ORDER BY ins, month";
    assert_eq!(rig.read(rows).await, direct);
    assert!(direct.contains(&format!("{} 2026-05-01 0 0 1", D + 2)));
    for month in ["1970-01-01", "2020-01-01", "2039-12-01", "2040-01-01"] {
        let row = |row: &String| row.contains(&format!(" {month} "));
        assert!(direct.iter().any(row), "{month}: {direct:?}");
    }
    let sums = "SELECT sum(events), sum(received_bytes), sum(events_on_relays) FROM seen_day FINAL";
    let of_tables = "SELECT (SELECT sum(n) FROM kind_day FINAL), (SELECT sum(bytes) FROM kind_day FINAL), \
                     (SELECT sum(n) FROM relay_day FINAL)";
    assert_eq!(rig.read(sums).await, rig.read(of_tables).await);
}

const CELLS: &str = "SELECT facet, month, kind, value, sum(events) FROM facet_month FINAL \
                     WHERE ins <= {x} AND facet IN ('size', 'hour', 'level') \
                     GROUP BY facet, month, kind, value ORDER BY facet, month, kind, value";

/// The cells of the three facets up to the insert day `cut`, from `events`: the length of the content bytes in binary, the
/// hours since the Monday before 1970, a Thursday, and the level of the row that the engine keeps. A time after 2106 is
/// the last second of a `DateTime`.
fn direct(cut: i32) -> String {
    let facet = |name: &str, value: &str| {
        format!(
            "SELECT '{name}' AS facet, {MONTH} AS m, kind, toString({value}) AS value, count() AS n \
             FROM events FINAL WHERE ins <= {cut} GROUP BY m, kind, value"
        )
    };
    format!(
        "SELECT * FROM ({} UNION ALL {} UNION ALL {}) ORDER BY facet, m, kind, value",
        facet(
            "size",
            "if(content_len = 0, 0, length(trimLeft(bin(content_len), '0')))"
        ),
        facet(
            "hour",
            "(intDiv(least(created_at, 4294967295), 3600) + 72) % 168"
        ),
        facet("level", "level")
    )
}

// Property: after the same three days each cell of the facets `size`, `hour` and `level` holds the events of the month and
// kind with this value: no content is the bucket 0, one byte the bucket 1, the powers of two begin a bucket and the
// largest size ends the last one; Sunday 23:30 UTC is in the hour 167 and Monday 00:00 in the hour 0. The rows of each
// facet add up to the events of the kind. Source of truth: the direct query over `events`, and the values written here.
#[tokio::test]
async fn facet_size_hour_level_equal_direct() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    rig.run(D + 2).await;
    let cells = rig.read(&CELLS.replace("{x}", &(D + 2).to_string())).await;
    assert_eq!(cells, rig.read(&direct(D + 2)).await);
    let one = |cell: &str| assert!(cells.iter().any(|c| c == cell), "{cell}: {cells:#?}");
    for size in ["0 1", "2 1", "8 1", "9 1", "32 2"] {
        one(&format!("size 2026-12-01 1 {size}"));
    }
    one("size 1970-01-01 1 0 1");
    one("hour 2026-12-01 1 167 3");
    one("hour 2026-12-01 1 0 1");
    one("level 2026-12-01 1 meta 1");
    let sums = "SELECT facet, kind, sum(events) FROM facet_month FINAL WHERE facet IN ('size', 'hour', 'level') \
                GROUP BY facet, kind ORDER BY facet, kind";
    let of_kinds = "SELECT facet, kind, sum(n) FROM kind_day FINAL CROSS JOIN \
                    (SELECT arrayJoin(['hour', 'level', 'size']) AS facet) AS f GROUP BY facet, kind ORDER BY facet, kind";
    assert_eq!(rig.read(sums).await, rig.read(of_kinds).await);
}

// Property: `facet_month` is exact as of an insert day: the sums with `ins` up to the first of the three days are the
// cells of the events of that day alone. Source of truth: the direct query over the events of that day.
#[tokio::test]
async fn facet_month_as_of() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    rig.run(D + 2).await;
    let first = rig.read(&CELLS.replace("{x}", &D.to_string())).await;
    assert!(first.len() > 20, "{first:?}");
    assert_eq!(first, rig.read(&direct(D)).await);
    assert_ne!(first, rig.read(&direct(D + 1)).await);
}

/// The start value of the bound of free text, and the slices of a run in one piece.
const START: u64 = 1_000;

/// Brings every table to the insert day `day` with the bound `most_values` of free text.
async fn run(rig: &Rig, day: i32, bound: u64) {
    let ran = day::run(rig.job(), after(day), limits(bound)).await;
    let report = ran.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

/// Rebuilds the two tables with the same bound.
async fn again(rig: &Rig, day: i32, bound: u64) {
    let tables = ["facet_month", "facet_day"];
    let ran = rebuild::run(rig.job(), &tables, Removed::Keep, after(day), limits(bound)).await;
    let report = ran.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

fn limits(most_values: u64) -> Limits {
    Limits {
        most_values,
        ..ONE.into()
    }
}

/// The (event, value) pairs of `facet`, from `events`: the value is the expression `values`, an array, over the rows of
/// `of`. The same value twice in an event is one pair.
fn pairs(facet: &str, of: &str, values: &str) -> String {
    format!(
        "SELECT DISTINCT '{facet}' AS facet, arrayJoin({values}) AS value, id, substring(pubkey, 1, 8) AS key, kind, ins, \
                created_at, toDate(toDateTime(least(created_at, 4294967295))) AS day \
         FROM events FINAL WHERE level != 'meta' AND kind NOT IN (445, 1059, 4, 78, 30078) AND {of}"
    )
}

/// Every pair of the facets of docs/spec/statistics.md#day-tags, but those that name a key.
fn every_pair() -> String {
    let second = |tag: &str| {
        format!("arrayMap(t -> t[2], arrayFilter(t -> t[1] = '{tag}' AND t[2] != '', tags))")
    };
    let host = "arrayMap(x -> lowerUTF8(extract(x, '^url https://([^/:]+)')), arrayFlatten(arrayFilter(t -> t[1] = 'imeta', tags)))";
    let note = "[multiIf(arrayCount(t -> t[1] = 'e' AND t[4] != 'mention', tags) > 0, 'reply', \
                         arrayCount(t -> t[1] = 'q', tags) > 0, 'quote', 'note')]";
    let reaction = "[multiIf(content = '', '+', content IN ('+', '-'), content, match(content, '^:.*:$'), 'custom', \
                             lengthUTF8(content) < 9, 'short', 'other')]";
    let all = [
        pairs(
            "tag",
            "true",
            "arrayMap(t -> leftUTF8(t[1], 32), arrayFilter(t -> notEmpty(t), tags))",
        ),
        pairs(
            "hashtag",
            "kind = 1",
            &format!("arrayMap(v -> leftUTF8(lowerUTF8(v), 64), {})", second("t")),
        ),
        pairs(
            "client",
            "true",
            &format!(
                "arrayMap(v -> leftUTF8(v, 64), arraySlice({}, 1, 1))",
                second("client")
            ),
        ),
        pairs(
            "bridge",
            "true",
            "arraySlice(arrayMap(t -> lowerUTF8(t[3]), arrayFilter(t -> t[1] = 'proxy' AND t[3] != '', tags)), 1, 1)",
        ),
        pairs(
            "media_host",
            "true",
            &format!("arrayFilter(v -> v != '', {host})"),
        ),
        pairs(
            "report_type",
            "kind = 1984",
            "arrayMap(t -> lowerUTF8(t[3]), arrayFilter(t -> t[1] IN ('p', 'e') AND t[3] != '', tags))",
        ),
        pairs("note", "kind = 1", note),
        pairs("reaction", "kind = 7 AND level = 'full'", reaction),
        pairs(
            "nsec",
            "kind IN (0, 1, 42, 1111, 30023) AND level = 'full' AND content LIKE '%nsec1%'",
            "['form']",
        ),
    ];
    all.join(" UNION ALL ")
}

/// The pairs with the period `period` of their event, and as `v` the value, or `''` when the bound leaves it out: for an
/// insert day, a period and a facet of free text, the values in the order of their keys, their uses and their text, cut.
fn bounded(period: &str, most_values: u64) -> String {
    let all = every_pair();
    format!(
        "SELECT p.*, {period} AS period, \
                if(facet IN ('note', 'reaction', 'nsec') OR has(k.best, value), value, '') AS v \
         FROM ({all}) AS p LEFT JOIN ( \
           SELECT ins, period, facet, \
                  arrayMap(x -> x.3, arraySlice( \
                    arraySort(x -> (-toInt64(x.1), -toInt64(x.2), x.3), groupArray((keys, uses, value))), 1, {most_values})) \
                    AS best \
           FROM (SELECT ins, {period} AS period, facet, value, count(DISTINCT key) AS keys, count() AS uses FROM ({all}) \
                 GROUP BY ins, period, facet, value) GROUP BY ins, period, facet) AS k \
         ON k.ins = p.ins AND k.period = {period} AND k.facet = p.facet"
    )
}

/// The rows of the tag and content facets of `facet_month` by the direct query.
fn direct_month(bound: u64) -> String {
    let pairs = bounded(MONTH, bound);
    format!(
        "SELECT facet, period, kind, v, ins, count() FROM ({pairs}) WHERE facet != 'hashtag' \
         GROUP BY facet, period, kind, v, ins ORDER BY facet, period, kind, v, ins"
    )
}

/// The rows of `facet_day` by the direct query.
fn direct_day(bound: u64) -> String {
    let pairs = bounded("day", bound);
    format!(
        "SELECT facet, period, v, ins, count(), if(v = '', 0, count(DISTINCT key)) FROM ({pairs}) \
         WHERE facet IN ('hashtag', 'client', 'bridge', 'note') \
         GROUP BY facet, period, v, ins ORDER BY facet, period, v, ins"
    )
}

const ROWS_OF_MONTH: &str = "SELECT facet, month, kind, value, ins, events FROM facet_month FINAL \
                             WHERE facet NOT IN ('size', 'hour', 'level') ORDER BY facet, month, kind, value, ins";
const ROWS_OF_DAY: &str = "SELECT facet, day, value, ins, events, keys FROM facet_day FINAL ORDER BY facet, day, value, ins";

/// The events of the two tests below: the fixture of docs/spec/statistics.md#claim-tests over three insert days, and
/// events before 2020 and after 2106.
fn tagged() -> Vec<Ev> {
    let key = |n: u64| hex32(u8::try_from(n).unwrap(), n);
    let nine = "\u{65e5}".repeat(9);
    let nsec = format!("nsec1{}", "q".repeat(58));
    let id = hex32(4, 4);
    let mut events = Vec::new();
    let mut add = |ev: Ev| {
        let n = u64::try_from(events.len()).unwrap();
        events.push(Ev {
            id: hex32(0xe0, n),
            ..ev
        });
    };
    let ev = |kind: u16, by: u64, at: u64, ins: i32| Ev::new(kind, &key(by), at, "", ins);
    // a note that only mentions, a positional reply and a quote
    add(ev(1, 1, T, D).tag(&["e", &id, "", "mention"]));
    add(ev(1, 1, T, D).tag(&["e", &id]));
    add(ev(1, 2, T, D)
        .tag(&["q", &id])
        .tag(&["t", "One"])
        .tag(&["t", "two"]));
    // a client of one key and one of three, and a gift wrap and a group message that name it too
    add(ev(1, 1, T + 9, D).tag(&["client", "Rare"]));
    add(ev(7, 1, T + 9, D).tag(&["client", "Rare"]));
    for by in 1..=3 {
        add(ev(1, by, T + 9, D)
            .tag(&["client", "Kept"])
            .tag(&["t", &nine]));
        add(ev(30_023, by, T + 9, D).tag(&["client", "Kept"]));
        for kind in [445, 1059] {
            add(ev(kind, by, T + 9, D).tag(&["client", "Kept"]));
        }
        add(ev(20, by, T + 9, D).tag(&[
            "imeta",
            "url https://media.example/a",
            "url https://media.example/b",
        ]));
        add(ev(20, by, T + 9, D).tag(&["proxy", "x", "Web"]));
        add(ev(1984, by, T + 9, D)
            .tag(&["p", &id, "Spam"])
            .tag(&["e", &id, "nudity"]));
        // the next two insert days: the same day of created_at, and the months at the two ends of time
        add(ev(1, by, T + 9, D + 1)
            .tag(&["t", &nine])
            .tag(&["client", "Kept"]));
        add(ev(1, by, by, D + 1).tag(&["t", "old"]));
        add(ev(1, by, u64::MAX, D + 2).tag(&["t", "future"]));
        add(ev(3, by, 2_208_988_800, D + 2).tag(&["p", &id]));
    }
    // reactions, by their content
    for (by, text) in (1..).zip(["", "+", "-", ":a:", "\u{65e5}", "nine chars"]) {
        add(ev(7, by, T + 9, D).tag(&["p", &id]).text(text));
    }
    // the form of a private key: whole, stored at lean, and in a kind that is not read
    add(ev(1, 1, T, D).text(&nsec));
    add(ev(1, 1, T, D).text(&nsec).level("lean").tag(&["t", "x"]));
    add(ev(30_078, 1, T, D).text(&nsec));
    // the words of the kinds that a relay serves only to a party
    for kind in RESTRICTED {
        add(ev(kind.0, 1, T, D)
            .tag(&["client", "Private"])
            .tag(&["private-name", "x"])
            .tag(&["proxy", "x", "private-bridge"])
            .tag(&["imeta", "url https://private.example/a"]));
    }
    add(ev(1, 1, T, D).tag(&["client", "Kept"]).level("meta"));
    events
}

/// Runs the days of `tagged` with `bound`, then rebuilds, and compares `rows` with `direct` after each.
async fn equal_direct(rows: &str, direct: impl Fn(u64) -> String) -> Vec<String> {
    let mut of_start = Vec::new();
    for bound in [START, 2] {
        let rig = Rig::new().await;
        rig.write(&tagged()).await;
        run(&rig, D + 2, bound).await;
        let expected = rig.read(&direct(bound)).await;
        assert!(expected.len() > 10, "{expected:?}");
        assert_eq!(rig.read(rows).await, expected, "{bound:?}");
        again(&rig, D + 2, bound).await;
        assert_eq!(rig.read(rows).await, expected, "a rebuild with {bound:?}");
        if bound == START {
            of_start = expected;
        }
    }
    of_start
}

fn holds(rows: &[String], row: &str) {
    assert!(rows.iter().any(|r| r == row), "{row}: {rows:#?}");
}

// Property: each row of the tag and content facets of `facet_month` holds the new events of the insert day, month and
// kind with the value, or the uses of the values that the bound leaves out; the day job and a rebuild write the same
// rows, with the start value of the bound and with 2. A note that only mentions is a note, a client of one key has a row of
// its own because the table has room, an empty reaction is a `+`, a note stored at `lean` has no `nsec` and a gift wrap
// and a group message no facet. Source of truth: the direct query over `events`, and the rows written here.
#[tokio::test]
async fn facets_say_what_was_tagged() {
    let rows = equal_direct(ROWS_OF_MONTH, direct_month).await;
    let one = |row: &str| holds(&rows, &row.replace("{D}", &D.to_string()));
    one("client 2026-12-01 1 Kept {D} 3");
    one("client 2026-12-01 1 Rare {D} 1");
    one("client 2026-12-01 7 Rare {D} 1");
    assert!(rows.iter().all(|row| !row.contains("  ")), "{rows:#?}");
    one("note 2026-12-01 1 reply {D} 1");
    one("note 2026-12-01 1 quote {D} 1");
    one("reaction 2026-12-01 7 + {D} 3");
    one("nsec 2026-12-01 1 form {D} 1");
    one("report_type 2026-12-01 1984 spam {D} 3");
    one("media_host 2026-12-01 20 media.example {D} 3");
    one("bridge 2026-12-01 20 web {D} 3");
    assert!(
        rows.iter()
            .all(|row| !row.contains(" 1059 ") && !row.contains(" 445 ")),
        "{rows:#?}"
    );
    assert!(rows.iter().all(|row| !row.contains(" 30078 ")), "{rows:#?}");
}

// Property: each row of `facet_day` holds the new events of the insert day and the day of created_at with the value, and
// the keys that signed them, also a hashtag and a client that one key alone used, because the table has room; a hashtag
// of nine 3-byte characters stays whole. The day job and a rebuild write the same rows.
// Source of truth: the direct query over `events`, and the rows written here.
#[tokio::test]
async fn facet_day_equals_direct() {
    let rows = equal_direct(ROWS_OF_DAY, direct_day).await;
    let nine = "\u{65e5}".repeat(9);
    holds(&rows, &format!("hashtag 2026-12-09 {nine} {D} 3 3"));
    for of_one in ["one", "two", "x"] {
        holds(&rows, &format!("hashtag 2026-12-09 {of_one} {D} 1 1"));
    }
    holds(&rows, &format!("hashtag 1970-01-01 old {} 3 3", D + 1));
    holds(&rows, &format!("hashtag 2106-02-07 future {} 3 3", D + 2));
    holds(&rows, &format!("client 2026-12-09 Kept {D} 6 3"));
    holds(&rows, &format!("client 2026-12-09 Rare {D} 2 1"));
    assert!(rows.iter().all(|row| !row.contains("  ")), "{rows:#?}");
}

// Property: the two tables and the two views of the facets, whose statistics are the same for everybody, hold no word of an
// event of a restricted kind, though the table has room for a word of one key; the numbers of these kinds stay (`size`).
// Source of truth: the events written here, and docs/spec/security.md (no event of the restricted kinds without a token).
#[tokio::test]
async fn no_word_of_a_restricted_event() {
    let rig = Rig::with_views().await;
    rig.write(&tagged()).await;
    run(&rig, D + 2, START).await;
    let reader = rig.db.clickhouse_as(&rig.db.reader().await);
    let read = async |sql: &str| reader.query(sql).fetch_one::<u64>().await.unwrap();
    for table in ["facet_month", "facet_day", "bb_facet_month", "bb_facet_day"] {
        let words = |of: &str| {
            format!("SELECT count() FROM {table} WHERE positionCaseInsensitive(value, '{of}') > 0")
        };
        assert_eq!(read(&words("private")).await, 0, "{table}");
        assert!(read(&words("Rare")).await > 0, "{table}");
    }
    let kinds = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
    let sizes = format!(
        "SELECT uniqExact(kind) FROM facet_month WHERE facet = 'size' AND kind IN ({kinds})"
    );
    assert_eq!(read(&sizes).await, 4);
}

// Property: with room for 3 values, of six client names of one insert day and month the three with the most keys are
// kept: of the names with two keys the one with more uses, and of two that share both the lower one. The uses of the
// others add up in the row of the empty value, however many events one key signs with them, and a closed list as `note`
// has no bound. The day job and a rebuild of the month keep the same three. Source of truth: the events written here,
// counted by hand.
#[tokio::test]
async fn free_text_bound() {
    let rig = Rig::new().await;
    let mut events = Vec::new();
    for (client, keys, each) in [
        ("e-most", 3_u8, 1),
        ("d-uses", 2, 9),
        ("c-tie", 2, 1),
        ("b-tie", 2, 1),
        ("b-one", 1, 20),
        ("a-one", 1, 1),
    ] {
        for key in 1..=keys {
            for _ in 0..each {
                let n = u64::try_from(events.len()).unwrap();
                let note = Ev::new(1, &hex32(key, 0), T + n, &hex32(0xe0, n), D);
                events.push(note.tag(&["client", client]));
            }
        }
    }
    rig.write(&events).await;
    run(&rig, D, 3).await;
    let of_month = [
        format!("client 2026-12-01 1  {D} 23"),
        format!("client 2026-12-01 1 b-tie {D} 2"),
        format!("client 2026-12-01 1 d-uses {D} 18"),
        format!("client 2026-12-01 1 e-most {D} 3"),
        format!("note 2026-12-01 1 note {D} 46"),
        format!("tag 2026-12-01 1 client {D} 46"),
    ];
    let of_day = [
        format!("client 2026-12-09  {D} 23 0"),
        format!("client 2026-12-09 b-tie {D} 2 2"),
        format!("client 2026-12-09 d-uses {D} 18 2"),
        format!("client 2026-12-09 e-most {D} 3 3"),
        format!("note 2026-12-09 note {D} 46 3"),
    ];
    assert_eq!(rig.read(ROWS_OF_MONTH).await, of_month);
    assert_eq!(rig.read(ROWS_OF_DAY).await, of_day);
    again(&rig, D, 3).await;
    assert_eq!(rig.read(ROWS_OF_MONTH).await, of_month);
    assert_eq!(rig.read(ROWS_OF_DAY).await, of_day);
}

// Property: a key whose notes of one day with one hashtag were stored on two insert days is among the keys of both rows,
// so the keys do not add up, and the events do; an insert day with no tagged event writes no row. Source of truth: the
// notes written here.
#[tokio::test]
async fn facet_day_keys_per_insert_day() {
    let rig = Rig::new().await;
    let note = |key: u8, n: u64, ins: i32| {
        Ev::new(1, &hex32(key, 0), T + n, &hex32(0xe0, n), ins).tag(&["t", "nostr"])
    };
    rig.write(&[
        note(1, 1, D),
        note(2, 2, D),
        note(3, 3, D),
        note(1, 4, D + 1),
        note(1, 5, D + 1),
        note(4, 6, D + 1),
        note(5, 7, D + 1),
        Ev::new(3, &hex32(1, 0), T, &hex32(0xe1, 1), D + 2),
    ])
    .await;
    run(&rig, D + 2, START).await;
    let rows =
        "SELECT value, ins, events, keys FROM facet_day FINAL WHERE facet = 'hashtag' ORDER BY ins";
    let expected = [format!("nostr {D} 3 3"), format!("nostr {} 4 3", D + 1)];
    assert_eq!(rig.read(rows).await, expected);
    let of_last = format!("SELECT count() FROM facet_day WHERE ins = {}", D + 2);
    assert_eq!(rig.read(&of_last).await, ["0"]);
}
