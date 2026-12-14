//! The ClickHouse URL of `BIGBROTR_CLICKHOUSE_URL` and `BB_TEST_CLICKHOUSE`: `http://[user[:password]@]host[:port][/database]`.
//! The `clickhouse` crate takes the user, the password and the database apart from the address, so they are split here.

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
        let name = match host.strip_prefix('[') {
            Some(literal) => match literal.split_once(']') {
                Some((ip6, after)) if after.is_empty() || after.starts_with(':') => ip6,
                _ => return Err("a bad IPv6 literal"),
            },
            None => host.split_once(':').map_or(host, |(name, _port)| name),
        };
        if name.is_empty() {
            return Err("no host");
        }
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
            origin: format!("http://{host}"),
            host: name.to_owned(),
            user,
            password,
            database: (!path.is_empty()).then(|| path.to_owned()),
        })
    }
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
