//! The HTTP side of a relay: the request head, read before the WebSocket upgrade, and the answers to a request
//! that is not an upgrade, the NIP-11 GET (docs/spec/code.md#replay). Its own parser, like `wire`: nothing of `net`.

use tokio::io::{AsyncRead, AsyncReadExt};

/// The longest request head replay reads; a longer one gets no answer.
const HEAD_MAX: usize = 16 << 10;

/// One HTTP request a relay received: a WebSocket upgrade or another request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    /// The request target as sent, the query included.
    pub path: String,
    /// Each header in the order sent, the name in lower case.
    pub headers: Vec<(String, String)>,
}

impl HttpRequest {
    /// The value of the first header of the name, given in lower case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn is_upgrade(&self) -> bool {
        self.header("upgrade")
            .is_some_and(|u| u.eq_ignore_ascii_case("websocket"))
    }

    /// A NIP-11 GET: the `Accept` header names `application/nostr+json`.
    pub(crate) fn wants_nip11(&self) -> bool {
        self.method == "GET"
            && self
                .header("accept")
                .is_some_and(|a| a.contains("application/nostr+json"))
    }

    /// The path without the query.
    pub(crate) fn route(&self) -> &str {
        self.path.split('?').next().unwrap_or_default()
    }
}

/// Reads the request head. Returns every byte read, the head first, for the WebSocket handshake that reads it again,
/// and the parsed request; `None` for a closed socket, a head over `HEAD_MAX` or one that does not parse.
pub(crate) async fn read_head<R: AsyncRead + Unpin>(rd: &mut R) -> Option<(Vec<u8>, HttpRequest)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let request = parse(&buf[..end])?;
            return Some((buf, request));
        }
        if buf.len() > HEAD_MAX {
            return None;
        }
        let n = rd.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn parse(head: &[u8]) -> Option<HttpRequest> {
    let head = std::str::from_utf8(head).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect::<Option<_>>()?;
    Some(HttpRequest {
        method,
        path,
        headers,
    })
}

/// A whole answer; the connection closes after it.
pub(crate) fn answer(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    // The reason phrase is optional (RFC 9112, 4); these are the statuses replay sends.
    let reason = match status {
        200 => "OK",
        302 => "Found",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "",
    };
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    ));
    [out.as_bytes(), body].concat()
}

pub(crate) fn not_found() -> Vec<u8> {
    answer(404, &[], b"")
}

/// The 503 of a `Hostile::LimitConn` proxy to a GET: no `Retry-After`.
pub(crate) fn unavailable() -> Vec<u8> {
    answer(503, &[], b"")
}

/// `date_s`: the Unix seconds of its `Date`.
pub(crate) fn document(doc: &serde_json::Value, date_s: Option<u64>) -> Vec<u8> {
    let date = date_s.map(date);
    let mut headers = vec![
        ("content-type", "application/nostr+json"),
        ("access-control-allow-origin", "*"),
    ];
    headers.extend(date.as_deref().map(|date| ("date", date)));
    answer(200, &headers, doc.to_string().as_bytes())
}

/// `unix_s` as an HTTP date (RFC 9110, 5.6.7): `Sun, 06 Nov 1994 08:49:37 GMT`.
fn date(unix_s: u64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (days, s) = (unix_s / 86_400, unix_s % 86_400);
    let weekday = WEEKDAYS[usize::try_from(days % 7).unwrap_or(0)];
    let leap =
        |year: u64| year.is_multiple_of(4) && !year.is_multiple_of(100) || year.is_multiple_of(400);
    let (mut year, mut day) = (1970, days);
    while day >= 365 + u64::from(leap(year)) {
        day -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 0;
    for (i, length) in [
        31,
        28 + u64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
    .into_iter()
    .enumerate()
    {
        month = i;
        if day < length {
            break;
        }
        day -= length;
    }
    let (h, m, s) = (s / 3_600, s / 60 % 60, s % 60);
    let (day, month) = (day + 1, MONTHS[month]);
    format!("{weekday}, {day:02} {month} {year} {h:02}:{m:02}:{s:02} GMT")
}

pub(crate) fn redirect(location: &str) -> Vec<u8> {
    answer(302, &[("location", location)], b"")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a date names its second, also on a leap day and at the ends of a year. Source of truth: the example of
    // RFC 9110, 5.6.7, and `date -u -d @<n>`.
    #[test]
    fn http_date() {
        for (unix_s, text) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
            (1_709_164_800, "Thu, 29 Feb 2024 00:00:00 GMT"),
            (1_798_761_599, "Thu, 31 Dec 2026 23:59:59 GMT"),
        ] {
            assert_eq!(date(unix_s), text);
        }
    }
}
