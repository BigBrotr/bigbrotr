//! A certificate as a fact of its relay. It is bytes of the server: one that cannot be read has its fingerprint and no
//! more, and nothing of it is logged.

use std::net::IpAddr;

use bigbrotr_core::{Digest, Sha256};
use bigbrotr_net::ssl::Chain;
use serde_json::{Value, json};
use x509_cert::Certificate;
use x509_cert::der::asn1::{ObjectIdentifier, UintRef};
use x509_cert::der::{Decode, Reader, SliceReader};
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::{DirectoryString, GeneralName};
use x509_cert::spki::SubjectPublicKeyInfoOwned;
use x509_cert::time::Time;

const RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const EC: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const CURVES: [(ObjectIdentifier, &str); 3] = [
    (
        ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7"),
        "ecdsa-p256",
    ),
    (ObjectIdentifier::new_unwrap("1.3.132.0.34"), "ecdsa-p384"),
    (ObjectIdentifier::new_unwrap("1.3.132.0.35"), "ecdsa-p521"),
];

/// The value of the certificate `leaf`, DER, that came with `others` and about which the verification said `chain`.
pub(super) fn value(leaf: &[u8], others: usize, chain: Chain, protocol: Option<&str>) -> Value {
    let read = Certificate::from_der(leaf).ok();
    let cert = read.as_ref().map(Certificate::tbs_certificate);
    let is_own = cert.is_some_and(|c| c.issuer() == c.subject());
    json!({
        "verify": verify(chain, is_own, others),
        "issuer": cert.and_then(|c| {
            text(c.issuer().organization()).or_else(|| text(c.issuer().common_name()))
        }),
        "not_before_ms": cert.and_then(|c| unix_ms(c.validity().not_before)),
        "not_after_ms": cert.and_then(|c| unix_ms(c.validity().not_after)),
        "fingerprint": hex::encode(Sha256::digest(leaf)),
        "names": cert.map(|c| names(c.get_extension::<SubjectAltName>())).unwrap_or_default(),
        "key": cert.map(|c| key(c.subject_public_key_info())),
        "protocol": protocol,
    })
}

/// `value` of a host of the user. Whom it is for and who made it can name its address, or another host of the user.
pub(super) fn of_own_host(mut value: Value) -> Value {
    value["names"] = json!([]);
    value["issuer"] = Value::Null;
    value
}

/// `ok`, or why the certificate is not good. No root issued one of its own issuer, and the TLS library names some of them
/// bad: one that is marked as a CA, as many tools make them.
fn verify(chain: Chain, is_own: bool, others: usize) -> &'static str {
    match chain {
        Chain::Ok => "ok",
        Chain::Expired => "expired",
        Chain::NotYetValid => "not_yet_valid",
        Chain::Hostname => "other_host",
        Chain::UnknownIssuer | Chain::Bad if is_own => "self_signed",
        Chain::UnknownIssuer if others == 0 => "incomplete_chain",
        Chain::UnknownIssuer => "unknown_issuer",
        Chain::Revoked => "revoked",
        Chain::Bad => "bad",
    }
}

type Der<T> = x509_cert::der::Result<T>;

fn text(name: Der<Option<DirectoryString>>) -> Option<String> {
    Some(name.ok()??.value().into_owned())
}

fn unix_ms(time: Time) -> Option<i64> {
    i64::try_from(time.to_unix_duration().as_millis()).ok()
}

/// The host names and the addresses that it is for, sorted.
fn names(san: Der<Option<(bool, SubjectAltName)>>) -> Vec<String> {
    let Ok(Some((_, SubjectAltName(names)))) = san else {
        return Vec::new();
    };
    let name = |name: &GeneralName| match name {
        GeneralName::DnsName(name) => Some(name.as_str().to_owned()),
        GeneralName::IpAddress(ip) => {
            let ip = ip.as_bytes();
            let v4 = <[u8; 4]>::try_from(ip).map(IpAddr::from);
            let ip = v4.or_else(|_| <[u8; 16]>::try_from(ip).map(IpAddr::from));
            Some(ip.ok()?.to_string())
        }
        _ => None,
    };
    let mut out: Vec<String> = names.iter().filter_map(name).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// `rsa-2048`, `ecdsa-p256`, `ed25519`, or the object identifier of another type.
fn key(key: &SubjectPublicKeyInfoOwned) -> String {
    let parameters = key.algorithm.parameters.as_ref();
    match key.algorithm.oid {
        RSA => match rsa_bits(key.subject_public_key.raw_bytes()) {
            Some(bits) => format!("rsa-{bits}"),
            None => "rsa".to_owned(),
        },
        ED25519 => "ed25519".to_owned(),
        EC => match parameters.and_then(|p| p.decode_as::<ObjectIdentifier>().ok()) {
            Some(curve) => match CURVES.iter().find(|(oid, _)| *oid == curve) {
                Some((_, word)) => (*word).to_owned(),
                None => curve.to_string(),
            },
            None => "ecdsa".to_owned(),
        },
        other => other.to_string(),
    }
}

/// The bits of the modulus, the first integer of an RSA public key.
fn rsa_bits(key: &[u8]) -> Option<usize> {
    let mut reader = SliceReader::new(key).ok()?;
    let modulus = reader.sequence(|r| {
        let modulus = r.decode::<UintRef<'_>>()?;
        r.decode::<UintRef<'_>>()?;
        Ok::<_, x509_cert::der::Error>(modulus)
    });
    let modulus = modulus.ok()?;
    let first = modulus.as_bytes().first()?;
    Some(modulus.as_bytes().len() * 8 - usize::try_from(first.leading_zeros()).ok()?)
}
