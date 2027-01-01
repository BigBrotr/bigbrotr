//! ClickHouse starts with the users, the rights and the limits of `access.sql`, whatever is in its data folder
//! (docs/spec/data.md#access-file, docs/spec/deploy.md#power-loss).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::access::{USERS, fingerprint, xml};
use bigbrotr_store::migrations::{self, Machine, Mode};
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};
use bigbrotr_store::{Error, Store};
use sha2::{Digest, Sha256};

/// 2.39 GB for ClickHouse on 4 cores.
const MACHINE: Machine = Machine {
    clickhouse_share: 2_388_560_138,
    cores: 4,
};

/// The password of `user` in the installation, and in the one before.
fn password(user: &str) -> String {
    format!("{user}-1")
}

fn password_before(user: &str) -> String {
    format!("{user}-0")
}

/// A file of the operator beside it, as docs/spec/deploy.md#own-users has it, with a user whose password is `guest`.
const OF_THE_OPERATOR: &str = "<clickhouse><users><guest>
  <password_sha256_hex>84983c60f7daadc1cb8698621f802c0d9f9a3c3c295c810748fb048115c186ec</password_sha256_hex>
  <networks><ip>::/0</ip></networks>
  <profile>default</profile><quota>default</quota>
  <grants><query>GRANT SELECT ON bb.*</query></grants>
</guest></users></clickhouse>";

/// Files beside it with start statements of their own, as a person writes them (docs/en/operations/startup-scripts of
/// ClickHouse), and as builds before this one wrote them for the database: elements of one name in two files.
const OTHER_STATEMENTS: &str = "<clickhouse><startup_scripts>
  <scripts><query>CREATE DATABASE IF NOT EXISTS bigbrotr</query></scripts>
  <scripts><query>CREATE DATABASE IF NOT EXISTS of_a_person</query></scripts>
</startup_scripts></clickhouse>";

/// The mark that `config env` leaves on every ClickHouse of an installation.
const OF_AN_INSTALLATION: &str =
    "<clickhouse><macros><bigbrotr>an installation</bigbrotr></macros></clickhouse>";

/// What `config env` writes for these passwords.
fn file(password: impl Fn(&str) -> String) -> String {
    xml(MACHINE, |user| hex::encode(Sha256::digest(password(user))))
}

/// A server of the test's own, and the folder of its configuration, which it reads at each start.
struct Server {
    own: OwnClickHouse,
    folder: PathBuf,
}

impl Server {
    fn configure(&self, text: &str) {
        std::fs::write(self.folder.join("access.xml"), text).unwrap();
    }

    fn restart(&self) {
        self.own.docker(&["restart", self.own.name()]);
        self.own.ready();
    }

    /// The server reads its configuration again, as it does by itself some seconds after a change.
    async fn reload(&self) {
        let reload = "SYSTEM RELOAD CONFIG";
        self.admin().query(reload).execute().await.unwrap();
    }

    /// The URL of the record for `user` with `password`.
    fn url(&self, user: &str, password: &str) -> String {
        let login = format!("://{user}:{password}@");
        self.own.url().replacen("://", &login, 1) + "/bigbrotr"
    }

    /// What a command of the operator, a role and `status` say of the rights, each as the user that it logs in as, with
    /// these passwords: the refusal of each, `None` for none.
    async fn refusals(&self, pair: &TempDb, password: fn(&str) -> String) -> [Option<Error>; 3] {
        let start = async |user: &str, password: &str, mode: Mode| {
            let url = self.url(user, password);
            let store = Store::connect(&url, &pair.postgres_url()).await.unwrap();
            migrations::migrate(&store, mode).await.err()
        };
        let c = Coordination::connect(&pair.postgres_url()).await.unwrap();
        let reader = self.url("reader", &password("reader"));
        [
            start("bigbrotr", "bigbrotr", Mode::Apply).await,
            start("collect", &password("collect"), Mode::Check).await,
            migrations::refused(&c, Some(&reader)).await,
        ]
    }

    /// Each of them refuses for the rights, with exit 2 and the two commands that bring those of this build.
    async fn is_refused(&self, pair: &TempDb, password: fn(&str) -> String) {
        for e in self.refusals(pair, password).await {
            let e = e.unwrap();
            assert!(matches!(e, Error::OtherRights), "{e}");
            assert_eq!(e.exit_code(), 2);
            let fix = "bigbrotr config env && docker compose up -d";
            assert_eq!(e.problem().fix, [fix]);
        }
    }

