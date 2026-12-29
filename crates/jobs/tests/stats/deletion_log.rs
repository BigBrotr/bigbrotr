//! What the requests to delete and to vanish ask for, counted once at the end of each closed insert day
//! (docs/spec/statistics.md#deletion-log).

use std::time::SystemTime;

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_query::stats::{self, DeletionsAsk, Paging};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use serde_json::{Value, json};

use crate::query::{ANSWER, query};
use crate::rig::{D, DAY, Ev, Numbers, ONE, Rig, T, after, hex32};
use crate::run::{Sent, limited, memory, sent};

const LOCATE: &str = "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events";

/// The rows of the log.
const LOG: &str = "SELECT toInt32(toRelativeDayNum(insert_day)) - {D}, * EXCEPT (insert_day, at) FROM deletion_log FINAL ORDER BY insert_day";

/// The same seven numbers from the whole record as it is now: each target joined with `id_index` and `events`, and each
/// winner of `current` with the requests.
const DIRECT: &str = "\
WITH
  (SELECT groupArray(kind) FROM kinds WHERE has(marks, 'restricted')) AS of_party,
  asked AS (SELECT DISTINCT target, author, toFixedString(substring(target, 1, 8), 8) AS id8 FROM deletion WHERE tk = 'e'),
  found AS (SELECT DISTINCT id8, kind, created_at, pk4 FROM id_index
            WHERE id8 IN (SELECT id8 FROM asked) AND NOT has(of_party, kind)),
  winners AS (
    SELECT pubkey, concat(toString(kind), ':', lower(hex(pubkey)), ':', d) AS coordinate, max(w) AS winner, winner.1 AS at,
           substring(bitNot(winner.2), 1, 32) AS id
    FROM current WHERE NOT has(of_party, kind) GROUP BY kind, pubkey, d)
SELECT
  (SELECT uniqExact(id) FROM events WHERE (kind, pubkey, created_at, id) IN (
     SELECT f.kind, a.author, f.created_at, toFixedString(a.target, 32) FROM asked AS a INNER JOIN found AS f ON f.id8 = a.id8
     WHERE f.pk4 = toFixedString(substring(a.author, 1, 4), 4))),
  (SELECT uniqExact(target) FROM asked WHERE id8 NOT IN (SELECT id8 FROM found)),
  (SELECT uniqExact(target) FROM deletion WHERE tk = 'a' AND splitByChar(':', target)[2] = lower(hex(author))),
  (SELECT uniqExact(target) FROM deletion WHERE tk = 'v'),
  countIf((w.id, w.pubkey) IN (SELECT target, author FROM deletion WHERE tk = 'e')),
  countIf(a.is_asked AND a.last >= w.at), countIf(v.is_asked AND v.last >= w.at)
FROM winners AS w
LEFT JOIN (SELECT target, author, max(del_ca) AS last, true AS is_asked FROM deletion WHERE tk = 'a' GROUP BY target, author) AS a
  ON a.target = w.coordinate AND a.author = w.pubkey
LEFT JOIN (SELECT author, max(del_ca) AS last, true AS is_asked FROM deletion WHERE tk = 'v' AND scope = '' GROUP BY author) AS v
  ON v.author = w.pubkey";

async fn log(rig: &Rig) -> Vec<String> {
    rig.read(&LOG.replace("{D}", &D.to_string())).await
}

/// `events` with their rows of `id_index`, as the chain writes them.
async fn write(rig: &Rig, events: &[Ev]) {
    rig.write(events).await;
    rig.ch(LOCATE).await;
}

/// The key of the author `n`. The fourth byte is zero: `id_index` names an author by 4 bytes.
fn author(n: u64) -> String {
    hex32(0xa0, n << 8)
}

