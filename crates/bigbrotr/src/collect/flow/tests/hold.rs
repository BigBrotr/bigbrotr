//! The schema lock of collect while PostgreSQL restarts (docs/spec/collect.md#start-stop-crash, "An upgrade"): the
//! role reaches the PostgreSQL of the tests through a `Front`, which ends its connections and answers new ones as a
//! server that stops and starts.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

/// What a `Front` does with a new connection.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    /// It goes on to PostgreSQL.
    Pass,
    /// Closed in the handshake.
    Closed,
    /// The answer of a server that starts, SQLSTATE 57P03.
    Starting,
    /// It stays open, with no answer.
    Silent,
    /// `Silent` for one connection, then `Pass`.
    SilentOnce,
}

/// A TCP front of the PostgreSQL of a test. Each answer but `Pass` also ends every connection that passed.
struct Front {
    /// The URL of the test database through the front.
    url: String,
    answer: watch::Sender<Answer>,
    refused: Arc<AtomicU64>,
}

impl Front {
    async fn of(db: &TempDb) -> Front {
        let url = db.postgres_url();
        let (login, rest) = url.split_once('@').unwrap();
        let (server, database) = rest.split_once('/').unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("{login}@{}/{database}", listener.local_addr().unwrap());
        let (answer, now) = watch::channel(Answer::Pass);
        let refused = Arc::new(AtomicU64::new(0));
        let (server, count, next) = (server.to_owned(), Arc::clone(&refused), answer.clone());
        tokio::spawn(async move {
            let mut silent = Vec::new();
            while let Ok((client, _)) = listener.accept().await {
                let answer = *now.borrow();
                match answer {
                    Answer::Pass => {
                        tokio::spawn(pass(client, server.clone(), now.clone()));
                        continue;
                    }
                    Answer::Closed => drop(client),
                    Answer::Starting => starting(client).await,
                    Answer::Silent => silent.push(client),
                    Answer::SilentOnce => {
                        silent.push(client);
                        next.send_replace(Answer::Pass);
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        Front {
            url,
            answer,
            refused,
        }
    }

    fn answer(&self, answer: Answer) {
        self.answer.send_replace(answer);
    }

    /// Waits until `n` more connections did not pass.
    async fn refuses(&self, n: u64) {
        let before = self.refused.load(Ordering::SeqCst);
        reached("the connections that did not pass", || async {
            self.refused.load(Ordering::SeqCst) >= before + n
        })
        .await;
    }
}

/// One connection to `server`, until a side ends it or the front no longer passes.
async fn pass(mut client: TcpStream, server: String, mut now: watch::Receiver<Answer>) {
    let mut server = TcpStream::connect(server).await.unwrap();
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
        _ = now.wait_for(|a| *a != Answer::Pass) => {}
    }
}

/// The ErrorResponse of a PostgreSQL that starts, after the startup message of the client.
async fn starting(mut client: TcpStream) {
    let fields = b"SFATAL\0VFATAL\0C57P03\0Mthe database system is starting up\0\0";
    let mut message = vec![b'E'];
    message.extend(u32::try_from(fields.len() + 4).unwrap().to_be_bytes());
    message.extend(fields);
    let _ = client.read(&mut [0; 1024]).await;
    let _ = client.write_all(&message).await;
}

/// The hold of a role on `url`, with the ask that its reads give.
struct Holder {
    schema: Schema,
    store: Arc<Store>,
    asked: oneshot::Receiver<Asked>,
}

impl Holder {
    async fn on(db: &TempDb, url: &str, away: Duration) -> Holder {
        let store = Arc::new(db.store_on("collect", url).await);
        let lock = SchemaLock::shared(&store, ROLE).await.unwrap().unwrap();
        let (ask, asked) = oneshot::channel();
        let mut schema = Schema::new(lock, ask);
        schema.away = away;
        Holder {
            schema,
            store,
            asked,
        }
    }

    /// The end of the take of the lost lock and the read after it, as in the loop of the flow: what the role is asked.
    async fn again(&mut self) -> Result<Asked, TryRecvError> {
        tokio::time::timeout(DEADLINE, self.schema.again(&self.store))
            .await
            .expect("the take did not end in time");
        self.schema.read(&self.store).await;
        self.asked.try_recv()
    }
}

/// The chain on `clock`, as in the role; every month hot.
fn on(clock: &Manual) -> Wiring {
    Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(clock.clone()),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: None,
    }
}

async fn events(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap()
}

// Property: PostgreSQL ends every connection of collect, then closes new ones in the handshake, then answers that it
// starts, as in `docker compose restart postgres`: the role takes the schema lock again on a new connection once it is
// back, and nothing asks it to end. Meanwhile the ticks go on, no `batch` row and no event is written, and the epoch
// sealed then is acknowledged after. Hostile: the two answers. Race: a live event, the end of an epoch and a tick with
// no hold. Restricted: the ClickHouse user `collect`. Sources of truth: pg_locks and pg_stat_activity, the `batch` rows
// and the events by SQL on connections that pass no front.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lock_taken_again_after_refused_connections() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(1),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    let front = Front::of(&db).await;
    let clock = Manual::new(now_ms());
    let mut role = Role::start_on(
        &db,
        &front.url,
        DEADLINE,
        Counter::from(0),
        calm(),
        on(&clock),
    )
    .await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    role.tick(at(0)).await;
    due(&clock).await;
    let first = role.acks.wait_for(Option::is_some).await.unwrap().unwrap();
    let before = shared_holders(&db).await;
    assert_eq!(before.len(), 1, "{before:?}");
    let written = last_batch(&db).await;

    // Only the take asks for a connection now, and it asks for one at a time: each answer is read twice at least.
    front.answer(Answer::Closed);
    front.refuses(3).await;
    front.answer(Answer::Starting);
    front.refuses(3).await;
    net.publish(0, synthetic_at(1, wall_s()).remove(0));
    reached("the live event reaches the actor", || async {
        role.status(relay).live_event_at_ms.is_some()
    })
    .await;
    let sealed = due(&clock).await;
    reached("the epoch sealed with no hold is in flight", || async {
        *role.running.borrow() == Some(at_ms(sealed))
    })
    .await;
    role.tick(at(10)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    assert!(shared_holders(&db).await.is_empty());
    assert_eq!((last_batch(&db).await, events(&db).await), (written, 0));

    front.answer(Answer::Pass);
    taken_again(&db, before[0].0).await;
    tokio::time::timeout(
        DEADLINE,
        role.acks
            .wait_for(|a| a.is_some_and(|a| a.epoch > first.epoch)),
    )
    .await
    .expect("the epoch is not acknowledged after the restart")
    .unwrap();
    role.tick(at(20)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    role.stop().await;
    assert_eq!(events(&db).await, 1);
}

// Property: a PostgreSQL that is away for longer than the limit ends the role, with the limit and the last answer of
// PostgreSQL as the reason (#2164). It is final: PostgreSQL is back, and a tick takes no lock. The epoch sealed with no
// hold is never acknowledged: the role ends its chain. Restricted: a database that takes no connection. Sources of
// truth: the text of PostgreSQL for such a database; pg_locks and the `batch` rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_hold_in_time_exits() {
    let db = TempDb::new().await;
    let clock = Manual::new(now_ms());
    let away = Duration::from_secs(3);
    let mut role = Role::start_on(
        &db,
        &db.postgres_url(),
        away,
        Counter::from(0),
        calm(),
        on(&clock),
    )
    .await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    role.tick(at(0)).await;
    due(&clock).await;
    role.acks.wait_for(Option::is_some).await.unwrap();
    let written = last_batch(&db).await;

    db.allow_connections(false).await;
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    due(&clock).await;
    let asked = tokio::time::timeout(DEADLINE, &mut role.asked).await;
    match asked.expect("no ask in time").unwrap() {
        Asked::Lost(why) => assert!(
            why.starts_with("no hold within 3 s: ")
                && why.contains("is not currently accepting connections"),
            "{why}"
        ),
        asked => panic!("{asked:?}"),
    }
    // As the role.
    role.chain.abort();
    let _ = (&mut role.chain).await;
    db.allow_connections(true).await;
    role.tick(at(10)).await;
    assert!(shared_holders(&db).await.is_empty());
    assert_eq!(last_batch(&db).await, written);
}

// Property: a tick that waits for PostgreSQL does not hold up the take of the lost lock. (1) The lock is taken again
// beside work that never ends. (2) The limit holds beside a tick whose connections stay open with no answer: the role is
// asked to end before that tick is over, and the flow ends with the same reason. Hostile: the silent connections.
// Sources of truth: pg_locks; the end of the tick, which the harness tells and which alone comes no earlier than the
// 30 s of a connect (`CONNECT_TIMEOUT` of the store).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lock_taken_again_beside_a_stuck_tick() {
    let db = TempDb::new().await;
    let front = Front::of(&db).await;
    let mut role = Holder::on(&db, &front.url, DEADLINE).await;
    let before = shared_holders(&db).await;
    front.answer(Answer::Closed);
    tokio::select! {
        () = role.schema.beside(&role.store, std::future::pending()) => panic!("the hold cannot be proven"),
        () = async {
            front.refuses(1).await;
            front.answer(Answer::Pass);
            taken_again(&db, before[0].0).await;
        } => {}
    }

    let db = TempDb::new().await;
    let front = Front::of(&db).await;
    let away = Duration::from_secs(4);
    let clock = Manual::new(now_ms());
    let mut role =
        Role::start_on(&db, &front.url, away, Counter::from(0), calm(), on(&clock)).await;
    let at = UNIX_EPOCH + Duration::from_secs(wall_s());
    role.tick(at).await;
    front.answer(Answer::Silent);
    role.times.send(at + Duration::from_secs(10)).await.unwrap();
    let asked = tokio::select! {
        biased;
        asked = &mut role.asked => asked,
        _ = role.ticked.recv() => panic!("the tick ended first"),
    };
    let why = "no hold within 4 s: postgres: connect: no answer in 2 s";
    assert_eq!(asked, Ok(Asked::Lost(why.into())));
    role.chain.abort();
    drop(role.times);
    let (_, held) = tokio::time::timeout(DEADLINE, role.flow)
        .await
        .expect("the flow did not end in time")
        .unwrap();
    assert_eq!(held.err().as_deref(), Some(why));
}

// Property: a connection that opens and gives no answer costs one try, not the time of the whole take: the front keeps
// it open with no answer, the next try passes, and the role has its hold. The time without PostgreSQL is below the
// 30 s of a connect (`CONNECT_TIMEOUT` of the store). Source of truth: pg_locks; the front, which counts one silent
// connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_connection_costs_one_try() {
    let db = TempDb::new().await;
    let front = Front::of(&db).await;
    let mut role = Holder::on(&db, &front.url, AWAY).await;
    let before = shared_holders(&db).await;
    front.answer(Answer::SilentOnce);
    assert_eq!(role.again().await, Err(TryRecvError::Empty));
    assert_eq!(front.refused.load(Ordering::SeqCst), 1);
    taken_again(&db, before[0].0).await;
}

// Property: a login that PostgreSQL refuses ends the role at once, with the answer of PostgreSQL as the reason, however
// long PostgreSQL may be away. Restricted: a login of the test that loses its right to log in, then its connection.
// Source of truth: the text of PostgreSQL for a role with NOLOGIN; the limit of an hour, which the test does not have.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_login_ends_at_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let user = format!("{}_login", db.name());
    let owner: String = pg
        .query_one("SELECT current_user::text", &[])
        .await
        .unwrap()
        .get(0);
    pg.batch_execute(&format!(
        "CREATE ROLE {user} LOGIN PASSWORD 'login' IN ROLE {owner}"
    ))
    .await
    .unwrap();
    let url = db.postgres_url();
    let (scheme, rest) = url.split_once("://").unwrap();
    let url = format!(
        "{scheme}://{user}:login@{}",
        rest.split_once('@').unwrap().1
    );
    let mut role = Holder::on(&db, &url, Duration::from_secs(3_600)).await;
    pg.batch_execute(&format!("ALTER ROLE {user} NOLOGIN"))
        .await
        .unwrap();
    terminate(&db, shared_holders(&db).await[0].0).await;
    let asked = role.again().await;
    drop(role);
    pg.batch_execute(&format!("DROP ROLE {user}"))
        .await
        .unwrap();
    assert_eq!(
        asked,
        Ok(Asked::Lost(
            format!(
                "the schema lock cannot be taken again: postgres: connect: role \"{user}\" is not permitted to log in"
            )
            .into()
        ))
    );
}

