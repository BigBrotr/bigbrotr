//! The limits of the reads (docs/spec/flow.md#reader-limits) and of the jobs (docs/spec/flow.md#jobs-limits): the
//! memory of one query, the memory of all queries of one reader user, the reader concurrency, the spill of a job and
//! the CPU shares follow the ClickHouse share of `memory` and the cores. The user step of `migrate` writes them into
//! the profiles `bb_reader`, `bb_public` and `bb_jobs` and the workloads `reads`, `reads_public` and `jobs` at each
//! start, after it made the users again (`users::set_users`), so a resize or a restore takes the new values at the next
//! start.
//!
//! The profiles and the workloads are global on the engine. A start with no share from the binary writes no limit: they
//! are those of the schema file again. `TempDb` runs no user step, so
//! the test databases that migrate at once on the shared engine never write other values
//! (docs/spec/code.md#isolation).

use super::quarter_threads;
use crate::client::{Client, Places};
use crate::{Error, ch_error};

/// The least threads of one query of `reader`: a read waits for the disk too, so on few cores one thread for each core
/// reads too little at a time.
const QUERY_THREADS: u64 = 4;

/// The least bound on the result of one query of `reader`: a result leaves the engine block by block, so it can be larger
/// than the memory of the query.
const RESULT: u64 = 1_000_000_000;

/// The memory cap of one query of `reader_public`, the start value of the schema file.
const PUBLIC_QUERY_CAP: u64 = 1_000_000_000;

/// The memory of one small read, 256 MiB (start value): the least memory of one query, and the memory of all reader
/// queries over this is the concurrency.
const SMALL_READ: u64 = 256 * 1024 * 1024;

/// The least memory of one statement of a job, 256 MiB (start value).
const MIN_JOB: u64 = SMALL_READ;

/// The bounds of the reader concurrency: the 16 of the schema file, and 4 so that the operator and serve each keep
/// a query on the smallest machine (start values).
const MIN_QUERIES: u64 = 4;
const MAX_QUERIES: u64 = 16;

/// The memory of one anonymous read at one time with the others, 128 MiB (start value), and the bounds of their number:
/// the 8 of the schema file, and 2 so that a visitor waits for no other one on the smallest machine.
const PUBLIC_READ: u64 = SMALL_READ / 2;
const MIN_PUBLIC_QUERIES: u64 = 2;
const MAX_PUBLIC_QUERIES: u64 = 8;

/// What the limits follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Machine {
    /// The ClickHouse share of `[resources] memory` in bytes (docs/spec/config.md#shares).
    pub clickhouse_share: u64,
    /// The cores that the installation gives ClickHouse.
    pub cores: u64,
}

/// The values that the user step writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    /// `max_memory_usage` of `bb_reader`: one query.
    query_bytes: u64,
    /// `max_memory_usage_for_user` of `bb_reader`: all queries of one reader user at once.
    user_bytes: u64,
    /// `max_threads` of `bb_reader`: one query.
    query_threads: u64,
    /// `max_result_bytes` of `bb_reader`: one query.
    result_bytes: u64,
    /// `max_concurrent_queries_for_user` of `bb_reader`.
    queries: u64,
    /// `max_concurrent_threads` of the workload `reads`.
    threads: u64,
    /// `max_memory_usage` of `bb_public`: one anonymous query.
    public_query_bytes: u64,
    /// `max_memory_usage_for_user` of `bb_public`: all anonymous queries at once.
    public_bytes: u64,
    /// `max_concurrent_queries_for_user` of `bb_public`.
    public_queries: u64,
    /// `max_memory_usage` of `bb_jobs`: one statement of a job. Its `GROUP BY` and its sort spill at half of it.
    job_bytes: u64,
}

impl Limits {
    /// The formulas of docs/spec/flow.md#reader-limits and docs/spec/flow.md#jobs-limits. The SQL of the owner grows with
    /// the machine: per query share / 4, at least 256 MiB, cores / 2 threads, at least 4, and a result of the same bytes,
    /// at least 1 GB; all queries share / 2, at least one query; the concurrency all queries / 256 MiB, from 4 to 16; the
    /// threads of all cores / 2, at least 1. Per anonymous query min(1 GB, share / 8), at least 256 MiB; all of
    /// them share / 8, at least one query; their number all of them / 128 MiB, from 2 to 8. Per statement of
    /// a job share / 3, at least 256 MiB.
    pub(super) fn of(m: Machine) -> Limits {
        let query_bytes = (m.clickhouse_share / 4).max(SMALL_READ);
        let threads = (m.cores / 2).max(1);
        let user_bytes = (m.clickhouse_share / 2).max(query_bytes);
        let public_query_bytes = (m.clickhouse_share / 8).clamp(SMALL_READ, PUBLIC_QUERY_CAP);
        let public_bytes = (m.clickhouse_share / 8).max(public_query_bytes);
        Limits {
            query_bytes,
            user_bytes,
            query_threads: threads.max(QUERY_THREADS),
            result_bytes: query_bytes.max(RESULT),
            queries: (user_bytes / SMALL_READ).clamp(MIN_QUERIES, MAX_QUERIES),
            threads,
            public_query_bytes,
            public_bytes,
            public_queries: (public_bytes / PUBLIC_READ)
                .clamp(MIN_PUBLIC_QUERIES, MAX_PUBLIC_QUERIES),
            job_bytes: (m.clickhouse_share / 3).max(MIN_JOB),
        }
    }

