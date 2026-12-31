//! The service s3 of compose.yaml (docs/spec/deploy.md#test-s3): its bucket for the tests, a target in it, and a record
//! that goes there and comes back.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::{self, ConfigFile, Run};
use bigbrotr_store::ops::restore::{self, Restore, RestoreDoc};
use bigbrotr_store::testkit::TempDb;

pub(crate) const BUCKET: &str = "bigbrotr-test";
/// The one key of the test S3 server (compose.yaml, `s3-identities`).
pub(crate) const CREDENTIALS: &str = "bigbrotr-test bigbrotr-test-secret\n";

/// `docker compose` on the compose.yaml of this checkout: the exit is the caller's.
fn compose(args: &[&str]) -> bool {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml");
    Command::new("docker")
        .args(["compose", "-f", file])
        .args(args)
        .output()
        .unwrap()
        .status
        .success()
}

/// The target `url`, in the bucket of the tests, once the server takes a write there.
pub(crate) async fn target(url: &str) -> Target {
    let target = Target::parse(url, || Ok(CREDENTIALS.to_owned())).unwrap();
    if std::env::var("BB_TEST_S3").is_err() {
        assert!(compose(&["up", "-d", "--wait", "--no-recreate", "s3"]));
    }
    if target.put("ready", b"ready".to_vec()).await.is_err() {
        // A new server has no bucket yet; the write after it says whether it has one now.
        let make = format!("echo 's3.bucket.create -name {BUCKET}' | weed shell");
        compose(&["exec", "-T", "s3", "sh", "-c", &make]);
        target.put("ready", b"ready".to_vec()).await.unwrap();
    }
    target
}

/// The URL of the folder `folder` of the bucket. A test takes a folder of its own, by the name of its database.
pub(crate) fn url(folder: &str) -> String {
    let server =
        std::env::var("BB_TEST_S3").unwrap_or_else(|_| "http://127.0.0.1:18333".to_owned());
    format!("s3://{BUCKET}/{folder}?endpoint={server}")
}

/// The id of a backup of `db` to `target` that starts at `at`, in Unix seconds.
pub(crate) async fn backup(db: &TempDb, target: &Target, at: u64) -> String {
    let run = Run {
        at: i64::try_from(at).unwrap(),
        tag: None,
        config: vec![ConfigFile {
            name: "bigbrotr.toml",
            bytes: b"[collect]\n".to_vec(),
        }],
        keep_days: None,
        take_over: false,
        lock_wait: Duration::from_secs(5),
        daily: false,
        s3_tries: 12,
    };
    backup::run(db.store(), target, run).await.unwrap().id
}

/// The backup `id` restored into a new database; nothing of it stays at the target.
pub(crate) async fn restored(target: &Target, id: &str) -> (TempDb, RestoreDoc) {
    let new = TempDb::unmigrated().await;
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.restored", new.name()));
    let restore = Restore {
        id,
        from: None,
        confirm: Some(id),
        secrets: Path::new("/nonexistent"),
        users: &[],
        config_out: &out,
        lock_wait: Duration::from_secs(5),
        s3_tries: 12,
        sample: 100,
    };
    let doc = restore::run(new.store(), target, &restore).await.unwrap();
    for folder in ["backups", "pieces"] {
        target.remove(folder).await.unwrap();
    }
    target.delete("INSTALLATION.json").await.unwrap();
    (new, doc)
}
