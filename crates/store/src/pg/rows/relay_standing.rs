//! `relay_standing`: how each relay stood after its last check, and when to look again. Collect alone writes it and reads
//! it at its start; what was, moment by moment, is in `relay_checks`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::relay_check::{Answer, Failing, Standing, State};
use bigbrotr_core::{RelayId, unix_ms};
use tokio_postgres::{GenericClient, Row};

use super::get;
use crate::{Error, pg_error};

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

pub(crate) fn state_of(word: &str) -> State {
    let mut all = State::ALL.into_iter();
    all.find(|s| s.word() == word).unwrap_or(State::NotChecked)
}

fn failing_word(is_error: bool) -> &'static str {
    Answer::word(if is_error {
        Answer::Error
    } else {
        Answer::Silent
    })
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
    let failing: Vec<Option<&str>> = rows
        .iter()
        .map(|(_, s)| s.failing.map(|f| failing_word(f.is_error)))
        .collect();
    let doubt: Vec<Option<f64>> = rows
        .iter()
        .map(|(_, s)| s.failing.map(|f| f.doubt))
        .collect();
    c.execute(
        "INSERT INTO relay_standing (relay_url_id, state, since, until, answered_at, next_at, \
                                     failing, failing_since, failing_until, doubt) \
         SELECT n.* FROM unnest($1::integer[], $2::text[], $3::timestamptz[], $4::timestamptz[], $5::timestamptz[], \
                                $6::timestamptz[], $7::text[], $8::timestamptz[], $9::timestamptz[], $10::float8[]) \
           AS n(relay, state, since, until, answered, next, failing, failing_since, failing_until, doubt) \
         JOIN relay_url ON relay_url.id = n.relay \
         ON CONFLICT (relay_url_id) DO UPDATE SET state = EXCLUDED.state, since = EXCLUDED.since, until = EXCLUDED.until, \
           answered_at = EXCLUDED.answered_at, next_at = EXCLUDED.next_at, failing = EXCLUDED.failing, \
           failing_since = EXCLUDED.failing_since, failing_until = EXCLUDED.failing_until, doubt = EXCLUDED.doubt",
        &[
            &relays,
            &states,
            &times(|s| s.since_ms),
            &times(|s| s.until_ms),
            &maybe(|s| s.answered_ms),
            &times(|s| s.next_ms),
            &failing,
            &maybe(|s| s.failing.map(|f| f.since_ms)),
            &maybe(|s| s.failing.map(|f| f.until_ms)),
            &doubt,
        ],
    )
    .await
    .map_err(pg_error("write how the relays stand"))?;
    Ok(())
}

/// The columns that `of_row` takes, of `relay_standing` as `w`.
pub(crate) const COLUMNS: &str = "w.state, w.since, w.until, w.answered_at, w.next_at, \
                                  w.failing, w.failing_since, w.failing_until, w.doubt";

/// From `COLUMNS`, which begin at `first`; `None` where a join found no row.
pub(crate) fn of_row(r: &Row, first: usize, at: &str) -> Result<Option<Standing>, Error> {
    let maybe = |n| Ok::<_, Error>(get::<Option<SystemTime>>(r, first + n, at)?.map(unix_ms));
    let Some(state) = get::<Option<&str>>(r, first, at)? else {
        return Ok(None);
    };
    let word: Option<&str> = get(r, first + 5, at)?;
    let doubt: Option<f64> = get(r, first + 8, at)?;
    // The table takes all four or none.
    let failing = match (word, maybe(6)?, maybe(7)?, doubt) {
        (Some(word), Some(since_ms), Some(until_ms), Some(doubt)) => Some(Failing {
            is_error: word == failing_word(true),
            since_ms,
            until_ms,
            doubt,
        }),
        _ => None,
    };
    Ok(Some(Standing {
        // The table takes no other word.
        state: state_of(state),
        since_ms: unix_ms(get(r, first + 1, at)?),
        until_ms: unix_ms(get(r, first + 2, at)?),
        answered_ms: maybe(3)?,
        failing,
        next_ms: unix_ms(get(r, first + 4, at)?),
    }))
}

pub async fn read(c: &impl GenericClient) -> Result<Vec<(RelayId, Standing)>, Error> {
    let at = "read how the relays stand";
    let sql = format!("SELECT w.relay_url_id, {COLUMNS} FROM relay_standing w");
    let rows = c.query(&sql, &[]).await.map_err(pg_error(at))?;
    let mut all = Vec::with_capacity(rows.len());
    for r in &rows {
        let relay = RelayId(u32::try_from(get::<i32>(r, 0, at)?).unwrap_or(0));
        all.extend(of_row(r, 1, at)?.map(|standing| (relay, standing)));
    }
    Ok(all)
}