    /// The profile `bb_reader` with these values: the settings of the statement of the schema file that sets it
    /// whole, in its order, and `max_memory_usage_for_user`. A file never adds settings to a profile that another
    /// statement sets whole (docs/spec/code.md#isolation), so this statement is that file's with the values of this
    /// machine; the test `statements_are_the_file_with_the_derived_values` holds the two together.
    fn profile(&self) -> String {
        format!(
            "ALTER SETTINGS PROFILE bb_reader SETTINGS readonly = 2, max_execution_time = 600 MIN 1 MAX 3600, \
             max_memory_usage = {} CONST, max_memory_usage_for_user = {} CONST, \
             max_threads = {threads} MIN 1 MAX {threads}, max_concurrent_queries_for_user = {} CONST, \
             use_concurrency_control = 1 CONST, max_result_bytes = {} CONST, workload = 'reads_operator' CONST",
            self.query_bytes,
            self.user_bytes,
            self.queries,
            self.result_bytes,
            threads = self.query_threads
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

    /// The limits of `bb_public` that follow the share; every other setting stays as the file has just set it.
    fn public_profile(&self) -> String {
        format!(
            "ALTER SETTINGS PROFILE bb_public MODIFY SETTINGS max_memory_usage = {} CONST, \
             max_memory_usage_for_user = {} CONST, max_concurrent_queries_for_user = {}",
            self.public_query_bytes, self.public_bytes, self.public_queries
        )
    }

    /// The statement of the schema file that makes the workload `reads_public`, with half of this CPU share.
    fn public_workload(&self) -> String {
        format!(
            "CREATE OR REPLACE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {}",
            quarter_threads(self.threads)
        )
    }

    /// The profile `bb_jobs` with these values: the statement of the schema file that sets it whole.
    fn job_profile(&self) -> String {
        let spill = self.job_bytes / 2;
        format!(
            "ALTER SETTINGS PROFILE bb_jobs SETTINGS max_memory_usage = {}, \
             max_bytes_before_external_group_by = {spill}, max_bytes_before_external_sort = {spill}, \
             workload = 'jobs'",
            self.job_bytes
        )
    }

    /// The statement of the schema file that makes the workload `jobs`, with a quarter of the cores.
    fn job_workload(&self) -> String {
        format!(
            "CREATE OR REPLACE WORKLOAD jobs IN all SETTINGS priority = 2, max_concurrent_threads = {}",
            quarter_threads(self.threads)
        )
    }
}

/// The most statements that ClickHouse runs at one time on the machine `m`: those of every part of the program
/// (docs/spec/deploy.md#places). So a refusal is one of a program beside this one.
pub fn most_statements(m: Machine) -> u64 {
    let limits = Limits::of(m);
    let fixed: usize = Places::FIXED.iter().map(|p| p.most).sum();
    limits.queries + limits.public_queries + u64::try_from(fixed).unwrap_or(u64::MAX)
}

/// Writes `limits` into the profiles and the workloads, at each start: the user step has just set those of the file
/// again. A workload is replaced, not dropped: a query that runs in it or in a child meanwhile ends as it would
/// (measured on 26.8.59).
pub(super) async fn set(ch: &Client, limits: &Limits) -> Result<(), Error> {
    for statement in [
        limits.profile(),
        limits.workload(),
        limits.public_profile(),
        limits.public_workload(),
        limits.job_profile(),
        limits.job_workload(),
    ] {
        ch.query(&statement)
            .execute()
            .await
            .map_err(ch_error("write the limits of the reads and the jobs"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Limits, Machine};

    /// A share at which every limit is at its cap: the values of the schema file, and 8 GB for all queries.
    const START_SHARE: u64 = 16_000_000_000;

    // Property: each limit follows the share and the cores by the formulas of docs/spec/flow.md#reader-limits, with its
    // bounds: the shares of `memory = "3GB"` (1.43 GB, the table of docs/spec/config.md#shares) and `"24GB"`, at 4 and 28
    // cores; a share so small that share / 4 is below one small read (256 MiB) keeps 256 MiB per query and all queries at
    // least one query; one core keeps one thread for all reads and four for one; the start share gives the values of the
    // schema file, but for the result, whose least value stands there. The anonymous queries take an eighth of the share, one of them at most 1 GB, and at least 256 MiB each
    // and together, on every machine. Source of truth: the formulas worked by hand.
    #[test]
    fn limits_follow_the_share_and_the_cores() {
        const SMALLEST: u64 = 1_434_299_808;
        const LARGE: u64 = 15_924_299_808;
        let cases = [
            // 358,574,952 per query; 717,149,904 / 268,435,456 = 2.7 queries, so 4.
            (
                (SMALLEST, 4),
                (358_574_952, 717_149_904, 4),
                (4, 1_000_000_000, 2),
                (268_435_456, 268_435_456, 2),
                478_099_936,
            ),
            (
                (SMALLEST, 28),
                (358_574_952, 717_149_904, 4),
                (14, 1_000_000_000, 14),
                (268_435_456, 268_435_456, 2),
                478_099_936,
            ),
            (
                (LARGE, 4),
                (3_981_074_952, 7_962_149_904, 16),
                (4, 3_981_074_952, 2),
                (1_000_000_000, 1_990_537_476, 8),
                5_308_099_936,
            ),
            // The owner of a large machine gets a large query; a visitor gets the same as everywhere.
            (
                (44_000_000_000, 28),
                (11_000_000_000, 22_000_000_000, 16),
                (14, 11_000_000_000, 14),
                (1_000_000_000, 5_500_000_000, 8),
                14_666_666_666,
            ),
            // 2,744,280,069 / 268,435,456 = 10.2 queries.
            (
                (5_488_560_138, 3),
                (1_372_140_034, 2_744_280_069, 10),
                (4, 1_372_140_034, 1),
                (686_070_017, 686_070_017, 5),
                1_829_520_046,
            ),
            (
                (START_SHARE, 2),
                (4_000_000_000, 8_000_000_000, 16),
                (4, 4_000_000_000, 1),
                (1_000_000_000, 2_000_000_000, 8),
                5_333_333_333,
            ),
            (
                (600_000_000, 1),
                (268_435_456, 300_000_000, 4),
                (4, 1_000_000_000, 1),
                (268_435_456, 268_435_456, 2),
                268_435_456,
            ),
            (
                (0, 0),
                (268_435_456, 268_435_456, 4),
                (4, 1_000_000_000, 1),
                (268_435_456, 268_435_456, 2),
                268_435_456,
            ),
            (
                (u64::MAX, u64::MAX),
                (u64::MAX / 4, u64::MAX / 2, 16),
                (u64::MAX / 2, u64::MAX / 4, u64::MAX / 2),
                (1_000_000_000, u64::MAX / 8, 8),
                u64::MAX / 3,
            ),
        ];
        for (
            (clickhouse_share, cores),
            (query_bytes, user_bytes, queries),
            (query_threads, result_bytes, threads),
            (public_query_bytes, public_bytes, public_queries),
            job_bytes,
        ) in cases
        {
            assert_eq!(
                Limits::of(Machine {
                    clickhouse_share,
                    cores
                }),
                Limits {
                    query_bytes,
                    user_bytes,
                    query_threads,
                    result_bytes,
                    queries,
                    threads,
                    public_query_bytes,
                    public_bytes,
                    public_queries,
                    job_bytes
                },
                "share {clickhouse_share}, cores {cores}"
            );
        }
    }

    // Property: the profile that the user step writes at each start is the statement of the schema file that sets
    // `bb_reader` whole, with the derived values in place of its memory, threads, result and concurrency and the
    // memory of all queries after the memory of one, so a start sets no setting of the file to another value and drops none; each workload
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
        let start = Limits::of(Machine {
            clickhouse_share: START_SHARE,
            cores: 2,
        });
        let file = words(statement).join(" ");
        let written = words(&start.profile())
            .join(" ")
            .replace(" max_memory_usage_for_user = 8000000000 CONST,", "")
            .replace(
                "max_result_bytes = 4000000000",
                "max_result_bytes = 1000000000",
            );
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
                .replace("{quarter_threads:UInt64}", "1")
        );
        assert_eq!(
            words(&start.job_profile()).join(" "),
            words(find("ALTER SETTINGS PROFILE bb_jobs SETTINGS")).join(" ")
        );
        assert_eq!(
            words(&start.job_workload()).join(" "),
            words(find("CREATE OR REPLACE WORKLOAD jobs IN"))
                .join(" ")
                .replace("{quarter_threads:UInt64}", "1")
        );
        assert!(
            find("ALTER SETTINGS PROFILE bb_public SETTINGS").contains(&format!(
                "max_memory_usage = {} CONST",
                start.public_query_bytes
            ))
        );
    }
}
