<picture>
  <source media="(prefers-color-scheme: dark)" srcset="design/study/system/mark/lockup-dark.svg">
  <img alt="BigBrotr" src="design/study/system/mark/lockup.svg" height="56">
</picture>

BigBrotr discovers, checks and archives the Nostr network on your own machine, and records which relay had each event, when, and how.

**Status: design phase.** There is no product code yet. The commands below show the first release to install (v0.3) as it is designed. They do not work today.

## What it gives you

- **An archive you can check.** Events from the relays you choose. Each id is computed again and each signature verified when the event arrives.
- **Provenance.** For each event: the relays that had it, the first time on each, and how (`live`, `req`, `neg`).
- **Not seen is not unknown.** BigBrotr says that a relay did not have an event only where a session covered the time. Everywhere else it says `unknown`.
- **A census of relays.** Discovery, checks, and a state for each relay: active, flaky, down or dormant.
- **One query core, five ways in.** The command line, web pages, an HTTP API, SQL views, and export to Parquet or JSONL.

## Quick start

You need Docker with Compose, and a Linux host with at least 8 GB of memory (estimate).

```sh
mkdir bigbrotr && cd bigbrotr
curl -fsSLO https://github.com/BigBrotr/bigbrotr/releases/latest/download/compose.yaml
docker compose run --rm cli init --preset starter
docker compose up -d
docker compose run --rm cli status
```

`init` writes `bigbrotr.toml`, `secrets/` and `.env` in this folder. It never overwrites them. Then open http://127.0.0.1:7070 on the same machine. With Compose, run any command as `docker compose run --rm cli <command>`.

## Surfaces

| Surface | What you get | Start with |
| --- | --- | --- |
| Command line | status, events, relays, SQL, backup, export | `bigbrotr --help` |
| Web pages | read-only pages for events, relays, coverage and status | http://127.0.0.1:7070 |
| HTTP API | JSON under `/v1`, described by OpenAPI 3.1 | http://127.0.0.1:7070/docs |
| SQL | read-only views: `bb.event`, `bb.sighting`, `bb.relay` and more | `bigbrotr sql "SELECT count() FROM bb.event"` |
| Files | Parquet or JSONL with a manifest (from v0.4) | `bigbrotr export --out ./export` |
| NIP-66 | relay checks published on Nostr, off by default (from v0.4) | `[census.publish]` in `bigbrotr.toml` |

## Where it comes from

BigBrotr 1.0 to 6.6.9 was written in Python and is archived at [BigBrotr/bigbrotr-python](https://github.com/BigBrotr/bigbrotr-python). Its corpus holds 167,425,709 events and 3,864,316,584 sightings from 19,286 relay URLs on 1,969 hosts (measured). This version is a new implementation in Rust, designed for 5,000 relays and 2,500 live connections on one host (design target, not measured yet).

## Status

Design phase. Versions start again at 0.1. v0.3 is the first release to install, v0.4 is complete, and v0.5 is the stable release. The design system, the product preview and the plan are published at https://bigbrotr.github.io/bigbrotr/.

## License

MIT. See [LICENSE](LICENSE).
