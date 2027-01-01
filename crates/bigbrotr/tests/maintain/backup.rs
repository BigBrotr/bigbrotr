//! A backup and a restore as a person makes them: by `bigbrotr backup` and `bigbrotr restore`, beside a maintain that works.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use bigbrotr_replay::{Class, Config, Nip77, Rate, Server};
use bigbrotr_store::save;
use bigbrotr_store::testkit::{ObjectStore, object_store};

use serde_json::json;

use super::*;
use crate::common::role::{RELAYS_AT, recent, urls};

/// The folders in which the two installations of a test run their commands, and the target that both name.
struct Place {
    folder: PathBuf,
    target: ObjectStore,
}

/// The settings of the installation that is saved: its data is on another disk of its machine, and it publishes.
const OLD: &str = "# mine
[collect]
relays = [\"wss://old.example.org\"]
[keep]
text_max = \"16KiB\"  # no long ones
[machine]
data = \"/mnt/old/bigbrotr\"
project = \"old\"
sql_port = 18999
[monitor]
publish = true
publish_to = [\"wss://relay.example.org\"]
";

impl Place {
    async fn of(db: &TempDb) -> Place {
        let folder =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("backup-{}", db.name()));
        for name in ["old", "new", "third"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        // As `bigbrotr apply` leaves it.
        let copies = folder.join("old").join(save::COPIES);
        std::fs::create_dir_all(&copies).unwrap();
        std::fs::write(copies.join(save::COPIED), OLD).unwrap();
        let target = object_store(db.name()).await;
        Place { folder, target }
    }

    /// The environment of an installation on `db` that saves here.
    fn env(&self, db: &TempDb) -> Vec<(&'static str, String)> {
        let mut env = env(db, &["wss://relay.example.org".to_owned()]);
        env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL" && *k != "BB_TEST_HOSTS");
        env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(db)));
        env.extend(self.target.env(&self.folder.join("keys")));
        env
    }

    fn command(&self, of: &str, args: &[&str], env: &[(&str, String)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command
            .args(args)
            .current_dir(self.folder.join(of))
            .stdin(Stdio::null());
        command.envs(env.iter().map(|(k, v)| (*k, v.as_str())));
        command
    }

    /// The folder `of` as `init --restore` makes it, with these flags: the copies are read at the target of `env`.
    fn made(&self, of: &str, flags: &[&str], env: &[(&str, String)]) {
        let value = |name| &env.iter().find(|(k, _)| *k == name).unwrap().1;
        let init = ["init", "--restore", value("BIGBROTR_BACKUP_URL")];
        self.says(of, &[&init[..], flags].concat(), &[], 0);
        let login = self.folder.join(of).join("secrets/backup_credentials");
        std::fs::copy(value("BIGBROTR_BACKUP_CREDENTIALS_FILE"), &login).unwrap();
        std::fs::set_permissions(login, Permissions::from_mode(0o600)).unwrap();
    }

    fn file(&self, of: &str) -> String {
        std::fs::read_to_string(self.folder.join(of).join("bigbrotr.toml")).unwrap()
    }

    /// The JSON document of `bigbrotr <args>`, which ends with `code`.
    fn says(&self, of: &str, args: &[&str], env: &[(&str, String)], code: i32) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        let out = self.command(of, &args, env).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {said}");
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// Property: what a person saved with `backup now`, beside a maintain that works and after a first try that was killed, comes
// back into new engines with `restore` and the maintain of the new installation, which is killed on its way: every event,
// every copy and the numbers of it. A file that went bad is named by `backup check`, and the next backup makes it good.
// The settings come back too, but for what is of the machine: and a publication is off, and said to be off, unless a person
// turned it on for the new one. Source of truth: the five events of this test, by SQL in both
// installations, and the file `OLD`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_saves_it_and_brings_it_back() {
    let (old, new) = (TempDb::new().await, TempDb::new().await);
    let place = Place::of(&old).await;
    Box::pin(events_of(&old, &[10, 40, 70, 120, 200])).await;
    let closed = "UPDATE collect_stop SET clean = true";
    old.postgres().batch_execute(closed).await.unwrap();
    let (env_old, env_new) = (place.env(&old), place.env(&new));
    let numbers = async |db: &TempDb| -> [u64; 4] {
        let mut all = [0; 4];
        for (n, sql) in [
            "SELECT count() FROM events FINAL",
            "SELECT count() FROM copy_changes FINAL",
            "SELECT toUInt64(sum(events)) FROM kind_hour WHERE number IN (SELECT number FROM counted_now)",
            "SELECT toUInt64(sum(cityHash64(tuple(*)))) FROM events FINAL",
        ]
        .into_iter()
        .enumerate()
        {
            all[n] = db.clickhouse().query(sql).fetch_one().await.unwrap();
        }
        all
    };

    let maintain = Collect::role("maintain", &env_old, &[], Stdio::null());
    wait_until("the first act", &maintain, || async {
        field(&old, "fields->'worker'").await.is_some()
    })
    .await;
    let mut first = place.command("old", &["backup", "now"], &env_old);
    let mut first = first.stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    first.kill().unwrap();
    first.wait().unwrap();
    wait_until("the count of all", &maintain, || async {
        numbers(&old).await[2] == 5
    })
    .await;
    wait_until("a backup of it", &maintain, || async {
        let now = place.command("old", &["backup", "now"], &env_old).output();
        let now = now.unwrap();
        eprintln!("{}", String::from_utf8_lossy(&now.stderr));
        now.status.success()
    })
    .await;
    let saved = place.says("old", &["backup"], &env_old, 0);
    assert_eq!(saved["nights"].as_array().unwrap().len(), 1, "{saved}");
    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    let before = numbers(&old).await;
    assert_eq!(before[..3], [5, 5, 5]);

    let files = place.target.files("").await.unwrap();
    let is_events = |path: &&String| path.contains("months/events") && path.ends_with(".parquet");
    let bad = files.keys().find(is_events).unwrap();
    let mut bytes = place.target.get(bad).await.unwrap().unwrap().to_vec();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    place.target.put(bad, bytes.into()).await.unwrap();
    let checked = place.says("old", &["backup", "check"], &env_old, 3);
    assert_eq!(checked["damaged"].as_array().unwrap().len(), 1, "{checked}");
    place.says("old", &["backup", "now"], &env_old, 0);
    let checked = place.says("old", &["backup", "check"], &env_old, 0);
    assert_eq!(checked["damaged"].as_array().unwrap().len(), 0, "{checked}");

    // One machine has the data in its own folder, and the other one on another disk; `apply` starts on both.
    place.made("new", &[], &env_new);
    let there = place.says("new", &["restore"], &env_new, 0);
    assert_eq!(
        (&there["begun"], numbers(&new).await),
        (&Value::Bool(false), [0; 4]),
        "{there}"
    );
    let night = there["plan"]["night"].as_str().unwrap();
    let begun = place.says("new", &["restore", "--confirm", night], &env_new, 0);
    assert_eq!(begun["begun"], true, "{begun}");
    assert_eq!(
        begun["kept"],
        json!(["machine.data", "machine.project", "backup.to"])
    );
    assert_eq!(begun["publication_off"], json!(["NIP-66"]));
    let (_, to) = (env_new.iter())
        .find(|(name, _)| *name == "BIGBROTR_BACKUP_URL")
        .unwrap();
    let data = "data = \"/mnt/old/bigbrotr\"\nproject = \"old\"";
    let off =
        format!("# turned off by restore {night}: set to true to publish again\npublish = false");
    let here = OLD
        .replace(data, "data = \"./data\"\nproject = \"new\"")
        .replace("publish = true", &off);
    assert_eq!(
        place.file("new"),
        format!("{here}\n[backup]\nto = \"{to}\"\n")
    );
    place.says("new", &["apply", "--no-start"], &[], 0);

    let third = TempDb::new().await;
    let env_third = place.env(&third);
    let other = place.folder.join("disk").display().to_string();
    let flags = [
        "--data",
        &other,
        "--relay",
        "wss://new.example.org",
        "--backup",
        "s3://other/place",
        "--set",
        "serve.port=17099",
        "--set",
        "monitor.publish=true",
    ];
    place.made("third", &flags, &env_third);
    let waits = place.file("third");
    assert!(
        waits.contains("relays = [] #") && waits.contains(&format!("to = \"{to}\" #")),
        "{waits}"
    );
    let begun = place.says("third", &["restore", "--confirm", night], &env_third, 0);
    assert_eq!(begun["publication_off"], json!([]), "{begun}");
    let here = OLD
        .replace(data, &format!("data = \"{other}\"\nproject = \"third\""))
        .replace("old.example.org", "new.example.org");
    assert_eq!(
        place.file("third"),
        format!("{here}\n[serve]\nport = 17099\n\n[backup]\nto = \"s3://other/place\"\n")
    );
    place.says("third", &["apply", "--no-start"], &[], 0);
    for months in [1, 3] {
        let maintain = Collect::role("maintain", &env_new, &[], Stdio::null());
        wait_until("some of it", &maintain, || async {
            numbers(&new).await[0] >= months
        })
        .await;
        maintain.kill();
    }
    let maintain = Collect::role("maintain", &env_new, &[], Stdio::null());
    wait_until("all of it", &maintain, || async {
        place.says("new", &["backup"], &env_new, 0)["restoring"].is_null()
    })
    .await;
    assert_eq!(numbers(&new).await, before);
    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
}

// Property: a backup that a person asks for has what was stored a minute ago: each event that a collect had written, with its
// copy, is there again after the restore in another folder, and the backup says so itself. Source of truth: the corpus of the
// relay. A collect, a backup and a restore of two installations: some 30 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_of_now_has_what_came_a_minute_ago() {
    let (old, new) = (TempDb::new().await, TempDb::new().await);
    let place = Place::of(&old).await;
    let (env_old, env_new) = (place.env(&old), place.env(&new));
    let corpus = recent(50);
    let mut want: Vec<String> = corpus.iter().map(|e| hex::encode(e.id.0)).collect();
    want.sort();
    let config = Config {
        corpus,
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![Class::Nip77(Nip77::default())],
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new());
    let net = net.await.unwrap();
    let ids = async |db: &TempDb| -> Vec<String> {
        let sql = "SELECT DISTINCT lower(hex(id)) AS hex FROM events WHERE id IN (SELECT id FROM copy_changes) ORDER BY hex";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let collect = Collect::spawn(&env(&old, &urls(&net)), &[], Stdio::null());
    wait_until("the relay is read", &collect, || async {
        ids(&old).await == want
    })
    .await;
    let said = place.says("old", &["backup", "now"], &env_old, 0);
    assert_eq!(
        (&said["events"], &said["held"]),
        (&json!(50), &json!(50)),
        "{said}"
    );
    let (ended, log) = collect.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");

    place.made("new", &[], &env_new);
    let there = place.says("new", &["restore"], &env_new, 0);
    let plan = &there["plan"];
    assert_eq!((&plan["held"], &plan["events"]), (&json!(50), &json!(50)));
    let night = plan["night"].as_str().unwrap();
    place.says("new", &["restore", "--confirm", night], &env_new, 0);
    let maintain = Collect::role("maintain", &env_new, &[], Stdio::null());
    wait_until("all of it", &maintain, || async {
        place.says("new", &["backup"], &env_new, 0)["restoring"].is_null()
    })
    .await;
    assert_eq!(ids(&new).await, want);
    let restored = &place.says("new", &["backup"], &env_new, 0)["restored"];
    assert_eq!(
        restored,
        &json!({ "night": night, "events": 50, "came": 50 })
    );
}
