//! The reader limits of docs/spec/flow.md#reader-limits: the memory of one query, the memory of all queries of
//! one reader user, the reader concurrency and the CPU share of reads follow the ClickHouse share of `memory` and the
//! cores. The user step of `migrate` writes them into the profiles `bb_reader` and `bb_public` and the workloads
//! `reads` and `reads_public` at each start, after it made the users again (`users::set_users`), so a resize or a
//! restore takes the new values at the next start.
//!
//! The profiles and the workloads are global on the engine. A start with no share from the binary writes no limit: they
//! are those of the schema file again. `TempDb` runs no user step, so
//! the test databases that migrate at once on the shared engine never write other values
//! (docs/spec/code.md#isolation).

use super::public_threads;
use crate::{Error, ch_error};

/// The memory cap of one query of `reader`, the start value of the schema file.
const QUERY_CAP: u64 = 4_000_000_000;

/// The memory cap of one query of `reader_public`, the start value of the schema file.
const PUBLIC_QUERY_CAP: u64 = 1_000_000_000;

/// The memory of one small read, 256 MiB (start value): the least memory of one query, and the memory of all reader
/// queries over this is the concurrency.
const SMALL_READ: u64 = 256 * 1024 * 1024;

/// The bounds of the reader concurrency: the 16 of the schema file, and 4 so that the operator and serve each keep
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
    /// `max_memory_usage` of `bb_public`: one anonymous query.
    public_query_bytes: u64,
    /// `max_memory_usage_for_user` of `bb_public`: all anonymous queries at once.
    public_bytes: u64,
}

impl ReaderLimits {
    /// The formulas of docs/spec/flow.md#reader-limits: per query min(4 GB, share / 4), at least 256 MiB; all queries
    /// share / 2, at least one query; the concurrency all queries / 256 MiB, from 4 to 16; the threads cores / 2, at
    /// least 1. Per anonymous query min(1 GB, share / 8), at least 256 MiB; all of them share / 8, at least one query.
    pub(super) fn of(m: Machine) -> ReaderLimits {
        let query_bytes = (m.clickhouse_share / 4).clamp(SMALL_READ, QUERY_CAP);
        let user_bytes = (m.clickhouse_share / 2).max(query_bytes);
        let public_query_bytes = (m.clickhouse_share / 8).clamp(SMALL_READ, PUBLIC_QUERY_CAP);
        ReaderLimits {
            query_bytes,
            user_bytes,
            queries: (user_bytes / SMALL_READ).clamp(MIN_QUERIES, MAX_QUERIES),
            threads: (m.cores / 2).max(1),
            public_query_bytes,
            public_bytes: (m.clickhouse_share / 8).max(public_query_bytes),
        }
    }

    /// The profile `bb_reader` with these values: the settings of the statement of the schema file that sets it
    /// whole, in its order, and `max_memory_usage_for_user`. A file never adds settings to a profile that another
    /// statement sets whole (docs/spec/code.md#isolation), so this statement is that file's with the values of this
    /// machine; the test `statements_are_the_file_with_the_derived_values` holds the two together.
    fn profile(&self) -> String {
        format!(
            "ALTER SETTINGS PROFILE bb_reader SETTINGS readonly = 2, max_execution_time = 600 MIN 1 MAX 3600, \
             max_memory_usage = {} CONST, max_memory_usage_for_user = {} CONST, max_threads = 4 CONST, \
             max_concurrent_queries_for_user = {} CONST, use_concurrency_control = 1 CONST, \
             max_result_bytes = 1000000000 CONST, workload = 'reads_operator' CONST",
            self.query_bytes, self.user_bytes, self.queries
        )
    }

    /// The statement of the schema file that makes the workload `reads`, with this CPU share: it replaces the
    /// workload.
    fn workload(&self) -> String {
        format!(
            "CREATE OR REPLACE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = {}",
            self.threads
        )
    }

    /// The two memory limits of `bb_public`; every other setting stays as the file has just set it.
    fn public_profile(&self) -> String {
        format!(
            "ALTER SETTINGS PROFILE bb_public MODIFY SETTINGS max_memory_usage = {} CONST, \
             max_memory_usage_for_user = {} CONST",
            self.public_query_bytes, self.public_bytes
        )
    }

    /// The statement of the schema file that makes the workload `reads_public`, with half of this CPU share.
    fn public_workload(&self) -> String {
        format!(
            "CREATE OR REPLACE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {}",
            public_threads(self.threads)
        )
    }
}

