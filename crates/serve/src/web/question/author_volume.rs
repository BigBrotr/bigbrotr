//! `/stats/author-volume`: how many keys signed an event of a kind each month, and how the events of a month are spread over
//! the keys of each kind, NIP or family (`bigbrotr.stats.author_volume/1`).

use bigbrotr_core::doc::{AuthorVolume, AuthorVolumeDoc, AuthorVolumeThen, By, Compare, Period};
use bigbrotr_core::kinds::ONE_TIME_KEY;
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, AuthorVolumeAsk, GroupsAsk, Sort, insert_day};

use super::count::{
    AnswerMonth, Denominator, Said, Then, against, heads, kind_said, reading, then_said,
};
use super::kinds::{Kinds, NOTE, listed};
use super::newest::{Newest, Room, newest};
use super::one_month::both_if_counted;
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, Point, State, ended_by, months_failed};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{ANSWER, CHART, Choice, Choices, Source, TABLE, failed};
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the table of a month; the document has them all.
const ROWS: usize = 20;

const HOW: [&str; 4] = [
    "A key counts once in each kind, NIP or family of a month, in the month that the author wrote in the event (created_at). \
     So the keys of a family are not the sum of its kinds. A month is counted after its end.",
    "In no other: the keys whose every event of the month is of that kind, NIP or family.",
    "The 10, 100 and 1,000 most active: the share of the events that these keys signed. Where a kind has no more keys than \
     that, it is 100 %.",
    "The kinds that one-time keys sign ({one_time}) are left out: each of their events has a key of its own.",
];

pub(super) struct Volume {
    own: Own,
    ask: AuthorVolumeAsk,
    kinds: Kinds,
}

pub(super) struct Read {
    over_time: AuthorVolumeDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    month: Option<OfMonth>,
    /// The last insert day of the months that are counted.
    counted_to: String,
}

/// The month of the answer.
struct OfMonth {
    month: String,
    /// The keys of the kinds against those of another month.
    total: Result<AuthorVolumeDoc, ReadError>,
    /// Each kind, NIP or family of it.
    parts: Result<AuthorVolumeDoc, ReadError>,
}

impl Asks for Volume {
    const NAME: &'static str = "author_volume";
    const PATH: &'static str = "/stats/author-volume";
    const NUMBERS: &'static str = "The keys of each kind";
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Volume {
        let kinds = Kinds::of(p);
        let ask = AuthorVolumeAsk {
            range: range(p),
            groups: GroupsAsk {
                by: p.one("by", params::word).unwrap_or_default(),
                kinds: Vec::new(),
                families: p.list("family", params::word),
            },
            sort: Sort::Events,
            compare: p.one("compare", params::word),
            as_of: p.one("as_of", insert_day),
        };
        if !ask.groups.families.is_empty() && ask.groups.by != By::Kind {
            p.refuse(
                "family",
                "only with by=kind: the keys of a family have one count",
            );
        }
        Volume { own, ask, kinds }
    }

    fn own(&self) -> &Own {
        &self.own
    }

