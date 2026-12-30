//! `/go` (docs/spec/web.md#home): the universal box. The resolver of the core says what an input names; this page sends
//! the reader there, or says why it does not. The box is a `POST` form: what a reader types stands in no address before
//! it was judged. A `GET` with `q` is for links. An input that looks like a secret key comes back in no answer.

use askama::Template;
use axum::body::Bytes;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{AuthorDoc, EventDoc};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::url::{RelayUrl, UrlError, escape};
use bigbrotr_core::{EventId, Kind, PubKey, shell_word};
use bigbrotr_query::resolve::Target;
use bigbrotr_query::search::SearchNow;
use bigbrotr_query::{NOT_SHOWN, ReadError};

use super::address::Address;
use super::blocks::{Notice, Title, Tone};
use super::fmt;
use super::head::Visit;
use super::html::Html;
use super::page::Page;
use super::person::Person;
use super::state::{self, Lens};
use super::{event, events, relay};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(super) const PATH: &str = "/go";
const RESOLVE: &str = "/v1/resolve";

/// `GET /go?q=`: a link to what an input names, and the page that says why it names nothing.
pub(super) async fn go(visit: Visit, mut p: Params) -> Result<Response, Problem> {
    let input = p.one("q", |text| Ok(text.trim().to_owned()));
    p.done()?;
    let input = input.unwrap_or_default();
    match judge(&visit, &input).await? {
        Way::To(path) => Ok(to(&path)),
        Way::Page(answer) => Ok(page(&visit, &input, answer)),
    }
}

/// `POST /go`: the box. It changes nothing, so a form of another site only opens a page, as a link does.
pub(super) async fn open(visit: Visit, body: Bytes) -> Result<Response, Problem> {
    // bytes that are no text name nothing
    let form = params::pairs(std::str::from_utf8(&body).unwrap_or_default())?;
    let input = form.into_iter().find(|(name, _)| name == "q");
    let input = input.map_or(String::new(), |(_, value)| value.trim().to_owned());
    match judge(&visit, &input).await? {
        Way::To(path) => Ok(to(&path)),
        // 64 hex characters that name nothing here can be a secret key: they go into no address
        Way::Page(answer @ (Answer::Secret | Answer::NoId)) => Ok(page(&visit, &input, answer)),
        Way::Page(_) if input.is_empty() => Ok(to(PATH)),
        Way::Page(_) => Ok(to(&asked(&input))),
    }
}

/// The address of the page about `input`.
fn asked(input: &str) -> String {
    format!("{PATH}?q={}", escape(input))
}

/// Where an input leads.
enum Way {
    To(String),
    Page(Answer),
}

async fn judge(visit: &Visit, input: &str) -> Result<Way, Problem> {
    let context = visit.context();
    let target = match visit.query().resolve(input, visit.budget()).await {
        Ok(target) => target,
        // the one refusal of the resolver
        Err(ReadError::InvalidFilter { .. }) => return Ok(Way::Page(Answer::Secret)),
        Err(e) => return Err(e.into()),
    };
    let list = |name: &str, value: String| {
        let address = Address(vec![(name.to_owned(), value)]);
        address.to(events::PATH, &[], &[])
    };
    Ok(match target {
        Target::Event(id) => Way::To(format!("/events/{}", hex(id.0))),
        Target::Address(coordinate) => {
            let id = nip19::encode(&Input::Address(coordinate));
            Way::To(format!("/events/{}", escape(&id)))
        }
        Target::Author(key) => Way::To(author(key)),
        Target::Relay(url) => {
            let page = relay::path(context, &url);
            Way::To(page.unwrap_or_else(|| list("relay", url.as_str().to_owned())))
        }
        Target::Kinds(kinds) => {
            let page = match kinds.as_slice() {
                [kind] => context.kind(*kind),
                _ => None,
            };
            let numbers: Vec<String> = kinds.iter().map(u16::to_string).collect();
            Way::To(page.unwrap_or_else(|| list("kinds", numbers.join(","))))
        }
        Target::Hashtag(tag) => Way::To(list("#t", tag)),
        Target::EventOrAuthor(id, key) => Way::Page(both(visit, &id, key).await?),
        Target::NoEventNorAuthor => Way::Page(Answer::NoId),
        Target::WaitingRelay(url) => Way::Page(Answer::Waits(url)),
        Target::UnknownRelay(url) => Way::Page(Answer::NoRelay {
            rules: rules(input, &url),
            url,
        }),
        Target::NoRelay(why) => Way::Page(Answer::NoUrl(why)),
        Target::Nip05 => Way::Page(Answer::Name),
        Target::Broken => Way::Page(Answer::Broken),
        Target::Text if input.is_empty() => Way::Page(Answer::Forms),
        Target::Text => match visit.query().search_state().await? {
            search if search.reads => Way::To(list("search", input.to_owned())),
            search => Way::Page(Answer::NoSearch(search)),
        },
    })
}

