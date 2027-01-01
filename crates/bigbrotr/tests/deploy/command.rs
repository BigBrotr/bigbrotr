//! `./bigbrotr` on an installation that runs: a command that reads runs in the service `reader`, which can do nothing else;
//! every other one has a container of its own; and what either started ends with its caller.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::{BASE, EXEC, Stack, docker, text, until};

/// The secrets that each service may read. What is not here has none.
const SECRETS: [(&str, &[&str]); 8] = [
    ("postgres", &["pg_bigbrotr"]),
    ("migrate", &["ch_admin", "pg_bigbrotr", "pg_reader"]),
    ("collect", &["ch_collect", "pg_bigbrotr"]),
    ("census", &["ch_census", "pg_bigbrotr"]),
    (
        "maintain",
        &["backup_credentials", "ch_admin", "pg_bigbrotr"],
    ),
    (
        "serve",
        &[
            "ch_reader",
            "ch_reader_public",
            "pg_bigbrotr",
            "serve_cookie_key",
            "serve_tokens",
        ],
    ),
    ("reader", &["ch_reader", "pg_reader"]),
    ("clickhouse", &[]),
];

/// The cases run on one installation: most of the time of a test is the start of it.
#[test]
fn the_command_and_its_containers() {
    let relay = ["--relay", "wss://relay.example.com"];
    let seeds = ["wss://seed1.example.net".to_owned()];
    let stack = Stack::new(&relay, &seeds, &[], &json!({}));
    stack.up();
    text(
        &stack.compose(&["up", "-d", "--wait"]),
        "every service is healthy",
    );
    let mut cases = Cases::default();
    cases.run("each_service_has_its_own_secrets", || {
        each_service_has_its_own_secrets(&stack);
    });
    cases.run("the_reader_cannot_write", || {
        the_reader_cannot_write(&stack)
    });
    cases.run("a_backup_goes_to_the_object_store", || {
        a_backup_goes_to_the_object_store(&stack);
    });
    cases.run("reads_start_no_container", || {
        reads_start_no_container(&stack);
    });
    cases.run("a_killed_read_ends", || a_killed_read_ends(&stack));
    cases.run("a_closed_terminal_leaves_no_container", || {
        a_closed_terminal_leaves_no_container(&stack);
    });
    cases.run("an_answer_is_whole_or_says_why", || {
        an_answer_is_whole_or_says_why(&stack);
    });
    cases.run("a_question_on_a_terminal", || {
        a_question_on_a_terminal(&stack);
    });
    cases.run("an_edit_waits_for_apply", || {
        an_edit_waits_for_apply(&stack);
    });
    cases.run("a_project_of_another_folder", || {
        a_project_of_another_folder(&stack);
    });
    cases.run("a_printed_command_runs", || {
        a_printed_command_runs(&stack);
    });
    cases.run("the_roles_start_before_their_engines", || {
        the_roles_start_before_their_engines(&stack);
    });
}

/// Property: a container has the secrets of its service and no other one, each a file that its owner alone can open, and
/// none in its environment. Source of truth: `docker inspect`, and the files on this host.
fn each_service_has_its_own_secrets(stack: &Stack) {
    let own = fs::metadata(&stack.dir).unwrap().uid();
    assert_ne!(own, 0, "these tests do not run as root");
    let secrets: Vec<String> = fs::read_dir(stack.dir.join("secrets"))
        .unwrap()
        .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
        .filter(|secret| !secret.trim().is_empty())
        .collect();
    for (service, want) in SECRETS {
        let of = stack.inspect(service);
        let mounts = of["Mounts"].as_array().unwrap().iter();
        let has: BTreeSet<&str> = mounts
            .filter(|m| m["Source"].as_str().unwrap().contains("/secrets"))
            .map(|m| {
                let file = fs::metadata(m["Source"].as_str().unwrap()).unwrap();
                assert!(file.is_file(), "{service}: {m}");
                assert_eq!((file.mode() & 0o777, file.uid()), (0o600, own), "{m}");
                let to = m["Destination"].as_str().unwrap();
                to.strip_prefix("/run/secrets/").unwrap()
            })
            .collect();
        assert_eq!(has, want.iter().copied().collect(), "{service}");
        let all = of["Config"].to_string();
        for secret in &secrets {
            assert!(!all.contains(secret.trim_end()), "{service}: a secret");
        }
    }
}

