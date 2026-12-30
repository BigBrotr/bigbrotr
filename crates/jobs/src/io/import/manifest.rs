//! The `MANIFEST.json` of a folder to import, and its signature (docs/spec/data.md#import): the text of another party, so
//! nothing of it is printed but what a rule here took.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

use bigbrotr_core::PubKey;
use bigbrotr_core::doc;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::verify;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::registry::{is_name, placeholder_of};
use crate::io::folder::{FORMAT, FileEntry, MANIFEST, SIGNATURE, Source};
use crate::io::{Error, time};

/// The most bytes of a manifest: 150 bytes a file, so more files than a record of any size gives.
const MANIFEST_MAX: u64 = 64 << 20;
/// The word for an installation that states neither its name nor its key.
const UNNAMED: &str = "unnamed";

/// What an import reads of a manifest. A person who writes one by hand gives `format` and `files`: each other key can be
/// absent (docs/spec/data.md#own-folder).
#[derive(Deserialize)]
struct Stated {
    format: String,
    files: Vec<FileEntry>,
    #[serde(default)]
    tables: BTreeMap<String, Table>,
    software: Option<Software>,
    source: Option<Maker>,
    cut: Option<Cut>,
    access_mode: Option<String>,
}

#[derive(Deserialize)]
struct Table {
    rows: u64,
    #[serde(default)]
    columns: Option<Vec<Column>>,
}

#[derive(Deserialize)]
struct Column {
    name: String,
}

impl Table {
    /// It states its columns, and `name` is none of them.
    fn lacks(&self, name: &str) -> bool {
        let columns = self.columns.as_ref();
        columns.is_some_and(|columns| columns.iter().all(|column| column.name != name))
    }
}

#[derive(Deserialize)]
struct Software {
    version: String,
    #[serde(default)]
    commit: String,
}

#[derive(Deserialize)]
struct Maker {
    name: Option<String>,
    npub: Option<String>,
    vantage: Option<String>,
    #[serde(default)]
    networks: Vec<String>,
}

#[derive(Deserialize)]
struct Cut {
    as_of: String,
    #[serde(default)]
    canon: u32,
}

/// A manifest whose every value has a form that this module knows.
#[derive(Debug)]
pub(super) struct Manifest {
    pub(super) files: Vec<FileEntry>,
    /// The rows that it states for a table.
    pub(super) tables: BTreeMap<String, u64>,
    /// An older version wrote the sightings, with no `created_at` of their events: no import takes them.
    pub(super) undated: bool,
    /// The installation, or the person, that made the folder.
    pub(super) source: Option<Source>,
    /// The version and the commit that wrote the folder: `0.4.0 (3f9c2ab)`.
    pub(super) written_by: Option<String>,
    /// The last insert day of the folder, since 1970-01-01.
    pub(super) as_of: Option<u64>,
    /// The version of the relay map of the folder.
    pub(super) canon: u32,
    /// SHA-256 of the file.
    pub(super) sha256: String,
    /// `MANIFEST.sig` is there and is the signature of the file by `source.npub`.
    pub(super) signed: bool,
}

impl Manifest {
    /// Reads the manifest of the folder `root`; `Err` says what is wrong with it.
    pub(super) fn read(root: &Path) -> Result<Manifest, Error> {
        let wrong = |why: &str| refused(root, &format!("its {MANIFEST} {why}"));
        let unreadable = |e: std::io::Error| wrong(&format!("cannot be read: {e}"));
        let path = root.join(MANIFEST);
        let meta = fs::symlink_metadata(&path).map_err(unreadable)?;
        if !meta.is_file() {
            return Err(wrong("is no file"));
        }
        if meta.len() > MANIFEST_MAX {
            return Err(wrong("is larger than any export writes"));
        }
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|f| f.take(MANIFEST_MAX).read_to_end(&mut bytes))
            .map_err(unreadable)?;
        // The text of the error can repeat a value, so it gives its place alone.
        let stated: Stated = serde_json::from_slice(&bytes).map_err(|e| {
            wrong(&format!(
                "is no {FORMAT} manifest (line {}, column {}): it needs `format` and `files`, each file with `path`, \
                 `bytes`, `rows` and `sha256`",
                e.line(),
                e.column()
            ))
        })?;
        if stated.format != FORMAT {
            return Err(wrong(&format!("is no {FORMAT} manifest")));
        }
        // Some of these numbers nothing proves, and an import adds them up.
        let mut numbers = stated
            .files
            .iter()
            .flat_map(|f| [f.bytes, f.rows.unwrap_or(0)]);
        if numbers.try_fold(0_u64, u64::checked_add).is_none() {
            return Err(wrong("names more bytes and rows than any folder has"));
        }
        let as_of = match &stated.cut {
            None => None,
            Some(cut) => {
                let day = time::day(&cut.as_of);
                Some(day.ok_or_else(|| wrong("has a cut that is no day"))?)
            }
        };
        let access = stated.access_mode.as_deref();
        if access.is_some_and(|mode| !["private", "public"].contains(&mode)) {
            return Err(wrong(
                "has an access_mode that is neither private nor public",
            ));
        }
        let written_by = match &stated.software {
            None => None,
            Some(of) => Some(version(of).ok_or_else(|| wrong("names no version of its software"))?),
        };
        let source = match stated.source {
            None => None,
            Some(maker) => Some(source(maker).ok_or_else(|| {
                wrong(
                    "has a source that no export writes: a name of 1 to 64 characters on one line, an npub, a vantage \
                     and the networks",
                )
            })?),
        };
        let npub = source.as_ref().and_then(|of| of.named.npub.as_deref());
        let signed = signature(root, &bytes, npub).map_err(|why| refused(root, &why))?;
        let sightings = stated.tables.get("sightings");
        let undated = sightings.is_some_and(|table| table.rows > 0 && table.lacks("created_at"));
        let tables = stated.tables.into_iter();
        Ok(Manifest {
            files: stated.files,
            tables: tables.map(|(name, table)| (name, table.rows)).collect(),
            undated,
            source,
            written_by,
            as_of,
            canon: stated.cut.map_or(0, |cut| cut.canon),
            sha256: hex::encode(Sha256::digest(&bytes)),
            signed,
        })
    }

    /// The installation that made the folder, as `imports` names it: its name, else its npub, else `unnamed`
    /// (docs/spec/data.md#import, "The source").
    pub(super) fn name(&self) -> &str {
        let named = self.source.as_ref().map(|source| &source.named);
        named
            .and_then(|of| of.name.as_deref().or(of.npub.as_deref()))
            .unwrap_or(UNNAMED)
    }

    /// The npub of the key that signed the folder.
    pub(super) fn signed_by(&self) -> Option<String> {
        let source = self.source.as_ref().filter(|_| self.signed);
        source.and_then(|source| source.named.npub.clone())
    }

    /// The URL of the placeholder relay of that installation: of its name when a URL can hold it, else of its npub.
    pub(super) fn placeholder(&self) -> String {
        let named = self.source.as_ref().map(|source| &source.named);
        let name = named.and_then(|of| {
            let name = of.name.as_deref().filter(|name| is_name(name));
            name.or(of.npub.as_deref())
        });
        placeholder_of(name.unwrap_or(UNNAMED))
    }
}