/// Writes `limits` into the profiles and the workloads, at each start: the user step has just set those of the file
/// again. A workload is replaced, not dropped: a query that runs in it or in a child meanwhile ends as it would
/// (measured on 26.8.59).
pub(super) async fn set(ch: &clickhouse::Client, limits: &ReaderLimits) -> Result<(), Error> {
    for statement in [
        limits.profile(),
        limits.workload(),
        limits.public_profile(),
        limits.public_workload(),
    ] {
        ch.query(&statement)
            .execute()
            .await
            .map_err(ch_error("write the reader limits"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Machine, ReaderLimits};

    /// A share at which every limit is at its cap: the values of the schema file, and 8 GB for all queries.
    const START_SHARE: u64 = 16_000_000_000;

    /// The ClickHouse share of `memory`: (memory − census 1 GiB − maintain 1 GiB) × 0.62 (docs/spec/config.md#shares).
    fn share(memory: u64) -> u64 {
        (memory - 2 * 1024 * 1024 * 1024) * 62 / 100
    }

    // Property: each limit follows the share and the cores by the formulas of docs/spec/flow.md#reader-limits, with
    // its bounds: the shares of `memory = "6GB"` (2.39 GB, the table of docs/spec/config.md#shares) and `"24GB"`, at
    // 4 and 28 cores; a share so small that share / 4 is below one small read (256 MiB) keeps 256 MiB per query and all
    // queries at least one query; one core keeps one thread; the start share gives the values of the schema file. The
    // anonymous queries take an eighth of the share, one of them at most 1 GB, and at least 256 MiB each and together.
    // Source of truth: the formulas worked by hand.
    #[test]
    fn limits_follow_the_share_and_the_cores() {
        assert_eq!(share(6_000_000_000), 2_388_560_138);
        let cases = [
            // 597,140,034 per query; 1,194,280,069 / 268,435,456 = 4.4 queries.
            (
                share(6_000_000_000),
                4,
                (597_140_034, 1_194_280_069, 4, 2),
                (298_570_017, 298_570_017),
            ),
            (
                share(6_000_000_000),
                28,
                (597_140_034, 1_194_280_069, 4, 14),
                (298_570_017, 298_570_017),
            ),
            // 3,387,140,034 per query; 6,774,280,069 / 268,435,456 = 25.2, so 16.
            (
                share(24_000_000_000),
                4,
                (3_387_140_034, 6_774_280_069, 16, 2),
                (1_000_000_000, 1_693_570_017),
            ),
            (
                share(24_000_000_000),
                28,
                (3_387_140_034, 6_774_280_069, 16, 14),
                (1_000_000_000, 1_693_570_017),
            ),
            // 2,744,280,069 / 268,435,456 = 10.2 queries.
            (
                share(11_000_000_000),
                3,
                (1_372_140_034, 2_744_280_069, 10, 1),
                (686_070_017, 686_070_017),
            ),
            (
                START_SHARE,
                28,
                (4_000_000_000, 8_000_000_000, 16, 14),
                (1_000_000_000, 2_000_000_000),
            ),
            (
                600_000_000,
                1,
                (268_435_456, 300_000_000, 4, 1),
                (268_435_456, 268_435_456),
            ),
            (
                0,
                0,
                (268_435_456, 268_435_456, 4, 1),
                (268_435_456, 268_435_456),
            ),
            (
                u64::MAX,
                u64::MAX,
                (4_000_000_000, u64::MAX / 2, 16, u64::MAX / 2),
                (1_000_000_000, u64::MAX / 8),
            ),
        ];
        for (
            clickhouse_share,
            cores,
            (query_bytes, user_bytes, queries, threads),
            (public_query_bytes, public_bytes),
        ) in cases
        {
            assert_eq!(
                ReaderLimits::of(Machine {
                    clickhouse_share,
                    cores
                }),
                ReaderLimits {
                    query_bytes,
                    user_bytes,
                    queries,
                    threads,
                    public_query_bytes,
                    public_bytes
                },
                "share {clickhouse_share}, cores {cores}"
            );
        }
    }

    // Property: the profile that the user step writes at each start is the statement of the schema file that sets
    // `bb_reader` whole, with the derived values in place of its memory and concurrency and the memory of all queries
    // after the memory of one, so a start sets no setting of the file to another value and drops none; each workload
    // is the statement of the file that makes it, with the CPU share in place of its parameter; and the memory of one
    // anonymous query at the start share is the one of the file.
    // Source of truth: the text of the file.
    #[test]
    fn statements_are_the_file_with_the_derived_values() {
        let statements = crate::migrations::statements(crate::migrations::CLICKHOUSE[0].sql);
        let find = |head: &str| *statements.iter().find(|s| s.contains(head)).unwrap();
        let statement = find("ALTER SETTINGS PROFILE bb_reader SETTINGS");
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
        assert_eq!(
            words(&start.workload()).join(" "),
            words(find("CREATE OR REPLACE WORKLOAD reads IN"))
                .join(" ")
                .replace("{reads_threads:UInt64}", "1")
        );
        assert_eq!(
            words(&start.public_workload()).join(" "),
            words(find("CREATE OR REPLACE WORKLOAD reads_public IN"))
                .join(" ")
                .replace("{public_threads:UInt64}", "1")
        );
        assert!(
            find("ALTER SETTINGS PROFILE bb_public SETTINGS").contains(&format!(
                "max_memory_usage = {} CONST",
                start.public_query_bytes
            ))
        );
    }
}
