//! The rules of every command: the JSON contract and the exit codes (docs/spec/cli.md#json-contract, #exit-codes),
//! and `migrate` through the binary on the engines of compose.yaml (docs/spec/cli.md#migrate), with its user step
//! (docs/spec/deploy.md#secrets).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use bigbrotr_core::Kind;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_store::migrations::users::USERS;
use bigbrotr_store::migrations::{Files, Options};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

mod common;
#[path = "cli/errors.rs"]
mod errors;

use common::closed_port;

/// Environment variables of one run.
type Env<'a> = &'a [(&'a str, &'a str)];

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// The file of `migrate`, which sets the reader limits of the engine from its `memory`: one with which the limits of a
/// query are those of the schema file, because every test shares the engine.
const MIGRATE_CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/migrate.toml");

/// The binary with `args` and the variables `env` only: none of the engines, the configuration or the secret files
/// comes from the environment of the test process.
fn command(args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.args(args);
    only(&mut cmd, env);
    cmd
}

/// Gives `cmd` the variables `env` only, of the variables that the binary reads.
fn only(cmd: &mut Command, env: &[(&str, &str)]) {
    cmd.env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env_remove("BIGBROTR_CONFIG")
        .env_remove("BIGBROTR_SECRETS_DIR")
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000));
    if cmd.get_args().any(|arg| arg == "migrate") {
        cmd.env("BIGBROTR_CONFIG", MIGRATE_CONFIG);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
}

fn bigbrotr(args: &[&str], env: &[(&str, &str)]) -> Output {
    command(args, env).output().unwrap()
}

/// The text of a valid secret file of `db`: the password of its engine URL, then a newline.
fn password_line(db: &TempDb) -> Vec<u8> {
    format!("{}\n", db.clickhouse_password()).into_bytes()
}

/// A folder of its own for the secret files of one test, under the target folder; removed at the end of the test.
struct Secrets(PathBuf);

