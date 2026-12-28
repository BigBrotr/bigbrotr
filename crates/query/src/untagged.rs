//! The kinds of which a filter by a tag can miss a stored event (docs/spec/statistics.md#untagged): the event was stored
//! at `meta` and lost the tag, so that it is not found says nothing of it.

use std::collections::BTreeSet;

use bigbrotr_core::doc::{KindRange, Sought};
use bigbrotr_core::policy::KindRuns;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::lookup::Limit;
use bigbrotr_store::periods::Time;

use crate::doors::{AGAIN, Rest, USE_SQL, refused};
use crate::{Budget, Filter, Party, Query, ReadError};

impl Query {
    /// Those of `f` that a relay can serve to `party`.
    pub async fn untagged_of_relay(
        &self,
        f: &Filter,
        party: &Party,
        budget: Budget,
    ) -> Result<Vec<KindRange>, ReadError> {
        let is_open = |kind: Kind| !(party.is_empty() && kind.is_restricted());
        self.untagged_by(f, is_open, Rest::of(budget)).await
    }

    /// Those of `f` that this caller gets, each with its number; where `f` names no kind, those of every kind, as ranges.
    /// A kind of `f` at `skip` is left out: `skipped_kinds` names it.
    pub(crate) async fn untagged(
        &self,
        f: &Filter,
        rest: Rest,
    ) -> Result<Vec<KindRange>, ReadError> {
        self.untagged_by(f, |kind| !self.hides(kind), rest).await
    }

    async fn untagged_by(
        &self,
        f: &Filter,
        is_open: impl Fn(Kind) -> bool,
        rest: Rest,
    ) -> Result<Vec<KindRange>, ReadError> {
        if f.tags.is_empty() {
            return Ok(Vec::new());
        }
        let periods = rest.within(self.periods(rest)).await;
        let periods = periods.map_err(|e| {
            // no field of the filter makes this read smaller
            let again = matches!(e.limit(), Some(Limit::Time)).then_some(AGAIN);
            let fix = again.into_iter().chain([USE_SQL]).map(str::to_owned);
            refused(e, Sought::Event, Some(rest.budget), fix.collect())
        })?;
        let ms = |ms: u64| i64::try_from(ms).unwrap_or(i64::MAX);
        let time = Time {
            created: ms(f.since.unwrap_or(0).saturating_mul(1_000)),
            arrived: (
                ms(f.arrived_since.unwrap_or(0)),
                ms(f.arrived_until.unwrap_or(u64::MAX)),
            ),
        };
        let is_bare = periods.bare(&self.kinds, time);
        let is_lost = |kind: Kind| {
            let mut letters = f.tags.keys();
            letters.any(|letter| !Level::Meta.keeps(kind, *letter))
        };
        let is_untagged = |kind: &Kind| is_open(*kind) && is_bare(kind.0) && is_lost(*kind);
        // a coordinate names the kind of its events
        let of_coordinates: BTreeSet<u16> = f.coordinates.iter().map(|c| c.kind.0).collect();
        if f.kinds.is_empty() && of_coordinates.is_empty() {
            let every: KindRuns = (0..=u16::MAX).map(Kind).filter(is_untagged).collect();
            let ranges = every.runs().iter().map(|[from, to]| match from == to {
                true => KindRange::One(*from),
                false => KindRange::Range([*from, *to]),
            });
            return Ok(ranges.collect());
        }
        let named: Vec<u16> = match f.kinds.is_empty() {
            true => of_coordinates.into_iter().collect(),
            false => f.kinds.clone(),
        };
        let named = named.into_iter().map(Kind);
        let named = named.filter(|kind| self.kinds.level(*kind) != Level::Skip);
        let named = named.filter(is_untagged);
        Ok(named.map(|kind| KindRange::One(kind.0)).collect())
    }
}
