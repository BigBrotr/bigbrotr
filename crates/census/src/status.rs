//! `bigbrotr.census.status/1` (docs/spec/census.md#reading, docs/spec/cli.md#census): the census loop, the registry
//! counts by state and health, the addresses of the latest `open` of the `active` and the `dormant` relays, the
//! vantage and the canary: the v0.3 lines of `census status`. A field that a later issue fills (the refusals, the
//! `limited` rounds, the canary pool) is 0 or empty until that issue exists. The lines of v0.5 (networks, the last
//! 24 h, the write probe, publishing) are not here yet. And the fields of the census in `bigbrotr.status/1`
//! (`role_fields`), which the role keeps in its `role_status` row.

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CensusRelays, Health, RelayState, Vantage};
use bigbrotr_core::relay_state::REFUSES_MS;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusStatus;
use bigbrotr_store::lookup::{AddressCount, address_counts};
use bigbrotr_store::writer::Families;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::cycle::SLICE_MS;

/// The interval of the `open` + `read` check of an `active` relay that answers (start value,
/// docs/spec/census.md#cadence).
pub const OPEN_READ_S: u64 = 1_800;

/// The distinct addresses of the newest census `open` of the `active` and of the `dormant` relays, the CDN addresses
/// apart (`lookup::address_counts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Addresses {
    pub active: AddressCount,
    pub dormant: AddressCount,
}

/// Reads the `Addresses` of the registry: the relays of `Store::census_relays` by state, then one read of `checks`.
pub async fn addresses(store: &Store) -> Result<Addresses, bigbrotr_store::Error> {
    let registry = store.census_relays().await?;
    let of = |state| -> Vec<RelayId> {
        registry
            .relays
            .iter()
            .filter(|r| r.state == state)
            .map(|r| r.id)
            .collect()
    };
    let sets = [of(RelayState::Active), of(RelayState::Dormant)];
    let counts = address_counts(store, &sets).await?;
    Ok(Addresses {
        active: counts.first().copied().unwrap_or_default(),
        dormant: counts.get(1).copied().unwrap_or_default(),
    })
}

/// Reads the fields of `roles.census` of `bigbrotr.status/1` but `state`, `since_ms` and `heartbeat_age_s`
/// (docs/spec/api.md#res-status): `last_check_ms` as given (`CensusStatus::last_check_ms`), and the `active` relays of
/// the registry at `now_ms`. A relay whose run of refused rounds is 7 days or more counts in `refusing` in place of its
/// health word (docs/spec/census.md#refusals), so the five counts add up to the `active` relays; the addresses are
/// those of all of them (`lookup::address_counts`).
pub async fn role_fields(
    store: &Store,
    last_check_ms: Option<i64>,
    now_ms: i64,
) -> Result<Map<String, Value>, bigbrotr_store::Error> {
    let registry = store.census_relays().await?;
    let mut relays = CensusRelays {
        up: 0,
        flaky: 0,
        down: 0,
        unknown: 0,
        refusing: 0,
        addresses: 0,
        addresses_cdn: 0,
    };
    let mut active: Vec<RelayId> = Vec::new();
    for r in registry
        .relays
        .iter()
        .filter(|r| r.state == RelayState::Active)
    {
        let refuses = |since| now_ms.saturating_sub(unix_ms(since)) >= REFUSES_MS;
        let n = match r.health {
            _ if r.refused_since.is_some_and(refuses) => &mut relays.refusing,
            Health::Up => &mut relays.up,
            Health::Flaky => &mut relays.flaky,
            Health::Down => &mut relays.down,
            Health::Unknown => &mut relays.unknown,
        };
        *n += 1;
        active.push(r.id);
    }
    let on = address_counts(store, &[active])
        .await?
        .first()
        .copied()
        .unwrap_or_default();
    relays.addresses = u32::try_from(on.addresses).unwrap_or(u32::MAX);
    relays.addresses_cdn = u32::try_from(on.cdn).unwrap_or(u32::MAX);
    Ok(Map::from_iter([
        ("last_check_ms".to_owned(), json!(last_check_ms)),
        ("relays".to_owned(), json!(relays)),
    ]))
}

