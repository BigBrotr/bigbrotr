//! The registry as the relay documents read it: PostgreSQL holds the identity, the state words and the status row
//! of collect (docs/spec/data.md#relays, docs/spec/cli.md#relay), ClickHouse only copies of them. One statement gives
//! every row, so the counts and the items of a list come from one state of the registry.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::doc::{Health, Network, RelayState};
use bigbrotr_core::pace::{HostPlan, OwnHosts, host_part};
use bigbrotr_core::relay_state::{self, NotAsked, Relay, Words, is_imported};
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::{self, RelayUrl};
use bigbrotr_core::{Class, RelayId};
use tokio_postgres::Row as PgRow;
use tokio_postgres::types::ToSql;

use super::relay::system_time;
use crate::census_reads::{Word, get};
use crate::pg::Again;
use crate::pg::rows::health;
use crate::pg::rows::relay_status::{NoLive, Socket};
use crate::{Error, Store, pg_error};

/// What `[collect]` says of the relays (docs/spec/api.md#res-relays, `collected`; docs/spec/census.md#scope): whether
/// the collect role runs, which relays `[collect] relays` holds, and which networks are on. The census follows the same
/// keys, so they also say which relays the census measures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collect {
    pub runs: bool,
    pub relays: Relays,
    /// `[collect] networks`: no role contacts a relay of another network.
    pub networks: Vec<url::Network>,
    /// `[resources] own_hosts`: the census gives their relays no longer interval for their number.
    pub own_hosts: OwnHosts,
}

impl Relays {
    /// The URLs of the list, as a statement binds them (`rows::health`); `None`: every relay.
    pub fn urls(&self) -> Option<Vec<&str>> {
        match self {
            Relays::Discovered => None,
            Relays::List(list) => Some(list.iter().map(RelayUrl::as_str).collect()),
        }
    }
}

impl Collect {
    /// The plan of the census for `host` with `active` active relays (docs/spec/census.md#host-part).
    pub(super) fn host_plan(&self, host: &str, active: u64) -> HostPlan {
        self.own_hosts.plan(host, active, host_part(self.runs))
    }
}

/// The value of `[collect] relays`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relays {
    /// `"discovered"`: every `active` relay of the registry.
    Discovered,
    /// The relays that the list names.
    List(Vec<RelayUrl>),
}

impl Collect {
    /// `[collect] relays` holds the relay and its network is on: the census measures it when it is `active` or `dormant`.
    pub(super) fn holds(&self, url: &str, network: &str) -> bool {
        self.is_on(network)
            && match &self.relays {
                Relays::Discovered => true,
                Relays::List(list) => list.iter().any(|u| u.as_str() == url),
            }
    }

    fn network_names(&self) -> Vec<&'static str> {
        self.networks.iter().map(|on| on.as_str()).collect()
    }

    /// `[collect] networks` holds the network of the name `network`.
    fn is_on(&self, network: &str) -> bool {
        self.network_names().contains(&network)
    }

    /// Collect reads the relay `url` of the network `network` now: the role runs, the relay is `active`, `[collect] relays`
    /// holds it and its network is on.
    pub fn collects(&self, url: &str, network: &str, is_active: bool) -> bool {
        self.runs && is_active && self.holds(url, network)
    }
}

