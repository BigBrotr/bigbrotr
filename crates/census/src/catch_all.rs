//! Step 1 of the path test of the alias test (docs/spec/census.md#alias-test), as v0.3 runs it: for each endpoint and
//! parent path that holds two or more `active` relays, one connection to a random path below that parent path says
//! whether the host is catch-all there, so that history walks once per catch-all endpoint
//! (docs/spec/collect.md#one-walk). v0.3 makes no NIP-11 GET of the random path, so `random_doc_norm` stays NULL until
//! v0.5; steps 2 and 3, the `alias_tests` rows and the verdicts come with v0.5.
//!
//! A pass reads the registry with the `endpoint` row of each relay (`Store::relay_endpoints`) and tests each due key
//! (`due`): no row or no result yet, or a result `RETEST_MS` old. A test opens
//! `<scheme>://<host>:<port><parent>/bb-<16 random hex>` on a fresh connection, sends `["REQ", <sub>, {"limit":1}]`
//! (`Net::open_read`), reads what came (`reading`) and writes the result (`Store::endpoint_result`). No result writes
//! nothing: the key waits `NO_RESULT_MS` in the memory of the run, so after a restart it is tried once more
//! (docs/spec/census.md#alias-retest).
//!
//! Budget: each test takes the turn of its host (`Net::turn`), which the round and the validation attempts take too,
//! then dials inside the budget of the host, as a candidate does (`validate::budget`). A paused host, or one at its
//! hourly ceiling, in its rows or in the table of the process (`Turn::open`), gets no test in the pass, and the next
//! pass tries again; a refused answer pauses the host for both roles. The keys of one host are tested one after the
//! other, at most `PARALLEL` hosts at once. The sockets and the requests of the tests are in the census part of the
//! shared limits (`Net::new`), beside those of the checks and of the validation attempts: 4 sockets on an address, 2
//! requests to a host in any minute.
//!
//! The scope of a pass is read at its start: a relay set `dormant` meanwhile leaves its key in that pass, and the next
//! pass, after the next stored epoch, reads it.
//!
//! Hostile relays: the read ends at its timeout, and no relay text enters a log or a row: the access answer is `""`,
//! `"auth"`, or the word of a `CLOSED` prefix of `core::refusal::Closed`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use bigbrotr_core::refusal::{Closed, SPREAD_PERMILLE};
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::dial::{DialError, Resolve};
use bigbrotr_store::Store;
use bigbrotr_store::chain;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Step1};
use bigbrotr_store::pg::{EndpointKey, Network, RelayEndpoint, State};
use futures_util::StreamExt;

use crate::Error;
use crate::checks::{Net, PARALLEL, Turn, system_time};
use crate::monitor::{self, Open, Read, ReadEnd};
use crate::validate::{self, Budget};

/// A result of step 1 is tested again after this time (start value, docs/spec/census.md#alias-retest).
pub const RETEST_MS: i64 = 30 * 86_400_000;
/// A test with no result is made again this much later (start value, docs/spec/census.md#alias-retest).
pub const NO_RESULT_MS: i64 = 86_400_000;
/// The start of the last segment of a random path, before its 16 hex digits.
pub const PREFIX: &str = "bb-";

/// One endpoint and parent path that step 1 tests: its key, and the URL of the lowest `active` relay of that key,
/// whose scheme, host and port the random path takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub key: EndpointKey,
    pub relay: RelayUrl,
}

