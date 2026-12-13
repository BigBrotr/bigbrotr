//! The dial guard (docs/spec/census.md#dial-guard, docs/spec/collect.md#dial-guard): the one function that opens a
//! socket to a relay. It resolves the host once, refuses the connection when any answer is in the address table of
//! `core::url::blocked` or is an engine endpoint, connects only to a checked address (both families by RFC 8305),
//! and upgrades to a WebSocket that must answer `101`: a redirect is never followed.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::url::{self, Block, Network, RelayUrl};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::LookupIpStrategy;
use rustls::{CertificateError, ClientConfig, RootCertStore};
use socket2::{Domain, Protocol, Type};
use tokio::net::{TcpSocket, TcpStream};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, tungstenite};

use crate::addr::{Kind, SocketSlot, Table};

/// The open timeout on clearnet: lookup, TCP, TLS and the upgrade together.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// RFC 8305, Connection Attempt Delay: the first IPv4 attempt starts this long after the first IPv6 attempt.
pub const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
/// `SO_RCVBUF` of a relay socket (docs/spec/flow.md#path, step 1).
pub const RECEIVE_BUFFER: usize = 128 * 1024;
/// A WebSocket message may hold one event of `max_event_size` and its frame (docs/spec/flow.md#path, step 2).
pub const MESSAGE_SLACK: usize = 1024;

/// What an installation may dial. `Guard::default()` is the guard of the binary; `Guard::strict()` is the address
/// table alone in every build.
#[derive(Clone, Debug)]
pub struct Guard {
    /// Loopback and the Compose test network may be dialled: only `Guard::default()` of a `test-dial` build.
    test_network: bool,
    /// Step 8: the resolved addresses of the engine endpoints, refused on every port and in every build.
    engines: Vec<IpAddr>,
}

impl Default for Guard {
    /// A `test-dial` build allows loopback and the Compose test network too; nothing else differs
    /// (docs/spec/code.md#replay).
    fn default() -> Self {
        Self {
            test_network: cfg!(feature = "test-dial"),
            engines: Vec::new(),
        }
    }
}

impl Guard {
    /// The address table with no allow list, also in a `test-dial` build: the guard of the vector tests.
    pub fn strict() -> Self {
        Self {
            test_network: false,
            engines: Vec::new(),
        }
    }

    /// Also refuses the resolved addresses of the ClickHouse and PostgreSQL endpoints (step 8), so a relay URL never
    /// reaches an engine port, also when the engines run on public addresses. The rule is the whole address: an
    /// engine serves more ports than the configured one (ClickHouse: native, MySQL, PostgreSQL wire, TLS).
    pub fn with_engines(mut self, engines: impl IntoIterator<Item = IpAddr>) -> Self {
        self.engines.extend(engines.into_iter().map(reached));
        self
    }

    /// Whether a connection may go to `addr`.
    pub fn check(&self, addr: SocketAddr) -> Result<(), DialError> {
        let target = reached(addr.ip());
        if self.engines.contains(&target) {
            return Err(DialError::Blocked {
                addr,
                why: Why::Engine,
            });
        }
        if self.test_network && test_network(target) {
            return Ok(());
        }
        match url::blocked(target) {
            Some(block) => Err(DialError::Blocked {
                addr,
                why: Why::Table(block),
            }),
            None => Ok(()),
        }
    }

