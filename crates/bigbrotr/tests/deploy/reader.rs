//! `./bigbrotr` on the release stack (docs/spec/deploy.md#wrapper, #reader-service): a command that reads runs in the
//! service `reader`, which can do nothing else; every other one has a container of its own; and what either started ends
//! with its caller. Sources of truth: `docker events`, `docker top` and `docker inspect`, the codes of the engines, the
//! exit codes of docs/spec/cli.md#exit-codes.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Output, Stdio};

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::EXEC;
use super::stack::{Release, docker, text};
use super::until;

const RELAY: &str = "wss://relay.example.com";

/// The programs that run in the container `reader`.
fn programs(reader: &str) -> Vec<String> {
    let top = docker(&["top", reader, "-eo", "pid,args"]);
    let lines = top.lines().skip(1);
    lines
        .filter_map(|l| l.trim().split_once(' ').map(|(_, args)| args.to_owned()))
        .collect()
}

/// The containers of commands that Docker makes, by its events. It keeps only the last 256 of them, 10 s of a busy host,
/// so the stream stays open, and a command in the container of ClickHouse marks both ends of a look in it.
struct Made {
    events: Child,
    lines: Lines<BufReader<ChildStdout>>,
    marked: String,
}

impl Made {
    fn of(release: &Release) -> Made {
        let marked = release.container("clickhouse");
        let now = docker(&["info", "--format", "{{.SystemTime}}"]);
        let project = format!("label=com.docker.compose.project={}", release.project);
        let mut events = Command::new("docker")
            .args(["events", "--since", now.trim(), "--filter", &project])
            .args(["--filter", "event=create", "--filter", "event=exec_create"])
            .args([
                "--format",
                "{{.Action}} {{index .Actor.Attributes \"com.docker.compose.oneoff\"}}",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(events.stdout.take().unwrap()).lines();
        Made {
            events,
            lines,
            marked,
        }
    }

    /// The containers of commands that Docker makes during `act`, with what `act` gives.
    fn by<T>(&mut self, act: impl FnOnce() -> T) -> (usize, T) {
        self.up_to("before");
        let done = act();
        (self.up_to("after"), done)
    }

    fn up_to(&mut self, mark: &str) -> usize {
        docker(&["exec", &self.marked, "true", mark]);
        let mark = format!("exec_create: true {mark} ");
        let mut made = 0;
        loop {
            let line = self.lines.next().expect("docker events goes on").unwrap();
            if line.starts_with(&mark) {
                return made;
            }
            made += usize::from(line == "create True");
        }
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        let _ = self.events.kill();
        let _ = self.events.wait();
    }
}

/// `PROGRAM ARGS` in the install folder for each of `all`, at the same time.
fn at_once(release: &Release, program: &str, all: &[Vec<&str>]) -> Vec<Output> {
    std::thread::scope(|threads| {
        let ends: Vec<_> = all
            .iter()
            .map(|args| threads.spawn(|| release.command(program, args).output().unwrap()))
            .collect();
        ends.into_iter().map(|end| end.join().unwrap()).collect()
    })
}

fn status(release: &Release) -> Value {
    serde_json::from_str(&release.bigbrotr(&["status", "--json"])).unwrap()
}

/// Property: each command that only reads, and a word that is no command, ends as in a container of its own, and Docker
/// makes no container for it, also when more of them come at one time than the service runs: those wait for their turn. A
/// command that needs a file of the installation, or more memory than the service has, gets a container of its own.
fn reads_at_once(release: &Release, made: &mut Made) {
    let id = "0".repeat(64);
    // `status disk` draws the first row of collect alone.
    until("collect has written its first row", || {
        !status(release)["disk"].is_null()
    });
    let (reads, codes): (Vec<_>, Vec<_>) = [
        (vec!["status"], &[0][..]),
        (vec!["--json", "status", "disk"], &[0]),
        (vec!["status", "census"], &[0, 1]),
        (vec!["relay", "list"], &[0]),
        (vec!["relay", "show", RELAY], &[0]),
        (vec!["relay", "normalize", RELAY], &[0]),
        // 1 up to the first rebuild of the index of the day.
        (vec!["event", &id], &[1, 4]),
        (vec!["events", "{\"kinds\":[1]}"], &[0, 1]),
        (vec!["health"], &[0, 1]),
        (vec!["health", "serve"], &[0]),
        (vec!["kinds"], &[0]),
        (vec!["installation"], &[0]),
        (vec!["stats"], &[0]),
        // No seeds in this file.
        (vec!["rank"], &[4]),
        (vec!["sql", "SELECT count() FROM bb.events"], &[0]),
        (vec!["schema", "json"], &[0]),
        (vec!["completions", "bash"], &[0]),
        (vec!["prune", "--help"], &[0]),
        (vec!["--version"], &[0]),
        // a word that is no command has its error as fast
        (vec!["statz"], &[2]),
        (vec!["relay", "foo"], &[2]),
        (vec!["config", "chek"], &[2]),
    ]
    .into_iter()
    .unzip();
    let own = [
        (vec!["config", "check"], 0),
        (vec!["-c", "/etc/bigbrotr/bigbrotr.toml", "status"], 0),
        (vec!["sql", "SELECT 1 AS x", "--out", "one.csv"], 0),
        (vec!["rank", "--from", &id], 4),
    ];
    let (own, own_codes): (Vec<_>, Vec<_>) = own.into_iter().unzip();
    let (containers, ends) = made.by(|| at_once(release, "./bigbrotr", &reads));
    for ((args, codes), out) in reads.iter().zip(codes).zip(ends) {
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            codes.contains(&out.status.code().unwrap()),
            "{args:?}: {:?} {said}",
            out.status
        );
    }
    assert_eq!(containers, 0, "a read started a container");
    let (containers, ends) = made.by(|| at_once(release, "./bigbrotr", &own));
    for ((args, code), out) in own.iter().zip(own_codes).zip(ends) {
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {said}");
    }
    assert_eq!(containers, own.len(), "{own:?}");
    assert_eq!(
        fs::read_to_string(release.dir.join("one.csv")).unwrap(),
        "\"x\"\r\n1\r\n"
    );
}

/// Property: `status` says one thing of the record in every container: the line `stored` of each role is that of the
/// reads, with the number of sightings or the same reason for none. Each container has the password of its own user
/// alone, and the keys of its role alone: those of collect and maintain do not say what the census publishes, so
/// `status census` ends there. Source of truth: it is one installation. Returns the line.
pub(super) fn one_count_in_each_container(release: &Release) -> String {
    let stored = |service: &str| {
        let out = release.compose(&[&EXEC[..], &[service, "bigbrotr", "status"]].concat());
        let text = String::from_utf8(out.stdout).unwrap();
        let (_, rest) = text
            .split_once("\nstored")
            .unwrap_or_else(|| panic!("{service}: {text}{}", String::from_utf8_lossy(&out.stderr)));
        let lines = rest.lines().enumerate();
        let own = lines.take_while(|(n, line)| *n == 0 || line.starts_with(' '));
        // the first day has the time of its read
        let own = own.map(|(_, line)| line.split(", at ").next().unwrap().trim());
        own.collect::<Vec<_>>().join("\n")
    };
    let of_reads = stored("reader");
    assert!(of_reads.contains("sightings"), "{of_reads}");
    for role in ["collect", "census", "maintain", "serve"] {
        assert_eq!(stored(role), of_reads, "{role}");
    }
    for role in ["collect", "maintain"] {
        let out = release.compose(&[&EXEC[..], &[role, "bigbrotr", "status", "census"]].concat());
        assert_eq!(out.status.code(), Some(2), "{role}");
    }
    of_reads
}

/// Property: an answer larger than the memory of the service goes through it as it comes, beside other reads. Source of
/// truth: the bytes that came, `mem_limit` of its container and the exit codes.
fn a_large_answer_goes_through(release: &Release) {
    let rows = "SELECT number, repeat('x', 1000) AS x FROM numbers(300000)";
    let mut read = release.command("./bigbrotr", &["sql", rows]);
    let mut read = read.stdout(Stdio::piped()).spawn().unwrap();
    std::thread::scope(|threads| {
        threads.spawn(|| release.bigbrotr(&["status"]));
        threads.spawn(|| release.bigbrotr(&["relay", "list"]));
        let mut answer = read.stdout.take().unwrap();
        let bytes = std::io::copy(&mut answer, &mut std::io::sink()).unwrap();
        assert!(bytes > 300_000_000, "{bytes}");
    });
    assert!(read.wait().unwrap().success());
}

/// Property: a read whose answer does not fit in the memory of the service ends with 137 and says so, with the way that
/// has no such limit; the service goes on. Source of truth: `mem_limit` of its container.
fn a_read_that_does_not_fit(release: &Release, made: &mut Made) {
    let row = "SELECT groupArray(number) FROM numbers(8000000)";
    let out = release
        .command("./bigbrotr", &["sql", row])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(137), "{said}");
    assert!(said.contains("docker compose run --rm cli"), "{said}");
    assert_eq!(made.by(|| status(release)).0, 0, "the service goes on");
}