/// Property: in the service `reader` nothing can be written: a command that writes finds no password for it, and with the
/// two passwords that are there PostgreSQL and ClickHouse refuse a write. It sees no file of the installation that it can
/// change, and publishes no port.
fn the_reader_cannot_write(stack: &Stack) {
    let of = stack.inspect("reader");
    let mut mounts = of["Mounts"].as_array().unwrap().iter();
    // The image of this test has a volume of its own.
    let read_only = mounts.all(|m| m["RW"] == false || m["Type"] == "volume");
    assert!(read_only, "{}", of["Mounts"]);
    let ports = of["NetworkSettings"]["Ports"].as_object().unwrap();
    assert!(ports.values().all(Value::is_null), "{ports:?}");
    for args in [
        &["relay", "add", "wss://other.example.com"][..],
        &["migrate"],
        &["remove", "import", "2", "--confirm=2"],
        &["keep", "--confirm=00000000"],
        &["backup", "now"],
        &["key"],
        &["token"],
        &["apply"],
    ] {
        let out = stack.compose(&[&EXEC[..], &["reader", "bigbrotr"], args].concat());
        let said = String::from_utf8_lossy(&out.stdout);
        assert_ne!(out.status.code(), Some(0), "{args:?}: {said}");
    }
    let password = |name: &str| {
        let line = fs::read_to_string(stack.dir.join("secrets").join(name)).unwrap();
        line.trim_end().to_owned()
    };
    let variable = format!("PGPASSWORD={}", password("pg_reader"));
    let psql = |sql: &[&str]| {
        let client = ["psql", "-h", "127.0.0.1", "-U", "reader", "-d", "bigbrotr"];
        // Each -c is a transaction of its own.
        let sql: Vec<&str> = sql.iter().flat_map(|sql| ["-c", sql]).collect();
        let args = [&EXEC[..], &["-e", &variable, "postgres"], &client, &sql].concat();
        String::from_utf8(stack.compose(&args).stderr).unwrap()
    };
    assert_eq!(psql(&["SELECT count(*) FROM relay_url"]), "");
    let said = psql(&["INSERT INTO relay_url DEFAULT VALUES"]);
    assert!(said.contains("read-only transaction"), "{said}");
    let writes = "SET default_transaction_read_only = off";
    let said = psql(&[writes, "DELETE FROM relay_url"]);
    assert!(said.contains("permission denied for table relay"), "{said}");
    let client = [
        "clickhouse",
        "clickhouse-client",
        "--user",
        "reader",
        "--password",
        &password("ch_reader"),
        "-q",
        "ALTER TABLE bigbrotr.events DELETE WHERE 1",
    ];
    let out = stack.compose(&[&EXEC[..], &client].concat());
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(
        said.contains("ACCESS_DENIED") || said.contains("READONLY"),
        "{said}"
    );
}

/// Property: a command in a container of its own has the login of the object store and the way to it: what `backup now` saves
/// there, `backup check` reads again. Source of truth: the exit codes of docs/spec/cli.md#exit-codes, and the target.
fn a_backup_goes_to_the_object_store(stack: &Stack) {
    for (word, wanted) in [("now", "s3://"), ("check", "none")] {
        let out = stack.command("./bigbrotr", &["backup", word]).output();
        let said = text(&out.unwrap(), word);
        assert!(said.contains(wanted), "{word}: {said}");
    }
}

