//! The places of `bigbrotr-pages`. Each is served from one answer: as a page at its address, and behind `/v1` as data,
//! whole as JSON or one list of it, also as a file. The address, the parameters and the schema of a place stand in its
//! `Served` and in its answer, and `/openapi.json` is made from them.

mod event;
pub(crate) mod events;
mod groups;
mod guide;
mod installation;
mod kinds;
mod overview;
mod pubkey;
mod relay;
mod search;
mod statistics;
mod tag;
mod waiting;

use std::future::Future;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{RawPathParams, State};
use axum::http::{HeaderValue, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use bigbrotr_core::doc::{Link, slug};
use bigbrotr_core::url::HIDDEN_PATH;
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::lists::{self, JsonSchema};
use bigbrotr_pages::page::Page;
use bigbrotr_query::{Budget, Query};
use serde::Serialize;
use serde_json::Value;

use crate::http::params::{self, Params};
use crate::http::{App, Caller, Document, Pages, Problem, Routes};
use crate::web::{Context, Html};

/// The most rows of a list in one answer.
const MOST: u16 = 500;

/// Who asks, and the serve that answers.
#[derive(Clone, Copy)]
pub(crate) struct By<'a> {
    pub(crate) app: &'a App,
    pub(crate) caller: &'a Caller,
    /// The address of this installation as the reader wrote it: `https://observatory.example.org`.
    pub(crate) origin: Option<&'a str>,
}

impl<'a> By<'a> {
    pub(crate) fn query(self) -> &'a Query {
        self.caller.query()
    }

    pub(crate) fn budget(self) -> Budget {
        self.caller.budget()
    }
}

/// A place: what names it, what a reader can ask of it, its answer and its page.
pub(crate) trait Served: 'static {
    /// Its address as the router has it, `/event/{id}`.
    const PATH: &'static str;
    /// The same behind `/v1`, where its answer is.
    const DATA: &'static str = Self::PATH;
    /// The word for its answer in `/openapi.json`.
    const NAME: &'static str;
    /// What it answers, in one line.
    const SAYS: &'static str;
    /// An answer, for a reader of `/openapi.json`.
    const EXAMPLE: &'static str;
    /// What each name in the address is.
    const NAMES: &'static [(&'static str, &'static str)];
    /// What a reader can choose in its form.
    const CHOICES: &'static [Choice] = &[];
    type Asked: Send + Sync;
    type Answer: Serialize + JsonSchema + Send + Sync;

    /// The question, from the names in the address, the list that the reader came for and the parameters. It takes each
    /// parameter before it judges a name.
    fn asked(
        names: &[String],
        list: Option<String>,
        p: &mut Params,
    ) -> Result<Self::Asked, Problem>;

    fn answer(
        by: By<'_>,
        asked: &Self::Asked,
    ) -> impl Future<Output = Result<Self::Answer, Problem>> + Send;

    fn page(answer: &Self::Answer, asked: &Self::Asked) -> Page;

    /// The address that a reader of the page goes to instead.
    fn goes(_: &Self::Answer) -> Option<String> {
        None
    }

    /// The signed Nostr event that the place is about, where it has one.
    fn signed(_: &Self::Answer) -> Option<Value> {
        None
    }
}

pub(crate) fn pages(pages: Pages) -> Pages {
    let pages = page_of::<overview::Overview>(pages);
    let pages = page_of::<overview::Changes>(pages);
    let pages = page_of::<event::Event>(pages);
    let pages = page_of::<event::Copies>(pages);
    let pages = page_of::<events::Events>(pages);
    let pages = page_of::<relay::Relays>(pages);
    let pages = page_of::<search::Search>(pages);
    let pages = page_of::<tag::Tags>(pages);
    let pages = page_of::<tag::Tag>(pages);
    let pages = page_of::<tag::Value>(pages);
    let pages = page_of::<pubkey::Pubkeys>(pages);
    let pages = page_of::<pubkey::Pubkey>(pages);
    let pages = page_of::<installation::Installation>(pages);
    let pages = page_of::<relay::Relay>(pages);
    let pages = page_of::<groups::Compare>(pages);
    let pages = page_of::<groups::Groups>(pages);
    let pages = page_of::<kinds::Kinds>(pages);
    let pages = page_of::<kinds::Kind>(pages);
    let pages = page_of::<statistics::Statistics>(pages);
    let pages = page_of::<statistics::Statistic>(pages);
    let pages = page_of::<guide::Guide>(pages);
    let pages = page_of::<guide::Data>(pages);
    waiting::pages(pages)
}

