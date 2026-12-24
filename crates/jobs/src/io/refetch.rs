//! `bigbrotr refetch` (docs/spec/cli.md#refetch, docs/spec/collect.md#refetch): the events of a kind that are stored
//! below the level of the file are asked again of the relays that served them. The command prints its plan and queues
//! one job a kind; `maintain` runs `step` at its ticks, which writes the ids and their relays into `wanted`, page by
//! page, as the pages before drain; collect asks them and writes the richer rows.
//!
//! The job row is all that a refetch keeps: a page and its position commit together, so a stop at any moment loses and
//! repeats none, and a cancel, which ends the row and deletes its `wanted` rows in one transaction, waits for a page on
//! its way and lets no later one through.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::time::SystemTime;

use bigbrotr_core::doc::thousands;
use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_store::Store;
use bigbrotr_store::config_log::policy;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::ops::prune::KindList;
use bigbrotr_store::pg::rows::job::State;
use bigbrotr_store::pg::rows::wanted;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Error, time};
use crate::stats::run::{self, Job, Session, pg_failed};
use crate::stats::sql;

/// The name of the job of a kind is this and the kind.
const PREFIX: &str = "refetch:";
/// The lock of the commands that queue: two at once would queue a kind twice.
const LOCK: &str = "refetch";
/// The ids of a page: their hex is one query parameter, of at most 128 KiB.
const PAGE: usize = 2_000;
/// A job writes no page while it has more rows than this in `wanted` (start value).
const ROOM: i64 = 16_000;
/// The relays asked for an id, at most, those that served or announced it last (start value). With `PAGE` and `ROOM` a
/// job has at most 32,000 rows.
const HOLDERS: usize = 8;
/// The pages of one step, at most (start value): a kind whose events have no relay to ask fills no room, and the other
/// light jobs of maintain start between two steps.
const PAGES: usize = 50;
/// The events of one slice of `refetch_held`, which the engine holds in memory.
const SLICE: u64 = 2_000_000;

#[derive(clap::Args, Clone, Debug)]
pub struct RefetchCmd {
    /// The kinds: numbers and ranges, for example 30023 or 0,3,30000-30099
    #[arg(long, value_name = "LIST", value_parser = KindList::parse, required_unless_present = "cancel")]
    pub kinds: Option<KindList>,
    /// Only events from this created_at: Unix seconds, 2026-11-28, 2026-11, 2026-11-28T14:03:11Z, or 30d back
    #[arg(long, value_name = "TIME", conflicts_with = "cancel")]
    pub since: Option<String>,
    /// Print the plan, write nothing
    #[arg(long, conflicts_with = "cancel")]
    pub dry_run: bool,
    /// Stop every refetch, or those of --kinds; the rows made richer so far stay
    #[arg(long)]
    pub cancel: bool,
}

/// What the caller of `RefetchCmd::run` knows and the command does not.
#[derive(Clone, Copy)]
pub struct Run<'s> {
    pub job: Job<'s>,
    /// The levels of the file.
    pub policy: &'s KindPolicy,
    pub now: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum RefetchFormat {
    #[serde(rename = "bigbrotr.refetch/1")]
    V1,
}

/// What the command did. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// `--dry-run`: nothing is written.
    Planned,
    Started,
    Cancelled,
}

/// `bigbrotr.refetch/1`: what `refetch` planned, started or stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RefetchDoc {
    pub format: RefetchFormat,
    pub ok: bool,
    pub action: Action,
    /// The oldest `created_at` that it asks for, in seconds; 0: all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// In the order in which they run.
    pub kinds: Vec<KindPlan>,
}

/// One kind of a refetch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct KindPlan {
    /// The kind number.
    pub kind: u16,
    /// The level of the kind in the file, to which its rows go: `full`, `lean` or `meta`.
    pub level: &'static str,
    /// The events stored below it, those with no known relay among them. Not for a refetch that is cancelled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
    /// Those of them that no relay of the registry in state `active` is known to hold: they stay as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_holder: Option<u64>,
}

