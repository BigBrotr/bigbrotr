//! What collecting sees of its relays, written down: each connection to one is a row of `relay_checks`, whatever it was
//! opened for, and live adds one for each hour in which it hears a relay. The rules are `core::relay_check`; here stand
//! the connections that wait for their first answer, and how each relay stood last. It opens no connection.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::reading::{End, LooksAt, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::{Answer, Check, Line, Road, Standing, State, every_ms};
use bigbrotr_core::url::Network;
use bigbrotr_core::{Access, RelayId, said};
use bigbrotr_net::actor::{Delivered, Dial, Ended, FirstAnswer, Opened, Unopened};
use bigbrotr_net::addr::Kind;
use bigbrotr_net::dial::{DialError, Dns, Family, Phases, Tcp};
use bigbrotr_net::look::Look;
use bigbrotr_store::writer::{OpenedFor, RelayCheck};

/// Live says once an hour that it hears a relay.
const HOUR_MS: i64 = 3_600_000;
/// A silence is known this long after its connection was opened, at most.
const PATIENCE_MS: i64 = 60_000;
/// A connection that gave no row: what stood online is asked again after this long, all else after an hour.
const AGAIN_MS: i64 = 60_000;
/// The first connections for the check alone come so long after a start.
const START_MS: i64 = 600_000;
/// A silence is weighed against as many other hosts at least, when so many stand online.
const OTHERS: u64 = 4;
/// So many hosts in a row that are silent, with none that answers, are a fault of our own line.
const LINE: usize = 4;
/// One round of them serves all silences of this time. The next silence of a run comes as long after the one before, and
/// finds the others asked within the two minutes of `relay_check::Line`.
const ROUND_MS: i64 = 60_000;
/// Others are asked beside the silences of a relay so long: then it has its word, or asking them more gives it none until
/// its state has run out.
const YOUNG_MS: i64 = 600_000;

#[derive(Default)]
pub(super) struct Heard {
    relays: HashMap<RelayId, Relay>,
    /// As the last process left them: of the relays that had no connection yet.
    before: HashMap<RelayId, Standing>,
    changed: Vec<(RelayId, Standing)>,
    line: Line,
    /// When `due` was asked first.
    start_ms: Option<i64>,
    /// The relays that have a connection for the check alone now.
    looks: HashSet<RelayId>,
    others: Others,
}

/// The relays that are asked beside a silence.
#[derive(Default)]
struct Others {
    /// Those that wait for their connection.
    waits: HashSet<RelayId>,
    /// When they were chosen last, and whether there was one.
    chosen: Option<(i64, bool)>,
}

struct Relay {
    network: Network,
    host: u32,
    standing: Standing,
    /// The time of its newest row.
    at_ms: i64,
    /// The first silence since it last said something.
    silent_ms: Option<i64>,
    /// Its last connection gave no row: the next one is then, whatever its standing says.
    again_ms: Option<i64>,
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
pub(crate) struct Saw {
    relay: RelayId,
    at_ms: i64,
    opened_for: OpenedFor,
    /// Of a connection of its own; else live heard it on one that is open for long.
    is_new: bool,
    pub(crate) answer: Answer,
    /// The answer came in words of the protocol.
    spoke: bool,
    /// What the connection went over, as far as it came.
    roads: Vec<Road>,
    pub(crate) detail: String,
    pub(crate) text: String,
    pub(crate) phases: Phases,
    pub(crate) answer_ms: Option<u32>,
    pub(crate) ip: Option<std::net::IpAddr>,
}

impl Saw {
    fn new(relay: RelayId, at_ms: i64, opened_for: OpenedFor, answer: Answer) -> Saw {
        Saw {
            relay,
            at_ms,
            opened_for,
            is_new: true,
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

    /// A dial of a relay, which is on `network` at `host`, ended.
    pub(super) fn dialled(&mut self, d: &Dial, (network, host): (Network, u32)) -> Vec<RelayCheck> {
        let r = self.relay(d.relay, (network, host), d.at_ms);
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
                let saw = dial_failed(d.relay, (d.at_ms, opened_for), network, u);
                saw.map_or_else(Vec::new, |saw| self.saw(saw))
            }
        }
    }

