//! Property: each v0.3 read document renders to the text of its example in docs/spec/cli.md, with the lines of v0.4
//! and v0.5 left out as the release columns of docs/spec/cli.md#relay and #event say. Source of truth: the examples
//! of the specification, read from docs/spec/cli.md and docs/spec/api.md at test time (the documents of api.md as
//! `crates/core/tests/golden/` holds them, checked equal to api.md by the core tests). `status` is compared space by
//! space, as docs/spec/cli.md#first-screen asks; the texts of `relay` and `event` line by line with each run of spaces
//! as one, and `table_columns` below checks the look of the tables.

use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    ChecksDoc, EventDoc, EventRelaysDoc, RelayDoc, RelaysDoc, SessionsDoc, StatusDoc,
};
use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::ops::backup::list::ListDoc;
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde_json::{Value, json};

use super::event::event;
use super::examples::{
    backup_list, backups, checks, cli_status, event_relays, every_relay, golden, output, relays,
    sessions, spec,
};
use super::form::Listing;
use super::relay::relay;
use super::status::status;
use super::{plan, prune_plan, prune_result};
use crate::cli::Style;
use crate::rebuild::{
    Dropped, Month, RebuildDoc, RebuildFormat, Statistics, Table, first_line, month_line,
    plan_text, rebuilt_text,
};

