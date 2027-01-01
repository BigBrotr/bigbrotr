//! Everything as files, from the API and with SQL.

use schemars::JsonSchema;
use serde::Serialize;

use crate::list::List;
use crate::page::{
    AsOf, Cell, Column, CountedTo, Fact, Page, Part, Role, Section, Table, Text, code, quiet, text,
};
use crate::say;
use crate::to::{Place, To};

/// What the page of the data needs to know of this installation.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Data {
    /// Where it stands, for the commands: `https://lowmarsh.example`.
    pub address: String,
    pub name: Option<String>,
    pub version: String,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub relay: Option<String>,
    /// Rows that the questions of one reader may read in a minute, and the questions at once; `null`: no limit.
    pub rows_a_minute: Option<u64>,
    pub questions_at_once: Option<u64>,
    pub files: Option<List<File>>,
    /// The tables of SQL.
    pub tables: Option<List<DataTable>>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct File {
    pub name: String,
    pub what: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct DataTable {
    pub name: String,
    /// `Which relays have this event?`
    pub answers: String,
    /// What a question costs, in words.
    pub cost: String,
}

const SQL: &str = r#"bigbrotr sql "SELECT * FROM bb.help"
bigbrotr sql "SELECT kind, count() FROM bb.events GROUP BY kind" --dry-run"#;

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("api", ""),
    ("files", "files"),
    ("tables", "tables"),
    ("cite", ""),
];

pub fn page(d: &Data) -> Page {
    let limits = [
        d.rows_a_minute
            .map(|n| format!("{} rows read a minute", say::count(n))),
        d.questions_at_once
            .map(|n| format!("{} at once", say::many(n, "question", "questions"))),
    ];
    let limits: Vec<String> = limits.into_iter().flatten().collect();
    let mut facts = vec![Fact::new(
        "Limit",
        match limits.is_empty() {
            true => "none for you".to_owned(),
            false => limits.join(", "),
        },
    )];
    facts.extend(
        d.relay
            .clone()
            .map(|url| Fact::new("As a relay", code(url))),
    );
    let api = To::from(Place::Api).data();
    facts.push(
        Fact::new("For programs", text("OpenAPI").to(api))
            .more(quiet("each route, its choices and its answer")),
    );
    let a = &d.address;
    let api = format!(
        "curl {a}/v1/relay/tidewater.example\n\
         curl '{a}/v1/kind/1?list=over_time&format=csv'\n\
         curl {a}/v1/statistic/copies-per-event\n\
         # with the relays of each event\n\
         curl '{a}/v1/events?kind=1&with=relays&list=events&format=csv'\n\
         # only new events: each answer has the cursor for the next question\n\
         curl '{a}/v1/events?order=arrival&after=CURSOR'\n\
         # a filter as relays take it (NIP-01)\n\
         curl {a}/v1/events --json '{{\"kinds\":[1],\"#t\":[\"ferry\"],\"limit\":50}}'"
    );
    let api = Section::new(
        "api",
        "API",
        vec![Part::Text(Text::Code(api)), Part::Facts(facts)],
    );
    let cite = format!(
        "{}n installation of BigBrotr {}.{}",
        d.name
            .as_ref()
            .map_or("A".to_owned(), |name| format!("{name}, a")),
        d.version,
        match d.counted_to {
            Some(CountedTo::Day(day)) => format!(
                " As of {}.\n{a}/v1/statistic/copies-per-event?as_of={day}",
                say::day(day)
            ),
            // its numbers still change
            Some(to) => format!(" As of {}.", to.words()),
            None => String::new(),
        }
    );
    let cite = Section::new(
        "cite",
        "Cite",
        vec![
            Part::Text(Text::Code(cite)),
            Part::Line(text("Numbers are free to use. A text belongs to its author.").into()),
        ],
    );
    let guide = To {
        section: "agent",
        ..To::from(Place::Guide)
    };
    let rows = vec![
        vec![
            api.note("The same words as in the address of the page.")
                .open(),
        ],
        vec![files(d)],
        vec![tables(d)],
        vec![cite.note("An address with as_of gives the same numbers each time.")],
    ];
    Page {
        to: Place::Data.into(),
        title: text("Data").into(),
        about: vec![
            text("Everything on these pages, as files, from the API, or with SQL. "),
            text("Ask with an AI agent").to(guide),
        ],
        as_of: d.counted_to.map_or(AsOf::Now, AsOf::Counted),
        rows,
        groups: vec![],
    }
}

fn files(d: &Data) -> Section {
    let row = |file: &File| -> Vec<Cell> {
        vec![
            code(file.name.clone()).into(),
            file.what.clone().into(),
            say::size(file.size).into(),
        ]
    };
    let section = Section::of("files", "Files", "files", d.files.as_ref(), |files| {
        let columns = vec![
            Column::new("File", Role::Name),
            Column::new("What is in it", Role::Text),
            Column::number("Size", Role::Main),
        ];
        vec![Part::Table(Table::new(
            columns,
            files.rows.iter().map(row).collect(),
        ))]
    });
    section.note("New each night.")
}

fn tables(d: &Data) -> Section {
    let row = |table: &DataTable| -> Vec<Cell> {
        vec![
            code(table.name.clone()).into(),
            table.answers.clone().into(),
            table.cost.clone().into(),
        ]
    };
    let section = Section::of("tables", "SQL", "tables", d.tables.as_ref(), |tables| {
        let columns = vec![
            Column::new("Table", Role::Name),
            Column::new("It answers", Role::Text),
            Column::new("Cost", Role::Less),
        ];
        let table = Table::new(columns, tables.rows.iter().map(row).collect());
        vec![Part::Text(Text::Code(SQL.to_owned())), Part::Table(table)]
    });
    let section = section.note("Read only, on the machine of this installation.");
    match &d.tables {
        Some(tables) => section.count(tables.total),
        None => section,
    }
}
