//! Load test row 4 (docs/spec/flow.md#load-test): at 1 × live the harness stops the ClickHouse container for 60 s
//! and starts it again (`Stack::stop_for`). The measures (docs/spec/code.md#load-report): the live sessions that
//! claim time after reading resumed, the time from the start to the first acknowledged epoch, and the acknowledged
//! epochs whose sightings are fewer after the stop than before it. Row 0 runs during the row.

use std::io;
use std::time::Duration;

use super::ch::Ch;

/// The feed before the stop: every live session is open and several epochs are acknowledged.
pub const BEFORE: Duration = Duration::from_secs(180);
/// How long ClickHouse stays stopped (docs/spec/flow.md#load-test).
pub const DOWN: Duration = Duration::from_secs(60);
/// The feed after the start: 60 s of reading without a pause start the next live session, and the recovery `req`
/// asks the gap (docs/spec/collect.md#live).
pub const AFTER: Duration = Duration::from_secs(240);

/// The instant reading resumed after the stop: the last sample in `[from, to)` at which the read-pause counter
/// (`bb_net_read_pause_seconds_total`, sampled each second) rose. collect adds a pause to the counter when the
/// socket is read again (docs/spec/flow.md#metrics), so the last rise ends the pauses of the stop. `None`: no socket
/// paused, reading never stopped. A fall (a counter that started again) is no rise.
pub fn resumed(samples: &[(u64, f64)], from: u64, to: u64) -> Option<u64> {
    samples
        .windows(2)
        .rev()
        .find(|w| w[1].0 >= from && w[1].0 < to && w[1].1 > w[0].1)
        .map(|w| w[1].0)
}

/// The live sessions of `record` that ran when ClickHouse stopped (`started` before `stop_ms`) and claim time after
/// reading resumed: still `open`, or `ended` after `resumed`. Each must end at the instant its socket stopped being
/// read, which is before reading resumed (docs/spec/collect.md#live). With no pause (`resumed` `None`) reading never
/// stopped, against the row ("sockets stop being read"): then each session that ran through the whole stop, up to
/// `start_ms`, counts. `keep` is a condition on `relay`, the relays the row judges.
pub fn sessions_not_ended(
    ch: &Ch,
    record: &str,
    stop_ms: u64,
    start_ms: u64,
    resumed: Option<u64>,
    keep: &str,
) -> io::Result<u64> {
    let bound = resumed.unwrap_or(start_ms);
    let n = ch.number(&format!(
        "SELECT count() FROM {record}.sessions FINAL WHERE method = 'live' AND ({keep}) \
         AND started < fromUnixTimestamp64Milli({stop_ms}) \
         AND (status = 'open' OR ended > fromUnixTimestamp64Milli({bound}))"
    ))?;
    Ok(count(n))
}

/// The sightings of each epoch of collect acknowledged in `[from_ms, to_ms)`, as `(epoch, sightings)`: a sighting
/// belongs to the first epoch whose W covers its `first_seen` (W is the arrival watermark: every row up to it is
/// written, docs/spec/flow.md#epoch). `batch` is a table expression with `epoch`, `writer`, `w` and `acked` (the
/// view of `stack::PG_FROM_CH`). Read before the stop and again after the start, the two must be equal per epoch.
pub fn epoch_counts(
    ch: &Ch,
    record: &str,
    batch: &str,
    from_ms: u64,
    to_ms: u64,
) -> io::Result<Vec<(u64, u64)>> {
    let text = ch.query(&format!(
        "WITH acked AS (SELECT epoch, toDateTime64(w, 3) AS w FROM {batch} WHERE writer = 'collect' \
           AND toUnixTimestamp64Milli(toDateTime64(acked, 3)) >= {from_ms} \
           AND toUnixTimestamp64Milli(toDateTime64(acked, 3)) < {to_ms}) \
         SELECT b.epoch, count() FROM \
           (SELECT 1 AS k, first_seen FROM {record}.sightings FINAL WHERE src = 0 \
            AND first_seen > (SELECT min(w) - INTERVAL 1 HOUR FROM acked)) AS s \
         ASOF JOIN (SELECT 1 AS k, epoch, toDateTime64(w, 3) AS w FROM {batch} WHERE writer = 'collect') AS b \
           ON s.k = b.k AND s.first_seen <= b.w \
         WHERE b.epoch IN (SELECT epoch FROM acked) GROUP BY b.epoch ORDER BY b.epoch FORMAT TSV"
    ))?;
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut cells = l.split('\t').map(str::parse::<u64>);
            match (cells.next(), cells.next()) {
                (Some(Ok(e)), Some(Ok(n))) => Ok((e, n)),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("epoch count: {l}"),
                )),
            }
        })
        .collect()
}

/// The epochs of `before` whose sightings are fewer in `after`, or absent there.
pub fn lost(before: &[(u64, u64)], after: &[(u64, u64)]) -> u64 {
    let n = before
        .iter()
        .filter(|(e, n)| {
            after
                .iter()
                .find(|(a, _)| a == e)
                .is_none_or(|(_, m)| m < n)
        })
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn count(v: f64) -> u64 {
    // A count of ClickHouse: a whole number, never negative.
    format!("{v:.0}").parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: reading resumed at the last rise of the pause counter inside the span; a flat counter is no pause, a
    // rise before the span is not of the stop, and a fall (collect started again, its counter at 0) is no rise.
    // Source of truth: the samples written here.
    #[test]
    fn reading_resumed_at_the_last_rise() {
        let s = [
            (1_000, 5.0),
            (2_000, 7.0), // a rise before the span
            (3_000, 7.0),
            (4_000, 7.0),
            (5_000, 900.0), // the sockets of the stop resume
            (6_000, 960.0),
            (7_000, 960.0),
            (8_000, 0.0), // a fall
        ];
        assert_eq!(resumed(&s, 3_000, 9_000), Some(6_000));
        assert_eq!(resumed(&s, 6_500, 9_000), None);
        assert_eq!(resumed(&s[..4], 3_000, 9_000), None);
        assert_eq!(resumed(&[], 0, 9_000), None);
        // The end of the span is outside it.
        assert_eq!(resumed(&s, 3_000, 6_000), Some(5_000));
    }

    // Property: an epoch is lost when it has fewer sightings after the stop, or none; an epoch with more (a late
    // count) or one that only the second read has is no loss. Source of truth: the pairs written here.
    #[test]
    fn an_epoch_with_fewer_sightings_is_lost() {
        let before = [(1, 10), (2, 5), (3, 7)];
        assert_eq!(lost(&before, &before), 0);
        assert_eq!(lost(&before, &[(1, 10), (2, 4), (3, 8), (4, 1)]), 1);
        assert_eq!(lost(&before, &[(1, 10)]), 2);
        assert_eq!(lost(&[], &[(1, 1)]), 0);
    }
}