impl Secrets {
    /// The file `ch_<user>` of each SQL user of the user step of `migrate` (USERS), under the file rules of
    /// docs/spec/security.md#secrets: owned by this uid, mode 0600. Each holds the password of the engine URL, which
    /// the shared engine already gives every user, so the step changes no login of another test
    /// (docs/spec/code.md#isolation).
    fn of(db: &TempDb) -> Secrets {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("secrets_{}", db.name()));
        std::fs::create_dir_all(&dir).unwrap();
        let secrets = Secrets(dir);
        for user in USERS {
            secrets.file(&format!("ch_{user}"), &password_line(db), 0o600);
        }
        secrets
    }

    /// Writes `bytes` as the file `name` with `mode`, in place of the file or the link that was there.
    fn file(&self, name: &str, bytes: &[u8], mode: u32) {
        let path = self.0.join(name);
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Makes `name` a symbolic link to the file `target` of this folder.
    fn link(&self, name: &str, target: &str) {
        let path = self.0.join(name);
        let _ = std::fs::remove_file(&path);
        symlink(self.0.join(target), &path).unwrap();
    }

    fn dir(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Secrets {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn example() -> String {
    format!("{}/../../config/example.toml", env!("CARGO_MANIFEST_DIR"))
}

/// The engine URLs of the test pair: the engines of the gate with the database of `db`.
fn urls(db: &TempDb) -> (String, String) {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let pg_base = pg.rsplit_once('/').unwrap().0;
    (
        format!("{}/{}", ch.trim_end_matches('/'), db.name()),
        format!("{pg_base}/{}", db.name()),
    )
}

/// The numbered files of this checkout, read from the folders: (engine, version, name).
fn files() -> Vec<(String, u64, String)> {
    let mut out = Vec::new();
    for engine in ["clickhouse", "postgres"] {
        let dir = format!("{}/../../migrations/{engine}", env!("CARGO_MANIFEST_DIR"));
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".sql") && n != "statistics.sql" && n != "views.sql")
            .collect();
        names.sort();
        for n in names {
            let (v, name) = n.trim_end_matches(".sql").split_once('_').unwrap();
            out.push((engine.to_owned(), v.parse().unwrap(), name.to_owned()));
        }
    }
    out
}

/// Property: `schema docs`, as the user reader with only its grants, prints the committed reference of the `bb.*`
/// views and exits 0 (docs/spec/cli.md#short-commands). Source of truth: the committed file
/// migrations/clickhouse/SCHEMA.md, which the store test `schema_md_is_fresh` holds to the view comments.
#[tokio::test]
async fn schema_docs_prints_schema_md() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let (scheme, rest) = ch.split_once("://").unwrap();
    let (_, password_host) = rest.split_once(':').unwrap();
    let reader = format!("{scheme}://reader:{password_host}");
    let out = bigbrotr(
        &["schema", "docs"],
        &[
            ("BIGBROTR_CLICKHOUSE_URL", reader.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = std::fs::read_to_string(format!(
        "{}/../../migrations/clickhouse/SCHEMA.md",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    assert!(
        String::from_utf8(out.stdout).unwrap() == file,
        "schema docs differs from SCHEMA.md"
    );
}

// Property: with one pending migration, that of ClickHouse, `migrate --dry-run` prints the schema of each engine now
// and after, the migration with its type and estimate, what the release changes in the file of `-c`, the backup and
// what a start does, and exits 0, also when that file cannot be read or has an error; `--json` has it as `pending`, and
// nothing as `applied`. A run that applies has no `config`. The ledgers of both engines, their tables and the
// announcement stay as they were, and the next `migrate` applies that one migration. The earlier flag `--plan` exits 2,
// and so does `--dry-run` beside `--confirm`. Source of truth: the lines of docs/spec/cli.md#migrate for the first file
// of migrations/clickhouse/, the ledgers and the tables read by SQL.
#[tokio::test]
async fn migrate_dry_run_applies_nothing() {
    let db = TempDb::unmigrated().await;
    let postgres_alone = Options {
        files: Files {
            clickhouse: &[],
            statistics: None,
            views: None,
            ..Files::BINARY
        },
        ..Options::new()
    };
    bigbrotr_store::migrations::run(db.store(), &postgres_alone)
        .await
        .unwrap();
    let state = async || {
        let tables: Vec<String> = db
            .clickhouse()
            .query(
                "SELECT concat(name, ' ', toString(ifNull(total_rows, 0))) FROM system.tables \
                 WHERE database = currentDatabase()",
            )
            .fetch_all()
            .await
            .unwrap();
        let ledger = db
            .postgres()
            .query(
                "SELECT version || ' ' || applied || ' ' || (SELECT count(*) FROM migration_announce) \
                   || ' ' || (SELECT count(*) FROM pg_class) FROM schema_migrations ORDER BY version",
                &[],
            )
            .await
            .unwrap();
        let ledger: Vec<String> = ledger.iter().map(|r| r.get(0)).collect();
        (tables, ledger)
    };
    let before = state().await;
    let (ch, pg) = urls(&db);
    let secrets = Secrets::of(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.dir()),
    ];
    // Beside the secret files: a file of the installation, with one key that no release has.
    let file = format!("{}/bigbrotr.toml", secrets.dir());
    std::fs::write(
        &file,
        "[collect]\nold_key = 3\n[resources]\nmemory = \"13GB\"\n",
    )
    .unwrap();
    let gone = format!("{}/no-such-file.toml", secrets.dir());
    let old_key = "unknown key `old_key` in [collect]; remove it";
    for (file, config) in [
        (
            &file,
            format!("config  new keys: none · removed keys: [collect] old_key\n  {old_key}\n"),
        ),
        (
            &gone,
            format!("config  not read\n  no configuration file at {gone}\n"),
        ),
    ] {
        let out = bigbrotr(&["-c", file, "migrate", "--dry-run"], &env);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!(
                "schema  clickhouse 0000 → 0001 · postgres 0001\n\
                 \x20 ch 0001_record  online  < 1 s\n\
                 \x20 ch statistics   online  no number changes\n\
                 \x20 ch views        online  no row changes\n\
                 {config}\
                 backup  pre-{} not checked: no backup target is set\n\
                 at start: online migrations\n",
                env!("CARGO_PKG_VERSION").split('-').next().unwrap()
            )
        );
    }
    let out = bigbrotr(&["-c", &file, "migrate", "--dry-run", "--json"], &env);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["config"],
        serde_json::json!({
            "not_read": null,
            "new_keys": [],
            "removed_keys": [{ "key": "[collect] old_key", "message": old_key }],
        })
    );
    assert_eq!(doc["pending"][0]["name"], "0001_record", "{doc}");
    assert_eq!(doc["applied"], serde_json::json!([]), "{doc}");
    assert_eq!(state().await, before);
    for refused in [
        &["migrate", "--plan"][..],
        &["migrate", "--dry-run", "--confirm=0014_tags_codec"],
    ] {
        let out = bigbrotr(refused, &env);
        assert_eq!(out.status.code(), Some(2), "{refused:?}");
        assert_eq!(state().await, before, "{refused:?}");
    }
    let out = bigbrotr(&["migrate", "--json"], &env);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["applied"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["config"], Value::Null, "{doc}");
    assert_ne!(state().await, before);
}

// Property: `migrate` names with a table that it makes new each table that is made from it, and no other. Source of truth:
// `author_volume_month`, whose monthly numbers are sums of `kind_day` (docs/spec/statistics.md#author-volume-rerun), and
// `relay_day`, which reads the record alone.
#[tokio::test]
async fn migrate_names_what_is_made_from_a_table() {
    let db = TempDb::with_views().await;
    let rows = ["author_volume_month", "kind_day", "relay_day"]
        .map(|name| format!("('{name}', 20796, 1, 1, 'ok', now())"));
    let sql = "INSERT INTO derived (tbl, done_ins, epoch, canon, state, updated) VALUES";
    let sql = format!("{sql} {}", rows.join(", "));
    db.postgres().batch_execute(&sql).await.unwrap();
    let sql = "ALTER TABLE kind_day MODIFY COMMENT 'statistics.sql of another build'";
    db.clickhouse().query(sql).execute().await.unwrap();
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let out = bigbrotr(&["migrate", "--dry-run", "--json"], &env);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let again = ["author_volume_month", "kind_day"];
    assert_eq!(doc["counted_again"], serde_json::json!(again), "{doc}");
}

/// Property: on empty engines the text of `migrate --dry-run` in a pipe names the first migration of each engine as
/// pending, with its type, and applies nothing, so `migrate` then applies every migration of this binary and exits 0;
/// a second run applies nothing and says so; `--json` prints `bigbrotr.migrate/1` with `ok`. Source of truth: the
/// files of migrations/ and their first lines (the type), read here, and the line of a pending migration of
/// docs/spec/cli.md#migrate, as `tests/acceptance/upgrade.sh` reads it from a file.
#[tokio::test]
async fn migrate_applies_once() {
    let db = TempDb::unmigrated().await;
    let (ch, pg) = urls(&db);
    let secrets = Secrets::of(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.dir()),
    ];
    let plan = bigbrotr(&["migrate", "--dry-run"], &env);
    assert_eq!(
        plan.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let text = String::from_utf8(plan.stdout).unwrap();
    for (engine, short) in [("clickhouse", "ch"), ("postgres", "pg")] {
        let (_, version, name) = files().into_iter().find(|f| f.0 == engine).unwrap();
        // The type is the first line of the file: `-- online` or `-- heavy` (docs/spec/data.md#migrations).
        let file = format!(
            "{}/../../migrations/{engine}/{version:04}_{name}.sql",
            env!("CARGO_MANIFEST_DIR")
        );
        let first_line = std::fs::read_to_string(file).unwrap();
        let kind = first_line.lines().next().unwrap().trim_start_matches("-- ");
        let pending = format!("  {short} {version:04}_{name} ");
        assert!(
            text.lines()
                .any(|l| l.starts_with(&pending) && l.contains(&format!(" {kind} "))),
            "{pending}{kind}: {text}"
        );
    }
    assert!(!text.contains("nothing to apply"), "{text}");
    let first = bigbrotr(&["migrate", "--json"], &env);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let doc: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.migrate/1");
    assert_eq!(doc["ok"], true);
    let applied: Vec<(String, u64, String)> = doc["applied"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["engine"].as_str().unwrap().to_owned(),
                a["version"].as_u64().unwrap(),
                a["name"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(applied, files());

    let second = bigbrotr(&["migrate"], &env);
    assert_eq!(second.status.code(), Some(0));
    let text = String::from_utf8(second.stdout).unwrap();
    assert!(text.starts_with("ok nothing to apply "), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    let third = bigbrotr(&["migrate", "--json"], &env);
    let doc: Value = serde_json::from_slice(&third.stdout).unwrap();
    assert_eq!(doc["applied"], serde_json::json!([]));
    assert_eq!(doc["ok"], true);

    // The mark of a restore that stopped (docs/spec/cli.md#backup): every role waits for `migrate`, so none starts.
    db.postgres()
        .batch_execute(
            "CREATE TABLE restore_mark (id text); INSERT INTO restore_mark VALUES ('2027-05-16T0911Z')",
        )
        .await
        .unwrap();
    let refused = bigbrotr(&["migrate", "--json"], &env);
    assert_eq!(refused.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#migrate-refused");
    let detail = doc["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("a restore of 2027-05-16T0911Z stopped here"),
        "{doc}"
    );
    assert!(
        doc["fix"][0]
            .as_str()
            .unwrap()
            .contains("delete the data folder"),
        "{doc}"
    );
}

/// The user that each `ALTER USER … IDENTIFIED` names in the query log of the database of `db`, sorted, once `n` are
/// there (`TempDb::query_log`): one for each password that the user step set in this database.
async fn password_sets(db: &TempDb, n: usize) -> Vec<String> {
    let mut users: Vec<String> = db
        .query_log(
            "SELECT extract(query, '^ALTER USER `*([a-z_]+)`* IDENTIFIED') FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND match(query, '^ALTER USER .* IDENTIFIED')",
            n,
        )
        .await;
    users.sort();
    users
}

/// What `runs` user steps set, and the files of the schema nothing: each user of USERS once per step.
fn sets_after(runs: usize) -> Vec<String> {
    let mut want: Vec<String> = USERS.repeat(runs).into_iter().map(str::to_owned).collect();
    want.sort();
    want
}

/// The error of `sql` as `user` with `password`, or `None` when the engine ran it.
async fn as_user(db: &TempDb, user: &str, password: &str, sql: &str) -> Option<String> {
    db.clickhouse_as(user)
        .with_password(password)
        .query(sql)
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

/// The bytes of each refused secret file: no output may hold them.
const MARKER: &str = "s3cret-marker";

// Property: `maintain` is a role and no group of commands: a word after it exits 2, and for a word that is a command of
// its own the parser suggests that command; with `--json` the refusal is a usage problem. Source of truth:
// docs/spec/cli.md#command-tree (`maintain`, `rebuild <table>`) and #exit-codes.
#[test]
fn maintain_takes_no_subcommand() {
    let out = bigbrotr(&["maintain", "rebuild", "id_index"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(
        said.contains("tip: a command of this name exists: 'bigbrotr rebuild'"),
        "{said}"
    );
    let out = bigbrotr(&["maintain", "id_index"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(!said.contains("tip:"), "{said}");
    refuses(&["maintain", "rebuild", "id_index"], "usage");
}

// Property: `migrate` runs the user step after its migrations, at every start but `--dry-run`, which writes nothing and
// exits 0 with `ch_census` missing. With `ch_census` missing, `migrate` applies the migrations, then exits 2 with a
// `config` problem that names `<dir>/ch_census` and says that the step set no password, and none is set; so it does with `ch_census` of mode 0644, a link to that file,
// and an empty file (hostile), each named by its rule and with no byte of the file in any output, and with
// `ch_reader_public` missing; and without BIGBROTR_SECRETS_DIR the folder is /run/secrets. With every file (`ch_reader`
// a link to a file of mode 0600) it exits 0 with nothing on stderr, and once more with nothing pending: each run sets
// the password of each user once, and collect, census, reader and reader_public log in with the password of their file.
// Restricted: after the step each user has the grants of docs/spec/code.md#roles and no more: collect inserts into
// checks and not into relay_state_log, census into checks and not into events, reader and reader_public read and insert
// nothing, and none creates a user. Sources of truth: docs/spec/deploy.md#secrets (the step, `ALTER USER … IDENTIFIED`,
// "at every start"), docs/spec/cli.md#exit-codes (2), the ledger of migrate, ClickHouse's own system.query_log of this
// database, the migration files, and the logins and grants that the engine enforces. Each valid file holds the password
// that the shared engine already gives the users, so no other test loses its login.
#[tokio::test]
async fn migrate_sets_each_user_from_its_file() {
    let db = TempDb::unmigrated().await;
    let (ch, pg) = urls(&db);
    let secrets = Secrets::of(&db);
    let password = db.clickhouse_password();
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.dir()),
    ];
    let refused = |env: &[(&str, &str)], file: &str, rule: &str| {
        let out = bigbrotr(&["migrate", "--json"], env);
        let (stdout, stderr) = (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        );
        assert_eq!(out.status.code(), Some(2), "{file}: {stderr}");
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["type"], "/docs/problems#config", "{doc}");
        let detail = doc["detail"].as_str().unwrap();
        assert!(
            detail.starts_with(&format!("secret file {file}: {rule}"))
                && detail.ends_with("; the migrations ran, and the user step set no password"),
            "{detail}"
        );
        assert!(
            stderr.contains(&format!("secret file {file}: {rule}")),
            "{stderr}"
        );
        assert!(
            !stdout.contains(MARKER) && !stderr.contains(MARKER),
            "{file}: a byte of the file in the output"
        );
    };

    let census = format!("{}/ch_census", secrets.dir());
    std::fs::remove_file(&census).unwrap();
    // --dry-run writes nothing, so it runs no user step and reads no secret file.
    let plan = bigbrotr(&["migrate", "--dry-run", "--json"], &env);
    assert_eq!(
        plan.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    refused(&env, &census, "missing");
    let ledger: u64 = db
        .clickhouse()
        .query("SELECT count() FROM schema_migrations")
        .fetch_one()
        .await
        .unwrap();
    let clickhouse_files = files().iter().filter(|(e, _, _)| e == "clickhouse").count();
    assert_eq!(
        ledger,
        u64::try_from(clickhouse_files).unwrap(),
        "the migrations ran first"
    );

    let marked = format!("{MARKER}\n");
    secrets.file("loose", marked.as_bytes(), 0o644);
    secrets.file("ch_census", marked.as_bytes(), 0o644);
    refused(&env, &census, "mode 0644: ");
    secrets.link("ch_census", "loose");
    refused(&env, &census, "mode 0644: ");
    secrets.file("ch_census", b"", 0o600);
    refused(&env, &census, "empty");
    // The default folder holds no file on a test host, so the step stops at the first user and changes nothing.
    assert!(
        std::fs::symlink_metadata("/run/secrets/ch_collect")
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "this test needs a host without /run/secrets/ch_collect"
    );
    refused(&env[..2], "/run/secrets/ch_collect", "missing");

    secrets.file("ch_census", &password_line(&db), 0o600);
    let public = format!("{}/ch_reader_public", secrets.dir());
    std::fs::remove_file(&public).unwrap();
    refused(&env, &public, "missing");
    secrets.file("ch_reader_public", &password_line(&db), 0o600);
    secrets.file("real_reader", &password_line(&db), 0o600);
    secrets.link("ch_reader", "real_reader");
    for run in ["the first", "nothing pending"] {
        let out = bigbrotr(&["migrate"], &env);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(0), "{run}: {stderr}");
        assert_eq!(stderr, "", "{run}");
    }
    let want = sets_after(2);
    assert_eq!(password_sets(&db, want.len()).await, want);
    for user in USERS {
        assert_eq!(
            as_user(&db, user, password, "SELECT 1").await,
            None,
            "{user} logs in with the password of its file"
        );
    }

    let probe = db.own("probe");
    let create_user = format!("CREATE USER `{probe}`");
    let checks =
        "INSERT INTO checks (type, host, relay, at, status) VALUES ('open', 1, 1, now64(3), 'ok')";
    let config = "INSERT INTO config_log (at, config_hash, provenance, levels) \
                  VALUES (now64(3), repeat('a', 32), 'all', '{}')";
    let grants: [(&str, &[&str], &[&str]); 4] = [
        (
            "collect",
            &[checks],
            &[
                "INSERT INTO relay_state_log (relay, at, to_state) VALUES (1, now64(3), 'active')",
                &create_user,
            ],
        ),
        (
            "census",
            &[checks],
            &["INSERT INTO events (kind) VALUES (1)", &create_user],
        ),
        (
            "reader",
            &["SELECT count() FROM config_log"],
            &[config, &create_user],
        ),
        (
            "reader_public",
            &["SELECT count() FROM config_log"],
            &[config, &create_user],
        ),
    ];
    for (user, allowed, denied) in grants {
        for sql in allowed {
            assert_eq!(
                as_user(&db, user, password, sql).await,
                None,
                "{user}: {sql}"
            );
        }
        for sql in denied {
            let error = as_user(&db, user, password, sql).await;
            if error.is_none() && *sql == create_user {
                db.clickhouse()
                    .query(&format!("DROP USER `{probe}`"))
                    .execute()
                    .await
                    .unwrap();
            }
            assert!(
                error
                    .as_deref()
                    .is_some_and(|e| e.contains("ACCESS_DENIED")),
                "{user}: {sql}: {error:?}"
            );
        }
    }
}

/// The lock of `migrate`, "bbmigrat": the `pg_advisory_lock` key that every run takes before it reads the ledgers
/// (`LOCK` of crates/store/src/migrations/mod.rs).
const MIGRATE_LOCK: i64 = 0x6262_6d69_6772_6174;

/// The sessions of other backends on the lock of `migrate` in the database of `db`, from `pg_locks`: (holding it,
/// waiting for it). `pg_locks` gives a key of 64 bits as `classid` (the high half) and `objid`, with `objsubid` 1.
async fn migrate_lock(db: &TempDb) -> (i64, i64) {
    let row = db
        .postgres()
        .query_one(
            "SELECT count(*) FILTER (WHERE granted), count(*) FILTER (WHERE NOT granted) FROM pg_locks \
             WHERE locktype = 'advisory' AND objsubid = 1 AND pid <> pg_backend_pid() \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::text::bigint << 32) | objid::text::bigint) = $1",
            &[&MIGRATE_LOCK],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

/// Reads `migrate_lock` until it gives `want`, while every run of `runs` still runs: a run that ends first fails the
/// test. No clock: each try is one read of `pg_locks`.
async fn until_lock(db: &TempDb, runs: &mut [std::process::Child], want: (i64, i64)) {
    while migrate_lock(db).await != want {
        for run in runs.iter_mut() {
            if let Some(status) = run.try_wait().unwrap() {
                panic!("a migrate ended ({status}) before the lock of migrate showed {want:?}");
            }
        }
    }
}

// Property (race): two `migrate` at once on one empty database with the same secret files overlap, and both exit 0;
// exactly one applies the migration files, and each runs the user step, so each user gets its password twice and logs
// in with the password of its file. The overlap is the state of the lock of `migrate`, not a time: while the test holds
// the lock, both runs wait for it; once the test lets it go, one run holds it while the other waits. Sources of truth:
// `pg_locks` of PostgreSQL, the documents of the two runs, the files of migrations/, ClickHouse's own system.query_log
// of this database, and the logins that the engine accepts.
#[tokio::test]
async fn two_migrates_at_once_set_the_users() {
    let db = TempDb::unmigrated().await;
    let (ch, pg) = urls(&db);
    let secrets = Secrets::of(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.dir()),
    ];
    let spawn = || {
        command(&["migrate", "--json"], &env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let held: bool = db
        .postgres()
        .query_one("SELECT pg_try_advisory_lock($1)", &[&MIGRATE_LOCK])
        .await
        .unwrap()
        .get(0);
    assert!(held, "the lock of migrate is free on a new database");
    let mut runs = [spawn(), spawn()];
    until_lock(&db, &mut runs, (0, 2)).await;
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&MIGRATE_LOCK])
        .await
        .unwrap();
    until_lock(&db, &mut runs, (1, 1)).await;

    let runs = runs.map(|run| run.wait_with_output().unwrap());
    let mut applied: Vec<usize> = runs
        .iter()
        .map(|out| {
            assert_eq!(
                out.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            doc["applied"].as_array().unwrap().len()
        })
        .collect();
    applied.sort_unstable();
    assert_eq!(applied, [0, files().len()]);
    let want = sets_after(2);
    assert_eq!(password_sets(&db, want.len()).await, want);
    for user in USERS {
        assert_eq!(
            as_user(&db, user, db.clickhouse_password(), "SELECT 1").await,
            None,
            "{user}"
        );
    }
}

/// Property: `schema changes` reads the files that `schema openapi` printed and exits 0; a file that is not there, that is
/// no JSON or that is another document is a usage error that names it, as the first file and as the second. Source of
/// truth: the row of `schema` of docs/spec/cli.md#short-commands.
#[test]
fn schema_changes_reads_two_files() {
    let file = |name: &str, text: &[u8]| {
        let path = format!("{}/changes-{name}.json", env!("CARGO_TARGET_TMPDIR"));
        std::fs::write(&path, text).unwrap();
        path
    };
    let api = bigbrotr(&["schema", "openapi"], &[]);
    let api = file("api", &api.stdout);
    let same = bigbrotr(&["schema", "changes", &api, &api], &[]);
    assert_eq!(same.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(same.stdout).unwrap(),
        "Nothing changed.\n"
    );
    let gone = format!("{}/changes-gone.json", env!("CARGO_TARGET_TMPDIR"));
    let other = file("other", br#"{"format":"bigbrotr.status/1"}"#);
    for bad in [gone, file("empty", b""), other] {
        for files in [[&*bad, &*api], [&*api, &*bad]] {
            let out = bigbrotr(&["schema", "changes", files[0], files[1]], &[]);
            let said = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(2), "{files:?}: {said}");
            assert!(said.contains(&bad) && out.stdout.is_empty(), "{said}");
        }
    }
}

/// Property: every document that a command prints with `--json` is one line that starts with `"format"`, a command
/// document then `"ok"`, and `bigbrotr schema json` knows its name. Source of truth: docs/spec/cli.md#json-contract
/// and api.md#errors (a problem has no `ok`).
#[tokio::test]
async fn every_json_document_starts_with_format_then_ok() {
    let db = TempDb::unmigrated().await;
    let (ch, pg) = urls(&db);
    let secrets = Secrets::of(&db);
    let engines = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.dir()),
    ];
    let bad = format!("{}/bad.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(&bad, "[collect]\nrelays = 5\n").unwrap();
    let example = example();
    let runs: Vec<(Vec<&str>, Env)> = vec![
        (vec!["config", "check", &example, "--json"], &[]),
        (vec!["config", "check", &bad, "--json"], &[]),
        (vec!["migrate", "--json"], &engines),
        (vec!["--json", "migrate"], &engines),
        (vec!["migrate", "--json"], &[]),
        (vec!["schema", "json", "nosuch", "--json"], &[]),
        (vec!["nosuch", "--json"], &[]),
    ];
    let mut seen = Vec::new();
    for (args, env) in runs {
        let out = bigbrotr(&args, env);
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.lines().count(), 1, "{args:?}: {text}");
        let doc: Value = serde_json::from_str(&text).unwrap();
        let format = doc["format"].as_str().unwrap();
        let (name, major) = format
            .strip_prefix("bigbrotr.")
            .and_then(|f| f.split_once('/'))
            .unwrap();
        assert_eq!(major, "1");
        if name == "problem" {
            assert!(
                text.starts_with("{\"format\":\"bigbrotr.problem/1\","),
                "{args:?}: {text}"
            );
            assert!(doc.get("ok").is_none());
            assert_ne!(out.status.code(), Some(0));
        } else {
            assert!(
                text.starts_with(&format!("{{\"format\":\"{format}\",\"ok\":")),
                "{args:?}: {text}"
            );
            assert_eq!(doc["ok"] == true, out.status.code() == Some(0), "{args:?}");
        }
        let schema = bigbrotr(&["schema", "json", name], &[]);
        assert_eq!(schema.status.code(), Some(0), "schema json {name}");
        seen.push(name.to_owned());
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen, ["config.check", "migrate", "problem"]);
}

/// Property: one exit code per outcome: usage 2 (an unknown option, a `relay block` with no `--confirm` outside a
/// terminal, which names `--confirm=<host>`), an engine that does not answer 1, success 0, a missing engine URL 2, a
/// relay that the registry does not hold 4. Source of truth: the table of docs/spec/cli.md#exit-codes and the
/// `relay block` example of docs/spec/cli.md#relay; the registry of an empty database. The class of an
/// `index-incomplete` problem (1, no command builds it yet) is the unit test `main::tests::failure_classes`.
#[tokio::test]
async fn exit_codes() {
    let example = example();
    assert_eq!(
        bigbrotr(&["config", "check", &example], &[]).status.code(),
        Some(0)
    );
    assert_eq!(bigbrotr(&["--no-such-flag"], &[]).status.code(), Some(2));
    assert_eq!(
        bigbrotr(&["relay", "list", "--no-such-flag"], &[])
            .status
            .code(),
        Some(2)
    );
    // Command::output gives the child no terminal on stdin: the script case.
    for (args, flag) in [
        (
            &["relay", "block", "wss://Spam2.Example.net/"][..],
            "--confirm=spam2.example.net",
        ),
        (
            &[
                "relay",
                "block",
                "wss://spam2.example.net",
                "--confirm=spam.example.net",
            ][..],
            "--confirm=spam2.example.net",
        ),
        (&["key", "new", "identity"][..], "--confirm=identity"),
    ] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(flag), "{args:?}: {stderr}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["type"], "/docs/problems#usage", "{args:?}");
    }
    let db = TempDb::with_views().await;
    let clickhouse = common::role::clickhouse_admin_url(&db);
    let out = bigbrotr(
        &[
            "-c",
            &example,
            "relay",
            "show",
            "wss://no.such.example.org",
            "--json",
        ],
        &[
            ("BIGBROTR_POSTGRES_URL", db.postgres_url().as_str()),
            ("BIGBROTR_CLICKHOUSE_URL", clickhouse.as_str()),
        ],
    );
    assert_eq!(out.status.code(), Some(4));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#not-found");
    assert_eq!(bigbrotr(&["nosuch"], &[]).status.code(), Some(2));
    let out = bigbrotr(&["health", "nosuch"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("invalid value 'nosuch'")
            && stderr.contains("[possible values: collect, census, maintain, serve]"),
        "{stderr}"
    );
    assert_eq!(bigbrotr(&[], &[]).status.code(), Some(2));
    assert_eq!(bigbrotr(&["--help"], &[]).status.code(), Some(0));

    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = format!(
        "postgres://bigbrotr:bigbrotr@127.0.0.1:{}/postgres",
        closed_port()
    );
    let out = bigbrotr(
        &["migrate", "--json"],
        &[
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#store-unavailable");
    // The message never holds an engine URL: it can hold a password.
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(!stderr.contains("bigbrotr:bigbrotr"), "{stderr}");

    let out = bigbrotr(&["migrate"], &[("BIGBROTR_CLICKHOUSE_URL", ch.as_str())]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("BIGBROTR_POSTGRES_URL")
    );
}

// Property (`cli::a_name_that_nobody_could_look_up`): a word in the place of a relay, with a PostgreSQL that takes the
// connection and says nothing, and with none at its port, exits 2, says that nobody could look, and never that no relay has
// the name; a silent host is asked once, not three times of 10 s. Source of truth: docs/spec/cli.md#grammar, and the
// connections that this host got.
#[test]
fn a_name_that_nobody_could_look_up() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ports = [silent.local_addr().unwrap().port(), closed_port()];
    for port in ports {
        let pg = format!("postgres://bigbrotr:bigbrotr@127.0.0.1:{port}/postgres");
        let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
        let out = bigbrotr(&["relay", "show", "damus"], &env);
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(
            said.contains("nobody could look") && !said.contains("no relay has the name"),
            "{said}"
        );
        assert!(said.contains("bigbrotr relay list --scope known"), "{said}");
        assert!(!said.contains("bigbrotr:bigbrotr"), "{said}");
    }
    silent.set_nonblocking(true).unwrap();
    assert_eq!(silent.incoming().map_while(Result::ok).count(), 1);
}

/// One run of a command with no engine URL and no file of `-c`: it read its arguments, so it prints one JSON
/// document, never a usage error of its arguments (exit 2 with no document): its result (exit 0, or 3 for a refused
/// URL), or a problem of what its environment lacks (`engine-url` or `config`, exit 2).
fn reads_its_arguments(args: &[&str]) {
    let out = bigbrotr(&[args, &["--json"]].concat(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?}: no document ({e}): {stderr}"));
    match doc["type"].as_str() {
        Some(kind) => assert!(
            matches!(
                (kind, out.status.code()),
                (
                    "/docs/problems#engine-url" | "/docs/problems#config",
                    Some(2)
                )
            ),
            "{args:?}: {doc}"
        ),
        None => assert!(matches!(out.status.code(), Some(0 | 3)), "{args:?}: {doc}"),
    }
}

/// Property: each v0.3 row of the command tree in lanes app and deploy parses with every flag it names; a flag or a
/// value of a later stage, an earlier name of a sort and a flag without the one it needs exit 2; `schema json event`
/// prints the schema of `bigbrotr.event/1`. Source of truth: the rows of docs/spec/cli.md#command-tree marked v0.3 with
/// their flags and the release of each value, docs/spec/cli.md#grammar (time arguments and references),
/// docs/spec/api.md#conventions (`limit` at most 500).
#[test]
fn v03_tree() {
    let url = "wss://relay.example.com";
    let id = "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18";
    let note = bigbrotr_core::nip19::encode(&bigbrotr_core::nip19::Input::Event(
        bigbrotr_core::EventId([7; 32]),
    ));
    let coordinate =
        "30023:52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1:attic-log";
    let file = format!("{}/v03-tree", env!("CARGO_TARGET_TMPDIR"));
    for args in [
        &[
            "event",
            id,
            "--at",
            "2027-05-14T09:41:12.104Z",
            "--relays",
            "--presence",
            "absent,unknown",
        ][..],
        &["event", &note, "--relays", "--relay", "nos.lol"],
        &["event", id, "--at", "2027-05"],
        &["event", &note, "--raw"],
        &["event", coordinate, "--scan", "--since", "180d"],
        &[
            "relay",
            "list",
            "--scope",
            "known",
            "--state",
            "active,dormant,alias,blocked",
            "--health",
            "down,up",
            "--socket",
            "probe,connected,backoff,refused,revisit",
            "--network",
            "clearnet,tor,i2p,loki",
            "--nip",
            "77",
            "--software",
            "strfry",
            "--requires",
            "payment",
            "--sort",
            "open_p50_ms",
            "--limit",
            "500",
            "--cursor",
            "abc",
        ],
        &["relay", "list", "--candidates", "--limit", "500", "--all"],
        &["relay", "list", "--q", "nos.lol", "--sort", "events_30d"],
        &["relay", "list", "--scope", "known", "--state", "alias"],
        &[
            "relay",
            "list",
            "--sort",
            "last_check_ms",
            "--requires",
            "auth",
            "--scope",
            "collected",
        ],
        &["relay", "list", "--sort", "relay", "--health", "up,unknown"],
        &[
            "relay",
            "show",
            url,
            "--sessions",
            "--limit",
            "10",
            "--cursor",
            "abc",
        ],
        &[
            "relay", "show", url, "--checks", "--type", "open", "--since", "30d", "--until",
            "2026-12", "--limit", "2",
        ],
        &[
            "relay",
            "show",
            url,
            "--checks",
            "--type",
            "read",
            "--since",
            "2026-11-01",
        ],
        &[
            "relay",
            "add",
            url,
            "wss://Relay.Example.org/",
            "--file",
            "-",
        ],
        &["relay", "add", "--file", &file],
        &["relay", "block", url, "--confirm=relay.example.com"],
        &[
            "relay",
            "block",
            "relay.example.com:8080/inbox",
            "--dry-run",
        ],
        &["relay", "unblock", "17"],
        &["relay", "normalize", url, "https://relay.example.com"],
        &["relay", "discover"],
        &["relay", "discover", "--dry-run", "--since", "24h"],
        &["upgrade", "0.5.0", "--confirm=0.5.0"],
        &["upgrade", "--from", &file],
        &["config", "env"],
    ] {
        reads_its_arguments(args);
    }
    for args in [
        &["relay", "list", "--sort", "open_ms_p50"][..],
        &["relay", "list", "--sort", "last_check"],
        &["relay", "list", "--limit", "0"],
        &["relay", "list", "--limit", "501"],
        &["relay", "list", "--cursor", ""],
        &["relay", "list", "--candidates", "--q", "nos.lol"],
        &["relay", "list", "--aliases"],
        &["relay", "show", url, "--type", "open"],
        &["relay", "show", url, "--checks", "--type", "write"],
        &["relay", "show", url, "--checks", "--until", "30d"],
        &["relay", "show", url, "--sessions", "--checks"],
        &["relay", "add"],
        &["relay", "normalize"],
        &["relay", "discover", "--since", "yesterday"],
        &["relay", "discover", url],
        &["event", id, "--scan"],
        &["event", id, "--since", "180d"],
        &["event", id, "--raw", "--relays"],
        &["event", id, "--absence"],
        &["event", id, "--presence", "absent"],
        &["event", id, "--relay", "nos.lol"],
        &["event", id, "--limit", "5"],
        &["event", id, "--relays", "--presence", "gone"],
        &["event", id, "--relays", "--presence", ""],
        &["event", id, "--relays", "--relay", "https://nos.lol"],
        &[
            "event",
            id,
            "--relays",
            "--relay",
            "nos.lol",
            "--presence",
            "served",
        ],
        &["event", id, "--relays", "--relay", "nos.lol", "--all"],
        &["event", id, "--relays", "--scan", "--since", "180d"],
        &["event", id, "--at", "2027-05-14T09:41:12+02:00"],
        &["event", "npub1x"],
        &["key", "import", "identity"],
        &["upgrade", "--dry-run"],
        &["upgrade", "--confirm=0.5.0"],
        &["upgrade", "0.5"],
        &["upgrade", "0.5.0", "--from", &file],
        &["rebuild"],
        &["maintain", "rebuild", "id_index"],
        &["completions", "tcsh"],
        &["census", "discover"],
        &["census", "--interval", "60"],
    ] {
        let out = bigbrotr(args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    let out = bigbrotr(&["schema", "json", "event"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let schema: Value = serde_json::from_slice(&out.stdout).unwrap();
    let committed: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../core/schemas/event-1.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(schema["title"], committed["title"]);
    assert!(
        schema.to_string().contains("\"bigbrotr.event/1\""),
        "{schema}"
    );
}

/// One run of a command with no engine URL that refuses its arguments: exit 2 with a problem of type `kind`, which is
/// never `engine-url`, so the refusal comes before an engine is asked for. `errors` holds the one parameter `field`,
/// and only a problem of type `invalid-filter` has that key (docs/spec/api.md#errors). Gives the text on stderr.
fn refused(args: &[&str], kind: &str, field: Option<&str>) -> String {
    let out = bigbrotr(&[args, &["--json"]].concat(), &[]);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?}: no document ({e}): {stderr}"));
    assert_eq!(
        doc["type"],
        format!("/docs/problems#{kind}"),
        "{args:?}: {doc}"
    );
    let fields = doc.get("errors").map(|errors| {
        let errors = errors.as_array().unwrap();
        assert!(errors.iter().all(|e| e["reason"] != ""), "{args:?}: {doc}");
        errors
            .iter()
            .map(|e| e["field"].as_str().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(fields, field.map(|f| vec![f]), "{args:?}: {doc}");
    stderr
}

/// `refused` for every type but `invalid-filter`.
fn refuses(args: &[&str], kind: &str) -> String {
    refused(args, kind, None)
}

/// `refused` with the type `invalid-filter`: `field` is the name of the refused parameter.
fn refuses_field(args: &[&str], field: &str) -> String {
    refused(args, "invalid-filter", Some(field))
}

/// The commands that a `--help` lists: each stands two columns in, and no option does.
fn listed(args: &[&str]) -> Vec<String> {
    let out = bigbrotr(args, &[]);
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .take_while(|l| *l != "Global options:")
        .filter_map(|l| l.strip_prefix("  "))
        .filter(|l| l.starts_with(|c: char| c.is_ascii_lowercase()))
        .filter_map(|l| l.split_whitespace().next().map(str::to_owned))
        .collect()
}

const RELAY: &str = "wss://relay.example.com";
const FILTER: &str = r#"{"kinds":[1]}"#;

/// Property: each v0.4 row of the command tree in lane app parses with every flag it names, and with every flag that
/// the section of the command adds; a flag of another question, a value of a later stage, an empty value, a flag
/// twice, a day that no calendar has and a range that ends before it starts exit 2, with no engine asked for; the help
/// lists the commands that this build has, those of `JobsCmd` among them. Source of truth: the rows of
/// docs/spec/cli.md#command-tree marked v0.4, docs/spec/cli.md#author-coverage-query and #stats (the flags),
/// docs/spec/api.md#res-stats (the columns of a question, `period` of each) and #time-values (the forms), and the
/// nprofile of the test vectors of NIP-19.
#[test]
fn v04_tree() {
    let hex = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    let nprofile = "nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p";
    let npub = bigbrotr_core::nip19::encode(&bigbrotr_core::nip19::Input::Author(
        bigbrotr_core::PubKey([3; 32]),
    ));
    let note = bigbrotr_core::nip19::encode(&bigbrotr_core::nip19::Input::Event(
        bigbrotr_core::EventId([7; 32]),
    ));
    for line in [
        "coverage",
        "coverage --by month --since 2026-11 --until 2026-12-31 --limit 500 --cursor abc",
        "coverage --by relay --relay wss://Relay.Example.com/ --month 2026-11",
        "coverage --since 9999-06-01 --until 9999-12-31",
        "coverage --network clearnet,tor --state active,blocked --method neg --status refused_auth",
        "stats events --since 2026-11-28 --until 2026-11-30 --kinds 1,6 --kinds 65535 --period day \
         --as-of 2026-12-09 --limit 3 --cursor abc",
        "stats events --month 2026-11 --period month --cite",
        "stats events --since all --until 2026-11",
        "stats events --since 2026-11-30 --until 2026-11",
        "stats replication --month 2026-11 --kinds 1 --count-by seen_at_any_time --as-of 2026-12-09 --limit 3 \
         --cursor abc",
        "stats authors --since 2026-10 --until 2026-11 --period week --limit 3 --cursor abc",
        "stats deletions --month 2026-11 --as-of 2026-12-09 --limit 3 --cursor abc",
        "stats overlap --month 2026-11 --relay-a wss://a.example.com --relay-b wss://b.example.com",
        "stats overlap --month 2026-11 --largest 30 --sort events",
        "stats arrival-spread --month 2026-11 --sort events",
        "stats deletion-compliance --month 2026-11 --sort events",
        "stats selective-absence --month 2026-11 --sort events",
        "stats overlap --relay wss://a.example.com --group-containment 0.99 --group-min-shared 10000 --limit 3 \
         --cursor abc",
        "stats relay wss://relay.example.com --since 2026-10 --until 2026-11 --as-of 2026-12-09",
        "stats relay wss://relay.example.com --month 2026-11",
        "stats",
        "stats summary",
        "stats summary --name events_month,one_relay_share --since 2026-10 --until 2026-11 --as-of 2026-12-09 \
         --limit 3 --cursor abc",
        "relay alias wss://relay.example.com/inbox --of wss://relay.example.com --confirm=relay.example.com",
        "relay alias wss://relay.example.com/inbox --none --confirm=wss://relay.example.com/inbox",
    ] {
        reads_its_arguments(&line.split_whitespace().collect::<Vec<_>>());
    }
    for key in [hex, &npub, nprofile] {
        reads_its_arguments(&["author", key]);
    }
    for flags in [
        "",
        "--sort created_at --limit 4 --cursor abc",
        "--sort arrived_ms --cursor abc",
        "--count",
        "--count --by day",
        "--count --by month",
        "--count --by kind",
        "--with relays --limit 100",
    ] {
        let flags: Vec<&str> = flags.split_whitespace().collect();
        reads_its_arguments(&[&["query", FILTER][..], &flags].concat());
    }
    for flags in [
        "--sort arrived_ms --arrived-since now",
        "--sort arrived_ms --arrived-since 1795874591 --arrived-until 2026-11-28T14:03:11.250Z",
        "--sort arrived_ms --arrived-since 30d --arrived-until 24h",
        "--sort arrived_ms --arrived-since 30d --arrived-until now",
        "--sort arrived_ms --arrived-since 2026-11-28T14:03:11.900Z --arrived-until 2026-11-28T14:03:11Z",
        "--sort arrived_ms --arrived-since 2026-11-28 --arrived-until 2026-11",
    ] {
        let flags: Vec<&str> = flags.split_whitespace().collect();
        reads_its_arguments(&[&["query"][..], &flags].concat());
    }
    reads_its_arguments(
        &"query --ids HEX --coordinates 30023:HEX:a --authors HEX --kinds 1,6 --kinds 7 --tag t=nostr --tag e= \
          --since 30d --until 24h --relay wss://relay.example.com --sort created_at --limit 4"
            .replace("HEX", hex)
            .split_whitespace()
            .collect::<Vec<_>>(),
    );
    reads_its_arguments(&["query", "--month", "2026-11", "--count"]);

    for line in [
        "author",
        "author x",
        "coverage --by day",
        "coverage --status lost",
        "coverage --status ok,refused_auth",
        "coverage --month 2026-11 --since 2026-11",
        "coverage --since 30d",
        "coverage --since=",
        "coverage --limit 501",
        "stats --month 2026-11",
        "stats summary --name events",
        "stats summary --name=",
        "stats summary --kinds 1",
        "stats events --month 2026-11-03",
        "stats events --month 2026-13",
        "stats events --month 2026-11 --month 2026-12",
        "stats events --since 2026-02-30",
        "stats events --until all",
        "stats events --until 1795874591",
        "stats events --kinds=",
        "stats events --kinds 1,",
        "stats events --kinds 65536",
        "stats events --period week",
        "stats events --count-by content_groups",
        "stats events --relay wss://relay.example.com",
        "stats events --cursor=",
        "stats replication --period month",
        "stats authors --kinds 1",
        "stats deletions --kinds 5",
        "stats overlap --relay-a wss://a.example.com",
        "stats overlap --relay-b wss://b.example.com",
        "stats overlap --group-containment 1.01",
        "stats overlap --largest many",
        "stats overlap --largest 3 --relay wss://a.example.com",
        "stats overlap --group-containment NaN",
        "stats overlap --group-min-shared -1",
        "stats relay",
        "stats relay wss://relay.example.com --limit 3",
        "query",
        "query --limit 2",
        "query --month 2026-11 --since 2026-11-01",
        "query --tag nostr",
    ] {
        refuses(&line.split_whitespace().collect::<Vec<_>>(), "usage");
    }
    refuses(&["author", &note], "usage");
    refuses(&["query", ""], "usage");
    for flags in [
        "--sort created",
        "--order arrival",
        "--sort arrived_ms --arrived-since now",
        "--count --cursor abc",
        "--count --by week",
        "--by day",
        "--count --sort arrived_ms",
        "--count --with relays",
        "--limit 0",
    ] {
        let flags: Vec<&str> = flags.split_whitespace().collect();
        refuses(&[&["query", FILTER][..], &flags].concat(), "usage");
    }
    for (flags, field) in [
        ("--arrived-since now", "arrived_since"),
        ("--sort created_at --arrived-until 2026-11", "arrived_until"),
        (
            "--sort arrived_ms --arrived-since 1795874591000",
            "arrived_since",
        ),
        (
            "--sort arrived_ms --arrived-since 2026-11-31",
            "arrived_since",
        ),
    ] {
        let flags: Vec<&str> = flags.split_whitespace().collect();
        refuses_field(&[&["query"][..], &flags].concat(), field);
    }
    // the filter has one parser, so the two forms of it and the flag beside both refuse the same
    for (flags, field) in [
        ("--with relays --limit 101", "limit"),
        ("--with fields", "with"),
        ("--with=", "with"),
    ] {
        let flags: Vec<&str> = flags.split_whitespace().collect();
        refuses_field(&[&["query", FILTER][..], &flags].concat(), field);
        refuses_field(&[&["query", "--kinds", "1"][..], &flags].concat(), field);
    }
    refuses_field(&["query", r#"{"kinds":[1],"with":["fields"]}"#], "with");
    for line in [
        "coverage --since 2026-12 --until 2026-11",
        "stats events --since 2026-11-02 --until 2026-11-01",
        "stats relay wss://relay.example.com --since 2026-12-01 --until 2026-11",
    ] {
        refuses_field(&line.split_whitespace().collect::<Vec<_>>(), "since");
    }
    for (since, until) in [
        ("24h", "30d"),
        ("2026-11-28T14:03:12Z", "2026-11-28T14:03:11Z"),
        ("2026-11-28T14:03:11.900Z", "2026-11-28T14:03:11.100Z"),
    ] {
        let walk = [
            "query",
            "--sort",
            "arrived_ms",
            "--arrived-since",
            since,
            "--arrived-until",
            until,
        ];
        refuses_field(&walk, "arrived_since");
    }
    for line in [
        "coverage --relay https://relay.example.com",
        "stats relay https://relay.example.com",
        "stats overlap --relay ws://127.0.0.1",
        "stats overlap --relay-a wss://a.example.com --relay-b https://b.example.com",
    ] {
        refuses(&line.split_whitespace().collect::<Vec<_>>(), "relay-url");
    }

    let help = listed(&["--help"]);
    let jobs = <bigbrotr_jobs::JobsCmd as clap::Subcommand>::augment_subcommands(
        clap::Command::new("bigbrotr"),
    );
    for name in ["query", "author", "coverage", "stats"]
        .into_iter()
        .chain(jobs.get_subcommands().map(clap::Command::get_name))
        .filter(|name| *name != "refetch")
    {
        assert!(help.iter().any(|h| h == name), "no {name} in {help:?}");
    }
    // The way forward of a raised level: it parses, and the first help does not have it.
    assert!(!help.iter().any(|h| h == "refetch"), "{help:?}");
    let refetch = bigbrotr(&["refetch", "--help"], &[]);
    assert_eq!(refetch.status.code(), Some(0));
    let relay = listed(&["relay", "--help"]);
    for name in ["check", "alias"] {
        assert!(relay.iter().any(|h| h == name), "no {name} in {relay:?}");
    }
}

/// Property: `--as-of` takes an insert day and no other form; on a question that keeps only its last state it exits 2
/// with `cut-not-kept`, which has no day to offer (`available` `null`) and names the recipe or the section;
/// `--count-by` takes its three counts and no other word. Source of truth: docs/spec/cli.md#stats
/// (the flags, the release of each count, `cut-not-kept`), docs/spec/api.md#errors and docs/spec/api.md#cut ("Where it
/// is not": the questions, and the SQL recipes 12 and 13).
#[test]
fn stats_flags() {
    for question in [
        &["events"][..],
        &["replication"],
        &["deletions"],
        &["relay", RELAY],
        &["arrival-spread"],
        &["spot-checks"],
        &["zaps"],
    ] {
        let ask = [&["stats"], question, &["--as-of"]].concat();
        reads_its_arguments(&[&ask[..], &["2026-12-09"]].concat());
        for bad in [
            "2026-12",
            "2026-02-30",
            "20261209",
            "2026-12-09T00:00:00Z",
            "1796774400",
            "1d",
            "now",
            "",
        ] {
            refuses(&[&ask[..], &[bad]].concat(), "usage");
        }
    }
    for (line, instead, recipe) in [
        ("stats authors", "recipe 12", Some(12)),
        ("stats overlap", "recipe 13", Some(13)),
        ("stats author-volume", "bigbrotr stats author-volume", None),
        (
            "stats replication --count-by held_at_last_audit",
            "bigbrotr stats replication --count-by seen_at_any_time --as-of 2026-12-09",
            None,
        ),
        (
            "stats replication --count-by content_groups",
            "bigbrotr stats replication --count-by seen_at_any_time --as-of 2026-12-09",
            None,
        ),
        (
            "stats deletion-compliance",
            "bigbrotr stats deletion-compliance",
            None,
        ),
        (
            "stats no-holder-left",
            "bigbrotr stats no-holder-left",
            None,
        ),
        (
            "stats selective-absence",
            "bigbrotr stats selective-absence",
            None,
        ),
        ("stats relay-reach", "bigbrotr stats relay-reach", None),
        ("stats relay-census", "bigbrotr stats relay-census", None),
        ("stats one-group", "bigbrotr stats one-group", None),
    ] {
        let args: Vec<&str> = line.split_whitespace().collect();
        reads_its_arguments(&args);
        let args = [&args[..], &["--as-of", "2026-12-09"]].concat();
        let text = refuses(&args, "cut-not-kept");
        assert!(
            text.contains("not kept per insert day") && text.contains(instead),
            "{line}: {text}"
        );
        let out = bigbrotr(&[&args[..], &["--json"]].concat(), &[]);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["status"], 422, "{line}");
        assert_eq!(doc["as_of"], "2026-12-09", "{line}");
        assert_eq!(doc.get("available"), Some(&Value::Null), "{line}");
        assert_eq!(doc["recipe"].as_u64(), recipe, "{line}: {doc}");
        assert_eq!(doc.get("methods").is_some(), recipe.is_none(), "{line}");
    }
    reads_its_arguments(&["stats", "replication", "--count-by", "seen_at_any_time"]);
    refuses(&["stats", "replication", "--count-by", "held"], "usage");
}

/// Property: the statistics of the kinds, and each v0.5 row of the command tree in lane app, parse with their flags, and one
/// that this build does not run says so; a flag of another question, a key that `key import` does not take and a sort of no column exit 2, with no engine
/// asked for. Source of truth: the rows of docs/spec/cli.md#command-tree marked v0.5, #relay, #stats and #key.
#[test]
fn v05_app_tree() {
    for line in [
        "stats delay",
        "stats delay --since 2026-10 --until 2026-11 --kinds 1,7 --as-of 2026-12-09 --limit 3 --cursor abc",
        "stats delay --month 2026-11 --kinds 1",
        "stats events --by nip --month 2026-11 --period month --sort events",
        "stats events --family note,machine --sort start",
        "stats author-volume --by family --month 2026-11 --sort events --limit 3 --cursor abc",
        "stats author-volume --kinds 1,7 --since 2026-10 --until 2026-11",
        "kinds",
        "kinds --kinds 1,65000",
        "kinds --family relay,list",
        "stats replication --count-by held_at_last_audit --month 2026-11 --kinds 1 --limit 3",
        "relay list --sort unexplained_share --state active --limit 3",
    ] {
        reads_its_arguments(&line.split_whitespace().collect::<Vec<_>>());
    }
    for line in [
        "key new nip86",
        "key import probe key.txt",
        "key import nip85 key.txt",
        "relay check",
        "relay check wss://relay.example.com --store",
        "relay show wss://relay.example.com --store",
        "relay list --sort unexplained",
        "relay list --store",
        "stats delay --period month",
        "stats delay --by nip",
        "stats events --by author",
        "stats events --family notes",
        "stats events --family note --kinds 1",
        "stats author-volume --period day",
        "kinds --kinds 1 --family note",
        "kinds --kinds 65536",
        "stats delay --count-by held_at_last_audit",
        "stats delay --relay wss://relay.example.com",
        "stats events --count-by held_at_last_audit",
        "stats authors --count-by held_at_last_audit",
    ] {
        refuses(&line.split_whitespace().collect::<Vec<_>>(), "usage");
    }
}

/// Property: `rank` of the command tree parses with every flag it names, and asks for the file next; the help lists it.
/// What it refuses is in `v010_exit_codes`. Source of truth: the row of docs/spec/cli.md#command-tree marked v0.10 and
/// docs/spec/cli.md#rank (the forms of a key, the flags, the largest `--limit` of an estimate).
#[test]
fn v010_tree() {
    let hex = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    for line in [
        "rank",
        "rank --all",
        "rank --min-rank 100 --limit 500 --cursor abc",
        &format!("rank {hex}"),
        &format!("rank {npub}"),
        &format!("rank --from {hex}"),
        &format!("rank --from {npub} --limit 1000"),
    ] {
        reads_its_arguments(&line.split_whitespace().collect::<Vec<_>>());
    }
    assert!(listed(&["--help"]).iter().any(|name| name == "rank"));
}

/// Property: `kinds` answers with no engine: with no argument one item per line of the registry, at the level that the
/// file gives each; a kind that no line names has its item too; a level that no kind can have ends it with the error of
/// the file. Source of truth: config/kinds.tsv, the rules of docs/spec/config.md#kinds, and a file with `encrypted =
/// "lean"` and kind 7 at `skip`.
#[test]
fn kinds_say_the_running_level() {
    let kinds = |file: &str, args: &[&str]| -> Value {
        let env = [("BIGBROTR_CONFIG", file)];
        let out = bigbrotr(&[&["kinds"], args, &["--json"]].concat(), &env);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr));
        })
    };
    let file = |name: &str, text: &str| {
        let path =
            std::env::temp_dir().join(format!("bigbrotr-kinds-{}-{name}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let lean = file(
        "lean.toml",
        "[resources]\nmemory = \"8GB\"\n[collect.kinds]\nencrypted = \"lean\"\n\"7\" = \"skip\"\n",
    );
    let asked = kinds(&lean, &["--kinds", "7,1059,65000"]);
    let items = &asked["items"];
    let levels: Vec<Value> = items
        .as_array()
        .unwrap_or_else(|| panic!("{asked}"))
        .iter()
        .map(|i| json!([i["kind_min"], i["name"], i["family"], i["level"]]))
        .collect();
    let want = json!([
        [7, "reaction", "reaction", "skip"],
        [1059, "gift wrap", "message", "lean"],
        [65_000, null, "other", "full"]
    ]);
    assert_eq!(json!(levels), want);

    let registry = include_str!("../../../config/kinds.tsv").lines();
    let lines = registry.filter(|l| !l.starts_with('#') && !l.is_empty());
    let whole = kinds(&file("plain.toml", "[resources]\nmemory = \"8GB\"\n"), &[]);
    assert_eq!(whole["format"], "bigbrotr.kinds/1");
    assert_eq!(whole["items"].as_array().unwrap().len(), lines.count());
    let wrong = kinds(
        &file(
            "wrong.toml",
            "[resources]\nmemory = \"8GB\"\n[collect.kinds]\n\"7\" = \"most\"\n",
        ),
        &[],
    );
    assert_eq!(wrong["type"], "/docs/problems#config");
}

/// Property: `stats cited` takes an insert day by either of its two names, once, and one kind of reference, and the events
/// of this record alone; it has no period, no event kind and no unknown reference, no engine asked for. Source of truth: the row of
/// docs/spec/cli.md#stats.
#[test]
fn cited_args() {
    for line in [
        "stats cited",
        "stats cited --day 2026-12-09 --reference reply --limit 3",
        "stats cited --as-of 2026-12-09 --reference any --cursor abc",
        "stats cited --reference zap",
        "stats cited --only stored",
    ] {
        reads_its_arguments(&line.split_whitespace().collect::<Vec<_>>());
    }
    for line in [
        "stats cited --reference like",
        "stats cited --only missing",
        "stats cited --month 2026-11",
        "stats cited --kinds 1",
        "stats cited --day 2026-12",
        "stats cited --day 2026-12-09 --as-of 2026-12-09",
    ] {
        refuses(&line.split_whitespace().collect::<Vec<_>>(), "usage");
    }
}

/// Property: `relay alias` takes exactly one of `--of` and `--none`, and refuses an address or a target that the URL
/// rules refuse, before any engine is asked for. Source of truth: the row of docs/spec/cli.md#command-tree and
/// docs/spec/census.md#url-rules.
#[test]
fn alias_args() {
    let alias = |rest: &[&str], kind| refuses(&[&["relay", "alias"], rest].concat(), kind);
    alias(&[RELAY], "usage");
    alias(&[RELAY, "--of", RELAY, "--none"], "usage");
    alias(&[RELAY, "--none", "--none"], "usage");
    alias(&["--none"], "usage");
    alias(&["https://relay.example.com", "--none"], "relay-url");
    alias(&[RELAY, "--of", ""], "relay-url");
    alias(&[RELAY, "--of", "wss://localhost"], "relay-url");
}

/// Property: a failed command with `--json` prints one `bigbrotr.problem/1` document on stdout, valid under the
/// schema that `bigbrotr schema json problem` prints, and its text for people on stderr; a refused reference never
/// comes back, not even an `nsec1…` key. Source of truth: docs/spec/cli.md#json-contract (the problem on stdout, the
/// text on stderr), docs/spec/api.md#errors (an error echoes no input it refuses as a secret), and the NIP-19 test
/// vector of a secret key.
#[test]
fn problem_on_stdout() {
    let schema: Value =
        serde_json::from_slice(&bigbrotr(&["schema", "json", "problem"], &[]).stdout).unwrap();
    let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    let npub = bigbrotr_core::nip19::encode(&bigbrotr_core::nip19::Input::Author(
        bigbrotr_core::PubKey([3; 32]),
    ));
    for (args, code) in [
        (
            &[
                "event",
                "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18",
            ][..],
            2,
        ),
        (&["relay", "list", "--socket", "refused"], 2),
        (&["relay", "block", "wss://relay.example.com"], 2),
        (&["relay", "show", "https://relay.example.com"], 2),
        (&["event", nsec], 2),
        (&["author", nsec], 2),
        (&["stats", "zaps", "--target", nsec], 2),
        (&["event", &npub], 2),
        // The words that clap refuses itself and repeats.
        (&["event", "1:x:", nsec], 2),
        (&["event", "1:x:", "--at", nsec], 2),
        (&["upgrade", nsec], 2),
        (&[nsec], 2),
    ] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &[]);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{args:?}: {stdout}");
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["format"], "bigbrotr.problem/1");
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{args:?}: {errors:#?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        // clap writes its own words, with no title; its first line is the `detail`.
        let said = if doc["title"] == "wrong usage" {
            &doc["detail"]
        } else {
            &doc["title"]
        };
        assert!(
            stderr.contains(said.as_str().unwrap()) && !stderr.contains("\"format\""),
            "{args:?}: {stderr}"
        );
        for text in [&stdout, &stderr] {
            assert!(
                !text.contains(nsec) && !text.contains(&npub),
                "{args:?}: {text}"
            );
        }
    }
}

/// Property: with `TERM=dumb` or a locale that is not UTF-8, stdout and stderr hold ASCII only, and a UTF-8 terminal
/// still gets the symbols. Source of truth: docs/spec/cli.md#output (ASCII when the encoding is not UTF-8 and with
/// `TERM=dumb`) and the bytes of each run.
#[test]
fn plain_terminal_is_ascii() {
    let config = example();
    let runs: [&[&str]; 2] = [&["config", "check", &config], &["event", "abc"]];
    let utf8 = [("LC_ALL", "C.UTF-8"), ("TERM", "xterm")];
    let plain: [Env; 2] = [
        &[("LC_ALL", "C.UTF-8"), ("TERM", "dumb")],
        &[("LC_ALL", "C"), ("LANG", "C.UTF-8"), ("TERM", "xterm")],
    ];
    for args in runs {
        let out = bigbrotr(args, &utf8);
        let all = [out.stdout, out.stderr].concat();
        assert!(
            !all.is_ascii(),
            "{args:?}: the UTF-8 run has no symbol to test"
        );
        for env in plain {
            let out = bigbrotr(args, env);
            for (name, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
                assert!(
                    bytes.is_ascii(),
                    "{args:?} {env:?} {name}: {}",
                    String::from_utf8_lossy(bytes)
                );
            }
        }
    }
}

/// Property: `--progress` is no flag, and the bar of a command on a terminal whose encoding is not UTF-8 has `#` for its
/// full part and ASCII only. Source of truth: docs/spec/cli.md#command-tree (the global options) and #first-screen (the
/// marks), on a database with one event.
#[tokio::test]
async fn no_progress_flag() {
    let out = bigbrotr(&["status", "--progress", "plain"], &[]);
    assert_eq!(out.status.code(), Some(2));

    let db = TempDb::with_views().await;
    one_of(&db, 1).await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("LC_ALL", ""),
        ("LC_CTYPE", ""),
        ("LANG", "C"),
        ("TERM", "xterm"),
    ];
    let (_, text) = common::terminal::run(&["scrub"], "", |script| only(script, &env));
    assert!(
        text.contains("events      ################  1 events in "),
        "{text}"
    );
    assert!(text.is_ascii(), "{text}");
}

/// Property: an engine that refuses the login is named as such, with the URL variable and the secret file to fix, never
/// "does not answer", exits 2, and the wrong password is never printed. Source of truth: the engines of compose.yaml,
/// asked with a password that they refuse; docs/spec/cli.md#rules (what, why, ways forward) and #exit-codes (2: a retry
/// without a change fails again).
#[test]
fn refused_login_names_the_url() {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let wrong = |url: &str| {
        let (head, host) = url.split_once('@').unwrap();
        let (user, _) = head.rsplit_once(':').unwrap();
        format!("{user}:refused-pw@{host}")
    };
    for (engine, ch, pg, var, file) in [
        (
            "ClickHouse",
            wrong(&ch),
            pg.clone(),
            "BIGBROTR_CLICKHOUSE_URL",
            "secrets/ch_<user>",
        ),
        (
            "PostgreSQL",
            ch.clone(),
            wrong(&pg),
            "BIGBROTR_POSTGRES_URL",
            "secrets/pg_<user>",
        ),
    ] {
        let out = bigbrotr(
            &["migrate", "--json"],
            &[
                ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
                ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ],
        );
        // A retry without a change fails again: 2, not the 1 of an engine that does not answer (review of #1076).
        assert_eq!(out.status.code(), Some(2), "{engine}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["title"], format!("{engine} refused the login"), "{doc}");
        let fix = doc["fix"][0].as_str().unwrap();
        assert!(fix.contains(var) && fix.contains(file), "{doc}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(!stderr.contains("refused-pw") && !doc.to_string().contains("refused-pw"));
    }
}

/// Property: a ClickHouse user that logs in but lacks a grant is named with the grant that ClickHouse asks for and the
/// fix `bigbrotr migrate`, never "does not answer", and exits 2. Source of truth: the engine of compose.yaml, asked by
/// the user `collect` after its SELECT on this database is revoked, so ClickHouse itself refuses the read of the
/// ledger; docs/spec/cli.md#exit-codes (a retry without a change fails again: 2).
#[tokio::test]
async fn missing_grant_names_the_grant_and_migrate() {
    let db = TempDb::with_views().await;
    let user = db.user("collect");
    db.clickhouse()
        .query(&format!("REVOKE SELECT ON {}.* FROM {user}", db.name()))
        .execute()
        .await
        .unwrap();
    let (ch, pg) = urls(&db);
    let (scheme, rest) = ch.split_once("://").unwrap();
    let (head, host) = rest.split_once('@').unwrap();
    let (_, password) = head.split_once(':').unwrap();
    let ch = format!("{scheme}://{user}:{password}@{host}");
    let out = bigbrotr(
        &["migrate", "--json"],
        &[
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ],
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{doc}");
    assert_eq!(doc["type"], "/docs/problems#store-privilege", "{doc}");
    let title = doc["title"].as_str().unwrap();
    assert!(
        title.starts_with("the ClickHouse user lacks the grant SELECT"),
        "{doc}"
    );
    assert!(title.contains(&format!(" ON {}.", db.name())), "{doc}");
    assert_eq!(doc["fix"], serde_json::json!(["bigbrotr migrate"]), "{doc}");
}

/// Property: `doctor` and `scrub` through the binary exit 0 on a clean record and 3 once the record breaks: an event
/// with no sighting is an invariant of `doctor/1` above 0, and its id is not the hash of its fields, a wrong row of
/// `scrub/1`; each prints its document with `--json` and words, never a symbol, into a pipe. Source of truth:
/// docs/spec/cli.md#exit-codes (3: "doctor with an invariant above 0", "scrub with wrong rows") and #output (a pipe:
/// symbols become words); the planted row, an id of 32 bytes 0xcd that no event fields hash to. Its insert day is tomorrow,
/// which is open for `doctor` also when the day ends in the test.
#[tokio::test]
async fn doctor_and_scrub_exit_0_then_3() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let run = |command: &str, json: bool| {
        let args: &[&str] = if json {
            &[command, "--json"]
        } else {
            &[command]
        };
        let out = bigbrotr(args, &env);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8(out.stdout).unwrap();
        (out.status.code(), stdout, stderr)
    };
    let format = |stdout: &str| -> Value {
        serde_json::from_str::<Value>(stdout).unwrap()["format"].clone()
    };
    for (command, doc) in [
        ("doctor", "bigbrotr.doctor/1"),
        ("scrub", "bigbrotr.scrub/1"),
    ] {
        let (code, stdout, stderr) = run(command, true);
        assert_eq!(code, Some(0), "{command}: {stdout}{stderr}");
        assert_eq!(format(&stdout), doc, "{command}");
    }

    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat('cd', 32)), unhex(repeat('00', 64)), \
             [], '', 0, 'full', toUInt16(toDate(now('UTC'))) + 1)",
        )
        .execute()
        .await
        .unwrap();
    for (command, doc) in [
        ("doctor", "bigbrotr.doctor/1"),
        ("scrub", "bigbrotr.scrub/1"),
    ] {
        let (code, stdout, stderr) = run(command, true);
        assert_eq!(code, Some(3), "{command}: {stdout}{stderr}");
        assert_eq!(format(&stdout), doc, "{command}");
        let (code, text, stderr) = run(command, false);
        assert_eq!(code, Some(3), "{command}: {text}{stderr}");
        assert!(text.contains("error:"), "{command}: {text}");
        assert!(!text.contains(['✓', '✗', '⚠']), "{command}: {text}");
    }
}

/// Property: `reconcile` on a migrated empty record prints its three lines and exits 0, with `--json` its document;
/// with ClickHouse down it exits 1 with `store-unavailable`; and an engine that answers is never "does not answer": a
/// table that is gone and a torn journal row have titles of their own, with exit 1 and no hint to a container. Source
/// of truth: the `reconcile` row of docs/spec/cli.md#short-commands, docs/spec/cli.md#errors; the table dropped and the
/// row torn here by SQL.
#[tokio::test]
async fn reconcile_and_the_engines_that_answer() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let env = |ch: &str| {
        [
            ("BIGBROTR_CLICKHOUSE_URL", ch.to_owned()),
            ("BIGBROTR_POSTGRES_URL", pg.clone()),
        ]
    };
    let run = |args: &[&str], ch: &str| {
        let env = env(ch);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let out = bigbrotr(args, &env);
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let (code, text) = run(&["reconcile"], &ch);
    assert_eq!(code, Some(0), "{text}");
    let labels: Vec<&str> = text
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(labels, ["ok", "cursors", "relays", "numbers"], "{text}");
    let (code, doc) = run(&["reconcile", "--json"], &ch);
    let doc: Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(
        (code, &doc["format"], &doc["ok"]),
        (Some(0), &"bigbrotr.reconcile/1".into(), &true.into())
    );
    let (code, doc) = run(&["reconcile", "--json"], "http://admin:none@127.0.0.1:1/bb");
    let doc: Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(code, Some(1), "{doc}");
    assert_eq!(doc["type"], "/docs/problems#store-unavailable", "{doc}");
    assert_eq!(doc["title"], "ClickHouse does not answer", "{doc}");

    // `doctor` reads the journal only beside a body with no sighting, of an open day: tomorrow is one also when the day
    // ends in the test.
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat('cd', 32)), unhex(repeat('00', 64)), \
             [], '', 0, 'full', toUInt16(toDate(now('UTC'))) + 1)",
        )
        .execute()
        .await
        .unwrap();
    db.postgres()
        .batch_execute(
            "INSERT INTO epoch_journal (epoch, ins, n, rows, m, samples) VALUES (1, 20797, 2, '', 0, '')",
        )
        .await
        .unwrap();
    let answered = |title: &str| {
        let (code, doc) = run(&["doctor", "--json"], &ch);
        let doc: Value = serde_json::from_str(&doc).unwrap();
        assert_eq!(code, Some(1), "{doc}");
        assert_eq!(doc["title"], title, "{doc}");
        assert!(!doc["fix"].to_string().contains("docker"), "{doc}");
    };
    answered("PostgreSQL holds a row that this binary cannot read");
    db.clickhouse()
        .query("DROP TABLE events")
        .execute()
        .await
        .unwrap();
    answered("a table of the record is missing in ClickHouse");
}

/// Property: `scrub` and `reconcile` before `migrate` run nothing and fail as every command fails: exit 3, with
/// `--json` the problem `schema-mismatch` alone on stdout and the text for people on stderr, without `--json` nothing on
/// stdout and the same text on stderr. Source of truth: docs/spec/cli.md#json-contract (a failed command: the problem
/// on stdout, the text on stderr), the `scrub` and `reconcile` rows of docs/spec/cli.md#short-commands (exit 3, the
/// problem of `doctor`), and `doctor` on the same empty pair.
#[tokio::test]
async fn scrub_and_reconcile_before_migrate_are_problems() {
    let db = TempDb::unmigrated().await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let doctor = bigbrotr(&["doctor", "--json"], &env);
    assert_eq!(doctor.status.code(), Some(3));
    let doctor: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let details: Vec<&str> = doctor["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["detail"].as_str().unwrap())
        .collect();
    assert_eq!(details.len(), 2, "{doctor}");
    let detail = format!("{}; nothing was changed", details.join("; "));
    let text = format!(
        "error: the schema is not the one of this binary\n{detail}\nways forward:\n    bigbrotr migrate\n"
    );
    for command in [&["scrub"][..], &["scrub", "--sample", "1"], &["reconcile"]] {
        let out = bigbrotr(&[command, &["--json"][..]].concat(), &env);
        assert_eq!(out.status.code(), Some(3), "{command:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{command:?}: {stdout}");
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["format"], "bigbrotr.problem/1", "{command:?}");
        assert_eq!(doc["type"], "/docs/problems#schema-mismatch", "{command:?}");
        assert_eq!(doc["detail"], detail.as_str(), "{command:?}");
        assert_eq!(
            doc["fix"],
            serde_json::json!(["bigbrotr migrate"]),
            "{command:?}"
        );
        assert!(doc.get("ok").is_none(), "{command:?}: {stdout}");
        assert_eq!(String::from_utf8(out.stderr).unwrap(), text, "{command:?}");

        let out = bigbrotr(command, &env);
        assert_eq!(out.status.code(), Some(3), "{command:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "", "{command:?}");
        assert_eq!(String::from_utf8(out.stderr).unwrap(), text, "{command:?}");
    }
}

/// Property: `status`, `relay check` and `relay sync` print the arguments of their row of the command tree; `relay
/// sync` takes one window, `--month` or `--since` with `--until`, and a part of one, both, a malformed or a reversed
/// one is a usage error (exit 2), as is each earlier name, `--window` and `relay probe`. Source of truth: the rows of
/// docs/spec/cli.md#command-tree, the time arguments of docs/spec/cli.md#grammar and docs/spec/cli.md#rules ("no name
/// has a second, hidden one").
#[test]
fn v02_commands_print_their_flags() {
    for (args, words) in [
        (
            &["status", "--help"][..],
            &["--watch", "collect", "history", "relays", "census", "disk"][..],
        ),
        (&["relay", "show", "--help"][..], &["<RELAY>"][..]),
        (&["relay", "check", "--help"][..], &["<RELAY>"][..]),
        (
            &["relay", "sync", "--help"][..],
            &["<RELAY>", "--month", "--since", "--until", "--dry-run"][..],
        ),
        (&["relay", "--help"][..], &["check", "normalize"][..]),
    ] {
        let out = bigbrotr(args, &[]);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        for w in words {
            assert!(text.contains(w), "{args:?} lacks {w}: {text}");
        }
    }
    let sync = |window: &str| {
        let mut args = vec!["relay", "sync", "relay.example.com", "--json"];
        args.extend(window.split_whitespace());
        bigbrotr(&args, &[])
    };
    for window in [
        "--month 2026-11",
        "--since 2026-11-03 --until 2026-11-03",
        "--since 2026-01 --until 2026-03 --dry-run",
        "--since 2026-01-05 --until 2026-02",
    ] {
        let out = sync(window);
        // The arguments are read: what the command lacks is the address of PostgreSQL.
        assert_eq!(out.status.code(), Some(2), "{window}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["type"], "/docs/problems#engine-url", "{window}");
    }
    for window in [
        "",
        "--month 2026-13",
        "--month 2026-11-03",
        "--month all",
        "--since 2026-01",
        "--until 2026-01",
        "--since 2026-03 --until 2026-01",
        "--since 24h --until 2026-01",
        "--month 2026-11 --since 2026-11-01 --until 2026-11-30",
        "--month 2026-11 --until 2026-11-30",
        "--window 2026-11",
    ] {
        assert_eq!(sync(window).status.code(), Some(2), "{window}");
    }
    let probe = bigbrotr(&["relay", "probe", "relay.example.com"], &[]);
    assert_eq!(probe.status.code(), Some(2));
}

/// Property: `status` and each of its parts parse, with `--watch` before and after the part: the run goes on to its
/// first need, the address of PostgreSQL, which is not set here (`engine-url`). A part takes no second word, and
/// each earlier form is a usage error that names no new meaning: a flag for a part, and a
/// `status` below `census`. Source of truth: the parts of docs/spec/cli.md#status and docs/spec/cli.md#rules ("no name
/// has a second, hidden one").
#[test]
fn status_parts_parse() {
    let kind = |args: &str| -> (Option<i32>, String) {
        let args: Vec<&str> = args.split(' ').chain(["--json"]).collect();
        let out = bigbrotr(&args, &[]);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), doc["type"].as_str().unwrap().to_owned())
    };
    for args in [
        "status",
        "status collect",
        "status history",
        "status disk",
        "status census",
        "status --watch disk",
        "status disk --watch",
    ] {
        assert_eq!(
            kind(args),
            (Some(2), "/docs/problems#engine-url".to_owned()),
            "{args}"
        );
    }
    for args in [
        "status --stages",
        "status --why disk",
        "status --why credit",
        "census status",
        "status credit",
        "status collect disk",
        "status relay",
    ] {
        assert_eq!(
            kind(args),
            (Some(2), "/docs/problems#usage".to_owned()),
            "{args}"
        );
    }
}

/// Property: a role with stderr on a terminal first says which role it is, how it ends and what runs it in an
/// installation; with `-q`, and in a pipe, it does not. Each run ends at its first need, an engine address. Source of
/// truth: the line of docs/spec/cli.md#command-tree.
#[test]
fn role_on_a_terminal_says_so() {
    for role in ["collect", "census", "maintain"] {
        let line =
            format!("this runs the {role} role until Ctrl-C; in an installation Compose runs it");
        let terminal =
            |args: &[&str]| common::terminal::run(args, "", |script| only(script, &[])).1;
        let shown = terminal(&[role]);
        assert_eq!(shown.lines().next(), Some(line.as_str()), "{shown}");
        let quiet = terminal(&["-q", role]);
        assert!(!quiet.contains("this runs"), "{quiet}");
        let piped = bigbrotr(&[role], &[]);
        let stderr = String::from_utf8(piped.stderr).unwrap();
        assert!(!stderr.contains("this runs"), "{stderr}");
    }
}

/// Property: `relay check` refuses before any dial what a retry cannot change, exit 2 with a problem document: a URL
/// that the URL rules refuse, a number with no registry to look it up in, a Tor relay with no "tor" in `networks`,
/// a missing engine URL (the dial guard refuses the engine addresses, so it needs them); and no byte of the input
/// reaches the output as a control byte. Source of truth: docs/spec/cli.md#exit-codes (2),
/// docs/spec/census.md#url-rules and #dial-guard (step 8).
#[test]
fn relay_check_refuses_before_any_dial() {
    let onion = format!("ws://{}.onion", "a".repeat(56));
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", CLICKHOUSE),
        ("BIGBROTR_POSTGRES_URL", POSTGRES),
    ];
    for (url, env, kind) in [
        ("https://relay.example.com", &env[..], "relay-url"),
        ("ws://127.0.0.1:7777", &env[..], "relay-url"),
        ("ws://rel\u{1b}[31may.example.com", &env[..], "relay-url"),
        (onion.as_str(), &env[..], "not-applicable"),
        ("wss://relay.example.com", &[][..], "engine-url"),
        ("17", &[][..], "engine-url"),
    ] {
        let out = bigbrotr(&["relay", "check", url, "--json"], env);
        assert_eq!(out.status.code(), Some(2), "{url}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["type"], format!("/docs/problems#{kind}"), "{url}");
        for text in [&out.stdout, &out.stderr] {
            assert!(!text.contains(&0x1b), "{url}");
        }
    }
}

/// Property: in a pipe `doctor` and `scrub` print tab-separated rows with words for marks and bare numbers, each
/// value equal to the one of their `--json` document, and `-q` prints only the answer of `doctor` and the result of
/// `scrub`. Source of truth: the "Pipe or file" and `-q` rows of docs/spec/cli.md#output, and the `--json` document
/// of the same database.
#[tokio::test]
async fn doctor_and_scrub_in_a_pipe() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let run = |args: &[&str]| {
        let out = bigbrotr(args, &env);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let doc: Value = serde_json::from_str(&run(&["doctor", "--json"])).unwrap();
    let text = run(&["doctor"]);
    // No role has written a row, so nothing says that there is nothing to do.
    let answer = format!(
        "answer\tThe record is whole: {} checks passed.\n",
        doc["summary"]["ok"]
    );
    let rows = text
        .strip_prefix(&answer)
        .unwrap_or_else(|| panic!("{text}"));
    for line in rows.lines() {
        let cells: Vec<&str> = line.split('\t').filter(|cell| *cell != "ok").collect();
        assert!(cells.len() >= 3, "{line}");
        // The free disk moves between the two runs.
        if let [section, key, value, ..] = cells[..]
            && section != "disk"
            && let Some(want) = doc[section][key].as_u64()
        {
            assert_eq!(value, want.to_string(), "{line}");
        }
    }
    assert!(
        text.contains("\nok\tinvariants\tsightings_without_event\t0\n"),
        "{text}"
    );
    assert!(!text.contains('✓'), "{text}");
    assert_eq!(run(&["doctor", "-q"]), answer);

    let scrub: Value = serde_json::from_str(&run(&["scrub", "--json"])).unwrap();
    let line = format!(
        "ok\t{}\t{}\t{}\n",
        scrub["checked"], scrub["bad_id"], scrub["bad_sig"]
    );
    assert_eq!(
        run(&["scrub"]),
        format!("stop\tsafe\tit writes nothing\n{line}")
    );
    assert_eq!(run(&["scrub", "-q"]), line);
}

/// cli::doctor_probes_the_host. Property: `doctor --probe` measures the disk of `BIGBROTR_DATA` and this processor against
/// the relays of the file, in the document, and leaves the folder as it was; without the option there is no `probe`. A
/// data folder that cannot be written is named in a warning, exit 0. With no ClickHouse the problem has the numbers. The
/// speed of this host is not judged: only that the state follows from the numbers. Source of truth: the names in the
/// folder, and the keys of docs/spec/deploy.md#host-probe.
#[tokio::test]
async fn doctor_probes_the_host() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let dir = Secrets::of(&db);
    let home = &dir.0;
    let data = home.join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(home.join(".env"), "BIGBROTR_DATA=./data\n").unwrap();
    let run = |clickhouse: &str, args: &[&str]| -> (Option<i32>, Value) {
        let env = [
            ("BIGBROTR_CLICKHOUSE_URL", clickhouse),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ("BIGBROTR_CONFIG", &example()),
        ];
        let args = [&["doctor", "--json"], args].concat();
        let out = command(&args, &env).current_dir(home).output().unwrap();
        (
            out.status.code(),
            serde_json::from_slice(&out.stdout).unwrap(),
        )
    };
    let (_, plain) = run(&ch, &[]);
    assert!(plain.get("probe").is_none(), "{plain}");
    let (code, doc) = run(&ch, &["--probe"]);
    assert_eq!(code, Some(0), "{doc}");
    assert!(std::fs::read_dir(&data).unwrap().next().is_none());
    let probe = &doc["probe"];
    let slow = probe["disk"]["synced_writes_per_s"].as_u64().unwrap() < 200;
    assert_eq!(probe["disk"]["state"] != "ok", slow, "{doc}");
    let key = |f: &Value| f["key"] == "probe.disk";
    let named = doc["findings"].as_array().unwrap().iter().any(key);
    assert_eq!(named, slow, "{doc}");
    assert!(probe["processor"]["needed_per_s"].as_u64() > Some(0));
    assert!(probe["memory"]["needed_bytes"].as_u64() > Some(0));

    let closed = std::fs::Permissions::from_mode(0o500);
    std::fs::set_permissions(&data, closed).unwrap();
    let (code, doc) = run(&ch, &["--probe"]);
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(doc["probe"]["disk"], Value::Null);
    let why =
        "the disk of ./data was not measured: the probe cannot write in it: Permission denied";
    assert!(doc["findings"].to_string().contains(why), "{doc}");

    let (login, _) = ch.rsplit_once(':').unwrap();
    let away = format!("{login}:{}/none", closed_port());
    let (code, problem) = run(&away, &["--probe"]);
    assert_eq!(code, Some(1), "{problem}");
    let detail = problem["detail"].as_str().unwrap();
    assert!(
        detail.contains("the probe of this host: disk not measured"),
        "{detail}"
    );
    assert!(detail.contains(why), "{detail}");
}

/// Property (#618, #1530): `doctor` and `backup verify` take `disk_free_min` of the file of `-c`, the value that
/// collect's governor runs with, never `auto` in its place: with `disk_free_min = "200GB"` the guards of `doctor --json`
/// are 200, 266.67 and 333.33 GB (where `auto` gives 10 to 40 GB). With no file to read, `doctor` shows no guard and
/// still exits 0, and `backup verify` exits 2 and names the value it lacks, before it reads any target. Source of
/// truth: the ratios of docs/spec/flow.md#disk (4/3 and 5/3), computed here by hand, and the file written here.
#[tokio::test]
async fn store_commands_take_disk_free_min_of_the_file() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let file =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.toml", db.name()));
    let example = std::fs::read_to_string(example()).unwrap();
    let text = example.replacen(
        "memory = \"7GB\"",
        "memory = \"7GB\"\ndisk_free_min = \"200GB\"",
        1,
    );
    assert_ne!(text, example, "the example has no memory = \"7GB\" line");
    std::fs::write(&file, text).unwrap();
    let with_file = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CONFIG", file.to_str().unwrap()),
    ];
    let out = bigbrotr(&["doctor", "--json"], &with_file);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(
        [
            &doc["disk"]["refuse_bytes"],
            &doc["disk"]["collection_guard_bytes"],
            &doc["disk"]["history_guard_bytes"]
        ],
        [200_000_000_000u64, 266_666_666_666, 333_333_333_333]
            .map(Value::from)
            .each_ref()
    );

    let no_file = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        (
            "BIGBROTR_BACKUP_URL",
            "s3://bb-none/x?endpoint=http://127.0.0.1:1",
        ),
    ];
    let out = bigbrotr(&["doctor", "--json"], &no_file[..2]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert!(doc["disk"].get("history_guard_bytes").is_none(), "{doc}");
    let out = bigbrotr(&["backup", "verify", "--json"], &no_file);
    let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{problem}");
    assert!(problem.to_string().contains("disk_free_min"), "{problem}");
    std::fs::remove_file(&file).unwrap();
}

/// The first second of 2024-12 and of 2025-01: `date -u -d 2024-12-01 +%s` and `date -u -d 2025-01-01 +%s` of GNU
/// coreutils.
const DEC_2024: u64 = 1_733_011_200;
const JAN_2025: u64 = 1_735_689_600;

/// One event and its sighting at the first second of 2024-12 and of 2025-01: one month that `prune --before 2025-01`
/// drops and one that it keeps.
async fn two_months(db: &TempDb) {
    for (n, at) in [(1u8, DEC_2024), (2, JAN_2025)] {
        let id = format!("{n:064x}");
        for sql in [
            "INSERT INTO events (created_at, id, kind, level) SELECT ?, unhex(?), 1, 'full'",
            "INSERT INTO sightings (created_at, id, relay, method, kind) SELECT ?, unhex(?), 1, 'live', 1",
        ] {
            db.clickhouse()
                .query(sql)
                .bind(at)
                .bind(&id)
                .execute()
                .await
                .unwrap();
        }
    }
}

/// The events before 2025-01 and from it, and the state and step of each `prune_log` row.
async fn pruned(db: &TempDb) -> ((u64, u64), Vec<(String, u8)>) {
    let events = db
        .clickhouse()
        .query("SELECT countIf(created_at < ?), countIf(created_at >= ?) FROM events")
        .bind(JAN_2025)
        .bind(JAN_2025)
        .fetch_one()
        .await
        .unwrap();
    let log = db
        .clickhouse()
        .query("SELECT toString(state), step FROM prune_log FINAL ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    (events, log)
}

/// A file of `-c` that differs from a minimal valid one only in `since`.
fn since_file(name: &str, since: &str) -> String {
    collect_file(name, &format!("since = \"{since}\"\n"), "")
}

/// A file of `-c` that differs from a minimal valid one only in the lines `collect` of `[collect]` and the rules
/// `kinds` of `[collect.kinds]`.
fn collect_file(name: &str, collect: &str, kinds: &str) -> String {
    let path = format!("{}/{name}.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}[collect.kinds]\n{kinds}[resources]\n\
             memory = \"6GB\"\n"
        ),
    )
    .unwrap();
    path
}

/// The `type` of the problem that a failed `--json` run printed.
fn problem_type(out: &Output) -> String {
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    doc["type"].as_str().unwrap_or_default().to_owned()
}

/// Property: `prune --before 2025-01` reads `since` of the file of `-c`: `since = "all"` refuses with `prune-refused`
/// and exit 2, a `since` that the file rules refuse is a configuration problem with exit 2, a script without
/// `--confirm` is refused, and each of them changes nothing; `since = "2025-01-01"` with `--confirm=2025-01` drops the
/// month before 2025-01, keeps 2025-01 and leaves one `prune_log` row `done` at step 3. Source of truth:
/// docs/spec/cli.md#prune (the refusal and the confirmation), docs/spec/config.md#prune and #time-window, the
/// planted rows and the first seconds of the months computed with `date -u`.
#[tokio::test]
async fn prune_reads_since_of_the_file() {
    let db = TempDb::with_views().await;
    two_months(&db).await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let prune = |file: &str, confirm: bool| {
        let mut args = vec!["-c", file, "prune", "--before", "2025-01", "--json"];
        if confirm {
            args.push("--confirm=2025-01");
        }
        bigbrotr(&args, &env)
    };
    let untouched = ((1, 1), Vec::new());
    for (file, confirm, kind) in [
        (since_file("prune-all", "all"), true, "prune-refused"),
        (since_file("prune-bad", "yesterday"), true, "config"),
        (
            since_file("prune-2024", "2024-12-31"),
            true,
            "prune-refused",
        ),
        (
            since_file("prune-script", "2025-01-01"),
            false,
            "prune-refused",
        ),
    ] {
        let out = prune(&file, confirm);
        assert_eq!(out.status.code(), Some(2), "{file}");
        assert_eq!(
            problem_type(&out),
            format!("/docs/problems#{kind}"),
            "{file}"
        );
        assert_eq!(pruned(&db).await, untouched, "{file}");
    }
    let out = prune(&since_file("prune-2025", "2025-01-01"), true);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.prune/1");
    assert_eq!(doc["months"], serde_json::json!([202_412]));
    assert_eq!(pruned(&db).await, ((0, 1), vec![("done".to_owned(), 3)]));
}

/// Property: on a terminal `prune --before 2025-01` prints its plan once, with the `check` line of `since`, and no word
/// of a dry run, then asks for the month. Another month and the end of input exit 2, change nothing, and give the whole
/// command that goes on; no text calls the answer a `--confirm`. The month drops what the plan names, and the end
/// prints only the result. Source of truth: the example of docs/spec/cli.md#prune, the rows by SQL.
#[tokio::test]
async fn prune_dialog_of_the_months() {
    let db = TempDb::with_views().await;
    two_months(&db).await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let file = since_file("prune-dialog", "2025-01-01");
    let args = ["-c", file.as_str(), "prune", "--before", "2025-01"];
    let whole = "bigbrotr prune --before 2025-01 --confirm=2025-01";
    for (answer, code, says) in [
        (
            "2024-12\n",
            2,
            "the confirmation of prune does not name the object",
        ),
        (
            "",
            2,
            "the input ended before an answer; nothing was changed",
        ),
        ("2025-01\n", 0, "dropped 1 month"),
    ] {
        let (got, text) = common::terminal::run(&args, answer, |script| only(script, &env));
        assert_eq!(got, Some(code), "{text}");
        assert!(text.contains(says), "{text}");
        assert_eq!(
            text.matches("plan     drop 1 month, 2024-12").count(),
            1,
            "{text}"
        );
        let check = "check    bigbrotr.toml: since = \"2025-01-01\" ";
        assert_eq!(text.matches(check).count(), 1, "{text}");
        assert!(text.contains("Type the month to confirm: "), "{text}");
        assert!(
            !text.contains("dry run") && !text.contains("--confirm=2024-12"),
            "{text}"
        );
        assert_eq!(text.contains(whole), code == 2, "{text}");
        let (rows, log) = pruned(&db).await;
        let (want, runs) = if code == 0 { ((0, 1), 1) } else { ((1, 1), 0) };
        assert_eq!((rows, log.len()), (want, runs), "{text}");
    }
}

/// One event of `kind` at `full` and its sighting at the first second of 2024-12, beside the rows of `two_months`.
async fn one_of(db: &TempDb, kind: u16) {
    let id = format!("{kind:064x}");
    for sql in [
        "INSERT INTO events (created_at, id, kind, level) SELECT ?, unhex(?), ?, 'full'",
        "INSERT INTO sightings (created_at, id, relay, method, kind) SELECT ?, unhex(?), 1, 'live', ?",
    ] {
        db.clickhouse()
            .query(sql)
            .bind(DEC_2024)
            .bind(&id)
            .bind(kind)
            .execute()
            .await
            .unwrap();
    }
}

/// The levels of the rows of kind 4, the sightings before 2025-01 and from it, and the forms of the `prune_log` rows.
async fn forms(db: &TempDb) -> (Vec<String>, (u64, u64), Vec<String>) {
    let ch = db.clickhouse();
    let levels = ch
        .query("SELECT toString(level) FROM events WHERE kind = 4 ORDER BY level")
        .fetch_all()
        .await
        .unwrap();
    let sightings = ch
        .query("SELECT countIf(created_at < ?), countIf(created_at >= ?) FROM sightings")
        .bind(JAN_2025)
        .bind(JAN_2025)
        .fetch_one()
        .await
        .unwrap();
    let log = ch
        .query("SELECT toString(what) FROM prune_log FINAL ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    (levels, sightings, log)
}

/// Property: `prune` passes the facts of the file of `-c` to the forms of v0.5. `--kinds N` reads the level of
/// kind N by the precedence of `[collect.kinds]`: a number rule `"4" = "lean"` lets `--kinds 4 --to lean --dry-run`
/// print its plan with `check    bigbrotr.toml stores kind 4 as lean`; `"4" = "full"` exits 2 with the fix `"4" =
/// "lean"`; with no rule kind 4 takes the `encrypted` group (`lean` by default) and kind 1 the `default` (`full`).
/// `--provenance --before 2025-01` with `since = "all"` is refused while `provenance = "all"` and drops the sightings
/// of 2024-12 with `provenance = "off"`, the events staying. On a terminal the question of `--kinds 4` is
/// `Type the kinds to confirm: `: an input that ends there and the answer `5` change nothing and exit 2, the answer `4`
/// rewrites kind 4 at `lean`. Each refusal and dry run changes nothing. Source of truth: docs/spec/config.md#prune (the
/// three refusals), #kinds and #encrypted (the precedence, `encrypted = "lean"` by default), docs/spec/cli.md#prune
/// (the plan of `--kinds 4 --to lean` and its question), the planted rows.
#[tokio::test]
async fn prune_reads_the_file() {
    let db = TempDb::with_views().await;
    two_months(&db).await;
    one_of(&db, 4).await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let untouched = (vec!["full".to_owned()], (2, 1), Vec::new());
    let lean = collect_file(
        "prune-kind-lean",
        "since = \"none\"\n",
        "\"4\" = \"lean\"\n",
    );
    let full = collect_file(
        "prune-kind-full",
        "since = \"none\"\n",
        "\"4\" = \"full\"\n",
    );
    let no_rule = collect_file("prune-kind-none", "since = \"none\"\n", "");
    let check = "check    bigbrotr.toml stores kind 4 as lean";
    let in_a_pipe = "\ncheck\tbigbrotr.toml stores kind 4 as lean ok\n";
    for (file, kind, code, text) in [
        (&lean, "4", 0, in_a_pipe),
        (&no_rule, "4", 0, in_a_pipe),
        (&full, "4", 2, "\"4\" = \"lean\""),
        (&no_rule, "1", 2, "\"1\" = \"lean\""),
    ] {
        let args = [
            "-c",
            file,
            "prune",
            "--kinds",
            kind,
            "--to",
            "lean",
            "--dry-run",
        ];
        let out = bigbrotr(&args, &env);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(code), "{file} {kind}: {said}");
        assert!(said.contains(text), "{file} {kind}: {said}");
        assert_eq!(forms(&db).await, untouched, "{file} {kind}");
    }

    let provenance = |name: &str, value: &str| {
        collect_file(
            name,
            &format!("since = \"all\"\nprovenance = \"{value}\"\n"),
            "",
        )
    };
    let all = provenance("prune-provenance-all", "all");
    let out = bigbrotr(
        &[
            "-c",
            &all,
            "prune",
            "--provenance",
            "--before",
            "2025-01",
            "--dry-run",
            "--json",
        ],
        &env,
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(problem_type(&out), "/docs/problems#prune-refused");
    assert_eq!(forms(&db).await, untouched);
    let off = provenance("prune-provenance-off", "off");
    let out = bigbrotr(
        &[
            "-c",
            &off,
            "prune",
            "--provenance",
            "--before",
            "2025-01",
            "--confirm=2025-01",
            "--json",
        ],
        &env,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (doc["what"].as_str(), doc["months"].clone()),
        (Some("provenance"), serde_json::json!([202_412]))
    );
    let dropped = (
        vec!["full".to_owned()],
        (0, 1),
        vec!["provenance".to_owned()],
    );
    assert_eq!(forms(&db).await, dropped);

    let kind = ["-c", lean.as_str(), "prune", "--kinds", "4", "--to", "lean"];
    let terminal =
        |args: &[&str], input| common::terminal::run(args, input, |script| only(script, &env));
    let (code, text) = terminal(&kind, "");
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains(check), "{text}");
    assert!(text.contains("Type the kinds to confirm: "), "{text}");
    assert!(text.contains("prune needs the kinds to go on"), "{text}");
    assert_eq!(forms(&db).await, dropped);
    let (code, text) = terminal(&kind, "5\n");
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains("the confirmation of prune does not name the object")
            && text.contains("prune --kinds 4 --to lean --confirm=4"),
        "{text}"
    );
    assert_eq!(forms(&db).await, dropped);
    let (code, text) = terminal(&kind, "4\n");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        forms(&db).await,
        (
            vec!["lean".to_owned()],
            (0, 1),
            vec!["provenance".to_owned(), "level".to_owned()]
        )
    );
}

/// Property: on a terminal `prune --kinds 4,1059 --to lean` prints one plan line and one `check` line per kind before
/// its question, and the answer `4,1059` rewrites both kinds. The old spelling is gone: `--kind 4` is a usage error,
/// and so are a list with an unknown name and an empty list, which never means every kind; each exits 2 and changes
/// nothing. Source of truth: docs/spec/cli.md#prune (the example), the levels of the planted rows by SQL.
#[tokio::test]
async fn kinds_plan_before_the_question() {
    let db = TempDb::with_views().await;
    two_months(&db).await;
    one_of(&db, 4).await;
    one_of(&db, 1059).await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let levels = async || -> Vec<(u16, String)> {
        db.clickhouse()
            .query("SELECT kind, toString(level) FROM events WHERE kind IN (4, 1059) ORDER BY kind")
            .fetch_all()
            .await
            .unwrap()
    };
    let at = |level: &str| [(4, level.to_owned()), (1059, level.to_owned())];
    let file = collect_file(
        "prune-kinds-lean",
        "since = \"none\"\n",
        "\"4\" = \"lean\"\n\"1059\" = \"lean\"\n",
    );
    for list in [
        &["--kind", "4", "--to", "lean", "--confirm=4"][..],
        &["--kinds", "4,dm", "--to", "lean", "--confirm=4,dm"],
        &["--kinds", "", "--to", "lean", "--confirm="],
    ] {
        let args = [&["-c", file.as_str(), "prune"][..], list].concat();
        let out = bigbrotr(&args, &env);
        assert_eq!(out.status.code(), Some(2), "{list:?}");
        assert_eq!(levels().await, at("full"), "{list:?}");
    }

    let args = ["-c", &file, "prune", "--kinds", "4,1059", "--to", "lean"];
    let (code, text) = common::terminal::run(&args, "4,1059\n", |script| only(script, &env));
    assert_eq!(code, Some(0), "{text}");
    let (plan, rest) = text.split_once("Type the kinds to confirm: ").unwrap();
    for kind in ["4", "1059"] {
        for line in [
            format!("kind {kind} full → lean · 1 row in 1 partition"),
            format!("check    bigbrotr.toml stores kind {kind} as lean"),
        ] {
            assert_eq!(plan.matches(&line).count(), 1, "{line}: {text}");
            assert!(!rest.contains(&line), "{line}: {text}");
        }
        assert!(
            rest.contains(&format!("rewrote 1 row of kind {kind} to lean")),
            "{text}"
        );
    }
    assert_eq!(levels().await, at("lean"));
}

/// Property: `scrub` and `doctor --full` say first that a person may stop them, and their documents hold it under
/// `stop`; `doctor` alone answers in seconds and has neither. SIGINT in the middle of `doctor --full`, which here waits
/// for a table that the test holds, ends it with exit 130 and the text that it writes nothing. Source of truth:
/// docs/spec/cli.md#output and #exit-codes.
#[tokio::test]
async fn long_commands_say_stop() {
    use std::io::{BufRead as _, Read as _};

    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let line = "stop\tsafe\tit writes nothing\n";
    let stop = serde_json::json!({"state": "safe", "detail": "it writes nothing"});
    for (args, says) in [
        (&["scrub"][..], true),
        (&["doctor", "--full"], true),
        (&["doctor"], false),
    ] {
        let out = bigbrotr(args, &env);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.starts_with(line), says, "{args:?}: {text}");
        let out = bigbrotr(&[args, &["--json"]].concat(), &env);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc.get("stop"), says.then_some(&stop), "{args:?}: {doc}");
    }

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE collect_stop IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    only(&mut command, &env);
    let mut child = command
        .args(["doctor", "--full"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert_eq!(first, line);
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let code = child.wait().unwrap().code();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert_eq!(code, Some(130), "{said}");
    assert!(
        said.contains("it writes nothing, so nothing was changed"),
        "{said}"
    );
}

/// Property: SIGINT ends `backup run` with exit 130, while it waits for the job lock that the test holds, and in its work,
/// here a read of a target that never answers: the text says how to tell whether the backup is complete, stdout holds the
/// problem alone, and no `job` row says that the run goes on. Source of truth: docs/spec/cli.md#exit-codes and #backup.
#[tokio::test]
async fn backup_run_ends_at_ctrl_c() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("backup_{}", db.name()));
    std::fs::create_dir_all(home.join("deploy/config")).unwrap();
    for name in bigbrotr_store::ops::backup::COPIED {
        std::fs::write(home.join("deploy/config").join(name), "").unwrap();
    }
    let secrets = Secrets(home.clone());
    secrets.file("credentials", b"id secret\n", 0o600);
    let credentials = home.join("credentials");
    // It takes connections and gives no answer.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let target = format!(
        "s3://bucket/x?endpoint=http://{}",
        silent.local_addr().unwrap()
    );
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_BACKUP_URL", target.as_str()),
        (
            "BIGBROTR_BACKUP_CREDENTIALS_FILE",
            credentials.to_str().unwrap(),
        ),
    ];
    let rows = db.postgres();
    rows.batch_execute("SELECT pg_advisory_lock(hashtext('backup'))")
        .await
        .unwrap();
    let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    let works = "SELECT EXISTS (SELECT 1 FROM job WHERE name = 'backup' AND state = 'running')";
    for (reached, left) in [(waits, &[][..]), (works, &["failed"])] {
        let mut run = command(&["backup", "run", "--json"], &env);
        let child = run
            .current_dir(&home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        while !rows
            .query_one(reached, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {}
        let pid = child.id().to_string();
        let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
        assert!(sent.success());
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(130), "{out:?}");
        let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
        let detail = problem["detail"].as_str().unwrap();
        assert!(detail.contains("stopped before its end"), "{problem}");
        let states =
            "SELECT coalesce(array_agg(state ORDER BY id), '{}') FROM job WHERE name = 'backup'";
        let states: Vec<String> = rows.query_one(states, &[]).await.unwrap().get(0);
        assert_eq!(states, left);
        rows.batch_execute("SELECT pg_advisory_unlock_all()")
            .await
            .unwrap();
    }
}