/// The keys of `relays` (`Store::relay_endpoints`, in relay id order) that step 1 tests at `now_ms`: each key with two
/// or more `active` clearnet relays (overlay networks are not dialled before v0.5) whose row is due (`is_due`), and
/// not waiting after a test with no result (`waits`: the time from which a key is due again). In key order.
pub fn due(relays: &[RelayEndpoint], now_ms: i64, waits: &HashMap<EndpointKey, i64>) -> Vec<Due> {
    let mut keys: HashMap<&EndpointKey, (usize, &RelayEndpoint)> = HashMap::new();
    for r in relays {
        let Some(key) = &r.key else { continue };
        if r.relay.state == State::Active && r.relay.network == Network::Clearnet {
            keys.entry(key).or_insert((0, r)).0 += 1;
        }
    }
    let mut out: Vec<Due> = keys
        .into_iter()
        .filter(|(key, (active, first))| {
            *active >= 2
                && is_due(first.row.as_ref(), now_ms)
                && waits.get(*key).is_none_or(|at| *at <= now_ms)
        })
        .filter_map(|(key, (_, first))| {
            // The store took the key from this URL by the same rules, so it passes them.
            let relay = canonical(&first.relay.url).ok()?;
            Some(Due {
                key: key.clone(),
                relay,
            })
        })
        .collect();
    out.sort_by(|a, b| order(&a.key).cmp(&order(&b.key)));
    out
}

fn order(k: &EndpointKey) -> (i32, &str, i32, &str) {
    (k.host, k.scheme.as_str(), k.port, &k.parent)
}

/// Whether the row of a key asks for step 1 at `now_ms`: no row, no result yet, or a result `RETEST_MS` old or older.
pub fn is_due(row: Option<&Endpoint>, now_ms: i64) -> bool {
    let Some(row) = row else { return true };
    match (&row.step1, row.catch_all_at) {
        (Step1::NoResult, _) | (_, None) => true,
        (_, Some(at)) => unix_ms(at).saturating_add(RETEST_MS) <= now_ms,
    }
}

/// The random path below `parent` on the endpoint of `relay`: its scheme, host and port, then
/// `<parent>/bb-<random as 16 hex digits>`. `None` when the URL rules refuse it: a parent path near the longest URL.
pub fn random_path(relay: &RelayUrl, parent: &str, random: u64) -> Option<RelayUrl> {
    let origin = relay.as_str().strip_suffix(relay.path())?;
    canonical(&format!("{origin}{parent}/{PREFIX}{random:016x}")).ok()
}

/// What step 1 says from the `open` and the `read` of the random path (docs/spec/census.md#alias-test, step 1):
/// - no upgrade, with an HTTP status below 500 other than 429: the host routes by path there;
/// - a valid NIP-01 answer (`EOSE`, an `EVENT`, a `CLOSED` with a message, or an `AUTH` challenge, as validation step 2
///   reads it) other than `CLOSED` with `rate-limited:`: catch-all, with its access answer (the word of a `CLOSED`
///   prefix, else `auth` after a challenge, else `""`) and whether an `EVENT` came;
/// - every other case is no result: no HTTP answer, HTTP 429 or 500 and above, `CLOSED` with `rate-limited:`, a
///   refusing `NOTICE`, or an upgrade with no valid answer.
///
/// `None` when nothing was asked: the pause of the host began before the dial or the `REQ`.
pub fn reading(open: &Open, read: Option<&Read>) -> Option<Step1> {
    let read = match (open.failure, read) {
        (Some(DialError::Http(status)), _) => {
            return Some(if status == 429 || status >= 500 {
                Step1::NoResult
            } else {
                Step1::ByPath
            });
        }
        (Some(DialError::Paused(_) | DialError::Revisit), _) => return None,
        (Some(_), _) | (None, None) => return Some(Step1::NoResult),
        (None, Some(read)) => read,
    };
    let challenge = read.auth_challenge.then_some("auth");
    let access = match &read.end {
        ReadEnd::Paused => return None,
        ReadEnd::Eose | ReadEnd::Event => challenge.unwrap_or(""),
        ReadEnd::Closed { message, .. } => match Closed::parse(message) {
            Closed::RateLimited => return Some(Step1::NoResult),
            // An empty `CLOSED` is no answer of its own.
            _ if message.is_empty() => match challenge {
                Some(auth) => auth,
                None => return Some(Step1::NoResult),
            },
            prefix => prefix.label(),
        },
        ReadEnd::RefusedNotice(_) => return Some(Step1::NoResult),
        ReadEnd::Silent | ReadEnd::Broken => match challenge {
            Some(auth) => auth,
            None => return Some(Step1::NoResult),
        },
    };
    Some(Step1::CatchAll(Random {
        access: access.to_owned(),
        event: read.events > 0,
        doc_norm: None,
    }))
}

