//! The rows of `job` (docs/spec/data.md#postgresql) on PostgreSQL: the queue, the runs and the checkpoints of the jobs
//! that `store::ops` and `migrate` write through `pg::rows::job`.

use std::pin::pin;
use std::time::SystemTime;

use bigbrotr_store::pg::rows::job::{self, State};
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
    let name = [String::from("rebuild:ids")];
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
// no row. Source of truth: the states planted here.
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
