//! `bigbrotr status` (docs/spec/cli.md#status): the first screen, each line a field of `bigbrotr.status/1`, and in the
//! modules below the parts, each from its own document. Ages are counted to `as_of_ms`, so a text depends on its
//! document alone. A line is left out when its field is null, but `stored` and a collect that never ran, which say so
//! where the file runs a collect.

mod backup;
mod collect;
mod disk;
mod history;
pub(super) mod relays;

pub(crate) use backup::backup as backup_part;
pub(crate) use collect::{collect, duration};
pub(crate) use disk::disk;
pub(crate) use history::history;
pub(crate) use relays::relays as relays_part;

use bigbrotr_core::doc::{
    Alert, Broken, CensusStatus, CollectRelays, CollectStatus, Delivery, HeavyState,
    MaintainStatus, MemoryUse, MissingWord, NetworkPace, RankSurface, RoleState, SearchSurface,
    SetupGap, SetupId, Sightings, StatusDoc, Verdict, VerdictState, failed_first,
};
use bigbrotr_core::path::KEEP_MS;
use bigbrotr_core::service::{self, Service, only_reads};
use bigbrotr_core::sign::may_sign;
use bigbrotr_query::status::ScreenLine;
use bigbrotr_store::applied::left;

use super::form::{
    age, age_between, bytes, count, counted, disk_size, few, float, gap, gb, gb1, hour_minute,
    minute, or_dash, rounded, rounded_up, thousands, word,
};
use super::inert::{inert, inert_cut, inert_line};
use super::mark::Mark;
use super::screen::{Screen, WIDTH};
use super::stats::sentence;
use crate::alerts::{self, BACKUP_LATE_MS};
use crate::cli::Style;
use crate::config::size;
use crate::site::docs;
use crate::status::parts::Fires;
use crate::status::stages::{LIVE_LAG_S, shared_limit};
use crate::status::{PRUNE, index_stopped};

/// The column of the text of the first screen and of each part.
pub(crate) const LABEL: usize = 10;
/// The first hour of an installation has its own form.
const FIRST_MS: i64 = 3_600_000;
/// The screen that says what the disk stops and how to make room.
const DISK: &str = "bigbrotr status disk";
const DAY_MS: i64 = 86_400_000;
/// The rule of an installation that asks relays and reads none.
const NOTHING_LIVE: &str = "NothingLive";
/// What a stop at a disk guard and a pause leave as it was.
pub(super) const NOTHING_LOST: &str = "Nothing was deleted, and nothing stored was lost.";

/// The text of `status`; `-q`: the verdict line alone.
pub(crate) fn status(doc: &StatusDoc, style: &Style) -> String {
    screen(doc, style).end()
}

/// The same lines for the status page (docs/spec/web.md#status), as a terminal has them.
pub(crate) fn lines(doc: &StatusDoc) -> Vec<ScreenLine> {
    let page = Style {
        tty: true,
        color: false,
        quiet: false,
        detail: false,
        cite: false,
        width: WIDTH,
    };
    screen(doc, &page).lines()
}

fn screen<'a>(doc: &StatusDoc, style: &'a Style) -> Screen<'a> {
    let mut s = Screen::new(style, LABEL);
    let first = doc.collects
        && doc
            .seen
            .is_none_or(|n| doc.as_of_ms.saturating_sub(n.since_ms) < FIRST_MS);
    verdict(&mut s, doc, first);
    let collect = doc.roles.collect.as_ref();
    if collect.is_some_and(|c| c.state == RoleState::Paused && c.held_by.as_deref() != Some(PRUNE))
    {
        s.line(NOTHING_LOST);
    }
    config(&mut s, style, doc);
    let wrong = doc.wrong_values.as_deref().unwrap_or_default();
    if !wrong.is_empty() {
        let value = |v: &String| vec![format!("{} {}", inert_line(v), style.attention())];
        s.row("wrong row", &wrong.iter().map(value).collect::<Vec<_>>());
    }
    roles(&mut s, style, doc);
    stored(&mut s, style, doc, first);
    imported(&mut s, style, doc);
    open_prune(&mut s, style, doc);
    if let Some(c) = &doc.roles.collect {
        s.row("history", &[history_left(style, doc, c)]);
    }
    traffic(&mut s, style, doc);
    network(&mut s, style, doc.network.as_ref(), doc.as_of_ms);
    disk_room(&mut s, style, doc);
    backup(&mut s, style, doc);
    migration(&mut s, style, doc);
    ranking(&mut s, style, doc);
    memory(&mut s, style, doc);
    alerts(&mut s, style, doc);
    notify(&mut s, style, doc);
    version(&mut s, style, doc);
    setup(&mut s, doc);
    if first {
        for (i, command) in TRY.iter().enumerate() {
            let label = if i == 0 || !style.tty { "try" } else { "" };
            s.row(label, &[vec![(*command).to_owned()]]);
        }
    } else {
        s.more(MORE);
    }
    s
}

/// Three commands that answer in the first minutes.
const TRY: [&str; 3] = [
    "bigbrotr relay list",
    "bigbrotr sql \"SELECT kind, count() FROM bb.event GROUP BY kind\"",
    "bigbrotr status --watch",
];
/// The parts of this build.
const MORE: &str = "bigbrotr status collect|history|relays|census|disk|backup";

/// What a person does after what a screen of details says of its part.
pub(crate) enum Next {
    /// Nothing, as far as this part shows.
    Nothing,
    /// The sentence or the lines under it say it.
    Said,
    Run(Vec<String>),
}

/// The first lines of a screen of details (docs/spec/cli.md#first-screen, rule 5): the verdict of the installation with
/// its fix while it is not `ok`, then what holds of the part. `Nothing to do.` is said here alone, and only beside an
/// `ok`: a part does not see the faults of the others. `verdict`: `None` where no row gives one. `own`: the command of
/// the screen, which is no way forward from it.
pub(crate) fn answer(
    s: &mut Screen<'_>,
    verdict: Option<&Verdict>,
    own: &str,
    sentence: &str,
    next: Next,
) {
    let ok = verdict.is_some_and(|v| v.state == VerdictState::Ok);
    if let Some(verdict) = verdict.filter(|_| !ok) {
        let mut fixes = inert_all(&verdict.fix);
        fixes.retain(|fix| fix != own);
        s.row("verdict", &[state_and_reason(verdict)]);
        s.fix(LABEL, &fixes);
    }
    let run = match next {
        Next::Nothing if ok => {
            return s.answer::<&str>(&format!("{sentence} Nothing to do."), &[]);
        }
        Next::Run(run) => run,
        Next::Nothing | Next::Said => Vec::new(),
    };
    s.answer(sentence, &run);
}

/// What the alerts of a part say, a sentence each with the space after it: it stands before the answer of the numbers,
/// which do not say it.
pub(super) fn told(firing: &[Fires]) -> String {
    let says = |a: &Fires| match a.name.as_str() {
        // The rule is of every role, up or down; `status collect` tells it of its own restarts alone.
        alerts::ROLE_DOWN => Some("collect restarts again and again"),
        name => alerts::rule(name).map(|rule| rule.says),
    };
    let said = firing.iter().filter_map(says);
    said.map(|says| sentence(says) + " ").collect()
}

