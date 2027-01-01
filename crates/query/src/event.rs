//! One event (docs/spec/api.md#res-event): the answer of `bigbrotr-pages` from the rows of `event/rows.rs`, each asked by a
//! key. The event is found first; each other part is an extra, and one that is not read is `None`.

pub(crate) mod copies;
mod rows;
mod thread;

#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::time::Date;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_pages::event::{
    Event, Follow, Growth, OnRelay, RelayList, Reply, Request, Seen, Signed, State, Version,
    Written,
};
use bigbrotr_pages::list::List;
use bigbrotr_store::lookup;

use self::copies::{Change, Copy};
use self::rows::{Held, Requested, Versions};
use self::thread::{Post, is_id};
use crate::error::invalid;
use crate::reader::{Reader, whole};
use crate::{Budget, Query, ReadError, RowCount};

/// So many versions, replies and ancestors of an event are read: the newest versions, the oldest replies.
const MOST: usize = 500;
/// From more versions on, a page shows them over time.
const MANY: u64 = 50;
/// The characters of a post that stand in the thread, and of the reason of a request.
const START: usize = 280;
/// So many pubkeys of the tags have their names.
const NAMED: usize = 50;
const DAY: u64 = 86_400;
const FOLLOWS: u16 = 3;
/// A request to delete (NIP-09), and one to vanish (NIP-62).
const DELETION: u16 = 5;
const VANISH: u16 = 62;

/// What a reader asks of an event beside its id.
#[derive(Clone, Debug)]
pub struct EventAsked {
    /// The copies as they were then; `None`: now.
    pub at_ms: Option<i64>,
    /// Every relay, also one that never had it; else those that have it or had it.
    pub every_relay: bool,
    /// Of them, those with this state alone.
    pub state: Option<State>,
    /// This relay alone, whatever its state.
    pub relay: Option<RelayUrl>,
    /// The list that the reader came for.
    pub list: Option<String>,
    /// The `next` of a list: its name and the number of the rows before, `follows-50`.
    pub after: Option<String>,
    /// The rows of each list.
    pub limit: u16,
}

impl Default for EventAsked {
    fn default() -> EventAsked {
        EventAsked {
            at_ms: None,
            every_relay: false,
            state: None,
            relay: None,
            list: None,
            after: None,
            limit: 50,
        }
    }
}

impl EventAsked {
    fn check(&self) -> Result<(), ReadError> {
        let is_place = |after: &String| {
            let (list, n) = after.split_once('-').unwrap_or_default();
            ["relays", "thread", "follows", "versions"].contains(&list) && n.parse::<u32>().is_ok()
        };
        if self.after.as_ref().is_none_or(is_place) {
            return Ok(());
        }
        let reason = "it is no `next` of a list of an event".to_owned();
        Err(invalid(vec![ProblemField::new("after", reason)]))
    }

    /// The rows of `list` before the ones that this reader gets.
    fn start(&self, list: &str) -> usize {
        let of = self
            .after
            .as_deref()
            .and_then(|after| after.split_once('-'));
        let n = of.filter(|(name, _)| *name == list).map(|(_, n)| n);
        n.and_then(|n| n.parse().ok()).unwrap_or(0)
    }

    /// The rows of `all` that this reader gets. `total`: of the whole list, where `all` is only its start.
    fn page<T>(&self, list: &str, all: Vec<T>, total: Option<u64>) -> List<T> {
        let (start, had) = (self.start(list), all.len());
        let rows: Vec<T> = all
            .into_iter()
            .skip(start)
            .take(self.limit.into())
            .collect();
        let end = start + rows.len();
        List {
            approximate: false,
            total: Some(total.unwrap_or(whole(had))),
            first: whole(start) + 1,
            next: (end < had && !rows.is_empty()).then(|| format!("{list}-{end}")),
            rows,
        }
    }
}

/// What was noticed of the copies of some events: by event, then by relay.
pub(crate) type Copies = HashMap<String, BTreeMap<u32, Vec<Change>>>;

