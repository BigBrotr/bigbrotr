//! URL rules v1 (docs/spec/census.md#url-rules) and the address table of the dial guard
//! (docs/spec/census.md#dial-guard). `canonical` is the only way to a `RelayUrl`; `blocked` is the one address
//! table, which `net::dial` uses for every resolved answer.

use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use idna::uts46::AsciiDenyList;

/// R1: the longest URL, in characters, before and after the rules.
pub const MAX_CHARS: usize = 2048;

/// What stands for a secret path (R11) of a relay URL that is shown or leaves the machine. No canonical URL ends so.
pub const HIDDEN_PATH: &str = "/…";

/// `url` with `HIDDEN_PATH` in place of its path.
pub fn hide_path(url: &str) -> String {
    let host = url.find("://").map_or(0, |at| at + 3);
    let path = url.get(host..).and_then(|rest| rest.find('/'));
    let shown = path.and_then(|at| url.get(..host + at)).unwrap_or(url);
    format!("{shown}{HIDDEN_PATH}")
}

/// `text` as everybody may see it: each relay URL in it loses what looks like a secret (R11), all that comes after its host.
/// `is_cut`: the text ends where somebody cut it, so a path at its end can be the start of a secret and goes too.
pub fn without_secret_paths(text: &str, is_cut: bool) -> String {
    if let Ok(url) = canonical(text)
        && url.secret_path()
    {
        return url.shown();
    }
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find("://") {
        let (scheme, after) = rest.split_at(at + 3);
        let end = after.find(|c: char| c.is_whitespace() || c == '"');
        let (url, behind) = after.split_at(end.unwrap_or(after.len()));
        let (host, tail) = url.split_at(url.find(['/', '\\', '?', '#']).unwrap_or(url.len()));
        let lower = scheme.to_ascii_lowercase();
        let is_relay = lower.ends_with("ws://") || lower.ends_with("wss://");
        let can_be_one = is_cut && behind.is_empty() && tail.len() > 1;
        let is_secret = || tail.split(|c: char| "/\\?#&=,".contains(c)).any(secret);
        out.push_str(scheme);
        out.push_str(host);
        out.push_str(match is_relay && (can_be_one || is_secret()) {
            true => HIDDEN_PATH,
            false => tail,
        });
        rest = behind;
    }
    out + rest
}

/// A relay URL in canonical form. `canonical` is its only constructor, so every value passed the rules.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelayUrl {
    url: String,
    network: Network,
    secret_path: bool,
    tls: bool,
    port: u16,
    ip: Option<IpAddr>,
    /// Byte range of the host in `url`, IPv6 brackets included.
    host: (usize, usize),
}

impl RelayUrl {
    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// R9.
    pub fn network(&self) -> Network {
        self.network
    }

    /// R11: the URL is never published in a NIP-66 `d` tag nor printed in public mode.
    pub fn secret_path(&self) -> bool {
        self.secret_path
    }

    /// The URL as a text that others read: `/…` stands for a secret path (docs/spec/api.md#access).
    pub fn shown(&self) -> String {
        match self.secret_path {
            true => hide_path(&self.url),
            false => self.url.clone(),
        }
    }

    /// The scheme is `wss`.
    pub fn tls(&self) -> bool {
        self.tls
    }

    /// The host as written in the URL: a name in punycode, an IPv4 address, or an IPv6 address in brackets.
    pub fn host(&self) -> &str {
        self.url.get(self.host.0..self.host.1).unwrap_or_default()
    }

    /// What somebody has to buy to have names of his own: the last two labels of the host. The names of an overlay network
    /// and the addresses cost nothing, so each network is one domain, and all addresses are one.
    pub fn domain(&self) -> &str {
        match self.network {
            Network::Clearnet if self.ip.is_some() => "address",
            Network::Clearnet => {
                let host = self.host();
                let mut dots = host.rmatch_indices('.');
                let last_two = dots.nth(1).and_then(|(dot, _)| host.get(dot + 1..));
                last_two.unwrap_or(host)
            }
            overlay => overlay.as_str(),
        }
    }

    /// The address when the host is an IP literal: the dial guard counts it as the answer of the resolver.
    pub fn ip(&self) -> Option<IpAddr> {
        self.ip
    }

