//! The judgement of the census on the session of its lock (docs/spec/census.md#registry-writes): `judge`,
//! `refused_since`, `pause_403` and `end_403`.

use std::pin::pin;
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::relay_state::Outcome;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_state::{Change, Judged, Judgement};
use bigbrotr_store::pg::rows::relay_status::Tick;
use bigbrotr_store::registry::Validation;
use bigbrotr_store::testkit::TempDb;
use futures_util::FutureExt;
use tokio_postgres::Client;

use crate::{
    census_pid, log_of, registry, relay, session, state_of, t, terminate, until_waiting, url,
    within,
};

/// A round change of `relay` at `at` to `state` and `health`, judged from `from`.
fn judged(
    relay: i32,
    at: SystemTime,
    to: (RelayState, Health),
    from: (RelayState, Health),
) -> Judged {
    Judged {
        change: Change {
            relay,
            at,
            state: to.0,
            health: to.1,
            alias_of: None,
            round_outcome: Some(Outcome::Failed),
            reason: "round".to_owned(),
            round: Some(3),
        },
        from_state: from.0,
        from_health: from.1,
        recheck_at: None,
    }
}

/// Whether each log row of `relay` has as `from_state` the state of the row before it, the first one `first`.
async fn chained(pg: &Client, relay: i32, first: &str) -> bool {
    let mut before = Some(first.to_owned());
    for row in log_of(pg, relay).await {
        if row.1 != before {
            return false;
        }
        before = Some(row.2);
    }
    true
}

// Property: a census that lost its lock commits nothing (docs/spec/census.md#registry-writes, "in a transaction on the
// session that holds its lock, so a census that lost its lock commits none"). After pg_terminate_backend of the pid
// that holds the census key, judge, refused_since, recheck, pause_403, end_403, validated and seed fail and every
// registry row stays; a judge of two relays killed between its statements (the second waits on a log row that the
// test holds) leaves the first relay as it was too, and a pause_403 killed while it waits on one row of its host
// leaves no row of the host paused. Source of truth: pg_locks for the pid, and the rows dumped with SQL before and
// after.
#[tokio::test]
async fn lost_lock_commits_nothing() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let a = relay(&pg, "wss://lost.example.com/a", "active", "up").await;
    let b = relay(&pg, "wss://lost.example.com/b", "active", "up").await;
    let h: i32 = pg
        .query_one("SELECT host FROM relay_url WHERE id = $1", &[&a])
        .await
        .unwrap()
        .get(0);
    let before = registry(&pg).await;

    let lock = db.store().census_lock().await.unwrap();
    terminate(&pg, census_pid(&pg).await).await;
    within("lost() after the end of the session", lock.lost()).await;
    let failed_one = judged(
        a,
        t(60),
        (RelayState::Active, Health::Down),
        (RelayState::Active, Health::Up),
    );
    assert!(lock.judge(std::slice::from_ref(&failed_one)).await.is_err());
    let ra = RelayId(u32::try_from(a).unwrap());
    assert!(lock.refused_since(ra, Some(t(60))).await.is_err());
    assert!(lock.recheck(ra, t(60)).await.is_err());
    let hu = u32::try_from(h).unwrap();
    assert!(lock.pause_403(hu, t(60)).await.is_err());
    assert!(lock.end_403(hu, t(60)).await.is_err());
    let u = url("wss://lost.example.com/new");
    assert!(
        lock.validated(&u, t(60), &Validation::Passed)
            .await
            .is_err()
    );
    assert!(lock.seed(&[], "v0.3.0", t(60)).await.is_err());
    drop(lock);
    assert_eq!(registry(&pg).await, before);

    // Killed between the statements of judge: relay a is changed, the change of b waits on the test's log row.
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason) VALUES ($1, $2, 'active', 'held')",
        &[&b, &t(61)],
    )
    .await
    .unwrap();
    let lock = db.store().census_lock().await.unwrap();
    let pid = census_pid(&pg).await;
    let both = [
        judged(
            b,
            t(61),
            (RelayState::Active, Health::Down),
            (RelayState::Active, Health::Up),
        ),
        failed_one.clone(),
    ];
    {
        let mut call = pin!(lock.judge(&both));
        let pids = until_waiting(&pg, &mut call, |p| !p.is_empty()).await;
        assert_eq!(pids, [pid]);
        terminate(&pg, pid).await;
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(registry(&pg).await, before);

    // Killed inside pause_403: the row of b is locked by the test, so the statement has written the row of a and waits.
    for r in [a, b] {
        pg.execute(
            "INSERT INTO relay_status (relay_url_id, at, socket, attempts) VALUES ($1, $2, 'probe', 0)",
            &[&r, &t(0)],
        )
        .await
        .unwrap();
    }
    let before = registry(&pg).await;
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT 1 FROM relay_status WHERE relay_url_id = $1 FOR UPDATE",
        &[&b],
    )
    .await
    .unwrap();
    let lock = db.store().census_lock().await.unwrap();
    let pid = census_pid(&pg).await;
    {
        let mut call = pin!(lock.pause_403(hu, t(62)));
        until_waiting(&pg, &mut call, |p| p == [pid]).await;
        terminate(&pg, pid).await;
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(registry(&pg).await, before);
}