/// The relays where an event is now.
fn found_on(copies: Option<&Copies>, id: &str) -> u64 {
    let of = copies
        .and_then(|copies| copies.get(id))
        .into_iter()
        .flatten();
    whole(
        of.filter(|(_, changes)| Copy::of(changes, 0).is_there())
            .count(),
    )
}

impl Query {
    /// The event that `input` names, as `asked`. `404` for an id that the record does not have, `503 index-incomplete`
    /// while the index of ids can lack it.
    pub async fn event(
        &self,
        input: &Input,
        asked: &EventAsked,
        budget: Budget,
    ) -> Result<Event, ReadError> {
        asked.check()?;
        let read = Box::pin(self.event_in(input, asked, budget));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn event_in(
        &self,
        input: &Input,
        asked: &EventAsked,
        budget: Budget,
    ) -> Result<Event, ReadError> {
        let db = Reader::new(self, Sought::Event, budget);
        let id = db.named(input).await?;
        let stored = db.by_id(&id).await?;
        let (author, insert_day) = (stored.pubkey, stored.insert_day);
        let signed = stored.signed();
        let as_of_ms = match asked.at_ms {
            Some(at) => at,
            None => self.as_of().await?,
        };
        let now = u64::try_from(as_of_ms / 1_000).unwrap_or(0);
        // the newest copies can be some moments later than `as_of`, the start of the batch that brought them
        let at_ms = asked.at_ms.unwrap_or(i64::MAX);

        let versions = match bigbrotr_core::Kind(signed.kind).has_versions() {
            true => db.part(|db| db.versions(&signed)).await,
            false => None,
        };
        let requests = db.part(|db| db.requests(&signed)).await;
        let list = db.part(|db| db.write_relays(author)).await;
        let held = match bigbrotr_core::Kind(signed.kind).has_versions() {
            true => db.part(|db| db.held(&signed, at_ms)).await,
            false => Some(HashMap::new()),
        };
        let copies = {
            let requests = requests.iter().flatten();
            // those to delete and those to vanish stand together
            let requests = requests.map(|(id, at, _)| (DELETION, *at, id.as_str()));
            let here = [(signed.kind, signed.created_at, signed.id.as_str())];
            let all: BTreeSet<_> = requests.chain(here).collect();
            db.part(|db| db.copies(&all, at_ms)).await
        };
        // without the versions that the relays have, "not found" would be a guess
        let found = copies.as_ref().zip(held.as_ref());
        let relays = match found {
            Some((copies, held)) => {
                let with_copy = copies.values().flat_map(BTreeMap::keys).chain(held.keys());
                let with_copy: BTreeSet<u32> = with_copy.copied().collect();
                let list = list
                    .iter()
                    .flatten()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                db.part(|db| db.relays(&signed, insert_day, at_ms, &with_copy, &list))
                    .await
            }
            None => None,
        };
        let posts = db.part(|db| db.posts(&signed)).await;

        let mut e = Event {
            as_of: now,
            size: whole(serde_json::to_string(&signed).map_or(0, |json| json.len())),
            characters: signed
                .content
                .as_ref()
                .map(|text| whole(text.chars().count())),
            content_removed: None,
            names: BTreeMap::new(),
            copies: None,
            relays: None,
            first_seen: None,
            last_seen: None,
            relay_list: None,
            deletion_requests: requests.as_ref().map(|requests| {
                let request = |(id, created_at, reason): &Requested| Request {
                    id: id.clone(),
                    created_at: *created_at,
                    reason: reason.clone(),
                    found_on: found_on(copies.as_ref(), id),
                };
                requests.iter().map(request).collect()
            }),
            // counted by day each night, not when a reader asks
            cited_by: None,
            thread: None,
            replies: None,
            follows: None,
            versions: None,
            versions_since: versions.as_ref().map(|versions| versions.since),
            growth: None,
            relays_with_lower_limit: None,
            event: signed,
        };
        if let (Some(relays), Some((copies, held))) = (&relays, found) {
            let requests = requests.as_deref().unwrap_or_default();
            let mut all = on_relays(&e.event, relays, copies, held, requests);
            e.first_seen = seen(
                all.iter()
                    .filter_map(|on| Some((on, on.first_seen_ms?)))
                    .min_by_key(|(_, at)| *at),
            );
            e.last_seen = seen(
                all.iter()
                    .filter_map(|on| Some((on, on.last_seen_ms?)))
                    .max_by_key(|(_, at)| *at),
            );
            let twice: u64 = relays
                .iter()
                .map(|relay| relay.listed.saturating_sub(1))
                .sum();
            let is_there = |on: &&OnRelay| {
                on.in_relay_list == Some(true) && matches!(on.state, State::Found | State::IdOnly)
            };
            e.relay_list = list.as_ref().map(|list| RelayList {
                relays: whole(list.len()).saturating_sub(twice),
                found_on: whole(all.iter().filter(is_there).count()),
            });
            if list.is_none() {
                all.iter_mut().for_each(|on| on.in_relay_list = None);
            }
            e.copies = Some(all.iter().map(|on| on.state).collect());
            let mut shown = all;
            shown.retain(|on| match (&asked.relay, asked.state) {
                (Some(relay), _) => on.relay == self.shown(relay.as_str()),
                (None, Some(state)) => on.state == state,
                (None, None) => {
                    asked.every_relay || !matches!(on.state, State::NotFound | State::NotChecked)
                }
            });
            if let (Some(url), true) = (&asked.relay, shown.is_empty()) {
                return Err(ReadError::NoRelay { url: url.clone() });
            }
            shown.sort_by_key(|on| (on.first_seen_ms.is_none(), on.first_seen_ms));
            e.relays = Some(asked.page("relays", shown, None));
        }
        if let Some(versions) = versions {
            let is_asked = asked.list.as_deref() == Some("versions") || asked.start("versions") > 0;
            e.growth = (versions.total > MANY && !is_asked).then(|| growth(&versions, now));
            let shown = asked.page("versions", versions.rows, Some(versions.total));
            let characters = db.part(|db| db.characters(&e.event, &shown.rows));
            let characters = characters.await.unwrap_or_default();
            let version = |(created_at, id, tags): (u64, String, u64)| Version {
                found_on: held.as_ref().map(|held| {
                    let have = |on: &&Held| on.newest.as_ref().is_some_and(|(_, one)| *one == id);
                    whole(held.values().filter(have).count())
                }),
                characters: characters.get(&id).copied(),
                id,
                created_at,
                tags,
            };
            e.versions = Some(List {
                approximate: false,
                total: shown.total,
                first: shown.first,
                rows: shown.rows.into_iter().map(version).collect(),
                next: shown.next,
            });
        }
        if let Some((posts, total)) = posts {
            let (thread, replies) = replies(&e.event, &posts);
            e.replies = Some(if total > whole(MOST) { total } else { replies });
            e.thread = Some(asked.page("thread", thread, None));
        }
        if e.event.kind == FOLLOWS {
            e.follows = Some(self.follows(&e.event, asked, db, now).await);
        }
        let lower = Box::pin(lookup::with_lower_limit(&self.store, e.size));
        e.relays_with_lower_limit = db.part(|db| db.registry(lower)).await;
        let keys = named(&e);
        let names = db.part(|db| db.names(&keys)).await;
        e.names = names.unwrap_or_default();
        self.hide_paths(&mut e);
        Ok(e)
    }

    /// Each relay that the answer names, as this reader may see it. The event itself stays as its author signed it.
    fn hide_paths(&self, e: &mut Event) {
        let on = e.relays.iter_mut().flat_map(|list| &mut list.rows);
        let on = on.map(|on| &mut on.relay);
        let seen = [&mut e.first_seen, &mut e.last_seen];
        let seen = seen.into_iter().flatten().map(|seen| &mut seen.relay);
        let named = e.follows.iter_mut().flat_map(|list| &mut list.rows);
        let named = named.filter_map(|follow| follow.relay.as_mut());
        for url in on.chain(seen).chain(named) {
            *url = self.shown(url);
        }
    }

    async fn follows(
        &self,
        event: &Signed,
        asked: &EventAsked,
        db: Reader<'_>,
        now: u64,
    ) -> List<Follow> {
        let page = asked.page("follows", pubkeys(&event.tags), None);
        let keys: Vec<&str> = page.rows.iter().map(|(key, _)| *key).collect();
        let last = db.part(|db| db.last_events(&keys, now)).await;
        let back = db.part(|db| db.follows_back(&keys, &event.pubkey)).await;
        let follow = |(key, relay): &(&str, Option<&str>)| Follow {
            pubkey: (*key).to_owned(),
            relay: relay
                .and_then(|relay| canonical(relay).ok())
                .map(|relay| relay.as_str().to_owned()),
            last_event: last.as_ref().and_then(|last| last.get(*key).copied()),
            // one with no list here may have one elsewhere
            follows_back: back.as_ref().and_then(|back| back.get(*key).copied()),
        };
        List {
            approximate: false,
            total: page.total,
            first: page.first,
            rows: page.rows.iter().map(follow).collect(),
            next: page.next,
        }
    }
}

/// A relay that was read, that has a copy, or that the author's list names.
pub(crate) struct Relay {
    number: u32,
    url: String,
    /// When it was asked last for all events of the time of this one; 0: never.
    asked_ms: i64,
    /// How many URLs of the author's list are its own.
    listed: u64,
}

/// What a relay has of an address instead of `event`; `None`: this one, or none.
fn other_version(event: &Signed, newest: Option<&(u64, String)>) -> Option<(State, u64)> {
    let (at, id) = newest?;
    // of two with the same time the lower id is the newer one
    let of = |at: u64, id: &str| (at, std::cmp::Reverse(id.to_owned()));
    match of(*at, id).cmp(&of(event.created_at, &event.id)) {
        Ordering::Less => Some((State::OlderVersion, *at)),
        Ordering::Equal => None,
        Ordering::Greater => Some((State::NewerVersion, *at)),
    }
}

fn on_relays(
    event: &Signed,
    relays: &[Relay],
    copies: &Copies,
    held: &HashMap<u32, Held>,
    requests: &[Requested],
) -> Vec<OnRelay> {
    let has_versions = bigbrotr_core::Kind(event.kind).has_versions();
    let on_relay = |relay: &Relay| {
        let changes = |id: &str| -> &[Change] {
            let of = copies.get(id).and_then(|on| on.get(&relay.number));
            of.map_or(&[], Vec::as_slice)
        };
        let copy = Copy::of(changes(&event.id), relay.asked_ms);
        let held = held.get(&relay.number);
        let other = other_version(event, held.and_then(|held| held.newest.as_ref()));
        let request = |(id, ..): &Requested| Copy::of(changes(id), 0).first_seen_ms;
        OnRelay {
            relay: relay.url.clone(),
            state: other.map_or(copy.state, |(state, _)| state),
            first_seen_ms: copy.first_seen_ms,
            last_seen_ms: copy.last_seen_ms,
            days: None,
            in_relay_list: Some(relay.listed > 0),
            versions: has_versions.then(|| held.map_or(0, |held| held.versions)),
            has_version_of: other.map(|(_, at)| at),
            deletion_request_ms: requests.iter().filter_map(request).min(),
            older_than_all: None,
            checks: copy.checks,
        }
    };
    relays.iter().map(on_relay).collect()
}

fn seen(on: Option<(&OnRelay, i64)>) -> Option<Seen> {
    on.map(|(on, at_ms)| Seen {
        relay: on.relay.clone(),
        at_ms,
    })
}

/// The versions by month. Where only the newest of them were read, the month of the oldest is not whole and is left out.
fn growth(versions: &Versions, now: u64) -> Growth {
    let month = |at: u64| Date::from_days(i64::try_from(at / DAY).unwrap_or(0)).month_start();
    let is_cut = versions.total > whole(versions.rows.len());
    let oldest = month(versions.rows.last().map_or(now, |(at, ..)| *at));
    let first = if is_cut { oldest.next_month() } else { oldest };
    let (mut new_versions, mut tags) = (Vec::new(), Vec::new());
    let mut start = first;
    while start.days() <= month(now).days() {
        let of: Vec<u64> = versions
            .rows
            .iter()
            .filter(|(at, ..)| month(*at) == start)
            .map(|(.., tags)| *tags)
            .collect();
        new_versions.push(Some(whole(of.len())));
        tags.push(of.first().copied());
        start = start.next_month();
    }
    let since = |days: u64| now.saturating_sub(days * DAY);
    let new = |from, to| {
        let is_in = |(at, ..): &&(u64, String, u64)| (from..to).contains(at);
        whole(versions.rows.iter().filter(is_in).count())
    };
    Growth {
        first_day: first.days(),
        new_versions,
        tags,
        new_versions_30_days: new(since(30), now + 1),
        new_versions_30_days_before: new(since(60), since(30)),
        tags_30_days_ago: versions
            .rows
            .iter()
            .find(|(at, ..)| *at < since(30))
            .map(|(.., tags)| *tags),
    }
}

/// The thread of `here`, and how many of the replies to it were found.
fn replies(here: &Signed, posts: &[Post]) -> (Vec<Reply>, u64) {
    let text = here.content.as_deref().unwrap_or_default();
    let here = Post {
        id: here.id.clone(),
        pubkey: here.pubkey.clone(),
        created_at: here.created_at,
        kind: here.kind,
        tags: here.tags.clone(),
        text: text.chars().take(START).collect(),
    };
    let steps = thread::order(&here, posts);
    let below = steps.iter().skip_while(|step| step.id != here.id).skip(1);
    let found = below.filter(|step| step.is_found).count();
    let of: HashMap<&str, &Post> = posts
        .iter()
        .chain([&here])
        .map(|post| (post.id.as_str(), post))
        .collect();
    let reply = |step: &thread::Step| Reply {
        depth: step.depth,
        id: step.id.clone(),
        event: of.get(step.id.as_str()).map(|post| Written {
            pubkey: post.pubkey.clone(),
            created_at: post.created_at,
            text: post.text.clone(),
        }),
    };
    (steps.iter().map(reply).collect(), whole(found))
}

/// The pubkeys that the `p` tags name, once each, with the relay beside it.
fn pubkeys(tags: &[Vec<String>]) -> Vec<(&str, Option<&str>)> {
    let mut had = BTreeSet::new();
    let of = tags
        .iter()
        .filter(|tag| tag.first().is_some_and(|name| name == "p"));
    let of = of.filter_map(|tag| {
        let key = tag.get(1).filter(|key| is_id(key))?;
        let relay = tag.get(2).filter(|relay| !relay.is_empty());
        Some((key.as_str(), relay.map(String::as_str)))
    });
    of.filter(|(key, _)| had.insert(*key)).collect()
}

/// The pubkeys whose names a page of `e` shows.
fn named(e: &Event) -> Vec<PubKey> {
    let tagged = pubkeys(&e.event.tags).into_iter().take(NAMED);
    let tagged = tagged.map(|(key, _)| key.to_owned());
    let posts = e.thread.iter().flat_map(|thread| &thread.rows);
    let writers = posts.filter_map(|reply| Some(reply.event.as_ref()?.pubkey.clone()));
    let follows = e.follows.iter().flat_map(|follows| &follows.rows);
    let follows = follows.map(|follow| follow.pubkey.clone());
    let all = [e.event.pubkey.clone()].into_iter().chain(tagged);
    let all: BTreeSet<String> = all.chain(writers).chain(follows).collect();
    let key = |key: String| Some(PubKey(hex::decode(key).ok()?.try_into().ok()?));
    all.into_iter().filter_map(key).collect()
}
