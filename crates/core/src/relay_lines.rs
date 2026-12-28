//! The refusal, `limited` and pace lines of a relay (docs/spec/census.md#reading), in their exact text: one place for
//! every surface that prints them. They are built from the relay document alone, so a surface says what `--json` says;
//! which words a run of refusals has is the rule of `core::relay_state::words`.

use crate::doc::{Limited, Pace, Refused};
use crate::relay_state::Words;

// docs/spec/cli.md#output.
/// How a surface writes the values of a line.
pub struct Form {
    /// The UTC day of a time in ms: `2026-11-02`.
    pub day: fn(i64) -> String,
    /// The UTC time of day of a time in ms: `14:32:10`.
    pub clock: fn(i64) -> String,
    pub count: fn(u64) -> String,
    /// A window word of a document (`24h`): `24 h`.
    pub window: fn(&str) -> String,
    /// A text that the relay sent, or that names it: inert on the surface.
    pub inert: fn(&str) -> String,
}

/// The words of a run of 7 days or more.
const REFUSES: &str = "refuses this installation";

/// What the relay said last in its run of refusals: `HTTP 403`.
pub fn said(r: &Refused) -> String {
    match r.answer.as_ref().map(|a| (a.http_status, a.blocked)) {
        Some((Some(status), _)) => format!("HTTP {status}"),
        Some((None, true)) => "blocked".to_owned(),
        Some((None, false)) => "a rate-limited answer".to_owned(),
        None => "an answer that is not stored".to_owned(),
    }
}

/// The refusal line; `None` with no run of refusals. While no pause runs the line names none: the next connection of
/// a role is free to go.
pub fn refused(r: &Refused, form: &Form) -> Option<String> {
    let words = r.words?;
    let answer = r.answer.as_ref();
    let http = said(r);
    let retry = answer.and_then(|a| a.retry_after.as_deref());
    let since = r.since_ms.map(form.day).unwrap_or_default();
    let until = r.paused_until_ms.map(form.clock);
    Some(match words {
        Words::Paused => {
            let until = until.map_or_else(String::new, |t| format!(" until {t}"));
            let retry = retry.map_or_else(String::new, |v| {
                format!(" with Retry-After {}", (form.inert)(v))
            });
            format!("waiting (rate limit){until} ({http}{retry})")
        }
        Words::Refuses => {
            let retry = retry.map_or("", |_| " with Retry-After");
            let until = until.map_or_else(String::new, |t| format!("; host paused until {t}"));
            format!("{REFUSES} since {since} ({http}{retry}{until})")
        }
        Words::RefusesDaily => {
            format!("{REFUSES} since {since} ({http}; one connection a day)")
        }
        Words::BotProtection => {
            let cf = answer
                .and_then(|a| a.cf_mitigated.as_deref())
                .map_or_else(String::new, |v| {
                    format!(", cf-mitigated {}", (form.inert)(v))
                });
            format!(
                "blocked by the CDN's bot protection since {since} (HTTP 403{cf}; one connection a day)"
            )
        }
    })
}