/// Property: a command that only reads, and a word that is no command, starts no container, also when more of them come at
/// one time than the service runs: those wait for their turn. A command that writes a file of the person gets a container
/// of its own, and the file is there. Source of truth: the events of Docker.
fn reads_start_no_container(stack: &Stack) {
    let heard = stack.dir.join("heard");
    let project = format!("label=com.docker.compose.project={}", stack.project());
    let events = [
        "events",
        "--filter",
        "event=create",
        "--format",
        "{{.Actor.ID}}",
    ];
    let mut events = Command::new("docker")
        .args(events)
        .args(["--filter", &project])
        .stdout(fs::File::create(&heard).unwrap())
        .spawn()
        .unwrap();
    let made = || fs::read_to_string(&heard).unwrap().lines().count();
    let export = || {
        let args = ["sql", "SELECT 1 AS x", "--out", "one.csv"];
        text(&stack.command("./bigbrotr", &args).output().unwrap(), "sql");
    };
    until("the events of Docker are heard", || {
        export();
        made() > 0
    });
    let before = made();
    let reads = [
        (&["status", "--json"][..], &[0, 3][..]),
        (&["sql", "SELECT count() FROM bb.events"], &[0]),
        (&["health", "serve"], &[0]),
        (&["completions", "bash"], &[0]),
        (&["--version"], &[0]),
        (&["statz"], &[2]),
        (&["relay", "foo"], &[2]),
    ];
    std::thread::scope(|threads| {
        for (args, codes) in std::iter::repeat_n(reads, 4).flatten() {
            threads.spawn(move || {
                let out = stack.command("./bigbrotr", args).output().unwrap();
                let said = String::from_utf8_lossy(&out.stderr);
                let code = out.status.code().unwrap();
                assert!(codes.contains(&code), "{args:?}: {code} {said}");
            });
        }
    });
    export();
    until("the last one is heard", || made() > before);
    events.kill().unwrap();
    events.wait().unwrap();
    assert_eq!(made(), before + 1, "a read started a container");
    let file = fs::read_to_string(stack.dir.join("one.csv")).unwrap();
    assert_eq!(file, "\"x\"\r\n1\r\n");
}

/// The programs that run in the container of the service `reader`.
fn programs(stack: &Stack) -> Vec<String> {
    let top = text(&stack.compose(&["top", "reader"]), "top");
    let lines = top.lines().filter(|l| l.contains("bigbrotr "));
    lines.map(str::to_owned).collect()
}

/// `./bigbrotr ARGS` as the leader of a process group of its own, as a shell starts it.
fn started(stack: &Stack, args: &[&str]) -> Child {
    let mut command = stack.command("./bigbrotr", args);
    let command = command
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().unwrap()
}

fn kill(args: &[&str]) {
    let done = Command::new("kill").args(args).status().unwrap();
    assert!(done.success(), "kill {args:?}");
}

/// Property: a read ends with its caller, also when the caller and all that it started get a `kill -9`, and when the
/// wrapper alone gets it: nothing but the program of the service runs in its container.
fn a_killed_read_ends(stack: &Stack) {
    let long = "SELECT max(number) FROM numbers(1000000000000000)";
    let ends = [
        ("-KILL", true, None),
        ("-KILL", false, None),
        ("-HUP", true, Some(129)),
        ("-TERM", false, Some(143)),
        ("-INT", true, Some(130)),
    ];
    let mut reads = ends.map(|_| started(stack, &["sql", long]));
    until("the reads run", || {
        let programs = programs(stack);
        programs.iter().filter(|p| p.contains("numbers(")).count() == ends.len()
    });
    for ((signal, group, _), read) in ends.iter().zip(&reads) {
        let of = if *group { "-" } else { "" };
        kill(&[signal, "--", &format!("{of}{}", read.id())]);
    }
    for ((signal, _, code), read) in ends.iter().zip(&mut reads) {
        assert_eq!(read.wait().unwrap().code(), *code, "{signal}");
    }
    until("the reads end", || programs(stack).len() == 1);
    let running = "SELECT count() FROM system.processes WHERE user = 'reader'";
    until("ClickHouse ends its statement", || {
        stack.admin(running) == "0\n"
    });
}

