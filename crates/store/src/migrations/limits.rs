//! The limits of the reads (docs/spec/flow.md#reader-limits) and of the jobs (docs/spec/flow.md#jobs-limits): the
//! memory of one query, the memory of all queries of one reader user, the reader concurrency, the spill of a job and
//! the CPU shares follow the ClickHouse share of `memory` and the cores. `config env` writes them into the statements of
//! `access.sql`, which ClickHouse runs at each start (`access::xml`), so a resize takes the new values with that start.

use crate::client::Places;

/// The least threads of one query of `reader`: a read waits for the disk too, so on few cores one thread for each core
/// reads too little at a time.
const QUERY_THREADS: u64 = 4;

/// The least bound on the result of one query of `reader`: a result leaves the engine block by block, so it can be larger
/// than the memory of the query.
const RESULT: u64 = 1_000_000_000;

/// The most memory of one query of `reader_public` (start value).
const PUBLIC_QUERY_CAP: u64 = 1_000_000_000;

/// The memory of one small read, 256 MiB (start value): the least memory of one query, and the memory of all reader
/// queries over this is the concurrency.
const SMALL_READ: u64 = 256 * 1024 * 1024;

/// The least memory of one statement of a job, 256 MiB (start value).
const MIN_JOB: u64 = SMALL_READ;

/// The bounds of the reader concurrency: 4 so that the operator and serve each keep a query on the smallest machine
/// (start values).
const MIN_QUERIES: u64 = 4;
const MAX_QUERIES: u64 = 16;

/// The memory of one anonymous read at one time with the others, 128 MiB (start value), and the bounds of their number:
/// 2 so that a visitor waits for no other one on the smallest machine.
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

/// The values that `access.sql` leaves open, each under the name of its field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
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
    /// `max_concurrent_threads` of the workload `reads`; those of `reads_public` and of `jobs` are half of it, so a quarter
    /// of the cores.
    pub(crate) reads_threads: u64,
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
    pub(crate) fn of(m: Machine) -> Limits {
        let query_bytes = (m.clickhouse_share / 4).max(SMALL_READ);
        let reads_threads = (m.cores / 2).max(1);
        let user_bytes = (m.clickhouse_share / 2).max(query_bytes);
        let public_query_bytes = (m.clickhouse_share / 8).clamp(SMALL_READ, PUBLIC_QUERY_CAP);
        let public_bytes = (m.clickhouse_share / 8).max(public_query_bytes);
        Limits {
            query_bytes,
            user_bytes,
            query_threads: reads_threads.max(QUERY_THREADS),
            result_bytes: query_bytes.max(RESULT),
            queries: (user_bytes / SMALL_READ).clamp(MIN_QUERIES, MAX_QUERIES),
            reads_threads,
            public_query_bytes,
            public_bytes,
            public_queries: (public_bytes / PUBLIC_READ)
                .clamp(MIN_PUBLIC_QUERIES, MAX_PUBLIC_QUERIES),
            job_bytes: (m.clickhouse_share / 3).max(MIN_JOB),
        }
    }

    /// `sql`, the text of `access.sql`, with these values in it: the engine takes no query parameter in `SETTINGS`.
    pub(super) fn fill(&self, sql: &str) -> String {
        [
            ("query_bytes", self.query_bytes),
            ("user_bytes", self.user_bytes),
            ("query_threads", self.query_threads),
            ("result_bytes", self.result_bytes),
            ("queries", self.queries),
            ("reads_threads", self.reads_threads),
            ("quarter_threads", (self.reads_threads / 2).max(1)),
            ("public_query_bytes", self.public_query_bytes),
            ("public_bytes", self.public_bytes),
            ("public_queries", self.public_queries),
            ("job_bytes", self.job_bytes),
            ("job_spill", self.job_bytes / 2),
        ]
        .into_iter()
        .fold(sql.to_owned(), |sql, (name, value)| {
            sql.replace(&format!("{{{name}}}"), &value.to_string())
        })
    }
}

/// The most statements that ClickHouse runs at one time on the machine `m`: those of every part of the program
/// (docs/spec/deploy.md#places). So a refusal is one of a program beside this one.
pub fn most_statements(m: Machine) -> u64 {
    let limits = Limits::of(m);
    let fixed: usize = Places::FIXED.iter().map(|p| p.most).sum();
    limits.queries + limits.public_queries + u64::try_from(fixed).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{Limits, Machine};

    /// A share at which every limit is at its cap, but for the memory and the result of one query of `reader`.
    const START_SHARE: u64 = 16_000_000_000;

    // Property: each limit follows the share and the cores by the formulas of docs/spec/flow.md#reader-limits, with its
    // bounds: the shares of `memory = "3GB"` (1.43 GB, the table of docs/spec/config.md#shares) and `"24GB"`, at 4 and 28
    // cores; a share so small that share / 4 is below one small read (256 MiB) keeps 256 MiB per query and all queries at
    // least one query; one core keeps one thread for all reads and four for one; the anonymous queries take an eighth of the share, one of them at most 1 GB, and at least 256 MiB each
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
            (query_threads, result_bytes, reads_threads),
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
                    reads_threads,
                    public_query_bytes,
                    public_bytes,
                    public_queries,
                    job_bytes
                },
                "share {clickhouse_share}, cores {cores}"
            );
        }
    }
}
