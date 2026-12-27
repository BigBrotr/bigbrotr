//! `bigbrotr refetch` and its job on the real engines (docs/spec/cli.md#refetch, docs/spec/collect.md#refetch), against
//! direct counts of the test. The part of collect is `collect::history::tests::refetch` of the crate `bigbrotr`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{RefetchEnded, RefetchOpen, Refetches};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::{EventId, Kind, KindPolicy, Level, unix_ms};
use bigbrotr_jobs::io::refetch::{self, Action, KindPlan, RefetchCmd, RefetchDoc, Step};
use bigbrotr_jobs::io::{Error, Name};
use bigbrotr_store::ops::prune::Poorer;
use clap::Parser;

use crate::rig::{D, DAY, Ev, Rig, T, hex32};

#[derive(Parser)]
struct Cmd {
    #[command(flatten)]
    cmd: RefetchCmd,
}

/// The first second of the test: the raise is before it.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(T + 5 * DAY)
}

fn parsed(args: &str) -> Result<RefetchCmd, clap::Error> {
    let words = std::iter::once("refetch").chain(args.split(' '));
    Cmd::try_parse_from(words).map(|c| c.cmd)
}

async fn run_with(rig: &Rig, args: &str, policy: &KindPolicy) -> Result<RefetchDoc, Error> {
    let run = refetch::Run {
        job: rig.job(),
        policy,
        now: now(),
    };
    parsed(args).unwrap().run(run).await
}

/// `refetch <args>` with every kind of the file at `full`.
async fn run(rig: &Rig, args: &str) -> Result<RefetchDoc, Error> {
    run_with(rig, args, &KindPolicy::all(Level::Full)).await
}

async fn step(rig: &Rig) -> Step {
    refetch::step(rig.job(), now()).await.unwrap()
}

/// collect starts with `levels`.
async fn starts(rig: &Rig, levels: &str) {
    rig.ch(&format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{levels}', 0)"
    ))
    .await;
}

/// The relays of `Rig::new` in the registry, and `more` ones after them: 1 and 2 are active, 3 is an alias, 4 is the
/// pseudo relay of an import.
async fn registry(rig: &Rig, more: i32) {
    rig.pg(&format!(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         SELECT 'wss://r' || n, 1, CASE n WHEN 4 THEN 'import' ELSE 'clearnet' END, \
                CASE n WHEN 3 THEN 'alias' ELSE 'active' END, now(), now(), 'operator' \
         FROM generate_series(1, {}) AS n ORDER BY n",
        4 + more
    ))
    .await;
}

/// `Rig::new` with collect at `full` and the relays of `registry`.
async fn raised() -> Rig {
    let rig = Rig::new().await;
    registry(&rig, 0).await;
    starts(&rig, r#"{"default":"full"}"#).await;
    rig
}

/// The rows of `sql` in PostgreSQL, one text column.
async fn pg(rig: &Rig, sql: &str) -> Vec<String> {
    let rows = rig.db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

const JOBS: &str = "SELECT name || ' ' || state || ' ' || args::text FROM job ORDER BY id";
/// The rows of the jobs, each its id and its relays in the order to ask them.
const ROWS: &str =
    "SELECT encode(id, 'hex') || ' ' || array_to_string(relays, ',') FROM refetch ORDER BY 1";

fn event(n: u64, kind: u16, at: u64) -> Ev {
    Ev::new(kind, &hex32(1, n % 3), at, &hex32(2, n), D).level("lean")
}

/// Eleven events of kind 30023 of two months and one of kind 30078.
async fn record(rig: &Rig) {
    let long = |n: u64| event(n, 30_023, T + n);
    let old = T - 20 * DAY;
    let mut no_active = long(5).unseen();
    no_active = no_active.seen(3, "live", T, D).seen(4, "import", T, D);
    let lowered = long(7);
    rig.write(&[
        long(0),
        long(1).seen(2, "neg", T + 9, D).seen(4, "import", T, D),
        long(2).level("meta"),
        long(3).level("full"),
        long(4).unseen(),
        no_active,
        event(6, 30_023, old),
        lowered.clone(),
        long(8),
        event(9, 30_023, old + 1).seen(3, "live", T, D),
        event(10, 30_078, T),
        event(11, 1, T),
    ])
    .await;
    // Another copy of the row of 0, as an epoch that is sent twice leaves it, and the full row of 8.
    rig.write(&[long(0), long(8).level("full")]).await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins, lowered) \
         SELECT kind, pubkey, created_at, id, content_len, 'meta', ins, 1 FROM events WHERE id = unhex('{}')",
        lowered.id
    ))
    .await;
}

