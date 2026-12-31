//! The dial guard (docs/spec/census.md#dial-guard, docs/spec/collect.md#dial-guard): the one function that opens a
//! socket to a relay. It resolves the host once, refuses the connection when any answer is in the address table of
//! `core::url::blocked` or is an engine endpoint, connects only to a checked address (both families by RFC 8305),
//! and upgrades to a WebSocket that must answer `101`: a redirect is never followed. It reports what the `open` rows
//! of both roles store (docs/spec/census.md#check-result): the time of each phase, the TCP outcome of each family,
//! and the kept headers of an answer other than `101`. `reach` is the part that the NIP-11 GET of `fetch` shares: the
//! guarded connection up to TLS. A Tor relay is reached through the proxy of the guard (`crate::socks`), with no
//! lookup.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::refusal::Pause;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{self, Block, Network, RelayUrl};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::LookupIpStrategy;
use hickory_resolver::net::NetError;
use rustls::pki_types::ServerName;
use rustls::{CertificateError, ClientConfig, RootCertStore};
use socket2::{Domain, Protocol, Type};
use tokio::net::{TcpSocket, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderMap, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite};

use crate::addr::{Kind, RequestSlot, SocketSlot, Table};
use crate::limit::{self, Limit};
use crate::records::{self, Records};
use crate::socks;
use crate::stream::Stream;

/// The open timeout on clearnet: lookup, TCP, TLS and the upgrade together.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// The open timeout of a Tor relay: the connection to the proxy, its `CONNECT`, TLS and the upgrade together.
pub const TOR_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// RFC 8305, Connection Attempt Delay: the first IPv4 attempt starts this long after the first IPv6 attempt.
pub const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
/// `SO_RCVBUF` of a relay socket (docs/spec/flow.md#path, step 1).
pub const RECEIVE_BUFFER: usize = 128 * 1024;
/// The most bytes the WebSocket layer holds unsent (docs/spec/flow.md#path, step 2). A relay that pings and reads
/// nothing gets one pong held and the rest dropped, and a send over it fails, which ends the socket.
const SEND_BUFFER: usize = 1 << 20;
/// The bytes that tungstenite takes from the layer below at once, a buffer that each socket holds and that the library
/// fills with zeros before each read (its default is 128 KiB). `limit` hands over at most `CHUNK`.
const READ_BUFFER: usize = 16 * 1024;
const _: () = assert!(READ_BUFFER >= limit::CHUNK);

/// What an installation may dial, whom a `wss` dial trusts, and how the installation names itself. `Guard::default()`
/// is the guard of the binary; `Guard::strict()` is the address table alone in every build. Both trust the
/// `webpki-roots` roots in every build and send `USER_AGENT`.
#[derive(Clone, Debug)]
pub struct Guard {
    /// Loopback and the Compose test network may be dialled: only `Guard::default()` of a `test-dial` build.
    test_network: bool,
    /// Step 8: the resolved addresses of the engine endpoints, refused on every port and in every build.
    engines: Vec<IpAddr>,
    /// The TLS client of a `wss` dial (step 7). An error of the TLS library fails each `wss` dial with `tls`.
    tls: Result<Arc<ClientConfig>, DialError>,
    /// The roots of `tls`, for the `ssl` check, which reads a certificate that does not verify too (`crate::ssl`).
    pub(crate) roots: Arc<RootCertStore>,
    /// The `User-Agent` of every upgrade and every HTTP request (docs/spec/collect.md#user-agent).
    agent: HeaderValue,
    /// The way to Tor relays; `None`: they are not dialled.
    tor: Option<socks::Route>,
    /// The archive relay of this installation, which it never reads (docs/spec/config.md#serve, `url`).
    own: Option<RelayUrl>,
    /// What every connection of this guard and of its clones read (`crate::stream::Stream`).
    received: Arc<AtomicU64>,
}

impl Default for Guard {
    /// A `test-dial` build allows loopback and the Compose test network too; nothing else differs
    /// (docs/spec/code.md#replay).
    fn default() -> Self {
        Self {
            test_network: cfg!(feature = "test-dial"),
            ..Self::strict()
        }
    }
}

