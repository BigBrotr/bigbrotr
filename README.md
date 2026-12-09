<p align="center"><img src="assets/logo.svg" width="128" alt="BigBrotr logo: the Nostr ostrich with a surveillance camera on its head"></p>

<h1 align="center">BigBrotr</h1>
<p align="center"><b>Nostr Network Observatory</b></p>

BigBrotr discovers Nostr relays, monitors them, archives the public events they serve together with
their provenance (which relay had which event, first seen when), and serves all of it through a CLI,
SQL, exports and an HTTP API. It is open-source software that anyone self-hosts, from a laptop that
follows a few relays to a server that follows the whole network. You choose what to collect and store,
and how many resources to use.

## Status

**In design.** BigBrotr is being rebuilt from scratch in Rust, for very large archives (tens of billions
of events) and efficient use of disk, memory, CPU and network. This repository will hold the new
implementation; versions restart at 0.1.0.

The previous implementation, in Python (versions 1.0 to 6.6.9), is archived with its full history,
releases and documentation at [BigBrotr/bigbrotr-python](https://github.com/BigBrotr/bigbrotr-python).
The Python package `bigbrotr` on PyPI stays installable.

## Design and plan

The product is specified before the code. The site in [`design/`](design/README.md) holds the design system, a 15-page product preview with every open choice, and the plan. It is published at https://bigbrotr.github.io/bigbrotr/.

## What it will do

- **Discover** relays from NIP-65 lists, NIP-66 monitors and links in events.
- **Monitor** each relay: reachability, latency, NIP-11, TLS, DNS; optionally publish NIP-66 events.
- **Collect** events live and from history (NIP-77 negentropy where supported), verify ids and
  signatures, store each event once and record every relay that served it.
- **Serve** the data: a CLI, read-only SQL on ClickHouse, Parquet and JSONL exports, an HTTP API, and
  later an archive relay, MCP and a web interface.

## License

MIT. See [LICENSE](LICENSE).
