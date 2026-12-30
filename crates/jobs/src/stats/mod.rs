//! The statistics tables (docs/spec/statistics.md). A table is SQL files and tests on `sql` and `run`, with no machinery
//! of its own.

pub mod day;
mod deletion_log;
pub mod failed;
mod headline;
pub mod health;
pub mod level_raise;
pub mod monthly;
pub mod rebuild;
pub mod run;
pub mod sql;
