//! What collect was told to ask for, as `config_log` keeps it (docs/spec/data.md#small-record).

use bigbrotr_core::policy::{KindClass, Selector};
use bigbrotr_core::{Kind, KindPolicy, Level};
use serde_json::{Map, Value};

use super::run::{self, Job};
use super::sql;
use crate::Error;

/// What history asks for with one configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Asked {
    /// The oldest `created_at`; 0: all, `u64::MAX`: none.
    pub(super) since: u64,
    /// The kinds that it does not ask for, as sorted runs `[first, last]` that never touch: those at level `skip`, and
    /// the ephemeral ones, which it never asks for (docs/spec/config.md#kinds).
    pub(super) skipped: Vec<[u16; 2]>,
}

/// What the last start or reload of collect up to the end of the insert day `cut` asked for. `None`: there was none.
pub(super) async fn at(job: Job<'_>, cut: u16) -> Result<Option<Asked>, Error> {
    const FILE: &str = "config_at";
    let rows: Vec<(u64, String)> =
        run::rows(job, sql::load(FILE)?, &[("cut", cut.into())], FILE).await?;
    Ok(rows.first().and_then(|(since, levels)| {
        Some(Asked {
            since: *since,
            skipped: skipped(&policy(levels)?),
        })
    }))
}

fn skipped(policy: &KindPolicy) -> Vec<[u16; 2]> {
    let mut runs: Vec<[u16; 2]> = Vec::new();
    for k in 0..=u16::MAX {
        let kind = Kind(k);
        if policy.level(kind) != Level::Skip && kind.class() != Some(KindClass::Ephemeral) {
            continue;
        }
        match runs.last_mut() {
            Some([_, last]) if last.checked_add(1) == Some(k) => *last = k,
            _ => runs.push([k, k]),
        }
    }
    runs
}

/// The level of each kind by `levels` of a `config_log` row (docs/spec/data.md#small-record). `None` for a text that
/// gives no level to some kind.
pub(super) fn policy(levels: &str) -> Option<KindPolicy> {
    let levels: Map<String, Value> = serde_json::from_str(levels).ok()?;
    let mut default = None;
    let mut rules = Vec::new();
    for (left, right) in &levels {
        let level = level(right.as_str()?)?;
        if left == "default" {
            default = Some(level);
        } else {
            rules.push((selector(left)?, level));
        }
    }
    KindPolicy::new(&rules, default?).ok()
}

fn level(name: &str) -> Option<Level> {
    Some(match name {
        "full" => Level::Full,
        "lean" => Level::Lean,
        "meta" => Level::Meta,
        "skip" => Level::Skip,
        _ => return None,
    })
}

fn selector(left: &str) -> Option<Selector> {
    let kind = |text: &str| text.parse().ok().map(Kind);
    Some(match left {
        "encrypted" => Selector::Encrypted,
        "regular" => Selector::Class(KindClass::Regular),
        "replaceable" => Selector::Class(KindClass::Replaceable),
        "addressable" => Selector::Class(KindClass::Addressable),
        _ => match left.split_once('-') {
            Some((lo, hi)) => Selector::Range(kind(lo)?, kind(hi)?),
            None => Selector::Kind(kind(left)?),
        },
    })
}
