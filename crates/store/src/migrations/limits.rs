//! The reader limits of docs/spec/flow.md#reader-limits: the memory of one reader query, the memory of all queries of
//! one reader user, the reader concurrency and the CPU share of reads follow the ClickHouse share of `memory` and the
//! cores. The user step of `migrate` writes them into the profile `bb_reader` and the workload `reads` at each start,
//! after it made the users again (`users::set_users`), so a resize or a restore takes the new values at the next start.
//!
//! The profile and the workload are global on the engine. A run with no share from the binary writes no limit and
//! keeps the values of `0006_reader.sql`; `TempDb` runs no user step, so the test databases that migrate at once on the
//! shared engine never write other values (docs/spec/code.md#isolation).

use crate::{Error, ch_error};

/// The memory cap of one reader query, the start value of `0006_reader.sql`.
const QUERY_CAP: u64 = 4_000_000_000;

/// The memory of one small read, 256 MiB (start value): the least memory of one query, and the memory of all reader
/// queries over this is the concurrency.
const SMALL_READ: u64 = 256 * 1024 * 1024;

/// The bounds of the reader concurrency: the 16 of `0006_reader.sql`, and 4 so that the operator and serve each keep
/// a query on the smallest machine (start values).
const MIN_QUERIES: u64 = 4;
const MAX_QUERIES: u64 = 16;

/// What the limits follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Machine {
    /// The ClickHouse share of `[resources] memory` in bytes (docs/spec/config.md#shares).
    pub clickhouse_share: u64,
    /// The cores of the process that runs `migrate`: its cgroup and its CPU set.
    pub cores: u64,
}

impl Machine {
    /// `clickhouse_share` at the cores that this process may use (`available_parallelism` reads the CPU set and the
    /// cgroup quota); 1 when they cannot be read.
    pub fn here(clickhouse_share: u64) -> Machine {
        let cores = std::thread::available_parallelism()
            .map_or(1, |n| u64::try_from(n.get()).unwrap_or(u64::MAX));
        Machine {
            clickhouse_share,
            cores,
        }
    }
}

/// The values that the user step writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReaderLimits {
    /// `max_memory_usage` of `bb_reader`: one query.
    query_bytes: u64,
    /// `max_memory_usage_for_user` of `bb_reader`: all queries of one reader user at once.
    user_bytes: u64,
    /// `max_concurrent_queries_for_user` of `bb_reader`.
    queries: u64,
    /// `max_concurrent_threads` of the workload `reads`.
    threads: u64,
}

impl ReaderLimits {
    /// The formulas of docs/spec/flow.md#reader-limits: per query min(4 GB, share / 4), at least 256 MiB; all queries
    /// share / 2, at least one query; the concurrency all queries / 256 MiB, from 4 to 16; the threads cores / 2, at
    /// least 1.
    pub(super) fn of(m: Machine) -> ReaderLimits {
        let query_bytes = (m.clickhouse_share / 4).clamp(SMALL_READ, QUERY_CAP);
        let user_bytes = (m.clickhouse_share / 2).max(query_bytes);
        ReaderLimits {
            query_bytes,
            user_bytes,
            queries: (user_bytes / SMALL_READ).clamp(MIN_QUERIES, MAX_QUERIES),
            threads: (m.cores / 2).max(1),
        }
    }

    /// The profile `bb_reader` with these values: the settings of the statement of `0006_reader.sql` that sets it
    /// whole, in its order, and `max_memory_usage_for_user`. A file never adds settings to a profile that another
    /// statement sets whole (docs/spec/code.md#isolation), so this statement is that file's with the values of this
    /// machine; the test `profile_is_the_file_with_the_derived_values` holds the two together.
    fn profile(&self) -> String {
        format!(
            "ALTER SETTINGS PROFILE bb_reader SETTINGS readonly = 2, max_execution_time = 600 MIN 1 MAX 3600, \
             max_memory_usage = {} CONST, max_memory_usage_for_user = {} CONST, max_threads = 4 CONST, \
             max_concurrent_queries_for_user = {} CONST, use_concurrency_control = 1 CONST, \
             max_result_bytes = 1000000000 CONST, workload = 'reads_operator' CONST",
            self.query_bytes, self.user_bytes, self.queries
        )
    }

    /// The statement `create` of the workload `reads` with this CPU share; with `CREATE`, the text that the engine
    /// keeps in `system.workloads`.
    fn workload(&self, create: &str) -> String {
        format!(
            "{create} WORKLOAD reads IN `all` SETTINGS priority = 1, max_concurrent_threads = {}",
            self.threads
        )
    }
}

