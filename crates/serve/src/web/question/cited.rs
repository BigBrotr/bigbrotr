//! `/stats/cited`: the events that the most different authors referred to on one insert day (`bigbrotr.stats.cited/1`). It
//! has no chart: a day is a list. No event is hidden or judged, and one that is not in the record says so.

use askama::Template;
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{AuthorRankRun, CitedDoc, CitedEvent, Missing, Only, Reference};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, CitedAsk, Paging, insert_day};

use super::own::Own;
use super::{Answered, Asks, Block, Body, Counted, Question, said};
use crate::http::params::{self, Params};
use crate::web::LOOKED_UP;
use crate::web::blocks::{Answer, Choice, Choices, Source};
use crate::web::events::{Content, content, marks};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::html::Html;
use crate::web::page::Place;
use crate::web::person::Person;
use crate::web::rank;
use crate::web::state;

const HOW: [&str; 4] = [
    "The day is that of the arrival here, not the date that an author wrote: every published event that this installation got \
     on it for the first time, whatever its date.",
    "An author counts once for an event, in each number, however often they refer to it. The author of the event does not count.",
    "A reply is a note or a comment (kinds 1 and 1111) with the event as its parent, a quote is a q tag in one, a reaction is \
     kind 7, a repost is kind 6 or 16. For a zap the author is the service that signed the receipt (kind 9735): the payer that \
     a receipt names is a claim, and does not count.",
    "The table keeps the 1,000 most cited events of each day, for each kind of reference and for all of them.",
];
/// The most events of a page, which has the first line of each.
const MOST: u16 = 100;
/// The bytes that the text of an event takes on the page: 100 of them, with every number, are its 100 KB
/// (docs/spec/web.md#speed).
const LINE: usize = 80;

/// Each reference with its choice, and what the authors did, what others do and what one event does.
const REFERENCES: [(Reference, &str, [&str; 3]); 6] = [
    (
        Reference::Any,
        "all",
        ["referred to", "refer to", "refers to"],
    ),
    (
        Reference::Reply,
        "replies",
        ["replied to", "reply to", "replies to"],
    ),
    (Reference::Quote, "quotes", ["quoted", "quote", "quotes"]),
    (
        Reference::Reaction,
        "reactions",
        ["reacted to", "react to", "reacts to"],
    ),
    (
        Reference::Repost,
        "reposts",
        ["reposted", "repost", "reposts"],
    ),
    (
        Reference::Zap,
        "zaps",
        ["signed a zap receipt for", "zap", "is a zap receipt for"],
    ),
];

pub(super) struct Cited {
    own: Own,
    ask: CitedAsk,
}

pub(super) struct Read {
    doc: CitedDoc,
    /// The day before has a list too.
    has_before: bool,
}

/// A number of each event, the word of its column, and its field.
type Column = (&'static str, &'static str, fn(&CitedEvent) -> Option<u64>);

const COLUMNS: [Column; 6] = [
    ("ranked", "items.ranked", |item| item.ranked),
    ("replies", "items.replies", |item| item.replies),
    ("quotes", "items.quotes", |item| item.quotes),
    ("reactions", "items.reactions", |item| item.reactions),
    ("reposts", "items.reposts", |item| item.reposts),
    ("zaps", "items.zaps", |item| item.zaps),
];

struct Row {
    authors: String,
    counts: Vec<String>,
    id: String,
    /// None for an event that is not in the record, or that was not looked up.
    stored: Option<Stored>,
    /// Whether the time of the page ended before the event was looked up.
    is_unread: bool,
}

struct Stored {
    author: Option<Person>,
    /// The way to its page.
    kind: Html,
    kind_name: &'static str,
    content: Content,
    marks: Vec<&'static str>,
}

#[derive(Template)]
#[template(path = "cited.html")]
struct List<'a> {
    /// The columns that have a number.
    columns: Vec<&'a str>,
    rows: Vec<Row>,
}

