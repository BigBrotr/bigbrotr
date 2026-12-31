//! `BACKUP.json` (`bigbrotr.backup/1`) and the three choices made from manifests alone: the piece of each partition
//! (docs/spec/deploy.md#backup, "Which piece is the base"), the kept set and the needed pieces of expiry
//! ("Retention that never deletes a base in use").

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::COPIED;
use super::piece::PieceWritten;
use super::target::safe_segment;
use crate::ops::thousands;
use crate::{Engine, Error, calendar, migrations};

/// A partition gets a new base piece when its chain reaches this many pieces, so a restore reads a bounded chain
/// (start value, docs/spec/deploy.md#backup).
pub const MAX_CHAIN: usize = 30;

/// The default of `[resources] backups` in days (start value, docs/spec/config.md#backups): each backup since then is kept.
pub const KEEP_DAYS: u32 = 35;

/// `bigbrotr.backup/1`, `BACKUP.json`: the manifest of one backup. Written last: a backup with it is complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Manifest {
    pub format: ManifestFormat,
    /// The UTC start time to the minute, `2027-05-16T0911Z`.
    pub id: String,
    // docs/spec/deploy.md#backup-order.
    /// One more than the highest number at the target when the backup was made: of two backups the newer one has the higher
    /// number, also when a clock was wrong and their ids say otherwise.
    pub number: u64,
    /// The tag of the backup; null with none.
    pub tag: Option<String>,
    // docs/spec/deploy.md#target-owner.
    /// The random id of the installation that wrote it.
    pub installation: String,
    /// The version of the binary that wrote it.
    pub bigbrotr: String,
    /// The ClickHouse database that the pieces were taken from: a `RESTORE` names the tables as the piece holds them.
    pub database: String,
    /// The bytes that this backup wrote at the target before its manifest: its own pieces as ClickHouse wrote them
    /// (`system.backups.compressed_size`, without the files of a base), the PostgreSQL files and the config files.
    pub bytes_written: u64,
    /// What the tables that no backup has took on the disk then: a restore builds them again.
    pub rebuilt_bytes: u64,
    pub schema: SchemaVersions,
    /// The schema files that made the database: `restore` and `backup verify` take the backup only when they are the
    /// files of their own binary. Empty in a manifest of a build before this key, which no build restores.
    // `default`: a manifest with no such key, of a build before it, still reads, so `same_schema_files` refuses it
    // with a message that names its build, and no command takes it for a file that is no manifest.
    #[serde(default)]
    pub schema_files: SchemaFiles,
    pub epoch: Cut,
    /// The partitions of the tables of the record.
    pub tables: Vec<TableEntry>,
    /// The files of each piece that `tables` names, those of the chains included, by the path of the piece.
    pub files: BTreeMap<String, PieceWritten>,
    /// The files of the PostgreSQL tables.
    pub postgres: Vec<PostgresFile>,
    /// The config files, paths under the backup's folder.
    pub config: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ManifestFormat {
    #[serde(rename = "bigbrotr.backup/1")]
    V1,
}

/// The highest `version` of each engine's ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaVersions {
    /// The number of the last migration of ClickHouse.
    pub clickhouse: u32,
    /// The number of the last migration of PostgreSQL.
    pub postgres: u32,
}

// docs/spec/data.md#migrations.
/// The fingerprint of each applied migration file of an engine, in the order of the versions: the `sha256` column of
/// its ledger.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaFiles {
    /// The hash of each migration file of ClickHouse, in their order.
    pub clickhouse: Vec<String>,
    /// The hash of each migration file of PostgreSQL, in their order.
    pub postgres: Vec<String>,
    // docs/spec/data.md#statistics-file.
    /// The columns of each statistics table of which the backup holds the numbers of a removed month: the name and the
    /// type of each one, in their order.
    #[serde(default)]
    pub statistics: BTreeMap<String, String>,
}

/// The start of the backup `id`, the minute that the id names; `None` for an id of another form.
pub fn started_ms(id: &str) -> Option<i64> {
    let (day, minute) = id.strip_suffix('Z')?.split_once('T')?;
    let (h, m) = (minute.get(..2)?, minute.get(2..4)?);
    let number = |text: &str| -> Option<u64> {
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
    };
    let (h, m) = (number(h)?, number(m)?);
    if minute.len() != 4 || h > 23 || m > 59 {
        return None;
    }
    i64::try_from((calendar::days(day)? * 1_440 + h * 60 + m) * 60_000).ok()
}