/// The alerts that a part tells: the name, what was measured and the ways forward, but for `own`, the command of the
/// screen. The one of the verdict stands above, and here with `-v` alone.
pub(super) fn fires(
    s: &mut Screen<'_>,
    style: &Style,
    verdict: &Verdict,
    alerts: &[Fires],
    own: &str,
) {
    let is_new = |a: &&Fires| style.detail || verdict.reason.as_ref() != Some(&a.name);
    for alert in alerts.iter().filter(is_new) {
        s.row(
            "alert",
            &[vec![inert_line(&alert.name), inert_line(&alert.value)]],
        );
        let mut fixes = inert_all(&alert.fix);
        fixes.retain(|fix| fix.strip_suffix(" -v").unwrap_or(fix) != own);
        s.fix(LABEL, &fixes);
    }
}

/// `warn`, `BackupLate: last backup 31 h ago`: the state, and the reason with its value.
fn state_and_reason(v: &Verdict) -> Vec<String> {
    let why: Vec<String> = [&v.reason, &v.value]
        .into_iter()
        .flatten()
        .filter(|t| !t.is_empty())
        .map(|t| inert_line(t))
        .collect();
    let why = (!why.is_empty()).then(|| why.join(": "));
    [word(&v.state)].into_iter().chain(why).collect()
}

/// `ok · nothing to do`, `warn · BackupLate: last backup 31 h ago`, `unknown · maintain does not run`; the fix is on
/// the lines under it.
fn verdict(s: &mut Screen<'_>, doc: &StatusDoc, first: bool) {
    let v = &doc.verdict;
    let mut facts = state_and_reason(v);
    if v.state == VerdictState::Ok {
        facts.push(match &doc.seen {
            Some(n) if first => format!(
                "first start: collecting for {}",
                age_between(n.since_ms, doc.as_of_ms)
            ),
            None if first => "first start".to_owned(),
            // a statistic that is tried again by itself: the value says it
            _ if v.value.is_some() => String::new(),
            _ if doc.setup.iter().flatten().next().is_some() => {
                "it works; its setup has a part left".to_owned()
            }
            _ => "nothing to do".to_owned(),
        });
        facts.retain(|fact| !fact.is_empty());
    }
    // the alert that gives the verdict has no other line
    let alert = doc.alerts.iter().chain(&doc.warnings).flatten();
    let mut alert = alert.filter(|a| Some(&a.name) == v.reason.as_ref());
    let alert = alert.next_back();
    facts.extend(alert.map(|a| format!("since {}", instant(a.since_ms, doc.as_of_ms))));
    s.row("verdict", &[facts]);
    s.fix(LABEL, &inert_all(&v.fix));
}

fn inert_all(texts: &[String]) -> Vec<String> {
    texts.iter().map(|t| inert(t)).collect()
}

fn setup(s: &mut Screen<'_>, doc: &StatusDoc) {
    let facts = setup_facts(doc.setup.as_deref().unwrap_or_default(), &doc.bigbrotr);
    if !facts.is_empty() {
        s.row("setup", &[facts]);
    }
}

/// `heartbeat off · how: https://bigbrotr.com/docs/0.5/setup`: the open gaps, and the page that says how to close each;
/// empty with none. `status` and `doctor` print the same line.
pub(super) fn setup_facts(gaps: &[SetupGap], version: &str) -> Vec<String> {
    let mut facts: Vec<String> = gaps.iter().map(gap).collect();
    if !facts.is_empty() {
        facts.push(format!("how: {}", docs(version, "setup")));
    }
    facts
}

/// `bigbrotr 0.5.0 · up 6 d 3 h · 2027-05-18 07:40 UTC`, with `-v` the hash of the file too; `up` is of the oldest role
/// that runs.
fn version(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let r = &doc.roles;
    let started = [
        r.collect.as_ref().map(|c| (c.state, c.since_ms)),
        r.census.as_ref().map(|c| (c.state, c.since_ms)),
        r.maintain.as_ref().map(|m| (m.state, m.since_ms)),
        r.serve.as_ref().map(|s| (s.state, s.since_ms)),
    ]
    .into_iter()
    .flatten()
    .filter(|(state, _)| runs(*state))
    .map(|(_, since)| since)
    .min();
    let mut facts = Vec::new();
    facts.extend(started.map(|since| format!("up {}", age_between(since, doc.as_of_ms))));
    let hash = doc.config_hash.as_deref().filter(|_| style.detail);
    facts.extend(hash.map(|hash| {
        let applied = if doc.config_applied == Some(true) {
            " applied"
        } else {
            ""
        };
        format!("config {}{applied}", inert_line(hash))
    }));
    facts.push(format!("{} UTC", minute(doc.as_of_ms)));
    // The label and its version are one name.
    s.name(&format!("bigbrotr {}", inert_line(&doc.bigbrotr)), &facts);
}

/// What the files of the installation still wait for: the roles that do not run them, then the generated files, each on
/// a line of its own, and the one way under them; no line with nothing to do (docs/spec/config.md#reload).
fn config(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    // The roles run on with the file applied last, whatever stands in the edited one.
    let wrong = doc.config_error.iter().map(|why| {
        format!(
            "bigbrotr.toml has an error, and the roles run on without the edit: {}",
            inert_line(why)
        )
    });
    let services = inert_all(doc.not_applied.as_deref().unwrap_or_default());
    let services: Vec<&str> = services.iter().map(String::as_str).collect();
    let left = left(&services, doc.generated_current);
    let left: Vec<String> = wrong.chain(left).collect();
    if !left.is_empty() {
        let lines: Vec<Vec<String>> = left
            .iter()
            .map(|words| vec![format!("{words} {}", style.attention())])
            .collect();
        s.row("config", &lines);
        // The steps are one line to copy.
        let way = inert_all(doc.config_fix.as_deref().unwrap_or_default());
        s.fix(LABEL, &[way.join(" && ")]);
    }
}

/// The mark of a role: full while it works, a ring while it does not.
pub(super) fn state_mark(state: RoleState) -> Mark {
    match state {
        RoleState::Running | RoleState::Idle | RoleState::Late => Mark::Full,
        RoleState::Paused | RoleState::Stopped | RoleState::Stale => Mark::Ring,
    }
}

/// The process of the role lives.
pub(super) fn runs(state: RoleState) -> bool {
    state.runs()
}

/// The answer of a part that is about collect, where the file runs none.
pub(super) const NO_COLLECT: &str =
    "Collect does not run: the file names no relay, or stores no kind.";

/// The line of a role that never gave a tick, and the command that starts it, when a start mends it (`starts`).
fn no_state(s: &mut Screen<'_>, role: Service, starts: bool) {
    let why = format!("{} has not given a first tick yet", role.name());
    s.state(role.name(), Mark::Dotted, "no state", &[vec![why]]);
    if starts {
        s.fix(LABEL, &[role.start()]);
    }
}

