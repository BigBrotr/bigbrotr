//! `/stats/selective-absence`: the events that a relay was expected to hold and does not, and the authors whose events are
//! missing where those of others are kept (`bigbrotr.stats.selective_absence/1`). No number of it says why, so the other
//! causes stand before the first one.

use bigbrotr_core::doc::{
    AuthorCell, Explanation, MissingWord, Period, SelectiveAbsence, SelectiveAbsenceDoc,
    SelectiveAbsenceItem, StatedLimit,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, SelectiveAbsenceAsk, Sort};

use super::kinds::Kinds;
use super::one_month::{ByMonth, Found, RELAYS, found, months_of, not_recorded};
use super::over_time::json_of;
use super::own::{Own, relay_is};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table, by_month};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::selective_absence_of;
use crate::http::params::Params;
use crate::web::blocks::{Answer, Choices, Notice, Shown, Source};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::page::Place;
use crate::web::{relay_cells as cells, state};

/// The authors of the table; the document has more.
const AUTHORS: usize = 25;

/// The head of that table.
pub(super) const AUTHORS_HEAD: &str =
    "Authors whose events are missing where those of others are kept";

const HOW: [&str; 5] = [
    "An event is expected on a relay when its author had declared the relay to write to and wrote to the other declared ones, \
     or when the relay had given it before; when three other relays gave it; and when the relay was asked for that time \
     after the event existed.",
    "Left out: events that were replaced, deleted or have expired, events above a size that the relay states, and events older \
     than what the relay keeps.",
    "Never given: the relay did not give the event when it was asked. Removed: it gave the event before, and an audit found it \
     gone with no cause that a NIP allows. Only an audit says that, so Removed is of the audited events.",
    "An author stands out on a relay with 20 expected events or more, on 5 days or more, when almost all of them are missing \
     there while the relay has almost all of the others: the two shares are in the form.",
    "A month is counted after its end, and again when its numbers move.",
];

const WHAT: [Head; 5] = [
    Head::Number("Expected"),
    Head::Number("Missing"),
    Head::Number("Never given"),
    Head::Number("Removed"),
    Head::Number("Authors that stand out"),
];

pub(super) struct Expected {
    own: Own,
    ask: SelectiveAbsenceAsk,
    kinds: Kinds,
}

impl Asks for Expected {
    const NAME: &'static str = "selective_absence";
    const PATH: &'static str = "/stats/selective-absence";
    const NUMBERS: &'static str = "The events that a relay was expected to hold";
    const GO_ON: [Go; 3] = [
        Go::Question("spot_checks"),
        Go::Question("no_holder_left"),
        Go::Place(Place::Coverage),
    ];
    type Read = Found<SelectiveAbsenceDoc>;

    fn rows(&self) -> u16 {
        match self.ask.relay {
            Some(_) => all().limit,
            None => RELAYS,
        }
    }

    fn of(own: Own, p: &mut Params) -> Expected {
        let kinds = Kinds::of(p);
        let ask = SelectiveAbsenceAsk {
            kinds: kinds.shown(),
            ..selective_absence_of(p)
        };
        Expected { own, ask, kinds }
    }