/// A table and a partition of `backup_proof`; a PostgreSQL file is `pg:<table>` with an empty partition.
pub type Name = (String, String);

impl Manifest {
    /// What sorts the backups of a target, the newest last: the number, and the id for two with the same one, which only a
    /// hand can make.
    pub(crate) fn order(&self) -> (u64, &str) {
        (self.number, &self.id)
    }

    /// The path of the PostgreSQL file `f` under the target, which is its piece in `backup_proof`.
    pub fn path_of(&self, f: &PostgresFile) -> String {
        format!("backups/{}/{}", self.id, f.file)
    }

    /// Each partition of a record table and each PostgreSQL file, under its names in `backup_proof`, with its piece.
    pub fn pieces(&self) -> impl Iterator<Item = (Name, String)> {
        let tables = self
            .tables
            .iter()
            .map(|e| ((e.table.clone(), e.partition.clone()), e.piece.clone()));
        let files = self
            .postgres
            .iter()
            .map(|f| ((format!("pg:{}", f.table), String::new()), self.path_of(f)));
        tables.chain(files)
    }

    /// The manifest is one that `backup run` can have written, whoever changed the file since: each name is one that a
    /// path and a statement take unquoted, and each path is the one of its table, partition and backup, so none leads
    /// out of the target or into a statement. No partition is there twice, and each piece has its files.
    pub(super) fn checked(&self) -> bool {
        let mut once = BTreeSet::new();
        let tables = self.tables.iter().all(|e| {
            let of = |piece: &String| {
                piece.rsplit('/').next().is_some_and(|id| {
                    safe_segment(id) && *piece == piece_path(&e.table, &e.partition, id)
                }) && self.files.contains_key(piece)
            };
            safe_segment(&e.table)
                && safe_segment(&e.partition)
                && once.insert((&e.table, &e.partition))
                && of(&e.piece)
                && e.chain.iter().all(of)
        });
        tables
            && safe_segment(&self.id)
            && safe_segment(&self.installation)
            && safe_segment(&self.database)
            && self.schema_files.statistics.keys().all(|t| safe_segment(t))
            && self.postgres.iter().all(|f| {
                safe_segment(&f.table)
                    && f.file == format!("postgres/{}.copy.zst", f.table)
                    && f.parts > 0
            })
            && self.config.iter().all(|file| {
                file.strip_prefix("config/")
                    .is_some_and(|name| COPIED.contains(&name))
            })
    }

    /// `started_ms` of its id.
    pub fn started_ms(&self) -> Option<i64> {
        started_ms(&self.id)
    }

    /// Refuses a backup that other schema files made. `restore` and `backup verify` build the tables from the files of
    /// this binary, and a load into other tables stops half way or fills the wrong columns: the PostgreSQL `COPY`
    /// names no column. So the fingerprint of each file of the backup must be the one of this binary's file of that
    /// number, before anything is written (docs/spec/data.md#earlier-database). A backup of a newer build of the same
    /// files passes here: `restore` then refuses it by its schema number, and `backup verify` builds its scratch schema
    /// from the files that it has.
    pub fn same_schema_files(&self) -> Result<(), Error> {
        let of = |engine, last, files: &[String]| {
            let is_same = u32::try_from(files.len()) == Ok(last)
                && (files.iter().zip(migrations::list(engine)))
                    .all(|(sha256, m)| *sha256 == m.sha256());
            let others = format!(
                "the fingerprints of migrations/{engine}/ in its manifest are not those of this binary"
            );
            (!is_same).then_some(others)
        };
        let (schema, files) = (self.schema, &self.schema_files);
        // The numbers of a removed month are rows of their table, and fit no other columns.
        let columns = migrations::statistics_columns();
        let others: Vec<&str> = (files.statistics.iter())
            .filter(|(table, has)| columns.get(table.as_str()) != Some(has))
            .map(|(table, _)| table.as_str())
            .collect();
        let others = (!others.is_empty()).then(|| {
            let others = others.join(", ");
            format!("it holds numbers of removed months for other columns of {others}")
        });
        let why = of(Engine::ClickHouse, schema.clickhouse, &files.clickhouse)
            .or_else(|| of(Engine::Postgres, schema.postgres, &files.postgres))
            .or(others);
        why.map_or(Ok(()), |why| {
            Err(Error::BackupRefused {
                reason: format!(
                    "backup {} was made by bigbrotr {} with other schema files: {why}",
                    self.id, self.bigbrotr
                ),
                fix: "no other build can restore it: put back the compose.yaml of that build, which upgrade keeps \
                      as compose.yaml.<version>, then: bigbrotr config env, and this command again\n\
                      a backup that this release can restore: bigbrotr backup run"
                    .to_owned(),
            })
        })
    }
}

