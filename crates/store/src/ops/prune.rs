//! `bigbrotr prune` (docs/spec/cli.md#prune, docs/spec/config.md#prune, docs/spec/data.md#prune): each form runs the
//! steps of docs/spec/data.md#prune-restart under the advisory lock `prune`. `--before YYYY-MM` drops the whole
//! `created_at` months before a month from `sightings`, `transitions` and `events`, and the `asked_at` months before it
//! from `samples` (this module), but for the newest versions that say how a person stands now (`present`);
//! `--provenance --before` drops the months of `sightings` and `transitions` only
//! (`provenance`); `--kinds`, `--author` and `--id` delete the events that they find by their keys, with their
//! sightings, transitions and samples (`keys`); `--import` deletes the sightings of one import run and the events that
//! only it brought, with the same (`import`); `--kinds --to lean|meta` writes the rows of each kind again at a poorer level
//! (`level`), and `--marked --to` a lowered row for each event that is deleted, expired or vanished (`marked`). A list
//! of kinds is one action per kind, in the order typed, under one plan and one question. `keep` drops one whole month
//! by the same steps, for the key `keep` of the file (docs/spec/config.md#keep). The `prune_log` row is written first,
//! so a removed window answers `unknown` with the reason `removed` from step 0 on. A drop waits for no go-ahead of the
//! governor: it is the way out of a full disk (docs/spec/flow.md#disk). Every form that removes events runs its steps
//! inside the pause of the writers (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause`, a new token of
//! the collect fence, and a collect and imports that have stopped.

pub mod author;
mod import;
pub(super) mod kept;
mod keys;
mod kinds;
mod level;
mod marked;
mod past;
mod present;
mod provenance;
mod room;
pub mod statistics;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::num::NonZeroU16;
use std::pin::Pin;
use std::sync::PoisonError;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip19::{self, AUTHOR_FORMS, Input};
use bigbrotr_core::service::Service;
use bigbrotr_core::{EventId, Level, PubKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(crate) use self::keys::Select;
use self::statistics::Seen;
use super::backup::manifest;
use super::{APPLY, Hooks, LOCATORS, bulk};
use crate::calendar::{BEFORE_2020, FROM_2040, date, partition_name};
use crate::disk_sync::Since;
use crate::locator::Incomplete;
use crate::locator::Locator;
use crate::pg::Again;
use crate::pg::lock::{self, JobLock, Key};
use crate::pg::rows::part_snapshot;
use crate::pg::rows::repeats::{self, Table};
use crate::pg::rows::{epoch_journal, job};
use crate::writer::doubt::{self, DOUBT};
use crate::writer::{Lowering, RemovalDoor, Rewrite, Runs};
use crate::{Error, Store, ch_error, disk, pg_error, postgres_client};

pub use self::import::ImportDoc;
use self::import::Undo;
pub use self::kinds::{KindList, named_kinds};
pub use self::marked::MarkedDoc;
pub use self::past::{Past, Took, past};
pub use crate::calendar::Month;

/// The first and the last month that `--before` takes: the partition expression of `events` and `POINTERS` puts every
/// `created_at` before 2020 in the partition 0 and from 2040 in the partition 1 (docs/spec/data.md#partitions), and a
/// drop removes a partition whole, never a part of it.
const FIRST: Month = Month::new(2020, 1);
const LAST: Month = Month::new(2040, 1);

// docs/spec/config.md#time-window.
/// What `since` of `bigbrotr.toml` asks history for, resolved at the call: the binary reads the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// `since = "all"`: no lower bound.
    All,
    /// `since = "none"`: live only, no history.
    LiveOnly,
    /// History asks from this second on, Unix seconds UTC: the first second of the day of `since`.
    From(u64),
}

