//! `./bigbrotr` on the release stack (docs/spec/deploy.md#wrapper, #reader-service): a command that reads runs in the
//! service `reader`, which can do nothing else; every other one has a container of its own; and what either started ends
//! with its caller. Sources of truth: `docker events`, `docker top` and `docker inspect`, the codes of the engines, the
//! exit codes of docs/spec/cli.md#exit-codes.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::EXEC;
use super::stack::{Release, docker, text};
use super::until;

const RELAY: &str = "wss://relay.example.com";

/// The programs that run in the service `reader`.
fn programs(release: &Release) -> Vec<String> {
    let top = docker(&["top", &release.container("reader"), "-eo", "pid,args"]);
    let lines = top.lines().skip(1);
    lines
        .filter_map(|l| l.trim().split_once(' ').map(|(_, args)| args.to_owned()))
        .collect()
}

/// The containers of commands that Docker makes during `act`, with what `act` gives. Docker keeps only its last 256
/// events, 10 s of a busy host, so the stream is open before `act` starts, and a command in a container of the stack marks
/// both ends in it.
fn made_by<T>(release: &Release, act: impl FnOnce() -> T) -> (usize, T) {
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
    let mut lines = BufReader::new(events.stdout.take().unwrap()).lines();
    let mut made_up_to = |mark: &str| {
        let exec = [&EXEC[..], &["clickhouse", "true", mark]].concat();
        text(&release.compose(&exec), mark);
        let mark = format!("exec_create: true {mark} ");
        let mut made = 0;
        loop {
            let line = lines.next().expect("docker events goes on").unwrap();
            if line.starts_with(&mark) {
                return made;
            }
            made += usize::from(line == "create True");
        }
    };
    made_up_to("before");
    let done = act();
    let made = made_up_to("after");
    events.kill().unwrap();
    events.wait().unwrap();
    (made, done)
}

fn status(release: &Release) -> Value {
    serde_json::from_str(&release.bigbrotr(&["status", "--json"])).unwrap()
}

/// Property: each command that only reads ends as in a container of its own, and Docker makes no container for it; it
/// has no file of the installation but its two passwords and the copy of `bigbrotr.toml`.
fn reads_at_once(release: &Release) {
    let id = "0".repeat(64);
    // `status disk` draws the first row of collect alone.
    until("collect has written its first row", || {
        !status(release)["disk"].is_null()
    });
    for (args, codes) in [
        (&["status"][..], &[0][..]),
        (&["--json", "status", "disk"], &[0]),
        (&["status", "census"], &[0, 1]),
        (&["relay", "list"], &[0]),
        (&["relay", "show", RELAY], &[0]),
        (&["relay", "normalize", RELAY], &[0]),
        // 1 up to the first rebuild of the index of the day.
        (&["event", &id], &[1, 4]),
        (&["query", "{\"kinds\":[1]}"], &[0, 1]),
        (&["health"], &[0, 1]),
        (&["health", "serve"], &[0]),
        (&["kinds"], &[0]),
        (&["meta"], &[0]),
        (&["stats"], &[0]),
        // No seeds in this file.
        (&["rank"], &[4]),
        (&["sql", "SELECT count() FROM bb.event"], &[0]),
        (&["schema", "json"], &[0]),
        (&["completions", "bash"], &[0]),
        (&["prune", "--help"], &[0]),
        (&["--version"], &[0]),
    ] {
        let (made, out) = made_by(release, || {
            release.command("./bigbrotr", args).output().unwrap()
        });
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            codes.contains(&out.status.code().unwrap()),
            "{args:?}: {:?} {said}",
            out.status
        );
        assert_eq!(made, 0, "{args:?} started a container");
    }
    for args in [
        &["config", "check"][..],
        &["-c", "/etc/bigbrotr/bigbrotr.toml", "status"],
        &["sql", "SELECT 1 AS x", "--out", "one.csv"],
    ] {
        assert_eq!(made_by(release, || release.bigbrotr(args)).0, 1, "{args:?}");
    }
    let from = ["rank", "--from", &id];
    let (made, out) = made_by(release, || {
        release.command("./bigbrotr", &from).output().unwrap()
    });
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!((made, out.status.code()), (1, Some(4)), "{said}");
    assert_eq!(
        fs::read_to_string(release.dir.join("one.csv")).unwrap(),
        "\"x\"\r\n1\r\n"
    );
}

