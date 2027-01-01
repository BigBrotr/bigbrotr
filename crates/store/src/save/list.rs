//! What is at the target, and under which names. Each installation has a folder of its own there; in it each thing that is
//! saved has one, and in that each copy has one, named by the time when it was begun:
//!
//! ```text
//! <installation>/days/2026-12-31/2027-01-01T031005Z/     a day of the tray
//! <installation>/months/events-202611/2026-12-31T031210Z/
//! <installation>/counts/1798773005/2027-01-01T040000Z/   the rows of one count, of every table
//! <installation>/state/2027-01-01T031105Z/               PostgreSQL, the whole tables, the settings
//! ```
//!
//! The last file of a copy is `list.json`, which names every other one. A folder without it does not count.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::time::Date;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Month;
use super::place::{Target, is_name};
use crate::tables::TABLES;
use crate::{Engine, Error, count};

const LIST: &str = "list.json";
/// A file of this name beside the list: `backup check` found a file of this copy that is not what the list says. The copy
/// is made again, and until then it gives what is good of it.
const DAMAGED: &str = "damaged";

/// When a copy was begun: the clock of ClickHouse, UTC, to the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Stamp {
    pub day: Date,
    second: u32,
}

impl Stamp {
    pub(super) fn of_unix(seconds: u32) -> Stamp {
        Stamp {
            day: Date::from_days(i64::from(seconds / 86_400)),
            second: seconds % 86_400,
        }
    }

    pub(super) fn begin(day: Date) -> Stamp {
        Stamp { day, second: 0 }
    }

    /// `time`, which the clock of PostgreSQL never gave: it was written from a stamp.
    pub(super) fn of(time: SystemTime) -> Stamp {
        let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        Stamp::of_unix(u32::try_from(since.as_secs()).unwrap_or(u32::MAX))
    }

    pub(super) fn time(self) -> SystemTime {
        let days = u64::try_from(self.day.days()).unwrap_or(0);
        UNIX_EPOCH + Duration::from_secs(days * 86_400 + u64::from(self.second))
    }

    pub(super) fn parse(text: &str) -> Option<Stamp> {
        let (day, time) = text.strip_suffix('Z')?.split_once('T')?;
        let of = |part: &str| part.parse::<u32>().ok();
        let (h, m, s) = (
            of(time.get(..2)?)?,
            of(time.get(2..4)?)?,
            of(time.get(4..)?)?,
        );
        let stamp = Stamp {
            day: Date::parse_day(day)?,
            second: h * 3_600 + m * 60 + s,
        };
        (stamp.to_string() == text).then_some(stamp)
    }
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (h, m, s) = (self.second / 3_600, self.second / 60 % 60, self.second % 60);
        write!(f, "{}T{h:02}{m:02}{s:02}Z", self.day)
    }
}

/// What has copies, in the order in which it comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    State,
    /// The rows of the count of this number.
    Count(u32),
    Month(Month),
    Day(Date),
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            What::State => f.write_str("state"),
            What::Count(number) => write!(f, "counts/{number}"),
            What::Month(m) => write!(f, "months/{}-{}", m.table, m.partition),
            What::Day(day) => write!(f, "days/{day}"),
        }
    }
}

impl What {
    /// Its rows passed the tray, so the copies of the days have those that came since its own copy.
    pub(super) fn is_of_tray(&self) -> bool {
        matches!(self, What::Month(month) if month.is_of_tray())
    }

    /// Of its name, as `Display` writes it.
    pub(super) fn named(name: &str) -> Option<What> {
        What::parse(&name.split('/').collect::<Vec<_>>())
    }

    /// `None` of a name that is not of this form, or of a table that this program does not have.
    fn parse(names: &[&str]) -> Option<What> {
        match names {
            ["state"] => Some(What::State),
            ["days", day] => Date::parse_day(day).map(What::Day),
            ["counts", number] => number.parse().ok().map(What::Count),
            ["months", month] => {
                let (table, partition) = month.rsplit_once('-')?;
                let ours =
                    |t: &&crate::tables::Table| t.engine == Engine::ClickHouse && t.name == table;
                Some(What::Month(Month {
                    table: TABLES.iter().find(ours)?.name,
                    partition: partition.parse().ok()?,
                }))
            }
            _ => None,
        }
    }
}

/// The folder of a copy, as a path of the target.
pub(super) fn folder(installation: &str, what: What, at: Stamp) -> String {
    format!("{installation}/{what}/{at}")
}

/// What is known of a copy from the names of its files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Copy {
    Whole,
    Damaged,
    /// It has no list: it is being written, or its writer stopped.
    Cut,
    /// Its time is not here yet, so the clock was wrong when it was made, and the time says nothing of what it has.
    Ahead,
}

