//! `bigbrotr.status.census/1` (docs/spec/census.md#reading, docs/spec/cli.md#status): the census loop, the registry
//! counts by state, health and network, the addresses of the latest `open` of the `active` and the `dormant` relays,
//! the vantage, the canary, over 24 h discovery, the life cycle and the write probe, and publication. And the fields
//! of the census in `bigbrotr.status/1` (`role_fields`), which the role keeps in its `role_status` row.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{CensusRelays, Health, Network, RelayState, Vantage, Verdict};
use bigbrotr_core::pace::{self, OPEN_READ_S, OwnHosts};
use bigbrotr_core::url::{self, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_store::Store;
use bigbrotr_store::census::day::{Life, Writes};
use bigbrotr_store::census::{CensusStatus, RelayCount};
use bigbrotr_store::census_reads::CensusRelay;
use bigbrotr_store::lookup::{
    AddressCount, LimitedCount, LookupError, Relays, address_counts, limited_rounds,
};
use bigbrotr_store::pg::rows::own_events::{Counts, RelaySends};
use bigbrotr_store::pg::rows::relay_status::Socket;
use bigbrotr_store::writer::Families;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::canary::{Pool, Pools};
use crate::checks::{active_on, system_time};
use crate::cycle::SLICE_MS;
use crate::installation::Installation;
use crate::nip66::announced;

const DAY: Duration = Duration::from_secs(86_400);
/// The days of `no_relay_30d`, the day of the read included.
const NO_RELAY_DAYS: u32 = 30;
/// The networks in the order of the document (docs/spec/census.md#networks).
const NETWORKS: [Network; 4] = [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki];

/// The distinct addresses of the newest census `open` of the `active` and of the `dormant` relays, the CDN addresses
/// apart (`lookup::address_counts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Addresses {
    pub active: AddressCount,
    pub dormant: AddressCount,
}

/// What the file of this installation turns on (docs/spec/config.md#census).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outward {
    /// `[census] write_probe`.
    pub probe: bool,
    /// `[census.publish] enabled`.
    pub publish: bool,
    /// collect runs: some kind is not `skip` (docs/spec/census.md#host-part).
    pub collects: bool,
    /// The hosts of the user, which hold their relays to no part (docs/spec/collect.md#own-hosts).
    pub own_hosts: OwnHosts,
}

/// What `status census` reads beside `Store::census_status`, which `health census` reads too, every few seconds. The
/// counts of 24 h are those from exactly 24 h before the read on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Beside {
    pub addresses: Addresses,
    /// The `limited` rounds of the `active` relays in 24 h.
    pub limited: LimitedCount,
    /// The canary pool at the end of the newest stored round, or now before the first.
    pub canary: Pool,
    /// The median open of 24 h of the `active` and `dormant` relays of each of `NETWORKS`; `None`: no `ok` open.
    pub open_p50: [Option<u32>; NETWORKS.len()],
    pub life: Life,
    /// The URLs found to be no relay in 30 days, by reason.
    pub no_relay: Vec<(String, u64)>,
    /// `None` when the probe is off, also with rows of a time when it was on.
    pub writes: Option<Writes>,
    /// `None` when publication is off, also with events of a time when it was on.
    pub own_events: Option<Counts>,
    /// The `active` relays that publication says nothing of (`not_announced`); `None` when it is off.
    pub not_announced: Option<u64>,
    /// Empty when publication is off.
    pub own_sends: Vec<RelaySends>,
}

