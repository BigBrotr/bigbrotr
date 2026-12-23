//! The release Compose with the files that `config env` generates, on real containers (docs/spec/deploy.md#compose-yaml,
//! #data-folder, #backup, docs/spec/security.md#secrets): ClickHouse as the owner of the folder, with the generated
//! `config.d` and `users.d`, and `config env` in the `cli` service, which sees the install folder and what is mounted.
//! The release compose.yaml is the block of docs/spec/deploy.md#compose-yaml until the file exists (#564); the images
//! are those of the development stack.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::testkit::fresh_name;
use serde_json::Value;

use super::cli::spec_compose;
use super::config_env::Install;
use super::{root, until};

const PASSWORD: &str = "the first password";

/// An install folder whose Compose project is its own, taken down with its networks at the end, also of a failed test.
struct Stack {
    install: Install,
    project: String,
}

impl Stack {
    fn new() -> Stack {
        let install = Install::new();
        install.write("compose.yaml", &spec_compose());
        // The images of this host; the seed list, which only a release binary has inside; no address of the host.
        let bin = "/usr/local/bin/bigbrotr";
        install.write(
            "compose.override.yaml",
            &format!(
                "services:
  clickhouse: {{image: \"clickhouse/clickhouse-server:26.8\", ports: !override []}}
  cli:
    image: postgres:18
    entrypoint: [{bin}]
    environment: {{BIGBROTR_SEEDS: /etc/bigbrotr/seeds.txt}}
    volumes:
      - {:?}
      - {:?}
networks:
  default: !override {{}}
",
                format!("{}:{bin}:ro", env!("CARGO_BIN_EXE_bigbrotr")),
                format!(
                    "{}:/etc/bigbrotr/seeds.txt:ro",
                    root().join("config/tracer-seeds.txt").display()
                ),
            ),
        );
        install.secret("ch_admin", PASSWORD);
        let stack = Stack {
            install,
            project: fresh_name(),
        };
        stack.set_env("");
        stack.install.config_env();
        stack
    }

    /// Your lines of `.env`: the facts of the machine with the name of the project, then `more`. The block stays, as
    /// Compose reads the memory limits from it.
    fn set_env(&self, more: &str) {
        let path = self.install.dir.join(".env");
        let block = fs::read_to_string(&path).unwrap();
        let block = block.find("# >>> bigbrotr").map_or("", |at| &block[at..]);
        let project = &self.project;
        self.install
            .set_env(&format!("COMPOSE_PROJECT_NAME={project}\n{more}{block}"));
    }

    fn compose(&self, args: &[&str]) -> Output {
        Command::new("docker")
            .arg("compose")
            .args(args)
            .current_dir(&self.install.dir)
            .env_clear()
            .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// `./bigbrotr <args> --json`: the exit code, and the document or the text of the failure.
    fn cli(&self, args: &[&str]) -> (i32, Value) {
        let run = ["run", "--rm", "-T", "cli", "--json"];
        let out = self.compose(&[&run[..], args].concat());
        let doc = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap(), doc)
    }

    /// The answer of ClickHouse to `sql` as `user`, from its own container or from another one; `Err` holds the error.
    fn ask(&self, from: From, user: &str, password: &str, sql: &str) -> Result<String, String> {
        let client = ["--user", user, "--password", password, "-q", sql];
        let place: &[&str] = match from {
            From::Inside => &["exec", "-T", "clickhouse", "clickhouse-client"],
            From::Another => &[
                "run",
                "--rm",
                "--no-deps",
                "-T",
                "--entrypoint",
                "clickhouse-client",
                "clickhouse",
                "--host",
                "clickhouse",
            ],
        };
        let out = self.compose(&[place, &client].concat());
        if out.status.success() {
            Ok(String::from_utf8(out.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    fn admin(&self, sql: &str) -> String {
        self.ask(From::Inside, "admin", PASSWORD, sql)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.compose(&["--profile", "*", "down", "-v", "--remove-orphans"]);
    }
}

/// Where a client runs: in the container of the server, or in another one on its network.
#[derive(Clone, Copy)]
enum From {
    Inside,
    Another,
}

// Property: the settings of the generated config.d are those of the server: the two storage policies, the disk of a
// file:// target, on which a BACKUP arrives in the folder of the host, owned by the operator, and the overlay of a small
// machine. Source of truth: the server's own system tables, the folder on the host, and the values of
// docs/spec/deploy.md#sizing and #backup.
fn the_server_has_the_generated_settings(stack: &Stack, backups: &Path) {
    let names = stack
        .admin("SELECT DISTINCT policy_name FROM system.storage_policies ORDER BY 1 FORMAT TSV");
    assert_eq!(names, "default\nderived\nrecord\n");
    let settings = stack.admin(
        "SELECT name, value FROM system.server_settings WHERE name IN ('background_pool_size', 'mark_cache_size', \
         'max_concurrent_queries', 'uncompressed_cache_size') ORDER BY name",
    );
    let want = "background_pool_size\t4\nmark_cache_size\t268435456\nmax_concurrent_queries\t20\n\
                uncompressed_cache_size\t0\n";
    assert_eq!(settings, want);
    let threads = stack.admin(
        "SELECT value FROM system.merge_tree_settings WHERE name LIKE 'number_of_free_entries_in_pool_to_%' AND name \
         NOT LIKE '%cleanup%' ORDER BY name",
    );
    assert_eq!(threads, "5\n6\n2\n");
    for sql in [
        "CREATE DATABASE bigbrotr",
        "CREATE TABLE bigbrotr.relay_canon (x UInt8) ENGINE = MergeTree ORDER BY x SETTINGS storage_policy = 'record'",
        "CREATE TABLE bigbrotr.other (x UInt8) ENGINE = MergeTree ORDER BY x SETTINGS storage_policy = 'derived'",
        "INSERT INTO bigbrotr.relay_canon VALUES (41)",
        "BACKUP TABLE bigbrotr.relay_canon TO Disk('backups', 'one') FORMAT Null",
    ] {
        stack.admin(sql);
    }
    let made = fs::metadata(backups.join("one/.backup")).unwrap();
    assert_eq!(made.uid(), fs::metadata(backups).unwrap().uid());
}

// Property: `admin` logs in from another container with the password of secrets/ch_admin, and may make users and named
// collections; `default` does not exist; `canon_loader` logs in from inside the container alone, with no password, and
// reads `bigbrotr.relay_canon` and no other table. Source of truth: the logins and the grants that ClickHouse enforces,
// and docs/spec/security.md#secrets.
fn the_users_are_the_generated_ones(stack: &Stack) {
    let one = |from: From, user: &str, password: &str| stack.ask(from, user, password, "SELECT 1");
    assert_eq!(one(From::Another, "admin", PASSWORD), Ok("1\n".into()));
    stack.admin("CREATE USER made IDENTIFIED WITH sha256_password BY 'x'");
    stack.admin("CREATE NAMED COLLECTION made AS url = 'http://x/'");
    let refused = |answer: Result<String, String>, code: &str| {
        let error = answer.expect_err(code);
        assert!(error.contains(code), "{error}");
    };
    refused(
        one(From::Inside, "admin", "another"),
        "AUTHENTICATION_FAILED",
    );
    refused(one(From::Inside, "default", ""), "AUTHENTICATION_FAILED");
    refused(
        one(From::Another, "canon_loader", ""),
        "AUTHENTICATION_FAILED",
    );
    let read = |table: &str| {
        stack.ask(
            From::Inside,
            "canon_loader",
            "",
            &format!("SELECT x FROM bigbrotr.{table}"),
        )
    };
    assert_eq!(read("relay_canon"), Ok("41\n".into()));
    refused(read("other"), "ACCESS_DENIED");
}

// Property: a new password of `admin` holds after config env alone, with no restart. Source of truth:
// docs/spec/deploy.md#secrets, and the login.
fn a_new_password_needs_no_restart(stack: &Stack) {
    let started = || stack.compose(&["ps", "-q", "clickhouse"]).stdout;
    let container = started();
    stack.install.secret("ch_admin", "the second password");
    let doc = stack.install.config_env();
    let files = doc["files"].to_string();
    assert_eq!(files, "[\"deploy/clickhouse/users.d/users.xml\",\".env\"]");
    until("the new password holds", || {
        stack
            .ask(From::Another, "admin", "the second password", "SELECT 1")
            .is_ok()
    });
    assert!(
        stack
            .ask(From::Another, "admin", PASSWORD, "SELECT 1")
            .is_err()
    );
    assert_eq!(started(), container);
}

// Property: the three cases above, on one ClickHouse of the release Compose with the generated files, on new folders.
#[test]
fn clickhouse_runs_on_the_generated_files() {
    let stack = Stack::new();
    let backups = stack.install.dir.with_file_name("backups");
    stack.set_env(&format!(
        "BIGBROTR_BACKUP_URL=file://{}\n",
        backups.display()
    ));
    stack.install.config_env();
    let up = stack.compose(&["up", "-d", "--wait", "clickhouse"]);
    assert!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let mut cases = Cases::default();
    cases.run("the_server_has_the_generated_settings", || {
        the_server_has_the_generated_settings(&stack, &backups);
    });
    cases.run("the_users_are_the_generated_ones", || {
        the_users_are_the_generated_ones(&stack);
    });
    cases.run("a_new_password_needs_no_restart", || {
        a_new_password_needs_no_restart(&stack);
    });
}

// Property: `./bigbrotr config env` in the `cli` container writes what a run on the host writes, and makes a missing
// folder of the install folder as the operator. A folder outside it, which no container sees before Compose mounts it,
// is neither made nor called good: the run names it with the command for the host. After that command, and with the
// mount that the run wrote, config check in the container reads its owner; a missing one, which Docker makes as root,
// is refused with the `chown` command. Sources of truth: the files of the run on the host, the owner of each folder on
// the host, docs/spec/deploy.md#data-folder.
#[test]
fn config_env_runs_in_the_cli() {
    let stack = Stack::new();
    let dir = &stack.install.dir;
    let generated = || {
        let files = [
            ".env",
            "deploy/compose.yaml",
            "deploy/clickhouse/users.d/users.xml",
        ];
        files.map(|name| fs::read_to_string(dir.join(name)).unwrap())
    };
    let of_the_host = generated();
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!((code, doc["files"].to_string()), (0, "[]".into()), "{doc}");

    // The cli reads the alert targets from the install folder: one that is there is on, a missing one is off.
    stack
        .install
        .secret("notify_url", "https://chat.example/hook");
    let (code, doc) = stack.cli(&["config", "check"]);
    assert_eq!(code, 0, "{doc}");
    let gaps = serde_json::json!(["backup none", "heartbeat off"]);
    assert_eq!(doc["setup"], gaps, "{doc}");
    fs::remove_file(dir.join("secrets/notify_url")).unwrap();

    fs::remove_file(dir.join("deploy/clickhouse/users.d/users.xml")).unwrap();
    fs::remove_dir(dir.join("data/postgres")).unwrap();
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["folders"].to_string(), "[\"./data/postgres\"]");
    assert_eq!(generated(), of_the_host);
    let uid = fs::metadata(dir).unwrap().uid();
    assert_eq!(fs::metadata(dir.join("data/postgres")).unwrap().uid(), uid);

    let data = dir.with_file_name("disk of mine");
    let folders = ["clickhouse", "postgres"].map(|name| data.join(name));
    stack.set_env(&format!("BIGBROTR_DATA='{}'\n", data.display()));
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["folders"].to_string(), "[]");
    let unseen = serde_json::json!(folders.each_ref().map(|f| f.to_str().unwrap()));
    assert_eq!(doc["not_mounted"], unseen);
    assert!(!data.exists());
    // The command as printed, without sudo: this user makes folders of its own.
    let make = doc["then"][0]
        .as_str()
        .unwrap()
        .strip_prefix("sudo ")
        .unwrap();
    let made = Command::new("sh").args(["-c", make]).status().unwrap();
    assert!(
        made.success() && folders.iter().all(|f| f.is_dir()),
        "{make}"
    );
    let (code, doc) = stack.cli(&["config", "check"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["files"]["generated_current"], true, "{doc}");
    assert_eq!(doc["files"]["not_mounted"].to_string(), "[]");
    assert!(doc["files"]["free_bytes"].as_u64().unwrap() > 0);

    let backups = dir.with_file_name("made by docker");
    let url = format!("BIGBROTR_BACKUP_URL='file://{}'\n", backups.display());
    stack.set_env(&url);
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(
        doc["not_mounted"],
        serde_json::json!([backups.to_str().unwrap()])
    );
    let (code, doc) = stack.cli(&["config", "check"]);
    assert_eq!(
        (code, fs::metadata(&backups).unwrap().uid()),
        (2, 0),
        "{doc}"
    );
    let error = &doc["errors"][0];
    assert_eq!(error["rule"], "bind-folder", "{doc}");
    let fix = format!("sudo chown -R {uid}:");
    assert!(error["message"].as_str().unwrap().contains(&fix), "{error}");
}
