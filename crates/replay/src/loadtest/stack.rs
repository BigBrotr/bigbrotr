//! The Compose stack of a run (tests/load/compose.yaml): its files, its start and removal, the shares of `memory`
//! from `bigbrotr config check`, and the cgroup files of its containers.

use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::ops::RangeInclusive;
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The project name of the load test stack when `COMPOSE_PROJECT_NAME` names none (tools/longrun names
/// `bigbrotr-loadtest`, the project whose containers a full gate pauses). Its ports are ports of `PORTS` that it
/// holds for the run (`take_ports`), so they are never those of the development engines, of staging or of another
/// stack on the host.
const PROJECT: &str = "bigbrotr-loadtest";
/// The refusal of the Docker daemon to exec into a paused container.
const PAUSED_EXEC: &str = "is paused, unpause the container before exec";
/// The longest wait for the stack to run again after a pause: a hang guard, longer than any full gate.
const PAUSE_MAX: Duration = Duration::from_secs(6 * 3600);
/// The time in which no container was paused that a start may take (`WAIT_SECS` of gates/wait-healthy).
const START_SECS: u64 = 600;
/// The interval of the health checks of the engines (`BB_LOAD_CHECK_SECS` of tests/load/compose.yaml). Their retries
/// (`BB_LOAD_START_RETRIES`) are `START_SECS / CHECK_SECS`: Docker runs no check in a paused container and keeps its
/// failing streak, so the failed checks of an engine end a start only after `START_SECS` of unpaused time, as
/// `WAIT_SECS` does. Not a start period: Docker counts no failed check in it only while the status is
/// `starting`, a pause sets `unhealthy`, and after the unpause each failed check counts again (measured).
const CHECK_SECS: u64 = 2;
/// The replay relays listen here; the engines are on 127.0.0.1, which the dial guard of collect refuses for a relay.
pub const RELAYS_AT: std::net::Ipv4Addr = std::net::Ipv4Addr::new(127, 0, 2, 1);
/// The `batch` rows with the commit time of each (`acked`), and the table `relay`, of PostgreSQL as ClickHouse reaches
/// them on the network of the stack. The view is the harness's, in a schema of its own (`Stack::up`).
pub const PG_FROM_CH: &str =
    "postgresql('postgres:5432', 'bigbrotr', 'batch', 'bigbrotr', 'bigbrotr', 'harness')";
/// The view of `PG_FROM_CH`: an epoch is confirmed when its `batch` row commits (docs/spec/flow.md#epoch), so its
/// commit time (`track_commit_timestamp`, set in tests/load/compose.yaml) is the confirmation time.
const BATCH_VIEW: &str = "CREATE SCHEMA IF NOT EXISTS harness; CREATE OR REPLACE VIEW harness.batch AS \
    SELECT epoch, writer, w, chain_ms, pg_xact_commit_timestamp(xmin) AS acked FROM public.batch";
/// The table `relay_status` of collect (docs/spec/data.md#postgresql), which row 5 reads.
pub const RELAY_STATUS: &str =
    "postgresql('postgres:5432', 'bigbrotr', 'relay_status', 'bigbrotr', 'bigbrotr')";
pub const REGISTRY: &str =
    "postgresql('postgres:5432', 'bigbrotr', 'relay', 'bigbrotr', 'bigbrotr')";
/// The row `governor` of collect (docs/spec/data.md#postgresql), which row 7 reads at each of its readings.
pub const GOVERNOR: &str =
    "postgresql('postgres:5432', 'bigbrotr', 'governor', 'bigbrotr', 'bigbrotr')";

/// The SQL users of the user step of `migrate` (docs/spec/deploy.md#secrets): the `secrets` of `migrate` in
/// tests/load/compose.yaml, one file `ch_<user>` each.
const SECRET_USERS: [&str; 4] = ["collect", "census", "reader", "reader_public"];
/// The password of the engine URLs of the stack. Each secret file holds it, so the user step changes no login:
/// `collect` and `reader` log in with it.
const PASSWORD: &str = "bigbrotr";

/// The `bandwidth` of the `bigbrotr.toml` of the stack, in bytes a second (`20MB/s`).
pub const BANDWIDTH_BYTES_S: u64 = 20_000_000;

/// The name of replay relay `i` on port `port`, which `BB_TEST_HOSTS` points at the address of the relay.
pub fn relay_url(i: usize, port: u16) -> String {
    format!("ws://r{i}.replay.test:{port}")
}

/// The stack of one run: the compose files, the folder of its files and its ports.
#[derive(Clone)]
pub struct Stack {
    /// The compose file, then the files that change it (the crash drill's `tests/load/crash.yaml`).
    compose: Vec<PathBuf>,
    project: String,
    dir: PathBuf,
    env: Vec<(&'static str, String)>,
    ch_port: u16,
    metrics_port: u16,
    /// The claims of its ports, held until the last clone of the stack is dropped.
    _claims: Arc<[Claim]>,
}

/// The ports of the stacks (its ClickHouse, its PostgreSQL and the metrics of collect), in the order of the take: every
/// port from 1024 that is outside the ephemeral range of Linux (`net.ipv4.ip_local_port_range`, 32768 to 60999 by
/// default), from which the kernel takes the local port of every outgoing connection and of every bind to port 0. A
/// port of that range that was free when a run started was the local port of a connection on 127.0.0.1 when collect
/// bound it minutes later; a port outside it is taken only by a bind that names it. From 30000 up first, so on
/// the default range the ports are 30000 to 32767, then 61000 to 65535, and the fixed ports below 30000 of the
/// development engines (15432, 18123) and of staging (25432, 28123) come last; a wider ephemeral range moves the take
/// to the ports that are left, and only one that covers 1024 to 65535 leaves none.
const PORTS: [RangeInclusive<u16>; 2] = [30_000..=65_535, 1_024..=29_999];
/// The prefix of the abstract socket name (unix(7)) of a claim on a port of `PORTS`: `<CLAIM><port>`.
const CLAIM: &str = "bigbrotr-loadtest-port-";
/// The ephemeral range of the host.
const EPHEMERAL: &str = "/proc/sys/net/ipv4/ip_local_port_range";

/// A port that this process holds for a stack: the abstract socket `<CLAIM><port>`. A name of the abstract namespace
/// is bound by one socket of the network namespace at a time, and the kernel frees it when its socket closes, also
/// when the process ends by a crash; so two harness processes of the host never hold the same port, and no file is
/// left to clean.
struct Claim {
    port: u16,
    _socket: UnixListener,
}

/// The ephemeral range of `ip_local_port_range` (`<first>\t<last>`).
fn ephemeral(text: &str) -> Option<RangeInclusive<u16>> {
    let mut it = text.split_whitespace().map(str::parse::<u16>);
    match (it.next(), it.next(), it.next()) {
        (Some(Ok(first)), Some(Ok(last)), None) => Some(first..=last),
        _ => None,
    }
}

/// The first `n` ports of `ranges`, in order, outside `ephemeral`, that this process can claim and that no socket of
/// 127.0.0.1 holds now (another process can hold a port that it names: a server, an older harness), each claimed.
fn take_ports(
    ranges: &[RangeInclusive<u16>],
    ephemeral: &RangeInclusive<u16>,
    n: usize,
) -> io::Result<Vec<Claim>> {
    let mut claims = Vec::with_capacity(n);
    let ports = ranges.iter().flat_map(Clone::clone);
    for port in ports.filter(|p| !ephemeral.contains(p)) {
        if claims.len() == n {
            break;
        }
        let name = SocketAddr::from_abstract_name(format!("{CLAIM}{port}"))?;
        let socket = match UnixListener::bind_addr(&name) {
            Ok(socket) => socket,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e),
        };
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            claims.push(Claim {
                port,
                _socket: socket,
            });
        }
    }
    if claims.len() < n {
        return Err(failed(
            "the ports of the stack",
            format!(
                "{n} free ports of {} outside the ephemeral range {}-{} ({EPHEMERAL}) are needed, found {}: \
                 the others are held by another stack or process, or in the ephemeral range",
                ranges
                    .iter()
                    .map(|r| format!("{}-{}", r.start(), r.end()))
                    .collect::<Vec<_>>()
                    .join(", "),
                ephemeral.start(),
                ephemeral.end(),
                claims.len()
            ),
        ));
    }
    Ok(claims)
}