fn page(visit: &Visit, input: &str, answer: Answer) -> Response {
    let status = answer.status();
    let page = Html::of(&GoPage::new(visit.page(String::new()), input, answer));
    super::answer(status, page)
}

/// The answer of the box for the relay of an address that this installation does not know, or not yet; `None` for any
/// other refusal.
pub(super) fn no_relay(visit: &Visit, refused: &ReadError) -> Option<Response> {
    let (url, answer) = match refused {
        ReadError::NoRelay { url } => {
            let rules = Vec::new();
            let url = url.clone();
            (url.shown(), Answer::NoRelay { url, rules })
        }
        ReadError::RelayWaits { url } => (url.shown(), Answer::Waits(url.clone())),
        _ => return None,
    };
    Some(page(visit, &url, answer))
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
    let event = q
        .event_found(&Input::Event(*id), None, budget)
        .await?
        .into_doc();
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
    /// A relay that the census has not checked yet.
    Waits(RelayUrl),
    /// A relay that the registry does not hold, with the rules that wrote its address.
    NoRelay {
        url: RelayUrl,
        rules: Vec<Rule>,
    },
    /// An address that no relay can have.
    NoUrl(UrlError),
    /// A NIP-05 name.
    Name,
    /// An id with a character that is missing or wrong.
    Broken,
    /// The box is empty: the forms that it takes.
    Forms,
    /// Words to search, and no search now.
    NoSearch(SearchNow),
    Secret,
}

impl Answer {
    fn status(&self) -> StatusCode {
        match self {
            Answer::Both(_) | Answer::Name | Answer::Forms | Answer::NoSearch(_) => StatusCode::OK,
            Answer::NoId
            | Answer::Broken
            | Answer::Waits(_)
            | Answer::NoRelay { .. }
            | Answer::NoUrl(_) => StatusCode::NOT_FOUND,
            Answer::Secret => StatusCode::BAD_REQUEST,
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Answer::Both(_) | Answer::Name | Answer::Forms | Answer::NoSearch(_) => {
                "Open an event, an author, a relay or a kind"
            }
            Answer::NoId | Answer::Broken => "Not found here",
            Answer::Waits(_) => "Not checked yet",
            Answer::NoRelay { .. } | Answer::NoUrl(_) => "Not known here",
            Answer::Secret => "Refused: a secret key",
        }
    }
}

/// A URL rule that changed the address (docs/spec/census.md#url-rules).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Rule {
    pub(super) name: &'static str,
    pub(super) what: &'static str,
    /// The part of the input, and what became of it.
    from: String,
    to: String,
}

