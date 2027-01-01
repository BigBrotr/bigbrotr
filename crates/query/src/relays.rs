//! All relays, each on one line: the registry, what the newest checks say, and the days on which each answered. They are some
//! thousands, so all are read, and the filters and the order are here.

use std::cmp::Ordering;
use std::collections::HashMap;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{ProblemField, RelayState as Life, Sought};
use bigbrotr_core::num;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relays::{Relays, Row, Terms};
use bigbrotr_pages::shape::{Count, Counts, Thing, Value};
use bigbrotr_pages::things::{RelayState, Standing};
use bigbrotr_store::lookup::{self, Registered};

use crate::changes::online;
use crate::counted::Delays;
use crate::error::invalid;
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::{found_in, seconds, standing, words};
use crate::relay::{DAYS, answered, day_of, last_days, stated};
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
    company: String,
    network: &'static str,
    known_since: u64,
    found_in: &'static str,
}

impl Query {
    /// The relays that `asked` chooses, in its order, by the names of `bigbrotr_pages::relays`. A choice that needs a count that
    /// this record does not have yet is refused: a list that does not look at it would be wrong.
    pub async fn all_relays(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Relays, ReadError> {
        let get = |name: &str| {
            let value = asked.0.iter().find(|(asked, _)| *asked == name);
            value.map(|(_, value)| value.as_str())
        };
        let pages = Pages::of(get("after"), limit, &["relays"])?;
        let filters = filters(&asked)?;
        let order = order(get("order").unwrap_or_default())?;
        let db = Reader::new(self, Sought::Relay, budget);
        let read = Box::pin(self.relays_in(db));
        let (now, mut all) = RowCount::measured(budget.max_rows_to_read, read).await.0?;
        let (known, online) = (
            whole(all.len()),
            online(all.iter().map(|one| (one.row.now.state, 1))),
        );
        let new = new(&all, now);
        let tries = db.part(|db| db.registry(lookup::last_tries(&self.store)));
        let not_checked = tries.await.map(|tries| not_checked(&tries));
        all.retain(|one| filters.iter().all(|filter| filter(one, now)));
        all.sort_by(|a, b| order(a, b).then_with(|| usual(a, b)));
        Ok(Relays {
            as_of: now,
            asked,
            known,
            online,
            relays: pages.cut("relays", all.into_iter().map(|one| one.row).collect()),
            new: Some(new),
            not_checked,
        })
    }

    async fn relays_in(&self, db: Reader<'_>) -> Result<(u64, Vec<One>), ReadError> {
        let now_ms = clock::now_ms();
        let today = day_of(now_ms);
        let first = today.saturating_sub(DAYS - 1);
        let all = self.registry(db, now_ms).await?;
        // without the last checks every filter and every number here would be false, so there is no answer
        let latest = db.latest(None, today).await?;
        let days = db.part(|db| db.days(None, first, today)).await;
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
        let one = |relay: &Registered| {
            let was_first = firsts.as_ref().and_then(|all| all.get(&relay.id));
            let latest = latest.get(&relay.id);
            let counted = counted.and_then(|all| all.get(&relay.id));
            let document = latest.and_then(|last| stated::object(&last.document));
            let stated = document.as_ref().map(stated::stated);
            let nips = stated.as_ref().map(|stated| stated.nips.clone());
            let country = latest.map(|last| last.country.clone());
            One {
                row: Row {
                    relay: self.shown(&relay.url),
                    now: standing(relay, latest),
                    days: last_days(days.get(&relay.id), first),
                    stated: stated.map(|stated| Terms {
                        writes: stated.writes,
                        max_message_length: stated.max_message_length,
                        max_limit: stated.max_limit,
                        software: stated.software,
                    }),
                    country: country.filter(|country| !country.is_empty()),
                    events: counted.map(|of| of.events),
                    on_no_other_relay: counted
                        .map(|of| num::float(of.on_no_other) / num::float(of.events)),
                    delay_s: was_first.and_then(Delays::half_s),
                    // not counted yet
                    not_valid: None,
                },
                nips: nips.unwrap_or_default(),
                company: latest.map_or(String::new(), |last| last.company.clone()),
                network: relay.network.as_str(),
                known_since: seconds(relay.discovered_ms),
                found_in: found_in(&relay.discovered_source),
            }
        };
        let relays = all.iter().filter(|relay| relay.state != Life::Alias);
        Ok((seconds(now_ms), relays.map(one).collect()))
    }
}

type Filter = Box<dyn Fn(&One, u64) -> bool + Send + Sync>;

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

fn refused(name: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(name, reason.to_owned())])
}

