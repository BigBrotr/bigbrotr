//! The ClickHouse URL of `BIGBROTR_CLICKHOUSE_URL` and `BB_TEST_CLICKHOUSE`: `http://[user[:password]@]host[:port][/database]`.
//! The `clickhouse` crate takes the user, the password and the database apart from the address, so they are split here.

use std::net::{Ipv4Addr, Ipv6Addr};

use tokio_postgres::config::Host;

/// The parts of a ClickHouse URL. `Debug` is not derived: the password must never reach a log.
#[derive(Clone)]
pub(crate) struct ClickHouseUrl {
    /// `http://host:port`, without user, password or path.
    pub(crate) origin: String,
    /// The host of the origin, without port; an IPv6 literal without its brackets.
    pub(crate) host: String,
    pub(crate) user: String,
    pub(crate) password: String,
    /// The path without its `/`; `None` is the default database of the user.
    pub(crate) database: Option<String>,
}

impl ClickHouseUrl {
    /// The reason is a fixed text: it never repeats the URL, which can hold a password.
    pub(crate) fn parse(url: &str) -> Result<Self, &'static str> {
        let Some((scheme, rest)) = url.split_once("://") else {
            return Err("no scheme");
        };
        if scheme != "http" {
            // Plain HTTP on the internal network of the host (Cargo.toml: no TLS feature).
            return Err("the scheme is not http");
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (userinfo, host) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        let host_text = host;
        let host = checked_host(host)?;
        let (user, password) = match userinfo {
            Some(u) => {
                let (user, password) = u.split_once(':').unwrap_or((u, ""));
                (decode(user)?, decode(password)?)
            }
            None => ("default".to_owned(), String::new()),
        };
        let path = path
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        if path.contains('/') {
            return Err("the path is more than a database name");
        }
        Ok(Self {
            origin: format!("http://{host_text}"),
            host,
            user,
            password,
            database: (!path.is_empty()).then(|| path.to_owned()),
        })
    }
}

/// The host of `host[:port]` or `[ipv6][:port]`, as the client reads it. The `clickhouse` client reads the origin with
/// the WHATWG URL parser of the `url` crate, which decodes percent escapes, drops tabs and newlines, maps Unicode dots
/// and letters, ends the host at `?`, `#` and `\`, and reads a host that ends in a number as an IPv4 address in
/// decimal, hex or octal parts. The dial guard gets `host` and resolves it as a name (docs/spec/collect.md#dial-guard),
/// so each host that the WHATWG parse could read in another way is refused: a name is ASCII letters, digits, `-`, `_`
/// and `.`, with no punycode label; a name that ends in a number is a dotted quad; an IPv6 literal is in brackets,
/// written back in its short form.
fn checked_host(authority: &str) -> Result<String, &'static str> {
    let (host, port) = match authority.strip_prefix('[') {
        Some(literal) => {
            let Some((ip6, after)) = literal.split_once(']') else {
                return Err("a bad IPv6 literal");
            };
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':').ok_or("a bad IPv6 literal")?),
            };
            let ip6 = ip6.parse::<Ipv6Addr>().map_err(|_| "a bad IPv6 literal")?;
            (ip6.to_string(), port)
        }
        None => {
            let (name, port) = match authority.split_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (authority, None),
            };
            (checked_name(name)?, port)
        }
    };
    // The WHATWG parse refuses a port that is not a decimal number up to 65535.
    if port.is_some_and(|p| !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err()) {
        return Err("a bad port");
    }
    Ok(host)
}

