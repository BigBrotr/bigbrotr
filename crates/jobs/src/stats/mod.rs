//! The statistics tables (docs/spec/statistics.md). A table is SQL files and tests on `sql` and `run`, with no machinery
//! of its own.

mod counts;
pub mod day;
mod deletion_log;
pub mod failed;
mod headline;
pub mod health;
pub mod monthly;
pub mod rebuild;
pub mod richer;
pub mod run;
pub mod sql;