/// Property: `export` reads the npub of its folder from the key file: one that breaks a file rule ends it with exit 2
/// before an engine is asked, the text names the file and no byte of it, and with no key file the engine is the next
/// thing that is missing. Source of truth: docs/spec/data.md#export, "From where the source observed".
#[test]
fn export_reads_the_key_file() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("export_reads_the_key_file");
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = Secrets(dir);
    let secret = "5f".repeat(32);
    let key = |mode: u32| secrets.file("identity_key", format!("{secret}\n").as_bytes(), mode);
    let run = || {
        let env = [("BIGBROTR_SECRETS_DIR", secrets.dir())];
        let args = ["-c", &example(), "export", "--out", "never", "--json"];
        let out = command(&args, &env).output().unwrap();
        let text = String::from_utf8([out.stdout.clone(), out.stderr].concat()).unwrap();
        assert!(!text.contains(&secret), "{text}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), doc)
    };
    let (_, none) = run();
    assert_ne!(none["type"], "/docs/problems#export-refused", "{none}");
    key(0o644);
    let (code, doc) = run();
    assert_eq!(code, Some(2), "{doc}");
    assert_eq!(doc["type"], "/docs/problems#export-refused", "{doc}");
    assert!(
        doc["detail"].as_str().unwrap().contains("identity_key"),
        "{doc}"
    );
    key(0o600);
    assert_eq!(run().1, none);
}

