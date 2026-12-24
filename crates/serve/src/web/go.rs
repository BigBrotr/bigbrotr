//! `GET /go` (docs/spec/web.md#home): the universal box. The resolver of the core says what an input names; this page
//! sends the reader there, or says why it does not. An input that looks like a secret key comes back in no answer.

use askama::Template;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{AuthorDoc, EventDoc};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::url::{RelayUrl, UrlError, escape};
use bigbrotr_core::{EventId, Kind, PubKey, shell_word};
use bigbrotr_query::resolve::Target;
use bigbrotr_query::{NOT_SHOWN, ReadError};

use super::address::Address;
use super::blocks::{Notice, Title, Tone};
use super::event;
use super::fmt;
use super::head::Visit;
use super::html::Html;
use super::page::Page;
use super::person::Person;
use super::state::{self, Lens};
use crate::http::params::Params;
use crate::http::{Problem, link};

pub(super) const PATH: &str = "/go";
const RESOLVE: &str = "/v1/resolve";

pub(super) async fn go(visit: Visit, mut p: Params) -> Result<Response, Problem> {
    let input = p.one("q", |text| Ok(text.trim().to_owned()));
    p.done()?;
    let input = input.unwrap_or_default();
    let target = visit.query().resolve(&input, visit.budget()).await;
    let answer = match target {
        // the one refusal of the resolver
        Err(ReadError::InvalidFilter { .. }) => Answer::Secret,
        Err(e) => return Err(e.into()),
        Ok(target) => match target {
            Target::Event(id) => return Ok(to(&format!("/events/{}", hex(id.0)))),
            Target::Address(coordinate) => {
                let id = nip19::encode(&Input::Address(coordinate));
                return Ok(to(&format!("/events/{}", escape(&id))));
            }
            Target::Author(key) => return Ok(to(&author(key))),
            Target::Relay(url) => return Ok(to(&link("/relays", &url, None))),
            Target::Kind(kind) => return Ok(to(&format!("/kinds/{kind}"))),
            Target::Hashtag(tag) => {
                let address = Address(vec![("#t".to_owned(), tag)]);
                return Ok(to(&address.to("/events", &[], &[])));
            }
            Target::EventOrAuthor(id, key) => both(&visit, &id, key).await?,
            Target::NoEventNorAuthor => Answer::NoId,
            Target::UnknownRelay(url) => Answer::NoRelay {
                rules: rules(&input, &url),
                url,
            },
            Target::NoRelay(why) => Answer::NoUrl(why),
            Target::Nip05 => Answer::Name,
            Target::Text => Answer::Text,
        },
    };
    let status = answer.status();
    let page = Html::of(&GoPage::new(visit.page(String::new()), &input, answer));
    Ok(super::answer(status, page))
}

