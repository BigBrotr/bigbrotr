//! What the record says of one relay, on the tab Collection of its page (docs/spec/web.md#relay): its answers to the spot
//! checks, what it did with the deletion requests, and the events that it was expected to hold. Each is the table that the
//! page of its question has for one relay.

use bigbrotr_core::doc::{
    Citation, Complete, DeletionComplianceDoc, MissingWord, SelectiveAbsenceDoc,
    SelectiveAbsenceItem, SpotChecksDoc,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::ReadError;
use bigbrotr_query::missing::{Part, Reason};
use bigbrotr_query::stats::{
    self, DeletionComplianceAsk, Paging, Range, SelectiveAbsenceAsk, Since, Sort, SpotCheckSort,
    SpotChecksAsk, When,
};

use super::kinds::NOTE;
use super::own::{month_of, of_one};
use super::table::Cell;
use super::{Asks, Counted, Lines, deletion_compliance, selective_absence, spot_checks};
use crate::web::address::Address;
use crate::web::blocks::{Source, failed};
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, last_month, month_before, month_said};
use crate::web::html::Html;
use crate::web::relay_page::Of;
use crate::web::state;

/// The months of a table, the running one with them.
const MONTHS: i64 = 12;
/// The kinds of the month; the page of the question has them all.
const KINDS: u16 = 12;

pub(in crate::web) struct OfRelay {
    /// The first month of the tables, `2026-01`.
    since: String,
    checks: Result<SpotChecksDoc, ReadError>,
    deletions: Result<DeletionComplianceDoc, ReadError>,
    /// Why the deletions are not known, where the cause is not of the relay: it can be of the notes, or of the requests
    /// (kinds 5 and 62).
    no_deletions: Option<Reason>,
    /// Its month, and the events of it.
    absence: Option<(String, Result<SelectiveAbsenceDoc, ReadError>)>,
}

/// A block of the tab, and where its numbers come from.
pub(in crate::web) struct Answered {
    pub id: &'static str,
    pub head: String,
    pub body: Html,
    pub source: Option<Source>,
}

/// The parameters of the block `Q` for the relay `url`.
struct Request<'a> {
    of: &'a Of<'a>,
    context: &'a Context,
    address: Address,
}

impl Request<'_> {
    fn page<Q: Asks>(&self, with: &[(&str, &str)]) -> String {
        self.address.to(Q::PATH, &[], with)
    }

    /// The way to the month `month` of the same question.
    fn month<Q: Asks>(&self, month: &str) -> Cell {
        Cell::name(month, Some(self.page::<Q>(&[("month", month)])))
    }

    fn source<Q: Asks>(&self, view: &str, as_of_ms: i64, with: &[(&str, &str)]) -> Source {
        let json = self.address.to(&format!("/v1{}", Q::PATH), &[], with);
        Source::new(&[view], as_of_ms).of_list(self.context.json(json))
    }
}

/// One read after the other: the tab has others beside these, and a request holds two slots at most
/// (docs/spec/api.md#budget).
pub(in crate::web) async fn read(visit: &Visit, url: &RelayUrl, yesterday: i64) -> OfRelay {
    let (q, budget) = (visit.query(), visit.budget());
    // the months are those of the numbers: on the first days of a month the calendar is ahead of them
    let counted_to = q.counted_to(budget).await.ok().flatten();
    let last = counted_to.map_or(yesterday, |day| yesterday.min(day.into()));
    let since = month_of(month_before(last, MONTHS - 1));
    let range = Range {
        since: When::parse(&since).map_or(Since::Recent, Since::At),
        until: None,
    };
    let checks = SpotChecksAsk {
        range,
        relay: Some(url.clone()),
        sort: SpotCheckSort::Relay,
        ..SpotChecksAsk::default()
    };
    let deletions = DeletionComplianceAsk {
        range,
        relay: Some(url.clone()),
        kinds: vec![NOTE],
        ..DeletionComplianceAsk::default()
    };
    let checks = stats::spot_checks(q, &checks, all(), budget).await;
    let deletions = stats::deletion_compliance(q, &deletions, all(), budget).await;
    let word = deletions.as_ref().ok();
    let word = word.and_then(|doc| state::word("items", &doc.missing));
    let no_deletions = match word {
        // of the relay, where the notes are collected
        Some(MissingWord::NotCollected) => q.skips(&[NOTE]).then(|| Reason {
            text: "this installation does not collect notes (kind 1)".to_owned(),
            fix: None,
        }),
        Some(word) => {
            let here = q.collection().await.ok();
            here.map(|here| visit.context().why(word, Part::Record, &here))
        }
        None => None,
    };
    OfRelay {
        checks,
        deletions,
        no_deletions,
        absence: absence(visit, url, last).await,
        since,
    }
}