/// Property: `refetch` takes the levels of the kinds from the file of `-c`: a dry run prints the plan of each kind, as
/// text and with `--json` as its document, and exits 0; a start that collect cannot serve exits 2 with
/// `refetch-refused`; `--cancel` with no refetch says so and exits 0. Source of truth: docs/spec/cli.md#refetch, on a
/// database with no event and no collect.
#[tokio::test]
async fn refetch_reads_the_file() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("refetch_{}", db.name()));
    std::fs::create_dir_all(&home).unwrap();
    let file = home.join("bigbrotr.toml");
    std::fs::write(
        &file,
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[collect.kinds]\n30023 = \"lean\"\n\
         [resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n",
    )
    .unwrap();
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
    ];
    let refetch = |args: &[&str], code: i32| {
        let args = [&["-c", file.to_str().unwrap(), "refetch"], args].concat();
        let out = bigbrotr(&args, &env);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let plan = ["--kinds", "30023", "--dry-run"];
    let text = refetch(&plan, 0);
    assert!(
        text.contains("kind 30023 lean\t0 events below it"),
        "{text}"
    );
    let doc: Value = serde_json::from_str(&refetch(&[&plan[..], &["--json"]].concat(), 0)).unwrap();
    assert_eq!(doc["format"], "bigbrotr.refetch/1");
    let kinds = serde_json::json!([{"kind": 30023, "level": "lean", "from": [], "events": 0, "no_holder": 0, "content_bytes": 0}]);
    assert_eq!((&doc["action"], &doc["kinds"]), (&"planned".into(), &kinds));
    let refused: Value =
        serde_json::from_str(&refetch(&["--kinds", "30023", "--json"], 2)).unwrap();
    assert_eq!(refused["type"], "/docs/problems#refetch-refused");
    let none = refetch(&["--cancel"], 0);
    assert!(none.contains("no refetch runs or waits"), "{none}");
}

