//! The per-address limits of collect (docs/spec/collect.md#limits), checked from the server side for the scale test:
//! the connection log of the replay relays (`ServedLog::with_connections`), not the counters of collect. A
//! connection that ever asked a live subscription is a live socket from its open to its close; every other one is an
//! other socket. On an address of relays that never answer, a dial of a live socket asks nothing, so the server
//! cannot tell it from another socket: there only the opens are checked (`check`, `opens_only`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// Live sockets of collect per address.
pub const LIVE_SOCKETS: usize = 32;
/// Other sockets per address: 12 of collect and 4 of the census.
pub const OTHER_SOCKETS: usize = 16;
/// Connection opens per address in any second, live and other together.
pub const OPENS_PER_SECOND: usize = 4;
/// The server logs each event after it happened at the client, late by a different amount each time: from the
/// `connect` (or the drop) of a client to the log line on loopback, p50 0.12 ms and at most 5.9 ms over 9,600
/// connections at 320 opens a second on 32 listeners beside 2,000 open sockets, with a host load of 54 on 28 cores
/// (measured, #1660). So two events can come closer by up to twice that. The check counts a close this much
/// earlier, though never before its own open, and an open window this much shorter: two opens that collect counted
/// 1,000 ms apart are never in one window here, and every socket counts at its open, however short it lived.
/// Not covered: a delay inside collect between its count of an open and its `connect`.
pub const SLACK_US: u64 = 10_000;
/// One second in the unit of the log.
const SECOND_US: u64 = 1_000_000;

/// The largest counts of any address, and each count over a limit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub live_max: usize,
    pub other_max: usize,
    pub opens_max: usize,
    /// One line per address and limit over it, and one per line that is no connection event.
    pub breaches: Vec<String>,
}

struct Conn {
    server: IpAddr,
    open: u64,
    live: bool,
    close: Option<u64>,
}

/// Checks the lines of a connection log: `<server> TAB <client> TAB open|live|close TAB <unix µs>`. A connection
/// with no close is open to the end of the log. A line that is no event of an open connection is a breach: the log
/// is the proof, and a check of a log it cannot read proves nothing. On the addresses `opens_only` only the opens
/// are checked.
pub fn check(log: &str, opens_only: &[IpAddr]) -> Checked {
    let mut out = Checked::default();
    let mut conns: Vec<Conn> = Vec::new();
    // The open connection of each server and client address pair: a pair can come again after its close.
    let mut open: HashMap<(SocketAddr, SocketAddr), usize> = HashMap::new();
    for line in log.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let parsed = match f.as_slice() {
            [s, c, what, us] => match (s.parse(), c.parse(), us.parse::<u64>()) {
                (Ok(s), Ok(c), Ok(ms)) => Some((s, c, *what, ms)),
                _ => None,
            },
            _ => None,
        };
        let Some((server, client, what, ms)) = parsed else {
            out.breaches.push(format!("unreadable line: {line:?}"));
            continue;
        };
        let key = (server, client);
        match (what, open.get(&key).copied()) {
            ("open", None) => {
                open.insert(key, conns.len());
                conns.push(Conn {
                    server: server.ip(),
                    open: ms,
                    live: false,
                    close: None,
                });
            }
            ("live", Some(i)) => conns[i].live = true,
            ("close", Some(i)) => {
                conns[i].close = Some(ms);
                open.remove(&key);
            }
            _ => out.breaches.push(format!("{what} out of order: {line:?}")),
        }
    }
    let mut servers: Vec<IpAddr> = conns.iter().map(|c| c.server).collect();
    servers.sort_unstable();
    servers.dedup();
    for ip in servers {
        let of = || conns.iter().filter(move |c| c.server == ip);
        let sockets: &[(bool, usize, &str)] = if opens_only.contains(&ip) {
            &[]
        } else {
            &[
                (true, LIVE_SOCKETS, "live sockets"),
                (false, OTHER_SOCKETS, "other sockets"),
            ]
        };
        for &(live, cap, name) in sockets {
            let (peak, at) = most_at_once(of().filter(|c| c.live == live));
            if live {
                out.live_max = out.live_max.max(peak);
            } else {
                out.other_max = out.other_max.max(peak);
            }
            if peak > cap {
                out.breaches
                    .push(format!("{ip}: {peak} {name} at {at} µs, limit {cap}"));
            }
        }
        let mut opens: Vec<u64> = of().map(|c| c.open).collect();
        opens.sort_unstable();
        let (mut peak, mut at, mut span, mut first) = (0, 0, 0, 0);
        for (i, t) in opens.iter().enumerate() {
            while opens[first] + (SECOND_US - SLACK_US) <= *t {
                first += 1;
            }
            if i + 1 - first > peak {
                (peak, at, span) = (i + 1 - first, opens[first], t - opens[first]);
            }
        }
        out.opens_max = out.opens_max.max(peak);
        if peak > OPENS_PER_SECOND {
            out.breaches.push(format!(
                "{ip}: {peak} opens in {span} µs from {at} µs, limit {OPENS_PER_SECOND} a second"
            ));
        }
    }
    out
}

/// The most connections open at one instant and that instant: each from its open to `SLACK_US` before its close,
/// and at least at its open.
fn most_at_once<'a>(conns: impl Iterator<Item = &'a Conn>) -> (usize, u64) {
    let mut edges: Vec<(u64, bool)> = Vec::new();
    for c in conns {
        let end = c
            .close
            .map_or(u64::MAX, |t| t.saturating_sub(SLACK_US).max(c.open + 1));
        edges.push((c.open, true));
        edges.push((end, false));
    }
    // At one instant the closes go first: a place given back and taken again in one µs is one place.
    edges.sort_unstable();
    let (mut now, mut peak, mut at) = (0usize, 0, 0);
    for (t, opens) in edges {
        if opens {
            now += 1;
            if now > peak {
                (peak, at) = (now, t);
            }
        } else {
            now -= 1;
        }
    }
    (peak, at)
}
