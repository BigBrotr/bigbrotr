//! One HTTP GET of a NIP-11 document or a directory list through the dial guard. Each connection comes from
//! `dial::reach`: one lookup, every answer checked, TCP only to a checked address, TLS with the host name; then one
//! HTTP/1.1 GET over it with the `User-Agent` of the guard. The client never resolves by itself. At most
//! `MAX_REDIRECTS` redirects (step 5): each target passes the URL rules with `http` and `https` and then steps 1 to 4
//! at its own connection, and no redirect goes from `https` to `http`. One call makes one connection, so the caller
//! asks the registry and the budget about the target before it follows a redirect. The body is read in chunks and
//! dropped past the limit, so nothing past it is kept. Nothing of an answer is logged.

use std::fmt;
use std::pin::pin;
use std::time::Duration;

use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{HostError, MAX_CHARS, Network, RelayUrl, UrlError, canonical};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::body::Body;
use hyper::client::conn::http1;
use hyper::header::{ACCEPT, AGE, DATE, HOST, HeaderMap, HeaderValue, LOCATION, USER_AGENT};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::time::Instant;
use tokio_tungstenite::MaybeTlsStream;
use url::{ParseError, Url};

use crate::addr::{Kind, Table};
use crate::dial::{self, DialError, Guard, Reached, Resolve, Wire};
use crate::refused::http_date_ms;
use crate::ssl;
use crate::stream::Stream;

/// The `Accept` header of a NIP-11 GET.
pub const NIP11: &str = "application/nostr+json";
/// The largest NIP-11 document (start value): of the 1,701 that staging has met the largest has 179,120 bytes (30
/// December 2026).
pub const DOCUMENT_MAX: usize = 256 << 10;
/// One fetch: the lookups, connections, TLS handshakes and requests of every redirect together; the waits for room in
/// the budget and the time between two steps are not part of it.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The same of a fetch that begins on Tor: the proxy takes most of it to reach the relay.
pub const TOR_TIMEOUT: Duration = dial::TOR_OPEN_TIMEOUT;
/// The most redirects one fetch follows.
pub const MAX_REDIRECTS: u8 = 3;

/// An `http` or `https` URL that passed the URL rules with those two schemes: the URL of a NIP-11 document or of a
/// directory list, or a redirect target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpUrl {
    /// The same URL with `ws` for `http` and `wss` for `https`, in canonical form: what the guard resolves and
    /// checks, the name of TLS and of `Host`, and the relay and host whose budget the request counts in.
    relay: RelayUrl,
    /// The request target, the path and the query as sent; never empty.
    target: String,
}

impl HttpUrl {
    /// The NIP-11 URL of `relay`: `https` for `wss`, `http` for `ws`, the path kept.
    pub fn nip11(relay: &RelayUrl) -> Self {
        let path = relay.path();
        Self {
            relay: relay.clone(),
            target: if path.is_empty() { "/" } else { path }.to_owned(),
        }
    }

    /// An absolute `http` or `https` URL, through the URL rules.
    pub fn parse(input: &str) -> Result<Self, UrlError> {
        Url::parse(input)
            .map_err(rule)
            .and_then(|url| Self::of(&url))
    }

    /// The URL with `ws` or `wss` that the guard checks and the budget counts.
    pub fn relay(&self) -> &RelayUrl {
        &self.relay
    }

    /// The path and the query that the GET asks for.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Step 5 of the dial guard for an answer `status` with the `Location` value `location`, after `followed`
    /// redirects: the URL of the next request. The target passes the URL rules here and steps 1 to 4 at its own
    /// connection. No `Location`: the answer is the result, `http` with its status. A redirect past `MAX_REDIRECTS`,
    /// from `https` to `http`, or to a URL that the rules reject is not followed.
    pub fn redirect(
        &self,
        status: u16,
        location: Option<&[u8]>,
        followed: u8,
    ) -> Result<HttpUrl, Fail> {
        let not = |why| Fail::Redirect { status, why };
        let location = location.ok_or(Fail::Http(status))?;
        if followed >= MAX_REDIRECTS {
            return Err(not(NotFollowed::TooMany));
        }
        // A value that is not UTF-8 is relay text: its bytes become U+FFFD, which no host or scheme holds.
        let next = self
            .join(&String::from_utf8_lossy(location))
            .map_err(|e| not(NotFollowed::Url(e)))?;
        if self.relay.tls() && !next.relay.tls() {
            return Err(not(NotFollowed::Downgrade));
        }
        Ok(next)
    }

