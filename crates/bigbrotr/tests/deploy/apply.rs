//! How a change of the files of an installation reaches its roles (docs/spec/config.md#reload): two stacks of the release
//! Compose, one with an object store beside it; each case makes an edit and runs the commands of an operator.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::stack::{BUCKET, KEY, Release, docker, text, with_object_store};
use super::{EXEC, until};

const SERVICES: [&str; 7] = [
    "clickhouse",
    "postgres",
    "migrate",
    "collect",
    "census",
    "maintain",
    "serve",
];
const ROLES: [&str; 4] = ["collect", "census", "maintain", "serve"];

fn containers(release: &Release) -> BTreeMap<&'static str, String> {
    SERVICES.map(|s| (s, release.container(s))).into()
}

/// The services whose container `act` made again.
fn made_by(release: &Release, act: impl FnOnce()) -> BTreeSet<&'static str> {
    let before = containers(release);
    act();
    let after = containers(release);
    let changed = after.into_iter().filter(|(s, id)| before[s] != *id);
    changed.map(|(service, _)| service).collect()
}

/// The one way (docs/spec/config.md#reload).
fn one_way(release: &Release) {
    release.bigbrotr(&["config", "env"]);
    release.up();
}

fn up_alone(release: &Release) {
    text(&release.compose(&["up", "-d"]), "up");
}

/// Starts the roles again, as after a crash or a reboot, and waits until each one is healthy.
fn restart(release: &Release) {
    text(
        &release.compose(&[&["restart"], &ROLES[..]].concat()),
        "restart",
    );
    for role in ROLES {
        until(&format!("{role} is healthy again"), || {
            release.inspect(role)["State"]["Health"]["Status"] == "healthy"
        });
    }
}

/// The file on the host that `service` has as its configuration.
fn file_of(release: &Release, service: &str) -> String {
    let of = release.inspect(service);
    let mounts = of["Mounts"].as_array().unwrap();
    let file = mounts
        .iter()
        .find(|m| m["Destination"] == "/etc/bigbrotr/bigbrotr.toml");
    file.unwrap()["Source"].as_str().unwrap().to_owned()
}

/// `bigbrotr.toml` with the value of its line `key`.
pub(super) fn set(release: &Release, key: &str, value: &str) {
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let start = format!("{key} = ");
    assert_eq!(toml.lines().filter(|l| l.starts_with(&start)).count(), 1);
    let line = |l: &str| {
        if l.starts_with(&start) {
            format!("{key} = {value}\n")
        } else {
            format!("{l}\n")
        }
    };
    fs::write(&path, toml.lines().map(line).collect::<String>()).unwrap();
}

/// Each file of `deploy/roles/`, with its inode and its bytes.
fn role_files(release: &Release) -> BTreeMap<String, (u64, Vec<u8>)> {
    let files = fs::read_dir(release.dir.join("deploy/roles")).unwrap();
    files
        .map(|e| e.unwrap())
        .map(|e| {
            let name = e.file_name().into_string().unwrap();
            (
                name,
                (e.metadata().unwrap().ino(), fs::read(e.path()).unwrap()),
            )
        })
        .collect()
}

/// The memory of one query of `reader`, which `migrate` sets from its file.
fn reader_limit(release: &Release) -> String {
    release.admin(
        "SELECT value FROM system.settings_profile_elements \
         WHERE profile_name = 'bb_reader' AND setting_name = 'max_memory_usage'",
    )
}

/// The variable `name` of the container `id`.
fn variable(id: &str, name: &str) -> Option<String> {
    let env = docker(&["inspect", "--format", "{{json .Config.Env}}", id.trim()]);
    let env: Vec<String> = serde_json::from_str(&env).unwrap();
    let start = format!("{name}=");
    env.iter()
        .find_map(|v| v.strip_prefix(&start))
        .map(str::to_owned)
}

/// The two files of the backup `id` in the folder `target` of the bucket.
fn copies_in(release: &Release, target: &str, id: &str) -> [String; 2] {
    let (user, secret) = KEY.split_once(' ').unwrap();
    ["bigbrotr.toml", "env"].map(|name| {
        let url = format!("http://s3:18333/{BUCKET}/{target}/backups/{id}/config/{name}");
        release.admin(&format!(
            "SELECT * FROM s3('{url}', '{user}', '{secret}', 'RawBLOB') FORMAT RawBLOB"
        ))
    })
}

/// What the two files are to hold: `bigbrotr.toml`, and the lines of `.env` before the block.
fn own_files(release: &Release) -> [String; 2] {
    let read = |name: &str| fs::read_to_string(release.dir.join(name)).unwrap();
    let env = read(".env");
    let own = env.split("# >>> bigbrotr config env").next().unwrap();
    [read("bigbrotr.toml"), own.to_owned()]
}

/// The first backup of maintain holds the two files of the installation.
fn nightly_copies_the_install_files(release: &Release) {
    let mut id = String::new();
    until("maintain made its backup", || {
        let list = release.bigbrotr(&["backup", "list", "--json"]);
        let list: Value = serde_json::from_str(&list).unwrap();
        let first = list["items"][0]["id"].as_str();
        id = first.unwrap_or_default().to_owned();
        first.is_some()
    });
    assert_eq!(copies_in(release, "install", &id), own_files(release));
}

