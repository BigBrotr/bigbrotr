//! `/stats/spot-checks`: what each relay did when it was asked for one event by its id (`bigbrotr.stats.spot_checks/1`). The
//! ids that it had listed and those that it had said not to have are two shares, never one.

use bigbrotr_core::doc::{Period, SpotCheckCounts, SpotChecks, SpotChecksDoc};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, SpotCheckSort, SpotChecksAsk};

use super::one_month::{Found, RELAYS, found, months_of};
use super::over_time::json_of;
use super::own::{Own, relay_is};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table, by_month};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::spot_checks_of;
use crate::http::params::Params;
use crate::web::blocks::{Answer, Choice, Choices, Source};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::page::Place;
use crate::web::{relay_cells as cells, state};

const HOW: [&str; 4] = [
    "A spot check asks a relay for one event by its id, to test what the relay said before. The month is the one in which \
     the relay was asked.",
    "Listed, not given: the relay had the id in the set that it compared with this installation (NIP-77), and did not give \
     the event when it was asked for it.",
    "Said to be absent, given: the relay left the id out of its set or of its answers, and gave the event when it was asked \
     for it. Most such ids are gone, so no answer is what one expects here.",
    "Not checkable: the relay closed, did not answer in time or refused. Such an answer is in no share, and a share of few \
     answers is not printed.",
];

const SHARES: [Head; 4] = [
    Head::Number("Listed, not given"),
    Head::Number("Not checkable"),
    Head::Number("Said to be absent, given"),
    Head::Number("Not checkable"),
];

pub(super) struct Answers {
    own: Own,
    ask: SpotChecksAsk,
}

impl Asks for Answers {
    const NAME: &'static str = "spot_checks";
    const PATH: &'static str = "/stats/spot-checks";
    const NUMBERS: &'static str = "The answers to the spot checks";
    const GO_ON: [Go; 3] = [
        Go::Question("deletion_compliance"),
        Go::Question("selective_absence"),
        Go::Place(Place::Coverage),
    ];
    type Read = Found<SpotChecksDoc>;

    fn rows(&self) -> u16 {
        match self.ask.relay {
            Some(_) => all().limit,
            None => RELAYS,
        }
    }

    fn of(own: Own, p: &mut Params) -> Answers {
        let ask = spot_checks_of(p);
        Answers { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Self::Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(self.rows());
        let one = self.ask.relay.is_some();
        let read = |range, is_one: bool| {
            let mut ask = SpotChecksAsk {
                range,
                ..self.ask.clone()
            };
            if one {
                // by month: the order of the shares is of many relays
                ask.sort = SpotCheckSort::Relay;
            }
            // the month of one relay is on no later page
            let paging = match is_one && one {
                true => all(),
                false => paging,
            };
            async move { stats::spot_checks(q, &ask, paging, budget).await }
        };
        match one {
            true => months_of(&self.own, self.ask.range, 1, read).await,
            false => found(visit, &self.own, self.ask.range, read).await,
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
        let periods = periods(doc);
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            nothing: Some(periods.nothing(
                match self.ask.relay {
                    Some(_) => "The relay was not asked again by an id".to_owned(),
                    None => "No relay was asked again by an id".to_owned(),
                },
                &self.own,
                None,
                span,
            )),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question_of(month)
        };
        let least = doc.params.min_answers;
        let items = || doc.items.iter().flat_map(|items| items.iter());
        if self.ask.relay.is_some() {
            question.next = self.own.next_of(None, doc.page.next.as_deref());
            question.what = Some("list of the months");
            let newest = read.of_answer().items.iter();
            let mut newest = newest.flat_map(|items| items.iter());
            let of_month = newest.find(|item| Some(&*item.month) == month);
            question.answer = of_month.map(|item| answer(&periods, item, least));
            let json = json_of(&question.sources).map(str::to_owned);
            let to = |month: &str| self.own.month_cell(month, periods.state_of(month));
            let table = months(items(), least, to, json.as_deref());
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
        if let Some(month) = month.filter(|_| items().next().is_some()) {
            question.nothing = None;
            let heads: Vec<Head> = [Head::Words("Relay")].into_iter().chain(SHARES).collect();
            let row = |item: &SpotChecks| {
                let name = self.own.relay_cell(&item.relay);
                [name].into_iter().chain(shares(item, least)).collect()
            };
            let table = Table {
                what: "The answers of each relay",
                heads: &heads,
                rows: items().map(row).collect(),
            };
            question.parts.push(Block {
                id: "relays",
                head: format!(
                    "Each relay, {}{}",
                    month_said(month),
                    periods.state_of(month).words()
                ),
                body: Body::Html(table.into()),
                is_wide: true,
            });
        }
        (question, counted)
    }
}

fn periods(doc: &SpotChecksDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &[],
        left_out: &[],
        none: "no answer",
    }
}

/// `1.6 % of 122 answers`, or why there is no share.
fn share_of(share: Option<f64>, counts: &SpotCheckCounts, least: u64) -> Html {
    let answers = counts.served.saturating_add(counts.not_served);
    let of = |n| fmt::said(&format!("of {}", fmt::counted(n, "answer")));
    match share {
        Some(share) => cells::based(fmt::share(share), of(answers), None),
        None if answers == 0 => state::unknown("no answer"),
        None => {
            let why = format!("fewer than {} answers", fmt::count(least));
            cells::based(
                state::unknown(&why),
                fmt::said(&fmt::counted(answers, "answer")),
                None,
            )
        }
    }
}

fn shares(item: &SpotChecks, least: u64) -> [Cell; 4] {
    let (listed, absent) = (&item.announced, &item.claimed_absent);
    [
        share_of(listed.not_served_share, &listed.counts, least).into(),
        fmt::number(listed.counts.not_checkable).into(),
        share_of(absent.served_share, &absent.counts, least).into(),
        fmt::number(absent.counts.not_checkable).into(),
    ]
}

/// The months of one relay, the oldest first: on this page and on the page of the relay.
pub(super) fn months<'a>(
    items: impl Iterator<Item = &'a SpotChecks>,
    least: u64,
    to: impl Fn(&str) -> Cell,
    json: Option<&str>,
) -> Option<Html> {
    let heads: Vec<Head> = [Head::Words("Month")].into_iter().chain(SHARES).collect();
    let mut rows: Vec<(String, Vec<Cell>)> = items
        .map(|item| {
            let cells = [to(&item.month)].into_iter().chain(shares(item, least));
            (item.month.clone(), cells.collect())
        })
        .collect();
    rows.sort_by(|(a, _), (b, _)| a.cmp(b));
    (!rows.is_empty()).then(|| by_month("The answers of each month", &heads, rows, json))
}