/// Reads the `Beside` of the document of `s` at `as_of_ms`: the relays of `Store::census_relays` by state and by
/// network, then `checks`, the state log and what `outward` has on. `pools` are those of the census (`[census]
/// canary`, the seed list of its release), so the pool is the one that its probe had. `measured` is the list of
/// `[collect] relays`.
pub async fn beside(
    store: &Store,
    s: &CensusStatus,
    pools: &mut Pools,
    (outward, measured): (&Outward, &Relays),
    as_of_ms: i64,
) -> Result<Beside, LookupError> {
    let registry = store.census_relays().await?.relays;
    let of = |state| {
        let of = registry.iter().filter(move |r| r.state == state);
        of.map(|r| r.id)
    };
    let sets: [Vec<RelayId>; 2] = [
        of(RelayState::Active).collect(),
        of(RelayState::Dormant).collect(),
    ];
    let counts = address_counts(store, &sets).await?;
    let limited = limited_rounds(store, &of(RelayState::Active).collect(), as_of_ms).await?;
    let ended = s.newest_round.as_ref().map(|r| r.row.finished_ms);
    let of = Installation::read(store).await?;
    let canary = pools
        .at(store, &registry, of, ended.unwrap_or(as_of_ms))
        .await?;
    let now = system_time(as_of_ms);
    let since = now - DAY;
    let sets = NETWORKS.map(|n| {
        let of = registry.iter().filter(|r| Network::from(r.network) == n);
        of.map(|r| r.id).collect::<Vec<RelayId>>()
    });
    let open_p50 = store.open_p50_since(&sets, since).await?;
    let writes = match outward.probe {
        true => Some(store.writes_since(since).await?),
        false => None,
    };
    let (own_events, not_announced) = match outward.publish {
        true => {
            let silent = not_announced(store, &registry, (outward, measured), now).await?;
            (Some(store.own_events(now).await?), Some(silent))
        }
        false => (None, None),
    };
    let own_sends = match outward.publish {
        true => store.own_sends(now).await?,
        false => Vec::new(),
    };
    Ok(Beside {
        addresses: Addresses {
            active: counts.first().copied().flatten().unwrap_or_default(),
            dormant: counts.get(1).copied().flatten().unwrap_or_default(),
        },
        limited,
        canary,
        // One of each set.
        open_p50: open_p50.try_into().unwrap_or_default(),
        life: store.life_since(since).await?,
        no_relay: store
            .no_relay_since(now - DAY * (NO_RELAY_DAYS - 1))
            .await?,
        writes,
        own_events,
        not_announced,
        own_sends,
    })
}

/// The `active` relays that `measured` does not hold, which no role asks, and those that are checked too rarely to be
/// announced and have no live socket of collect that would carry their event (`nip66::announced`): of these no event
/// says whether they are up.
async fn not_announced(
    store: &Store,
    registry: &[CensusRelay],
    (outward, measured): (&Outward, &Relays),
    now: SystemTime,
) -> Result<u64, bigbrotr_store::Error> {
    // With every kind at `skip` the socket states of the rows are those of an earlier file.
    let collects = outward.collects && store.collect_runs(now).await?;
    let connected = match collects {
        true => store.connected_relays().await?,
        false => HashSet::new(),
    };
    let on = active_on(registry);
    let part = pace::host_part(outward.collects);
    let listed = measured.urls().map(HashSet::<&str>::from_iter);
    let active = registry.iter().filter(|r| r.state == RelayState::Active);
    let silent = active.filter(|r| {
        if listed.as_ref().is_some_and(|l| !l.contains(r.url.as_str())) {
            return true;
        }
        let relays = on.get(&r.host).copied().unwrap_or(1);
        let interval_s = outward
            .own_hosts
            .plan(r.url.host(), relays, part)
            .interval_s;
        let socket = connected.contains(&r.id).then_some(Socket::Connected);
        !announced(Duration::from_secs(interval_s.into()), socket, collects)
    });
    Ok(silent.map(|_| 1).sum())
}

