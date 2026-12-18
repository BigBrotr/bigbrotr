//! The per-address limits of collect (docs/spec/collect.md#limits), checked from the server side for the scale test:
//! the connection log of the replay relays (`ServedLog::with_connections`), not the counters of collect. A
//! connection that ever asked a live subscription is a live socket from its open to its close; every other one is an
//! other socket.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// Live sockets of collect per address.
pub const LIVE_SOCKETS: usize = 32;
/// Other sockets per address: 12 of collect and 4 of the census.
pub const OTHER_SOCKETS: usize = 16;
/// Connection opens per address in any second, live and other together.
pub const OPENS_PER_SECOND: usize = 4;
/// The server logs an open after collect counted it and a close after collect gave the place back, each up to a
/// few ms late on loopback, and late by different amounts. So the check counts a close this much earlier and an
/// open window this much shorter: two opens that collect counted 1,000 ms apart are never in one window here.
pub const SLACK_MS: u64 = 50;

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

/// Checks the lines of a connection log: `<server> TAB <client> TAB open|live|close TAB <unix ms>`. A connection
/// with no close is open to the end of the log. A line that is no event of an open connection is a breach: the log
/// is the proof, and a check of a log it cannot read proves nothing.
pub fn check(log: &str) -> Checked {
    let mut out = Checked::default();
    let mut conns: Vec<Conn> = Vec::new();
    // The open connection of each server and client address pair: a pair can come again after its close.
    let mut open: HashMap<(SocketAddr, SocketAddr), usize> = HashMap::new();
    for line in log.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let parsed = match f.as_slice() {
            [s, c, what, ms] => match (s.parse(), c.parse(), ms.parse::<u64>()) {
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
        for (live, cap, name) in [
            (true, LIVE_SOCKETS, "live sockets"),
            (false, OTHER_SOCKETS, "other sockets"),
        ] {
            let (peak, at) = most_at_once(of().filter(|c| c.live == live));
            if live {
                out.live_max = out.live_max.max(peak);
            } else {
                out.other_max = out.other_max.max(peak);
            }
            if peak > cap {
                out.breaches
                    .push(format!("{ip}: {peak} {name} at {at} ms, limit {cap}"));
            }
        }
        let mut opens: Vec<u64> = of().map(|c| c.open).collect();
        opens.sort_unstable();
        let (mut peak, mut at, mut first) = (0, 0, 0);
        for (i, t) in opens.iter().enumerate() {
            while opens[first] + (1000 - SLACK_MS) <= *t {
                first += 1;
            }
            if i + 1 - first > peak {
                (peak, at) = (i + 1 - first, opens[first]);
            }
        }
        out.opens_max = out.opens_max.max(peak);
        if peak > OPENS_PER_SECOND {
            out.breaches.push(format!(
                "{ip}: {peak} opens in one second from {at} ms, limit {OPENS_PER_SECOND}"
            ));
        }
    }
    out
}

/// The most connections open at one instant and that instant: each from its open to `SLACK_MS` before its close.
fn most_at_once<'a>(conns: impl Iterator<Item = &'a Conn>) -> (usize, u64) {
    let mut edges: Vec<(u64, bool)> = Vec::new();
    for c in conns {
        let end = c.close.map_or(u64::MAX, |t| t.saturating_sub(SLACK_MS));
        if end > c.open {
            edges.push((c.open, true));
            edges.push((end, false));
        }
    }
    // At one instant the closes go first: a place given back and taken again in one ms is one place.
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
