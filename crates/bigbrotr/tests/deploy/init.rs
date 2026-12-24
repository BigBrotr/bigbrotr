//! `bigbrotr init` in a container as the install page runs it, and the wrapper that it writes, on real containers
//! (docs/spec/cli.md#init, docs/spec/deploy.md#static-binary). The release compose.yaml is
//! mounted where the image of the release holds it.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

use super::Removed;
use super::generated::{BASE, BIN, SEEDS, mounts, this_build};
use super::stack::release_compose;

/// `docker run … init FLAGS --json` in the folder `dir` of the host: the exit code and the document.
fn init(dir: &Path, flags: &[&str]) -> (i32, Value) {
    let own = fs::metadata(dir).unwrap();
    let release = dir.with_file_name("release.yaml");
    fs::write(&release, release_compose()).unwrap();
    let mut run = Command::new("docker");
    run.args(["run", "--rm", "--network", "none", "-w", "/work", "--user"])
        .arg(format!("{}:{}", own.uid(), own.gid()))
        .args([
            "-e",
            &format!("BIGBROTR_SEEDS={SEEDS}"),
            "--entrypoint",
            BIN,
            "-v",
        ])
        .arg(format!("{}:/work", dir.display()))
        .arg("-v")
        .arg(format!(
            "{}:/usr/share/bigbrotr/compose.yaml:ro",
            release.display()
        ));
    for mount in mounts() {
        run.args(["-v", &mount]);
    }
    let out = run
        .arg(BASE)
        .args(["--json", "init"])
        .args(flags)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let doc = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap(), doc)
}

/// Takes the project of the folder down when it goes.
struct Project(PathBuf, String);

impl Project {
    /// `program ARGS` with the working folder `at`.
    fn run(&self, program: &Path, args: &[&str], at: &Path) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(at)
            .env_clear()
            .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
            .env("COMPOSE_PROJECT_NAME", &self.1)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let down = [
            "compose",
            "--profile",
            "*",
            "down",
            "-v",
            "--remove-orphans",
        ];
        self.run(Path::new("docker"), &down, &self.0);
    }
}

/// Property: in the container of the install command `init` writes a folder that belongs to its user, with the
/// `compose.yaml` of the release, the name of the folder on the host as the instance, and the target of `--backup`,
/// which is not mounted and gets its command; a second run changes nothing and exits 2, and without `--yes` a run with
/// no terminal writes nothing. The wrapper then prints the answer of the binary and nothing else, with its exit code:
/// from `/` by its path, through a link in another folder, and into a pipe of a shell. Source of truth: the files on
/// the host, the same command of the binary with no container and with the address of an engine, the version line of
/// docs/spec/cli.md, docs/spec/deploy.md#static-binary.
#[test]
fn wrapper_from_any_folder() {
    let name = fresh_name();
    let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let _removed = Removed(at.clone());
    let dir = at.join("my relays");
    fs::create_dir_all(&dir).unwrap();
    let (code, doc) = init(&dir, &[]);
    assert_eq!(
        (code, &doc["fix"]),
        (2, &json!(["bigbrotr init --yes"])),
        "{doc}"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

    fs::write(dir.join("compose.override.yaml"), this_build()).unwrap();
    let project = Project(dir.clone(), name);
    let backups = at.join("backups");
    let url = format!("file://{}", backups.display());
    let flags = [
        "--yes",
        "--force",
        "--relay",
        "wss://relay.example.com",
        "--backup",
        &url,
    ];
    let (code, doc) = init(&dir, &flags);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["not_mounted"], json!([backups.to_str().unwrap()]));
    assert!(doc["data"]["free_bytes"].as_u64().unwrap() > 0, "{doc}");
    assert_eq!(
        fs::read_to_string(dir.join("compose.yaml")).unwrap(),
        release_compose()
    );
    let env = fs::read_to_string(dir.join(".env")).unwrap();
    assert!(env.contains("\nBIGBROTR_INSTANCE='my relays' "), "{env}");
    assert!(
        env.contains(&format!("\nBIGBROTR_BACKUP_URL={url}\n")),
        "{env}"
    );
    let uid = fs::metadata(&dir).unwrap().uid();
    for file in doc["files"].as_array().unwrap() {
        let file = dir.join(file.as_str().unwrap());
        assert_eq!(
            fs::metadata(&file).unwrap().uid(),
            uid,
            "{}",
            file.display()
        );
    }
    let (code, again) = init(&dir, &flags);
    assert_eq!(code, 2, "{again}");
    assert!(
        again["title"]
            .as_str()
            .unwrap()
            .starts_with("found compose.yaml, bigbrotr.toml, .env")
    );
    assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), env);

    // The first command of the summary, without sudo: this user makes folders of its own.
    let next: Vec<&str> = doc["next"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    let [make, "docker compose up -d", "./bigbrotr status"] = next[..] else {
        panic!("{next:?}")
    };
    let made = Command::new("sh")
        .args(["-c", make.strip_prefix("sudo ").unwrap()])
        .status()
        .unwrap();
    assert!(made.success() && backups.is_dir(), "{make}");

    let wrapper = dir.join("bigbrotr");
    let answer = |out: Output| {
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (
            out.status.code().unwrap(),
            text(out.stdout),
            text(out.stderr),
        )
    };
    // The service has the address of an engine, so the line of its binary names the schema.
    let binary = answer(
        Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .arg("--version")
            .env_clear()
            .env("BIGBROTR_CLICKHOUSE_URL", "http://clickhouse:8123/bigbrotr")
            .output()
            .unwrap(),
    );
    assert!(
        binary.0 == 0 && binary.1.contains(" · schema ch "),
        "{binary:?}"
    );
    assert_eq!(
        answer(project.run(&wrapper, &["--version"], Path::new("/"))),
        binary
    );
    let link = at.join("bin");
    fs::create_dir(&link).unwrap();
    let link = link.join("bb");
    symlink(&wrapper, &link).unwrap();
    assert_eq!(answer(project.run(&link, &["--version"], &at)), binary);
    let pipe = ["-c", "\"$0\" --version | cat", link.to_str().unwrap()];
    assert_eq!(
        answer(project.run(Path::new("sh"), &pipe, Path::new("/"))),
        binary
    );

    let check = answer(project.run(&wrapper, &["config", "check", "--json"], Path::new("/")));
    let doc: Value = serde_json::from_str(&check.1).unwrap();
    assert_eq!(
        (check.0, doc["files"]["generated_current"].as_bool()),
        (0, Some(true)),
        "{doc}"
    );
    let (code, _, error) = answer(project.run(&wrapper, &["no-command"], Path::new("/")));
    assert!(code == 2 && error.contains("no-command"), "{code} {error}");
}