/// Reads the fields that the census keeps for `roles.census` of `bigbrotr.status/1` (docs/spec/api.md#res-status):
/// the time of the newest check and the end of the newest round as given (`CensusStatus`), the offset of the clock
/// (`Net::clock_offset_s`), and the addresses of the `active` relays of the registry that `measured` holds, on `networks`
/// (`lookup::address_counts`). The counts by health are of the time of the reader (`Coordination::relay_words`).
pub async fn role_fields(
    store: &Store,
    (measured, networks): (&Relays, &[url::Network]),
    (last_check_ms, last_round_ms): (Option<i64>, Option<i64>),
    clock_offset_s: Option<i64>,
) -> Result<Map<String, Value>, bigbrotr_store::Error> {
    let registry = store.census_relays().await?.relays;
    let listed = measured.urls().map(HashSet::<&str>::from_iter);
    let active: Vec<RelayId> = registry
        .iter()
        .filter(|r| r.state == RelayState::Active)
        .filter(|r| listed.as_ref().is_none_or(|l| l.contains(r.url.as_str())))
        .filter(|r| networks.contains(&r.url.network()))
        .map(|r| r.id)
        .collect();
    let on = address_counts(store, &[active])
        .await?
        .first()
        .copied()
        .flatten();
    let whole = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
    let relays = CensusRelays {
        addresses: on.map(|on| whole(on.addresses)),
        addresses_cdn: on.map(|on| whole(on.cdn)),
        ..CensusRelays::default()
    };
    Ok(Map::from_iter([
        ("last_check_ms".to_owned(), json!(last_check_ms)),
        ("last_round_ms".to_owned(), json!(last_round_ms)),
        ("clock_offset_s".to_owned(), json!(clock_offset_s)),
        ("relays".to_owned(), json!(relays)),
    ]))
}

/// The document of `status census` from the rows of `Store::census_status` and what is read beside them, at `as_of_ms`.
pub fn document(
    s: &CensusStatus,
    beside: &Beside,
    measures: bool,
    verdict: Option<Verdict>,
    as_of_ms: i64,
) -> CensusStatusDoc {
    let Beside {
        addresses,
        limited,
        canary,
        open_p50,
        life,
        no_relay,
        writes,
        own_events,
        not_announced,
        own_sends,
    } = beside;
    let sum = |alias: bool| {
        s.relays
            .iter()
            .filter(|c| (c.state == RelayState::Alias) == alias)
            .map(|c| c.relays)
            .sum()
    };
    let newest = s.newest_round.as_ref();
    CensusStatusDoc {
        format: CensusStatusFormat::V1,
        ok: s.holder.is_some(),
        measures,
        as_of_ms,
        verdict,
        running_since_ms: s.holder.and_then(|h| h.started).map(unix_ms),
        round: newest.map(|r| RoundItem {
            number: r.number,
            started_ms: r.row.started_ms,
            finished_ms: r.row.finished_ms,
            status: if r.row.unknown {
                RoundStatus::Unknown
            } else {
                RoundStatus::Ok
            },
        }),
        round_s: SLICE_MS.unsigned_abs() / 1_000,
        open_read_s: u64::from(OPEN_READ_S),
        last_check_ms: s.last_check_ms,
        registry: Registry {
            relays: sum(false),
            candidates: s.candidates_waiting,
            expired: s.candidates_expired,
            aliases: sum(true),
        },
        relays: s
            .relays
            .chunk_by(|a, b| (a.state, a.health) == (b.state, b.health))
            .filter_map(|of| {
                let RelayCount { state, health, .. } = *of.first()?;
                Some(StateHealth {
                    state,
                    health,
                    relays: of.iter().map(|c| c.relays).sum(),
                })
            })
            .collect(),
        active: Active {
            addresses: addresses.active.addresses,
            addresses_cdn: addresses.active.cdn,
            refusing: s.relays.iter().map(|c| c.refusing).sum(),
            paused: s.relays.iter().map(|c| c.paused).sum(),
            limited_rounds_24h: limited.rounds,
            limited_relays_24h: limited.relays,
        },
        dormant: Dormant {
            addresses: addresses.dormant.addresses,
            addresses_cdn: addresses.dormant.cdn,
            refused: s.dormant_refused,
        },
        networks: NETWORKS
            .into_iter()
            .zip(open_p50)
            .filter_map(|(network, open_p50_ms)| {
                let of = |state| {
                    let of = s.relays.iter().filter(move |c| c.network == network);
                    of.filter(move |c| c.state == state)
                };
                let relays = |state| of(state).map(|c| c.relays).sum::<u64>();
                // No count of a word where the census measures none of the relays.
                let mut words = of(RelayState::Active).map(|c| c.health).peekable();
                let measured = words.peek().is_none() || words.any(|word| word.is_some());
                let active = |health| {
                    let with = of(RelayState::Active).filter(|c| c.health == Some(health));
                    measured.then(|| with.map(|c| c.relays).sum())
                };
                let dormant = relays(RelayState::Dormant);
                let some = relays(RelayState::Active) + dormant + relays(RelayState::Blocked);
                (some > 0).then(|| NetworkRelays {
                    network,
                    up: active(Health::Up),
                    down: active(Health::Down),
                    unknown: active(Health::Unknown),
                    refusing: of(RelayState::Active).map(|c| c.refusing).sum(),
                    dormant,
                    open_p50_ms: *open_p50_ms,
                })
            })
            .collect(),
        vantage: Vantage {
            families: match newest.and_then(|r| r.row.families) {
                None => Vec::new(),
                Some(Families::V4) => vec!["v4".to_owned()],
                Some(Families::V6) => vec!["v6".to_owned()],
                Some(Families::V4V6) => vec!["v4".to_owned(), "v6".to_owned()],
            },
            geohash: newest
                .map(|r| r.row.vantage.clone())
                .filter(|g| !g.is_empty()),
            asn: newest.and_then(|r| r.row.vantage_asn),
        },
        checks: Checks {
            rows: s.checks_rows,
            rounds_unknown: s.rounds_unknown,
            canary_pool: u32::try_from(canary.len()).unwrap_or(u32::MAX),
            canary_now: match newest {
                None => Vec::new(),
                Some(_) => canary.now().iter().map(|u| u.as_str().to_owned()).collect(),
            },
        },
        last_24h: Last24h {
            discovered: life.discovered,
            validated: life.validated,
            aliases_found: life.aliases_found,
            went_down: life.went_down,
            came_back: life.came_back,
        },
        no_relay_30d: no_relay
            .iter()
            .map(|(reason, urls)| NoRelay {
                reason: reason.clone(),
                urls: *urls,
            })
            .collect(),
        probe: Probe {
            on: writes.is_some(),
            relays_24h: writes.map(|w| w.relays),
            ok_24h: writes.map(|w| w.ok),
            fail_24h: writes.map(|w| w.fail),
            skip_24h: writes.map(|w| w.skip),
            unknown_24h: writes.map(|w| w.unknown),
        },
        publish: Publish {
            on: own_events.is_some(),
            events: own_events.map(|c| c.events),
            acknowledged: own_events.map(|c| c.acknowledged),
            waiting: own_events.map(|c| c.waiting),
            not_announced: *not_announced,
            relays: own_sends.iter().map(sends).collect(),
        },
    }
}

