//! Two to four relays side by side (docs/spec/web.md#compare): the facts of their pages in one table, each number with
//! its own base, then what they have in common and their health on one axis of time.

use std::collections::HashSet;

use askama::Template;
use axum::extract::RawQuery;
use bigbrotr_core::doc::{MissingWord, Network, OverlapDoc, RelayDoc, RelayState, StatsRelayDoc};
use bigbrotr_core::url::{RelayUrl, UrlError, reference};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, OverlapAsk, Paging, Range, Since, When};

use super::address::Address;
use super::blocks::{Source, Title};
use super::chart::{self, Frame, Tables};
use super::go::{self, Rule};
use super::head::Visit;
use super::html::Html;
use super::page::{Page, Place};
use super::question::Recipe;
use super::relay_cells as cells;
use super::relay_facts;
use super::relay_page::{self, Of};
use super::{fmt, home, relay, relays, state};
use crate::http::Problem;
use crate::http::api::now_ms;
use crate::http::params::{self, Params};

pub(super) const PATH: &str = "/relays/compare";
const LEAST: usize = 2;
const MOST: usize = 4;
/// The most steps from an alias to its relay (docs/spec/data.md#canonical).
const ALIAS_STEPS: usize = 8;
/// The closed UTC days of the strips.
const DAYS: usize = 30;

pub(super) async fn compare(
    visit: Visit,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    p.one("tables", params::word::<String>);
    // read below, whole: an address that is no relay has a column that says so
    p.list("r", |_| Ok(()));
    p.done()?;
    let address = Address(params::pairs(query.as_deref().unwrap_or_default())?);
    let given = given(address.values("r"));
    let base = Page {
        place: Some(Place::Relays),
        tables,
        ..visit.page("Compare relays")
    };
    if !(LEAST..=MOST).contains(&given.len()) {
        return Ok(Html::of(&FormPage::new(base, &given, given.len())));
    }
    let now_ms = now_ms();
    let mut columns: Vec<Column> = Vec::with_capacity(given.len());
    for input in &given {
        let next = column(&visit, &address, input, now_ms).await?;
        // an alias beside its relay is that relay
        let is_new = |url| columns.iter().all(|column| column.url() != Some(url));
        if next.url().is_none_or(is_new) {
            columns.push(next);
        }
    }
    if columns.len() < LEAST {
        return Ok(Html::of(&FormPage::new(base, &given, columns.len())));
    }
    let overlaps = overlaps(&visit, &columns).await?;
    Ok(Html::of(&ComparePage::new(
        base, columns, &overlaps, now_ms,
    )))
}

/// The relays of the request, each once and in its order. A form sends its empty fields too.
fn given<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let one = |text: &str| reference(text).map_or(text.to_owned(), |url| url.as_str().to_owned());
    let mut seen = HashSet::new();
    let values = values.map(str::trim).filter(|value| !value.is_empty());
    values.filter(|value| seen.insert(one(value))).collect()
}

/// One relay of the page.
struct Column {
    /// The address as every page writes it, a link where it has a page.
    name: Html,
    known: Result<Known, Unknown>,
}

impl Column {
    /// The relay that its facts are of.
    fn url(&self) -> Option<&RelayUrl> {
        self.known.as_ref().ok().map(|known| &known.url)
    }
}

struct Known {
    url: RelayUrl,
    doc: RelayDoc,
    /// `None` before the first closed day.
    stats: Option<StatsRelayDoc>,
}

/// Why a relay has no facts here, in the words of its cell, and the URL rules that wrote its address.
struct Unknown {
    words: &'static str,
    why: Option<UrlError>,
    rules: Vec<Rule>,
}

