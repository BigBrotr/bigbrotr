//! Replay relays with a host of their own, for the tests of the sessions and of the refetch beside each other.

use super::*;

/// Replay relays each with an address, a host name and a corpus of its own, so no cap or pause of one is of another.
/// The class of a paged one says that it walks no history: only a refetch asks it.
#[derive(Default)]
pub(super) struct Own {
    pub(super) nets: Vec<bigbrotr_replay::Handle>,
    pub(super) relays: Vec<(RelayId, RelayUrl)>,
}

impl Own {
    pub(super) async fn add(
        &mut self,
        db: &TempDb,
        corpus: &[Event],
        class: ReplayClass,
        hostile: Option<Hostile>,
    ) -> RelayId {
        let host = self.nets.len();
        self.add_on(db, host, corpus, class, hostile).await
    }

    /// `add` on the host `i`: a port of its own there.
    pub(super) async fn add_on(
        &mut self,
        db: &TempDb,
        i: usize,
        corpus: &[Event],
        class: ReplayClass,
        hostile: Option<Hostile>,
    ) -> RelayId {
        // The ids that it announces and does not have are made at its start.
        let at_start = matches!(
            hostile,
            Some(Hostile::Advertise { .. } | Hostile::AdvertisePopular | Hostile::Withhold { .. })
        );
        let config = Config {
            corpus: corpus.to_vec(),
            relays: usize::from(!at_start),
            rate: Rate::off(),
            hostile: hostile.clone().filter(|_| at_start).into_iter().collect(),
            classes: vec![class],
            served_log: None,
        };
        let net = bigbrotr_replay::Server::spawn_on(own_address(i), config)
            .await
            .unwrap();
        if !at_start {
            net.set_hostile(0, hostile).unwrap();
        }
        let url = canonical(&format!("ws://r{i}{OWN_ADDRESS}:{}", net.addr(0).port())).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        if matches!(class, ReplayClass::Paged) {
            asks::write_class(db, relay, Class::Live).await;
        }
        self.nets.push(net);
        self.relays.push((relay, url));
        relay
    }

    /// The ids that relay `i` was asked, one set for each request.
    pub(super) fn asked(&self, i: usize) -> Vec<BTreeSet<EventId>> {
        asked_by_id(&self.nets[i], 0)
    }
}

/// The ids with a sighting of `relay` by `method`.
pub(super) async fn seen(db: &TempDb, relay: RelayId, method: &str) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ? AND toString(method) = ?")
        .bind(relay.0)
        .bind(method)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .collect()
}
