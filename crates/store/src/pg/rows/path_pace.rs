//! `path_pace`: what the census learned of the path of the network, at most one row, which both roles that dial read
//! (docs/spec/collect.md#learned-pace). With no row, or an old one, the pace of the new connections is the key.

use std::time::SystemTime;

use bigbrotr_core::path::{Kept, Learned, Opens, Path};
use bigbrotr_core::unix_ms;
use tokio_postgres::GenericClient;

use super::{Json, get};
use crate::{Error, pg_error};

/// What the probe at `at` leaves: the row, or none while the path carries the key.
pub async fn write(c: &impl GenericClient, kept: Kept, at: SystemTime) -> Result<(), Error> {
    let whole = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    if kept == Kept::default() {
        c.execute("DELETE FROM path_pace", &[]).await
    } else {
        let l = kept.learned;
        let broken = match kept.path {
            Path::Works => None,
            Path::Broken => Some("all"),
            Path::BrokenV4 => Some("v4"),
        };
        c.execute(
            "INSERT INTO path_pace (id, at, broken, pace, broke, broke_at, holds) \
             VALUES (1, $1, $6, $2, $3, to_timestamp($4::bigint / 1000.0), $5) \
             ON CONFLICT (id) DO UPDATE SET at = EXCLUDED.at, broken = EXCLUDED.broken, pace = EXCLUDED.pace, \
               broke = EXCLUDED.broke, broke_at = EXCLUDED.broke_at, holds = EXCLUDED.holds",
            &[
                &at,
                &l.map(|l| whole(l.pace)),
                &l.map(|l| whole(l.broke)),
                &l.map(|l| l.broke_at_ms),
                &kept.holds.map(whole),
                &broken,
            ],
        )
        .await
    }
    .map_err(pg_error("write the pace that the path carries"))?;
    Ok(())
}

/// The row, with the time of the probe that left it, Unix ms (`Kept::at`).
pub async fn read(c: &impl GenericClient) -> Result<Option<(i64, Kept)>, Error> {
    let at = "read the pace that the path carries";
    let row = c
        .query_opt(
            "SELECT at, pace, broke, broke_at, holds, broken FROM path_pace WHERE id = 1",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    let Some(r) = row else { return Ok(None) };
    let count = |n: i32| u32::try_from(n).unwrap_or(1);
    let (pace, broke): (Option<i32>, Option<i32>) = (get(&r, 1, at)?, get(&r, 2, at)?);
    let broke_at: Option<SystemTime> = get(&r, 3, at)?;
    let learned = pace.zip(broke).zip(broke_at);
    let kept = Kept {
        learned: learned.map(|((pace, broke), at)| Learned {
            pace: count(pace),
            broke: count(broke),
            broke_at_ms: unix_ms(at),
        }),
        holds: get::<Option<i32>>(&r, 4, at)?.map(count),
        path: match get::<Option<&str>>(&r, 5, at)? {
            None => Path::Works,
            Some("v4") => Path::BrokenV4,
            Some(_) => Path::Broken,
        },
    };
    Ok(Some((unix_ms(get(&r, 0, at)?), kept)))
}

/// The counts that collect writes into its part of the `governor` row at each tick; `None` before the first. The row of
/// one that its operator stopped holds no open socket.
pub async fn collect_opens(c: &impl GenericClient) -> Result<Option<Opens>, Error> {
    let at = "read the opens of collect";
    let row = c
        .query_opt(
            "SELECT CASE WHEN stages #> '{collect,stopped}' = 'true' \
                    THEN jsonb_set(stages #> '{collect,opens}', '{live}', '0') ELSE stages #> '{collect,opens}' END \
             FROM governor WHERE id = 1",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    let opens = match row {
        Some(r) => get::<Option<Json>>(&r, 0, at)?,
        None => None,
    };
    // A part of another version has no counts here, which the census takes for a collect that opens nothing.
    Ok(opens.and_then(|o| serde_json::from_value(o.0).ok()))
}
