//! The address of a client (docs/spec/security.md#public-mode, "The one trust rule"). It keys the quotas of the
//! anonymous readers, and it decides nothing about access.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::{HeaderMap, HeaderName, header};

use crate::settings::Block;

const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// The peers whose forwarded headers count.
#[derive(Clone, Debug, Default)]
pub struct Trust {
    /// The network of the proxy service, `BIGBROTR_EDGE_SUBNET`. Its gateway is no proxy: the userland proxy of Docker
    /// forwards a published port from that address, so a stranger can have it.
    pub edge: Option<Block>,
    /// `[serve] trusted_proxies`.
    pub proxies: Vec<Block>,
}

/// Where a request comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Client {
    /// The IPv4 address, or the /64 of the IPv6 address: a network gives one of its machines a /64.
    pub(crate) address: IpAddr,
    /// It came through a trusted proxy over HTTPS.
    pub(crate) is_https: bool,
}

impl Trust {
    fn trusts(&self, peer: IpAddr) -> bool {
        let edge = |edge: &Block| edge.contains(peer) && edge.gateway() != peer;
        self.edge.as_ref().is_some_and(edge) || self.proxies.iter().any(|p| p.contains(peer))
    }

    /// The client of a request from `peer`: the peer itself, or the rightmost address of the forwarded header that is
    /// no trusted peer. What stands left of it is the word of a stranger.
    pub(crate) fn client(&self, peer: IpAddr, headers: &HeaderMap) -> Client {
        let peer = peer.to_canonical();
        if !self.trusts(peer) {
            return Client {
                address: network(peer),
                is_https: false,
            };
        }
        let mut address = peer;
        for hop in hops(headers).into_iter().rev() {
            // A hop that names no address says that the proxy before it did not know its peer: the last known one stays.
            let Some(hop) = hop else { break };
            address = hop;
            if !self.trusts(hop) {
                break;
            }
        }
        Client {
            address: network(address),
            is_https: is_https(headers),
        }
    }
}

fn network(address: IpAddr) -> IpAddr {
    block(address, 64)
}

/// The site of a client: its IPv4 address, or the /48 of its IPv6 address. One customer of a provider can have a /48:
/// 65,536 networks.
pub(super) fn site(address: IpAddr) -> IpAddr {
    block(address, 48)
}

/// An IPv4 address, or the first `bits` of an IPv6 address.
fn block(address: IpAddr, bits: u32) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(a) => {
            let rest = 128 - bits;
            Ipv6Addr::from(u128::from(a) >> rest << rest).into()
        }
    }
}

/// The addresses that the proxies wrote, in their order. `X-Forwarded-For` before `Forwarded`: the proxy of the release
/// writes the first one and passes the second one on as the client sent it.
fn hops(headers: &HeaderMap) -> Vec<Option<IpAddr>> {
    let xff = elements(headers, &FORWARDED_FOR);
    if !xff.is_empty() {
        return xff.into_iter().map(address).collect();
    }
    let forwarded = elements(headers, &header::FORWARDED).into_iter();
    forwarded
        .map(|element| parameter(element, "for").and_then(address))
        .collect()
}

fn is_https(headers: &HeaderMap) -> bool {
    let last = elements(headers, &FORWARDED_PROTO).pop();
    let proto = last.or_else(|| {
        let element = elements(headers, &header::FORWARDED).pop()?;
        parameter(element, "proto")
    });
    proto.is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// The elements of every line of the list `name`, in their order (RFC 9110, 5.3). A line that is no text is one element
/// that says nothing.
fn elements<'h>(headers: &'h HeaderMap, name: &HeaderName) -> Vec<&'h str> {
    let lines = headers.get_all(name).iter();
    lines
        .flat_map(|line| line.to_str().unwrap_or_default().split(','))
        .map(str::trim)
        .collect()
}

/// The value of `name` in an element of `Forwarded` (RFC 7239, 4), without its quotes.
fn parameter<'e>(element: &'e str, name: &str) -> Option<&'e str> {
    let mut pairs = element.split(';').filter_map(|pair| pair.split_once('='));
    let (_, value) = pairs.find(|(key, _)| key.trim().eq_ignore_ascii_case(name))?;
    Some(value.trim().trim_matches('"'))
}

