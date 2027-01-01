//! Two addresses, one relay? Each address of a host and port that has more than one is asked the same as a path that nobody
//! made, at the same moment, and a `ws` address the same as its twin with TLS. What the answers prove is
//! `core::same_relay`; here stand the questions, one host and port at a time each.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::Answer;
use bigbrotr_core::same_relay::{Compared, Document, Seen, Shown, compare, folder};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::actor::FirstAnswer;
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, HttpUrl, NIP11, Step};
use bigbrotr_net::look::Look;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_compared::{Beside, Stored};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::admit;
use crate::date::unix_ms;

const EVERY: Duration = Duration::from_secs(20);
/// Hosts and ports that are compared at once.
const AT_ONCE: usize = 10;
/// The events of a question: as many on each side decide by their share.
const EVENTS: u32 = 20;
/// The newest events of a relay arrive while it is asked, so the question is about those before.
const BEFORE_S: i64 = 300;
/// What a made-up path answered serves the other addresses of its folder so long.
const KEPT_MS: i64 = 600_000;

/// Gets the document of an address.
pub(super) type Documents =
    Arc<dyn Fn(RelayUrl) -> std::pin::Pin<Box<dyn Future<Output = Document> + Send>> + Send + Sync>;

/// What a made-up path answered.
struct Kept {
    at_ms: i64,
    until: u64,
    url: RelayUrl,
    shown: Shown,
}

/// A host and one port of it.
type Port = (i32, u16);

/// The made-up paths of one host and port, by scheme and folder.
type AnyPaths = HashMap<(bool, String), Kept>;

/// Whom the questions go to.
#[derive(Clone)]
pub(super) struct Asks {
    pub(super) look: admit::Look,
    pub(super) documents: Documents,
    /// Each connection to an address is a check too.
    pub(super) checks: mpsc::UnboundedSender<(RelayId, Look)>,
}

/// The comparisons of the address `of` ended.
struct Done {
    port: Port,
    kept: AnyPaths,
    of: Stored,
    found: Vec<Found>,
}

/// An address whose turn it is, with its twin that has TLS.
struct Due {
    at_ms: i64,
    port: Port,
    of: Stored,
    with_tls: Option<RelayUrl>,
}

/// What one comparison found.
struct Found {
    beside: Beside,
    seen: Option<Seen>,
    folder: String,
}

pub(super) struct Comparisons {
    pg: Coordination,
    asks: Asks,
    /// What collect may ask at all.
    may: Box<dyn Fn(&RelayUrl) -> bool + Send + Sync>,
    ready: admit::Ready,
    kept: HashMap<Port, AnyPaths>,
    running: HashSet<Port>,
    jobs: JoinSet<Done>,
}

impl Comparisons {
    pub(super) fn new(
        pg: Coordination,
        asks: Asks,
        may: Box<dyn Fn(&RelayUrl) -> bool + Send + Sync>,
        ready: admit::Ready,
    ) -> Comparisons {
        Comparisons {
            pg,
            asks,
            may,
            ready,
            kept: HashMap::new(),
            running: HashSet::new(),
            jobs: JoinSet::new(),
        }
    }

