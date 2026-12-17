//! Load test row 4 (docs/spec/flow.md#load-test): at 1 × live the harness stops the ClickHouse container for 60 s
//! and starts it again (`Stack::stop_for`). The measures (docs/spec/code.md#load-report): the live sessions that
//! do not end where reading stopped, the time from the start to the first acknowledged epoch, and the acknowledged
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

/// The live pause limit (docs/spec/collect.md#live, rule 1): a session ends only after its socket was not read for
/// more than this, so it ends more than this before its socket is read again.
const PAUSE_LIMIT_MS: u64 = 10_000;
/// What each session of the stop may claim beyond the pause counter: the counter and `ended` are two reads of one
/// clock, a few ms apart.
const SLACK_MS: u64 = 1_000;

/// The pauses of a stop, from the read-pause counter `bb_net_read_pause_seconds_total` of collect, sampled each
/// second. collect adds each pause of a live socket to it when the socket is read again (docs/spec/flow.md#metrics).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pause {
    /// The last sample of the span at which the counter rose: every socket of the stop is read again by then.
    pub resumed: u64,
    /// The rise of the counter from the start of the span up to `resumed`: the seconds the live sockets were not
    /// read. A fall (a counter that started again) adds nothing.
    pub rise_s: f64,
}

/// The pauses that ended in `[from, to)`; `None`: the counter never rose there, so reading never stopped.
pub fn pause(samples: &[(u64, f64)], from: u64, to: u64) -> Option<Pause> {
    let resumed = resumed(samples, from, to)?;
    let rise_s = samples
        .windows(2)
        .filter(|w| w[1].0 >= from && w[1].0 <= resumed)
        .map(|w| (w[1].1 - w[0].1).max(0.0))
        .sum();
    Some(Pause { resumed, rise_s })
}

/// The last sample in `[from, to)` at which the counter rose.
fn resumed(samples: &[(u64, f64)], from: u64, to: u64) -> Option<u64> {
    samples
        .windows(2)
        .rev()
        .find(|w| w[1].0 >= from && w[1].0 < to && w[1].1 > w[0].1)
        .map(|w| w[1].0)
}

/// The live sessions of `record` that ran when ClickHouse stopped (`started` before `stop_ms`), as `(open, ended)`
/// in Unix ms; `keep` is a condition on `relay`, the relays the row judges. `not_ended` judges them.
pub fn stop_sessions(
    ch: &Ch,
    record: &str,
    stop_ms: u64,
    keep: &str,
) -> io::Result<Vec<(bool, u64)>> {
    let text = ch.query(&format!(
        "SELECT status = 'open', toUnixTimestamp64Milli(ended) FROM {record}.sessions FINAL \
         WHERE method = 'live' AND ({keep}) AND started < fromUnixTimestamp64Milli({stop_ms}) FORMAT TSV"
    ))?;
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| match l.split_once('\t') {
            Some((open, ended)) => match ended.parse() {
                Ok(ended) => Ok((open == "1" || open == "true", ended)),
                Err(_) => Err(bad(l)),
            },
            None => Err(bad(l)),
        })
        .collect()
}

/// The sessions of `sessions` (`stop_sessions`) that do not end where reading stopped (docs/spec/collect.md#live,
/// rule 1). A session claims no second after its socket stopped being read, and the stop pauses each socket for
/// more than the pause limit, so a session of the stop ends more than `PAUSE_LIMIT_MS` before reading resumed. Each
/// session still `open`, or ended later than that, counts. When none does, the sessions that ended in the stop claim
/// together `resumed - ended` each, at least the paused seconds of their sockets: when that sum (with `SLACK_MS`
/// each) is below the rise of the counter, they ended after their sockets stopped being read, and each counts.
/// With no pause (`None`) reading never stopped, against the row: each session that ran up to `start_ms` counts.
/// `None` when no live session ran when ClickHouse stopped: nothing to judge.
pub fn not_ended(
    sessions: &[(bool, u64)],
    stop_ms: u64,
    start_ms: u64,
    pause: Option<&Pause>,
) -> Option<u64> {
    let of_stop: Vec<&(bool, u64)> = sessions
        .iter()
        .filter(|(open, ended)| *open || *ended >= stop_ms)
        .collect();
    if of_stop.is_empty() {
        return None;
    }
    let n = |v: usize| u64::try_from(v).unwrap_or(u64::MAX);
    let Some(p) = pause else {
        return Some(n(of_stop
            .iter()
            .filter(|(open, ended)| *open || *ended > start_ms)
            .count()));
    };
    let late = of_stop
        .iter()
        .filter(|(open, ended)| *open || ended.saturating_add(PAUSE_LIMIT_MS) > p.resumed)
        .count();
    if late > 0 {
        return Some(n(late));
    }
    let claimed_ms: u64 = of_stop
        .iter()
        .map(|(_, ended)| p.resumed.saturating_sub(*ended) + SLACK_MS)
        .sum();
    let short = super::float(claimed_ms) / 1000.0 < p.rise_s;
    Some(if short { n(of_stop.len()) } else { 0 })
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

fn bad(line: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("live session: {line}"))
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
        // The rise up to the resume, from the start of the span on: 893 + 60 s.
        assert_eq!(
            pause(&s, 3_000, 9_000),
            Some(Pause {
                resumed: 6_000,
                rise_s: 953.0
            })
        );
        assert_eq!(pause(&s, 6_500, 9_000), None);
    }

    // Property: a session of the stop counts when it is still open, when it ends within the pause limit of the resume
    // (every session ending when reading resumes fails), and, when none does, each counts when together they claim
    // less than the paused seconds (each ends at the instant the pause limit tripped, 10 s after reading stopped); a
    // session ended before the stop is not of it, and with none of the stop there is nothing to judge. Source of
    // truth: docs/spec/collect.md#live rule 1 applied by hand to the ends written here: 20 sockets stop at 1,000 and
    // resume at 70,000, so the counter rises 20 × 69 s.
    #[test]
    fn a_session_ends_where_reading_stopped() {
        let (stop, start) = (0, 60_000);
        let p = Pause {
            resumed: 70_000,
            rise_s: 20.0 * 69.0,
        };
        let ends = |at: u64| vec![(false, at); 20];
        assert_eq!(not_ended(&ends(1_000), stop, start, Some(&p)), Some(0));
        assert_eq!(not_ended(&ends(70_000), stop, start, Some(&p)), Some(20));
        assert_eq!(not_ended(&ends(65_000), stop, start, Some(&p)), Some(20));
        assert_eq!(not_ended(&ends(11_000), stop, start, Some(&p)), Some(20));
        // One open session: it alone counts.
        let mut one_open = ends(1_000);
        one_open[3] = (true, 0);
        assert_eq!(not_ended(&one_open, stop, start, Some(&p)), Some(1));
        // A session that ended before the stop is not of it; with no session of the stop nothing is judged.
        assert_eq!(not_ended(&[(false, 500)], 1_000, start, Some(&p)), None);
        assert_eq!(not_ended(&[], stop, start, Some(&p)), None);
        // No pause: each session that ran up to the start counts.
        assert_eq!(
            not_ended(&[(false, 1_000), (false, 61_000)], stop, start, None),
            Some(1)
        );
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