impl fmt::Display for RefetchDoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for k in &self.kinds {
            let (Some(events), Some(no_holder)) = (k.events, k.no_holder) else {
                writeln!(f, "stopped  kind {}", k.kind)?;
                continue;
            };
            writeln!(
                f,
                "plan     kind {} → {} · {} events stored below it · {} have no known holder and stay as they are",
                k.kind,
                k.level,
                thousands(events),
                thousands(no_holder)
            )?;
        }
        match self.action {
            Action::Started if self.kinds.is_empty() => {
                writeln!(f, "nothing is started: no event of these kinds is stored")
            }
            Action::Planned => writeln!(f, "nothing is started (--dry-run)"),
            Action::Started => writeln!(
                f,
                "started · progress: bigbrotr status · stop: bigbrotr refetch --cancel"
            ),
            Action::Cancelled if self.kinds.is_empty() => writeln!(f, "no refetch runs or waits"),
            Action::Cancelled => writeln!(f, "the rows made richer so far stay"),
        }
    }
}

/// The `args` of the job row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Args {
    /// The level that the rows go to: its name in the file.
    level: String,
    /// The `content_max` of the file, for a kind that it limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_max: Option<u32>,
    since: u64,
}

/// A kind and what the file stores of its events: those below it are asked again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    kind: Kind,
    level: Level,
    /// An event with more bytes of content goes to `lean` and no higher (docs/spec/config.md#content-max).
    content_max: Option<u32>,
}

impl Target {
    fn of(policy: &KindPolicy, kind: Kind) -> Target {
        Target {
            kind,
            level: policy.level(kind),
            content_max: policy.content_max(kind),
        }
    }

    /// The parameters of `refetch_*.sql` that choose the events below it.
    fn params(&self, since: u64) -> [(&'static str, Value); 4] {
        [
            ("kind", self.kind.0.into()),
            ("level", value(self.level)),
            ("content_max", self.content_max.unwrap_or(u32::MAX).into()),
            ("since", since.into()),
        ]
    }
}

/// The `checkpoint` of the job row while the job runs, and at its end.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Progress {
    /// The events below the level when the job started.
    events: u64,
    /// The partitions left, the one that is read first.
    parts: Vec<String>,
    /// The key of the last event read in the first of `parts`: `pubkey`, `created_at`, `id`.
    after: Option<(String, u64, String)>,
    /// The events with a relay to ask, so far.
    asked: u64,
    no_holder: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<End>,
}

/// What a refetch that was not cancelled left.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    /// The asked events that are not below the level any more: their rows are richer, but for a few that a prune or a
    /// mark took meanwhile.
    pub raised: u64,
    /// The asked events that are still below it: no relay served them.
    pub not_served: u64,
    /// Every event of the kind that is still below the level, by its stored level, those that a mark lowered and those
    /// before `since` among them. With no `meta` here, every stored event of the kind has its tags.
    pub left: BTreeMap<String, u64>,
}

impl RefetchCmd {
    pub async fn run(&self, run: Run<'_>) -> Result<RefetchDoc, Error> {
        if self.cancel {
            return self.cancel(run).await;
        }
        let since = match &self.since {
            None => 0,
            Some(text) => {
                let now = run
                    .now
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default();
                let (first, _) = time::seconds(text, now.as_secs()).ok_or_else(|| {
                    refused(
                        format!("--since {text} is no time"),
                        "write Unix seconds, 2026-11-28, 2026-11, 2026-11-28T14:03:11Z, or 30d",
                    )
                })?;
                first
            }
        };
        let targets = self.stored(run).await?;
        if !self.dry_run {
            self.applied(run, &targets).await?;
        }
        let session = Session::open(run.job).await?;
        let relays = active(&session).await?;
        let mut plans = Vec::with_capacity(targets.len());
        for target in &targets {
            let months = months(run.job, target, since).await?;
            let events = months.iter().map(|(_, n)| n).sum();
            let mut held = 0;
            for (part, n) in &months {
                held += held_in(run.job, target, since, (part, *n), &relays).await?;
            }
            plans.push(KindPlan {
                kind: target.kind.0,
                level: name(target.level),
                events: Some(events),
                no_holder: Some(events.saturating_sub(held)),
            });
        }
        if !self.dry_run {
            queue(&session, &targets, since).await?;
        }
        Ok(RefetchDoc {
            format: RefetchFormat::V1,
            ok: true,
            action: if self.dry_run {
                Action::Planned
            } else {
                Action::Started
            },
            since: Some(since),
            kinds: plans,
        })
    }

