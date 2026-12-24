//! `restore` of the binary on a terminal: its plan, its question and what each answer does (docs/spec/cli.md#rules,
//! #backup). The backup is on the test S3 server (docs/spec/deploy.md#test-s3): the disk `backups` of the shared
//! ClickHouse is on the file system of its data, where `backup run` writes no `file://` target.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_store::migrations::users::USERS;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::backup::{BUCKET, CREDENTIALS, target};
use super::common::role::{clickhouse_admin_url, postgres_url};
use super::common::{copies, seeds, terminal};
use super::record::{self, Ev, HOUR, R};
use super::{bigbrotr, bigbrotr_in, problem, text};

const TAG: &str = "pre-0.3.0";
const QUESTION: &str = "Type the backup id to confirm: ";
/// A command of these tests that runs so long stands: `Hosts::command` then prints what waits. They take 1 to 10 s, and
/// the runner ends a test after 240 s.
const STANDS: Duration = Duration::from_secs(80);

/// A record, its tagged backup, and the empty engines of a new host.
struct Hosts {
    old: TempDb,
    new: TempDb,
    /// The folder where the command runs: its secret files and its configuration file.
    dir: PathBuf,
    url: String,
    id: String,
    plan: Value,
}

impl Hosts {
    /// The record holds one event.
    async fn new() -> Hosts {
        let old = record::database().await;
        let now = record::now_ms();
        record::registry(&old, &[R::active(1, "wss://r001.example", 1, "up")], now).await;
        one_event(&old, now).await;
        Hosts::of(old).await
    }