    /// The first answer to the first question of a live connection; a later question on the same one says nothing new.
    pub(super) fn answered(
        &mut self,
        relay: RelayId,
        ms: Option<i64>,
        first: &FirstAnswer,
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
        if *first == FirstAnswer::Auth {
            *asks_auth = true;
            return Vec::new();
        }
        let (answer, detail, text) = said_first(first, *asks_auth);
        let saw = Saw {
            detail: detail.to_owned(),
            text,
            answer_ms: match first {
                FirstAnswer::Silence | FirstAnswer::SlowDown => None,
                _ => ms.map(|ms| u32::try_from(ms.max(0)).unwrap_or(u32::MAX)),
            },
            ..Saw::new(relay, *at_ms, OpenedFor::Live, answer).over(r.network, of)
        };
        r.live = match answer {
            Answer::Online | Answer::AuthRequired => Open::Answered,
            _ => Open::No,
        };
        self.saw(saw)
    }

    /// What a relay sent in some minutes, on either of its sockets: a connection of a reading that waits has its answer,
    /// and once an hour it is a row of its own.
    pub(super) fn delivered(&mut self, d: &Delivered) -> Vec<RelayCheck> {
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
            return self.saw(saw);
        }
        if !matches!(r.live, Open::Answered) || d.last_ms < r.at_ms.saturating_add(HOUR_MS) {
            return Vec::new();
        }
        // No connection was opened for it, so it says nothing of our line.
        let saw = Saw {
            is_new: false,
            ..Saw::new(d.relay, d.last_ms, OpenedFor::Live, answer)
        };
        self.row(saw, 1.0).into_iter().collect()
    }

    /// A reading ended: its connection had its answer now, if none before.
    pub(super) fn ended(&mut self, e: &Ended) -> Vec<RelayCheck> {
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
        self.saw(saw)
    }

    /// Which of `relays`, those that collect reads, get a connection for the check alone now, so that `most` have one: first
    /// those that are asked beside a silence, then who waits longest. Each comes with what `of` gives; one that has nothing
    /// there takes no place: it left the registry, or waits for a connection.
    pub(super) fn due<T>(
        &mut self,
        now_ms: i64,
        most: usize,
        relays: Vec<RelayId>,
        of: impl Fn(RelayId) -> Option<T>,
    ) -> Vec<(RelayId, T)> {
        // Live and the past connect to nearly all of them by themselves after a start.
        let start_ms = *self.start_ms.get_or_insert(now_ms) + START_MS;
        let mut due: Vec<_> = relays
            .into_iter()
            .filter(|r| !self.looks.contains(r))
            .filter_map(|r| {
                let at_ms = match (self.relays.get(&r), self.before.get(&r)) {
                    (Some(of), _) => of.again_ms.unwrap_or(of.standing.next_ms),
                    (None, Some(standing)) => standing.next_ms.max(start_ms),
                    (None, None) => start_ms,
                };
                let is_other = self.others.waits.contains(&r);
                (is_other || at_ms <= now_ms).then_some((!is_other, at_ms, r))
            })
            .collect();
        due.sort_unstable();
        let mut out = Vec::new();
        for (.., r) in due {
            if self.looks.len() >= most {
                break;
            }
            if let Some(of) = of(r) {
                self.others.waits.remove(&r);
                self.looks.insert(r);
                out.push((r, of));
            }
        }
        out
    }

    /// The newest silence, when our own line looks cut (`Line::is_cut`).
    pub(super) fn is_cut(&self) -> Option<i64> {
        self.line.is_cut(LINE)
    }

    /// What a connection for the check alone saw of a relay, which is on `network` at `host`; no place: it left the registry
    /// in the meantime.
    pub(super) fn looked(
        &mut self,
        relay: RelayId,
        look: &Look,
        place: Option<(Network, u32)>,
        now_ms: i64,
    ) -> Vec<RelayCheck> {
        self.looks.remove(&relay);
        let Some(place) = place else {
            return Vec::new();
        };
        let r = self.relay(relay, place, look.at_ms);
        r.again_ms = Some(now_ms + AGAIN_MS);
        let answered_before = r.standing.answered_ms.is_some();
        let saw = saw_in(relay, look, place.0, answered_before);
        saw.map_or_else(Vec::new, |saw| self.saw(saw))
    }

