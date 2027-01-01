use clap::CommandFactory;

use super::*;
use crate::date::Date;

/// What `config env` makes of an install folder with `keys` at the end of its `bigbrotr.toml` and `env` at the end of
/// its `.env`, on a machine of `machine` cores.
fn plan_of(keys: &str, env: &str, machine: u64) -> Result<Plan, Refusal> {
    let text = format!("[collect]\nrelays = [\"wss://relay.example.com\"]\n{keys}\n");
    plan_of_file(text, env, machine)
}

fn plan_of_file(text: String, env: &str, machine: u64) -> Result<Plan, Refusal> {
    let list = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://relay.example.com  # 0.178 1\n";
    let seeds = crate::config::seeds::parse(list).unwrap();
    let checked = crate::config::check_text(text, Date::new(2026, 12, 23).unwrap(), &seeds);
    let env = format!("BIGBROTR_DATA=./data\nBIGBROTR_UID=1000\nBIGBROTR_GID=1000\n{env}");
    plan(Input {
        read: Vec::new(),
        env: DotEnv::parse(env).ok().unwrap(),
        toml: Toml::of(&checked).unwrap(),
        made: Vec::new(),
        passwords: ["admin"]
            .into_iter()
            .chain(USERS)
            .map(|user| (user, String::new()))
            .collect(),
        npub: None,
        notify: false,
        heartbeat: false,
        backup_credentials: false,
        own_compose: false,
        cores: machine,
    })
}

/// The generated files with `keys` in `[resources]`.
fn planned(keys: &str, machine: u64) -> Result<Vec<Planned>, Refusal> {
    plan_of(&format!("[resources]\n{keys}"), "", machine).map(|plan| plan.files)
}

/// Property: the wrapper gives each command of `OWN` a container of its own, and a read and a word that is no command the
/// service `reader`, wherever a global option stands, in each of its forms, also one with its value in a word of its own;
/// with a file of the caller each one has a container of its own. No group of commands has an option with a value. Source
/// of truth: the options that the program reads, docs/spec/cli.md#rules, and docs/spec/deploy.md#wrapper.
#[test]
fn a_global_option_moves_no_command() {
    let files = planned("memory = \"11GB\"", 4).ok().unwrap();
    let wrapper = files.iter().find(|file| file.path == WRAPPER);
    let (_, choice) = wrapper.unwrap().text.split_once("\nwords=\n").unwrap();
    let (choice, _) = choice.split_once("\n# The last config env").unwrap();
    let script = format!("words=\n{choice}\necho \"$reads\"");
    let runs_in = |args: &[&str]| {
        let mut sh = std::process::Command::new("sh");
        let out = sh.args(["-c", &script, "bigbrotr"]).args(args).output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    };
    let own = OWN.iter().flat_map(|(_, commands)| *commands);
    let own = own.map(|command| (*command, "\n"));
    let reads = ["status", "relay show", "statz", "config chek"].map(|command| (command, "yes\n"));

    let cli = crate::cli::Cli::command();
    // `relay URL --since 7d` is a place, and its options never stand before `relay add`
    let groups = cli.get_subcommands().filter(|c| c.has_subcommands());
    for group in groups.filter(|c| !c.is_args_conflicts_with_subcommands_set()) {
        let mut options = group.get_arguments();
        let with_value = options.find(|option| option.get_action().takes_values());
        assert!(with_value.is_none(), "{} {with_value:?}", group.get_name());
    }
    // each form of each option, and whether it names a file
    let mut forms: Vec<(Vec<String>, bool)> = Vec::new();
    for option in cli.get_arguments().filter(|option| option.is_global_set()) {
        let is_file = option.get_id() == "config";
        let long = format!("--{}", option.get_long().unwrap());
        let short = option.get_short().map(|short| format!("-{short}"));
        if option.get_action().takes_values() {
            let value = if is_file { "own.toml" } else { "never" };
            forms.push((vec![format!("{long}={value}")], is_file));
            forms.push((vec![long, value.to_owned()], is_file));
            if let Some(short) = short {
                forms.push((vec![format!("{short}{value}")], is_file));
                forms.push((
                    vec![format!("-q{}", &short[1..]), value.to_owned()],
                    is_file,
                ));
                forms.push((vec![short, value.to_owned()], is_file));
            }
        } else {
            forms.push((vec![long], is_file));
            forms.extend(short.map(|short| (vec![short], is_file)));
        }
    }
    assert_eq!(forms.len(), 12, "{forms:?}");
    for (command, want) in own.chain(reads) {
        let words: Vec<&str> = command.split(' ').collect();
        for (option, is_file) in &forms {
            let option: Vec<&str> = option.iter().map(String::as_str).collect();
            let before = [&option[..], &words].concat();
            let between = [&words[..1], &option, &words[1..]].concat();
            let after = [&words[..], &option].concat();
            for args in [before, between, after] {
                let want = if *is_file { "no\n" } else { want };
                assert_eq!(runs_in(&args), want, "{args:?}");
            }
        }
    }
}

