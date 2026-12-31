//! The system logs of the release ClickHouse (docs/spec/deploy.md#system-logs): it writes the two logs that the
//! product reads, each row for 14 days, and no other; a data folder of an older start ends bounded too; the TTL keeps
//! every row of the last 14 days while merges and reads run; no user of a role reads a log; the server log files are
//! bounded. The release configuration is the `config.d` that `config env` writes. Each test starts the ClickHouse of
//! compose.yaml on it, in a Compose project of its own, and reads the server, never the text of the file: one test on a
//! fresh data folder, one on the data folder of an older start, one on a migrated server.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_replay::cases::Cases;

use super::Project;
use super::config_env::Install;

/// A copy of the files of the generated folder `name` of `deploy/clickhouse/` that every user may read. The server of
/// these tests runs as another user than that of the release, for whom alone the files with the hash of a password are.
fn for_every_user(install: &Install, name: &str) -> PathBuf {
    let to = install.dir.join("clickhouse").join(name);
    fs::create_dir_all(&to).unwrap();
    for file in fs::read_dir(install.dir.join("deploy/clickhouse").join(name)).unwrap() {
        let file = file.unwrap();
        let copy = to.join(file.file_name());
        fs::copy(file.path(), &copy).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o644)).unwrap();
    }
    to
}

/// The ClickHouse of compose.yaml with `path` of the generated `config.d` ("" for the whole folder) in the place of its
/// own settings, its memory limit of `.env`, and `ports`. The admin user of compose.yaml stays.
fn clickhouse(install: &Install, path: &str, ports: &str) -> String {
    let config = for_every_user(install, "config.d");
    let mount = format!(
        "{}{path}:/etc/clickhouse-server/config.d{path}:ro",
        config.display()
    );
    format!(
        "services:
  clickhouse:
    ports: !override [{ports}]
    tmpfs: !override []
    configs: !override [{{source: clickhouse-collections, target: /etc/clickhouse-server/users.d/collections.xml}}]
    volumes: [{mount:?}]
    mem_limit: 6954299809
"
    )
}

/// An install folder that `config env` has written.
pub(super) fn generated() -> Install {
    let install = Install::new();
    install.config_env();
    install
}

/// The TTL of a kept log (docs/spec/deploy.md#system-logs), as ClickHouse prints it in the table definition.
const TTL: &str = "event_time + toIntervalDay(14)";

/// The tables of the system logs as the server shows them: the name, with the TTL of the definition ("" for none)
/// and the rows. A system log is a MergeTree table of `system`, and no other table of `system` is one.
fn log_tables(project: &Project) -> BTreeMap<String, (String, u64)> {
    project
        .query(
            "SELECT name, extract(engine_full, ' TTL (.+) SETTINGS'), total_rows FROM system.tables
             WHERE database = 'system' AND engine LIKE '%MergeTree' ORDER BY name",
        )
        .lines()
        .map(|line| {
            let cells: Vec<&str> = line.split('\t').collect();
            (
                cells[0].to_owned(),
                (cells[1].to_owned(), cells[2].parse().unwrap()),
            )
        })
        .collect()
}

// Property: the release ClickHouse has two system logs, query_log and part_log, each with a TTL of 14 days on the
// time of the row, and no other log. SYSTEM FLUSH LOGS makes the table of every log that is on (on the settings of
// the image also text_log, trace_log and the others: release_clickhouse_bounds_the_logs_of_an_older_start), so a
// table that is missing after it is a log that is off. Source of truth: the server's own system.tables, and the kept logs and their TTL of
// docs/spec/deploy.md#system-logs.
fn two_logs_with_a_ttl(project: &Project) {
    let got: Vec<(String, String)> = log_tables(project)
        .into_iter()
        .map(|(name, (ttl, _))| (name, ttl))
        .collect();
    let want = [("part_log", TTL), ("query_log", TTL)].map(|(n, t)| (n.to_owned(), t.to_owned()));
    assert_eq!(got, want);
}

