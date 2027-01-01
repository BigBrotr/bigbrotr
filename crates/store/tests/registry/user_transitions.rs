//! The user transitions of `relay add`, `relay block` and `relay unblock` (docs/spec/census.md#life-cycle and
//! #registry-writes): PostgreSQL alone, under the URL lock and the row lock, with the time read after both.

use std::future::Future;
use std::pin::pin;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::relay_state::Outcome;
use bigbrotr_core::url::canonical;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::candidate::Status;
use bigbrotr_store::pg::rows::relay_state::{Change, Judged, Judgement};
use bigbrotr_store::registry::{Added, Blocked, Unblocked, Validation, Was};
use bigbrotr_store::testkit::{Manual, TempDb};
use tokio_postgres::Client;

use crate::{
    T0_MS, URL_LOCK, candidate, discovery, id_of, log_of, nip65, registry, relay, rows_of, seeded,
    session, state_of, t, terminate, until_waiting, url,
};

/// The clock of a test at `s` seconds after `T0_MS`.
fn clock(s: i64) -> Manual {
    Manual::new(T0_MS + s * 1_000)
}

fn id(relay: i32) -> RelayId {
    RelayId(u32::try_from(relay).unwrap())
}

/// The candidate of `u` as (discovered_at, discovered_source, last_mentioned_at, attempts, next_attempt_at, status).
async fn candidate_of(
    pg: &Client,
    u: &str,
) -> (
    std::time::SystemTime,
    String,
    std::time::SystemTime,
    i16,
    Option<std::time::SystemTime>,
    String,
) {
    let r = pg
        .query_one(
            "SELECT discovered_at, discovered_source, last_mentioned_at, attempts, next_attempt_at, status \
             FROM candidate WHERE url = $1",
            &[&url(u).as_str()],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5))
}

/// A log row of a user transition or an entry: no round wrote it, and the health after it is unknown.
fn user_row(s: i64, from: Option<&str>, to: &str, reason: &str) -> crate::Logged {
    (
        t(s),
        from.map(str::to_owned),
        to.to_owned(),
        Some("unknown".to_owned()),
        None,
        reason.to_owned(),
        None,
    )
}

