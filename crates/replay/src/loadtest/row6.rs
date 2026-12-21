//! Load test row 6 (docs/spec/code.md#load-row6): `bigbrotr maintain rebuild id_index` (docs/spec/cli.md#rebuild)
//! while the fed relays feed 10 × live, on the stack of the steps. Its measures: the live p95 over the rebuild, the
//! writer rate over live in that window, and whether the window holds the whole rebuild.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use super::feed::{self, Source};
use super::row0::Completeness;
use super::{DURING, LIVE_EVENTS_PER_S, RECORD, Run, float, live_lag, now_ms};

/// The rate of the row, × live (docs/EXIT.md#load-test, row 6).
pub const X: u32 = 10;
/// The feed runs this much above `X`: the row judges the writer rate that it measures, `live_x`, at least `X`, and a
/// feed of exactly `X` measured 9.999 with collect keeping up, by the edges of the window
/// (docs/spec/code.md#load-row6).
const FEED_ABOVE: f64 = 1.01;
/// The feed goes on in pieces of this length after the step, until the rebuild ends.
const PIECE: Duration = Duration::from_secs(10);

/// What row 6 measured, beside its row 0.
#[derive(Clone, Debug, Default)]
pub struct Row6 {
    /// The live p95 in seconds over the window of the rebuild; `None` with no live copy in it.
    pub live_p95_s: Option<f64>,
    /// The events written in that window a second, over 1 × live.
    pub live_x: f64,
    /// The rebuild started and ended with exit 0 inside the feed: the window holds all of it.
    pub covered: bool,
    /// The seconds of the window: the rebuild, or the rebuild up to the end of the feed.
    pub window_s: f64,
    /// How the rebuild ended: `exit 0`, an exit with the last line it wrote, or stopped at the end of the row.
    pub ended: String,
    pub completeness: Completeness,
}

/// `covered` of `Row6`: the rebuild ended with exit 0 at `ended_ms`, no later than the end of the feed `feed_end_ms`.
pub fn covered(ok: bool, ended_ms: u64, feed_end_ms: u64) -> bool {
    ok && ended_ms <= feed_end_ms
}

/// `live_x` of `Row6`: `events` written in `seconds`, a second, over 1 × live; 0 for an empty window.
pub fn live_x(events: f64, seconds: f64) -> f64 {
    if seconds > 0.0 {
        events / seconds / LIVE_EVENTS_PER_S
    } else {
        0.0
    }
}

/// Row 6 at `X` × live (`FEED_ABOVE` more): half of `step_s` first, so the rebuild reads months that hold the events
/// of the row; then the rebuild starts in a container of the image of collect (`migrate`, with the admin URL of
/// ClickHouse) and the feed runs to the end of the step, and on until the rebuild ends, at most `2 × step_s` in all.
/// A rebuild that is still running then is stopped (`docker rm -f`), so it writes nothing into the rows after it.
pub(super) async fn run(run: &mut Run<'_>, source: &mut Source, step_s: u64) -> io::Result<Row6> {
    let rate = f64::from(X) * FEED_ABOVE * LIVE_EVENTS_PER_S;
    let t0 = now_ms();
    let half = step_s / 2;
    feed::feed(run.net, source, rate, Duration::from_secs(half)).await;
    let name = format!("{}-rebuild", run.stack.project());
    let child = run
        .stack
        .command(&[
            "run",
            "--rm",
            "--no-deps",
            "-T",
            "--name",
            &name,
            "migrate",
            "maintain",
            "rebuild",
            "id_index",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let r0 = now_ms();
    let waiter = tokio::task::spawn_blocking(move || (child.wait_with_output(), now_ms()));
    feed::feed(run.net, source, rate, Duration::from_secs(step_s - half)).await;
    let limit = t0 + 2 * step_s * 1000;
    while !waiter.is_finished() && now_ms() < limit {
        let left = Duration::from_millis(limit.saturating_sub(now_ms())).min(PIECE);
        feed::feed(run.net, source, rate, left).await;
    }
    let t1 = now_ms();
    let stopped = !waiter.is_finished();
    if stopped {
        // Its client waits on the container, so removing it ends the wait.
        std::process::Command::new("docker")
            .args(["rm", "-f", &name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
    }
    let (out, r1) = waiter.await.map_err(io::Error::other)?;
    let out = out?;
    let ok = out.status.success() && !stopped;
    let end = r1.min(t1);
    let ended = if stopped {
        format!("still running at the end of the row ({} s)", 2 * step_s)
    } else if ok {
        "exit 0".to_owned()
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        format!(
            "{}: {}",
            out.status,
            err.lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
        )
    };
    let (completeness, _, _) = run.settle(DURING + 6, t0, "1").await?;
    let events = run.ch.number(&format!(
        "SELECT uniqExact(id) FROM {RECORD}.sightings FINAL WHERE src = 0 \
         AND first_seen >= fromUnixTimestamp64Milli({r0}) AND first_seen < fromUnixTimestamp64Milli({end})"
    ))?;
    let window_s = float(end.saturating_sub(r0)) / 1000.0;
    Ok(Row6 {
        live_p95_s: live_lag(&run.ch, 0.95, r0, end, "1")?,
        live_x: live_x(events, window_s),
        covered: covered(ok, r1, t1),
        window_s,
        ended,
        completeness,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the window holds the whole rebuild only when the rebuild ended with exit 0 no later than the end of
    // the feed; the writer rate over live is the events of the window a second over 1 × live of
    // docs/spec/flow.md#load-test (10 M events a day), 0 for an empty window. Source of truth: the cases written here.
    #[test]
    fn covered_and_live_x() {
        assert!(covered(true, 10_000, 10_000));
        assert!(!covered(true, 10_001, 10_000));
        assert!(!covered(false, 5_000, 10_000));
        let ten_x = 10.0 * 10_000_000.0 / 86_400.0;
        assert!((live_x(ten_x * 30.0, 30.0) - 10.0).abs() < 1e-9);
        assert!(live_x(5.0, 0.0).abs() < f64::EPSILON);
    }
}
