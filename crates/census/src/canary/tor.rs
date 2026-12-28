//! The canary of Tor (docs/spec/census.md#canary, "Tor"). A Tor that has no network takes each connection and then says
//! nothing, or "host unreachable", as it does for a relay that is gone (docs/spec/collect.md#tor). So such a silence is
//! a failure of the relay only in a round in which Tor reached another one.

use super::*;
use crate::checks::NO_ROW;

/// What a round says of Tor.
#[derive(Debug, Default)]
pub(crate) struct Tor {
    /// Whether Tor worked at the end of the round, as far as the census knows.
    pub(crate) works: bool,
    /// Whether Tor worked at the start of the round and reached a relay in it: the silence of another one is its own.
    pub(crate) proved: bool,
    /// The silent relays of the round when Tor did not work at its start or at its end: their failures say nothing of
    /// them.
    pub(crate) lost: HashSet<RelayId>,
    /// The other relays that were asked, as Tor reached none that the round checked.
    pub(crate) asked: usize,
    /// The rows of the relays that were asked, those that the registry has, of the round that starts here.
    pub(crate) rows: Vec<CheckRow>,
}

/// Whether the dial that ended with `reason` may never have left Tor.
pub(crate) fn silent(reason: CheckReason) -> bool {
    matches!(reason, CheckReason::Timeout | CheckReason::Unreachable)
}

impl Tor {
    /// How Tor was in the round of `rows` that ended at `ended_ms`; `worked`: `works` of the round before. Relays are
    /// asked only when a Tor relay was silent in the round and Tor reached none: `PROBE` others together (`others`). No
    /// answer, or nobody to ask, proves nothing, so the silent relays are not judged. Nor are they after a round at
    /// whose end Tor did not work: it can have come back between their checks and the end of this one. `seeds`: the
    /// relays that may be asked beside those of the registry; `None`: no other relay may be asked.
    pub(crate) async fn of<R: Resolve + Sync>(
        checks: &Checks<'_, R>,
        store: &Store,
        clock: &dyn chain::Clock,
        rows: impl Iterator<Item = &CheckRow>,
        seeds: Option<&[RelayUrl]>,
        (worked, ended_ms): (bool, i64),
    ) -> Result<Tor, Error> {
        if !checks.net().guard.dials(Network::Tor) {
            return Ok(Tor::default());
        }
        let mut registry = store.census_relays().await.map_err(Error::Store)?.relays;
        registry.retain(|r| r.network == Network::Tor);
        // `NO_ROW`: a check by hand of a relay that the registry has not
        let on_tor = registry.iter().map(|r| r.id).chain([NO_ROW]);
        let on_tor: HashSet<RelayId> = on_tor.collect();
        let of_tor =
            |r: &&CheckRow| r.kind == CheckKind::Open && on_tor.contains(&RelayId(r.relay));
        let (mut lost, mut reached) = (HashSet::new(), false);
        let (mut asked, mut rows_of) = (0, Vec::new());
        for open in rows.filter(of_tor) {
            match (open.status, open.reason.is_some_and(silent)) {
                (CheckStatus::Fail, true) => {
                    lost.insert(RelayId(open.relay));
                }
                (CheckStatus::Ok | CheckStatus::Fail, _) => reached = true,
                (CheckStatus::Unknown | CheckStatus::Skip, _) => {}
            }
        }
        if let Some(seeds) = seeds
            && !reached
            && !lost.is_empty()
        {
            let urls = others(&registry, &lost, seeds, checks.installation(), ended_ms);
            let asks = urls.iter().map(|url| {
                let relay = registry.iter().find(|r| r.url == *url);
                let found = Found {
                    dns: None,
                    ips: Vec::new(),
                };
                ask(checks, (url, relay), found, None, (clock, 0), 0)
            });
            let mut answers = Vec::with_capacity(urls.len());
            for answer in join_all(asks).await {
                answers.extend(answer?);
            }
            reached = answers.iter().any(|a| {
                let why = a.open.failure.map(|f| f.reason());
                why.is_none_or(|r| !silent(r) && r != CheckReason::Monitor)
            });
            asked = answers.len();
            let rows = answers.iter().filter_map(|a| a.rows(reached, None));
            rows_of = rows.flatten().collect();
        }
        Ok(Tor {
            works: reached || (worked && lost.is_empty()),
            proved: worked && reached,
            lost: if worked && reached {
                HashSet::new()
            } else {
                lost
            },
            asked,
            rows: rows_of,
        })
    }
}

