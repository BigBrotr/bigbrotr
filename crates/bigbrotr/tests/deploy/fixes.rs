//! Each repair that a screen prints repairs (docs/spec/cli.md#repairs), typed as printed on a real stack.

use std::collections::BTreeMap;
use std::fs;

use serde_json::Value;

use super::apply::set;
use super::stack::{Release, text};
use super::{cores, until};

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
/// in a shell of the install folder: the fault ends. Returns the repair.
fn repaired(release: &Release, how: &str, services: &[&str], command: &str) -> String {
    text(&release.compose(&[&[how], services].concat()), how);
    let mut fix = String::new();
    until(&format!("{command} names {services:?}"), || {
        let found = first_fix(&answer(release, command), services);
        fix = found.clone().unwrap_or_default();
        found.is_some()
    });
    if services.len() > 1 {
        let verdict = answer(release, "status")["verdict"].clone();
        assert_eq!(verdict["fix"], serde_json::json!([fix]), "{verdict}");
    }
    let typed = release.command("sh", &["-c", &fix]).output().unwrap();
    text(&typed, &fix);
    until(&format!("{fix} ends the fault of {services:?}"), || {
        let doc = answer(release, command);
        first_fix(&doc, services).is_none() && !doc.to_string().contains("roles_stopped")
    });
    fix
}

/// The same, and every container is the one that it was.
fn ended_and_repaired(release: &Release, how: &str, services: &[&str], command: &str) {
    let before = containers(release);
    let fix = repaired(release, how, services, command);
    assert_eq!(containers(release), before, "{services:?}: {fix}");
}

fn installed() -> Release {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    for service in containers(&release).into_keys() {
        let set = &release.inspect(service)["HostConfig"]["CpusetCpus"];
        assert_eq!(*set, cores(), "{service}");
    }
    release
}

/// Property: with the roles stopped, and with a role that ended with no clean stop, the first repair that the command
/// prints, typed as printed in the install folder, ends that fault, and no container of the installation has another
/// id: not one of an engine, whose start again ends every other role. With `reader` stopped beside the roles, as an
/// `up` that is cut short leaves them (docs/spec/deploy.md#cut-short), the one repair of `status` and that of `doctor`
/// are the same, and `reader` runs again too. Source of truth: the ids and the state that Docker gives, and
/// docs/spec/cli.md#repairs.
#[test]
fn each_printed_repair_repairs() {
    let release = installed();
    let [(roles, command), ..] = STOPPED;
    text(&release.compose(&["stop", "reader"]), "stop reader");
    ended_and_repaired(&release, "stop", roles, command);
    assert_eq!(release.inspect("reader")["State"]["Running"], true);
    ended_and_repaired(&release, "kill", &["collect"], "status");
}

/// Property: the same with each engine stopped.
#[test]
fn each_printed_repair_repairs_an_engine() {
    let release = installed();
    let [_, engines @ ..] = STOPPED;
    for (services, command) in engines {
        ended_and_repaired(&release, "stop", services, command);
    }
}

/// Property: the same for ClickHouse with a change of the memory and of the part of PostgreSQL that waits, which a plain
/// `up -d` of one role would bring to both engines; `status` names them among those that do not run the file. The repair
/// of that change is the one that makes containers again, and after it nothing waits. With a change that waits and every
/// role stopped, as an `up` that is cut short leaves them, the repair of the roles ends the change too
/// (docs/spec/deploy.md#cut-short). Source of truth: as above.
#[test]
fn each_printed_repair_repairs_beside_a_change_that_waits() {
    let release = installed();
    set(&release, "memory", "\"9GB\"");
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let part = "[resources.memory_parts]\npostgres = \"512MB\"\n";
    fs::write(&path, format!("{toml}\n{part}")).unwrap();
    release.bigbrotr(&["config", "env"]);
    let mut doc = Value::Null;
    until("status names both engines", || {
        doc = answer(&release, "status");
        let waits = doc["not_applied"].as_array();
        let named = |engine: &str| waits.is_some_and(|w| w.contains(&Value::from(engine)));
        named("clickhouse") && named("postgres")
    });
    assert_eq!(doc["config_applied"], false, "{doc}");

    let [(roles, command), (clickhouse, _), _] = STOPPED;
    ended_and_repaired(&release, "stop", clickhouse, command);
    for fix in doc["config_fix"].as_array().unwrap() {
        let fix = fix.as_str().unwrap();
        let fix = fix.replace("bigbrotr config", "./bigbrotr config");
        let typed = release.command("sh", &["-c", &fix]).output().unwrap();
        text(&typed, &fix);
    }
    let applied = || answer(&release, "status")["config_applied"] == true;
    until("the change is applied", applied);

    set(&release, "since", "\"20 days\"");
    release.bigbrotr(&["config", "env"]);
    let before = containers(&release);
    repaired(&release, "stop", roles, command);
    until("the repair of the roles applies the change", applied);
    assert_ne!(containers(&release)["collect"], before["collect"]);
}
