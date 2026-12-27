//! The way to a Tor relay: `CONNECT` through the SOCKS5 proxy of the network (docs/spec/collect.md#tor). The name of
//! the relay goes to the proxy as a domain name and to nothing else: no function here gives it to a resolver, and no
//! error holds it. The proxy is infrastructure of the installation, so the dial guard does not judge its address, and
//! a fault of the proxy is a local fault, never evidence about a relay (docs/spec/census.md#networks).

use std::fmt;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_socks::Error;
use tokio_socks::tcp::Socks5Stream;
use url::{Host, Url};

use crate::dial::{DialError, tcp};

/// The bytes of the proxy's answer to the greeting: the version and the method (RFC 1928, 3).
const GREETING: u64 = 2;
/// The longest name that a `CONNECT` can carry: its length is one byte (RFC 1928, 5).
const NAME_MAX: usize = 255;

/// The SOCKS5 proxy of an overlay network: the value of `BIGBROTR_TOR_PROXY`, `socks5h://<host>:<port>`. It holds no
/// secret: a URL with a user or a password is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
    host: String,
    port: u16,
}

impl Proxy {
    // Not a parser: the URL is the operator's own setting, read once at the start.
    pub fn parse(url: &str) -> Result<Self, BadProxy> {
        let url = Url::parse(url).map_err(|_| BadProxy::Form)?;
        if url.scheme() != "socks5h" {
            return Err(BadProxy::Scheme);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(BadProxy::Credentials);
        }
        let host = match url.host() {
            Some(Host::Domain(name)) => name.to_owned(),
            Some(Host::Ipv4(ip)) => ip.to_string(),
            Some(Host::Ipv6(ip)) => ip.to_string(),
            None => return Err(BadProxy::Form),
        };
        // The host goes to the resolver of the system.
        let last = host.trim_end_matches('.').rsplit('.').next();
        let is = |name: &str| last.is_some_and(|l| l.eq_ignore_ascii_case(name));
        if ["onion", "i2p", "loki"].into_iter().any(is) {
            return Err(BadProxy::Overlay);
        }
        let bare = matches!(url.path(), "" | "/") && url.query().or(url.fragment()).is_none();
        match url.port() {
            Some(port) if bare && port != 0 => Ok(Self { host, port }),
            _ => Err(BadProxy::Form),
        }
    }
}

impl Proxy {
    /// Whether the proxy takes a connection and answers the greeting of `connect` as SOCKS5 within `wait`. It says
    /// nothing of the network behind it (docs/spec/collect.md#tor, "What the proxy answers").
    pub async fn answers(&self, wait: Duration) -> bool {
        let greeted = async {
            let mut stream = open(self).await?;
            // Version 5, one method: no authentication (RFC 1928, 3).
            stream.write_all(&[5, 1, 0]).await.ok()?;
            let mut answer = [0; 2];
            stream.read_exact(&mut answer).await.ok()?;
            Some(answer == [5, 0])
        };
        matches!(tokio::time::timeout(wait, greeted).await, Ok(Some(true)))
    }
}

/// Why a proxy URL is refused. It never holds the URL, which can hold a password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadProxy {
    Form,
    /// `socks5` too: it means that the client resolves the name.
    Scheme,
    Credentials,
    Overlay,
}

impl fmt::Display for BadProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BadProxy::Form => "write the proxy as socks5h://<host>:<port>",
            BadProxy::Scheme => {
                "the scheme of the proxy must be socks5h: the proxy resolves the names"
            }
            BadProxy::Credentials => "the proxy takes no user and no password",
            BadProxy::Overlay => "the host of the proxy must not be an overlay name",
        })
    }
}

impl core::error::Error for BadProxy {}

/// A connection to `host`:`port` through `proxy`, before `deadline`. The failures are those of docs/spec/collect.md#tor,
/// "What the proxy answers"; a name longer than `NAME_MAX` is `Unreachable`.
// Not a parser: `host` is the host of a `RelayUrl`.
pub(crate) async fn connect(
    proxy: &Proxy,
    host: &str,
    port: u16,
    deadline: Instant,
) -> Result<TcpStream, DialError> {
    if host.len() > NAME_MAX {
        return Err(DialError::Unreachable);
    }
    let mut stream = tokio::time::timeout_at(deadline, open(proxy))
        .await
        .ok()
        .flatten()
        .ok_or(DialError::ProxyUnreachable)?;
    let (read, write) = stream.split();
    // `take` never ends the read: it counts what the proxy answered, which tells a proxy that is silent from a relay
    // that does not answer the proxy.
    let mut socket = tokio::io::join(read.take(u64::MAX), write);
    let asked = Socks5Stream::connect_with_socket(&mut socket, (host, port));
    let answer = tokio::time::timeout_at(deadline, asked)
        .await
        .map(|answer| answer.map(drop));
    let answered = u64::MAX - socket.reader().limit();
    match answer {
        Ok(Ok(())) => Ok(stream),
        Ok(Err(e)) => Err(reason(&e)),
        // Only the `CONNECT` waits: the proxy tries the relay.
        Err(_) if answered == GREETING => Err(DialError::Timeout),
        Err(_) => Err(DialError::ProxyUnreachable),
    }
}

/// A TCP connection to the first address of the proxy that takes one. The name of the proxy is a name of the machine
/// (a Compose service), so the system resolves it, again at each connection: a proxy that restarts can move.
async fn open(proxy: &Proxy) -> Option<TcpStream> {
    let addrs = tokio::net::lookup_host((proxy.host.as_str(), proxy.port))
        .await
        .ok()?;
    for addr in addrs {
        if let Ok(stream) = tcp(addr).await {
            return Some(stream);
        }
    }
    None
}

/// The reason of a `CONNECT` that failed (RFC 1928, 6): the replies "connection refused", "host unreachable" and "TTL
/// expired" are about the relay, and so is "general failure": a Tor that works gives it for an onion service that ends
/// the stream, and any Tor for a name with a wrong checksum. Every other reply or answer is a fault of the proxy.
fn reason(e: &Error) -> DialError {
    match e {
        Error::ConnectionRefused => DialError::PortClosed,
        Error::HostUnreachable | Error::GeneralSocksServerFailure => DialError::Unreachable,
        Error::TtlExpired => DialError::Timeout,
        _ => DialError::ProxyUnreachable,
    }
}
