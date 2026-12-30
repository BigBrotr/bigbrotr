//! Discovery (docs/spec/census.md#sources): the relay URLs that the stored events, the directories of the file and the
//! census's own subscription name become candidates, through the URL rules, the cap of an event and the cap of a host.
//! The validation takes them from there.
//!
//! A pass (`pass`) reads what arrived for each source since the position that its last pass left, and the links of the
//! insert days that closed since. So it reads an event once. The census makes one an hour (`Discoverer::run`), `bigbrotr relay discover` one when it is called; the job lock of `Store::discovery` lets one
//! write at a time, and a pass with no `Queue` writes nothing and tells what it would.
//!
//! The run reads two more sources, which `relay discover` does not: each directory once a day, one `GET` through the
//! dial guard; and, when the file stores no event with relay URLs, a live subscription on `SUBSCRIPTIONS` relays, whose
//! events are read for their URLs and dropped.
//!
//! Hostile input: every URL text passes `canonical` before anything else, no text of an event or a directory enters a
//! log line, and each step has a bound: the URLs of an event, of a read and of a directory, the candidates of a host in
//! a day, the size and the time of an answer, the events of a relay in a second.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::url::{MAX_CHARS, Network, RelayUrl, UrlError, canonical};
use bigbrotr_core::{Event, EventId, Kind as EventKind, RelayId, parse, verify};
use bigbrotr_net::addr::Kind;
use bigbrotr_net::dial::{self, DialError, Resolve, Socket};
use bigbrotr_net::fetch::{Fetch, HttpUrl, Step};
use bigbrotr_net::msg::{ClientMsg, Filter, RelayMsg};
use bigbrotr_net::refused::{self, Answer};
use bigbrotr_store::census_reads::CensusRelay;
use bigbrotr_store::discover::{
    Arrived, Cut, EVENT_URLS, Events, Mention, Mentions, Place, Position, Queue, READ_BYTES,
    READ_EVENTS, READ_URLS, TooMany, UpTo, candidate,
};
use bigbrotr_store::ops::doctor::{Day, last_closed};
use bigbrotr_store::{Store, calendar, chain};
use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::checks::{Net, SEND_WAIT, system_time};
use crate::metrics::CensusMetrics;
use crate::monitor::{MESSAGE_MAX, SUB};
use crate::part::{Share, Use};
use crate::validate::{self, Budget};

/// At most this many new candidates per host name and UTC day (start value, docs/spec/census.md#sources).
pub const HOST_URLS: u32 = 50;
/// From the end of a pass of the census to the next one (docs/spec/census.md#sources).
pub const EVERY_MS: i64 = 3_600_000;
/// The same after the first pass of a run: at the first start of an installation the events come after it.
pub const FIRST_MS: i64 = 600_000;
/// The URL texts of one transaction.
const PART: usize = 1_000;
/// A set of marks holds so many at most (start value, docs/spec/census.md#discovery-memory): 5 MB, and with a number beside
/// each 9 MB, or 18 MB once some have left. A stranger decides how many URLs, hosts and events a day has.
pub const MARKS: usize = 450_000;
/// A report names so many hosts over their cap at most (start value): 3 MB of the longest names.
const DROPPED: usize = 10_000;
/// A read that does not fit in its memory, or holds more texts than one read gives, is cut in parts of this share of its
/// size at most, and these again, down to one event (start value, docs/spec/census.md#read-cut).
const SMALLER: u64 = 4;
/// After so many refused reads of a source with none between them that passed, the pass leaves the rest of what it was
/// reading of it, for then the cause is most often not in the rows (start value).
const IN_VAIN: u32 = 3;
const DAY_MS: i64 = 86_400_000;

/// The largest answer of a directory: about 100,000 URLs (start value).
const DIRECTORY_MAX: usize = 4 << 20;
const JSON: &str = "application/json";

/// The relays of the own subscription at most (docs/spec/census.md#sources).
pub const SUBSCRIPTIONS: usize = 20;
/// The kinds of the own subscription: a relay list, and what a monitor says of a relay.
const RELAY_LIST: u16 = 10_002;
const MONITORED: u16 = 30_166;
/// The stored events that a subscription asks for before the live ones, at most: enough to start from.
const STORED_LIMIT: u32 = 500;
/// The answered checks of this long rank the relays of the subscription.
const RANK_MS: i64 = 7 * DAY_MS;
/// A relay whose subscription ended is not asked again for this long.
const REST_MS: i64 = 3_600_000;
/// The free places of the subscription are filled this long after the last time (start value).
const FILL_MS: i64 = 600_000;
/// A subscription with no message for this long is over: a socket that died tells nothing.
const SILENCE: Duration = Duration::from_secs(1_800);
/// The wait after each event of a subscription: at most 100 events a second of one relay are read and verified, and a
/// relay that sends more waits for its socket.
const EVENT_GAP: Duration = Duration::from_millis(10);

// docs/spec/census.md#url-rules.
/// Why the URL rules reject a URL text, as a pass counts it. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Rejection {
    TooLong,
    BadScheme,
    BadHost,
    Userinfo,
    BadPort,
    InvalidOverlayName,
    PrivateOrReservedAddress,
}

impl From<UrlError> for Rejection {
    fn from(e: UrlError) -> Rejection {
        match e {
            UrlError::TooLong => Rejection::TooLong,
            UrlError::Scheme => Rejection::BadScheme,
            UrlError::Host(_) => Rejection::BadHost,
            UrlError::Userinfo => Rejection::Userinfo,
            UrlError::Port => Rejection::BadPort,
            UrlError::Overlay(_) => Rejection::InvalidOverlayName,
            UrlError::Special(_) => Rejection::PrivateOrReservedAddress,
        }
    }
}

/// What one source gave a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub source: Events,
    pub events: u64,
    /// The URLs, at most `EVENT_URLS` of each event.
    pub urls: u64,
    /// The different URL texts among them.
    pub distinct: u64,
}

/// What a pass found, and what it wrote or would write. Each URL counts once, whatever sources name it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The first and the last insert day read; `None`: no day was left to read.
    pub days: Option<(Day, Day)>,
    /// One per source, in the order of `docs/spec/census.md#sources`.
    pub read: Vec<Read>,
    /// The canonical URLs: `known`, over the cap of their host, or `new`.
    pub accepted: u64,
    pub rejected: BTreeMap<Rejection, u64>,
    /// The events that named more than `EVENT_URLS` URLs.
    pub capped: u64,
    /// The URLs over the cap of the day of their host.
    pub over: u64,
    /// The hosts of these, with how many: the first `DROPPED` that the pass met.
    pub dropped: BTreeMap<String, u64>,
    pub known: u64,
    pub new: BTreeMap<Network, u64>,
    /// The pass met more URL texts or hosts than it keeps marks of (`MARKS`). A text that came back later counts again, so
    /// the numbers of URLs are upper bounds, and a host can have met its cap some URLs early (`Hosts`).
    pub upper_bounds: bool,
}

impl Report {
    fn row(&mut self, source: Events) -> &mut Read {
        let at = self.read.iter().position(|r| r.source == source);
        let at = at.unwrap_or_else(|| {
            self.read.push(Read {
                source,
                events: 0,
                urls: 0,
                distinct: 0,
            });
            self.read.len() - 1
        });
        &mut self.read[at]
    }