/// Property: the limits of ClickHouse and collect in `.env` are those of the table by the relays, at each size and each
/// number of relays, and those of the other services are the same at all of them. A `clickhouse` by hand keeps its part,
/// and collect has what the table says. Source of truth: the tables of docs/spec/config.md#shares.
#[test]
fn memory_goes_where_it_is_used() {
    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/config.md"
    ))
    .unwrap();
    let (_, table) = spec.split_once("<a id=\"parts-by-relays\"></a>").unwrap();
    let rows: Vec<Vec<&str>> = table
        .lines()
        .skip(4)
        .take_while(|line| line.starts_with('|'))
        .map(|line| line.trim_matches('|').split('|').map(str::trim).collect())
        .collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    let list = |n: usize| {
        let urls = (0..n).map(|i| format!("\"wss://r{i}.example.com\""));
        format!("[{}]", urls.collect::<Vec<_>>().join(", "))
    };
    let relays = [list(1), list(100), list(2_000), "\"discovered\"".to_owned()];
    let limits = |relays: &str, memory: &str, by_hand: &str| {
        let text = format!(
            "[collect]\nrelays = {relays}\n[resources]\nmemory = {memory}\n{by_hand}\n[search]\nenabled = false\n"
        );
        let plan = plan_of_file(text, "", 4).unwrap_or_else(|r| panic!("{memory}: {}", r.what));
        [
            "CLICKHOUSE",
            "COLLECT",
            "POSTGRES",
            "SERVE",
            "CENSUS",
            "MAINTAIN",
        ]
        .map(|service| {
            let (_, rest) = plan.env.split_once(&format!("{LIMIT}{service}=")).unwrap();
            let bytes: String = rest.chars().take_while(char::is_ascii_digit).collect();
            bytes.parse::<u64>().unwrap()
        })
    };
    let gb = |bytes: u64| crate::render::form::gb(bytes);
    for row in &rows {
        let memory = row[0].trim_matches('`');
        for (relays, want) in relays.iter().zip(&row[1..]) {
            let [clickhouse, collect, others @ ..] = limits(relays, memory, "");
            assert_eq!(format!("{} + {} GB", gb(clickhouse), gb(collect)), *want);
            assert_eq!(others, [256 << 20, 256 << 20, 128 << 20, 64 << 20]);
        }
    }
    let by_hand = "memory_parts = { clickhouse = \"9GB\" }";
    let [clickhouse, collect, ..] = limits(&relays[1], "\"64GB\"", by_hand);
    assert_eq!(
        (gb(clickhouse), gb(collect)),
        ("9.00".into(), "5.61".into())
    );
}