/// The value of `format`: no other string reads as this document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CensusStatusFormat {
    #[serde(rename = "bigbrotr.status.census/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CensusStatusDoc {
    // The first two keys of a command document: serde writes the fields in order.
    pub format: CensusStatusFormat,
    /// A census holds the census lock of this database.
    pub ok: bool,
    /// The configuration names a relay to check. With `false` no round is made, and a census runs only to send the signed
    /// ranking to its relays.
    pub measures: bool,
    /// The time of this read.
    pub as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: this part does not see the faults of the others. Null when no row gives one.
    pub verdict: Option<Verdict>,
    /// When the census that holds the lock started; null when none runs.
    pub running_since_ms: Option<i64>,
    /// The newest stored round; null before the first.
    pub round: Option<RoundItem>,
    /// The length of a round: one slice of the clock.
    pub round_s: u64,
    // docs/spec/census.md#cadence.
    /// The interval of the `open` + `read` check of an `active` relay that answers.
    pub open_read_s: u64,
    /// The newest `open` + `read` check of the census; null before the first.
    pub last_check_ms: Option<i64>,
    pub registry: Registry,
    /// The relays per state and health: one item per pair that has relays, by state, then by health.
    pub relays: Vec<StateHealth>,
    pub active: Active,
    pub dormant: Dormant,
    /// One item per network that has relays, aliases not counted: clearnet, tor, i2p, loki.
    pub networks: Vec<NetworkRelays>,
    /// From the newest `rounds` row; empty families before the first.
    pub vantage: Vantage,
    pub checks: Checks,
    pub last_24h: Last24h,
    /// The URLs found to be no relay (`expired`) in the last 30 UTC days, today included, by the reason of the last attempt:
    /// the most frequent first.
    pub no_relay_30d: Vec<NoRelay>,
    pub probe: Probe,
    pub publish: Publish,
}

