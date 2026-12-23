//! The kinds that live lists (docs/spec/collect.md#live-filter): read from the record at the start of the role and once
//! a day, and written into it before a subscription names them.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::KindPolicy;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_store::{Error, Store};
use tokio::sync::watch;

/// The time between two reads of the kinds of the record.
pub(super) const EVERY: Duration = Duration::from_hours(24);

/// The lists as they are now, for the actors. `None`: live lists no known kinds.
pub(super) type Now = Option<watch::Receiver<Arc<LiveLists>>>;

/// The lists of `policy` over the kinds that the record holds now, with their rows written. `None`: live lists no
/// known kinds with this policy.
pub(super) async fn read(store: &Store, policy: &KindPolicy) -> Result<Option<LiveLists>, Error> {
    let Some(lists) = LiveLists::of(policy, store.record_kinds().await?) else {
        return Ok(None);
    };
    store.log_kind_lists(&[&lists.known, &lists.public]).await?;
    Ok(Some(lists))
}

/// Reads again after each `every` and gives `lists` the new ones, which the next live subscription of each relay
/// takes. After a read that fails the lists stay as they are until the next.
pub(super) async fn keep(
    store: Arc<Store>,
    policy: Arc<KindPolicy>,
    lists: watch::Sender<Arc<LiveLists>>,
    every: Duration,
) {
    loop {
        tokio::time::sleep(every).await;
        match read(&store, &policy).await {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Kind, Level};
    use bigbrotr_replay::fixtures;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::collect::history::tests::sightings_by_writer;

    fn has(lists: &LiveLists, kind: u16) -> bool {
        assert_eq!(
            lists.known.kinds().contains(&Kind(kind)),
            lists.public.kinds().contains(&Kind(kind))
        );
        lists.known.kinds().contains(&Kind(kind))
    }

    // Property: a kind that no NIP names is in the lists of the first read after the record holds an event of it, with no
    // restart, and in no list before; an ephemeral kind and a kind at `skip` never join. Each list that is given has its
    // row, one after any number of reads. A policy with a short list of kept kinds has no lists and writes no row.
    // Source of truth: docs/spec/collect.md#live-filter; the rows of `kind_lists`.
    #[tokio::test]
    async fn a_new_kind_joins_at_the_next_read() {
        let db = TempDb::new().await;
        let store = Arc::new(db.store_as("collect").await);
        let skip = [(
            bigbrotr_core::policy::Selector::Kind(Kind(39_125)),
            Level::Skip,
        )];
        let short = KindPolicy::new(&[], Level::Skip).unwrap();
        assert_eq!(read(&store, &short).await.unwrap(), None);
        let policy = Arc::new(KindPolicy::new(&skip, Level::Full).unwrap());
        let first = read(&store, &policy).await.unwrap().unwrap();
        assert!(!has(&first, 39_123));

        let url = canonical("wss://relay.example.org").unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        let events = [39_123, 39_125, 21_421].map(|kind| {
            let key = &fixtures::keys()[0];
            fixtures::signed(key, 1_796_774_400, Kind(kind), Vec::new(), String::new())
        });
        sightings_by_writer(&db, &events.each_ref().map(|e| (e, relay))).await;
        let (lists, mut now) = watch::channel(Arc::new(first.clone()));
        let every = Duration::from_millis(1);
        let task = tokio::spawn(keep(Arc::clone(&store), policy, lists, every));
        while !has(&now.borrow_and_update(), 39_123) {
            now.changed().await.unwrap();
        }
        now.changed().await.unwrap();
        task.abort();
        let last = Arc::clone(&now.borrow());
        assert!(!has(&last, 39_125) && !has(&last, 21_421));

        let rows: Vec<String> = db
            .clickhouse()
            .query("SELECT concat(name, ' ', toString(kinds)) FROM kind_lists FINAL ORDER BY name")
            .fetch_all()
            .await
            .unwrap();
        let mut want: Vec<String> = [&first.known, &first.public, &last.known, &last.public]
            .iter()
            .map(|l| {
                let kinds: Vec<String> = l.kinds().iter().map(|k| k.0.to_string()).collect();
                format!("{} [{}]", l.name(), kinds.join(","))
            })
            .collect();
        want.sort();
        assert_eq!(rows, want);
    }
}
