//! `seen_only_here`: the events of a month seen on one relay only, by what their author declared.

use bigbrotr_jobs::stats::monthly::Run;
use bigbrotr_jobs::stats::run::Slice;

use crate::overlap::{MONTH, START, monthly_rows, run};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, hex32};
use crate::run::{apart, sent, slice};

const ROWS: &str = "\
SELECT relay, month, declared, sum(n), max(as_of) FROM seen_only_here GROUP BY relay, month, declared \
ORDER BY relay, declared";

const NAME: &str = "seen_only_here";

/// The time of the events: the sixth day of the month.
const AT: u64 = START + 5 * DAY;

/// A kind 10002 version of `author`, before the month unless `at` says so, that every test relay served.
fn list(author: &str, at: u64, n: u64, tags: &[&[&str]]) -> Ev {
    let list = Ev::new(10_002, author, at, &hex32(0x77, n), D).seen(2, "req", T, D);
    tags.iter().fold(list, |list, tag| list.tag(tag))
}

// Property: an event counts for the one canonical relay that it was seen on: seen on the relay and on a second address
// of it, or on the relay and the pseudo relay of an import, it is seen only there; seen on two relays, of a restricted
// kind, on a pseudo relay alone or with no body row, it is in no row. It is split by what the list of the author that
// held at `created_at` says of the relay as a write relay, under any of its addresses: `no` also where the current list
// names the relay and the list of that time another one, or names it for reading only; `unknown` with no list, with a
// first list after the event, and with a list stored at `meta`. Source of truth: docs/spec/statistics.md#claim-tests,
// and the rows counted by hand here.
#[tokio::test]
async fn seen_only_here_equals_direct() {
    let rig = Rig::new().await;
    let author = |n: u64| hex32(0xa0, n);
    let id = std::cell::Cell::new(0);
    let ev = |kind: u16, author: &str| {
        id.set(id.get() + 1);
        Ev::new(kind, author, AT, &hex32(1, id.get()), D)
    };
    let [none, yes, alias, moved, reads, late, meta, starts] = [1, 2, 3, 4, 5, 6, 7, 8].map(author);
    let before = START - 9 * DAY;
    let mut events = vec![
        list(&yes, before, 1, &[&["r", A], &["r", B, "read"]]),
        list(&alias, before, 2, &[&["r", ALIAS, "write"]]),
        list(&moved, before, 3, &[&["r", B]]),
        list(&moved, T, 4, &[&["r", A]]),
        list(&reads, before, 5, &[&["r", A, "read"]]),
        list(&late, AT + 1, 6, &[&["r", A]]).seen(1, "req", T, D),
        list(&meta, before, 7, &[]).level("meta"),
        list(&starts, AT, 8, &[&["r", A]]),
        // On the relay 1 only.
        ev(1, &none).seen(3, "req", T, D),
        ev(1, &none).seen(4, "import", T, D),
        ev(1, &yes),
        ev(1, &yes).seen(3, "live", T, D),
        ev(7, &alias),
        ev(1, &moved),
        ev(1, &reads),
        ev(1, &late),
        ev(1, &meta),
        ev(1, &starts),
        // On the relay 2 only.
        ev(1, &moved)
            .unseen()
            .seen(2, "req", T, D)
            .seen(4, "import", T, D),
        ev(1, &yes).unseen().seen(2, "neg", T, D),
        // In no row.
        ev(1, &yes).seen(2, "req", T, D),
        ev(1, &yes).unseen().seen(4, "import", T, D),
        ev(4, &yes),
        ev(78, &yes),
        ev(1059, &yes),
        ev(30_078, &yes),
        ev(1, &yes).unseen().seen(1, "live", T, D + 1),
    ];
    events.push(Ev::new(1, &yes, START - 1, &hex32(2, 1), D));
    events.push(Ev::new(1, &yes, START + 30 * DAY, &hex32(2, 2), D));
    rig.write(&events).await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES ({AT}, unhex('{}'), 1, 'live', 0, now64(3), {D}, 1)",
        hex32(3, 1)
    ))
    .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    let ran = run(&rig, NAME, MONTH, ONE).await.unwrap();
    assert_eq!(ran, Run::Done { as_of: D });
    let expected = [
        format!("1 {MONTH} yes 4 {D}"),
        format!("1 {MONTH} no 2 {D}"),
        format!("1 {MONTH} unknown 4 {D}"),
        format!("2 {MONTH} yes 1 {D}"),
        format!("2 {MONTH} no 1 {D}"),
    ];
    assert_eq!(rig.read(ROWS).await, expected);
}

