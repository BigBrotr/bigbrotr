//! What stands beside the number of a count (docs/spec/api.md#counts): how many relays gave their history of its time, and
//! the cut of the line to cite it with. One small statement says what the record rests on now. The windows of the
//! history come from the memory of the core while that says the same, and else from a read of them.

use std::hash::{DefaultHasher, Hash, Hasher};

use bigbrotr_core::clock;
use bigbrotr_core::doc::{Behind, CountCoverage, Cut, MissingWord, Sought};
use bigbrotr_store::coverage::CoverageAt;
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

/// The `Ground` of now, and what can take from the coverage of a time: another configuration, another relay map, as the
/// reads apply it now, and a removal of months. All the rest only adds relays to its two numbers, which are those of its
/// instant. Rows of a part, a number, a hash and a text: each count waits for this statement, and with the tables as
/// scalar subqueries it takes twice the time.
const NOW: &str = "\
    SELECT 'import' AS part, toUInt64(id) AS n, toUInt64(0) AS hash, '' AS config \
    FROM bigbrotr.imports FINAL WHERE started < {NOW} \
    UNION ALL SELECT 'config', toUInt64(toUnixTimestamp64Milli(at)), sipHash64(config_hash), \
    substring(lower(hex(config_hash)), 1, 12) FROM bigbrotr.config_log WHERE at < {NOW} \
    UNION ALL SELECT 'canon', toUInt64(max(version)), sum(sipHash64(relay_url_id, \
    dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id))), '' FROM bigbrotr.relay_of_url \
    UNION ALL SELECT 'removed', count(), sum(sipHash64(toString(what), arg, toString(state), updated)), '' \
    FROM bigbrotr.prune_log FINAL";

/// What stands beside the number of a count.
pub struct Beside {
    /// `None` when its read did not fit the request, or nothing stands beside the number.
    pub(crate) ground: Option<Ground>,
    pub behind: Behind,
}

impl Beside {
    /// Of a number that is not given.
    pub(crate) const NOTHING: Beside = Beside {
        ground: None,
        behind: Behind(Err(None)),
    };
}

impl Query {
    /// What stands behind a number of the stored events of `f`, for a page that has the number from its rows or from
    /// `count_to`; `count` has it in its document. A read that does not fit `budget` is `over_budget`.
    pub async fn behind(&self, f: &Filter, budget: Budget) -> Result<Behind, ReadError> {
        Ok(self.beside(f, Rest::of(budget)).await?.behind)
    }

    /// What stands beside a number of the stored events of `f`, read in what is left of the time of a request.
    pub(crate) async fn beside(&self, f: &Filter, rest: Rest) -> Result<Beside, ReadError> {
        let failed = |e| {
            let fix = vec![USE_SQL.to_owned()];
            refused(e, Sought::Relay, Some(rest.budget), fix)
        };
        let ground = rest.extra(async |rest| self.ground(rest).await).await;
        let (ground, state) = match ground.map_err(failed)? {
            Ok(ground) => ground,
            Err(word) => {
                return Ok(Beside {
                    ground: None,
                    behind: Behind(Err(Some(word))),
                });
            }
        };
        let covered = rest.extra(async |rest| self.covered(f, state, rest).await);
        let coverage = covered.await.map_err(failed)?;
        Ok(Beside {
            ground: Some(ground),
            behind: Behind(coverage.unwrap_or_else(|word| Err(Some(word)))),
        })
    }

    /// What a count rests on now, and a hash of what can take from a coverage (`NOW`).
    pub(crate) async fn ground(&self, rest: Rest) -> Result<(Ground, u64), LookupError> {
        let now = format!("fromUnixTimestamp64Milli(toInt64({}))", clock::now_ms());
        let sql = NOW.replace("{NOW}", &now);
        let rows = self.read::<(String, u64, u64, String)>(&sql, "ground of a count", rest);
        let mut rows = rows.await?;
        rows.sort_unstable();
        let mut ground = Ground {
            config_hash: "none".to_owned(),
            ..Ground::default()
        };
        let mut state = DefaultHasher::new();
        for (part, n, hash, config) in rows {
            match part.as_str() {
                "import" => {
                    ground.imports.extend(u16::try_from(n));
                    continue;
                }
                // the newest one is the last
                "config" => ground.config_hash = config,
                "canon" => ground.canon = u32::try_from(n).unwrap_or(u32::MAX),
                _ => {}
            }
            (part, n, hash).hash(&mut state);
        }
        Ok((ground, state.finish()))
    }

    /// The cut that the line of a count names. `at_ms`: the time of the data.
    pub(crate) fn cut_of(&self, ground: Ground, at_ms: i64) -> Cut {
        let schema = migrations::list(Engine::ClickHouse).last();
        let day = i32::try_from(at_ms.div_euclid(86_400_000)).unwrap_or(0);
        Cut {
            as_of: date(day),
            source: self.source.clone(),
            canon: ground.canon,
            canon_old_months: Vec::new(),
            canon_removed: None,
            imports: ground.imports,
            config_hash: ground.config_hash,
            schema: schema.map_or(0, |m| m.version),
            software: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// How complete the history of `f` is, from the windows that its callers share (docs/spec/api.md#count-windows) or from a
    /// read of its own.
    async fn covered(
        &self,
        f: &Filter,
        state: u64,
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
        let of = |at: &CoverageAt| {
            at.covered(asked, &f.kinds, relay).map(|c| CountCoverage {
                as_of_ms: at.as_of_ms(),
                since: c.since,
                until: f.until.filter(|until| *until <= c.until),
                relays_covered: c.relays_covered,
                relays_collected: c.relays_collected,
                low_coverage: c.low_coverage,
            })
        };
        let found = self.windows(asked, relay, state, rest, of).await?.flatten();
        Ok(found.ok_or(Some(MissingWord::NotCollected)))
    }

    /// `of` what says how complete the history of the time `asked` is, on every relay or on the canonical relay `relay`:
    /// the windows that its callers share while the hash `state` of the ground stays, or a read of its own.
    pub(crate) async fn windows<T>(
        &self,
        asked: (u64, u64),
        relay: Option<u32>,
        state: u64,
        rest: Rest,
        of: impl Fn(&CoverageAt) -> T,
    ) -> Result<Option<T>, LookupError> {
        let now = clock::now();
        let read = |asked, relay, most| CoverageAt::read(self.door(rest), asked, relay, now, most);
        let shared = match &self.shared {
            Some(shared) => {
                let all = async |most| read((0, u64::MAX), None, most).await;
                shared.windows(state, all).await?
            }
            None => None,
        };
        // those of a minute ago say nothing of what came after them
        if let Some(at) = shared.as_ref().filter(|at| at.is_after(asked.0)) {
            return Ok(Some(of(at)));
        }
        let own = read(asked, relay, usize::MAX).await?;
        Ok(own.as_ref().map(of))
    }
}
