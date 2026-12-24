//! Each repair that a screen prints repairs (docs/spec/cli.md#repairs), typed as printed on a real stack.

use std::collections::BTreeMap;

use serde_json::Value;

use super::apply::set;
use super::stack::{Release, text};
use super::until;

/// Each service with the command whose answer names it once a person stopped it.
const STOPPED: [(&str, &str); 6] = [
    ("collect", "doctor"),
    ("census", "doctor"),
    ("maintain", "doctor"),
    ("serve", "doctor"),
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

/// The first way forward of `doc`, when it says that `service` does not run: the problem of an engine that does not
/// answer, the warning of `doctor` for a role that was stopped, or the verdict on a role that is down.
fn first_fix(doc: &Value, service: &str) -> Option<String> {
    let findings = doc["findings"].as_array().into_iter().flatten();
    let mut stopped = findings.filter(|f| f["key"] == "roles_stopped" && f["detail"] == service);
    let verdict = &doc["verdict"];
    let down = verdict["reason"] == "RoleDown";
    let value = verdict["value"].as_str().unwrap_or_default();
    let of = if doc["engine"] == service {
        doc
    } else if let Some(finding) = stopped.next() {
        finding
    } else if down && value.starts_with(service) {
        verdict
    } else {
        return None;
    };
    Some(of["fix"][0].as_str().unwrap().to_owned())
}

/// Ends `service` by `docker compose HOW`, waits until `command` says so, and types the first repair that it prints, in
/// a shell of the install folder: the fault ends, and every container is the one that it was.
fn ended_and_repaired(release: &Release, how: &str, service: &str, command: &str) {
    let before = containers(release);
    text(&release.compose(&[how, service]), how);
    let mut fix = String::new();
    until(&format!("{command} names {service}"), || {
        let found = first_fix(&answer(release, command), service);
        fix = found.clone().unwrap_or_default();
        found.is_some()
    });
    let typed = release.command("sh", &["-c", &fix]).output().unwrap();
    text(&typed, &fix);
    until(&format!("{fix} ends the fault of {service}"), || {
        first_fix(&answer(release, command), service).is_none()
    });
    assert_eq!(containers(release), before, "{service}: {fix}");
}

fn installed() -> Release {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    release
}

/// Property (#2735, rows 5, 6 and 8): with a role or an engine stopped, and with a role that ended with no clean stop,
/// the first repair that the command prints, typed as printed in the install folder, ends that fault, and no container
/// of the installation has another id: not one of an engine, whose start again ends every other role. Source of truth:
/// the ids that Docker gives, and docs/spec/cli.md#repairs.
#[test]
fn each_printed_repair_repairs() {
    let release = installed();
    for (service, command) in STOPPED {
        ended_and_repaired(&release, "stop", service, command);
    }
    ended_and_repaired(&release, "kill", "collect", "status");
}

/// Property: the same with a change of the memory that waits, which a plain `up -d` of one role would bring to both
/// engines; `status` names them among those that do not run the file. The repair of that change is the one that makes
/// containers again, and after it nothing waits. Source of truth: as above.
#[test]
fn each_printed_repair_repairs_beside_a_change_that_waits() {
    let release = installed();
    set(&release, "memory", "\"9GB\"");
    release.bigbrotr(&["config", "env"]);
    for (service, command) in STOPPED {
        ended_and_repaired(&release, "stop", service, command);
    }

    let doc = answer(&release, "status");
    assert_eq!(doc["config_applied"], false, "{doc}");
    for engine in ["clickhouse", "postgres"] {
        let waits = doc["not_applied"].as_array().unwrap();
        assert!(waits.contains(&Value::from(engine)), "{engine}: {doc}");
    }
    for fix in doc["config_fix"].as_array().unwrap() {
        let fix = fix.as_str().unwrap();
        let fix = fix.replace("bigbrotr config", "./bigbrotr config");
        let typed = release.command("sh", &["-c", &fix]).output().unwrap();
        text(&typed, &fix);
    }
    until("the change is applied", || {
        answer(&release, "status")["config_applied"] == true
    });
}
