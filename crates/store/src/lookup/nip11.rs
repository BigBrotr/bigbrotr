//! The versions of the NIP-11 document of a relay (docs/spec/api.md#res-relay, `-/nip11`): the bodies that its `nip11`
//! checks fetched, over all the addresses of the relay in the relay map, from `checks.doc`; the bytes are in `docs`,
//! once for all the relays that gave them.

use bigbrotr_core::doc::{
    Nip11DocFormat, Nip11Format, Nip11Version, Nip11VersionDoc, Nip11VersionsDoc,
};
use bigbrotr_core::url::RelayUrl;
use serde::Deserialize;

use super::cursor::{self, Place};
use super::{Door, LookupError, Reads, registry};
use crate::ch_error;
use crate::writer::COLLECT_METHOD;

/// One body that a relay gave, and the first and the last fetch that gave it.
#[derive(clickhouse::Row, Deserialize)]
struct Version {
    sha256: String,
    first_ms: i64,
    last_ms: i64,
}

/// The statement of the versions of the relay of number `relay`; `more` ends it, from the condition on a version.
fn versions(relay: u32, more: &str) -> String {
    let canonical =
        |id: &str| format!("dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64({id}), toUInt32({id}))");
    let (each, asked) = (canonical("id"), canonical(&relay.to_string()));
    format!(
        "SELECT lower(hex(assumeNotNull(doc))) AS sha256, toUnixTimestamp64Milli(min(at)) AS first_ms, \
           toUnixTimestamp64Milli(max(at)) AS last_ms \
         FROM checks WHERE type = 'nip11' AND method < {COLLECT_METHOD} AND doc IS NOT NULL \
           AND (host, relay) IN (SELECT host, id FROM relays WHERE {each} = {asked}) \
         GROUP BY doc {more}"
    )
}

/// The page of the versions of the relay of `url`, any address of it, the one it gave last first.
pub(super) async fn page(
    door: Door<'_>,
    url: &RelayUrl,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
) -> Result<Nip11VersionsDoc, LookupError> {
    let limit = limit.max(1);
    let r = registry::one(door.store, url.as_str())
        .await?
        .ok_or(LookupError::NoRelay)?;
    let fields = cursor::Fields::from([("relay", r.url.as_str().into())]);
    let place = Place::<(i64, String), 0>::of(fields, [], after, now_ms)?;
    let reads = Reads::of(door).await?;
    let more = if place.after.is_some() {
        "HAVING (-last_ms, sha256) > (?, ?) "
    } else {
        ""
    };
    let mut query = reads.query(&versions(
        r.id,
        &format!("{more}ORDER BY last_ms DESC, sha256 LIMIT ?"),
    ));
    if let Some((last_ms, sha256)) = &place.after {
        query = query.bind(last_ms.saturating_neg()).bind(sha256);
    }
    let rows: Vec<Version> = query
        .bind(limit.saturating_add(1))
        .fetch_all()
        .await
        .map_err(ch_error("read the NIP-11 versions of a relay"))?;
    let next = (rows.len() > limit)
        .then(|| rows.get(limit - 1).map(|v| place.next((v.last_ms, v.sha256.clone()))))
        .flatten();
    let items = rows.into_iter().take(limit).map(|v| Nip11Version {
        sha256: v.sha256,
        first_fetched_ms: v.first_ms,
        last_fetched_ms: v.last_ms,
    });
    Ok(Nip11VersionsDoc {
        format: Nip11Format::V1,
        relay: r.url,
        items: items.collect(),
        next,
        plan: "checks".to_owned(),
        as_of_ms: reads.as_of().await?,
    })
}

/// The version `sha256` of the relay of `url`, any address of it; `NotFound` for a body that this relay never gave, also
/// when another one did.
pub(super) async fn one(
    door: Door<'_>,
    url: &RelayUrl,
    sha256: [u8; 32],
) -> Result<Nip11VersionDoc, LookupError> {
    let r = registry::one(door.store, url.as_str())
        .await?
        .ok_or(LookupError::NoRelay)?;
    let sha256 = hex::encode(sha256);
    let reads = Reads::of(door).await?;
    let version: Option<Version> = reads
        .query(&versions(r.id, "HAVING sha256 = ?"))
        .bind(&sha256)
        .fetch_optional()
        .await
        .map_err(ch_error("read a NIP-11 version of a relay"))?;
    let version = version.ok_or(LookupError::NotFound)?;
    let body: Option<(String, bool)> = reads
        .query("SELECT toValidUTF8(body), toBool(isValidUTF8(body)) FROM docs WHERE sha256 = unhex(?) LIMIT 1")
        .bind(&sha256)
        .fetch_optional()
        .await
        .map_err(ch_error("read a NIP-11 document"))?;
    let (body, is_text) = body.ok_or(LookupError::NotFound)?;
    let document = is_text.then(|| serde_json::from_str(&body).ok()).flatten();
    Ok(Nip11VersionDoc {
        format: Nip11DocFormat::V1,
        relay: r.url,
        sha256: version.sha256,
        fetched_ms: version.last_ms,
        raw: document.is_none().then_some(body),
        document,
    })
}
