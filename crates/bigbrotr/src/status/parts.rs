//! The documents of `bigbrotr status collect`, `status history` and `status disk` (docs/spec/cli.md#status, "Parts";
//! docs/spec/flow.md#status), each from the same `View` as the first screen. A value that the rows do not hold is null.

use bigbrotr_core::doc::{
    Alert, Broken, CollectStatus, Lag, Memory, NetworkPace, StatusDoc, Verdict, every_key_required,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::status::roles::{CLICKHOUSE_BUSY, COLLECT, RESTARTED, ROLE_DOWN};
use bigbrotr_query::status::stages::{
    CHAIN_HOT, PARTS_HOT, Sizes, Stages, above, merges_behind, wanted_full,
};
use bigbrotr_query::status::{MonthBytes, MonthsRow, PartitionBytes, PartitionName, View};
use bigbrotr_store::ops::prune::Month;
use bigbrotr_store::writer::Lane;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::backup::BackupDoc;
use super::instant;
use crate::alerts::{self, Part};
use crate::config::{DiskFreeMin, size};
use crate::render::form::whole;

/// `bigbrotr.status.collect/1`: each stage of the flow with its limits, and what the engine feels of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct CollectDoc {
    pub(crate) format: CollectFormat,
    pub(crate) ok: bool,
    pub(crate) as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: a part does not see the faults of the others.
    pub(crate) verdict: Verdict,
    /// The alerts that fire for this part and that its numbers do not say. `[]`: read, and none; null while no rule was
    /// evaluated, as in `bigbrotr.status/1`.
    pub(crate) alerts: Option<Vec<Fires>>,
    /// The tick of the governor that wrote the row, of collect or of a job.
    pub(crate) governor_tick_ms: i64,
    /// `collects` of `bigbrotr.status/1`.
    pub(crate) collects: bool,
    /// `roles.collect` of `bigbrotr.status/1`; null before the first tick of collect, as `stages`.
    pub(crate) collect: Option<CollectStatus>,
    /// The configuration has a history to ask for (`asks` of `bigbrotr.status.history/1`).
    pub(crate) asks: bool,
    pub(crate) stages: Option<Stages>,
    // docs/spec/flow.md#epoch-number.
    /// The newest acknowledged epoch: its number is the time of its seal, Unix ms; null with none.
    pub(crate) epoch: Option<i64>,
    pub(crate) lag: Lag,
    /// The chain time of history as a share of its epoch; null when no governor of collect measured it.
    pub(crate) history_chain_share: Option<f64>,
    /// The time that an epoch of history is open, in seconds.
    pub(crate) history_epoch_s: f64,
    pub(crate) memory: Memory,
    /// The history credit, bytes.
    pub(crate) credit_bytes: u64,
    pub(crate) limits: StageLimits,
    /// `network` of `bigbrotr.status/1`.
    pub(crate) network: Option<NetworkPace>,
    /// Null before the first tick of collect.
    pub(crate) sizes: Option<Sizes>,
}
format_word!(CollectFormat, "bigbrotr.status.collect/1");

/// An alert of `alerts` or `warnings` of `bigbrotr.status/1` that a part tells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Fires {
    /// The name of the alert.
    pub(crate) name: String,
    /// What was measured, for people.
    pub(crate) value: String,
    /// The ways forward.
    pub(crate) fix: Vec<String>,
}

impl Fires {
    /// Those of `doc` that `part` tells, in the order of the verdict; `None` where `doc` has none evaluated.
    pub(crate) fn of(doc: &StatusDoc, part: Part) -> Option<Vec<Fires>> {
        let firing = doc
            .alerts
            .as_ref()?
            .iter()
            .chain(doc.warnings.iter().flatten());
        // Two rules judge every role, and their value names those that it is of.
        let of_roles = [(CLICKHOUSE_BUSY, " waits "), (ROLE_DOWN, RESTARTED)];
        let is_of_collect = |a: &Alert| {
            let word = of_roles.iter().find(|(rule, _)| *rule == a.name);
            word.is_none_or(|(_, word)| a.value.contains(&format!("{COLLECT}{word}")))
        };
        let tells = |a: &&Alert| {
            alerts::rule(&a.name).is_some_and(|r| r.tells.contains(&part)) && is_of_collect(a)
        };
        let fires = |a: &Alert| Fires {
            name: a.name.clone(),
            value: a.value.clone(),
            fix: a.fix.clone(),
        };
        Some(firing.filter(tells).map(fires).collect())
    }
}

