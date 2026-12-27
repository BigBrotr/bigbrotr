//! What the publication of NIP-66 events reads and writes (docs/spec/nip66.md#own-events): the stored checks and
//! contents that a 30166 tells, whether collect runs, and the own events with their sends. The deliverer takes the
//! sends of every publication here, also of the events that maintain signs.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use serde::Deserialize;

use crate::census_reads::{reason, word};
use crate::coverage::unix_ms;
use crate::governor::ROW_FRESH;
use crate::pg::Again;
use crate::pg::rows::governor;
use crate::pg::rows::own_events::{self, OwnEvent, Publication, Send, Try};
use crate::pg::rows::relay_status;
use crate::writer::{COLLECT_METHOD, CertRow, CheckKind, CheckRow, DocRow, IpInfoRow, Verify};
use crate::{Error, Store, ch_error};

/// The check types that a 30166 tells: `net` and `geo` have no value of their own there but the `ip_info` rows.
const KINDS: [(&str, CheckKind); 9] = [
    ("open", CheckKind::Open),
    ("read", CheckKind::Read),
    ("write", CheckKind::Write),
    ("nip11", CheckKind::Nip11),
    ("http", CheckKind::Http),
    ("dns", CheckKind::Dns),
    ("ssl", CheckKind::Ssl),
    ("stored", CheckKind::Stored),
    ("retained", CheckKind::Retained),
];

/// The words of `checks.verify`; `''` is none.
const VERIFY: [(&str, Verify); 9] = [
    ("ok", Verify::Ok),
    ("expired", Verify::Expired),
    ("not-yet-valid", Verify::NotYetValid),
    ("hostname", Verify::Hostname),
    ("untrusted", Verify::Untrusted),
    ("self-signed", Verify::SelfSigned),
    ("incomplete-chain", Verify::IncompleteChain),
    ("revoked", Verify::Revoked),
    ("error", Verify::Error),
];

/// What the record holds of some relays and of their hosts.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The census rows, with the columns that a 30166 can tell.
    pub checks: Vec<CheckRow>,
    /// The document of the newest `nip11` row with one of each relay.
    pub docs: Vec<DocRow>,
    /// The certificates that `checks` names, without their DER.
    pub certs: Vec<CertRow>,
    /// What the given editions say of the addresses that an `open` reached.
    pub ip_info: Vec<IpInfoRow>,
}

impl Store {
    /// The `Facts` of `relays`, each given with its host: the checks since `from`, and the addresses in `editions` of
    /// the address databases.
    pub async fn published_facts(
        &self,
        relays: &[(RelayId, u32)],
        from: SystemTime,
        editions: &[&str],
    ) -> Result<Facts, Error> {
        if relays.is_empty() {
            return Ok(Facts::default());
        }
        let checks = self.published_checks(relays, from).await?;
        let mut newest: HashMap<u32, (i64, [u8; 32])> = HashMap::new();
        for c in checks.iter().filter(|c| c.kind == CheckKind::Nip11) {
            let had = newest.get(&c.relay).map(|(at, _)| *at);
            if let Some(doc) = c.doc.filter(|_| had < Some(c.at_ms)) {
                newest.insert(c.relay, (c.at_ms, doc));
            }
        }
        let docs: HashSet<[u8; 32]> = newest.into_values().map(|(_, doc)| doc).collect();
        let certs: HashSet<[u8; 32]> = checks.iter().filter_map(|c| c.cert).collect();
        let ips: HashSet<Ipv6Addr> = checks.iter().filter_map(|c| c.ip).collect();
        Ok(Facts {
            docs: self.documents_of(docs).await?,
            certs: self.certificates_of(certs).await?,
            ip_info: self.addresses_of(ips, editions).await?,
            checks,
        })
    }

