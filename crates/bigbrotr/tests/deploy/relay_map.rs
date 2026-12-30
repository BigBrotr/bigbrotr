//! The relay map of the release ClickHouse (docs/spec/data.md#map-load): its dictionaries load when they are made and when the
//! server starts, so no statement loads one at its first use. The release configuration and the users are those that
//! `config env` writes; `migrate` and the statement of the job make the dictionaries.

use std::fs;

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::migrations::{Mode, migrate};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Store, canon};

use super::logs::{generated, released};
use super::{Project, until};

/// The answer to a statement that needs about 1 GiB and may use 100 MiB, which reads the relay map `dictionary`.
fn over_its_limit(project: &Project, dictionary: &str) -> String {
    let sql = format!(
        "SELECT length(groupArray(number)) FROM numbers(60000000)
         WHERE dictGetOrDefault('bigbrotr.{dictionary}', 'canonical', number, toUInt32(1)) = 1
         SETTINGS max_memory_usage = 104857600"
    );
    let out = project.exec(&[
        "clickhouse",
        "clickhouse-client",
        "--user",
        "bigbrotr",
        "--password",
        "bigbrotr",
        "-q",
        &sql,
    ]);
    [out.stdout, out.stderr]
        .map(|text| String::from_utf8_lossy(&text).into_owned())
        .concat()
}

// Property: a statement keeps its memory limit when it is the first that reads a relay map: `canon` after migrate made it, on
// a new installation and on one of before views.sql, and after a start of the server, `canon_was` after a job made it. A migrate that cannot load the map, because the server has no
// user for it, says what to do, and the next one goes on. A server whose map cannot load at its start answers all the same, a
// read of the map is an error and never a number, and the map is loaded once the user is back. Source of truth: the need
// of the statement (60 million numbers of 8 bytes) and its limit, written here; the error codes of ClickHouse; the row of the
// map, written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_use_of_the_relay_map_keeps_its_limit() {
    let install = generated();
    let services = released(&install, r#""127.0.0.1::8123""#);
    let users = install.dir.join("users.xml");
    let with_loader = fs::read_to_string(&users).unwrap();
    let (from, to) = ("<canon_loader>", "</canon_loader>");
    let (start, end) = (
        with_loader.find(from).unwrap(),
        with_loader.find(to).unwrap(),
    );
    let without = format!(
        "{}{}",
        &with_loader[..start],
        &with_loader[end + to.len()..]
    );
    fs::write(&users, &without).unwrap();
    let project = Project::new(&services);
    project.up(&["clickhouse"]);
    // its PostgreSQL is a database of the test on the shared server
    let pair = TempDb::unmigrated().await;
    let connect = async || {
        let at = project.published("clickhouse", "8123");
        let url = format!("http://bigbrotr:bigbrotr@{at}/bigbrotr");
        Store::connect(&url, &pair.postgres_url()).await.unwrap()
    };
    let store = connect().await;

    let e = migrate(&store, Mode::Apply).await.unwrap_err();
    assert_eq!(e.exit_code(), 2);
    assert_eq!(
        e.problem().fix,
        ["bigbrotr config env && docker compose up -d"],
        "{e}"
    );
    fs::write(&users, &with_loader).unwrap();
    project.query("SYSTEM RELOAD USERS");
    migrate(&store, Mode::Apply).await.unwrap();

    let was = include_str!("../../../jobs/sql/canon_was.sql")
        .replace("{{database}}", "bigbrotr")
        .replace("{{version}}", "1");
    let restart = || {
        let out = project.compose(&["restart", "clickhouse"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        project.up(&["clickhouse"]);
    };
    let refused = |dictionary: &str| {
        let answer = over_its_limit(&project, dictionary);
        assert!(
            answer.contains("MEMORY_LIMIT_EXCEEDED"),
            "{dictionary}: {answer}"
        );
    };
    let canonical = || project.query("SELECT dictGet('bigbrotr.canon', 'canonical', toUInt64(7))");
    let mut cases = Cases::default();
    cases.run("canon, after migrate", || refused("canon"));
    // An upgrade: an installation of before views.sql has every object, and no word of the file.
    project.query("DROP TABLE bigbrotr.schema_views");
    project.query("REVOKE ALL ON system.dictionaries FROM collect");
    migrate(&store, Mode::Apply).await.unwrap();
    let rights =
        "SELECT count() FROM system.grants WHERE user_name = 'collect' AND table = 'dictionaries'";
    cases.run("canon, after an upgrade", || {
        assert_ne!(project.query(rights), "0\n");
        refused("canon");
    });
    cases.run("canon_was, after a job made it", || {
        project
            .query("INSERT INTO bigbrotr.relay_canon (relay, canonical, version) VALUES (7, 8, 1)");
        project.query(&format!("USE bigbrotr; {was}"));
        refused("canon_was");
    });
    cases.run("canon, after a start of the server", || {
        restart();
        refused("canon");
        assert_eq!(canonical(), "8\n");
    });
    cases.run("canon, whose user is not there at a start", || {
        fs::write(&users, &without).unwrap();
        restart();
        assert_eq!(project.query("SELECT 1"), "1\n");
        let answer = over_its_limit(&project, "canon");
        assert!(answer.contains("AUTHENTICATION_FAILED"), "{answer}");
        fs::write(&users, &with_loader).unwrap();
        project.query("SYSTEM RELOAD USERS");
    });
    drop(cases);
    // the port is another one after a restart
    let store = connect().await;
    // The server tries a failed map again by itself too, 5 seconds or more after its last try. So who loads it here is not said;
    // `canon::a_map_that_failed_is_loaded_again` says that `load_again` does.
    canon::load_again(&store).await.unwrap();
    until("the relay map is loaded", || {
        project.query("SELECT status FROM system.dictionaries WHERE name = 'canon'") == "LOADED\n"
    });
    assert_eq!(canonical(), "8\n");
}