/// The limits that the stages are compared with: those of the configuration, and what the memory of history held at the
/// tick of the governor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct StageLimits {
    /// Null for no limit.
    pub(crate) bandwidth_bytes_per_s: Option<u64>,
    /// The most new connections in a second.
    pub(crate) new_connections_per_s: u64,
    /// The most ids that wait for their body, by the memory that history has for them now.
    pub(crate) wanted_max: u64,
}

/// `bigbrotr.status.history/1`: how far history is, and which input of the governor holds its credit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct HistoryDoc {
    pub(crate) format: HistoryFormat,
    pub(crate) ok: bool,
    pub(crate) as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: a part does not see the faults of the others.
    pub(crate) verdict: Verdict,
    /// The time of the values, in Unix milliseconds: the last tick of the governor.
    pub(crate) governor_tick_ms: i64,
    /// `collects` of `bigbrotr.status/1`.
    pub(crate) collects: bool,
    /// `roles.collect` of `bigbrotr.status/1`: its state, the relays whose history is done and the days left.
    pub(crate) collect: Option<CollectStatus>,
    /// `since` as the configuration resolves it: `all`, `none` or a day.
    pub(crate) since: Option<String>,
    /// The configuration has a history to ask for: `since` is not `none`, and some kind that it stores is not live only.
    pub(crate) asks: bool,
    /// The months of `created_at` that history asks its relays, each relay counting its own; null without its part of
    /// the row.
    pub(crate) months: Option<u32>,
    /// Those of `months` with nothing left to ask; null without its part of the row.
    pub(crate) months_done: Option<u32>,
    /// The memory that collect uses, in bytes; null without its part of the row.
    pub(crate) memory_bytes: Option<u64>,
    /// The limit of the memory of collect, in bytes; null without its part of the row.
    pub(crate) memory_limit_bytes: Option<u64>,
    /// The bytes that history may receive now.
    pub(crate) credit_bytes: u64,
    /// The most that the credit can be; 0 for a governor with no history pool.
    pub(crate) credit_cap_bytes: u64,
    /// Null while the credit is above 0.
    pub(crate) credit_zero_since_ms: Option<i64>,
    /// The most bytes that history receives in a second; null with no limit.
    pub(crate) bandwidth_bytes_per_s: Option<u64>,
    /// `network.broken` of `bigbrotr.status/1`: over which addresses no new connection goes out now.
    pub(crate) network_broken: Option<Broken>,
    /// The governor's reason of its last change.
    pub(crate) reason: String,
    /// The inputs past their threshold.
    pub(crate) held_by: Vec<Input>,
    /// The most active parts in one partition, with that partition; null when the tick could not read the engine.
    pub(crate) parts_max: Option<u64>,
    /// The partition with the most parts; null when it was not read.
    pub(crate) most_parts: Option<PartitionName>,
    /// The part of the merge threads of ClickHouse that work, 0 to 1; null when it was not read.
    pub(crate) merge_pool_share: Option<f64>,
    /// The chain time of history as a share of its epoch.
    pub(crate) chain_share: Option<f64>,
    /// The time that an epoch of history is open, in seconds.
    pub(crate) epoch_s: f64,
    /// Null when the tick did not measure them.
    pub(crate) delayed_inserts: Option<u64>,
    /// The ids that wait for their body: of the NIP-77 sessions, and of the refetches.
    pub(crate) wanted: u64,
    /// The most of them that the memory of history holds now.
    pub(crate) wanted_max: u64,
    /// The free space of the file system, in bytes.
    pub(crate) disk_free_bytes: u64,
    /// The free space under which history stops, in bytes.
    pub(crate) history_guard_bytes: u64,
    /// The connections for history that are open or on their way; null without its part of the row.
    pub(crate) connections: Option<u32>,
    /// The most of them for the relays that collect has found; null as `connections`.
    pub(crate) connections_max: Option<u32>,
    /// The rows that wait in RAM for a cold month; null before the first tick of collect.
    pub(crate) cold_bytes: Option<u64>,
    /// The most such bytes, half of them for live and half for history; null as `cold_bytes`.
    pub(crate) cold_quota_bytes: Option<u64>,
    /// Null with no `transfer_per_month`, or when the row holds no count.
    pub(crate) transfer: Option<DayTransfer>,
}
format_word!(HistoryFormat, "bigbrotr.status.history/1");