/// Property: in the service `reader` nothing can be written: a command that writes finds no password for it, and with
/// the two passwords that are there PostgreSQL and ClickHouse refuse a write. It has no file of the install folder,
/// so no other secret, and publishes no port.
fn the_reader_cannot_write(release: &Release) {
    let of = release.inspect("reader");
    let folder = fs::canonicalize(&release.dir).unwrap();
    let mounts = of["Mounts"].as_array().unwrap().iter();
    let own: BTreeSet<&str> = mounts
        .filter(|m| Path::new(m["Source"].as_str().unwrap()).starts_with(&folder))
        .map(|m| {
            assert_eq!(m["RW"], false, "{m}");
            m["Destination"].as_str().unwrap()
        })
        .collect();
    let files = [
        "/disk",
        "/etc/bigbrotr/install",
        "/run/secrets/ch_reader",
        "/run/secrets/pg_reader",
    ];
    assert_eq!(own, BTreeSet::from(files));
    // The base image of the test names a port; none has a binding on the host.
    let ports = of["NetworkSettings"]["Ports"].as_object().unwrap();
    assert!(ports.values().all(Value::is_null), "{ports:?}");
    let env = of["Config"]["Env"].to_string();
    for name in fs::read_dir(release.dir.join("secrets")).unwrap() {
        let secret = fs::read_to_string(name.unwrap().path()).unwrap();
        assert!(
            !env.contains(secret.trim_end()),
            "a secret in the environment"
        );
    }

    let id = release.container("reader");
    let writes = [
        &["relay", "block", RELAY, "--confirm=relay.example.com"][..],
        &["relay", "add", "wss://other.example.com"],
        &["migrate"],
        &["prune", "--before", "2025-01", "--confirm=2025-01"],
        &["backup", "run"],
        &["key", "show"],
        &["token", "list"],
        &["config", "env"],
    ]
    .map(|args| [&["exec", &id, "bigbrotr"], args].concat());
    for (args, out) in writes.iter().zip(at_once(release, "docker", &writes)) {
        assert_ne!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let password = |name: &str| {
        let line = fs::read_to_string(release.dir.join("secrets").join(name)).unwrap();
        line.trim_end().to_owned()
    };
    let variable = format!("PGPASSWORD={}", password("pg_reader"));
    let psql = |sql: &[&str]| {
        let client = ["psql", "-h", "127.0.0.1", "-U", "reader", "-d", "bigbrotr"];
        // Each -c is a transaction of its own.
        let sql: Vec<&str> = sql.iter().flat_map(|sql| ["-c", sql]).collect();
        let args = [&EXEC[..], &["-e", &variable, "postgres"], &client, &sql].concat();
        String::from_utf8(release.compose(&args).stderr).unwrap()
    };
    assert_eq!(psql(&["SELECT count(*) FROM relay_url"]), "");
    let said = psql(&["INSERT INTO relay_url DEFAULT VALUES"]);
    assert!(said.contains("read-only transaction"), "{said}");
    let said = psql(&[
        "SET default_transaction_read_only = off",
        "DELETE FROM relay_url",
    ]);
    assert!(said.contains("permission denied for table relay"), "{said}");
    let user = ["--user", "reader", "--password", &password("ch_reader")];
    let query = ["-q", "ALTER TABLE bigbrotr.events DELETE WHERE 1"];
    let client = [
        &EXEC[..],
        &["clickhouse", "clickhouse-client"],
        &user,
        &query,
    ]
    .concat();
    let said = String::from_utf8(release.compose(&client).stderr).unwrap();
    assert!(
        said.contains("ACCESS_DENIED") || said.contains("READONLY"),
        "{said}"
    );
}

/// Property: after an edit the wrapper answers from a container of its own, which sees the edit: `status` says that the
/// generated files are stale, then that the roles do not run them, and it is the service `reader` again, a new
/// container, after the one way of docs/spec/config.md#reload.
fn an_edit_ends_the_reader(release: &Release, made: &mut Made) {
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let before = release.container("reader");
    assert_eq!(status(release)["generated_current"], true);

    let edited = toml.replacen("# bandwidth = \"5MB/s\"", "bandwidth = \"4MB/s\"", 1);
    assert_ne!(edited, toml);
    fs::write(&path, &edited).unwrap();
    let (containers, doc) = made.by(|| status(release));
    assert_eq!(
        (containers, &doc["generated_current"]),
        (1, &json!(false)),
        "{doc}"
    );
    fs::write(&path, &toml).unwrap();
    assert_eq!(
        made.by(|| status(release)).0,
        0,
        "the file is the last one again"
    );

    fs::write(&path, &edited).unwrap();
    release.bigbrotr(&["config", "env"]);
    let (containers, doc) = made.by(|| status(release));
    assert_eq!(
        (containers, &doc["generated_current"]),
        (1, &json!(true)),
        "{doc}"
    );
    release.up();
    assert_ne!(release.container("reader"), before);
    let (containers, doc) = made.by(|| status(release));
    assert_eq!(
        (containers, &doc["config_applied"]),
        (0, &json!(true)),
        "{doc}"
    );

    // Which container answers is the same for every command that reads. A target of the alerts, whose content no run
    // reads, counts by its name.
    let mut version = || made.by(|| release.bigbrotr(&["--version"])).0;
    let url = release.dir.join("secrets/heartbeat_url");
    release.secret("heartbeat_url", "http://127.0.0.1:1/");
    assert_eq!(version(), 1);
    fs::remove_file(url).unwrap();
    text(&release.compose(&["stop", "reader"]), "stop");
    assert_eq!(version(), 1, "it does not run");
    text(&release.compose(&["start", "reader"]), "start");
    assert_eq!(version(), 0);
}

/// `./bigbrotr ARGS` as the leader of a process group of its own, as a shell starts it.
fn started(release: &Release, args: &[&str]) -> Child {
    let mut command = release.command("./bigbrotr", args);
    command
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().unwrap()
}

fn kill(args: &[&str]) {
    let done = std::process::Command::new("kill")
        .args(args)
        .status()
        .unwrap();
    assert!(done.success(), "kill {args:?}");
}

/// Property: a read ends with its caller, also when the caller and all that it started get a `kill -9`, and when the
/// wrapper alone gets it: nothing but the program of the service runs in its container.
fn a_killed_read_ends(release: &Release) {
    let long = "SELECT max(number) FROM numbers(1000000000000000)";
    let reader = release.container("reader");
    let ends = [
        ("-KILL", true, None),
        ("-KILL", false, None),
        ("-HUP", true, Some(129)),
        ("-TERM", false, Some(143)),
        ("-INT", true, Some(130)),
    ];
    let mut reads = ends.map(|_| started(release, &["sql", long]));
    until("the reads run", || {
        let programs = programs(&reader);
        programs.iter().filter(|p| p.contains("numbers(")).count() == ends.len()
    });
    for ((signal, group, _), read) in ends.iter().zip(&reads) {
        let of = if *group { "-" } else { "" };
        kill(&[signal, "--", &format!("{of}{}", read.id())]);
    }
    for ((signal, _, code), read) in ends.iter().zip(&mut reads) {
        assert_eq!(read.wait().unwrap().code(), *code, "{signal}");
    }
    until("the reads end", || programs(&reader).len() == 1);
    // A pipe that takes one line of a long answer.
    let first = "./bigbrotr sql 'SELECT number FROM numbers(100000000)' | head -n 1";
    let mut sh = release.command("sh", &["-c", first]);
    assert_eq!(sh.output().unwrap().stdout, b"{\"number\":0}\n");
    until("the read ends", || programs(&reader).len() == 1);
    let running = "SELECT count() FROM system.processes WHERE user = 'reader'";
    until("ClickHouse ends its statement", || {
        release.admin(running) == "0\n"
    });
}

/// Property: a command in a container of its own ends as at Ctrl-C when its terminal closes, when it is killed and at
/// Ctrl-C, and its container goes; one with a name that is near to it stays.
fn a_closed_terminal_leaves_no_container(release: &Release) {
    let near = format!("{}-cli-run-near", release.project);
    // `--rm`: after a case that fails before its end the container goes with its program.
    let run = [
        "run",
        "-d",
        "--rm",
        "--name",
        &near,
        "--network",
        "none",
        "--entrypoint",
        "sleep",
    ];
    docker(&[&run[..], &[super::generated::BASE, "600"]].concat());
    let left = || {
        let name = format!("name={}-cli-run", release.project);
        let all = docker(&[
            "ps",
            "--all",
            "--filter",
            &name,
            "--format",
            "{{.Names}} {{.State}}",
        ]);
        all.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let near_runs = format!("{near} running");
    let signals = ["-HUP", "-TERM", "-INT"];
    let mut commands = signals.map(|_| started(release, &["status", "--watch"]));
    until("the commands run", || {
        left().iter().filter(|l| l.ends_with(" running")).count() == signals.len() + 1
    });
    for (signal, command) in signals.iter().zip(&commands) {
        kill(&[signal, "--", &format!("-{}", command.id())]);
    }
    let ends: Vec<Option<i32>> = commands
        .iter_mut()
        .map(|command| command.wait().unwrap().code())
        .collect();
    until("their containers are gone", || {
        left() == [near_runs.clone()]
    });
    docker(&["kill", &near]);
    assert_eq!(ends, [Some(129), Some(143), Some(130)]);
}

/// Property: on a terminal the service `reader` answers as a container with that terminal: the marks and the colours of
/// its locale, the width of its window. A command has the name that the person typed: `./bigbrotr` in the folder,
/// `bigbrotr` where a link of the PATH names the wrapper; each command of the screen then runs as it is printed.
fn printed_commands_run_as_printed(release: &Release, made: &mut Made) {
    let on_terminal = |variables: &[(&str, &str)], line: &str| {
        let mut script = release.command("script", &["-qec", line, "/dev/null"]);
        script
            .env("TERM", "xterm-256color")
            .envs(variables.iter().copied());
        text(&script.output().unwrap(), line)
    };
    let (containers, shown) = made.by(|| on_terminal(&[("LANG", "C.UTF-8")], "./bigbrotr status"));
    assert_eq!(containers, 0);
    assert!(shown.contains('●') && shown.contains('\u{1b}'), "{shown}");
    let plain = on_terminal(&[("LANG", "C"), ("NO_COLOR", "1")], "./bigbrotr status");
    assert!(plain.is_ascii() && !plain.contains('\u{1b}'), "{plain}");
    let list = "stty cols 200 && ./bigbrotr relay list";
    let wide = on_terminal(&[("LANG", "C.UTF-8")], list);
    let narrow = on_terminal(
        &[("LANG", "C.UTF-8")],
        "stty cols 80 && ./bigbrotr relay list",
    );
    let head = |text: &str| text.lines().next().unwrap_or_default().trim_end().len();
    assert!(head(&wide) > head(&narrow), "{wide}\n{narrow}");

    let bin = release.dir.with_file_name("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(release.dir.join("bigbrotr"), bin.join("bigbrotr")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let named = |name: &str, folder: &Path| {
        let sh = |line: &str| {
            let mut sh = release.command("sh", &["-c", line]);
            sh.env("PATH", &path).current_dir(folder).output().unwrap()
        };
        let shown = text(&sh(&format!("{name} status")), "status");
        // The first screen of an installation ends with three commands to try, the last of which runs until Ctrl-C.
        let tries = shown.lines().filter_map(|l| l.strip_prefix("try\t"));
        let tries: Vec<&str> = tries.collect();
        assert_eq!(tries.len(), 3, "{shown}");
        for command in &tries {
            assert!(command.starts_with(&format!("{name} ")), "{shown}");
            if !command.contains("--watch") {
                text(&sh(command), command);
            }
        }
        let refused = sh(&format!("{name} event abc"));
        assert_eq!(refused.status.code(), Some(2));
        let help = text(&sh(&format!("{name} status --help")), "help");
        assert!(help.contains(&format!("Usage: {name} status")), "{help}");
    };
    std::thread::scope(|threads| {
        threads.spawn(|| named("./bigbrotr", &release.dir));
        threads.spawn(|| named("bigbrotr", &bin));
    });
}

/// Property: a second folder with the project name of the first is refused before it touches it, and the way forward
/// makes it an installation of its own.
fn a_project_of_another_folder(release: &Release) {
    let other = release.dir.with_file_name("other");
    fs::create_dir_all(&other).unwrap();
    let copy = |name: &str| fs::copy(release.dir.join(name), other.join(name)).unwrap();
    for folder in ["secrets", "deploy"] {
        fs::create_dir_all(other.join(folder)).unwrap();
    }
    for secret in fs::read_dir(release.dir.join("secrets")).unwrap() {
        let name = secret.unwrap().file_name().into_string().unwrap();
        copy(&format!("secrets/{name}"));
    }
    for name in [
        "bigbrotr",
        "compose.yaml",
        "compose.override.yaml",
        "bigbrotr.toml",
        ".env",
        "deploy/compose.yaml",
    ] {
        copy(name);
    }
    let before = release.container("reader");
    let there = |program: &str, args: &[&str]| {
        let mut call = release.command(program, args);
        call.current_dir(&other).output().unwrap()
    };
    let out = there("./bigbrotr", &["config", "env"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    let folder = fs::canonicalize(&release.dir).unwrap();
    let of = format!("another installation, in {}", folder.display());
    assert!(said.contains(&of), "{said}");
    assert!(
        said.contains(&format!("COMPOSE_PROJECT_NAME={}2", release.project)),
        "{said}"
    );

    // The two lines that it gives.
    let env = fs::read_to_string(other.join(".env")).unwrap();
    let old = format!("COMPOSE_PROJECT_NAME={}", release.project);
    assert!(env.contains(&old), "{env}");
    fs::write(other.join(".env"), env.replace(&old, &format!("{old}2"))).unwrap();
    let done = there("./bigbrotr", &["config", "env"]);
    let down = there(
        "docker",
        &["compose", "--profile", "*", "down", "--volumes"],
    );
    let said = text(&done, "config env");
    assert!(
        said.contains(&format!("project\t{}2\n", release.project)),
        "{said}"
    );
    text(&down, "down");
    assert_eq!(release.container("reader"), before);
}

/// Property: `./bigbrotr doctor` warns of a Compose plugin that is too old, by its version, and refuses nothing; the
/// one of this host gives no warning. The old one is a `docker` of the test, which gives only its version itself.
fn doctor_names_an_old_compose(release: &Release) {
    let real = std::env::var("PATH").unwrap();
    let bin = release.dir.with_file_name("old-compose");
    fs::create_dir_all(&bin).unwrap();
    let old = format!(
        "#!/bin/sh\n[ \"$*\" = 'compose version --short' ] && echo 2.29.3 && exit\nPATH='{real}' exec docker \"$@\"\n"
    );
    fs::write(bin.join("docker"), old).unwrap();
    fs::set_permissions(bin.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    let doctor = |path: &str| -> Vec<Value> {
        let mut doctor = release.command("./bigbrotr", &["doctor", "--json"]);
        let doc = text(&doctor.env("PATH", path).output().unwrap(), "doctor");
        let doc: Value = serde_json::from_str(&doc).unwrap();
        let findings = doc["findings"].as_array().unwrap().iter();
        findings
            .filter(|f| f["key"] == "compose")
            .cloned()
            .collect()
    };
    assert_eq!(doctor(&real), Vec::<Value>::new());
    let [old] = &doctor(&format!("{}:{real}", bin.display()))[..] else {
        panic!("one warning of the Compose plugin");
    };
    assert_eq!(old["severity"], "warning");
    assert!(
        old["detail"].as_str().unwrap().contains(" 2.29.3,"),
        "{old}"
    );
}

/// `./bigbrotr ARGS` on a terminal, with `answer` typed when its question is there: its exit code.
fn answered(release: &Release, args: &str, question: &str, answer: &[u8]) -> Option<i32> {
    let line = format!("./bigbrotr {args}");
    let mut script = release.command("script", &["-qec", &line, "/dev/null"]);
    script.env("TERM", "xterm").stdin(Stdio::piped());
    let mut child = script.stdout(Stdio::piped()).spawn().unwrap();
    let (mut typed, mut shown) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let mut said = Vec::new();
    while !String::from_utf8_lossy(&said).contains(question) {
        let mut byte = [0];
        assert_eq!(
            shown.read(&mut byte).unwrap(),
            1,
            "{}",
            String::from_utf8_lossy(&said)
        );
        said.push(byte[0]);
    }
    typed.write_all(answer).unwrap();
    std::io::copy(&mut shown, &mut std::io::sink()).unwrap();
    child.wait().unwrap().code()
}

/// Property: a command that writes asks its question on the terminal of the person and reads the answer there: Ctrl-C
/// ends it with 130 and changes nothing, the name of the relay does it. A caller that has closed its stdin gets its
/// answers too. No container stays.
fn a_question_on_a_terminal(release: &Release) {
    let block = "relay block wss://relay.example.com";
    let state = || -> Value {
        let shown = release.bigbrotr(&["relay", "show", RELAY, "--json"]);
        serde_json::from_str::<Value>(&shown).unwrap()["state"].clone()
    };
    let before = state();
    assert_eq!(answered(release, block, "confirm: ", b"\x03"), Some(130));
    assert_eq!(state(), before);
    assert_eq!(
        answered(release, block, "confirm: ", b"relay.example.com\r"),
        Some(0)
    );
    assert_eq!(state(), "excluded");
    for args in ["status", "config check"] {
        let closed = format!("./bigbrotr {args} <&-");
        text(
            &release.command("sh", &["-c", &closed]).output().unwrap(),
            args,
        );
    }
    let name = format!("name={}-cli-run", release.project);
    assert_eq!(docker(&["ps", "--all", "--quiet", "--filter", &name]), "");
}

/// The cases of the service `reader` on one stack. What does not depend on what came before it runs at the same time as
/// its like: most of the time of a case is the start of clients of Docker and of containers.
pub(super) fn cases(release: &Release) {
    let mut cases = Cases::default();
    let made = &mut Made::of(release);
    cases.run("reads_at_once", || reads_at_once(release, made));
    cases.run("one_count_in_each_container", || {
        one_count_in_each_container(release);
    });
    cases.run("a_large_answer_goes_through", || {
        a_large_answer_goes_through(release);
    });
    cases.run("a_read_that_does_not_fit", || {
        a_read_that_does_not_fit(release, made);
    });
    cases.run("the_reader_cannot_write", || {
        the_reader_cannot_write(release);
    });
    cases.run("printed_commands_run_as_printed", || {
        printed_commands_run_as_printed(release, made);
    });
    cases.run("a_killed_read_ends", || a_killed_read_ends(release));
    cases.run("a_project_of_another_folder", || {
        a_project_of_another_folder(release);
    });
}

/// The cases of the commands that get a container of their own.
pub(super) fn cases_of_own_containers(release: &Release) {
    let mut cases = Cases::default();
    let made = &mut Made::of(release);
    cases.run("a_closed_terminal_leaves_no_container", || {
        a_closed_terminal_leaves_no_container(release);
    });
    cases.run("a_question_on_a_terminal", || {
        a_question_on_a_terminal(release);
    });
    cases.run("doctor_names_an_old_compose", || {
        doctor_names_an_old_compose(release);
    });
    cases.run("an_edit_ends_the_reader", || {
        an_edit_ends_the_reader(release, made);
    });
}
