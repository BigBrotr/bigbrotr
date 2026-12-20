//! The served log: one line per copy a relay sent (`live`, `req`) and per id it announced in a NIP-77 `IdList`
//! (`neg`), which the load test compares with `sightings FINAL` (docs/spec/code.md#load-test, row 0). It is a file
//! outside the engines, so a fault of the record cannot hide in it. Beside it, on request, the connection log: one
//! line when a connection opens, when it first asks a live subscription and when it closes, from which the scale
//! test checks the per-address limits of collect from the server side (`loadtest::limits`).

use std::fs::File;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::EventId;

use crate::{lock, wire};

/// How a copy left: the method values of the record (docs/spec/collect.md, "Words used in this file").
#[derive(Clone, Copy, Debug)]
pub(crate) enum Method {
    /// An `EVENT` after the `EOSE` of its subscription.
    Live,
    /// An `EVENT` before the `EOSE`.
    Req,
    /// An id in an `IdList` of a `NEG-MSG`.
    Neg,
    /// An `EVENT` before the `EOSE` of step 3 of the probe of collect, `REQ {"until": now − 1 h, "limit": 1}`
    /// (docs/spec/collect.md#class): a measurement, of which collect writes no copy.
    Probe,
}

/// Lines of `<relay url> TAB <id hex> TAB <method> TAB <unix ms>`, appended after the frame that carries the copies
/// is written to the socket. A frame that never left has no line.
pub struct ServedLog {
    file: Mutex<File>,
    connections: Option<Mutex<File>>,
}

/// What happened to a connection, in the connection log.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Conn {
    /// The listener accepted it.
    Open,
    /// It asked its first live subscription (every filter with `limit` 0).
    Live,
    /// Its task ended.
    Close,
}

impl ServedLog {
    /// Creates the file, or empties it.
    pub fn create(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: Mutex::new(File::create(path)?),
            connections: None,
        })
    }

    /// Opens the file to append, creating it: several servers can log to one file, since each frame's lines are one
    /// write at the end of the file (`O_APPEND`).
    pub fn append_to(path: &Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: Mutex::new(file),
            connections: None,
        })
    }

    /// Logs every connection to `path` too, appended as `append_to` does: lines of
    /// `<server address> TAB <client address> TAB open|live|close TAB <unix µs>`.
    pub fn with_connections(mut self, path: &Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        self.connections = Some(Mutex::new(file));
        Ok(self)
    }

    /// One line of the connection log, when there is one. A failed write is lost: a close with no open is a breach
    /// of the check, and an open with no close counts to the end of the log.
    pub(crate) fn connection(&self, server: SocketAddr, client: SocketAddr, what: Conn) {
        let Some(file) = &self.connections else {
            return;
        };
        let what = match what {
            Conn::Open => "open",
            Conn::Live => "live",
            Conn::Close => "close",
        };
        let us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros());
        let _ = lock(file).write_all(format!("{server}\t{client}\t{what}\t{us}\n").as_bytes());
    }

    /// One write per frame: the lines of a frame are never split by another connection's lines. The write blocks
    /// the connection's task; a test server takes that for a line that is on disk when the next frame leaves.
    pub(crate) fn append(&self, relay: &str, method: Method, ids: &[EventId]) -> io::Result<()> {
        let method = match method {
            Method::Live => "live",
            Method::Req => "req",
            Method::Neg => "neg",
            Method::Probe => "probe",
        };
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut lines = String::new();
        for id in ids {
            lines.push_str(&format!("{relay}\t{}\t{method}\t{ms}\n", wire::hex(&id.0)));
        }
        lock(&self.file).write_all(lines.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: two logs opened with `append_to` on one file, written from two threads at once (two replay servers
    // of the load test), leave every frame's lines whole and nothing lost: each line has its four fields and its
    // relay's id, and the count is the sum of both. Source of truth: the frames the two writers sent, counted here.
    #[test]
    fn two_servers_append_whole_lines_to_one_file() {
        let path = std::env::temp_dir().join(format!(
            "served-two-{}-{}.log",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let writers: Vec<_> = [1u8, 2]
            .into_iter()
            .map(|b| {
                let log = ServedLog::append_to(&path).unwrap();
                std::thread::spawn(move || {
                    let ids = vec![EventId([b; 32]); 3];
                    for _ in 0..5_000 {
                        log.append(&format!("ws://127.0.2.{b}:4000"), Method::Live, &ids)
                            .unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut count = [0u32; 2];
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 4, "a whole line: {line}");
            let b: u8 = fields[0][13..14].parse().unwrap();
            assert_eq!(fields[1], wire::hex(&[b; 32]), "the id of its relay");
            count[usize::from(b - 1)] += 1;
        }
        assert_eq!(count, [15_000, 15_000]);
    }
}
