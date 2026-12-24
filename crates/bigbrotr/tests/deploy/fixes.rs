//! Each repair that a screen prints repairs (docs/spec/cli.md#repairs), typed as printed on a real stack.

use std::collections::BTreeMap;

use serde_json::Value;

use super::apply::set;
use super::stack::{Release, text};
use super::until;

/// Each service with the command whose answer names it while it is stopped.
const STOPPED: [(&str, &str); 6] = [
    ("collect", "status"),
    ("census", "status"),
    ("maintain", "status"),
    ("serve", "status"),
    ("clickhouse", "doctor"),
    ("postgres", "status"),
];

/// The container of each service, by its id.
fn containers(release: &Release) -> BTreeMap<&'static str, String> {
    let services = STOPPED.map(|(service, _)| service).into_iter();
    let all = services.chain(["migrate"]);
    all.map(|s| (s, release.container(s))).collect()
}

/// The answer of `./bigbrotr COMMAND --json`, also when it is a problem.
fn answer(release: &Release, command: &str) -> Value {
    let out = release.command("./bigbrotr", &[command, "--json"]).output();
    let out = out.unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        let err = String::from_utf8_lossy(&out.stderr);
        panic!("{command}: {e}: {err}")
    })
}

/// The first way forward of `doc`, when it says that `service` does not run: a verdict on a role, or the problem of an
/// engine that does not answer.
fn first_fix(doc: &Value, service: &str) -> Option<String> {
    let verdict = &doc["verdict"];
    let is_role = verdict["reason"] == "RoleDown"
        && verdict["value"]
            .as_str()
            .is_some_and(|v| v.contains(service));
    let fix = match (is_role, doc["engine"] == service) {
        (true, _) => &verdict["fix"],
        (_, true) => &doc["fix"],
        _ => return None,
    };
    Some(fix[0].as_str().unwrap().to_owned())
}

/// Stops each service in turn and types the first repair that its command prints, in a shell of the install folder.
fn stopped_and_repaired(release: &Release, case: &str) {
    for (service, command) in STOPPED {
        let before = containers(release);
        text(&release.compose(&["stop", service]), "stop");
        let mut fix = String::new();
        until(&format!("{command} says that {service} is stopped"), || {
            let found = first_fix(&answer(release, command), service);
            fix = found.clone().unwrap_or_default();
            found.is_some()
        });
        let typed = release.command("sh", &["-c", &fix]).output().unwrap();
        text(&typed, &fix);
        until(&format!("{fix} ends the fault of {service}"), || {
            first_fix(&answer(release, command), service).is_none()
        });
        assert_eq!(containers(release), before, "{case}: {service}: {fix}");
    }
}

/// Property (#2735, rows 5, 6 and 8): with a role or an engine stopped, the first repair that the command prints, typed
/// as printed in the install folder, ends that fault, and no container of the installation has another id: not one of an
/// engine, whose start again ends every other role. Hostile: the same with a change of the memory that waits, which a
/// plain `up -d` of one role would bring to both engines; `status` names them among those that do not run the file. The
/// repair of that change is the one that makes containers again, and after it nothing waits. Source of truth: the ids
/// that Docker gives, and docs/spec/cli.md#repairs.
#[test]
fn each_printed_repair_repairs() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    stopped_and_repaired(&release, "nothing waits");

    set(&release, "memory", "\"9GB\"");
    release.bigbrotr(&["config", "env"]);
    stopped_and_repaired(&release, "a change waits");

    let doc = answer(&release, "status");
    assert_eq!(doc["config_applied"], false, "{doc}");
    let shown = release.bigbrotr(&["status"]);
    for engine in ["clickhouse", "postgres"] {
        let named = shown
            .lines()
            .any(|l| l.contains("not applied") && l.contains(engine));
        assert!(named, "{engine}: {shown}");
    }
    for fix in doc["config_fix"].as_array().unwrap() {
        let fix = fix
            .as_str()
            .unwrap()
            .replace("bigbrotr config", "./bigbrotr config");
        text(
            &release.command("sh", &["-c", &fix]).output().unwrap(),
            &fix,
        );
    }
    until("the change is applied", || {
        answer(&release, "status")["config_applied"] == true
    });
}