// Property: no judgement writes over a relay block (docs/spec/census.md#registry-writes): the census reads relay a as
// active and up, the test's own block commits, then judge with a's change and a change of b: a's is Stale and writes
// nothing, the row stays blocked; b's is Written; the results come in the order of the call; each from_state of the
// log of each relay is the state of the row before it. The block is the SQL of this test: a user transition of
// docs/spec/census.md#life-cycle with its relay-block log row. Source of truth: the rows read with SQL.
#[tokio::test]
async fn block_wins() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let a = relay(&pg, "wss://block.example.com/a", "active", "up").await;
    let b = relay(&pg, "wss://block.example.com/b", "active", "up").await;
    let lock = db.store().census_lock().await.unwrap();
    // The census read both rows as active and up; then the user blocks a.
    pg.execute(
        "WITH b AS (UPDATE relay_url SET state = 'excluded', health = 'unknown', state_at = $2 WHERE id = $1) \
         INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, reason) \
         VALUES ($1, $2, 'active', 'excluded', 'unknown', 'relay-block')",
        &[&a, &t(30)],
    )
    .await
    .unwrap();
    let up = (RelayState::Active, Health::Up);
    let failed_one = (RelayState::Active, Health::Down);
    // b first in the call and second in relay order: the results keep the order of the call.
    let got = lock
        .judge(&[
            judged(b, t(60), failed_one, up),
            judged(a, t(60), failed_one, up),
        ])
        .await
        .unwrap();
    assert_eq!(got, [Judgement::Written, Judgement::Stale]);
    assert_eq!(state_of(&pg, a).await.0, "excluded");
    assert_eq!(state_of(&pg, b).await.0, "active");
    assert_eq!(log_of(&pg, a).await.len(), 1);
    assert_eq!(log_of(&pg, b).await.len(), 1);
    assert!(chained(&pg, a, "active").await);
    assert!(chained(&pg, b, "active").await);

    // A judgement from the blocked row (the census read it again) writes; a dormant one sets recheck_at.
    let dormant = Judged {
        recheck_at: Some(t(86_400)),
        ..judged(
            b,
            t(120),
            (RelayState::Dormant, Health::Unknown),
            failed_one,
        )
    };
    assert_eq!(lock.judge(&[dormant]).await.unwrap(), [Judgement::Written]);
    assert_eq!(
        state_of(&pg, b).await,
        (
            "dormant".to_owned(),
            "unknown".to_owned(),
            t(120),
            Some(t(86_400))
        )
    );
    let rb = RelayId(u32::try_from(b).unwrap());
    assert!(lock.recheck(rb, t(90_000)).await.unwrap());
    assert_eq!(state_of(&pg, b).await.3, Some(t(90_000)));
    // recheck writes only a dormant row.
    let ra = RelayId(u32::try_from(a).unwrap());
    assert!(!lock.recheck(ra, t(90_000)).await.unwrap());
    assert_eq!(state_of(&pg, a).await.3, None);
    assert!(chained(&pg, b, "active").await);
}