/// The seconds of a read in the service `reader` and in a container of its own, for the person who reads the log: a
/// loaded host makes no rule of them.
fn seconds(release: &Release) {
    for args in [
        &["status"][..],
        &["relay", "list"],
        &["-c", "/etc/bigbrotr/bigbrotr.toml", "status"],
    ] {
        let mut took: Vec<f64> = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                release.bigbrotr(args);
                start.elapsed().as_secs_f64()
            })
            .collect();
        took.sort_by(f64::total_cmp);
        eprintln!("./bigbrotr {}: {took:.2?} s", args.join(" "));
    }
    let id = release.container("reader");
    let used = docker(&["stats", "--no-stream", "--format", "{{.MemUsage}}", &id]);
    eprintln!("the service reader at rest: {used}");
    // 200 MB of an answer, and three screens beside it.
    let large = "./bigbrotr sql \"SELECT number, repeat('x', 100) AS x FROM numbers(2000000)\" >large & \
                 ./bigbrotr status >/dev/null & ./bigbrotr relay list >/dev/null & ./bigbrotr stats --help >/dev/null & wait";
    text(
        &release.command("sh", &["-c", large]).output().unwrap(),
        "a large read",
    );
    let size = fs::metadata(release.dir.join("large")).unwrap().len();
    let peak = docker(&["exec", &id, "cat", "/sys/fs/cgroup/memory.peak"]);
    eprintln!(
        "the service reader at its peak: {} bytes, with an answer of {size} bytes",
        peak.trim()
    );
}