/// Writes `<secrets>/ch_<user>` for each user of `SECRET_USERS`: the line `PASSWORD`, mode 0600, owned by this
/// process (the file rules of docs/spec/security.md#secrets); returns `<uid>:<gid>` of the files, as which `migrate`
/// runs. Each file is written in full under a name of its own, then renamed over the name of the user, so a reader
/// never sees a part of it and a link at that name is replaced, not followed. `secrets` must be a folder, not a link.
fn write_secrets(secrets: &Path) -> io::Result<String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(secrets)?;
    if !std::fs::symlink_metadata(secrets)?.is_dir() {
        return Err(failed(
            "the secrets folder of the stack",
            format!("{} is not a folder", secrets.display()),
        ));
    }
    let mut owner = String::new();
    for user in SECRET_USERS {
        let part = secrets.join(format!(".ch_{user}.part"));
        match std::fs::remove_file(&part) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        // The umask can take bits off the mode of `open`.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        writeln!(file, "{PASSWORD}")?;
        file.sync_all()?;
        let meta = file.metadata()?;
        owner = format!("{}:{}", meta.uid(), meta.gid());
        std::fs::rename(&part, secrets.join(format!("ch_{user}")))?;
    }
    Ok(owner)
}

/// The shape of the stack that `config check` derived from `memory`.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    /// The computed need of the relays of the file: every relay live and the full history pool.
    pub need_bytes: u64,
    pub clickhouse_bytes: u64,
    pub collect_bytes: u64,
    pub postgres_bytes: u64,
    pub sockets: u64,
    pub live: u64,
    pub max_event_size: u64,
}

fn failed(what: &str, detail: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{what}: {detail}"))
}

