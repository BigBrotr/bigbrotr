# What one BigBrotr installation saw on Nostr

This folder is an export of BigBrotr (https://bigbrotr.com), an observatory and archive of the Nostr network: signed events, on which relays they were seen and since when, and what was asked of which relay.

- Made by: observatory (npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg)
- Observed from: the geohash cell u0, over clearnet
- Software: bigbrotr 0.4.0 (3f9c2ab), ClickHouse 26.8.73.10
- Filter: all kinds · all relays · created_at 2026-11-01 → 2026-11-30 (UTC), both days included
- Cut: insert day 2026-12-09: the rows that entered the installation up to that day
- Seen by: this installation 14 events, 23 sightings; imported, so others state it: 0 more events, 3 sightings
- Licence: CC0-1.0, for the observations of this installation (its sightings, sessions and checks). The events belong to their authors.

## What is in it

- `relays/`: 4 rows in 1 file. One row per relay URL of the registry, with its state at the cut.
- `sessions/`: 2 rows in 1 file. One row per closed session with a relay, the proof of coverage: what was asked of which URL, over which window, and how it ended.
- `transitions/`: 2 rows in 1 file. One row per event that a session found gone from inside the retained range of a relay, or back on it.
- `retention/`: 1 row in 1 file. One row per horizon that an audit session found on a relay: it held nothing older in the audited window, of the kinds that the row speaks of (kinds_skipped).
- `samples/`: 1 row in 1 file. One row per spot check: an event id that a relay was asked for again.
- `checks/`: 8 rows in 1 file. One row per check of a relay URL or of its host.
- `events/`: 12 rows in 1 file. One row per event id.
- `requests/`: 0 rows in 1 file. One row per request to delete (kind 5) or to vanish (kind 62) that is no row of `events`, because the filter leaves it out, and that names an event of the filter: a mark rests on it.
- `sightings/`: 26 rows in 1 file. One row per event, relay URL, method, access and import run: when that copy was seen first.
- `stats/delay_first/`: 4 rows in 1 file. The first live arrival of the events of each month of `created_at` and kind at the installation less their `created_at`, in log2 buckets of seconds, by class of the late ones, whatever the filter.
- `stats/kind_day/`: 11 rows in 1 file. Distinct events seen per UTC day of `created_at` and kind, on the whole installation whatever the filter.
- `stats/relay_day/`: 7 rows in 1 file. Distinct events seen on each canonical relay per UTC day of `created_at`, whatever the filter. An event on two relays counts for both.
- `stats/relay_first/`: 3 rows in 1 file. Events that each canonical relay delivered live on the day they were first seen, per month of `created_at` and by whether the author declares the relay, and those that came from it first, whatever the filter. An event that a one-time key signs (kinds 445 and 1059) is not counted. Not the fastest relay: the times hold the network distance from the installation.
- `stats/relay_kind_month/`: 15 rows in 1 file. Distinct events seen on each canonical relay per month of `created_at` and kind, whatever the filter.
- `stats/relay_lag/`: 2 rows in 1 file. The first live arrival on each canonical relay less the first live arrival anywhere, in log2 buckets of milliseconds per month of `created_at`, whatever the filter. It holds the network distance from the installation.
- `stats/relay_removal_month/`: 3 rows in 1 file. Copies that each canonical relay stopped returning per month of the audits, by removal cause, whatever the filter. Only `unexplained` has no reason in the protocol: read it with `audited`.
- `stats/replication/`: 14 rows in 1 file. The events of each month of `created_at` and kind by the number of canonical relays seen holding them, with the coverage of the month for the kind, whatever the filter.
- `stats/restricted_served/`: 2 rows in 1 file. Events of the restricted kinds that each canonical relay gave the installation, never a party of them, with no AUTH, per month of `created_at` and kind, whatever the filter. It says nothing of a relay that the installation does not read live or with REQ.

The files of the events and the sightings are `.jsonl.zst` files, one folder per month of `created_at`. `SCHEMA.md` says what each column is, `MANIFEST.json` holds every fact of this page and more, and `sha256sum -c SHA256SUMS` checks the files.

## Open it

Start DuckDB (https://duckdb.org) in this folder: `duckdb -init views.sql`. The views `bb.*` are those of the installation, so a query runs on both. Only the parameter of a view has another sign: `FROM bb.relay_day(relay := 'wss://relay.example')` here, and `=` in place of `:=` there.

The events by kind, and how many of them have their content:

```sql
SELECT kind, level, count(*) AS events, count(content) AS with_content
FROM bb.event GROUP BY ALL ORDER BY events DESC, kind, level;
```

The relays that served the most of these events:

```sql
SELECT relay, count(DISTINCT id) AS events
FROM bb.sighting GROUP BY relay ORDER BY events DESC, relay LIMIT 20;
```

What was asked of each relay URL, and how it ended:

```sql
SELECT url, status, count(*) AS sessions, min(started) AS first, max(ended) AS last
FROM bb.session GROUP BY ALL ORDER BY url, status;
```

## What it cannot say

- One point of view: it holds what the relays served to this installation, from its place. What is not here can still exist.
- `MANIFEST.sig` is the signature of `MANIFEST.json` by the key npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg: the holder of that key made this folder, and a file whose SHA-256 is not that of the manifest was changed since. It does not prove that a relay served an event, or when: that is the word of the maker.
- The levels of the kinds: `full` keeps an event whole, `lean` drops its content, `meta` also its signature and most tags, and an event of a kind at `skip` is not stored. At the cut: default full, 1984 meta, 7 lean; the key `collect` of `MANIFEST.json` has the levels of every time before.
- A line of `events/` is a signed event, so the events below the level `full` are not in this folder; their sightings are.
- The coverage: 1 session ended ok and 1 in another way. The ok ones cover `created_at` from 2026-11 to 2026-11, each its own window of its own relay (`bb.session`): only in such a window does "not here" mean "the relay did not serve it".

## Cite it

```text
observatory (npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg) · bigbrotr 0.4.0 · export all kinds · created_at 2026-11-01..2026-11-30 · as of insert day 2026-12-09 · map 1 · config b2b2b2b2b2b2
```
