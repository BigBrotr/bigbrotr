//! The served log: one line for each copy that a relay sent, and for each id that it named in a NIP-77 list. A file
//! outside the engines, so a fault of the record cannot hide in it.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use bigbrotr_core::{EventId, unix_ms};

use crate::{lock, wire};

// docs/spec/collect.md, "Words used in this file".
/// How a copy left: the method values of the record.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Method {
    /// An `EVENT` after the `EOSE` of its subscription.
    Live,
    /// An `EVENT` before the `EOSE`.
    Req,
    /// An id in an `IdList` of a `NEG-MSG`.
    Neg,
    // docs/spec/collect.md#class.
    /// An `EVENT` before the `EOSE` of step 3 of the probe of collect, `REQ {"until": now − 1 h, "limit": 1}`: a
    /// measurement, of which collect writes no copy.
    Probe,
}

/// Lines of `<relay url> TAB <id hex> TAB <method> TAB <unix ms>`, appended after the frame that carries the copies
/// is written to the socket. A frame that never left has no line.
pub struct ServedLog {
    file: Mutex<File>,
}

impl ServedLog {
    /// Creates the file, or empties it.
    pub fn create(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: Mutex::new(File::create(path)?),
        })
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
        let ms = unix_ms(SystemTime::now());
        let mut lines = String::new();
        for id in ids {
            lines.push_str(&format!("{relay}\t{}\t{method}\t{ms}\n", wire::hex(&id.0)));
        }
        lock(&self.file).write_all(lines.as_bytes())
    }
}
