//! The configuration of the installation (docs/spec/web.md#config), for its operator: the keys that this serve loaded,
//! what they became, what an anonymous reader can open, and how to change them. The page changes nothing.

use std::fmt::Write;
use std::sync::Arc;

use askama::Template;
use axum::Extension;
use axum::extract::State;
use bigbrotr_core::doc::{AccessMode, IndexRoute, RouteAccess};
use bigbrotr_query::config::{ConfigDoc, RoleHashes, Threshold};
use serde_json::Value;

use super::blocks::{Source, Title};
use super::fmt;
use super::head::Context;
use super::html::Html;
use super::page::{Page, Place};
use crate::http::params::Params;
use crate::http::{App, Limits, Listed, Problem};

pub(super) const PATH: &str = "/config";
const JSON: &str = "/v1/config";
/// The items of a list of the file in its row; the document has them all.
const ITEMS: usize = 12;

/// It takes no place among the reads of ClickHouse: it answers also while their queue is full.
pub(super) async fn config(
    State(app): State<Arc<App>>,
    context: Context,
    Extension(Listed(routes)): Extension<Listed>,
    p: Params,
) -> Result<Html, Problem> {
    p.done()?;
    let doc = app.installation.config().await?;
    let anonymous = Anonymous::new(&app, &doc, &routes);
    let hash = app.installation.config_hash();
    let agent = app.installation.user_agent();
    Ok(Html::of(&ConfigPage::new(
        context, &doc, hash, agent, anonymous,
    )))
}

/// What a reader with no token can open, or could in `public` mode.
struct Anonymous {
    is_public: bool,
    /// The resources of this build that a public installation gives to everybody, and those that it keeps.
    open: Vec<String>,
    closed: Vec<String>,
    limits: Limits,
    /// `[collect] marked`, when the file has the key.
    marked: Option<String>,
    /// `[serve] surfaces` has `relay`.
    relay: bool,
    contact: Option<String>,
}

impl Anonymous {
    fn new(app: &App, doc: &ConfigDoc, routes: &[IndexRoute]) -> Anonymous {
        let about = &app.installation.about;
        let of = |access: RouteAccess| {
            let routes = routes.iter().filter(|route| route.access == access);
            let mut paths: Vec<String> = routes.map(|route| route.path.clone()).collect();
            paths.dedup();
            paths
        };
        let value = |key: &str| {
            doc.loaded
                .values
                .iter()
                .find(|v| v.key == key)
                .map(|v| &v.value)
        };
        let surfaces = value("serve.surfaces").and_then(Value::as_array);
        Anonymous {
            is_public: about.access_mode == AccessMode::Public,
            open: of(RouteAccess::Public),
            closed: of(RouteAccess::Ops),
            limits: app.limits(),
            marked: value("collect.marked")
                .and_then(Value::as_str)
                .map(str::to_owned),
            relay: surfaces.is_some_and(|list| list.iter().any(|s| s == "relay")),
            contact: about.contact.clone(),
        }
    }

    fn mode(&self) -> &'static str {
        if self.is_public { "public" } else { "private" }
    }

    fn seconds(&self) -> Html {
        let time = self.limits.anonymous_budget.max_time.as_millis();
        fmt::limit(u64::try_from(time).unwrap_or(u64::MAX))
    }
}