    /// The port to dial, the default port of the scheme included.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The path: empty for the root, else `/` and segments.
    pub fn path(&self) -> &str {
        self.url.get(self.host.1..).map_or("", |rest| {
            rest.find('/')
                .and_then(|i| rest.get(i..))
                .unwrap_or_default()
        })
    }
}

impl fmt::Display for RelayUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url)
    }
}

/// R9: the NIP-66 `n` value, written as is everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Network {
    Clearnet,
    Tor,
    I2p,
    Loki,
}

impl Network {
    pub const ALL: [Network; 4] = [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki];

    pub fn as_str(self) -> &'static str {
        match self {
            Network::Clearnet => "clearnet",
            Network::Tor => "tor",
            Network::I2p => "i2p",
            Network::Loki => "loki",
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why `canonical` rejected a URL: one variant per rule that rejects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlError {
    /// R1: more than `MAX_CHARS` characters.
    TooLong,
    /// R2: no scheme, or a scheme other than `ws` and `wss`.
    Scheme,
    /// R4: the host is not a valid name or address.
    Host(HostError),
    /// R5: userinfo present.
    Userinfo,
    /// R6: a port outside 1-65535, or not a number.
    Port,
    /// R9: an overlay name of the wrong form.
    Overlay(Network),
    /// R10: `localhost`, or a literal address in a block of the address table.
    Special(Special),
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UrlError::TooLong => write!(f, "longer than {MAX_CHARS} characters"),
            UrlError::Scheme => f.write_str("scheme not allowed: only ws and wss"),
            UrlError::Host(e) => write!(f, "invalid host: {e}"),
            UrlError::Userinfo => f.write_str("userinfo"),
            UrlError::Port => f.write_str("port out of range"),
            UrlError::Overlay(Network::Tor) => {
                f.write_str("onion name must be 56 base32 characters (v3)")
            }
            UrlError::Overlay(Network::I2p) => {
                f.write_str("i2p name must be 52 base32 characters and .b32.i2p")
            }
            UrlError::Overlay(_) => f.write_str("lokinet name must be 52 z-base32 characters"),
            UrlError::Special(Special::Localhost) => f.write_str("local"),
            UrlError::Special(Special::Address(b)) => write!(f, "{} address ({b})", b.what),
        }
    }
}

impl core::error::Error for UrlError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostError {
    /// No host, or an empty label (`a..b`).
    Empty,
    /// An IPv6 zone id (`[fe80::1%25eth0]`): it names an interface of this host.
    ZoneId,
    Ipv6,
    /// The last label is a number, so the host is an IPv4 address by the WHATWG rules, and it is not a valid one.
    Ipv4,
    /// A code point that a host must not hold, or an IDNA error.
    Name,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            HostError::Empty => "empty host or label",
            HostError::ZoneId => "IPv6 zone id",
            HostError::Ipv6 => "invalid IPv6 address",
            HostError::Ipv4 => "invalid IPv4 address",
            HostError::Name => "invalid host name",
        })
    }
}

/// R10.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    Localhost,
    Address(Block),
}

/// One block of the address table: a network prefix and what the block is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    pub net: IpAddr,
    pub len: u8,
    pub what: &'static str,
}

impl Block {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.len)).unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.len))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.net, self.len)
    }
}

const fn v4(a: u8, b: u8, c: u8, d: u8, len: u8, what: &'static str) -> Block {
    Block {
        net: IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
        len,
        what,
    }
}

const fn v6(head: [u16; 2], len: u8, what: &'static str) -> Block {
    Block {
        net: IpAddr::V6(Ipv6Addr::new(head[0], head[1], 0, 0, 0, 0, 0, 0)),
        len,
        what,
    }
}