    /// A URL of `host` is over the cap of the day.
    fn over_cap(&mut self, host: &str) {
        self.over += 1;
        if let Some(urls) = self.dropped.get_mut(host) {
            *urls += 1;
        } else if self.dropped.len() < DROPPED {
            self.dropped.insert(host.to_owned(), 1);
        }
    }

    /// The pass reads the insert days `from` to `to`.
    fn took(&mut self, (from, to): (Day, Day)) {
        self.days = Some(match self.days {
            Some((first, last)) => (first.min(from), last.max(to)),
            None => (from, to),
        });
    }
}

/// The sources that a pass reads by arrival, with one position for the three kinds, so that one read tells what arrived
/// for all of them.
const LISTS: [Events; 3] = [Events::RelayLists, Events::Contacts, Events::Monitors];
const LISTS_JOB: &str = "discover:event";
/// Links are read by closed insert day: they are in every kind, so a read costs the tags of each event that arrived,
/// and one read of a day costs less than one an hour.
const LINKS_JOB: &str = "discover:links";

/// One pass over the stored events at `at_ms` (docs/spec/census.md#sources). With `since` it reads every source from
/// that insert day to today and moves no position. `own`: `Options::own`. With no `queue` it writes nothing, and its report says what it
/// would write.
pub async fn pass(
    store: &Store,
    queue: Option<&mut Queue>,
    own: Option<&RelayUrl>,
    since: Option<Day>,
    at_ms: i64,
) -> Result<Report, Error> {
    let all = (READ_EVENTS, MARKS);
    pass_in_reads(store, queue, own, since, at_ms, all).await
}

/// `pass` in reads of about `size` events, with sets of `marks` marks at most: a test makes a bound small in place of the
/// record large.
#[doc(hidden)]
pub async fn pass_in_reads(
    store: &Store,
    queue: Option<&mut Queue>,
    own: Option<&RelayUrl>,
    since: Option<Day>,
    at_ms: i64,
    (size, marks): (u64, usize),
) -> Result<Report, Error> {
    let mut counted = Counted::default();
    let mut sorter = Sorter::new(store, queue, own, at_ms, &mut counted);
    (sorter.size, sorter.marks) = (size, marks);
    let read = stored(&mut sorter, since, at_ms).await;
    if since.is_none() {
        let said = sorter.outcome(&read, at_ms, EVERY_MS).await;
        read.and(said)?;
    } else {
        read?;
    }
    match sorter.refused {
        // What the engine gave is written, and what it refused stands in the position.
        Some(refused) => Err(Error::Store(refused)),
        None => Ok(sorter.report),
    }
}

/// The stored events of a pass, each step with its position written after it: a pass that stops goes on there. A read
/// that the engine refuses ends no pass (`Sorter::read`).
async fn stored(sorter: &mut Sorter<'_>, since: Option<Day>, at_ms: i64) -> Result<(), Error> {
    let today = day(at_ms);
    for source in LISTS.iter().chain([&Events::Links]) {
        sorter.report.row(*source);
    }
    let Some(from) = since else {
        by_arrival(sorter).await?;
        return by_closed_day(sorter, today).await;
    };
    for sources in [LISTS.as_slice(), &[Events::Links]] {
        // A day at a time: `READ_URLS` and the limits of the login are those of one read.
        for day in from..=today {
            sorter.arrived(sources, whole(day)).await?;
        }
    }
    Ok(())
}

/// The whole insert day `day`.
fn whole(day: Day) -> Arrived {
    Arrived {
        days: (day, day),
        epochs: None,
    }
}

async fn by_arrival(sorter: &mut Sorter<'_>) -> Result<(), Error> {
    let read = match sorter.start(LISTS_JOB).await? {
        Some((UpTo::Epoch(epoch), _)) => Some(epoch),
        Some((UpTo::Ins(_), _)) | None => None,
    };
    let store = sorter.store;
    let arrivals = store
        .arrived_after(sorter.queue.as_deref(), &LISTS, read)
        .await
        .map_err(Error::Store)?;
    for step in &arrivals.steps {
        sorter.arrived(&LISTS, step.arrived).await?;
        let took_all = store.took_all(sorter.queue.as_deref(), &arrivals).await;
        if !took_all.map_err(Error::Store)? {
            // the next pass reads from the same position again
            return Ok(());
        }
        let read = UpTo::Epoch(step.epoch);
        sorter.done(LISTS_JOB, read, None, &sorter.left).await?;
    }
    Ok(())
}

async fn by_closed_day(sorter: &mut Sorter<'_>, today: Day) -> Result<(), Error> {
    let store = sorter.store;
    let closed = last_closed(store, today).await.map_err(Error::Store)?;
    let (mut next, mut after) = match sorter.start(LINKS_JOB).await? {
        Some((UpTo::Ins(day), place)) => (day.saturating_add(1), place),
        Some((UpTo::Epoch(_), _)) | None => {
            let first = store.first_day(&[Events::Links]).await;
            match first.map_err(Error::Store)? {
                Some(first) => (first, None),
                None => return Ok(()),
            }
        }
    };
    while next <= closed {
        sorter.report.took((next, next));
        let rest = Cut {
            after: after.take(),
            ..Cut::all(Events::Links, whole(next))
        };
        sorter.read(&[rest], Some(next)).await?;
        let read = UpTo::Ins(next);
        sorter.done(LINKS_JOB, read, None, &sorter.left).await?;
        next += 1;
    }
    Ok(())
}

/// `day` as `YYYY-MM-DD`.
fn date(day: Day) -> String {
    calendar::date(u64::try_from(day).unwrap_or(0))
}

/// The insert day of `at_ms`.
fn day(at_ms: i64) -> Day {
    Day::try_from(at_ms.div_euclid(DAY_MS)).unwrap_or(Day::MAX)
}

/// A URL text, a host or an event as the sets of a pass keep it: 8 bytes in place of up to 4 KB, with the key of the
/// process, so nobody outside can make two that meet.
fn mark(of: impl Hash) -> u64 {
    static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    KEY.hash_one(of)
}

/// Puts `mark` in `marks`, which start again when they hold `most`; whether it was not there, and whether they did.
fn first(marks: &mut HashSet<u64>, mark: u64, most: usize) -> (bool, bool) {
    if marks.contains(&mark) {
        return (false, false);
    }
    let is_full = marks.len() >= most;
    if is_full {
        marks.clear();
    }
    marks.insert(mark);
    (true, is_full)
}

/// How many candidates of this UTC day each host has, for its cap, by the marks of at most `most` hosts. When they are
/// full those with the fewest leave, and a host that is not there counts as if it had `least`, the most of any that left
/// or that never came in. So no host passes its cap, and on a day with more hosts one can meet it `least` URLs early.
struct Hosts {
    of: HashMap<u64, u32>,
    least: u32,
    most: usize,
}

impl Hosts {
    /// `of`: the `most` hosts with the most candidates, or every one when there are fewer.
    fn new(of: HashMap<u64, u32>, most: usize) -> Hosts {
        let mut hosts = Hosts { of, least: 0, most };
        if hosts.of.len() >= most {
            hosts.least = hosts.fewest();
        }
        hosts
    }

