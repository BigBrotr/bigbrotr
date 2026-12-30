//! The facts of a relay as the list of relays, the page of one relay and the comparison write them: one form for each
//! field of the documents, with its base beside it (docs/spec/web.md#conventions).

use askama::Template;
use bigbrotr_core::doc::{
    Asks, DmWithoutAuth, Health, History, HistoryReach, KindRange, MissingWord, Network,
    OpenSuccess, Reach, RelayAccess, RelayCountsDoc, RelayKeeps, RelayReach, Removals,
    RetentionEntry, SeenOnNoOther, Vantage, software_name,
};
use bigbrotr_core::relay_lines::Form;
use bigbrotr_core::relay_state::Failing;

use super::fmt::{self, To};
use super::html::Html;
use super::question;
use super::state::{self, Lens};

/// What the health word says, for a reader who has not met it.
pub(super) const HEALTH: &str = "The word that the census wrote: up when the relay answered and no 3 rounds in a row \
     failed since; down after 3 failed rounds in a row (unreachable from this installation); unknown with no round yet, \
     or when the last check is older than 3 times its interval. Latency never enters it.";

/// Parts of a line that is made of words and values: `open 88 ms · read 131 ms`.
#[derive(Template)]
#[template(source = "{% for part in parts %}{{ part }}{% endfor %}", ext = "html")]
struct Joined<'a> {
    parts: &'a [Html],
}

pub(super) fn joined(parts: &[Html]) -> Html {
    Html::of(&Joined { parts })
}

/// The parts of one line with a dot between them.
pub(super) fn dotted(parts: &[Html]) -> Html {
    #[derive(Template)]
    #[template(
        source = "{% for part in parts %}{% if !loop.first %}&nbsp;· {% endif %}{{ part }}{% endfor %}",
        ext = "html"
    )]
    struct Dotted<'a> {
        parts: &'a [Html],
    }
    Html::of(&Dotted { parts })
}

/// `words` with `value` in the place of the first `{}`.
pub(super) fn with(words: &str, value: Html) -> Html {
    let (before, after) = words.split_once("{}").unwrap_or((words, ""));
    joined(&[fmt::said(before), value, fmt::said(after)])
}

/// A value and, under it, what it is of. `title`: what the base leaves out.
pub(super) fn based(value: Html, base: Html, title: Option<String>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(title) = title %}<span title="{{ title }}">{{ value }}</span>{% else %}{{ value }}{% endif %} <span class="under">{{ base }}</span>"#,
        ext = "html"
    )]
    struct Based {
        value: Html,
        base: Html,
        title: Option<String>,
    }
    Html::of(&Based { value, base, title })
}

fn titled(value: Html, title: String) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<span title="{{ title }}">{{ value }}</span>"#,
        ext = "html"
    )]
    struct Titled {
        value: Html,
        title: String,
    }
    Html::of(&Titled { value, title })
}

/// `88 ms`, `1.9 s`: a time of the network.
pub(super) fn latency(ms: u64) -> Html {
    if ms < 1_000 {
        return fmt::quantity(&ms.to_string(), "ms");
    }
    let tenths = (ms + 50) / 100;
    fmt::quantity(&format!("{}.{}", tenths / 10, tenths % 10), "s")
}

/// `696 h`, `40 min`: a time that something was measured for.
pub(super) fn hours(seconds: u64) -> Html {
    match seconds {
        0..3_600 => fmt::quantity(&fmt::count(seconds / 60), "min"),
        _ => fmt::quantity(&fmt::count((seconds + 1_800) / 3_600), "h"),
    }
}

/// `4 min`, `2 h 4 min`: how long before now something was. The seconds of a minute say nothing about it.
pub(super) fn age(ms: i64) -> Html {
    let ms = ms.max(0);
    let whole = if ms < 60_000 { ms } else { ms - ms % 60_000 };
    fmt::quantities(&fmt::delay(whole))
}

/// The reachable share, of the hours that have a verdict.
pub(super) fn reach(reach: &Reach) -> Html {
    share_of_hours(reach.reachable_share, reach.measured_s, reach.unknown_s)
}

/// The same from the statistics of a relay; `None` when it is not measured.
pub(super) fn measured(reach: &RelayReach) -> Option<Html> {
    let measured_s = reach.reachable_s.saturating_add(reach.unreachable_s);
    let share = reach.reachable_share?;
    Some(share_of_hours(share, measured_s, reach.unknown_s))
}

fn share_of_hours(share: f64, measured_s: u64, unknown_s: u64) -> Html {
    let left_out = unknown_s > 0;
    let title = left_out.then(|| format!("{} h unknown", fmt::count((unknown_s + 1_800) / 3_600)));
    based(fmt::share(share), with("of {}", hours(measured_s)), title)
}