/// Property: a word that is no UTF-8 ends `import` and `export` with exit 2 and a problem that shows the word, before
/// the configuration file is read, and a value that clap refuses for it is a usage error: none is a panic. Source of
/// truth: docs/spec/cli.md#import, "Which path", and #exit-codes.
#[test]
fn a_word_that_is_no_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let word = OsStr::from_bytes(b"dump\xff.jsonl");
    let [import, export, path, x] = ["import", "export", "--out", "x"].map(OsStr::new);
    let source = OsStr::new("--source");
    for (args, problem) in [
        (vec![import, word, source, x], "import-refused"),
        (vec![export, path, word], "export-refused"),
        (vec![import, x, source, word], "usage"),
    ] {
        let run = |json: bool| {
            let mut cmd = command(&["-c", "none.toml"], &[]);
            cmd.args(&args).args(json.then_some("--json"));
            let out = cmd.output().unwrap();
            assert_eq!(out.status.code(), Some(2), "{out:?}");
            out
        };
        let said = String::from_utf8(run(false).stderr).unwrap();
        assert!(said.starts_with("error: "), "{said}");
        let doc: Value = serde_json::from_slice(&run(true).stdout).unwrap();
        assert_eq!(doc["type"], format!("/docs/problems#{problem}"), "{doc}");
        if problem != "usage" {
            let shown = "dump\u{fffd}.jsonl is not UTF-8";
            assert!(said.contains(shown), "{said}");
            assert!(doc["detail"].as_str().unwrap().contains(shown), "{doc}");
        }
    }
}

