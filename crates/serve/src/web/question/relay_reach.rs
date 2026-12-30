//! `/stats/relay-reach`: how much of the time each relay could be reached from this installation, and how fast it answered
//! (`bigbrotr.stats.relay_reach/1`): two measures side by side, never one score.

use bigbrotr_core::doc::{
    CollectionScope, MIN_CHECKS, MissingWord, Network, RelayReach, RelayReachDoc,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::missing::Part;
use bigbrotr_query::stats::{self, RelayReachAsk};

use super::one_month::{RELAYS, of_list};
use super::own::{Own, relay_is};
use super::table::{Cell, Head, Table};
use super::{Asks, Block, Body, Counted, Question};
use crate::http::api::stats::relay_reach_of;
use crate::http::params::Params;
use crate::web::blocks::{Choice, Choices, Source};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::page::Place;
use crate::web::{relay, relay_cells as cells, state};

const HOW: [&str; 5] = [
    "Reachable: the part of the measured time in which the relay answered this installation. Measured is the time that a round \
     of the census judged, one way or the other. It says what this place could reach, and not that the relay was down for \
     others.",
    "Unknown is time that nothing judged: the census did not run, or its round says nothing of the relay. Refused is time in \
     which the relay refused this installation. Neither is in the share, and a refusal is never \u{201c}unreachable\u{201d}.",
    "Under the fewest checks of the form, the share is \u{201c}not measured\u{201d}, never 0, and the relay stands at the end.",
    "Open, median: the time to open a connection. Read, median: the time from a request to the first event or the end of the \
     stored ones. Each is the middle one of the values of the days.",
    "Compare the times of one network only: a connection over Tor or I2P takes seconds more.",
];

pub(super) struct Reached {
    own: Own,
    ask: RelayReachAsk,
}

pub(super) struct Read {
    doc: RelayReachDoc,
    scope: CollectionScope,
}

impl Asks for Reached {
    const NAME: &'static str = "relay_reach";
    const PATH: &'static str = "/stats/relay-reach";
    const NUMBERS: &'static str = "The hours in which each relay could be reached";
    const GO_ON: [Go; 3] = [
        Go::Place(Place::Relays),
        Go::Place(Place::Map),
        Go::Question("relay_census"),
    ];
    const PART: Part = Part::Census;
    type Read = Read;

    fn rows(&self) -> u16 {
        RELAYS
    }

    fn of(own: Own, p: &mut Params) -> Reached {
        let ask = relay_reach_of(p);
        Reached { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let scope = q.collection().await?;
        let paging = self.own.paging(RELAYS);
        let doc = stats::relay_reach(q, &self.ask, paging, budget).await?;
        Ok(Read { doc, scope })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let start = RelayReachAsk::default();
        let days = [
            ("30 days", None),
            ("90 days", Some("90")),
            ("a year", Some("365")),
        ];
        let days = days.map(|(text, value)| Choice {
            text: text.to_owned(),
            href: own.to(&["cursor"], &[("days", value.unwrap_or_default())]),
            is_here: match value {
                None => self.ask.days == start.days,
                Some(value) => value.parse() == Ok(self.ask.days),
            },
        });
        let networks = [
            ("every network", None),
            ("clearnet", Some(Network::Clearnet)),
            ("Tor", Some(Network::Tor)),
            ("I2P", Some(Network::I2p)),
            ("Loki", Some(Network::Loki)),
        ];
        let networks = networks.map(|(text, network)| Choice {
            text: text.to_owned(),
            href: own.to(
                &["cursor"],
                &[("network", network.map_or("", Network::as_str))],
            ),
            is_here: self.ask.network == network,
        });
        Question {
            choices: Choices {
                groups: vec![("Period", days.into()), ("Network", networks.into())],
            },
            fields: vec![
                own.field("days", "So many ended days", "30"),
                own.field("min_checks", "A share from so many checks", "5"),
                own.field("network", "Only the network", "clearnet"),
                own.field("relay", "Only the relay", "wss://nos.lol"),
            ],
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        const HEADS: [Head; 9] = [
            Head::Words("Relay"),
            Head::Words("Network"),
            Head::Number("Reachable"),
            Head::Number("Measured"),
            Head::Number("Unknown"),
            Head::Number("Refused"),
            Head::Number("Checks"),
            Head::Number("Open, median"),
            Head::Number("Read, median"),
        ];
        let doc = &read.doc;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let items = doc.items.as_deref().unwrap_or_default();
        let days = fmt::counted(doc.params.days, "ended day");
        let to = fmt::day_said(counted.last_day());
        let mut question = Question {
            facts: vec![fmt::said(&format!("the {days} to {to}"))],
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, items, counted.as_of_ms()),
            next: self.own.next_of(None, doc.page.next.as_deref()),
            what: Some("list of the relays"),
            ..self.question()
        };
        question.under.extend(of_list(&read.scope));
        if items.is_empty() {
            question.nothing = Some((
                match self.ask.relay {
                    Some(_) => "The relay was not checked".to_owned(),
                    None => "No relay was checked".to_owned(),
                },
                format!("The census has no check of such a relay in the {days} to {to}."),
            ));
            return (question, counted);
        }
        let table = Table {
            what: "The reach of each relay",
            heads: &HEADS,
            rows: items.iter().map(|item| row(context, item)).collect(),
        };
        question.parts.push(Block {
            id: "relays",
            head: "Each relay, seen from here".to_owned(),
            body: Body::Html(table.into()),
            is_wide: true,
        });
        (question, counted)
    }
}

fn row(context: &Context, item: &RelayReach) -> Vec<Cell> {
    let measured_s = item.reachable_s.saturating_add(item.unreachable_s);
    let share = item.reachable_share.map(fmt::share);
    let median = |ms: Option<u32>, values: u64| match ms {
        Some(ms) => {
            let of = format!("of {}", fmt::counted(values, "value"));
            cells::based(cells::latency(ms.into()), fmt::said(&of), None)
        }
        None => state::unknown("no answer"),
    };
    vec![
        relay::link(context, &item.relay).into(),
        Cell::name(item.network.as_str(), None),
        share
            .unwrap_or_else(|| state::unknown(MissingWord::NotMeasured.label()))
            .into(),
        cells::hours(measured_s).into(),
        cells::hours(item.unknown_s).into(),
        cells::hours(item.refused_s).into(),
        fmt::number(item.checks).into(),
        median(item.open_p50_ms, item.open_values).into(),
        median(item.read_p50_ms, item.read_values).into(),
    ]
}

impl Reached {
    fn sources(&self, context: &Context, items: &[RelayReach], as_of_ms: i64) -> Vec<Source> {
        let limit = self.own.limit(RELAYS).to_string();
        let document = self.own.document(&[], &[("limit", &*limit)]);
        let network = self.ask.network.map(Network::as_str);
        let network = network.map(|network| format!("network = '{network}'"));
        let found = items.first().map(|item| &*item.relay);
        let relay = relay_is(self.ask.relay.as_ref(), found);
        let of: Vec<String> = network.into_iter().chain(relay).collect();
        let of = match &of[..] {
            [] => String::new(),
            of => format!("\nWHERE {}", of.join(" AND ")),
        };
        // the view holds a share back under the checks that a question has with no parameter
        let share = match self.ask.min_checks {
            MIN_CHECKS => "reachable_share".to_owned(),
            least => format!(
                "if(checks < {least}, NULL, reachable_s / nullIf(reachable_s + unreachable_s, 0)) AS reachable_share"
            ),
        };
        let sql = format!(
            "SELECT relay, network, {share}, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_p50_ms, read_p50_ms\nFROM bb.relay_reach(days = {}){of}\nORDER BY reachable_share DESC NULLS LAST, relay",
            self.ask.days
        );
        let source = Source::new(&["bb.relay_reach"], as_of_ms).of_list(context.json(document));
        vec![Source {
            sql: Some(sql),
            ..source
        }]
    }
}
