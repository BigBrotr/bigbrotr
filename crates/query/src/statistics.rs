//! The statistics of `bigbrotr_pages::statistics`: one number of each, and one with all that is known of it. Each comes from what
//! the nights counted, but for the relays that are online, which the newest checks say. One that no night counts yet says so.

mod events;
mod losses;
mod pubkeys;
mod sets;

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{ProblemField, RelayState as Life, Sought};
use bigbrotr_core::time::Date;
use bigbrotr_core::{clock, num};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::shape::{
    AVERAGE_COPIES, COPIES, Count, Counts, EVENTS, Hours, IN_BOTH, Matrix, Measure, Moved,
    OverTime, RELAYS, SHARE_ONE_RELAY, Thing, Value,
};
use bigbrotr_pages::statistics::{All, Block, Each, Form, One, Stand};
use bigbrotr_pages::things::{Names, RelayState};
use bigbrotr_pages::to::Place;

use crate::changes::{self, is_online};
use crate::counted::{
    Cells, Night, Number, OfRelay, Pair, Sum, Volume, WAYS, copies, largest, over_months, summed,
};
use crate::error::invalid;
use crate::kind::{families, nips};
use crate::reader::{Reader, whole};
use crate::relay::day_of;
use crate::relay::rows::LastCheck;
use crate::relay::standing::{seconds, standing};
use crate::{Budget, Query, ReadError};

const ZAP: u16 = 9735;
const DELETION: u16 = 5;
const VANISH: u16 = 62;
/// The hours of the week are an average of so many weeks.
const WEEKS: u16 = 4;
/// So many rows stand in a list of a page, and so many relays in the field of each two.
const FIRST: usize = 20;
/// The share from which on two relays have nearly the same.
const SAME: f64 = 0.9;

const EVENTS_OF: (Count, Number) = (EVENTS, |one| Some(num::float(one.events)));

