//! The kind registry with what this installation keeps of each kind (docs/spec/api.md#res-kinds). It reads the build and
//! the configuration and no engine, so it is whole and has no pages.

use bigbrotr_core::doc::{
    KindsDoc, KindsFormat, Link, ProblemField, kinds_named, kinds_of_registry,
};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::policy::KindPolicy;

use crate::error::invalid;
use crate::{Query, ReadError};
use bigbrotr_core::filter::MAX_VALUES;

/// The kinds that a request asks for: every line of the registry, the lines of some families, or some numbers.
#[derive(Clone, Debug, Default)]
pub struct KindsAsk {
    /// One item for each, also for one that no line names; not with `families`.
    pub kinds: Vec<u16>,
    pub families: Vec<Family>,
}

/// The document at the time of the request `now_ms`, with the levels of `policy`.
pub fn kinds(ask: &KindsAsk, policy: &KindPolicy, now_ms: i64) -> Result<KindsDoc, ReadError> {
    let refused = |field: &str, reason: String| {
        let field = ProblemField::new(field, reason);
        Err(invalid(vec![field]))
    };
    if !ask.kinds.is_empty() && !ask.families.is_empty() {
        let reason = "it cannot stand beside kinds: each of the two names the kinds".to_owned();
        return refused("family", reason);
    }
    let mut kinds = ask.kinds.clone();
    kinds.sort_unstable();
    kinds.dedup();
    if kinds.len() > MAX_VALUES {
        return refused("kinds", format!("it has more than {MAX_VALUES} values"));
    }
    let mut link = Link::to("/v1/kinds");
    if !kinds.is_empty() {
        link = link.word("kinds", &kinds);
    }
    if !ask.families.is_empty() {
        link = link.word("family", &ask.families);
    }
    let items = if kinds.is_empty() {
        kinds_of_registry(&ask.families, policy)
    } else {
        kinds_named(&kinds, policy)
    };
    Ok(KindsDoc {
        format: KindsFormat::V1,
        items,
        as_of_ms: now_ms,
        links: link.into(),
    })
}

impl Query {
    /// `bigbrotr.kinds/1` with the levels of this installation.
    pub fn kinds(&self, ask: &KindsAsk, now_ms: i64) -> Result<KindsDoc, ReadError> {
        kinds(ask, &self.kinds, now_ms)
    }
}
