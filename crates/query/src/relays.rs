//! All relays, each on one line: the registry, what the newest checks say, and the days on which each answered. They are some
//! thousands, so all are read, and the filters and the order are here.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use bigbrotr_core::clock;
use bigbrotr_core::doc::{RelayState as Life, Sought};
use bigbrotr_core::num;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relays::{NOT_COMPARED, Relays, Row, Terms};
use bigbrotr_pages::shape::{Count, Counts, Thing, Value};
use bigbrotr_pages::things::{RelayState, Standing};
use bigbrotr_store::lookup::{self, Registered};

use crate::changes::online;
use crate::counted::Delays;
use crate::error::refused;
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::{found_in, seconds, standing, words};
use crate::relay::{DAYS, answered, day_of, facts, last_days};
use crate::{Budget, Query, ReadError, RowCount};

const DAY: u64 = 86_400;
/// So many new relays stand beside the list.
const NEW: usize = 5;
/// For so many days a relay is new.
const NEW_DAYS: u64 = 7;

/// A relay, and what the filters look at beside its row.
struct One {
    row: Row,
    nips: Vec<u16>,
    company: Option<String>,
    network: &'static str,
    known_since: u64,
    found_in: &'static str,
    /// An event of the kind that was asked for was found there. That a relay has none is proved by no count.
    has_kind: bool,
}

