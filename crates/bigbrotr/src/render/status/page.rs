//! The status page draws the first screen of `status` (docs/spec/web.md#status): the words are of this crate, the page
//! of `bigbrotr-serve`, so the two meet here.

use bigbrotr_core::doc::{AlertSeverity, StatusDoc, VerdictState};
use bigbrotr_query::status::ScreenLine;
use bigbrotr_serve::web::{Context, Reader, status};
use serde_json::{Value, json};

use super::tests::{a_prune_runs, documents};
use crate::render::screens::TTY;
use crate::render::status::{lines, status as text};

#[path = "../../../../serve/tests/web/markup.rs"]
mod markup;

use markup::{Tag, said, tags, within};

fn page(doc: &StatusDoc, refresh: bool) -> Vec<Tag> {
    let context = Context {
        reader: Reader::Token {
            public: false,
            ops: true,
        },
        ..Context::default()
    };
    let shown = status::Shown {
        refresh,
        ..status::Shown::default()
    };
    tags(status::page(context, doc, &lines(doc), &shown).as_str())
}

/// `text` without its layout: spaces, the dot between two facts, the heads `fix:` and `more:`, the lens of a state. A sign that the
/// page draws has its word there.
fn bare(text: &str) -> String {
    let text = text
        .replace("past its threshold", "!")
        .replace("failed", "✗✗");
    let text = text
        .replace("✗✗", "failed")
        .replace("fix:", "")
        .replace("more:", "");
    let layout = |c: char| c.is_whitespace() || "·●○◐◌".contains(c);
    text.chars().filter(|c| !layout(*c)).collect()
}

fn words(line: &ScreenLine) -> String {
    let mut words = line.label.clone();
    words.push_str(line.state.as_deref().unwrap_or_default());
    words.extend(line.groups.iter().flatten().map(String::as_str));
    words.extend(line.fix.iter().map(String::as_str));
    bare(&words)
}

// Property: the lines that the page gets are the text of the command, word for word. Source of truth: the text on a
// terminal of 80 columns, without its layout.
#[test]
fn the_lines_are_the_text() {
    for (name, doc) in documents() {
        let lines: String = lines(&doc).iter().map(words).collect();
        assert_eq!(lines, bare(&text(&doc, &TTY)), "{name}");
    }
}

