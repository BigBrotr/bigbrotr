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

/// What a person reads of `markup`: its text, with no tag. For a test of a sentence that has links in it.
#[cfg(test)]
pub(super) fn read(markup: &str) -> String {
    let parts = markup.split('<');
    parts
        .map(|part| part.split_once('>').map_or(part, |(_, text)| text))
        .collect()
}

/// A page as an answer. The front layer adds the headers of every HTML answer (`web::secure`) and says how long it is
/// kept.
impl IntoResponse for Html {
    fn into_response(self) -> Response {
        let html = HeaderValue::from_static(super::HTML);
        let headers = [(header::CONTENT_TYPE, html), (header::ETAG, etag(&self.0))];
        (headers, self.0).into_response()
    }
}

/// The start of the context line (`templates/context.html`).
const CONTEXT: &str = r#"<section class="ctx""#;

/// The bytes of `text` in the HTML, where five characters are written by their number.
pub(super) fn bytes(text: &str) -> usize {
    text.chars().map(written).sum()
}

fn written(c: char) -> usize {
    match c {
        '<' | '>' | '&' | '"' | '\'' => "&#60;".len(),
        c => c.len_utf8(),
    }
}

/// The start of `text` that takes at most so many bytes in the HTML.
pub(super) fn first(text: &str, most: usize) -> &str {
    let mut left = most;
    let end = text
        .char_indices()
        .find(|(_, c)| match left.checked_sub(written(*c)) {
            Some(rest) => {
                left = rest;
                false
            }
            None => true,
        });
    end.and_then(|(at, _)| text.get(..at)).unwrap_or(text)
}

/// The `etag` of an answer with `body`. The context line, whose time moves with each batch of collect, is no part of the
/// tag (docs/spec/web.md#speed). No text of a stranger can open that section: a template escapes it.
pub(super) fn etag(body: &str) -> HeaderValue {
    let (before, after) = body
        .split_once(CONTEXT)
        .and_then(|(before, rest)| Some((before, rest.split_once("</section>")?.1)))
        .unwrap_or((body, ""));
    let mut hash = blake3::Hasher::new();
    hash.update(before.as_bytes()).update(after.as_bytes());
    let tag = format!("W/\"{}\"", hash.finalize().to_hex());
    HeaderValue::from_str(&tag).unwrap_or(HeaderValue::from_static("W/\"\""))
}
