//! The statements of the admission stage on `wanted` beside the reports of every relay (docs/spec/collect.md#nip77,
//! "What waits for PostgreSQL"; #2507): live collection goes on while PostgreSQL holds them, and no long read of the
//! runner is in front of them.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::asks::live_ends;
use super::neg::{announcers_and_source, hidden, source_reconciled, wanted_rows};
use super::*;

/// Whether a statement that starts with `text` waits for a lock in the database of `db`.
async fn held_by_lock(db: &TempDb, text: &str) -> bool {
    // The transaction that holds the lock would read the activity of its first look for good.
    db.postgres()
        .batch_execute("SELECT pg_stat_clear_snapshot()")
        .await
        .unwrap();
    db.postgres()
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND starts_with(query, $1))",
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
    let acks = role.acks.clone();
    role.until("a W above the live events", || async {
        acks.borrow().is_some_and(|a| a.w_ms > last)
    })
    .await;
}

// Property: while PostgreSQL holds the insert of the need ids of one NIP-77 relay, the live events of another relay are
// acknowledged, W goes on, and no live session ends; the rows are written once PostgreSQL lets go. The announcer A
// has a need list, which the tap holds until the test holds a lock on `wanted` that lets reads pass and no write; S
// sends 4 live events. Race: the need list is in the stage before the first live event. Source of truth:
// `pg_stat_activity`, which says that the insert still waits after the last event; `sightings`, `sessions FINAL` and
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

/// A TCP proxy to the PostgreSQL of the tests. The first statement of a client above `LARGE` bytes stops in it, with
/// all that the client sends after, until the test lets it pass.
struct Proxy {
    url: String,
    /// A statement stopped.
    stopped: watch::Receiver<bool>,
    pass: watch::Sender<bool>,
}

/// More than any statement of the runner but the read of the rows of a session with more than 3,000 wanted ids, which
/// has 32 B for each.
const LARGE: usize = 100_000;

impl Proxy {
    async fn to(db: &TempDb) -> Proxy {
        let url = db.postgres_url();
        let (login, rest) = url.split_once('@').expect("BB_TEST_POSTGRES as a URL");
        let (target, name) = rest.split_once('/').unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = watch::channel(false);
        let (pass, passes) = watch::channel(false);
        let (target, url) = (target.to_owned(), format!("{login}@{addr}/{name}"));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(&target).await.unwrap();
                let (mut from_client, mut to_client) = client.into_split();
                let (mut from_server, mut to_server) = server.into_split();
                let sent = Arc::new(AtomicU64::new(0));
                let answered = Arc::clone(&sent);
                tokio::spawn(async move {
                    let mut buf = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from_server.read(&mut buf).await {
                        answered.store(0, Ordering::SeqCst);
                        if to_client.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
                let (stop, mut passes) = (stop.clone(), passes.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from_client.read(&mut buf).await {
                        let n64 = u64::try_from(n).unwrap();
                        if sent.fetch_add(n64, Ordering::SeqCst) + n64 > LARGE as u64 {
                            stop.send_replace(true);
                            let _ = passes.wait_for(|p| *p).await;
                        }
                        if to_server.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Proxy { url, stopped, pass }
    }
}

// Property: a long read of the runner holds no statement of the stage. A announces 10,500 events of 2023-11 and serves
// none by id; its session ends `ok`, so the runner reads the 10,500 `wanted` rows, and a proxy stops that read. Then S
// sends one of the events live: the stage reads its announcers, and A gets its `neg` sighting and loses its row, while
// the read of the runner still stands. Race: the body comes while the read runs. Source of truth: the proxy, which
// says that the read stands before and after; `sightings` and `wanted`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runner_read_holds_no_statement_of_the_stage() {
    let db = TempDb::new().await;
    let proxy = Proxy::to(&db).await;
    let events = hidden(&[1; 10_500]);
    let e = events[0].clone();
    let (net, relays) = announcers_and_source(&db, events, &[Hostile::AdvertisePopular]).await;
    let (a, s) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        runner_pg: Some(proxy.url.clone()),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    role.until("a row for each event", || async {
        wanted_rows(&db, a).await == 10_500
    })
    .await;
    source_reconciled(&mut role, &db, s).await;
    assert!(!*proxy.stopped.borrow());
    role.release(a);
    role.until("the read of the session's rows stands", || async {
        *proxy.stopped.borrow()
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
    assert!(!*proxy.pass.borrow());
    proxy.pass.send_replace(true);
    role.stop().await;
}
