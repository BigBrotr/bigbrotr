//! This installation: whether its numbers can be trusted, its own relay, and, for the operator, whether it is well.

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;

use crate::list::List;
use crate::overview::ReadingBack;
use crate::page::{
    AsOf, Cell, Column, CountedTo, FIRST_COUNT, Fact, Line, Message, Page, Part, Role, Section,
    Table, Text, care, code, groups, pairs, quiet, text,
};
use crate::say::{self, Unit};
use crate::shape::{At, Counts, OverTime};
use crate::things::{self, Names, relay, seconds};
use crate::to::{Place, To};

/// The answer of `/v1/installation`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Installation {
    pub as_of: u64,
    pub name: Option<String>,
    pub contact: Option<String>,
    /// When it began; `null` before it has looked at anything.
    pub since: Option<u64>,
    pub version: String,
    /// Everybody can read it.
    pub public: bool,
    /// The database of the events answers; what it alone knows is `null` while it does not.
    pub record_answers: bool,
    pub names: Names,
    pub events: u64,
    pub copies: Option<u64>,
    pub newest_ms: Option<i64>,
    pub counted_to: Option<CountedTo>,
    pub looks_at: LooksAt,
    /// Of an installation with few relays: each, and how far back it is read.
    pub reading: Option<Counts>,
    /// Events by the day on which they were found.
    pub found_by_day: Option<OverTime>,
    /// The share of the relays that are read, by month of the events.
    pub read_by_month: Option<OverTime>,
    /// The times in which it was not running.
    pub no_data: Option<List<Gap>>,
    /// The events that relays gave and that are not valid, by reason, in 24 hours.
    pub not_valid: Option<Counts>,
    pub relay: Option<ItsRelay>,
    pub signs: Vec<Signs>,
    pub work: Work,
    pub backup: Option<Backup>,
    /// Processor, memory, traffic, events a second, by day.
    pub machine: Option<OverTime>,
    pub disk: Option<Disk>,
    pub room: Option<Counts>,
    /// In 24 hours, and the last time of each.
    pub errors: Option<Counts>,
    /// Only for the operator.
    pub operator: Option<Operator>,
}

