//! The job per insert day and the tables that it fills (docs/spec/statistics.md) on real engines. Each expected answer
//! is a literal of the test or a query of its own over the record, written from the definition of the table, with no
//! working table and no file of `crates/jobs/sql/`.

// clippy.toml allows unwrap in #[test] functions only; the helpers here are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod absence;
mod author_cohort;
mod author_dist;
mod author_volume;
mod authors;
mod census_day;
mod checks;
mod cited;
mod coverage;
mod current;
mod day;
mod day_job;
mod delays;
mod deletion_log;
mod deletions;
mod facets;
mod failed;
mod first;
mod graph;
mod harm;
mod headline;
mod health;
mod holder_month;
mod holders;
mod horizons;
mod id_checks;
mod level_raise;
mod memory;
mod month;
mod monthly;
mod moved;
mod nip85;
mod not_known;
mod overlap;
mod pass;
mod prune;
mod query;
mod range;
mod rank;
mod rebuild;
mod refetch;
mod relay_list_stats;
mod relay_reach;
mod relays;
mod removals;
mod rig;
mod run;
#[path = "../../../bigbrotr/tests/common/s3.rs"]
mod s3;
mod seen_only;
mod spread;
mod visitor;
mod whole;
mod writes;
mod zaps;