    /// The URL of a reference relative to this one (RFC 3986, 5.2, as WHATWG resolves it), through the URL rules.
    fn join(&self, reference: &str) -> Result<HttpUrl, UrlError> {
        let base = Url::parse(&self.to_string()).map_err(rule)?;
        base.join(reference)
            .map_err(rule)
            .and_then(|url| Self::of(&url))
    }

    /// The URL rules with `http` and `https` in place of `ws` and `wss`: R1 on the whole URL, R2 and R5 here, the
    /// rest by `canonical` on the URL with the WebSocket scheme. The `url` crate only resolves the reference and
    /// gives the request target; the host that the guard checks is the one of `canonical`.
    fn of(url: &Url) -> Result<Self, UrlError> {
        // The serialized URL is ASCII: percent-encoded and punycode.
        if url.as_str().len() > MAX_CHARS {
            return Err(UrlError::TooLong);
        }
        let scheme = match url.scheme() {
            "http" => "ws",
            "https" => "wss",
            _ => return Err(UrlError::Scheme),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(UrlError::Userinfo);
        }
        let host = url.host_str().ok_or(UrlError::Host(HostError::Empty))?;
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        let relay = canonical(&format!("{scheme}://{host}{port}{}", url.path()))?;
        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        Ok(Self { relay, target })
    }

    /// The host and a port other than the default one: the `Host` header (RFC 9110, 7.2).
    fn authority(&self) -> &str {
        let rest = self
            .relay
            .as_str()
            .split_once("://")
            .map_or("", |(_, rest)| rest);
        rest.strip_suffix(self.relay.path()).unwrap_or(rest)
    }

    /// The URL up to its host and port: with no path and no query, which can hold a token.
    pub fn origin(&self) -> String {
        let scheme = if self.relay.tls() { "https" } else { "http" };
        format!("{scheme}://{}", self.authority())
    }
}

impl fmt::Display for HttpUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.origin(), self.target)
    }
}

/// The rule of a URL that the `url` crate refuses to parse or to resolve.
fn rule(e: ParseError) -> UrlError {
    match e {
        ParseError::EmptyHost => UrlError::Host(HostError::Empty),
        ParseError::InvalidPort => UrlError::Port,
        ParseError::InvalidIpv4Address => UrlError::Host(HostError::Ipv4),
        ParseError::InvalidIpv6Address => UrlError::Host(HostError::Ipv6),
        ParseError::Overflow => UrlError::TooLong,
        ParseError::RelativeUrlWithoutBase | ParseError::RelativeUrlWithCannotBeABaseBase => {
            UrlError::Scheme
        }
        _ => UrlError::Host(HostError::Name),
    }
}

/// Why a redirect is not followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotFollowed {
    /// From `https` to `http`.
    Downgrade,
    /// One more than `MAX_REDIRECTS`.
    TooMany,
    /// The target fails the URL rules; `UrlError::Special` is a literal blocked address or `localhost`.
    Url(UrlError),
    /// The target is the URL of a relay that gets no connection, an alias or one that the user blocked. The caller of
    /// `Fetch::step` finds it in the registry.
    Barred,
}

/// Why a fetch failed. `reason` and `http_status` give the reason and the status of its row; `Display` holds no byte of
/// the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The guard refused a connection, or the connection, TLS or the HTTP exchange failed.
    Dial(DialError),
    /// The answer has this status, not 200 and not a redirect that is followed.
    Http(u16),
    /// The answer is a redirect with this status that is not followed.
    Redirect { status: u16, why: NotFollowed },
    /// The body is longer than the limit; nothing of it is kept.
    TooLarge,
}

impl Fail {
    /// A refused redirect is `http` with its status, but a target that is a blocked address is `blocked-address`, as
    /// the guard would refuse it; a body over the limit breaks what the check asks: `protocol`.
    pub fn reason(&self) -> CheckReason {
        match self {
            Fail::Dial(e) => e.reason(),
            Fail::Redirect {
                why: NotFollowed::Url(UrlError::Special(_)),
                ..
            } => CheckReason::BlockedAddress,
            Fail::Http(_) | Fail::Redirect { .. } => CheckReason::Http,
            Fail::TooLarge => CheckReason::Protocol,
        }
    }