impl Guard {
    /// The address table with no allow list, also in a `test-dial` build: the guard of the vector tests.
    pub fn strict() -> Self {
        static ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
            Arc::new(RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
        });
        static WEBPKI: LazyLock<Result<Arc<ClientConfig>, DialError>> =
            LazyLock::new(|| tls_config(Arc::clone(&ROOTS)));
        Self {
            test_network: false,
            engines: Vec::new(),
            tls: WEBPKI.clone(),
            roots: Arc::clone(&ROOTS),
            own: None,
            agent: HeaderValue::from_static(crate::USER_AGENT),
            tor: None,
            received: Arc::default(),
        }
    }

    /// Also dials Tor relays, through `proxy`: the guard of an installation whose `networks` hold `tor`.
    pub fn with_tor(mut self, proxy: socks::Proxy) -> Self {
        self.tor = Some(socks::Route::new(proxy));
        self
    }

    /// Whether this guard dials the relays of `network`; a dial of another gives `DialError::NotApplicable`.
    pub fn dials(&self, network: Network) -> bool {
        match network {
            Network::Clearnet => true,
            Network::Tor => self.tor.is_some(),
            Network::I2p | Network::Loki => false,
        }
    }

    /// The way to `url` through a proxy; `None`: a dial of it needs none.
    pub(crate) fn route(&self, url: &RelayUrl) -> Option<&socks::Route> {
        self.tor.as_ref().filter(|_| url.network() == Network::Tor)
    }

    /// Names the operator contact of `[identity] contact` in the `User-Agent` of every upgrade and every HTTP request
    /// (`crate::user_agent`).
    // Not a parser: the contact is the operator's own setting (`crate::user_agent`).
    pub fn with_contact(mut self, contact: &str) -> Result<Self, crate::BadContact> {
        self.agent = crate::user_agent(Some(contact))?;
        Ok(self)
    }

    /// The `User-Agent` that this guard's connections send.
    pub(crate) fn agent(&self) -> &HeaderValue {
        &self.agent
    }

    /// Trusts `roots` instead of the `webpki-roots` roots: the guard of a test that dials the TLS front of the
    /// tests. Not in a release build, so no role can give its guard other roots (docs/spec/census.md#dial-guard).
    #[cfg(any(test, feature = "test-dial"))]
    pub fn with_roots(mut self, roots: RootCertStore) -> Self {
        self.roots = Arc::new(roots);
        self.tls = tls_config(Arc::clone(&self.roots));
        self
    }

    /// Also refuses the resolved addresses of the ClickHouse and PostgreSQL endpoints (step 8), so a relay URL never
    /// reaches an engine port, also when the engines run on public addresses. The rule is the whole address: an
    /// engine serves more ports than the configured one (ClickHouse: native, MySQL, PostgreSQL wire, TLS).
    pub fn with_engines(mut self, engines: impl IntoIterator<Item = IpAddr>) -> Self {
        self.engines.extend(engines.into_iter().map(url::reached));
        self
    }

    /// Also refuses `own`, the archive relay of this installation: a sighting there would say that a relay holds what
    /// this one stores.
    #[must_use]
    pub fn with_own(self, own: Option<RelayUrl>) -> Self {
        Guard { own, ..self }
    }

    /// Adds to `received` each byte that its connections read, the TLS handshake with it.
    #[must_use]
    pub fn counts(self, received: Arc<AtomicU64>) -> Self {
        Guard { received, ..self }
    }

    fn counted(&self, tcp: TcpStream) -> Stream {
        Stream {
            tcp,
            received: Arc::clone(&self.received),
        }
    }

    /// Whether `url` is the archive relay of this installation.
    pub fn is_own(&self, url: &RelayUrl) -> bool {
        self.own.as_ref() == Some(url)
    }

    /// Whether a connection may go to `addr`.
    pub fn check(&self, addr: SocketAddr) -> Result<(), DialError> {
        let target = url::reached(addr.ip());
        if self.engines.contains(&target) {
            return Err(DialError::Blocked {
                addr,
                why: Why::Engine,
            });
        }
        match self.block(target) {
            Some(block) => Err(DialError::Blocked {
                addr,
                why: Why::Table(block),
            }),
            None => Ok(()),
        }
    }

    /// The block of the address table that holds `ip`; `None` for a public address.
    fn block(&self, ip: IpAddr) -> Option<Block> {
        let target = url::reached(ip);
        if self.test_network && test_network(target) {
            return None;
        }
        url::blocked(target)
    }

    /// Whether `ip` is a public address: the place of a private or a shared one is not known
    /// (docs/spec/nip66.md#announcement, the vantage).
    pub fn public(&self, ip: IpAddr) -> bool {
        self.block(ip).is_none()
    }

    /// Steps 1 to 3: one lookup of the host (an IP literal in the URL is the answer), then every answer checked.
    /// The addresses returned are the only ones the connection may use. An overlay name has none: no lookup.
    pub async fn resolve(
        &self,
        url: &RelayUrl,
        resolver: &impl Resolve,
    ) -> Result<Vec<SocketAddr>, DialError> {
        if url.network() != Network::Clearnet || self.is_own(url) {
            return Err(DialError::NotApplicable);
        }
        let ips = match url.ip() {
            Some(ip) => vec![ip],
            None => resolver.lookup(url.host()).await.map_err(DialError::Dns)?,
        };
        if ips.is_empty() {
            return Err(DialError::Dns(Dns::NoAnswer));
        }
        let addrs: Vec<SocketAddr> = ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, url.port()))
            .collect();
        // Every answer, not only the one dialled: a name with one public and one private answer is a rebinding attempt.
        addrs.iter().try_for_each(|a| self.check(*a))?;
        Ok(addrs)
    }
}

/// The allow list of a `test-dial` build: loopback, and the Compose test network, which compose.yaml leaves to
/// Docker's default pool for bridge networks, 172.16.0.0/12.
fn test_network(ip: IpAddr) -> bool {
    ip.is_loopback()
        || matches!(ip, IpAddr::V4(a) if a.octets()[0] == 172 && a.octets()[1] & 0xf0 == 16)
}

/// One lookup of the A and AAAA records of a host name: the final answers, after any CNAME chain.
pub trait Resolve {
    fn lookup(&self, host: &str) -> impl Future<Output = Result<Vec<IpAddr>, Dns>> + Send;

    /// The records of a host name for the `dns` check, with the PTR of an address that `guard` dials. A resolver that
    /// knows only addresses gives those of `lookup`, and no CNAME, NS or PTR record.
    fn records(&self, _guard: &Guard, host: &str) -> impl Future<Output = Records> + Send
    where
        Self: Sync,
    {
        async move { Records::of_addresses(self.lookup(host).await) }
    }
}

/// The resolver of the binary: `hickory-resolver` with the host's `/etc/resolv.conf` and `/etc/hosts`.
pub struct HostResolver(pub(crate) TokioResolver);

impl HostResolver {
    pub fn from_host() -> io::Result<Self> {
        let mut builder = TokioResolver::builder_tokio().map_err(io::Error::other)?;
        // A and AAAA together: the race needs both families (step 5).
        builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
        builder.build().map(Self).map_err(io::Error::other)
    }

    /// Asks the DNS server at `server` alone: the resolver of a test, whose server is its own. Not in a release build.
    #[cfg(any(test, feature = "test-dial"))]
    pub fn at(server: SocketAddr) -> io::Result<Self> {
        use hickory_resolver::config::{NameServerConfig, ResolverConfig};
        use hickory_resolver::net::runtime::TokioRuntimeProvider;
        let mut name_server = NameServerConfig::udp(server.ip());
        for connection in &mut name_server.connections {
            connection.port = server.port();
        }
        let config = ResolverConfig::from_name_servers(vec![name_server]);
        TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .build()
            .map(Self)
            .map_err(io::Error::other)
    }
}