// docs/spec/flow.md#governor.
/// An input of the history credit, in the order of the text. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Input {
    Parts,
    Merges,
    Chain,
    Delayed,
    /// It holds the NIP-77 lists, not the credit.
    Wanted,
    Disk,
    // docs/spec/flow.md#cold-quota.
    /// The cold quota of history.
    Cold,
    // docs/spec/flow.md#history-memory, "The hold".
    /// The memory of history.
    Memory,
    // docs/spec/flow.md#transfer.
    /// The quota of the day of `transfer_per_month`.
    Transfer,
}

/// The history bytes of this UTC day against the quota of the day, and the bytes of the month, live included, that the
/// quota follows from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct DayTransfer {
    /// The bytes received for history on this UTC day.
    pub(crate) today_bytes: u64,
    /// 0 when the cap was reached before this day, or when live alone takes the part of a day.
    pub(crate) quota_bytes: u64,
    /// What has come of the quota so far, a part each half hour: history waits at it.
    pub(crate) come_bytes: u64,
    /// The bytes received since the start of the month.
    pub(crate) month_bytes: u64,
    /// The most bytes of a month: `transfer_per_month`.
    pub(crate) cap_bytes: u64,
    /// When history that waits for traffic goes on: the next half hour of this UTC day that gives it some, else the start
    /// of the next day with a quota, at the live bytes of the last two days; null when live alone takes what the cap gives.
    pub(crate) goes_on_ms: Option<i64>,
}

/// `bigbrotr.status.disk/1`: the free space, what stops at which free space, and what can go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct DiskDoc {
    pub(crate) format: DiskFormat,
    pub(crate) ok: bool,
    /// The version of the binary, which the page of the documentation follows.
    pub(crate) bigbrotr: String,
    pub(crate) as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: a part does not see the faults of the others.
    pub(crate) verdict: Verdict,
    /// The alerts that fire for this part and that its numbers do not say. `[]`: read, and none; null while no rule was
    /// evaluated, as in `bigbrotr.status/1`.
    pub(crate) alerts: Option<Vec<Fires>>,
    /// The time of the sizes: the tick of the governor that wrote the row, of collect or of a job.
    pub(crate) governor_tick_ms: i64,
    /// The time of the free space: that of this read, or of that tick where the data folder is not mounted.
    pub(crate) free_ms: i64,
    /// `collects` of `bigbrotr.status/1`.
    pub(crate) collects: bool,
    /// `roles.collect` of `bigbrotr.status/1`: only a collect that runs goes on above a guard. Null before its first tick.
    pub(crate) collect: Option<CollectStatus>,
    /// The ClickHouse tables, record and derived.
    pub(crate) used_bytes: u64,
    pub(crate) free_bytes: u64,
    /// The size of the file system, in bytes.
    pub(crate) volume_bytes: u64,
    /// What stands on the file system beside the tables.
    pub(crate) other_bytes: u64,
    /// At the growth of the last 7 days; null while it is not known, as `days_to_history_guard`.
    pub(crate) growth_bytes_per_day: Option<u64>,
    /// The days until history stops, at the growth of the last 7 days; null while the growth is not known.
    pub(crate) days_to_history_guard: Option<u32>,
    pub(crate) disk_free_min: FreeMin,
    // docs/spec/flow.md#disk.
    /// The free space under which the alert `DiskLow` fires, in bytes.
    pub(crate) alert_bytes: u64,
    /// The free space under which history stops, in bytes.
    pub(crate) history_guard_bytes: u64,
    /// The free space under which every live subscription closes, in bytes.
    pub(crate) collection_guard_bytes: u64,
    /// The free space under which ClickHouse refuses inserts, in bytes.
    pub(crate) refuse_bytes: u64,
    /// The free space is under `refuse_bytes`, and ClickHouse refuses nothing: a removal of whole months takes the refusal
    /// off, and it comes on once there is room.
    pub(crate) refusal_off: bool,
    /// What the governor stopped: `none`, `history` or `collection` (history too).
    pub(crate) guard: String,
    /// The whole months that `prune --before` drops at once; null when the row does not hold them.
    pub(crate) months: Option<Months>,
    /// The tables of `used_bytes`, the largest first; null when the row does not hold them.
    pub(crate) tables: Option<Vec<TableUse>>,
}
format_word!(DiskFormat, "bigbrotr.status.disk/1");

/// What one table of ClickHouse holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct TableUse {
    pub(crate) table: String,
    /// The rows on the disk: a copy that a merge will take away still counts.
    pub(crate) rows: u64,
    /// The size of the table on the disk, in bytes.
    pub(crate) bytes: u64,
}