    /// The kinds of the list, each with its level in the file: a kind that the list names alone always, one of a range
    /// only when the record holds an event of it and the file stores it.
    async fn stored(&self, run: Run<'_>) -> Result<Vec<Target>, Error> {
        const FILE: &str = "refetch_kinds";
        let Some(list) = &self.kinds else {
            return Ok(Vec::new());
        };
        let alone: HashSet<u16> = list
            .typed()
            .split(',')
            .filter_map(|k| k.parse().ok())
            .collect();
        let held: Vec<u16> = run::read(run.job, sql::load(FILE)?, &[], FILE).await?;
        let held: HashSet<u16> = held.into_iter().collect();
        let mut kinds = Vec::new();
        for &kind in list.kinds() {
            let level = run.policy.level(Kind(kind));
            if level == Level::Skip && alone.contains(&kind) {
                return Err(refused(
                    format!("the file does not store kind {kind}: its level is skip"),
                    format!("set a level for it: [collect.kinds] \"{kind}\" = \"full\""),
                ));
            }
            if alone.contains(&kind) || (held.contains(&kind) && level != Level::Skip) {
                kinds.push(Target::of(run.policy, Kind(kind)));
            }
        }
        Ok(kinds)
    }

    /// Refuses a kind that collect stores at another level than the file, or with another limit: its bodies would come
    /// by that one.
    async fn applied(&self, run: Run<'_>, targets: &[Target]) -> Result<(), Error> {
        const FILE: &str = "config_levels";
        let starts: Vec<(i64, String)> = run::read(run.job, sql::load(FILE)?, &[], FILE).await?;
        let runs = starts.last().and_then(|(_, levels)| policy(levels));
        let other = |t: &&Target| runs.as_ref().is_none_or(|p| Target::of(p, t.kind) != **t);
        match targets.iter().find(other) {
            Some(target) => Err(refused(
                format!(
                    "collect does not run with kind {} at {}{} yet",
                    target.kind.0,
                    name(target.level),
                    match target.content_max {
                        Some(most) => format!(" up to {} bytes of content", thousands(most.into())),
                        None => String::new(),
                    }
                ),
                format!("apply the file first: {APPLY}"),
            )),
            None => Ok(()),
        }
    }

    /// Ends the refetches of the list, or all, and deletes their rows in `wanted`.
    async fn cancel(&self, run: Run<'_>) -> Result<RefetchDoc, Error> {
        let mut session = Session::open(run.job).await?;
        let names: Option<Vec<String>> = self.kinds.as_ref().map(|list| {
            list.kinds()
                .iter()
                .map(|k| format!("{PREFIX}{k}"))
                .collect()
        });
        let at = "cancel a refetch";
        let tx = session.pg.transaction().await.map_err(pg_failed(at))?;
        let rows = tx
            .query(
                "UPDATE job SET state = $1, ended = $2 \
                 WHERE name LIKE 'refetch:%' AND state IN ('queued', 'running') \
                   AND ($3::text[] IS NULL OR name = ANY($3)) \
                 RETURNING id, name, args::text",
                &[&State::Failed.as_str(), &run.now, &names],
            )
            .await
            .map_err(pg_failed(at))?;
        let mut ended: Vec<(i64, KindPlan)> = Vec::new();
        for row in &rows {
            let (id, job, args): (i64, String, String) = (row.get(0), row.get(1), row.get(2));
            wanted::delete_refetch(&tx, id).await?;
            let target = read_job(&job, &args)?.0;
            let plan = KindPlan {
                kind: target.kind.0,
                level: name(target.level),
                events: None,
                no_holder: None,
            };
            ended.push((id, plan));
        }
        tx.commit().await.map_err(pg_failed(at))?;
        ended.sort_by_key(|(id, _)| *id);
        Ok(RefetchDoc {
            format: RefetchFormat::V1,
            ok: true,
            action: Action::Cancelled,
            since: None,
            kinds: ended.into_iter().map(|(_, plan)| plan).collect(),
        })
    }
}

