//! What authors declare: `write_relay_span` and its read, and `relay_declared`.

use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::sql;
use bigbrotr_store::Store;

use crate::moved::{Drawn, only, registry};
use crate::rebuild::{prune_before, rig as whole_rig, rows, trigger};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, after, hex32};
use crate::run::{limited, sent};

const NONE: u64 = u64::MAX;

const SPANS: &str = "SELECT lower(hex(pubkey)), url, marker, t_from, t_to, lower(hex(list)), tags_known \
                     FROM write_relay_span FINAL ORDER BY pubkey, t_from, list DESC, url, marker";

/// The answer of the read of the table for each of `asked`: author, canonical relay, instant.
async fn read(rig: &Rig, asked: &[(&str, u32, u64)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (author, relay, at) in asked {
        let (reason, declared) = rig
            .db
            .clickhouse()
            .query_raw(sql::load("write_relay_span_read").unwrap())
            .param("author", author)
            .param("relay", relay)
            .param("at", at)
            .fetch_one::<(String, String)>()
            .await
            .unwrap();
        out.push((declared, reason));
    }
    out
}

/// The same answer from the record: among the versions of the author that compete and are not younger than the instant,
/// the newest, at an equal `created_at` that with the lowest id, lists the relay or its alias 3 with no marker or
/// `write`. The arrival of a version is the first sighting on its first insert day, by a relay other than 4.
async fn direct(rig: &Rig, asked: &[(&str, u32, u64)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (author, relay, at) in asked {
        let text = rig
            .read(&format!(
                "WITH arrived AS (
                   SELECT id, min(first_seen) AS fs FROM sightings
                   WHERE relay != 4 AND (id, ins) IN (SELECT id, ins FROM events) GROUP BY id),
                 held AS (
                   SELECT e.level AS level, e.tags AS tags
                   FROM events AS e FINAL LEFT JOIN arrived AS a ON a.id = e.id
                   WHERE e.kind = 10002 AND e.pubkey = unhex('{author}') AND e.created_at <= {at}
                     AND e.created_at <= if(a.fs = 0, (e.ins + 1) * 86400, toUInt64(toUnixTimestamp(a.fs))) + 86400
                   ORDER BY e.created_at DESC, e.id ASC LIMIT 1)
                 SELECT multiIf(count() = 0, 'unknown no_list', any(level) = 'meta', 'unknown list_not_kept',
                   countIf(arrayExists(t -> t[1] = 'r' AND t[3] IN ('', 'write')
                     AND t[2] IN (SELECT url FROM relays WHERE if(id = 3, 1, id) = {relay}), tags)) > 0, 'yes ', 'no ')
                 FROM held"
            ))
            .await;
        let (declared, reason) = text[0].split_once(' ').unwrap();
        out.push((declared.to_owned(), reason.to_owned()));
    }
    out
}

// Property: every stored kind 10002 version that competes holds from its `created_at` to the next one, whatever the
// order in which they came: three versions on three insert days, the newest first; of two with one `created_at` the
// lowest id holds and the other has an empty span; one dated 86,401 s after its arrival is in no row, and one dated
// 86,400 s after it is; a version at `meta` has its span and no relay, and the read answers `unknown`,
// `list_not_kept`; a time before the first version answers `unknown`, `no_list`. A relay with the marker `read`, or
// with one that NIP-65 does not know, is no write relay; a marker of that sort beside none has no row. A URL that the
// rules refuse is in no row, two forms of one URL are one row, and an alias keeps its URL and counts for its relay. A
// version stored at `meta` and at `full` has its relays, whichever row came first. The arrival is the one of the first
// insert day, from no import: an earlier time on a later day or in an import takes no version out. A version that came
// after the last day of the job is not in the table yet. Source of truth: the rows and answers written here
// (docs/spec/statistics.md#claim-tests), and the direct query over `events` and `sightings`.
#[tokio::test]
async fn write_relay_span_equals_versions() {
    let rig = Rig::with_views().await;
    let [a, b] = [hex32(1, 1), format!("ff{}", "ff".repeat(31))];
    let list = |author: &str, at: u64, id: &str, ins: i32| Ev::new(10_002, author, at, id, ins);
    let id = |n: u64| hex32(0x40, n);
    let (one, two, three) = (T - 9 * DAY, T - 5 * DAY, T + 10);
    let late = T + 3 * DAY;
    // The two rows of the versions 1 and 5 stay apart until the job reads them.
    rig.ch("SYSTEM STOP MERGES events").await;
    let meta = |e: Ev| e.tag(&["d", ""]).level("meta").unseen();
    rig.write(&[meta(list(&b, T + DAY + 5, &id(5), D))]).await;
    rig.write(&[
        list(&a, three, &id(3), D)
            .tag(&["r", B, "write"])
            .tag(&["r", A, "both"]),
        list(&a, two, &id(2), D + 1)
            .tag(&["r", "WSS://A.example:443/"])
            .tag(&["r", A, "write"])
            .tag(&["r", A, "both"])
            .tag(&["r", B, "read"])
            .tag(&["r", "https://b.example"])
            .tag(&["r"]),
        list(&a, one, &id(1), D + 2).tag(&["r", ALIAS]),
        // One second of two versions: the higher id first.
        list(&b, one, &id(9), D).tag(&["r", A]),
        list(&b, one, &id(8), D).tag(&["r", B]),
        list(&b, two, &id(7), D).tag(&["d", ""]).level("meta"),
        list(&b, T + DAY + 6, &id(6), D)
            .tag(&["r", A])
            .arrives(T + 5),
        list(&b, T + DAY + 5, &id(5), D)
            .tag(&["r", A])
            .arrives(T + 5)
            .seen(4, "import", T, D)
            .seen(2, "req", T, D + 1),
        // Not there yet: the job runs up to D + 2.
        list(&a, late, &id(4), D + 3).tag(&["r", A]),
    ])
    .await;
    rig.write(&[meta(list(&a, one, &id(1), D + 2))]).await;
    rig.run(D + 2).await;
    let row = |author: &str, url: &str, marker: &str, from: u64, to: u64, id: &str, known: u8| {
        format!("{author} {url} {marker} {from} {to} {id} {known}")
    };
    let expected = [
        row(&a, "", "", one, two, &id(1), 1),
        row(&a, ALIAS, "", one, two, &id(1), 1),
        row(&a, "", "", two, three, &id(2), 1),
        row(&a, A, "", two, three, &id(2), 1),
        row(&a, A, "write", two, three, &id(2), 1),
        row(&a, B, "read", two, three, &id(2), 1),
        row(&a, "", "", three, NONE, &id(3), 1),
        row(&a, A, "other", three, NONE, &id(3), 1),
        row(&a, B, "write", three, NONE, &id(3), 1),
        row(&b, "", "", one, one, &id(9), 1),
        row(&b, A, "", one, one, &id(9), 1),
        row(&b, "", "", one, two, &id(8), 1),
        row(&b, B, "", one, two, &id(8), 1),
        row(&b, "", "", two, T + DAY + 5, &id(7), 0),
        row(&b, "", "", T + DAY + 5, NONE, &id(5), 1),
        row(&b, A, "", T + DAY + 5, NONE, &id(5), 1),
    ];
    assert_eq!(rig.read(SPANS).await, expected);
    // The view has one row for each list and one for each of its write relays, whatever the markers beside it.
    let view =
        "SELECT count(), uniqExact(pubkey, ifNull(url, ''), list_id) FROM bb_write_relay_span";
    assert_eq!(rig.read(view).await, ["13 13"]);

    let asked: [(&str, u32, u64); 13] = [
        (&a, 1, one - 1),
        (&a, 1, one),
        (&a, 2, one),
        (&a, 1, two - 1),
        (&a, 1, two),
        (&a, 2, two),
        (&a, 1, three),
        (&a, 2, NONE - 1),
        (&b, 1, one),
        (&b, 2, one),
        (&b, 2, two),
        (&b, 1, T + DAY + 5),
        (&b, 2, T + DAY + 6),
    ];
    let words = [
        "unknown no_list",
        "yes ",
        "no ",
        "yes ",
        "yes ",
        "no ",
        "no ",
        "yes ",
        "no ",
        "yes ",
        "unknown list_not_kept",
        "yes ",
        "no ",
    ];
    let answers: Vec<String> = read(&rig, &asked)
        .await
        .iter()
        .map(|(d, r)| format!("{d} {r}"))
        .collect();
    assert_eq!(answers, words);
    // The delete is a mutation, which waits for the merges.
    rig.ch("SYSTEM START MERGES events").await;
    rig.ch(&format!("DELETE FROM events WHERE ins > {}", D + 2))
        .await;
    assert_eq!(read(&rig, &asked).await, direct(&rig, &asked).await);
}

// Property: a version that comes on a later day closes the span of the version before it and leaves the rows of the
// other authors as they are, and a reader never sees a table between the two: each run fills `write_relay_span_next`
// and adds its rows with one statement. Source of truth: the rows written here, and `system.query_log`.
#[tokio::test]
async fn write_relay_span_swap() {
    let rig = Rig::new().await;
    let [a, b] = [hex32(1, 1), hex32(2, 2)];
    let id = |n: u64| hex32(0x40, n);
    let list = |author: &str, at: u64, n: u64, ins: i32| Ev::new(10_002, author, at, &id(n), ins);
    rig.write(&[
        list(&a, T, 1, D).tag(&["r", A]),
        list(&b, T, 2, D).tag(&["r", A]),
    ])
    .await;
    rig.run(D).await;
    let row = |author: &str, url: &str, from: u64, to: u64, n: u64| {
        format!("{author} {url}  {from} {to} {} 1", id(n))
    };
    let first = [
        row(&a, "", T, NONE, 1),
        row(&a, A, T, NONE, 1),
        row(&b, "", T, NONE, 2),
        row(&b, A, T, NONE, 2),
    ];
    assert_eq!(rig.read(SPANS).await, first);

    let next = T + DAY;
    rig.write(&[list(&a, next, 3, D + 1).tag(&["r", B])]).await;
    rig.run(D + 1).await;
    let second = [
        row(&a, "", T, next, 1),
        row(&a, A, T, next, 1),
        row(&a, "", next, NONE, 3),
        row(&a, B, next, NONE, 3),
        row(&b, "", T, NONE, 2),
        row(&b, A, T, NONE, 2),
    ];
    assert_eq!(rig.read(SPANS).await, second);
    let writes: Vec<String> = rig
        .db
        .query_log(
            "SELECT query FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND match(query, \
               '^(INSERT INTO|ALTER TABLE|TRUNCATE TABLE|DROP TABLE|EXCHANGE TABLES [a-z_]+ AND) write_relay_span( |$)') ORDER BY query_start_time_microseconds",
            2,
        )
        .await;
    let add = "ALTER TABLE write_relay_span ATTACH PARTITION ALL FROM write_relay_span_next";
    assert_eq!(writes, [add, add]);
}

// Property: a list that comes again after its month was removed has its spans, whichever other authors the record
// holds, and is the current one of its author when no newer one is there. No rebuild of the table comes between, because
// it keeps the lists of a removed month. Source of truth: the rows written here, once with that author alone and once
// beside a list of another author with the same first byte.
#[tokio::test]
async fn a_list_that_came_again_has_its_spans() {
    let november = T - 20 * DAY;
    let [a, other] = [format!("01{}", "01".repeat(31)), hex32(1, 2)];
    for beside in [false, true] {
        let rig = Rig::new().await;
        rig.ch(
            "INSERT INTO prune_log VALUES (77, now64(3), 'keep', '[202611]', ['events', 'sightings'], 'done', 3, 1, \
             now64(3))",
        )
        .await;
        // The record goes on after the prune: its last closed day has a note.
        rig.write(&[Ev::new(1, &other, T - DAY, &hex32(0x41, 1), D - 1)])
            .await;
        let ended = trigger(&rig, D - 1).await.unwrap().ended;
        assert!(ended.iter().all(|ended| ended.table != "write_relay_span"));
        let list = |author: &str, at: u64, n: u64| {
            Ev::new(10_002, author, at, &hex32(0x40, n), D).tag(&["r", A])
        };
        let mut lists = vec![list(&a, november, 1)];
        if beside {
            lists.push(list(&other, T, 2));
        }
        rig.write(&lists).await;
        rig.run(D).await;
        let current = "SELECT count() FROM current WHERE kind = 10002";
        assert_eq!(
            rig.read(current).await,
            [(1 + u8::from(beside)).to_string()]
        );
        let row = |author: &str, url: &str, from: u64, n: u64| {
            format!("{author} {url}  {from} {NONE} {} 1", hex32(0x40, n))
        };
        let mut expected = Vec::new();
        if beside {
            expected.extend([row(&other, "", T, 2), row(&other, A, T, 2)]);
        }
        expected.extend([row(&a, "", november, 1), row(&a, A, november, 1)]);
        assert_eq!(rig.read(SPANS).await, expected, "beside: {beside}");
    }
}

// Property: the lists of removed months end where the author's next one begins also after a rebuild that finds no list in
// the record: the copy of a month was made before that next list came. Each author is in it, whatever the parts. Source of
// truth: the two lists of each author written here, one of September and one of October.
#[tokio::test]
async fn the_lists_of_removed_months_alone_have_their_ends() {
    let rig = whole_rig().await;
    only(&rig, &[&["write_relay_span"]]).await;
    let lists = |at: u64, ins: i32, url: &str| -> Vec<Ev> {
        let list = |n: u8| Ev::new(10_002, &hex32(n * 60, 1), at, &hex32(n, at), ins);
        (0..4).map(|n| list(n).tag(&["r", url])).collect()
    };
    let (september, october) = (T - 80 * DAY, T - 50 * DAY);
    rig.write(&lists(september, D, A)).await;
    rig.run(D).await;
    prune_before(&rig, "2026-10").await;
    rig.write(&lists(october, D + 1, B)).await;
    rig.run(D + 1).await;
    prune_before(&rig, "2026-11").await;
    let ends = "SELECT t_from, t_to, url, count() FROM write_relay_span FINAL WHERE url != '' GROUP BY ALL ORDER BY ALL";
    let expected = [
        format!("{september} {october} {A} 4"),
        format!("{october} {NONE} {B} 4"),
    ];
    assert_eq!(rig.read(ends).await, expected);
    for k in [1_u64, 1_000] {
        let tables = ["write_relay_span"];
        let run = rebuild::run(rig.job(), &tables, Removed::Keep, after(D + 1), k);
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(rig.read(ends).await, expected, "{k}");
    }
}

/// Four authors with three notes each on relay 1, copied by relay 2, and their lists: three name relay 1 in some way, and
/// one of them relay 2 too. The author 5 has a list and no event on a relay.
fn declared() -> Vec<Ev> {
    let author = |n: u8| hex32(n, u64::from(n));
    let mut events = Vec::new();
    for n in 1..=4_u8 {
        for note in 0..3_u64 {
            let id = hex32(n, 100 + note);
            events.push(Ev::new(1, &author(n), T + note, &id, D).seen(2, "req", T + 60, D));
        }
    }
    let list = |n: u8, at: u64| Ev::new(10_002, &author(n), at, &hex32(n, at), D).unseen();
    events.extend([
        list(1, T + 5).tag(&["r", A, "read"]),
        list(2, T + 5).tag(&["r", ALIAS]),
        list(3, T + 4).tag(&["r", B]),
        list(3, T + 5)
            .tag(&["r", A, "write"])
            .tag(&["r", B])
            .tag(&["r", A]),
        list(5, T + 5).tag(&["r", B]),
    ]);
    events
}

// Property: `relay_declared` counts, per canonical relay, the pairs and the authors of `author_relay`, and those whose
// current kind 10002 lists the relay with any marker: an aggregator that holds events of authors who do not list it has
// a lower share than the relay that they list; a list that names the alias counts for the relay; an older list, and an
// author with a list and no event, count for nothing. A day of `author_relay` that is there twice counts once. Source of
// truth: the counts written here, and the direct query over `events` and `sightings`.
#[tokio::test]
async fn relay_declared_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&declared()).await;
    rig.run(D).await;
    let rows = "SELECT relay, events, declared, authors_seen, declared_authors FROM relay_declared ORDER BY relay";
    let expected = ["1 12 9 4 3", "2 12 3 4 1"];
    assert_eq!(rig.read(rows).await, expected);
    rig.ch("SYSTEM STOP MERGES author_relay").await;
    rig.checkpoint("author_relay", D - 1, "ok").await;
    rig.checkpoint("relay_declared", D - 1, "failed").await;
    rig.run(D).await;
    let twice = "SELECT count(), uniqExact(pk8, relay, ins) FROM author_relay";
    assert_eq!(rig.read(twice).await, ["16 8"]);
    assert_eq!(rig.read(rows).await, expected);
    assert_eq!(rig.read(&declared_direct(D)).await, expected);
}