// Property (`web::status_order`, `web::status_first_start`): the page says the lines of the first screen, all of them,
// in their order and in their words, in the first hours too; only the names of the parts are links. While something
// fires, the lines of the alerts are the block under the verdict, one row for each, so the value and the fix of the
// alert that gives the verdict stand there only; the title of the tab begins with the verdict and its reason. Source of truth: the lines, which are the text of the command.
#[test]
fn the_page_says_the_lines() {
    for (name, doc) in documents() {
        let calm = doc.verdict.state == VerdictState::Ok;
        let reason = doc.verdict.reason.clone().unwrap_or_default();
        let firing: Vec<_> = doc.alerts.iter().chain(&doc.warnings).flatten().collect();
        let is_explained = firing.iter().any(|alert| alert.name == reason);
        let page = page(&doc, true);
        let mut shown = Vec::new();
        for tag in within(&page, "summary") {
            match tag.name.as_str() {
                "dt" => shown.push(String::new()),
                "/dl" => break,
                _ => {}
            }
            if let Some(line) = shown.last_mut() {
                line.push_str(&tag.text);
            }
        }
        let shown: Vec<String> = shown.iter().map(|line| bare(line)).collect();
        let (mut of_alerts, mut tries) = (false, false);
        let mut verdict = String::new();
        let mut wanted: Vec<String> = Vec::new();
        for line in lines(&doc) {
            if !line.label.is_empty() {
                of_alerts = ["alerts", "warnings"].contains(&line.label.as_str());
                tries = line.label == "try";
            }
            match line.label.as_str() {
                "verdict" if is_explained => verdict = line.label + &line.groups[0][0],
                "verdict" => verdict = words(&line),
                "more" => {}
                _ if of_alerts && !calm => {}
                // the commands to try are one entry of the page
                "" if tries => wanted.last_mut().unwrap().push_str(&words(&line)),
                _ => wanted.push(words(&line)),
            }
        }
        // the sign of a failure is a drawing on the page, and its word is for a reader who does not see it
        let signs = |text: &str| text.replace('✗', "failed");
        let wanted: Vec<String> = wanted.iter().map(|line| signs(line)).collect();
        assert_eq!(shown, wanted, "{name}");

        let top = format!("verdict{}", bare(&said(within(&page, "verdict"))));
        // the page has the name of the alert beside the state, then the line with its value
        let top = top.replacen(&reason, "", 1);
        assert_eq!(top, signs(&verdict), "{name}");

        let title = page.iter().find(|t| t.name == "title").unwrap();
        let place = |id| page.iter().position(|t| t.get("id") == Some(id));
        if calm {
            assert_eq!(title.text, "ok · Status", "{name}");
            assert_eq!(place("firing"), None, "{name}");
        } else if firing.is_empty() {
            let state = &lines(&doc)[0].groups[0][0];
            assert_eq!(title.text, format!("{state} · Status"), "{name}");
            assert_eq!(place("firing"), None, "{name}");
        } else {
            let state = said(within(&page, "verdict"));
            let state = state.split_whitespace().next().unwrap();
            assert_eq!(title.text, format!("{state} · {reason} · Status"), "{name}");
            assert!(place("verdict") < place("firing"), "{name}");
            assert!(place("firing") < place("summary"), "{name}");
            let block = within(&page, "firing");
            let names: Vec<&str> = block
                .iter()
                .zip(&block[1..])
                .filter(|(a, _)| a.is("nowrap") && a.name == "a")
                .map(|(_, code)| code.text.as_str())
                .collect();
            let wanted: Vec<&str> = firing.iter().map(|a| a.name.as_str()).collect();
            assert_eq!(names, wanted, "{name}");
            let text = bare(&said(block));
            for alert in &firing {
                let severity = match alert.severity {
                    AlertSeverity::Critical => "critical",
                    AlertSeverity::Warn => "warn",
                };
                assert!(text.contains(severity), "{name}: {text}");
                for part in alert.fix.iter().chain([&alert.value]) {
                    assert!(text.contains(&bare(part)), "{name}: {part}: {text}");
                }
            }
        }
    }
}

/// Every form in which a page writes the number `n` of a document.
fn forms(n: &Value, out: &mut Vec<String>) {
    use bigbrotr_core::doc::thousands;
    if let Some(whole) = n.as_u64() {
        out.push(thousands(whole));
        // a size, whose exact bytes are in its title; an instant
        if let Ok(ms) = i64::try_from(whole) {
            out.push(super::super::form::second(ms));
        }
    }
    if let Some(ratio) = n.as_f64() {
        out.extend([format!("{ratio:.1}"), format!("{ratio:.2}")]);
        out.push(format!("{:.1}", ratio * 100.0));
        // a share under 0.1 % has two digits behind its zeros
        let small = (3..9).map(|places| format!("{:.places$}", ratio * 100.0));
        out.extend(small.filter(|text| text.trim_start_matches(['0', '.']).len() == 2));
    }
}

fn numbers(doc: &Value, out: &mut Vec<String>) {
    match doc {
        Value::Array(items) => items.iter().for_each(|v| numbers(v, out)),
        Value::Object(fields) => fields.values().for_each(|v| numbers(v, out)),
        Value::Number(_) => forms(doc, out),
        // a number inside a text: the value of an alert, the address where serve listens
        Value::String(text) => out.extend(
            text.split(|c: char| !(c.is_ascii_digit() || ",.:-".contains(c)))
                .map(|part| part.trim_matches([',', '.', ':', '-']).to_owned()),
        ),
        _ => {}
    }
}

