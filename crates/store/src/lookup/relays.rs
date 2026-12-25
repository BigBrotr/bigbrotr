//! The relay list (docs/spec/api.md#res-relays): every relay of the registry with the census facts of its checks of 30
//! days, the filters and the sort of the page, `matching`, and the registry `counts` with their addresses. The
//! registry is small, so the page is cut from the whole filtered list, and `matching` is exact.

use std::cmp::Ordering;
use std::collections::HashMap;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{
    AddressCounts, Cost, Health, LiveSocket, Missing, MissingWord, Network, RegistryCounts,
    RelayCount, RelayCountsDoc, RelayCountsFormat, RelayItem, RelayScope as Scope, RelayState,
    RelaysBy, RelaysDoc, RelaysFormat, ScopeCounts, SelfLink,
};
use bigbrotr_core::relay_state::Words;
use bigbrotr_core::url::{RelayUrl, canonical};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::addresses::{self, Newest};
use super::collection::Collections;
use super::cursor::RelayPlace;
use super::evidence::{self, Facts, Rows};
use super::registry::{self, Collect, Registered};
use super::relay::{self, relay_path};
use super::{Door, LookupError, Reads, cursor};
use crate::Error;
use crate::count;
use crate::pg::rows::relay_status::Socket;

/// The order of a list; ties go by URL (`RelayPlace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// Highest first, relays with none last.
    #[default]
    #[serde(rename = "events_30d")]
    Events30d,
    Relay,
    /// Lowest first, relays with none last.
    OpenP50Ms,
    /// Newest first, relays with none last.
    LastCheckMs,
    /// The relays reached for the largest part of the measured time first, those not measured last.
    ReachableShare,
}

/// What a relay asks of a client before it serves (`requires`, docs/spec/api.md#res-relays).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Requires {
    /// Collect saw the relay refuse an anonymous read (`relay_status.auth_required`).
    Auth,
    /// The relay asks for a payment: its NIP-11 document says so (`RelayFilter::of_the_document`).
    Payment,
}

/// The filters of `GET /v1/relays` and `relay list`; an empty set and `None` filter nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayFilter {
    pub scope: Scope,
    pub state: Vec<RelayState>,
    pub health: Vec<Health>,
    /// The socket state of collect (docs/spec/collect.md#backoff); a collected relay with no status row yet is
    /// `probe`, the state a relay starts in, and one that collect never asked has none.
    pub socket: Vec<Socket>,
    pub network: Vec<Network>,
    /// A NIP of `TESTED` by `tested_nips`, any other by `declared_nips`.
    pub nip: Option<u16>,
    pub software: Option<String>,
    pub requires: Option<Requires>,
    /// ISO 3166 codes, in capitals.
    pub country: Vec<String>,
    /// The one relay of this URL.
    pub url: Option<RelayUrl>,
    /// A part of the host, in any case; never of the path, which can be a credential.
    pub q: Option<String>,
    pub sort: Sort,
}

/// The NIPs that the census tests (docs/spec/census.md#checks): a filter on one of them reads `tested_nips`.
const TESTED: [u16; 3] = [11, 42, 77];

/// The most relays in one read of `live` rows: a key takes at most 24 bytes of the statement, whose text the engine
/// takes up to 262,144 bytes (`max_query_size`).
const LIVE_RELAYS: usize = 8_000;

/// The sort key of an item: its value under the sort (`None` for none) and the place of its URL.
type Key = (Option<i64>, RelayPlace);

