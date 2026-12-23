//! `bigbrotr status` (docs/spec/cli.md#status, docs/spec/flow.md#status): what collect does now, read from the status
//! rows in PostgreSQL alone, so it works with ClickHouse down and shows the last state after collect stops. `read`
//! takes the rows, `build` is pure over them, and each variant renders one `View`.

pub(crate) mod stages;
mod text;

use bigbrotr_core::doc::{
    CollectRelays, CollectStatus, Delivery, Governor as GovernorDoc, Lag, Memory, MemoryUse,
    ProblemType, RoleState, Roles, SchemaVersions, SetupGap, SetupId, SetupState, Sought,
    StatusDoc, StatusFormat, Verdict, VerdictState,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::disk::{self, Guards};
use bigbrotr_store::governor::WANTED_MAX;
use bigbrotr_store::pg::rows::alert_state::Alert;
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::Governor;
use bigbrotr_store::pg::rows::relay_status::RelayStatus;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{Class, Failure, Global, Out, StatusArgs, StatusCmd, Why};
use crate::config::Derived;
use crate::date::unix_ms;
use crate::render::form::{float, whole};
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
    })
}

/// The key of the setup gaps in `fields` of the `role_status` row of maintain, the role that reads the backup target
/// and the two alert targets.
pub(crate) const SETUP: &str = "setup";
/// The `alert_state` row of the last heartbeat request.
pub(crate) const HEARTBEAT: &str = "heartbeat";

