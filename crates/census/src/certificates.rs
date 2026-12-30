//! The certificates of the `ssl` checks (docs/spec/census.md#checks, row `ssl`; #check-result, "Content-addressed
//! documents"): the `certs` row of a leaf, once per fingerprint, and the `verify` word of a handshake. Pure.
//!
//! A certificate is bytes of the server. The TLS library bounds the message that carries it, `x509-cert` reads it, and
//! nothing of it is logged.

use std::net::IpAddr;

use bigbrotr_core::{Digest, Sha256};
use bigbrotr_net::ssl::{Chain, Presented};
use bigbrotr_store::writer::{CertRow, Verify};
use x509_cert::Certificate;
use x509_cert::der::Decode;
use x509_cert::der::asn1::ObjectIdentifier;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::{DirectoryString, GeneralName};
use x509_cert::spki::SubjectPublicKeyInfoOwned;
use x509_cert::time::Time;

const RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const EC: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const P521: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.35");

/// The `certs` row of the leaf of `presented`, and the `verify` word of its handshake.
pub fn read(presented: &Presented) -> (CertRow, Verify) {
    let mut row = CertRow {
        fingerprint: Sha256::digest(&presented.leaf).into(),
        der: presented.leaf.clone(),
        subject_cn: String::new(),
        san: Vec::new(),
        issuer_org: String::new(),
        issuer_cn: String::new(),
        not_before: 0,
        not_after: 0,
        key_type: String::new(),
    };
    let mut own = false;
    if let Ok(cert) = Certificate::from_der(&presented.leaf) {
        let cert = cert.tbs_certificate();
        own = cert.issuer() == cert.subject();
        row.subject_cn = text(cert.subject().common_name());
        row.issuer_org = text(cert.issuer().organization());
        row.issuer_cn = text(cert.issuer().common_name());
        row.san = names(cert.get_extension::<SubjectAltName>());
        row.not_before = seconds(cert.validity().not_before);
        row.not_after = seconds(cert.validity().not_after);
        row.key_type = key_type(cert.subject_public_key_info());
    }
    (row, verify(presented.chain, own, presented.others))
}

/// The bytes that `row` holds: a leaf of 64 KiB, the most that the TLS library takes, with short names takes some 0.7 MB.
pub(crate) fn bytes(row: &CertRow) -> usize {
    let texts = [&row.subject_cn, &row.issuer_org, &row.issuer_cn];
    let texts = texts.map(String::len).iter().sum::<usize>();
    // Each name has a place in the list and one of its own, of at least 32 bytes.
    let names = row
        .san
        .iter()
        .map(|n| size_of::<String>() + n.len().max(32));
    row.der.len() + texts + names.sum::<usize>()
}

/// The `verify` word of `chain`, for a leaf that is its `own` issuer or not and that came with `others` certificates.
/// No trusted root issued the certificate of an own issuer, and the TLS library names some of them bad: one that is
/// marked as a CA, as many tools make them.
fn verify(chain: Chain, own: bool, others: usize) -> Verify {
    match chain {
        Chain::Ok => Verify::Ok,
        Chain::Expired => Verify::Expired,
        Chain::NotYetValid => Verify::NotYetValid,
        Chain::Hostname => Verify::Hostname,
        Chain::UnknownIssuer | Chain::Bad if own => Verify::SelfSigned,
        // The server sent its leaf alone, and no root issued it.
        Chain::UnknownIssuer if others == 0 => Verify::IncompleteChain,
        Chain::UnknownIssuer => Verify::Untrusted,
        Chain::Revoked => Verify::Revoked,
        Chain::Bad => Verify::Error,
    }
}

fn text(name: x509_cert::der::Result<Option<DirectoryString>>) -> String {
    name.ok()
        .flatten()
        .map(|n| n.value().into_owned())
        .unwrap_or_default()
}