impl RelayFilter {
    /// The filters of this one that ask what a relay states in its NIP-11 document. A `RelayItem` has nothing of that
    /// document, so no relay matches one of them, and a list of none would say something false.
    pub fn of_the_document(&self) -> Vec<&'static str> {
        [
            ("nip", self.nip.is_some_and(|n| !TESTED.contains(&n))),
            ("software", self.software.is_some()),
            ("requires", self.requires == Some(Requires::Payment)),
        ]
        .into_iter()
        .filter_map(|(name, is_set)| is_set.then_some(name))
        .collect()
    }

    fn hash(&self) -> String {
        let mut f = cursor::Fields::new();
        f.insert("scope", word(&self.scope));
        f.insert("sort", word(&self.sort));
        for (name, set) in [
            ("state", words(&self.state)),
            ("health", words(&self.health)),
            ("network", words(&self.network)),
            ("country", words(&self.country)),
        ] {
            if !set.is_empty() {
                f.insert(name, set.into());
            }
        }
        if let Some(n) = self.nip {
            f.insert("nip", n.into());
        }
        let mut socket: Vec<&str> = self.socket.iter().map(|s| s.as_str()).collect();
        socket.sort_unstable();
        socket.dedup();
        if !socket.is_empty() {
            f.insert("socket", socket.into());
        }
        if let Some(s) = &self.software {
            f.insert("software", s.as_str().into());
        }
        if let Some(r) = self.requires {
            f.insert("requires", word(&r));
        }
        if let Some(url) = &self.url {
            f.insert("relay", url.as_str().into());
        }
        if let Some(q) = &self.q {
            f.insert("q", q.as_str().into());
        }
        cursor::hash(&f)
    }

    /// Whether the item `i` of the relay `r` passes the filter. With `hides_paths` the `url` of a relay with
    /// a secret path matches nothing.
    fn matches(&self, r: &Registered, i: &RelayItem, hides_paths: bool) -> bool {
        (self.scope == Scope::Known || i.collected)
            && any(&self.state, &i.state)
            && (self.health.is_empty() || i.health.is_some_and(|h| self.health.contains(&h)))
            && (self.socket.is_empty()
                || socket(r, i.collected).is_some_and(|s| self.socket.contains(&s)))
            && self
                .requires
                .is_none_or(|q| q == Requires::Auth && r.auth_required)
            && any(&self.network, &i.network)
            && (self.country.is_empty()
                || i.country.as_ref().is_some_and(|c| self.country.contains(c)))
            && self.nip.is_none_or(|n| {
                if TESTED.contains(&n) {
                    i.tested_nips.contains(&n)
                } else {
                    i.declared_nips.as_ref().is_some_and(|d| d.contains(&n))
                }
            })
            && self.software.as_ref().is_none_or(|s| {
                i.software
                    .as_ref()
                    .is_some_and(|x| x.eq_ignore_ascii_case(s))
            })
            && self
                .url
                .as_ref()
                .is_none_or(|url| url.as_str() == i.url && !(hides_paths && url.secret_path()))
            && self
                .q
                .as_ref()
                .is_none_or(|q| r.host.1.contains(&q.to_lowercase()))
    }

    fn key(&self, id: u32, i: &RelayItem) -> Key {
        let value = match self.sort {
            Sort::Events30d => i.events_30d.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
            Sort::Relay => None,
            Sort::OpenP50Ms => i.open_p50_ms.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
            Sort::LastCheckMs => i.last_check_ms,
            // the bits of two shares, which are 0 or more, have the order of the shares
            Sort::ReachableShare => i
                .reach
                .as_ref()
                .and_then(|reach| i64::try_from(reach.reachable_share.to_bits()).ok()),
        };
        (value, RelayPlace::of(&i.url, id))
    }

    /// The order of two keys: the value in the direction of the sort, none last, then the URL.
    fn order(&self, a: &Key, b: &Key) -> Ordering {
        let by_value = match (a.0, b.0) {
            (Some(x), Some(y)) if self.sort == Sort::OpenP50Ms => x.cmp(&y),
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        by_value.then_with(|| a.1.cmp(&b.1))
    }
}

/// A word as serde writes it.
fn word<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// A set of words in their order: the hash of a filter does not hang on the order the caller gave them in.
fn words<T: Serialize>(set: &[T]) -> Vec<serde_json::Value> {
    let mut w: Vec<serde_json::Value> = set.iter().map(word).collect();
    w.sort_by_key(ToString::to_string);
    w.dedup();
    w
}

/// An empty set holds every value.
fn any<T: PartialEq>(set: &[T], v: &T) -> bool {
    set.is_empty() || set.contains(v)
}

