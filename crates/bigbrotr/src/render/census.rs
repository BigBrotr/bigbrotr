//! `bigbrotr census status` (docs/spec/census.md#reading, docs/spec/cli.md#census): the v0.3 lines of the census
//! loop, the registry by state and health, the vantage and the checks, every value a field of
//! `bigbrotr.census.status/1`. Ages are counted to `as_of_ms`, so the text depends on the document alone. The lines of
//! v0.5 (networks, the last 24 h, the write probe, publishing) are not printed.

use std::fmt::Write;

use bigbrotr_census::status::{CensusStatusDoc, RoundStatus};
use bigbrotr_core::doc::{Health, RelayState};

use super::form::{DASH, DOT, between, count, minute, span};
use super::inert::inert_line;
use crate::cli::Style;

/// The column of the line labels, after the indent of two spaces.
const LABEL: usize = 11;
/// The first count of a line is aligned right in this many characters on a terminal: `19,090`.
const COUNT: usize = 6;

/// The text of `census status`; `-q`: the first line alone.
pub(crate) fn status(doc: &CensusStatusDoc, style: &Style) -> String {
    let sep = if style.tty { DOT } else { "\t" };
    let mut s = header(doc, sep);
    if style.quiet {
        return s;
    }
    let n = |v: u64| count(style, v);
    // The first count of a line, aligned under the others on a terminal.
    let first = |v: u64| {
        if style.tty {
            format!("{:>COUNT$}", n(v))
        } else {
            n(v)
        }
    };
    let relays = |state: RelayState, health: Option<Health>| -> u64 {
        doc.relays
            .iter()
            .filter(|r| r.state == state && health.is_none_or(|h| r.health == h))
            .map(|r| r.relays)
            .sum()
    };
    let mut row = |label: &str, parts: &[String]| line(&mut s, style, label, &parts.join(sep));

    let r = &doc.registry;
    row(
        "registry",
        &[
            format!("{} relays", first(r.relays)),
            format!("{} candidates waiting", n(r.candidates)),
            format!("{} expired", n(r.expired)),
            format!("{} aliases", n(r.aliases)),
        ],
    );
    let a = &doc.active;
    row(
        "active",
        &[format!(
            "{} relays on {} addresses and {} CDN addresses",
            first(relays(RelayState::Active, None)),
            n(a.addresses),
            n(a.addresses_cdn)
        )],
    );
    let health = |h: Health| n(relays(RelayState::Active, Some(h)));
    row(
        "",
        &[
            format!("up {}", health(Health::Up)),
            format!("flaky {}", health(Health::Flaky)),
            format!("down {}", health(Health::Down)),
            format!("unknown {}", health(Health::Unknown)),
            format!("refuses this installation {}", n(a.refusing)),
        ],
    );
    row(
        "",
        &[
            format!("paused (rate limit) now {}", n(a.paused)),
            format!(
                "limited rounds in 24 h: {} on {} relays",
                n(a.limited_rounds_24h),
                n(a.limited_relays_24h)
            ),
        ],
    );
    let d = &doc.dormant;
    let dormant = relays(RelayState::Dormant, None);
    row(
        "dormant",
        &[
            format!(
                "{} relays on {} addresses and {} CDN addresses",
                first(dormant),
                n(d.addresses),
                n(d.addresses_cdn)
            ),
            "re-checked daily".to_owned(),
        ],
    );
    // A dormant relay is down from here, or refuses this installation (docs/spec/census.md#life-cycle).
    row(
        "",
        &[
            format!("down {}", n(dormant.saturating_sub(d.refused))),
            format!("refused {}", n(d.refused)),
        ],
    );
    row("blocked", &[first(relays(RelayState::Blocked, None))]);
    let v = &doc.vantage;
    let mut vantage = vec![if v.families.is_empty() {
        DASH.to_owned()
    } else {
        v.families
            .iter()
            .map(|f| inert_line(f))
            .collect::<Vec<_>>()
            .join(" and ")
    }];
    if let Some(g) = &v.geohash {
        vantage.push(format!("g {}", inert_line(g)));
    }
    if let Some(asn) = v.asn {
        vantage.push(format!("AS {asn}"));
    }
    vantage.push("all latencies and \"unreachable\" are from here".to_owned());
    row("vantage", &vantage);
    let c = &doc.checks;
    let mut canary = format!("canary pool of {}", n(c.canary_pool.into()));
    if !c.canary_now.is_empty() {
        // The URLs of relays: text from strangers (docs/spec/security.md#output).
        let now: Vec<String> = c.canary_now.iter().map(|u| inert_line(u)).collect();
        let _ = write!(canary, ", now {}", now.join(", "));
    }
    row(
        "checks",
        &[
            format!("{} rows", n(c.rows)),
            format!("{} rounds unknown", n(c.rounds_unknown)),
            canary,
        ],
    );
    s
}

