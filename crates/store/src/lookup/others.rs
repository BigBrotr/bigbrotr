//! What the other monitors of the network say of one relay (docs/spec/census.md#seen-by): their events of kind 30166 in
//! the record. A read of the page of a relay that is `down`, and of nothing else.

use bigbrotr_core::url::RelayUrl;

use super::Reads;
use crate::locator::Locator;
use crate::pg::Again;
use crate::{Error, ch_error, pg_error};

const DAY_S: i64 = 86_400;
/// An event of a clock that is ahead by no more counts (docs/spec/nip66.md#enable, "The clock").
const AHEAD_S: i64 = 900;

/// The monitors, those of this installation apart, whose event of the last 24 h before `now_ms` says that the relay
/// `url` is up: NIP-66 gives an event to a relay that is reached and none to another. The four first bytes of a key tell
/// the keys apart, as the locators of the record hold no more. `None` while the table `lists` can lack some of them, as
/// after a restore.
pub(super) async fn seen_up(
    reads: &Reads<'_>,
    url: &RelayUrl,
    now_ms: i64,
) -> Result<Option<u64>, Error> {
    let at = "read the keys of this monitor";
    let store = reads.door.store;
    let own = store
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
    let before = store.look(Locator::Lists).await?;
    let monitors = reads
        .query(
            "SELECT uniqExact(pk4) FROM lists \
             WHERE name = 'd' AND value IN ? AND kind = 30166 AND created_at BETWEEN ? AND ? AND NOT has(?, lower(hex(pk4)))",
        )
        .bind(names)
        .bind(now_s - DAY_S)
        .bind(now_s + AHEAD_S)
        .bind(own)
        .fetch_one()
        .await
        .map_err(ch_error("read what other monitors say of a relay"))?;
    let is_whole = before.proves_miss(&store.look(Locator::Lists).await?);
    Ok(is_whole.is_ok().then_some(monitors))
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::url::canonical;

    use super::*;
    use crate::testkit::{self, TempDb};

    // Property: the other monitors of the last day are counted once each, this installation and older events apart, and
    // there is no number while `lists` waits for its rebuild. Source of truth: the rows written here.
    #[tokio::test]
    async fn no_number_of_a_table_with_gaps() {
        const NOW: i64 = 1_800_000_000;
        let db = TempDb::new().await;
        let url = canonical("wss://a.example.com").unwrap();
        for (key, d, at) in [
            ("aaaa", "wss://a.example.com", NOW - 60),
            ("aaaa", "wss://a.example.com/", NOW - 30),
            ("bbbb", "wss://a.example.com/", NOW - 60),
            ("cccc", "wss://b.example.com/", NOW - 60),
            ("dddd", "wss://a.example.com/", NOW - DAY_S - 1),
            ("self", "wss://a.example.com/", NOW - 60),
        ] {
            let sql = format!(
                "INSERT INTO lists (name, value, created_at, kind, pk4, id4) VALUES ('d', '{d}', {at}, 30166, '{key}', 'abcd')"
            );
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let own = "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
                   VALUES ('nip66', convert_to(repeat('self', 8), 'UTF8'), 'd', sha256('1'), 30166, 1, '{}')";
        db.postgres().batch_execute(own).await.unwrap();
        for (whole, want) in [(true, Some(2)), (false, None), (true, Some(2))] {
            testkit::is_whole(db.postgres(), Locator::Lists, whole).await;
            let reads = Reads::of(db.store().into()).await.unwrap();
            let seen = seen_up(&reads, &url, NOW * 1_000).await.unwrap();
            assert_eq!(seen, want, "{whole}");
        }
    }
}
