//! The census epoch: the rows that the census writes, through its own 10 s epochs of the same writer
//! (docs/spec/code.md#roles, docs/spec/flow.md#path step 12). `Writer::commit_census` writes one epoch in an order that
//! leaves no check without its relay and host copies or its document, and no derived row without its stored check
//! (docs/spec/census.md#storage): (1) the `hosts` copies, then the `relays` copies, that do not exist yet; (2) `docs`;
//! (3) `checks`, the `relay_state_log` copy and the alias tests at once; (4) `rounds`; (5) `relay_latest`. The PostgreSQL
//! rows of the census are not here: the census writes each of them in the transaction of its change, before the copy.

use std::collections::BTreeMap;
use std::future::Future;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, Network, RelayState};
use bigbrotr_core::relay_state::{CheckReason, Outcome};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::Instrument;

use super::{RelayRow, Writer, network_value, send, timed};
use crate::alias::TestRow;
use crate::client::Client;
use crate::disk_sync::Since;
use crate::metrics::TableLabel;
use crate::pg::rows::{alias_journal, relay_state};
use crate::{Error, count};

/// `reason_text` holds at most this many characters (docs/spec/census.md#check-result).
const REASON_TEXT_CHARS: usize = 200;
/// Each kept header (`retry_after`, `server`, `cf_mitigated`, `via`) holds at most this many characters.
const HEADER_CHARS: usize = 64;
/// The `method` of a census row is below this; collect's rows start here (docs/spec/data.md#census-tables).
pub(crate) const COLLECT_METHOD: u8 = 128;

/// The `type` of a `checks` row; `Live` is written by collect only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckKind {
    Open,
    Read,
    Write,
    Nip11,
    Http,
    Dns,
    Ssl,
    Net,
    Geo,
    Stored,
    Retained,
    Live,
}

/// The address family of a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

/// The address families whose canary passed in a round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Families {
    V4,
    V6,
    V4V6,
}

/// The TCP outcome of one family in the `open` check of the census.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tcp {
    Ok,
    NotTried,
    Timeout,
    PortClosed,
    Unreachable,
    Monitor,
}

/// The result of the chain verification of an `ssl` check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verify {
    Ok,
    Expired,
    NotYetValid,
    Hostname,
    Untrusted,
    SelfSigned,
    IncompleteChain,
    Revoked,
    Error,
}

impl Verify {
    /// The word of the `verify` enum of `checks`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Verify::Ok => "ok",
            Verify::Expired => "expired",
            Verify::NotYetValid => "not-yet-valid",
            Verify::Hostname => "hostname",
            Verify::Untrusted => "untrusted",
            Verify::SelfSigned => "self-signed",
            Verify::IncompleteChain => "incomplete-chain",
            Verify::Revoked => "revoked",
            Verify::Error => "error",
        }
    }
}

/// One `checks` row, of the census or of collect (docs/spec/census.md#check-result). `None` is the empty value of
/// its column: NULL, or `''` for an enum. A test of the writer reads every field back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRow {
    pub kind: CheckKind,
    pub host: u32,
    /// 0 for host and address checks.
    pub relay: u32,
    /// The start of the check, in milliseconds.
    pub at_ms: i64,
    pub port: u16,
    /// A census check takes `round` and `monitor` from its `Round` (`CensusEpoch::push_check`).
    pub round: u32,
    pub monitor: u16,
    /// The census from 1, collect from 128.
    pub method: u8,
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
    /// The writer keeps the first 200 characters.
    pub reason_text: String,
    pub http_status: Option<u16>,
    pub ms: Option<u32>,
    pub dns_ms: Option<u32>,
    pub tcp_ms: Option<u32>,
    pub tls_ms: Option<u32>,
    pub upgrade_ms: Option<u32>,
    pub family: Option<Family>,
    pub ip: Option<Ipv6Addr>,
    pub tcp_v4: Option<Tcp>,
    pub tcp_v6: Option<Tcp>,
    pub cdn: String,
    pub host_sockets: u16,
    /// The writer keeps the first 64 characters of each kept header.
    pub retry_after: Option<String>,
    pub cf_mitigated: Option<String>,
    pub via: Option<String>,
    pub auth_challenge: bool,
    pub events: Option<u32>,
    pub last_at_ms: Option<i64>,
    pub doc: Option<[u8; 32]>,
    pub doc_norm: Option<[u8; 32]>,
    pub server: Option<String>,
    pub a: Vec<Ipv4Addr>,
    pub aaaa: Vec<Ipv6Addr>,
    pub cname: Option<String>,
    pub ns: Vec<String>,
    pub ptr: Option<String>,
    pub cert: Option<[u8; 32]>,
    pub verify: Option<Verify>,
    pub tls_version: Option<String>,
    pub ip_edition: Option<String>,
    pub probe_event: Option<[u8; 32]>,
    pub probe_age_s: Option<u32>,
    /// The codes of the conformance rules, sorted, and the version of those rules (docs/spec/census.md#nip11-rules).
    pub conformance: Vec<String>,
    pub rule_version: u8,
}

/// One `docs` row: a NIP-11 document and the fields that the census extracted from it
/// (docs/spec/census.md#check-result, "Content-addressed documents"). Of two rows of one `sha256` the table keeps the
/// one of the higher `rule_version`.
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize)]
pub struct DocRow {
    /// The SHA-256 of `body`.
    pub sha256: [u8; 32],
    /// The document as the relay sent it.
    pub body: String,
    /// When the census first read this content, in milliseconds.
    #[serde(rename = "first_at")]
    pub first_at_ms: i64,
    /// The extracted fields, as a JSON object.
    pub facts: String,
    /// The version of the rules that made `facts`.
    pub rule_version: u8,
}

