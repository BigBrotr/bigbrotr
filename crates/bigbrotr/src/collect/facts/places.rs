//! Whose network an address is in, and in which country: from the two files in the MaxMind DB format that the user names.
//! A lookup reaches nothing, so the address can be any. A file is read again when it changes; one that cannot be read is
//! said once, and what was read before stays.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use bigbrotr_core::relay_fact::FactName;
use maxminddb::{LookupResult, PathElement};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) struct Places {
    networks: File,
    countries: File,
}

type Reader = maxminddb::Reader<Vec<u8>>;

struct File {
    path: Option<PathBuf>,
    /// `None`: not read yet.
    last: Mutex<Option<Read>>,
}

#[derive(Clone)]
struct Read {
    /// When the file was written, as far as that is known.
    written: Option<SystemTime>,
    reader: Option<Arc<Reader>>,
}

impl Places {
    /// The file of the networks and that of the countries; `None` without one.
    pub(crate) fn new(networks: Option<PathBuf>, countries: Option<PathBuf>) -> Places {
        let file = |path| File {
            path,
            last: Mutex::new(None),
        };
        Places {
            networks: file(networks),
            countries: file(countries),
        }
    }

    /// Whether the user named a file of the networks, and one of the countries.
    pub(in crate::collect) fn has(&self) -> (bool, bool) {
        (self.networks.path.is_some(), self.countries.path.is_some())
    }

    /// The network and the country of `ip`, which is in a range of `cdn`: no country then, as it is that of the CDN. It
    /// reads files.
    pub(in crate::collect) fn of(&self, ip: IpAddr, cdn: Option<&str>) -> Vec<(FactName, Value)> {
        let network = self.networks.reader().and_then(|r| network(&r, ip));
        let mut out = Vec::new();
        if network.is_some() || cdn.is_some() {
            let (asn, company, prefix) = network.unwrap_or_default();
            let value = json!({"asn": asn, "company": company, "prefix": prefix, "cdn": cdn});
            out.push((FactName::Network, value));
        }
        if cdn.is_none() {
            let country = self.countries.reader().and_then(|r| country(&r, ip));
            out.extend(country.map(|value| (FactName::Country, value)));
        }
        out
    }
}

impl File {
    fn reader(&self) -> Option<Arc<Reader>> {
        let path = self.path.as_ref()?;
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        // The time comes before the bytes: a file that is still written while it is read has another time after.
        let written = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if last.as_ref().is_none_or(|read| read.written != written) {
            let before = last.take().and_then(|read| read.reader);
            let reader = match Reader::open_readfile(path) {
                Ok(reader) => Some(Arc::new(reader)),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "a file of networks or countries is not read");
                    before
                }
            };
            *last = Some(Read { written, reader });
        }
        last.as_ref()?.reader.clone()
    }
}

type Found<'a> = LookupResult<'a, Vec<u8>>;

/// What `reader` says of `ip`; `None` when it says nothing.
fn found(reader: &Reader, ip: IpAddr) -> Option<Found<'_>> {
    if ip.is_ipv6() && reader.metadata().ip_version == 4 {
        return None;
    }
    reader.lookup(ip).ok().filter(LookupResult::has_data)
}

fn at<'a, T: Deserialize<'a>>(found: &Found<'a>, path: &[&str]) -> Option<T> {
    let path: Vec<PathElement<'_>> = path.iter().copied().map(PathElement::Key).collect();
    found.decode_path(&path).ok().flatten()
}

type Network = (Option<u32>, Option<String>, Option<String>);

/// The AS number, the company and the prefix that holds `ip`.
fn network(reader: &Reader, ip: IpAddr) -> Option<Network> {
    let found = found(reader, ip)?;
    Some((
        at(&found, &["autonomous_system_number"]),
        at(&found, &["autonomous_system_organization"]),
        found.network().ok().map(|n| n.to_string()),
    ))
}

fn country(reader: &Reader, ip: IpAddr) -> Option<Value> {
    let found = found(reader, ip)?;
    let country = at::<String>(&found, &["country", "iso_code"])
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()))?;
    let lat = at::<f64>(&found, &["location", "latitude"]).filter(|l| l.abs() <= 90.0);
    let lon = at::<f64>(&found, &["location", "longitude"]).filter(|l| l.abs() <= 180.0);
    let (lat, lon) = lat.zip(lon).unzip();
    let accuracy_km = at::<u16>(&found, &["location", "accuracy_radius"]);
    Some(json!({"country": country, "lat": lat, "lon": lon, "accuracy_km": accuracy_km}))
}
