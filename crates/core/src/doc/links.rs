//! The paths inside a document (docs/spec/api.md#documents): the request that gives it again, and what stands beside it.
//! They are written from the question that was read, so a command and a route give the same ones.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::DEFAULT_LIMIT;
use crate::url::escape;

/// The longest path of a request with its parameters, in bytes (docs/spec/security.md#input-limits, start value).
pub const MAX_TARGET: usize = 8 * 1024;

/// The path of a document that always has one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfLink {
    /// The path of the document.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: String,
}

/// The paths of a document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Links {
    /// The path that asks for this document again. Null where no path does: the filter came in a body or makes a path
    /// over 8 KiB, or the document names a relay whose path you may not see.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: Option<String>,
}

/// The paths of a statistics document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatsLinks {
    /// The path that asks for this document again: with `as_of`, so with the same numbers, for a question that is kept per
    /// insert day. Null for a relay whose path you may not see.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: Option<String>,
    /// How the question is counted.
    pub methods: String,
}

/// A path of `/v1` with its parameters, in the order in which they are given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link(String);

impl Link {
    pub fn to(path: impl Into<String>) -> Link {
        Link(path.into())
    }

    /// The parameter `name`. The values of a list are one text with commas.
    #[must_use]
    pub fn with(mut self, name: &str, value: &str) -> Link {
        self.0.push(if self.0.contains('?') { '&' } else { '?' });
        self.0.push_str(&escape(name));
        self.0.push('=');
        self.0.push_str(&escape(value));
        self
    }

    /// The parameter `name` with a word of a closed list, a number, or a list of them.
    #[must_use]
    pub fn word(self, name: &str, value: &impl Serialize) -> Link {
        let value = serde_json::to_value(value).unwrap_or_default();
        self.with(name, &text(&value))
    }

    /// Each parameter of `fields`: a text, a number, or a list of them.
    #[must_use]
    pub fn fields(self, fields: &BTreeMap<&'static str, Value>) -> Link {
        fields
            .iter()
            .fold(self, |link, (name, value)| link.with(name, &text(value)))
    }

    /// The page of at most `limit` items after the cursor `after`.
    #[must_use]
    pub fn page(mut self, limit: usize, after: Option<&str>) -> Link {
        if limit != usize::from(DEFAULT_LIMIT) {
            self = self.with("limit", &limit.to_string());
        }
        match after {
            Some(cursor) => self.with("cursor", cursor),
            None => self,
        }
    }

    /// The path; `None` for one that is too long for a request.
    pub fn path(self) -> Option<String> {
        Some(self.0).filter(|path| path.len() <= MAX_TARGET)
    }
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Link> for Links {
    fn from(link: Link) -> Links {
        Links { self_: link.path() }
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(values) => values.iter().map(text).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a value stands in the path so that a query string gives it back, a list with its commas, and a path over
    // the limit of a request is none. Source of truth: RFC 3986 (the characters that a query holds as they are) and the
    // limit of docs/spec/security.md#input-limits.
    #[test]
    fn parameters_of_a_path() {
        let fields = BTreeMap::from([
            ("kinds", serde_json::json!([1, 7])),
            ("relay", serde_json::json!("wss://relay.example/a&b")),
        ]);
        let link = Link::to("/v1/events").with("#t", "a b").fields(&fields);
        assert_eq!(
            link.clone().page(100, None).path().unwrap(),
            "/v1/events?%23t=a%20b&kinds=1,7&relay=wss:%2F%2Frelay.example%2Fa%26b"
        );
        let page = Link::to("/v1/relays").page(2, Some("eyJ"));
        assert_eq!(page.path().unwrap(), "/v1/relays?limit=2&cursor=eyJ");
        let of = |n: usize| Link::to("/v1/events").with("%", &"a".repeat(n)).path();
        let most = MAX_TARGET - "/v1/events?%25=".len();
        assert_eq!(of(most).unwrap().len(), MAX_TARGET);
        assert_eq!(of(most + 1), None);
    }
}
