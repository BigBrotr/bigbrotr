//! `bigbrotr prune` (docs/spec/cli.md#prune, docs/spec/config.md#prune, docs/spec/data.md#prune): each form runs the
//! steps of docs/spec/data.md#prune-restart under the advisory lock `prune`. `--before YYYY-MM` drops the whole
//! `created_at` months before a month from `sightings` and `events`, and the `asked_at` months before it from `samples`
//! (this module); `--provenance --before` drops the months of `sightings` only (`provenance`); `--kinds`, `--author` and
//! `--id` delete the events that they find by their keys, with their sightings (`keys`); `--kinds --to lean|meta`
//! writes the rows of each kind again at a poorer level (`level`). A list of kinds is one action per kind, in the order
//! typed, under one plan and one question. `keep` drops one whole month by the same steps, for the key `keep` of the
//! file (docs/spec/config.md#keep). The `prune_log` row is written first, so a removed window answers `unknown` with the
//! reason `removed` from step 0 on. A drop waits for no go-ahead of the governor: it is the way out of a full disk
//! (docs/spec/flow.md#disk). Every form that removes events runs its steps inside the pause of collect
//! (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause`, a new token of the collect fence, and a writer
//! of collect that has stopped.

mod keys;
mod kinds;
mod level;
mod provenance;
mod room;

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{EventId, Level, PubKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::keys::Select;
use super::{Hooks, LOCATORS, Marks, gigabytes, thousands};
use crate::pg::Again;
use crate::pg::lock::{self, JobLock, Key};
use crate::pg::rows::job;
use crate::pg::rows::marked_day::Locator;
use crate::pg::rows::repeats;
use crate::writer::Rewrite;
use crate::{Error, Store, ch_error, pg_error};

pub use self::kinds::KindList;
pub use crate::calendar::Month;

/// The first and the last month that `--before` takes: the partition expression of `events` and `sightings` puts every
/// `created_at` before 2020 in the partition 0 and from 2040 in the partition 1 (docs/spec/data.md#partitions), and a
/// drop removes a partition whole, never a part of it.
const FIRST: Month = Month::new(2020, 1);
const LAST: Month = Month::new(2040, 1);
/// The partition of every `created_at` before 2020.
const BEFORE_2020: u32 = 0;
/// The partition of every `created_at` from 2040.
const FROM_2040: u32 = 1;

/// What `since` of `bigbrotr.toml` asks history for, resolved at the call: the binary reads the file
/// (docs/spec/config.md#time-window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// `since = "all"`: no lower bound.
    All,
    /// `since = "none"`: live only, no history.
    LiveOnly,
    /// History asks from this second on, Unix seconds UTC: the first second of the day of `since`.
    From(u64),
}

/// The level of `--to`: one poorer than `full` (docs/spec/data.md#levels).
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poorer {
    /// No content; id, author, time, tags and signature stay
    Lean,
    /// No content, tags or signature; id, author and time stay
    Meta,
}

impl Poorer {
    fn level(self) -> Level {
        match self {
            Poorer::Lean => Level::Lean,
            Poorer::Meta => Level::Meta,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        level_name(self.level())
    }
}

/// The name of a level in `bigbrotr.toml` and in `events.level`.
fn level_name(level: Level) -> &'static str {
    match level {
        Level::Full => "full",
        Level::Lean => "lean",
        Level::Meta => "meta",
        Level::Skip => "skip",
    }
}

/// The order of the levels: a richer level keeps more (docs/spec/data.md#levels).
fn richness(level: Level) -> u8 {
    match level {
        Level::Full => 3,
        Level::Lean => 2,
        Level::Meta => 1,
        Level::Skip => 0,
    }
}

/// The arguments of `bigbrotr prune` (docs/spec/cli.md#prune). Outside a terminal the confirmation is `--confirm`;
/// on a terminal the binary asks the name and puts the answer there. The references of `--author` and `--id` are
/// text, not parsed values: clap repeats a refused value in its error, and the input can be an `nsec1…` key, so
/// `action` decodes them with `core::nip19`, whose reason never holds the input.
#[derive(clap::Args, Clone, Debug)]
#[command(group(
    clap::ArgGroup::new("form")
        .required(true)
        .multiple(true)
        .args(["before", "kinds", "author", "id"])
))]
pub struct Args {
    /// Drop the whole created_at months before this month; with --kinds, only their rows before it
    #[arg(long, value_name = "YYYY-MM", value_parser = Month::parse)]
    pub before: Option<Month>,
    /// With --before: drop only the sightings of those months; the events stay
    #[arg(long, requires = "before", conflicts_with_all = ["kinds", "author", "id"])]
    pub provenance: bool,
    /// Remove the stored rows of these kinds, with their sightings: numbers and closed ranges, 4,1059,30000-30099
    #[arg(long, value_name = "LIST", value_parser = KindList::parse, conflicts_with_all = ["author", "id"])]
    pub kinds: Option<KindList>,
    /// With --kinds: keep their rows at this poorer level in place of removing them
    #[arg(long, value_name = "LEVEL", value_enum, requires = "kinds")]
    pub to: Option<Poorer>,
    /// Remove every stored event of one author, with their sightings: hex, npub1… or nprofile1…
    #[arg(long, value_name = "PUBKEY", conflicts_with_all = ["before", "id"])]
    pub author: Option<String>,
    /// Remove one stored event, with its sightings: hex, note1… or nevent1…
    #[arg(long, value_name = "REF", conflicts_with = "before")]
    pub id: Option<String>,
    /// Print the plan and change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// The month, the kinds as typed, the npub or the id again, to confirm
    #[arg(long, value_name = "NAME")]
    pub confirm: Option<String>,
    /// What `since` of the file asks history for. The binary reads the file and sets it; `None` refuses
    /// `--before`.
    #[arg(skip)]
    pub since: Option<History>,
    /// Whether `provenance = "all"` in the file: collect writes sightings. `None`, the file was not read, is taken
    /// as `all`, the case in which `--provenance` refuses more.
    #[arg(skip)]
    pub sightings: Option<bool>,
    /// The level at which the file stores each kind of `--kinds`, in the order of `KindList::kinds`
    /// (docs/spec/config.md#kinds). The binary reads the file and sets it; `None` refuses `--kinds`.
    #[arg(skip)]
    pub stores: Option<Vec<Level>>,
}

