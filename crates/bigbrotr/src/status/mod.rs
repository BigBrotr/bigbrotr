//! `bigbrotr status` and its parts (docs/spec/cli.md#status, docs/spec/flow.md#status): what the roles do now, read
//! from the status rows in PostgreSQL alone, so it works with ClickHouse down and shows the last state after collect
//! stops; only the part of the census reads ClickHouse. `read` takes the rows, `build` is pure over them, and the
//! `View` gives the document of the first screen and of each part (`parts`), which `render::status` prints.

pub(crate) mod parts;
pub(crate) mod stages;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::canary::Pools;
use bigbrotr_core::doc::{
    CollectRelays, CollectStatus, Delivery, Governor as GovernorDoc, HistoryLeft, Lag,
    MaintainStatus, Memory, MemoryUse, ProblemType, RoleState, Roles, SchemaVersions, Seen,
    SetupGap, SetupId, SetupState, Sought, StatusDoc, StatusFormat, Traffic, Verdict, VerdictState,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::disk::{self, Guards, Volume};
use bigbrotr_store::governor::WANTED_MAX;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::alert_state::Alert;
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::Governor;
use bigbrotr_store::pg::rows::relay_status::RelayStatus;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::transfer::MonthCount;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{Class, Failure, Global, Out, StatusArgs, StatusPart, Style};
use crate::config::{Config, Derived};
use crate::date::{Date, unix_ms};
use crate::render::form::{float, whole};
use crate::render::status as text;
use parts::{MonthsRow, PartitionBytes, PartitionName};
use stages::{Collect, Inputs};

/// A collect whose tick is older than 3 ticks is `stale` (docs/spec/flow.md#status).
pub(crate) const STALE_MS: i64 = 30_000;
/// The epochs whose chain times give `lag.chain_s`.
const CHAIN_EPOCHS: u32 = 30;

/// The rows that `status` reads, from one snapshot.
pub(crate) struct Rows {
    pub(crate) governor: Option<Governor>,
    /// The newest batch rows of collect, the highest epoch first.
    pub(crate) epochs: Vec<Batch>,
    pub(crate) marked_days: usize,
    /// The highest version of the PostgreSQL ledger; `None` with no row, or when the user may not read the ledger.
    pub(crate) postgres_schema: Option<i32>,
    /// The `role_status` row of each role but collect that ever ran.
    pub(crate) roles: Vec<RoleStatus>,
    /// The `alert_state` rows of the last tick of maintain.
    pub(crate) alerts: Vec<Alert>,
    /// What collect has written since its first epoch.
    pub(crate) seen: Option<seen::Seen>,
}

/// SQLSTATE `insufficient_privilege`.
const NO_GRANT: &str = "42501";

/// Reads the rows from one committed state, so a document never mixes two ticks of collect. The ledger is read
/// apart: only `migrate` changes it, never a tick.
pub(crate) async fn read(c: &mut Coordination) -> Result<Rows, Error> {
    let s = c.snapshot(CHAIN_EPOCHS).await?;
    let postgres_schema = match c.postgres_schema().await {
        Ok(v) => v,
        // A user without the grant on the ledger reads the rows of the roles: the version is not read, never 0.
        Err(Error::Postgres { source, .. })
            if source
                .as_db_error()
                .is_some_and(|d| d.code().code() == NO_GRANT) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    Ok(Rows {
        governor: s.governor,
        epochs: s.epochs,
        marked_days: s.marked_days.len(),
        postgres_schema,
        roles: s.roles,
        alerts: c.alerts().await?,
        seen: s.seen,
    })
}

/// One day.
const DAY_MS: i64 = 86_400_000;

/// `seen` of the first screen at `now_ms`: the days are those of the reader.
fn seen_doc(s: &seen::Seen, now_ms: i64) -> Seen {
    let today = now_ms.div_euclid(DAY_MS);
    Seen {
        events: unsigned(s.events),
        sightings: unsigned(s.sightings),
        relays: u32::try_from(s.relays).unwrap_or(0),
        since_ms: unix_ms(s.since),
        events_today: unsigned(s.events_of(today)),
        events_yesterday: unsigned(s.events_of(today - 1)),
    }
}

/// The key of the setup gaps in `fields` of the `role_status` row of maintain, the role that reads the backup target
/// and the two alert targets.
pub(crate) const SETUP: &str = "setup";
/// The key of the heavy migration whose rewrite has not ended, in the same `fields`.
pub(crate) const MIGRATION: &str = "migration";
/// The `alert_state` row of the last heartbeat request.
pub(crate) const HEARTBEAT: &str = "heartbeat";

/// The parts of the installation that are not set up, from those that are (docs/spec/deploy.md#setup-gaps): the one
/// list of `config check`, of the status row of maintain and of `status`. A gap never sets the verdict.
pub(crate) fn setup_gaps(backup: bool, notify: bool, heartbeat: bool) -> Vec<SetupGap> {
    let secret = |file: &str| {
        vec![
            format!("write the URL into the secret file secrets/{file}"),
            "bigbrotr config env".to_owned(),
            "docker compose up -d".to_owned(),
        ]
    };
    let gap = |id, state, fix| SetupGap { id, state, fix };
    [
        (!backup).then(|| {
            let fix = [
                "set BIGBROTR_BACKUP_URL in .env",
                "bigbrotr config env",
                "docker compose up -d",
            ];
            gap(
                SetupId::Backup,
                SetupState::None,
                fix.map(str::to_owned).to_vec(),
            )
        }),
        (!notify).then(|| gap(SetupId::Notify, SetupState::Off, secret("notify_url"))),
        (!heartbeat).then(|| gap(SetupId::Heartbeat, SetupState::Off, secret("heartbeat_url"))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The key `key` of the `fields` of a role; `None` when the role wrote none, or another shape (an older build).
pub(crate) fn field<T: serde::de::DeserializeOwned>(row: &RoleStatus, key: &str) -> Option<T> {
    serde_json::from_value(row.fields.get(key)?.clone()).ok()
}

/// The state of a role that writes a `role_status` row, and the age of its heartbeat in seconds: `stale` after 3 ticks,
/// but not after a clean stop.
fn role_state(row: &RoleStatus, now_ms: i64) -> (RoleState, u64) {
    let age_ms = now_ms.saturating_sub(unix_ms(row.at)).max(0);
    let state = match row.state {
        State::Stopped => RoleState::Stopped,
        State::Running | State::Idle if age_ms > STALE_MS => RoleState::Stale,
        State::Running => RoleState::Running,
        State::Idle => RoleState::Idle,
    };
    (state, unsigned(age_ms / 1000))
}

fn maintain(row: &RoleStatus, now_ms: i64) -> MaintainStatus {
    let (state, heartbeat_age_s) = role_state(row, now_ms);
    MaintainStatus {
        state,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        next: field(row, "next").unwrap_or_default(),
        keep: None,
        text_index: None,
        rank: None,
        migration: field(row, MIGRATION),
    }
}

/// The setup gaps that maintain wrote into its row; `None` when it never ran, or wrote no list that parses.
fn setup(roles: &[RoleStatus]) -> Option<Vec<SetupGap>> {
    field(roles.iter().find(|r| r.role == Role::Maintain)?, SETUP)
}

/// The last delivery to an alert target that is `on`, from the rows of its requests: the newest request when it was
/// answered; else the oldest change that no request delivered since the last one that was answered, so the time says
/// since when the target fails. A target that is off shows no delivery.
fn delivery<'a>(on: bool, rows: impl Iterator<Item = &'a Alert>) -> Delivery {
    let sent: Vec<(i64, &Alert)> = rows
        .filter(|_| on)
        .filter_map(|r| Some((unix_ms(r.notified_at?), r)))
        .collect();
    let answered = sent
        .iter()
        .filter(|(_, r)| r.notify_error.is_none())
        .map(|(t, _)| *t)
        .max();
    let failed = sent
        .iter()
        .filter(|(t, r)| r.notify_error.is_some() && answered.is_none_or(|ok| *t > ok))
        .map(|(t, r)| (r.resolved_at.or(r.since).map_or(*t, unix_ms).min(*t), *r))
        .min_by_key(|(t, _)| *t);
    Delivery {
        on,
        last_sent_ms: failed.map(|(t, _)| t).or(answered),
        last_error: failed.and_then(|(_, r)| r.notify_error.clone()),
    }
}

/// The rows as judged once: the document of the first screen, and the values that the parts and the alert rules read
/// beside it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) doc: StatusDoc,
    /// The part of collect as read; `None` when the row has none.
    pub(crate) collect: Option<Collect>,
    pub(crate) governor: GovernorRow,
    /// The newest epoch of collect: its number is the millisecond of its seal (docs/spec/flow.md#epoch-number).
    pub(crate) epoch: Option<i64>,
    pub(crate) marked_days: u64,
    pub(crate) limits: Limits,
    /// The transfer of the month as of the reading; `None` when the row holds no count.
    pub(crate) transfer: Option<MonthCount>,
}

/// The columns of the `governor` row that the parts and the alert rules read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GovernorRow {
    pub(crate) at_ms: i64,
    pub(crate) credit: u64,
    pub(crate) cap: u64,
    pub(crate) epoch_ms: u64,
    pub(crate) parts: Option<f64>,
    pub(crate) merges: Option<f64>,
    pub(crate) chain: Option<f64>,
    /// Delayed inserts in the last governor tick, from `stages.store.delayed_inserts`; `None` when the key is absent:
    /// the first tick of a governor and a tick that could not read the counter measured nothing
    /// (docs/spec/flow.md#status).
    pub(crate) delayed: Option<u64>,
    /// Rejected inserts in the last governor tick, from `stages.store.rejected_inserts`; `None` when the key is absent,
    /// as for `delayed`.
    pub(crate) rejected: Option<u64>,
    /// The limit of the epoch transaction of the writer of collect, from `stages.store.commit_limit_ms`; `None` when
    /// the key is absent (no transaction yet, or a governor with no writer) or holds no whole number of ms
    /// (docs/spec/flow.md#commit-limit).
    pub(crate) commit_limit_ms: Option<u64>,
    pub(crate) disk_free: u64,
    pub(crate) wanted: u64,
    /// The bound on `wanted` of the last governor tick, from `stages.store.wanted_max`: collect takes it from its
    /// PostgreSQL share (docs/spec/flow.md#wanted-share). A row with no such key: `governor::WANTED_MAX`.
    pub(crate) wanted_max: u64,
    /// `none`, `history` or `collection`.
    pub(crate) guard: String,
    /// The reason of the governor's last change.
    pub(crate) reason: String,
    pub(crate) tables_bytes: u64,
    pub(crate) volume_bytes: u64,
    /// `disk_free_min` of the last governor tick, the one source of the disk thresholds (`guards`): the file gives
    /// `"auto"` only its floor.
    pub(crate) disk_free_min_bytes: u64,
    /// What the governor adds to the sizes when it knows it; each `None` when the row does not hold it.
    pub(crate) credit_zero_since_ms: Option<i64>,
    pub(crate) largest_partition: Option<PartitionBytes>,
    pub(crate) most_parts: Option<PartitionName>,
    pub(crate) months: Option<MonthsRow>,
}

/// The limits of the file that the rule and the text compare with, in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Limits {
    /// Bytes a second; `None` for no limit.
    pub(crate) bandwidth: Option<u64>,
    pub(crate) live_pool: u64,
    pub(crate) cold_quota: u64,
    /// Bytes a calendar month; `None` for no limit.
    pub(crate) transfer_per_month: Option<u64>,
    /// The global pace of new connections, a second.
    pub(crate) new_connections_per_second: usize,
    pub(crate) collect_memory: u64,
}

/// Why no view: the rows hold no state of collect that a reader can trust.
#[derive(Debug, PartialEq)]
pub(crate) enum Unread {
    /// No governor has written its row yet.
    NoRow,
    /// `stages.collect` does not parse, or holds values that no collect gives.
    Collect(String),
    /// `stages.store` lacks a size that the governor writes with each row: an older build, a crashed or foreign writer.
    Store(&'static str),
}

fn unsigned(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// The nearest-rank p95 of the chain times, seconds; `None` with no epoch.
fn chain_p95(epochs: &[Batch]) -> Option<f64> {
    let mut times: Vec<i32> = epochs.iter().map(|b| b.chain_ms).collect();
    times.sort_unstable();
    let rank = (times.len() * 95).div_ceil(100).max(1);
    times.get(rank - 1).map(|t| f64::from((*t).max(0)) / 1000.0)
}

/// The document and the view of `rows` at `now_ms`, with the limits of `derived`.
pub(crate) fn build(rows: &Rows, derived: &Derived, now_ms: i64) -> Result<View, Unread> {
    let g = rows.governor.as_ref().ok_or(Unread::NoRow)?;
    let collect = match g.stages.get("collect") {
        None => None,
        Some(part) => {
            let c: Collect =
                serde_json::from_value(part.clone()).map_err(|e| Unread::Collect(e.to_string()))?;
            if let Some(why) = c.contradiction() {
                return Err(Unread::Collect(why));
            }
            Some(c)
        }
    };
    let store = |key: &str| {
        g.stages
            .get("store")
            .and_then(|s| s.get(key))
            .and_then(serde_json::Value::as_u64)
    };
    let size = |key: &'static str| store(key).ok_or(Unread::Store(key));
    let governor = GovernorRow {
        at_ms: unix_ms(g.at),
        credit: unsigned(g.credit),
        cap: unsigned(g.cap),
        epoch_ms: unsigned(i64::from(g.epoch_ms)),
        parts: g.p.map(f64::from),
        merges: g.m.map(f64::from),
        chain: g.l.map(f64::from),
        delayed: store("delayed_inserts"),
        rejected: store("rejected_inserts"),
        commit_limit_ms: store("commit_limit_ms"),
        disk_free: unsigned(g.disk_free),
        wanted: unsigned(g.wanted),
        wanted_max: store("wanted_max").unwrap_or(WANTED_MAX),
        guard: g.guard.as_str().to_owned(),
        reason: g.reason.clone(),
        tables_bytes: size("tables_bytes")?,
        volume_bytes: size("volume_bytes")?,
        disk_free_min_bytes: size("disk_free_min_bytes")?,
        credit_zero_since_ms: read_part(&g.stages, "store", "credit_zero_since_ms"),
        largest_partition: read_part(&g.stages, "store", "largest_partition"),
        most_parts: read_part(&g.stages, "store", "most_parts"),
        months: read_part(&g.stages, "store", "months"),
    };
    let transfer = g
        .stages
        .get("transfer")
        .and_then(|t| serde_json::from_value::<MonthCount>(t.clone()).ok())
        .map(|count| count.at(instant(now_ms)));
    let limits = Limits {
        bandwidth: derived.bandwidth.filter(|b| *b > 0),
        live_pool: derived.collect.live_bytes,
        cold_quota: derived.collect.cold_total,
        transfer_per_month: derived.transfer_per_month.filter(|b| *b > 0),
        new_connections_per_second: derived.new_connections_per_second,
        collect_memory: derived.split.collect,
    };
    let governor_doc = GovernorDoc {
        credit_share: governor.credit_share(),
        parts_max: governor
            .parts
            .map(|p| u32::try_from(whole(p)).unwrap_or(u32::MAX)),
        merge_pool_share: governor.merges,
        wanted: governor.wanted,
        delayed_inserts: governor.delayed,
    };
    let role = collect.as_ref().map(|c| {
        let age_ms = now_ms.saturating_sub(c.at_ms).max(0);
        let state = if age_ms > STALE_MS {
            RoleState::Stale
        } else {
            RoleState::Running
        };
        let left = work_left(&c.relays, &governor_doc);
        let bottleneck = inputs(c, state, &governor, &limits, left).bottleneck();
        CollectStatus {
            state,
            since_ms: c.since_ms,
            heartbeat_age_s: unsigned(age_ms / 1000),
            relays: c.relays,
            ingest: c.ingest,
            governor: governor_doc,
            // Collect does not measure them yet (docs/spec/deploy.md#history-days).
            history: HistoryLeft {
                days_left: None,
                end: None,
            },
            bottleneck: bottleneck.as_str().to_owned(),
        }
    });
    let stale = role.as_ref().is_some_and(|r| r.state == RoleState::Stale);
    // What collect says of maintain is as old as its part: a stale collect says nothing of now.
    let maintain_down = !stale && collect.as_ref().is_some_and(|c| c.maintain.down.is_some());
    let setup = setup(&rows.roles);
    let target = |id: SetupId| {
        let on = !setup.as_ref()?.iter().any(|g| g.id == id);
        let beat = id == SetupId::Heartbeat;
        let requests = rows
            .alerts
            .iter()
            .filter(|r| (r.alert == HEARTBEAT) == beat);
        Some(delivery(on, requests))
    };
    let (notify, heartbeat) = (target(SetupId::Notify), target(SetupId::Heartbeat));
    let doc = StatusDoc {
        format: StatusFormat::V1,
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        as_of_ms: now_ms,
        // The alerts come with v0.3 (#637); until then a stale collect, and maintain down as collect judges it, are
        // the reasons.
        verdict: if stale {
            Verdict {
                state: VerdictState::Fail,
                reason: Some("RoleDown".to_owned()),
                fix: vec!["docker compose up -d collect".to_owned()],
            }
        } else if maintain_down {
            Verdict {
                state: VerdictState::Fail,
                reason: Some("RoleDown".to_owned()),
                fix: crate::alerts::role_fix("maintain"),
            }
        } else {
            Verdict {
                state: VerdictState::Ok,
                reason: None,
                fix: Vec::new(),
            }
        },
        setup,
        // No PostgreSQL row carries these yet (docs/spec/api.md#res-status).
        config_hash: None,
        config_applied: None,
        generated_current: None,
        schema: SchemaVersions {
            clickhouse: None,
            postgres: rows.postgres_schema.and_then(|v| u32::try_from(v).ok()),
        },
        roles: Roles {
            collect: role,
            census: None,
            serve: None,
            maintain: rows
                .roles
                .iter()
                .find(|r| r.role == Role::Maintain)
                .map(|r| maintain(r, now_ms)),
        },
        seen: rows.seen.as_ref().map(|s| seen_doc(s, now_ms)),
        traffic: limits
            .transfer_per_month
            .map(|cap| traffic(transfer, cap, now_ms)),
        lag: Lag {
            admit_s: collect.as_ref().map(|c| c.lag.admit_s),
            epoch_s: Some(float(governor.epoch_ms) / 1000.0),
            chain_s: chain_p95(&rows.epochs),
            derived_s: collect.as_ref().map(|c| c.lag.derived_s),
            live_p95_s: collect.as_ref().map(|c| c.lag.live_p95_s),
        },
        disk: governor.guards().status(
            governor.tables_bytes,
            Volume {
                free: governor.disk_free,
                total: governor.volume_bytes,
            },
        ),
        memory: Memory {
            collect: collect.as_ref().map_or(
                MemoryUse {
                    used_bytes: None,
                    limit_bytes: limits.collect_memory,
                },
                |c| MemoryUse {
                    used_bytes: Some(c.memory.used_bytes),
                    limit_bytes: c.memory.limit_bytes,
                },
            ),
            // No role reads the cgroup of an engine yet.
            clickhouse: MemoryUse {
                used_bytes: None,
                limit_bytes: derived.split.clickhouse,
            },
            postgres: MemoryUse {
                used_bytes: None,
                limit_bytes: derived.split.postgres,
            },
        },
        // Their sources come with v0.3 (#637).
        backup: None,
        notify,
        heartbeat,
        alerts: None,
        alerts_ended: None,
        warnings: None,
    };
    Ok(View {
        doc,
        collect,
        epoch: rows.epochs.first().map(|b| b.epoch),
        marked_days: u64::try_from(rows.marked_days).unwrap_or(u64::MAX),
        governor,
        limits,
        transfer,
    })
}

/// The key `key` of the part `part` of `stages`; `None` when it is absent or holds another shape.
fn read_part<T: serde::de::DeserializeOwned>(
    stages: &serde_json::Value,
    part: &str,
    key: &str,
) -> Option<T> {
    serde_json::from_value(stages.get(part)?.get(key)?.clone()).ok()
}

fn instant(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(unsigned(ms))
}

/// The bytes of the month of `count` against `cap`, and when they reach it at the mean rate of the month so far
/// (docs/spec/flow.md#transfer): no instant when the month ends first, and none without a count.
fn traffic(count: Option<MonthCount>, cap: u64, now_ms: i64) -> Traffic {
    let used = count.map(|c| c.used);
    let today = Date::from_days(now_ms.div_euclid(86_400_000));
    let (from, until) = (today.month_start(), today.next_month());
    let elapsed = now_ms.saturating_sub(from.start_ms()).max(1);
    let reached = used.filter(|used| *used > 0).map(|used| {
        let ms = i128::from(elapsed) * i128::from(cap) / i128::from(used);
        i128::from(from.start_ms()) + ms
    });
    Traffic {
        month_bytes: used,
        cap_bytes: cap,
        cap_reached_ms: reached
            .filter(|at| *at < i128::from(until.start_ms()))
            .and_then(|at| i64::try_from(at).ok()),
    }
}

impl GovernorRow {
    /// The credit as a share of the cap; `None` when the cap is 0, so no share exists.
    pub(crate) fn credit_share(&self) -> Option<f64> {
        (self.cap > 0).then(|| (float(self.credit) / float(self.cap)).clamp(0.0, 1.0))
    }

    /// The four free-space thresholds of docs/spec/flow.md#disk, by the rule of the governor.
    pub(crate) fn guards(&self) -> Guards {
        disk::thresholds(self.disk_free_min_bytes)
    }
}

/// History work is left, judged on the fields of the document, so a reader of the document judges the same
/// (docs/spec/flow.md#status, "History work").
fn work_left(relays: &CollectRelays, governor: &GovernorDoc) -> bool {
    relays.history_done < relays.history || governor.wanted > 0
}

/// The values of the bottleneck rule, with `state` of collect: the credit of the row is collect's only while its part
/// is fresh.
fn inputs(
    c: &Collect,
    state: RoleState,
    g: &GovernorRow,
    limits: &Limits,
    work_left: bool,
) -> Inputs {
    Inputs {
        work_left,
        history_bytes_60s: c.stages.sockets.history_bytes_60s,
        bandwidth: limits.bandwidth,
        parts: g.parts,
        merges: g.merges,
        delayed: g.delayed,
        chain: g.chain,
        cold_bytes: c.stages.writer.cold_bytes,
        cold_quota: limits.cold_quota,
        fallback: u64::from(c.stages.dedupe.fallback),
        verify_busy: c.stages.admission.verify_busy_share,
        wanted: g.wanted,
        wanted_max: g.wanted_max,
        live_bytes: c.stages.permits.live_bytes,
        live_pool: limits.live_pool,
        history_bytes: c.stages.permits.history_bytes,
        credit: (state != RoleState::Stale).then_some(g.credit),
        hosts_holding: c.stages.hosts.holding,
    }
}

impl View {
    /// The inputs of the rule, when collect has a part.
    pub(crate) fn inputs(&self) -> Option<Inputs> {
        let c = self.collect.as_ref()?;
        let role = self.doc.roles.collect.as_ref()?;
        Some(inputs(
            c,
            role.state,
            &self.governor,
            &self.limits,
            work_left(&role.relays, &role.governor),
        ))
    }
}

/// `bigbrotr.status.relay/1`: the status row of one relay, as `status relay <relay>` prints it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RelayDoc {
    pub(crate) format: RelayFormat,
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    pub(crate) url: String,
    pub(crate) relay: i32,
    /// The last write of the row, Unix ms.
    pub(crate) at_ms: i64,
    /// The socket state: `probe`, `connected`, `backoff`, `refused` or `revisit`.
    pub(crate) socket: String,
    /// `nip77`, `paged` or `live`; null before a probe.
    pub(crate) class: Option<String>,
    pub(crate) attempts: i32,
    pub(crate) next_attempt_ms: Option<i64>,
    /// The text of the last error; it can hold bytes of the relay.
    pub(crate) last_error: Option<String>,
    pub(crate) live_rate: Option<f32>,
    /// The kinds of the last live subscription that the relay took: `kept`, `known`, `public` or `all`
    /// (docs/spec/collect.md#live-filter); null before the first.
    pub(crate) live_filter: Option<String>,
    pub(crate) bucket: Option<f32>,
    pub(crate) read_pause_ms: Option<i64>,
    pub(crate) credit_bytes: Option<i64>,
    pub(crate) served_today_bytes: Option<i64>,
    pub(crate) cold_bytes: Option<i64>,
    pub(crate) cold_per_relay_bytes: u64,
    /// The oldest receive time not acknowledged of a cold partition, Unix ms.
    pub(crate) pinned_ms: Option<i64>,
    pub(crate) wanted: Option<i32>,
    /// Counts by reject reason today.
    pub(crate) invalid: Option<serde_json::Value>,
    pub(crate) silence_closes: Option<i32>,
    /// The share of the bodies that live made new in the last 24 h and that no other relay gave
    /// (docs/spec/flow.md#seen-on-no-other); `null`: collect does not ask the relay, or the sample holds fewer than
    /// 1,000 ids.
    pub(crate) seen_on_no_other: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) enum RelayFormat {
    #[serde(rename = "bigbrotr.status.relay/1")]
    V1,
}

impl RelayDoc {
    /// `cold_per_relay`: the quota of the file (`Collect::cold_per_relay`).
    pub(crate) fn of(url: &str, r: &RelayStatus, cold_per_relay: u64) -> RelayDoc {
        let t = &r.tick;
        RelayDoc {
            format: RelayFormat::V1,
            ok: true,
            url: url.to_owned(),
            relay: t.relay,
            at_ms: unix_ms(r.at),
            socket: t.socket.as_str().to_owned(),
            class: t.class.map(|c| c.as_str().to_owned()),
            attempts: t.attempts,
            next_attempt_ms: t.next_attempt.map(unix_ms),
            last_error: t.last_error.clone(),
            live_rate: t.live_rate,
            live_filter: t.live_filter.map(|f| f.as_str().to_owned()),
            bucket: t.bucket,
            read_pause_ms: t.read_pause_ms,
            credit_bytes: t.credit_bytes,
            served_today_bytes: t.served_today,
            cold_bytes: t.cold_bytes,
            cold_per_relay_bytes: cold_per_relay,
            pinned_ms: t.pinned,
            wanted: t.wanted,
            invalid: t.invalid.clone(),
            silence_closes: t.silence_closes,
            seen_on_no_other: t.seen_on_no_other,
        }
    }
}

/// Why `status` printed no state.
pub(crate) enum Failed {
    Store(Error),
    Unread(Unread),
    /// The views gave no counts of the census.
    Counts(LookupError),
    NoRelay(String),
    /// A relay of the registry with no `relay_status` row: collect has not written it yet.
    NoRelayRow(String),
}

/// The view of the database of `postgres_url` at `now_ms`.
pub(crate) async fn view(
    postgres_url: &str,
    derived: &Derived,
    now_ms: i64,
) -> Result<View, Failed> {
    let mut c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let rows = read(&mut c).await.map_err(Failed::Store)?;
    build(&rows, derived, now_ms).map_err(Failed::Unread)
}

/// The row of the relay of `url`. Only a URL of no relay is "not found": a relay with no row yet cannot answer.
async fn relay(
    postgres_url: &str,
    url: &RelayUrl,
    cold_per_relay: u64,
) -> Result<RelayDoc, Failed> {
    let c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    match c.relay(url).await.map_err(Failed::Store)? {
        RelayLookup::Row(r) => Ok(RelayDoc::of(url.as_str(), &r, cold_per_relay)),
        RelayLookup::NoRelay => Err(Failed::NoRelay(url.as_str().to_owned())),
        RelayLookup::NoRow => Err(Failed::NoRelayRow(url.as_str().to_owned())),
    }
}

/// The time between two screens of `--watch`.
const WATCH: Duration = Duration::from_secs(2);

/// What a run of `status` reads again at each screen of `--watch`.
enum Source {
    /// The first screen and the parts that PostgreSQL alone gives, with the limits of the file.
    Rows {
        part: Part,
        limits: Box<(Config, Derived)>,
    },
    Relay {
        url: RelayUrl,
        cold_per_relay: u64,
    },
    /// The census counts, from both engines, with the canary pool of the file.
    Census {
        clickhouse: String,
        pools: Pools,
    },
}

/// A part of the governor row, or the first screen.
#[derive(Clone, Copy)]
enum Part {
    First,
    Collect,
    History,
    Disk,
}

/// The document of one reading.
enum Reading {
    First(Box<StatusDoc>),
    Collect(Box<parts::CollectDoc>),
    History(Box<parts::HistoryDoc>),
    Disk(Box<parts::DiskDoc>),
    Relay(Box<RelayDoc>),
    Census(Box<bigbrotr_census::status::CensusStatusDoc>),
}

impl Source {
    /// The arguments, the file and the environment, before any engine. `Err` is the exit code after the problem.
    fn of(part: Option<StatusPart>, global: &Global, out: &Out) -> Result<Source, u8> {
        let rows = |part| {
            let limits = crate::checked_file(global, out, "status has no limits to compare with")?;
            Ok(Source::Rows {
                part,
                limits: Box::new(limits),
            })
        };
        match part {
            None => rows(Part::First),
            Some(StatusPart::Collect) => rows(Part::Collect),
            Some(StatusPart::History) => rows(Part::History),
            Some(StatusPart::Disk) => rows(Part::Disk),
            Some(StatusPart::Census) => {
                let (config, _) =
                    crate::checked_file(global, out, "status census has no canary pool to show")?;
                let (clickhouse, _) = crate::engines(out)?;
                Ok(Source::Census {
                    clickhouse,
                    pools: crate::census::pools(&config),
                })
            }
            Some(StatusPart::Relay { relay }) => {
                let url = crate::cli::relay_reference(&relay, out)?;
                // The quota of one relay is a part of the cold total of the file (docs/spec/flow.md#cold-quota).
                let derived = crate::derived(
                    global,
                    out,
                    "status relay has no cold quota to compare with",
                )?;
                Ok(Source::Relay {
                    url,
                    cold_per_relay: derived.collect.cold_per_relay,
                })
            }
        }
    }

    async fn read(&mut self, postgres_url: &str) -> Result<Reading, Failed> {
        match self {
            Source::Rows { part, limits } => {
                let (config, derived) = &**limits;
                let v = view(postgres_url, derived, crate::date::now_ms()).await?;
                Ok(match part {
                    Part::First => Reading::First(Box::new(v.doc)),
                    Part::Collect => Reading::Collect(Box::new(v.collect_part())),
                    Part::History => Reading::History(Box::new(v.history_part())),
                    Part::Disk => Reading::Disk(Box::new(v.disk_part(config.disk_free_min))),
                })
            }
            Source::Relay {
                url,
                cold_per_relay,
            } => relay(postgres_url, url, *cold_per_relay)
                .await
                .map(|doc| Reading::Relay(Box::new(doc))),
            Source::Census { clickhouse, pools } => {
                crate::census::document(clickhouse, postgres_url, pools)
                    .await
                    .map(|doc| Reading::Census(Box::new(doc)))
                    .map_err(|e| match e {
                        LookupError::Store(e) => Failed::Store(e),
                        e => Failed::Counts(e),
                    })
            }
        }
    }
}

impl Reading {
    /// The document or its text; `again` puts it in the place of the last one. `Err` is the exit code of an output
    /// that ended.
    fn print(&self, out: &Out, again: bool) -> Result<u8, u8> {
        fn give<T: Serialize>(
            doc: &T,
            text: impl FnOnce(&Style) -> String,
            out: &Out,
            again: bool,
        ) -> Result<u8, u8> {
            if again {
                out.redraw(doc, text).map(|()| 0)
            } else {
                Ok(out.document(doc, text))
            }
        }
        match self {
            Reading::First(d) => give(d, |style| text::status(d, style), out, again),
            Reading::Collect(d) => give(d, |style| text::collect(d, style), out, again),
            Reading::History(d) => give(d, |style| text::history(d, style), out, again),
            Reading::Disk(d) => give(d, |style| text::disk(d, style), out, again),
            Reading::Relay(d) => give(d, |style| text::relay(d, style), out, again),
            Reading::Census(d) => give(
                d,
                |style| crate::render::census::status(d, style),
                out,
                again,
            ),
        }
    }
}

/// `bigbrotr status` and its parts: the configuration for the limits, `BIGBROTR_POSTGRES_URL` for the rows; only the
/// part of the census asks ClickHouse. `--watch` reads and prints again every 2 s until Ctrl-C: a reading that fails
/// after one that did not prints its problem, and the next one is tried.
pub(crate) fn command(args: StatusArgs, global: &Global, out: &Out) -> u8 {
    let ready = crate::postgres_url("status reads the status rows in PostgreSQL")
        .map_err(|failure| failure.print(out))
        .and_then(|pg| Source::of(args.part, global, out).map(|source| (pg, source)))
        .and_then(|(pg, source)| crate::runtime(out).map(|runtime| (pg, source, runtime)));
    let (pg, mut source, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let mut printed = false;
    loop {
        match runtime.block_on(source.read(&pg)) {
            Ok(reading) => match reading.print(out, args.watch) {
                Ok(0) if args.watch => printed = true,
                Ok(code) | Err(code) => return code,
            },
            Err(failed) => {
                let code = failed.print(out);
                if !printed {
                    return code;
                }
            }
        }
        std::thread::sleep(WATCH);
    }
}

impl Failed {
    /// The problem, and its exit code.
    fn print(&self, out: &Out) -> u8 {
        match self {
            Failed::Store(e) => Failure::store(e).print(out),
            Failed::Counts(e) => {
                Failure::internal("status census has no document".into(), e.to_string()).print(out)
            }
            Failed::Unread(Unread::NoRow) => Failure::unavailable(
                ProblemType::NoStatus,
                "collect has written no status row yet".into(),
                "the governor row appears at the first governor tick of collect, 10 s after its start"
                    .into(),
                vec!["docker compose up -d collect".into()],
            )
            .print(out),
            Failed::Unread(Unread::Store(key)) => status_row(
                "the store",
                format!("stages.store has no {key}: the governor writes it with each row"),
            )
            .print(out),
            Failed::Unread(Unread::Collect(why)) => status_row(
                "collect",
                format!("stages.collect: {}", crate::render::inert(why)),
            )
            .print(out),
            Failed::NoRelay(url) => Failure::not_found(
                Sought::Relay,
                "no relay has this URL".into(),
                format!(
                    "{}: no relay of the registry has this URL",
                    crate::render::inert(url)
                ),
                vec!["bigbrotr relay list".into()],
            )
            .print(out),
            Failed::NoRelayRow(url) => Failure::unavailable(
                ProblemType::NoStatus,
                "collect has not written the status row of this relay yet".into(),
                format!(
                    "{}: the relay is in the registry, and collect has written no row for it yet",
                    crate::render::inert(url)
                ),
                vec!["docker compose up -d collect".into()],
            )
            .print(out),
        }
    }
}

/// A part of the governor row that no governor of this build writes: an older build, a crashed or foreign writer.
/// `part` as the title names it: `the store` or `collect`.
fn status_row(part: &str, detail: String) -> Failure {
    Failure::new(
        Class::Runtime,
        ProblemType::StatusRow,
        format!("the part of {part} in the governor row cannot be read"),
        detail,
        vec!["docker compose logs collect --tail 50".into()],
    )
}

#[cfg(test)]
pub(crate) mod tests;