// Property: relay add follows docs/spec/census.md#validation ("relay add on a URL that is already in the registry
// changes nothing and prints its state"): a new URL gives a candidate of source operator, an expired and a waiting
// candidate are waiting again, each with next_attempt_at = at + 10 min, its other columns kept, and Candidate carries
// the count of failures that the row holds (2, seeded with SQL); a known and a blocked relay are Known with their state
// and nothing is written. relay_added with Passed enters the relay as CensusLock::validated does: active, unknown, the
// candidate's discovery columns, one validated log row at the time of its clock. Source of truth: the rows read with
// SQL; the 10 min of docs/spec/census.md#validation.
#[tokio::test]
async fn add() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let at = clock(1_000);

    let new = "wss://add.example.com/new";
    assert_eq!(co.relay_add(&url(new), &at).await.unwrap(), Added::New);
    assert_eq!(
        candidate_of(&pg, new).await,
        (
            t(1_000),
            "operator".to_owned(),
            t(1_000),
            0,
            Some(t(1_600)),
            "waiting".to_owned()
        )
    );
    for (u, status, was) in [
        ("wss://add.example.com/expired", "expired", Status::Expired),
        ("wss://add.example.com/waiting", "waiting", Status::Waiting),
    ] {
        candidate(&pg, u, status).await;
        assert_eq!(
            co.relay_add(&url(u), &at).await.unwrap(),
            Added::Candidate { was, attempts: 2 }
        );
        assert_eq!(
            candidate_of(&pg, u).await,
            (
                t(-3_600),
                "nip65".to_owned(),
                t(-60),
                2,
                Some(t(1_600)),
                "waiting".to_owned()
            )
        );
    }
    let known = relay(&pg, "wss://add.example.com/known", "active", "up").await;
    let blocked = relay(&pg, "wss://add.example.com/blocked", "excluded", "unknown").await;
    let before = registry(&pg).await;
    assert_eq!(
        co.relay_add(&url("wss://add.example.com/known"), &at)
            .await
            .unwrap(),
        Added::Known {
            relay: id(known),
            state: RelayState::Active
        }
    );
    assert_eq!(
        co.relay_add(&url("wss://add.example.com/blocked"), &at)
            .await
            .unwrap(),
        Added::Known {
            relay: id(blocked),
            state: RelayState::Excluded
        }
    );
    assert_eq!(registry(&pg).await, before);

    let then = clock(1_005);
    assert!(
        co.relay_added(&url(new), &then, &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(rows_of(&pg, new).await, (1, 0));
    let entered = id_of(&pg, new).await;
    assert_eq!(
        state_of(&pg, entered).await,
        ("active".to_owned(), "unknown".to_owned(), t(1_005), None)
    );
    assert_eq!(
        discovery(&pg, new).await,
        (t(1_000), "operator".to_owned(), None, Some(t(1_000)))
    );
    assert_eq!(
        log_of(&pg, entered).await,
        [user_row(1_005, None, "active", "validated")]
    );
    // A second answer of the same attempt writes nothing.
    let before = registry(&pg).await;
    assert!(
        !co.relay_added(&url(new), &then, &Validation::Passed)
            .await
            .unwrap()
    );
    assert_eq!(registry(&pg).await, before);
}

// Property: a URL of a `[collect] relays` list enters the registry as a user transition (docs/spec/census.md#scope):
// `active`, health unknown, and one log row of the round 0 reason `listed` (docs/spec/data.md#relays) at its
// `state_at`, also when a candidate of the URL gives way. The same URL again, and a URL whose relay is there, write no
// log row and keep the state. Source of truth: the rows read with SQL, and the reasons of round 0 that data.md lists.
#[tokio::test]
async fn listed_url_enters_with_its_log_row() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let listed = |at, reason: &str| -> crate::Logged {
        (
            at,
            None,
            "active".to_owned(),
            Some("unknown".to_owned()),
            None,
            reason.to_owned(),
            None,
        )
    };
    for u in [
        "wss://listed.example.com/new",
        "wss://listed.example.com/candidate",
    ] {
        if u.ends_with("candidate") {
            candidate(&pg, u, "expired").await;
        }
        let entered = db.store().relay_id(&url(u), "operator").await.unwrap();
        let entered = i32::try_from(entered.0).unwrap();
        assert_eq!(rows_of(&pg, u).await, (1, 0), "{u}");
        let (state, health, state_at, _) = state_of(&pg, entered).await;
        assert_eq!((state.as_str(), health.as_str()), ("active", "unknown"));
        assert_eq!(
            log_of(&pg, entered).await,
            [listed(state_at, "listed")],
            "{u}"
        );
        // The same URL again: its relay, no second row.
        let again = db.store().relay_id(&url(u), "operator").await.unwrap();
        assert_eq!(i32::try_from(again.0).unwrap(), entered);
        assert_eq!(log_of(&pg, entered).await.len(), 1, "{u}");
    }
    let known = "wss://listed.example.com/dormant";
    let dormant = relay(&pg, known, "dormant", "unknown").await;
    let before = registry(&pg).await;
    let got = db.store().relay_id(&url(known), "operator").await.unwrap();
    assert_eq!(i32::try_from(got.0).unwrap(), dormant);
    assert_eq!(registry(&pg).await, before);
    assert_eq!(log_of(&pg, dormant).await, []);
}