/// A collect with no tick for so long can hang (docs/spec/flow.md#late-role).
fn may_hang(tick_age_s: u64) -> bool {
    i64::try_from(tick_age_s).map_or(true, |s| s.saturating_mul(1000) > alerts::LATE_MS)
}

/// Why a collect is late; `None` where that is a guess: no stage holds it, and it can hang.
fn why_late(tick_age_s: u64, held_by: Option<&str>) -> Option<&'static str> {
    (held_by.is_some() || !may_hang(tick_age_s)).then(|| alerts::held(held_by))
}

/// `Collect runs, and its last tick was 47 s ago: a write takes long.`, for a collect that is late
/// (docs/spec/flow.md#late-role), and the command to go on with: its log, as a start does nothing for it, or the first
/// screen once it can hang, which judges that and has the fix.
pub(super) fn late(
    state: RoleState,
    tick_age_s: u64,
    held_by: Option<&str>,
) -> Option<(String, String)> {
    (state == RoleState::Late).then(|| {
        let why = why_late(tick_age_s, held_by).map_or(String::new(), |why| format!(": {why}"));
        let fix = if may_hang(tick_age_s) {
            "bigbrotr status".to_owned()
        } else {
            Service::Collect.log()
        };
        let age = age(tick_age_s.saturating_mul(1000));
        let says = format!("Collect runs, and its last tick was {age} ago{why}.");
        (says, fix)
    })
}

/// A collect that a prune has wait (docs/spec/collect.md#prune-pause).
pub(super) const WAITS_FOR_PRUNE: &str = "Collect waits for a prune: no relay is read until it ends, and then collect \
                                          goes on by itself.";

/// Why a collect whose process lives reads no relay now, and what to go on with: it is late, a prune has it wait, or
/// the disk is almost full.
pub(super) fn reads_nothing(
    state: RoleState,
    tick_age_s: u64,
    held_by: Option<&str>,
) -> Option<(String, Next)> {
    if state != RoleState::Paused {
        return late(state, tick_age_s, held_by).map(|(why, fix)| (why, Next::Run(vec![fix])));
    }
    Some(match held_by {
        Some(PRUNE) => (WAITS_FOR_PRUNE.to_owned(), Next::Nothing),
        _ => (
            format!("Collect waits: the disk is almost full. {NOTHING_LOST}"),
            Next::Run(vec![DISK.to_owned()]),
        ),
    })
}

/// `last tick 31 s ago`.
pub(super) fn last_tick(age_s: u64) -> String {
    format!("last tick {} ago", age(age_s.saturating_mul(1000)))
}

fn roles(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let r = &doc.roles;
    // A role that waits for `migrate` waits again after a start, and one that starts needs none.
    let waits = doc.verdict.fix.iter().any(|f| *f == Service::Migrate.log());
    let mends = !waits && doc.verdict.state != VerdictState::Starting;
    // The verdict starts all the roles that are down with one command, which names none of them when it is every role.
    let every = doc.verdict.fix.contains(&service::start(&Service::ALL));
    let given = doc.verdict.fix.iter().filter(|f| !only_reads(f));
    let given: Vec<&str> = given.flat_map(|f| f.split_whitespace()).collect();
    let starts = |role: Service| mends && !every && !given.contains(&role.name());
    match &r.collect {
        None if doc.collects => no_state(s, Service::Collect, starts(Service::Collect)),
        None => {}
        Some(c) => {
            let mut facts = collect_facts(style, doc, c);
            let why = why_late(c.heartbeat_age_s, c.held_by.as_deref());
            if let Some(why) = why.filter(|_| c.state == RoleState::Late) {
                facts.insert(0, vec![why.to_owned()]);
            }
            role(
                s,
                Service::Collect,
                (c.state, starts(Service::Collect)),
                c.heartbeat_age_s,
                &facts,
            );
        }
    }
    match &r.census {
        None if doc.runs_census => no_state(s, Service::Census, starts(Service::Census)),
        None => {}
        Some(c) => {
            let facts = census_facts(style, doc, c);
            role(
                s,
                Service::Census,
                (c.state, starts(Service::Census)),
                c.heartbeat_age_s,
                &facts,
            );
        }
    }
    if let Some(v) = &r.serve {
        let facts = vec![vec![
            format!("{} {}", inert_line(&v.listen), word(&v.access_mode)),
            counted(style, v.requests, "request", "requests"),
        ]];
        role(
            s,
            Service::Serve,
            (v.state, starts(Service::Serve)),
            v.heartbeat_age_s,
            &facts,
        );
    }
    match &r.maintain {
        None => no_state(s, Service::Maintain, starts(Service::Maintain)),
        Some(m) => {
            let facts = maintain_facts(doc, m);
            role(
                s,
                Service::Maintain,
                (m.state, starts(Service::Maintain)),
                m.heartbeat_age_s,
                &facts,
            );
        }
    }
}

/// The line of a role: its state, then its numbers. One that does not tick says that they are its last; one that does
/// not run has the command that starts it under them, when a start mends it (`starts`).
fn role(
    s: &mut Screen<'_>,
    role: Service,
    (state, starts): (RoleState, bool),
    tick_age_s: u64,
    numbers: &[Vec<String>],
) {
    let mut groups = numbers.to_vec();
    if !runs(state) || state == RoleState::Late {
        let last = format!("{}, its last numbers:", last_tick(tick_age_s));
        groups.insert(0, vec![last]);
    }
    s.state(role.name(), state_mark(state), &word(&state), &groups);
    if starts && !runs(state) {
        s.fix(LABEL, &[role.start()]);
    }
}

/// The relays, that none answers until its alert fires, then the new events and the live lag.
pub(super) fn collect_facts(style: &Style, doc: &StatusDoc, c: &CollectStatus) -> Vec<Vec<String>> {
    if c.state == RoleState::Paused {
        let why = match c.held_by.as_deref() {
            Some(PRUNE) => "waits for a prune",
            _ => "live subscriptions closed",
        };
        return vec![
            vec![why.to_owned()],
            vec!["what live misses now is fetched again when it goes on".to_owned()],
        ];
    }
    // Before the last first connection the lag says little: what a relay sends meanwhile comes after it.
    let lag = doc.lag.live_p95_s.filter(|_| c.relays.first_dial == 0);
    let lag = lag.map(|lag| {
        let late = if lag > LIVE_LAG_S {
            held(style, doc, "LiveLagHigh")
        } else {
            String::new()
        };
        format!("live {lag:.1} s behind{late}")
    });
    let work = std::iter::once(format!("{:.1} events/s stored", c.ingest.events_per_s))
        .chain(lag)
        .collect();
    let none = pending(style, doc, NOTHING_LIVE);
    let none = (!none.is_empty()).then(|| format!("no relay answers{none}"));
    let shut = u64::from(c.relays.no_live.all());
    let shut = (shut > 0).then(|| {
        let of = counted(
            style,
            shut,
            "relay that refuses it",
            "relays that refuse it",
        );
        format!("no live connection to {of}: the next probe asks again")
    });
    vec![
        relay_facts(style, &c.relays),
        shut.into_iter().collect(),
        none.into_iter().collect(),
        c.auth_clock_off_s.map(unsigned).into_iter().collect(),
        work,
    ]
}

