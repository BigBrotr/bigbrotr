//! A list with nothing in it (docs/spec/cli.md#empty).

use super::common::terminal;
use super::record::{self, Ev, HOUR, hex_of};
use super::{bigbrotr, pages, text};

// Property (`read::an_empty_list_says_so`): a list with no row prints nothing on stdout, exit 0, and one line on stderr
// that names what there is none of; with `-q` and with `--json` stderr has nothing, and the document is there. The
// relays of an event have their counts by word in that line, with the words that were not asked, and on a terminal
// before the rows. Source of truth: the record written here, docs/spec/cli.md#empty and #event.
#[tokio::test]
async fn an_empty_list_says_so() {
    let now = record::now_ms();
    let (db, env) = pages::installed(3, now).await;
    let e = Ev {
        id: hex_of(0xe1, 1),
        pubkey: hex_of(0xa1, 1),
        kind: 1,
        created_at: u64::try_from((now - HOUR) / 1_000).unwrap(),
        tags: Vec::new(),
        content: "a note".to_owned(),
    };
    record::event(&db, &e).await;
    // each relay was asked, for a time without the event
    let asked = e.created_at - 172_800;
    for relay in 1..=3 {
        let id = 70 + u64::from(relay);
        record::session(&db, id, relay, (asked, asked + 60), now - HOUR).await;
    }
    let nobody = "served 0, announced 0, absent 0, unknown 3 (not asked 3); --presence unknown for the others";
    let of_event = format!("no relay to list: {nobody}");
    for (args, none) in [
        (
            &["relay", "list", "--state", "dormant"][..],
            "no relay matches",
        ),
        (
            &["relay", "list", "--candidates"],
            "no URL waits for validation",
        ),
        (
            &["relay", "show", "1", "--nip11"],
            "no NIP-11 document of this relay yet",
        ),
        (
            &["relay", "show", "1", "--checks"],
            "no check of this relay in this time",
        ),
        (&["query", r#"{"kinds":[30023]}"#], "no event matches"),
        (&["event", &e.id, "--relays"], &of_event),
    ] {
        let out = bigbrotr(args, &env, "");
        let said = (out.status.code(), text(&out.stdout), text(&out.stderr));
        assert_eq!(
            said,
            (Some(0), String::new(), format!("{none}\n")),
            "{args:?}"
        );
        let out = bigbrotr(&[&["-q"], args].concat(), &env, "");
        let said = (out.status.code(), text(&out.stdout), text(&out.stderr));
        assert_eq!(said, (Some(0), String::new(), String::new()), "{args:?}");
        let out = bigbrotr(&[args, &["--json"]].concat(), &env, "");
        assert_eq!(
            (out.status.code(), &*text(&out.stderr)),
            (Some(0), ""),
            "{args:?}"
        );
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            doc["items"].as_array().map(Vec::len),
            Some(0),
            "{args:?}: {doc}"
        );
    }

    record::sighting(&db, &e, 1, now - HOUR).await;
    let (code, shown) = terminal::run(&["event", &e.id, "--relays"], "", |command| {
        command.envs(env.iter().map(|(k, v)| (*k, v)));
    });
    assert_eq!(code, Some(0), "{shown}");
    let first = "served 1, announced 0, absent 0, unknown 2 (not asked 2); --presence unknown for the others";
    let words: Vec<&str> = shown.split_whitespace().collect();
    assert!(words.join(" ").starts_with(first), "{shown}");
}
