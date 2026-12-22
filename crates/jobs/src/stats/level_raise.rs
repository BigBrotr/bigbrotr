//! The marks of a level raise (docs/spec/statistics.md#level-raise): a richer row of a stored event keeps its insert
//! day, so no step sees it, and a table of the day job that reads its tags is rebuilt.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::policy::{KindClass, Selector};
use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_store::pg::rows::level_raise::{self as row, LevelRaise, State, Table};
use serde_json::{Map, Value};

use super::run::{self, Job, Session, pg_failed};
use super::sql;
use crate::Error;

/// The kinds whose tags `deletion` reads. No raise changes `current`: `meta` keeps the `d` tag
/// (docs/spec/data.md#levels).
const DELETION: [Kind; 2] = [Kind(5), Kind(62)];

/// Marks `deletion` for a rebuild for each of its kinds that `config_log` raises from `meta`, once per raise. The rows
/// of `level_raise` say which raises have their mark, so a run that stops loses none.
pub(super) async fn mark(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "config_levels";
    let rows: Vec<(i64, String)> = run::rows(job, sql::load(FILE)?, &[], FILE).await?;
    let policies: Vec<(SystemTime, KindPolicy)> = rows
        .iter()
        .filter_map(|(ms, levels)| Some((time(*ms), policy(levels)?)))
        .collect();
    for kind in DELETION {
        let Some(raised) = last_raise(&policies, kind) else {
            continue;
        };
        let number = i32::from(kind.0);
        let old = session
            .pg
            .query_opt(
                "SELECT raised, rebuilt_at FROM level_raise WHERE tbl = $1 AND kind = $2",
                &[&Table::Deletion.as_str(), &number],
            )
            .await
            .map_err(pg_failed("read a level raise"))?;
        let (marked, rebuilt_at) = match &old {
            Some(old) => (Some(old.get::<_, SystemTime>(0)), old.get(1)),
            None => (None, None),
        };
        if marked >= Some(raised) {
            continue;
        }
        let mark = LevelRaise {
            tbl: Table::Deletion,
            kind: number,
            raised,
            state: State::Waiting,
            late: 0,
            rebuilt_at,
        };
        row::put(&session.pg, &mark).await?;
    }
    Ok(())
}

/// The last time that the level of `kind` went from `meta` to `lean` or `full`. A `skip` between the two is no level of
/// a stored row, so it is passed over.
fn last_raise(policies: &[(SystemTime, KindPolicy)], kind: Kind) -> Option<SystemTime> {
    let mut stored = None;
    let mut raised = None;
    for (at, policy) in policies {
        let level = policy.level(kind);
        if level == Level::Skip {
            continue;
        }
        if stored == Some(Level::Meta) && level != Level::Meta {
            raised = Some(*at);
        }
        stored = Some(level);
    }
    raised
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// The level of each kind by `levels` of a `config_log` row (docs/spec/data.md#small-record). `None` for a text that
/// gives no level to some kind: the rows before and after it are then compared with each other.
fn policy(levels: &str) -> Option<KindPolicy> {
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
