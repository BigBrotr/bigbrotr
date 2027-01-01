//! What the roles, and the commands that dial, take from their host: the signals that end them, the name lookups, and
//! the addresses of the engines that no relay may have.

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use bigbrotr_core::clock;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_net::dial::{Dns, Guard, HostResolver, Resolve};
use bigbrotr_net::records::Records;
use bigbrotr_net::socks::Proxy;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor;
use bigbrotr_store::pg::rows::role_status::Role;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::time::Instant;

use crate::cli::{Class, Failure};
use crate::config::Config;
use crate::login::User;

/// The SOCKS5 proxy of Tor relays (docs/spec/census.md#networks), and its value with none set: the `tor` service.
const TOR_PROXY: &str = "BIGBROTR_TOR_PROXY";
const TOR_SERVICE: &str = "socks5h://tor:9050";

/// The working folder of the `cli` service of `compose.yaml`, where the install folder is. A data folder of the host below this
/// path cannot be mounted at its own path; a host empties `/run` at each start, so no person has one there.
pub(crate) const INSTALL: &str = "/run/bigbrotr";
/// The file systems of the container itself.
const OF_THE_CONTAINER: [&str; 4] = ["/", "/tmp", "/dev", "/dev/shm"];

/// The command runs in the `cli` service, which sees the install folder alone: its working folder is `INSTALL`, that of
/// a static binary or a CI runner is not.
pub(crate) fn in_cli_service() -> bool {
    std::env::current_dir().is_ok_and(|here| here == Path::new(INSTALL))
}

/// Refuses a folder that would end with the container of the command: in the `cli` service, and on a file system of the
/// container. `typed`: the command as it was typed.
pub(crate) fn outlives(folder: &Path, typed: &str) -> Result<(), Failure> {
    let device = |path: &Path| fs::metadata(path).ok().map(|meta| meta.dev());
    let path = Path::new(INSTALL).join(folder);
    // The place where it is, or would be made.
    let on = path.ancestors().find_map(device);
    let own = |path: &&str| device(Path::new(path)) == on;
    if !in_cli_service() || !OF_THE_CONTAINER.iter().any(own) {
        return Ok(());
    }
    let shown = path.display();
    Err(Failure::new(
        Class::Usage,
        ProblemType::ExportRefused,
        format!("{shown} is not on a disk that this command sees"),
        "this command runs in a container that sees only the install folder".to_owned(),
        vec![
            "give a folder below the install folder".to_owned(),
            format!(
                "or open its disk: in compose.override.yaml\n  services: {{cli: {{volumes: [\"{shown}:{shown}\"]}}}}"
            ),
            format!("then: bigbrotr config env\n{typed}"),
        ],
    ))
}

/// The wait before an engine that does not answer, or whose host has no address, is asked again.
pub(crate) const ENGINES_RETRY: Duration = Duration::from_secs(2);

/// How the role ended after a signal: SIGTERM is the clean stop of Compose (exit 0), SIGINT a Ctrl-C (exit 130,
/// docs/spec/cli.md#exit-codes). Both stop the same way.
pub(crate) enum Stopped {
    Term,
    Interrupt,
}

impl Stopped {
    /// The signal, for the last line of a role.
    pub(crate) fn signal(&self) -> &'static str {
        match self {
            Stopped::Term => "SIGTERM",
            Stopped::Interrupt => "SIGINT",
        }
    }
}

/// The start of `role`, before it reads its file or any secret but the password of PostgreSQL: its time, and the row of
/// the last clean stop says `running` again (docs/spec/data.md#postgresql, `role_status`). A start that fails after this
/// leaves a row that grows old. With no PostgreSQL to write into, the start goes on: it ends with the words of that
/// failure.
pub(crate) fn starts(role: Role) -> SystemTime {
    let since = clock::now();
    // What the last run evaluated and loaded says nothing of this one.
    const PAST: [&str; 2] = [crate::status::EVALUATED, bigbrotr_store::applied::LOADED];
    let user = match role {
        Role::Census => User::Census,
        Role::Serve => User::Reader,
        Role::Maintain => User::Admin,
    };
    noted(async |c: Coordination| {
        let counts = engine_answers(user).await;
        c.start_role(role, since, &PAST, counts).await
    });
    since
}

/// The start of collect, before it reads its file: `starts` for its part of the `governor` row.
pub(crate) fn collect_starts() {
    let now_ms = clock::now_ms();
    noted(async |c: Coordination| {
        let counts = engine_answers(User::Collect).await;
        c.start_collect(now_ms, counts).await
    });
}

/// Whether ClickHouse answers `user`. While it does not, a role ends at its first connect, and starts again until the
/// engine is up: that is one fault of the engine, and no start of it is a restart that counts
/// (docs/spec/flow.md#restarts).
async fn engine_answers(user: User) -> bool {
    match crate::login::clickhouse(user, &crate::env) {
        Ok(Some(url)) => bigbrotr_store::clickhouse_answers(&url).await,
        _ => false,
    }
}

