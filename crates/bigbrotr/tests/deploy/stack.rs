//! The release compose.yaml (docs/spec/deploy.md#compose-yaml, #network, #hardening, #move-clickhouse), as `release-files`
//! joins it from `release.yaml` and the pieces of `deploy/`: the services of the specification, and each role on
//! real containers after `init --yes`, as an operator that is not root runs it. The services run the binary of this
//! build in an image of the test host, or, with `RELEASE_IMAGE`, the release image as it is.

use std::collections::BTreeSet;
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::IpAddr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_core::Event;
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Config, Paths, Rate, Server};
use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

use super::generated::{BASE, BIN, SEEDS};
use super::release::{IMAGE, var};
use super::{EXEC, Removed, cores, root, until};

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
        assert!(said.starts_with("38151 events"), "{said}");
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
