//! `/stats/deletion-compliance`: what each relay did with the events that a deletion request of their author names, when the
//! request reached it (`bigbrotr.stats.deletion_compliance/1`).

use bigbrotr_core::doc::{
    DeletionCompliance, DeletionComplianceDoc, DeletionComplianceItem, MissingWord, Period,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, DeletionComplianceAsk, Sort};

use super::kinds::Kinds;
use super::one_month::{ByMonth, Found, RELAYS, found, months_of, not_recorded};
use super::over_time::json_of;
use super::own::{Own, relay_is};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table, by_month};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::deletion_compliance_of;
use crate::http::params::Params;
use crate::web::blocks::{Answer, Choices, Shown, Source};
use crate::web::chart::{self, Part, Share};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

const HOW: [&str; 4] = [
    "A relay is here only when it gave the request itself: a relay that never had it cannot follow it. Told are the events \
     that the relay held when the request came, in the month that the author wrote in the event (created_at).",
    "Still served: the relay gave the event again after the request. Still announced: an audit found it in the set of the \
     relay. Removed: the relay no longer gave it to a check, or an audit found it gone.",
    "Not known: no check and no audit looked at the event after the request. It says nothing of the relay.",
    "The newest thing that is known an hour or more after the request counts. A month is counted after its end, and again when \
     its numbers move.",
];

const WHAT: [Head; 6] = [
    Head::Number("Told"),
    Head::Bar,
    Head::Number("Still served"),
    Head::Number("Still announced"),
    Head::Number("Removed"),
    Head::Number("Not known"),
];

pub(super) struct Targets {
    own: Own,
    ask: DeletionComplianceAsk,
    kinds: Kinds,
}

impl Asks for Targets {
    const NAME: &'static str = "deletion_compliance";
    const PATH: &'static str = "/stats/deletion-compliance";
    const NUMBERS: &'static str = "The answers of the relays to the deletion requests";
    const GO_ON: [Go; 3] = [
        Go::Question("deletions"),
        Go::Question("spot_checks"),
        Go::Question("no_holder_left"),
    ];
    type Read = Found<DeletionComplianceDoc>;

    fn rows(&self) -> u16 {
        match self.ask.relay {
            Some(_) => all().limit,
            None => RELAYS,
        }
    }

    fn of(own: Own, p: &mut Params) -> Targets {
        let kinds = Kinds::of(p);
        let ask = DeletionComplianceAsk {
            kinds: kinds.shown(),
            ..deletion_compliance_of(p)
        };
        Targets { own, ask, kinds }
    }

