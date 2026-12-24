//! The rows of `job` (docs/spec/data.md#postgresql) on PostgreSQL: the queue, the runs and the checkpoints of the jobs
//! that `store::ops` and `migrate` write through `pg::rows::job`.

use std::pin::pin;
use std::time::SystemTime;

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::backup_proof;
use bigbrotr_store::pg::rows::job::{
    self, BackupEnd, BackupError, BackupRun, BackupStatus, Cycle, Holder, Refusal, State,
    TargetRoom,
};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;
use tokio_postgres::Client;

use crate::pg::{second, sqlstate, until_blocked};
use crate::rows::{DAY_START, t};

/// The rows as (name, args, state, started, ended), in id order, read with SQL of this test.
type Row = (
    String,
    Option<String>,
    String,
    Option<SystemTime>,
    Option<SystemTime>,
);

async fn rows(pg: &Client) -> Vec<Row> {
    pg.query(
        "SELECT name, args::text, state, started, ended FROM job ORDER BY id",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    .collect()
}

fn row(
    name: &str,
    args: Option<&str>,
    state: &str,
    started: Option<u64>,
    ended: Option<u64>,
) -> Row {
    (
        name.to_owned(),
        args.map(str::to_owned),
        state.to_owned(),
        started.map(|s| t(DAY_START + s)),
        ended.map(|s| t(DAY_START + s)),
    )
}

// Property: a name has at most one queued row. A name twice in one call, a second call and a call beside a running row
// give one queued row each; the args of the first stay. Hostile: an insert of a second queued row by SQL is refused by
// the engine (23505). Source of truth: docs/spec/data.md#postgresql, "One queued row per name", and the rows by SQL.
#[tokio::test]
async fn one_queued_row_per_name() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let names = |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).to_owned()).collect() };
    job::queue(pg, &[], &json!({})).await.unwrap();
    assert_eq!(rows(pg).await, []);
    job::start(pg, "rebuild:a", &json!({}), t(DAY_START))
        .await
        .unwrap();
    job::queue(
        pg,
        &names(&["rebuild:a", "rebuild:b", "rebuild:a"]),
        &json!({ "n": 1 }),
    )
    .await
    .unwrap();
    job::queue(pg, &names(&["rebuild:b", "rebuild:c"]), &json!({ "n": 2 }))
        .await
        .unwrap();
    let queued = |name, args| row(name, Some(args), "queued", None, None);
    assert_eq!(
        rows(pg).await,
        [
            row("rebuild:a", Some("{}"), "running", Some(0), None),
            queued("rebuild:a", "{\"n\": 1}"),
            queued("rebuild:b", "{\"n\": 1}"),
            queued("rebuild:c", "{\"n\": 2}"),
        ]
    );
    let second = pg
        .execute(
            "INSERT INTO job (name, state) VALUES ('rebuild:b', 'queued')",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(second.code().unwrap().code(), "23505");
}

// Property (race): two processes queue one name at once. The second waits for the commit of the first, then finds its
// row and fails nothing: one row, with the args of the first. Restricted: a session that may not write gets the error
// of the engine (25006) and leaves no row. Source of truth: pg_stat_activity, where the second waits, and the rows.
#[tokio::test]
async fn two_queue_at_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let own = second(&db).await;
    let name = [String::from("rebuild:id_index")];
    pg.batch_execute("BEGIN").await.unwrap();
    job::queue(pg, &name, &json!({ "by": 1 })).await.unwrap();
    let args = json!({ "by": 2 });
    let mut call = pin!(job::queue(&own, &name, &args));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    call.await.unwrap();
    let want = [row(&name[0], Some("{\"by\": 1}"), "queued", None, None)];
    assert_eq!(rows(pg).await, want);

    own.batch_execute("SET default_transaction_read_only = on")
        .await
        .unwrap();
    let other = [String::from("rebuild:tags")];
    assert_eq!(
        sqlstate(&job::queue(&own, &other, &args).await).as_deref(),
        Some("25006")
    );
    assert_eq!(rows(pg).await, want);
}