/// Property: SIGINT ends `import` with exit 130 and the command that goes on, here while it waits for collect; that
/// command then ends with exit 3, because of the line that is no event, and its document says so. Source of truth:
/// docs/spec/cli.md#import and #exit-codes, and the row of the event.
#[tokio::test]
async fn import_ends_at_ctrl_c_and_goes_on() {
    use std::io::{BufRead as _, Read as _};

    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("import_{}", db.name()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("bigbrotr.toml"),
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n",
    )
    .unwrap();
    let event = Signer::from_secret([7; 32]).unwrap().sign(
        Template {
            created_at: 1_793_500_000,
            kind: Kind(1),
            tags: Vec::new(),
            content: "one".to_owned(),
        },
        [0; 32],
    );
    let dump = [event.to_json().as_slice(), b"\n{}\n"].concat();
    std::fs::write(home.join("dump.jsonl"), dump).unwrap();
    let import = || {
        let args = [
            "-c",
            "bigbrotr.toml",
            "import",
            "dump.jsonl",
            "--source",
            "x",
        ];
        let env = [
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ];
        let mut command = command(&args, &env);
        command.current_dir(&home);
        command
    };

    // The lock of collect with no `governor` row: no go-ahead.
    let lock = "x'6262636f6c6c6563'::bigint";
    db.postgres()
        .batch_execute(&format!("SELECT pg_advisory_lock({lock})"))
        .await
        .unwrap();
    let mut child = import()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let plan: Vec<String> = std::io::BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .take_while(|line| !line.starts_with("stop "))
        .collect();
    assert!(plan[0].starts_with("waits "), "{plan:?}");
    let source =
        "SELECT EXISTS (SELECT 1 FROM job WHERE name = 'import:1' AND checkpoint ? 'source')";
    let rows = db.postgres();
    while !rows.query_one(source, &[]).await.unwrap().get::<_, bool>(0) {}
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let code = child.wait().unwrap().code();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert_eq!(code, Some(130), "{said}");
    assert!(
        said.contains("bigbrotr -c bigbrotr.toml import dump.jsonl --source x: it goes on"),
        "{said}"
    );

    db.postgres()
        .batch_execute(&format!("SELECT pg_advisory_unlock({lock})"))
        .await
        .unwrap();
    let out = import().arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&doc["import_id"], &doc["ok"], &doc["events"]["new"]),
        (&Value::from(1), &Value::from(false), &Value::from(1)),
        "{doc}"
    );
    let stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events FINAL")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, 1);
    std::fs::remove_dir_all(&home).unwrap();
}