/// The tests of step 1 of a census run on the dialer of the run, and each key whose last test had no result, with the
/// time from which it is due again.
pub struct Tester<'n, R> {
    pub(crate) net: &'n Net<R>,
    waits: Mutex<HashMap<EndpointKey, i64>>,
}

impl<'n, R: Resolve + Sync> Tester<'n, R> {
    pub fn new(net: &'n Net<R>) -> Tester<'n, R> {
        Tester {
            net,
            waits: Mutex::new(HashMap::new()),
        }
    }

    /// One pass at the time of `clock`: the due keys (`due`), the keys of one host one after the other, each in the
    /// turn of the host, at most `PARALLEL` hosts at once. Each result is written as soon as its test ends, with the
    /// time of `clock` at the start of the test, once its turn has come, as its `catch_all_at`. `Err` at the first read
    /// or write that fails: the next pass tests the keys it left.
    pub async fn pass(&self, store: &Store, clock: &dyn chain::Clock) -> Result<(), Error> {
        let now_ms = clock.now_ms();
        let relays = store.relay_endpoints().await.map_err(Error::Store)?;
        let due = {
            let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
            waits.retain(|_, at| *at > now_ms);
            due(&relays, now_ms, &waits)
        };
        if due.is_empty() {
            return Ok(());
        }
        let mut by_host: BTreeMap<i32, Vec<Due>> = BTreeMap::new();
        for d in due {
            by_host.entry(d.key.host).or_default().push(d);
        }
        let hosts = futures_util::stream::iter(by_host.into_values())
            .map(|keys| self.host(store, clock, keys))
            .buffer_unordered(PARALLEL)
            .collect::<Vec<_>>()
            .await;
        let mut tally = Tally::default();
        for done in hosts {
            tally.add(&done?);
        }
        tracing::info!(
            catch_all = tally.catch_all,
            by_path = tally.by_path,
            no_result = tally.no_result,
            late = tally.late,
            "a pass of step 1 of the alias test ended"
        );
        Ok(())
    }

    /// The tests of the due keys of one host.
    async fn host(
        &self,
        store: &Store,
        clock: &dyn chain::Clock,
        keys: Vec<Due>,
    ) -> Result<Tally, Error> {
        let mut tally = Tally::default();
        for d in keys {
            let Some(url) = random_path(&d.relay, &d.key.parent, rand::random()) else {
                tracing::warn!(
                    host = d.key.host,
                    "the URL rules refuse the random path of a parent path: no test"
                );
                tally.no_result += 1;
                self.wait(d.key, clock.now_ms());
                continue;
            };
            let turn = self.net.turn(&url).await;
            let at_ms = clock.now_ms();
            let step1 = match self.test(turn, &url, at_ms).await {
                None => {
                    tally.late += 1;
                    continue;
                }
                Some(Step1::NoResult) => {
                    tally.no_result += 1;
                    self.wait(d.key, at_ms);
                    continue;
                }
                Some(step1) => step1,
            };
            match step1 {
                Step1::ByPath => tally.by_path += 1,
                _ => tally.catch_all += 1,
            }
            let row = Endpoint {
                host: d.key.host,
                scheme: d.key.scheme,
                port: d.key.port,
                parent: d.key.parent,
                step1,
                catch_all_at: Some(system_time(at_ms)),
            };
            store.endpoint_result(&row).await.map_err(Error::Store)?;
        }
        Ok(tally)
    }

    /// A test of `key` at `at_ms` had no result: the key is due again `NO_RESULT_MS` later.
    fn wait(&self, key: EndpointKey, at_ms: i64) {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, at_ms.saturating_add(NO_RESULT_MS));
    }

