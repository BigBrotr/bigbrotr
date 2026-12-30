//! Which alias test of a host is due (docs/spec/census.md#alias-retest): a pure reading of its registry rows. The time
//! of the next test of a relay is its `recheck_at`; a relay that was never tested has none and is due, which is the
//! first pass of an installation.

use std::collections::{BTreeMap, HashMap, HashSet};

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_store::alias::Registry;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Step1};
use bigbrotr_store::pg::{EndpointKey, Network, RelayEndpoint, State};

use super::turn_of;
use crate::catch_all::{NO_RESULT_MS, is_due};

/// The registry rows of one host as a pass reads them: its relays with the references of its endpoints, and its
/// `endpoint` rows.
pub struct View<'r> {
    pub registry: Registry<'r>,
    pub rows: &'r HashMap<EndpointKey, Endpoint>,
    /// A test of the host said separate, so its paths can be relays of their own.
    pub separate: bool,
}

/// A test that is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    /// The endpoint test of an endpoint and parent path.
    Endpoint(EndpointKey),
    /// The own test of an `active` relay or of an alias: its pair test, its path test, or both.
    Relay(RelayId),
}

/// What a run keeps of its tests. A restart forgets it: each test whose wait it held is made once more.
#[derive(Debug, Default)]
pub struct Memory {
    /// The endpoint tests with no result, with the time from which each is due again.
    pub waits: HashMap<EndpointKey, i64>,
    /// The hosts of which a test was held (`Held`), with the time from which their tests go on.
    pub held: HashMap<u32, i64>,
    /// The endpoint tests that did not say alias: the path aliases there get their own tests.
    pub own: HashSet<EndpointKey>,
    /// The aliases that a test found separate and that failed their validation since.
    pub ladders: HashMap<RelayId, Ladder>,
    /// The hosts of which a NIP-11 document changed, with the time of the pass that learned it: a test made before it
    /// moves forward.
    pub changed: HashMap<u32, i64>,
    /// The aliases with no document of their target (`Store::unproven_aliases`), with the time from which the own test of
    /// each is due: a day after its last test, also of the run before. `None`: not read yet.
    pub unproven: Option<HashMap<RelayId, i64>>,
}

impl Memory {
    fn unproven(&self, relay: RelayId) -> Option<i64> {
        self.unproven.as_ref()?.get(&relay).copied()
    }
}

/// The validation attempts of an alias that a test found separate (docs/spec/census.md#validation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ladder {
    /// Its failed attempts, the last one `next_ms` less a step of the ladder ago.
    pub failed: usize,
    pub next_ms: i64,
}

/// The `wss` twin of `url`, a `ws` URL with no port (URL rule R3).
pub fn twin(url: &RelayUrl) -> Option<RelayUrl> {
    if url.port() != 80 {
        return None;
    }
    canonical(&format!("wss://{}", url.as_str().strip_prefix("ws://")?)).ok()
}

