//! One relay: the answer of `bigbrotr-pages` from the registry and the rows of `relay/rows.rs`. The registry is read first; each
//! other part is an extra, and one that is not read is `None`. What is counted by night is `None` until that night has run.

mod counts;
pub(crate) mod facts;
mod reach;
pub(crate) mod rows;
pub(crate) mod standing;
pub(crate) mod stated;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use bigbrotr_core::doc::{RelayState as Life, Sought};
use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_core::time::{Axis, End, parse};
use bigbrotr_core::url::{RelayUrl, without_secret_paths};
use bigbrotr_core::{PubKey, clock};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relay::{
    Check, Found, HowWeRead, NoDocument, OtherAddress, ReadBack, Relay, Stated, Steps, TYPES,
};
use bigbrotr_pages::shape::{Counts, EVENTS, Thing};
use bigbrotr_pages::things::{Names, RelayState, Standing};
use bigbrotr_store::lookup::{self, Candidate, Facts, LiveReading, Log, Registered};
use bigbrotr_store::pg::rows::relay_status::Socket;

use self::rows::{Checked, LastCheck, Readings};
use self::standing::{found_in, of_detail, seconds, standing, words};
use self::stated::Kept;
use crate::doors::of_relay;
use crate::error::refused;
use crate::reader::{Pages, Reader, whole};
use crate::{Budget, Query, ReadError, RowCount};

/// The days of which the answer says whether a relay answered.
pub(crate) const DAYS: u16 = 90;
/// The addresses that are nearly the same, and by how many letters they differ at most.
const NEAR: usize = 5;
const LETTERS: usize = 2;
/// A relay that sends its new events is checked so often, and another one so (docs/spec/census.md, "Cadence").
pub const CHECK_LIVE_MS: u64 = 7_200_000;
const CHECK_MS: u64 = 1_800_000;
/// A shorter address is near to many.
const LONG_ENOUGH: usize = 10;

/// What a reader asks of a relay beside its address.
#[derive(Clone, Debug)]
pub struct RelayAsked {
    /// What it chose of the checks, by the names of `bigbrotr_pages::relay`, and as `after` the `next` of a list: its name and
    /// the number of the rows before, `checks-50`.
    pub chosen: Asked,
    /// The rows of each list.
    pub limit: u16,
}

impl Default for RelayAsked {
    fn default() -> RelayAsked {
        RelayAsked {
            chosen: Asked::default(),
            limit: 50,
        }
    }
}

/// The checks that a reader came for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OfChecks {
    /// One of `TYPES`.
    pub opened_for: Option<&'static str>,
    /// In milliseconds, both included.
    pub since: Option<u64>,
    pub until: Option<u64>,
}

impl OfChecks {
    fn of(asked: &Asked, now_ms: i64) -> Result<OfChecks, ReadError> {
        let opened_for = |name: &str| {
            let found = TYPES.into_iter().find(|one| *one == name);
            found.ok_or_else(|| refused("type", &format!("not one of {}", TYPES.join(", "))))
        };
        let time = |name: &str, end| {
            let time = asked.get(name).map(|text| parse(text, Axis::Clock, end));
            let time = time.transpose().map_err(|reason| refused(name, &reason))?;
            Ok::<_, ReadError>(time.map(|time| time.resolve(Axis::Clock, now_ms)))
        };
        let asked = OfChecks {
            opened_for: asked.get("type").map(opened_for).transpose()?,
            since: time("since", End::First)?,
            until: time("until", End::Last)?,
        };
        match asked.since.zip(asked.until) {
            Some((since, until)) if since > until => Err(refused("since", "it is after until")),
            _ => Ok(asked),
        }
    }
}

/// One address as the registry has it, for a person who is about to change it.
#[derive(Clone, Debug)]
pub struct Address {
    pub relay_id: u32,
    pub state: Life,
    /// The relay that it is another address of.
    pub alias_of: Option<String>,
    pub now: Standing,
    /// Collect has a connection to it.
    pub is_connected: bool,
}

