//! A way to many relays that this installation or its network can break: the Tor proxy, or the path of the new
//! connections (docs/spec/collect.md#own-fault). While it is down the relays behind it wait together, and one of them at
//! a time tries it.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::retry;
use tokio::sync::watch;
use tokio::time::Instant;

/// The longest wait between two tries of a way that is down.
const TRY_MOST: Duration = Duration::from_secs(60);

/// Every clone says the same, so the dial of one relay tells all of them. A new one works.
#[derive(Clone, Debug)]
pub(crate) struct Way(Arc<watch::Sender<Option<Down>>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Down {
    /// The tries that failed in a row, and the one that is out.
    tries: u32,
    next: Instant,
}

impl Down {
    fn after(tries: u32) -> Self {
        let wait = retry::failure(tries, Duration::ZERO, 0).min(TRY_MOST);
        Self {
            tries,
            next: Instant::now() + wait,
        }
    }
}

impl Default for Way {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(None)))
    }
}

impl Way {
    /// It was tried, and is down.
    pub(crate) fn failed(&self) {
        self.0.send_if_modified(|down| {
            // One of several dials that were out together counts.
            let is_new = down.is_none_or(|d| d.next <= Instant::now());
            if is_new {
                *down = Some(Down::after(down.map_or(0, |d| d.tries) + 1));
            }
            is_new
        });
    }

    /// It was tried, and works.
    pub(crate) fn works(&self) {
        self.0.send_if_modified(|down| down.take().is_some());
    }

    pub(crate) fn is_down(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// It is down, and no try of it is due.
    pub(crate) fn waits(&self) -> bool {
        self.0.borrow().is_some_and(|d| d.next > Instant::now())
    }

    /// Ends when it works again, for every relay at once, or when it is the turn of this one to try it: one relay at a
    /// time, so thousands that wait make one connection.
    pub(crate) async fn turn(&self) {
        let mut heard = self.0.subscribe();
        loop {
            let Some(down) = *heard.borrow_and_update() else {
                return;
            };
            tokio::select! {
                // The sender is in `self`.
                _ = heard.changed() => continue,
                () = tokio::time::sleep_until(down.next) => {}
            }
            let mine = self.0.send_if_modified(|now| {
                let mine = *now == Some(down);
                if mine {
                    *now = Some(Down::after(down.tries + 1));
                }
                mine
            });
            if mine {
                return;
            }
        }
    }
}
