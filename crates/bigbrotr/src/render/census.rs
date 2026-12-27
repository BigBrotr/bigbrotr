//! `bigbrotr status census` (docs/spec/census.md#reading): the census loop, the registry by state, health and network,
//! the vantage, what changed in a day, the write probe, publication and the canary, every value a field of
//! `bigbrotr.status.census/1`. Ages are counted to `as_of_ms`, so the text depends on the document alone.

use bigbrotr_census::status::{CensusStatusDoc, RoundStatus};
use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::service::Service;

use super::form::{DASH, age, age_between, count, counted, minute, on_addresses, word};
use super::inert::inert_line;
use super::mark::Mark;
use super::screen::Screen;
use super::status::{LABEL, Next, answer as answered, relays};
use crate::cli::Style;

/// The text of `status census`; `-q`: the line of the loop alone.
pub(crate) fn status(doc: &CensusStatusDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let n = |v: u64| count(style, v);
    let of = |state: RelayState, health: Option<Health>| -> u64 {
        doc.relays
            .iter()
            .filter(|r| r.state == state && (health.is_none() || r.health == health))
            .map(|r| r.relays)
            .sum()
    };
    let active = of(RelayState::Active, None);
    let in_health = |h: Health| of(RelayState::Active, Some(h));
    let parts = [Health::Up, Health::Down, Health::Unknown].map(in_health);
    let (sentence, next) = answer(doc, style, parts[0], parts.iter().sum());
    let own = "bigbrotr status census";
    answered(&mut s, doc.verdict.as_ref(), own, &sentence, next);
    head(&mut s, doc, style);
    let r = &doc.registry;
    s.row(
        "registry",
        &[vec![
            relays(style, r.relays),
            format!(
                "{} waiting",
                counted(style, r.candidates, "candidate", "candidates")
            ),
            format!("{} expired", n(r.expired)),
            counted(style, r.aliases, "alias", "aliases"),
        ]],
    );
    let a = &doc.active;
    s.row(
        "active",
        &[
            vec![format!(
                "{} {}",
                relays(style, active),
                on_addresses(style, a.addresses, a.addresses_cdn)
            )],
            match parts.iter().sum::<u64>() {
                0 if active > 0 => vec!["health not measured".to_owned()],
                _ => words(style, parts, a.refusing),
            },
            vec![
                format!("wait (rate limit) now {}", n(a.paused)),
                format!(
                    "limited rounds in 24 h: {} on {}",
                    n(a.limited_rounds_24h),
                    relays(style, a.limited_relays_24h)
                ),
            ],
        ],
    );
    let d = &doc.dormant;
    let dormant = of(RelayState::Dormant, None);
    s.row(
        "dormant",
        &[
            vec![format!(
                "{} {}",
                relays(style, dormant),
                on_addresses(style, d.addresses, d.addresses_cdn)
            )],
            // A dormant relay is down from here, or refuses this installation (docs/spec/census.md#life-cycle).
            vec![
                "checked once a day".to_owned(),
                format!("down {}", n(dormant.saturating_sub(d.refused))),
                format!("refuse {}", n(d.refused)),
            ],
        ],
    );
    s.row(
        "blocked",
        &[vec![relays(style, of(RelayState::Blocked, None))]],
    );
    for of in &doc.networks {
        let known = |name: &str, n: Option<u64>| n.map(|n| format!("{name} {}", count(style, n)));
        let mut facts: Vec<String> = [known("up", of.up), known("down", of.down)]
            .into_iter()
            .flatten()
            .collect();
        facts.push(format!("dormant {}", n(of.dormant)));
        let open = of.open_p50_ms.map(|ms| format!("{} ms", n(ms.into())));
        facts.push(format!("median open {}", open.unwrap_or(DASH.to_owned())));
        s.row(&word(&of.network), &[facts]);
    }
    let v = &doc.vantage;
    let mut vantage = vec![if v.families.is_empty() {
        DASH.to_owned()
    } else {
        let families: Vec<String> = v.families.iter().map(|f| inert_line(f)).collect();
        families.join(" and ")
    }];
    vantage.extend(
        v.geohash
            .as_ref()
            .map(|g| format!("geohash {}", inert_line(g))),
    );
    vantage.extend(v.asn.map(|asn| format!("AS {asn}")));
    s.row(
        "vantage",
        &[
            vantage,
            vec!["every latency and \"unreachable\" is from here".to_owned()],
        ],
    );
    let c = &doc.checks;
    s.row(
        "checks",
        &[vec![
            counted(style, c.rows, "row", "rows"),
            format!("rounds unknown {}", n(c.rounds_unknown)),
        ]],
    );
    outward(&mut s, doc, style);
    if !style.detail {
        return s.end();
    }
    // The URLs of relays: text from strangers (docs/spec/security.md#output).
    let now = c.canary_now.iter().map(|url| inert_line(url));
    let pool = format!(
        "pool of {}{}",
        n(c.canary_pool.into()),
        if c.canary_now.is_empty() {
            ""
        } else {
            ", asked now:"
        }
    );
    s.row("canary", &[vec![pool], now.collect()]);
    s.end()
}