/// The document of `census status` from the rows of `Store::census_status` and the `Addresses`, read at `as_of_ms`.
/// The fields that later issues fill (refusals, pauses, `limited` rounds, the canary pool) are 0 or empty.
pub fn document(s: &CensusStatus, addresses: &Addresses, as_of_ms: i64) -> CensusStatusDoc {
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
        as_of_ms,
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
        open_read_s: OPEN_READ_S,
        last_check_ms: s.last_check_ms,
        registry: Registry {
            relays: sum(false),
            candidates: s.candidates_waiting,
            expired: s.candidates_expired,
            aliases: sum(true),
        },
        relays: s
            .relays
            .iter()
            .map(|c| StateHealth {
                state: c.state,
                health: c.health,
                relays: c.relays,
            })
            .collect(),
        active: Active {
            addresses: addresses.active.addresses,
            addresses_cdn: addresses.active.cdn,
            refusing: 0,
            paused: 0,
            limited_rounds_24h: 0,
            limited_relays_24h: 0,
        },
        dormant: Dormant {
            addresses: addresses.dormant.addresses,
            addresses_cdn: addresses.dormant.cdn,
            refused: 0,
        },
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
            canary_pool: 0,
            canary_now: Vec::new(),
        },
    }
}

/// The readiness of the census, for `bigbrotr health census` and `/readyz` (docs/spec/deploy.md#monitoring): a census
/// holds the census lock and has stored a round since it took it. `Err` is the reason, one line. With
/// `pg_stat_activity` hidden from the user that reads, the start of the holder is unknown, and any stored round counts.
pub fn ready(s: &CensusStatus) -> Result<(), &'static str> {
    let Some(holder) = s.holder else {
        return Err("no census holds the census lock of this database");
    };
    let Some(round) = &s.newest_round else {
        return Err("no round is stored yet");
    };
    match holder.started.map(unix_ms) {
        Some(since) if round.row.finished_ms < since => {
            Err("no round is stored since the census that holds the lock started")
        }
        _ => Ok(()),
    }
}

/// A time as Unix ms; a time before 1970 is negative.
fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// The value of `format`: no other string reads as this document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum CensusStatusFormat {
    #[serde(rename = "bigbrotr.census.status/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CensusStatusDoc {
    // The first two keys of a command document: serde writes the fields in order.
    pub format: CensusStatusFormat,
    /// A census holds the census lock of this database.
    pub ok: bool,
    /// The time of this read.
    pub as_of_ms: i64,
    /// When the census that holds the lock started; null when none runs.
    pub running_since_ms: Option<i64>,
    /// The newest stored round; null before the first.
    pub round: Option<RoundItem>,
    /// The length of a round: one slice of the clock.
    pub round_s: u64,
    /// The interval of the `open` + `read` check of an `active` relay that answers (docs/spec/census.md#cadence).
    pub open_read_s: u64,
    /// The newest `open` + `read` check of the census; null before the first.
    pub last_check_ms: Option<i64>,
    pub registry: Registry,
    /// The relays per state and health: one item per pair that has relays, by state, then by health.
    pub relays: Vec<StateHealth>,
    pub active: Active,
    pub dormant: Dormant,
    /// From the newest `rounds` row; empty families before the first.
    pub vantage: Vantage,
    pub checks: Checks,
}

/// One `rounds` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RoundItem {
    /// Counted from 1 in the installation, never reset (docs/spec/census.md#check-result).
    pub number: u32,
    pub started_ms: i64,
    pub finished_ms: i64,
    /// `unknown`: the canary failed, or the mass-failure guard fired; nothing of the round is relay evidence.
    pub status: RoundStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoundStatus {
    Ok,
    Unknown,
}

/// The registry totals. A relay is a URL; an alias is counted apart from the relays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Registry {
    /// The relays that are not aliases: `active`, `dormant` and `blocked`.
    pub relays: u64,
    /// Rows of the candidate queue that wait for their next attempt.
    pub candidates: u64,
    /// Candidates whose attempts ended (docs/spec/census.md#validation).
    pub expired: u64,
    pub aliases: u64,
}

/// The relays of one state and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StateHealth {
    pub state: RelayState,
    pub health: Health,
    pub relays: u64,
}

/// What the `active` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Active {
    /// The distinct addresses that the latest `open` of each relay connected to, outside the CDN ranges.
    pub addresses: u64,
    pub addresses_cdn: u64,
    /// Relays whose run of refused rounds is 7 days or more (docs/spec/census.md#refusals).
    pub refusing: u64,
    /// Relays whose host is paused now after a rate-limit answer.
    pub paused: u64,
    /// `limited` rounds in the last 24 h, and the relays that had them.
    pub limited_rounds_24h: u64,
    pub limited_relays_24h: u64,
}