/// The last acknowledged epoch, and the insert day from which on a restore looks for the bodies with no sighting;
/// `null` before the first epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cut {
    /// The last acknowledged epoch, in Unix milliseconds; null before the first.
    pub last_acked: Option<i64>,
    /// `YYYY-MM-DD`: the day of that epoch, or that of the lane of collect that is behind while collect runs. A
    /// manifest without this key does not read: a restore that did not know the cut would leave the events without a
    /// sighting of that day unrepaired.
    #[serde(with = "calendar::insert_day")]
    #[schemars(with = "Option<String>")]
    pub insert_day: Option<i32>,
}

/// One partition of a record table: the piece that holds its data and the pieces under it, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableEntry {
    pub table: String,
    /// The `partition_id` of `system.parts`; `all` for a table with no `PARTITION BY`.
    pub partition: String,
    /// The rows that a restore of the piece with its chain gives, without those that a lightweight `DELETE` hid.
    pub rows: u64,
    /// The bytes of the partition that a restore of the piece with its chain writes (`system.backups.total_size` of
    /// its `BACKUP`, base files included): the room that `backup verify` needs for it.
    pub bytes: u64,
    // docs/spec/deploy.md#backup-changed.
    /// What the parts of the piece hold: BLAKE3, hex, of the hash that ClickHouse gives for the files of each part, in
    /// their order. A partition with the same is not copied again.
    pub content: String,
    /// When maintain compacted the partition last, as known before the copy, in Unix milliseconds; null when it never did.
    pub compacted_ms: Option<i64>,
    /// The piece that holds the partition.
    pub piece: String,
    /// The pieces that the piece stands on, the oldest first.
    pub chain: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostgresFile {
    pub table: String,
    pub rows: u64,
    /// The path under the backup's folder.
    pub file: String,
    /// The parts that the file is written in: the first at `file`, the others at `<file>.2`, `<file>.3` and on.
    pub parts: u32,
    /// The bytes of the file as written, all parts.
    pub bytes: u64,
    /// BLAKE3 of the file as written, one part after the other, hex.
    pub blake3: String,
}

/// The path of the part `n` of the PostgreSQL file at `path`, from 1.
pub(super) fn part_path(path: &str, n: u32) -> String {
    match n {
        1 => path.to_owned(),
        n => format!("{path}.{n}"),
    }
}

impl PostgresFile {
    /// What the target lacks of this file, whose path from the target is `path`; `files`: the paths and sizes there.
    pub(crate) fn missing(&self, path: &str, files: &BTreeMap<String, u64>) -> Option<String> {
        let mut there = 0;
        for part in self.parts_at(path) {
            match files.get(&part) {
                None => return Some(format!("{part} is not at the target")),
                Some(bytes) => there += bytes,
            }
        }
        let short = self.bytes.saturating_sub(there);
        (short > 0).then(|| format!("{path} is {} bytes short", thousands(short)))
    }

    /// The path of each part, in order; `path`: that of the file from the target.
    pub fn parts_at(&self, path: &str) -> impl Iterator<Item = String> {
        (1..=self.parts).map(move |n| part_path(path, n))
    }
}

/// `pieces/<table>/<partition>/<backup id>`: the folder of one ClickHouse `BACKUP`.
pub fn piece_path(table: &str, partition: &str, id: &str) -> String {
    format!("pieces/{table}/{partition}/{id}")
}

