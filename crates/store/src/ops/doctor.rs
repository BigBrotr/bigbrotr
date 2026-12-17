//! `bigbrotr doctor` at v0.1: the engines, the schema, the data counts, the six record invariants computed directly
//! on the record, and the free disk; then one finding per problem and their count (docs/spec/cli.md#doctor). It
//! writes nothing. The stored per-day invariants, `--full` and the later sections start at v0.3.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::prune::Run;
use super::{Marks, PER_PARTITION, gigabytes, thousands};
use crate::migrations::{self, Mode, Step};
use crate::pg::rows::epoch_journal::{self, Journal};
use crate::{Engine, Error, Store, ch_error, disk, pg_error};

/// `bigbrotr.doctor/1`, settled at v0.1: its committed schema is `crates/store/schemas/doctor-1.json`. A section of a
/// later stage is absent, never `null`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct DoctorDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: DoctorFormat,
    /// No finding is a problem.
    pub ok: bool,
    pub engines: Engines,
    pub schema: Schemas,
    /// `null` while a migration is pending: the record tables may not exist yet.
    pub data: Option<Data>,
    /// `null` while a migration is pending.
    pub invariants: Option<Invariants>,
    pub disk: DiskFree,
    /// The `prune` or `keep` action that is `running` in `prune_log`; absent when none is (v0.3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prune: Option<PruneInProgress>,
    /// One finding per problem or warning, with the commands to go on.
    pub findings: Vec<Finding>,
    pub summary: Summary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum DoctorFormat {
    #[serde(rename = "bigbrotr.doctor/1")]
    V1,
}

/// A doctor that runs has reached both engines: an engine that does not answer is exit 1 before any document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Engines {
    pub clickhouse: EngineState,
    pub postgres: EngineState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EngineState {
    pub reachable: bool,
    /// The version that the server reports, `26.8.1.1` or `18.1`.
    pub version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Schemas {
    pub clickhouse: SchemaState,
    pub postgres: SchemaState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SchemaState {
    /// The last migration that the ledger holds; 0 for none.
    pub applied: u32,
    /// The last migration that this binary knows.
    pub expected: u32,
    /// Every ledger row names a file of this binary with its SHA-256. A ledger that differs is exit 2 before any
    /// document, as in every command (docs/spec/data.md#migrations).
    pub hashes_match: bool,
}

/// Exact counts of the record (docs/spec/data.md#exact-counts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Data {
    pub events: u64,
    /// Sighting rows after the merge: one per event, relay, method and source.
    pub sightings: u64,
    pub relays_with_sightings: u64,
    /// The oldest `first_seen` of a sighting, RFC 3339; `null` with no sighting.
    pub first_seen_min: Option<String>,
    pub first_seen_max: Option<String>,
    /// `first_seen_max` − `first_seen_min` in whole seconds; `null` with no sighting.
    pub span_s: Option<u64>,
}

/// The six invariants of docs/spec/data.md#write-chain; each counts the rows that break it and must be 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Invariants {
    /// Event keys `(created_at, id)` of `sightings` with no row in `events`.
    pub sightings_without_event: u64,
    /// Event keys of `events` with no row in `sightings`. Provenance is `all` at v0.1: the key `provenance` starts at
    /// v0.3, and with it the periods this check leaves out. From v0.2 a key that an `epoch_journal` row holds after
    /// the writer of collect has stopped is not counted: a warning names its epoch (`epoch-cut`).
    pub events_without_sighting: u64,
    /// Final `sessions` rows whose `ended` is after W, the `w` of the newest `batch` row of collect: a claim of
    /// coverage that no acknowledged epoch holds.
    pub sessions_beyond_data: u64,
    /// Cursors that claim progress the record does not hold: a live cursor after W, or a history cursor that no
    /// closed `req` or `neg` session of its relay reaches (`t_from` at or below it, docs/spec/collect.md#start-stop-crash).
    pub cursors_beyond_acknowledged: u64,
    /// Relays that a `sightings` or `sessions` row cites with no copy in the ClickHouse table `relays`.
    pub relays_missing_in_clickhouse: u64,
    /// PostgreSQL sequences whose next value gives an id that ClickHouse already holds: `relay` against
    /// `relays.id`, `session_id` (blocks of 1,000) against `sessions.id`.
    pub identity_sequences_behind_data: u64,
}