/// What the `dormant` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Dormant {
    pub addresses: u64,
    pub addresses_cdn: u64,
    /// Relays made `dormant` by 30 days of refusals (`refused-30d`).
    pub refused: u64,
}

/// The `checks` line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Checks {
    /// Rows of `checks`, of the census and of collect.
    pub rows: u64,
    /// Stored rounds with status `unknown`.
    pub rounds_unknown: u64,
    /// The relays of the canary pool (docs/spec/census.md#canary).
    pub canary_pool: u32,
    /// The canary relays of the newest probe, as their URLs.
    pub canary_now: Vec<String>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use bigbrotr_store::census::{Holder, RelayCount, StoredRound};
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
            },
        }
    }

    fn read(holder: Option<Holder>, newest: Option<StoredRound>) -> CensusStatus {
        let pair = |state, health, relays| RelayCount {
            state,
            health,
            relays,
        };
        CensusStatus {
            relays: vec![
                pair(RelayState::Active, Health::Up, 5),
                pair(RelayState::Alias, Health::Unknown, 3),
                pair(RelayState::Blocked, Health::Unknown, 2),
                pair(RelayState::Dormant, Health::Down, 7),
            ],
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
    // state, the vantage of the newest round with an empty geohash as none, and 0 for each field of a later issue. Source of truth: the fields
    // of docs/spec/census.md#reading, and the sums worked out here by hand.
    #[test]
    fn document_of_a_read() {
        let addresses = Addresses {
            active: AddressCount {
                addresses: 2,
                cdn: 1,
            },
            dormant: AddressCount {
                addresses: 4,
                cdn: 0,
            },
        };
        let doc = document(
            &read(
                Some(Holder {
                    started: Some(at(T0 - 7_000)),
                }),
                Some(round(42, T0, true)),
            ),
            &addresses,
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
        assert_eq!(doc.relays.len(), 4);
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
                doc.checks.canary_pool
            ),
            (17, 1, 0)
        );
        assert_eq!(
            (
                doc.active.addresses,
                doc.active.addresses_cdn,
                doc.dormant.addresses,
                doc.dormant.refused
            ),
            (2, 1, 4, 0)
        );
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["format"], "bigbrotr.census.status/1");
        assert_eq!(json["round"]["status"], "unknown");

        // No census, no round: not ok, every value of the loop null; a holder whose start is hidden: ok with a null
        // start.
        let doc = document(&read(None, None), &Addresses::default(), T0);
        assert!(!doc.ok && doc.running_since_ms.is_none() && doc.round.is_none());
        assert!(doc.vantage.families.is_empty() && doc.vantage.asn.is_none());
        let doc = document(
            &read(Some(Holder { started: None }), None),
            &Addresses::default(),
            T0,
        );
        assert!(doc.ok && doc.running_since_ms.is_none());
    }

    // Property: the census is ready only while a census holds the lock and has stored a round since its session
    // started; with the start of the holder hidden (`pg_stat_activity` of another user), any stored round counts.
    // Source of truth: "health census exits 0 once the lock is held and a round is stored" (issue #1741), and
    // docs/spec/deploy.md#monitoring (`/readyz`: the role does its job); the times written here by hand.
    #[test]
    fn ready_needs_the_lock_and_a_round_of_the_holder() {
        let since = |ms| {
            Some(Holder {
                started: Some(at(ms)),
            })
        };
        assert_eq!(
            ready(&read(None, Some(round(3, T0, false)))),
            Err("no census holds the census lock of this database")
        );
        assert_eq!(ready(&read(since(T0), None)), Err("no round is stored yet"));
        assert_eq!(
            ready(&read(since(T0 + 1), Some(round(3, T0, false)))),
            Err("no round is stored since the census that holds the lock started")
        );
        assert_eq!(ready(&read(since(T0), Some(round(3, T0, false)))), Ok(()));
        assert_eq!(
            ready(&read(
                Some(Holder { started: None }),
                Some(round(3, T0, false))
            )),
            Ok(())
        );
        // A round stored `unknown` is a stored round: the census does its job, the network of the host does not.
        assert_eq!(
            ready(&read(since(T0 - 1), Some(round(4, T0, true)))),
            Ok(())
        );
    }
}
