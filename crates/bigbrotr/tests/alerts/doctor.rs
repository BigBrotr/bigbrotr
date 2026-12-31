//! `doctor --report` through the binary (docs/spec/cli.md#doctor).

use std::fmt::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

use bigbrotr_core::url::canonical;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{clickhouse_admin_url, env};
use super::common::schema::validate;
use super::{collect_ticks, secret};

const LOGS: &str = "add the logs: docker compose logs --since 1h --no-color > logs.txt";
/// The parts of the report, each with its command.
const PARTS: [(&str, &[&str]); 4] = [
    ("doctor", &["doctor"]),
    ("status", &["status"]),
    ("status_census", &["status", "census"]),
    ("config_check", &["config", "check"]),
];

type Env = Vec<(&'static str, String)>;

/// The exit code, stdout and stderr of a run with `env`.
fn run(args: &[&str], env: &Env) -> (Option<i32>, String, String) {
    run_in(Path::new("."), args, env)
}

/// `run` with the working folder `dir`.
fn run_in(dir: &Path, args: &[&str], env: &Env) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .current_dir(dir)
        .env_remove("BIGBROTR_BACKUP_URL")
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

/// The report of a run that ends with `code`: one document, valid under its schema, and the line about the logs last.
fn report(env: &Env, code: i32) -> (Value, String) {
    report_in(Path::new("."), env, code)
}

/// `report` with the working folder `dir`.
fn report_in(dir: &Path, env: &Env, code: i32) -> (Value, String) {
    let (exit, stdout, stderr) = run_in(dir, &["doctor", "--report"], env);
    assert_eq!(exit, Some(code), "{stdout}{stderr}");
    assert_eq!(stderr.lines().last(), Some(LOGS));
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    let (_, schema, _) = run(&["schema", "json", "report"], env);
    let schema: Value = serde_json::from_str(&schema).unwrap();
    let mut errors = Vec::new();
    validate(&schema, &schema, &doc, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:#?}\n{doc:#}");
    (doc, stdout)
}

/// `got` equals `before` and `after`, two outputs of one command. A value that differs between those two is one of the
/// instant, as a time or the free space: there `got` has a value of the same type.
fn same(before: &Value, after: &Value, got: &Value, at: &str) {
    match (before, after, got) {
        (Value::Object(b), Value::Object(a), Value::Object(g)) => {
            let keys = |o: &serde_json::Map<String, Value>| o.keys().cloned().collect::<Vec<_>>();
            assert_eq!(keys(b), keys(g), "{at}");
            for (key, value) in b {
                same(value, a.get(key).unwrap(), &g[key], &format!("{at}.{key}"));
            }
        }
        (Value::Array(b), Value::Array(a), Value::Array(g)) if b.len() == a.len() => {
            assert_eq!(b.len(), g.len(), "{at}");
            for (i, value) in b.iter().enumerate() {
                same(value, &a[i], &g[i], &format!("{at}[{i}]"));
            }
        }
        _ if before == after => assert_eq!(got, before, "{at}"),
        _ => {
            let kind = std::mem::discriminant::<Value>;
            assert_eq!(kind(got), kind(before), "{at}: {got} is not as {before}");
        }
    }
}

/// The variables of an installation of `db` with the relays `urls`, and its folder of secrets with one file per pair
/// of `files`.
fn installed(db: &TempDb, urls: &[String], files: &[(&str, &str)]) -> Env {
    let secrets = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("report")
        .join(db.name());
    std::fs::create_dir_all(&secrets).unwrap();
    for (name, text) in files {
        secret(&secrets, name, text);
    }
    let mut env = env(db, urls);
    env.retain(|(k, _)| !["BIGBROTR_CLICKHOUSE_URL", "BB_TEST_HOSTS"].contains(k));
    env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(db)));
    env.push(("BIGBROTR_SECRETS_DIR", secrets.display().to_string()));
    env
}

