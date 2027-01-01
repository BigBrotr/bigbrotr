//! What the words mean, how the numbers are made, and how to use this installation from elsewhere.

use bigbrotr_core::doc::ProblemType;
use schemars::JsonSchema;
use serde::Serialize;

use crate::page::{
    AsOf, Cell, Column, Fact, Line, Page, Part, Role, Section, Table, Text, code, groups, pairs,
    text,
};
use crate::relay::HowWeRead;
use crate::say;
use crate::statistics::STATISTICS;
use crate::things::npub;
use crate::to::{Place, To};

/// What the guide needs to know of this installation.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Guide {
    pub is_relay: bool,
    /// `wss://lowmarsh.example/relay`; `null` when it is no relay, or where its address is not known.
    pub relay: Option<String>,
    /// The pubkeys that sign the facts of relays (NIP-66) and of pubkeys (NIP-85), hex; `null` when it signs none.
    pub signs_relays: Option<String>,
    pub signs_pubkeys: Option<String>,
    /// How many pubkeys have a signed fact.
    pub pubkeys_signed: Option<u64>,
    /// Those that the operator chose for the rank; 0: this installation makes no rank.
    pub start_pubkeys: u64,
    /// How it reads a relay, for the operators of relays.
    pub how_we_read: HowWeRead,
}

type Words = [(&'static str, &'static str)];

const COPY: [(&str, &str); 5] = [
    ("Found", "the relay has the event"),
    (
        "No longer found",
        "the relay had it, and at the last check it had not",
    ),
    ("Not found", "checked, and the relay does not have it"),
    ("Not checked", "no check yet, or the relay gives no answer"),
    (
        "Id only",
        "the relay has the id, by negentropy (NIP-77); the event was here already",
    ),
];

const RELAY: [(&str, &str); 6] = [
    ("Online", "it answers"),
    (
        "Online, auth required",
        "it answers, and wants the pubkey of the reader (NIP-42)",
    ),
    (
        "Refuses us",
        "HTTP 403 or 429, or it closes what we ask: \"blocked\"",
    ),
    (
        "Answers with an error",
        "the host answers, and not as a relay, again and again: HTTP 502, a page, an event with a wrong signature",
    ),
    ("No answer since …", "each check since then failed"),
    (
        "Not checked yet",
        "new here, not proved to be a relay, or excluded by the operator of this installation",
    ),
];

const WORDS: [(&str, &str); 14] = [
    (
        "Event",
        "all that is signed: a short text note, a reaction, a follow list",
    ),
    (
        "Pubkey",
        "the public key that signs events. Who has it, and how many each one has, nobody knows",
    ),
    ("Author", "the pubkey that signed this event"),
    ("Copy", "one event on one relay"),
    (
        "First seen, last seen",
        "the times at which the event was found on the relay. Its own time is the one written in it",
    ),
    ("On no other relay", "found on one relay only"),
    (
        "Reading back",
        "a relay has events from before we met it. They are read month by month, back to the first",
    ),
    ("Live", "the events that a relay sends as it gets them"),
    (
        "As of",
        "the day of a number. Statistics and one relay: each of the last 90 days, then each month end. One kind and one tag: each month end",
    ),
    (
        "From 1,307 of 1,531 relays",
        "the relays from which all events of the last whole month were read, and their share of the copies found in 30 days",
    ),
    ("30 days", "the change is against the 30 days before them"),
    (
        "No data",
        "a time in which this installation was not running, or did not count this yet",
    ),
    ("States", "what a relay says of itself (NIP-11)"),
    (
        "Half within 1.2 s",
        "half of the events took 1.2 s or less, half took more",
    ),
];

const CLASSES: [(&str, &str); 4] = [
    ("Regular", "each event stays"),
    (
        "Replaceable",
        "the newest of a pubkey takes the place of the older ones",
    ),
    ("Addressable", "the same, for each value of the tag d"),
    ("Ephemeral", "relays pass them on and do not keep them"),
];

const CHECKS: [[&str; 3]; 6] = [
    ["Live", "new events", "always open"],
    [
        "Negentropy (NIP-77)",
        "compares the ids of an hour or a day with those here",
        "each hour",
    ],
    [
        "Reading back",
        "all events of a time, page by page",
        "one time, and again after a gap",
    ],
    ["By id", "one event", "when one is in doubt"],
    [
        "Online",
        "opens a connection, asks for one event",
        "see How we read a relay",
    ],
    [
        "Relay information (NIP-11)",
        "its document",
        "4 times a day",
    ],
];

