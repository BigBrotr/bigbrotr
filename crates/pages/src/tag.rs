//! One tag, and one value of a tag.

use schemars::JsonSchema;
use serde::Serialize;

use crate::events::{self, Row};
use crate::filter::{AS_OF, Asked, Choice};
use crate::list::List;
use crate::page::{AsOf, CountedTo, Fact, Page, Part, Section, pairs, quiet, text};
use crate::say;
use crate::shape::{self, At, Counts, Moved, OverTime, over_time};
use crate::things::{self, Names, tag_meaning};
use crate::to::{Place, To};

/// The answer of `/v1/tag/NAME`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Tag {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    pub tag: String,
    pub names: Names,
    /// The events that have it.
    pub events: Option<u64>,
    pub share_of_all: Option<f64>,
    pub in_30_days: Option<Moved>,
    pub pubkeys: Option<u64>,
    pub pubkeys_in_30_days: Option<u64>,
    pub tags_per_event: Option<f64>,
    pub most_in_one_event: Option<u64>,
    /// How many different values it has.
    pub values_known: Option<u64>,
    pub values_in_30_days: Option<u64>,
    pub kinds: Option<Counts>,
    /// Of 30 days: events, by month, pubkeys.
    pub values: Option<Counts>,
    pub over_time: Option<OverTime>,
}

/// The events of a tag, by the `filter` of its name or of its name and value. None for a name of more than a letter: the
/// relays give no events by it, and no list has them (NIP-01).
fn of_events(tag: &str, filter: String) -> Option<To> {
    let is_letter = matches!(tag.as_bytes(), [letter] if letter.is_ascii_alphabetic());
    is_letter.then(|| To::from(Place::Events).with("tag", filter))
}

/// What a reader can choose of a tag.
pub const CHOICES: [Choice; 1] = [AS_OF];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("kinds", "kinds"),
    ("values", "values"),
    ("over-time", "over_time"),
];

pub fn page(t: &Tag) -> Page {
    let at = At {
        names: &t.names,
        now: t.as_of,
    };
    let (what, nip) = tag_meaning(&t.tag);
    let mut facts = vec![
        Fact::of("Events", t.events, |events| {
            shape::all_time(events, t.share_of_all)
        }),
        shape::in_30_days(t.in_30_days),
        shape::of_which("Pubkeys", t.pubkeys, t.pubkeys_in_30_days),
        Fact::of("In one event", t.tags_per_event, |average| {
            let most = t
                .most_in_one_event
                .map_or(String::new(), |n| format!("; the most {}", say::count(n)));
            Fact::new("In one event", format!("{average:.1}"))
                .more(quiet(format!("on average{most}")))
        }),
        shape::of_which("Values", t.values_known, t.values_in_30_days),
    ];
    facts.push(Fact::new("NIP", things::nip(nip)));
    let kinds = at.counts("kinds", "Kinds", "Kind", &t.kinds).open();
    let values = match &t.values {
        Some(values) => {
            let next = t.asked.next(Place::Tag(t.tag.clone()), &values.next);
            let table =
                values
                    .table("Value", at.names, at.now)
                    .pages(values.first, values.total, next);
            Section::of("values", "Values", "values", Some(values), |_| {
                vec![Part::Table(table)]
            })
            .count(values.total)
        }
        None => at.counts("values", "Values", "Value", &t.values),
    };
    let what = if what.is_empty() {
        "No NIP defines it. ".to_owned()
    } else {
        format!("{}. ", say::capital(what))
    };
    let latest = of_events(&t.tag, t.tag.clone()).map(|to| text("Latest events").to(to));
    Page {
        to: t.asked.to(Place::Tag(t.tag.clone())),
        title: text(format!("Tag {}", t.tag)).into(),
        about: [Some(text(what)), latest].into_iter().flatten().collect(),
        as_of: AsOf::Now,
        rows: vec![
            vec![
                Section::first(vec![Part::Facts(facts), t.asked.form(&CHOICES)]),
                kinds,
            ],
            vec![values.note("30 days, the 1,000 values that most pubkeys used.")],
            vec![over_time(&t.over_time)],
        ],
        groups: vec![],
    }
    .counted(t.counted_to)
}