/// An action of `prune_log` that stopped in the middle or runs now (docs/spec/data.md#prune-restart). While it is
/// there, `sightings_without_event` and `events_without_sighting` keep their values and count as no problem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PruneInProgress {
    /// The `prune_log` id.
    pub id: u64,
    /// The form, `months` at v0.3.
    pub what: String,
    /// The months of the action, `YYYYMM`; 0 is every `created_at` before 2020.
    pub months: Vec<u32>,
    /// The last step finished, 0 to 3.
    pub step: u8,
}

/// The disk of the record (docs/spec/flow.md#disk). The thresholds need `disk_free_min` of the configuration file,
/// which a database command does not read at v0.1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, JsonSchema)]
pub struct DiskFree {
    pub free_bytes: u64,
    pub free_ratio: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Finding {
    /// The key of this document that the finding is about, as a path: `invariants.sessions_beyond_data`.
    pub key: String,
    pub severity: Severity,
    /// What was found, with the number.
    pub detail: String,
    /// The ways forward, the most likely first. None deletes data.
    pub fix: Vec<String>,
}

/// An open enum: `warning` joins it with the first warning (v0.2, `epoch-cut`). A warning is exit 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Problem,
    Warning,
}

/// The checks of this run: each engine, each schema and, when measured, each invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Summary {
    pub ok: u32,
    pub warn: u32,
    pub fail: u32,
}

/// The two invariants that a prune between its steps raises, and that doctor does not count while it runs.
const PRUNE_INVARIANTS: [&str; 2] = ["sightings_without_event", "events_without_sighting"];

/// The fix of the three invariants that `reconcile` repairs (docs/spec/cli.md#doctor); `RECONCILE_AGAIN` follows it.
pub const RECONCILE: &str = "bigbrotr reconcile: repairs this from the record and deletes nothing; then bigbrotr doctor shows 0";
const RECONCILE_AGAIN: &str =
    "if it comes back after reconcile, open an issue and attach: bigbrotr doctor --json";
/// The fix of an invariant that no command repairs: the record lost rows that it acknowledged.
const REPORT: &str = "open an issue and attach: bigbrotr doctor --json";

pub(crate) async fn run(store: &Store) -> Result<DoctorDoc, Error> {
    check(store, ACK_WAIT).await
}

/// `doctor` with `wait` in place of `ACK_WAIT`: a test takes the bound away, or reaches it, with no wall clock.
#[cfg(feature = "testkit")]
pub async fn run_waiting(store: &Store, wait: Duration) -> Result<DoctorDoc, Error> {
    check(store, wait).await
}

async fn check(store: &Store, wait: Duration) -> Result<DoctorDoc, Error> {
    let engines = engines(store).await?;
    let pending = migrations::migrate(store, Mode::Check).await?;
    let schema = Schemas::of(&pending);
    let (data, invariants, prune) = if pending.is_empty() {
        // The row is read before and after the counts: an action that ran at any time during them leaves the two
        // invariants that it raises uncounted.
        let before = Run::running(store).await?.into_iter().next();
        let data = data(store).await?;
        let (invariants, cuts) = invariants(store, wait).await?;
        let after = Run::running(store).await?.into_iter().next();
        (Some(data), Some((invariants, cuts)), after.or(before))
    } else {
        (None, None, None)
    };
    let (invariants, cuts) = invariants.unzip();
    let volume = disk::volume(store).await?;
    Ok(DoctorDoc::new(
        engines,
        schema,
        data,
        invariants,
        DiskFree {
            free_bytes: volume.free,
            free_ratio: volume.free_ratio(),
        },
        prune,
        &cuts.unwrap_or_default(),
    ))
}