/// One `certs` row: a leaf certificate that an `ssl` check got (docs/spec/census.md#check-result, "Content-addressed
/// documents"). Its fields are empty when the DER is no certificate that the census can read.
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize)]
pub struct CertRow {
    /// The SHA-256 of `der`.
    pub fingerprint: [u8; 32],
    #[serde(serialize_with = "raw")]
    pub der: Vec<u8>,
    pub subject_cn: String,
    pub san: Vec<String>,
    pub issuer_org: String,
    pub issuer_cn: String,
    /// In seconds; a time outside the range of `DateTime` is the nearest one inside.
    pub not_before: u32,
    pub not_after: u32,
    pub key_type: String,
}

/// Bytes that need not be UTF-8, as a `String` of ClickHouse.
fn raw<S: serde::Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bytes(bytes)
}

/// One `ip_info` row: what the edition `edition` of an address database says of `ip`.
#[derive(Clone, Debug, PartialEq)]
pub struct IpInfoRow {
    /// An IPv4 address is mapped.
    pub ip: Ipv6Addr,
    pub edition: String,
    pub asn: Option<u32>,
    pub as_org: String,
    /// The announced prefix, from the ASN database.
    pub prefix: String,
    /// ISO 3166-1 alpha-2; `None` when the database has none.
    pub country: Option<[u8; 2]>,
    pub lat: Option<f32>,
    pub lon: Option<f32>,
    pub accuracy_km: Option<u16>,
    /// The provider of the CDN range that holds `ip`; empty outside every range.
    pub cdn: String,
}

impl CheckRow {
    /// A row with these key fields and every other column empty: port 0, round 0, monitor 0, method 0, no reason.
    pub fn new(
        kind: CheckKind,
        host: u32,
        relay: u32,
        at_ms: i64,
        status: CheckStatus,
    ) -> CheckRow {
        CheckRow {
            kind,
            host,
            relay,
            at_ms,
            port: 0,
            round: 0,
            monitor: 0,
            method: 0,
            status,
            reason: None,
            reason_text: String::new(),
            http_status: None,
            ms: None,
            dns_ms: None,
            tcp_ms: None,
            tls_ms: None,
            upgrade_ms: None,
            family: None,
            ip: None,
            tcp_v4: None,
            tcp_v6: None,
            cdn: String::new(),
            host_sockets: 0,
            retry_after: None,
            cf_mitigated: None,
            via: None,
            auth_challenge: false,
            events: None,
            last_at_ms: None,
            doc: None,
            doc_norm: None,
            server: None,
            a: Vec::new(),
            aaaa: Vec::new(),
            cname: None,
            ns: Vec::new(),
            ptr: None,
            cert: None,
            verify: None,
            tls_version: None,
            ip_edition: None,
            probe_event: None,
            probe_age_s: None,
            conformance: Vec::new(),
            rule_version: 0,
        }
    }
}

/// A row of collect: method 128 and above, round 0, a host and a relay (docs/spec/data.md#census-tables). Collect
/// writes the rows of its own connections to a relay (docs/spec/collect.md#backoff).
pub(super) fn collect_row(c: &CheckRow) -> Result<(), Refused> {
    if c.method < COLLECT_METHOD || c.round != 0 {
        return Err(Refused::NotCollect);
    }
    if c.host == 0 || c.relay == 0 {
        return Err(Refused::ZeroId);
    }
    Ok(())
}

/// An open census round: each check of the round is pushed with it, and `CensusEpoch::push_round` takes it. So no
/// check of a round can be pushed after its `rounds` row (docs/spec/census.md#storage: a round row never without its
/// checks). It is not `Clone`: the census opens one per round.
#[derive(Debug)]
pub struct Round {
    number: u32,
    monitor: u16,
}

impl Round {
    pub fn open(number: u32, monitor: u16) -> Round {
        Round { number, monitor }
    }
}

/// A check that `CensusEpoch::push_check` took: the key and the values of its `relay_latest` row. Only `push_check`
/// makes one, so `push_latest` cannot name a check that was not pushed, or a check changed after its push.
///
/// ```compile_fail,E0308
/// # use bigbrotr_core::doc::{CheckStatus, Health};
/// # use bigbrotr_store::writer::{CensusEpoch, CheckKind, CheckRow};
/// let row = CheckRow::new(CheckKind::Open, 1, 10, 0, CheckStatus::Ok);
/// CensusEpoch::new().push_latest(&row, Some(Health::Up));
/// ```
///
/// A check of a round after its round row does not compile either:
///
/// ```compile_fail,E0382
/// # use bigbrotr_core::doc::CheckStatus;
/// # use bigbrotr_store::writer::{CensusEpoch, CheckKind, CheckRow, Round, RoundRow};
/// # fn row() -> RoundRow { unimplemented!() }
/// let mut e = CensusEpoch::new();
/// let round = Round::open(1, 1);
/// e.push_round(round, row());
/// let _ = e.push_check(&round, CheckRow::new(CheckKind::Open, 1, 0, 0, CheckStatus::Ok));
/// ```
#[derive(Debug)]
pub struct Checked(LatestRecord);

/// One `rounds` row; its number and monitor are those of its `Round`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundRow {
    pub started_ms: i64,
    pub finished_ms: i64,
    pub canary_ok: bool,
    /// The canary failed, or the mass-failure guard fired: nothing of the round is relay evidence.
    pub unknown: bool,
    pub subjects: u32,
    pub families: Option<Families>,
    /// The 2-character geohash of the vantage; empty when unknown or turned off.
    pub vantage: String,
    pub vantage_asn: Option<u32>,
    /// How far the clock of the host was ahead at the end of the round, in seconds (docs/spec/census.md#clock).
    pub clock_offset_s: Option<i64>,
}

