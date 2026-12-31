//! One verdict on every screen (docs/spec/cli.md#judges): beside a file with an error, on a record that this release
//! cannot use, and with an engine that does not answer.

use std::fs;

use super::applied::{Folder, TOML};
use super::*;
use crate::common::proxy::Proxy;

/// The screens that say how the installation is.
const SCREENS: [&[&str]; 6] = [
    &["status"],
    &["status", "collect"],
    &["status", "history"],
    &["status", "relays"],
    &["status", "disk"],
    &["status", "backup"],
];

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)))
}

/// The document of `args` in the folder of `f`.
fn document(f: &Folder, args: &[&str]) -> Value {
    let out = f.command(&[args, &["--json"]].concat()).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", json_of(&out));
    json_of(&out)
}

fn text(f: &Folder, args: &[&str]) -> String {
    stdout(&f.command(args).output().unwrap())
}

// status::answers_beside_a_wrong_file. Property: a wrong character in `bigbrotr.toml`, saved and not
// applied, changes no word of what an installation does: each screen has the verdict, the roles and the numbers that it
// had, and `health` its exit code; the first screen adds one line with the error and its fix, `config check`. Race: an
// editor that saves by a new file takes the old one away for a moment: the same holds with no file. Hostile: the bytes
// of the file that the line quotes hold no control character. Restricted: outside an install folder there is no other
// copy, so the file with the error ends the command with exit 2. Source of truth: the answers before the edit, and
// docs/spec/config.md#reload ("edit with an error in the file").
#[tokio::test]
async fn answers_beside_a_wrong_file() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    f.runs(&f.load("")).await;
    let judged = |doc: &Value| (doc["verdict"].clone(), doc["roles"].clone());
    let health = || f.command(&["health"]).output().unwrap().status.code();
    let before = SCREENS.map(|args| judged(&document(&f, args)));
    let healthy = health();
    assert_eq!(before[0].1["collect"]["state"], "running");

    let wrong = format!("{TOML}\n[collect]\nsince\u{1b}[2J = = 3\n");
    for file in [Some(wrong.as_str()), None] {
        match file {
            Some(text) => f.write("bigbrotr.toml", text),
            None => fs::remove_file(f.dir.join("bigbrotr.toml")).unwrap(),
        }
        for (args, before) in SCREENS.iter().zip(&before) {
            let now = judged(&document(&f, args));
            // The one key that compares with the edited file.
            let compared = |mut roles: Value| {
                for role in roles.as_object_mut().into_iter().flatten() {
                    role.1["config_applied"].take();
                    role.1["heartbeat_age_s"].take();
                }
                roles
            };
            assert_eq!(now.0, before.0, "{args:?}: {file:?}");
            assert_eq!(compared(now.1), compared(before.1.clone()), "{args:?}");
        }
        assert_eq!(health(), healthy);
        let doc = document(&f, &["status"]);
        assert_valid(&doc);
        assert!(doc["config_error"].is_string(), "{doc}");
        assert_eq!(doc["config_fix"], json!(["bigbrotr config check"]));
        let text = text(&f, &["status"]);
        let line = "\nconfig\tbigbrotr.toml has an error, and the roles run on without the edit: ";
        assert_eq!(text.matches(line).count(), 1, "{text}");
        assert!(text.contains("\nmore\tbigbrotr config check\n"), "{text}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
    }

    f.write("bigbrotr.toml", &wrong);
    fs::remove_file(f.dir.join(".env")).unwrap();
    let out = f.command(&["status", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(json_of(&out)["type"], "/docs/problems#config");
}

// status::refused_schema_is_the_verdict. Property: with a record that this release cannot use, the
// verdict of each screen is that, with the way back, whatever the roles do: no word of `RoleDown` and no command that
// starts a role which would end again. `health` is not ready, `config env` exits 2 and changes no file, so an upgrade
// stops before a container does. A ledger with the files of this release changes nothing. Source of truth:
// docs/spec/cli.md#status (the row `verdict`), docs/spec/deploy.md#upgrade; the ledger row changed here.
#[tokio::test]
async fn refused_schema_is_the_verdict() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let mut roles = f.load("");
    // Every role ended at its start.
    for role in &mut roles {
        role.2 = 600_000;
    }
    f.runs(&roles).await;
    let down = document(&f, &["status"]);
    assert_eq!(down["verdict"]["reason"], "RoleDown", "{down}");

    let pg = f.db.postgres();
    let other = "UPDATE schema_migrations SET sha256 = repeat('0', 64)";
    pg.batch_execute(other).await.unwrap();
    for args in SCREENS {
        let verdict = document(&f, args)["verdict"].clone();
        assert_eq!(verdict["state"], "fail", "{args:?}");
        assert_eq!(verdict["reason"], "SchemaRefused", "{args:?}");
        let fix = verdict["fix"].to_string();
        assert!(fix.contains("compose.yaml.<version>"), "{args:?}: {fix}");
        assert!(!fix.contains("--no-recreate"), "{args:?}: {fix}");
        let text = text(&f, args);
        let first = text.lines().next().unwrap();
        assert!(
            first.starts_with("verdict\tfail\tSchemaRefused: "),
            "{first}"
        );
        assert!(!text.contains("Nothing to do."), "{text}");
    }
    let out = f.command(&["health"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let line = String::from_utf8(out.stderr).unwrap();
    assert!(line.contains("SchemaRefused"), "{line}");

    let compose = || fs::read(f.dir.join("deploy/compose.yaml")).unwrap();
    let before = compose();
    f.write("bigbrotr.toml", &TOML.replace("11GB", "12GB"));
    let out = f.command(&["config", "env", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(json_of(&out)["type"], "/docs/problems#schema-mismatch");
    assert!(compose() == before, "config env wrote a file");
}

// status::views_of_another_build_say_migrate. Property: with the views and the rights of ClickHouse of another build, or
// left in the middle by a `migrate` that stopped, `status` says `bigbrotr migrate` and `health` is not ready; `config env`
// goes on, for it is the step of an upgrade before `migrate`. The same with a table of the statistics of another build.
// Source of truth: docs/spec/data.md#views-file, #statistics-file; the ledger and the mark written here.
#[tokio::test]
async fn views_of_another_build_say_migrate() {
    let f = Folder::new(TempDb::with_views().await).await;
    f.runs(&f.load("")).await;
    let ch = common::role::clickhouse_admin_url(&f.db);
    let asked = |args: &[&str]| {
        let mut command = f.command(args);
        command
            .env("BIGBROTR_CLICKHOUSE_URL", &ch)
            .output()
            .unwrap()
    };
    let before = json_of(&asked(&["status", "--json"]));
    assert_ne!(before["verdict"]["reason"], "SchemaBehind", "{before}");

    let of_views = "SELECT now64(6), sha256, names FROM schema_views WHERE sha256 != '' ORDER BY applied LIMIT 1";
    for open in [
        "INSERT INTO schema_views SELECT now64(6), '', []",
        "INSERT INTO schema_views SELECT now64(6), 'of another build', []",
        &format!("INSERT INTO schema_views {of_views}"),
        "ALTER TABLE kind_day MODIFY COMMENT 'statistics.sql of another build'",
    ] {
        let is_whole = open.contains("ORDER BY");
        let done = f.db.clickhouse().query(open).execute().await;
        done.unwrap();
        let verdict = json_of(&asked(&["status", "--json"]))["verdict"].clone();
        if is_whole {
            assert_ne!(verdict["reason"], "SchemaBehind", "{verdict}");
            continue;
        }
        assert_eq!(verdict["state"], "fail", "{verdict}");
        assert_eq!(verdict["reason"], "SchemaBehind", "{verdict}");
        assert_eq!(verdict["fix"], json!(["bigbrotr migrate"]), "{verdict}");
        assert_eq!(asked(&["health"]).status.code(), Some(1));
        let env = asked(&["config", "env"]);
        assert_eq!(env.status.code(), Some(0), "{}", stdout(&env));
    }
}

// status::rights_of_another_build_say_the_two_commands. Property: beside a ClickHouse that started with the rights of
// another build, as in an upgrade before its `up -d`, `status` says so with the two commands that mend it, `health` is not
// ready, and `migrate` is refused with exit 2 and the same commands. The two steps of the upgrade itself go on: `config env`
// writes the file that ClickHouse starts with next, and `migrate --dry-run` says that the rights wait. A login that this
// ClickHouse refuses is said in the same way. A record of another build in PostgreSQL comes before both, and `config env`
// writes nothing then. Source of truth: docs/spec/data.md#access-file, docs/spec/deploy.md#upgrade; a server of this test
// with the mark of another build in its configuration, and the ledger row changed here.
#[tokio::test]
async fn rights_of_another_build_say_the_two_commands() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    f.runs(&f.load("")).await;
    let folder = f.dir.join("conf.d");
    fs::create_dir(&folder).unwrap();
    let mark = "<clickhouse><user_directories replace=\"replace\"><users_xml><path>users.xml</path></users_xml>\
                <memory><name>of another build</name></memory></user_directories></clickhouse>";
    fs::write(folder.join("access.xml"), mark).unwrap();
    let own = OwnClickHouse::start_configured(&f.dir, &folder);
    own.docker(&[
        "exec",
        own.name(),
        "clickhouse-client",
        "--query",
        "CREATE DATABASE bigbrotr",
    ]);
    let ch = format!(
        "{}/bigbrotr",
        own.url().replacen("://", "://bigbrotr:bigbrotr@", 1)
    );
    let with_url = |ch: &str, args: &[&str]| {
        let mut command = f.command(args);
        command.env("BIGBROTR_CLICKHOUSE_URL", ch).output().unwrap()
    };
    let asked = |args: &[&str]| with_url(&ch, args);
    let two_commands = "bigbrotr config env && docker compose up -d";
    let fix = json!([two_commands]);
    let verdict = json_of(&asked(&["status", "--json"]))["verdict"].clone();
    assert_eq!(verdict["state"], "fail", "{verdict}");
    assert_eq!(verdict["reason"], "SchemaBehind", "{verdict}");
    assert_eq!(verdict["fix"], fix, "{verdict}");
    assert_eq!(asked(&["health"]).status.code(), Some(1));
    let refused = asked(&["migrate", "--json"]);
    assert_eq!(refused.status.code(), Some(2));
    let refused = json_of(&refused);
    assert_eq!(
        refused["type"], "/docs/problems#schema-mismatch",
        "{refused}"
    );
    assert_eq!(refused["fix"], fix, "{refused}");
    let plan = json_of(&asked(&["migrate", "--dry-run", "--json"]));
    assert_eq!(plan["access"], "pending", "{plan}");
    let env = asked(&["config", "env"]);
    assert_eq!(env.status.code(), Some(0), "{}", stdout(&env));

    let of_no_user = ch.replacen("bigbrotr:bigbrotr@", "bigbrotr:of-another-file@", 1);
    let verdict = json_of(&with_url(&of_no_user, &["status", "--json"]))["verdict"].clone();
    assert_eq!(verdict["reason"], "SchemaBehind", "{verdict}");
    let fix = verdict["fix"][0].as_str().unwrap();
    assert!(fix.ends_with(two_commands), "{verdict}");
    let env = with_url(&of_no_user, &["config", "env"]);
    assert_eq!(env.status.code(), Some(0), "{}", stdout(&env));

    let other = "UPDATE schema_migrations SET sha256 = repeat('0', 64)";
    f.db.postgres().batch_execute(other).await.unwrap();
    for ch in [&ch, &of_no_user] {
        let doc = json_of(&with_url(ch, &["status", "--json"]));
        assert_eq!(doc["verdict"]["reason"], "SchemaRefused", "{doc}");
        let env = with_url(ch, &["config", "env"]);
        assert_eq!(env.status.code(), Some(2), "{}", stdout(&env));
    }
}

// status::a_start_beside_a_dead_engine_is_no_restart. Property: a role that starts while ClickHouse does not answer, as
// each does again and again after a power loss until the engine is up, counts no restart, and neither does the first
// start of an installation; one that ends at its start beside an engine that answers counts it each time. The same for
// each role. Source of truth: docs/spec/flow.md#restarts, with the starts counted here; each start ends with exit 2 at
// its file, after it has said that it starts.
#[tokio::test]
async fn a_start_beside_a_dead_engine_is_no_restart() {
    const ROLES: [&str; 4] = ["census", "collect", "maintain", "serve"];
    let db = TempDb::with_views().await;
    let pg = db.postgres_url();
    let dead = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    let alive = common::role::clickhouse_admin_url(&db);
    // The starts that count after each role has started twice.
    let started_twice = async |ch: &str| -> Vec<(String, i32)> {
        for role in ROLES.repeat(2) {
            let env = [
                ("BIGBROTR_CLICKHOUSE_URL", ch),
                ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ];
            let out = with_file("/no-file.toml", &[role], &env);
            assert_eq!(out.status.code(), Some(2), "{role}");
        }
        let sql = "SELECT role, cardinality(unclean) FROM role_start ORDER BY role";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    assert_eq!(started_twice(&alive).await, [], "no role ran before");
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    other_roles(&db, now, [("PartsHigh", 1), ("ChainSlow", 1)]).await;
    assert_eq!(started_twice(&dead).await, []);
    let each = ROLES.map(|role| (role.to_owned(), 2));
    assert_eq!(started_twice(&alive).await, each);
}

// status::dead_engine_answers_in_5_s. Property: with an engine that refuses the connection, and with one
// that takes it and says nothing, each command that says how the installation is ends within 5 s. Without ClickHouse
// `status` and its parts of PostgreSQL answer as ever; without PostgreSQL each one names it, and the first way forward
// starts it. No way forward is the command that has just failed, and none is `doctor`, which needs the engine too.
// Source of truth: docs/spec/cli.md#errors and #repairs; the clock around the process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_engine_answers_in_5_s() {
    let db = TempDb::with_views().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    // Accepts and never answers.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = listener.local_addr().unwrap().port();
    let proxy = Proxy::to("127.0.0.1:1".to_owned()).await;
    let ch = common::role::clickhouse_admin_url(&db);
    let pg = db.postgres_url();
    let on = |scheme: &str, port: u16| format!("{scheme}://bigbrotr:bigbrotr@127.0.0.1:{port}");
    // All of `commands` side by side: each one waits.
    let timed = |commands: &[&'static [&'static str]], ch: &str, pg: &str| {
        let one = |args: &[&str]| {
            let env = [
                ("BIGBROTR_CLICKHOUSE_URL", ch),
                ("BIGBROTR_POSTGRES_URL", pg),
            ];
            let from = Instant::now();
            let out = bigbrotr(&[args, &["--json"]].concat(), &env);
            let took = from.elapsed();
            assert!(took < Duration::from_secs(5), "{args:?} took {took:?}");
            (out.status.code(), json_of(&out))
        };
        std::thread::scope(|s| {
            let runs: Vec<_> = commands
                .iter()
                .map(|&args| (args, s.spawn(move || one(args))))
                .collect();
            let ended = runs
                .into_iter()
                .map(|(args, run)| (args, run.join().unwrap()));
            ended.collect::<Vec<_>>()
        })
    };
    let needs_clickhouse: [&[&str]; 2] = [&["doctor"], &["status", "census"]];
    let all = [&SCREENS[..], &needs_clickhouse].concat();
    for port in [closed_port(), silent, proxy.addr.port()] {
        let dead = on("http", port);
        for (args, (code, doc)) in timed(&SCREENS, &dead, &pg) {
            assert_eq!(code, Some(0), "{args:?}: {doc}");
        }
        for (args, (code, doc)) in timed(&needs_clickhouse, &dead, &pg) {
            named(args, code, &doc, "clickhouse");
        }

        let dead = on("postgres", port) + "/bigbrotr";
        for (args, (code, doc)) in timed(&all, &ch, &dead) {
            named(args, code, &doc, "postgres");
        }
        let from = Instant::now();
        let env = [("BIGBROTR_POSTGRES_URL", dead.as_str())];
        assert_eq!(bigbrotr(&["health"], &env).status.code(), Some(1));
        assert!(from.elapsed() < Duration::from_secs(5));
    }
}

/// The problem `doc` of `args` names the dead `engine`, and its first way forward starts it.
fn named(args: &[&str], code: Option<i32>, doc: &Value, engine: &str) {
    assert_eq!(code, Some(1), "{args:?}: {doc}");
    assert_eq!(doc["type"], "/docs/problems#store-unavailable", "{args:?}");
    assert_eq!(doc["engine"], engine, "{args:?}: {doc}");
    let fix: Vec<&str> = doc["fix"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let start = format!("docker compose up -d --no-recreate {engine}");
    assert_eq!(fix.first(), Some(&start.as_str()), "{args:?}: {fix:?}");
    for command in fix {
        assert!(!command.contains("bigbrotr"), "{args:?}: {command}");
    }
}