/// What the relays answer now.
struct Online {
    states: Vec<(RelayState, u64)>,
    /// What came at the last check in place of an answer.
    errors: Vec<(&'static str, u64)>,
}

impl Online {
    fn online(&self) -> Option<u64> {
        changes::online(self.states.iter().copied())
    }
}

impl Query {
    /// One number of each statistic.
    pub async fn statistics(&self, asked: Asked, budget: Budget) -> Result<All, ReadError> {
        let now_ms = clock::now_ms();
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        // what the relays answered on a past day is not kept as a count
        let online = match asked.get("as_of") {
            None => db.part(|db| self.online(now_ms, db)).await,
            Some(_) => None,
        };
        let day = night.as_ref().map(|night| night.day());
        let (mut cells, mut gone, mut same) = (None, None, None);
        let (mut followers, mut lists) = (None, None);
        let (mut for_most, mut one_company) = (None, None);
        let (mut volume, mut cohorts, mut hours) = (None, None, None);
        let (mut delays, mut cited, mut most_cited) = (None, None, None);
        if let Some(night) = &night {
            (volume, cohorts, hours) = (
                db.part(|db| night.volume(None, db)).await,
                db.part(|db| night.cohorts(db)).await,
                db.part(|db| night.hours(None, WEEKS, db)).await,
            );
            (delays, cited, most_cited) = (
                db.part(|db| night.delays(1, None, db)).await,
                db.part(|db| night.cited(WAYS[0], db)).await,
                db.part(|db| night.most_cited_over_time(WAYS[0], db)).await,
            );
            cells = Some(night.cells(db).await?);
            gone = db.part(|db| night.lost_by_month(db)).await;
            (followers, lists) = (
                db.part(|db| night.followers(db)).await,
                db.part(|db| night.with_a_list(db)).await,
            );
            (for_most, one_company) = (
                db.part(|db| sets::for_most_by_month(night, db)).await,
                db.part(|db| night.only_with_one_company(db)).await,
            );
            same = db.part(|db| night.same(db)).await;
        }
        let no_whole_month = match &night {
            Some(night) => {
                let lacks = for_most.as_ref().is_some_and(Vec::is_empty);
                self.no_whole_month(lacks, night, db).await
            }
            None => None,
        };
        let today = Date::from_days(day_of(now_ms).into());
        // a count with no number, now or in a month, says nothing
        let counted = |now: Option<Moved>, values: Vec<Option<f64>>, one_in: u8| {
            let is_said = now.is_some() || values.iter().any(Option::is_some);
            match is_said {
                true => Stand::Counted {
                    now,
                    values,
                    one_in,
                },
                false => Stand::NoData,
            }
        };
        let at_once = |now: f64| Moved { now, before: None };
        let only_now = |now: Option<u64>| counted(now.map(num::float).map(at_once), Vec::new(), 1);
        let stand = |word: &str| {
            let of = |is_of: &dyn Fn(u16) -> bool, count: (Count, Number)| {
                let (Some(cells), Some(day)) = (cells, day) else {
                    return Stand::NoData;
                };
                let made = over_months(day, &cells.months(is_of), &[count]);
                let one = made.counts.into_iter().next();
                one.map_or(Stand::NoData, |one| counted(one.now, one.values, 1))
            };
            let of_pubkeys = |made: fn(Date, &[Volume]) -> OverTime| {
                let (Some(volume), Some(day)) = (volume.as_deref(), day) else {
                    return Stand::NoData;
                };
                let one = made(day, volume).counts.into_iter().next();
                one.map_or(Stand::NoData, |one| counted(one.now, one.values, 1))
            };
            // what it is now is not the last month of its line
            let now_and = |now: Option<f64>, over_time: Option<OverTime>| {
                let one = over_time.and_then(|all| all.counts.into_iter().next());
                let values = one.map(|one| one.values).unwrap_or_default();
                counted(now.map(at_once), values, 1)
            };
            // a number that is a state: it is now what the month that is not over has
            let state = |over_time: Option<OverTime>| {
                now_and(over_time.as_ref().and_then(pubkeys::newest), over_time)
            };
            // of the last full month, from a sample of a large record
            let of_sets =
                |by_month: Option<&[(u32, f64)]>,
                 over_time: fn(Date, &[(u32, f64)]) -> OverTime| {
                    let (Some(night), Some(by_month)) = (&night, by_month) else {
                        return Stand::NoData;
                    };
                    let now = sets::latest(by_month);
                    let values = over_time(night.day(), by_month).counts.into_iter().next();
                    let values = values.map(|one| one.values).unwrap_or_default();
                    counted(now, values, night.one_in())
                };
            match word {
                "delay" => now_and(
                    delays.as_ref().and_then(|all| all.in_30_days.half_s()),
                    delays
                        .as_ref()
                        .zip(day)
                        .map(|(all, day)| all.over_time(day)),
                ),
                "most-cited-events" => {
                    let most = cited.as_ref().and_then(|all| all.first());
                    now_and(most.map(|(_, n)| num::float(*n)), most_cited.clone())
                }
                "active-pubkeys" => of_pubkeys(pubkeys::active_over_time),
                "most-active-pubkeys" => of_pubkeys(pubkeys::most_active_over_time),
                "returning-pubkeys" => {
                    let cohorts = cohorts.as_deref().zip(day);
                    let now = cohorts.and_then(|(all, day)| pubkeys::after_one_month(day, all));
                    counted(now, Vec::new(), 1)
                }
                "hours-of-the-week" => {
                    only_now(hours.as_ref().and_then(|all| all.iter().max().copied()))
                }
                "events" => of(&|_| true, EVENTS_OF),
                "zaps" => of(&|kind| kind == ZAP, EVENTS_OF),
                "deletion-requests" => of(&|kind| kind == DELETION, EVENTS_OF),
                "copies-per-event" => of(&|_| true, (AVERAGE_COPIES, Sum::average)),
                "no-longer-found" => state(
                    gone.clone()
                        .zip(day)
                        .map(|(all, day)| losses::gone_over_time(day, all)),
                ),
                "relay-lists" => state(
                    lists
                        .clone()
                        .zip(day)
                        .map(|(all, day)| sets::lists_over_time(day, all)),
                ),
                "relays-for-most-events" => of_sets(for_most.as_deref(), sets::for_most_over_time),
                "groups-of-relays" => of_sets(one_company.as_deref(), shares_over_time),
                "events-in-common" => only_now(same),
                "followers" => state(
                    followers
                        .as_deref()
                        .zip(day)
                        .map(|(all, day)| pubkeys::with_ten_over_time(day, all)),
                ),
                "relays-online" => only_now(online.as_ref().and_then(Online::online)),
                _ => Stand::NoData,
            }
        };
        let start = over_months(day.unwrap_or(today), &[], &[]).start;
        Ok(All {
            as_of: seconds(now_ms),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            no_whole_month,
            each: Each::of(start, None, stand),
            hours: hours.map(Hours),
        })
    }

