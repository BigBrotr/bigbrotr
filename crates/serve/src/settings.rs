//! `[serve]` of `bigbrotr.toml` as typed values (docs/spec/config.md#serve): who may read, from which origins, through
//! which proxies, on which surfaces. The configuration of the binary gives them; this crate reads no TOML.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use bigbrotr_core::url::RelayUrl;

/// The keys of `[serve]`, each with its value or its default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub access: Access,
    /// The origins whose pages may send a token or a cookie, each once.
    pub allowed_origins: Vec<Origin>,
    /// The proxies whose forwarded headers count, besides the `edge` subnet (docs/spec/security.md#public-mode).
    pub trusted_proxies: Vec<Block>,
    /// Never empty; in the order of `Surface::ALL`, each once.
    pub surfaces: Vec<Surface>,
    /// Where clients reach the archive relay.
    pub url: Option<RelayUrl>,
}

impl Settings {
    /// Where clients read the archive relay of this installation; `None` when serve does not open it, or no line says so.
    pub fn relay(&self) -> Option<&RelayUrl> {
        let is_open = self.surfaces.contains(&Surface::Relay);
        self.url.as_ref().filter(|_| is_open)
    }
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            access: Access::Private,
            allowed_origins: Vec::new(),
            trusted_proxies: Vec::new(),
            surfaces: Surface::ALL.to_vec(),
            url: None,
        }
    }
}

// docs/spec/config.md#access-modes.
/// Who may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Every request needs a token.
    Private,
    /// A token is needed for operator resources and credentials only.
    Public,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Private => "private",
            Access::Public => "public",
        }
    }
}

/// A read surface that serve opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Web,
    Api,
    /// The archive relay.
    Relay,
}

impl Surface {
    /// Every surface of this release: the default.
    pub const ALL: [Surface; 3] = [Surface::Web, Surface::Api, Surface::Relay];

    pub fn as_str(self) -> &'static str {
        match self {
            Surface::Web => "web",
            Surface::Api => "api",
            Surface::Relay => "relay",
        }
    }
}

/// An origin as a browser writes it in the `Origin` header: the scheme and the host in lower case, the port only when
/// it is not the one of the scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin(String);

impl Origin {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a text is no origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotAnOrigin {
    /// `*`, also inside a host: one entry names one origin.
    Wildcard,
    Form,
}

impl FromStr for Origin {
    type Err = NotAnOrigin;

    fn from_str(text: &str) -> Result<Origin, NotAnOrigin> {
        if text.contains('*') {
            return Err(NotAnOrigin::Wildcard);
        }
        let text = text.to_ascii_lowercase();
        let (scheme, rest) = text.split_once("://").ok_or(NotAnOrigin::Form)?;
        let default = match scheme {
            "http" => 80,
            "https" => 443,
            _ => return Err(NotAnOrigin::Form),
        };
        // The colon of a port comes after the bracket of an IPv6 address.
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port)),
            _ => (rest, None),
        };
        let host = host_of(host).ok_or(NotAnOrigin::Form)?;
        let port = match port {
            // `u16` also reads a sign, which no browser writes.
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => {
                p.parse().ok().filter(|p| *p != 0).map(Some)
            }
            Some(_) => None,
            None => Some(None),
        };
        let port: Option<u16> = port.ok_or(NotAnOrigin::Form)?;
        Ok(Origin(match port.filter(|p| *p != default) {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        }))
    }
}

/// The host of an origin: a name, an IPv4 address, or an IPv6 address in brackets in its short form.
fn host_of(text: &str) -> Option<String> {
    if let Some(inner) = text.strip_prefix('[') {
        let address: Ipv6Addr = inner.strip_suffix(']')?.parse().ok()?;
        return Some(format!("[{address}]"));
    }
    let label = |l: &str| {
        !l.is_empty()
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    // The last label of a name is no number, so `10.0.0` and `10.0.0.256` are neither a name nor an address.
    let number = text
        .rsplit('.')
        .next()
        .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()));
    let valid = if number {
        text.parse::<Ipv4Addr>().is_ok()
    } else {
        text.split('.').all(label)
    };
    valid.then(|| text.to_owned())
}

/// An address, or a block of addresses in CIDR form with no bit set after its prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    address: IpAddr,
    prefix: u8,
}

/// Why a text is no block of addresses that serve can trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotABlock {
    Form,
    /// The prefix is 0: every address of the family.
    Everyone,
    /// A bit after the prefix is set; the block that holds the address.
    HostBits(Block),
}

impl Block {
    /// The bits of an address of the family of this block.
    fn bits(address: IpAddr) -> (u128, u8) {
        match address {
            IpAddr::V4(a) => (u128::from(u32::from(a)), 32),
            IpAddr::V6(a) => (u128::from(a), 128),
        }
    }

    /// The first address after that of the network, which Docker gives to the gateway when nobody names one.
    pub(crate) fn gateway(&self) -> IpAddr {
        match self.address {
            IpAddr::V4(a) => Ipv4Addr::from(u32::from(a).saturating_add(1)).into(),
            IpAddr::V6(a) => Ipv6Addr::from(u128::from(a).saturating_add(1)).into(),
        }
    }

