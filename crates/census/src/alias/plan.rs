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
use crate::catch_all::{NO_RESULT_MS, RETEST_MS, is_due};

/// The registry rows of one host as a pass reads them: its relays with the references of its endpoints, and its
/// `endpoint` rows.
pub struct View<'r> {
    pub registry: Registry<'r>,
    pub rows: &'r HashMap<EndpointKey, Endpoint>,
}

/// A URL that stays undecided is tested again after this long (start value, docs/spec/census.md#alias-retest).
const UNDECIDED_MS: i64 = 7 * NO_RESULT_MS;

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
    /// The addresses with a doubtful verdict of the rule before this one (`Store::earlier_verdicts`), read once a run; one
    /// that gets a new verdict leaves.
    pub earlier: Option<HashSet<String>>,
    /// The aliases that a test found separate and that failed their validation since.
    pub ladders: HashMap<RelayId, Ladder>,
    /// The hosts of which a NIP-11 document changed, with the time of the pass that learned it: a test made before it
    /// moves forward.
    pub changed: HashMap<u32, i64>,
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
        }
    }

    /// The `alias_of` of `relay`.
    pub fn target(&self, relay: Option<RelayId>) -> Option<RelayId> {
        self.registry.relay(relay?)?.alias.of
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
}

/// The next test of the host of `view` at `now_ms`, but those of `done`, which this pass made: the pair tests, which
/// can move the reference of an endpoint, then the endpoint tests, then the path tests in the order of `turn_of`.
pub fn next(view: &View<'_>, memory: &Memory, now_ms: i64, done: &[Task]) -> Option<Task> {
    let due: Vec<&RelayEndpoint> = view
        .registry
        .relays()
        .iter()
        .filter(|r| !done.contains(&Task::Relay(r.relay.id)) && relay_due(view, memory, r, now_ms))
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
            State::Dormant | State::Excluded => false,
        };
        let own = (tested && !r.alias.operator).then(|| key.clone());
        for k in own.into_iter().chain([root]) {
            keys.insert((k.scheme.as_str(), k.port, k.parent.clone()), k);
        }
    }
    keys.into_values().collect()
}

/// Whether the endpoint test of `key` is due: what its made-up path said is old, or a document of the host changed. Not
/// while it waits after a test with no result.
fn endpoint_due(view: &View<'_>, memory: &Memory, key: &EndpointKey, now_ms: i64) -> bool {
    if memory.waits.get(key).is_some_and(|at| *at > now_ms) {
        return false;
    }
    let row = view.rows.get(key);
    let last = row.and_then(|r| r.catch_all_at).map(unix_ms);
    is_due(row, now_ms) || forward(memory, key.host, last, now_ms)
}

/// The wait after a test of `r` that decides nothing: a day, and a week after each one that follows such a wait
/// (docs/spec/census.md#alias-retest).
pub fn undecided_ms(r: &RelayEndpoint) -> i64 {
    match wait(r) {
        Some(NO_RESULT_MS | UNDECIDED_MS) => UNDECIDED_MS,
        _ => NO_RESULT_MS,
    }
}

/// From the last test of `r` to its next one.
fn wait(r: &RelayEndpoint) -> Option<i64> {
    let last = r.alias.at_ms.zip(r.alias.recheck_ms);
    last.map(|(at, next)| next.saturating_sub(at))
}