/// `331 of 336 rounds`: the rounds that say something of the relay, and those of them that it answered.
pub(super) fn rounds(o: &OpenSuccess) -> Option<Html> {
    let left_out = o.limited + o.refused + o.unknown;
    let judged = o.attempted.checked_sub(left_out).filter(|n| *n > 0)?;
    let rounds = if judged == 1 { "round" } else { "rounds" };
    let of = format!("{} of {} {rounds}", fmt::count(o.ok), fmt::count(judged));
    Some(fmt::said(&of))
}

/// The rounds that `rounds` leaves out: `2 limited, 3 unknown`.
pub(super) fn left_out(o: &OpenSuccess) -> Option<String> {
    let parts = [
        (o.limited, "limited"),
        (o.refused, "refused"),
        (o.unknown, "unknown"),
    ];
    let parts = parts.iter().filter(|(n, _)| *n > 0);
    let parts: Vec<String> = parts
        .map(|(n, word)| format!("{} {word}", fmt::count(*n)))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// The share of the events of a month that no other relay had; the split by who declares the relay is in the title.
pub(super) fn no_other(o: &SeenOnNoOther) -> Html {
    let split = no_other_split(o);
    let share = titled(fmt::share(o.share), split);
    if question::is_low(o.low_coverage) {
        joined(&[share, low_coverage()])
    } else {
        share
    }
}

pub(super) fn no_other_split(o: &SeenOnNoOther) -> String {
    let d = &o.declared;
    format!(
        "{}: the author declares the relay for {}, does not for {}, unknown for {}",
        fmt::counted(o.events, "event"),
        fmt::count(d.yes),
        fmt::count(d.no),
        fmt::count(d.unknown)
    )
}

fn low_coverage() -> Html {
    #[derive(Template)]
    #[template(source = r#" <span class="under">low coverage</span>"#, ext = "html")]
    struct Low;
    Html::of(&Low)
}

/// The events that an audit missed for no cause in the record, of the ids that it asked for.
pub(super) fn gone(removals: Option<&Removals>) -> Html {
    let share = removals.and_then(|r| Some((r.unexplained_share?, r.audited)));
    share.map_or_else(not_audited, |(share, audited)| {
        based(
            fmt::share(share),
            with("of {} ids", fmt::rounded(audited)),
            None,
        )
    })
}

/// The relays that are up, that are down, and the others: with no check yet, or with none that still holds.
pub(super) fn by_health(doc: &RelayCountsDoc) -> [u64; 3] {
    [Health::Up, Health::Down, Health::Unknown].map(|health| {
        let word = Some(health.as_str());
        let item = doc.items.iter().find(|item| item.value.as_deref() == word);
        item.map_or(0, |item| item.relays)
    })
}

/// What the third number of `by_health` counts.
pub(super) const NOT_JUDGED: &str = "not checked yet or not sure";

/// That number after the two others, where it is one.
pub(super) fn and_not_judged(relays: u64) -> String {
    match relays {
        0 => String::new(),
        n => format!(", {} {NOT_JUDGED}", fmt::count(n)),
    }
}

/// How far back history has read the relay, and whether it goes on.
pub(super) fn history(history: Option<&History>) -> Html {
    how_far(&history.map(|h| h.reach).unwrap_or_default(), None)
}

/// The words of `of`: what is read, and under it what comes next, with `more`.
pub(super) fn how_far(of: &HistoryReach, more: Option<Html>) -> Html {
    let (read, next) = of.words();
    if of.t_from.is_none() && next.is_none() && more.is_none() {
        return state::unknown(&read);
    }
    let read = fmt::said(&read);
    let next = next.map(|next| fmt::said(&next));
    let under: Vec<Html> = next.into_iter().chain(more).collect();
    if under.is_empty() {
        return read;
    }
    based(read, dotted(&under), None)
}

pub(super) fn not_audited() -> Html {
    state::unknown(MissingWord::NotAudited.label())
}

/// What a relay names as its software, short: `strfry 1.0.4` of `git+https://github.com/hoytech/strfry.git`, with the
/// whole name in the title.
pub(super) fn software(name: Option<&str>, version: Option<&str>) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"<span class="d any" title="{{ whole }}">{{ short }}</span>"#,
        ext = "html"
    )]
    struct Software {
        whole: String,
        short: String,
    }
    let name = name.filter(|name| !name.trim().is_empty())?;
    let parts: Vec<&str> = [software_name(name)].into_iter().chain(version).collect();
    Some(Html::of(&Software {
        whole: fmt::visible(name),
        short: fmt::stated(&parts.join(" ")),
    }))
}

/// A text of a stranger, at most `most` characters of it.
pub(super) fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", text.get(..at).unwrap_or_default()),
        None => text.to_owned(),
    }
}

