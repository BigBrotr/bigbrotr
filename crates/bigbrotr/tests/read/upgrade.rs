//! `upgrade --from` of the binary in an install folder (docs/spec/cli.md#upgrade, "A candidate build"). The backup is
//! on the test S3 server (docs/spec/deploy.md#test-s3), as for `restore`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

use super::common::role::{clickhouse_admin_url, postgres_url};
use super::common::s3::{BUCKET, CREDENTIALS, target};
use super::common::{copies, seeds, terminal};
use super::record;
use super::text;

const OLD: &str = "# compose.yaml · BigBrotr 0.1.0 · attached to the release\nservices: {}\n";
/// The version of this binary, which names the file that keeps the old one.
const KEPT: &str = concat!("compose.yaml.", env!("CARGO_PKG_VERSION"));
/// A name that would clear a terminal.
const HOSTILE: &str = "x\u{1b}[2J";

/// An install folder, and beside it the folder of a candidate build.
struct Install {
    root: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl Install {
    fn new(name: &str) -> Install {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("upgrade-{name}-{}", std::process::id()));
        for folder in ["install", "next"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("install/compose.yaml"), OLD).unwrap();
        let install = Install {
            root,
            env: Vec::new(),
        };
        install.candidate(&format!(
            "# compose.yaml · BigBrotr 0.2.0-next · a candidate\nservices:\n  a:\n    image: b/{HOSTILE}:1\n"
        ));
        install
    }

    /// The two files of a candidate build, as `sha256sum` sums them.
    fn candidate(&self, compose: &str) {
        let next = self.root.join("next");
        std::fs::write(next.join("compose.yaml"), compose).unwrap();
        let out = Command::new("sha256sum")
            .arg("compose.yaml")
            .current_dir(&next)
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::write(next.join("SHA256SUMS"), out.stdout).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command
            .args(["upgrade", "--from", "../next"])
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(self.root.join("install"))
            .stdin(Stdio::null());
        command
    }

    fn upgrade(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Every file of the install folder, by its name.
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(self.root.join("install"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .map(|p| {
                let name = p.file_name().unwrap().to_str().unwrap().to_owned();
                (name, std::fs::read(p).unwrap())
            })
            .collect()
    }

    fn new_compose(&self) -> Vec<u8> {
        std::fs::read(self.root.join("next/compose.yaml")).unwrap()
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out.stderr)))
}