impl History {
    /// The value as the file writes it: a day or `none`. `None` for `all`, which refuses every month.
    fn text(self) -> Option<String> {
        match self {
            History::All => None,
            History::LiveOnly => Some("none".to_owned()),
            History::From(s) => Some(date(s / 86_400)),
        }
    }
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
        self.level().as_str()
    }

    /// The level of the name that `as_str` gives.
    fn named(name: &str) -> Option<Poorer> {
        [Poorer::Lean, Poorer::Meta]
            .into_iter()
            .find(|to| to.as_str() == name)
    }

    /// The columns of `events` that a row at this level keeps no more: what the compaction frees.
    fn freed_columns(self) -> &'static [&'static str] {
        match self {
            Poorer::Lean => &["content"],
            Poorer::Meta => &["content", "tags", "sig"],
        }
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
#[command(
    // With the value of each form the line of clap has 120 columns.
    override_usage = "bigbrotr prune [OPTIONS] --before|--import|--kinds|--marked|--author|--id",
    group(
        clap::ArgGroup::new("form")
            .required(true)
            .multiple(true)
            .args(["before", "import", "kinds", "marked", "author", "id"])
    ),
    group(clap::ArgGroup::new("lowered").args(["kinds", "marked"]))
)]
pub struct Args {
    /// Drop the whole created_at months before this month; with --kinds, only their rows before it
    #[arg(long, value_name = "YYYY-MM", value_parser = Month::parse)]
    pub before: Option<Month>,
    /// Undo one import by its number: remove its sightings and the events that only it brought, and rebuild the
    /// statistics without it
    #[arg(long, value_name = "N", conflicts_with_all = ["before", "kinds", "author", "id"])]
    pub import: Option<NonZeroU16>,
    /// With --before: drop only the sightings and transitions of those months; the events stay
    #[arg(long, requires = "before", conflicts_with_all = ["kinds", "author", "id"])]
    pub provenance: bool,
    /// Remove the stored rows of these kinds, with their sightings, transitions and spot checks: numbers and closed
    /// ranges, 4,1059,30000-30099
    #[arg(long, value_name = "LIST", value_parser = KindList::parse, conflicts_with_all = ["author", "id"])]
    pub kinds: Option<KindList>,
    /// Lower for good the events that are deleted, expired or vanished up to the last closed day: --to says how far
    #[arg(long, requires = "to", conflicts_with_all = ["before", "import", "author", "id"])]
    pub marked: bool,
    /// With --kinds or --marked: keep their rows at this poorer level in place of removing them
    #[arg(long, value_name = "LEVEL", value_enum, requires = "lowered")]
    pub to: Option<Poorer>,
    /// Remove every stored event of one author, with their sightings, transitions and spot checks: hex, npub1… or
    /// nprofile1…
    #[arg(long, value_name = "PUBKEY", conflicts_with_all = ["before", "id"])]
    pub author: Option<String>,
    /// Remove one stored event, with its sightings, transitions and spot checks: hex, note1… or nevent1…
    #[arg(long, value_name = "REF", conflicts_with = "before")]
    pub id: Option<String>,
    /// Print the plan and change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// The month, the import number, the kinds as typed, "marked", the npub or the id again, to confirm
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
        if let Some(to) = self.to.filter(|_| self.marked) {
            return Ok(Action::Marked(to));
        }
        if let Some(run) = self.import {
            return Ok(Action::Import(run));
        }
        if let Some(text) = &self.author {
            return author(text).map(Action::Author);
        }
        if let Some(text) = &self.id {
            return event(text).map(Action::Id);
        }
        let Some(month) = self.before else {
            return Err(Error::PruneRefused {
                reason: "prune needs a form: --before, --import, --kinds, --marked with --to, --author or --id"
                    .to_owned(),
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

    /// The name that confirms the action (docs/spec/cli.md#prune): the month, the import number, the kinds as typed,
    /// `marked`, the npub or the id; empty for a reference that does not decode, which `action` refuses.
    pub fn name(&self) -> String {
        if let Some(list) = &self.kinds {
            return list.typed().to_owned();
        }
        if self.marked {
            return MARKED.to_owned();
        }
        if let Some(run) = self.import {
            return run.to_string();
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

/// The name that confirms `--marked`.
const MARKED: &str = "marked";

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
        Err(bad) => Err(refused(&bad.words(text, AUTHOR_FORMS))),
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
        Err(bad) => Err(refused(&bad.words(text, ["an id", "note1… or nevent1…"]))),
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
    /// `--marked --to lean|meta`.
    Marked(Poorer),
    /// `--import <N>`.
    Import(NonZeroU16),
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
            Action::Marked(_) => MARKED.to_owned(),
            Action::Import(run) => run.to_string(),
            Action::Author(pubkey) => npub(*pubkey),
            Action::Id(id) => hex::encode(id.0),
        }
    }

    /// What the name is, in the words of the question and of a refusal.
    pub fn object(&self) -> &'static str {
        match self {
            Action::Before { .. } | Action::Provenance { .. } => "month",
            Action::Kinds { .. } => "kinds",
            Action::Marked(_) => "word",
            Action::Import(_) => "import number",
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
            Action::Marked(to) => format!("--marked --to {}", to.as_str()),
            Action::Import(run) => format!("--import {run}"),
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PruneDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: PruneFormat,
    pub ok: bool,
    /// The form, as `what` of its `prune_log` row: `months` (`--before`), `provenance`, `import`, `kind`, `level`
    /// (`--kinds --to`, `--marked`), `author` or `id`.
    pub what: String,
    /// The first month kept, `YYYY-MM`, of `--before`; `null` without it.
    pub before: Option<String>,
    /// `since` of the file, which lets history ask for none of the months of `--before` again: its day, `YYYY-MM-DD`, or
    /// `none`. `null` for a form that does not read it.
    pub since: Option<String>,
    /// Each kind of `--kinds`, in the order typed; empty for the other forms.
    pub kinds: Vec<KindDoc>,
    /// The level of `--to`: `lean` or `meta`.
    pub to: Option<String>,
    /// What `--marked` found.
    pub marked: Option<MarkedDoc>,
    /// The import run of `--import`.
    pub import: Option<ImportDoc>,
    /// The author of `--author`, `npub1…`.
    pub author: Option<String>,
    /// Of `--author`: the start of the last action before this one that removed the author, in Unix milliseconds, up to
    /// which the author was out until now; `null` when there was none.
    pub removed_at_ms: Option<i64>,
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
    /// The events that `import`, `kind`, `author` and `id` remove and `level` rewrites, each id once; `null` for a drop.
    pub events: Option<u64>,
    /// Rows removed: of a drop those of its partitions before any merge, without what stays; its plan counts the events, and
    /// the sightings and transitions in their proportion, an estimate; of the other forms each key once. `level`: the
    /// richer rows deleted, with `--marked` the lowered rows written.
    pub rows: u64,
    /// A drop: bytes on disk of its partitions, in the proportion of the rows that go, an estimate where some stay. The
    /// other forms: the bytes that the compaction of their partitions frees, an estimate.
    pub bytes: u64,
    /// The backup that still holds what goes; `null` with no complete backup: it is gone for good.
    pub held: Option<HeldDoc>,
    /// The statistics tables that never count some of what goes now, when the plan removes whole months: they are not
    /// built, as before their first rebuild and after a restore, or lack an insert day that has ended. Empty for another
    /// form.
    pub not_counted_by: Vec<String>,
    /// The `prune_log` id of this action; `null` in a dry run, with nothing to do, with no `created_at` month to
    /// drop (a drop of `samples` alone needs no marker), and for `--kinds`, where each kind has an id of its own.
    pub id: Option<u64>,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this run finished first.
    pub finished: Vec<u64>,
    /// The jobs queued for maintain: one `rebuild:<locator>` per locator that the action changed, and for `import` one
    /// `rebuild:<table>` per statistics table.
    pub rebuilds: Vec<String>,
    /// Free bytes of the record volume after the action; `null` in a dry run.
    pub free_bytes: Option<u64>,
}

// docs/spec/deploy.md#backup.
/// The last complete backup, which holds what was in the record before it. No later one holds what a prune removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeldDoc {
    /// Its id: its start in UTC, to the minute.
    pub id: String,
    /// The days that a backup is kept, those of its run (`[resources] backups`).
    pub kept_days: u32,
    /// The end of these days, in Unix milliseconds: it is kept until then at least.
    pub until_ms: i64,
    /// The partitions of the backup.
    pub partitions: u64,
    /// Those of them that passed no check yet.
    pub unproven: u64,
    /// Its parts, partitions and PostgreSQL files, that failed their last check: the next backup copies them whole.
    pub damaged: u64,
}

impl HeldDoc {
    async fn read(store: &Store) -> Result<Option<HeldDoc>, Error> {
        let of = job::backup_status(store.postgres(), SystemTime::now()).await?;
        Ok(of.last_ok.and_then(|(_, id)| {
            let id = id?;
            let kept_days = of.room.and_then(|room| room.kept_days);
            let kept_days = kept_days.unwrap_or(manifest::KEEP_DAYS);
            let until_ms = manifest::started_ms(&id)? + i64::from(kept_days) * 86_400_000;
            let (partitions, unproven) = of.cycle.map_or((0, 0), |c| (c.total, c.unproven));
            Some(HeldDoc {
                id,
                kept_days,
                until_ms,
                partitions,
                unproven,
                damaged: of.failures,
            })
        }))
    }
}

/// What `--kinds` does to one kind: one action, with its own `prune_log` row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KindDoc {
    /// The kind number.
    pub kind: u16,
    /// The level at which `bigbrotr.toml` stores the kind.
    pub stores: String,
    /// With `--to`: the levels above it that the rows of the kind have now, richest first.
    pub from: Vec<String>,
    /// The partitions in which it removes or rewrites rows, as `months` of the document.
    pub months: Vec<u32>,
    /// The events that it removes or rewrites, each id once.
    pub events: u64,
    /// The rows of these events, of their sightings, transitions and samples that it removes, each key once; with `--to`
    /// the richer rows.
    pub rows: u64,
    /// The bytes that the compaction of its partitions frees, an estimate.
    pub bytes: u64,
    /// Its `prune_log` id; `null` in a dry run and for a kind with nothing to do.
    pub id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PruneFormat {
    #[serde(rename = "bigbrotr.prune/1")]
    V1,
}

/// The tables whose rows point to an event by `(created_at, id)`, each with its key: a row counts once, at any number
/// of unmerged copies (docs/spec/data.md#exact-counts). Their partitions are those of `events`, and every form that
/// removes an event removes their rows before it (step 2).
const POINTERS: [(Table, &str); 2] = [
    (Table::Sightings, "created_at, id, relay, method, src"),
    (Table::Transitions, "created_at, id, relay, at"),
];
/// `samples` points to an event by the same columns, and its partitions are the months of the checks. So a form by
/// partition drops its months (`TABLES`), and a form by key deletes the rows of its events (`keys::samples`).
const SAMPLES: (Table, &str) = (Table::Samples, "relay, session, id");
/// The tables that a form which removes events takes rows from, in the order of the steps: the rows that point to an
/// event (step 2), then the events (step 3).
const TABLES: [&str; 4] = ["sightings", "transitions", "samples", "events"];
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
/// `Err(CollectNotStopped)` when collect or an import has not stopped in 300 s: no row is written and nothing removed.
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
        let held = HeldDoc::read(store).await?;
        let not_counted_by = not_counted_by(store, &plans).await?;
        return Ok(action.doc(plans, held, not_counted_by, true, Vec::new(), None));
    }
    can_drop(store).await?;
    let lock = Lock::take(store, hooks.bound).await?;
    super::unmigrated(store).await?;
    let is_of_months = matches!(action, Action::Before { .. } | Action::Provenance { .. });
    let alone = match is_of_months {
        true => Some(statistics::alone(store).await?),
        false => None,
    };
    let finished = finish_earlier(store, &lock, hooks.bound, is_of_months).await?;
    let mut plans = action.plans(store).await?;
    let not_counted_by = not_counted_by(store, &plans).await?;
    let stopped = carry_out(store, &lock, &mut plans, &mut hooks).await?;
    if let Some(alone) = alone {
        alone.release().await?;
    }
    lock.release().await?;
    if let Some(stopped) = stopped {
        return Err(stopped.error(&action));
    }
    let free = if plans.iter().all(Plan::is_empty) {
        None
    } else {
        Some(disk::volume(store).await?.free)
    };
    let held = HeldDoc::read(store).await?;
    Ok(action.doc(plans, held, not_counted_by, false, finished, free))
}

/// The statistics tables that never count some of what `plans` remove.
async fn not_counted_by(store: &Store, plans: &[Plan]) -> Result<Vec<String>, Error> {
    let of: Vec<_> = plans
        .iter()
        .flat_map(|plan| plan.statistics().removed())
        .collect();
    if of.is_empty() {
        return Ok(Vec::new());
    }
    let mut lacking = statistics::lacking(store, SystemTime::now()).await?;
    lacking.retain(|name| {
        statistics::TABLES
            .iter()
            .any(|t| t.table == *name && of.contains(&t.of))
    });
    Ok(lacking.into_iter().map(str::to_owned).collect())
}

/// What `keep` removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// The `prune_log` id of the action; `None` when the record held no event of the month and no row that points to
    /// one.
    pub id: Option<u64>,
    /// The rows that went, before any merge.
    pub rows: u64,
    /// The bytes on disk of the partitions of the month before.
    pub bytes: u64,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this one finished first.
    pub finished: Vec<u64>,
}

/// How many of the newest months `keep` never removes (docs/spec/config.md#keep).
const NEWEST: usize = 3;

/// Removes the whole `created_at` month `month` for the key `keep` of the file (docs/spec/config.md#keep): its events,
/// sightings and transitions, and the `samples` asked in it, by the steps and inside the pause of `--before`, as one
/// `prune_log` row with `what = 'keep'` that `finish_running` finishes after a stop. The caller chooses the month. A
/// month among the 3 newest and the partitions before 2020 and from 2040 are refused before anything is written.
pub async fn keep(store: &Store, month: Month) -> Result<Kept, Error> {
    keep_hooked(store, month, Hooks::default()).await
}

