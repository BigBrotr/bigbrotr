//! Everything as files, from the API and with SQL.

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;

use crate::list::List;
use crate::page::{
    Cell, Column, Fact, Field, Input, Page, Part, Role, Section, Table, Text, code, pairs, quiet,
    text,
};
use crate::say;
use crate::shape;
use crate::to::{Place, To};

/// What the page of the data needs to know of this installation.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Data {
    /// Where it stands, for the commands: `https://lowmarsh.example`.
    pub address: String,
    pub name: String,
    pub version: String,
    #[serde(serialize_with = "shape::day")]
    #[schemars(with = "String")]
    pub counted_to: Date,
    pub relay: Option<String>,
    /// Questions a second of one reader.
    pub questions_a_second: u64,
    pub sql_limit_s: u64,
    pub sql_limit_rows: u64,
    pub files: Option<List<File>>,
    pub tables: Option<List<DataTable>>,
    /// The question of the reader, and what came.
    pub sql: String,
    pub result: Option<SqlResult>,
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
    /// `one event on one relay`
    pub one_row: String,
    pub rows: Option<u64>,
    pub columns: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SqlResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// More rows than the limit came.
    pub is_cut: bool,
    pub error: Option<String>,
}

pub fn page(d: &Data) -> Page {
    let day = d.counted_to;
    let mut facts = vec![Fact::new(
        "Limit",
        format!(
            "{} a second",
            say::many(d.questions_a_second, "question", "questions")
        ),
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
         curl '{a}/v1/events?kinds=1&with=relays&format=csv'\n\
         # only new events: each answer has the cursor for the next question\n\
         curl '{a}/v1/events?after=CURSOR'\n\
         # a filter as relays take it (NIP-01)\n\
         curl {a}/v1/events --json '{{\"kinds\":[1],\"#t\":[\"ferry\"],\"limit\":50}}'"
    );
    let api = Section::new(
        "api",
        "API",
        vec![Part::Text(Text::Code(api)), Part::Facts(facts)],
    );
    let cite = format!(
        "{}, an installation of BigBrotr {}. As of {}.\n{a}/v1/statistic/copies-per-event?as_of={day}",
        d.name,
        d.version,
        say::day(day)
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
    let mut rows = vec![
        vec![files(d)],
        vec![api.note("The same words as in the address of the page.")],
    ];
    rows.push(vec![sql(d)]);
    rows.extend(pairs([
        tables(d),
        cite.note("An address with as_of gives the same numbers each time."),
    ]));
    Page {
        to: Place::Data.into(),
        title: text("Data").into(),
        about: vec![
            text("Everything on these pages, as files, from the API, or with SQL. "),
            text("Ask with an AI agent").to(guide),
        ],
        as_of: Some(say::day(day)),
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
    section.note("New each night.").open()
}

fn sql(d: &Data) -> Section {
    let field = Field {
        label: "Question",
        name: "sql",
        less: false,
        input: Input::Long(d.sql.clone()),
    };
    let limit = format!(
        "{} and {} rows a question",
        say::span(d.sql_limit_s * 1000),
        say::count(d.sql_limit_rows)
    );
    let mut parts = vec![
        Part::Filter(vec![field]),
        Part::Facts(vec![Fact::new("Limit", limit)]),
    ];
    if let Some(result) = &d.result {
        match &result.error {
            Some(error) => parts.push(Part::Text(Text::Code(error.clone()))),
            None => {
                let columns = result.columns.iter().enumerate().map(|(i, name)| {
                    Column::new(name.clone(), if i == 0 { Role::Name } else { Role::Side })
                });
                let row = |row: &Vec<String>| row.iter().map(|cell| cell.clone().into()).collect();
                parts.push(Part::Table(Table::new(
                    columns.collect(),
                    result.rows.iter().map(row).collect(),
                )));
                if result.is_cut {
                    parts.push(Part::Line(
                        quiet("More rows came than the limit: these are the first.").into(),
                    ));
                }
            }
        }
    }
    Section::new("sql", "SQL", parts).note("Read only.")
}

fn tables(d: &Data) -> Section {
    let row = |table: &DataTable| -> Vec<Cell> {
        vec![
            code(table.name.clone()).into(),
            table.one_row.clone().into(),
            table.rows.map_or(String::new(), say::count).into(),
            say::count(table.columns).into(),
        ]
    };
    let section = Section::of("tables", "Tables", "tables", d.tables.as_ref(), |tables| {
        let columns = vec![
            Column::new("Table", Role::Name),
            Column::new("One row is", Role::Text),
            Column::number("Rows", Role::Main),
            Column::number("Columns", Role::Less),
        ];
        vec![Part::Table(Table::new(
            columns,
            tables.rows.iter().map(row).collect(),
        ))]
    });
    match &d.tables {
        Some(tables) => section.count(tables.total),
        None => section,
    }
}
