//! The page of one statistics question (docs/spec/web.md#stats-page), with its parts in the one order that every question
//! has: the question, its answer, what can be changed, one chart, what it is made of, the closed parts. A question gives
//! its numbers as a `Question`; where the page is, what its words mean, how old its numbers are and how to cite them
//! are said here.

mod arrival_spread;
mod author_volume;
mod authors;
mod cited;
mod count;
mod delay;
mod deletion_compliance;
mod deletions;
mod events;
mod index;
mod kind_list;
mod kind_page;
mod kinds;
mod newest;
mod no_holder_left;
pub(super) mod of_relay;
mod one_group;
mod one_month;
mod over_time;
mod overlap;
mod own;
mod periods;
mod relay_census;
mod relay_reach;
mod replication;
mod selective_absence;
mod spot_checks;
mod summary;
mod table;
mod zaps;

use std::time::SystemTime;

use askama::Template;
use axum::extract::RawQuery;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use bigbrotr_core::doc::{
    self, Citation, Complete, FailedTable, Instead, METHODS, MissingWord, ProblemField, QUESTIONS,
    Rebuilding, StatsQuestion, Theme,
};
use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::{RelayUrl, escape};
use bigbrotr_net::site;
use bigbrotr_query::ReadError;
use bigbrotr_query::missing::{self, Part, Reason};

use super::address::Address;
use super::blocks::{ANSWER, Answer, Choices, Field, Info, Notice, Source, Title, Tone, failed};
use super::chart::{Chart, Tables};
use super::fmt::{self, DAY_MS, To};
use super::head::{Context, Share, Visit};
use super::home::{all, month_said};
use super::html::Html;
use super::page::{Cited, Page, Place};
use super::state;
use crate::http::params::{self, Params};
use crate::http::{Pages, Problem};

use over_time::{Earlier, OverTime};
pub(in crate::web) use over_time::{NEWEST, TWO_FORMS};
use own::Own;
pub(in crate::web) use periods::{is_low, is_low_number};
pub(in crate::web) use replication::Bars;

/// The page of the catalogue of the questions.
const INDEX: &str = "/stats";
/// The statistics of a day have this time after it, a start value: a day that is not there before is not late.
const LATE_MS: i64 = 6 * 60 * 60 * 1000;

/// The pages of the questions.
pub(super) fn pages(pages: Pages) -> Pages {
    let pages = pages
        .public(INDEX, get(index::index))
        .public(kind_list::PATH, get(kind_list::kinds))
        .public(kind_page::PATH, get(kind_page::kind));
    let pages = of::<summary::Summary>(pages);
    let pages = of::<events::Events>(pages);
    let pages = of::<authors::Authors>(pages);
    let pages = of::<author_volume::Volume>(pages);
    let pages = of::<replication::OnRelays>(pages);
    let pages = of::<delay::Delays>(pages);
    let pages = of::<deletions::Requests>(pages);
    let pages = of::<zaps::Amounts>(pages);
    let pages = of::<cited::Cited>(pages);
    let pages = of::<overlap::Pairs>(pages);
    let pages = of::<arrival_spread::Spread>(pages);
    let pages = of::<spot_checks::Answers>(pages);
    let pages = of::<deletion_compliance::Targets>(pages);
    let pages = of::<no_holder_left::NoneLeft>(pages);
    let pages = of::<selective_absence::Expected>(pages);
    let pages = of::<one_group::Alone>(pages);
    let pages = of::<relay_census::Census>(pages);
    of::<relay_reach::Reached>(pages)
}

fn of<Q: Asks>(pages: Pages) -> Pages {
    pages.public(Q::PATH, get(answer::<Q>))
}