impl Query {
    /// The relays that `asked` chooses, in its order, by the names of `bigbrotr_pages::relays`.
    pub async fn all_relays(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Relays, ReadError> {
        let pages = Pages::of(asked.get("after"), limit, &["relays"])?;
        let filters = filters(&asked)?;
        let kind = asked.get("kind").and_then(|kind| kind.parse().ok());
        let order = order(asked.get("order").unwrap_or_default())?;
        let db = Reader::new(self, Sought::Relay, budget);
        let read = Box::pin(self.relays_in(kind, db));
        let (now, mut all) = RowCount::measured(budget.max_rows_to_read, read).await.0?;
        let (known, online) = (
            whole(all.len()),
            online(all.iter().map(|one| (one.row.now.state, 1))),
        );
        let new = new(&all, now);
        let tries = Box::pin(db.part(|db| db.registry(lookup::last_tries(&self.store)))).await;
        let only_listed = matches!(self.collect.relays, lookup::Relays::List(_));
        let beside = db.part(|db| db.registry(lookup::not_compared(&self.store, &self.collect)));
        let beside = Box::pin(beside).await;
        let not_checked =
            (tries.zip(beside)).map(|(tries, beside)| not_checked(&tries, beside, only_listed));
        let mut not_known = 0;
        all.retain(|one| {
            let fits = fits(&filters, one, now);
            not_known += u64::from(fits.is_none());
            fits == Some(true)
        });
        all.sort_by(|a, b| order(a, b).then_with(|| usual(a, b)));
        Ok(Relays {
            as_of: now,
            asked,
            known,
            online,
            relays: pages.cut("relays", all.into_iter().map(|one| one.row).collect()),
            not_known,
            new: Some(new),
            not_checked,
            only_listed,
        })
    }

    async fn relays_in(
        &self,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<(u64, Vec<One>), ReadError> {
        let now_ms = clock::now_ms();
        let today = day_of(now_ms);
        let first = today.saturating_sub(DAYS - 1);
        let all = self.registry(db, now_ms).await?;
        // without these the filters by software, country and company would be false, so there is no answer
        let facts = db.registry(lookup::facts(&self.store, None)).await?;
        let days = db.part(|db| db.days(None, first)).await;
        // an empty list of days is "no data"
        let days = days.unwrap_or_default();
        let night = db.part(Reader::night).await.flatten();
        let counted = match &night {
            Some(night) => db.part(|db| night.relays(db)).await,
            None => None,
        };
        let firsts = match &night {
            Some(night) => db.part(|db| night.first_relays(None, db)).await,
            None => None,
        };
        let lists = match &night {
            Some(night) => db.part(|db| night.named_by(db)).await.flatten(),
            None => None,
        };
        let of_kind = match (&night, kind) {
            (Some(night), Some(kind)) => db.part(|db| night.of_kind(kind, db)).await,
            _ => None,
        };
        let have_kind = of_kind.into_iter().flatten().filter(|(.., held)| *held > 0);
        let have_kind: HashSet<u32> = have_kind.map(|(relay, ..)| relay).collect();
        let one = |relay: &Registered| {
            let was_first = firsts.as_ref().and_then(|all| all.get(&relay.id));
            let facts = facts.get(&relay.id);
            let counted = counted.and_then(|all| all.get(&relay.id));
            let stated = facts::document(facts, |text| self.shown(text));
            let host = facts::host(facts);
            let now = standing(relay, now_ms);
            let no_document = facts::no_document(facts, now.state);
            let nips = stated.as_ref().map(|stated| stated.nips.clone());
            One {
                row: Row {
                    relay: self.shown(&relay.url),
                    now,
                    days: last_days(days.get(&relay.id), first),
                    stated: stated.map(|stated| Terms {
                        writes: stated.writes,
                        max_message_length: stated.max_message_length,
                        max_limit: stated.max_limit,
                        software: stated.software,
                    }),
                    no_document,
                    country: host.as_ref().and_then(|host| host.country.clone()),
                    in_relay_lists: (lists.as_ref())
                        .map(|all| all.get(&relay.id).copied().unwrap_or(0)),
                    events: counted.map(|of| of.events),
                    on_no_other_relay: counted
                        .map(|of| num::float(of.on_no_other) / num::float(of.events)),
                    delay_s: was_first.and_then(Delays::half_s),
                },
                nips: nips.unwrap_or_default(),
                company: host.and_then(|host| host.company),
                network: relay.network.as_str(),
                known_since: seconds(relay.discovered_ms),
                found_in: found_in(&relay.discovered_source),
                has_kind: have_kind.contains(&relay.id),
            }
        };
        let relays = all.iter().filter(|relay| relay.state != Life::Alias);
        Ok((seconds(now_ms), relays.map(one).collect()))
    }
}

/// Whether a relay is as it was asked; `None`: what the filter looks at is not known of it.
type Filter = Box<dyn Fn(&One, u64) -> Option<bool> + Send + Sync>;

/// One `false` is enough to leave a relay out, whatever is not known of it.
fn fits(filters: &[Filter], one: &One, now: u64) -> Option<bool> {
    let all: Vec<Option<bool>> = filters.iter().map(|filter| filter(one, now)).collect();
    if all.contains(&Some(false)) {
        return Some(false);
    }
    (!all.contains(&None)).then_some(true)
}

/// One condition for each choice that is not the usual one.
fn filters(asked: &Asked) -> Result<Vec<Filter>, ReadError> {
    let mut all = Vec::new();
    for (name, value) in &asked.0 {
        if value.is_empty() || matches!(*name, "after" | "order" | "limit") {
            continue;
        }
        all.push(filter(name, value).map_err(|reason| refused(name, reason))?);
    }
    Ok(all)
}

fn filter(name: &str, value: &str) -> Result<Filter, &'static str> {
    let words = value.trim().to_lowercase();
    Ok(match name {
        "name" => {
            let words = words.trim_start_matches("wss://").to_owned();
            Box::new(move |one, _| Some(one.row.relay.to_lowercase().contains(&words)))
        }
        "now" => {
            let words = "online, auth_required, refuses, error, no_answer or not_checked";
            let state = RelayState::of_word(value).ok_or(words)?;
            Box::new(move |one, _| Some(one.row.now.state == state))
        }
        "no_answer_for" => {
            let days = match value {
                "7d" => 0..7,
                "30d" => 7..30,
                "1y" => 30..365,
                "more" => 365..u64::MAX,
                "never" => return Ok(Box::new(|one, _| Some(is_silent(&one.row.now, None)))),
                _ => return Err("7d, 30d, 1y, more or never"),
            };
            Box::new(move |one, now| {
                let since = one.row.now.since;
                let of =
                    since.is_some_and(|since| days.contains(&(now.saturating_sub(since) / DAY)));
                Some(of && is_silent(&one.row.now, since))
            })
        }
        "writes" => {
            let known = [
                "open",
                "payment_required",
                "auth_required",
                "restricted",
                "not_stated",
            ];
            if !known.contains(&value) {
                return Err("open, payment_required, auth_required, restricted or not_stated");
            }
            let writes = value.replace('_', " ");
            Box::new(move |one, _| {
                let stated = one.row.stated.as_ref()?;
                Some(stated.writes.as_deref().unwrap_or("not stated") == writes)
            })
        }
        "max_message_length" => {
            let least: u64 = value.parse().map_err(|_| "a number of bytes")?;
            Box::new(move |one, _| {
                let most = one.row.stated.as_ref()?.max_message_length;
                Some(most.is_some_and(|most| most >= least))
            })
        }
        "in_relay_lists" => {
            let least: u64 = value.parse().map_err(|_| "a number of pubkeys")?;
            Box::new(move |one, _| Some(one.row.in_relay_lists? >= least))
        }
        "kind" => {
            let _: u16 = value
                .parse()
                .map_err(|_| "the number of a kind, 0 to 65535")?;
            Box::new(|one, _| one.has_kind.then_some(true))
        }
        "nip" => {
            let nip: u16 = value.parse().map_err(|_| "the number of a NIP")?;
            Box::new(move |one, _| one.row.stated.as_ref().map(|_| one.nips.contains(&nip)))
        }
        "country" => Box::new(move |one, _| is(one.row.country.as_ref(), &words)),
        "company" => Box::new(move |one, _| is(one.company.as_ref(), &words)),
        "software" => Box::new(move |one, _| {
            let software = one.row.stated.as_ref()?.software.as_deref();
            let software = software.unwrap_or_default().to_lowercase();
            // with its version or without
            Some(software == words || software.split(' ').next() == Some(&words))
        }),
        "network" => match value {
            "clearnet" | "tor" | "i2p" | "loki" => {
                Box::new(move |one, _| Some(one.network == words))
            }
            _ => return Err("clearnet, tor, i2p or loki"),
        },
        _ => return Err("no filter of the relays"),
    })
}

fn is(value: Option<&String>, words: &str) -> Option<bool> {
    value.map(|value| value.to_lowercase() == words)
}

fn is_silent(now: &Standing, since: Option<u64>) -> bool {
    now.state == RelayState::NoAnswer && now.since == since
}

type Order = fn(&One, &One) -> Ordering;

fn order(name: &str) -> Result<Order, ReadError> {
    Ok(match name {
        "" | "events" => |a, b| b.row.events.cmp(&a.row.events),
        "name" => |a, b| a.row.relay.cmp(&b.row.relay),
        "online" => |a, b| more(answered(&a.row.days), answered(&b.row.days)),
        "new" => |a, b| b.known_since.cmp(&a.known_since),
        "on_no_other_relay" => |a, b| more(a.row.on_no_other_relay, b.row.on_no_other_relay),
        "in_relay_lists" => |a, b| b.row.in_relay_lists.cmp(&a.row.in_relay_lists),
        // the shortest one first
        "delay" => |a, b| more(a.row.delay_s.map(|s| -s), b.row.delay_s.map(|s| -s)),
        _ => {
            return Err(refused(
                "order",
                "events, name, online, on_no_other_relay, delay, in_relay_lists or new",
            ));
        }
    })
}

/// The larger one first, and one without a number last.
fn more(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// Those that answer first, each group by name.
fn usual(a: &One, b: &One) -> Ordering {
    let of = |one: &One| (one.row.now.state, one.row.relay.clone());
    of(a).cmp(&of(b))
}

fn new(all: &[One], now: u64) -> Counts {
    let is_new = |one: &&One| now.saturating_sub(one.known_since) < NEW_DAYS * DAY;
    let mut new: Vec<&One> = all.iter().filter(is_new).collect();
    new.sort_by_key(|one| std::cmp::Reverse(one.known_since));
    let row = |one: &&One| {
        let thing = Thing::Relay(one.row.relay.clone());
        let found_in = Value::Thing(Thing::Word(one.found_in));
        (thing, vec![Value::At(one.known_since), found_in])
    };
    let columns = vec![
        Count::new("known_since", "Known since"),
        Count::new("found_in", "Named in"),
    ];
    Counts::first(
        columns,
        new.iter().take(NEW).map(row).collect(),
        whole(new.len()),
    )
}

/// The addresses that are no relay yet, by what the last try gave. With a list by hand (`only_listed`) no first try comes.
/// `beside`: those that wait for their first comparison.
fn not_checked(tries: &[(Option<String>, u64)], beside: u64, only_listed: bool) -> Counts {
    let never = match only_listed {
        true => "it was never tried",
        false => "the first try is to come",
    };
    let mut by_words: HashMap<&'static str, u64> = HashMap::new();
    for (reason, n) in tries {
        let words = reason.as_deref().map_or(never, |reason| words(reason, 0));
        *by_words.entry(words).or_default() += n;
    }
    if beside > 0 {
        by_words.insert(NOT_COMPARED, beside);
    }
    let mut rows: Vec<(&'static str, u64)> = by_words.into_iter().collect();
    rows.sort_by_key(|(words, n)| (std::cmp::Reverse(*n), *words));
    let all = rows.iter().map(|(_, n)| n).sum();
    let rows = rows.into_iter().map(|(words, n)| (Thing::Word(words), n));
    Counts::parts(Count::new("addresses", "Addresses"), rows.collect(), all)
}

#[cfg(test)]
mod tests;
