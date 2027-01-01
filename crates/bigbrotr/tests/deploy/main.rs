//! An installation as a person has it: `init --yes` in a folder of its own, and Docker Compose with both engines and every
//! role. The services run the binary of this build, because the dial guard of a release refuses every relay of a test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

mod command;
mod outbound;

/// The image that runs the binary of this build, and where that binary and its list of relays are in it.
const BASE: &str = "postgres:18";
const BIN: &str = "/usr/local/bin/bigbrotr";
const SEEDS: &str = "/etc/bigbrotr/seeds.txt";
/// The services of the program.
const OWN: [&str; 7] = [
    "migrate", "collect", "census", "maintain", "serve", "reader", "cli",
];
/// `docker compose exec` of a command that gets an empty stdin: with the one of this process it sometimes never ends.
const EXEC: [&str; 3] = ["exec", "-T", "--interactive=false"];
/// The bucket of the test S3 server, and the login that its compose.yaml gives it.
const BUCKET: &str = "bb-release";
const LOGIN: &str = "bigbrotr-test bigbrotr-test-secret";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Calls `probe` until it holds. Each probe is a docker command, so the loop needs no pause; the deadline only ends a test
/// that hangs, before the runner stops it with no word.
fn until(what: &str, mut probe: impl FnMut() -> bool) {
    let first = Instant::now();
    while !probe() {
        assert!(
            first.elapsed() < Duration::from_secs(200),
            "not reached: {what}"
        );
    }
}

/// The stdout of a command that has to end well.
fn text(out: &Output, what: &str) -> String {
    let said = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(
        out.status.success(),
        "{what}: {}{}",
        said(&out.stdout),
        said(&out.stderr)
    );
    said(&out.stdout)
}

fn docker(args: &[&str]) -> String {
    text(
        &Command::new("docker").args(args).output().unwrap(),
        args[0],
    )
}

/// The address of this host that a container reaches as `host-gateway`.
fn host_gateway() -> IpAddr {
    let format = "{{(index .IPAM.Config 0).Gateway}}";
    let gateway = docker(&["network", "inspect", "bridge", "--format", format]);
    gateway.trim().parse().unwrap()
}

/// An installation in a Compose project of its own; all of it goes when this does.
struct Stack {
    dir: PathBuf,
}

impl Stack {
    /// `init --yes FLAGS`, with an S3 server beside it as the target of its copies. `seeds`: the list of known relays;
    /// `hosts`: what the roles find in their `/etc/hosts`; `more`: what the test adds to a service, or a service of its own.
    fn new(flags: &[&str], seeds: &[String], hosts: &[String], more: &Value) -> Stack {
        let name = fresh_name();
        let at = std::env::var_os("BB_STACK_DIR")
            .map_or_else(|| env!("CARGO_TARGET_TMPDIR").into(), PathBuf::from)
            .join(&name);
        // `init` names the project of Compose after the folder.
        let stack = Stack {
            dir: at.join(&name),
        };
        fs::create_dir_all(&stack.dir).unwrap();
        let list = at.join("seeds.txt");
        let lines = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\n";
        let relays: String = seeds.iter().map(|u| format!("{u}  # 0.1 1\n")).collect();
        fs::write(&list, format!("{lines}{relays}")).unwrap();

        let volumes = [
            format!("{}:{BIN}:ro", env!("CARGO_BIN_EXE_bigbrotr")),
            format!("{}:{SEEDS}:ro", list.display()),
        ];
        let mut file = s3();
        for name in OWN {
            file["services"][name] = json!({
                "entrypoint": [BIN], "stop_signal": "SIGTERM", "volumes": volumes,
                "environment": {"BIGBROTR_SEEDS": SEEDS}, "extra_hosts": hosts,
            });
        }
        for name in ["clickhouse", "postgres"] {
            file["services"][name] = json!({"healthcheck": {"interval": "1s", "retries": 90}});
        }
        merge(&mut file, more);
        // JSON is YAML.
        fs::write(stack.dir.join("compose.override.yaml"), file.to_string()).unwrap();

        let (http, sql) = (free_port(), free_port());
        let target = format!("s3://{BUCKET}/install?endpoint=http://s3:18333");
        let edge = edge_subnet();
        let own = [
            "init",
            "--yes",
            "--backup",
            &target,
            "--set",
            "machine.memory=7GB",
            "--set",
            &format!("serve.port={http}"),
            "--set",
            &format!("machine.sql_port={sql}"),
            "--set",
            &format!("machine.edge_subnet={edge}"),
        ];
        stack.on_host(&[&own[..], flags].concat(), &list);
        stack.secret("backup_credentials", LOGIN);
        stack
    }

    /// The command on this host, before a service runs.
    fn on_host(&self, args: &[&str], seeds: &Path) -> String {
        let out = self
            .command(env!("CARGO_BIN_EXE_bigbrotr"), args)
            .env("BIGBROTR_IMAGE", BASE)
            .env("BIGBROTR_SEEDS", seeds)
            .output();
        text(&out.unwrap(), &format!("{args:?}"))
    }