/// `disk_free_min` of the configuration, and what the governor makes of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct FreeMin {
    /// `auto`, `15%`, or the size in its shortest text (`200GB`, `1.5TB`).
    pub(crate) setting: String,
    /// The size that it stands for, in bytes.
    pub(crate) bytes: u64,
    /// The partition that `auto` follows; null for a size, a percent and the floor.
    pub(crate) largest_partition: Option<PartitionBytes>,
}

/// The months of `created_at` before the current one that `events` or `sightings` hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct Months {
    /// How many months there are.
    pub(crate) count: u64,
    /// The bytes of their events.
    pub(crate) events_bytes: u64,
    /// The bytes of their sightings.
    pub(crate) sightings_bytes: u64,
    /// The oldest three.
    pub(crate) oldest: Vec<MonthBytes>,
    /// The month that `prune --before` takes to drop those of `oldest`; null with none.
    pub(crate) before: Option<String>,
}

impl Months {
    fn of(row: &MonthsRow) -> Months {
        // `before 2020` is one partition: the first month that `prune` takes ends it.
        let before = row.oldest.last().map(|m| {
            Month::parse(&m.month).map_or_else(|_| "2020-01".to_owned(), |m| m.next().to_string())
        });
        Months {
            count: row.count,
            events_bytes: row.events_bytes,
            sightings_bytes: row.sightings_bytes,
            oldest: row.oldest.clone(),
            before,
        }
    }
}

/// The documents of the parts, from the view of the first screen. `Err`: the part draws the row of the governor, and
/// the first one is on its way.
pub(crate) trait Parts {
    fn collect_part(&self) -> Result<CollectDoc, ReadError>;
    fn history_part(&self) -> Result<HistoryDoc, ReadError>;
    fn disk_part(&self, min: DiskFreeMin) -> Result<DiskDoc, ReadError>;
    fn backup_part(&self) -> BackupDoc;
}

/// `asks` of `HistoryDoc` and of `CollectDoc`.
fn asks(v: &View) -> bool {
    let since = v.collect.as_ref().map(|c| c.history.since.as_str());
    v.limits.asks_history && since != Some("none")
}

impl Parts for View {
    fn collect_part(&self) -> Result<CollectDoc, ReadError> {
        let g = self.row()?;
        Ok(CollectDoc {
            format: CollectFormat::V1,
            ok: true,
            as_of_ms: self.doc.as_of_ms,
            verdict: self.doc.verdict.clone(),
            alerts: Fires::of(&self.doc, Part::Collect),
            governor_tick_ms: g.at_ms,
            collects: self.doc.collects,
            collect: self.doc.roles.collect.clone(),
            asks: asks(self),
            stages: self.collect.as_ref().map(|c| c.stages.clone()),
            epoch: self.epoch,
            lag: self.doc.lag,
            history_chain_share: g.chain,
            history_epoch_s: Lane::Bulk.epoch().as_secs_f64(),
            memory: self.doc.memory,
            credit_bytes: g.credit,
            limits: StageLimits {
                bandwidth_bytes_per_s: self.limits.bandwidth,
                new_connections_per_s: self.limits.new_connections_per_second.into(),
                wanted_max: g.wanted_max,
            },
            network: self.doc.network,
            sizes: self.collect.as_ref().map(|c| c.sizes),
        })
    }

