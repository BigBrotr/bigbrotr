//! The first page: what the record holds now, from the state of the installation and the registry, and what the last night counted.

use bigbrotr_core::clock;
use bigbrotr_core::doc::{RelayState as Life, Sought};
use bigbrotr_core::filter::Filter;
use bigbrotr_core::num;
use bigbrotr_pages::overview::Overview;
use bigbrotr_pages::shape::{
    AVERAGE_COPIES, Count, Course, EVENTS, Moved, OverTime, SHARE_ONE_RELAY,
};
use bigbrotr_pages::things::{Names, RelayState};

use crate::changes::{self, WEEK};
use crate::counted::{Night, Number, Sum, kinds_of, over_months};
use crate::installation::Installation;
use crate::reader::Reader;
use crate::relay::{standing::seconds, standing::standing};
use crate::this_installation::{reading_back, since};
use crate::{Budget, Query, ReadError};

const LATEST: usize = 10;

impl Query {
    pub async fn overview(
        &self,
        from: &Installation,
        budget: Budget,
    ) -> Result<Overview, ReadError> {
        let status = from.status().await?;
        let db = Reader::new(self, Sought::Event, budget);
        let now_ms = clock::now_ms();
        let relays = db.part(|db| self.relay_states(now_ms, db)).await;
        let changes = Box::pin(db.part(|db| self.changed((WEEK, None), 1, now_ms, db))).await;
        let night = db.night().await?;
        let mut answer = Overview {
            as_of: seconds(now_ms),
            installation: self.source().name.clone(),
            since: since(&status),
            counted_to: night.as_ref().map(|night| night.to()),
            names: Names::new(),
            relays,
            events: status.stored.unwrap_or(0),
            newest_ms: None,
            events_counted: None,
            copies: None,
            pubkeys: None,
            pubkeys_in_30_days: None,
            copies_per_event: None,
            on_one_relay_only: None,
            relays_for_90_percent: None,
            delay_s: None,
            no_longer_found_in_30_days: None,
            reading_back: reading_back(&status),
            events_by_month: None,
            over_time: None,
            changes,
            kinds: None,
            latest: None,
        };
        let all = Filter::default();
        let latest = self
            .newest_events(&all, LATEST, &mut answer.names, db)
            .await;
        answer.latest = latest;
        let newest = db.part(|db| db.registry(self.store.newest_epoch())).await;
        answer.newest_ms = newest.flatten().and_then(|ms| i64::try_from(ms).ok());
        if let Some(night) = &night {
            self.of_night(&mut answer, night, db).await;
        }
        Ok(answer)
    }

    async fn of_night(&self, answer: &mut Overview, night: &Night, db: Reader<'_>) {
        if let Some(cells) = db.part(|db| night.cells(db)).await {
            let months = &cells.months(|_| true);
            answer.kinds = Some(kinds_of(&cells.kinds()));
            let all = Sum::of(months);
            answer.events_counted = Some(all.events);
            answer.copies = Some(all.copies);
            answer.copies_per_event = all.average();
            answer.on_one_relay_only = all.share_on_one();
            let events: Number = |one| Some(num::float(one.events));
            answer.events_by_month = Some(over_months(night.day(), months, &[(EVENTS, events)]));
            let counts: [(Count, Number); 2] = [
                (AVERAGE_COPIES, Sum::average),
                (SHARE_ONE_RELAY, Sum::share_on_one),
            ];
            let mut over_time = over_months(night.day(), months, &counts);
            over_time
                .counts
                .extend(answer.relays.as_deref().map(|all| online(all, &over_time)));
            answer.over_time = Some(over_time);
        }
        answer.pubkeys = db.part(|db| night.pubkeys(db)).await.flatten();
        let delays = db.part(|db| night.delays(1, None, db)).await;
        answer.delay_s = delays.and_then(|all| all.in_30_days.half_s());
        let active = db.part(|db| night.volume_30_days(None, db)).await;
        answer.pubkeys_in_30_days = active.map(|all| all.iter().map(|one| one.pubkeys).sum());
        let lost = db.part(|db| night.lost(30, db)).await.flatten();
        answer.no_longer_found_in_30_days = lost.map(|all| all.iter().map(|(_, n)| n).sum());
    }

    /// The state of each relay, in the order in which they were found.
    async fn relay_states(
        &self,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Result<Vec<RelayState>, ReadError> {
        let mut all = self.registry(db, now_ms).await?;
        all.retain(|relay| relay.state != Life::Alias);
        all.sort_by_key(|relay| relay.id);
        let state = |relay| standing(relay, now_ms).state;
        Ok(all.iter().map(state).collect())
    }
}

/// The relays that answer, which are known only now.
fn online(all: &[RelayState], beside: &OverTime) -> Course {
    let now = changes::online(all.iter().map(|state| (*state, 1))).map(num::float);
    let steps = beside.counts.first().map_or(1, |one| one.values.len());
    let mut values = vec![None; steps];
    if let Some(last) = values.last_mut() {
        *last = now;
    }
    Course {
        count: Count::new("relays_online", "Relays online"),
        now: now.map(|now| Moved { now, before: None }),
        values,
    }
}
