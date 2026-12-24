//! The statements of the admission stage on `wanted` beside the reports of every relay (docs/spec/collect.md#nip77,
//! "What waits for PostgreSQL"; #2507): live collection goes on while PostgreSQL holds them, and no long read of the
//! runner is in front of them.

use bigbrotr_replay::Stall;

use super::asks::live_ends;
use super::neg::{announcers_and_source, hidden, source_reconciled, wanted_rows};
use super::*;

/// Whether a statement that starts with `text` waits for a lock in the database of `db`. `pg_locks` lists the lock as
/// long as the wait lasts; the wait event of `pg_stat_activity` is empty for an instant at each signal.
async fn held_by_lock(db: &TempDb, text: &str) -> bool {
    // The transaction that holds the lock would read the activity of its first look for good.
    db.postgres()
        .batch_execute("SELECT pg_stat_clear_snapshot()")
        .await
        .unwrap();
    db.postgres()
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() \
             AND pid IN (SELECT pid FROM pg_locks WHERE NOT granted) AND starts_with(query, $1))",
            &[&text],
        )
        .await
        .unwrap()
        .get(0)
}

/// Publishes `live` on the relay `source` of `net`, one after the other, each once the one before is acknowledged, then
/// waits for a W above the receive time of the last.
async fn live_goes_on(
    role: &mut Role,
    db: &TempDb,
    (net, i): (&bigbrotr_replay::Handle, usize),
    source: RelayId,
    live: &[Event],
) {
    for e in live {
        net.publish(i, e.clone());
        role.until("a live event acknowledged", || async {
            sightings_of(db, &e.id)
                .await
                .contains(&(source.0, "live".to_owned()))
        })
        .await;
    }
    let last = crate::date::now_ms();
    let acks = role.acks.bulk.clone();
    role.until("a W above the live events", || async {
        acks.borrow().is_some_and(|a| a.w_ms > last)
    })
    .await;
}