/// `1,642 of 1,812 relays answer · 158 do not connect now · 9 wait`. Whether a relay is down is the word of the census.
/// Every other count is a part of the one total; one of 0 is left out.
pub(super) fn relay_facts(style: &Style, r: &CollectRelays) -> Vec<String> {
    let all = r.collected();
    if all == 0 {
        return vec!["no relay is read yet".to_owned()];
    }
    let mut facts = vec![format!(
        "{} of {} answer",
        count(style, r.live.into()),
        relays(style, all)
    )];
    if r.first_dial > 0 {
        let wait = counted(
            style,
            r.first_dial.into(),
            "waits for its first connection",
            "wait for their first connection",
        );
        let left = (r.first_dial_s).map(|s| format!(", about {}", age(u64::from(s) * 1000)));
        facts.push(wait + &left.unwrap_or_default());
    }
    facts.extend(
        [
            (
                r.connecting.saturating_sub(r.first_dial),
                "connects now",
                "connect now",
            ),
            (
                r.spent,
                "has no new connection left",
                "have no new connection left",
            ),
            (r.backoff, "does not connect now", "do not connect now"),
            (r.paused, "waits", "wait"),
            (r.refusing, "refuses", "refuse"),
            (
                r.no_live.auth_required,
                "lets only a known key read",
                "let only a known key read",
            ),
            (
                r.no_live.broad_filters_refused,
                "refuses a question for all events",
                "refuse a question for all events",
            ),
            (
                r.no_live.blocked,
                "blocked the last live question",
                "blocked the last live question",
            ),
            (
                r.beyond_live_budget,
                "is read each hour or each day",
                "are read each hour or each day",
            ),
            (
                r.beyond_traffic,
                "is not live for the traffic limit",
                "are not live for the traffic limit",
            ),
        ]
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| counted(style, n.into(), one, many)),
    );
    facts
}

/// The end of a value that the rule `name` judges: ` for 2 min, an alert after 5 min !` until it fires, then the mark
/// alone, as the alert has a line of its own with its start.
fn held(style: &Style, doc: &StatusDoc, name: &str) -> String {
    let pending = pending(style, doc, name);
    if pending.is_empty() {
        format!(" {}", style.attention())
    } else {
        pending
    }
}

/// `held` until the rule fires; empty while its condition does not hold, and after it fired.
fn pending(style: &Style, doc: &StatusDoc, name: &str) -> String {
    let rule = doc.pending.iter().flatten().find(|p| p.name == name);
    rule.map_or(String::new(), |p| {
        format!(
            " for {}, an alert after {} {}",
            age_between(p.since_ms, doc.as_of_ms),
            age_between(p.since_ms, p.fires_ms),
            style.attention()
        )
    })
}

/// `1,812 relays`.
pub(crate) fn relays(style: &Style, n: u64) -> String {
    counted(style, n, "relay", "relays")
}

/// The clock of the host is off by `s` seconds, past the limit of `may_sign`.
fn unsigned(s: i64) -> String {
    format!("clock off by {s} s: nothing is signed")
}

fn census_facts(style: &Style, doc: &StatusDoc, c: &CensusStatus) -> Vec<Vec<String>> {
    let Some(last) = c.last_check_ms else {
        return vec![vec!["no round has ended yet".to_owned()]];
    };
    let ago = |ms: i64| format!("{} ago", age_between(ms, doc.as_of_ms));
    let mut last = vec![format!("last check {}", ago(last))];
    let clock = match c.clock_offset_s {
        Some(s) if !may_sign(Some(s)) => Some(unsigned(s)),
        Some(_) => None,
        None => Some("clock offset unknown".to_owned()),
    };
    let clock = clock.into_iter().collect();
    // Its counts are of the health of a relay, not of what collect does with it: beside the total of `collect` they
    // read as a second one.
    if !style.detail {
        return vec![last, clock];
    }
    let round = c
        .last_round_ms
        .map(|ms| format!("last round ended {}", ago(ms)));
    last.extend(round);
    let r = &c.relays;
    let health = match (r.up, r.down, r.unknown) {
        (Some(up), Some(down), Some(unknown)) => {
            let refusing = r.refusing.unwrap_or(0).into();
            super::census::words(style, [up, down, unknown].map(u64::from), refusing)
        }
        _ => Vec::new(),
    };
    vec![last, health, clock]
}

/// `next: backup in 2 h 10 min · verify in 2 h 40 min`: the next two of the four daily jobs that a user plans around.
/// The others end in a moment or run only when there is work for them; the document has every job
/// (docs/spec/code.md#maintain-jobs). Below them the month that `keep` removes next, once it is announced,
/// the share of the text index while it is built, or why it stopped, the statistics that are counted from the whole record, the
/// run that waits for space, and what a guard holds.
fn maintain_facts(doc: &StatusDoc, m: &MaintainStatus) -> Vec<Vec<String>> {
    let jobs = m
        .next
        .iter()
        .filter_map(|job| match job.job.as_str() {
            "backup_verify" => Some(("verify", job)),
            "backup" => Some(("backup", job)),
            "compaction" => Some(("compaction", job)),
            "scrub" => Some(("scrub", job)),
            _ => None,
        })
        .take(2);
    let again = failed_first(m.failed.as_deref().unwrap_or_default()).and_then(|(_, first)| {
        let again = format!("{} again", inert_line(&first.table));
        Some((again, first.next_ms?))
    });
    let jobs = jobs.map(|(name, job)| (name.to_owned(), job.at_ms));
    let jobs: Vec<String> = (again.into_iter().chain(jobs).enumerate())
        .map(|(i, (name, at_ms))| {
            let when = if at_ms <= doc.as_of_ms {
                "due now".to_owned()
            } else {
                format!("in {}", age_between(doc.as_of_ms, at_ms))
            };
            let head = if i == 0 { "next: " } else { "" };
            format!("{head}{name} {when}")
        })
        .collect();
    let jobs = if jobs.is_empty() {
        vec!["no job is planned".to_owned()]
    } else {
        jobs
    };
    let keep = m.keep.as_ref().map(|k| {
        let when = if k.at_ms <= doc.as_of_ms {
            "now".to_owned()
        } else {
            format!("in {}", age_between(doc.as_of_ms, k.at_ms))
        };
        let (month, keep) = (inert_line(&k.month), inert_line(&k.keep));
        vec![format!("keep removes {month} {when} (keep = {keep})")]
    });
    let index = m.text_index.as_ref().and_then(|index| match &index.stop {
        Some(stop) => Some(vec![index_stopped(stop)]),
        None if index.state == SearchSurface::Building => {
            Some(vec![format!("text index build ({} %)", index.progress)])
        }
        None => None,
    });
    let waiting = m.waiting.iter().map(|w| {
        let job = inert_line(&w.job);
        vec![match w.of.as_str() {
            "live" => format!("{job} waits for live"),
            of => format!("{job} waits for the end of {}", inert_line(of)),
        }]
    });
    let space = m.waits_for_space.as_ref().map(|w| {
        let table = inert_line(&w.table);
        vec![
            format!(
                "{table} waits for {} of free space",
                disk_size(w.need_bytes)
            ),
            format!("needs {} more free space", disk_size(w.missing_free_bytes)),
        ]
    });
    let counting = m.counting.iter().map(|c| {
        let (table, done) = (inert_line(&c.table), thousands(c.done));
        let months = thousands(c.months);
        vec![format!(
            "counts {table} from the whole record: {done} of {months} months"
        )]
    });
    std::iter::once(jobs)
        .chain(keep)
        .chain(index)
        .chain(counting)
        .chain(waiting)
        .chain(space)
        .chain(failures(m))
        .chain(refetches(doc, m))
        .chain(held_back(doc, m))
        .collect()
}