/// One relay of the registry, with its status row of collect.
#[derive(Clone, Debug)]
pub(super) struct Registered {
    pub(super) id: u32,
    pub(super) url: String,
    pub(super) network: Network,
    pub(super) state: RelayState,
    /// The word that every surface shows (`rows::health`); `None`: no census measures the relay.
    pub(super) health: Option<Health>,
    /// Why no role asks the relay; of no use from `Log::LeftOut`.
    pub(super) not_asked: Option<NotAsked>,
    /// The word of the last judged round, whatever its age: what the census plans its next check from.
    pub(super) judged: Health,
    /// The reason of the newest row of `relay_state_log` that changed the state; `""` with none.
    pub(super) state_reason: String,
    /// The URL of the target, for a relay in state `alias`.
    pub(super) alias_of: Option<String>,
    /// The time of the last test, import or `relay alias` that made it one.
    pub(super) alias_at_ms: Option<i64>,
    /// The id and the name of the host.
    pub(super) host: (u32, String),
    pub(super) discovered_ms: i64,
    pub(super) discovered_source: String,
    /// The status row of collect: none before collect wrote one.
    pub(super) socket: Option<Socket>,
    pub(super) no_live: Option<NoLive>,
    /// The copies so far of each open session, by its id, as collect counted them at its last tick.
    pub(super) open_found: BTreeMap<u64, u64>,
    pub(super) class: Option<Class>,
    /// The count at which the relay cut an answer to a page of collect.
    pub(super) page: Option<u32>,
    pub(super) leaves_out_ms: Option<i64>,
    pub(super) status_at_ms: Option<i64>,
    pub(super) refused_until_ms: Option<i64>,
    pub(super) refused_since_ms: Option<i64>,
    pub(super) attempts: i32,
    pub(super) next_attempt_ms: Option<i64>,
    pub(super) last_error: Option<String>,
    /// The first failed round of an `active` or `dormant` relay with no answered round and no unblock after it
    /// (`SILENT_SINCE`).
    pub(super) silent_since_ms: Option<i64>,
    pub(super) seen_on_no_other: Option<f32>,
    /// Collect saw the relay refuse an anonymous read (`relay_status.auth_required`).
    pub(super) auth_required: bool,
}

impl Registered {
    /// Collect reads the relay now, by `Collect::collects`.
    pub(super) fn is_collected(&self, collect: &Collect) -> bool {
        let is_active = self.state == RelayState::Active;
        collect.collects(&self.url, self.network.as_str(), is_active)
    }

    /// The row as an installation with `collect` shows it.
    fn shown(self, collect: &Collect) -> Registered {
        let is_on = collect.is_on(self.network.as_str());
        let was_asked = self.silent_since_ms.is_some() || self.refused_since_ms.is_some();
        Registered {
            not_asked: NotAsked::of(
                self.state,
                is_on,
                is_imported(&self.state_reason) && !was_asked,
            ),
            ..self
        }
    }

    /// The words of the run of refusals that the census wrote (`refused_since`), with the facts of its refused
    /// answers: `relay_state::words`, the one rule.
    pub(super) fn words(
        &self,
        refused_no_only: bool,
        cf_mitigated: bool,
        now_ms: i64,
    ) -> Option<Words> {
        let run = Relay {
            refused_since_ms: self.refused_since_ms,
            refused_no_only,
            cf_mitigated,
            ..Relay::validated(now_ms)
        };
        relay_state::words(&run, now_ms)
    }
}

/// The reason of the state of the relay row `r`: of the newest row of its log that changed the state.
pub(crate) const STATE_REASON: &str = "SELECT g.reason FROM relay_state_log g \
     WHERE g.relay = r.id AND g.from_state IS DISTINCT FROM g.to_state ORDER BY g.at DESC LIMIT 1";

/// The first failed round of the relay `r` with no answered or `limited` one after it, and no `relay unblock`
/// (`relay_state::UNBLOCKED`): a relay that a user takes back starts anew.
const SILENT_SINCE: &str = "SELECT min(g.at) AS at FROM relay_state_log g \
     WHERE g.relay = r.id AND g.round_outcome = 'failed' \
       AND g.at > coalesce((SELECT max(x.at) FROM relay_state_log x WHERE x.relay = r.id \
                              AND (x.round_outcome IN ('answered', 'limited') OR x.reason = 'relay-unblock')), \
                           '-infinity')";

/// The columns of a relay that are read from its log, a look for each relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Log {
    Read,
    /// `state_reason` is empty and `silent_since_ms` is `None`.
    LeftOut,
}