/// One row of the ClickHouse copy of `relay_state_log` (docs/spec/data.md#relays). `None` is `''`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateLogRow {
    pub relay: RelayId,
    pub at_ms: i64,
    pub from_state: Option<RelayState>,
    pub to_state: Option<RelayState>,
    /// After the change.
    pub health: Option<Health>,
    pub outcome: Option<Outcome>,
    /// 0 unless `to_state` is `alias`.
    pub alias_of: u32,
    pub reason: String,
    /// 0 when no census round wrote the row.
    pub round: u32,
}

/// The copy of a registry `relay` row (docs/spec/data.md#relays).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayCopy {
    pub id: RelayId,
    pub url: String,
    pub network: Network,
    pub host: u32,
    pub norm_version: u8,
    pub secret_path: bool,
    pub discovered_at_ms: i64,
    pub discovered_source: String,
}

/// The copy of a registry `host` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCopy {
    pub id: u32,
    pub name: String,
    pub network: Network,
}

/// Why a census epoch refuses a row. The epoch keeps every row it took: a refused row is a fault of the census, and
/// a row the engine would refuse would stop the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A row of collect: type `live`, or a method of 0 or of 128 and above.
    NotCensus,
    /// Host id 0 or relay id 0 in a copy, or host 0 in a check: a census row always names its host.
    ZeroId,
    /// The epoch holds no copy of this relay.
    NoRelayCopy(u32),
    /// The epoch holds no copy of this host.
    NoHostCopy(u32),
    /// The check names a host that is not the host of its relay's copy.
    WrongHost { relay: u32, host: u32 },
    /// A row of the census in an epoch of collect: a method under 128, or a round (docs/spec/data.md#census-tables).
    NotCollect,
    /// A sample whose session has no final row in the epoch: a sample is the proof of a final status, so it is
    /// written with that row and never before it (docs/spec/data.md#samples).
    NoFinalRow { session: u64 },
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NotCensus => f.write_str(
                "a row of collect (type live, or method 0 or 128 and above) in a census epoch",
            ),
            Refused::ZeroId => {
                f.write_str("a census row names host 0 or relay 0 where an id is needed")
            }
            Refused::NoRelayCopy(r) => write!(f, "the epoch holds no copy of relay {r}"),
            Refused::NoHostCopy(h) => write!(f, "the epoch holds no copy of host {h}"),
            Refused::WrongHost { relay, host } => {
                write!(f, "relay {relay} is not on host {host}")
            }
            Refused::NotCollect => f.write_str(
                "a row of the census (method under 128, or a round) in an epoch of collect",
            ),
            Refused::NoFinalRow { session } => write!(
                f,
                "a sample of session {session}, whose final row is not in the epoch"
            ),
        }
    }
}

impl std::error::Error for Refused {}

/// An acknowledged census epoch: every row of it is on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CensusAck {
    pub epoch: u64,
    pub rows: u64,
    pub chain_ms: u32,
}

/// The rows of one census epoch. Each row that cites a relay or a host comes after the copy of that relay and host
/// in the same epoch: the writer then writes the copies that do not exist yet before the rows (docs/spec/data.md#relays,
/// "before the first row that cites it"), and no row can name an id without its copy. The census pushes the copy of
/// each relay and host its rows cite, in each epoch; the writer drops the ones already stored.
#[derive(Clone, Debug, Default)]
pub struct CensusEpoch {
    /// The number the chain gives at the seal, from 1 in each process; only for the log and the `CensusAck`.
    number: u64,
    hosts: BTreeMap<u32, HostRecord>,
    relays: BTreeMap<u32, RelayRow>,
    docs: Vec<DocRow>,
    certs: Vec<CertRow>,
    ip_info: Vec<IpInfoRecord>,
    checks: Vec<CheckRecord>,
    state_log: Vec<StateLogRecord>,
    tests: Vec<TestRow>,
    rounds: Vec<RoundRecord>,
    latest: Vec<LatestRecord>,
    /// The PostgreSQL `relay_state_log` rows, by `(relay, at)`, that `CensusLock::copy_missing` read for this epoch:
    /// the last step marks them `copied`, those it sent and those that ClickHouse held before.
    marks: Vec<(i32, SystemTime)>,
    /// The `alias_journal` rows that `CensusLock::take_tests` read for this epoch: the last step deletes them.
    journaled: Vec<i64>,
    /// Told `true` once the marks are written, for each `copy_missing` and `take_tests` whose rows this epoch holds.
    on_marked: Vec<Arc<watch::Sender<bool>>>,
    /// The steps whose insert is acknowledged. A retry of this epoch skips them: the plain `MergeTree` tables
    /// (`checks`, `relay_state_log`, `rounds`) get each row once. The copies are skipped by the copied sets
    /// of the writer instead.
    done: Done,
    /// Before the first row of the epoch, once an attempt has run; none after a failed call for the disk, when every row
    /// has to go again.
    begun: Option<Begun>,
}