impl Resolve for HostResolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        // The trailing dot makes the name absolute: no search domain adds a query to the one lookup.
        match self.0.lookup_ip(format!("{host}.")).await {
            Ok(answers) => Ok(answers.iter().collect()),
            Err(e) if e.is_nx_domain() => Err(Dns::NoName),
            Err(e) if e.is_no_records_found() => Err(Dns::NoAnswer),
            Err(NetError::Dns(_)) => Err(Dns::Error),
            Err(_) => Err(Dns::Failed),
        }
    }

    async fn records(&self, guard: &Guard, host: &str) -> Records {
        records::ask(&self.0, guard, host).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dns {
    /// NXDOMAIN.
    NoName,
    /// The name exists and has no A or AAAA record.
    NoAnswer,
    /// The resolver answered with an error (`SERVFAIL`, `REFUSED`): it can be the servers of the name.
    Error,
    /// The resolver gave no answer: a local fault, no evidence on the name.
    Failed,
}

/// Why the guard refused an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Table(Block),
    Engine,
}

/// Why a dial failed. `Display` gives the reason of docs/spec/collect.md#dial-guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialError {
    /// An overlay name (`.onion`, `.i2p`, `.loki`) of a network that the guard does not dial, or that has no address; or
    /// the archive relay of this installation.
    NotApplicable,
    /// The proxy of the network took no connection, or gave no SOCKS5 answer about the relay: a local fault, never
    /// relay evidence.
    ProxyUnreachable,
    Dns(Dns),
    /// An answer is in the address table or is an engine endpoint: no connection was made.
    Blocked {
        addr: SocketAddr,
        why: Why,
    },
    /// TCP connection refused: nothing listens.
    PortClosed,
    Unreachable,
    /// Every family tried had no route on this host (`ENETUNREACH`): a local fault, never relay evidence.
    Monitor,
    Timeout,
    /// A certificate or handshake error; the cause is ours, never text of the relay.
    Tls(&'static str),
    /// The upgrade answered this status instead of `101`; a `3xx` is never followed.
    Http(u16),
    /// The relay closed the socket during the TLS handshake or the upgrade.
    Closed,
    /// The upgrade answer broke the WebSocket handshake.
    Protocol,
    /// No live socket: every address of the race holds its cap of live sockets (docs/spec/collect.md#limits). The
    /// relay's socket state is `revisit`; no connection was made and it is no failure.
    Revisit,
    /// The refusal pause of the host runs: a socket that is not live does not wait for its end (`Table::admit`). No
    /// connection was made and it is no failure (docs/spec/collect.md#backoff).
    Paused(Pause),
}

impl fmt::Display for DialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialError::NotApplicable => f.write_str("not-applicable"),
            // Tor is the one network that has a proxy.
            DialError::ProxyUnreachable => f.write_str("tor: proxy not reachable"),
            DialError::Dns(Dns::NoName) => f.write_str("no-name: NXDOMAIN"),
            DialError::Dns(Dns::NoAnswer) => f.write_str("no-name: no address"),
            DialError::Dns(Dns::Error) => f.write_str("dns: an error"),
            DialError::Dns(Dns::Failed) => f.write_str("dns: no answer"),
            DialError::Blocked { .. } => f.write_str("blocked-address"),
            DialError::PortClosed => f.write_str("port-closed"),
            DialError::Unreachable => f.write_str("unreachable"),
            DialError::Monitor => f.write_str("monitor"),
            DialError::Timeout => f.write_str("timeout"),
            DialError::Tls(cause) => write!(f, "tls: {cause}"),
            DialError::Http(status) => write!(f, "http {status}"),
            DialError::Closed => f.write_str("socket closed"),
            DialError::Protocol => f.write_str("protocol"),
            DialError::Revisit => f.write_str("revisit"),
            DialError::Paused(_) => f.write_str("paused"),
        }
    }
}

impl core::error::Error for DialError {}

impl DialError {
    /// The reason of an `open` row (docs/spec/census.md#check-result) for this failure; `DialError::Http` gives its
    /// status in `http_status`. A socket that the relay closed during TLS or the upgrade broke the handshake:
    /// `protocol`. `revisit` and `paused` are no relay evidence: no connection was made; a dial of the census or the
    /// CLI (`Kind::Other`) never gets `revisit`, and a live dial never gets `paused`.
    pub fn reason(&self) -> CheckReason {
        match self {
            DialError::NotApplicable => CheckReason::NotApplicable,
            DialError::Dns(Dns::NoName | Dns::NoAnswer) => CheckReason::NoName,
            DialError::Dns(Dns::Error | Dns::Failed) => CheckReason::Dns,
            DialError::Blocked { .. } => CheckReason::BlockedAddress,
            DialError::PortClosed => CheckReason::PortClosed,
            DialError::Unreachable => CheckReason::Unreachable,
            DialError::Monitor
            | DialError::ProxyUnreachable
            | DialError::Revisit
            | DialError::Paused(_) => CheckReason::Monitor,
            DialError::Timeout => CheckReason::Timeout,
            DialError::Tls(_) => CheckReason::Tls,
            DialError::Http(_) => CheckReason::Http,
            DialError::Closed | DialError::Protocol => CheckReason::Protocol,
        }
    }
}

/// The WebSocket of a relay socket.
pub type Ws = WebSocketStream<Limit<MaybeTlsStream<Stream>>>;

/// An upgraded relay socket and the checked address it connected to.
#[derive(Debug)]
pub struct Socket {
    pub ws: Ws,
    /// `None` behind a proxy: the address of the relay is not known.
    pub peer: Option<SocketAddr>,
    /// The socket's place on `peer` in the per-address table: it returns when the socket drops, or at `leave`.
    slot: Option<SocketSlot>,
    /// The place of the question that waits for its answer on this socket.
    asked: Option<RequestSlot>,
}

impl Socket {
    /// A question goes out with `slot`.
    pub(crate) fn asks(&mut self, slot: RequestSlot) {
        self.asked = Some(slot);
    }

    /// The answer is over: its server can get another question.
    pub(crate) fn answered(&mut self) {
        self.asked = None;
    }

    /// The relay closed the socket: its place returns before its owner drops it, for the dial of the next one.
    pub(crate) fn leave(&mut self) {
        (self.slot, self.asked) = (None, None);
    }
}

/// An address family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn of(addr: SocketAddr) -> Self {
        if addr.is_ipv6() {
            Family::V6
        } else {
            Family::V4
        }
    }
}

