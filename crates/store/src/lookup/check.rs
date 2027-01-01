//! The `checks` rows of one relay as the documents show them (docs/spec/api.md#res-relay): an item of the checks page,
//! and the entries of `latest`. A row is read with the `certs` row (`ssl`) or the `ip_info` row (`net`, `geo`) that it
//! names; `Check::item` is the one mapping from a row to its facts, and an entry of `latest` is made from an item.

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv6Addr;

use bigbrotr_core::doc::{
    CheckItem, CheckStatus, CheckType, DnsCheck, GeoCheck, HttpCheck, Latest, NetCheck, Nip11Check,
    OpenCheck, Phases, ProbeCheck, ReadCheck, SslCheck, WriteProbe,
};
use serde::Deserialize;

use super::evidence::Stated;
use super::{LookupError, Reads};
use crate::census_reads::word;
use crate::writer::{
    COLLECT_METHOD, CertRow, CheckKind, CheckRow, DocRow, Family, IpInfoRow, Verify, reason,
};
use crate::{Error, ch_error};

/// One `checks` row of any type and what `certs` and `ip_info` say of it, the enums as their words.
#[derive(Clone, Debug, PartialEq, clickhouse::Row, Deserialize)]
pub(super) struct Check {
    pub(super) kind: String,
    pub(super) at_ms: i64,
    pub(super) written_by: u8,
    pub(super) monitor: u16,
    /// IPv6, an IPv4 address mapped.
    pub(super) ip: Option<[u8; 16]>,
    round: u32,
    status: String,
    reason: String,
    reason_text: String,
    http_status: Option<u16>,
    ms: Option<u32>,
    dns_ms: Option<u32>,
    tcp_ms: Option<u32>,
    tls_ms: Option<u32>,
    upgrade_ms: Option<u32>,
    family: Option<String>,
    tcp_v4: String,
    tcp_v6: String,
    cdn: String,
    events: Option<u32>,
    server: Option<String>,
    a: Vec<String>,
    aaaa: Vec<String>,
    verify: String,
    probe_event: Option<String>,
    probe_age_s: Option<u32>,
    conformance: Vec<String>,
    rule_version: u8,
    /// The document that a `nip11` row fetched.
    pub(super) doc: Option<[u8; 32]>,
    /// 1 when `certs` holds the certificate of the row.
    certified: u8,
    not_after_ms: i64,
    issuer: String,
    /// 1 when `ip_info` holds the address of the row in the edition of the row.
    placed: u8,
    asn: Option<u32>,
    as_org: String,
    prefix: String,
    country: String,
    /// The provider when the address is in the CDN ranges, else empty.
    edge: String,
}

const AT: &str = "read the checks of a relay";

/// The statement that reads the rows of `FROM checks {rows}` as `Check`s, newest first, the rows of one instant by type,
/// method, monitor and address. A certificate with no organisation in its issuer names the issuer by its common name.
pub(super) fn select(rows: &str) -> String {
    format!(
        "SELECT c.* EXCEPT (cert, ip_edition), t.certified, t.not_after_ms, t.issuer, p.placed, p.asn, p.as_org, p.prefix, p.country, p.edge \
         FROM (SELECT toString(type) AS kind, toUnixTimestamp64Milli(at) AS at_ms, written_by, monitor, ip, round, \
                 toString(status) AS status, toString(reason) AS reason, CAST(reason_text AS String) AS reason_text, \
                 http_status, ms, dns_ms, tcp_ms, tls_ms, upgrade_ms, toString(family) AS family, \
                 toString(tcp_v4) AS tcp_v4, toString(tcp_v6) AS tcp_v6, CAST(cdn AS String) AS cdn, events, \
                 CAST(server AS Nullable(String)) AS server, arrayMap(x -> toString(x), a) AS a, \
                 arrayMap(x -> toString(x), aaaa) AS aaaa, toString(verify) AS verify, \
                 lower(hex(probe_event)) AS probe_event, probe_age_s, \
                 arrayMap(x -> CAST(x AS String), conformance) AS conformance, rule_version, doc, cert, \
                 CAST(ip_edition AS Nullable(String)) AS ip_edition \
               FROM checks {rows}) AS c \
         LEFT JOIN (SELECT fingerprint, 1 AS certified, toInt64(toUnixTimestamp(not_after)) * 1000 AS not_after_ms, \
                      if(issuer_org = '', issuer_cn, CAST(issuer_org AS String)) AS issuer FROM certs FINAL) AS t \
           ON c.cert = t.fingerprint \
         LEFT JOIN (SELECT ip AS address, CAST(edition AS String) AS edition, 1 AS placed, asn, \
                      CAST(as_org AS String) AS as_org, prefix, toStringCutToZero(country) AS country, \
                      CAST(cdn AS String) AS edge FROM ip_info FINAL) AS p \
           ON c.ip = p.address AND c.ip_edition = p.edition \
         ORDER BY at_ms DESC, kind, written_by, monitor, {ADDRESS}"
    )
}

