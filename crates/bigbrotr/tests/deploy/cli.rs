//! The `cli` service of an install folder (docs/spec/deploy.md#compose-yaml, #cli-secrets): `./bigbrotr restore` in
//! it finds the secret file of each SQL user, so restore passes its user step on empty engines. Until the release
//! compose.yaml exists (#564), the `cli` service is the one of the spec: its block in docs/spec/deploy.md, as
//! `docker compose config` resolves it. The test runs that service beside the engines and the S3 server of the dev
//! compose.yaml. The truths: the login of ClickHouse with the password of each file, the grants it enforces, and the
//! exit code and the text of the binary.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_store::migrations::users::USERS;
use serde_json::{Value, json};

use super::{Project, read, root};

/// The bucket of this test on its own S3 server, and the one key of that server (compose.yaml, `s3-identities`).
const BUCKET: &str = "bb-cli";
const KEY: &str = "bigbrotr-test";
const SECRET: &str = "bigbrotr-test-secret";

/// The image that runs the binary of this build as the `cli` service. The release image is a static binary on an
/// empty base (Dockerfile); a test with it is a release test, which adds its time to `release-build`, the longest job
/// of a push run (docs/spec/code.md#release-build-tests). The binary of a test build links the C library of its host:
/// this image of compose.yaml has glibc 2.41 (Debian 13), no older than the development VM (2.41) and the hosted
/// runners (Ubuntu 24.04, 2.39). A host with a newer one fails the first command with `GLIBC_… not found`.
const BASE: &str = "postgres:18";

/// Where the release image has its binary and its entry point (Dockerfile).
const BINARY: &str = "/usr/local/bin/bigbrotr";

/// Where the `cli` of the test finds the seed list, beside the configuration file.
const SEEDS: &str = "/etc/bigbrotr/seeds.txt";

/// The block of the release compose.yaml in docs/spec/deploy.md#compose-yaml.
fn spec_compose() -> String {
    let text = read("docs/spec/deploy.md");
    let start = text
        .find("```yaml\n# compose.yaml ·")
        .expect("docs/spec/deploy.md has the block of the release compose.yaml")
        + "```yaml\n".len();
    let end = start + text[start..].find("\n```").unwrap() + 1;
    text[start..end].to_owned()
}