    /// Until the role ends.
    pub(super) async fn run(mut self) {
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let done = tokio::select! {
                _ = tick.tick() => self.next().await,
                Some(Ok(Done { port, kept, of, found })) = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    self.running.remove(&port);
                    self.kept.insert(port, kept);
                    let written = self.write(&of, found).await;
                    match written {
                        Ok(()) => self.next().await,
                        e => e,
                    }
                }
            };
            if let Err(e) = done {
                tracing::warn!(error = %e, "the addresses of a host are compared later");
            }
        }
    }

    /// Starts the next comparison of each host and port that has one due. An address that has no connection left is asked
    /// later: here it would hold one of the few places for as long as it waits.
    async fn next(&mut self) -> Result<(), Error> {
        let now_ms = clock::now_ms();
        for of in self.kept.values_mut() {
            of.retain(|_, k| now_ms < k.at_ms + KEPT_MS);
        }
        self.kept.retain(|_, of| !of.is_empty());
        if self.jobs.len() >= AT_ONCE {
            return Ok(());
        }
        let mut ports: BTreeMap<Port, Vec<Stored>> = BTreeMap::new();
        for a in self.pg.addresses_to_compare().await? {
            if (self.may)(&a.url) {
                ports.entry((a.host, a.port())).or_default().push(a);
            }
        }
        // The only one on its port counts as a relay, with nothing to compare it with.
        for of in ports.values() {
            if let [alone] = of.as_slice()
                && !alone.is_counted
            {
                self.pg.compared(alone, &[], clock::now()).await?;
            }
        }
        let mut due: Vec<Due> = ports
            .into_iter()
            .filter(|(port, of)| of.len() > 1 && !self.running.contains(port))
            .filter_map(|(port, of)| {
                let is_ready = |n: &usize| {
                    let twin = twin(&of, *n).is_none_or(|t| (self.ready)(&t.url));
                    twin && of.get(*n).is_some_and(|a| (self.ready)(&a.url))
                };
                let turns = (0..of.len()).filter(is_ready).map(|n| (next_ms(&of, n), n));
                let (at_ms, n) = turns.min()?;
                let due = Due {
                    at_ms,
                    port,
                    of: of.get(n)?.clone(),
                    with_tls: twin(&of, n).map(|t| t.url.clone()),
                };
                (at_ms <= now_ms).then_some(due)
            })
            .collect();
        due.sort_by_key(|d| (d.at_ms, d.port));
        for Due {
            port, of, with_tls, ..
        } in due.into_iter().take(AT_ONCE - self.jobs.len())
        {
            self.running.insert(port);
            let mut kept = self.kept.remove(&port).unwrap_or_default();
            let asks = self.asks.clone();
            self.jobs.spawn(async move {
                let found = asks.all(&of, with_tls, &mut kept, now_ms).await;
                Done {
                    port,
                    kept,
                    of,
                    found,
                }
            });
        }
        Ok(())
    }

    async fn write(&self, of: &Stored, found: Vec<Found>) -> Result<(), Error> {
        let now = clock::now();
        let rows = after(of, found, unix_ms(now));
        self.pg.compared(of, &rows, now).await
    }
}

/// What the comparisons of `of` say after those that `found` something at `now_ms`. One that was left out on purpose waits
/// as long as the one that made it needless: without a row it would be due for ever.
fn after(of: &Stored, found: Vec<Found>, now_ms: i64) -> Vec<(Beside, Compared, String)> {
    let is_left_out = !found.iter().any(|f| f.beside == Beside::AnyPath);
    let mut rows: Vec<_> = found
        .into_iter()
        .map(|f| {
            let before = match f.beside {
                Beside::AnyPath => of.any_path,
                Beside::Tls => of.with_tls,
            };
            (f.beside, Compared::after(before, f.seen, now_ms), f.folder)
        })
        .collect();
    if is_left_out && let Some(next_ms) = rows.first().map(|(_, c, _)| c.next_ms) {
        let before = of.any_path.unwrap_or(Compared {
            seen: None,
            since_ms: now_ms,
            is_in_doubt: false,
            next_ms,
        });
        let waits = Compared { next_ms, ..before };
        rows.push((Beside::AnyPath, waits, of.folder.clone()));
    }
    rows
}

/// The address of `of` with TLS that has the path of the one at `n`, which has none.
fn twin(of: &[Stored], n: usize) -> Option<&Stored> {
    let a = of.get(n).filter(|a| !is_wss(&a.url))?;
    of.iter()
        .find(|b| is_wss(&b.url) && b.url.path() == a.url.path())
}

fn is_wss(url: &RelayUrl) -> bool {
    url.as_str().starts_with("wss:")
}

/// When the address at `n` is compared next: before all others while it never was.
fn next_ms(of: &[Stored], n: usize) -> i64 {
    let Some(a) = of.get(n) else { return i64::MAX };
    let any = a.any_path.map_or(0, |c| c.next_ms);
    match twin(of, n) {
        Some(_) => any.min(a.with_tls.map_or(0, |c| c.next_ms)),
        None => any,
    }
}

