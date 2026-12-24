//! What stands beside the number of a count (docs/spec/api.md#counts): how many relays gave their history of its time, and
//! the line to cite it with. The reads run beside the count, so they take no time of it.

use std::time::SystemTime;

use bigbrotr_core::doc::{CountCoverage, Cut, MissingWord, Sought};
use bigbrotr_store::coverage;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::{Engine, migrations};
use serde::Deserialize;

use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::filter::Filter;
use crate::{Query, ReadError};

/// What an answer rests on beside its rows, at an instant.
#[derive(Default, clickhouse::Row, Deserialize)]
pub(crate) struct Ground {
    /// The import runs that had started.
    pub(crate) imports: Vec<u16>,
    /// `none` before the first start of collect.
    pub(crate) config_hash: String,
    /// The newest version of the relay map.
    pub(crate) canon: u32,
}

impl Ground {
    /// Its one row. `end`: the instant in SQL.
    pub(crate) fn sql(end: &str) -> String {
        format!(
            "SELECT (SELECT arraySort(groupArray(id)) FROM bigbrotr.imports FINAL WHERE started < {end}) AS imports, \
             if(count() = 0, 'none', substring(argMax(lower(hex(c.config_hash)), at), 1, 12)) AS config_hash, \
             toUInt32(ifNull((SELECT max(version) FROM bigbrotr.relay_canon WHERE at < {end}), 0)) AS canon \
             FROM bigbrotr.config_log AS c WHERE at < {end}"
        )
    }
}

/// How complete a count is, and the cut that its line names.
pub(crate) struct Beside {
    pub(crate) coverage: Result<CountCoverage, Option<MissingWord>>,
    pub(crate) cut: Cut,
}

impl Query {
    /// `at_ms`: the time of the data. A read that does not fit half of the time of `rest` leaves its number out, never the
    /// count.
    pub(crate) async fn beside_count(
        &self,
        f: &Filter,
        at_ms: i64,
        rest: Rest,
    ) -> Result<Beside, ReadError> {
        let half = rest.half();
        let sql = Ground::sql("now64(3)");
        let (coverage, ground) = tokio::join!(
            half.within(self.covered(f, half)),
            half.within(self.read::<Ground>(&sql, "ground of a count", half)),
        );
        let refused = |e| {
            refused(
                e,
                Sought::Relay,
                Some(rest.budget),
                vec![USE_SQL.to_owned()],
            )
        };
        let coverage = match coverage {
            Ok(coverage) => coverage,
            Err(e) if e.limit().is_some() => Err(Some(MissingWord::OverBudget)),
            Err(e) => return Err(refused(e)),
        };
        let ground = ground.map_err(refused)?.into_iter().next();
        let ground = ground.unwrap_or_default();
        let schema = migrations::list(Engine::ClickHouse).last();
        let day = i32::try_from(at_ms.div_euclid(86_400_000)).unwrap_or(0);
        Ok(Beside {
            coverage,
            cut: Cut {
                as_of: date(day),
                source: self.source.clone(),
                canon: ground.canon,
                canon_removed: None,
                imports: ground.imports,
                config_hash: ground.config_hash,
                schema: schema.map_or(0, |m| m.version),
                software: env!("CARGO_PKG_VERSION").to_owned(),
            },
        })
    }

    async fn covered(
        &self,
        f: &Filter,
        rest: Rest,
    ) -> Result<Result<CountCoverage, Option<MissingWord>>, LookupError> {
        if !f.ids.is_empty() || !f.coordinates.is_empty() {
            return Ok(Err(None));
        }
        let relay = match &f.relay {
            Some(url) => match self.canonical(url, rest).await {
                Ok((relay, _)) => Some(relay),
                // the count itself refuses the relay
                Err(LookupError::NoRelay) => return Ok(Err(None)),
                Err(e) => return Err(e),
            },
            None => None,
        };
        let asked = (f.since.unwrap_or(0), f.until.unwrap_or(u64::MAX));
        let found = coverage::window(self.door(rest), asked, &f.kinds, relay, SystemTime::now());
        Ok(match found.await? {
            Some(c) => Ok(CountCoverage {
                since: c.since,
                // a second of the request would change with each one, and the `etag` with it
                until: f.until.filter(|until| *until <= c.until),
                relays_covered: c.relays_covered,
                relays_collected: c.relays_collected,
                low_coverage: c.low_coverage,
            }),
            None => Err(Some(MissingWord::NotCollected)),
        })
    }
}