/// The `cli` service of the spec as Compose resolves it for the install folder `dir`, run as the uid and gid of this
/// process: the owner of the secret files that the test writes, as `init` makes it (docs/spec/deploy.md#secrets).
fn spec_cli(dir: &Path) -> Value {
    let file = dir.with_extension("yaml");
    std::fs::write(&file, spec_compose()).unwrap();
    let me = std::fs::metadata("/proc/self").unwrap();
    let mut cmd = Command::new("docker");
    cmd.args(["compose", "-f"])
        .arg(&file)
        .arg("--project-directory")
        .arg(dir)
        .args(["--profile", "cli", "config", "--format", "json"])
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("COMPOSE_PROFILES")
        .env("BIGBROTR_UID", me.uid().to_string())
        .env("BIGBROTR_GID", me.gid().to_string())
        .env("BIGBROTR_DATA", "./data");
    // The limits of the roles: Compose interpolates every service, and the cli has none.
    for service in [
        "CLICKHOUSE",
        "POSTGRES",
        "COLLECT",
        "CENSUS",
        "MAINTAIN",
        "SERVE",
    ] {
        cmd.env(format!("BIGBROTR_MEM_{service}"), "1");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "docker compose config of the spec: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    doc["services"]["cli"].clone()
}

/// The `cli` service of the spec with the binary of this build, on the engines of compose.yaml.
pub(super) fn test_cli(dir: &Path) -> Value {
    let mut cli = spec_cli(dir);
    // The binary of this build over the entry point of the release image.
    cli["image"] = json!(BASE);
    cli["entrypoint"] = json!([BINARY]);
    cli["volumes"].as_array_mut().unwrap().push(json!({
        "type": "bind", "source": env!("CARGO_BIN_EXE_bigbrotr"), "target": BINARY, "read_only": true
    }));
    // The engines of compose.yaml with the user of its URLs: this binary takes the password from the URL.
    let env = cli["environment"].as_object_mut().unwrap();
    env.insert(
        "BIGBROTR_CLICKHOUSE_URL".into(),
        json!("http://bigbrotr:bigbrotr@clickhouse:8123/bigbrotr"),
    );
    env.insert(
        "BIGBROTR_POSTGRES_URL".into(),
        json!("postgres://bigbrotr:bigbrotr@postgres:5432/bigbrotr"),
    );
    // The seed list that the check of bigbrotr.toml reads (docs/spec/census.md#seeds). The release binary ships one;
    // this build has none, so the cli gets the list of the tracer file, as collect of compose.yaml does. A command that
    // needs disk_free_min refuses a file that did not pass its check.
    env.insert("BIGBROTR_SEEDS".into(), json!(SEEDS));
    cli["volumes"].as_array_mut().unwrap().push(json!({
        "type": "bind", "source": root().join("config/tracer-seeds.txt"), "target": SEEDS, "read_only": true
    }));
    cli
}

/// The wrapper `bigbrotr` and the `.env` that names the Compose files of `project`, in the install folder `dir`.
pub(super) fn write_wrapper(project: &Project, dir: &Path) {
    let wrapper = dir.join("bigbrotr");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\nexec docker compose run --rm cli \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join(".env"),
        format!(
            "COMPOSE_PROJECT_NAME={}\nCOMPOSE_FILE={}:{}\n",
            project.name,
            root().join("compose.yaml").display(),
            project.overrides.display()
        ),
    )
    .unwrap();
}

/// A new password of 32 hex characters.
pub(super) fn password() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(1),
        RandomState::new().hash_one(2)
    )
}

/// Writes `text` as the secret file `name` of `dir` under the file rules of docs/spec/security.md#secrets: owned by
/// this uid, mode 0600.
pub(super) fn secret(dir: &Path, name: &str, text: &str) -> PathBuf {
    let file = dir.join("secrets").join(name);
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    file
}

/// `./bigbrotr <args>` in the install folder `dir`: the wrapper of `init` (docs/spec/cli.md, one line), which finds the
/// project and its files in the `.env` of the folder, as in an installation.
pub(super) fn bb(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("./bigbrotr");
    cmd.args(args)
        .current_dir(dir)
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("COMPOSE_PROFILES");
    cmd
}