/// The declared NIPs of a relay on a page: the JSON has them all.
const NIPS: usize = 60;

/// The NIPs that a relay declares and those that this installation saw work, which are strong.
pub(super) fn nips(declared: Option<&[u16]>, tested: &[u16]) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"<span class="nips d">{% for (nip, is_tested) in nips %}{% if !loop.first %} {% endif %}{% if *is_tested %}<b>{{ nip }}</b>{% else %}{{ nip }}{% endif %}{% endfor %}</span>{% if more > 0 %} and {{ fmt::number(more) }} more{% endif %}"#,
        ext = "html"
    )]
    struct Nips {
        nips: Vec<(u16, bool)>,
        more: usize,
    }
    let all = declared.unwrap_or_default().iter().chain(tested);
    let mut all: Vec<(u16, bool)> = all.map(|nip| (*nip, tested.contains(nip))).collect();
    all.sort_unstable();
    all.dedup();
    // a relay can state every number that there is; one that was seen to work always stands
    let mut left = NIPS;
    let count = all.len();
    all.retain(|(_, is_tested)| {
        let stands = *is_tested || left > 0;
        left -= usize::from(stands && !is_tested);
        stands
    });
    let more = count - all.len();
    (!all.is_empty()).then(|| Html::of(&Nips { nips: all, more }))
}

/// The health word beside its lens; half a lens for a relay that is up and does not answer every check.
pub(super) fn health(word: Health, failing: Option<Failing>) -> Html {
    let (lens, word) = match (word, failing) {
        (Health::Up, None) => (Lens::Ok, "up"),
        (Health::Up, Some(_)) => (Lens::Part, "up"),
        (Health::Down, _) => (Lens::Down, "down"),
        (Health::Unknown, _) => (Lens::Unknown, "unknown"),
    };
    state::lens(lens, word)
}

/// `2 of 3 checks failed since 14:05 UTC`.
pub(super) fn failing(f: &Failing, now_ms: i64) -> Html {
    let checks = if f.checks == 1 { "check" } else { "checks" };
    let words = format!(
        "{} of {} {checks} failed since {}",
        fmt::count(f.failed.into()),
        fmt::count(f.checks.into()),
        time_of(f.since_ms, now_ms)
    );
    fmt::said(&words)
}

/// `14:05 UTC` on the day of `now_ms`, `2026-12-08 14:05 UTC` on another.
pub(super) fn time_of(ms: i64, now_ms: i64) -> String {
    if fmt::day_of(ms) == fmt::day_of(now_ms) {
        format!("{} UTC", fmt::clock(ms, To::Minute))
    } else {
        format!("{} UTC", fmt::moment(ms, To::Minute))
    }
}

/// The values of the lines of a relay that every surface prints in one text (`core::relay_lines`).
pub(super) fn lines() -> Form {
    Form {
        day: fmt::day_of,
        clock: |ms| format!("{} UTC", fmt::moment(ms, To::Minute)),
        count: |n| fmt::count(n),
        window: |w| w.replace('h', " h").replace('d', " d"),
        inert: fmt::visible,
    }
}

