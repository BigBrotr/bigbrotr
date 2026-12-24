//! The service s3 of compose.yaml (docs/spec/deploy.md#test-s3): its bucket for the tests, and a target in it.

use std::process::Command;

use bigbrotr_store::ops::backup::target::Target;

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
