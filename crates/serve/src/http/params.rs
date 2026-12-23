//! The parameters of a request (docs/spec/api.md#query-encoding). A filter has one parser, that of the
//! query core: `Filter::of_parameters` for a `GET`, `Filter::parse` for the JSON body of a `POST`.

use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, Method, StatusCode, header};
use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::unix_ms;
use bigbrotr_query::{Cursor, Filter, ReadError};

use super::problem::Problem;

/// The largest body of a request (docs/spec/security.md#input-limits).
const MAX_BODY: usize = 64 * 1024;
/// A body has the time of a head to arrive (docs/spec/security.md#hostile-reader).
const BODY_TIME: Duration = Duration::from_secs(10);

/// The filter of a request, from the parameters of a `GET` or the JSON body of a `POST`, and the position of its page.
/// The cursor is a parameter in both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub filter: Filter,
    pub cursor: Option<Cursor>,
}

impl<S: Send + Sync> FromRequest<S> for Asked {
    type Rejection = Problem;

    async fn from_request(request: Request, _: &S) -> Result<Asked, Problem> {
        let (parts, body) = request.into_parts();
        let mut pairs = pairs(parts.uri.query().unwrap_or_default())?;
        let cursors: Vec<String> = pairs
            .extract_if(.., |(name, _)| name == "cursor")
            .map(|(_, value)| value)
            .collect();
        let cursor = match cursors.as_slice() {
            [] => None,
            [text] => Some(Cursor::parse(text)?),
            _ => return Err(refused("cursor", "given twice").into()),
        };
        let now_ms = unix_ms(SystemTime::now());
        let filter = if parts.method == Method::POST {
            if let Some((name, _)) = pairs.first() {
                return Err(refused(name, "a field of the body, not a parameter").into());
            }
            // The front has read it, so it is in memory and under its limit.
            let body = to_bytes(body, MAX_BODY).await;
            Filter::parse(&body.map_err(|_| Problem::body_too_large())?, now_ms)?
        } else {
            Filter::of_parameters(&pairs, now_ms)?
        };
        Ok(Asked { filter, cursor })
    }
}

/// `400 invalid-filter` on one parameter.
fn refused(field: &str, reason: &str) -> ReadError {
    ReadError::InvalidFilter {
        errors: vec![ProblemField::new(field, reason.to_owned())],
    }
}

/// The body of a request, whole. A length over the limit is refused before a byte of the body is read.
pub(super) async fn read(headers: &HeaderMap, body: Body) -> Result<Bytes, Problem> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if length.is_some_and(|n| n > MAX_BODY) {
        return Err(Problem::body_too_large());
    }
    match tokio::time::timeout(BODY_TIME, to_bytes(body, MAX_BODY)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        // The limit, or a connection that ended in the middle: nobody reads the answer to the second.
        Ok(Err(_)) => Err(Problem::body_too_large()),
        Err(_) => Err(Problem::http(
            StatusCode::REQUEST_TIMEOUT,
            "the body did not arrive in 10 s",
        )),
    }
}

/// The parameters of a raw query string, in their order, decoded once. Bytes that are no UTF-8 and a `%` without two
/// hex digits are refused: a decoder that replaces them asks another question than the reader did.
pub fn pairs(query: &str) -> Result<Vec<(String, String)>, ReadError> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name =
                decode(name).ok_or_else(|| refused("", "a parameter name is not encoded UTF-8"))?;
            let value = decode(value).ok_or_else(|| refused(&name, "not encoded UTF-8"))?;
            Ok((name, value))
        })
        .collect()
}

