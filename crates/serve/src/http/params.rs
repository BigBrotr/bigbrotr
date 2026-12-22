//! The parameters of a request (docs/spec/api.md#query-encoding). A filter has one parser, `query::Filter::parse`: the
//! parameters of a `GET` become the JSON object that a `POST` sends as its body, so both ask the same question.

use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequest, Request};
use axum::http::{Method, StatusCode, header};
use bigbrotr_core::doc::ProblemField;
use bigbrotr_query::{Cursor, Filter, ReadError};
use serde_json::Value;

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
        let filter = if parts.method == Method::POST {
            if let Some((name, _)) = pairs.first() {
                return Err(refused(name, "a field of the body, not a parameter").into());
            }
            Filter::parse(&read(&parts.headers, body).await?)?
        } else {
            Filter::parse(filter_json(&pairs).as_bytes())?
        };
        Ok(Asked { filter, cursor })
    }
}

/// `400 invalid-filter` on one parameter.
fn refused(field: &str, reason: &str) -> ReadError {
    ReadError::InvalidFilter {
        status: 400,
        errors: vec![ProblemField::new(field, reason.to_owned())],
    }
}

/// The body of a request, whole. A length over the limit is refused before a byte of the body is read.
async fn read(headers: &axum::http::HeaderMap, body: Body) -> Result<Bytes, Problem> {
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

/// The JSON object of the filter that `pairs` ask for. A list parameter given again adds its values; another one given
/// again is written twice, and `Filter::parse` refuses it as it refuses a repeated key of a body.
fn filter_json(pairs: &[(String, String)]) -> String {
    let mut fields: Vec<(&str, Value)> = Vec::new();
    for (name, value) in pairs {
        let values: Option<Vec<Value>> = match name.as_str() {
            "ids" | "authors" => Some(value.split(',').map(Value::from).collect()),
            "kinds" => Some(value.split(',').map(number).collect()),
            // Never split: a coordinate and a tag value can hold a comma.
            "addresses" => Some(vec![Value::from(value.as_str())]),
            tag if tag.starts_with('#') => Some(vec![Value::from(value.as_str())]),
            _ => None,
        };
        let Some(values) = values else {
            let value = match name.as_str() {
                "since" | "until" | "limit" => number(value),
                _ => Value::from(value.as_str()),
            };
            fields.push((name, value));
            continue;
        };
        match fields.iter_mut().find(|(n, _)| *n == name.as_str()) {
            Some((_, Value::Array(list))) => list.extend(values),
            _ => fields.push((name, Value::Array(values))),
        }
    }
    let fields: Vec<String> = fields
        .into_iter()
        .map(|(name, value)| format!("{}:{value}", Value::from(name)))
        .collect();
    format!("{{{}}}", fields.join(","))
}

/// Decimal digits as a number; any other text as itself, which `Filter::parse` refuses with its reason.
fn number(text: &str) -> Value {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| text.parse::<u64>().ok())
        .flatten()
        .map_or_else(|| Value::from(text), Value::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(query: &str) -> Result<Filter, ReadError> {
        Filter::parse(filter_json(&pairs(query)?).as_bytes())
    }

    fn errors(query: &str) -> Vec<(String, String)> {
        match parsed(query) {
            Err(ReadError::InvalidFilter {
                status: 400,
                errors,
            }) => errors.into_iter().map(|e| (e.field, e.reason)).collect(),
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
                &format!("addresses=30023:{a}:x,y&addresses=30023:{a}:"),
                format!(r#"{{"addresses":["30023:{a}:x,y","30023:{a}:"]}}"#),
            ),
            (
                "relay=wss://example.com/a&order=arrival",
                r#"{"relay":"wss://example.com/a","order":"arrival"}"#.to_owned(),
            ),
        ] {
            let expected = Filter::parse(json.as_bytes()).unwrap_or_else(|e| panic!("{json}: {e}"));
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
            ("limit=1&limit=2", "limit"),
            ("since=1&since=1", "since"),
            ("limit=-1", "limit"),
            ("limit=501", "limit"),
            ("limit=%2B5", "limit"),
            ("since=1e3", "since"),
            ("since=99999999999999999999", "since"),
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
