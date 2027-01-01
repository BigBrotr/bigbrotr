//! How far the clock of this host is ahead: our time less the time that other hosts say in the answers that collect reads
//! anyway (`Date`), the median over the hosts, one value a host. It asks nothing of its own, and it is good to about a
//! second: `Date` has whole seconds.
//!
//! A host can say a wrong time, so nothing here is a fact of a relay, and few hosts give no offset.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_net::fetch::Dated;
use tokio::time::Instant;

/// Fewer hosts than this give no offset (start value).
const LEAST: usize = 5;
/// The newest hosts that count.
const MOST: usize = 21;
/// A clock that went so much further than the time that passed was set.
const SET_MS: u64 = 2_000;

#[derive(Clone)]
pub(crate) struct Offset {
    hosts: Arc<Mutex<Hosts>>,
    /// The zero of a clock that nobody sets.
    start: Instant,
}

impl Default for Offset {
    fn default() -> Offset {
        Offset {
            hosts: Arc::default(),
            start: Instant::now(),
        }
    }
}

impl Offset {
    /// Takes the time that `host` said in an answer.
    pub(super) fn heard(&self, host: &str, said: &Dated) {
        let (now_ms, passed) = self.now();
        let offset_ms = now_ms - millis(said.at.elapsed()) - said.unix_ms;
        self.hosts().heard(host, offset_ms, now_ms, passed);
    }

    /// The offset in whole seconds, above 0 when the clock of this host is ahead; `None`: it is not known.
    pub(super) fn seconds(&self) -> Option<i64> {
        let (now_ms, passed) = self.now();
        self.hosts().seconds(now_ms, passed)
    }

    fn now(&self) -> (i64, Duration) {
        (clock::now_ms(), self.start.elapsed())
    }

    fn hosts(&self) -> MutexGuard<'_, Hosts> {
        self.hosts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct Hosts {
    /// The last offset that each host gave, in milliseconds, the newest at the end.
    said: VecDeque<(String, i64)>,
    /// Our time less the time that passed, when it was looked at last.
    began_ms: Option<i64>,
}

impl Hosts {
    fn heard(&mut self, host: &str, offset_ms: i64, now_ms: i64, passed: Duration) {
        self.look(now_ms, passed);
        self.said.retain(|(h, _)| h != host);
        self.said.push_back((host.to_owned(), offset_ms));
        if self.said.len() > MOST {
            self.said.pop_front();
        }
    }

    fn seconds(&mut self, now_ms: i64, passed: Duration) -> Option<i64> {
        self.look(now_ms, passed);
        if self.said.len() < LEAST {
            return None;
        }
        let mut all: Vec<i64> = self.said.iter().map(|(_, ms)| *ms).collect();
        all.sort_unstable();
        let median = all.get(all.len() / 2)?;
        Some((median + 500).div_euclid(1_000))
    }

    /// The clock was set, or the host slept: what was said beside the time before counts no more.
    fn look(&mut self, now_ms: i64, passed: Duration) {
        let began_ms = now_ms - millis(passed);
        let was = self.began_ms.replace(began_ms);
        if was.is_some_and(|was| was.abs_diff(began_ms) > SET_MS) {
            self.said.clear();
        }
    }
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRUE_MS: i64 = 1_796_083_200_000;

    // Property: under 5 hosts the offset is not known, however often they say a time; of 9 hosts the 4 that say a wrong
    // time change nothing; the newest 21 hosts count; a clock that is set makes it not known until 5 hosts said a time
    // after it. Source of truth: the cases worked out by hand.
    #[test]
    fn the_median_of_the_hosts_is_the_offset() {
        let mut hosts = Hosts::default();
        let (at, off) = (Duration::from_secs, 90_000);
        let ours = |s: u64, off: i64| TRUE_MS + millis(at(s)) + off;
        for (host, s) in [("a", 0), ("b", 1), ("c", 2), ("d", 3), ("a", 4)] {
            hosts.heard(host, off, ours(s, off), at(s));
            assert_eq!(hosts.seconds(ours(s, off), at(s)), None);
        }
        for (i, wrong) in [-86_400_000, 7_200_000, off, -1, 31_536_000_000]
            .into_iter()
            .enumerate()
        {
            hosts.heard(&format!("w{i}"), wrong, ours(5, off), at(5));
            assert_eq!(hosts.seconds(ours(5, off), at(5)), Some(90));
        }

        // it drifts: one after the other, the hosts of now take the place of those before
        for i in 0..21 {
            hosts.heard(
                &format!("n{i}"),
                off + 1_400,
                ours(600, off + 1_400),
                at(600),
            );
        }
        assert_eq!(hosts.seconds(ours(600, off + 1_400), at(600)), Some(91));
        assert_eq!(hosts.said.len(), MOST);

        // it is set right
        assert_eq!(hosts.seconds(ours(700, 0), at(700)), None);
        for i in 0..5 {
            assert_eq!(hosts.seconds(ours(701, 0), at(701)), None, "{i}");
            hosts.heard(&format!("n{i}"), -300, ours(701, 0), at(701));
        }
        assert_eq!(hosts.seconds(ours(900, 0), at(900)), Some(0));
    }
}
