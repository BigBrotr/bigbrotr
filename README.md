<p align="center"><img src="assets/logo.svg" width="128" alt="BigBrotr logo: the Nostr ostrich with a surveillance camera on its head"></p>

<h1 align="center">BigBrotr</h1>
<p align="center"><b>Nostr Network Observatory</b></p>

BigBrotr discovers Nostr relays, checks them, archives the public events they serve together with
their provenance (which relay had which event, first seen when), and serves all of it through a CLI,
read-only SQL, exports, an HTTP API and web pages. It is open-source software that anyone self-hosts on
one host: one Rust binary, ClickHouse as the store of record, PostgreSQL for coordination, Docker Compose.
You choose what to collect and store, and how many resources to use.

## Status

**Design done, code starts.** The specification is complete; the first release, v0.1, is a tracer:
live collection from 20 relays into a verified record. Nothing here is installable yet; the first
installable release is v0.3. Versions are `0.x`; see [`ROADMAP.md`](ROADMAP.md).

The previous implementation, in Python (versions 1.0 to 6.6.9), is archived with its full history,
releases and documentation at [BigBrotr/bigbrotr-python](https://github.com/BigBrotr/bigbrotr-python).
The Python package `bigbrotr` on PyPI stays installable.

## Where things are

| What | Where |
|---|---|
| Specification of every mechanism | [`docs/spec/`](docs/spec/) |
| What freezes and why | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Release train, lanes, exit criteria | [`ROADMAP.md`](ROADMAP.md) |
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

MIT. See [LICENSE](LICENSE).