// doctor::report_holds_four_documents. Property: `doctor --report` prints one document that is valid under
// `schema json report`; each of its four parts equals the document of its command, but the relays of the file, which
// are a count, the path of the file, which is `(path)`, and the name of the database, which is `(name)`; the versions
// are those of the binary, of the engines and of their schemas; the exit code is that of `doctor`. The run has Tor on,
// with the variable of the release `compose.yaml`, whose host is also the name of a network in the documents. Source of
// truth: docs/spec/cli.md#doctor, the four commands run before and after, `bigbrotr --version`,
// `version()` of ClickHouse.
#[tokio::test]
async fn report_holds_four_documents() {
    let db = TempDb::with_views().await;
    let urls = [
        "wss://relay.example.org".to_owned(),
        "wss://relay.example.com/x".to_owned(),
    ];
    let mut env = installed(&db, &urls, &[]);
    env.push(("BIGBROTR_TOR_PROXY", "socks5h://tor:9050".into()));
    let config = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
    let text = std::fs::read_to_string(config).unwrap();
    let both = text.replacen(
        "relays = [",
        "networks = [\"clearnet\", \"tor\"]\nrelays = [",
        1,
    );
    assert_ne!(both, text);
    std::fs::write(config, both).unwrap();
    collect_ticks(&db).await;
    let documents = || {
        PARTS.map(|(part, args)| {
            let (code, stdout, stderr) = run(&[args, &["--json"]].concat(), &env);
            assert_eq!(code, Some(0), "{part}: {stdout}{stderr}");
            let config = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
            let stdout = stdout.replace(config.as_str(), "(path)");
            let stdout = stdout.replace(db.name(), "(name)");
            let mut doc: Value = serde_json::from_str(&stdout).unwrap();
            let values = doc.get_mut("values").and_then(Value::as_array_mut);
            for setting in values.into_iter().flatten() {
                if setting["key"] == "collect.relays" {
                    assert_eq!(setting["value"], json!(urls));
                    setting["value"] = json!(2);
                }
            }
            doc
        })
    };
    let before = documents();
    let (doc, _) = report(&env, 0);
    let after = documents();
    for (i, (part, _)) in PARTS.iter().enumerate() {
        same(&before[i], &after[i], &doc[part], part);
    }
    assert_eq!(doc["ok"], true);
    let version: String = db
        .clickhouse()
        .query("SELECT version()")
        .fetch_one()
        .await
        .unwrap();
    let (_, binary, _) = run(&["--version"], &env);
    let schema = |engine: &str| before[0]["schema"][engine]["applied"].clone();
    assert_eq!(
        doc["versions"],
        json!({
            "bigbrotr": binary.split_whitespace().nth(1),
            "clickhouse": version,
            "postgres": before[0]["engines"]["postgres"]["version"],
            "clickhouse_schema": schema("clickhouse"),
            "postgres_schema": schema("postgres"),
        })
    );
}