/// The value of `resources.bandwidth` that serve shows of the file.
fn shown_bandwidth(release: &Release) -> Value {
    let doc = super::serve::shown(release);
    let mut values = doc["values"].as_array().unwrap().iter();
    let bandwidth = values.find(|v| v["key"] == "resources.bandwidth");
    bandwidth.unwrap()["value"].clone()
}

/// Serve shows the whole file and works with a few of its keys: a change of `since` or of `bandwidth` leaves it as it
/// runs, and its pages have the new value.
fn up_recreates_only_changed_roles(release: &Release) {
    let started = || release.inspect("serve")["State"]["StartedAt"].clone();
    let (first, serve) = (file_of(release, "collect"), started());
    set(release, "since", "\"3 days\"");
    let made = made_by(release, || one_way(release));
    assert_eq!(made, BTreeSet::from(["collect"]));
    assert_ne!(file_of(release, "collect"), first);
    set(release, "since", "\"7 days\"");
    let made = made_by(release, || one_way(release));
    assert_eq!(made, BTreeSet::from(["collect"]));
    assert_eq!(file_of(release, "collect"), first);
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let slower = toml.replacen(
        "\n[resources]\n",
        "\n[resources]\nbandwidth = \"3MB/s\"\n",
        1,
    );
    assert_ne!(slower, toml);
    fs::write(&path, slower).unwrap();
    let made = made_by(release, || one_way(release));
    assert_eq!(made, BTreeSet::from(["collect"]));
    until("serve shows the file", || {
        shown_bandwidth(release) == "3MB/s"
    });
    assert_eq!(started(), serve);
}

/// The file that each role has as its configuration.
fn files_of_roles(release: &Release) -> [String; ROLES.len()] {
    ROLES.map(|role| file_of(release, role))
}

fn role_files_stay(release: &Release) {
    let (before, applied) = (role_files(release), files_of_roles(release));
    for since in ["\"4 days\"", "\"5 days\"", "\"6 days\""] {
        set(release, "since", since);
        release.bigbrotr(&["config", "env"]);
    }
    let after = role_files(release);
    assert_eq!(after.len(), before.len() + 3, "those of collect");
    restart(release);
    assert_eq!(files_of_roles(release), applied, "config env alone");
    for (name, file) in &before {
        assert_eq!(after.get(name), Some(file), "{name}");
    }
    assert_eq!(role_files(release), after);
    one_way(release);
}

fn restart_keeps_the_applied_file(release: &Release) {
    let (applied, limit) = (files_of_roles(release), reader_limit(release));
    let memory = release.inspect("collect")["HostConfig"]["Memory"].clone();
    let toml = fs::read(release.dir.join("bigbrotr.toml")).unwrap();
    let nothing_changed = |case: &str| {
        assert_eq!(files_of_roles(release), applied, "{case}");
        assert_eq!(reader_limit(release), limit, "{case}");
    };
    let edits = [("since", "\"7 potatoes\""), ("memory", "\"9GB\"")];
    for (key, value) in edits {
        set(release, key, value);
    }
    restart(release);
    nothing_changed("a restart");
    for (key, value) in edits {
        fs::write(release.dir.join("bigbrotr.toml"), &toml).unwrap();
        set(release, key, value);
        let made = made_by(release, || up_alone(release));
        assert_eq!(made, BTreeSet::new(), "{key}");
        until("migrate ended", || {
            release.inspect("migrate")["State"]["Running"] == false
        });
        nothing_changed(key);
    }

    one_way(release);
    assert_ne!(files_of_roles(release), applied);
    assert_ne!(reader_limit(release), limit);
    assert_ne!(release.inspect("collect")["HostConfig"]["Memory"], memory);
}

fn missing_role_file(release: &Release) {
    let file = file_of(release, "collect");
    let file = Path::new(&file);
    let bytes = fs::read(file).unwrap();
    text(&release.compose(&["stop", "collect"]), "stop");
    fs::remove_file(file).unwrap();
    let up = release.compose(&["up", "-d"]);
    assert!(!up.status.success(), "up with no file of collect");
    fs::symlink_metadata(file).expect_err("Docker made something at the name of the file");
    release.bigbrotr(&["config", "env"]);
    assert_eq!(fs::read(file).unwrap(), bytes);
    release.up();
}

/// What `status` says of the files: the roles that do not run them, and whether the generated files are current.
fn said(release: &Release) -> (Vec<String>, bool) {
    // `null` until the first tick of a role that has just started: its row has no hash of this run yet. No role is there
    // before the first row of collect.
    let mut doc = Value::Null;
    until("each role has said its hash", || {
        doc = serde_json::from_str(&release.bigbrotr(&["status", "--json"])).unwrap();
        let mut roles = doc["roles"].as_object().unwrap().values();
        !doc["disk"].is_null() && !roles.any(|role| role["config_applied"].is_null())
    });
    let roles = doc["roles"].as_object().unwrap().iter();
    let not = roles.filter(|(_, role)| role["config_applied"] == false);
    let not: Vec<String> = not.map(|(name, _)| name.clone()).collect();
    assert_eq!(doc["config_applied"], not.is_empty(), "{doc}");
    (not, doc["generated_current"].as_bool().unwrap())
}

