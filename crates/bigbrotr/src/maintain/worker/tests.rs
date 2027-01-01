#![allow(clippy::unwrap_used, clippy::panic)]

use std::num::NonZeroU16;
use std::path::Path;
use std::pin::pin;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, Method, verify};
use bigbrotr_replay::fixtures::{received, synthetic_at};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{Block, Checkpoint, PresenceChange};
use serde_json::Value;

use super::*;
use crate::maintain::tick::tests::{admin, checked};
use crate::status::tests::{NOW, at};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
/// The default quiet hour of the UTC day of `NOW`, 03:00 UTC.
const NIGHT: i64 = NOW / DAY_MS * DAY_MS + 3 * HOUR;
/// 2025-01-01, 00:00 UTC.
const JANUARY: u64 = 1_735_689_600;

pub(in crate::maintain) fn work(db: &TempDb, store: Store, list: &'static [Act], min: u64) -> Work {
    let config = Checked {
        disk_free_min: DiskFreeMin::Bytes(min),
        ..checked()
    };
    let settings = Settings {
        keep: Keep::ALL,
        target: None,
        arrivals: 35,
        quiet_hour: QuietHour::default(),
        rank: None,
        search: None,
    };
    Work::new(list, store, db.postgres_url(), config, settings)
}

async fn worker(db: &TempDb, list: &'static [Act], min: u64) -> Arc<Worker> {
    let store = admin(db).await;
    work(db, store, list, min).worker
}

/// `n` events of two months, each with its copy and each month in one block, which an import writes at `at_ms`.
async fn import(db: &TempDb, n: usize, at_ms: i64) {
    let url = canonical("wss://relay.example.org").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let first = Checkpoint::new();
    let writer = db.store().import(NonZeroU16::MIN, &first).await.unwrap();
    let mut writer = writer.with_clock(Arc::new(Manual::new(at_ms)));
    for month in [JANUARY, JANUARY + 31 * 86_400] {
        let mut block = Block::default();
        for event in synthetic_at(n, month) {
            let copy = received(event.to_json()).unwrap();
            let event = verify::admit(&copy, &Rule::all(), 512 << 10, |_| None).unwrap();
            block.push_body(&event);
            let e = event.event();
            let change = PresenceChange {
                created_at: e.created_at,
                id: e.id,
                kind: e.kind,
                pubkey: Some(e.pubkey),
                seq: 0,
                method: Method::Import,
                noticed_ms: at_ms,
            };
            block.push_change(change, relay, Access::Anon);
        }
        writer
            .block(block, |_| Checkpoint::new(), |_| ())
            .await
            .unwrap();
    }
    writer.finish().await.unwrap();
}

/// The acts of the passes from `now_ms` on, one a second, until one finds nothing to do; each once for its steps in a row.
async fn night_of(
    worker: &Worker,
    session: &Session,
    list: &[Act],
    now_ms: i64,
) -> Vec<&'static str> {
    let mut acts = Vec::new();
    for second in 0.. {
        let now = || at(now_ms + second * 1_000);
        match worker.pass(session, list, now).await.unwrap() {
            Some(act) => acts.push(act.name()),
            None => break,
        }
    }
    acts.dedup();
    acts
}

async fn row(session: &Session, act: Act) -> Value {
    session
        .position(&act.row())
        .await
        .unwrap()
        .unwrap_or_default()
}