/// What the new backup does with one partition that exists now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Not copied: the manifest names the entry of the newest complete manifest again.
    Same,
    /// Copied whole, with no base.
    Base,
    /// Copied as an increment on `base`; `chain` is the chain of the new piece.
    Increment { base: String, chain: Vec<String> },
}

/// The piece of one partition. `last`: its entry in the newest complete manifest, never a folder at the target, because
/// an interrupted backup leaves a piece that ClickHouse refuses as a base. `same`: the partition holds what that piece
/// holds (`TableEntry::content`). `leaves_chain`: a proof of its chain failed, a file of the chain is not at the target
/// (`Pieces::missing`), or maintain compacted it after that copy (`TableEntry::compacted_ms`), which takes pruned and
/// lowered rows off the disk: an increment would keep them at the target with the old pieces.
pub fn choose(last: Option<&TableEntry>, same: bool, leaves_chain: bool) -> Choice {
    let Some(last) = last else {
        return Choice::Base;
    };
    if leaves_chain {
        return Choice::Base;
    }
    if same {
        return Choice::Same;
    }
    // The pieces a restore reads now: the chain and the piece. At MAX_CHAIN the next copy is a base.
    if last.chain.len() + 1 >= MAX_CHAIN {
        return Choice::Base;
    }
    let mut chain = last.chain.clone();
    chain.push(last.piece.clone());
    Choice::Increment {
        base: last.piece.clone(),
        chain,
    }
}

/// The backups of `newest_first` that stay for their age: those after which backups of at most `days` other days came;
/// with no `days` all of them. No clock says how old a backup is (docs/spec/deploy.md#backup-days): one that is ahead would
/// call every backup old, and the next run would find a backup of its own date at the target.
pub fn recent<'a>(
    newest_first: impl IntoIterator<Item = &'a str>,
    days: Option<u32>,
) -> BTreeSet<&'a str> {
    let days = days.and_then(|days| usize::try_from(days).ok());
    let mut seen = BTreeSet::new();
    (newest_first.into_iter())
        .take_while(|id| {
            seen.insert(id.get(..10).unwrap_or(id));
            days.is_none_or(|days| seen.len() - 1 <= days)
        })
        .collect()
}

/// The ids that expiry keeps of the complete backups `manifests`: the `recent` ones, the newest whose tag starts with
/// `pre-` (the rollback point of `upgrade`), the newest with any other tag, and of `proven`, the last proven backup of each
/// partition and file, those that hold another piece than the newest one: until a newer piece is proven, theirs is the last
/// copy that is known to restore. `days` as in `recent`.
pub fn kept(
    manifests: &[Manifest],
    days: Option<u32>,
    proven: &BTreeMap<Name, String>,
) -> BTreeSet<String> {
    let mut newest_first: Vec<&Manifest> = manifests.iter().collect();
    newest_first.sort_unstable_by_key(|m| std::cmp::Reverse(m.order()));
    let ids = newest_first.iter().map(|m| m.id.as_str());
    let mut keep: BTreeSet<String> = recent(ids, days).into_iter().map(str::to_owned).collect();
    if let Some(newest) = newest_first.first() {
        let older: BTreeMap<&str, BTreeMap<Name, String>> = manifests
            .iter()
            .filter(|m| proven.values().any(|id| *id == m.id))
            .map(|m| (m.id.as_str(), m.pieces().collect()))
            .collect();
        for (name, piece) in newest.pieces() {
            let copy = proven
                .get(&name)
                .and_then(|id| Some((id, older.get(id.as_str())?.get(&name)?)));
            if let Some((id, _)) = copy.filter(|(_, proven)| **proven != piece) {
                keep.insert(id.clone());
            }
        }
    }
    let newest = |pre: bool| {
        let mut newest_first = newest_first.iter();
        let is_of = |tag: &str| tag.starts_with("pre-") == pre;
        let found = newest_first.find(|m| m.tag.as_deref().is_some_and(is_of));
        found.map(|m| m.id.clone())
    };
    keep.extend(newest(true));
    keep.extend(newest(false));
    keep
}

/// Every piece and chain member that a kept manifest names.
pub fn needed<'a>(manifests: impl IntoIterator<Item = &'a Manifest>) -> BTreeSet<String> {
    manifests
        .into_iter()
        .flat_map(|m| pieces_of(&m.tables))
        .cloned()
        .collect()
}

