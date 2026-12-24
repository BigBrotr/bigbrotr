//! What the other monitors of the network say of one relay (docs/spec/census.md#seen-by): their events of kind 30166 in
//! the record. A read of the page of a relay that is `down`, and of nothing else.

use bigbrotr_core::url::RelayUrl;

use super::Reads;
use crate::pg::Again;
use crate::{Error, ch_error, pg_error};

const DAY_S: i64 = 86_400;
/// An event of a clock that is ahead by no more counts (docs/spec/nip66.md#enable, "The clock").
const AHEAD_S: i64 = 900;

/// The monitors, those of this installation apart, whose event of the last 24 h before `now_ms` says that the relay
/// `url` is up: NIP-66 gives an event to a relay that is reached and none to another. The four first bytes of a key tell
/// the keys apart, as the locators of the record hold no more.
pub(super) async fn seen_up(reads: &Reads<'_>, url: &RelayUrl, now_ms: i64) -> Result<u64, Error> {
    let at = "read the keys of this monitor";
    let own = reads
        .door
        .store
        .postgres_run(Again::Always, |c| async move {
            let sql = "SELECT DISTINCT encode(substring(pubkey FROM 1 FOR 4), 'hex') FROM own_events \
                       WHERE publication = 'nip66'";
            c.query(sql, &[]).await.map_err(pg_error(at))
        })
        .await?;
    let own: Vec<String> = own
        .iter()
        .map(|r| r.try_get(0).map_err(pg_error(at)))
        .collect::<Result<_, Error>>()?;
    // A `d` tag can write the empty path as `/`, which the URL rules drop.
    let mut names = vec![url.as_str().to_owned()];
    if url.path().is_empty() {
        names.push(format!("{url}/"));
    }
    let now_s = now_ms.div_euclid(1_000);
    reads
        .query(
            "SELECT uniqExact(pk4) FROM tags \
             WHERE name = 'd' AND value IN ? AND kind = 30166 AND created_at BETWEEN ? AND ? AND NOT has(?, lower(hex(pk4)))",
        )
        .bind(names)
        .bind(now_s - DAY_S)
        .bind(now_s + AHEAD_S)
        .bind(own)
        .fetch_one()
        .await
        .map_err(ch_error("read what other monitors say of a relay"))
}