    fn start(&self) {
        self.own.docker(&["start", self.own.name()]);
        self.own.ready();
    }

    /// Kills the server, as a power loss ends it with no clean stop, and runs `damage` on its data as root.
    fn lose_power(&self, damage: &str) {
        let name = self.own.name();
        self.own.docker(&["kill", name]);
        let data = ["run", "--rm", "--volumes-from", name, "--entrypoint", "sh"];
        self.own
            .docker(&[&data[..], &[self.own.image(), "-c", damage]].concat());
    }

    /// The error of `SELECT 1` as `user` with `password`; `None` when it logs in.
    async fn login(&self, user: &str, password: &str) -> Option<String> {
        let login = self.client(user, password).query("SELECT 1").execute();
        login.await.err().map(|e| e.to_string())
    }

    fn client(&self, user: &str, password: &str) -> clickhouse::Client {
        clickhouse::Client::default()
            .with_url(self.own.url())
            .with_user(user)
            .with_password(password)
    }

    fn admin(&self) -> clickhouse::Client {
        self.client("bigbrotr", "bigbrotr")
    }

    /// Every user, profile, row policy and workload of the server that no file of the image makes, with its rights.
    async fn state(&self) -> Vec<String> {
        let ch = self.admin();
        let names = async |table: &str| -> Vec<String> {
            let of = "storage NOT IN ('users_xml', 'users_config') ORDER BY name";
            ch.query(&format!("SELECT name FROM system.{table} WHERE {of}"))
                .fetch_all()
                .await
                .unwrap()
        };
        let mut sqls = Vec::new();
        for user in names("users").await {
            sqls.push(format!("SHOW CREATE USER `{user}`"));
            sqls.push(format!("SHOW GRANTS FOR `{user}`"));
        }
        for profile in names("settings_profiles").await {
            sqls.push(format!("SHOW CREATE SETTINGS PROFILE `{profile}`"));
        }
        sqls.push(
            "SELECT concat(name, ' ', assumeNotNull(select_filter), ' ', toString(apply_to_list)) \
             FROM system.row_policies ORDER BY name"
                .to_owned(),
        );
        for table in ["resources", "workloads"] {
            sqls.push(format!(
                "SELECT create_query FROM system.{table} ORDER BY name"
            ));
        }
        let mut out = Vec::new();
        for sql in sqls {
            let rows = ch.query(&sql).fetch_all::<String>().await;
            out.extend(rows.unwrap_or_else(|e| panic!("{sql}: {e}")));
        }
        out
    }
}

// Property: a start of ClickHouse with the file of `config env` ends with exactly its users, passwords, rights, profiles
// and workloads, or with no server; what the data folder holds of them counts for nothing. The cases share one server,
// for the users are of the whole server (docs/spec/code.md#own-engine), and each takes the server of the one before.
#[tokio::test]
async fn a_start_ends_with_the_rights_of_the_file() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let pair = TempDb::postgres_only().await;
    let folder = dir.join(format!("{}_conf", pair.name()));
    std::fs::create_dir_all(&folder).unwrap();
    let own = OwnClickHouse::start_configured(dir, &folder);
    let server = Server { own, folder };

    // The others take the server that it leaves.
    let first = Box::pin(an_installation_of_before(&server, &pair)).await;
    let mut cases = Cases::default();
    let used = Box::pin(the_programs_run_with_it(&server, &pair));
    cases.wait("the_programs_run_with_it", used).await;
    let tests = Box::pin(a_test_pair_has_these_rights(&server));
    cases.wait("a_test_pair_has_these_rights", tests).await;
    let next = Box::pin(the_next_file_waits_for_a_start(&server, &pair));
    cases.wait("the_next_file_waits_for_a_start", next).await;
    let loss = Box::pin(a_power_loss_takes_no_right(&server, &first));
    cases.wait("a_power_loss_takes_no_right", loss).await;
    let new = Box::pin(a_new_password_takes_the_next_start(&server, &first));
    cases.wait("a_new_password_takes_the_next_start", new).await;
    let build = Box::pin(another_build_is_refused(&server, &pair));
    cases.wait("another_build_is_refused", build).await;
    let fails = Box::pin(a_statement_that_fails_ends_the_start(&server, &first));
    cases
        .wait("a_statement_that_fails_ends_the_start", fails)
        .await;
    std::fs::remove_dir_all(&server.folder).unwrap();
}

