//! Load test row 0, completeness (docs/spec/code.md#load-test): the served log of the replay server against
//! `sightings FINAL`, by the harness's own SQL, never through `doctor`. A pair served and with no sighting for that
//! relay is `missing`; a sighting of a pair that the log never holds is `extra`.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::ch::Ch;

/// The harness tables, in the database `harness`: the served log by step, and the registry id of each served URL.
pub fn create(ch: &Ch, harness: &str) -> io::Result<()> {
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.served (url LowCardinality(String), id FixedString(32), \
         method LowCardinality(String), ms UInt64, step UInt32) ENGINE = MergeTree ORDER BY (step, url, id)"
    ))?;
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.relay_map (url String, relay UInt32) ENGINE = MergeTree ORDER BY url"
    ))?;
    Ok(())
}

/// Maps the URL under which the replay server logs each relay to its id in `registry`, a table expression with the
/// columns `id` and `url` (the PostgreSQL `relay` table through `postgresql()`): `names` pairs the served URL
/// (`ws://<address>:<port>`) with the URL that collect registered (a name of `BB_TEST_HOSTS`).
pub fn map_relays(
    ch: &Ch,
    registry: &str,
    harness: &str,
    names: &[(String, String)],
) -> io::Result<()> {
    ch.query(&format!("TRUNCATE TABLE {harness}.relay_map"))?;
    let mut tsv = String::new();
    for (served, url) in names {
        tsv.push_str(&format!("{served}\t{url}\n"));
    }
    ch.insert(
        &format!(
            "INSERT INTO {harness}.relay_map SELECT n.served, r.id \
             FROM input('served String, url String') AS n INNER JOIN {registry} AS r ON r.url = n.url FORMAT TSV"
        ),
        tsv.as_bytes(),
    )
}

/// Loads lines of the served log (`url TAB id hex TAB method TAB ms`) as the copies of `step`.
pub fn load(ch: &Ch, harness: &str, step: u32, lines: &[u8]) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    ch.insert(
        &format!(
            "INSERT INTO {harness}.served SELECT url, unhex(id), method, ms, {step} \
             FROM input('url String, id String, method String, ms UInt64') FORMAT TSV"
        ),
        lines,
    )
}

/// The result of row 0 for one step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Completeness {
    pub missing: u64,
    pub extra: u64,
}

/// Row 0 for `step`: `missing` counts the pairs served in the step with no sighting of that relay and id, by any
/// method; `extra` counts the pairs with a sighting first seen in `[from_ms, to_ms)` that no step served. A served URL
/// with no registry id counts as missing.
pub fn check(
    ch: &Ch,
    record: &str,
    harness: &str,
    step: u32,
    from_ms: u64,
    to_ms: u64,
) -> io::Result<Completeness> {
    let served = |filter: &str| {
        format!(
            "SELECT DISTINCT m.relay AS relay, s.id AS id FROM {harness}.served AS s \
             LEFT JOIN {harness}.relay_map AS m ON s.url = m.url {filter}"
        )
    };
    let missing = ch.number(&format!(
        "SELECT count() FROM ({}) AS v LEFT ANTI JOIN \
         (SELECT DISTINCT relay, id FROM {record}.sightings FINAL WHERE src = 0) AS g \
         ON v.relay = g.relay AND v.id = g.id",
        served(&format!("WHERE s.step = {step}"))
    ))?;
    let extra = ch.number(&format!(
        "SELECT count() FROM (SELECT DISTINCT relay, id FROM {record}.sightings FINAL \
         WHERE src = 0 AND first_seen >= fromUnixTimestamp64Milli({from_ms}) \
         AND first_seen < fromUnixTimestamp64Milli({to_ms})) AS g LEFT ANTI JOIN ({}) AS v \
         ON v.relay = g.relay AND v.id = g.id",
        served("")
    ))?;
    Ok(Completeness {
        missing: count(missing),
        extra: count(extra),
    })
}

fn count(v: f64) -> u64 {
    // A count of ClickHouse: a whole number, never negative.
    format!("{v:.0}").parse().unwrap_or(0)
}

/// The text of row 0 over the steps: `0 missing · 0 extra over 4 steps`.
pub fn summary(steps: &[Completeness]) -> String {
    let missing: u64 = steps.iter().map(|c| c.missing).sum();
    let extra: u64 = steps.iter().map(|c| c.extra).sum();
    let n = steps.len();
    let s = if n == 1 { "" } else { "s" };
    format!("{missing} missing · {extra} extra over {n} step{s}")
}

/// Reads the served log in whole lines while the replay server appends to it: each `take` returns the lines after
/// the last one it returned, up to the last newline it read, so a line that is half written stays for the next.
pub struct LogCursor {
    path: PathBuf,
    offset: u64,
}

impl LogCursor {
    pub fn new(path: &Path) -> LogCursor {
        LogCursor {
            path: path.to_owned(),
            offset: 0,
        }
    }

    /// At most `max` bytes; empty when no whole line is new.
    pub fn take(&mut self, max: u64) -> io::Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(max).read_to_end(&mut bytes)?;
        let whole = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1);
        bytes.truncate(whole);
        self.offset += u64::try_from(whole).unwrap_or(0);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::EventId;

    use super::*;
    use crate::served::{Method, ServedLog};

    // Property: while the replay server appends frames to the served log from another thread, the pieces that the
    // cursor takes hold only whole lines, and together they are the file, byte for byte: no copy is lost, split or
    // loaded twice at the cut of a step. Source of truth: the file after the writer ended.
    #[test]
    fn cursor_takes_whole_lines_while_the_log_grows() {
        let path = std::env::temp_dir().join(format!(
            "served-race-{}-{}.log",
            std::process::id(),
            super::super::now_ms()
        ));
        let log = ServedLog::create(&path).unwrap();
        let writer = std::thread::spawn(move || {
            for n in 0..20_000u32 {
                let ids: Vec<EventId> = (0..1 + n % 3)
                    .map(|k| EventId([u8::try_from((n + k) % 251).unwrap(); 32]))
                    .collect();
                log.append("ws://127.0.0.2:4000", Method::Live, &ids)
                    .unwrap();
            }
        });
        let mut cursor = LogCursor::new(&path);
        let mut taken = Vec::new();
        let mut pieces = 0;
        loop {
            let done = writer.is_finished();
            // A small piece, so most pieces end inside a line and the cut is tried.
            let piece = cursor.take(4_000).unwrap();
            if !piece.is_empty() {
                assert_eq!(piece.last(), Some(&b'\n'), "a piece ends with a whole line");
                pieces += 1;
            }
            taken.extend_from_slice(&piece);
            if done && piece.is_empty() {
                break;
            }
        }
        writer.join().unwrap();
        let file = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(pieces > 10, "the log was read while it grew");
        assert_eq!(taken, file);
        let lines = file.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        assert!(lines.clone().all(|l| l.split(|b| *b == b'\t').count() == 4));
        let copies: u32 = (0..20_000u32).map(|n| 1 + n % 3).sum();
        assert_eq!(lines.count(), usize::try_from(copies).unwrap());
    }
}