/// An address, also with a port and with the brackets of IPv6.
fn address(text: &str) -> Option<IpAddr> {
    let bare = || text.parse().ok();
    let with_port = || text.parse().ok().map(|a: SocketAddr| a.ip());
    let in_brackets = || text.strip_prefix('[')?.strip_suffix(']')?.parse().ok();
    let address: Option<IpAddr> = bare().or_else(with_port).or_else(in_brackets);
    address.map(|a| a.to_canonical())
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn trust() -> Trust {
        Trust {
            edge: Some("172.31.255.0/28".parse().unwrap()),
            proxies: vec![
                "10.0.0.5".parse().unwrap(),
                "2001:db8:1::/48".parse().unwrap(),
            ],
        }
    }

    fn client(peer: &str, lines: &[(&'static str, &str)]) -> Client {
        let mut headers = HeaderMap::new();
        for (name, value) in lines {
            headers.append(*name, HeaderValue::from_str(value).unwrap());
        }
        trust().client(peer.parse().unwrap(), &headers)
    }

    // Property: the forwarded headers count from a trusted peer alone, and then the key is the rightmost address that is
    // no trusted peer, whatever a client wrote left of it, in each form that the two headers have. An address of IPv6 is
    // its /64, and one of IPv4 inside IPv6 is the one of IPv4. Source of truth: docs/spec/security.md#public-mode, and
    // the forms of RFC 7239, 4 and 6.
    #[test]
    fn one_trust_rule() {
        let xff = "x-forwarded-for";
        for (peer, lines, key) in [
            // no trusted peer: a stranger, and the gateway of `edge`
            ("203.0.113.9", &[(xff, "198.51.100.7")][..], "203.0.113.9"),
            ("172.31.255.1", &[(xff, "198.51.100.7")], "172.31.255.1"),
            ("172.31.255.16", &[(xff, "198.51.100.7")], "172.31.255.16"),
            (
                "203.0.113.9",
                &[("forwarded", "for=198.51.100.7")],
                "203.0.113.9",
            ),
            // the proxy of `edge`, and one of the file
            ("172.31.255.2", &[(xff, "198.51.100.7")], "198.51.100.7"),
            (
                "::ffff:172.31.255.2",
                &[(xff, "198.51.100.7")],
                "198.51.100.7",
            ),
            ("10.0.0.5", &[(xff, "198.51.100.7")], "198.51.100.7"),
            ("2001:db8:1:2::3", &[(xff, "198.51.100.7")], "198.51.100.7"),
            ("172.31.255.2", &[], "172.31.255.2"),
            // what the client wrote before the proxy added its peer, in one line and in two
            (
                "172.31.255.2",
                &[(xff, "192.0.2.1, 198.51.100.7")],
                "198.51.100.7",
            ),
            (
                "172.31.255.2",
                &[(xff, "192.0.2.1"), (xff, "198.51.100.7")],
                "198.51.100.7",
            ),
            // two proxies of ours: the gateway is no proxy inside the header either
            (
                "172.31.255.2",
                &[(xff, "192.0.2.1, 198.51.100.7, 10.0.0.5")],
                "198.51.100.7",
            ),
            (
                "10.0.0.5",
                &[(xff, "198.51.100.7, 172.31.255.1")],
                "172.31.255.1",
            ),
            (
                "10.0.0.5",
                &[(xff, "172.31.255.2, 172.31.255.3")],
                "172.31.255.2",
            ),
            // a hop that names no address: the last known one
            (
                "172.31.255.2",
                &[(xff, "198.51.100.7, unknown")],
                "172.31.255.2",
            ),
            ("172.31.255.2", &[(xff, "198.51.100.7,")], "172.31.255.2"),
            (
                "10.0.0.5",
                &[(xff, "198.51.100.7, _x, 172.31.255.2")],
                "172.31.255.2",
            ),
            // the forms
            ("10.0.0.5", &[(xff, "198.51.100.7:4711")], "198.51.100.7"),
            ("10.0.0.5", &[(xff, "2001:db8:9:8:7::1")], "2001:db8:9:8::"),
            (
                "10.0.0.5",
                &[(xff, "[2001:db8:9:8:7::1]:4711")],
                "2001:db8:9:8::",
            ),
            (
                "10.0.0.5",
                &[(
                    "forwarded",
                    "for=192.0.2.1, For=\"[2001:db8:9:8:7::1]\";proto=https",
                )],
                "2001:db8:9:8::",
            ),
            (
                "10.0.0.5",
                &[("forwarded", "proto=https;for=\"198.51.100.7:4711\"")],
                "198.51.100.7",
            ),
            ("10.0.0.5", &[("forwarded", "for=_hidden")], "10.0.0.5"),
            // the header that the proxy does not write is the word of the client
            (
                "172.31.255.2",
                &[("forwarded", "for=192.0.2.1"), (xff, "198.51.100.7")],
                "198.51.100.7",
            ),
            ("2001:db8:9:8:7::1", &[], "2001:db8:9:8::"),
        ] {
            let address: IpAddr = key.parse().unwrap();
            assert_eq!(client(peer, lines).address, address, "{peer} {lines:?}");
        }
    }

    // Property: a request came over HTTPS only when a trusted peer says so, by the last word of the header. Source of
    // truth: docs/spec/api.md#access ("`Secure` when the request came through a trusted proxy over HTTPS").
    #[test]
    fn https_by_a_trusted_peer() {
        let proto = "x-forwarded-proto";
        for (peer, lines, is_https) in [
            ("172.31.255.2", &[(proto, "https")][..], true),
            ("172.31.255.2", &[(proto, "http")], false),
            ("172.31.255.2", &[(proto, "https, http")], false),
            (
                "172.31.255.2",
                &[("forwarded", "for=192.0.2.1;proto=HTTPS")],
                true,
            ),
            (
                "172.31.255.2",
                &[(proto, "http"), ("forwarded", "proto=https")],
                false,
            ),
            ("172.31.255.2", &[], false),
            ("172.31.255.1", &[(proto, "https")], false),
            ("203.0.113.9", &[(proto, "https")], false),
        ] {
            assert_eq!(client(peer, lines).is_https, is_https, "{peer} {lines:?}");
        }
    }
}
