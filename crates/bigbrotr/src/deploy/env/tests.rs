use super::*;
use crate::date::Date;

/// The generated files of an install folder with `keys` in `[resources]`, on a machine of `machine` cores.
fn planned(keys: &str, machine: u64) -> Result<Vec<Planned>, Refusal> {
    let text = format!("[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\n{keys}\n");
    let list = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://relay.example.com  # 0.178 1\n";
    let seeds = crate::config::seeds::parse(list).unwrap();
    let checked = crate::config::check_text(text, Date::new(2026, 12, 23).unwrap(), &seeds);
    let env = "BIGBROTR_DATA=./data\nBIGBROTR_UID=1000\nBIGBROTR_GID=1000\n";
    plan(Input {
        read: Vec::new(),
        env: DotEnv::parse(env.to_owned()).ok().unwrap(),
        toml: Toml::of(&checked).unwrap(),
        made: Vec::new(),
        admin: String::new(),
        npub: None,
        notify: false,
        heartbeat: false,
        backup_credentials: false,
        own_compose: false,
        cores: machine,
    })
    .map(|plan| plan.files)
}

/// Property: the settings of the engines follow `memory` and the cores of the machine, by the table of
/// docs/spec/deploy.md#engine-settings: at each size PostgreSQL's buffers and one sort fit its share, ClickHouse and
/// collect get together the cores of the installation, and each threshold of the merge tree is at most the slots of its
/// pool, two for a thread, without which ClickHouse does not start. One core is the least; a number over the cores of
/// the machine is refused. Source of truth: the numbers here, computed by hand from that table.
#[test]
fn engine_settings_follow_the_machine() {
    let of = |files: &[Planned], path: &str| -> String {
        let file = files.iter().find(|f| f.path == path);
        file.unwrap_or_else(|| panic!("{path}")).text.clone()
    };
    for (memory, cores, machine, cpus, threads, thresholds, buffers, sort) in [
        (6, "\"auto\"", 4, ["2.25", "0.75"], 3, [3, 1, 4], 27, 1_763),
        (
            6,
            "\"auto\"",
            28,
            ["20.25", "6.75"],
            4,
            [5, 2, 6],
            27,
            1_763,
        ),
        (
            24,
            "\"auto\"",
            4,
            ["2.25", "0.75"],
            3,
            [3, 1, 4],
            156,
            10_003,
        ),
        (
            24,
            "\"auto\"",
            28,
            ["20.25", "6.75"],
            16,
            [20, 8, 25],
            156,
            10_003,
        ),
        (24, "2", 28, ["1.50", "0.50"], 2, [2, 1, 3], 156, 10_003),
        (11, "4", 4, ["3.00", "1.00"], 4, [5, 2, 6], 63, 4_052),
        (11, "\"auto\"", 1, ["0.75", "0.25"], 2, [2, 1, 3], 63, 4_052),
        (11, "\"auto\"", 2, ["0.75", "0.25"], 2, [2, 1, 3], 63, 4_052),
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
        let command = format!(
            "  postgres:\n    command: [postgres, -c, shared_buffers={buffers}MB, -c, work_mem={sort}kB, -c, bigbrotr.applied="
        );
        assert!(compose.contains(&command), "{case}: {compose}");
        let share: u64 = (memory * 1_000_000_000 - 2 * (1 << 30)) * 3 / 100;
        assert!((buffers << 20) + (sort << 10) < share, "{case}: {share}");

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
        let small = memory < 16;
        assert_eq!(
            value("mark_cache_size"),
            small.then_some(256 << 20),
            "{case}"
        );
        assert_eq!(
            value("max_concurrent_queries"),
            small.then_some(20),
            "{case}"
        );
    }
    let refused = planned("memory = \"11GB\"\ncores = 5", 4).err().unwrap();
    assert!(
        refused
            .what
            .contains("cores = 5 is more than the 4 of this machine"),
        "{}",
        refused.what
    );
}
