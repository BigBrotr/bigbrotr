//! The first look at an address that somebody named. Names come from everywhere and cost nothing (`core::named`), so they
//! wait in a table of their own (`named_url`), and who is asked next is `core::relay_turns`. An answer in words of the
//! protocol makes a relay of an address, and collect reads it from then on. This is the only way in for an address that no
//! person gave.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::relay_check::next_first_look;
use bigbrotr_core::relay_turns::{self, Named};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::actor::FirstAnswer;
use bigbrotr_net::dial::DialError;
use bigbrotr_net::look;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::named_url::{Due, Waits};
use bigbrotr_store::{Error, Store};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::admit::Look;
use crate::config::CollectShare;
use crate::date::unix_ms;

/// The first looks that run at once, over the clearnet and over the other networks: an address there can take 40 s, and
/// neither holds the other.
const AT_ONCE: usize = 20;
/// How often the names that are due are read.
const EVERY: Duration = Duration::from_secs(20);
/// How often it is read who lists which address, and whether there are too many: the lists and the ranking change once a
/// night.
const TRUST_EVERY: Duration = Duration::from_hours(1);

fn is_over_clearnet(url: &RelayUrl) -> bool {
    url.network() == Network::Clearnet
}

/// The place in its list: a name has no number of its own yet.
fn at(id: RelayId) -> Option<usize> {
    usize::try_from(id.0).ok()
}

fn named<'a>(names: impl Iterator<Item = &'a Due>, trust: &HashMap<String, f64>) -> Vec<Named<'a>> {
    (0..)
        .zip(names)
        .map(|(n, d)| Named {
            id: RelayId(n),
            door: (d.url.host(), d.url.port()),
            domain: relay_turns::domain(&d.url),
            is_by_hand: d.is_by_hand,
            was_read: false,
            counts_as: None,
            trust: trust.get(d.url.as_str()).copied().unwrap_or(0.0),
            named_ms: unix_ms(d.named_at),
        })
        .collect()
}

/// What the first look says of an address.
#[derive(Debug, PartialEq, Eq)]
enum First {
    /// It speaks the protocol.
    Relay,
    /// Its host and port did not open: no address there can answer.
    Shut(&'static str),
    /// Something is there, and it is no relay; or it says nothing.
    Waits(String),
    /// The fault is ours, or a pause of its host: nothing is known.
    Nothing,
}

fn first(look: &look::Look) -> First {
    let said = match (&look.outcome, &look.said) {
        (Err(u), _) => {
            return match &u.reason {
                DialError::Dns(bigbrotr_net::dial::Dns::Failed)
                | DialError::NotApplicable
                | DialError::ProxyUnreachable
                | DialError::Monitor
                | DialError::Revisit
                | DialError::Paused(_) => First::Nothing,
                DialError::Dns(_) => First::Shut("no-address"),
                DialError::Blocked { .. } => First::Shut("private-address"),
                DialError::PortClosed => First::Shut("port-closed"),
                DialError::Unreachable => First::Shut("unreachable"),
                DialError::Timeout => First::Shut("timeout"),
                DialError::Tls(_) => First::Shut("tls"),
                DialError::Closed => First::Shut("closed"),
                DialError::Http(status) => First::Waits(format!("HTTP {status}")),
                DialError::Protocol => First::Waits("no-websocket".to_owned()),
            };
        }
        (Ok(_), None) => return First::Nothing,
        (Ok(_), Some(said)) => said,
    };
    match said.first {
        _ if said.was_forged => First::Waits("forged-event".to_owned()),
        FirstAnswer::Silence if !said.was_challenged => First::Waits("no-answer".to_owned()),
        _ => First::Relay,
    }
}

/// How much the pubkeys that list an address are trusted, by its URL (`relay_turns::Named::trust`).
pub(super) type Trust = Arc<HashMap<String, f64>>;

/// Keeps `to` at who lists which address. A read that fails leaves the one before: the order is then an hour older.
pub(super) async fn keep_trust(store: Arc<Store>, to: watch::Sender<Trust>) {
    let mut tick = tokio::time::interval(TRUST_EVERY);
    loop {
        tick.tick().await;
        match store.relay_trust().await {
            Ok(rows) => drop(to.send_replace(Arc::new(rows.into_iter().collect()))),
            Err(e) => tracing::warn!(error = %e, "who lists which relay could not be read"),
        }
    }
}

/// The names that a collect of `share` keeps: about 300 bytes each in its memory, when all are due, and 2 % of it.
pub(super) fn most(share: CollectShare) -> usize {
    usize::try_from(share.bytes / 50 / 300).unwrap_or(usize::MAX)
}

/// A first look that runs.
struct Asked {
    door: (String, u16),
    is_clearnet: bool,
}

pub(super) struct Names {
    pg: Coordination,
    look: Look,
    /// What collect may ask at all: the networks of its file, and nobody who asked to be left alone.
    may: Box<dyn Fn(&RelayUrl) -> bool + Send + Sync>,
    /// The names that the table keeps, from the memory of collect.
    most: usize,
    due: Vec<Due>,
    asked: HashMap<String, Asked>,
    /// The looks of each domain in this hour.
    had: HashMap<String, usize>,
    looks: JoinSet<(Due, look::Look)>,
}

impl Names {
    pub(super) fn new(
        pg: Coordination,
        look: Look,
        may: Box<dyn Fn(&RelayUrl) -> bool + Send + Sync>,
        most: usize,
    ) -> Names {
        Names {
            pg,
            look,
            may,
            most,
            due: Vec::new(),
            asked: HashMap::new(),
            had: HashMap::new(),
            looks: JoinSet::new(),
        }
    }