    async fn read(&self, visit: &Visit) -> Result<Self::Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(self.rows());
        let read = |range, is_one: bool| {
            let sort = if is_one { Sort::Events } else { Sort::Start };
            let ask = DeletionComplianceAsk {
                range,
                sort,
                ..self.ask.clone()
            };
            // the month of one relay is on no later page
            let paging = match is_one && self.ask.relay.is_some() {
                true => all(),
                false => paging,
            };
            async move { stats::deletion_compliance(q, &ask, paging, budget).await }
        };
        match self.ask.relay {
            Some(_) => {
                let rows = self.ask.kinds.len();
                months_of(&self.own, self.ask.range, rows, read).await
            }
            None => found(visit, &self.own, self.ask.range, read).await,
        }
    }

    fn question(&self) -> Question {
        self.question_of(None)
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Self::Read) -> (Question, Counted<'a>) {
        let (doc, month) = (&read.doc, read.month.as_deref());
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            nothing: Some(periods(doc).nothing(
                format!(
                    "{} {} as the deletion request for it came",
                    match self.ask.relay {
                        Some(_) => "The relay held no",
                        None => "No relay held a",
                    },
                    self.kinds.things(1)
                ),
                &self.own,
                Some(self.kinds.first()),
                span,
            )),
            silent: doc.silent(),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question_of(month)
        };
        let has_kinds = self.ask.kinds.len() > 1;
        if self.ask.relay.is_some() {
            question.next = self.own.next_of(None, doc.page.next.as_deref());
            question.what = Some("list of the months");
            question.answer = self.answer(items(read.of_answer()), month);
            let json = json_of(&question.sources).map(str::to_owned);
            let to = |month: &str| self.own.month_cell(month, periods(doc).state_of(month));
            let every = doc.items.iter().flat_map(|items| items.iter());
            let table = months(every, has_kinds.then_some(context), to, json.as_deref());
            question.parts.extend(table.map(|table| Block {
                id: "months",
                head: "Month by month".to_owned(),
                body: Body::Html(table),
                is_wide: true,
            }));
            return (question, counted);
        }
        question.next = self.own.next_of(month, doc.page.next.as_deref());
        question.what = Some("list of the relays");
        if let Some(month) = month.filter(|_| items(doc).next().is_some()) {
            question.nothing = None;
            let kind = has_kinds.then_some(Head::Words("Kind"));
            let heads: Vec<Head> = [Head::Words("Relay")]
                .into_iter()
                .chain(kind)
                .chain(WHAT)
                .collect();
            let row = |item: &DeletionCompliance| {
                let kind = has_kinds.then(|| Cell::kind(context, item.kind));
                let name = [self.own.relay_cell(&item.relay)];
                name.into_iter().chain(kind).chain(what(item)).collect()
            };
            let table = Table {
                what: "What each relay did with the events that a deletion request names",
                heads: &heads,
                rows: items(doc).map(row).collect(),
            };
            question.parts.push(Block {
                id: "relays",
                head: format!("Each relay, {}", month_said(month)),
                body: Body::Html(with_key(table.into())),
                is_wide: true,
            });
        }
        (question, counted)
    }
}

fn items(doc: &DeletionComplianceDoc) -> impl Iterator<Item = &DeletionCompliance> {
    let items = doc.items.iter().flat_map(|items| items.iter());
    items.filter_map(|item| match item {
        DeletionComplianceItem::Counted(item) => Some(item),
        DeletionComplianceItem::NotRecorded(_) => None,
    })
}

fn periods(doc: &DeletionComplianceDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: true,
        skipped: &[],
        left_out: &[],
        none: "no request seen",
    }
}

/// Nothing looked at any of the events after the request.
fn is_unknown(item: &DeletionCompliance) -> bool {
    item.unknown == item.told
}

/// What a relay did with the events that it was told of, as the parts of a line: the forms of the page of an event.
const PARTS: [(Share, &str); 4] = [
    (Share::Yes, "still served"),
    (Share::Partly, "still announced"),
    (Share::No, "removed"),
    (Share::Unknown, "not known"),
];

fn parts(item: &DeletionCompliance) -> Html {
    let counts = [
        item.still_served.unwrap_or_default(),
        item.still_announced,
        item.removed,
        item.unknown,
    ];
    let of = |((share, name), count)| Part { share, name, count };
    let parts = PARTS.into_iter().zip(counts).map(of).collect::<Vec<_>>();
    chart::meter_bar("What the relay did", &parts)
}

/// `table` under the key of its lines.
fn with_key(table: Html) -> Html {
    let lines = vec![chart::meter_key(&PARTS), table];
    Html::of(&super::Lines { lines })
}

fn what(item: &DeletionCompliance) -> [Cell; 6] {
    let known = |n: u64| match is_unknown(item) {
        true => state::unknown(MissingWord::NotAudited.label()),
        false => fmt::number(n),
    };
    // no spot check asked the relay for one of them
    let served = item.still_served.map(known);
    let served = served.unwrap_or_else(|| state::unknown(MissingWord::NotMeasured.label()));
    [
        fmt::number(item.told).into(),
        parts(item).into(),
        served.into(),
        known(item.still_announced).into(),
        known(item.removed).into(),
        fmt::number(item.unknown).into(),
    ]
}