impl DoctorDoc {
    fn new(
        engines: Engines,
        schema: Schemas,
        data: Option<Data>,
        invariants: Option<Invariants>,
        disk: DiskFree,
        running: Option<Run>,
        cuts: &[Cut],
    ) -> DoctorDoc {
        let mut findings = schema.findings();
        let mut checks = 4;
        let mut warn = 0;
        if let Some(run) = &running {
            findings.push(Finding {
                key: "prune".to_owned(),
                severity: Severity::Warning,
                detail: run.progress(),
                fix: vec![
                    "the next start of maintain finishes it; bigbrotr prune finishes it before its own action"
                        .to_owned(),
                ],
            });
            warn += 1;
        }
        if let Some(inv) = &invariants {
            checks += 6;
            for (key, n) in inv.list() {
                // A prune removes the rows that point to an event before the event: between its steps the two
                // invariants of the write chain can be above 0 (docs/spec/data.md#prune-restart).
                let by_prune = running.is_some() && PRUNE_INVARIANTS.contains(&key);
                if n > 0 && !by_prune {
                    findings.push(invariant_finding(key, n));
                }
            }
        }
        for cut in cuts {
            findings.push(cut.finding());
            warn += 1;
        }
        let fail = u32::try_from(
            findings
                .iter()
                .filter(|f| f.severity == Severity::Problem)
                .count(),
        )
        .unwrap_or(u32::MAX);
        DoctorDoc {
            format: DoctorFormat::V1,
            ok: fail == 0,
            engines,
            schema,
            data,
            invariants,
            disk,
            prune: running.map(|r| PruneInProgress {
                id: r.id,
                what: "months".to_owned(),
                months: r.months,
                step: r.step,
            }),
            findings,
            summary: Summary {
                ok: checks - fail.min(checks),
                warn,
                fail,
            },
        }
    }

    /// The text for people, from this document and the marks alone (docs/spec/cli.md#rules).
    pub fn render(&self, marks: Marks) -> String {
        let mark = |good: bool| marks.of(good);
        let mut s = String::new();
        let e = &self.engines;
        let _ = writeln!(
            s,
            "engines     clickhouse {} {} · postgres {} {}",
            e.clickhouse.version,
            mark(e.clickhouse.reachable),
            e.postgres.version,
            mark(e.postgres.reachable)
        );
        let (ch, pg) = (self.schema.clickhouse, self.schema.postgres);
        let _ = writeln!(
            s,
            "schema      clickhouse {:04} {} · postgres {:04} {} · hashes match {}",
            ch.applied,
            mark(ch.applied == ch.expected),
            pg.applied,
            mark(pg.applied == pg.expected),
            mark(ch.hashes_match && pg.hashes_match)
        );
        if let Some(d) = &self.data {
            let _ = write!(
                s,
                "data        events {} · sightings {} · relays with sightings {}",
                thousands(d.events),
                thousands(d.sightings),
                thousands(d.relays_with_sightings)
            );
            if let (Some(min), Some(max), Some(span)) =
                (&d.first_seen_min, &d.first_seen_max, d.span_s)
            {
                let _ = write!(s, " · first seen {min} to {max} ({} s)", thousands(span));
            }
            s.push('\n');
        }
        if let Some(inv) = &self.invariants {
            for (i, pair) in inv.list().chunks(2).enumerate() {
                let head = if i == 0 { "invariants" } else { "" };
                let words: Vec<String> = pair
                    .iter()
                    .map(|(key, n)| {
                        let word = format!("{} {n}", key.replace('_', " "));
                        if self.prune.is_some() && PRUNE_INVARIANTS.contains(key) {
                            format!("{word} (prune in progress)")
                        } else {
                            format!("{word} {}", mark(*n == 0))
                        }
                    })
                    .collect();
                let _ = writeln!(s, "{head:<11} {}", words.join(" · "));
            }
        }
        let _ = writeln!(
            s,
            "disk        {} free · {:.1} %",
            gigabytes(self.disk.free_bytes),
            self.disk.free_ratio * 100.0
        );
        let _ = writeln!(
            s,
            "{} {} ok · {} warnings · {} problems",
            mark(self.ok),
            self.summary.ok,
            self.summary.warn,
            self.summary.fail
        );
        for f in &self.findings {
            let head = match f.severity {
                Severity::Problem => mark(false),
                Severity::Warning => "warning:",
            };
            let _ = writeln!(s, "{head} {}: {}", f.key, f.detail);
            for fix in &f.fix {
                let _ = writeln!(s, "  {fix}");
            }
        }
        s
    }
}

