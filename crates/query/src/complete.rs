//! What stands beside the number of a count (docs/spec/api.md#counts): how many relays gave their history of its time, and
//! the line to cite it with.

use std::time::SystemTime;

use bigbrotr_core::doc::{Behind, CountCoverage, Cut, MissingWord, Sought};
use bigbrotr_store::coverage;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::{Engine, migrations};
use serde::Deserialize;

use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::filter::Filter;
use crate::{Budget, Query, ReadError};

/// What an answer rests on beside its rows, at an instant.
#[derive(Default, clickhouse::Row, Deserialize)]
pub(crate) struct Ground {
    /// The import runs that had started.
    pub(crate) imports: Vec<u16>,
    /// `none` before the first start of collect.
    pub(crate) config_hash: String,
    /// The newest version of the relay map now.
    pub(crate) canon: u32,
}

impl Ground {
    /// Its one row. `end`: the instant in SQL.
    pub(crate) fn sql(end: &str) -> String {
        format!(
            "SELECT (SELECT arraySort(groupArray(id)) FROM bigbrotr.imports FINAL WHERE started < {end}) AS imports, \
             if(count() = 0, 'none', substring(argMax(lower(hex(c.config_hash)), at), 1, 12)) AS config_hash, \
             toUInt32(ifNull((SELECT max(version) FROM bigbrotr.relay_canon), 0)) AS canon \
             FROM bigbrotr.config_log AS c WHERE at < {end}"
        )
    }
}

impl Query {
    /// What stands behind a number of the stored events of `f`, for a page that has the number from its rows or from
    /// `count_to`; `count` has it in its document. A read that does not fit `budget` is `over_budget`.
    pub async fn behind(&self, f: &Filter, budget: Budget) -> Result<Behind, ReadError> {
        self.behind_in(f, Rest::of(budget)).await
    }

    /// `behind` in what is left of the time of a request.
    pub(crate) async fn behind_in(&self, f: &Filter, rest: Rest) -> Result<Behind, ReadError> {
        let f = &self.open_part(f);
        match rest.within(self.covered(f, rest)).await {
            Ok(coverage) => Ok(Behind(coverage)),
            Err(e) if e.limit().is_some() => Ok(Behind(Err(Some(MissingWord::OverBudget)))),
            Err(e) => Err(refused(
                e,
                Sought::Relay,
                Some(rest.budget),
                vec![USE_SQL.to_owned()],
            )),
        }
    }

    /// The cut that the line of a count names. `at_ms`: the time of the data.
    pub(crate) async fn cut_of_now(&self, at_ms: i64, rest: Rest) -> Result<Cut, ReadError> {
        let sql = Ground::sql("now64(3)");
        let ground = self.read::<Ground>(&sql, "ground of a count", rest);
        let ground = rest.within(ground).await;
        let ground = ground.map_err(|e| {
            refused(
                e,
                Sought::Relay,
                Some(rest.budget),
                vec![USE_SQL.to_owned()],
            )
        })?;
        let ground = ground.into_iter().next().unwrap_or_default();
        let schema = migrations::list(Engine::ClickHouse).last();
        let day = i32::try_from(at_ms.div_euclid(86_400_000)).unwrap_or(0);
        Ok(Cut {
            as_of: date(day),
            source: self.source.clone(),
            canon: ground.canon,
            canon_old_months: Vec::new(),
            canon_removed: None,
            imports: ground.imports,
            config_hash: ground.config_hash,
            schema: schema.map_or(0, |m| m.version),
            software: env!("CARGO_PKG_VERSION").to_owned(),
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