/// The (refused_since, attempts) of the status row of `relay`.
async fn since_and_attempts(pg: &Client, relay: i32) -> (Option<SystemTime>, i32) {
    let r = pg
        .query_one(
            "SELECT refused_since, attempts FROM relay_status WHERE relay_url_id = $1",
            &[&relay],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

/// The (refused_until, refused_wait, refused_daily) of the status rows of the relays of `host`, in relay order.
async fn pauses(pg: &Client, host: i32) -> Vec<(Option<SystemTime>, Option<i32>, bool)> {
    pg.query(
        "SELECT s.refused_until, s.refused_wait, s.refused_daily FROM relay_status s JOIN relay_url r ON r.id = s.relay_url_id \
         WHERE r.host = $1 ORDER BY s.relay_url_id",
        &[&host],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

// Property: collect never writes refused_since (docs/spec/census.md#registry-writes, "collect never writes
// refused_since"), and the 403 pause ends with the first round that is not refused (docs/spec/census.md#refusals). A
// tick of collect from a row read before the census's write keeps refused_since; a clear by the census clears it.
// After pause_403 then end_403 no pause is in force on any row of the host; a pause of the refusal rule that
// pause_host writes after it stays through an end_403 sent again, and a 403 pause renewed after an end_403's time
// stays through it. `refused_daily` tells the pause of the 403 rule from one of the same 86,400 s that the relay asked
// for, which no end_403 takes (docs/spec/collect.md#backoff, rule 7). Source of truth: the relay_status rows read with
// SQL, and the waits of docs/spec/census.md#refusals (86,400 s) and docs/spec/collect.md#backoff (60 s first wait).
#[tokio::test]
async fn refused_since_survives_the_tick() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let a = relay(&pg, "wss://refuse.example.com/a", "active", "up").await;
    let b = relay(&pg, "wss://refuse.example.com/b", "active", "up").await;
    let h: i32 = pg
        .query_one("SELECT host FROM relay_url WHERE id = $1", &[&a])
        .await
        .unwrap()
        .get(0);
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    coordination
        .upsert_relay_status(t(0), &[Tick::new(a), Tick::new(b)])
        .await
        .unwrap();
    // collect read the row of a before the census wrote refused_since; its tick comes after.
    let read = coordination.relay_statuses().await.unwrap();
    let tick = read
        .iter()
        .find(|l| l.row.tick.relay == a)
        .map(|l| Tick {
            attempts: 3,
            ..l.row.tick.clone()
        })
        .unwrap();
    let lock = db.store().census_lock().await.unwrap();
    let ra = RelayId(u32::try_from(a).unwrap());
    lock.refused_since(ra, Some(t(10))).await.unwrap();
    assert_eq!(
        coordination
            .upsert_relay_status(t(20), &[tick])
            .await
            .unwrap(),
        1
    );
    assert_eq!(since_and_attempts(&pg, a).await, (Some(t(10)), 3));
    // A relay with no row gets one for a run that starts; the clear writes NULL.
    let c = relay(&pg, "wss://refuse.example.com/c", "active", "up").await;
    let rc = RelayId(u32::try_from(c).unwrap());
    lock.refused_since(rc, Some(t(11))).await.unwrap();
    lock.refused_since(ra, None).await.unwrap();
    assert_eq!(since_and_attempts(&pg, a).await, (None, 3));
    let c_since: Option<SystemTime> = pg
        .query_one(
            "SELECT refused_since FROM relay_status WHERE relay_url_id = $1",
            &[&c],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(c_since, Some(t(11)));

    let hu = u32::try_from(h).unwrap();
    assert_eq!(lock.pause_403(hu, t(100)).await.unwrap(), 3);
    assert_eq!(
        pauses(&pg, h).await,
        vec![(Some(t(86_500)), Some(86_400), true); 3]
    );
    assert_eq!(lock.end_403(hu, t(400)).await.unwrap(), 3);
    assert_eq!(pauses(&pg, h).await, vec![(None, None, false); 3]);

    // A pause of the refusal rule after it stays through an end_403 sent again.
    let rb = RelayId(u32::try_from(b).unwrap());
    coordination
        .pause_host(rb, t(500), t(560), 60)
        .await
        .unwrap();
    assert_eq!(lock.end_403(hu, t(400)).await.unwrap(), 0);
    assert_eq!(lock.end_403(hu, t(600)).await.unwrap(), 0);
    assert_eq!(
        pauses(&pg, h).await,
        vec![(Some(t(560)), Some(60), false); 3]
    );
    // A 403 pause renewed after the time of an end_403 stays through it.
    lock.pause_403(hu, t(1_000)).await.unwrap();
    assert_eq!(lock.end_403(hu, t(900)).await.unwrap(), 0);
    assert_eq!(
        pauses(&pg, h).await,
        vec![(Some(t(87_400)), Some(86_400), true); 3]
    );

    // A refusal while the 403 pause runs makes it longer at most: the pause stays of the rule.
    let late = t(87_500);
    coordination
        .pause_host(rb, t(2_000), t(2_060), 60)
        .await
        .unwrap();
    coordination
        .pause_host(rb, t(2_000), late, 86_400)
        .await
        .unwrap();
    assert_eq!(
        pauses(&pg, h).await,
        vec![(Some(late), Some(86_400), true); 3]
    );
    // A pause of 24 h that the relay asked for once the 403 pause is over is its own: no end of the rule takes it.
    let own = t(87_500 + 86_400);
    coordination
        .pause_host(rb, late, own, 86_400)
        .await
        .unwrap();
    assert_eq!(lock.end_403(hu, late).await.unwrap(), 0);
    assert_eq!(
        pauses(&pg, h).await,
        vec![(Some(own), Some(86_400), false); 3]
    );
    assert!(lock.lost().now_or_never().is_none());
}

// Property: end_403 beside the tick of collect, which holds the rows that it wrote until its one commit, takes the rows
// of a host in relay order, so the two never wait for each other: while it waits for the row of the lower id it holds
// no other, and after the commit of the writer both rows have no pause and what the writer wrote. Source of truth: the
// row locks of PostgreSQL, taken here with NOWAIT; the rows read with SQL. The registry row and the status row of the
// lower id are the last of their tables, where a write moves them.
#[tokio::test]
async fn end_403_takes_rows_in_relay_order() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let a = relay(&pg, "wss://two.example.com/a", "active", "up").await;
    let b = relay(&pg, "wss://two.example.com/b", "active", "up").await;
    let h: i32 = pg
        .query_one("SELECT host FROM relay_url WHERE id = $1", &[&a])
        .await
        .unwrap()
        .get(0);
    let hu = u32::try_from(h).unwrap();
    let lock = db.store().census_lock().await.unwrap();
    assert_eq!(lock.pause_403(hu, t(100)).await.unwrap(), 2);
    pg.execute("UPDATE relay_url SET health = 'down' WHERE id = $1", &[&a])
        .await
        .unwrap();
    pg.batch_execute("BEGIN").await.unwrap();
    let wrote = "UPDATE relay_status SET attempts = 7 WHERE relay_url_id = $1";
    pg.execute(wrote, &[&a]).await.unwrap();
    {
        let pid = census_pid(&session(&db).await).await;
        let mut call = pin!(lock.end_403(hu, t(400)));
        until_waiting(&pg, &mut call, |p| p == [pid]).await;
        let next = "SELECT 1 FROM relay_status WHERE relay_url_id = $1 FOR UPDATE NOWAIT";
        pg.execute(next, &[&b])
            .await
            .expect("end_403 holds the row of the higher id");
        pg.execute(wrote, &[&b]).await.unwrap();
        pg.batch_execute("COMMIT").await.unwrap();
        assert_eq!(call.await.unwrap(), 2);
    }
    assert_eq!(pauses(&pg, h).await, vec![(None, None, false); 2]);
    let written = "SELECT count(*) FROM relay_status WHERE attempts = 7";
    let written: i64 = pg.query_one(written, &[]).await.unwrap().get(0);
    assert_eq!(written, 2);
}