    fn own_mut(&mut self) -> &mut Own {
        &mut self.own
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let of_kinds = AuthorVolumeAsk {
            groups: GroupsAsk {
                by: By::Kind,
                kinds: self.kinds.shown(),
                families: Vec::new(),
            },
            sort: Sort::Start,
            ..self.ask.clone()
        };
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = AuthorVolumeAsk {
                range,
                ..of_kinds.clone()
            };
            async move { stats::author_volume(q, &ask, paging, budget).await }
        };
        let rows = of_kinds.groups.kinds.len();
        let Newest {
            doc: over_time,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        let months = if over_time.page.next.is_some() {
            let ask = AuthorVolumeAsk {
                groups: GroupsAsk {
                    kinds: vec![self.kinds.first()],
                    ..of_kinds.groups.clone()
                },
                compare: None,
                ..of_kinds.clone()
            };
            Some(stats::author_volume(q, &ask, all(), budget).await?)
        } else {
            None
        };
        let kind = Some(self.kinds.first());
        let counted = [Some(&over_time), months.as_ref()].into_iter().flatten();
        let counted = counted.flat_map(|doc| doc.items.iter().flatten());
        let counted = counted.filter(|item| item.group.kind == kind);
        let counted = counted.map(|item| &*item.month);
        let goes_on = months.as_ref().is_some_and(|doc| doc.page.next.is_some());
        let counted_to = over_time.complete.complete_to.clone();
        let as_of = ended_by(&counted_to, true);
        let Some((month, range)) = self.own.month_of_answer(&as_of, counted, goes_on) else {
            return Ok(Read {
                over_time,
                earlier,
                month: None,
                counted_to,
            });
        };
        let total = AuthorVolumeAsk {
            range,
            compare: self.ask.compare.or(Some(Compare::Previous)),
            ..of_kinds
        };
        let parts = AuthorVolumeAsk {
            range,
            compare: None,
            ..self.ask.clone()
        };
        let total = stats::author_volume(q, &total, all(), budget);
        let parts = stats::author_volume(q, &parts, all(), budget);
        let numbers = both_if_counted(visit, total, parts).await;
        let counted_to = match &numbers {
            Some(_) => counted_to,
            None => fmt::last_day(&month).map_or(counted_to, fmt::day),
        };
        Ok(Read {
            over_time,
            earlier,
            month: numbers.map(|(total, parts)| OfMonth {
                month,
                total,
                parts,
            }),
            counted_to,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(false);
        fields.push(own.field("kinds", "Only the kinds", "1, 30023"));
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("Kinds", self.kinds.choices(own)),
                    ("The numbers", own.compared()),
                ],
            },
            fields,
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.over_time;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
        };
        let kind = self.kinds.first();
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            answer: self.answer(doc, read.month.as_ref()),
            nothing: Some(Self::counted(doc, &read.counted_to).nothing(
                format!("No {} seen", self.what(0)),
                &self.own,
                Some(kind),
                span,
            )),
            silent: state::word("items", &doc.missing),
            how: HOW
                .map(|line| fmt::said(&line.replace("{one_time}", &listed(&ONE_TIME_KEY))))
                .into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question()
        };
        if question.silent.is_none() {
            let (over_time, next) = self.over_time(doc, &read.counted_to);
            question.draw(over_time, &counted, next);
        }
        if let Some(of) = &read.month {
            let line = of.total.as_ref().ok();
            let line = line.and_then(|total| {
                let has_number = total.items.iter().flatten().next().is_some();
                Denominator::of(&total.coverage, &of.month, has_number)
            });
            question.under.extend(line.map(|line| line.line(context)));
            question.parts.extend(self.parts(context, of));
        }
        (question, counted)
    }
}

