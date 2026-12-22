//! Markup and text on their way into a page (docs/spec/security.md#output).

use std::fmt;

use askama::Template;
use askama::filters::HtmlSafe;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};

/// The output of a template of this module, which escaped every value it took. It is the one type of this crate that
/// a page writes as it is, so markup never comes from a string that some code put together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Html(String);

impl Html {
    /// The one failure of a template is a value whose `Display` fails: a fault of this program, which the log names, and
    /// its place stays empty.
    pub fn of(template: &impl Template) -> Html {
        Html(template.render().unwrap_or_else(|_| {
            tracing::error!("a template did not render");
            String::new()
        }))
    }

    /// Text, escaped: for a place that takes markup or words.
    pub fn text(text: &str) -> Html {
        #[derive(Template)]
        #[template(source = "{{ text }}", ext = "html")]
        struct Text<'a> {
            text: &'a str,
        }
        Html::of(&Text { text })
    }

    /// Markup of a file of the design system, embedded in the binary.
    pub(super) fn embedded(markup: &'static str) -> Html {
        Html(markup.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl HtmlSafe for Html {}

/// A page as an answer. The front layer adds the headers of docs/spec/security.md#output to every HTML answer.
impl IntoResponse for Html {
    fn into_response(self) -> Response {
        let html = HeaderValue::from_static(super::HTML);
        ([(header::CONTENT_TYPE, html)], self.0).into_response()
    }
}