// Property: a changed byte of `compose.yaml` refuses the upgrade with exit 3, and a folder without `SHA256SUMS` with
// exit 2; nothing is written, also with `--confirm`. Source of truth: docs/spec/security.md#supply-chain,
// docs/spec/cli.md#upgrade.
#[test]
fn upgrade_checks_sha256sums() {
    let install = Install::new("sums");
    let before = install.files();
    let compose = install.root.join("next/compose.yaml");
    let mut bytes = std::fs::read(&compose).unwrap();
    *bytes.last_mut().unwrap() = b' ';
    std::fs::write(&compose, bytes).unwrap();
    let out = install.upgrade(&["--confirm=0.2.0", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(
        json(&out)["type"]
            .as_str()
            .unwrap()
            .ends_with("#upgrade-refused")
    );
    assert_eq!(install.files(), before);

    std::fs::remove_file(install.root.join("next/SHA256SUMS")).unwrap();
    let out = install.upgrade(&["--confirm=0.2.0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(install.files(), before);
}

// Property: `--dry-run` prints the tag of the backup and the two files, names the build as a candidate and changes
// nothing; a name of the new file reaches the terminal with its control characters visible. With that target a wrong
// `--confirm` is refused before the backup, and no text says that a target is missing. Source of truth:
// docs/spec/cli.md#upgrade and #rules.
#[test]
fn dry_run_writes_nothing() {
    let mut install = Install::new("dry");
    let before = install.files();
    let secrets = install.root.join("backup_credentials");
    std::fs::write(&secrets, CREDENTIALS).unwrap();
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
    // A target that nothing answers at: a dry run asks it nothing.
    install.env = vec![
        (
            "BIGBROTR_BACKUP_URL",
            "s3://bucket/a?endpoint=http://127.0.0.1:1".into(),
        ),
        (
            "BIGBROTR_BACKUP_CREDENTIALS_FILE",
            secrets.display().to_string(),
        ),
    ];
    let out = install.upgrade(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    for part in [
        "candidate build, not a release",
        "pre-0.2.0",
        &format!("would keep {KEPT}"),
        "would write compose.yaml (0.2.0-next)",
        "nothing was changed",
        "to upgrade:\tbigbrotr upgrade --from ../next",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
    let doc = json(&install.upgrade(&["--dry-run", "--json"]));
    assert_eq!(doc["format"], "bigbrotr.upgrade/1");
    assert_eq!(doc["backup"]["tag"], "pre-0.2.0");
    assert_eq!(doc["backup"]["target"], "s3://bucket/a");
    assert_eq!(install.files(), before);

    let out = install.upgrade(&["--confirm=wrong"]);
    let help = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{help}");
    assert!(
        help.contains("the confirmation of upgrade does not name the object")
            && help.contains("bigbrotr upgrade --from ../next --confirm=0.2.0"),
        "{help}"
    );
    assert!(
        !help.contains("without a backup target") && !help.contains("roll back"),
        "{help}"
    );
    assert_eq!(install.files(), before);
}

// Property: without a backup target the upgrade goes on only with the version: in a script it exits 2 and changes
// nothing, and prints the whole command; on a terminal a wrong answer changes nothing, and the version goes on; then
// `compose.yaml.<old>` is the old file and `compose.yaml` the new one. Source of truth: docs/spec/cli.md#upgrade and
// #rules, the files written here.
#[test]
fn no_target_needs_the_version() {
    let install = Install::new("target");
    let before = install.files();
    let out = install.upgrade(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let help = text(&out.stderr);
    assert!(
        help.contains("bigbrotr upgrade --from ../next --confirm=0.2.0"),
        "{help}"
    );
    let out = install.upgrade(&["--confirm=0.3.0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(install.files(), before);

    let answer = |answer: &str| {
        terminal::run(&["upgrade", "--from", "../next"], answer, |script| {
            script.current_dir(install.root.join("install"));
        })
    };
    assert_eq!(answer("0.1.0\n").0, Some(2));
    assert_eq!(install.files(), before);
    let (exit, shown) = answer("0.2.0\n");
    assert_eq!(exit, Some(0), "{shown}");
    assert!(shown.contains("roll back: not possible"), "{shown}");
    let wrote = BTreeMap::from([
        ("compose.yaml".to_owned(), install.new_compose()),
        (KEPT.to_owned(), OLD.as_bytes().to_vec()),
    ]);
    assert_eq!(install.files(), wrote);

    // Run again by the old binary, it does not write over the way back.
    let out = install.upgrade(&["--confirm=0.2.0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(install.files(), wrote);
}

// Property: with a target the backup `pre-<version>` is complete before `compose.yaml` changes: a target that refuses
// the backup leaves both files as they were, and after an upgrade `backup list` holds the tag, and the document names
// that backup. The target that refuses differs in its folder alone, which holds a `BACKUP.json` that is no manifest:
// the binary writes the bucket, the address and the key of its target into the collection that all tests share
// (docs/spec/deploy.md#test-s3). Restricted: the credentials of the target are never printed. Source of truth:
// docs/spec/deploy.md#upgrade (step 1), the backups that the target lists, the files written here.
#[tokio::test]
async fn backup_before_compose() {
    let mut install = Install::new("backup");
    let db = record::database().await;
    copies(&install.root.join("install"));
    let file = |name: &str| install.root.join(name).display().to_string();
    std::fs::write(file("backup_credentials"), CREDENTIALS).unwrap();
    let mode = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(file("backup_credentials"), mode).unwrap();
    std::fs::write(
        file("bigbrotr.toml"),
        "[collect]\nrelays = [\"wss://r001.example\"]\n[resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n",
    )
    .unwrap();
    let server =
        std::env::var("BB_TEST_S3").unwrap_or_else(|_| "http://127.0.0.1:18333".to_owned());
    let url = |folder: &str| format!("s3://{BUCKET}/{folder}-{}?endpoint={server}", db.name());
    let (refusing, taking) = (url("refuses"), url("upgrade"));
    target(&taking).await;
    let broken = "backups/2026-01-01T0000Z/BACKUP.json";
    let refuses = target(&refusing).await;
    refuses.put(broken, b"{}".to_vec()).await.unwrap();
    let env = |url: &str| {
        vec![
            ("BIGBROTR_CONFIG", file("bigbrotr.toml")),
            ("BIGBROTR_SEEDS", seeds(100_000).display().to_string()),
            (
                "BIGBROTR_BACKUP_CREDENTIALS_FILE",
                file("backup_credentials"),
            ),
            ("BIGBROTR_BACKUP_URL", url.to_owned()),
            ("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)),
            ("BIGBROTR_POSTGRES_URL", postgres_url(&db)),
        ]
    };

    let before = install.files();
    install.env = env(&refusing);
    let out = install.upgrade(&[]);
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for part in [broken, "that file was not changed"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(install.files(), before);
    refuses.delete(broken).await.unwrap();

    install.env = env(&taking);
    let out = install.upgrade(&["--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc = json(&out);
    assert_eq!(
        install.files(),
        BTreeMap::from([
            ("compose.yaml".to_owned(), install.new_compose()),
            (KEPT.to_owned(), OLD.as_bytes().to_vec()),
        ])
    );
    let list = super::bigbrotr(&["backup", "list", "--json"], &install.env, "");
    let list = json(&list);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let [listed, named] = [&list["items"][0], &doc["backup"]];
    assert_eq!(
        (&listed["id"], &listed["tag"]),
        (&named["id"], &named["tag"])
    );
    assert_eq!(listed["tag"], "pre-0.2.0");
    assert_eq!(listed["bytes_written"], named["bytes_written"]);
    let secret = CREDENTIALS.split_whitespace().last().unwrap();
    assert!(!text(&out.stdout).contains(secret) && !text(&out.stderr).contains(secret));
}