    async fn published_checks(
        &self,
        relays: &[(RelayId, u32)],
        from: SystemTime,
    ) -> Result<Vec<CheckRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            kind: String,
            host: u32,
            relay: u32,
            at_ms: i64,
            port: u16,
            round: u32,
            method: u8,
            status_word: String,
            reason_word: String,
            asked: String,
            http_status: Option<u16>,
            ms: Option<u32>,
            ip: Option<[u8; 16]>,
            auth: u8,
            events: Option<u32>,
            doc: Option<[u8; 32]>,
            server_text: Option<String>,
            ipv4: Vec<u32>,
            aaaa: Vec<[u8; 16]>,
            cname: Option<String>,
            cert: Option<[u8; 32]>,
            verify_word: String,
            tls: Option<String>,
            probe_age_s: Option<u32>,
        }
        let at = "read the checks of the relays to publish";
        let hosts: HashSet<u32> = relays.iter().map(|(_, host)| *host).collect();
        let mut keys: Vec<String> = relays
            .iter()
            .map(|(relay, host)| format!("({host}, {})", relay.0))
            .collect();
        keys.extend(hosts.iter().map(|host| format!("({host}, 0)")));
        let kinds: Vec<String> = KINDS.iter().map(|(name, _)| format!("'{name}'")).collect();
        let rows: Vec<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT toString(type) AS kind, host, relay, toUnixTimestamp64Milli(at) AS at_ms, port, round, method, \
                   toString(status) AS status_word, toString(reason) AS reason_word, \
                   if(reason = 'pow', reason_text, '') AS asked, http_status, ms, ip, \
                   auth_challenge AS auth, events, doc, CAST(server AS Nullable(String)) AS server_text, \
                   arrayMap(x -> toUInt32(x), a) AS ipv4, aaaa, cname, cert, toString(verify) AS verify_word, \
                   CAST(tls_version AS Nullable(String)) AS tls, probe_age_s \
                 FROM checks \
                 WHERE type IN ({}) AND (host, relay) IN ({}) AND method < ? AND at >= fromUnixTimestamp64Milli(?) \
                 ORDER BY at, type, host, relay, port",
                kinds.join(", "),
                keys.join(", ")
            ))
            .bind(COLLECT_METHOD)
            .bind(unix_ms(from))
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        rows.into_iter()
            .map(|r| {
                let unknown = |what: &str| {
                    let text = format!("{what} is no word of its column");
                    ch_error(at)(clickhouse::error::Error::Custom(text))
                };
                let kind = KINDS.iter().find(|(name, _)| *name == r.kind);
                let (_, kind) = kind.ok_or_else(|| unknown(&r.kind))?;
                let verify = match r.verify_word.as_str() {
                    "" => None,
                    of => {
                        let found = VERIFY.iter().find(|(name, _)| *name == of);
                        Some(found.ok_or_else(|| unknown(of))?.1)
                    }
                };
                let status = word(&r.status_word, at)?;
                Ok(CheckRow {
                    port: r.port,
                    round: r.round,
                    method: r.method,
                    reason: reason(&r.reason_word, at)?,
                    reason_text: r.asked,
                    http_status: r.http_status,
                    ms: r.ms,
                    ip: r.ip.map(Ipv6Addr::from),
                    auth_challenge: r.auth == 1,
                    events: r.events,
                    doc: r.doc,
                    server: r.server_text,
                    a: r.ipv4.into_iter().map(Ipv4Addr::from).collect(),
                    aaaa: r.aaaa.into_iter().map(Ipv6Addr::from).collect(),
                    cname: r.cname,
                    cert: r.cert,
                    verify,
                    tls_version: r.tls,
                    probe_age_s: r.probe_age_s,
                    ..CheckRow::new(*kind, r.host, r.relay, r.at_ms, status)
                })
            })
            .collect()
    }

    async fn documents_of(&self, docs: HashSet<[u8; 32]>) -> Result<Vec<DocRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            sha256: [u8; 32],
            body: String,
            first_at_ms: i64,
            facts: String,
            rule_version: u8,
        }
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT sha256, body, toUnixTimestamp64Milli(first_at) AS first_at_ms, facts, rule_version \
                 FROM docs FINAL WHERE sha256 IN ({})",
                hashes(docs)
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the documents to publish"))?;
        Ok(rows
            .into_iter()
            .map(|r| DocRow {
                sha256: r.sha256,
                body: r.body,
                first_at_ms: r.first_at_ms,
                facts: r.facts,
                rule_version: r.rule_version,
            })
            .collect())
    }

    async fn certificates_of(&self, certs: HashSet<[u8; 32]>) -> Result<Vec<CertRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            fingerprint: [u8; 32],
            subject_cn: String,
            san: Vec<String>,
            organization: String,
            issuer_cn: String,
            not_before: u32,
            not_after: u32,
            key: String,
        }
        if certs.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT fingerprint, subject_cn, san, CAST(issuer_org AS String) AS organization, issuer_cn, not_before, \
                   not_after, CAST(key_type AS String) AS key FROM certs FINAL WHERE fingerprint IN ({})",
                hashes(certs)
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the certificates to publish"))?;
        Ok(rows
            .into_iter()
            .map(|r| CertRow {
                fingerprint: r.fingerprint,
                der: Vec::new(),
                subject_cn: r.subject_cn,
                san: r.san,
                issuer_org: r.organization,
                issuer_cn: r.issuer_cn,
                not_before: r.not_before,
                not_after: r.not_after,
                key_type: r.key,
            })
            .collect())
    }

    async fn addresses_of(
        &self,
        ips: HashSet<Ipv6Addr>,
        editions: &[&str],
    ) -> Result<Vec<IpInfoRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            ip: [u8; 16],
            of_edition: String,
            asn: Option<u32>,
            organization: String,
            prefix: String,
            country_code: String,
            lat: Option<f32>,
            lon: Option<f32>,
            accuracy_km: Option<u16>,
            provider: String,
        }
        if ips.is_empty() || editions.is_empty() {
            return Ok(Vec::new());
        }
        let ips: Vec<String> = ips.iter().map(|ip| format!("toIPv6('{ip}')")).collect();
        let rows: Vec<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT ip, CAST(edition AS String) AS of_edition, asn, CAST(as_org AS String) AS organization, prefix, \
                   toStringCutToZero(country) AS country_code, lat, lon, accuracy_km, CAST(cdn AS String) AS provider \
                 FROM ip_info FINAL WHERE ip IN ({}) AND edition IN ?",
                ips.join(", ")
            ))
            .bind(editions)
            .fetch_all()
            .await
            .map_err(ch_error("read the addresses to publish"))?;
        Ok(rows
            .into_iter()
            .map(|r| IpInfoRow {
                ip: Ipv6Addr::from(r.ip),
                edition: r.of_edition,
                asn: r.asn,
                as_org: r.organization,
                prefix: r.prefix,
                country: r.country_code.as_bytes().try_into().ok(),
                lat: r.lat,
                lon: r.lon,
                accuracy_km: r.accuracy_km,
                cdn: r.provider,
            })
            .collect())
    }

    /// Whether collect runs at `now`: its part of the `governor` row is fresh (docs/spec/flow.md#governor). A collect
    /// that stopped leaves its last socket states in the rows.
    pub async fn collect_runs(&self, now: SystemTime) -> Result<bool, Error> {
        let row = self.postgres_run(Again::Always, governor::read).await?;
        let ticked = row.and_then(|r| r.stages.get("collect")?.get("at_ms")?.as_i64());
        let fresh = i64::try_from(ROW_FRESH.as_millis()).unwrap_or(i64::MAX);
        Ok(ticked.is_some_and(|at| unix_ms(now).saturating_sub(at) <= fresh))
    }

    /// The relays whose row says that collect holds a live socket to them. A collect that stopped leaves its last
    /// states there: `collect_runs`.
    pub async fn connected_relays(&self) -> Result<HashSet<RelayId>, Error> {
        self.postgres_run(Again::Always, relay_status::connected)
            .await
    }

    /// `own_events::put`: `e` takes its address, with its sends to `relays`.
    pub async fn put_own_event(&self, e: &OwnEvent, relays: &[String]) -> Result<bool, Error> {
        self.postgres_run(Again::Always, |pg| own_events::put(pg, e, relays))
            .await
    }

    /// `own_events::read`: the event of an address of `pubkey`.
    pub async fn own_event(
        &self,
        pubkey: &[u8; 32],
        addr: &str,
    ) -> Result<Option<OwnEvent>, Error> {
        self.postgres_run(Again::Always, |pg| own_events::read(pg, pubkey, addr))
            .await
    }

    /// `own_events::times`: the `created_at` of each event of `kind` of `pubkey`, by address.
    pub async fn own_event_times(
        &self,
        pubkey: &[u8; 32],
        kind: i32,
    ) -> Result<HashMap<String, i64>, Error> {
        let times = self.postgres_run(Again::Always, |pg| own_events::times(pg, pubkey, kind));
        Ok(times.await?.into_iter().collect())
    }

    /// `own_events::send_to`: the sends of the event `id` to those of `relays` that have none.
    pub async fn send_own_event(&self, id: &[u8; 32], relays: &[String]) -> Result<u64, Error> {
        self.postgres_run(Again::Always, |pg| own_events::send_to(pg, id, relays))
            .await
    }

    /// `own_events::expire`: removes the events of `kind` made before `before`.
    pub async fn expire_own_events(&self, kind: i32, before: i64) -> Result<u64, Error> {
        self.postgres_run(Again::Always, |pg| own_events::expire(pg, kind, before))
            .await
    }

    /// `own_events::forget_ended` for NIP-85: removes the last events of the views that ended, once they went out.
    pub async fn forget_ended_views(&self, now: SystemTime) -> Result<u64, Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::forget_ended(pg, Publication::Nip85, now)
        })
        .await
    }

    /// `own_events::route`: the events of `publication` go to `relays` and to no other one.
    pub async fn route_own_events(
        &self,
        publication: Publication,
        relays: &[String],
    ) -> Result<(u64, u64), Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::route(pg, publication, relays)
        })
        .await
    }

    /// `own_events::due`: the sends to `relay_url` that are due at `now`.
    pub async fn due_sends(
        &self,
        now: SystemTime,
        relay_url: &str,
        publication: Publication,
        limit: i64,
    ) -> Result<Vec<Send>, Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::due(pg, now, relay_url, publication, limit)
        })
        .await
    }

    /// `own_events::keep_keys`: removes the events of `publication` that another key than `pubkeys` signed.
    pub async fn keep_own_keys(
        &self,
        publication: Publication,
        pubkeys: &[[u8; 32]],
    ) -> Result<u64, Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::keep_keys(pg, publication, pubkeys)
        })
        .await
    }

    /// `own_events::tried`: the answer to one try of a send.
    pub async fn tried_send(
        &self,
        id: &[u8; 32],
        relay_url: &str,
        answer: &str,
        outcome: Try,
    ) -> Result<bool, Error> {
        self.postgres_run(Again::Unless, |pg| {
            own_events::tried(pg, id, relay_url, answer, outcome)
        })
        .await
    }
}

/// The list of a `sha256 IN` of `hashes`.
fn hashes(hashes: HashSet<[u8; 32]>) -> String {
    let hashes: Vec<String> = hashes
        .iter()
        .map(|h| format!("unhex('{}')", hex::encode(h)))
        .collect();
    hashes.join(", ")
}
