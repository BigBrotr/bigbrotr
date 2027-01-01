//! Which addresses are one relay. Many servers answer on every path: what a stranger writes after the host is then no relay
//! of its own. So an address is compared with a path of its host that nobody made, asked the same at the same moment, and
//! all that give the same events as that path are one relay. Only events prove it: of two that both want auth, or are both
//! empty, it is not known. Nothing here connects.

use std::collections::{BTreeMap, HashSet};

use crate::relay_check::Answer;
use crate::{EventId, RelayId};

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
/// From this many events on each side, their share in common decides; under it, they and the documents must be the same.
const ENOUGH: usize = 10;
/// New events come while two connections ask one after the other.
const SHARE_IN_10: usize = 9;

/// The document (NIP-11) of an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Document {
    /// Not asked, or no answer.
    Unknown,
    /// The host says that there is none.
    None,
    Sha256([u8; 32]),
}

/// What an address, or a path that nobody made, gave to the one question. `Silent` is two silences that count
/// (`relay_check::Standing`), so that one lost packet is no difference.
#[derive(Clone, Debug)]
pub struct Shown {
    pub answer: Answer,
    /// The status that came instead of a WebSocket.
    pub status: Option<u16>,
    /// The answer came to its end.
    pub is_whole: bool,
    pub events: HashSet<EventId>,
    pub document: Document,
}

/// What two answers show of two addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// They give the same events.
    Same,
    /// They give other events, or one of them gives what the other does not.
    Different,
    /// They answer alike, and no event proves it one way or the other.
    Alike,
}

/// `address` beside `other`: a path that nobody made, or the same path with TLS while that one answers. `None`: this look
/// does not tell.
pub fn compare(address: &Shown, other: &Shown) -> Option<Seen> {
    let (a, o) = (address, other);
    if matches!(a.answer, Answer::Later | Answer::Silent) || a.status.is_some() || !a.is_whole {
        return None;
    }
    match o.status {
        // The host knows its paths, and this is none.
        Some(status) if status < 500 && o.answer != Answer::Later => return Some(Seen::Different),
        Some(_) => return None,
        None if o.answer == Answer::Silent => return Some(Seen::Different),
        None if o.answer == Answer::Later || !o.is_whole => return None,
        None => {}
    }
    if a.answer != o.answer {
        return Some(Seen::Different);
    }
    if a.events.len() >= ENOUGH && o.events.len() >= ENOUGH {
        let both = a.events.intersection(&o.events).count();
        let all = a.events.len() + o.events.len() - both;
        let is_same = both * 10 >= all * SHARE_IN_10;
        return Some(if is_same { Seen::Same } else { Seen::Different });
    }
    let are_documents_known = a.document != Document::Unknown && o.document != Document::Unknown;
    if a.events != o.events || (are_documents_known && a.document != o.document) {
        return Some(Seen::Different);
    }
    // The same document is no proof: a server gives one for all its paths, also where each is a relay of its own.
    Some(if a.events.is_empty() || !are_documents_known {
        Seen::Alike
    } else {
        Seen::Same
    })
}

/// What the comparisons of an address say until now. Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compared {
    /// `None`: nothing is settled yet.
    pub seen: Option<Seen>,
    pub since_ms: i64,
    /// The last look that told something said other than `seen`, and one look is not enough for it.
    pub is_in_doubt: bool,
    pub next_ms: i64,
}