// Property: block and unblock follow the life-cycle table of docs/spec/census.md: an active and a dormant relay become
// blocked with health unknown and a relay-block log row from their state; a candidate is removed and a blocked relay
// with its discovery columns takes its place; an unknown URL gets its host and a blocked relay of source operator; a
// relay that is blocked already gets no write. unblock makes the one that was active so again, and each other one dormant
// with recheck_at = now, with the same id and a relay-unblock log row; an unblock of a relay that is not blocked, or of
// an unknown URL, writes nothing. Nothing reaches ClickHouse: a user transition writes PostgreSQL only
// (docs/spec/census.md#registry-writes). Source of truth: the rows read with SQL in both engines.
#[tokio::test]
async fn block_and_unblock() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let active = "wss://blk.example.com/active";
    let dormant = "wss://blk.example.com/dormant";
    let cand = "wss://blk.example.com/candidate";
    let unknown = "wss://new-host.example.org/x";
    let a = relay(&pg, active, "active", "up").await;
    let d = relay(&pg, dormant, "dormant", "unknown").await;
    candidate(&pg, cand, "waiting").await;

    let at = clock(2_000);
    assert_eq!(
        co.relay_block(&url(active), &at).await.unwrap(),
        Blocked {
            relay: id(a),
            was: Was::Relay(RelayState::Active)
        }
    );
    assert_eq!(
        co.relay_block(&url(dormant), &at).await.unwrap(),
        Blocked {
            relay: id(d),
            was: Was::Relay(RelayState::Dormant)
        }
    );
    let c = co.relay_block(&url(cand), &at).await.unwrap();
    assert_eq!(c.was, Was::Candidate);
    let u = co.relay_block(&url(unknown), &at).await.unwrap();
    assert_eq!(u.was, Was::Unknown);
    let (c, u) = (id_of(&pg, cand).await, id_of(&pg, unknown).await);
    assert_eq!(rows_of(&pg, cand).await, (1, 0));
    assert_eq!(discovery(&pg, cand).await, nip65());
    assert_eq!(
        discovery(&pg, unknown).await,
        (t(2_000), "operator".to_owned(), None, None)
    );
    let host: i64 = pg
        .query_one(
            "SELECT count(*) FROM host WHERE name = 'new-host.example.org'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(host, 1);
    for (r, from) in [
        (a, Some("active")),
        (d, Some("dormant")),
        (c, None),
        (u, None),
    ] {
        assert_eq!(
            state_of(&pg, r).await,
            ("excluded".to_owned(), "unknown".to_owned(), t(2_000), None)
        );
        assert_eq!(
            log_of(&pg, r).await,
            [user_row(2_000, from, "excluded", "relay-block")]
        );
    }
    let before = registry(&pg).await;
    assert_eq!(
        co.relay_block(&url(active), &clock(2_100)).await.unwrap(),
        Blocked {
            relay: id(a),
            was: Was::Relay(RelayState::Excluded)
        }
    );
    assert_eq!(registry(&pg).await, before);

    let at = clock(3_000);
    for (u, r, from) in [
        (active, a, Some("active")),
        (dormant, d, Some("dormant")),
        (cand, c, None),
        (unknown, u, None),
    ] {
        let (state, word) = match from {
            Some("active") => (RelayState::Active, "active"),
            _ => (RelayState::Dormant, "dormant"),
        };
        assert_eq!(
            co.relay_unblock(&url(u), &at).await.unwrap(),
            Unblocked::Back(id(r), state)
        );
        let recheck_at = (state == RelayState::Dormant).then_some(t(3_000));
        assert_eq!(
            state_of(&pg, r).await,
            (word.to_owned(), "unknown".to_owned(), t(3_000), recheck_at)
        );
        assert_eq!(
            log_of(&pg, r).await,
            [
                user_row(2_000, from, "excluded", "relay-block"),
                user_row(3_000, Some("excluded"), word, "relay-unblock")
            ]
        );
    }
    let before = registry(&pg).await;
    assert_eq!(
        co.relay_unblock(&url(active), &clock(3_100)).await.unwrap(),
        Unblocked::NotBlocked {
            relay: id(a),
            state: RelayState::Active
        }
    );
    assert_eq!(
        co.relay_unblock(&url("wss://blk.example.com/none"), &clock(3_100))
            .await
            .unwrap(),
        Unblocked::NoRelay
    );
    assert_eq!(registry(&pg).await, before);
    for table in ["relay_state_log", "relay_urls", "hosts"] {
        let n = db
            .clickhouse()
            .query(&format!("SELECT count() FROM {table}"))
            .fetch_one::<u64>()
            .await
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

// Property: a block and an unblock in one millisecond, and a block after the clock went back, are written one after the
// other, 1 ms apart, and the state of the relay is that of the last one. Source of truth: the key (relay, at) of
// relay_state_log (docs/spec/data.md#postgresql) and the rows read with SQL.
#[tokio::test]
async fn two_changes_in_one_millisecond() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let blk = url("wss://blk.example.com/fast");
    let r = relay(&pg, blk.as_str(), "active", "up").await;
    co.relay_block(&blk, &clock(2_000)).await.unwrap();
    co.relay_unblock(&blk, &clock(2_000)).await.unwrap();
    co.relay_block(&blk, &clock(1_000)).await.unwrap();
    let after = |ms| t(2_000) + std::time::Duration::from_millis(ms);
    let rows: Vec<_> = log_of(&pg, r)
        .await
        .into_iter()
        .map(|row| (row.0, row.5))
        .collect();
    let wanted = [(0, "relay-block"), (1, "relay-unblock"), (2, "relay-block")];
    assert_eq!(
        rows,
        wanted.map(|(ms, reason)| (after(ms), reason.to_owned()))
    );
    let blocked = ("excluded".to_owned(), "unknown".to_owned(), after(2), None);
    assert_eq!(state_of(&pg, r).await, blocked);
}

// Property: one URL gives one row in relay or candidate (docs/spec/census.md#registry-writes): a block and an add, a
// block and a seed, and an add and a listed URL (Store::relay_id) of one new URL, each pair at once (both wait on the
// URL lock that the test holds, then race), give one row; an add then the listed URL leaves the relay alone, with
// the candidate's discovery columns, and the listed URL then an add leaves the relay alone and writes nothing. Source
// of truth: the rows read with SQL, the key of the URL lock as docs/spec/data.md#postgresql writes it.
#[tokio::test]
async fn one_row_per_url() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let lock = db.store().census_lock().await.unwrap();
    let at = clock(4_000);

    let u = "wss://pair.example.com/block-add";
    hold(&pg, u).await;
    {
        let v = url(u);
        let mut both = pin!(async { tokio::join!(co.relay_block(&v, &at), co_add(&db, &v, &at)) });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (b, a) = both.await;
        b.unwrap();
        a.unwrap();
    }
    assert_eq!(rows_of(&pg, u).await, (1, 0));

    let u = "wss://pair.example.com/block-seed";
    hold(&pg, u).await;
    {
        let v = url(u);
        let list = [seeded(u)];
        let mut both =
            pin!(async { tokio::join!(co.relay_block(&v, &at), lock.seed(&list, "p1", t(4_000))) });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (b, s) = both.await;
        b.unwrap();
        s.unwrap();
    }
    assert_eq!(rows_of(&pg, u).await, (1, 0));

    let u = "wss://pair.example.com/add-listed";
    hold(&pg, u).await;
    {
        let v = url(u);
        let mut both = pin!(async {
            tokio::join!(co.relay_add(&v, &at), db.store().relay_id(&v, "operator"))
        });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (a, r) = both.await;
        a.unwrap();
        r.unwrap();
    }
    assert_eq!(rows_of(&pg, u).await, (1, 0));

    let u = "wss://pair.example.com/add-then-listed";
    assert_eq!(co.relay_add(&url(u), &at).await.unwrap(), Added::New);
    let listed = db.store().relay_id(&url(u), "operator").await.unwrap();
    assert_eq!(rows_of(&pg, u).await, (1, 0));
    assert_eq!(
        discovery(&pg, u).await,
        (t(4_000), "operator".to_owned(), None, Some(t(4_000)))
    );
    assert_eq!(
        co.relay_add(&url(u), &at).await.unwrap(),
        Added::Known {
            relay: listed,
            state: RelayState::Active
        }
    );

    let u = "wss://pair.example.com/listed-then-add";
    let listed = db.store().relay_id(&url(u), "operator").await.unwrap();
    let before = registry(&pg).await;
    assert_eq!(
        co.relay_add(&url(u), &at).await.unwrap(),
        Added::Known {
            relay: listed,
            state: RelayState::Active
        }
    );
    assert_eq!(registry(&pg).await, before);
    assert_eq!(rows_of(&pg, u).await, (1, 0));
}

