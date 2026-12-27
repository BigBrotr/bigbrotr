//! What the address databases of the user say (docs/spec/census.md#geo): the `net` and `geo` checks of the addresses
//! that a round saw, their `ip_info` rows, and the place that this census measures from
//! (docs/spec/nip66.md#announcement).
//!
//! A check runs once per address and edition: an address that has its row in this edition, in this run or stored
//! before, is not looked up again. The two databases are files in the MaxMind DB format that the user can replace at
//! any time. They are read again when their modification time changes; a file that cannot be read is said once in the
//! log, and the edition read before stays.
//!
//! An address of a DNS answer can be any address, so a lookup is no dial and reaches nothing. The city, the region and
//! the other fields of a database are not read. The address that this census goes out with is read here for its place
//! and its AS number and goes nowhere else.

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_net::addr::Table;
use bigbrotr_store::Store;
use bigbrotr_store::calendar;
use bigbrotr_store::writer::{CheckKind, CheckRow, IpInfoRow};
use maxminddb::{LookupResult, MaxMindDbError, PathElement, Reader, WithinOptions};
use serde::Deserialize;

use crate::Error;
use crate::monitor::{METHOD, address};

/// The characters of the vantage: a cell of about 1,250 by 625 km (start value, docs/spec/nip66.md#announcement).
const VANTAGE_CHARS: usize = 2;

/// `[census.publish] vantage`: what the `rounds` rows say of the place that this census measures from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Vantage {
    /// The place of the source address of a connection to a canary relay, from the geo database.
    #[default]
    Auto,
    /// A geohash of 2 characters that the user set.
    Cell(String),
    /// Neither a place nor an AS number.
    Off,
}

/// The edition of each address database, by name; `None` without the database.
#[derive(Clone, Debug, Default)]
pub(crate) struct Editions {
    pub(crate) asn: Option<String>,
    pub(crate) geo: Option<String>,
}

/// The address databases of a census run and its vantage.
#[derive(Default)]
pub struct Places {
    geo: Option<File>,
    asn: Option<File>,
    vantage: Vantage,
}

/// A database of the user.
struct File {
    path: PathBuf,
    /// The modification time of the file at its last read, which `edition` came from unless that read failed.
    modified: Option<SystemTime>,
    /// The error of the last read, which the log has.
    failed: Option<String>,
    edition: Option<Edition>,
}

struct Edition {
    /// `<database_type> <day of build_epoch>`: `DBIP-Country-Lite 2026-12-01`.
    name: String,
    reader: Reader<Vec<u8>>,
    /// The addresses whose rows of this edition are stored.
    known: HashSet<Ipv6Addr>,
}

/// The address checks of a round.
#[derive(Default)]
pub(crate) struct Looked {
    pub(crate) rows: Vec<CheckRow>,
    /// The `ip_info` rows that a round stores before them.
    pub(crate) infos: Vec<IpInfoRow>,
    /// The addresses that have their row of `net` or `geo` once the round is stored (`Places::stored`).
    pub(crate) known: Vec<(CheckKind, Ipv6Addr)>,
}

/// An address that a check of a round saw first.
struct Seen {
    ip: Ipv6Addr,
    host: u32,
    at_ms: i64,
}

impl Places {
    /// The databases at these paths, `None` without one, and the vantage of the run. The files are read at the first
    /// round.
    pub fn new(geo: Option<PathBuf>, asn: Option<PathBuf>, vantage: Vantage) -> Places {
        let file = |path| File {
            path,
            modified: None,
            failed: None,
            edition: None,
        };
        Places {
            geo: geo.map(file),
            asn: asn.map(file),
            vantage,
        }
    }