impl Compared {
    /// After a look at `at_ms`. The same events prove one relay at once. "Different" needs two looks in a row: a server that
    /// is busy gives one of two equal paths less than the other. What is proven changes with two looks in a row too, and a
    /// look without a proof takes none away. What is proven is looked at ever more rarely, what is not each day: so the
    /// state ends by itself once the address gives events.
    pub fn after(before: Option<Compared>, look: Option<Seen>, at_ms: i64) -> Compared {
        let before = before.unwrap_or(Compared {
            seen: None,
            since_ms: at_ms,
            is_in_doubt: false,
            next_ms: at_ms,
        });
        let is_proof = |s: Option<Seen>| matches!(s, Some(Seen::Same | Seen::Different));
        let in_a_day = Compared {
            next_ms: at_ms + DAY_MS,
            ..before
        };
        if look == before.seen {
            let age_ms = at_ms - before.since_ms;
            return Compared {
                is_in_doubt: before.is_in_doubt && !is_proof(look),
                next_ms: match is_proof(look) {
                    true => at_ms + age_ms.clamp(DAY_MS, 30 * DAY_MS),
                    false => in_a_day.next_ms,
                },
                ..before
            };
        }
        if look.is_none() || (is_proof(before.seen) && !is_proof(look)) {
            return in_a_day;
        }
        let needs_two = look == Some(Seen::Different) || is_proof(before.seen);
        if needs_two && !before.is_in_doubt {
            return Compared {
                is_in_doubt: true,
                next_ms: at_ms + HOUR_MS,
                ..before
            };
        }
        Compared {
            seen: look,
            since_ms: at_ms,
            is_in_doubt: before.is_in_doubt && !is_proof(look),
            next_ms: in_a_day.next_ms,
        }
    }
}

/// An address of one host and port; 80 and 443 are one port here.
#[derive(Clone, Copy, Debug)]
pub struct Address<'a> {
    pub id: RelayId,
    pub path: &'a str,
    pub is_wss: bool,
    /// Beside a path that nobody made.
    pub any_path: Option<Seen>,
    /// Without TLS: beside the same path with TLS.
    pub with_tls: Option<Seen>,
    /// The relay that a person says it is; its own id: one of its own.
    pub by_hand: Option<RelayId>,
}

/// What an address is in a number of relays. A number gives the addresses that are `NotKnown` apart: names cost nothing,
/// and whoever invents them must not raise it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountsAs {
    Relay,
    /// A second address of this relay.
    Copy(RelayId),
    /// The same server as this address; not known whether a relay of its own.
    NotKnown(RelayId),
}

impl CountsAs {
    /// Whether we sign events of NIP-66 about it.
    pub fn is_signed(self) -> bool {
        self == CountsAs::Relay
    }
}

/// What each of the addresses of one host and port counts as.
pub fn counts_as(addresses: &[Address<'_>]) -> BTreeMap<RelayId, CountsAs> {
    let free = || addresses.iter().filter(|a| a.by_hand.is_none());
    let is_root = |a: &Address<'_>| matches!(a.path, "" | "/");
    // Who stands for others: the root, else the oldest; of two roots the one with TLS.
    let order = |a: &&Address<'_>| (!is_root(a), !a.is_wss, a.id.0);
    let any = free()
        .filter(|a| a.any_path == Some(Seen::Same))
        .min_by_key(order)
        .map(|a| a.id);
    // Nobody invents a root: it is a relay also without a proof.
    let stands =
        |a: &&Address<'_>| is_root(a) || a.any_path == Some(Seen::Different) || Some(a.id) == any;
    // One address of the server is a relay in any case.
    let first = free().filter(stands).min_by_key(order);
    let first = first.or_else(|| free().min_by_key(order)).map(|a| a.id);
    let by_path = |a: &Address<'_>| match (any, first) {
        (Some(any), _) if a.any_path == Some(Seen::Same) && any != a.id => CountsAs::Copy(any),
        (_, Some(first)) if !stands(&a) && first != a.id => CountsAs::NotKnown(first),
        _ => CountsAs::Relay,
    };
    let by_rule = |a: &Address<'_>| {
        let twin = free().find(|b| !a.is_wss && b.is_wss && b.path == a.path);
        match (twin, a.with_tls) {
            (Some(b), Some(Seen::Same)) => match by_path(b) {
                CountsAs::Relay => CountsAs::Copy(b.id),
                as_twin => as_twin,
            },
            (Some(b), Some(Seen::Alike)) if by_path(a) == CountsAs::Relay => {
                CountsAs::NotKnown(b.id)
            }
            _ => by_path(a),
        }
    };
    let by_hand = |a: &Address<'_>, of: RelayId| {
        if of == a.id {
            CountsAs::Relay
        } else {
            CountsAs::Copy(of)
        }
    };
    addresses
        .iter()
        .map(|a| {
            (
                a.id,
                a.by_hand.map_or_else(|| by_rule(a), |of| by_hand(a, of)),
            )
        })
        .collect()
}