/// The address table of docs/spec/census.md#dial-guard; `url::address_table_matches_spec` reads it there.
pub const BLOCKS: &[Block] = &[
    v4(0, 0, 0, 0, 8, "this network"),
    v4(10, 0, 0, 0, 8, "private"),
    v4(100, 64, 0, 0, 10, "shared"),
    v4(127, 0, 0, 0, 8, "loopback"),
    v4(169, 254, 0, 0, 16, "link-local"),
    v4(172, 16, 0, 0, 12, "private"),
    v4(192, 0, 0, 0, 24, "protocol assignment"),
    v4(192, 0, 2, 0, 24, "documentation"),
    v4(192, 88, 99, 0, 24, "6to4 relay"),
    v4(192, 168, 0, 0, 16, "private"),
    v4(198, 18, 0, 0, 15, "benchmarking"),
    v4(198, 51, 100, 0, 24, "documentation"),
    v4(203, 0, 113, 0, 24, "documentation"),
    v4(224, 0, 0, 0, 4, "multicast"),
    v4(240, 0, 0, 0, 4, "reserved"),
    v4(255, 255, 255, 255, 32, "broadcast"),
    v6([0, 0], 128, "unspecified"),
    Block {
        net: IpAddr::V6(Ipv6Addr::LOCALHOST),
        len: 128,
        what: "loopback",
    },
    v6([0x100, 0], 64, "discard"),
    v6([0x2001, 0], 23, "protocol assignment"),
    v6([0x2001, 0xdb8], 32, "documentation"),
    v6([0x2002, 0], 16, "6to4"),
    v6([0x3fff, 0], 20, "documentation"),
    v6([0xfc00, 0], 7, "unique local"),
    v6([0xfe80, 0], 10, "link-local"),
    v6([0xfec0, 0], 10, "site-local"),
    v6([0xff00, 0], 8, "multicast"),
];

/// IPv6 prefixes whose last 32 bits are an IPv4 address, checked as that address: IPv4-mapped and NAT64.
pub const BY_IPV4: &[Block] = &[
    Block {
        net: IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0)),
        len: 96,
        what: "IPv4-mapped",
    },
    Block {
        net: IpAddr::V6(Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0)),
        len: 96,
        what: "NAT64",
    },
];

/// The address that a connection to `ip` reaches: an IPv4-mapped or NAT64 address (`BY_IPV4`) is its embedded IPv4
/// address.
pub fn reached(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) if BY_IPV4.iter().any(|b| b.contains(ip)) => {
            let [.., a, b, c, d] = v6.octets();
            IpAddr::V4(Ipv4Addr::new(a, b, c, d))
        }
        _ => ip,
    }
}

/// The block of the address table that holds `ip`, the most specific one; `None` for an address that may be dialled.
pub fn blocked(ip: IpAddr) -> Option<Block> {
    let ip = reached(ip);
    BLOCKS
        .iter()
        .filter(|b| b.contains(ip))
        .max_by_key(|b| b.len)
        .copied()
}

enum Host {
    Name(String),
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

/// The relay that a person or a client names, in a command, the file, an answer, a parameter or a path: its URL; its host
/// with a dot, read as `wss://`, so a word that is no host stays an error; its URL percent-encoded; or the path form of
/// `relay_path`, `wss/nos.lol`. A text with another scheme goes through the URL rules as it is, so `https://host` is
/// refused by its rule. A URL that an event or a relay gives goes through `canonical`.
pub fn reference(input: &str) -> Result<RelayUrl, UrlError> {
    // The spaces that rule R1 removes.
    let text = input.trim_matches(|c: char| c <= ' ');
    if is_encoded(text) {
        let url = String::from_utf8(percent_decode(text)).map_err(|_| UrlError::Scheme)?;
        return canonical(&url);
    }
    if is_path(text) {
        return canonical(&of_relay_path(text).ok_or(UrlError::Scheme)?);
    }
    // RFC 3986 section 3.1. `://` further on is a part of a path or a query.
    let has_scheme = text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    });
    let host = text.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    if has_scheme || !host.contains('.') {
        canonical(text)
    } else {
        canonical(&format!("wss://{text}"))
    }
}

