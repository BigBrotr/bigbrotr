//! `relay_list_stats` (docs/spec/statistics.md#relay-list-stats): the step of the day job after `relay_list`.

use bigbrotr_jobs::stats::day;

use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, after, hex32};
use crate::run::{limited, memory, sent};

const ROWS: &str = "SELECT toString(class) AS c, key, authors, declarations, write_authors, read_authors \
                    FROM relay_list_stats ORDER BY c, key";

/// The definition over the events, the registry and the state log, for the insert day 2026-12-09. The URLs of the test
/// are canonical already; relay 3 is an alias of 1. A version dated more than a day after its arrival is no list yet.
const DIRECT: &str = "\
WITH lists AS (SELECT pubkey, created_at, tags FROM events FINAL INNER JOIN sightings ON sightings.id = events.id
               WHERE kind = 10002 AND events.created_at <= toUnixTimestamp(first_seen) + 86400
               ORDER BY created_at DESC, id LIMIT 1 BY pubkey),
urls AS (SELECT DISTINCT pubkey, t[2] AS url, t[3] AS marker
         FROM (SELECT pubkey, arrayJoin(tags) AS t FROM lists) WHERE t[1] = 'r' AND startsWith(t[2], 'wss://')),
known AS (SELECT DISTINCT url, if(id = 3, 1, id) AS relay FROM relays),
latest AS (SELECT relay, to_state, health FROM relay_state_log WHERE at < toDateTime64('2026-12-10 00:00:00', 3, 'UTC')
           ORDER BY at DESC LIMIT 1 BY relay)
SELECT * FROM (
  SELECT 'relay' AS c, toString(known.relay) AS key, uniqExact(pubkey) AS authors, uniqExact(pubkey, url) AS declarations,
         uniqExactIf(pubkey, marker IN ('', 'write')) AS writes, uniqExactIf(pubkey, marker IN ('', 'read')) AS reads
  FROM urls INNER JOIN known USING url GROUP BY key
  UNION ALL
  SELECT 'size', toString(least(n, 20)) AS key, count(), 0, 0, 0
  FROM (SELECT lists.pubkey, uniqExactIf(urls.url, urls.url != '') AS n FROM lists LEFT JOIN urls USING pubkey GROUP BY 1)
  GROUP BY key
  UNION ALL
  SELECT 'age', toString(greatest(0, intDiv(toUnixTimestamp('2026-12-10 00:00:00', 'UTC') - toInt128(created_at), 31536000)))
           AS key, count(), 0, 0, 0
  FROM lists GROUP BY key
  UNION ALL
  SELECT 'known', multiIf(url NOT IN (SELECT url FROM known), 'not_known', to_state = '', 'unknown',
                          to_state = 'active', toString(health), toString(to_state)) AS key,
         uniqExact(pubkey), uniqExact(pubkey, url), 0, 0
  FROM urls LEFT JOIN known USING url LEFT JOIN latest ON latest.relay = known.relay GROUP BY key
  UNION ALL
  SELECT 'active', if(pubkey IN (SELECT pubkey FROM lists), 'listed', 'not_listed') AS key, uniqExact(pubkey), 0, 0, 0
  FROM events WHERE kind NOT IN (445, 1059) AND toStartOfMonth(toDate(toDateTime(least(created_at, 4294967295)))) = '2026-11-01'
  GROUP BY key)
ORDER BY c, key";

fn list(author: u8, at: u64, urls: &[(&str, &str)]) -> Ev {
    let id = hex32(author, at % 1_000_000);
    urls.iter().fold(
        Ev::new(10_002, &hex32(author, 1), at, &id, D),
        |list, (url, marker)| match *marker {
            "" => list.tag(&["r", url]),
            marker => list.tag(&["r", url, marker]),
        },
    )
}

fn note(author: u8, kind: u16, at: u64) -> Ev {
    Ev::new(
        kind,
        &hex32(author, 1),
        at,
        &hex32(author, 1_000_000 + at % 1_000_000),
        D,
    )
}