/// The address of a row as its place in the order of a page: a row with none comes first.
pub(super) const ADDRESS: &str = "ifNull(ip, toIPv6('::'))";

/// The latest result of each check type of the relay `relay` on `host`, whose URL has the port `port`
/// (docs/spec/census.md#reading): the newest census row of the type that ran (a `skip` did not run), of the relay, of
/// its host (`dns`), of its host and port (`ssl`), and of the address that its newest `open` reached (`net`, `geo`).
pub(super) async fn latest(
    reads: &Reads<'_>,
    (relay, host): (u32, u32),
    port: u16,
) -> Result<Latest, LookupError> {
    let ran = format!("host = {host} AND written_by < {COLLECT_METHOD} AND status != 'skip'");
    let rows: Vec<Check> = reads
        .query(&select(&format!(
            "WHERE {ran} AND (\
               (type IN ('open', 'read', 'write', 'stored', 'retained', 'nip11', 'http') AND relay_url_id = {relay}) \
               OR (type = 'dns' AND relay_url_id = 0) \
               OR (type = 'ssl' AND relay_url_id = 0 AND port = {port}) \
               OR (type IN ('net', 'geo') AND relay_url_id = 0 AND ip = \
                     (SELECT ip FROM checks WHERE type = 'open' AND relay_url_id = {relay} AND {ran} AND ip IS NOT NULL \
                      ORDER BY at DESC LIMIT 1))) \
             ORDER BY at DESC LIMIT 1 BY type"
        )))
        .fetch_all()
        .await
        .map_err(ch_error(AT))?;
    let stated = stated(reads, &rows).await?;
    let mut out = Latest::default();
    let mut write = WriteProbe::default();
    for row in &rows {
        let i = row.item(&stated)?;
        match i.kind {
            CheckType::Open => out.open = Some(row.open(i)),
            CheckType::Read => out.read = Some(read(i)),
            CheckType::Write => write.accepted = Some(probe(i)),
            CheckType::Stored => write.stored = Some(probe(i)),
            CheckType::Retained => write.retained = Some(probe(i)),
            CheckType::Nip11 => out.nip11 = Some(nip11(i)),
            CheckType::Http => out.http = Some(http(i)),
            CheckType::Dns => out.dns = Some(dns(i)),
            CheckType::Ssl => out.ssl = Some(ssl(i)),
            CheckType::Net => out.net = Some(net(i)),
            CheckType::Geo => out.geo = Some(geo(i)),
        }
    }
    out.write = (write != WriteProbe::default()).then_some(write);
    Ok(out)
}

/// The facts of one NIP-11 document.
#[derive(clickhouse::Row, Deserialize)]
struct Document {
    sha256: [u8; 32],
    facts: String,
}