/// The numbers of `relay_declared` from the record up to the insert day `day`.
fn declared_direct(day: i32) -> String {
    format!(
        "\
WITH lists AS (
  SELECT pubkey, tags FROM events WHERE kind = 10002 AND ins <= {day}
  ORDER BY created_at DESC, id ASC LIMIT 1 BY pubkey),
lists_of AS (
  SELECT DISTINCT pubkey, if(r.id = 3, 1, r.id) AS relay
  FROM (SELECT pubkey, arrayJoin(tags) AS t FROM lists WHERE t[1] = 'r') AS l INNER JOIN relays AS r ON r.url = l.t[2]),
pairs AS (
  SELECT DISTINCT e.pubkey AS pubkey, e.id AS id, if(s.relay = 3, 1, s.relay) AS relay
  FROM events AS e INNER JOIN sightings AS s ON s.id = e.id
  WHERE e.kind NOT IN (445, 1059) AND s.relay != 4 AND s.ins <= {day})
SELECT relay, count(), countIf((pubkey, relay) IN lists_of), uniqExact(pubkey),
       uniqExactIf(pubkey, (pubkey, relay) IN lists_of)
FROM pairs GROUP BY relay ORDER BY relay"
    )
}

// Property: the count over all authors has the same rows when it does not fit: it goes in halves of the authors, in the
// same run. Source of truth: the pairs and the lists written here, five relays for an author who lists four of them, and
// the codes in `system.query_log`.
#[tokio::test]
async fn relay_declared_that_does_not_fit_is_cut() {
    const AUTHORS: u64 = 100_000;
    let rig = whole_rig().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(2, 1), D)])
        .await;
    for sql in [
        "INSERT INTO relays (id, url, network, host) SELECT number, concat('wss://r', toString(number), '.example'), \
         'clearnet', number FROM numbers(5, 100)"
            .to_owned(),
        format!(
            "INSERT INTO author_relay SELECT toFixedString(substring(SHA256(toString(number)), 1, 8), 8), \
             5 + (number + r) % 100, {D}, 0, 1 + r FROM numbers({AUTHORS}) ARRAY JOIN range(5) AS r"
        ),
        format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins) \
             SELECT SHA256(toString(number)) AS author, \
                    if(r = 4, '', concat('wss://r', toString(5 + (number + r) % 100), '.example')), '', {T}, author, \
                    {NONE}, 1, {D} FROM numbers({AUTHORS}) ARRAY JOIN range(5) AS r"
        ),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()),
    ] {
        rig.ch(&sql).await;
    }
    rig.pg(&format!("UPDATE derived SET done_ins = {D}")).await;
    let made = async |store: &Store| {
        let run = rebuild::run(
            rig.job_on(store),
            &["relay_declared"],
            Removed::Keep,
            after(D),
            ONE,
        );
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let each = AUTHORS / 100;
        // A relay is the first of a thousand authors, the second of another thousand, and the fifth, whom no list names.
        let row = format!("100 {} {} {} {}", 15 * each, 10 * each, 5 * each, 4 * each);
        let rows = "SELECT count(), events, declared, authors_seen, declared_authors FROM relay_declared GROUP BY ALL";
        assert_eq!(rig.read(rows).await, [row]);
    };
    made(&limited(&rig, "max_memory_usage = 0").await).await;
    let peak: Vec<u64> = (rig.db)
        .query_log(
            "SELECT max(memory_usage) AS peak FROM system.query_log WHERE type = 'QueryFinish' \
             AND current_database = ? AND query_id LIKE 'bulk:%:relay_declared.%' HAVING peak > 0",
            1,
        )
        .await;
    made(&limited(&rig, &format!("max_memory_usage = {}", peak[0] / 4 * 3)).await).await;
    let sent = sent(&rig, "relay_declared", 4).await;
    assert!(sent.iter().any(|s| matches!(s.code, 241 | 734)), "{sent:?}");
}

