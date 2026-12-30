//! The folder `bigbrotr.export/1` (docs/spec/data.md#export): its manifest, the columns of its files, the text files
//! beside them, and the writer that puts the manifest last. `export` writes it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use bigbrotr_core::doc;
use bigbrotr_core::kinds::ONE_TIME_KEY;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::time::Partition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "bigbrotr.export/1";
pub const MANIFEST: &str = "MANIFEST.json";
/// The signature of `MANIFEST.json`: one line of hex (docs/spec/data.md#export).
pub const SIGNATURE: &str = "MANIFEST.sig";

/// The months of the two partitions of `created_at` that are no month (docs/spec/data.md#conventions).
pub(super) const BEFORE_2020: &str = "1970-01";
pub(super) const FROM_2040: &str = "2040-01";

/// The month of the folder `month=<month>` of a partition of `created_at`.
pub(super) fn month_of(partition: Partition) -> String {
    match partition {
        Partition::BEFORE_2020 => BEFORE_2020.to_owned(),
        Partition::FROM_2040 => FROM_2040.to_owned(),
        month => format!("{:04}-{:02}", month.value() / 100, month.value() % 100),
    }
}

/// The partition of the folder `month=<month>`.
pub(super) fn partition_of(month: &str) -> Option<Partition> {
    match month {
        BEFORE_2020 => Some(Partition::BEFORE_2020),
        FROM_2040 => Some(Partition::FROM_2040),
        _ => {
            let (year, month) = month.split_once('-')?;
            Partition::new(year.parse::<u32>().ok()? * 100 + month.parse::<u32>().ok()?)
        }
    }
}

/// The file of the rows of a table: Parquet with every table, or JSON lines of the signed events and the sightings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Form {
    #[default]
    Parquet,
    Jsonl,
}

impl Form {
    pub fn as_str(self) -> &'static str {
        match self {
            Form::Parquet => "parquet",
            Form::Jsonl => "jsonl",
        }
    }
}

/// `MANIFEST.json`. A key that is `None` where the schema `schemas/export-manifest-1.json` allows `null` is a fact
/// that the writer does not know.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub created_ms: i64,
    pub software: Software,
    pub source: Option<Source>,
    pub coverage: Option<Coverage>,
    pub schema: u32,
    pub access_mode: String,
    pub licence: Option<String>,
    pub cite: Option<String>,
    pub cut: Cut,
    pub filter: Filter,
    pub collect: Vec<Period>,
    pub left_out: LeftOut,
    pub removed: Vec<Removed>,
    pub evidence: Option<Evidence>,
    pub tables: BTreeMap<String, TableFiles>,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Software {
    pub version: String,
    pub commit: String,
    /// The engine that wrote the files: another version writes other bytes.
    pub clickhouse: String,
}

/// The installation that made the folder, and from where it observed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Source {
    #[serde(flatten)]
    pub named: doc::Source,
    /// The geohash of the newest census round of the cut; `None`: unknown or turned off.
    pub vantage: Option<String>,
    /// The networks that collect reads.
    pub networks: Vec<String>,
}

/// The sessions of the folder by their end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub sessions: Sessions,
    /// The first and the last month of `created_at` that an ok session covers, `YYYY-MM`; `None`: none covers one.
    pub months: Option<[String; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sessions {
    pub ok: u64,
    pub other: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    /// The last insert day of the files, `YYYY-MM-DD`.
    pub as_of: String,
    pub canon: u32,
    pub imports: Vec<u16>,
    /// The `as_of` of the manifest of `--after`, and the SHA-256 of that file.
    pub after: Option<String>,
    pub base_sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    /// The kinds that were exported; null for all.
    pub kinds: Option<Vec<u16>>,
    /// The oldest `created_at` that was exported, in Unix seconds; null for no bound.
    pub since: Option<u64>,
    /// The newest `created_at` that was exported, in Unix seconds; null for no bound.
    pub until: Option<u64>,
    /// The one relay whose events were exported; null for all.
    pub relay: Option<String>,
}

/// One configuration of `[collect]`, from its first start to the start of the next one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Period {
    pub from_ms: i64,
    pub to_ms: Option<i64>,
    pub config_hash: String,
    pub provenance: String,
    pub levels: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub secret_paths: u64,
}

/// What the installation removed on purpose from the rows of the filter, by `prune` or `keep`: actions of one form as one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Removed {
    pub gone: Gone,
    pub by: By,
    /// Of `month`: the months of `created_at`, `YYYY-MM`; `1970-01` is every time before 2020, `2040-01` every one from
    /// 2040.
    pub months: Option<Vec<String>>,
    /// Of `kind`: the kinds.
    pub kinds: Option<Vec<u16>>,
    /// Only the events before this month; null for no bound.
    pub before: Option<String>,
    /// Of `content`: the level that the events have now, `lean` or `meta`.
    pub to: Option<String>,
    /// The time of the newest of the actions, Unix milliseconds.
    pub last_ms: i64,
}

/// What went. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Gone {
    /// The events, with their sightings.
    Events,
    /// The sightings; the events are there.
    Sightings,
    /// What the level `to` does not keep; the events are there.
    Content,
}

/// What named the rows. An author and an event that went are not named. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Month,
    Kind,
    Author,
    Id,
    /// An import that was undone.
    Import,
    /// The events that were deleted, expired or vanished.
    Mark,
}

/// The sightings of a folder that holds rows of an import: what the installation saw itself, apart from what others
/// state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Its own sightings, and the events that they name.
    pub own: Seen,
    /// The sightings that came with an import, and the events that no sighting of its own names.
    pub imported: Seen,
    /// The imports of `cut.imports`.
    pub sources: Vec<Brought>,
}