    /// Steps 1 to 3: one lookup of the host (an IP literal in the URL is the answer), then every answer checked.
    /// The addresses returned are the only ones the connection may use.
    pub async fn resolve(
        &self,
        url: &RelayUrl,
        resolver: &impl Resolve,
    ) -> Result<Vec<SocketAddr>, DialError> {
        // Before v0.5 (Tor) collect and census connect to clearnet only; an overlay name is never resolved.
        if url.network() != Network::Clearnet {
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

/// The address a connection reaches: an IPv4-mapped or NAT64 answer is its embedded IPv4 address (step 2).
pub(crate) fn reached(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6)
            if url::BY_IPV4.iter().any(|b| match b.net {
                IpAddr::V6(net) => {
                    let host_bits = 128 - u32::from(b.len);
                    u128::from(net).checked_shr(host_bits) == u128::from(v6).checked_shr(host_bits)
                }
                IpAddr::V4(_) => false,
            }) =>
        {
            let [.., a, b, c, d] = v6.octets();
            IpAddr::V4(Ipv4Addr::new(a, b, c, d))
        }
        ip => ip,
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
}

/// The resolver of the binary: `hickory-resolver` with the host's `/etc/resolv.conf` and `/etc/hosts`.
pub struct HostResolver(TokioResolver);

impl HostResolver {
    pub fn from_host() -> io::Result<Self> {
        let mut builder = TokioResolver::builder_tokio().map_err(io::Error::other)?;
        // A and AAAA together: the race needs both families (step 5).
        builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
        builder.build().map(Self).map_err(io::Error::other)
    }
}

impl Resolve for HostResolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        // The trailing dot makes the name absolute: no search domain adds a query to the one lookup.
        match self.0.lookup_ip(format!("{host}.")).await {
            Ok(answers) => Ok(answers.iter().collect()),
            Err(e) if e.is_nx_domain() => Err(Dns::NoName),
            Err(e) if e.is_no_records_found() => Err(Dns::NoAnswer),
            Err(_) => Err(Dns::Failed),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dns {
    /// NXDOMAIN.
    NoName,
    /// The name exists and has no A or AAAA record.
    NoAnswer,
    /// No answer from the resolver: timeout, server failure, refusal.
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
    /// An overlay name (`.onion`, `.i2p`, `.loki`): not dialled before v0.5.
    NotApplicable,
    Dns(Dns),
    /// An answer is in the address table or is an engine endpoint: no connection was made.
    Blocked {
        addr: SocketAddr,
        why: Why,
    },
    /// TCP connection refused: nothing listens.
    PortClosed,
    Unreachable,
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
}

impl fmt::Display for DialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialError::NotApplicable => f.write_str("not-applicable"),
            DialError::Dns(Dns::NoName) => f.write_str("dns: NXDOMAIN"),
            DialError::Dns(Dns::NoAnswer) => f.write_str("dns: no address"),
            DialError::Dns(Dns::Failed) => f.write_str("dns: no answer"),
            DialError::Blocked { .. } => f.write_str("blocked-address"),
            DialError::PortClosed => f.write_str("port-closed"),
            DialError::Unreachable => f.write_str("unreachable"),
            DialError::Timeout => f.write_str("timeout"),
            DialError::Tls(cause) => write!(f, "tls: {cause}"),
            DialError::Http(status) => write!(f, "http {status}"),
            DialError::Closed => f.write_str("socket closed"),
            DialError::Protocol => f.write_str("protocol"),
            DialError::Revisit => f.write_str("revisit"),
        }
    }
}

impl core::error::Error for DialError {}

/// The limits of the sockets of one installation (docs/spec/flow.md#path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_event_size: u32,
}

impl Limits {
    /// The largest WebSocket message and frame: `max_event_size` + 1 KiB.
    pub fn message(self) -> usize {
        usize::try_from(self.max_event_size)
            .unwrap_or(usize::MAX)
            .saturating_add(MESSAGE_SLACK)
    }
}

/// An upgraded relay socket and the checked address it connected to.
#[derive(Debug)]
pub struct Socket {
    pub ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub peer: SocketAddr,
    /// The socket's place on `peer` in the per-address table: it returns when the socket drops.
    _slot: SocketSlot,
}