/// One `rounds` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoundItem {
    // docs/spec/census.md#check-result.
    /// Counted from 1 in the installation, never reset.
    pub number: u32,
    pub started_ms: i64,
    /// The time of the end, in Unix milliseconds.
    pub finished_ms: i64,
    /// `unknown`: the canary failed, or the mass-failure guard fired; nothing of the round is relay evidence.
    pub status: RoundStatus,
}

/// Whether the round says something of the relays. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoundStatus {
    Ok,
    Unknown,
}

/// The registry totals. A relay is a URL; an alias is counted apart from the relays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Registry {
    /// The relays that are not aliases: `active`, `dormant` and `blocked`.
    pub relays: u64,
    /// Rows of the candidate queue that wait for their next attempt.
    pub candidates: u64,
    // docs/spec/census.md#validation.
    /// Candidates whose attempts ended.
    pub expired: u64,
    /// The other URLs of a relay that is counted under its own.
    pub aliases: u64,
}

/// The relays of one state and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateHealth {
    pub state: RelayState,
    /// Null when no census measures the relays.
    pub health: Option<Health>,
    pub relays: u64,
}

/// What the `active` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Active {
    /// The distinct addresses that the latest `open` of each relay connected to, outside the CDN ranges.
    pub addresses: u64,
    /// The distinct addresses of these relays in the ranges of a CDN.
    pub addresses_cdn: u64,
    // docs/spec/census.md#refusals.
    /// Of the `unknown` relays, those whose run of refused rounds is 7 days or more.
    pub refusing: u64,
    /// Relays whose run of refused rounds is shorter than 7 days: "waiting (rate limit)".
    pub paused: u64,
    /// `limited` rounds in the last 24 h, and the relays that had them.
    pub limited_rounds_24h: u64,
    /// The relays with such a round.
    pub limited_relays_24h: u64,
}

/// What the `dormant` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Dormant {
    /// The distinct addresses of these relays, without those of a CDN.
    pub addresses: u64,
    /// The distinct addresses of these relays in the ranges of a CDN.
    pub addresses_cdn: u64,
    /// Relays made `dormant` by 30 days of refusals (`refused-30d`).
    pub refused: u64,
}

// docs/spec/census.md#validation.
/// The URLs of the network whose last attempt failed for one reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoRelay {
    // docs/spec/census.md#check-result.
    /// The word of the reason, with the HTTP status after it.
    pub reason: String,
    /// The URLs whose last attempt failed for it.
    pub urls: u64,
}

/// The relays of one network. `up`, `down` and `unknown` add up to its `active` relays; they are null when no census
/// measures them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkRelays {
    pub network: Network,
    /// The active relays that answered the last rounds.
    pub up: Option<u64>,
    /// The active relays that could not be reached from this installation in the last rounds.
    pub down: Option<u64>,
    /// The active relays that no check has judged yet, or not for a long time, and those that refuse.
    pub unknown: Option<u64>,
    /// Of `unknown`, the relays that refuse this installation.
    pub refusing: u64,
    /// The dormant relays of the network.
    pub dormant: u64,
    /// The median time of the answered census `open` checks of its relays in the last 24 h, TCP connect to upgrade;
    /// null when none was answered.
    pub open_p50_ms: Option<u32>,
}

/// Discovery and the life cycle in the last 24 h.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Last24h {
    /// The relays and the candidates first seen in them.
    pub discovered: u64,
    /// The relays that passed validation.
    pub validated: u64,
    /// The verdicts of an alias test or a re-test that made a relay an alias.
    pub aliases_found: u64,
    /// The changes of health to `down`: a relay that went down twice counts twice.
    pub went_down: u64,
    /// The changes of health from `down` to `up`.
    pub came_back: u64,
}

