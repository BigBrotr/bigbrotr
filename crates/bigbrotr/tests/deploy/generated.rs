//! The release Compose with the files that `config env` generates, on real containers (docs/spec/deploy.md#compose-yaml,
//! #data-folder, #backup, docs/spec/security.md#secrets): ClickHouse as the owner of the folder, with the generated
//! `config.d` and `users.d`, each role that reads a backup with its target, there and away, and `config env` in the
//! `cli` service, which sees the install folder and what is mounted.
//! The compose.yaml is the one of the release; the images are those of the development stack.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::migrations::users::USERS;
use bigbrotr_store::migrations::{CLICKHOUSE, STATISTICS, Target, statements};
use bigbrotr_store::testkit::fresh_name;
use serde_json::Value;

use super::config_env::Install;
use super::stack::release_compose;
use super::{EXEC, cores, read, root, until};

pub(super) const PASSWORD: &str = "the first password";

/// The image that runs the binary of this build, and where that binary and its seed list are in it: only a release binary
/// has the list inside.
pub(super) const BASE: &str = "postgres:18";
pub(super) const BIN: &str = "/usr/local/bin/bigbrotr";
pub(super) const SEEDS: &str = "/etc/bigbrotr/seeds.txt";

/// The ClickHouse image of compose.yaml.
const SERVER: &str = "clickhouse/clickhouse-server:26.8";

/// The two mounts, each as the short form that Compose and `docker run -v` read.
pub(super) fn mounts() -> [String; 2] {
    let seeds = root().join("config/tracer-seeds.txt");
    [
        format!("{}:{BIN}:ro", env!("CARGO_BIN_EXE_bigbrotr")),
        format!("{}:{SEEDS}:ro", seeds.display()),
    ]
}