async fn column(
    visit: &Visit,
    address: &Address,
    input: &str,
    now_ms: i64,
) -> Result<Column, Problem> {
    let unknown = |shown: String, words, why, rules| Column {
        name: relay::name(&shown),
        known: Err(Unknown { words, why, rules }),
    };
    let not_here = "not known here";
    let mut url = match reference(input) {
        Ok(url) => url,
        Err(why) => {
            let shown = cells::cut(input, 80);
            return Ok(unknown(shown, not_here, Some(why), Vec::new()));
        }
    };
    let (q, budget) = (visit.query(), visit.budget());
    let mut doc = match q.relay(&url, budget).await {
        Ok(doc) => doc,
        Err(ReadError::NoRelay { .. }) => {
            let rules = go::rules(input, &url);
            return Ok(unknown(url.shown(), not_here, None, rules));
        }
        Err(ReadError::RelayWaits { .. }) => {
            let words = "waits for its first check";
            return Ok(unknown(url.shown(), words, None, Vec::new()));
        }
        Err(e) => return Err(e.into()),
    };
    // the facts are those of the relay that the address is another name of; a target can be an alias itself by now
    for _ in 0..ALIAS_STEPS {
        let target = doc.alias_of.as_deref().and_then(relay::whole);
        let Some(target) = target.filter(|_| doc.state == RelayState::Alias) else {
            break;
        };
        doc = q.relay(&target, budget).await?;
        url = target;
    }
    let of = Of {
        url: &url,
        visit,
        address,
        now_ms,
        not_collected: relay_page::NOT_COLLECTED,
    };
    let stats = relay_page::of_30_days(&of).await?;
    Ok(Column {
        name: relay::link(visit.context(), &doc.url),
        known: Ok(Known { url, doc, stats }),
    })
}

/// What two of the relays have in common in a month.
struct Overlap {
    month: String,
    a: Html,
    b: Html,
    json: String,
    doc: OverlapDoc,
}

/// The overlap of each pair in the last complete month.
async fn overlaps(visit: &Visit, columns: &[Column]) -> Result<Vec<Overlap>, Problem> {
    let known: Vec<(&Column, &Known)> = columns
        .iter()
        .filter_map(|column| Some((column, column.known.as_ref().ok()?)))
        .collect();
    let month = known.first().and_then(|(_, known)| {
        let month = home::last_month(&known.stats.as_ref()?.complete.complete_to)?;
        Some((When::parse(&month).ok()?, month))
    });
    let Some((when, month)) = month else {
        return Ok(Vec::new());
    };
    let mut overlaps = Vec::new();
    for (i, (a, first)) in known.iter().enumerate() {
        for (b, second) in known.iter().skip(i + 1) {
            let ask = OverlapAsk {
                pair: Some((first.url.clone(), second.url.clone())),
                range: Range {
                    since: Since::At(when),
                    until: Some(when),
                },
                ..OverlapAsk::default()
            };
            let page = Paging {
                limit: 1,
                after: None,
            };
            let doc = match stats::overlap(visit.query(), &ask, page, visit.budget()).await {
                // no month has its run yet
                Err(ReadError::NoStatistics { .. }) => return Ok(Vec::new()),
                doc => doc?,
            };
            let json = Address(vec![
                ("month".to_owned(), month.clone()),
                ("relay_a".to_owned(), first.url.as_str().to_owned()),
                ("relay_b".to_owned(), second.url.as_str().to_owned()),
            ]);
            overlaps.push(Overlap {
                month: month.clone(),
                a: a.name.clone(),
                b: b.name.clone(),
                json: json.to("/v1/stats/overlap", &[], &[]),
                doc,
            });
        }
    }
    Ok(overlaps)
}

/// The sentence of a pair: the two shares, or why there are none.
struct Pair {
    a: Html,
    b: Html,
    /// The share of A on B, that of B on A, and the events of both.
    shares: Option<[Html; 3]>,
    /// In the place of the shares.
    none: Html,
}

