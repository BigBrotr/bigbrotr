//! The release compose.yaml (docs/spec/deploy.md#compose-yaml, #network, #hardening, #move-clickhouse), as `release-files`
//! joins it from `release.yaml` and the pieces of `deploy/`: the services of the specification, and each role on
//! real containers after `init --yes`, as an operator that is not root runs it. The services run the binary of this
//! build in an image of the test host, or, with `RELEASE_IMAGE`, the release image as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::IpAddr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_core::Event;
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::{Config, Paths, Rate, Server};
use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

use super::generated::{BASE, BIN, SEEDS};
use super::release::{IMAGE, var};
use super::{EXEC, Removed, cores, read, root, until};

/// The version and the image that the tests give `release-files`: no registry holds this digest, so a test that starts
/// a service names its own image.
pub(super) const VERSION: &str = "0.3.0";
pub(super) const PINNED: &str = "ghcr.io/bigbrotr/bigbrotr:0.3.0-runtime@sha256:0101010101010101010101010101010101010101010101010101010101010101";
/// The roles with the secret files of each (docs/spec/deploy.md#secrets).
const ROLES: [(&str, &[&str]); 4] = [
    ("collect", &["ch_collect", "pg_bigbrotr"]),
    ("census", &["ch_census", "pg_bigbrotr"]),
    ("maintain", &["ch_admin", "pg_bigbrotr"]),
    (
        "serve",
        &[
            "ch_reader",
            "ch_reader_public",
            "pg_bigbrotr",
            "serve_tokens",
            "serve_cookie_key",
        ],
    ),
];

/// `release-files DIR IMAGE VERSION`.
pub(super) fn release_files(dir: &Path, image: &str, version: &str) -> Output {
    Command::new(root().join("crates/bigbrotr/src/deploy/release-files"))
        .arg(dir)
        .args([image, version])
        .output()
        .unwrap()
}

