//! The statistics tables (docs/spec/statistics.md): `sql` loads their SQL files, `run` sends each statement and puts
//! its rows in place. A table is SQL files and tests on these two, with no machinery of its own.

pub mod run;
pub mod sql;
