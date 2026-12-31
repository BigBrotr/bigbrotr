//! The kinds of which a filter by a tag can miss a stored event (docs/spec/statistics.md#untagged): the event was stored
//! at `meta` and lost the tag, so that it is not found says nothing of it. And why a number of the relay can be too
//! low.

use std::collections::BTreeSet;

use bigbrotr_core::doc::{KindRange, Sought, without_tags};
use bigbrotr_core::policy::{EPHEMERAL, KindRuns};
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::lookup::Limit;

use crate::doors::{AGAIN, Rest, USE_SQL, refused};
use crate::{Budget, Filter, Party, Query, ReadError};

/// Why the number of events that a relay has for its filters can be too low (docs/spec/api.md#archive-relay, `COUNT`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lacks {
    /// The kinds of which it can have lost a tag of a filter.
    untagged: Vec<KindRange>,
    /// The kinds that a filter asks for and that are not stored in full here.
    in_part: BTreeSet<u16>,
}

impl Lacks {
    pub fn join(&mut self, more: Lacks) {
        for kind in more.untagged {
            if !self.untagged.contains(&kind) {
                self.untagged.push(kind);
            }
        }
        self.in_part.extend(more.in_part);
    }

    /// In one line; `None`: the number is whole.
    pub fn why(&self) -> Option<String> {
        let is_said = |kind: &u16| {
            self.untagged.iter().any(|said| match said {
                KindRange::One(one) => one == kind,
                KindRange::Range([from, to]) => (from..=to).contains(&kind),
            })
        };
        let in_part = self.in_part.iter().filter(|kind| !is_said(kind));
        let in_part: KindRuns = in_part.copied().map(Kind).collect();
        let in_part = match in_part.runs() {
            [] => None,
            [[from, to]] if from == to => Some(format!("kind {from} is not stored in full here")),
            _ => Some(format!("kinds {in_part} are not stored in full here")),
        };
        let why: Vec<String> = without_tags(&self.untagged)
            .into_iter()
            .chain(in_part)
            .collect();
        (!why.is_empty()).then(|| why.join("; "))
    }
}

impl Query {
    /// What the number of a relay for `f` lacks, for `party`. A filter that names no kind asks for each one that `party`
    /// gets, but the ephemeral ones, which no relay keeps. The events that this installation signs are all here, whatever
    /// the level of their kind.
    pub async fn lacks_of_relay(
        &self,
        f: &Filter,
        party: &Party,
        budget: Budget,
    ) -> Result<Lacks, ReadError> {
        let is_open = |kind: Kind| !(party.is_empty() && kind.is_restricted());
        let is_in_part = |kind: &u16| self.kinds.level(Kind(*kind)) != Level::Full;
        let is_asked = |kind: &u16| is_open(Kind(*kind)) && !EPHEMERAL.contains(kind);
        let mut in_part: BTreeSet<u16> = match f.kinds.is_empty() {
            true => (0..=u16::MAX).filter(is_asked).filter(is_in_part).collect(),
            false => f.kinds.iter().copied().filter(is_in_part).collect(),
        };
        if !in_part.is_empty() && self.is_of_own_keys(f).await? {
            in_part.clear();
        }
        Ok(Lacks {
            untagged: self.untagged_by(f, is_open, Rest::of(budget)).await?,
            in_part,
        })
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
        let arrived = (
            ms(f.arrived_since.unwrap_or(0)),
            ms(f.arrived_until.unwrap_or(u64::MAX)),
        );
        let is_bare = periods.bare(&self.kinds, arrived);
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