/// Events of 6 days, drawn: notes, profiles, articles, private events, and requests of the same few authors that name
/// ids, their own and those of others, of the days before and after and of no event, coordinates, and the author.
fn drawn() -> Vec<Vec<Ev>> {
    let mut numbers = Numbers(2_811);
    let kinds = [1, 0, 30_023, 1, 30_023, 4, 30_078, 10_002];
    let mut days: Vec<Vec<Ev>> = Vec::new();
    for day in 0..6 {
        let day: Vec<Ev> = (0..30)
            .map(|_| {
                let kind = kinds[usize::try_from(numbers.below(8)).unwrap()];
                let of = numbers.below(5);
                let at = T + numbers.below(6) * DAY / 2 - DAY;
                let id = numbers.id();
                let d = ["x", "y:z", ""][usize::try_from(numbers.below(3)).unwrap()];
                Ev::new(kind, &author(of), at, &id, D + day).tag(&["d", d])
            })
            .collect();
        days.push(day);
    }
    let all: Vec<Ev> = days.concat();
    for (n, day) in days.iter_mut().enumerate() {
        let ins = D + i32::try_from(n).unwrap();
        for _ in 0..12 {
            let of = numbers.below(5);
            let at = T + numbers.below(6) * DAY / 2 - DAY;
            let request = Ev::new(5, &author(of), at, &numbers.id(), ins);
            let request = (0..3).fold(request, |request, _| {
                let named = &all[usize::try_from(numbers.below(180)).unwrap()];
                let d = &named.tags[0][1];
                match numbers.below(6) {
                    0 => request.tag(&["e", &numbers.id()]),
                    1 => request.tag(&["a", &format!("{}:{}:{d}", named.kind, named.author)]),
                    2 => request.tag(&["a", &format!("30023:{}:{d}", author(of))]),
                    _ => request.tag(&["e", &named.id]),
                }
            });
            day.push(request);
        }
    }
    // one author asks every relay on the third day, and one a single relay
    for (of, relay) in [(3, "ALL_RELAYS"), (4, "wss://a.example")] {
        let vanish = Ev::new(62, &author(of), T, &numbers.id(), D + 2);
        days[2].push(vanish.tag(&["relay", relay]));
    }
    days
}

// Property: after each closed day the log has the numbers that the whole record gives on that evening: with targets
// that come before their request, after it and on its day, one id that two authors name, versions that take a mark
// away, a request to vanish from one relay and from all; also after a prune took a month and an author's events, after
// `deletion` was built again from what is left, with an event that came back, and on a day of an import with more
// events than there are requests, which looks up every request; no other day after the first does. A row that is
// written stays as it is, but for that of the last day after the rebuild. Source of truth: the two statements over the
// whole record, written here.
#[tokio::test]
async fn each_day_equals_the_whole_record() {
    let rig = Rig::new().await;
    let days = drawn();
    let mut rows = Vec::new();
    for (n, events) in (0..).zip(&days) {
        if n == 3 {
            // what a prune leaves: the events are gone, `current` and `deletion` are as they were
            rig.ch(&format!(
                "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
                 (1, {T}, 'author', '', ['events'], 'done', 3, 0, {T})"
            ))
            .await;
            rig.ch(&format!(
                "DELETE FROM events WHERE pubkey = unhex('{}') OR id < unhex('30')",
                author(1)
            ))
            .await;
            rig.ch("TRUNCATE TABLE id_index").await;
            rig.ch(LOCATE).await;
        }
        if n == 4 {
            let run = rebuild::run(rig.job(), &["deletion"], Removed::Keep, after(D + 3), ONE);
            assert!(run.await.unwrap().unwrap().failed.is_empty());
            // the requests that are left are counted again for the last day
            rig.run(D + 3).await;
            rows[3] = format!("3 {}", rig.read(DIRECT).await[0]);
            assert_eq!(log(&rig).await, rows, "after the rebuild");
            // an event of a removed one's author comes back
            let mut back = days[0][0].clone();
            back.ins = D + 4;
            back.seen[0].ins = D + 4;
            write(&rig, &[back]).await;
        }
        write(&rig, events).await;
        if n == 5 {
            let import = (0..400).map(|i| Ev::new(1, &author(2), T, &hex32(2, i), D + n));
            write(&rig, &import.collect::<Vec<_>>()).await;
        }
        rig.run(D + n).await;
        let direct = rig.read(DIRECT).await;
        rows.push(format!("{n} {}", direct[0]));
        assert_eq!(log(&rig).await, rows, "day {n}");
    }
    let looks = sent(&rig, "deletion", 12).await;
    let looks = looks
        .iter()
        .filter(|sent| sent.query.contains("hit.found > 0"));
    let every: Vec<bool> = looks
        .map(|sent| sent.query.contains("OR _CAST('true', 'Bool') OR"))
        .collect();
    assert_eq!(every, [true, false, false, false, false, false, true]);
    // each number is above 0 and moves, so none of them is right by chance
    let of = |row: &String| -> Vec<u64> {
        let numbers = row.split(' ').skip(1);
        numbers.map(|n| n.parse().unwrap()).collect()
    };
    let (first, last) = (of(&rows[0]), of(&rows[5]));
    assert!(last.iter().all(|n| *n > 0), "{rows:?}");
    assert!(first.iter().zip(&last).all(|(a, b)| a != b), "{rows:?}");
}