/// Whether `text` says itself that it is a relay: with the scheme `ws` or `wss`, plain, percent-encoded or as the first
/// part of a path. `reference` reads it.
pub fn names_relay(text: &str) -> bool {
    let starts = |scheme: &str| {
        text.get(..scheme.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
    };
    starts("ws://") || starts("wss://") || is_encoded(text) || is_path(text)
}

/// `wss%3A%2F%2Fnos.lol`, with the `:` encoded or not.
fn is_encoded(text: &str) -> bool {
    let after = |scheme: &str| {
        let rest = text
            .get(scheme.len()..)
            .filter(|_| text[..scheme.len()].eq_ignore_ascii_case(scheme))?;
        let rest = rest.strip_prefix(':').or_else(|| {
            rest.get(3..)
                .filter(|_| rest[..3].eq_ignore_ascii_case("%3a"))
        })?;
        rest.get(..6)
            .map(|slashes| slashes.eq_ignore_ascii_case("%2f%2f"))
    };
    [after("wss"), after("ws")].contains(&Some(true))
}

/// `wss/nos.lol`.
fn is_path(text: &str) -> bool {
    text.split_once('/')
        .is_some_and(|(scheme, _)| ["ws", "wss"].iter().any(|s| scheme.eq_ignore_ascii_case(s)))
}

/// Applies URL rules R1 to R11 and returns the canonical form, or the first rule that rejects the URL.
pub fn canonical(input: &str) -> Result<RelayUrl, UrlError> {
    // R1: "spaces" as WHATWG strips them: C0 controls and space.
    let s = input.trim_matches(|c: char| c <= ' ');
    if s.chars().count() > MAX_CHARS {
        return Err(UrlError::TooLong);
    }
    // R2, R3: the scheme stays as given, in lower case.
    let (scheme, rest) = s.split_once("://").ok_or(UrlError::Scheme)?;
    let (tls, default_port) = if scheme.eq_ignore_ascii_case("wss") {
        (true, 443)
    } else if scheme.eq_ignore_ascii_case("ws") {
        (false, 80)
    } else {
        return Err(UrlError::Scheme);
    };
    // The authority ends at the first `/`, `?` or `#`; `\` counts as `/` (WHATWG, special schemes).
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // R8: query and fragment removed.
    let path = tail.split(['?', '#']).next().unwrap_or_default();
    // R5.
    if authority.contains('@') {
        return Err(UrlError::Userinfo);
    }
    let (raw_host, port) = split_port(authority)?;
    // R6.
    let port = port.unwrap_or(default_port);

    let host = parse_host(raw_host)?;
    let (host_text, network, ip) = match host {
        Host::V4(a) => (a.to_string(), Network::Clearnet, Some(IpAddr::V4(a))),
        Host::V6(a) => (format!("[{a}]"), Network::Clearnet, Some(IpAddr::V6(a))),
        Host::Name(name) => {
            let network = network_of(&name)?;
            (name, network, None)
        }
    };
    // R10.
    if host_text == "localhost" {
        return Err(UrlError::Special(Special::Localhost));
    }
    if let Some(block) = ip.and_then(blocked) {
        return Err(UrlError::Special(Special::Address(block)));
    }
    let (path, secret_path) = canonical_path(path);

    let mut url = String::with_capacity(6 + host_text.len() + 6 + path.len());
    url.push_str(if tls { "wss://" } else { "ws://" });
    let host_start = url.len();
    url.push_str(&host_text);
    let host_end = url.len();
    if port != default_port {
        url.push(':');
        url.push_str(&port.to_string());
    }
    url.push_str(&path);
    // R1 again: percent-encoding and punycode can make the URL longer, and the output must pass the rules itself.
    if url.len() > MAX_CHARS {
        return Err(UrlError::TooLong);
    }
    Ok(RelayUrl {
        url,
        network,
        secret_path,
        tls,
        port,
        ip,
        host: (host_start, host_end),
    })
}

/// The host and the port of an authority. An empty port (`h:`) is no port, as in WHATWG.
fn split_port(authority: &str) -> Result<(&str, Option<u16>), UrlError> {
    let (host, port) = if authority.starts_with('[') {
        let close = authority.find(']').ok_or(UrlError::Host(HostError::Ipv6))?;
        let (host, after) = authority.split_at(close + 1);
        match after.strip_prefix(':') {
            Some(port) => (host, port),
            None if after.is_empty() => (host, ""),
            None => return Err(UrlError::Host(HostError::Ipv6)),
        }
    } else {
        authority.split_once(':').unwrap_or((authority, ""))
    };
    if port.is_empty() {
        return Ok((host, None));
    }
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UrlError::Port);
    }
    match port.parse::<u16>() {
        Ok(p) if p != 0 => Ok((host, Some(p))),
        _ => Err(UrlError::Port),
    }
}

