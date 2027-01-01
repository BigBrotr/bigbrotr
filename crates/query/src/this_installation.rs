//! This installation: what it says of itself (`bigbrotr.meta`), how it is (`bigbrotr.status`), what its file sets, and the
//! faults that its readings met, as one answer. PostgreSQL has most of it, so the page stays while ClickHouse is away.

use bigbrotr_core::doc::{
    AccessMode, CallerLimits, CollectionOf, CollectionRole, LevelRule, MetaDoc, Sought, StatusDoc,
};
use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::installation as place;
use bigbrotr_pages::list::List;
use bigbrotr_pages::overview::ReadingBack;
use bigbrotr_pages::page::Step;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{Count, Counts, Course, Moved, OverTime};
use bigbrotr_pages::things::Names;
use bigbrotr_store::lookup;
use serde_json::Value;

use crate::config::ConfigDoc;
use crate::coverage::{By, CoverageFilter};
use crate::installation::Installation;
use crate::reader::{Reader, whole};
use crate::relay::{not_valid, standing::seconds};
use crate::{Budget, Query, ReadError};

const DAY_MS: u64 = 86_400_000;
/// So many excluded relays stand on the page.
const EXCLUDED: usize = 50;
/// The months of the share that was read.
const MONTHS: u16 = 24;

impl Query {
    /// What `from` is and how it is. `is_operator`: with what only the operator sees.
    pub async fn this_installation(
        &self,
        from: &Installation,
        is_operator: bool,
        limits: CallerLimits,
        budget: Budget,
    ) -> Result<place::Installation, ReadError> {
        let status = from.status().await?;
        let config = from.config().await?;
        let meta = self.meta(&from.about, limits, budget).await?;
        let db = Reader::new(self, Sought::Relay, budget);
        let excluded = db.part(|db| db.registry(lookup::excluded(&self.store)));
        let excluded = excluded.await;
        let excluded: Option<Vec<String>> =
            excluded.map(|urls| urls.iter().map(|url| self.shown(url)).collect());

        let mut answer = of(&status, &meta, &config, excluded.as_deref());
        answer.operator = is_operator.then(|| operator(&status, &config));
        if !answer.record_answers {
            return Ok(answer);
        }
        let night = db.part(Reader::night).await.flatten();
        answer.counted_to = night.map(|night| night.to());
        answer.not_valid = db.part(|db| db.rejected(status.as_of_ms)).await;
        answer.work.checks_in_24_hours = db.part(|db| db.checks_in_a_day(status.as_of_ms)).await;
        let every = CoverageFilter::default();
        let read = db.part(|_| self.coverage(By::Month, &every, MONTHS, None, budget));
        answer.read_by_month = read.await.and_then(|read| by_month(read.items));
        Ok(answer)
    }
}

impl Reader<'_> {
    /// The events that relays gave and that are not valid, in the last day.
    async fn rejected(self, now_ms: i64) -> Result<Counts, ReadError> {
        let sql = format!(
            "SELECT reason, toUInt64(sum(n)) AS events FROM bigbrotr.readings FINAL \
             ARRAY JOIN mapKeys(events_rejected) AS reason, mapValues(events_rejected) AS n \
             WHERE ended_at >= fromUnixTimestamp64Milli(toInt64({now_ms} - {DAY_MS})) GROUP BY reason"
        );
        let all: Vec<(String, u64)> = self.rows("events that are not valid", &sql).await?;
        Ok(not_valid(&all))
    }

    /// The checks of the last day: each connection to a relay, and each hour in which one was heard.
    async fn checks_in_a_day(self, now_ms: i64) -> Result<u64, ReadError> {
        let sql = format!(
            "SELECT uniqExact(relay_url_id, at, opened_for) FROM bigbrotr.relay_checks \
             WHERE at >= fromUnixTimestamp64Milli(toInt64({now_ms} - {DAY_MS}))"
        );
        let all: Vec<u64> = self.rows("checks of a day", &sql).await?;
        Ok(all.into_iter().sum())
    }
}

