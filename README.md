<p align="center"><img src="assets/logo.svg" width="128" alt="BigBrotr logo: the Nostr ostrich with a surveillance camera on its head"></p>

<h1 align="center">BigBrotr</h1>
<p align="center"><b>Nostr Network Observatory</b></p>

BigBrotr discovers Nostr relays, checks them, archives the public events they serve together with
their provenance (which relay had which event, first seen when), and serves all of it through a CLI,
read-only SQL, exports, an HTTP API and web pages. It is open-source software that anyone self-hosts on
one host: one Rust binary, ClickHouse as the store of record, PostgreSQL for coordination, Docker Compose.
You choose what to collect and store, and how many resources to use.

## Status

**Design done, code starts.** The specification is complete, and the issues of v0.1 are open. The stages:

- **v0.1 tracer**: live collection from 20 relays into a verified record that an independent oracle confirms.
- **v0.2 engine**: live and history (paged REQ, NIP-77) from 200 relays under flow control; the logical data model is settled.
- **v0.3 keep**: the first stage that installs: Docker Compose on one host, collection from every relay of the registry, backup and restore, the minimal census; the physical layout is settled.
- **v0.4 to v0.10**: reads, the observatory, the web surfaces, stable, analytics, protocols, the graph.
- **v1.0 validate**: every long proof at size; the data model and the layout freeze; the first release that keeps data and supports upgrades.

Nothing here is installable before v0.3, and no stage before v1.0 keeps data. Each stage has its exit table in
[`docs/EXIT.md`](docs/EXIT.md); the train is in [`ROADMAP.md`](ROADMAP.md).

The previous implementation, in Python (versions 1.0 to 6.6.9), is archived with its full history,
releases and documentation at [BigBrotr/bigbrotr-python](https://github.com/BigBrotr/bigbrotr-python).
The Python package `bigbrotr` on PyPI stays installable.

## Where things are

| What | Where |
|---|---|
| Specification of every mechanism | [`docs/spec/`](docs/spec/) |
| What is settled, what freezes, and why | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Release train, lanes, studies | [`ROADMAP.md`](ROADMAP.md) |
| Exit table of each stage | [`docs/EXIT.md`](docs/EXIT.md) |
| Decisions and their reasons | [`DECISIONS.md`](DECISIONS.md) |
| Design system and site | [`design/`](design/README.md), published at https://bigbrotr.github.io/bigbrotr/ |
| Rules for contributors and agents | [`AGENTS.md`](AGENTS.md) |

## Build

```
docker compose up -d --wait clickhouse postgres   # ClickHouse 26.8 and PostgreSQL 18 on 127.0.0.1
tools/gate fast                                   # format, lints, design site check
cargo test --workspace --locked
cargo run -p bigbrotr -- --version
```

The toolchain is pinned in `rust-toolchain.toml` (rustup installs it).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you state otherwise, any contribution you submit for inclusion in this work, as defined in the Apache-2.0
license, is licensed as above, with no additional terms or conditions.