/// The collected relays whose URL is no secret (docs/spec/census.md#url-rules, R11), by URL.
pub async fn collected_relays(door: Door<'_>, collect: &Collect) -> Result<Vec<RelayUrl>, Error> {
    let registry = registry::all(door.store).await?;
    let mut relays: Vec<RelayUrl> = registry
        .iter()
        .filter(|r| r.is_collected(collect))
        .filter_map(|r| canonical(&r.url).ok())
        .filter(|url| !url.secret_path())
        .collect();
    relays.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok(relays)
}

/// The registry with what the checks say of it, and the relays that match a filter.
struct Matching {
    /// The numbers and the items, in the order of the registry.
    relays: Vec<(RelayId, RelayItem)>,
    counts: RegistryCounts,
    /// The newest address of every relay of the registry.
    opens: Vec<Newest>,
    as_of_ms: i64,
}

async fn matching(
    door: Door<'_>,
    collect: &Collect,
    filter: &RelayFilter,
    now_ms: i64,
    collections: Option<&Collections>,
) -> Result<Matching, LookupError> {
    let reads = Reads::of(door).await?;
    let registry = registry::all(door.store).await?;
    let candidates = registry::candidates(door.store).await?;
    let mut active_on: HashMap<u32, u64> = HashMap::new();
    for r in registry.iter().filter(|r| r.state == RelayState::Active) {
        *active_on.entry(r.host.0).or_default() += 1;
    }
    let host_s = |r: &Registered| {
        let active = active_on.get(&r.host.0).copied().unwrap_or(0);
        collect.host_plan(&r.host.1, active).interval_s
    };
    let facts = facts(&reads, &registry, host_s, now_ms).await?;
    let countries = evidence::countries(&reads).await?;
    let as_of_ms = reads.as_of().await?;
    let opens = opens(&registry, &facts);
    let counts = counts(collect, &registry, &opens, candidates, now_ms);
    let relays = registry
        .iter()
        .filter_map(|r| {
            let facts = facts.get(&r.id);
            let health = relay::health(r, facts, host_s(r), now_ms);
            let mut i = item(r, health, facts, collect, collections);
            let address = facts.and_then(|f| f.address.0).filter(|_| i.cdn.is_none());
            i.country = address.and_then(|ip| countries.get(&ip).cloned());
            let matches = filter.matches(r, &i, door.hides_paths);
            matches.then_some((RelayId(r.id), i))
        })
        .collect();
    Ok(Matching {
        relays,
        counts,
        opens,
        as_of_ms,
    })
}

/// The page of `filter` at `now_ms`: at most `limit` items, at least 1, after the item of the cursor `after`. The fields
/// of the record come from `collections`, before the filter, the sort and the cut.
pub(super) async fn relays(
    door: Door<'_>,
    collect: &Collect,
    filter: &RelayFilter,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
    collections: Option<&Collections>,
) -> Result<RelaysDoc, LookupError> {
    let limit = limit.max(1);
    let hash = filter.hash();
    let after: Option<Key> = after.map(|c| cursor::key(c, &hash)).transpose()?;
    let found = matching(door, collect, filter, now_ms, collections).await?;
    let matching = count(found.relays.len());
    let mut items: Vec<(Key, RelayItem)> = found
        .relays
        .into_iter()
        .map(|(id, i)| (filter.key(id.0, &i), i))
        .collect();
    items.sort_by(|(a, _), (b, _)| filter.order(a, b));
    if let Some(after) = &after {
        items.retain(|(key, _)| filter.order(key, after) == Ordering::Greater);
    }
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next = items.last().filter(|_| has_more);
    let next = next.map(|(key, _)| cursor::next(key, &hash));
    Ok(RelaysDoc {
        format: RelaysFormat::V1,
        matching,
        counts: found.counts,
        items: items.into_iter().map(|(_, item)| item).collect(),
        next,
        plan: "relays".to_owned(),
        cost: Cost::default(),
        as_of_ms: found.as_of_ms,
    })
}