    /// The `http_status` of the row: set when the reason is `http`.
    pub fn http_status(&self) -> Option<u16> {
        match (self, self.reason()) {
            (Fail::Http(status) | Fail::Redirect { status, .. }, CheckReason::Http) => {
                Some(*status)
            }
            _ => None,
        }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Dial(e) => e.fmt(f),
            Fail::Http(status) => write!(f, "http {status}"),
            Fail::Redirect { status, why } => {
                write!(f, "http {status}: redirect not followed: ")?;
                match why {
                    NotFollowed::Downgrade => f.write_str("https to http"),
                    NotFollowed::TooMany => write!(f, "more than {MAX_REDIRECTS}"),
                    NotFollowed::Url(e) => e.fmt(f),
                    NotFollowed::Barred => f.write_str("the relay there is blocked or an alias"),
                }
            }
            Fail::TooLarge => f.write_str("body over the limit"),
        }
    }
}

impl core::error::Error for Fail {}

/// The answer of a fetch: status 200.
#[derive(Debug)]
pub struct Fetched {
    /// At most the limit of the fetch.
    pub body: Vec<u8>,
    /// The headers of the answer: the `cors` rule of NIP-11 reads `Access-Control-Allow-Origin`.
    pub headers: HeaderMap,
    /// `None`: the answer has no `Date` that reads, or it is an older one that a cache kept (`Age`).
    pub date: Option<Dated>,
    /// The time of the fetch, the redirects included and the waits for room in the budget not: the `ms` of its row.
    pub ms: u32,
}

/// The time that a host says in an answer.
#[derive(Clone, Copy, Debug)]
pub struct Dated {
    /// The middle of the second that its `Date` names, in Unix milliseconds.
    pub unix_ms: i64,
    /// When it said so: the middle between the request and the head of the answer.
    pub at: Instant,
}

impl Dated {
    fn of(headers: &HeaderMap, at: Instant) -> Option<Dated> {
        if headers.contains_key(AGE) {
            return None;
        }
        let second = http_date_ms(headers.get(DATE)?.to_str().ok()?)?;
        Some(Dated {
            unix_ms: second + 500,
            at,
        })
    }
}

/// A GET and the redirects that it follows, one connection a step.
#[derive(Debug)]
pub struct Fetch {
    url: HttpUrl,
    accept: &'static str,
    limit: usize,
    /// The time of all steps together: `TIMEOUT` or `TOR_TIMEOUT`.
    whole: Duration,
    /// What the steps before left of it.
    left: Duration,
    followed: u8,
}

/// What a connection of a GET saw of its host, whatever the answer was.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Met {
    /// The `Server` header, cut to `dial::KEPT_CHARS` characters.
    pub server: Option<String>,
    /// The certificate, DER, which the guard found good, and the version of TLS. `None` without TLS.
    pub certificate: Option<(Vec<u8>, &'static str)>,
}

/// What a step of a fetch gave.
#[derive(Debug)]
pub enum Step {
    Done(Fetched),
    /// The answer is a redirect with this `status` that the rules of a URL let through; `to` is the step to its
    /// target.
    Redirect {
        status: u16,
        to: Fetch,
    },
}

impl Fetch {
    /// The GET of `url` with `accept`, which keeps at most `limit` bytes of the body.
    // Not a parser: `accept` is a constant of the caller, sent as is.
    pub fn new(url: HttpUrl, accept: &'static str, limit: usize) -> Self {
        let whole = match url.relay().network() {
            Network::Tor => TOR_TIMEOUT,
            _ => TIMEOUT,
        };
        Self {
            url,
            accept,
            limit,
            whole,
            left: whole,
            followed: 0,
        }
    }

    /// The URL of the next connection: that of the GET, then the target of each redirect.
    pub fn url(&self) -> &HttpUrl {
        &self.url
    }

    /// One request on one new connection through the guard. It counts in the budget of the relay and the host of `url`
    /// in `table`, as a connection of a census check (`Kind::Other`); a host in its refusal pause gets none.
    pub async fn step(
        self,
        guard: &Guard,
        resolver: &impl Resolve,
        table: &Table,
    ) -> Result<Step, Fail> {
        self.meet(guard, resolver, table, &mut Met::default()).await
    }

