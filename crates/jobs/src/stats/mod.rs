//! The tables that maintain counts from the record: the present state of people (docs/spec/statistics.md). A table is SQL
//! files and tests on `sql` and `run`, with no machinery of its own.

pub mod counts;
pub mod day;
pub mod failed;
pub mod health;
pub mod rebuild;
pub mod richer;
pub mod run;
pub mod sql;
