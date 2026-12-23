//! The file `rejects/<N>.jsonl` of an import: the rows that were not admitted, one JSON object a line, and the one place
//! outside the record that holds bytes of an event.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use bigbrotr_core::verify::Reject;
use serde::Serialize;

use crate::io::Stop;

pub(super) struct Rejects {
    path: PathBuf,
    /// The bytes that the acknowledged blocks wrote: what is behind them is of a block that is read again.
    kept: u64,
    file: Option<BufWriter<File>>,
}

#[derive(Serialize)]
struct Line<'a> {
    /// The file of a folder; absent for a dump, which is one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<&'a str>,
    /// The number of the row, or of the line, from 1.
    row: u64,
    reason: &'a str,
    /// The row as it was read; absent when it was over the limit of a line, or no text.
    #[serde(skip_serializing_if = "Option::is_none")]
    raw: Option<&'a str>,
}

impl Rejects {
    /// The rejects of the run `import_id` below `home`, cut to the first `kept` bytes: with none the file goes.
    pub(super) fn new(home: &Path, import_id: u16, kept: u64) -> io::Result<Rejects> {
        let path = home.join(name(import_id));
        let there = match fs::metadata(&path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let kept = kept.min(there);
        if there > 0 && kept == 0 {
            fs::remove_file(&path)?;
        } else if there > kept {
            OpenOptions::new().write(true).open(&path)?.set_len(kept)?;
        }
        Ok(Rejects {
            path,
            kept,
            file: None,
        })
    }

    pub(super) fn line(&mut self, n: u64, why: &Reject, raw: Option<&[u8]>) -> Result<(), Stop> {
        self.write(None, n, why, raw)
    }

    pub(super) fn row(
        &mut self,
        file: &str,
        n: u64,
        why: &Reject,
        raw: Option<&[u8]>,
    ) -> Result<(), Stop> {
        self.write(Some(file), n, why, raw)
    }

    fn write(
        &mut self,
        file: Option<&str>,
        row: u64,
        why: &Reject,
        raw: Option<&[u8]>,
    ) -> Result<(), Stop> {
        let line = Line {
            file,
            row,
            reason: why.reason(),
            raw: raw.and_then(|raw| std::str::from_utf8(raw).ok()),
        };
        // Texts and numbers always serialize.
        let mut text = serde_json::to_vec(&line).unwrap_or_default();
        text.push(b'\n');
        self.open()?.write_all(&text).map_err(Stop::Disk)
    }

    fn open(&mut self) -> Result<&mut BufWriter<File>, Stop> {
        let file = match self.file.take() {
            Some(file) => file,
            None => {
                if let Some(folder) = self.path.parent() {
                    fs::create_dir_all(folder).map_err(Stop::Disk)?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path);
                BufWriter::new(file.map_err(Stop::Disk)?)
            }
        };
        Ok(self.file.insert(file))
    }

    /// Puts what was written on the disk, before the block that it belongs to; gives the length of the file.
    pub(super) fn sync(&mut self) -> Result<u64, Stop> {
        if let Some(file) = &mut self.file {
            file.flush().map_err(Stop::Disk)?;
            file.get_ref().sync_data().map_err(Stop::Disk)?;
            self.kept = file.get_ref().metadata().map_err(Stop::Disk)?.len();
        }
        Ok(self.kept)
    }
}

/// The name of the file below the install folder.
pub(super) fn name(import_id: u16) -> String {
    format!("rejects/{import_id}.jsonl")
}