    async fn of(old: TempDb) -> Hosts {
        // Boxed: this future is part of the future of a test.
        let new = Box::pin(TempDb::unmigrated()).await;
        let dir =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("restore-{}", new.name()));
        std::fs::create_dir_all(&dir).unwrap();
        secret(&dir, "backup_credentials", CREDENTIALS);
        for user in USERS {
            // The password that the shared engine already gives every user, so the restore changes no login.
            secret(&dir, &format!("ch_{user}"), new.clickhouse_password());
        }
        std::fs::write(
            dir.join("bigbrotr.toml"),
            "[collect]\nrelays = [\"wss://r001.example\"]\n[resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n",
        )
        .unwrap();
        copies(&dir);
        let server =
            std::env::var("BB_TEST_S3").unwrap_or_else(|_| "http://127.0.0.1:18333".to_owned());
        let url = format!("s3://{BUCKET}/restore-{}?endpoint={server}", old.name());
        target(&url).await;
        let mut hosts = Hosts {
            old,
            new,
            dir,
            url,
            id: String::new(),
            plan: Value::Null,
        };
        let backup = hosts
            .document(&hosts.old, &["backup", "run", "--tag", TAG])
            .await;
        backup["id"].as_str().unwrap().clone_into(&mut hosts.id);
        hosts.plan = hosts
            .document(&hosts.new, &["restore", TAG, "--dry-run"])
            .await;
        hosts
    }

    fn env(&self, db: &TempDb) -> Vec<(&'static str, String)> {
        let file = |name: &str| self.dir.join(name).display().to_string();
        vec![
            ("BIGBROTR_CONFIG", file("bigbrotr.toml")),
            ("BIGBROTR_SEEDS", seeds(100_000).display().to_string()),
            ("BIGBROTR_SECRETS_DIR", self.dir.display().to_string()),
            (
                "BIGBROTR_BACKUP_CREDENTIALS_FILE",
                file("backup_credentials"),
            ),
            ("BIGBROTR_BACKUP_URL", self.url.clone()),
            ("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(db)),
            ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
        ]
    }

    /// What `run`, the command `args`, gives. It runs on a thread of its own: when it stands, the log of the test says once
    /// what waits, in which engine (`waits`), and the command goes on.
    async fn command<T: Send + 'static>(
        &self,
        args: &[&str],
        run: impl FnOnce(Vec<String>) -> T + Send + 'static,
    ) -> T {
        let owned = args.iter().map(|a| (*a).to_owned()).collect();
        let mut run = tokio::task::spawn_blocking(move || run(owned));
        if let Ok(out) = tokio::time::timeout(STANDS, &mut run).await {
            return out.unwrap();
        }
        eprintln!("{args:?} stands after {STANDS:?}");
        self.waits().await;
        run.await.unwrap()
    }

    /// Prints the sessions of PostgreSQL and the statements of ClickHouse on the two hosts: what each waits for, and in
    /// ClickHouse where its threads are. With none of them, the command itself waits, or its S3 server.
    async fn waits(&self) {
        let print = |engine, said: Result<Vec<String>, String>| match said {
            Ok(rows) => rows.iter().for_each(|row| eprintln!("{engine}: {row}")),
            Err(e) => eprintln!("{engine}: {e}"),
        };
        let names = [self.old.name(), self.new.name()];
        let sql = "SELECT concat_ws(' | ', pid, state, wait_event_type, wait_event, 'behind ' || \
                   pg_blocking_pids(pid)::text, now() - state_change, left(query, 200)) \
                   FROM pg_stat_activity WHERE datname IN ($1, $2) AND pid <> pg_backend_pid()";
        let rows = self
            .old
            .postgres()
            .query(sql, &[&names[0], &names[1]])
            .await;
        let rows = rows.map(|rows| rows.iter().map(|r| r.get(0)).collect());
        print("postgres", rows.map_err(|e| e.to_string()));
        let ours = "FROM system.processes WHERE query_id != queryID() AND (has(?, current_database) \
                    OR arrayExists(n -> position(query, n) > 0, ?))";
        for sql in [
            format!(
                "SELECT concat(toString(round(elapsed)), ' s | ', query_id, ' | ', \
                 substring(query, 1, 300)) {ours}"
            ),
            format!(
                "SELECT concat(query_id, ' ', thread_name, ': ', arrayStringConcat(arrayMap(f -> \
                 replaceRegexpOne(replaceAll(demangle(addressToSymbol(f)), '(anonymous namespace)::', ''), \
                 '[(<].*', ''), trace), ' < ')) \
                 FROM system.stack_trace WHERE query_id IN (SELECT query_id {ours}) \
                 SETTINGS allow_introspection_functions = 1"
            ),
        ] {
            let query = self.old.clickhouse().query(&sql);
            let query = query.bind(names.as_slice()).bind(names.as_slice());
            print(
                "clickhouse",
                query.fetch_all().await.map_err(|e| e.to_string()),
            );
        }
    }

    /// The document of `args --json` on `db`, exit 0.
    async fn document(&self, db: &TempDb, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        let (dir, env) = (self.dir.clone(), self.env(db));
        let run = move |args: Vec<String>| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            bigbrotr_in(&dir, &args, &env, "")
        };
        let out = self.command(&args, run).await;
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// `restore id` on the pseudo-terminal of the host of `db`, answered with `answer`.
    async fn restore(&self, db: &TempDb, id: &str, answer: &str) -> (Option<i32>, String) {
        let (dir, env, answer) = (self.dir.clone(), self.env(db), answer.to_owned());
        let run = move |args: Vec<String>| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            terminal::run(&args, &answer, |script| {
                script.envs(env).current_dir(dir);
            })
        };
        self.command(&["restore", id], run).await
    }

    /// The tables of the new host in both engines.
    async fn tables(&self) -> (u64, i64) {
        let ch = self
            .new
            .clickhouse()
            .query("SELECT count() FROM system.tables WHERE database = currentDatabase()")
            .fetch_one()
            .await
            .unwrap();
        let pg = "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema()";
        let pg = self.new.postgres().query_one(pg, &[]).await.unwrap();
        (ch, pg.get(0))
    }
}

