//! ClickHouse and PostgreSQL: migrations, the write chain, the dedupe map, the governor, the database commands. The only crate that writes the record.

// The edges of the layer table (crates/bigbrotr/tests/layers.rs) until code uses them.
use bigbrotr_core as _;
