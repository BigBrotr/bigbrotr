//! Property: `session::Status` is the list of the specification, so net reports and store writes the values that
//! the `sessions` table stores (docs/spec/data.md#sessions, docs/spec/collect.md#sessions).
//! Source of truth: the text of the specification, read by the test; no list kept beside the type.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::Method;
use bigbrotr_core::session::{Status, UnknownStatus};

fn spec(name: &str) -> String {
    let path = format!("{}/../../docs/spec/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The text from the anchor `<a id="sessions">` to the next anchor.
fn sessions_section(text: &str) -> &str {
    let start = text.find(r#"<a id="sessions"></a>"#).unwrap();
    let rest = &text[start + 1..];
    &rest[..rest.find("<a id=").unwrap()]
}

/// The pairs `'name' = n` of the `status Enum8(...)` of `CREATE TABLE bigbrotr.sessions`.
fn data_md_enum() -> Vec<(String, u8)> {
    let text = spec("data.md");
    let section = sessions_section(&text);
    let table = &section[section.find("CREATE TABLE bigbrotr.sessions").unwrap()..];
    let column = &table[table.find("\n  status ").unwrap()..];
    let open = column.find("Enum8(").unwrap() + "Enum8(".len();
    let body = &column[open..open + column[open..].find(')').unwrap()];
    body.split(',')
        .map(|pair| {
            let (name, number) = pair.split_once('=').unwrap();
            let name = name.trim().trim_matches('\'').to_string();
            (name, number.trim().parse().unwrap())
        })
        .collect()
}

#[test]
fn status_matches_data_md() {
    let mut stored = data_md_enum();
    stored.sort_by_key(|(_, n)| *n);
    let ours: Vec<(String, u8)> = Status::ALL
        .iter()
        .map(|s| (s.as_str().to_string(), u8::from(*s)))
        .collect();
    assert_eq!(stored.len(), 11, "data.md names eleven statuses");
    assert_eq!(ours, stored);
}

/// The documents write a status by the name of its `Enum8` value (docs/spec/api.md#res-relay, `-/sessions`).
#[test]
fn status_names_in_documents() {
    for (name, number) in data_md_enum() {
        let s = Status::try_from(number).unwrap();
        assert_eq!(serde_json::to_value(s).unwrap(), name.as_str());
        assert_eq!(
            serde_json::from_value::<Status>(name.as_str().into()).unwrap(),
            s
        );
    }
    assert!(serde_json::from_value::<Status>("refusedauth".into()).is_err());
}

/// `Method::as_str` is the name that the documents carry and that the `method` `Enum8` of the tables stores
/// (docs/spec/data.md#sessions). Source of truth: serde, which derives the name of the documents from the variant,
/// and the four names of the specification, written here by hand.
#[test]
fn method_names_in_documents() {
    let named = [
        (Method::Live, "live"),
        (Method::Req, "req"),
        (Method::Neg, "neg"),
        (Method::Import, "import"),
    ];
    for (method, name) in named {
        assert_eq!(method.as_str(), name);
        assert_eq!(serde_json::to_value(method).unwrap(), name);
    }
}

#[test]
fn status_round_trip() {
    for s in Status::ALL {
        assert_eq!(Status::try_from(u8::from(s)), Ok(s));
    }
    let numbers: Vec<u8> = Status::ALL.iter().map(|s| u8::from(*s)).collect();
    assert_eq!(
        numbers,
        (0..=10).collect::<Vec<u8>>(),
        "ALL is in the order of the numbers, without a gap"
    );
    for n in 11..=u8::MAX {
        assert_eq!(Status::try_from(n), Err(UnknownStatus(n)));
    }
}

/// The rows `| \`status\` | When | Covers | Next |` of the case table: the status and its Covers cell.
fn collect_md_covers() -> Vec<(String, String)> {
    let text = spec("collect.md");
    let section = sessions_section(&text);
    let header = section.find("| Status | When | Covers | Next |").unwrap();
    section[header..]
        .lines()
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let cells: Vec<&str> = line.split(" | ").collect();
            assert_eq!(cells.len(), 4, "a row of four cells: {line}");
            let status = cells[0]
                .trim_start_matches("| ")
                .trim_matches('`')
                .to_string();
            (status, cells[2].trim().to_string())
        })
        .collect()
}

#[test]
fn covers_nothing_table() {
    let rows = collect_md_covers();
    let mut named: Vec<&str> = rows.iter().map(|(s, _)| s.as_str()).collect();
    named.sort_unstable();
    let mut ours: Vec<&str> = Status::ALL.iter().map(|s| s.as_str()).collect();
    ours.sort_unstable();
    assert_eq!(named, ours, "the case table has one row per status");
    for (name, covers) in &rows {
        let status = Status::ALL
            .into_iter()
            .find(|s| s.as_str() == name)
            .unwrap();
        assert_eq!(
            status.covers_nothing(),
            covers == "nothing",
            "{name}: the table says it covers {covers:?}"
        );
    }
}