/// The months of one relay, the oldest first, with the kinds of each where there is a context for their links: on this page and
/// on the page of the relay.
pub(super) fn months<'a>(
    items: impl Iterator<Item = &'a DeletionComplianceItem>,
    kinds: Option<&Context>,
    to: impl Fn(&str) -> Cell,
    json: Option<&str>,
) -> Option<Html> {
    let kind = kinds.map(|_| Head::Words("Kind"));
    let heads: Vec<Head> = [Head::Words("Month")]
        .into_iter()
        .chain(kind)
        .chain(WHAT)
        .collect();
    let row = |item: &DeletionComplianceItem| match item {
        DeletionComplianceItem::Counted(item) => {
            let kind = kinds.map(|context| Cell::kind(context, item.kind));
            let cells = [to(&item.month)].into_iter().chain(kind).chain(what(item));
            (item.month.clone(), cells.collect())
        }
        DeletionComplianceItem::NotRecorded(item) => {
            (item.month.clone(), not_recorded(&item.month, heads.len()))
        }
    };
    let rows: Vec<(String, Vec<Cell>)> = items.map(row).collect();
    let name = "What the relay did, month by month";
    (!rows.is_empty()).then(|| with_key(by_month(name, &heads, rows, json)))
}

impl Targets {
    fn question_of(&self, month: Option<&str>) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(false);
        fields.push(own.field("relay", "Only the relay", "wss://nos.lol"));
        fields.push(own.field("kinds", "Only the kinds", "1, 30023"));
        let mut groups = own.of_relay(month);
        groups.push(("Kinds", self.kinds.choices(own)));
        Question {
            choices: Choices { groups },
            fields,
            ..Question::default()
        }
    }

    /// What the one relay removed of the month.
    fn answer<'a>(
        &self,
        mut items: impl Iterator<Item = &'a DeletionCompliance>,
        month: Option<&str>,
    ) -> Option<Answered> {
        let kind = self.kinds.first();
        let item = items.find(|item| item.kind == kind && Some(&*item.month) == month)?;
        let told = format!(
            "of the {} {} of {} that their authors asked to delete",
            fmt::count(item.told),
            self.kinds.things(item.told),
            month_said(&item.month)
        );
        let answer = if is_unknown(item) {
            Answer {
                value: Shown::Words(state::unknown(MissingWord::NotAudited.label())),
                words: fmt::said(&format!("nothing looked at any {told}")),
                ..Answer::default()
            }
        } else {
            Answer {
                value: Shown::Count(item.removed),
                words: fmt::said(&format!("removed by the relay, {told}")),
                change: None,
                also: vec![
                    (
                        fmt::number(item.still_announced),
                        "it still announces".to_owned(),
                    ),
                    (fmt::number(item.unknown), "are not known".to_owned()),
                ],
            }
        };
        Some(answer.into())
    }

    fn sources(
        &self,
        context: &Context,
        read: &Found<DeletionComplianceDoc>,
        as_of_ms: i64,
    ) -> Vec<Source> {
        let (kinds, limit) = (self.kinds.text(), self.own.limit(self.rows()).to_string());
        let own = [("kinds", &*kinds), ("limit", &*limit)];
        let document = match read.month.as_deref().filter(|_| self.ask.relay.is_none()) {
            Some(month) => {
                let with = [("month", month), ("sort", "events")];
                let with: Vec<(&str, &str)> = with.into_iter().chain(own).collect();
                self.own.document(&["since", "until"], &with)
            }
            None => self
                .own
                .document_after(read.earlier.as_ref(), &["sort"], &own),
        };
        let (from, to) = self.own.span(&read.doc.range, Period::Month);
        let found = items(&read.doc).next().map(|item| &*item.relay);
        let of = relay_is(self.ask.relay.as_ref(), found).map(|of| format!(" AND {of}"));
        let sql = format!(
            "SELECT month, relay, kind, told, still_served, still_announced, removed, unknown\nFROM bb.deletion_compliance\nWHERE kind IN ({kinds}) AND month >= '{}' AND month <= '{}'{}\nORDER BY month, told DESC",
            fmt::day(from),
            fmt::day(to),
            of.unwrap_or_default()
        );
        let source =
            Source::new(&["bb.deletion_compliance"], as_of_ms).of_list(context.json(document));
        vec![Source {
            sql: Some(sql),
            ..source
        }]
    }
}