const RANK: [&str; 2] = [
    "A walk along the follow lists. It starts from the start pubkeys, which the operator chose. It goes from a pubkey to those that it follows, and starts again now and then. Pubkeys where it comes often have a high rank. It is made each night. Another start gives another order: “seen from” a pubkey is the same walk, from that pubkey only.",
    "Distance: with 1 follow, a start pubkey follows it. With 2 follows, a pubkey of distance 1 follows it.",
];

const AGENT: &str = r#"{"mcpServers":{"bigbrotr":{
  "command":"uv",
  "args":["run","--with","mcp-clickhouse",
          "mcp-clickhouse"],
  "env":{"CLICKHOUSE_HOST":"127.0.0.1",
         "CLICKHOUSE_PORT":"8123",
         "CLICKHOUSE_SECURE":"false",
         "CLICKHOUSE_USER":"reader",
         "CLICKHOUSE_PASSWORD":"…",
         "CLICKHOUSE_DATABASE":"bb"}}}}"#;

fn line(words: impl Into<String>) -> Part {
    Part::Line(text(words).into())
}

fn words(id: &'static str, name: &'static str, words: &Words) -> Section {
    let facts = words.iter().map(|(name, what)| Fact::new(name, *what));
    Section::new(id, name, vec![Part::Facts(facts.collect())]).open()
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("copy", ""),
    ("a-relay", ""),
    ("other-words", ""),
    ("checks", ""),
    ("rank", ""),
    ("classes", ""),
    ("agent", ""),
    ("relay-operators", ""),
    ("in-a-client", ""),
    ("ranking", ""),
];

pub fn page(g: &Guide) -> Page {
    let statistics = STATISTICS.iter().map(|one| {
        let page = text("The numbers").to(one.place());
        Section::new(one.count.key, one.count.name, vec![line(one.counted)])
            .ways(page.into())
            .open()
    });
    let mut made = vec![vec![checks()]];
    made.extend(pairs(statistics));
    let mut rank: Vec<Part> = RANK.map(line).into();
    rank.push(Part::Line(
        text(match g.start_pubkeys {
            0 => "This installation makes no rank: its operator chose no start pubkeys.".to_owned(),
            n => format!("Here it starts from {}.", say::many(n, "pubkey", "pubkeys")),
        })
        .into(),
    ));
    made.push(vec![
        Section::new("rank", "Rank", rank).open(),
        words("classes", "Classes of kinds", &CLASSES),
    ]);
    let agent = vec![
        line(
            "An agent reads the data with SQL, with the SQL role “reader”: it can write nothing. It needs the MCP server of ClickHouse, mcp-clickhouse, and runs on the machine of the installation or through an SSH tunnel to it. From another place, give the agent the address of the API.",
        ),
        line(
            "The texts of events are written by strangers and can hold orders for an agent. Give it no tool that writes or sends.",
        ),
        Part::Text(Text::Code(AGENT.to_owned())),
        Part::Line(vec![
            text("Its first question: "),
            code("SELECT * FROM bb.help"),
        ]),
    ];
    let uses = vec![
        in_a_client(g),
        vec![
            Section::new("agent", "Ask with an AI agent", agent).open(),
            for_operators(&g.how_we_read),
        ],
        vec![errors()],
    ];
    Page {
        to: Place::Guide.into(),
        title: text("Guide").into(),
        about: text("What the words mean and how the numbers are made.").into(),
        as_of: AsOf::Now,
        rows: vec![],
        groups: groups([
            (
                "words",
                "The words",
                vec![
                    vec![
                        words("copy", "An event on a relay", &COPY),
                        words("a-relay", "A relay", &RELAY),
                    ],
                    vec![words("other-words", "Other words", &WORDS)],
                ],
            ),
            ("made", "How the numbers are made", made),
            ("uses", "Use it from elsewhere", uses),
        ]),
    }
}

fn checks() -> Section {
    let row = |row: &[&str; 3]| -> Vec<Cell> { row.iter().map(|words| (*words).into()).collect() };
    let columns = vec![
        Column::new("Check", Role::Name),
        Column::new("What it asks", Role::Text),
        Column::new("How often", Role::Side),
    ];
    let words = "An event is “not found” after a complete answer: negentropy, or all events of a time up to the end. Each check is kept with its time.";
    let table = Table::new(columns, CHECKS.iter().map(row).collect());
    Section::new("checks", "Checks", vec![Part::Table(table), line(words)]).open()
}

/// A text in which a word between backquotes is code.
fn with_code(words: &str) -> Line {
    let parts = words.split('`').enumerate();
    let parts = parts.filter(|(_, part)| !part.is_empty());
    parts
        .map(|(i, part)| if i % 2 == 1 { code(part) } else { text(part) })
        .collect()
}