impl Stack {
    /// Writes `bigbrotr.toml`, `seeds.txt`, `collect.env` and the secret files of `migrate` (`write_secrets`) into
    /// `dir` for the relays `urls` (the names of `relay_url`), whose names `BB_TEST_HOSTS` gives the addresses `ips`.
    /// `share` is the share of the network events of each relay, for the seed lines.
    pub fn prepare(
        compose: &Path,
        dir: &Path,
        urls: &[String],
        ips: &[std::net::IpAddr],
        memory: &str,
        share: f64,
    ) -> io::Result<Stack> {
        std::fs::create_dir_all(dir)?;
        let range = std::fs::read_to_string(EPHEMERAL)?;
        let range = ephemeral(&range).ok_or_else(|| failed(EPHEMERAL, range.trim()))?;
        let claims = take_ports(&PORTS, &range, 3)?;
        let [ch_port, pg_port, metrics_port] = [0, 1, 2].map(|i| claims[i].port);
        let mut toml = String::from("[collect]\nrelays = [\n");
        for u in urls {
            let _ = writeln!(toml, "  \"{u}\",");
        }
        let _ = write!(
            toml,
            "]\n\n[resources]\nmemory = \"{memory}\"\nbandwidth = \"{}MB/s\"\nconnections = \"auto\"\n",
            BANDWIDTH_BYTES_S / 1_000_000
        );
        std::fs::write(dir.join("bigbrotr.toml"), toml)?;
        // 1 × live is 10 M events a day (docs/spec/flow.md#load-test); r of the test corpus is 9.69.
        let mut seeds = String::from(
            "# date: 2026-12-15\n# staging: loadtest\n# criteria: loadtest\n\
             # window: 2026-12-15T00:00Z/2026-12-15T06:00Z\n# network_rate: 10000000\n\
             # relays_per_event: 9.69\n# bytes: total 1 478\n",
        );
        for u in urls {
            let _ = writeln!(seeds, "{u}  # {share:.6} 9.69");
        }
        std::fs::write(dir.join("seeds.txt"), seeds)?;
        let hosts: Vec<String> = urls
            .iter()
            .zip(ips)
            .filter_map(|(u, ip)| Some((u.strip_prefix("ws://")?.split(':').next()?, ip)))
            .map(|(h, ip)| format!("{h}={ip}"))
            .collect();
        let env = format!(
            "BIGBROTR_POSTGRES_URL=postgres://bigbrotr:bigbrotr@127.0.0.1:{pg_port}/bigbrotr\n\
             BIGBROTR_SEEDS=/etc/bigbrotr/seeds.txt\nBIGBROTR_METRICS_LISTEN=127.0.0.1:{metrics_port}\n\
             BB_TEST_HOSTS={}\n",
            hosts.join(",")
        );
        std::fs::write(dir.join("collect.env"), env)?;
        let owner = write_secrets(&dir.join("secrets"))?;
        Ok(Stack {
            compose: vec![compose.to_owned()],
            project: run_project(),
            dir: dir.to_owned(),
            env: vec![
                ("BB_LOAD_DIR", dir.display().to_string()),
                ("BB_LOAD_CH_PORT", ch_port.to_string()),
                ("BB_LOAD_PG_PORT", pg_port.to_string()),
                ("BB_LOAD_USER", owner),
                ("BB_LOAD_CHECK_SECS", CHECK_SECS.to_string()),
                (
                    "BB_LOAD_START_RETRIES",
                    (START_SECS / CHECK_SECS).to_string(),
                ),
            ],
            ch_port,
            metrics_port,
            _claims: claims.into(),
        })
    }

    /// Adds the keys `collect` to the table `[collect]` and the keys `resources` to the table `[resources]` of the
    /// `bigbrotr.toml` of `prepare`, each one or more lines (`since = "2026-10-01"`): row 7 writes the window of
    /// history and `disk_free_min`. `[resources]` is the last table of that file, so its keys go at the end.
    pub fn add_keys(&self, collect: &str, resources: &str) -> io::Result<()> {
        let path = self.dir.join("bigbrotr.toml");
        let toml = std::fs::read_to_string(&path)?;
        if !toml.starts_with("[collect]\n") {
            return Err(failed(
                "bigbrotr.toml of the stack",
                "it does not start with [collect]",
            ));
        }
        let toml = toml.replacen("[collect]\n", &format!("[collect]\n{collect}\n"), 1);
        std::fs::write(&path, format!("{toml}{resources}\n"))
    }

    /// The Compose project of the stack: the container of a `run --name` takes it as its prefix.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Reads `file` after the files before it: Compose merges each service of it into theirs.
    pub fn and_file(mut self, file: &Path) -> Stack {
        self.compose.push(file.to_owned());
        self
    }

    /// The stack in the Compose project `name` in place of the one of `prepare`: a test's own project.
    pub fn in_project(mut self, name: &str) -> Stack {
        name.clone_into(&mut self.project);
        self
    }

    /// Sets `name` for every Compose command from now on: a variable of the compose files.
    pub fn set_env(&mut self, name: &'static str, value: String) {
        self.env.push((name, value));
    }