fn filter(name: &str, value: &str) -> Result<Filter, &'static str> {
    let words = value.trim().to_lowercase();
    Ok(match name {
        "name" => {
            let words = words.trim_start_matches("wss://").to_owned();
            Box::new(move |one, _| one.row.relay.to_lowercase().contains(&words))
        }
        "now" => {
            let state = match value {
                "online" => RelayState::Online,
                "auth_required" => RelayState::AuthRequired,
                "refuses" => RelayState::Refuses,
                "no_answer" => RelayState::NoAnswer,
                "not_checked" => RelayState::NotChecked,
                _ => return Err("online, auth_required, refuses, no_answer or not_checked"),
            };
            Box::new(move |one, _| one.row.now.state == state)
        }
        "no_answer_for" => {
            let days = match value {
                "7d" => 0..7,
                "30d" => 7..30,
                "1y" => 30..365,
                "more" => 365..u64::MAX,
                "never" => return Ok(Box::new(|one, _| is_silent(&one.row.now, None))),
                _ => return Err("7d, 30d, 1y, more or never"),
            };
            Box::new(move |one, now| {
                let since = one.row.now.since;
                let of =
                    since.is_some_and(|since| days.contains(&(now.saturating_sub(since) / DAY)));
                of && is_silent(&one.row.now, since)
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
                // one whose document was never read is neither
                let stated = one.row.stated.as_ref();
                stated.is_some_and(|all| all.writes.as_deref().unwrap_or("not stated") == writes)
            })
        }
        "max_message_length" => {
            let least: u64 = value.parse().map_err(|_| "a number of bytes")?;
            Box::new(move |one, _| {
                let stated = one.row.stated.as_ref();
                let most = stated.and_then(|all| all.max_message_length);
                most.is_some_and(|most| most >= least)
            })
        }
        "nip" => {
            let nip: u16 = value.parse().map_err(|_| "the number of a NIP")?;
            Box::new(move |one, _| one.nips.contains(&nip))
        }
        "country" => Box::new(move |one, _| is(one.row.country.as_deref(), &words)),
        "company" => Box::new(move |one, _| is(Some(&one.company), &words)),
        "software" => Box::new(move |one, _| {
            let stated = one.row.stated.as_ref();
            let software = stated.and_then(|all| all.software.as_deref());
            let software = software.unwrap_or_default().to_lowercase();
            // with its version or without
            software == words || software.split(' ').next() == Some(&words)
        }),
        "network" => match value {
            "clearnet" | "tor" | "i2p" | "loki" => Box::new(move |one, _| one.network == words),
            _ => return Err("clearnet, tor, i2p or loki"),
        },
        "kind" | "read_back" | "in_relay_lists" | "not_valid" => {
            return Err("not counted yet on this installation");
        }
        _ => return Err("no filter of the relays"),
    })
}

fn is(value: Option<&str>, words: &str) -> bool {
    value.is_some_and(|value| value.to_lowercase() == words)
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
        // the shortest one first
        "delay" => |a, b| more(a.row.delay_s.map(|s| -s), b.row.delay_s.map(|s| -s)),
        "not_valid" => {
            return Err(refused("order", "not counted yet on this installation"));
        }
        _ => {
            return Err(refused(
                "order",
                "events, name, online, on_no_other_relay, delay or new",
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

/// The addresses that are no relay yet, by what the last try gave.
fn not_checked(tries: &[(Option<String>, u64)]) -> Counts {
    let mut by_words: HashMap<&'static str, u64> = HashMap::new();
    for (reason, n) in tries {
        let words = reason
            .as_deref()
            .map_or("the first try is to come", |reason| words(reason, 0));
        *by_words.entry(words).or_default() += n;
    }
    let mut rows: Vec<(&'static str, u64)> = by_words.into_iter().collect();
    rows.sort_by_key(|(words, n)| (std::cmp::Reverse(*n), *words));
    let all = rows.iter().map(|(_, n)| n).sum();
    let rows = rows.into_iter().map(|(words, n)| (Thing::Word(words), n));
    Counts::parts(Count::new("addresses", "Addresses"), rows.collect(), all)
}

#[cfg(test)]
mod tests;