impl Args {
    /// The action of these arguments, with the facts of the file that its refusals need. A reference that does not
    /// decode, or a fact that the binary did not set, is a refusal (exit 2) that changes nothing.
    pub fn action(&self) -> Result<Action, Error> {
        if let Some(list) = &self.kinds {
            let stores = self
                .stores
                .clone()
                .filter(|stores| stores.len() == list.kinds().len())
                .ok_or_else(|| Error::PruneRefused {
                    reason: "the levels of these kinds in [collect.kinds] of bigbrotr.toml were not read, so prune \
                             cannot tell whether collect would store their rows again"
                        .to_owned(),
                    fix: "bigbrotr config check".to_owned(),
                })?;
            return Ok(Action::Kinds {
                list: list.clone(),
                to: self.to,
                before: self.before,
                stores,
            });
        }
        if let Some(text) = &self.author {
            return author(text).map(Action::Author);
        }
        if let Some(text) = &self.id {
            return event(text).map(Action::Id);
        }
        let Some(month) = self.before else {
            return Err(Error::PruneRefused {
                reason: "prune needs a form: --before, --kinds, --author or --id".to_owned(),
                fix: "bigbrotr prune --help".to_owned(),
            });
        };
        let since = self.since.ok_or_else(|| Error::PruneRefused {
            reason: "the since of [collect] in bigbrotr.toml was not read, so prune cannot tell whether history \
                     would fetch these months again"
                .to_owned(),
            fix: "bigbrotr config check".to_owned(),
        })?;
        Ok(if self.provenance {
            Action::Provenance {
                month,
                since,
                sightings: self.sightings,
            }
        } else {
            Action::Before { month, since }
        })
    }

    /// The name that confirms the action (docs/spec/cli.md#prune): the month, the kinds as typed, the npub or the id;
    /// empty for a reference that does not decode, which `action` refuses.
    pub fn name(&self) -> String {
        if let Some(list) = &self.kinds {
            return list.typed().to_owned();
        }
        if let Some(text) = &self.author {
            return author(text).map(npub).unwrap_or_default();
        }
        if let Some(text) = &self.id {
            return event(text).map(|id| hex::encode(id.0)).unwrap_or_default();
        }
        self.before.map(|m| m.to_string()).unwrap_or_default()
    }
}

/// `--author`: hex, `npub1…` or `nprofile1…` (docs/spec/cli.md#grammar).
fn author(text: &str) -> Result<PubKey, Error> {
    let refused = |why: &str| Error::PruneRefused {
        reason: format!("--author is no author reference ({why})"),
        fix: "write the author as 64 hex characters, npub1… or nprofile1…".to_owned(),
    };
    match nip19::decode(text) {
        Ok(Input::Author(pubkey)) => Ok(pubkey),
        Ok(Input::Hex(hex)) => Ok(PubKey(hex.0)),
        Ok(Input::Event(_) | Input::Address(_)) => Err(refused("it names an event")),
        Err(bad) => Err(refused(&bad.to_string())),
    }
}

/// `--id`: hex, `note1…` or `nevent1…` (docs/spec/cli.md#grammar). An address names every version of a coordinate,
/// not one event.
fn event(text: &str) -> Result<EventId, Error> {
    let refused = |why: &str| Error::PruneRefused {
        reason: format!("--id is no reference of one event ({why})"),
        fix: "write the event as 64 hex characters, note1… or nevent1…".to_owned(),
    };
    match nip19::decode(text) {
        Ok(Input::Event(id) | Input::Hex(id)) => Ok(id),
        Ok(Input::Author(_)) => Err(refused("it names an author")),
        Ok(Input::Address(_)) => Err(refused("an address names no single event")),
        Err(bad) => Err(refused(&bad.to_string())),
    }
}

fn npub(pubkey: PubKey) -> String {
    nip19::encode(&Input::Author(pubkey))
}

/// One prune as asked, with the facts of `bigbrotr.toml` that its refusals read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// `--before M`.
    Before { month: Month, since: History },
    /// `--provenance --before M`. `sightings`: whether `provenance = "all"`; `None` is taken as `all`.
    Provenance {
        month: Month,
        since: History,
        sightings: Option<bool>,
    },
    /// `--kinds <list> [--to lean|meta] [--before M]`; `stores`: the level of each kind of the list in the file.
    Kinds {
        list: KindList,
        to: Option<Poorer>,
        before: Option<Month>,
        stores: Vec<Level>,
    },
    /// `--author <pubkey>`.
    Author(PubKey),
    /// `--id <ref>`.
    Id(EventId),
}

impl Action {
    /// The name that confirms it.
    pub fn name(&self) -> String {
        match self {
            Action::Before { month, .. } | Action::Provenance { month, .. } => month.to_string(),
            Action::Kinds { list, .. } => list.typed().to_owned(),
            Action::Author(pubkey) => npub(*pubkey),
            Action::Id(id) => hex::encode(id.0),
        }
    }

    /// What the name is, in the words of the question and of a refusal.
    pub fn object(&self) -> &'static str {
        match self {
            Action::Before { .. } | Action::Provenance { .. } => "month",
            Action::Kinds { .. } => "kinds",
            Action::Author(_) => "npub",
            Action::Id(_) => "id",
        }
    }

    /// The flags of the command, for a fix.
    pub fn flags(&self) -> String {
        match self {
            Action::Before { month, .. } => format!("--before {month}"),
            Action::Provenance { month, .. } => format!("--provenance --before {month}"),
            Action::Kinds {
                list, to, before, ..
            } => {
                let mut flags = format!("--kinds {}", list.typed());
                if let Some(to) = to {
                    let _ = write!(flags, " --to {}", to.as_str());
                }
                if let Some(before) = before {
                    let _ = write!(flags, " --before {before}");
                }
                flags
            }
            Action::Author(pubkey) => format!("--author {}", npub(*pubkey)),
            Action::Id(id) => format!("--id {}", hex::encode(id.0)),
        }
    }
}

