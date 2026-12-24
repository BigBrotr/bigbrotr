# BigBrotr

BigBrotr discovers Nostr relays, checks them, archives the public events they serve together with their provenance
(which relay had which event, first seen when), and serves all of it through a CLI, read-only SQL and exports. The HTTP
API and the first web pages are written, and no installation starts them yet. It is open-source software that anyone
self-hosts on one host: one Rust binary, ClickHouse as the store of record, PostgreSQL for coordination, Docker Compose.
It sends no telemetry.

- [Try it](docs/dev/try.html) in 10 minutes, or read first [what it needs and what it costs](docs/dev/requirements.html).
- [Documents](docs/dev/index.html): install, configure and run BigBrotr, and the reference of each version.
- [For relay operators](operators/index.html): what BigBrotr asks of a relay, and how to slow or block it.
- [Design](design/index.html): how BigBrotr looks and how it is named.
- [Source code](https://github.com/BigBrotr/bigbrotr): the specification, the plan and the code.