// Property: each distinct target counts once: an event of the same author, one that is not stored, a coordinate of the
// same author, an author; what a request says of another author's event is in no number. A request marks the current
// events by the rules of `bb.event`: by id whatever the times, by coordinate and by a request to vanish from every relay
// only those not later than the request. An event of a restricted kind is a target that is not stored, and has no mark.
// Source of truth: the requests and the numbers by hand; docs/spec/data.md#current-state, docs/spec/api.md#without-a-token.
#[tokio::test]
async fn the_rules_by_hand() {
    let rig = Rig::new().await;
    let (own, other) = (author(1), author(2));
    // `id_index` names an event by 8 bytes.
    let id = |n: u64| format!("{:016x}{n:048x}", 0xe0 << 56 | n);
    let event = |kind: u16, by: &str, at: u64, n: u64| Ev::new(kind, by, at, &id(n), D);
    let article = format!("30023:{own}:a:b");
    let mut events = vec![
        event(1, &own, T, 1),
        event(0, &own, T, 2),
        event(30_023, &own, T, 3).tag(&["d", "a:b"]),
        event(0, &other, T, 4),
        event(10_002, &other, T + 1, 5),
        event(30_078, &own, T, 6).tag(&["d", "app"]),
        event(4, &own, T, 7),
        event(30_078, &other, T, 8).tag(&["d", "app"]),
    ];
    // one that is not stored is named by both authors, and by one of them twice
    let named = [
        (&own, vec![1, 2, 4, 99, 6]),
        (&own, vec![99, 7]),
        (&other, vec![1, 99]),
    ];
    for (n, (by, ids)) in (20..).zip(named) {
        // a mark by id asks nothing of the times
        let request = event(5, by, T - DAY, n);
        events.push(ids.iter().fold(request, |ev, &of| ev.tag(&["e", &id(of)])));
    }
    let relays = format!("10002:{other}:");
    events.extend([
        event(5, &own, T, 30).tag(&["a", &article]),
        event(5, &other, T, 31).tag(&["a", &article]),
        event(5, &other, T, 32)
            .tag(&["a", &relays])
            .tag(&["a", "no coordinate"]),
        event(62, &other, T, 33).tag(&["relay", "ALL_RELAYS"]),
        event(62, &own, T + 9, 34).tag(&["relay", "wss://a.example.com"]),
    ]);
    write(&rig, &events).await;
    rig.run(D).await;
    assert_eq!(log(&rig).await, ["0 2 3 2 2 1 1 1"]);
}

// Property: while `id_index` can lack rows, the day has no row, because a target that is stored would count as one that is
// not; the job says what it waits for, and the next run writes the row. Source of truth: the numbers by hand.
#[tokio::test]
async fn a_day_waits_for_the_index() {
    let rig = Rig::new().await;
    let note = Ev::new(1, &author(1), T, &hex32(1, 1), D);
    let request = Ev::new(5, &author(1), T + 1, &hex32(1, 2), D);
    rig.write(&[note, request.tag(&["e", &hex32(1, 1)])]).await;
    marked_day::mark(rig.db.postgres(), Locator::IdIndex, D, SystemTime::now())
        .await
        .unwrap();
    let report = rig.run_k(D, ONE).await;
    let [failure] = &report.failed[..] else {
        panic!("{:?}", report.failed);
    };
    assert_eq!((failure.table, failure.day), ("deletion_log", D));
    assert!(matches!(failure.error, Error::Waits { .. }), "{failure:?}");
    assert!(log(&rig).await.is_empty());

    rig.ch(LOCATE).await;
    rig.pg("DELETE FROM marked_day").await;
    assert!(day::due(rig.job(), after(D)).await.unwrap());
    let report = day::run(rig.job(), after(D), ONE).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(log(&rig).await, ["0 1 0 0 0 0 0 0"]);
    assert!(!day::due(rig.job(), after(D)).await.unwrap());
}

