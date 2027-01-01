//! `bigbrotr.meta/1` (docs/spec/api.md#res-meta): what this installation is and has, from its file, the status rows of
//! PostgreSQL and the record. The parts of the record are null while ClickHouse does not answer, so the page about the
//! installation stays.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    AccessMode, BudgetLimits, CallerLimits, CensusSurface, CollectPeriod, CollectionOf,
    CollectionRole, CollectionScope, EngineSchemas, IdentityWords, ImportRun, Link, MetaDoc,
    MetaFormat, Network, Nip85Surface, PageLimits, Provenance, QuotaLimits, QuotaUnit, RankStatus,
    RankSurface, RecordSpan, SearchAnalyzer, SearchSurface, Software, Sought, StatisticsState,
    Surfaces,
};
use bigbrotr_core::time::created_month;
use bigbrotr_store::Engine;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::lookup::{self, LookupError, Relays};
use bigbrotr_store::migrations;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use serde::Deserialize;

use crate::doors::DAILY;
use crate::error::date;
use crate::filter::{DEFAULT_LIMIT, MAX_LIMIT, MAX_VALUES};
use crate::status::RANK;
use crate::{Budget, Query, ReadError, Rest};

/// The largest body of a request (docs/spec/security.md#input-limits).
pub const MAX_BODY: usize = 64 * 1024;

/// What the build and the file say of an installation, beside what its `Query` holds.
#[derive(Clone, Debug)]
pub struct About {
    pub software: Software,
    pub access_mode: AccessMode,
    /// `[identity] contact`.
    pub contact: Option<String>,
    /// The surfaces that serve opens.
    pub api: bool,
    pub web: bool,
    pub relay: bool,
    /// The census has a file to place relays with.
    pub geo: bool,
    /// The census signs its measures.
    pub nip66: bool,
    /// maintain signs the assertions of the ranking.
    pub nip85: bool,
    /// The relay interface serves them.
    pub nip85_served: bool,
    /// The census sends them to `[rank.publish] relays`.
    pub nip85_relays: bool,
}

/// The limits of one request with `budget`; `per_minute` and `requests_at_once` are those of its caller.
pub fn limits(
    budget: Budget,
    per_minute: Option<u64>,
    requests_at_once: Option<u32>,
) -> CallerLimits {
    CallerLimits {
        page: PageLimits {
            default: DEFAULT_LIMIT,
            max: MAX_LIMIT,
        },
        ids: u32::try_from(MAX_VALUES).unwrap_or(u32::MAX),
        body_bytes: u64::try_from(MAX_BODY).unwrap_or(u64::MAX),
        budget: BudgetLimits {
            max_rows_to_read: budget.max_rows_to_read,
            max_time_ms: u64::try_from(budget.max_time.as_millis()).unwrap_or(u64::MAX),
        },
        quota: QuotaLimits {
            unit: QuotaUnit::Rows,
            per_minute,
            requests_at_once,
        },
    }
}

/// What the document says of the record.
struct Recorded {
    collect: Vec<CollectPeriod>,
    record: RecordSpan,
    imports: Vec<ImportRun>,
}

/// A row of `config_log`: a start of collect, or a move of the bottom of history.
#[derive(clickhouse::Row, Deserialize)]
struct Start {
    ms: i64,
    hash: String,
    is_off: bool,
    levels: String,
    since: u64,
    networks: Vec<String>,
}

