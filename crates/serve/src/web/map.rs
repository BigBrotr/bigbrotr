//! The relays by country and by network, now and on the last days (docs/spec/web.md#map): the second tab of Relays. The
//! relays behind a CDN are one group outside the countries: the place of their address is the place of the edge.

use std::sync::Arc;

use askama::Template;
use axum::extract::{RawQuery, State};
use bigbrotr_core::doc::{
    CensusFact, CollectionRole, CollectionScope, MissingWord, Network, RelayCensus, RelayCensusDoc,
    RelayCount, RelayCountsDoc, RelayScope, RelaysBy, ScopeCounts,
};
use bigbrotr_query::missing::{self, Part, Reason};
use bigbrotr_query::stats::{self, RelayCensusAsk};
use bigbrotr_query::{ReadError, RelayFilter};

use super::address::Address;
use super::blocks::{Answer, Choice, Choices, Source, Title, failed};
use super::chart::{
    self, Axis, Chart, Compared, Frame, Plot, Rank, Ranking, Series, Tables, Under, Value, Whole,
};
use super::fmt;
use super::head::{Share, Visit};
use super::home::all;
use super::html::Html;
use super::page::{Page, Place};
use super::state;
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/map";
const JSON: &str = "/v1/relays/count";
const PER_DAY: &str = "/v1/stats/relay-census?by=network";
const TITLE: &str = "Relays by country and network";
/// How the page counts.
const METHOD: [&str; 5] = [
    "A place is that of the address on which the relay answered, seen from this installation: the ISO 3166 code of \
     its country in the geo database that the operator gave.",
    "The addresses are distinct: two relays on one server count once.",
    "An address in the shipped CDN ranges is the edge of the CDN, not the relay: its country would be the country of \
     the edge. So these relays are one group outside the countries, and their addresses are counted apart.",
    "An overlay relay (Tor, I2P, Lokinet) counts its host name as its address, and has no country.",
    "The relays per day are every relay that answered a check on that UTC day, collected or not, each once with its \
     aliases. The day of now has no number until it has ended.",
];
/// What the lines are of, on the page and where they are missing.
const ANSWERED: &str = "Relays that answered, by network";
/// The countries that the ranked list shows; the numbers under it have them all.
const COUNTRIES: usize = 10;
/// The value of the relays behind a CDN, with `by=country`.
const CDN: &str = "cdn";

pub(super) async fn map(
    visit: Visit,
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    let scope: Option<RelayScope> = p.one("scope", params::word);
    p.one("tables", params::word::<String>);
    p.done()?;
    let address = Address(params::pairs(query.as_deref().unwrap_or_default())?);
    let (q, budget) = (visit.query(), visit.budget());
    let here = q.collection().await?;
    let scope = scope.unwrap_or(match here.roles.contains(&CollectionRole::Collect) {
        true => RelayScope::Collected,
        // the scope of what is collected holds no relay here, as in the list
        false => RelayScope::Known,
    });
    let every = RelayFilter {
        scope,
        ..RelayFilter::default()
    };
    // An overlay relay has no address to place, so the countries are those of the clearnet.
    let clearnet = RelayFilter {
        network: vec![Network::Clearnet],
        ..every.clone()
    };
    // One after the other: a request has one slot of its ClickHouse user.
    let networks = q.relay_counts(&every, RelaysBy::Network, budget).await?;
    let countries = q.relay_counts(&clearnet, RelaysBy::Country, budget).await;
    let ask = RelayCensusAsk {
        by: CensusFact::Network,
        ..RelayCensusAsk::default()
    };
    let census = Census {
        runs: here.roles.contains(&CollectionRole::Census),
        has_geo: app.installation.about.geo,
    };
    let per_day = PerDay::new(&here, stats::relay_census(q, &ask, all(), budget).await);
    let base = visit.page(TITLE);
    let page = MapPage::new(
        base,
        &address,
        &networks,
        countries.as_ref(),
        per_day,
        census,
        tables,
    );
    Ok(Html::of(&page))
}

/// What the census can say of a place here.
#[derive(Clone, Copy)]
struct Census {
    runs: bool,
    has_geo: bool,
}

/// The relays that answered on each of the last ended days.
#[derive(Default)]
struct PerDay {
    chart: Chart,
    /// The last of the days, where there is one.
    last: Option<i64>,
}