/// `census · running since 2026-12-02 09:14 UTC · round 1748 (5 min) · open + read every 30 min · last 1 min 52 s`.
fn header(doc: &CensusStatusDoc, sep: &str) -> String {
    let running = match (doc.ok, doc.running_since_ms) {
        (false, _) => "not running".to_owned(),
        (true, None) => "running".to_owned(),
        (true, Some(since)) => format!("running since {} UTC", minute(since)),
    };
    let round = doc.round.as_ref().map_or_else(
        || DASH.to_owned(),
        |r| match r.status {
            RoundStatus::Ok => r.number.to_string(),
            RoundStatus::Unknown => format!("{} unknown", r.number),
        },
    );
    let parts = [
        "census".to_owned(),
        running,
        format!("round {round} ({})", span(doc.round_s * 1_000)),
        format!("open + read every {}", span(doc.open_read_s * 1_000)),
        format!(
            "last {}",
            doc.last_check_ms
                .map_or_else(|| DASH.to_owned(), |t| between(t, doc.as_of_ms))
        ),
    ];
    format!("{}\n", parts.join(sep))
}

/// A line of the body: on a terminal indented two spaces with its label in a column, and a line with no label one
/// space past the counts; in a pipe the label, or `-` for no label, a tab, then the parts.
fn line(s: &mut String, style: &Style, label: &str, text: &str) {
    let _ = if !style.tty {
        writeln!(s, "{}\t{text}", if label.is_empty() { "-" } else { label })
    } else if label.is_empty() {
        writeln!(s, "  {:LABEL$} {text}", "")
    } else {
        writeln!(s, "  {label:<LABEL$}{text}")
    };
}

#[cfg(test)]
mod tests {
    use bigbrotr_census::status::{
        Active, CensusStatusFormat, Checks, Dormant, Registry, RoundItem, StateHealth,
    };
    use bigbrotr_core::doc::Vantage;

    use super::*;

    fn tty() -> Style {
        Style {
            tty: true,
            color: false,
            quiet: false,
        }
    }

    /// The document of the example of docs/spec/census.md#reading, as far as the v0.3 fields reach.
    fn example() -> CensusStatusDoc {
        let pair = |state, health, relays| StateHealth {
            state,
            health,
            relays,
        };
        // 2026-12-02 09:14 UTC, and the read 1 min 52 s after the last check.
        let since = 1_796_202_840_000;
        let as_of = 1_796_854_500_000;
        CensusStatusDoc {
            format: CensusStatusFormat::V1,
            ok: true,
            as_of_ms: as_of,
            running_since_ms: Some(since),
            round: Some(RoundItem {
                number: 1748,
                started_ms: as_of - 400_000,
                finished_ms: as_of - 100_000,
                status: RoundStatus::Ok,
            }),
            round_s: 300,
            open_read_s: 1_800,
            last_check_ms: Some(as_of - 112_000),
            registry: Registry {
                relays: 19_090,
                candidates: 611,
                expired: 2_940,
                aliases: 5_232,
            },
            relays: vec![
                pair(RelayState::Active, Health::Down, 345),
                pair(RelayState::Active, Health::Flaky, 96),
                pair(RelayState::Active, Health::Up, 1_733),
                pair(RelayState::Active, Health::Unknown, 9),
                pair(RelayState::Alias, Health::Unknown, 5_232),
                pair(RelayState::Blocked, Health::Unknown, 3),
                pair(RelayState::Dormant, Health::Down, 16_904),
            ],
            active: Active {
                addresses: 1_186,
                addresses_cdn: 64,
                refusing: 9,
                paused: 4,
                limited_rounds_24h: 1_204,
                limited_relays_24h: 37,
            },
            dormant: Dormant {
                addresses: 9_870,
                addresses_cdn: 412,
                refused: 24,
            },
            vantage: Vantage {
                families: vec!["v4".into(), "v6".into()],
                geohash: Some("u0".into()),
                asn: Some(24_940),
            },
            checks: Checks {
                rows: 265_180,
                rounds_unknown: 0,
                canary_pool: 9,
                canary_now: vec![
                    "wss://nos.lol".into(),
                    "wss://relay.damus.io".into(),
                    "wss://relay.primal.net".into(),
                ],
            },
        }
    }