impl Invariants {
    /// The six keys and values, in the order of the document.
    pub fn list(&self) -> [(&'static str, u64); 6] {
        [
            ("sightings_without_event", self.sightings_without_event),
            ("events_without_sighting", self.events_without_sighting),
            ("sessions_beyond_data", self.sessions_beyond_data),
            (
                "cursors_beyond_acknowledged",
                self.cursors_beyond_acknowledged,
            ),
            (
                "relays_missing_in_clickhouse",
                self.relays_missing_in_clickhouse,
            ),
            (
                "identity_sequences_behind_data",
                self.identity_sequences_behind_data,
            ),
        ]
    }
}

fn invariant_finding(key: &str, n: u64) -> Finding {
    let (detail, fix) = match key {
        "sightings_without_event" => (
            format!(
                "{n} event keys have sightings and no event row: a sighting is never written before its body, so the record lost event rows it acknowledged, or a restore was partial"
            ),
            &[REPORT][..],
        ),
        "events_without_sighting" => (
            format!(
                "{n} events have no sighting: a crash between the events and the sightings step of an epoch leaves a few, and collect fetches them again"
            ),
            &[REPORT][..],
        ),
        "sessions_beyond_data" => (
            format!(
                "{n} closed sessions end after W, the watermark of the last acknowledged epoch: they claim coverage that no acknowledged epoch holds"
            ),
            &[REPORT][..],
        ),
        "cursors_beyond_acknowledged" => (
            format!(
                "{n} cursors claim history the record does not hold: the record lost rows after they were acknowledged, or a restore was partial"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
        "relays_missing_in_clickhouse" => (
            format!(
                "{n} relays are cited by record rows and have no copy in the ClickHouse table relays"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
        _ => (
            format!(
                "{n} PostgreSQL sequences give an id that ClickHouse already holds, so an id can be used twice"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
    };
    Finding {
        key: format!("invariants.{key}"),
        severity: Severity::Problem,
        detail,
        fix: fix.iter().map(|f| (*f).to_owned()).collect(),
    }
}

async fn engines(store: &Store) -> Result<Engines, Error> {
    let clickhouse: String = store
        .clickhouse()
        .query("SELECT version()")
        .fetch_one()
        .await
        .map_err(ch_error("read the version"))?;
    let postgres: String = store
        .postgres()
        .query_one("SHOW server_version", &[])
        .await
        .map_err(pg_error("read the version"))?
        .get(0);
    // `18.1 (Debian 18.1-1.pgdg13+1)`: the version is the first word.
    let postgres = postgres.split_whitespace().next().unwrap_or_default();
    Ok(Engines {
        clickhouse: EngineState {
            reachable: true,
            version: clickhouse,
        },
        postgres: EngineState {
            reachable: true,
            version: postgres.to_owned(),
        },
    })
}

impl Schemas {
    /// The schema of each engine, from the migrations that `migrate` in `Mode::Check` found pending.
    pub(crate) fn of(pending: &[Step]) -> Schemas {
        Schemas {
            clickhouse: schema_state(Engine::ClickHouse, pending),
            postgres: schema_state(Engine::Postgres, pending),
        }
    }

    /// One problem per engine whose schema is behind this binary. `scrub` and `reconcile` give the same and run
    /// nothing (docs/spec/cli.md#short-commands).
    pub(crate) fn findings(&self) -> Vec<Finding> {
        [
            (Engine::ClickHouse, self.clickhouse),
            (Engine::Postgres, self.postgres),
        ]
        .into_iter()
        .filter(|(_, s)| s.applied < s.expected)
        .map(|(engine, s)| Finding {
            key: format!("schema.{engine}"),
            severity: Severity::Problem,
            detail: format!(
                "the {engine} schema is at {:04} and this binary expects {:04}: the record is not checked",
                s.applied, s.expected
            ),
            fix: vec!["bigbrotr migrate".to_owned()],
        })
        .collect()
    }
}

/// `pending` came from a ledger that matched every file, so the hashes match.
fn schema_state(engine: Engine, pending: &[Step]) -> SchemaState {
    let known = migrations::list(engine);
    let applied = known
        .iter()
        .filter(|m| {
            !pending
                .iter()
                .any(|p| p.engine == engine && p.version == m.version)
        })
        .map(|m| m.version)
        .max()
        .unwrap_or(0);
    SchemaState {
        applied,
        expected: known.last().map_or(0, |m| m.version),
        hashes_match: true,
    }
}

async fn data(store: &Store) -> Result<Data, Error> {
    let ch = store.clickhouse();
    let events: u64 = ch
        .query(&format!("SELECT count() FROM events FINAL {PER_PARTITION}"))
        .fetch_one()
        .await
        .map_err(ch_error("count the events"))?;
    type Sightings = (u64, u64, i64, i64, String, String);
    let (sightings, relays, min_ms, max_ms, min, max): Sightings = ch
        .query(&format!(
            "SELECT count(), uniqExact(relay), toUnixTimestamp64Milli(min(first_seen)), \
             toUnixTimestamp64Milli(max(first_seen)), \
             formatDateTime(min(first_seen), '%Y-%m-%dT%H:%i:%SZ', 'UTC'), \
             formatDateTime(max(first_seen), '%Y-%m-%dT%H:%i:%SZ', 'UTC') \
             FROM sightings FINAL {PER_PARTITION}"
        ))
        .fetch_one()
        .await
        .map_err(ch_error("count the sightings"))?;
    let seen = sightings > 0;
    Ok(Data {
        events,
        sightings,
        relays_with_sightings: relays,
        first_seen_min: seen.then_some(min),
        first_seen_max: seen.then_some(max),
        span_s: seen.then(|| u64::try_from((max_ms - min_ms) / 1000).unwrap_or(0)),
    })
}

/// The six invariants, and the epochs that a stopped collect cut after their bodies. `Error::EpochInFlight` when an
/// epoch of collect is still in flight after `wait`: then no count of `events_without_sighting` is true, and none is
/// given.
async fn invariants(store: &Store, wait: Duration) -> Result<(Invariants, Vec<Cut>), Error> {
    let ch = store.clickhouse();
    let count = |sql: &'static str, at: &'static str| async move {
        ch.query(sql).fetch_one::<u64>().await.map_err(ch_error(at))
    };
    // The writer acknowledges the events of an epoch before its sightings, so one read can find the bodies of the
    // epoch in flight with no sighting. A key counts only when a second read, after that epoch is over, finds it
    // too; a sighting is never written before its body, so its second read needs no wait.
    let sightings_first = keys(ch, SIGHTINGS_WITHOUT_EVENT).await?;
    let events_first = keys(ch, EVENTS_WITHOUT_SIGHTING).await?;
    // The journal is read only once the writer has stopped: beside a live collect a row is the epoch in flight, which
    // the wait has seen acknowledged. It is read before the second read of the bodies: a start of collect that
    // completes a row between the two has written its sightings before it deleted the row, so no cut body counts,
    // and a row that the second read finds sighted gives no warning (docs/spec/data.md#write-chain).
    let journal = if !events_first.is_empty() && settle(store, wait).await? == Ended::Stopped {
        epoch_journal::read(store.postgres()).await?
    } else {
        Vec::new()
    };
    let sightings_without_event = len(still(ch, sightings_first, SIGHTINGS_WITHOUT_EVENT)
        .await?
        .len());
    let (events_without_sighting, cuts) = cut(
        &still(ch, events_first, EVENTS_WITHOUT_SIGHTING).await?,
        &journal,
    );
    let relays_missing_in_clickhouse = count(
        "SELECT uniqExact(relay) FROM (SELECT relay FROM sightings UNION ALL SELECT relay FROM sessions) \
         WHERE relay NOT IN (SELECT id FROM relays)",
        "count the relays missing in clickhouse",
    )
    .await?;

    // A writer can commit while doctor reads. It writes the ClickHouse rows of an epoch, then moves W and the
    // cursors in one PostgreSQL transaction, and an id leaves its sequence before its row reaches ClickHouse. So
    // each ClickHouse read that a PostgreSQL value bounds comes before that value, and W, the cursors and the
    // sequences come from one snapshot: an epoch that commits between two reads is never a fault. A session of an
    // epoch whose transaction is still open when W is read counts: that window is one epoch transaction.
    let pg = store.postgres();
    // W only grows: a session after the W of the snapshot below is after this one too.
    let w_before: i64 = pg
        .query_one(&format!("SELECT {W_MS}"), &[])
        .await
        .map_err(pg_error("read W"))?
        .get(0);
    let ended: Vec<i64> = ch
        .query(
            "SELECT toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE status != 'open' AND ended > fromUnixTimestamp64Milli(?)",
        )
        .bind(w_before)
        .fetch_all()
        .await
        .map_err(ch_error("read the sessions after W"))?;
    let (relay_max, session_max): (u32, u64) = ch
        .query("SELECT assumeNotNull((SELECT max(id) FROM relays)), assumeNotNull((SELECT max(id) FROM sessions))")
        .fetch_one()
        .await
        .map_err(ch_error("read the largest ids"))?;

    let progress = Progress::read(store).await?;
    let sessions_beyond_data = ended.iter().filter(|e| **e > progress.w).count();
    // The value n of `session_id` gives the ids 1000 n to 1000 n + 999 (crate::pg::SessionIds).
    let behind = [
        i128::from(progress.relay_next) <= i128::from(relay_max),
        i128::from(progress.session_next) * 1000 <= i128::from(session_max),
    ];

    let invariants = Invariants {
        sightings_without_event,
        events_without_sighting,
        sessions_beyond_data: len(sessions_beyond_data),
        cursors_beyond_acknowledged: cursors_beyond(store, &progress).await?,
        relays_missing_in_clickhouse,
        identity_sequences_behind_data: behind.iter().map(|b| u64::from(*b)).sum(),
    };
    Ok((invariants, cuts))
}

/// A number of items as the document gives it.
fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// An epoch that collect stopped in after its `events` step: its `epoch_journal` row holds the sightings of bodies
/// that have none, and the next start of collect writes them (docs/spec/cli.md#doctor, `epoch-cut`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cut {
    epoch: u64,
    /// The sightings of the row whose body has none, one per id, relay and method, as the start writes them.
    sightings: u64,
}

impl Cut {
    fn finding(self) -> Finding {
        Finding {
            key: "invariants.events_without_sighting".to_owned(),
            severity: Severity::Warning,
            detail: format!(
                "collect stopped in epoch {} after its bodies; its next start writes their {} sightings",
                self.epoch, self.sightings
            ),
            fix: vec!["docker compose start collect".to_owned()],
        }
    }
}

/// The bodies with no sighting that `again` holds and no journal row holds, and per row that holds one of them its
/// cut. A row with no such body gives no cut: its bodies were not written, or they have their sightings. A torn row
/// never reaches here: `epoch_journal::read` refuses it, so no key of it hides a body.
fn cut(again: &HashSet<Key>, journal: &[Journal]) -> (u64, Vec<Cut>) {
    let key = |e: &epoch_journal::Entry| Key {
        created_at: e.created_at,
        id: e.id,
    };
    let journaled: HashSet<Key> = journal
        .iter()
        .flat_map(|r| r.entries.iter().map(key))
        .collect();
    let cuts = journal
        .iter()
        .filter_map(|row| {
            let sightings: HashSet<([u8; 32], u32, i8)> = row
                .entries
                .iter()
                .filter(|e| again.contains(&key(e)))
                .map(|e| (e.id, e.relay, e.method))
                .collect();
            (!sightings.is_empty()).then(|| Cut {
                epoch: row.epoch,
                sightings: len(sightings.len()),
            })
        })
        .collect();
    let held = again.iter().filter(|k| journaled.contains(k)).count();
    (len(again.len() - held), cuts)
}

/// An event key.
#[derive(Debug, PartialEq, Eq, Hash, clickhouse::Row, Deserialize)]
struct Key {
    created_at: u64,
    id: [u8; 32],
}

/// The keys that one step of the write chain holds and the other does not, and what the read is called in an error.
/// The keys stay in this file: doctor prints counts only. The keys of the first read are held in this process, about
/// 50 to 90 B each in the set; the second read streams. A healthy record has none but the epoch in flight and the
/// rows that a crash cut; from v0.3 a check reads one insert day (docs/spec/data.md#write-chain).
const SIGHTINGS_WITHOUT_EVENT: (&str, &str) = (
    "SELECT DISTINCT created_at, id FROM sightings \
     WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events)",
    "read the sightings without event",
);
const EVENTS_WITHOUT_SIGHTING: (&str, &str) = (
    "SELECT DISTINCT created_at, id FROM events \
     WHERE (created_at, id) NOT IN (SELECT created_at, id FROM sightings)",
    "read the events without sighting",
);

/// The longest wait for the epoch in flight. Start value: a chain has no deadline (docs/spec/flow.md#epoch), and the
/// staging host gave a chain of 29 s and an epoch unacknowledged for 169 s; 300 s is above both, and it is the wait
/// of `migrate` for the schema lock (docs/spec/deploy.md#upgrade).
const ACK_WAIT: Duration = Duration::from_secs(300);
const ACK_POLL: Duration = Duration::from_millis(100);
/// The advisory lock of collect, `0x6262636f6c6c6563` (docs/spec/data.md#postgresql), as the two halves that
/// `pg_locks` shows in `classid` and `objid`.
const COLLECT_LOCK: (u32, u32) = (0x6262_636f, 0x6c6c_6563);

async fn keys(
    ch: &clickhouse::Client,
    (sql, at): (&str, &'static str),
) -> Result<HashSet<Key>, Error> {
    Ok(ch
        .query(sql)
        .fetch_all::<Key>()
        .await
        .map_err(ch_error(at))?
        .into_iter()
        .collect())
}

/// The keys of `first` that a read now finds again, each once.
async fn still(
    ch: &clickhouse::Client,
    mut first: HashSet<Key>,
    (sql, at): (&str, &'static str),
) -> Result<HashSet<Key>, Error> {
    let mut found = HashSet::new();
    if first.is_empty() {
        return Ok(found);
    }
    let mut again = ch.query(sql).fetch::<Key>().map_err(ch_error(at))?;
    while let Some(key) = again.next().await.map_err(ch_error(at))? {
        if let Some(key) = first.take(&key) {
            found.insert(key);
        }
    }
    Ok(found)
}

/// How the wait for the epoch in flight ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// Collect acknowledged an epoch after the one that was newest at the call.
    Acknowledged,
    /// The writer of collect has stopped: nothing of it can still land, and what it left is in the record.
    Stopped,
}

/// Waits until the epoch of collect that was in flight at the call is over: a `batch` row of collect newer than the
/// newest at the call, or the writer of collect has stopped: no session holds the collect lock and no insert with a
/// chain id runs (docs/spec/data.md#writer-stopped). Collect writes one epoch at a time and seals one at each epoch
/// length, also an empty one, so the next `batch` row after the call is that epoch's or a later one.
/// `Error::EpochInFlight` when `wait` ends first: a count taken then would hold the bodies of that epoch, and a 0 in
/// its place would hide a real fault. The read of the chain inserts needs the column `query_id` of
/// `system.processes`; its error is the error of the call, never a stopped writer.
pub(super) async fn settle(store: &Store, wait: Duration) -> Result<Ended, Error> {
    let pg = store.postgres();
    let (acked, live) = epoch_state(pg).await?;
    let called = tokio::time::Instant::now();
    let in_flight = |waited: Duration| Error::EpochInFlight {
        after: acked,
        waited_s: waited.as_secs(),
    };
    // A writer that has stopped at the call ends the wait before its bound, so a bound of 0 still gives the count. The
    // read of the processes at the call has the bound of `ACK_WAIT` whatever `wait` is, and its time counts in
    // `wait`: a hung read never hangs the caller.
    if !live
        && tokio::time::timeout(ACK_WAIT, store.chain_inserts_running())
            .await
            .map_err(|_| in_flight(ACK_WAIT))??
            == 0
    {
        return Ok(Ended::Stopped);
    }
    tracing::info!(
        after = acked,
        "waiting for collect to acknowledge the epoch in flight"
    );
    let over = async {
        loop {
            tokio::time::sleep(ACK_POLL).await;
            let (now, live) = epoch_state(pg).await?;
            if now > acked {
                return Ok(Ended::Acknowledged);
            }
            // The lock first: an insert that a start sends after the free lock was read belongs to a live writer,
            // which writes the journal row of its epoch before its bodies.
            if !live && store.chain_inserts_running().await? == 0 {
                return Ok(Ended::Stopped);
            }
        }
    };
    tokio::time::timeout(wait.saturating_sub(called.elapsed()), over)
        .await
        .unwrap_or(Err(in_flight(wait)))
}

/// The newest epoch of collect, 0 before the first, and whether a session holds the collect lock of this database.
async fn epoch_state(pg: &tokio_postgres::Client) -> Result<(i64, bool), Error> {
    let row = pg
        .query_one(
            "SELECT (SELECT coalesce(max(epoch), 0) FROM batch WHERE writer = 'collect'), \
             EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND classid = $1 AND objid = $2)",
            &[&COLLECT_LOCK.0, &COLLECT_LOCK.1],
        )
        .await
        .map_err(pg_error("read the newest epoch and the collect lock"))?;
    Ok((row.get(0), row.get(1)))
}

/// W of collect in milliseconds, 0 before the first epoch.
const W_MS: &str =
    "coalesce((extract(epoch FROM max(w)) * 1000)::bigint, 0) FROM batch WHERE writer = 'collect'";

/// W, the cursors and the next value of each id sequence, from one PostgreSQL statement and so one snapshot.
struct Progress {
    w: i64,
    relay_next: i64,
    session_next: i64,
    /// `(relay, stream, pos)`; a cursor with no position claims nothing and is left out.
    cursors: Vec<(i32, String, i64)>,
}

impl Progress {
    async fn read(store: &Store) -> Result<Progress, Error> {
        // One row with null cursor columns when there is no cursor.
        let rows = store
            .postgres()
            .query(
                &format!(
                    "SELECT (SELECT {W_MS}), \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM relay_id_seq), \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM session_id), \
                     c.relay, c.stream, c.pos FROM (SELECT) one LEFT JOIN cursor c ON true"
                ),
                &[],
            )
            .await
            .map_err(pg_error("read W, the cursors and the sequences"))?;
        let first = rows.first();
        let at = |i: usize| first.map_or(0, |r| r.get::<_, i64>(i));
        Ok(Progress {
            w: at(0),
            relay_next: at(1),
            session_next: at(2),
            cursors: rows
                .iter()
                .filter_map(|r| {
                    let pos: i64 = r.get::<_, Option<i64>>(5)?;
                    Some((r.get(3), r.get(4), pos))
                })
                .collect(),
        })
    }
}

/// A live cursor after W, or a history cursor that no closed `req` or `neg` session of its relay reaches. The
/// sessions are read after the cursors: a history cursor moves only after its final session row is written.
async fn cursors_beyond(store: &Store, progress: &Progress) -> Result<u64, Error> {
    let reached: HashMap<u32, u64> = store
        .clickhouse()
        .query(
            "SELECT relay, min(t_from) FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND status != 'open' GROUP BY relay",
        )
        .fetch_all::<(u32, u64)>()
        .await
        .map_err(ch_error("read the history sessions"))?
        .into_iter()
        .collect();
    let beyond = progress
        .cursors
        .iter()
        .filter(|(relay, stream, pos)| match stream.as_str() {
            "live" => *pos > progress.w,
            _ => u32::try_from(*relay)
                .ok()
                .and_then(|r| reached.get(&r))
                .is_none_or(|t_from| i128::from(*t_from) > i128::from(*pos)),
        });
    Ok(u64::try_from(beyond.count()).unwrap_or(u64::MAX))
}