pub(super) async fn run(store: &Store, args: Args) -> Result<PruneDoc, Error> {
    let action = args.action()?;
    act(
        store,
        action,
        args.confirm.as_deref(),
        args.dry_run,
        Hooks::default(),
    )
    .await
}

/// `bigbrotr.prune/1`: what one prune planned and did.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct PruneDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: PruneFormat,
    pub ok: bool,
    /// The form, as `what` of its `prune_log` row: `months` (`--before`), `provenance`, `kind`, `level`
    /// (`--kinds --to`), `author` or `id`.
    pub what: String,
    /// The first month kept, `YYYY-MM`, of `--before`; `null` without it.
    pub before: Option<String>,
    /// Each kind of `--kinds`, in the order typed; empty for the other forms.
    pub kinds: Vec<KindDoc>,
    /// The level of `--to`: `lean` or `meta`.
    pub to: Option<String>,
    /// The author of `--author`, `npub1…`.
    pub author: Option<String>,
    /// The event of `--id`, lower-case hex.
    pub event: Option<String>,
    pub dry_run: bool,
    /// A drop (`months`, `provenance`): the `created_at` months it removes, as the partition values `YYYYMM`; 0 is
    /// every `created_at` before 2020. These are the months of the `prune_log` row: the `removed` marker. The other
    /// forms: the partitions in which they remove or rewrite rows, which maintain compacts; 1 is every `created_at`
    /// from 2040.
    pub months: Vec<u32>,
    /// The `asked_at` months removed from `samples`, `YYYYMM`.
    pub samples_months: Vec<u32>,
    /// The events that `kind`, `author` and `id` remove and `level` rewrites, each id once; `null` for a drop.
    pub events: Option<u64>,
    /// Rows removed: of the dropped partitions before any merge; of the other forms each key once. `level`: the
    /// richer rows deleted.
    pub rows: u64,
    /// A drop: bytes on disk of the dropped partitions. The other forms: the bytes that the compaction of their
    /// partitions frees, an estimate.
    pub bytes: u64,
    /// The `prune_log` id of this action; `null` in a dry run, with nothing to remove, with no `created_at` month to
    /// drop (a drop of `samples` alone needs no marker), and for `--kinds`, where each kind has an id of its own.
    pub id: Option<u64>,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this run finished first.
    pub finished: Vec<u64>,
    /// The jobs queued for maintain: one `rebuild:<locator>` per locator that the action changed.
    pub rebuilds: Vec<String>,
    /// Free bytes of the record volume after the action; `null` in a dry run.
    pub free_bytes: Option<u64>,
}

/// What `--kinds` does to one kind: one action, with its own `prune_log` row.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct KindDoc {
    pub kind: u16,
    /// The level at which `bigbrotr.toml` stores the kind.
    pub stores: String,
    /// With `--to`: the levels above it that the rows of the kind have now, richest first.
    pub from: Vec<String>,
    /// The partitions in which it removes or rewrites rows, as `months` of the document.
    pub months: Vec<u32>,
    /// The events that it removes or rewrites, each id once.
    pub events: u64,
    /// The rows of these events and of their sightings that it removes, each key once; with `--to` the richer rows.
    pub rows: u64,
    /// The bytes that the compaction of its partitions frees, an estimate.
    pub bytes: u64,
    /// Its `prune_log` id; `null` in a dry run and for a kind with nothing to do.
    pub id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum PruneFormat {
    #[serde(rename = "bigbrotr.prune/1")]
    V1,
}

/// The tables that `--before` drops from, in the order of the steps: the rows that point to an event (step 2), then the
/// events (step 3). `transitions` joins step 2 when its table exists (#727).
const TABLES: [&str; 3] = ["sightings", "samples", "events"];
/// Every statement that removes a partition passes the engine's drop limits (docs/spec/data.md#drop-limits).
const NO_DROP_LIMIT: &str = "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";
/// The longest wait for the writer of collect to stop inside the pause: doctor's bound (docs/spec/collect.md#prune-pause,
/// step 3).
const STOP_WAIT: Duration = Duration::from_secs(300);
/// The time between two reads of the collect lock and of the chain inserts in that wait.
const STOP_POLL: Duration = Duration::from_millis(100);

/// `prune --before month`: refuses while `since` asks history for a month before `month` or the confirmation is not
/// the month, finishes an action that stopped in the middle, plans the drop from `system.parts`, and with
/// `dry_run` changes nothing; else it pauses collect and runs the steps, and returns what it removed.
/// `Err(CollectNotStopped)` when the writer of collect has not stopped in 300 s: no row is written and nothing removed.
pub async fn before(
    store: &Store,
    month: Month,
    since: History,
    confirm: Option<&str>,
    dry_run: bool,
) -> Result<PruneDoc, Error> {
    apply(store, Action::Before { month, since }, confirm, dry_run).await
}

/// Any form: refuses while the file still collects what it would remove or the confirmation is not its name,
/// finishes an action that stopped in the middle, plans, and with `dry_run` changes nothing; else it runs the steps
/// (inside the pause of collect for a form that removes events) and returns what it did.
pub async fn apply(
    store: &Store,
    action: Action,
    confirm: Option<&str>,
    dry_run: bool,
) -> Result<PruneDoc, Error> {
    act(store, action, confirm, dry_run, Hooks::default()).await
}

/// `before`, confirmed, with the hooks of a test at the steps: a `Halt` at step `s` acts once step `s` is logged (with
/// only `samples` months no row is logged: step 0 is then the point before the drop); `bound` in place of the 300 s
/// of the wait for the writer of collect to stop.
#[cfg(feature = "testkit")]
pub async fn before_with(
    store: &Store,
    month: Month,
    since: History,
    hooks: Hooks<'_, u8>,
) -> Result<PruneDoc, Error> {
    apply_with(store, Action::Before { month, since }, hooks).await
}