/// The release compose.yaml of this checkout.
pub(super) fn release_compose() -> String {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let _removed = Removed(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    text(&release_files(&dir, PINNED, VERSION), "release-files");
    fs::read_to_string(dir.join("compose.yaml")).unwrap()
}

/// The block of the release compose.yaml in docs/spec/deploy.md#compose-yaml, in its v0.6 form.
fn spec_compose() -> String {
    let text = read("docs/spec/deploy.md");
    let start = text
        .find("```yaml\n# compose.yaml ·")
        .expect("docs/spec/deploy.md has the block of the release compose.yaml")
        + "```yaml\n".len();
    let end = start + text[start..].find("\n```").unwrap() + 1;
    text[start..end].to_owned()
}

/// The stdout of a command that has to end well.
pub(super) fn text(out: &Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

pub(super) fn docker(args: &[&str]) -> String {
    text(
        &Command::new("docker").args(args).output().unwrap(),
        args[0],
    )
}

/// An installation of the release Compose in a project of its own, made by `init --yes`; taken down when it goes.
pub(super) struct Release {
    pub(super) dir: PathBuf,
    pub(super) project: String,
    /// What `init` printed, as a pipe gets it.
    said: String,
    /// Its own `edge` network: stacks run beside each other.
    edge: String,
    _removed: Removed,
}

/// The stack runs the release image that `IMAGE` names, not the binary of this build.
pub(super) fn released() -> bool {
    std::env::var(IMAGE).is_ok_and(|v| !v.is_empty())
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

/// A subnet of 16 addresses for an `edge` network of a test.
pub(super) fn edge_subnet() -> String {
    let [a, b, ..] = RandomState::new().build_hasher().finish().to_ne_bytes();
    format!("10.{}.{b}.{}/28", 208 + a % 16, a & 0xf0)
}

impl Release {
    /// `beside_services` with no service of the test.
    pub(super) fn new(flags: &[&str], relays: &[String]) -> Release {
        Release::beside_services(flags, relays, &json!({}))
    }

    /// `init --yes FLAGS` in the container of the install command; `relays`: names of relays on this host, for the roles;
    /// `more`: what the test adds to the operator's own Compose file, a service of its own or keys of one that is there.
    pub(super) fn beside_services(flags: &[&str], relays: &[String], more: &Value) -> Release {
        let args = ["--yes", "--force", "--memory", "7GB", "--since", "7d"];
        Release::made(&[&args[..], flags].concat(), relays, more, None)
    }

    /// `beside_services` with the memory that `init` proposes for the answers.
    pub(super) fn proposed(flags: &[&str], relays: &[String]) -> Release {
        let args = ["--yes", "--force", "--since", "7d"];
        Release::made(&[&args[..], flags].concat(), relays, &json!({}), None)
    }

    /// `init --restore TARGET` on a new host, with the kept identity key in `secrets/`.
    pub(super) fn for_a_restore(target: &str, identity: &Path) -> Release {
        let args = ["--restore", target, "--force", "--memory", "7GB"];
        Release::made(&args, &[], &json!({}), Some(identity))
    }

    /// `init ARGS` in the container of the install command.
    fn made(args: &[&str], relays: &[String], more: &Value, identity: Option<&Path>) -> Release {
        let project = fresh_name();
        let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&project);
        // `init` names the project of Compose after the folder.
        let dir = at.join(&project);
        fs::create_dir_all(&dir).unwrap();
        // One line, a host that no resolver knows: the census takes its canaries from this list, and a test reaches no
        // relay of the internet.
        let seeds = at.join("seeds.txt");
        fs::write(
            &seeds,
            "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://seed1.example.net  # 0.178 1\n",
        )
        .unwrap();
        let mut release = Release {
            dir,
            project,
            said: String::new(),
            edge: edge_subnet(),
            _removed: Removed(at.clone()),
        };
        if !released() {
            fs::write(at.join("release.yaml"), release_compose()).unwrap();
        }
        fs::write(
            release.dir.join("compose.override.yaml"),
            release.overrides(relays, more),
        )
        .unwrap();
        if let Some(key) = identity {
            fs::create_dir(release.dir.join("secrets")).unwrap();
            fs::copy(key, release.dir.join("secrets/identity_key")).unwrap();
        }
        let own = fs::metadata(&release.dir).unwrap();
        assert_ne!(own.uid(), 0, "the operator of these tests is not root");
        let mut run = Command::new("docker");
        run.args([
            "run",
            "--rm",
            "--network",
            "none",
            "-w",
            "/run/bigbrotr",
            "--user",
        ])
        .arg(format!("{}:{}", own.uid(), own.gid()))
        .arg("-v")
        .arg(format!("{}:/run/bigbrotr", release.dir.display()));
        run.args(["-e", &format!("BIGBROTR_SEEDS={SEEDS}")]);
        // As the services: the settings of ClickHouse follow the cores, and `doctor` compares them.
        run.args(["--cpuset-cpus", &cores()]);
        let (image, mut mounts) = release.image();
        if !released() {
            let file = at.join("release.yaml");
            mounts.push(format!(
                "{}:/usr/share/bigbrotr/compose.yaml:ro",
                file.display()
            ));
        }
        for mount in &mounts {
            run.args(["-v", mount]);
        }
        run.args(["--entrypoint", BIN]).arg(image);
        let out = run
            .arg("init")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        release.said = text(&out, "init");
        release
    }

    /// The image of the services, with the files that it does not hold.
    fn image(&self) -> (String, Vec<String>) {
        let seeds = self.dir.with_file_name("seeds.txt");
        let mut mounts = vec![format!("{}:{SEEDS}:ro", seeds.display())];
        if released() {
            return (var(IMAGE), mounts);
        }
        mounts.push(format!("{}:{BIN}:ro", env!("CARGO_BIN_EXE_bigbrotr")));
        (BASE.to_owned(), mounts)
    }

    /// The operator's additions of the test: free ports of 127.0.0.1, health checks of the engines each second, and
    /// `more`; for a test build also its image and the engine images of compose.yaml.
    fn overrides(&self, relays: &[String], more: &Value) -> String {
        let (image, volumes) = self.image();
        let set = |service: &mut Value, key: &str, value: Value| {
            if !released() {
                service[key] = value;
            }
        };
        let mut services = json!({"proxy": {}});
        for engine in ["clickhouse/clickhouse-server:26.8", "postgres:18"] {
            let mut service = json!({"healthcheck": {"interval": "1s", "retries": 90}});
            set(&mut service, "image", json!(engine));
            let name = engine.split(['/', ':']).next().unwrap();
            services[name] = service;
        }
        for name in [
            "migrate", "collect", "census", "maintain", "serve", "reader", "cli",
        ] {
            let mut role = json!({
                "volumes": volumes, "environment": {"BIGBROTR_SEEDS": SEEDS}, "extra_hosts": relays,
            });
            set(&mut role, "image", json!(image));
            set(&mut role, "entrypoint", json!([BIN]));
            set(&mut role, "stop_signal", json!("SIGTERM")); // that of BASE is SIGINT
            services[name] = role;
        }
        // JSON is YAML; the tag is not JSON, so the lines that need it go in as text.
        let mut file = json!({"services": services});
        merge(&mut file, more);
        for service in file["services"].as_object_mut().unwrap().values_mut() {
            service["cpuset"] = json!(cores());
        }
        let mut text = file.to_string();
        for (service, port) in [("clickhouse", 8123), ("proxy", 443)] {
            let ports = format!("\"{service}\": {{\"ports\": !override [\"127.0.0.1::{port}\"], ");
            text = text.replace(&format!("\"{service}\":{{"), &ports);
        }
        text
    }

    /// A command in the install folder, as a shell of the operator runs it.
    pub(super) fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(&self.dir)
            .env_clear()
            .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
            // 0: a free port. A variable of the shell wins over the line of `.env`, which stays as `init` wrote it.
            .envs([
                ("BIGBROTR_HTTP_PORT", "0"),
                ("BIGBROTR_EDGE_SUBNET", &self.edge),
            ])
            .stdin(Stdio::null());
        cmd
    }

    pub(super) fn compose(&self, args: &[&str]) -> Output {
        self.command("docker", &[&["compose"], args].concat())
            .output()
            .unwrap()
    }

    /// `docker compose up -d --wait`: every role is healthy.
    pub(super) fn up(&self) {
        self.wait_for(&[]);
    }

    /// `docker compose up -d --wait SERVICES`, which has to end well; else the state and the log of every container.
    pub(super) fn wait_for(&self, services: &[&str]) {
        let out = self.compose(&[&["up", "-d", "--wait"], services].concat());
        assert!(
            out.status.success(),
            "up: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&self.compose(&["logs", "--tail", "15", "--no-color"]).stdout)
        );
    }

    /// `./bigbrotr ARGS`, which has to end well.
    pub(super) fn bigbrotr(&self, args: &[&str]) -> String {
        text(
            &self.command("./bigbrotr", args).output().unwrap(),
            &format!("{args:?}"),
        )
    }

    /// `lines` (`KEY=VALUE`) in place of the operator's lines of `.env` that name a key of `keys`.
    pub(super) fn write_env(&self, keys: &[&str], lines: &str) {
        let env = fs::read_to_string(self.dir.join(".env")).unwrap();
        let (own, block) = env.split_at(env.find("# >>> bigbrotr").unwrap());
        let kept: Vec<&str> = own
            .lines()
            .filter(|l| !keys.iter().any(|k| l.starts_with(&format!("{k}="))))
            .collect();
        fs::write(
            self.dir.join(".env"),
            format!("{}\n{lines}{block}", kept.join("\n")),
        )
        .unwrap();
    }

    /// The secret file `name` with one line, as its operator writes it.
    pub(super) fn secret(&self, name: &str, line: &str) {
        let file = self.dir.join("secrets").join(name);
        fs::write(&file, format!("{line}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// `write_env`, then `config env`, as docs/spec/config.md#reload says.
    fn set_env(&self, keys: &[&str], lines: &str) {
        self.write_env(keys, lines);
        self.bigbrotr(&["config", "env"]);
    }

    pub(super) fn container(&self, service: &str) -> String {
        let out = self.compose(&["ps", "--all", "--quiet", service]);
        let id = text(&out, service).trim().to_owned();
        assert!(!id.is_empty(), "no container of {service}");
        id
    }

    /// `docker inspect` of the container of `service`.
    pub(super) fn inspect(&self, service: &str) -> Value {
        let doc: Value =
            serde_json::from_str(&docker(&["inspect", &self.container(service)])).unwrap();
        doc[0].clone()
    }

    /// What a shell of `BASE` prints in the network namespace of `service`: the image of the roles has no shell.
    pub(super) fn beside(&self, service: &str, script: &str) -> String {
        let net = format!("container:{}", self.container(service));
        docker(&["run", "--rm", "--network", &net, BASE, "bash", "-c", script])
    }

    /// The answer of ClickHouse to `sql` as `admin`, with the password of its file.
    pub(super) fn admin(&self, sql: &str) -> String {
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

impl Drop for Release {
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
        // The data goes with the stack, so nothing waits for a clean stop.
        let down = ["down", "-v", "--remove-orphans", "--timeout", "0"];
        let _ = self.compose(&[&["--profile", "*"], &down[..]].concat());
    }
}

/// The document that Compose reads from the text of a release compose.yaml, every profile on.
fn resolved(compose: &str) -> Value {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let _removed = Removed(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("compose.yaml"), compose).unwrap();
    let mut cmd = Command::new("docker");
    cmd.args(["compose", "--profile", "*", "--project-directory"])
        .args(["/install", "-f"])
        .arg(dir.join("compose.yaml"))
        .args(["config", "--format", "json"])
        .env_clear()
        .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
        .envs([
            ("BIGBROTR_UID", "4242"),
            ("BIGBROTR_GID", "4243"),
            ("BIGBROTR_DATA", "./data"),
        ]);
    let services = "CLICKHOUSE POSTGRES COLLECT CENSUS MAINTAIN SERVE";
    for (n, service) in services.split(' ').enumerate() {
        cmd.env(format!("BIGBROTR_MEM_{service}"), (n + 1).to_string());
    }
    let out = text(&cmd.output().unwrap(), "docker compose config");
    let mut doc: Value = serde_json::from_str(&out).unwrap();
    // The text of the anchors, which the services hold merged.
    let keys = doc.as_object_mut().unwrap();
    keys.retain(|key, _| !key.starts_with("x-"));
    doc
}

/// The names of the services in the table of docs/spec/deploy.md#services whose stage is one of `stages`.
fn services_of(stages: &[&str]) -> BTreeSet<String> {
    let spec = read("docs/spec/deploy.md");
    let table = spec.split("<a id=\"services\"></a>").nth(1).unwrap();
    table
        .lines()
        .take_while(|l| !l.starts_with("The roles and"))
        .filter(|l| stages.iter().any(|s| l.ends_with(&format!("| {s} |"))))
        .map(|l| l.split('`').nth(1).unwrap().to_owned())
        .collect()
}

/// Property: Compose reads the joined file as the block of the specification, key by key (command, user, secrets, health
/// check, limits, mounts, networks, hardening), and it holds the services of the table and no other; SQL and serve are
/// published on 127.0.0.1 alone, and the proxy, which has a profile as `cli` and `prometheus`, on 80 and 443; every image
/// has a digest; its text names no file of the repository, which a person who installs a release does not have. Source
/// of truth: the table and the block of docs/spec/deploy.md, read by Compose.
#[test]
fn release_compose_matches_spec() {
    let joined = release_compose();
    assert!(!joined.contains("docs/spec"), "{joined}");
    let built = resolved(&joined);
    let mut spec = resolved(&spec_compose());
    let services = built["services"].as_object().unwrap();
    let names: BTreeSet<String> = services.keys().cloned().collect();
    assert_eq!(names, services_of(&["v0.1", "v0.3", "v0.5", "v0.6"]));
    let mut same = built.clone();
    for (doc, digest) in [(&mut same, 71), (&mut spec, 0)] {
        for (name, service) in doc["services"].as_object_mut().unwrap() {
            let image = service["image"].as_str().unwrap().to_owned();
            let (tag, pin) = image.split_once('@').unwrap_or((&image, ""));
            assert!(digest == 0 || pin.len() == digest, "{name}: {image}");
            let (repository, version) = tag.rsplit_once(':').unwrap();
            let major = version.split('.').next().unwrap();
            let major = if repository.contains("bigbrotr") {
                ""
            } else {
                major
            };
            service["image"] = json!(format!("{repository} {major}"));
        }
    }
    for name in names.iter() {
        assert_eq!(same["services"][name], spec["services"][name], "{name}");
    }
    assert_eq!(same, spec);

    let ports = services.iter().flat_map(|(name, s)| {
        let ports = s["ports"].as_array().into_iter().flatten();
        ports.map(move |p| json!([name, p["host_ip"], p["published"]]))
    });
    assert_eq!(
        json!(ports.collect::<Vec<_>>()),
        json!([
            ["clickhouse", "127.0.0.1", "8123"],
            ["proxy", null, "80"],
            ["proxy", null, "443"],
            ["serve", "127.0.0.1", "7070"],
        ])
    );
    let profiles: BTreeMap<&str, &Value> = services
        .iter()
        .filter_map(|(name, s)| Some((name.as_str(), s.get("profiles")?)))
        .collect();
    assert_eq!(
        json!(profiles),
        json!({"cli": ["cli"], "prometheus": ["observe"], "proxy": ["proxy"]})
    );
    for (role, secrets) in ROLES {
        let service = &services[role];
        assert_eq!(
            service["healthcheck"]["test"],
            json!(["CMD", "bigbrotr", "health", role])
        );
        let own: Vec<&Value> = service["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| &s["source"])
            .collect();
        assert_eq!(json!(own), json!(secrets), "{role}");
    }
}

/// Property: `release-files` writes a file only for an image pinned by a whole digest and a version, and a refused run
/// leaves the folder as it was; one changed byte of the file fails its SHA256SUMS. Source of truth: `sha256sum -c`, and
/// the `-runtime` image and the version that the test gives.
#[test]
fn release_files_refuse_a_loose_image() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let _removed = Removed(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let short = PINNED.trim_end_matches('1');
    for (image, version) in [
        ("ghcr.io/bigbrotr/bigbrotr:0.3.0", VERSION),
        (short, VERSION),
        (&format!("{PINNED}0"), VERSION),
        ("ghcr.io/x y@sha256:0", VERSION),
        (PINNED, "v0.3"),
        (PINNED, ""),
        (PINNED, "0.3.0\nname: other"),
    ] {
        let out = release_files(&dir, image, version);
        assert_eq!(out.status.code(), Some(1), "{image} {version}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "{image} {version}");
    }
    fs::write(dir.join("bigbrotr.tar.gz"), "the binary").unwrap();
    text(&release_files(&dir, PINNED, "0.4.0-next"), "release-files");
    let sums = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
    let files: Vec<&str> = sums.lines().map(|l| &l[66..]).collect();
    assert_eq!(files, ["bigbrotr.tar.gz", "compose.yaml"]);
    let compose = fs::read_to_string(dir.join("compose.yaml")).unwrap();
    assert!(compose.starts_with("# compose.yaml · BigBrotr 0.4.0-next · "));
    assert!(compose.contains(&format!("\n  image: {PINNED}\n")));
    let check = || {
        let out = Command::new("sha256sum")
            .args(["-c", "SHA256SUMS"])
            .current_dir(&dir)
            .output();
        out.unwrap().status.success()
    };
    assert!(check());
    fs::write(dir.join("compose.yaml"), compose.replacen("bb", "bc", 1)).unwrap();
    assert!(!check());
}

/// The names under which the roles reach a listener of the test on this host.
pub(super) fn relays_of(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("r{i}.replay.test:host-gateway"))
        .collect()
}

/// `n` events of the `n` seconds before the last hour. Not newer: history asks a relay with NIP-77 only up to 10 minutes
/// before the clock (docs/spec/collect.md#settled-top) and its next visit is an hour later, so newer ones would come long
/// after the end of a test.
pub(super) fn recent(n: usize) -> Vec<Event> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let hour_ago = now.unwrap().as_secs() - 3_600;
    synthetic_at(n, hour_ago - u64::try_from(n).unwrap())
}

/// The address of this host that a container reaches as `host-gateway`.
pub(super) fn host_gateway() -> IpAddr {
    let format = "{{(index .IPAM.Config 0).Gateway}}";
    let gateway = docker(&["network", "inspect", "bridge", "--format", format]);
    gateway.trim().parse().unwrap()
}

/// Addresses of this host that a container reaches and a test build may dial, each the gateway of a network of its own:
/// one address has few live sockets (docs/spec/collect.md#limits), so many relays need several.
pub(super) struct Hosts {
    pub(super) addresses: Vec<IpAddr>,
    networks: Vec<String>,
}

impl Hosts {
    pub(super) fn new(n: usize) -> Hosts {
        let mut hosts = Hosts {
            addresses: Vec::new(),
            networks: Vec::new(),
        };
        while hosts.addresses.len() < n {
            // The pool of Docker begins at 172.17.0.0, so only another test can have the same subnet: then another one.
            let [a, b, ..] = RandomState::new().build_hasher().finish().to_ne_bytes();
            let (name, base) = (fresh_name(), b & 0xf0);
            let subnet = format!("172.16.{a}.{base}/28");
            let made = Command::new("docker")
                .args(["network", "create", "--subnet", &subnet, &name])
                .output()
                .unwrap();
            if made.status.success() {
                hosts.networks.push(name);
                hosts.addresses.push(IpAddr::from([172, 16, a, base + 1]));
            } else {
                let said = String::from_utf8_lossy(&made.stderr);
                assert!(said.contains("overlaps"), "{said}");
            }
        }
        hosts
    }

    /// The names under which the roles reach relay 0 to `n` of `replay_on` the addresses.
    pub(super) fn relays(&self, n: usize) -> Vec<String> {
        let on = self.addresses.iter().cycle().take(n).enumerate();
        on.map(|(i, address)| format!("r{i}.replay.test:{address}"))
            .collect()
    }
}

impl Drop for Hosts {
    fn drop(&mut self) {
        for name in &self.networks {
            let _ = Command::new("docker")
                .args(["network", "rm", name])
                .output();
        }
    }
}

/// `replay_on` the address of the host in the default bridge, which the containers reach as `host-gateway`.
pub(super) async fn replay_for_containers(
    relays: usize,
    corpus: Vec<Event>,
    paths: Vec<Paths>,
) -> (bigbrotr_replay::Handle, Vec<String>) {
    replay_on(&[host_gateway()], relays, corpus, paths).await
}

/// Replay relays that listen on 127.0.0.2, as every replay relay, with a listener for each on one of `addresses` in
/// turn, in the range of the test network that a test build may dial. Their URLs.
pub(super) async fn replay_on(
    addresses: &[IpAddr],
    relays: usize,
    corpus: Vec<Event>,
    paths: Vec<Paths>,
) -> (bigbrotr_replay::Handle, Vec<String>) {
    let config = Config {
        corpus,
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_with_paths(config, paths).await.unwrap();
    let mut urls = Vec::new();
    for (relay, address) in addresses.iter().cycle().take(relays).enumerate() {
        let listener = tokio::net::TcpListener::bind((*address, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = net.addr(relay);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    if let Ok(mut relay) = tokio::net::TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut relay).await;
                    }
                });
            }
        });
        let url = net.url(relay);
        let path = url.splitn(4, '/').nth(3).unwrap_or_default();
        urls.push(
            format!("ws://r{relay}.replay.test:{port}/{path}")
                .trim_end_matches('/')
                .to_owned(),
        );
    }
    (net, urls)
}

/// Property: after `init --yes` and `docker compose up -d --wait` of an operator that is not root, with `observe` on,
/// each role runs as that operator with its own secret files (mode 0600), in the container settings of
/// docs/spec/deploy.md#hardening, and has logged in to ClickHouse with its password; the data folder is the operator's;
/// Prometheus has each role up. The secret of a ranking that is signed is in maintain alone, also its variable. A role
/// that starts while its engine is away becomes healthy when the engine is back. Hostile: a relay on 127.0.0.1 is refused. Sources of truth: `docker inspect`, the files on the host, the query log of
/// ClickHouse, the targets page of Prometheus.
#[test]
fn secrets_readable_under_compose() {
    let flags = ["--relay", "wss://relay.example.com", "--provenance", "off"];
    let release = Release::new(&flags, &[]);
    let file = release.dir.join("bigbrotr.toml");
    let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    let toml = fs::read_to_string(&file).unwrap();
    let signed = toml
        .replacen(
            "\n[rank]\n",
            &format!("\n[rank]\nseeds = [\"{seed}\"]\n"),
            1,
        )
        .replacen(
            "\n[rank.publish]\n",
            "\n[rank.publish]\nenabled = true\n",
            1,
        );
    fs::write(&file, signed).unwrap();
    release.bigbrotr(&["key", "new", "nip85"]);
    release.set_env(&["COMPOSE_PROFILES"], "COMPOSE_PROFILES=observe\n");
    release.up();
    let mut cases = Cases::default();
    let own = fs::metadata(&release.dir).unwrap();
    let user = format!("{}:{}", own.uid(), own.gid());

    cases.run("each_role_has_its_own_secrets", || {
        let reader = ("reader", &["ch_reader", "pg_reader"][..]);
        for (role, secrets) in ROLES.into_iter().chain([reader]) {
            let of = release.inspect(role);
            let signs = role == "maintain";
            let mut secrets: BTreeSet<String> = secrets.iter().map(|s| (*s).to_owned()).collect();
            secrets.extend(signs.then(|| "nip85_key".to_owned()));
            let names = of["Config"]["Env"].as_array().unwrap().iter();
            let mut names = names.filter_map(|line| line.as_str()?.split_once('='));
            assert_eq!(
                names.any(|(name, _)| name == "BIGBROTR_NIP85_KEY_FILE"),
                signs,
                "{role}"
            );
            let mounted: BTreeSet<String> = of["Mounts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| {
                    let name = m["Destination"].as_str()?.strip_prefix("/run/secrets/")?;
                    let source = Path::new(m["Source"].as_str()?);
                    let file = fs::metadata(source).unwrap();
                    assert_eq!(
                        (file.mode() & 0o777, file.uid()),
                        (0o600, own.uid()),
                        "{name}"
                    );
                    Some(name.to_owned())
                })
                .collect();
            assert_eq!(mounted, secrets, "{role}");
        }
        let logged_in = release.admin(
            "SYSTEM FLUSH LOGS query_log; SELECT DISTINCT user FROM system.query_log ORDER BY user",
        );
        for user in ["admin", "census", "collect"] {
            assert!(logged_in.lines().any(|l| l == user), "{user}: {logged_in}");
        }
    });
    cases.run("the_data_folder_is_the_operators", || {
        for folder in ["data/clickhouse", "data/postgres", "data/prometheus"] {
            for entry in fs::read_dir(release.dir.join(folder)).unwrap() {
                let entry = entry.unwrap();
                assert_eq!(entry.metadata().unwrap().uid(), own.uid(), "{entry:?}");
            }
        }
    });
    cases.run("container_settings", || {
        for service in [
            "clickhouse",
            "postgres",
            "migrate",
            "collect",
            "census",
            "maintain",
            "reader",
            "serve",
            "prometheus",
        ] {
            let of = release.inspect(service);
            let host = &of["HostConfig"];
            assert_eq!(of["Config"]["User"], json!(user), "{service}");
            assert_eq!(
                host["SecurityOpt"],
                json!(["no-new-privileges:true"]),
                "{service}"
            );
            assert_eq!(host["Privileged"], json!(false), "{service}");
            assert_eq!(host["CapAdd"], Value::Null, "{service}");
            let published: Vec<&Value> = of["NetworkSettings"]["Ports"]
                .as_object()
                .unwrap()
                .values()
                .filter_map(Value::as_array)
                .flatten()
                .map(|p| &p["HostIp"])
                .collect();
            let want: &[&str] = if ["clickhouse", "serve"].contains(&service) {
                &["127.0.0.1"]
            } else {
                &[]
            };
            assert_eq!(json!(published), json!(want), "{service}");
            if service != "migrate" {
                assert_ne!(host["Memory"], json!(0), "{service}");
            }
            if [
                "migrate", "collect", "census", "maintain", "serve", "reader",
            ]
            .contains(&service)
            {
                assert_eq!(host["ReadonlyRootfs"], json!(true), "{service}");
                assert_eq!(host["CapDrop"], json!(["ALL"]), "{service}");
                assert_eq!(host["Tmpfs"], json!({"/tmp": "size=64m"}), "{service}");
                assert_eq!(host["LogConfig"]["Type"], json!("local"), "{service}");
            }
        }
    });
    cases.run("prometheus_has_each_role_up", || {
        let page = "wget -qO- 'http://127.0.0.1:9090/api/v1/targets?state=active'";
        until("each target is up", || {
            let out = release.compose(&[&EXEC[..], &["prometheus", "sh", "-c", page]].concat());
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
            let up: BTreeSet<&str> = doc["data"]["activeTargets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["health"] == "up")
                .filter_map(|t| t["labels"]["instance"].as_str())
                .collect();
            up == BTreeSet::from(["census:9465", "collect:9464", "maintain:9467", "serve:9466"])
        });
    });
    cases.run("the_commands_log_in_by_their_files", || {
        for args in [
            &["relay", "list"][..],
            &["status", "census"],
            &["sql", "SELECT count() FROM bb.events"],
            &["backup", "list", "--from", "file:///run/bigbrotr/none"],
            &["rebuild", "event_ids", "--dry-run"],
        ] {
            let out = release.command("./bigbrotr", args).output().unwrap();
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(
                !said.contains("login") && !said.contains("secret file"),
                "{args:?}: {said}"
            );
        }
        let id = "0".repeat(64);
        // Exit 1 up to the first rebuild of the id index by maintain (docs/spec/cli.md, "retry later").
        until("the id index is built", || {
            let out = release.command("./bigbrotr", &["event", &id]).output();
            let out = out.unwrap();
            let said = String::from_utf8_lossy(&out.stderr);
            let rebuilt = !said.contains("the id index is being rebuilt");
            let code = if rebuilt { 4 } else { 1 };
            assert_eq!(out.status.code(), Some(code), "{said}");
            rebuilt
        });
        let users = release.admin(
            "SYSTEM FLUSH LOGS query_log; SELECT DISTINCT user FROM system.query_log \
             WHERE user = 'reader' OR position(query, 'bb.events') > 0 AND user != 'admin'",
        );
        assert_eq!(users, "reader\n");
        // A command whose password file is missing names the file; the others go on.
        let file = release.dir.join("secrets/ch_reader");
        let away = release.dir.join("secrets/away");
        fs::rename(&file, &away).unwrap();
        // With `-c` in a container of its own, which reads the folder: the service `reader` has the file that it started with.
        let own = ["-c", "/etc/bigbrotr/bigbrotr.toml", "relay", "list"];
        let out = release.command("./bigbrotr", &own).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let status = release.command("./bigbrotr", &["status"]).output().unwrap();
        fs::rename(&away, &file).unwrap();
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(
            said.contains("secret file /run/bigbrotr/secrets/ch_reader: missing"),
            "{said}"
        );
        assert_ne!(status.status.code(), Some(2));
    });
    // The ranking is published, and nobody writes the relays of an event down any more: the census reads the first with no
    // seeds and no memory, and each role has to know the second.
    cases.run("one_count_in_each_container", || {
        let sql = "INSERT INTO seen VALUES ('live', 38151, '{1,2}', now(), 20000, 38151, 0) \
                   ON CONFLICT (lane) DO UPDATE SET events = excluded.events, relays = excluded.relays";
        let psql = ["postgres", "psql", "-U", "bigbrotr", "-qc", sql];
        text(&release.compose(&[&EXEC[..], &psql].concat()), sql);
        let said = super::reader::one_count_in_each_container(&release);
        assert!(said.starts_with("38,151 events"), "{said}");
        assert!(!said.lines().next().unwrap().contains("relay"), "{said}");
    });
    cases.run("a_relay_on_loopback_is_refused", || {
        let toml = fs::read_to_string(release.dir.join("bigbrotr.toml")).unwrap();
        let hostile = toml.replace("wss://relay.example.com", "wss://127.0.0.1");
        assert_ne!(toml, hostile);
        fs::write(release.dir.join("hostile.toml"), hostile).unwrap();
        let out = release
            .command(
                "./bigbrotr",
                &["-c", "/run/bigbrotr/hostile.toml", "config", "check"],
            )
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(said.contains("loopback address"), "{said}");
    });
    // The status row of a start is written before the role reads its file, with the password of its secret file.
    cases.run("a_start_that_fails_is_a_start", || {
        let state = || {
            let sql = "SELECT state FROM role_status WHERE role = 'maintain'";
            let psql = ["postgres", "psql", "-U", "bigbrotr", "-Atc", sql];
            text(&release.compose(&[&EXEC[..], &psql].concat()), sql)
        };
        text(&release.compose(&["stop", "maintain"]), "stop");
        assert_eq!(state(), "stopped\n");
        let run = [
            "run",
            "--rm",
            "--no-deps",
            "maintain",
            "-c",
            "/none.toml",
            "maintain",
        ];
        assert_eq!(release.compose(&run).status.code(), Some(2));
        assert_eq!(state(), "running\n");
    });
    cases.run("a_role_waits_for_an_engine_that_is_away", || {
        text(&release.compose(&["stop"]), "stop");
        let roles = [
            "up",
            "-d",
            "--no-deps",
            "collect",
            "census",
            "maintain",
            "serve",
        ];
        text(&release.compose(&roles), "the roles with no engine");
        text(
            &release.compose(&["start", "clickhouse", "postgres"]),
            "start",
        );
        for role in ["collect", "maintain", "serve"] {
            until(&format!("{role} is healthy again"), || {
                release.inspect(role)["State"]["Health"]["Status"] == "healthy"
            });
        }
    });
}

/// Property: the commands of the `next:` block of `init --yes` work as a person pastes them, one after the other in a
/// shell in the install folder: the first starts every service on empty engines, the second then exits 0 and prints the
/// first screen, and the third the link of the pages. Source of truth: the block that `init` printed, and the services
/// that Docker says are running.
#[test]
fn next_block_works_as_pasted() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    let next = release
        .said
        .lines()
        .filter_map(|l| l.strip_prefix("next\t"));
    let next: Vec<&str> = next.collect();
    assert_eq!(
        next,
        [
            "docker compose up -d",
            "./bigbrotr status",
            "./bigbrotr open"
        ]
    );
    let paste = |command: &str| {
        text(
            &release.command("sh", &["-c", command]).output().unwrap(),
            command,
        )
    };
    let shown: Vec<String> = next.into_iter().map(paste).collect();
    // The second command runs in the second after the first one: nothing is wrong, and nothing is unknown.
    let verdict = shown[1].lines().next().unwrap().split('\t').nth(1);
    assert!(
        ["starting", "ok", "warn"].map(Some).contains(&verdict),
        "{}",
        shown[1]
    );
    assert!(shown[2].starts_with("on this machine:  http://127.0.0.1:"));
    let running = release.compose(&["ps", "--services", "--status", "running"]);
    let running = text(&running, "ps");
    assert_eq!(
        running.lines().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "census",
            "clickhouse",
            "collect",
            "maintain",
            "postgres",
            "reader",
            "serve"
        ])
    );
}

