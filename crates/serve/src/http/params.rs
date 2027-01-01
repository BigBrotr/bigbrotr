//! The parameters of a request (docs/spec/api.md#query-encoding).

use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use bigbrotr_core::doc::{DEFAULT_LIMIT, ProblemField};
use bigbrotr_core::filter::{Filter, MAX_LIMIT};
use bigbrotr_core::near::near;
use bigbrotr_core::time::{Date, End};
use bigbrotr_core::url::{RelayUrl, reference};
use bigbrotr_query::meta::MAX_BODY;
use bigbrotr_query::{ReadError, invalid};
use serde::de::value::{Error as WordError, StrDeserializer};
use serde::de::{DeserializeOwned, IntoDeserializer};
use serde_json::{Map, Value};

use super::problem::Problem;

/// A body has the time of a head to arrive (docs/spec/security.md#hostile-reader).
const BODY_TIME: Duration = Duration::from_secs(10);

/// A handler takes each one by its name, then calls `done`: a name that
/// it did not take and each value that was refused are `400 invalid-filter`, all of them in one answer.
pub struct Params {
    pairs: Vec<(String, String)>,
    /// A whole filter of NIP-01 as its JSON: the body of a request, or a word of a command.
    filter: Option<Vec<u8>>,
    /// The names that the route takes.
    known: Vec<String>,
    errors: Vec<ProblemField>,
}

impl<S: Sync> FromRequestParts<S> for Params {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Params, Problem> {
        Params::of(parts)
    }
}

impl Params {
    fn of(parts: &Parts) -> Result<Params, Problem> {
        let pairs = pairs(parts.uri.query().unwrap_or_default())?;
        Ok(Params::given(pairs))
    }