    fn fewest(&self) -> u32 {
        self.of.values().min().copied().unwrap_or(0)
    }

    /// What `host` has, to count one more. Each time that some leave `least` grows, so they leave 50 times at most before no
    /// new host gets a candidate.
    fn of(&mut self, host: u64) -> &mut u32 {
        if self.of.len() >= self.most && !self.of.contains_key(&host) {
            self.least = self.fewest();
            self.of.retain(|_, urls| *urls > self.least);
        }
        self.of.entry(host).or_insert(self.least)
    }
}

/// The way of a URL text to the queue, the same for every source: the URL rules, the known URLs, the cap of its host.
struct Sorter<'a> {
    store: &'a Store,
    queue: Option<&'a mut Queue>,
    at: SystemTime,
    at_ms: i64,
    /// The installation's own URL, which no source brings.
    own: Option<u64>,
    /// The candidates of this UTC day per host, those of the passes before included; `None` until a URL is new.
    hosts: Option<Hosts>,
    seen: HashSet<u64>,
    /// `hosts` and `seen` hold so many marks at most.
    marks: usize,
    counted: &'a mut Counted,
    /// The expired candidates that wait again.
    again: u64,
    /// The events of one read, about at most.
    size: u64,
    /// What the stream has not read, since the engine refused each read of it: `Position::left`.
    left: Vec<Cut>,
    /// The first refusal of the pass, and the first and the last insert day of what it leaves.
    refused: Option<bigbrotr_store::Error>,
    missing: Option<(Day, Day)>,
    report: Report,
}

