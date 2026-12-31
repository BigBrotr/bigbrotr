//! Two to four relays side by side (docs/spec/web.md#compare): the facts of their pages in one table, each number with
//! its own base, then what they have in common and their health on one axis of time.

use std::collections::HashSet;

use askama::Template;
use axum::extract::RawQuery;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{MissingWord, Network, OverlapDoc, RelayDoc, RelayState, StatsRelayDoc};
use bigbrotr_core::url::{RelayUrl, UrlError, reference};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, OverlapAsk, Paging, Range, Since, When};

use super::address::Address;
use super::blocks::{Source, Title, Unread, or_unread};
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
use crate::http::params::{self, Params};

pub(super) const PATH: &str = Place::Compare.path();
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
        tables,
        ..visit.at(Place::Compare)
    };
    if !(LEAST..=MOST).contains(&given.len()) {
        return Ok(Html::of(&FormPage::new(base, &given, given.len())));
    }
    let now_ms = clock::now_ms();
    let mut columns: Vec<Known> = Vec::with_capacity(given.len());
    let mut unknown = Vec::new();
    let mut failed = Vec::new();
    for input in &given {
        match column(&visit, &address, input, now_ms).await {
            Err(e) => failed.push((format!("The facts of {}", shown(input)), e)),
            Ok(Err(next)) => unknown.push(next),
            // an alias beside its relay is that relay
            Ok(Ok(next)) if columns.iter().any(|column| column.url == next.url) => {}
            Ok(Ok(next)) => columns.push(next),
        }
    }
    if columns.len() < LEAST {
        // whether there is something to compare is not known then
        if let Some((_, e)) = failed.pop() {
            return Err(e.into());
        }
        let relays = columns.len() + unknown.len();
        let form = FormPage::new(base, &given, relays);
        return Ok(Html::of(&form.without(columns.len(), unknown)));
    }
    let mut unread = Vec::new();
    for (of, e) in failed {
        unread.extend(or_unread(&of, Err::<(), _>(e))?.err());
    }
    let overlaps = or_unread(
        "The events that they share",
        overlaps(&visit, &columns).await,
    )?;
    let mut page = ComparePage::new(base, columns, unknown, overlaps, now_ms);
    let unread = unread.into_iter().map(|unread| unread.notice);
    page.unread.splice(..0, unread);
    Ok(Html::of(&page))
}

/// A given address as the page writes it.
fn shown(input: &str) -> String {
    reference(input).map_or_else(|_| cells::cut(input, 80), |url| url.shown())
}

/// The relays of the request, each once and in its order. A form sends its empty fields too.
fn given<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let one = |text: &str| reference(text).map_or(text.to_owned(), |url| url.as_str().to_owned());
    let mut seen = HashSet::new();
    let values = values.map(str::trim).filter(|value| !value.is_empty());
    values.filter(|value| seen.insert(one(value))).collect()
}

/// One relay of the page: a column of the table.
struct Known {
    /// The address as every page writes it, a link where it has a page.
    name: Html,
    /// The relay that the facts are of.
    url: RelayUrl,
    doc: RelayDoc,
    /// `None` before the first closed day.
    stats: Result<Option<StatsRelayDoc>, Unread>,
}

impl Known {
    fn stats(&self) -> Option<&StatsRelayDoc> {
        self.stats.as_ref().ok()?.as_ref()
    }
}

/// A given address with no facts here: one line over the table.
struct Unknown {
    name: Html,
    words: &'static str,
    /// Why it is no address of a relay.
    why: Option<UrlError>,
    /// The URL rules that wrote the address in another way.
    rules: Vec<Rule>,
}

