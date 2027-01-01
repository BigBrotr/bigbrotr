//! A backup and a restore as a person makes them: by `bigbrotr backup` and `bigbrotr restore`, beside a maintain that works.

use std::path::PathBuf;

use bigbrotr_store::save;
use bigbrotr_store::testkit::{ObjectStore, object_store};

use super::*;

/// The folders in which the two installations of a test run their commands, and the target that both name.
struct Place {
    folder: PathBuf,
    target: ObjectStore,
}

impl Place {
    async fn of(db: &TempDb) -> Place {
        let folder =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("backup-{}", db.name()));
        for name in ["old", "new"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        // As `bigbrotr config env` leaves them.
        let copies = folder.join("old").join(save::COPIES);
        std::fs::create_dir_all(&copies).unwrap();
        for name in save::COPIED {
            std::fs::write(copies.join(name), "").unwrap();
        }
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
// Source of truth: the five events of this test, by SQL in both installations.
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

    let there = place.says("new", &["restore"], &env_new, 0);
    assert_eq!(
        (&there["begun"], numbers(&new).await),
        (&Value::Bool(false), [0; 4]),
        "{there}"
    );
    let night = there["plan"]["night"].as_str().unwrap();
    let begun = place.says("new", &["restore", "--confirm", night], &env_new, 0);
    assert_eq!(begun["begun"], true, "{begun}");
    assert!(place.folder.join("new/bigbrotr.toml").exists());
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