impl<'a> Sorter<'a> {
    fn new(
        store: &'a Store,
        queue: Option<&'a mut Queue>,
        own: Option<&RelayUrl>,
        at_ms: i64,
        counted: &'a mut Counted,
    ) -> Sorter<'a> {
        counted.begin(day(at_ms));
        Sorter {
            store,
            queue,
            at: system_time(at_ms),
            at_ms,
            own: own.map(|url| mark(url.as_str())),
            hosts: None,
            seen: HashSet::new(),
            marks: MARKS,
            counted,
            again: 0,
            size: READ_EVENTS,
            left: Vec::new(),
            refused: None,
            missing: None,
            report: Report::default(),
        }
    }

    /// Where the passes of the job `name` stand, `None` before its first one, after another try of what the engine
    /// refused them.
    async fn start(&mut self, name: &str) -> Result<Option<(UpTo, Option<Place>)>, Error> {
        let position = self
            .store
            .discovery_position(self.queue.as_deref(), name)
            .await
            .map_err(Error::Store)?;
        self.left.clear();
        let Some(Position {
            read, place, left, ..
        }) = position
        else {
            return Ok(None);
        };
        self.left = left;
        for _ in 0..self.left.len() {
            let cut = self.left.remove(0);
            let now = self.store.left_now(self.queue.as_deref(), cut).await;
            let (now, arrivals) = now.map_err(Error::Store)?;
            let others = self.left.clone();
            self.read(&[now], None).await?;
            let took_all = self.store.took_all(self.queue.as_deref(), &arrivals).await;
            if !took_all.map_err(Error::Store)? {
                self.left = others;
                self.read(&[cut.of_every_day()], None).await?;
            }
            self.done(name, read, place, &self.left).await?;
        }
        Ok(Some((read, place)))
    }

    /// Reads what `arrived` for `sources`.
    async fn arrived(&mut self, sources: &[Events], arrived: Arrived) -> Result<(), Error> {
        self.report.took(arrived.days);
        let all: Vec<Cut> = sources.iter().map(|&s| Cut::all(s, arrived)).collect();
        self.read(&all, None).await
    }

    /// Reads `all`, each of any size and of another source of one `Arrived` (`Store::in_parts`). A read that does not
    /// fit in its memory, or that holds more texts than one gives, is cut again, down to one event; what the engine
    /// refuses still, or for another cause, goes to `left`, and the reads after it go on. With `closed`, the insert day of
    /// `all`, the position of the links is written after each read, so a pass that stops goes on there.
    async fn read(&mut self, all: &[Cut], closed: Option<Day>) -> Result<(), Error> {
        let cuts = match self.store.in_parts(all, self.size).await {
            Ok(cuts) => cuts,
            Err(e) => {
                self.refused(e)?;
                all.iter().for_each(|cut| self.leave(*cut));
                return Ok(());
            }
        };
        // The next read stands last.
        let sized = |cuts: Vec<Cut>, size| cuts.into_iter().rev().map(move |cut| (cut, size));
        let mut cuts: Vec<(Cut, u64)> = sized(cuts, self.size).collect();
        let mut in_vain = 0;
        while let Some((cut, size)) = cuts.pop() {
            match self.store.mentions(&cut).await {
                Ok(Ok(mentions)) => {
                    self.mentioned(cut.source, mentions).await?;
                    in_vain = 0;
                }
                Ok(Err(TooMany { urls })) => {
                    // With so many events a read has as many URLs as one gives, were they the same number in each.
                    let fits = size.saturating_mul(number(READ_URLS)) / urls.max(1);
                    if let Some((parts, size)) = self.smaller(cut, size, fits).await? {
                        cuts.extend(sized(parts, size));
                        continue;
                    }
                    self.leave(cut);
                    in_vain += 1;
                }
                Err(e) => {
                    if e.is_over_memory()
                        && let Some((parts, size)) = self.smaller(cut, size, size).await?
                    {
                        cuts.extend(sized(parts, size));
                        continue;
                    }
                    self.refused(e)?;
                    self.leave(cut);
                    in_vain += 1;
                }
            }
            if in_vain == IN_VAIN {
                // The next pass tries the rest on its own, so it reads what comes after them if anything can be read.
                let is_rest = |(next, _): &(Cut, u64)| next.source == cut.source;
                let rest = cuts.iter().rev().take_while(|next| is_rest(next)).count();
                if let Some((last, _)) = cuts.drain(cuts.len() - rest..).next() {
                    self.waits(cut.arrived);
                    self.left.push(Cut {
                        after: cut.to,
                        to: last.to,
                        events: None,
                        ..cut
                    });
                }
                in_vain = 0;
            } else if let (Some(day), Some(place)) = (closed, cut.to) {
                let before = UpTo::Ins(day - 1);
                self.done(LINKS_JOB, before, Some(place), &self.left)
                    .await?;
            }
        }
        Ok(())
    }

    /// `cut`, a read of about `size` events, in smaller ones of `fits` at most, with their size; `None`: it is one event,
    /// or the engine refuses this too.
    async fn smaller(
        &mut self,
        cut: Cut,
        mut size: u64,
        fits: u64,
    ) -> Result<Option<(Vec<Cut>, u64)>, Error> {
        while size > 1 {
            size = (size / SMALLER).min(fits).max(1);
            match self.store.in_parts(&[cut], size).await {
                Ok(parts) if parts.len() > 1 => return Ok(Some((parts, size))),
                Ok(_) => {}
                Err(e) => return self.refused(e).map(|()| None),
            }
        }
        Ok(None)
    }

    /// The engine refused a statement of the pass, which goes on; any other error ends it.
    fn refused(&mut self, e: bigbrotr_store::Error) -> Result<(), Error> {
        if !e.is_of_statement() {
            return Err(Error::Store(e));
        }
        self.refused.get_or_insert(e);
        Ok(())
    }

    /// Something of what `arrived` waits for the next pass.
    fn waits(&mut self, arrived: Arrived) {
        let day = arrived.days.1;
        let (first, last) = self.missing.unwrap_or((day, day));
        self.missing = Some((first.min(day), last.max(day)));
    }

    /// `cut`, which the engine refused, waits for the next pass, as one range with the one before it.
    fn leave(&mut self, cut: Cut) {
        self.waits(cut.arrived);
        if let Some(last) = self.left.last_mut()
            && (last.source, last.arrived) == (cut.source, cut.arrived)
            && last.to.is_some()
            && last.to == cut.after
        {
            (last.to, last.events) = (cut.to, None);
        } else {
            self.left.push(cut);
        }
    }

    /// Writes how the pass went that ended at `now_ms` with `read`, for the status: what it could not read, or that it
    /// left nothing. The next one is `wait_ms` later.
    async fn outcome(
        &self,
        read: &Result<(), Error>,
        now_ms: i64,
        wait_ms: i64,
    ) -> Result<(), Error> {
        let Some(queue) = self.queue.as_deref() else {
            return Ok(());
        };
        let error = match read {
            Err(Error::Store(e)) => Some(e),
            _ => self.refused.as_ref(),
        };
        let failed = error.map(|e| {
            let (why, reason) = e.why_failed();
            let missing = match self.missing.filter(|_| read.is_ok()) {
                Some((first, last)) if first == last => {
                    format!("events that arrived on {}", date(first))
                }
                Some((first, last)) => {
                    format!("events that arrived from {} to {}", date(first), date(last))
                }
                None => "new events".to_owned(),
            };
            (
                why,
                format!("{reason}; relays named in {missing} can be missing"),
            )
        });
        let written = queue.outcome(failed, now_ms, now_ms + wait_ms).await;
        written.map_err(Error::Store)
    }

    /// The answer of one read of `source`.
    async fn mentioned(&mut self, source: Events, mentions: Mentions) -> Result<(), Error> {
        let row = self.report.row(source);
        row.events += mentions.events;
        row.urls += mentions.urls;
        row.distinct += number(mentions.texts.len());
        self.capped(&mentions.capped);
        let mut texts = mentions.texts.into_iter();
        loop {
            let part: Vec<Mention> = texts.by_ref().take(PART).collect();
            if part.is_empty() {
                return Ok(());
            }
            self.take(source.word(), part).await?;
        }
    }

    /// The events `capped` named more than `EVENT_URLS` URLs.
    fn capped(&mut self, capped: &[EventId]) {
        self.report.capped += number(capped.len());
        for event in capped {
            self.counted.event(event);
        }
    }

    /// Whether the text or URL with this mark comes for the first time.
    fn is_first(&mut self, mark: u64) -> bool {
        let (is_first, is_full) = first(&mut self.seen, mark, self.marks);
        self.report.upper_bounds |= is_full;
        is_first
    }

    /// What the hosts have today. PostgreSQL reads every candidate of the day for it, so a pass asks once.
    async fn hosts_of_today(&self) -> Result<Hosts, Error> {
        let today = system_time(self.at_ms - self.at_ms.rem_euclid(DAY_MS));
        let (queue, mark) = (self.queue.as_deref(), |host: &str| mark(host));
        let of = self.store.discovered_since(queue, today, self.marks, mark);
        Ok(Hosts::new(of.await.map_err(Error::Store)?, self.marks))
    }

    /// One part of the URL texts of `source`, in the order in which the cap of a host takes them.
    async fn take(&mut self, source: &str, part: Vec<Mention>) -> Result<(), Error> {
        let mut urls: Vec<(RelayUrl, Option<EventId>)> = Vec::new();
        for m in part {
            match canonical(&m.text) {
                Ok(url) => {
                    let mark = mark(url.as_str());
                    if self.own != Some(mark) && self.is_first(mark) {
                        urls.push((url, m.from));
                    }
                }
                Err(e) => {
                    if self.is_first(mark(m.text.as_str())) {
                        *self.report.rejected.entry(e.into()).or_insert(0) += 1;
                    }
                }
            }
        }
        let texts: Vec<&str> = urls.iter().map(|(url, _)| url.as_str()).collect();
        let known = self
            .store
            .known_urls(self.queue.as_deref(), &texts)
            .await
            .map_err(Error::Store)?;
        self.report.accepted += number(urls.len());
        self.report.known += number(known.len());
        let mut new = Vec::new();
        urls.retain(|(url, _)| !known.contains(url.as_str()));
        if !urls.is_empty() {
            let mut hosts = match self.hosts.take() {
                Some(hosts) => hosts,
                None => self.hosts_of_today().await?,
            };
            for (url, from) in urls {
                let host = hosts.of(mark(url.host()));
                if *host >= HOST_URLS {
                    self.report.over_cap(url.host());
                    self.counted.url(mark(url.as_str()));
                    continue;
                }
                *host += 1;
                *self.report.new.entry(url.network()).or_insert(0) += 1;
                new.push(candidate(url, source, from, self.at));
            }
            self.report.upper_bounds |= hosts.least > 0;
            self.hosts = Some(hosts);
        }
        if let Some(queue) = self.queue.as_mut() {
            let known: Vec<&str> = known.iter().map(String::as_str).collect();
            let entered = queue
                .enter(&known, &new, self.at)
                .await
                .map_err(Error::Store)?;
            self.again += entered.again;
        }
        Ok(())
    }

    /// The position of the job `name`: everything up to `read`, and to `place` of the day after it, is read for the
    /// last time, but `left`.
    async fn done(
        &self,
        name: &str,
        read: UpTo,
        place: Option<Place>,
        left: &[Cut],
    ) -> Result<(), Error> {
        let Some(queue) = self.queue.as_deref() else {
            return Ok(());
        };
        let position = Position {
            read,
            place,
            left: left.to_vec(),
            at_ms: self.at_ms,
        };
        let written = queue.set_position(name, position, self.at).await;
        written.map_err(Error::Store)
    }
}

fn number(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// An entry of `[census] directories` (docs/spec/config.md#census): an HTTP API that lists relay URLs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directory {
    pub name: String,
    pub url: HttpUrl,
    pub path: JsonPath,
}

/// The place of the URL list in the answer of a directory: `$`, then `.name`, `['name']` and `[*]` steps, as
/// `$.relays[*].url`. The value there is a URL or a list of URLs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonPath(Vec<PathStep>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum PathStep {
    Name(String),
    Each,
}