impl Query {
    /// The document for a caller with `limits`.
    pub async fn meta(
        &self,
        about: &About,
        limits: CallerLimits,
        budget: Budget,
    ) -> Result<MetaDoc, ReadError> {
        let collection = self.collection().await?;
        let index = self.text_index().await?;
        let search = index.as_ref().map_or(SearchSurface::Disabled, |i| i.state);
        let index = index.filter(|_| search != SearchSurface::Disabled);
        let rank: Option<RankStatus> = self.of_maintain(RANK).await?;
        let rest = Rest::of(budget);
        let recorded = match rest.within(self.recorded(rest)).await {
            Ok(recorded) => Some(recorded),
            Err(e) if is_away(&e) => None,
            Err(e) => return Err(crate::from_lookup(e, Sought::Event)),
        };
        let census = if collection.roles.contains(&CollectionRole::Census) {
            CensusSurface::Full
        } else {
            CensusSurface::Off
        };
        let vantage = if census == CensusSurface::Full && recorded.is_some() {
            let place = rest.within(lookup::place(self.door(rest))).await;
            place.map_err(|e| crate::from_lookup(e, Sought::Event))?
        } else {
            None
        };
        let version = |engine| migrations::list(engine).last().map(|m| m.version);
        let complete_to = recorded.as_ref().map(|r| StatisticsState {
            complete_to: r.record.complete_to.clone(),
        });
        let (collect, record, imports) = recorded.map_or((None, None, None), |r| {
            (Some(r.collect), Some(r.record), Some(r.imports))
        });
        Ok(MetaDoc {
            format: MetaFormat::V1,
            software: about.software.clone(),
            schema: EngineSchemas {
                clickhouse: version(Engine::ClickHouse),
                postgres: version(Engine::Postgres),
            },
            access_mode: about.access_mode,
            source: self.source.clone(),
            collect,
            record,
            imports,
            identity: IdentityWords {
                name: self.source.name.clone(),
                contact: about.contact.clone(),
            },
            vantage,
            surfaces: Surfaces {
                api: about.api,
                web: about.web,
                census,
                geo: about.geo,
                relay: about.relay,
                search,
                nip66: about.nip66,
                nip85: match (about.nip85, about.nip85_served, about.nip85_relays) {
                    (false, _, _) | (true, false, false) => Nip85Surface::Off,
                    (true, true, false) => Nip85Surface::Served,
                    (true, false, true) => Nip85Surface::Pushed,
                    (true, true, true) => Nip85Surface::ServedAndPushed,
                },
                rank: if self.ranks {
                    rank.map_or(RankSurface::Unknown, |r| r.state)
                } else {
                    RankSurface::NoSeeds
                },
            },
            collection,
            statistics: complete_to,
            limits,
            search_analyzer: index.as_ref().map(|_| SearchAnalyzer {
                name: "bigbrotr".to_owned(),
                version: 1,
            }),
            search_progress: index
                .as_ref()
                .filter(|i| i.state == SearchSurface::Building)
                .map(|i| i.progress),
            search_from: index.as_ref().and_then(|i| i.from),
            search_kinds: index.map(|i| i.kinds),
            as_of_ms: Wall.now_ms(),
            links: Link::to("/v1/meta").into(),
        })
    }

    /// Whether the census asks relays here: it was started, nobody stopped it, and the list of the relays is not empty.
    pub(crate) async fn runs_census(&self) -> Result<bool, bigbrotr_store::Error> {
        if matches!(&self.collect.relays, Relays::List(list) if list.is_empty()) {
            return Ok(false);
        }
        let rows = self.coordination.lock().await.role_statuses().await?;
        let runs = |r: &RoleStatus| r.role == Role::Census && r.state != State::Stopped;
        Ok(rows.iter().any(runs))
    }

    /// Which roles ask relays here, and which relays: none where the list is empty. It reads PostgreSQL alone.
    pub async fn collection(&self) -> Result<CollectionScope, ReadError> {
        let roles = [
            (self.collect.runs, CollectionRole::Collect),
            (self.runs_census().await?, CollectionRole::Census),
        ];
        let (scope, relays) = match &self.collect.relays {
            Relays::Discovered => (CollectionOf::Registry, None),
            Relays::List(list) => (CollectionOf::List, u64::try_from(list.len()).ok()),
        };
        Ok(CollectionScope {
            roles: roles
                .into_iter()
                .filter_map(|(runs, role)| runs.then_some(role))
                .collect(),
            scope,
            relays,
        })
    }