/// Property: an answer that is larger than every pipe on its way comes whole, also to a program that is slow to take it; and
/// a read that does not fit in the memory of `reader` gives no row, ends with 1 and says so. Source of truth: the numbers
/// in the rows, the name that ClickHouse has for that refusal.
fn an_answer_is_whole_or_says_why(stack: &Stack) {
    let long = "SELECT number, repeat('x', 100) AS text FROM numbers(50000) ORDER BY number";
    let slow = "./bigbrotr sql \"$1\" | { sleep 2; cat; }";
    let out = stack.command("sh", &["-c", slow, "sh", long]).output();
    let rows = text(&out.unwrap(), "a long answer");
    let number = |row: &str| {
        let row: Value = serde_json::from_str(row).expect("a whole row");
        let number = row["number"].to_string();
        number.trim_matches('"').parse::<usize>().unwrap()
    };
    assert!(rows.lines().map(number).eq(0..50_000));

    let wide = "SELECT uniqExact(number) AS n FROM numbers(1000000000000)";
    let out = stack
        .command("./bigbrotr", &["sql", wide])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(
        out.stdout.is_empty() && said.contains("MEMORY_LIMIT_EXCEEDED"),
        "{said}"
    );
}

/// The command in a part of a line that a screen prints, from the name of the program to the end of the part.
fn printed(part: &str) -> Option<&str> {
    let at = part.find("bigbrotr ")?;
    let before = part[..at].strip_suffix("./").unwrap_or(&part[..at]);
    let stands_alone = before.is_empty() || before.ends_with(' ');
    let has_a_word = part[at + "bigbrotr ".len()..].starts_with(|c: char| c.is_ascii_lowercase());
    (stands_alone && has_a_word).then(|| &part[before.len()..])
}

/// Property: a command that a screen prints runs as it is printed, in a shell in the install folder. Left out: one with a
/// place for a name, and one that never ends.
fn a_printed_command_runs(stack: &Stack) {
    let screens = [
        "status",
        "status collect",
        "status history",
        "status relays",
        "status census",
        "status disk",
        "installation",
        "settings",
        "keep",
        "key",
        "backup",
        "notify",
    ];
    let mut commands = BTreeSet::new();
    for screen in screens {
        let screen: Vec<&str> = screen.split(' ').collect();
        let out = stack.command("./bigbrotr", &screen).output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        let said = String::from_utf8(said).unwrap();
        let parts = said.lines().flat_map(|line| line.split('\t'));
        commands.extend(parts.filter_map(printed).map(str::to_owned));
    }
    commands.retain(|c| !c.contains('<') && !c.contains("--watch"));
    assert!(commands.len() > 5, "{commands:?}");
    for command in &commands {
        let out = stack.command("sh", &["-c", command]).output().unwrap();
        let code = out.status.code();
        let said = String::from_utf8_lossy(&out.stderr);
        // 3: it says that something is late, as on every new installation.
        assert!(matches!(code, Some(0 | 3)), "{command}: {code:?} {said}");
    }
}

/// The containers of the commands of this installation, each with its state.
fn own_containers(stack: &Stack) -> Vec<String> {
    let name = format!("name={}-cli-run", stack.project());
    let format = "{{.Names}} {{.State}}";
    let all = docker(&["ps", "--all", "--filter", &name, "--format", format]);
    all.lines().map(str::to_owned).collect()
}