/// The `state` of the status row of maintain; `None` with no row.
async fn maintain_state(db: &TempDb) -> Option<String> {
    db.postgres()
        .query_opt("SELECT state FROM role_status WHERE role = 'maintain'", &[])
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// `bigbrotr maintain` with `env`, at its first tick: its status row says `idle`, or `running` with a job, at a time
/// after its start, so its start is over.
async fn maintain_ticks(db: &TempDb, env: &[(&str, String)]) -> common::role::Collect {
    let role = common::role::Collect::role("maintain", env, &[], Stdio::null());
    let ticked = "SELECT EXISTS (SELECT FROM role_status WHERE role = 'maintain' AND state <> 'stopped' AND at > since)";
    common::role::wait_until("the first tick of maintain", &role, || async {
        db.postgres()
            .query_one(ticked, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    })
    .await;
    role
}

/// SIGTERM ends `role` with exit 0, and its status row says `stopped`.
async fn maintain_stops(db: &TempDb, role: common::role::Collect) {
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(maintain_state(db).await.as_deref(), Some("stopped"));
}

/// Property: maintain on the file of `init --store nothing`, with no collect on the database, leaves a `governor` row that
/// `bigbrotr status` answers from, with exit 0, the verdict `ok` and no collect; 40 s after its start, past the 30 s in
/// which it judges no role, `RoleDown` has not fired. A job writes that row too: that each tick does is
/// `maintain::tick::tests::governor_row_with_no_collect`. Source of truth: docs/spec/config.md#questions (when
/// every kind is `skip`, collect does not run), docs/spec/flow.md#alerts (`RoleDown`) and #governor.
#[tokio::test]
async fn maintain_with_no_collect() {
    let db = TempDb::with_views().await;
    let config = collect_file(
        "maintain-no-collect",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n",
    );
    let (ch, pg) = urls(&db);
    let env = [
        ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".to_owned()),
        ("BIGBROTR_CONFIG", config),
        (
            "BIGBROTR_SEEDS",
            common::seeds(3_000_000).display().to_string(),
        ),
        ("BIGBROTR_CLICKHOUSE_URL", ch),
        ("BIGBROTR_POSTGRES_URL", pg),
    ];
    let role = maintain_ticks(&db, &env).await;
    common::role::wait_until("a governor row 40 s after the start", &role, || async {
        let sql = "SELECT EXISTS (SELECT FROM governor g, role_status r WHERE r.role = 'maintain' \
                   AND g.at > r.since + interval '40 s')";
        db.postgres()
            .query_one(sql, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    })
    .await;
    let fired = "SELECT since IS NOT NULL FROM alert_state WHERE alert = 'RoleDown'";
    let fired = db.postgres().query_one(fired, &[]).await.unwrap();
    assert!(!fired.get::<_, bool>(0), "RoleDown has fired");
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let out = bigbrotr(&["status", "--json"], &env);
    assert_eq!(out.status.code(), Some(0));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["verdict"]["state"], "ok", "{doc}");
    assert_eq!(doc["roles"]["collect"], Value::Null);
    maintain_stops(&db, role).await;
}

/// Property: a start of census or maintain that fails ends the word `stopped` of its row, so `RoleDown` judges it: with
/// a file that `config check` refuses (exit 2) and with a ClickHouse that does not answer (exit 1) the row says
/// `running`, `at` and `since` are of this start and `fields` are those of the last run but what it answered and
/// evaluated, so no reader takes this start for a role that is ready; the next start that fails
/// leaves the row as it is, so it grows old. A role that never ran gets no row; a PostgreSQL that does not answer, or
/// has no URL, changes no answer. Source of truth: docs/spec/data.md#postgresql (`role_status`), the rows written and
/// read here with SQL.
#[tokio::test]
async fn a_start_that_fails_grows_old() {
    let db = TempDb::with_views().await;
    let good = since_file("start-good", "2025-01-01");
    let broken = std::env::temp_dir().join(format!("bigbrotr-start-{}.toml", std::process::id()));
    std::fs::write(&broken, "[collect]\nno_such_key = 1\n").unwrap();
    let seeds = common::seeds(3_000_000).display().to_string();
    let (_, pg) = urls(&db);
    let nobody = "postgresql://bigbrotr:x@127.0.0.1:9/none";
    let start = |role: &str, config: &str, pg: Option<&str>| {
        let mut env = vec![
            ("BIGBROTR_CONFIG", config),
            ("BIGBROTR_SEEDS", seeds.as_str()),
            (
                "BIGBROTR_CLICKHOUSE_URL",
                "http://admin:none@127.0.0.1:9/none",
            ),
        ];
        env.extend(pg.map(|pg| ("BIGBROTR_POSTGRES_URL", pg)));
        let out = bigbrotr(&[role, "--json"], &env);
        (out.status.code(), problem_type(&out))
    };
    let row = async |role: &str| {
        db.postgres()
            .query_opt(
                "SELECT state, at::text, at = since, at > now() - interval '10 minutes', fields::text \
                 FROM role_status WHERE role = $1",
                &[&role],
            )
            .await
            .unwrap()
            .map(|r| {
                let text = |i| r.get::<_, String>(i);
                (text(0), text(1), r.get::<_, bool>(2), r.get::<_, bool>(3), text(4))
            })
    };
    let broken = broken.to_str().unwrap();
    let refused = (Some(2), "/docs/problems#config".to_owned());
    let down = (Some(1), "/docs/problems#store-unavailable".to_owned());
    for role in ["census", "maintain"] {
        assert_eq!(start(role, broken, Some(&pg)), refused);
        assert_eq!(row(role).await, None);
        for (config, want) in [(broken, &refused), (good.as_str(), &down)] {
            db.postgres()
                .execute(
                    "INSERT INTO role_status (role, at, state, since, fields) VALUES \
                     ($1, now() - interval '2 hours', 'stopped', now() - interval '3 hours', \
                      '{\"last\": 7, \"evaluated_ms\": 1}') \
                     ON CONFLICT (role) DO UPDATE SET at = excluded.at, state = 'stopped', since = excluded.since, \
                       fields = excluded.fields",
                    &[&role],
                )
                .await
                .unwrap();
            let stopped = row(role).await.unwrap();
            for pg in [Some(nobody), None] {
                assert_eq!(start(role, broken, pg), refused);
            }
            assert_eq!(row(role).await.unwrap(), stopped);

            assert_eq!(&start(role, config, Some(&pg)), want);
            let first = row(role).await.unwrap();
            assert_eq!(
                (first.0.as_str(), first.2, first.3, first.4.as_str()),
                ("running", true, true, "{\"last\": 7}")
            );
            assert_eq!(&start(role, config, Some(&pg)), want);
            assert_eq!(row(role).await.unwrap(), first);
        }
    }
    std::fs::remove_file(broken).unwrap();
}

/// Property: a prune killed after step 0, 2 or 3 is finished by the next start of `maintain`, before its first tick:
/// at that tick the `prune_log` row is `done` at step 3 and the month is gone; the role then runs until SIGTERM, which
/// ends it with exit 0 and the status row `stopped`. A prune that still runs in another process (its lock held) is
/// left to it: maintain goes on to its ticks and the row stays. A user that may not drop partitions changes nothing
/// and exits 2. Source of truth: docs/spec/data.md#prune-restart ("maintain at start ... before its first job"; no
/// lock: the action runs elsewhere), docs/spec/cli.md#short-commands (a role exits 0 after SIGTERM), the grants of
/// docs/spec/code.md#roles, and the rows read here with SQL.
#[tokio::test]
async fn maintain_finishes_a_stopped_prune() {
    let month = bigbrotr_store::ops::prune::Month::parse("2025-01").unwrap();
    let live = bigbrotr_store::ops::prune::History::LiveOnly;
    // A role does not start without a valid `bigbrotr.toml` (docs/spec/cli.md#short-commands).
    let config = since_file("maintain-prune", "2025-01-01");
    let seeds = common::seeds(3_000_000).display().to_string();
    for stop in [0u8, 2, 3] {
        let db = TempDb::with_views().await;
        two_months(&db).await;
        bigbrotr_store::ops::prune::before_with(
            db.store(),
            month,
            live,
            bigbrotr_store::ops::Hooks::killed(stop),
        )
        .await
        .unwrap();
        assert_eq!(pruned(&db).await.1, vec![("running".to_owned(), stop)]);
        let (ch, pg) = urls(&db);
        let env = |ch: &str| {
            [
                ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".to_owned()),
                ("BIGBROTR_CONFIG", config.clone()),
                ("BIGBROTR_SEEDS", seeds.clone()),
                ("BIGBROTR_CLICKHOUSE_URL", ch.to_owned()),
                ("BIGBROTR_POSTGRES_URL", pg.clone()),
            ]
        };
        if stop == 2 {
            // Another process holds the lock of the action: maintain goes on and leaves the row as it is.
            let holder = db
                .postgres()
                .query_one("SELECT pg_try_advisory_lock(hashtext('prune'))", &[])
                .await
                .unwrap();
            assert!(holder.get::<_, bool>(0));
            let role = maintain_ticks(&db, &env(&ch)).await;
            assert_eq!(pruned(&db).await.1, vec![("running".to_owned(), 2)]);
            maintain_stops(&db, role).await;
            db.postgres()
                .execute("SELECT pg_advisory_unlock(hashtext('prune'))", &[])
                .await
                .unwrap();
            // collect may not drop: refused, the row stays.
            let refused =
                env(&ch.replacen("//bigbrotr:", &format!("//{}:", db.user("collect")), 1));
            let refused: Vec<(&str, &str)> =
                refused.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let out = bigbrotr(&["maintain", "--json"], &refused);
            assert_eq!(out.status.code(), Some(2));
            assert_eq!(problem_type(&out), "/docs/problems#prune-refused");
            assert_eq!(pruned(&db).await.1, vec![("running".to_owned(), 2)]);
        }
        let role = maintain_ticks(&db, &env(&ch)).await;
        assert_eq!(
            pruned(&db).await,
            ((0, 1), vec![("done".to_owned(), 3)]),
            "step {stop}"
        );
        maintain_stops(&db, role).await;
    }
}

/// Property: `sql` through the binary, as `reader` with the password of `BIGBROTR_SECRETS_DIR/ch_reader`: `--json`
/// prints the one `bigbrotr.sql/1` document of the rows, a pipe gets one JSON object per row, the same objects; an id
/// written as admin comes back from `bb_event`, and from the raw table as hex; a value that is not UTF-8 is printed,
/// never refused, also from a literal with such an escape; a statement that chooses the form of its answer with a
/// setting exits 2 with `sql-refused`; the ClickHouse error on stderr is inert, and so are the problem and the rows of
/// `--json` (docs/spec/security.md#output); a statement over a limit of `bb_reader` exits 1 with the problem
/// `sql-failed` that holds the ClickHouse error; with no statement and no `clickhouse` program on PATH it exits 2 with
/// `sql-refused` and the command to run in the ClickHouse container. Source of truth: docs/spec/cli.md#sql and
/// #exit-codes, the rows of `numbers(3)` (UInt64, a JSON number), the profile of docs/spec/api.md#sql-limits
/// (`max_memory_usage` 4 GB CONST), and RFC 8259 section 7 (a `\u` escape is the same character).
#[tokio::test]
async fn sql_through_the_binary() {
    use std::os::unix::fs::PermissionsExt;
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let secrets = format!(
        "{}/{}",
        env!("CARGO_TARGET_TMPDIR"),
        bigbrotr_store::testkit::fresh_name()
    );
    std::fs::create_dir_all(&secrets).unwrap();
    let file = format!("{secrets}/ch_reader");
    std::fs::write(&file, format!("{}\n", db.clickhouse_password())).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let env = [
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_SECRETS_DIR", secrets.as_str()),
        // An empty folder: no clickhouse program.
        ("PATH", secrets.as_str()),
    ];
    let rows = "SELECT number AS n FROM numbers(3)";
    let out = bigbrotr(&["sql", rows, "--json"], &env);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "{\"format\":\"bigbrotr.sql/1\",\"ok\":true,\"items\":[{\"n\":0},{\"n\":1},{\"n\":2}],\"next\":null}\n"
    );
    let out = bigbrotr(&["sql", rows], &env);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n"
    );

    // As `tests/acceptance/install.sh` asks: `reader` returns a stored id from the view `bb.event` (`bb_event` in a
    // test database, docs/spec/code.md#isolation).
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('0a', 32)), 1797000000, unhex(repeat('0b', 32)), unhex(repeat('ab', 64)), [], \
             '', 0, 'full', 20000)",
        )
        .execute()
        .await
        .unwrap();
    let out = bigbrotr(&["sql", "SELECT id FROM bb_event"], &env);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{{\"id\":\"{}\"}}\n", "0b".repeat(32))
    );
    // The raw table holds the id as 32 bytes: a FixedString is its hex; a String that is not UTF-8 is `\x` and its
    // hex, never a refusal.
    let out = bigbrotr(
        &["sql", "SELECT id, unhex('00ff1b41') AS b FROM events"],
        &env,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "{{\"id\":\"{}\",\"b\":\"\\\\x00ff1b41\"}}\n",
            "0b".repeat(32)
        )
    );
    // The same for a literal whose escape is a byte that is not UTF-8.
    let out = bigbrotr(&["sql", "SELECT '\\xff' AS b"], &env);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "{\"b\":\"\\\\xff\"}\n"
    );
    // A statement that chooses the form of its answer with a setting is refused: its rows in that form would read
    // as a line of names, a line of types and two rows.
    let out = bigbrotr(
        &[
            "sql",
            "SELECT toString(number) AS s FROM numbers(4) SETTINGS default_format = 'JSONCompactEachRow'",
            "--json",
        ],
        &env,
    );
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#sql-refused");
    assert_eq!(
        doc["fix"][0],
        "leave default_format out: --json, --out x.csv and --out x.parquet choose the form"
    );
    // ClickHouse copies the value it failed on into its error: the text on stderr shows its escape sequences inert.
    let out = bigbrotr(
        &[
            "sql",
            "SELECT toUInt64(concat('ab', char(27), ']0;PWNED', char(7), char(27), '[2J')) AS x",
        ],
        &env,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        !out.stderr.iter().any(|b| matches!(b, 0x1b | 0x07)),
        "{:?}",
        out.stderr
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("ab\\u{001b}]0;PWNED\\u{0007}\\u{001b}[2J"),
        "{stderr}"
    );
    // With `--json`, the problem on stdout that holds such an error, with DEL, a C1 control and U+202E, and the row of
    // such a string: each a line with these characters as JSON escapes, which reads back as the same string.
    let hidden = "concat('ab', char(127), char(194, 133), char(226, 128, 174), 'cd')";
    let json_line = |out: &Output| -> Value {
        let line = String::from_utf8(out.stdout.clone()).unwrap();
        let body = line.strip_suffix('\n').unwrap();
        assert!(
            !body.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{body:?}"
        );
        serde_json::from_str(body).unwrap()
    };
    let failed = format!("SELECT toUInt64({hidden}) AS x");
    let out = bigbrotr(&["sql", &failed, "--json"], &env);
    assert_eq!(out.status.code(), Some(1));
    let doc = json_line(&out);
    assert_eq!(doc["type"], "/docs/problems#sql-failed");
    assert!(
        doc["detail"]
            .as_str()
            .unwrap()
            .contains("ab\u{7f}\u{85}\u{202e}cd"),
        "{doc}"
    );
    let row = format!("SELECT {hidden} AS s");
    let out = bigbrotr(&["sql", &row, "--json"], &env);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_line(&out)["items"][0]["s"], "ab\u{7f}\u{85}\u{202e}cd");

    let out = bigbrotr(
        &[
            "sql",
            "SELECT 1 SETTINGS max_memory_usage = 8000000000",
            "--json",
        ],
        &env,
    );
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#sql-failed");
    assert!(
        doc["detail"]
            .as_str()
            .unwrap()
            .contains("(SETTING_CONSTRAINT_VIOLATION)"),
        "{doc}"
    );

    let out = bigbrotr(&["sql", "--json"], &env);
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#sql-refused");
    assert_eq!(
        doc["fix"][0],
        format!(
            "docker compose exec clickhouse clickhouse client --user reader --database {} --ask-password",
            db.name()
        )
    );
}

