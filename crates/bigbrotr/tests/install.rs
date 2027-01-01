//! A new installation through the binary, in a folder of its own: what `init` and `apply` write, what they never touch,
//! and where `apply` stops. No engine runs.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

#[path = "install/scripts.rs"]
mod scripts;

/// A folder that goes with the test.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a command said, and how it ended.
struct Said {
    code: Option<i32>,
    text: String,
}

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("install-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    /// The installation of `init --yes` with these other flags.
    fn installed(name: &str, flags: &[&str]) -> Folder {
        let folder = Folder::new(name);
        let said = folder.run(&[&["init", "--yes"], flags].concat());
        assert_eq!(said.code, Some(0), "{}", said.text);
        folder
    }

    fn run(&self, args: &[&str]) -> Said {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(args)
            .current_dir(&self.0)
            .env_remove("BIGBROTR_CONFIG")
            .env_remove("BIGBROTR_IMAGE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr]
            .map(|bytes| String::from_utf8(bytes).unwrap())
            .concat();
        Said {
            code: out.status.code(),
            text,
        }
    }

    /// A command that must end well.
    fn good(&self, args: &[&str]) -> String {
        let said = self.run(args);
        assert_eq!(said.code, Some(0), "{args:?}: {}", said.text);
        said.text
    }

    /// A command that must stop, change nothing, and say each of `words`.
    fn stops(&self, args: &[&str], words: &[&str]) -> String {
        let before = self.files();
        let said = self.run(args);
        assert!(
            said.code.is_some_and(|code| code != 0),
            "{args:?}: {}",
            said.text
        );
        for word in words {
            assert!(
                said.text.contains(word),
                "{args:?} does not say {word:?}: {}",
                said.text
            );
        }
        assert!(self.files() == before, "{args:?} changed a file");
        said.text
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.0.join(path), text).unwrap();
    }

    /// Each file and folder below this one: its mode, and its bytes.
    fn files(&self) -> BTreeMap<String, (u32, Vec<u8>)> {
        let mut files = BTreeMap::new();
        let mut left = vec![self.0.clone()];
        while let Some(dir) = left.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_file() {
                    fs::read(&path).unwrap()
                } else {
                    Vec::new()
                };
                let name = path
                    .strip_prefix(&self.0)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                files.insert(name, (meta.mode() & 0o777, bytes));
                left.extend(meta.is_dir().then_some(path));
            }
        }
        files
    }
}

/// One command makes the whole folder; nothing of it shows a secret, and the same again, or `apply`, changes nothing.
#[test]
fn one_command_makes_it() {
    let folder = Folder::new("new");
    let said = folder.good(&["init", "--yes"]);
    let files = folder.files();
    for name in [
        "bigbrotr.toml",
        "compose.yaml",
        "README.md",
        "bigbrotr",
        "data/clickhouse",
        "data/postgres",
    ] {
        assert!(files.contains_key(name), "{name}");
    }
    let secrets: Vec<_> = files
        .iter()
        .filter(|(name, _)| name.starts_with("secrets/"))
        .collect();
    assert_eq!(secrets.len(), 10);
    assert_eq!(files["secrets"].0, 0o700);
    for (name, (mode, bytes)) in &secrets {
        let secret = String::from_utf8(bytes.clone()).unwrap();
        // `<name> bbt_<secret> …` of the token, else the line alone.
        let secret = secret
            .split_whitespace()
            .max_by_key(|word| word.len())
            .unwrap();
        assert!(secret.len() >= 40, "{name}");
        assert_eq!(*mode, 0o600, "{name}");
        assert!(!said.contains(secret), "init shows {name}");
        for (other, (_, bytes)) in files.iter().filter(|(other, _)| other != name) {
            assert!(
                !String::from_utf8_lossy(bytes).contains(secret),
                "{name} is in {other}"
            );
        }
    }
    let open = files.iter().filter(|(_, (mode, _))| mode & 0o022 != 0);
    assert_eq!(open.count(), 0, "a file that others can write");

    folder.stops(
        &["init", "--yes"],
        &["this folder has an installation", "bigbrotr apply"],
    );
    assert!(
        folder
            .good(&["apply"])
            .contains("everything here is as bigbrotr.toml says")
    );
    assert!(folder.files() == files, "a second apply changed a file");
}

/// Nothing is sent out and nobody is let in, as installed.
#[test]
fn private_as_installed() {
    let folder = Folder::installed("private", &[]);
    let doc: Value = serde_json::from_str(&folder.good(&["settings", "--all", "--json"])).unwrap();
    let value = |name: &str| {
        let rows = doc["settings"].as_array().unwrap();
        rows.iter().find(|row| row["name"] == name).unwrap()["value"].clone()
    };
    assert_eq!(value("serve.access"), "private");
    for off in [
        "collect.log_in",
        "rank.publish",
        "census.write_probe",
        "serve.https",
    ] {
        assert_eq!(value(off), false, "{off}");
    }
    let compose = folder.read("compose.yaml");
    let ports: Vec<&str> = compose
        .lines()
        .filter(|line| line.trim_start().starts_with("ports:"))
        .collect();
    assert_eq!(ports.len(), 2);
    assert!(
        ports.iter().all(|line| line.contains("[\"127.0.0.1:")),
        "{ports:?}"
    );
}

