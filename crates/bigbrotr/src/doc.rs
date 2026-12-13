//! The documents that the binary itself defines (docs/spec/cli.md#json-contract), and the list of every document
//! type that `bigbrotr schema json` prints: core's, each `*Cmd`'s, and these.

use bigbrotr_core::doc::{self as core_doc, Document};
use bigbrotr_store::StoreCmd;
use schemars::JsonSchema;
use serde::Serialize;

use crate::config::{self, Checked, Finding, Setting};

/// Every document type of the binary, by the name that `schema json` takes.
pub(crate) fn documents() -> Vec<Document> {
    let own = [
        Document {
            name: "config.check",
            major: 1,
            schema: || schemars::schema_for!(ConfigCheckDoc),
        },
        Document {
            name: "problem",
            major: 1,
            schema: || schemars::schema_for!(ProblemDoc),
        },
    ];
    core_doc::DOCUMENTS
        .iter()
        .copied()
        .chain(StoreCmd::documents())
        .chain(own)
        .collect()
}

/// `bigbrotr.config.check/1`: every value used with its origin, what memory becomes, the errors and the warnings
/// (docs/spec/config.md#config-check).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ConfigCheckDoc {
    // The first two keys of a command document: serde writes the fields in order.
    pub(crate) format: ConfigCheckFormat,
    /// No error, and no warning under `--strict`.
    pub(crate) ok: bool,
    /// The file as named on the command line or by `-c`.
    pub(crate) file: String,
    /// Empty when the file has an error.
    pub(crate) values: Vec<Setting>,
    /// `null` when the file has an error.
    pub(crate) memory: Option<MemorySplit>,
    /// `null` when the file has an error.
    pub(crate) collect: Option<CollectPlan>,
    pub(crate) errors: Vec<Finding>,
    pub(crate) warnings: Vec<Finding>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ConfigCheckFormat {
    #[serde(rename = "bigbrotr.config.check/1")]
    V1,
}

/// docs/spec/config.md#shares: the helper roles first, then 62/28/7/3% of the rest.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct MemorySplit {
    pub(crate) memory_bytes: u64,
    /// census and maintain, 1 GiB each.
    pub(crate) fixed_bytes: u64,
    pub(crate) clickhouse_bytes: u64,
    pub(crate) collect_bytes: u64,
    pub(crate) serve_bytes: u64,
    pub(crate) postgres_bytes: u64,
}

/// What the collect share holds.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct CollectPlan {
    pub(crate) relays: u64,
    pub(crate) sockets: u64,
    /// The sockets the share holds after the message pool, the dedupe map, working memory and the pool floor.
    pub(crate) socket_room: u64,
    pub(crate) socket_bytes: u64,
    pub(crate) message_pool_bytes: u64,
    /// The events a day the dedupe map is sized for: an upper bound until the seed list ships (estimate).
    pub(crate) events_per_day: u64,
    pub(crate) dedupe_map_bytes: u64,
    pub(crate) working_memory_bytes: u64,
    pub(crate) pool_floor_bytes: u64,
    pub(crate) max_event_size_bytes: u64,
    /// The WebSocket message limit: `max_event_size` + 1 KiB.
    pub(crate) message_limit_bytes: u64,
}

impl ConfigCheckDoc {
    pub(crate) fn new(file: String, checked: Checked, strict: bool) -> ConfigCheckDoc {
        let (memory, collect) = checked
            .valid
            .as_ref()
            .map(|(c, d)| {
                (
                    MemorySplit {
                        memory_bytes: c.memory,
                        fixed_bytes: d.fixed,
                        clickhouse_bytes: d.clickhouse,
                        collect_bytes: d.collect,
                        serve_bytes: d.serve,
                        postgres_bytes: d.postgres,
                    },
                    CollectPlan {
                        relays: u64::try_from(c.relays.len()).unwrap_or(u64::MAX),
                        sockets: d.sockets,
                        socket_room: d.socket_room,
                        socket_bytes: config::SOCKET,
                        message_pool_bytes: config::MESSAGE_POOL,
                        events_per_day: d.events_per_day,
                        dedupe_map_bytes: d.dedupe_map,
                        working_memory_bytes: config::WORKING_MEMORY,
                        pool_floor_bytes: config::POOL_FLOOR,
                        max_event_size_bytes: c.max_event_size,
                        message_limit_bytes: d.message_limit,
                    },
                )
            })
            .unzip();
        ConfigCheckDoc {
            format: ConfigCheckFormat::V1,
            ok: checked.errors.is_empty() && !(strict && !checked.warnings.is_empty()),
            file,
            values: checked.values,
            memory,
            collect,
            errors: checked.errors,
            warnings: checked.warnings,
        }
    }

    /// docs/spec/cli.md#exit-codes: 2 with an error, 3 with a warning under `--strict`.
    pub(crate) fn exit(&self) -> u8 {
        if !self.errors.is_empty() {
            2
        } else if self.ok {
            0
        } else {
            3
        }
    }
}

/// `bigbrotr.problem/1`: a failed command (docs/spec/api.md#errors), on stdout with `--json`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ProblemDoc {
    pub(crate) format: ProblemFormat,
    /// `/docs/problems#<name>`; the name is stable.
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) title: String,
    /// The HTTP status of the same error in the API.
    pub(crate) status: u16,
    pub(crate) detail: String,
    /// Commands to go on, the most likely first.
    pub(crate) fix: Vec<String>,
}

impl ProblemDoc {
    /// `name` is the stable name of the type: `/docs/problems#<name>`.
    pub(crate) fn new(
        name: &str,
        title: String,
        status: u16,
        detail: String,
        fix: Vec<String>,
    ) -> ProblemDoc {
        ProblemDoc {
            format: ProblemFormat::V1,
            kind: format!("/docs/problems#{name}"),
            title,
            status,
            detail,
            fix,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ProblemFormat {
    #[serde(rename = "bigbrotr.problem/1")]
    V1,
}