/// Sets the flag when it goes out of scope, also by a panic, so the reader of the test below always ends.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// Property: each kept log holds exactly the last 14 days. A row one hour younger than 14 days is in every read (50 in
// each call of the reader), also while merges remove older rows beside it; a row one hour older, and a row of 45
// days (another partition), are gone after the merge. A TTL on the day of the row (event_date) would remove the younger row up to a day early. Source
// of truth: the rows that the test writes into the log tables with a time of their own, counted with merges stopped
// (all are there), then read back while OPTIMIZE FINAL runs the TTL; the clock is the server's now() in each INSERT.
fn the_ttl_keeps_the_last_14_days_under_reads(project: &Project) {
    const ROUNDS: usize = 4;
    for table in ["query_log", "part_log"] {
        // 1,000 rows with the time `now() <shift>`.
        let rows = |shift: &str, mark: &str| {
            format!(
                "INSERT INTO system.{table} (event_date, event_time, event_time_microseconds, query_id)
                 SELECT toDate(t), t, t, '{mark}' FROM (SELECT now() {shift} AS t FROM numbers(1000))"
            )
        };
        let old = format!(
            "{}; {}",
            rows("- INTERVAL 14 DAY - INTERVAL 1 HOUR", "bb-old"),
            rows("- INTERVAL 45 DAY", "bb-old")
        );
        let count = |mark: &str| {
            project.query(&format!(
                "SELECT count() FROM system.{table} WHERE query_id = '{mark}'"
            ))
        };
        project.query(&format!(
            "SYSTEM STOP MERGES system.{table}; {}; {old}",
            rows("- INTERVAL 14 DAY + INTERVAL 1 HOUR", "bb-young")
        ));
        assert_eq!(
            (count("bb-young"), count("bb-old")),
            ("1000\n".to_owned(), "2000\n".to_owned()),
            "{table}: the rows as written, before any merge"
        );
        project.query(&format!("SYSTEM START MERGES system.{table}"));

        let young =
            format!("SELECT count() FROM system.{table} WHERE query_id = 'bb-young';").repeat(50);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                loop {
                    // The flag first: the last reads come after the last merge.
                    let last = done.load(Ordering::SeqCst);
                    assert_eq!(
                        project.query(&young),
                        "1000\n".repeat(50),
                        "{table}: the reads during the merges"
                    );
                    if last {
                        break;
                    }
                }
            });
            {
                let _stop = Stop(&done);
                for round in 0..ROUNDS {
                    if round > 0 {
                        project.query(&old);
                    }
                    project.query(&format!("OPTIMIZE TABLE system.{table} FINAL"));
                }
            }
            reader.join().unwrap();
        });
        assert_eq!(count("bb-old"), "0\n", "{table}: rows older than 14 days");
    }
}

// Property: query_log grows with the queries, not with their text: a query of a user that SQL made, as the users of the
// roles are, has one row, at its end, with the first 2,000 bytes of its text, also when the text is 60 KB; and an insert
// that the engine refuses, for too many parts or for a row that breaks a constraint, has its row with the error code.
// Source of truth: the queries that the test sends, each under an id of its own, and docs/spec/deploy.md#system-logs.
fn query_log_has_one_short_row_per_query(project: &Project) {
    let role = |id: &str, sql: &str| {
        project.exec(&[
            "clickhouse",
            "clickhouse-client",
            "--user",
            "a_role",
            "--query_id",
            id,
            "-q",
            sql,
        ])
    };
    project.query(
        "CREATE TABLE default.t (n UInt8, CONSTRAINT small CHECK n < 9) ENGINE = MergeTree ORDER BY n
           SETTINGS parts_to_throw_insert = 1;
         SYSTEM STOP MERGES default.t;
         CREATE USER a_role IDENTIFIED WITH no_password;
         GRANT INSERT ON default.t TO a_role",
    );
    let text = format!("SELECT length('{}')", "x".repeat(60_000));
    assert_eq!(role("long", &text).stdout, b"60000\n");
    assert!(
        !role("broken", "INSERT INTO default.t SELECT 9")
            .status
            .success()
    );
    assert!(
        role("written", "INSERT INTO default.t SELECT 1")
            .status
            .success()
    );
    assert!(
        !role("refused", "INSERT INTO default.t SELECT 2")
            .status
            .success()
    );
    project.query("SYSTEM FLUSH LOGS query_log");
    let rows = project.query(
        "SELECT query_id, type, exception_code, length(query) <= 2000 FROM system.query_log
         WHERE user = 'a_role' ORDER BY event_time_microseconds",
    );
    let refused = 252; // TOO_MANY_PARTS
    let broken = 469; // VIOLATED_CONSTRAINT
    assert_eq!(
        rows,
        format!(
            "long\tQueryFinish\t0\t1\n\
             broken\tExceptionWhileProcessing\t{broken}\t1\n\
             written\tQueryFinish\t0\t1\n\
             refused\tExceptionWhileProcessing\t{refused}\t1\n"
        )
    );
}

// Property: the cases above, on one release ClickHouse with a fresh data folder, after SYSTEM FLUSH LOGS made the
// table of every log that is on.
#[test]
fn release_clickhouse_keeps_two_logs_with_a_ttl() {
    let install = generated();
    let project = Project::new(&released(&install, ""));
    project.up(&["clickhouse"]);
    project.query("SYSTEM FLUSH LOGS");
    let mut cases = Cases::default();
    cases.run("two_logs_with_a_ttl", || two_logs_with_a_ttl(&project));
    cases.run("query_log_has_one_short_row_per_query", || {
        query_log_has_one_short_row_per_query(&project);
    });
    cases.run("the_ttl_keeps_the_last_14_days_under_reads", || {
        the_ttl_keeps_the_last_14_days_under_reads(&project);
    });
}

