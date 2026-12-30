//! The parameters of a request (docs/spec/api.md#query-encoding). A filter has one parser, that of the
//! query core: `Filter::of_parameters` for a `GET`, `Filter::parse` for the JSON body of a `POST`. A route that asks no
//! filter takes `Params`.

use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use bigbrotr_core::doc::{GroupBy, ProblemField};
use bigbrotr_core::near::near;
use bigbrotr_core::time::{Date, End};
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::{RelayUrl, reference};
use bigbrotr_query::filter::{DEFAULT_LIMIT, MAX_LIMIT};
use bigbrotr_query::meta::MAX_BODY;
use bigbrotr_query::{Cursor, Filter, ReadError};
use serde::de::value::{Error as WordError, StrDeserializer};
use serde::de::{DeserializeOwned, IntoDeserializer};

use super::problem::Problem;

/// A body has the time of a head to arrive (docs/spec/security.md#hostile-reader).
const BODY_TIME: Duration = Duration::from_secs(10);

/// The filter of a request, from the parameters of a `GET` or the JSON body of a `POST`, and the position of its page.
/// The cursor is a parameter in both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub filter: Filter,
    pub cursor: Option<Cursor>,
}

impl Asked {
    /// The filter and the position of the parameters of a `GET`.
    pub(crate) fn of_parameters(
        mut pairs: Vec<(String, String)>,
        now_ms: i64,
    ) -> Result<Asked, ReadError> {
        let cursor = take_cursor(&mut pairs)?;
        let filter = Filter::of_parameters(&pairs, now_ms)?;
        Ok(Asked { filter, cursor })
    }
}

fn take_cursor(pairs: &mut Vec<(String, String)>) -> Result<Option<Cursor>, ReadError> {
    let cursors: Vec<String> = pairs
        .extract_if(.., |(name, _)| name == "cursor")
        .map(|(_, value)| value)
        .collect();
    match cursors.as_slice() {
        [] => Ok(None),
        [text] => Cursor::parse(text).map(Some),
        _ => Err(refused("cursor", "it is given twice")),
    }
}

impl<S: Send + Sync> FromRequest<S> for Asked {
    type Rejection = Problem;

    async fn from_request(request: Request, _: &S) -> Result<Asked, Problem> {
        let (parts, body) = request.into_parts();
        let mut pairs = pairs(parts.uri.query().unwrap_or_default())?;
        let now_ms = unix_ms(SystemTime::now());
        if parts.method != Method::POST {
            return Ok(Asked::of_parameters(pairs, now_ms)?);
        }
        let cursor = take_cursor(&mut pairs)?;
        if !pairs.is_empty() {
            let reason = "it is a field of the body, not a parameter";
            let errors = pairs.iter();
            let errors = errors.map(|(name, _)| ProblemField::new(name, reason.to_owned()));
            let errors = errors.collect();
            return Err(ReadError::InvalidFilter { errors }.into());
        }
        // The front has read it, so it is in memory and under its limit.
        let body = to_bytes(body, MAX_BODY).await;
        let filter = Filter::parse(&body.map_err(|_| Problem::body_too_large())?, now_ms)?;
        Ok(Asked { filter, cursor })
    }
}

/// The filter of a count, which has no order and no page (docs/spec/api.md#query-encoding), and its groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counted {
    pub filter: Filter,
    pub by: Option<GroupBy>,
}

/// What only a list takes. A count that left out the bounds of the arrival in silence would be of other events.
const OF_A_LIST: [&str; 5] = ["sort", "arrived_since", "arrived_until", "cursor", "with"];

impl<S: Sync> FromRequestParts<S> for Counted {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Counted, Problem> {
        let mut p = Params::of(parts)?;
        let by = p.one("by", word);
        let names = p.pairs.iter().map(|(name, _)| name);
        let of_a_list = names.filter(|name| OF_A_LIST.contains(&name.as_str()));
        p.errors
            .extend(of_a_list.map(|name| {
                ProblemField::new(name, "it is not a parameter of a count".to_owned())
            }));
        if !p.errors.is_empty() {
            return Err(ReadError::InvalidFilter { errors: p.errors }.into());
        }
        let now_ms = unix_ms(SystemTime::now());
        let filter = Filter::of_parameters(&p.pairs, now_ms)?;
        Ok(Counted { filter, by })
    }
}

/// The parameters of a route that asks no filter. A handler takes each one by its name, then calls `done`: a name that
/// it did not take and each value that was refused are `400 invalid-filter`, all of them in one answer.
pub struct Params {
    asked: AsFile,
    pairs: Vec<(String, String)>,
    /// The names that the route takes.
    known: Vec<String>,
    errors: Vec<ProblemField>,
}

/// A request that a file can answer: its path and its parameters, as they were given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AsFile {
    pub(super) path: String,
    pub(super) given: Vec<(String, String)>,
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
        let asked = AsFile {
            path: parts.uri.path().to_owned(),
            given: pairs.clone(),
        };
        Ok(Params {
            asked,
            ..Params::given(pairs)
        })
    }

    /// The same of parameters that were read before.
    pub(crate) fn given(pairs: Vec<(String, String)>) -> Params {
        Params {
            asked: AsFile::default(),
            pairs,
            known: Vec::new(),
            errors: Vec::new(),
        }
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
            file: None,
        }
    }

    /// `limit`, `cursor`, and the `format=csv` of a list that is a file too.
    pub fn page_or_file(&mut self) -> Page {
        let is_file = self.one("format", |text| match text {
            "csv" => Ok(()),
            _ => Err("not csv: with no format the answer is JSON".to_owned()),
        });
        Page {
            file: is_file.map(|()| self.asked.clone()),
            ..self.page()
        }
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
            Err(ReadError::InvalidFilter { errors })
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
    /// The request, where it asks for the page as a file.
    pub(super) file: Option<AsFile>,
}

impl Default for Page {
    /// The first page of a request that names none.
    fn default() -> Page {
        Page {
            limit: DEFAULT_LIMIT,
            cursor: None,
            file: None,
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
    read(text).map_err(|reason| {
        let errors = vec![ProblemField::of(name, text, &reason)];
        ReadError::InvalidFilter { errors }.into()
    })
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
pub(super) fn refused(field: &str, reason: &str) -> ReadError {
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
            ("since=all", "since"),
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
