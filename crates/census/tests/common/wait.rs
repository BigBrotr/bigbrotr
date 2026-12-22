//! The wait that a clock of a test gives a dial that would wait for the next hour.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

/// A wait that is pending at its first poll, as a real one, and fails the test at its second: the wait went on. It
/// asks for that second poll itself, so a test whose dial waits fails at once, with no time limit.
#[derive(Default)]
pub(crate) struct LongWait {
    polled: bool,
}

impl Future for LongWait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        assert!(!self.polled, "a dial waits for the next hour");
        self.polled = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