/// `apply`, confirmed, with the hooks of a test at the steps, as `before_with`.
#[cfg(feature = "testkit")]
pub async fn apply_with(
    store: &Store,
    action: Action,
    hooks: Hooks<'_, u8>,
) -> Result<PruneDoc, Error> {
    let confirm = action.name();
    act(store, action, Some(&confirm), false, hooks).await
}

async fn act(
    store: &Store,
    action: Action,
    confirm: Option<&str>,
    dry_run: bool,
    mut hooks: Hooks<'_, u8>,
) -> Result<PruneDoc, Error> {
    refuse(&action, confirm, dry_run)?;
    if dry_run {
        let plans = action.plans(store).await?;
        if let Some((at, form)) = first_form(&plans)
            && let Some(why) = room::refuses(store, form).await?
        {
            let stopped = NoRoom {
                at,
                changed: false,
                run: None,
                why,
            };
            return Err(stopped.error(&action));
        }
        return Ok(action.doc(plans, true, Vec::new(), None));
    }
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let finished = finish_earlier(store, &lock, &hooks).await?;
    let mut plans = action.plans(store).await?;
    let stopped = carry_out(store, &lock, &mut plans, &mut hooks).await?;
    lock.release().await?;
    if let Some(stopped) = stopped {
        return Err(stopped.error(&action));
    }
    let free = if plans.iter().all(Plan::is_empty) {
        None
    } else {
        Some(crate::disk::volume(store).await?.free)
    };
    Ok(action.doc(plans, false, finished, free))
}

/// What `keep` removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// The `prune_log` id of the action; `None` when no event and no sighting of the month was in the record.
    pub id: Option<u64>,
    /// The rows of the dropped partitions, before any merge.
    pub rows: u64,
    /// The bytes on disk of the dropped partitions.
    pub bytes: u64,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this one finished first.
    pub finished: Vec<u64>,
}

/// How many of the newest months `keep` never removes (docs/spec/config.md#keep).
const NEWEST: usize = 3;

/// Removes the whole `created_at` month `month` for the key `keep` of the file (docs/spec/config.md#keep): its events and
/// sightings, and the `samples` asked in it, by the steps and inside the pause of `--before`, as one `prune_log` row with
/// `what = 'keep'` that `finish_running` finishes after a stop. The caller chooses the month. A month among the 3 newest
/// and the partitions before 2020 and from 2040 are refused before anything is written.
pub async fn keep(store: &Store, month: Month) -> Result<Kept, Error> {
    keep_hooked(store, month, Hooks::default()).await
}

/// `keep` with the hooks of a test at the steps, as `before_with`.
#[cfg(feature = "testkit")]
pub async fn keep_with(
    store: &Store,
    month: Month,
    hooks: Hooks<'_, u8>,
) -> Result<Kept, Error> {
    keep_hooked(store, month, hooks).await
}

async fn keep_hooked(
    store: &Store,
    month: Month,
    mut hooks: Hooks<'_, u8>,
) -> Result<Kept, Error> {
    let today = Month::of_day(u64::try_from(now_ms()).unwrap_or(0) / 86_400_000);
    let stored = parts(store, &["events", "sightings"]).await?;
    let first = first_kept(today, stored.iter().map(|p| p.value));
    if month < FIRST || month >= first {
        return Err(Error::PruneRefused {
            reason: format!(
                "keep does not remove {month}: it removes no month before {FIRST} and none from {first} on, as the \
                 {NEWEST} newest months stay"
            ),
            fix: "a longer or a larger keep in bigbrotr.toml".to_owned(),
        });
    }
    let readers = readers(store).await?;
    if !readers.is_empty() {
        return Err(Error::PruneRunning {
            detail: format!(
                "keep does not remove {month} while a job reads the record by month: {}",
                readers.join(", ")
            ),
        });
    }
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let finished = finish_earlier(store, &lock, &hooks).await?;
    let mut plans = [Plan::keep(store, month).await?];
    // A drop runs under every guard, so it never stops for room.
    carry_out(store, &lock, &mut plans, &mut hooks).await?;
    lock.release().await?;
    let [plan] = plans;
    Ok(Kept {
        id: plan.id,
        rows: plan.rows,
        bytes: plan.bytes,
        finished,
    })
}

/// The jobs that read or write the record month by month now, in any process: each holds the lock of its name. A month
/// that goes under one of them would be missing from its copy or its counts. A row `running` whose lock nobody holds is
/// of a dead process (docs/spec/data.md#postgresql, "Job lock").
async fn readers(store: &Store) -> Result<Vec<String>, Error> {
    let at = "read the jobs that read the record";
    let sql = format!(
        "SELECT DISTINCT j.name FROM ( \
           SELECT name FROM job WHERE state = 'running' \
             AND (name = 'backup' OR name LIKE 'rebuild:%' OR name LIKE 'import:%') \
           UNION ALL SELECT 'day_pass') j WHERE {} ORDER BY 1",
        lock::held_sql("hashtext(j.name)::bigint")
    );
    store
        .postgres()
        .query(&sql, &[])
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| r.try_get(0).map_err(pg_error(at)))
        .collect()
}

/// The first of the months that `keep` never removes, at the month `today`, with `stored` the partitions of the record:
/// the 3 newest calendar months, and the 3 newest months that the record holds. Both, because a stored event can be
/// dated in the future, and a record that stood still for a year still has its newest months.
fn first_kept(today: Month, stored: impl Iterator<Item = u32>) -> Month {
    let mut held: Vec<u32> = stored
        .filter(|v| *v != BEFORE_2020 && *v != FROM_2040)
        .collect();
    held.sort_unstable_by(|a, b| b.cmp(a));
    held.dedup();
    let newest = held.iter().take(NEWEST).last();
    let calendar = (1..NEWEST).fold(today, |m, _| m.previous()).min(LAST);
    newest.map_or(calendar, |v| calendar.min(Month::of_value(*v)))
}