/// The TCP outcome of one family: `tcp_v4` and `tcp_v6` of docs/spec/census.md#check-result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tcp {
    Ok,
    /// The other family connected first.
    NotTried,
    Timeout,
    PortClosed,
    Unreachable,
    /// No route for the family on this host (`ENETUNREACH`): a local fault (docs/spec/census.md#canary).
    Monitor,
}

impl Tcp {
    /// The outcome of a failed connect.
    pub fn of(e: &io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::ConnectionRefused => Tcp::PortClosed,
            io::ErrorKind::TimedOut => Tcp::Timeout,
            io::ErrorKind::NetworkUnreachable => Tcp::Monitor,
            _ => Tcp::Unreachable,
        }
    }
}

/// The TCP outcome of each family; `None` when the host has no address of that family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcomes {
    pub v4: Option<Tcp>,
    pub v6: Option<Tcp>,
}

impl Outcomes {
    fn won(peer: IpAddr) -> Outcomes {
        match peer {
            IpAddr::V4(_) => Outcomes {
                v4: Some(Tcp::Ok),
                v6: None,
            },
            IpAddr::V6(_) => Outcomes {
                v4: None,
                v6: Some(Tcp::Ok),
            },
        }
    }

    /// The reason of a dial whose every family failed: the strongest relay evidence of the two, so a family with no
    /// route on this host never hides a relay fault of the other. `monitor` only when no family gave evidence.
    pub fn reason(self) -> DialError {
        let failed = [self.v6, self.v4];
        [
            (Tcp::PortClosed, DialError::PortClosed),
            (Tcp::Unreachable, DialError::Unreachable),
            (Tcp::Timeout, DialError::Timeout),
            (Tcp::Monitor, DialError::Monitor),
        ]
        .into_iter()
        .find(|(tcp, _)| failed.contains(&Some(*tcp)))
        .map_or(DialError::Unreachable, |(_, reason)| reason)
    }
}

/// The outcome of each family, final once the attempt that lost has ended: it runs on to the open timeout at most
/// (docs/spec/census.md#health-evidence). The census awaits it; collect keeps only `Dialed::family`.
#[derive(Debug, Default)]
pub struct Families {
    /// The outcomes when the dial returned; an attempt still running counts as `timeout`, which it becomes when it
    /// never ends.
    now: Outcomes,
    /// The losing attempt that still runs, and the race that records its end.
    rest: Option<JoinHandle<Outcomes>>,
}

impl Families {
    pub async fn settled(self) -> Outcomes {
        match self.rest {
            Some(task) => task.await.unwrap_or(self.now),
            None => self.now,
        }
    }

    /// The losers of a won race run on in a task of their own until they end or `deadline`; a loser that connects is
    /// closed there, before any TLS byte.
    fn after(
        mut race: Race,
        mut attempts: JoinSet<Attempt>,
        start: Instant,
        deadline: Instant,
    ) -> Self {
        let now = race.outcomes();
        if !race.running() {
            return Families { now, rest: None };
        }
        let rest = tokio::spawn(async move {
            while race.running() {
                let event = tokio::select! {
                    Some(joined) = attempts.join_next() => match joined {
                        Ok((id, _, _, Ok(_late))) => Event::Connected(id),
                        Ok((id, _, _, Err(e))) => Event::Failed(id, Tcp::of(&e)),
                        Err(_) => Event::Deadline,
                    },
                    () = tokio::time::sleep_until(deadline) => Event::Deadline,
                };
                race.on(start.elapsed(), event);
            }
            race.outcomes()
        });
        Families {
            now,
            rest: Some(rest),
        }
    }
}

/// The time of each phase of the open, in whole milliseconds; a phase not reached or not used is `None`, never 0
/// (docs/spec/census.md#check-result). `ms` runs from the start of the TCP attempt that won to the end of the
/// last phase reached, and equals `tcp_ms + tls_ms + upgrade_ms`: each phase is the difference of two times rounded
/// once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Phases {
    pub dns_ms: Option<u32>,
    pub tcp_ms: Option<u32>,
    pub tls_ms: Option<u32>,
    pub upgrade_ms: Option<u32>,
    pub ms: Option<u32>,
}

impl Phases {
    /// After TCP: from the start of the attempt that won, through `connected`, to the end of the TLS handshake (`wss`
    /// only) and to the end of the upgrade (when it was reached).
    fn after_tcp(
        dns_ms: Option<u32>,
        started: Instant,
        connected: Instant,
        tls_end: Option<Instant>,
        end: Option<Instant>,
    ) -> Self {
        let since = |at: Instant| millis(at - started);
        let tcp = since(connected);
        let tls = tls_end.map(since);
        let total = end.map(since);
        let before_upgrade = tls.unwrap_or(tcp);
        Phases {
            dns_ms,
            tcp_ms: Some(tcp),
            tls_ms: tls.map(|t| t - tcp),
            upgrade_ms: total.map(|t| t - before_upgrade),
            ms: Some(total.unwrap_or(before_upgrade)),
        }
    }

    /// TCP failed: from its start to its end.
    fn lost(started: Instant, ended: Instant) -> Self {
        let tcp_ms = Some(millis(ended - started));
        Phases {
            tcp_ms,
            ms: tcp_ms,
            ..Phases::default()
        }
    }
}

pub(crate) fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// The headers of an answer other than `101` that the `open` rows keep, each cut to `KEPT_CHARS` characters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub retry_after: Option<String>,
    pub server: Option<String>,
    pub cf_mitigated: Option<String>,
    pub via: Option<String>,
}

/// docs/spec/census.md#check-result: "each at most 64 characters".
pub const KEPT_CHARS: usize = 64;

impl Kept {
    fn of(headers: &HeaderMap) -> Self {
        Kept {
            retry_after: kept(headers, "retry-after"),
            server: kept(headers, "server"),
            cf_mitigated: kept(headers, "cf-mitigated"),
            via: kept(headers, "via"),
        }
    }
}

/// The value of the header `name`, cut to `KEPT_CHARS` characters. It is relay text: bytes that are not UTF-8 become
/// U+FFFD, and it is only stored, never logged.
fn kept(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| {
        String::from_utf8_lossy(v.as_bytes())
            .chars()
            .take(KEPT_CHARS)
            .collect()
    })
}