    /// The test of the random path `url` at `at_ms` (the instant of its count), in the `turn` of its host: the budget
    /// of the host, the `open` and the `read`, then the pause of a refused answer. `None`: no connection, as the
    /// budget or a pause held it.
    async fn test(&self, turn: Turn, url: &RelayUrl, at_ms: i64) -> Option<Step1> {
        let net = self.net;
        let at = system_time(at_ms);
        if validate::budget(net, url, at).await != Budget::Dial {
            return None;
        }
        // The test writes no `open` row, so the sockets of the host are not counted. The random path has no relay row,
        // so its request, as its refusal, goes into the day counters of no relay (data.md#postgresql), as a
        // candidate's.
        let (open, read, _) = net.open_read(turn, url, 0).await?;
        if let Some((refusal, own)) = monitor::refusal(&open, read.as_ref(), at_ms) {
            let spread = rand::random_range(-SPREAD_PERMILLE..=SPREAD_PERMILLE);
            net.table.refused(url, refusal, own, spread);
            validate::write_pause(net, url, at).await;
        }
        let step1 = reading(&open, read.as_ref());
        if matches!(step1, Some(Step1::CatchAll(_))) {
            net.table.on_success(url);
        }
        step1
    }
}

/// The results of a pass, for its log line.
#[derive(Default)]
struct Tally {
    catch_all: u64,
    by_path: u64,
    no_result: u64,
    late: u64,
}

impl Tally {
    fn add(&mut self, other: &Tally) {
        self.catch_all += other.catch_all;
        self.by_path += other.by_path;
        self.no_result += other.no_result;
        self.late += other.late;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_core::RelayId;
    use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
    use bigbrotr_net::dial::Dns;
    use bigbrotr_store::pg::Registered;
    use bigbrotr_store::pg::rows::endpoint::Scheme;

    use super::*;

    const T: i64 = 1_796_853_600_000;
    const DAY: i64 = 86_400_000;

    fn failed(e: DialError) -> Open {
        Open {
            failure: Some(e),
            ..Open::default()
        }
    }

    fn read(end: ReadEnd, events: u32, auth_challenge: bool) -> Read {
        Read {
            end,
            ms: None,
            events,
            auth_challenge,
        }
    }

    fn closed(message: &str) -> ReadEnd {
        ReadEnd::Closed {
            message: message.to_owned(),
            params: None,
        }
    }

    fn catch_all(access: &str, event: bool) -> Option<Step1> {
        Some(Step1::CatchAll(Random {
            access: access.to_owned(),
            event,
            doc_norm: None,
        }))
    }

    // Property: step 1 reads an upgrade refused with a status below 500 but 429 (404, 403, a redirect, 499) as "routes
    // by path"; 429, a status of 500 or more, a failed connection of any kind, a `CLOSED` with `rate-limited:`, a
    // refusing `NOTICE`, an empty `CLOSED` and an upgrade with no answer as no result; any valid NIP-01 answer as
    // catch-all, with the word of its `CLOSED` prefix (`other` for none of the list), else `auth` after a challenge,
    // else `""`, and whether an `EVENT` came; and a pause that held the dial or the `REQ` as nothing asked. Source of
    // truth: the step 1 row of docs/spec/census.md#alias-test, validation step 2 of docs/spec/census.md#validation
    // (an `AUTH` challenge is an answer, a `NOTICE` alone is not), the column comment of `random_access` in
    // docs/spec/data.md#postgresql; the cases written out here.
    #[test]
    fn readings() {
        let pause = Pause {
            until_ms: T,
            wait_s: 60,
        };
        for status in [404, 403, 301, 400, 499] {
            assert_eq!(
                reading(&failed(DialError::Http(status)), None),
                Some(Step1::ByPath),
                "{status}"
            );
        }
        for e in [
            DialError::Http(429),
            DialError::Http(500),
            DialError::Http(502),
            DialError::Http(503),
            DialError::Dns(Dns::NoName),
            DialError::PortClosed,
            DialError::Unreachable,
            DialError::Timeout,
            DialError::Tls("handshake"),
            DialError::Closed,
            DialError::Protocol,
            DialError::Monitor,
        ] {
            assert_eq!(reading(&failed(e), None), Some(Step1::NoResult), "{e}");
        }
        for e in [DialError::Paused(pause), DialError::Revisit] {
            assert_eq!(reading(&failed(e), None), None, "{e}");
        }
        let up = Open::default();
        let cases = [
            (read(ReadEnd::Eose, 1, false), catch_all("", true)),
            (read(ReadEnd::Eose, 0, true), catch_all("auth", false)),
            (read(ReadEnd::Event, 1, true), catch_all("auth", true)),
            (
                read(closed("auth-required: members only"), 0, true),
                catch_all("auth-required", false),
            ),
            (
                read(closed("restricted: no"), 0, false),
                catch_all("restricted", false),
            ),
            (read(closed("go away"), 0, false), catch_all("other", false)),
            (read(closed(""), 0, true), catch_all("auth", false)),
            (read(ReadEnd::Silent, 0, true), catch_all("auth", false)),
            (read(ReadEnd::Broken, 0, true), catch_all("auth", false)),
            (
                read(closed("rate-limited: slow down"), 0, true),
                Some(Step1::NoResult),
            ),
            (read(closed(""), 0, false), Some(Step1::NoResult)),
            (
                read(
                    ReadEnd::RefusedNotice(Refusal::Notice(RateWord::Rate)),
                    0,
                    true,
                ),
                Some(Step1::NoResult),
            ),
            (read(ReadEnd::Silent, 0, false), Some(Step1::NoResult)),
            (read(ReadEnd::Broken, 0, false), Some(Step1::NoResult)),
            (read(ReadEnd::Paused, 0, false), None),
        ];
        for (r, want) in cases {
            assert_eq!(reading(&up, Some(&r)), want, "{r:?}");
        }
        assert_eq!(reading(&up, None), Some(Step1::NoResult));
    }

    fn relay(id: u32, url: &str, state: State, network: Network) -> RelayEndpoint {
        let parsed = canonical(url).unwrap();
        let parent = parsed
            .path()
            .rsplit_once('/')
            .map_or("", |(p, _)| p)
            .to_owned();
        RelayEndpoint {
            relay: Registered {
                id: RelayId(id),
                url: url.to_owned(),
                network,
                state,
                host: 1,
            },
            key: Some(EndpointKey {
                host: if parsed.host() == "a.example" { 1 } else { 2 },
                scheme: if parsed.tls() {
                    Scheme::Wss
                } else {
                    Scheme::Ws
                },
                port: i32::from(parsed.port()),
                parent,
            }),
            row: None,
        }
    }

    fn row(key: &EndpointKey, step1: Step1, at_ms: Option<i64>) -> Endpoint {
        Endpoint {
            host: key.host,
            scheme: key.scheme,
            port: key.port,
            parent: key.parent.clone(),
            step1,
            catch_all_at: at_ms.map(|ms| UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs())),
        }
    }

