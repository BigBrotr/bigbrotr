//! What a killed test leaves on the shared engines, and what removes it (docs/spec/code.md#isolation).

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures_util::future::join_all;

use super::{
    LEFT_AFTER_S, LOCK, NUMBERS, Names, Number, TempDb, Whose, clickhouse_admin, clickhouse_client,
    fresh_name, leftovers, pair, postgres_url, prefix, remove,
};

/// A guard against a hang only: every wait of these tests ends on a fact long before it.
const HANG: Duration = Duration::from_secs(300);

/// `fresh_name` with the stamp `unix`.
fn name_at(unix: u64) -> String {
    let new = fresh_name();
    let (_, random) = new.rsplit_once('_').unwrap();
    format!("t_{unix}_{random}")
}

/// The admin connections of a test, as the drop of a `TempDb` opens them, and its clock. Every test on these engines
/// removes leftovers at its end, so a leftover pair of a test here is old by the clock of that test only, twice
/// `LEFT_AFTER_S` ahead: for every other process it is new.
struct Admin {
    ch: clickhouse::Client,
    pg: tokio_postgres::Client,
    now_s: u64,
}

impl Admin {
    async fn of(db: &TempDb) -> Admin {
        let (pg, connection) = db.pg_admin.connect(tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(connection);
        let made: u64 = db.name().split('_').nth(1).unwrap().parse().unwrap();
        Admin {
            ch: clickhouse_client(&db.ch_admin),
            pg,
            now_s: made + 2 * LEFT_AFTER_S,
        }
    }

    /// The name of a pair that is a leftover by this clock, by one second.
    fn old_name(&self) -> String {
        name_at(self.now_s - LEFT_AFTER_S - 1)
    }

    /// The name of the oldest pair that is no leftover by this clock.
    fn new_name(&self) -> String {
        name_at(self.now_s - LEFT_AFTER_S)
    }

    async fn ch(&self, sql: &str) {
        let done = self.ch.query_raw(sql).execute().await;
        done.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn pg(&self, sql: &str) {
        let done = self.pg.batch_execute(sql).await;
        done.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// Makes what a killed test of the pair `name` leaves: the pair, the companions with a table, and grants of the
    /// shared user `reader` (`TempDb::real_user`) on each database.
    async fn leave(&self, name: &str) {
        self.pg(&format!("CREATE DATABASE {name}")).await;
        for database in ["", "_verify", "_seeds"].map(|s| format!("{name}{s}")) {
            self.ch(&format!("CREATE DATABASE {database}")).await;
            self.ch(&format!(
                "CREATE TABLE {database}.x (a UInt8) ENGINE = MergeTree ORDER BY a"
            ))
            .await;
            self.ch(&format!("GRANT SELECT ON {database}.* TO reader"))
                .await;
        }
    }

    /// What the engines hold under names that start with `name`, sorted.
    async fn holds(&self, name: &str) -> Vec<String> {
        let mut all: Vec<String> = self
            .ch
            .query(
                "SELECT concat('clickhouse ', name) FROM system.databases WHERE startsWith(name, ?) \
                 UNION ALL SELECT concat('grant on ', assumeNotNull(database), ' to ', assumeNotNull(user_name)) \
                 FROM system.grants WHERE startsWith(database, ?)",
            )
            .bind(name)
            .bind(name)
            .fetch_all()
            .await
            .unwrap();
        let rows = self
            .pg
            .query(
                "SELECT 'postgres ' || datname FROM pg_database WHERE starts_with(datname, $1)",
                &[&name],
            )
            .await
            .unwrap();
        all.extend(rows.iter().map(|r| r.get::<_, String>(0)));
        all.sort();
        all
    }

    /// What the drop of a `TempDb` reads, of `names` only.
    async fn read(&self, names: &[&str]) -> Names {
        let there = Names::read(&self.ch, &self.pg).await.unwrap();
        there.of(|n| names.iter().any(|name| n.starts_with(name)))
    }

    /// One removal of leftovers as every test does it at its end, on those of `names` only.
    async fn step(&self, names: &[&str]) {
        let there = self.read(names).await;
        leftovers(&there, &self.ch, &self.pg, self.now_s)
            .await
            .unwrap();
        // The lock is of the session: a test ends its own here.
        self.pg("SELECT pg_advisory_unlock_all()").await;
    }

    /// Steps until nothing of `name` is left: another process can hold the lock at any one of them.
    async fn until_gone(&self, names: &[&str], name: &str) {
        let gone = async {
            while !self.holds(name).await.is_empty() {
                self.step(names).await;
            }
        };
        tokio::time::timeout(HANG, gone)
            .await
            .unwrap_or_else(|_| panic!("{name} is left"));
    }
}

// Property: a name is of a test only as a whole. Source of truth: the form of `fresh_name`, the suffix of the database
// that `backup verify` makes, written by hand here. Hostile: names that differ from one in one place only.
#[test]
fn only_a_whole_name_has_a_pair() {
    let name = fresh_name();
    let suffixes = ["", "_verify"];
    for suffix in suffixes {
        assert_eq!(pair(&format!("{name}{suffix}"), &suffixes), Some(&*name));
    }
    assert_eq!(
        pair("t_1797940000_1a2b", &suffixes),
        Some("t_1797940000_1a2b")
    );
    for other in [
        "",
        "bigbrotr",
        "bigbrotr_verify",
        "default",
        "system",
        "t_",
        "t_1797940000",
        "t_1797940000_",
        "t_1797940000__verify",
        "t_1797940000_verify",
        "t_1797940000_1a2B",
        "t_1797940000_1a2g",
        "t_1797940000_1a2b_",
        "t_1797940000_1a2b_verify2",
        "t_1797940000_1a2b_verify_piece",
        "t_1797940000_1a2b_census",
        "t_1797940000_1a2b\n",
        "t_1797940000_1a2b ",
        " t_1797940000_1a2b",
        "xt_1797940000_1a2b",
        "T_1797940000_1a2b",
        "t_179794000_1a2b",
        "t_17979400000_1a2b",
        "t_-797940000_1a2b",
        "t_1797940000_1a2b_1a2b",
        "t_\u{0661}797940000_1a2b",
    ] {
        assert_eq!(pair(other, &suffixes), None, "{other:?}");
    }
}

// Property: what a killed test left goes once its name is older than `LEFT_AFTER_S`: the pair, its companions, and the
// grants of a shared user on each; also where only a grant is left of a database that is gone. All that
// has another name stays: a pair one second younger, and a name that only starts as an old pair. An old pair with a client on its
// PostgreSQL database stays until that client ends. Race: two processes at once, each on its own connection, both end
// with no error; so does one that read the names before the other removed them. Source of truth: the system tables of both engines, read by the names that this test made.
#[tokio::test]
async fn left_pairs_go() {
    let db = TempDb::unmigrated().await;
    db.real_user("reader").await;
    let (a, b) = (Admin::of(&db).await, Admin::of(&db).await);
    let (left, gone, at_work, new) = (a.old_name(), a.old_name(), a.old_name(), a.new_name());
    let near = format!("{left}_keep");
    tokio::join!(a.leave(&left), a.leave(&at_work), a.leave(&new));
    a.ch(&format!("GRANT SELECT ON {gone}.* TO reader")).await;
    a.ch(&format!("CREATE DATABASE {near}")).await;
    a.ch(&format!("GRANT SELECT ON {near}.* TO reader")).await;
    a.pg(&format!("CREATE DATABASE {near}")).await;
    let mut config = db.pg_admin.clone();
    let (client, connection) = config
        .dbname(&at_work)
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let (whole, whole_new) = (a.holds(&at_work).await, a.holds(&new).await);
    assert_eq!((whole.len(), whole_new.len()), (7, 7), "{whole:?}");

    let all = [&*left, &gone, &at_work, &new];
    let before = b.read(&[&left, &gone]).await;
    let before = before.of(|d| d != near);
    tokio::join!(a.step(&all), b.step(&all));
    let near_only = tokio::time::timeout(HANG, async {
        loop {
            let holds = a.holds(&left).await;
            if holds.len() <= 3 && a.holds(&gone).await.is_empty() {
                return holds;
            }
            tokio::join!(a.step(&all), b.step(&all));
        }
    })
    .await;
    let stay = (a.holds(&at_work).await, a.holds(&new).await);
    let late = before.remove(&b.ch, &b.pg, Whose::Left).await;

    drop(client);
    let _ = connection.await;
    a.until_gone(&all, &at_work).await;
    for name in [&near, &new] {
        remove(name, None, Some(&db.ch_admin), Some(&db.pg_admin))
            .await
            .unwrap();
    }
    assert_eq!(
        near_only.expect("the leftovers go"),
        [
            format!("clickhouse {near}"),
            format!("grant on {near} to reader"),
            format!("postgres {near}"),
        ]
    );
    assert_eq!(stay, (whole, whole_new));
    assert_eq!(late, Ok(()));
}

// Property: a leftover that an engine refuses to drop fails nothing and keeps no other: the step ends with no error and
// removes the pair beside it, and a later step with the right finishes a removal that stopped half way. Restricted:
// a ClickHouse user with no right to drop, and a PostgreSQL database that no role may drop (`IS_TEMPLATE`). Source of
// truth: the refusal of each engine, asked for by hand, and the system tables of both.
#[tokio::test]
async fn refused_leftover_fails_nothing() {
    let db = TempDb::unmigrated().await;
    db.real_user("reader").await;
    let admin = Admin::of(&db).await;
    let (refused, other) = (admin.old_name(), admin.old_name());
    let both = [&*refused, &other];
    tokio::join!(admin.leave(&refused), admin.leave(&other));
    let limited = db.own("limited");
    let password = db.clickhouse_password();
    admin
        .ch(&format!(
            "CREATE USER {limited} IDENTIFIED WITH sha256_password BY '{password}'"
        ))
        .await;
    admin
        .ch(&format!("GRANT SHOW, SELECT ON *.* TO {limited}"))
        .await;
    let user = Admin {
        ch: db.clickhouse_as(&limited),
        ..Admin::of(&db).await
    };
    let e = user.ch.query(&format!("DROP DATABASE {refused}_verify"));
    let e = e.execute().await.unwrap_err().to_string();
    assert!(e.contains("ACCESS_DENIED"), "{e}");
    let template = |on: bool| format!("ALTER DATABASE {refused} IS_TEMPLATE {on}");
    admin.pg(&template(true)).await;
    let sql = format!("DROP DATABASE {refused}");
    let e = admin.pg.batch_execute(&sql).await.unwrap_err();
    let e = e.as_db_error().unwrap().message().to_owned();
    assert!(e.contains("template database"), "{e}");

    let whole = admin.holds(&refused).await;
    admin.until_gone(&both, &other).await;
    let after = admin.holds(&refused).await;
    admin.pg(&template(false)).await;
    let half = tokio::time::timeout(HANG, async {
        while admin.holds(&refused).await.len() == whole.len() {
            user.step(&both).await;
        }
        admin.holds(&refused).await
    })
    .await;
    admin.until_gone(&both, &refused).await;
    assert_eq!(after, whole);
    let rest = whole.iter().filter(|n| !n.starts_with("postgres"));
    assert!(half.expect("the step ends").iter().eq(rest));
}

// The marker of a process that `Process::start` made, with its place for the test.
const HOLDS: &str = "BB_TESTKIT_HOLDS";

/// Another process of this binary that has a pair with users, as a test of nextest has. Its end is SIGKILL.
struct Process {
    child: Child,
    /// Its database and its number.
    name: String,
    n: i32,
}

impl Process {
    /// In the process that `start` made, the test never goes past this call: it makes a pair and a reader, by hand a
    /// user, a profile and a grant that no pair has, prints its number, and stays until it is killed.
    async fn stay() {
        if std::env::var_os(HOLDS).is_none() {
            return;
        }
        let db = TempDb::new().await;
        db.reader().await;
        let by_hand = db.own("by_hand");
        for sql in [
            format!("CREATE USER {by_hand} HOST NONE"),
            format!("CREATE SETTINGS PROFILE {by_hand}"),
            format!("GRANT SELECT ON system.one TO {}", db.user("collect")),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let n = db.number.as_ref().unwrap().n;
        writeln!(std::io::stdout(), "\nholds {n} {}", db.name()).unwrap();
        std::future::pending::<()>().await;
    }

    /// Starts `test` of this module, whose first line is `stay`, in a process of its own.
    async fn start(test: &str) -> Process {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg(format!("testkit::tests::{test}"))
            .env(HOLDS, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut process = Process {
            child,
            name: String::new(),
            n: 0,
        };
        let said = tokio::task::spawn_blocking(move || {
            let mut lines = lines.map(Result::unwrap);
            lines.find_map(|line| line.strip_prefix("holds ").map(str::to_owned))
        });
        let said = said.await.unwrap();
        let said = said.expect("the process ended before it had its pair");
        let (n, name) = said.split_once(' ').unwrap();
        (process.n, process.name) = (n.parse().unwrap(), name.to_owned());
        process
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Removes the pair `name` of a killed `Process`, which would stay for `LEFT_AFTER_S`.
async fn remove_left(name: &str) {
    let pg = postgres_url().parse().unwrap();
    let removed = remove(name, None, Some(&clickhouse_admin()), Some(&pg)).await;
    removed.unwrap();
}

/// The users and the profiles of the number `n` by name, with the id of each: the next test makes others of the same
/// name.
async fn users(ch: &clickhouse::Client, n: i32) -> Vec<(String, String)> {
    let all = ch.query(
        "SELECT name, toString(id) FROM system.users WHERE startsWith(name, ?) \
         UNION ALL SELECT name, toString(id) FROM system.settings_profiles WHERE startsWith(name, ?)",
    );
    let all = all.bind(prefix(n)).bind(prefix(n)).fetch_all();
    let mut all: Vec<(String, String)> = all.await.unwrap();
    all.sort();
    all
}

/// A client of the shared PostgreSQL, in the database that has the locks of the numbers.
async fn shared_postgres() -> tokio_postgres::Client {
    let shared: tokio_postgres::Config = postgres_url().parse().unwrap();
    let (pg, connection) = shared.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    pg
}

/// Takes the number `n` as a new pair does, once no other test holds it: one that starts in between can be first.
async fn take(ch: &clickhouse::Client, n: i32) -> Number {
    let pg = shared_postgres().await;
    let taken = async {
        loop {
            for f in ["pg_advisory_lock", "pg_advisory_unlock"] {
                let sql = format!("SELECT {f}({NUMBERS}, {n})");
                pg.batch_execute(&sql).await.unwrap();
            }
            let number = Number::take(ch, n - 1).await;
            if number.n == n {
                return number;
            }
        }
    };
    let taken = tokio::time::timeout(HANG, taken).await;
    taken.unwrap_or_else(|_| panic!("the number {n} never comes back"))
}

// Property: no two tests hold one number, in two processes or in one, however close together they start. Source of
// truth: the numbers that they say, and `pg_locks`, which shows one session for each. Race: two processes and 8 sessions
// of this one take a number at the same time.
#[tokio::test]
async fn no_two_tests_hold_one_number() {
    const TEST: &str = "no_two_tests_hold_one_number";
    Process::stay().await;
    let ch = clickhouse_client(&clickhouse_admin());
    let (a, b, here) = tokio::join!(
        Process::start(TEST),
        Process::start(TEST),
        join_all((0..8).map(|_| Number::take(&ch, 0)))
    );
    let mut all: Vec<i32> = here.iter().map(|number| number.n).collect();
    all.extend([a.n, b.n]);
    let distinct: BTreeSet<i32> = all.iter().copied().collect();
    assert_eq!(distinct.len(), 10, "{all:?}");
    let pg = shared_postgres().await;
    let holders: i64 = pg
        .query_one(
            "SELECT count(DISTINCT pid) FROM pg_locks WHERE locktype = 'advisory' AND granted \
             AND classid::int = $1 AND objid::int = ANY($2)",
            &[&NUMBERS, &all],
        )
        .await
        .unwrap()
        .get(0);
    let names = [a.name.clone(), b.name.clone()];
    drop((a, b));
    for name in names {
        remove_left(&name).await;
    }
    assert_eq!(holders, 10);
}

// Property: a killed test gives its number back, and the next one that takes it finds no user, no profile and no grant
// of it, also none that the test made by hand. Source of truth: SIGKILL, which lets the process do nothing more; the
// system tables of ClickHouse before and after.
#[tokio::test]
async fn a_killed_test_gives_its_number_back() {
    Process::stay().await;
    let ch = clickhouse_client(&clickhouse_admin());
    let killed = Process::start("a_killed_test_gives_its_number_back").await;
    let (n, name) = (killed.n, killed.name.clone());
    let made = users(&ch, n).await;
    let of = [
        "bb_reader",
        "bb_reader_modes",
        "by_hand",
        "by_hand",
        "census",
        "collect",
        "reader",
    ];
    let names: Vec<&str> = made.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, of.map(|what| format!("{}{what}", prefix(n))));
    drop(killed);

    let next = take(&ch, n).await;
    assert_eq!(users(&ch, n).await, []);
    let grants: Vec<String> = ch
        .query("SELECT DISTINCT assumeNotNull(user_name) FROM system.grants WHERE database = ? ORDER BY 1")
        .bind(&name)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(grants, ["canon_loader"]);
    drop(next);
    remove_left(&name).await;
}

// Property: a number whose user still runs a statement is not given to the next test, whose reader has all its query
// slots; it comes back when the statement ends. The number is let go with its user there, as a killed test lets it go.
// Source of truth: `system.processes`, and the numbers that the takes give.
#[tokio::test]
async fn a_number_at_work_is_passed_over() {
    let ch = clickhouse_client(&clickhouse_admin());
    let number = Number::take(&ch, 0).await;
    let (n, user) = (number.n, format!("{}busy", prefix(number.n)));
    let sql = format!("CREATE USER {user} IDENTIFIED WITH no_password");
    ch.query(&sql).execute().await.unwrap();
    let busy = ch.clone().with_user(&user).with_password("");
    let query = tokio::spawn(async move {
        busy.query("SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100")
            .execute()
            .await
    });
    let runs = format!("SELECT count() FROM system.processes WHERE user = '{user}'");
    while ch.query(&runs).fetch_one::<u64>().await.unwrap() == 0 {
        assert!(!query.is_finished(), "the query ended before it ran");
    }
    drop(number);
    let mut passed = Vec::new();
    for _ in 0..3 {
        passed.push(Number::take(&ch, n - 1).await.n);
    }
    let sql = format!("KILL QUERY WHERE user = '{user}' SYNC");
    ch.query(&sql).execute().await.unwrap();
    assert!(query.await.unwrap().is_err());
    assert!(passed.iter().all(|other| *other > n), "{n}: {passed:?}");
    take(&ch, n).await;
}

// Property: the users that a killed test left go at the end of any other test, whatever their age, and those of a test
// that runs stay. Source of truth: `system.users`, by the id of each user. The first number is let go with its users
// there, as a killed test lets it go; the pair that stays holds the other one.
#[tokio::test]
async fn left_users_go() {
    let db = TempDb::new().await;
    let admin = Admin::of(&db).await;
    let n = db.number.as_ref().unwrap().n;
    let stay = users(&admin.ch, n).await;
    assert_eq!(stay.len(), 2, "{stay:?}");
    let killed = Number::take(&admin.ch, 0).await;
    let (left, of_left) = (killed.n, prefix(killed.n));
    for role in ["collect", "reader"] {
        admin
            .ch(&format!("CREATE USER {of_left}{role} HOST NONE"))
            .await;
        admin
            .ch(&format!(
                "GRANT SELECT ON {}.* TO {of_left}{role}",
                db.name()
            ))
            .await;
    }
    let made = users(&admin.ch, left).await;
    // While its test holds the number, no other takes the users away.
    let there = Names::read(&admin.ch, &admin.pg).await.unwrap();
    assert!(!there.left.contains(&left) && !there.left.contains(&n));
    drop(killed);
    let step = async |left: BTreeSet<i32>| {
        let there = Names {
            left,
            ..there.of(|_| false)
        };
        leftovers(&there, &admin.ch, &admin.pg, admin.now_s)
            .await
            .unwrap();
        // The lock is of the session: a test ends its own here.
        admin.pg("SELECT pg_advisory_unlock_all()").await;
    };
    let gone = async {
        while users(&admin.ch, left)
            .await
            .iter()
            .any(|u| made.contains(u))
        {
            step(Names::read(&admin.ch, &admin.pg).await.unwrap().left).await;
        }
    };
    tokio::time::timeout(HANG, gone)
        .await
        .expect("the users go");
    // A test that took its number after the step read who holds one.
    step(BTreeSet::from([n])).await;
    assert_eq!(users(&admin.ch, n).await, stay);
}

// Property: every test removes leftovers at its end: a pair that is dropped removes an old one, and a pair that is made
// at the same time is whole. Source of truth: the system tables of both engines, and the ledger of the new pair.
#[tokio::test]
async fn each_test_removes_leftovers() {
    let db = TempDb::unmigrated().await;
    db.real_user("reader").await;
    let admin = Admin::of(&db).await;
    // This one is old for every process: under the lock none removes it before it is whole.
    let left = name_at(1_000_000_001);
    let lock = |f: &str| format!("SELECT {f}({LOCK})");
    admin.pg(&lock("pg_advisory_lock")).await;
    admin.leave(&left).await;
    admin.pg(&lock("pg_advisory_unlock")).await;
    let drops = tokio::time::timeout(HANG, async {
        while !admin.holds(&left).await.is_empty() {
            let ends = TempDb::unmigrated().await;
            // With no runtime around it the drop waits for the removal. It holds no thread of this runtime: the other
            // task can be in a login, and `DROP DATABASE` of PostgreSQL waits for every login of the server.
            let removal = std::thread::spawn(move || drop(ends));
            let removed = tokio::task::spawn_blocking(move || removal.join()).await;
            removed.unwrap().unwrap();
        }
    });
    let (drops, starts) = tokio::join!(drops, TempDb::new());
    drops.expect("a test that ends removes the leftover");
    let ledger: u64 = starts
        .clickhouse()
        .query("SELECT count() FROM schema_migrations")
        .fetch_one()
        .await
        .unwrap();
    assert!(ledger > 0);
}

// Property: a pair with a PostgreSQL server of its own leaves nothing on the shared ClickHouse, also when that server is
// gone before the pair ends, as when both go at the end of a test. Source of truth: the system tables of ClickHouse. The
// pair is made as `TempDb::on_postgres` makes it, here on the shared server, so its PostgreSQL database stays: this test
// drops it.
#[tokio::test]
async fn own_postgres_goes_first() {
    let probe = TempDb::unmigrated().await;
    probe.real_user("reader").await;
    let admin = Admin::of(&probe).await;
    let mut db = TempDb::unmigrated_on(probe.ch_admin.clone(), probe.pg_url.clone()).await;
    let name = db.name().to_owned();
    admin
        .ch(&format!("GRANT SELECT ON {name}.* TO reader"))
        .await;
    db.pg_admin = "postgres://nobody@127.0.0.1:1/none".parse().unwrap();
    // With no runtime around it the drop waits for the removal.
    std::thread::spawn(move || drop(db)).join().unwrap();
    let left = admin.holds(&name).await;
    admin
        .pg(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await;
    assert_eq!(left, [format!("postgres {name}")]);
}

// Property: an old database with no PostgreSQL side, as a harness of `gates/` makes it, stays while it is in use: while it
// has a part or a SELECT of the last `LEFT_AFTER_S`, and while a query runs in it; then it goes. Source of truth: the system tables of
// ClickHouse. The name is old for every process, so the test holds the lock of the step from the start to the end, and
// the time moves by the clock of the step.
#[tokio::test]
async fn database_in_use_stays() {
    let db = TempDb::unmigrated().await;
    let admin = Admin::of(&db).await;
    let (now, later) = (super::unix_s(), admin.now_s);
    let left = name_at(1_000_000_001);
    let lock = format!("SELECT pg_advisory_lock({LOCK})");
    admin.pg(&lock).await;
    admin.ch(&format!("CREATE DATABASE {left}")).await;
    admin
        .ch(&format!(
            "CREATE TABLE {left}.x (a UInt8) ENGINE = MergeTree ORDER BY a"
        ))
        .await;
    // Read by its name in the text, with no part and from another database: only the query log knows.
    admin.ch(&format!("SELECT a FROM {left}.x")).await;
    admin.ch("SYSTEM FLUSH LOGS query_log").await;
    let whole = admin.holds(&left).await;
    let there = admin.read(&[&left]).await;
    leftovers(&there, &admin.ch, &admin.pg, now).await.unwrap();
    assert_eq!(admin.holds(&left).await, whole);
    admin.ch(&format!("INSERT INTO {left}.x VALUES (1)")).await;

    leftovers(&there, &admin.ch, &admin.pg, now).await.unwrap();
    let new_part = admin.holds(&left).await;

    let id = format!("{left}_query");
    let query = tokio::spawn({
        let ch = admin.ch.clone().with_database(&left);
        let ch = ch.with_setting("query_id", &id);
        async move {
            ch.query("SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100")
                .execute()
                .await
        }
    });
    let runs = format!("SELECT count() FROM system.processes WHERE query_id = '{id}'");
    while admin.ch.query(&runs).fetch_one::<u64>().await.unwrap() == 0 {
        assert!(!query.is_finished(), "the query ended before it ran");
    }
    leftovers(&there, &admin.ch, &admin.pg, later)
        .await
        .unwrap();
    let query_runs = admin.holds(&left).await;
    admin
        .ch(&format!("KILL QUERY WHERE query_id = '{id}' SYNC"))
        .await;
    assert!(query.await.unwrap().is_err());
    leftovers(&there, &admin.ch, &admin.pg, later)
        .await
        .unwrap();
    assert_eq!(admin.holds(&left).await, [""; 0]);
    assert_eq!((new_part, query_runs), (whole.clone(), whole));
}