/// `SELECT` of the columns that `registered` reads, from every relay `r` with a host; `$1` to `$3` are those of
/// `health::word`.
fn select(log: Log) -> String {
    let (reason, silent, of_log) = match log {
        Log::Read => (
            "coalesce(l.reason, '')",
            "d.at",
            format!(
                "LEFT JOIN LATERAL ({STATE_REASON}) l ON true \
                 LEFT JOIN LATERAL ({SILENT_SINCE}) d ON r.state IN ('active', 'dormant')"
            ),
        ),
        Log::LeftOut => ("''", "NULL::timestamptz", String::new()),
    };
    format!(
        "SELECT r.id, r.url, r.network, r.state, {}, {reason}, a.url, h.id, h.name, \
           r.discovered_at, r.discovered_source, s.socket, s.class, s.at, s.refused_until, s.refused_since, \
           s.seen_on_no_other, s.auth_required, r.health, coalesce(s.attempts, 0), s.next_attempt, s.last_error, {silent}, s.no_live, s.page, r.alias_at, \
           coalesce(s.open_found, '{{}}')::text, s.leaves_out_at \
         FROM relay r \
         JOIN host h ON h.id = r.host \
         LEFT JOIN relay a ON a.id = r.alias_of AND r.state = 'alias' {} {of_log}",
        health::word(),
        health::BESIDE,
    )
}

/// Every relay of the registry at `now_ms`, with the words of a census that measures the relays of `collect`, the pseudo
/// relays of the imports left out (they have no host), in id order.
pub(super) async fn all(
    store: &Store,
    collect: &Collect,
    now_ms: i64,
    log: Log,
) -> Result<Vec<Registered>, Error> {
    let at = "read the registry";
    let rows = store
        .postgres_run(Again::Always, |c| async move {
            let words: [&(dyn ToSql + Sync); 3] = [
                &system_time(now_ms),
                &collect.relays.urls(),
                &collect.network_names(),
            ];
            c.query(&format!("{} ORDER BY r.id", select(log)), &words)
                .await
                .map_err(pg_error(at))
        })
        .await?;
    rows.iter()
        .map(|r| Ok(registered(r, at)?.shown(collect)))
        .collect()
}

/// The relay of `url` at `now_ms`, as `all` reads it; `None` when the registry has no such relay.
pub(super) async fn one(
    store: &Store,
    url: &str,
    collect: &Collect,
    now_ms: i64,
) -> Result<Option<Registered>, Error> {
    let at = "read a relay of the registry";
    let row = store
        .postgres_run(Again::Always, |c| async move {
            let words: [&(dyn ToSql + Sync); 4] = [
                &system_time(now_ms),
                &collect.relays.urls(),
                &collect.network_names(),
                &url,
            ];
            c.query_opt(&format!("{} WHERE r.url = $4", select(Log::Read)), &words)
                .await
                .map_err(pg_error(at))
        })
        .await?;
    row.map(|r| Ok(registered(&r, at)?.shown(collect)))
        .transpose()
}

/// The keys of the rows of a relay.
pub(super) struct Found {
    pub(super) id: u32,
    pub(super) url: String,
    pub(super) host: u32,
    pub(super) state: RelayState,
    pub(super) network: Network,
}

/// The keys of the relay of `url`; `None` when the registry has no such relay.
pub(super) async fn found(store: &Store, url: &str) -> Result<Option<Found>, Error> {
    let at = "find a relay of the registry";
    let row = store
        .postgres_run(Again::Always, |c| async move {
            let sql = "SELECT id, url, host, state, network FROM relay WHERE url = $1 AND host IS NOT NULL";
            c.query_opt(sql, &[&url]).await.map_err(pg_error(at))
        })
        .await?;
    row.map(|r| {
        Ok(Found {
            id: get::<i32>(&r, 0, at)?.cast_unsigned(),
            url: get(&r, 1, at)?,
            host: get::<i32>(&r, 2, at)?.cast_unsigned(),
            state: get::<Word<RelayState>>(&r, 3, at)?.0,
            network: get::<Word<Network>>(&r, 4, at)?.0,
        })
    })
    .transpose()
}

