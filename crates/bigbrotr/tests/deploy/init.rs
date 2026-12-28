//! `bigbrotr init` in a container as the install page runs it, and the wrapper that it writes, on real containers
//! (docs/spec/cli.md#init, docs/spec/deploy.md#static-binary). The release compose.yaml is
//! mounted where the image of the release holds it.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

use super::generated::{BASE, BIN, SEEDS, mounts, this_build};
use super::stack::release_compose;
use super::{Removed, cores, read};

/// `docker run … init FLAGS --json` in the folder `dir` of the host: the exit code and the document.
fn init(dir: &Path, flags: &[&str]) -> (i32, Value) {
    let [binary, seeds] = mounts();
    init_with(dir, flags, [binary, seeds])
}

/// `init` with `mounts`: the binary and the seed list.
fn init_with(dir: &Path, flags: &[&str], mounts: [String; 2]) -> (i32, Value) {
    let own = fs::metadata(dir).unwrap();
    let release = dir.with_file_name("release.yaml");
    fs::write(&release, release_compose()).unwrap();
    let mut run = Command::new("docker");
    run.args([
        "run",
        "--rm",
        "--network",
        "none",
        "-w",
        "/run/bigbrotr",
        "--user",
    ])
    .arg(format!("{}:{}", own.uid(), own.gid()))
    // As the services: the generated files follow the cores.
    .args(["--cpuset-cpus", &cores()])
    .args([
        "-e",
        &format!("BIGBROTR_SEEDS={SEEDS}"),
        "--entrypoint",
        BIN,
        "-v",
    ])
    .arg(format!("{}:/run/bigbrotr", dir.display()))
    .arg("-v")
    .arg(format!(
        "{}:/usr/share/bigbrotr/compose.yaml:ro",
        release.display()
    ));
    for mount in mounts {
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

/// Property: the command takes the relays of `seeds:N` from the lines of the seed list that its file reaches, and its
/// answer says how many there are and which key brings the others. Source of truth: the list here.
#[test]
fn seeds_on_the_networks_of_the_file() {
    let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let _removed = Removed(at.clone());
    let dir = at.join("relays");
    fs::create_dir_all(&dir).unwrap();
    let onion = format!("ws://{}.onion", "a".repeat(56));
    let list = read("config/tracer-seeds.txt");
    let first = list.lines().find(|l| l.starts_with("wss://")).unwrap();
    let first = first.split_whitespace().next().unwrap();
    let list = format!("{list}{onion}  # 0.2 1.1\nwss://b.example.com  # 0.3 1.2\n");
    let seeds = at.join("seeds.txt");
    fs::write(&seeds, list).unwrap();
    let [binary, _] = mounts();
    let flags = ["--yes", "--force", "--relays", "seeds:3"];
    let mounts = [binary, format!("{}:{SEEDS}:ro", seeds.display())];
    let (code, doc) = init_with(&dir, &flags, mounts);
    assert_eq!(
        (code, &doc["answers"]["relays"]),
        (0, &json!("seeds:2")),
        "{doc}"
    );
    let file = fs::read_to_string(dir.join("bigbrotr.toml")).unwrap();
    let relays = format!("\n  \"{first}\",\n  \"wss://b.example.com\",\n]\n");
    assert!(file.contains(&relays), "{file}");
    let warnings = doc["warnings"].as_array().unwrap();
    let says = "The file has 2 relays, not 3: the seed list has no more on clearnet. On tor it has 1: to read them, add \
                \"tor\" to networks in [collect] and their URLs to relays.";
    let is_said = |w: &Value| w.as_str() == Some(says);
    assert!(warnings.iter().any(is_said), "{warnings:?}");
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
    let [
        make,
        "docker compose up -d",
        "./bigbrotr status",
        "./bigbrotr open",
    ] = next[..]
    else {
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

/// A container of its own whose `/run/bigbrotr` is an install folder in the making, on none of the disks of the host.
struct Machine(String);

impl Machine {
    /// With the binary, its seed list and the `compose.yaml` of the release, and with root as its user.
    fn new(name: &str, at: &Path, flags: &[&str]) -> Machine {
        let release = at.join("release.yaml");
        fs::write(&release, release_compose()).unwrap();
        let mut run = Command::new("docker");
        run.args([
            "run",
            "-d",
            "--rm",
            "--network",
            "none",
            "--user",
            "0:0",
            "-w",
            "/run/bigbrotr",
            "--name",
            name,
        ])
        .args(flags)
        .args(["-e", "BIGBROTR_SECRETS_DIR=/run/bigbrotr/secrets"])
        .args(["-e", &format!("BIGBROTR_SEEDS={SEEDS}"), "-v"])
        .arg(format!(
            "{}:/usr/share/bigbrotr/compose.yaml:ro",
            release.display()
        ));
        for mount in mounts() {
            run.args(["-v", &mount]);
        }
        let out = run
            .args(["--entrypoint", "sleep", BASE, "600"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Machine(name.to_owned())
    }

    /// The exit code of `command` as `user`, and its stdout and stderr.
    fn run(&self, user: &str, command: &[&str]) -> (i32, String) {
        let out = Command::new("docker")
            .args(["exec", "--user", user, &self.0])
            .args(command)
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.code().unwrap(), String::from_utf8(text).unwrap())
    }

    #[track_caller]
    fn done(&self, user: &str, command: &[&str]) -> String {
        let (code, text) = self.run(user, command);
        assert_eq!(code, 0, "{command:?}: {text}");
        text
    }

    /// `owner mode path` of each path of `/run/bigbrotr`, by its path.
    fn paths(&self) -> Vec<(String, String, String)> {
        let text = self.done(
            "0:0",
            &["find", "/run/bigbrotr", "-printf", "%U:%G %m %P\n"],
        );
        let mut paths: Vec<_> = text
            .lines()
            .map(|line| {
                let mut words = line.splitn(3, ' ').map(str::to_owned);
                let [owner, mode, path] = [(); 3].map(|()| words.next().unwrap());
                (path, owner, mode)
            })
            .collect();
        paths.sort();
        paths
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

const UPGRADE: [&str; 5] = [BIN, "upgrade", "--from", "/srv/next", "--confirm=1.0.0"];

/// Puts the files of a newer release into `/srv/next`.
fn next_release(machine: &Machine) {
    let make = "mkdir /srv/next && cd /srv/next && echo '# compose.yaml · BigBrotr 1.0.0 · of a test' > compose.yaml \
                && sha256sum compose.yaml > SHA256SUMS";
    machine.done("0:0", &["sh", "-c", make]);
}

/// Property: after the short line root types the printed lines in their order, in the folder above the installation: they
/// give the install folder to the user of the services and no other one, also when the `cd` is left out. Source of truth:
/// the owners of the two folders in the container.
#[test]
fn root_types_the_printed_lines() {
    let name = fresh_name();
    let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let _removed = Removed(at.clone());
    fs::create_dir_all(&at).unwrap();
    let machine = Machine::new(&name, &at, &["-e", "BIGBROTR_FOLDER=/run/bigbrotr"]);
    let init = [
        BIN,
        "init",
        "--json",
        "--yes",
        "--force",
        "--relay",
        "wss://relay.example.com",
    ];
    let out = Command::new("docker")
        .args(["exec", &machine.0])
        .args(init)
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let next: Vec<&str> = doc["next"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    let start = next
        .iter()
        .position(|c| *c == "docker compose up -d")
        .unwrap();
    assert_eq!(next[0], "cd /run/bigbrotr", "{next:?}");
    for typed in [&next[..start], &next[1..start]] {
        machine.done("0:0", &["chown", "0:0", "/root", "/run/bigbrotr"]);
        let lines = format!("cd /root\n{}", typed.join("\n"));
        machine.done("0:0", &["sh", "-c", &lines]);
        let owners = ["stat", "-c", "%n %u:%g", "/root", "/run/bigbrotr"];
        assert_eq!(
            machine.done("0:0", &owners),
            "/root 0:0\n/run/bigbrotr 65532:65532\n",
            "{typed:?}"
        );
    }
}

/// Property: `init` as root makes an installation of the user of the image: every folder and file that it made
/// belongs to uid 65532, the secrets with mode 0600, a file that was there and the folder itself keep their owner,
/// every service runs as that uid, and the screen says it. As root `config env`, `key new`, `init --secrets` and
/// `upgrade` then write files of that uid too, the old key and the old `compose.yaml` among them; that uid reads
/// all of it, and writes there after the printed `chown`. Any other uid is refused as before. Where the owner
/// cannot be changed `init` ends with an error and leaves the folder empty. Source of truth: `USER` of the
/// Dockerfile, `find` in the container, and `docker compose config`.
#[test]
fn as_root() {
    const IMAGE: &str = "65532:65532";
    let dockerfile = fs::read_to_string(super::root().join("Dockerfile")).unwrap();
    assert!(dockerfile.contains(&format!("\nUSER {IMAGE}\n")));
    let name = fresh_name();
    let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let _removed = Removed(at.clone());
    fs::create_dir_all(&at).unwrap();
    let machine = Machine::new(&name, &at, &[]);
    machine.done("0:0", &["touch", "/run/bigbrotr/mine"]);
    let init = [
        BIN,
        "init",
        "--yes",
        "--force",
        "--relay",
        "wss://relay.example.com/7f3a9c51d2e84b06a1c5f09e3d7b2846",
    ];
    let said = machine.done("0:0", &init);
    for line in [
        "note\tinit ran as root: what it made belongs to uid 65532, the user of the services\n",
        &format!("chown {IMAGE} .\n"),
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }

    let all_given = || {
        let paths = machine.paths();
        for (path, owner, mode) in &paths {
            let is_mine = path.is_empty() || path == "mine";
            assert_eq!(owner, if is_mine { "0:0" } else { IMAGE }, "{path}");
            let is_secret = path.starts_with("secrets/")
                || path == "bigbrotr.toml"
                || path.ends_with("users.xml");
            assert!(!is_secret || mode == "600", "{path}: {mode}");
            assert!(!path.contains(".new"), "{path}");
        }
        paths.into_iter().map(|(path, ..)| path).collect::<Vec<_>>()
    };
    let paths = all_given();
    for path in [
        "secrets/ch_admin",
        "secrets/identity_key",
        "data/clickhouse",
        "data/postgres",
        ".env",
        "deploy/compose.yaml",
    ] {
        assert!(paths.iter().any(|p| p == path), "{path}: {paths:?}");
    }

    let copy = at.join("copy");
    let copied = Command::new("docker")
        .args([
            "cp",
            &format!("{name}:/run/bigbrotr"),
            copy.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let config = Command::new("docker")
        .args(["compose", "--profile", "*", "config", "--format", "json"])
        .current_dir(&copy)
        .env("COMPOSE_PROJECT_NAME", &name)
        .output()
        .unwrap();
    let config: Value = serde_json::from_slice(&config.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&config.stderr)));
    for service in [
        "clickhouse",
        "postgres",
        "migrate",
        "collect",
        "census",
        "maintain",
        "serve",
        "reader",
        "proxy",
        "cli",
    ] {
        assert_eq!(config["services"][service]["user"], IMAGE, "{service}");
    }

    // The commands that write into the folder, as root.
    machine.done("0:0", &["sh", "-c", "echo '# mine' >> .env"]);
    let made = [
        "secrets/ch_reader_public",
        "secrets/pg_reader",
        "secrets/serve_cookie_key",
    ];
    machine.done("0:0", &[&["rm"][..], &made].concat());
    let env = [BIN, "-c", "bigbrotr.toml", "config", "env"];
    assert!(machine.done("0:0", &env).contains("wrote\t.env\n"));
    let paths = all_given();
    for path in made {
        assert!(paths.iter().any(|p| p == path), "{path}: {paths:?}");
    }
    machine.done(
        "0:0",
        &[
            BIN,
            "-c",
            "bigbrotr.toml",
            "key",
            "new",
            "identity",
            "--confirm",
            "identity",
        ],
    );
    machine.done("0:0", &[BIN, "key", "show"]);
    // The other key files: `config env` reads the one that a value needs, and compares it with the rest.
    for key in ["probe", "nip85"] {
        machine.done("0:0", &[BIN, "-c", "bigbrotr.toml", "key", "new", key]);
    }
    let probe = "sed -i 's/^# write_probe = false/write_probe = true/' bigbrotr.toml && grep '^write_probe' bigbrotr.toml";
    machine.done("0:0", &["sh", "-c", probe]);
    machine.done("0:0", &env);
    let shown = machine.done("0:0", &[BIN, "-c", "bigbrotr.toml", "key", "show"]);
    for path in ["secrets/probe_key", "secrets/nip85_key"] {
        assert!(shown.contains(path), "{path}: {shown}");
    }
    machine.done("0:0", &["rm", "secrets/ch_reader"]);
    machine.done("0:0", &[BIN, "init", "--secrets"]);
    let paths = all_given();
    assert!(
        paths
            .iter()
            .any(|p| p.starts_with("secrets/identity_key.old-")),
        "{paths:?}"
    );
    assert!(paths.iter().any(|p| p == "secrets/ch_reader"), "{paths:?}");
    next_release(&machine);
    machine.done("0:0", &UPGRADE);
    let paths = all_given();
    let kept = concat!("compose.yaml.", env!("CARGO_PKG_VERSION"));
    assert!(paths.iter().any(|p| p == kept), "{paths:?}");

    // The user of the services.
    machine.done(IMAGE, &[BIN, "-c", "bigbrotr.toml", "config", "check"]);
    machine.done("0:0", &["sh", "-c", "echo '# mine too' >> .env"]);
    let before = machine.paths();
    let (code, said) = machine.run(IMAGE, &env);
    assert!(
        code == 1 && said.contains(&format!("sudo chown {IMAGE} .\n")),
        "{code}: {said}"
    );
    let (code, said) = machine.run("1000:1000", &env);
    assert_eq!(code, 2, "{said}");
    assert_eq!(machine.paths(), before);
    machine.done("0:0", &["chown", IMAGE, "."]);
    assert!(machine.done(IMAGE, &env).contains("wrote\t.env\n"));

    let name = format!("{name}-kept");
    let machine = Machine::new(&name, &at, &["--cap-drop", "CHOWN"]);
    let (code, said) = machine.run("0:0", &init);
    assert!(
        code == 1 && said.contains("what this run made is taken away again"),
        "{code}: {said}"
    );
    assert_eq!(machine.paths().len(), 1, "{:?}", machine.paths());
}

/// Property: whatever the user of the installation puts in place of a folder or a file of it, a command of root
/// goes through no symbolic link: it names the link, ends with an error, and makes, changes and gives away nothing,
/// in the install folder and in the folder of root that the link names. One case for each kind of path that root
/// writes: the data folder and one of its folders, the folder of your own rules, the backup folder, `deploy` and
/// one of its folders, `.env`, `secrets` for each command that writes it, and `compose.yaml`, of which `upgrade`
/// keeps a copy. Source of truth: `find` in the container, before and after.
#[test]
fn root_follows_no_link() {
    const USER: &str = "65532:65532";
    let name = fresh_name();
    let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let _removed = Removed(at.clone());
    fs::create_dir_all(&at).unwrap();
    let machine = Machine::new(&name, &at, &[]);
    let root = |line: &str| machine.done("0:0", &["sh", "-c", line]);
    let user = |line: &str| machine.done(USER, &["sh", "-c", line]);
    let init = [
        BIN,
        "init",
        "--yes",
        "--force",
        "--relay",
        "wss://a.example.com",
    ];
    let env = [BIN, "-c", "bigbrotr.toml", "config", "env"];
    let toml = [BIN, "-c", "bigbrotr.toml", "key"];
    let new = [&toml[..], &["new", "identity", "--confirm", "identity"]].concat();
    let probe = [&toml[..], &["new", "probe"]].concat();
    // Without this file the program is on the host, where each folder has its own name.
    root("mv /.dockerenv /dockerenv && mkdir -m 755 /srv/root");

    root(&format!("chown {USER} ."));
    user("ln -s /srv/root data");
    let (code, said) = machine.run("0:0", &init);
    assert!(
        code != 0 && said.contains("data is a symbolic link"),
        "{said}"
    );
    assert_eq!(machine.paths().len(), 2, "{:?}", machine.paths());
    assert_eq!(root("find /srv/root"), "/srv/root\n");
    user("rm data");

    machine.done("0:0", &init);
    next_release(&machine);
    user(
        "printf 'COMPOSE_PROFILES=observe\\nBIGBROTR_BACKUP_URL=file:///run/bigbrotr/backups/own\\n' >> .env && mkdir backups",
    );
    machine.done("0:0", &env);
    let all = || root("find /run/bigbrotr /srv/root -printf '%p %U %m %i %C@\\n' | sort");
    const ROOT: &str = "/srv/root";
    let secrets = [BIN, "init", "--secrets"];
    let cases: &[(&str, &str, &str, &[&str])] = &[
        ("data", ROOT, "true", &env),
        ("data/clickhouse", ROOT, "true", &env),
        ("local", ROOT, "true", &env),
        ("local/observe", "/srv/root/none", "true", &env),
        ("backups", ROOT, "true", &env),
        ("deploy", ROOT, "true", &env),
        ("deploy/clickhouse/users.d", ROOT, "true", &env),
        (".env", "/srv/root/env", "cp -p old /srv/root/env", &env),
        ("secrets", ROOT, "true", &secrets),
        ("secrets", ROOT, "cp -p old/* /srv/root/", &new),
        ("secrets", ROOT, "cp -p old/* /srv/root/", &probe),
        (
            "compose.yaml",
            "/srv/root/own",
            "umask 77; echo of root > /srv/root/own",
            &UPGRADE,
        ),
    ];
    for (path, target, first, command) in cases {
        user(&format!("mv {path} old && ln -s {target} {path}"));
        root(first);
        let before = all();
        let (code, said) = machine.run("0:0", command);
        assert!(
            code != 0 && said.contains(&format!("{path} is a symbolic link")),
            "{path}: {code}: {said}"
        );
        assert_eq!(all(), before, "{path}: {said}");
        user(&format!("rm {path} && mv old {path}"));
        root("find /srv/root -mindepth 1 -delete");
    }
    machine.done("0:0", &env);
    machine.done("0:0", &new);
}
