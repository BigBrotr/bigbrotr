//! How much of the past the relays gave, from the readings: the times of one relay, and the share of the relays by month. A
//! time counts as read when a reading got through it that asked for each kind that collect wants now (`CoverageAt`).

use bigbrotr_core::clock;
use bigbrotr_core::doc::share;
use bigbrotr_core::policy::KindRuns;
use bigbrotr_core::time::Date;
use bigbrotr_store::config_log;
use bigbrotr_store::coverage::CoverageAt;
use bigbrotr_store::lookup::LookupError;
use clickhouse::Row;
use serde::Deserialize;

use crate::Query;
use crate::doors::Rest;
use crate::windows::{Range, covered};

const DAY_S: u64 = 86_400;
/// The first month of a list, 2020-01-01: no event was signed before that year, but an author can write any date.
const OLDEST: u64 = 1_577_836_800;

/// A number that changes with all that can take from the history: another configuration, another relay map, as the reads
/// apply it now, and what the record lost.
const GROUND: &str = "\
    SELECT sum(of) FROM (\
      SELECT sipHash64('config', at, config_hash) AS of FROM bigbrotr.config_log \
      UNION ALL SELECT sipHash64('relay', version, relay_url_id, \
        dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id)) \
      FROM bigbrotr.relay_of_url \
      UNION ALL SELECT sipHash64('lost', created_from, created_to, kinds, ended_from, ended_to) \
      FROM bigbrotr.lost)";

/// What the readings of one relay that asked for the same kinds got through.
#[derive(Debug, Row, Deserialize)]
struct Stretches {
    kinds: KindRuns,
    starts: Vec<u64>,
    ends: Vec<u64>,
    /// The seconds in them of which the readings say nothing.
    incomplete: Vec<u64>,
}

impl Query {
    /// The time of `created_at` that the readings of `relay` got through, at all its addresses.
    pub(crate) async fn read_ranges(
        &self,
        relay: u32,
        rest: Rest,
    ) -> Result<Vec<Range>, LookupError> {
        let last = "SELECT levels FROM bigbrotr.config_log ORDER BY at DESC LIMIT 1";
        let levels: Vec<String> = self.read(last, "kinds that are read", rest).await?;
        let policy = levels.first().and_then(|levels| config_log::policy(levels));
        let Some(policy) = policy else {
            return Ok(Vec::new());
        };
        let sql = include_str!("../sql/read_ranges.sql").replace("{RELAY}", &relay.to_string());
        let found: Vec<Stretches> = self.read(&sql, "times read of a relay", rest).await?;
        let wanted = KindRuns::wanted(&policy);
        let found = found.into_iter().filter(|of| of.kinds.covers(&wanted));
        Ok(covered(found.map(|of| {
            let ranges = of.starts.into_iter().zip(of.ends);
            (ranges.collect(), of.incomplete)
        })))
    }

    /// The share of the relays that were read for each of the last `most` months that history asks for, the oldest first;
    /// `None` for a month in which no relay was read.
    pub(crate) async fn read_by_month(
        &self,
        most: usize,
        rest: Rest,
    ) -> Result<Vec<(Date, Option<f64>)>, LookupError> {
        let month = |second: u64| {
            let day = i64::try_from(second / DAY_S).ok()?;
            Some(Date::from_days(day).month_start())
        };
        let start = |month: Date| u64::try_from(month.days()).ok()?.checked_mul(DAY_S);
        let of = |at: &CoverageAt| {
            let all = at.covered((OLDEST, u64::MAX), &[], None)?;
            let (first, last) = (month(all.since)?, month(all.until)?);
            let months = std::iter::successors(Some(last), |month| Some(month.months_ago(1)));
            let months = months.take_while(|month| *month >= first).take(most);
            let mut months: Vec<(Date, Option<f64>)> = months
                .map(|month| {
                    let time = (start(month)?, start(month.next_month())? - 1);
                    let of = at.covered(time, &[], None)?;
                    Some((month, share(of.relays_covered, of.relays_collected)))
                })
                .collect::<Option<_>>()?;
            months.reverse();
            Some(months)
        };
        Ok(self.windows(rest, of).await?.flatten().unwrap_or_default())
    }

    /// `of` what says how complete the history is: the windows that the callers of this core share while the record rests
    /// on the same, or a read of its own.
    async fn windows<T>(
        &self,
        rest: Rest,
        of: impl Fn(&CoverageAt) -> T,
    ) -> Result<Option<T>, LookupError> {
        let now = clock::now();
        let read = |most| CoverageAt::read(self.door(rest), (0, u64::MAX), None, now, most);
        if let Some(shared) = &self.shared {
            let rows = self.read::<u64>(GROUND, "ground of the history", rest);
            let ground = rows.await?.first().copied().unwrap_or(0);
            if let Some(at) = shared.windows(ground, read).await? {
                return Ok(Some(of(&at)));
            }
        }
        Ok(read(usize::MAX).await?.as_ref().map(of))
    }
}