/// The parts of `input` that the rules wrote in another way in `url`.
pub(super) fn rules(input: &str, url: &RelayUrl) -> Vec<Rule> {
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
        source = r##"{% if let Some(label) = label %}<label class="ubox-l" for="go-q">{{ label }}</label>{% endif %}<form class="ubox" action="/go" method="post" role="search" aria-label="Open from this page">{% if label.is_none() %}<label class="sr" for="go-q">An identifier to open, or words to search</label>{% endif %}<input class="field" id="go-q" name="q" type="search"{% if !value.is_empty() %} value="{{ value }}"{% endif %} placeholder="{{ HINT }}" spellcheck="false" autocomplete="off"><button class="btn primary">Go</button></form>"##,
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

/// What stands in the empty box.
pub(super) const HINT: &str = "Event id, npub, relay, kind or words";

#[derive(Template)]
#[template(path = "go.html")]
struct GoPage {
    page: Page,
    title: Html,
    field: Html,
    notice: Option<Html>,
    /// The search of the events for this input, where this installation has one.
    search: Option<String>,
    answer: Answer,
}

impl GoPage {
    fn new(base: Page, input: &str, answer: Answer) -> GoPage {
        let notice = notice(&answer, base.login().is_some());
        let is_secret = matches!(answer, Answer::Secret);
        let is_form = matches!(
            answer,
            Answer::Name | Answer::Forms | Answer::NoSearch(_) | Answer::Broken | Answer::NoId
        );
        let given = if is_secret { "" } else { input };
        let twin = format!("{RESOLVE}?q={}", escape(given));
        let search = Address(vec![("search".to_owned(), input.to_owned())]);
        let is_name = matches!(answer, Answer::Name) && base.context.leads(events::PATH);
        GoPage {
            search: is_name.then(|| search.to(events::PATH, &[], &[])),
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
                facts: match answer.status() {
                    StatusCode::OK => Vec::new(),
                    StatusCode::NOT_FOUND => vec![fmt::said("HTTP 404")],
                    _ => vec![fmt::said("HTTP 400")],
                },
                ..Title::default()
            }
            .into(),
            field: field(given, None),
            notice,
            answer,
        }
    }

    fn at(&self, seconds: &u64) -> Html {
        fmt::created_at(*seconds)
    }

    /// No engine gets a secret key, so no log of one has it.
    fn is_secret(&self) -> bool {
        matches!(self.answer, Answer::Secret)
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

    /// The command of the operator for the relay of `url`.
    fn command(&self, what: &str, url: &RelayUrl) -> String {
        format!("bigbrotr relay {what} {}", shell_word(url.as_str()))
    }
}

/// A URL in its one form, and what this installation has of it.
fn url_line(url: &RelayUrl, what: &'static str) -> Html {
    #[derive(Template)]
    #[template(source = "<code>{{ url }}</code> {{ what }}", ext = "html")]
    struct Line<'a> {
        url: &'a str,
        what: &'static str,
    }
    Html::of(&Line {
        url: url.as_str(),
        what,
    })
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
        Answer::Waits(url) => note(
            "The census has not checked this URL yet",
            vec![url_line(
                url,
                "waits for its first check, and nothing of it is read yet: its events are collected after that check. \
                 This happens by itself.",
            )],
        ),
        Answer::NoRelay { url, .. } => note(
            "No relay of this installation has this address",
            vec![url_line(
                url,
                "is no relay that this installation knows, and no other name of one, so it has no data about it.",
            )],
        ),
        Answer::Broken => note(
            "This id is not whole",
            vec![Html::text(
                "A character is missing or wrong. Copy the id again, from its first character to its last.",
            )],
        ),
        Answer::NoSearch(SearchNow {
            progress: Some(progress),
            ..
        }) => note(
            "These are words, and the search is not ready yet",
            vec![fmt::said(&format!(
                "This installation is still building the index of the words ({progress} %). Until its first month is \
                 ready the box opens one thing by its identifier."
            ))],
        ),
        Answer::NoSearch(_) => note(
            "These are words, and the search is off on this installation",
            vec![Html::text("The box opens one thing by its identifier.")],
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
                    "Anyone who has it can sign as you. This installation did not store it, did not log it and does \
                     not show it back. If you pasted it into other places too, move to a new key.",
                )],
                ..Notice::default()
            }
            .into(),
        ),
        Answer::Both(_) | Answer::Forms => None,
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
