//! `bigbrotr prune` (docs/spec/cli.md#prune, docs/spec/config.md#prune, docs/spec/data.md#prune): each form runs the
//! steps of docs/spec/data.md#prune-restart under the advisory lock `prune`. `--before YYYY-MM` drops the whole
//! `created_at` months before a month from `sightings` and `events`, and the `asked_at` months before it from `samples`
//! (this module); `--provenance --before` drops the months of `sightings` only (`provenance`); `--kind`, `--author` and
//! `--id` delete the events that they find by their keys, with their sightings (`keys`); `--kind --to lean|meta`
//! writes the rows of a kind again at a poorer level (`level`). The `prune_log` row is written first, so a removed
//! window answers `unknown` with the reason `removed` from step 0 on. A drop waits for no go-ahead of the governor: it
//! is the way out of a full disk (docs/spec/flow.md#disk). Every form that removes events runs its steps inside the
//! pause of collect (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause`, a new token of the collect
//! fence, and a writer of collect that has stopped.

mod keys;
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
use crate::{Error, Store, ch_error};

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
    /// No content, signature or tags but d and expiration; id, author, kind and time stay
    Meta,
}

impl Poorer {
    pub(crate) fn level(self) -> Level {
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
        .args(["before", "kind", "author", "id"])
))]
pub struct Args {
    /// Drop the whole created_at months before this month; with --kind, only its rows before it
    #[arg(long, value_name = "YYYY-MM", value_parser = Month::parse)]
    pub before: Option<Month>,
    /// With --before: drop only the sightings of those months; the events stay
    #[arg(long, requires = "before", conflicts_with_all = ["kind", "author", "id"])]
    pub provenance: bool,
    /// Remove the stored rows of this kind, with their sightings
    #[arg(long, value_name = "N", conflicts_with_all = ["author", "id"])]
    pub kind: Option<u16>,
    /// With --kind: keep its rows at this poorer level in place of removing them
    #[arg(long, value_name = "LEVEL", value_enum, requires = "kind")]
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
    /// The month, the kind, the npub or the id again, to confirm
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
    /// The level at which the file stores the kind of `--kind` (docs/spec/config.md#kinds). The binary reads the
    /// file and sets it; `None` refuses `--kind`.
    #[arg(skip)]
    pub stores: Option<Level>,
}