// Property (`web::status_fields_are_document`): each number of the parts, of the roles and of the alerts is a field of
// the document, so the page restates no threshold. Source of truth: the numbers of the JSON, in the forms of
// docs/spec/web.md#conventions; the time of a status row is the time of the document less the age of its heartbeat; the
// collected relays are the sum of the eight states of docs/spec/flow.md#status.
#[test]
fn each_number_is_a_field() {
    let mut seen = 0;
    for (name, doc) in documents() {
        let json = serde_json::to_value(&doc).unwrap();
        let mut fields = vec!["0".to_owned()];
        numbers(&json, &mut fields);
        for role in json["roles"].as_object().unwrap().values() {
            let age_s = role["heartbeat_age_s"].as_i64().unwrap();
            fields.push(super::super::form::second(doc.as_of_ms - age_s * 1000));
            // the age itself, in minutes, hours or days
            for unit in [60, 3_600, 86_400] {
                forms(&((age_s + unit / 2) / unit).into(), &mut fields);
            }
        }
        // the line of the past says how many of all are done, and at the end how many are not asked
        let relays = &json["roles"]["collect"]["relays"];
        let states = [
            "live",
            "beyond_live_budget",
            "beyond_traffic",
            "connecting",
            "spent",
            "backoff",
            "paused",
            "refusing",
        ];
        let no_live = relays["no_live"].as_object().into_iter().flatten();
        let no_live = no_live.filter_map(|(_, n)| n.as_u64());
        let states = states.iter().filter_map(|s| relays[s].as_u64());
        let collected: u64 = states.chain(no_live).sum();
        let not_asked = collected.saturating_sub(relays["history"].as_u64().unwrap_or(0));
        forms(&collected.into(), &mut fields);
        forms(&not_asked.into(), &mut fields);
        // the line of the source has the time of the document, to the minute
        fields.push(super::super::form::second(doc.as_of_ms)[..16].to_owned());
        let page = page(&doc, true);
        let page = within(&page, "main");
        for (i, tag) in page.iter().enumerate() {
            let shown = match tag.get("class") {
                // a size: the bytes are in the title
                Some("q") => tag.get("title").unwrap_or(&tag.text).to_owned(),
                // an instant: the day in an element of its own, then the time
                Some("d") if tag.text.is_empty() => {
                    format!("{}{}", page[i + 1].text, page[i + 2].text)
                }
                Some("d") => tag.text.clone(),
                _ => continue,
            };
            let above = page[..i].iter().rev().find_map(|t| t.get("id"));
            // the first screen says what the command says
            let first_screen = ["verdict", "main", "h-summary"].contains(&above.unwrap_or("main"));
            if first_screen || !shown.contains(|c: char| c.is_ascii_digit()) {
                continue;
            }
            assert!(fields.contains(&shown), "{name}: {shown} in {above:?}");
            seen += 1;
        }
    }
    assert!(seen > 100, "{seen}");
}

// Property: while a prune has collect wait, the page says once, at its top, what that means, and each part that shows the
// row of collect that these are its last values, with no word of what limits it now; the table of the roles names the
// wait in place of the relays that were live. Source of truth: docs/spec/collect.md#prune-pause (every live subscription
// is closed until the prune ends).
#[test]
fn a_prune_is_named_beside_the_last_values() {
    let doc = a_prune_runs();
    let page = page(&doc, true);
    for id in ["collect", "history", "relays", "disk"] {
        let part = said(within(&page, id));
        assert!(
            part.contains("paused for a prune: these are the last values.")
                && !part.contains("limits now"),
            "{id}: {part}"
        );
    }
    let why = "no relay is read until it ends";
    assert!(said(within(&page, "verdict")).contains(why));
    assert_eq!(said(within(&page, "main")).matches(why).count(), 1);
    let roles = said(within(&page, "roles"));
    assert!(roles.contains("waits for a prune"), "{roles}");
    assert!(!roles.contains("relays live"), "{roles}");
}

// Property: while a removal holds the daily statistics the part of maintain says so, as the command does; else it names
// them not at all. Source of truth: docs/spec/web.md#status, and `statistics_held_by` of docs/spec/api.md#res-status.
#[test]
fn a_prune_is_named_beside_the_statistics() {
    let mut doc = documents().remove(0).1;
    let mut of = |held_by: Option<&str>| {
        let maintain = doc.roles.maintain.as_mut().unwrap();
        maintain.statistics_held_by = held_by.map(ToOwned::to_owned);
        said(within(&page(&doc, true), "maintain"))
    };
    let held = of(Some("prune"));
    assert!(held.contains("daily statisticswait for a prune"), "{held}");
    assert!(!of(None).contains("daily statistics"));
}

