//! The relay list (docs/spec/api.md#res-relays): every relay of the registry with the census facts of its checks of 30
//! days, the filters and the sort of the page, `matching`, and the registry `counts` with their addresses. The
//! registry is small, so the page is cut from the whole filtered list, and `matching` is exact.

use std::cmp::Ordering;
use std::collections::HashMap;

use bigbrotr_core::doc::{
    AddressCounts, Asks, Cost, Health, Link, Links, LiveSocket, Missing, MissingWord, Network,
    RegistryCounts, RelayCount, RelayCountsDoc, RelayCountsFormat, RelayItem, RelayScope as Scope,
    RelayState, RelaysBy, RelaysDoc, RelaysFormat, ScopeCounts, SelfLink, Written, software_name,
};
use bigbrotr_core::relay_state::Words;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, clock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::addresses::{self, Newest};
use super::choice::Choice;
use super::collection::Collections;
use super::cursor::RelayPlace;
use super::evidence::{self, Facts};
use super::registry::{self, Collect, Log, Registered};
use super::relay::relay_path;
use super::{Door, LookupError, Reads, cursor};
use crate::Error;
use crate::count;
pub use crate::pg::rows::relay_status::Socket;

/// The order of a list; ties go by URL (`RelayPlace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// Highest first, relays with none last.
    #[default]
    #[serde(rename = "events_30d")]
    Events30d,
    /// Highest first, relays with none last.
    Events,
    Relay,
    /// Lowest first, relays with none last.
    OpenP50Ms,
    /// Newest first, relays with none last.
    LastCheckMs,
    /// The relays reached for the largest part of the measured time first, those not measured last.
    ReachableShare,
    /// The relays that dropped the largest part of the audited ids for no known cause first, those not audited last.
    UnexplainedShare,
}

/// The filters of `GET /v1/relays` and `relay list`; an empty set and `None` filter nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayFilter {
    /// `None`: the start value (`start_scope`).
    pub scope: Option<Scope>,
    pub state: Vec<RelayState>,
    pub health: Vec<Health>,
    /// The socket state of collect (docs/spec/collect.md#backoff); a collected relay with no status row yet is
    /// `probe`, the state a relay starts in, and one that collect never asked has none.
    pub socket: Vec<Socket>,
    pub network: Vec<Network>,
    /// A NIP of `TESTED` by `tested_nips`, any other by `declared_nips`.
    pub nip: Option<u16>,
    /// The software that a relay states, or its name (`software_name`), in any case.
    pub software: Option<String>,
    /// The relays whose `access.asks` holds it.
    pub requires: Option<Asks>,
    /// The words of `writes`.
    pub writes: Vec<Written>,
    /// ISO 3166 codes, in capitals.
    pub country: Vec<String>,
    /// The one relay of this URL.
    pub url: Option<RelayUrl>,
    /// A part of the host, in any case; never of the path, which can be a credential.
    pub q: Option<String>,
    /// `None`: the start value (`start_sort`).
    pub sort: Option<Sort>,
}

/// The NIPs that the census tests (docs/spec/census.md#checks): a filter on one of them reads `tested_nips`.
const TESTED: [u16; 3] = [11, 42, 77];

/// The sort key of an item: its value under the sort (`None` for none) and the place of its URL.
type Key = (Option<i64>, RelayPlace);

impl RelayFilter {
    /// The scope of a filter that names none: what collect reads, or the whole registry where that holds no relay of the
    /// filter. So it is where collect does not run, as in an installation that only imports or only checks; for the relay
    /// of one URL; and for the states other than `active`.
    fn start_scope(&self, collect: &Collect) -> Scope {
        let is_live = collect.runs
            && self.url.is_none()
            && self.state.iter().all(|state| *state == RelayState::Active);
        if is_live {
            Scope::Collected
        } else {
            Scope::Known
        }
    }

    /// The order of a filter that names none: by the events of the last 30 days, or by those of the whole record where
    /// collect does not run, so that nothing new comes.
    fn start_sort(collect: &Collect) -> Sort {
        if collect.runs {
            Sort::Events30d
        } else {
            Sort::Events
        }
    }

