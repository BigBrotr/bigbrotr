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
/// Ctrl-C is ready before the first step of `work`.
pub async fn until<T>(stop: impl Future<Output = ()>, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = stop => None,
        done = work => Some(done),
    }
}