/// The statistics whose last run failed, each with its reason, and those that wait behind one of them. The next try is
/// among the next jobs.
fn failures(m: &MaintainStatus) -> Vec<Vec<String>> {
    const NAMED: usize = 3;
    let failed = m.failed.iter().flatten();
    let (waiting, own): (Vec<_>, Vec<_>) = failed.partition(|f| f.waits_for.is_some());
    let mut lines: Vec<Vec<String>> = (own.iter().take(NAMED))
        .map(|failed| vec![inert_line(&failed.says()), failed.tried()])
        .collect();
    let more = own.get(NAMED..).unwrap_or_default();
    if !more.is_empty() {
        let more = few(more.iter().map(|failed| inert_line(&failed.table)), NAMED);
        lines.push(vec![format!("failed too: {more}")]);
    }
    if !waiting.is_empty() {
        let behind = few(
            waiting.iter().map(|failed| inert_line(&failed.table)),
            NAMED,
        );
        lines.push(vec![format!("behind them: {behind}")]);
    }
    lines
}

/// How far the refetch is that waits or runs, with the kinds behind it, and for a week what the last one that ended
/// brought (docs/spec/cli.md#refetch).
fn refetches(doc: &StatusDoc, m: &MaintainStatus) -> Vec<Vec<String>> {
    const SAID_MS: i64 = 7 * 86_400_000;
    let Some(r) = &m.refetch else {
        return Vec::new();
    };
    let holder = |n: u64| format!("{} with no known holder", thousands(n));
    let mut lines = Vec::new();
    if let Some(open) = &r.open {
        let mut facts = vec![match open.events {
            None => format!("refetch of kind {} waits", open.kind),
            Some(events) => format!(
                "refetch of kind {}: {} of {} events done",
                open.kind,
                thousands(open.done),
                thousands(events)
            ),
        }];
        let started = |ms| format!("started {} ago", age_between(ms, doc.as_of_ms));
        facts.extend(open.started_ms.map(started));
        facts.extend((open.no_holder > 0).then(|| holder(open.no_holder)));
        lines.push(facts);
        if !r.behind.is_empty() {
            let kinds = few(r.behind.iter().map(u16::to_string), 5);
            lines.push(vec![format!("behind it: kind {kinds}")]);
        }
    }
    let ended = r.ended.as_ref();
    if let Some(e) = ended.filter(|e| doc.as_of_ms - e.ended_ms < SAID_MS) {
        lines.push(vec![
            format!(
                "refetch of kind {} ended {} ago: {} richer",
                e.kind,
                age_between(e.ended_ms, doc.as_of_ms),
                thousands(e.raised)
            ),
            format!("{} that no relay gave", thousands(e.not_served)),
            holder(e.no_holder),
        ]);
    }
    lines
}

/// The work of maintain that waits for a removal of whole months, or until the disk has more free space than a guard
/// (docs/spec/data.md#prune-stats, docs/spec/flow.md#days).
fn held_back(doc: &StatusDoc, m: &MaintainStatus) -> Vec<Vec<String>> {
    let prune = m.statistics_held_by.as_deref() == Some(PRUNE);
    let prune = prune.then(|| vec!["daily statistics wait for a prune".to_owned()]);
    let Some(d) = &doc.disk else {
        return prune.into_iter().collect();
    };
    let wait = |guard: u64, work: &str| {
        // Where the guard ends: 1/15 of the refusal above it (docs/spec/flow.md#disk).
        let ends = guard.saturating_add(d.refuse_bytes / 15);
        let line = format!("{work} for more than {} of free space", disk_size(ends));
        (d.free_bytes < guard).then(|| vec![line])
    };
    let ranking = if m.rank.is_some() { "ranking, " } else { "" };
    let others = format!("{ranking}monthly statistics, rebuilds and compaction wait");
    let days = prune.or_else(|| wait(d.collection_guard_bytes, "daily statistics wait"));
    days.into_iter()
        .chain(wait(d.history_guard_bytes, &others))
        .collect()
}

/// `0014_tags_codec running · 12 of 88 partitions · 310 GB`: the heavy migration whose rewrite has not ended, the space
/// that its next partition misses, and the command that a waiting or a failed one asks for.
fn migration(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(m) = doc
        .roles
        .maintain
        .as_ref()
        .and_then(|m| m.migration.as_ref())
    else {
        return;
    };
    let name = inert_line(&m.name);
    let all = count(style, m.partitions);
    let mut facts = vec![
        format!("{name} {}", word(&m.state)),
        if m.partitions_done > 0 || m.state == HeavyState::Running {
            format!("{} of {all} partitions", count(style, m.partitions_done))
        } else {
            format!("{all} partitions")
        },
        disk_size(m.bytes),
    ];
    facts.extend(
        m.missing_free_bytes
            .map(|b| format!("needs {} more free space", disk_size(b))),
    );
    s.row("migration", &[facts]);
    if matches!(m.state, HeavyState::Waiting | HeavyState::Failed) {
        s.fix(LABEL, &[format!("bigbrotr migrate --confirm={name}")]);
    }
}

/// `run 412 of 2026-12-09 · 84 passes`: the last run of the ranking. Behind one that did not converge, and behind a graph
/// over the memory bound, stands the run whose keys the surfaces still show; behind one whose keys are gone, when a new
/// one comes.
fn ranking(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(r) = doc.roles.maintain.as_ref().and_then(|m| m.rank.as_ref()) else {
        return;
    };
    let mut facts = Vec::new();
    if let Some(over) = &r.over {
        facts.push(format!(
            "not computed: the graph of {} needs {} ({} nodes, {} edges), more than the bound of {}",
            inert_line(&over.as_of),
            bytes(over.need_bytes),
            count(style, over.nodes),
            count(style, over.edges),
            bytes(over.bound_bytes),
        ));
    } else if let Some(run) = &r.last {
        facts.push(format!("run {} of {}", run.run, inert_line(&run.as_of)));
        facts.push(format!("{} passes", run.passes));
        if !run.converged {
            facts.push("converged: false".to_owned());
        }
    } else {
        facts.push("no run yet".to_owned());
    }
    let shown = r.last.as_ref().filter(|_| r.over.is_none());
    if r.state == RankSurface::ComputedAnew {
        facts.push("its keys are gone, it is computed anew".to_owned());
        facts.push(r.due_ms.map_or_else(
            || "back some minutes after the statistics are complete".to_owned(),
            |ms| format!("due since {} UTC", minute(ms)),
        ));
    } else if shown.map(|run| run.run) != r.in_force {
        facts.push(r.in_force.map_or_else(
            || "no run in force".to_owned(),
            |run| format!("run {run} in force"),
        ));
    }
    s.row("rank", &[facts]);
}

