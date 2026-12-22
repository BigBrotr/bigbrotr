//! Ctrl-C in a command that runs long (docs/spec/cli.md#exit-codes, exit 130): its work is dropped where it stands, and
//! the command says what it had already written (`Error::Interrupted`).

use std::future::{Future, pending};

/// Ends at Ctrl-C. A handler that does not start never ends it, so the work runs to its end.
pub async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        pending::<()>().await;
    }
}

/// What `work` gives, or `None` when `stop` ends first: `work` is then dropped. `stop` is polled first, so the handler of
/// Ctrl-C is ready before the first step of `work`; before that Ctrl-C ends the process.
pub async fn until<T>(stop: impl Future<Output = ()>, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = stop => None,
        done = work => Some(done),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::{pending, ready};

    use super::until;

    // Property: the stop drops the work where it stands, and a stop that is there from the start lets it take no step;
    // with no stop the work gives its result. Source of truth: the steps that the work counts here.
    #[tokio::test]
    async fn the_stop_drops_the_work() {
        let steps = Cell::new(0);
        let work = async {
            steps.set(steps.get() + 1);
            pending::<()>().await;
        };
        let stop = async { tokio::task::yield_now().await };
        assert_eq!(until(stop, work).await, None);
        assert_eq!(steps.get(), 1);
        assert_eq!(until(ready(()), async { steps.set(9) }).await, None);
        assert_eq!(steps.get(), 1);
        assert_eq!(until(pending(), async { 7 }).await, Some(7));
    }
}
