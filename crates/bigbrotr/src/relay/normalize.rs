//! `relay normalize <url>…` (docs/spec/cli.md#relay, docs/spec/census.md#url-rules): the canonical form of each URL
//! under URL rules v1 and the rules that changed it, or the rule that rejects it. Nothing is written; exit 3 when a URL
//! is rejected.

use bigbrotr_core::url::{RelayUrl, UrlError, reference};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Out, Style};
use crate::render::form::first_width;
use crate::render::inert::{inert, inert_line};

/// `bigbrotr.relay.normalize/1`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct NormalizeDoc {
    pub(crate) format: NormalizeFormat,
    /// No URL was rejected.
    pub(crate) ok: bool,
    /// The URLs, in the order that they were given.
    pub(crate) items: Vec<Normalized>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum NormalizeFormat {
    #[serde(rename = "bigbrotr.relay.normalize/1")]
    V1,
}

/// One URL as given and its canonical form, or the rule that rejects it.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Normalized {
    /// The text as it was given.
    pub(crate) input: String,
    /// The canonical form; null when rejected.
    #[serde(rename = "relay")]
    pub(crate) url: Option<String>,
    /// `clearnet`, `tor`, `i2p` or `loki`; null when rejected.
    pub(crate) network: Option<String>,
    /// R11: the URL is kept and measured, never published.
    pub(crate) secret_path: bool,
    /// The rules that changed the URL, as `R2`.
    pub(crate) rules: Vec<String>,
    /// Why the URL is rejected and the rule, as `scheme not allowed: only ws and wss (R2)`; null when kept.
    pub(crate) rejected: Option<String>,
}

pub(crate) fn command(inputs: &[String], out: &Out) -> u8 {
    let items: Vec<Normalized> = inputs.iter().map(|i| normalized(i)).collect();
    let doc = NormalizeDoc {
        format: NormalizeFormat::V1,
        ok: items.iter().all(|i| i.rejected.is_none()),
        items,
    };
    match out.document(&doc, |style| text(&doc, style)) {
        0 if !doc.ok => 3,
        code => code,
    }
}

pub(crate) fn normalized(input: &str) -> Normalized {
    match reference(input) {
        Ok(url) => Normalized {
            input: input.to_owned(),
            network: Some(url.network().as_str().to_owned()),
            secret_path: url.secret_path(),
            rules: applied(input, &url),
            url: Some(url.as_str().to_owned()),
            rejected: None,
        },
        Err(e) => Normalized {
            input: input.to_owned(),
            url: None,
            network: None,
            secret_path: false,
            rules: Vec::new(),
            rejected: Some(rejection(e)),
        },
    }
}

/// `scheme not allowed: only ws and wss (R2)`: why a URL is rejected, and the rule of docs/spec/census.md#url-rules.
pub(crate) fn rejection(e: UrlError) -> String {
    let rule = match e {
        UrlError::TooLong => "R1",
        UrlError::Scheme => "R2",
        UrlError::Host(_) => "R4",
        UrlError::Userinfo => "R5",
        UrlError::Port => "R6",
        UrlError::Overlay(_) => "R9",
        UrlError::Special(_) => "R10",
    };
    format!("{e} ({rule})")
}

/// The rule `rule` that changed the URL of `item`, in words with its number: `lower case (R2)`
/// (docs/spec/cli.md#relay). R7 has two forms: a lone final slash, the common case, and a path with more to resolve.
fn in_words(rule: &str, item: &Normalized) -> String {
    let final_slash = || {
        let canonical = item.url.as_deref().unwrap_or_default();
        let path = Parts::of(&item.input).path;
        path.strip_suffix('/')
            .is_some_and(|p| canonical.ends_with(p))
    };
    let words = match rule {
        "R1" => "no outer spaces",
        "R2" => "lower case",
        "R4" => "host in canonical form",
        "R6" => "no default port",
        "R7" if final_slash() => "no final slash",
        "R7" => "path resolved",
        "R8" => "no query, no fragment",
        "R11" => "secret path, never published",
        other => return other.to_owned(),
    };
    format!("{words} ({rule})")
}

/// The rules that changed `input` into `url`, in rule order: R1 spaces, R2 the case of the scheme or the host, R4 the
/// host form, R6 a default port, R7 the path, R8 a query or a fragment, R11 a secret path.
pub(crate) fn applied(input: &str, url: &RelayUrl) -> Vec<String> {
    let Parts {
        trimmed,
        scheme,
        host,
        port,
        path,
        tail,
    } = Parts::of(input);
    let canonical_host = url.host();
    let mut rules = Vec::new();
    let mut rule = |hit: bool, name: &str| {
        if hit {
            rules.push(name.to_owned());
        }
    };
    rule(trimmed.len() != input.len(), "R1");
    rule(
        scheme != scheme.to_ascii_lowercase() || host != host.to_ascii_lowercase(),
        "R2",
    );
    rule(host.to_ascii_lowercase() != canonical_host, "R4");
    // The canonical form writes a port only when it is not the default of the scheme.
    let default = if url.tls() { 443 } else { 80 };
    let kept = (url.port() != default).then(|| url.port().to_string());
    rule(port.is_some() && port.map(str::to_owned) != kept, "R6");
    rule(path != url.path(), "R7");
    rule(tail.len() != path.len(), "R8");
    rule(url.secret_path(), "R11");
    rules
}

/// The parts of a URL as given, for the comparison with its canonical form.
struct Parts<'a> {
    trimmed: &'a str,
    scheme: &'a str,
    host: &'a str,
    port: Option<&'a str>,
    path: &'a str,
    /// The path with the query and the fragment.
    tail: &'a str,
}

impl Parts<'_> {
    fn of(input: &str) -> Parts<'_> {
        let trimmed = input.trim_matches(|c: char| c <= ' ');
        let (scheme, rest) = trimmed.split_once("://").unwrap_or(("", trimmed));
        let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let (host, port) = match authority.rfind(':') {
            Some(at) if !authority[at..].contains(']') => {
                (&authority[..at], Some(&authority[at + 1..]))
            }
            _ => (authority, None),
        };
        Parts {
            trimmed,
            scheme,
            host,
            port,
            path: tail.split(['?', '#']).next().unwrap_or_default(),
            tail,
        }
    }
}

fn text(doc: &NormalizeDoc, style: &Style) -> String {
    let mut s = String::new();
    let shown = doc
        .items
        .iter()
        .map(|i| i.url.as_deref().unwrap_or(&i.input));
    let width = first_width(shown, style);
    for i in &doc.items {
        let line = match (&i.url, &i.rejected) {
            (Some(url), _) => {
                let mut facts = vec![i.network.clone().unwrap_or_default()];
                facts.extend(i.rules.iter().map(|rule| in_words(rule, i)));
                cells(
                    style,
                    &[
                        pad(&inert_line(url), width, style),
                        facts.join(if style.tty { " · " } else { "\t" }),
                    ],
                )
            }
            (None, reason) => cells(
                style,
                &[
                    format!("{} {}", style.fail(), pad(&inert(&i.input), width, style)),
                    format!("rejected: {}", reason.as_deref().unwrap_or_default()),
                ],
            ),
        };
        s.push_str(&line);
        s.push('\n');
    }
    s
}

fn pad(text: &str, width: usize, style: &Style) -> String {
    if style.tty {
        format!("{text:<width$}")
    } else {
        text.to_owned()
    }
}

fn cells(style: &Style, parts: &[String]) -> String {
    parts.join(if style.tty { "  " } else { "\t" })
}