/// The answer of `/v1/tag/NAME/VALUE`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Value {
    pub as_of: u64,
    pub tag: String,
    pub value: String,
    pub names: Names,
    /// `null` for a tag whose values are not counted.
    pub events: Option<u64>,
    pub first_event: Option<u64>,
    pub in_30_days: Option<Moved>,
    pub pubkeys_in_30_days: Option<u64>,
    /// The share of the events of 30 days that the 10 most active pubkeys wrote.
    pub of_first_10_pubkeys: Option<f64>,
    pub copies_per_event: Option<f64>,
    pub on_one_relay_only: Option<f64>,
    /// The same word with other large and small letters.
    pub also_written: Option<Vec<String>>,
    pub events_by_month: Option<OverTime>,
    pub latest: Option<List<Row>>,
    pub kinds: Option<Counts>,
    /// Other values of the same tag in the same events.
    pub together_with: Option<Counts>,
    pub relays: Option<Counts>,
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS_OF_A_VALUE: &[(&str, &str)] = &[
    ("events-by-month", "events_by_month"),
    ("latest", "latest"),
    ("kinds", "kinds"),
    ("together-with", "together_with"),
    ("relays", "relays"),
];

pub fn value_page(v: &Value) -> Page {
    let at = At {
        names: &v.names,
        now: v.as_of,
    };
    let here = || Place::TagValue(v.tag.clone(), v.value.clone());
    let all = of_events(&v.tag, format!("{}={}", v.tag, v.value));
    let since = v.first_event.and_then(say::date);
    let since = since.map(|day| quiet(format!("since {}", say::day(day))));
    let mut facts = vec![
        Fact::of("Events", v.events, |events| {
            Fact::number("Events", events, "", "").more(since.into_iter().collect::<Vec<_>>())
        }),
        shape::in_30_days(v.in_30_days),
        Fact::of("Pubkeys", v.pubkeys_in_30_days, |n| {
            Fact::new("Pubkeys", say::count(n)).more(quiet("30 days"))
        }),
        Fact::of("First 10 pubkeys", v.of_first_10_pubkeys, |share| {
            Fact::new("First 10 pubkeys", say::share(share)).more(quiet("of the events, 30 days"))
        }),
        shape::copies(v.copies_per_event, v.on_one_relay_only),
    ];
    let also = v.also_written.iter().filter(|all| !all.is_empty());
    facts.extend(also.map(|all| Fact::new("Also written", all.join(", "))));
    let by_month = v.events_by_month.as_ref();
    let by_month = Section::of(
        "events-by-month",
        "Events by month",
        "events_by_month",
        by_month,
        OverTime::chart,
    );
    let latest = Section::of(
        "latest",
        "Latest events",
        "latest",
        v.latest.as_ref(),
        |list| vec![Part::Table(events::table(at, &list.rows, true))],
    );
    let latest = match (&v.latest, all) {
        (Some(list), Some(all)) => latest.all(list.rows.len(), list.total, all),
        _ => latest,
    };
    let kinds = at.counts("kinds", "Kinds", "Kind", &v.kinds);
    let together = at.counts("together-with", "Together with", "Value", &v.together_with);
    let relays = at.counts("relays", "Relays", "Relay", &v.relays);
    let mut rows = vec![
        vec![Section::first(vec![Part::Facts(facts)]), by_month.open()],
        vec![latest],
    ];
    rows.extend(pairs([
        kinds.note("30 days."),
        together.note("30 days."),
        relays.note("30 days."),
    ]));
    let what = match tag_meaning(&v.tag).0 {
        "" => vec![],
        what => vec![text(format!("{} · ", say::capital(what)))],
    };
    let tag = text(format!("tag {}", v.tag)).to(Place::Tag(v.tag.clone()));
    Page {
        to: here().into(),
        title: text(if v.tag == "t" {
            format!("#{}", v.value)
        } else {
            v.value.clone()
        })
        .into(),
        about: what.into_iter().chain([tag]).collect(),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
}