/// What the documents of `rows` state, by document. No statement for rows with none.
pub(super) async fn stated(
    reads: &Reads<'_>,
    rows: &[Check],
) -> Result<HashMap<[u8; 32], Stated>, LookupError> {
    let docs: BTreeSet<[u8; 32]> = rows.iter().filter_map(|c| c.doc).collect();
    if docs.is_empty() {
        return Ok(HashMap::new());
    }
    let docs: Vec<String> = docs
        .iter()
        .map(|d| format!("unhex('{}')", hex::encode(d)))
        .collect();
    let rows: Vec<Document> = reads
        .query(&format!(
            "SELECT sha256, facts FROM docs FINAL WHERE sha256 IN ({})",
            docs.join(", ")
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the facts of the documents"))?;
    let stated = rows
        .into_iter()
        .map(|d| Ok((d.sha256, Stated::read(&d.facts)?)));
    stated.collect()
}

impl Check {
    /// The row that a round would store, as `select` reads it.
    fn of(row: &CheckRow, cert: Option<&CertRow>, place: Option<&IpInfoRow>) -> Check {
        let kind = match row.kind {
            CheckKind::Open => "open",
            CheckKind::Read => "read",
            CheckKind::Write => "write",
            CheckKind::Nip11 => "nip11",
            CheckKind::Http => "http",
            CheckKind::Dns => "dns",
            CheckKind::Ssl => "ssl",
            CheckKind::Net => "net",
            CheckKind::Geo => "geo",
            CheckKind::Stored => "stored",
            CheckKind::Retained => "retained",
            CheckKind::Live => "live",
        };
        let status = match row.status {
            CheckStatus::Ok => "ok",
            CheckStatus::Fail => "fail",
            CheckStatus::Skip => "skip",
            CheckStatus::Unknown => "unknown",
        };
        let family = row.family.map(|f| match f {
            Family::V4 => "v4".to_owned(),
            Family::V6 => "v6".to_owned(),
        });
        let organisation = |c: &CertRow| match c.issuer_org.is_empty() {
            true => c.issuer_cn.clone(),
            false => c.issuer_org.clone(),
        };
        let of_place =
            |text: fn(&IpInfoRow) -> &String| place.map(text).cloned().unwrap_or_default();
        Check {
            kind: kind.to_owned(),
            at_ms: row.at_ms,
            written_by: row.method,
            monitor: row.monitor,
            ip: row.ip.map(|ip| ip.octets()),
            round: row.round,
            status: status.to_owned(),
            reason: row.reason.map_or("", |r| reason(r).1).to_owned(),
            reason_text: row.reason_text.clone(),
            http_status: row.http_status,
            ms: row.ms,
            dns_ms: row.dns_ms,
            tcp_ms: row.tcp_ms,
            tls_ms: row.tls_ms,
            upgrade_ms: row.upgrade_ms,
            family,
            // only `latest.open` has the outcome of each family
            tcp_v4: String::new(),
            tcp_v6: String::new(),
            cdn: row.cdn.clone(),
            events: row.events,
            server: row.server.clone(),
            a: row.a.iter().map(ToString::to_string).collect(),
            aaaa: row.aaaa.iter().map(ToString::to_string).collect(),
            verify: row.verify.map_or("", Verify::as_str).to_owned(),
            probe_event: row.probe_event.map(hex::encode),
            probe_age_s: row.probe_age_s,
            conformance: row.conformance.clone(),
            rule_version: row.rule_version,
            doc: row.doc,
            certified: u8::from(cert.is_some()),
            not_after_ms: cert.map_or(0, |c| i64::from(c.not_after) * 1_000),
            issuer: cert.map(organisation).unwrap_or_default(),
            placed: u8::from(place.is_some()),
            asn: place.and_then(|p| p.asn),
            as_org: of_place(|p| &p.as_org),
            prefix: of_place(|p| &p.prefix),
            country: place
                .and_then(|p| p.country)
                .map(|c| c.iter().map(|b| char::from(*b)).collect())
                .unwrap_or_default(),
            edge: of_place(|p| &p.cdn),
        }
    }

    /// The item of the checks page: the fields of its check type, null on a row of another type. What `certs`,
    /// `ip_info` or `docs` (`stated`) would say is null while they do not hold the row.
    pub(super) fn item(&self, stated: &HashMap<[u8; 32], Stated>) -> Result<CheckItem, Error> {
        let kind: CheckType = word(&self.kind, AT)?;
        let of = |k: CheckType| kind == k;
        let (open, net, geo) = (of(CheckType::Open), of(CheckType::Net), of(CheckType::Geo));
        let (nip11, http, dns, ssl) = (
            of(CheckType::Nip11),
            of(CheckType::Http),
            of(CheckType::Dns),
            of(CheckType::Ssl),
        );
        let probe = matches!(
            kind,
            CheckType::Write | CheckType::Stored | CheckType::Retained
        );
        let stated = self.doc.filter(|_| nip11).and_then(|d| stated.get(&d));
        let certified = ssl && self.certified == 1;
        let placed = self.placed == 1;
        Ok(CheckItem {
            kind,
            round: self.round,
            status: word(&self.status, AT)?,
            reason: given(true, &self.reason),
            reason_text: given(true, &self.reason_text),
            ms: self.ms.map(u64::from),
            family: self.family.clone().filter(|_| open),
            ip: self.ip.filter(|_| open || net || geo).map(ip_text),
            cdn: given(open, &self.cdn).or_else(|| given(geo && placed, &self.edge)),
            phases_ms: open.then(|| self.phases()),
            events: self.events.filter(|_| of(CheckType::Read)),
            probe_event: self.probe_event.clone().filter(|_| probe),
            probe_age_s: self.probe_age_s.filter(|_| probe),
            software: stated.and_then(|s| s.software.clone()),
            version: stated.and_then(|s| s.version.clone()),
            declared_nips: stated.and_then(|s| s.declared_nips.clone()),
            limitation: stated.and_then(|s| s.limitation),
            retention: stated.and_then(|s| s.retention.clone()),
            conformance_errors: nip11.then(|| self.conformance.clone()),
            rule_version: nip11.then_some(u32::from(self.rule_version)),
            http_status: self.http_status.filter(|_| http),
            server: self.server.clone().filter(|_| http),
            a: dns.then(|| self.a.clone()),
            aaaa: dns.then(|| self.aaaa.clone()),
            verify: given(ssl, &self.verify),
            not_after_ms: certified.then_some(self.not_after_ms),
            issuer: given(certified, &self.issuer),
            asn: self.asn.filter(|_| net && placed),
            as_org: given(net && placed, &self.as_org),
            prefix: given(net && placed, &self.prefix),
            edge: (net && placed).then_some(!self.edge.is_empty()),
            // the place of an address in the CDN ranges is that of the edge, not of the relay
            country: given(geo && placed && self.edge.is_empty(), &self.country),
            at_ms: self.at_ms,
        })
    }

    /// The `latest.open` of the row and its item `i`: only here the TCP outcome of each family.
    fn open(&self, i: CheckItem) -> OpenCheck {
        OpenCheck {
            at_ms: i.at_ms,
            status: i.status,
            reason: i.reason,
            reason_text: i.reason_text,
            ms: i.ms,
            family: i.family,
            ip: i.ip,
            cdn: i.cdn,
            phases_ms: self.phases(),
            tcp_v4: given(true, &self.tcp_v4),
            tcp_v6: given(true, &self.tcp_v6),
        }
    }

    /// A phase not reached is null, never 0.
    fn phases(&self) -> Phases {
        Phases {
            dns: self.dns_ms.map(u64::from),
            tcp: self.tcp_ms.map(u64::from),
            tls: self.tls_ms.map(u64::from),
            upgrade: self.upgrade_ms.map(u64::from),
        }
    }
}

/// The items of `rows`, the checks of one relay that no round stores (`relay check`), in their order, with the documents,
/// the certificates and the places that they name.
pub fn by_hand(
    rows: &[CheckRow],
    (docs, certs, infos): (&[DocRow], &[CertRow], &[IpInfoRow]),
) -> Result<Vec<CheckItem>, LookupError> {
    let stated = docs
        .iter()
        .map(|d| Ok((d.sha256, Stated::read(&d.facts)?)))
        .collect::<Result<HashMap<_, _>, LookupError>>()?;
    let item = |row: &CheckRow| {
        let cert = certs.iter().find(|c| Some(c.fingerprint) == row.cert);
        let place = infos
            .iter()
            .find(|p| Some(p.ip) == row.ip && Some(&p.edition) == row.ip_edition.as_ref());
        Ok(Check::of(row, cert, place).item(&stated)?)
    };
    rows.iter().map(item).collect()
}

/// `text` when the check type has the field and the row a value.
fn given(has: bool, text: &str) -> Option<String> {
    (has && !text.is_empty()).then(|| text.to_owned())
}

/// An address as the documents write it: an IPv4 address in its own form.
fn ip_text(bytes: [u8; 16]) -> String {
    let v6 = Ipv6Addr::from(bytes);
    v6.to_ipv4_mapped()
        .map_or_else(|| v6.to_string(), |v4| v4.to_string())
}

fn read(i: CheckItem) -> ReadCheck {
    ReadCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        ms: i.ms,
        events: i.events,
    }
}

fn probe(i: CheckItem) -> ProbeCheck {
    ProbeCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        ms: i.ms,
        probe_event: i.probe_event,
        probe_age_s: i.probe_age_s,
    }
}