/// Writes `limits` into the profile `bb_reader` and the workload `reads` where the engine holds other values. The
/// workload is replaced, not dropped: a query that runs in `reads_operator` meanwhile ends as it would (measured on
/// 26.8.59).
pub(super) async fn set(ch: &clickhouse::Client, limits: &ReaderLimits) -> Result<(), Error> {
    let at = "write the reader limits";
    let held: Vec<(String, String)> = ch
        .query(
            "SELECT assumeNotNull(setting_name), assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_reader' AND writability = 'CONST' AND setting_name IN \
               ('max_memory_usage', 'max_memory_usage_for_user', 'max_concurrent_queries_for_user') \
             ORDER BY setting_name",
        )
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    let want = [
        ("max_concurrent_queries_for_user", limits.queries),
        ("max_memory_usage", limits.query_bytes),
        ("max_memory_usage_for_user", limits.user_bytes),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_string()));
    if held != want {
        ch.query(&limits.profile())
            .execute()
            .await
            .map_err(ch_error(at))?;
    }
    let workload: Option<String> = ch
        .query("SELECT create_query FROM system.workloads WHERE name = 'reads'")
        .fetch_optional()
        .await
        .map_err(ch_error(at))?;
    if workload != Some(limits.workload("CREATE")) {
        ch.query(&limits.workload("CREATE OR REPLACE"))
            .execute()
            .await
            .map_err(ch_error(at))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Machine, ReaderLimits};

    /// A share at which every limit is at its cap: the values of `0006_reader.sql`, and 8 GB for all queries.
    const START_SHARE: u64 = 16_000_000_000;

    /// The ClickHouse share of `memory`: (memory − census 1 GiB − maintain 1 GiB) × 0.62 (docs/spec/config.md#shares).
    fn share(memory: u64) -> u64 {
        (memory - 2 * 1024 * 1024 * 1024) * 62 / 100
    }

    // Property: each limit follows the share and the cores by the formulas of docs/spec/flow.md#reader-limits, with
    // its bounds: the shares of `memory = "6GB"` (2.39 GB, the table of docs/spec/config.md#shares) and `"24GB"`, at
    // 4 and 28 cores; a share so small that share / 4 is below one small read (256 MiB) keeps 256 MiB per query and all
    // queries at least one query; one core keeps one thread; the start share gives the values of 0006_reader.sql.
    // Source of truth: the formulas worked by hand.
    #[test]
    fn limits_follow_the_share_and_the_cores() {
        assert_eq!(share(6_000_000_000), 2_388_560_138);
        let cases = [
            // 597,140,034 per query; 1,194,280,069 / 268,435,456 = 4.4 queries.
            (share(6_000_000_000), 4, (597_140_034, 1_194_280_069, 4, 2)),
            (
                share(6_000_000_000),
                28,
                (597_140_034, 1_194_280_069, 4, 14),
            ),
            // 3,387,140,034 per query; 6,774,280,069 / 268,435,456 = 25.2, so 16.
            (
                share(24_000_000_000),
                4,
                (3_387_140_034, 6_774_280_069, 16, 2),
            ),
            (
                share(24_000_000_000),
                28,
                (3_387_140_034, 6_774_280_069, 16, 14),
            ),
            // 2,744,280,069 / 268,435,456 = 10.2 queries.
            (
                share(11_000_000_000),
                3,
                (1_372_140_034, 2_744_280_069, 10, 1),
            ),
            (START_SHARE, 28, (4_000_000_000, 8_000_000_000, 16, 14)),
            (600_000_000, 1, (268_435_456, 300_000_000, 4, 1)),
            (0, 0, (268_435_456, 268_435_456, 4, 1)),
            (
                u64::MAX,
                u64::MAX,
                (4_000_000_000, u64::MAX / 2, 16, u64::MAX / 2),
            ),
        ];
        for (clickhouse_share, cores, (query_bytes, user_bytes, queries, threads)) in cases {
            assert_eq!(
                ReaderLimits::of(Machine {
                    clickhouse_share,
                    cores
                }),
                ReaderLimits {
                    query_bytes,
                    user_bytes,
                    queries,
                    threads
                },
                "share {clickhouse_share}, cores {cores}"
            );
        }
    }

    // Property: the profile that `migrate` writes at each run is the statement of 0006_reader.sql that sets
    // `bb_reader` whole, with the derived values in place of its memory and concurrency and the memory of all queries
    // after the memory of one, so a run sets no setting of the file to another value and drops none. Source of truth:
    // the text of the file.
    #[test]
    fn profile_is_the_file_with_the_derived_values() {
        let file = crate::migrations::CLICKHOUSE
            .iter()
            .find(|m| m.name == "reader")
            .unwrap();
        let statement = crate::migrations::statements(file.sql)
            .into_iter()
            .find(|s| s.contains("ALTER SETTINGS PROFILE bb_reader SETTINGS"))
            .unwrap();
        let words = |s: &str| -> Vec<String> {
            s.lines()
                .map(|l| l.split_once("--").map_or(l, |(code, _)| code))
                .flat_map(str::split_whitespace)
                .filter(|w| !w.starts_with("--"))
                .map(str::to_owned)
                .collect()
        };
        let start = ReaderLimits::of(Machine {
            clickhouse_share: START_SHARE,
            cores: 2,
        });
        let file = words(statement).join(" ");
        let written = words(&start.profile())
            .join(" ")
            .replace(" max_memory_usage_for_user = 8000000000 CONST,", "");
        assert_eq!(written, file);
    }
}