// Property: a dry run prints one line for each kind, with the events of the kind that are stored below the level and
// that no mark lowered, and those of them that no active relay holds, and writes nothing. A copy of a row counts once,
// and an event with a full row does not. A range names the kinds with an event only, in its order; a kind named alone
// is there with none. `--since` leaves the older events out. The word `--kind` is refused with the exit code 2. Source
// of truth: a direct count of the test on `events` and `sightings`, and the rows that it wrote.
#[tokio::test]
async fn dry_run_writes_nothing() {
    let rig = raised().await;
    record(&rig).await;
    let direct = async |kind: u16, since: u64| -> (u64, u64) {
        let sql = |held: &str| {
            format!(
                "SELECT count(DISTINCT id) FROM events WHERE kind = {kind} AND created_at >= {since} {held} \
                 AND id NOT IN (SELECT id FROM events WHERE level = 'full' OR lowered = 1)"
            )
        };
        let held = "AND id IN (SELECT id FROM sightings WHERE relay IN (1, 2))";
        let all: u64 = rig.read(&sql("")).await[0].parse().unwrap();
        let held: u64 = rig.read(&sql(held)).await[0].parse().unwrap();
        (all, all - held)
    };
    // The content of each event here is one byte.
    let plan = |kind: u16, from: &[&str], (events, no_holder): (u64, u64)| KindPlan {
        kind,
        level: "full".to_owned(),
        from: Some(from.iter().map(|l| (*l).to_owned()).collect()),
        events: Some(events),
        no_holder: Some(no_holder),
        content_bytes: Some(events - no_holder),
    };
    let (long, app) = (direct(30_023, 0).await, direct(30_078, 0).await);
    assert_eq!((long, app), ((7, 2), (1, 0)));

    let doc = run(&rig, "--kinds 30078,30023 --dry-run").await.unwrap();
    assert_eq!((doc.action, doc.since), (Action::Planned, Some(0)));
    let both = ["lean", "meta"];
    assert_eq!(
        doc.kinds,
        [plan(30_078, &["lean"], app), plan(30_023, &both, long)]
    );
    let json = serde_json::to_value(&doc).unwrap();
    assert_eq!(json["format"], "bigbrotr.refetch/1");
    assert_eq!(
        json["kinds"][1],
        serde_json::json!({"kind": 30023, "level": "full", "from": both, "events": 7, "no_holder": 2,
                           "content_bytes": 5})
    );

    let doc = run(&rig, "--kinds 30000-30100,7 --since 2026-12 --dry-run")
        .await
        .unwrap();
    let since = direct(30_023, T - 8 * DAY).await;
    assert_eq!(since, (5, 2));
    assert_eq!(
        doc.kinds,
        [
            plan(30_023, &both, since),
            plan(30_078, &["lean"], app),
            plan(7, &[], (0, 0))
        ]
    );
    for rows in ["SELECT name FROM job", ROWS] {
        assert_eq!(pg(&rig, rows).await, Vec::<String>::new());
    }

    for wrong in [
        "--kind 30023",
        "--kinds 5-3",
        "--kinds x",
        "--dry-run",
        "--kinds 1 --cancel --dry-run",
    ] {
        let e = parsed(wrong)
            .err()
            .unwrap_or_else(|| panic!("{wrong} is taken"));
        assert_eq!(e.exit_code(), 2, "{wrong}");
    }
}

