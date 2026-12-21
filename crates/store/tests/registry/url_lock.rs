//! The URL lock and the entry of a URL (docs/spec/census.md#registry-writes, docs/spec/data.md#postgresql, "URL
//! lock"): `CensusLock::validated`, `CensusLock::seed` and `Store::relay_id`.

use std::pin::pin;
use std::time::SystemTime;

use bigbrotr_store::pg::rows::candidate::{Attempt, Candidate, Status};
use bigbrotr_store::registry::Validation;
use bigbrotr_store::testkit::TempDb;
use tokio_postgres::Client;

use crate::{
    Discovery, URL_LOCK, candidate, census_pid, discovery, id_of, log_of, nip65, registry, rows_of,
    seeded, session, state_of, t, terminate, until_waiting, url,
};

/// The discovery columns that `seeded` gives.
fn seed_discovery() -> Discovery {
    (t(-7_200), "seed".to_owned(), None, Some(t(-7_200)))
}

/// The (attempts, next_attempt_at, last_reason, status) of the candidate of `u`.
async fn attempt_of(pg: &Client, u: &str) -> (i16, Option<SystemTime>, Option<String>, String) {
    let r = pg
        .query_one(
            "SELECT attempts, next_attempt_at, last_reason, status FROM candidate WHERE url = $1",
            &[&url(u).as_str()],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

/// The `job` rows of the seed, as (release, state).
async fn seed_jobs(pg: &Client) -> Vec<(String, String)> {
    pg.query(
        "SELECT args ->> 'release', state FROM job WHERE name = 'discover:seed' ORDER BY id",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

// Property: a candidate enters once (docs/spec/census.md#validation and #registry-writes). Passed gives one relay
// (active, unknown, norm_version 1) with the candidate's discovery columns, no candidate and one validated log row; a
// second pass writes nothing. Refused(until) moves next_attempt_at to until and keeps the attempts; Failed writes the
// attempt, and an expired candidate gets no pass. A pass of a URL whose candidate Store::relay_id took meanwhile
// writes nothing. A seed inserts only URLs with no row, and a second seed of one release inserts nothing. Source of
// truth: the rows read with SQL, the life-cycle table of docs/spec/census.md.
#[tokio::test]
async fn candidate_enters_once() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let lock = db.store().census_lock().await.unwrap();
    let a = "wss://enter.example.com/a";
    candidate(&pg, a, "waiting").await;
    assert!(
        lock.validated(&url(a), t(100), &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(rows_of(&pg, a).await, (1, 0));
    assert_eq!(discovery(&pg, a).await, nip65());
    let id = id_of(&pg, a).await;
    assert_eq!(
        state_of(&pg, id).await,
        ("active".to_owned(), "unknown".to_owned(), t(100), None)
    );
    assert_eq!(
        log_of(&pg, id).await,
        [(
            t(100),
            None,
            "active".to_owned(),
            Some("unknown".to_owned()),
            None,
            "validated".to_owned(),
            None
        )]
    );
    let r = pg
        .query_one(
            "SELECT r.norm_version, r.network, h.name FROM relay r JOIN host h ON h.id = r.host WHERE r.id = $1",
            &[&id],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            r.get::<_, i16>(0),
            r.get::<_, String>(1),
            r.get::<_, String>(2)
        ),
        (1, "clearnet".to_owned(), "enter.example.com".to_owned())
    );
    let before = registry(&pg).await;
    assert!(
        !lock
            .validated(&url(a), t(200), &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(registry(&pg).await, before);

    let b = "wss://enter.example.com/b";
    candidate(&pg, b, "waiting").await;
    assert!(
        lock.validated(&url(b), t(300), &Validation::Refused(t(5_000)))
            .await
            .unwrap()
    );
    assert_eq!(
        attempt_of(&pg, b).await,
        (
            2,
            Some(t(5_000)),
            Some("timeout".to_owned()),
            "waiting".to_owned()
        )
    );

    let c = "wss://enter.example.com/c";
    candidate(&pg, c, "waiting").await;
    let last = Attempt {
        attempts: 3,
        next_attempt_at: None,
        last_reason: Some("dns".to_owned()),
        status: Status::Expired,
    };
    assert!(
        lock.validated(&url(c), t(400), &Validation::Failed(last))
            .await
            .unwrap()
    );
    assert_eq!(
        attempt_of(&pg, c).await,
        (3, None, Some("dns".to_owned()), "expired".to_owned())
    );
    assert!(
        !lock
            .validated(&url(c), t(500), &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(rows_of(&pg, c).await, (0, 1));

    // Store::relay_id took the candidate: the pass writes nothing.
    let d = "wss://enter.example.com/d";
    candidate(&pg, d, "waiting").await;
    db.store().relay_id(&url(d), "operator").await.unwrap();
    assert_eq!(discovery(&pg, d).await, nip65());
    let before = registry(&pg).await;
    assert!(
        !lock
            .validated(&url(d), t(600), &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(registry(&pg).await, before);
    assert_eq!(rows_of(&pg, d).await, (1, 0));

    // A seed skips a relay and a candidate; a second seed of the release inserts nothing.
    let e = "wss://enter.example.com/e";
    let list = [seeded(e), seeded(a), seeded(c)];
    assert_eq!(lock.seed(&list, "v0.3.0", t(700)).await.unwrap(), 1);
    assert_eq!(rows_of(&pg, e).await, (0, 1));
    assert_eq!(attempt_of(&pg, c).await.3, "expired");
    assert_eq!(
        seed_jobs(&pg).await,
        [("v0.3.0".to_owned(), "done".to_owned())]
    );
    let f = "wss://enter.example.com/f";
    let before = registry(&pg).await;
    assert_eq!(lock.seed(&[seeded(f)], "v0.3.0", t(800)).await.unwrap(), 0);
    assert_eq!(registry(&pg).await, before);
    assert_eq!(rows_of(&pg, f).await, (0, 0));
}

// Property: one URL gives one row (docs/spec/census.md#registry-writes, "Each writer of a URL ... first takes a lock on
// that URL and reads its rows only then"). A seed and a Store::relay_id of one new URL give one row in each of three
// runs: at once (both wait on the URL lock that the test holds, then race), the seed first (the relay takes the
// candidate's discovery columns), and relay_id first (the seed skips the URL). Source of truth: the rows read with
// SQL, the key of the URL lock as data.md writes it.
#[tokio::test]
async fn one_row_per_url() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let lock = db.store().census_lock().await.unwrap();

    let u = "wss://once.example.com/at-once";
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        &[&URL_LOCK, &url(u).as_str()],
    )
    .await
    .unwrap();
    {
        let list = [seeded(u)];
        let u = url(u);
        let mut both = pin!(async {
            tokio::join!(
                lock.seed(&list, "r1", t(10)),
                db.store().relay_id(&u, "operator")
            )
        });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (seed, entered) = both.await;
        seed.unwrap();
        entered.unwrap();
    }
    assert_eq!(rows_of(&pg, u).await, (1, 0));

    let u = "wss://once.example.com/seed-first";
    assert_eq!(lock.seed(&[seeded(u)], "r2", t(20)).await.unwrap(), 1);
    assert_eq!(rows_of(&pg, u).await, (0, 1));
    db.store().relay_id(&url(u), "operator").await.unwrap();
    assert_eq!(rows_of(&pg, u).await, (1, 0));
    assert_eq!(discovery(&pg, u).await, seed_discovery());

    let u = "wss://once.example.com/relay-first";
    db.store().relay_id(&url(u), "operator").await.unwrap();
    assert_eq!(lock.seed(&[seeded(u)], "r3", t(30)).await.unwrap(), 0);
    assert_eq!(rows_of(&pg, u).await, (1, 0));
    assert_eq!(discovery(&pg, u).await.1, "operator");
}

/// The candidate rows of the seed of `seed_in_parts`, and their distinct URLs.
async fn counted(pg: &Client) -> (i64, i64) {
    let r = pg
        .query_one(
            "SELECT count(*), count(DISTINCT url) FROM candidate WHERE url LIKE 'wss://part%'",
            &[],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

// Property: a seed that stopped goes on where it stopped (docs/spec/census.md#sources): 2,500 URLs, 1,000 a transaction;
// the session of the lock is ended while the second transaction waits on a candidate row that the test inserts and
// holds uncommitted; the first 1,000 stay, with no job row; the seed run again on a new lock inserts the other 1,500,
// so each URL is there once, with one job row. Source of truth: the rows counted with SQL, the part size of 1,000 of
// the issue (#1752).
#[tokio::test]
async fn seed_in_parts() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let urls: Vec<String> = (0..2_500)
        .map(|i| format!("wss://part{i:04}.example.com"))
        .collect();
    let list: Vec<Candidate> = urls.iter().map(|u| seeded(u)).collect();

    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
         VALUES ($1, 'clearnet', $2, 'seed', $2, 'waiting')",
        &[&url(&urls[1_500]).as_str(), &t(0)],
    )
    .await
    .unwrap();
    {
        let lock = db.store().census_lock().await.unwrap();
        let pid = census_pid(&pg).await;
        let mut call = pin!(lock.seed(&list, "v0.3.0", t(10)));
        until_waiting(&pg, &mut call, |p| p == [pid]).await;
        terminate(&pg, pid).await;
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(counted(&pg).await, (1_000, 1_000));
    assert!(seed_jobs(&pg).await.is_empty());

    let lock = db.store().census_lock().await.unwrap();
    assert_eq!(lock.seed(&list, "v0.3.0", t(20)).await.unwrap(), 1_500);
    assert_eq!(counted(&pg).await, (2_500, 2_500));
    assert_eq!(
        seed_jobs(&pg).await,
        [("v0.3.0".to_owned(), "done".to_owned())]
    );
}

// Property: a lost lock and a killed backend leave the state before them (docs/spec/census.md#registry-writes). After
// pg_terminate_backend of the pid of the census lock, validated and seed fail and every row stays. validated killed
// between its statements (its log insert waits on a table lock of the test, after it removed the candidate and
// inserted the host and the relay) leaves the state before it. relay_id killed between its statements (its relay
// insert waits on a table lock of the test) runs again on a new connection: while that run waits, the state is the
// one before; once the test frees the table, the URL has one relay with the candidate's discovery columns. Source of
// truth: the rows dumped with SQL, pg_stat_activity for the waiting backends.
#[tokio::test]
async fn lost_lock_and_kills() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let a = "wss://kill.example.com/a";
    candidate(&pg, a, "waiting").await;
    let before = registry(&pg).await;

    let lock = db.store().census_lock().await.unwrap();
    terminate(&pg, census_pid(&pg).await).await;
    assert!(
        lock.validated(&url(a), t(10), &Validation::Passed)
            .await
            .is_err()
    );
    assert!(
        lock.seed(&[seeded("wss://kill.example.com/b")], "v1", t(10))
            .await
            .is_err()
    );
    drop(lock);
    assert_eq!(registry(&pg).await, before);

    pg.batch_execute("BEGIN; LOCK TABLE relay_state_log IN EXCLUSIVE MODE")
        .await
        .unwrap();
    {
        let lock = db.store().census_lock().await.unwrap();
        let pid = census_pid(&pg).await;
        let u = url(a);
        let mut call = pin!(lock.validated(&u, t(20), &Validation::Passed));
        until_waiting(&pg, &mut call, |p| p == [pid]).await;
        terminate(&pg, pid).await;
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(registry(&pg).await, before);

    pg.batch_execute("BEGIN; LOCK TABLE relay IN EXCLUSIVE MODE")
        .await
        .unwrap();
    {
        let u = url(a);
        let mut call = pin!(db.store().relay_id(&u, "operator"));
        let first = until_waiting(&pg, &mut call, |p| p.len() == 1).await;
        terminate(&pg, first[0]).await;
        until_waiting(&pg, &mut call, |p| p.len() == 1 && p != first).await;
        assert_eq!(registry(&pg).await, before);
        pg.batch_execute("ROLLBACK").await.unwrap();
        call.await.unwrap();
    }
    assert_eq!(rows_of(&pg, a).await, (1, 0));
    assert_eq!(discovery(&pg, a).await, nip65());
}