/// One question: what a request can ask of it, the documents of its page, and the numbers that it shows. The order of a
/// page, its words that hold for every question, and what it says when there is no number, are of `answer` and `page`.
trait Asks: Sized + Send + Sync + 'static {
    /// The word of its document after `stats.`.
    const NAME: &'static str;
    /// The route of the page, and of its document under `/v1`.
    const PATH: &'static str;
    /// Its numbers, in the sentence that says why there are none: "The events by day and by month".
    const NUMBERS: &'static str;
    /// What its numbers are of: with no number the reason is that of this part.
    const PART: Part = Part::Record;
    /// The items that its document has at most, where the reader asks for no other number.
    fn rows(&self) -> u16 {
        all().limit
    }
    type Read: Send + Sync;

    /// What it asks, as the list of the questions says it.
    fn words() -> Words {
        let of = named(Self::NAME);
        Words {
            asks: of.map_or(Self::NAME, |of| of.asks),
            theme: of.map_or(Theme::Size, |of| of.theme),
            meaning: of.map_or("", |of| of.meaning),
            question: of.and_then(|of| Some(of.built.as_ref()?.question)),
        }
    }

    /// The parameters that the question has beside `limit`, `cursor` and `tables`.
    fn of(own: Own, p: &mut Params) -> Self;
    fn own(&self) -> &Own;
    fn own_mut(&mut self) -> &mut Own;
    fn read(&self, visit: &Visit) -> impl Future<Output = Result<Self::Read, ReadError>> + Send;
    /// What can be asked, and no number.
    fn question(&self) -> Question;
    /// The question with its numbers, and how old they are.
    fn shown<'a>(&'a self, context: &Context, read: &'a Self::Read) -> (Question, Counted<'a>);
}

/// The row of the relay `url` on the page of the reach.
pub(super) fn reach_of(context: &Context, url: &RelayUrl) -> Option<String> {
    let path = <relay_reach::Reached as Asks>::PATH;
    context.to(path, &format!("?relay={}", escape(url.as_str())))
}

/// What a question asks, in words.
struct Words {
    asks: &'static str,
    theme: Theme,
    meaning: &'static str,
    /// The question of the core.
    question: Option<doc::Question>,
}

/// What a question has of its own on its page.
#[derive(Default)]
struct Question {
    /// Over the chart: the period, by month or by day, the kind.
    choices: Choices,
    /// The parameters of the question, for the values that no choice has.
    fields: Vec<Field>,
    /// The one large number; none where no period of the request has one.
    answer: Option<Answered>,
    /// Then these words are in its place: what there is none of, and why.
    nothing: Option<(String, String)>,
    /// The document has no list, and this word says why.
    silent: Option<MissingWord>,
    /// Under the title: what the numbers of the whole page are of.
    facts: Vec<Html>,
    /// What stands in the place of numbers that are not there, or before every number.
    notices: Vec<Html>,
    chart: Option<Chart>,
    /// The numbers of small lines, which stand in a table.
    numbers: Vec<Html>,
    /// The periods that the chart has no room for.
    earlier: Option<Earlier>,
    /// The page of the periods after those of the chart.
    next: Option<String>,
    /// What ends where that page begins, where it is not the chart.
    what: Option<&'static str>,
    /// Under the chart: of how many relays the numbers are.
    under: Vec<Html>,
    /// What the answer is made of.
    parts: Vec<Block>,
    /// How the question counts, a sentence each.
    how: Vec<Html>,
    /// One line for each document, with the request that gives it.
    sources: Vec<Source>,
}

/// The answer of a question, or what stands in its place.
struct Answered {
    shown: Html,
    /// The number in full, for the line that cites it; none where there is no number.
    in_full: Option<Html>,
}

impl From<Answer> for Answered {
    fn from(answer: Answer) -> Answered {
        Answered {
            in_full: answer.in_full(),
            shown: answer.into(),
        }
    }
}

/// Words in the place of a number.
impl From<Html> for Answered {
    fn from(shown: Html) -> Answered {
        Answered {
            shown,
            in_full: None,
        }
    }
}

