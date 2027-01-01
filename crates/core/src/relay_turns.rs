//! Who goes first when there is not enough for all. Names cost nothing and anybody can invent them, so domains take turns,
//! and within a domain there is one order for everybody. Whoever invents names and pubkeys gains a better place in their own
//! domain alone. No number says how many relays a domain can have. The names that never answered take the same turns where
//! they stand (`store::pg::rows::named_url`).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::RelayId;
use crate::same_relay::CountsAs;
use crate::url::{Network, RelayUrl};

/// An address, as the order looks at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Named<'a> {
    pub id: RelayId,
    /// `domain` of its URL.
    pub domain: &'a str,
    /// A person named it.
    pub is_by_hand: bool,
    pub was_read: bool,
    /// `None`: it never answered.
    pub counts_as: Option<CountsAs>,
    /// The sum of the ranks of the pubkeys that have it in their relay list of now; without a ranking, their number.
    pub trust: f64,
    /// Unix milliseconds.
    pub named_ms: i64,
}

/// What shares a turn: the last two labels of a name, an IP address, a whole overlay network, as there each name is free.
/// All who have a name below one provider share theirs: a list of such providers would give each free name a turn.
pub fn domain(url: &RelayUrl) -> &str {
    match url.network() {
        Network::Clearnet if url.ip().is_some() => url.host(),
        Network::Clearnet => {
            let host = url.host();
            host.rmatch_indices('.')
                .nth(1)
                .map_or(host, |(dot, _)| &host[dot + 1..])
        }
        Network::Tor => "onion",
        Network::I2p => "i2p",
        Network::Loki => "loki",
    }
}

/// The one order of a domain, the first one first.
fn order(a: &Named<'_>, b: &Named<'_>) -> Ordering {
    let of = |n: &Named<'_>| {
        let proven = match n.counts_as {
            Some(CountsAs::Relay) => 0,
            None => 1,
            Some(CountsAs::NotKnown(_) | CountsAs::Copy(_)) => 2,
        };
        (!n.is_by_hand, !n.was_read, proven)
    };
    let then = |n: &Named<'_>| (n.named_ms, n.id);
    of(a)
        .cmp(&of(b))
        .then_with(|| b.trust.total_cmp(&a.trust))
        .then_with(|| then(a).cmp(&then(b)))
}

/// `all` by turns: the first of each domain, the second of each, and so on; within one turn by the same order.
fn by_turns(mut all: Vec<Named<'_>>) -> Vec<Named<'_>> {
    all.sort_by(order);
    let mut turns: BTreeMap<&str, usize> = BTreeMap::new();
    let mut with_turn: Vec<(usize, Named<'_>)> = Vec::with_capacity(all.len());
    for n in all {
        let turn = turns.entry(n.domain).or_default();
        with_turn.push((*turn, n));
        *turn += 1;
    }
    with_turn.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| order(x, y)));
    with_turn.into_iter().map(|(_, n)| n).collect()
}

/// Who has one of `most` places to be read. A copy needs none. What is not known to be a relay of its own comes last in
/// its domain, and takes what is free.
pub fn read(addresses: &[Named<'_>], most: usize) -> Vec<RelayId> {
    let can = |n: &&Named<'_>| matches!(n.counts_as, Some(CountsAs::Relay | CountsAs::NotKnown(_)));
    let all = addresses.iter().filter(can).copied().collect();
    by_turns(all).into_iter().take(most).map(|n| n.id).collect()
}