/// What needs no statement of its own.
fn of(
    status: &StatusDoc,
    meta: &MetaDoc,
    config: &ConfigDoc,
    excluded: Option<&[String]>,
) -> place::Installation {
    let now = seconds(status.as_of_ms);
    let first = meta.collect.as_ref().and_then(|periods| periods.first());
    place::Installation {
        as_of: now,
        name: meta.identity.name.clone(),
        contact: meta.identity.contact.clone(),
        since: first
            .map(|period| seconds(period.from_ms))
            .or(since(status)),
        version: match &meta.software.commit {
            Some(commit) => format!("{} ({commit})", meta.software.version),
            None => meta.software.version.clone(),
        },
        public: meta.access_mode == AccessMode::Public,
        // ClickHouse alone has the periods
        record_answers: meta.collect.is_some(),
        names: Names::new(),
        // none came yet: that is 0 and not unknown
        events: status.stored.unwrap_or(0),
        copies: status.sightings.count,
        newest_ms: None,
        counted_to: None,
        looks_at: looks_at(status, meta, config, excluded),
        reading: None,
        found_by_day: None,
        read_by_month: None,
        no_data: None,
        not_valid: None,
        relay: None,
        signs: Vec::new(),
        work: work(status, now),
        backup: status.backup.as_ref().and_then(backup),
        machine: None,
        disk: status.disk.as_ref().map(disk),
        room: None,
        errors: None,
        operator: None,
    }
}

fn looks_at(
    status: &StatusDoc,
    meta: &MetaDoc,
    config: &ConfigDoc,
    excluded: Option<&[String]>,
) -> place::LooksAt {
    let relays = status.roles.collect.as_ref().map(|collect| collect.relays);
    let of = |n: fn(&bigbrotr_core::doc::CollectRelays) -> u64| relays.as_ref().map_or(0, n);
    let period = meta.collect.as_ref().and_then(|periods| periods.last());
    let since = period.and_then(|period| Date::parse_day(&period.since));
    let does_collect = meta.collection.roles.contains(&CollectionRole::Collect);
    place::LooksAt {
        relays: of(|relays| relays.collected()),
        live: of(|relays| relays.live.into()),
        with_events: of(|relays| relays.history.into()),
        read_to_first: of(|relays| relays.history_done.into()),
        finds_relays: does_collect && meta.collection.scope == CollectionOf::Registry,
        relays_from_file: meta.collection.relays.unwrap_or(0),
        excluded: List {
            approximate: false,
            total: excluded.map(|all| whole(all.len())),
            first: 1,
            rows: excluded
                .iter()
                .copied()
                .flatten()
                .take(EXCLUDED)
                .cloned()
                .collect(),
            next: None,
        },
        reads_back_to: since
            .and_then(|day| u64::try_from(day.days()).ok())
            .map(|n| n * 86_400),
        kept_shorter: kept(
            period.map(|period| &period.levels),
            value(config, "keep.events"),
        ),
        auth_at_relays: value(config, "collect.log_in") == Some(&Value::Bool(true)),
        memory_limit: Some(config.loaded.memory.memory_bytes),
        traffic_limit_a_month: status.traffic.as_ref().map(|traffic| traffic.cap_bytes),
    }
}

/// The value of a key of the file.
fn value<'c>(config: &'c ConfigDoc, key: &str) -> Option<&'c Value> {
    let found = config.loaded.values.iter().find(|one| one.key == key);
    found.map(|one| &one.value)
}

/// What is not kept whole and for all time: `kind 7 without its text`, `all events for 18 months`.
fn kept(
    levels: Option<&std::collections::BTreeMap<String, LevelRule>>,
    keep: Option<&Value>,
) -> Vec<String> {
    let rule = |(of, rule): (&String, &LevelRule)| {
        let of = match of.as_str() {
            "default" => "all other kinds".to_owned(),
            "content_max" => {
                return match rule {
                    LevelRule::Bytes(_) => Some(format!("no text above {rule}")),
                    LevelRule::Level(_) => None,
                };
            }
            of if of.starts_with(|c: char| c.is_ascii_digit()) => format!("kind {of}"),
            class => format!("{class} kinds"),
        };
        let LevelRule::Level(level) = rule else {
            return None;
        };
        Some(match level.as_str() {
            "lean" => format!("{of} without the text"),
            "meta" => format!("{of} without text, tags and signature"),
            "skip" => format!("{of} not at all"),
            _ => return None,
        })
    };
    let rules = levels.into_iter().flatten().filter_map(rule);
    let keep = keep.and_then(Value::as_str).filter(|keep| *keep != "all");
    let keep = keep.map(|keep| match keep.strip_suffix("mo") {
        Some(months) => format!("the last {months} months"),
        None if keep == "new" => "only what is new since its start".to_owned(),
        None if keep.ends_with('B') => format!("the newest months, in {keep}"),
        None => format!("what is written since {keep}"),
    });
    keep.into_iter().chain(rules).collect()
}

