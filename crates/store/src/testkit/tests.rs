//! What a killed test leaves on the shared engines, and what removes it (docs/spec/code.md#isolation).

use std::time::Duration;

use super::{
    LEFT_AFTER_S, LOCK, Names, TempDb, Whose, clickhouse_client, fresh_name, leftovers, pair,
    remove,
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
/// removes leftovers at its end, so a leftover of a test here is old by the clock of that test only, twice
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

    /// Makes what a killed test of the pair `name` leaves: the pair, the companions with a table, the users of the pair,
    /// and grants of the shared user `reader` on each database.
    async fn leave(&self, name: &str) {
        self.pg(&format!("CREATE DATABASE {name}")).await;
        for database in ["", "_verify", "_piece"].map(|s| format!("{name}{s}")) {
            self.ch(&format!("CREATE DATABASE {database}")).await;
            self.ch(&format!(
                "CREATE TABLE {database}.x (a UInt8) ENGINE = MergeTree ORDER BY a"
            ))
            .await;
            self.ch(&format!("GRANT SELECT ON {database}.* TO reader"))
                .await;
        }
        for role in ["collect", "census", "reader", "reader_public"] {
            self.ch(&format!("CREATE USER {name}_{role} HOST NONE"))
                .await;
            self.ch(&format!("GRANT SELECT ON {name}.* TO {name}_{role}"))
                .await;
        }
    }

    /// What the engines hold under names that start with `name`, sorted.
    async fn holds(&self, name: &str) -> Vec<String> {
        let mut all: Vec<String> = self
            .ch
            .query(
                "SELECT concat('clickhouse ', name) FROM system.databases WHERE startsWith(name, ?) \
                 UNION ALL SELECT concat('user ', name) FROM system.users WHERE startsWith(name, ?) \
                 UNION ALL SELECT concat('grant on ', assumeNotNull(database), ' to ', assumeNotNull(user_name)) \
                 FROM system.grants WHERE startsWith(database, ?)",
            )
            .bind(name)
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
        let mine = |n: &str| names.iter().any(|name| n.starts_with(name));
        let there = Names::read(&self.ch, &self.pg).await.unwrap();
        there.of(mine, mine)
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

// Property: a name is of a test only as a whole. Source of truth: the form of `fresh_name`, the suffixes of the
// databases that `backup verify` and `backup run` make, written by hand here. Hostile: names that differ from one in one
// place only.
#[test]
fn only_a_whole_name_has_a_pair() {
    let name = fresh_name();
    let suffixes = ["", "_verify", "_piece"];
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

// Property: what a killed test left goes once its name is older than `LEFT_AFTER_S`: the pair, its companions, its users, and the
// grants of a shared user on each; also where only a user and a grant are left of a database that is gone. All that
// has another name stays: a pair one second younger, and a name that only starts as an old pair. An old pair with a client on its
// PostgreSQL database stays until that client ends. Race: two processes at once, each on its own connection, both end
// with no error; so does one that read the names before the other removed them. Source of truth: the system tables of both engines, read by the names that this test made.
#[tokio::test]
async fn left_pairs_go() {
    let db = TempDb::unmigrated().await;
    let (a, b) = (Admin::of(&db).await, Admin::of(&db).await);
    let (left, gone, at_work, new) = (a.old_name(), a.old_name(), a.old_name(), a.new_name());
    let near = format!("{left}_keep");
    tokio::join!(a.leave(&left), a.leave(&at_work), a.leave(&new));
    a.ch(&format!("CREATE USER {gone}_reader HOST NONE")).await;
    a.ch(&format!("GRANT SELECT ON {gone}.* TO reader")).await;
    a.ch(&format!("CREATE DATABASE {near}")).await;
    a.ch(&format!("CREATE USER {near} HOST NONE")).await;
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
    assert_eq!((whole.len(), whole_new.len()), (15, 15), "{whole:?}");

    let all = [&*left, &gone, &at_work, &new];
    let before = b.read(&[&left, &gone]).await;
    let before = before.of(|d| d != near, |u| u != near);
    tokio::join!(a.step(&all), b.step(&all));
    let near_only = tokio::time::timeout(HANG, async {
        loop {
            let holds = a.holds(&left).await;
            if holds.len() <= 4 && a.holds(&gone).await.is_empty() {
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
        remove(name, &db.ch_admin, Some(&db.pg_admin))
            .await
            .unwrap();
    }
    assert_eq!(
        near_only.expect("the leftovers go"),
        [
            format!("clickhouse {near}"),
            format!("grant on {near} to reader"),
            format!("postgres {near}"),
            format!("user {near}"),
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
    let admin = Admin::of(&db).await;
    let (refused, other) = (admin.old_name(), admin.old_name());
    let both = [&*refused, &other];
    tokio::join!(admin.leave(&refused), admin.leave(&other));
    let limited = format!("{}_limited", db.name());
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
    let e = user.ch.query(&format!("DROP DATABASE {refused}_piece"));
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

// Property: every test removes leftovers at its end: a pair that is dropped removes an old one, and a pair that is made
// at the same time is whole. Source of truth: the system tables of both engines, and the ledger of the new pair.
#[tokio::test]
async fn each_test_removes_leftovers() {
    let db = TempDb::unmigrated().await;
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
    let admin = Admin::of(&probe).await;
    let mut db = TempDb::unmigrated_on(probe.pg_url.clone()).await;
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