// An installation whose users SQL made in the data folder, one of the same name as each of the file with more rights and
// another password, and one of a person. As long as the file is not there these users live, so no program goes on. With the
// file none of the old ones is there. Beside it stands a file with start statements of its own, which stays for the other
// cases: none of the two takes one from the other. Sources of truth: the rights that a table of docs/spec/security.md#secrets
// gives each user, the limits of docs/spec/flow.md#reader-limits by hand, and the logins that the engine takes and refuses.
async fn an_installation_of_before(server: &Server, pair: &TempDb) -> Vec<String> {
    for (name, text) in [
        ("applied.xml", OF_AN_INSTALLATION),
        ("database.xml", OTHER_STATEMENTS),
    ] {
        std::fs::write(server.folder.join(name), text).unwrap();
    }
    server.restart();
    let ch = server.admin();
    let mut sqls = vec![
        "CREATE WORKLOAD all".to_owned(),
        "CREATE WORKLOAD reads IN all SETTINGS max_concurrent_threads = 99".to_owned(),
        "CREATE SETTINGS PROFILE bb_public SETTINGS max_threads = 99".to_owned(),
    ];
    for user in USERS.into_iter().chain(["of_a_person"]) {
        sqls.push(format!(
            "CREATE USER {user} IDENTIFIED WITH sha256_password BY '{user}-0' SETTINGS PROFILE bb_public"
        ));
        sqls.push(format!("GRANT ALL ON bigbrotr.* TO {user}"));
    }
    for sql in sqls {
        ch.query(&sql).execute().await.unwrap();
    }
    let before = server.state().await;
    assert!(before.iter().any(|l| l.contains("of_a_person")));
    assert_eq!(server.login("collect", "collect-0").await, None);
    server.is_refused(pair, password_before).await;
    // The file comes while the server runs: it reads it, and its users stay the old ones.
    server.configure(&file(password));
    server.reload().await;
    assert_eq!(server.login("collect", "collect-0").await, None);
    server.is_refused(pair, password_before).await;

    std::fs::write(server.folder.join("own.xml"), OF_THE_OPERATOR).unwrap();
    server.restart();
    let state = server.state().await;
    let none = |what: &str| assert!(!state.iter().any(|l| l.contains(what)), "{what}: {state:?}");
    none("of_a_person");
    none("GRANT ALL");
    none(" 99");
    for user in USERS {
        let old = server.login(user, &format!("{user}-0")).await;
        assert!(
            old.is_some_and(|e| e.contains("AUTHENTICATION_FAILED")),
            "{user}"
        );
        assert_eq!(server.login(user, &password(user)).await, None, "{user}");
    }
    let ch = server.admin();
    let of_a_person = "SELECT count() FROM system.databases WHERE name = 'of_a_person'";
    let of_a_person = ch.query(of_a_person).fetch_one::<u64>().await;
    assert_eq!(of_a_person.unwrap(), 1);
    let small = want(
        (597_140_034, 1_194_280_069, 4),
        (298_570_017, 298_570_017, 2),
        (2, 1),
    );
    assert_eq!(held(&ch).await, small);
    assert_eq!(held_by_jobs(&ch).await, want_of_jobs(796_186_712, 1));
    state
}