/// The rows of the candidate queue.
pub(super) async fn candidates(store: &Store) -> Result<u64, Error> {
    let at = "count the candidates";
    let n: i64 = store
        .postgres_run(Again::Always, |c| async move {
            c.query_one("SELECT count(*) FROM candidate", &[])
                .await
                .map_err(pg_error(at))
        })
        .await
        .and_then(|r| get(&r, 0, at))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// The `active` relays of `ids` that gave no answer since a failed round, each with its health: the relays that
/// `ListedRelayDown` names (docs/spec/flow.md#alerts).
pub async fn silent(store: &Store, ids: &[RelayId]) -> Result<Vec<(RelayId, Health)>, Error> {
    let at = "read the relays that do not answer";
    let ids: Vec<i32> = ids.iter().filter_map(|r| i32::try_from(r.0).ok()).collect();
    let rows = store
        .postgres_run(Again::Always, |c| {
            let ids = ids.clone();
            async move {
                let sql = format!(
                    "SELECT r.id, r.health FROM relay r JOIN LATERAL ({SILENT_SINCE}) d ON d.at IS NOT NULL \
                     WHERE r.id = ANY($1) AND r.state = 'active' ORDER BY r.id"
                );
                c.query(&sql, &[&ids]).await.map_err(pg_error(at))
            }
        })
        .await?;
    rows.iter()
        .map(|r| {
            let id: i32 = get(r, 0, at)?;
            let id = RelayId(u32::try_from(id).unwrap_or_default());
            Ok((id, get::<Word<Health>>(r, 1, at)?.0))
        })
        .collect()
}

fn registered(r: &PgRow, at: &str) -> Result<Registered, Error> {
    let id: i32 = get(r, 0, at)?;
    let host: i32 = get(r, 7, at)?;
    let ms = |i| get::<Option<SystemTime>>(r, i, at).map(|t| t.map(unix_ms));
    Ok(Registered {
        id: u32::try_from(id).unwrap_or_default(),
        url: get(r, 1, at)?,
        network: get::<Word<Network>>(r, 2, at)?.0,
        state: get::<Word<RelayState>>(r, 3, at)?.0,
        health: get::<Option<Word<Health>>>(r, 4, at)?.map(|w| w.0),
        not_asked: None,
        state_reason: get(r, 5, at)?,
        alias_of: get(r, 6, at)?,
        alias_at_ms: ms(25)?,
        host: (u32::try_from(host).unwrap_or_default(), get(r, 8, at)?),
        discovered_ms: unix_ms(get(r, 9, at)?),
        discovered_source: get(r, 10, at)?,
        socket: get(r, 11, at)?,
        class: get::<Option<Word<Class>>>(r, 12, at)?.map(|w| w.0),
        status_at_ms: ms(13)?,
        refused_until_ms: ms(14)?,
        refused_since_ms: ms(15)?,
        seen_on_no_other: get(r, 16, at)?,
        auth_required: get::<Option<bool>>(r, 17, at)? == Some(true),
        judged: get::<Word<Health>>(r, 18, at)?.0,
        attempts: get(r, 19, at)?,
        next_attempt_ms: ms(20)?,
        last_error: get(r, 21, at)?,
        silent_since_ms: ms(22)?,
        no_live: get(r, 23, at)?,
        open_found: serde_json::from_str(&get::<String>(r, 26, at)?).unwrap_or_default(),
        page: get::<Option<i32>>(r, 24, at)?.map(i32::unsigned_abs),
        leaves_out_ms: ms(27)?,
    })
}

/// The `active` relays: those that collect asks where the file has no list.
pub(super) async fn active(store: &Store) -> Result<usize, Error> {
    let at = "count the active relays";
    let sql = "SELECT count(*) FROM relay WHERE state = 'active'";
    let n: i64 = store
        .postgres_run(Again::Always, |c| async move {
            c.query_one(sql, &[]).await.map_err(pg_error(at))
        })
        .await
        .and_then(|r| get(&r, 0, at))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// The `active` relays of the host `host`: the relays whose census connections its budget holds.
pub(super) async fn active_on(store: &Store, host: u32) -> Result<u64, Error> {
    let at = "count the active relays of a host";
    let host = i32::try_from(host).unwrap_or(i32::MAX);
    let n: i64 = store
        .postgres_run(Again::Always, |c| async move {
            c.query_one(
                "SELECT count(*) FROM relay WHERE host = $1 AND state = 'active'",
                &[&host],
            )
            .await
            .map_err(pg_error(at))
        })
        .await
        .and_then(|r| get(&r, 0, at))?;
    Ok(u64::try_from(n).unwrap_or(0))
}