/// What changed in 24 h, the URLs that turned out to be no relay, the write probe and publication, each with the key
/// that turns it on while it is off.
fn outward(s: &mut Screen<'_>, doc: &CensusStatusDoc, style: &Style) {
    let n = |v: u64| count(style, v);
    let day = &doc.last_24h;
    s.row(
        "last 24 h",
        &[
            vec![
                format!("discovered {}", n(day.discovered)),
                format!("validated {}", n(day.validated)),
                format!("aliases found {}", n(day.aliases_found)),
            ],
            vec![
                format!("went down {}", n(day.went_down)),
                format!("came back {}", n(day.came_back)),
            ],
        ],
    );
    if !doc.no_relay_30d.is_empty() {
        let urls = doc.no_relay_30d.iter().map(|r| r.urls).sum();
        let mut facts = vec![format!("{} in 30 d", counted(style, urls, "URL", "URLs"))];
        let reasons = doc.no_relay_30d.iter();
        facts.extend(reasons.map(|r| format!("{} {}", inert_line(&r.reason), n(r.urls))));
        s.row("no relay", &[facts]);
    }
    let p = &doc.probe;
    s.row(
        "probe",
        &[match p.on {
            false => vec!["off (write_probe = false)".to_owned()],
            true => {
                let [relays, ok, fail, skip, unknown] = [
                    p.relays_24h,
                    p.ok_24h,
                    p.fail_24h,
                    p.skip_24h,
                    p.unknown_24h,
                ]
                .map(Option::unwrap_or_default);
                let not_ok = fail.saturating_add(skip).saturating_add(unknown);
                vec![
                    "on".to_owned(),
                    format!("24 h: {} written", super::status::relays(style, relays)),
                    format!("write ok {}", n(ok)),
                    format!("not ok {}", n(not_ok)),
                ]
            }
        }],
    );
    let p = &doc.publish;
    if !p.on {
        let off = "off ([census.publish] enabled = false)".to_owned();
        return s.row("publish", &[vec![off]]);
    }
    let [events, acknowledged, waiting, silent] =
        [p.events, p.acknowledged, p.waiting, p.not_announced].map(Option::unwrap_or_default);
    let kept = counted(style, events, "event", "events");
    let silent_relays = counted(style, silent, "active relay", "active relays");
    s.row(
        "publish",
        &[
            vec![
                "on".to_owned(),
                format!("{kept} kept"),
                format!("{} of their sends acknowledged", n(acknowledged)),
                format!("{} waiting", n(waiting)),
            ],
            (silent > 0)
                .then(|| {
                    let why = "checked less often than every 2 h, no live socket";
                    format!("{silent_relays} not announced: {why}")
                })
                .into_iter()
                .collect(),
        ],
    );
}