    /// Too few others answered beside a silence of `host`: some that stand online are asked, each on a host of its own, and
    /// those of which the last row is the oldest. One round for all silences of `ROUND_MS`.
    /// Whether there is one.
    fn ask_others(&mut self, host: u32, now_ms: i64) -> bool {
        if let Some((at_ms, is_any)) = self.others.chosen
            && now_ms < at_ms + ROUND_MS
        {
            return is_any;
        }
        let mut online: Vec<_> = self
            .relays
            .iter()
            .filter(|(_, r)| r.host != host && r.silent_ms.is_none())
            .filter(|(_, r)| r.standing.at(now_ms).state == State::Online)
            .map(|(id, r)| (r.at_ms, r.host, *id))
            .collect();
        online.sort_unstable();
        let mut hosts = HashSet::new();
        online.retain(|(_, host, _)| hosts.insert(*host));
        let waits: HashSet<RelayId> = online
            .into_iter()
            .take(usize::try_from(OTHERS).unwrap_or(0))
            .map(|(.., id)| id)
            .collect();
        let is_any = !waits.is_empty();
        self.others = Others {
            waits,
            chosen: Some((now_ms, is_any)),
        };
        is_any
    }

    /// `relay`, which begins where the last process left it.
    fn relay(&mut self, relay: RelayId, (network, host): (Network, u32), at_ms: i64) -> &mut Relay {
        self.relays.entry(relay).or_insert_with(|| Relay {
            network,
            host,
            standing: (self.before.remove(&relay)).unwrap_or(Standing::new(at_ms)),
            at_ms: i64::MIN,
            silent_ms: None,
            again_ms: None,
            live: Open::No,
            reading: Open::No,
        })
    }

    pub(super) fn tick(&mut self, now_ms: i64) {
        self.line.forget(now_ms, PATIENCE_MS);
    }

    /// The row of the connection of `saw`; none for a silence that can be the fault of our own line alone, or that comes
    /// too soon after another one to say more.
    fn saw(&mut self, mut saw: Saw) -> Vec<RelayCheck> {
        let Some(r) = self.relays.get_mut(&saw.relay) else {
            return Vec::new();
        };
        let (host, stands) = (r.host, r.standing.at(saw.at_ms));
        let is_silent = saw.answer == Answer::Silent;
        // What live hears is there and speaks to us: a no to another question, or a second connection that fails, is none
        // to all of it.
        let is_heard = matches!(r.live, Open::Answered) && saw.opened_for != OpenedFor::Live;
        let stood = matches!(stands.state, State::Online | State::AuthRequired);
        if stood {
            self.line.was_asked(host, &saw.roads, saw.at_ms, is_silent);
        }
        if !is_silent || is_heard {
            r.silent_ms = None;
        }
        if is_silent && is_heard {
            r.again_ms = Some(saw.at_ms + HOUR_MS);
            return Vec::new();
        }
        if is_silent {
            return self.silent(saw, host, stands).into_iter().collect();
        }
        let says_the_same = saw.answer.word() == stands.state.word();
        if is_heard && saw.answer != Answer::Online && !says_the_same {
            saw.answer = Answer::Later;
        }
        self.row(saw, 1.0).into_iter().collect()
    }

    /// The row of the silence of `saw`, whose relay is on `host` and `stands` so, when it says something beside the others.
    fn silent(&mut self, saw: Saw, host: u32, stands: Standing) -> Option<RelayCheck> {
        let (relay, at_ms) = (saw.relay, saw.at_ms);
        let is_too_soon = stands.failing.is_some_and(|f| !f.is_error) && at_ms < stands.next_ms;
        if is_too_soon {
            return None;
        }
        let (weight, answered) = self.line.weight(host, &saw.roads, at_ms);
        let row = match weight < 1.0 {
            true => self.row(saw, weight),
            false => None,
        };
        let stood = matches!(stands.state, State::Online | State::AuthRequired);
        let r = self.relays.get_mut(&relay)?;
        // Once its state ran out, it is one more try each hour.
        let since_ms = r.silent_ms.filter(|ms| stood || at_ms < ms + HOUR_MS);
        let since_ms = *r.silent_ms.insert(since_ms.unwrap_or(at_ms));
        // With no more answers than a round gives, the next silence needs a new one.
        let is_open = r.standing.state != State::NoAnswer && at_ms < since_ms + YOUNG_MS;
        let is_asked = answered <= OTHERS
            && is_open
            && stands.answered_ms.is_some()
            && self.ask_others(host, at_ms);
        if weight >= 1.0 {
            let wait_ms = if stood || is_asked { AGAIN_MS } else { HOUR_MS };
            self.relays.get_mut(&relay)?.again_ms = Some(at_ms + wait_ms);
        }
        row
    }