impl JsonPath {
    /// `None`: `text` is no path of this form.
    pub fn parse(text: &str) -> Option<JsonPath> {
        let mut rest = text.strip_prefix('$')?;
        let mut steps = Vec::new();
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("[*]") {
                steps.push(PathStep::Each);
                rest = after;
            } else if let Some(after) = rest.strip_prefix("['") {
                let (name, after) = after.split_once("']")?;
                steps.push(PathStep::Name(name.to_owned()));
                rest = after;
            } else {
                let after = rest.strip_prefix('.')?;
                let end = after.find(['.', '[']).unwrap_or(after.len());
                let (name, after) = after.split_at(end);
                if name.is_empty() {
                    return None;
                }
                steps.push(PathStep::Name(name.to_owned()));
                rest = after;
            }
        }
        Some(JsonPath(steps))
    }

    /// The first `READ_URLS` URL texts of `answer` at this path; a value of another type there is left out.
    pub fn urls(&self, answer: &Value) -> Vec<String> {
        let mut at = vec![answer];
        for step in &self.0 {
            at = match step {
                PathStep::Name(name) => at.into_iter().filter_map(|v| v.get(name)).collect(),
                PathStep::Each => at
                    .into_iter()
                    .filter_map(Value::as_array)
                    .flatten()
                    .collect(),
            };
        }
        at.into_iter()
            .flat_map(|v| match v {
                Value::Array(list) => list.iter().collect(),
                one => vec![one],
            })
            .filter_map(Value::as_str)
            .take(READ_URLS)
            .map(str::to_owned)
            .collect()
    }
}

/// What the file says of discovery.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// `[census] directories`.
    pub directories: Vec<Directory>,
    /// Kinds 10002 and 30166 are both stored below `lean`, so no stored event names a relay
    /// (docs/spec/census.md#sources, own small subscription).
    pub subscribe: bool,
    /// `[serve] url`, the archive relay of this installation: no relay of the network.
    pub own: Option<RelayUrl>,
}

/// The discovery of a census run.
pub(crate) struct Discoverer<'a, R> {
    pub(crate) store: &'a Store,
    pub(crate) net: &'a Net<R>,
    pub(crate) clock: &'a dyn chain::Clock,
    pub(crate) metrics: &'a CensusMetrics,
    pub(crate) options: &'a Options,
    /// The URLs of `[collect] relays = [list]`: the subscription asks no other relay (docs/spec/census.md#scope).
    pub(crate) listed: Option<&'a [RelayUrl]>,
    pub(crate) heard: Mutex<Heard>,
}

/// What the subscription heard and no pass wrote yet: the URL texts of every relay in one room of `READ_URLS` texts and
/// `READ_BYTES`.
#[derive(Default)]
pub(crate) struct Heard {
    urls: HashMap<String, First>,
    all: Taken,
    /// What each relay takes with the texts that it was the first to send.
    of_relay: HashMap<RelayId, Taken>,
    capped: Vec<EventId>,
    /// The texts longer than any URL of the rules, each time they came: they take no room.
    too_long: u64,
}

/// The event that named a URL first.
#[derive(Clone, Copy)]
struct First {
    relay: RelayId,
    source: &'static str,
    event: EventId,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Taken {
    urls: usize,
    bytes: usize,
}

impl Heard {
    /// Keeps `urls`, which `first` names, up to the first one that has no room; returns that one and those after it.
    ///
    /// A relay takes at most one part in `SUBSCRIPTIONS` of what is free. So as many relays that each take all they may
    /// leave more than a third of the room, one after the other or at once, and the next one finds a part.
    fn keep<'u, 'e>(&mut self, first: First, urls: &'u [&'e str]) -> &'u [&'e str] {
        for (i, text) in urls.iter().enumerate() {
            // As `canonical` reads it (R1).
            let text = text.trim_matches(|c: char| c <= ' ');
            if text.chars().nth(MAX_CHARS).is_some() {
                self.too_long += 1;
                continue;
            }
            if self.urls.contains_key(text) {
                continue;
            }
            let of_relay = self.of_relay.entry(first.relay).or_default();
            let free = Taken {
                urls: READ_URLS - self.all.urls,
                bytes: READ_BYTES - self.all.bytes,
            };
            if of_relay.urls >= free.urls / SUBSCRIPTIONS
                || of_relay.bytes + text.len() > free.bytes / SUBSCRIPTIONS
            {
                return &urls[i..];
            }
            for taken in [&mut self.all, of_relay] {
                taken.urls += 1;
                taken.bytes += text.len();
            }
            self.urls.insert(text.to_owned(), first);
        }
        &[]
    }

    /// `event` names more URLs than discovery reads of one.
    fn cap(&mut self, event: EventId) {
        if self.capped.len() < READ_URLS {
            self.capped.push(event);
        }
    }

    /// The texts of `source`.
    fn of(&self, source: &str) -> Vec<Mention> {
        let of_source = self.urls.iter().filter(|(_, first)| first.source == source);
        of_source
            .map(|(text, first)| Mention {
                text: text.clone(),
                from: Some(first.event),
            })
            .collect()
    }

    /// Gives back the room of `part`, which a pass wrote.
    fn written(&mut self, part: &[Mention]) {
        for m in part {
            let Some(first) = self.urls.remove(&m.text) else {
                continue;
            };
            let of_relay = self.of_relay.entry(first.relay).or_default();
            for taken in [&mut self.all, of_relay] {
                taken.urls -= 1;
                taken.bytes -= m.text.len();
            }
        }
        self.of_relay.retain(|_, taken| taken.urls > 0);
    }
}

/// The marks of the URLs and of the events that the counters of the caps hold already: several events name a URL, the
/// subscription hears an event on several relays, and each counts once. They start again with each UTC day, as the cap
/// of a host does, and when there are `MARKS` of them: one that comes back after that counts again.
#[derive(Default)]
struct Counted {
    day: Day,
    events: HashSet<u64>,
    urls: HashSet<u64>,
    /// The events and the URLs that no counter has yet.
    new: (u64, u64),
}

impl Counted {
    /// A pass of the UTC day `day` begins.
    fn begin(&mut self, day: Day) {
        if self.day != day {
            *self = Counted {
                day,
                ..Counted::default()
            };
        }
    }

    fn event(&mut self, event: &EventId) {
        let (is_first, _) = first(&mut self.events, mark(event.0), MARKS);
        self.new.0 += u64::from(is_first);
    }

    fn url(&mut self, url: u64) {
        let (is_first, _) = first(&mut self.urls, url, MARKS);
        self.new.1 += u64::from(is_first);
    }

    fn count(&mut self, metrics: &CensusMetrics) {
        let (events, urls) = std::mem::take(&mut self.new);
        metrics.discover_capped.inc_by(events);
        metrics.discover_host_capped.inc_by(urls);
    }
}

