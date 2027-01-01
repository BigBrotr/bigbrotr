//! Why a number that the relay gives can be too low: it asks for kinds that this installation does not keep whole.

use std::collections::BTreeSet;

use bigbrotr_core::filter::Filter;
use bigbrotr_core::policy::{EPHEMERAL, KindRuns};
use bigbrotr_core::{Kind, Level};

use crate::{Query, ReadError};

/// The kinds that a filter asks for and that are not stored in full here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lacks(BTreeSet<u16>);

impl Lacks {
    pub fn join(&mut self, more: Lacks) {
        self.0.extend(more.0);
    }

    /// In one line; `None`: the number is whole.
    pub fn why(&self) -> Option<String> {
        let kinds: KindRuns = self.0.iter().copied().map(Kind).collect();
        match kinds.runs() {
            [] => None,
            [[from, to]] if from == to => Some(format!("kind {from} is not stored in full here")),
            _ => Some(format!("kinds {kinds} are not stored in full here")),
        }
    }
}

impl Query {
    /// What the number of a relay for `f` lacks. A filter that names no kind asks for each one but the ephemeral ones,
    /// which no relay keeps. The events that this installation signs are all here, whatever is kept of their kind.
    pub async fn lacks_of_relay(&self, f: &Filter) -> Result<Lacks, ReadError> {
        let is_in_part = |kind: &u16| self.kinds.level(Kind(*kind)) != Level::Full;
        let is_asked = |kind: &u16| !EPHEMERAL.contains(kind);
        let in_part: BTreeSet<u16> = match f.kinds.is_empty() {
            true => (0..=u16::MAX).filter(is_asked).filter(is_in_part).collect(),
            false => f.kinds.iter().copied().filter(is_in_part).collect(),
        };
        if in_part.is_empty() || self.is_of_own_keys(f).await? {
            return Ok(Lacks::default());
        }
        Ok(Lacks(in_part))
    }
}
