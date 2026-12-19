//! Property: each v0.3 read document renders to the text of its example in docs/spec/cli.md, with the lines of v0.4
//! and v0.5 left out as the release columns of docs/spec/cli.md#relay and #event say. Source of truth: the examples
//! of the specification, read from docs/spec/cli.md and docs/spec/api.md at test time (the documents of api.md as
//! `crates/core/tests/golden/` holds them, checked equal to api.md by the core tests). The comparison is line by
//! line with each run of spaces as one: docs/spec/cli.md fixes the content of a text, not its look; `table_columns`
//! below checks the look of the tables.

use bigbrotr_core::doc::{
    ChecksDoc, EventDoc, RelayDoc, RelaysDoc, SessionsDoc, SightingsDoc, StatusDoc,
};
use serde_json::{Value, json};

use super::event::{absence, event};
use super::examples::{absent_items, cli_status, golden, spec};
use super::relay::{checks, relay, relays, sessions};
use super::status::status;
use crate::cli::Style;

const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
};

/// The output that follows the line `command` in the section `anchor` of a spec file: up to the next command line
/// or the end of the code block.
fn output(file: &str, anchor: &str, command: &str) -> String {
    let text = spec(file);
    let section = &text[text
        .find(&format!("<a id=\"{anchor}\"></a>"))
        .unwrap_or_else(|| panic!("{file}#{anchor}"))..];
    let start = section
        .find(&format!("{command}\n"))
        .unwrap_or_else(|| panic!("{command}"))
        + command.len()
        + 1;
    section[start..]
        .lines()
        .take_while(|l| !l.starts_with("```") && !l.starts_with("$ "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// Each line with its spaces at the ends taken off and each run of spaces inside as one.
fn content(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn assert_content(got: &str, want: &str) {
    assert_eq!(
        content(got),
        content(want),
        "\n--- got\n{got}--- want\n{want}"
    );
}

#[test]
fn status_of_cli_md() {
    let doc: StatusDoc = serde_json::from_value(cli_status()).unwrap();
    let want = output("cli.md", "status", "$ ./bigbrotr status");
    assert_content(&status(&doc, &TTY), &want);
    // `-q`: the verdict line alone (docs/spec/cli.md#output).
    let quiet = Style { quiet: true, ..TTY };
    assert_content(&status(&doc, &quiet), want.lines().next().unwrap());
}

/// The lines of `relay show` whose fields come at v0.4 or v0.5 (docs/spec/cli.md#relay, the table of lines), with
/// the lines that continue them; and the write check of the `checks` line (v0.5).
fn without_later_lines(text: &str) -> String {
    let later = ["collection", "removals", "nip11", "ssl", "dns · http"];
    let mut out = String::new();
    let mut dropping = false;
    for line in text.lines() {
        if line.starts_with(' ') && dropping {
            continue;
        }
        dropping = later.iter().any(|l| line.starts_with(&format!("{l} ")));
        if !dropping {
            out.push_str(&line.replace(" · write —", ""));
            out.push('\n');
        }
    }
    out
}

#[test]
fn relay_show_of_api_md() {
    let doc: RelayDoc = golden("relay");
    let want = output(
        "cli.md",
        "relay",
        "$ ./bigbrotr relay show wss://relay.example.com",
    );
    assert_content(&relay(&doc, &TTY), &without_later_lines(&want));
}

#[test]
fn checks_of_api_md() {
    let doc: ChecksDoc = golden("checks");
    let want = output(
        "cli.md",
        "relay",
        "$ ./bigbrotr relay show wss://relay.primal.net --checks --type open --since 30d --limit 2",
    );
    assert_content(&checks(&doc, &TTY), &want);
}

#[test]
fn sessions_of_api_md() {
    let doc: SessionsDoc = golden("sessions");
    let want = output(
        "cli.md",
        "relay",
        "$ ./bigbrotr relay show wss://relay.primal.net --sessions --limit 2",
    );
    assert_content(&sessions(&doc, &TTY), &want);
}

/// One row of the table of docs/spec/cli.md#relay as an item of `bigbrotr.relays/1`; `seen` is the value of
/// `events_30d` and the share of `seen_only_here` (v0.4), `None` before v0.4.
fn relay_item(
    url: &str,
    health: &str,
    class: Option<&str>,
    rtt: Option<u64>,
    seen: Option<(u64, Option<f64>)>,
) -> Value {
    let only_here = seen.and_then(|(_, share)| share).map(|share| {
        json!({ "month": "2026-11", "events": 0, "share": share,
                "declared": { "yes": 0, "no": 0, "unknown": 0 },
                "relays_covered": 1294, "relays_collected": 1482, "weighted_ratio": 0.91, "low_coverage": false })
    });
    json!({
        "url": url, "network": "clearnet", "state": "active", "state_reason": "validated", "health": health,
        "collected": true, "class": class, "software": null, "version": null, "declared_nips": null,
        "tested_nips": [], "open_ms_p50": rtt, "last_check_ms": 1_796_812_800_000_i64, "last_check_reason": null,
        "country": null, "cdn": null, "events_30d": seen.map(|(n, _)| n), "seen_only_here": only_here,
        "removals": null, "history": null, "reach": null, "missing": {},
        "links": { "self": "/v1/relays/x" }
    })
}

/// The page behind the `relay list` text of docs/spec/cli.md#relay: the six rows of the text, `matching` 1,482, and
/// the `counts` and `next` of the `--json` line of the same section; `v04` false gives the v0.3 page, whose
/// statistics columns are `null`.
fn relay_page(v04: bool) -> RelaysDoc {
    let text = spec("cli.md");
    let line = text
        .lines()
        .find(|l| l.starts_with("{\"format\":\"bigbrotr.relays/1\""))
        .unwrap();
    let excerpt: Value = serde_json::from_str(line).unwrap();
    let seen = |n: u64, share: Option<f64>| v04.then_some((n, share));
    let items = vec![
        relay_item(
            "wss://relay.damus.io",
            "up",
            Some("nip77"),
            Some(121),
            seen(18_204_118, Some(0.031)),
        ),
        relay_item(
            "wss://nos.lol",
            "up",
            Some("nip77"),
            Some(143),
            seen(16_912_005, Some(0.019)),
        ),
        relay_item(
            "wss://relay.primal.net",
            "up",
            Some("paged"),
            Some(188),
            seen(14_880_417, Some(0.044)),
        ),
        relay_item(
            "wss://relay.nostr.bg",
            "flaky",
            Some("paged"),
            Some(402),
            seen(2_901_330, Some(0.008)),
        ),
        relay_item(
            "wss://relay.noswhere.com",
            "up",
            Some("live"),
            Some(347),
            seen(611_020, Some(0.002)),
        ),
        relay_item("wss://relay.example.net", "down", None, None, seen(0, None)),
    ];
    serde_json::from_value(json!({
        "format": "bigbrotr.relays/1", "matching": 1482, "counts": excerpt["counts"], "items": items,
        "next": excerpt["next"], "plan": "relays", "as_of_ms": 1_796_812_937_104_i64
    }))
    .unwrap()
}

#[test]
fn relay_list_of_cli_md() {
    let want = output("cli.md", "relay", "$ ./bigbrotr relay list");
    assert_content(&relays(&relay_page(true), &TTY), &want);

    // At v0.3 the two statistics columns are `—` and nothing explains them; the rest is the same.
    let v03 = relays(&relay_page(false), &TTY);
    let (got, full) = (content(&v03), content(&want));
    assert!(got[0].ends_with("SEEN 30D SEEN ONLY HERE"), "{v03}");
    for (row, full_row) in got[1..7].iter().zip(&full[1..7]) {
        let cells: Vec<&str> = row.rsplitn(3, ' ').collect();
        assert_eq!(&cells[..2], ["—", "—"], "{row}");
        assert!(full_row.starts_with(cells[2]), "{row} / {full_row}");
    }
    assert_eq!(got[7..9], full[7..9]);
    assert_eq!(got.len(), 9, "{v03}");

    // `-q` prints only the URLs (docs/spec/cli.md#relay, `--health down,flaky -q`).
    let mut page = relay_page(true);
    page.items.retain(|r| {
        matches!(
            r.url.as_str(),
            "wss://relay.nostr.bg" | "wss://relay.example.net"
        )
    });
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(
        relays(&page, &quiet),
        output(
            "cli.md",
            "relay",
            "$ ./bigbrotr relay list --health down,flaky -q"
        )
    );
}

/// The documents behind the first `event` text of docs/spec/cli.md#event, built from its lines: the event, its
/// presence at 2027-05-14 09:41:12 UTC over 100 collected relays, the author's write relays, and the page of the
/// five relays that served or announced it. `references` is `null`, as before v0.4.
fn attic_event() -> (EventDoc, SightingsDoc) {
    let at_ms = 1_810_287_672_000_i64;
    let presence = json!({ "relays": 100, "served": 4, "announced": 1, "absent": 61, "stopped": null,
        "unknown": 34, "stopped_by_cause": null,
        "unknown_by_reason": { "not_asked": 29, "refused": 3, "not_provable": 2, "restricted_kind": 0, "removed": 0 } });
    let mut event_presence = presence.clone();
    event_presence["at_ms"] = json!(at_ms);
    let id = "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18";
    let event = json!({
        "format": "bigbrotr.event/1",
        "event": { "id": id, "pubkey": "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1",
                   "created_at": 1_810_285_101_u64, "kind": 1,
                   "tags": [["t", "attic"], ["client", "nostrudel"]],
                   "content": "first light from the relay in the attic. bigbrotr on an old laptop, 100 relays, 6GB",
                   "sig": "00".repeat(64) },
        "level": "full", "verified": { "id": true, "sig": true, "at": "admission" }, "ins": "2027-05-14",
        "provenance": "all",
        "sightings": { "rows": 5, "first_seen_ms": 1_810_285_102_104_i64, "first_live_ms": 1_810_285_102_104_i64,
                       "by_method": { "live": 4, "req": 0, "neg": 1, "import": 0 } },
        "presence": event_presence,
        "write_relays": { "relay_list": "5c1e88a0…a0b2", "list_created_at": 1_809_252_900_u64, "declared": 4,
                          "served": 3, "announced": 0, "absent": 1, "unknown": 0 },
        "marks": { "deleted": null, "expired": null, "vanished": null, "replaced": false },
        "references": null, "missing": {}, "links": { "sightings": "/v1/events/a095f20f…5f18/sightings" }
    });
    let seen = |relay: &str, presence: &str, method: &str, first: i64, delay: Option<i64>| {
        json!({ "relay": relay, "presence": presence, "method": method, "src": 0, "first_seen_ms": first,
                "delay_ms": delay, "session": 1, "transitions": [] })
    };
    let page = json!({
        "format": "bigbrotr.sightings/1", "at_ms": at_ms,
        "items": [
            seen("wss://relay.damus.io", "served", "live", 1_810_285_102_104, Some(1104)),
            seen("wss://nos.lol", "served", "live", 1_810_285_102_231, Some(1231)),
            seen("wss://relay.primal.net", "served", "live", 1_810_285_102_617, Some(1617)),
            seen("wss://nostr.mom", "served", "live", 1_810_285_105_080, Some(4080)),
            seen("wss://relay.snort.social", "announced", "neg", 1_810_287_067_112, None),
        ],
        "provenance": "all", "presence": presence, "missing": {}, "next": null, "plan": "id_index",
        "as_of_ms": at_ms
    });
    (
        serde_json::from_value(event).unwrap(),
        serde_json::from_value(page).unwrap(),
    )
}

#[test]
fn event_of_cli_md() {
    let (doc, page) = attic_event();
    let want = output(
        "cli.md",
        "event",
        "$ ./bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18",
    );
    // The `cited by` line reads `references`, a field of v0.4 (docs/spec/api.md#res-event).
    let v03: String = want
        .lines()
        .filter(|l| !l.starts_with("cited by "))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_content(&event(&doc, &page, &TTY), &v03);
}

/// The event of docs/spec/api.md#res-event with the first page of its sightings: its presence line holds the
/// numbers of the `--json` excerpt of docs/spec/cli.md#event, and each item of the page is a row.
#[test]
fn event_of_api_md() {
    let doc: EventDoc = golden("event");
    let page: SightingsDoc = golden("sightings");
    let text = event(&doc, &page, &TTY);
    let lines = content(&text);
    assert!(
        lines.contains(
            &"of 1,482 collected relays, at 2026-12-09 10:42:17 UTC: served on 24 · announced on 2 · absent at the \
              last check on 1,204 · unknown on 252"
                .to_owned()
        ),
        "{text}"
    );
    assert!(
        lines.contains(&"unknown: not asked 230 · refused 14 · not provable 8".to_owned()),
        "{text}"
    );
    for row in [
        "wss://relay.damus.io served live 2026-11-28 14:03:11.412 < 2 s",
        "wss://relay.nostr.bg served req 2026-11-28 17:05:02.118 —",
    ] {
        assert!(lines.contains(&row.to_owned()), "{row}: {text}");
    }
    assert!(
        lines.contains(&"on 3 of the author's 4 write relays (their kind 10002 5c1e88a0…a0b2 of 2026-10-01, the list at created_at)".to_owned()),
        "{text}"
    );
}

/// The items of `presence=absent` of docs/spec/api.md#res-sightings as a page: the `--absence` text of
/// docs/spec/cli.md#event.
#[test]
fn absence_of_api_md() {
    let mut page: Value = golden("sightings");
    page["items"] = Value::Array(absent_items());
    let page: SightingsDoc = serde_json::from_value(page).unwrap();
    assert_eq!(page.items.len(), 2);
    let want = output(
        "cli.md",
        "event",
        "$ ./bigbrotr event 9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b --absence",
    );
    assert_content(&absence(&page, &TTY), &want);
}

/// Property: on a terminal each column of a table starts at the same place in every row and its header. Source of
/// truth: the header of each table, whose words start the columns.
#[test]
fn table_columns() {
    let cases = [
        relays(&relay_page(true), &TTY),
        checks(&golden("checks"), &TTY),
        sessions(&golden("sessions"), &TTY),
    ];
    for text in cases {
        let lines: Vec<&str> = text.lines().collect();
        let header = lines[0];
        // A column starts after two spaces; the first word of each header cell marks it.
        let starts: Vec<usize> = header
            .char_indices()
            .filter(|(i, c)| *c != ' ' && header[..*i].ends_with("  "))
            .map(|(i, _)| header[..i].chars().count())
            .collect();
        for row in lines[1..].iter().filter(|l| l.contains("  ")) {
            let chars: Vec<char> = row.chars().collect();
            for at in &starts {
                if *at < chars.len() {
                    assert_eq!(chars[at - 1], ' ', "column at {at}: {row}\n{text}");
                }
            }
        }
    }
}