/// Property: a change that gives an engine another start changes the hash of that engine, so `status` names it as not
/// applied before `docker compose up -d` stops it; a change that Compose does not make it again for changes neither.
/// Source of truth: the lines of each engine in the release `compose.yaml` (docs/spec/deploy.md#compose-yaml), and that
/// ClickHouse reads `users.d` again while it runs (docs/spec/deploy.md#engine-settings).
#[test]
fn an_engine_is_applied_by_what_it_starts_with() {
    let (small, large) = (
        "[resources]\nmemory = \"11GB\"",
        "[resources]\nmemory = \"24GB\"",
    );
    let hashes = |keys: &str, env: &str| {
        let plan = plan_of(keys, env, 4).unwrap_or_else(|_| panic!("{keys} {env}"));
        [Service::Clickhouse, Service::Postgres].map(|engine| {
            let hash = plan.hashes.iter().find(|(s, _)| *s == engine);
            hash.unwrap().1.clone()
        })
    };
    let is = hashes(small, "");
    for (keys, env, changed) in [
        (small, "", [false, false]),
        // PostgreSQL has the same part at each memory (docs/spec/config.md#shares).
        (large, "", [true, false]),
        (
            "[resources]\nmemory = \"11GB\"\n[resources.memory_parts]\npostgres = \"512MB\"",
            "",
            [true, true],
        ),
        (small, "BIGBROTR_SQL_PORT=8124\n", [true, false]),
        (small, "BIGBROTR_MTU=1400\n", [true, true]),
        (small, "BIGBROTR_HTTP_PORT=7071\n", [false, false]),
        (
            "networks = [\"clearnet\"]\n[resources]\nmemory = \"11GB\"",
            "",
            [false, false],
        ),
    ] {
        let now = hashes(keys, env);
        let differs = [now[0] != is[0], now[1] != is[1]];
        assert_eq!(differs, changed, "{keys} {env}");
    }
}