// Property: a heavy migration that waits for its command names the free space that it misses before the command, one that
// has its room names the command alone, and one that runs asks for none. Source of truth: docs/spec/cli.md#migrate (with
// no room nothing is rewritten, whatever the command answers), and the fields of `maintain.migration`.
#[test]
fn a_migration_says_the_space_first() {
    let mut doc = documents().remove(0).1;
    let mut of = |state: &str, missing: Option<u64>| {
        let migration = json!({ "name": "0014_tags_codec", "state": state, "partitions": 88, "partitions_done": 12,
                                "bytes": 310_000_000_000_u64, "missing_free_bytes": missing });
        let maintain = doc.roles.maintain.as_mut().unwrap();
        maintain.migration = serde_json::from_value(migration).unwrap();
        said(within(&page(&doc, true), "maintain")).replace('\u{a0}', " ")
    };
    let command = "bigbrotr migrate --confirm=0014_tags_codec";
    let missing = Some(171_000_000_000);
    for state in ["waiting", "failed"] {
        let said = of(state, missing);
        let line =
            format!("first 171 GB more free space: nothing is rewritten with lessthen: {command}");
        assert!(said.contains(&line), "{said}");
        let said = of(state, None);
        assert!(
            said.contains(&format!("fix: {command}")) && !said.contains("free space"),
            "{said}"
        );
    }
    let said = of("running", missing);
    let line = "171 GB more free space: nothing is rewritten with less";
    assert!(
        said.contains(line) && !said.contains("first 171") && !said.contains(command),
        "{said}"
    );
}

// Property: the part of the alerts says that nothing ended only where the rules were evaluated; before that it says that
// it is not known, and no word of an end. Source of truth: docs/spec/api.md#res-status (`alerts_ended` is null until
// maintain has evaluated the rules).
#[test]
fn no_rule_is_no_quiet_day() {
    let mut doc = documents().remove(0).1;
    let mut of = |ended| {
        doc.alerts_ended = ended;
        said(within(&page(&doc, true), "alerts"))
    };
    let none = of(Some(Vec::new()));
    assert!(none.contains("Ended in the last 24 hNone."), "{none}");
    let not_known = of(None);
    assert!(
        not_known.contains("No alert was checked yet."),
        "{not_known}"
    );
    assert!(
        !not_known.contains("Ended") && !not_known.contains('—'),
        "{not_known}"
    );
}

// Property: in the first seconds the page says `starting` with what comes, and its part of the disk says that the disk is
// not known yet, with no size. Source of truth: docs/spec/api.md#res-status (`verdict`, and `disk` null before the first
// row).
#[test]
fn the_first_seconds_say_what_comes() {
    let doc = super::tests::starting();
    assert!(doc.disk.is_none());
    let page = page(&doc, true);
    let verdict = said(within(&page, "verdict"));
    let comes = doc.verdict.value.as_deref().unwrap();
    assert!(
        verdict.contains("starting") && verdict.contains(comes),
        "{verdict}"
    );
    let disk = said(within(&page, "disk"));
    assert!(disk.contains("not known yet"), "{disk}");
    assert!(!disk.contains(|c: char| c.is_ascii_digit()), "{disk}");
}

// Property: the part of the backup says when the last proven backup began, how many partitions have no passed proof while
// one has none, and `none yet` before a proof. Source of truth: docs/spec/deploy.md#backup-verify ("How far it is").
#[test]
fn the_backup_says_its_proof() {
    let mut doc = documents().remove(0).1;
    let mut proof = |last_proven_ms, unproven| {
        let verify = &mut doc.backup.as_mut().unwrap().verify;
        (verify.last_proven_ms, verify.unproven) = (last_proven_ms, unproven);
        let page = page(&doc, true);
        said(within(&page, "backup"))
    };
    assert!(proof(Some(1_809_589_200_000), 0).contains("last proven 2027-05-06 07:40:00\u{a0}UTC"));
    assert!(proof(None, 1).contains("1 of 112 partitions not proven"));
    assert!(proof(None, 0).contains("provennone yet"));
}