/// An open relay socket and what its `open` row stores.
#[derive(Debug)]
pub struct Dialed {
    pub socket: Socket,
    /// The family of `socket.peer`.
    pub family: Option<Family>,
    pub phases: Phases,
    pub families: Families,
    /// The `Server` header of the `101`, cut to `KEPT_CHARS` characters: the `http` check (docs/spec/census.md#checks).
    pub server: Option<String>,
    /// The address of this host that the connection leaves from; `None` through a proxy. For the vantage alone: no row
    /// holds it (docs/spec/nip66.md#announcement).
    pub local: Option<IpAddr>,
    /// The wall clock of the table, in Unix milliseconds, when `Table::admit` counted the connection: the dial waits
    /// there for a new connection and for the pause of its host, so the row has the time at which the budget counted.
    pub at_ms: i64,
}

/// A dial that failed, and what its `open` row stores. Boxed: it is three times the size of a socket handle.
#[derive(Debug)]
pub struct Failed {
    /// The reason of the row; `DialError::Http` holds `http_status`.
    pub reason: DialError,
    /// Empty but for an HTTP answer other than `101`.
    pub kept: Kept,
    pub phases: Phases,
    /// Empty when the dial failed before TCP.
    pub families: Families,
    /// The checked address of the TCP connection that the dial made before it failed (TLS, an answer other than
    /// `101`, a protocol error): the address and family of the row. `None` when no TCP connection was made, and
    /// behind a proxy.
    pub peer: Option<SocketAddr>,
    /// As `Dialed::at_ms`; `None` when the dial failed before the table counted it (the lookup, a blocked address,
    /// the pause of the host, no live place).
    pub at_ms: Option<i64>,
}

impl Failed {
    pub(crate) fn new(reason: DialError, phases: Phases) -> Box<Self> {
        Box::new(Failed {
            reason,
            kept: Kept::default(),
            phases,
            families: Families::default(),
            peer: None,
            at_ms: None,
        })
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reason.fmt(f)
    }
}

impl core::error::Error for Failed {}

/// Opens the WebSocket of `url`: the only way to a relay socket. The binary passes `Guard::default()` with the
/// engine endpoints, a `HostResolver` and the one `Table` of the process.
///
/// `reach` gives the connection: the lookup, the room in the budget (not part of the open timeout), TCP to a checked
/// address (or the `CONNECT` of the proxy) and, for `wss`, TLS. The upgrade runs on it, timed apart.
/// `message_max`: the largest WebSocket message and frame of the socket (docs/spec/flow.md#path, step 2).
pub async fn dial(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
    kind: Kind,
    message_max: usize,
) -> Result<Dialed, Box<Failed>> {
    let timeout = match url.network() {
        Network::Tor => TOR_OPEN_TIMEOUT,
        _ => OPEN_TIMEOUT,
    };
    let Reached {
        stream,
        tls_end,
        wire:
            Wire {
                peer,
                started,
                connected,
                families,
                mut places,
                dns_ms,
                deadline,
                at_ms,
                local,
            },
    } = reach(url, guard, resolver, table, kind, timeout).await?;
    let reserve = (kind == Kind::Live).then_some(limit::RESERVE);
    let upgraded = tokio::time::timeout_at(
        deadline,
        upgrade(url, guard.agent(), stream, message_max, reserve),
    )
    .await
    .unwrap_or_else(|_| Err(Failed::new(DialError::Timeout, Phases::default())));
    let phases = Phases::after_tcp(dns_ms, started, connected, tls_end, Some(Instant::now()));
    // `connect` returns one of the places' addresses; the loser's place returns when `places` drops.
    let at = places.iter().position(|(addr, _)| *addr == peer);
    let ((ws, server), at) = match (upgraded, at) {
        (Ok(upgraded), Some(at)) => (upgraded, at),
        (Ok(_), None) => {
            let mut failed = Failed::new(DialError::Unreachable, phases);
            failed.at_ms = Some(at_ms);
            return Err(failed);
        }
        (Err(mut failed), _) => {
            failed.phases = phases;
            failed.families = families;
            failed.peer = peer;
            failed.at_ms = Some(at_ms);
            return Err(failed);
        }
    };
    let (_, mut slot) = places.swap_remove(at);
    slot.opened(url);
    Ok(Dialed {
        socket: Socket {
            ws,
            peer,
            slot: Some(slot),
            asked: None,
        },
        family: peer.map(Family::of),
        phases,
        families,
        server,
        local,
        at_ms,
    })
}

/// A connection that the guard let through: TCP to a checked address and, for `wss`, TLS done. The upgrade of `dial`
/// or the GET of `fetch` goes over it.
pub(crate) struct Reached {
    pub(crate) stream: MaybeTlsStream<Stream>,
    tls_end: Option<Instant>,
    pub(crate) wire: Wire,
}

/// What a connection of `reach` had before TLS.
pub(crate) struct Wire {
    /// The checked address of the attempt that won, when it started and when it connected; through a proxy, no
    /// address, and the start of the connection to the proxy and its answer to `CONNECT`.
    pub(crate) peer: Option<SocketAddr>,
    started: Instant,
    pub(crate) connected: Instant,
    families: Families,
    /// The socket places of the race: the winner's holds the connection's place on its address until it drops.
    /// Through a proxy, one place with no address.
    pub(crate) places: Vec<(Option<SocketAddr>, SocketSlot)>,
    dns_ms: Option<u32>,
    /// The end of `timeout` after the lookup, the waits for room not counted.
    pub(crate) deadline: Instant,
    /// The wall clock of the table when `Table::admit` counted the connection (`Dialed::at_ms`).
    at_ms: i64,
    /// The source address of the connection (`Dialed::local`).
    local: Option<IpAddr>,
}