/// R4 and the host forms of the dial guard (step 7): the WHATWG host parser for a special scheme.
fn parse_host(raw: &str) -> Result<Host, UrlError> {
    if let Some(inner) = raw.strip_prefix('[') {
        let inner = inner
            .strip_suffix(']')
            .ok_or(UrlError::Host(HostError::Ipv6))?;
        if inner.contains('%') {
            return Err(UrlError::Host(HostError::ZoneId));
        }
        return inner
            .parse::<Ipv6Addr>()
            .map(Host::V6)
            .map_err(|_| UrlError::Host(HostError::Ipv6));
    }
    if raw.is_empty() {
        return Err(UrlError::Host(HostError::Empty));
    }
    // Lower case, IDN to punycode (UTS #46), and no forbidden domain code point (WHATWG).
    let decoded = percent_decode(raw);
    let ascii = idna::domain_to_ascii_cow(&decoded, AsciiDenyList::URL)
        .map_err(|_| UrlError::Host(HostError::Name))?;
    let name = ascii.strip_suffix('.').unwrap_or(&ascii);
    if name.is_empty() || name.split('.').any(str::is_empty) {
        return Err(UrlError::Host(HostError::Empty));
    }
    if ends_in_number(name) {
        return parse_ipv4(name)
            .map(Host::V4)
            .ok_or(UrlError::Host(HostError::Ipv4));
    }
    Ok(Host::Name(name.to_owned()))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let byte = b.get(i..i + 3).and_then(|t| match t {
            [b'%', h, l] => Some((hex_value(*h)? << 4) | hex_value(*l)?),
            _ => None,
        });
        match byte {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.extend(b.get(i));
                i += 1;
            }
        }
    }
    out
}

