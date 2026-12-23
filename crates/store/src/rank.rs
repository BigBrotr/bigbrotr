//! The runs of the ranking, for a reader that needs the newest ones only (docs/spec/statistics.md#rank).

use bigbrotr_core::PubKey;
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// One row of `rank_runs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub run: u32,
    pub seeds_hash: [u8; 32],
    pub algorithm: u16,
    /// The keys with a score above 1 / nodes.
    pub floor: u32,
    /// 32 zero bytes: the run was not published.
    pub service_key: PubKey,
}

/// The newest runs that a change of `[rank]` is compared with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastRuns {
    /// The newest run that converged, whose scores are the ranking.
    pub converged: Option<Run>,
    /// The newest run with a service key: the key that readers know.
    pub published: Option<Run>,
}

impl Store {
    pub async fn last_rank_runs(&self) -> Result<LastRuns, Error> {
        Ok(LastRuns {
            converged: self.newest_run("converged = 1").await?,
            published: self
                .newest_run("service_key != toFixedString('', 32)")
                .await?,
        })
    }

    /// The newest run that `which`, a condition of this file, takes.
    async fn newest_run(&self, which: &str) -> Result<Option<Run>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            run: u32,
            seeds_hash: [u8; 32],
            algorithm: u16,
            floor: u32,
            service_key: [u8; 32],
        }
        let row: Option<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT run, seeds_hash, algorithm, floor, service_key FROM rank_runs FINAL WHERE {which} \
                 ORDER BY run DESC LIMIT 1"
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the runs of the ranking"))?;
        Ok(row.map(|r| Run {
            run: r.run,
            seeds_hash: r.seeds_hash,
            algorithm: r.algorithm,
            floor: r.floor,
            service_key: PubKey(r.service_key),
        }))
    }
}