/// Property: `./bigbrotr` gives the binary the terminal of the person: with `LANG=C` a terminal shows the ASCII forms of
/// docs/spec/cli.md#output where a UTF-8 locale shows marks, with `NO_COLOR=1` no escape sequence where one is without
/// it, and `COLUMNS` of the shell is that of the container. Hostile: with no `bigbrotr.toml` it ends with an error and
/// makes no folder in its place. Sources of truth: the bytes on the terminal, `docker inspect`, the install folder.
#[test]
fn cli_service_terminal_and_config() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    // `config env` on a terminal, with the mark of its line.
    let shown = |variables: &[(&str, &str)]| {
        let mut script = release.command("script", &["-qec", "./bigbrotr config env", "/dev/null"]);
        script
            .env("TERM", "xterm-256color")
            .envs(variables.iter().copied());
        text(&script.output().unwrap(), "config env on a terminal")
    };
    let plain = shown(&[("LANG", "C"), ("NO_COLOR", "1")]);
    assert!(plain.is_ascii() && !plain.contains('\u{1b}'), "{plain}");
    let marked = shown(&[("LANG", "C.UTF-8")]);
    assert!(!marked.is_ascii() && marked.contains('\u{1b}'), "{marked}");
    let no_color = shown(&[("LANG", "C.UTF-8"), ("NO_COLOR", "1")]);
    assert!(
        !no_color.is_ascii() && !no_color.contains('\u{1b}'),
        "{no_color}"
    );

    let mut run = release.command(
        "docker",
        &[
            "compose",
            "--progress",
            "quiet",
            "run",
            "-d",
            "cli",
            "--version",
        ],
    );
    let id = text(&run.env("COLUMNS", "100").output().unwrap(), "run -d");
    let env = docker(&["inspect", "--format", "{{json .Config.Env}}", id.trim()]);
    let env: Vec<String> = serde_json::from_str(&env).unwrap();
    assert!(env.contains(&"COLUMNS=100".to_owned()), "{env:?}");
    assert!(!env.iter().any(|e| e.starts_with("NO_COLOR=")), "{env:?}");

    let config = release.dir.join("bigbrotr.toml");
    fs::remove_file(&config).unwrap();
    let out = release
        .command("./bigbrotr", &["config", "check"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    fs::symlink_metadata(&config).expect_err("a folder in the place of bigbrotr.toml");
}

/// Property: the five steps of docs/spec/deploy.md#move-clickhouse move a stack that has collected to another folder:
/// `docker compose stop` ends collect with exit 0 (Docker kills it with 137 after its 30 s), the second pass of rsync
/// lists nothing, and on the new folder `doctor` exits 0, the record holds every event of the relays, and the old folder
/// takes no further write. Source of truth: the events of the replay relays, the exit code that Docker keeps, rsync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn move_data_folder() {
    const EVENTS: usize = 200;
    if released() {
        return; // the dial guard of a release refuses every relay of a test
    }
    let (_net, urls) = replay_for_containers(2, recent(EVENTS), Vec::new()).await;
    let relays: Vec<&str> = urls.iter().flat_map(|u| ["--relay", u]).collect();
    let release = Release::new(&relays, &relays_of(2));
    release.up();
    let count = || {
        release.admin("SELECT (SELECT uniqExact(id) FROM bigbrotr.events), (SELECT uniqExact(id, relay) FROM bigbrotr.sightings)")
    };
    let whole = format!("{EVENTS}\t{}\n", 2 * EVENTS);
    until("both relays are collected", || count() == whole);

    text(&release.compose(&["stop"]), "stop");
    assert_eq!(release.inspect("collect")["State"]["ExitCode"], json!(0));
    let to = release.dir.with_file_name("a bigger disk");
    let copy = |flags: &str| {
        let to = format!("{}/", to.display());
        text(
            &release
                .command("rsync", &[flags, "--itemize-changes", "data/", &to])
                .output()
                .unwrap(),
            "rsync",
        )
    };
    copy("-aHAX");
    assert_eq!(copy("-aHAXn"), "");
    release.set_env(
        &["BIGBROTR_DATA"],
        &format!("BIGBROTR_DATA='{}'\n", to.display()),
    );
    release.up();
    release.bigbrotr(&["doctor"]);
    assert_eq!(count(), whole);
    let data = release.inspect("clickhouse")["Mounts"].to_string();
    assert!(data.contains(to.to_str().unwrap()), "{data}");
    let old = release.dir.join("data/clickhouse/status");
    fs::symlink_metadata(old).expect_err("a server runs on the old folder");
}

