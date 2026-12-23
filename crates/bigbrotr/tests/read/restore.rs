//! `restore` of the binary on a terminal: its plan, its question and what each answer does (docs/spec/cli.md#rules,
//! #backup). The backup is on the test S3 server (docs/spec/deploy.md#test-s3): the disk `backups` of the shared
//! ClickHouse is on the file system of its data, where `backup run` writes no `file://` target.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::migrations::users::USERS;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::backup::{BUCKET, CREDENTIALS, target};
use super::common::role::{clickhouse_admin_url, postgres_url};
use super::common::{seeds, terminal};
use super::record::{self, Ev, HOUR, R};
use super::{bigbrotr, problem, text};

const TAG: &str = "pre-0.3.0";
const QUESTION: &str = "Type the backup id to confirm: ";

/// A record with one event, its tagged backup, and the empty engines of a new host.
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
    async fn new() -> Hosts {
        let old = record::database().await;
        let now = record::now_ms();
        record::registry(&old, &[R::active(1, "wss://r001.example", 1, "up")], now).await;
        one_event(&old, now).await;
        let new = TempDb::unmigrated().await;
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
        let backup = hosts.document(&hosts.old, &["backup", "run", "--tag", TAG]);
        backup["id"].as_str().unwrap().clone_into(&mut hosts.id);
        hosts.plan = hosts.document(&hosts.new, &["restore", TAG, "--dry-run"]);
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

    /// The document of `args --json` on `db`, exit 0.
    fn document(&self, db: &TempDb, args: &[&str]) -> Value {
        let out = bigbrotr(&[args, &["--json"]].concat(), &self.env(db), "");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// `restore id` on the pseudo-terminal of the host of `db`, answered with `answer`.
    fn restore(&self, db: &TempDb, id: &str, answer: &str) -> (Option<i32>, String) {
        terminal::run(&["restore", id], answer, |script| {
            script.envs(self.env(db)).current_dir(&self.dir);
        })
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One signed event of an hour before `now`, seen on relay 1: `restore` computes its id and its signature again.
async fn one_event(db: &TempDb, now: i64) {
    let at = u64::try_from((now - HOUR) / 1000).unwrap();
    let e = signed(
        &keys()[0],
        at,
        Kind(1),
        Vec::new(),
        "a note of a backup".to_owned(),
    );
    let seen = Ev {
        id: hex(&e.id.0),
        pubkey: hex(&e.pubkey.0),
        kind: 1,
        created_at: at,
        tags: Vec::new(),
        content: e.content.clone(),
    };
    record::event(db, &seen).await;
    // `event` writes no signature that holds.
    let sql = format!(
        "ALTER TABLE events UPDATE sig = unhex('{}') WHERE 1 SETTINGS mutations_sync = 1",
        hex(&e.sig)
    );
    record::ch(db, &sql).await;
    record::sighting(db, &seen, 1, now - HOUR).await;
}

// Property: on a terminal `restore <tag>` prints the plan (the id, the tag, the partitions and the size), then asks for
// the backup id; the id restores the backup, whose row is there and passes `doctor`, and the plan is not printed a
// second time. Source of truth: docs/spec/cli.md#backup (the example), the plan document of `--dry-run`, and the row
// written into the first host.
#[tokio::test]
async fn asks_on_terminal() {
    let hosts = Hosts::new().await;
    let (code, shown) = hosts.restore(&hosts.new, TAG, &format!("{}\n", hosts.id));
    assert_eq!(code, Some(0), "{shown}");
    let (plan, result) = shown.split_once(QUESTION).unwrap();
    let head = format!(
        "Restore backup {} ({TAG}, {} partitions, ",
        hosts.id, hosts.plan["partitions"]
    );
    assert!(plan.contains(&head), "{shown}");
    assert!(
        plan.contains(" MB)") && plan.contains("Both are empty"),
        "{shown}"
    );
    assert!(!result.contains("Restore backup"), "{shown}");
    let ids = async |db: &TempDb| -> Vec<String> {
        let sql = "SELECT hex(id) FROM events ORDER BY id";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let restored = ids(&hosts.new).await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored, ids(&hosts.old).await);
    let doctor = hosts.document(&hosts.new, &["doctor"]);
    assert_eq!(doctor["data"]["events"], 1, "{doctor}");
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
        let (code, shown) = hosts.restore(&hosts.new, TAG, answer);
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
        let (got, shown) = hosts.restore(db, id, &format!("{}\n", hosts.id));
        assert_eq!(got, Some(code), "{shown}");
        assert!(!shown.contains(QUESTION) && shown.contains(says), "{shown}");
        let dry = bigbrotr(&["restore", id, "--dry-run", "--json"], &hosts.env(db), "");
        assert_eq!(dry.status.code(), Some(code), "{}", text(&dry.stderr));
        assert!(problem(&dry).starts_with("/docs/problems#"));
    }
    let out = bigbrotr(&["restore", TAG], &hosts.env(&hosts.new), "");
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        !said.contains(QUESTION) && said.contains(&format!("--confirm={}", hosts.id)),
        "{said}"
    );
    assert_eq!(hosts.tables().await, (0, 0));
}
