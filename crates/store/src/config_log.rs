//! `config_log` (docs/spec/data.md#small-record): one row per collect start, so every surface tells "provenance was
//! off" or "this kind was `skip`" from "nothing was there" (docs/spec/config.md#provenance, docs/spec/data.md,
//! "Provenance `off`"). collect writes it; the coverage of the statistics reads the row at its cut.

use std::ops::RangeInclusive;

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::policy::{KindClass, Kinds, Selector};
use bigbrotr_core::url::Network;
use bigbrotr_core::{Kind, KindPolicy, Level};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::lookup::Door;
use crate::reading::Reading;
use crate::{Error, Store, ch_error};

/// What `config_log` keeps of the configuration of one collect start.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigStart {
    /// The start, Unix ms.
    pub at_ms: i64,
    /// The sha256 of the normalized `[collect]` table.
    pub config_hash: [u8; 32],
    pub provenance: Provenance,
    /// The effective level per kind rule, and `content_max` in bytes when the file sets one, kept as its JSON text.
    pub levels: Value,
    /// The oldest `created_at` that history asks for; 0: all, `u64::MAX`: none.
    pub since: u64,
    pub networks: Vec<Network>,
}

/// What history asks for with one configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The oldest `created_at`; 0: all, `u64::MAX`: none.
    pub since: u64,
    /// The kinds that it does not ask for, as sorted runs `(first, last)` that never touch. A count with no kind
    /// compares them with the notes of the sessions, so both are of `Kinds::history`
    /// (docs/spec/statistics.md#coverage).
    pub skipped: Vec<(u16, u16)>,
}

#[derive(clickhouse::Row, Serialize)]
struct Row {
    at: i64,
    config_hash: [u8; 32],
    /// The value of the `Enum8`: `all` = 1, `off` = 2.
    provenance: i8,
    levels: String,
    since: u64,
    networks: Vec<&'static str>,
}

impl Store {
    /// Inserts the one `config_log` row of `start` as the ClickHouse user of this store: `collect` for collect, which
    /// has `INSERT` on the record. Each call writes a row, also for a start equal to an earlier one: the table keeps
    /// every period.
    pub async fn log_config(&self, start: &ConfigStart) -> Result<(), Error> {
        let at = "insert the config_log row";
        let row = Row {
            at: start.at_ms,
            config_hash: start.config_hash,
            provenance: match start.provenance {
                Provenance::All => 1,
                Provenance::Off => 2,
            },
            levels: start.levels.to_string(),
            since: start.since,
            networks: start.networks.iter().map(|n| n.as_str()).collect(),
        };
        let mut insert = self
            .clickhouse()
            .insert::<Row>("config_log")
            .await
            .map_err(ch_error(at))?;
        insert.write(&row).await.map_err(ch_error(at))?;
        insert.end().await.map_err(ch_error(at))
    }

    /// What the last start or reload of collect up to the end of the insert day `cut` asked for. `None`: there was
    /// none, or `policy` does not read its levels.
    pub async fn asked_at(&self, cut: u16) -> Result<Option<Asked>, Error> {
        asked_at(&self.reading(), cut).await
    }
}

impl Door<'_> {
    /// `Store::asked_at` inside the limits of the request.
    pub async fn asked_at(self, cut: u16) -> Result<Option<Asked>, Error> {
        asked_at(&self.clickhouse(), cut).await
    }
}

/// `Store::asked_at` through `ch`, a client of the store that can carry the limits of a request.
pub(crate) async fn asked_at(ch: &Reading, cut: u16) -> Result<Option<Asked>, Error> {
    let row: Option<(u64, String)> = ch
        .query(
            "SELECT since, levels FROM config_log WHERE at < toDateTime64(toDate(?) + 1, 3, 'UTC') \
             ORDER BY at DESC LIMIT 1",
        )
        .bind(cut)
        .fetch_optional()
        .await
        .map_err(ch_error("read the config_log row at a cut"))?;
    Ok(row.and_then(|(since, levels)| {
        Some(Asked {
            since,
            skipped: Kinds::history(&policy(&levels)?)
                .skipped()
                .into_iter()
                .map(RangeInclusive::into_inner)
                .collect(),
        })
    }))
}

/// The level of each event by `levels` of a `config_log` row (docs/spec/data.md#small-record). `None` for a text that
/// gives no level to some kind.
pub fn policy(levels: &str) -> Option<KindPolicy> {
    let levels: Map<String, Value> = serde_json::from_str(levels).ok()?;
    let (mut default, mut content_max) = (None, None);
    let mut rules = Vec::new();
    for (left, right) in &levels {
        if left == CONTENT_MAX {
            content_max = Some(u32::try_from(right.as_u64()?).ok()?);
            continue;
        }
        let level = level(right.as_str()?)?;
        if left == "default" {
            default = Some(level);
        } else {
            rules.push((selector(left)?, level));
        }
    }
    let policy = KindPolicy::new(&rules, default?).ok()?;
    Some(policy.with_content_max(content_max))
}

/// The member of `levels` that is no level: the limit in bytes of docs/spec/config.md#content-max.
pub const CONTENT_MAX: &str = "content_max";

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
