//! Which addresses are one relay. Many servers answer on every path: what a stranger writes after the host is then no relay
//! of its own. So an address is compared with a path of its host that nobody made, asked the same at the same moment, and
//! all that answer like that path are one relay. Nothing here connects.

use std::collections::{BTreeMap, HashSet};

use crate::relay_check::Answer;
use crate::{EventId, RelayId};

const DAY_MS: i64 = 86_400_000;
/// From this many events on each side, their share in common decides; under it, they and the document must be the same.
const ENOUGH: usize = 10;
/// New events come while two connections ask one after the other.
const SHARE: f64 = 0.9;

/// The document (NIP-11) of an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Document {
    /// Not asked, or no answer.
    Unknown,
    /// The host says that there is none.
    None,
    Sha256([u8; 32]),
}

/// What an address, or a path that nobody made, gave to the one question.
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

/// Whether `address` is like `made_up`, a path that nobody made; `None`: these two answers do not tell.
pub fn is_any_path(address: &Shown, made_up: &Shown) -> Option<bool> {
    let (a, m) = (address, made_up);
    let says_nothing = |s: &Shown| matches!(s.answer, Answer::Later | Answer::Silent);
    if says_nothing(a) || a.status.is_some() || !a.is_whole {
        return None;
    }
    match m.status {
        // The host knows its paths, and this is none.
        Some(status) if status < 500 && m.answer != Answer::Later => return Some(false),
        Some(_) => return None,
        None if says_nothing(m) || !m.is_whole => return None,
        None => {}
    }
    if a.answer != m.answer {
        return Some(false);
    }
    if a.events.len() >= ENOUGH && m.events.len() >= ENOUGH {
        let both = a.events.intersection(&m.events).count();
        let all = a.events.len() + m.events.len() - both;
        #[allow(clippy::cast_precision_loss)]
        return Some(both as f64 >= SHARE * all as f64);
    }
    match (a.document, m.document) {
        _ if a.events != m.events => Some(false),
        (Document::Unknown, _) | (_, Document::Unknown) => None,
        (a, m) => Some(a == m),
    }
}

/// What the comparisons of an address say until now. Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compared {
    pub is_any_path: bool,
    pub since_ms: i64,
    /// The last look said the opposite.
    pub is_in_doubt: bool,
    pub next_ms: i64,
}

impl Compared {
    /// After a look at `at_ms`. The first one decides, so that a new address counts at once; later two in a row must say so.
    pub fn after(
        before: Option<Compared>,
        is_any_path: Option<bool>,
        at_ms: i64,
    ) -> Option<Compared> {
        let days = |since_ms: i64| at_ms + (at_ms - since_ms).clamp(DAY_MS, 30 * DAY_MS);
        let first = |is_any_path| Compared {
            is_any_path,
            since_ms: at_ms,
            is_in_doubt: false,
            next_ms: days(at_ms),
        };
        let Some(b) = before else {
            return is_any_path.map(first);
        };
        Some(match is_any_path {
            None => Compared {
                next_ms: at_ms + DAY_MS,
                ..b
            },
            Some(now) if now == b.is_any_path => Compared {
                is_in_doubt: false,
                next_ms: days(b.since_ms),
                ..b
            },
            Some(_) if !b.is_in_doubt => Compared {
                is_in_doubt: true,
                next_ms: at_ms + DAY_MS,
                ..b
            },
            Some(now) => first(now),
        })
    }
}

/// An address of one host and port; 80 and 443 are one port here.
#[derive(Clone, Copy, Debug)]
pub struct Address<'a> {
    pub id: RelayId,
    pub path: &'a str,
    pub is_wss: bool,
    /// It answers now.
    pub answers: bool,
    pub is_any_path: bool,
    /// The relay that a person says it is; its own id: one of its own.
    pub by_hand: Option<RelayId>,
}

/// The relay that each of the addresses of one host and port counts as: itself, or another of them.
pub fn counts_as(addresses: &[Address<'_>]) -> BTreeMap<RelayId, RelayId> {
    let free = || addresses.iter().filter(|a| a.by_hand.is_none());
    let is_root = |a: &Address<'_>| a.path.is_empty() || a.path == "/";
    // The one that stands for any path: the root, else the oldest; of two roots the one with TLS.
    let any = free()
        .filter(|a| a.is_any_path)
        .min_by_key(|a| (!is_root(a), !a.is_wss, a.id.0))
        .map(|a| a.id);
    let with_tls: BTreeMap<&str, RelayId> = free()
        .filter(|a| a.is_wss && a.answers)
        .map(|a| (a.path, a.id))
        .collect();
    let by_rule = |a: &Address<'_>| match any {
        Some(any) if a.is_any_path => any,
        _ if a.is_wss || !a.answers => a.id,
        // The same path with TLS can itself be any path.
        _ => match with_tls.get(a.path) {
            Some(tls) => free()
                .find(|b| b.id == *tls && b.is_any_path)
                .and(any)
                .unwrap_or(*tls),
            None => a.id,
        },
    };
    addresses
        .iter()
        .map(|a| (a.id, a.by_hand.unwrap_or_else(|| by_rule(a))))
        .collect()
}