impl Volume {
    pub(super) fn periods(doc: &AuthorVolumeDoc) -> Periods<'_> {
        Periods {
            period: Period::Month,
            as_of: &doc.complete.complete_to,
            coverage: Some(&doc.coverage),
            failed: months_failed(&doc.complete),
            is_after_end: true,
            skipped: &doc.skipped_kinds,
            left_out: &doc.left_out_kinds,
            none: "no key seen",
        }
    }

    /// `periods` up to the last month that is counted.
    fn counted<'a>(doc: &'a AuthorVolumeDoc, counted_to: &'a str) -> Periods<'a> {
        Periods {
            as_of: counted_to,
            ..Self::periods(doc)
        }
    }

    /// `keys that published a note`, the words after the number `n`.
    fn what(&self, n: u64) -> String {
        let keys = fmt::things(n, "key");
        match self.kinds.first() {
            NOTE => format!("{keys} that published a note"),
            kind => format!("{keys} that signed {}", kind_said(kind)),
        }
    }

    fn over_time<'a>(
        &self,
        doc: &'a AuthorVolumeDoc,
        counted_to: &'a str,
    ) -> (OverTime<'a>, Option<String>) {
        let periods = Self::counted(doc, counted_to);
        let items = || doc.items.iter().flatten();
        let starts = items().map(|item| &*item.month);
        let (last, next) = self.own.cut(doc.page.next.as_deref(), starts);
        let line = |kind: u16| {
            let own = || {
                let of_kind = items().filter(move |item| item.group.kind == Some(kind));
                of_kind.filter(|item| Some(&*item.month) != last)
            };
            let start = |item: &AuthorVolume| format!("{}-01", item.month);
            let cells = |item: &AuthorVolume| {
                let authors = |then: &AuthorVolumeThen| fmt::count(then.numbers.authors);
                let cells = against(item.against.as_ref(), authors);
                Some((Date::parse_day(&start(item))?.days(), cells))
            };
            let points = own().filter_map(|item| periods.point(&start(item), item.numbers.authors));
            Line {
                name: kind_said(kind),
                kind: Some(kind),
                values: points.map(|point| point.drawn()).collect(),
                beside: own().filter_map(cells).collect(),
            }
        };
        let over_time = OverTime {
            periods,
            what: "Keys that signed an event of the kind",
            unit: "keys",
            span: self.own.span(&doc.range, Period::Month),
            most_days: MOST_DAYS,
            lines: self.kinds.shown().into_iter().map(line).collect(),
            is_one_whole: false,
            is_compared: self.ask.compare.is_some(),
            heads: heads(self.ask.compare),
        };
        (over_time, next)
    }

    fn answer(&self, doc: &AuthorVolumeDoc, of: Option<&OfMonth>) -> Option<Answered> {
        let kind = self.kinds.first();
        let own = doc.items.iter().flatten();
        let own = own.filter(|item| item.group.kind == Some(kind));
        let points: Vec<Point> = own
            .filter_map(|item| {
                let periods = Self::periods(doc);
                periods.point(&format!("{}-01", item.month), item.numbers.authors)
            })
            .collect();
        let month = of.map(|of| AnswerMonth {
            month: &of.month,
            now: of.total.as_ref().map(|total| self.now(total)),
            state: of.total.as_ref().map_or(State::Whole, |total| {
                Self::periods(total).state_of_month(&of.month)
            }),
        });
        let item = of.and_then(|of| self.item(of.total.as_ref().ok()?));
        let said = Said {
            period: Period::Month,
            what: &|n| self.what(n),
            of: "The keys",
            also: item.map(|item| {
                let share = fmt::share(item.numbers.top100_share);
                (
                    share,
                    "of these events are from the 100 most active keys".to_owned(),
                )
            }),
        };
        said.answer(&points, month.as_ref())
    }

    /// The first kind of the page in a document of one month.
    fn item<'a>(&self, total: &'a AuthorVolumeDoc) -> Option<&'a AuthorVolume> {
        let kind = Some(self.kinds.first());
        total
            .items
            .as_ref()?
            .iter()
            .find(|item| item.group.kind == kind)
    }

    fn now(&self, total: &AuthorVolumeDoc) -> Option<(u64, Option<Then>)> {
        let item = self.item(total)?;
        let then = item.against.as_ref().and_then(|against| {
            let then = against.compared.as_ref()?;
            Some(Then {
                value: then.numbers.authors,
                month: then_said(&format!("{}-01", then.month), self.ask.compare),
                reading: reading(
                    &total.coverage,
                    (&then.month, &item.month),
                    against.coverage_changed,
                ),
            })
        });
        Some((item.numbers.authors, then))
    }

    /// Each kind, NIP or family of the month, the one with the most events first.
    fn parts(&self, context: &Context, of: &OfMonth) -> Option<Block> {
        let heads = [
            Head::Words(match self.ask.groups.by {
                By::Nip => "Defined by",
                By::Family => "Family of kinds",
                _ => "Kind",
            }),
            Head::Number("Keys"),
            Head::Number("Their events"),
            Head::Number("Keys in no other"),
            Head::Number("Events of the 10 most active"),
            Head::Number("Of the 100"),
            Head::Number("Of the 1,000"),
        ];
        let own = &self.own;
        let head = format!(
            "How the events are spread over the keys, {}",
            month_said(&of.month)
        );
        let block = |html| Block {
            id: "parts",
            head,
            body: Body::Html(html),
            is_wide: true,
        };
        let parts = match &of.parts {
            Ok(parts) => parts,
            Err(e) => return Some(block(failed("How the events are spread", e))),
        };
        let items = parts.items.as_ref().filter(|items| !items.is_empty())?;
        let row = |item: &AuthorVolume| {
            let n = &item.numbers;
            let mut keys = Cell::from(fmt::number(n.authors));
            let name = match (item.group.kind, item.group.family, &item.group.nip) {
                (Some(kind), ..) => {
                    let href = own.to(&["cursor"], &[("kinds", &kind.to_string())]);
                    keys = Cell::counted(fmt::number(n.authors), href);
                    Cell::kind(context, kind)
                }
                (None, Some(family), _) => {
                    let with = [("family", family.as_str())];
                    Cell::name(
                        family.as_str(),
                        Some(own.to(&["by", "cursor"], &with) + "#parts"),
                    )
                }
                (None, None, Some(Some(nip))) => Cell::name(&format!("NIP-{nip}"), None),
                (None, None, Some(None)) => Cell::name("no NIP", None),
                (None, None, None) => Cell::name("every kind", None),
            };
            let numbers = [
                fmt::number(n.events),
                fmt::number(n.in_no_other),
                fmt::share(n.top10_share),
                fmt::share(n.top100_share),
                fmt::share(n.top1000_share),
            ];
            let first = [name, keys].into_iter();
            first.chain(numbers.map(Cell::from)).collect()
        };
        let table = Table {
            what: "The keys and the events of each kind, NIP or family",
            heads: &heads,
            rows: items.iter().take(ROWS).map(row).collect(),
        };
        let here = self.ask.groups.by;
        let by = [
            ("by kind", By::Kind),
            ("by NIP", By::Nip),
            ("by family", By::Family),
            ("all together", By::All),
        ];
        let family = own.given("family");
        let by = by.map(|(text, by)| Choice {
            text: text.to_owned(),
            href: own.to(&["family", "cursor"], &[("by", by_word(by))]) + "#parts",
            is_here: here == by && family.is_none(),
        });
        let family = family.map(|family| Choice {
            text: format!("the kinds of {family}"),
            href: own.to(&["cursor"], &[]) + "#parts",
            is_here: true,
        });
        let by = by.into_iter().chain(family).collect();
        let groups = vec![("What is counted together", by)];
        let mut lines = vec![Choices { groups }.into(), table.into()];
        if items.len() > ROWS || parts.page.next.is_some() {
            lines.push(rest(context.json(self.of_parts(&of.month))));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    /// The document of the table of a month.
    fn of_parts(&self, month: &str) -> String {
        let with = [("month", month), ("sort", "events")];
        let without = ["since", "until", "kinds", "compare", "limit", "cursor"];
        self.own.document(&without, &with)
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.author_volume_month", "bb.coverage_month"];
        let source = |of, read: Option<&AuthorVolumeDoc>, json: String| {
            let source = Source::new(&views, as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let with = [("kinds", &*kinds), ("limit", &*limit)];
        let document = self
            .own
            .document_after(read.earlier.as_ref(), &["by", "family"], &with);
        let (from, to) = self.own.span(&read.over_time.range, Period::Month);
        let sql = format!(
            "SELECT month, kind, authors, events, in_no_other, top10 / events AS top10_share\nFROM bb.author_volume_month\nWHERE scope = 'kind' AND events_min IS NULL AND kind IN ({kinds}) AND month >= '{}' AND month <= '{}'\nORDER BY month, kind",
            fmt::day(from),
            fmt::day(to)
        );
        let mut sources = vec![Source {
            sql: Some(sql),
            ..source(CHART, Some(&read.over_time), document)
        }];
        if let Some(of) = &read.month {
            let compare = self.ask.compare.unwrap_or(Compare::Previous).as_str();
            let with = [
                ("by", ""),
                ("family", ""),
                ("kinds", &*kinds),
                ("compare", compare),
            ];
            let document = self.own.of_month(&of.month, &with);
            sources.push(source(ANSWER, of.total.as_ref().ok(), document));
            let document = self.of_parts(&of.month);
            sources.push(source(TABLE, of.parts.as_ref().ok(), document));
        }
        sources
    }
}

/// The value of `by`; none for the start value.
fn by_word(by: By) -> &'static str {
    match by {
        By::Kind => "",
        By::Nip => "nip",
        By::Family => "family",
        By::All => "all",
    }
}

/// Under a table that has a part of the rows of its document: those with the most events, but a name can be too long for
/// the room that is left.
pub(super) fn rest(json: Option<String>) -> Html {
    rest_of("events", json)
}

/// The same with the most of `what`.
pub(super) fn rest_of(what: &'static str, json: Option<String>) -> Html {
    #[derive(askama::Template)]
    #[template(
        source = r#"<p class="more">Not every row has its room here: those with the most {{ what }} come first. {% if let Some(json) = json %}<a href="{{ json }}">Every row, page by page, as JSON</a>{% else %}The document of the API has every row.{% endif %}</p>"#,
        ext = "html"
    )]
    struct Rest {
        what: &'static str,
        json: Option<String>,
    }
    Html::of(&Rest { what, json })
}