fn env_lines_through_config_env(release: &Release) {
    let maintain = || vec!["maintain".to_owned()];
    assert_eq!(said(release), (Vec::new(), true));
    let other = format!("BIGBROTR_BACKUP_URL=s3://{BUCKET}/other?endpoint=http://s3:18333\n");
    release.write_env(&["BIGBROTR_BACKUP_URL"], &other);
    let made = made_by(release, || up_alone(release));
    assert_eq!(made, BTreeSet::new());
    assert_eq!(said(release), (maintain(), false));
    release.bigbrotr(&["config", "env"]);
    assert_eq!(said(release), (maintain(), true));
    let made = made_by(release, || release.up());
    assert_eq!(made, BTreeSet::from(["maintain", "migrate"]));
    assert_eq!(said(release), (Vec::new(), true));
}

fn env_value_as_written(release: &Release) {
    const VALUE: &str = "a $b \"c\" #d";
    release.write_env(
        &["BIGBROTR_INSTANCE"],
        &format!("BIGBROTR_INSTANCE='{VALUE}'\n"),
    );
    let made = made_by(release, || one_way(release));
    assert_eq!(made, BTreeSet::from(["maintain"]));
    let maintain = release.container("maintain");
    let cli = release.compose(&["--progress", "quiet", "run", "-d", "cli", "--version"]);
    for id in [maintain, text(&cli, "run -d cli")] {
        assert_eq!(variable(&id, "BIGBROTR_INSTANCE").as_deref(), Some(VALUE));
    }
}

/// `backup run` in the running container of maintain holds the files as the last `config env` read them: those of an
/// edit after the start of the container, and not those of an edit that `config env` has not seen.
fn run_copies_the_install_files(release: &Release) {
    let maintain = release.container("maintain");
    set(release, "since", "\"20 days\"");
    release.write_env(&["BIGBROTR_INSTANCE"], "BIGBROTR_INSTANCE=attic\n");
    release.bigbrotr(&["config", "env"]);
    let copied = own_files(release);
    set(release, "since", "\"30 days\"");
    release.write_env(&["BIGBROTR_INSTANCE"], "BIGBROTR_INSTANCE=cellar\n");

    let run = ["maintain", "bigbrotr", "backup", "run", "--json"];
    let run = text(&release.compose(&[&EXEC[..], &run].concat()), "backup run");
    let doc: Value = serde_json::from_str(&run).unwrap();
    let id = doc["id"].as_str().unwrap();
    assert_eq!(copies_in(release, "other", id), copied);
    assert_eq!(release.container("maintain"), maintain);
}

type Case = (&'static str, fn(&Release));

fn run(release: &Release, all: &[Case]) {
    let mut cases = Cases::default();
    for (name, case) in all {
        cases.run(name, || case(release));
    }
}

/// Property: the files of an installation reach its roles by `config env` and `docker compose up -d` alone, and only the
/// services that read a change are made again. An edit of BIGBROTR_BACKUP_URL or BIGBROTR_INSTANCE is applied the same
/// way, and a value with a space, `$`, `"` and `#` reaches maintain and the `cli` as it is. A backup, that of maintain
/// and one by hand in its container, holds the two files that the last `config env` read. After a changed line of
/// `.env` `status` names maintain until both commands have run. Sources of truth: the ids, the mounts and the variables
/// that `docker inspect` gives, the files on the host, the objects of the backup, docs/spec/config.md#reload,
/// docs/spec/deploy.md#install-files.
#[test]
fn the_one_way_applies_a_change() {
    let release = with_object_store(&["--relay", "wss://relay.example.com"], &[], &json!({}));
    release.up();
    let all: [Case; 5] = [
        (
            "nightly_copies_the_install_files",
            nightly_copies_the_install_files,
        ),
        (
            "up_recreates_only_changed_roles",
            up_recreates_only_changed_roles,
        ),
        ("env_lines_through_config_env", env_lines_through_config_env),
        ("env_value_as_written", env_value_as_written),
        ("run_copies_the_install_files", run_copies_the_install_files),
    ];
    run(&release, &all);
}

/// Property: a restart, or `up` alone, after an edit (a value with an error, another `memory`) keeps the file of each
/// role and the reader limits of `migrate`; every file of an earlier `config env` stays, and one that is gone stops
/// `up`, makes no folder and comes back with the next run. Sources of truth: the mounts that `docker inspect` gives, the
/// files on the host, the settings of ClickHouse, docs/spec/config.md#reload.
#[test]
fn only_the_one_way_applies_a_change() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    let all: [Case; 3] = [
        ("role_files_stay", role_files_stay),
        (
            "restart_keeps_the_applied_file",
            restart_keeps_the_applied_file,
        ),
        ("missing_role_file", missing_role_file),
    ];
    run(&release, &all);
}