    /// This filter with its start values written in it.
    pub fn started(&self, collect: &Collect) -> RelayFilter {
        RelayFilter {
            scope: self.scope.or_else(|| Some(self.start_scope(collect))),
            sort: self.sort.or_else(|| Some(Self::start_sort(collect))),
            ..self.clone()
        }
    }

    fn scope(&self) -> Scope {
        self.scope.unwrap_or_default()
    }

    fn sort(&self) -> Sort {
        self.sort.unwrap_or_default()
    }

    /// The filters that the caller gave, by the names of the API, without the two that have a start value.
    fn fields(&self) -> cursor::Fields {
        let mut f = cursor::Fields::new();
        for (name, set) in [
            ("state", words(&self.state)),
            ("health", words(&self.health)),
            ("network", words(&self.network)),
            ("country", words(&self.country)),
            ("writes", words(&self.writes)),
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
        f
    }

    fn hash(&self) -> String {
        let mut f = self.fields();
        f.insert("scope", word(&self.scope()));
        f.insert("sort", word(&self.sort()));
        cursor::hash(&f)
    }

    /// The path `path` with this filter and what `more` adds as its parameters; none where the reader sees no secret path
    /// and the filter names one.
    fn links(
        &self,
        path: &str,
        (collect, hides_paths): (&Collect, bool),
        more: impl FnOnce(Link) -> Link,
    ) -> Links {
        if hides_paths && self.url.as_ref().is_some_and(RelayUrl::secret_path) {
            return Links::default();
        }
        let mut link = Link::to(path).fields(&self.fields());
        if self.scope() != self.start_scope(collect) {
            link = link.with("scope", &token(&self.scope()));
        }
        if self.sort() != Self::start_sort(collect) {
            link = link.with("sort", &token(&self.sort()));
        }
        more(link).into()
    }

    /// Whether the item `i` of the relay `r` passes the filter. With `hides_paths` the `url` of a relay with
    /// a secret path matches nothing.
    fn matches(&self, r: &Registered, i: &RelayItem, hides_paths: bool) -> bool {
        (self.scope() == Scope::Known || i.collected)
            && any(&self.state, &i.state)
            && (self.health.is_empty() || i.health.is_some_and(|h| self.health.contains(&h)))
            && (self.socket.is_empty()
                || socket(r, i.collected).is_some_and(|s| self.socket.contains(&s)))
            && self
                .requires
                .is_none_or(|q| i.access.as_ref().is_some_and(|a| a.asks.contains(&q)))
            && (self.writes.is_empty()
                || i.writes
                    .as_ref()
                    .is_some_and(|w| self.writes.contains(&w.word)))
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
                i.software.as_ref().is_some_and(|x| {
                    [x, software_name(x)]
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(s))
                })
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
        let number = |n: Option<u64>| n.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
        let value = match self.sort() {
            Sort::Events30d => number(i.events_30d),
            Sort::Events => number(i.events.flatten()),
            Sort::Relay => None,
            Sort::OpenP50Ms => number(i.open_p50_ms),
            Sort::LastCheckMs => i.last_check_ms,
            Sort::ReachableShare => i.reach.as_ref().and_then(|r| of_share(r.reachable_share)),
            Sort::UnexplainedShare => {
                let share = i.removals.as_ref().and_then(|r| r.unexplained_share);
                share.and_then(of_share)
            }
        };
        (value, RelayPlace::of(&i.url, id))
    }