/// What it was told to look at.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct LooksAt {
    pub relays: u64,
    pub live: u64,
    /// Relays with events, and those of them that are read to their first event.
    pub with_events: u64,
    pub read_to_first: u64,
    /// It looks for relays by itself; the others come from a file or from a command.
    pub finds_relays: bool,
    pub relays_from_file: u64,
    /// The first ones, and how many: `null` when they were not read in time.
    pub excluded: List<String>,
    /// Unix seconds; `null` for the first event of each relay.
    pub reads_back_to: Option<u64>,
    /// What is not kept for all time: `the text of kind 1059, for 30 days`.
    pub kept_shorter: Vec<String>,
    pub auth_at_relays: bool,
    pub memory_limit: Option<u64>,
    pub traffic_limit_a_month: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Gap {
    pub from: u64,
    pub until: u64,
    /// The share of its relays that were read for this time later.
    pub read_later: Option<f64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ItsRelay {
    pub url: String,
    pub reads: Option<String>,
    pub writes: bool,
    pub nips: Vec<u16>,
    pub max_limit: u64,
}

/// The facts that it signs for clients: NIP-66 of relays, NIP-85 of pubkeys.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Signs {
    pub nip: &'static str,
    /// `relays`, `pubkeys`
    pub about: &'static str,
    pub is_on: bool,
    pub signed: Option<u64>,
    pub last_at: Option<u64>,
    pub pubkey: Option<String>,
    pub also_sent_to: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Work {
    /// The newest events wait so long to be stored.
    pub behind_ms: Option<u64>,
    pub reading_back: Option<ReadingBack>,
    pub checks_in_24_hours: Option<u64>,
    pub counted_at: Option<u64>,
    pub counted_in_ms: Option<u64>,
    /// Each part of the program, and when it said last that it runs.
    pub parts: Vec<Running>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Running {
    pub name: String,
    pub is_well: bool,
    pub last_at: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Backup {
    /// `null` before the first one.
    pub last_at: Option<u64>,
    #[serde(serialize_with = "crate::shape::some_day")]
    #[schemars(with = "Option<String>")]
    pub goes_to: Option<Date>,
    pub size: Option<u64>,
    pub outside_this_machine: bool,
    /// Only for the operator.
    pub target: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Disk {
    pub free: u64,
    pub total: u64,
    pub growth_a_month: Option<u64>,
    /// `null` while that is not known.
    pub full_in_ms: Option<u64>,
    /// Below so much free room, no older events are read, and then no events at all.
    pub reading_stops_at: u64,
    pub collecting_stops_at: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Operator {
    pub to_do: Vec<ToDo>,
    pub readers: Option<Readers>,
    pub tokens: List<Token>,
    /// What is set, without a secret: the TOML that `bigbrotr config` prints.
    pub settings: String,
}

/// Something that only the operator can put right.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ToDo {
    pub title: String,
    pub words: String,
    /// `null` for a part that was never set up.
    pub since: Option<u64>,
    /// What to type or to write, line by line.
    pub commands: Vec<String>,
}

/// In 24 hours.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Readers {
    pub pages: u64,
    pub api: u64,
    pub refused: u64,
    pub searches: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Token {
    pub name: String,
    /// `everything`, `read`, `SQL`
    pub may: String,
    /// `null`: this serve does not know it.
    pub last_used: Option<u64>,
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("to-do", ""),
    ("looks-at", ""),
    ("work", ""),
    ("backup", ""),
    ("disk", ""),
    ("machine", "machine"),
    ("room", "room"),
    ("errors", "errors"),
    ("readers", ""),
    ("tokens", "operator.tokens"),
    ("settings", ""),
    ("reading", "reading"),
    ("found-by-day", "found_by_day"),
    ("read-by-month", "read_by_month"),
    ("no-data", "no_data"),
    ("not-valid", "not_valid"),
    ("relay", ""),
    ("signs", ""),
];

pub fn page(i: &Installation) -> Page {
    let at = At {
        names: &i.names,
        now: i.as_of,
    };
    let name = i
        .name
        .clone()
        .unwrap_or_else(|| "This installation".to_owned());
    let (mut rows, mut well) = (Vec::new(), well(i, at));
    match &i.operator {
        Some(operator) => {
            let to_do = Section::new("to-do", "To do", to_do(operator, i.as_of));
            let to_do = to_do
                .count(crate::page::whole(operator.to_do.len()))
                .note("Operator")
                .open();
            rows.push(vec![to_do, Section::first(vec![Part::Facts(facts(i))])]);
            well.extend(pairs(for_operator(operator, i.as_of)));
        }
        None => rows.push(vec![
            Section::first(vec![Part::Facts(facts(i))]),
            looks_at(i).open(),
        ]),
    }
    let mut trust = Vec::new();
    if i.operator.is_some() {
        trust.push(looks_at(i));
    }
    let days = i.found_by_day.as_ref();
    trust.push(Section::of(
        "found-by-day",
        "Events by the day they were found",
        "found_by_day",
        days,
        OverTime::chart,
    ));
    let months = i.read_by_month.as_ref();
    let months = Section::of(
        "read-by-month",
        "How far back we read",
        "read_by_month",
        months,
        OverTime::chart,
    );
    trust
        .push(months.note(
            "Share of the relays read to their first event, by month; this month up to now.",
        ));
    trust.push(no_data(i));
    trust.push(
        at.counts(
            "not-valid",
            "Events that are not valid",
            "Reason",
            &i.not_valid,
        )
        .note("24 hours; not kept."),
    );
    let mut trust = pairs(trust);
    if i.reading.is_some() {
        trust.insert(
            0,
            vec![at.first_of("reading", "Relays", "Relay", &i.reading, Place::Relays)],
        );
    }
    let its_relay = vec![vec![its_relay(i)], vec![signs(i, at)]];
    let (trust, its_relay) = (
        ("trust", "Can I trust the numbers", trust),
        ("its-relay", "Its relay", its_relay),
    );
    let well = ("well", "Is it well", well);
    let groups = if i.operator.is_some() {
        groups([well, trust, its_relay])
    } else {
        groups([trust, its_relay, well])
    };
    let reads = if i.public {
        "Everybody can read it."
    } else {
        "Only who has a token can read it."
    };
    Page {
        to: Place::Installation.into(),
        title: text("Installation").into(),
        about: text(format!(
            "{name} looks at {}, keeps what it finds, and shows it. {reads}",
            say::many(i.looks_at.relays, "relay", "relays")
        ))
        .into(),
        as_of: AsOf::Now,
        rows,
        groups,
    }
}

fn facts(i: &Installation) -> Vec<Fact> {
    let l = &i.looks_at;
    let day = |at| say::date(at).map_or(String::new(), say::day);
    let newest = i
        .newest_ms
        .map(|ms| quiet(format!("the newest {}", say::ago(seconds(ms), i.as_of))));
    let mut facts = Vec::new();
    if !i.record_answers {
        let what = "nothing new is stored until it does, and what it alone knows is left out";
        facts.push(Fact::new("Database of the events", care("does not answer")).more(quiet(what)));
    }
    facts.push(Fact::number("Events", i.events, "", "").more(newest.into_iter().collect::<Line>()));
    facts.push(Fact::of("Copies", i.copies, |n| {
        Fact::new("Copies", say::count(n)).more(quiet("on all relays"))
    }));
    facts.push(
        Fact::new("Live", say::many(l.live, "relay", "relays"))
            .more(quiet("new events as they come")),
    );
    facts.push(
        Fact::new(
            "Read to the first event",
            say::many(l.read_to_first, "relay", "relays"),
        )
        .more(quiet(format!("of {}", say::count(l.with_events)))),
    );
    facts.push(
        Fact::new(
            "Statistics",
            match i.counted_to {
                Some(to) => text(format!("as of {}", to.words())),
                None => crate::page::no_data(),
            },
        )
        .more(quiet(match i.counted_to {
            Some(CountedTo::Day(_)) => "new each night",
            Some(CountedTo::Open(..)) => "new each hour, until the first day is over",
            None if !i.record_answers => "the database does not answer",
            None => FIRST_COUNT,
        })),
    );
    facts.extend(i.name.clone().map(|name| Fact::new("Name", name)));
    facts.extend(
        i.contact
            .clone()
            .map(|contact| Fact::new("Contact", contact)),
    );
    facts.push(Fact::of("Since", i.since, |at| Fact::new("Since", day(at))));
    facts.push(Fact::new("BigBrotr", i.version.clone()));
    facts
}

fn looks_at(i: &Installation) -> Section {
    let l = &i.looks_at;
    let yes = |is| if is { "yes" } else { "no" };
    let from_file = (l.relays_from_file > 0).then(|| {
        quiet(format!(
            "and {} from a file",
            say::count(l.relays_from_file)
        ))
    });
    let found = if l.finds_relays {
        "found by itself"
    } else {
        "only those that the operator gave"
    };
    let back = l
        .reads_back_to
        .and_then(say::date)
        .map_or("the first event".to_owned(), say::day);
    let kept = if l.kept_shorter.is_empty() {
        "all, for all time".to_owned()
    } else {
        l.kept_shorter.join("; ")
    };
    let mut excluded: Line = Vec::new();
    for url in &l.excluded.rows {
        excluded.extend((!excluded.is_empty()).then(|| text(", ")));
        excluded.push(relay(url));
    }
    let mut facts = vec![
        Fact::new(
            "Read by",
            if i.public {
                "everybody"
            } else {
                "who has a token"
            },
        ),
        Fact::new("Relays", found).more(from_file.into_iter().collect::<Line>()),
        Fact::new("Reads back to", back),
        Fact::new("Keeps", kept),
        Fact::new("Auth at relays", yes(l.auth_at_relays)),
    ];
    if !excluded.is_empty() {
        let all = l
            .excluded
            .total
            .map(|n| quiet(say::many(n, "relay", "relays")));
        facts.push(Fact::new("Excluded", excluded).more(all.into_iter().collect::<Line>()));
    } else if l.excluded.total.is_none() {
        facts.push(Fact::new("Excluded", quiet("No data")));
    }
    facts.extend(
        l.memory_limit
            .map(|n| Fact::new("Memory", bytes(n)).more(quiet("at most"))),
    );
    facts.extend(
        l.traffic_limit_a_month
            .map(|n| Fact::new("Traffic", bytes(n)).more(quiet("a month, at most"))),
    );
    Section::new("looks-at", "What it looks at", vec![Part::Facts(facts)])
}

/// `3.19 TB`, for disks and machines.
fn bytes(n: u64) -> String {
    say::amount(bigbrotr_core::num::float(n), Unit::Bytes)
}

fn no_data(i: &Installation) -> Section {
    let section = Section::of(
        "no-data",
        "No data",
        "no_data",
        i.no_data.as_ref(),
        |gaps| {
            if gaps.rows.is_empty() {
                return vec![Part::Line(text("None: it was always running.").into())];
            }
            let row = |gap: &Gap| -> Vec<Cell> {
                vec![
                    say::minute(gap.from, i.as_of).into(),
                    say::minute(gap.until, i.as_of).into(),
                    say::span(gap.until.saturating_sub(gap.from) * 1000).into(),
                    gap.read_later
                        .map_or_else(|| "not yet".to_owned(), say::share)
                        .into(),
                ]
            };
            let columns = vec![
                Column::new("From", Role::Name),
                Column::new("Until", Role::Side),
                Column::number("Time", Role::Main),
                Column::number("Read later", Role::Side),
            ];
            vec![Part::Table(Table::new(
                columns,
                gaps.rows.iter().map(row).collect(),
            ))]
        },
    );
    let section = match &i.no_data {
        Some(gaps) => section.count(gaps.total),
        None => section,
    };
    section.note("This installation was not running.")
}

fn its_relay(i: &Installation) -> Section {
    let guide = To {
        section: "in-a-client",
        ..To::from(Place::Guide)
    };
    let parts = match &i.relay {
        None => vec![Part::Line(
            text("This installation is no relay: it is off in the settings.").into(),
        )],
        Some(one) => {
            let nips: Vec<String> = one.nips.iter().map(u16::to_string).collect();
            vec![Part::Facts(vec![
                Fact::new("Address", code(one.url.clone())),
                Fact::new(
                    "Reads",
                    one.reads.clone().unwrap_or_else(|| "open".to_owned()),
                ),
                Fact::new("Writes", if one.writes { "open" } else { "no" }),
                Fact::new(
                    "Holds",
                    "all that this installation keeps and what it signs",
                ),
                Fact::new("NIPs", nips.join(", ")),
                Fact::new("Max limit", say::count(one.max_limit)),
                Fact::new("In a client", text("How to use it").to(guide)),
            ])]
        }
    };
    Section::new("relay", "This installation is a relay too", parts)
}

fn signs(i: &Installation, at: At) -> Section {
    let row = |one: &Signs| -> Vec<Cell> {
        let mut sent: Line = Vec::new();
        for url in &one.also_sent_to {
            sent.extend((!sent.is_empty()).then(|| text(", ")));
            sent.push(relay(url));
        }
        vec![
            vec![
                text(format!("Facts of {}", one.about)),
                quiet(format!(" {}", things::nip(one.nip))),
            ]
            .into(),
            match one.signed {
                _ if !one.is_on => quiet("off"),
                Some(signed) => text(say::count(signed)),
                None => crate::page::no_data(),
            }
            .into(),
            one.last_at
                .map_or(String::new(), |last| say::near(last, at.now))
                .into(),
            one.pubkey
                .as_ref()
                .map_or_else(|| vec![].into(), |key| things::pubkey(at.names, key).into()),
            sent.into(),
        ]
    };
    let columns = vec![
        Column::new("What", Role::Name),
        Column::number("Signed", Role::Main),
        Column::number("Last", Role::Side),
        Column::new("Pubkey", Role::Side),
        Column::new("Also sent to", Role::Less),
    ];
    let table = Table::new(columns, i.signs.iter().map(row).collect());
    Section::new("signs", "What it signs", vec![Part::Table(table)])
}

fn to_do(operator: &Operator, now: u64) -> Vec<Part> {
    if operator.to_do.is_empty() {
        return vec![Part::Line(text("Nothing.").into())];
    }
    let mut parts = Vec::new();
    for one in &operator.to_do {
        parts.push(Part::Message(Message {
            title: one.title.clone(),
            text: one
                .since
                .map(|since| quiet(format!("Since {}. ", say::minute(since, now))))
                .into_iter()
                .chain([text(one.words.clone())])
                .collect(),
            ways: vec![],
            failed: false,
        }));
        if !one.commands.is_empty() {
            parts.push(Part::Text(Text::Code(one.commands.join("\n"))));
        }
    }
    parts
}

/// Work, backup, machine, disk, errors.
fn well(i: &Installation, at: At) -> Vec<Vec<Section>> {
    let w = &i.work;
    let mut facts = vec![Fact::of("New events", w.behind_ms, |ms| {
        Fact::new(
            "New events",
            format!("saved {} after they came", say::quick(ms)),
        )
    })];
    facts.extend(w.reading_back.map(ReadingBack::fact));
    facts.push(Fact::of("Checks of relays", w.checks_in_24_hours, |n| {
        Fact::new("Checks of relays", say::count(n)).more(quiet("in 24 hours"))
    }));
    facts.push(match w.counted_at {
        Some(done) => {
            let took = w
                .counted_in_ms
                .map(|ms| quiet(format!("in {}", say::span(ms))));
            Fact::new("Statistics", format!("done {}", say::near(done, at.now)))
                .more(took.into_iter().collect::<Line>())
        }
        None => match i.counted_to {
            Some(to) => Fact::new("Statistics", format!("as of {}", to.words())),
            None => Fact::new("Statistics", crate::page::no_data()),
        },
    });
    let mut work = vec![Part::Facts(facts)];
    if !w.parts.is_empty() {
        let row = |one: &Running| -> Vec<Cell> {
            let state = if one.is_well {
                text("runs")
            } else {
                care("does not answer")
            };
            vec![
                one.name.clone().into(),
                state.into(),
                say::near(one.last_at, at.now).into(),
            ]
        };
        let columns = vec![
            Column::new("Part", Role::Name),
            Column::new("Now", Role::Main),
            Column::number("Last sign", Role::Side),
        ];
        work.push(Part::Table(Table::new(
            columns,
            w.parts.iter().map(row).collect(),
        )));
    }
    let backup = Section::of("backup", "Backup", "", i.backup.as_ref(), |backup| {
        vec![Part::Facts(backup_facts(backup, at.now))]
    });
    let disk = Section::of("disk", "Disk", "", i.disk.as_ref(), |disk| {
        vec![Part::Facts(disk_facts(*disk))]
    });
    let machine = Section::of(
        "machine",
        "Machine",
        "machine",
        i.machine.as_ref(),
        |counts| counts.table("By day"),
    );
    vec![
        vec![Section::new("work", "Work", work), backup],
        vec![
            disk,
            at.counts("room", "What takes the room", "Part", &i.room),
        ],
        vec![machine.note("90 days.")],
        vec![
            at.counts("errors", "Errors", "Error", &i.errors)
                .note("24 hours."),
        ],
    ]
}

fn backup_facts(b: &Backup, now: u64) -> Vec<Fact> {
    let mut facts = vec![match b.last_at {
        Some(last) => Fact::new("Last copy", say::near(last, now)),
        None => Fact::new("Last copy", "none yet").more(quiet("the first one tonight")),
    }];
    facts.extend(
        b.goes_to
            .map(|day| Fact::new("Goes to", format!("the end of {}", say::day(day)))),
    );
    facts.extend(b.size.map(|size| Fact::new("Size", bytes(size))));
    let place = if b.outside_this_machine {
        text("outside this machine")
    } else {
        care("on this machine")
    };
    facts.push(Fact::new("Where", place));
    facts.extend(
        b.target
            .clone()
            .map(|target| Fact::new("Target", code(target)).more(quiet("Operator"))),
    );
    facts
}

fn disk_facts(d: Disk) -> Vec<Fact> {
    let growth = d
        .growth_a_month
        .map(|n| quiet(format!("at {} a month", bytes(n))));
    let full = d.full_in_ms.map_or("not known yet".to_owned(), |ms| {
        format!("in about {}", say::span(ms))
    });
    vec![
        Fact::new("Free", bytes(d.free)).more(quiet(format!("of {}", bytes(d.total)))),
        Fact::new("Full", full).more(growth.into_iter().collect::<Line>()),
        Fact::new(
            "Reading back stops",
            format!("at {} free", bytes(d.reading_stops_at)),
        ),
        Fact::new(
            "Collecting stops",
            format!("at {} free", bytes(d.collecting_stops_at)),
        ),
    ]
}

fn for_operator(o: &Operator, now: u64) -> Vec<Section> {
    let readers = Section::of("readers", "Readers", "", o.readers.as_ref(), |readers| {
        vec![Part::Facts(vec![
            Fact::new("Pages", say::count(readers.pages)),
            Fact::new("API", say::many(readers.api, "question", "questions")),
            Fact::new("Searches", say::count(readers.searches)),
            Fact::new("Refused", say::count(readers.refused)).more(quiet("over the limit")),
        ])]
    });
    let row = |one: &Token| -> Vec<Cell> {
        let last = one
            .last_used
            .map_or_else(crate::page::no_data, |at| text(say::near(at, now)));
        vec![one.name.clone().into(), one.may.clone().into(), last.into()]
    };
    let columns = vec![
        Column::new("Name", Role::Name),
        Column::new("May", Role::Side),
        Column::number("Last used", Role::Main),
    ];
    let tokens = vec![
        Part::Table(Table::new(columns, o.tokens.rows.iter().map(row).collect())),
        Part::Text(Text::Code(
            "bigbrotr token new NAME\nbigbrotr token remove NAME".to_owned(),
        )),
    ];
    let tokens = Section {
        list: "operator.tokens".to_owned(),
        ..Section::new("tokens", "Tokens", tokens)
    };
    vec![
        readers.note("Operator. 24 hours."),
        tokens.count(o.tokens.total).note("Operator"),
        Section::new(
            "settings",
            "Settings",
            vec![Part::Text(Text::Code(o.settings.clone()))],
        )
        .note("Operator. No secret is shown."),
    ]
}