async fn column(
    visit: &Visit,
    address: &Address,
    input: &str,
    now_ms: i64,
) -> Result<Result<Known, Unknown>, ReadError> {
    let unknown = |shown: String, words, why, rules| {
        Err(Unknown {
            name: relay::name(&shown),
            words,
            why,
            rules,
        })
    };
    let not_here = "not known here";
    let mut url = match reference(input) {
        Ok(url) => url,
        Err(why) => return Ok(unknown(shown(input), not_here, Some(why), Vec::new())),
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
        Err(e) => return Err(e),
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
    let of_stats = format!("The statistics of {}", url.shown());
    let stats = or_unread(&of_stats, relay_page::of_30_days(&of).await)?;
    Ok(Ok(Known {
        name: relay::link(visit.context(), &doc.url),
        url,
        doc,
        stats,
    }))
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
async fn overlaps(visit: &Visit, known: &[Known]) -> Result<Vec<Overlap>, ReadError> {
    let month = known.iter().find_map(|known| {
        let month = home::last_month(&known.stats()?.complete.complete_to)?;
        Some((When::parse(&month).ok()?, month))
    });
    let Some((when, month)) = month else {
        return Ok(Vec::new());
    };
    let mut overlaps = Vec::new();
    for (i, first) in known.iter().enumerate() {
        for second in known.iter().skip(i + 1) {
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
                a: first.name.clone(),
                b: second.name.clone(),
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
                what: "not among the 1,000 relays with the most events of the month; the record has the pair",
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
    columns: Vec<Known>,
    unknown: Vec<Unknown>,
    groups: Vec<(&'static str, Vec<Row>)>,
    /// In the place of a relay, and of the statistics of one.
    unread: Vec<Html>,
    month: String,
    pairs: Vec<Pair>,
    /// In the place of the pairs.
    no_pairs: Option<Html>,
    health: Option<Html>,
}

impl ComparePage {
    fn new(
        base: Page,
        columns: Vec<Known>,
        unknown: Vec<Unknown>,
        overlaps: Result<Vec<Overlap>, Unread>,
        now_ms: i64,
    ) -> ComparePage {
        let (overlaps, no_pairs) = match overlaps {
            Ok(overlaps) => (overlaps, None),
            Err(unread) => (Vec::new(), Some(unread.notice)),
        };
        let last = now_ms.div_euclid(fmt::DAY_MS) - 1;
        let strips: Vec<chart::Health<'_>> = columns
            .iter()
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
        let as_of_ms = columns.iter().map(|known| known.doc.as_of_ms).max();
        let source = |format: &str, json: String| Source {
            json: context.json(json),
            ..Source::new(&[format], as_of_ms.unwrap_or_default())
        };
        let mut sources = Vec::new();
        for known in &columns {
            let of = |prefix: &str| crate::http::link(prefix, &known.url, None);
            sources.push(source(relay_page::RELAY, of("/v1/relays")));
            let since = relay_page::since_30_days(now_ms);
            let stats = format!("{}?since={since}", of("/v1/stats/relays"));
            sources.extend(known.stats().map(|_| source(relay_page::STATS, stats)));
        }
        let pairs = overlaps.iter();
        sources.extend(pairs.map(|pair| source("bigbrotr.stats.overlap/1", pair.json.clone())));
        ComparePage {
            title: Title::at(Place::Compare).into(),
            tab: "compare",
            list: relays::PATH,
            groups: groups(&columns),
            month: overlaps.first().map_or(String::new(), |o| o.month.clone()),
            pairs: overlaps.iter().map(Pair::new).collect(),
            no_pairs,
            unread: columns
                .iter()
                .filter_map(|known| Some(known.stats.as_ref().err()?.notice.clone()))
                .collect(),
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
            unknown,
        }
    }
}

/// The facts of the relays by group: a row that no relay has a value of is left out.
fn groups(known: &[Known]) -> Vec<(&'static str, Vec<Row>)> {
    let networks: Vec<Network> = known.iter().map(|k| k.doc.network).collect();
    let is_one_network = networks.windows(2).all(|pair| pair.first() == pair.last());
    let month = known.iter().find_map(|k| relay_page::month_of(&k.doc));
    let mut facts: Vec<std::vec::IntoIter<relay_facts::Fact>> = known
        .iter()
        .map(|k| relay_facts::facts(&k.doc, k.stats(), month).into_iter())
        .collect();
    let health = known.iter().map(|known| {
        let word = relay_facts::health(&known.doc);
        let word = word.unwrap_or_else(|| state::unknown(MissingWord::NotMeasured.label()));
        Some(match relay_facts::waits(&known.doc) {
            Some(waits) => cells::based(word, waits, None),
            None => word,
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
        let row: Vec<_> = facts.iter_mut().map(Iterator::next).collect();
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
    /// The given ones that have no facts here.
    unknown: Vec<Unknown>,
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
            title: Title::at(Place::Compare).into(),
            tab: "compare",
            list: relays::PATH,
            given: match relays {
                0 => "No relay is given.".to_owned(),
                1 => "One relay is given.".to_owned(),
                n => format!("{n} relays are given."),
            },
            unknown: Vec::new(),
            fields,
        }
    }

    /// The page after a request with enough relays, of which only `known` have facts here.
    fn without(self, known: usize, unknown: Vec<Unknown>) -> FormPage {
        if unknown.is_empty() {
            return self;
        }
        FormPage {
            given: match known {
                0 => "None of the given relays has facts here.".to_owned(),
                _ => "Only one of the given relays has facts here.".to_owned(),
            },
            unknown,
            ..self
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