impl PerDay {
    fn new(here: &CollectionScope, read: Result<RelayCensusDoc, ReadError>) -> PerDay {
        let (word, why) = match read {
            Ok(RelayCensusDoc {
                items: Some(items), ..
            }) if !items.is_empty() => return PerDay::of(&items),
            Ok(doc) => {
                let word = state::word("items", &doc.missing).unwrap_or(MissingWord::NotYet);
                (word, missing::reason(word, Part::Census, here))
            }
            Err(ReadError::NoStatistics(first)) => {
                let (text, fix) = (first.when(), None);
                (MissingWord::NotYet, Reason { text, fix })
            }
            Err(e) => return PerDay::missing(failed(ANSWERED, &e)),
        };
        PerDay::missing(state::block(ANSWERED, word, &why))
    }

    /// `words` in the place of the chart.
    fn missing(words: Html) -> PerDay {
        PerDay {
            chart: Chart {
                figure: words,
                ..Chart::default()
            },
            last: None,
        }
    }

    /// One line for each network that a relay answered on. A day of the census on which none did is a 0, and a day with no
    /// census a gap.
    fn of(items: &[RelayCensus]) -> PerDay {
        let days = items.iter().filter_map(|i| fmt::last_day(&i.day));
        let (Some(first), Some(last)) = (days.clone().min(), days.max()) else {
            return PerDay::default();
        };
        let on = |day: i64| {
            let day = fmt::day(day);
            items.iter().filter(move |i| i.day == day)
        };
        let networks = [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki];
        let networks = networks.map(Network::as_str).into_iter();
        let lines: Vec<Series<'_>> = networks
            .filter(|network| items.iter().any(|i| i.value.as_deref() == Some(network)))
            .map(|network| {
                let value = |day| {
                    let of = on(day).find(|i| i.value.as_deref() == Some(network));
                    match of {
                        Some(of) => Value::Whole(fmt::float(of.relays)),
                        None if on(day).next().is_some() => Value::Whole(0.0),
                        None => Value::None(MissingWord::NotMeasured.label()),
                    }
                };
                Series {
                    name: network,
                    values: (first..=last).map(value).collect(),
                }
            })
            .collect();
        let frame = Frame {
            id: "per-day",
            what: ANSWERED,
            is_narrow: false,
        };
        let plot = Plot {
            x: Axis::Days { first },
            period: "Day",
            unit: "relays",
        };
        PerDay {
            chart: chart::series(&frame, &plot, &lines),
            last: Some(last),
        }
    }
}

#[derive(Template)]
#[template(source = r#"<span class="na">–</span>"#, ext = "html")]
struct Dash;

/// The countries of a scope, when an address has one.
struct Countries {
    chart: Html,
    /// The relays of the clearnet that the geo check gave no country.
    unplaced: u64,
}

#[derive(Template)]
#[template(path = "map.html")]
struct MapPage<'a> {
    page: Page,
    title: Html,
    answer: Html,
    choices: Html,
    networks: &'a RelayCountsDoc,
    countries: Option<Countries>,
    /// In the place of the countries, when their read failed.
    failed: Option<Html>,
    /// The relays that answered per day, or why there is no such number.
    per_day: Html,
    /// The census has a database that gives a place to an address.
    has_geo: bool,
}