impl<R: Resolve + Sync> Discoverer<'_, R> {
    /// A pass at once, one at the first of `ticks` that comes `FIRST_MS` after it, then one `EVERY_MS` after each, and
    /// the subscription beside them. It never ends: the run drops it at its stop, at a lost lock and at a pause, and a transaction that
    /// it cuts writes nothing.
    pub(crate) async fn run(&self, ticks: watch::Receiver<()>) {
        let passes = async {
            let mut counted = Counted::default();
            let mut ticks = ticks.clone();
            let mut wait = FIRST_MS;
            loop {
                if let Err(e) = self.pass(&mut counted, wait).await {
                    tracing::warn!(error = %e, "a discovery pass ended early: the next one goes on from its position");
                }
                self.wait(&mut ticks, wait).await;
                wait = EVERY_MS;
            }
        };
        if self.options.subscribe {
            tokio::join!(passes, self.subscription(ticks.clone()));
        } else {
            passes.await;
        }
    }

    async fn wait(&self, ticks: &mut watch::Receiver<()>, ms: i64) {
        let next = self.clock.now_ms().saturating_add(ms);
        while self.clock.now_ms() < next {
            tick(ticks).await;
        }
    }

    fn heard(&self) -> MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One pass of the run: the stored events, what the subscription heard, then the directories that are due.
    /// The next one is `wait_ms` later.
    async fn pass(&self, counted: &mut Counted, wait_ms: i64) -> Result<(), Error> {
        let Some(mut queue) = self.store.discovery().await.map_err(Error::Store)? else {
            tracing::info!("another discovery pass runs: this one waits for the next time");
            return Ok(());
        };
        let at_ms = self.clock.now_ms();
        let mut sorter = Sorter::new(
            self.store,
            Some(&mut queue),
            self.options.own.as_ref(),
            at_ms,
            counted,
        );
        let read = self.sources(&mut sorter, at_ms).await;
        // What a cut pass counted holds: its parts are written.
        sorter.counted.count(self.metrics);
        let ended = self.clock.now_ms();
        let said = sorter.outcome(&read, ended, wait_ms).await;
        read.and(said)?;
        if let Some(error) = &sorter.refused {
            tracing::warn!(error = %error, "ClickHouse refused reads of a discovery pass: the next one tries them again");
        }
        let report = &sorter.report;
        let heard_too_long = std::mem::take(&mut self.heard().too_long);
        tracing::info!(
            accepted = report.accepted,
            rejected = report.rejected.values().sum::<u64>(),
            known = report.known,
            new = report.new.values().sum::<u64>(),
            again = sorter.again,
            capped_events = report.capped,
            capped_urls = report.over,
            upper_bounds = report.upper_bounds,
            heard_too_long,
            "a discovery pass ended"
        );
        queue.close().await.map_err(Error::Store)
    }

    async fn sources(&self, sorter: &mut Sorter<'_>, at_ms: i64) -> Result<(), Error> {
        stored(sorter, None, at_ms).await?;
        sorter.capped(&std::mem::take(&mut self.heard().capped));
        for source in ["event", "nip66"] {
            let urls = self.heard().of(source);
            for part in urls.chunks(PART) {
                sorter.take(source, part.to_vec()).await?;
                // Not before its write: a relay sends an event once, so nothing brings a lost text back.
                self.heard().written(part);
            }
        }
        for directory in &self.options.directories {
            self.directory(sorter, directory, at_ms).await?;
        }
        Ok(())
    }

    /// The daily `GET` of `directory`, when it is due and its host lets it go. An answer that gives no list is a line in
    /// the log, and the next `GET` comes a day later.
    async fn directory(
        &self,
        sorter: &mut Sorter<'_>,
        directory: &Directory,
        at_ms: i64,
    ) -> Result<(), Error> {
        let source = format!("directory:{}", directory.name);
        let job = format!("discover:{source}");
        let before = self
            .store
            .discovery_position(sorter.queue.as_deref(), &job)
            .await
            .map_err(Error::Store)?;
        if before.is_some_and(|p| at_ms < p.at_ms.saturating_add(DAY_MS)) {
            return Ok(());
        }
        let Some(answer) = self.get(&directory.url).await else {
            return Ok(());
        };
        let list = answer.and_then(|body| {
            serde_json::from_slice(&body).map_err(|_| "its answer is no JSON".to_owned())
        });
        match list.map(|list: Value| directory.path.urls(&list)) {
            Ok(urls) => {
                if urls.is_empty() {
                    tracing::warn!(directory = %directory.name, "a directory has no URL at its path");
                }
                let mut urls = urls.into_iter().map(|text| Mention { text, from: None });
                loop {
                    let part: Vec<Mention> = urls.by_ref().take(PART).collect();
                    if part.is_empty() {
                        break;
                    }
                    sorter.take(&source, part).await?;
                }
            }
            Err(why) => {
                tracing::warn!(directory = %directory.name, why, "a directory gave no list")
            }
        }
        sorter.done(&job, UpTo::Ins(day(at_ms)), None, &[]).await
    }

    /// The body of a `GET` of `url` and of the redirects that it follows, each connection through the dial guard, in the
    /// turn of its host and in its budget. `None`: one of them may not go now.
    async fn get(&self, url: &HttpUrl) -> Option<Result<Vec<u8>, String>> {
        let net = self.net;
        let mut get = Fetch::new(url.clone(), JSON, DIRECTORY_MAX);
        let mut unit = None;
        loop {
            let to = get.url().relay().clone();
            let turn = net.host_turn(&to).await;
            let now = net.clock.unix_ms();
            unit = net.parts.goes_on(unit, to.host(), Use::Discovery, now);
            let room = unit.is_some()
                && validate::budget(net, &to, system_time(now), Share::Unit).await == Budget::Dial;
            let step = match room {
                true => {
                    let step = Box::pin(get.step(&net.guard, &net.resolver, &net.table));
                    turn.open(step).await.ok()
                }
                false => None,
            };
            match step? {
                Ok(Step::Done(fetched)) => return Some(Ok(fetched.body)),
                Ok(Step::Redirect { to, .. }) => get = to,
                Err(e) => return Some(Err(e.to_string())),
            }
        }
    }

    /// Keeps the subscription on up to `SUBSCRIPTIONS` relays, chosen again every `FILL_MS` for the places that are
    /// free.
    async fn subscription(&self, mut ticks: watch::Receiver<()>) {
        let mut open = FuturesUnordered::new();
        let mut busy: HashSet<RelayId> = HashSet::new();
        let mut rest: HashMap<RelayId, i64> = HashMap::new();
        loop {
            let now = self.clock.now_ms();
            rest.retain(|_, until| *until > now);
            if open.len() < SUBSCRIPTIONS {
                let taken = |id: RelayId| busy.contains(&id) || rest.contains_key(&id);
                match self.chosen(taken, SUBSCRIPTIONS - open.len(), now).await {
                    Ok(relays) => {
                        for (r, limit) in relays {
                            busy.insert(r.id);
                            let ticks = ticks.clone();
                            open.push(async move {
                                // On the heap: the future of a dial is large.
                                let why = Box::pin(self.listen(&r, limit, ticks)).await;
                                tracing::info!(
                                    relay_id = r.id.0,
                                    why,
                                    "a discovery subscription ended"
                                );
                                r.id
                            });
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "the relays of the discovery subscription are not read")
                    }
                }
            }
            let next = self.wait(&mut ticks, FILL_MS);
            tokio::pin!(next);
            loop {
                tokio::select! {
                    () = &mut next => break,
                    Some(id) = open.next() => {
                        busy.remove(&id);
                        rest.insert(id, self.clock.now_ms().saturating_add(REST_MS));
                    }
                }
            }
        }
    }

    /// The first `n` relays for the subscription that are not `taken`, each with the stored events to ask it for: `active`
    /// and in the scope of the census, those with the most answered rounds first.
    async fn chosen(
        &self,
        taken: impl Fn(RelayId) -> bool,
        n: usize,
        now: i64,
    ) -> Result<Vec<(CensusRelay, u32)>, Error> {
        let registry = self.store.census_relays().await.map_err(Error::Store)?;
        let since = system_time(now.saturating_sub(RANK_MS));
        let ranked = self
            .store
            .most_answered(since)
            .await
            .map_err(Error::Store)?;
        let rank: HashMap<RelayId, usize> = ranked.into_iter().zip(0..).collect();
        let mut relays: Vec<CensusRelay> = registry
            .relays
            .into_iter()
            .filter(|r| {
                r.state == RelayState::Active
                    // Not dialled before the overlay networks are (docs/spec/census.md#networks).
                    && r.network == Network::Clearnet
                    && self.listed.is_none_or(|list| list.contains(&r.url))
                    && !taken(r.id)
            })
            .collect();
        relays.sort_by_key(|r| (rank.get(&r.id).copied().unwrap_or(usize::MAX), r.id));
        relays.truncate(n);
        let keys: Vec<(RelayId, u32)> = relays.iter().map(|r| (r.id, r.host)).collect();
        let facts = self.store.nip11_facts(&keys).await;
        let facts = facts.map_err(Error::Store)?.into_iter();
        let stated: HashMap<RelayId, u32> = facts.map(|(r, f)| (r, stored_limit(&f))).collect();
        let with_limit = |r: CensusRelay| {
            let limit = stated.get(&r.id).copied().unwrap_or(STORED_LIMIT);
            (r, limit)
        };
        Ok(relays.into_iter().map(with_limit).collect())
    }

    /// The subscription on `r`, from its newest `limit` stored events to its end; returns why it ended.
    async fn listen(
        &self,
        r: &CensusRelay,
        limit: u32,
        mut ticks: watch::Receiver<()>,
    ) -> &'static str {
        let net = self.net;
        let turn = net.turn(&r.url).await;
        let at_ms = net.clock.unix_ms();
        // Its one connection counts at its dial; what stays open takes nothing more of the hour.
        let unit = net.parts.unit(r.url.host(), Use::Discovery, at_ms);
        let at = system_time(at_ms);
        if unit.is_none() || validate::budget(net, &r.url, at, Share::Unit).await != Budget::Dial {
            return "no connection may go to its host now";
        }
        drop(unit);
        let dialed = turn.open(dial::dial(
            &r.url,
            &net.guard,
            &net.resolver,
            &net.table,
            // It stays open: as `Kind::Other` it would keep one of the few places of the checks on its address.
            Kind::Live,
            MESSAGE_MAX,
        ));
        let mut socket = match dialed.await {
            Err(why) => return why,
            Ok(Ok(dialed)) => dialed.socket,
            Ok(Err(failed)) => {
                if let DialError::Http(status) = failed.reason {
                    let retry_after = failed.kept.retry_after.as_deref();
                    self.refused(
                        r,
                        &Answer::Upgrade {
                            status,
                            retry_after,
                        },
                    )
                    .await;
                }
                return "it did not open";
            }
        };
        if !self.ask(r, limit, &mut socket).await {
            return "it did not take the request";
        }
        loop {
            let text = match tokio::time::timeout(SILENCE, socket.ws.next()).await {
                Err(_) => return "it was silent",
                Ok(None | Some(Err(_))) => return "it closed the connection",
                Ok(Some(Ok(Message::Text(text)))) => text,
                Ok(Some(Ok(_))) => continue,
            };
            match RelayMsg::parse(text.as_bytes()) {
                Ok(RelayMsg::Event { sub, event }) if sub == SUB => {
                    if let Ok(parsed) = parse(event)
                        && verify::stored(&parsed.event).is_ok()
                    {
                        self.note(r.id, &parsed.event, &mut ticks).await;
                    }
                    tokio::time::sleep(EVENT_GAP).await;
                }
                Ok(RelayMsg::Closed {
                    sub,
                    message,
                    params,
                }) if sub == SUB => {
                    let answer = Answer::Closed {
                        message: &message,
                        params: params.as_deref(),
                    };
                    self.refused(r, &answer).await;
                    return "it closed the subscription";
                }
                Ok(_) => {}
                Err(_) => return "it sent no message of the protocol",
            }
        }
    }

    /// Keeps the URLs of `event`, which `relay` sent. While the relay has no room it is not read: what it sends waits at
    /// its end, and takes no place of what the others send.
    async fn note(&self, relay: RelayId, event: &Event, ticks: &mut watch::Receiver<()>) {
        let Some((source, mut all)) = named(event) else {
            return;
        };
        let urls: Vec<&str> = all.by_ref().take(EVENT_URLS).collect();
        if all.next().is_some() {
            self.heard().cap(event.id);
        }
        let first = First {
            relay,
            source,
            event: event.id,
        };
        let mut left = self.heard().keep(first, &urls);
        if left.is_empty() {
            return;
        }
        self.metrics.discover_waits.inc();
        tracing::info!(
            relay_id = relay.0,
            "a relay of the discovery subscription named as many URLs as it may: the next pass makes room"
        );
        while !left.is_empty() {
            tick(ticks).await;
            left = self.heard().keep(first, left);
        }
    }

    /// Sends the `REQ` of the subscription, in a request slot of the host; false when it did not go out.
    async fn ask(&self, r: &CensusRelay, limit: u32, socket: &mut Socket) -> bool {
        let Ok(slot) = self.net.table.request(&r.url).await else {
            return false;
        };
        let req = ClientMsg::Req {
            sub: SUB.to_owned(),
            filter: Filter {
                kinds: Some(Arc::new([EventKind(RELAY_LIST), EventKind(MONITORED)])),
                limit: Some(limit),
                ..Filter::default()
            },
        };
        let sent = socket.ws.send(Message::text(req.encode()));
        let sent = tokio::time::timeout(SEND_WAIT, sent).await;
        drop(slot);
        if !matches!(sent, Ok(Ok(()))) {
            return false;
        }
        self.net.asks.request(r.id, self.net.clock.unix_ms());
        true
    }

    /// The count of the refusal and the pause of the host of `r` for both roles, when `answer` is of the refused class
    /// (docs/spec/collect.md#backoff).
    async fn refused(&self, r: &CensusRelay, answer: &Answer<'_>) {
        let net = self.net;
        let Some(refusal) = refused::classify(answer) else {
            return;
        };
        let now = net.clock.unix_ms();
        net.asks.refusal(r.id, now, refusal);
        let spread = rand::random_range(-SPREAD_PERMILLE..=SPREAD_PERMILLE);
        net.table
            .refused(&r.url, refusal, refused::own_wait_s(answer, now), spread);
        validate::write_pause(net, &r.url, system_time(now)).await;
    }
}

