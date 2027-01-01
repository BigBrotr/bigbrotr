//! Which relays an event names, as a table.

use bigbrotr_core::Kind;
use bigbrotr_core::named::{MOST, NamedIn, named};

fn tag(of: &[&str]) -> Vec<String> {
    of.iter().map(|s| (*s).to_owned()).collect()
}

/// What it is, the kind, the tags, the content, and the relays that it names.
type Case = (
    &'static str,
    u16,
    Vec<Vec<String>>,
    &'static str,
    &'static [(&'static str, NamedIn)],
);

#[test]
fn the_relays_that_an_event_names() {
    use NamedIn::{Monitor, RelayList, Tag};
    let cases: [Case; 8] = [
        (
            "the relays of an author, in any spelling, each once",
            10_002,
            vec![
                tag(&["r", "wss://A.example.com/"]),
                tag(&["r", "wss://a.example.com:443", "read"]),
                tag(&["r", "ws://b.example.com", "write"]),
                tag(&["r"]),
                tag(&["e", "wss://c.example.com"]),
            ],
            "",
            &[
                ("wss://a.example.com", RelayList),
                ("ws://b.example.com", RelayList),
            ],
        ),
        (
            "with a path comes the root of its host",
            10_002,
            vec![tag(&["r", "wss://a.example.com/inbox"])],
            "",
            &[
                ("wss://a.example.com/inbox", RelayList),
                ("wss://a.example.com", RelayList),
            ],
        ),
        (
            "what another monitor looks at",
            30_166,
            vec![tag(&["d", "wss://a.example.com"]), tag(&["n", "clearnet"])],
            "",
            &[("wss://a.example.com", Monitor)],
        ),
        (
            "a hint in any tag, and no other link",
            1,
            vec![
                tag(&["e", "00", "wss://a.example.com"]),
                tag(&["p", "00", " WSS://b.example.com"]),
                tag(&["r", "https://c.example.com"]),
                tag(&["e", "00", ""]),
            ],
            "wss://d.example.com",
            &[("wss://a.example.com", Tag), ("wss://b.example.com", Tag)],
        ),
        (
            "the old form in the contacts",
            3,
            vec![tag(&["p", "00", "wss://b.example.com"])],
            r#"{"wss://a.example.com":{"read":true},"nonsense":1}"#,
            &[
                ("wss://a.example.com", RelayList),
                ("wss://b.example.com", Tag),
            ],
        ),
        ("contacts with a text", 3, Vec::new(), "hello", &[]),
        (
            "the same text as contents of another kind is none",
            1,
            Vec::new(),
            r#"{"wss://a.example.com":{}}"#,
            &[],
        ),
        (
            "nothing of our own network",
            10_002,
            vec![
                tag(&["r", "ws://127.0.0.1:7777"]),
                tag(&["r", "ws://localhost"]),
                tag(&["r", "wss://me:secret@a.example.com"]),
            ],
            "",
            &[],
        ),
    ];
    for (why, kind, tags, content, want) in cases {
        let got = named(Kind(kind), &tags, content);
        let mut got: Vec<(String, NamedIn)> = got
            .into_iter()
            .map(|(url, by)| (url.as_str().to_owned(), by))
            .collect();
        let mut want: Vec<_> = want
            .iter()
            .map(|(url, by)| ((*url).to_owned(), *by))
            .collect();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{why}");
    }
    let many = |n: usize| tag(&["r", &format!("wss://{n}.example.com")]);
    let many: Vec<_> = (0..1_000).map(many).collect();
    assert_eq!(named(Kind(10_002), &many, "").len(), MOST);
}