// Property: a day adds to `relay_declared` what its authors change, and no more is read: after each of eight days it is
// what the record says, with lists that come after a newer one, authors with two lists in a day, a list with no relay and
// rows written after midnight. A run that stopped between the rows and their checkpoint counts them once, and so does the
// first run after another count of a table that it reads. The lists of a removed month still count. Source of truth: the
// direct query, `system.query_log`, and after the removal a rebuild.
#[tokio::test]
async fn relay_declared_by_the_authors_of_a_day() {
    const ROWS: &str = "SELECT relay, events, declared, authors_seen, declared_authors FROM relay_declared ORDER BY relay";
    let rig = whole_rig().await;
    registry(&rig).await;
    only(
        &rig,
        &[&["author_relay", "relay_declared", "write_relay_span"]],
    )
    .await;
    let mut drawn = Drawn::new(3, 100);
    let rebuilt = async |table: &'static str, day: i32| {
        let tables = [table];
        let run = rebuild::run(rig.job(), &tables, Removed::Keep, after(day), ONE);
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    for day in D..D + 8 {
        rig.write(&drawn.day(day)).await;
        if day == D + 6 {
            rebuilt("author_relay", day - 1).await;
        }
        rig.run(day).await;
        if day == D + 3 {
            rig.checkpoint("relay_declared", day - 1, "failed").await;
            rig.run(day).await;
        }
        let of_day = rig.read(ROWS).await;
        assert_eq!(of_day, rig.read(&declared_direct(day)).await, "{day}");
    }
    let twice = "SELECT count() > 0 FROM (SELECT 1 FROM events WHERE kind = 10002 GROUP BY pubkey, ins HAVING count() > 1)";
    assert_eq!(rig.read(twice).await, ["1"]);
    let statements = sent(&rig, "relay_declared", 9).await;
    let since: Vec<i32> = (statements.iter())
        .map(|sent| {
            let after = sent.query.split("ins > _CAST(").nth(1).unwrap();
            after.split(',').next().unwrap().parse().unwrap()
        })
        .collect();
    let expected = [0, D, D + 1, D + 2, 0, D + 3, D + 4, 0, D + 6];
    assert_eq!(since, expected);

    prune_before(&rig, "2026-11").await;
    let day = D + 8;
    rig.write(&drawn.day(day)).await;
    rig.run(day).await;
    let of_day = rig.read(ROWS).await;
    rebuilt("relay_declared", day).await;
    assert_eq!(of_day, rig.read(ROWS).await);
}