/// The parts of the installation that are not set up, from those that are (docs/spec/deploy.md#setup-gaps): the one
/// list of `config check`, of the status row of maintain and of `status`. A gap never sets the verdict.
pub(crate) fn setup_gaps(backup: bool, notify: bool, heartbeat: bool) -> Vec<SetupGap> {
    let secret = |file: &str| {
        vec![
            format!("write the secret file {file} (deploy.md#monitoring)"),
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

/// The setup gaps that maintain wrote into its row; `None` when it never ran, or wrote no list that parses.
fn setup(roles: &[RoleStatus]) -> Option<Vec<SetupGap>> {
    let row = roles.iter().find(|r| r.role == Role::Maintain)?;
    serde_json::from_value(row.fields.get(SETUP)?.clone()).ok()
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

/// What every variant renders: the document, and the values of `--stages` and `--why` that it does not carry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct View {
    pub(crate) doc: StatusDoc,
    /// The part of collect as read; `None` when the row has none.
    pub(crate) collect: Option<Collect>,
    pub(crate) governor: GovernorRow,
    /// The newest epoch of collect: its number is the millisecond of its seal (docs/spec/flow.md#epoch-number).
    pub(crate) epoch: Option<i64>,
    pub(crate) marked_days: u64,
    pub(crate) limits: Limits,
    /// Step 1 of the rule gave the answer: the text says `history bandwidth`.
    pub(crate) by_bandwidth: bool,
}

/// The columns of the `governor` row that the text and the alert rules read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    pub(crate) record_bytes: u64,
    pub(crate) volume_bytes: u64,
    /// `disk_free_min` of the last governor tick, the one source of the disk thresholds (`guards`): the file gives
    /// `"auto"` only its floor.
    pub(crate) disk_free_min_bytes: u64,
}

/// The limits of the file that the rule and the text compare with, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Limits {
    /// Bytes a second; `None` for no limit.
    pub(crate) bandwidth: Option<u64>,
    pub(crate) live_pool: u64,
    pub(crate) cold_quota: u64,
    pub(crate) cold_per_relay: u64,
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
        record_bytes: size("record_bytes")?,
        volume_bytes: size("volume_bytes")?,
        disk_free_min_bytes: size("disk_free_min_bytes")?,
    };
    let limits = Limits {
        bandwidth: derived.bandwidth.filter(|b| *b > 0),
        live_pool: derived.collect.live_bytes,
        cold_quota: derived.collect.cold_total,
        cold_per_relay: derived.collect.cold_per_relay,
        new_connections_per_second: derived.new_connections_per_second,
        collect_memory: derived.split.collect,
    };
    let governor_doc = GovernorDoc {
        credit_ratio: governor.credit_ratio(),
        parts_max: governor
            .parts
            .map(|p| u32::try_from(whole(p)).unwrap_or(u32::MAX)),
        merge_pool_ratio: governor.merges,
        wanted: governor.wanted,
        delayed_inserts: governor.delayed,
    };
    let mut by_bandwidth = false;
    let role = collect.as_ref().map(|c| {
        let age_ms = now_ms.saturating_sub(c.at_ms).max(0);
        let state = if age_ms > STALE_MS {
            RoleState::Stale
        } else {
            RoleState::Running
        };
        let left = work_left(&c.relays, &governor_doc);
        let answer = inputs(c, state, &governor, &limits, left).bottleneck();
        by_bandwidth = answer.by_bandwidth;
        CollectStatus {
            state,
            since_ms: c.since_ms,
            heartbeat_age_s: unsigned(age_ms / 1000),
            relays: c.relays,
            ingest: c.ingest,
            governor: governor_doc,
            bottleneck: answer.stage.as_str().to_owned(),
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
            maintain: None,
        },
        lag: Lag {
            admit_s: collect.as_ref().map(|c| c.lag.admit_s),
            epoch_s: Some(float(governor.epoch_ms) / 1000.0),
            chain_s: chain_p95(&rows.epochs),
            derived_s: collect.as_ref().map(|c| c.lag.derived_s),
            live_p95_s: collect.as_ref().map(|c| c.lag.live_p95_s),
        },
        disk: governor
            .guards()
            .status(governor.record_bytes, governor.disk_free),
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
        warnings: None,
    };
    Ok(View {
        doc,
        collect,
        epoch: rows.epochs.first().map(|b| b.epoch),
        marked_days: u64::try_from(rows.marked_days).unwrap_or(u64::MAX),
        governor,
        limits,
        by_bandwidth,
    })
}

impl GovernorRow {
    /// The credit as a share of the cap; `None` when the cap is 0, so no share exists.
    pub(crate) fn credit_ratio(&self) -> Option<f64> {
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
        verify_busy: c.stages.admission.verify_busy_ratio,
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

/// The variant that the text renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Variant {
    Lines,
    Stages,
    Credit,
    Disk,
}

/// Why `status` printed no state.
pub(crate) enum Failed {
    Store(Error),
    Unread(Unread),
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

/// `bigbrotr status`: the configuration for the limits, `BIGBROTR_POSTGRES_URL` for the rows; never ClickHouse.
pub(crate) fn command(args: &StatusArgs, global: &Global, out: &Out) -> u8 {
    if args.watch {
        return crate::ended(crate::unbuilt("status --watch"), out);
    }
    let variant = match (args.stages, args.why) {
        (_, Some(Why::Credit)) => Variant::Credit,
        (_, Some(Why::Disk)) => Variant::Disk,
        (true, None) => Variant::Stages,
        (false, None) => Variant::Lines,
    };
    let pg = match crate::postgres_url("status reads the status rows in PostgreSQL") {
        Ok(pg) => pg,
        Err(failure) => return failure.print(out),
    };
    let result = match &args.relay {
        Some(StatusCmd::Relay { relay: named }) => {
            let url = match crate::cli::relay_reference(named, out) {
                Ok(url) => url,
                Err(code) => return code,
            };
            // The quota of one relay is a part of the cold total of the file (docs/spec/flow.md#cold-quota).
            let derived = match crate::derived(
                global,
                out,
                "status relay has no cold quota to compare with",
            ) {
                Ok(d) => d,
                Err(code) => return code,
            };
            let runtime = match crate::runtime(out) {
                Ok(r) => r,
                Err(code) => return code,
            };
            runtime
                .block_on(relay(&pg, &url, derived.collect.cold_per_relay))
                .map(|doc| out.document(&doc, |style| text::relay(&doc, style)))
        }
        None => {
            let derived = match crate::derived(global, out, "status has no limits to compare with")
            {
                Ok(d) => d,
                Err(code) => return code,
            };
            let runtime = match crate::runtime(out) {
                Ok(r) => r,
                Err(code) => return code,
            };
            runtime
                .block_on(view(&pg, &derived, crate::date::now_ms()))
                .map(|v| out.document(&v.doc, |style| text::status(&v, variant, style)))
        }
    };
    match result {
        Ok(code) => code,
        Err(Failed::Store(e)) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
        Err(Failed::Unread(Unread::NoRow)) => Failure::unavailable(
            ProblemType::NoStatus,
            "collect has written no status row yet".into(),
            "the governor row appears at the first governor tick of collect, 10 s after its start"
                .into(),
            vec!["docker compose up -d collect".into()],
        )
        .print(out),
        Err(Failed::Unread(Unread::Store(key))) => status_row(
            "the store",
            format!("stages.store has no {key}: the governor writes it with each row"),
        )
        .print(out),
        Err(Failed::Unread(Unread::Collect(why))) => status_row(
            "collect",
            format!("stages.collect: {}", crate::render::inert(&why)),
        )
        .print(out),
        Err(Failed::NoRelay(url)) => crate::ended(
            Err(Failure::not_found(
                Sought::Relay,
                "no relay has this URL".into(),
                format!(
                    "{}: no relay of the registry has this URL",
                    crate::render::inert(&url)
                ),
                vec!["bigbrotr relay list".into()],
            )),
            out,
        ),
        Err(Failed::NoRelayRow(url)) => Failure::unavailable(
            ProblemType::NoStatus,
            "collect has not written the status row of this relay yet".into(),
            format!(
                "{}: the relay is in the registry, and collect has written no row for it yet",
                crate::render::inert(&url)
            ),
            vec!["docker compose up -d collect".into()],
        )
        .print(out),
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
