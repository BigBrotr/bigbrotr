//! `bigbrotr relay sync`: the row that it queues, the plan of `--dry-run` against a replay relay, and the windows and
//! relays that it refuses (docs/spec/collect.md#relay-sync).

use std::collections::BTreeSet;
use std::time::SystemTime;

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Class, Event, Kind, RelayId};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{Config, Nip77, Rate, Server};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{RELAYS_AT, hosts, urls};
use super::record::{self, Ev, R};
use super::{bigbrotr, config, env, text};

/// 2023-11-01 00:00 UTC, and the length of that month.
const NOV: u64 = 1_698_796_800;
const MONTH: u64 = 30 * 86_400;

async fn classed(db: &TempDb, relay: u32, class: Class) {
    let at = SystemTime::now();
    let probe = Probe {
        history_filter: None,
        class: Some(class),
        probed_at: Some(at),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
        again_at: None,
    };
    db.store()
        .write_probe(RelayId(relay), at, &probe)
        .await
        .unwrap();
}

/// The document of `relay sync <args> --json`, off the runtime that serves the relay, with the exit code `exit`.
async fn sync(args: &[&str], env: &[(&'static str, String)], exit: i32) -> Value {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let env = env.to_vec();
    let out = tokio::task::spawn_blocking(move || {
        let args = args.iter().map(String::as_str);
        let args: Vec<&str> = ["relay", "sync"]
            .into_iter()
            .chain(args)
            .chain(["--json"])
            .collect();
        bigbrotr(&args, &env, "")
    })
    .await
    .unwrap();
    let said = [&out.stderr, &out.stdout].map(|s| text(s));
    assert_eq!(out.status.code(), Some(exit), "{said:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The rows of each table that a window writes.
async fn written(db: &TempDb) -> [u64; 4] {
    let mut counts = [0; 4];
    let tables = ["sessions", "sightings", "events"];
    for (n, table) in counts.iter_mut().zip(tables) {
        let sql = format!("SELECT count() FROM {table}");
        *n = db.clickhouse().query(&sql).fetch_one().await.unwrap();
    }
    let jobs = db
        .postgres()
        .query_one("SELECT count(*) FROM job", &[])
        .await;
    counts[3] = u64::try_from(jobs.unwrap().get::<_, i64>(0)).unwrap();
    counts
}

/// Where each of the three parts of the plan begins, and the end, in half days of November: the newest one is as long as
/// the other two.
const PARTS: [u64; 4] = [0, 15, 30, 60];

/// The second of the event `n`: eight in each part, one after the other from its first second. 24 is in the first part
/// and 25 in the last one.
fn at(n: u64) -> u64 {
    let (part, i) = match n {
        24 => (0, 8),
        25 => (2, 8),
        n => (n / 8, n % 8),
    };
    let half_days = PARTS[usize::try_from(part).unwrap()];
    NOV + half_days * 43_200 + i * 36_000
}

fn event(n: u64) -> Event {
    signed(&keys()[0], at(n), Kind(1), Vec::new(), format!("event {n}"))
}

fn ev(n: u64) -> Ev {
    let e = event(n);
    Ev {
        id: hex::encode(e.id.0),
        pubkey: hex::encode(e.pubkey.0),
        kind: 1,
        created_at: e.created_at,
        tags: Vec::new(),
        content: e.content,
    }
}

// relay_sync::dry_run_writes_nothing. Property: a relay with 24 events in November compares at most ten at once, so its
// `COUNT` cuts the month into three windows with eight events each, the newest first. Of each the document has the sizes
// of the two sets, what the relay has that was not seen there, with those whose body another relay gave, and what it no
// longer has; the text has the same numbers. No table of the record and no job gains a row, and the relay is asked for no
// event. Source of truth: the sets of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_writes_nothing() {
    // The events that the relay has, those seen there, and those that another relay gave: 24 and 25 went from it.
    const THERE: std::ops::Range<u64> = 0..24;
    const SEEN: [u64; 7] = [0, 1, 7, 8, 20, 24, 25];
    const ELSEWHERE: [u64; 4] = [2, 9, 10, 23];
    let db = record::database().await;
    let config_of = Config {
        corpus: THERE.map(event).collect(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![bigbrotr_replay::Class::Nip77(Nip77 {
            max_sync: 10,
            ..Nip77::default()
        })],
        served_log: None,
    };
    let net = Server::spawn_on(RELAYS_AT, config_of).await.unwrap();
    let url = canonical(&urls(&net)[0]).unwrap().to_string();
    let other = "wss://other.example.net";
    let relays = [R::active(1, &url, 1, "up"), R::active(2, other, 2, "up")];
    record::registry(&db, &relays, 0).await;
    classed(&db, 1, Class::Nip77).await;
    for (relay, of) in [(1, &SEEN[..]), (2, &ELSEWHERE[..])] {
        for n in of {
            record::event(&db, &ev(*n)).await;
            record::sighting(&db, &ev(*n), relay, record::now_ms()).await;
        }
    }
    let mut env = env(&db, &config(&db, "sync", &[&url], None)).await;
    env.push(("BB_TEST_HOSTS", hosts(&urls(&net))));

    let before = written(&db).await;
    let doc = sync(&[&url, "--month", "2023-11", "--dry-run"], &env, 0).await;
    assert_eq!(written(&db).await, before);
    let asked = net.counters(0).reqs.len();
    assert_eq!(asked, 0, "a REQ of a dry run");
    let of = |part: usize| {
        let [t_from, t_to] = [part, part + 1].map(|p| NOV + PARTS[p] * 43_200);
        let within = |of: &mut dyn Iterator<Item = u64>| -> BTreeSet<u64> {
            of.filter(|n| (t_from..t_to).contains(&at(*n))).collect()
        };
        let (there, seen) = (within(&mut THERE.clone()), within(&mut SEEN.into_iter()));
        let need: BTreeSet<u64> = there.difference(&seen).copied().collect();
        let known = need.intersection(&ELSEWHERE.into()).count();
        json!({
            "t_from": t_from,
            "t_to": t_to,
            "count": 8,
            "remote": 8,
            "local": seen.len(),
            "need": need.len(),
            "known": known,
            "to_ask": need.len() - known,
            "have": seen.difference(&there).count(),
        })
    };
    let mut windows = doc["plan"]["windows"].as_array().unwrap().clone();
    for w in &mut windows {
        assert!(w.as_object_mut().unwrap().remove("ms").unwrap().is_u64());
    }
    assert_eq!(windows, [of(2), of(1), of(0)], "{doc}");
    let plan = &doc["plan"];
    let sums = [
        "local", "remote", "need", "known", "to_ask", "have", "requests",
    ];
    assert_eq!(
        sums.map(|k| plan[k].as_u64().unwrap()),
        [7, 24, 19, 4, 15, 2, 1],
        "{doc}"
    );
    assert_eq!(
        (&doc["job"], &doc["changed"]),
        (&Value::Null, &json!(false))
    );

    let args = ["relay", "sync", &url, "--month", "2023-11", "--dry-run"].map(str::to_owned);
    let out = tokio::task::spawn_blocking(move || {
        bigbrotr(&args.each_ref().map(String::as_str), &env, "")
    });
    let out = text(&out.await.unwrap().stdout);
    for said in [
        "has 19 ids that are new here: 15 bodies to ask.",
        "1/3",
        "3/3",
        "4 of them stored already",
        "15 bodies to ask in 1 request",
    ] {
        assert!(out.contains(said), "{said}: {out}");
    }
}

// relay_sync::a_full_hour_gives_no_plan. Property: a relay that compares at most ten ids has 20 in one hour of the window and
// a few in the hours above it. Only the hours above are compared, so there is no plan: exit 1, and the refusal is of the size.
// Source of truth: docs/spec/collect.md#nip77 ("Windows": refused at 1 h) and #relay-sync; the events of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_hour_gives_no_plan() {
    let note = |at: u64| signed(&keys()[0], at, Kind(1), Vec::new(), format!("at {at}"));
    let hour = (0..20).map(|n| NOV + 7_200 + n * 60);
    let above = (0..5).map(|n| NOV + 18 * 3_600 + n * 60);
    let db = record::database().await;
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: hour.chain(above).map(note).collect(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![bigbrotr_replay::Class::Nip77(Nip77 {
                max_sync: 10,
                ..Nip77::default()
            })],
            served_log: None,
        },
    )
    .await
    .unwrap();
    let url = canonical(&urls(&net)[0]).unwrap().to_string();
    record::registry(&db, &[R::active(1, &url, 1, "up")], 0).await;
    classed(&db, 1, Class::Nip77).await;
    let mut env = env(&db, &config(&db, "sync-hour", &[&url], None)).await;
    env.push(("BB_TEST_HOSTS", hosts(&urls(&net))));
    let day = [
        &url,
        "--since",
        "2023-11-01",
        "--until",
        "2023-11-01",
        "--dry-run",
    ];
    let doc = sync(&day, &env, 1).await;
    let title = doc["title"].as_str().unwrap();
    assert!(
        title.contains("does not compare a set of this size"),
        "{doc}"
    );
}

// relay_sync::errors. Property: a relay that the registry does not hold exits 4; a window that does not end in the past,
// a relay that is not active or that serves no history, and a plan on a relay of class `paged`, exit 2; a plan while the
// host of the relay is paused exits 1 with the time. None of them writes a row. A window that can be asked is one row,
// with the id that the document gives, also when it is queued twice. Source of truth: docs/spec/collect.md#relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors() {
    let db = record::database().await;
    let names = ["neg", "paged", "live", "blocked", "paused"];
    let urls = names.map(|n| format!("wss://{n}.example.net"));
    let mut relays: Vec<R> = (1..)
        .zip(&urls)
        .map(|(id, url)| R::active(id, url, id, "up"))
        .collect();
    relays[3].state = "blocked";
    record::registry(&db, &relays, 0).await;
    for (relay, class) in [
        (1, Class::Nip77),
        (2, Class::Paged),
        (3, Class::Live),
        (4, Class::Nip77),
        (5, Class::Nip77),
    ] {
        classed(&db, relay, class).await;
    }
    record::pg(
        &db,
        "UPDATE relay_status SET refused_until = '2100-01-02 03:04:05+00', refused_wait = 3600 WHERE relay = 5",
    )
    .await;
    let env = env(
        &db,
        &config(&db, "sync-errors", &["wss://neg.example.net"], None),
    )
    .await;
    let [neg, paged, live, blocked, paused] = urls.each_ref().map(String::as_str);
    let month = ["--month", "2023-11"];
    for (relay, more, exit, says) in [
        (
            "wss://nobody.example.net",
            &month[..],
            4,
            "no relay with this URL",
        ),
        (
            "wss://nobody.example.net",
            &["--month", "2023-11", "--dry-run"],
            4,
            "no relay with this URL",
        ),
        (neg, &["--month", "2099-01"], 2, "does not end in the past"),
        (
            neg,
            &["--since", "2023-11", "--until", "2099-01-01", "--dry-run"],
            2,
            "does not end in the past",
        ),
        (live, &month, 2, "serves no history"),
        (blocked, &month, 2, "is blocked"),
        (
            paged,
            &["--month", "2023-11", "--dry-run"],
            2,
            "does not serve NIP-77",
        ),
        (
            paused,
            &["--month", "2023-11", "--dry-run"],
            1,
            "paused until 2100-01-02 03:04:05",
        ),
    ] {
        let doc = sync(&[&[relay], more].concat(), &env, exit).await;
        let title = doc["title"].as_str().unwrap();
        assert!(title.contains(says), "{relay} {more:?}: {doc}");
    }
    assert_eq!(written(&db).await[3], 0);

    let first = sync(&[&[paged], &month[..]].concat(), &env, 0).await;
    let again = sync(
        &[paged, "--since", "2023-11-01", "--until", "2023-11-30"],
        &env,
        0,
    )
    .await;
    assert_eq!(
        (&first["changed"], &again["changed"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(first["job"], again["job"]);
    let row = db
        .postgres()
        .query_one("SELECT id, name, state, args::text FROM job", &[])
        .await
        .unwrap();
    assert_eq!(first["job"], row.get::<_, i64>(0));
    let name = format!("sync:2:{NOV}-{}", NOV + MONTH);
    assert_eq!(
        (row.get::<_, String>(1), row.get::<_, String>(2)),
        (name, "queued".into())
    );
    let args: Value = serde_json::from_str(row.get(3)).unwrap();
    assert_eq!(args, json!({"relay": 2, "from": NOV, "to": NOV + MONTH}));
}