impl<'r> View<'r> {
    pub fn new(relays: &'r [RelayEndpoint], rows: &'r HashMap<EndpointKey, Endpoint>) -> View<'r> {
        View {
            registry: Registry::new(relays),
            rows,
            separate: false,
        }
    }

    /// The `doc_norm` that makes a path of `key` an alias alone at `now_ms`: that of its random path, on a host of which
    /// no test said separate (docs/spec/census.md#one-document).
    pub fn one_document(&self, key: &EndpointKey, now_ms: i64) -> Option<[u8; 32]> {
        let row = self.rows.get(key)?;
        match &row.step1 {
            Step1::CatchAll(random) if !self.separate && !is_due(Some(row), now_ms) => {
                random.doc_norm
            }
            _ => None,
        }
    }

    /// The `alias_of` of `relay`.
    pub fn target(&self, relay: Option<RelayId>) -> Option<RelayId> {
        self.registry.relay(relay?)?.alias.of
    }

    /// The reference of the path test of the URL with `key`, of `relay` when it is one: none for the reference itself.
    pub fn path_reference(
        &self,
        relay: Option<RelayId>,
        key: &EndpointKey,
    ) -> Option<&'r RelayEndpoint> {
        match relay {
            Some(id) if self.target(relay).is_some() => self.registry.reference_for(id, key),
            _ => self
                .registry
                .reference(key)
                .filter(|r| Some(r.relay.id) != relay),
        }
    }

    /// The URL of a relay on the endpoint of `key`.
    pub fn origin(&self, key: &EndpointKey) -> Option<RelayUrl> {
        let on = |k: &EndpointKey| (k.host, k.scheme.as_str(), k.port);
        let r = self
            .registry
            .relays()
            .iter()
            .find(|r| r.key.as_ref().map(on) == Some(on(key)))?;
        canonical(&r.relay.url).ok()
    }

    /// The relay of the `wss` twin of `url`, in any state.
    pub fn pair(&self, url: &RelayUrl) -> Option<&'r RelayEndpoint> {
        self.registry.of_url(&twin(url)?)
    }

    fn pair_of(&self, r: &RelayEndpoint) -> Option<&'r RelayEndpoint> {
        self.pair(&canonical(&r.relay.url).ok()?)
    }

    /// Whether `r` is an alias of its `wss` twin; every other alias is a path alias.
    pub fn pair_alias(&self, r: &RelayEndpoint) -> bool {
        r.alias.of.is_some() && self.pair_of(r).map(|t| t.relay.id) == r.alias.of
    }

    /// The path aliases of `key` that a test decides: not those of the user.
    pub fn path_aliases(&self, key: &EndpointKey) -> impl Iterator<Item = &'r RelayEndpoint> {
        self.registry
            .relays()
            .iter()
            .filter(move |r| r.key.as_ref() == Some(key))
            .filter(|r| r.relay.state == State::Alias && !r.alias.operator && !self.pair_alias(r))
    }
}

/// The next test of the host of `view` at `now_ms`, but those of `done`, which this pass made: the pair tests, which
/// can move the reference of an endpoint, then the endpoint tests, which can spare the path aliases a test, then the
/// own tests, those of bot words first.
pub fn next(view: &View<'_>, memory: &Memory, now_ms: i64, done: &[Task]) -> Option<Task> {
    // While a root is such an alias, its paths wait for its test: its target is no reference for them.
    let roots: HashSet<_> = view
        .registry
        .relays()
        .iter()
        .filter(|r| r.relay.state == State::Alias && !r.alias.operator && is_root(r))
        .filter(|r| memory.unproven(r.relay.id).is_some())
        .filter_map(on)
        .collect();
    let waits = |r: &RelayEndpoint| {
        r.relay.state == State::Alias
            && !is_root(r)
            && on(r).is_some_and(|endpoint| roots.contains(&endpoint))
            && !view.pair_alias(r)
    };
    let due: Vec<&RelayEndpoint> = view
        .registry
        .relays()
        .iter()
        .filter(|r| !done.contains(&Task::Relay(r.relay.id)) && relay_due(view, memory, r, now_ms))
        .filter(|r| !waits(r))
        .collect();
    let pair = due.iter().find(|r| view.pair_of(r).is_some());
    if let Some(r) = pair {
        return Some(Task::Relay(r.relay.id));
    }
    let endpoint = endpoints(view)
        .into_iter()
        .map(Task::Endpoint)
        .find(|t| match t {
            Task::Endpoint(key) => !done.contains(t) && endpoint_due(view, memory, key, now_ms),
            Task::Relay(_) => false,
        });
    endpoint.or_else(|| {
        due.iter()
            .min_by_key(|r| (turn_of(&r.relay.url), r.relay.id))
            .map(|r| Task::Relay(r.relay.id))
    })
}

fn is_root(r: &RelayEndpoint) -> bool {
    turn_of(&r.relay.url) == 0
}

/// The endpoint of `r` on its host.
fn on(r: &RelayEndpoint) -> Option<(&'static str, i32)> {
    r.key.as_ref().map(|k| (k.scheme.as_str(), k.port))
}

/// The endpoint tests of a host: for each endpoint with a reference one at the root, and one in each other parent path
/// that holds an `active` path relay or a path alias.
fn endpoints(view: &View<'_>) -> Vec<EndpointKey> {
    // In the order of the scheme, the port and the parent path, the root first.
    let mut keys = BTreeMap::new();
    for r in view.registry.relays() {
        let Some(key) = &r.key else { continue };
        if r.relay.network != Network::Clearnet || view.registry.reference(key).is_none() {
            continue;
        }
        let root = EndpointKey {
            parent: String::new(),
            ..key.clone()
        };
        let tested = match r.relay.state {
            State::Active => true,
            State::Alias => !view.pair_alias(r),
            State::Dormant | State::Blocked => false,
        };
        let own = (tested && !r.alias.operator).then(|| key.clone());
        for k in own.into_iter().chain([root]) {
            keys.insert((k.scheme.as_str(), k.port, k.parent.clone()), k);
        }
    }
    keys.into_values().collect()
}