impl Query {
    /// The address `url` itself, also when it is another address of a relay; `None` for one that is no relay here.
    pub async fn address(
        &self,
        url: &RelayUrl,
        budget: Budget,
    ) -> Result<Option<Address>, ReadError> {
        let now_ms = clock::now_ms();
        let one = lookup::registered_one(&self.store, url.as_str(), &self.collect, now_ms);
        let db = Reader::new(self, Sought::Relay, budget);
        let one = db.registry(one).await?;
        Ok(one.map(|relay| Address {
            relay_id: relay.id,
            state: relay.state,
            now: standing(&relay, now_ms),
            is_connected: relay.socket == Some(Socket::Connected),
            alias_of: relay.alias_of,
        }))
    }

    /// The relay that `url` belongs to, any address of it, as `asked`. An address that waits for its first answer is
    /// one that never answered; `404` for one that nobody named here.
    pub async fn one_relay(
        &self,
        url: &RelayUrl,
        asked: &RelayAsked,
        budget: Budget,
    ) -> Result<Relay, ReadError> {
        let pages = Pages::of(
            asked.chosen.get("after"),
            asked.limit,
            &["checks", "versions"],
        )?;
        let of_checks = OfChecks::of(&asked.chosen, clock::now_ms())?;
        let db = Reader::new(self, Sought::Relay, budget);
        let read = Box::pin(self.relay_in(url, asked, (&pages, &of_checks), db));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn relay_in(
        &self,
        url: &RelayUrl,
        asked: &RelayAsked,
        (pages, of_checks): (&Pages, &OfChecks),
        db: Reader<'_>,
    ) -> Result<Relay, ReadError> {
        let now_ms = clock::now_ms();
        let may_see = self.door(db.rest).finds(url);
        may_see.map_err(|e| of_relay(e, url, db.rest.budget, Vec::new()))?;
        let Some(relay) = self.main_of(url.as_str(), now_ms, db).await? else {
            let candidate = lookup::candidate(&self.store, url.as_str());
            let candidate = db.registry(candidate).await?;
            let candidate = candidate.ok_or_else(|| ReadError::NoRelay { url: url.clone() })?;
            let near = self.near(url.as_str(), db).await;
            return Ok(never_answered(&candidate, near, now_ms));
        };
        let relay = &relay;

        let today = day_of(now_ms);
        let id = relay.id;
        let others = db.registry(lookup::addresses(&self.store, id)).await?;
        let urls: Vec<u32> = others.iter().map(|other| other.id).chain([id]).collect();
        let facts = db.part(|db| db.registry(lookup::facts(&self.store, Some(id))));
        let facts = facts.await.map(|mut all| all.remove(&id));
        // not read by us is not "never read from the relay"
        let are_read = facts.is_some();
        let facts = facts.flatten();
        let facts = facts.as_ref();
        let last = db.part(|db| db.last_checks(Some(id), now_ms)).await;
        let last = last.and_then(|mut all| all.remove(&id));
        let first = today.saturating_sub(DAYS - 1);
        let days = db.part(|db| db.days(Some(id), first)).await;
        let days = last_days(days.as_ref().and_then(|all| all.get(&id)), first);
        let checks = db.part(|db| db.checks(id, of_checks, pages.part("checks")));
        let checks = checks.await.map(|rows| {
            let total = rows.first().map_or(0, |row| row.total);
            pages.list("checks", rows.iter().map(check).collect(), total)
        });
        let documents = db.part(|db| db.documents(id)).await;
        let readings = db.part(|db| db.readings(&urls)).await.flatten();
        let read_back = Box::pin(self.read_back(relay, &urls, readings.as_ref(), now_ms, db)).await;
        let is_live = read_back
            .as_ref()
            .is_some_and(|read| read.live_since.is_some());

        let now = standing(relay, now_ms);
        let stated = facts::document(facts, |text| self.shown(text));
        let names = Query::names_beside(stated.as_ref(), db).await;
        let night = db.part(Reader::night).await.flatten();
        let counted = match &night {
            Some(night) => db.part(|db| night.relay(id, db)).await.flatten(),
            None => None,
        };
        let lists = match &night {
            Some(night) => db.part(|db| night.named_by(db)).await.flatten(),
            None => None,
        };
        let asked_to_delete = counted.as_ref().and_then(|of| of.asked);
        let (events, over_time, kinds, copies, gone) = match counted {
            Some(of) => (
                Some(of.events),
                Some(of.over_time),
                Some(of.kinds),
                Some(of.copies),
                of.gone,
            ),
            None => (None, None, None, None, None),
        };
        let now_state = now.state;
        let has_answered = matches!(now_state, RelayState::Online | RelayState::AuthRequired);
        Ok(Relay {
            as_of: seconds(now_ms),
            url: self.shown(&relay.url),
            now,
            checked_at: last.as_ref().map(|last| seconds(last.at_ms)),
            words: last
                .as_ref()
                .filter(|_| !has_answered)
                .and_then(|last| Some(last.why()?.to_owned())),
            excluded_since: (relay.state == Life::Excluded).then(|| seconds(relay.state_at_ms)),
            known_since: seconds(relay.discovered_ms),
            found_in: Some(found_in(&relay.discovered_source)),
            nearly_the_same: match has_answered {
                true => Vec::new(),
                false => self.near(&relay.url, db).await,
            },
            names,
            found: Found {
                deletions_asked: asked_to_delete.map(|of| of.copies),
                deletions_done: asked_to_delete.map(|of| of.copies.saturating_sub(of.held)),
                ..found(relay, last.as_ref(), readings.as_ref(), facts)
            },
            stated,
            no_document: are_read
                .then(|| facts::no_document(facts, now_state))
                .flatten(),
            other_addresses: others
                .iter()
                .map(|other| OtherAddress {
                    url: self.shown(&other.url),
                    since: seconds(other.since_ms),
                })
                .collect(),
            host: facts::host(facts),
            network: relay.network.as_str(),
            answered: answered(&days),
            days,
            opened_in_ms: last.as_ref().and_then(|last| median(&last.opened_ms)),
            asked: asked.chosen.clone(),
            checks,
            read_back,
            versions: documents.map(|rows| {
                let rows = rows
                    .iter()
                    .filter_map(|(at, value)| Some((*at, Kept::of(&self.shown(value))?)));
                pages.cut("versions", stated::changes(&rows.collect::<Vec<_>>()))
            }),
            events,
            over_time,
            kinds,
            copies,
            in_relay_lists: lists.map(|all| all.get(&id).copied().unwrap_or(0)),
            no_longer_found: gone,
            // not counted yet
            pubkeys: None,
            in_common: None,
            how_we_read: how_we_read(relay, readings.as_ref(), is_live, now_ms),
            signed: None,
        })
    }

    /// Every relay and every other address of one.
    pub(crate) async fn registry(
        &self,
        db: Reader<'_>,
        now_ms: i64,
    ) -> Result<Vec<Registered>, ReadError> {
        let all = lookup::registered(&self.store, &self.collect, now_ms, Log::Read);
        db.registry(all).await
    }

    /// Each relay by its number, in order, with its main address as this reader may see it.
    pub(crate) async fn addresses(
        &self,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, String)>, ReadError> {
        let all = self.registry(db, now_ms).await?;
        let all = all.iter().filter(|relay| relay.state != Life::Alias);
        let mut all: Vec<(u32, String)> = all
            .map(|relay| (relay.id, self.shown(&relay.url)))
            .collect();
        all.sort_by_key(|(id, _)| *id);
        Ok(all)
    }

    /// `text` as this reader may see it. Each URL of a relay that an answer states, beside the bytes that an author signed,
    /// comes from here, and so does each text in which one can stand.
    pub(crate) fn shown(&self, text: &str) -> String {
        match self.hides_paths {
            true => without_secret_paths(text, false),
            false => text.to_owned(),
        }
    }

    /// The same of a text that was cut to `most` characters.
    pub(crate) fn shown_cut(&self, text: &str, most: usize) -> String {
        match self.hides_paths {
            true => without_secret_paths(text, text.chars().count() >= most),
            false => text.to_owned(),
        }
    }

    /// The relay that the address `url` belongs to.
    pub(crate) async fn main_of(
        &self,
        url: &str,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Result<Option<Registered>, ReadError> {
        let one = async |url: &str| {
            let one = lookup::registered_one(&self.store, url, &self.collect, now_ms);
            db.registry(one).await
        };
        let mut relay = one(url).await?;
        // an address of an address is rare; a circle would be a fault of the registry
        for _ in 0..4 {
            let Some(main) = relay.as_ref().and_then(|relay| relay.alias_of.clone()) else {
                break;
            };
            relay = one(&main).await?.or(relay);
        }
        Ok(relay)
    }

    /// The relays whose address is that of `url` but for a letter or two behind its first third. The whole registry has no
    /// place here: any stranger can ask for an address that does not answer.
    async fn near(&self, url: &str, db: Reader<'_>) -> Vec<String> {
        let Some((start, [shortest, longest])) = near_to(url) else {
            return Vec::new();
        };
        let read = Box::pin(lookup::starting(&self.store, &start, shortest, longest));
        // a help beside the answer: with none nothing false is said
        let all = db.part(|db| db.registry(read)).await.unwrap_or_default();
        let near = all
            .iter()
            .filter(|other| *other != url && is_near(url, other));
        near.take(NEAR).map(|other| self.shown(other)).collect()
    }

    /// The name of the pubkey that a relay states.
    async fn names_beside(stated: Option<&Stated>, db: Reader<'_>) -> Names {
        let key = stated.and_then(|stated| stated.pubkey.as_deref());
        let bytes = key.and_then(|key| hex::decode(key).ok());
        let bytes: Option<[u8; 32]> = bytes.and_then(|bytes| bytes.try_into().ok());
        let Some(bytes) = bytes else {
            return Names::new();
        };
        let names = db.part(|db| async move { db.names(&[PubKey(bytes)]).await });
        names.await.unwrap_or_default()
    }

    /// `None` for a relay of which nothing was read.
    async fn read_back(
        &self,
        relay: &Registered,
        urls: &[u32],
        readings: Option<&Readings>,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Option<ReadBack> {
        let readings = readings?;
        let id = relay.id;
        let read = db.part(|db| async move {
            let read = self.read_ranges(id, db.rest).await;
            read.map_err(|e| db.refused(e))
        });
        let read = read.await?;
        let cut_short = db.part(|db| db.cut_short(urls)).await?;
        let first_event = db.part(|db| db.first_event(urls)).await?;
        let newest = LiveReading::of(readings.live);
        let heard = lookup::heard(&self.store, relay.socket, newest, now_ms);
        let heard = Box::pin(db.part(|db| db.registry(heard))).await?;
        let month_ago = now_ms - 30 * 86_400_000;
        Some(reach::read_back(
            &read,
            &cut_short,
            first_event,
            heard.map(|live| seconds(live.started_ms)),
            (readings.refused_ms > month_ago).then(|| seconds(readings.refused_ms)),
            seconds(now_ms),
        ))
    }
}

/// How this installation reads `relay` now; its name and its contact are of the file, and serve adds them. `None` for one that it
/// does not read.
fn how_we_read(
    relay: &Registered,
    readings: Option<&Readings>,
    is_live: bool,
    now_ms: i64,
) -> Option<HowWeRead> {
    if relay.state == Life::Excluded {
        return None;
    }
    let waits = relay.refused_until_ms.filter(|until| *until > now_ms);
    Some(HowWeRead {
        user_agent: String::new(),
        contact: None,
        connections_open: u64::from(relay.socket == Some(Socket::Connected)),
        new_connections_an_hour: u64::try_from(3_600_000 / RELAY_CONNS.every_ms).unwrap_or(0),
        live: is_live,
        negentropy: readings.is_some_and(|all| all.compared > 0),
        check_every_ms: if is_live { CHECK_LIVE_MS } else { CHECK_MS },
        waits_until: waits.map(seconds),
        waits_for: waits
            .and(relay.last_error.as_deref())
            .map(|reason| words(reason, 0).to_owned()),
    })
}

/// An address that was named, and that has not answered as a relay yet.
fn never_answered(candidate: &Candidate, near: Vec<String>, now_ms: i64) -> Relay {
    Relay {
        as_of: seconds(now_ms),
        url: candidate.url.clone(),
        now: Standing {
            state: match candidate.last_reason {
                Some(_) => RelayState::NoAnswer,
                None => RelayState::NotChecked,
            },
            since: None,
        },
        checked_at: None,
        words: candidate
            .last_reason
            .as_deref()
            .map(|reason| words(reason, 0).to_owned()),
        excluded_since: None,
        known_since: seconds(candidate.discovered_ms),
        found_in: Some(found_in(&candidate.source)),
        nearly_the_same: near,
        names: Names::new(),
        stated: None,
        no_document: Some(NoDocument::NotReadYet),
        found: Found::default(),
        other_addresses: Vec::new(),
        host: None,
        network: candidate.network.as_str(),
        days: Vec::new(),
        answered: None,
        opened_in_ms: None,
        in_relay_lists: None,
        events: None,
        over_time: None,
        kinds: None,
        copies: None,
        no_longer_found: None,
        pubkeys: None,
        in_common: None,
        asked: Asked::default(),
        checks: None,
        read_back: None,
        versions: None,
        how_we_read: None,
        signed: None,
    }
}

fn check(row: &Checked) -> Check {
    let now = match row.got.as_str() {
        "online" => RelayState::Online,
        "auth_required" => RelayState::AuthRequired,
        "silent" => RelayState::NoAnswer,
        "error" => RelayState::Error,
        // it says no, or not now
        _ => RelayState::Refuses,
    };
    let opened_for = TYPES.into_iter().find(|name| *name == row.purpose);
    let (name, connection, tls, upgrade) = row.steps;
    let steps = [name, connection, tls, upgrade];
    let took: u64 = steps.into_iter().flatten().map(u64::from).sum();
    Check {
        at: seconds(row.at_ms),
        r#type: opened_for.unwrap_or_default(),
        now,
        words: (now != RelayState::Online).then(|| of_detail(&row.word).to_owned()),
        opened_in_ms: upgrade.map(|_| took),
        first_event_in_ms: (row.answer_ms.map(u64::from)).filter(|_| now == RelayState::Online),
        // a step that did not take place took no time; without a connection there were none
        steps: connection.map(|connection| Steps {
            name_ms: name.unwrap_or(0).into(),
            connection_ms: connection.into(),
            tls_ms: tls.unwrap_or(0).into(),
            upgrade_ms: upgrade.unwrap_or(0).into(),
        }),
    }
}

fn found(
    relay: &Registered,
    last: Option<&LastCheck>,
    readings: Option<&Readings>,
    facts: Option<&Facts>,
) -> Found {
    let compared = readings.filter(|all| all.compared > 0);
    Found {
        auth_asked: last.map(|last| last.auth_asked || relay.auth_required),
        not_valid: readings.map(|all| not_valid(&all.not_valid)),
        ids_listed: compared.map(|all| all.ids_listed),
        ids_not_given: compared.map(|all| all.ids_not_given),
        negentropy: readings.map(|all| all.compared),
        certificate: facts::certificate(facts),
        ..Found::default()
    }
}

/// The events that are not kept because something is wrong with them: one that is too large for this installation, or that
/// it does not want, is not among them.
pub(crate) fn not_valid(rejected: &[(String, u64)]) -> Counts {
    let words = |reason: &str| {
        Some(match reason {
            "bad_sig" => "wrong signature",
            "bad_id" => "wrong id",
            "bad_json" => "not valid JSON",
            "duplicate_key" => "a field twice",
            "missing_field" => "a field is missing",
            "bad_field" => "a field of another form",
            _ => return None,
        })
    };
    let rows = rejected.iter().filter(|(_, n)| *n > 0);
    let rows = rows.filter_map(|(reason, n)| Some((Thing::Word(words(reason)?), *n)));
    let mut rows: Vec<(Thing, u64)> = rows.collect();
    rows.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let all = rows.iter().map(|(_, n)| n).sum();
    Counts::parts(EVENTS, rows, all)
}

/// The UTC day of a time, counted from 1970.
pub(crate) fn day_of(ms: i64) -> u16 {
    u16::try_from(ms / 86_400_000).unwrap_or(u16::MAX)
}

/// The days from `first` on, each with whether the relay answered; none at all for a relay with no check in them.
pub(crate) fn last_days(days: Option<&Vec<(u16, bool)>>, first: u16) -> Vec<Option<bool>> {
    let Some(days) = days else {
        return Vec::new();
    };
    let days: HashMap<u16, bool> = days.iter().copied().collect();
    (0..DAYS)
        .map(|n| days.get(&first.saturating_add(n)).copied())
        .collect()
}

/// The share of the days with a check on which the relay answered.
pub(crate) fn answered(days: &[Option<bool>]) -> Option<f64> {
    let checked = days.iter().flatten().count();
    let answered = days.iter().flatten().filter(|day| **day).count();
    let share =
        || bigbrotr_core::num::float(whole(answered)) / bigbrotr_core::num::float(whole(checked));
    (checked > 0).then(share)
}

fn median(all: &[u32]) -> Option<u64> {
    let mut all = all.to_vec();
    all.sort_unstable();
    all.get(all.len().checked_sub(1)? / 2)
        .copied()
        .map(u64::from)
}

/// What the URLs near `url` start with, and how many letters they have. `None`: it is too short to compare.
fn near_to(url: &str) -> Option<(String, [i32; 2])> {
    let all = url.chars().count();
    let name = url.split_once("://").map_or(url, |(_, name)| name);
    let letters = name.chars().count();
    let scheme = all - letters;
    let lengths = [all.saturating_sub(LETTERS), all + LETTERS];
    (letters >= LONG_ENOUGH).then_some(())?;
    Some((
        url.chars().take(scheme + letters / 3).collect(),
        [
            i32::try_from(lengths[0]).ok()?,
            i32::try_from(lengths[1]).ok()?,
        ],
    ))
}

/// Whether at most `LETTERS` letters have to change, to go or to come between two addresses.
fn is_near(a: &str, b: &str) -> bool {
    let name = |url: &str| {
        let name = url.split_once("://").map_or(url, |(_, name)| name);
        name.chars().collect::<Vec<char>>()
    };
    let (a, b) = (name(a), name(b));
    if a.len().min(b.len()) < LONG_ENOUGH || a.len().abs_diff(b.len()) > LETTERS {
        return false;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for ((y, above), before) in b.iter().zip(row.iter().skip(1)).zip(&row) {
            let left = next.last().copied().unwrap_or(0);
            let changed = before + usize::from(x != y);
            next.push(changed.min(above + 1).min(left + 1));
        }
        row = next;
    }
    row.last().is_some_and(|letters| *letters <= LETTERS)
}
