<p align="center"><img src="assets/logo.svg" width="128" alt="BigBrotr logo: the Nostr ostrich with a surveillance camera on its head"></p>

<h1 align="center">BigBrotr</h1>
<p align="center"><b>Nostr Network Observatory</b></p>

BigBrotr discovers Nostr relays, checks them, archives the public events they serve together with
their provenance (which relay had which event, first seen when), and serves all of it through a CLI,
read-only SQL, exports, an HTTP API and web pages. It is open-source software that anyone self-hosts on
one host: one Rust binary, ClickHouse as the store of record, PostgreSQL for coordination, Docker Compose.
You choose what to collect and store, and how many resources to use.

## Status

**The build phase.** v0.1 is done (tag `v0.1.0`), and the features of v0.2 to v0.10 are in the build. The stages:

- **v0.1 tracer**: live collection from 20 relays into a verified record that an independent oracle confirms.
- **v0.2 engine**: live and history (paged REQ, NIP-77) from 200 relays under flow control; the logical data model.
- **v0.3 keep**: the first stage that installs: Docker Compose on one host, collection from every relay of the registry, backup and restore, the minimal census; the physical layout.
- **v0.4 to v0.10**: reads, the observatory, the web surfaces, stable, analytics, protocols, the graph.
- **v1.0 validate**: every long proof at size; the data model and the layout freeze; the first release that keeps data and supports upgrades.

The stages are groups of features, built in two phases. Build: every feature of v0.2 to v0.10, in the order of its
dependencies, up to the tag `0.10.0`, where the data model and the layout are settled. Harden: v1.0, which judges
the exit table of every stage and ends with the tag `1.0.0`.

Nothing here is installable before v0.3, and no stage before v1.0 keeps data. Each stage has its exit table in
[`docs/EXIT.md`](docs/EXIT.md); the train is in [`ROADMAP.md`](ROADMAP.md).

## Where things are

| What | Where |
|---|---|
| Specification of every mechanism | [`docs/spec/`](docs/spec/) |
| What is settled, what freezes, and why | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Release train, lanes, studies | [`ROADMAP.md`](ROADMAP.md) |
| Exit table of each stage | [`docs/EXIT.md`](docs/EXIT.md) |
| Decisions and their reasons | [`DECISIONS.md`](DECISIONS.md) |
| Documents, references and site | [`docs/guide/`](docs/guide/), built with the binary to https://bigbrotr.github.io/bigbrotr/ |
| Design system | [`design/`](design/README.md), published at https://bigbrotr.github.io/bigbrotr/design/ |
| Rules for contributors and agents | [`AGENTS.md`](AGENTS.md) |

## Build

```
docker compose up -d --wait --no-recreate clickhouse postgres   # ClickHouse 26.8 and PostgreSQL 18 on 127.0.0.1
tools/gate fast                                                 # format, lints, design site check
cargo test --workspace --locked
cargo run -p bigbrotr -- --version
```

The toolchain is pinned in `rust-toolchain.toml` (rustup installs it).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you state otherwise, any contribution you submit for inclusion in this work, as defined in the Apache-2.0
license, is licensed as above, with no additional terms or conditions.
