# Code map

Where each capability of the code lives: the rows of [spec/code.md#codemap](spec/code.md#codemap) whose code existed at the close of v0.1, in the same order, with the real paths. The one close, of v1.0, adds the rows of the capabilities built since. The test `crates/bigbrotr/tests/codemap.rs` checks that each path in the Path column exists and that each crate it names is a workspace member.

| Capability | Module | Path | Lane | Issue |
|---|---|---|---|---|
| Actors, live | `net::actor`, `bigbrotr::collect` | `crates/net/src/actor.rs`, `crates/bigbrotr/src/collect/mod.rs` | net, collect | #504, #508 |
| Dial guard | `net::dial` | `crates/net/src/dial.rs` | net | #503 |
| Admission: verification, the `encrypted` group | `core::verify`, `core::KindPolicy`, `bigbrotr::collect::admit` | `crates/core/src/verify.rs`, `crates/core/src/policy.rs`, `crates/bigbrotr/src/collect/admit.rs` | core, collect | #500, #508 |
| Write chain, epochs, cursors | `store::{writer, chain, pg}` | `crates/store/src/writer.rs`, `crates/store/src/chain.rs`, `crates/store/src/pg/` | store | #506 |
| migrate, doctor, scrub | `store::migrations` (migrate), `store::ops` (doctor, scrub) | `crates/store/src/migrations/`, `migrations/clickhouse/`, `migrations/postgres/`, `crates/store/src/ops/doctor.rs`, `crates/store/src/ops/scrub.rs` | store-schema, store-ops | #505, #509 |
| URL rules | `core::url` | `crates/core/src/url.rs` | core | #501 |
| Documents and their text (`doctor/1`); the committed schemas of the settled documents | `core::doc`, `bigbrotr::render`, `bigbrotr::doc`; `crates/<crate>/schemas/` | `crates/core/src/doc/`, `crates/bigbrotr/src/render.rs`, `crates/bigbrotr/src/doc.rs`, `crates/core/schemas/`, `crates/store/schemas/doctor-1.json` | core, app, store-ops | #509 |