    async fn read(&self, visit: &Visit) -> Result<Self::Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(self.rows());
        let read = |range, is_one: bool| {
            let sort = if is_one { Sort::Events } else { Sort::Start };
            let ask = SelectiveAbsenceAsk {
                range,
                sort,
                ..self.ask.clone()
            };
            // the month of one relay is on no later page
            let paging = match is_one && self.ask.relay.is_some() {
                true => all(),
                false => paging,
            };
            async move { stats::selective_absence(q, &ask, paging, budget).await }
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
            notices: vec![other_causes(doc)],
            nothing: Some(periods(doc).nothing(
                format!(
                    "No {} was expected on {} relay",
                    self.kinds.things(1),
                    self.ask.relay.as_ref().map_or("a", |_| "the")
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
            let limit = limit_of(doc);
            question.facts.extend(limit.map(|limit| fmt::said(&limit)));
        } else {
            question.next = self.own.next_of(month, doc.page.next.as_deref());
            question.what = Some("list of the relays");
            if let Some(month) = month.filter(|_| items(doc).next().is_some()) {
                question.nothing = None;
                let (apart, others): (Vec<_>, Vec<_>) =
                    items(doc).partition(|item| item.stated_limit.is_some());
                let head = format!("Each relay, {}", month_said(month));
                question
                    .parts
                    .extend(self.relays(context, "relays", head, &others));
                let head = "Relays that state a limit".to_owned();
                question
                    .parts
                    .extend(self.relays(context, "limits", head, &apart));
            }
        }
        let authors = authors(context, doc, Some(&self.own));
        question.parts.extend(authors.map(|table| Block {
            id: "authors",
            head: AUTHORS_HEAD.to_owned(),
            body: Body::Html(table),
            is_wide: true,
        }));
        (question, counted)
    }
}

fn items(doc: &SelectiveAbsenceDoc) -> impl Iterator<Item = &SelectiveAbsence> {
    let items = doc.items.iter().flat_map(|items| items.iter());
    items.filter_map(|item| match item {
        SelectiveAbsenceItem::Counted(item) => Some(item),
        SelectiveAbsenceItem::NotRecorded(_) => None,
    })
}

fn periods(doc: &SelectiveAbsenceDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: true,
        skipped: &[],
        left_out: &[],
        none: "no event seen",
    }
}

/// The other causes of a missing event, in the words of the document.
pub(super) fn other_causes(doc: &SelectiveAbsenceDoc) -> Html {
    let causes: Vec<Explanation> = doc.explanations.into();
    let causes = causes.iter().filter_map(|cause| {
        let word = serde_json::to_value(cause).ok()?;
        Some(Html::text(&fmt::visible(word.as_str()?)))
    });
    Notice {
        lead: "An event can be missing for other causes, which no number here tells apart"
            .to_owned(),
        lines: causes.collect(),
        ..Notice::default()
    }
    .into()
}

/// What a relay states of itself.
fn stated(limit: &StatedLimit) -> String {
    let mut limits = Vec::new();
    if limit.payment_required {
        limits.push("it asks for a payment".to_owned());
    }
    if limit.restricted_writes {
        limits.push("it takes events only on some condition".to_owned());
    }
    if limit.min_pow_difficulty > 0 {
        let bits = fmt::counted(limit.min_pow_difficulty, "bit");
        limits.push(format!("it asks for {bits} of proof of work"));
    }
    limits.join(", ")
}

/// `11 of 1,054,220 audited`; with none audited nobody knows.
fn removed(n: Option<u64>, audited: u64) -> Html {
    let Some(n) = n else {
        return state::unknown(MissingWord::NotAudited.label());
    };
    let of = format!("of {} audited", fmt::count(audited));
    cells::based(fmt::number(n), fmt::said(&of), None)
}

/// The share that is missing, or why there is none: that no event is known to be missing says nothing before an audit.
fn missing(item: &SelectiveAbsence) -> Html {
    match (
        item.missing_share,
        state::word("missing_share", &item.missing),
    ) {
        (Some(share), _) => fmt::share(share),
        (None, Some(word)) => state::unknown(word.label()),
        (None, None) => state::unknown("no event expected"),
    }
}

fn what(item: &SelectiveAbsence) -> [Cell; 5] {
    [
        fmt::number(item.expected).into(),
        missing(item).into(),
        fmt::number(item.refused_or_never).into(),
        removed(item.removed, item.audited).into(),
        fmt::number(item.authors_standing_out).into(),
    ]
}

/// The months of one relay, the oldest first, with the kinds of each where there is a context for their links: on this page and
/// on the page of the relay.
pub(super) fn months<'a>(
    items: impl Iterator<Item = &'a SelectiveAbsenceItem>,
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
    let row = |item: &SelectiveAbsenceItem| match item {
        SelectiveAbsenceItem::Counted(item) => {
            let kind = kinds.map(|context| Cell::kind(context, item.kind));
            let cells = [to(&item.month)].into_iter().chain(kind).chain(what(item));
            (item.month.clone(), cells.collect())
        }
        SelectiveAbsenceItem::NotRecorded(item) => {
            (item.month.clone(), not_recorded(&item.month, heads.len()))
        }
    };
    let rows: Vec<(String, Vec<Cell>)> = items.map(row).collect();
    let name = "The events expected on the relay, month by month";
    (!rows.is_empty()).then(|| by_month(name, &heads, rows, json))
}