    /// The `net` and `geo` rows of `rows`, the checks of a round: one for each address that an `open` reached or a
    /// `dns` answer holds and that has no row in the edition of today, with the time of the check that saw it first.
    /// Without a database, `skip` `no-database` with each `dns` row. A database that fails on an address gives an
    /// `unknown` row, and the address is looked up again when a check sees it next. With no `store` (a check by hand)
    /// each address has its rows, also one that has them stored.
    pub(crate) async fn look(
        &mut self,
        store: Option<&Store>,
        table: &Table,
        rows: &[CheckRow],
    ) -> Result<Looked, Error> {
        for file in [&mut self.geo, &mut self.asn].into_iter().flatten() {
            file.refresh().await;
        }
        let seen = seen(rows);
        let mut out = Looked::default();
        let mut infos: BTreeMap<(Ipv6Addr, &str), IpInfoRow> = BTreeMap::new();
        for kind in [CheckKind::Net, CheckKind::Geo] {
            let Some(edition) = self.edition(kind) else {
                out.rows.extend(no_database(kind, rows));
                continue;
            };
            let new: Vec<&Seen> = seen
                .iter()
                .filter(|s| !edition.known.contains(&s.ip))
                .collect();
            let ips: Vec<Ipv6Addr> = new.iter().map(|s| s.ip).collect();
            let stored: HashSet<Ipv6Addr> = match store {
                Some(store) => {
                    let stored = store.stored_ip_info(&edition.name, &ips).await;
                    stored.map_err(Error::Store)?.into_iter().collect()
                }
                None => HashSet::new(),
            };
            let mut failed = None;
            for s in new {
                if stored.contains(&s.ip) {
                    out.known.push((kind, s.ip));
                    continue;
                }
                let ip = s.ip.to_canonical();
                let mut row = CheckRow::new(kind, s.host, 0, s.at_ms, CheckStatus::Ok);
                row.method = METHOD;
                (row.family, row.ip) = address(Some(ip));
                row.ip_edition = Some(edition.name.clone());
                // A lookup that fails makes no `ip_info` row: an address has one only when the database answered.
                match edition.look_up(ip) {
                    Ok(found) => {
                        let info =
                            infos
                                .entry((s.ip, &edition.name))
                                .or_insert_with(|| IpInfoRow {
                                    ip: s.ip,
                                    edition: edition.name.clone(),
                                    asn: None,
                                    as_org: String::new(),
                                    prefix: String::new(),
                                    country: None,
                                    lat: None,
                                    lon: None,
                                    accuracy_km: None,
                                    cdn: table.cdn(ip).unwrap_or_default().to_owned(),
                                });
                        if let Some(found) = found {
                            fill(info, kind, found);
                        }
                        out.known.push((kind, s.ip));
                    }
                    Err(e) => {
                        (row.status, row.reason) =
                            (CheckStatus::Unknown, Some(CheckReason::Monitor));
                        failed = Some(e);
                    }
                }
                out.rows.push(row);
            }
            if let Some(e) = failed {
                tracing::warn!(edition = edition.name, error = %e, "an address database fails on an address");
            }
        }
        out.infos = infos.into_values().collect();
        Ok(out)
    }

    /// Keeps the addresses of a stored round (`Looked::known`).
    pub(crate) fn stored(&mut self, known: Vec<(CheckKind, Ipv6Addr)>) {
        for (kind, ip) in known {
            let file = match kind {
                CheckKind::Net => &mut self.asn,
                _ => &mut self.geo,
            };
            if let Some(edition) = file.as_mut().and_then(|f| f.edition.as_mut()) {
                edition.known.insert(ip);
            }
        }
    }

    /// The `vantage` and the `vantage_asn` of a round whose probe went out with `egress`, a public address; `None`:
    /// none is known. Both are empty when the vantage is turned off.
    pub(crate) fn vantage(&self, egress: Option<IpAddr>) -> (String, Option<u32>) {
        let cell = match &self.vantage {
            Vantage::Off => return (String::new(), None),
            Vantage::Cell(cell) => cell.clone(),
            Vantage::Auto => self
                .of(CheckKind::Geo, egress)
                .and_then(|found| place(&found))
                .map(|(lat, lon)| geohash(lat, lon, VANTAGE_CHARS))
                .unwrap_or_default(),
        };
        let asn = self.of(CheckKind::Net, egress);
        (cell, asn.and_then(|found| asn_of(&found)))
    }

    /// The editions that the last round read.
    pub(crate) fn editions(&self) -> Editions {
        let name = |kind| self.edition(kind).map(|e| e.name.clone());
        Editions {
            asn: name(CheckKind::Net),
            geo: name(CheckKind::Geo),
        }
    }