impl Pair {
    fn new(overlap: &Overlap) -> Pair {
        let item = overlap.doc.items.as_ref().and_then(|items| items.first());
        let shares = item.map(|item| {
            [
                fmt::share(item.a_in_b),
                fmt::share(item.b_in_a),
                fmt::number(item.shared),
            ]
        });
        let word = state::word("items", &overlap.doc.missing);
        let none = match (overlap.doc.not_stored.first(), word) {
            (Some(month), _) => Html::of(&Recipe {
                what: "not in the stored set; the record has the pair",
                n: month.recipe,
            }),
            (None, word) => {
                let word = word.unwrap_or(MissingWord::NotYet);
                state::unknown(&format!("{}.", word.label()))
            }
        };
        Pair {
            a: overlap.a.clone(),
            b: overlap.b.clone(),
            shares,
            none,
        }
    }
}

/// A row of the table: its name, and a cell for each relay, or one for all of them.
struct Row {
    name: String,
    cells: Vec<Option<Html>>,
    all: Option<&'static str>,
}

#[derive(Template)]
#[template(path = "compare.html")]
struct ComparePage {
    page: Page,
    title: Html,
    tab: &'static str,
    list: &'static str,
    columns: Vec<Column>,
    groups: Vec<(&'static str, Vec<Row>)>,
    month: String,
    pairs: Vec<Pair>,
    health: Option<Html>,
}

impl ComparePage {
    fn new(base: Page, columns: Vec<Column>, overlaps: &[Overlap], now_ms: i64) -> ComparePage {
        let known = || {
            columns
                .iter()
                .filter_map(|column| column.known.as_ref().ok())
        };
        let last = now_ms.div_euclid(fmt::DAY_MS) - 1;
        let strips: Vec<chart::Health<'_>> = known()
            .filter_map(|known| {
                let days = known.doc.health_days.as_ref()?;
                Some(chart::Health {
                    relay: &known.doc.url,
                    days: days.iter().map(relay_page::day).collect(),
                })
            })
            .collect();
        let frame = Frame {
            id: "health",
            what: "Census rounds of the relays",
            is_narrow: false,
        };
        let first = last + 1 - i64::try_from(DAYS).unwrap_or_default();
        // before the first closed day the strips would all be empty
        let is_measured = strips.iter().any(|strip| !strip.days.is_empty());
        let health = is_measured.then(|| chart::health_strip(&frame, first, DAYS, &strips));
        let context = &base.context;
        let as_of_ms = known().map(|known| known.doc.as_of_ms).max();
        let source = |format: &str, json: String| Source {
            json: context.json(json),
            ..Source::new(&[format], as_of_ms.unwrap_or_default())
        };
        let mut sources = Vec::new();
        for known in known() {
            let of = |prefix: &str| crate::http::link(prefix, &known.url, None);
            sources.push(source(relay_page::RELAY, of("/v1/relays")));
            let since = relay_page::since_30_days(now_ms);
            let stats = format!("{}?since={since}", of("/v1/stats/relays"));
            sources.extend(
                known
                    .stats
                    .as_ref()
                    .map(|_| source(relay_page::STATS, stats)),
            );
        }
        let pairs = overlaps.iter();
        sources.extend(pairs.map(|pair| source("bigbrotr.stats.overlap/1", pair.json.clone())));
        ComparePage {
            title: title(),
            tab: "compare",
            list: relays::PATH,
            groups: groups(&columns),
            month: overlaps.first().map_or(String::new(), |o| o.month.clone()),
            pairs: overlaps.iter().map(Pair::new).collect(),
            health: health.as_ref().map(|chart| chart.figure.clone()),
            page: Page {
                as_of_ms,
                numbers: health.into_iter().map(|chart| chart.numbers).collect(),
                method: vec![Html::text(
                    "Each number is what this installation saw, with its own base. A time is compared only inside one \
                     network: a relay of Tor is reached through a circuit, which adds seconds.",
                )],
                sources,
                ..base
            },
            columns,
        }
    }