const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
};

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
    let want = output("cli.md", "status", "$ bigbrotr status");
    let got = status(&doc, &TTY);
    assert!(got == want, "\n--- got\n{got}--- want\n{want}");
    // `-q`: the verdict line alone (docs/spec/cli.md#output).
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(status(&doc, &quiet), "verdict   ok\n");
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
/// `events_30d` and the share of `seen_on_no_other` (v0.4), `None` before v0.4.
fn relay_item(
    url: &str,
    health: &str,
    class: Option<&str>,
    rtt: Option<u64>,
    seen: Option<(u64, Option<f64>)>,
) -> Value {
    let no_other = seen.and_then(|(_, share)| share).map(|share| {
        json!({ "month": "2026-11", "as_of": "2026-12-09", "events": 0, "share": share,
                "declared": { "yes": 0, "no": 0, "unknown": 0 },
                "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false })
    });
    json!({
        "url": url, "network": "clearnet", "state": "active", "state_reason": "validated", "health": health,
        "collected": true, "class": class, "software": null, "version": null, "declared_nips": null,
        "tested_nips": [], "open_p50_ms": rtt, "last_check_ms": 1_796_812_800_000_i64, "last_check_reason": null,
        "country": null, "cdn": null, "events_30d": seen.map(|(n, _)| n), "seen_on_no_other": no_other,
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
    assert!(got[0].ends_with("SEEN 30D ON NO OTHER"), "{v03}");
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
fn attic_event() -> (EventDoc, EventRelaysDoc) {
    let at_ms = 1_810_287_672_000_i64;
    let presence = json!({ "relays": 100, "served": 4, "announced": 1, "absent": 61, "gone": null,
        "unknown": 34, "gone_by_cause": null,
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
        "level": "full", "verified": { "id": true, "sig": true, "at": "admission" }, "insert_day": "2027-05-14",
        "provenance": "all",
        "sightings": { "rows": 5, "first_seen_ms": 1_810_285_102_104_i64, "first_live_ms": 1_810_285_102_104_i64,
                       "by_method": { "live": 4, "req": 0, "neg": 1, "import": 0 } },
        "presence": event_presence,
        "write_relays": { "relay_list": "5c1e88a0…a0b2", "list_created_at": 1_809_252_900_u64, "declared": 4,
                          "served": 3, "announced": 0, "absent": 1, "unknown": 0 },
        "marks": { "deletion_requested": null, "expired": null, "vanish_requested": null, "replaced": false },
        "references": null, "missing": {}, "links": { "relays": "/v1/events/a095f20f…5f18/relays" }
    });
    let seen = |relay: &str, presence: &str, method: &str, first: i64, delay: Option<i64>| {
        let sighting = json!({ "method": method, "access": "anon", "import_id": null, "first_seen_ms": first,
                               "delay_ms": delay, "session": 1 });
        json!({ "relay": relay, "presence": presence, "reason": null, "absent_as_of_ms": null,
                "first_seen_ms": first, "sightings": [sighting], "transitions": [], "proof": null })
    };
    let page = json!({
        "format": "bigbrotr.event_relays/1", "at_ms": at_ms,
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

/// The address line of the coordinate in docs/spec/cli.md#event: the current version with the number of the stored
/// ones; with no other version it names no older one, and a replaced version says so.
#[test]
fn event_of_a_coordinate() {
    let (mut doc, page) = attic_event();
    doc.event.kind = 30_023;
    doc.event.tags = Some(vec![vec!["d".into(), "attic-log".into()]]);
    let mut address = |versions: u64, replaced: bool| {
        doc.versions = NonZeroU64::new(versions);
        doc.marks.replaced = replaced;
        let text = event(&doc, &page, &TTY);
        text.lines()
            .find(|l| l.starts_with("address "))
            .unwrap_or_else(|| panic!("{text}"))
            .to_owned()
    };
    let example = output(
        "cli.md",
        "event",
        "$ ./bigbrotr event 30023:52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1:attic-log",
    );
    let line = address(3, false);
    assert!(example.lines().any(|l| l == line), "{line}\n{example}");
    assert!(address(1, false).ends_with(" · current version, the only one stored"));
    assert!(address(3, true).ends_with(" · replaced by a newer version"));
}

/// The event of docs/spec/api.md#res-event with a page of its relays: its presence line holds the
/// numbers of the `--json` excerpt of docs/spec/cli.md#event, and each sighting of the page is a row.
#[test]
fn event_of_api_md() {
    let doc: EventDoc = golden("event");
    let page = serde_json::from_value(every_relay("wss://www.nos.lol")).unwrap();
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
        "wss://relay.snort.social absent live 2026-11-28 14:03:11.902 < 2 s",
        "wss://nos.lol served imported (import 3) 2026-11-28 17:05:02.118 —",
        "wss://nos.lol served req auth 2026-11-28 17:05:02.118 —",
    ] {
        assert!(lines.contains(&row.to_owned()), "{row}: {text}");
    }
    assert!(
        lines.contains(&"on 3 of the author's 4 write relays (their kind 10002 5c1e88a0…a0b2 of 2026-10-01, the list at created_at)".to_owned()),
        "{text}"
    );
}

/// The absent items of docs/spec/api.md#res-event-relays as a page: the `--relays --presence absent` text of
/// docs/spec/cli.md#event.
#[test]
fn absent_relays_of_api_md() {
    let mut page: Value = golden("event_relays");
    let items = page["items"].as_array_mut().unwrap();
    items.retain(|i| i["presence"] == "absent");
    assert_eq!(items.len(), 2);
    // The cursor of the last of the two: `{"k": [null, <its URL>], "f": <the hash of the filter>}`
    // (docs/spec/api.md#pagination).
    page["next"] =
        "eyJrIjpbbnVsbCwid3NzOi8vYXRsYXMubm9zdHIubGFuZCJdLCJmIjoiM2YxYzhhNmU1MmQ5MGI0NyJ9".into();
    let page: EventRelaysDoc = serde_json::from_value(page).unwrap();
    let want = output(
        "cli.md",
        "event",
        "$ ./bigbrotr event 9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b --relays --presence absent --limit 2",
    );
    assert_content(&event_relays(&page, &TTY), &want);
}

/// `event --relays` has one row for each relay, with what proves its word: each sighting of a relay that has the event
/// (its method, an import by its number, a login, the alias URL), the reason of an `unknown`, and a retention horizon
/// with and without a sighting before it, as docs/spec/cli.md#event writes them.
#[test]
fn relays_of_every_word() {
    let page = serde_json::from_value(every_relay("wss://www.nos.lol")).unwrap();
    let text = event_relays(&page, &TTY);
    let lines = content(&text);
    assert_eq!(lines.len(), 1 + 7 + 1, "{text}");
    for row in [
        "wss://bitcoiner.social unknown — not asked",
        "wss://nos.lol served — imported (import 3) 2026-11-28 17:05:02.118, req auth 2026-11-28 17:05:02.118 by \
         wss://www.nos.lol",
        "wss://relay.nostr.bg announced — neg 2026-11-28 17:05:02.118",
        "wss://relay.example.org absent 2026-12-05 14:20 served req 2026-11-28 17:05:02.118, below the horizon \
         2026-11-29 00:00:00 of session 81711502 (retention)",
        "wss://relay.example.net absent 2026-12-05 14:20 below the horizon 2026-11-29 00:00:00 of session 81711502 \
         (retention)",
    ] {
        assert!(lines.contains(&row.to_owned()), "{row}: {text}");
    }
}

/// The document of `backup list` of docs/spec/cli.md#backup gives the text of its example, and in a pipe its row with
/// the values as they are.
#[test]
fn backup_list_of_cli_md() {
    let doc: ListDoc = serde_json::from_value(backup_list()).unwrap();
    assert_eq!(
        backups(&doc, &TTY),
        output("cli.md", "backup", "$ ./bigbrotr backup list")
    );
    let pipe = Style { tty: false, ..TTY };
    assert_eq!(
        backups(&doc, &pipe),
        "2027-05-16T0911Z\t—\t612004118\t31\t4\t42\t112\n"
    );
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(backups(&doc, &quiet), "2027-05-16T0911Z\n");
    let empty = ListDoc {
        items: Vec::new(),
        ..doc
    };
    assert_eq!(
        backups(&empty, &TTY),
        "backups at file:///mnt/usb/bigbrotr-backups\nnone is complete\n"
    );
    assert_eq!(backups(&empty, &pipe), "");
}

/// Property: with `--all` the pages of a list are one table on a terminal: the header once, before the first page, a
/// column never narrower than on the page before, the footer after the last page, and no line that names the rest. A
/// page asked for alone names the next one. Source of truth: docs/spec/cli.md#output, `--all`.
#[test]
fn pages_of_one_table() {
    let mut pages: Vec<SessionsDoc> = Vec::new();
    for id in [7, 123_456_789, 8] {
        let mut page: SessionsDoc = golden("sessions");
        page.items.truncate(1);
        page.items[0].id = id;
        pages.push(page);
    }
    let every = Page {
        all: true,
        ..Page::default()
    };
    let mut listing = Listing::new(&every);
    let text: Vec<String> = pages
        .iter()
        .map(|p| super::relay::sessions(p, &TTY, &mut listing))
        .collect();
    let rows: Vec<&str> = text.iter().flat_map(|t| t.lines()).collect();
    assert_eq!(rows.len(), 4, "{text:?}");
    assert!(rows[0].starts_with("STARTED (UTC)"), "{text:?}");
    let place = |row: &str| row.find("  neg");
    assert!(place(rows[1]).is_some(), "{text:?}");
    assert!(place(rows[2]) > place(rows[1]), "{text:?}");
    assert_eq!(place(rows[3]), place(rows[2]), "{text:?}");

    let (list, mut listing) = (relay_page(false), Listing::new(&every));
    listing.more = true;
    let first = super::relay::relays(&list, &TTY, &mut listing);
    assert_eq!(first.lines().count(), 1 + list.items.len(), "{first}");
    listing.more = false;
    let last = super::relay::relays(&list, &TTY, &mut listing);
    assert_eq!(last.lines().count(), list.items.len() + 1, "{last}");
    assert!(
        last.contains("1,482 matching") && !last.contains(" more"),
        "{last}"
    );
    assert!(relays(&list, &TTY).contains(" more\n"));
}

/// The document of `bigbrotr rebuild <table>` with these months.
fn rebuilt(
    table: Table,
    statistics: Option<Statistics>,
    months: Vec<(String, f64)>,
    elapsed_s: f64,
) -> RebuildDoc {
    RebuildDoc {
        format: RebuildFormat::V1,
        ok: true,
        dry_run: false,
        stop: crate::rebuild::stop(table),
        table: table.name().to_owned(),
        statistics,
        drop: None,
        months: months
            .into_iter()
            .map(|(month, took_s)| Month { month, took_s })
            .collect(),
        elapsed_s,
    }
}

/// `n` months from January 2023, the first in 1.2 s and the last in `last`.
fn months_of(n: usize, last: f64) -> Vec<(String, f64)> {
    (0..n)
        .map(|i| {
            let took = if i + 1 == n { last } else { 1.2 };
            (format!("{}-{:02}", 2023 + i / 12, i % 12 + 1), took)
        })
        .collect()
}

/// Property: a run of `rebuild` of a statistics table and of a locator prints its example of docs/spec/cli.md#rebuild:
/// the first line, a line per month and the last lines, each in at most 80 columns. The example leaves months out at
/// its `…` line. In a pipe the last line is one row, with the same first columns for both kinds of table.
#[test]
fn rebuild_of_cli_md() {
    // 41 months from 2023-01 to 2027-05: the record has none of 2023-02 to 2024-01.
    let day = Statistics {
        epoch: 4,
        insert_day: "2027-05-11".to_owned(),
        rows: 19_812_334,
        not_counted: Vec::new(),
    };
    let mut statistics = months_of(53, 9.8);
    statistics.drain(1..13);
    let mut locator = months_of(41, 1.2);
    locator.insert(0, ("before 2020".to_owned(), 0.4));
    locator.push(("from 2040".to_owned(), 0.1));
    for (doc, pipe) in [
        (
            rebuilt(Table::Statistics("relay_day"), Some(day), statistics, 389.0),
            "relay_day\trebuilt\t41\t389\t4\t2027-05-11\t19812334\n",
        ),
        (
            rebuilt(Table::Locator(Locator::IdIndex), None, locator, 131.0),
            "id_index\trebuilt\t43\t131\n",
        ),
    ] {
        let shown: Vec<String> = std::iter::once(first_line(
            &doc.table,
            doc.statistics
                .as_ref()
                .map(|s| (s.epoch, s.insert_day.as_str(), Some(doc.months.len()))),
        ))
        .chain([plan::stop(&doc.stop, &TTY)])
        .chain(doc.months.iter().map(|m| {
            let ms = std::time::Duration::from_secs_f64(m.took_s).as_millis();
            month_line(&m.month, u64::try_from(ms).unwrap(), &TTY)
        }))
        .chain([rebuilt_text(&doc, &TTY)])
        .collect();
        let shown = shown.concat();
        for line in shown.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
        let command = format!("$ ./bigbrotr rebuild {}", doc.table);
        let want = output("cli.md", "rebuild", &command);
        let (head, tail) = want.split_once("  …\n").unwrap();
        let got: Vec<&str> = shown.lines().collect();
        let (first, last) = (head.lines().count(), tail.lines().count());
        assert_eq!(got[..first].join("\n") + "\n", head);
        assert_eq!(got[got.len() - last..].join("\n") + "\n", tail);
        assert_eq!(rebuilt_text(&doc, &Style { tty: false, ..TTY }), pipe);
    }
}

/// Property: the plan of `rebuild --drop-removed` prints each of its examples of docs/spec/cli.md#rebuild on a terminal,
/// each line in at most 80 columns, and one row with every month in a pipe; months in a row are one run, over the end of a
/// year and at both overflow partitions, and a gap is shown. A table that loses its months with another one, or that
/// counts them again, says so. Only a table with months and none removed says that nothing is to drop. Source of truth:
/// the examples, and the calendar by hand.
#[test]
fn drop_plan_of_cli_md() {
    let names = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
    let drop = |months: &[&str], rows| Dropped {
        months: names(months),
        rows,
        tables: Vec::new(),
        not_counted: Vec::new(),
        made_from: Vec::new(),
    };
    let gone = ["2024-11", "2024-12"];
    let two = drop(&gone, 184_201);
    let source = Dropped {
        tables: names(&["active_authors", "relay_list_stats", "author_cohort"]),
        ..drop(&gone, 1_204_118)
    };
    let no_month = Dropped {
        not_counted: names(&gone),
        ..drop(&[], 0)
    };
    for (table, plan) in [
        ("relay_day", &two),
        ("author_day", &source),
        ("author_kind", &no_month),
    ] {
        let command = format!("$ ./bigbrotr rebuild {table} --drop-removed --dry-run");
        let shown = plan_text(table, plan, &TTY) + "dry run: nothing was changed\n";
        assert_eq!(shown, output("cli.md", "rebuild", &command));
        assert!(shown.lines().all(|l| l.chars().count() <= 80), "{shown}");
    }
    let pipe = Style { tty: false, ..TTY };
    let for_good =
        "these numbers cannot be computed again: the record rows of these months are gone\n";
    assert_eq!(
        plan_text("relay_day", &two, &pipe),
        format!("plan\tdrop\trelay_day\t2024-11,2024-12\t184201\n{for_good}")
    );
    for (months, runs) in [
        (&["2024-11"][..], "drop 1 month of t · 1 row · 2024-11"),
        (
            &["before 2020", "2020-01", "2024-12", "2025-01", "2025-03"],
            "drop 5 months of t · 1 row · before 2020 → 2020-01, 2024-12 → 2025-01, 2025-03",
        ),
        (
            &["2039-12", "from 2040"],
            "drop 2 months of t · 1 row · 2039-12 → from 2040",
        ),
    ] {
        let shown = plan_text("t", &drop(months, 1), &TTY);
        assert!(shown.lines().all(|l| l.chars().count() <= 80), "{shown}");
        assert_eq!(
            content(&shown.replace('\n', " ")),
            [format!("plan {runs} {}", for_good.trim_end())]
        );
    }
    let of = |from: &[&str], months: &[&str]| Dropped {
        made_from: names(from),
        ..drop(months, 1)
    };
    let last = |plan: &Dropped| {
        let shown = plan_text("t", plan, &pipe);
        shown.lines().last().unwrap().to_owned()
    };
    assert_eq!(
        last(&of(&["a"], &gone)),
        "these months are still in a: a later run of t counts them again"
    );
    assert_eq!(
        last(&of(&["a"], &[])),
        "t has no month in its rows: it counts what a holds now"
    );
    assert_eq!(
        last(&of(&["a", "b"], &[])),
        "t has no month in its rows: it counts what a and b hold now"
    );
    assert_eq!(
        last(&drop(&[], 0)),
        "no removed month in t: nothing to drop"
    );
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

/// Property: `prune --kinds 4,1059 --to lean` prints its example of docs/spec/cli.md#prune: the plan with one line and
/// one `check` line per kind, the question, and one result line per kind, each in at most 80 columns. With `--to meta`
/// the plan names the two tags that stay (docs/spec/data.md#levels), in the same width.
#[test]
fn prune_kinds_of_cli_md() {
    use bigbrotr_store::ops::prune::{KindDoc, PruneDoc, PruneFormat};

    // The months of 61 partitions from 2021-11 to 2027-05, and the 24 newest of them.
    let months: Vec<u32> = (2021..=2027)
        .flat_map(|y| (1..=12).map(move |m| y * 100 + m))
        .filter(|m| (202_111..=202_705).contains(m) && !(202_201..=202_206).contains(m))
        .collect();
    assert_eq!(months.len(), 61);
    let of = |kind: u16, events: u64, bytes: u64, months: &[u32], id: u64| KindDoc {
        kind,
        stores: "lean".to_owned(),
        from: vec!["full".to_owned()],
        months: months.to_vec(),
        events,
        rows: events,
        bytes,
        id: Some(id),
    };
    let lean = PruneDoc {
        format: PruneFormat::V1,
        ok: true,
        what: "level".to_owned(),
        before: None,
        kinds: vec![
            of(4, 12_804_117, 9_800_000_000, &months, 7),
            of(1059, 3_120_904, 2_500_000_000, &months[37..], 8),
        ],
        to: Some("lean".to_owned()),
        import: None,
        author: None,
        event: None,
        dry_run: false,
        samples_months: Vec::new(),
        events: Some(15_925_021),
        rows: 15_925_021,
        bytes: 12_300_000_000,
        id: None,
        finished: Vec::new(),
        rebuilds: Vec::new(),
        free_bytes: Some(400_000_000_000),
        months,
    };
    let meta = OpsReport::Prune(Box::new(PruneDoc {
        to: Some("meta".to_owned()),
        ..lean.clone()
    }));
    let meta = prune_plan(&meta, &TTY);
    let stays = "\n         content, signature and the tags but d and expiration go;\
                 \n         id, author, kind and time stay\n";
    assert!(meta.contains(stays), "{meta}");
    let doc = OpsReport::Prune(Box::new(lean));
    let shown = format!(
        "{}Type the kinds to confirm: 4,1059\n{}",
        prune_plan(&doc, &TTY),
        prune_result(&doc, &TTY)
    );
    for line in shown.lines().chain(meta.lines()) {
        assert!(line.chars().count() <= 80, "{line}");
    }
    let command = "$ ./bigbrotr prune --kinds 4,1059 --to lean";
    assert_eq!(shown, output("cli.md", "prune", command));
}

/// Property: `prune --import 2` prints its example of docs/spec/cli.md#prune: the run with its source and its day, what
/// goes, when the space returns, the rebuild of the statistics, the question and the result, each line in at most 80
/// columns. Source of truth: the example of the page.
#[test]
fn prune_import_of_cli_md() {
    use bigbrotr_store::ops::prune::{ImportDoc, PruneDoc, PruneFormat};

    let locators = ["id_index", "tags", "by_time", "by_author"].map(str::to_owned);
    let statistics = (1..=27).map(|n| format!("statistics_{n}"));
    let tables = locators.into_iter().chain(statistics);
    let doc = OpsReport::Prune(Box::new(PruneDoc {
        format: PruneFormat::V1,
        ok: true,
        what: "import".to_owned(),
        before: None,
        kinds: Vec::new(),
        to: None,
        import: Some(ImportDoc {
            import_id: 2,
            source: Some("jsonl:archive-2024".to_owned()),
            day: Some("2027-05-20".to_owned()),
            sightings: 9_879_959,
            events_kept: 0,
            start_over: Vec::new(),
        }),
        author: None,
        event: None,
        dry_run: false,
        months: [202_311, 202_312]
            .into_iter()
            .chain(202_401..=202_412)
            .collect(),
        samples_months: Vec::new(),
        events: Some(3_103_208),
        rows: 12_983_167,
        bytes: 2_100_000_000,
        id: Some(9),
        finished: Vec::new(),
        rebuilds: tables.map(|table| format!("rebuild:{table}")).collect(),
        free_bytes: Some(2_300_000_000_000),
    }));
    let shown = format!(
        "{}Type the import number to confirm: 2\n{}",
        prune_plan(&doc, &TTY),
        prune_result(&doc, &TTY)
    );
    for line in shown.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    let command = "$ ./bigbrotr prune --import 2";
    assert_eq!(shown, output("cli.md", "prune", command));
}

/// Property: the plan of each command that runs long ends with its `stop` line, with the sentence that its document has
/// in `stop.detail`: `restore --dry-run` as its example of docs/spec/cli.md#backup, `backup verify --all`, `scrub`,
/// `rebuild id_index` and `doctor --full`. No line is longer than 80 columns; a pipe has the state of the document and
/// the sentence in one row. Source of truth: docs/spec/cli.md#output, the sentences written here.
#[test]
fn stop_line_of_each_long_command() {
    use bigbrotr_store::ops::Plan;
    use bigbrotr_store::ops::backup::verify;
    use bigbrotr_store::ops::doctor::{EngineState, Engines};
    use bigbrotr_store::ops::restore::{PlanDoc, PlanFormat};
    use bigbrotr_store::ops::stop::Stop;

    let engine = |version: &str| EngineState {
        reachable: true,
        version: version.to_owned(),
    };
    let restore = PlanDoc {
        format: PlanFormat::V1,
        ok: true,
        stop: bigbrotr_store::ops::restore::stop(),
        id: "2027-05-16T0911Z".to_owned(),
        tag: Some("pre-0.5.0".to_owned()),
        schema_clickhouse: 12,
        schema_postgres: 8,
        partitions: 112,
        bytes: 2_100_000_000_000,
        postgres_tables: 14,
        engines: Engines {
            clickhouse: engine("26.8.59.11"),
            postgres: engine("18.1"),
        },
    };
    assert_eq!(
        plan::restore(&restore, &TTY),
        output(
            "cli.md",
            "backup",
            "$ ./bigbrotr restore pre-0.5.0 --dry-run"
        )
    );
    let writes_nothing = "it writes nothing";
    for (plan, state, word, sentence) in [
        (
            Plan::Restore(Box::new(restore)),
            "not_safe",
            "do not stop",
            "a restore starts again at zero: run it in tmux",
        ),
        (
            Plan::Stop(verify::stop()),
            "safe",
            "safe",
            "the proofs of the partitions done stay; run again, it proves the others first",
        ),
        (
            Plan::Stop(Stop::read_only()),
            "safe",
            "safe",
            writes_nothing,
        ),
        (
            Plan::Stop(crate::rebuild::stop(Table::Locator(Locator::IdIndex))),
            "safe",
            "safe",
            "the same command, or maintain, starts the table again; until it ends, a read can miss a stored event",
        ),
    ] {
        let text = plan::begin(&plan, &TTY);
        let (_, stop) = text.rsplit_once("stop     ").unwrap();
        assert_eq!(
            content(&stop.replace('\n', " ")),
            [format!("{word}: {sentence}")]
        );
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
        let pipe = plan::begin(&plan, &Style { tty: false, ..TTY });
        assert_eq!(
            pipe.lines().last().unwrap(),
            format!("stop\t{state}\t{sentence}")
        );
    }
}