/// Property: the settings of the engines follow `memory` and the cores of the machine, by the table of
/// docs/spec/deploy.md#engine-settings: PostgreSQL has the same settings at every size, those of its part, ClickHouse and
/// collect get together the cores of the installation, and each threshold of the merge tree is at most the slots of its
/// pool, two for a thread, without which ClickHouse does not start. One core is the least; a number over the cores of
/// the machine is refused. The statements at one time are the 40 places that no part of memory moves, with those of the
/// two reader users: half of the part over 256 MiB, from 4 to 16, and an eighth of it over 128 MiB, from 2 to 8. Source of
/// truth: the numbers here, computed by hand from that table.
#[test]
fn engine_settings_follow_the_machine() {
    // 256 MiB: an eighth, a 16th and a 256th.
    const POSTGRES: &str = "  postgres:\n    command: [postgres, -c, shared_buffers=32MB, -c, maintenance_work_mem=16384kB, \
                            -c, work_mem=1024kB, -c, hash_mem_multiplier=1, -c, max_connections=50, \
                            -c, backend_flush_after=256kB, -c, autovacuum_max_workers=2, -c, max_parallel_workers_per_gather=0, -c, jit=off, -c, bigbrotr.applied=";
    let of = |files: &[Planned], path: &str| -> String {
        let file = files.iter().find(|f| f.path == path);
        file.unwrap_or_else(|| panic!("{path}")).text.clone()
    };
    let auto = "\"auto\"";
    for (memory, cores, machine, cpus, threads, thresholds, marks, statements) in [
        // 1,434,299,808 / 8: the ClickHouse part of the smallest memory.
        (
            3,
            auto,
            4,
            ["2.25", "0.75"],
            3,
            [3, 1, 4],
            Some(179_287_476),
            46,
        ),
        (
            3,
            auto,
            28,
            ["20.25", "6.75"],
            4,
            [5, 2, 6],
            Some(179_287_476),
            46,
        ),
        (
            6,
            auto,
            4,
            ["2.25", "0.75"],
            3,
            [3, 1, 4],
            Some(256 << 20),
            49,
        ),
        (24, auto, 4, ["2.25", "0.75"], 3, [3, 1, 4], None, 64),
        (24, auto, 28, ["20.25", "6.75"], 16, [20, 8, 25], None, 64),
        (24, "2", 28, ["1.50", "0.50"], 2, [2, 1, 3], None, 64),
        (
            11,
            "4",
            4,
            ["3.00", "1.00"],
            4,
            [5, 2, 6],
            Some(256 << 20),
            58,
        ),
        (
            11,
            auto,
            1,
            ["0.75", "0.25"],
            2,
            [2, 1, 3],
            Some(256 << 20),
            58,
        ),
        (
            11,
            auto,
            2,
            ["0.75", "0.25"],
            2,
            [2, 1, 3],
            Some(256 << 20),
            58,
        ),
    ] {
        let case = format!("{memory}GB, cores = {cores} of {machine}");
        let keys = format!("memory = \"{memory}GB\"\ncores = {cores}");
        let files = planned(&keys, machine).unwrap_or_else(|_| panic!("{case}"));
        let compose = of(&files, COMPOSE);
        for (service, limit) in ["clickhouse", "collect"].into_iter().zip(cpus) {
            let start = format!("  {service}:\n    cpus: {limit}\n");
            assert!(compose.contains(&start), "{case}: {compose}");
        }
        assert_eq!(compose.matches("cpus: ").count(), 2, "{case}");
        assert!(compose.contains(POSTGRES), "{case}: {compose}");

        let xml = of(&files, "deploy/clickhouse/config.d/machine.xml");
        let value = |name: &str| -> Option<u64> {
            let (_, rest) = xml.split_once(&format!("<{name}>"))?;
            rest.split_once("</")?.0.parse().ok()
        };
        assert_eq!(
            value("background_pool_size"),
            Some(threads),
            "{case}: {xml}"
        );
        let entries = "number_of_free_entries_in_pool_to";
        let names = [
            "execute_mutation",
            "lower_max_size_of_merge",
            "execute_optimize_entire_partition",
        ];
        for (name, slots) in names.into_iter().zip(thresholds) {
            assert_eq!(
                value(&format!("{entries}_{name}")),
                Some(slots),
                "{case}: {name}"
            );
            assert!(slots <= 2 * threads, "{case}: {name}");
        }
        assert_eq!(value("mark_cache_size"), marks, "{case}");
        assert_eq!(value("max_concurrent_queries"), Some(statements), "{case}");
    }
    // A part by hand moves the settings of its engine.
    let keys = "memory = \"11GB\"\nmemory_parts = { postgres = \"1GiB\", clickhouse = \"2GiB\" }";
    let files = planned(keys, 4).unwrap_or_else(|_| panic!("{keys}"));
    let compose = of(&files, COMPOSE);
    for setting in [
        "shared_buffers=128MB",
        "maintenance_work_mem=65536kB",
        " work_mem=4096kB",
    ] {
        assert!(compose.contains(setting), "{setting}: {compose}");
    }
    let xml = of(&files, "deploy/clickhouse/config.d/machine.xml");
    assert!(
        xml.contains("<mark_cache_size>268435456</mark_cache_size>"),
        "{xml}"
    );
    let refused = planned("memory = \"11GB\"\ncores = 5", 4).err().unwrap();
    assert!(
        refused
            .what
            .contains("cores = 5 is more than the 4 of this machine"),
        "{}",
        refused.what
    );
}

/// Property: ClickHouse gets the limits of the reads and of the jobs for the part of the memory and the cores that it has
/// here, 21 of 28. Source of truth: the part of `memory = "11GB"` in docs/spec/deploy.md#compose, 6,954,299,809 B, and
/// the rules of docs/spec/flow.md#reader-limits and #jobs-limits by hand.
#[test]
fn clickhouse_has_the_limits_of_its_part() {
    let files = planned("memory = \"11GB\"", 28).ok().unwrap();
    let access = files.iter().find(|file| file.path.ends_with("/access.xml"));
    let access = access.unwrap();
    assert_eq!(access.mode, 0o600);
    for limit in [
        "PROFILE bb_reader SETTINGS readonly = 2, max_execution_time = 600 MIN 1 MAX 3600, max_memory_usage = 1738574952 \
         CONST, max_memory_usage_for_user = 3477149904 CONST, max_threads = 10 MIN 1 MAX 10,",
        "PROFILE bb_jobs SETTINGS max_memory_usage = 2318099936,",
        "WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = 10;",
        "WORKLOAD jobs IN all SETTINGS priority = 2, max_concurrent_threads = 5;",
    ] {
        assert!(access.text.contains(limit), "{limit}: {}", access.text);
    }
}