/// The copies of one installation, by the names of their files: nothing in them was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shelf {
    copies: BTreeMap<What, BTreeMap<Stamp, Copy>>,
    /// The months of tables that this program does not have: a later one made them.
    pub unknown: Vec<String>,
}

impl Shelf {
    /// Of the paths `files`, all below the folder `installation`.
    pub(super) fn of<'a>(installation: &str, files: impl Iterator<Item = &'a str>) -> Shelf {
        let mut shelf = Shelf::default();
        for path in files {
            let Some(path) = path.strip_prefix(installation) else {
                continue;
            };
            let names: Vec<&str> = path.split('/').skip(1).collect();
            let [what @ .., at, file] = names.as_slice() else {
                continue;
            };
            let Some(at) = Stamp::parse(at) else {
                continue;
            };
            let Some(known) = What::parse(what) else {
                if what.first() == Some(&"months") {
                    shelf.unknown.push(what.join("/"));
                }
                continue;
            };
            let copies = shelf.copies.entry(known).or_default();
            let copy = copies.entry(at).or_insert(Copy::Cut);
            match (*file, *copy) {
                (DAMAGED, _) => *copy = Copy::Damaged,
                (LIST, Copy::Cut) => *copy = Copy::Whole,
                _ => {}
            }
        }
        shelf.unknown.sort_unstable();
        shelf.unknown.dedup();
        shelf
    }

    /// The same copies for who saves at the time `now`. A restore takes them as they are: its own clock can be the wrong one.
    pub(super) fn seen_at(mut self, now: Stamp) -> Shelf {
        for copies in self.copies.values_mut() {
            for (at, copy) in copies {
                if *at > now {
                    *copy = Copy::Ahead;
                }
            }
        }
        self
    }

    /// The newest whole copy of `what`.
    pub(super) fn whole(&self, what: What) -> Option<Stamp> {
        self.newest(what, |_, copy| copy == Copy::Whole)
    }

    /// What a restore takes of `what`: its newest whole copy, or else what is good of a damaged one.
    pub(super) fn best(&self, what: What) -> Option<Stamp> {
        let damaged = || self.newest(what, |_, copy| copy == Copy::Damaged);
        self.whole(what).or_else(damaged)
    }

    pub(super) fn is_damaged(&self, what: What, at: Stamp) -> bool {
        self.newest(what, |a, copy| a == at && copy == Copy::Damaged)
            .is_some()
    }

    /// A read found the copy damaged: from here on it is so, and another one can be the best.
    pub(super) fn found_damaged(&mut self, what: What, at: Stamp) {
        self.copies
            .entry(what)
            .or_default()
            .insert(at, Copy::Damaged);
    }

    /// The newest copy of `what` that `fits`.
    pub(super) fn newest(&self, what: What, fits: impl Fn(Stamp, Copy) -> bool) -> Option<Stamp> {
        let mut copies = self.copies.get(&what)?.iter().rev();
        copies
            .find(|(at, copy)| fits(**at, **copy))
            .map(|(at, _)| *at)
    }

    /// Every copy, in the order of `What` and then of time.
    pub(super) fn copies(&self) -> impl Iterator<Item = (What, Stamp, Copy)> + '_ {
        let of = |(what, copies): (&What, &'_ BTreeMap<Stamp, Copy>)| {
            let what = *what;
            let copies: Vec<_> = copies.iter().map(|(at, c)| (what, *at, *c)).collect();
            copies
        };
        self.copies.iter().flat_map(of)
    }

    /// What has a copy, whole or not.
    pub(super) fn all(&self) -> impl Iterator<Item = What> + '_ {
        self.copies.keys().copied()
    }
}

/// The copies of `installation`, or with `what` those of one thing.
pub(super) async fn shelf(
    target: &Target,
    installation: &str,
    what: Option<What>,
) -> Result<Shelf, Error> {
    let below = match what {
        Some(what) => format!("{installation}/{what}"),
        None => installation.to_owned(),
    };
    let files = target.files(&below).await?;
    Ok(Shelf::of(installation, files.keys().map(String::as_str)))
}

/// `list.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct List {
    /// The form of the target: 1. A program refuses one that it does not know.
    pub form: u32,
    /// Of a day: the rows of every epoch up to this number are in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// Of a state: the first day that a restore of it needs (`plan::needed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Date>,
    /// Of a state: the months that had a whole copy then, by their names. One that has none at all now is lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub months: Vec<String>,
    /// What the tables of the installation took on its disk; of a state only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_bytes: Option<u64>,
    /// Of a state: how many events the record had of each partition and each day on which they came (`told::by_day`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<(u32, Date, u64)>>,
    /// Of a state: how many events of its own day the copy of that day has (`told::open`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<u64>,
    /// Of a state: the last number that each sequence of PostgreSQL gave. None is given twice, also after a night before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub numbers: BTreeMap<String, i64>,
    /// In the order in which they were read.
    pub clickhouse: Vec<Rows>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub postgres: Vec<Rows>,
    /// `bigbrotr.toml` and what else a person wrote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<File>,
}