/// Opens the WebSocket of `url`: the only way to a relay socket. The binary passes `Guard::default()` with the
/// engine endpoints, a `HostResolver` and the one `Table` of the process.
///
/// Step 4 sits between the lookup and the connection: `Table::admit` waits for the host's refusal pause and the
/// hourly counts of the relay and the host with nothing held, then takes a socket place on the addresses of the race
/// and counts the connection in one step (no live place: `DialError::Revisit`); then one open on each address. The
/// waits for room are not part of the open timeout.
pub async fn dial(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
    kind: Kind,
    limits: Limits,
) -> Result<Socket, DialError> {
    let start = Instant::now();
    let addrs = tokio::time::timeout(OPEN_TIMEOUT, guard.resolve(url, resolver))
        .await
        .unwrap_or(Err(DialError::Timeout))?;
    let lookup = start.elapsed();
    let mut places = table.admit(url, &attempts(&addrs), kind).await;
    if places.is_empty() {
        return Err(DialError::Revisit);
    }
    // Both families open before the race, so no attempt waits inside the open timeout. A second family that the
    // race does not reach still counted one open: the safe side of the limit.
    for (addr, _) in &places {
        table.open(addr.ip()).await;
    }
    let checked: Vec<SocketAddr> = places.iter().map(|(addr, _)| *addr).collect();
    let open = async {
        let (tcp, peer) = connect(&checked).await?;
        let ws = upgrade(url, tcp, limits).await?;
        Ok((ws, peer))
    };
    let (ws, peer) = tokio::time::timeout(OPEN_TIMEOUT.saturating_sub(lookup), open)
        .await
        .unwrap_or(Err(DialError::Timeout))?;
    // `connect` returns one of `checked`; the loser's place returns when `places` drops.
    let at = places
        .iter()
        .position(|(addr, _)| *addr == peer)
        .ok_or(DialError::Unreachable)?;
    let (_, slot) = places.swap_remove(at);
    Ok(Socket {
        ws,
        peer,
        _slot: slot,
    })
}

/// Runs the `Race` on real sockets. Only checked addresses reach it; it never resolves.
async fn connect(addrs: &[SocketAddr]) -> Result<(TcpStream, SocketAddr), DialError> {
    let start = Instant::now();
    let mut race = Race::new(addrs);
    let mut attempts = JoinSet::new();
    let mut last = DialError::Unreachable;
    let mut actions = race.on(Duration::ZERO, Event::Tick);
    loop {
        for action in actions {
            match action {
                Action::Connect(id, addr) => {
                    attempts.spawn(async move { (id, addr, tcp(addr).await) });
                }
                Action::Fail => return Err(last),
                // A winner returns below, and dropping `attempts` then aborts every running loser.
                Action::Use(_) | Action::Close(_) => {}
            }
        }
        let wake = race.wake().map(|at| start + at);
        actions = tokio::select! {
            Some(joined) = attempts.join_next() => match joined {
                Ok((id, addr, Ok(stream))) => {
                    let actions = race.on(start.elapsed(), Event::Connected(id));
                    if actions.contains(&Action::Use(id)) {
                        return Ok((stream, addr));
                    }
                    // Close: a late loser's stream drops here, with no TLS handshake.
                    actions
                }
                Ok((id, _, Err(e))) => {
                    last = match e.kind() {
                        io::ErrorKind::ConnectionRefused => DialError::PortClosed,
                        io::ErrorKind::TimedOut => DialError::Timeout,
                        _ => DialError::Unreachable,
                    };
                    race.on(start.elapsed(), Event::Failed(id))
                }
                // An attempt is never aborted while the race runs, and a release build aborts on panic.
                Err(_) => return Err(last),
            },
            () = tokio::time::sleep_until(wake.unwrap_or(start)), if wake.is_some() => {
                race.on(start.elapsed(), Event::Tick)
            }
            else => return Err(last),
        };
    }
}