/// Takes the URL lock of `u` in an open transaction of `pg`, with the key of docs/spec/data.md#postgresql.
async fn hold(pg: &Client, u: &str) {
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        &[&URL_LOCK, &url(u).as_str()],
    )
    .await
    .unwrap();
}

/// A `relay add` on a Coordination of its own: two transitions at once are two processes.
async fn co_add(
    db: &TempDb,
    u: &bigbrotr_core::url::RelayUrl,
    at: &Manual,
) -> Result<Added, bigbrotr_store::Error> {
    Coordination::connect(&db.postgres_url())
        .await?
        .relay_add(u, at)
        .await
}

/// A round change of `relay` at `s` seconds to `to`, judged from `from`.
fn judged(relay: i32, s: i64, to: (RelayState, Health), from: (RelayState, Health)) -> Judged {
    Judged {
        change: Change {
            relay,
            at: t(s),
            state: to.0,
            health: to.1,
            alias_of: None,
            round_outcome: Some(Outcome::Failed),
            reason: "down-7d".to_owned(),
            round: Some(9),
        },
        from_state: from.0,
        from_health: from.1,
        recheck_at: None,
    }
}

// Property: a judgement and a block of one relay at once never write over each other
// (docs/spec/census.md#registry-writes, "no judgement writes over a relay block, and each from_state of
// relay_state_log is the state that the row held"). A judge that waits on the row lock of relay_block (whose log
// insert waits on a row the test holds) is Stale and writes nothing. A relay_block that waits on a judge (whose log
// insert waits likewise) logs the judged state as its from_state, at a time read from its clock after the lock: the
// test moves the clock past the judged row's time while the block waits. Source of truth: the rows read with SQL, the
// order of the waits in pg_stat_activity.
#[tokio::test]
async fn block_beside_a_judgement() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let lock = db.store().census_lock().await.unwrap();

    // The block holds the row first.
    let first = "wss://beside.example.com/block-first";
    let r = relay(&pg, first, "active", "up").await;
    let at = clock(100);
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason) VALUES ($1, $2, 'active', 'held')",
        &[&r, &t(100)],
    )
    .await
    .unwrap();
    {
        let v = url(first);
        let mut block = pin!(co.relay_block(&v, &at));
        until_waiting(&pg, &mut block, |p| p.len() == 1).await;
        let change = [judged(
            r,
            150,
            (RelayState::Active, Health::Down),
            (RelayState::Active, Health::Up),
        )];
        let mut both = pin!(async { tokio::join!(block.as_mut(), lock.judge(&change)) });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        pg.batch_execute("ROLLBACK").await.unwrap();
        let (blocked, judged) = both.await;
        assert_eq!(blocked.unwrap().was, Was::Relay(RelayState::Active));
        assert_eq!(judged.unwrap(), [Judgement::Stale]);
    }
    assert_eq!(state_of(&pg, r).await.0, "excluded");
    assert_eq!(
        log_of(&pg, r).await,
        [user_row(100, Some("active"), "excluded", "relay-block")]
    );

    // The judge holds the row first; the block's clock is before the judged time until the block waits.
    let second = "wss://beside.example.com/judge-first";
    let s = relay(&pg, second, "active", "down").await;
    let at = clock(150);
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason) VALUES ($1, $2, 'active', 'held')",
        &[&s, &t(200)],
    )
    .await
    .unwrap();
    {
        let change = [judged(
            s,
            200,
            (RelayState::Dormant, Health::Unknown),
            (RelayState::Active, Health::Down),
        )];
        let mut judge = pin!(lock.judge(&change));
        until_waiting(&pg, &mut judge, |p| p.len() == 1).await;
        let v = url(second);
        let mut both = pin!(async { tokio::join!(judge.as_mut(), co.relay_block(&v, &at)) });
        until_waiting(&pg, &mut both, |p| p.len() == 2).await;
        at.set(T0_MS + 250_000);
        pg.batch_execute("ROLLBACK").await.unwrap();
        let (judged, blocked) = both.await;
        assert_eq!(judged.unwrap(), [Judgement::Written]);
        assert_eq!(blocked.unwrap().was, Was::Relay(RelayState::Dormant));
    }
    let logged = log_of(&pg, s).await;
    assert_eq!(logged.len(), 2);
    assert_eq!((logged[0].0, logged[0].2.as_str()), (t(200), "dormant"));
    assert_eq!(
        logged[1],
        user_row(250, Some("dormant"), "excluded", "relay-block")
    );
}