    fn keys(due: &[Due]) -> Vec<(i32, &'static str, i32, String, String)> {
        due.iter()
            .map(|d| {
                (
                    d.key.host,
                    d.key.scheme.as_str(),
                    d.key.port,
                    d.key.parent.clone(),
                    d.relay.as_str().to_owned(),
                )
            })
            .collect()
    }

    // Property: a key is due only with two or more `active` clearnet relays: a `dormant` second relay, a relay of the
    // other scheme or port (another endpoint), a relay alone in its parent path, an overlay relay and a relay with no
    // key give no test; each due key is named by its lowest relay. A key is due with no row, with no result, or with
    // a result 30 days old or older (31 and exactly 30 days: due; 29: not), and not while it waits after a test with
    // no result. Source of truth: the Design of #2132 (two or more `active` relays, 30 days, 1 day), the parent path
    // and endpoint of docs/spec/census.md#alias-test and #scheme-pair, and the network rule of
    // docs/spec/census.md#networks; the keys worked out here by hand.
    #[test]
    fn due_keys() {
        let active = State::Active;
        let clear = Network::Clearnet;
        let mut relays = vec![
            relay(1, "wss://a.example/x", active, clear),
            relay(2, "wss://a.example", active, clear),
            relay(3, "wss://a.example/v1/x", active, clear),
            relay(4, "wss://a.example/v1/y", State::Dormant, clear),
            relay(5, "ws://a.example/y", active, clear),
            relay(6, "wss://a.example:8443/z", active, clear),
            relay(7, "wss://a.example/w/z", active, clear),
            relay(8, "wss://b.example/r/1", active, clear),
            relay(9, "wss://b.example/r/2", active, Network::Tor),
            relay(10, "wss://b.example/r/3", State::Blocked, clear),
        ];
        let mut pseudo = relay(11, "wss://b.example/r/4", active, clear);
        pseudo.key = None;
        relays.push(pseudo);
        let none = HashMap::new();
        assert_eq!(
            keys(&due(&relays, T, &none)),
            [(1, "wss", 443, String::new(), "wss://a.example/x".to_owned())]
        );
        relays.push(relay(12, "wss://a.example/v1/z", active, clear));
        relays.push(relay(13, "wss://b.example/r/5", active, clear));
        relays.push(relay(14, "wss://b.example/r/6", active, clear));
        let all = keys(&due(&relays, T, &none));
        assert_eq!(
            all.iter()
                .map(|k| (k.0, k.3.as_str(), k.4.as_str()))
                .collect::<Vec<_>>(),
            [
                (1, "", "wss://a.example/x"),
                (1, "/v1", "wss://a.example/v1/x"),
                (2, "/r", "wss://b.example/r/1"),
            ]
        );
        // The rows of the key of `b.example/r`, each on every relay of the key as the store reads them.
        let key_r = relays[12].key.clone().unwrap();
        let with = |step1: Step1, at: Option<i64>| {
            let mut out = relays.clone();
            for r in &mut out {
                if r.key.as_ref() == Some(&key_r) {
                    r.row = Some(row(&key_r, step1.clone(), at));
                }
            }
            out
        };
        let due_r = |rs: &[RelayEndpoint], now: i64, waits: &HashMap<EndpointKey, i64>| {
            due(rs, now, waits).iter().any(|d| d.key == key_r)
        };
        let by_path = Step1::ByPath;
        assert!(due_r(&with(by_path.clone(), Some(T - 31 * DAY)), T, &none));
        assert!(due_r(&with(by_path.clone(), Some(T - 30 * DAY)), T, &none));
        assert!(!due_r(&with(by_path.clone(), Some(T - 29 * DAY)), T, &none));
        assert!(!due_r(&with(by_path.clone(), Some(T + DAY)), T, &none));
        assert!(due_r(&with(by_path.clone(), None), T, &none));
        assert!(due_r(&with(Step1::NoResult, Some(T)), T, &none));
        let waits = HashMap::from([(key_r.clone(), T + DAY)]);
        assert!(!due_r(&relays, T + DAY - 1, &waits));
        assert!(due_r(&relays, T + DAY, &waits));
    }