// doctor::report_has_no_secret. Property: with a marker in every secret file, in the URLs of the alert, heartbeat and
// backup targets, in the contact of the operator and in the path of a listed relay for which `ListedRelayDown` fires,
// whose value is 5,000 errors with the URL of that relay, no byte of a marker is in the report, and a finding that
// quotes a relay URL has the number of the relay, also with the engine URL of the release, which has no password. A
// secret that is also a word of the documents changes none of them.
// With a marker as the password that each engine refuses, the report has the problems and no marker. Source of truth:
// docs/spec/cli.md#doctor, docs/spec/security.md#secrets, the markers written here.
#[tokio::test]
async fn report_has_no_secret() {
    const MARK: &str = "5d2b81e0c7";
    let target =
        |port: u16| format!("http://user-{MARK}:word-{MARK}@127.0.0.1:{port}/{MARK}?t={MARK}");
    let db = TempDb::with_views().await;
    let relay = format!("wss://relay.example.org/{MARK}");
    let twice = "wss://relay.example.com";
    let mut env = installed(
        &db,
        &[relay.clone(), twice.to_owned(), format!("{twice}/")],
        &[
            ("notify_url", &target(9)),
            ("heartbeat_url", &target(9)),
            ("backup_credentials", &format!("{MARK} secret-{MARK}")),
            ("ch_admin", MARK),
            ("ch_reader", "collect"),
            ("nsec", &format!("nsec1{MARK}")),
        ],
    );
    let of = |name: &str| env.iter().find(|(k, _)| *k == name).unwrap().1.clone();
    let folder = of("BIGBROTR_SECRETS_DIR");
    let config = of("BIGBROTR_CONFIG");
    let mut text = std::fs::read_to_string(&config).unwrap();
    write!(
        text,
        "\n[identity]\ncontact = \"mailto:{MARK}@example.org\"\n"
    )
    .unwrap();
    std::fs::write(&config, text).unwrap();
    env.extend([
        ("BIGBROTR_NOTIFY_URL_FILE", format!("{folder}/notify_url")),
        (
            "BIGBROTR_HEARTBEAT_URL_FILE",
            format!("{folder}/heartbeat_url"),
        ),
        (
            "BIGBROTR_BACKUP_CREDENTIALS_FILE",
            format!("{folder}/backup_credentials"),
        ),
        (
            "BIGBROTR_BACKUP_URL",
            format!("s3://{MARK}/{MARK}?endpoint=http://127.0.0.1:9"),
        ),
    ]);
    collect_ticks(&db).await;
    let id = async |url: &str| {
        let url = canonical(url).unwrap();
        db.store().relay_id(&url, "operator").await.unwrap().0
    };
    id(&relay).await;
    let twice = id(twice).await;
    let value = vec![format!("dial {relay}: refused"); 5_000].join(", ");
    let sql = "INSERT INTO alert_state (alert, severity, state, since, value, notify_error) \
               VALUES ('ListedRelayDown', 'warn', 'firing', now(), $1, $2)";
    let failed = format!("post {}: HTTP 503", target(9));
    db.postgres()
        .execute(sql, &[&value, &failed])
        .await
        .unwrap();

    // Nothing listens at the backup target: the finding of `doctor` says so with its URL.
    let (doc, text) = report(&env, 3);
    assert!(
        !text.contains(MARK) && !text.contains("relay.example.org"),
        "{text:.2000}"
    );
    let detail = doc["doctor"]["findings"][0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("backup target") && detail.contains("(URL)"),
        "{detail}"
    );
    let findings = doc["config_check"]["warnings"].as_array().unwrap();
    let quoted = |f: &Value| {
        f["message"]
            .as_str()
            .unwrap()
            .contains(&format!("\"relay {twice}\""))
    };
    assert!(findings.iter().any(quoted), "{findings:#?}");
    assert!(doc["status"]["roles"]["collect"].is_object());

    // The URL of the release `compose.yaml` has the user alone, and the password is in its file.
    let mut release = env.clone();
    let (_, url) = release
        .iter_mut()
        .find(|(k, _)| *k == "BIGBROTR_POSTGRES_URL")
        .unwrap();
    let (login, host) = url.rsplit_once('@').unwrap();
    let (user, password) = login.rsplit_once(':').unwrap();
    secret(Path::new(&folder), "pg_bigbrotr", password);
    *url = format!("{user}@{host}");
    let (doc, _) = report(&release, 3);
    let findings = doc["config_check"]["warnings"].as_array().unwrap();
    assert!(findings.iter().any(quoted), "{findings:#?}");

    for (_, url) in env
        .iter_mut()
        .filter(|(k, _)| k.ends_with("CLICKHOUSE_URL") || k.ends_with("POSTGRES_URL"))
    {
        let (login, host) = url.rsplit_once('@').unwrap();
        let (login, _) = login.rsplit_once(':').unwrap();
        *url = format!("{login}:{MARK}@{host}");
    }
    // The exit of `doctor` for a refused login: the variable is wrong, and no retry changes that.
    let (doc, text) = report(&env, 2);
    assert!(
        !text.contains(MARK) && !text.contains("relay.example.org"),
        "{text}"
    );
    for part in ["doctor", "status", "status_census"] {
        assert_eq!(doc[part]["format"], "bigbrotr.problem/1", "{part}");
    }
}