/// `keep` with the hooks of a test at the steps, as `before_with`.
#[cfg(feature = "testkit")]
pub async fn keep_with(store: &Store, month: Month, hooks: Hooks<'_, u8>) -> Result<Kept, Error> {
    keep_hooked(store, month, hooks).await
}

async fn keep_hooked(store: &Store, month: Month, mut hooks: Hooks<'_, u8>) -> Result<Kept, Error> {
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
    can_drop(store).await?;
    let lock = Lock::take(store, hooks.bound).await?;
    let finished = finish_earlier(store, &lock, hooks.bound, true).await?;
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

/// What a removal takes of one month.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Goes {
    /// The rows of `events` that go.
    pub events: u64,
    /// The bytes on disk that go, of every table of a month: an estimate where some rows stay (`present::goes`).
    pub bytes: u64,
    /// The month holds an event that history does not ask below its bottom (docs/spec/collect.md#present-state).
    pub is_history: bool,
}

/// What `keep` would take of each of `months`, from one plan: a month of which nothing goes is not there.
pub async fn goes(store: &Store, months: &[Month]) -> Result<BTreeMap<Month, Goes>, Error> {
    let mut taken: BTreeMap<Month, Goes> = BTreeMap::new();
    let values: Vec<u32> = months.iter().map(|m| m.value()).collect();
    let mut of_months = parts(store, &TABLES).await?;
    of_months.retain(|p| values.contains(&p.value));
    if of_months.is_empty() {
        return Ok(taken);
    }
    let history = present::with_history(store, &values).await?;
    for part in present::goes(store, of_months).await? {
        let month = taken.entry(Month::of_value(part.value)).or_default();
        month.bytes += part.bytes;
        month.events += if part.table == "events" { part.rows } else { 0 };
        month.is_history |= history.contains(&part.value);
    }
    Ok(taken)
}

/// The bytes on disk of each month of the record, of every table that a removal takes whole months of. The partitions
/// before 2020 and from 2040 are no months.
pub async fn month_bytes(store: &Store) -> Result<BTreeMap<Month, u64>, Error> {
    let mut months = BTreeMap::new();
    for part in parts(store, &TABLES).await? {
        if part.value != BEFORE_2020 && part.value != FROM_2040 {
            *months.entry(Month::of_value(part.value)).or_default() += part.bytes;
        }
    }
    Ok(months)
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
    let newest = held.iter().take(NEWEST).next_back();
    let calendar = (1..NEWEST).fold(today, |m, _| m.previous()).min(LAST);
    newest.map_or(calendar, |v| calendar.min(Month::of_value(*v)))
}

/// Finishes the actions that stopped in the middle, with the wait `bound` of a test and none of its halts: those are
/// for the action of the caller.
async fn finish_earlier(
    store: &Store,
    lock: &Lock,
    bound: Option<Duration>,
    is_alone: bool,
) -> Result<Vec<u64>, Error> {
    let mut hooks = Hooks { bound, halt: None };
    finish_locked(store, lock, is_alone, &mut hooks).await
}

/// The first plan that writes a row, with its place in the list.
fn first_form(plans: &[Plan]) -> Option<(usize, &Form)> {
    plans
        .iter()
        .enumerate()
        .find_map(|(at, p)| p.form.as_ref().map(|form| (at, form)))
}