/// The last closed month that has a number of the relay: a month is counted some days after its end, so the one before it
/// is there too.
async fn absence(
    visit: &Visit,
    url: &RelayUrl,
    day: i64,
) -> Option<(String, Result<SelectiveAbsenceDoc, ReadError>)> {
    let first = Paging {
        limit: KINDS,
        after: None,
    };
    let last = last_month(&fmt::day(day))?;
    let before = month_of(month_before(fmt::first_of(&last)?, 1));
    let mut found = None;
    for month in [last, before] {
        let (month, range) = of_one(&month)?;
        let ask = SelectiveAbsenceAsk {
            range,
            relay: Some(url.clone()),
            sort: Sort::Events,
            ..SelectiveAbsenceAsk::default()
        };
        let doc = stats::selective_absence(visit.query(), &ask, first, visit.budget()).await;
        let has_none = match &doc {
            Ok(doc) => doc.items.as_ref().is_none_or(|items| items.is_empty()),
            Err(e) => matches!(e, ReadError::NoStatistics(_)),
        };
        if !has_none {
            return Some((month, doc));
        }
        found = found.or(Some((month, doc)));
    }
    found
}

impl OfRelay {
    pub(in crate::web) fn blocks(&self, of: &Of<'_>) -> [Answered; 3] {
        let request = Request {
            of,
            context: of.visit.context(),
            address: Address(vec![("relay".to_owned(), of.url.as_str().to_owned())]),
        };
        [
            of_checks(&request, &self.checks, &self.since),
            of_deletions(
                &request,
                &self.deletions,
                self.no_deletions.as_ref(),
                &self.since,
            ),
            of_absence(&request, self.absence.as_ref()),
        ]
    }
}

fn end_ms(complete: &Complete, citation: &Citation) -> i64 {
    Counted { complete, citation }.as_of_ms()
}

/// What stands in the place of numbers that are not there.
fn no_numbers(of: &Of<'_>, head: &str, e: &ReadError) -> Html {
    match e {
        ReadError::NoStatistics(first) if first.failed.is_some() => super::not_yet(head, first),
        ReadError::NoStatistics(_) => {
            state::block(head, MissingWord::NotYet, &of.why(MissingWord::NotYet))
        }
        e => failed(head, e),
    }
}

/// The words of a block with no row, and the way to every row of a block that has some.
#[derive(askama::Template)]
#[template(
    source = r#"{% if let Some(none) = none %}<p class="say">{{ none }}</p>{% endif %}<p class="cap">{{ fmt::said(what) }} <a href="{{ href }}">{{ more }}</a></p>"#,
    ext = "html"
)]
struct Foot<'a> {
    none: Option<&'a str>,
    what: &'a str,
    href: String,
    more: &'a str,
}

/// A line of its own in a block.
#[derive(askama::Template)]
#[template(source = r#"<p class="say">{{ fmt::said(text) }}</p>"#, ext = "html")]
struct Line<'a> {
    text: &'a str,
}

/// The head of a table inside a block.
#[derive(askama::Template)]
#[template(source = r#"<h3 class="minor">{{ text }}</h3>"#, ext = "html")]
struct Head {
    text: &'static str,
}

fn of_checks(
    request: &Request<'_>,
    doc: &Result<SpotChecksDoc, ReadError>,
    since: &str,
) -> Answered {
    type Page = spot_checks::Answers;
    let head = "Answers to the spot checks";
    let (body, source) = match doc {
        Err(e) => (no_numbers(request.of, head, e), None),
        Ok(doc) => {
            let as_of_ms = end_ms(&doc.complete, &doc.citation);
            let with = [("since", since), ("sort", "relay")];
            let source = request.source::<Page>("bb.id_checks", as_of_ms, &with);
            let body = match state::word("items", &doc.missing) {
                Some(word) => state::block(head, word, &request.of.why(word)),
                None => {
                    let items = doc.items.iter().flat_map(|items| items.iter());
                    let to = |month: &str| request.month::<Page>(month);
                    let table = spot_checks::months(items, doc.params.min_answers, to, None);
                    let foot = Foot {
                        none: table
                            .is_none()
                            .then_some("No event was asked again by its id in the last 12 months."),
                        what: "This installation asked the relay again for events by their ids.",
                        href: request.page::<Page>(&[]),
                        more: "How it is counted",
                    };
                    let lines = table.into_iter().chain([Html::of(&foot)]).collect();
                    Html::of(&Lines { lines })
                }
            };
            (body, Some(source))
        }
    };
    Answered {
        id: "spot-checks",
        head: head.to_owned(),
        body,
        source,
    }
}