/// The address `url` of a path that nobody made, in `folder` of the host of `beside`.
fn any_path(beside: &RelayUrl, folder: &str) -> Option<RelayUrl> {
    let origin = beside.as_str().strip_suffix(beside.path())?;
    canonical(&format!(
        "{origin}{folder}/bb-{:016x}",
        RandomState::new().hash_one(0)
    ))
    .ok()
}

/// What a connection showed (`core::same_relay::Shown`); the document is asked only where the events need it.
fn shown(look: &Look) -> Shown {
    let status = match &look.outcome {
        Err(u) => match u.reason {
            DialError::Http(status) => Some(status),
            _ => None,
        },
        Ok(_) => None,
    };
    let answer = match (&look.outcome, &look.said) {
        (Err(u), _) => match &u.reason {
            DialError::Http(status) => Answer::of_http(*status, u.kept.retry_after.is_some()),
            DialError::Protocol => Answer::Error,
            _ => Answer::Silent,
        },
        (Ok(_), None) => Answer::Later,
        (Ok(_), Some(said)) => match &said.first {
            FirstAnswer::Event | FirstAnswer::Eose => Answer::Online,
            FirstAnswer::Closed(text) => Answer::of_closed(Closed::parse(text)),
            FirstAnswer::SlowDown => Answer::Later,
            FirstAnswer::Auth => Answer::AuthRequired,
            FirstAnswer::Silence if said.was_challenged => Answer::AuthRequired,
            FirstAnswer::Silence => Answer::Silent,
        },
    };
    let said = look.said.as_ref();
    Shown {
        answer,
        status,
        // Who wants a login and says so by a challenge alone ends no answer.
        is_whole: said.is_some_and(|s| s.is_whole) || answer == Answer::AuthRequired,
        events: said.map(|s| s.events.clone()).unwrap_or_default(),
        document: Document::Unknown,
    }
}

impl Asks {
    /// The comparisons of the address `of` that are due.
    async fn all(
        &self,
        of: &Stored,
        with_tls: Option<RelayUrl>,
        kept: &mut AnyPaths,
        now_ms: i64,
    ) -> Vec<Found> {
        let mut found = Vec::new();
        let mut seen = None;
        if let Some(twin) = with_tls {
            let until = until(now_ms);
            let mut a = self.ask(of, until).await;
            let mut b = shown(&(self.look)(twin.clone(), (EVENTS, Some(until))).await);
            seen = self.compared((&of.url, &mut a), (&twin, &mut b)).await;
            found.push(Found {
                beside: Beside::Tls,
                seen,
                folder: String::new(),
            });
        }
        // The same relay as its twin: no path that nobody made says more of it.
        if seen != Some(Seen::Same) {
            found.push(self.beside_any(of, kept, now_ms).await);
        }
        found
    }

    async fn beside_any(&self, of: &Stored, kept: &mut AnyPaths, now_ms: i64) -> Found {
        let own = folder(of.url.path()).to_owned();
        let folders = if own.is_empty() {
            vec![own]
        } else {
            vec![String::new(), own]
        };
        let mut found = Found {
            beside: Beside::AnyPath,
            seen: None,
            folder: String::new(),
        };
        for folder in folders {
            let key = (is_wss(&of.url), folder.clone());
            if !kept.contains_key(&key) {
                let Some(url) = any_path(&of.url, &folder) else {
                    break;
                };
                let until = until(now_ms);
                let shown = shown(&(self.look)(url.clone(), (EVENTS, Some(until))).await);
                let (at_ms, url) = (now_ms, url);
                kept.insert(
                    key.clone(),
                    Kept {
                        at_ms,
                        until,
                        url,
                        shown,
                    },
                );
            }
            let Some(any) = kept.get_mut(&key) else { break };
            let mut a = self.ask(of, any.until).await;
            found.seen = self
                .compared((&of.url, &mut a), (&any.url, &mut any.shown))
                .await;
            // No answer of the made-up path that serves nobody else.
            if matches!(any.shown.answer, Answer::Later | Answer::Silent) {
                kept.remove(&key);
            }
            match found.seen {
                // Another relay than the one of the root; its folder can have one for all its paths.
                Some(Seen::Different) => {}
                Some(Seen::Same) => {
                    found.folder = folder;
                    break;
                }
                _ => break,
            }
        }
        found
    }