/// Property: a command in a container of its own ends as at Ctrl-C when its terminal closes, when it is killed and at
/// Ctrl-C, and its container goes; one with a name that is near to it stays.
fn a_closed_terminal_leaves_no_container(stack: &Stack) {
    let near = format!("{}-cli-run-near", stack.project());
    let run = ["run", "-d", "--rm", "--name", &near, "--network", "none"];
    let sleeps = ["--entrypoint", "sleep", BASE, "600"];
    docker(&[&run[..], &sleeps].concat());
    let signals = ["-HUP", "-TERM", "-INT"];
    let mut commands = signals.map(|_| started(stack, &["status", "--watch"]));
    until("the commands run", || {
        let all = own_containers(stack);
        all.iter().filter(|l| l.ends_with(" running")).count() == signals.len() + 1
    });
    for (signal, command) in signals.iter().zip(&commands) {
        kill(&[signal, "--", &format!("-{}", command.id())]);
    }
    let ends = commands
        .each_mut()
        .map(|command| command.wait().unwrap().code());
    until("their containers are gone", || {
        own_containers(stack) == [format!("{near} running")]
    });
    docker(&["kill", &near]);
    assert_eq!(ends, [Some(129), Some(143), Some(130)]);
}

/// `./bigbrotr ARGS` on a terminal, with `answer` typed when its question is there: its exit code.
fn answered(stack: &Stack, args: &str, answer: &[u8]) -> Option<i32> {
    let line = format!("./bigbrotr {args}");
    let mut script = stack.command("script", &["-qec", &line, "/dev/null"]);
    script.env("TERM", "xterm").stdin(Stdio::piped());
    let mut child = script.stdout(Stdio::piped()).spawn().unwrap();
    let (mut typed, mut shown) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let mut said = Vec::new();
    while !String::from_utf8_lossy(&said).contains("confirm: ") {
        let mut byte = [0];
        let n = shown.read(&mut byte).unwrap();
        assert_eq!(n, 1, "{}", String::from_utf8_lossy(&said));
        said.push(byte[0]);
    }
    typed.write_all(answer).unwrap();
    std::io::copy(&mut shown, &mut std::io::sink()).unwrap();
    child.wait().unwrap().code()
}

/// Property: a command that writes asks its question on the terminal of the person and reads the answer there: Ctrl-C ends
/// it with 130 and changes nothing, the name does it. A caller that has closed its stdin gets its answers too.
fn a_question_on_a_terminal(stack: &Stack) {
    let run = |args: &[&str]| {
        let out = stack.command("./bigbrotr", args).output().unwrap();
        text(&out, args[0])
    };
    run(&["token", "new", "visitor"]);
    let is_there = || run(&["token"]).contains("visitor");
    assert_eq!(answered(stack, "token remove visitor", b"\x03"), Some(130));
    assert!(is_there());
    let code = answered(stack, "token remove visitor", b"visitor\r");
    assert_eq!(code, Some(0));
    assert!(!is_there());
    for args in ["status --json", "settings"] {
        let closed = format!("./bigbrotr {args} <&-");
        let out = stack.command("sh", &["-c", &closed]).output().unwrap();
        // `status` ends with the code of what it found.
        assert!(!out.stdout.is_empty(), "{args}");
    }
    assert_eq!(own_containers(stack), Vec::<String>::new());
}