// Property: with `content_max` a refetch asks for each event that is stored below what the file stores of it, and for
// none that the limit left without its content: at `lean` those up to the limit, at `meta` a larger one too, whose tags
// can come back. Without the limit it asks for all. Collect has to run with the same limit. Source of truth: the rows
// written here, and docs/spec/config.md#content-max.
#[tokio::test]
async fn a_limited_content_is_not_asked() {
    let rig = raised().await;
    let app = |n: u64, bytes: u32| event(n, 30_078, T + n).content(bytes);
    rig.write(&[
        app(0, 1_023),
        app(1, 1_024),
        app(2, 1_025),
        app(3, 1_025).level("meta"),
        event(4, 1, T).level("full"),
    ])
    .await;
    let policy = KindPolicy::all(Level::Full);
    let limited = policy.clone().with_content_max(Some(1_024));
    let events = async |policy: &KindPolicy| {
        let doc = run_with(&rig, "--kinds 30078 --dry-run", policy)
            .await
            .unwrap();
        doc.kinds[0].events
    };
    assert_eq!(events(&policy).await, Some(4));
    assert_eq!(events(&limited).await, Some(3));

    let e = run_with(&rig, "--kinds 30078", &limited).await.unwrap_err();
    assert!(
        e.to_string().contains("up to 1,024 bytes of content"),
        "{e}"
    );
    starts(&rig, r#"{"content_max":1024,"default":"full"}"#).await;
    run_with(&rig, "--kinds 30078", &limited).await.unwrap();
    step(&rig).await;
    let ids = [0, 1, 3].map(|n| format!("{} 1", hex32(2, n)));
    assert_eq!(pg(&rig, ROWS).await, ids);
}

// Property: a command that cannot do what it says starts nothing, says why with the exit code 2, and writes no row: a
// kind that the file skips, a kind that collect runs at another level or that no collect ever ran with, a kind with a
// refetch that waits, and a time that is none. A range passes over the kinds that the file skips; a kind typed twice
// runs once. Source of truth: the job rows, and the levels that this test gives the file and collect.
#[tokio::test]
async fn refusals_start_nothing() {
    let rig = Rig::new().await;
    registry(&rig, 0).await;
    record(&rig).await;
    let refused = async |args: &str, policy: &KindPolicy, says: &str| {
        let e = run_with(&rig, args, policy).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let problem = serde_json::to_value(e.problem(Name::Refetch)).unwrap();
        assert_eq!(problem["type"], "/docs/problems#refetch-refused");
        let detail = problem["detail"].as_str().unwrap();
        assert!(detail.contains(says), "{detail}");
    };
    let full = KindPolicy::all(Level::Full);
    refused(
        "--kinds 30023",
        &full,
        "collect does not run with kind 30023 at full",
    )
    .await;
    starts(&rig, r#"{"30023":"lean","default":"full"}"#).await;
    refused(
        "--kinds 30078,30023",
        &full,
        "collect does not run with kind 30023 at full",
    )
    .await;
    let skip =
        KindPolicy::new(&[(Selector::Kind(Kind(30_023)), Level::Skip)], Level::Full).unwrap();
    refused("--kinds 30023", &skip, "its level is skip").await;
    refused("--kinds 30078 --since yesterday", &full, "yesterday").await;
    assert_eq!(pg(&rig, JOBS).await, Vec::<String>::new());

    let doc = run_with(&rig, "--kinds 30000-30100,30078", &skip)
        .await
        .unwrap();
    assert_eq!(
        doc.kinds.iter().map(|k| k.kind).collect::<Vec<_>>(),
        [30_078]
    );
    let one = [r#"refetch:30078 queued {"level": "full", "since": 0}"#];
    assert_eq!(pg(&rig, JOBS).await, one);
    refused(
        "--kinds 5,30078",
        &full,
        "a refetch of kind 30078 waits or runs",
    )
    .await;
    assert_eq!(pg(&rig, JOBS).await, one);
}

// Property: the job of a kind writes one row for each event, with the active relays that hold it, at most eight, the
// one that saw it last first; it reads the kind page by page over all its months, each event once, and writes no
// page while its rows are above the room, 16,000; a second maintain that starts in the middle goes on from the last page. It
// ends when no row is left, and the next kind starts after it, in the order typed. Its `job` row then says what is left
// below the level. The kind has 34,000 events of two months with one author and one time each, so the pages cut among
// equal keys; ten relays hold each. Source of truth: the events and sightings of this test, by its SQL.
#[tokio::test]
async fn pages_go_out_in_the_room_of_the_job() {
    let rig = Rig::new().await;
    registry(&rig, 8).await;
    starts(&rig, r#"{"default":"full"}"#).await;
    rig.write(&[event(0, 1, T)]).await;
    let old = T - 20 * DAY;
    let at = format!("if(number % 2 = 0, {T}, {old})");
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 30023, unhex('{}'), {at}, unhex(leftPad(hex(number), 64, '0')), 1, 'lean', {D} FROM numbers(34000)",
        hex32(1, 0)
    ))
    .await;
    // Relay 5 saw each event last and relay 12 first; 3 and 4 are not asked.
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT {at}, unhex(leftPad(hex(number), 64, '0')), r, 'req', 0, toDateTime64({T} + 100 - r, 3, 'UTC'), {D}, 30023 \
         FROM numbers(34000) ARRAY JOIN [3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 1, 2] AS r"
    ))
    .await;
    let standing = async || refetch::standing(rig.db.store()).await.unwrap();
    assert_eq!(standing().await, None);
    let doc = run(&rig, "--kinds 30023,1").await.unwrap();
    let open = |kind, events, done| RefetchOpen {
        kind,
        started_ms: (events > 0).then(|| unix_ms(now())),
        events: Some(events).filter(|n| *n > 0),
        done,
        no_holder: 0,
    };
    let waits = Refetches {
        open: Some(open(30_023, 0, 0)),
        behind: vec![1],
        ended: None,
    };
    assert_eq!(standing().await.as_ref(), Some(&waits));
    assert_eq!(
        doc.kinds.iter().map(|k| k.kind).collect::<Vec<_>>(),
        [30_023, 1]
    );
    assert_eq!(doc.kinds[0].no_holder, Some(0));

    let mut asked = BTreeMap::new();
    let mut steps = 0;
    let end = loop {
        steps += 1;
        assert!(steps < 20, "the job does not end");
        match step(&rig).await {
            Step::Runs(kind) => assert_eq!(kind, Kind(30_023)),
            Step::Ended {
                kind,
                events,
                no_holder,
                end,
            } => {
                break (kind, events, no_holder, end);
            }
            Step::Idle => panic!("the job is gone"),
        }
        // An event is done once its row is gone, not when its page is written.
        let done = |steps: u64| Refetches {
            open: Some(open(30_023, 34_000, 17_000 * steps)),
            ..waits.clone()
        };
        assert_eq!(standing().await, Some(done(steps - 1)));
        let rows = pg(&rig, ROWS).await;
        // The month whole: 16,000 rows are the room, and the page that goes over it goes whole.
        assert_eq!(rows.len(), 17_000);
        // collect brought every body.
        for row in rows {
            let (id, relays) = row.split_once(' ').unwrap();
            assert!(
                asked.insert(id.to_owned(), relays.to_owned()).is_none(),
                "{id} twice"
            );
        }
        rig.pg("DELETE FROM refetch").await;
        assert_eq!(standing().await, Some(done(steps)));
        if steps == 1 {
            // Those of the first month, richer.
            let (id, _) = asked.first_key_value().unwrap();
            rig.ch(&format!(
                "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
                 SELECT kind, pubkey, created_at, id, content_len, 'full', ins FROM events \
                 WHERE kind = 30023 AND created_at IN (SELECT created_at FROM events WHERE id = unhex('{id}'))"
            ))
            .await;
        }
    };
    let last_eight = "1,2,5,6,7,8,9,10";
    assert_eq!(
        asked.values().collect::<BTreeSet<_>>(),
        BTreeSet::from([&last_eight.to_owned()])
    );
    let ids: BTreeSet<String> = (0..34_000).map(|n| format!("{n:064x}")).collect();
    assert_eq!(asked.into_keys().collect::<BTreeSet<_>>(), ids);
    let (kind, events, no_holder, end) = end;
    assert_eq!((kind, events, no_holder), (30_023, 34_000, 0));
    assert_eq!((end.raised, end.not_served), (17_000, 17_000));
    assert_eq!(end.left, BTreeMap::from([("lean".to_owned(), 17_000)]));

    let sign = "SELECT name || ' ' || state || ' ' || coalesce((checkpoint->'end'->'left')::text, '') FROM job ORDER BY id";
    assert_eq!(
        pg(&rig, sign).await,
        [r#"refetch:30023 done {"lean": 17000}"#, "refetch:1 queued "]
    );
    let ended = |kind, events, raised| RefetchEnded {
        kind,
        ended_ms: unix_ms(now()),
        events,
        raised,
        not_served: events - raised,
        no_holder: 0,
    };
    let next = Refetches {
        open: Some(open(1, 0, 0)),
        behind: Vec::new(),
        ended: Some(ended(30_023, 34_000, 17_000)),
    };
    assert_eq!(standing().await, Some(next));
    assert_eq!(step(&rig).await, Step::Runs(Kind(1)));
    assert_eq!(pg(&rig, ROWS).await, [format!("{} 1", hex32(2, 0))]);
    // It served nothing: collect deletes the row once it asked for its id three times.
    rig.pg("DELETE FROM refetch").await;
    assert!(matches!(step(&rig).await, Step::Ended { kind: 1, .. }));
    assert_eq!(step(&rig).await, Step::Idle);
    let last = Refetches {
        open: None,
        behind: Vec::new(),
        ended: Some(ended(1, 1, 0)),
    };
    assert_eq!(standing().await, Some(last));
}

// Property: an event that a mark lowered to `meta` is not what a refetch left, so the kind has its tags again: no refetch
// brings that event back. Source of truth: the rows written here, docs/spec/collect.md#refetch.
#[tokio::test]
async fn a_lowered_event_is_not_left() {
    let rig = raised().await;
    let lowered = event(1, 30_023, T + 1);
    rig.write(&[event(0, 30_023, T).unseen(), lowered.clone()])
        .await;
    let id = hex::decode(lowered.id).unwrap().try_into().unwrap();
    rig.db.lower_to(&[EventId(id)], Poorer::Meta).await;
    run(&rig, "--kinds 30023").await.unwrap();
    let end = loop {
        match step(&rig).await {
            Step::Runs(_) => {}
            Step::Ended { events, end, .. } => break (events, end.left),
            Step::Idle => panic!("the job is gone"),
        }
    };
    assert_eq!(end, (1, BTreeMap::from([("lean".to_owned(), 1)])));
}

// Property: a cancel ends the jobs of the kinds of its list, or all, the waiting ones too, and deletes their rows and
// no other: the row of another job stays, as does a refetch that is not in the list. With none open it says so. Race: a
// cancel beside the step that writes a page leaves no row, whichever is first. Source of truth: `job` and `refetch`.
#[tokio::test]
async fn cancel_leaves_no_row() {
    let rig = raised().await;
    record(&rig).await;
    rig.pg(&format!(
        "INSERT INTO refetch (job, id, relays) VALUES (0, decode('{}', 'hex'), ARRAY[1])",
        hex32(9, 9)
    ))
    .await;
    let other = [format!("{} 1", hex32(9, 9))];
    let states = "SELECT name || ' ' || state FROM job ORDER BY id";
    run(&rig, "--kinds 30023,30078").await.unwrap();
    assert_eq!(step(&rig).await, Step::Runs(Kind(30_023)));
    assert!(pg(&rig, ROWS).await.len() > 1);
    let doc = run(&rig, "--cancel --kinds 30023").await.unwrap();
    assert_eq!(doc.action, Action::Cancelled);
    assert_eq!(
        doc.kinds.iter().map(|k| k.kind).collect::<Vec<_>>(),
        [30_023]
    );
    assert_eq!(pg(&rig, ROWS).await, other);
    assert_eq!(
        pg(&rig, states).await,
        ["refetch:30023 failed", "refetch:30078 queued"]
    );
    let doc = run(&rig, "--cancel").await.unwrap();
    assert_eq!(
        doc.kinds.iter().map(|k| k.kind).collect::<Vec<_>>(),
        [30_078]
    );
    let doc = run(&rig, "--cancel").await.unwrap();
    assert_eq!((doc.action, doc.kinds.len()), (Action::Cancelled, 0));
    assert_eq!(step(&rig).await, Step::Idle);

    for _ in 0..5 {
        run(&rig, "--kinds 30023").await.unwrap();
        let (_, doc) = tokio::join!(step(&rig), run(&rig, "--cancel"));
        assert_eq!(doc.unwrap().kinds.len(), 1);
        assert_eq!(step(&rig).await, Step::Idle);
        assert_eq!(pg(&rig, ROWS).await, other);
    }
}

// Property: a kind whose events have no relay to ask is read in steps of 50 pages of 2,000 events, so another light job
// of maintain can start between two; no event is counted twice and the job ends with no row written. Source of truth:
// the 101,000 events of this test, by its SQL, and none in `sightings`.
#[tokio::test]
async fn events_with_no_holder_are_read_in_steps() {
    let rig = raised().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 30023, unhex('{}'), {T}, unhex(leftPad(hex(number), 64, '0')), 1, 'lean', {D} FROM numbers(101000)",
        hex32(1, 0)
    ))
    .await;
    run(&rig, "--kinds 30023").await.unwrap();
    assert_eq!(step(&rig).await, Step::Runs(Kind(30_023)));
    let read = "SELECT checkpoint->>'no_holder' FROM job";
    assert_eq!(pg(&rig, read).await, ["100000"]);
    let Step::Ended {
        events,
        no_holder,
        end,
        ..
    } = step(&rig).await
    else {
        panic!("the job goes on");
    };
    assert_eq!((events, no_holder), (101_000, 101_000));
    assert_eq!((end.raised, end.not_served), (0, 0));
    assert_eq!(pg(&rig, ROWS).await, Vec::<String>::new());
}