    /// The relays that are not known here, each with the rules that wrote its address.
    fn unknown(&self) -> Vec<(&Column, &Unknown)> {
        let columns = self.columns.iter();
        columns
            .filter_map(|column| Some((column, column.known.as_ref().err()?)))
            .collect()
    }
}

fn title() -> Html {
    Title {
        kind: "Relays".to_owned(),
        ..Title::default()
    }
    .into()
}

/// The facts of the relays by group: a row that no relay has a value of is left out.
fn groups(columns: &[Column]) -> Vec<(&'static str, Vec<Row>)> {
    let known: Vec<Option<&Known>> = columns.iter().map(|c| c.known.as_ref().ok()).collect();
    let networks: Vec<Network> = known.iter().flatten().map(|k| k.doc.network).collect();
    let is_one_network = networks.windows(2).all(|pair| pair.first() == pair.last());
    let month = known
        .iter()
        .flatten()
        .find_map(|k| relay_page::month_of(&k.doc));
    let mut facts: Vec<Option<std::vec::IntoIter<relay_facts::Fact>>> = known
        .iter()
        .map(|known| {
            let known = known.as_ref()?;
            Some(relay_facts::facts(&known.doc, known.stats.as_ref(), month).into_iter())
        })
        .collect();
    let health = columns.iter().map(|column| {
        Some(match &column.known {
            Err(unknown) => state::unknown(unknown.words),
            Ok(known) => {
                let word = relay_facts::health(&known.doc);
                let word = word.unwrap_or_else(|| state::unknown("not measured"));
                match relay_facts::waits(&known.doc) {
                    Some(waits) => cells::based(word, waits, None),
                    None => word,
                }
            }
        })
    });
    let mut groups = vec![(
        "Reach",
        vec![Row {
            name: "Health".to_owned(),
            cells: health.collect(),
            all: None,
        }],
    )];
    // every relay has the same facts in the same order
    loop {
        let row: Vec<_> = facts.iter_mut().map(|f| f.as_mut()?.next()).collect();
        let Some(first) = row.iter().flatten().next() else {
            break;
        };
        let (group, name) = (first.group, first.name.clone());
        let all = (first.is_latency && !is_one_network).then_some("not compared across networks");
        let cells: Vec<Option<Html>> = row.into_iter().map(|fact| fact?.value).collect();
        if cells.iter().all(Option::is_none) {
            continue;
        }
        let row = Row { name, cells, all };
        match groups.last_mut().filter(|(name, _)| *name == group) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((group, vec![row])),
        }
    }
    groups
}

/// The page with no relay to compare, or too many: how many it takes, and the fields to write them in.
#[derive(Template)]
#[template(path = "compare-form.html")]
struct FormPage {
    page: Page,
    title: Html,
    tab: &'static str,
    list: &'static str,
    /// How many relays were given, in words.
    given: String,
    fields: Vec<Html>,
}

impl FormPage {
    fn new(base: Page, given: &[&str], relays: usize) -> FormPage {
        let mut fields: Vec<Html> = given
            .iter()
            .take(MOST)
            .map(|text| fmt::field(text))
            .collect();
        fields.resize(MOST, Html::default());
        FormPage {
            page: base,
            title: title(),
            tab: "compare",
            list: relays::PATH,
            given: match relays {
                0 => "No relay is given.".to_owned(),
                1 => "One relay is given.".to_owned(),
                n => format!("{n} relays are given."),
            },
            fields,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: each relay is compared once, whatever way it is written, in the order of the request, and an empty
    // field of the form is no relay. Source of truth: by hand, and the URL rules of docs/spec/census.md#url-rules.
    #[test]
    fn a_relay_is_given_once() {
        let of = |values: &[&'static str]| given(values.iter().copied());
        assert_eq!(of(&["", " ", ""]), Vec::<&str>::new());
        assert_eq!(
            of(&["wss://nos.lol", "nos.lol", "wss://NOS.lol/", " a.example "]),
            ["wss://nos.lol", "a.example"]
        );
        assert_eq!(of(&["no relay", "no relay"]), ["no relay"]);
    }
}
