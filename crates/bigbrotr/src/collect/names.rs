//! The first look at an address that somebody named. Names come from everywhere and cost nothing (`core::named`), so they
//! wait in a table of their own, which also says who is asked next (`store::pg::rows::named_url`). An answer in words of the
//! protocol makes a relay of an address, and collect reads it from then on. This is the only way in for an address that no
//! person gave.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::relay_check::next_first_look;
use bigbrotr_core::relay_turns::domain;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::actor::FirstAnswer;
use bigbrotr_net::dial::DialError;
use bigbrotr_net::look;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::named_url::{Due, Waits};
use bigbrotr_store::{Error, Store};
use tokio::task::JoinSet;

use super::admit::{Look, Ready};
use crate::date::unix_ms;

/// The first looks that run at once on each `Side`.
const AT_ONCE: usize = 20;
/// How often the next names are read, and how many over the clearnet and over the other networks: 50 looks a second, and the
/// pace of this machine is below that.
const EVERY: Duration = Duration::from_secs(20);
const NEXT: u32 = 1_000;
/// How often it is read who lists which address: the lists and the ranking change once a night.
const TRUST_EVERY: Duration = Duration::from_hours(1);
/// The wait of an address of which a look told nothing, as its name server did not answer or its host is paused. It is no
/// failure of the address, so it does not grow; without it the next read would ask again.
const TOLD_NOTHING: Duration = Duration::from_mins(10);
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

/// What became of an address after a look.
pub(crate) enum Told {
    Relay(RelayId),
    Waits {
        reason: String,
        next_at: SystemTime,
    },
    /// The look says nothing of it.
    Nothing,
}

/// Writes what the `look` at the address `due` says.
pub(crate) async fn told(
    pg: &Coordination,
    due: &Due,
    look: &look::Look,
    now: SystemTime,
) -> Result<Told, Error> {
    let first = first(look);
    let Some((of, waits)) = waits(&first, due, now) else {
        let relay = pg.name_answered(&due.url, now).await?;
        return Ok(Told::Relay(relay));
    };
    match of {
        Of::Door => pg.door_shut(&due.url, waits).await?,
        Of::Name => pg.name_waits(&due.url, waits).await?,
    }
    Ok(match first {
        First::Nothing => Told::Nothing,
        _ => Told::Waits {
            reason: waits.reason.to_owned(),
            next_at: waits.next_at,
        },
    })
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
    ready: Ready,
    sides: [Side; 2],
    /// The looks of each domain in this hour.
    had: HashMap<String, i64>,
    looks: JoinSet<(Due, look::Look)>,
}

impl Names {
    /// `networks`: those that collect may ask at all.
    pub(super) fn new(
        pg: Arc<Coordination>,
        (look, ready): (Look, Ready),
        networks: impl IntoIterator<Item = Network>,
    ) -> Names {
        let (clearnet, others) = networks.into_iter().partition(|n| *n == Network::Clearnet);
        Names {
            pg,
            look,
            ready,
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
                    told(&self.pg, &due, &look, clock::now()).await.map(drop)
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
            while side.asked.len() < AT_ONCE
                && let Some(due) = side.next.pop_front()
            {
                // Its host has no connection left: the next read has it again, and another one takes the place.
                if !(self.ready)(&due.url) {
                    continue;
                }
                *self.had.entry(domain(&due.url).to_owned()).or_default() += 1;
                side.asked
                    .insert(due.url.as_str().to_owned(), door(&due.url));
                let look = (self.look)(due.url.clone(), (1, None));
                self.looks.spawn(async move { (due, look.await) });
            }
        }
    }
}

/// What waits after a look: the address alone, or all that are behind its door.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Name,
    Door,
}

/// How long it waits after a look at `now`; `None`: it is a relay. Each other outcome has a wait, else the next read would
/// ask again, for ever.
fn waits<'a>(first: &'a First, due: &Due, now: SystemTime) -> Option<(Of, Waits<'a>)> {
    let (of, since, reason) = match first {
        First::Relay => return None,
        First::Shut(reason) => (Of::Door, due.door_since, *reason),
        First::Waits(reason) => (Of::Name, due.failing_since, reason.as_str()),
        First::Nothing => (Of::Door, due.door_since, "not-known"),
    };
    let since = since.unwrap_or(now);
    let next_at = match first {
        First::Nothing => now + TOLD_NOTHING,
        _ => {
            let next_ms = next_first_look(unix_ms(since), unix_ms(now));
            SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(next_ms).unwrap_or(0))
        }
    };
    let waits = Waits {
        since,
        next_at,
        reason,
    };
    Some((of, waits))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: an address that is no relay after its look waits: ten minutes when the look told nothing, else an hour at
    // least, and as long as it has failed. Source of truth: each outcome by hand.
    #[test]
    fn every_look_leaves_a_wait() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let due = |since: Option<Duration>| Due {
            url: bigbrotr_core::url::canonical("wss://a.example").unwrap(),
            failing_since: since.map(|d| now - d),
            door_since: since.map(|d| now - d),
        };
        let (minutes, hour, day) = (
            Duration::from_mins(10),
            Duration::from_hours(1),
            Duration::from_hours(24),
        );
        for (first, of, at_first, after_a_day) in [
            (First::Nothing, Of::Door, minutes, minutes),
            (First::Shut("timeout"), Of::Door, hour, day),
            (First::Waits("HTTP 404".to_owned()), Of::Name, hour, day),
        ] {
            for (since, wait) in [(None, at_first), (Some(day), after_a_day)] {
                let (what, waits) = waits(&first, &due(since), now).unwrap();
                assert_eq!((what, waits.next_at), (of, now + wait), "{first:?}");
            }
        }
        assert_eq!(waits(&First::Relay, &due(None), now), None);
    }
}