/// Steps 1 to 7 of docs/spec/collect.md#dial-guard for one connection, within `timeout`: TCP by `direct`, or through
/// the proxy of the network by `proxied`; then TLS (`wss`, with the roots of the guard).
pub(crate) async fn reach(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
    kind: Kind,
    timeout: Duration,
) -> Result<Reached, Box<Failed>> {
    let (tcp, wire) = match (url.network(), &guard.tor) {
        (Network::Clearnet, _) => direct(url, guard, resolver, table, kind, timeout).await?,
        (Network::Tor, Some(route)) if !guard.is_own(url) => {
            let (tcp, wire) = proxied(url, route, table, kind, timeout).await?;
            (guard.counted(tcp), wire)
        }
        _ => return Err(Failed::new(DialError::NotApplicable, Phases::default())),
    };
    if !url.tls() {
        return Ok(Reached {
            stream: MaybeTlsStream::Plain(tcp),
            tls_end: None,
            wire,
        });
    }
    let shaken = tokio::time::timeout_at(wire.deadline, tls(url, guard, tcp))
        .await
        .unwrap_or(Err(DialError::Timeout));
    let tls_end = Some(Instant::now());
    match shaken {
        Ok(stream) => Ok(Reached {
            stream: MaybeTlsStream::Rustls(stream),
            tls_end,
            wire,
        }),
        Err(reason) => {
            let phases =
                Phases::after_tcp(wire.dns_ms, wire.started, wire.connected, tls_end, None);
            let mut failed = Failed::new(reason, phases);
            failed.families = wire.families;
            failed.peer = wire.peer;
            failed.at_ms = Some(wire.at_ms);
            Err(failed)
        }
    }
}

/// The TCP connection of `reach` to a clearnet relay: one lookup of the host, every answer checked
/// (`Guard::resolve`); then `Table::admit` waits for the budgets of the relay and the host with nothing held, and
/// for the host's refusal pause on a live socket (any other ends there: `DialError::Paused`), then takes a socket
/// place on the addresses of the race and counts the connection in one step (no live place: `DialError::Revisit`);
/// then one open on each address. The waits for room are not part of `timeout`. It fails only when every family it
/// tried failed.
pub(crate) async fn direct(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
    kind: Kind,
    timeout: Duration,
) -> Result<(Stream, Wire), Box<Failed>> {
    let start = Instant::now();
    let resolved = tokio::time::timeout(timeout, guard.resolve(url, resolver))
        .await
        .unwrap_or(Err(DialError::Dns(Dns::Failed)));
    let lookup = start.elapsed();
    // An IP literal is its own answer.
    let dns = Phases {
        dns_ms: url.ip().is_none().then(|| millis(lookup)),
        ..Phases::default()
    };
    let addrs = resolved.map_err(|reason| Failed::new(reason, dns))?;
    let places = table
        .admit(url, &attempts(&addrs), kind)
        .await
        .map_err(|pause| Failed::new(DialError::Paused(pause), dns))?;
    if places.is_empty() {
        return Err(Failed::new(DialError::Revisit, dns));
    }
    // `admit` counted the connection in the step that returned, with no wait since. It goes back when `places` drops
    // before `reached`.
    let at_ms = table.unix_ms();
    // Both families open before the race, so no attempt waits inside the timeout. A second family that the race
    // does not reach still counted one open: the safe side of the limit.
    for (addr, _) in &places {
        table.open(url, addr.ip(), kind).await;
    }
    let checked: Vec<SocketAddr> = places.iter().map(|(addr, _)| *addr).collect();
    let deadline = Instant::now() + timeout.saturating_sub(lookup);
    match connect(&checked, deadline).await {
        Ok(won) => {
            table.raced(url, Outcomes::won(won.peer.ip()));
            places.iter().for_each(|(_, slot)| slot.reached());
            let local = won.stream.local_addr().ok().map(|a| url::reached(a.ip()));
            let wire = Wire {
                peer: Some(won.peer),
                started: won.started,
                connected: won.connected,
                families: won.families,
                places: places
                    .into_iter()
                    .map(|(addr, slot)| (Some(addr), slot))
                    .collect(),
                dns_ms: dns.dns_ms,
                deadline,
                at_ms,
                local,
            };
            Ok((guard.counted(won.stream), wire))
        }
        Err(lost) => {
            table.raced(url, lost.outcomes);
            let phases = Phases {
                dns_ms: dns.dns_ms,
                ..Phases::lost(lost.started, lost.ended)
            };
            let mut failed = Failed::new(lost.outcomes.reason(), phases);
            failed.families.now = lost.outcomes;
            failed.at_ms = Some(at_ms);
            Err(failed)
        }
    }
}

/// The TCP connection of `reach` to an overlay relay through `route`: no lookup of its name. The counts and the pause
/// of the host hold as in `direct` (`Table::admit_proxied`), and one open takes its turn in the pace of the process.
async fn proxied(
    url: &RelayUrl,
    route: &socks::Route,
    table: &Table,
    kind: Kind,
    timeout: Duration,
) -> Result<(TcpStream, Wire), Box<Failed>> {
    let slot = table
        .admit_proxied(url, kind)
        .await
        .map_err(|pause| Failed::new(DialError::Paused(pause), Phases::default()))?;
    let at_ms = table.unix_ms();
    table.open_proxied(url, kind).await;
    let started = Instant::now();
    let deadline = started + timeout;
    let asked = route.connect(url.host(), url.port(), deadline).await;
    let connected = Instant::now();
    match asked {
        Ok(tcp) => {
            slot.reached();
            Ok((
                tcp,
                Wire {
                    peer: None,
                    started,
                    connected,
                    families: Families::default(),
                    places: vec![(None, slot)],
                    dns_ms: None,
                    deadline,
                    at_ms,
                    local: None,
                },
            ))
        }
        Err(reason) => {
            let mut failed = Failed::new(reason, Phases::lost(started, connected));
            failed.at_ms = Some(at_ms);
            Err(failed)
        }
    }
}

/// The TCP attempt that won the race.
struct Won {
    stream: TcpStream,
    peer: SocketAddr,
    /// When the winning attempt started and when it connected.
    started: Instant,
    connected: Instant,
    families: Families,
}

/// A race that every attempt lost.
struct Lost {
    started: Instant,
    ended: Instant,
    outcomes: Outcomes,
}

/// One TCP attempt of the race: its id, its address, when it started, and its result.
type Attempt = (usize, SocketAddr, Instant, io::Result<TcpStream>);