/// What the attempts of an epoch share.
#[derive(Clone, Debug)]
struct Begun {
    since: Since,
    /// The insert token of the epoch: `checks`, `relay_state_log` and `rounds` keep equal rows, and take an insert with a
    /// token of their last ones for done. So a row whose answer was lost is there once, and the views of `checks`, which
    /// can have failed or been cut after it, get their rows (docs/spec/data.md#insert-token).
    token: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct Done {
    docs: bool,
    certs: bool,
    ip_info: bool,
    checks: bool,
    state_log: bool,
    tests: bool,
    rounds: bool,
    latest: bool,
    marks: bool,
}

impl CensusEpoch {
    /// An empty epoch: the census fills one, and the chain takes its rows into the open epoch (`chain::census`).
    pub fn new() -> CensusEpoch {
        CensusEpoch::default()
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// The copy of a host. A second copy of the same id in the epoch is ignored.
    pub fn push_host_copy(&mut self, h: HostCopy) -> Result<(), Refused> {
        if h.id == 0 {
            return Err(Refused::ZeroId);
        }
        self.hosts.entry(h.id).or_insert(HostRecord {
            id: h.id,
            name: h.name,
            network: network_value(Some(h.network)),
        });
        Ok(())
    }

    /// The copy of a relay, after the copy of its host. A second copy of the same id in the epoch is ignored.
    pub fn push_relay_copy(&mut self, r: RelayCopy) -> Result<(), Refused> {
        if r.id.0 == 0 || r.host == 0 {
            return Err(Refused::ZeroId);
        }
        if !self.hosts.contains_key(&r.host) {
            return Err(Refused::NoHostCopy(r.host));
        }
        self.relays.entry(r.id.0).or_insert(RelayRow {
            id: r.id.0,
            url: r.url,
            network: network_value(Some(r.network)),
            host: r.host,
            norm_version: r.norm_version,
            secret_path: u8::from(r.secret_path),
            discovered_at: r.discovered_at_ms,
            discovered_source: r.discovered_source,
        });
        Ok(())
    }

    /// A document that a check of this epoch names in its `doc`, or new facts of a stored one.
    pub fn push_doc(&mut self, d: DocRow) {
        self.docs.push(d);
    }

    /// A certificate that a check of this epoch names in its `cert`.
    pub fn push_cert(&mut self, c: CertRow) {
        self.certs.push(c);
    }

    /// What a database says of an address that a check of this epoch names in its `ip` and `ip_edition`.
    pub fn push_ip_info(&mut self, i: IpInfoRow) {
        self.ip_info.push(IpInfoRecord::from(i));
    }

    /// A check of the census in `round`, after the copies of its host and relay. Its `round` and `monitor` are those
    /// of `round`. The writer keeps the first 200 characters of `reason_text` and the first 64 of each kept header.
    /// Returns the check for its `relay_latest` row (`push_latest`).
    pub fn push_check(&mut self, round: &Round, mut c: CheckRow) -> Result<Checked, Refused> {
        self.census_row(&c)?;
        c.round = round.number;
        c.monitor = round.monitor;
        let latest = LatestRecord::of(&c);
        self.checks.push(CheckRecord::from(c));
        Ok(Checked(latest))
    }

    /// The `relay_latest` row of `check`, with the health of its relay (`None` for a host or address check). The
    /// check is in this epoch or in an epoch sent to the census chain before this one: step 4 runs after the
    /// `checks` step of this epoch and of every epoch before it, so the row never names a check that is not stored.
    pub fn push_latest(&mut self, check: Checked, health: Option<Health>) {
        let Checked(mut row) = check;
        row.health = health_value(health);
        self.latest.push(row);
    }

    /// A row of the `relay_state_log` copy, after the copy of its relay: only `CensusLock::copy_missing` pushes one, from
    /// a PostgreSQL row that is not yet copied (docs/spec/census.md#registry-writes).
    pub(crate) fn push_state_log(&mut self, s: StateLogRow) -> Result<(), Refused> {
        if !self.relays.contains_key(&s.relay.0) {
            return Err(Refused::NoRelayCopy(s.relay.0));
        }
        self.state_log.push(StateLogRecord::from(s));
        Ok(())
    }

    /// The `rounds` row of `round`, which it closes: no check of the round can come after it. It is written after
    /// the `checks` step of its epoch, and the checks pushed before it are in this epoch or in an earlier one.
    pub fn push_round(&mut self, round: Round, r: RoundRow) {
        self.rounds.push(RoundRecord::of(&round, r));
    }

    /// A census row whose host and relay have their copies in this epoch, the relay on that host.
    fn census_row(&self, c: &CheckRow) -> Result<(), Refused> {
        if c.kind == CheckKind::Live || c.method == 0 || c.method >= COLLECT_METHOD {
            return Err(Refused::NotCensus);
        }
        if c.host == 0 {
            return Err(Refused::ZeroId);
        }
        if !self.hosts.contains_key(&c.host) {
            return Err(Refused::NoHostCopy(c.host));
        }
        if c.relay != 0 {
            match self.relays.get(&c.relay) {
                None => return Err(Refused::NoRelayCopy(c.relay)),
                Some(r) if r.host != c.host => {
                    return Err(Refused::WrongHost {
                        relay: c.relay,
                        host: c.host,
                    });
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// Every row of the epoch, the copies included.
    pub fn rows(&self) -> u64 {
        count(
            self.hosts.len()
                + self.relays.len()
                + self.docs.len()
                + self.certs.len()
                + self.ip_info.len()
                + self.checks.len()
                + self.state_log.len()
                + self.tests.len()
                + self.rounds.len()
                + self.latest.len(),
        )
    }

    /// No row and no mark: an epoch whose only work is the marks of rows that ClickHouse held is sent too.
    pub fn is_empty(&self) -> bool {
        self.rows() == 0 && self.marks.is_empty() && self.on_marked.is_empty()
    }

    /// The `(relay, at)` keys of the PostgreSQL log rows that a `copy_missing` read, and its signal: the last step
    /// marks them `copied` and then tells `true`.
    pub(crate) fn push_marks(
        &mut self,
        keys: Vec<(i32, SystemTime)>,
        marked: Arc<watch::Sender<bool>>,
    ) {
        self.marks.extend(keys);
        self.on_marked.push(marked);
    }

    /// The `rows` of `alias_tests` that a `take_tests` read, the `ids` of the `alias_journal` rows that the last step
    /// deletes, and its signal.
    pub(crate) fn push_tests(
        &mut self,
        rows: Vec<TestRow>,
        ids: Vec<i64>,
        deleted: Arc<watch::Sender<bool>>,
    ) {
        self.tests.extend(rows);
        self.journaled.extend(ids);
        self.on_marked.push(deleted);
    }

    /// Takes the rows of `other`, an epoch that no commit has seen, after the rows of this one: their order stays.
    pub(crate) fn absorb(&mut self, other: CensusEpoch) {
        for (id, h) in other.hosts {
            self.hosts.entry(id).or_insert(h);
        }
        for (id, r) in other.relays {
            self.relays.entry(id).or_insert(r);
        }
        self.docs.extend(other.docs);
        self.certs.extend(other.certs);
        self.ip_info.extend(other.ip_info);
        self.checks.extend(other.checks);
        self.state_log.extend(other.state_log);
        self.tests.extend(other.tests);
        self.rounds.extend(other.rounds);
        self.latest.extend(other.latest);
        self.marks.extend(other.marks);
        self.journaled.extend(other.journaled);
        self.on_marked.extend(other.on_marked);
    }

    pub(crate) fn set_number(&mut self, number: u64) {
        self.number = number;
    }
}

impl Writer {
    /// Writes a census epoch: hosts, then relays, the copies that do not exist yet; docs, certs and ip_info at once;
    /// checks, the `relay_state_log` copy and the alias tests at once; rounds; relay_latest; then the `copied` marks of
    /// the PostgreSQL log rows that the epoch holds or that ClickHouse held before, and the delete of its
    /// `alias_journal` rows, on the writer's connection. Each step waits for the one before.
    /// `Err` means the epoch is not acknowledged; the same epoch sent again skips each step already acknowledged, so
    /// the census chain retries it as it is. Runs as the ClickHouse user of the store: `census` in the census role.
    /// Each insert carries the census id of its table (`insert_census`), which `Store::census_lock` stops at the next
    /// start.
    pub async fn commit_census(&mut self, epoch: &mut CensusEpoch) -> Result<CensusAck, Error> {
        let span = tracing::info_span!("census_epoch", id = epoch.number);
        self.census_steps(epoch).instrument(span).await
    }

    async fn census_steps(&mut self, epoch: &mut CensusEpoch) -> Result<CensusAck, Error> {
        let start = Instant::now();
        let m = self.metrics.clone();
        let Begun { since, token } = epoch
            .begun
            .get_or_insert_with(|| Begun {
                since: self.disk.since(),
                token: format!("census:{:016x}", RandomState::new().build_hasher().finish()),
            })
            .clone();
        let ch = &self
            .ch
            .clone()
            .with_setting("insert_deduplication_token", token);
        // Clones: a borrowed filter of the epoch in the insert future would not be `Send`. Copies are few.
        let hosts: Vec<HostRecord> = epoch
            .hosts
            .values()
            .filter(|h| !self.hosts.contains(&h.id))
            .cloned()
            .collect();
        let new_hosts = timed(
            &m,
            CENSUS,
            "hosts",
            self.insert_census(ch, "hosts", hosts.iter()),
        )
        .await?;
        self.hosts.extend(hosts.iter().map(|h| h.id));
        let relays: Vec<RelayRow> = epoch
            .relays
            .values()
            .filter(|r| !self.copied.contains(&r.id))
            .cloned()
            .collect();
        let new_relays = timed(
            &m,
            CENSUS,
            "relays",
            self.insert_census(ch, "relays", relays.iter()),
        )
        .await?;
        self.copied.extend(relays.iter().map(|r| r.id));

        let done = epoch.done;
        let (docs, certs, ip_info) = tokio::join!(
            step(
                &m,
                done.docs,
                "docs",
                self.insert_census(ch, "docs", epoch.docs.iter())
            ),
            step(
                &m,
                done.certs,
                "certs",
                self.insert_census(ch, "certs", epoch.certs.iter())
            ),
            step(
                &m,
                done.ip_info,
                "ip_info",
                self.insert_census(ch, "ip_info", epoch.ip_info.iter())
            ),
        );
        epoch.done.docs |= docs.is_ok();
        epoch.done.certs |= certs.is_ok();
        epoch.done.ip_info |= ip_info.is_ok();
        docs?;
        certs?;
        ip_info?;
        // A power cut can leave any part of what one call covers, so what a row cites, or says is whole, goes onto the
        // disk before it (docs/spec/flow.md#one-sync): the documents before the checks, the checks before the round.
        if !(epoch.docs.is_empty() && epoch.certs.is_empty() && epoch.ip_info.is_empty()) {
            self.census_on_disk(epoch, since).await?;
        }
        let (checks, state_log, tests) = tokio::join!(
            step(
                &m,
                done.checks,
                "checks",
                self.insert_census(ch, "checks", epoch.checks.iter())
            ),
            step(
                &m,
                done.state_log,
                "relay_state_log",
                self.insert_census(ch, "relay_state_log", epoch.state_log.iter())
            ),
            step(
                &m,
                done.tests,
                "alias_tests",
                self.insert_census(ch, "alias_tests", epoch.tests.iter())
            ),
        );
        epoch.done.checks |= checks.is_ok();
        epoch.done.state_log |= state_log.is_ok();
        epoch.done.tests |= tests.is_ok();
        checks?;
        state_log?;
        tests?;
        if !epoch.rounds.is_empty() {
            self.census_on_disk(epoch, since).await?;
        }
        step(
            &m,
            done.rounds,
            "rounds",
            self.insert_census(ch, "rounds", epoch.rounds.iter()),
        )
        .await?;
        epoch.done.rounds = true;
        step(
            &m,
            done.latest,
            "relay_latest",
            self.insert_census(ch, "relay_latest", epoch.latest.iter()),
        )
        .await?;
        epoch.done.latest = true;
        self.census_on_disk(epoch, since).await?;
        if !done.marks && !(epoch.marks.is_empty() && epoch.journaled.is_empty()) {
            self.mark_copied(&epoch.marks, &epoch.journaled).await?;
        }
        epoch.done.marks = true;
        for marked in &epoch.on_marked {
            marked.send_replace(true);
        }

        // Counted once, at the acknowledgement: the copies this writer wrote, and every row of the other tables.
        for (table, n) in [
            ("hosts", new_hosts),
            ("relays", new_relays),
            ("docs", count(epoch.docs.len())),
            ("certs", count(epoch.certs.len())),
            ("ip_info", count(epoch.ip_info.len())),
            ("checks", count(epoch.checks.len())),
            ("relay_state_log", count(epoch.state_log.len())),
            ("alias_tests", count(epoch.tests.len())),
            ("rounds", count(epoch.rounds.len())),
            ("relay_latest", count(epoch.latest.len())),
        ] {
            m.epoch_rows_total
                .get_or_create(&TableLabel {
                    table: table.to_owned(),
                })
                .inc_by(n);
        }
        let ack = CensusAck {
            epoch: epoch.number,
            rows: epoch.rows(),
            chain_ms: u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX),
        };
        tracing::debug!(
            rows = ack.rows,
            chain_ms = ack.chain_ms,
            "census epoch acknowledged"
        );
        Ok(ack)
    }

    /// A call for the rows of `epoch` since `since`. After an error not every row is on the disk: the next attempt writes each
    /// again, also those of the plain tables, so with a token of its own.
    async fn census_on_disk(&mut self, epoch: &mut CensusEpoch, since: Since) -> Result<(), Error> {
        let call = timed(&self.metrics, CENSUS, "disk", self.disk.sync(since)).await;
        call.inspect_err(|_| {
            epoch.done = Done::default();
            epoch.begun = None;
            self.forget_copies();
        })
    }

    /// One INSERT of all `rows` into `table` on `ch`, which holds the token of the epoch, with the census id of `table` (docs/spec/data.md#writer-stopped), so the
    /// next census start stops it when this process leaves it running; none when there is no row. Returns the rows
    /// inserted. Code 216 is `Error::ChainHeld`: an earlier request of this writer with the id that the server still
    /// runs after a lost connection, or still lists a moment after its answer (#1518); the census chain sends the epoch
    /// again after its wait. No `system.processes` read: `census` may not read it.
    async fn insert_census<'a, T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        ch: &Client,
        table: &'static str,
        rows: impl Iterator<Item = &'a T>,
    ) -> Result<u64, Error> {
        let rows: Vec<&T> = rows.collect();
        if rows.is_empty() {
            return Ok(0);
        }
        send(ch, table, &rows, Some(self.census.id(table)))
            .await
            .map_err(|e| self.census.error(table, &format!("insert {table}"), e))?;
        Ok(count(rows.len()))
    }

    /// Marks `copied` the log rows of `keys` in one statement (`relay_state::mark_copied`), and deletes the `tests` of
    /// `alias_journal`. Both sent again find the same rows or none, so a retry of the epoch after a lost answer or a closed
    /// connection sends them as they are.
    async fn mark_copied(&self, keys: &[(i32, SystemTime)], tests: &[i64]) -> Result<(), Error> {
        let mut connection = self.pg.lock().await;
        let pg = connection.client().await?;
        let marked = async {
            if !keys.is_empty() {
                relay_state::mark_copied(pg, keys).await?;
            }
            if !tests.is_empty() {
                alias_journal::delete(pg, tests).await?;
            }
            Ok(())
        }
        .await;
        // The backend can be gone before the client sees the end: the retry opens a new connection.
        marked.inspect_err(|_| connection.reset())
    }
}

/// A step of the census chain that an earlier attempt of the same epoch may have done: then it sends nothing.
async fn step<F: Future<Output = Result<u64, Error>>>(
    m: &crate::metrics::StoreMetrics,
    done: bool,
    table: &str,
    insert: F,
) -> Result<u64, Error> {
    if done {
        return Ok(0);
    }
    timed(m, CENSUS, table, insert).await
}

/// The lane of its steps in `bb_store_chain_seconds`.
const CENSUS: &str = "census";

/// The first `n` characters of `s`.
fn cut(mut s: String, n: usize) -> String {
    if let Some((at, _)) = s.char_indices().nth(n) {
        s.truncate(at);
    }
    s
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
pub(super) struct HostRecord {
    pub(super) id: u32,
    pub(super) name: String,
    pub(super) network: i8,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct IpInfoRecord {
    ip: [u8; 16],
    edition: String,
    asn: Option<u32>,
    as_org: String,
    prefix: String,
    country: [u8; 2],
    lat: Option<f32>,
    lon: Option<f32>,
    accuracy_km: Option<u16>,
    cdn: String,
}

impl From<IpInfoRow> for IpInfoRecord {
    fn from(i: IpInfoRow) -> IpInfoRecord {
        IpInfoRecord {
            ip: i.ip.octets(),
            edition: i.edition,
            asn: i.asn,
            as_org: i.as_org,
            prefix: i.prefix,
            country: i.country.unwrap_or_default(),
            lat: i.lat,
            lon: i.lon,
            accuracy_km: i.accuracy_km,
            cdn: i.cdn,
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct RoundRecord {
    round: u32,
    monitor: u16,
    started: i64,
    finished: i64,
    canary: i8,
    status: i8,
    subjects: u32,
    families: i8,
    vantage: String,
    vantage_asn: Option<u32>,
    clock_offset_s: Option<i64>,
}

impl RoundRecord {
    fn of(round: &Round, r: RoundRow) -> RoundRecord {
        RoundRecord {
            round: round.number,
            monitor: round.monitor,
            started: r.started_ms,
            finished: r.finished_ms,
            canary: if r.canary_ok { 1 } else { 2 },
            status: if r.unknown { 2 } else { 1 },
            subjects: r.subjects,
            families: match r.families {
                None => 0,
                Some(Families::V4) => 4,
                Some(Families::V6) => 6,
                Some(Families::V4V6) => 10,
            },
            vantage: r.vantage,
            vantage_asn: r.vantage_asn,
            clock_offset_s: r.clock_offset_s,
        }
    }
}

/// A `relay_state_log` row as ClickHouse holds it; `CensusLock::copy_missing` reads the copies back in this form
/// (`at` in ms, each enum as its value) and compares whole rows.
#[derive(Clone, Debug, PartialEq, Eq, Hash, clickhouse::Row, Serialize, Deserialize)]
pub(crate) struct StateLogRecord {
    relay: u32,
    at: i64,
    from_state: i8,
    to_state: i8,
    health: i8,
    round_outcome: i8,
    alias_of: u32,
    reason: String,
    round: u32,
}

impl From<StateLogRow> for StateLogRecord {
    fn from(s: StateLogRow) -> StateLogRecord {
        StateLogRecord {
            relay: s.relay.0,
            at: s.at_ms,
            from_state: state_value(s.from_state),
            to_state: state_value(s.to_state),
            health: health_value(s.health),
            round_outcome: match s.outcome {
                None => 0,
                Some(Outcome::Answered) => 1,
                Some(Outcome::Limited) => 2,
                Some(Outcome::Failed) => 3,
                Some(Outcome::Refused) => 4,
                Some(Outcome::Unknown) => 5,
            },
            alias_of: s.alias_of,
            reason: s.reason,
            round: s.round,
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct LatestRecord {
    host: u32,
    relay: u32,
    #[serde(rename = "type")]
    kind: i8,
    port: u16,
    at: i64,
    status: i8,
    reason: String,
    ms: Option<u32>,
    doc: Option<[u8; 32]>,
    cert: Option<[u8; 32]>,
    health: i8,
}

impl LatestRecord {
    /// The row of a census check, which is never `live`: the census refuses that type before. `push_latest` sets the health.
    fn of(c: &CheckRow) -> LatestRecord {
        LatestRecord {
            host: c.host,
            relay: c.relay,
            kind: kind_value(c.kind),
            port: c.port,
            at: c.at_ms,
            status: status_value(c.status),
            reason: c.reason.map_or("", |r| reason(r).1).to_owned(),
            ms: c.ms,
            doc: c.doc,
            cert: c.cert,
            health: health_value(None),
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct CheckRecord {
    #[serde(rename = "type")]
    kind: i8,
    pub(super) host: u32,
    pub(super) relay: u32,
    at: i64,
    port: u16,
    round: u32,
    monitor: u16,
    method: u8,
    status: i8,
    reason: i8,
    reason_text: String,
    http_status: Option<u16>,
    ms: Option<u32>,
    dns_ms: Option<u32>,
    tcp_ms: Option<u32>,
    tls_ms: Option<u32>,
    upgrade_ms: Option<u32>,
    family: Option<i8>,
    ip: Option<[u8; 16]>,
    tcp_v4: i8,
    tcp_v6: i8,
    cdn: String,
    host_sockets: u16,
    retry_after: Option<String>,
    cf_mitigated: Option<String>,
    via: Option<String>,
    auth_challenge: u8,
    events: Option<u32>,
    last_at: Option<i64>,
    doc: Option<[u8; 32]>,
    doc_norm: Option<[u8; 32]>,
    server: Option<String>,
    a: Vec<u32>,
    aaaa: Vec<[u8; 16]>,
    cname: Option<String>,
    ns: Vec<String>,
    ptr: Option<String>,
    cert: Option<[u8; 32]>,
    verify: i8,
    tls_version: Option<String>,
    ip_edition: Option<String>,
    probe_event: Option<[u8; 32]>,
    probe_age_s: Option<u32>,
    conformance: Vec<String>,
    rule_version: u8,
}

impl From<CheckRow> for CheckRecord {
    fn from(c: CheckRow) -> CheckRecord {
        let header = |h: Option<String>| h.map(|h| cut(h, HEADER_CHARS));
        CheckRecord {
            kind: kind_value(c.kind),
            host: c.host,
            relay: c.relay,
            at: c.at_ms,
            port: c.port,
            round: c.round,
            monitor: c.monitor,
            method: c.method,
            status: status_value(c.status),
            reason: c.reason.map_or(0, |r| reason(r).0),
            reason_text: cut(c.reason_text, REASON_TEXT_CHARS),
            http_status: c.http_status,
            ms: c.ms,
            dns_ms: c.dns_ms,
            tcp_ms: c.tcp_ms,
            tls_ms: c.tls_ms,
            upgrade_ms: c.upgrade_ms,
            family: c.family.map(|f| match f {
                Family::V4 => 4,
                Family::V6 => 6,
            }),
            ip: c.ip.map(|ip| ip.octets()),
            tcp_v4: tcp_value(c.tcp_v4),
            tcp_v6: tcp_value(c.tcp_v6),
            cdn: c.cdn,
            host_sockets: c.host_sockets,
            retry_after: header(c.retry_after),
            cf_mitigated: header(c.cf_mitigated),
            via: header(c.via),
            auth_challenge: u8::from(c.auth_challenge),
            events: c.events,
            last_at: c.last_at_ms,
            doc: c.doc,
            doc_norm: c.doc_norm,
            server: header(c.server),
            // IPv4 is a UInt32 in RowBinary; IPv6 its 16 bytes in network order.
            a: c.a.into_iter().map(u32::from).collect(),
            aaaa: c.aaaa.iter().map(Ipv6Addr::octets).collect(),
            cname: c.cname,
            ns: c.ns,
            ptr: c.ptr,
            cert: c.cert,
            verify: match c.verify {
                None => 0,
                Some(Verify::Ok) => 1,
                Some(Verify::Expired) => 2,
                Some(Verify::NotYetValid) => 3,
                Some(Verify::Hostname) => 4,
                Some(Verify::Untrusted) => 5,
                Some(Verify::SelfSigned) => 6,
                Some(Verify::IncompleteChain) => 7,
                Some(Verify::Revoked) => 8,
                Some(Verify::Error) => 9,
            },
            tls_version: c.tls_version,
            ip_edition: c.ip_edition,
            probe_event: c.probe_event,
            probe_age_s: c.probe_age_s,
            conformance: c.conformance,
            rule_version: c.rule_version,
        }
    }
}

/// The values of the enums of docs/spec/data.md#census-tables.
fn kind_value(k: CheckKind) -> i8 {
    match k {
        CheckKind::Open => 1,
        CheckKind::Read => 2,
        CheckKind::Write => 3,
        CheckKind::Nip11 => 4,
        CheckKind::Http => 5,
        CheckKind::Dns => 6,
        CheckKind::Ssl => 7,
        CheckKind::Net => 8,
        CheckKind::Geo => 9,
        CheckKind::Stored => 10,
        CheckKind::Retained => 11,
        CheckKind::Live => 12,
    }
}

fn status_value(s: CheckStatus) -> i8 {
    match s {
        CheckStatus::Ok => 1,
        CheckStatus::Fail => 2,
        CheckStatus::Skip => 3,
        CheckStatus::Unknown => 4,
    }
}

fn tcp_value(t: Option<Tcp>) -> i8 {
    match t {
        None => 0,
        Some(Tcp::Ok) => 1,
        Some(Tcp::NotTried) => 2,
        Some(Tcp::Timeout) => 3,
        Some(Tcp::PortClosed) => 4,
        Some(Tcp::Unreachable) => 5,
        Some(Tcp::Monitor) => 6,
    }
}

fn state_value(s: Option<RelayState>) -> i8 {
    match s {
        None => 0,
        Some(RelayState::Active) => 1,
        Some(RelayState::Dormant) => 2,
        Some(RelayState::Alias) => 3,
        Some(RelayState::Blocked) => 4,
    }
}

fn health_value(h: Option<Health>) -> i8 {
    match h {
        None => 0,
        Some(Health::Up) => 1,
        Some(Health::Down) => 2,
        Some(Health::Unknown) => 3,
    }
}

/// The value of a reason in the `reason` enum of `checks`, and its name, as `relay_latest.reason` holds it
/// (docs/spec/data.md#census-tables).
pub(crate) fn reason(r: CheckReason) -> (i8, &'static str) {
    match r {
        CheckReason::Timeout => (1, "timeout"),
        CheckReason::Dns => (2, "dns"),
        CheckReason::PortClosed => (3, "port-closed"),
        CheckReason::Unreachable => (4, "unreachable"),
        CheckReason::Tls => (5, "tls"),
        CheckReason::Http => (6, "http"),
        CheckReason::Protocol => (7, "protocol"),
        CheckReason::AuthRequired => (8, "auth-required"),
        CheckReason::PaymentRequired => (9, "payment-required"),
        CheckReason::Pow => (10, "pow"),
        CheckReason::Restricted => (11, "restricted"),
        CheckReason::Blocked => (12, "blocked"),
        CheckReason::RateLimited => (13, "rate-limited"),
        CheckReason::Invalid => (14, "invalid"),
        CheckReason::Duplicate => (15, "duplicate"),
        CheckReason::Error => (16, "error"),
        CheckReason::Disabled => (17, "disabled"),
        CheckReason::NotApplicable => (18, "not-applicable"),
        CheckReason::NoDatabase => (19, "no-database"),
        CheckReason::Dependency => (20, "dependency"),
        CheckReason::Monitor => (21, "monitor"),
        CheckReason::Missing => (22, "missing"),
        CheckReason::Replaced => (23, "replaced"),
        CheckReason::AfterAuth => (24, "after-auth"),
        CheckReason::BlockedAddress => (25, "blocked-address"),
        CheckReason::Mute => (26, "mute"),
        CheckReason::Unsupported => (27, "unsupported"),
        CheckReason::NoName => (28, "no-name"),
    }
}