impl Args {
    /// The action of these arguments, with the facts of the file that its refusals need. A reference that does not
    /// decode, or a fact that the binary did not set, is a refusal (exit 2) that changes nothing.
    pub fn action(&self) -> Result<Action, Error> {
        if let Some(kind) = self.kind {
            let stores = self.stores.ok_or_else(|| Error::PruneRefused {
                reason: format!(
                    "the level of kind {kind} in [collect.kinds] of bigbrotr.toml was not read, so prune cannot tell \
                     whether collect would store these rows again"
                ),
                fix: "bigbrotr config check".to_owned(),
            })?;
            return Ok(Action::Kind {
                kind,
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
                reason: "prune needs a form: --before, --kind, --author or --id".to_owned(),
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

    /// The name that confirms the action (docs/spec/cli.md#prune): the month, the kind, the npub or the id; empty for
    /// a reference that does not decode, which `action` refuses.
    pub fn name(&self) -> String {
        if let Some(kind) = self.kind {
            return kind.to_string();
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `--before M`.
    Before { month: Month, since: History },
    /// `--provenance --before M`. `sightings`: whether `provenance = "all"`; `None` is taken as `all`.
    Provenance {
        month: Month,
        since: History,
        sightings: Option<bool>,
    },
    /// `--kind N [--to lean|meta] [--before M]`; `stores`: the level of kind N in the file.
    Kind {
        kind: u16,
        to: Option<Poorer>,
        before: Option<Month>,
        stores: Level,
    },
    /// `--author <pubkey>`.
    Author(PubKey),
    /// `--id <ref>`.
    Id(EventId),
}

impl Action {
    /// The name that confirms it.
    pub fn name(&self) -> String {
        match *self {
            Action::Before { month, .. } | Action::Provenance { month, .. } => month.to_string(),
            Action::Kind { kind, .. } => kind.to_string(),
            Action::Author(pubkey) => npub(pubkey),
            Action::Id(id) => hex::encode(id.0),
        }
    }

    /// What the name is, in the words of a refusal.
    fn object(&self) -> &'static str {
        match self {
            Action::Before { .. } | Action::Provenance { .. } => "month",
            Action::Kind { .. } => "kind",
            Action::Author(_) => "npub",
            Action::Id(_) => "id",
        }
    }

    /// The flags of the command, for a fix.
    pub fn flags(&self) -> String {
        match *self {
            Action::Before { month, .. } => format!("--before {month}"),
            Action::Provenance { month, .. } => format!("--provenance --before {month}"),
            Action::Kind {
                kind, to, before, ..
            } => {
                let mut flags = format!("--kind {kind}");
                if let Some(to) = to {
                    let _ = write!(flags, " --to {}", to.as_str());
                }
                if let Some(before) = before {
                    let _ = write!(flags, " --before {before}");
                }
                flags
            }
            Action::Author(pubkey) => format!("--author {}", npub(pubkey)),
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
    /// (`--kind --to`), `author` or `id`.
    pub what: String,
    /// The first month kept, `YYYY-MM`, of `--before`; `null` without it.
    pub before: Option<String>,
    /// The kind of `--kind`.
    pub kind: Option<u16>,
    /// The level of `--to`: `lean` or `meta`.
    pub to: Option<String>,
    /// The levels above `--to` that the rows of the kind have now, richest first.
    pub from: Vec<String>,
    /// The level at which `bigbrotr.toml` stores the kind of `--kind`.
    pub stores: Option<String>,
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
    /// The `prune_log` id of this action; `null` in a dry run, with nothing to remove, or with no `created_at` month
    /// to drop (a drop of `samples` alone needs no marker).
    pub id: Option<u64>,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this run finished first.
    pub finished: Vec<u64>,
    /// The jobs queued for maintain: one `rebuild:<locator>` per locator that the action changed.
    pub rebuilds: Vec<String>,
    /// Free bytes of the record volume after the action; `null` in a dry run.
    pub free_bytes: Option<u64>,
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
        let plan = Plan::read(store, &action).await?;
        if let Some(form) = &plan.form {
            room::admit(store, form).await?;
        }
        return Ok(plan.doc(&action, true, None, Vec::new(), Vec::new(), None));
    }
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let mut finish = Hooks {
        bound: hooks.bound,
        halt: None,
    };
    let finished = finish_locked(store, &lock, &mut finish).await?;
    let plan = Plan::read(store, &action).await?;
    let Some(form) = plan.form.clone() else {
        // Nothing found, or only `samples` months: a drop of `samples` needs no row, and a run that stops before it
        // is done again whole by the next prune.
        if !hooks.halted(|&s| s == 0).await {
            drop_partitions(store, &lock, "samples", &plan.samples_months).await?;
        }
        lock.release().await?;
        let free = if plan.samples_months.is_empty() {
            None
        } else {
            Some(crate::disk::volume(store).await?.free)
        };
        return Ok(plan.doc(&action, false, None, finished, Vec::new(), free));
    };
    // Before the row of step 0: a rewrite with no room and a prune that gives up in the wait have written nothing
    // (docs/spec/flow.md#disk, docs/spec/collect.md#prune-pause).
    room::admit(store, &form).await?;
    let pause = if form.removes_events() {
        Some(Pause::take(store, hooks.bound.unwrap_or(STOP_WAIT)).await?)
    } else {
        None
    };
    let mut run = Run::start(store, &lock, form).await?;
    let rebuilds = match steps(store, &lock, pause, &mut run, &mut hooks).await {
        Ok(rebuilds) => rebuilds,
        // Not enough disk: exit 1, as a retry with room goes on (docs/spec/cli.md#exit-codes).
        Err(Stop::NoRoom(reason)) => {
            lock.release().await?;
            return Err(room::stopped(&run, &reason));
        }
        Err(Stop::Failed(e)) => return Err(e),
    };
    lock.release().await?;
    let free = crate::disk::volume(store).await?.free;
    Ok(Plan {
        rows: run.rows,
        ..plan
    }
    .doc(&action, false, Some(run.id), finished, rebuilds, Some(free)))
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
        Action::Kind {
            kind, to, stores, ..
        } => {
            let target = to.map_or(Level::Skip, Poorer::level);
            if richness(stores) > richness(target) {
                return Err(Error::PruneRefused {
                    reason: format!(
                        "bigbrotr.toml still stores kind {kind} as {}. Pruning its rows now would let collect store \
                         them again at that level. Change [collect.kinds] first, then run prune",
                        level_name(stores)
                    ),
                    fix: format!(
                        "\"{kind}\" = \"{}\"   (then: bigbrotr config check, docker compose restart collect)",
                        level_name(target)
                    ),
                });
            }
        }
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

/// What an action removes or rewrites, read from the engine before it runs.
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
}

impl Plan {
    async fn read(store: &Store, action: &Action) -> Result<Plan, Error> {
        match *action {
            Action::Before { month, .. } => Plan::months(store, month).await,
            Action::Provenance { month, .. } => provenance::plan(store, month).await,
            Action::Kind {
                kind,
                to: None,
                before,
                ..
            } => keys::plan(store, Select::Kind { kind, before }).await,
            Action::Kind {
                kind,
                to: Some(to),
                before,
                ..
            } => level::plan(store, Rewrite { kind, to, before }).await,
            Action::Author(pubkey) => keys::plan(store, Select::Author(pubkey)).await,
            Action::Id(id) => keys::plan(store, Select::Id(id)).await,
        }
    }

    /// What a drop before `month` removes, from the active parts of `system.parts`.
    async fn months(store: &Store, month: Month) -> Result<Plan, Error> {
        let parts = parts(store, &TABLES).await?;
        let before = |table: &str, v: u32| match table {
            "samples" => v < month.value(),
            _ => v == BEFORE_2020 || (v != FROM_2040 && v < month.value()),
        };
        let gone: Vec<&Part> = parts.iter().filter(|p| before(&p.table, p.value)).collect();
        let mut samples_months: Vec<u32> = gone
            .iter()
            .filter(|p| p.table == "samples")
            .map(|p| p.value)
            .collect();
        samples_months.sort_unstable();
        samples_months.dedup();
        // The months of the marker run without a hole from the oldest month removed to the month before `month`, so
        // the first month kept is the one after the last month of the row: a restart reads it from there.
        // A `samples` month needs no marker (docs/spec/data.md#prune): only `events` and `sightings` start it, so no
        // event month that held nothing reads `removed`.
        let record: Vec<&&Part> = gone.iter().filter(|p| p.table != "samples").collect();
        let oldest = record.iter().map(|p| p.value.max(FIRST.value())).min();
        let mut months = Vec::new();
        if record.iter().any(|p| p.value == BEFORE_2020) {
            months.push(BEFORE_2020);
        }
        if let Some(oldest) = oldest {
            let mut m = Month::of_value(oldest);
            while m < month {
                months.push(m.value());
                m = m.next();
            }
        }
        Ok(Plan {
            form: (!months.is_empty()).then(|| Form::Months(months.clone())),
            months,
            samples_months,
            rows: gone.iter().map(|p| p.rows).sum(),
            bytes: gone.iter().map(|p| p.bytes).sum(),
            ..Plan::default()
        })
    }

    fn doc(
        self,
        action: &Action,
        dry_run: bool,
        id: Option<u64>,
        finished: Vec<u64>,
        rebuilds: Vec<String>,
        free_bytes: Option<u64>,
    ) -> PruneDoc {
        let mut doc = PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            what: String::new(),
            before: None,
            kind: None,
            to: None,
            from: self.levels,
            stores: None,
            author: None,
            event: None,
            dry_run,
            months: self.months,
            samples_months: self.samples_months,
            events: self.events,
            rows: self.rows,
            bytes: self.bytes,
            id,
            finished,
            rebuilds,
            free_bytes,
        };
        match *action {
            Action::Before { month, .. } => {
                doc.what = "months".to_owned();
                doc.before = Some(month.to_string());
            }
            Action::Provenance { month, .. } => {
                doc.what = "provenance".to_owned();
                doc.before = Some(month.to_string());
            }
            Action::Kind {
                kind,
                to,
                before,
                stores,
            } => {
                doc.what = if to.is_some() { "level" } else { "kind" }.to_owned();
                doc.kind = Some(kind);
                doc.to = to.map(|t| t.as_str().to_owned());
                doc.before = before.map(|m| m.to_string());
                doc.stores = Some(level_name(stores).to_owned());
            }
            Action::Author(pubkey) => {
                doc.what = "author".to_owned();
                doc.author = Some(npub(pubkey));
            }
            Action::Id(id) => {
                doc.what = "id".to_owned();
                doc.event = Some(hex::encode(id.0));
            }
        }
        doc
    }
}

/// The first month kept by an action whose marker holds `months`: the month after its last one.
fn kept_from(months: &[u32]) -> Option<Month> {
    match months.iter().max() {
        None => None,
        Some(&BEFORE_2020) => Some(FIRST),
        Some(&v) => Some(Month::of_value(v).next()),
    }
}

/// The active parts of one partition of a table, summed.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct Part {
    table: String,
    value: u32,
    rows: u64,
    bytes: u64,
}

async fn parts(store: &Store, tables: &[&str]) -> Result<Vec<Part>, Error> {
    store
        .clickhouse()
        .query(
            "SELECT table, toUInt32(partition_id) AS value, sum(rows) AS rows, sum(bytes_on_disk) AS bytes FROM system.parts \
             WHERE active AND database = currentDatabase() AND has(?, table) GROUP BY table, value",
        )
        .bind(tables)
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions"))
}

/// The bytes that the compaction of each partition of `table` frees once `removed` rows of it are gone, an estimate:
/// the compressed bytes of `columns` (every column when empty) in the active parts of the partition, times the share
/// of its rows removed. A compact part, a small one, keeps its columns in one file and sizes none of them: its whole
/// bytes count. `removed`: partition value and rows.
async fn freed(
    store: &Store,
    table: &str,
    columns: &[&str],
    removed: &[(u32, u64)],
) -> Result<u64, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Sized {
        value: u32,
        rows: u64,
        bytes: u64,
    }
    let sized: Vec<Sized> = store
        .clickhouse()
        .query(
            "SELECT toUInt32(partition_id) AS value, sum(rows) AS rows, sum(bytes) AS bytes FROM ( \
               SELECT partition_id, name, any(rows) AS rows, \
                 if(any(part_type) = 'Compact', any(data_compressed_bytes), sum(column_data_compressed_bytes)) AS bytes \
               FROM system.parts_columns WHERE active AND database = currentDatabase() AND table = ? \
                 AND (empty(?) OR has(?, column)) GROUP BY partition_id, name) \
             GROUP BY value",
        )
        .bind(table)
        .bind(columns)
        .bind(columns)
        .fetch_all()
        .await
        .map_err(ch_error(format!("read the column sizes of {table}")))?;
    Ok(removed
        .iter()
        .filter_map(|&(value, n)| {
            let p = sized.iter().find(|s| s.value == value && s.rows > 0)?;
            let share = u128::from(p.bytes) * u128::from(n.min(p.rows)) / u128::from(p.rows);
            u64::try_from(share).ok()
        })
        .sum())
}

/// The advisory lock `prune`, on a PostgreSQL session of its own that holds it until `release`; a crash or an error
/// ends the session and frees it. So do a PostgreSQL restart and a terminated backend while the action runs: then a
/// second action can take it, and this one must stop: each function that changes the record, the row or the job
/// queue takes the lock and calls `prove` before its statement, so no caller can leave the proof out.
struct Lock(JobLock);

impl Lock {
    /// `Err(PruneRunning)` while another process holds it, which names each `running` row: a rewrite with no room
    /// waits, and no process runs it (docs/spec/data.md#prune-restart).
    async fn take(store: &Store) -> Result<Lock, Error> {
        if let Some(lock) = JobLock::try_take(store, Key::PRUNE).await? {
            return Ok(Lock(lock));
        }
        let mut named = Vec::new();
        let mut runs = false;
        for r in Run::running(store).await? {
            if room::waits(store, &r).await?.is_some() {
                named.push(format!("{}, waits for room", r.progress()));
            } else {
                runs = true;
                named.push(format!("{}, in another process", r.progress()));
            }
        }
        if !runs {
            named.insert(0, "another process holds the prune lock".to_owned());
        }
        Err(Error::PruneRunning {
            detail: named.join("; "),
        })
    }

    /// Proves that the lock is still held (docs/spec/data.md#prune-restart). The client never connects again and
    /// only `release` frees the lock on its session, so an answer proves that the session has held the lock since
    /// `take`. With no answer (a PostgreSQL restart, a terminated backend) another action can hold the lock now, so
    /// this one stops with exit 1 and leaves the row as logged: the next start finishes it.
    async fn prove(&self) -> Result<(), Error> {
        self.0
            .prove("prove the prune lock: its session ended, so another action can run; this one stopped")
            .await
    }

    /// Frees the lock before the session ends, so that the next action of this process takes it at once.
    async fn release(self) -> Result<(), Error> {
        self.0.release("free the prune lock").await
    }
}

/// Runs the next steps of every action that stopped in the middle (`prune_log` `running`): maintain calls it at start,
/// before its first job (docs/spec/data.md#prune-restart). Returns the ids it finished; `Err(PruneRunning)` while
/// the action still runs in another process; `Err(CollectNotStopped)` when the writer of collect has not stopped in
/// 300 s, with each row as it was.
pub async fn finish_running(store: &Store) -> Result<Vec<u64>, Error> {
    finish_running_with(store, Hooks::default()).await
}

/// `finish_running` with the hooks of a test: a `Halt` at step `s` acts once step `s` of a row is logged; `bound` in
/// place of the 300 s of the wait for the writer of collect to stop.
pub async fn finish_running_with(
    store: &Store,
    mut hooks: Hooks<'_, u8>,
) -> Result<Vec<u64>, Error> {
    if Run::running(store).await?.is_empty() {
        return Ok(Vec::new());
    }
    // A user that may not drop changes nothing, the pause and the fence token included.
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let finished = finish_locked(store, &lock, &mut hooks).await?;
    lock.release().await?;
    Ok(finished)
}

/// Under the lock, the `running` rows are actions that stopped: none runs now. A row whose steps remove events runs
/// inside a pause of its own, which its end proves and frees; at the bound of its wait the error returns with the row
/// as it was (docs/spec/collect.md#prune-pause, steps 3 and 4).
async fn finish_locked(
    store: &Store,
    lock: &Lock,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Vec<u64>, Error> {
    let mut finished = Vec::new();
    for mut run in Run::running(store).await? {
        // A rewrite with no room waits, and its row stays `running`: a drop under the same full disk, and the start
        // of maintain, must not wait for it (docs/spec/flow.md#disk: "the guards must not block the way out").
        if let Some(reason) = room::waits(store, &run).await? {
            tracing::warn!(id = run.id, step = run.step, %reason, "a prune waits for room: its row stays running");
            continue;
        }
        let pause = if run.form.removes_events() {
            Some(Pause::take(store, hooks.bound.unwrap_or(STOP_WAIT)).await?)
        } else {
            None
        };
        tracing::info!(
            id = run.id,
            step = run.step,
            "finishing a prune that stopped in the middle"
        );
        match steps(store, lock, pause, &mut run, hooks).await {
            Ok(_) => finished.push(run.id),
            Err(Stop::NoRoom(reason)) => {
                tracing::warn!(id = run.id, step = run.step, %reason, "a prune waits for room: its row stays running");
            }
            Err(Stop::Failed(e)) => return Err(e),
        }
    }
    Ok(finished)
}

/// Whether a session holds the advisory lock `prune_pause` of this database: collect pauses while one does
/// (docs/spec/collect.md#prune-pause).
pub async fn pause_held(store: &Store) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            lock::held(pg, &Key::PRUNE_PAUSE).await
        })
        .await
}

/// The pause of collect (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause` on a PostgreSQL session of
/// its own, taken under the lock `prune`. A crash or a dropped `Pause` ends the session and frees it, so collect never
/// waits for a dead prune.
struct Pause(JobLock);

impl Pause {
    /// Takes `prune_pause`, replaces the token of the collect fence, then waits until the writer of collect has
    /// stopped. At `bound`, or at an error after the take, it frees the lock and returns the error: no step has run.
    async fn take(store: &Store, bound: Duration) -> Result<Pause, Error> {
        let pause = Pause(JobLock::take(store, Key::PRUNE_PAUSE).await?);
        // The token before the first read of the collect lock: a writer that takes its lock after that read finds
        // the new token, and one that took it before is the holder that the wait sees (docs/spec/collect.md#collect-fence).
        let stopped = async {
            store.fence_collect().await?;
            writer_stopped(store, bound).await
        };
        match stopped.await {
            Ok(()) => Ok(pause),
            Err(e) => {
                pause.free().await;
                Err(e)
            }
        }
    }