// Property: the checkpoint of the log, from its first row on, has the version of the relay map that is loaded, as a table
// that is built with it: the `cut` of an answer gives the oldest version of its tables, and 0 is the map before the
// first alias. Source of truth: the version written here; docs/spec/statistics.md#checkpoint.
#[tokio::test]
async fn the_first_row_names_the_relay_map() {
    let rig = Rig::new().await;
    rig.load_map().await;
    rig.pg("DELETE FROM derived WHERE tbl = 'deletion_log'")
        .await;
    write(&rig, &[Ev::new(1, &author(1), T, &hex32(1, 1), D)]).await;
    rig.run(D).await;
    let of = "SELECT tbl, canon FROM derived_state FINAL WHERE tbl IN ('deletion_log', 'kind_day') ORDER BY tbl";
    assert_eq!(rig.read(of).await, ["deletion_log 7", "kind_day 7"]);
}

// Property: a request that was stored at `meta` has no targets, so a row counted meanwhile is lower than the record is
// after a refetch brought its tags and `deletion` was built again. The document never gives the low number: it has none
// until the last day is counted again, after that rebuild, and none for the days before, each time with the word.
// The same after an import with the request is removed: its target leaves the last day too. Source of truth: the request
// written here; docs/spec/config.md#change-level, docs/spec/api.md#res-stats.
#[tokio::test]
async fn a_count_from_before_a_raise_is_not_given() {
    let rig = Rig::new().await;
    let level = async |at: u64, of: &str| {
        rig.ch(&format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES \
             (toDateTime64({at}, 3, 'UTC'), unhex(repeat('00', 32)), 'all', '{{\"5\":\"{of}\",\"default\":\"full\"}}')"
        ))
        .await;
    };
    let note = |n: u64, day: i32| Ev::new(1, &author(1), T, &hex32(1, n), day);
    let request = Ev::new(5, &author(1), T + 1, &hex32(1, 9), D);
    level(T, "meta").await;
    write(&rig, &[note(1, D), request.clone().level("meta")]).await;
    rig.run(D).await;
    write(&rig, &[note(2, D + 1)]).await;
    rig.run(D + 1).await;
    assert_eq!(log(&rig).await, ["0 0 0 0 0 0 0 0", "1 0 0 0 0 0 0 0"]);

    level(T + 1, "full").await;
    rig.write(&[request.tag(&["e", &hex32(1, 1)])]).await;
    rig.pg("INSERT INTO job (name, state, started, ended, checkpoint) \
         VALUES ('refetch:5', 'done', now(), now(), '{\"end\": {\"left\": {}}}')")
        .await;
    let q = query(&rig).await;
    let doc = async |as_of: Option<i32>| -> Value {
        let ask = DeletionsAsk {
            as_of: as_of.map(|day| u16::try_from(day).unwrap()),
            ..DeletionsAsk::default()
        };
        let page = Paging {
            limit: 10,
            after: None,
        };
        let doc = stats::deletions(&q, &ask, page, ANSWER).await;
        serde_json::to_value(doc.unwrap()).unwrap()
    };
    let none = |word: &str| {
        let missing = json!({"targets": word, "marked": word});
        (Value::Null, Value::Null, missing)
    };
    let said = |doc: Value| {
        let of = |field: &str| doc[field].clone();
        (of("targets"), of("marked"), of("missing"))
    };
    assert_eq!(said(doc(None).await), none("not_measured"));
    let raised = rebuild::trigger(rig.job(), after(D + 1), ONE).await;
    assert!(raised.unwrap().unwrap().failed.is_empty());
    assert_eq!(said(doc(Some(D)).await), none("not_kept_per_insert_day"));

    let counts = |doc: &Value| (doc["targets"]["id"].clone(), doc["missing"].clone());
    rig.run(D + 1).await;
    assert_eq!(counts(&doc(None).await), (json!(1), json!({})));
    assert_eq!(said(doc(Some(D)).await), none("not_kept_per_insert_day"));

    write(&rig, &[note(3, D + 2)]).await;
    rig.run(D + 2).await;
    assert_eq!(counts(&doc(None).await), (json!(1), json!({})));
    assert_eq!(counts(&doc(Some(D + 1)).await), (json!(1), json!({})));

    // the request goes with its import, whose removal asks for the rebuild
    rig.ch("ALTER TABLE events DELETE WHERE kind = 5 SETTINGS mutations_sync = 2")
        .await;
    rig.ch("INSERT INTO prune_log VALUES \
            (1, now64(3), 'import', '{\"import\": 1, \"meta\": [], \"unread\": []}', ['events'], 'done', 3, 1, now64(3))")
        .await;
    rig.pg("INSERT INTO job (name, state, args) VALUES ('rebuild:deletion', 'queued', '{}')")
        .await;
    assert_eq!(said(doc(None).await), none("not_yet"));
    let built = rebuild::trigger(rig.job(), after(D + 2), ONE).await;
    assert!(built.unwrap().unwrap().failed.is_empty());
    rig.run(D + 2).await;
    assert_eq!(counts(&doc(None).await), (json!(0), json!({})));
    assert_eq!(
        said(doc(Some(D + 1)).await),
        none("not_kept_per_insert_day")
    );
}