impl Question {
    /// `over_time` as the chart. `counted`: its numbers end there.
    fn draw(&mut self, over_time: OverTime<'_>, counted: &Counted<'_>, next: Option<String>) {
        let (chart, earlier) = over_time.draw(
            counted.last_day(),
            next.is_some(),
            over_time::json_of(&self.sources),
        );
        self.chart = Some(chart);
        // the document begins later than the request does, and the chart can begin later still
        self.earlier = match (earlier, self.earlier.take()) {
            (Some(of_chart), Some(of_page)) => Some(Earlier {
                first: of_page.first,
                ..of_chart
            }),
            (of_chart, of_page) => of_chart.or(of_page),
        };
        self.next = next;
    }
}

/// In the place of the numbers `what`: when they are counted for the first time.
fn not_yet(what: &str, first: &doc::FirstCount) -> Html {
    let (text, fix) = (first.when(), None);
    state::block(what, first.word(), &Reason { text, fix })
}

/// Why a number of a document that gave none is not there: it is still to be counted, or the read failed.
fn unread(e: &ReadError) -> MissingWord {
    match e {
        ReadError::NoStatistics(first) => first.word(),
        _ => MissingWord::NotRead,
    }
}

/// The same in the place of all the numbers `what` of the document.
fn no_document(what: &str, e: &ReadError) -> Html {
    match e {
        ReadError::NoStatistics(first) => not_yet(what, first),
        e => failed(what, e),
    }
}

/// A block under the chart.
struct Block {
    /// Its own in the page.
    id: &'static str,
    head: String,
    body: Body,
    /// It takes the whole width: a table of many columns.
    is_wide: bool,
}

enum Body {
    Chart(Chart),
    /// A table, its own numbers, or the notice in the place of a block whose read failed.
    Html(Html),
    /// This word says why it is not there, with the sentence of its case and a link where there is one.
    Missing(MissingWord, Option<Html>),
}

/// How old the numbers of a document are, and how to cite them.
struct Counted<'a> {
    complete: &'a Complete,
    citation: &'a Citation,
}

impl Counted<'_> {
    /// The last day in the numbers, days since 1970-01-01.
    fn last_day(&self) -> i64 {
        Date::parse_day(&self.citation.cut.as_of).map_or(0, Date::days)
    }

    /// The end of the last day in the numbers.
    fn as_of_ms(&self) -> i64 {
        (self.last_day() + 1) * DAY_MS
    }
}

