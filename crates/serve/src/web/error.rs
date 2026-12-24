//! The page of a problem (docs/spec/api.md#errors, docs/spec/web.md#states): what happened, why, what to do, and the
//! same answer as JSON.

use askama::Template;
use bigbrotr_core::doc::{ProblemDoc, Sought};

use super::blocks::Title;
use super::fmt;
use super::head::Context;
use super::html::Html;
use super::page::Page;

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    page: Page,
    title: Html,
    /// The name of the type, `not-found`.
    kind: &'a str,
    doc: &'a ProblemDoc,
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

/// The page of `doc` in `context`. Input that the problem echoes is text here as in the JSON.
pub(crate) fn page(doc: &ProblemDoc, context: Context) -> Html {
    let kind = doc
        .kind
        .rsplit_once('#')
        .map_or(doc.kind.as_str(), |(_, name)| name);
    let facts = vec![code("HTTP", &doc.status.to_string()), code("type", kind)];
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