fn to(path: &str) -> Response {
    let to = HeaderValue::from_str(path).unwrap_or(HeaderValue::from_static("/"));
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

fn author(key: PubKey) -> String {
    format!("/authors/{}", nip19::encode(&Input::Author(key)))
}

/// 64 hex characters that are the id of an event and the key of an author, with what tells the two apart.
async fn both(visit: &Visit, id: &EventId, key: PubKey) -> Result<Answer, Problem> {
    let (q, budget) = (visit.query(), visit.budget());
    // One after the other: a request has one slot of its ClickHouse user.
    let event = q.event(&Input::Event(*id), None, budget).await?;
    let holder = q.author(&key, budget).await?;
    let writer = event::event_id(&event.event.pubkey).map(|id| PubKey(id.0));
    let writer = writer.ok_or_else(Problem::internal)?;
    let profile = q.profile(&writer, budget).await?;
    let person = |key: &str, profile| Person::of(key, profile).ok_or_else(Problem::internal);
    Ok(Answer::Both(Box::new(Both {
        by: person(&event.event.pubkey, profile.as_ref())?,
        person: person(&holder.pubkey, holder.profile.as_ref())?,
        id: hex(id.0),
        event,
        author: holder,
    })))
}

fn hex(bytes: [u8; 32]) -> String {
    nip19::encode(&Input::Hex(EventId(bytes)))
}

struct Both {
    id: String,
    event: EventDoc,
    /// The author of the event.
    by: Person,
    author: AuthorDoc,
    person: Person,
}

/// What the page says of an input that opens no page by itself.
enum Answer {
    Both(Box<Both>),
    NoId,
    /// A relay that the registry does not hold, with the rules that wrote its address.
    NoRelay {
        url: RelayUrl,
        rules: Vec<Rule>,
    },
    /// An address that no relay can have.
    NoUrl(UrlError),
    /// A NIP-05 name.
    Name,
    Text,
    Secret,
}

impl Answer {
    fn status(&self) -> StatusCode {
        match self {
            Answer::Both(_) | Answer::Name | Answer::Text => StatusCode::OK,
            Answer::NoId | Answer::NoRelay { .. } | Answer::NoUrl(_) => StatusCode::NOT_FOUND,
            Answer::Secret => StatusCode::BAD_REQUEST,
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Answer::Both(_) | Answer::Name | Answer::Text => {
                "Open an event, an author, a relay or a kind"
            }
            Answer::NoId => "Not found here",
            Answer::NoRelay { .. } | Answer::NoUrl(_) => "Not known here",
            Answer::Secret => "Refused: a secret key",
        }
    }
}

/// A URL rule that changed the address (docs/spec/census.md#url-rules).
#[derive(Debug, PartialEq, Eq)]
struct Rule {
    name: &'static str,
    what: &'static str,
    /// The part of the input, and what became of it.
    from: String,
    to: String,
}

/// The parts of `input` that the rules wrote in another way in `url`.
fn rules(input: &str, url: &RelayUrl) -> Vec<Rule> {
    let mut rules = Vec::new();
    let mut rule = |name, what, from: &str, to: &str| {
        if from != to {
            rules.push(Rule {
                name,
                what,
                from: from.to_owned(),
                to: to.to_owned(),
            });
        }
    };
    let canonical = url.as_str();
    let start = if url.tls() { "wss://" } else { "ws://" };
    let (scheme, rest) = input.split_once("://").unwrap_or(("", input));
    if scheme.is_empty() {
        rule("", "a bare host name is taken with wss://", rest, canonical);
    }
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let has_port = |text: &str| {
        let (_, port) = text.rsplit_once(':')?;
        port.bytes()
            .all(|b| b.is_ascii_digit())
            .then_some(port.len() + 1)
    };
    let cut = authority.len() - has_port(authority).unwrap_or_default();
    let (host, port) = authority.split_at(cut);
    let scheme = match scheme {
        "" => start.to_owned(),
        given => format!("{given}://"),
    };
    rule(
        "R2, R4",
        "scheme and host in their one form",
        &format!("{scheme}{host}"),
        &format!("{start}{}", url.host()),
    );
    let is_default = !canonical.ends_with(&format!("{port}{}", url.path()));
    if !port.is_empty() && is_default {
        rule("R6", "the default port goes", port, "");
    }
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let (path, query) = tail.split_at(path_end);
    rule("R7", "the path in its one form", path, url.path());
    rule("R8", "the query and the fragment go", query, "");
    rules
}

/// The box with its button. `label`: the words over it; without them only a screen reader has a label.
pub(super) fn field(value: &str, label: Option<&'static str>) -> Html {
    #[derive(Template)]
    #[template(
        source = r##"{% if let Some(label) = label %}<label class="ubox-l" for="go-q">{{ label }}</label>{% endif %}<form class="ubox" action="/go" role="search" aria-label="Open from this page">{% if label.is_none() %}<label class="sr" for="go-q">An identifier to open</label>{% endif %}<input class="field" id="go-q" name="q" type="search"{% if !value.is_empty() %} value="{{ value }}"{% endif %} placeholder="Event id, npub, relay, kind or #hashtag" spellcheck="false" autocomplete="off"><button class="btn primary">Go</button></form>"##,
        ext = "html"
    )]
    struct Field {
        value: String,
        label: Option<&'static str>,
    }
    Html::of(&Field {
        value: fmt::visible(value),
        label,
    })
}

#[derive(Template)]
#[template(path = "go.html")]
struct GoPage {
    page: Page,
    title: Html,
    field: Html,
    notice: Option<Html>,
    /// The box takes nothing yet: no word of refusal.
    is_empty: bool,
    answer: Answer,
}

impl GoPage {
    fn new(base: Page, input: &str, answer: Answer) -> GoPage {
        let notice = notice(&answer, base.login());
        let is_secret = matches!(answer, Answer::Secret);
        let is_form = matches!(answer, Answer::Name | Answer::Text);
        let given = if is_secret { "" } else { input };
        let twin = format!("{RESOLVE}?q={}", escape(given));
        GoPage {
            page: Page {
                title: answer.title().to_owned(),
                json: (!is_secret && !is_form)
                    .then_some(twin)
                    .into_iter()
                    .collect(),
                own_box: true,
                ..base
            },
            title: Title {
                kind: answer.title().to_owned(),
                facts: vec![match answer.status() {
                    StatusCode::OK => fmt::said("HTTP 200"),
                    StatusCode::NOT_FOUND => fmt::said("HTTP 404"),
                    _ => fmt::said("HTTP 400"),
                }],
                ..Title::default()
            }
            .into(),
            field: field(given, None),
            notice,
            is_empty: input.is_empty(),
            answer,
        }
    }