/// The page of the question `Q` for a request.
async fn answer<Q: Asks>(
    visit: Visit,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Response, Problem> {
    let given = params::pairs(query.as_deref().unwrap_or_default())?;
    let address = Address::of(&given);
    if address.0 != given {
        // a form sends its empty fields too
        return Ok(Redirect::to(&address.to(Q::PATH, &[], &[])).into_response());
    }
    p.one("tables", params::word::<String>);
    let own = Own {
        path: Q::PATH,
        address,
        today: unix_ms(SystemTime::now()).div_euclid(DAY_MS),
        page: p.page(),
    };
    let mut asked = Q::of(own, &mut p);
    let read = match p.read() {
        Ok(()) => asked.read(&visit).await,
        Err(e) => Err(e),
    };
    let base = Page {
        tables,
        ..visit.page("")
    };
    let notice = match read {
        Ok(read) => {
            let (mut question, counted) = asked.shown(&base.context, &read);
            if let (Some(next), Some(chart)) = (&question.next, question.sources.first_mut()) {
                // the link under the chart has it already
                let is_long = over_time::is_long(&asked.own().address);
                let rows = asked.own().limit(asked.rows());
                chart.rest = Some((rows, (!is_long).then(|| next.clone())));
            }
            let mut here = None;
            if let Some(word) = question.silent {
                let of = visit.query().collection().await?;
                let why = missing::reason(word, Q::PART, &of);
                question.notices.push(state::block(Q::NUMBERS, word, &why));
                here = Some(of);
            } else if let Some((lead, why)) = question.nothing.take()
                && question.answer.is_none()
            {
                // no 0: nothing says whether the relays were asked for a time with none
                question.notices.push(
                    Notice {
                        lead,
                        lines: vec![fmt::said(&why)],
                        ..Notice::default()
                    }
                    .into(),
                );
            }
            for block in &mut question.parts {
                if let Body::Missing(word, more) = &block.body {
                    let of = match here.take() {
                        Some(of) => of,
                        None => visit.query().collection().await?,
                    };
                    let why = missing::reason(*word, Part::Record, &of);
                    let words = state::block(&block.head, *word, &why);
                    let lines = [Some(words), more.clone()].into_iter().flatten().collect();
                    block.body = Body::Html(Html::of(&Lines { lines }));
                    here = Some(of);
                }
            }
            let as_of_ms = Some(counted.as_of_ms());
            let base = Page { as_of_ms, ..base };
            let page = page::<Q>(&visit, base, asked.own(), question, Some(&counted), &[]);
            return Ok(page.into_response());
        }
        Err(ReadError::InvalidFilter { errors }) => {
            // the form keeps what was written, and each link leads out of it
            let fields = asked.question().fields;
            let is_wrong = |name: &str| errors.iter().any(|error| error.field == name);
            let own = asked.own_mut();
            own.address.0.retain(|(name, _)| !is_wrong(name));
            let question = Question {
                fields,
                ..asked.question()
            };
            let page = page::<Q>(&visit, base, asked.own(), question, None, &errors);
            return Ok(super::answer(StatusCode::BAD_REQUEST, page));
        }
        Err(ref e @ (ReadError::NoRelay { .. } | ReadError::RelayWaits { .. })) => {
            let (lead, line) = match e {
                ReadError::RelayWaits { .. } => (
                    "The census has not checked this relay yet",
                    "It waits for its first check, and it is read after it.",
                ),
                _ => (
                    "This installation knows no relay with this URL",
                    "The form has it. Each relay that the census found is on the page of the relays.",
                ),
            };
            let notice = Notice {
                lead: lead.to_owned(),
                lines: vec![Html::text(line)],
                ..Notice::default()
            };
            let question = Question {
                notices: vec![notice.into()],
                ..asked.question()
            };
            let page = page::<Q>(&visit, base, asked.own(), question, None, &[]);
            return Ok(super::answer(StatusCode::NOT_FOUND, page));
        }
        Err(ReadError::NoStatistics(first)) => not_yet(Q::NUMBERS, &first),
        Err(e) => return Err(e.into()),
    };
    let question = Question {
        notices: vec![notice],
        ..asked.question()
    };
    Ok(page::<Q>(&visit, base, asked.own(), question, None, &[]).into_response())
}

/// One thing under the other.
#[derive(Template)]
#[template(source = "{% for line in lines %}{{ line }}{% endfor %}", ext = "html")]
struct Lines {
    lines: Vec<Html>,
}

/// The SQL recipe that counts something from the record (docs/spec/api.md#sql-recipes).
#[derive(Template)]
#[template(
    source = r##"{{ what }}: <a href="{{ site::here("sql-recipes") }}#{{ n }}">SQL recipe <span class="d">{{ n }}</span></a>."##,
    ext = "html"
)]
pub(super) struct Recipe {
    pub(super) what: &'static str,
    pub(super) n: u32,
}

/// The block of a question on the page of the methods: its parameters and its views.
#[derive(Template)]
#[template(
    source = r#"The parameters and the views: <a href="{{ href }}">how every question is counted</a>."#,
    ext = "html"
)]
struct Method {
    href: String,
}

/// A page to go on to.
struct Next {
    href: String,
    words: &'static str,
}

/// A block as the template places it.
struct Shown {
    id: &'static str,
    head: String,
    body: Html,
}