// Property: a `migrate` that comes while collect has no connection. (1) It has the lock in exclusive mode when
// PostgreSQL answers collect again: the role ends after the 2 s of the take, not after the time without PostgreSQL. (2)
// It announced and waits for another role: collect takes the hold through the announcement and is asked to pause, and
// `migrate` applies after collect released it. Race: both orders of the `migrate` and the take. Sources of truth:
// pg_locks and pg_stat_activity; the `migrate` of the store with one file more than this binary; the key of the schema
// lock as #624 names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrate_comes_while_connections_are_refused() {
    let db = TempDb::new().await;
    let front = Front::of(&db).await;
    let mut role = Holder::on(&db, &front.url, Duration::from_secs(3_600)).await;
    front.answer(Answer::Closed);
    let (asked, ()) = tokio::join!(role.again(), async {
        front.refuses(1).await;
        db.postgres()
            .execute("SELECT pg_advisory_lock($1)", &[&SCHEMA_KEY])
            .await
            .unwrap();
        front.answer(Answer::Pass);
    });
    assert_eq!(
        asked,
        Ok(Asked::Lost(
            "no hold within 2 s: another session holds the schema lock in exclusive mode (a migrate applies), or \
             PostgreSQL does not answer"
                .into()
        ))
    );
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();

    let db = TempDb::new().await;
    let front = Front::of(&db).await;
    let mut role = Holder::on(&db, &front.url, DEADLINE).await;
    let census = SchemaLock::shared(db.store(), "census")
        .await
        .unwrap()
        .unwrap();
    front.answer(Answer::Closed);
    let (files, clock) = (ahead(), Manual::new(0));
    let o = ahead_options(&files, &clock);
    let mut run = std::pin::pin!(store_migrations::run(db.store(), &o));
    let (asked, ()) = tokio::join!(role.again(), async {
        front.refuses(1).await;
        tokio::select! {
            r = &mut run => panic!("migrate ended with the lock held: {r:?}"),
            () = announced(&clock) => {}
        }
        front.answer(Answer::Pass);
    });
    assert_eq!(asked, Ok(Asked::Pause(Pause::Migration)));
    assert_eq!(shared_holders(&db).await.len(), 2);
    census.release().await.unwrap();
    role.schema.release().await.unwrap();
    let doc = tokio::time::timeout(DEADLINE, run).await.unwrap().unwrap();
    assert_eq!(doc.applied.len(), 1, "migrate applied after the release");
}