/// An import whose rows are in the files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brought {
    pub import_id: u16,
    /// What it read, as `imports.source` names it: `export:<name>` or `jsonl:<name>`.
    pub source: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub events: u64,
    pub sightings: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TableFiles {
    pub rows: u64,
    pub files: u64,
    pub columns: Option<Vec<ColumnEntry>>,
}

/// A column of the files of a table, as `SCHEMA.md` says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub meaning: String,
}

impl From<&Column> for ColumnEntry {
    fn from(of: &Column) -> ColumnEntry {
        ColumnEntry {
            name: of.name.to_owned(),
            kind: of.kind.to_owned(),
            meaning: of.meaning.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub bytes: u64,
    /// `None` for a file that is no table.
    pub rows: Option<u64>,
    /// The first and the last `created_at` of the rows; `None` for a table with no such column and for no row.
    pub created_at: Option<[u64; 2]>,
    pub sha256: String,
}

/// A column of the files of a table: its name, its type in DuckDB, and what it says.
pub struct Column {
    pub name: &'static str,
    pub kind: &'static str,
    pub meaning: &'static str,
}

/// A table of the folder: the files `<name>/part-NNNN.*`, or `<name>/month=YYYY-MM/part-NNNN.*` for a table of months.
pub struct Table {
    pub name: &'static str,
    pub what: &'static str,
    pub monthly: bool,
    pub parquet: &'static [Column],
    /// The keys of a line in a JSONL folder, in their order; `None`: Parquet there too.
    pub jsonl: Option<&'static [Column]>,
}

impl Table {
    /// The form of the files of this table in a folder of `form`, and its columns there.
    pub fn columns(&self, form: Form) -> (Form, &'static [Column]) {
        match (form, self.jsonl) {
            (Form::Jsonl, Some(columns)) => (Form::Jsonl, columns),
            _ => (Form::Parquet, self.parquet),
        }
    }
}

const fn col(name: &'static str, kind: &'static str, meaning: &'static str) -> Column {
    Column {
        name,
        kind,
        meaning,
    }
}

const ID: Column = col("id", "VARCHAR", "Event id, lower-case hex.");
const CREATED_AT: Column = col(
    "created_at",
    "UBIGINT",
    "The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1.",
);
const KIND: Column = col("kind", "USMALLINT", "Event kind.");
const RELAY: Column = col(
    "relay",
    "VARCHAR",
    "The canonical relay: the URL itself, or the relay it is an alias of (relay map).",
);
const INSERT_DAY: Column = col(
    "insert_day",
    "DATE",
    "The UTC day the row entered the installation that made the folder.",
);
const URL: Column = col("url", "VARCHAR", "The registry URL that produced the row.");
const METHOD: Column = col(
    "method",
    "VARCHAR",
    "How the copy came: live, req, neg (announced by NIP-77, not served) or import.",
);
const ACCESS: Column = col(
    "access",
    "VARCHAR",
    "anon, or auth when the relay asked for NIP-42 AUTH.",
);
const IMPORT_ID: Column = col(
    "import_id",
    "USMALLINT",
    "The import run that brought the row; NULL: the installation saw it itself.",
);

/// The columns of a signed event, and the keys of its line in a JSONL folder.
const EVENT: &[Column] = &[
    ID,
    col(
        "pubkey",
        "VARCHAR",
        "Public key of the author, lower-case hex.",
    ),
    KIND,
    CREATED_AT,
    col(
        "tags",
        "VARCHAR[][]",
        "The tags; at level meta only the tags that the level keeps.",
    ),
    col(
        "content",
        "VARCHAR",
        "The content; NULL unless level = full.",
    ),
    col(
        "sig",
        "VARCHAR",
        "Signature, lower-case hex; zeros at level meta.",
    ),
    col(
        "level",
        "VARCHAR",
        "Storage level: full keeps everything, lean drops content, meta also drops sig and the tags but d and expiration.",
    ),
    col(
        "received_bytes",
        "UINTEGER",
        "Bytes of content as received, at every level.",
    ),
    INSERT_DAY,
    col(
        "deletion_requested",
        "BOOLEAN",
        "The author asked to delete it (kind 5) up to the cut of the folder.",
    ),
    col(
        "expired",
        "BOOLEAN",
        "Its expiration tag (NIP-40) is at or before the last second of the cut.",
    ),
    col(
        "vanish_requested",
        "BOOLEAN",
        "The author asked every relay to delete all until then (NIP-62) up to the cut of the folder.",
    ),
];
const EVENT_LINE: &[Column] = &[
    ID,
    col(
        "pubkey",
        "VARCHAR",
        "Public key of the author, lower-case hex.",
    ),
    CREATED_AT,
    KIND,
    col("tags", "VARCHAR[][]", "The tags."),
    col("content", "VARCHAR", "The content."),
    col("sig", "VARCHAR", "Signature, lower-case hex."),
];

/// The tables of a folder, in the order in which `export` writes them.
pub const TABLES: [Table; 9] = [
    Table {
        name: "relays",
        what: "One row per relay URL of the registry, with its state at the cut.",
        monthly: false,
        parquet: &[
            col("relay_id", "UINTEGER", "Registry number of the URL."),
            col("url", "VARCHAR", "The URL: canonical form with its path."),
            RELAY,
            col(
                "network",
                "VARCHAR",
                "clearnet, tor, i2p, loki, or import for the pseudo relay of an import.",
            ),
            col(
                "state",
                "VARCHAR",
                "active, dormant, alias or blocked; NULL when the URL has no state yet.",
            ),
            col(
                "state_reason",
                "VARCHAR",
                "Why the state changed last, such as down-7d or refused-30d.",
            ),
            col(
                "health",
                "VARCHAR",
                "up, down or unknown; NULL when the URL has no state yet.",
            ),
            col(
                "round_outcome",
                "VARCHAR",
                "Outcome of the latest census round that changed it; NULL when none did.",
            ),
            col(
                "alias_of",
                "VARCHAR",
                "The canonical relay of the target when state = alias, else NULL.",
            ),
            col(
                "discovered_at",
                "TIMESTAMP WITH TIME ZONE",
                "When the URL entered the registry, UTC milliseconds.",
            ),
            col(
                "discovered_source",
                "VARCHAR",
                "Where the URL was found first.",
            ),
            col(
                "software",
                "VARCHAR",
                "The software that the latest NIP-11 document of the URL states; NULL with no document.",
            ),
            col(
                "version",
                "VARCHAR",
                "The version that the same document states.",
            ),
        ],
        jsonl: None,
    },
    Table {
        name: "sessions",
        what: "One row per closed session with a relay, the proof of coverage: what was asked of which URL, over which \
               window, and how it ended.",
        monthly: false,
        parquet: &[
            col("id", "UBIGINT", "Session id, never reused."),
            col("url", "VARCHAR", "The URL that was asked."),
            col("relay_id", "UINTEGER", "Registry number of the URL."),
            col("access", "VARCHAR", "anon, or auth after NIP-42 AUTH."),
            col(
                "method",
                "VARCHAR",
                "live (arrival window), req (REQ walk) or neg (NIP-77).",
            ),
            col(
                "filter",
                "VARCHAR",
                "The filter as JSON: since and until (the asked window), skipped or kept kinds, saturated seconds.",
            ),
            col(
                "t_from",
                "UBIGINT",
                "req, neg: start of the created_at window covered, included.",
            ),
            col(
                "t_to",
                "UBIGINT",
                "req, neg: end of the created_at window covered, excluded; t_from = t_to covers nothing.",
            ),
            col(
                "started",
                "TIMESTAMP WITH TIME ZONE",
                "When the session started; live: start of the arrival window covered.",
            ),
            col(
                "ended",
                "TIMESTAMP WITH TIME ZONE",
                "When the session ended.",
            ),
            col("found", "UBIGINT", "Copies or ids found."),
            col(
                "missing",
                "UBIGINT",
                "neg: ids that the relay announced and did not serve.",
            ),
            col(
                "remote_ids",
                "UBIGINT",
                "neg: size of the set of the relay for the finished pieces; NULL for req and live.",
            ),
            col("bytes", "UBIGINT", "Bytes received in the session."),
            col("messages", "UBIGINT", "Relay messages received."),
            col("pages", "UINTEGER", "REQ pages or NEG-MSG rounds."),
            col(
                "rejected",
                "MAP(VARCHAR, UINTEGER)",
                "Copies not stored, by reason.",
            ),
            col(
                "unserved",
                "VARCHAR[]",
                "neg: the first 100 ids announced and not served, lower-case hex.",
            ),
            col(
                "tls",
                "VARCHAR",
                "none for ws, verified for wss with a valid chain.",
            ),
            col(
                "status",
                "VARCHAR",
                "How the session ended: ok, or why it did not.",
            ),
            col(
                "compared",
                "UBIGINT",
                "neg audit: ids of the local set compared with the relay; NULL when it compared none.",
            ),
            col(
                "missing_known",
                "UBIGINT",
                "req: known ids of the walked stretches that the walk did not return.",
            ),
        ],
        jsonl: None,
    },
    Table {
        name: "transitions",
        what: "One row per event that a session found gone from inside the retained range of a relay, or back on it.",
        monthly: false,
        parquet: &[
            ID,
            CREATED_AT,
            RELAY,
            col(
                "change",
                "VARCHAR",
                "gone: the relay no longer served the event; back: it served it again.",
            ),
            col(
                "observed_at",
                "TIMESTAMP WITH TIME ZONE",
                "Start of the session that found the change, UTC milliseconds.",
            ),
            col(
                "ended",
                "TIMESTAMP WITH TIME ZONE",
                "End of that session, UTC milliseconds: the relay can have dropped the event as late as that.",
            ),
            col("session", "UBIGINT", "That session (sessions.id)."),
        ],
        jsonl: None,
    },
    Table {
        name: "retention",
        what: "One row per horizon that an audit session found on a relay: it held nothing older in the audited window, of the kinds \
               that the row speaks of (kinds_skipped).",
        monthly: false,
        parquet: &[
            RELAY,
            ACCESS,
            col(
                "observed_at",
                "TIMESTAMP WITH TIME ZONE",
                "Start of the audit session, UTC milliseconds.",
            ),
            col(
                "ended",
                "TIMESTAMP WITH TIME ZONE",
                "End of the audit session, UTC milliseconds.",
            ),
            col("session", "UBIGINT", "That session (sessions.id)."),
            col(
                "t_from",
                "UBIGINT",
                "Start of the audited window of created_at, Unix seconds.",
            ),
            col(
                "t_min",
                "UBIGINT",
                "The horizon: the relay held no event with created_at in [t_from, t_min), of the kinds outside \
                 kinds_skipped.",
            ),
            col(
                "gone_events",
                "UBIGINT",
                "Known events of the relay in [t_from, t_min): gone since the horizon before.",
            ),
            col(
                "kinds_skipped",
                "STRUCT(first USMALLINT, last USMALLINT)[]",
                "Kinds of which the row says nothing, as runs (first, last), both included: the audit did not ask for \
                 them, or they have a horizon of their own.",
            ),
        ],
        jsonl: None,
    },
    Table {
        name: "samples",
        what: "One row per spot check: an event id that a relay was asked for again.",
        monthly: false,
        parquet: &[
            ID,
            CREATED_AT,
            KIND,
            RELAY,
            col(
                "session",
                "UBIGINT",
                "The session whose spot check asked the id (sessions.id).",
            ),
            col(
                "claim",
                "VARCHAR",
                "Why the id was asked: known, announced, elsewhere or deleted_target.",
            ),
            col(
                "outcome",
                "VARCHAR",
                "What the relay did: served, not_served or not_checkable.",
            ),
            col(
                "asked_at",
                "TIMESTAMP WITH TIME ZONE",
                "The last request for the id, UTC milliseconds.",
            ),
            INSERT_DAY,
        ],
        jsonl: None,
    },
    Table {
        name: "checks",
        what: "One row per check of a relay URL or of its host.",
        monthly: false,
        parquet: &[
            col(
                "type",
                "VARCHAR",
                "The check: open, read, live, nip11 and the others.",
            ),
            col("host", "VARCHAR", "The host of the relay, lower case."),
            col(
                "url",
                "VARCHAR",
                "The URL checked; NULL for a check of the host (dns, ssl, net, geo).",
            ),
            col(
                "relay",
                "VARCHAR",
                "The canonical relay of the URL; NULL for a check of the host.",
            ),
            col(
                "checked_at",
                "TIMESTAMP WITH TIME ZONE",
                "Start of the check, UTC milliseconds.",
            ),
            col(
                "port",
                "USMALLINT",
                "ssl: the port of the handshake, else NULL.",
            ),
            col(
                "round",
                "UINTEGER",
                "The census round; NULL for a row of collect.",
            ),
            col("monitor", "USMALLINT", "Vantage id of the census."),
            col(
                "method",
                "UTINYINT",
                "Version of the check: from 1 for the census, from 128 for collect.",
            ),
            col("status", "VARCHAR", "ok, fail, skip or unknown."),
            col(
                "reason",
                "VARCHAR",
                "Why it failed or was skipped, from a closed list; NULL when ok.",
            ),
            col(
                "reason_text",
                "VARCHAR",
                "The text of the failure, with no URL and no IP address.",
            ),
            col("http_status", "USMALLINT", "HTTP status of the answer."),
            col(
                "ms",
                "UINTEGER",
                "Time of the check in milliseconds; NULL when not measured.",
            ),
            col("dns_ms", "UINTEGER", "open: time of the name lookup."),
            col("tcp_ms", "UINTEGER", "open: time of the TCP connect."),
            col("tls_ms", "UINTEGER", "open: time of the TLS handshake."),
            col(
                "upgrade_ms",
                "UINTEGER",
                "open: time of the WebSocket upgrade.",
            ),
            col("family", "VARCHAR", "v4 or v6: the address family used."),
            col("ip", "VARCHAR", "The address used."),
            col(
                "tcp_v4",
                "VARCHAR",
                "open: the TCP outcome over IPv4; NULL when the host has no such address.",
            ),
            col(
                "tcp_v6",
                "VARCHAR",
                "open: the TCP outcome over IPv6; NULL when the host has no such address.",
            ),
            col(
                "cdn",
                "VARCHAR",
                "open: the provider when the address is one of a CDN, else NULL.",
            ),
            col(
                "host_sockets",
                "USMALLINT",
                "open: sockets of the installation open to the host at the start.",
            ),
            col(
                "retry_after",
                "VARCHAR",
                "open: the header Retry-After of a refusal.",
            ),
            col(
                "cf_mitigated",
                "VARCHAR",
                "open: the header cf-mitigated of a refusal.",
            ),
            col("via", "VARCHAR", "open: the header Via of a refusal."),
            col(
                "auth_challenge",
                "BOOLEAN",
                "read: true when an AUTH challenge arrived; write: true when the result is the answer after AUTH.",
            ),
            col(
                "events",
                "UINTEGER",
                "read: events before EOSE; live: EVENT messages in the bucket.",
            ),
            col(
                "last_at",
                "TIMESTAMP WITH TIME ZONE",
                "live: last message or pong of the bucket.",
            ),
            col(
                "doc",
                "VARCHAR",
                "nip11: SHA-256 of the raw document, lower-case hex.",
            ),
            col(
                "doc_norm",
                "VARCHAR",
                "nip11: hash of the document without its volatile fields.",
            ),
            col("server", "VARCHAR", "The header Server."),
            col("a", "VARCHAR[]", "dns: the IPv4 addresses, sorted."),
            col("aaaa", "VARCHAR[]", "dns: the IPv6 addresses, sorted."),
            col("cname", "VARCHAR", "dns: the CNAME."),
            col("ns", "VARCHAR[]", "dns: the name servers."),
            col("ptr", "VARCHAR", "dns: the reverse name."),
            col(
                "cert",
                "VARCHAR",
                "ssl: fingerprint of the certificate, lower-case hex.",
            ),
            col(
                "verify",
                "VARCHAR",
                "ssl: ok, or why the chain does not verify.",
            ),
            col("tls_version", "VARCHAR", "ssl: the TLS version."),
            col(
                "ip_edition",
                "VARCHAR",
                "net, geo: edition of the address database.",
            ),
            col(
                "probe_event",
                "VARCHAR",
                "write, stored, retained: id of the probe event.",
            ),
            col(
                "probe_age_s",
                "UINTEGER",
                "retained: age of the previous probe event in seconds.",
            ),
            col(
                "conformance",
                "VARCHAR[]",
                "nip11: codes of the rules that the document breaks.",
            ),
            col(
                "rule_version",
                "UTINYINT",
                "nip11: version of those rules; NULL when none ran.",
            ),
        ],
        jsonl: None,
    },
    Table {
        name: "events",
        what: "One row per event id.",
        monthly: true,
        parquet: EVENT,
        jsonl: Some(EVENT_LINE),
    },
    Table {
        name: "requests",
        what: "One row per request to delete (kind 5) or to vanish (kind 62) that is no row of `events`, because the \
               filter leaves it out, and that names an event of the filter: a mark rests on it.",
        monthly: false,
        parquet: EVENT,
        jsonl: Some(EVENT_LINE),
    },
    Table {
        name: "sightings",
        what: "One row per event, relay URL, method, access and import run: when that copy was seen first.",
        monthly: true,
        parquet: &[
            ID,
            CREATED_AT,
            KIND,
            URL,
            RELAY,
            METHOD,
            ACCESS,
            IMPORT_ID,
            col(
                "first_seen",
                "TIMESTAMP WITH TIME ZONE",
                "First arrival, UTC milliseconds; live: local receive time.",
            ),
            INSERT_DAY,
        ],
        jsonl: Some(&[
            ID,
            URL,
            RELAY,
            METHOD,
            ACCESS,
            IMPORT_ID,
            col(
                "first_seen_ms",
                "BIGINT",
                "First arrival, Unix milliseconds.",
            ),
        ]),
    },
];

/// Of a statistics file: the canonical relay of a count, and the cut.
const COUNTED_RELAY: Column = col("relay", "VARCHAR", "The canonical relay (relay map).");
const AS_OF: Column = col(
    "as_of",
    "DATE",
    "The last insert day in the count: the cut of the folder, UTC.",
);

/// The statistics files: the statistics views of the tables per period, Parquet in either form.
pub const STATS: [Table; 9] = [
    Table {
        name: "stats/delay_first",
        what: "The first live arrival of the events of each month of `created_at` and kind at the installation less their `created_at`, in log2 buckets of seconds, by class of the late ones, whatever the filter.",
        monthly: false,
        parquet: &[
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            KIND,
            col(
                "from_s",
                "UBIGINT",
                "Start of the delay bucket, included, seconds; NULL: the event arrived before its created_at.",
            ),
            col("to_s", "UBIGINT", "End of the bucket, excluded, seconds."),
            col(
                "late",
                "VARCHAR",
                "Class of an arrival an hour late or more: sync in a burst of old events, backdated when another address was asked before and had no such event, else unclassified; no for any other.",
            ),
            col(
                "events",
                "UBIGINT",
                "Events whose first live arrival has this delay after created_at.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/kind_day",
        what: "Distinct events seen per UTC day of `created_at` and kind, on the whole installation whatever the filter.",
        monthly: false,
        parquet: &[
            col("day", "DATE", "Day of created_at, UTC."),
            KIND,
            col(
                "name",
                "VARCHAR",
                "Name of the kind in its NIP; NULL for a kind that the registry does not name.",
            ),
            col(
                "nip",
                "VARCHAR",
                "The NIP that defines the kind, such as 01 or B0; NULL: none.",
            ),
            col(
                "family",
                "VARCHAR",
                "Group of the kind: profile, note, reaction, message, list, payment, relay, moderation, media, market, group, machine, or other, also for a kind with no name.",
            ),
            col("events", "UBIGINT", "Distinct events seen."),
            col(
                "received_bytes",
                "UBIGINT",
                "Bytes of their content as received.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/relay_day",
        what: "Distinct events seen on each canonical relay per UTC day of `created_at`, whatever the filter. An event on two relays counts for both.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col("day", "DATE", "Day of created_at, UTC."),
            col("events", "UBIGINT", "Distinct events seen on the relay."),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/relay_first",
        what: "Events that each canonical relay delivered live on the day they were first seen, per month of `created_at` and by whether the author declares the relay, and those that came from it first, whatever the filter. An event that a one-time key signs (kinds 445 and 1059) is not counted. Not the fastest relay: the times hold the network distance from the installation.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            col(
                "declared",
                "VARCHAR",
                "Whether the author declares the relay as a write relay at created_at (NIP-65): yes, no or unknown.",
            ),
            col(
                "arrived_first",
                "UBIGINT",
                "Events whose first live arrival came from the relay.",
            ),
            col(
                "arrived_live",
                "UBIGINT",
                "Events that the relay delivered live on the day they were first seen: the denominator.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/relay_kind_month",
        what: "Distinct events seen on each canonical relay per month of `created_at` and kind, whatever the filter.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            KIND,
            col("events", "UBIGINT", "Distinct events seen on the relay."),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/relay_lag",
        what: "The first live arrival on each canonical relay less the first live arrival anywhere, in log2 buckets of milliseconds per month of `created_at`, whatever the filter. It holds the network distance from the installation.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            col(
                "from_ms",
                "UBIGINT",
                "Start of the lag bucket, included, milliseconds.",
            ),
            col(
                "to_ms",
                "UBIGINT",
                "End of the bucket, excluded, milliseconds.",
            ),
            col(
                "events",
                "UBIGINT",
                "Live copies on the relay with this lag, whose author declares it as a write relay at created_at.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/relay_removal_month",
        what: "Copies that each canonical relay stopped returning per month of the audits, by removal cause, whatever the filter. Only `unexplained` has no reason in the protocol: read it with `audited`.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col(
                "month",
                "DATE",
                "Month of the audits, UTC, as its first day.",
            ),
            col(
                "retention",
                "UBIGINT",
                "Copies gone below the horizon of the relay.",
            ),
            col(
                "superseded",
                "UBIGINT",
                "Copies gone with a newer version stored.",
            ),
            col(
                "deleted",
                "UBIGINT",
                "Copies gone after a request of the author to delete or to vanish.",
            ),
            col("expired", "UBIGINT", "Copies gone after their expiration."),
            col(
                "unexplained",
                "UBIGINT",
                "Copies gone with no cause in the record.",
            ),
            col("back", "UBIGINT", "Copies that the relay gave again."),
            col(
                "audited",
                "UBIGINT",
                "Ids of one audit pass: per month of created_at the largest day of the month, summed. 0: not audited.",
            ),
            col(
                "unexplained_share",
                "DOUBLE",
                "unexplained / audited; NULL when the relay was not audited.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/replication",
        what: "The events of each month of `created_at` and kind by the number of canonical relays seen holding them, with the coverage of the month for the kind, whatever the filter.",
        monthly: false,
        parquet: &[
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            KIND,
            col(
                "relays",
                "UINTEGER",
                "Canonical relays that were seen holding the event at any time.",
            ),
            col(
                "events",
                "UBIGINT",
                "Events seen on exactly that many relays.",
            ),
            col(
                "relays_collected",
                "UBIGINT",
                "Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for.",
            ),
            col(
                "relays_covered",
                "UBIGINT",
                "Those of them whose sessions covered the month for the kind.",
            ),
            col(
                "weighted_share",
                "DOUBLE",
                "The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.",
            ),
            col(
                "low_coverage",
                "BOOLEAN",
                "The share of the relays or the weighted share is below 0.8: do not compare this month with another.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "stats/restricted_served",
        what: "Events of the restricted kinds that each canonical relay gave the installation, never a party of them, with no AUTH, per month of `created_at` and kind, whatever the filter. It says nothing of a relay that the installation does not read live or with REQ.",
        monthly: false,
        parquet: &[
            COUNTED_RELAY,
            col(
                "month",
                "DATE",
                "Month of created_at, UTC, as its first day.",
            ),
            KIND,
            col(
                "events",
                "UBIGINT",
                "Events of the kind that the relay gave with no AUTH.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
];

/// The files of the follow graph, for graph tools: Parquet in either form. A folder has those that its installation can
/// fill, and with a filter only when `--graph` asked for them.
pub const GRAPH: [Table; 4] = [
    Table {
        name: "follows",
        what: "One row per current follow of the whole installation, whatever the filter: a key in the newest follow \
               list (kind 3) of an author. In a folder whose installation stores these lists with their tags.",
        monthly: false,
        parquet: &[
            col("followed", "VARCHAR", "The followed key, lower-case hex."),
            col(
                "follower",
                "VARCHAR",
                "The author of the list, lower-case hex.",
            ),
        ],
        jsonl: None,
    },
    Table {
        name: "follow_span",
        what: "Which author followed which key, from when to when, in the lists that the installation holds, whatever \
               the filter: one row per unbroken run of lists that name the key, and one per list.",
        monthly: false,
        parquet: &[
            col(
                "followed",
                "VARCHAR",
                "The followed key, lower-case hex; NULL: the row of a list itself, also of an empty one.",
            ),
            col(
                "follower",
                "VARCHAR",
                "The author of the lists, lower-case hex.",
            ),
            col(
                "t_from",
                "UBIGINT",
                "created_at of the first list of the span, Unix seconds.",
            ),
            col(
                "t_to",
                "UBIGINT",
                "created_at of the first list after it that does not name the key; NULL: the newest list names it.",
            ),
            col(
                "list_id",
                "VARCHAR",
                "Id of the first list of the span, a kind 3 event, lower-case hex.",
            ),
            col("insert_day", "DATE", "The UTC day that list entered."),
            col(
                "tags_known",
                "BOOLEAN",
                "false: the list is stored at meta, so its follows are not known.",
            ),
            AS_OF,
        ],
        jsonl: None,
    },
    Table {
        name: "rank",
        what: "The keys of the newest converged run of the ranking, by position. In a folder whose installation has \
               seeds; a rank is an opinion of these seeds.",
        monthly: false,
        parquet: &[
            col("pubkey", "VARCHAR", "The key, lower-case hex."),
            col(
                "position",
                "UINTEGER",
                "Place of the key by its score, from 1; equal scores by key.",
            ),
            col(
                "rank",
                "UTINYINT",
                "The scaled rank: 100 the closest key to the seeds, 0 no closer than a key picked at random.",
            ),
            col(
                "score",
                "DOUBLE",
                "Score of the key; the scores of a run sum to 1.",
            ),
            col(
                "followers",
                "UINTEGER",
                "Followers of the key in the graph of the run.",
            ),
            col(
                "notes",
                "UBIGINT",
                "At the cut of the run, as the next five: kind 1 events of the key, the replies too.",
            ),
            col("replies", "UBIGINT", "Of them, the replies."),
            col(
                "reactions_recd",
                "UBIGINT",
                "Kind 7 events of other authors whose last p tag is the key.",
            ),
            col(
                "reports_recd",
                "UBIGINT",
                "Kind 1984 events of other authors that name the key.",
            ),
            col("reports_sent", "UBIGINT", "Kind 1984 events of the key."),
            col(
                "first_created_at",
                "UBIGINT",
                "Smallest created_at of the events of the key, those of the restricted kinds and of the kinds that one-time keys sign left out; NULL when no other is stored.",
            ),
            col("run", "UINTEGER", "The run (rank_runs.run)."),
        ],
        jsonl: None,
    },
    Table {
        name: "rank_runs",
        what: "Every run of the ranking up to the cut, with its seeds and its graph, also those that did not converge.",
        monthly: false,
        parquet: &[
            col(
                "run",
                "UINTEGER",
                "Number of the run; a larger one is newer.",
            ),
            col(
                "as_of",
                "DATE",
                "The cut of its graph: the last insert day in it, UTC.",
            ),
            col(
                "started",
                "TIMESTAMP WITH TIME ZONE",
                "Start of the computation, UTC milliseconds.",
            ),
            col(
                "ended",
                "TIMESTAMP WITH TIME ZONE",
                "End of the computation, UTC milliseconds.",
            ),
            col(
                "seeds",
                "VARCHAR[]",
                "The keys that the ranking starts from, lower-case hex, in order.",
            ),
            col(
                "seeds_hash",
                "VARCHAR",
                "SHA-256 of the seeds one after the other as bytes, lower-case hex.",
            ),
            col("algorithm", "USMALLINT", "Version of the computation."),
            col(
                "nodes",
                "UINTEGER",
                "Keys in the graph: each key of a follow, and the seeds.",
            ),
            col(
                "listed",
                "UINTEGER",
                "Keys with a follow list whose follows are known.",
            ),
            col("dangling", "UINTEGER", "Keys that follow nobody."),
            col("edges", "UBIGINT", "Follows in the graph."),
            col(
                "aged_lists",
                "UINTEGER",
                "Follow lists older than 365 days at the cut.",
            ),
            col("passes", "USMALLINT", "Passes of the computation."),
            col("l1", "DOUBLE", "Change of the scores in the last pass."),
            col(
                "converged",
                "BOOLEAN",
                "false: the run stopped at its limit of passes and ranked no key.",
            ),
            col("floor", "UINTEGER", "Keys with a score above 1 / nodes."),
            col("max_score", "DOUBLE", "The largest score."),
            col(
                "service_key",
                "VARCHAR",
                "NIP-85 service key that publishes the run, lower-case hex; NULL: publication was off.",
            ),
        ],
        jsonl: None,
    },
];

/// Every table that a folder can have, in the order of `SCHEMA.md`.
pub(super) fn tables() -> impl Iterator<Item = &'static Table> {
    TABLES.iter().chain(&STATS).chain(&GRAPH)
}

/// The `bb.*` views over the files of one or more folders, in DuckDB form. The lines of a JSONL folder hold no insert
/// day and only the events at `full`, so the views that are computed from the events are not in it.
fn views(form: Form) -> String {
    let [rows, computed] = match form {
        Form::Parquet => [
            include_str!("views/parquet.sql"),
            include_str!("views/computed.sql"),
        ],
        Form::Jsonl => [include_str!("views/jsonl.sql"), ""],
    };
    [
        include_str!("views/folders.sql"),
        rows,
        include_str!("views/tables.sql"),
        computed,
    ]
    .concat()
    .replace(
        "{one_time}",
        &ONE_TIME_KEY.map(|k| k.0.to_string()).join(", "),
    )
}

/// `SCHEMA.md`: every column of the files of a folder with the tables `held`.
fn dictionary(form: Form, held: &BTreeMap<String, TableFiles>) -> String {
    let mut text = String::from(
        "# The columns of this folder\n\n`MANIFEST.json` says what the folder holds. To read the files under the \
         names of the `bb.*` views, start DuckDB in this folder: `duckdb -init views.sql`.\n",
    );
    for table in tables().filter(|table| held.contains_key(table.name)) {
        let (form, columns) = table.columns(form);
        let months = if table.monthly { "month=YYYY-MM/" } else { "" };
        let end = extension(form);
        let name = table.name;
        // A write to a String never fails.
        let _ = write!(
            text,
            "\n## {name}\n\n{} Files: `{name}/{months}part-NNNN.{end}`.\n\n| Column | Type | Meaning |\n|---|---|---|\n",
            table.what
        );
        for c in columns {
            let _ = writeln!(text, "| `{}` | {} | {} |", c.name, c.kind, c.meaning);
        }
    }
    text
}

pub(super) fn extension(form: Form) -> &'static str {
    match form {
        Form::Parquet => "parquet",
        Form::Jsonl => "jsonl.zst",
    }
}

/// SHA-256 and the length of a file. It gives way between two parts, so Ctrl-C stops the read of a large file.
pub(super) async fn sha256(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut sum = Sha256::new();
    let mut part = vec![0; 1 << 20];
    let mut bytes = 0;
    loop {
        let n = file.read(&mut part)?;
        if n == 0 {
            return Ok((hex::encode(sum.finalize()), bytes));
        }
        sum.update(part.get(..n).unwrap_or_default());
        bytes += u64::try_from(n).unwrap_or(u64::MAX);
        tokio::task::yield_now().await;
    }
}

/// A folder in the making. Until `finish` it has no `MANIFEST.json`, so a reader sees that it is not complete.
pub(super) struct Folder {
    root: PathBuf,
    files: Vec<FileEntry>,
}

impl Folder {
    /// Whether `root` can take a new folder: it is not there, or it is an empty folder.
    pub(super) fn is_free(root: &Path) -> io::Result<bool> {
        match fs::read_dir(root) {
            Ok(mut entries) => Ok(entries.next().transpose()?.is_none()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Takes `root` for one export; `None` when something is there, such as the files of an export that started after
    /// the check. Of two exports one alone makes the folder of the first table, so one alone writes.
    pub(super) fn create(root: &Path) -> io::Result<Option<Folder>> {
        let at = std::path::absolute(root)?;
        let new: Vec<&Path> = at.ancestors().take_while(|dir| !dir.exists()).collect();
        fs::create_dir_all(root)?;
        for parent in new.iter().filter_map(|dir| dir.parent()) {
            sync_folder(parent)?;
        }
        if !Folder::is_free(root)? {
            return Ok(None);
        }
        match fs::create_dir(root.join(TABLES[0].name)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            made => made?,
        }
        Ok(Some(Folder {
            root: root.to_owned(),
            files: Vec::new(),
        }))
    }

    /// Starts the file `path`, a path below the folder with `/`.
    pub(super) fn file(&self, path: String) -> io::Result<Part> {
        let at = self.root.join(&path);
        if let Some(dir) = at.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(Part {
            file: File::create_new(at)?,
            path,
            bytes: 0,
            hash: Sha256::new(),
        })
    }

    /// Ends a file: its bytes are on the disk when this returns, and its name when `finish` has synced its folder.
    pub(super) fn end(
        &mut self,
        part: Part,
        rows: Option<u64>,
        created_at: Option<[u64; 2]>,
    ) -> io::Result<()> {
        part.file.sync_all()?;
        self.files.push(FileEntry {
            path: part.path,
            bytes: part.bytes,
            rows,
            created_at,
            sha256: hex::encode(part.hash.finalize()),
        });
        Ok(())
    }

    /// Writes the text files, `SHA256SUMS` and, last, `manifest` with the list of the files, before it its signature by
    /// `signer`. `readme` makes `README.md` of the manifest.
    pub(super) fn finish(
        mut self,
        form: Form,
        mut manifest: Manifest,
        readme: impl FnOnce(&Manifest) -> String,
        signer: Option<&Signer>,
    ) -> io::Result<Manifest> {
        for (name, text) in [
            ("README.md", readme(&manifest)),
            ("SCHEMA.md", dictionary(form, &manifest.tables)),
            ("views.sql", views(form)),
        ] {
            let mut part = self.file(name.to_owned())?;
            part.write_all(text.as_bytes())?;
            self.end(part, None, None)?;
        }
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
        let sums: String = self
            .files
            .iter()
            .map(|f| format!("{}  {}\n", f.sha256, f.path))
            .collect();
        self.text("SHA256SUMS", &sums)?;
        manifest.files = std::mem::take(&mut self.files);
        let mut text = serde_json::to_string_pretty(&manifest)?;
        text.push('\n');
        if let Some(sig) = signer.and_then(|signer| signer.sign_manifest(text.as_bytes())) {
            self.text(SIGNATURE, &format!("{}\n", hex::encode(sig)))?;
        }
        // Under another name until its last byte is on the disk, and each file that it names: a manifest that is there is
        // whole, and a prune can take from the record what it names.
        let part = self.root.join("MANIFEST.json.part");
        write_synced(&part, &text)?;
        let files = manifest.files.iter().map(|file| Path::new(&file.path));
        let folders: BTreeSet<&Path> = files.flat_map(|file| file.ancestors().skip(1)).collect();
        for folder in folders {
            sync_folder(&self.root.join(folder))?;
        }
        fs::rename(&part, self.root.join(MANIFEST))?;
        sync_folder(&self.root)?;
        Ok(manifest)
    }

    fn text(&self, name: &str, text: &str) -> io::Result<()> {
        write_synced(&self.root.join(name), text)
    }
}

/// Puts the names in `dir` on the disk: the sync of a file does not.
fn sync_folder(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn write_synced(path: &Path, text: &str) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// A file of the folder while it is written: its bytes are counted and hashed as they pass.
pub(super) struct Part {
    path: String,
    file: File,
    bytes: u64,
    hash: Sha256,
}

impl Write for Part {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        self.bytes += u64::try_from(n).unwrap_or(u64::MAX);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    // Property: a folder gets its manifest only once the names of its files are on the disk, in each folder of them. A power
    // cut is not made here; a folder that cannot be opened cannot be synced, so the export ends with that error and has no
    // manifest. Source of truth: fsync(2) ("calling fsync() does not necessarily ensure that the entry in the directory
    // containing the file has also reached disk"), and the rights that the test takes from one folder.
    #[test]
    fn no_manifest_before_the_folders_are_on_the_disk() {
        let root = std::env::temp_dir().join(format!("bigbrotr-folder-{}", std::process::id()));
        let manifest: Manifest = serde_json::from_value(json!({
            "format": "bigbrotr.export/1", "created_ms": 0,
            "software": { "version": "", "commit": "", "clickhouse": "" },
            "source": null, "coverage": null, "schema": 1, "access_mode": "", "licence": null, "cite": null,
            "cut": { "as_of": "", "canon": 0, "imports": [], "after": null }, "filter": {}, "collect": [],
            "left_out": { "secret_paths": 0 }, "removed": [], "evidence": null, "tables": {}, "files": []
        }))
        .unwrap();
        for closed in [
            "events/month=2026-01",
            "events",
            "stats/kind_day/month=2026-01",
        ] {
            let mut folder = Folder::create(&root).unwrap().unwrap();
            for path in [
                "events/month=2026-01/a.parquet",
                "stats/kind_day/month=2026-01/a.parquet",
            ] {
                let part = folder.file(path.to_owned()).unwrap();
                folder.end(part, None, None).unwrap();
            }
            let rights =
                |mode| fs::set_permissions(root.join(closed), fs::Permissions::from_mode(mode));
            rights(0o300).unwrap();
            let ended = folder.finish(Form::Parquet, manifest.clone(), |_| String::new(), None);
            rights(0o700).unwrap();
            assert_eq!(
                ended.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied,
                "{closed}"
            );
            assert!(!root.join(MANIFEST).exists(), "{closed}");
            fs::remove_dir_all(&root).unwrap();
        }
    }
}