    /// `step`, and in `met` what its connection saw.
    pub async fn meet(
        self,
        guard: &Guard,
        resolver: &impl Resolve,
        table: &Table,
        met: &mut Met,
    ) -> Result<Step, Fail> {
        let Reached {
            stream,
            wire:
                Wire {
                    peer,
                    mut places,
                    deadline,
                    ..
                },
            ..
        } = dial::reach(
            self.url.relay(),
            guard,
            resolver,
            table,
            Kind::Other,
            self.left,
        )
        .await
        .map_err(|failed| Fail::Dial(failed.reason))?;
        // The place of the address that answered is held until the answer is read; the others return now.
        places.retain(|(addr, _)| *addr == peer);
        met.certificate = ssl::shown(&stream);
        let answer = get(
            stream,
            &self.url,
            (self.accept, guard.agent()),
            self.limit,
            &mut met.server,
        );
        let answer = tokio::time::timeout_at(deadline, answer)
            .await
            .unwrap_or(Err(Fail::Dial(DialError::Timeout)));
        drop(places);
        let left = deadline.saturating_duration_since(Instant::now());
        match answer? {
            Answer::Ok {
                headers,
                date,
                body,
            } => {
                let spent = self.whole.saturating_sub(left).as_millis();
                Ok(Step::Done(Fetched {
                    body,
                    headers,
                    date,
                    ms: u32::try_from(spent).unwrap_or(u32::MAX),
                }))
            }
            Answer::Other { status, location } => {
                if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                    return Err(Fail::Http(status));
                }
                let location = location.as_ref().map(HeaderValue::as_bytes);
                let to = Self {
                    url: self.url.redirect(status, location, self.followed)?,
                    left,
                    followed: self.followed + 1,
                    ..self
                };
                Ok(Step::Redirect { status, to })
            }
        }
    }
}

/// The answer of one GET.
enum Answer {
    Ok {
        headers: HeaderMap,
        date: Option<Dated>,
        body: Vec<u8>,
    },
    /// Any status but 200: its body is never read.
    Other {
        status: u16,
        location: Option<HeaderValue>,
    },
}

/// One HTTP/1.1 GET of `url` over `stream`, which the guard checked. The connection runs beside the exchange and
/// ends with it.
async fn get(
    stream: MaybeTlsStream<Stream>,
    url: &HttpUrl,
    (accept, agent): (&str, &HeaderValue),
    limit: usize,
    server: &mut Option<String>,
) -> Result<Answer, Fail> {
    let request = Request::get(url.target())
        .header(HOST, url.authority())
        .header(USER_AGENT, agent)
        .header(ACCEPT, accept)
        .body(Empty::<Bytes>::new())
        .map_err(|_| Fail::Dial(DialError::Protocol))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| broken(&e))?;
    let exchange = async {
        let asked = Instant::now();
        let answer = sender.send_request(request).await.map_err(|e| broken(&e))?;
        let said = asked + asked.elapsed() / 2;
        *server = dial::kept(answer.headers(), "server");
        if answer.status() != StatusCode::OK {
            return Ok(Answer::Other {
                status: answer.status().as_u16(),
                location: answer.headers().get(LOCATION).cloned(),
            });
        }
        let (parts, mut incoming) = answer.into_parts();
        // A `Content-Length` over the limit ends the fetch before any byte of the body.
        if u64::try_from(limit).is_ok_and(|limit| incoming.size_hint().lower() > limit) {
            return Err(Fail::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(frame) = incoming.frame().await {
            let Ok(data) = frame.map_err(|e| broken(&e))?.into_data() else {
                continue;
            };
            if body.len().saturating_add(data.len()) > limit {
                return Err(Fail::TooLarge);
            }
            body.extend_from_slice(&data);
        }
        Ok(Answer::Ok {
            date: Dated::of(&parts.headers, said),
            headers: parts.headers,
            body,
        })
    };
    let mut connection = pin!(connection);
    let mut exchange = pin!(exchange);
    tokio::select! {
        answer = &mut exchange => answer,
        // The connection ended (the relay closed it, or a read failed): the exchange ends with what it has.
        _ = &mut connection => exchange.await,
    }
}

/// The reason of a failed exchange: a TLS error under it is `tls`, a socket that closed is `protocol`, as an answer
/// that breaks HTTP/1.1.
fn broken(e: &hyper::Error) -> Fail {
    let io = core::error::Error::source(e).and_then(|s| s.downcast_ref::<std::io::Error>());
    Fail::Dial(io.map_or(DialError::Protocol, dial::io_reason))
}

#[cfg(test)]
mod tests;
