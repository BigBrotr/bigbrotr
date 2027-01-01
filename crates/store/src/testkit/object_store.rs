//! The service `s3` of `compose.yaml`, for the tests of a target that is no folder. Its data is in memory, so what a test
//! writes goes with the test.

use std::fs::Permissions;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use bigbrotr_core::clock;
use bytes::Bytes;

use crate::Error;
use crate::save::Target;

const BUCKET: &str = "bigbrotr-test";

/// What a killed test left goes after this long; no test takes so long.
const LEFT_AFTER_MS: i64 = 3 * 3_600_000;

/// The folder of one test in the bucket of the tests. It goes at the end of the test, also of one that fails.
pub struct ObjectStore {
    folder: String,
    target: Target,
}

/// The folder `name`, which is that of the database of the test: `t_UNIXSECONDS_RANDOM`.
pub async fn object_store(name: &str) -> ObjectStore {
    if std::env::var_os(SERVER).is_none() {
        compose(&["up", "-d", "--wait", "--no-recreate", "s3"]);
    }
    let all = target("");
    if all.put("ready", Bytes::new()).await.is_err() {
        // A new server has no bucket.
        let make = format!("echo 's3.bucket.create -name {BUCKET}' | weed shell");
        compose(&["exec", "-T", "s3", "sh", "-c", &make]);
        let made = all.put("ready", Bytes::new()).await;
        made.expect("write into the new bucket");
    }
    leftovers(&all).await.expect("clean the bucket");
    ObjectStore {
        folder: name.to_owned(),
        target: target(name),
    }
}

impl ObjectStore {
    /// The environment of a program whose target is this folder. `keys`: a file that this writes.
    pub fn env(&self, keys: &Path) -> [(&'static str, String); 2] {
        std::fs::write(keys, KEYS).expect("write the keys");
        std::fs::set_permissions(keys, Permissions::from_mode(0o600)).expect("close the keys");
        [
            ("BIGBROTR_BACKUP_URL", url(&self.folder)),
            (
                "BIGBROTR_BACKUP_CREDENTIALS_FILE",
                keys.display().to_string(),
            ),
        ]
    }
}

impl Deref for ObjectStore {
    type Target = Target;

    fn deref(&self) -> &Target {
        &self.target
    }
}

impl Drop for ObjectStore {
    fn drop(&mut self) {
        let folder = self.folder.clone();
        // Drop cannot await, and the connections of `target` live in the runtime of the test.
        let removal = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(target(&folder).remove(""))
        });
        if !matches!(removal.join(), Ok(Ok(()))) {
            eprintln!("{BUCKET}/{}: not removed", self.folder);
        }
    }
}

/// Another server than that of `compose.yaml`.
const SERVER: &str = "BB_TEST_S3";

/// The one key of the service (compose.yaml, `s3-identities`).
const KEYS: &str = "bigbrotr-test bigbrotr-test-secret";

fn url(folder: &str) -> String {
    let server = std::env::var(SERVER).unwrap_or_else(|_| "http://127.0.0.1:18333".to_owned());
    format!("s3://{BUCKET}/{folder}?endpoint={server}")
}

fn target(folder: &str) -> Target {
    Target::parse(&url(folder), || Ok(KEYS.to_owned())).expect("the address of the test store")
}

async fn leftovers(all: &Target) -> Result<(), Error> {
    let since = (clock::now_ms() - LEFT_AFTER_MS) / 1_000;
    let since = format!("t_{since:010}_");
    for name in all.names("").await? {
        // A name sorts by its time.
        if name.starts_with("t_") && name < since {
            all.remove(&name).await?;
        }
    }
    Ok(())
}

/// `docker compose` on the `compose.yaml` of this checkout.
fn compose(args: &[&str]) {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml");
    let done = Command::new("docker")
        .args(["compose", "-f", file])
        .args(args)
        .output()
        .expect("docker runs");
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{args:?}: {said}");
}
