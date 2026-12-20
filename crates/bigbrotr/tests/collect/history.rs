//! History of the role in a process: the environment that turns it on. What a crash leaves of a NIP-77 session is
//! the in-process test `collect::history::tests::wanted_survives_crash`; the SIGKILL is `kill_9_then_restart`.

use bigbrotr_store::testkit::TempDb;

/// The environment of `common::role::env` with `since = "3 days"` in its file.
pub(super) fn history_env(db: &TempDb, urls: &[String]) -> Vec<(&'static str, String)> {
    let mut env = super::common::role::env(db, urls);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let path = value.replace(".toml", "-history.toml");
            std::fs::write(
                &path,
                file.replacen("[collect]\n", "[collect]\nsince = \"3 days\"\n", 1),
            )
            .unwrap();
            *value = path;
        }
    }
    env
}