    fn edition(&self, kind: CheckKind) -> Option<&Edition> {
        let file = match kind {
            CheckKind::Net => &self.asn,
            _ => &self.geo,
        };
        file.as_ref()?.edition.as_ref()
    }

    fn of(&self, kind: CheckKind, ip: Option<IpAddr>) -> Option<Found<'_>> {
        let (found, _) = self.edition(kind)?.look_up(ip?).ok()??;
        Some(found)
    }
}

type Found<'a> = LookupResult<'a, Vec<u8>>;

impl File {
    /// Reads the file when it changed since the last read. A file that could not be read at all has no last read: its
    /// permissions can change and its time stay the same. One that is no database waits for its next change.
    async fn refresh(&mut self) {
        let (path, before) = (self.path.clone(), self.modified);
        // The time comes before the bytes: a file that is still written while it is read changes after this time.
        let read = move || {
            let modified = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .map_err(|e| (before, e.to_string()))?;
            if before == Some(modified) {
                return Ok(None);
            }
            match Reader::open_readfile(&path) {
                Ok(reader) => Ok(Some((modified, reader))),
                Err(e @ MaxMindDbError::Io(_)) => Err((before, e.to_string())),
                Err(e) => Err((Some(modified), e.to_string())),
            }
        };
        let read = tokio::task::spawn_blocking(read).await;
        match read.unwrap_or_else(|e| Err((before, e.to_string()))) {
            Ok(None) => {}
            Ok(Some((modified, reader))) => {
                (self.modified, self.failed) = (Some(modified), None);
                let name = edition(&reader);
                if let Some(edition) = self.edition.as_mut().filter(|e| e.name == name) {
                    edition.reader = reader;
                    return;
                }
                tracing::info!(path = %self.path.display(), edition = name, "an address database is read");
                self.edition = Some(Edition {
                    name,
                    reader,
                    known: HashSet::new(),
                });
            }
            Err((modified, error)) => {
                self.modified = modified;
                if self.failed.as_ref() != Some(&error) {
                    tracing::warn!(path = %self.path.display(), error, "an address database is not read");
                    self.failed = Some(error);
                }
            }
        }
    }
}

fn edition(reader: &Reader<Vec<u8>>) -> String {
    let of = reader.metadata();
    let day = calendar::date(of.build_epoch / 86_400);
    format!("{} {day}", of.database_type)
}

impl Edition {
    /// What the database says of `ip` and the prefix that holds it; `None` when it has no such prefix.
    fn look_up(&self, ip: IpAddr) -> Result<Option<(Found<'_>, String)>, MaxMindDbError> {
        if ip.is_ipv6() && self.reader.metadata().ip_version == 4 {
            return Ok(None);
        }
        let found = self.reader.lookup(ip)?;
        if !found.has_data() {
            return Ok(None);
        }
        let prefix = found.network()?.to_string();
        Ok(Some((found, prefix)))
    }
}