/// Whether the endpoint test of `key` is due: its step 1 is, or the time of a path alias of `key` came, or a document
/// of the host changed. Not while it waits after a test with no result, nor for the aliases that get their own tests.
fn endpoint_due(view: &View<'_>, memory: &Memory, key: &EndpointKey, now_ms: i64) -> bool {
    if memory.waits.get(key).is_some_and(|at| *at > now_ms) {
        return false;
    }
    let row = view.rows.get(key);
    let last = row.and_then(|r| r.catch_all_at).map(unix_ms);
    is_due(row, now_ms)
        || forward(memory, key.host, last, now_ms)
        || (!memory.own.contains(key)
            && view.one_document(key, now_ms).is_none()
            && view.path_aliases(key).any(|r| came(r, now_ms)))
}

/// Whether the time of the next test of `r` came.
pub fn came(r: &RelayEndpoint, now_ms: i64) -> bool {
    r.alias.recheck_ms.is_none_or(|at| at <= now_ms)
}

/// Whether a document of `host` that changed after the last run of a test, at `last_ms`, moves the test forward: at most
/// one a day, so a document that changes on every fetch asks for no test at every check.
fn forward(memory: &Memory, host: i32, last_ms: Option<i64>, now_ms: i64) -> bool {
    let changed = u32::try_from(host)
        .ok()
        .and_then(|h| memory.changed.get(&h));
    changed.is_some_and(|at| last_ms.is_none_or(|last| last < *at)) && a_day_ago(last_ms, now_ms)
}

fn a_day_ago(last_ms: Option<i64>, now_ms: i64) -> bool {
    last_ms.is_none_or(|at| at.saturating_add(NO_RESULT_MS) <= now_ms)
}