/// The kinds of the month of the document of one relay; `href` leads to the events of one kind.
pub(super) fn by_kind(
    context: &Context,
    doc: &SelectiveAbsenceDoc,
    href: impl Fn(u16) -> String,
) -> Option<Html> {
    let heads: Vec<Head> = [Head::Words("Kind")].into_iter().chain(WHAT).collect();
    let row = |item: &SelectiveAbsence| {
        let expected = Cell::counted(fmt::number(item.expected), href(item.kind));
        let [_, others @ ..] = what(item);
        let first = [Cell::kind(context, item.kind), expected].into_iter();
        first.chain(others).collect()
    };
    let table = Table {
        what: "The events expected on the relay, by kind",
        heads: &heads,
        rows: items(doc).map(row).collect(),
    };
    (!table.rows.is_empty()).then(|| table.into())
}

/// What the one relay of the document states of itself.
pub(super) fn limit_of(doc: &SelectiveAbsenceDoc) -> Option<String> {
    let limit = items(doc).find_map(|item| item.stated_limit.as_ref())?;
    Some(format!("the relay states: {}", stated(limit)))
}

/// The authors whose events are missing on a relay that has those of others. `own`: the request of a page of many relays
/// and months, whose table names them.
pub(super) fn authors(
    context: &Context,
    doc: &SelectiveAbsenceDoc,
    own: Option<&Own>,
) -> Option<Html> {
    #[derive(askama::Template)]
    #[template(
        source = r#"<p class="more"><span class="d">{{ more }}</span> more rows are in the document.</p>"#,
        ext = "html"
    )]
    struct More {
        more: usize,
    }
    let mut cells: Vec<&AuthorCell> = doc.authors.iter().flat_map(|cells| cells.iter()).collect();
    // the document begins with the oldest month; inside a month the most missing events stay first
    cells.sort_by(|a, b| b.month.cmp(&a.month));
    if cells.is_empty() {
        return None;
    }
    let places = own.map(|_| [Head::Words("Relay"), Head::Words("Month")]);
    let heads: Vec<Head> = [Head::Words("Author")]
        .into_iter()
        .chain(places.into_iter().flatten())
        .chain([
            Head::Words("Kind"),
            Head::Number("Missing"),
            Head::Number("Removed"),
            Head::Number("Days"),
        ])
        .collect();
    let row = |cell: &&AuthorCell| {
        let author = Cell::author(context, &cell.author);
        let place = own.map(|own| [own.relay_cell(&cell.relay), Cell::name(&cell.month, None)]);
        let missing = cell.refused_or_never;
        let missing = missing.saturating_add(cell.removed.unwrap_or_default());
        let of = format!("{} of {}", fmt::count(missing), fmt::count(cell.expected));
        let missing = cells::based(fmt::share(cell.missing_share), fmt::said(&of), None);
        [author]
            .into_iter()
            .chain(place.into_iter().flatten())
            .chain([
                Cell::kind(context, cell.kind),
                missing.into(),
                removed(cell.removed, cell.audited).into(),
                fmt::number(cell.days).into(),
            ])
            .collect()
    };
    let table = Table {
        what: "The authors whose events are missing",
        heads: &heads,
        rows: cells.iter().take(AUTHORS).map(row).collect(),
    };
    let more = cells.len().saturating_sub(AUTHORS);
    let more = (more > 0).then(|| Html::of(&More { more }));
    let lines = [Html::from(table)].into_iter().chain(more).collect();
    Some(Html::of(&super::Lines { lines }))
}