/// `up 1,829 · down 345 · not checked yet 12 · refuse 9`: the parts of the relays that the census measures, from
/// `[up, down, unknown]` and those of `unknown` that refuse this installation. The last two are left out at 0.
pub(super) fn words(style: &Style, [up, down, unknown]: [u64; 3], refusing: u64) -> Vec<String> {
    let waits = unknown.saturating_sub(refusing);
    let some = |name: &str, n: u64| (n > 0).then(|| format!("{name} {}", count(style, n)));
    [
        Some(format!("up {}", count(style, up))),
        Some(format!("down {}", count(style, down))),
        some("not checked yet", waits),
        some("refuse", refusing),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Whether the census runs, and how many of the relays that it checks are up.
fn answer(doc: &CensusStatusDoc, style: &Style, up: u64, active: u64) -> (String, Next) {
    if !doc.ok {
        let why = "Census does not run: no relay is checked.";
        return (why.to_owned(), Next::Run(vec![Service::Census.start()]));
    }
    match (doc.last_check_ms, &doc.round) {
        (Some(_), Some(round)) if round.status == RoundStatus::Unknown => {
            let why = "The last round judged no relay: this host had no working network. Look at its network.";
            (why.to_owned(), Next::Said)
        }
        (Some(at), _) => {
            let why = format!(
                "{} of {} up; the last check was {} ago.",
                count(style, up),
                counted(style, active, "active relay is", "active relays are"),
                age_between(at, doc.as_of_ms)
            );
            (why, Next::Nothing)
        }
        (None, _) => {
            let why = "Census runs, and has not checked a relay yet.";
            (why.to_owned(), Next::Nothing)
        }
    }
}

/// The loop: whether it runs, its last check, its round and its pace.
fn head(s: &mut Screen<'_>, doc: &CensusStatusDoc, style: &Style) {
    let last = match doc.last_check_ms {
        Some(at) => format!("last check {} ago", age_between(at, doc.as_of_ms)),
        None => "no check yet".to_owned(),
    };
    let mut loop_facts: Vec<String> = doc
        .running_since_ms
        .filter(|_| doc.ok)
        .map(|since| format!("since {} UTC", minute(since)))
        .into_iter()
        .collect();
    loop_facts.push(last);
    let pace = vec![
        match &doc.round {
            Some(round) => format!("round {}", round.number),
            None => "no round has ended yet".to_owned(),
        },
        format!("a round is {}", age(doc.round_s.saturating_mul(1_000))),
        format!(
            "open + read every {}",
            age(doc.open_read_s.saturating_mul(1_000))
        ),
    ];
    let unknown = doc
        .round
        .as_ref()
        .filter(|round| round.status == RoundStatus::Unknown)
        .map(|_| {
            format!(
                "the last round is unknown: it judged no relay {}",
                style.attention()
            )
        });
    let (mark, word) = if doc.ok {
        (Mark::Full, "running")
    } else {
        (Mark::Ring, "not running")
    };
    s.state(
        "census",
        mark,
        word,
        &[loop_facts, pace, unknown.into_iter().collect()],
    );
}

#[cfg(test)]
pub(super) mod tests {
    use bigbrotr_census::status::{
        Active, CensusStatusFormat, Checks, Dormant, Last24h, NetworkRelays, Probe, Publish,
        Registry, RoundItem, StateHealth,
    };
    use bigbrotr_core::doc::{Network, Vantage, Verdict};

    use super::*;

    fn tty() -> Style {
        Style {
            tty: true,
            color: false,
            quiet: false,
            detail: false,
            cite: false,
            width: 80,
        }
    }

    /// The document of the example of docs/spec/census.md#reading.
    pub(in crate::render) fn example() -> CensusStatusDoc {
        let pair = |state, health, relays| StateHealth {
            state,
            health: Some(health),
            relays,
        };
        // 2026-12-02 09:14 UTC, and the read 1 min 52 s after the last check.
        let since = 1_796_202_840_000;
        let as_of = 1_796_854_500_000;
        CensusStatusDoc {
            format: CensusStatusFormat::V1,
            ok: true,
            as_of_ms: as_of,
            verdict: Some(Verdict::ok()),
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
                pair(RelayState::Active, Health::Up, 1_829),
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
            networks: vec![
                NetworkRelays {
                    network: Network::Clearnet,
                    up: Some(1_712),
                    down: Some(331),
                    unknown: Some(9),
                    refusing: 9,
                    dormant: 16_612,
                    open_p50_ms: Some(188),
                },
                NetworkRelays {
                    network: Network::Tor,
                    up: Some(21),
                    down: Some(14),
                    unknown: Some(0),
                    refusing: 0,
                    dormant: 292,
                    open_p50_ms: Some(1_910),
                },
            ],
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
            no_relay_30d: Vec::new(),
            last_24h: Last24h {
                discovered: 525,
                validated: 61,
                aliases_found: 212,
                went_down: 38,
                came_back: 44,
            },
            probe: Probe {
                on: false,
                relays_24h: None,
                ok_24h: None,
                fail_24h: None,
                skip_24h: None,
                unknown_24h: None,
            },
            publish: Publish {
                on: false,
                events: None,
                acknowledged: None,
                waiting: None,
                not_announced: None,
            },
        }
    }

    // Property: a census that does not run says so, when it checked last and the command that starts it, and `—`
    // for a value that is not measured; one with no round and no check says so; a pipe gets one tab-separated row per
    // line, `-q` the first line alone; a relay URL with a control character prints it as an escape, never as the byte.
    // Source of truth: docs/spec/cli.md#output ("Not measured", pipes, `-q`), docs/spec/census.md#reading and
    // docs/spec/security.md#output, the escapes written here by hand.
    #[test]
    fn not_running_pipe_and_hostile_url() {
        let mut doc = example();
        doc.ok = false;
        doc.running_since_ms = None;
        doc.vantage.families.clear();
        let text = status(&doc, &tty());
        assert!(
            text.starts_with(
                "Census does not run: no relay is checked.\nfix: docker compose up -d --no-recreate census\n\
                 census    ○ not running last check 1 min ago\n                      round 1748 · "
            ),
            "{text}"
        );
        assert!(text.contains("\nvantage   — · geohash u0"), "{text}");
        doc.ok = true;
        doc.round = None;
        doc.last_check_ms = None;
        let text = status(&doc, &tty());
        assert!(
            text.starts_with(
                "Census runs, and has not checked a relay yet. Nothing to do.\n\
                 census    ● running   no check yet\n                      no round has ended yet · "
            ),
            "{text}"
        );
        assert!(!text.contains("fix: "), "{text}");

        let pipe = Style {
            tty: false,
            color: false,
            quiet: false,
            detail: false,
            cite: false,
            width: 80,
        };
        let text = status(&doc, &pipe);
        for line in [
            "registry\t19090 relays\t611 candidates waiting\t2940 expired\t5232 aliases",
            "blocked\t3 relays",
        ] {
            assert!(text.contains(&format!("\n{line}\n")), "{line}: {text}");
        }
        assert!(text.contains("\tdown 16880\trefuse 24\n"), "{text}");
        let quiet = Style {
            quiet: true,
            ..tty()
        };
        assert_eq!(status(&doc, &quiet).lines().count(), 1);

        doc.checks.canary_now = vec!["wss://evil.example\u{1b}[2J\u{202e}".into()];
        let text = status(
            &doc,
            &Style {
                detail: true,
                ..tty()
            },
        );
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{202e}'),
            "{text:?}"
        );
        assert!(
            text.contains("\n          wss://evil.example\\u{001b}[2J\\u{202e}\n"),
            "{text}"
        );
    }
}