impl Args {
    fn level(&self) -> Result<Level, crate::Error> {
        let levels = [Level::Full, Level::Lean, Level::Meta];
        let level = levels.into_iter().find(|l| name(*l) == self.level);
        level.ok_or_else(|| {
            let no_level = format!("{:?} is no level", self.level);
            crate::Error::Json(serde::de::Error::custom(no_level))
        })
    }
}

/// The target and the `since` of the job row `job` with its `args`.
fn read_job(job: &str, args: &str) -> Result<(Target, u64), crate::Error> {
    let kind = job.strip_prefix(PREFIX).and_then(|k| k.parse().ok());
    let kind = kind.ok_or_else(|| {
        crate::Error::Json(serde::de::Error::custom(format!("{job} names no kind")))
    })?;
    let args: Args = serde_json::from_str(args).map_err(crate::Error::Json)?;
    let target = Target {
        kind: Kind(kind),
        level: args.level()?,
        content_max: args.content_max,
    };
    Ok((target, args.since))
}

fn refused(reason: String, fix: impl Into<String>) -> Error {
    Error::Refused {
        reason,
        fix: fix.into(),
    }
}

/// The name of `level` in the file.
fn name(level: Level) -> &'static str {
    match level {
        Level::Full => "full",
        Level::Lean => "lean",
        Level::Meta => "meta",
        Level::Skip => "skip",
    }
}

/// The value of `level` in `events.level`; `skip` stores nothing.
fn value(level: Level) -> Value {
    match level {
        Level::Full => 30.into(),
        Level::Lean => 20.into(),
        Level::Meta => 10.into(),
        Level::Skip => 0.into(),
    }
}

/// The partitions with an event below `target`, each with their number.
async fn months(
    job: Job<'_>,
    target: &Target,
    since: u64,
) -> Result<Vec<(String, u64)>, crate::Error> {
    const FILE: &str = "refetch_months";
    run::read(job, sql::load(FILE)?, &target.params(since), FILE).await
}

/// How many of the `n` events of `months` in `part` a relay of `relays` holds.
async fn held_in(
    job: Job<'_>,
    target: &Target,
    since: u64,
    (part, n): (&str, u64),
    relays: &[u32],
) -> Result<u64, crate::Error> {
    const FILE: &str = "refetch_held";
    let slices = n.div_ceil(SLICE);
    let mut held = 0;
    for slice in 0..slices {
        let params = [
            ("part", part.into()),
            ("relays", relays.into()),
            ("slices", slices.into()),
            ("slice", slice.into()),
        ];
        let params = [&target.params(since)[..], &params].concat();
        let rows: Vec<u64> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
        held += rows.first().copied().unwrap_or(0);
    }
    Ok(held)
}

/// The relays that collect can ask: `active` in the registry, and no import pseudo relay.
async fn active(session: &Session) -> Result<Vec<u32>, crate::Error> {
    let at = "read the active relays";
    let rows = session
        .pg
        .query(
            "SELECT id FROM relay WHERE state = 'active' AND network <> 'import' AND id >= 0 ORDER BY id",
            &[],
        )
        .await
        .map_err(pg_failed(at))?;
    Ok(rows
        .iter()
        .filter_map(|row| u32::try_from(row.get::<_, i32>(0)).ok())
        .collect())
}

/// Queues one job for each of `plans`, in their order, or none: a kind with a refetch that waits or runs refuses them
/// all.
async fn queue(session: &Session, targets: &[Target], since: u64) -> Result<(), Error> {
    session.lock(LOCK).await?;
    let names: Vec<String> = targets
        .iter()
        .map(|t| format!("{PREFIX}{}", t.kind.0))
        .collect();
    let args: Vec<String> = targets
        .iter()
        .map(|t| {
            serde_json::to_string(&Args {
                level: name(t.level).to_owned(),
                content_max: t.content_max,
                since,
            })
        })
        .collect::<Result<_, _>>()
        .map_err(crate::Error::Json)?;
    let at = "queue a refetch";
    let open = session
        .pg
        .query_opt(
            "SELECT name FROM job WHERE name = ANY($1) AND state IN ('queued', 'running') ORDER BY id LIMIT 1",
            &[&names],
        )
        .await
        .map_err(pg_failed(at))?;
    if let Some(row) = open {
        let open: String = row.get(0);
        let kind = open.strip_prefix(PREFIX).unwrap_or(&open);
        return Err(refused(
            format!("a refetch of kind {kind} waits or runs already"),
            format!(
                "see it: bigbrotr status\nor stop it: bigbrotr refetch --cancel --kinds {kind}"
            ),
        ));
    }
    session
        .pg
        .execute(
            "INSERT INTO job (name, args, state) SELECT name, args::jsonb, $3 \
             FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS new (name, args, n) ORDER BY n",
            &[&names, &args, &State::Queued.as_str()],
        )
        .await
        .map_err(pg_failed(at))?;
    session.unlock(LOCK).await?;
    Ok(())
}

