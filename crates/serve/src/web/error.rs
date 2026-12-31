//! The page of a problem (docs/spec/api.md#errors, docs/spec/web.md#states): what happened, why, what to do, and the
//! same answer as JSON. It reads the status alone, which is in PostgreSQL, so it is there when ClickHouse is not.

use askama::Template;
use axum::http::Uri;
use bigbrotr_core::doc::{ProblemDoc, Sought, StatusDoc};
use bigbrotr_core::service::Service;
use bigbrotr_query::status::roles::ENGINE_DOWN;

use super::address::Address;
use super::blocks::{Title, is_for_host, refused};
use super::fmt::{self, To};
use super::head::Context;
use super::html::Html;
use super::page::Page;
use crate::http::{App, params};

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    page: Page,
    title: Html,
    /// The name of the type, `not-found`.
    kind: &'a str,
    doc: &'a ProblemDoc,
    /// The values of the address that cannot be read; `None` for another problem.
    refused: Option<Html>,
    /// The ways forward that this reader can take.
    ways: Vec<&'a String>,
    /// ClickHouse is the engine that does not answer, so what PostgreSQL has does.
    is_record_away: bool,
    /// A time before which it had stopped answering.
    before: Option<Html>,
    json: String,
}

impl ErrorPage<'_> {
    /// Whether a token can open what this address names. A reader without one gets the same words for an id that nothing
    /// has (docs/spec/api.md#without-a-token).
    fn needs_token(&self) -> bool {
        matches!(self.kind, "token-required" | "restricted-kind")
            || self.doc.what == Some(Sought::Event)
    }
}

/// The time at which maintain said that ClickHouse does not answer. The rule fires when that has held for 60 s
/// (docs/spec/flow.md#alerts), so the engine had stopped before it; while maintain does not run nobody knows whether it has
/// answered since.
fn known_away(status: &StatusDoc) -> Option<i64> {
    let runs = status.roles.maintain.as_ref()?.state.runs();
    let mut firing = status.alerts.iter().flatten().filter(|_| runs);
    Some(firing.find(|alert| alert.name == ENGINE_DOWN)?.since_ms)
}

/// The page of `doc` for the address `uri`, in `context`. Input that the problem echoes is text here as in the JSON.
pub(crate) async fn page(app: &App, doc: &ProblemDoc, uri: &Uri, mut context: Context) -> Html {
    let is_record_away = doc.engine.as_deref() == Some(Service::Clickhouse.name());
    let status = match is_record_away || context.reader.is_ops() {
        true => app.installation.status().await.ok(),
        false => None,
    };
    let before = status.as_ref().filter(|_| is_record_away);
    let before = before.and_then(known_away);
    context.verdict = status
        .filter(|_| context.reader.is_ops())
        .map(|status| status.verdict);
    let kind = doc
        .kind
        .rsplit_once('#')
        .map_or(doc.kind.as_str(), |(_, name)| name);
    let facts = vec![code("HTTP", &doc.status.to_string()), code("type", kind)];
    let given = params::pairs(uri.query().unwrap_or_default()).unwrap_or_default();
    let refused =
        (!doc.errors.is_empty()).then(|| refused(uri.path(), &Address::of(&given), &doc.errors));
    let is_ops = context.reader.is_ops();
    let ways = doc.fix.iter().filter(|way| is_ops || !is_for_host(way));
    let json = serde_json::to_string_pretty(doc).unwrap_or_default();
    Html::of(&ErrorPage {
        page: Page {
            title: doc.title.clone(),
            context,
            ..Page::default()
        },
        title: Title {
            kind: doc.title.clone(),
            facts,
            ..Title::default()
        }
        .into(),
        kind,
        doc,
        refused,
        ways: ways.collect(),
        is_record_away,
        before: before.map(|ms| fmt::instant(ms, To::Minute)),
        json: fmt::visible_json(&json),
    })
}

/// A name and its value: `type not-found`.
fn code(name: &str, value: &str) -> Html {
    #[derive(Template)]
    #[template(source = "{{ name }} <code>{{ value }}</code>", ext = "html")]
    struct Fact<'a> {
        name: &'a str,
        value: &'a str,
    }
    Html::of(&Fact { name, value })
}