fn answer(periods: &Periods<'_>, item: &SpotChecks, least: u64) -> Answered {
    let month = format!(
        "{}{}",
        month_said(&item.month),
        periods.state_of(&item.month).words()
    );
    let listed = &item.announced;
    let absent = &item.claimed_absent;
    let answers = listed
        .counts
        .served
        .saturating_add(listed.counts.not_served);
    let of_listed = match listed.not_served_share {
        Some(share) => Answer {
            value: fmt::share(share).into(),
            words: fmt::said(&format!(
                "of {} in {month}: the relay had listed the id, and did not give the event",
                fmt::counted(answers, "answer")
            )),
            ..Answer::default()
        },
        None => Answer {
            words: fmt::said(&format!(
                "{} in {month} about an id that the relay had listed: a share needs {}",
                match answers {
                    0 => "No answer".to_owned(),
                    n => format!("Only {}", fmt::counted(n, "answer")),
                },
                fmt::count(least)
            )),
            ..Answer::default()
        },
    };
    Answer {
        also: vec![(
            share_of(absent.served_share, &absent.counts, least),
            "it had said that the id is absent, and gave the event".to_owned(),
        )],
        ..of_listed
    }
    .into()
}

impl Answers {
    fn question_of(&self, month: Option<&str>) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
        fields.push(own.field("relay", "Only the relay", "wss://nos.lol"));
        fields.push(own.field("min_answers", "A share from so many answers", "20"));
        let mut groups = own.of_relay(month);
        if self.ask.relay.is_none() {
            let sorts = [
                ("most not given first", "", SpotCheckSort::NotServedShare),
                (
                    "most given all the same first",
                    "served_share",
                    SpotCheckSort::ServedShare,
                ),
                ("by relay", "relay", SpotCheckSort::Relay),
            ];
            let sorts = sorts.map(|(text, value, sort)| Choice {
                text: text.to_owned(),
                href: own.to(&["cursor"], &[("sort", value)]),
                is_here: self.ask.sort == sort,
            });
            groups.push(("Order", sorts.into()));
        }
        Question {
            choices: Choices { groups },
            fields,
            ..Question::default()
        }
    }

    fn sources(
        &self,
        context: &Context,
        read: &Found<SpotChecksDoc>,
        as_of_ms: i64,
    ) -> Vec<Source> {
        let limit = self.own.limit(self.rows()).to_string();
        let document = match read.month.as_deref().filter(|_| self.ask.relay.is_none()) {
            Some(month) => self
                .own
                .document(&["since", "until"], &[("month", month), ("limit", &*limit)]),
            None if self.ask.relay.is_some() => {
                let with = [("sort", "relay"), ("limit", &*limit)];
                self.own.document_after(read.earlier.as_ref(), &[], &with)
            }
            None => self.own.document(&[], &[("limit", &*limit)]),
        };
        let (from, to) = self.own.span(&read.doc.range, Period::Month);
        let first = read
            .doc
            .items
            .as_ref()
            .and_then(|items| items.iter().next());
        let found = first.map(|item| &*item.relay);
        let of = relay_is(self.ask.relay.as_ref(), found).map(|of| format!(" AND {of}"));
        let order = match self.ask.sort {
            _ if self.ask.relay.is_some() => "month",
            SpotCheckSort::NotServedShare => "announced_not_served_share DESC NULLS LAST",
            SpotCheckSort::ServedShare => "claimed_absent_served_share DESC NULLS LAST",
            SpotCheckSort::Relay => "relay",
        };
        // the view has the newest numbers alone, and a share of any number of answers
        let least = read.doc.params.min_answers;
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT relay, month, announced_served + announced_not_served AS listed,\n       if(listed < {least}, NULL, c.announced_not_served_share) AS announced_not_served_share,\n       claimed_absent_served + claimed_absent_not_served AS absent,\n       if(absent < {least}, NULL, c.claimed_absent_served_share) AS claimed_absent_served_share\nFROM bb.id_checks AS c\nWHERE month >= '{}' AND month <= '{}'{}\nORDER BY {order}",
                fmt::day(from),
                fmt::day(to),
                of.unwrap_or_default()
            )
        });
        let source = Source::new(&["bb.id_checks"], as_of_ms).of_list(context.json(document));
        vec![Source { sql, ..source }]
    }
}