/// Runs the `Race` on real sockets until `deadline`. Only checked addresses reach it; it never resolves.
async fn connect(addrs: &[SocketAddr], deadline: Instant) -> Result<Won, Lost> {
    let start = Instant::now();
    let mut race = Race::new(addrs);
    let mut attempts: JoinSet<Attempt> = JoinSet::new();
    let mut actions = race.on(Duration::ZERO, Event::Tick);
    loop {
        for action in actions {
            match action {
                Action::Connect(id, addr) => {
                    attempts.spawn(async move { (id, addr, Instant::now(), tcp(addr).await) });
                }
                Action::Fail => {
                    return Err(Lost {
                        started: start,
                        ended: Instant::now(),
                        outcomes: race.outcomes(),
                    });
                }
                // A loser runs on for its outcome; `Families::after` closes it when it connects late.
                Action::Use(_) | Action::Close(_) => {}
            }
        }
        let wake = race.wake().map(|at| start + at);
        actions = tokio::select! {
            Some(joined) = attempts.join_next() => match joined {
                Ok((id, peer, started, Ok(stream))) => {
                    let connected = Instant::now();
                    let actions = race.on(connected - start, Event::Connected(id));
                    if actions.contains(&Action::Use(id)) {
                        return Ok(Won {
                            stream,
                            peer,
                            started,
                            connected,
                            families: Families::after(race, attempts, start, deadline),
                        });
                    }
                    actions
                }
                Ok((id, _, _, Err(e))) => race.on(start.elapsed(), Event::Failed(id, Tcp::of(&e))),
                // An attempt is never aborted while the race runs, and a release build aborts on panic.
                Err(_) => race.on(start.elapsed(), Event::Deadline),
            },
            () = tokio::time::sleep_until(wake.unwrap_or(start)), if wake.is_some() => {
                race.on(start.elapsed(), Event::Tick)
            }
            () = tokio::time::sleep_until(deadline) => race.on(start.elapsed(), Event::Deadline),
        };
    }
}

pub(crate) async fn tcp(addr: SocketAddr) -> io::Result<TcpStream> {
    let socket =
        socket2::Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    // Before connect: the window scale that the SYN offers follows the receive buffer.
    socket.set_recv_buffer_size(RECEIVE_BUFFER)?;
    socket.set_nonblocking(true)?;
    let socket = TcpSocket::from_std_stream(socket.into());
    // A `REQ`, a `CLOSE` and a ping are small frames that must leave at once: with Nagle a frame waits for the ack
    // of the one before it, so the recovery `REQ` and the keepalive would leave late.
    socket.set_nodelay(true)?;
    socket.connect(addr).await
}

/// The TLS handshake of a `wss` dial with the client of the guard: SNI and the certificate check use the host of the
/// URL (step 4), or its address when the host is an IP literal.
async fn tls(url: &RelayUrl, guard: &Guard, tcp: Stream) -> Result<TlsStream<Stream>, DialError> {
    let config = guard.tls.clone()?;
    TlsConnector::from(config)
        .connect(server_name(url)?, tcp)
        .await
        .map_err(|e| io_reason(&e))
}

/// The name that SNI and the certificate check use: the address of an IP literal, whose host keeps the brackets of
/// IPv6, else the host name.
pub(crate) fn server_name(url: &RelayUrl) -> Result<ServerName<'static>, DialError> {
    match url.ip() {
        Some(ip) => Ok(ServerName::from(ip)),
        None => {
            ServerName::try_from(url.host().to_owned()).map_err(|_| DialError::Tls("server name"))
        }
    }
}

/// The upgrade, which must answer `101`, with the `Server` header of that; an answer other than `101` gives its kept headers. `dial` adds the phases
/// and the families to a failure. `Limit` reads the frames above TLS, a live socket with the socket reserve.
async fn upgrade(
    url: &RelayUrl,
    agent: &HeaderValue,
    stream: MaybeTlsStream<Stream>,
    message_max: usize,
    reserve: Option<u64>,
) -> Result<(Ws, Option<String>), Box<Failed>> {
    let fail = |reason| Failed::new(reason, Phases::default());
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| fail(DialError::Protocol))?;
    // Every upgrade names the installation, and nothing else does (docs/spec/security.md#outbound).
    request
        .headers_mut()
        .insert(tungstenite::http::header::USER_AGENT, agent.clone());
    let config = WebSocketConfig::default()
        .max_message_size(Some(message_max))
        .max_frame_size(Some(message_max))
        .read_buffer_size(READ_BUFFER)
        .max_write_buffer_size(SEND_BUFFER);
    // `client_async_with_config` takes the `Host` header from the URL and returns any status other than 101 as an
    // error: it follows no redirect.
    match limit::client(request, stream, message_max, reserve, config).await {
        Ok((ws, headers)) => Ok((ws, kept(&headers, "server"))),
        Err(tungstenite::Error::Http(answer)) => {
            let mut failed = fail(DialError::Http(answer.status().as_u16()));
            failed.kept = Kept::of(answer.headers());
            Err(failed)
        }
        Err(tungstenite::Error::Io(e)) => Err(fail(io_reason(&e))),
        Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
            Err(fail(DialError::Closed))
        }
        Err(_) => Err(fail(DialError::Protocol)),
    }
}

/// The reason of a read or write error of the TLS handshake or the upgrade: a TLS error of rustls, else the relay
/// closed the socket.
pub(crate) fn io_reason(e: &io::Error) -> DialError {
    match e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(tls) => DialError::Tls(tls_cause(tls)),
        None => DialError::Closed,
    }
}

/// The TLS client of `roots`, never the system store (docs/spec/collect.md#dial-guard, step 7).
fn tls_config(roots: Arc<RootCertStore>) -> Result<Arc<ClientConfig>, DialError> {
    Ok(Arc::new(
        ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| DialError::Tls(tls_cause(&e)))?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

/// ring, never aws-lc-rs (docs/spec/code.md#admission).
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    // rustls 0.23.48 deprecates it only because ring has no post-quantum key exchange.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
}

pub(crate) fn tls_cause(e: &rustls::Error) -> &'static str {
    match e {
        rustls::Error::InvalidCertificate(c) => match c {
            CertificateError::UnknownIssuer => "unknown issuer",
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                "certificate expired"
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                "certificate not yet valid"
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "certificate not valid for the name"
            }
            CertificateError::Revoked => "certificate revoked",
            _ => "invalid certificate",
        },
        rustls::Error::NoCertificatesPresented => "no certificate",
        rustls::Error::AlertReceived(_) => "alert from the relay",
        _ => "handshake",
    }
}