#[derive(Template)]
#[template(path = "question.html")]
struct QuestionPage<'a> {
    page: Page,
    /// The catalogue, where this serve has it.
    index: Option<String>,
    theme: &'static str,
    token: &'static str,
    title: Html,
    notices: Vec<Html>,
    answer: Html,
    choices: Html,
    path: &'static str,
    fields: Vec<Html>,
    /// The parameters that no field has.
    others: Vec<&'a (String, String)>,
    /// The request has a value that no choice has.
    is_open: bool,
    chart: Html,
    /// What has the numbers of the page: a chart, or a table.
    what: &'static str,
    /// What it has no room for, and the page that shows it.
    earlier: Option<(Earlier, String)>,
    next: Option<String>,
    under: Vec<Html>,
    /// The blocks under the chart: those over the whole width, and those beside the pages to go on to.
    wide: Vec<Shown>,
    parts: Vec<Shown>,
    related: Vec<Next>,
}

/// The page of a question. `counted`: none while there is no number of it at all; `errors`: the values of the request that
/// cannot be read.
fn page<Q: Asks>(
    visit: &Visit,
    base: Page,
    own: &Own,
    question: Question,
    counted: Option<&Counted<'_>>,
    errors: &[ProblemField],
) -> Html {
    let Words {
        asks,
        theme,
        meaning,
        question: of,
    } = Q::words();
    let context = visit.context();
    let (token, theme) = words(theme);
    let asked_at = own.given("as_of");
    let now_ms = unix_ms(SystemTime::now());
    let mut notices = Vec::new();
    let mut facts = question.facts;
    let mut how = question.how;
    let mut cited = None;
    if let Some(counted) = counted {
        let day = &counted.complete.complete_to;
        let cut = &counted.citation.cut;
        if asked_at.is_some() {
            let is_newest = cut.as_of == *day;
            facts.push(fmt::said(&format!(
                "as counted on {}{}",
                said(&cut.as_of),
                if is_newest {
                    ""
                } else {
                    ", not the newest numbers"
                }
            )));
        }
        notices.extend(unfinished(context, counted.complete));
        notices.extend(behind(day, now_ms));
        let line = format!(
            "The numbers are counted once a day, and complete to {}.",
            cut.as_of
        );
        how.insert(0, fmt::said(&line));
        // the insert day holds the periods of a request with no start too
        let with = [("as_of", &*cut.as_of)];
        let is_kept = asked_at.is_some() || question.fields.iter().any(|f| f.name == "as_of");
        // the number that the page opens with, where another document than that of the chart has it
        let mut of_answer = question.sources.iter().filter(|source| source.of == ANSWER);
        let of_answer = of_answer.find_map(|source| source.cite.clone());
        cited = Some(Cited {
            answer: question.answer.as_ref().and_then(|of| of.in_full.clone()),
            line: of_answer.unwrap_or(counted.citation.cite.clone()),
            link: is_kept.then(|| own.to(&["tables"], &with)),
            recipe: match of.map(doc::Question::instead) {
                Some(Instead::Recipe(n)) if !is_kept => Some(Html::of(&Recipe {
                    what: "The numbers of an earlier day, from the record",
                    n: n.into(),
                })),
                _ => None,
            },
        });
    }
    if let Some(of) = of
        && context.to(METHODS, "").is_some()
    {
        how.push(Html::of(&Method { href: of.methods() }));
    }
    notices.extend(question.notices);
    if !errors.is_empty() {
        notices.push(wrong(errors));
    }
    let own_numbers = question.chart.iter().map(|chart| chart.numbers.clone());
    let mut numbers: Vec<Html> = own_numbers.chain(question.numbers).collect();
    let (mut wide, mut parts) = (Vec::new(), Vec::new());
    for block in question.parts {
        let body = match block.body {
            Body::Chart(chart) => {
                numbers.push(chart.numbers);
                chart.figure
            }
            Body::Html(html) => html,
            Body::Missing(word, _) => state::unknown(word.label()),
        };
        let of = if block.is_wide { &mut wide } else { &mut parts };
        of.push(Shown {
            id: block.id,
            head: block.head,
            body,
        });
    }
    // no line stands twice, and a long filter stands in one alone
    let is_long = over_time::is_long(&own.address);
    let is_other = |cite: &String| !is_long && cited.as_ref().is_none_or(|of| of.line != *cite);
    let sources = question.sources.into_iter().map(|source| Source {
        cite: source.cite.filter(is_other),
        ..source
    });
    let sources = sources.collect();
    let page = Page {
        title: asks.to_owned(),
        place: Some(Place::Statistics),
        numbers,
        method: how,
        // the last part of the line is the command that repeats it, and a long one stands there alone
        cli: cited.as_ref().and_then(Cited::command).filter(|_| !is_long),
        cited,
        share: Some(Share {
            path: Q::PATH.to_owned(),
            description: meaning.to_owned(),
        }),
        sources,
        ..base
    };
    let groups = &question.choices.groups;
    let is_chosen = groups
        .iter()
        .all(|(_, values)| values.iter().any(|choice| choice.is_here));
    let is_field = |name: &str| question.fields.iter().any(|field| field.name == name);
    Html::of(&QuestionPage {
        index: context.to(INDEX, ""),
        theme,
        token,
        title: Title {
            kind: asks.to_owned(),
            info: Some(
                Info {
                    id: "question",
                    of: asks.to_owned(),
                    text: meaning.to_owned(),
                }
                .into(),
            ),
            facts,
            ..Title::default()
        }
        .into(),
        notices,
        answer: question.answer.map(|of| of.shown).unwrap_or_default(),
        path: Q::PATH,
        others: {
            let own = own.address.0.iter();
            own.filter(|(name, _)| !is_field(name) && name != "cursor")
                .collect()
        },
        fields: question.fields.iter().map(Html::of).collect(),
        is_open: !is_chosen || asked_at.is_some() || !errors.is_empty(),
        choices: question.choices.into(),
        what: question
            .what
            .unwrap_or(question.chart.as_ref().map_or("table", |_| "chart")),
        chart: question.chart.map(|chart| chart.figure).unwrap_or_default(),
        earlier: question.earlier.map(|earlier| {
            let href = earlier.to(own);
            (earlier, href)
        }),
        next: question.next,
        under: question.under,
        wide,
        parts,
        related: related(Q::NAME)
            .iter()
            .filter_map(|next| next.of(context))
            .collect(),
        page,
    })
}