/// Puts the values of the check `kind` into `info`. A value that the database does not have, or has in another form,
/// stays empty.
fn fill(info: &mut IpInfoRow, kind: CheckKind, (found, prefix): (Found<'_>, String)) {
    if kind == CheckKind::Net {
        info.asn = asn_of(&found);
        info.as_org = value(&found, &["autonomous_system_organization"]).unwrap_or_default();
        info.prefix = prefix;
        return;
    }
    info.country = value::<String>(&found, &["country", "iso_code"])
        .and_then(|c| <[u8; 2]>::try_from(c.as_bytes()).ok())
        .filter(|c| c.iter().all(u8::is_ascii_uppercase));
    if let Some((lat, lon)) = place(&found) {
        // Float32 columns: about 1 m on the ground.
        #[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
        let (lat, lon) = (lat as f32, lon as f32);
        (info.lat, info.lon) = (Some(lat), Some(lon));
        info.accuracy_km = value(&found, &["location", "accuracy_radius"]);
    }
}

fn value<'a, T: Deserialize<'a>>(found: &Found<'a>, path: &[&str]) -> Option<T> {
    let path: Vec<PathElement<'_>> = path.iter().copied().map(PathElement::Key).collect();
    found.decode_path(&path).ok().flatten()
}

fn asn_of(found: &Found<'_>) -> Option<u32> {
    value(found, &["autonomous_system_number"])
}

/// The addresses of a database that `gives_places` reads: a city file has a place for almost each one.
const ADDRESSES_READ: usize = 1_000;

/// Whether the database at `path` has a place for one of its first addresses, as a city file has and a country file
/// does not; `None` when it cannot be read or is empty.
pub fn gives_places(path: &Path) -> Option<bool> {
    let reader = Reader::open_readfile(path).ok()?;
    let networks = reader.networks(WithinOptions::default()).ok()?;
    let mut places = networks
        .take(ADDRESSES_READ)
        .filter_map(Result::ok)
        .map(|found| place(&found).is_some())
        .peekable();
    places.peek()?;
    Some(places.any(|is_place| is_place))
}

/// The latitude and the longitude, when both are places on the globe.
fn place(found: &Found<'_>) -> Option<(f64, f64)> {
    let lat: f64 = value(found, &["location", "latitude"])?;
    let lon: f64 = value(found, &["location", "longitude"])?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

/// Each address that the `open` and the `dns` rows of `rows` hold, once, at its first check.
fn seen(rows: &[CheckRow]) -> Vec<Seen> {
    let mut rows: Vec<&CheckRow> = rows
        .iter()
        .filter(|r| matches!(r.kind, CheckKind::Open | CheckKind::Dns))
        .collect();
    rows.sort_by_key(|r| r.at_ms);
    let mut met = HashSet::new();
    let mut out = Vec::new();
    for r in rows {
        let reached = r.ip.filter(|_| r.kind == CheckKind::Open);
        let v4 = r.a.iter().map(std::net::Ipv4Addr::to_ipv6_mapped);
        for ip in reached.into_iter().chain(v4).chain(r.aaaa.iter().copied()) {
            if met.insert(ip) {
                out.push(Seen {
                    ip,
                    host: r.host,
                    at_ms: r.at_ms,
                });
            }
        }
    }
    out
}

/// The row of the check `kind`, which has no database, for each `dns` row of `rows` whose host has none.
fn no_database(kind: CheckKind, rows: &[CheckRow]) -> Vec<CheckRow> {
    let have: HashSet<u32> = rows
        .iter()
        .filter(|r| r.kind == kind)
        .map(|r| r.host)
        .collect();
    rows.iter()
        .filter(|r| r.kind == CheckKind::Dns && !have.contains(&r.host))
        .map(|r| {
            let mut row = CheckRow::new(kind, r.host, 0, r.at_ms, CheckStatus::Skip);
            (row.method, row.reason) = (METHOD, Some(CheckReason::NoDatabase));
            row
        })
        .collect()
}

/// The geohash of `chars` characters whose cell holds the place: base 32, 5 bits a character, the longitude first.
pub(crate) fn geohash(lat: f64, lon: f64, chars: usize) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";
    let mut cell = [(-180.0, 180.0, lon), (-90.0, 90.0, lat)];
    let mut out = String::with_capacity(chars);
    let mut axis = 0;
    for _ in 0..chars {
        let mut letter = 0;
        for _ in 0..5 {
            let (low, high, value) = &mut cell[axis];
            let middle = f64::midpoint(*low, *high);
            let upper = *value >= middle;
            *(if upper { low } else { high }) = middle;
            letter = letter * 2 + usize::from(upper);
            axis = 1 - axis;
        }
        out.push(char::from(ALPHABET[letter]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the geohash of a place, at each precision a prefix of the longer one, also at the ends of the globe.
    // Source of truth: the example of the geohash of Jutland, 57.64911 10.40744 (`u4pruydqqvj`), and the corners of the
    // base-32 grid.
    #[test]
    fn geohashes() {
        let whole = "u4pruydqqvj";
        for chars in 0..=whole.len() {
            assert_eq!(geohash(57.64911, 10.40744, chars), whole[..chars]);
        }
        assert_eq!(geohash(-90.0, -180.0, 2), "00");
        assert_eq!(geohash(90.0, 180.0, 2), "zz");
        assert_eq!(geohash(0.0, 0.0, 2), "s0");
    }
}