    // Property: the text of a document is the v0.3 lines of `census status`, line for line, with the counts of the
    // document; the `unknown` health count is the one of the document (the example has 9 there, where the spec's
    // refusing relays are; health counts are what the registry holds). Source of truth: the example of
    // docs/spec/census.md#reading, the v0.3 lines, typed here by hand.
    #[test]
    fn v03_lines() {
        let text = status(&example(), &tty());
        let want = "\
census · running since 2026-12-02 09:14 UTC · round 1748 (5 min) · open + read every 30 min · last 1 min 52 s
  registry   19,090 relays · 611 candidates waiting · 2,940 expired · 5,232 aliases
  active      2,183 relays on 1,186 addresses and 64 CDN addresses
              up 1,733 · flaky 96 · down 345 · unknown 9 · refuses this installation 9
              paused (rate limit) now 4 · limited rounds in 24 h: 1,204 on 37 relays
  dormant    16,904 relays on 9,870 addresses and 412 CDN addresses · re-checked daily
              down 16,880 · refused 24
  blocked         3
  vantage    v4 and v6 · g u0 · AS 24940 · all latencies and \"unreachable\" are from here
  checks     265,180 rows · 0 rounds unknown · canary pool of 9, now wss://nos.lol, wss://relay.damus.io, wss://relay.primal.net
";
        assert_eq!(text, want);
    }

    // Property: a census that does not run, has no round and no check prints `not running` and `—` for each value
    // that is not measured; with the start of the holder hidden it prints `running` with no time; a pipe gets one
    // tab-separated row per line, `-q` the first line alone; a relay URL with a control character prints it as an
    // escape, never as the byte. Source of truth: docs/spec/cli.md#output ("Not measured", pipes, `-q`) and
    // docs/spec/security.md#output, the escapes written here by hand.
    #[test]
    fn not_running_pipe_and_hostile_url() {
        let mut doc = example();
        doc.ok = false;
        doc.running_since_ms = None;
        doc.round = None;
        doc.last_check_ms = None;
        doc.vantage.families.clear();
        let text = status(&doc, &tty());
        assert!(
            text.starts_with(
                "census · not running · round — (5 min) · open + read every 30 min · last —\n"
            ),
            "{text}"
        );
        assert!(text.contains("\n  vantage    — · g u0"), "{text}");
        doc.ok = true;
        assert!(status(&doc, &tty()).starts_with("census · running · round —"));

        let pipe = Style {
            tty: false,
            color: false,
            quiet: false,
        };
        let text = status(&doc, &pipe);
        assert!(
            text.contains(
                "\nregistry\t19090 relays\t611 candidates waiting\t2940 expired\t5232 aliases\n"
            ),
            "{text}"
        );
        assert!(text.contains("\n-\tdown 16880\trefused 24\n"), "{text}");
        assert!(text.contains("\nblocked\t3\n"), "{text}");
        let quiet = Style {
            quiet: true,
            ..tty()
        };
        assert_eq!(status(&doc, &quiet).lines().count(), 1);

        doc.checks.canary_now = vec!["wss://evil.example\u{1b}[2J\u{202e}".into()];
        let text = status(&doc, &tty());
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{202e}'),
            "{text:?}"
        );
        assert!(
            text.contains("now wss://evil.example\\u{001b}[2J\\u{202e}\n"),
            "{text}"
        );
    }
}