fn named(name: &str) -> Option<&'static StatsQuestion> {
    QUESTIONS.iter().find(|of| of.name == name)
}

/// The token of a theme and its name (docs/spec/web.md#stats-index).
fn words(theme: Theme) -> (&'static str, &'static str) {
    match theme {
        Theme::Size => ("size", "Size and growth"),
        Theme::Keys => ("keys", "Keys and authors"),
        Theme::Relays => ("relays", "Relays"),
        Theme::Spread => ("spread", "Spread and dependence"),
        Theme::Speed => ("speed", "Speed"),
        Theme::Removal => ("removal", "Removal and deletion"),
        Theme::Outbox => ("outbox", "The outbox model"),
        Theme::Protocol => ("protocol", "Protocol"),
        Theme::Money => ("money", "Money and graph"),
    }
}

/// A place that a question leads to.
enum Go {
    /// Another question, by its name.
    Question(&'static str),
    /// Another page, with the question that it answers.
    Page(&'static str, &'static str),
}

impl Go {
    /// The link, where this serve has the page.
    fn of(&self, context: &Context) -> Option<Next> {
        let (path, words) = match *self {
            Go::Question(name) => (
                format!("{INDEX}/{}", name.replace('_', "-")),
                named(name)?.asks,
            ),
            Go::Page(path, words) => (path.to_owned(), words),
        };
        let href = context.to(&path, "")?;
        Some(Next { href, words })
    }
}

/// Three pages that a reader of the question `name` goes on to.
fn related(name: &str) -> &'static [Go] {
    match name {
        "summary" => &[
            Go::Question("events"),
            Go::Question("authors"),
            Go::Question("replication"),
        ],
        "events" => &[
            Go::Question("authors"),
            Go::Page("/kinds", "Which kinds are in use?"),
            Go::Page("/coverage", "How much of the past was read?"),
        ],
        "authors" => &[
            Go::Question("author_volume"),
            Go::Question("events"),
            Go::Question("cited"),
        ],
        "author_volume" => &[
            Go::Question("authors"),
            Go::Question("events"),
            Go::Question("replication"),
        ],
        "replication" => &[
            Go::Question("overlap"),
            Go::Question("delay"),
            Go::Page("/coverage", "How much of the past was read?"),
        ],
        "delay" => &[
            Go::Question("arrival_spread"),
            Go::Question("replication"),
            Go::Question("events"),
        ],
        "overlap" => &[
            Go::Question("replication"),
            Go::Question("relay_reach"),
            Go::Page("/relays", "Which relays are there?"),
        ],
        "arrival_spread" => &[
            Go::Question("delay"),
            Go::Question("replication"),
            Go::Question("events"),
        ],
        "spot_checks" => &[
            Go::Question("deletion_compliance"),
            Go::Question("selective_absence"),
            Go::Page("/coverage", "How much of the past was read?"),
        ],
        "deletion_compliance" => &[
            Go::Question("deletions"),
            Go::Question("spot_checks"),
            Go::Question("no_holder_left"),
        ],
        "no_holder_left" => &[
            Go::Question("replication"),
            Go::Question("deletion_compliance"),
            Go::Question("selective_absence"),
        ],
        "selective_absence" => &[
            Go::Question("spot_checks"),
            Go::Question("no_holder_left"),
            Go::Page("/coverage", "How much of the past was read?"),
        ],
        "relay_reach" => &[
            Go::Page("/relays", "Which relays are there?"),
            Go::Page("/map", "Where do the relays answer from?"),
            Go::Question("relay_census"),
        ],
        "relay_census" => &[
            Go::Page("/relays", "Which relays are there?"),
            Go::Page("/map", "Where do the relays answer from?"),
            Go::Question("relay_reach"),
        ],
        "one_group" => &[
            Go::Question("replication"),
            Go::Question("overlap"),
            Go::Question("relay_census"),
        ],
        "deletions" => &[
            Go::Question("deletion_compliance"),
            Go::Question("no_holder_left"),
            Go::Question("events"),
        ],
        "zaps" => &[
            Go::Question("cited"),
            Go::Question("authors"),
            Go::Question("events"),
        ],
        "cited" => &[
            Go::Question("zaps"),
            Go::Question("events"),
            Go::Page("/rank", "Which keys do the seeds trust?"),
        ],
        _ => &[],
    }
}