    // Property: the random path is the scheme, host and port of the relay (the default port left out, as R6 writes
    // it), the parent path, then `bb-` and 16 lower-case hex digits; a parent path that makes the URL longer than R1
    // allows gives none. Source of truth: the step 1 row of docs/spec/census.md#alias-test, R1 and R6 of
    // docs/spec/census.md#url-rules; the URLs written out here.
    #[test]
    fn random_paths() {
        let url = |s: &str| canonical(s).unwrap();
        for (relay, parent, want) in [
            ("wss://a.example", "", "wss://a.example/bb-00000000000000ab"),
            (
                "wss://a.example/x",
                "",
                "wss://a.example/bb-00000000000000ab",
            ),
            (
                "ws://a.example:7777/v1/x",
                "/v1",
                "ws://a.example:7777/v1/bb-00000000000000ab",
            ),
            (
                "wss://a.example:443/r/s/t",
                "/r/s",
                "wss://a.example/r/s/bb-00000000000000ab",
            ),
        ] {
            assert_eq!(
                random_path(&url(relay), parent, 0xab).map(|u| u.as_str().to_owned()),
                Some(want.to_owned()),
                "{relay}"
            );
        }
        assert_eq!(
            random_path(&url("wss://a.example/x"), "", u64::MAX)
                .unwrap()
                .as_str(),
            "wss://a.example/bb-ffffffffffffffff"
        );
        let long = format!("/{}", "p".repeat(2_030));
        let relay = url(&format!("wss://a.example{long}/x"));
        assert_eq!(random_path(&relay, &long, 1), None);
    }
}