/// The clean stop of collect, after its last epoch: its operator stopped it, so `RoleDown` does not judge it
/// (docs/spec/flow.md#alerts).
pub(crate) fn collect_stopped() {
    noted(async |c: Coordination| c.stop_collect().await);
}

/// One write of a role about itself, on a connection of its own. One that fails stops nothing: the row grows old.
fn noted(write: impl AsyncFnOnce(Coordination) -> Result<(), Error>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    if let (Ok(Some(pg)), Ok(runtime)) = (crate::login::postgres(&crate::env), runtime) {
        let written =
            runtime.block_on(async { write(Coordination::connect_once(&pg).await?).await });
        if let Err(e) = written {
            tracing::debug!(error = %e.cause(), "the status row does not say this start or stop");
        }
    }
}

/// SIGTERM and SIGINT of a role, from the start of its runtime on.
pub(crate) struct Signals {
    term: Signal,
    interrupt: Signal,
}

impl Signals {
    pub(crate) fn new() -> std::io::Result<Signals> {
        Ok(Signals {
            term: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    pub(crate) async fn next(&mut self) -> Stopped {
        tokio::select! {
            _ = self.term.recv() => Stopped::Term,
            _ = self.interrupt.recv() => Stopped::Interrupt,
        }
    }
}

/// The proxy that Tor relays are dialled through: `None` when `networks` of `config` does not hold `"tor"`, which leaves
/// the variable unread. `Err`: its value is no proxy; it can hold a password, so it is never shown.
pub(crate) fn tor_proxy(config: &Config) -> Result<Option<Proxy>, Failure> {
    if !config.tor() {
        return Ok(None);
    }
    let value = std::env::var(TOR_PROXY).unwrap_or_else(|_| TOR_SERVICE.to_owned());
    Proxy::parse(&value).map(Some).map_err(|bad| {
        Failure::usage(
            format!("{TOR_PROXY} is not a proxy"),
            bad.to_string(),
            vec![format!("unset {TOR_PROXY}")],
        )
    })
}

/// A build of `net` with the feature `test-dial`: its guard dials loopback (docs/spec/code.md#replay).
pub(crate) fn test_build() -> bool {
    Guard::default()
        .check(SocketAddr::from((Ipv4Addr::LOCALHOST, 1)))
        .is_ok()
}

/// The tick of a role: `governor::TICK`, or the `BB_TEST_TICK` of a test build.
pub(crate) fn tick() -> Duration {
    tick_of(test_build(), std::env::var("BB_TEST_TICK").ok().as_deref())
}

/// `seconds` in a test build, so a process test does not wait 10 s for each tick; in every other build, and with no
/// whole number above 0, `governor::TICK`. A short tick is also a short wait after the free of the collect lock
/// (`gone_after_free`): a test that sets it ends a pause only once `pg_locks` shows that lock free.
fn tick_of(test_build: bool, seconds: Option<&str>) -> Duration {
    seconds
        .filter(|_| test_build)
        .and_then(|s| s.parse().ok())
        .filter(|s| *s > 0)
        .map_or(governor::TICK, Duration::from_secs)
}

/// The resolver of the host's. A test build (`test_build`) also answers the names of `BB_TEST_HOSTS`,
/// `name=ip,…` (a name given twice has both answers), for the relays and for the engine hosts: the process tests reach
/// their replay relays by names that the URL rules accept, while the URL rules refuse a loopback address in every
/// build.
pub(crate) struct Resolver {
    host: HostResolver,
    fixed: HashMap<String, Vec<IpAddr>>,
}

impl Resolver {
    pub(crate) fn new() -> std::io::Result<Resolver> {
        Ok(Resolver {
            host: HostResolver::from_host()?,
            fixed: fixed(test_build(), std::env::var("BB_TEST_HOSTS").ok().as_deref()),
        })
    }

    /// The resolver of a test build with `list` as its `BB_TEST_HOSTS`.
    #[cfg(test)]
    pub(crate) fn of_test(list: &str) -> std::io::Result<Resolver> {
        Ok(Resolver {
            host: HostResolver::from_host()?,
            fixed: fixed(true, Some(list)),
        })
    }

    /// The addresses of an engine host as its client reaches them: `tokio::net::lookup_host`, the lookup of
    /// tokio-postgres and, through `std`, of the HTTP client of ClickHouse. An IP literal is its own answer; any other
    /// text goes to the system resolver (`getaddrinfo`), never to `hickory`: a legacy number form (`2130706433`), a
    /// scope id (`fe80::1%eth0`) or a name of the search domains (a Compose service) has an address only by its rules.
    /// `None`: no address.
    async fn engine(&self, host: &str) -> Option<Vec<IpAddr>> {
        if let Some(ips) = self.fixed.get(host) {
            return Some(ips.clone());
        }
        let ips: Vec<IpAddr> = tokio::net::lookup_host((host, 0))
            .await
            .ok()?
            .map(|a| a.ip())
            .collect();
        (!ips.is_empty()).then_some(ips)
    }
}

/// The table of `BB_TEST_HOSTS`; empty but in a test build.
fn fixed(test_build: bool, list: Option<&str>) -> HashMap<String, Vec<IpAddr>> {
    let mut table: HashMap<String, Vec<IpAddr>> = HashMap::new();
    let pairs = list
        .filter(|_| test_build)
        .into_iter()
        .flat_map(|l| l.split(','))
        .filter_map(|pair| pair.split_once('='))
        .filter_map(|(name, ip)| Some((name, ip.parse::<IpAddr>().ok()?)));
    for (name, ip) in pairs {
        table.entry(name.to_owned()).or_default().push(ip);
    }
    table
}

impl Resolve for Resolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match self.fixed.get(host) {
            Some(ips) => Ok(ips.clone()),
            None => self.host.lookup(host).await,
        }
    }

    async fn records(&self, guard: &Guard, host: &str) -> Records {
        match self.fixed.get(host) {
            Some(ips) => Records::of_addresses(Ok(ips.clone())),
            None => self.host.records(guard, host).await,
        }
    }
}

/// Step 8 of the dial guard: every address of every engine host (docs/spec/collect.md#dial-guard). A host with no
/// address is tried again until `wait` has passed since the first lookup, then is the `Err`: the guard never runs
/// without an engine address that a client can reach.
pub(crate) async fn engine_addresses(
    hosts: &[String],
    resolver: &Resolver,
    wait: Duration,
) -> Result<Vec<IpAddr>, String> {
    let first = Instant::now();
    let mut addresses = Vec::new();
    for host in hosts {
        loop {
            match resolver.engine(host).await {
                Some(ips) => {
                    addresses.extend(ips);
                    break;
                }
                None if first.elapsed() >= wait => return Err(host.clone()),
                None => {
                    tracing::warn!(host, "an engine host has no address; it is looked up again");
                    tokio::time::sleep(ENGINES_RETRY).await;
                }
            }
        }
    }
    Ok(addresses)
}

/// The problem of an engine host with no address, for `who`, the command that dials no relay without it.
pub(crate) fn no_address(host: &str, who: &str) -> Failure {
    Failure::unavailable(
        ProblemType::StoreUnavailable,
        format!("the engine host {host} has no address"),
        format!("{who} dials no relay before it knows every address of the engines"),
        vec!["check the hosts of BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL".into()],
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    // Property: `BB_TEST_TICK` sets the tick only in a test build, and a text that is no whole number of seconds above
    // 0 sets none. Source of truth: docs/spec/flow.md#governor (every 10 s) and docs/spec/code.md#replay (the release
    // binary has no switch).
    #[test]
    fn test_tick_only_in_a_test_build() {
        let ten = Duration::from_secs(10);
        assert_eq!(tick_of(false, Some("2")), ten);
        assert_eq!(tick_of(true, Some("2")), Duration::from_secs(2));
        for text in [
            None,
            Some(""),
            Some("0"),
            Some("-2"),
            Some("0.5"),
            Some("2 s"),
        ] {
            assert_eq!(tick_of(true, text), ten, "{text:?}");
        }
    }

    // Property: an engine host has the addresses that its client reaches, also in the forms that only getaddrinfo
    // reads. Source of truth, by hand: inet_aton(3) (one number is the whole 32-bit address, 2130706433 = 0x7f000001;
    // `127.1` is 127.0.0.1), RFC 4007 11.2 (the zone of `fe80::1%lo` is no part of the address), and an IP literal is
    // its own answer. No lookup leaves the host: each form is read by the C library itself.
    #[tokio::test]
    async fn engine_host_as_its_client_reads_it() {
        let r = Resolver::of_test("").unwrap();
        for (host, want) in [
            ("2130706433", "127.0.0.1"),
            ("127.1", "127.0.0.1"),
            ("fe80::1%lo", "fe80::1"),
            ("::ffff:127.0.0.1", "::ffff:127.0.0.1"),
            ("93.184.215.14", "93.184.215.14"),
            ("2a01:4f8::1", "2a01:4f8::1"),
        ] {
            assert_eq!(
                r.engine(host).await,
                Some(vec![want.parse().unwrap()]),
                "{host}"
            );
        }
        // An interface that does not exist: no address, and no name lookup of the text.
        assert_eq!(r.engine("fe80::1%bb-no-such-if").await, None);
    }

    // Property: `BB_TEST_HOSTS` names hosts only in a test build, a name given twice has both answers, and a pair that
    // cannot be read is skipped. Source of truth: docs/spec/code.md#replay (the release binary has no switch); the
    // text of the variable.
    #[test]
    fn test_hosts_only_in_a_test_build() {
        let list = "engine.test=127.0.0.3,engine.test=::1,bad.test=1.2.3,nothing";
        assert!(fixed(false, Some(list)).is_empty());
        assert!(fixed(true, None).is_empty());
        let table = fixed(true, Some(list));
        assert_eq!(table.len(), 1);
        assert_eq!(
            table["engine.test"],
            ["127.0.0.3", "::1"].map(|ip| ip.parse::<IpAddr>().unwrap())
        );
    }
}
