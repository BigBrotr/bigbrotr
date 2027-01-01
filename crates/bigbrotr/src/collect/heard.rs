//! What collecting sees of its relays, written down: each connection to one is a row of `relay_checks`, whatever it was
//! opened for, and live adds one for each hour in which it hears a relay. The rules are `core::relay_check`; here stand
//! the connections that wait for their first answer, and how each relay stood last. It opens no connection.

use std::collections::HashMap;

use bigbrotr_core::reading::{End, LooksAt, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::{Answer, Road, Silences, Standing, State};
use bigbrotr_core::url::Network;
use bigbrotr_core::{Access, RelayId, said};
use bigbrotr_net::actor::{Delivered, Dial, Ended, FirstAnswer, Opened, Unopened};
use bigbrotr_net::addr::Kind;
use bigbrotr_net::dial::{DialError, Dns, Family, Phases, Tcp};
use bigbrotr_store::writer::{OpenedFor, RelayCheck};

/// Live says once an hour that it hears a relay.
const HOUR_MS: i64 = 3_600_000;
/// A connection that could be the witness of a silence has this long to be answered.
const PATIENCE_MS: i64 = 60_000;

#[derive(Default)]
pub(super) struct Heard {
    relays: HashMap<RelayId, Relay>,
    /// As the last process left them: of the relays that had no connection yet.
    before: HashMap<RelayId, Standing>,
    changed: Vec<(RelayId, Standing)>,
    silences: Silences<Saw>,
}

struct Relay {
    network: Network,
    host: u32,
    standing: Standing,
    /// The time of its newest row.
    at_ms: i64,
    live: Open,
    reading: Open,
}

/// The newest socket for one purpose.
#[derive(Default)]
enum Open {
    #[default]
    No,
    /// It has no answer yet. `asks_auth`: only a challenge (NIP-42).
    Waits {
        at_ms: i64,
        of: Opened,
        asks_auth: bool,
    },
    Answered,
}

/// What one connection saw.
#[derive(Debug)]
struct Saw {
    relay: RelayId,
    at_ms: i64,
    opened_for: OpenedFor,
    answer: Answer,
    /// The answer came in words of the protocol.
    spoke: bool,
    /// What the connection went over, as far as it came.
    roads: Vec<Road>,
    detail: String,
    text: String,
    phases: Phases,
    answer_ms: Option<u32>,
    ip: Option<std::net::IpAddr>,
}

impl Saw {
    fn new(relay: RelayId, at_ms: i64, opened_for: OpenedFor, answer: Answer) -> Saw {
        Saw {
            relay,
            at_ms,
            opened_for,
            answer,
            spoke: true,
            roads: Vec::new(),
            detail: String::new(),
            text: String::new(),
            phases: Phases::default(),
            answer_ms: None,
            ip: None,
        }
    }

    fn over(mut self, network: Network, of: &Opened) -> Saw {
        let names = of.phases.dns_ms.map(|_| Road::Names);
        self.roads = names.into_iter().chain(road(network, of.family)).collect();
        self.phases = of.phases;
        self.ip = of.peer.map(|p| p.ip());
        self
    }
}

impl Heard {
    pub(super) fn new(before: Vec<(RelayId, Standing)>) -> Heard {
        Heard {
            before: before.into_iter().collect(),
            ..Heard::default()
        }
    }

    /// How the relays stand of which a row was given since the last call.
    pub(super) fn changed(&mut self) -> Vec<(RelayId, Standing)> {
        std::mem::take(&mut self.changed)
    }

    /// A dial of a relay, which is on `network` at `host`, ended at `now_ms`.
    pub(super) fn dialled(
        &mut self,
        d: &Dial,
        (network, host): (Network, u32),
        now_ms: i64,
    ) -> Vec<RelayCheck> {
        let r = self.relays.entry(d.relay).or_insert_with(|| Relay {
            network,
            host,
            standing: (self.before.remove(&d.relay)).unwrap_or(Standing::new(d.at_ms)),
            at_ms: i64::MIN,
            live: Open::No,
            reading: Open::No,
        });
        let (open, opened_for) = match d.kind {
            Kind::Live => (&mut r.live, OpenedFor::Live),
            _ => (&mut r.reading, OpenedFor::Reading),
        };
        match &d.outcome {
            Ok(of) => {
                *open = Open::Waits {
                    at_ms: d.at_ms,
                    of: *of,
                    asks_auth: false,
                };
                Vec::new()
            }
            Err(u) => {
                *open = Open::No;
                let Some((answer, detail)) = unopened(u) else {
                    return Vec::new();
                };
                let saw = Saw {
                    detail,
                    spoke: false,
                    roads: roads(network, u),
                    phases: u.phases,
                    ip: u.peer.map(|p| p.ip()),
                    ..Saw::new(d.relay, d.at_ms, opened_for, answer)
                };
                self.saw(saw, now_ms)
            }
        }
    }

    /// The first answer to the first question of a live connection; a later question on the same one says nothing new.
    pub(super) fn answered(
        &mut self,
        relay: RelayId,
        ms: Option<i64>,
        first: &FirstAnswer,
        now_ms: i64,
    ) -> Vec<RelayCheck> {
        let Some(r) = self.relays.get_mut(&relay) else {
            return Vec::new();
        };
        let Open::Waits {
            at_ms,
            of,
            asks_auth,
        } = &mut r.live
        else {
            return Vec::new();
        };
        let (answer, detail, text) = match first {
            FirstAnswer::Auth => {
                *asks_auth = true;
                return Vec::new();
            }
            FirstAnswer::Eose | FirstAnswer::Event => (Answer::Online, "", String::new()),
            FirstAnswer::Closed(text) => {
                let word = Closed::parse(text);
                (Answer::of_closed(word), word.label(), said::clean(text))
            }
            FirstAnswer::Silence if *asks_auth => (
                Answer::AuthRequired,
                Closed::AuthRequired.label(),
                String::new(),
            ),
            FirstAnswer::Silence => (Answer::Silent, "no-answer", String::new()),
        };
        let saw = Saw {
            detail: detail.to_owned(),
            text,
            answer_ms: match first {
                FirstAnswer::Silence => None,
                _ => ms.map(|ms| u32::try_from(ms.max(0)).unwrap_or(u32::MAX)),
            },
            ..Saw::new(relay, *at_ms, OpenedFor::Live, answer).over(r.network, of)
        };
        r.live = match answer {
            Answer::Online | Answer::AuthRequired => Open::Answered,
            _ => Open::No,
        };
        self.saw(saw, now_ms)
    }

    /// What a relay sent in some minutes, on either of its sockets: a connection of a reading that waits has its answer,
    /// and once an hour it is a row of its own.
    pub(super) fn delivered(&mut self, d: &Delivered, now_ms: i64) -> Vec<RelayCheck> {
        let Some(r) = self.relays.get_mut(&d.relay) else {
            return Vec::new();
        };
        // What comes after a proof of who we are does not say that the relay wants none.
        let answer = match r.standing.at(d.last_ms).state {
            State::AuthRequired => Answer::AuthRequired,
            _ => Answer::Online,
        };
        if let Open::Waits { at_ms, of, .. } = &r.reading
            && *at_ms <= d.last_ms
        {
            let saw = Saw::new(d.relay, *at_ms, OpenedFor::Reading, answer).over(r.network, of);
            r.reading = Open::Answered;
            return self.saw(saw, now_ms);
        }
        if !matches!(r.live, Open::Answered) || d.last_ms < r.at_ms.saturating_add(HOUR_MS) {
            return Vec::new();
        }
        // No connection was opened for it, so it is the witness of no silence.
        let row = self.row(Saw::new(d.relay, d.last_ms, OpenedFor::Live, answer));
        row.into_iter().collect()
    }

    /// A reading ended: its connection had its answer now, if none before.
    pub(super) fn ended(&mut self, e: &Ended, now_ms: i64) -> Vec<RelayCheck> {
        let Some(r) = self.relays.get_mut(&e.relay) else {
            return Vec::new();
        };
        if e.looks_at == LooksAt::Live {
            r.live = Open::No;
            return Vec::new();
        }
        let Open::Waits { at_ms, of, .. } = &r.reading else {
            return Vec::new();
        };
        let Some((answer, detail)) = reading_ended(e) else {
            return Vec::new();
        };
        let saw = Saw {
            detail,
            // An HTTP status is no word of the protocol.
            spoke: !matches!(
                e.end,
                End::Short {
                    reason: Reason::Http(_),
                    ..
                }
            ),
            ..Saw::new(e.relay, *at_ms, OpenedFor::Reading, answer).over(r.network, of)
        };
        r.reading = Open::Answered;
        self.saw(saw, now_ms)
    }

    pub(super) fn tick(&mut self, now_ms: i64) {
        self.silences.forget(now_ms, PATIENCE_MS);
    }

    /// The rows that the connection of `saw` gives now: its own, unless it is a silence that no witness makes count yet,
    /// and those of the silences that it is the witness of.
    fn saw(&mut self, mut saw: Saw, now_ms: i64) -> Vec<RelayCheck> {
        let Some(r) = self.relays.get(&saw.relay) else {
            return Vec::new();
        };
        let (host, at_ms) = (r.host, saw.at_ms);
        // What live hears is there and speaks to us: a no to another question, or a second connection that fails, is none
        // to all of it.
        let is_heard = matches!(r.live, Open::Answered) && saw.opened_for != OpenedFor::Live;
        let mut counts = match saw.answer {
            Answer::Silent if !is_heard => {
                let roads = saw.roads.clone();
                let silence = self.silences.silent(host, roads, (at_ms, now_ms), saw);
                return silence.and_then(|s| self.row(s)).into_iter().collect();
            }
            Answer::Silent => Vec::new(),
            _ => self.silences.answered(host, &saw.roads, at_ms),
        };
        let says_the_same = saw.answer.word() == r.standing.at(at_ms).state.word();
        if is_heard && saw.answer != Answer::Online && !says_the_same {
            saw.answer = Answer::Later;
        }
        counts.push(saw);
        counts.into_iter().filter_map(|saw| self.row(saw)).collect()
    }

    /// The row of `saw`; none for a silence that became known after a newer answer of its relay.
    fn row(&mut self, saw: Saw) -> Option<RelayCheck> {
        let host = self.relays.get(&saw.relay)?.host;
        let on_host = self.relays.values().filter(|r| r.host == host).count();
        let r = self.relays.get_mut(&saw.relay)?;
        if saw.answer == Answer::Silent && saw.at_ms <= r.at_ms {
            return None;
        }
        let on_host = u32::try_from(on_host).unwrap_or(u32::MAX);
        // An answer can become known after that of a connection that was opened later.
        r.at_ms = r.at_ms.max(saw.at_ms);
        r.standing = r.standing.after(saw.answer, saw.spoke, r.at_ms, on_host);
        self.changed.push((saw.relay, r.standing));
        Some(RelayCheck {
            relay: saw.relay,
            at_ms: saw.at_ms,
            opened_for: saw.opened_for,
            answer: saw.answer,
            detail: saw.detail,
            text: saw.text,
            state: r.standing.state,
            since_ms: r.standing.since_ms,
            until_ms: r.standing.until_ms,
            dns_ms: saw.phases.dns_ms,
            tcp_ms: saw.phases.tcp_ms,
            tls_ms: saw.phases.tls_ms,
            upgrade_ms: saw.phases.upgrade_ms,
            answer_ms: saw.answer_ms,
            ip: saw.ip,
        })
    }
}

/// The road of a connection to an address of `family`; `None` for a clearnet one that reached no address.
fn road(network: Network, family: Option<Family>) -> Option<Road> {
    match network {
        Network::Clearnet => family.map(|family| match family {
            Family::V4 => Road::V4,
            Family::V6 => Road::V6,
        }),
        Network::Tor => Some(Road::Tor),
        Network::I2p => Some(Road::I2p),
        Network::Loki => Some(Road::Loki),
    }
}

/// The roads of a dial that gave no WebSocket: the name server, and each family that it tried. A family for which this
/// machine has no route at all is no road of ours.
fn roads(network: Network, u: &Unopened) -> Vec<Road> {
    if network != Network::Clearnet {
        return road(network, None).into_iter().collect();
    }
    let is_of_names = matches!(u.reason, DialError::Dns(_) | DialError::Blocked { .. });
    let names = (is_of_names || u.phases.dns_ms.is_some()).then_some(Road::Names);
    let tried = [(u.families.v4, Road::V4), (u.families.v6, Road::V6)];
    let tried = tried.into_iter().filter_map(|(tcp, road)| match tcp {
        None | Some(Tcp::NotTried | Tcp::Monitor) => None,
        Some(Tcp::Ok | Tcp::Timeout | Tcp::PortClosed | Tcp::Unreachable) => Some(road),
    });
    let roads: Vec<Road> = names.into_iter().chain(tried).collect();
    // Its time was over before it had an address.
    if roads.is_empty() {
        vec![Road::Names]
    } else {
        roads
    }
}

/// What a dial that gave no WebSocket says of the relay; `None`: the fault is ours, or no connection was tried.
fn unopened(u: &Unopened) -> Option<(Answer, String)> {
    let silent = |detail: &str| Some((Answer::Silent, detail.to_owned()));
    match &u.reason {
        DialError::Http(status) => Some((
            Answer::of_http(*status, u.kept.retry_after.is_some()),
            format!("HTTP {status}"),
        )),
        DialError::Dns(Dns::NoName) => silent("no-name"),
        DialError::Dns(Dns::NoAnswer) => silent("no-address"),
        DialError::Dns(Dns::Error) => silent("dns"),
        DialError::Blocked { .. } => silent("private-address"),
        DialError::PortClosed => silent("port-closed"),
        DialError::Unreachable => silent("unreachable"),
        DialError::Timeout => silent("timeout"),
        DialError::Tls(why) => silent(&format!("tls: {why}")),
        DialError::Closed => silent("closed"),
        DialError::Protocol => Some((Answer::Error, "no-websocket".to_owned())),
        DialError::Dns(Dns::Failed)
        | DialError::NotApplicable
        | DialError::ProxyUnreachable
        | DialError::Monitor
        | DialError::Revisit
        | DialError::Paused(_) => None,
    }
}

/// What the end of a reading of the past says of the relay, when nothing came before; `None`: we stopped it.
fn reading_ended(e: &Ended) -> Option<(Answer, String)> {
    let online = match e.access {
        Access::Anon => Answer::Online,
        Access::Auth => Answer::AuthRequired,
    };
    let End::Short { reason, .. } = e.end else {
        return Some((online, String::new()));
    };
    let answer = match reason {
        Reason::Said(word) => Answer::of_closed(word),
        Reason::Http(status) => Answer::of_http(status, false),
        Reason::TooOld
        | Reason::TooLarge
        | Reason::GaveNothing
        | Reason::GaveOthers
        | Reason::BadEvents => online,
        Reason::ConnectionLost | Reason::NoAnswer => Answer::Silent,
        Reason::TurnOver | Reason::Stopped | Reason::Paused | Reason::Lost => return None,
    };
    Some((answer, reason.word()))
}

#[cfg(test)]
mod tests;