    /// Frees the lock on its session and proves that this session held it from `take` on: PostgreSQL frees a session
    /// lock only at the unlock or at the end of the session, and this client never connects again. An error (the
    /// answer false, or a session that ended) means that collect could resume while the steps ran: the caller writes
    /// no `done`, and the next start finishes the row inside a new pause (docs/spec/collect.md#prune-pause, step 4).
    async fn prove(self) -> Result<(), Error> {
        self.0
            .release(
                "prove the pause of collect: its session did not hold it to the end, so collect could resume during \
                 the steps with a map that holds a removed id; the row stays running and the next prune or start of \
                 maintain finishes it",
            )
            .await
    }

    /// Frees the lock on its session where no step ran. An error means that the session has ended, and the lock
    /// with it.
    async fn free(self) {
        if let Err(e) = self.0.release("free prune_pause").await {
            tracing::warn!(error = %e, "free prune_pause: its session has ended, and the lock with it");
        }
    }
}

/// Frees the pause of a run that stops as a kill would, if its form took one.
async fn free(pause: Option<Pause>) {
    if let Some(pause) = pause {
        pause.free().await;
    }
}

/// Waits until the writer of collect has stopped: no session holds the collect lock and no insert with a chain id
/// runs (docs/spec/data.md#writer-stopped). The lock first: an insert that a start sends after the free lock was
/// read belongs to a writer that took the lock after the new fence token and reads `prune_pause` before it writes.
/// A writer that has stopped at the call passes also with a `bound` of 0. Each read has the bound `STOP_WAIT`
/// whatever `bound` is, so a hung read never hangs the prune. At `bound`: `Err(CollectNotStopped)`, exit 1, which names
/// what still ran.
async fn writer_stopped(store: &Store, bound: Duration) -> Result<(), Error> {
    let called = tokio::time::Instant::now();
    loop {
        let read = async {
            let locked = store.collect_locked().await?;
            let inserts = if locked {
                0
            } else {
                store.chain_inserts_running().await?
            };
            Ok::<_, Error>((locked, inserts))
        };
        let (locked, inserts) = tokio::time::timeout(STOP_WAIT, read).await.map_err(|_| {
            Error::CollectNotStopped {
                detail: format!(
                    "the engines did not say in {} s whether collect has stopped",
                    STOP_WAIT.as_secs()
                ),
            }
        })??;
        if !locked && inserts == 0 {
            return Ok(());
        }
        let waited = called.elapsed();
        if waited >= bound {
            let waited = waited.as_secs();
            return Err(Error::CollectNotStopped {
                detail: if locked {
                    format!("collect did not stop in {waited} s: it still holds its lock")
                } else {
                    format!(
                        "collect did not stop in {waited} s: its lock is free and {inserts} of its inserts still run \
                         in ClickHouse"
                    )
                },
            });
        }
        tokio::time::sleep(STOP_POLL.min(bound - waited)).await;
    }
}

/// What one action removes, as its `prune_log` row holds it: the form (`what`) and its arguments (`arg`), by which
/// each step names its rows again after a restart (docs/spec/data.md#prune-restart).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Form {
    /// `--before`: whole `created_at` months of `events` and `sightings`, and `samples` by `asked_at`.
    Months(Vec<u32>),
    /// `--provenance --before`: whole `created_at` months of `sightings`.
    Provenance(Vec<u32>),
    /// `--kind`, `--author`, `--id`: the events that a selection finds, by their keys in `prune_keys`.
    Keys(Select),
    /// `--kind --to`: the rows of a kind above a level, written again at that level.
    Level(Rewrite),
}