#[derive(Template)]
#[template(path = "config.html")]
struct ConfigPage<'a> {
    page: Page,
    title: Html,
    doc: &'a ConfigDoc,
    hash: &'a str,
    /// The hash of each role that says one.
    roles: Vec<(&'static str, String)>,
    anonymous: Anonymous,
    values: Vec<(&'a str, Option<String>)>,
    agent: &'a str,
    source: Html,
}

impl<'a> ConfigPage<'a> {
    fn new(
        context: Context,
        doc: &'a ConfigDoc,
        hash: &'a str,
        agent: &'a str,
        anonymous: Anonymous,
    ) -> ConfigPage<'a> {
        let facts = [
            Html::text("read-only"),
            Html::text("the file that this installation runs with, and what follows from it"),
        ];
        let values = doc.loaded.values.iter();
        let json = context.json(JSON.to_owned());
        ConfigPage {
            page: Page {
                title: "Configuration".to_owned(),
                context,
                as_of_ms: Some(doc.as_of_ms),
                place: Some(Place::Config),
                json: json.iter().cloned().collect(),
                cli: Some("bigbrotr config check".to_owned()),
                ..Page::default()
            },
            title: Title {
                kind: "Configuration".to_owned(),
                json: json.clone(),
                facts: facts.into(),
                ..Title::default()
            }
            .into(),
            doc,
            hash: hash.get(..12).unwrap_or(hash),
            roles: roles(&doc.config_loaded),
            anonymous,
            values: values
                .map(|v| {
                    (
                        v.key.as_str(),
                        (!v.value.is_null()).then(|| written(&v.value)),
                    )
                })
                .collect(),
            agent,
            source: Source {
                json,
                ..Source::new(&["bigbrotr.config/1"], doc.as_of_ms)
            }
            .into(),
        }
    }

    /// Free space at which something stops.
    fn free(&self, at: &Threshold) -> Html {
        match at {
            Threshold::Bytes(n) => fmt::bytes(*n),
            Threshold::Percent(p) => fmt::quantity(&p.to_string(), "%"),
        }
    }

    fn helpers(&self) -> u64 {
        let memory = &self.doc.loaded.memory;
        memory.fixed_bytes.saturating_sub(memory.tor_bytes)
    }

    fn history(&self) -> &'static str {
        match self.doc.loaded.history_from.as_str() {
            "all" => "every event that a relay gives",
            "none" => "no relay is asked for its past",
            _ => "events from this day on, by created_at",
        }
    }

    fn kinds(&self) -> String {
        let kinds = self.doc.loaded.filters.live_only.iter();
        kinds.map(u16::to_string).collect::<Vec<_>>().join(", ")
    }
}

/// The roles that say what they loaded.
fn roles(hashes: &RoleHashes) -> Vec<(&'static str, String)> {
    let all = [
        ("collect", &hashes.collect),
        ("census", &hashes.census),
        ("serve", &hashes.serve),
        ("maintain", &hashes.maintain),
    ];
    let said = all.into_iter().filter_map(|(role, hash)| {
        let hash = hash.as_deref()?;
        Some((role, hash.get(..12).unwrap_or(hash).to_owned()))
    });
    said.collect()
}

/// A value as the file writes it: `["clearnet", "tor"]`, `{ 7 = "lean" }`.
fn written(value: &Value) -> String {
    let list = |items: Vec<String>, open: &str, close: &str| {
        let more = items.len().saturating_sub(ITEMS);
        let mut text = items.into_iter().take(ITEMS).collect::<Vec<_>>().join(", ");
        if more > 0 {
            let _ = write!(text, ", and {} more", fmt::count(fmt::Whole::whole(&more)));
        }
        format!("{open}{text}{close}")
    };
    match value {
        Value::Array(items) => list(items.iter().map(written).collect(), "[", "]"),
        Value::Object(table) if table.is_empty() => "{}".to_owned(),
        Value::Object(table) => {
            let pairs = table.iter().map(|(k, v)| format!("{k} = {}", written(v)));
            list(pairs.collect(), "{ ", " }")
        }
        one => fmt::visible(&one.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // Property: a value stands as `bigbrotr.toml` writes it, and a long list says how much of it is left out. Source of
    // truth: by hand, in TOML.
    #[test]
    fn a_value_is_written_as_in_the_file() {
        for (value, text) in [
            (json!("16GB"), "\"16GB\""),
            (json!(["clearnet", "tor"]), "[\"clearnet\", \"tor\"]"),
            (json!([]), "[]"),
            (json!({}), "{}"),
            (
                json!({"7": "lean", "encrypted": "skip"}),
                "{ 7 = \"lean\", encrypted = \"skip\" }",
            ),
            (json!(false), "false"),
            (json!(1882), "1882"),
        ] {
            assert_eq!(written(&value), text);
        }
        let many: Vec<u32> = (0..1482).collect();
        assert_eq!(
            written(&json!(many)),
            "[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, and 1,470 more]"
        );
    }
}
