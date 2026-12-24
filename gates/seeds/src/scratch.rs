//! The scratch database beside a record, `<record>_seeds`, in which `build` measures copies of `events`: made and dropped
//! by one run at a time, and never dropped when it is not proven to be a copy of this tool.
//!
//! Two proofs. The mark: the comment of the database says that this tool made it, in which run, on which host and since
//! when. The lock: a file of this host for each record, which the kernel frees at the end of a run, however it ends; so a
//! marked copy that a run finds while it holds the lock is one that a killed run of this host left. The lock says nothing
//! of a run on another host, so a copy with the name of another host in its mark stays. And it is of one server: an
//! installation that is installed again on empty engines during a pass has another one, whose lock another run can have.

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;

use clickhouse::Client;

use crate::file;

/// The first words of the mark.
pub const MARK: &str = "gates/seeds";
/// One place for every user of this host and every value of BB_SCRATCH, empty after a start of the host.
const LOCKS: &str = "/run/lock";
/// The engine refuses to drop a table of more than 50 GB without it, and the copy of a group can be larger.
pub const NO_DROP_LIMIT: &str =
    "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// The right of one run to the scratch database of one record, until it is dropped.
pub struct Hold {
    /// The database of the record.
    pub record: String,
    /// The scratch database. That of a test goes with its record (`pair_of_database` of the testkit of store).
    pub name: String,
    pub path: PathBuf,
    /// The id of the ClickHouse server, which is new when its data folder is.
    pub server: String,
    host: String,
    _lock: File,
}

impl Hold {
    /// The hold on the record of `ch`; an error while another run of this host has it.
    pub async fn take(ch: &Client) -> Result<Hold, String> {
        let (server, record): (String, String) = ch
            .query("SELECT toString(serverUUID()), currentDatabase()")
            .fetch_one()
            .await
            .map_err(|e| format!("the name of the record: {e}"))?;
        let path = PathBuf::from(LOCKS).join(format!("gates-seeds-{server}-{record}.lock"));
        let failed = |e: std::io::Error| format!("the lock {}: {e}", path.display());
        // Read alone, so that the file of another user is a lock too.
        let lock = match File::open(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let made = File::options().append(true).create(true).open(&path);
                made.and_then(|_| File::open(&path))
            }
            open => open,
        }
        .map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(format!(
                    "another run of gates/seeds works on the record {record}, and holds {}: this one changed nothing. Wait \
                     for its end, or end it (lslocks names its process), then give the same command again",
                    path.display()
                ));
            }
            Err(TryLockError::Error(e)) => return Err(failed(e)),
        }
        Ok(Hold {
            name: format!("{record}_seeds"),
            record,
            host: host()?,
            server,
            path,
            _lock: lock,
        })
    }

    /// Makes the scratch database, after what a killed run left is dropped.
    pub async fn make(&self, ch: &Client) -> Result<(), String> {
        self.discard(ch).await?;
        let made = ch.query(&format!(
            "CREATE DATABASE {} COMMENT '{MARK}: run {} on {} since {}'",
            self.name,
            std::process::id(),
            self.host,
            file::minute(file::now_s())
        ));
        made.execute().await.map_err(|e| {
            format!("the scratch database {} of the bytes per kind group (a user that may create one): {e}", self.name)
        })
    }

    /// Drops the scratch database, when there is one and its mark says that a run of this host made it: this one, or one
    /// that is no more, since this one has the lock.
    pub async fn discard(&self, ch: &Client) -> Result<(), String> {
        let name = &self.name;
        let (server, there, comment): (String, u64, String) = ch
            .query("SELECT toString(serverUUID()), count(), any(comment) FROM system.databases WHERE name = {n:String}")
            .param("n", name.as_str())
            .fetch_one()
            .await
            .map_err(|e| format!("the mark of the scratch database {name}: {e}"))?;
        if server != self.server {
            return Err(format!(
                "the installation has new engines since this run began, and its hold is not of them: no database {name} was \
                 made or dropped there. Give the same command again"
            ));
        }
        if there == 0 {
            return Ok(());
        }
        let run = comment
            .strip_prefix(MARK)
            .and_then(|run| run.strip_prefix(": "));
        let Some(run) = run else {
            return Err(format!(
                "the database {name} is in the way, and it is not dropped: it has no mark of this tool (the comment \
                 \"{MARK}\"), so somebody else made it. Look at what it holds (SHOW TABLES FROM {name}), give it another \
                 name (RENAME DATABASE {name} TO …) or drop it yourself, then give the same command again"
            ));
        };
        let from = run
            .split_once(" on ")
            .and_then(|(_, at)| at.split_once(" since "));
        if from.is_none_or(|(host, _)| host != self.host) {
            return Err(format!(
                "the database {name} is the copy of a run of gates/seeds that is not of this host, {}, and it is not \
                 dropped: {run}. This host does not see whether that run still works. When it does not, drop its copy \
                 (DROP DATABASE {name} SYNC {NO_DROP_LIMIT}), then give the same command again",
                self.host
            ));
        }
        ch.query(&format!(
            "DROP DATABASE IF EXISTS {name} SYNC {NO_DROP_LIMIT}"
        ))
        .execute()
        .await
        .map_err(|e| format!("drop the scratch database {name}: {e}"))
    }
}

/// The name of this host, in the letters of a host name alone: it goes into a statement.
pub fn host() -> Result<String, String> {
    let path = "/proc/sys/kernel/hostname";
    let name = fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let letter = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
    Ok(name.trim().chars().filter(letter).collect())
}