fn nip11(i: CheckItem) -> Nip11Check {
    Nip11Check {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        software: i.software,
        version: i.version,
        declared_nips: i.declared_nips,
        limitation: i.limitation,
        retention: i.retention,
        conformance_errors: i.conformance_errors.unwrap_or_default(),
        rule_version: i.rule_version.unwrap_or_default(),
    }
}

fn http(i: CheckItem) -> HttpCheck {
    HttpCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        http_status: i.http_status,
        server: i.server,
    }
}

fn dns(i: CheckItem) -> DnsCheck {
    DnsCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        a: i.a.unwrap_or_default(),
        aaaa: i.aaaa.unwrap_or_default(),
    }
}

fn ssl(i: CheckItem) -> SslCheck {
    SslCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        verify: i.verify,
        not_after_ms: i.not_after_ms,
        issuer: i.issuer,
    }
}

fn net(i: CheckItem) -> NetCheck {
    NetCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        ip: i.ip,
        asn: i.asn,
        as_org: i.as_org,
        prefix: i.prefix,
        edge: i.edge,
    }
}

fn geo(i: CheckItem) -> GeoCheck {
    GeoCheck {
        at_ms: i.at_ms,
        status: i.status,
        reason: i.reason,
        reason_text: i.reason_text,
        ip: i.ip,
        country: i.country,
        cdn: i.cdn,
    }
}