impl Expected {
    fn question_of(&self, month: Option<&str>) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(false);
        fields.extend([
            own.field("relay", "Only the relay", "wss://nos.lol"),
            own.field("kinds", "Only the kinds", "1, 30023"),
            own.field(
                "author_share",
                "An author stands out from this missing share",
                "0.9",
            ),
            own.field("relay_share", "Where the relay misses less than", "0.1"),
        ]);
        let mut groups = own.of_relay(month);
        groups.push(("Kinds", self.kinds.choices(own)));
        Question {
            choices: Choices { groups },
            fields,
            ..Question::default()
        }
    }

    fn relays(
        &self,
        context: &Context,
        id: &'static str,
        head: String,
        items: &[&SelectiveAbsence],
    ) -> Option<Block> {
        let first = items.first()?;
        let has_kinds = self.ask.kinds.len() > 1;
        let has_limit = first.stated_limit.is_some();
        let kind = has_kinds.then_some(Head::Words("Kind"));
        let limit = has_limit.then_some(Head::Words("It states"));
        let heads: Vec<Head> = [Head::Words("Relay")]
            .into_iter()
            .chain(kind)
            .chain(WHAT)
            .chain(limit)
            .collect();
        let row = |item: &&SelectiveAbsence| {
            let kind = has_kinds.then(|| Cell::kind(context, item.kind));
            let limit = item.stated_limit.as_ref();
            let limit = limit.map(|limit| Cell::name(&stated(limit), None));
            let name = [self.own.relay_cell(&item.relay)].into_iter();
            name.chain(kind).chain(what(item)).chain(limit).collect()
        };
        let table = Table {
            what: "The events expected on each relay",
            heads: &heads,
            rows: items.iter().map(row).collect(),
        };
        Some(Block {
            id,
            head,
            body: Body::Html(table.into()),
            is_wide: true,
        })
    }

    /// The missing share of the one relay in the month.
    fn answer<'a>(
        &self,
        mut items: impl Iterator<Item = &'a SelectiveAbsence>,
        month: Option<&str>,
    ) -> Option<Answered> {
        let kind = self.kinds.first();
        let item = items.find(|item| item.kind == kind && Some(&*item.month) == month)?;
        if item.expected == 0 {
            return None;
        }
        let expected = format!(
            "of the {} {} of {} that were expected on the relay",
            fmt::count(item.expected),
            self.kinds.things(item.expected),
            month_said(&item.month)
        );
        let words = match item.missing_share {
            Some(_) => format!("{expected} are missing there"),
            None => format!("none {expected} is known to be missing, and no audit looked for them"),
        };
        let answer = Answer {
            value: match item.missing_share {
                Some(_) => missing(item).into(),
                None => Shown::Words(missing(item)),
            },
            words: fmt::said(&words),
            change: None,
            also: vec![
                (
                    fmt::number(item.refused_or_never),
                    "it never gave".to_owned(),
                ),
                (removed(item.removed, item.audited), "it removed".to_owned()),
            ],
        };
        Some(answer.into())
    }

    fn sources(
        &self,
        context: &Context,
        read: &Found<SelectiveAbsenceDoc>,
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
            "SELECT month, relay, kind, expected, refused_or_never, removed, audited, missing_share\nFROM bb.selective_absence\nWHERE kind IN ({kinds}) AND month >= '{}' AND month <= '{}'{}\nORDER BY month, expected DESC",
            fmt::day(from),
            fmt::day(to),
            of.unwrap_or_default()
        );
        let views = ["bb.selective_absence", "bb.selective_absence_author"];
        let source = Source::new(&views, as_of_ms).of_list(context.json(document));
        vec![Source {
            sql: Some(sql),
            ..source
        }]
    }
}
