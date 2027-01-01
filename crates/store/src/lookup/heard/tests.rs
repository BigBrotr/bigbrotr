use serde_json::json;

use super::*;

const NOW: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;

// Property: a relay is heard since the start of its newest live reading, when its socket is connected, that reading is open,
// was begun by the run of collect that ticks now, and that run was not stopped; else nothing says so. Source of truth: the
// cases by hand.
#[test]
fn heard_since_by_the_table() {
    // collect began an hour ago and ticked 5 s ago
    let run = json!({ "at_ms": NOW - 5_000, "since_ms": NOW - 60 * MINUTE });
    let with = |key: &str, value: serde_json::Value| {
        let mut run = run.clone();
        run[key] = value;
        json!({ "collect": run })
    };
    let now = json!({ "collect": run });
    let silent = with("at_ms", json!(NOW - STALE_MS - 1));
    let late = with("at_ms", json!(NOW - STALE_MS));
    let stopped = with("stopped", json!(true));
    // it started again 2 s ago and gave no tick yet
    let again = with("started_ms", json!(NOW - 2_000));
    let (open, ended) = (true, false);
    for (case, stages, newest, is_heard) in [
        ("it goes on", &now, Some((30, open)), true),
        ("begun with collect", &now, Some((60, open)), true),
        (
            "it ended, and the next one has no row yet",
            &now,
            Some((30, ended)),
            false,
        ),
        (
            "a kill cut it, and collect runs again",
            &now,
            Some((61, open)),
            false,
        ),
        ("never heard", &now, None, false),
        ("the last tick in time", &late, Some((30, open)), true),
        ("collect was killed", &silent, Some((30, open)), false),
        ("collect was stopped", &stopped, Some((30, open)), false),
        (
            "of the run before, at a new start",
            &again,
            Some((30, open)),
            false,
        ),
        ("of the new start", &again, Some((0, open)), true),
        ("collect never ran", &json!({}), Some((30, open)), false),
    ] {
        let newest = newest.map(|(minutes, is_open)| LiveReading {
            started_ms: NOW - minutes * MINUTE,
            is_open,
            with_auth: false,
        });
        let got = |socket| goes_on(socket, newest, Run::of(stages), NOW);
        assert_eq!(
            got(Some(Socket::Connected)),
            newest.filter(|_| is_heard),
            "{case}"
        );
        for socket in [None, Some(Socket::Backoff), Some(Socket::Probe)] {
            assert_eq!(got(socket), None, "{case}, {socket:?}");
        }
    }
}