/// The exit code and the text (stdout, then stderr) of a run.
pub(super) fn ended(out: &Output) -> (Option<i32>, String) {
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The answer of ClickHouse to `sql` as `user` with `password`, run in its container; `Err` holds the error text.
fn as_user(project: &Project, user: &str, password: &str, sql: &str) -> Result<String, String> {
    let out = project.exec(&[
        "clickhouse",
        "clickhouse-client",
        "--user",
        user,
        "--password",
        password,
        "-q",
        sql,
    ]);
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

/// The files under the backup target, as the shell of the S3 server of the test lists them.
fn target_files(project: &Project) -> String {
    let out = project.exec(&[
        "s3",
        "sh",
        "-c",
        &format!("echo 'fs.tree /buckets/{BUCKET}/install' | weed shell"),
    ]);
    assert!(out.status.success(), "{:?}", ended(&out));
    String::from_utf8(out.stdout).unwrap()
}

/// The password of each SQL user of the user step: the one line of its file in the install folder `dir`.
fn passwords(dir: &Path) -> Vec<(&'static str, String)> {
    USERS
        .iter()
        .map(|user| {
            let text = std::fs::read_to_string(dir.join(format!("secrets/ch_{user}"))).unwrap();
            (*user, text.trim_end_matches('\n').to_owned())
        })
        .collect()
}

/// The users of `passwords` that log in with the password of their file.
fn logged_in(project: &Project, passwords: &[(&str, String)]) -> Vec<String> {
    passwords
        .iter()
        .filter(|(user, password)| as_user(project, user, password, "SELECT 1").is_ok())
        .map(|(user, _)| (*user).to_owned())
        .collect()
}

// Property: in an install folder whose `cli` service is the one of docs/spec/deploy.md#compose-yaml, after a backup and
// new empty engines with new passwords in secrets/, `./bigbrotr restore <id> --confirm=<id>` passes its user step:
// `collect`, `census` and `reader` (USERS) each log in with the password of its file and not with the one the
// migration files give, and each has its own grants (census and reader read the restored row and may not insert,
// collect reads it). Hostile: with `ch_census` missing, and then with `ch_reader` unreadable, restore exits 2, names the
// file by its path in the `cli` container, and sets no password; `backup run` with `bigbrotr.toml` missing, and then
// unreadable, exits 2 (it has no `disk_free_min`) and leaves the target empty. Race: two restores at once in the
// folder, after the two failed ones, and beside them a `backup run` whose `-c` names no file; one restore ends 0, the
// other is refused (the job lock, then the record it restored), the backup is refused and the target keeps exactly
// the files of the one backup. Restricted: the `cli` runs with the user, the read-only root and the dropped
// capabilities of the spec, as the uid that owns the files: it reads them through its mount of the folder and writes
// `bigbrotr.toml.restored` there, owned by that uid. After the drop of the project, no container or network of it is
// left. Sources of truth: the login and the grants of
// ClickHouse, USERS of the user step, the files the test writes, the exit codes of docs/spec/cli.md#exit-codes, the
// reason that docs/spec/deploy.md#backup names for a backup run without disk_free_min, the files that the S3 server
// lists under the target, and the containers and networks that Docker lists.
#[test]
fn restore_sets_each_user_from_its_file() {
    let project = Project::new("services: {}\n");
    let dir = project.overrides.with_file_name("install");
    std::fs::create_dir_all(dir.join("secrets")).unwrap();
    for user in USERS {
        secret(&dir, &format!("ch_{user}"), &format!("{}\n", password()));
    }
    let credentials = secret(&dir, "backup_credentials", &format!("{KEY} {SECRET}\n"));
    // The file that backup run copies into the backup and restore writes back as bigbrotr.toml.restored.
    let toml = read("config/tracer.toml");
    std::fs::write(dir.join("bigbrotr.toml"), &toml).unwrap();

    let mut cli = test_cli(&dir);
    cli["environment"]["BIGBROTR_BACKUP_URL"] =
        json!(format!("s3://{BUCKET}/install?endpoint=http://s3:18333"));
    // The S3 key, a Compose secret as deploy/compose.yaml gives it for an s3:// target (config env, #559).
    match cli.get_mut("secrets").and_then(Value::as_array_mut) {
        Some(list) => list.push(json!("backup_credentials")),
        None => cli["secrets"] = json!(["backup_credentials"]),
    }
    // The data of each engine on a tmpfs, so a new container is an empty engine; the S3 server on the Compose network,
    // so it keeps its data and its address while the engines are made again. Nothing is published. The ClickHouse tmpfs
    // has a size of its own: by default a tmpfs is half the RAM of the host (8 GB on a hosted runner of 16 GB), and
    // backup run restores a piece only above the history guard of the default disk_free_min, 10 GB × 5/3 (#1834). A size
    // is a limit, not memory that the tmpfs takes.
    project.set_overrides(&format!(
        "services:
  clickhouse: {{ports: !override [], volumes: !override [], tmpfs: [/var/lib/clickhouse:size=64g]}}
  postgres: {{ports: !override [], volumes: !override [], tmpfs: [/var/lib/postgresql]}}
  s3: {{network_mode: !reset null}}
  cli: {cli}
secrets:
  backup_credentials: {{file: {}}}
",
        credentials.display()
    ));
    write_wrapper(&project, &dir);

    project.up(&["clickhouse", "postgres", "s3"]);
    let bucket = project.exec(&[
        "s3",
        "sh",
        "-c",
        &format!("echo 's3.bucket.create -name {BUCKET}' | weed shell"),
    ]);
    assert!(bucket.status.success(), "{:?}", ended(&bucket));
    // SeaweedFS answers its health URL before it grants an object write (8 s after a start, measured in #1537): a PUT
    // that waits for its answer returns when the server takes writes, so the BACKUP that follows is not the first.
    let ready = format!(
        "INSERT INTO FUNCTION s3('http://s3:18333/{BUCKET}/ready', '{KEY}', '{SECRET}', 'RawBLOB', 'raw String') \
         SELECT 'ready' SETTINGS s3_truncate_on_insert = 1, s3_request_timeout_ms = 30000"
    );
    assert!(
        (0..4).any(|_| as_user(&project, "bigbrotr", "bigbrotr", &ready).is_ok()),
        "the S3 server of the test takes no object write"
    );

    // The old host: the schema and its users through the cli, one row of the record, a backup.
    let (code, text) = ended(&bb(&dir, &["migrate"]).output().unwrap());
    assert_eq!(code, Some(0), "migrate in the cli: {text}");
    project.query(
        "INSERT INTO bigbrotr.config_log (at, config_hash, provenance, levels) \
         VALUES (now64(3) - 86400 * 400, '', 'all', '{}')",
    );

    // Hostile: backup run with no configuration that it can read. A file that is missing in the folder (Docker then
    // makes the source of the mount, an empty folder), then a file of mode 000: each is refused, and the target stays
    // empty.
    let config = dir.join("bigbrotr.toml");
    let backup = |global: &[&str]| bb(&dir, &[global, &["backup", "run", "--json"]].concat());
    let refused = |case: &str, (code, text): (Option<i32>, String)| {
        assert_eq!(code, Some(2), "backup run with {case}: {text}");
        assert!(
            text.contains(
                "backup run needs disk_free_min of [resources], and the configuration file was not read or did not \
                 pass its check; nothing was written"
            ),
            "backup run with {case}: {text}"
        );
    };
    std::fs::remove_file(&config).unwrap();
    let out = backup(&[]).output().unwrap();
    std::fs::remove_dir(&config)
        .expect("Docker made the missing source of the mount, an empty folder");
    std::fs::write(&config, &toml).unwrap();
    refused("bigbrotr.toml missing", ended(&out));
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = backup(&[]).output().unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    refused("bigbrotr.toml unreadable", ended(&out));
    assert_eq!(
        target_files(&project),
        "0 directories, 0 files\n",
        "a refused backup wrote to the target"
    );

    let out = backup(&[]).output().unwrap();
    let (code, text) = ended(&out);
    assert_eq!(code, Some(0), "backup run in the cli: {text}");
    let files = target_files(&project);
    assert!(files.contains("BACKUP.json"), "{files}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = doc["id"]
        .as_str()
        .expect("bigbrotr.backup.run/1 has an id")
        .to_owned();
    let confirm = format!("--confirm={id}");
    let restore = || bb(&dir, &["restore", &id, &confirm]);

    // The new host: empty engines, new passwords in secrets/.
    let made = project.compose(&["rm", "--stop", "--force", "clickhouse", "postgres"]);
    assert!(made.status.success(), "{:?}", ended(&made));
    project.up(&["clickhouse", "postgres"]);
    assert_eq!(
        project.query(&format!(
            "SELECT count() FROM system.users WHERE name IN ('{}')",
            USERS.join("', '")
        )),
        "0\n",
        "the new engines have a user of the old host"
    );
    for user in USERS {
        secret(&dir, &format!("ch_{user}"), &format!("{}\n", password()));
    }

    // Hostile: a missing file, then one of mode 0000. The step reads every file before its first change.
    let census = dir.join("secrets/ch_census");
    let kept = std::fs::read_to_string(&census).unwrap();
    std::fs::remove_file(&census).unwrap();
    let (code, text) = ended(&restore().output().unwrap());
    assert_eq!(code, Some(2), "restore with ch_census missing: {text}");
    assert!(
        text.contains("secret file /work/secrets/ch_census: missing"),
        "{text}"
    );
    secret(&dir, "ch_census", &kept);
    let reader = dir.join("secrets/ch_reader");
    std::fs::set_permissions(&reader, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (code, text) = ended(&restore().output().unwrap());
    std::fs::set_permissions(&reader, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(code, Some(2), "restore with ch_reader of mode 0000: {text}");
    assert!(
        text.contains("secret file /work/secrets/ch_reader: mode 0000: "),
        "{text}"
    );
    let passwords = passwords(&dir);
    assert_eq!(
        logged_in(&project, &passwords),
        Vec::<String>::new(),
        "a failed user step set a password"
    );

    // Race: two restores at once, and beside them a backup run whose -c names no file. One restore restores; the
    // other waits for the job lock, then finds the restored record, or gives up on the lock while the first still
    // runs. The backup is refused as above, and the target keeps its files.
    let spawn = |mut cmd: Command| {
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (first, second) = (spawn(restore()), spawn(restore()));
    let no_file = spawn(backup(&["-c", "/work/no-such.toml"]));
    let ends = [first, second].map(|child| ended(&child.wait_with_output().unwrap()));
    refused(
        "a -c that names no file, beside a restore",
        ended(&no_file.wait_with_output().unwrap()),
    );
    assert_eq!(
        target_files(&project),
        files,
        "a refused backup or a restore changed the target"
    );
    let (won, lost): (Vec<_>, Vec<_>) = ends.iter().partition(|(code, _)| *code == Some(0));
    assert!(
        won.len() == 1
            && lost.iter().all(|(_, text)| {
                text.contains("clickhouse database bigbrotr is not empty")
                    || text.contains("the backup target is busy")
            }),
        "two restores at once: one restores, the other is refused: {ends:?}"
    );

    assert_eq!(
        logged_in(&project, &passwords),
        USERS.map(str::to_owned),
        "each SQL user logs in with the password of its file"
    );
    for user in USERS {
        assert!(
            as_user(&project, user, "bigbrotr", "SELECT 1").is_err(),
            "{user} logs in with the password of the migration files"
        );
    }
    // Restricted: the grants of each user hold on the restored record.
    for (user, password) in &passwords {
        assert_eq!(
            as_user(
                &project,
                user,
                password,
                "SELECT count() FROM bigbrotr.config_log"
            ),
            Ok("1\n".to_owned()),
            "{user} reads the restored row"
        );
    }
    for (user, password) in passwords.iter().filter(|(u, _)| *u != "collect") {
        let insert = as_user(
            &project,
            user,
            password,
            "INSERT INTO bigbrotr.config_log (at, config_hash, provenance, levels) \
             VALUES (now64(3), '', 'all', '{}')",
        );
        assert!(
            insert.as_ref().is_err_and(|e| e.contains("ACCESS_DENIED")),
            "{user} inserts into the record: {insert:?}"
        );
    }
    let restored = dir.join("bigbrotr.toml.restored");
    assert_eq!(
        std::fs::read_to_string(&restored).unwrap(),
        toml,
        "the cli writes the restored bigbrotr.toml into the install folder"
    );
    assert_eq!(
        std::fs::metadata(&restored).unwrap().uid(),
        std::fs::metadata("/proc/self").unwrap().uid(),
        "the cli runs as the owner of the install folder"
    );

    // The drop of the project removes what the test started, also the S3 server of the profile `test` and the network.
    let filter = format!("label=com.docker.compose.project={}", project.name);
    drop(project);
    for kind in ["container", "network"] {
        let out = Command::new("docker")
            .args([kind, "ls", "--quiet", "--filter", &filter])
            .args((kind == "container").then_some("--all"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "a {kind} of the project is left"
        );
    }
}