// Property: a run takes every row of its name that is queued or whose process died, and none of another name; with
// none it writes its own. Its end sets only the rows that it took: a row queued during the run stays queued. Source of
// truth: the rows by SQL.
#[tokio::test]
async fn a_run_takes_the_rows_of_its_name() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(
        "INSERT INTO job (name, state, started, ended) VALUES \
           ('rebuild:a', 'done', to_timestamp(1796774400), to_timestamp(1796774401)), \
           ('rebuild:a', 'running', to_timestamp(1796774402), NULL), \
           ('rebuild:a', 'queued', NULL, NULL), \
           ('rebuild:b', 'queued', NULL, NULL)",
    )
    .await
    .unwrap();
    let mut ids = job::take(pg, "rebuild:a", t(DAY_START + 10)).await.unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [2, 3]);
    job::queue(pg, &[String::from("rebuild:a")], &json!({}))
        .await
        .unwrap();
    job::end(pg, &ids, true, t(DAY_START + 20)).await.unwrap();
    let b = row("rebuild:b", None, "queued", None, None);
    let taken = row("rebuild:a", None, "done", Some(10), Some(20));
    let later = row("rebuild:a", Some("{}"), "queued", None, None);
    assert_eq!(
        rows(pg).await,
        [
            row("rebuild:a", None, "done", Some(0), Some(1)),
            taken.clone(),
            taken,
            b,
            later,
        ]
    );

    let own = job::take(pg, "rebuild:c", t(DAY_START + 30)).await.unwrap();
    assert_eq!(own.len(), 1);
    job::end(pg, &own, false, t(DAY_START + 40)).await.unwrap();
    assert_eq!(
        rows(pg).await.last(),
        Some(&row("rebuild:c", None, "failed", Some(30), Some(40)))
    );
    job::end(pg, &[], true, t(DAY_START + 50)).await.unwrap();
}

// Property: the holder of a job is its newest running row, with the whole minutes since its start; a row with no args
// names nobody, and with no running row there is none. `fail_running` ends the running rows of that name alone. Source
// of truth: the rows planted here.
#[tokio::test]
async fn the_holder_is_the_newest_running_row() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    assert_eq!(job::holder(pg, "backup", t(DAY_START)).await.unwrap(), None);
    job::start(pg, "scrub", &json!({ "by": "scrub" }), t(DAY_START))
        .await
        .unwrap();
    pg.batch_execute(
        "INSERT INTO job (name, state, started) VALUES ('backup', 'running', to_timestamp(1796774400))",
    )
    .await
    .unwrap();
    let nobody = Holder {
        by: None,
        daily: false,
        id: None,
        started: Some("00:00".to_owned()),
        minutes: Some(1),
    };
    let holder = |at| job::holder(pg, "backup", t(at));
    assert_eq!(holder(DAY_START + 119).await.unwrap(), Some(nobody));
    job::start(
        pg,
        "backup",
        &json!({ "by": "restore", "id": "x" }),
        t(DAY_START + 60),
    )
    .await
    .unwrap();
    let found = holder(DAY_START + 120).await.unwrap().unwrap();
    assert_eq!(
        (found.by.as_deref(), found.id.as_deref(), found.minutes),
        (Some("restore"), Some("x"), Some(1))
    );
    job::fail_running(pg, "backup", t(DAY_START + 180))
        .await
        .unwrap();
    assert_eq!(holder(DAY_START + 180).await.unwrap(), None);
    let states: Vec<String> = rows(pg).await.into_iter().map(|r| r.2).collect();
    assert_eq!(states, ["running", "failed", "failed"]);
}

// Property: a checkpoint lives in the newest row of its name: the first write makes the row, each later one replaces
// its checkpoint and its times, and another name keeps its own. A name with no row, or a row with no checkpoint, has
// none. Source of truth: the rows by SQL.
#[tokio::test]
async fn a_checkpoint_is_one_row() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    assert_eq!(job::position(pg, "canon").await.unwrap(), None);
    for (s, value) in [(1, json!({ "v": 1 })), (2, json!([2]))] {
        job::set_position(pg, "canon", &value, t(DAY_START + s))
            .await
            .unwrap();
        assert_eq!(job::position(pg, "canon").await.unwrap(), Some(value));
        assert_eq!(
            rows(pg).await,
            [row("canon", None, "done", Some(s), Some(s))]
        );
    }
    job::set_position(pg, "repair", &json!({}), t(DAY_START))
        .await
        .unwrap();
    assert_eq!(job::position(pg, "canon").await.unwrap(), Some(json!([2])));
    job::start(pg, "canon", &json!({}), t(DAY_START))
        .await
        .unwrap();
    assert_eq!(job::position(pg, "canon").await.unwrap(), None);
}