impl Form {
    pub(super) fn what(&self) -> &'static str {
        match self {
            Form::Months(_) => "months",
            Form::Provenance(_) => "provenance",
            Form::Keys(select) => select.what(),
            Form::Level(_) => "level",
        }
    }

    /// The JSON of `arg` (docs/spec/data.md#small-record).
    fn arg(&self) -> String {
        match self {
            Form::Months(months) | Form::Provenance(months) => {
                serde_json::to_string(months).unwrap_or_default()
            }
            Form::Keys(select) => select.arg(),
            Form::Level(rewrite) => rewrite.arg(),
        }
    }

    fn parse(what: &str, arg: &str) -> Option<Form> {
        match what {
            "months" => serde_json::from_str(arg).ok().map(Form::Months),
            "provenance" => serde_json::from_str(arg).ok().map(Form::Provenance),
            "level" => Rewrite::parse(arg).map(Form::Level),
            _ => Select::parse(what, arg).map(Form::Keys),
        }
    }

    /// The tables whose rows the steps remove or write.
    fn tables(&self) -> Vec<&'static str> {
        match self {
            Form::Months(_) => TABLES.to_vec(),
            Form::Provenance(_) => vec!["sightings"],
            Form::Keys(_) => vec!["sightings", "events"],
            Form::Level(_) => vec!["events"],
        }
    }

    /// A form that removes events pauses collect (docs/spec/collect.md#prune-pause, step 1); `--provenance` and
    /// `--to` keep every body.
    fn removes_events(&self) -> bool {
        matches!(self, Form::Months(_) | Form::Keys(_))
    }

    /// The months of a drop, the `removed` marker; empty for the other forms.
    pub(super) fn months(&self) -> &[u32] {
        match self {
            Form::Months(months) | Form::Provenance(months) => months,
            Form::Keys(_) | Form::Level(_) => &[],
        }
    }

    /// The locators whose rows the action changes, which maintain rebuilds (docs/spec/data.md#prune): every one after
    /// a removal of events; `tags` after `--to meta`, whose rows keep only `d`; none when only sightings or content go.
    fn locators(&self) -> &'static [Locator] {
        match self {
            Form::Months(_) | Form::Keys(_) => &LOCATORS,
            Form::Level(Rewrite {
                to: Poorer::Meta, ..
            }) => &[Locator::Tags],
            Form::Provenance(_) | Form::Level(_) => &[],
        }
    }

    /// `months 2024-11 → 2024-12`, `kind 4 before 2025-01`: the form and its arguments, as doctor prints them.
    fn describe(&self) -> String {
        match self {
            Form::Months(months) => format!("months {}", span(months)),
            Form::Provenance(months) => format!("provenance {}", span(months)),
            Form::Keys(select) => select.describe(),
            Form::Level(rewrite) => rewrite.describe(),
        }
    }
}