impl<'a> MapPage<'a> {
    fn new(
        base: Page,
        address: &Address,
        networks: &'a RelayCountsDoc,
        countries: Result<&'a RelayCountsDoc, &ReadError>,
        per_day: PerDay,
        census: Census,
        tables: Tables,
    ) -> MapPage<'a> {
        let scope = match networks.scope {
            RelayScope::Collected => "collected",
            RelayScope::Known => "known",
        };
        let by_network = format!("{JSON}?by=network&scope={scope}");
        let by_country = format!("{JSON}?by=country&network=clearnet&scope={scope}");
        let context = base.context.clone();
        let source = |json: &str| Source {
            json: context.json(json.to_owned()),
            ..Source::new(&["bigbrotr.relay_counts/1"], networks.as_of_ms)
        };
        let ScopeCounts { collected, known } = networks.scopes;
        let choice = |name, relays: u64| Choice {
            text: format!("{name} {}", fmt::count(relays)),
            href: address.to(PATH, &[], &[("scope", name)]),
            is_here: name == scope,
        };
        let items = countries.map_or(&[][..], |doc| &doc.items);
        let cdn = items.iter().find(|i| i.value.as_deref() == Some(CDN));
        let placed = placed(items);
        let shown = census.has_geo && !placed.is_empty();
        let chart = shown.then(|| ranked(&placed, scope));
        let cdn = cdn.map_or((0, 0), |i| (i.relays, i.addresses_cdn.unwrap_or(0)));
        let cdn = countries.is_ok().then_some(cdn);
        let mut sources = vec![source(&by_network), source(&by_country)];
        sources.extend(per_day.last.map(|last| {
            Source::new(&["bb.relay_census_day"], (last + 1) * fmt::DAY_MS)
                .of_list(context.json(PER_DAY.to_owned()))
        }));
        let numbers = chart.iter().map(|chart| chart.numbers.clone());
        let of_days = per_day.last.map(|_| per_day.chart.numbers);
        MapPage {
            page: Page {
                as_of_ms: Some(networks.as_of_ms),
                place: Some(Place::Relays),
                tables,
                numbers: numbers.chain(of_days).collect(),
                method: METHOD.iter().map(|line| fmt::said(line)).collect(),
                sources,
                share: Some(Share {
                    path: PATH.to_owned(),
                    description:
                        "The relays that this installation knows, by country and by network."
                            .to_owned(),
                }),
                ..base
            },
            title: Title {
                kind: TITLE.to_owned(),
                ..Title::default()
            }
            .into(),
            answer: answer(
                networks,
                shown.then_some(&placed[..]),
                cdn,
                scope,
                census.runs,
            ),
            choices: Choices {
                groups: vec![(
                    "Which relays",
                    vec![choice("collected", collected), choice("known", known)],
                )],
            }
            .into(),
            countries: chart.map(|chart| {
                let unplaced = items.iter().find(|i| i.value.is_none());
                Countries {
                    chart: chart.figure,
                    unplaced: unplaced.map_or(0, |i| i.relays),
                }
            }),
            failed: countries.err().map(|e| failed("By country", e)),
            per_day: per_day.chart.figure,
            has_geo: census.has_geo,
            networks,
        }
    }

    /// The addresses in the CDN ranges; an overlay relay has none that could be in one.
    fn on_a_cdn(&self, network: &RelayCount) -> Html {
        let is_clearnet = network.value.as_deref() == Some(Network::Clearnet.as_str());
        self.or_dash(&network.addresses_cdn.filter(|_| is_clearnet))
    }

    /// `n`, and a dash for a number that is not there.
    fn or_dash(&self, n: &Option<u64>) -> Html {
        n.map_or_else(|| Html::of(&Dash), fmt::number)
    }
}

/// How many countries have a relay, and the first one of them; with no place for any relay, how many relays there are,
/// and with no check of one of them that nothing more is known. `cdn`: the relays behind a CDN and their addresses; `None`
/// when their read failed.
fn answer(
    networks: &RelayCountsDoc,
    placed: Option<&[&RelayCount]>,
    cdn: Option<(u64, u64)>,
    scope: &str,
    is_checked: bool,
) -> Html {
    let one = |n: u64, one, many| if n == 1 { one } else { many };
    let on_a_cdn = cdn.map(|(relays, edges)| {
        let on = format!(
            "behind a CDN, on {} {}, in no country",
            fmt::count(edges),
            one(edges, "address", "addresses")
        );
        (fmt::number(relays), on)
    });
    let first = placed.and_then(|placed| Some((placed, *placed.first()?)));
    let (value, words, beside) = match first {
        Some((placed, first)) => {
            let countries = u64::try_from(placed.len()).unwrap_or(u64::MAX);
            let all = placed.iter().map(|country| country.relays).sum();
            let words = one(countries, "country has", "countries have");
            let code = first.value.as_deref().unwrap_or_default();
            let most = (
                fmt::share(fmt::ratio(first.relays, all)),
                format!("of the relays with a place are in {code}"),
            );
            (
                countries,
                format!("{words} a {scope} relay"),
                std::iter::once(most).chain(on_a_cdn).collect(),
            )
        }
        None => (
            networks.total,
            format!("{scope} {}", one(networks.total, "relay", "relays")),
            match networks.addresses {
                Some(n) => {
                    let all = (fmt::number(n), one(n, "address", "addresses").to_owned());
                    std::iter::once(all).chain(on_a_cdn).collect()
                }
                None => {
                    let (word, turn) = match is_checked {
                        true => ("not checked yet", ": the census checks each relay in turn"),
                        false => (MissingWord::NotMeasured.label(), ""),
                    };
                    let what = "on which addresses they are, and which are behind a CDN";
                    vec![(state::unknown(word), format!("{what}{turn}"))]
                }
            },
        ),
    };
    let answer = Answer {
        value: fmt::number(value),
        words: Html::text(&words),
        change: None,
        also: beside,
    };
    answer.into()
}