/// The relays of `filter` at `now_ms` per value of `by`, each value with the distinct addresses of its relays.
pub(super) async fn relay_counts(
    door: Door<'_>,
    collect: &Collect,
    filter: &RelayFilter,
    by: RelaysBy,
    now_ms: i64,
) -> Result<RelayCountsDoc, LookupError> {
    let found = matching(door, collect, filter, now_ms, None).await?;
    let mut of: HashMap<Option<String>, Vec<RelayId>> = HashMap::new();
    for (id, i) in &found.relays {
        let value = match by {
            RelaysBy::State => Some(token(&i.state)),
            RelaysBy::Health => i.health.as_ref().map(token),
            RelaysBy::Network => Some(token(&i.network)),
            RelaysBy::Country if i.cdn.is_some() => Some("cdn".to_owned()),
            RelaysBy::Country => i.country.clone(),
        };
        of.entry(value).or_default().push(*id);
    }
    let mut of: Vec<(Option<String>, Vec<RelayId>)> = of.into_iter().collect();
    of.sort_by(|(a, x), (b, y)| {
        let null_last = a.is_none().cmp(&b.is_none());
        null_last.then(y.len().cmp(&x.len())).then(a.cmp(b))
    });
    let all: Vec<RelayId> = found.relays.iter().map(|(id, _)| *id).collect();
    let sets: Vec<&[RelayId]> = std::iter::once(all.as_slice())
        .chain(of.iter().map(|(_, ids)| ids.as_slice()))
        .collect();
    let mut addresses = addresses::counts(&found.opens, &sets).into_iter();
    let of_all = addresses.next().unwrap_or_default();
    let items = of
        .iter()
        .zip(addresses)
        .map(|((value, ids), a)| RelayCount {
            value: value.clone(),
            relays: count(ids.len()),
            addresses: a.addresses,
            addresses_cdn: a.cdn,
        });
    Ok(RelayCountsDoc {
        format: RelayCountsFormat::V1,
        by,
        scope: filter.scope,
        items: items.collect(),
        total: count(all.len()),
        addresses: of_all.addresses,
        addresses_cdn: of_all.cdn,
        scopes: ScopeCounts {
            collected: found.counts.collected,
            known: found.counts.known,
        },
        as_of_ms: found.as_of_ms,
    })
}

/// The text of a word.
fn token<T: Serialize>(v: &T) -> String {
    word(v).as_str().unwrap_or_default().to_owned()
}

/// The facts of the relays by relay id, with the `live` rows of those whose health hangs on them. `host_s`: the interval
/// of the host of a relay.
async fn facts(
    reads: &Reads<'_>,
    registry: &[Registered],
    host_s: impl Fn(&Registered) -> u32,
    now_ms: i64,
) -> Result<HashMap<u32, Facts>, LookupError> {
    let mut facts: HashMap<u32, Facts> = evidence::facts(reads, &Rows::List, now_ms)
        .await?
        .into_iter()
        .map(|f| (f.relay, f))
        .collect();
    let (relays, from): (Vec<(u32, u32)>, Vec<i64>) = registry
        .iter()
        .filter_map(|r| {
            let from = relay::live_from(r, facts.get(&r.id), host_s(r), now_ms)?;
            Some(((r.id, r.host.0), from))
        })
        .unzip();
    let from_ms = from.into_iter().min().unwrap_or(now_ms);
    for relays in relays.chunks(LIVE_RELAYS) {
        for f in evidence::facts(reads, &Rows::Live(relays, from_ms), now_ms).await? {
            facts
                .entry(f.relay)
                .and_modify(|of_checks| of_checks.live_ms = f.live_ms)
                .or_insert(f);
        }
    }
    Ok(facts)
}

/// The newest census `open` of each relay that has one.
fn opens(registry: &[Registered], facts: &HashMap<u32, Facts>) -> Vec<Newest> {
    registry
        .iter()
        .filter_map(|r| {
            let f = facts.get(&r.id)?;
            let (ip, cdn) = f.address.clone();
            Some(Newest {
                relay: r.id,
                at_ms: f.open_ms?,
                ip,
                cdn,
                overlay: r.network != Network::Clearnet,
                name: r.host.1.clone(),
            })
        })
        .collect()
}