    fn history_part(&self) -> Result<HistoryDoc, ReadError> {
        let g = self.row()?;
        let c = self.collect.as_ref();
        let transfer = self
            .transfer
            .zip(self.limits.transfer_per_month)
            .map(|(count, cap)| (count, cap, instant(self.doc.as_of_ms)))
            .map(|(count, cap, at)| DayTransfer {
                today_bytes: count.history_today,
                quota_bytes: count.quota(cap),
                come_bytes: count.come(cap, at),
                month_bytes: count.used,
                cap_bytes: cap,
                goes_on_ms: count
                    .goes_on(cap, at)
                    .and_then(|s| i64::try_from(s * 1_000).ok()),
            });
        let past = [
            (Input::Parts, above(g.parts, PARTS_HOT)),
            (Input::Merges, merges_behind(g.parts, g.merges)),
            (Input::Chain, above(g.chain, CHAIN_HOT)),
            (Input::Delayed, g.delayed.is_some_and(|d| d > 0)),
            (Input::Wanted, wanted_full(g.wanted, g.wanted_max)),
            (Input::Disk, g.guard != "none"),
            (Input::Cold, self.inputs().is_some_and(|i| i.cold_holds)),
            (Input::Memory, c.is_some_and(|c| c.history.memory_hold)),
            (
                Input::Transfer,
                transfer.is_some_and(|t| t.today_bytes >= t.come_bytes),
            ),
        ];
        Ok(HistoryDoc {
            format: HistoryFormat::V1,
            ok: true,
            as_of_ms: self.doc.as_of_ms,
            verdict: self.doc.verdict.clone(),
            governor_tick_ms: g.at_ms,
            collects: self.doc.collects,
            collect: self.doc.roles.collect.clone(),
            since: c.map(|c| c.history.since.clone()),
            asks: asks(self),
            months: c.map(|c| c.history.months),
            months_done: c.map(|c| c.history.months_done),
            memory_bytes: c.map(|c| c.memory.used_bytes),
            memory_limit_bytes: c.map(|c| c.memory.limit_bytes),
            credit_bytes: g.credit,
            credit_cap_bytes: g.cap,
            credit_zero_since_ms: g.credit_zero_since_ms,
            bandwidth_bytes_per_s: self.limits.bandwidth,
            network_broken: self.doc.network.and_then(|n| n.broken),
            reason: g.reason.clone(),
            held_by: past
                .into_iter()
                .filter_map(|(input, past)| past.then_some(input))
                .collect(),
            parts_max: g.parts.map(whole),
            most_parts: g.most_parts.clone(),
            merge_pool_share: g.merges,
            chain_share: g.chain,
            epoch_s: Lane::Bulk.epoch().as_secs_f64(),
            delayed_inserts: g.delayed,
            wanted: g.wanted,
            wanted_max: g.wanted_max,
            disk_free_bytes: g.disk.free,
            history_guard_bytes: g.guards().history,
            connections: c.map(|c| c.stages.sockets.history),
            connections_max: c.map(|c| c.sizes.history_connections),
            cold_bytes: c.map(|c| c.stages.writer.cold_bytes),
            cold_quota_bytes: c.map(|c| c.sizes.cold_quota_bytes),
            transfer,
        })
    }

    /// `min`: `disk_free_min` of the file, which the row does not hold.
    fn disk_part(&self, min: DiskFreeMin) -> Result<DiskDoc, ReadError> {
        let g = self.row()?;
        let guards = g.guards();
        let disk = guards.status(g.tables_bytes, g.disk, self.growth_per_day);
        Ok(DiskDoc {
            format: DiskFormat::V1,
            ok: true,
            bigbrotr: self.doc.bigbrotr.clone(),
            as_of_ms: self.doc.as_of_ms,
            verdict: self.doc.verdict.clone(),
            alerts: Fires::of(&self.doc, Part::Disk),
            governor_tick_ms: g.at_ms,
            free_ms: g.disk_ms,
            collects: self.doc.collects,
            collect: self.doc.roles.collect.clone(),
            used_bytes: disk.used_bytes,
            free_bytes: disk.free_bytes,
            volume_bytes: disk.volume_bytes,
            other_bytes: disk
                .volume_bytes
                .saturating_sub(disk.free_bytes)
                .saturating_sub(disk.used_bytes),
            growth_bytes_per_day: self.growth_per_day,
            days_to_history_guard: disk.days_to_history_guard,
            disk_free_min: FreeMin {
                setting: match min {
                    DiskFreeMin::Auto => "auto".to_owned(),
                    DiskFreeMin::Bytes(b) => size::text(b),
                    DiskFreeMin::Percent(p) => format!("{p}%"),
                },
                bytes: guards.refuse,
                largest_partition: g.largest_partition.clone(),
            },
            alert_bytes: guards.alert,
            history_guard_bytes: guards.history,
            collection_guard_bytes: guards.collection,
            refuse_bytes: guards.refuse,
            refusal_off: g.refusal_off && disk.free_bytes < guards.refuse,
            guard: g.guard.clone(),
            months: g.months.as_ref().map(Months::of),
            tables: g.tables.as_ref().map(|tables| {
                let tables = tables.iter();
                let of = |(table, rows, bytes): &(String, u64, u64)| TableUse {
                    table: table.clone(),
                    rows: *rows,
                    bytes: *bytes,
                };
                tables.map(of).collect()
            }),
        })
    }

    fn backup_part(&self) -> BackupDoc {
        BackupDoc::of(self)
    }
}