/// The source of the URLs of an event of the subscription, and the URLs in their order, as `Store::mentions` reads those
/// of a stored one.
fn named(event: &Event) -> Option<(&'static str, impl Iterator<Item = &str>)> {
    let (source, tag) = match event.kind.0 {
        RELAY_LIST => ("event", "r"),
        MONITORED => ("nip66", "d"),
        _ => return None,
    };
    let tags = event.tags.iter();
    let tags = tags.filter(move |t| t.first().is_some_and(|name| name == tag));
    Some((source, tags.filter_map(|t| t.get(1)).map(String::as_str)))
}

async fn tick(ticks: &mut watch::Receiver<()>) {
    if ticks.changed().await.is_err() {
        // The ticks of the run have ended, and the run with them.
        std::future::pending::<()>().await;
    }
}

/// The stored events that the subscription asks of a relay with these NIP-11 `facts` (`docs.facts`): no more than the
/// `max_limit` that it states (docs/spec/collect.md#stated-limits). 0 is no limit of a relay that serves.
fn stored_limit(facts: &str) -> u32 {
    let facts: Value = serde_json::from_str(facts).unwrap_or_default();
    let stated = facts["limitation"]["max_limit"].as_u64();
    let stated = stated
        .filter(|n| *n > 0)
        .and_then(|n| u32::try_from(n).ok());
    stated.map_or(STORED_LIMIT, |n| n.min(STORED_LIMIT))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property (`census::a_host_without_a_mark_has_no_more_room`): a pass that keeps fewer hosts than a day has never takes a
    // host for emptier than it is, and for fuller by `least` at most; with room for every host it is exact, and the marks
    // never pass their bound. Source of truth: a count of every host beside it, over random hosts, few of them often.
    #[test]
    fn a_host_without_a_mark_has_no_more_room() {
        let mut random = 3_038_u64;
        let mut below = |n: u64| {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (random >> 33) % n
        };
        for most in [3, 40, 1_000] {
            let mut all: HashMap<u64, u32> = (0..200).map(|host| (host, 1)).collect();
            all.extend((0..10).map(|host| (host, 30)));
            let mut fullest: Vec<(u64, u32)> = all.clone().into_iter().collect();
            fullest.sort_by_key(|(_, urls)| std::cmp::Reverse(*urls));
            let mut hosts = Hosts::new(fullest.into_iter().take(most).collect(), most);
            for _ in 0..3_000 {
                let host = [below(10), below(900)][usize::from(below(2) == 0)];
                let (kept, has) = (hosts.of(host), all.entry(host).or_insert(0));
                let was = *kept;
                if was < HOST_URLS {
                    (*kept, *has) = (was + 1, *has + 1);
                }
                let has = *has - u32::from(was < HOST_URLS);
                assert!(
                    (has..=has + hosts.least).contains(&was),
                    "{most}: {was} for {has}"
                );
                assert!(hosts.of.len() <= most, "{most}");
            }
            assert_eq!(hosts.least == 0, most == 1_000, "{most}: {}", hosts.least);
        }
    }

    // Property (`census::a_set_of_marks_has_a_bound`): a set of marks never holds more than its bound, it knows each mark
    // that it holds, and it says when it starts again, so the report can say that a text counts twice. Source of truth:
    // the answers written here for a bound of 3.
    #[test]
    fn a_set_of_marks_has_a_bound() {
        let mut marks = HashSet::new();
        let said = [7, 7, 8, 9, 7, 10, 7, 10].map(|mark| {
            let said = first(&mut marks, mark, 3);
            assert!(marks.len() <= 3, "{mark}: {}", marks.len());
            said
        });
        let (new, known, again) = ((true, false), (false, false), (true, true));
        assert_eq!(said, [new, known, new, new, known, again, new, known]);
    }

    /// The longest URL, R1 of docs/spec/census.md#url-rules, and the room of docs/spec/census.md#sources.
    const LONGEST: usize = 2_048;
    const ROOM: usize = 16 << 20;

    /// `wss://h.example/`, then `n` and `pad` up to `len` characters.
    fn long(n: usize, len: usize, pad: &str) -> String {
        let head = format!("wss://h.example/{n}-");
        let rest = len - head.len();
        head + &pad.repeat(rest)
    }

    /// An event of `relay`.
    fn sent_by(relay: u32) -> First {
        First {
            relay: RelayId(relay),
            source: "event",
            event: EventId([1; 32]),
        }
    }

    // Property: a text that no URL rule can accept takes no room, whatever its size, in characters and not in bytes, and
    // the blanks around a URL take none; the longest URL is kept. Hostile: one `r` tag of 500 KB, about the longest that
    // a message allows. The texts that are too long are counted, for the log line of the pass. Source of truth:
    // docs/spec/census.md#url-rules (R1).
    #[test]
    fn heard_text_has_a_bound() {
        let mut heard = Heard::default();
        let (fits, wide) = (long(1, LONGEST, "a"), long(2, LONGEST, "\u{e9}"));
        let blanks = " ".repeat(500_000);
        let texts = [
            long(3, 500_000, "a"),
            long(4, LONGEST + 1, "a"),
            fits.clone(),
            wide.clone(),
            format!("{blanks}wss://blanks.example{blanks}"),
        ];
        let left = heard
            .keep(sent_by(1), &texts.each_ref().map(String::as_str))
            .len();
        assert_eq!((left, heard.too_long), (0, 2));
        // Lengths in place of the texts: a failure prints no 500 KB.
        let mut kept: Vec<usize> = heard.urls.keys().map(|u| u.chars().count()).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["wss://blanks.example".len(), LONGEST, LONGEST]);
        for text in [fits.as_str(), &wide, "wss://blanks.example"] {
            assert!(heard.urls.contains_key(text));
        }
    }

    // Property: whatever relays name between two passes stays in one room, by its texts and by its bytes, and no relay takes
    // the part of another: 20 relays, one after the other, name new URLs until one has no room; more than a third of the
    // room is free after them, and the next relay enters its URL. A text that comes again takes no room, also of a relay
    // that has none, and what a pass wrote gives its room back. Source of truth: docs/spec/census.md#sources (50,000
    // texts, 16 MiB, a 20th of what is free); the texts counted here.
    #[test]
    fn a_relay_takes_no_room_of_the_others() {
        for (len, room) in [(30, 50_000), (LONGEST, ROOM / LONGEST)] {
            let mut heard = Heard::default();
            let mut names = 0..;
            let mut free = room;
            for relay in 1..=20 {
                let before = heard.urls.len();
                let refused = loop {
                    let text = long(names.next().unwrap(), len, "a");
                    if !heard.keep(sent_by(relay), &[&text]).is_empty() {
                        break text;
                    }
                };
                let took = heard.urls.len() - before;
                assert!(took.abs_diff(free / 21) <= 1, "{relay}: {took} of {free}");
                free -= took;
                let known = long(0, len, "a");
                let both = [known.as_str(), &refused];
                assert_eq!(heard.keep(sent_by(relay), &both), [refused.as_str()]);
            }
            assert!(free > room / 3, "{free}");
            let one = long(names.next().unwrap(), len, "a");
            assert!(heard.keep(sent_by(21), &[&one]).is_empty());

            let bytes: usize = heard.urls.keys().map(String::len).sum();
            assert_eq!((heard.all.urls, heard.all.bytes), (heard.urls.len(), bytes));
            let all = heard.of("event");
            heard.written(&all);
            assert_eq!((heard.all, heard.of_relay.len()), (Taken::default(), 0));
            let again = long(0, len, "a");
            assert!(heard.keep(sent_by(1), &[&again]).is_empty());
        }
    }
}
