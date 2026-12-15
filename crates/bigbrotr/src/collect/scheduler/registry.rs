//! The actors that a read of the registry stops (docs/spec/collect.md#relays): a relay that is no longer `active`
//! loses its sockets, and its open sessions close as `interrupted` at the instant of the read.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::{RelayId, SessionId};

/// A running actor and its open sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Actor {
    pub(crate) relay: RelayId,
    pub(crate) sessions: Vec<SessionId>,
}

/// An actor to stop, and the sessions to close as `interrupted` at `at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stop {
    pub(crate) relay: RelayId,
    pub(crate) interrupted: Vec<SessionId>,
    pub(crate) at: u64,
}

/// The actors that the registry read at `read_at` (Unix milliseconds) stops, by relay id. A relay keeps its actor
/// only when the read holds it `active` and in no other state: a relay missing from the read, or read twice with two
/// states, is not proved `active`, and collect connects to no relay it cannot prove `active`.
pub(crate) fn stops(
    actors: &[Actor],
    registry: &[(RelayId, RelayState)],
    read_at: u64,
) -> Vec<Stop> {
    let mut active: BTreeMap<RelayId, bool> = BTreeMap::new();
    for (relay, state) in registry {
        let ok = *state == RelayState::Active;
        active.entry(*relay).and_modify(|a| *a &= ok).or_insert(ok);
    }
    let mut running: BTreeMap<RelayId, BTreeSet<SessionId>> = BTreeMap::new();
    for a in actors {
        running
            .entry(a.relay)
            .or_default()
            .extend(a.sessions.iter().copied());
    }
    running
        .into_iter()
        .filter(|(relay, _)| !active.get(relay).copied().unwrap_or(false))
        .map(|(relay, sessions)| Stop {
            relay,
            interrupted: sessions.into_iter().collect(),
            at: read_at,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::RelayState;
    use bigbrotr_core::{RelayId, SessionId};

    use super::{Actor, Stop, stops};

    const AT: u64 = 1_797_336_000_123;

    fn actor(relay: u32, sessions: &[u64]) -> Actor {
        Actor {
            relay: RelayId(relay),
            sessions: sessions.iter().copied().map(SessionId).collect(),
        }
    }

    fn stop(relay: u32, sessions: &[u64]) -> Stop {
        Stop {
            relay: RelayId(relay),
            interrupted: sessions.iter().copied().map(SessionId).collect(),
            at: AT,
        }
    }

    /// registry::change_stops. The words of docs/spec/collect.md#relays: `blocked`, `dormant` and `alias` lose the
    /// actor and close its open sessions `interrupted` at the instant read; `active` keeps it.
    #[test]
    fn change_stops() {
        for (state, stopped) in [
            (RelayState::Active, false),
            (RelayState::Blocked, true),
            (RelayState::Dormant, true),
            (RelayState::Alias, true),
        ] {
            let got = stops(
                &[actor(1, &[7, 5]), actor(2, &[])],
                &[(RelayId(1), state), (RelayId(2), RelayState::Active)],
                AT,
            );
            let want = if stopped {
                vec![stop(1, &[5, 7])]
            } else {
                vec![]
            };
            assert_eq!(got, want, "{state:?}");
        }
    }

    /// Odd reads: a relay missing from the read, one read twice with two states, an actor listed twice, a registry
    /// row with no actor, an actor with no session.
    #[test]
    fn odd_entries() {
        let actors = [
            actor(1, &[3]),
            actor(2, &[4]),
            actor(3, &[]),
            actor(2, &[6, 4]),
            actor(4, &[8]),
        ];
        let registry = [
            (RelayId(1), RelayState::Active),
            (RelayId(2), RelayState::Active),
            (RelayId(2), RelayState::Blocked),
            (RelayId(1), RelayState::Active),
            (RelayId(5), RelayState::Dormant),
            (RelayId(3), RelayState::Alias),
        ];
        assert_eq!(
            stops(&actors, &registry, AT),
            vec![stop(2, &[4, 6]), stop(3, &[]), stop(4, &[8])]
        );
        assert!(stops(&[], &registry, AT).is_empty());
        assert_eq!(stops(&actors[..1], &[], AT), vec![stop(1, &[3])]);
    }
}