/// A line of the state log: the relay, its time, its state and its health.
async fn log(rig: &Rig, relay: u32, at: u64, state: &str, health: &str) {
    rig.ch(&format!(
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round) \
         VALUES ({relay}, toDateTime64({at}, 3, 'UTC'), '', '{state}', '{health}', 0)"
    ))
    .await;
}

// Property: every row of the five classes equals its definition over lists with each marker, one URL with two markers, an
// alias, which counts for its relay, beside that relay, URLs of a relay that is down, one that is dormant, one that is
// blocked, one with no line in the log and of no relay at all, a list with no URL, one with 21, and one dated in the future; the state is the last one before the end of the insert day, not a later one. Source of truth: the direct query,
// and the rows written by hand.
#[tokio::test]
async fn relay_list_stats_equals_direct() {
    let rig = Rig::new().await;
    let urls = [
        "wss://down.example",
        "wss://dormant.example",
        "wss://blocked.example",
    ];
    let [down, dormant, blocked] = urls;
    let nowhere = "wss://nowhere.example";
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES (10, '{down}', 'clearnet', 10), \
         (11, '{dormant}', 'clearnet', 11), (12, '{blocked}', 'clearnet', 12)"
    ))
    .await;
    let end = T + DAY;
    for (relay, at, state, health) in [
        (1, T - 9, "active", "down"),
        (1, T + 5, "active", "up"),
        (1, end, "dormant", ""),
        (10, T - DAY, "active", "up"),
        (10, end - 1, "active", "down"),
        (11, T, "dormant", ""),
        (12, T, "blocked", ""),
        (3, T, "alias", ""),
    ] {
        log(&rig, relay, at, state, health).await;
    }
    let many: Vec<String> = (0..21).map(|n| format!("wss://n{n}.example")).collect();
    let many: Vec<(&str, &str)> = many.iter().map(|url| (url.as_str(), "")).collect();
    rig.write(&[
        list(1, T - 3, &[(B, "")]),
        list(1, T, &[(A, "read"), (ALIAS, "write"), (down, "")]),
        list(
            2,
            end - 2 * 31_536_000,
            &[(A, ""), (A, "read"), (dormant, "write"), (nowhere, "")],
        ),
        list(
            3,
            end - 2 * 31_536_000 + 1,
            &[(ALIAS, "read"), (blocked, ""), (nowhere, "read")],
        ),
        list(4, end + 9, &[]),
        list(5, end + DAY / 2, &[(B, "write")]),
        list(5, u64::MAX, &[(A, "")]),
        list(6, T, &many),
        note(1, 1, T - 20 * DAY),
        note(7, 1, T - 20 * DAY),
    ])
    .await;
    rig.run(D).await;
    let rows = rig.read(ROWS).await;
    let expected = [
        "active listed 1 0 0 0",
        "active not_listed 1 0 0 0",
        "age 0 4 0 0 0",
        "age 1 1 0 0 0",
        "age 2 1 0 0 0",
        "known blocked 1 1 0 0",
        "known dormant 1 1 0 0",
        "known down 1 1 0 0",
        "known not_known 3 23 0 0",
        "known unknown 1 1 0 0",
        "known up 3 4 0 0",
        "relay 1 3 4 2 3",
        "relay 10 1 1 1 1",
        "relay 11 1 1 1 0",
        "relay 12 1 1 1 1",
        "relay 2 1 1 1 0",
        "size 0 1 0 0 0",
        "size 1 1 0 0 0",
        "size 20 1 0 0 0",
        "size 3 3 0 0 0",
    ];
    assert_eq!(rows, expected);
    assert_eq!(rows, rig.read(DIRECT).await);
    let as_of = "SELECT DISTINCT as_of FROM relay_list_stats";
    assert_eq!(rig.read(as_of).await, [D.to_string()]);
}