/// A host name or a dotted quad, in lower case, as the WHATWG parse reads it; else the reason to refuse it.
fn checked_name(name: &str) -> Result<String, &'static str> {
    if name.is_empty() {
        return Err("no host");
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("a host with a character that is not a letter, a digit, -, _ or a dot");
    }
    let name = name.to_ascii_lowercase();
    // The WHATWG "ends in a number" check: the last label, after one trailing dot, is digits or `0x` and hex digits.
    let last = name
        .strip_suffix('.')
        .unwrap_or(&name)
        .rsplit('.')
        .next()
        .unwrap_or("");
    let number = (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
    if number {
        return match name.parse::<Ipv4Addr>() {
            Ok(ip4) => Ok(ip4.to_string()),
            Err(_) => Err("a host that ends in a number but is no dotted quad"),
        };
    }
    if name.split('.').any(|label| label.starts_with("xn--")) {
        // The WHATWG parse decodes and checks a punycode label and refuses a bad one; this parser does not decode.
        return Err("a punycode label in the host");
    }
    Ok(name)
}

/// What the URL of an engine says of its installation, decoded as the client reads it, so as an engine or a client
/// repeats it in an error: the user, each host and the database, and apart the password. Nothing of a text that is no
/// such URL.
pub fn engine_names(url: &str) -> (Vec<String>, Option<String>) {
    if let Ok(url) = ClickHouseUrl::parse(url) {
        let names = [url.user, url.host].into_iter().chain(url.database);
        return (names.collect(), Some(url.password));
    }
    let Ok(config) = url.parse::<tokio_postgres::Config>() else {
        return (Vec::new(), None);
    };
    let hosts = config.get_hosts().iter().map(|host| match host {
        Host::Tcp(name) => name.clone(),
        Host::Unix(folder) => folder.display().to_string(),
    });
    let addresses = config.get_hostaddrs().iter().map(ToString::to_string);
    let login = [config.get_user(), config.get_dbname()];
    let login = login.into_iter().flatten().map(str::to_owned);
    let password = config.get_password();
    (
        hosts.chain(addresses).chain(login).collect(),
        password.map(|p| String::from_utf8_lossy(p).into_owned()),
    )
}

/// Percent-decoding of the user and the password (RFC 3986, 2.1).
fn decode(s: &str) -> Result<String, &'static str> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = bytes.next().and_then(|c| char::from(c).to_digit(16));
            let lo = bytes.next().and_then(|c| char::from(c).to_digit(16));
            let (Some(hi), Some(lo)) = (hi, lo) else {
                return Err("a bad percent escape");
            };
            out.push(u8::try_from(hi * 16 + lo).map_err(|_| "a bad percent escape")?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|_| "a user or password that is not UTF-8")
}

#[cfg(test)]
mod tests {
    use super::ClickHouseUrl;

    // Property: each part lands in its field; source of truth: RFC 3986 read by hand.
    #[test]
    fn parts() {
        let u = ClickHouseUrl::parse("http://bigbrotr:p%40ss@127.0.0.1:18123/t_1_2").unwrap();
        assert_eq!(u.origin, "http://127.0.0.1:18123");
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!((u.user.as_str(), u.password.as_str()), ("bigbrotr", "p@ss"));
        assert_eq!(u.database.as_deref(), Some("t_1_2"));

        let u = ClickHouseUrl::parse("http://[::1]:8123").unwrap();
        assert_eq!(
            (u.origin.as_str(), u.host.as_str()),
            ("http://[::1]:8123", "::1")
        );

        let u = ClickHouseUrl::parse("http://clickhouse:8123/").unwrap();
        assert_eq!(u.host, "clickhouse");
        assert_eq!(
            (u.user.as_str(), u.password.as_str(), u.database),
            ("default", "", None)
        );

        let u = ClickHouseUrl::parse("http://admin@clickhouse:8123/bigbrotr?x=1").unwrap();
        assert_eq!(
            (u.user.as_str(), u.database.as_deref()),
            ("admin", Some("bigbrotr"))
        );
    }

    #[test]
    fn refused() {
        for bad in [
            "clickhouse:8123",
            "https://h:1",
            "http://u@/db",
            "http://:8123/db",
            "http://[::1",
            "http://[::1]8123",
            "http://[]:8123",
            "http://h/a/b",
            "http://u:%4@h",
            "http://u:%ff@h",
        ] {
            assert!(ClickHouseUrl::parse(bad).is_err(), "{bad}");
        }
    }
}