/// The events that the record has got: rounded with `about`; exact, with the time of the start, in the first hours of
/// collect.
fn stored(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc, first: bool) {
    let short = |v: u64| rounded(style, v).unwrap_or_else(|| count(style, v));
    let sightings = vec![sightings(&doc.sightings, |v| match doc.sightings.count {
        Some(_) => short(v),
        None => rounded_up(style, v).unwrap_or_else(|| count(style, v)),
    })];
    let events = doc.stored.map(|n| {
        let shown = rounded(style, n).map_or_else(|| count(style, n), |v| format!("about {v}"));
        format!("{shown} {}", if n == 1 { "event" } else { "events" })
    });
    let Some(n) = &doc.seen else {
        // Without collect, or before it has written, an import can have brought all there is.
        // An installation that never collected and imported has no such line.
        let why = doc.sightings.no_count();
        let number = doc.sightings.number();
        let some = number.is_some_and(|(_, n)| n > 0) || why == Some(MissingWord::NotRecorded);
        let of = doc.imported.as_ref().map_or("", |_| " from relays");
        let nothing = doc.collects.then(|| format!("nothing{of} yet"));
        let facts: Vec<String> = events.into_iter().chain(nothing).collect();
        let counted = (doc.collects || !facts.is_empty() || some).then_some(sightings);
        let lines: Vec<_> = (!facts.is_empty())
            .then_some(facts)
            .into_iter()
            .chain(counted)
            .collect();
        if !lines.is_empty() {
            s.row("stored", &lines);
        }
        return;
    };
    let mut facts: Vec<String> = events.into_iter().collect();
    let on = n.relays.map(|of| relays(style, of.into()));
    if doc.imported.is_some() {
        // the first number is what the archive holds, with what was imported
        let from = on.unwrap_or_else(|| "relays".to_owned());
        facts.push(format!("{} from {from}", short(n.events)));
    } else if let (Some(of), Some(on)) = (facts.first_mut(), on) {
        of.push_str(&format!(" on {on}"));
    }
    facts.extend(match first {
        true => vec![format!("since {} UTC", minute(n.since_ms))],
        false => vec![
            format!("today {}", short(n.events_today)),
            format!("yesterday {}", short(n.events_yesterday)),
        ],
    });
    s.row("stored", &[facts, sightings]);
}

/// `8.30 billion sightings up to 2027-05-17`, on the first day `31,880 sightings so far, at 10:14 UTC`, with many rows
/// `at most 15.3 M`, or why there is no number: the one text of the count.
pub(super) fn sightings(n: &Sightings, number: impl Fn(u64) -> String) -> String {
    let Some((most, count)) = n.number() else {
        let why = n.no_count().unwrap_or(MissingWord::NotRead).label();
        return format!("sightings {why}");
    };
    let noun = if count == 1 { "sighting" } else { "sightings" };
    let until = match (&n.as_of, n.so_far_ms) {
        (Some(day), _) => format!("up to {}", inert(day)),
        (None, at) => format!("so far, at {} UTC", hour_minute(at.unwrap_or_default())),
    };
    format!("{most}{} {noun} {until}", number(count))
}

/// The longest name of a source that stands whole beside the number of its run in one line of 80 columns, also in ASCII.
const SOURCE_CHARS: usize = 55;

/// `run 3 of export:alice · 2.1 M new events · 2 h ago`: the last import. Where collect runs it stands until a day
/// after its end.
fn imported(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(i) = &doc.imported else { return };
    let ago = |ms: i64| format!("{} ago", age_between(ms, doc.as_of_ms));
    let when = match i.ended_ms {
        Some(ms) if doc.collects && doc.as_of_ms.saturating_sub(ms) > DAY_MS => return,
        Some(ms) => ago(ms),
        None => format!("not ended, started {}", ago(i.started_ms)),
    };
    let source = if style.tty {
        inert_cut(&i.source, SOURCE_CHARS)
    } else {
        inert(&i.source)
    };
    let mut run = vec![
        format!("run {} of {source}", i.import_id),
        format!("{} new events", count(style, i.events)),
    ];
    if i.ok == Some(false) {
        run.push(format!("rows were left out {}", style.attention()));
    }
    s.row("import", &[run, vec![when]]);
}

/// `author · not ended, started 3 min ago !`: a removal that runs or stopped in the middle, and what goes on with it.
/// `what` is a word of the program, never the key or the ids.
fn open_prune(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(p) = &doc.prune else { return };
    let ago = age_between(p.started_ms, doc.as_of_ms);
    let since = format!("not ended, started {ago} ago {}", style.attention());
    let left = "an answer can still hold what it removes".to_owned();
    let maintain = doc.roles.maintain.as_ref();
    let ends = if maintain.is_some_and(|m| runs(m.state)) {
        "if it stopped, maintain ends it in minutes when nothing holds it up"
    } else {
        "if it stopped, a start of maintain or the next prune ends it"
    };
    s.row(
        "prune",
        &[
            vec![inert(&p.what), since],
            vec![left],
            vec![ends.to_owned()],
        ],
    );
}

/// `1,211 of 1,812 relays done · at least 9 days left`, or that the disk stops it. Once no more than the present state
/// from before its first day is left, that stands in place of the days.
pub(super) fn history_left(style: &Style, doc: &StatusDoc, c: &CollectStatus) -> Vec<String> {
    if doc
        .disk
        .is_some_and(|d| d.free_bytes < d.history_guard_bytes)
    {
        return vec![format!(
            "stopped: the disk is almost full {}",
            style.attention()
        )];
    }
    let mut facts = history_done(style, c);
    facts.extend(days_left(c));
    let alone = c.history.present.as_ref().filter(|p| p.alone);
    facts.extend(alone.map(|p| {
        format!(
            "only the newest profiles and lists from before {} are left",
            inert(&p.before)
        )
    }));
    facts
}

/// `about 9 days left`, while it is known; `at least` under a limit that all relays share, where the slowest host can take
/// far longer than all at the pace of all (docs/spec/flow.md#history-days).
pub(super) fn days_left(c: &CollectStatus) -> Option<String> {
    let shared = c.history.end.as_deref().and_then(shared_limit).is_some();
    c.history.days_left.map(|days| match (days, shared) {
        (0, false) => "less than a day left".to_owned(),
        (0, true) => "at least some hours left".to_owned(),
        (days, false) => format!("about {} left", days_words(days)),
        (days, true) => format!("at least {} left", days_words(days)),
    })
}

/// `0 of 698 relays done, 357 begun`.
pub(super) fn history_done(style: &Style, c: &CollectStatus) -> Vec<String> {
    vec![c.relays.history_words(|n| count(style, n))]
}