// Property: a job that runs once is queued when it has no row and after a failure; not while it is queued or runs, nor
// after it is done, whatever older rows say. `states` gives the newest state of each name, and nothing for a name with
// no row. `last_done` gives the end that is latest and its id, and passes over a failed row. Source of truth: the
// states planted here.
#[tokio::test]
async fn once_and_again_after_a_failure() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let name = "migrate:clickhouse/0002_x";
    let once = || async { job::queue_once(pg, name, &json!({})).await.unwrap() };
    let state = || async {
        job::states(pg, &[name.to_owned(), "none".to_owned()])
            .await
            .unwrap()
    };
    assert_eq!(state().await, []);
    assert!(once().await);
    assert!(!once().await, "queued");
    for (at, done, again) in [(10, false, true), (20, true, false)] {
        let ids = job::take(pg, name, t(DAY_START + at)).await.unwrap();
        assert!(!once().await, "running");
        job::end(pg, &ids, done, t(DAY_START + at + 1))
            .await
            .unwrap();
        let ended = if done { State::Done } else { State::Failed };
        assert_eq!(state().await, [(name.to_owned(), ended)]);
        assert_eq!(once().await, again, "{ended:?}");
    }
    assert_eq!(rows(pg).await.len(), 2);

    assert_eq!(job::last_done(pg, "restore").await.unwrap(), None);
    for (id, at) in [("new", 9), ("old", 5)] {
        job::done(pg, "restore", &json!({ "id": id }), t(DAY_START + at))
            .await
            .unwrap();
    }
    let failed = job::take(pg, "restore", t(DAY_START + 50)).await.unwrap();
    job::end(pg, &failed, false, t(DAY_START + 60))
        .await
        .unwrap();
    assert_eq!(
        job::last_done(pg, "restore").await.unwrap(),
        Some((t(DAY_START + 9), Some("new".to_owned())))
    );
}

// Property: `Coordination::backup_status` gives the last complete backup by the clock of the read, the last end of each
// of the two commands with its error, a run with no end beside them, the cycle of the last run that knew one, and the
// failed proofs, the newest 10 and the count of all; the room of the target as the last run that read it left it. A
// refused run is no failed one: it is apart, with its ways on, until a run of the same command ends after it. A queued
// first sight of a target is no run, and a row with no checkpoint has no error and no cycle. Hostile: an error with a NUL and of 3,000 characters is kept without the NUL, cut to 2,000. Restricted: a
// connection that may only read gives the same. Source of truth: docs/spec/data.md#postgresql, "Backup runs", and the
// rows planted here.
#[tokio::test]
async fn backup_status_of_the_rows() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let read_only = format!(
        "{}&options=-c%20default_transaction_read_only%3Don",
        db.postgres_url()
    );
    let c = Coordination::connect(&read_only).await.unwrap();
    let s = |s| t(DAY_START + s);
    assert_eq!(
        c.backup_status(s(0)).await.unwrap(),
        BackupStatus::default()
    );
    let start = async |by: &str, id: &str, at| {
        let args = json!({ "by": by, "id": id });
        job::start(pg, job::BACKUP, &args, s(at)).await.unwrap()
    };
    pg.batch_execute(
        "INSERT INTO job (name, state, started) VALUES ('backup', 'queued', to_timestamp(1796774400)); \
         INSERT INTO job (name, args, state, started, ended) VALUES ('backup', '{\"by\":\"backup run\",\"id\":\"old\"}', \
           'done', to_timestamp(1796774400), to_timestamp(1796774401))",
    )
    .await
    .unwrap();
    let run =
        |by: &str, id: Option<&str>, started, ended: Option<u64>, state, error: Option<&str>| {
            BackupRun {
                by: by.to_owned(),
                id: id.map(str::to_owned),
                started: s(started),
                ended: ended.map(s),
                state,
                error: error.map(str::to_owned),
                waits: None,
            }
        };
    let old = c.backup_status(s(9)).await.unwrap();
    assert_eq!(
        old.last_ok,
        Some((t(1_796_774_401), Some("old".to_owned())))
    );
    assert_eq!((old.runs[0].error.clone(), old.cycle), (None, None));

    let cycle = |done| {
        Some(Cycle {
            cycle: 2,
            done,
            total: 5,
            unproven: 5 - done,
            oldest_ms: 1_796_774_410_000,
            late: 0,
        })
    };
    let room = TargetRoom {
        used_bytes: 7,
        free_bytes: None,
        in_30_days_bytes: Some(9),
        kept_days: Some(35),
    };
    let first = start("backup run", "a", 10).await;
    let end = BackupEnd {
        cycle: cycle(0),
        room: Some(room),
        ..BackupEnd::default()
    };
    job::end_backup(pg, first, s(11), &end).await.unwrap();
    let verify = start("backup verify", "a", 12).await;
    let hostile = format!("bad\0piece{}", "x".repeat(3_000));
    let end = BackupEnd {
        cycle: cycle(3),
        waits: Some("no room"),
        room: None,
        error: Some(BackupError {
            text: &hostile,
            fix: &[],
            refused: false,
        }),
    };
    job::end_backup(pg, verify, s(13), &end).await.unwrap();
    // The clock was ahead: this end counts for no read before it.
    let ahead = start("backup run", "b", 14).await;
    let done = BackupEnd::default();
    job::end_backup(pg, ahead, s(500), &done).await.unwrap();
    let ways = ["one".to_owned(), "two".to_owned()];
    job::backup_refused(pg, job::BACKUP_RUN, s(15), "no credentials", &ways)
        .await
        .unwrap();
    start("backup verify", "a", 16).await;
    for i in 0..12 {
        pg.execute(
            "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, result, detail, proven_at, chain_bad) \
             VALUES ('events', $1, 'a', 'p', 2, $2, 'rows', $3, $2 = 'fail')",
            &[
                &format!("2024{i:02}"),
                &if i == 0 { "ok" } else { "fail" },
                &s(20 + i),
            ],
        )
        .await
        .unwrap();
    }

    let got = c.backup_status(s(30)).await.unwrap();
    assert_eq!(got.last_ok, Some((s(11), Some("a".to_owned()))));
    let cut = format!("badpiece{}", "x".repeat(1_992));
    let mut runs = got.runs.clone();
    assert_eq!(runs[1].waits.take().as_deref(), Some("no room"));
    assert_eq!(
        runs,
        [
            run("backup run", Some("a"), 10, Some(11), State::Done, None),
            run(
                "backup verify",
                Some("a"),
                12,
                Some(13),
                State::Failed,
                Some(&cut)
            ),
            run("backup verify", Some("a"), 16, None, State::Running, None),
        ]
    );
    let refused = |at| {
        Some(Refusal {
            by: "backup run".to_owned(),
            at: s(at),
            error: "no credentials".to_owned(),
            fix: ways.to_vec(),
        })
    };
    assert_eq!(got.refused, refused(15));
    assert_eq!((got.cycle, got.room), (cycle(3), Some(room)));
    assert_eq!((got.last_failure, got.failures), (Some(s(31)), 11));
    let shown: Vec<&str> = got.failed.iter().map(|f| f.partition.as_str()).collect();
    assert_eq!((shown.len(), shown[0], shown[9]), (10, "202411", "202402"));
    // The next backup ends the marks, and with them the damage.
    backup_proof::end_marks(pg, (&[], &[])).await.unwrap();
    let ended = c.backup_status(s(30)).await.unwrap();
    assert_eq!((ended.last_failure, ended.failures), (None, 0));
    assert_eq!(ended.failed, []);

    // The end counts and not the start: a run refused while the daily one ran does not hide the good end of that one.
    let daily = start("backup run", "d", 31).await;
    job::backup_refused(pg, job::BACKUP_RUN, s(32), "no credentials", &ways)
        .await
        .unwrap();
    assert_eq!(c.backup_status(s(32)).await.unwrap().refused, refused(32));
    job::end_backup(pg, daily, s(33), &done).await.unwrap();
    let got = c.backup_status(s(40)).await.unwrap();
    assert_eq!(got.refused, None, "the run that ended after it");
    let done = run("backup run", Some("d"), 31, Some(33), State::Done, None);
    assert_eq!(got.runs[0], done);
}