/// The bucket of the object store of a test, and the key of the S3 server of compose.yaml.
pub(super) const BUCKET: &str = "bb-release";
pub(super) const KEY: &str = "bigbrotr-test bigbrotr-test-secret";

/// A stack with the S3 server of compose.yaml (docs/spec/deploy.md#test-s3) as a service on its network, its bucket and
/// `secrets/backup_credentials`; the backup target is a folder of that bucket. `flags`, `relays` and `more`: of
/// `Release::beside_services`. No role runs yet.
pub(super) fn with_object_store(flags: &[&str], relays: &[String], more: &Value) -> Release {
    let release = beside_object_store(flags, relays, more);
    release.bigbrotr(&["config", "env"]);
    release.wait_for(&["s3"]);
    make_bucket(&release);
    release
}

/// `with_object_store` before its first `config env`: no service runs yet, and there is no bucket.
pub(super) fn beside_object_store(flags: &[&str], relays: &[String], more: &Value) -> Release {
    let compose = root().join("compose.yaml");
    let args = ["--profile", "test", "config", "--format", "json"];
    let doc = docker(&[&["compose", "-f", compose.to_str().unwrap()], &args[..]].concat());
    let mut doc: Value = serde_json::from_str(&doc).unwrap();
    let mut s3 = doc["services"]["s3"].take();
    for key in ["network_mode", "profiles", "depends_on"] {
        s3.as_object_mut().unwrap().remove(key);
    }
    let configs = json!({"s3-identities": {"content": doc["configs"]["s3-identities"]["content"]}});
    let mut all = json!({"services": {"s3": s3}, "configs": configs});
    merge(&mut all, more);
    let target = format!("s3://{BUCKET}/install?endpoint=http://s3:18333");
    let release = Release::beside_services(&[flags, &["--backup", &target]].concat(), relays, &all);
    release.secret("backup_credentials", KEY);
    release
}