/// `init` takes away what it made when it cannot end, and touches nothing of a person.
#[test]
fn a_failed_init_leaves_nothing() {
    let folder = Folder::new("failed");
    folder.write("taken", "mine");
    fs::create_dir(folder.0.join("closed")).unwrap();
    fs::set_permissions(folder.0.join("closed"), Permissions::from_mode(0o500)).unwrap();
    for data in ["./taken/data", "./closed/data"] {
        folder.stops(&["init", "--yes", "--data", data], &[]);
    }
    // A file that is refused after others were written, as on a full disk.
    let before = folder.files();
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" init --yes"])
        .arg(env!("CARGO_BIN_EXE_bigbrotr"))
        .current_dir(&folder.0)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        folder.files() == before,
        "a run that failed left something: {:?}",
        folder.files().keys()
    );
    fs::set_permissions(folder.0.join("closed"), Permissions::from_mode(0o700)).unwrap();
}

/// A secret that is there is never made again: not by `apply`, and not when the database has its password already.
#[test]
fn a_secret_is_never_replaced() {
    let folder = Folder::installed("secrets", &[]);
    fs::remove_file(folder.0.join("secrets/ch_census")).unwrap();
    let before = folder.files();
    folder.good(&["apply"]);
    let after = folder.files();
    for (name, file) in before
        .iter()
        .filter(|(name, _)| name.starts_with("secrets/"))
    {
        assert!(after[name] == *file, "{name}");
    }
    assert!(after.contains_key("secrets/ch_census"));

    folder.write("data/postgres/PG_VERSION", "18");
    fs::remove_file(folder.0.join("secrets/pg_bigbrotr")).unwrap();
    folder.stops(
        &["apply"],
        &["secrets/pg_bigbrotr is missing", "put your copy of it back"],
    );
}

/// `apply` stops before a surprise, and says the way on.
#[test]
fn apply_stops_before_a_surprise() {
    let folder = Folder::installed("surprise", &["--keep", "all"]);
    let settings = folder.read("bigbrotr.toml");
    let with = |table: &str, line: &str| {
        folder.write(
            "bigbrotr.toml",
            &settings.replace(table, &format!("{table}\n{line}")),
        );
    };
    // The engines have written.
    folder.write("data/clickhouse/uuid", "x");

    with("[machine]", "data = \"./other\"");
    folder.stops(
        &["apply"],
        &[
            "BigBrotr would start empty",
            "docker compose down",
            "apply --moved",
        ],
    );
    folder.stops(&["apply", "--moved"], &["BigBrotr would start empty"]);
    let own = settings
        .lines()
        .find(|line| line.starts_with("project = "))
        .unwrap();
    folder.write(
        "bigbrotr.toml",
        &settings.replace(own, "project = \"second\""),
    );
    folder.stops(&["apply"], &["a second time as second", "apply --moved"]);

    folder.write("bigbrotr.toml", &settings);
    let compose = folder.read("compose.yaml");
    folder.write(
        "compose.yaml",
        &compose.replace("mem_limit: 256m", "mem_limit: 300m"),
    );
    let said = folder.stops(&["apply"], &["changed by hand", "compose.override.yaml"]);
    assert!(said.contains("cp compose.yaml compose.yaml.mine"), "{said}");
    let edited = folder.read("compose.yaml");
    folder.write("compose.yaml.mine", &edited);
    folder.good(&["apply"]);
    assert_eq!(folder.read("compose.yaml"), compose);

    with("[serve]", "port = 7171");
    let said = folder.good(&["apply"]);
    assert!(
        said.contains("one setting has changed") && said.contains("serve.port: 7070 → 7171"),
        "{said}"
    );
    assert!(folder.read("compose.yaml").contains("127.0.0.1:7171:7070"));
}

