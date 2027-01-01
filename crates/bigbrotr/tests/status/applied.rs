//! Whether the roles run the files of an install folder, as `status`, `config check` and `doctor` say it
//! (docs/spec/config.md#reload): `config env` runs in a folder, and the status rows hold the hash that each role would
//! have loaded from the files that it wrote.

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Stdio;

use bigbrotr_store::migrations::SchemaLock;
use bigbrotr_store::pg::rows::seen::{self, Added};
use bigbrotr_store::writer::Lane;
use sha2::{Digest, Sha256};

use super::*;

/// What a role loaded, the state of its row and the age of the row in ms.
type Loaded = (String, State, i64);

/// An install folder with its own database.
pub(super) struct Folder {
    pub(super) dir: PathBuf,
    pub(super) db: TempDb,
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub(super) const TOML: &str =
    "[collect]\nrelays = [\"wss://relay.example.com\"]\n\n[resources]\nmemory = \"11GB\"\n";
const NOTHING: &str = "";
const WAY: &str = "bigbrotr config env && docker compose up -d";
const STEPS: [&str; 2] = ["bigbrotr config env", "docker compose up -d"];
/// In the order in which `status` names them.
const ROLES: [&str; 4] = ["collect", "census", "serve", "maintain"];

impl Folder {
    pub(super) async fn new(db: TempDb) -> Folder {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-applied", db.name()));
        fs::create_dir_all(dir.join("secrets")).unwrap();
        let folder = Folder { dir, db };
        folder.write("bigbrotr.toml", TOML);
        folder.env(NOTHING);
        for name in [
            "ch_admin",
            "ch_collect",
            "ch_census",
            "ch_reader",
            "pg_bigbrotr",
            "serve_tokens",
        ] {
            let line = match name {
                "serve_tokens" => "ops bbt_0b5ec4e7 unlimited ops\n",
                _ => "a password\n",
            };
            let name = format!("secrets/{name}");
            folder.write(&name, line);
            let private = Permissions::from_mode(0o600);
            fs::set_permissions(folder.dir.join(name), private).unwrap();
        }
        folder.config_env();
        folder
    }

    pub(super) fn write(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }

    /// The `.env` with the three facts of the machine and `line`, and the block that is there.
    fn env(&self, line: &str) {
        let path = self.dir.join(".env");
        let old = fs::read_to_string(&path).unwrap_or_default();
        let block = old.find("# >>> bigbrotr").map_or("", |at| &old[at..]);
        let own = fs::metadata(&self.dir).unwrap();
        let facts = format!(
            "BIGBROTR_DATA=./data\nBIGBROTR_UID={}\nBIGBROTR_GID={}\n{line}",
            own.uid(),
            own.gid()
        );
        fs::write(path, facts + block).unwrap();
    }

    pub(super) fn command(&self, args: &[&str]) -> Command {
        let mut cmd = command("bigbrotr.toml", args, &[]);
        cmd.current_dir(&self.dir)
            .env("BIGBROTR_SECRETS_DIR", "secrets")
            .env("BIGBROTR_POSTGRES_URL", self.db.postgres_url());
        cmd
    }

    pub(super) fn config_env(&self) {
        stdout(&self.command(&["config", "env"]).output().unwrap());
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.command(&[args, &["--json"]].concat()).output();
        serde_json::from_str(&stdout(&out.unwrap())).unwrap()
    }

    /// The hash of `service` as `config env` wrote its file, which got the backup target `target`: computed here, and
    /// the name of the file holds its start.
    fn hash(&self, service: &str, target: &str) -> String {
        let compose = fs::read_to_string(self.dir.join("deploy/compose.yaml")).unwrap();
        let start = format!("deploy/roles/{service}.");
        let (_, name) = compose.split_once(&start).unwrap();
        let name = &name[..16];
        let file = self.dir.join(format!("{start}{name}.toml"));
        let mut hash = Sha256::new();
        hash.update(fs::read(file).unwrap());
        if !target.is_empty() {
            hash.update(format!("\0backup_url\0{target}"));
        }
        let hash = hex::encode(hash.finalize());
        assert!(hash.starts_with(name), "{service}: {name} {hash}");
        hash
    }