// Property: while PostgreSQL holds the insert of the need ids of one NIP-77 relay, the live events of another relay are
// acknowledged, W goes on, and no live session ends; the rows are written once PostgreSQL lets go. The announcer A
// has a need list, which the tap holds until the test holds a lock on `wanted` that lets reads pass and no write; S
// sends 4 live events. Race: the need list is in the stage before the first live event. Source of truth:
// `pg_locks`, which says that the insert still waits after the last event; `sightings`, `sessions FINAL` and
// `wanted`, read with SQL of this test; W of the acknowledged epochs; docs/spec/collect.md#live (a live session that
// is not read for 10 s ends).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_goes_on_while_need_ids_wait() {
    let db = TempDb::new().await;
    let mut events = hidden(&[1; 5]);
    let live = events.split_off(1);
    let (net, relays) = announcers_and_source(&db, events, &[Hostile::AdvertisePopular]).await;
    let (a, s) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        hold_from: vec![(a, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("A's need list held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    source_reconciled(&mut role, &db, s).await;
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE wanted IN SHARE MODE")
        .await
        .unwrap();
    role.release(a);
    role.until("the insert waits", || {
        held_by_lock(&db, "INSERT INTO wanted")
    })
    .await;

    live_goes_on(&mut role, &db, (&net, 1), s, &live).await;
    assert!(held_by_lock(&db, "INSERT INTO wanted").await);
    assert_eq!(
        live_ends(&db, a).await.len() + live_ends(&db, s).await.len(),
        0
    );

    db.postgres().batch_execute("COMMIT").await.unwrap();
    // A serves nothing by id: its third attempt deletes the row, which no attempt can do before the insert.
    role.until("A's session ended with its id unserved", || async {
        november_neg(&db, a).await.is_some_and(|r| r.2 == 1)
    })
    .await;
    role.stop().await;
    assert_eq!(live_ends(&db, a).await.len(), 1, "the clean stop only");
    assert_eq!(live_ends(&db, s).await.len(), 1, "the clean stop only");
}

// Property: as `live_goes_on_while_need_ids_wait`, for the read of the announcers of a body: it waits on a lock on
// `wanted` that lets nothing pass, and the plan step of the runner waits on it too. The tap holds the end of A's first
// body request, so A's session waits on its id; then S sends that event live. Race: the body comes after the lock.
// Once PostgreSQL lets go, A gets its `neg` sighting. Source of truth: as there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_goes_on_while_announcers_wait() {
    let db = TempDb::new().await;
    let mut events = hidden(&[1; 5]);
    let live = events.split_off(1);
    let e = events[0].clone();
    let (net, relays) = announcers_and_source(&db, events, &[Hostile::AdvertisePopular]).await;
    let (a, s) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        hold_fetched: Some((e.id, 1)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of A's body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    source_reconciled(&mut role, &db, s).await;
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE wanted IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    net.publish(1, e.clone());
    let read = "SELECT id, relay FROM wanted WHERE id = ANY($1)";
    role.until("the read of the announcers waits", || {
        held_by_lock(&db, read)
    })
    .await;

    live_goes_on(&mut role, &db, (&net, 1), s, &live).await;
    assert!(held_by_lock(&db, read).await);
    assert_eq!(
        live_ends(&db, a).await.len() + live_ends(&db, s).await.len(),
        0
    );

    db.postgres().batch_execute("COMMIT").await.unwrap();
    role.release(a);
    role.until("A's neg sighting, its row gone", || async {
        wanted_rows(&db, a).await == 0
            && sightings_of(&db, &e.id)
                .await
                .contains(&(a.0, "neg".to_owned()))
    })
    .await;
    role.stop().await;
    assert_eq!(live_ends(&db, a).await.len(), 1, "the clean stop only");
    assert_eq!(live_ends(&db, s).await.len(), 1, "the clean stop only");
}

// Property: a copy of history that waits for no `wanted` row is stored while the two others that ask PostgreSQL wait:
// the runner, in a read of its plan step (that of the sweep or that of the rows of a refetch, by where the lock finds
// it), and the stage, in the insert of A's need ids. The tap holds A's need list and the one copy of the paged relay P
// until the test holds a lock on `wanted` that lets nothing pass. Race: the copy comes once both wait. Source of truth:
// `pg_locks`, which says that both still wait after the copy; `sightings`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_goes_on_while_the_others_wait() {
    let db = TempDb::new().await;
    let (_net, mut asked) =
        announcers_and_source(&db, hidden(&[1; 5]), &[Hostile::AdvertisePopular]).await;
    let a = asked[0].0;
    let e = synthetic(1).remove(0);
    let paged = bigbrotr_replay::Server::spawn(Config {
        corpus: vec![e.clone()],
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    asked.extend(relays(&db, &paged).await);
    let p = asked.last().unwrap().0;
    let wiring = Wiring {
        hold_from: vec![(a, Trigger::Need), (p, Trigger::Copy(e.id))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &asked, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("A's need list and P's copy held", || async {
        let held = &tapped.lock().unwrap().held_from;
        [a, p]
            .iter()
            .all(|of| held.iter().any(|(relay, _)| relay == of))
    })
    .await;
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE wanted IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    // Only the runner reads these columns.
    let (insert, read) = ("INSERT INTO wanted", "SELECT id, relay, at, attempts");
    role.release(a);
    role.until("the insert and a read of the runner wait", || async {
        held_by_lock(&db, insert).await && held_by_lock(&db, read).await
    })
    .await;

    role.release(p);
    role.until("the sighting of P's copy", || async {
        !sightings_of(&db, &e.id).await.is_empty()
    })
    .await;
    assert!(held_by_lock(&db, insert).await && held_by_lock(&db, read).await);
    db.postgres().batch_execute("COMMIT").await.unwrap();
    role.stop().await;
}

/// More than any statement of the runner but the read of the rows of a session with more than 3,000 wanted ids, which
/// has 32 B for each.
const LARGE: u64 = 100_000;

/// A proxy before the PostgreSQL of `db` that holds the first statement above `LARGE`, and the URL through it.
async fn stalled(db: &TempDb) -> (Stall, String) {
    let url = db.postgres_url();
    let (login, rest) = url.split_once('@').expect("BB_TEST_POSTGRES as a URL");
    let (target, name) = rest.split_once('/').unwrap();
    let proxy = Stall::spawn(target.to_owned(), LARGE).await.unwrap();
    let url = format!("{login}@{}/{name}", proxy.addr());
    (proxy, url)
}

// Property: a long read of the runner holds no statement of the stage. A announces 10,500 events of 2023-11 and serves
// none by id; its session ends `ok`, so the runner reads the 10,500 `wanted` rows, and a proxy stops that read. Then S
// sends one of the events live: the stage reads its announcers, and A gets its `neg` sighting and loses its row, while
// the read of the runner still stands. Race: the body comes while the read runs. Source of truth: the proxy, which
// says that the read stands before and after; `sightings` and `wanted`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runner_read_holds_no_statement_of_the_stage() {
    let db = TempDb::new().await;
    let (proxy, url) = stalled(&db).await;
    let events = hidden(&[1; 10_500]);
    let e = events[0].clone();
    let (net, relays) = announcers_and_source(&db, events, &[Hostile::AdvertisePopular]).await;
    let (a, s) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        runner_pg: Some(url),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    role.until("a row for each event", || async {
        wanted_rows(&db, a).await == 10_500
    })
    .await;
    source_reconciled(&mut role, &db, s).await;
    assert!(!proxy.holds());
    role.release(a);
    role.until("the read of the session's rows stands", || async {
        proxy.holds()
    })
    .await;

    net.publish(1, e.clone());
    role.until("A's neg sighting, its row gone", || async {
        wanted_rows(&db, a).await == 10_499
            && sightings_of(&db, &e.id)
                .await
                .contains(&(a.0, "neg".to_owned()))
    })
    .await;
    assert!(proxy.holds());
    proxy.release();
    role.stop().await;
}