// `migrate` makes the tables and the views beside these users, before which there was none, and changes none of them; then
// each program finds the record of its build, as the user that it logs in as. Source of truth: the state before, and the
// answer of the check that every role does at its start. The log of the server has the statements and no hash.
async fn the_programs_run_with_it(server: &Server, pair: &TempDb) {
    let before = server.state().await;
    let admin = server.url("bigbrotr", "bigbrotr");
    let store = Store::connect(&admin, &pair.postgres_url()).await.unwrap();
    // The source user of the relay map, which an installation has from its `users.d`.
    let canon = "CREATE USER canon_loader IDENTIFIED WITH no_password";
    server.admin().query(canon).execute().await.unwrap();
    let grant = "GRANT SELECT ON bigbrotr.relay_of_url TO canon_loader";
    server.admin().query(grant).execute().await.unwrap();
    migrations::migrate(&store, Mode::Apply).await.unwrap();
    for user in ["collect", "census", "reader"] {
        let url = server.url(user, &password(user));
        let role = Store::connect(&url, &pair.postgres_url()).await.unwrap();
        let waits = migrations::migrate(&role, Mode::Check).await;
        assert_eq!(waits.unwrap(), [], "{user}");
    }
    let hash = hex::encode(Sha256::digest(password("census")));
    let ch = server.admin();
    ch.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
    let named = "SELECT countIf(query LIKE '%USER census%') > 0, countIf(position(query, ?) > 0) FROM system.query_log";
    let named: (bool, u64) = ch.query(named).bind(&hash).fetch_one().await.unwrap();
    assert_eq!(
        named,
        (true, 0),
        "the log of the statements has the hash of a password"
    );
    let mut after = server.state().await;
    after.retain(|l| !l.contains("canon_loader"));
    assert_eq!(after, before);
}

// The rights and the profiles that the other tests see are those of an installation: each user of a pair on the shared
// server has the grants, the settings and the row policies of the user of its role here, each on its own database, and no
// other. The values of the limits follow the machine and are not compared. Source of truth: the system tables of this
// server, which started with the file.
async fn a_test_pair_has_these_rights(server: &Server) {
    let db = TempDb::new().await;
    let (reader, reader_public) = (db.reader().await, db.reader_public().await);
    let own = [db.user("collect"), db.user("census"), reader, reader_public];
    for (role, own) in USERS.into_iter().zip(own) {
        let here = rights(&server.admin(), role, "bigbrotr").await;
        let there = rights(db.clickhouse(), &own, db.name()).await;
        assert_eq!(there, here, "{role}");
        for what in ["grant", "setting"] {
            assert!(here.iter().any(|r| r.starts_with(what)), "{role}: {here:?}");
        }
        let policies = here.iter().any(|r| r.starts_with("policy"));
        assert_eq!(policies, role == "reader_public", "{role}");
    }
}

/// The rights of `user`, with one name for the database of the record, `database`, and for `bb`, whose views a test pair
/// keeps in its one database with the prefix `bb_`.
async fn rights(ch: &clickhouse::Client, user: &str, database: &str) -> Vec<String> {
    let place = "if(database IN ('{database}', 'bb'), 'record', database), \
                 if(database = 'bb', concat('bb_', table), table)";
    let sql = format!(
        "SELECT r FROM (SELECT DISTINCT concat('grant ', toString(tuple(access_type, {place}, column, is_partial_revoke, grant_option))) AS r \
         FROM system.grants WHERE user_name = '{{user}}' \
         UNION DISTINCT SELECT concat('setting ', assumeNotNull(setting_name), ' ', ifNull(toString(writability), '')) \
         FROM system.settings_profile_elements WHERE setting_name IS NOT NULL AND (user_name = '{{user}}' OR \
         profile_name IN (SELECT inherit_profile FROM system.settings_profile_elements WHERE user_name = '{{user}}')) \
         UNION DISTINCT SELECT concat('policy ', short_name, ' ', assumeNotNull(table), ' ', ifNull(select_filter, '')) \
         FROM system.row_policies WHERE has(apply_to_list, '{{user}}')) ORDER BY r"
    );
    let sql = sql.replace("{database}", database).replace("{user}", user);
    ch.query(&sql).fetch_all().await.unwrap()
}

// A power loss that empties every file that ClickHouse writes for a user, a profile or a workload, those of the
// installation before included, costs nothing: the server starts, with nothing to type, and has the same rights. Without
// the file it does not start. The user of a file of the operator is there too. Source of truth: the state of the
// first start, and a login of each user.
async fn a_power_loss_takes_no_right(server: &Server, first: &[String]) {
    server.lose_power(
        "cd /var/lib/clickhouse && ls access/*.sql workload/*.sql | wc -l | grep -qv '^0$' \
         && for f in access/* workload/*; do : > \"$f\"; done",
    );
    server.start();
    assert_eq!(server.state().await, first);
    for user in USERS {
        assert_eq!(server.login(user, &password(user)).await, None, "{user}");
    }
    assert_eq!(server.login("guest", "guest").await, None);
}