// docs/spec/census.md#write-probe.
/// The write probe: `[census] write_probe`, and the writes of the last 24 h. Each count is null while it is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Probe {
    /// The write probe is on.
    pub on: bool,
    /// The relays with a write.
    pub relays_24h: Option<u64>,
    // docs/spec/census.md#check-result.
    /// The writes by the status of their row.
    pub ok_24h: Option<u64>,
    /// The writes that failed.
    pub fail_24h: Option<u64>,
    /// The writes that were left out.
    pub skip_24h: Option<u64>,
    /// The writes that say nothing of the relay.
    pub unknown_24h: Option<u64>,
}

// docs/spec/nip66.md#own-events.
/// The publication of NIP-66 events: `[census.publish] enabled`, and the events kept now, which are not those of a
/// time: a newer event replaces the one of its address, and the event of a relay leaves 3 h after it was made. Each
/// count is null while it is off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Publish {
    /// The publication is on.
    pub on: bool,
    /// The events kept, one per address: a relay that is announced each hour counts once.
    pub events: Option<u64>,
    /// Their sends that a relay answered with `OK true`.
    pub acknowledged: Option<u64>,
    /// Their sends that wait for a first try or a retry.
    pub waiting: Option<u64>,
    // docs/spec/nip66.md#cadence.
    /// The `active` relays that get no event, up or not: `[collect] relays` is a list without them, or their host has so
    /// many relays that each is checked less often than every 2 h, and collect holds no live socket to them.
    pub not_announced: Option<u64>,
    /// Their sends by relay, the most refused first; `[]` while it is off.
    pub relays: Vec<PublishRelay>,
}

/// What one relay did with the events that this installation sends to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublishRelay {
    /// The URL; `/…` stands for a secret path.
    pub relay: String,
    /// The events that it took, with `OK true`.
    pub taken: u64,
    /// The events that were sent and that it did not take. Each is sent again.
    pub refused: u64,
    /// The events that wait for their first try.
    pub untried: u64,
    /// The last answer to the most of the refused events: the words of the relay, or why no answer came. Null with none.
    pub answer: Option<String>,
    /// Unix milliseconds: the next try of a refused event. Null with none.
    pub next_try_ms: Option<i64>,
}

fn sends(of: &RelaySends) -> PublishRelay {
    PublishRelay {
        relay: canonical(&of.relay_url).map_or_else(|_| of.relay_url.clone(), |url| url.shown()),
        taken: of.taken,
        refused: of.refused,
        untried: of.untried,
        answer: of.answer.clone(),
        next_try_ms: of.next_try_at.map(unix_ms),
    }
}