// Property: the count of 200,000 requests fits the least memory that a statement of a job has, 256 MiB, and at a limit at
// which it does not fit its parts give the same numbers. Source of truth: the numbers of the rows written here, and
// `system.query_log`.
#[tokio::test]
async fn the_requests_fit_the_least_memory() {
    let rig = Rig::new().await;
    // half of the ids are stored, each of its author; every tenth is a profile, whose winner it is
    let id =
        "toFixedString(unhex(hex(sipHash128(number))) || unhex(hex(sipHash128(number, 1))), 32)";
    let key =
        "toFixedString(unhex(hex(sipHash128(number, 2))) || unhex(hex(sipHash128(number, 3))), 32)";
    let kind = "if(number % 10 = 0, 0, 1)";
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) \
         SELECT 'e', substring({id}, 1, 32), {key}, '', {T} FROM numbers(200000)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT {kind}, {key}, {T}, {id}, 1, 'full', {D} - 1 FROM numbers(100000)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO current SELECT 0, {key}, '', ({T}, bitNot({id})), 1 FROM numbers(100000) WHERE number % 10 = 0"
    ))
    .await;
    let mut before = 0;
    for (n, bytes, is_cut) in [(0, 256 << 20, false), (1, 60_000_000, true)] {
        write(&rig, &[Ev::new(1, &author(1), T, &hex32(1, n), D)]).await;
        if n == 1 {
            // every request again, as after a restore
            rig.ch("ALTER TABLE deletion UPDATE hit = (0, 0, -1) WHERE true SETTINGS mutations_sync = 1")
                .await;
            rig.ch("TRUNCATE TABLE deletion_log").await;
            rig.pg("DELETE FROM derived WHERE tbl = 'deletion_log'")
                .await;
        }
        let store = limited(&rig, &memory(bytes)).await;
        let mut waits = true;
        while waits {
            let run = Box::pin(day::run(rig.job_on(&store), after(D), ONE));
            let report = run.await.unwrap().unwrap();
            assert!(report.failed.is_empty(), "{bytes} bytes: {report:?}");
            waits = report.waits;
        }
        let all = sent(&rig, "deletion", before + 1).await;
        let now: Vec<&Sent> = all[before..].iter().collect();
        assert!(now.iter().all(|sent| sent.whole_or_cut()), "{now:?}");
        // every request is looked up the first time, so no read of all events asks which of them arrived
        let of_all = now.iter().find(|sent| sent.query.contains("(ins >= 1)"));
        assert!(of_all.is_none(), "{of_all:?}");
        assert_eq!(
            now.iter().any(|sent| sent.code != 0),
            is_cut,
            "{bytes} bytes: {now:?}"
        );
        before = all.len();
        assert_eq!(log(&rig).await, ["0 100000 100000 0 0 10000 0 0"]);
    }
}

// Property: the addresses of one author, each as long as an event, are counted also when all of them together are more than
// the memory of a statement holds: those that a request names, and not those that none names. Source of truth: the numbers
// of the rows written here.
#[tokio::test]
async fn long_addresses_of_one_author_fit() {
    let rig = Rig::new().await;
    let own = hex32(9, 9);
    let address = "concat(toString(number), repeat('d', 480000))";
    rig.ch(&format!(
        "INSERT INTO current SELECT 30023, unhex('{own}'), {address}, \
                ({T}, bitNot(toFixedString(unhex(hex(SHA256(toString(number)))), 32))), 1 \
         FROM numbers(320) SETTINGS max_block_size = 16"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) \
         SELECT 'a', concat('30023:{own}:', {address}), unhex('{own}'), '', {T} \
         FROM numbers(300) SETTINGS max_block_size = 16"
    ))
    .await;
    write(&rig, &[Ev::new(1, &author(1), T, &hex32(1, 1), D)]).await;
    let store = limited(&rig, &memory(128 << 20)).await;
    let mut waits = true;
    while waits {
        let run = Box::pin(day::run(rig.job_on(&store), after(D), ONE));
        let report = run.await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{report:?}");
        waits = report.waits;
    }
    assert_eq!(log(&rig).await, ["0 0 0 300 0 0 300 0"]);
}