/// One action as its `prune_log` row holds it.
#[derive(Clone, Debug)]
pub(super) struct Run {
    pub(super) id: u64,
    at_ms: i64,
    pub(super) form: Form,
    pub(super) step: u8,
    rows: u64,
    updated_ms: i64,
}

#[derive(clickhouse::Row, Deserialize)]
struct LogRow {
    id: u64,
    at_ms: i64,
    what: String,
    arg: String,
    step: u8,
    rows: u64,
    updated_ms: i64,
}

impl Run {
    /// The `running` rows of every form, oldest first.
    pub(super) async fn running(store: &Store) -> Result<Vec<Run>, Error> {
        let rows: Vec<LogRow> = store
            .clickhouse()
            .query(
                "SELECT id, toUnixTimestamp64Milli(at) AS at_ms, toString(what) AS what, arg, step, rows, \
                 toUnixTimestamp64Milli(updated) AS updated_ms FROM prune_log FINAL WHERE state = 'running' ORDER BY id",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the running prune actions"))?;
        rows.into_iter()
            .map(|r| {
                let form = Form::parse(&r.what, &r.arg).ok_or_else(|| Error::PruneRefused {
                    reason: format!(
                        "prune_log row {} has a form {} whose arg this build does not read",
                        r.id, r.what
                    ),
                    fix: "open an issue and attach: bigbrotr doctor --json".to_owned(),
                })?;
                Ok(Run {
                    id: r.id,
                    at_ms: r.at_ms,
                    form,
                    step: r.step,
                    rows: r.rows,
                    updated_ms: r.updated_ms,
                })
            })
            .collect()
    }

    /// Step 0: a new id, one above every id of `prune_log` (one action at a time, under the lock), and the row
    /// `running`, step 0: from here its windows read `removed`.
    async fn start(store: &Store, lock: &Lock, form: Form) -> Result<Run, Error> {
        let last: u64 = store
            .clickhouse()
            .query("SELECT max(id) FROM prune_log")
            .fetch_one()
            .await
            .map_err(ch_error("read the last prune id"))?;
        let now = now_ms();
        let mut run = Run {
            id: last + 1,
            at_ms: now,
            form,
            step: 0,
            rows: 0,
            updated_ms: now - 1,
        };
        run.log(store, lock, "running").await?;
        Ok(run)
    }

    /// A new version of the row, under a proof of the lock: `updated` is the version, so each write is later than the
    /// one before.
    async fn log(&mut self, store: &Store, lock: &Lock, state: &str) -> Result<(), Error> {
        lock.prove().await?;
        self.updated_ms = now_ms().max(self.updated_ms + 1);
        store
            .clickhouse()
            .query(
                "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
                 SELECT ?, fromUnixTimestamp64Milli(?), ?, ?, ?, ?, ?, ?, fromUnixTimestamp64Milli(?)",
            )
            .bind(self.id)
            .bind(self.at_ms)
            .bind(self.form.what())
            .bind(self.form.arg())
            .bind(self.form.tables())
            .bind(state)
            .bind(self.step)
            .bind(self.rows)
            .bind(self.updated_ms)
            .execute()
            .await
            .map_err(ch_error("write the prune_log row"))
    }

    /// `months 2024-11 → 2024-12, step 2 of 3`: the words of doctor's warning.
    pub(super) fn progress(&self) -> String {
        format!(
            "prune in progress: {}, step {} of 3",
            self.form.describe(),
            self.step
        )
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The steps after the last one logged, each idempotent: it names its rows by the arguments of the row and by
/// `prune_keys`, so a step that ran in part runs again whole (docs/spec/data.md#prune-restart). Step 1 writes the keys
/// of a form by key, and the other forms skip it; step 2 removes the rows that point to an event (`--to`: writes the
/// poorer rows); step 3 removes the events (`--to`: the richer rows). A form that removes events runs them inside
/// `pause`, which the end proves before the row `done`. Returns the rebuild jobs queued.
async fn steps(
    store: &Store,
    lock: &Lock,
    pause: Option<Pause>,
    run: &mut Run,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Vec<String>, Stop> {
    // A kill frees the pause with its session.
    if hooks.halted(|&s| run.step >= s).await {
        free(pause).await;
        return Ok(Vec::new());
    }
    for step in run.step + 1..=3 {
        if step == 1 && !matches!(run.form, Form::Keys(_)) {
            continue;
        }
        let removed = match work(store, lock, run, step).await {
            Ok(removed) => removed,
            Err(stop) => {
                free(pause).await;
                return Err(stop);
            }
        };
        run.rows += removed;
        run.step = step;
        run.log(store, lock, "running").await?;
        if hooks.halted(|&s| run.step >= s).await {
            free(pause).await;
            return Ok(Vec::new());
        }
    }
    // The end. Its deletes are the last changes of the record: only a pause held since its take lets the row say
    // `done`.
    let months = match end(store, lock, run).await {
        Ok(months) => months,
        Err(stop) => {
            free(pause).await;
            return Err(stop);
        }
    };
    if let Some(pause) = pause {
        pause.prove().await?;
    }
    let rebuilds = queue_rebuilds(store, lock, run.id, &months, run.form.locators()).await?;
    if let Form::Keys(_) = run.form {
        keys::forget(store, lock, run.id).await?;
    }
    run.log(store, lock, "done").await?;
    Ok(rebuilds)
}

/// Step `step` of `run`: the rows it removed.
async fn work(store: &Store, lock: &Lock, run: &Run, step: u8) -> Result<u64, Stop> {
    Ok(match (&run.form, step) {
        (Form::Keys(select), 1) => {
            keys::write(store, lock, run.id, *select).await?;
            0
        }
        (Form::Months(months), 2) => {
            let kept = kept_from(months).unwrap_or(FIRST);
            let samples: Vec<u32> = parts(store, &["samples"])
                .await?
                .iter()
                .map(|p| p.value)
                .filter(|v| *v < kept.value())
                .collect();
            drop_partitions(store, lock, "sightings", months).await?
                + drop_partitions(store, lock, "samples", &samples).await?
        }
        (Form::Provenance(months), 2) => drop_partitions(store, lock, "sightings", months).await?,
        (Form::Keys(_), 2) => keys::sightings(store, lock, run.id).await?,
        (Form::Level(rewrite), 2) => {
            level::insert(store, lock, *rewrite).await?;
            0
        }
        // The row says step 3 right after the drop, before the delete of `torn`: a restart from step 3 does not drop
        // the partitions again, so it keeps the rows that collect wrote into them since.
        (Form::Months(months), _) => drop_partitions(store, lock, "events", months).await?,
        (Form::Provenance(_), _) => 0,
        (Form::Keys(select), _) => keys::events(store, lock, run.id, *select).await?,
        (Form::Level(rewrite), _) => level::delete(store, lock, *rewrite).await?,
    })
}

/// The deletes of the end, which add to the rows of `run`; returns the months whose locators maintain rebuilds.
async fn end(store: &Store, lock: &Lock, run: &mut Run) -> Result<Vec<u32>, Stop> {
    Ok(match &run.form {
        Form::Months(months) => {
            let months = months.clone();
            let kept = kept_from(&months).unwrap_or(FIRST);
            run.rows += torn(store, lock, run, kept).await?;
            months
        }
        Form::Keys(_) => {
            // collect writes beside a run that stopped after step 2 until `finish_running` pauses it again: a copy of
            // a removed id is then a sighting whose body step 3 dropped. With the writer stopped, the sightings of
            // the keys go again.
            run.rows += keys::sightings(store, lock, run.id).await?;
            keys::months(store, run.id).await?
        }
        Form::Provenance(months) => months.clone(),
        Form::Level(rewrite) => level::months(store, *rewrite).await?,
    })
}

/// Drops the partitions `values` of `table`, under a proof of the lock; returns the rows they held. A partition
/// already dropped is no error.
async fn drop_partitions(
    store: &Store,
    lock: &Lock,
    table: &str,
    values: &[u32],
) -> Result<u64, Error> {
    if values.is_empty() {
        return Ok(0);
    }
    let rows: u64 = parts(store, &[table])
        .await?
        .iter()
        .filter(|p| values.contains(&p.value))
        .map(|p| p.rows)
        .sum();
    let commands: Vec<String> = values
        .iter()
        .map(|v| format!("DROP PARTITION ID '{v}'"))
        .collect();
    lock.prove().await?;
    store
        .clickhouse()
        .query(&format!(
            "ALTER TABLE `{table}` {} {NO_DROP_LIMIT}",
            commands.join(", ")
        ))
        .execute()
        .await
        .map_err(ch_error(format!("drop the partitions of {table}")))?;
    Ok(rows)
}

/// The sightings of the removed months whose event is gone. The steps run inside the pause, with the writer of
/// collect stopped; but a prune killed after step 2 frees its pause, and collect then writes into the removed months
/// until `finish_running` pauses it again: a sighting of a body that step 3 then drops. A lightweight delete removes
/// them; it is idempotent, so a restart from step 3 runs it again. Returns the sightings removed: each key once, at
/// any number of unmerged copies (docs/spec/data.md#exact-counts).
async fn torn(store: &Store, lock: &Lock, run: &Run, kept: Month) -> Result<u64, Error> {
    let from = if run.form.months().contains(&BEFORE_2020) {
        0
    } else {
        run.form
            .months()
            .iter()
            .min()
            .map_or(kept.start_s(), |v| Month::of_value(*v).start_s())
    };
    let window = format!(
        "created_at >= {from} AND created_at < {to} AND (created_at, id) NOT IN \
         (SELECT created_at, id FROM events WHERE created_at >= {from} AND created_at < {to})",
        to = kept.start_s()
    );
    delete_marked(store, lock, "sightings", &window, SIGHTING_KEY).await
}

/// `uniqExact` of the key of a sighting: each sighting once, at any number of unmerged copies
/// (docs/spec/data.md#exact-counts).
const SIGHTING_KEY: &str = "created_at, id, relay, method, src";

/// A lightweight delete of the rows of `table` that `filter` keeps, under a proof of the lock, and the mark
/// `repeats.pruned_at` of each partition it touched, so maintain compacts them (docs/spec/data.md#prune). Returns the
/// rows removed, each `key` once (`uniqExact`), at any number of unmerged copies; with none, nothing is sent.
async fn delete_marked(
    store: &Store,
    lock: &Lock,
    table: &str,
    filter: &str,
    key: &str,
) -> Result<u64, Error> {
    let ch = store.clickhouse();
    let per_partition: Vec<(String, u64)> = ch
        .query(&format!(
            "SELECT _partition_id, uniqExact({key}) FROM {table} WHERE {filter} GROUP BY _partition_id"
        ))
        .fetch_all()
        .await
        .map_err(ch_error(format!("read the rows of {table} to delete")))?;
    if per_partition.is_empty() {
        return Ok(0);
    }
    lock.prove().await?;
    ch.query(&format!("DELETE FROM {table} WHERE {filter}"))
        .execute()
        .await
        .map_err(ch_error(format!("delete the rows of {table}")))?;
    // A lightweight delete frees its space when maintain compacts the partition. The marks follow their delete with
    // no proof of their own: they name only the partitions that this delete touched.
    let tbl = match table {
        "events" => repeats::Table::Events,
        _ => repeats::Table::Sightings,
    };
    let at = SystemTime::now();
    for (partition, _) in &per_partition {
        if let Ok(part) = partition.parse::<i32>() {
            repeats::mark_pruned(store.postgres(), tbl, part, at).await?;
        }
    }
    Ok(per_partition.iter().map(|(_, n)| n).sum())
}

/// One `rebuild:<locator>` job per locator of `locators`, rebuilt by maintain after the action (docs/spec/data.md#prune,
/// the `removed` marker), unless one is already queued: a queued rebuild has not started, so it reads the record after
/// this action. One statement, under a proof of the lock.
async fn queue_rebuilds(
    store: &Store,
    lock: &Lock,
    id: u64,
    months: &[u32],
    locators: &[Locator],
) -> Result<Vec<String>, Error> {
    if locators.is_empty() {
        return Ok(Vec::new());
    }
    let args = serde_json::json!({ "prune": id, "months": months });
    let names: Vec<String> = locators
        .iter()
        .map(|l| format!("rebuild:{}", l.as_str()))
        .collect();
    lock.prove().await?;
    job::queue(store.postgres(), &names, &args).await?;
    Ok(names)
}

/// The `created_at` of the partition `p` of `events` and `sightings`: before 2020, from 2040, or one month
/// (docs/spec/data.md#partitions).
pub(crate) fn window(p: u32) -> String {
    match p {
        BEFORE_2020 => "created_at < 1577836800".to_owned(),
        FROM_2040 => "created_at >= 2208988800".to_owned(),
        _ => {
            let m = Month::of_value(p);
            format!(
                "created_at >= {} AND created_at < {}",
                m.start_s(),
                m.next().start_s()
            )
        }
    }
}

/// The name of a partition value: `before 2020`, `from 2040` or `YYYY-MM`.
fn partition_name(v: u32) -> String {
    match v {
        BEFORE_2020 => "before 2020".to_owned(),
        FROM_2040 => "from 2040".to_owned(),
        _ => Month::of_value(v).to_string(),
    }
}

/// `2024-11 → 2024-12`, `before 2020 → 2020-03`, `2024-11`.
fn span(months: &[u32]) -> String {
    // The partition from 2040 is the last of the months, though its value is 1.
    let order = |v: &&u32| if **v == FROM_2040 { u32::MAX } else { **v };
    match (
        months.iter().min_by_key(order),
        months.iter().max_by_key(order),
    ) {
        (Some(&a), Some(&b)) if a == b => partition_name(a),
        (Some(&a), Some(&b)) => format!("{} → {}", partition_name(a), partition_name(b)),
        _ => "none".to_owned(),
    }
}

impl PruneDoc {
    /// The text for people (docs/spec/cli.md#prune).
    pub fn render(&self, marks: Marks) -> String {
        let mut s = String::new();
        for id in &self.finished {
            let _ = writeln!(
                s,
                "{} finished prune {id}, which had stopped in the middle",
                marks.ok
            );
        }
        match self.what.as_str() {
            "months" => self.render_months(&mut s, marks),
            "provenance" => self.render_provenance(&mut s, marks),
            _ => self.render_rewrite(&mut s, marks),
        }
        s
    }

    fn render_months(&self, s: &mut String, marks: Marks) {
        let before = self.before.as_deref().unwrap_or_default();
        if self.months.is_empty() && self.samples_months.is_empty() {
            let _ = writeln!(s, "{} nothing to drop before {before}", marks.ok);
            return;
        }
        if self.months.is_empty() {
            let _ = writeln!(
                s,
                "plan     drop the samples asked in {} · {} · frees at once · no created_at month before {before}",
                span(&self.samples_months),
                gigabytes(self.bytes),
            );
            let _ = match self.free_bytes {
                None => writeln!(s, "dry run: nothing was changed"),
                Some(free) => writeln!(
                    s,
                    "{} dropped {} rows of samples · {} free now",
                    marks.ok,
                    thousands(self.rows),
                    gigabytes(free)
                ),
            };
            return;
        }
        let n = self.months.len();
        let _ = writeln!(
            s,
            "plan     drop {n} month{} {} of events, sightings, samples, locators · {} · frees at once",
            plural(n),
            span(&self.months),
            gigabytes(self.bytes)
        );
        self.drop_result(s, marks, "dropped");
    }

    fn render_provenance(&self, s: &mut String, marks: Marks) {
        let before = self.before.as_deref().unwrap_or_default();
        if self.months.is_empty() {
            let _ = writeln!(s, "{} no sightings to drop before {before}", marks.ok);
            return;
        }
        let n = self.months.len();
        let _ = writeln!(
            s,
            "plan     drop the sightings of {n} month{} {} · {} · frees at once · the events stay",
            plural(n),
            span(&self.months),
            gigabytes(self.bytes)
        );
        self.drop_result(s, marks, "dropped the sightings of");
    }

    /// The statistics line and the result of a drop.
    fn drop_result(&self, s: &mut String, marks: Marks, done: &str) {
        let n = self.months.len();
        let _ = writeln!(
            s,
            "         statistics keep these rows (counts of what was observed); to remove them: bigbrotr rebuild \
             <table> --drop-removed"
        );
        let _ = match self.free_bytes {
            None => writeln!(s, "dry run: nothing was changed"),
            Some(free) => writeln!(
                s,
                "{} {done} {n} month{} · {} rows · {} free now · marker removed for {} (presence there: unknown, \
                 removed)",
                marks.ok,
                plural(n),
                thousands(self.rows),
                gigabytes(free),
                span(&self.months)
            ),
        };
    }

    /// `--kind`, `--kind --to`, `--author`, `--id`: the forms that rewrite partitions.
    fn render_rewrite(&self, s: &mut String, marks: Marks) {
        let kind = self.kind.unwrap_or_default();
        let what = match (self.what.as_str(), &self.author, &self.event) {
            ("author", Some(npub), _) => format!("author {npub}"),
            ("id", _, Some(id)) => format!("event {id}"),
            _ => format!("kind {kind}"),
        };
        let to = self.to.as_deref().unwrap_or_default();
        let events = self.events.unwrap_or_default();
        if events == 0 {
            let _ = if self.what == "level" {
                writeln!(
                    s,
                    "{} nothing to rewrite: no row of kind {kind} above {to}",
                    marks.ok
                )
            } else {
                writeln!(
                    s,
                    "{} nothing to remove: no stored event of {what}",
                    marks.ok
                )
            };
            return;
        }
        let n = self.months.len();
        let partitions = format!("{n} partition{} ({})", plural(n), span(&self.months));
        if self.what == "level" {
            let _ = writeln!(
                s,
                "plan     {what} {} → {to} · {} rows in {partitions}",
                self.from.join(", "),
                thousands(events)
            );
            let _ = writeln!(
                s,
                "         {}",
                if to == "meta" {
                    "content, signature and tags but d and expiration removed; id, author, kind and time stay"
                } else {
                    "content removed; id, author, time, tags and signature stay"
                }
            );
        } else {
            let _ = writeln!(
                s,
                "plan     {what} · {} event{} in {partitions}, with their sightings · {} rows",
                thousands(events),
                plural(usize::try_from(events).unwrap_or(usize::MAX)),
                thousands(self.rows)
            );
            if self.what != "kind" {
                let _ = writeln!(
                    s,
                    "         bigbrotr.toml has no {} filter: {} can arrive again from relays",
                    self.what,
                    if self.what == "id" {
                        "this event"
                    } else {
                        "events of this author"
                    }
                );
            }
        }
        let _ = writeln!(
            s,
            "frees    about {} (estimate), as maintain compacts the {n} partition{} at its daily heavy hour: one at a \
             time, only above the history guard",
            gigabytes(self.bytes),
            plural(n)
        );
        let _ = writeln!(
            s,
            "         statistics keep these rows until the next rebuild"
        );
        if let Some(stores) = &self.stores {
            let _ = writeln!(
                s,
                "check    bigbrotr.toml stores kind {kind} as {stores} {}",
                marks.ok
            );
        }
        let _ = match self.free_bytes {
            None => writeln!(s, "dry run: nothing was changed"),
            Some(_) if self.what == "level" => writeln!(
                s,
                "{} rewrote {} rows to {to} · queued {n} partition{} · progress: bigbrotr status",
                marks.ok,
                thousands(events),
                plural(n)
            ),
            Some(_) => writeln!(
                s,
                "{} removed {} rows of {what} · queued {n} partition{} · progress: bigbrotr status",
                marks.ok,
                thousands(self.rows),
                plural(n)
            ),
        };
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{
        Action, Args, FIRST, Form, History, Level, Month, Poorer, PruneDoc, PruneFormat, Rewrite,
        Select, kept_from, refuse, span,
    };
    use crate::ops::Marks;
    use bigbrotr_core::nip19::{self, Input};
    use bigbrotr_core::{EventId, PubKey};

    // Property: the first month kept is the month after the last month of the marker; the partition before 2020 keeps
    // 2020-01; a span names the overflow partitions in their order. Source of truth: the months that the plan writes,
    // without a hole up to the month before --before, and docs/spec/data.md#partitions.
    #[test]
    fn kept_after_the_marker() {
        assert_eq!(kept_from(&[202_411, 202_412]), Month::parse("2025-01").ok());
        assert_eq!(kept_from(&[0]), Some(FIRST));
        assert_eq!(kept_from(&[]), None);
        assert_eq!(span(&[0, 202_001, 202_002]), "before 2020 → 2020-02");
        assert_eq!(span(&[202_411, 1]), "2024-11 → from 2040");
        assert_eq!(span(&[1]), "from 2040");
    }

    fn before(m: Month, since: History) -> Action {
        Action::Before { month: m, since }
    }

    // Property: the plan and the result of `prune --before` name the command that removes the statistics rows too.
    // Source of truth: the line of the example of docs/spec/cli.md#prune, read here.
    #[test]
    fn text_names_rebuild() {
        let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/cli.md");
        let spec = std::fs::read_to_string(spec).unwrap();
        let mut doc = PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            what: "months".into(),
            before: Some("2025-01".into()),
            kind: None,
            to: None,
            from: Vec::new(),
            stores: None,
            author: None,
            event: None,
            dry_run: true,
            months: vec![202_411, 202_412],
            samples_months: Vec::new(),
            events: None,
            rows: 1_000,
            bytes: 412_000_000_000,
            id: None,
            finished: Vec::new(),
            rebuilds: Vec::new(),
            free_bytes: None,
        };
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
    // months before M, and passes with provenance off; `--kind N` refuses while the file stores N richer than the
    // target (skip for a removal), at the boundary of equal levels it passes; the confirmation is the kind, the npub
    // or the hex id. Source of truth: docs/spec/config.md#prune (the three stops) and docs/spec/cli.md#prune (name).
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
        let kind = |to, stores| Action::Kind {
            kind: 4,
            to,
            before: None,
            stores,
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

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Cli::try_parse_from(std::iter::once("prune").chain(args.iter().copied())).map(|c| c.args)
    }

    // Property: the grammar of docs/spec/cli.md#prune: one form, `--to` only with `--kind`, `--provenance` only with
    // `--before`, `--before` with `--kind` but not with `--author` or `--id`, and no two of the event forms; a
    // reference that does not decode or names another kind of object is a refusal (exit 2) whose reason never holds
    // the input, also for an `nsec1…` key and a value over 1 KiB. Source of truth: the grammar block of
    // docs/spec/cli.md#prune, docs/spec/cli.md#grammar (the reference forms), the examples of NIP-19 (the npub and
    // nsec of its text) and docs/spec/security.md#input-limits.
    #[test]
    fn grammar_and_references() {
        for ok in [
            &["--before", "2025-01"][..],
            &["--provenance", "--before", "2025-01"],
            &["--kind", "4"],
            &["--kind", "4", "--to", "lean"],
            &["--kind", "4", "--to", "meta", "--before", "2025-01"],
            &["--author", "npub1x"],
            &["--id", "note1x"],
        ] {
            assert!(parse(ok).is_ok(), "{ok:?}");
        }
        for wrong in [
            &[][..],
            &["--provenance"],
            &["--to", "lean"],
            &["--kind", "4", "--to", "full"],
            &["--kind", "70000"],
            &["--kind", "4", "--author", "x"],
            &["--author", "x", "--id", "y"],
            &["--author", "x", "--before", "2025-01"],
            &["--id", "x", "--before", "2025-01"],
            &["--provenance", "--before", "2025-01", "--kind", "4"],
            &["--dry-run"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        let mut args = parse(&["--kind", "4", "--to", "lean", "--before", "2025-01"]).unwrap();
        assert_eq!(args.name(), "4");
        assert!(args.action().is_err(), "the level of the file was not read");
        args.stores = Some(Level::Lean);
        assert_eq!(
            args.action().unwrap(),
            Action::Kind {
                kind: 4,
                to: Some(Poorer::Lean),
                before: Month::parse("2025-01").ok(),
                stores: Level::Lean
            }
        );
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
        assert_eq!(Form::parse("keep", "[202411]"), None);
        assert_eq!(Form::parse("author", "\"zz\""), None);
    }
}