/// The `limited` line: the limited rounds of the window and the answer of the last one; `None` with no limited round.
pub fn limited(l: &Limited, form: &Form) -> Option<String> {
    let answer = l.answer.as_ref()?;
    let said = match (answer.http_status, answer.retry_after.as_deref()) {
        (Some(status), Some(retry)) => {
            format!("HTTP {status} with Retry-After {}", (form.inert)(retry))
        }
        (Some(status), None) => format!("HTTP {status} without Retry-After"),
        (None, _) => serde_json::to_value(answer.reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
    };
    let rounds = if l.count == 1 { "round" } else { "rounds" };
    Some(format!(
        "{} {rounds} in {}: new connections fail while the sockets of this installation get answers ({said})",
        (form.count)(l.count),
        (form.window)(&l.last)
    ))
}

/// The `pace` line: only when the host lengthened the interval of the census check.
pub fn pace(p: &Pace, form: &Form) -> Option<String> {
    // The interval of a host is a multiple of 30 min, a step of the retry ladder one of 15 min.
    let span = |s: u32| match (s / 3_600, s % 3_600) {
        (0, _) => format!("{} min", s / 60),
        (h, 0) => format!("{h} h"),
        (h, _) => format!("{h}.5 h"),
    };
    p.stretched.then(|| {
        format!(
            "checked every {}, not every {}: host {} has {} active relays (the census opens at most {} new connections \
             an hour to a host)",
            span(p.interval_s),
            span(p.base_interval_s),
            (form.inert)(&p.host),
            (form.count)(p.host_active_relays),
            p.host_ceiling_per_h
        )
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use crate::doc::{LimitedAnswer, LimitedRounds, PaceFields, RefusedAnswer, RefusedBy};
    use crate::relay_state::CheckReason;

    use super::*;

    const SPEC: &str = include_str!("../../../docs/spec/census.md");
    /// 2026-11-02 00:00:00 and 14:32:10 UTC, the two times of the lines of the specification.
    const DAY: i64 = 1_793_577_600_000;
    const CLOCK: i64 = 1_793_629_930_000;

    const FORM: Form = Form {
        day: |ms| {
            assert_eq!(ms, DAY);
            "2026-11-02".to_owned()
        },
        clock: |ms| {
            assert_eq!(ms, CLOCK);
            "14:32:10".to_owned()
        },
        count: |n| n.to_string(),
        window: |w| w.replace('h', " h"),
        inert: |s| s.replace(char::is_control, "?"),
    };

    /// The lines of docs/spec/census.md#reading with the label `label`, in their order.
    fn lines(label: &str) -> Vec<&'static str> {
        let label = format!("{label:<10}");
        SPEC.lines()
            .filter_map(|l| l.strip_prefix(label.as_str()))
            .collect()
    }

    fn run(words: Words, status: u16, retry: Option<&str>, cf: Option<&str>) -> Refused {
        Refused {
            last: "7d".into(),
            count: 12,
            last_ms: Some(CLOCK),
            paused_until_ms: Some(CLOCK),
            since_ms: Some(DAY),
            by: RefusedBy::default(),
            login_ms: None,
            words: Some(words),
            answer: Some(RefusedAnswer {
                blocked: false,
                http_status: Some(status),
                retry_after: retry.map(str::to_owned),
                server: None,
                cf_mitigated: cf.map(str::to_owned),
                via: None,
            }),
        }
    }

    // Property: each refusal line equals the line of the specification byte for byte; a run whose last answer is HTTP
    // 403 after another refusal does not say "one connection a day", which it does not get; no run has no line, a run
    // with no pause in force names none, and a header of the relay goes through the inert form of the surface. Source
    // of truth: the `refused` lines of docs/spec/census.md#reading, read from the file.
    #[test]
    fn refused_lines() {
        let spec = lines("refused");
        assert_eq!(spec.len(), 5, "{spec:?}");
        let line = |r: &Refused| refused(r, &FORM).unwrap();
        assert_eq!(line(&run(Words::Paused, 429, Some("600"), None)), spec[0]);
        assert_eq!(line(&run(Words::Refuses, 429, Some("600"), None)), spec[1]);
        assert_eq!(line(&run(Words::RefusesDaily, 403, None, None)), spec[2]);
        assert_eq!(
            line(&run(Words::RefusesDaily, 402, None, None)),
            spec[2].replace("403", "402")
        );
        let mut blocked = run(Words::RefusesDaily, 403, None, None);
        let answer = blocked.answer.as_mut().unwrap();
        (answer.http_status, answer.blocked) = (None, true);
        assert_eq!(line(&blocked), spec[3]);
        assert_eq!(
            line(&run(Words::BotProtection, 403, None, Some("challenge"))),
            spec[4]
        );

        assert_eq!(
            line(&run(Words::Refuses, 403, None, None)),
            "refuses this installation since 2026-11-02 (HTTP 403; host paused until 14:32:10)"
        );
        let free = |words| Refused {
            paused_until_ms: None,
            ..run(words, 429, None, None)
        };
        assert_eq!(
            line(&free(Words::Paused)),
            "waiting (rate limit) (HTTP 429)"
        );
        assert_eq!(
            line(&free(Words::Refuses)),
            "refuses this installation since 2026-11-02 (HTTP 429)"
        );
        let none = Refused {
            words: None,
            since_ms: None,
            ..run(Words::Paused, 429, None, None)
        };
        assert_eq!(refused(&none, &FORM), None);
        let hostile = run(Words::Paused, 429, Some("6\u{1b}00"), None);
        assert!(line(&hostile).ends_with("(HTTP 429 with Retry-After 6?00)"));
    }

    // Property: the `limited` and `pace` lines equal those of the specification byte for byte, with "round" for one
    // round and the reason word for an answer with no HTTP status; no limited round and an interval that the host
    // did not lengthen have no line. Source of truth: the two lines of docs/spec/census.md#reading, read from
    // the file.
    #[test]
    fn limited_and_pace_lines() {
        let rounds = |count, reason, http_status, retry: Option<&str>| {
            let answer = (count > 0).then(|| LimitedAnswer {
                reason,
                http_status,
                retry_after: retry.map(str::to_owned),
            });
            let l = Limited::try_from(LimitedRounds {
                last: "24h".into(),
                count,
                answer,
            });
            limited(&l.unwrap(), &FORM)
        };
        let http = CheckReason::Http;
        let spec = lines("limited");
        assert_eq!(spec.len(), 1, "{spec:?}");
        assert_eq!(rounds(12, http, Some(503), None).as_deref(), Some(spec[0]));
        assert!(
            rounds(1, http, Some(503), Some("30"))
                .is_some_and(|l| l.starts_with("1 round in 24 h: ")
                    && l.ends_with("(HTTP 503 with Retry-After 30)"))
        );
        assert!(
            rounds(2, CheckReason::Timeout, None, None).is_some_and(|l| l.ends_with("(timeout)"))
        );
        assert_eq!(rounds(0, http, None, None), None);

        let paced = |interval_s, stretched| {
            let p = Pace::try_from(PaceFields {
                interval_s,
                base_interval_s: 1_800,
                stretched,
                host: "relay.example.com".into(),
                host_active_relays: 40,
                host_ceiling_per_h: 10,
            });
            pace(&p.unwrap(), &FORM)
        };
        let spec = lines("pace");
        assert_eq!(spec.len(), 1, "{spec:?}");
        assert_eq!(paced(27_000, true).as_deref(), Some(spec[0]));
        assert_eq!(paced(1_800, false), None);
    }
}