pub(super) fn refused(root: &Path, why: &str) -> Error {
    Error::Refused {
        reason: format!("{} is no whole export folder: {why}", root.display()),
        fix: "copy the folder again, or write it again: bigbrotr export. A folder of your own data: the guide page \
              \"Bring your own data\""
            .to_owned(),
    }
}

fn version(of: &Software) -> Option<String> {
    let commit = of.commit.as_str();
    if !is_word(&of.version) || !(commit.is_empty() || is_word(commit)) {
        return None;
    }
    Some(match commit {
        "" => of.version.clone(),
        commit => format!("{} ({commit})", of.version),
    })
}

/// The maker as a report, an `imports` row and a screen can show it; `None`: no installation can state it.
fn source(of: Maker) -> Option<Source> {
    let one_line = |name: &String| {
        (1..=64).contains(&name.chars().count()) && !name.chars().any(char::is_control)
    };
    let fits = of.name.as_ref().is_none_or(one_line)
        && of.npub.as_ref().is_none_or(|npub| key_of(npub).is_some())
        && of.vantage.as_ref().is_none_or(|cell| is_word(cell))
        && of.networks.len() <= 16
        && of.networks.iter().all(|network| is_word(network));
    fits.then_some(Source {
        named: doc::Source {
            name: of.name,
            npub: of.npub,
        },
        vantage: of.vantage,
        networks: of.networks,
    })
}

/// The public key of an `npub1…`.
fn key_of(npub: &str) -> Option<PubKey> {
    match nip19::decode(npub) {
        Ok(Input::Author(key)) if npub.starts_with("npub1") => Some(key),
        _ => None,
    }
}

/// Whether the folder is signed: `false` with no `MANIFEST.sig`. `Err`: the file is there and is not the signature of
/// `manifest`, the bytes of `MANIFEST.json`, by the key `npub` that this one names.
fn signature(root: &Path, manifest: &[u8], npub: Option<&str>) -> Result<bool, String> {
    let path = root.join(SIGNATURE);
    let unreadable = |e: std::io::Error| format!("its {SIGNATURE} cannot be read: {e}");
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        meta => meta.map_err(unreadable)?,
    };
    let mut text = Vec::new();
    if meta.is_file() {
        // A signature is 128 digits and the end of its line.
        let file = File::open(&path).map_err(unreadable)?;
        file.take(200).read_to_end(&mut text).map_err(unreadable)?;
    }
    let mut sig = [0; 64];
    let line = text.strip_suffix(b"\n").unwrap_or(&text);
    hex::decode_to_slice(line, &mut sig).map_err(|_| {
        format!("its {SIGNATURE} is no signature: one line of 128 hexadecimal digits")
    })?;
    let npub = npub.ok_or_else(|| {
        format!("it has a {SIGNATURE}, and its {MANIFEST} names no npub to check it with")
    })?;
    if !key_of(npub).is_some_and(|key| verify::manifest(manifest, &key, &sig)) {
        return Err(format!(
            "its {SIGNATURE} is not the signature of its {MANIFEST} by {npub}: one of the two was changed"
        ));
    }
    Ok(true)
}

/// A version, a commit, a geohash or a network: a text of the manifest that a screen prints.
fn is_word(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}