    /// The command `docker compose <args>` on this stack, not started.
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("docker");
        c.args(["compose", "-p", &self.project]);
        for file in &self.compose {
            c.arg("-f").arg(file);
        }
        // BB_LOAD_TAG: the tag of the images that the stack builds, its project, so a build of another checkout never
        // replaces the image of this one between its build and its start.
        c.args(args)
            .env("BB_LOAD_TAG", &self.project)
            .envs(self.env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null());
        c
    }

    /// `docker compose <args>` on this stack; its standard output, or its standard error as the error. An `exec`
    /// that the daemon refuses because its container is paused runs again when no container of the stack is paused:
    /// tools/longrun pauses the containers of the job while a full gate runs, and the refusal comes before anything
    /// of the exec runs.
    pub fn run(&self, args: &[&str]) -> io::Result<String> {
        let mut deadline = None;
        loop {
            let out = self.command(args).stderr(Stdio::piped()).output()?;
            if out.status.success() {
                return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
            }
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.contains(PAUSED_EXEC) {
                return Err(failed(
                    &format!("docker compose {}", args.join(" ")),
                    err.trim(),
                ));
            }
            self.unpaused(*deadline.get_or_insert_with(|| Instant::now() + PAUSE_MAX))?;
        }
    }

    /// Waits until no container of the stack is paused; fails at `deadline`.
    fn unpaused(&self, deadline: Instant) -> io::Result<()> {
        loop {
            let out = self
                .command(&["ps", "-q", "--status", "paused"])
                .stderr(Stdio::piped())
                .output()?;
            if !out.status.success() {
                return Err(failed(
                    "docker compose ps --status paused",
                    String::from_utf8_lossy(&out.stderr).trim(),
                ));
            }
            if out.stdout.trim_ascii().is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(failed(
                    "docker compose exec",
                    format!("the stack stayed paused for {} s", PAUSE_MAX.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Starts `services` with no dependency and waits until the container of each is healthy, with
    /// gates/wait-healthy: up to `START_SECS` of time in which none was paused. Not `up --wait`: tools/longrun pauses
    /// the containers of the job while a full gate runs, also while they start; Docker marks a paused container
    /// unhealthy at once, with no failed check, and `up --wait` and the wait of Compose for a dependency end on that
    /// mark. gates/wait-healthy fails only on the failed checks of the container itself.
    pub fn start(&self, services: &[&str]) -> io::Result<()> {
        self.run(&[&["up", "-d", "--no-deps", "--no-recreate"], services].concat())?;
        let ids = self.run(&[&["ps", "-a", "-q"], services].concat())?;
        let root = super::git(&["rev-parse", "--show-toplevel"])?;
        let out = Command::new(Path::new(&root).join("gates/wait-healthy"))
            .args(ids.split_whitespace())
            .env("WAIT_SECS", START_SECS.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            return Err(failed(
                &format!("gates/wait-healthy {}", services.join(" ")),
                String::from_utf8_lossy(&out.stderr).trim(),
            ));
        }
        Ok(())
    }

    /// Starts the services in the order of the `depends_on` of tests/load/compose.yaml, each step through any pause:
    /// the engines until healthy (`start`), then `migrate` until it exits with 0 (`exit_code`), then `collect` until
    /// healthy.
    pub fn start_all(&self) -> io::Result<()> {
        self.start(&["clickhouse", "postgres"])?;
        self.run(&["up", "-d", "--no-deps", "migrate"])?;
        let code = self.exit_code("migrate")?;
        if code != 0 {
            return Err(failed(
                "migrate did not exit with 0",
                format!("exit status: {code}"),
            ));
        }
        self.start(&["collect"])
    }

    /// The exit code of the container of `service`, once it no longer runs: `docker wait` on its Id, which waits
    /// through a pause and answers at once for a container that exited before it. Not `compose wait`: before Compose
    /// 5.6.0 (the hosted runner has 5.1.3) it lists only running containers, so it fails with 1 and "no containers
    /// for project" when the service exited before that listing.
    pub fn exit_code(&self, service: &str) -> io::Result<i64> {
        let id = self.run(&["ps", "-a", "-q", service])?;
        if id.trim().is_empty() {
            return Err(failed(
                "docker compose ps",
                format!("no container of {service}"),
            ));
        }
        let code = docker(&["wait", id.trim()])?;
        code.trim()
            .parse()
            .map_err(|e| failed(&format!("docker wait {service}"), format!("{e}: {code}")))
    }

    /// Builds the collect image and reads the shares of `memory` with `config check` of that build.
    pub fn shape(&self) -> io::Result<Shape> {
        self.run(&["build", "collect"])?;
        let text = self.run(&[
            "run",
            "--rm",
            "--no-deps",
            "collect",
            "config",
            "check",
            "--json",
            "/etc/bigbrotr/bigbrotr.toml",
        ])?;
        let doc: Value =
            serde_json::from_str(&text).map_err(|e| failed("config check --json", e))?;
        if doc["ok"] != Value::Bool(true) {
            return Err(failed("config check", &doc["errors"]));
        }
        let n = |section: &str, key: &str| {
            doc[section][key]
                .as_u64()
                .ok_or_else(|| failed("config check --json", format!("no {section}.{key}")))
        };
        let part = |service: &str| {
            let parts = doc["memory"]["parts"].as_array().into_iter().flatten();
            let of = |part: &&Value| part["service"] == service;
            let bytes = parts
                .into_iter()
                .find(of)
                .and_then(|part| part["bytes"].as_u64());
            bytes.ok_or_else(|| failed("config check --json", format!("no part of {service}")))
        };
        Ok(Shape {
            need_bytes: n("collect", "need_bytes")?,
            clickhouse_bytes: part("clickhouse")?,
            collect_bytes: part("collect")?,
            postgres_bytes: part("postgres")?,
            sockets: n("collect", "sockets")?,
            live: n("collect", "live")?,
            max_event_size: n("collect", "max_event_size_bytes")?,
        })
    }

    /// Removes any stack of an earlier run with its volumes, then starts this one with the memory limits of `shape`
    /// and waits until collect is healthy: its first epoch is acknowledged.
    pub fn up(&mut self, shape: &Shape) -> io::Result<()> {
        self.down()?;
        self.env
            .push(("BB_LOAD_CH_MEM", shape.clickhouse_bytes.to_string()));
        self.env
            .push(("BB_LOAD_COLLECT_MEM", shape.collect_bytes.to_string()));
        self.env
            .push(("BB_LOAD_PG_MEM", shape.postgres_bytes.to_string()));
        self.start_all().map_err(|e| {
            let logs = self
                .run(&["logs", "--no-color", "--tail", "20", "migrate", "collect"])
                .unwrap_or_default();
            failed(&e.to_string(), logs)
        })?;
        self.psql(BATCH_VIEW)
    }

    /// `sql` in psql of the PostgreSQL container, on the database of the stack.
    fn psql(&self, sql: &str) -> io::Result<()> {
        self.run(&[
            "exec",
            "-T",
            "postgres",
            "psql",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "bigbrotr",
            "-d",
            "bigbrotr",
            "-c",
            sql,
        ])
        .map(drop)
    }

    /// Sets the registry state of the relays `ids`, as the census or the user would. collect reads the registry
    /// every 30 s: it stops the actor of a relay that left `active` and starts a new one for a relay that became
    /// `active` (docs/spec/collect.md#relays).
    pub fn set_state(&self, ids: &[u32], state: &str) -> io::Result<()> {
        let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
        self.psql(&format!(
            "UPDATE relay SET state = '{state}', state_at = now() WHERE id IN ({})",
            ids.join(",")
        ))
    }

    /// The container of `service` stopped and started again by `stop_start`, the one way a row does it (load test
    /// row 4 stops ClickHouse). Blocking: an async caller runs it on a thread of its own, so the feed goes on.
    pub fn stop_for(&self, service: &'static str, down: Duration) -> io::Result<Restart> {
        let id = self.run(&["ps", "-a", "-q", "--no-trunc", service])?;
        stop_start(service, id.trim(), down)
    }

    /// Stops the stack and removes its containers and volumes; the images that it built (`remove_images`) and the
    /// folder of the run stay.
    pub fn down(&self) -> io::Result<()> {
        self.run(&["down", "-v", "--remove-orphans", "--timeout", "40"])
            .map(drop)
    }

    /// The cgroup folder of the container of `service` (cgroup v2, the systemd driver of Docker).
    pub fn cgroup(&self, service: &str) -> io::Result<PathBuf> {
        let id = self.run(&["ps", "-q", "--no-trunc", service])?;
        let id = id.trim();
        if id.is_empty() {
            return Err(failed(
                "docker compose ps",
                format!("no container of {service}"),
            ));
        }
        Ok(cgroup_of(id))
    }

    /// The container of `service` as `inspect` reads it; no container is an error.
    pub fn container(&self, service: &'static str) -> io::Result<Container> {
        let id = self.run(&["ps", "-a", "-q", "--no-trunc", service])?;
        inspect(service, id.trim())
    }

    /// The container of each service of `SERVICES` as `inspect` reads it.
    pub fn containers(&self) -> io::Result<Vec<Container>> {
        SERVICES.iter().map(|s| self.container(s)).collect()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The ClickHouse of the stack as its admin user.
    pub fn ch_url(&self) -> String {
        format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", self.ch_port)
    }

    /// The ClickHouse of the stack as `reader`, whose password migrate sets to the one of its engine URL when no
    /// secret file names another (migrations/clickhouse/0001_record.sql).
    pub fn reader_url(&self) -> String {
        format!("http://reader:bigbrotr@127.0.0.1:{}", self.ch_port)
    }

    /// The address of the metrics endpoints of collect.
    pub fn metrics_addr(&self) -> String {
        format!("127.0.0.1:{}", self.metrics_port)
    }
}

/// The Compose project of the stacks of a run: `COMPOSE_PROJECT_NAME`, else `PROJECT`.
pub(crate) fn run_project() -> String {
    std::env::var("COMPOSE_PROJECT_NAME").unwrap_or_else(|_| PROJECT.to_owned())
}

/// Removes the tag of each image that Compose built for the project `project`: Compose gives an image that it builds
/// the label `com.docker.compose.project`. These are the collect image of tests/load/compose.yaml and the ClickHouse
/// image of the crash drill, each tagged with the project (`BB_LOAD_TAG`), so a run under a project of its own would
/// leave one tag each. A run calls it once, after its last stack is down; `Stack::down` does not, as rows 3 and 7 and
/// the steps run stacks of one project one after the other, all from the image of one build. An image that a
/// container still uses stays, and is an error.
pub fn remove_images(project: &str) -> io::Result<()> {
    let label = format!("label=com.docker.compose.project={project}");
    let images = docker(&[
        "image",
        "ls",
        "--filter",
        &label,
        "--format",
        "{{.Repository}}:{{.Tag}}",
    ])?;
    // An image with no tag (`<none>:<none>`) is no tag that the run left.
    for image in images.lines().filter(|i| !i.ends_with(":<none>")) {
        docker(&["image", "rm", image])?;
    }
    Ok(())
}

/// The one function of the harness that stops a container and starts it again (docs/spec/code.md#load-report):
/// `docker stop` (the grace time of its Compose service), `down`, `docker start`. Returns the Unix ms of the stop
/// command and of the start command, the container as it was before the stop and after it (a start clears
/// `OOMKilled` and sets `StartedAt`), and the raw `State.StartedAt` of the start it made: `memory_errors` takes it as
/// no error only after a clean stop of a running container, and the `oom_kill` count as a start that a step made.
pub fn stop_start(service: &'static str, id: &str, down: Duration) -> io::Result<Restart> {
    let before = inspect(service, id)?;
    let stop_ms = super::now_ms();
    docker(&["stop", id])?;
    let stopped = inspect(service, id)?;
    std::thread::sleep(down);
    let start_ms = super::now_ms();
    docker(&["start", id])?;
    let started = inspect(service, id)?;
    Ok(Restart {
        service,
        stop_ms,
        start_ms,
        before,
        stopped,
        started_at: started.started_at,
    })
}

/// The cgroup folder of the container `id` (cgroup v2, the systemd driver of Docker). A start keeps it.
pub fn cgroup_of(id: &str) -> PathBuf {
    PathBuf::from(format!("/sys/fs/cgroup/system.slice/docker-{id}.scope"))
}

/// `docker <args>`; its standard output, or its standard error as the error.
fn docker(args: &[&str]) -> io::Result<String> {
    let out = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(failed(
        &format!("docker {}", args.join(" ")),
        String::from_utf8_lossy(&out.stderr).trim(),
    ))
}

/// A stop and a start of a service that a row made (`stop_start`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restart {
    pub service: &'static str,
    pub stop_ms: u64,
    pub start_ms: u64,
    /// The container just before the stop.
    pub before: Container,
    /// The container after the stop, before the start.
    pub stopped: Container,
    /// The raw `State.StartedAt` of the start.
    pub started_at: String,
}

/// The services whose memory errors a run counts.
pub const SERVICES: [&str; 3] = ["collect", "clickhouse", "postgres"];

/// One container of a service at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub service: &'static str,
    pub id: String,
    /// The raw `State.StartedAt`.
    pub started_at: String,
    /// `State.Status`: `running`, `exited`, ...
    pub status: String,
    /// `State.OOMKilled`: Docker saw an OOM kill in the cgroup of the container. Its OOM event is not ordered with
    /// the exit and containerd 2.2 and older can drop it, so a stopped container counts by `status`.
    pub oom_killed: bool,
}

/// The `Id`, `State.StartedAt`, `State.Status` and `State.OOMKilled` of the container `id` of `service`.
pub fn inspect(service: &'static str, id: &str) -> io::Result<Container> {
    let out = Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{.Id}} {{.State.StartedAt}} {{.State.Status}} {{.State.OOMKilled}}",
            id,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = text.split_whitespace().collect();
    match (out.status.success() && !id.is_empty(), fields.as_slice()) {
        (true, [id, started_at, status, oom_killed]) => Ok(Container {
            service,
            id: (*id).to_owned(),
            started_at: (*started_at).to_owned(),
            status: (*status).to_owned(),
            oom_killed: *oom_killed == "true",
        }),
        _ => Err(failed(
            "docker inspect",
            format!("no container of {service}"),
        )),
    }
}

/// The services whose container counts as a memory error of row 2: at `end` another container than at `start`, or
/// the same one started again (its new cgroup reads `oom_kill` 0 after an OOM kill) by a start that no row made
/// (`made_start`); or at `end` not running, or ended by the OOM killer. A container that stays stopped keeps its `Id`
/// and start time and loses its cgroup, so the 1 s samples of `oom_kill` can miss the kill: its state names it.
pub fn memory_errors(
    start: &[Container],
    end: &[Container],
    made: &[Restart],
) -> Vec<&'static str> {
    start
        .iter()
        .filter(|a| {
            end.iter().find(|b| b.service == a.service).is_none_or(|b| {
                b.id != a.id
                    || b.started_at != made_start(a, made)
                    || b.status != "running"
                    || b.oom_killed
            })
        })
        .map(|a| a.service)
        .collect()
}

/// The `StartedAt` that the container `a` has when only the rows started it again: that of `a`, then the start of
/// each stop of `made` in order while that stop found the container of `a` running, as the start before left it
/// (its `StartedAt`), and its stop ended it with no OOM kill. A crash or a kill before a row's stop, or a start by
/// anything else, breaks the chain, and the start of the row after it counts as no made start: the made start then
/// hides no exit.
fn made_start<'a>(a: &'a Container, made: &'a [Restart]) -> &'a str {
    let mut at = a.started_at.as_str();
    for m in made.iter().filter(|m| m.service == a.service) {
        let clean = m.before.id == a.id
            && m.before.status == "running"
            && m.before.started_at == at
            && m.stopped.started_at == at
            && !m.stopped.oom_killed;
        if !clean {
            break;
        }
        at = &m.started_at;
    }
    at
}

/// What one read of a cgroup gives.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cgroup {
    pub memory: u64,
    pub cpu_usec: u64,
}

