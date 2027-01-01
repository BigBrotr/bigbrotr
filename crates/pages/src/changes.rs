//! What changed in a week or a month: relays that came and went, days and kinds that are not as usual.

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{AS_OF, Asked, Choice, choice, main};
use crate::page::{AsOf, Fact, Page, Part, Section, no_data, pairs, text};
use crate::say;
use crate::shape::{self, At, Counts, OverTime};
use crate::things::Names;
use crate::to::{Place, To};

/// The answer of `/v1/changes`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Changes {
    pub as_of: u64,
    pub asked: Asked,
    #[serde(serialize_with = "shape::day")]
    #[schemars(with = "String")]
    pub from: Date,
    #[serde(serialize_with = "shape::day")]
    #[schemars(with = "String")]
    pub to: Date,
    pub names: Names,
    /// Relays, each with the time of the change.
    pub new: Option<Counts>,
    pub no_answer: Option<Counts>,
    pub refuse_us: Option<Counts>,
    /// Their host answers, and not as a relay.
    pub errors: Option<Counts>,
    /// With the days that they gave no answer.
    pub online_again: Option<Counts>,
    pub events_by_day: Option<OverTime>,
    /// Days with 40 % more or less events than usual; none of them had a time without data.
    pub unusual_days: Option<Counts>,
    /// Kinds, hashtags, clients: in this time, as usual (the four weeks before), the change.
    pub more: Option<Counts>,
    pub less: Option<Counts>,
    /// Copies, by relay.
    pub no_longer_found: Option<Counts>,
    /// Events that no relay has any more, by the year written in them.
    pub on_no_relay: Option<Counts>,
}

pub const CHOICES: [Choice; 2] = [
    main(choice(
        "In",
        "period",
        &[("", "A week"), ("month", "A month")],
    )),
    AS_OF,
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("new", "new"),
    ("no-answer", "no_answer"),
    ("refuse-us", "refuse_us"),
    ("errors", "errors"),
    ("online-again", "online_again"),
    ("no-longer-found", "no_longer_found"),
    ("on-no-relay", "on_no_relay"),
    ("events-by-day", "events_by_day"),
    ("unusual-days", "unusual_days"),
    ("more", "more"),
    ("less", "less"),
];

pub fn page(c: &Changes) -> Page {
    let at = At {
        names: &c.names,
        now: c.as_of,
    };
    let relays = |state: &str| To::from(Place::Relays).with("now", state);
    let new = To::from(Place::Relays).with("order", "new");
    let statistic = |name| To::from(Place::Statistic(name));
    let first = Section::first(vec![c.asked.form(&CHOICES)]);
    let by_day = Section::of(
        "events-by-day",
        "Events by day",
        "events_by_day",
        c.events_by_day.as_ref(),
        OverTime::chart,
    );
    // the whole lists are those of now
    let is_past = c.asked.get("as_of").is_some();
    let some = |id, name, counts, all: To| match is_past {
        true => at.counts(id, name, "Relay", counts),
        false => at.first_of(id, name, "Relay", counts, all),
    };
    let mut of_relays = pairs([
        some("new", "New", &c.new, new).open(),
        some("no-answer", "No answer", &c.no_answer, relays("no_answer")).open(),
        some("refuse-us", "Refuse us", &c.refuse_us, relays("refuses")).open(),
        some("errors", "Answer with an error", &c.errors, relays("error")).open(),
        some(
            "online-again",
            "Online again",
            &c.online_again,
            relays("online"),
        )
        .open(),
        some(
            "no-longer-found",
            "No longer found",
            &c.no_longer_found,
            statistic("no-longer-found"),
        )
        .note("Less those that were found again."),
    ]);
    of_relays.push(vec![at.counts(
        "on-no-relay",
        "On no relay",
        "Written in",
        &c.on_no_relay,
    )]);
    let mut of_events = vec![vec![
        by_day.note("By the time written in them."),
        at.counts("unusual-days", "Unusual days", "Day", &c.unusual_days),
    ]];
    of_events.push(vec![
        at.counts("more", "More than usual", "Name", &c.more),
        at.counts("less", "Less than usual", "Name", &c.less),
    ]);
    Page {
        to: c.asked.to(Place::Changes),
        title: text("Changes").into(),
        about: text(format!("{}, against the four weeks before.", span(c))).into(),
        as_of: AsOf::Day(c.to),
        rows: vec![vec![first]],
        groups: crate::page::groups([
            ("relays", "Relays", of_relays),
            ("events", "Events", of_events),
        ]),
    }
}

/// `23 Dec 2026 to 30 Dec 2026`
fn span(c: &Changes) -> String {
    format!("{} to {}", say::day(c.from), say::day(c.to))
}

/// On the first page: how many relays changed, and what moved most.
pub(crate) fn in_short(c: &Changes, at: At) -> Section {
    let first = |name: &'static str, counts: &Option<Counts>| {
        let fact = |counts: &Counts| {
            let row = counts.rows.first().map(|(thing, _)| thing.line(at.names));
            let many = |total| Fact::new(name, say::many(total, "relay", "relays"));
            Fact::of(name, counts.total, many).more(row.unwrap_or_default())
        };
        Fact::of(name, counts.as_ref(), fact)
    };
    let relays = vec![
        first("New", &c.new),
        first("No answer", &c.no_answer),
        first("Refuse us", &c.refuse_us),
        first("Answer with an error", &c.errors),
        first("Online again", &c.online_again),
    ];
    let mut parts = vec![Part::Facts(relays)];
    for (name, counts) in [("More than usual", &c.more), ("Less than usual", &c.less)] {
        parts.push(Part::Title(name.to_owned()));
        parts.push(match counts {
            None => Part::Line(no_data().into()),
            Some(counts) if counts.rows.is_empty() => Part::Line(text("Nothing.").into()),
            Some(counts) => Part::Table(counts.table("Name", at.names, at.now)),
        });
    }
    Section::new("changes", "Changes", parts).note(format!("{}.", span(c)))
}