/// The first epoch of this record.
pub(crate) fn since(status: &StatusDoc) -> Option<u64> {
    status.seen.as_ref().map(|seen| seconds(seen.since_ms))
}

/// `None` when each relay is read to its first event.
pub(crate) fn reading_back(status: &StatusDoc) -> Option<ReadingBack> {
    let collect = status.roles.collect.as_ref()?;
    let (done, all) = (collect.relays.history_done, collect.relays.history);
    (done < all).then(|| ReadingBack {
        done: num::float(done.into()) / num::float(all.into()),
        left_ms: collect
            .history
            .days_left
            .map(|days| u64::from(days) * DAY_MS),
    })
}

fn work(status: &StatusDoc, now: u64) -> place::Work {
    let collect = status.roles.collect.as_ref();
    let roles = &status.roles;
    let parts = [
        collect.map(|role| ("collect", role.state, role.heartbeat_age_s)),
        roles
            .census
            .as_ref()
            .map(|role| ("census", role.state, role.heartbeat_age_s)),
        roles
            .serve
            .as_ref()
            .map(|role| ("serve", role.state, role.heartbeat_age_s)),
        roles
            .maintain
            .as_ref()
            .map(|role| ("maintain", role.state, role.heartbeat_age_s)),
    ];
    let parts = parts.into_iter().flatten();
    place::Work {
        behind_ms: status.lag.live_p95_s.map(|s| num::whole(s * 1000.0)),
        reading_back: reading_back(status),
        checks_in_24_hours: None,
        counted_at: None,
        counted_in_ms: None,
        parts: parts
            .map(|(name, state, age)| place::Running {
                name: name.to_owned(),
                is_well: state.runs(),
                last_at: now.saturating_sub(age),
            })
            .collect(),
    }
}

/// `None` with no target: there is no backup to speak of, and the operator has it under "To do".
fn backup(backup: &bigbrotr_core::doc::BackupStatus) -> Option<place::Backup> {
    let target = backup.target.as_deref()?;
    Some(place::Backup {
        last_at: backup.last_ok_ms.map(seconds),
        goes_to: None,
        size: None,
        outside_this_machine: target != "file",
        target: None,
    })
}

/// The growth is known by the days until history stops for want of room.
fn disk(disk: &bigbrotr_core::doc::Disk) -> place::Disk {
    let room = disk.free_bytes.saturating_sub(disk.history_guard_bytes);
    let days = disk.days_to_history_guard.filter(|days| *days > 0);
    let a_day = days.map(|days| room / u64::from(days)).filter(|n| *n > 0);
    place::Disk {
        free: disk.free_bytes,
        total: disk.volume_bytes,
        growth_a_month: a_day.map(|n| n * 30),
        full_in_ms: a_day.map(|n| (disk.free_bytes / n).saturating_mul(DAY_MS)),
        reading_stops_at: disk.history_guard_bytes,
        collecting_stops_at: disk.collection_guard_bytes,
    }
}

/// The share of the relays whose events of a month were read; the newest month comes last.
fn by_month(items: bigbrotr_core::doc::CoverageItems) -> Option<OverTime> {
    let bigbrotr_core::doc::CoverageItems::Months(mut months) = items else {
        return None;
    };
    months.reverse();
    let start = Date::parse_month(&months.first()?.month)?;
    let share = |month: &bigbrotr_core::doc::MonthRelays| {
        (month.relays_collected > 0)
            .then(|| num::float(month.relays_covered) / num::float(month.relays_collected))
    };
    let values: Vec<Option<f64>> = months.iter().map(share).collect();
    Some(OverTime {
        start,
        step: Step::Month,
        open: true,
        counts: vec![Course {
            count: Count::of(Unit::Share, "read", "Read"),
            now: values.last().copied().flatten().map(|now| Moved {
                now,
                before: values.iter().rev().nth(1).copied().flatten(),
            }),
            values,
        }],
        read_from: None,
    })
}