    /// The order of two keys: the value in the direction of the sort, none last, then the URL.
    fn order(&self, a: &Key, b: &Key) -> Ordering {
        let by_value = match (a.0, b.0) {
            (Some(x), Some(y)) if self.sort() == Sort::OpenP50Ms => x.cmp(&y),
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        by_value.then_with(|| a.1.cmp(&b.1))
    }
}

/// A share as a number of the same order: the bits of two shares, which are 0 or more, have the order of the shares.
fn of_share(share: f64) -> Option<i64> {
    i64::try_from(share.to_bits()).ok()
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
    let now_ms = clock::now_ms();
    let registry = registry::all(door.store, collect, now_ms, Log::LeftOut).await?;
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

/// What the items of the relays that match are for.
#[derive(Clone, Copy)]
enum For<'a> {
    /// A list, which shows them.
    Items(Option<&'a Collections>),
    /// A count, by the country of each one or not: without what only an item shows, its log and its statistics.
    Count { by_country: bool },
}

async fn matching(
    door: Door<'_>,
    collect: &Collect,
    filter: &RelayFilter,
    now_ms: i64,
    what: For<'_>,
) -> Result<Matching, LookupError> {
    let reads = Reads::of(door).await?;
    let (log, collections, has_countries) = match what {
        For::Items(collections) => (Log::Read, collections, true),
        For::Count { by_country } => (Log::LeftOut, None, by_country || !filter.country.is_empty()),
    };
    let registry = registry::all(door.store, collect, now_ms, log).await?;
    let candidates = registry::candidates(door.store).await?;
    let facts: HashMap<u32, Facts> = evidence::facts(&reads, None, now_ms)
        .await?
        .into_iter()
        .map(|f| (f.relay_url_id, f))
        .collect();
    let comparing = evidence::comparing(&reads, None, now_ms).await?;
    let countries = match has_countries {
        true => evidence::countries(&reads).await?,
        false => HashMap::new(),
    };
    let as_of_ms = reads.as_of().await?;
    let opens = opens(&registry, &facts);
    let counts = counts(collect, &registry, &opens, candidates, now_ms);
    let relays = registry
        .iter()
        .map(|r| {
            let facts = facts.get(&r.id);
            let mut i = item(r, facts, collect, collections, comparing.contains(&r.id))?;
            let address = facts.and_then(|f| f.address.0).filter(|_| i.cdn.is_none());
            i.country = address.and_then(|ip| countries.get(&ip).cloned());
            let matches = filter.matches(r, &i, door.hides_paths);
            Ok(matches.then_some((RelayId(r.id), i)))
        })
        .filter_map(Result::transpose)
        .collect::<Result<_, LookupError>>()?;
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
    let filter = &filter.started(collect);
    let hash = filter.hash();
    let links = filter.links("/v1/relays", (collect, door.hides_paths), |link| {
        link.page(limit, after)
    });
    let after: Option<Key> = after.map(|c| cursor::key(c, &hash)).transpose()?;
    let found = matching(door, collect, filter, now_ms, For::Items(collections)).await?;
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
        scope: filter.scope(),
        matching,
        counts: found.counts,
        items: items.into_iter().map(|(_, item)| item).collect(),
        next,
        plan: "relays".to_owned(),
        cost: Cost::default(),
        as_of_ms: found.as_of_ms,
        links,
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
    let filter = &filter.started(collect);
    let by_country = by == RelaysBy::Country;
    let of = For::Count { by_country };
    let found = matching(door, collect, filter, now_ms, of).await?;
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
    let of_all = addresses.next().flatten();
    let items = of
        .iter()
        .zip(addresses)
        .map(|((value, ids), a)| RelayCount {
            value: value.clone(),
            relays: count(ids.len()),
            addresses: a.map(|a| a.addresses),
            addresses_cdn: a.map(|a| a.cdn),
        });
    Ok(RelayCountsDoc {
        format: RelayCountsFormat::V1,
        by,
        scope: filter.scope(),
        items: items.collect(),
        total: count(all.len()),
        addresses: of_all.map(|a| a.addresses),
        addresses_cdn: of_all.map(|a| a.cdn),
        scopes: ScopeCounts {
            collected: found.counts.collected,
            known: found.counts.known,
        },
        as_of_ms: found.as_of_ms,
        links: filter.links(
            "/v1/relays/count",
            (collect, door.hides_paths),
            |link| match by {
                // the start value
                RelaysBy::State => link,
                by => link.with("by", &token(&by)),
            },
        ),
    })
}

/// The text of a word.
fn token<T: Serialize>(v: &T) -> String {
    word(v).as_str().unwrap_or_default().to_owned()
}

/// The newest census `open` of each relay that has one.
fn opens(registry: &[Registered], facts: &HashMap<u32, Facts>) -> Vec<Newest> {
    registry
        .iter()
        .filter_map(|r| {
            let f = facts.get(&r.id)?;
            let (ip, cdn) = f.address.clone();
            Some(Newest {
                relay_url_id: r.id,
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
    let of = |i: usize| addresses.get(i).copied().flatten();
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
            collected: of(0).map(|a| a.addresses),
            collected_cdn: of(0).map(|a| a.cdn),
            known: of(1).map(|a| a.addresses),
            known_cdn: of(1).map(|a| a.cdn),
        },
    }
}

/// The socket state that the list shows: that of the row of collect, else `probe` for a relay that collect is to ask.
fn socket(r: &Registered, collected: bool) -> Option<Socket> {
    r.socket.or(collected.then_some(Socket::Probe))
}

/// The item of one relay. The fields of the statistics are those of `collections`, `null` with none of them; those of the
/// record are `null` with `not_collected` in `missing` for a relay that is not collected. `country` is for the caller to
/// fill. `compares`: it is one of `evidence::comparing`.
fn item(
    r: &Registered,
    facts: Option<&Facts>,
    collect: &Collect,
    collections: Option<&Collections>,
    compares: bool,
) -> Result<RelayItem, LookupError> {
    let collected = r.is_collected(collect);
    let choice = Choice::of(r, facts, collected, collections)?;
    let mut missing = Vec::new();
    if r.health.is_none() {
        missing.push(("health".to_owned(), MissingWord::NotMeasured));
    }
    missing.extend(choice.missing);
    if !collected {
        let of_record = ["events_30d", "seen_on_no_other", "removals", "history"];
        missing.extend(of_record.map(|k| (k.to_owned(), MissingWord::NotCollected)));
    }
    let socket = socket(r, collected);
    let stated = choice.stated;
    let mut item = RelayItem {
        url: r.url.clone(),
        network: r.network,
        state: r.state,
        state_reason: r.state_reason.clone(),
        health: r.health,
        not_asked: r.not_asked,
        down_since_ms: r
            .silent_since_ms
            .filter(|_| r.health == Some(Health::Down) || r.state == RelayState::Dormant),
        failing: facts
            .and_then(Facts::failing)
            .filter(|_| r.health == Some(Health::Up)),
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
        software: stated.as_ref().and_then(|s| s.software.clone()),
        version: stated.as_ref().and_then(|s| s.version.clone()),
        declared_nips: stated.and_then(|s| s.declared_nips),
        tested_nips: evidence::tested_nips(facts, compares),
        access: choice.access,
        writes: choice.writes,
        keeps: choice.keeps,
        declared_by: choice.declared_by,
        dm_without_auth: choice.dm_without_auth,
        open_p50_ms: facts.and_then(Facts::open_p50_ms),
        last_check_ms: facts.and_then(|f| f.last_ms),
        last_check_reason: facts.and_then(Facts::last_check_reason),
        country: None,
        cdn: facts.map(|f| f.address.1.clone()).filter(|c| !c.is_empty()),
        events_30d: None,
        events: None,
        seen_on_no_other: None,
        removals: None,
        history: None,
        reach: choice.reach,
        missing: Missing(missing),
        links: Some(SelfLink {
            self_: relay_path(&r.url),
        }),
    };
    if let Some(collections) = collections {
        match collections.events(r.id) {
            None => {}
            // the statistics count an address of a relay under the relay
            Some(_) if r.state == RelayState::Alias => item.events = Some(None),
            Some(Ok(events)) => item.events = Some(Some(events)),
            Some(Err(word)) => {
                item.events = Some(None);
                item.missing.0.push(("events".to_owned(), word));
            }
        }
        if collected {
            collections.fill(&mut item, r.id);
        }
    }
    let no_reach = choice.no_reach.map(|word| ("reach".to_owned(), word));
    item.missing.0.extend(no_reach);
    Ok(item)
}
