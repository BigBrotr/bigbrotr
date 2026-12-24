//! Each repair that a screen prints repairs (docs/spec/cli.md#repairs), typed as printed on a real stack.

use std::collections::BTreeMap;

use serde_json::Value;

use super::apply::set;
use super::stack::{Release, text};
use super::{EXEC, until};

/// What a person can stop, with the command whose answer names it then: the roles at once, and each engine.
const STOPPED: [(&[&str], &str); 3] = [
    (&["collect", "census", "maintain", "serve"], "doctor"),
    (&["clickhouse"], "doctor"),
    (&["postgres"], "status"),
];

/// The container of each service, by its id.
fn containers(release: &Release) -> BTreeMap<&'static str, String> {
    let services = STOPPED.iter().flat_map(|(services, _)| *services);
    let all = services.copied().chain(["migrate"]);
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

/// The first way forward of `doc`, when it says that `services` do not run: the problem of an engine that does not
/// answer, the warning of `doctor` for a role that was stopped, or the verdict on a role that is down.
fn first_fix(doc: &Value, services: &[&str]) -> Option<String> {
    let names = services.join(", ");
    let findings = doc["findings"].as_array().into_iter().flatten();
    let mut stopped =
        findings.filter(|f| f["key"] == "roles_stopped" && f["detail"] == names.as_str());
    let verdict = &doc["verdict"];
    let down = verdict["reason"] == "RoleDown";
    let value = verdict["value"].as_str().unwrap_or_default();
    let of = if doc["engine"] == names.as_str() {
        doc
    } else if let Some(finding) = stopped.next() {
        finding
    } else if down && value.starts_with(&names) {
        verdict
    } else {
        return None;
    };
    Some(of["fix"][0].as_str().unwrap().to_owned())
}

/// Ends `services` by `docker compose HOW`, waits until `command` says so, and types the first repair that it prints,
/// in a shell of the install folder: the fault ends, and every container is the one that it was.
fn ended_and_repaired(release: &Release, how: &str, services: &[&str], command: &str) {
    let before = containers(release);
    text(&release.compose(&[&[how], services].concat()), how);
    let mut fix = String::new();
    until(&format!("{command} names {services:?}"), || {
        let found = first_fix(&answer(release, command), services);
        fix = found.clone().unwrap_or_default();
        found.is_some()
    });
    let typed = release.command("sh", &["-c", &fix]).output().unwrap();
    text(&typed, &fix);
    until(&format!("{fix} ends the fault of {services:?}"), || {
        let doc = answer(release, command);
        first_fix(&doc, services).is_none() && !doc.to_string().contains("roles_stopped")
    });
    assert_eq!(containers(release), before, "{services:?}: {fix}");
}

fn installed() -> Release {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    release
}

/// Property: with the roles or an engine stopped, and with a role that ended with no clean
/// stop, the first repair that the command prints, typed as printed in the install folder, ends that fault, and no
/// container of the installation has another id: not one of an engine, whose start again ends every other role. Source
/// of truth: the ids that Docker gives, and docs/spec/cli.md#repairs.
#[test]
fn each_printed_repair_repairs() {
    let release = installed();
    for (services, command) in STOPPED {
        ended_and_repaired(&release, "stop", services, command);
    }
    ended_and_repaired(&release, "kill", &["collect"], "status");
    the_free_space_is_of_now(&release);
}

/// Property: with a last value of collect that says one free byte, `status` gives the free space of the data disk as it
/// is, in the service `reader` and in a container of the `cli`. Source of truth: the row written here; a disk that holds
/// this stack has more than one byte.
fn the_free_space_is_of_now(release: &Release) {
    text(&release.compose(&["stop", "collect"]), "stop collect");
    let sql = "UPDATE governor SET disk_free = 1";
    let psql = ["postgres", "psql", "-U", "bigbrotr", "-Atc", sql];
    text(&release.compose(&[&EXEC[..], &psql].concat()), sql);
    let cli = ["run", "--rm", "-T", "cli", "status", "--json"];
    let cli = serde_json::from_str(&text(&release.compose(&cli), "cli status")).unwrap();
    for doc in [answer(release, "status"), cli] {
        assert!(doc["disk"]["free_bytes"].as_u64() > Some(1), "{doc}");
    }
}

/// Property: the same for ClickHouse and the roles with a change of the memory that waits, which a plain `up -d` of one
/// role would bring to both engines; `status` names them among those that do not run the file. The repair of that
/// change is the one that makes containers again, and after it nothing waits. Source of truth: as above.
#[test]
fn each_printed_repair_repairs_beside_a_change_that_waits() {
    let release = installed();
    set(&release, "memory", "\"9GB\"");
    release.bigbrotr(&["config", "env"]);
    let [roles, clickhouse, _] = STOPPED;
    for (services, command) in [clickhouse, roles] {
        ended_and_repaired(&release, "stop", services, command);
    }

    // maintain reads what an engine started with at its tick: ClickHouse, which was down, is compared from the next
    // one.
    let mut doc = Value::Null;
    until("status names both engines", || {
        doc = answer(&release, "status");
        let waits = doc["not_applied"].as_array();
        let named = |engine: &str| waits.is_some_and(|w| w.contains(&Value::from(engine)));
        named("clickhouse") && named("postgres")
    });
    assert_eq!(doc["config_applied"], false, "{doc}");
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