/// Whether `r` gets a test of its own now.
fn relay_due(view: &View<'_>, memory: &Memory, r: &RelayEndpoint, now_ms: i64) -> bool {
    let Some(key) = &r.key else { return false };
    if r.alias.operator || r.relay.network != Network::Clearnet {
        return false;
    }
    if let Some(ladder) = memory.ladders.get(&r.relay.id)
        && r.relay.state == State::Alias
    {
        return ladder.next_ms <= now_ms;
    }
    let ready = came(r, now_ms) || forward(memory, key.host, r.alias.at_ms, now_ms);
    // The state of `other` changed after the last test of `r`.
    let since = |other: &RelayEndpoint| r.alias.at_ms.is_none_or(|at| other.alias.state_ms > at);
    // The target is down, and a discovery pass found `r` since its last test.
    let mentioned = || {
        let target = r.alias.of.and_then(|of| view.registry.relay(of));
        target.is_some_and(|t| t.relay.state == State::Active && t.alias.down)
            && r.alias.mentioned_ms > r.alias.at_ms
            && a_day_ago(r.alias.at_ms, now_ms)
    };
    let reference = view.registry.reference(key);
    match (r.relay.state, view.pair_of(r)) {
        (State::Active, twin) => {
            let pair = twin
                .is_some_and(|t| t.relay.state == State::Active && (ready || since(t) || since(r)));
            let catch_all = view
                .rows
                .get(key)
                .is_some_and(|e| matches!(e.step1, Step1::CatchAll(_)));
            pair || (ready && catch_all && reference.is_some_and(|x| x.relay.id != r.relay.id))
        }
        (State::Alias, Some(twin)) if r.alias.of == Some(twin.relay.id) => match twin.relay.state {
            State::Active => ready || since(twin) || mentioned(),
            State::Dormant => ready || since(twin),
            // The alias counts under the canonical relay of its twin, and a block of the user is never dialled.
            State::Alias | State::Blocked => false,
        },
        (State::Alias, _) => {
            let own = memory.own.contains(key) || view.one_document(key, now_ms).is_some();
            // A path only with a step 1 of today, whose document rule can hold; its root keeps the paths waiting.
            let unproven = memory.unproven(r.relay.id).is_some_and(|at| at <= now_ms)
                && (is_root(r) || !is_due(view.rows.get(key), now_ms));
            reference.is_some() && ((own && ready) || unproven || mentioned())
        }
        (State::Dormant | State::Blocked, _) => false,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_store::pg::rows::endpoint::Random;
    use bigbrotr_store::pg::{AliasColumns, Registered};

    use super::*;

    const T: i64 = 1_796_853_600_000;
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;

    /// The relay `id` at `url` on the host 1, last tested 10 days ago and due in 20.
    fn relay(id: u32, url: &str, state: State, of: Option<u32>) -> RelayEndpoint {
        let parsed = canonical(url).unwrap();
        RelayEndpoint {
            relay: Registered {
                id: RelayId(id),
                url: url.to_owned(),
                network: Network::Clearnet,
                state,
                host: 1,
            },
            key: Some(EndpointKey::of_url(1, &parsed)),
            row: None,
            alias: AliasColumns {
                of: of.map(RelayId),
                at_ms: Some(T - 10 * DAY),
                recheck_ms: Some(T + 20 * DAY),
                state_ms: T - 10 * DAY,
                ..AliasColumns::default()
            },
        }
    }

    /// The `endpoint` rows of the keys of `relays`, catch-all since 10 days ago.
    fn catch_all(relays: &[RelayEndpoint]) -> HashMap<EndpointKey, Endpoint> {
        let at = UNIX_EPOCH + Duration::from_millis((T - 10 * DAY).unsigned_abs());
        let row = |k: &EndpointKey| Endpoint {
            host: k.host,
            scheme: k.scheme,
            port: k.port,
            parent: k.parent.clone(),
            step1: Step1::CatchAll(Random {
                access: String::new(),
                event: true,
                doc_norm: None,
            }),
            catch_all_at: Some(at),
        };
        let keys = relays.iter().filter_map(|r| r.key.clone());
        keys.map(|k| (k.clone(), row(&k))).collect()
    }

    /// The tests that a pass makes at `now_ms`, in their order: the relay ids, and `e` for an endpoint test.
    fn pass(relays: &[RelayEndpoint], memory: &Memory, now_ms: i64) -> Vec<String> {
        let rows = catch_all(relays);
        let view = View::new(relays, &rows);
        let mut done = Vec::new();
        while let Some(task) = next(&view, memory, now_ms, &done) {
            done.push(task);
        }
        done.iter()
            .map(|t| match t {
                Task::Endpoint(key) => format!("e{}", key.parent),
                Task::Relay(id) => id.0.to_string(),
            })
            .collect()
    }

    const ROOT: &str = "wss://h.example";

    // Property: with nothing due a pass makes no test. A NIP-11 document of the host that changed after the last tests
    // makes them due: the pair test first, then the endpoint tests, the root first, then the own tests of the `active`
    // paths, those of bot words first; an alias of the endpoint gets none of its own. A test less than a day old is not
    // moved by it, and a change that is older than the test moves nothing. A relay of an overlay network, one of the
    // user's decisions, a `dormant` and a `blocked` one get no test. Source of truth: the tests and the triggers of
    // docs/spec/census.md#alias-retest, its line on the user's decision, docs/spec/census.md#networks; the cases
    // written out here.
    #[test]
    fn a_changed_document_moves_the_tests() {
        let active = State::Active;
        let mut relays = vec![
            relay(1, ROOT, active, None),
            relay(2, "wss://h.example/inbox", active, None),
            relay(3, "wss://h.example/xenon", active, None),
            relay(4, "wss://h.example/v1/xray", State::Alias, Some(1)),
            relay(5, "ws://h.example", active, None),
            relay(6, "wss://h.example/tor", active, None),
            relay(7, "wss://h.example/user", active, None),
            relay(8, "wss://h.example/asleep", State::Dormant, None),
            relay(9, "wss://h.example/stopped", State::Blocked, None),
        ];
        relays[5].relay.network = Network::Tor;
        relays[6].alias.operator = true;
        let mut memory = Memory::default();
        assert_eq!(pass(&relays, &memory, T), Vec::<String>::new());
        memory.changed.insert(1, T - HOUR);
        let all = ["5", "e", "e", "e/v1", "3", "2"];
        assert_eq!(pass(&relays, &memory, T), all);
        memory.changed.insert(1, T - 11 * DAY);
        assert_eq!(pass(&relays, &memory, T), Vec::<String>::new());
        // Tested 20 h ago, and the document changed again since.
        memory.changed.insert(1, T - HOUR);
        relays[1].alias.at_ms = Some(T - 20 * HOUR);
        assert_eq!(pass(&relays, &memory, T), ["5", "e", "e", "e/v1", "3"]);
        assert_eq!(pass(&relays, &memory, T + 4 * HOUR), all);
    }

    // Property: an alias of a relay that is `down` gets its own test when a discovery pass found it after its last one,
    // at most once a day, and none while its target is not `down`. An alias that a test found separate and that failed
    // its validation is due at the next step of its ladder and not before. An endpoint test with no result waits, also
    // when an alias there is due. An alias with no document of its target is due from its time on, after the root of its
    // endpoint while that is one too. Source of truth: the triggers, "Result separate" and "No result" of
    // docs/spec/census.md#alias-retest; the times written out here.
    #[test]
    fn what_moves_an_alias() {
        let down = |down: bool, mentioned_ms: Option<i64>, at_ms: i64| {
            let mut relays = vec![
                relay(1, ROOT, State::Active, None),
                relay(2, "wss://h.example/x", State::Alias, Some(1)),
            ];
            relays[0].alias.down = down;
            relays[1].alias.mentioned_ms = mentioned_ms;
            relays[1].alias.at_ms = Some(at_ms);
            relays
        };
        let old = T - 10 * DAY;
        let none = Memory::default();
        for (relays, due) in [
            (down(true, Some(T - HOUR), old), true),
            (down(false, Some(T - HOUR), old), false),
            (down(true, None, old), false),
            (down(true, Some(old - HOUR), old), false),
            (down(true, Some(T - HOUR), T - 23 * HOUR), false),
        ] {
            let want: &[&str] = if due { &["2"] } else { &[] };
            assert_eq!(pass(&relays, &none, T), want, "{relays:?}");
        }

        let mut relays = down(false, None, old);
        let mut memory = Memory::default();
        let ladder = Ladder {
            failed: 1,
            next_ms: T,
        };
        memory.ladders.insert(RelayId(2), ladder);
        assert_eq!(pass(&relays, &memory, T - 1), Vec::<String>::new());
        assert_eq!(pass(&relays, &memory, T), ["2"]);

        // An alias with no document of its target: from its time on, the paths of an endpoint after the root there.
        let unproven = [
            relay(1, "wss://h.example/inbox", State::Active, None),
            relay(2, ROOT, State::Alias, Some(1)),
            relay(3, "wss://h.example/x", State::Alias, Some(1)),
            relay(4, "wss://h.example:444/x", State::Alias, Some(5)),
            relay(5, "wss://h.example:444/inbox", State::Active, None),
        ];
        let of = |due: &[(u32, i64)]| Memory {
            unproven: Some(due.iter().map(|(id, at)| (RelayId(*id), *at)).collect()),
            ..Memory::default()
        };
        assert_eq!(pass(&unproven, &of(&[]), T), Vec::<String>::new());
        assert_eq!(
            pass(&unproven, &of(&[(2, 0), (3, 0), (4, 0)]), T),
            ["2", "4"]
        );
        assert_eq!(
            pass(&unproven, &of(&[(2, T + 1), (3, 0)]), T),
            Vec::<String>::new()
        );
        assert_eq!(pass(&unproven, &of(&[(3, T)]), T - 1), Vec::<String>::new());
        assert_eq!(pass(&unproven, &of(&[(3, T)]), T), ["3"]);
        // Step 1 is of 31 days ago: it comes first, and a root waits for no result of it.
        let late = T + 21 * DAY;
        assert_eq!(pass(&unproven, &of(&[(3, 0)]), late), ["e", "e"]);
        assert_eq!(
            pass(&unproven, &of(&[(2, 0), (3, 0)]), late),
            ["e", "e", "2"]
        );

        relays[1].alias.recheck_ms = Some(T);
        let key = relays[0].key.clone().unwrap();
        memory = Memory::default();
        memory.waits.insert(key, T + DAY);
        assert_eq!(pass(&relays, &memory, T + DAY - 1), Vec::<String>::new());
        assert_eq!(pass(&relays, &memory, T + DAY), ["e"]);
    }
}
