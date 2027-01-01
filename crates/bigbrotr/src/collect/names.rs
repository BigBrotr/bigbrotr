//! The first look at an address that somebody named. Names come from everywhere and cost nothing (`core::named`), so they
//! wait in a table of their own, which also says who is asked next (`store::pg::rows::named_url`). An answer in words of the
//! protocol makes a relay of an address, and collect reads it from then on. This is the only way in for an address that no
//! person gave.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::clock;
use bigbrotr_core::relay_check::next_first_look;
use bigbrotr_core::relay_turns::domain;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::actor::FirstAnswer;
use bigbrotr_net::dial::DialError;
use bigbrotr_net::look;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::named_url::{Due, Waits};
use bigbrotr_store::{Error, Store};
use tokio::task::JoinSet;

use super::admit::Look;
use crate::date::unix_ms;

/// The first looks that run at once on each `Side`.
const AT_ONCE: usize = 20;
/// How often the next names are read, and how many over the clearnet and over the other networks: 50 looks a second, and the
/// pace of this machine is below that.
const EVERY: Duration = Duration::from_secs(20);
const NEXT: u32 = 1_000;
/// How often it is read who lists which address: the lists and the ranking change once a night.
const TRUST_EVERY: Duration = Duration::from_hours(1);
/// How long a domain that had looks begins after as many turns.
const HAD_FOR: Duration = Duration::from_hours(1);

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

/// Writes each hour how much the pubkeys are trusted that list each name. A read that fails leaves the one before: the order
/// is then an hour older.
pub(super) async fn keep_trust(store: Arc<Store>, pg: Arc<Coordination>) {
    let mut tick = tokio::time::interval(TRUST_EVERY);
    loop {
        tick.tick().await;
        let written = async { pg.names_trust(&store.relay_trust().await?).await };
        if let Err(e) = written.await {
            tracing::warn!(error = %e, "who lists which relay could not be read");
        }
    }
}

/// Over the clearnet, or over the other networks: an address there can take 40 s, and neither holds the other.
struct Side {
    networks: Vec<Network>,
    /// The next ones, the first one first, each with a door of its own.
    next: VecDeque<Due>,
    /// The looks that run: the address, and its door.
    asked: HashMap<String, (String, u16)>,
}

impl Side {
    fn of(networks: Vec<Network>) -> Side {
        Side {
            networks,
            next: VecDeque::new(),
            asked: HashMap::new(),
        }
    }
}

fn door(url: &RelayUrl) -> (String, u16) {
    (url.host().to_owned(), url.port())
}

pub(super) struct Names {
    pg: Arc<Coordination>,
    look: Look,
    sides: [Side; 2],
    /// The looks of each domain in this hour.
    had: HashMap<String, i64>,
    looks: JoinSet<(Due, look::Look)>,
}

impl Names {
    /// `networks`: those that collect may ask at all.
    pub(super) fn new(
        pg: Arc<Coordination>,
        look: Look,
        networks: impl IntoIterator<Item = Network>,
    ) -> Names {
        let (clearnet, others) = networks.into_iter().partition(|n| *n == Network::Clearnet);
        Names {
            pg,
            look,
            sides: [clearnet, others].map(Side::of),
            had: HashMap::new(),
            looks: JoinSet::new(),
        }
    }

    /// Until the role ends. What PostgreSQL does not take now is asked again later: nothing of it is lost but the look.
    pub(super) async fn run(mut self) {
        let mut tick = tokio::time::interval(EVERY);
        let mut hour = tokio::time::interval(HAD_FOR);
        for of in [&mut tick, &mut hour] {
            of.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        }
        loop {
            let done = tokio::select! {
                _ = tick.tick() => self.read().await,
                _ = hour.tick() => {
                    self.had.clear();
                    Ok(())
                }
                Some(Ok((due, look))) = self.looks.join_next(), if !self.looks.is_empty() => {
                    for side in &mut self.sides {
                        side.asked.remove(due.url.as_str());
                    }
                    self.told(&due, &look).await
                }
            };
            if let Err(e) = done {
                tracing::warn!(error = %e, "the addresses that wait for a first answer: a step is left out");
            }
            self.ask();
        }
    }

    async fn read(&mut self) -> Result<(), Error> {
        let now = clock::now();
        for side in &mut self.sides {
            if !side.networks.is_empty() {
                let next = self.pg.names_next(now, &side.networks, &self.had, NEXT);
                side.next = next.await?.into();
            }
        }
        Ok(())
    }

    fn ask(&mut self) {
        for side in &mut self.sides {
            let shut: HashSet<(String, u16)> = side.asked.values().cloned().collect();
            side.next.retain(|due| !shut.contains(&door(&due.url)));
            let free = AT_ONCE.saturating_sub(side.asked.len());
            for due in side.next.drain(..free.min(side.next.len())) {
                *self.had.entry(domain(&due.url).to_owned()).or_default() += 1;
                side.asked
                    .insert(due.url.as_str().to_owned(), door(&due.url));
                let look = (self.look)(due.url.clone(), (1, None));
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