// Property: a day that a rebuild of `author_relay` counts beside itself has the pairs of before it, so the next day counts
// every author again, and no pair stays that the rebuild left out. The run of that day had stopped before
// `relay_declared`. Source of truth: a rebuild.
#[tokio::test]
async fn relay_declared_beside_the_rebuild_of_its_source() {
    let rig = whole_rig().await;
    registry(&rig).await;
    let tables = ["author_relay", "relay_declared", "write_relay_span"];
    only(&rig, &[&tables]).await;
    let rebuilt = async |tables: &[&str], day: i32| {
        let run = rebuild::run(rig.job(), tables, Removed::Keep, after(day), ONE);
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    let mut drawn = Drawn::new(3, 100);
    rig.write(&drawn.day(D)).await;
    rig.run(D).await;
    rebuilt(&tables, D).await;
    rig.checkpoint("relay_declared", D - 1, "failed").await;
    prune_before(&rig, "2026-11").await;
    rebuilt(&["author_relay"], D).await;
    let beside = "SELECT done_ins, state FROM derived_state FINAL WHERE tbl = 'relay_declared'";
    assert_eq!(rig.read(beside).await, [format!("{D} ok")]);
    rig.write(&drawn.day(D + 1)).await;
    rig.run(D + 1).await;
    let of_day = rows(&rig, "relay_declared").await;
    rebuilt(&["relay_declared"], D + 1).await;
    assert_eq!(of_day, rows(&rig, "relay_declared").await);
}

// Property: `authors_seen` is the authors with an event seen on the relay, and `declared_authors` those of them whose
// current list names it, whatever its marker, once per author; a key with gift wraps only on the relay is in neither,
// though its list names the relay, and so is an author who lists it and was seen elsewhere only. Source of truth: the
// counts written by hand.
#[tokio::test]
async fn relay_declared_counts_authors() {
    const ROWS: &str =
        "SELECT relay, authors_seen, declared_authors FROM relay_declared ORDER BY relay";
    let rig = Rig::new().await;
    let list = |n: u8, url: &str, marker: &str| {
        let id = hex32(n, 200);
        Ev::new(10_002, &hex32(n, u64::from(n)), T + 5, &id, D)
            .unseen()
            .tag(&["r", url, marker])
    };
    let mut events = declared();
    let mut elsewhere = Ev::new(1, &hex32(7, 7), T, &hex32(7, 1), D);
    elsewhere.seen[0].relay = 2;
    events.extend([
        Ev::new(1059, &hex32(6, 6), T, &hex32(6, 1), D),
        Ev::new(445, &hex32(6, 6), T, &hex32(6, 3), D),
        Ev::new(1059, &hex32(6, 6), T + 1, &hex32(6, 2), D).seen(2, "req", T, D),
        list(6, A, "write"),
        elsewhere,
        list(7, A, "read"),
    ]);
    rig.write(&events).await;
    rig.run(D).await;
    assert_eq!(rig.read(ROWS).await, ["1 4 3", "2 5 1"]);
}
