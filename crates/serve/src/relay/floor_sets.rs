//! The places of the answers that hold a whole floor set (docs/spec/nip85.md#serve): few of them for the installation, one
//! at most for a client address, each for a limited time. Who waits stands in one line, in which an address that has just
//! had its answer lets the others go before it.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};

#[derive(Clone)]
pub(super) struct FloorSets {
    /// How many answers run at once.
    most: usize,
    /// How long one of them may take.
    time: Duration,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// The addresses whose answers run.
    running: Vec<IpAddr>,
    line: VecDeque<Waiter>,
}

struct Waiter {
    of: IpAddr,
    turn: oneshot::Sender<Place>,
}

/// The right to one answer, until it drops.
pub(super) struct Place {
    of: IpAddr,
    /// The end of its time.
    pub(super) by: Instant,
    sets: FloorSets,
}

impl FloorSets {
    pub(super) fn new(most: usize, time: Duration) -> FloorSets {
        FloorSets {
            most,
            time,
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for `of`; `None`: none came free for it in the time `wait`.
    pub(super) async fn place(&self, of: IpAddr, wait: Duration) -> Option<Place> {
        let (turn, mut come) = oneshot::channel();
        self.state().line.push_back(Waiter { of, turn });
        self.advance(None);
        if let Ok(place) = timeout(wait, &mut come).await {
            return place.ok();
        }
        // it can come at the last moment
        come.close();
        come.try_recv().ok()
    }

    /// Gives the free places to the line. `after`: the address whose answer has just ended.
    fn advance(&self, after: Option<IpAddr>) {
        loop {
            let next = self.state().next(self.most, after);
            let Some(Waiter { of, turn }) = next else {
                return;
            };
            let place = Place {
                of,
                by: Instant::now() + self.time,
                sets: self.clone(),
            };
            // of one that has just gone, the place drops here and is free again
            let _ = turn.send(place);
        }
    }
}

impl State {
    /// The next one of the line that may have a place, which it has from now on.
    fn next(&mut self, most: usize, after: Option<IpAddr>) -> Option<Waiter> {
        self.line.retain(|waiter| !waiter.turn.is_closed());
        if self.running.len() >= most {
            return None;
        }
        let may = |waiter: &Waiter| !self.running.contains(&waiter.of);
        let other = |waiter: &Waiter| may(waiter) && Some(waiter.of) != after;
        let i = self.line.iter().position(other);
        let i = i.or_else(|| self.line.iter().position(may))?;
        let waiter = self.line.remove(i)?;
        self.running.push(waiter.of);
        Some(waiter)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.sets.state().running.retain(|of| *of != self.of);
        self.sets.advance(Some(self.of));
    }
}

#[cfg(test)]
mod tests {
    use std::task::Poll;

    use futures_util::poll;

    use super::*;

    const HOUR: Duration = Duration::from_secs(3_600);

    fn address(n: u8) -> IpAddr {
        IpAddr::from([127, 0, 0, n])
    }

    // Property: an address has one place, whatever is free; the first in line with none gets the next one; an address that
    // has just had its answer goes behind the others that wait, also behind those that came later, and gets the place when
    // nobody else waits; one that has given up holds nothing. Source of truth: docs/spec/nip85.md#serve ("The places").
    #[tokio::test]
    async fn one_place_for_an_address_and_others_go_first() {
        let sets = FloorSets::new(2, HOUR);
        let [a, b, c] = [1, 2, 3].map(address);
        let first = sets.place(a, HOUR).await.unwrap();
        let mut again = Box::pin(sets.place(a, HOUR));
        assert!(poll!(&mut again).is_pending(), "a second place for one");
        let second = sets.place(b, HOUR).await.unwrap();
        let mut third = Box::pin(sets.place(c, HOUR));
        assert!(poll!(&mut third).is_pending(), "a third place");

        drop(first);
        assert!(poll!(&mut again).is_pending(), "the same address again");
        let Poll::Ready(Some(third)) = poll!(&mut third) else {
            panic!("the next one waits on");
        };
        drop(second);
        let Poll::Ready(Some(again)) = poll!(&mut again) else {
            panic!("a free place and nobody else in line");
        };

        // one that goes while it waits, and one whose place came when it had gone
        drop(poll!(Box::pin(sets.place(b, HOUR))));
        let mut gone = Box::pin(sets.place(b, HOUR));
        assert!(poll!(&mut gone).is_pending());
        drop(third);
        drop(gone);
        drop(again);
        assert!(sets.state().running.is_empty() && sets.state().line.is_empty());
        assert!(sets.place(b, HOUR).await.is_some());
        assert!(
            FloorSets::new(0, HOUR)
                .place(a, Duration::ZERO)
                .await
                .is_none()
        );
    }
}