    async fn recorded(&self, rest: Rest) -> Result<Recorded, LookupError> {
        let starts = "SELECT toUnixTimestamp64Milli(at) AS ms, substring(lower(hex(config_hash)), 1, 12) AS hash, \
                      toBool(provenance = 'off') AS is_off, levels, since, networks \
                      FROM bigbrotr.config_log ORDER BY at";
        let starts = self
            .read(starts, "periods of the configuration", rest)
            .await?;
        // the number of an epoch is the millisecond of its seal, and its insert day that of the seal
        let span = "SELECT ifNull((SELECT toUInt16(intDiv(epoch, 86400000)) FROM bigbrotr.by_arrival ORDER BY epoch LIMIT 1), 0) \
                      AS first, \
                    toUInt64(min(read_back_to)) AS oldest, toUInt64(max(created_to)) AS newest \
                    FROM bigbrotr.readings FINAL WHERE looks_at = 'past' AND read_back_to < created_to";
        let span: Vec<(u16, u64, u64)> = self.read(span, "span of the record", rest).await?;
        let (first, oldest, newest) = span.first().copied().unwrap_or_default();
        // a table that waits for its first rebuild, as after an upgrade that brings it, says nothing of the others
        let days = self.last_days(&DAILY, rest).await?;
        let complete_to = days.into_iter().map(|(_, day)| day).min();
        let imports = "SELECT id, source, toUInt16(toDate(ended, 'UTC')) FROM bigbrotr.imports FINAL ORDER BY id";
        let imports: Vec<(u16, String, u16)> = self.read(imports, "import runs", rest).await?;
        Ok(Recorded {
            collect: periods(starts),
            record: RecordSpan {
                first_insert_day: (first > 0).then(|| date(first.into())),
                complete_to: complete_to.map(|day| date(day.into())),
                covered_months: (newest > 0)
                    .then(|| [created_month(oldest), created_month(newest - 1)]),
            },
            imports: imports
                .into_iter()
                .map(|(import_id, name, day)| ImportRun {
                    import_id,
                    name,
                    day: date(day.into()),
                })
                .collect(),
        })
    }
}

/// The periods of `starts`, in their order: a start that changes nothing begins none.
fn periods(starts: Vec<Start>) -> Vec<CollectPeriod> {
    let mut periods: Vec<CollectPeriod> = Vec::new();
    for start in starts {
        let next = CollectPeriod {
            from_ms: start.ms,
            to_ms: None,
            config_hash: start.hash,
            provenance: if start.is_off {
                Provenance::Off
            } else {
                Provenance::All
            },
            since: asked_from(start.since),
            networks: start.networks.iter().filter_map(|n| network(n)).collect(),
            levels: serde_json::from_str::<BTreeMap<_, _>>(&start.levels).unwrap_or_default(),
        };
        if let Some(last) = periods.last_mut() {
            let same = CollectPeriod {
                from_ms: last.from_ms,
                ..next.clone()
            };
            if same == *last {
                continue;
            }
            last.to_ms = Some(next.from_ms);
        }
        periods.push(next);
    }
    periods
}

/// The word of `config_log.since`.
fn asked_from(since: u64) -> String {
    match since {
        0 => "all".to_owned(),
        u64::MAX => "none".to_owned(),
        s => date(i32::try_from(s / 86_400).unwrap_or(i32::MAX)),
    }
}

fn network(name: &str) -> Option<Network> {
    serde_json::from_value(name.into()).ok()
}

/// ClickHouse did not answer, as opposed to an answer that is an error.
fn is_away(e: &LookupError) -> bool {
    use clickhouse::error::Error::{Network, TimedOut};
    matches!(
        e,
        LookupError::Store(bigbrotr_store::Error::ClickHouse {
            source: Network(_) | TimedOut,
            ..
        })
    )
}
