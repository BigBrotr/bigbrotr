//! ClickHouse and PostgreSQL: migrations, the write chain, the dedupe map, the governor, the database commands. The only crate that writes the record.

// The edges of the layer table (crates/bigbrotr/tests/layers.rs) until code uses them.
use bigbrotr_core as _;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use blake3 as _;
use clickhouse as _;
use prometheus_client as _;
use tokio_postgres as _;