fn of_deletions(
    request: &Request<'_>,
    doc: &Result<DeletionComplianceDoc, ReadError>,
    none: Option<&Reason>,
    since: &str,
) -> Answered {
    type Page = deletion_compliance::Targets;
    let head = "Notes that their authors asked to delete";
    let (body, source) = match doc {
        Err(e) => (no_numbers(request.of, head, e), None),
        Ok(doc) => {
            let as_of_ms = end_ms(&doc.complete, &doc.citation);
            let note = NOTE.to_string();
            let with = [("since", since), ("kinds", &*note)];
            let source = request.source::<Page>("bb.deletion_compliance", as_of_ms, &with);
            let body = match state::word("items", &doc.missing) {
                Some(word) => {
                    let why = none.cloned().unwrap_or_else(|| request.of.why(word));
                    state::block(head, word, &why)
                }
                None => {
                    let items = doc.items.iter().flat_map(|items| items.iter());
                    let to = |month: &str| request.month::<Page>(month);
                    let table = deletion_compliance::months(items, None, to, None);
                    let foot = Foot {
                        none: table.is_none().then_some(
                            "No deletion request from this relay named a note of the last 12 months that it held.",
                        ),
                        what: "By the month of the note; told: the relay had it when the request came.",
                        href: request.page::<Page>(&[]),
                        more: "Other kinds and months",
                    };
                    let lines = table.into_iter().chain([Html::of(&foot)]).collect();
                    Html::of(&Lines { lines })
                }
            };
            (body, Some(source))
        }
    };
    Answered {
        id: "deletion-compliance",
        head: head.to_owned(),
        body,
        source,
    }
}

fn of_absence(
    request: &Request<'_>,
    absence: Option<&(String, Result<SelectiveAbsenceDoc, ReadError>)>,
) -> Answered {
    type Page = selective_absence::Expected;
    let name = "Events that the relay was expected to hold";
    let head = absence.map_or(name.to_owned(), |(month, _)| {
        format!("{name}, {}", month_said(month))
    });
    let (body, source) = match absence {
        None => {
            let word = MissingWord::NotYet;
            (state::block(name, word, &request.of.why(word)), None)
        }
        Some((_, Err(e))) => (no_numbers(request.of, name, e), None),
        Some((month, Ok(doc))) => {
            let as_of_ms = end_ms(&doc.complete, &doc.citation);
            let limit = KINDS.to_string();
            let with = [("month", &**month), ("sort", "events"), ("limit", &*limit)];
            let source = request.source::<Page>("bb.selective_absence", as_of_ms, &with);
            let body = match state::word("items", &doc.missing) {
                Some(word) => state::block(name, word, &request.of.why(word)),
                None => {
                    let of_kind = |kind: u16| {
                        let kind = kind.to_string();
                        request.page::<Page>(&[("month", &**month), ("kinds", &*kind)])
                    };
                    let table = selective_absence::by_kind(request.context, doc, of_kind);
                    let is_off = doc
                        .items
                        .iter()
                        .flat_map(|items| items.iter())
                        .any(|item| matches!(item, SelectiveAbsenceItem::NotRecorded(_)));
                    let none = match (&table, is_off) {
                        (Some(_), _) => None,
                        (None, true) => {
                            Some("The relays of an event were not recorded in this month.")
                        }
                        (None, false) => Some("No event of the month was expected on the relay."),
                    };
                    let foot = Foot {
                        none,
                        what: "The kinds with the most expected events come first.",
                        href: request.page::<Page>(&[]),
                        more: "Month by month",
                    };
                    let limit = selective_absence::limit_of(doc);
                    let limit = limit.map(|limit| Html::of(&Line { text: &limit }));
                    let authors = selective_absence::authors(request.context, doc, None);
                    let authors = authors.into_iter().flat_map(|table| {
                        let text = selective_absence::AUTHORS_HEAD;
                        [Html::of(&Head { text }), table]
                    });
                    // the other causes stand before the first number
                    let causes = table
                        .is_some()
                        .then(|| selective_absence::other_causes(doc));
                    let lines = causes.into_iter().chain(limit).chain(table);
                    let lines = lines.chain(authors).chain([Html::of(&foot)]).collect();
                    Html::of(&Lines { lines })
                }
            };
            (body, Some(source))
        }
    };
    Answered {
        id: "selective-absence",
        head,
        body,
        source,
    }
}
