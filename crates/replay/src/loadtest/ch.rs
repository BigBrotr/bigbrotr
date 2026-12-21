//! The harness's own ClickHouse client: plain HTTP/1.0 over a std socket, one request per connection. It shares no
//! code with the store, so a fault of the product's client cannot hide in the measures that judge it.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// A ClickHouse HTTP endpoint and its user.
#[derive(Clone, Debug)]
pub struct Ch {
    addr: String,
    user: String,
    password: String,
}

/// A query or an answer may take this long: a completeness join of row 0 after the third phase of the read load
/// reads 1.44 G rows, and with its sides on disk a join of 0.72 G rows took 9.7 min (#2023).
const ANSWER_WAIT: Duration = Duration::from_secs(3600);

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

impl Ch {
    /// `http://user:password@host:port`, with or without a path, which is ignored: each query names its database.
    pub fn parse(url: &str) -> io::Result<Ch> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| invalid(format!("{url}: not an http:// URL")))?;
        let authority = rest.split('/').next().unwrap_or(rest);
        let (userinfo, addr) = authority
            .rsplit_once('@')
            .ok_or_else(|| invalid(format!("{url}: no user")))?;
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        Ok(Ch {
            addr: addr.to_owned(),
            user: user.to_owned(),
            password: password.to_owned(),
        })
    }

    /// The answer of `sql` as text; `sql` names its output format, else ClickHouse answers in TSV.
    pub fn query(&self, sql: &str) -> io::Result<String> {
        let body = self.request("", sql.as_bytes())?;
        String::from_utf8(body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// The answer of `sql` as bytes: a Parquet file, for one.
    pub fn query_bytes(&self, sql: &str) -> io::Result<Vec<u8>> {
        self.request("", sql.as_bytes())
    }

    /// The first value of the answer as a number; an empty answer is 0.
    pub fn number(&self, sql: &str) -> io::Result<f64> {
        let text = self.query(sql)?;
        let first = text.split(['\t', '\n']).next().unwrap_or("").trim();
        if first.is_empty() || first == "\\N" || first == "nan" {
            return Ok(0.0);
        }
        first.parse().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, format!("not a number: {first}"))
        })
    }

    /// Runs `sql`, an `INSERT … FORMAT …`, with `data` as its rows.
    pub fn insert(&self, sql: &str, data: &[u8]) -> io::Result<()> {
        self.request(&format!("?query={}", encode(sql)), data)
            .map(drop)
    }

    fn request(&self, query: &str, body: &[u8]) -> io::Result<Vec<u8>> {
        let mut tcp = TcpStream::connect(&self.addr)?;
        tcp.set_read_timeout(Some(ANSWER_WAIT))?;
        let head = format!(
            "POST /{query} HTTP/1.0\r\nHost: {}\r\nX-ClickHouse-User: {}\r\nX-ClickHouse-Key: {}\r\n\
             Content-Length: {}\r\n\r\n",
            self.addr,
            self.user,
            self.password,
            body.len()
        );
        tcp.write_all(head.as_bytes())?;
        tcp.write_all(body)?;
        let mut answer = Vec::new();
        tcp.read_to_end(&mut answer)?;
        let split = answer
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no HTTP head"))?;
        let status = answer
            .split(|b| *b == b' ')
            .nth(1)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("")
            .to_owned();
        let body = answer.split_off(split + 4);
        if status != "200" {
            let text = String::from_utf8_lossy(&body);
            return Err(io::Error::other(format!(
                "ClickHouse {status}: {}",
                text.trim()
            )));
        }
        Ok(body)
    }
}

/// Percent-encoding of a query parameter: every byte but the unreserved ones of RFC 3986.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