pub(super) const FORM: u32 = 1;

/// The rows of one table, in files that are read in this order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Rows {
    pub table: String,
    /// Of every file, in its order.
    pub columns: Vec<String>,
    pub rows: u64,
    pub files: Vec<File>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct File {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

impl File {
    /// The name and the sum of `bytes`.
    pub(super) fn of(name: String, bytes: &[u8]) -> File {
        File {
            name,
            bytes: count(bytes.len()),
            sha256: hex::encode(Sha256::digest(bytes)),
        }
    }
}

impl List {
    pub(super) fn files(&self) -> impl Iterator<Item = &File> {
        let tables = self.clickhouse.iter().chain(&self.postgres);
        tables.flat_map(|t| &t.files).chain(&self.settings)
    }
}

/// A copy that is being made: its files go out one after the other, and `end` makes it count.
pub(super) struct Draft<'a> {
    target: &'a Target,
    folder: String,
}

impl<'a> Draft<'a> {
    /// Nothing of a copy of the same second stays: its files would stand under this list.
    pub(super) async fn begin(target: &'a Target, folder: String) -> Result<Draft<'a>, Error> {
        forget(target, &folder).await?;
        Ok(Draft { target, folder })
    }

    /// Writes a file and reads it back.
    pub(super) async fn put(&self, name: String, bytes: Bytes) -> Result<File, Error> {
        let (path, file) = (format!("{}/{name}", self.folder), File::of(name, &bytes));
        // `bytes` goes with it: this process has no room for two files.
        self.target.put(&path, bytes).await?;
        match good(self.target, &self.folder, &file).await? {
            Some(_) => Ok(file),
            None => Err(Error::BackupFailed {
                detail: format!(
                    "{}: {path} does not read back as it was written",
                    self.target.shown()
                ),
                fix: "when it says so again, name another target: this one loses data".to_owned(),
            }),
        }
    }

    pub(super) async fn end(self, list: &List) -> Result<(), Error> {
        let text = serde_json::to_vec_pretty(list).map_err(|e| Error::BackupFailed {
            detail: format!("write {LIST}: {e}"),
            fix: "report it as a fault of BigBrotr".to_owned(),
        })?;
        self.put(LIST.to_owned(), text.into()).await.map(drop)
    }
}

/// The list of the copy in `folder`; `None` when it has none that can be read.
pub(super) async fn read(target: &Target, folder: &str) -> Result<Option<List>, Error> {
    #[derive(Deserialize)]
    struct Form {
        form: u32,
    }
    let Some(text) = get(target, &format!("{folder}/{LIST}")).await? else {
        return Ok(None);
    };
    match serde_json::from_slice::<Form>(&text) {
        Ok(Form { form }) if form != FORM => Err(Error::RestoreRefused {
            reason: format!(
                "{folder} at {} was made by another version of BigBrotr (form {form})",
                target.shown()
            ),
            fix: "use the newest version of BigBrotr".to_owned(),
        }),
        _ => {
            let list = serde_json::from_slice::<List>(&text).ok();
            // A name goes into a path.
            Ok(list.filter(|list| list.files().all(|f| is_name(&f.name))))
        }
    }
}

/// The file at `path`; `None` when the target does not give it. That the whole target is gone is an error: a disk that went
/// away gives each file as one that is not there.
async fn get(target: &Target, path: &str) -> Result<Option<Bytes>, Error> {
    let bytes = target.get(path).await?;
    if bytes.is_none() && target.names("").await?.is_empty() {
        return Err(Error::BackupFailed {
            detail: format!("{} gives nothing any more", target.shown()),
            fix: "mount the disk of the backups again".to_owned(),
        });
    }
    Ok(bytes)
}

/// The bytes of `file`, when they are those that were written. `None`: they are damaged.
pub(super) async fn good(
    target: &Target,
    folder: &str,
    file: &File,
) -> Result<Option<Bytes>, Error> {
    let bytes = get(target, &format!("{folder}/{}", file.name)).await?;
    Ok(bytes.filter(|b| File::of(file.name.clone(), b) == *file))
}

/// Marks the copy in `folder` as one that has a damaged file.
pub(super) async fn mark_damaged(target: &Target, folder: &str) -> Result<(), Error> {
    target
        .put(&format!("{folder}/{DAMAGED}"), Bytes::new())
        .await
}

/// Deletes the copy in `folder`; from the first file on it does not count.
pub(super) async fn forget(target: &Target, folder: &str) -> Result<(), Error> {
    target.delete(&format!("{folder}/{LIST}")).await?;
    target.remove(folder).await
}

#[cfg(test)]
mod tests;