    fn at(&self, seconds: &u64) -> Html {
        fmt::created_at(*seconds)
    }

    fn kind_name(&self, kind: &u16) -> &'static str {
        Kind(*kind).name()
    }

    /// The search of the known relays for the host of `url`.
    fn known(&self, url: &RelayUrl) -> String {
        let address = Address(vec![
            ("scope".to_owned(), "known".to_owned()),
            ("q".to_owned(), url.host().to_owned()),
        ]);
        address.to("/relays", &[], &[])
    }

    /// An input that is no form, and not an empty box.
    fn is_unknown(&self) -> bool {
        matches!(self.answer, Answer::Text) && !self.is_empty
    }

    fn add(&self, url: &RelayUrl) -> String {
        format!("bigbrotr relay add {}", shell_word(url.as_str()))
    }
}

/// The address of an unknown relay as the registry would hold it.
fn canonical_form(url: &RelayUrl) -> Html {
    #[derive(Template)]
    #[template(
        source = "The canonical form of this address is <code>{{ url }}</code>. No relay of the registry has it, as a relay or as an alias, so this installation has no data about it.",
        ext = "html"
    )]
    struct Form<'a> {
        url: &'a str,
    }
    Html::of(&Form { url: url.as_str() })
}

/// `needs_token`: an event of this id can be one that a token opens.
fn notice(answer: &Answer, needs_token: bool) -> Option<Html> {
    let note = |lead: &str, lines: Vec<Html>| {
        Some(
            Notice {
                lead: lead.to_owned(),
                lines,
                ..Notice::default()
            }
            .into(),
        )
    };
    let nothing = |text: &str| state::words(Lens::None, text);
    match answer {
        Answer::NoId => note(
            "No event or author with this id",
            vec![
                nothing(&match needs_token {
                    true => format!("this id is {NOT_SHOWN}, and no stored event is by this key"),
                    false => "no stored event has this id, and no stored event is by this key".to_owned(),
                }),
                Html::text(
                    "That does not mean that it does not exist: this installation holds only what its relays gave it.",
                ),
            ],
        ),
        Answer::NoRelay { url, .. } => note(
            "No relay with this address in the registry",
            vec![canonical_form(url)],
        ),
        Answer::NoUrl(why) => note(
            "No relay can have this address",
            vec![Html::text(&format!("The URL rules refuse it: {why}."))],
        ),
        Answer::Name => note(
            "A NIP-05 name is not resolved: BigBrotr never asks another host",
            vec![Html::text(
                "To find the key of this name, a program asks the host of the name. This installation asks no host \
                 that a visitor names. Paste the npub of the key.",
            )],
        ),
        Answer::Secret => Some(
            Notice {
                tone: Tone::Error,
                lead: "This looks like a secret key: never paste it anywhere".to_owned(),
                lines: vec![Html::text(
                    "Anyone who has it can sign as you. It was not stored and not logged, and this page does not show \
                     it back. If you pasted it into other places too, move to a new key.",
                )],
                ..Notice::default()
            }
            .into(),
        ),
        Answer::Both(_) | Answer::Text => None,
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::url::canonical;

    use super::*;

    // Property: the rules that a page names are those that changed the address, each with the part of the input and its
    // result, and an address in its one form has none. Source of truth: the rules R2 to R8 of
    // docs/spec/census.md#url-rules, by hand.
    #[test]
    fn a_rule_stands_where_it_changed_the_address() {
        let of = |input: &str, full: &str| {
            let rules = rules(input, &canonical(full).unwrap());
            let rules = rules.into_iter().map(|r| (r.name, r.from, r.to));
            rules.collect::<Vec<_>>()
        };
        let rule = |name, from: &str, to: &str| (name, from.to_owned(), to.to_owned());
        let given = "WSS://Relay.Example.COM:443/nostr/?token=1";
        assert_eq!(
            of(given, given),
            [
                rule(
                    "R2, R4",
                    "WSS://Relay.Example.COM",
                    "wss://relay.example.com"
                ),
                rule("R6", ":443", ""),
                rule("R7", "/nostr/", "/nostr"),
                rule("R8", "?token=1", ""),
            ]
        );
        for same in [
            "wss://relay.example.com",
            "ws://relay.example.com:8080/nostr",
            "wss://[2606:4700::1]:4848",
            "wss://[2606:4700::1]",
        ] {
            assert_eq!(of(same, same), [], "{same}");
        }
        assert_eq!(
            of("relay.example.com", "wss://relay.example.com"),
            [rule("", "relay.example.com", "wss://relay.example.com")]
        );
    }
}