pub(crate) fn routes(routes: Routes) -> Routes {
    let routes = routes
        .place::<overview::Overview>()
        .place::<overview::Changes>();
    let routes = routes.place::<event::Event>().place::<event::Copies>();
    let routes = routes.place::<events::Events>().asked_by_filter();
    let routes = routes.place::<relay::Relays>().place::<relay::Relay>();
    let routes = routes.place::<groups::Compare>().place::<groups::Groups>();
    let routes = routes.place::<kinds::Kinds>().place::<kinds::Kind>();
    let routes = routes
        .place::<statistics::Statistics>()
        .place::<statistics::Statistic>();
    let routes = routes.place::<guide::Guide>().place::<guide::Data>();
    let routes = routes.place::<tag::Tags>().place::<tag::Tag>();
    let routes = routes.place::<tag::Value>().place::<search::Search>();
    let routes = routes.place::<pubkey::Pubkeys>().place::<pubkey::Pubkey>();
    routes.place::<installation::Installation>()
}

fn page_of<P: Served>(pages: Pages) -> Pages {
    pages.public(P::PATH, get(page::<P>))
}

/// What a parameter of the place `P` does: a word that is the same at each place, or a choice of its form.
pub(crate) fn says<P: Served>(parameter: &str) -> String {
    let says = match parameter {
        "after" => "The `next` of a list: the rows behind the ones of that answer.",
        "as_of" => "The numbers as they were at the end of this day, as 2026-11-30.",
        "at" => "What was known then: Unix seconds, or a time as 2026-12-09T10:00:00Z.",
        "author" => "The pubkeys, with commas: hex, npub or nprofile.",
        "by" => "Count them in place of the list: by `day`, `month` or `kind`.",
        "format" => {
            "`json`, the start value; `csv` or `tsv` with `list`: its rows as a file; `signed`: the Nostr event alone."
        }
        "id" => "The ids, with commas: hex, note or nevent.",
        "kind" => "The kinds, with commas.",
        "q" => "What to look for: an id, an address, a URL, a name or words. Never a secret key.",
        "limit" => "The rows of each list, 1 to 500; 50 when it is left out.",
        "list" => "This list of the answer alone, beside `as_of`.",
        "order" => {
            "The order of the list. Of events: `newest`, the start value, or `arrival`, as they came here."
        }
        "relay" => "Only what this relay had.",
        "search" => "The words that the text has; \"two words\" for a phrase.",
        "since" => "Written since: Unix seconds, a day, a month, a time, or a span as 24h.",
        "state" => "The relays with this state alone.",
        _ => {
            let choice = P::CHOICES.iter().find(|choice| choice.name == parameter);
            return choice.map(Choice::says).unwrap_or_default();
        }
    };
    says.to_owned()
}

/// The names in the address of a request, in their order.
fn names(path: &RawPathParams) -> Vec<String> {
    path.iter().map(|(_, name)| name.to_owned()).collect()
}

async fn page<P: Served>(
    State(app): State<Arc<App>>,
    caller: Caller,
    context: Context,
    path: RawPathParams,
    mut p: Params,
) -> Result<Response, Problem> {
    let list = list::<P>(&mut p).map(|(name, _)| name);
    let asked = P::asked(&names(&path), list, &mut p);
    p.done()?;
    let asked = asked?;
    let by = By {
        app: &app,
        caller: &caller,
        origin: context.origin.as_deref(),
    };
    let answer = P::answer(by, &asked).await?;
    Ok(match P::goes(&answer) {
        Some(address) => Redirect::to(&address).into_response(),
        None => Html::of(&P::page(&answer, &asked), context.reader).into_response(),
    })
}