/// Finishes the actions that stopped in the middle, with the wait bound of `hooks` and none of its halts: those are for
/// the action of the caller.
async fn finish_earlier(
    store: &Store,
    lock: &Lock,
    hooks: &Hooks<'_, u8>,
) -> Result<Vec<u64>, Error> {
    let mut hooks = Hooks {
        bound: hooks.bound,
        halt: None,
    };
    finish_locked(store, lock, &mut hooks).await
}

/// The first plan that writes a row, with its place in the list.
fn first_form(plans: &[Plan]) -> Option<(usize, &Form)> {
    plans
        .iter()
        .enumerate()
        .find_map(|(at, p)| p.form.as_ref().map(|form| (at, form)))
}

/// Runs `plans` one after the other under `lock`, each as one action with its row, and writes into each what its run
/// did. The forms that remove events share one pause of collect, from the first to the last of them. Before the step 0 of
/// each, and before its row, the room of a rewrite is read (docs/spec/flow.md#disk); a prune that gives up in the wait
/// for collect has written nothing either (docs/spec/collect.md#prune-pause). `Some`: an action stopped for room; the
/// plans before it are done, and it and the ones after it are not.
async fn carry_out(
    store: &Store,
    lock: &Lock,
    plans: &mut [Plan],
    hooks: &mut Hooks<'_, u8>,
) -> Result<Option<NoRoom>, Error> {
    let last = plans.iter().rposition(|p| p.form.is_some());
    let mut pause = None;
    let mut changed = false;
    for (at, plan) in plans.iter_mut().enumerate() {
        let Some(form) = plan.form.clone() else {
            // Nothing found, or only `samples` months: a drop of `samples` needs no row, and a run that stops before
            // it is done again whole by the next prune.
            if !plan.samples_months.is_empty() && !hooks.halted(|&s| s == 0).await {
                drop_partitions(store, lock, "samples", &plan.samples_months).await?;
            }
            continue;
        };
        if let Some(why) = room::refuses(store, &form).await? {
            free(pause).await;
            return Ok(Some(NoRoom {
                at,
                changed,
                run: None,
                why,
            }));
        }
        if form.removes_events() && pause.is_none() {
            pause = Some(Pause::take(store, hooks.bound.unwrap_or(STOP_WAIT)).await?);
        }
        let mut run = Run::start(store, lock, form).await?;
        changed = true;
        plan.id = Some(run.id);
        let ended = steps(store, lock, &mut pause, Some(at) == last, &mut run, hooks).await;
        plan.rows = run.rows;
        match ended {
            Ok(Some(rebuilds)) => plan.rebuilds = rebuilds,
            Ok(None) => return Ok(None),
            Err(Stop::NoRoom(why)) => {
                return Ok(Some(NoRoom {
                    at,
                    changed,
                    run: Some(run),
                    why,
                }));
            }
            Err(Stop::Failed(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// A rewrite that found no room (docs/spec/flow.md#disk) at the plan `at` of its action.
struct NoRoom {
    at: usize,
    /// The command wrote at least one row before it stopped.
    changed: bool,
    /// Its row, which stays `running` at its last step; `None` before its step 0, with no row.
    run: Option<Run>,
    why: String,
}

impl NoRoom {
    /// Exit 1, as a retry with room goes on (docs/spec/cli.md#exit-codes). With a list, the kinds before it are done.
    fn error(&self, action: &Action) -> Error {
        let detail = match &self.run {
            Some(run) => room::stopped(run, &self.why),
            None => room::refused(&self.why),
        };
        let kinds = match action {
            Action::Kinds { list, .. } if list.kinds().len() > 1 => {
                let (done, left) = list.kinds().split_at(self.at);
                let done = if done.is_empty() {
                    "none".to_owned()
                } else {
                    kinds::runs(done)
                };
                format!("; kinds done: {done}; kinds left: {}", kinds::runs(left))
            }
            _ => String::new(),
        };
        let nothing = if self.changed {
            ""
        } else {
            "; nothing was changed"
        };
        Error::PruneNoRoom {
            detail: format!("{detail}{kinds}{nothing}"),
            fix: room::fix(&action.flags()),
        }
    }
}

/// Why the steps of a run ended before `done`.
pub(super) enum Stop {
    Failed(Error),
    /// A rewrite found no room for its next partition (docs/spec/flow.md#disk): the row stays `running` at its last
    /// step, and the next prune or start of maintain with room goes on from there.
    NoRoom(String),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Failed(e)
    }
}

/// The checks that need no engine: a refusal is exit 2 and changes nothing.
fn refuse(action: &Action, confirm: Option<&str>, dry_run: bool) -> Result<(), Error> {
    match *action {
        Action::Before { month, since } => {
            whole_partitions(month)?;
            collected(month, since, "")?;
        }
        Action::Provenance {
            month,
            since,
            sightings,
        } => {
            whole_partitions(month)?;
            if sightings != Some(false) {
                collected(month, since, "provenance = \"all\" and ")?;
            }
        }
        Action::Kinds {
            ref list,
            to,
            ref stores,
            ..
        } => still_stored(
            list.kinds(),
            stores,
            to.map_or(Level::Skip, Poorer::level),
        )?,
        Action::Author(_) | Action::Id(_) => {}
    }
    let name = action.name();
    if !dry_run && confirm != Some(name.as_str()) {
        return Err(Error::PruneRefused {
            reason: match confirm {
                None => format!("prune deletes; outside a terminal it needs --confirm={name}"),
                Some(other) => format!("--confirm={other} is not the {} {name}", action.object()),
            },
            fix: format!("bigbrotr prune {} --confirm={name}", action.flags()),
        });
    }
    Ok(())
}

/// Refused while the file stores a kind of `kinds` at a level richer than `target`: collect would store the rows again.
/// `stores`: the level of each kind in the file. The refusal names every such kind.
fn still_stored(kinds: &[u16], stores: &[Level], target: Level) -> Result<(), Error> {
    let mut named = Vec::new();
    let mut keys = Vec::new();
    for level in [Level::Full, Level::Lean, Level::Meta] {
        let at: Vec<u16> = kinds
            .iter()
            .zip(stores)
            .filter(|(_, s)| **s == level && richness(level) > richness(target))
            .map(|(kind, _)| *kind)
            .collect();
        if !at.is_empty() {
            named.push(format!("{} as {}", kinds::named(&at), level_name(level)));
            keys.push(kinds::runs(&at));
        }
    }
    if named.is_empty() {
        return Ok(());
    }
    let rules: Vec<String> = keys
        .iter()
        .flat_map(|runs| runs.split(", "))
        .map(|run| format!("\"{run}\" = \"{}\"", level_name(target)))
        .collect();
    Err(Error::PruneRefused {
        reason: format!(
            "bigbrotr.toml still stores {}. Pruning these rows now would let collect store them again at that level. \
             Change [collect.kinds] first, then run prune",
            named.join(" and ")
        ),
        fix: format!(
            "{}   (then: bigbrotr config check, docker compose restart collect)",
            rules.join(", ")
        ),
    })
}

/// A drop removes whole partitions: before 2020 and from 2040 each `created_at` is in one partition.
fn whole_partitions(month: Month) -> Result<(), Error> {
    if month < FIRST {
        return Err(Error::PruneRefused {
            reason: format!(
                "--before {month}: every created_at before 2020 is one partition of the record, and prune drops whole \
                 partitions"
            ),
            fix: "bigbrotr prune --before 2020-01 (or a later month)".to_owned(),
        });
    }
    if month > LAST {
        return Err(Error::PruneRefused {
            reason: format!(
                "--before {month}: every created_at from 2040 is one partition of the record, and prune drops whole \
                 partitions"
            ),
            fix: "bigbrotr prune --before 2040-01 (or an earlier month)".to_owned(),
        });
    }
    Ok(())
}

/// Refused while `since` asks history for a month before `month`: history would fetch the rows again. `also` names
/// the other key that makes the file collect them.
fn collected(month: Month, since: History, also: &str) -> Result<(), Error> {
    let asks = match since {
        History::All => Some("since = \"all\" asks"),
        History::LiveOnly => None,
        History::From(s) => (s < month.start_s()).then_some("since asks"),
    };
    match asks {
        Some(written) => Err(Error::PruneRefused {
            reason: format!(
                "bigbrotr.toml still collects this period: {also}{written} history for months before {month}. \
                 Deleting them now would let history fetch them again. Move since forward first, then run prune"
            ),
            fix: format!(
                "since = \"{month}-01\"   (then: bigbrotr config check, docker compose restart collect)"
            ),
        }),
        None => Ok(()),
    }
}

/// The user of the store may drop partitions of each table: `collect` and `census` may not, and a `prune_log` row that
/// they could write would mark months removed that no step removes.
async fn can_drop(store: &Store) -> Result<(), Error> {
    let ch = store.clickhouse();
    for table in TABLES {
        let granted: u8 = ch
            .query(&format!("CHECK GRANT ALTER DELETE ON `{table}`"))
            .fetch_one()
            .await
            .map_err(ch_error("check the grant to drop partitions"))?;
        if granted != 1 {
            let user: String = ch
                .query("SELECT currentUser()")
                .fetch_one()
                .await
                .map_err(ch_error("read the user"))?;
            return Err(Error::PruneRefused {
                reason: format!(
                    "the ClickHouse user {user} may not drop partitions of {table}; only the admin user prunes"
                ),
                fix: "run bigbrotr prune with the admin user in BIGBROTR_CLICKHOUSE_URL".to_owned(),
            });
        }
    }
    Ok(())
}

/// What one `prune_log` row removes or rewrites, read from the engine before it runs, then what its run did.
#[derive(Default)]
struct Plan {
    /// The row to log; `None` with nothing to remove, or with only `samples` months.
    form: Option<Form>,
    /// A drop: the months removed. The other forms: the partitions touched.
    months: Vec<u32>,
    samples_months: Vec<u32>,
    rows: u64,
    bytes: u64,
    events: Option<u64>,
    /// `--to`: the levels above the target that the rows have now, richest first.
    levels: Vec<String>,
    /// The id of the row, once it is written.
    id: Option<u64>,
    /// The rebuild jobs that the run queued.
    rebuilds: Vec<String>,
}

impl Action {
    /// What the action removes: one plan, or with `--kinds` one per kind of the list, in its order.
    async fn plans(&self, store: &Store) -> Result<Vec<Plan>, Error> {
        let plan = match self {
            Action::Before { month, .. } => Plan::months(store, *month).await,
            Action::Provenance { month, .. } => provenance::plan(store, *month).await,
            Action::Kinds {
                list, to, before, ..
            } => return Plan::kinds(store, list, *to, *before).await,
            Action::Author(pubkey) => keys::plan(store, Select::Author(*pubkey)).await,
            Action::Id(id) => keys::plan(store, Select::Id(*id)).await,
        };
        Ok(vec![plan?])
    }

    fn doc(
        &self,
        plans: Vec<Plan>,
        dry_run: bool,
        finished: Vec<u64>,
        free_bytes: Option<u64>,
    ) -> PruneDoc {
        let union = |of: fn(&Plan) -> &[u32]| {
            let mut all: Vec<u32> = plans.iter().flat_map(|p| of(p).iter().copied()).collect();
            all.sort_unstable();
            all.dedup();
            all
        };
        let mut rebuilds: Vec<String> = plans.iter().flat_map(|p| p.rebuilds.clone()).collect();
        rebuilds.sort_unstable();
        rebuilds.dedup();
        let plan = Plan {
            months: vec![202_411, 202_412],
            rows: 1_000,
            bytes: 412_000_000_000,
            ..Plan::default()
        };
        let action = before(Month::parse("2025-01").unwrap(), History::LiveOnly);
        let mut doc = action.doc(vec![plan], true, Vec::new(), None);
        for free in [None, Some(412_000_000_000)] {
            doc.free_bytes = free;
            let text = doc.render(Marks::PIPE);
            let line = text.lines().find(|l| l.contains("--drop-removed")).unwrap();
            assert!(line.ends_with(": bigbrotr rebuild <table> --drop-removed"));
            assert!(spec.lines().any(|l| l == line), "{line}");
        }
    }

    // Property: refused (exit 2) while since asks history for a second before the month, or the confirmation is not
    // the month; a since at the month itself, live only, or a dry run without confirmation pass. Source of truth:
    // docs/spec/config.md#prune (the stop while since asks history for months before M).
    #[test]
    fn refusal_rules() {
        let m = Month::parse("2025-01").unwrap();
        let start = m.start_s();
        let refused = |since, confirm, dry| refuse(&before(m, since), confirm, dry).is_err();
        assert!(refused(History::All, Some("2025-01"), false));
        assert!(refused(History::All, None, true));
        assert!(refused(
            History::From(start - 86_400),
            Some("2025-01"),
            false
        ));
        assert!(!refused(History::From(start), Some("2025-01"), false));
        assert!(!refused(History::LiveOnly, Some("2025-01"), false));
        assert!(!refused(History::LiveOnly, None, true));
        assert!(refused(History::LiveOnly, None, false));
        assert!(refused(History::LiveOnly, Some("2024-12"), false));
        let early = Month::parse("2019-12").unwrap();
        assert!(refuse(&before(early, History::LiveOnly), Some("2019-12"), false).is_err());
        let late = Month::parse("2040-02").unwrap();
        assert!(refuse(&before(late, History::LiveOnly), Some("2040-02"), false).is_err());
        let last = Month::parse("2040-01").unwrap();
        assert!(refuse(&before(last, History::LiveOnly), Some("2040-01"), false).is_ok());
    }

    // Property: `--provenance --before M` refuses while `provenance = "all"` (or unread) and since asks history for
    // months before M, and passes with provenance off; `--kinds` refuses while the file stores a kind of it richer than
    // the target (skip for a removal), at the boundary of equal levels it passes; the confirmation is the list as typed,
    // the npub or the hex id. Source of truth: docs/spec/config.md#prune (the three stops), docs/spec/cli.md#prune
    // (name).
    #[test]
    fn refusals_of_the_v05_forms() {
        let m = Month::parse("2025-01").unwrap();
        let provenance = |since, sightings| Action::Provenance {
            month: m,
            since,
            sightings,
        };
        assert!(
            refuse(
                &provenance(History::All, Some(true)),
                Some("2025-01"),
                false
            )
            .is_err()
        );
        assert!(refuse(&provenance(History::All, None), Some("2025-01"), false).is_err());
        assert!(
            refuse(
                &provenance(History::All, Some(false)),
                Some("2025-01"),
                false
            )
            .is_ok()
        );
        assert!(
            refuse(
                &provenance(History::From(m.start_s()), Some(true)),
                Some("2025-01"),
                false
            )
            .is_ok()
        );
        let kind = |to, stores| Action::Kinds {
            list: KindList::parse("4").unwrap(),
            to,
            before: None,
            stores: vec![stores],
        };
        for (to, stores, ok) in [
            (Some(Poorer::Lean), Level::Full, false),
            (Some(Poorer::Lean), Level::Lean, true),
            (Some(Poorer::Lean), Level::Meta, true),
            (Some(Poorer::Meta), Level::Lean, false),
            (Some(Poorer::Meta), Level::Meta, true),
            (None, Level::Meta, false),
            (None, Level::Skip, true),
        ] {
            assert_eq!(
                refuse(&kind(to, stores), Some("4"), false).is_ok(),
                ok,
                "{to:?} {stores:?}"
            );
        }
        assert!(refuse(&kind(None, Level::Skip), Some("5"), false).is_err());
        let pubkey = PubKey([7; 32]);
        let npub = Action::Author(pubkey).name();
        assert!(npub.starts_with("npub1"), "{npub}");
        assert!(refuse(&Action::Author(pubkey), Some(&npub), false).is_ok());
        assert!(refuse(&Action::Author(pubkey), Some(&hex::encode([7; 32])), false).is_err());
        let id = Action::Id(EventId([9; 32]));
        assert!(refuse(&id, Some(&hex::encode([9; 32])), false).is_ok());
        assert!(refuse(&id, None, true).is_ok());
    }

    // Property: the refusal of a list names each kind that the file stores richer than the target, with its level,
    // consecutive ones as a range, and gives the rule of each; a kind at the target is not named; another order or
    // another spelling of the list confirms nothing. Source of truth: docs/spec/config.md#prune (the stop of `--kinds`),
    // docs/spec/config.md#kinds (the left side of a rule: a number or a range), docs/spec/cli.md#prune ("the kinds as
    // typed").
    #[test]
    fn list_refusals_name_each_kind() {
        let list = |stores: Vec<Level>| Action::Kinds {
            list: KindList::parse("4,1059,30000-30002").unwrap(),
            to: Some(Poorer::Meta),
            before: None,
            stores,
        };
        let stored = list(vec![
            Level::Full,
            Level::Meta,
            Level::Lean,
            Level::Lean,
            Level::Skip,
        ]);
        let Err(Error::PruneRefused { reason, fix }) =
            refuse(&stored, Some("4,1059,30000-30002"), false)
        else {
            panic!("not refused")
        };
        assert!(
            reason.starts_with(
                "bigbrotr.toml still stores kind 4 as full and kinds 30000-30001 as lean. "
            ),
            "{reason}"
        );
        assert!(!reason.contains("1059"), "{reason}");
        assert_eq!(
            fix,
            "\"4\" = \"meta\", \"30000-30001\" = \"meta\"   (then: bigbrotr config check, docker compose restart \
             collect)"
        );
        let meta = list(vec![Level::Meta; 5]);
        assert!(refuse(&meta, Some("4,1059,30000-30002"), false).is_ok());
        for other in ["4", "1059,4,30000-30002", "4,1059,30000,30001,30002", ""] {
            assert!(refuse(&meta, Some(other), false).is_err(), "{other}");
        }
    }

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Cli::try_parse_from(std::iter::once("prune").chain(args.iter().copied())).map(|c| c.args)
    }

    // Property: the grammar of docs/spec/cli.md#prune: one form, `--to` only with `--kinds`, `--provenance` only
    // with `--before`, `--before` with `--kinds` but not with `--author` or `--id`, and no two of the event forms; an
    // empty list is no list, never every kind, and the singular `--kind` is no flag; a
    // reference that does not decode or names another kind of object is a refusal (exit 2) whose reason never holds
    // the input, also for an `nsec1…` key and a value over 1 KiB. Source of truth: the grammar block of
    // docs/spec/cli.md#prune, docs/spec/cli.md#grammar (the reference forms), the examples of NIP-19 (the npub and
    // nsec of its text) and docs/spec/security.md#input-limits.
    #[test]
    fn grammar_and_references() {
        for ok in [
            &["--before", "2025-01"][..],
            &["--provenance", "--before", "2025-01"],
            &["--kinds", "4"],
            &["--kinds", "4,1059", "--to", "lean"],
            &["--kinds", "30000-30099", "--to", "meta", "--before", "2025-01"],
            &["--author", "npub1x"],
            &["--id", "note1x"],
        ] {
            assert!(parse(ok).is_ok(), "{ok:?}");
        }
        for wrong in [
            &[][..],
            &["--provenance"],
            &["--to", "lean"],
            &["--kinds", "4", "--to", "full"],
            &["--kinds", "70000"],
            &["--kinds", ""],
            &["--kinds", "4", "--kinds", "5"],
            &["--kind", "4"],
            &["--kinds", "4", "--author", "x"],
            &["--author", "x", "--id", "y"],
            &["--author", "x", "--before", "2025-01"],
            &["--id", "x", "--before", "2025-01"],
            &["--provenance", "--before", "2025-01", "--kinds", "4"],
            &["--dry-run"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        let mut args = parse(&["--kinds", "4,7", "--to", "lean", "--before", "2025-01"]).unwrap();
        assert_eq!(args.name(), "4,7");
        assert!(args.action().is_err(), "the levels of the file were not read");
        args.stores = Some(vec![Level::Lean]);
        assert!(args.action().is_err(), "the level of one kind was not read");
        args.stores = Some(vec![Level::Lean; 2]);
        let action = args.action().unwrap();
        assert_eq!(
            action,
            Action::Kinds {
                list: KindList::parse("4,7").unwrap(),
                to: Some(Poorer::Lean),
                before: Month::parse("2025-01").ok(),
                stores: vec![Level::Lean; 2]
            }
        );
        assert_eq!(action.flags(), "--kinds 4,7 --to lean --before 2025-01");
        let hex = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
        for given in [hex, npub] {
            let args = parse(&["--author", given]).unwrap();
            assert_eq!(args.action().unwrap(), Action::Author(PubKey(hex_32(hex))));
            assert_eq!(args.name(), npub);
        }
        let args = parse(&["--id", hex]).unwrap();
        assert_eq!(args.action().unwrap(), Action::Id(EventId(hex_32(hex))));
        assert_eq!(args.name(), hex);
        let note = nip19::encode(&Input::Event(EventId([5; 32])));
        let address = format!("30023:{hex}:x");
        let secret = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        let long = "a".repeat(2_000);
        for (flag, given) in [
            ("--author", secret),
            ("--id", secret),
            ("--author", long.as_str()),
            ("--id", npub),
            ("--author", note.as_str()),
            ("--id", address.as_str()),
            ("--author", "x' OR 1=1 --"),
        ] {
            let args = parse(&[flag, given]).unwrap();
            let e = args.action().unwrap_err();
            assert_eq!(e.exit_code(), 2, "{flag} {given}");
            let text = format!("{e} {e:?}");
            assert!(!text.contains(given), "{text}");
            assert_eq!(args.name(), "");
        }
    }

    fn hex_32(text: &str) -> [u8; 32] {
        hex::decode(text).unwrap().try_into().unwrap()
    }

    // Property: each form reads back from its `what` and `arg` as it was written, and an arg of another shape or an
    // unknown form reads as none. Source of truth: the arg shapes of docs/spec/data.md#small-record.
    #[test]
    fn rows_read_back() {
        let m = Month::parse("2025-01").ok();
        let forms = [
            Form::Months(vec![202_411, 202_412]),
            Form::Keep(202_411),
            Form::Provenance(vec![0, 202_001]),
            Form::Keys(Select::Kind {
                kind: 4,
                before: None,
            }),
            Form::Keys(Select::Kind { kind: 4, before: m }),
            Form::Keys(Select::Author(PubKey([1; 32]))),
            Form::Keys(Select::Id(EventId([2; 32]))),
            Form::Level(Rewrite {
                kind: 30_023,
                to: Poorer::Meta,
                before: m,
            }),
        ];
        for form in forms {
            assert_eq!(
                Form::parse(form.what(), &form.arg()),
                Some(form.clone()),
                "{}",
                form.arg()
            );
        }
        assert_eq!(
            Form::Keys(Select::Kind { kind: 4, before: m }).arg(),
            r#"{"kinds":[4],"before":202501}"#
        );
        assert_eq!(
            Form::Keys(Select::Id(EventId([2; 32]))).arg(),
            format!("[\"{}\"]", hex::encode([2; 32]))
        );
        assert_eq!(Form::parse("kind", "[4]"), None);
        assert_eq!(Form::Keep(202_411).arg(), "[202411]");
        // One round of `keep` removes one month.
        assert_eq!(Form::parse("keep", "[202411,202412]"), None);
        assert_eq!(Form::parse("keep", "[]"), None);
        assert_eq!(Form::parse("author", "\"zz\""), None);
    }
}