/// `8 December 2026`, from `2026-12-08`.
pub(in crate::web) fn said(day: &str) -> String {
    Date::parse_day(day).map_or_else(|| day.to_owned(), |day| fmt::day_said(day.days()))
}

/// A sentence for each value that the request has wrong.
fn wrong(errors: &[ProblemField]) -> Html {
    let line = |error: &ProblemField| match error.field.as_str() {
        "" => fmt::visible(&error.reason),
        field => format!("{}: {}", fmt::visible(field), fmt::visible(&error.reason)),
    };
    Notice {
        tone: Tone::Error,
        lead: "The question has a value that cannot be read".to_owned(),
        lines: errors.iter().map(|e| Html::text(&line(e))).collect(),
        ..Notice::default()
    }
    .into()
}

/// What a table of the answer does not have yet: it is built again, or its last run failed.
fn unfinished(context: &Context, complete: &Complete) -> impl Iterator<Item = Html> {
    let rebuilt = complete.rebuilding.as_ref().map(rebuilt);
    // the rebuild that failed is the one that the first notice tells of
    let failed = complete
        .failed
        .as_ref()
        .map(|of| failure(context, of, &complete.complete_to));
    failed.or(rebuilt).into_iter()
}

/// The last run of a table failed: the numbers are those of the runs before it. The name of the table is for the one who
/// runs this installation.
pub(in crate::web) fn failure(context: &Context, of: &FailedTable, complete_to: &str) -> Html {
    let (lead, numbers) = match of.months.as_slice() {
        [] => (
            "The last count of these numbers failed".to_owned(),
            format!("The numbers here are complete to {}.", said(complete_to)),
        ),
        months => {
            let of = match months {
                [month] => month_said(month),
                months => fmt::counted(months.len(), "month"),
            };
            let lack = "lacks what this count was to add; those of the other months are right.";
            let numbers = match months {
                [_] => format!("The number of that month {lack}"),
                _ => format!("The number of each of these months {lack}"),
            };
            (format!("The last count of {of} failed"), numbers)
        }
    };
    let mut lines = vec![fmt::said(&format!(
        "The cause: {}. {}; {}.",
        of.reason,
        of.tried(),
        of.next_try(unix_ms(SystemTime::now()))
    ))];
    lines.push(fmt::said(&numbers));
    lines.extend((context.reader.is_ops()).then(|| fmt::said(&format!("{}.", of.says()))));
    Notice {
        tone: Tone::Warning,
        lead,
        lines,
        ..Notice::default()
    }
    .into()
}