// Another password in the file is the one of the next start, for this user alone. Source of truth: the logins.
async fn a_new_password_takes_the_next_start(server: &Server, first: &[String]) {
    let new = |user: &str| match user {
        "census" => "census-2".to_owned(),
        _ => password(user),
    };
    server.configure(&file(new));
    server.restart();
    let old = server.login("census", "census-1").await;
    assert!(old.is_some_and(|e| e.contains("AUTHENTICATION_FAILED")));
    for user in USERS {
        assert_eq!(server.login(user, &new(user)).await, None, "{user}");
    }
    server.configure(&file(password));
    server.restart();
    assert_eq!(server.state().await, first);
}

// Between `config env` and the next start the server has its old rights, although it reads the new file at once: what it
// says of them stays, and the programs that run with them go on. Source of truth: the state before, and a file with a
// right less and the fingerprint of another build, read again by the statement of the engine for it.
async fn the_next_file_waits_for_a_start(server: &Server, pair: &TempDb) {
    let ours = file(password);
    let right = "GRANT SELECT(name, value, remote) ON system.errors TO collect";
    assert!(ours.contains(right));
    let next = ours.replace(right, "SELECT 1");
    let before = server.state().await;
    server.configure(&next.replace(&fingerprint(), &"0".repeat(64)));
    server.reload().await;
    let refusals = server.refusals(pair, password).await;
    let after = server.state().await;
    server.configure(&ours);
    assert!(refusals.iter().all(Option::is_none), "{refusals:?}");
    assert_eq!(after, before);
}

// A server that started with the rights of another build is used by no program: `migrate`, a role and `status` say so, but
// for a record that is refused for its tables. Source of truth: a server that says another fingerprint, and the commands of
// docs/spec/deploy.md#secrets.
async fn another_build_is_refused(server: &Server, pair: &TempDb) {
    let ours = file(password);
    let other = ours.replace(&fingerprint(), "of another build");
    assert_ne!(ours, other);
    server.configure(&other);
    server.restart();
    server.is_refused(pair, password).await;
    // A record that this build cannot use comes first: new rights do not mend it.
    let newer =
        "INSERT INTO bigbrotr.schema_migrations VALUES (9, 'newer', repeat('0', 64), now64(3))";
    server.admin().query(newer).execute().await.unwrap();
    let c = Coordination::connect(&pair.postgres_url()).await.unwrap();
    let reader = server.url("reader", &password("reader"));
    let why = migrations::refused(&c, Some(&reader)).await;
    assert!(matches!(why, Some(Error::Newer { .. })), "{why:?}");
}

// A statement of the file that fails ends the server, and nobody logs in before: it never answers with a part of the
// rights. With the file again it starts. Source of truth: the state of the container, its log, and requests that begin
// before the end.
async fn a_statement_that_fails_ends_the_start(server: &Server, first: &[String]) {
    // Behind the grants of every user and before the row policies of the anonymous one.
    let ours = file(password);
    let mut lines: Vec<&str> = ours.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains("<query>CREATE ROW POLICY "));
    let fails = [
        "<slow><query>SELECT sleep(3)</query></slow>",
        "<fails><query>GRANT SELECT ON bigbrotr.* TO nobody</query></fails>",
    ];
    lines.splice(at.unwrap()..at.unwrap(), fails);
    server.configure(&lines.join("\n"));
    let name = server.own.name();
    server.own.docker(&["stop", name]);
    server.own.docker(&["start", name]);
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut asked = 0;
    while server
        .own
        .docker(&["inspect", "-f", "{{.State.Running}}", name])
        == "true"
    {
        assert!(Instant::now() < deadline, "the server goes on");
        let port = Command::new("docker")
            .args(["port", name, "8123/tcp"])
            .output();
        let port = String::from_utf8(port.unwrap().stdout).unwrap();
        let ch = clickhouse::Client::default()
            .with_url(format!("http://{}", port.trim()))
            .with_user("reader_public")
            .with_password(password("reader_public"));
        assert!(ch.query("SELECT 1").execute().await.is_err());
        asked += 1;
    }
    assert!(asked > 0);
    let code = server
        .own
        .docker(&["inspect", "-f", "{{.State.ExitCode}}", name]);
    assert_ne!(code, "0");
    let log = format!("{name}:/var/log/clickhouse-server/clickhouse-server.err.log");
    let said = server.own.docker(&["cp", &log, "-"]);
    assert!(said.contains("nobody"), "the statement that failed: {said}");
    server.configure(&ours);
    server.start();
    assert_eq!(server.state().await, first);
}