/// The relays that show whether Tor works while `lost` are silent: `PROBE` hosts of `registry`, the Tor relays, then of
/// `seeds`, each part in the order of the installation from another place in each slice.
fn others(
    registry: &[CensusRelay],
    lost: &HashSet<RelayId>,
    seeds: &[RelayUrl],
    of: Installation,
    ended_ms: i64,
) -> Vec<RelayUrl> {
    let slice = usize::try_from(ended_ms.div_euclid(SLICE_MS)).unwrap_or(0);
    let turn = |mut urls: Vec<RelayUrl>| {
        urls.sort_by_key(|url| of.order(url));
        let len = urls.len().max(1);
        urls.rotate_left(slice.saturating_mul(PROBE) % len);
        urls
    };
    let answering = registry
        .iter()
        .filter(|r| r.state == RelayState::Active && r.health != Health::Down)
        .filter(|r| !lost.contains(&r.id));
    let unknown = seeds
        .iter()
        .filter(|s| s.network() == Network::Tor && !registry.iter().any(|r| r.url == **s));
    let mut hosts = HashSet::new();
    turn(answering.map(|r| r.url.clone()).collect())
        .into_iter()
        .chain(turn(unknown.cloned().collect()))
        .filter(|url| hosts.insert(url.host().to_owned()))
        .take(PROBE)
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::UNIX_EPOCH;

    use bigbrotr_core::url::canonical;

    use super::*;

    fn onion(c: char) -> RelayUrl {
        // A name of 56 base32 characters; the URL rules do not read its checksum.
        canonical(&format!("ws://{}d.onion", c.to_string().repeat(55))).unwrap()
    }

    fn relay(id: u32, url: RelayUrl, health: Health) -> CensusRelay {
        CensusRelay {
            id: RelayId(id),
            network: url.network(),
            url,
            host: id,
            state: RelayState::Active,
            health,
            state_at: UNIX_EPOCH,
            recheck_at: None,
            refused_since: None,
        }
    }

    // Property: a silent relay and a `down` one are never asked, nor are two relays of one host together; the relays of the registry
    // come before the seed lines, which fill the place of a missing one; and over the slices each relay has its turn.
    // Source of truth: docs/spec/census.md#canary, "Tor", with the cases made here.
    #[test]
    fn who_is_asked() {
        let of = Installation::new(1);
        let registry = [
            relay(1, onion('a'), Health::Up),
            relay(2, onion('b'), Health::Down),
            relay(3, onion('c'), Health::Up),
            relay(4, onion('e'), Health::Unknown),
        ];
        let seeds = [
            onion('a'),
            onion('f'),
            onion('g'),
            canonical("wss://seed.example").unwrap(),
        ];
        let lost = HashSet::from([RelayId(1)]);
        let ask = |registry: &[CensusRelay], slice: i64| {
            others(registry, &lost, &seeds, of, slice * SLICE_MS)
        };
        for slice in 0..4 {
            let asked = ask(&registry, slice);
            let first: HashSet<&RelayUrl> = asked[..2].iter().collect();
            assert_eq!(first, HashSet::from([&onion('c'), &onion('e')]));
            assert!([onion('f'), onion('g')].contains(&asked[2]), "{asked:?}");
            assert_eq!(asked.len(), PROBE);
        }
        let many: Vec<CensusRelay> = ('a'..='h')
            .zip(10..)
            .map(|(c, id)| relay(id, onion(c), Health::Up))
            .collect();
        let turns: HashSet<RelayUrl> = (0..3).flat_map(|slice| ask(&many, slice)).collect();
        assert_eq!(turns.len(), many.len());
        assert_eq!(ask(&registry[..1], 0).len(), 2);
        let path = canonical(&format!("{}/path", onion('c').as_str())).unwrap();
        let twice = [relay(3, onion('c'), Health::Up), relay(5, path, Health::Up)];
        let asked = ask(&twice, 0);
        let hosts: HashSet<&str> = asked.iter().map(RelayUrl::host).collect();
        assert_eq!((asked.len(), hosts.len()), (PROBE, PROBE), "{asked:?}");
    }
}