/// Whether a refetch waits or runs, so `maintain` has a step to take.
pub async fn waits(store: &Store) -> Result<bool, crate::Error> {
    Ok(bigbrotr_store::pg::rows::job::open_named(store, PREFIX).await?)
}

/// What a step did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// No refetch waits or runs.
    Idle,
    /// The refetch of the kind goes on: collect has rows of it to ask, or the next step ends it.
    Runs(Kind),
    Ended {
        kind: u16,
        /// The events below the level when it started.
        events: u64,
        no_holder: u64,
        end: End,
    },
}

#[derive(clickhouse::Row, Deserialize)]
struct Event {
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
}

#[derive(clickhouse::Row, Deserialize)]
struct Holders {
    id: [u8; 32],
    relays: Vec<u32>,
}

/// One step of the oldest refetch: it starts it, writes at most `PAGES` pages while the job has room in `wanted`, and
/// ends it once every page is written and no row of it is left.
pub async fn step(job: Job<'_>, now: SystemTime) -> Result<Step, crate::Error> {
    let mut session = Session::open(job).await?;
    let at = "read the refetches";
    let row = session
        .pg
        .query_opt(
            "SELECT id, name, args::text, checkpoint::text FROM job \
             WHERE name LIKE 'refetch:%' AND state IN ('queued', 'running') ORDER BY id LIMIT 1",
            &[],
        )
        .await
        .map_err(pg_failed(at))?;
    let Some(row) = row else {
        return Ok(Step::Idle);
    };
    let (id, name, args): (i64, String, String) = (row.get(0), row.get(1), row.get(2));
    let (target, since) = read_job(&name, &args)?;
    let kind = target.kind;
    let mut progress: Progress = match row.get::<_, Option<String>>(3) {
        Some(text) => serde_json::from_str(&text).map_err(crate::Error::Json)?,
        None => {
            let months = months(job, &target, since).await?;
            let first = Progress {
                events: months.iter().map(|(_, n)| n).sum(),
                parts: months.into_iter().map(|(part, _)| part).collect(),
                ..Progress::default()
            };
            if !write(&mut session, id, &first, State::Running, now, &[]).await? {
                return Ok(Step::Runs(kind));
            }
            first
        }
    };
    let relays: HashSet<u32> = active(&session).await?.into_iter().collect();
    for _ in 0..PAGES {
        let Some(part) = progress.parts.first().cloned() else {
            break;
        };
        if wanted::count_refetch(&session.pg, id).await? > ROOM {
            return Ok(Step::Runs(kind));
        }
        let page = page(job, &target, since, &part, progress.after.as_ref()).await?;
        let keys = holders(job, &page, &relays).await?;
        let asked = keys.chunk_by(|a, b| a.id == b.id).count();
        progress.asked += count(asked);
        progress.no_holder += count(page.len() - asked);
        progress.after = match page.last() {
            Some(e) if page.len() == PAGE => {
                Some((hex::encode(e.pubkey), e.created_at, hex::encode(e.id)))
            }
            _ => {
                progress.parts.remove(0);
                None
            }
        };
        if !write(&mut session, id, &progress, State::Running, now, &keys).await? {
            // Cancelled since the row was read.
            return Ok(Step::Runs(kind));
        }
    }
    if !progress.parts.is_empty() || wanted::count_refetch(&session.pg, id).await? > 0 {
        return Ok(Step::Runs(kind));
    }
    let end = end(job, &target, since, &progress).await?;
    progress.end = Some(end.clone());
    if !write(&mut session, id, &progress, State::Done, now, &[]).await? {
        return Ok(Step::Runs(kind));
    }
    Ok(Step::Ended {
        kind: kind.0,
        events: progress.events,
        no_holder: progress.no_holder,
        end,
    })
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Writes `progress` and the rows `keys` of the job `id`, whole or not at all; `false`: the job has ended, by a cancel.
async fn write(
    session: &mut Session,
    id: i64,
    progress: &Progress,
    state: State,
    now: SystemTime,
    keys: &[wanted::Key],
) -> Result<bool, crate::Error> {
    let at = "write a page of a refetch";
    let checkpoint = serde_json::to_string(progress).map_err(crate::Error::Json)?;
    let ended = (state == State::Done).then_some(now);
    let tx = session.pg.transaction().await.map_err(pg_failed(at))?;
    let open = tx
        .execute(
            "UPDATE job SET state = $2, started = coalesce(started, $3), ended = $4, checkpoint = $5::text::jsonb \
             WHERE id = $1 AND state IN ('queued', 'running')",
            &[&id, &state.as_str(), &now, &ended, &checkpoint],
        )
        .await
        .map_err(pg_failed(at))?;
    if open == 0 {
        return Ok(false);
    }
    if !keys.is_empty() {
        wanted::insert_refetch(&tx, id, now, keys).await?;
    }
    tx.commit().await.map_err(pg_failed(at))?;
    Ok(true)
}

/// The next events of `months` in `part` after the key `after`, at most `PAGE`.
async fn page(
    job: Job<'_>,
    target: &Target,
    since: u64,
    part: &str,
    after: Option<&(String, u64, String)>,
) -> Result<Vec<Event>, crate::Error> {
    const FILE: &str = "refetch_page";
    let first = ("0".repeat(64), 0, "0".repeat(64));
    let (pubkey, at, id) = after.unwrap_or(&first);
    let params = [
        ("part", part.into()),
        ("pubkey", pubkey.as_str().into()),
        ("at", (*at).into()),
        ("id", id.as_str().into()),
        ("rows", PAGE.into()),
    ];
    let params = [&target.params(since)[..], &params].concat();
    run::read(job, sql::load(FILE)?, &params, FILE).await
}

/// The rows of `page`: each event with at most `HOLDERS` relays of `relays` that hold it, in key order.
async fn holders(
    job: Job<'_>,
    page: &[Event],
    relays: &HashSet<u32>,
) -> Result<Vec<wanted::Key>, crate::Error> {
    const FILE: &str = "refetch_holders";
    if page.is_empty() {
        return Ok(Vec::new());
    }
    let ids: String = page.iter().map(|e| hex::encode(e.id)).collect();
    let at: Vec<u64> = page.iter().map(|e| e.created_at).collect();
    let params = [("ids", ids.into()), ("at", at.into())];
    let rows: Vec<Holders> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
    let mut held: HashMap<_, _> = rows.into_iter().map(|h| (h.id, h.relays)).collect();
    let mut keys = Vec::new();
    for e in page {
        let of = held.remove(&e.id).unwrap_or_default();
        let of = of.into_iter().filter(|r| relays.contains(r)).take(HOLDERS);
        let relay = of.filter_map(|r| i32::try_from(r).ok());
        keys.extend(relay.map(|relay| wanted::Key { id: e.id, relay }));
    }
    keys.sort_unstable();
    Ok(keys)
}

/// What the refetch left, once collect has asked every row of it.
async fn end(
    job: Job<'_>,
    target: &Target,
    since: u64,
    progress: &Progress,
) -> Result<End, crate::Error> {
    const FILE: &str = "refetch_left";
    let rows: Vec<(i8, u64, u64)> =
        run::read(job, sql::load(FILE)?, &target.params(since), FILE).await?;
    let scope: u64 = rows.iter().map(|(_, _, scope)| scope).sum();
    // The events with no holder are still below the level.
    let not_served = scope.saturating_sub(progress.no_holder).min(progress.asked);
    let level = |stored: i8| {
        if stored == 10 {
            Level::Meta
        } else {
            Level::Lean
        }
    };
    Ok(End {
        raised: progress.asked - not_served,
        not_served,
        left: rows
            .iter()
            .map(|(l, n, _)| (name(level(*l)).to_owned(), *n))
            .collect(),
    })
}