    /// The same of parameters that were read before.
    pub(crate) fn given(pairs: Vec<(String, String)>) -> Params {
        Params {
            pairs,
            filter: None,
            known: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub(crate) fn with_filter(self, json: Option<Vec<u8>>) -> Params {
        Params {
            filter: json,
            ..self
        }
    }

    /// The whole filter, where the reader gave one.
    pub(crate) fn filter(&mut self) -> Option<Filter> {
        let filter: Result<Map<String, Value>, _> = serde_json::from_slice(&self.filter.take()?);
        let wrong = || {
            ProblemField::new(
                "",
                "it is not one JSON object, a filter of NIP-01".to_owned(),
            )
        };
        let filter = filter.map_err(|_| vec![wrong()]);
        let filter = filter.and_then(|filter| Filter::nostr(&filter));
        filter.map_err(|wrong| self.errors.extend(wrong)).ok()
    }

    /// The value of `name` as `read` reads it.
    pub fn one<T>(
        &mut self,
        name: &str,
        read: impl FnOnce(&str) -> Result<T, String>,
    ) -> Option<T> {
        let values = self.take(name);
        let value = match values.as_slice() {
            [] => return None,
            [value] => read(value).map_err(|reason| ProblemField::of(name, value, &reason)),
            _ => Err(ProblemField::new(name, "it is given twice".to_owned())),
        };
        self.kept(value)
    }

    /// Each value of `name`, which can stand more than once.
    pub(crate) fn all(&mut self, name: &str) -> Vec<String> {
        self.take(name)
    }

    /// The values of the list `name`: with commas, repeated, or both. An empty list is the parameter left out.
    pub fn list<T>(&mut self, name: &str, read: impl Fn(&str) -> Result<T, String>) -> Vec<T> {
        let values = self.take(name);
        let of = |v: &str| read(v).map_err(|reason| ProblemField::of(name, v, &reason));
        let values = values.iter().flat_map(|v| v.split(',')).map(of).collect();
        self.kept(values).unwrap_or_default()
    }

    /// `since` and `until`, or `month` in place of both; `read` gives each end of a value.
    pub fn range<T>(
        &mut self,
        read: impl Fn(&str, End) -> Result<T, String>,
    ) -> (Option<T>, Option<T>) {
        self.apart("month", &["since", "until"]);
        let month = self.one("month", |text| {
            Date::parse_month(text).ok_or("not a month 2026-11")?;
            Ok((read(text, End::First)?, read(text, End::Last)?))
        });
        let since = self.one("since", |text| read(text, End::First));
        let until = self.one("until", |text| read(text, End::Last));
        match month {
            Some((first, last)) => (Some(first), Some(last)),
            None => (since, until),
        }
    }

    /// Refuses `name` for its place, whatever its value.
    pub fn refuse(&mut self, name: &str, reason: &str) {
        self.errors.push(ProblemField::new(name, reason.to_owned()));
    }

    /// Refuses each of `others` that stands beside `name`.
    pub fn apart(&mut self, name: &str, others: &[&str]) {
        if self.has(name) {
            let beside: Vec<&str> = others.iter().copied().filter(|o| self.has(o)).collect();
            for other in beside {
                self.refuse(other, &format!("it cannot stand beside {name}"));
            }
        }
    }

    /// Whether the request has `name`, before a handler takes it.
    pub fn has(&self, name: &str) -> bool {
        self.pairs.iter().any(|(n, _)| n == name)
    }

    /// The values of `name`, before a handler takes them.
    pub(crate) fn values(&self, name: &str) -> Vec<&str> {
        let of_name = self.pairs.iter().filter(|(n, _)| n == name);
        of_name.map(|(_, value)| value.as_str()).collect()
    }

    /// `limit` and `cursor`.
    pub fn page(&mut self) -> Page {
        self.page_of(0, MAX_LIMIT)
    }

    /// The same where a page has from `least` to `most` items.
    pub fn page_of(&mut self, least: u16, most: u16) -> Page {
        let limit = self.one("limit", |text| {
            let digits = text.bytes().all(|b| b.is_ascii_digit());
            let limit = text.parse().ok();
            let limit = limit.filter(|n| digits && (least..=most).contains(n));
            limit.ok_or_else(|| format!("not a number from 1 to {most}"))
        });
        Page {
            limit: limit.unwrap_or(DEFAULT_LIMIT),
            cursor: self.one("cursor", |text| Ok(text.to_owned())),
        }
    }

    /// The names that were looked for so far.
    pub(crate) fn known(&self) -> &[String] {
        &self.known
    }

    /// Ends the reading of the parameters: the refusal of every one that was not taken or not read.
    pub fn done(self) -> Result<(), Problem> {
        Ok(self.read()?)
    }

    /// `done` for a page that keeps its form beside what is wrong.
    pub fn read(self) -> Result<(), ReadError> {
        let Params {
            pairs,
            known,
            mut errors,
            ..
        } = self;
        for (name, _) in pairs {
            if !errors.iter().any(|e| e.field == name) {
                let mut reason = "there is no such parameter here".to_owned();
                if let Some(meant) = near(&name, known.iter().map(String::as_str)) {
                    reason += &format!("; did you mean {meant}?");
                }
                errors.push(ProblemField::new(&name, reason));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(invalid(errors))
        }
    }

    fn take(&mut self, name: &str) -> Vec<String> {
        self.known.push(name.to_owned());
        let taken = self.pairs.extract_if(.., |(n, _)| n == name);
        taken.map(|(_, value)| value).collect()
    }

    fn kept<T>(&mut self, value: Result<T, ProblemField>) -> Option<T> {
        value.map_err(|refused| self.errors.push(refused)).ok()
    }
}

/// The page that a list is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub limit: u16,
    cursor: Option<String>,
}

impl Default for Page {
    /// The first page of a request that names none.
    fn default() -> Page {
        Page {
            limit: DEFAULT_LIMIT,
            cursor: None,
        }
    }
}

impl Page {
    /// The `next` of the page before.
    pub fn after(&self) -> Option<&str> {
        self.cursor.as_deref()
    }
}

/// A part of the path that is not in the form of its route is `400 invalid-filter` on the name of its place.
pub fn part<T>(
    name: &str,
    text: &str,
    read: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, Problem> {
    read(text).map_err(|reason| invalid(vec![ProblemField::of(name, text, &reason)]).into())
}

/// A word of a closed set, as the documents write it.
pub fn word<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    let words: StrDeserializer<'_, WordError> = text.into_deserializer();
    T::deserialize(words).map_err(|e| {
        // serde names the value before the words that it takes: only these are for the reader.
        let e = e.to_string();
        let words = e.rsplit_once("expected ").map_or("a word", |(_, w)| w);
        format!("not {}", words.replace('`', ""))
    })
}

/// A number of `T`, written with digits alone.
pub fn number<T: std::str::FromStr>(text: &str) -> Result<T, String> {
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    let number = text.parse().ok().filter(|_| digits);
    number.ok_or_else(|| "not a whole number in its range".to_owned())
}

/// A relay in any of its forms.
pub fn relay(text: &str) -> Result<RelayUrl, String> {
    reference(text).map_err(|e| format!("not a relay, as nos.lol or wss://nos.lol: {e}"))
}

/// `400 invalid-filter` on one parameter.
pub(crate) fn refused(field: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(field, reason.to_owned())])
}

/// The body of a request, whole. A length over the limit is refused before a byte of the body is read.
pub(crate) async fn read(headers: &HeaderMap, body: Body) -> Result<Bytes, Problem> {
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
pub(crate) fn decode(text: &str) -> Option<String> {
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

    // Property: a query string is decoded once, and what is no encoding of UTF-8 is refused on its name, never repaired.
    // Source of truth: RFC 3986, 2.1, and `application/x-www-form-urlencoded`.
    #[test]
    fn the_pairs_of_a_query() {
        let of = |query| pairs(query).unwrap();
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            of("tag=t%3Dcaff%C3%A8+e&&tag=x"),
            [pair("tag", "t=caffè e"), pair("tag", "x")]
        );
        assert_eq!(of("kind"), [pair("kind", "")]);
        for (query, field) in [("tag=%FF", "tag"), ("tag=100%", "tag"), ("%FF=1", "")] {
            match pairs(query) {
                Err(ReadError::InvalidFilter { errors }) => assert_eq!(errors[0].field, field),
                other => panic!("{query}: {other:?}"),
            }
        }
    }
}