/// Writes 5,000 events of November by 40 authors, each seen on one to three of the relays 1, 2 and 5, with 9 of 10 in one
/// hour; every other author has two lists, one that held in the first half of the month and one in the second.
pub(crate) async fn many(rig: &Rig) {
    let author = |n: &str| format!("toFixedString(unhex(hex(sipHash128(toUInt64({n})))), 32)");
    let event = format!(
        "sipHash64(number) AS h, unhex(leftPad(hex(number), 64, '0')) AS id, {} AS pubkey, \
         {START} + if(number % 10 > 0, 400000 + number % 3600, h % (30 * 86400)) AS created_at FROM numbers(5000)",
        author("number % 40")
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT 1, pubkey, created_at, id, 'full', {D} FROM (SELECT {event})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin(arraySlice([[1, 2, 5], [2, 1, 5], [5, 1, 2]][1 + h % 3], 1, 1 + h % 5 % 3)), \
                'live', 0, toDateTime64({T}, 3), {D}, 1 FROM (SELECT {event})"
    ))
    .await;
    let lists = format!(
        "SELECT 10002, {}, {START} - 86400 + half * 15 * 86400, unhex(leftPad(hex(900000 + 2 * n + half), 64, '0')), \
                [['r', if((n + half) % 4 = 0, '{A}', '{B}')]], 'full', {D} \
         FROM (SELECT number * 2 AS n, arrayJoin([0, 1]) AS half FROM numbers(20))",
        author("n")
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) {lists}"
    ))
    .await;
}

// Property: a month read in slices of at most 1,000 events gives the same rows, summed by their key, as in one slice,
// and as the month event by event, also when the engine has merged the parts of the slices. Source of truth: the query
// of the test, which takes for each event the last list before it, over `sightings` and `events`, and
// `system.query_log` for the slices.
#[tokio::test]
async fn seen_only_here_slices_exact() {
    let rig = Rig::new().await;
    many(&rig).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    let direct = format!(
        "SELECT r, {MONTH}, multiIf(empty(urls), 'unknown', has(urls, transform(r, [1, 2], ['{A}', '{B}'], 'none')), 'yes', 'no') AS declared, \
                count(), {D} \
         FROM (SELECT s.r AS r, s.id AS id, \
                      argMaxIf(l.tags[1][2], l.created_at, l.kind = 10002 AND l.created_at <= e.created_at) AS url, \
                      if(url = '', [], [url]) AS urls \
               FROM (SELECT id, any(relay) AS r FROM sightings GROUP BY id HAVING count() = 1) AS s \
               INNER JOIN events AS e ON e.id = s.id \
               LEFT JOIN (SELECT * FROM events WHERE kind = 10002) AS l ON l.pubkey = e.pubkey \
               GROUP BY s.r, s.id) \
         GROUP BY r, declared ORDER BY r, CAST(declared, 'Enum8(\\'yes\\' = 1, \\'no\\' = 2, \\'unknown\\' = 3)')"
    );
    let direct = rig.read(&direct).await;
    assert_eq!(direct.len(), 8, "the relay 5 is on no list: {direct:?}");
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    assert_eq!(rig.read(ROWS).await, direct);
    run(&rig, NAME, MONTH, 1_000).await.unwrap();
    // The engine merges the parts of a table at any time, so they do not tell the slices.
    rig.ch("OPTIMIZE TABLE seen_only_here FINAL").await;
    assert_eq!(rig.read(ROWS).await, direct);
    // 5,000 events and 20 lists take 6 slices or more, after the one of the first run.
    let sent = sent(&rig, NAME, 7).await;
    assert!(sent.iter().all(|s| s.code == 0), "{sent:?}");
    let slices: Vec<Slice> = sent.iter().map(|s| slice(&s.query)).collect();
    let (one, parts) = slices.split_first().unwrap();
    assert!(parts.len() >= 6, "{parts:?}");
    apart(parts);
    assert_eq!((parts[0].a, parts[parts.len() - 1].b), (one.a, one.b));
}

// Property: a month built again has the newer `as_of` on every row and no cell of the run before it: an event that a
// second relay served since then is seen only here no more, and one that came since then is. Source of truth: the
// events written here.
#[tokio::test]
async fn seen_only_here_reruns() {
    let rig = Rig::new().await;
    let author = hex32(0xa0, 1);
    let ev = |n: u64, ins: i32| Ev::new(1, &author, AT, &hex32(1, n), ins);
    rig.write(&[ev(1, D), ev(2, D), ev(3, D).unseen().seen(2, "req", T, D)])
        .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    let first = [
        format!("1 {MONTH} unknown 2 {D}"),
        format!("2 {MONTH} unknown 1 {D}"),
    ];
    assert_eq!(rig.read(ROWS).await, first);

    let later = D + 1;
    rig.write(&[
        list(&author, START, 1, &[&["r", A]]).seen(1, "req", T, later),
        ev(2, D).unseen().seen(2, "req", T + DAY, later),
        ev(3, D).unseen().seen(1, "req", T + DAY, later),
        ev(4, later),
    ])
    .await;
    rig.run(later).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    let second = [format!("1 {MONTH} yes 2 {later}")];
    assert_eq!(rig.read(ROWS).await, second);
    let as_of = "SELECT DISTINCT as_of FROM seen_only_here";
    assert_eq!(rig.read(as_of).await, [later.to_string()]);
}