    /// The statistic `word`, one of `bigbrotr_pages::statistics::words`.
    pub async fn statistic(
        &self,
        word: &'static str,
        asked: Asked,
        budget: Budget,
    ) -> Result<One, ReadError> {
        let now_ms = clock::now_ms();
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        let mut one = One {
            as_of: seconds(now_ms),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            statistic: word,
            names: Names::new(),
            no_whole_month: None,
            facts: Vec::new(),
            over_time: None,
            blocks: Vec::new(),
        };
        // what this one reads is of now alone
        let is_now = one.asked.get("as_of").is_none();
        if word == "relays-online" {
            if is_now {
                relays_online(&mut one, &self.online(now_ms, db).await?);
            }
        } else if let Some(night) = &night {
            match word {
                "active-pubkeys" => {
                    let kind = kind_of(&one.asked)?;
                    pubkeys::active(&mut one, night, kind, db).await?;
                }
                "most-active-pubkeys" => {
                    let kind = kind_of(&one.asked)?;
                    pubkeys::most_active(&mut one, night, kind, db).await?;
                }
                "returning-pubkeys" => pubkeys::returning(&mut one, night, db).await?,
                "followers" => pubkeys::followers(&mut one, night, db).await?,
                "hours-of-the-week" => {
                    let of = (kind_of(&one.asked)?, weeks_of(&one.asked)?);
                    pubkeys::hours(&mut one, night, of, db).await?;
                }
                "events" => all_events(&mut one, night.day(), night.cells(db).await?),
                "copies-per-event" => {
                    copies_per_event(&mut one, night, db).await?;
                    one.no_whole_month = self.no_whole_month(lacks(&one), night, db).await;
                }
                "zaps" => events::zaps(&mut one, night, db).await?,
                "delay" => {
                    let urls = self.addresses(now_ms, db).await?;
                    events::delay(&mut one, night, &urls, db).await?;
                }
                "most-cited-events" => self.most_cited(&mut one, night, db).await?,
                "deletion-requests" => {
                    let urls = self.addresses(now_ms, db).await?;
                    losses::deletion_requests(&mut one, night, &urls, db).await?;
                }
                "no-longer-found" => {
                    let urls = self.addresses(now_ms, db).await?;
                    losses::no_longer_found(&mut one, night, &urls, db).await?;
                }
                "relays-for-most-events" => {
                    let urls = self.addresses(now_ms, db).await?;
                    sets::for_most(&mut one, night, &urls, db).await?;
                    one.no_whole_month = self.no_whole_month(lacks(&one), night, db).await;
                }
                "relay-lists" => {
                    let urls = self.addresses(now_ms, db).await?;
                    sets::relay_lists(&mut one, night, &urls, db).await?;
                }
                "events-in-common" => {
                    let urls = self.addresses(now_ms, db).await?;
                    let relay = one.asked.get("relay").map(|relay| numbered(relay, &urls));
                    let relay = relay.transpose()?;
                    let (pairs, all) = (night.pairs(db).await?, night.relays(db).await?);
                    in_common(&mut one, pairs, all, &urls, relay);
                }
                _ => {}
            }
        }
        if one.facts.is_empty() {
            let of = Count::new("now", "Now");
            one.facts.push(fact(of, None));
        }
        Ok(one)
    }