// Property: the part of maintain gives the state and the progress of the text index, and after a stop for memory the write
// that failed and its time. Source of truth: the row "Maintain" of docs/spec/web.md#status.
#[test]
fn the_text_index_says_its_stop() {
    let mut doc = documents().remove(0).1;
    let mut index = |state: &str, progress: u8, stop: Value| {
        let index =
            json!({ "state": state, "progress": progress, "kinds": [[1, 1]], "stop": stop });
        let maintain = doc.roles.maintain.as_mut().unwrap();
        maintain.text_index = serde_json::from_value(index).unwrap();
        said(within(&page(&doc, true), "main"))
    };
    let building = index("building", 41, Value::Null);
    assert!(building.contains("building\u{a0}· 41 %"), "{building}");
    assert!(!building.contains("text index stopped"));
    let stop = json!({ "reason": "memory", "step": "build", "at_ms": 1_810_198_260_000_i64 });
    let stopped = index("disabled", 0, stop);
    let line =
        "text index stopped: not enough memory for its build\u{a0}· 2027-05-13 08:51:00\u{a0}UTC";
    assert!(stopped.contains(line), "{stopped}");
}

// Property: the part of maintain gives the last run of the ranking and the run in force, or in its place the graph over the
// bound with its need, and for a run whose keys are gone when a new one comes. Source of truth: `maintain.rank` of
// docs/spec/api.md#res-status.
#[test]
fn the_ranking_says_its_run() {
    let mut doc = documents().remove(0).1;
    let mut rank = |rank: Value| {
        let maintain = doc.roles.maintain.as_mut().unwrap();
        maintain.rank = serde_json::from_value(rank).unwrap();
        said(within(&page(&doc, true), "main"))
    };
    let last = json!({ "run": 413, "as_of": "2026-12-10", "passes": 256, "converged": false });
    let ran = rank(json!({ "state": "ready", "in_force": 412, "last": last, "over": null }));
    let line = "run 413 of 2026-12-10\u{a0}· the scores still changed after 256 passes";
    assert!(ran.contains(line), "{ran}");
    assert!(ran.contains("run 412 in force"), "{ran}");
    let over = json!({ "as_of": "2026-12-10", "nodes": 6_728_225, "edges": 50_676_898, "need_bytes": 364_184_992,
                       "bound_bytes": 250_000_000 });
    let state = "over_memory_bound";
    let over = rank(json!({ "state": state, "in_force": null, "last": null, "over": over }));
    assert!(
        over.contains("not computed: the graph of 2026-12-10 needs"),
        "{over}"
    );
    assert!(over.contains("no run in force"), "{over}");
    let last = json!({ "run": 413, "as_of": "2026-12-10", "passes": 80, "converged": true });
    for (due, when) in [
        (
            Value::Null,
            "back some minutes after the statistics are complete",
        ),
        (
            json!(1_796_825_100_000_i64),
            "due since 2026-12-09 14:05:00\u{a0}UTC",
        ),
    ] {
        let lost = rank(
            json!({ "state": "computed_anew", "in_force": null, "last": last, "over": null, "due_ms": due }),
        );
        let line = format!("its keys are gone, it is computed anew\u{a0}· {when}");
        assert!(lost.contains(&line), "{lost}");
        assert!(!lost.contains("run in force"), "{lost}");
    }
}

// Property (`web::status_pause`, `web::status_without_script`): `refresh=off` is the same page without its script,
// block for block, and each of the two leads to the other. Source of truth: docs/spec/web.md#status.
#[test]
fn a_paused_page_has_every_block() {
    for (name, doc) in documents() {
        let (live, paused) = (page(&doc, true), page(&doc, false));
        let scripts = |page: &[Tag]| -> Vec<String> {
            let scripts = page.iter().filter(|t| t.name == "script");
            scripts.map(|t| t.get("src").unwrap().to_owned()).collect()
        };
        assert_eq!(scripts(&live).len(), 1, "{name}");
        assert!(scripts(&live)[0].ends_with("/status.js"), "{name}");
        assert!(scripts(&paused).is_empty(), "{name}");
        let main = |page| bare(&said(within(page, "main")));
        let (live, paused) = (main(&live), main(&paused));
        assert_eq!(
            live.replacen("refreshesevery10spause", "refreshpausedresume", 1),
            paused
        );
        assert!(paused.contains("refreshpausedresume"), "{name}");
    }
}