/// The numbers are those of the last good state of their table.
fn rebuilt(of: &Rebuilding) -> Html {
    Notice {
        lead: "The numbers are being counted again".to_owned(),
        lines: vec![fmt::said(&format!(
            "Since {} UTC. Until it ends, the page has the numbers of {}.",
            fmt::moment(of.since_ms, To::Minute),
            said(&of.good_as_of)
        ))],
        ..Notice::default()
    }
    .into()
}

/// The statistics stand still: the last day that they have, and how many days are missing (docs/spec/web.md#states).
pub(super) fn behind(complete_to: &str, now_ms: i64) -> Option<Html> {
    let last = Date::parse_day(complete_to)?.days();
    let due = now_ms.saturating_sub(LATE_MS).div_euclid(DAY_MS) - 1;
    let days = u64::try_from(due - last).ok().filter(|days| *days > 0)?;
    let days = match days {
        1 => "1 day".to_owned(),
        days => format!("{} days", fmt::count(days)),
    };
    let lead = format!(
        "Statistics are {days} behind: complete to {}",
        said(complete_to)
    );
    Some(
        Notice {
            tone: Tone::Warning,
            lead,
            ..Notice::default()
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the statistics are behind only when a day that had its time is missing: not in the first hours after its
    // end, and with the number of the missing days after them. Source of truth: docs/spec/web.md#states, "Statistics
    // behind"; the days by hand (2026-12-09 is day 20,796 since 1970).
    #[test]
    fn statistics_are_behind_after_their_time() {
        let of = |day: &str, hours: i64| {
            let now_ms = 20_796 * DAY_MS + hours * 3_600_000;
            behind(day, now_ms).map(|notice| notice.as_str().to_owned())
        };
        assert_eq!(of("2026-12-08", 23), None);
        // the day 2026-12-08 is not counted yet at 05:59, and late from 06:00 on
        assert_eq!(of("2026-12-07", 5), None);
        assert!(
            of("2026-12-07", 6)
                .unwrap()
                .contains("Statistics are 1 day behind")
        );
        let late = of("2026-12-05", 12).unwrap();
        assert!(late.contains("are 3 days behind: complete to 5 December 2026"));
        assert_eq!(of("no day", 12), None);
    }

    // Property: each question of the core has its theme in words, under the token that the core writes. Source of truth:
    // the table of docs/spec/web.md#stats-index.
    #[test]
    fn a_theme_has_the_words_of_the_table() {
        let table = include_str!("../../../../../docs/spec/web.md");
        for question in QUESTIONS {
            let (token, name) = words(question.theme);
            assert!(table.contains(&format!("| {name} | `{token}` |")), "{name}");
            let json = serde_json::to_value(question.theme).unwrap();
            assert_eq!(json, token);
        }
    }
}