/// The operator's additions that run this build in the install folder: the images of this host, and no address of the
/// host.
pub(super) fn this_build() -> String {
    let (mounts, cores) = (mounts(), cores());
    format!(
        "services:
  clickhouse: {{image: \"{SERVER}\", cpuset: \"{cores}\", ports: !override []}}
  postgres: {{cpuset: \"{cores}\"}}
  migrate: {{image: \"{BASE}\", cpuset: \"{cores}\"}}
  maintain: {{image: \"{BASE}\", cpuset: \"{cores}\"}}
  cli:
    cpuset: \"{cores}\"
    image: \"{BASE}\"
    entrypoint: [{BIN}]
    environment: {{BIGBROTR_SEEDS: {SEEDS}}}
    volumes: {mounts:?}
networks:
  default: !override {{}}
"
    )
}

/// An install folder whose Compose project is its own, taken down with its networks at the end, also of a failed test.
pub(super) struct Stack {
    pub(super) install: Install,
    pub(super) project: String,
}

impl Stack {
    pub(super) fn new() -> Stack {
        let install = Install::new();
        install.write("compose.yaml", &release_compose());
        install.write("compose.override.yaml", &this_build());
        install.secret("ch_admin", PASSWORD);
        // The other files that Compose mounts into migrate and maintain.
        for user in USERS {
            install.secret(&format!("ch_{user}"), PASSWORD);
        }
        install.secret("pg_bigbrotr", PASSWORD);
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

    pub(super) fn compose(&self, args: &[&str]) -> Output {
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
        let network = format!("{}_default", self.project);
        let out = match from {
            From::Inside => {
                let inside = [&EXEC[..], &["clickhouse", "clickhouse-client"]].concat();
                self.compose(&[&inside[..], &client].concat())
            }
            // No `compose run` of the service: that container is `clickhouse` for itself.
            From::Another => Command::new("docker")
                .args(["run", "--rm", "--network", &network])
                .args(["--entrypoint", "clickhouse-client", SERVER])
                .args(["--host", "clickhouse"])
                .args(client)
                .output()
                .unwrap(),
        };
        if out.status.success() {
            Ok(String::from_utf8(out.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    /// What `program` prints in a new container of `service`; `Err` holds the error.
    fn run_in(&self, service: &str, program: &str, args: &[&str]) -> Result<String, String> {
        let run = [
            "run",
            "--rm",
            "--no-deps",
            "-T",
            "--entrypoint",
            program,
            service,
        ];
        let out = self.compose(&[&run[..], args].concat());
        if out.status.success() {
            Ok(String::from_utf8(out.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    pub(super) fn admin(&self, sql: &str) -> String {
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
// machine, whose merge pool takes every table of the schema and every view that writes one. Source of truth: the schema
// file, the server's own system tables, the folder on the host, and the values of docs/spec/deploy.md#sizing and
// #backup.
fn the_server_has_the_generated_settings(stack: &Stack, backups: &Path) {
    let names = stack
        .admin("SELECT DISTINCT policy_name FROM system.storage_policies ORDER BY 1 FORMAT TSV");
    assert_eq!(names, "default\nderived\nrecord\n");
    let settings = stack.admin(
        "SELECT name, value FROM system.server_settings WHERE name IN ('background_pool_size', 'mark_cache_size', \
         'max_concurrent_queries', 'uncompressed_cache_size') ORDER BY name",
    );
    let want = "background_pool_size\t2\nmark_cache_size\t268435456\nmax_concurrent_queries\t58\n\
                uncompressed_cache_size\t0\n";
    assert_eq!(settings, want);
    let threads = stack.admin(
        "SELECT value FROM system.merge_tree_settings WHERE name LIKE 'number_of_free_entries_in_pool_to_%' AND name \
         NOT LIKE '%cleanup%' ORDER BY name",
    );
    assert_eq!(threads, "2\n3\n1\n");
    stack.admin("CREATE DATABASE small");
    let small = Target {
        database: "small".into(),
        reads_threads: 1,
    };
    let files = CLICKHOUSE
        .iter()
        .map(|m| m.sql)
        .chain([STATISTICS.as_str()]);
    let schema = files.flat_map(statements);
    let tables = schema.filter_map(|sql| {
        let at = ["CREATE TABLE ", "CREATE MATERIALIZED VIEW "].map(|head| sql.find(head));
        let at = at.into_iter().flatten().min()?;
        Some(small.statement(&sql[at..]))
    });
    let tables: Vec<String> = tables.collect();
    assert!(tables.len() > 90, "{}", tables.len());
    for some in tables.chunks(30) {
        stack.admin(&format!(
            "USE small; SET fsync_metadata = 0; {}",
            some.join(";\n")
        ));
    }
    stack.admin("DROP DATABASE small");
    for sql in [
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

// Property: a new password of `admin` holds after config env alone, with no restart; the files written again are the one
// with its hash, the sums and `.env`, and not the wrapper, whose commands are the same. Source of truth:
// docs/spec/deploy.md#secrets, and the login.
fn a_new_password_needs_no_restart(stack: &Stack) {
    let started = || stack.compose(&["ps", "-q", "clickhouse"]).stdout;
    let container = started();
    stack.install.secret("ch_admin", "the second password");
    let doc = stack.install.config_env();
    let written = ["deploy/clickhouse/users.d/users.xml", "deploy/made", ".env"];
    assert_eq!(doc["files"], serde_json::json!(written));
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

// Property: `migrate`, which looks for the backup before an upgrade, reads in its own container what a backup wrote at a
// file:// target, and the key of an s3:// target. Source of truth: the folder on the host and the file in secrets/.
fn migrate_reaches_the_target(stack: &Stack, backups: &Path) {
    let read = |file: &str| stack.run_in("migrate", "cat", &[file]);
    let manifest = fs::read_to_string(backups.join("one/.backup")).unwrap();
    assert_eq!(read("/backups/one/.backup"), Ok(manifest));

    let env = fs::read_to_string(stack.install.dir.join(".env")).unwrap();
    stack.install.secret("backup_credentials", "id key");
    stack.set_env("BIGBROTR_BACKUP_URL=s3://bucket/x\n");
    stack.install.config_env();
    assert_eq!(
        read("/run/secrets/backup_credentials"),
        Ok("id key\n".into())
    );
    stack.install.write(".env", &env);
    stack.install.config_env();
}

// Property: with the folder of a file:// target away, as with a disk that is not mounted, ClickHouse starts again with
// its data and the two roles that have the folder start too; only the BACKUP fails. So the archive goes on, and
// maintain is there to send BackupLate. Sources of truth: Docker, which starts the containers or not, the answers of
// ClickHouse, and the row "Backup late" of docs/spec/deploy.md#troubleshooting, whose restart brings the backup back.
fn a_target_that_is_away_stops_no_role(stack: &Stack, backups: &Path) {
    let away = backups.with_file_name("away");
    fs::rename(backups, &away).unwrap();
    for args in [
        &["stop", "clickhouse"][..],
        &["up", "-d", "--wait", "clickhouse"],
    ] {
        let out = stack.compose(args);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {error}");
    }
    assert_eq!(stack.admin("SELECT x FROM bigbrotr.relay_canon"), "41\n");
    let backup = "BACKUP TABLE bigbrotr.relay_canon TO Disk('backups', 'two')";
    let error = stack
        .ask(From::Inside, "admin", PASSWORD, backup)
        .unwrap_err();
    assert!(error.contains("Permission denied"), "{error}");
    for role in ["migrate", "maintain"] {
        assert_eq!(stack.run_in(role, "true", &[]), Ok(String::new()), "{role}");
    }
    fs::remove_dir(backups).expect("Docker made the missing folder, and nothing is in it");
    fs::rename(&away, backups).unwrap();
    // The folder is back: the server sees it after its container has started again.
    let out = stack.compose(&["restart", "clickhouse"]);
    assert!(out.status.success(), "{out:?}");
    until("ClickHouse answers after the restart", || {
        stack
            .ask(From::Inside, "admin", PASSWORD, "SELECT 1")
            .is_ok()
    });
    stack.admin(&format!("{backup} FORMAT Null"));
    assert!(backups.join("two/.backup").is_file());
}

// Property: the five cases above, on one ClickHouse of the release Compose with the generated files, on new folders.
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
    cases.run("migrate_reaches_the_target", || {
        migrate_reaches_the_target(&stack, &backups);
    });
    cases.run("a_target_that_is_away_stops_no_role", || {
        a_target_that_is_away_stops_no_role(&stack, &backups);
    });
    cases.run("a_new_password_needs_no_restart", || {
        a_new_password_needs_no_restart(&stack);
    });
}

/// A command in a container with the install folder `dir` at its place, and the folder `more.0` of this host at `more.1`.
/// The mounts are those of `docker run`, so nothing is made at the root of this host.
fn with_a_mount(dir: &Path, more: (&Path, &str), args: &[&str]) -> (i32, Value) {
    let [binary, seeds] = mounts();
    let own = fs::metadata(dir).unwrap();
    let user = format!("{}:{}", own.uid(), own.gid());
    let seeds_at = format!("BIGBROTR_SEEDS={SEEDS}");
    let mut docker = Command::new("docker");
    docker.args([
        "run",
        "--rm",
        "--user",
        &user,
        "-w",
        "/run/bigbrotr",
        "-e",
        &seeds_at,
    ]);
    let install = format!("{}:/run/bigbrotr", dir.display());
    let more = format!("{}:{}", more.0.display(), more.1);
    for volume in [&install, &more, &binary, &seeds] {
        docker.args(["-v", volume]);
    }
    docker.args(["--entrypoint", BIN, BASE, "--json", "-c", "bigbrotr.toml"]);
    let out = docker.args(args).output().unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap(), doc)
}

// Property: a data folder has any name that a person gives to a disk, also `/work` and one below the name of this program:
// config env mounts it into the `cli` at its own path, and with that mount both commands see it and its free space.
// Source of truth: the mounts that the run wrote, docs/spec/deploy.md#data-folder.
#[test]
fn a_data_folder_of_any_name() {
    let install = Install::new();
    let dir = &install.dir;
    let disk = dir.with_file_name("disk");
    for folder in ["clickhouse", "postgres"] {
        fs::create_dir_all(disk.join(folder)).unwrap();
    }
    for data in ["/work", "/work/disk", "/bigbrotr/data"] {
        install.set_env(&format!("BIGBROTR_DATA={data}\n"));
        let (code, doc) = with_a_mount(dir, (&disk, data), &["config", "env"]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["not_mounted"].to_string(), "[]", "{doc}");
        let compose = fs::read_to_string(dir.join("deploy/compose.yaml")).unwrap();
        let mount = format!("source: \"{data}\", target: \"{data}\"");
        assert_eq!(compose.matches(&mount).count(), 1, "{compose}");
        let (code, doc) = with_a_mount(dir, (&disk, data), &["config", "check"]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["files"]["not_mounted"].to_string(), "[]", "{doc}");
        assert!(doc["files"]["free_bytes"].as_u64().unwrap() > 0, "{doc}");
    }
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
    let ranking = "ranking off: set [rank] seeds, for example your own key";
    let gaps = serde_json::json!(["backup none", "heartbeat off", ranking]);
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
    let folders = ["clickhouse", "postgres", "disk"].map(|name| data.join(name));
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

    // The command for the host left out: Docker makes the folder that it mounts, as root.
    let data = dir.with_file_name("data by docker");
    stack.set_env(&format!("BIGBROTR_DATA='{}'\n", data.display()));
    assert_eq!(stack.cli(&["config", "env"]).0, 0);
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!((code, fs::metadata(&data).unwrap().uid()), (1, 0), "{doc}");
    let fix = doc["fix"][0].as_str().unwrap();
    assert!(
        fix.starts_with(&format!("sudo install -d -m 700 -o {uid} ")),
        "{fix}"
    );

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

// Property: a data folder of the host that the `cli` has not is said to be not mounted, by config env with the command
// for the host and by config check, and never taken for a folder that is there: a link that leaves the install folder,
// also through a second link or with a `/` at its end, and a folder at or below `/run/bigbrotr` and `/backups`, where the
// container has the install folder and the backup target. Nothing is made for it in those two, no free space is given,
// and the next command finds the install folder. A link to a folder inside is followed. Source of truth: the folders on
// the host.
#[test]
fn the_cli_names_a_folder_that_it_has_not() {
    let stack = Stack::new();
    let dir = &stack.install.dir;
    let of = |data: &str| {
        let folders = ["clickhouse", "postgres", "disk"].map(|name| format!("{data}/{name}"));
        serde_json::json!(folders)
    };
    let entries = |at: &Path| {
        let mut names: Vec<_> = fs::read_dir(at)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    // Both commands name the folders of `data`; the second one runs with what the first one wrote.
    let named = |data: &str| {
        let before = entries(dir);
        let (code, env) = stack.cli(&["config", "env"]);
        assert_eq!(code, 0, "{env}");
        assert_eq!(
            (&env["not_mounted"], &env["folders"]),
            (&of(data), &serde_json::json!([]))
        );
        let (code, check) = stack.cli(&["config", "check"]);
        assert_eq!(code, 0, "{check}");
        assert_eq!(check["files"]["not_mounted"], of(data), "{check}");
        assert_eq!(check["files"]["generated_current"], true, "{check}");
        assert!(check["files"]["free_bytes"].is_null(), "{check}");
        assert_eq!(entries(dir), before);
        env["then"][0].as_str().unwrap().to_owned()
    };

    let disk = dir.with_file_name("disk");
    let data = dir.join("data");
    fs::create_dir(&disk).unwrap();
    fs::remove_dir_all(&data).unwrap();
    let hop = dir.join("hop");
    for (target, second) in [
        (disk.as_path(), None),
        (Path::new("../disk"), None),
        (Path::new("hop/"), Some(&disk)),
    ] {
        symlink(target, &data).unwrap();
        if let Some(target) = second {
            symlink(target, &hop).unwrap();
        }
        let make = named("./data");
        // The command as printed, without sudo: this user makes folders of its own.
        let make = make.strip_prefix("sudo ").unwrap();
        let mut shell = Command::new("sh");
        let made = shell.args(["-c", make]).current_dir(dir).status().unwrap();
        assert!(
            made.success() && entries(&disk) == ["clickhouse", "disk", "postgres"],
            "{make}"
        );
        let doc = stack.install.config_env();
        assert_eq!(
            doc["folders"].to_string(),
            "[]",
            "the host sees them: {doc}"
        );
        fs::remove_file(&data).unwrap();
        fs::remove_dir_all(&disk).unwrap();
        fs::create_dir(&disk).unwrap();
    }
    // The links below the data folder: only the folder behind them is not mounted.
    fs::create_dir_all(data.join("postgres")).unwrap();
    symlink("hop", data.join("clickhouse")).unwrap();
    symlink(&disk, data.join("hop")).unwrap();
    let (code, doc) = stack.cli(&["config", "env"]);
    let clickhouse = serde_json::json!(["./data/clickhouse"]);
    assert_eq!((code, &doc["not_mounted"]), (0, &clickhouse), "{doc}");
    fs::remove_dir_all(&data).unwrap();

    fs::create_dir(dir.join("inside")).unwrap();
    symlink("inside", &data).unwrap();
    let (code, doc) = stack.cli(&["config", "env"]);
    assert_eq!((code, &doc["folders"]), (0, &of("./data")), "{doc}");
    let made = entries(&dir.join("inside"));
    assert_eq!(made, ["clickhouse", "disk", "postgres"]);

    // The folders below are mounted into no container of this test, so Docker makes none of them on this host.
    let backups = dir.with_file_name("backups");
    fs::create_dir(&backups).unwrap();
    let target = format!("BIGBROTR_BACKUP_URL='file://{}'\n", backups.display());
    stack.set_env(&target);
    stack.install.config_env();
    let name = fresh_name();
    for data in [
        "/run/bigbrotr",
        &format!("/run/bigbrotr/{name}"),
        &format!("/backups/{name}"),
    ] {
        stack.set_env(&format!("BIGBROTR_DATA={data}\n{target}"));
        named(data);
        assert!(entries(&backups).is_empty(), "{data}");
    }
}

// Property: the `cli` reads the owner of the folder of a `file://` target at `/backups`, whatever the name of the folder
// on the host, so one of another uid is refused with the `chown` command, for `/backups` itself and for a folder below
// the two mounts of the container too. After a change of the target `/backups` is still the earlier folder: the new one
// is said to be not mounted. Sources of truth: the uid of the folder on the host, docs/spec/deploy.md#data-folder. The
// containers get their mounts from `docker run`, so nothing is made at the root of this host.
#[test]
fn the_cli_reads_the_owner_at_the_mount_of_the_target() {
    let stack = Stack::new();
    let dir = &stack.install.dir;
    let uid = fs::metadata(dir).unwrap().uid();
    let mine = dir.with_file_name("mine");
    fs::create_dir(&mine).unwrap();
    // Docker makes it, as root.
    let of_root = dir.with_file_name("of root");
    let cli = |backups: &Path, args: &[&str]| with_a_mount(dir, (backups, "/backups"), args);
    let name = fresh_name();
    for folder in [
        "/backups".to_owned(),
        format!("/run/bigbrotr/{name}"),
        format!("/backups/{name}"),
    ] {
        stack.set_env(&format!("BIGBROTR_BACKUP_URL=file://{folder}\n"));
        let (code, doc) = cli(&of_root, &["config", "env"]);
        assert_eq!(
            (code, &doc["not_mounted"]),
            (0, &serde_json::json!([folder])),
            "{doc}"
        );
        let compose = fs::read_to_string(dir.join("deploy/compose.yaml")).unwrap();
        let source = format!("source: \"{folder}\", target: \"/backups\"");
        assert_eq!(compose.matches(&source).count(), 4, "{compose}");
        // The other mounts are those of the installation's own files, below `deploy/`.
        let own = compose.matches("source: ./deploy/").count();
        assert_eq!(compose.matches("source: ").count(), 4 + own, "{compose}");

        assert_eq!(fs::metadata(&of_root).unwrap().uid(), 0);
        let fix = format!("sudo chown -R {uid}:");
        let (code, doc) = cli(&of_root, &["config", "env"]);
        let title = format!("the folder {folder} is owned by uid 0, not by BIGBROTR_UID {uid}");
        assert_eq!((code, doc["title"].as_str().unwrap()), (2, title.as_str()));
        let step = |n: usize| doc["fix"][n].as_str().unwrap();
        assert!(step(0).starts_with("is its disk mounted?"), "{doc}");
        assert!(
            step(1).starts_with(&fix) && step(1).ends_with(&folder),
            "{doc}"
        );
        let (code, doc) = cli(&of_root, &["config", "check"]);
        assert_eq!(
            (code, &doc["errors"][0]["rule"]),
            (2, &serde_json::json!("bind-folder"))
        );

        let (code, doc) = cli(&mine, &["config", "check"]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["files"]["not_mounted"].to_string(), "[]");
    }
}

// Property: a block that lost a mark or its lines comes back whole: Compose starts nothing in such a folder, not the cli
// either, and the command of the refusal, which needs no Compose, writes the same `.env` again. The row of
// docs/spec/deploy.md#troubleshooting has the same command. It finds the keys too: the file has a value that needs one.
// Sources of truth: `.env` before the damage, the refusal of Compose, the text of the specification.
#[test]
fn a_lost_block_comes_back() {
    let stack = Stack::new();
    stack.install.secret("probe_key", &"1".repeat(64));
    stack.install.census("write_probe = true");
    stack.install.config_env();
    let dir = &stack.install.dir;
    let env = || fs::read_to_string(dir.join(".env")).unwrap();
    let whole = env();
    let (own, _) = whole.split_at(whole.find("# >>> bigbrotr").unwrap());
    stack
        .install
        .write(".env", &whole.replace("# <<< bigbrotr config env\n", ""));
    let (code, doc) = stack.cli(&["config", "env"]);
    let title = doc["title"].as_str().unwrap();
    assert!(
        code == 2 && title.contains("has no line that ends it"),
        "{doc}"
    );
    let command = doc["fix"][1].as_str().unwrap();

    stack.install.write(".env", own);
    let refused = stack.compose(&["run", "--rm", "-T", "cli", "config", "env"]);
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("required variable BIGBROTR_MEM_"), "{error}");
    assert_eq!(env(), own);

    // The command as printed, with the binary of this build in place of the release image.
    let image = |version: &str| format!(" ghcr.io/bigbrotr/bigbrotr:{version} ");
    let release = image(env!("CARGO_PKG_VERSION"));
    let [binary, seeds] = mounts();
    let here =
        format!(" -v '{binary}' -v '{seeds}' -e BIGBROTR_SEEDS={SEEDS} --entrypoint {BIN} {BASE} ");
    assert_eq!(command.matches(&release).count(), 1, "{command}");
    let mut shell = Command::new("sh");
    shell.args(["-c", &command.replace(&release, &here)]);
    let out = shell.current_dir(dir).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env(), whole);
    let in_the_text = format!("`{}`", command.replace(&release, &image("0.5.0")));
    assert!(
        read("docs/spec/deploy.md").contains(&in_the_text),
        "{in_the_text}"
    );
}