impl Drop for Hosts {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A file under the rules of docs/spec/security.md#secrets.
fn secret(dir: &Path, name: &str, value: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("{}\n", value.trim_end())).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// One event of an hour before `now`, seen on relay 1. Its signature holds nothing: no test here restores it.
async fn one_event(db: &TempDb, now: i64) {
    let e = Ev {
        id: record::hex_of(1, 1),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: u64::try_from((now - HOUR) / 1000).unwrap(),
        tags: Vec::new(),
        content: "a note of a backup".to_owned(),
    };
    record::event(db, &e).await;
    record::sighting(db, &e, 1, now - HOUR).await;
}

// Property: on a terminal `restore <tag>` prints the plan (the id, the tag, the partitions and the size), then asks for
// the backup id; the id restores the backup, whose result ends the text with its id and exit 0, and the plan is not
// printed a second time. The record has no event: the time of a restore is that of its schema and of its rows. Source of
// truth: docs/spec/cli.md#backup (the example) and #exit-codes, the plan document of `--dry-run`, and the tables of the
// new host.
#[tokio::test]
async fn asks_on_terminal() {
    let hosts = Hosts::of(record::database().await).await;
    let (code, shown) = hosts
        .restore(&hosts.new, TAG, &format!("{}\n", hosts.id))
        .await;
    assert_eq!(code, Some(0), "{shown}");
    let (plan, result) = shown.split_once(QUESTION).unwrap();
    let head = format!(
        "Restore backup {} ({TAG}, {} partition, ",
        hosts.id, hosts.plan["partitions"]
    );
    assert!(plan.contains(&head), "{shown}");
    assert!(
        plan.contains(" MB)") && plan.contains("Both are empty"),
        "{shown}"
    );
    assert!(!result.contains("Restore backup"), "{shown}");
    assert!(result.contains("no event to check"), "{shown}");
    let done = format!(" backup {} ({TAG}) is restored; next:", hosts.id);
    assert!(result.contains(&done), "{shown}");
    assert_ne!(hosts.tables().await, (0, 0));
}

// Property: an answer that is not the id leaves the engines empty and exits 2 with the whole command as the way
// forward, and no text of the binary repeats it: another id, the tag, nothing, about 3,000 bytes that start with the id
// (a line of a terminal holds 4,095), and control characters; so does the end of the input. Hostile: the long and the
// control answers. Race: a row written while the question stands refuses the restore after the right answer. Source of
// truth: docs/spec/cli.md#rules and #backup ("the answer is the id"), and the tables of both engines read here.
#[tokio::test]
async fn wrong_answer_changes_nothing() {
    let hosts = Hosts::new().await;
    let long = format!("{}{}x\n", hosts.id, " ".repeat(3_000));
    let fix = format!("bigbrotr restore {TAG} --confirm={}", hosts.id);
    // Each answer, what the refusal says, and the texts that only a repeated answer can bring into it.
    for (answer, says, typed) in [
        (
            "2020-01-01T0000Z\n",
            "does not name the object",
            &["2020-01-01"][..],
        ),
        ("pre-0.3.0\n", "does not name the object", &["pre-0.3.0"]),
        ("\n", "does not name the object", &[]),
        (
            long.as_str(),
            "does not name the object",
            &[hosts.id.as_str(), "    x"],
        ),
        (
            "\u{202e}\u{9b}31m\n",
            "does not name the object",
            &["\u{202e}", "\u{9b}", "202e", "31m"],
        ),
        ("", "restore needs the backup id to go on", &[]),
    ] {
        let (code, shown) = hosts.restore(&hosts.new, TAG, answer).await;
        assert_eq!(code, Some(2), "{answer:?}: {shown}");
        let (_, after) = shown.split_once(QUESTION).unwrap();
        // The terminal echoes the answer, so the text of the binary is what follows it.
        let (_, said) = after.split_once("error:").unwrap();
        assert!(said.contains(says) && said.contains(&fix), "{shown}");
        // The way forward has the tag and the id by itself.
        let said = said.replace(&fix, "");
        for text in typed {
            assert!(!said.contains(text), "{text:?} of {answer:?}: {said}");
        }
        assert_eq!(hosts.tables().await, (0, 0), "{answer:?}");
    }

    let write = async || {
        let sql = "CREATE TABLE events (id UInt8) ENGINE = MergeTree ORDER BY id";
        record::ch(&hosts.new, sql).await;
        record::ch(&hosts.new, "INSERT INTO events VALUES (1)").await;
    };
    let (code, shown) = terminal::answer(
        &["restore", TAG],
        QUESTION,
        write,
        &format!("{}\n", hosts.id),
        |script| {
            script.envs(hosts.env(&hosts.new)).current_dir(&hosts.dir);
        },
    )
    .await;
    assert_eq!(code, Some(2), "{shown}");
    assert!(
        shown.contains("restore writes only into empty engines"),
        "{shown}"
    );
    assert_eq!(hosts.tables().await, (1, 0));
}

// Property: what refuses the plan refuses before any question, with the exit code and the problem of `--dry-run`: a
// host with a record (2) and an id that names no backup (4). A pipe gets no question either: without `--confirm` it
// exits 2 and names the flag. Source of truth: docs/spec/cli.md#backup and #exit-codes.
#[tokio::test]
async fn refusal_before_question() {
    let hosts = Hosts::new().await;
    for (db, id, code, says) in [
        (&hosts.old, TAG, 2, "restore writes only into empty engines"),
        (
            &hosts.new,
            "2020-01-01T0000Z",
            4,
            "no complete backup 2020-01-01T0000Z",
        ),
    ] {
        let (got, shown) = hosts.restore(db, id, &format!("{}\n", hosts.id)).await;
        assert_eq!(got, Some(code), "{shown}");
        assert!(!shown.contains(QUESTION) && shown.contains(says), "{shown}");
        let dry = bigbrotr(&["restore", id, "--dry-run", "--json"], &hosts.env(db), "");
        assert_eq!(dry.status.code(), Some(code), "{}", text(&dry.stderr));
        assert!(problem(&dry).starts_with("/docs/problems#"));
    }
    let out = bigbrotr(&["restore", TAG], &hosts.env(&hosts.new), "");
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    let whole = format!("bigbrotr restore {0} --confirm={0}", hosts.id);
    assert!(!said.contains(QUESTION) && said.contains(&whole), "{said}");
    assert_eq!(hosts.tables().await, (0, 0));
}

// Property: a refusal of `restore` is a problem of its own, not one of the backup, and its way forward ends with the
// whole command of the backup that was named, with the `--from` that was given: with no `--confirm`, with a wrong one,
// and for engines that hold a record, whose way forward says first where empty ones come from. Nothing is written.
// Source of truth: docs/spec/api.md#errors (`restore-refused`), docs/spec/cli.md#rules ("a way forward is a whole
// command") and #backup.
#[tokio::test]
async fn refusals_are_of_the_restore() {
    let hosts = Hosts::new().await;
    let (id, url) = (hosts.id.as_str(), hosts.url.as_str());
    let whole = format!("bigbrotr restore {id} --confirm={id}");
    let from = format!("bigbrotr restore {id} --from '{url}' --confirm={id}");
    let confirm = format!("--confirm={id}");
    let elsewhere = format!(
        "on a new host, or here after docker compose down and with a new data folder (BIGBROTR_DATA in .env): \
         bigbrotr config env, docker compose \
         up -d clickhouse postgres, then: {whole}"
    );
    for (db, args, says, fix) in [
        (&hosts.new, &["restore", TAG][..], "needs its id", &whole),
        (
            &hosts.new,
            &["restore", TAG, "--from", url],
            "needs its id",
            &from,
        ),
        (
            &hosts.new,
            &["restore", id, "--confirm=before-0.2.0"],
            "is not the id of backup",
            &whole,
        ),
        (
            &hosts.old,
            &["restore", id, &confirm],
            "restore writes only into empty engines",
            &elsewhere,
        ),
    ] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &hosts.env(db), "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(problem(&out), "/docs/problems#restore-refused", "{args:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["title"], "the restore was refused");
        let detail = doc["detail"].as_str().unwrap();
        assert!(
            detail.contains(says) && detail.ends_with("; nothing was written"),
            "{detail}"
        );
        assert_eq!(doc["fix"], serde_json::json!([fix]), "{args:?}");
    }
    assert_eq!(hosts.tables().await, (0, 0));
}
