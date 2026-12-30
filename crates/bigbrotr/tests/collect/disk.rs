//! The one sync of an epoch in the program itself: `migrate`, collect and the census each prove by a folder that they are
//! on the disk of ClickHouse (docs/spec/flow.md#one-sync). The cut of the power is `tests/load/power-cut/run`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use bigbrotr_store::testkit::OwnClickHouse;
use serde_json::Value;

use super::common::role::epochs_of;
use super::history::history_env;
use super::*;

/// The secret files of the user step of `migrate`, each with the password that the users of the test have.
fn secrets(db: &TempDb) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("secrets_{}", db.name()));
    std::fs::create_dir_all(&dir).unwrap();
    for user in ["collect", "census", "reader", "reader_public"] {
        let file = dir.join(format!("ch_{user}"));
        std::fs::write(&file, db.clickhouse_password()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    dir
}

// disk::one_sync_from_migrate_to_the_clean_stop. Property: on an installation whose data folder is on a proven file
// system, `migrate` turns the sync of each insert off and `doctor` names the one form; then collect starts by itself,
// both of its lanes acknowledge epochs, and its clean stop leaves no epoch in the journal of live; and the census starts
// with the one call too. Source of truth: docs/spec/flow.md#one-sync, the settings in `system.tables`, the events that
// the relay gave, and `live_journal` by SQL. The ClickHouse is the test's own, as the shared one keeps its data in
// memory; Docker keeps its volume on ext4 or XFS, in `/` or in a folder right in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_sync_from_migrate_to_the_clean_stop() {
    let own = OwnClickHouse::start(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let db = TempDb::on_clickhouse(&own.url()).await;
    let url = |user: &str| {
        let login = format!("://{user}:{}@", db.clickhouse_password());
        format!("{}/{}", own.url().replacen("://", &login, 1), db.name())
    };
    let secrets = secrets(&db);
    let engines = |user: &str| {
        [
            ("BIGBROTR_CLICKHOUSE_URL", url(user)),
            ("BIGBROTR_POSTGRES_URL", postgres_url(&db)),
            ("BIGBROTR_DISK_DIR", "/".to_owned()),
        ]
    };
    let document = |command: &str| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args([command, "--json"])
            .env("BIGBROTR_CONFIG", "tests/migrate.toml")
            .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
            .env("BIGBROTR_SECRETS_DIR", &secrets)
            .envs(engines("bigbrotr"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{command}: {e}: {said}"))
    };
    let synced = async || -> Vec<String> {
        let sql = "SELECT name FROM system.tables WHERE database = currentDatabase() \
                   AND match(engine_full, 'fsync_after_insert = 1') ORDER BY name";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let before = synced().await;
    assert_eq!(document("doctor")["disk"]["epoch_sync"], "each_insert");
    assert_eq!(document("migrate")["ok"], true);
    let after = synced().await;
    let of_an_epoch: Vec<&String> = before.iter().filter(|t| !after.contains(t)).collect();
    assert_eq!(
        of_an_epoch,
        [
            "alias_tests",
            "by_arrival",
            "by_author",
            "by_time",
            "checks",
            "events",
            "hosts",
            "id_index",
            "relay_state_log",
            "relays",
            "rounds",
            "samples",
            "sessions",
            "sightings",
            "tags",
            "transitions",
        ]
    );
    assert!(after.iter().all(|t| before.contains(t)), "{after:?}");
    assert_eq!(document("doctor")["disk"]["epoch_sync"], "once");

    let now_s = u64::try_from(start::now_ms() / 1000).unwrap();
    let past = synthetic_at(20, now_s - 86_400);
    let net = replay(2, past, Rate::off()).await;
    let urls = urls(&net);
    let env_of = |user: &str| {
        let mut env = history_env(&db, &urls);
        env.retain(|(key, _)| *key != "BIGBROTR_CLICKHOUSE_URL");
        env.extend(engines(user));
        env
    };
    let own_user = db.user("collect");
    let c = Collect::spawn(&env_of(&own_user), &["-v"], Stdio::null());
    live_open(&db, &c, 2).await;
    for (i, event) in recent(20).into_iter().enumerate() {
        net.publish(i % 2, event);
    }
    wait_until("both lanes have the events", &c, || async {
        count(&db, "SELECT uniqExact(id) FROM sightings").await == 40
            && epochs_of(&db, &["bulk"]).await > 0
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let form = |log: &str| log.contains(r#""form":"once""#);
    assert!(form(&log), "log:\n{log}");
    let left = "SELECT count(*) FROM live_journal";
    let left: i64 = db.postgres().query_one(left, &[]).await.unwrap().get(0);
    assert_eq!(left, 0, "log:\n{log}");

    let census = Collect::role(
        "census",
        &env_of(&db.user("census")),
        &["-v"],
        Stdio::null(),
    );
    wait_until("the census starts", &census, || async {
        census.count("census starts") > 0
    })
    .await;
    let (status, log) = census.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(form(&log), "log:\n{log}");
    std::fs::remove_dir_all(&secrets).unwrap();
}