/// The path of the piece and of each chain member of `entries`.
pub(super) fn pieces_of(entries: &[TableEntry]) -> impl Iterator<Item = &String> {
    entries
        .iter()
        .flat_map(|t| std::iter::once(&t.piece).chain(t.chain.iter()))
}

/// The newest manifest's entry of each `(table, partition)`.
pub fn entries(manifest: Option<&Manifest>) -> BTreeMap<(String, String), TableEntry> {
    manifest
        .into_iter()
        .flat_map(|m| m.tables.iter())
        .map(|t| ((t.table.clone(), t.partition.clone()), t.clone()))
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    /// The installation of the manifests of the tests.
    pub(in crate::ops::backup) const INSTALLATION: &str = "5e4fb6bc-0b2f-4f0e-a8b9-3c0f4f0f9a11";

    use super::super::piece::PieceFiles;
    use super::*;

    fn entry(piece: &str, chain: &[&str], rows: u64) -> TableEntry {
        TableEntry {
            table: "events".into(),
            partition: "202705".into(),
            rows,
            bytes: 0,
            content: String::new(),
            compacted_ms: None,
            piece: piece.into(),
            chain: chain.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    pub(in crate::ops::backup) fn manifest(
        id: &str,
        tag: Option<&str>,
        tables: Vec<TableEntry>,
    ) -> Manifest {
        Manifest {
            format: ManifestFormat::V1,
            id: id.into(),
            number: 0,
            tag: tag.map(str::to_owned),
            installation: INSTALLATION.to_owned(),
            bigbrotr: "0.3.0".into(),
            database: "bigbrotr".into(),
            bytes_written: 0,
            rebuilt_bytes: 0,
            schema: SchemaVersions {
                clickhouse: 1,
                postgres: 1,
            },
            schema_files: SchemaFiles::default(),
            epoch: Cut {
                last_acked: None,
                insert_day: None,
            },
            tables,
            files: BTreeMap::new(),
            postgres: Vec::new(),
            config: Vec::new(),
        }
    }

    // Property (hostile; docs/spec/deploy.md#backup): a manifest that a hand changed reads only while every name of it is
    // one that a path and a statement take unquoted, and every path the one of its table, partition and backup: no path
    // leads out of the target, and no text of it into a statement. Source of truth: the manifest of a run, written here,
    // and the changes made to it, each one alone.
    #[test]
    fn a_changed_manifest_names_no_other_path() {
        let id = "2027-05-16T0911Z";
        let at = piece_path("events", "202705", id);
        let base = piece_path("events", "202705", "2027-05-15T0911Z");
        let mut good = manifest(id, None, vec![entry(&at, &[&base], 1)]);
        for piece in [&at, &base] {
            let files = PieceWritten {
                files: PieceFiles {
                    files: 1,
                    bytes: 1,
                    names: String::new(),
                },
                list: String::new(),
            };
            good.files.insert(piece.clone(), files);
        }
        good.postgres.push(PostgresFile {
            table: "relay".into(),
            rows: 1,
            file: "postgres/relay.copy.zst".into(),
            parts: 1,
            bytes: 1,
            blake3: String::new(),
        });
        good.config.push("config/env".into());
        assert!(good.checked());
        type Change = (&'static str, fn(&mut Manifest));
        let changes: [Change; 13] = [
            ("piece out", |m| {
                m.tables[0].piece = "pieces/events/202705/../../x".into()
            }),
            ("piece quote", |m| {
                m.tables[0].piece = "pieces/events/202705/a', 'b".into()
            }),
            ("piece of another month", |m| {
                m.tables[0].partition = "202706".into()
            }),
            ("chain out", |m| {
                m.tables[0].chain = vec!["/etc/passwd".into()]
            }),
            ("piece with no files", |m| m.files.clear()),
            ("table quote", |m| m.tables[0].table = "events` SYNC".into()),
            ("partition twice", |m| m.tables.push(m.tables[0].clone())),
            ("database", |m| m.database = "a`; DROP".into()),
            ("id", |m| m.id = "..".into()),
            ("postgres out", |m| {
                m.postgres[0].file = "../../../etc/passwd".into()
            }),
            ("postgres table", |m| {
                m.postgres[0].table = "relay\"; DROP".into()
            }),
            ("config out", |m| m.config[0] = "config/../../x".into()),
            ("config of none", |m| m.config[0] = "env".into()),
        ];
        for (what, change) in changes {
            let mut m = good.clone();
            change(&mut m);
            assert!(!m.checked(), "{what}");
        }
    }

    // Property: the start of a backup is the minute that its id names, and an id of another form names none. Source of
    // truth: `date -u -d 2027-05-16T09:11Z +%s`.
    #[test]
    fn started_at_the_minute_of_the_id() {
        let started = |id: &str| manifest(id, None, Vec::new()).started_ms();
        assert_eq!(started("2027-05-16T0911Z"), Some(1_810_458_660_000));
        assert_eq!(started("1970-01-01T0000Z"), Some(0));
        for bad in [
            "",
            "2027-05-16",
            "2027-05-16T0911",
            "2027-05-16T2411Z",
            "2027-05-16T0960Z",
            "2027-02-29T0911Z",
            "2027-05-16T091Z",
            "2027-05-16T09111Z",
        ] {
            assert_eq!(started(bad), None, "{bad}");
        }
    }

    // Property: the base rules of docs/spec/deploy.md#backup: no entry, a bad chain or a compaction gives a base; an
    // unchanged partition names the same piece; a change gives an increment on the named piece, and a base once the
    // chain holds 30 pieces. Source of truth: the rules as the spec writes them, with the chain lengths counted by
    // hand.
    #[test]
    fn choose_follows_the_base_rules() {
        let last = entry("p/b", &["p/a"], 10);
        assert_eq!(choose(None, false, false), Choice::Base);
        assert_eq!(choose(Some(&last), true, true), Choice::Base);
        assert_eq!(choose(Some(&last), true, false), Choice::Same);
        let inc = Choice::Increment {
            base: "p/b".into(),
            chain: vec!["p/a".into(), "p/b".into()],
        };
        assert_eq!(choose(Some(&last), false, false), inc);
        let names: Vec<String> = (0..28).map(|i| format!("p/{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        // 28 under the piece: 29 pieces, the increment makes 30.
        assert!(matches!(
            choose(Some(&entry("p/x", &refs, 1)), false, false),
            Choice::Increment { chain, .. } if chain.len() == 29
        ));
        let names: Vec<String> = (0..29).map(|i| format!("p/{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        assert_eq!(
            choose(Some(&entry("p/x", &refs, 1)), false, false),
            Choice::Base
        );
    }

    // Property: the kept set of docs/spec/deploy.md#backup, step 1: the days of the key, the newest `pre-` tag and
    // the newest other tag, each kept apart. Source of truth: the example ids, sorted by hand.
    #[test]
    fn kept_holds_window_and_two_tags() {
        let ms = vec![
            manifest("2027-01-01T0300Z", Some("pre-0.4.0"), vec![]),
            manifest("2027-01-02T0300Z", Some("pre-0.5.0"), vec![]),
            manifest("2027-01-03T0300Z", Some("mine"), vec![]),
            manifest("2027-01-04T0300Z", Some("later"), vec![]),
            manifest("2027-01-05T0300Z", None, vec![]),
            manifest("2027-03-01T0300Z", None, vec![]),
        ];
        let keep = kept(&ms, Some(0), &BTreeMap::new());
        let want: BTreeSet<String> = ["2027-01-02T0300Z", "2027-01-04T0300Z", "2027-03-01T0300Z"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(keep, want);
    }

    // Property: a backup stays while those after it are of at most the days of the key, whatever the clocks said. One that
    // is years ahead of its time is one day, and so is the next with the right time; several backups of a day are one day;
    // with no key nothing goes. The newest stays with no day left, and no backup gives an empty set. Source of truth: the
    // days counted by hand in the ids written here.
    #[test]
    fn a_clock_ahead_is_one_day() {
        let (a, b, late, c) = (
            "2027-01-01T0300Z",
            "2027-01-02T0300Z",
            "2027-01-02T2200Z",
            "2027-01-04T0300Z",
        );
        let (ahead, right) = ("2036-01-05T0300Z", "2027-01-06T0300Z");
        let ms: Vec<Manifest> = (1..)
            .zip([a, b, late, c, ahead, right])
            .map(|(number, id)| Manifest {
                number,
                ..manifest(id, None, vec![])
            })
            .collect();
        let keep = |n: usize, days: Option<u32>| -> Vec<String> {
            kept(&ms[..n], days, &BTreeMap::new()).into_iter().collect()
        };
        assert_eq!(keep(4, Some(2)), [a, b, late, c]);
        assert_eq!(keep(5, Some(2)), [b, late, c, ahead]);
        assert_eq!(keep(6, Some(2)), [c, right, ahead]);
        assert_eq!(keep(6, None), [a, b, late, c, right, ahead]);
        assert_eq!(keep(4, Some(0)), [c]);
        assert!(keep(0, Some(2)).is_empty());
    }

    // Property (docs/spec/deploy.md#backup-order): the newest backup is the one made last, whatever the clocks said. One of a
    // clock that was 400 days ahead goes once enough days came after it, and is not the newest: the last one stays, and so
    // does the newest of each sort of tag. Source of truth: the order of the numbers written here.
    #[test]
    fn the_newest_is_the_last_one_made() {
        let of = |number: u64, id: &str, tag: Option<&str>| Manifest {
            number,
            ..manifest(id, tag, vec![])
        };
        let ahead = "2028-02-05T0300Z";
        let ms = [
            of(1, "2027-01-01T0300Z", Some("pre-0.4.0")),
            of(2, ahead, Some("pre-0.5.0")),
            of(3, "2027-01-02T0300Z", Some("pre-0.6.0")),
            of(4, "2027-01-03T0300Z", None),
        ];
        let keep = |days: u32| -> Vec<String> {
            (kept(&ms, Some(days), &BTreeMap::new()).into_iter()).collect()
        };
        let (tagged, last) = ("2027-01-02T0300Z", "2027-01-03T0300Z");
        assert_eq!(keep(2), [tagged, last, ahead]);
        assert_eq!(keep(1), [tagged, last]);
    }

    // Property: past its days, the last proven backup of a partition stays while the newest one names another piece of
    // it, and goes once the proof is of the newest piece. Nothing stays for a partition that left the record, for a
    // piece that the newest backup still names, and for a proven backup that is not at the target. Source of truth:
    // docs/spec/deploy.md#backup, step 1, and the example manifests, by hand.
    #[test]
    fn kept_holds_the_last_proven() {
        let at = |partition: &str, piece: &str| TableEntry {
            partition: partition.into(),
            ..entry(piece, &[], 1)
        };
        let ids = ["2027-01-01T0300Z", "2027-01-02T0300Z", "2027-02-20T0300Z"];
        let ms = [
            manifest(ids[0], None, vec![at("202701", "p/1"), at("202612", "q/1")]),
            manifest(ids[1], None, vec![at("202701", "p/2"), at("202611", "r/1")]),
            manifest(ids[2], None, vec![at("202701", "p/3"), at("202612", "q/1")]),
        ];
        let keep = |proven: &[(&str, &str)]| -> Vec<String> {
            let proven = proven
                .iter()
                .map(|(p, id)| (("events".to_owned(), (*p).to_owned()), (*id).to_owned()))
                .collect();
            kept(&ms, Some(0), &proven).into_iter().collect()
        };
        assert_eq!(keep(&[("202701", ids[1])]), [ids[1], ids[2]]);
        assert_eq!(keep(&[("202701", ids[0])]), [ids[0], ids[2]]);
        assert_eq!(keep(&[("202701", ids[2])]), [ids[2]]);
        assert_eq!(keep(&[("202611", ids[1]), ("202612", ids[0])]), [ids[2]]);
        assert_eq!(keep(&[("202701", "2026-12-01T0300Z")]), [ids[2]]);
    }

    // Property: a piece is needed while a kept manifest names it, as its piece or in a chain. Source of truth: two
    // manifests written by hand.
    #[test]
    fn needed_is_pieces_and_chains() {
        let a = manifest("a", None, vec![entry("p/2", &["p/1"], 1)]);
        let b = manifest("b", None, vec![entry("q/1", &[], 1)]);
        let got = needed([&a, &b]);
        let want: BTreeSet<String> = ["p/1", "p/2", "q/1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(got, want);
    }
}
