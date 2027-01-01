//! `relay_standing`: how each relay stood after its last check, and when to look again. Collect alone writes it and reads
//! it at its start; what was, moment by moment, is in `relay_checks`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::relay_check::{Standing, State};
use bigbrotr_core::{RelayId, unix_ms};
use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

pub async fn write(c: &impl GenericClient, rows: &[(RelayId, Standing)]) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let times = |of: fn(&Standing) -> i64| -> Vec<SystemTime> {
        rows.iter().map(|(_, s)| time(of(s))).collect()
    };
    let maybe = |of: fn(&Standing) -> Option<i64>| -> Vec<Option<SystemTime>> {
        rows.iter().map(|(_, s)| of(s).map(time)).collect()
    };
    let relays: Vec<i32> = rows
        .iter()
        .map(|(r, _)| i32::try_from(r.0).unwrap_or(0))
        .collect();
    let states: Vec<&str> = rows.iter().map(|(_, s)| s.state.word()).collect();
    c.execute(
        "INSERT INTO relay_standing (relay_url_id, state, since, until, answered_at, failing_at, next_at) \
         SELECT n.* FROM unnest($1::integer[], $2::text[], $3::timestamptz[], $4::timestamptz[], $5::timestamptz[], \
                                $6::timestamptz[], $7::timestamptz[]) AS n(relay, state, since, until, answered, silent, next) \
         JOIN relay_url ON relay_url.id = n.relay \
         ON CONFLICT (relay_url_id) DO UPDATE SET state = EXCLUDED.state, since = EXCLUDED.since, until = EXCLUDED.until, \
           answered_at = EXCLUDED.answered_at, failing_at = EXCLUDED.failing_at, next_at = EXCLUDED.next_at",
        &[
            &relays,
            &states,
            &times(|s| s.since_ms),
            &times(|s| s.until_ms),
            &maybe(|s| s.answered_ms),
            &maybe(|s| s.failing_ms),
            &times(|s| s.next_ms),
        ],
    )
    .await
    .map_err(pg_error("write how the relays stand"))?;
    Ok(())
}

pub async fn read(c: &impl GenericClient) -> Result<Vec<(RelayId, Standing)>, Error> {
    let at = "read how the relays stand";
    let rows = c
        .query(
            "SELECT relay_url_id, state, since, until, answered_at, failing_at, next_at FROM relay_standing",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            let maybe = |n| Ok::<_, Error>(get::<Option<SystemTime>>(r, n, at)?.map(unix_ms));
            let standing = Standing {
                // The table takes no other word.
                state: State::of_word(get(r, 1, at)?).unwrap_or(State::NotChecked),
                since_ms: unix_ms(get(r, 2, at)?),
                until_ms: unix_ms(get(r, 3, at)?),
                answered_ms: maybe(4)?,
                failing_ms: maybe(5)?,
                next_ms: unix_ms(get(r, 6, at)?),
            };
            Ok((
                RelayId(u32::try_from(get::<i32>(r, 0, at)?).unwrap_or(0)),
                standing,
            ))
        })
        .collect()
}