/// The addresses that a race tries, in start order: the first IPv6 answer, then the first IPv4 answer.
fn attempts(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let first = |v6: bool| addrs.iter().find(|a| a.is_ipv6() == v6).copied();
    first(true).into_iter().chain(first(false)).collect()
}

/// An input of the `Race`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The time of `Race::wake` came, or the race starts.
    Tick,
    Connected(usize),
    Failed(usize, Tcp),
    /// The open timeout: every attempt still running or waiting ends as `timeout`.
    Deadline,
}

/// What the caller of the `Race` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Open TCP attempt `id` to the address.
    Connect(usize, SocketAddr),
    /// Attempt `id` won: TLS and the upgrade go on its socket.
    Use(usize),
    /// Attempt `id` lost: it never gets a TLS handshake. One still running runs on for its outcome and is closed
    /// when it connects (a late loser), fails or meets the open timeout.
    Close(usize),
    /// Every attempt failed.
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Waiting,
    Running,
    Done(Tcp),
}

/// The two-family dial of RFC 8305 (docs/spec/collect.md#dial-guard, step 5), a pure state machine on the clock of
/// the caller (the time since the race started): the first IPv6 address first, the first IPv4 address
/// `ATTEMPT_DELAY` later, or at once when the IPv6 attempt fails; the first that connects wins. It records the TCP
/// outcome of each attempt (docs/spec/census.md#health-evidence).
#[derive(Clone, Debug)]
pub struct Race {
    /// The attempts in start order: the first IPv6 answer, then the first IPv4 answer.
    addrs: Vec<SocketAddr>,
    states: Vec<State>,
    started: usize,
    /// When the next attempt starts, unless one connects or fails first.
    next_at: Option<Duration>,
    won: bool,
}

impl Race {
    pub fn new(addrs: &[SocketAddr]) -> Self {
        let addrs = attempts(addrs);
        Self {
            states: vec![State::Waiting; addrs.len()],
            addrs,
            started: 0,
            next_at: Some(Duration::ZERO),
            won: false,
        }
    }

    /// When the caller sends the next `Event::Tick`; `None` while only a socket event can change the race.
    pub fn wake(&self) -> Option<Duration> {
        self.next_at
    }

    pub fn on(&mut self, now: Duration, event: Event) -> Vec<Action> {
        let mut out = Vec::new();
        match event {
            Event::Tick => {
                if self.next_at.is_some_and(|at| at <= now) {
                    self.start_next(now, &mut out);
                }
            }
            Event::Connected(id) => {
                if !self.end(id, Tcp::Ok) || self.won {
                    out.push(Action::Close(id));
                } else {
                    self.won = true;
                    self.next_at = None;
                    out.push(Action::Use(id));
                    out.extend(
                        (0..self.states.len())
                            .filter(|&loser| self.states[loser] == State::Running)
                            .map(Action::Close),
                    );
                }
            }
            Event::Failed(id, tcp) => {
                if self.end(id, tcp) && !self.won {
                    self.start_next(now, &mut out);
                }
            }
            Event::Deadline => {
                self.next_at = None;
                let won = self.won;
                for state in &mut self.states {
                    if *state == State::Running || (*state == State::Waiting && !won) {
                        *state = State::Done(Tcp::Timeout);
                    }
                }
                if !won {
                    out.push(Action::Fail);
                }
            }
        }
        out
    }

    /// The TCP outcome of each family now: an attempt that never started is `not-tried`, one still running
    /// `timeout`, which it becomes when it never ends.
    pub fn outcomes(&self) -> Outcomes {
        let mut out = Outcomes::default();
        for (addr, state) in self.addrs.iter().zip(&self.states) {
            let tcp = match *state {
                State::Waiting => Tcp::NotTried,
                State::Running => Tcp::Timeout,
                State::Done(tcp) => tcp,
            };
            match Family::of(*addr) {
                Family::V4 => out.v4 = Some(tcp),
                Family::V6 => out.v6 = Some(tcp),
            }
        }
        out
    }

    fn running(&self) -> bool {
        self.states.contains(&State::Running)
    }

    /// Ends attempt `id` with `tcp`; whether it was running.
    fn end(&mut self, id: usize, tcp: Tcp) -> bool {
        match self.states.get_mut(id) {
            Some(state) if *state == State::Running => {
                *state = State::Done(tcp);
                true
            }
            _ => false,
        }
    }

    /// Starts the next attempt, or ends the race when none is left and none runs.
    fn start_next(&mut self, now: Duration, out: &mut Vec<Action>) {
        match self.addrs.get(self.started) {
            Some(&addr) => {
                out.push(Action::Connect(self.started, addr));
                if let Some(state) = self.states.get_mut(self.started) {
                    *state = State::Running;
                }
                self.started += 1;
                self.next_at = (self.started < self.addrs.len()).then_some(now + ATTEMPT_DELAY);
            }
            None => {
                self.next_at = None;
                if !self.running() {
                    out.push(Action::Fail);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: an IP literal is checked as its address, a host name as itself. Source of truth: the address
    /// written in the URL; the host of an IPv6 literal keeps its brackets, which no DNS name has.
    #[test]
    fn tls_name_of_an_ip_literal() {
        let name = |s: &str| server_name(&url::canonical(s).unwrap());
        for (relay, ip) in [
            ("wss://[2a01:4f8::1]", "2a01:4f8::1"),
            ("wss://93.184.215.14:7777", "93.184.215.14"),
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(name(relay), Ok(ServerName::from(ip)), "{relay}");
        }
        assert_eq!(
            name("wss://relay.example.com"),
            Ok(ServerName::try_from("relay.example.com").unwrap())
        );
    }
}