    /// Asks the address `of`; the connection is a check of it.
    async fn ask(&self, of: &Stored, until: u64) -> Shown {
        let look = (self.look)(of.url.clone(), (EVENTS, Some(until))).await;
        let shown = shown(&look);
        // The receiver ends with the role.
        let _ = self.checks.send((of.relay, look));
        shown
    }

    /// With the documents, when a few events are the same: too few to prove one relay alone.
    async fn compared(
        &self,
        (a_url, a): (&RelayUrl, &mut Shown),
        (b_url, b): (&RelayUrl, &mut Shown),
    ) -> Option<Seen> {
        let seen = compare(a, b);
        if seen != Some(Seen::Alike) || a.events.is_empty() {
            return seen;
        }
        for (url, of) in [(a_url, &mut *a), (b_url, &mut *b)] {
            if of.document == Document::Unknown {
                of.document = (self.documents)(url.clone()).await;
            }
        }
        compare(a, b)
    }
}

fn until(now_ms: i64) -> u64 {
    u64::try_from(now_ms / 1_000 - BEFORE_S).unwrap_or(0)
}

/// What `url` answers to a request for its document (NIP-11), from its own host alone.
pub(super) async fn document(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Document {
    let mut get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
    loop {
        if get.url().relay().host() != url.host() {
            return Document::None;
        }
        get = match Box::pin(get.step(guard, resolver, table)).await {
            Ok(Step::Done(got)) => return same_form(&got.body),
            Ok(Step::Redirect { to, .. }) => to,
            Err(Fail::Http(status)) if status != 429 && status < 500 => return Document::None,
            Err(Fail::Redirect { .. }) => return Document::None,
            Err(Fail::Http(_) | Fail::Dial(_) | Fail::TooLarge) => return Document::Unknown,
        };
    }
}

/// The document without the spaces, the order and the two limits that some relays count on with the clock.
fn same_form(body: &[u8]) -> Document {
    let Ok(Value::Object(mut doc)) = serde_json::from_slice(body) else {
        return Document::None;
    };
    if let Some(Value::Object(limits)) = doc.get_mut("limitation") {
        limits.remove("created_at_lower_limit");
        limits.remove("created_at_upper_limit");
    }
    let text = Value::Object(doc).to_string();
    Document::Sha256(Sha256::digest(text).into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_net::actor::Unopened;
    use bigbrotr_net::addr::{Kind, TokioClock};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_store::testkit::TempDb;

    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn stored(url: &str) -> Stored {
        Stored {
            relay: RelayId(1),
            host: 1,
            url: canonical(url).unwrap(),
            by_hand: None,
            any_path: None,
            folder: String::new(),
            with_tls: None,
            is_counted: false,
        }
    }

    // Property: after each outcome of `Asks::all` an address is not due before the next time that the outcome gives: one hour
    // at least. So its questions go out once, whatever was known before. Source of truth: every outcome by hand, over what
    // every outcome of the day before left.
    #[test]
    fn no_address_is_due_for_ever() {
        let looks = [
            None,
            Some(Seen::Same),
            Some(Seen::Different),
            Some(Seen::Alike),
        ];
        let found = |beside, seen| Found {
            beside,
            seen,
            folder: String::new(),
        };
        let any = |seen| found(Beside::AnyPath, seen);
        // Alone, and beside its twin with TLS: the same as that one, it is not asked beside a made-up path.
        let alone = looks.map(|seen| vec![any(seen)]);
        let beside_twin = looks.into_iter().flat_map(|tls| match tls {
            Some(Seen::Same) => vec![vec![found(Beside::Tls, tls)]],
            _ => looks
                .map(|seen| vec![found(Beside::Tls, tls), any(seen)])
                .into(),
        });
        let (ws, wss) = (stored("ws://a.example"), stored("wss://a.example"));
        for (group, outcomes) in [
            (vec![ws.clone()], alone.into_iter().collect::<Vec<_>>()),
            (vec![ws, wss], beside_twin.collect()),
        ] {
            let copy = |found: &[Found]| -> Vec<Found> {
                let copy = |f: &Found| Found {
                    folder: f.folder.clone(),
                    ..*f
                };
                found.iter().map(copy).collect()
            };
            let told = |mut of: Stored, found: &[Found], now_ms: i64| {
                for (beside, compared, folder) in after(&of, copy(found), now_ms) {
                    match beside {
                        Beside::AnyPath => (of.any_path, of.folder) = (Some(compared), folder),
                        Beside::Tls => of.with_tls = Some(compared),
                    }
                }
                of
            };
            let due = |of: &Stored| {
                let mut group = group.clone();
                group[0] = of.clone();
                next_ms(&group, 0)
            };
            assert_eq!(due(&group[0]), 0);
            for before in &outcomes {
                let first = told(group[0].clone(), before, NOW);
                assert!(due(&first) >= NOW + 3_600_000, "{first:?}");
                for then in &outcomes {
                    let at_ms = due(&first);
                    let second = told(first.clone(), then, at_ms);
                    assert!(due(&second) >= at_ms + 3_600_000, "{first:?} {second:?}");
                }
            }
        }
    }

    // Property: ten hosts whose relays have no connection left hold no place of an eleventh: its addresses are compared while
    // the ten wait. Source of truth: the real table of connections, where a dial without one waits for minutes.
    #[tokio::test]
    async fn who_waits_for_a_connection_holds_no_place() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        pg.batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
               SELECT n, 'h' || n || '.example', 'clearnet' FROM generate_series(1, 11) n; \
             INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
               SELECT 'wss://h' || n || '.example' || path, 1, n, 'clearnet', 'active', now(), now(), 'event' \
               FROM generate_series(1, 11) n, unnest(ARRAY['', '/onyx']) path",
        )
        .await
        .unwrap();

        let clock = Arc::new(TokioClock::default());
        let table = Table::new(clock, &NetMetrics::default());
        table.history_pool(100);
        let all_used = clock::now_ms() + 3_600_000;
        for n in 1..=10 {
            for path in ["", "/onyx"] {
                let url = canonical(&format!("wss://h{n}.example{path}")).unwrap();
                table.told(&url, all_used, 0);
            }
        }
        let of = table.clone();
        let look: admit::Look = Arc::new(move |url, _| {
            let table = of.clone();
            Box::pin(async move {
                let ip = std::net::SocketAddr::from(([203, 0, 113, 9], 443));
                let _place = table.admit(&url, &[ip], Kind::Other).await;
                Look {
                    at_ms: 0,
                    outcome: Err(Unopened {
                        reason: DialError::Timeout,
                        kept: Default::default(),
                        phases: Default::default(),
                        peer: None,
                        families: Default::default(),
                    }),
                    server: None,
                    said: None,
                }
            })
        });
        let asks = Asks {
            look,
            documents: Arc::new(|_| Box::pin(async { Document::Unknown })),
            checks: mpsc::unbounded_channel().0,
        };
        let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
        let ready = Box::new(move |url: &RelayUrl| table.has_connection(url));
        let run = Comparisons::new(coordination, asks, Box::new(|_| true), ready).run();
        let looked = async {
            let sql = "SELECT count(*) FROM relay_compared c JOIN relay_url r ON r.id = c.relay_url_id WHERE r.host = $1";
            loop {
                let n: i64 = pg.query_one(sql, &[&11]).await.unwrap().get(0);
                if n == 2 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            () = run => unreachable!("it runs until the role ends"),
            () = looked => {}
            () = tokio::time::sleep(Duration::from_secs(30)) => panic!("the eleventh waits for the ten"),
        }
    }
}
