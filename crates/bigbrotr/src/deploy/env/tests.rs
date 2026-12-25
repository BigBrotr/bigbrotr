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
/// docs/spec/deploy.md#engine-settings: PostgreSQL has the same settings at every size, those of its part, ClickHouse and
/// collect get together the cores of the installation, and each threshold of the merge tree is at most the slots of its
/// pool, two for a thread, without which ClickHouse does not start. One core is the least; a number over the cores of
/// the machine is refused. Source of truth: the numbers here, computed by hand from that table.
#[test]
fn engine_settings_follow_the_machine() {
    // 256 MiB: an eighth, a 16th and a 256th.
    const POSTGRES: &str = "  postgres:\n    command: [postgres, -c, shared_buffers=32MB, -c, maintenance_work_mem=16384kB, \
                            -c, work_mem=1024kB, -c, hash_mem_multiplier=1, -c, max_connections=50, \
                            -c, backend_flush_after=256kB, -c, autovacuum_max_workers=2, -c, max_parallel_workers_per_gather=0, -c, jit=off]\n";
    let of = |files: &[Planned], path: &str| -> String {
        let file = files.iter().find(|f| f.path == path);
        file.unwrap_or_else(|| panic!("{path}")).text.clone()
    };
    let auto = "\"auto\"";
    for (memory, cores, machine, cpus, threads, thresholds, marks) in [
        // 1,434,299,808 / 8: the ClickHouse part of the smallest memory.
        (
            3,
            auto,
            4,
            ["2.25", "0.75"],
            3,
            [3, 1, 4],
            Some(179_287_476),
        ),
        (
            3,
            auto,
            28,
            ["20.25", "6.75"],
            4,
            [5, 2, 6],
            Some(179_287_476),
        ),
        (6, auto, 4, ["2.25", "0.75"], 3, [3, 1, 4], Some(256 << 20)),
        (24, auto, 4, ["2.25", "0.75"], 3, [3, 1, 4], None),
        (24, auto, 28, ["20.25", "6.75"], 16, [20, 8, 25], None),
        (24, "2", 28, ["1.50", "0.50"], 2, [2, 1, 3], None),
        (11, "4", 4, ["3.00", "1.00"], 4, [5, 2, 6], Some(256 << 20)),
        (11, auto, 1, ["0.75", "0.25"], 2, [2, 1, 3], Some(256 << 20)),
        (11, auto, 2, ["0.75", "0.25"], 2, [2, 1, 3], Some(256 << 20)),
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
        assert_eq!(value("max_concurrent_queries"), marks.map(|_| 20), "{case}");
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