/// `0.4 of 1.5TB this month`, then which relays the cap leaves live; with `!` that it is reached.
fn traffic(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(t) = &doc.traffic else {
        return;
    };
    let used = or_dash(t.month_bytes, |used| used_of(used, t.cap_bytes));
    let mut facts = vec![format!("{used} of {} this month", size::text(t.cap_bytes))];
    if t.cap_reached {
        let what = "the cap is reached, and collect waits for the next month";
        facts.push(format!("{what} {}", style.attention()));
    } else if let Some(c) = (doc.roles.collect.as_ref()).filter(|c| c.relays.beyond_traffic > 0) {
        let r = &c.relays;
        let [live, out] = [r.live, r.beyond_traffic].map(|n| count(style, n.into()));
        facts.push(format!(
            "live on {live} of {}",
            relays(style, r.collected())
        ));
        facts.push(format!("{out} out of live are read each hour or each day"));
    }
    s.row("traffic", &[facts]);
}

/// The part of a break in the words of a person: nothing for one of every address.
pub(super) const fn over(broken: Broken) -> &'static str {
    match broken {
        Broken::All => "",
        Broken::V4 => " over IPv4",
    }
}

/// `opens 2 connections/s, set to 20 · 20/s broke it 3 h ago · it rises by itself, to 20/s in 21 h`: the pace that the
/// path carries, and why it is not the one of the configuration; before it, that the network takes no new connection now.
/// A network that holds fewer connections than there are relays gives no way out but fewer connections, or another
/// network.
pub(super) fn network(
    s: &mut Screen<'_>,
    style: &Style,
    network: Option<&NetworkPace>,
    now_ms: i64,
) {
    let Some(n) = network else { return };
    let mut groups = Vec::new();
    if let Some(holds) = n.holds {
        let open = count(style, holds.into());
        groups.push(vec![format!(
            "takes no new connection beside {open} open ones {}",
            style.attention()
        )]);
        // The checks of the census need some of them.
        let most = (holds - holds / 10).max(1);
        groups.push(vec![
            format!("set [resources] connections = {most}"),
            "or use a network that holds more".to_owned(),
        ]);
    } else if let Some(broken) = n.broken {
        let over = over(broken);
        groups.push(vec![format!(
            "takes no new connection{over} now {}",
            style.attention()
        )]);
        groups.push(vec!["one relay at a time tries it".to_owned()]);
        // Then the relays of the canary are down, and the path is not.
        groups.push(vec![
            "if other programs do connect: bigbrotr status census -v".to_owned(),
        ]);
    }
    let max = count(style, n.connections_per_s_max.into());
    if n.connections_per_s < n.connections_per_s_max {
        let now = n.connections_per_s.into();
        let pace = counted(style, now, "connection/s", "connections/s");
        let mut facts = vec![format!("opens {pace}, set to {max}")];
        if let (Some(broke), Some(at)) = (n.broke_per_s, n.broke_ms) {
            let broke = count(style, broke.into());
            let ago = age_between(at, now_ms);
            let ends = at.saturating_add(KEEP_MS);
            let ends = match ends > now_ms {
                true => format!("in {}", age_between(now_ms, ends)),
                false => "with the next round that passes".to_owned(),
            };
            facts.push(format!("{broke}/s broke it {ago} ago"));
            facts.push(format!("it rises by itself, to {max}/s {ends}"));
        }
        groups.push(facts);
    }
    s.row("network", &groups);
}

/// `used` in the unit of the text of `cap`, which stands beside it, so it names no unit of its own.
fn used_of(used: u64, cap: u64) -> String {
    let unit = size::unit(cap);
    match (u128::from(used) * 10 + u128::from(unit / 2)) / u128::from(unit) {
        0 if used > 0 => "less than 0.1".to_owned(),
        tenths => format!("{}.{}", tenths / 10, tenths % 10),
    }
}

/// `412 GB used · 3.19 TB free · about 6 years left`; from a guard on also the size of the file system and what stops
/// at which free space.
fn disk_room(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some(d) = &doc.disk else {
        return s.row("disk", &[vec!["not known yet".to_owned()]]);
    };
    let low = doc.alerts.iter().flatten().any(|a| a.name == "DiskLow");
    let used = format!("{} used", disk_size(d.used_bytes));
    let free = format!("{} free", disk_size(d.free_bytes));
    let mark = if d.free_bytes < d.collection_guard_bytes {
        format!(" {}", style.fail())
    } else if low || d.free_bytes < d.history_guard_bytes {
        held(style, doc, "DiskLow")
    } else {
        let mut facts = vec![used, free];
        facts.extend(
            d.days_to_history_guard
                .filter(|days| *days > 0)
                .map(|days| format!("about {} left", days_words(days))),
        );
        s.row("disk", &[facts]);
        return;
    };
    s.row(
        "disk",
        &[
            vec![
                used,
                format!("{free} of {}{mark}", disk_size(d.volume_bytes)),
            ],
            vec![
                format!("history stops below {}", disk_size(d.history_guard_bytes)),
                format!("live below {}", disk_size(d.collection_guard_bytes)),
                format!("inserts below {}", disk_size(d.refuse_bytes)),
            ],
        ],
    );
}

/// Days left in the largest unit that keeps a whole number: `40 days`, `5 months`, `6 years`.
pub(super) fn days_words(days: u32) -> String {
    let d = u64::from(days);
    let (n, unit) = if d < 90 {
        (d, "day")
    } else if d < 730 {
        ((d * 100 + 1522) / 3044, "month")
    } else {
        ((d * 100 + 18262) / 36525, "year")
    };
    if n == 1 {
        format!("1 {unit}")
    } else {
        format!("{} {unit}s", thousands(n))
    }
}

/// `1 of 112 partitions not proven`, while a partition of the newest backup has no passed proof.
pub(in crate::render) fn not_proven(style: &Style, unproven: u64, total: u64) -> Option<String> {
    let (n, all) = (count(style, unproven), count(style, total));
    (unproven > 0).then(|| format!("{n} of {all} partitions not proven"))
}

/// `last proven 12 d ago`, or `not_proven`; `None` before a backup.
pub(super) fn proven(
    style: &Style,
    last_ms: Option<i64>,
    unproven: u64,
    total: u64,
    now_ms: i64,
) -> Option<String> {
    let last = last_ms.map(|at| format!("last proven {} ago", age_between(at, now_ms)));
    not_proven(style, unproven, total).or(last)
}