/// Runs `call` while the test holds `lock_sql` in an open transaction: the call waits on it; its backend is ended
/// there; the call runs again on a new connection and waits again, and then the rows are still `before`; the test
/// frees the lock and the call ends.
async fn killed_once<T: std::fmt::Debug>(
    pg: &Client,
    lock_sql: &str,
    call: impl Future<Output = T>,
    before: &[Vec<String>],
) -> T {
    pg.batch_execute(&format!("BEGIN; {lock_sql}"))
        .await
        .unwrap();
    let mut call = pin!(call);
    let first = until_waiting(pg, &mut call, |p| p.len() == 1).await;
    terminate(pg, first[0]).await;
    until_waiting(pg, &mut call, |p| p.len() == 1 && p != first).await;
    assert_eq!(registry(pg).await, before);
    pg.batch_execute("ROLLBACK").await.unwrap();
    call.await
}

// Property: hostile and restricted inputs (docs/spec/census.md#url-rules and #registry-writes). A URL that the URL
// rules refuse never reaches a door: each door takes a RelayUrl, which only core::url::canonical makes, and canonical
// refuses it before any call. A block keeps secret_path (R11), of a relay and of a new URL with a secret path. A
// backend killed between the statements of relay_add, relay_added, relay_block and relay_unblock leaves the rows as
// they were; the transaction runs again on a new connection and then ends once. Source of truth: the rules R2, R5 and
// R10 of docs/spec/census.md#url-rules, the rows dumped with SQL.
#[tokio::test]
async fn hostile_and_restricted() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let before = registry(&pg).await;
    for refused in [
        "https://web.example.com",
        "wss://user@x.example.com",
        "wss://localhost",
        "wss://127.0.0.1",
    ] {
        assert!(canonical(refused).is_err(), "{refused}");
    }
    assert_eq!(registry(&pg).await, before);

    let at = clock(5_000);
    let secret = "wss://nwc.example.com/0123456789abcdef0123456789abcdef";
    assert!(url(secret).secret_path());
    let r = relay(&pg, secret, "active", "up").await;
    let fresh = "wss://nwc.example.com/fedcba9876543210fedcba9876543210";
    co.relay_block(&url(secret), &at).await.unwrap();
    co.relay_block(&url(fresh), &at).await.unwrap();
    co.relay_unblock(&url(secret), &clock(5_001)).await.unwrap();
    for u in [secret, fresh] {
        let kept: bool = pg
            .query_one(
                "SELECT secret_path FROM relay_url WHERE url = $1",
                &[&url(u).as_str()],
            )
            .await
            .unwrap()
            .get(0);
        assert!(kept, "{u}");
    }

    let blocked = relay(&pg, "wss://kill.example.com/block", "active", "up").await;
    let before = registry(&pg).await;
    let v = url("wss://kill.example.com/block");
    let done = killed_once(
        &pg,
        "LOCK TABLE relay_state_log IN EXCLUSIVE MODE",
        co.relay_block(&v, &at),
        &before,
    )
    .await;
    assert_eq!(
        done.unwrap(),
        Blocked {
            relay: id(blocked),
            was: Was::Relay(RelayState::Active)
        }
    );

    let before = registry(&pg).await;
    let done = killed_once(
        &pg,
        "LOCK TABLE relay_state_log IN EXCLUSIVE MODE",
        co.relay_unblock(&v, &clock(5_002)),
        &before,
    )
    .await;
    assert_eq!(
        done.unwrap(),
        Unblocked::Back(id(blocked), RelayState::Active)
    );

    let added = url("wss://kill.example.com/add");
    let before = registry(&pg).await;
    let done = killed_once(
        &pg,
        "LOCK TABLE candidate IN EXCLUSIVE MODE",
        co.relay_add(&added, &at),
        &before,
    )
    .await;
    assert_eq!(done.unwrap(), Added::New);

    let before = registry(&pg).await;
    let done = killed_once(
        &pg,
        "LOCK TABLE relay_state_log IN EXCLUSIVE MODE",
        co.relay_added(&added, &at, &Validation::Passed),
        &before,
    )
    .await;
    assert!(done.unwrap());
    assert_eq!(rows_of(&pg, "wss://kill.example.com/add").await, (1, 0));
    assert_eq!(state_of(&pg, r).await.0, "active");
}