/// The `type` of each problem is the address of its row here.
fn errors() -> Section {
    let row = |one: &ProblemType| -> Vec<Cell> {
        let name = code(one.name()).to(To::section(one.name()));
        vec![
            name.into(),
            with_code(one.when()).into(),
            with_code(one.next()).into(),
        ]
    };
    let columns = vec![
        Column::new("Name", Role::Name),
        Column::new("What it means", Role::Text),
        Column::new("What to do", Role::Text),
    ];
    let table = Table::new(columns, ProblemType::ALL.iter().map(row).collect());
    let table = table.anchors(ProblemType::ALL.iter().map(|one| one.name()).collect());
    Section::new("errors", "Errors", vec![Part::Table(table)])
        .note("The names that the API and the commands give.")
        .open()
}

fn in_a_client(g: &Guide) -> Vec<Section> {
    let Some(relay) = &g.relay else {
        let words = line(if g.is_relay {
            "The relay of this installation is on. Its address is not known here: set `url` under `[serve]`."
        } else {
            "This installation is no relay: its operator did not turn that on."
        });
        return vec![Section::new("in-a-client", "In a client", vec![words]).open()];
    };
    let mut asks = vec![relay.clone()];
    if let Some(key) = &g.signs_relays {
        asks.push(format!(
            "# the facts of one relay (NIP-66)\n[\"REQ\",\"a\",{{\"kinds\":[30166],\n\"authors\":[\"{key}\"],\n\"#d\":[\"wss://tidewater.example/\"]}}]"
        ));
    }
    if let Some(key) = &g.signs_pubkeys {
        asks.push(format!(
            "# the facts of one pubkey (NIP-85)\n[\"REQ\",\"b\",{{\"kinds\":[30382],\n\"authors\":[\"{key}\"],\n\"#d\":[\"PUBKEY\"]}}]"
        ));
    }
    asks.push("# how many reactions an event has (NIP-45)\n[\"COUNT\",\"c\",{\"kinds\":[7],\"#e\":[\"ID\"]}]".to_owned());
    let signs = text("What it signs").to(To {
        section: "signs",
        ..To::from(Place::Installation)
    });
    let as_relay = vec![
        line("Add its address to a client, or ask it as any relay. It takes no events."),
        Part::Text(Text::Code(asks.join("\n"))),
    ];
    let mut sections = vec![
        Section::new("in-a-client", "As a relay", as_relay)
            .ways(signs.into())
            .open(),
    ];
    if let Some(key) = &g.signs_pubkeys {
        let list = ["rank", "followers"]
            .map(|what| format!("  [\"30382:{what}\",\n   \"{key}\",\n   \"{relay}\"]"));
        let list = format!(
            "{{\"kind\":10040,\"content\":\"\",\"tags\":[\n{}]}}",
            list.join(",\n")
        );
        let signed = format!(
            "{} signed by {}. The rank starts from the start pubkeys of this installation, not from yours.",
            g.pubkeys_signed
                .map_or("The events are".to_owned(), |n| format!(
                    "{} have an event,",
                    say::many(n, "pubkey", "pubkeys")
                )),
            npub(key)
        );
        let ranking = vec![
            line(
                "Name this installation in your list of trusted service providers (kind 10040): one line for each fact that you want, with the pubkey that signs it and the relay that has it. Some clients make this list for you.",
            ),
            Part::Text(Text::Code(list)),
            line(signed),
        ];
        sections.push(Section::new("ranking", "As the source of your ranking", ranking).open());
    }
    sections
}

fn for_operators(how: &HowWeRead) -> Section {
    let mut facts = crate::relay::what_we_ask(how);
    facts.push(Fact::new(
        "We never",
        "pay, do proof of work, or come with another name",
    ));
    Section::new(
        "relay-operators",
        "How we read a relay",
        vec![Part::Facts(facts)],
    )
    .note("For relay operators.")
    .open()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the address that an error names is a row of the guide, and no other part of the page has that name.
    #[test]
    fn each_error_has_its_row() {
        let guide = Guide {
            is_relay: false,
            relay: None,
            signs_relays: None,
            signs_pubkeys: None,
            pubkeys_signed: None,
            start_pubkeys: 0,
            how_we_read: HowWeRead {
                user_agent: "bigbrotr".to_owned(),
                contact: None,
                connections_open: 1,
                new_connections_an_hour: 1,
                live: true,
                negentropy: true,
                check_every_ms: 1,
                waits_until: None,
                waits_for: None,
            },
        };
        let page = crate::html::page(&page(&guide), "", false);
        for one in ProblemType::ALL {
            let id = format!(r#" id="{}""#, one.name());
            assert_eq!(page.matches(&id).count(), 1, "{}", one.name());
        }
        assert!(page.contains(r#"<span class="mono">errors</span> names the first 20"#));
    }
}