impl Asks for Cited {
    const NAME: &'static str = "cited";
    const PATH: &'static str = "/stats/cited";
    const NUMBERS: &'static str = "The events that others refer to";
    const GO_ON: [Go; 3] = [
        Go::Question("zaps"),
        Go::Question("events"),
        Go::Place(Place::Ranking),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Cited {
        let ask = CitedAsk {
            reference: p.one("reference", params::word).unwrap_or_default(),
            only: p.one("only", params::word),
            as_of: p.one("as_of", insert_day),
        };
        Cited { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let doc = stats::cited(q, &self.ask, self.own.opening(LOOKED_UP, MOST), budget).await?;
        // the first day of the record has none before it, and its link would lead to an error
        let before = Date::parse_day(&doc.citation.cut.as_of).map(|day| day.days() - 1);
        let before = before.and_then(|day| u16::try_from(day).ok());
        let has_before = match before {
            Some(day) => {
                let ask = CitedAsk {
                    as_of: Some(day),
                    ..self.ask
                };
                let one = Paging {
                    limit: 1,
                    after: None,
                };
                stats::cited(q, &ask, one, budget).await.is_ok()
            }
            None => false,
        };
        Ok(Read { doc, has_before })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        Question {
            choices: Choices {
                groups: vec![("Counted", self.references()), ("Listed", self.listed())],
            },
            fields: vec![
                own.field("as_of", "Insert day", "2026-12-08"),
                own.field(
                    "reference",
                    "Reference",
                    "reply, quote, reaction, repost, zap",
                ),
            ],
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.doc;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let as_of = &*doc.citation.cut.as_of;
        let items = || doc.items.iter().flatten();
        let mut question = Question {
            answer: self.answer(doc),
            nothing: Some(self.nothing(as_of)),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            what: Some("list"),
            sources: self.sources(context, doc, counted.as_of_ms()),
            next: doc
                .page
                .next
                .as_deref()
                .map(|next| self.own.to(&[], &[("cursor", next)])),
            ..self.question()
        };
        question
            .choices
            .groups
            .insert(0, ("Insert day", self.days(read)));
        if items().next().is_none() {
            return (question, counted);
        }
        let mut under = vec![
            Html::text("Authors are keys: one person can hold many."),
            Html::text("The numbers are those of this record, not of the whole network."),
        ];
        under.extend(doc.ranking.as_ref().map(|run| ranked_by(context, run)));
        under.extend(not_here(&doc.missing));
        question.under = under;
        question.parts.push(Block {
            id: "events",
            head: format!("The most cited events of {}", said(as_of)),
            body: Body::Html(list(context, items())),
            is_wide: true,
        });
        (question, counted)
    }
}

/// `content` in at most `LINE` bytes of the page, where a mark of HTML takes five.
fn short(content: Content) -> Content {
    let Content::Text(text) = content else {
        return content;
    };
    // the sign of a text that is cut already
    let most = LINE + '…'.len_utf8();
    let mut bytes = 0;
    let over = text.char_indices().find(|(_, c)| {
        bytes += match c {
            '&' | '<' | '>' | '"' | '\'' => 5,
            c => c.len_utf8(),
        };
        bytes > most
    });
    let head = over.and_then(|(at, _)| text.get(..at));
    let head = head.map(|head| format!("{head}…"));
    Content::Text(head.unwrap_or(text))
}

/// Which ranking the column of the ranked authors is of.
fn ranked_by(context: &Context, run: &AuthorRankRun) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"Ranked: the authors that {% if let Some(href) = href %}<a href="{{ href }}">run {{ run }} of the ranking</a>{% else %}run {{ run }} of the ranking{% endif %}, counted to <span class="d nowrap">{{ as_of }}</span>, puts closer to its seeds than a key picked at random."#,
        ext = "html"
    )]
    struct RankedBy<'a> {
        href: Option<String>,
        run: Html,
        as_of: &'a str,
    }
    Html::of(&RankedBy {
        href: context.to(rank::PATH, ""),
        run: fmt::number(run.run),
        as_of: &run.as_of,
    })
}

/// The numbers that the list does not have, each with its word.
fn not_here(missing: &Missing) -> Option<Html> {
    let of = COLUMNS.iter().filter_map(|(name, field, _)| {
        // no ranking is no gap: an installation has none until somebody gives it seeds
        let word = missing.0.iter().find(|(path, _)| path == field)?.1;
        (*name != "ranked").then(|| format!("{name} ({})", word.label()))
    });
    let of: Vec<String> = of.collect();
    (!of.is_empty()).then(|| Html::text(&format!("Not here: {}.", of.join(", "))))
}

fn list<'a>(context: &Context, items: impl Iterator<Item = &'a CitedEvent> + Clone) -> Html {
    let has = |(_, _, count): &&Column| items.clone().any(|item| count(item).is_some());
    let columns: Vec<&Column> = COLUMNS.iter().filter(has).collect();
    let row = |item: &CitedEvent| Row {
        authors: fmt::count(item.authors),
        counts: {
            let counts = columns.iter().map(|(_, _, count)| count(item));
            counts
                .map(|n| n.map(fmt::count).unwrap_or_default())
                .collect()
        },
        id: item.id.clone(),
        is_unread: item.stored.is_none(),
        stored: item.event.as_ref().map(|event| Stored {
            author: Person::of(&event.pubkey, None),
            kind: context.kind_link(event.kind),
            kind_name: Kind(event.kind).name(),
            content: short(content(event, item.marks.as_ref(), LINE)),
            marks: item.marks.as_ref().map(marks).unwrap_or_default(),
        }),
    };
    Html::of(&List {
        rows: items.clone().map(row).collect(),
        columns: columns.iter().map(|(name, ..)| *name).collect(),
    })
}

