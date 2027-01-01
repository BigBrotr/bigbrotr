//! The versions of the NIP-11 document of a relay (docs/spec/api.md#res-relay, `-/nip11`): the bodies that its `nip11`
//! checks fetched, over all the addresses of the relay in the relay map, from `checks.doc`; the bytes are in `docs`,
//! once for all the relays that gave them.

use bigbrotr_core::doc::{
    Cost, Link, Nip11DocFormat, Nip11Format, Nip11Version, Nip11VersionDoc, Nip11VersionsDoc,
};
use bigbrotr_core::url::{RelayUrl, canonical};
use serde::Deserialize;

use super::cursor::{self, Place};
use super::relay::relay_path;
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

/// The relay of `url`, and the key of each address that the relay map counts as it, as SQL. A reader who sees no secret
/// path gets nothing of such an address: a document can name the URL that gave it.
async fn addresses(
    door: Door<'_>,
    reads: &Reads<'_>,
    url: &RelayUrl,
) -> Result<(String, String), LookupError> {
    door.finds(url)?;
    let r = registry::found(door.store, url.as_str())
        .await?
        .ok_or(LookupError::NoRelay)?;
    let rows: Vec<(String, u32, u32)> = reads
        .query(
            "SELECT DISTINCT url, host, id FROM bigbrotr.relay_urls \
             WHERE dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) \
                 = dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(?), toUInt32(?)) ORDER BY id",
        )
        .bind(r.id)
        .bind(r.id)
        .fetch_all()
        .await
        .map_err(ch_error("read the addresses of a relay"))?;
    let is_open = |url: &str| canonical(url).is_ok_and(|url| door.finds(&url).is_ok());
    let keys = rows.iter().filter(|(url, ..)| is_open(url));
    let keys: Vec<String> = keys.map(|(_, host, id)| format!("({host},{id})")).collect();
    Ok((r.url, keys.join(",")))
}

/// The statement of the versions of the addresses `keys`; `more` ends it, from the condition on a version.
fn versions(keys: &str, more: &str) -> String {
    // an empty list is no SQL: no address has the number 0
    let keys = if keys.is_empty() { "(0,0)" } else { keys };
    format!(
        "SELECT lower(hex(assumeNotNull(doc))) AS sha256, toUnixTimestamp64Milli(min(at)) AS first_ms, \
           toUnixTimestamp64Milli(max(at)) AS last_ms \
         FROM checks WHERE type = 'nip11' AND written_by < {COLLECT_METHOD} AND doc IS NOT NULL \
           AND (host, relay_url_id) IN ({keys}) \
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
    let reads = Reads::of(door).await?;
    let (relay, keys) = addresses(door, &reads, url).await?;
    let fields = cursor::Fields::from([("relay", relay.as_str().into())]);
    let place = Place::<(i64, String), 0>::of(fields, [], after, now_ms)?;
    let more = if place.after.is_some() {
        "HAVING (-last_ms, sha256) > (?, ?) "
    } else {
        ""
    };
    let mut query = reads.query(&versions(
        &keys,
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
        .then(|| {
            rows.get(limit - 1)
                .map(|v| place.next((v.last_ms, v.sha256.clone())))
        })
        .flatten();
    let items = rows.into_iter().take(limit).map(|v| Nip11Version {
        sha256: v.sha256,
        first_fetched_ms: v.first_ms,
        last_fetched_ms: v.last_ms,
    });
    let link = Link::to(format!("{}/-/nip11", relay_path(&relay)));
    Ok(Nip11VersionsDoc {
        format: Nip11Format::V1,
        links: link.page(limit, after).into(),
        relay,
        items: items.collect(),
        next,
        plan: "checks".to_owned(),
        cost: Cost::default(),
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
    let reads = Reads::of(door).await?;
    let (relay, keys) = addresses(door, &reads, url).await?;
    let sha256 = hex::encode(sha256);
    let version: Option<Version> = reads
        .query(&versions(&keys, "HAVING sha256 = ?"))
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
    let link = Link::to(format!("{}/-/nip11/{sha256}", relay_path(&relay)));
    Ok(Nip11VersionDoc {
        format: Nip11DocFormat::V1,
        links: link.into(),
        relay,
        sha256: version.sha256,
        fetched_ms: version.last_ms,
        raw: document.is_none().then_some(body),
        document,
    })
}