    /// What the four roles load when Compose starts them now, `target` for maintain alone. The rows are of a clock an
    /// hour ahead, which is running too, so no run of this test is slow enough to make them stale.
    pub(super) fn load(&self, target: &str) -> [Loaded; 4] {
        ROLES.map(|service| {
            let target = if service == "maintain" { target } else { "" };
            (self.hash(service, target), State::Running, -3_600_000)
        })
    }

    /// Writes the rows of the four roles, which loaded `roles`.
    pub(super) async fn runs(&self, roles: &[Loaded; 4]) {
        let now = SystemTime::now();
        let [(collect, _, age), others @ ..] = roles;
        rows(&self.db, now, ms(now) - age).await;
        let sql = "UPDATE governor SET stages = jsonb_set(stages, '{collect,config_loaded}', to_jsonb($1::text))";
        self.db.postgres().execute(sql, &[collect]).await.unwrap();
        let c = Coordination::connect(&self.db.postgres_url())
            .await
            .unwrap();
        let of_others = [Role::Census, Role::Serve, Role::Maintain];
        for (role, (loaded, state, age)) in of_others.into_iter().zip(others) {
            let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(ms(now) - age).unwrap());
            let mut fields = json!({ "config_loaded": loaded, "next": [] });
            if role == Role::Serve {
                fields["listen"] = json!("0.0.0.0:7070");
                fields["access_mode"] = json!("private");
                fields["requests"] = json!(0);
            }
            c.upsert_role_status(&RoleStatus {
                role,
                at,
                state: *state,
                since: at,
                fields: fields.as_object().unwrap().clone(),
            })
            .await
            .unwrap();
        }
    }

    /// `status` says that `roles` do not run the files and whether the generated files are `current`, in the document
    /// and in the text, with the one way when there is something to do; `config check` says the same.
    fn says(&self, case: &str, roles: &[&str], current: bool) {
        let doc = self.json(&["status"]);
        assert_valid(&doc);
        assert_eq!(doc["config_applied"], roles.is_empty(), "{case}: {doc}");
        assert_eq!(doc["generated_current"], current, "{case}");
        let done = roles.is_empty() && current;
        let fix: &[&str] = if done { &[] } else { &STEPS };
        assert_eq!(doc["config_fix"], json!(fix), "{case}");
        for role in ROLES {
            let applied = &doc["roles"][role]["config_applied"];
            assert_eq!(*applied, !roles.contains(&role), "{case}: {role}");
        }
        let text = stdout(&self.command(&["status"]).output().unwrap());
        let named = format!("not applied: {}", roles.join(", "));
        assert_eq!(text.contains(&named), !roles.is_empty(), "{case}: {text}");
        assert_eq!(
            text.contains("generated files stale"),
            !current,
            "{case}: {text}"
        );
        assert_eq!(
            text.contains(&format!("fix\t{WAY}")),
            !done,
            "{case}: {text}"
        );

        let doc = self.json(&["config", "check"]);
        assert_eq!(doc["config_applied"], roles.is_empty(), "{case}");
        assert_eq!(doc["not_applied"], json!(roles), "{case}");
        assert_eq!(doc["apply"], json!(fix), "{case}");
    }
}