impl Cited {
    fn verbs(&self) -> [&'static str; 3] {
        let mut of = REFERENCES.iter();
        of.find(|(reference, ..)| *reference == self.ask.reference)
            .map_or(REFERENCES[0].2, |(_, _, verbs)| *verbs)
    }

    /// In the place of a list with no event: none of what was asked for, and not none at all.
    fn nothing(&self, as_of: &str) -> (String, String) {
        let [_, others, one] = self.verbs();
        let (among, what) = match self.ask.only {
            Some(Only::Stored) => (" in this record", "an event of this record"),
            None => ("", "another one"),
        };
        (
            format!("No event{among} that others {others}"),
            format!(
                "No published event that arrived here on {} {one} {what}.",
                said(as_of)
            ),
        )
    }

    fn references(&self) -> Vec<Choice> {
        let of = REFERENCES.map(|(reference, text, _)| {
            let word = match reference {
                Reference::Any => "",
                reference => reference.word(),
            };
            Choice {
                text: text.to_owned(),
                href: self.own.to(&["cursor"], &[("reference", word)]),
                is_here: self.ask.reference == reference,
            }
        });
        of.into()
    }

    fn listed(&self) -> Vec<Choice> {
        let of = [
            ("every event", None),
            ("in this record", Some(Only::Stored)),
        ];
        let of = of.map(|(text, only)| Choice {
            text: text.to_owned(),
            href: self
                .own
                .to(&["cursor"], &[("only", only.map_or("", Only::word))]),
            is_here: self.ask.only == only,
        });
        of.into()
    }

    /// The day of the list, the one before it and the one after it. The newest one has an address with no day.
    fn days(&self, read: &Read) -> Vec<Choice> {
        let doc = &read.doc;
        let of = |day: &str| Date::parse_day(day).map(Date::days);
        let (Some(here), Some(newest)) =
            (of(&doc.citation.cut.as_of), of(&doc.complete.complete_to))
        else {
            return Vec::new();
        };
        let to = |day: i64| {
            let as_of = if day == newest {
                String::new()
            } else {
                fmt::day(day)
            };
            self.own.to(&["cursor"], &[("as_of", &*as_of)])
        };
        let choice = |text: String, day| Choice {
            text,
            href: to(day),
            is_here: day == here,
        };
        let before = read
            .has_before
            .then(|| choice("the day before".to_owned(), here - 1));
        let after = (here < newest).then(|| choice("the day after".to_owned(), here + 1));
        let own = choice(fmt::day_said(here), here);
        before.into_iter().chain([own]).chain(after).collect()
    }

    /// The authors of the first event of the day.
    fn answer(&self, doc: &CitedDoc) -> Option<Answered> {
        let first = doc.items.as_ref()?.first()?;
        if self.own.page.after().is_some() {
            // the first one of a later page is no answer, and the page is there all the same
            return Some(Html::default().into());
        }
        let who = match self.ask.reference {
            Reference::Zap => fmt::things(first.authors, "service"),
            _ => fmt::things(first.authors, "author"),
        };
        let which = match self.ask.only {
            Some(Only::Stored) => "the most cited event in this record",
            None => "the most cited event",
        };
        let answer = Answer {
            value: fmt::number(first.authors).into(),
            words: fmt::said(&format!(
                "{who} {} {which}, on {}",
                self.verbs()[0],
                said(&doc.citation.cut.as_of)
            )),
            ..Answer::default()
        };
        Some(answer.into())
    }

    fn sources(&self, context: &Context, doc: &CitedDoc, as_of_ms: i64) -> Vec<Source> {
        let limit = self.own.opening(LOOKED_UP, MOST).limit.to_string();
        let sql = format!(
            "SELECT id, authors, ranked, replies, quotes, reactions, reposts, zaps\nFROM bb.cited_day\nWHERE insert_day = '{}' AND reference = '{}'\nORDER BY authors DESC, id\nLIMIT {limit}",
            doc.citation.cut.as_of,
            self.ask.reference.word()
        );
        let source = Source {
            // the statement has the first page of the whole list
            sql: (self.ask.only.is_none() && !self.own.address.has("cursor")).then_some(sql),
            ..Source::new(&["bb.cited_day"], as_of_ms)
                .of_list(context.json(self.own.document(&[], &[("limit", &*limit)])))
        };
        vec![source]
    }
}