// Property: `run` makes the row `running` and keeps its first start; `save` writes the checkpoint of its row alone; a
// new row of `queue_once` after a failure starts with the checkpoint of the row that failed, and one with no row before
// it has none; `newest` gives the last row of each name, whatever its state, and nothing for a name with no row. Source
// of truth: docs/spec/cli.md#migrate ("`--confirm` … goes on after its checkpoint") and the rows planted here.
#[tokio::test]
async fn once_goes_on_from_the_checkpoint() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let names = ["migrate:clickhouse/0002_x", "migrate:clickhouse/0003_y"].map(str::to_owned);
    let ask = [
        names[0].clone(),
        names[1].clone(),
        "migrate:clickhouse/0004_z".to_owned(),
    ];
    let newest = async || job::newest(pg, &ask).await.unwrap();
    assert_eq!(newest().await, []);
    for name in &names {
        assert!(job::queue_once(pg, name, &json!({})).await.unwrap());
    }
    let first = newest().await;
    let states = |rows: &[job::Newest]| -> Vec<_> {
        let rows = rows.iter();
        rows.map(|r| (r.name.clone(), r.state, r.checkpoint.clone()))
            .collect()
    };
    let queued = |i: usize| (names[i].clone(), State::Queued, None);
    assert_eq!(states(&first), [queued(0), queued(1)]);

    let id = first[0].id;
    for at in [10, 20] {
        job::run(pg, id, t(DAY_START + at)).await.unwrap();
    }
    let done =
        json!({"done": {"table": "events", "partition": "202501", "end_s": 7}, "error": null});
    job::save(pg, id, &done).await.unwrap();
    let running = (names[0].clone(), State::Running, Some(done.clone()));
    assert_eq!(states(&newest().await), [running, queued(1)]);
    assert_eq!(rows(pg).await[0].3, Some(t(DAY_START + 10)));

    job::end(pg, &[id], false, t(DAY_START + 30)).await.unwrap();
    assert!(job::queue_once(pg, &names[0], &json!({})).await.unwrap());
    let again = newest().await;
    assert!(again[0].id > id);
    let goes_on = (names[0].clone(), State::Queued, Some(done));
    assert_eq!(states(&again), [goes_on, queued(1)]);
}