/// The secret path of a relay and the token of an alert target stand in no message, right or wrong.
#[test]
fn no_message_shows_a_secret() {
    const TOKEN: &str = "5ec2e7a1b2c3d4e5f60718293a4b5c6d5ec2e7a1b2c3d4e5f60718293a4b5c6d";
    let relay = format!("wss://relay.example.org/{TOKEN}");
    let folder = Folder::new("messages");
    let mut said = vec![folder.good(&["init", "--yes", "--relay", &relay])];
    folder.write(
        "secrets/notify_url",
        &format!("https://ntfy.example.org/{TOKEN}\n"),
    );
    fs::set_permissions(
        folder.0.join("secrets/notify_url"),
        Permissions::from_mode(0o600),
    )
    .unwrap();
    for args in [
        &["settings"][..],
        &["settings", "--all"],
        &["settings", "collect.relays"],
        &["settings", "--json"],
        &["apply"],
        &["apply", "--json"],
    ] {
        said.push(folder.good(args));
    }
    let settings = folder.read("bigbrotr.toml");
    folder.write(
        "bigbrotr.toml",
        &settings.replace(&relay, &relay.replace("wss:", "https:")),
    );
    said.extend(
        [&["settings"][..], &["settings", "--json"], &["apply"]]
            .map(|args| folder.stops(args, &[])),
    );
    folder.write(
        "bigbrotr.toml",
        &settings.replace(&relay, &format!("{relay}2")),
    );
    said.push(folder.good(&["apply"]));
    folder.write("secrets/notify_url", &format!("{TOKEN} {TOKEN}\n"));
    said.push(folder.run(&["settings"]).text);
    said.push(folder.run(&["apply"]).text);
    let other = Folder::new("messages-2");
    for value in [
        format!("http:/{TOKEN}"),
        format!("wss://a b/{TOKEN}"),
        format!("wss://me:{TOKEN}@relay.example.org"),
    ] {
        said.push(other.stops(&["init", "--yes", "--relay", &value], &[]));
        said.push(other.stops(
            &["init", "--yes", "--relays", &format!("x.y https://{value}")],
            &[],
        ));
    }
    for text in said {
        assert!(!text.contains(&TOKEN[..12]), "{text}");
    }
}

/// An engine that does not answer is named without its password, whatever is wrong with its address.
#[test]
fn no_error_shows_a_password() {
    std::thread::scope(|scope| {
        for host in ["nowhere.invalid:9", "127.0.0.1:9", "127.0.0.1:x"] {
            for args in [&["doctor"][..], &["status", "--json"], &["relay", "list"]] {
                scope.spawn(move || {
                    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
                        .args(args)
                        .env(
                            "BIGBROTR_CLICKHOUSE_URL",
                            format!("http://bigbrotr:pw-marker@{host}/x"),
                        )
                        .env(
                            "BIGBROTR_POSTGRES_URL",
                            format!("postgres://bigbrotr:pw-marker@{host}/x"),
                        )
                        .stdin(Stdio::null())
                        .output()
                        .unwrap();
                    let said =
                        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
                    assert_ne!(out.status.code(), Some(0), "{args:?} {host}: {said}");
                    assert!(
                        !said.is_empty() && !said.contains("pw-marker"),
                        "{args:?} {host}: {said}"
                    );
                });
            }
        }
    });
}

/// Docker Compose takes the file of an installation that uses everything.
#[test]
fn docker_compose_reads_it() {
    let folder = Folder::new("compose");
    let backup = folder.0.join("copies $HOME");
    fs::create_dir(&backup).unwrap();
    let backup = format!("file://{}", backup.display());
    let mut flags = vec!["init", "--yes", "--backup", &backup];
    for set in [
        "collect.networks=[\"clearnet\", \"tor\"]",
        "collect.log_in=true",
        "serve.url=https://observatory.example.org",
        "serve.https=true",
        "alerts.prometheus=true",
    ] {
        flags.extend(["--set", set]);
    }
    folder.good(&flags);
    let out = Command::new("docker")
        .args(["compose", "--profile", "*", "config", "--format", "json"])
        .current_dir(&folder.0)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let services = doc["services"].as_object().unwrap();
    for name in [
        "collect",
        "census",
        "serve",
        "proxy",
        "tor",
        "prometheus",
        "reader",
        "cli",
    ] {
        assert!(services.contains_key(name), "{name}");
    }
    let own = &services["cli"]["image"];
    assert_eq!(services["cli"]["environment"]["BIGBROTR_IMAGE"], *own);
    for (name, service) in services {
        let user = service["user"].as_str().unwrap();
        assert!(
            !user.starts_with("0:") && user != "0",
            "{name} runs as root"
        );
        let option = "no-new-privileges:true";
        assert_eq!(service["security_opt"][0], option, "{name}");
        // What runs once is given room by who runs it.
        if service["restart"] == "unless-stopped" {
            assert!(service["mem_limit"].is_string(), "{name}: no limit");
        }
        for port in service["ports"].as_array().into_iter().flatten() {
            let local = port["host_ip"] == "127.0.0.1";
            assert!(local || name == "proxy", "{name}: {port}");
        }
        let image = &service["image"];
        let pinned = image.as_str().unwrap().contains("@sha256:");
        assert!(pinned || image == own, "{name}: {image}");
        if image == own {
            assert_eq!(service["read_only"], true, "{name}");
            assert_eq!(service["cap_drop"][0], "ALL", "{name}");
        }
    }
    // Only who writes the copies has their folder: no engine, and no role that talks with a stranger.
    let copies = |name: &str| {
        let mounts = services[name]["volumes"].as_array();
        mounts.and_then(|all| all.iter().find(|mount| mount["target"] == "/backups"))
    };
    for name in services.keys() {
        let has = copies(name).is_some();
        assert_eq!(has, ["maintain", "cli"].contains(&name.as_str()), "{name}");
    }
    let copies = copies("maintain").unwrap();
    assert!(
        copies["source"]
            .as_str()
            .unwrap()
            .ends_with("/copies $$HOME"),
        "{copies}"
    );
}