/// Where the times of the network were measured from: `AS 24940, area u0, IPv4 and IPv6`; `None` when it is not known.
pub(super) fn vantage(v: &Vantage) -> Option<String> {
    let family = |family: &String| match family.as_str() {
        "v4" => "IPv4".to_owned(),
        "v6" => "IPv6".to_owned(),
        other => fmt::visible(other),
    };
    let families: Vec<String> = v.families.iter().map(family).collect();
    let parts = [
        v.asn.map(|asn| format!("AS {asn}")),
        v.geohash
            .as_ref()
            .map(|area| format!("area {}", fmt::visible(area))),
        (!families.is_empty()).then(|| families.join(" and ")),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Why a time of the network compares with no other one in a list: it goes through an overlay, or it ends at a CDN.
pub(super) fn path_of(network: Network, cdn: Option<&str>) -> Option<&'static str> {
    match (network, cdn) {
        (Network::Clearnet, Some(_)) => Some("edge"),
        (Network::Clearnet, None) => None,
        (network, _) => Some(network.as_str()),
    }
}

/// `open`, `auth` or `payment`, with where it is from in the title.
pub(super) fn access(access: &RelayAccess) -> Html {
    let named = |asks: &[Asks]| match asks.is_empty() {
        true => "nothing".to_owned(),
        false => asks
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let stated = access.stated.as_deref().map(named);
    let stated = stated.map_or("no NIP-11 document is read".to_owned(), |asks| {
        format!("its NIP-11 document states: {asks}")
    });
    let seen = access.seen.as_deref().map(named);
    let seen = seen.map_or("no check read it".to_owned(), |asks| {
        format!("it asked here for: {asks}")
    });
    titled(fmt::said(&access.label()), format!("{stated}; {seen}"))
}

/// How far back the audits found the events of the relay, and under it what the relay says that it keeps.
pub(super) fn keeps(keeps: &RelayKeeps, declared: Option<&str>) -> Html {
    let measured = match keeps.audited_ms {
        Some(_) => fmt::said(&keeps.measured_label()),
        None => state::unknown(&keeps.measured_label()),
    };
    match declared {
        Some(declared) => based(measured, fmt::said(declared), None),
        None => measured,
    }
}

/// The same limit alone, with the day of the last audit.
pub(super) fn measured_horizon(keeps: &RelayKeeps) -> Html {
    let audited = keeps
        .audited_ms
        .map(|at| format!("audited {}", fmt::day_of(at)));
    let measured = fmt::said(&keeps.measured_label());
    match audited {
        Some(audited) => based(measured, fmt::said(&audited), None),
        None => measured,
    }
}

/// `1,204 events in 30d, up to 2026-12-08`: the direct messages that the relay gave to this installation.
pub(super) fn of_dm(dm: &DmWithoutAuth) -> String {
    let events = fmt::counted(dm.events, "event");
    format!(
        "{events} of kinds 4 and 1059 in {}, up to {}",
        dm.last, dm.as_of
    )
}

/// What a relay says it keeps: `90 d for kinds 1, 7; 365 d for every other kind`.
pub(super) fn retention(entries: &[RetentionEntry]) -> Option<String> {
    let kinds = |kinds: &[KindRange]| {
        let kinds: Vec<String> = kinds
            .iter()
            .map(|kind| match kind {
                KindRange::One(kind) => kind.to_string(),
                KindRange::Range([from, to]) => format!("{from} to {to}"),
            })
            .collect();
        format!("kinds {}", kinds.join(", "))
    };
    let said = entries.iter().filter_map(|entry| {
        let time = entry.time.map(|time| match time {
            None => "no limit of time".to_owned(),
            Some(0) => "nothing".to_owned(),
            Some(s) if s >= 86_400 => format!("{} d", fmt::count(s / 86_400)),
            Some(s) => format!("{} s", fmt::count(s)),
        });
        let count = entry.count.flatten();
        let count = count.map(|n| format!("at most {}", fmt::counted(n, "event")));
        let kept: Vec<String> = time.into_iter().chain(count).collect();
        let of = entry
            .kinds
            .as_deref()
            .map_or_else(|| "every other kind".to_owned(), kinds);
        (!kept.is_empty()).then(|| format!("{} for {of}", kept.join(", ")))
    });
    let said: Vec<String> = said.take(12).collect();
    (!said.is_empty()).then(|| said.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a software name is its last part without the way to it, a name with no way stays, and a long or hostile
    // one is cut and escaped. Source of truth: by hand.
    #[test]
    fn software_is_short() {
        let shown = |name: &str, version| software(Some(name), version).unwrap().to_string();
        let text = |html: String| {
            html.split('>')
                .nth(1)
                .unwrap()
                .split('<')
                .next()
                .unwrap()
                .to_owned()
        };
        let strfry = shown("git+https://github.com/hoytech/strfry.git", Some("1.0.4"));
        assert!(strfry.contains("title=\"git+https://github.com/hoytech/strfry.git\""));
        assert_eq!(text(strfry), "strfry 1.0.4");
        assert_eq!(text(shown("khatru", None)), "khatru");
        assert_eq!(text(shown("https://example.org/", None)), "example.org");
        for nameless in ["https://example.org/.git", "https://example.org/ "] {
            assert_eq!(text(shown(nameless, Some("1"))), format!("{nameless} 1"));
        }
        let long = text(shown(&"x".repeat(500), None));
        assert_eq!(long.chars().count(), 65);
        assert!(!shown("<b>", None).contains("<b>"));
        assert_eq!(software(Some("  "), Some("1")), None);
        assert_eq!(software(None, Some("1")), None);
    }

    // Property: a NIP is strong exactly when it was seen to work here, each once and in order; with neither list there is
    // no value. Source of truth: docs/spec/web.md#relay-list, "software, NIPs".
    #[test]
    fn a_tested_nip_is_strong() {
        let shown = nips(Some(&[77, 11, 50]), &[11, 42]).unwrap().to_string();
        assert!(
            shown.ends_with("<b>11</b> <b>42</b> 50 77</span>"),
            "{shown}"
        );
        assert!(nips(None, &[]).is_none());
        // one that was seen to work stands also behind the declared ones that the page has
        let every: Vec<u16> = (0..=u16::MAX).collect();
        let most = nips(Some(&every), &[60_000]).unwrap().to_string();
        assert!(most.contains(" 59 <b>60000</b></span> and"), "{most}");
        assert!(most.ends_with(">65,475</span> more"), "{most}");
    }
}