    /// Until the role ends. What PostgreSQL does not take now is asked again later: nothing of it is lost but the look.
    pub(super) async fn run(mut self, trust: watch::Receiver<Trust>) {
        let mut tick = tokio::time::interval(EVERY);
        let mut hour = tokio::time::interval(TRUST_EVERY);
        for of in [&mut tick, &mut hour] {
            of.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        }
        loop {
            let done = tokio::select! {
                _ = tick.tick() => self.read().await,
                _ = hour.tick() => {
                    self.had.clear();
                    let trust = trust.borrow().clone();
                    self.leave(&trust).await
                }
                Some(Ok((due, look))) = self.looks.join_next(), if !self.looks.is_empty() => {
                    self.asked.remove(due.url.as_str());
                    self.told(&due, &look).await
                }
            };
            if let Err(e) = done {
                tracing::warn!(error = %e, "the addresses that wait for a first answer: a step is left out");
            }
            let trust = trust.borrow().clone();
            self.ask(&trust);
        }
    }

    async fn read(&mut self) -> Result<(), Error> {
        let mut due = self.pg.names_due(clock::now()).await?;
        due.retain(|d| (self.may)(&d.url) && !self.asked.contains_key(d.url.as_str()));
        self.due = due;
        Ok(())
    }

    /// Makes room, when there are more names than `most`.
    async fn leave(&mut self, trust: &HashMap<String, f64>) -> Result<(), Error> {
        let all = self.pg.names(self.most).await?;
        let out = relay_turns::leave(&named(all.iter(), trust), self.most);
        let out: Vec<&str> = out
            .iter()
            .filter_map(|id| Some(all.get(at(*id)?)?.url.as_str()))
            .collect();
        if !out.is_empty() {
            tracing::info!(
                names = out.len(),
                "more addresses wait for a first answer than there is room: some leave"
            );
            self.pg.names_out(&out).await?;
        }
        Ok(())
    }

    fn ask(&mut self, trust: &HashMap<String, f64>) {
        for is_clearnet in [true, false] {
            let running = self
                .asked
                .values()
                .filter(|a| a.is_clearnet == is_clearnet)
                .count();
            let free = AT_ONCE.saturating_sub(running);
            if free == 0 {
                continue;
            }
            let shut: HashSet<(&str, u16)> = self
                .asked
                .values()
                .map(|a| (a.door.0.as_str(), a.door.1))
                .collect();
            let can: Vec<Due> = self
                .due
                .iter()
                .filter(|d| {
                    is_over_clearnet(&d.url) == is_clearnet
                        && !shut.contains(&(d.url.host(), d.url.port()))
                })
                .cloned()
                .collect();
            let next = relay_turns::first_looks(&named(can.iter(), trust), &self.had, free);
            for due in next.iter().filter_map(|id| can.get(at(*id)?)) {
                self.due.retain(|d| d.url != due.url);
                *self
                    .had
                    .entry(relay_turns::domain(&due.url).to_owned())
                    .or_default() += 1;
                let door = (due.url.host().to_owned(), due.url.port());
                self.asked
                    .insert(due.url.as_str().to_owned(), Asked { door, is_clearnet });
                let (due, look) = (due.clone(), (self.look)(due.url.clone()));
                self.looks.spawn(async move { (due, look.await) });
            }
        }
    }

    async fn told(&mut self, due: &Due, look: &look::Look) -> Result<(), Error> {
        let now = clock::now();
        let wait = |since: Option<SystemTime>| {
            let since = since.unwrap_or(now);
            let next_ms = next_first_look(unix_ms(since), unix_ms(now));
            let next_ms = u64::try_from(next_ms).unwrap_or(0);
            (
                since,
                SystemTime::UNIX_EPOCH + Duration::from_millis(next_ms),
            )
        };
        match first(look) {
            First::Relay => self.pg.name_answered(&due.url, now).await.map(drop),
            First::Shut(reason) => {
                let (since, next_at) = wait(due.door_since);
                let waits = Waits {
                    since,
                    next_at,
                    reason,
                };
                self.pg.door_shut(&due.url, waits).await
            }
            First::Waits(reason) => {
                let (since, next_at) = wait(due.failing_since);
                let reason = &reason;
                self.pg
                    .name_waits(
                        &due.url,
                        Waits {
                            since,
                            next_at,
                            reason,
                        },
                    )
                    .await
            }
            First::Nothing => Ok(()),
        }
    }
}