/// `memory.current` and `usage_usec` of `cpu.stat`; a missing file reads as 0.
pub fn read_cgroup(dir: &Path) -> Cgroup {
    let file = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let key = |text: &str, key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.trim().parse().ok())
            .unwrap_or(0)
    };
    Cgroup {
        memory: file("memory.current").trim().parse().unwrap_or(0),
        cpu_usec: key(&file("cpu.stat"), "usage_usec "),
    }
}

/// The `/metrics` text of collect, or `None` when it does not answer.
pub fn scrape(addr: &str) -> Option<String> {
    let mut tcp = TcpStream::connect(addr).ok()?;
    tcp.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    tcp.write_all(b"GET /metrics HTTP/1.0\r\nHost: collect\r\n\r\n")
        .ok()?;
    let mut text = String::new();
    tcp.read_to_string(&mut text).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    (head.split(' ').nth(1) == Some("200")).then(|| body.to_owned())
}

/// The sum over every label set of the metric `name` in a `/metrics` text; `None` when it has no sample.
pub fn metric(text: &str, name: &str) -> Option<f64> {
    metric_without(text, name, None)
}

/// The sum over the label sets of the metric `name` that do not hold the label `left_out` (`method="live"`), in a
/// `/metrics` text; `None` when the metric has no sample.
pub fn metric_without(text: &str, name: &str, left_out: Option<&str>) -> Option<f64> {
    let mut found = None;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let Some(rest) = line.strip_prefix(name) else {
            continue;
        };
        if !(rest.starts_with(' ') || rest.starts_with('{')) {
            continue;
        }
        let labels = rest
            .strip_prefix('{')
            .and_then(|r| r.split_once('}'))
            .map_or("", |(l, _)| l);
        if left_out.is_some_and(|l| labels.split(',').any(|x| x == l)) {
            found = Some(found.unwrap_or(0.0));
            continue;
        }
        if let Some(v) = rest.rsplit(' ').next().and_then(|v| v.parse::<f64>().ok()) {
            found = Some(found.unwrap_or(0.0) + v);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ephemeral range of this host.
    fn host_ephemeral() -> RangeInclusive<u16> {
        ephemeral(&std::fs::read_to_string(EPHEMERAL).unwrap()).unwrap()
    }

    /// `take_ports` on the one range `range`.
    fn take_in(
        range: RangeInclusive<u16>,
        ephemeral: &RangeInclusive<u16>,
        n: usize,
    ) -> io::Result<Vec<Claim>> {
        take_ports(std::slice::from_ref(&range), ephemeral, n)
    }

    /// The test ranges of `take_ports`, 29000 to 29083, for the caller alone until the file drops: an exclusive lock on
    /// a lock file of the host (flock(2), which waits, no clock), so a run of these tests in another process (the
    /// gate of the train, the tests of another worktree) neither takes the port that a test expects free again nor
    /// holds the ports that a test needs. A stack reaches these ports only after the 7,304 ports of 30000 to 32767 and
    /// 61000 to 65535 on the default ephemeral range.
    fn test_ranges() -> std::fs::File {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open("/run/lock/bigbrotr-replay-take-ports.lock")
            .unwrap();
        file.lock().unwrap();
        file
    }

    // Property: each stack gets three ports outside the ephemeral range of the host, so no outgoing connection can
    // hold one of them when collect or Docker binds it; two stacks prepared at once, each held, never share a port; the
    // ports are those of the engine variables and of the `BIGBROTR_METRICS_LISTEN` of collect. A bind to port 0 would
    // give a port inside that range. Race: two prepares that start at once on two threads. Source of truth:
    // `ip_local_port_range` of the host, and the files and variables of the stack.
    #[test]
    fn stacks_take_ports_outside_the_ephemeral_range() {
        let range = host_ephemeral();
        let compose = Path::new("compose.yaml");
        let start = std::sync::Barrier::new(2);
        let stacks: Vec<Stack> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..2)
                .map(|i| {
                    let start = &start;
                    s.spawn(move || {
                        let dir = std::env::temp_dir()
                            .join(format!("stack-ports-{}-{i}", std::process::id()));
                        start.wait();
                        Stack::prepare(compose, &dir, &[], &[], "24GB", 0.0).unwrap()
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        let mut ports = Vec::new();
        for stack in &stacks {
            let env = |name| {
                stack
                    .env
                    .iter()
                    .find(|(k, _)| *k == name)
                    .unwrap()
                    .1
                    .parse::<u16>()
                    .unwrap()
            };
            let collect = std::fs::read_to_string(stack.dir.join("collect.env")).unwrap();
            assert!(collect.contains(&format!(
                "BIGBROTR_METRICS_LISTEN=127.0.0.1:{}\n",
                stack.metrics_port
            )));
            assert!(collect.contains(&format!("@127.0.0.1:{}/bigbrotr\n", env("BB_LOAD_PG_PORT"))));
            assert_eq!(env("BB_LOAD_CH_PORT"), stack.ch_port);
            ports.extend([stack.ch_port, env("BB_LOAD_PG_PORT"), stack.metrics_port]);
        }
        for stack in &stacks {
            std::fs::remove_dir_all(&stack.dir).unwrap();
        }
        assert!(
            ports
                .iter()
                .all(|p| PORTS.iter().any(|r| r.contains(p)) && !range.contains(p)),
            "ports {ports:?}, ephemeral range {range:?}"
        );
        let mut distinct = ports.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), 6, "ports {ports:?}");
    }

    // Property: a port that another process holds on 127.0.0.1 is never taken (hostile); two takes that start at once
    // on one range never share a port, while each holds its claims, in 50 rounds (race); a port is free again once its
    // claim is dropped. Source of truth: a listener of the test on the port, and the claimed sets.
    #[test]
    fn a_held_port_is_skipped_and_two_takes_never_share_one() {
        let _ranges = test_ranges();
        let range = host_ephemeral();
        let stranger = (29_000..29_020)
            .find_map(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).ok())
            .unwrap();
        let held = stranger.local_addr().unwrap().port();
        let first = take_in(held..=29_039, &range, 1).unwrap();
        assert_ne!(first[0].port, held);
        let again = first[0].port;
        drop(first);
        assert_eq!(take_in(held..=29_039, &range, 1).unwrap()[0].port, again);

        for _ in 0..50 {
            let start = std::sync::Barrier::new(2);
            let takes: Vec<Vec<Claim>> = std::thread::scope(|s| {
                let runs: Vec<_> = (0..2)
                    .map(|_| {
                        let (start, range) = (&start, &range);
                        s.spawn(move || {
                            start.wait();
                            take_in(29_040..=29_079, range, 5).unwrap()
                        })
                    })
                    .collect();
                runs.into_iter().map(|r| r.join().unwrap()).collect()
            });
            let mut ports: Vec<u16> = takes.iter().flatten().map(|c| c.port).collect();
            ports.sort_unstable();
            ports.dedup();
            assert_eq!(ports.len(), 10);
        }
    }

    // Property: with no free port in the ranges the take fails and names the ranges, the ephemeral range and the count
    // it found (restricted): ranges wholly inside the ephemeral range, and a range whose every port is claimed.
    // Source of truth: the ranges written here.
    #[test]
    fn no_free_port_is_a_named_error() {
        let _ranges = test_ranges();
        let err = take_ports(&[40_000..=40_009, 50_000..=50_001], &(32_768..=60_999), 1)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("40000-40009, 50000-50001"), "{err}");
        assert!(err.contains("32768-60999"), "{err}");
        assert!(err.contains("needed, found 0"), "{err}");

        let range = host_ephemeral();
        let mut all = Vec::new();
        let err = loop {
            match take_in(29_080..=29_083, &range, 1) {
                Ok(c) => all.extend(c),
                Err(e) => break e.to_string(),
            }
        };
        assert!(all.len() <= 4);
        assert!(err.contains("29080-29083"), "{err}");
    }

    // Property: an ephemeral range wider than the default (10000 to 65000, past 30000 to 32767 and 61000 to 65535)
    // leaves the stacks the ports of `PORTS` outside it: the take still gets its three ports, each outside the range,
    // the first from 65001 up. Source of truth: the range written here.
    #[test]
    fn a_wide_ephemeral_range_leaves_the_other_ports() {
        let wide = 10_000..=65_000;
        let ports: Vec<u16> = take_ports(&PORTS, &wide, 3)
            .unwrap()
            .iter()
            .map(|c| c.port)
            .collect();
        assert!(ports.iter().all(|p| !wide.contains(p)), "{ports:?}");
        assert!(ports[0] > 65_000, "{ports:?}");
    }

    fn at(service: &'static str, id: &str, started_at: &str) -> Container {
        Container {
            service,
            id: id.into(),
            started_at: started_at.into(),
            status: "running".into(),
            oom_killed: false,
        }
    }

    // Property: a container started again (same Id, a new StartedAt, as `docker restart` or a restart after an OOM
    // kill leaves it) or replaced (a new Id) is a memory error, so its cgroup's oom_kill of 0 cannot pass as none;
    // so is one that is no longer running, or that the OOM killer ended, or that is gone; an unchanged
    // running container is not. Source of truth: the pairs written here.
    #[test]
    fn a_restart_or_a_stop_is_a_memory_error() {
        let start = [
            at("collect", "a", "2026-12-15T00:00:00.1Z"),
            at("clickhouse", "b", "2026-12-15T00:00:00.2Z"),
            at("postgres", "c", "2026-12-15T00:00:00.3Z"),
        ];
        assert!(memory_errors(&start, &start, &[]).is_empty());
        let end = [
            at("collect", "a", "2026-12-15T00:09:00.0Z"),
            at("clickhouse", "b2", "2026-12-15T00:00:00.2Z"),
            at("postgres", "c", "2026-12-15T00:00:00.3Z"),
        ];
        assert_eq!(
            memory_errors(&start, &end, &[]),
            vec!["collect", "clickhouse"]
        );
        let mut stopped = start.clone();
        stopped[1].status = "exited".into();
        stopped[2].oom_killed = true;
        assert_eq!(
            memory_errors(&start, &stopped, &[]),
            vec!["clickhouse", "postgres"]
        );
        assert_eq!(memory_errors(&start, &start[..2], &[]), vec!["postgres"]);
    }

    // Property: the start that a row made (row 4 stops ClickHouse and starts it) is no memory error; a start after it
    // that the row did not make is one (an OOM kill and a start by anything else), and so is the made start of
    // another service, or a made start whose container is no longer running. A made start excuses only a clean stop:
    // the container ran before the stop with the StartedAt of the start before it, and had no OOM kill after it;
    // else a crash or a kill before the stop, or a start in between, is hidden by it and counts. Two made starts in a row chain. Source of truth: the
    // pairs written here.
    #[test]
    fn only_a_start_that_a_row_made_is_no_memory_error() {
        let start = [at("clickhouse", "b", "2026-12-15T00:00:00.2Z")];
        let made = |service, stopped_at: &str, oom: bool, started_at: &str| {
            let before = at(service, "b", stopped_at);
            let mut stopped = before.clone();
            stopped.status = "exited".into();
            stopped.oom_killed = oom;
            Restart {
                service,
                stop_ms: 1,
                start_ms: 2,
                before,
                stopped,
                started_at: started_at.into(),
            }
        };
        let first = "2026-12-15T00:00:00.2Z";
        let again = [at("clickhouse", "b", "2026-12-15T00:05:00.0Z")];
        let ours = [made("clickhouse", first, false, "2026-12-15T00:05:00.0Z")];
        assert!(memory_errors(&start, &again, &ours).is_empty());
        assert_eq!(memory_errors(&start, &again, &[]), vec!["clickhouse"]);
        // Killed and started again after the row's start: another StartedAt.
        let later = [at("clickhouse", "b", "2026-12-15T00:07:00.0Z")];
        assert_eq!(memory_errors(&start, &later, &ours), vec!["clickhouse"]);
        let other = [made("collect", first, false, "2026-12-15T00:05:00.0Z")];
        assert_eq!(memory_errors(&start, &again, &other), vec!["clickhouse"]);
        let mut exited = again.clone();
        exited[0].status = "exited".into();
        assert_eq!(memory_errors(&start, &exited, &ours), vec!["clickhouse"]);
        // A new container under the same StartedAt is no start of the row.
        let replaced = [at("clickhouse", "b2", "2026-12-15T00:05:00.0Z")];
        assert_eq!(memory_errors(&start, &replaced, &ours), vec!["clickhouse"]);
        // The OOM killer ended it around the stop: the stopped container says so, and the made start hides nothing.
        let killed = [made("clickhouse", first, true, "2026-12-15T00:05:00.0Z")];
        assert_eq!(memory_errors(&start, &again, &killed), vec!["clickhouse"]);
        // Exited before the stop (a panic or an abort, no OOM kill): not running when the row stopped it.
        let mut crashed = ours.clone();
        crashed[0].before.status = "exited".into();
        assert_eq!(memory_errors(&start, &again, &crashed), vec!["clickhouse"]);
        // Started by something else before the row stopped it: the stopped container has another StartedAt.
        let moved = [made(
            "clickhouse",
            "2026-12-15T00:02:00.0Z",
            false,
            "2026-12-15T00:05:00.0Z",
        )];
        assert_eq!(memory_errors(&start, &again, &moved), vec!["clickhouse"]);
        // Two clean made starts chain; a second one that found a start of no row breaks the chain.
        let twice = [
            ours[0].clone(),
            made(
                "clickhouse",
                "2026-12-15T00:05:00.0Z",
                false,
                "2026-12-15T00:09:00.0Z",
            ),
        ];
        let last = [at("clickhouse", "b", "2026-12-15T00:09:00.0Z")];
        assert!(memory_errors(&start, &last, &twice).is_empty());
        let broken = [
            ours[0].clone(),
            made(
                "clickhouse",
                "2026-12-15T00:07:00.0Z",
                false,
                "2026-12-15T00:09:00.0Z",
            ),
        ];
        assert_eq!(memory_errors(&start, &last, &broken), vec!["clickhouse"]);
    }
}
