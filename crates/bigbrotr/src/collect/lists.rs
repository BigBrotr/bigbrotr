//! The kinds that live lists: read from the record at the start of the role and once a day.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_store::door::RuleNow;
use bigbrotr_store::{Error, Store};
use tokio::sync::watch;

/// The time between two reads of the kinds of the record.
pub(super) const EVERY: Duration = Duration::from_hours(24);

/// The lists as they are now, for the actors. `None`: live lists no known kinds.
pub(super) type Now = Option<watch::Receiver<Arc<LiveLists>>>;

/// The lists of `rule` over the kinds that the record holds now. `None`: live lists no known kinds with this rule.
pub(super) async fn read(store: &Store, rule: &Rule) -> Result<Option<LiveLists>, Error> {
    Ok(LiveLists::of(rule.kinds(), store.record_kinds().await?))
}

/// Reads again after each `every` and gives `lists` the new ones, which the next live subscription of each relay
/// takes. After a read that fails the lists stay as they are until the next.
pub(super) async fn keep(
    store: Arc<Store>,
    rule: RuleNow,
    lists: watch::Sender<Arc<LiveLists>>,
    every: Duration,
) {
    loop {
        tokio::time::sleep(every).await;
        match read(&store, &rule.get()).await {
            Ok(Some(new)) => {
                lists.send_replace(Arc::new(new));
            }
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(error = %e, "the kinds of the record are not read; live lists the kinds of the last read");
            }
        }
    }
}
