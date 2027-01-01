//! An installation that moves: to the next release (docs/spec/deploy.md#upgrade) and to another host after a failure
//! (docs/guide/restore.md), each by the commands of its page, on the release stack. The truths: the ids of the
//! events that the test imported, the exit codes of docs/spec/cli.md#exit-codes, `docker inspect`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::testkit::fresh_name;
use serde_json::Value;

use super::Removed;
use super::stack::Release;

const RELAY: [&str; 2] = ["--relay", "wss://relay.example.com"];

/// The ids of the record, sorted.
fn record(release: &Release) -> String {
    release.admin("SELECT DISTINCT lower(hex(id)) AS id FROM bigbrotr.events ORDER BY id")
}

/// 200 events in the record of a running installation: their ids, sorted.
fn imported(release: &Release) -> String {
    let events = synthetic(200);
    let lines = events
        .iter()
        .flat_map(|e| [&e.to_json()[..], b"\n"].concat());
    fs::write(release.dir.join("events.jsonl"), lines.collect::<Vec<u8>>()).unwrap();
    release.bigbrotr(&["import", "events.jsonl", "--name", "test"]);
    let hex = |id: [u8; 32]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut ids: Vec<String> = events.iter().map(|e| hex(e.id.0)).collect();
    ids.sort();
    let whole = format!("{}\n", ids.join("\n"));
    assert_eq!(record(release), whole);
    whole
}

/// The disk of the backups, which a new host gets too: a folder on another file system than the data, as a backup has to
/// be. The backups of these tests are a few hundred KB.
struct Disk(Removed);

impl Disk {
    fn new() -> Disk {
        let folder = PathBuf::from("/dev/shm").join(fresh_name());
        fs::create_dir(&folder).unwrap();
        fs::create_dir(folder.join("backups")).unwrap();
        Disk(Removed(folder))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.0.join(name)
    }

    fn target(&self) -> String {
        format!("file://{}", self.path("backups").display())
    }
}

fn json(release: &Release, args: &[&str]) -> Value {
    serde_json::from_str(&release.bigbrotr(&[args, &["--json"]].concat())).unwrap()
}

/// The commands that `said`, the output of a command, gives as the next ones.
fn next_of(said: &str) -> Vec<&str> {
    said.lines()
        .filter_map(|line| line.strip_prefix("next\t")?.split('\t').next())
        .collect()
}

/// The folder of a candidate build, `next/` of the install folder: the `compose.yaml` of the release as version `to`.
fn candidate(release: &Release, to: &str) {
    let next = release.dir.join("next");
    fs::create_dir_all(&next).unwrap();
    let old = fs::read_to_string(release.dir.join("compose.yaml")).unwrap();
    let new = old.replacen(
        &format!("BigBrotr {}", super::stack::VERSION),
        &format!("BigBrotr {to}"),
        1,
    );
    assert_ne!(new, old);
    fs::write(next.join("compose.yaml"), new).unwrap();
    let sums = Command::new("sha256sum")
        .arg("compose.yaml")
        .current_dir(&next)
        .output();
    fs::write(next.join("SHA256SUMS"), sums.unwrap().stdout).unwrap();
}

pub(super) fn upgrade() {
    let disk = Disk::new();
    let release = Release::new(&[&RELAY[..], &["--backup", &disk.target()]].concat(), &[]);
    release.wait_for(&["collect"]);
    let whole = imported(&release);
    candidate(&release, "0.9.0");

    let made = || fs::read_to_string(release.dir.join("deploy/made")).unwrap();
    let old = made();
    let said = release.bigbrotr(&["upgrade", "--from", "next"]);
    let next = [
        "./bigbrotr migrate --dry-run",
        "docker compose up -d",
        "./bigbrotr doctor",
    ];
    assert_eq!(next_of(&said), next, "{said}");
    // The program of the new release has written its files, so a role waits for nothing but the start.
    assert_ne!(made(), old);
    let mut sums = release.command("sha256sum", &["-c", "deploy/made"]);
    let sums = super::stack::text(&sums.output().unwrap(), "sha256sum");
    assert!(sums.contains("\ncompose.yaml: OK\n"), "{sums}");
    release.up();
    release.bigbrotr(&["doctor"]);
    assert_eq!(record(&release), whole);
    let saved = json(&release, &["backup"]);
    assert_eq!(saved["saved"], saved["months"], "{saved}");
    assert_eq!(saved["nights"].as_array().unwrap().len(), 1, "{saved}");
    let compose = fs::read_to_string(release.dir.join("compose.yaml")).unwrap();
    assert!(compose.contains("BigBrotr 0.9.0"));
    assert!(release.dir.join("compose.yaml.0.1.0").is_file());
}

pub(super) fn restore_on_another_host() {
    let disk = Disk::new();
    let (whole, npub);
    {
        let old = Release::new(&[&RELAY[..], &["--backup", &disk.target()]].concat(), &[]);
        old.wait_for(&["collect"]);
        whole = imported(&old);
        old.bigbrotr(&["backup", "now"]);
        npub = json(&old, &["key", "show"])["keys"][0]["npub"].clone();
        fs::copy(
            old.dir.join("secrets/identity_key"),
            disk.path("identity_key"),
        )
        .unwrap();
    }
    // The old host is gone: the disk with its backups and the kept key are all that is left.
    let new = Release::for_a_restore(&disk.target(), &disk.path("identity_key"));
    let there = json(&new, &["restore"]);
    assert_eq!(there["begun"], false, "{there}");
    let night = there["plan"]["night"].as_str().unwrap();
    assert_eq!(there["installations"][0]["nights"][0], night, "{there}");
    let confirm = format!("--confirm={night}");
    let done = json(&new, &["restore", &confirm]);
    assert_eq!(done["begun"], true, "{done}");
    assert_eq!(done["settings"], "bigbrotr.toml", "{done}");
    new.bigbrotr(&["config", "check"]);
    new.up();
    super::until("the record is back", || {
        json(&new, &["backup"])["restoring"].is_null() && record(&new) == whole
    });
    new.bigbrotr(&["doctor", "--full"]);
    assert_eq!(json(&new, &["key", "show"])["keys"][0]["npub"], npub);
    let toml = fs::read_to_string(new.dir.join("bigbrotr.toml")).unwrap();
    assert!(toml.contains(RELAY[1]), "{toml}");

    // It saves itself beside what it came from, and takes nothing of that away.
    new.bigbrotr(&["backup", "now"]);
    let there = json(
        &new,
        &[
            "restore",
            "--of",
            there["installations"][0]["installation"].as_str().unwrap(),
        ],
    );
    assert_eq!(
        there["installations"].as_array().unwrap().len(),
        2,
        "{there}"
    );
}