/// `clickhouse` with the whole generated `config.d`, `ports`, and the generated users beside the admin of compose.yaml.
pub(super) fn released(install: &Install, ports: &str) -> String {
    let users = for_every_user(install, "users.d").join("users.xml");
    let mount = format!(
        "{}:/etc/clickhouse-server/users.d/users.xml:ro",
        users.display()
    );
    clickhouse(install, "", ports).replace("    volumes: [", &format!("    volumes: [{mount:?}, "))
}

/// The levels of the lines of the server log file of the ClickHouse of `project`, with the number of lines of each.
fn server_log_levels(project: &Project) -> BTreeMap<String, usize> {
    let out = project.exec(&[
        "clickhouse",
        "cat",
        "/var/log/clickhouse-server/clickhouse-server.log",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `2026.12.21 20:57:40.852210 [ 85 ] {} <Information> Application: ...`: the level is the first `<Word>`.
    let mut levels = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let level = line
            .split_once(" <")
            .and_then(|(_, rest)| rest.split_once("> "))
            .map(|(level, _)| level);
        if let Some(level) = level {
            *levels.entry(level.to_owned()).or_insert(0) += 1;
        }
    }
    levels
}

/// Queries and a merge, then every log written.
const WORK: &str =
    "CREATE TABLE t (x UInt64) ENGINE = MergeTree ORDER BY x SETTINGS storage_policy = 'record';
    INSERT INTO t VALUES (1); INSERT INTO t VALUES (2); OPTIMIZE TABLE t FINAL;
    SELECT count() FROM t FORMAT Null; DROP TABLE t SYNC; SYSTEM FLUSH LOGS";

// Property: with the log settings of the image each log that the release keeps has no TTL, and the logs that it turns
// off are on. Source of truth: system.tables of the server; the names are the logs that an older data folder has with
// no bound.
fn older_tables_have_no_ttl(project: &Project) {
    let old = log_tables(project);
    for kept in ["query_log", "part_log"] {
        assert_eq!(old[kept].0, "", "{kept}: the older start has no TTL");
    }
    for off in [
        "text_log",
        "processors_profile_log",
        "trace_log",
        "metric_log",
        "asynchronous_metric_log",
        "query_metric_log",
    ] {
        assert!(old.contains_key(off), "the older start has no {off}");
    }
}

// Property: a data folder whose log tables an older start made without a TTL ends bounded. After the start with the
// release configuration every table that still takes rows has the TTL (ClickHouse 26.8 keeps the old table as
// <name>_0 and makes a new one), the tables of the logs that are now off take no row, and a further start with the
// same file makes no further table. Source of truth: system.tables of the server before and after two writes of
// every log (a query, then SYSTEM FLUSH LOGS).
fn tables_of_an_older_start_end_bounded(project: &Project) {
    let write = || {
        project.query("SELECT count() FROM system.tables FORMAT Null; SYSTEM FLUSH LOGS");
        log_tables(project)
    };
    let (first, second) = (write(), write());
    for (name, (ttl, rows)) in &second {
        if ttl != TTL {
            assert_eq!(
                *rows, first[name].1,
                "{name} has no TTL of 14 days and took rows"
            );
        }
    }
    for kept in ["query_log", "part_log"] {
        assert_eq!(second[kept].0, TTL, "{kept}");
    }
    assert!(
        second["query_log"].1 > first["query_log"].1,
        "query_log took no row: the two writes prove nothing"
    );

    let restart = project.compose(&["restart", "clickhouse"]);
    assert!(restart.status.success());
    project.up(&["clickhouse"]);
    let third = write();
    assert_eq!(
        third.keys().collect::<Vec<_>>(),
        second.keys().collect::<Vec<_>>(),
        "a start with the same file made or removed a table"
    );
}

// Property: the server log of the older start, with the settings of the image, holds trace lines. Source of truth: the
// server log file of the container.
fn older_server_log_has_trace_lines(project: &Project) {
    let image = server_log_levels(project);
    assert!(
        image.contains_key("Trace"),
        "the image writes no trace line: {image:?}"
    );
}

// Property: the release ClickHouse writes its server log at level information, in files of at most 100 MB with 3 old
// ones each: ClickHouse reads these logger values from its configuration, and after a start, queries and a merge its
// log holds lines and none of the levels below information (debug, trace, test). The read sees such lines: it finds
// them on the older start (`older_server_log_has_trace_lines`). Sources of truth: the values of
// docs/spec/deploy.md#system-logs, ClickHouse's own reader of its merged configuration (clickhouse
// extract-from-config) and the server log file of the container.
fn server_log_is_bounded(project: &Project) {
    let logger = |key: &str| {
        let out = project.exec(&[
            "clickhouse",
            "clickhouse",
            "extract-from-config",
            "--config-file",
            "/etc/clickhouse-server/config.xml",
            "--key",
            &format!("logger.{key}"),
        ]);
        assert!(
            out.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let got: Vec<String> = ["level", "size", "count"].map(logger).into();
    assert_eq!(got, ["information", "100M", "3"]);
    project.query(WORK);
    let release = server_log_levels(project);
    assert!(
        release.contains_key("Information"),
        "no line at information: the read proves nothing: {release:?}"
    );
    for low in ["Debug", "Trace", "Test"] {
        assert!(!release.contains_key(low), "{low} lines: {release:?}");
    }
}

// Property: the four cases above, on one server: started with the log settings of the image and the storage policies
// alone, then, on the same data folder (the volume of the image, not the memory of compose.yaml), with the release
// configuration. The case that restarts the server comes last.
#[test]
fn release_clickhouse_bounds_the_logs_of_an_older_start() {
    let install = generated();
    let project = Project::new(&clickhouse(&install, "/storage.xml", ""));
    project.up(&["clickhouse"]);
    project.query(WORK);
    let mut cases = Cases::default();
    cases.run("older_tables_have_no_ttl", || {
        older_tables_have_no_ttl(&project);
    });
    cases.run("older_server_log_has_trace_lines", || {
        older_server_log_has_trace_lines(&project);
    });
    // Compose makes the container again, with its own log files, because its mounts changed; the volume stays.
    project.set_overrides(&clickhouse(&install, "", ""));
    project.up(&["clickhouse"]);
    cases.run("server_log_is_bounded", || server_log_is_bounded(&project));
    cases.run("tables_of_an_older_start_end_bounded", || {
        tables_of_an_older_start_end_bounded(&project);
    });
}

// Property: no user of a role reads a system log, so the logs that are off take nothing from collect, census or
// reader, and each system table that a migration grants exists on the release ClickHouse. After `config env` and `migrate` of the
// release stack, no SELECT grant of a user that SQL made reaches every database, the whole of `system`, a log table,
// or a table of `system` that is not there. Source of truth: system.grants, system.users and system.tables of the
// server with the files of this checkout; the grants of collect on `system` show that the read sees them.
#[test]
fn release_roles_read_no_system_log() {
    // Each engine on a free port of 127.0.0.1, for the migrate of this host.
    let install = generated();
    let project = Project::new(&format!(
        "{}  postgres: {{ports: !override ['127.0.0.1::5432']}}\n",
        released(&install, "'127.0.0.1::8123'")
    ));
    project.up(&["clickhouse", "postgres"]);
    let migrate = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("-c")
        .arg(install.dir.join("bigbrotr.toml"))
        .arg("migrate")
        .env(
            "BIGBROTR_CLICKHOUSE_URL",
            format!(
                "http://bigbrotr:bigbrotr@{}/bigbrotr",
                project.published("clickhouse", "8123")
            ),
        )
        .env(
            "BIGBROTR_POSTGRES_URL",
            format!(
                "postgres://bigbrotr:bigbrotr@{}/bigbrotr",
                project.published("postgres", "5432")
            ),
        )
        .output()
        .unwrap();
    assert!(
        migrate.status.success(),
        "migrate: {}",
        String::from_utf8_lossy(&migrate.stderr)
    );

    // The storage of these users has the fingerprint of their rights as its name (docs/spec/data.md#access-file).
    let made_by_sql = "user_name IN (SELECT name FROM system.users WHERE storage IN \
         (SELECT name FROM system.user_directories WHERE type = 'memory'))";
    let on_system = project.query(&format!(
        "SELECT count() FROM system.grants WHERE {made_by_sql} AND user_name = 'collect' AND database = 'system'"
    ));
    assert_ne!(
        on_system, "0\n",
        "collect has no grant on system: ClickHouse made no user"
    );
    let reach = project.query(&format!(
        "SELECT user_name, database, table FROM system.grants
         WHERE {made_by_sql} AND access_type = 'SELECT' AND NOT is_partial_revoke
           AND (database IS NULL OR (database = 'system' AND (table IS NULL OR table NOT IN
             (SELECT name FROM system.tables WHERE database = 'system' AND engine NOT LIKE '%MergeTree'))))"
    ));
    assert_eq!(
        reach, "",
        "a role user reaches a system log or a system table that is off"
    );
}