async fn tcp(addr: SocketAddr) -> io::Result<TcpStream> {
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

/// TLS with SNI the host name (`wss`), then the upgrade, which must answer `101`.
async fn upgrade(
    url: &RelayUrl,
    tcp: TcpStream,
    limits: Limits,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, DialError> {
    let request = url
        .as_str()
        .into_client_request()
        .map_err(|_| DialError::Protocol)?;
    let connector = if url.tls() {
        Connector::Rustls(tls_config()?)
    } else {
        Connector::Plain
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(limits.message()))
        .max_frame_size(Some(limits.message()));
    // `client_async_tls_with_config` takes the domain for SNI and the `Host` header from the URL and returns any
    // status other than 101 as an error: it follows no redirect.
    match tokio_tungstenite::client_async_tls_with_config(
        request,
        tcp,
        Some(config),
        Some(connector),
    )
    .await
    {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(answer)) => Err(DialError::Http(answer.status().as_u16())),
        Err(tungstenite::Error::Io(e)) => {
            match e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            {
                Some(tls) => Err(DialError::Tls(tls_cause(tls))),
                None => Err(DialError::Closed),
            }
        }
        Err(tungstenite::Error::Tls(_)) => Err(DialError::Tls("server name")),
        Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
            Err(DialError::Closed)
        }
        Err(_) => Err(DialError::Protocol),
    }
}

/// The trust roots of `webpki-roots`, compiled in, never the system store (docs/spec/collect.md#dial-guard, step 7).
fn tls_config() -> Result<Arc<ClientConfig>, DialError> {
    static CONFIG: LazyLock<Result<Arc<ClientConfig>, rustls::Error>> = LazyLock::new(|| {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // ring, never aws-lc-rs (docs/spec/code.md#admission); rustls 0.23.48 deprecates it only because ring has no
        // post-quantum key exchange.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Ok(Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ))
    });
    CONFIG.clone().map_err(|e| DialError::Tls(tls_cause(&e)))
}

fn tls_cause(e: &rustls::Error) -> &'static str {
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
    Failed(usize),
}

/// What the caller of the `Race` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Open TCP attempt `id` to the address.
    Connect(usize, SocketAddr),
    /// Attempt `id` won: TLS and the upgrade go on its socket.
    Use(usize),
    /// Close attempt `id` with no TLS handshake: a loser, still running or connected late.
    Close(usize),
    /// Every attempt failed.
    Fail,
}

/// The two-family dial of RFC 8305 (docs/spec/collect.md#dial-guard, step 5), a pure state machine on the clock of
/// the caller (the time since the race started): the first IPv6 address first, the first IPv4 address
/// `ATTEMPT_DELAY` later, or at once when the IPv6 attempt fails; the first that connects wins.
#[derive(Clone, Debug)]
pub struct Race {
    /// The attempts in start order: the first IPv6 answer, then the first IPv4 answer.
    addrs: Vec<SocketAddr>,
    running: Vec<bool>,
    started: usize,
    /// When the next attempt starts, unless one connects or fails first.
    next_at: Option<Duration>,
    won: bool,
}

impl Race {
    pub fn new(addrs: &[SocketAddr]) -> Self {
        let addrs = attempts(addrs);
        Self {
            running: vec![false; addrs.len()],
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
                if self.won || !self.stop(id) {
                    out.push(Action::Close(id));
                } else {
                    self.won = true;
                    self.next_at = None;
                    out.push(Action::Use(id));
                    for loser in 0..self.running.len() {
                        if self.stop(loser) {
                            out.push(Action::Close(loser));
                        }
                    }
                }
            }
            Event::Failed(id) => {
                if self.stop(id) && !self.won {
                    self.start_next(now, &mut out);
                }
            }
        }
        out
    }

    /// Marks attempt `id` done; whether it was running.
    fn stop(&mut self, id: usize) -> bool {
        self.running
            .get_mut(id)
            .is_some_and(|running| std::mem::replace(running, false))
    }

    /// Starts the next attempt, or ends the race when none is left and none runs.
    fn start_next(&mut self, now: Duration, out: &mut Vec<Action>) {
        match self.addrs.get(self.started) {
            Some(&addr) => {
                out.push(Action::Connect(self.started, addr));
                if let Some(running) = self.running.get_mut(self.started) {
                    *running = true;
                }
                self.started += 1;
                self.next_at = (self.started < self.addrs.len()).then_some(now + ATTEMPT_DELAY);
            }
            None => {
                self.next_at = None;
                if !self.running.contains(&true) {
                    out.push(Action::Fail);
                }
            }
        }
    }
}