fn hex_value(c: u8) -> Option<u8> {
    char::from(c)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

/// WHATWG "ends in a number": then the host is an IPv4 address or invalid. `name` has no empty label.
fn ends_in_number(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or_default();
    last.bytes().all(|b| b.is_ascii_digit()) || ipv4_number(last).is_some()
}

/// WHATWG IPv4 parser: 1 to 4 parts, each decimal, octal (leading `0`) or hex (`0x`); the last part fills the rest.
fn parse_ipv4(name: &str) -> Option<Ipv4Addr> {
    let parts = name
        .split('.')
        .map(ipv4_number)
        .collect::<Option<Vec<u64>>>()?;
    let (last, init) = parts.split_last()?;
    if init.len() > 3 || init.iter().any(|&n| n > 255) || *last >= 1u64 << (8 * (4 - init.len())) {
        return None;
    }
    let mut value = *last;
    for (i, n) in init.iter().enumerate() {
        value += n << (8 * (3 - i));
    }
    u32::try_from(value).ok().map(Ipv4Addr::from)
}

fn ipv4_number(part: &str) -> Option<u64> {
    let (digits, radix) = if let Some(hex) = part.strip_prefix("0x") {
        (hex, 16)
    } else if let Some(oct) = part.strip_prefix('0').filter(|o| !o.is_empty()) {
        (oct, 8)
    } else {
        (part, 10)
    };
    if part.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    if digits.is_empty() {
        return Some(0);
    }
    // Too many digits overflows: such a number is over 255 anyway, so the address is invalid.
    u64::from_str_radix(digits, radix).ok()
}

/// R9: the network of a name, and the form of an overlay name.
fn network_of(name: &str) -> Result<Network, UrlError> {
    const BASE32: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    const Z_BASE32: &[u8] = b"ybndrfg8ejkmcpqxot1uwisza345h769";
    let of = |label: Option<&str>, len: usize, alphabet: &[u8]| {
        label.is_some_and(|l| l.len() == len && l.bytes().all(|c| alphabet.contains(&c)))
    };
    let mut labels = name.rsplit('.');
    let (network, valid) = match labels.next() {
        Some("onion") => (Network::Tor, of(labels.next(), 56, BASE32)),
        Some("i2p") => (
            Network::I2p,
            labels.next() == Some("b32") && of(labels.next(), 52, BASE32),
        ),
        Some("loki") => (Network::Loki, of(labels.next(), 52, Z_BASE32)),
        _ => return Ok(Network::Clearnet),
    };
    if valid {
        Ok(network)
    } else {
        Err(UrlError::Overlay(network))
    }
}

/// R7 and R11: dot segments resolved, empty segments dropped, and whether a segment looks like a secret.
fn canonical_path(path: &str) -> (String, bool) {
    let mut segments: Vec<String> = Vec::new();
    for segment in path.split(['/', '\\']) {
        match dots(segment) {
            1 => {}
            2 => {
                segments.pop();
            }
            _ if segment.is_empty() => {}
            _ => segments.push(percent_encode(segment)),
        }
    }
    let secret = segments.iter().any(|s| secret(s));
    let mut out = String::new();
    for s in &segments {
        out.push('/');
        out.push_str(s);
    }
    (out, secret)
}

/// 1 for a `.` segment, 2 for a `..` segment, with `%2e` as a dot (WHATWG); else 0.
fn dots(segment: &str) -> u8 {
    match segment.to_ascii_lowercase().as_str() {
        "." | "%2e" => 1,
        ".." | ".%2e" | "%2e." | "%2e%2e" => 2,
        _ => 0,
    }
}

/// The canonical relay URL `url` inside the path of a route (docs/spec/api.md#relay-path): `wss/example.com/%2D/x` for
/// `wss://example.com/-/x`. A `%` is written `%25`, the brackets of an IPv6 host `%5B` and `%5D`, and a segment that is
/// exactly `-`, which separates a relay from its sub-resource, `%2D`.
// Not a parser: it writes a URL that `canonical` gave.
pub fn relay_path(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let rest = rest.replace('%', "%25");
    let mut segments = rest.split('/');
    let host = segments.next().unwrap_or_default();
    let mut out = format!("{scheme}/{}", host.replace('[', "%5B").replace(']', "%5D"));
    for segment in segments {
        out.push('/');
        out.push_str(if segment == "-" { "%2D" } else { segment });
    }
    out
}

/// The URL that `relay_path` wrote as `path`, for `canonical` to read; `None` when a segment is the separator `-`.
pub fn of_relay_path(path: &str) -> Option<String> {
    let (scheme, rest) = path.split_once('/')?;
    let undone = |segment: &str| match segment {
        "-" => None,
        "%2D" => Some("-".to_owned()),
        other => Some(
            other
                .replace("%5B", "[")
                .replace("%5D", "]")
                .replace("%25", "%"),
        ),
    };
    let segments: Option<Vec<String>> = rest.split('/').map(undone).collect();
    Some(format!("{scheme}://{}", segments?.join("/")))
}

/// `text` as one segment of a path or one value of a query string: every byte but a letter, a digit and `-._~:,` is
/// written `%XX`.
// Not a parser: it writes each byte, and reads nothing of the text.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:,".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The WHATWG path percent-encode set, so that a path has one form: controls, space, `"#<>?^`{}`, non-ASCII.
fn percent_encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        if b <= b' ' || b >= 0x7f || b"\"#<>?^`{}".contains(&b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

/// R11: a run of 32 or more hex characters, single dashes between them allowed (a UUID); a run of 40 or more of
/// base64url or base58 (whose alphabet is inside base64url's); or a whole segment of 20 or more ASCII letters and
/// digits with at least one of each (the `nwc.primal.net` tokens have 30). A run, not the whole segment, for the first
/// two: a token joined to a name (`<npub>:<name>`) is still a token.
pub(crate) fn secret(segment: &str) -> bool {
    let n = segment.len();
    let bytes = segment.as_bytes();
    segment
        .split(|c: char| !c.is_ascii_hexdigit() && c != '-')
        .flat_map(|run| run.split("--"))
        .any(|run| run.bytes().filter(u8::is_ascii_hexdigit).count() >= 32)
        || segment
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .any(|run| run.len() >= 40)
        || (n >= 20
            && bytes.iter().all(u8::is_ascii_alphanumeric)
            && bytes.iter().any(u8::is_ascii_digit)
            && bytes.iter().any(u8::is_ascii_alphabetic))
}