/// `s3 · last ok 3 h ago · last proven 12 d ago`, with `!` after the one that `BackupLate` fires on: the last of its
/// line, as every mark, so the other one goes to the next. No line without a target: `setup` says it.
fn backup(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let Some((b, target)) = doc
        .backup
        .as_ref()
        .and_then(|b| b.target.as_deref().map(|t| (b, t)))
    else {
        return;
    };
    let v = &b.verify;
    let (unproven, total) = (v.unproven.into(), v.cycle_total.into());
    let mut last = b.last_ok_ms.map_or_else(
        || "none yet".to_owned(),
        |t| format!("last ok {} ago", age_between(t, doc.as_of_ms)),
    );
    let mut proven = proven(style, v.last_proven_ms, unproven, total, doc.as_of_ms);
    let mut below = None;
    if doc.alerts.iter().flatten().any(|a| a.name == "BackupLate") {
        let is_made = b
            .last_ok_ms
            .is_some_and(|t| doc.as_of_ms.saturating_sub(t) <= BACKUP_LATE_MS);
        if let Some(proven) = proven.as_mut().filter(|_| is_made) {
            *proven = format!("{proven} {}", style.attention());
        } else {
            last = format!("{last} {}", style.attention());
            below = proven.take();
        }
    }
    let failure = v
        .last_failure_ms
        .map(|t| format!("{} the verify of {} UTC failed", style.fail(), minute(t)));
    let facts = [inert_line(target), last].into_iter().chain(proven);
    let below = below.into_iter().collect();
    s.row(
        "backup",
        &[facts.collect(), below, failure.into_iter().collect()],
    );
}

/// Collect above 90 % of its limit, with `!`; else no line. No role reads the memory of an engine.
fn memory(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let m = &doc.memory;
    if memory_high(&m.collect) {
        let high = format!("collect {} {}", memory_use(&m.collect), style.attention());
        s.row("memory", &[vec![high]]);
    }
}

pub(super) fn memory_high(m: &MemoryUse) -> bool {
    m.used_bytes
        .is_some_and(|used| float(used) > 0.9 * float(m.limit_bytes))
}

/// `2.1 of 2.48 GB`: the reading with one decimal, the limit with two.
pub(super) fn memory_use(m: &MemoryUse) -> String {
    format!("{} of {} GB", or_dash(m.used_bytes, gb1), gb(m.limit_bytes))
}

/// `09:12 UTC` on the day of `now`, `2027-07-06 11:20 UTC` on another one.
fn instant(at: i64, now: i64) -> String {
    if same_day(at, now) {
        format!("{} UTC", hour_minute(at))
    } else {
        format!("{} UTC", minute(at))
    }
}

/// Both on one UTC day.
fn same_day(a: i64, b: i64) -> bool {
    let day = |ms: i64| ms.div_euclid(86_400_000);
    day(a) == day(b)
}

/// Each firing alert that the verdict does not name, with its fix under it, then the alerts that ended in the last 24
/// hours; the warnings likewise. `-v` names each.
fn alerts(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    let is_named = |a: &Alert| !style.detail && doc.verdict.reason.as_ref() == Some(&a.name);
    let list = |s: &mut Screen<'_>, name: &str, items: &[Alert]| {
        for (i, a) in items.iter().filter(|a| !is_named(a)).enumerate() {
            let label = if i == 0 || !style.tty { name } else { "" };
            let mut facts = vec![
                inert_line(&a.name),
                word(&a.severity),
                format!("since {}", instant(a.since_ms, doc.as_of_ms)),
            ];
            if !a.value.is_empty() {
                facts.push(inert_line(&a.value));
            }
            s.row(label, &[facts]);
            s.fix(LABEL + 2, &inert_all(&a.fix));
        }
    };
    if let Some(firing) = &doc.alerts {
        list(s, "alerts", firing);
        let ended = doc.alerts_ended.as_ref().map(|ended| {
            let items: Vec<String> = ended
                .iter()
                .map(|a| {
                    format!(
                        "{} {} {} {} UTC",
                        inert_line(&a.name),
                        if same_day(a.since_ms, a.ended_ms) {
                            hour_minute(a.since_ms)
                        } else {
                            minute(a.since_ms)
                        },
                        Mark::To.show(style),
                        hour_minute(a.ended_ms)
                    )
                })
                .collect();
            items
        });
        // the first line of the alerts has their label
        let others = firing.iter().filter(|a| !is_named(a)).count();
        let label = if others == 0 || !style.tty {
            "alerts"
        } else {
            ""
        };
        match ended {
            Some(mut items) if !items.is_empty() => {
                if let Some(first) = items.first_mut() {
                    first.insert_str(0, "ended in the last 24 h: ");
                }
                s.row(label, &[items]);
            }
            _ if firing.is_empty() => s.some_row("alerts", &[vec!["none".to_owned()]]),
            _ => {}
        }
    }
    list(s, "warnings", doc.warnings.as_deref().unwrap_or_default());
}

/// `on · last alert sent 09:12 UTC · heartbeat on`, and each target that takes no post on a line of its own, with
/// `last_sent_ms` (docs/spec/api.md#res-status): `since` when the alert fails, but `at` the last request of the
/// heartbeat, which is not retried. Never a URL (docs/spec/deploy.md#monitoring). The heartbeat stops while the
/// verdict is `fail`, and while maintain evaluates no rule (`unknown`). No line with both off: `setup` says it.
fn notify(s: &mut Screen<'_>, style: &Style, doc: &StatusDoc) {
    if ![&doc.notify, &doc.heartbeat]
        .into_iter()
        .flatten()
        .any(|d| d.on)
    {
        return;
    }
    let on =
        |d: &Option<Delivery>| or_dash(d.as_ref(), |d| if d.on { "on" } else { "off" }.to_owned());
    let running = |d: &Option<Delivery>| d.clone().filter(|d| d.on);
    let mut facts = vec![on(&doc.notify)];
    let mut failed = Vec::new();
    if let Some(d) = running(&doc.notify) {
        if d.last_error.is_some() {
            failed.push(("last alert", "since", d));
        } else if let Some(t) = d.last_sent_ms {
            facts.push(format!("last alert sent {}", instant(t, doc.as_of_ms)));
        }
    }
    let beats = running(&doc.heartbeat);
    facts.extend(match &beats {
        Some(_)
            if matches!(
                doc.verdict.state,
                VerdictState::Fail | VerdictState::Unknown
            ) =>
        {
            let since = doc
                .alerts
                .iter()
                .flatten()
                .find(|a| Some(&a.name) == doc.verdict.reason.as_ref())
                .map(|a| format!(" at {}", instant(a.since_ms, doc.as_of_ms)));
            Some(format!("heartbeat stopped{}", since.unwrap_or_default()))
        }
        // `setup` says that it is off
        None if doc
            .setup
            .iter()
            .flatten()
            .any(|gap| gap.id == SetupId::Heartbeat) =>
        {
            None
        }
        _ => Some(format!("heartbeat {}", on(&doc.heartbeat))),
    });
    failed.extend(
        beats
            .filter(|d| d.last_error.is_some())
            .map(|d| ("last heartbeat", "at", d)),
    );
    let groups: Vec<Vec<String>> = std::iter::once(facts)
        .chain(failed.into_iter().map(|(what, word, d)| {
            let time = d.last_sent_ms.map_or_else(String::new, |t| {
                format!(" {word} {}", instant(t, doc.as_of_ms))
            });
            vec![format!(
                "{} {what} failed{time}: {}",
                style.fail(),
                inert_line(&d.last_error.unwrap_or_default())
            )]
        }))
        .collect();
    s.row("notify", &groups);
}

#[cfg(test)]
mod page;
#[cfg(test)]
pub(super) mod tests;
