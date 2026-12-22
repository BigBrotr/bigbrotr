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

/// The most kinds that a request lists, and the most runs that the note of a session holds
/// (docs/spec/collect.md#sessions). Past the first, a session notes the skipped kinds and not the kept ones.
const MOST: usize = 64;

/// The kinds that history does not ask for with `policy`, as a history session notes them
/// (docs/spec/statistics.md#coverage): a list of more than `MOST` runs names some kept kinds as skipped, and a count
/// with no kind compares the two. A list of kept kinds is exact, and so is its complement.
fn skipped(policy: &KindPolicy) -> Vec<[u16; 2]> {
    let mut runs: Vec<[u16; 2]> = Vec::new();
    let mut kept = 0;
    for k in 0..=u16::MAX {
        let kind = Kind(k);
        if policy.level(kind) != Level::Skip && kind.class() != Some(KindClass::Ephemeral) {
            kept += 1;
            continue;
        }
        match runs.last_mut() {
            Some([_, last]) if last.checked_add(1) == Some(k) => *last = k,
            _ => runs.push([k, k]),
        }
    }
    while kept > MOST && runs.len() > MOST {
        // The two runs with the fewest kinds between them become one, the first two on a tie.
        let at = (1..runs.len()).min_by_key(|&i| runs[i][0] - runs[i - 1][1]);
        let Some(at) = at else { break };
        runs[at - 1][1] = runs[at][1];
        runs.remove(at);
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_net::live::Kinds;

    use super::{policy, skipped};

    /// The skipped kinds that a history session notes with the levels `levels`.
    fn noted(levels: &str) -> Vec<[u16; 2]> {
        let note = Kinds::history(&policy(levels).unwrap()).note();
        let note: serde_json::Value = serde_json::from_str(&format!("{{{note}}}")).unwrap();
        let runs = |key: &str| -> Option<Vec<[u16; 2]>> {
            serde_json::from_value(note.get(key)?.clone()).ok()
        };
        let Some(kept) = runs("kept") else {
            return runs("skipped").unwrap();
        };
        let mut gaps = Vec::new();
        let mut from = 0;
        for [first, last] in kept {
            if from < u32::from(first) {
                gaps.push([u16::try_from(from).unwrap(), first - 1]);
            }
            from = u32::from(last) + 1;
        }
        if let Ok(from) = u16::try_from(from) {
            gaps.push([from, u16::MAX]);
        }
        gaps
    }

    // Property: the skipped kinds of a configuration are those that its history sessions note, whatever form the note
    // has: with rules that skip a few kinds, one that keeps an ephemeral kind, a short list of kept kinds, 64 of them,
    // 65, and so many single kinds that runs join. Source of truth: the note that `bigbrotr-net` writes into a session.
    #[test]
    fn skipped_as_a_session_notes_it() {
        let every_third = |n: u32| {
            let rules: Vec<String> = (0..n)
                .map(|k| format!(r#""{}":"full""#, k * 3 + 1))
                .collect();
            format!(r#"{{{},"default":"skip"}}"#, rules.join(","))
        };
        let gaps = |n: u32| {
            let rules: Vec<String> = (1..=n).map(|k| format!(r#""{}":"skip""#, k * k)).collect();
            format!(r#"{{{},"default":"full"}}"#, rules.join(","))
        };
        let of = |levels: &str| {
            let runs = skipped(&policy(levels).unwrap());
            assert_eq!(runs, noted(levels), "{levels}");
            runs
        };
        assert_eq!(of(r#"{"default":"full"}"#), [[20_000, 29_999]]);
        assert_eq!(
            of(r#"{"7":"skip","20001":"full","default":"full"}"#),
            [[7, 7], [20_000, 29_999]]
        );
        assert_eq!(
            of(r#"{"0":"full","7":"full","65535":"meta","default":"skip"}"#),
            [[1, 6], [8, 65_534]]
        );
        assert_eq!(of(r#"{"default":"skip"}"#), [[0, 65_535]]);
        assert_eq!(of(&every_third(64)).len(), 65);
        assert_eq!(of(&every_third(65)).len(), 64);
        assert_eq!(of(&every_third(200)).len(), 64);
        assert_eq!(of(&gaps(63)).len(), 64);
        assert_eq!(of(&gaps(100)).len(), 64);
    }
}