/// `application/x-www-form-urlencoded`: `+` is a space, `%` and two hex digits are a byte.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                u8::try_from(digit()? * 16 + digit()?).ok()?
            }
            other => other,
        });
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-01T10:00:00Z.
    const NOW_MS: i64 = 1_796_119_200_000;

    fn parsed(query: &str) -> Result<Filter, ReadError> {
        Filter::of_parameters(&pairs(query)?, NOW_MS)
    }

    fn errors(query: &str) -> Vec<(String, String)> {
        match parsed(query) {
            Err(ReadError::InvalidFilter { errors }) => {
                errors.into_iter().map(|e| (e.field, e.reason)).collect()
            }
            other => panic!("{query}: {other:?}"),
        }
    }

    // Property: the parameters of a GET give the filter of the JSON object that asks the same.
    // Source of truth: the rules of docs/spec/api.md#query-encoding (comma lists, tag values that are never split, an
    // empty value), each beside the NIP-01 object written by hand.
    #[test]
    fn get_equals_json() {
        let a = "1".repeat(64);
        let b = "2".repeat(64);
        for (query, json) in [
            ("", "{}".to_owned()),
            ("kinds=1,30023", r#"{"kinds":[1,30023]}"#.to_owned()),
            ("kinds=1&kinds=30023", r#"{"kinds":[1,30023]}"#.to_owned()),
            (
                &format!("authors={a},{b}&limit=0"),
                format!(r#"{{"authors":["{a}","{b}"],"limit":0}}"#),
            ),
            ("%23t=a&%23t=b", r##"{"#t":["a","b"]}"##.to_owned()),
            (
                "%23r=wss://x.example/a,b",
                r##"{"#r":["wss://x.example/a,b"]}"##.to_owned(),
            ),
            ("%23d=", r##"{"#d":[""]}"##.to_owned()),
            ("%23d", r##"{"#d":[""]}"##.to_owned()),
            (
                "%23t=caff%C3%A8+e+%22x%22%5C&since=5&until=18446744073709551615",
                r##"{"#t":["caffè e \"x\"\\"],"since":5,"until":18446744073709551615}"##.to_owned(),
            ),
            (
                &format!("coordinates=30023:{a}:x,y&coordinates=30023:{a}:"),
                format!(r#"{{"coordinates":["30023:{a}:x,y","30023:{a}:"]}}"#),
            ),
            (
                "relay=wss://example.com/a&sort=arrived_ms",
                r#"{"relay":"wss://example.com/a","sort":"arrived_ms"}"#.to_owned(),
            ),
            // 2026-11 in the seconds of `date -u -d <time> +%s`
            (
                "month=2026-11",
                r#"{"since":1793491200,"until":1796083199}"#.to_owned(),
            ),
            (
                "since=2026-11-01&until=2026-11-30",
                r#"{"since":1793491200,"until":1796083199}"#.to_owned(),
            ),
            // a span stays as written: the walk counts it back from its first page
            ("since=24h", r#"{"since":"24h"}"#.to_owned()),
        ] {
            let expected =
                Filter::parse(json.as_bytes(), NOW_MS).unwrap_or_else(|e| panic!("{json}: {e}"));
            assert_eq!(parsed(query).unwrap(), expected, "{query}");
        }
    }

    // Property: a parameter that is unknown, repeated, or whose value the encoding or the field refuses is an error
    // on its name, never ignored and never repaired. Source of truth: "Unknown parameters are an error, not ignored"
    // (docs/spec/api.md#query-encoding) and RFC 3986, 2.1 (a `%` and two hex digits).
    #[test]
    fn refused_parameters() {
        for (query, field) in [
            ("foo=1", "foo"),
            ("addresses=x", "addresses"),
            ("order=created", "order"),
            ("limit=1&limit=2", "limit"),
            ("since=1&since=1", "since"),
            ("limit=-1", "limit"),
            ("limit=501", "limit"),
            ("limit=%2B5", "limit"),
            ("since=1e3", "since"),
            ("since=99999999999999999999", "since"),
            ("since=-1", "since"),
            ("since=", "since"),
            ("since=2026-11-28T14:03:11%2B02:00", "since"),
            ("since=now", "since"),
            ("month=2026-11-28", "month"),
            ("month=2026-11&until=2026-12", "month"),
            ("kinds=", "kinds"),
            ("kinds=1,,2", "kinds"),
            ("kinds=65536", "kinds"),
            ("ids=xyz", "ids"),
            ("%23t=%FF", "#t"),
            ("%23t=100%", "#t"),
            ("%23t=%4", "#t"),
            ("%23t=%zz", "#t"),
            ("%FF=1", ""),
            ("%23tt=x", "#tt"),
        ] {
            let errors = errors(query);
            assert_eq!(errors.len(), 1, "{query}: {errors:?}");
            assert_eq!(errors[0].0, field, "{query}: {errors:?}");
        }
    }
}
