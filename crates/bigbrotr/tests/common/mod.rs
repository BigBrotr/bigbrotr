//! The fixtures of the process tests: the seed list (`seed_list`), the roles (`role`), the schemas (`schema`), a
//! terminal (`terminal`), a backup target (`s3`), a proxy to an engine that a test turns off (`proxy`), a real relay
//! (`strfry`) and a history of two days (`history`).
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

pub(crate) mod history;
pub(crate) mod proxy;
pub(crate) mod role;
pub(crate) mod s3;
pub(crate) mod schema;
pub(crate) mod seed_list;
pub(crate) mod strfry;
pub(crate) mod terminal;

/// A port of 127.0.0.1 where nothing listens: bound, then closed.
pub(crate) fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The two copies that `config env` leaves for a backup in the install folder `dir` (docs/spec/deploy.md#install-files).
pub(crate) fn copies(dir: &std::path::Path) {
    let folder = dir.join("deploy/config");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["bigbrotr.toml", "env"] {
        std::fs::write(folder.join(name), "# a copy\n").unwrap();
    }
}

/// The rates whose fixture this process wrote.
static WRITTEN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// The file of the seed list fixture at a network rate of `rate` events a day, under the target folder of the tests:
/// written once per rate by each test process.
pub(crate) fn seeds(rate: u64) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("seeds");
    let path = dir.join(format!("seeds-{rate}.txt"));
    let mut written = WRITTEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if written.insert(rate) {
        std::fs::create_dir_all(&dir).unwrap();
        // Test processes run at once: each writes its own file, then renames it into place whole.
        let own = dir.join(format!("seeds-{rate}-{}.tmp", std::process::id()));
        std::fs::write(&own, seed_list::text(rate)).unwrap();
        std::fs::rename(&own, &path).unwrap();
    }
    path
}