    /// The row of `saw`; none for a silence that became known after a newer answer of its relay.
    fn row(&mut self, saw: Saw, weight: f64) -> Option<RelayCheck> {
        let host = self.relays.get(&saw.relay)?.host;
        let on_host = self.relays.values().filter(|r| r.host == host).count();
        let r = self.relays.get_mut(&saw.relay)?;
        if saw.answer == Answer::Silent && saw.at_ms <= r.at_ms {
            return None;
        }
        let on_host = u32::try_from(on_host).unwrap_or(u32::MAX);
        // An answer can become known after that of a connection that was opened later.
        r.at_ms = r.at_ms.max(saw.at_ms);
        if saw.is_new {
            r.again_ms = None;
        }
        let is_live = matches!(r.live, Open::Answered);
        r.standing = match saw.is_new {
            true => r.standing.after(
                Check {
                    answer: saw.answer,
                    spoke: saw.spoke,
                    weight,
                    at_ms: r.at_ms,
                },
                every_ms(is_live, on_host),
            ),
            false => r.standing.heard(r.at_ms),
        };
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

/// What `look` saw of `relay`, which is on `network`; `None`: nothing. `answered_before`: it is known as a relay.
pub(crate) fn saw_in(
    relay: RelayId,
    look: &Look,
    network: Network,
    answered_before: bool,
) -> Option<Saw> {
    let of = match &look.outcome {
        Err(u) => return dial_failed(relay, (look.at_ms, OpenedFor::Check), network, u),
        Ok(of) => of,
    };
    // `None`: a pause of its host began before the question could go.
    let said = look.said.as_ref()?;
    let (answer, detail, text) = said_first(&said.first, said.was_challenged);
    let is_silent = matches!(said.first, FirstAnswer::Silence | FirstAnswer::SlowDown);
    // Only valid events speak for what never answered before.
    let is_forged = said.was_forged && !answered_before;
    Some(Saw {
        detail: if is_forged { "forged-event" } else { detail }.to_owned(),
        text,
        spoke: !is_forged,
        answer: if is_forged { Answer::Error } else { answer },
        answer_ms: (!is_silent).then_some(said.first_ms),
        ..Saw::new(relay, look.at_ms, OpenedFor::Check, answer).over(network, of)
    })
}

/// What a dial that gave no WebSocket saw of `relay`; `None`: nothing.
fn dial_failed(
    relay: RelayId,
    (at_ms, opened_for): (i64, OpenedFor),
    network: Network,
    u: &Unopened,
) -> Option<Saw> {
    let (answer, detail) = unopened(u)?;
    Some(Saw {
        detail,
        spoke: false,
        roads: roads(network, u),
        phases: u.phases,
        ip: u.peer.map(|p| p.ip()),
        ..Saw::new(relay, at_ms, opened_for, answer)
    })
}

/// What the first answer to a question says of the relay, with the word and the text of it. `was_challenged`: it asked who
/// we are before.
fn said_first(first: &FirstAnswer, was_challenged: bool) -> (Answer, &'static str, String) {
    let login = (
        Answer::AuthRequired,
        Closed::AuthRequired.label(),
        String::new(),
    );
    match first {
        FirstAnswer::Eose | FirstAnswer::Event => (Answer::Online, "", String::new()),
        FirstAnswer::Closed(text) => {
            let word = Closed::parse(text);
            (Answer::of_closed(word), word.label(), said::clean(text))
        }
        FirstAnswer::SlowDown => (Answer::Later, "slow-down", String::new()),
        FirstAnswer::Auth => login,
        FirstAnswer::Silence if was_challenged => login,
        FirstAnswer::Silence => (Answer::Silent, "no-answer", String::new()),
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
        Reason::TurnOver | Reason::Stopped | Reason::Paused => return None,
    };
    Some((answer, reason.word()))
}

#[cfg(test)]
mod tests;