/// The items that are a country.
fn placed(items: &[RelayCount]) -> Vec<&RelayCount> {
    let is_country = |i: &&RelayCount| i.value.as_deref().is_some_and(|value| value != CDN);
    items.iter().filter(is_country).collect()
}

fn ranked(countries: &[&RelayCount], scope: &str) -> Chart {
    let named: Vec<(&str, Option<String>, u64)> = countries
        .iter()
        .filter_map(|country| {
            let code = country.value.as_deref()?;
            let link = Address(vec![("country".to_owned(), code.to_owned())]);
            let link = link.to("/relays", &[], &[("scope", scope)]);
            Some((code, Some(link), country.relays))
        })
        .collect();
    let rows: Vec<Rank<'_>> = named
        .iter()
        .map(|(name, link, value)| Rank {
            counted: None,
            name,
            link: link.as_deref(),
            value: *value,
            before: None,
        })
        .collect();
    let frame = Frame {
        id: "by-country",
        what: "Relays by country",
        is_narrow: false,
    };
    let ranking = Ranking {
        things: "Country",
        unit: "Relays",
        whole: Whole::Parts(rows.iter().map(|row| row.value).sum()),
        rows: COUNTRIES,
        compared: Compared::Nothing,
    };
    let numbers = Under {
        heads: &["Relays", "Addresses"],
        rows: countries
            .iter()
            .filter_map(|c| {
                Some((
                    c.value.as_deref()?,
                    vec![c.relays, c.addresses.unwrap_or(0)],
                ))
            })
            .collect(),
    };
    chart::ranked_over(&frame, &ranking, &rows, &numbers)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A value with its relays, their addresses and those of a CDN.
    type Item = (Option<&'static str>, u64, u64, u64);

    fn counts(by: &str, items: &[Item]) -> RelayCountsDoc {
        let sum = |of: fn(&Item) -> u64| items.iter().map(of).sum::<u64>();
        let list: Vec<_> = items
            .iter()
            .map(|(value, relays, addresses, cdn)| {
                json!({"value": value, "relays": relays, "addresses": addresses, "addresses_cdn": cdn})
            })
            .collect();
        serde_json::from_value(json!({
            "format": "bigbrotr.relay_counts/1", "by": by, "scope": "collected", "items": list,
            "total": sum(|i| i.1), "addresses": sum(|i| i.2), "addresses_cdn": sum(|i| i.3),
            "scopes": {"collected": 1_482, "known": 21_604}, "as_of_ms": 1_796_812_937_104_i64,
            "links": {"self": null}
        }))
        .unwrap()
    }

    fn text(countries: Result<&RelayCountsDoc, &ReadError>, has_geo: bool) -> String {
        let networks = [
            (Some("clearnet"), 1_388, 1_009, 58),
            (Some("tor"), 89, 89, 0),
        ];
        let networks = counts("network", &networks);
        let address = Address(Vec::new());
        let (base, tables) = (Page::default(), Tables::Closed);
        let runs = true;
        let census = Census { runs, has_geo };
        let per_day = PerDay::default();
        let page = MapPage::new(
            base, &address, &networks, countries, per_day, census, tables,
        );
        let html = Html::of(&page).to_string();
        words(html.split("<main").nth(1).unwrap())
    }

    /// The text of `html`, one space between two parts.
    fn words(html: &str) -> String {
        let html = html.replace("&nbsp;", " ");
        let parts = html.split('<').filter_map(|part| part.split_once('>'));
        let words: Vec<&str> = parts
            .flat_map(|(_, text)| text.split_whitespace())
            .collect();
        words.join(" ")
    }

    // Property (`web::map_cdn_apart`): the relays behind a CDN are in no country, the countries after the tenth are one
    // row, each country has its addresses, and the relays with no place are named. Source of truth: the numbers here.
    #[test]
    fn a_cdn_is_no_country() {
        let mut items = vec![
            (Some("US"), 402, 340, 0),
            (Some("DE"), 291, 228, 0),
            (Some("cdn"), 118, 0, 58),
        ];
        let more = ["FI", "FR", "NL", "CA", "JP", "GB", "SG", "CH", "PL", "AT"];
        items.extend(more.map(|code| (Some(code), 20, 11, 0)));
        items.push((None, 33, 30, 0));
        let text = text(Ok(&counts("country", &items)), true);
        // 402 + 291 + 10 × 20 = 893, and the last two of them are the others
        for words in [
            "1 US 402 45.0 % 2 DE 291 32.6 %",
            "10 CH 20 2.2 % others 40 4.5 %",
            "US 402 340",
            "AT 20 11",
            "33 relays have no place",
            "12 countries have a collected relay 45.0 % of the relays with a place are in US",
            "118 behind a CDN, on 58 addresses, in no country",
            "clearnet 1,388 1,009 58",
            "tor 89 89 –",
        ] {
            assert!(text.contains(words), "{words}: {text}");
        }
        assert!(
            !text.contains("cdn 118") && !text.contains("not measured"),
            "{text}"
        );
    }

    // Property (`web::map_cdn_apart`): with no geo database the page says so and keeps the networks and the CDN group; with
    // one that placed no relay yet it says that. Source of truth: docs/spec/web.md#map.
    #[test]
    fn no_database_is_no_country() {
        let items = [(Some("cdn"), 118, 0, 58), (None, 1_270, 951, 0)];
        let doc = counts("country", &items);
        let none = text(Ok(&doc), false);
        assert!(
            none.contains("Location not measured: no geo database in [census]"),
            "{none}"
        );
        assert!(
            none.contains("118 behind a CDN, on 58 addresses, in no country"),
            "{none}"
        );
        assert!(none.contains("clearnet 1,388"), "{none}");
        assert!(none.contains("1,477 collected relays"), "{none}");
        let early = text(Ok(&doc), true);
        assert!(early.contains("No relay has a country yet"), "{early}");
        assert!(!none.contains("By country </") && !early.contains("not measured: no geo"));
    }

    // Property: there is one line for each network that a relay answered on in the days; on a day of the census on which
    // none did it is at 0, and a day with no census is a gap with its word, never a 0. Source of truth:
    // docs/spec/web.md#map and "unknown is not zero" of #states; the days here.
    #[test]
    fn a_day_with_no_census_is_a_gap() {
        let item = |day: &str, network: &str, relays| RelayCensus {
            day: day.to_owned(),
            value: Some(network.to_owned()),
            relays,
            counted: relays,
            share: None,
            addresses: relays,
            addresses_cdn: 0,
        };
        let per_day = PerDay::of(&[
            item("2026-12-05", "clearnet", 900),
            item("2026-12-05", "tor", 40),
            item("2026-12-06", "clearnet", 910),
            item("2026-12-08", "clearnet", 920),
            item("2026-12-08", "tor", 41),
        ]);
        assert_eq!(per_day.last, Some(20_795));
        let numbers = words(per_day.chart.numbers.as_str());
        for row in [
            "clearnet, relays tor, relays",
            "2026-12-05 900 40",
            "2026-12-06 910 0",
            "2026-12-07 not measured by this installation 2026-12-08",
            "2026-12-08 920 41",
        ] {
            assert!(numbers.contains(row), "{row}: {numbers}");
        }
        assert!(!numbers.contains("i2p"), "{numbers}");
        assert_eq!(PerDay::of(&[]).last, None);
    }

    // Property: where the read of the countries failed, a notice stands in their place, the networks stay, and no number
    // comes from the read that failed. Source of truth: docs/spec/web.md#speed, "A block whose read fails".
    #[test]
    fn the_countries_fail_alone() {
        let e = ReadError::SearchBuilding {
            progress: 3,
            from: None,
        };
        let text = text(Err(&e), true);
        for words in [
            "By country: not read this time",
            "1,477 collected relays",
            "clearnet 1,388",
        ] {
            assert!(text.contains(words), "{words}: {text}");
        }
        for words in [
            "No relay has a country",
            "0 behind a CDN",
            "Location not measured",
        ] {
            assert!(!text.contains(words), "{words}: {text}");
        }
    }
}