/// The host names and the addresses of the subject alternative names, sorted.
fn names(san: x509_cert::der::Result<Option<(bool, SubjectAltName)>>) -> Vec<String> {
    let Ok(Some((_, SubjectAltName(names)))) = san else {
        return Vec::new();
    };
    let mut out: Vec<String> = names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DnsName(name) => Some(name.as_str().to_owned()),
            GeneralName::IpAddress(ip) => {
                let ip = ip.as_bytes();
                <[u8; 4]>::try_from(ip)
                    .map(IpAddr::from)
                    .or_else(|_| <[u8; 16]>::try_from(ip).map(IpAddr::from))
                    .ok()
                    .map(|ip| ip.to_string())
            }
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn seconds(time: Time) -> u32 {
    u32::try_from(time.to_unix_duration().as_secs()).unwrap_or(u32::MAX)
}

/// `rsa-<bits>`, `ecdsa-p256`, `ecdsa-p384`, `ecdsa-p521`, `ed25519`, or the object identifier of another type.
fn key_type(key: &SubjectPublicKeyInfoOwned) -> String {
    let oid = key.algorithm.oid;
    let curve = || {
        let curve = key.algorithm.parameters.as_ref()?;
        curve.decode_as::<ObjectIdentifier>().ok()
    };
    match oid {
        RSA => match rsa_bits(key.subject_public_key.raw_bytes()) {
            Some(bits) => format!("rsa-{bits}"),
            None => "rsa".to_owned(),
        },
        EC => match curve() {
            Some(P256) => "ecdsa-p256".to_owned(),
            Some(P384) => "ecdsa-p384".to_owned(),
            Some(P521) => "ecdsa-p521".to_owned(),
            Some(curve) => curve.to_string(),
            None => "ecdsa".to_owned(),
        },
        ED25519 => "ed25519".to_owned(),
        other => other.to_string(),
    }
}

/// The bits of the modulus, the first integer of an RSA public key.
fn rsa_bits(key: &[u8]) -> Option<usize> {
    use x509_cert::der::asn1::UintRef;
    use x509_cert::der::{Reader, SliceReader};
    let mut reader = SliceReader::new(key).ok()?;
    let modulus = reader
        .sequence(|r| {
            let modulus = r.decode::<UintRef<'_>>()?;
            r.decode::<UintRef<'_>>()?;
            Ok::<_, x509_cert::der::Error>(modulus)
        })
        .ok()?;
    let first = modulus.as_bytes().first()?;
    Some(modulus.as_bytes().len() * 8 - usize::try_from(first.leading_zeros()).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the word of each verdict; a certificate of its own issuer is self-signed also when the library names it
    // bad, and a leaf of an unknown issuer is an incomplete chain only when it came alone. Source of truth: the list of
    // docs/spec/census.md#checks, row `ssl`.
    #[test]
    fn verify_words() {
        for (chain, own, others, want) in [
            (Chain::Ok, false, 1, Verify::Ok),
            (Chain::Ok, true, 0, Verify::Ok),
            (Chain::Expired, true, 0, Verify::Expired),
            (Chain::NotYetValid, false, 0, Verify::NotYetValid),
            (Chain::Hostname, false, 0, Verify::Hostname),
            (Chain::UnknownIssuer, true, 0, Verify::SelfSigned),
            (Chain::Bad, true, 0, Verify::SelfSigned),
            (Chain::UnknownIssuer, false, 0, Verify::IncompleteChain),
            (Chain::UnknownIssuer, false, 1, Verify::Untrusted),
            (Chain::Revoked, false, 1, Verify::Revoked),
            (Chain::Bad, false, 1, Verify::Error),
        ] {
            assert_eq!(verify(chain, own, others), want, "{chain:?} {own} {others}");
        }
    }

    // Property: hostile input: bytes that are no certificate give a row with their hash and no field. Source of truth:
    // the SHA-256 of the empty input (FIPS 180-4 examples).
    #[test]
    fn no_certificate() {
        let (row, word) = read(&Presented {
            leaf: Vec::new(),
            others: 0,
            chain: Chain::Bad,
        });
        assert_eq!(row.fingerprint[..4], [0xe3, 0xb0, 0xc4, 0x42]);
        assert_eq!((row.not_after, row.key_type.as_str()), (0, ""));
        assert_eq!(word, Verify::Error);
    }
}