/// The reader limits as the engine holds them: the memory of one query, of all queries of a user and the concurrency
/// of `bb_reader` and of `bb_public`, each with its writability, then the threads (value and range) and the result
/// size of `bb_reader`, and the workloads `reads` and `reads_public`.
type Held = (Vec<(String, String, String)>, Vec<String>, Vec<String>);

async fn held(ch: &clickhouse::Client) -> Held {
    let profile = ch
        .query(
            "SELECT concat(assumeNotNull(profile_name), ' ', assumeNotNull(setting_name)) AS name, \
             assumeNotNull(value), ifNull(toString(writability), 'WRITABLE') \
             FROM system.settings_profile_elements \
             WHERE profile_name IN ('bb_reader', 'bb_public') AND setting_name IN \
               ('max_memory_usage', 'max_memory_usage_for_user', 'max_concurrent_queries_for_user') \
             ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let size = ch
        .query(
            "SELECT concat(assumeNotNull(setting_name), ' ', assumeNotNull(value), ' ', ifNull(min, '-'), ' ', \
             ifNull(max, '-')) AS size FROM system.settings_profile_elements WHERE profile_name = 'bb_reader' AND \
             setting_name IN ('max_threads', 'max_result_bytes') ORDER BY size",
        )
        .fetch_all()
        .await
        .unwrap();
    let workload = ch
        .query("SELECT create_query FROM system.workloads WHERE name IN ('reads', 'reads_public') ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    (profile, size, workload)
}

/// `Held` of the values, written here: of `bb_reader` (memory of one query, of all queries, concurrency), of
/// `bb_public` (memory of one query, of all queries, concurrency), and the CPU shares of reads and of the anonymous ones in it.
fn want(reader: (u64, u64, u64), public: (u64, u64, u64), threads: (u64, u64)) -> Held {
    let row = |name: &str, value: u64| (name.to_owned(), value.to_string(), "CONST".to_owned());
    (
        vec![
            (
                "bb_public max_concurrent_queries_for_user".to_owned(),
                public.2.to_string(),
                "WRITABLE".to_owned(),
            ),
            row("bb_public max_memory_usage", public.0),
            row("bb_public max_memory_usage_for_user", public.1),
            row("bb_reader max_concurrent_queries_for_user", reader.2),
            row("bb_reader max_memory_usage", reader.0),
            row("bb_reader max_memory_usage_for_user", reader.1),
        ],
        // A result as large as the memory of its query, and at least the 1 GB of the schema file; half the cores, and at
        // least 4 threads.
        vec![
            format!("max_result_bytes {} - -", reader.0.max(1_000_000_000)),
            format!("max_threads {0} 1 {0}", threads.0.max(4)),
        ],
        vec![
            format!(
                "CREATE WORKLOAD reads IN `all` SETTINGS priority = 1, max_concurrent_threads = {}",
                threads.0
            ),
            format!(
                "CREATE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {}",
                threads.1
            ),
        ],
    )
}

/// The limits of one statement of a job as the engine holds them: the settings of `bb_jobs` and the workload `jobs`.
async fn held_by_jobs(ch: &clickhouse::Client) -> (Vec<(String, String)>, String) {
    let profile = ch
        .query(
            "SELECT assumeNotNull(setting_name) AS name, assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_jobs' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let workload = ch
        .query("SELECT create_query FROM system.workloads WHERE name = 'jobs'")
        .fetch_one()
        .await
        .unwrap();
    (profile, workload)
}

/// `held_by_jobs` of the memory of one statement and the CPU slots, with the spill at half of that memory.
fn want_of_jobs(memory: u64, threads: u64) -> (Vec<(String, String)>, String) {
    let row = |name: &str, value: String| (name.to_owned(), value);
    let spill = (memory / 2).to_string();
    (
        vec![
            row("max_bytes_before_external_group_by", spill.clone()),
            row("max_bytes_before_external_sort", spill),
            row("max_memory_usage", memory.to_string()),
            row("workload", "jobs".to_owned()),
        ],
        format!(
            "CREATE WORKLOAD jobs IN `all` SETTINGS priority = 2, max_concurrent_threads = {threads}"
        ),
    )
}