/// Runs `plans` one after the other under `lock`, each as one action with its row, and writes into each what its run
/// did. Each that removes events has a pause of collect of its own: the free of it is the proof that lets its row say
/// `done` (docs/spec/collect.md#prune-pause, step 4). Before the step 0 of each, and before its row, the room of a
/// rewrite is read (docs/spec/flow.md#disk); an action that gives up in the wait for collect has written nothing
/// either. `Some`: an action stopped; the plans before it are done, and it and the ones after it are not.
async fn carry_out(
    store: &Store,
    lock: &Lock,
    plans: &mut [Plan],
    hooks: &mut Hooks<'_, u8>,
) -> Result<Option<Stopped>, Error> {
    let mut changed = false;
    for (at, plan) in plans.iter_mut().enumerate() {
        let statistics = plan.statistics();
        if !statistics.removed().is_empty() {
            disk::take_refusal_off(store).await?;
        }
        let Some(mut form) = plan.form.clone() else {
            // Nothing found, or only `samples` months: a drop of `samples` needs no row, and a run that stops before
            // it is done again whole by the next prune.
            if !plan.samples_months.is_empty() && !hooks.halted(|&s| s == 0).await {
                statistics::copy(store, lock, statistics, &Seen::new()).await?;
                drop_partitions(store, lock, "samples", &plan.samples_months).await?;
            }
            continue;
        };
        if let Some(why) = room::refuses(store, &form).await? {
            return Ok(Some(Stopped::NoRoom(NoRoom {
                at,
                changed,
                run: None,
                why,
            })));
        }
        // Before the pause: an import that runs would go on after it.
        let _import = match form.import() {
            Some(n) => Some(
                import::hold(store, n)
                    .await?
                    .ok_or_else(|| import::runs_now(n))?,
            ),
            None => None,
        };
        if let Form::Import(undo) = &mut form {
            // Under its lock: the run can have gone on since the plan.
            *undo = Undo::of(store, undo.import).await?;
        }
        // Before the row, so a month that `prune_log` names has its copy, and before the pause, which it would make long.
        let seen = statistics::copy(store, lock, statistics, &Seen::new()).await?;
        let pause = Pause::of(store, lock, &form, hooks.bound).await?;
        let mut run = Run::start(store, lock, form).await?;
        changed = true;
        plan.id = Some(run.id);
        let ended = steps(store, lock, pause, &mut run, &seen, hooks).await;
        plan.rows = run.rows;
        match ended {
            Ok(Some(rebuilds)) => plan.rebuilds = rebuilds,
            Ok(None) => return Ok(None),
            Err(Stop::NoRoom(why)) => {
                return Ok(Some(Stopped::NoRoom(NoRoom {
                    at,
                    changed,
                    run: Some(run),
                    why,
                })));
            }
            Err(Stop::IndexIncomplete(lacks)) => {
                return Ok(Some(Stopped::IndexIncomplete(run, lacks)));
            }
            Err(Stop::Failed(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// An action that stopped with nothing broken: it goes on once its cause is gone.
enum Stopped {
    NoRoom(NoRoom),
    /// `Stop::IndexIncomplete`, with its row.
    IndexIncomplete(Run, Incomplete),
}

impl Stopped {
    /// Exit 1, as the same prune later goes on (docs/spec/cli.md#exit-codes).
    fn error(&self, action: &Action) -> Error {
        match self {
            Stopped::NoRoom(stopped) => stopped.error(action),
            Stopped::IndexIncomplete(run, lacks) => Error::PruneIndexIncomplete {
                detail: format!(
                    "prune {} waits: {}. Nothing is removed, and the event is still stored; its prune_log row {} stays \
                     running at step {} of 3",
                    run.form.describe(),
                    match lacks.progress {
                        Some(_) => "id_index is being rebuilt and hides the event",
                        None => "the event is being stored now",
                    },
                    run.id,
                    run.step
                ),
                fix: format!(
                    "bigbrotr rebuild id_index, if no rebuild of it runs; then the same prune, which goes on where it \
                     stopped: bigbrotr prune {}",
                    action.flags()
                ),
                progress: lacks.progress,
            },
        }
    }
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
    // docs/spec/flow.md#disk.
    /// A rewrite found no room for its next partition: the row stays `running` at its last step, and the next prune or
    /// start of maintain with room goes on from there.
    NoRoom(String),
    // docs/spec/data.md#prune-restart.
    /// Step 1 of `--id` found no event while `id_index` can hide it: the row stays `running` at step 0. No error, which
    /// would end the start of maintain, the role that rebuilds the index.
    IndexIncomplete(Incomplete),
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
        } => still_stored(list.kinds(), stores, to.map_or(Level::Skip, Poorer::level))?,
        Action::Marked(_) | Action::Import(_) | Action::Author(_) | Action::Id(_) => {}
    }
    let name = action.name();
    if !dry_run && confirm != Some(name.as_str()) {
        return Err(Error::PruneRefused {
            reason: match confirm {
                None => format!("prune deletes; outside a terminal it needs --confirm={name}"),
                Some(other) => format!(
                    "--confirm={other} does not name the {} {name}",
                    action.object()
                ),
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
            named.push(format!("{} as {}", named_kinds(&at), level.as_str()));
            keys.push(kinds::runs(&at));
        }
    }
    if named.is_empty() {
        return Ok(());
    }
    let rules: Vec<String> = keys
        .iter()
        .flat_map(|runs| runs.split(", "))
        .map(|run| format!("\"{run}\" = \"{}\"", target.as_str()))
        .collect();
    Err(Error::PruneRefused {
        reason: format!(
            "bigbrotr.toml still stores {}. Pruning these rows now would let collect store them again at that level. \
             Change [collect.kinds] first, then run prune",
            named.join(" and ")
        ),
        fix: format!("{}\nthen: {APPLY}", rules.join(", ")),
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
            fix: format!("since = \"{month}-01\"\nthen: {APPLY}"),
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
    /// The row to log; `None` with nothing to do, or with only `samples` months.
    form: Option<Form>,
    /// A drop: the months removed. The other forms: the partitions touched.
    months: Vec<u32>,
    samples_months: Vec<u32>,
    rows: u64,
    bytes: u64,
    events: Option<u64>,
    /// `--to`: the levels above the target that the rows have now, richest first.
    levels: Vec<String>,
    marked: Option<MarkedDoc>,
    /// `--import`: the run.
    import: Option<ImportDoc>,
    removed_at_ms: Option<i64>,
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
            Action::Marked(to) => marked::plan(store, *to).await,
            Action::Import(run) => import::plan(store, *run).await,
            Action::Author(pubkey) => keys::plan(store, Select::Author(*pubkey)).await,
            Action::Id(id) => keys::plan(store, Select::Id(*id)).await,
        };
        Ok(vec![plan?])
    }

    fn doc(
        &self,
        plans: Vec<Plan>,
        held: Option<HeldDoc>,
        not_counted_by: Vec<String>,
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
        let mut doc = PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            what: String::new(),
            before: None,
            since: None,
            kinds: Vec::new(),
            to: None,
            marked: plans.iter().find_map(|p| p.marked.clone()),
            import: plans.iter().find_map(|p| p.import.clone()),
            author: None,
            removed_at_ms: plans.iter().find_map(|p| p.removed_at_ms),
            event: None,
            dry_run,
            months: union(|p| &p.months),
            samples_months: union(|p| &p.samples_months),
            events: plans.iter().map(|p| p.events).sum(),
            rows: plans.iter().map(|p| p.rows).sum(),
            bytes: plans.iter().map(|p| p.bytes).sum(),
            held,
            not_counted_by,
            id: None,
            finished,
            rebuilds,
            free_bytes,
        };
        doc.what = match self {
            Action::Before { month, since } => {
                doc.before = Some(month.to_string());
                doc.since = since.text();
                "months"
            }
            Action::Provenance {
                month,
                since,
                sightings,
            } => {
                doc.before = Some(month.to_string());
                doc.since = since.text().filter(|_| *sightings != Some(false));
                "provenance"
            }
            Action::Kinds {
                list,
                to,
                before,
                stores,
            } => {
                doc.to = to.map(|t| t.as_str().to_owned());
                doc.before = before.map(|m| m.to_string());
                let kinds = list.kinds().iter().zip(stores);
                doc.kinds = kinds
                    .zip(&plans)
                    .map(|((kind, stores), plan)| KindDoc {
                        kind: *kind,
                        stores: stores.as_str().to_owned(),
                        from: plan.levels.clone(),
                        months: plan.months.clone(),
                        events: plan.events.unwrap_or_default(),
                        rows: plan.rows,
                        bytes: plan.bytes,
                        id: plan.id,
                    })
                    .collect();
                if to.is_some() { "level" } else { "kind" }
            }
            Action::Marked(to) => {
                doc.to = Some(to.as_str().to_owned());
                "level"
            }
            Action::Import(_) => "import",
            Action::Author(pubkey) => {
                doc.author = Some(npub(*pubkey));
                "author"
            }
            Action::Id(id) => {
                doc.event = Some(hex::encode(id.0));
                "id"
            }
        }
        .to_owned();
        if !matches!(self, Action::Kinds { .. }) {
            doc.id = plans.iter().find_map(|p| p.id);
        }
        doc
    }
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.form.is_none() && self.samples_months.is_empty()
    }

    /// The months that go whole, whose statistics rows stay.
    fn statistics(&self) -> statistics::Months<'_> {
        let form = self.form.as_ref();
        let months = form.map(Form::statistics).unwrap_or_default();
        statistics::Months {
            samples: &self.samples_months,
            ..months
        }
    }

    /// One plan per kind of `list`, in its order. The kinds with a stored row are found first, so a range of thousands
    /// of kinds that the record does not hold costs one read of the first key column. The query names the ends of the
    /// list, not its kinds: a list of every kind is longer than the statement that ClickHouse takes.
    async fn kinds(
        store: &Store,
        list: &KindList,
        to: Option<Poorer>,
        before: Option<Month>,
    ) -> Result<Vec<Plan>, Error> {
        let stored: Vec<u16> = bulk::limited(store.clickhouse())
            .query("SELECT DISTINCT kind FROM events WHERE kind BETWEEN ? AND ?")
            .bind(list.kinds().iter().min())
            .bind(list.kinds().iter().max())
            .fetch_all()
            .await
            .map_err(ch_error("read the stored kinds of the list"))?;
        let mut plans = Vec::new();
        for &kind in list.kinds() {
            plans.push(if !stored.contains(&kind) {
                Plan {
                    events: Some(0),
                    ..Plan::default()
                }
            } else if let Some(to) = to {
                level::plan(store, Rewrite { kind, to, before }).await?
            } else {
                keys::plan(store, Select::Kind { kind, before }).await?
            });
        }
        Ok(plans)
    }

    /// What `keep` of `month` removes: the partition of the month in `events` and `POINTERS`, but for what stays, and the
    /// `samples` asked in it.
    async fn keep(store: &Store, month: Month) -> Result<Plan, Error> {
        let mut gone = parts(store, &TABLES).await?;
        gone.retain(|p| p.value == month.value());
        let gone = present::goes(store, gone).await?;
        let (samples, record): (Vec<&Part>, Vec<&Part>) =
            gone.iter().partition(|p| p.table == "samples");
        let months = |of: Vec<&Part>| of.first().map(|p| p.value).into_iter().collect();
        let form = (!record.is_empty()).then(|| Form::Keep(month.value()));
        Ok(Plan {
            form,
            months: months(record),
            samples_months: months(samples),
            rows: gone.iter().map(|p| p.rows).sum(),
            bytes: gone.iter().map(|p| p.bytes).sum(),
            ..Plan::default()
        })
    }

    /// What a drop before `month` removes, from the active parts of `system.parts`.
    async fn months(store: &Store, month: Month) -> Result<Plan, Error> {
        let mut gone = parts(store, &TABLES).await?;
        gone.retain(|p| match p.table.as_str() {
            "samples" => p.value < month.value(),
            _ => p.value == BEFORE_2020 || (p.value != FROM_2040 && p.value < month.value()),
        });
        let gone = present::goes(store, gone).await?;
        let mut samples_months: Vec<u32> = gone
            .iter()
            .filter(|p| p.table == "samples")
            .map(|p| p.value)
            .collect();
        samples_months.sort_unstable();
        samples_months.dedup();
        // The months of the marker run without a hole from the oldest month removed to the month before `month`, so
        // the first month kept is the one after the last month of the row: a restart reads it from there.
        // A `samples` month needs no marker (docs/spec/data.md#prune): only `events` and `POINTERS` start it, so no
        // event month that held nothing reads `removed`.
        let record: Vec<&Part> = gone.iter().filter(|p| p.table != "samples").collect();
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
struct Lock {
    session: JobLock,
    removals: RemovalDoor,
}

impl Lock {
    /// `Err(PruneRunning)` while another process holds it, which names each `running` row: a rewrite with no room waits,
    /// and so does an `--id` whose event the index hides, and no process runs them (docs/spec/data.md#prune-restart).
    /// Under the lock it waits for the copies that run, at most `bound` in place of `STOP_WAIT`: also for one of an action
    /// that died, and before anything is removed.
    async fn take(store: &Store, bound: Option<Duration>) -> Result<Lock, Error> {
        if let Some(session) = JobLock::try_take(store, Key::PRUNE).await? {
            let removals = RemovalDoor::open(store, bound.unwrap_or(STOP_WAIT)).await?;
            let lock = Lock { session, removals };
            lock.remove(async { Ok(()) }).await?;
            return Ok(lock);
        }
        let mut named = Vec::new();
        let mut runs = false;
        for r in Run::running(store).await? {
            if room::waits(store, &r).await?.is_some() {
                named.push(format!("{}, waits for room", r.progress()));
            } else if keys::waits(store, &r).await? {
                named.push(format!("{}, waits for id_index", r.progress()));
            } else {
                runs = true;
                named.push(format!("{}, in another process", r.progress()));
            }
        }
        if !runs {
            named.insert(
                0,
                "another process, which can be migrate, holds the prune lock".to_owned(),
            );
        }
        Err(Error::PruneRunning {
            detail: named.join("; "),
        })
    }

    /// Runs the statement `removal`, which removes rows of the record, while nothing writes stored rows again
    /// (`writer::copies`), and under a proof of the lock. Boxed: every step has its future inside its own.
    fn remove<'a, T: Send + 'a>(
        &'a self,
        removal: impl Future<Output = Result<T, Error>> + Send + 'a,
    ) -> Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>> {
        Box::pin(self.removals.alone(async {
            self.prove().await?;
            removal.await
        }))
    }

    /// Proves that the lock is still held (docs/spec/data.md#prune-restart). The client never connects again and
    /// only `release` frees the lock on its session, so an answer proves that the session has held the lock since
    /// `take`. With no answer (a PostgreSQL restart, a terminated backend) another action can hold the lock now, so
    /// this one stops with exit 1 and leaves the row as logged: the next start finishes it.
    async fn prove(&self) -> Result<(), Error> {
        self.session
            .prove("prove the prune lock: its session ended, so another action can run; this one stopped")
            .await
    }

    /// Frees the lock before the session ends, so that the next action of this process takes it at once.
    async fn release(self) -> Result<(), Error> {
        self.session.release("free the prune lock").await
    }
}

/// Runs the next steps of every action that stopped in the middle (`prune_log` `running`): maintain calls it at start,
/// before its first job, and at a tick that finds one (docs/spec/data.md#prune-restart). Returns the ids it finished;
/// `Err(PruneRunning)` while the action still runs in another process; `Err(CollectNotStopped)` when collect or an import
/// has not stopped in 300 s, with each row as it was.
pub async fn finish_running(store: &Store) -> Result<Vec<u64>, Error> {
    finish_running_with(store, Hooks::default()).await
}

/// Whether an action stopped in the middle: its row is `running`, and no process has the lock of the actions.
pub async fn stopped(store: &Store) -> Result<bool, Error> {
    // The lock first: the action that frees it has written its row, so one that ends meanwhile is not found here.
    let runs = store.postgres_run(Again::Always, |pg| async move {
        lock::held(pg, &Key::PRUNE).await
    });
    Ok(!runs.await? && !Run::running(store).await?.is_empty())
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
    let lock = Lock::take(store, hooks.bound).await?;
    let finished = finish_locked(store, &lock, false, &mut hooks).await?;
    lock.release().await?;
    Ok(finished)
}

/// Under the lock, the `running` rows are actions that stopped: none runs now. A row whose steps remove events runs
/// inside a pause of its own, which its end proves and frees; at the bound of its wait the error returns with the row
/// as it was (docs/spec/collect.md#prune-pause, steps 3 and 4). `is_alone`: the caller has the lock of the day job, or who
/// has it stands still (`statistics::alone`).
async fn finish_locked(
    store: &Store,
    lock: &Lock,
    is_alone: bool,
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
        // Before the pause of collect, which would be for nothing. Step 1 looks again: a rebuild can begin in the wait
        // for the writer.
        if keys::waits(store, &run).await? {
            tracing::warn!(
                id = run.id,
                "a prune waits for id_index: its row stays running"
            );
            continue;
        }
        let _import = match run.form.import() {
            Some(n) => match import::hold(store, n).await? {
                Some(lock) => Some(lock),
                None => {
                    tracing::warn!(
                        id = run.id,
                        import = n,
                        "a prune waits for the end of the import that it removes: its row stays running"
                    );
                    continue;
                }
            },
            None => None,
        };
        let takes_statistics = run.step < 3 && !run.form.statistics().removed().is_empty();
        let alone = if is_alone || !takes_statistics {
            None
        } else if let Some(alone) = statistics::alone_now(store).await? {
            Some(alone)
        } else {
            tracing::warn!(
                id = run.id,
                step = run.step,
                "a prune waits for the statistics, which count a day or are rebuilt now: its row stays running"
            );
            continue;
        };
        // A rewrite that comes here has room, or no partition left: then its end, which writes its row, must not hold up the
        // removal that frees the disk.
        disk::take_refusal_off(store).await?;
        if matches!(run.form, Form::Marked(_)) && run.step == 0 {
            // Its selection is not made again: the run ends with the keys that it has (docs/spec/data.md#marked-level), and
            // the call of the log puts them onto the disk.
            let keys = format!("{DOUBT} AND run = {}", run.id);
            doubt::again(&store.copy_door().await?, "prune_keys", &keys).await?;
            run.step = 1;
            run.log(store, lock, "running").await?;
        }
        let pause = Pause::of(store, lock, &run.form, hooks.bound).await?;
        tracing::info!(
            id = run.id,
            step = run.step,
            "finishing a prune that stopped in the middle"
        );
        let ended = steps(store, lock, pause, &mut run, &Seen::new(), hooks).await;
        if let Some(alone) = alone {
            alone.release().await?;
        }
        match ended {
            Ok(_) => finished.push(run.id),
            Err(Stop::NoRoom(reason)) => {
                tracing::warn!(id = run.id, step = run.step, %reason, "a prune waits for room: its row stays running");
                run.keep_copied(store).await;
            }
            Err(Stop::IndexIncomplete(_)) => {
                tracing::warn!(
                    id = run.id,
                    step = run.step,
                    "a prune waits for id_index: its row stays running"
                );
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

/// The sign of life of a role that waits for a prune (docs/spec/flow.md#late-role): it holds neither the lock of its
/// writer nor the schema lock then, so a session of its name holds `prune_waits`, which PostgreSQL ends with the process.
pub struct Waiting {
    _session: tokio_postgres::Client,
}

impl Waiting {
    pub async fn open(store: &Store, role: &str) -> Result<Waiting, Error> {
        let mut config = store.pg_config.clone();
        config.application_name(format!("bigbrotr {role}"));
        let (session, _) = postgres_client(&config).await?;
        let take = format!("SELECT pg_advisory_lock_shared({})", Key::PRUNE_WAITS.sql());
        session
            .execute(&take, &[])
            .await
            .map_err(pg_error("take the lock prune_waits"))?;
        Ok(Waiting { _session: session })
    }
}

/// The pause of collect (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause` on a PostgreSQL session of
/// its own, taken under the lock `prune`. A crash or a dropped `Pause` ends the session and frees it, so collect never
/// waits for a dead prune.
struct Pause(JobLock);

impl Pause {
    /// The pause for the steps of `form`: `None` for a form that removes no event. `bound` in place of `STOP_WAIT`. A
    /// `--to` is refused as a form with a pause while a collect that was killed left epochs with bodies: they hold their
    /// events at the level of their time.
    async fn of(
        store: &Store,
        lock: &Lock,
        form: &Form,
        bound: Option<Duration>,
    ) -> Result<Option<Pause>, Error> {
        if !form.removes_events() {
            let lowers = matches!(form, Form::Level(_));
            if lowers && store.collect_writer_runs().await? != Runs::Lock {
                no_epoch_comes_back(store, form).await?;
            }
            return Ok(None);
        }
        // `PruneStands` reads when this session last answered: what the prune waited for until now, as a day of the
        // statistics, held up nobody.
        lock.prove().await?;
        Pause::take(store, bound.unwrap_or(STOP_WAIT), form)
            .await
            .map(Some)
    }

    /// Takes `prune_pause`, replaces the token of the collect fence, then waits until collect and the imports have stopped.
    /// At `bound`, or at an error after the take, it frees the lock and returns the error: no step has run. The caller holds
    /// the job lock of the import run of `form`.
    async fn take(store: &Store, bound: Duration, form: &Form) -> Result<Pause, Error> {
        let pause = Pause(JobLock::take(store, Key::PRUNE_PAUSE).await?);
        // The token before the first read of the collect lock: a writer that takes its lock after that read finds
        // the new token, and one that took it before is the holder that the wait sees (docs/spec/collect.md#collect-fence).
        let stopped = async {
            store.fence_collect().await?;
            writers_stopped(store, bound, form.import()).await?;
            no_epoch_comes_back(store, form).await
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

/// `Err(CollectNotStopped)` while the journals hold epochs of a collect that did not end its chain, which its next start
/// writes again with what `form` takes: bodies, and for a form that removes events their samples too.
async fn no_epoch_comes_back(store: &Store, form: &Form) -> Result<(), Error> {
    let epochs = epoch_journal::come_again(store.postgres(), form.removes_events()).await?;
    if epochs == 0 {
        return Ok(());
    }
    Err(Error::CollectNotStopped {
        detail: format!(
            "collect stopped in the middle of its work, and its next start writes its last {epochs} epochs again"
        ),
        fix: format!("{}, then run the prune again", Service::Collect.start()),
    })
}

/// Waits until every writer of new bodies has stopped: collect, then each import (docs/spec/data.md#writer-stopped). A
/// writer that has stopped stays so while the pause is held: one that starts reads `prune_pause` under its lock before it
/// writes, and its earlier process has nothing left that runs. Writers that have stopped at the call pass also with a
/// `bound` of 0. Each read has the bound `STOP_WAIT` whatever `bound` is, so a hung read never hangs the prune. At `bound`:
/// `Err(CollectNotStopped)`, exit 1, which names a writer and what still ran of it. The caller holds the job lock of the
/// import run `held`.
async fn writers_stopped(
    store: &Store,
    bound: Duration,
    held: Option<NonZeroU16>,
) -> Result<(), Error> {
    let called = tokio::time::Instant::now();
    let mut said = None;
    loop {
        let read = async {
            let of_collect = store.collect_writer_runs().await?;
            if of_collect != Runs::Nothing {
                return Ok(Some((Writes::Collect, of_collect)));
            }
            let live = store.live_imports(held).await?;
            let first = live.first().copied();
            Ok::<_, Error>(first.map(|(run, runs)| (Writes::Import(run), runs)))
        };
        let live = tokio::time::timeout(STOP_WAIT, read).await.map_err(|_| {
            Error::CollectNotStopped {
                detail: format!(
                    "the engines did not say in {} s whether collect and the imports have stopped",
                    STOP_WAIT.as_secs()
                ),
                fix: "bigbrotr doctor, then run the prune again".to_owned(),
            }
        })??;
        let Some((writer, runs)) = live else {
            return Ok(());
        };
        let waited = called.elapsed();
        if waited >= bound {
            return Err(not_stopped(writer, runs, bound));
        }
        if said != Some(writer) {
            match writer {
                // The plan says that collect stands still, and it stops at its next tick.
                Writes::Collect => tracing::info!("the prune waits: {writer} has not stopped"),
                // A command shows its warnings.
                _ => tracing::warn!(
                    "the prune waits, at most {} s: {writer} has not stopped; nothing is removed yet",
                    bound.as_secs()
                ),
            }
            said = Some(writer);
        }
        tokio::time::sleep(STOP_POLL.min(bound - waited)).await;
    }
}

/// A writer of bodies that a prune waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writes {
    Collect,
    Import(NonZeroU16),
}

impl std::fmt::Display for Writes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Writes::Collect => f.write_str("collect"),
            Writes::Import(run) => write!(f, "import {run}"),
        }
    }
}

/// The error of a prune that gave up at its `bound`, while `runs` was left of `writer`.
fn not_stopped(writer: Writes, runs: Runs, bound: Duration) -> Error {
    let again = match writer {
        Writes::Collect => "docker compose logs collect --tail 50".to_owned(),
        // No process of it that a person can stop.
        Writes::Import(_) if matches!(runs, Runs::Inserts(_)) => {
            "bigbrotr doctor; an insert of a process that ended goes on in ClickHouse to its own end".to_owned()
        }
        Writes::Import(run) => {
            format!("stop import {run} with Ctrl-C, and run the same import again after the prune")
        }
    };
    let fix = format!("run the prune again; if it gives up again: {again}");
    let left = match runs {
        Runs::Inserts(n) => {
            format!("its lock is free and {n} of its inserts still run in ClickHouse")
        }
        Runs::Lock | Runs::Nothing => "it still holds its lock".to_owned(),
    };
    Error::CollectNotStopped {
        detail: format!("{writer} did not stop in {} s: {left}", bound.as_secs()),
        fix,
    }
}

// docs/spec/data.md#prune-restart.
/// What one action removes, as its `prune_log` row holds it: the form (`what`) and its arguments (`arg`), by which each
/// step names its rows again after a restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Form {
    /// `--before`: whole `created_at` months of `events` and `POINTERS`, and `samples` by `asked_at`.
    Months(Vec<u32>),
    /// `keep`: one whole `created_at` month of `events` and `POINTERS`, and the `samples` asked in it.
    Keep(u32),
    /// `--provenance --before`: whole `created_at` months of `POINTERS`.
    Provenance(Vec<u32>),
    /// One kind of `--kinds`, `--author`, `--id`: the events that a selection finds, by their keys in `prune_keys`.
    Keys(Select),
    /// `--import`: the sightings of a run, and the events that only it brought, by their keys in `prune_keys`.
    Import(Undo),
    /// One kind of `--kinds --to`: the rows of a kind above a level, written again at that level.
    Level(Rewrite),
    /// `--marked`: the lowered rows of the marked events, by their keys in `prune_keys`.
    Marked(Poorer),
}

impl Form {
    pub(super) fn what(&self) -> &'static str {
        match self {
            Form::Months(_) => "months",
            Form::Keep(_) => "keep",
            Form::Provenance(_) => "provenance",
            Form::Keys(select) => select.what(),
            Form::Import(_) => "import",
            Form::Level(_) | Form::Marked(_) => "level",
        }
    }

    /// The JSON of `arg` (docs/spec/data.md#small-record).
    fn arg(&self) -> String {
        match self {
            Form::Months(_) | Form::Keep(_) | Form::Provenance(_) => {
                serde_json::to_string(self.months()).unwrap_or_default()
            }
            Form::Keys(select) => select.arg(),
            Form::Import(undo) => serde_json::to_string(undo).unwrap_or_default(),
            Form::Level(rewrite) => rewrite.arg(),
            Form::Marked(to) => marked::arg(*to),
        }
    }

    fn parse(what: &str, arg: &str) -> Option<Form> {
        match what {
            "months" => serde_json::from_str(arg).ok().map(Form::Months),
            "keep" => serde_json::from_str(arg)
                .ok()
                .map(|[month]: [u32; 1]| Form::Keep(month)),
            "provenance" => serde_json::from_str(arg).ok().map(Form::Provenance),
            "import" => serde_json::from_str(arg).ok().map(Form::Import),
            "level" => {
                let marked = || marked::parse(arg).map(Form::Marked);
                Rewrite::parse(arg).map(Form::Level).or_else(marked)
            }
            _ => Select::parse(what, arg).map(Form::Keys),
        }
    }

    /// The tables whose rows the steps remove or write.
    fn tables(&self) -> Vec<&'static str> {
        match self {
            Form::Months(_) | Form::Keep(_) | Form::Keys(_) | Form::Import(_) => TABLES.to_vec(),
            Form::Provenance(_) => POINTERS.map(|(table, _)| table.as_str()).to_vec(),
            Form::Level(_) | Form::Marked(_) => vec!["events"],
        }
    }

    /// A form that removes events pauses collect (docs/spec/collect.md#prune-pause, step 1); `--provenance` and
    /// `--to` keep every body.
    fn removes_events(&self) -> bool {
        !matches!(self, Form::Provenance(_) | Form::Level(_) | Form::Marked(_))
    }

    /// A form that names events by key: step 1 writes them into `prune_keys`, and the end deletes them. Those of a form by
    /// month are the ones that stay (`present`).
    fn has_keys(&self) -> bool {
        !matches!(self, Form::Provenance(_) | Form::Level(_))
    }

    /// The run of `--import`.
    fn import(&self) -> Option<NonZeroU16> {
        match self {
            Form::Import(undo) => Some(undo.import),
            _ => None,
        }
    }

    /// The months of a drop, the `removed` marker; empty for the other forms.
    pub(super) fn months(&self) -> &[u32] {
        match self {
            Form::Months(months) | Form::Provenance(months) => months,
            Form::Keep(month) => std::slice::from_ref(month),
            Form::Keys(_) | Form::Import(_) | Form::Level(_) | Form::Marked(_) => &[],
        }
    }

    /// The `created_at` months that go whole, whose statistics rows stay.
    fn statistics(&self) -> statistics::Months<'_> {
        let months = self.months();
        statistics::Months {
            events: match self {
                Form::Provenance(_) => &[],
                _ => months,
            },
            sightings: months,
            samples: &[],
        }
    }

    /// The `asked_at` months of `samples` that go with the months of a drop.
    async fn samples(&self, store: &Store) -> Result<Vec<u32>, Error> {
        let kept = match self {
            Form::Months(months) => kept_from(months).unwrap_or(FIRST).value(),
            Form::Keep(month) => return Ok(vec![*month]),
            _ => return Ok(Vec::new()),
        };
        let parts = parts(store, &["samples"]).await?;
        Ok(parts
            .iter()
            .map(|p| p.value)
            .filter(|v| *v < kept)
            .collect())
    }

    /// The locators whose rows the action changes, which maintain rebuilds (docs/spec/data.md#prune): every one after
    /// a removal of events; `tags` after `--to meta`, whose rows keep only `d`; none when every event keeps its tags.
    fn locators(&self) -> &'static [Locator] {
        match self {
            Form::Months(_) | Form::Keep(_) | Form::Keys(_) | Form::Import(_) => &LOCATORS,
            Form::Level(Rewrite {
                to: Poorer::Meta, ..
            })
            | Form::Marked(Poorer::Meta) => &[Locator::Tags],
            Form::Provenance(_) | Form::Level(_) | Form::Marked(_) => &[],
        }
    }

    /// `months 2024-11 → 2024-12`, `kind 4 before 2025-01`: the form and its arguments, as doctor prints them.
    fn describe(&self) -> String {
        match self {
            Form::Months(months) => format!("months {}", span(months)),
            Form::Keep(month) => format!("keep {}", partition_name(*month)),
            Form::Provenance(months) => format!("provenance {}", span(months)),
            Form::Keys(select) => select.describe(),
            Form::Import(undo) => format!("import {}", undo.import),
            Form::Level(rewrite) => rewrite.describe(),
            Form::Marked(to) => format!("level marked → {}", to.as_str()),
        }
    }
}

/// The error of a row of `prune_log` that `Form::parse` does not know.
fn unread(id: u64, what: &str) -> Error {
    Error::PruneRefused {
        reason: format!("prune_log row {id} has a form {what} whose arg this build does not read"),
        fix: "bigbrotr doctor --report > report.json: open an issue and attach the file".to_owned(),
    }
}

/// One action as its `prune_log` row holds it.
#[derive(Clone, Debug)]
pub(super) struct Run {
    pub(super) id: u64,
    at_ms: i64,
    pub(super) form: Form,
    /// The tables of its row; none at the end of an action by author or id that found no event.
    tables: Vec<&'static str>,
    pub(super) step: u8,
    rows: u64,
    updated_ms: i64,
    /// Before the first change of this process.
    since: Since,
    copied: Copied,
}

/// The partitions whose poorer copies count as there. A run that goes on after a stop writes those that can be missing on
/// the disk again (docs/spec/flow.md#doubt), and one that stops for room each few seconds writes them again once.
#[derive(Clone, Debug)]
pub(super) enum Copied {
    /// No other process wrote a copy of the run, or its step 2 is in the log, after its call.
    All,
    /// Those that this process wrote, or found whole.
    Of(BTreeSet<u32>),
}

impl Copied {
    pub(super) fn has(&self, partition: u32) -> bool {
        match self {
            Copied::All => true,
            Copied::Of(partitions) => partitions.contains(&partition),
        }
    }

    pub(super) fn add(&mut self, partition: u32) {
        if let Copied::Of(partitions) = self {
            partitions.insert(partition);
        }
    }
}

/// A run that stopped for room, and what a call covers of it while none fails after it.
#[derive(Debug)]
pub(crate) struct Covered {
    run: u64,
    since: Since,
    partitions: BTreeSet<u32>,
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
        let since = store.disk().since();
        let stopped = store.copied.lock().unwrap_or_else(PoisonError::into_inner);
        let copied = |id, step| match stopped.as_ref() {
            _ if step >= 2 => Copied::All,
            Some(s) if s.run == id && s.since == since => Copied::Of(s.partitions.clone()),
            _ => Copied::Of(BTreeSet::new()),
        };
        rows.into_iter()
            .map(|r| {
                let form = Form::parse(&r.what, &r.arg).ok_or_else(|| unread(r.id, &r.what))?;
                Ok(Run {
                    id: r.id,
                    at_ms: r.at_ms,
                    tables: form.tables(),
                    form,
                    step: r.step,
                    rows: r.rows,
                    updated_ms: r.updated_ms,
                    since,
                    copied: copied(r.id, r.step),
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
            tables: form.tables(),
            form,
            step: 0,
            rows: 0,
            updated_ms: now - 1,
            since: store.disk().since(),
            copied: Copied::All,
        };
        run.log(store, lock, "running").await?;
        Ok(run)
    }

    /// A new version of the row, under a proof of the lock: `updated` is the version, so each write is later than the
    /// one before. What the row says is on the disk before it.
    async fn log(&mut self, store: &Store, lock: &Lock, state: &str) -> Result<(), Error> {
        store.disk().sync(self.since).await?;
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
            .bind(&self.tables)
            .bind(state)
            .bind(self.step)
            .bind(self.rows)
            .bind(self.updated_ms)
            .execute()
            .await
            .map_err(ch_error("write the prune_log row"))
    }

    /// After a stop for room: what this process wrote is on the disk, unless the call says that it is not.
    async fn keep_copied(&self, store: &Store) {
        let Copied::Of(partitions) = &self.copied else {
            return;
        };
        let covered = store.disk().sync(self.since).await.is_ok();
        *store.copied.lock().unwrap_or_else(PoisonError::into_inner) = covered.then(|| Covered {
            run: self.id,
            since: self.since,
            partitions: partitions.clone(),
        });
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
/// of a form that has some, and the other forms skip it; step 2 removes the rows that point to an event (`--to`: writes the
/// poorer rows); step 3 removes the events (`--to`: the richer rows; `--marked`: nothing, as the lowered row wins). A
/// form that removes events runs them inside `pause`, which the end proves before the row `done`. `seen`: what the copies
/// of the statistics rows are of. Returns the rebuild jobs queued; `None` where a `Kill` of `hooks` stopped it.
async fn steps(
    store: &Store,
    lock: &Lock,
    pause: Option<Pause>,
    run: &mut Run,
    seen: &Seen,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Option<Vec<String>>, Stop> {
    let months = match remove(store, lock, run, seen, hooks).await {
        Ok(Some(months)) => months,
        // A kill frees the pause with its session; an action that stopped has no step that runs now.
        stopped => {
            free(pause).await;
            return stopped.map(|_| None);
        }
    };
    kept::tidy(store, lock, &months).await?;
    if let Some(pause) = pause {
        pause.prove().await?;
    }
    let mut rebuilds = queue_rebuilds(store, lock, run.id, &months, run.form.locators()).await?;
    if let Form::Import(undo) = &mut run.form {
        import::name_left(store, run.id, undo).await?;
        let import = undo.import;
        // Before the `imports` row goes: an answer finds these kinds in one of the two rows at any moment.
        run.log(store, lock, "running").await?;
        rebuilds.extend(import::forget(store, lock, run.id, import).await?);
    }
    if let Form::Keys(Select::Author(author)) = run.form {
        rebuilds.extend(author::leave(store, lock, run.id, author).await?);
    }
    if run.form.has_keys() {
        keys::forget(store, lock, run.id).await?;
    }
    // So that no table is rebuilt after an action that only keeps an author out. A run that a kill stopped after the
    // delete of its keys has rows.
    if matches!(run.form, Form::Keys(_)) && months.is_empty() && run.rows == 0 {
        run.tables.clear();
    }
    run.log(store, lock, "done").await?;
    Ok(Some(rebuilds))
}

/// The steps of `run` and the deletes of its end, which are the last changes of the record; returns the months whose
/// locators maintain rebuilds, and `None` where a `Kill` of `hooks` stopped it.
async fn remove(
    store: &Store,
    lock: &Lock,
    run: &mut Run,
    seen: &Seen,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Option<Vec<u32>>, Stop> {
    if hooks.halted(|&s| run.step >= s).await {
        return Ok(None);
    }
    if run.step < 3 {
        // A day of the day job, or a rebuild, that ended since the copy changed the rows: under a disk guard, or while the
        // action stood still.
        let samples = run.form.samples(store).await?;
        let months = statistics::Months {
            samples: &samples,
            ..run.form.statistics()
        };
        statistics::copy(store, lock, months, seen).await?;
    }
    if let Some(import) = run.form.import() {
        import::cut_off(store, lock, run.id, import).await?;
    }
    if matches!(
        (&run.form, run.step),
        (Form::Months(_) | Form::Keep(_), 1 | 2)
    ) {
        // A stop freed the pause of collect, and the keys lack the newer versions that it wrote since; a restore brings no
        // key back. `events` holds every version until step 3.
        present::write(store, lock, run.id, &run.form).await?;
        present::name(store, lock, run.id).await?;
    }
    for step in run.step + 1..=3 {
        if step == 1 && !run.form.has_keys() {
            continue;
        }
        run.rows += work(store, lock, run, step).await?;
        run.step = step;
        run.log(store, lock, "running").await?;
        if hooks.halted(|&s| run.step >= s).await {
            return Ok(None);
        }
    }
    end(store, lock, run).await.map(Some)
}

/// Step `step` of `run`: the rows it removed.
async fn work(store: &Store, lock: &Lock, run: &mut Run, step: u8) -> Result<u64, Stop> {
    Ok(match (&run.form, step) {
        (Form::Months(_) | Form::Keep(_), 1) => {
            present::write(store, lock, run.id, &run.form).await?;
            0
        }
        (Form::Keys(select), 1) => {
            keys::write(store, lock, run.id, *select).await?;
            0
        }
        (Form::Import(undo), 1) => {
            import::write(store, lock, run.id, undo).await?;
            0
        }
        (Form::Marked(to), 1) => {
            marked::write(store, lock, run.id, *to).await?;
            0
        }
        (Form::Months(_) | Form::Keep(_), 2) => {
            let samples = run.form.samples(store).await?;
            let mut rows = drop_partitions(store, lock, "samples", &samples).await?;
            for (table, _) in POINTERS {
                rows += present::leave(store, lock, (run.id, &run.form), table).await?;
            }
            rows
        }
        (Form::Provenance(months), 2) => {
            let mut rows = 0;
            for (table, _) in POINTERS {
                rows += drop_partitions(store, lock, table.as_str(), months).await?;
            }
            rows
        }
        (Form::Keys(_), 2) => keys::pointers(store, lock, run.id).await?,
        (Form::Import(undo), 2) => import::pointers(store, lock, run.id, undo.import).await?,
        (Form::Level(rewrite), 2) => {
            level::insert(store, lock, *rewrite, &mut run.copied).await?;
            0
        }
        (Form::Marked(to), 2) => {
            let lowering = Lowering {
                run: run.id,
                to: *to,
            };
            marked::lower(store, lock, lowering, &mut run.copied).await?;
            0
        }
        // The row says step 3 right after the drop, before the delete of `torn`: a restart from step 3 does not drop
        // the partitions again, so it keeps the rows that collect wrote into them since.
        (Form::Months(_) | Form::Keep(_), _) => {
            present::leave(store, lock, (run.id, &run.form), Table::Events).await?
        }
        (Form::Provenance(_) | Form::Marked(_), _) => 0,
        (Form::Keys(_), _) => keys::events(store, lock, run.id).await?,
        (Form::Import(_), _) => import::events(store, lock, run.id).await?,
        (Form::Level(rewrite), _) => level::delete(store, lock, *rewrite).await?,
    })
}

/// The deletes of the end, which add to the rows of `run`; returns the months whose locators maintain rebuilds.
async fn end(store: &Store, lock: &Lock, run: &mut Run) -> Result<Vec<u32>, Stop> {
    Ok(match &run.form {
        Form::Months(_) | Form::Keep(_) => {
            let months = run.form.months().to_vec();
            let kept = kept_from(&months).unwrap_or(FIRST);
            run.rows += torn(store, lock, run, kept).await?;
            months
        }
        Form::Keys(_) => {
            // collect writes beside a run that stopped after step 2 until `finish_running` pauses it again: a copy or
            // an audit of a removed id is then a row whose body step 3 dropped. With the writer stopped, the rows of
            // the keys go again.
            run.rows += keys::pointers(store, lock, run.id).await?;
            keys::months(store, run.id).await?
        }
        Form::Import(undo) => {
            run.rows += import::pointers(store, lock, run.id, undo.import).await?;
            import::left(store, lock, run.id).await?;
            keys::months(store, run.id).await?
        }
        Form::Provenance(months) => months.clone(),
        Form::Level(rewrite) => level::months(store, *rewrite).await?,
        Form::Marked(_) => {
            let (months, events) = marked::mark(store, lock, run.id).await?;
            run.rows = events;
            months
        }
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
    let drop = store.clickhouse().query(&format!(
        "ALTER TABLE `{table}` {} {NO_DROP_LIMIT}",
        commands.join(", ")
    ));
    lock.remove(async {
        let sent = drop.execute().await;
        sent.map_err(ch_error(format!("drop the partitions of {table}")))
    })
    .await?;
    Ok(rows)
}

/// The rows of `POINTERS` of the removed months whose event is gone. The steps run inside the pause, with the writer of
/// collect stopped; but a prune killed after step 2 frees its pause, and collect then writes into the removed months
/// until `finish_running` pauses it again: a sighting or a transition of a body that step 3 then drops. A lightweight
/// delete removes them; it is idempotent, so a restart from step 3 runs it again. Returns the rows removed, each key
/// once.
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
    let mut rows = 0;
    for (table, key) in POINTERS {
        rows += delete_marked(store, lock, table, &window, key, Beside::Nobody).await?;
    }
    Ok(rows)
}

/// Who writes the table while a delete runs. A row that is left after it says that the delete was not made only where
/// nobody writes: beside collect it can be a row of just now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nobody,
    Collect,
}

/// A lightweight delete of the rows of `table` that `filter` keeps, under a proof of the lock, and the mark
/// `repeats.pruned_at` of each partition it touched, so maintain compacts them (docs/spec/data.md#prune); their parts
/// leave the part snapshot, so `doctor` never takes an emptied part for a lost one. Returns the rows removed, each
/// `key` once (`uniqExact`), at any number of unmerged copies; with none, nothing is sent.
async fn delete_marked(
    store: &Store,
    lock: &Lock,
    table: Table,
    filter: &str,
    key: &str,
    beside: Beside,
) -> Result<u64, Error> {
    let ch = bulk::limited(store.clickhouse());
    let name = table.as_str();
    let per_partition: Vec<(String, u64)> = ch
        .query(&format!(
            "SELECT _partition_id, uniqExact({key}) FROM {name} WHERE {filter} GROUP BY _partition_id"
        ))
        .fetch_all()
        .await
        .map_err(ch_error(format!("read the rows of {name} to delete")))?;
    if per_partition.is_empty() {
        return Ok(0);
    }
    let delete = ch.query(&format!("DELETE FROM {name} WHERE {filter}"));
    lock.remove(async {
        let sent = delete.execute().await;
        sent.map_err(ch_error(format!("delete the rows of {name}")))
    })
    .await?;
    if beside == Beside::Nobody {
        keys::gone(store, name, filter).await?;
    }
    // A lightweight delete frees its space when maintain compacts the partition. The marks follow their delete with
    // no proof of their own: they name only the partitions that this delete touched.
    let at = SystemTime::now();
    for (partition, _) in &per_partition {
        if let Ok(part) = partition.parse::<i32>() {
            repeats::mark_pruned(store.postgres(), table, part, at).await?;
        }
    }
    let pruned: Vec<&str> = per_partition.iter().map(|(p, _)| p.as_str()).collect();
    part_snapshot::forget(store.postgres(), name, &pruned).await?;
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
    // No month: `--import` of a run whose events another source saw too, so no locator lost a row.
    if locators.is_empty() || months.is_empty() {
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

/// The `created_at` of the partition `p` of `events` and `POINTERS`: before 2020, from 2040, or one month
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{
        Action, Args, FIRST, Form, History, KindList, Level, Month, Poorer, Rewrite, Select,
        collected, first_kept, kept_from, refuse, span,
    };
    use crate::Error;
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

    // Property: the first month that `keep` never removes is the older one of the third newest calendar month and the
    // third newest month of the record: with a record up to today, with one that stopped long ago, with one that holds
    // events of the future, with fewer than 3 months, and over a turn of the year. The partitions before 2020 and from
    // 2040 are no months. Source of truth: docs/spec/config.md#keep ("the 3 newest months are never removed"; "the two
    // overflow partitions … are never touched"), the months written out here.
    #[test]
    fn newest_months_of_keep() {
        for (today, stored, first) in [
            (
                "2027-05",
                &[202_701, 202_702, 202_703, 202_704, 202_705][..],
                "2027-03",
            ),
            ("2027-01", &[202_610, 202_611, 202_612, 202_701], "2026-11"),
            ("2027-05", &[202_411, 202_412, 202_501, 202_502], "2024-12"),
            ("2027-05", &[202_705, 203_001, 203_002, 203_003], "2027-03"),
            ("2027-05", &[202_501, 202_501, 202_502], "2025-01"),
            ("2027-05", &[0, 1, 202_704, 202_705], "2027-03"),
            ("2027-05", &[], "2027-03"),
            ("2041-06", &[1, 203_910, 203_911, 203_912], "2039-10"),
        ] {
            assert_eq!(
                first_kept(Month::parse(today).unwrap(), stored.iter().copied()).to_string(),
                first,
                "{today} {stored:?}"
            );
        }
    }

    fn before(m: Month, since: History) -> Action {
        Action::Before { month: m, since }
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
    // the target (skip for a removal), at the boundary of equal levels it passes; the confirmation is the list as
    // typed, the npub or the hex id. Source of truth: docs/spec/config.md#prune (the three stops),
    // docs/spec/cli.md#prune (name).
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

    // Property: a prune that the file would undo, `--before` and `--kinds`, ends with the key to change and the one way
    // to apply it. Source of truth: docs/spec/config.md#reload, the example of docs/spec/cli.md#prune.
    #[test]
    fn fix_names_the_one_way() {
        let kinds = Action::Kinds {
            list: KindList::parse("7").unwrap(),
            to: None,
            before: None,
            stores: vec![Level::Meta],
        };
        let refusals = [
            (
                collected(Month::new(2025, 1), History::All, ""),
                "since = \"2025-01-01\"",
            ),
            (refuse(&kinds, Some("7"), false), "\"7\" = \"skip\""),
        ];
        for (refused, key) in refusals {
            let Err(Error::PruneRefused { fix, .. }) = refused else {
                panic!("not refused: {key}")
            };
            assert_eq!(
                fix,
                format!("{key}\nthen: bigbrotr config env && docker compose up -d")
            );
        }
    }

    // Property: the refusal of a list names each kind that the file stores richer than the target, with its level,
    // consecutive ones as a range, and gives the rule of each; a kind at the target is not named; another order or
    // another spelling of the list confirms nothing. Source of truth: docs/spec/config.md#prune (the stop of
    // `--kinds`), docs/spec/config.md#kinds (the left side of a rule: a number or a range), docs/spec/cli.md#prune
    // ("the kinds as typed").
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
            "\"4\" = \"meta\", \"30000-30001\" = \"meta\"\n\
             then: bigbrotr config env && docker compose up -d"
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
            &[
                "--kinds",
                "30000-30099",
                "--to",
                "meta",
                "--before",
                "2025-01",
            ],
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
        assert!(
            args.action().is_err(),
            "the levels of the file were not read"
        );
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