    /// The secret file `name` with one line, as a person writes it, and the `apply` that gives it to its services.
    fn secret(&self, name: &str, line: &str) {
        let file = self.dir.join("secrets").join(name);
        fs::write(&file, format!("{line}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let seeds = self.dir.with_file_name("seeds.txt");
        self.on_host(&["apply", "--no-start"], &seeds);
    }

    /// Starts the S3 server with its bucket, then every service.
    fn up(&self) {
        text(&self.compose(&["up", "-d", "--wait", "s3"]), "s3");
        let make = format!("echo 's3.bucket.create -name {BUCKET}' | weed shell");
        text(
            &self.compose(&[&EXEC[..], &["s3", "sh", "-c", &make]].concat()),
            "the bucket",
        );
        text(&self.compose(&["up", "-d"]), "up");
    }

    /// A command in the folder, as from a shell.
    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.dir)
            .env_clear()
            .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
            .stdin(Stdio::null());
        command
    }

    fn compose(&self, args: &[&str]) -> Output {
        self.command("docker", &[&["compose"], args].concat())
            .output()
            .unwrap()
    }

    fn log(&self, service: &str) -> String {
        let args = ["logs", "--no-log-prefix", "--no-color", service];
        text(&self.compose(&args), "logs")
    }

    fn project(&self) -> &str {
        self.dir.file_name().unwrap().to_str().unwrap()
    }

    fn container(&self, service: &str) -> String {
        let out = self.compose(&["ps", "--all", "--quiet", service]);
        let id = text(&out, service).trim().to_owned();
        assert!(!id.is_empty(), "no container of {service}");
        id
    }

    /// `docker inspect` of the container of `service`.
    fn inspect(&self, service: &str) -> Value {
        let doc = docker(&["inspect", &self.container(service)]);
        serde_json::from_str::<Value>(&doc).unwrap()[0].take()
    }

    /// The addresses of a service in the networks of the installation.
    fn addresses(&self, service: &str) -> Vec<IpAddr> {
        let of = self.inspect(service);
        let networks = of["NetworkSettings"]["Networks"].as_object().unwrap();
        networks
            .values()
            .flat_map(|n| [&n["IPAddress"], &n["GlobalIPv6Address"]])
            .filter_map(|ip| ip.as_str()?.parse().ok())
            .collect()
    }

    /// The answer of ClickHouse to `sql`, with the login of `admin` from its file.
    fn admin(&self, sql: &str) -> String {
        let password = fs::read_to_string(self.dir.join("secrets/ch_admin")).unwrap();
        let client = [
            "clickhouse",
            "clickhouse-client",
            "--user",
            "admin",
            "--password",
            password.trim_end(),
            "-q",
            sql,
        ];
        text(&self.compose(&[&EXEC[..], &client].concat()), sql)
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for args in [
                &["ps", "--all"][..],
                &["logs", "--tail", "60", "--no-color", "--timestamps"],
            ] {
                let out = self.compose(&[&["--profile", "*"], args].concat());
                eprintln!("{}", String::from_utf8_lossy(&out.stdout));
            }
        }
        // The data goes with it, so nothing waits for a clean stop.
        let down = ["down", "-v", "--remove-orphans", "--timeout", "0"];
        let _ = self.compose(&[&["--profile", "*"], &down[..]].concat());
        let _ = fs::remove_dir_all(self.dir.parent().unwrap());
    }
}

/// The S3 server of the compose.yaml of this repository, as a service on the network of the installation.
fn s3() -> Value {
    let compose = root().join("compose.yaml");
    let args = ["--profile", "test", "config", "--format", "json"];
    let doc = docker(&[&["compose", "-f", compose.to_str().unwrap()], &args[..]].concat());
    let mut doc: Value = serde_json::from_str(&doc).unwrap();
    let mut s3 = doc["services"]["s3"].take();
    for key in ["profiles", "ports"] {
        s3.as_object_mut().unwrap().remove(key);
    }
    let content = doc["configs"]["s3-identities"]["content"].take();
    json!({"services": {"s3": s3}, "configs": {"s3-identities": {"content": content}}})
}

/// `more` into `file`, as Compose joins two files: the keys of an object one by one, the volumes of both, else `more`.
fn merge(file: &mut Value, more: &Value) {
    let Some(more) = more.as_object() else {
        *file = more.clone();
        return;
    };
    if !file.is_object() {
        *file = json!({});
    }
    for (key, value) in more {
        match (key.as_str(), file[key].as_array_mut(), value.as_array()) {
            ("volumes", Some(own), Some(value)) => own.extend(value.iter().cloned()),
            _ => merge(&mut file[key], value),
        }
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// A network of 16 addresses for `edge`: installations of tests run beside each other.
fn edge_subnet() -> String {
    let [a, b, ..] = RandomState::new().build_hasher().finish().to_ne_bytes();
    format!("10.{}.{b}.{}/28", 208 + a % 16, a & 0xf0)
}