fn operator(status: &StatusDoc, config: &ConfigDoc) -> place::Operator {
    let alerts = [&status.alerts, &status.warnings]
        .into_iter()
        .flatten()
        .flatten();
    let mut to_do: Vec<place::ToDo> = alerts
        .map(|alert| place::ToDo {
            title: alert.name.clone(),
            words: alert.value.clone(),
            since: Some(seconds(alert.since_ms)),
            commands: alert.fix.clone(),
        })
        .collect();
    to_do.extend(status.setup.iter().flatten().map(|gap| {
        let (title, words) = missing(gap.id);
        place::ToDo {
            title: title.to_owned(),
            words: words.to_owned(),
            since: None,
            commands: gap.fix.clone(),
        }
    }));
    place::Operator {
        to_do,
        readers: None,
        tokens: List {
            approximate: false,
            total: Some(0),
            first: 1,
            rows: Vec::new(),
            next: None,
        },
        settings: settings(config),
    }
}

/// A part of the installation that is not set up.
fn missing(part: bigbrotr_core::doc::SetupId) -> (&'static str, &'static str) {
    use bigbrotr_core::doc::SetupId;
    match part {
        SetupId::Backup => ("No backup", "The record is only on this machine."),
        SetupId::Notify => (
            "No message to you",
            "A fault tells nobody: no address for it is set.",
        ),
        SetupId::Heartbeat => (
            "No sign of life outside",
            "When the whole machine stops, nothing says so.",
        ),
        SetupId::Ranking => (
            "No ranking",
            "Pubkeys have no rank: no start pubkey is set.",
        ),
    }
}

/// The file as TOML, each key under its table, and a key that is not set left out.
fn settings(config: &ConfigDoc) -> String {
    let mut out = String::new();
    let mut table = "";
    let keys = config.loaded.values.iter();
    // a key before the first table belongs to none
    let (alone, in_tables): (Vec<_>, Vec<_>) = keys
        .filter(|one| !one.value.is_null())
        .partition(|one| !one.key.contains('.'));
    for one in alone.into_iter().chain(in_tables) {
        let (of, key) = one.key.rsplit_once('.').unwrap_or(("", &one.key));
        if of != table {
            out.push_str(&format!("\n[{of}]\n"));
            table = of;
        }
        out.push_str(&format!("{key} = {}\n", toml(&one.value)));
    }
    out.trim_start().to_owned()
}

fn toml(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let fields = fields
                .iter()
                .map(|(key, value)| format!("{} = {}", Value::from(key.as_str()), toml(value)));
            format!("{{ {} }}", fields.collect::<Vec<_>>().join(", "))
        }
        Value::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(toml).collect::<Vec<_>>().join(", ")
            )
        }
        one => one.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    #[test]
    fn what_is_kept_shorter_is_said_in_words() {
        let level = |level: &str| LevelRule::Level(level.to_owned());
        let levels = BTreeMap::from([
            ("default".to_owned(), level("full")),
            ("7".to_owned(), level("lean")),
            ("1059".to_owned(), level("meta")),
            ("ephemeral".to_owned(), level("skip")),
            ("content_max".to_owned(), LevelRule::Bytes(65_536)),
        ]);
        assert_eq!(
            kept(Some(&levels), Some(&json!("18 months"))),
            [
                "the last 18 months",
                "kind 1059 without text, tags and signature",
                "kind 7 without the text",
                "no text above 65,536 bytes",
                "ephemeral kinds not at all",
            ]
        );
        assert_eq!(kept(None, Some(&json!("off"))), Vec::<String>::new());
        assert_eq!(
            kept(None, Some(&json!("360GB"))),
            ["the newest months, in 360GB"]
        );
    }

    #[test]
    fn the_disk_says_when_it_is_full() {
        let of = |days| {
            disk(&bigbrotr_core::doc::Disk {
                used_bytes: 400,
                free_bytes: 600,
                volume_bytes: 1_000,
                refuse_bytes: 60,
                collection_guard_bytes: 80,
                history_guard_bytes: 100,
                days_to_history_guard: days,
            })
        };
        let known = of(Some(50));
        assert_eq!(
            (known.growth_a_month, known.full_in_ms),
            (Some(300), Some(60 * DAY_MS))
        );
        for unknown in [None, Some(0)] {
            assert_eq!(
                (of(unknown).growth_a_month, of(unknown).full_in_ms),
                (None, None)
            );
        }
    }

    #[test]
    fn a_value_is_written_as_toml() {
        for (value, text) in [
            (json!("16GB"), "\"16GB\""),
            (json!(["clearnet", "tor"]), "[\"clearnet\", \"tor\"]"),
            (json!({"default": "full"}), "{ \"default\" = \"full\" }"),
            (json!(true), "true"),
        ] {
            assert_eq!(toml(&value), text);
        }
    }
}