/// The registry totals, whatever the filter, with the addresses of the collected and of the known relays.
fn counts(
    collect: &Collect,
    registry: &[Registered],
    opens: &[Newest],
    candidates: u64,
    now_ms: i64,
) -> RegistryCounts {
    let collected: Vec<&Registered> = registry
        .iter()
        .filter(|r| r.is_collected(collect))
        .collect();
    let sets: [Vec<RelayId>; 2] = [
        collected.iter().map(|r| RelayId(r.id)).collect(),
        registry.iter().map(|r| RelayId(r.id)).collect(),
    ];
    let addresses = addresses::counts(opens, &sets);
    let of = |i: usize| addresses.get(i).copied().unwrap_or_default();
    let (mut paused, mut refusing) = (0, 0);
    for r in &collected {
        match r.words(false, false, now_ms) {
            Some(Words::Paused) => paused += 1,
            Some(_) => refusing += 1,
            None => {}
        }
    }
    RegistryCounts {
        collected: count(collected.len()),
        known: count(registry.len()),
        paused,
        refusing,
        candidates,
        aliases: count(
            registry
                .iter()
                .filter(|r| r.state == RelayState::Alias)
                .count(),
        ),
        addresses: AddressCounts {
            collected: of(0).addresses,
            collected_cdn: of(0).cdn,
            known: of(1).addresses,
            known_cdn: of(1).cdn,
        },
    }
}

/// The socket state that the list shows: that of the row of collect, else `probe` for a relay that collect is to ask.
fn socket(r: &Registered, collected: bool) -> Option<Socket> {
    r.socket.or(collected.then_some(Socket::Probe))
}

/// The item of one relay, with the `health` that the list shows. The fields of the record are those of `collections`,
/// `null` with none of them, and for a relay that is not collected `null` with `not_collected` in `missing`; `reach`
/// comes from there too, for every relay that the census measures; those of v0.5 (`removals`, NIP-11) are `null`, and
/// `country` is for the caller to fill.
fn item(
    r: &Registered,
    health: Option<Health>,
    facts: Option<&Facts>,
    collect: &Collect,
    collections: Option<&Collections>,
) -> RelayItem {
    let collected = r.is_collected(collect);
    let of_census = health
        .is_none()
        .then_some(("health", MissingWord::NotMeasured));
    let of_record = ["events_30d", "seen_on_no_other", "removals", "history"];
    let of_record = of_record.map(|k| (k, MissingWord::NotCollected));
    let of_record = of_record.into_iter().filter(|_| !collected);
    let missing = of_census.into_iter().chain(of_record);
    let missing = missing.map(|(k, word)| (k.to_owned(), word)).collect();
    let socket = socket(r, collected);
    let mut item = RelayItem {
        url: r.url.clone(),
        network: r.network,
        state: r.state,
        state_reason: r.state_reason.clone(),
        health,
        down_since_ms: r.silent_since_ms.filter(|_| health == Some(Health::Down)),
        failing: facts
            .and_then(Facts::failing)
            .filter(|_| health == Some(Health::Up)),
        collected,
        live: socket.map(|socket| LiveSocket {
            socket: socket.as_str().to_owned(),
            attempts: u32::try_from(r.attempts).unwrap_or(0),
            next_attempt_ms: r
                .next_attempt_ms
                .or(r.refused_until_ms.filter(|_| socket == Socket::Refused)),
            last_error: r.last_error.clone(),
            refused_since_ms: r.refused_since_ms,
        }),
        class: r.class,
        software: None,
        version: None,
        declared_nips: None,
        tested_nips: evidence::tested_nips(facts, r.class),
        open_p50_ms: facts.and_then(Facts::open_p50_ms),
        last_check_ms: facts.and_then(|f| f.last_ms),
        last_check_reason: facts.and_then(Facts::last_check_reason),
        country: None,
        cdn: facts.map(|f| f.address.1.clone()).filter(|c| !c.is_empty()),
        events_30d: None,
        seen_on_no_other: None,
        removals: None,
        history: None,
        reach: None,
        missing: Missing(missing),
        links: Some(SelfLink {
            self_: relay_path(&r.url),
        }),
    };
    if let Some(collections) = collections.filter(|_| collected) {
        collections.fill(&mut item, r.id);
    }
    if let Some(collections) = collections {
        collections.fill_reach(&mut item, r.id);
    }
    item
}