/// The `checks` line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checks {
    /// Rows of `checks`, of the census and of collect.
    pub rows: u64,
    /// Stored rounds with status `unknown`.
    pub rounds_unknown: u64,
    // docs/spec/census.md#canary.
    /// The relays of the canary pool.
    pub canary_pool: u32,
    /// The canary relays that the probe of the newest round asked first, as their URLs; empty before the first round.
    pub canary_now: Vec<String>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_store::census::{Holder, StoredRound};
    use bigbrotr_store::writer::RoundRow;

    use super::*;

    const T0: i64 = 1_796_854_500_000;

    fn at(ms: i64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs())
    }

    fn round(number: u32, finished_ms: i64, unknown: bool) -> StoredRound {
        StoredRound {
            number,
            monitor: 1,
            row: RoundRow {
                started_ms: finished_ms - SLICE_MS,
                finished_ms,
                canary_ok: !unknown,
                unknown,
                subjects: 0,
                families: Some(Families::V4V6),
                vantage: String::new(),
                vantage_asn: Some(64_496),
                clock_offset_s: None,
            },
        }
    }

    fn read(holder: Option<Holder>, newest: Option<StoredRound>) -> CensusStatus {
        let pair = |state, health, relays| RelayCount {
            state,
            health: Some(health),
            network: Network::Clearnet,
            relays,
            refusing: 0,
            paused: 0,
        };
        let refuse = RelayCount {
            refusing: 1,
            paused: 1,
            ..pair(RelayState::Active, Health::Unknown, 2)
        };
        CensusStatus {
            relays: vec![
                pair(RelayState::Active, Health::Up, 3),
                refuse,
                pair(RelayState::Alias, Health::Unknown, 3),
                pair(RelayState::Blocked, Health::Unknown, 2),
                pair(RelayState::Dormant, Health::Down, 7),
            ],
            dormant_refused: 3,
            candidates_waiting: 11,
            candidates_expired: 13,
            holder,
            newest_round: newest,
            rounds_unknown: 1,
            checks_rows: 17,
            last_check_ms: Some(T0 - 1),
        }
    }

    // Property: the document carries each value of the read: the lock holder as `ok` and its start, the newest round
    // with its status, the relays without the aliases and the aliases apart, the pairs as read, the addresses of each
    // state, the vantage of the newest round with an empty geohash as none, the relays that refuse and those that wait;
    // the canary relays of the newest
    // round, none before the first. Source of truth: the fields of docs/spec/census.md#reading, #refusals, and the sums
    // worked out here by hand.
    #[test]
    fn document_of_a_read() {
        let pool: Vec<RelayUrl> = ["wss://a.example", "wss://b.example"]
            .map(|u| canonical(u).unwrap())
            .into();
        let beside = Beside {
            addresses: Addresses {
                active: AddressCount {
                    addresses: 2,
                    cdn: 1,
                },
                dormant: AddressCount {
                    addresses: 4,
                    cdn: 0,
                },
            },
            limited: LimitedCount {
                rounds: 19,
                relays: 2,
            },
            canary: Pool::new(pool, SLICE_MS),
            ..Beside::default()
        };
        let doc = document(
            &read(
                Some(Holder {
                    started: Some(at(T0 - 7_000)),
                }),
                Some(round(42, T0, true)),
            ),
            &beside,
            true,
            Some(Verdict::ok()),
            T0 + 5,
        );
        assert!(doc.ok);
        assert_eq!(
            (
                doc.as_of_ms,
                doc.running_since_ms,
                doc.round_s,
                doc.open_read_s
            ),
            (T0 + 5, Some(T0 - 7_000), 300, 1_800)
        );
        assert_eq!(
            doc.round,
            Some(RoundItem {
                number: 42,
                started_ms: T0 - SLICE_MS,
                finished_ms: T0,
                status: RoundStatus::Unknown
            })
        );
        assert_eq!(
            doc.registry,
            Registry {
                relays: 14,
                candidates: 11,
                expired: 13,
                aliases: 3
            }
        );
        assert_eq!(doc.relays.len(), 5);
        assert_eq!(
            doc.active,
            Active {
                addresses: 2,
                addresses_cdn: 1,
                refusing: 1,
                paused: 1,
                limited_rounds_24h: 19,
                limited_relays_24h: 2
            }
        );
        let network = doc.networks[0];
        assert_eq!(
            (network.up, network.down, network.unknown, network.refusing),
            (Some(3), Some(0), Some(2), 1)
        );
        assert_eq!(
            doc.vantage,
            Vantage {
                families: vec!["v4".into(), "v6".into()],
                geohash: None,
                asn: Some(64_496)
            }
        );
        assert_eq!(
            (
                doc.checks.rows,
                doc.checks.rounds_unknown,
                doc.checks.canary_pool,
                doc.checks.canary_now.as_slice()
            ),
            (17, 1, 2, ["wss://a.example".to_owned()].as_slice())
        );
        assert_eq!((doc.dormant.addresses, doc.dormant.refused), (4, 3));
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["format"], "bigbrotr.status.census/1");
        assert_eq!(json["round"]["status"], "unknown");

        // No census, no round: not ok, every value of the loop null; a holder whose start is hidden: ok with a null
        // start.
        let doc = document(&read(None, None), &beside, true, Some(Verdict::ok()), T0);
        assert!(doc.checks.canary_now.is_empty());
        assert!(!doc.ok && doc.running_since_ms.is_none() && doc.round.is_none());
        assert!(doc.vantage.families.is_empty() && doc.vantage.asn.is_none());
        let doc = document(
            &read(Some(Holder { started: None }), None),
            &Beside::default(),
            true,
            Some(Verdict::ok()),
            T0,
        );
        assert!(doc.ok && doc.running_since_ms.is_none());
    }
}