/// Property: after an edit of `bigbrotr.toml` each read says that the services do not run it yet, and after `apply` no
/// more: they answer with it.
fn an_edit_waits_for_apply(stack: &Stack) {
    let run = |args: &[&str]| {
        let out = stack.command("./bigbrotr", args).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let current = || {
        let doc: Value = serde_json::from_str(&run(&["status", "--json"])).unwrap();
        doc["generated_current"].clone()
    };
    assert_eq!(current(), true);
    let file = stack.dir.join("bigbrotr.toml");
    let before = fs::read_to_string(&file).unwrap();
    let line = "# name = \"\"";
    assert!(before.contains(line), "{before}");
    fs::write(&file, before.replace(line, "name = \"Edited\"")).unwrap();
    assert_eq!(current(), false);
    assert!(run(&["status"]).contains("./bigbrotr apply"));
    run(&["apply"]);
    until("the services run the edit", || current() == true);
    assert!(run(&["installation"]).contains("Edited"));
}

/// Property: a second folder with the project name of the first is refused before it touches it, and the way forward makes
/// it an installation of its own.
fn a_project_of_another_folder(stack: &Stack) {
    let other = stack.dir.with_file_name("other");
    fs::create_dir(&other).unwrap();
    for name in [
        "bigbrotr",
        "compose.yaml",
        "compose.override.yaml",
        "bigbrotr.toml",
        "deploy",
        "secrets",
    ] {
        let from = stack.dir.join(name);
        let copied = Command::new("cp").arg("-a").arg(from).arg(&other).status();
        assert!(copied.unwrap().success());
    }
    let before = stack.container("reader");
    let there = |line: &str| {
        let mut call = stack.command("sh", &["-c", line]);
        call.current_dir(&other).output().unwrap()
    };
    let out = there("./bigbrotr apply");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    let folder = fs::canonicalize(&stack.dir).unwrap();
    let of = format!("another installation, in {}", folder.display());
    assert!(said.contains(&of), "{said}");

    // The two lines that it gives.
    let project = stack.project();
    let new = format!("project = \"{project}2\"");
    assert!(said.contains(&new), "{said}");
    let then = said.lines().find_map(|l| l.trim().strip_prefix("then: "));
    let file = other.join("bigbrotr.toml");
    let settings = fs::read_to_string(&file).unwrap();
    let old = format!("project = \"{project}\"");
    assert!(settings.contains(&old), "{settings}");
    fs::write(&file, settings.replace(&old, &new)).unwrap();
    let done = there(&format!("{} --no-start", then.unwrap()));
    let down = there("docker compose --profile '*' down --volumes");
    text(&done, "apply");
    text(&down, "down");
    let made = fs::read_to_string(other.join(Path::new("compose.yaml"))).unwrap();
    assert!(made.contains(&format!("\nname: {project}2\n")), "{made}");
    assert_eq!(stack.container("reader"), before);
}

/// Property: serve gives the page that says what is wrong as soon as PostgreSQL is there, and stays; and when ClickHouse is
/// back each role goes on by itself. Source of truth: a browser of this host, and Docker.
fn the_roles_start_before_their_engines(stack: &Stack) {
    let compose = |args: &[&str]| text(&stack.compose(args), args[0]);
    let roles = ["collect", "census", "maintain", "serve"];
    let engines = ["clickhouse", "postgres"];
    let shell = |line: &str| {
        let out = stack.command("sh", &["-c", line]).output().unwrap();
        text(&out, line)
    };
    let link = shell("./bigbrotr login-link | grep -o 'http://[^ ]*' | head -n 1");
    shell(&format!(
        "curl -fsSL -c cookies -o page \"{}\"",
        link.trim()
    ));
    let (site, _) = link.split_once("/login").unwrap();
    let wait = "--retry 120 --retry-delay 1 --retry-all-errors";
    let page = format!("curl -fsS -b cookies {wait} {site}/installation");
    let is_away = || shell(&page).contains("Database of the events");
    let restarts = || stack.inspect("serve")["RestartCount"].clone();
    assert!(!is_away());

    compose(&[&["stop"][..], &roles, &engines].concat());
    // `start` would start ClickHouse too, before PostgreSQL.
    let alone = |services: &[&str]| compose(&[&["up", "-d", "--no-deps"][..], services].concat());
    alone(&roles);
    alone(&["postgres"]);
    assert!(is_away());
    let before = restarts();
    compose(&["start", "clickhouse"]);
    for role in roles {
        until(&format!("{role} is healthy"), || {
            stack.inspect(role)["State"]["Health"]["Status"] == "healthy"
        });
    }
    until("the page has the record again", || !is_away());
    assert_eq!(restarts(), before);
}