// doctor::report_has_no_path. Property: in an install folder whose own path, data folder, backup folder, secret files,
// host, instance and user hold a marker, no byte of it is in the report: with every folder in order, with the backup
// folder of another uid, and then with a data folder of another uid; the findings of `doctor` and of `config check` say
// `(path)`, and keep the uid and the command, with no part of a folder whose name has a quote. Source of truth:
// docs/spec/cli.md#doctor, the marker written here, the text of the report itself.
#[tokio::test]
async fn report_has_no_path() {
    const MARK: &str = "5d2b81e0c7";
    let db = TempDb::with_views().await;
    let mut env = installed(&db, &["wss://relay.example.org".to_owned()], &[]);
    collect_ticks(&db).await;
    let at = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("report")
        .join(format!("{} {MARK} it's", db.name()));
    let (dir, data, backups) = (at.join("install"), at.join("data"), at.join("backups"));
    let secrets = dir.join("secrets");
    for folder in [&secrets, &backups] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let config = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let mut text = std::fs::read_to_string(&config.1).unwrap();
    write!(text, "\n[identity]\nname = \"The {MARK} archive\"\n").unwrap();
    std::fs::write(dir.join("bigbrotr.toml"), text).unwrap();
    env.retain(|(k, _)| !["BIGBROTR_CONFIG", "BIGBROTR_SECRETS_DIR"].contains(k));
    let path = |path: &Path| path.display().to_string();
    env.extend([
        ("BIGBROTR_CONFIG", path(&dir.join("bigbrotr.toml"))),
        ("BIGBROTR_SECRETS_DIR", path(&secrets)),
        (
            "BIGBROTR_NOTIFY_URL_FILE",
            secret(&secrets, "notify_url", "http://127.0.0.1:9/x"),
        ),
        ("BIGBROTR_BACKUP_URL", format!("file://{}", path(&backups))),
        ("BIGBROTR_INSTANCE", format!("i-{MARK}")),
        ("BIGBROTR_DOMAIN", format!("{MARK}.example.org")),
        ("HOME", path(&at)),
        ("USER", format!("u-{MARK}")),
    ]);
    for user in [
        "ch_admin",
        "ch_collect",
        "ch_census",
        "ch_reader",
        "pg_bigbrotr",
    ] {
        secret(&secrets, user, "a password of an engine");
    }
    let token = format!("ops bbt_{} unlimited ops", "0".repeat(48));
    secret(&secrets, "serve_tokens", &token);
    let owner = std::fs::metadata(&dir).unwrap();
    let dot_env = |uid: u32| {
        let text = format!(
            "BIGBROTR_DATA=\"{}\"\nBIGBROTR_UID={uid}\nBIGBROTR_GID={}\nBIGBROTR_BACKUP_URL=\"file://{}\"\n",
            path(&data),
            owner.gid(),
            path(&backups)
        );
        std::fs::write(dir.join(".env"), text).unwrap();
    };
    let clean = |code: i32| {
        let (doc, text) = report_in(&dir, &env, code);
        assert!(!text.contains(MARK), "{text}");
        doc
    };

    dot_env(owner.uid());
    let doc = clean(0);
    assert_eq!(doc["config_check"]["files"]["data"], "(path)");
    assert_eq!(doc["config_check"]["file"], "(path)");

    let other = owner.uid() + 1;
    dot_env(other);
    for (folder, says) in [
        (&backups, "(path)"),
        (&data.join("clickhouse"), "(path)/clickhouse"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        let doc = clean(3);
        let named = format!("the folder {says} is owned by uid");
        let findings = doc["doctor"]["findings"].as_array().unwrap();
        let of_folder = findings
            .iter()
            .find(|f| f["detail"].as_str().unwrap().starts_with(&named));
        let finding = of_folder.unwrap_or_else(|| panic!("{findings:?}"));
        assert_eq!(
            (&finding["key"], &finding["severity"]),
            (&json!("wrong_folders"), &json!("problem"))
        );
        let fix = finding["fix"].to_string();
        assert!(
            fix.contains(&format!("chown -R {other}:")) && fix.contains(says),
            "{fix}"
        );
        let findings = doc["config_check"]["errors"].to_string();
        assert!(
            findings.contains(&named)
                && findings.contains("bind-folder")
                && !findings.contains("s/backups"),
            "{findings}"
        );
    }
}

// doctor::report_with_a_problem. Property: with a problem in the record, and with ClickHouse down, the command exits 3
// and prints the whole document: the finding of `doctor`, or its problem, and the other parts as their documents.
// Source of truth: docs/spec/cli.md#doctor.
#[tokio::test]
async fn report_with_a_problem() {
    let db = TempDb::with_views().await;
    let mut env = installed(&db, &["wss://relay.example.org".to_owned()], &[]);
    collect_ticks(&db).await;
    let url = canonical("wss://relay.example.org").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let ahead = "INSERT INTO cursor (relay, pos) VALUES ($1, $2)";
    let id = i32::try_from(id).unwrap();
    db.postgres().execute(ahead, &[&id, &1_i64]).await.unwrap();

    let others = |doc: &Value| {
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["config_check"]["format"], "bigbrotr.config.check/1");
        assert_eq!(doc["status"]["format"], "bigbrotr.status/1");
    };
    let (doc, _) = report(&env, 3);
    others(&doc);
    assert_eq!(
        doc["doctor"]["invariants"]["cursors_beyond_acknowledged"],
        1
    );
    assert_eq!(doc["status_census"]["format"], "bigbrotr.status.census/1");

    env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL");
    env.push((
        "BIGBROTR_CLICKHOUSE_URL",
        "http://default:x@127.0.0.1:9/none".to_owned(),
    ));
    let (doc, _) = report(&env, 3);
    others(&doc);
    assert_eq!(doc["doctor"]["format"], "bigbrotr.problem/1");
    assert_eq!(doc["versions"]["clickhouse"], Value::Null);
}

// process::operator_issue_form. Property: the form of an operator exists and names the command that makes the file it
// asks for, the line of `doctor --report` about the logs, and both files. Source of truth: docs/spec/cli.md#doctor.
#[test]
fn operator_issue_form() {
    let form = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/ISSUE_TEMPLATE/operator.md"
    );
    let form = std::fs::read_to_string(form).unwrap();
    assert!(form.starts_with("---\nname: "));
    assert!(form.contains("bigbrotr doctor --report > report.json"));
    assert!(form.contains(LOGS.split_once(": ").unwrap().1));
}