/// Whether the time of the next test of `r` came.
fn came(r: &RelayEndpoint, now_ms: i64) -> bool {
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
    let row = view.rows.get(key);
    // The host routes by path since its last test, so each path that answers is a relay of its own.
    let by_path = row
        .is_some_and(|e| e.step1 == Step1::ByPath && e.catch_all_at.map(unix_ms) > r.alias.at_ms);
    // What the rule of today leaves undecided waits less.
    let earlier = memory.earlier.as_ref();
    let earlier = wait(r) == Some(RETEST_MS) && earlier.is_some_and(|e| e.contains(&r.relay.url));
    let ready = came(r, now_ms) || earlier || forward(memory, key.host, r.alias.at_ms, now_ms);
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
            let catch_all = row.is_some_and(|e| matches!(e.step1, Step1::CatchAll(_)));
            pair || (ready && catch_all && reference.is_some_and(|x| x.relay.id != r.relay.id))
        }
        (State::Alias, Some(twin)) if r.alias.of == Some(twin.relay.id) => match twin.relay.state {
            State::Active => ready || since(twin) || mentioned(),
            State::Dormant => ready || since(twin),
            // The alias counts under the canonical relay of its twin, and a block of the user is never dialled.
            State::Alias | State::Excluded => false,
        },
        (State::Alias, _) => reference.is_some() && (ready || by_path || mentioned()),
        (State::Dormant | State::Excluded, _) => false,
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
    // makes them due: the pair test first, then the endpoint tests, the root first, then the path tests, those of bot
    // words last. A test less than a day old is not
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
            relay(9, "wss://h.example/stopped", State::Excluded, None),
        ];
        relays[5].relay.network = Network::Tor;
        relays[6].alias.operator = true;
        let mut memory = Memory::default();
        assert_eq!(pass(&relays, &memory, T), Vec::<String>::new());
        memory.changed.insert(1, T - HOUR);
        let all = ["5", "e", "e", "e/v1", "2", "3", "4"];
        assert_eq!(pass(&relays, &memory, T), all);
        memory.changed.insert(1, T - 11 * DAY);
        assert_eq!(pass(&relays, &memory, T), Vec::<String>::new());
        // Tested 20 h ago, and the document changed again since.
        memory.changed.insert(1, T - HOUR);
        relays[1].alias.at_ms = Some(T - 20 * HOUR);
        assert_eq!(pass(&relays, &memory, T), ["5", "e", "e", "e/v1", "3", "4"]);
        assert_eq!(pass(&relays, &memory, T + 4 * HOUR), all);
    }

    // Property: an alias of a relay that is `down` gets its own test when a discovery pass found it after its last one,
    // at most once a day, and none while its target is not `down`. An alias that a test found separate and that failed
    // its validation is due at the next step of its ladder and not before. An endpoint test with no result waits, also
    // when an alias there is due. Source of truth: the triggers, "Result separate" and "No result" of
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

        memory = Memory::default();
        let key = relays[0].key.clone().unwrap();
        memory.changed.insert(1, T - HOUR);
        assert_eq!(pass(&relays, &memory, T), ["e", "2"]);
        memory.waits.insert(key, T + DAY);
        assert_eq!(pass(&relays, &memory, T), ["2"]);
        relays[1].alias.at_ms = Some(T + DAY);
        assert_eq!(pass(&relays, &memory, T + DAY - 1), Vec::<String>::new());
        assert_eq!(pass(&relays, &memory, T + DAY), ["e"]);
    }

    // Property: an address with a doubtful verdict of the rule before is due at once, the root first and the bot words
    // last, and once: neither when its new verdict is written, nor when that leaves it undecided, which waits a day after
    // the first such test and a week after each later one. One that a person decided is not due. Source of truth: "What the
    // rule before left" and "Undecided" of docs/spec/census.md#alias-retest; the cases written out here.
    #[test]
    fn doubtful_verdicts_are_tested_once_more() {
        let mut relays = vec![
            relay(1, "wss://h.example/echo", State::Alias, Some(2)),
            relay(2, "wss://h.example/inbox", State::Active, None),
            relay(3, "wss://h.example/chat", State::Active, None),
            relay(4, ROOT, State::Alias, Some(2)),
            relay(5, "wss://h.example/by-hand", State::Alias, Some(2)),
            relay(6, "wss://h.example/sure", State::Alias, Some(2)),
        ];
        relays[4].alias.operator = true;
        let mut memory = Memory::default();
        let doubtful = [0, 2, 3, 4].map(|i: usize| relays[i].relay.url.clone());
        memory.earlier = Some(doubtful.into());
        assert_eq!(pass(&relays, &memory, T), ["4", "3", "1"]);
        assert_eq!(undecided_ms(&relays[2]), DAY);
        for (wait, next) in [(DAY, 7 * DAY), (7 * DAY, 7 * DAY)] {
            relays[2].alias.at_ms = Some(T);
            relays[2].alias.recheck_ms = Some(T + wait);
            assert_eq!(undecided_ms(&relays[2]), next);
            assert_eq!(pass(&relays, &memory, T), ["4", "1"]);
        }
    }

    // Property: when a made-up path of the endpoint is refused since the last test of an alias there, the alias is due,
    // and an `active` path relay is not. Source of truth: "Routes by path" of docs/spec/census.md#alias-retest.
    #[test]
    fn a_host_that_routes_by_path_now() {
        let relays = [
            relay(1, ROOT, State::Active, None),
            relay(2, "wss://h.example/x", State::Alias, Some(1)),
            relay(3, "wss://h.example/y", State::Active, None),
        ];
        let mut rows = catch_all(&relays);
        for (since, due) in [(T - HOUR, Some(2)), (T - 11 * DAY, None)] {
            for row in rows.values_mut() {
                row.step1 = Step1::ByPath;
                row.catch_all_at = Some(UNIX_EPOCH + Duration::from_millis(since.unsigned_abs()));
            }
            let view = View::new(&relays, &rows);
            let task = next(&view, &Memory::default(), T, &[]);
            assert_eq!(task, due.map(|id| Task::Relay(RelayId(id))));
        }
    }
}