/// Property: more reads at one time than the service runs wait for their turn, and each has its answer. Source of truth:
/// the exit codes.
fn many_reads_at_once(release: &Release) {
    let many =
        "for i in $(seq 12); do (./bigbrotr relay list >/dev/null || echo wrong) & done; wait";
    let out = release.command("sh", &["-c", many]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{said}");
}

/// Property: a read whose answer does not fit in the memory of the service ends with 137 and says so, with the way that
/// has no such limit; the service goes on. Source of truth: `mem_limit` of its container.
fn a_read_that_does_not_fit(release: &Release) {
    let row = "SELECT groupArray(number) FROM numbers(8000000)";
    let out = release
        .command("./bigbrotr", &["sql", row])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(137), "{said}");
    assert!(said.contains("docker compose run --rm cli"), "{said}");
    assert_eq!(
        made_by(release, || status(release)).0,
        0,
        "the service goes on"
    );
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
    for args in [
        &[
            "relay",
            "block",
            "wss://relay.example.com",
            "--confirm=relay.example.com",
        ][..],
        &["relay", "add", "wss://other.example.com"],
        &["migrate"],
        &["prune", "--before", "2025-01", "--confirm=2025-01"],
        &["backup", "run"],
        &["key", "show"],
        &["token", "list"],
        &["config", "env"],
    ] {
        let out = release
            .command("docker", &[&["exec", &id, "bigbrotr"], args].concat())
            .output()
            .unwrap();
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
    assert_eq!(psql(&["SELECT count(*) FROM relay"]), "");
    let said = psql(&["INSERT INTO relay DEFAULT VALUES"]);
    assert!(said.contains("read-only transaction"), "{said}");
    let said = psql(&[
        "SET default_transaction_read_only = off",
        "DELETE FROM relay",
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
fn an_edit_ends_the_reader(release: &Release) {
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let before = release.container("reader");
    assert_eq!(status(release)["generated_current"], true);

    let edited = toml.replacen("# bandwidth = \"5MB/s\"", "bandwidth = \"4MB/s\"", 1);
    assert_ne!(edited, toml);
    fs::write(&path, &edited).unwrap();
    let (made, doc) = made_by(release, || status(release));
    assert_eq!(
        (made, &doc["generated_current"]),
        (1, &json!(false)),
        "{doc}"
    );
    fs::write(&path, &toml).unwrap();
    assert_eq!(
        made_by(release, || status(release)).0,
        0,
        "the file is the last one again"
    );

    fs::write(&path, &edited).unwrap();
    release.bigbrotr(&["config", "env"]);
    let (made, doc) = made_by(release, || status(release));
    assert_eq!(
        (made, &doc["generated_current"]),
        (1, &json!(true)),
        "{doc}"
    );
    release.up();
    assert_ne!(release.container("reader"), before);
    let (made, doc) = made_by(release, || status(release));
    assert_eq!((made, &doc["config_applied"]), (0, &json!(true)), "{doc}");

    // A target of the alerts, whose content no run reads, counts by its name.
    let url = release.dir.join("secrets/heartbeat_url");
    release.secret("heartbeat_url", "http://127.0.0.1:1/");
    assert_eq!(made_by(release, || status(release)).0, 1);
    fs::remove_file(url).unwrap();
    text(&release.compose(&["stop", "reader"]), "stop");
    assert_eq!(made_by(release, || status(release)).0, 1, "it does not run");
    text(&release.compose(&["start", "reader"]), "start");
    assert_eq!(made_by(release, || status(release)).0, 0);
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
    for (signal, group) in [
        ("-KILL", true),
        ("-KILL", false),
        ("-HUP", true),
        ("-TERM", false),
        ("-INT", true),
    ] {
        let mut child = started(release, &["sql", long]);
        until("the read runs", || {
            programs(release).iter().any(|p| p.contains("numbers("))
        });
        let pid = child.id();
        kill(&[
            signal,
            "--",
            &if group {
                format!("-{pid}")
            } else {
                pid.to_string()
            },
        ]);
        let code = child.wait().unwrap().code();
        let want = match signal {
            "-KILL" => None,
            "-HUP" => Some(129),
            "-INT" => Some(130),
            _ => Some(143),
        };
        assert_eq!(code, want, "{signal}");
        until("the read ends", || programs(release).len() == 1);
    }
    // A pipe that takes one line of a long answer.
    let first = "./bigbrotr sql 'SELECT number FROM numbers(100000000)' | head -n 1";
    let mut sh = release.command("sh", &["-c", first]);
    assert_eq!(sh.output().unwrap().stdout, b"{\"number\":0}\n");
    until("the read ends", || programs(release).len() == 1);
    let running = "SELECT count() FROM system.processes WHERE user = 'reader'";
    until("ClickHouse ends its statement", || {
        release.admin(running) == "0\n"
    });
}

/// Property: a command in a container of its own ends as at Ctrl-C when its terminal closes, when it is killed and at
/// Ctrl-C, and its container goes; one with a name that is near to it stays.
fn a_closed_terminal_leaves_no_container(release: &Release) {
    let near = format!("{}-cli-run-near", release.project);
    let run = [
        "run",
        "-d",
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
    let ends: Vec<Option<i32>> = ["-HUP", "-TERM", "-INT"]
        .into_iter()
        .map(|signal| {
            let mut child = started(release, &["status", "--watch"]);
            until("the command runs", || {
                left().iter().filter(|l| l.ends_with(" running")).count() == 2
            });
            kill(&[signal, "--", &format!("-{}", child.id())]);
            let code = child.wait().unwrap().code();
            until("its container is gone", || left() == [near_runs.clone()]);
            code
        })
        .collect();
    docker(&["rm", "--force", &near]);
    assert_eq!(ends, [Some(129), Some(143), Some(130)]);
}

/// Property: on a terminal the service `reader` answers as a container with that terminal: the marks and the colours of
/// its locale, the width of its window. A command has the name that the person typed: `./bigbrotr` in the folder,
/// `bigbrotr` where a link of the PATH names the wrapper; each command of the screen then runs as it is printed.
fn printed_commands_run_as_printed(release: &Release) {
    let on_terminal = |variables: &[(&str, &str)], line: &str| {
        let mut script = release.command("script", &["-qec", line, "/dev/null"]);
        script
            .env("TERM", "xterm-256color")
            .envs(variables.iter().copied());
        text(&script.output().unwrap(), line)
    };
    let (made, shown) = made_by(release, || {
        on_terminal(&[("LANG", "C.UTF-8")], "./bigbrotr status")
    });
    assert_eq!(made, 0);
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
    for (name, folder) in [("./bigbrotr", &release.dir), ("bigbrotr", &bin)] {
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
    }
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
    assert_eq!(state(), "blocked");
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

/// All the cases on one stack: its start is most of the time.
pub(super) fn cases(release: &Release) -> Cases {
    let mut cases = Cases::default();
    cases.run("reads_at_once", || reads_at_once(release));
    cases.run("seconds", || seconds(release));
    cases.run("many_reads_at_once", || many_reads_at_once(release));
    cases.run("a_read_that_does_not_fit", || {
        a_read_that_does_not_fit(release)
    });
    cases.run("the_reader_cannot_write", || {
        the_reader_cannot_write(release)
    });
    cases.run("printed_commands_run_as_printed", || {
        printed_commands_run_as_printed(release)
    });
    cases.run("a_killed_read_ends", || a_killed_read_ends(release));
    cases.run("a_closed_terminal_leaves_no_container", || {
        a_closed_terminal_leaves_no_container(release);
    });
    cases.run("a_project_of_another_folder", || {
        a_project_of_another_folder(release)
    });
    cases.run("a_question_on_a_terminal", || {
        a_question_on_a_terminal(release)
    });
    cases.run("an_edit_ends_the_reader", || {
        an_edit_ends_the_reader(release)
    });
    cases
}