pub(super) fn make_bucket(release: &Release) {
    let make = format!("echo 's3.bucket.create -name {BUCKET}' | weed shell");
    let made = release.compose(&[&EXEC[..], &["s3", "sh", "-c", &make]].concat());
    text(&made, "the bucket");
}

/// Property: with an `s3://` target, `backup run` and `backup verify` end well, and `restore` of that backup into empty
/// engines gives back every event, after which each role starts and `doctor` exits 0. Sources of truth: the exit codes of
/// docs/spec/cli.md#exit-codes, the ids of the events of the test, docs/spec/deploy.md#restore.
#[test]
fn backup_to_an_object_store() {
    let release = with_object_store(&["--relay", "wss://relay.example.com"], &[], &json!({}));
    // No maintain yet: its first backup of the day and that of the command would have the id of one minute.
    release.wait_for(&["collect"]);
    let events = synthetic(200);
    let lines = events
        .iter()
        .flat_map(|e| [&e.to_json()[..], b"\n"].concat());
    fs::write(release.dir.join("events.jsonl"), lines.collect::<Vec<u8>>()).unwrap();
    release.bigbrotr(&["import", "events.jsonl", "--source", "test"]);
    let hex = |id: [u8; 32]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut ids: Vec<String> = events.iter().map(|e| hex(e.id.0)).collect();
    ids.sort();
    let whole = format!("{}\n", ids.join("\n"));
    let record =
        || release.admin("SELECT DISTINCT lower(hex(id)) AS id FROM bigbrotr.events ORDER BY id");
    assert_eq!(record(), whole);

    let run: Value = serde_json::from_str(&release.bigbrotr(&["backup", "run", "--json"])).unwrap();
    let id = run["id"].as_str().unwrap();
    release.bigbrotr(&["backup", "verify", id]);

    let old = ["clickhouse", "postgres", "migrate", "collect"];
    let gone = release.compose(&[&["rm", "--stop", "--force"], &old[..]].concat());
    text(&gone, "the old containers");
    release.set_env(&["BIGBROTR_DATA"], "BIGBROTR_DATA=./data-restored\n");
    release.wait_for(&["clickhouse", "postgres"]);
    release.bigbrotr(&["restore", id, &format!("--confirm={id}")]);
    release.up();
    release.bigbrotr(&["doctor"]);
    assert_eq!(record(), whole);
}