/// The parameter `list`: the name of a list of the answer, with its columns.
fn list<P: Served>(p: &mut Params) -> Option<(String, Vec<String>)> {
    p.one("list", |name| {
        let found = lists::find::<P::Answer>(name);
        found.ok_or_else(|| {
            let lists = lists::of::<P::Answer>();
            let names: Vec<&str> = lists.iter().map(|(list, _)| list.as_str()).collect();
            format!("no such list here; the lists are {}", names.join(", "))
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Json,
    Csv,
    Tsv,
    Signed,
}

fn form(p: &mut Params, has_list: bool) -> Form {
    let form = p.one("format", |word| match word {
        "json" => Ok(Form::Json),
        "csv" | "tsv" if !has_list => Err("a file has one list: name it with list=".to_owned()),
        "csv" => Ok(Form::Csv),
        "tsv" => Ok(Form::Tsv),
        "signed" => Ok(Form::Signed),
        _ => Err("not json, csv, tsv or signed".to_owned()),
    });
    form.unwrap_or(Form::Json)
}

pub(crate) async fn data<P: Served>(
    State(app): State<Arc<App>>,
    caller: Caller,
    context: Context,
    uri: Uri,
    path: RawPathParams,
    mut p: Params,
) -> Result<Response, Problem> {
    let list = list::<P>(&mut p);
    let form = form(&mut p, list.is_some());
    let asked = P::asked(
        &names(&path),
        list.as_ref().map(|(name, _)| name.clone()),
        &mut p,
    );
    p.done()?;
    let asked = asked?;
    let by = By {
        app: &app,
        caller: &caller,
        origin: context.origin.as_deref(),
    };
    let answer = P::answer(by, &asked).await?;
    answered::<P>(&answer, list, form, &uri, &names(&path))
}

/// `answer` in the form that the reader asked for.
fn answered<P: Served>(
    answer: &P::Answer,
    list: Option<(String, Vec<String>)>,
    form: Form,
    uri: &Uri,
    names: &[String],
) -> Result<Response, Problem> {
    if form == Form::Signed {
        let signed = P::signed(answer).ok_or_else(|| {
            let reason = "this installation does not keep the whole event";
            Problem::from(params::refused("format", reason))
        })?;
        return Ok(Document(signed).into_response());
    }
    let Some(list) = list else {
        return Ok(Document(answer).into_response());
    };
    let failed = |_| Problem::internal();
    let alone = lists::json(answer, &list.0).map_err(failed)?;
    let next = alone[&list.0]["next"].as_str().map(str::to_owned);
    let mut response = Document(alone).into_response();
    let (separator, media, end) = match form {
        Form::Csv => (',', "text/csv; charset=utf-8", "csv"),
        Form::Tsv => ('\t', "text/tab-separated-values; charset=utf-8", "tsv"),
        Form::Json | Form::Signed => return Ok(response),
    };
    *response.body_mut() = Body::from(lists::file(answer, &list, separator).map_err(failed)?);
    let given = params::pairs(uri.query().unwrap_or_default())?;
    let name = file_name::<P>(names, &given);
    let name = format!("attachment; filename=\"bigbrotr-{name}.{end}\"");
    let more = next.map(|next| {
        let given = given.iter().filter(|(name, _)| name != "after");
        let same = given.fold(Link::to(uri.path()), |link, (name, value)| {
            link.with(name, value)
        });
        format!("<{}>; rel=\"next\"", same.with("after", &next))
    });
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media));
    let text = |text: String| HeaderValue::try_from(text).ok();
    headers.extend(text(name).map(|name| (header::CONTENT_DISPOSITION, name)));
    headers.extend(more.and_then(text).map(|more| (header::LINK, more)));
    Ok(response)
}

/// What a file is of, in the characters of a file name: the place, its names, and what the reader chose. A path of a relay
/// that can be a secret is not in it: a file goes on to others.
fn file_name<P: Served>(names: &[String], given: &[(String, String)]) -> String {
    let shown = |text: &str| match params::relay(text) {
        Ok(relay) if relay.secret_path() => relay.shown().replace(HIDDEN_PATH, "/hidden"),
        _ => text.to_owned(),
    };
    let words = P::DATA.split('/').filter(|word| !word.starts_with('{'));
    let asked = given
        .iter()
        .filter(|(name, _)| !["format", "limit"].contains(&name.as_str()));
    let asked = asked.map(|(name, value)| format!("{name}-{}", shown(value)));
    let words = words.map(str::to_owned);
    let all: Vec<String> = words
        .chain(names.iter().map(|name| shown(name)))
        .chain(asked)
        .collect();
    slug(&all.join("-"), 200)
}

/// The parameters that the place takes: those that its question looks for when nothing is asked.
pub(crate) fn parameters<P: Served>() -> Vec<String> {
    let mut p = Params::given(Vec::new());
    list::<P>(&mut p);
    form(&mut p, false);
    // with no name there is no question, but each parameter was looked for
    let _ = P::asked(&[], None, &mut p);
    p.known().to_vec()
}

pub(crate) fn schema<P: Served>() -> Value {
    lists::schema::<P::Answer>().to_value()
}

/// The rows of each list.
fn limit(p: &mut Params) -> u16 {
    let limit = p.one("limit", |text| {
        let n = params::number::<u16>(text).ok();
        let n = n.filter(|n| (1..=MOST).contains(n));
        n.ok_or_else(|| format!("not a number from 1 to {MOST}"))
    });
    limit.unwrap_or(50)
}

fn after(p: &mut Params) -> Option<String> {
    p.one("after", |after| Ok(after.to_owned()))
}

/// What a reader chose of `choices`, and of `others` of the address. A form sends each of its fields, so an empty one is
/// no choice.
fn chosen(
    choices: impl IntoIterator<Item = &'static Choice>,
    others: &[&'static str],
    p: &mut Params,
) -> Asked {
    let names = choices.into_iter().map(|choice| choice.name);
    let mut chosen = Vec::new();
    for name in names.chain(others.iter().copied()) {
        let values = match name {
            "tag" => p.all(name),
            // many values of one of these are one choice, with commas
            "id" | "author" | "kind" => vec![p.all(name).join(",")],
            _ => p
                .one(name, |value| Ok(value.to_owned()))
                .into_iter()
                .collect(),
        };
        let values = values.into_iter().filter(|value| !value.is_empty());
        chosen.extend(values.map(|value| (name, value)));
    }
    Asked(chosen)
}