/// Property: `status` in the container of each role goes by the file of that role, which has only the keys that the role
/// reads: it answers there on a file that an installation runs on, and its relays of the stored events are those of the
/// whole file. Restricted: the census publishes the ranking and reads no `memory` and no seeds; only collect writes the
/// relays of an event, and it writes none any more. Source of truth: the files that `config env` wrote, and that it is
/// one installation.
#[tokio::test]
async fn one_status_by_the_file_of_each_role() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let key = "secrets/nip85_key";
    f.write(key, &format!("{}\n", "01".repeat(32)));
    fs::set_permissions(f.dir.join(key), Permissions::from_mode(0o600)).unwrap();
    f.write(
        "bigbrotr.toml",
        "[collect]\nrelays = [\"wss://relay.example.com\"]\nprovenance = \"off\"\n[resources]\nmemory = \"11GB\"\n\
         [rank]\nseeds = [\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]\n\
         [rank.publish]\nenabled = true\nrelays = [\"wss://relay.example.com\"]\n",
    );
    let mut env = f.command(&["config", "env"]);
    stdout(&env.env("BIGBROTR_NIP85_KEY_FILE", key).output().unwrap());
    f.runs(&f.load(NOTHING)).await;
    // the relays of the time before `provenance` was off
    let added = Added {
        events: 38_151,
        relays: vec![1, 2],
        insert_day: 20_000,
        at: SystemTime::now(),
    };
    seen::add(f.db.postgres(), Lane::Live, &added)
        .await
        .unwrap();
    let url = f.db.postgres_url();
    let mut wrong = Vec::new();
    for role in ROLES {
        let name = format!("deploy/roles/{role}.{}.toml", &f.hash(role, NOTHING)[..16]);
        let file = f.dir.join(name);
        let env = [("BIGBROTR_POSTGRES_URL", &*url)];
        let out = with_file(file.to_str().unwrap(), &["status", "--json"], &env);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let seen = (&doc["seen"]["events"], &doc["seen"]["relays"]);
        if (out.status.code(), seen) != (Some(0), (&json!(38_151), &Value::Null)) {
            let (code, why) = (out.status.code(), &doc["detail"]);
            wrong.push(format!("{role}: {code:?} {seen:?} {why}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Property: with `bandwidth = "20MB/s"` in the file of the installation, no command shows the default of the key in the
/// container of a role. Where the role reads it, `status history` has the value; where it does not, the command ends with
/// exit 2, names the key and the command of the install folder, and prints no document; the first screen answers, takes
/// nothing from the default and names the keys on stderr. With no variable (an installation whose Compose file is older
/// than it), and with the whole file of `-c`, every command answers as ever. Source of truth: the file and the variable
/// that `config env` wrote, and docs/spec/config.md#in-a-role.
#[tokio::test]
async fn a_role_names_the_setting_that_it_has_not() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    f.write("bigbrotr.toml", &format!("{TOML}bandwidth = \"20MB/s\"\n"));
    f.config_env();
    f.runs(&f.load(NOTHING)).await;
    // history receives more than nine tenths of the default, and a tenth of what the file allows
    let bytes = "UPDATE governor SET stages = jsonb_set(stages, '{collect,stages,sockets,history_bytes_60s}', '290000000')";
    f.db.postgres().execute(bytes, &[]).await.unwrap();
    let url = f.db.postgres_url();
    let compose = fs::read_to_string(f.dir.join("deploy/compose.yaml")).unwrap();
    let run = |role: &str, file: &str, in_container: bool, args: &[&str]| {
        let name = format!("deploy/roles/{role}.{}.toml", &f.hash(role, NOTHING)[..16]);
        let own = f.dir.join(name).display().to_string();
        let mounted = format!("{role}:/etc/bigbrotr/bigbrotr.toml");
        assert!(
            compose.contains(&format!("BIGBROTR_FILE_OF_ROLE: \"{mounted}\"")),
            "{compose}"
        );
        let here = format!("{role}:{own}");
        let mut env = vec![("BIGBROTR_POSTGRES_URL", &*url)];
        if in_container {
            env.push(("BIGBROTR_FILE_OF_ROLE", &here));
        }
        let file = if file.is_empty() { &own } else { file };
        let out = with_file(file, args, &env);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        (
            out.status.code(),
            doc,
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let history = ["status", "history", "--json"];
    let bandwidth = |doc: &Value| doc["bandwidth_bytes_per_s"].clone();

    let (code, doc, _) = run("collect", "", true, &history);
    assert_eq!(
        (code, bandwidth(&doc)),
        (Some(0), json!(20_000_000)),
        "{doc}"
    );
    for role in ["census", "serve", "maintain"] {
        let (code, doc, _) = run(role, "", true, &history);
        assert_eq!(code, Some(2), "{role}: {doc}");
        let says = "this container has not the settings bandwidth, transfer_per_month";
        assert_eq!(doc["title"], says, "{role}: {doc}");
        assert_eq!(doc["type"], "/docs/problems#config", "{role}: {doc}");
        let fix = doc["fix"][0].as_str().unwrap();
        assert!(
            fix.starts_with("./bigbrotr ") && fix.ends_with(" status history --json"),
            "{fix}"
        );

        let (code, doc, said) = run(role, "", true, &["status", "--json"]);
        assert_eq!(code, Some(0), "{role}: {doc}");
        assert_ne!(
            doc["roles"]["collect"]["history"]["held_by"], "bandwidth",
            "{role}: {doc}"
        );
        assert!(
            said.contains(says) && said.contains(": ./bigbrotr "),
            "{role}: {said}"
        );
    }
    let (code, doc, _) = run("maintain", "", true, &["config", "check", "--json"]);
    assert_eq!(
        (code, &doc["type"]),
        (Some(2), &json!("/docs/problems#config")),
        "{doc}"
    );

    let whole = f.dir.join("bigbrotr.toml").display().to_string();
    for in_container in [true, false] {
        let (code, doc, said) = run("maintain", &whole, in_container, &history);
        assert_eq!(
            (code, bandwidth(&doc)),
            (Some(0), json!(20_000_000)),
            "{doc}"
        );
        assert!(!said.contains("has not the setting"), "{said}");
    }
    for args in [&history[..], &["status", "--json"]] {
        let (code, _, said) = run("maintain", "", false, args);
        assert_eq!(code, Some(0), "{said}");
        assert!(!said.contains("has not the setting"), "{said}");
    }
}

/// Property: each state that an edit and the two commands reach has the words and the fix of the case table, with the
/// roles running the files of the last `docker compose up -d`; a role that is stopped or stale is not compared, and with
/// none to compare, or outside an install folder, nothing is said (`null`). Sources of truth: the table of
/// docs/spec/config.md#reload, the hashes computed here from the files that `config env` wrote.
#[tokio::test]
async fn applied_states() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let since = TOML.replace("[resources]", "since = \"3 days\"\n\n[resources]");
    let canary = format!("{TOML}\n[census]\ncanary = [\"wss://canary.example.com\"]\n");
    let comment = format!("# mine\n{TOML}");
    let a = f.load("");
    f.runs(&a).await;
    f.says("no edit", &[], true);

    f.write("bigbrotr.toml", &since);
    f.says("an edit, no command", &["collect"], false);
    f.config_env();
    f.says("an edit, config env alone", &["collect"], true);
    f.write("bigbrotr.toml", TOML);
    f.says("taken back after config env", &[], false);
    f.config_env();
    f.says("taken back, config env", &[], true);
    f.write("bigbrotr.toml", &since);
    f.write("bigbrotr.toml", TOML);
    f.says("taken back before config env", &[], true);

    f.write("bigbrotr.toml", &canary);
    f.says("a key of the census", &["census"], false);
    f.write("bigbrotr.toml", &TOML.replace("11GB", "12GB"));
    f.says(
        "a key of three roles",
        &["collect", "serve", "maintain"],
        false,
    );
    f.write("bigbrotr.toml", &comment);
    f.says("a comment", &[], false);

    f.write("bigbrotr.toml", &since);
    f.config_env();
    f.runs(&f.load("")).await;
    f.says("an edit, both commands", &[], true);
    f.write("bigbrotr.toml", TOML);
    f.says("both commands, then taken back", &["collect"], false);
    f.config_env();
    f.runs(&a).await;

    let target = &format!("file://{}", f.dir.join("copies").display());
    f.env(&format!("BIGBROTR_BACKUP_URL={target}\n"));
    f.says("a line of .env", &["maintain"], false);
    f.config_env();
    f.says("a line of .env, config env", &["maintain"], true);
    f.runs(&f.load(target)).await;
    f.says("a line of .env, both commands", &[], true);
    f.env(NOTHING);
    f.config_env();

    // Not compared: the file differs from what each of them loaded.
    f.write("bigbrotr.toml", &TOML.replace("11GB", "12GB"));
    f.config_env();
    let [mut collect, mut census, mut serve, mut maintain] = a;
    (collect.2, census.1) = (31_000, State::Stopped);
    (serve.1, maintain.2) = (State::Stopped, 31_000);
    f.runs(&[collect, census, serve, maintain]).await;
    let doc = f.json(&["status"]);
    assert_valid(&doc);
    assert_eq!(doc["config_applied"], Value::Null, "{doc}");
    assert_eq!(
        (&doc["generated_current"], &doc["config_fix"]),
        (&json!(true), &json!([]))
    );
    for role in ROLES {
        assert_eq!(doc["roles"][role]["config_applied"], Value::Null, "{role}");
    }
    fs::remove_file(f.dir.join(".env")).unwrap();
    f.runs(&f.load("")).await;
    let doc = f.json(&["status"]);
    for key in [
        "config_hash",
        "config_applied",
        "generated_current",
        "config_fix",
    ] {
        assert_eq!(doc[key], Value::Null, "{key} with no install folder");
    }
}

/// Property: the service `reader` has no key file, so `status` there finds no fault in a value that needs one, and
/// compares the roles; on the host, where the file is missing, the same value is an error of the file. Sources of
/// truth: the hashes typed here as `deploy/compose.yaml` gives them, docs/spec/security.md#secrets.
#[tokio::test]
async fn the_reader_judges_no_key_file() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let runs = f.load("");
    f.runs(&runs).await;
    let hashes = ROLES.iter().zip(&runs);
    let hashes = hashes.map(|(role, (hash, ..))| format!("{role}:{hash}"));
    let hashes = hashes.collect::<Vec<_>>().join(" ");
    let auth = TOML.replace("[resources]", "auth = \"on\"\n\n[resources]");
    f.write("bigbrotr.toml", &auth);

    let in_reader = |args: &[&str]| {
        let mut run = f.command(args);
        run.env("BIGBROTR_TERMINALS", "")
            .env("BIGBROTR_ROLES", &hashes)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = run.spawn().unwrap();
        // The end of its input says that the person is gone.
        let input = child.stdin.take();
        let out = child.wait_with_output().unwrap();
        drop(input);
        stdout(&out)
    };
    let doc: Value = serde_json::from_str(&in_reader(&["status", "--json"])).unwrap();
    assert_eq!(doc["config_error"], Value::Null, "{doc}");
    assert_eq!(doc["config_applied"], true, "{doc}");
    let text = in_reader(&["status"]);
    assert!(!text.contains("identity key"), "{text}");

    let doc = f.json(&["status"]);
    let error = doc["config_error"].as_str().unwrap();
    assert!(error.contains("identity key"), "{error}");
}

/// Property: `config check` on a terminal names the roles that do not run the file beside its hash, and ends with the
/// one way and the roles that it starts again; with nothing to apply it has no such line. Source of truth: the example
/// of docs/spec/config.md#config-check.
#[tokio::test]
async fn apply_line_is_the_one_way() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let shown = || {
        let mut check = Command::new("script");
        let bigbrotr = format!(
            "{} -c bigbrotr.toml config check",
            env!("CARGO_BIN_EXE_bigbrotr")
        );
        let env = f.command(&[]);
        check
            .args(["-qec", &bigbrotr, "/dev/null"])
            .current_dir(&f.dir);
        for (name, value) in env.get_envs() {
            match value {
                Some(value) => check.env(name, value),
                None => check.env_remove(name),
            };
        }
        let out = check.env("NO_COLOR", "1").env("TERM", "xterm").output();
        stdout(&out.unwrap()).replace('\r', "")
    };
    f.runs(&f.load("")).await;
    let text = shown();
    assert!(
        !text.contains("\napply") && !text.contains("not applied"),
        "{text}"
    );
    let since = TOML.replace("[resources]", "since = \"3 days\"\n\n[resources]");
    f.write("bigbrotr.toml", &since);
    f.config_env();
    let text = shown();
    assert!(text.contains(" It is not applied yet."), "{text}");
    let apply = format!(
        "\napply       {WAY}\n            it restarts collect: live sockets close for a few seconds, and the\n            \
         gap is fetched again as req\n"
    );
    assert!(text.contains(&apply), "{text}");
}

/// Property: `doctor` on files that collect does not run is a warning: exit 0, and 3 with `--strict`; its `config` lines
/// name collect, and the one finding of the key `config` has the words of `status` and its fix; stale generated files
/// alone give the same. With both applied each line is a check that passed. Source of truth: docs/spec/cli.md#doctor.
#[tokio::test]
async fn config_not_applied_is_a_warning() {
    let f = Folder::new(TempDb::new().await).await;
    let doctor = |args: &[&str]| {
        let mut run = f.command(&[&["doctor"], args].concat());
        run.env(
            "BIGBROTR_CLICKHOUSE_URL",
            common::role::clickhouse_admin_url(&f.db),
        );
        run.output().unwrap()
    };
    let lines = || -> Vec<String> {
        let text = stdout(&doctor(&[]));
        let of_config = |l: &&str| l.split('\t').take(2).any(|field| field == "config");
        text.lines().filter(of_config).map(str::to_owned).collect()
    };
    let finding = || {
        let doc: Value = serde_json::from_str(&stdout(&doctor(&["--json"]))).unwrap();
        let findings = doc["findings"].as_array().unwrap().clone();
        let of_config: Vec<Value> = findings
            .into_iter()
            .filter(|f| f["key"] == "config")
            .collect();
        (doc["config"].clone(), of_config)
    };
    f.runs(&f.load("")).await;
    // Each role runs: one that does not is a warning of its own.
    let mut running = Vec::new();
    for role in ROLES {
        let lock = SchemaLock::shared(f.db.store(), role).await.unwrap();
        running.push(lock.unwrap());
    }
    assert_eq!(
        lines(),
        ["valid", "applied", "generated"].map(|key| format!("ok\tconfig\t{key}\ttrue"))
    );
    let (config, findings) = finding();
    assert_eq!(
        (&config["config_applied"], findings.len()),
        (&json!(true), 0)
    );
    let strict = doctor(&["--strict"]).status.code();

    let since = TOML.replace("[resources]", "since = \"3 days\"\n\n[resources]");
    for (toml, applied, words) in [
        (since, false, "not applied: collect · generated files stale"),
        (format!("# mine\n{TOML}"), true, "generated files stale"),
    ] {
        f.write("bigbrotr.toml", &toml);
        let (config, findings) = finding();
        assert_eq!(config["config_applied"], applied, "{config}");
        assert_eq!(config["generated_current"], false);
        assert_eq!(
            findings,
            [json!({ "key": "config", "severity": "warning", "detail": words, "fix": STEPS })]
        );
        let named = "config\tapplied\tfalse\tnot applied: collect".to_owned();
        assert_eq!(lines().contains(&named), !applied);
        assert_eq!(doctor(&["--strict"]).status.code(), Some(3));
    }
    assert_eq!(strict, Some(0), "the same doctor with nothing to apply");
}
