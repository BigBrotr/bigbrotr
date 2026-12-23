//! The job per insert day and the tables that it fills (docs/spec/statistics.md) on real engines. Each expected answer
//! is a literal of the test or a query of its own over the record, written from the definition of the table, with no
//! working table and no file of `crates/jobs/sql/`.

// clippy.toml allows unwrap in #[test] functions only; the helpers here are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod author_cohort;
mod author_dist;
mod author_volume;
mod authors;
mod coverage;
mod current;
mod day_job;
mod delays;
mod facets;
mod headline;
mod holder_month;
mod id_checks;
mod level_raise;
mod monthly;
mod overlap;
mod pass;
mod prune;
mod query;
mod rebuild;
mod refetch;
mod relay_list_stats;
mod relays;
mod rig;
mod run;
mod seen_only;
mod writes;