// Property: a night brings everything up to date, each line in its place, and is over: nothing is due after it until the
// next one, a restart finds that too but for the rule of what is kept, which can have changed while nothing ran, and the
// next one counts the day that came meanwhile. Source of truth: the questions
// of the jobs themselves (`due`), which read the record.
#[tokio::test]
async fn a_night_brings_all_up_to_date_once() {
    let db = TempDb::new().await;
    import(&db, 40, NIGHT - 4 * HOUR).await;
    let worker = worker(&db, &LIST, 1).await;
    let session = worker.begins(&LIST).await.unwrap().unwrap();
    let acts = night_of(&worker, &session, &LIST, NIGHT).await;
    let of_night = |acts: &[&'static str]| -> Vec<&'static str> {
        let names = [Act::RelayMap, Act::Keep, Act::Free, Act::Join].map(Act::name);
        let acts = acts.iter().copied();
        acts.filter(|name| names.contains(name)).collect()
    };
    assert_eq!(of_night(&acts), ["relay_map", "keep", "free", "join"]);
    let is_due = async |now_ms: i64| {
        let (job, now) = (worker.job(Full::Ends), at(now_ms));
        [
            day::due(job, now).await.unwrap(),
            counts::due(job, now).await.unwrap(),
            tables::due(job, now).await.unwrap(),
        ]
    };
    assert!(acts.contains(&"counts"), "{acts:?}");
    assert_eq!(is_due(NIGHT + MINUTE).await, [false; 3], "{acts:?}");

    // the same night, and a new process in it
    let none = Vec::<&str>::new();
    let later = NIGHT + 2 * HOUR;
    assert_eq!(night_of(&worker, &session, &LIST, later).await, none);
    drop(session);
    let session = within_a_moment(async || worker.begins(&LIST).await.unwrap()).await;
    assert_eq!(night_of(&worker, &session, &LIST, later).await, ["keep"]);

    import(&db, 50, NIGHT + 5 * HOUR).await;
    let next = NIGHT + DAY_MS;
    assert!(is_due(next).await.contains(&true));
    let acts = night_of(&worker, &session, &LIST, next).await;
    assert_eq!(of_night(&acts), ["relay_map", "keep", "free", "join"]);
    assert!(acts.contains(&"days"), "{acts:?}");
    assert_eq!(is_due(next + MINUTE).await, [false; 3]);
}

/// The days of the tray that are over, and how many copies each day and month has at the target.
async fn saved(db: &TempDb, target: &Path) -> (Vec<Date>, BTreeMap<String, usize>) {
    let installation = std::fs::read_dir(target).into_iter().flatten().next();
    let root = installation.map(|of| of.unwrap().path());
    let mut copies = BTreeMap::new();
    for of in ["days", "months"] {
        let all = root
            .iter()
            .flat_map(|root| std::fs::read_dir(root.join(of)));
        for what in all.flatten() {
            let what = what.unwrap();
            let name = format!("{of}/{}", what.file_name().display());
            copies.insert(name, std::fs::read_dir(what.path()).unwrap().count());
        }
    }
    (door::days(db.store()).await.unwrap(), copies)
}

// Property: a day that is over leaves the tray once the target has it and not before, and a month is not saved again for the
// rows that a day brought. Source of truth: the files at the target.
#[tokio::test]
async fn a_day_leaves_the_tray_when_it_is_saved() {
    static SAVES: [Act; 2] = [Act::SaveDays, Act::SaveMonths];
    let db = TempDb::new().await;
    let midnight = clock::now_ms() / DAY_MS * DAY_MS;
    let root = std::env::temp_dir().join(format!("bigbrotr-worker-{}", db.name()));
    let config = work(&db, admin(&db).await, &SAVES, 1);
    let mut worker = Arc::into_inner(config.worker).unwrap();
    worker.target = Some(Target::folder(root.clone()));
    let session = worker.begins(&SAVES).await.unwrap().unwrap();
    // The engine says of a row of the tray on which day it came, and it has no clock but its own.
    let brings = async |n: usize, day: Date| {
        import(&db, n, day.start_ms() + HOUR).await;
        for table in ["tray_events", "tray_copy_changes"] {
            let (now, then) = (midnight / DAY_MS, day.days());
            for sql in [
                format!(
                    "INSERT INTO {table} SELECT * REPLACE (toUInt16({then}) AS written) FROM {table} WHERE _partition_id = '{now}'"
                ),
                format!("ALTER TABLE {table} DROP PARTITION {now}"),
            ] {
                db.clickhouse().query(&sql).execute().await.unwrap();
            }
        }
    };
    let days = [2, 1].map(|ago| today(at(midnight)).days_ago(ago));
    let target_is_wrong = async |is_wrong: bool| {
        let sql = "UPDATE installation SET saved_at = CASE WHEN $1 THEN now() END";
        db.postgres().execute(sql, &[&is_wrong]).await.unwrap();
    };

    brings(20, days[0]).await;
    target_is_wrong(true).await;
    night_of(&worker, &session, &SAVES, midnight - DAY_MS + 3 * HOUR).await;
    assert_eq!(saved(&db, &root).await, (vec![days[0]], BTreeMap::new()));

    target_is_wrong(false).await;
    night_of(&worker, &session, &SAVES, midnight - DAY_MS + 5 * HOUR).await;
    let (stay, first) = saved(&db, &root).await;
    let day = |n: usize| format!("days/{}", days[n]);
    assert!(
        stay.is_empty() && first.contains_key(&day(0)),
        "{stay:?} {first:?}"
    );
    for month in ["events-202501", "events-202502", "copy_changes-202501"] {
        assert_eq!(first[&format!("months/{month}")], 1, "{first:?}");
    }

    brings(30, days[1]).await;
    night_of(&worker, &session, &SAVES, midnight + 3 * HOUR).await;
    let (stay, second) = saved(&db, &root).await;
    let mut all = first;
    all.insert(day(1), 1);
    assert_eq!((stay, second), (Vec::new(), all));
    std::fs::remove_dir_all(root).unwrap();
}

// Property: while no day is closed the first events are found within a minute, and the count of the open day comes again when it
// has rested. Source of truth: the rule, with times written by hand.
#[tokio::test]
async fn the_open_day_is_counted_again_and_again() {
    static COUNTS: [Act; 1] = [Act::Counts];
    let db = TempDb::without_fsync().await;
    let worker = worker(&db, &COUNTS, 1).await;
    let session = worker.begins(&COUNTS).await.unwrap().unwrap();
    let step = async |ms: i64| {
        let pass = worker.pass(&session, &COUNTS, || at(ms)).await;
        pass.unwrap().is_some()
    };
    assert!(!step(NOW).await, "no event");
    let (day, second) = (NOW / DAY_MS, NOW / 1_000);
    let copy = format!(
        "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
         VALUES ({second}, repeat('a', 32), 1, 'live', ({day}, {second}, ''), 1)"
    );
    let ch = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    ch(&copy).await;
    let first = NOW + MINUTE + 1_000;
    assert!(step(first).await);
    // it took 90 s by the clock of the test
    ch("ALTER TABLE counted UPDATE ended = until + 90 WHERE true SETTINGS mutations_sync = 2")
        .await;
    let rested = first + 990_000;
    assert!(!step(first + 90_000).await);
    assert!(!step(rested - 1_000).await);
    assert!(step(rested + MINUTE).await);
}

// Property: a step that the program dies in is counted, its work waits since the first of them, and the next start does it
// again; its end takes the count away. Source of truth: the `job` row, and the kills of this test.
#[tokio::test]
async fn a_kill_loses_a_step_and_no_night() {
    static MAP: [Act; 1] = [Act::RelayMap];
    let db = TempDb::new().await;
    let work = work(&db, admin(&db).await, &MAP, 1);
    let begun = &work.worker;
    // another session holds the table that the step reads: it cannot end
    let held = db.postgres_beside().await;
    let lock = "BEGIN; LOCK TABLE relay_url IN ACCESS EXCLUSIVE MODE";
    held.batch_execute(lock).await.unwrap();
    for kills in 1..=2 {
        let session = within_a_moment(async || begun.begins(&MAP).await.unwrap()).await;
        let mut step = pin!(begun.pass(&session, &MAP, || at(NIGHT)));
        tokio::select! {
            ended = &mut step => panic!("the step ended: {ended:?}"),
            () = until(async || row(&other(begun).await, Act::RelayMap).await["starts"] == kills) => {}
        }
    }
    held.batch_execute("COMMIT").await.unwrap();
    let session = within_a_moment(async || begun.begins(&MAP).await.unwrap()).await;
    let [late] = work.late(NIGHT + 26 * HOUR)[..] else {
        panic!("one line");
    };
    assert_eq!((late.act, late.kills), (Act::RelayMap, 2));
    assert!((25 * HOUR..=26 * HOUR).contains(&late.ms), "{late:?}");
    assert_eq!(night_of(begun, &session, &MAP, NIGHT).await, ["relay_map"]);
    assert!(row(&session, Act::RelayMap).await["starts"].is_null());
    assert_eq!(work.late(NIGHT + HOUR)[0].kills, 0);
}

/// A session beside that of the worker.
async fn other(worker: &Worker) -> Session {
    worker.session().await.unwrap()
}

async fn until(is_so: impl AsyncFn() -> bool) {
    while !is_so().await {
        tokio::task::yield_now().await;
    }
}

/// What `of` gives, asked until it is there: PostgreSQL frees the locks of a session some moments after its end.
async fn within_a_moment<T>(of: impl AsyncFn() -> Option<T>) -> T {
    loop {
        if let Some(there) = of().await {
            return there;
        }
        tokio::task::yield_now().await;
    }
}

// Property: a line that fails holds back none below it. It is tried again an hour later and not before, and says since when
// it fails; once it ends well nothing is left of that. Source of truth: a table that is away, and the `job` row.
#[tokio::test]
async fn a_line_that_fails_stops_no_other() {
    static TWO: [Act; 2] = [Act::RelayMap, Act::Free];
    let db = TempDb::new().await;
    let pg = db.postgres();
    let away = "ALTER TABLE relay_url RENAME TO relay_url_away";
    pg.batch_execute(away).await.unwrap();
    let worker = worker(&db, &TWO, 1).await;
    let session = worker.begins(&TWO).await.unwrap().unwrap();
    let acts = night_of(&worker, &session, &TWO, NIGHT).await;
    assert_eq!(acts, ["relay_map", "free"]);
    let failed = row(&session, Act::RelayMap).await["failed"].clone();
    assert!(!failed["why"].as_str().unwrap().is_empty());
    let soon = NIGHT + 50 * MINUTE;
    assert!(night_of(&worker, &session, &TWO, soon).await.is_empty());
    let hour = NIGHT + HOUR + MINUTE;
    assert_eq!(night_of(&worker, &session, &TWO, hour).await, ["relay_map"]);
    let again = row(&session, Act::RelayMap).await["failed"].clone();
    assert_eq!(again["since_ms"], failed["since_ms"]);
    let back = "ALTER TABLE relay_url_away RENAME TO relay_url";
    pg.batch_execute(back).await.unwrap();
    assert_eq!(
        night_of(&worker, &session, &TWO, hour + HOUR + MINUTE).await,
        ["relay_map"]
    );
    assert!(row(&session, Act::RelayMap).await["failed"].is_null());
}

// Property: on a full disk what frees it goes on, what writes waits and says for how much room, and with room again it goes
// within a minute. Source of truth: the free disk that the configuration asks for, more than any disk has.
#[tokio::test]
async fn on_a_full_disk_only_what_frees_it_runs() {
    static SOME: [Act; 4] = [Act::Days, Act::Keep, Act::Free, Act::Join];
    let db = TempDb::new().await;
    import(&db, 20, NIGHT - 4 * HOUR).await;
    let full = work(&db, admin(&db).await, &SOME, 1 << 60);
    let session = full.worker.begins(&SOME).await.unwrap().unwrap();
    let acts = night_of(&full.worker, &session, &SOME, NIGHT).await;
    assert_eq!(acts, ["keep", "free"]);
    let told = full.told(NIGHT);
    let join = told.lines.iter().find(|line| line.name == "join").unwrap();
    assert!(
        matches!(join.waits, Some(Waits::Room(missing)) if missing > 1 << 59),
        "{told:?}"
    );
    assert_eq!(join.due_ms, Some(NIGHT));
    drop(session);
    let free = worker(&db, &SOME, 1).await;
    let session = within_a_moment(async || free.begins(&SOME).await.unwrap()).await;
    let acts = night_of(&free, &session, &SOME, NIGHT + MINUTE).await;
    assert!(
        acts.contains(&"join") && !acts.contains(&"free"),
        "{acts:?}"
    );
}

// Property: two maintains are one worker, and a stop of the program in the middle of a step is no kill: the step is due
// again and nothing is counted. Source of truth: the `job` row, and the step that another session holds.
#[tokio::test]
async fn a_stop_is_no_kill_and_two_are_one() {
    static MAP: [Act; 1] = [Act::RelayMap];
    let db = TempDb::new().await;
    let held = db.postgres_beside().await;
    let lock = "BEGIN; LOCK TABLE relay_url IN ACCESS EXCLUSIVE MODE";
    held.batch_execute(lock).await.unwrap();
    let mut first = work(&db, admin(&db).await, &MAP, 1);
    first.goes(db.store()).await;
    until(async || first.runs()).await;
    let second = worker(&db, &MAP, 1).await;
    assert!(second.begins(&MAP).await.unwrap().is_none());
    assert!(first.told(NIGHT).lines[0].runs);
    first.stop().await;
    assert!(!first.runs());
    first.cancelled().await;
    let session = within_a_moment(async || second.begins(&MAP).await.unwrap()).await;
    assert!(row(&session, Act::RelayMap).await["starts"].is_null());
    held.batch_execute("COMMIT").await.unwrap();
    assert_eq!(
        night_of(&second, &session, &MAP, NIGHT).await,
        ["relay_map"]
    );
}