// Property: of three authors that were active in the last ended month two are `listed` and one is `not_listed`; an author
// that was active in the running month or the one before the last, and a key with gift wraps only, are in neither, though
// it has a list. With no author in the last ended month there is no row. Source of truth: the authors written here.
#[tokio::test]
async fn active_share() {
    const ACTIVE: &str =
        "SELECT key, authors FROM relay_list_stats WHERE class = 'active' ORDER BY key";
    // The first second of 2026-11 and the last one.
    let (first, last) = (20_758 * DAY, 20_788 * DAY - 1);
    let rig = Rig::new().await;
    rig.write(&[
        list(4, T, &[(A, "")]),
        note(4, 1, first - 1),
        list(5, T, &[(A, "")]),
        note(5, 1059, first),
        note(5, 445, first),
    ])
    .await;
    rig.run(D).await;
    assert_eq!(rig.read(ACTIVE).await, Vec::<String>::new());
    let mut events = [
        list(1, T, &[(A, "")]),
        note(1, 1, first),
        list(2, T, &[]),
        note(2, 7, last),
        note(3, 1, first + 9),
        note(6, 1, last + 1),
    ];
    events.iter_mut().for_each(|e| e.ins = D + 1);
    rig.write(&events).await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(ACTIVE).await, ["listed 2", "not_listed 1"]);
}

// Property: a new version of a list that drops a relay changes the counts at the next step, and no row of the table before
// stays: the relay that nobody lists now has none. A second step for one day writes the same rows. Source of truth: the
// lists written here.
#[tokio::test]
async fn swapped_whole() {
    let rig = Rig::new().await;
    rig.write(&[list(1, T, &[(A, ""), (B, "")]), list(2, T, &[(A, "")])])
        .await;
    rig.run(D).await;
    let relays = "SELECT key, authors, as_of FROM relay_list_stats WHERE class IN ('relay', 'size') ORDER BY class, key";
    let old = ["1 2", "2 1", "1 1", "2 1"].map(|row| format!("{row} {D}"));
    assert_eq!(rig.read(relays).await, old);
    let mut newer = list(1, T + 5, &[(A, "")]);
    newer.ins = D + 1;
    rig.write(&[newer]).await;
    rig.run(D + 1).await;
    let new = ["1 2", "1 2"].map(|row| format!("{row} {}", D + 1));
    assert_eq!(rig.read(relays).await, new);
    let all = rig.read(ROWS).await;
    rig.checkpoint("relay_list_stats", D, "ok").await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(ROWS).await, all);
}

// Property: the pairs of an author and a relay can be more than the memory of a statement holds, as when each of many lists
// names every relay: the class `relay` goes in parts of the relays, and each relay has its row once with every author.
// Source of truth: the lists written here, and `system.query_log`.
#[tokio::test]
async fn lists_of_every_relay_are_cut() {
    let rig = crate::delays::rig(&["relay_list_stats"], D).await;
    rig.ch("INSERT INTO relays (id, url, network) SELECT 100 + number, concat('wss://m', toString(number), '.io'), 'clearnet' \
            FROM numbers(4000)")
        .await;
    rig.ch(&format!(
        "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins) \
         SELECT unhex(hex(SHA256(toString(number)))) AS author, concat('wss://m', toString(relay), '.io'), \
                if(number % 4 = 0, 'read', ''), {T}, author, 18446744073709551615, 1, {D} \
         FROM numbers(200) ARRAY JOIN range(4000) AS relay"
    ))
    .await;
    rig.write(&[note(1, 1, T)]).await;
    let store = limited(&rig, &memory(90 << 20)).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let failed = report.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    let sums = "SELECT count(), uniqExact(key), min(authors), max(authors), sum(declarations), min(write_authors), \
                       min(read_authors) FROM relay_list_stats WHERE class = 'relay'";
    assert_eq!(rig.read(sums).await, ["4000 4000 200 200 800000 150 200"]);
    let sent = sent(&rig, "relay_list_stats", 5).await;
    assert!(sent.iter().all(|sent| sent.whole_or_cut()), "{sent:?}");
    assert!(sent.iter().any(|sent| sent.code != 0), "{sent:?}");
}