/// The commands that dial a relay inside the budget that collect, the census and the CLI share
/// (docs/spec/collect.md#limits).
mod host {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use bigbrotr_core::url::canonical;
    use bigbrotr_replay::fixtures::synthetic_at;
    use bigbrotr_replay::{Class, Config, Handle, Rate, Server};
    use bigbrotr_store::coordination::Coordination;

    use super::*;
    use crate::common::role::RELAYS_AT;

    /// A replay relay of class `paged` on `RELAYS_AT`, with 5 events two hours old for step 3 of the probe.
    async fn relay() -> Handle {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let config = Config {
            corpus: synthetic_at(5, now - 7_200),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![Class::Paged],
            served_log: None,
        };
        Server::spawn_on(RELAYS_AT, config).await.unwrap()
    }

    /// The exit code and the `--json` document of `bigbrotr relay check <url>` on the pair of `db`, with PostgreSQL
    /// at `pg` and the name `relay.test` at `RELAYS_AT`. The process runs off the runtime that serves the relay.
    async fn probe(db: &TempDb, pg: &str, url: &str) -> (Option<i32>, Value) {
        probe_with(db, pg, url, &[]).await
    }

    /// [`probe`] with the flags `global` before the command.
    async fn probe_with(db: &TempDb, pg: &str, url: &str, global: &[&str]) -> (Option<i32>, Value) {
        let (ch, pg) = (urls(db).0, pg.to_owned());
        let hosts = format!("relay.test={RELAYS_AT}");
        let args: Vec<String> = [global, &["relay", "check", url, "--json"]]
            .concat()
            .iter()
            .map(|&arg| arg.to_owned())
            .collect();
        let out = tokio::task::spawn_blocking(move || {
            bigbrotr(
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
                &[
                    ("BIGBROTR_CLICKHOUSE_URL", &ch),
                    ("BIGBROTR_POSTGRES_URL", &pg),
                    ("BB_TEST_HOSTS", &hosts),
                ],
            )
        })
        .await
        .unwrap();
        (
            out.status.code(),
            serde_json::from_slice(&out.stdout).unwrap(),
        )
    }

    // Property: `relay check` sends the contact of `[identity]` of the file of `-c` in the `User-Agent` of its upgrade;
    // with a file whose contact is refused it exits 2, names the contact and opens no socket. Source of
    // truth: the upgrades that the replay server read and the form of docs/spec/config.md#identity.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check_carries_the_contact() {
        let db = TempDb::with_views().await;
        let pg = urls(&db).1;
        let net = relay().await;
        let url = format!("ws://relay.test:{}", net.addr(0).port());
        let path = format!("{}/{}.toml", env!("CARGO_TARGET_TMPDIR"), db.name());
        let write = |contact: &str| {
            std::fs::write(
                &path,
                format!("[resources]\nmemory = \"8GB\"\n[identity]\ncontact = \"{contact}\"\n"),
            )
            .unwrap();
        };

        write("ftp://example.org");
        let (code, doc) = probe_with(&db, &pg, &url, &["-c", &path]).await;
        assert_eq!(code, Some(2), "{doc}");
        assert_eq!(doc["type"], "/docs/problems#config", "{doc}");
        assert!(
            doc["detail"].as_str().unwrap().starts_with("contact = "),
            "{doc}"
        );
        assert!(net.counters(0).upgrades.is_empty());

        write("mailto:ops@example.org");
        let (code, doc) = probe_with(&db, &pg, &url, &["-c", &path]).await;
        assert_eq!(code, Some(0), "{doc}");
        let sent = net.counters(0).http;
        let agents: Vec<_> = sent.iter().map(|r| r.header("user-agent")).collect();
        let own = bigbrotr_net::USER_AGENT.strip_suffix(')').unwrap();
        let want = format!("{own}; mailto:ops@example.org)");
        assert_eq!(agents, [Some(want.as_str()); 3]);
    }

    // Property: `relay check` against a replay relay counts its new connections in the `conns_day` of the relay, not
    // of another relay of its host with a lower id; with the host's 60 connections taken, or the host paused, it exits
    // 1 with the end of the wait named, a minute later for the connections, and opens no socket; with PostgreSQL
    // unreachable it opens none either: no dial without its count. It writes no `checks` row. Its upgrade carries the
    // `User-Agent` of net. Source of truth: the upgrades that the replay server read, `relay_status` read by SQL, the
    // limits of docs/spec/collect.md#limits (60 to a host, one back each minute; the pause wins), and
    // docs/spec/cli.md#exit-codes (1: a retry later can pass).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_in_budget() {
        let db = TempDb::with_views().await;
        let pg = urls(&db).1;
        let net = relay().await;
        let url = format!("ws://relay.test:{}", net.addr(0).port());
        // Another relay of the host, with the lower id: the probe counts in the row of the relay it dials.
        let other = db
            .store()
            .relay_id(&canonical(&format!("{url}/other")).unwrap(), "operator")
            .await
            .unwrap();
        let relay = db
            .store()
            .relay_id(&canonical(&url).unwrap(), "operator")
            .await
            .unwrap();
        assert!(other.0 < relay.0);
        let key = i32::try_from(relay.0).unwrap();
        let upgrades = || net.counters(0).upgrades.len();
        let conns = async || -> i32 {
            db.postgres()
                .query_one(
                    "SELECT conns_day FROM relay_status WHERE relay = $1",
                    &[&key],
                )
                .await
                .unwrap()
                .get(0)
        };

        // The first connections of the relay's row: the open of the checks, the `GET` of the document, the class probe.
        let (code, doc) = probe(&db, &pg, &url).await;
        assert_eq!(code, Some(0), "{doc}");
        assert_eq!(doc["class"], "paged");
        assert_eq!(upgrades(), 2);
        let sent = net.counters(0).http;
        let agents: Vec<_> = sent.iter().map(|r| r.header("user-agent")).collect();
        assert_eq!(agents, [Some(bigbrotr_net::USER_AGENT); 3]);
        assert_eq!(conns().await, 3);

        // Restricted: no PostgreSQL, no count, no dial.
        let closed = format!(
            "postgres://bigbrotr:bigbrotr@127.0.0.1:{}/{}",
            closed_port(),
            db.name()
        );
        let (code, doc) = probe(&db, &closed, &url).await;
        assert_eq!(
            (code, doc["type"].as_str()),
            (Some(1), Some("/docs/problems#store-unavailable")),
            "{doc}"
        );
        assert_eq!(upgrades(), 2);

        // The host with its 60 taken, all by the other relay. A case in which one can be back runs again.
        let c = Coordination::connect(&pg).await.unwrap();
        let (code, doc, before, next) = loop {
            let at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            for _ in 0..60 {
                let at = UNIX_EPOCH + Duration::from_secs(at);
                c.count_connection(other, at).await.unwrap();
            }
            let (before, counted) = (upgrades(), conns().await);
            let (code, doc) = probe(&db, &pg, &url).await;
            let next = at + 60;
            if SystemTime::now() < UNIX_EPOCH + Duration::from_secs(next) {
                assert_eq!(conns().await, counted, "{doc}");
                break (code, doc, before, next);
            }
        };
        assert_eq!(
            (code, doc["type"].as_str()),
            (Some(1), Some("/docs/problems#probe-limit")),
            "{doc}"
        );
        assert_eq!(upgrades(), before);
        let (h, m, s) = (next / 3_600 % 24, next / 60 % 60, next % 60);
        let next = format!("{h:02}:{m:02}:{s:02} UTC");
        assert!(
            doc["detail"].as_str().unwrap().contains(&next),
            "{doc} {next}"
        );

        // A pause of the host: no dial until its end, the pause named before the spent budget.
        let until = SystemTime::now() + Duration::from_secs(7_200);
        c.pause_host(relay, SystemTime::now(), until, 7_200)
            .await
            .unwrap();
        let (code, doc) = probe(&db, &pg, &url).await;
        assert_eq!(
            (code, doc["type"].as_str()),
            (Some(1), Some("/docs/problems#host-paused")),
            "{doc}"
        );
        assert_eq!(upgrades(), before);

        let checks: u64 = db
            .clickhouse()
            .query("SELECT count() FROM checks")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(checks, 0);
    }
}

// Property: `--all` reads every page, so a list refuses it beside `--cursor`, which asks for one page: exit 2, before
// any engine is read. `relay show` and `event` print a list only with their list flags, so without one each page flag
// exits 2; a page size out of 1 to 500 and an empty cursor exit 2 also with `--all` near. Source of truth:
// docs/spec/cli.md#command-tree and #exit-codes, docs/spec/api.md#conventions (at most 500 rows).
#[test]
fn all_conflicts_with_cursor() {
    let id = "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b";
    let lists = [
        &["relay", "list"][..],
        &["relay", "show", "nos.lol", "--sessions"],
        &["relay", "show", "nos.lol", "--checks"],
        &["event", id, "--relays"],
        &["backup", "list"],
    ];
    let refused = |args: &[&str], with: &[&str], word: &str| {
        let out = bigbrotr(&[args, with].concat(), &[]);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "{args:?} {with:?}: {said}");
        assert!(said.contains(word), "{args:?} {with:?}: {said}");
        assert!(out.stdout.is_empty(), "{args:?} {with:?}");
    };
    for list in lists {
        refused(list, &["--all", "--cursor", "x"], "cannot be used with");
        refused(list, &["--cursor", "x", "--all"], "cannot be used with");
        refused(list, &["--all", "--limit", "0"], "1..=500");
        refused(list, &["--all", "--limit", "501"], "1..=500");
        refused(list, &["--cursor", ""], "a value is required");
    }
    for one in [&["relay", "show", "nos.lol"][..], &["event", id]] {
        for flag in [&["--all"][..], &["--limit", "5"], &["--cursor", "x"]] {
            refused(one, flag, "required arguments were not provided");
        }
    }
    let both = ["--sessions", "--checks"];
    refused(&["relay", "show", "nos.lol"], &both, "cannot be used with");
}

mod doc {
    use std::os::unix::fs::PermissionsExt;

    use bigbrotr_store::testkit::TempDb;
    use serde_json::{Value, json};

    use super::common::s3;
    use super::{bigbrotr, common, urls};

    /// The example of `BACKUP.json` in docs/spec/deploy.md#backup.
    fn manifest_of_the_spec() -> String {
        let deploy = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/deploy.md");
        let text = std::fs::read_to_string(deploy).unwrap();
        let start = text.find("{ \"format\": \"bigbrotr.backup/1\"").unwrap();
        let end = start + text[start..].find("\n```").unwrap();
        text[start..end].to_owned()
    }

    /// `out` is one line that starts with `format` then `ok`, and valid under the schema that `schema json` prints
    /// for the name of `format`.
    fn document(out: &std::process::Output, format: &str) -> Value {
        let text = String::from_utf8(out.stdout.clone()).unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(
            text.starts_with(&format!("{{\"format\":\"{format}\",\"ok\":true,")),
            "{text}"
        );
        assert_eq!(text.lines().count(), 1, "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        let name = format
            .strip_prefix("bigbrotr.")
            .and_then(|f| f.strip_suffix("/1"))
            .unwrap();
        let schema: Value =
            serde_json::from_slice(&bigbrotr(&["schema", "json", name], &[]).stdout).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &value, "$", &mut errors);
        assert!(errors.is_empty(), "{name}: {errors:#?}");
        value
    }

    /// Property: the documents of `backup list` and `key show` have the name of what they hold, and each is valid
    /// under the schema of that name: a target with no backup is a page with no item, one with the backup of the
    /// specification has its item, and `key show` has the key of its file, with its time in milliseconds. A backup id
    /// that the target does not hold is `not-found` with `what` `backup`. Source of truth: docs/spec/api.md#documents
    /// ("A document has the name of what it holds") and #errors, the example of `BACKUP.json` in
    /// docs/spec/deploy.md#backup, and the key file written here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lists_are_named_for_things() {
        let db = TempDb::with_views().await;
        let secrets = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(db.name());
        std::fs::create_dir(&secrets).unwrap();
        let secret = |name: &str, text: &str| {
            let path = secrets.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let credentials = secret("backup_credentials", s3::CREDENTIALS);
        // `backup verify` reads `disk_free_min` of the file.
        let config = secret(
            "bigbrotr.toml",
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\n",
        );
        let seeds = common::seeds(100_000).display().to_string();
        let url = s3::url(db.name());
        let target = s3::target(&url).await;
        let (ch, pg) = urls(&db);
        let backup = |args: &[&str]| {
            bigbrotr(
                &[&["backup"], args, &["--json"]].concat(),
                &[
                    ("BIGBROTR_CONFIG", &config),
                    ("BIGBROTR_SEEDS", &seeds),
                    ("BIGBROTR_CLICKHOUSE_URL", &ch),
                    ("BIGBROTR_POSTGRES_URL", &pg),
                    ("BIGBROTR_BACKUP_URL", &url),
                    ("BIGBROTR_BACKUP_CREDENTIALS_FILE", &credentials),
                ],
            )
        };
        let list = || document(&backup(&["list"]), "bigbrotr.backups/1");
        let empty = list();
        assert_eq!(empty["items"], json!([]));
        assert_eq!(empty["next"], Value::Null);

        let manifest = manifest_of_the_spec();
        target
            .put(
                "backups/2027-02-02T0300Z/BACKUP.json",
                manifest.into_bytes(),
            )
            .await
            .unwrap();
        let listed = list();
        // An id that the target does not hold, in a target that holds one and in the target with none.
        let unknown = backup(&["verify", "2027-02-03T0300Z"]);
        target.remove("backups").await.unwrap();
        for out in [unknown, backup(&["verify", "2027-02-02T0300Z"])] {
            assert_eq!(out.status.code(), Some(4), "{out:?}");
            let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(problem["type"], "/docs/problems#not-found");
            assert_eq!(
                (&problem["status"], &problem["what"]),
                (&json!(404), &json!("backup"))
            );
        }
        assert_eq!(
            listed["items"],
            json!([{
                "id": "2027-02-02T0300Z", "number": 34, "tag": null, "bytes_written": 612_004_118, "pieces": 1,
                "pieces_shared": 0, "parts": 2, "proven": 0, "trust": "damaged",
                "damaged": [
                    { "table": "events", "partition": "202701", "name": "events January 2027",
                      "detail": "pieces/events/202701/2027-01-05T0300Z is not at the target" },
                    { "table": "pg:relay", "partition": "", "name": "the PostgreSQL table relay",
                      "detail": "backups/2027-02-02T0300Z/postgres/relay.copy.zst is not at the target" }
                ],
                "take": false
            }])
        );

        let file = secret(
            "identity_key",
            "0000000000000000000000000000000000000000000000000000000000000003\n",
        );
        let written = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_810_631_460_250);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(written)
            .unwrap();
        let shown = bigbrotr(
            &["key", "show", "--json"],
            &[("BIGBROTR_SECRETS_DIR", secrets.to_str().unwrap())],
        );
        let shown = document(&shown, "bigbrotr.keys/1");
        assert_eq!(shown["keys"][0]["name"], "identity");
        assert_eq!(shown["keys"][0]["written_ms"], 1_810_631_460_250u64);
        std::fs::remove_dir_all(&secrets).unwrap();
    }
}