    pub fn contains(&self, address: IpAddr) -> bool {
        let ((own, size), (other, of)) = (
            Block::bits(self.address),
            Block::bits(address.to_canonical()),
        );
        // The prefix is at least 1, so the shift is less than the size.
        size == of && (own ^ other) >> (size - self.prefix) == 0
    }
}

impl FromStr for Block {
    type Err = NotABlock;

    fn from_str(text: &str) -> Result<Block, NotABlock> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let address: IpAddr = address.parse().map_err(|_| NotABlock::Form)?;
        // The IPv4 address in an IPv6 one is the IPv4 peer: a peer is compared in that form.
        if address != address.to_canonical() {
            return Err(NotABlock::Form);
        }
        let (bits, size) = Block::bits(address);
        let prefix = match prefix {
            None => size,
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => p
                .parse()
                .ok()
                .filter(|p| *p <= size)
                .ok_or(NotABlock::Form)?,
            Some(_) => return Err(NotABlock::Form),
        };
        if prefix == 0 {
            return Err(NotABlock::Everyone);
        }
        let rest = size - prefix;
        let base = bits >> rest << rest;
        if base == bits {
            return Ok(Block { address, prefix });
        }
        let address = match address {
            IpAddr::V4(_) => Ipv4Addr::from(u32::try_from(base).unwrap_or_default()).into(),
            IpAddr::V6(_) => Ipv6Addr::from(base).into(),
        };
        Err(NotABlock::HostBits(Block { address, prefix }))
    }
}

/// The address alone for a block of one address.
impl fmt::Display for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prefix == Block::bits(self.address).1 {
            write!(f, "{}", self.address)
        } else {
            write!(f, "{}/{}", self.address, self.prefix)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: an origin is stored as a browser writes it, and every other text is refused. Source of truth: the
    // serialization of an origin of the HTML standard (scheme, host and a port that is not the default) and the rule
    // of docs/spec/config.md#serve that an entry names one origin.
    #[test]
    fn origins() {
        for (text, want) in [
            ("https://app.example.org", "https://app.example.org"),
            ("HTTPS://App.Example.org:443", "https://app.example.org"),
            ("http://localhost:3000", "http://localhost:3000"),
            ("http://127.0.0.1:80", "http://127.0.0.1"),
            (
                "https://[2001:DB8:0:0::1]:8443",
                "https://[2001:db8::1]:8443",
            ),
            ("https://[2001:db8::1]", "https://[2001:db8::1]"),
        ] {
            assert_eq!(text.parse::<Origin>().unwrap().as_str(), want, "{text}");
        }
        for text in ["*", "https://*.example.org"] {
            assert_eq!(text.parse::<Origin>(), Err(NotAnOrigin::Wildcard), "{text}");
        }
        for text in [
            "",
            "null",
            "app.example.org",
            "ftp://app.example.org",
            "https://",
            "https://:443",
            "https://app.example.org/",
            "https://app.example.org/app",
            "https://user@app.example.org",
            "https://app.example.org:",
            "https://app.example.org:0",
            "https://app.example.org:+1",
            "https://app.example.org:65536",
            "https://app..example.org",
            "https://app example.org",
            "https://10.0.0.256",
            "https://[::1",
            "https://[::g]",
            "https://é.example.org",
        ] {
            assert_eq!(text.parse::<Origin>(), Err(NotAnOrigin::Form), "{text}");
        }
    }

    // Property: a block holds the addresses of its prefix and no other, an IPv4 peer in its IPv6 form too; a block of
    // every address, host bits and any other text are refused. Source of truth: the CIDR notation of RFC 4632,
    // section 3.1, and of RFC 4291, section 2.3.
    #[test]
    fn blocks() {
        let block = |text: &str| {
            text.parse::<Block>()
                .unwrap_or_else(|e| panic!("{text}: {e:?}"))
        };
        for (text, inside, outside) in [
            ("10.0.0.5", "10.0.0.5", "10.0.0.6"),
            ("172.20.0.0/16", "172.20.255.255", "172.21.0.0"),
            ("10.0.0.0/7", "::ffff:11.255.255.255", "12.0.0.0"),
            ("2001:db8::/32", "2001:db8:ffff::1", "2001:db9::"),
            ("::1", "::1", "::2"),
            ("fe00::/8", "fe12::", "10.0.0.5"),
        ] {
            assert_eq!(block(text).to_string(), text);
            assert!(block(text).contains(inside.parse().unwrap()), "{text}");
            assert!(!block(text).contains(outside.parse().unwrap()), "{text}");
        }
        assert_eq!(block("10.0.0.5/32").to_string(), "10.0.0.5");
        for text in ["0.0.0.0/0", "::/0", "10.0.0.5/0"] {
            assert_eq!(text.parse::<Block>(), Err(NotABlock::Everyone), "{text}");
        }
        for (text, want) in [
            ("10.0.0.5/8", "10.0.0.0/8"),
            ("2001:db8::1/64", "2001:db8::/64"),
        ] {
            assert_eq!(text.parse::<Block>(), Err(NotABlock::HostBits(block(want))));
        }
        for text in [
            "",
            "proxy",
            "10.0.0",
            "10.0.0.0/33",
            "10.0.0.0/+8",
            "10.0.0.0/",
            "::1/129",
            "10.0.0.5:80",
            "::ffff:10.0.0.5",
        ] {
            assert_eq!(text.parse::<Block>(), Err(NotABlock::Form), "{text}");
        }
    }
}