    async fn online(&self, now_ms: i64, db: Reader<'_>) -> Result<Online, ReadError> {
        let all = self.registry(db, now_ms).await?;
        let latest = db.last_checks(None, now_ms).await?;
        let mut states: BTreeMap<RelayState, u64> = BTreeMap::new();
        let mut errors: HashMap<&'static str, u64> = HashMap::new();
        for relay in all.iter().filter(|relay| relay.state != Life::Alias) {
            let state = standing(relay, now_ms).state;
            *states.entry(state).or_default() += 1;
            let last = latest.get(&relay.id).filter(|_| !is_online(state));
            if let Some(why) = last.and_then(LastCheck::why) {
                *errors.entry(why).or_default() += 1;
            }
        }
        let mut errors: Vec<(&'static str, u64)> = errors.into_iter().collect();
        errors.sort_by_key(|(words, n)| (std::cmp::Reverse(*n), *words));
        Ok(Online {
            states: states.into_iter().collect(),
            errors,
        })
    }
}

/// Whether a list of it has no number.
fn lacks(one: &One) -> bool {
    one.blocks.iter().any(|block| block.form.is_none())
}

/// The number of the relay that a reader wrote as `relay`.
fn numbered(relay: &str, urls: &[(u32, String)]) -> Result<u32, ReadError> {
    let host = |url: &str| {
        url.split_once("://")
            .map_or(url, |(_, host)| host)
            .to_lowercase()
    };
    let found = urls.iter().find(|(_, url)| host(url) == host(relay));
    found.map(|(id, _)| *id).ok_or_else(|| {
        let reason = "no relay that is known here".to_owned();
        invalid(vec![ProblemField::new("relay", reason)])
    })
}

/// The kind that a reader chose.
fn kind_of(asked: &Asked) -> Result<Option<u16>, ReadError> {
    let kind = asked.get("kind").map(|kind| {
        let reason = "the number of a kind, 0 to 65535".to_owned();
        let wrong = |_| invalid(vec![ProblemField::new("kind", reason)]);
        kind.parse::<u16>().map_err(wrong)
    });
    kind.transpose()
}

fn weeks_of(asked: &Asked) -> Result<u16, ReadError> {
    match asked.get("weeks") {
        None | Some("") => Ok(WEEKS),
        Some("52") => Ok(52),
        Some(_) => Err(invalid(vec![ProblemField::new(
            "weeks",
            "52, or none for 4".to_owned(),
        )])),
    }
}

fn fact(count: Count, now: Option<f64>) -> Measure {
    Measure {
        count,
        now: now.map(|now| Moved { now, before: None }),
        of: None,
    }
}

/// `form`: `None` is "no data".
fn block(
    id: &'static str,
    name: &'static str,
    note: &'static str,
    form: impl Into<Option<Form>>,
) -> Block {
    Block {
        id,
        name,
        note: note.into(),
        form: form.into(),
        all: None,
    }
}

/// One number of each month.
fn months(day: Date, count: Count, all: impl Iterator<Item = (u32, u64)>) -> OverTime {
    let number: Number = |sum| Some(num::float(sum.events));
    over_months(day, &summed(all), &[(count, number)])
}

/// A share of each month.
fn shares(day: Date, count: Count, all: impl Iterator<Item = (u32, f64)>) -> OverTime {
    // as thousandths of a thousandth: the sums of the months are whole numbers
    const PARTS: f64 = 1e6;
    let number: Number = |sum| Some(num::float(sum.events) / PARTS);
    let all = all.map(|(month, share)| (month, num::whole(share * PARTS)));
    over_months(day, &summed(all), &[(count, number)])
}

fn shares_over_time(day: Date, by_month: &[(u32, f64)]) -> OverTime {
    let count = Count::share("only_there", "Only there");
    shares(day, count, by_month.iter().copied())
}

/// The last month that is over, of the first count of `over_time`, and the one before it.
fn last_month(over_time: &OverTime) -> Measure {
    Measure {
        count: Count::new("last_month", "Last full month"),
        now: over_time.counts.first().and_then(|one| one.now),
        of: None,
    }
}

fn all_events(one: &mut One, day: Date, cells: &Cells) {
    let kinds = cells.kinds();
    let over_time = over_months(day, &cells.months(|_| true), &[EVENTS_OF]);
    one.facts = vec![
        fact(
            Count::new("in_all", "In all"),
            Some(num::float(Sum::of(&kinds).events)),
        ),
        last_month(&over_time),
        fact(
            Count::new("kinds", "Kinds"),
            Some(num::float(whole(kinds.len()))),
        ),
    ];
    one.over_time = Some(over_time);
    one.blocks = vec![
        block(
            "families",
            "Families",
            "All time.",
            Form::Counts("Family", families(&kinds)),
        ),
        Block {
            all: Some(Place::Kinds.into()),
            ..block(
                "nips",
                "By NIP",
                "All time.",
                Form::Counts("NIP", nips(day, cells, &kinds)),
            )
        },
    ];
}

/// The events of some kinds, each a line of the chart.
fn of_kind(one: &mut One, day: Date, cells: &Cells, kinds: &[(u16, Count)]) {
    let mut all: Option<OverTime> = None;
    for (kind, count) in kinds {
        let months = cells.months(|of| of == *kind);
        let made = over_months(day, &months, &[(*count, EVENTS_OF.1)]);
        let in_all = Sum::of(&months).events;
        one.facts.push(fact(*count, Some(num::float(in_all))));
        match &mut all {
            Some(all) => all.counts.extend(made.counts),
            None => {
                one.facts.push(last_month(&made));
                all = Some(made);
            }
        }
    }
    one.over_time = all;
}

async fn copies_per_event(one: &mut One, night: &Night, db: Reader<'_>) -> Result<(), ReadError> {
    let kind = kind_of(&one.asked)?;
    let cells = night.cells(db).await?;
    let months = cells.months(|of| kind.is_none_or(|kind| kind == of));
    let all = Sum::of(&months);
    let counts: [(Count, Number); 2] = [
        (AVERAGE_COPIES, Sum::average),
        (SHARE_ONE_RELAY, Sum::share_on_one),
    ];
    one.facts = vec![
        fact(AVERAGE_COPIES, all.average()),
        fact(SHARE_ONE_RELAY, all.share_on_one()),
        fact(COPIES, Some(num::float(all.copies))),
    ];
    one.over_time = Some(over_months(night.day(), &months, &counts));
    let by_relays = night.by_relays(kind, db).await?;
    one.blocks.push(block(
        "relays",
        "Relays with the event",
        "",
        Form::Counts("Relays", copies(&by_relays)),
    ));
    if kind.is_none() {
        let apart = night.mirrors_as_one(db).await?;
        one.blocks.push(block(
            "mirrors",
            "Mirrors as one",
            "The last full month. Relays with 99 % of the same events count as one.",
            apart.map(|counts| Form::Counts("Relays", counts)),
        ));
        one.blocks.push(Block {
            all: Some(Place::Kinds.into()),
            ..block(
                "by-kind",
                "By kind",
                "The kinds with the most events.",
                Form::Counts("Kind", by_kind(&cells.kinds())),
            )
        });
    }
    Ok(())
}

fn by_kind(kinds: &[Sum]) -> Counts {
    let row = |one: &Sum| {
        let average = one.average().map_or(Value::NoData, Value::from);
        let on_one = one.share_on_one().map_or(Value::NoData, Value::from);
        let kind = Thing::Kind(u16::try_from(one.of).ok()?);
        Some((kind, vec![one.events.into(), average, on_one]))
    };
    Counts::first(
        vec![EVENTS, AVERAGE_COPIES, SHARE_ONE_RELAY],
        kinds.iter().take(FIRST).filter_map(row).collect(),
        whole(kinds.len()),
    )
}

fn relays_online(one: &mut One, now: &Online) {
    let all = now.states.iter().map(|(_, n)| n).sum();
    one.facts = vec![
        fact(Count::new("online", "Online"), now.online().map(num::float)),
        fact(Count::new("known", "Known"), Some(num::float(all))),
    ];
    let states = now.states.iter();
    let states = states.map(|(state, n)| (Thing::Word(state.words()), *n));
    one.blocks.push(block(
        "now",
        "Now",
        "",
        Form::Counts("State", Counts::parts(RELAYS, states.collect(), all)),
    ));
    let failed = now.errors.iter().map(|(_, n)| n).sum();
    let errors = now.errors.iter().map(|(words, n)| (Thing::Word(words), *n));
    one.blocks.push(block(
        "errors",
        "Errors",
        "At the last check.",
        Form::Counts("Error", Counts::parts(RELAYS, errors.collect(), failed)),
    ));
}

/// Of two relays, the share of the events of each that the other one has.
fn of_each(pair: &Pair, all: &HashMap<u32, OfRelay>) -> Option<(f64, f64)> {
    let share = |relay: u32| {
        let events = all.get(&relay)?.events;
        (events > 0).then(|| num::float(pair.events) / num::float(events))
    };
    Some((share(pair.one)?, share(pair.other)?))
}

/// Each of the two has nearly all that the other one has.
fn is_same(pair: &Pair, all: &HashMap<u32, OfRelay>) -> bool {
    of_each(pair, all).is_some_and(|(one, other)| one >= SAME && other >= SAME)
}

fn in_common(
    one: &mut One,
    pairs: &[Pair],
    all: &HashMap<u32, OfRelay>,
    urls: &[(u32, String)],
    relay: Option<u32>,
) {
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let is_asked = |pair: &&Pair| relay.is_none_or(|id| pair.one == id || pair.other == id);
    let asked: Vec<&Pair> = pairs.iter().filter(is_asked).collect();
    let same = asked.iter().filter(|pair| is_same(pair, all)).count();
    one.facts = vec![fact(
        Count::new("pairs", "Pairs of relays that each have 90 % of the other"),
        Some(num::float(whole(same))),
    )];
    let row = |pair: &&Pair| {
        // the one that was asked for stands first
        let pair = match relay {
            Some(id) if pair.other == id => Pair {
                one: pair.other,
                other: pair.one,
                ..**pair
            },
            _ => **pair,
        };
        let names = [pair.one, pair.other].map(|id| urls.get(&id).copied().cloned());
        let (first, second) = of_each(&pair, all)?;
        let names = names.into_iter().collect::<Option<Vec<String>>>()?;
        let values = vec![pair.events.into(), first.into(), second.into()];
        Some((Thing::Relays(names), values))
    };
    let columns = vec![
        IN_BOTH,
        Count::share("of_first", "Of the first"),
        Count::share("of_second", "Of the second"),
    ];
    let rows = asked.iter().filter_map(row).take(FIRST).collect();
    one.blocks.push(block(
        "pairs",
        "Pairs",
        "",
        Form::Counts("Relays", Counts::first(columns, rows, whole(asked.len()))),
    ));
    if relay.is_some() {
        return;
    }
    let known = largest(all);
    let known: Vec<(&OfRelay, &String)> = known
        .iter()
        .filter_map(|one| Some((one, *urls.get(&one.relay)?)))
        .take(FIRST)
        .collect();
    let of: HashMap<(u32, u32), u64> = pairs
        .iter()
        .flat_map(|pair| {
            [
                ((pair.one, pair.other), pair.events),
                ((pair.other, pair.one), pair.events),
            ]
        })
        .collect();
    let row = |(one, url): &(&OfRelay, &String)| {
        let share = |(other, _): &(&OfRelay, &String)| {
            let both = of.get(&(one.relay, other.relay)).copied().unwrap_or(0);
            (one.relay != other.relay).then(|| num::float(both) / num::float(one.events))
        };
        (
            Thing::Relay((*url).clone()),
            known.iter().map(share).collect(),
        )
    };
    let rows: Vec<_> = known.iter().map(row).collect();
    if rows.len() > 1 {
        one.blocks.push(block(
            "largest",
            "The largest relays",
            "Stronger is more.",
            Form::Matrix(Matrix { rows }),
        ));
    }
}

impl Night {
    /// The pairs of relays that each have nearly all events of the other one.
    async fn same(&self, db: Reader<'_>) -> Result<u64, ReadError> {
        let (pairs, all) = (self.pairs(db).await?, self.relays(db).await?);
        Ok(whole(
            pairs.iter().filter(|pair| is_same(pair, all)).count(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relays(all: &[(u32, u64)]) -> HashMap<u32, OfRelay> {
        let of = |(relay, events): &(u32, u64)| {
            let of = OfRelay {
                relay: *relay,
                events: *events,
                on_no_other: 0,
            };
            (*relay, of)
        };
        all.iter().map(of).collect()
    }

    #[test]
    fn two_relays_are_the_same_only_when_each_has_the_other() {
        let all = relays(&[(1, 1_000), (2, 1_100), (3, 9_000)]);
        for (one, other, events, is) in [
            (1, 2, 990, true),
            (1, 2, 980, false),
            // a small one that is whole in a large one
            (1, 3, 1_000, false),
            // one that has no event
            (1, 7, 1_000, false),
        ] {
            let pair = Pair { one, other, events };
            assert_eq!(is_same(&pair, &all), is, "{pair:?}");
        }
    }

    #[test]
    fn a_relay_that_is_asked_for_stands_first() {
        let all = relays(&[(1, 1_000), (2, 2_000), (3, 4_000)]);
        let urls: Vec<(u32, String)> = (1..4)
            .map(|id| (id, format!("wss://r{id}.example")))
            .collect();
        let pair = |one, other, events| Pair { one, other, events };
        let pairs = [pair(2, 3, 1_500), pair(1, 2, 500)];
        let mut made = One {
            as_of: 0,
            counted_to: None,
            asked: Asked::default(),
            statistic: "events-in-common",
            names: Names::new(),
            no_whole_month: None,
            facts: Vec::new(),
            over_time: None,
            blocks: Vec::new(),
        };
        let relay = numbered("R2.example", &urls).unwrap();
        in_common(&mut made, &pairs, &all, &urls, Some(relay));
        let json = serde_json::to_value(&made.blocks[0].form).unwrap();
        assert_eq!(json["total"], 2);
        assert_eq!(
            json["rows"][1],
            serde_json::json!({"relays": ["wss://r2.example", "wss://r1.example"], "in_both": 500, "of_first": 0.25, "of_second": 0.5})
        );
        assert!(numbered("r9.example", &urls).is_err());
    }
}
