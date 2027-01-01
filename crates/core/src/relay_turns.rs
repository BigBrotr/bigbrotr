//! Who goes first when there is not enough for all: first looks, checks, places to read. Names cost nothing and anybody can
//! invent them, so domains take turns, and within a domain there is one order for everybody. Whoever invents names and
//! pubkeys gains a better place in their own domain alone. No number says how many relays a domain can have.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::RelayId;
use crate::same_relay::CountsAs;
use crate::url::{Network, RelayUrl};

/// An address, as the order looks at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Named<'a> {
    pub id: RelayId,
    /// Its host and port. What fails before a path is sent (no such name, an address that we do not connect to, no
    /// connection, no TLS) is a fact of them, and not of the many paths that somebody wrote after them.
    pub door: (&'a str, u16),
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

/// `all` by turns: the first of each domain, the second of each, and so on; within one turn by the same order. A domain
/// begins after the turns that it `had`.
fn by_turns<'a>(mut all: Vec<Named<'a>>, had: &HashMap<String, usize>) -> Vec<Named<'a>> {
    all.sort_by(order);
    let mut turns: BTreeMap<&str, usize> = BTreeMap::new();
    let mut with_turn: Vec<(usize, Named<'a>)> = Vec::with_capacity(all.len());
    for n in all {
        let turn = turns
            .entry(n.domain)
            .or_insert_with(|| had.get(n.domain).copied().unwrap_or(0));
        with_turn.push((*turn, n));
        *turn += 1;
    }
    with_turn.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| order(x, y)));
    with_turn.into_iter().map(|(_, n)| n).collect()
}

/// The next `most` addresses to ask for the first time, of those that are due. Each door gives its first one: while it is
/// shut that asks for all of them, and once it opens they go one by one. `had`: the looks that each domain had in the last
/// hour, else one with many old names would come first each time.
pub fn first_looks(due: &[Named<'_>], had: &HashMap<String, usize>, most: usize) -> Vec<RelayId> {
    let mut due = due.to_vec();
    due.sort_by(order);
    let mut doors = BTreeSet::new();
    due.retain(|n| doors.insert(n.door));
    by_turns(due, had)
        .into_iter()
        .take(most)
        .map(|n| n.id)
        .collect()
}

/// Who has one of `most` places to be read. A copy needs none. What is not known to be a relay of its own comes last in
/// its domain, and takes what is free.
pub fn read(addresses: &[Named<'_>], most: usize) -> Vec<RelayId> {
    let can = |n: &&Named<'_>| matches!(n.counts_as, Some(CountsAs::Relay | CountsAs::NotKnown(_)));
    let all = addresses.iter().filter(can).copied().collect();
    by_turns(all, &HashMap::new())
        .into_iter()
        .take(most)
        .map(|n| n.id)
        .collect()
}

/// Who leaves a list that has room for `most`: only names that never answered and that no person gave, each time the last
/// one of the domain that has most of them.
pub fn leave(addresses: &[Named<'_>], most: usize) -> Vec<RelayId> {
    let mut over = addresses.len().saturating_sub(most);
    let mut of_domain: BTreeMap<&str, Vec<&Named<'_>>> = BTreeMap::new();
    for n in addresses {
        if n.counts_as.is_none() && !n.was_read && !n.is_by_hand {
            of_domain.entry(n.domain).or_default().push(n);
        }
    }
    for names in of_domain.values_mut() {
        names.sort_by(|a, b| order(a, b));
    }
    let mut largest: BTreeSet<(Reverse<usize>, &str)> = of_domain
        .iter()
        .map(|(domain, names)| (Reverse(names.len()), *domain))
        .collect();
    let mut out = Vec::new();
    while over > 0
        && let Some((_, domain)) = largest.pop_first()
        && let Some(names) = of_domain.get_mut(domain)
        && let Some(last) = names.pop()
    {
        out.push(last.id);
        over -= 1;
        if !names.is_empty() {
            largest.insert((Reverse(names.len()), domain));
        }
    }
    out
}
