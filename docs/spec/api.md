<a id="api"></a>
# HTTP API, read-only SQL and the protocol surfaces

This file specifies every way a program reads an installation: the HTTP API, read-only SQL, the export files, and the later protocol surfaces (archive relay, NIP-50 search, MCP). The web interface is in [web.md](web.md). The command grammar of `bigbrotr sql`, `bigbrotr export` and the read commands is in [cli.md](cli.md). The `[serve]` keys are in [config.md](config.md). The threats and their tests are in [security.md](security.md).

Response bodies in this file are examples: the field names and the shape are the specification, the values are invented. Latencies marked `(measured)` come from the statistics study on the development disk (a virtual disk on SATA SSDs), full corpus of 167.4 M events and 1.62 G sightings after the alias merge, with a writer at 300 k sightings/s and 20 k events/s.

<a id="surfaces"></a>
## Surfaces

| Surface | For whom | Goes through the query core | Release |
|---|---|---|---|
| Read commands of the CLI (`event`, `author`, `relay show`, `coverage`, `query`) | everyone | yes | v0.3 |
| Read-only SQL (`bigbrotr sql`, any ClickHouse client) | researchers, notebooks, BI tools | no: the `bb.*` views | v0.3 |
| HTTP API `/v1` | scripts, services, the web interface | yes | v0.3 first resources, v0.4 complete, frozen at v0.5 |
| Web interface | people who watch | yes | v0.3, grows each release ([web.md](web.md)) |
| Export files (Parquet, JSONL) | offline analysis, moving data | no: the same views in DuckDB form | v0.4 |
| Archive relay (NIP-01, NIP-11, NIP-45, NIP-77) | Nostr clients, strfry, other installations | yes | v0.7 |
| NIP-50 text search | API, relay, web | yes | v0.7 |
| MCP | agents | yes | v0.7 |

The project runs no instance. Every surface reads the user's own installation.

Release: v0.3 to v0.7 as in the table.

Decides: C-OUT-1 (surface releases), C-OUT-2 (API open to others: OpenAPI published, `allowed_origins`), R-45.

<a id="query-core"></a>
## One query core

The CLI read commands, HTTP, the archive relay, MCP and the web interface translate a question into one type, `Filter`, of the `query` crate, and receive one result type. The adapters contain no queries: they translate and format. Each read path exists once, in the core. The core picks the read path, estimates the cost, applies the budget, and returns a page with the cursor, the plan name and the time of the data. SQL and export do not go through the core, but they read the same documented views.

```rust
// crates/query/src/lib.rs: the one input and the one output of every read surface
pub struct Filter {
    pub ids: Vec<EventId>,                    // hex, note1 or nevent1 at the edge; at most 1,000
    pub authors: Vec<PubKey>,                 // hex, npub1 or nprofile1 at the edge; at most 1,000
    pub kinds: Vec<u16>,
    pub tags: BTreeMap<char, Vec<String>>,    // single-letter tags only, as NIP-01; at most 1,000 values
    pub since: Option<u64>,                   // created_at, seconds, inclusive
    pub until: Option<u64>,                   // created_at, seconds, inclusive
    pub relay: Option<RelayUrl>,              // extension: only events seen on this relay
    pub search: Option<String>,               // NIP-50, from v0.7
    pub limit: u16,                           // default 100, at most 500
}
pub struct Budget { pub max_rows_to_read: u64, pub max_time: Duration, pub max_memory: u64 }
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Cursor>,                 // stateless keyset cursor, bound to the filter hash
    pub plan: Plan,                           // the read path the core chose
    pub as_of: Watermark,                     // last acknowledged epoch: data is complete up to here
}
pub async fn events(q: &Query, f: &Filter, after: Option<Cursor>, b: Budget) -> Result<Page<EventView>, ReadError>;
```

The core applies the read rules on every surface: "index incomplete" instead of "not found" while an insert day is marked for rebuild; deletion (NIP-09) and expiry (NIP-40) marks at read time; storage levels as `null` fields; the three coverage states. The crate boundary is in [code.md](code.md#interfaces).

Exit test of v0.7: every adapter (archive relay, MCP, CLI `query`) returns the same events as HTTP on 1,000 filters (`tests/data/filters-1000.jsonl`).

Release: v0.3 (core, CLI, HTTP); v0.7 (the conformance test with the relay and MCP adapters).

Decides: C-SYS-16, R-06 (the `Query` door).

<a id="read-paths"></a>
## Read paths

The core knows one path per filter shape. It takes the first path in the table that the filter allows. It estimates the rows to read (`EXPLAIN ESTIMATE`) before it runs. A filter with no path inside the budget gets a `422 query-too-broad` that says which fields to add. The core never starts a slow scan.

| The filter has | Path | Measured, p50 / p99 (clients) | Release |
|---|---|---|---|
| `ids` | `id_index` (8-byte id prefix, granules of 256 rows) → key of `events` | 5.5 / 10.3 ms (1); 83.7 / 183.5 ms (128) (measured) | v0.3 |
| `authors` + `kinds` | key of `events` (kind, pubkey, created_at, id) | (estimate) 10 to 50 ms | v0.3 |
| `authors` without `kinds` | `by_author` (pk8, created_at, kind, id8) → `events` | 4 to 7 ms single client, with bodies (measured); `author_kind` fallback 37 ms p50 (measured) | v0.3 |
| one single-letter tag (`#e`, `#p`, `#t`, …) | `tags` (name, value, created_at, …) → `events` | 4.1 / 17.6 ms (1); 39.3 / 126.1 ms (128) (measured) | v0.3 |
| `kinds` + time, no author, no tag (global feed) | `by_time` (kind, created_at, id8, pk4) → `events` | 2 to 3 ms for the latest 100 of kind 1 (measured) | v0.3 |
| only `since` / `until` | `by_time` over the kinds present in the window (`kind_day`) | inside the budget only for short windows | v0.3 |
| `relay` (extension) | `sightings` by created_at range with the relay predicate | relay page (relay_day + relay_kind_month + last 20 events, 7 days): 6.1 / 13.5 ms (1), 89.1 / 187.6 ms (128) (measured) | v0.3 |
| `search` | the text index (see [Text search](#search)) | not measured: the `Open:` line of [Text search](#search) | v0.7 |

Rules:

- `id_index`, `tags`, `by_time` and `by_author` are written in the chain ([flow.md](flow.md)); `author_kind` by the job per insert day ([statistics.md](statistics.md)). A lookup table that is behind for an insert day makes the core answer `503 index-incomplete` for a miss, never `404`.
- The latest events of a kind and the latest events of an author never read the record directly. Measured: the direct "latest 100 of a kind" on `events` slows the writer at 32 clients (chain p50 2.27 s against the 2 s epoch, writer at 180 k sightings/s); through `by_time` it reads 2 to 12 k rows instead of 5 to 54 M (measured).
- Daily and monthly active authors come from the small table `active_authors` (period → exact count, [statistics.md#author-day](statistics.md#author-day)), never from a count per request. Measured: `uniqExact` on `author_day` per request at 32 clients slows the writer to 210 k sightings/s.
- Every response carries `plan`: the name of the path (`id_index`, `events_key`, `by_author`, `tags`, `by_time`, `relay_sightings`, `search`).

Release: v0.3.

Decides: R-27 (feeds use `by_time` and `by_author`), R-08 (lookup tables for the API), C-WEB-12 (the per-author read uses the lookup table), the "global feed" and "authors without kinds" gaps of the earlier read-path table (closed by `by_time` and `by_author`).

<a id="budget"></a>
## Budget per request

Every request through the core has a budget: rows to read, time, memory. The core compares the estimate with the budget before it runs; ClickHouse enforces the same values as hard limits (`max_rows_to_read`, `read_overflow_mode = 'throw'`, `max_execution_time`, `timeout_overflow_mode = 'throw'`, `max_memory_usage`). A request over the budget gets `422 query-too-broad` with the estimate, the budget and the fields to add. The core never returns partial results that look complete.

| Mode | max_rows_to_read | max_time | max_memory |
|---|---|---|---|
| `loopback`, `token` | 200 M rows (start value) | 10 s (start value) | 2 GB (start value) |
| `public` | 20 M rows (start value) | 5 s (start value) | 1 GB (start value) |

`serve` runs at most 16 queries at once on ClickHouse, the limit of the `reader` user ([flow.md](flow.md#reader-limits)), and queues 64 more (start values). A request that finds the queue full, or that ClickHouse refuses for too many queries of the user, gets `503 busy` with `retry-after`. The budgets are tuned with the read-load and public-load tests ([code.md](code.md#load-test)).

Why a budget and not a timeout: a timeout spends the work and returns nothing; a budget refuses before the work starts, so a read never takes CPU from the writer.

Release: v0.3; public values v0.4.

Decides: C-API-10, R-53 (budget per request), R-27.

<a id="conventions"></a>
## Conventions

| Topic | Rule |
|---|---|
| Ids | Output: lowercase hex, 64 characters (`sig`: 128). Input: hex, `note1…`, `nevent1…`, `npub1…`, `nprofile1…`. |
| Times | `created_at` in seconds, as signed. Local times in milliseconds with the suffix `_ms` (`first_seen_ms`, `at_ms`, `as_of_ms`). Days as `YYYY-MM-DD` in UTC. Every integer is below 2^53. |
| Storage level | Field `level`: `full`, `lean`, `meta`. `lean`: `content` is `null`, `tags` and `sig` stay. `meta`: `content`, `tags` and `sig` are `null`. The id and the signature were verified at admission on the full event in every case (`verified.at = "admission"`). Only a `full` event is a valid Nostr event. |
| Relay in a path | Scheme as the first segment, then host, port and path as they are: `/v1/relays/wss/relay.primal.net`, `/v1/relays/ws/abc….onion`, `/v1/relays/wss/example.com:4443/nostr`. The canonical URL has no query and no fragment ([census.md](census.md)), so every registered relay has a path. |
| Relay words | `state`: who is contacted (`active`, `dormant`, `alias`, `blocked`). `health`: how the last rounds went, only inside `active` (`up`, `flaky`, `down`, `unknown`), computed by the census; the core shows `unknown` when the last round is older than 3 round intervals ([web.md](web.md#relay-list)). Candidates are not relays: they are a separate queue. Rules in [census.md](census.md#life-cycle). |
| Evidence words | Every surface names the method of a sighting `live`, `req`, `neg` or `import`. The column of `sightings` has the same name, `method`. Its reserved values `live_auth`, `req_auth`, `neg_auth` (used only with AUTH on, [data.md#sightings](data.md#sightings)) appear on surfaces as the base method plus `"access": "auth"`. The thing itself is a "sighting", its time "first seen". |
| Delay | `delay_ms` = first seen minus `created_at`, only for `live` sightings. For `req`, `neg` and `import` it is `null`: the time says when BigBrotr asked, not when the event propagated. |
| Coverage words | `seen`, `not_seen_in_covered_window`, `unknown` ([Sightings of an event](#res-sightings)). |
| Unknown is not zero | A value that was not measured is `null`, never `0` and never absent. |
| Content types | `application/json`; errors `application/problem+json`; the relay NIP-11 document `application/nostr+json`; the relay list as CSV `text/csv; charset=utf-8`; HTML `text/html; charset=utf-8`. |
| Headers | Every response: `x-request-id` (also in the logs and in the error body), `x-bigbrotr-as-of-ms`. Resources: `cache-control: private, max-age=60`. Operator resources: `cache-control: no-store`. All responses: `x-content-type-options: nosniff`. |

Release: v0.3.

Decides: C-API-4 (hex in views and API), C-API-7, C-API-8, C-WEB-16 ("sighting"), C-PRD-11 (coverage words), C-PRD-14 (state and health), R-10, R-12 (signature kept at lean), R-17.

<a id="documents"></a>
## One document per resource

A resource has one JSON shape, defined in this file, and one schema name. The HTTP body and the `--json` output of the CLI command for the same resource are the same document: same keys, same types, same order rules ([cli.md#json-contract](cli.md#json-contract)). The first key of every document is `"format": "bigbrotr.<name>/<major>"`, where `<name>` is the resource name in lower case with `_` between words; the same name is the key of the schema in `openapi.json` (`components.schemas`) and the argument of `bigbrotr schema json`.

| Schema | HTTP | CLI with `--json` | Kind |
|---|---|---|---|
| `bigbrotr.status/1` | `GET /v1/status` | `bigbrotr status` | object ([Status](#res-status)) |
| `bigbrotr.config/1` | `GET /v1/config` | — | object |
| `bigbrotr.meta/1` | `GET /v1/meta` | — | object ([Meta](#res-meta)) |
| `bigbrotr.event/1` | `GET /v1/events/{id}` | `bigbrotr event <id>` | object ([Event](#res-event)) |
| `bigbrotr.sightings/1` | `GET /v1/events/{id}/sightings` | `bigbrotr event <id> --absence` | page ([Sightings](#res-sightings)) |
| `bigbrotr.events/1` | `GET /v1/events`, `POST /v1/events/query` | `bigbrotr author`, `bigbrotr query` | page ([Event list](#res-events)) |
| `bigbrotr.count/1` | `GET /v1/count` | — | object ([Counts](#counts)) |
| `bigbrotr.relays/1` | `GET /v1/relays` | `bigbrotr relay list` | page ([Relays](#res-relays)) |
| `bigbrotr.relay_counts/1` | `GET /v1/relays/counts` | — | object |
| `bigbrotr.relay/1` | `GET /v1/relays/{scheme}/{host}[/{path}]` | `bigbrotr relay show <url>` | object ([Relay](#res-relay)) |
| `bigbrotr.checks/1` | `GET /v1/relays/…/checks` | `bigbrotr relay check <url>` (the rows of that run) | page |
| `bigbrotr.author/1` | `GET /v1/authors/{pubkey}` | — | object ([Author](#res-author)) |
| `bigbrotr.stats/1` | `GET /v1/stats/{table}` | `bigbrotr stats <view>`: one page per table the view reads | page ([Statistics](#res-stats)) |
| `bigbrotr.coverage/1` | `GET /v1/coverage` | `bigbrotr coverage` | page ([Coverage](#res-coverage)) |
| `bigbrotr.problem/1` | every error (`application/problem+json`) | every failed command | object ([Errors](#errors)) |

Rules:

- A page is `{"format", "items", "next", "plan", "as_of_ms"}` plus the fields of its resource ([Pagination](#pagination)). The CLI prints one page as one document; `--cursor` asks for the next page, and `--all` follows `next` and prints one page per line.
- A resource document has no `ok` key: success is HTTP 2xx and exit 0. A failure is a `bigbrotr.problem/1` document on both surfaces: in the HTTP body, and on the stdout of the CLI with `--json` (the text for people goes to stderr, and the exit code stays the one of [cli.md#exit-codes](cli.md#exit-codes)).
- Commands that are not resources have their own documents, `bigbrotr.<command>/1`, defined in [cli.md](cli.md); only these carry `ok`. The keys that tests read are fixed here too:

| Schema | Command | Keys read by tests | Defined in |
|---|---|---|---|
| `bigbrotr.doctor/1` | `bigbrotr doctor` | `data.events`, `data.sightings`, `invariants` | [cli.md#doctor](cli.md#doctor) |
| `bigbrotr.scrub/1` | `bigbrotr scrub` | `checked`, `bad` (count of bad rows), `bad_id`, `bad_sig`, `bad_ids` | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.config.check/1` | `bigbrotr config check` | — | [config.md#config-check](config.md#config-check) |
| `bigbrotr.census.status/1` | `bigbrotr census status` | — | [cli.md#census](cli.md#census) |
| `bigbrotr.sql/1` | `bigbrotr sql` | — | [cli.md#sql](cli.md#sql) |
| `bigbrotr.backup.list/1` | `bigbrotr backup list` | — | [cli.md#backup](cli.md#backup) |
| `bigbrotr.export/1` | `bigbrotr export` (the manifest) | — | [Export files](#export) |
| `bigbrotr.<command>/1` | `init`, `import`, `restore`, `prune`, `migrate` | — | [cli.md](cli.md) |
- A test runs each CLI command of the table and the HTTP request on the same database and compares the two documents byte for byte, after the volatile keys (`as_of_ms`, `heartbeat_age_s`) are removed.

Release: v0.3 (`status` from v0.2 on the CLI).

Decides: C-CLI-10, C-API-4

<a id="query-encoding"></a>
## GET query encoding

`GET /v1/events` takes the NIP-01 filter fields as query parameters. `POST /v1/events/query` takes the same filter as a JSON body.

- `ids`, `authors` and `kinds` accept a comma list or repeated parameters: `kinds=1,30023` equals `kinds=1&kinds=30023`.
- Tag values are only repeated parameters and are never split: `%23t=a&%23t=b` is two values; `%23r=wss://x.example/a,b` is one value `wss://x.example/a,b`.
- An empty value is a value: `%23d=` asks for the tag `d` with the empty string.
- The parameters of `/v1/events` and `/v1/count` are `ids`, `authors`, `kinds`, `#<letter>`, `since`, `until`, `limit`, `relay`, `cursor` (the `next` value of the previous page; `/v1/events` only) and, from v0.7, `search`. Unknown parameters are an error (`400 invalid-filter`), not ignored.
- `relay` is a canonical relay URL (the same rules as the registry).

A test sends a tag value that contains a comma and checks that it stays one value. A decoder that splits tag values on commas fails it.

Release: v0.3.

Decides: C-API-5 (REST resources with NIP-01 fields plus POST for long filters).

<a id="pagination"></a>
## Pagination

Every list is a page:

```json
{ "format": "bigbrotr.events/1", "items": [ … ], "next": "eyJrIjpb…" , "plan": "events_key", "as_of_ms": 1796812937104 }
```

- `next` is a stateless keyset cursor: base64url of `{"k": <sort key of the last row>, "f": <filter hash>}`. The filter hash is the first 8 bytes of BLAKE3 over the canonical JSON of the filter. The server keeps no cursor state; a restart invalidates nothing.
- A cursor sent with another filter gets `400 cursor-filter-mismatch`.
- Fixed order per resource: events by (`created_at` DESC, `id` ASC); sightings by (`first_seen` ASC, relay URL ASC); relays by the `sort` parameter, then URL; checks and sessions by time DESC.
- `limit`: default 100, maximum 500.
- A walk is not a snapshot. An event that arrives during a walk with a sort key after the cursor appears on a later page; one before the cursor does not. A fixed set comes from SQL or from an export with an insert-day cut ([Export files](#export)).
- `as_of_ms` is the time `w` of the last acknowledged batch ([flow.md](flow.md)): every row received before it is in the answer.

Release: v0.3.

Decides: C-API-6.

<a id="counts"></a>
## Counts

Every count is exact. `GET /v1/count` counts distinct ids on the key range of the chosen path (`uniqExact(id)`), or reads an exact statistics table. A count that cannot be exact inside the budget gets `422 query-too-broad`. No surface returns a count of unmerged rows, and no code runs a plain `count()` on a record table ([data.md](data.md)).

```text
$ curl -s 'http://localhost:7070/v1/count?kinds=7&%23e=9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'
{ "format": "bigbrotr.count/1", "count": 409, "basis": "distinct ids, tags path", "as_of_ms": 1796812937104 }
```

A count from a statistics table says up to which insert day it is complete: `"basis": "kind_day", "complete_to": "2026-12-09"`.

Why: ClickHouse does not remove duplicate rows in useful time (15 minutes after a replay, 74% of duplicate sightings and 99.8% of duplicate events were still there (measured)). A fast count of rows is wrong after any replay.

Release: v0.3.

Decides: R-09, the earlier "fast count with exact = false" (replaced: counts are exact or refused).

<a id="resources"></a>
## Resources

| Method and path | Returns | Path | Release |
|---|---|---|---|
| `GET /v1/meta` | what this installation has: version, schemas, access mode, provenance, levels, enabled surfaces, statistics state | PostgreSQL, configuration | v0.3 |
| `GET /v1/events/{id}` | signed event, storage level, sighting summary, marks | `id_index` | v0.3 |
| `GET /v1/events/{id}/sightings` | relays, method, first seen, transitions; coverage in three states | `id_index`, `sightings`, `sessions` | v0.3 |
| `GET /v1/events?…` | page of events, newest first | by filter | v0.3 |
| `POST /v1/events/query` | the same, with a NIP-01 filter in the body | by filter | v0.3 |
| `GET /v1/count?…` | exact count and its basis | by filter | v0.3 |
| `GET /v1/relays?…` | page of relays with filters | registry, `relay_latest`, statistics | v0.3 (state, collection); v0.4 (health, checks) |
| `GET /v1/relays/counts?by=…` | number of relays per state, health, network or country | registry, `relay_latest` | v0.3 (`scope`, `state`, `network`); v0.4 (`health`, `country`) |
| `GET /v1/relays/{scheme}/{host}[/path]` | one relay | registry, checks, statistics | v0.3; v0.4 checks |
| `GET …/sessions` | sessions of the relay | `sessions` | v0.3 |
| `GET …/checks` | checks of the relay over time | `checks` | v0.4 |
| `GET …/docs`, `GET …/docs/{sha256}` | NIP-11 document versions, one version | `docs` | v0.4 |
| `GET /v1/coverage?…` | history coverage of the collected relays, per relay or per month | `sessions` (`bb.coverage`), registry | v0.3 |
| `GET /v1/authors/{pubkey}` | current profile, counts per kind, follows, declared relays, where events are found, events per month | `current`, `author_kind`, `follows`, `relay_list`, `author_relay`, `by_author` | v0.4 |
| `GET /v1/stats/{table}` | a statistics table | the table ([statistics.md](statistics.md)) | the release of the table, from v0.4 |
| `GET /v1/status` | state of the roles with each role's status row (collect, census, maintain blocks), lag, governor, memory, disk, alerts (operator) | PostgreSQL status rows | v0.3 |
| `GET /v1/config` | loaded configuration without secrets, derived values, hash per role (operator) | PostgreSQL, the file | v0.3 |
| `GET /openapi.json`, `GET /docs` | OpenAPI 3.1 schema, HTML reference | — | v0.3 |
| `GET /docs/problems` | the error types | — | v0.3 |

<a id="res-event"></a>
### Event

```text
$ curl -si http://localhost:7070/v1/events/note1n5ku2g4lx5m8twwn5sx9cwfzsmsyg4pfdyel6tkej994tj5t7p4sp9yzg7
HTTP/1.1 200 OK
content-type: application/json
cache-control: private, max-age=60
x-request-id: 01JEZ6Q4T8M2V9K3R7C5N1B0XA
x-bigbrotr-as-of-ms: 1796812937104

{
  "format": "bigbrotr.event/1",
  "event": {
    "id": "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b",
    "pubkey": "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742",
    "created_at": 1795874591, "kind": 1,
    "tags": [["t", "nostr"], ["t", "relays"]],
    "content": "Ran the relay overlap numbers again on last month. …",
    "sig": "1a26f3c041b7a011147fba838553109abe0a91ed7c90ba3374454e60f3d34d709403798fd869f4d46ed28e05c176e5c9c1de94e302e8d83086d0e638faeb2107"
  },
  "level": "full",
  "verified": { "id": true, "sig": true, "at": "admission" },
  "ins": "2026-11-28",
  "sightings": { "provenance": "all", "relays": 27, "first_seen_ms": 1795874591412,
                 "by_method": { "live": 10, "req": 15, "neg": 2 }, "gone": 1 },
  "marks": { "deleted": false, "expired": false, "replaced": false },
  "references": { "replies": 14, "reactions": 31, "reposts": 3, "zaps": 2, "exact": true },
  "links": { "sightings": "/v1/events/9d2dc522…f06b/sightings" }
}
```

- `references`: exact counts of stored events that cite this event with an `e` tag, through `tags`: replies (kind 1), reactions (kind 7), reposts (kinds 6 and 16), zaps (kind 9735). They are counted inside the request budget; when the count does not fit, `references` is `null`, never an inexact number, so `exact` is always `true` when present.

- `ins`: the insert day of the first copy, the same value as the column `ins` of `bb.event` and of the export ([data.md#events](data.md#events)).
- `marks.deleted`: a kind 5 by the same author targets it (`e` or `a`, rules in [data.md](data.md)). `marks.expired`: a NIP-40 `expiration` in the past. `marks.replaced`: a newer version of a replaceable or addressable event exists. Marks need the `current` and `deletion` tables: before v0.4 they are `null`.
- In `public` mode an event with `marks.deleted` or `marks.expired` true has `content`, `tags` and `sig` set to `null`; `level` keeps its value. This is the behaviour of the archive relay, which does not serve such events.
- An id not in `id_index` while an insert day is marked for rebuild: `503 index-incomplete`. With the index complete: `404 not-found`.

<a id="res-sightings"></a>
### Sightings of an event

```text
$ curl -s 'http://localhost:7070/v1/events/9d2dc522…f06b/sightings?limit=3'
{
  "format": "bigbrotr.sightings/1",
  "items": [
    { "relay": "wss://relay.damus.io", "method": "live", "first_seen_ms": 1795874591412,
      "delay_ms": 412, "session": 81204331, "transitions": [] },
    { "relay": "wss://relay.nostr.bg", "method": "req", "first_seen_ms": 1795885502118,
      "delay_ms": null, "session": 81266012, "transitions": [] },
    { "relay": "wss://relay.snort.social", "method": "live", "first_seen_ms": 1795874591902,
      "delay_ms": 902, "session": 81203990,
      "transitions": [{ "state": "gone", "at_ms": 1796224200000, "session": 81630044 }] }
  ],
  "provenance": "all",
  "coverage": { "seen": 27, "not_seen_in_covered_window": 1203, "unknown": 252 },
  "next": "eyJrIjpbMTc5NTg3NDU5MTUxOSwid3NzOi8vcmVsYXkucHJpbWFsLm5ldCJdLCJmIjoiYzhhMSJ9",
  "plan": "id_index",
  "as_of_ms": 1796812937104
}
$ curl -s '…/sightings?coverage=not_seen_in_covered_window&limit=1' | jq -c '.items[]'
{"relay":"wss://nostr.einundzwanzig.space","coverage":"not_seen_in_covered_window","proof":{"session":81388120,"method":"neg","access":"anon","t_from":1795824000,"t_to":1795910400,"status":"ok","ended_ms":1796302818004}}
```

- One row per relay and method, with the first time seen. A relay that is an alias of another is never listed: its sightings belong to the relay ([census.md](census.md)).
- `coverage` splits the collected relays in three states. `seen`: a sighting exists. `not_seen_in_covered_window`: an `ok` history session covered the event's `created_at` for that relay and access class and did not find it. `unknown`: no such session. By default `items` lists the `seen` relays; `coverage=not_seen_in_covered_window` or `coverage=unknown` lists the others, each with the session that is the proof.
- `transitions` are `gone` and `back` from later audits ([collect.md](collect.md)).
- Provenance `off` for the event's insert period: `"provenance": "off"`, `items` empty, `coverage` `null`. The surface says "not recorded", never "0 relays" ([data.md](data.md)). With provenance switched off and on again, each period reports its own value.
- A neg sighting means "announced". A session where announced ids were not served is a `violation` ([collect.md](collect.md)).

<a id="res-events"></a>
### Event list

```text
$ curl -s 'http://localhost:7070/v1/events?authors=npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6&kinds=1,30023&since=1793491200&limit=2'
{
  "format": "bigbrotr.events/1",
  "items": [
    { "id": "c25bcd77…ea93", "pubkey": "74b5e5ee…9742", "created_at": 1796724012, "kind": 1,
      "tags": [], "content": "gm. backfill of 2023 done on my box", "sig": "…", "level": "full" },
    { "id": "9d2dc522…f06b", "pubkey": "74b5e5ee…9742", "created_at": 1795874591, "kind": 1,
      "tags": [["t","nostr"],["t","relays"]], "content": "Ran the relay overlap numbers…", "sig": "…", "level": "full" }
  ],
  "next": "eyJrIjpbMTc5NTg3NDU5MSwiOWQyZGM1MjIiXSwiZiI6IjQ0ZTAifQ",
  "plan": "events_key",
  "as_of_ms": 1796812937104
}
```

Ids and signatures are shortened here; the API always returns them in full.

```text
$ curl -s http://localhost:7070/v1/events/query -H 'content-type: application/json' \
  -d '{ "filter": { "kinds": [1], "#t": ["relays"], "since": 1796083200, "limit": 2 }, "relay": "wss://relay.nostr.bg" }'
{ "format": "bigbrotr.events/1", "items": [ … ], "next": null, "plan": "tags", "as_of_ms": 1796812937104 }
```

The body is `{"filter": <NIP-01 filter>, "relay": <URL>?, "cursor": <cursor>?}`, at most 64 KiB. One filter per request: a union of filters is the job of the archive relay.

<a id="res-relays"></a>
### Relays

`GET /v1/relays` filters: `scope` (`collected`, default, or `known`), `state`, `health`, `network` (`clearnet`, `tor`, `i2p`, `loki`), `nip` (supported NIP from the latest NIP-11), `software`, `requires` (`auth`, `payment`), `q` (substring of URL or name), `sort` (`events_30d`, `url`, `open_ms`, `last_check`), `format=csv`.

```text
$ curl -s 'http://localhost:7070/v1/relays?scope=known&health=up&network=tor&nip=77&limit=2'
{
  "format": "bigbrotr.relays/1",
  "items": [
    { "url": "ws://b4voatfe…ct52c63.onion", "network": "tor", "state": "active", "health": "up",
      "collected": true, "software": "strfry", "version": "1.0.4", "supported_nips": [1, 11, 40, 77],
      "open_ms": 1904, "last_check_ms": 1796812800000, "last_check_reason": null, "country": null,
      "events_30d": 410204, "only_here": { "month": "2026-11", "events": 29534, "share": 0.072 },
      "history": { "from": 1717200000, "covered_ratio": 1.0, "last_status": "ok" },
      "links": { "self": "/v1/relays/ws/b4voatfe…ct52c63.onion" } },
    { "url": "ws://mlzqqphw…te63hyzr.onion", "network": "tor", "state": "active", "health": "up",
      "collected": false, "software": "nostr-rs-relay", "version": "0.9.0", "supported_nips": [1, 11, 42, 77],
      "open_ms": 2610, "last_check_ms": 1796812740000, "last_check_reason": null, "country": null,
      "events_30d": null, "only_here": null, "history": null,
      "links": { "self": "/v1/relays/ws/mlzqqphw…te63hyzr.onion" } }
  ],
  "next": "eyJrIjpbIndzOi8vbWx6cXFw…",
  "plan": "relays",
  "as_of_ms": 1796812937104
}
```

- A relay known but not collected has `events_30d: null`, not `0`.
- `events_30d` comes from `relay_day`; `only_here` from `exclusive` for the last complete month ([statistics.md](statistics.md)). Both need provenance `all`.
- `history` summarises the relay's `req` and `neg` sessions ([data.md#sessions](data.md#sessions)): `from` is the oldest `created_at` covered by an `ok` session, `covered_ratio` the share of the window from `since` to now covered by `ok` sessions, `last_status` the status of the latest closed history session. `null` for a relay that is not collected or was never asked.
- `last_check_reason` is the reason of the latest `fail` or `unknown` check, `null` after an `ok`. `country` is the ISO 3166 code of the latest `geo` check, `null` when not measured. The filter `country` selects by it (v0.4).
- Before v0.4 (no census checks) `health` is `unknown` and the check fields are `null`.
- `format=csv` returns the same page as `text/csv; charset=utf-8`: one row per relay, one column per field, nested objects flattened with `_` (`only_here_share`), arrays joined with spaces, `null` as an empty cell.

`GET /v1/relays/counts?by=state|health|network|country&scope=collected|known` returns the number of relays per value, with the same filters as `/v1/relays`. A relay without a value (no `geo` check) counts under `null`. It is the source of the totals on the relay list and of the map page.

```text
$ curl -s 'http://localhost:7070/v1/relays/counts?by=network&scope=known'
{ "format": "bigbrotr.relay_counts/1", "by": "network", "scope": "known", "items": [ { "value": "clearnet", "relays": 20911 }, { "value": "tor", "relays": 693 } ],
  "total": 21604, "as_of_ms": 1796812937104 }
```

<a id="res-relay"></a>
### Relay

```text
$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com
{
  "format": "bigbrotr.relay/1",
  "url": "wss://relay.example.com", "network": "clearnet", "state": "active", "health": "up",
  "collected": true, "aliases": ["wss://relay.example.com/inbox", "wss://relay.example.com/nostr"],
  "discovered": { "at_ms": 1710144171000, "source": "event" },
  "latest": {
    "open":  { "at_ms": 1796825112000, "status": "ok", "ms": 187 },
    "read":  { "at_ms": 1796825112000, "status": "ok", "ms": 243, "events": 1 },
    "write": null,
    "nip11": { "at_ms": 1796824803000, "status": "ok", "software": "strfry", "version": "1.0.4",
               "supported_nips": [1, 2, 4, 9, 11, 22, 28, 40, 70, 77], "conformance_errors": [], "rule_version": 1 },
    "ssl":   { "at_ms": 1796817641000, "status": "ok", "verify": "ok", "not_after_ms": 1801180799000, "issuer": "Let's Encrypt" },
    "dns":   { "at_ms": 1796817641000, "status": "ok", "a": ["203.0.113.45"], "aaaa": [] },
    "http":  { "at_ms": 1796817641000, "status": "ok", "http_status": 101, "server": "nginx/1.26.2" },
    "net": null, "geo": null
  },
  "open_success": { "window": "7d", "attempted": 2016, "ok": 1998, "unknown": 0 },
  "collection": { "events_30d": 38204117, "only_here": { "month": "2026-11", "share": 0.004 },
                  "history": { "from": 1609459200, "covered_ratio": 0.98, "last_status": "ok" },
                  "days": [ { "day": "2026-11-12", "events": 1302118 }, … ] },
  "links": { "checks": "…/checks", "docs": "…/docs", "sessions": "…/sessions" },
  "as_of_ms": 1796825190104
}
```

- One resource, not a page: no `items`, no cursor, always `as_of_ms`.
- The check fields (`latest`, `open_success`) are defined in [census.md](census.md#reading); this file adds `collection` and `aliases`. `latest` has one entry per check type; `net` and `geo` are `null` when no database was given: the client tells "not measured" from "no value". Check status and reason words are those of [census.md](census.md) (`ok`, `fail`, `skip`, `unknown` with a reason from a closed list). A phase not reached is `null`, never `0 ms`. Host-level checks (DNS, TLS, address, location) are shared by every relay of the host.
- `write` holds the three facts of the write probe (`retained`, `accepted`, `stored`) when the probe is on ([census.md](census.md#write-probe)).
- `open_success` gives counts (rounds attempted, ok, unknown left out), never an uptime percentage.
- `collection` comes from the statistics tables and needs provenance `all`: `events_30d` and `days` (new (event, relay) pairs per `created_at` day, the last 30 days) from `relay_day`; `only_here` from `exclusive`; `history` from the sessions, the same object as in the relay list. It is `null` for a relay that is not collected.
- The path of an alias address returns that address with `"state": "alias"`, `"alias_of"` and no measurements.

```text
$ curl -s 'http://localhost:7070/v1/relays/wss/relay.primal.net/checks?type=open&since=1796688000&limit=2'
{
  "format": "bigbrotr.checks/1",
  "relay": "wss://relay.primal.net",
  "items": [
    { "type": "open", "round": 1748, "status": "ok", "ms": 71, "at_ms": 1796812803000 },
    { "type": "open", "round": 1746, "status": "fail", "reason": "timeout", "reason_text": "no TCP connect in 10 s",
      "ms": null, "at_ms": 1796812203000 }
  ],
  "next": "eyJrIjpbMTc5NjgxMjQwMzAwMF19", "plan": "checks", "as_of_ms": 1796812937104
}
```

`…/docs` lists the NIP-11 versions (sha256, first and last time fetched). `…/docs/{sha256}` returns `{"sha256", "fetched_ms", "document": <parsed JSON>}`, or `"raw": "<string>"` when the stored body is not valid JSON. `…/sessions?method=&status=&since=` lists sessions with `method`, `access`, `t_from`, `t_to`, `started_ms`, `ended_ms`, `found`, `missing`, `status`.

<a id="res-author"></a>
### Author

`GET /v1/authors/{pubkey}` (hex, `npub1…`, `nprofile1…`): the current kind 0 (winner of `current`), the number of stored versions, counts per kind with their storage level (`author_kind`), first and last `created_at`, the follow count (`follows`), the declared relays of the current kind 10002 (`relay_list`), the relays where the author's events are found (`author_relay`), and the outbox check: for each declared relay the share of the author's events seen there in 90 days, `null` when the relay is not collected.

```text
$ curl -s http://localhost:7070/v1/authors/npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
{
  "format": "bigbrotr.author/1",
  "pubkey": "74b5e5ee…9742",
  "profile": { "id": "1c0f…a2d9", "created_at": 1795012003, "versions": 4,
               "content": "{\"name\":\"mara\",\"about\":\"…\",\"nip05\":\"mara@example.org\"}", "level": "full" },
  "events": { "total": 1840, "first_created_at": 1672531201, "last_created_at": 1796724012 },
  "kinds": [ { "kind": 1, "events": 1203, "level": "full" }, { "kind": 7, "events": 590, "level": "meta" }, … ],
  "follows": 412,
  "relay_list": [ { "url": "wss://relay.damus.io", "marker": "", "share_90d": 0.97 },
                  { "url": "wss://inbox.example.org", "marker": "read", "share_90d": null } ],
  "found_on": [ { "url": "wss://relay.damus.io", "events": 1771 }, … ],
  "months": [ { "month": "2026-11", "events": 61 }, … ],
  "as_of_ms": 1796812937104
}
```

- `profile` is `null` when no kind 0 is stored; `follows` and `relay_list` are `null` when no kind 3 or kind 10002 is stored at `full` or `lean`.
- `found_on` comes from `author_relay` and needs provenance `all`; `share_90d` is `null` for a relay that is not collected.
- `months` counts the author's events per `created_at` month through `by_author`, inside the request budget.
- An author with no stored event: `404 not-found` (with the index complete).

Release: v0.4.

<a id="res-stats"></a>
### Statistics

`GET /v1/stats/{table}` reads one statistics table: `kind_day`, `replication`, `exclusive`, `relay_kind_month`, `author_day` (daily and monthly active authors, exact), and the later tables of [statistics.md](statistics.md). Parameters: `from`, `to` (days or months), `kinds`, `relay`, `limit`, `cursor`. The response is a page whose `items` are the rows of the table's `bb.*` view, summed over `ins` ([statistics.md#reads](statistics.md#reads)), with `complete_to`: the last insert day the job finished. An unknown table or a table of a later release: `404 not-found`. A table that is being rebuilt: `503 index-incomplete` with the age of the last good state. A statistics resource arrives in the release of its table, from v0.4.

```text
$ curl -s 'http://localhost:7070/v1/stats/kind_day?from=2026-11-01&to=2026-11-30&kinds=1,7&limit=2'
{ "format": "bigbrotr.stats/1", "table": "kind_day", "items": [ { "day": "2026-11-30", "kind": 1, "n": 512004, "bytes": 151200331 },
                                  { "day": "2026-11-30", "kind": 7, "n": 801233, "bytes": 2403699 } ],
  "next": "eyJrIjpb…", "plan": "kind_day", "complete_to": "2026-12-09", "as_of_ms": 1796812937104 }
```

<a id="res-coverage"></a>
### Coverage

`GET /v1/coverage` answers "how much of the past did the relays give us". It reads the closed `req` and `neg` sessions of the collected relays ([data.md#sessions](data.md#sessions), view `bb.coverage`). Parameters: `by` (`relay`, default, or `month`), `relay`, `network`, `state`, `method` (`req`, `neg`), `status`, `since` and `until` (months), `limit`, `cursor`. Statuses and the rule "a window without an `ok` session is unknown" are those of [data.md#sessions](data.md#sessions).

```text
$ curl -s 'http://localhost:7070/v1/coverage?network=clearnet&limit=1'
{ "format": "bigbrotr.coverage/1", "items": [ { "relay": "wss://relay.nostr.bg", "method": "req", "covered_ratio": 0.41,
               "windows": [ { "t_from": 1704067200, "t_to": 1796083200, "status": "ok" },
                            { "t_from": 1688169600, "t_to": 1704067200, "status": "interrupted" } ],
               "refused": 0, "next_window": { "t_from": 1577836800, "t_to": 1688169600, "queue_position": 212 } } ],
  "next": "eyJrIjpb…", "plan": "coverage", "as_of_ms": 1796812937104 }
$ curl -s 'http://localhost:7070/v1/coverage?by=month&since=2026-12&limit=1'
{ "format": "bigbrotr.coverage/1", "items": [ { "month": "2026-12", "relays": 1604, "complete": 1301, "partial": 162, "refused": 96, "not_yet": 45, "events": 58200000 } ],
  "next": "eyJrIjpb…", "plan": "coverage", "as_of_ms": 1796812937104 }
```

- `by=relay`: one item per relay and method. `windows` lists the covered and failed windows on the `created_at` axis, merged when adjacent with the same status; a gap between windows was never asked and is unknown. `next_window` is `null` when the scheduler has nothing queued for the relay.
- `by=month`: one item per `created_at` month. `complete`: relays with an `ok` session over the whole month for every collected kind; `partial`: some of it; `refused`: a session refused the window (auth, age or size); `not_yet`: no session yet. `events` is the exact count of stored events of the month (`kind_day`).
- Release: v0.3.

<a id="res-meta"></a>
### Meta

```text
$ curl -s http://localhost:7070/v1/meta
{
  "format": "bigbrotr.meta/1",
  "software": { "version": "0.3.0", "commit": "3f9c2ab" },
  "schema": { "clickhouse": 6, "postgres": 4 },
  "access": "loopback",
  "provenance": [ { "from_day": "2026-01-02", "to_day": null, "mode": "all" } ],
  "levels": { "default": "full", "rules": { "7": "lean", "20000-29999": "skip" } },
  "surfaces": { "api": true, "web": true, "census": false, "geo": false, "relay": false, "mcp": false, "search": "disabled" },
  "statistics": { "complete_to": "2026-12-09" },
  "budget": { "max_rows_to_read": 200000000, "max_time_ms": 10000 },
  "as_of_ms": 1796812937104
}
```

`/v1/meta` holds no host names, paths, relay lists or resource values. It is served in every mode. The "About this instance" page renders it ([web.md](web.md#about)).

<a id="res-status"></a>
### Status and configuration

`/v1/status` is the resource of the status page and of an external check (cron, Uptime Kuma). It reads the status row that each role writes to PostgreSQL every 10 s, so it works with ClickHouse stopped.

```text
$ curl -s -H "authorization: Bearer $OPS" http://localhost:7070/v1/status
{ "format": "bigbrotr.status/1", "bigbrotr": "0.4.0", "as_of_ms": 1810112043000,
  "config_hash": "3c1f9a02", "config_applied": true, "schema": { "clickhouse": 8, "postgres": 5 },
  "roles": {
    "collect": { "state": "running", "since_ms": 1810111862000, "heartbeat_age_s": 4,
      "relays": { "live": 18, "connecting": 1, "backoff": 1, "history": 19, "history_done": 0, "rotated_out": 0 },
      "ingest": { "events_per_s": 6.4, "copies_per_s": 43.1, "repeated_bodies_ratio": 0.0 },
      "governor": { "credit_ratio": 1.0, "parts_max": 7, "merge_pool_ratio": 0.03, "wanted": 1204 } },
    "census": { "state": "running", "since_ms": 1810111862000, "heartbeat_age_s": 7, "round": 1,
      "last_round_ms": 1810111921000, "relays": { "up": 19, "flaky": 0, "down": 1, "unknown": 0 } },
    "serve": { "state": "running", "since_ms": 1810111863000, "heartbeat_age_s": 0,
      "listen": "127.0.0.1:7070", "access": "loopback", "requests": 0 },
    "maintain": { "state": "idle", "since_ms": 1810111862000, "heartbeat_age_s": 9,
      "next": [ { "job": "backup", "at_ms": 1810198260000 } ] } },
  "lag": { "admit_s": 0.03, "epoch_s": 2.0, "chain_s": 0.07, "derived_s": 0.9, "live_p95_s": 1.8 },
  "disk": { "used_bytes": 312004118, "free_bytes": 212118002176, "free_ratio": 0.91,
            "history_stop_ratio": 0.25, "collect_stop_ratio": 0.20, "refuse_ratio": 0.15 },
  "memory": { "collect": { "used_bytes": 402653184, "limit_bytes": 1638924288 } },
  "backup": { "target": null, "last_ok_ms": null, "last_drill_ms": null },
  "alerts": [],
  "warnings": [ { "id": "backup.target_missing", "since_ms": 1810111862000,
    "message": "no backup target", "fix": "set BIGBROTR_BACKUP_URL in .env, then docker compose up -d" } ] }
```

`roles` is an object keyed by role name (`collect`, `census`, `serve`, `maintain`): a role is read as `.roles.collect`, and a role that does not run is absent. Each role has `state` (`running`, `idle`, `stopped`, `stale`), `since_ms`, `heartbeat_age_s`, and the fields of its versioned status row ([flow.md#status](flow.md#status)): relays, ingest and governor for collect; round and health counts for census; listen address and access mode for serve; next jobs for maintain. A role whose heartbeat is older than 3 ticks has `"state": "stale"`. `lag` gives seconds per stage, `disk` the free share and the three guards ([flow.md#disk](flow.md#disk)), `memory` the limit and cgroup reading per service, `alerts` the firing alerts (name, rule, value, since_ms), `warnings` the findings that need the operator. `bigbrotr status --json` prints this same document ([cli.md#status](cli.md#status)).

`/v1/config` returns the loaded `bigbrotr.toml` without secrets, the values derived at start, and the configuration hash of each running role. Both are operator resources: on loopback they need nothing; in `token` and `public` mode they need a token. They are never served to an anonymous request in `public` mode.

Release: resources as in the table above.

Decides: C-API-5, C-API-8, C-WEB-3 (status from PostgreSQL), R-15, R-22, R-30 (aliases), R-33, R-36, R-54 (no `/status` and `/config` in public mode), C-API-18 (deletion marks, extended to public HTTP).

<a id="errors"></a>
## Errors

Every error is `application/problem+json` (RFC 9457), schema `bigbrotr.problem/1`: `format`, `type`, `title`, `status`, `detail`, `fix`, `request_id`, and the fields of the type. The CLI prints the same document with `--json` when a command fails; there `status` is the HTTP status the same error has in the API, and `request_id` is absent. `type` is a relative path that the instance documents in `/docs/problems`.

```text
$ curl -si 'http://localhost:7070/v1/events?kinds=1&limit=500&since=1577836800&until=1796083200&%23x=y'
HTTP/1.1 422 Unprocessable Content
content-type: application/problem+json
x-request-id: 01JEZ7B1Q0D5F8T2W6H4Y9M3KC

{
  "format": "bigbrotr.problem/1",
  "type": "/docs/problems#query-too-broad",
  "title": "The filter needs more than one request budget",
  "status": 422,
  "detail": "the plan would read about 1.9 G rows; the budget is 200 M rows or 10 s",
  "budget": { "max_rows_to_read": 200000000, "max_time_ms": 10000 },
  "estimate": { "rows": 1900000000, "plan": "tags" },
  "fix": ["add authors", "narrow since/until", "use SQL for scans"],
  "request_id": "01JEZ7B1Q0D5F8T2W6H4Y9M3KC"
}
```

| type | status | When | What to do |
|---|---|---|---|
| `invalid-filter` | 400 | unknown parameter, invalid id, too many values; `errors[]` lists each field | fix the fields shown |
| `cursor-filter-mismatch` | 400 | cursor of another filter | start again without a cursor |
| `token-required` | 401 | no valid token where the mode or the resource needs one | `Authorization: Bearer …` |
| `not-found` | 404 | id or relay not present, index complete | — |
| `body-too-large` | 413 | POST body over 64 KiB | split the filter |
| `query-too-broad` | 422 | the estimate is over the request budget | narrow it, or use SQL |
| `rate-limited` | 429 | the token or address quota is used | wait for `retry-after` |
| `index-incomplete` | 503 | not found while a lookup table is rebuilt for an insert day; `detail` names the day and the progress | wait for `retry-after` |
| `busy` | 503 | the query queue of `serve` is full | wait for `retry-after` |
| `store-unavailable` | 503 | ClickHouse does not answer | see `/v1/status` |

The 422 says why, how much it would cost and which fields to add. The `503 index-incomplete` keeps "not indexed yet" from looking like "does not exist". An error body echoes input only as JSON strings, cut at 256 characters.

Release: v0.3.

Decides: C-API-9.

<a id="access"></a>
## Access modes

`serve` has three access modes, set in `[serve] access` ([config.md](config.md)). The same rules hold for the API, the web interface, the archive relay and MCP: they are one process and one listener.

| | `loopback` (default) | `token` | `public` |
|---|---|---|---|
| Who may connect | peers on this machine only | anyone | anyone |
| Anonymous request | everything | `401 token-required` | read-only API and web pages |
| Valid token | not needed | everything | everything, including the operator view |
| `/v1/status`, `/v1/config`, status and config pages | yes | token | token only |
| `/v1/meta` | yes | yes | yes |
| MCP `sql` tool (v0.7) | stdio only | token | token only |
| Budget per request | loopback values | loopback values | public values |
| Quota | none | per token, if written | per token; per client address for anonymous requests |
| `/metrics` | never on this listener | never | never |
| ClickHouse SQL port | never exposed by `serve` | never | never |

Rules:

- In `loopback` mode `serve` answers only peers on this machine: 127.0.0.0/8, ::1, and, inside a container, the host's address on the container network (its default gateway, the source of a connection to a port published on 127.0.0.1). Every other peer gets `401 token-required`. So a port published to the network by mistake (`7070:7070` instead of `127.0.0.1:7070:7070`) gives strangers nothing. Outside a container, `serve` refuses to start in `loopback` mode on a non-loopback listen address.
- In `token` mode `serve` refuses to start without a tokens file that holds at least one token.
- In `public` mode an anonymous request never sees the path of a relay with `secret_path` ([census.md#url-rules](census.md#url-rules), R11): the URL is written with the path replaced by `/…`, and the relay resource is not found by its full URL. The `reader` SQL user is never served anonymously, so the raw `relays.url` stays an operator view. Test: `public_hides_secret_paths`.

```text
server$ bigbrotr serve
error: access = "token" needs BIGBROTR_TOKENS_FILE with at least one token
  write one with: printf 'ops %s unlimited\n' "$(openssl rand -hex 24)" > /etc/bigbrotr/tokens; chmod 600 /etc/bigbrotr/tokens
server$ bigbrotr serve
INFO serve: listening addr=0.0.0.0:7070 access=token tokens=1 (ops)
WARN serve: plain HTTP on a non-loopback address; put TLS in front (reverse proxy)
```

Open: the source address of a connection to a published port differs in rootless Docker and in Podman. The v0.3 deploy test checks the peer rule on rootful Docker (the supported path) and records the others.

- The tokens file (named by `BIGBROTR_TOKENS_FILE`, [config.md](config.md#serve)) has one token per line: name, secret, quota in rows read per minute (`unlimited` or a number with `M`/`G`). `serve` refuses to start if the file is readable by group or others. Secrets are compared in constant time. The file is read again on `SIGHUP`.

```text
# name    secret                                              rows per minute
ops       9f2c4d0e…e1a7                                        unlimited
laptop    41bd77a2…07c3                                        2G
agent     c0ffee19…3b19                                        200M
```

- A quota counts rows read, not requests: a lookup by id costs a few thousand rows, a scan millions. Responses carry the IETF RateLimit headers (draft): `ratelimit-policy: "rows";q=200000000;w=60` and `ratelimit: "rows";r=161204331;t=41`.
- `public` mode: anonymous requests get the public budget and a quota per client address of 200 M rows per minute and at most 4 requests at once (start values). The address is the IPv4 address, or the IPv6 /64.
- The client address is the TCP peer, unless the peer is in `[serve] trusted_proxies` (CIDR list, empty by default). From a trusted peer `serve` takes the rightmost address of `X-Forwarded-For` (or `Forwarded: for=`) that is not itself a trusted proxy. From any other peer it ignores these headers.
- A browser logs in once with a token and gets a session cookie: random 128-bit id, held in `serve` memory, `HttpOnly`, `SameSite=Strict`, `Secure` unless the request came over loopback without a trusted proxy, 12 h life (start value). A restart ends all sessions. Scripts use `Authorization: Bearer`.
- Cross-origin requests are refused unless the origin is in `[serve] allowed_origins` (empty by default).
- TLS is the job of a reverse proxy. The documentation ships a Caddy example ([deploy.md](deploy.md)).

Why `public` exists: a user who wants a public dashboard of their own instance sets one key and one proxy. The risk is a stranger who spends CPU and disk; the budget and the per-address quota bound it. The project itself runs no public instance.

Release: `loopback` and `token` v0.3; `public`, `trusted_proxies` and per-address quotas v0.4.

Decides: C-API-11, C-WEB-14, C-OUT-4, R-53, R-54, R-44 (the `[serve]` table), C-OUT-2 (`allowed_origins`).

<a id="openapi"></a>
## OpenAPI

The schema is generated from the code (`utoipa`, OpenAPI 3.1) and committed as `docs/openapi.json`. The full gate fails when the committed file differs from the generated one. `/openapi.json` serves it. `/docs` serves an HTML reference built at compile time, with no external script, font or style. Nobody writes the schema by hand. Users generate clients from it; the project ships no SDK.

```yaml
openapi: 3.1.0
info: { title: BigBrotr, version: 0.3.0 }
paths:
  /v1/events/{id}:
    get:
      operationId: getEvent
      parameters:
        - { name: id, in: path, required: true,
            schema: { type: string, pattern: '^([0-9a-f]{64}|note1[02-9ac-hj-np-z]+|nevent1[02-9ac-hj-np-z]+)$' } }
      responses:
        '200': { content: { application/json: { schema: { $ref: '#/components/schemas/EventView' } } } }
        '404': { $ref: '#/components/responses/Problem' }
        '503': { $ref: '#/components/responses/Problem' }
components:
  schemas:
    Event:
      type: object
      required: [id, pubkey, created_at, kind, tags, content, sig]
      properties:
        id:      { type: string, pattern: '^[0-9a-f]{64}$' }
        pubkey:  { type: string, pattern: '^[0-9a-f]{64}$' }
        created_at: { type: integer, format: int64 }
        kind:    { type: integer, minimum: 0, maximum: 65535 }
        tags:    { type: [array, 'null'], items: { type: array, items: { type: string } }, description: null when level = meta }
        content: { type: [string, 'null'], description: null when level is lean or meta }
        sig:     { type: [string, 'null'], pattern: '^[0-9a-f]{128}$', description: null when level = meta }
    Page:
      type: object
      required: [items, next, plan, as_of_ms]
```

A test runs every example of the documentation against a real instance and validates the response against the schema.

Release: v0.3.

Decides: C-OUT-11 (OpenAPI yes, no SDK), the OpenAPI section of the API preview.

<a id="versioning"></a>
## Versioning

- Until v0.5, `/v1` may change; every change is in the "upgrade" section of the release notes.
- From v0.5, `/v1` changes only by adding fields, parameters and resources. A breaking change makes `/v2`, which lives next to `/v1` for at least two releases.
- A client must ignore unknown fields.

Release: v0.5 (frozen).

Decides: C-OUT-1 ("/v1 no longer breaks" at the stable release), R-45.

<a id="sql"></a>
## Read-only SQL

Read-only SQL is the most powerful surface and the first one (v0.3). The migration creates the user `reader` with the profile `bb_reader` and two readable databases: `bigbrotr` with the raw tables (binary ids, internal columns) and `bb` with the documented views (hex ids, read rules applied). Tools, notebooks and agents use `reader`, never the write credentials. `bigbrotr sql` connects as `reader` with the Compose secret and prints a table on a terminal, JSONL off a terminal, or writes Parquet or CSV with `--out` ([cli.md](cli.md)). The official ClickHouse client works the same way.

<a id="sql-limits"></a>
### The reader user and its limits

```sql
-- migrations/clickhouse/0005_reader.sql. The password comes from the secret ch_reader at migrate time.
CREATE SETTINGS PROFILE bb_reader SETTINGS
    readonly = 2,                              -- SELECT; SET only inside these constraints
    max_execution_time = 600 MAX 3600,         -- a session may raise it, up to one hour
    max_memory_usage = 4000000000 CONST,
    max_threads = 4 CONST,
    max_concurrent_queries_for_user = 16,      -- serve and SQL users together (start value)
    max_result_bytes = 1000000000 CONST,
    workload = 'reads' CONST;
CREATE USER reader IDENTIFIED WITH sha256_password BY '…' SETTINGS PROFILE bb_reader;
GRANT SELECT ON bigbrotr.* TO reader;
GRANT SELECT ON bb.* TO reader;

-- the CPU share of every read (R-27): writes first, reads take at most half the cores
CREATE RESOURCE cpu (MASTER THREAD, WORKER THREAD);
CREATE WORKLOAD all;
CREATE WORKLOAD writes IN all SETTINGS priority = 0;
CREATE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = 14;   -- half the CPU slots (start value)
```

- `serve` connects as `reader` too, so every API read is inside the same CPU share. The writer users (`collect`, `census`, `admin`) run in `writes`.
- `max_concurrent_threads` is written by `migrate` from the core count of the ClickHouse host: half the CPU slots (start value). The limits are the ones of [flow.md](flow.md#reader-limits); this section is their SQL.
- The values were measured with readers at 4 threads and 4 GB: point reads (event by id, relays of an event, a tag, a relay page, `kind_day`, `replication`) kept the writer at full rate up to 128 clients, p99 under 200 ms except the relays of an event (494 ms at 128 clients) (measured).

Open: the CPU share by workload was not tested under the writer. The read-load test ([code.md](code.md#load-test)) checks it before v0.3; if it does not hold, the fallback is `concurrent_threads_soft_limit_num` on the server.

```text
$ clickhouse client --host localhost --user reader --password "$(cat secrets/ch_reader)"
reader@localhost :) INSERT INTO bigbrotr.relays VALUES (1, 'wss://x', 1);
Code: 164. DB::Exception: reader: Cannot execute query in readonly mode. (READONLY)
reader@localhost :) SELECT count() FROM bigbrotr.events WHERE positionCaseInsensitive(content, 'negentropy') > 0;
Code: 159. DB::Exception: Timeout exceeded: elapsed 600.000312 seconds, maximum: 600. (TIMEOUT_EXCEEDED)
```

`bigbrotr sql` adds a hint to a timeout: "add kind and a created_at range, or raise max_execution_time for this session (SET max_execution_time = 3600)". With `readonly = 2` the user can raise the time up to the profile maximum; memory, result size and the workload stay fixed.

<a id="sql-views"></a>
### The documented views

Two families. Scan views count and group; they show hex ids and readable columns. Lookup views are parametric views: they take an id, an author or a tag in hex, convert it once and hit the key. A `WHERE id = '…'` on a scan view works but reads everything; the comment at the top of each view says so.

The list of views, their columns and their rules is in [data.md](data.md#views); that table is the contract. Two definitions as examples:

```sql
-- migrations/clickhouse/0006_views.sql (excerpt)
CREATE VIEW bb.event AS
SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, kind, created_at,
       tags, if(level = 'full', content, NULL) AS content, level, content_len, ins
FROM bigbrotr.events FINAL;

CREATE VIEW bb.sightings_of AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8) LIMIT 1)
SELECT {id:String} AS id, r.url AS relay_url, toString(s.method) AS method,
       min(s.first_seen) AS first_seen,
       if(method = 'live', toUnixTimestamp64Milli(min(s.first_seen)) - any(s.created_at) * 1000, NULL) AS delay_ms
FROM bigbrotr.sightings AS s INNER JOIN bigbrotr.relays AS r ON r.id = s.relay
WHERE s.created_at = (SELECT created_at FROM loc) AND s.id = unhex({id:String})
GROUP BY relay_url, method
COMMENT 'Which relays had event {id}, by method, first seen when. Reads about 10 rows.';
```

Rules:

- View and column comments are the only schema text. `bigbrotr schema docs` renders them into the reference and `SCHEMA.md`; a test checks that the file is fresh.
- The views are a public interface from v0.3 and frozen at v0.5. The raw tables are not: they change with migrations.
- Every view has a test on real engines, and the same test runs on the DuckDB form of the views over an export ([Export files](#export)).
- A view must stay within 1.2 times the time of the raw-table query on the recipe queries; a test measures it.

<a id="sql-recipes"></a>
### Recipes

The documentation ships SQL recipes: the ten questions below and the reference analyses. Each recipe runs in a test against a test database. Exit test of v0.3: after the corpus import, the reference analyses A01 to A08 give the same numbers in ClickHouse as DuckDB gives on the corpus Parquet. The catalog row of each question is in [data.md](data.md).

```sql
-- 1. One event by id (q-1)
SELECT id, pubkey, kind, created_at, level, substring(content, 1, 48) AS content
FROM bb.event_by_id(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b');

-- 2. Which relays had it, seen when (q-31, q-32)
SELECT relay_url, method, first_seen, round(delay_ms / 1000, 2) AS delay_s
FROM bb.sightings_of(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b')
ORDER BY first_seen LIMIT 6;

-- 3. The latest profile of an author (q-23)
SELECT created_at, JSONExtractString(content, 'name') AS name, JSONExtractString(content, 'nip05') AS nip05
FROM bb.current_profile WHERE pubkey = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742';

-- 4. Summary of an author (q-7)
SELECT count() AS events, toDate(toDateTime(min(created_at))) AS first, toDate(toDateTime(max(created_at))) AS last,
       arraySort(groupUniqArray(kind)) AS kinds
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = []);

-- 5. Who mentions a pubkey, by kind, in the last 30 days (q-13)
SELECT kind, count() AS events, uniqExact(pubkey) AS authors
FROM bb.tagged(name = 'p', value = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742')
WHERE created_at >= toUnixTimestamp(now() - INTERVAL 30 DAY)
GROUP BY kind ORDER BY events DESC;

-- 6. Trend of a hashtag, day by day (q-15)
SELECT toDate(toDateTime(created_at)) AS day, count() AS events
FROM bb.tagged(name = 't', value = 'bitcoin')
WHERE created_at >= 1796083200 AND created_at < 1796774400
GROUP BY day ORDER BY day;

-- 7. On how many relays an event is, by kind, in one month (q-64); the view bb.replication answers it in ms
SELECT kind, quantileExact(0.5)(copies) AS p50, quantileExact(0.9)(copies) AS p90,
       countIf(copies = 1) AS on_one_relay, count() AS events
FROM (SELECT id, any(kind) AS kind, uniqExact(relay_url) AS copies FROM bb.sighting
      WHERE created_at >= 1793491200 AND created_at < 1796083200 GROUP BY id)
WHERE kind IN (0, 1, 3, 7, 10002) GROUP BY kind ORDER BY kind;

-- 8. Publication delay, live sightings only (q-67)
SELECT kind, round(quantile(0.5)(d), 2) AS p50_s, round(quantile(0.95)(d), 1) AS p95_s,
       countIf(d < -60) AS future_dated, count() AS events
FROM (SELECT id, any(kind) AS kind, (toUnixTimestamp64Milli(min(first_seen)) - any(created_at) * 1000) / 1000 AS d
      FROM bb.sighting WHERE method = 'live' AND created_at >= 1796083200 AND created_at < 1796774400 GROUP BY id)
GROUP BY kind ORDER BY events DESC LIMIT 5;

-- 9. Coverage of a relay's history (q-53, q-58): a window without an ok session is unknown, not empty
SELECT method, status, count() AS sessions, sum(found) AS found,
       toDate(toDateTime(min(t_from))) AS from_day, toDate(toDateTime(max(t_to))) AS to_day
FROM bb.session WHERE relay_url = 'wss://relay.primal.net' AND method IN ('req', 'neg')
GROUP BY method, status ORDER BY method, sessions DESC;

-- 10. A substring search in the content (q-88): always with a kind and a time range
SELECT count() AS hits, uniqExact(pubkey) AS authors
FROM bb.event WHERE kind = 1 AND created_at >= 1790812800
  AND positionCaseInsensitive(content, 'negentropy') > 0;
```

Live `first_seen` is the local receive time: the clock offset alert `ClockOffset` (above 100 ms, [flow.md](flow.md)) bounds the error of recipe 8. Recipe 7 on raw sightings reads one month: about 6 min (estimate); the statistics table reads it in 19 ms for all months (measured). A recipe over a whole archive with no kind and no range hits the profile time limit by design.

Release: v0.3 (user, views, recipes); v0.4 (current-state and v0.4 statistics views).

Decides: C-API-1 (raw tables plus `bb` views), C-API-2 (`bb`), C-API-3 (`bigbrotr sql`), C-API-4, R-06 (the `bb.*` views are tested; analytics SQL in files), R-27 (reader limits and CPU share), R-53 (read-only SQL user), C-OUT-11 (SQL recipes run in a test).

<a id="export"></a>
## Export files

`bigbrotr export` writes a self-contained folder for analysis outside ClickHouse, a readable copy without the system, and moving data between installations ([cli.md](cli.md) for the command). The real backup is `bigbrotr backup` ([deploy.md](deploy.md)).

```text
exports/2026-11/
├── MANIFEST.json      # written last: present = complete
├── SHA256SUMS         # sha256sum -c SHA256SUMS works everywhere
├── SCHEMA.md          # from the column comments, the same text as the SQL reference
├── views.sql          # the bb.* views in DuckDB form, over the files
├── relays/part-0000.parquet
├── sessions/part-0000.parquet                     # sessions whose window overlaps the filter
├── events/month=2026-11/part-0000.parquet …
└── sightings/month=2026-11/part-0000.parquet …
```

| Topic | Rule |
|---|---|
| Formats | Parquet (default, ZSTD) and JSONL (ZSTD). CSV only through `bigbrotr sql --out x.csv`. |
| Partitions | Month of `created_at`, Hive style (`month=2026-11`), the same cut as the store partitions. |
| Files | 256 MB to 1 GB, sorted like the store key, row groups of about 1 M rows (start value). |
| Columns | As the `bb.*` views: hex ids, `level`, `content` null when not kept. `schema_version` is the number of the last applied ClickHouse migration; every Parquet file repeats it as `bigbrotr.schema_version` in its metadata. |
| Selection | By first insert day (`ins`), never by `created_at` alone. The cut is written in the manifest. |
| Incremental | `--after <MANIFEST.json>`: every row that entered after that cut, whatever its `created_at`. Correct when history arrives late. |
| JSONL events | Exactly the signed event, nothing more. `lean` and `meta` events are not written to JSONL, because they are not valid Nostr events; the command counts them. |
| JSONL provenance | A separate `sightings.jsonl`, joined by id: `{"id", "relay", "method", "first_seen_ms"}`. No field is added to the event. |
| Checksums | SHA-256 and BLAKE3 per file, in the manifest and in `SHA256SUMS`. |

```json
{
  "format": "bigbrotr.export/1",
  "created": "2026-12-09T11:20:07Z",
  "software": { "version": "0.4.0", "commit": "3f9c2ab" },
  "schema_version": 8,
  "cut": { "ins_max_day": "2026-12-09", "as_of_ms": 1796813892000 },
  "filter": { "kinds": [1, 7], "since": 1793491200, "until": 1796083200 },
  "collect": { "config_hash": "e67d23e7820c", "provenance": "all", "levels": { "1": "full", "7": "lean" } },
  "after": null,
  "tables": { "events": { "rows": 149369213, "files": 38 }, "sightings": { "rows": 1446000000, "files": 26 },
              "sessions": { "rows": 2113904, "files": 1 }, "relays": { "rows": 21604, "files": 1 } },
  "files": [ { "path": "events/month=2026-11/part-0000.parquet", "bytes": 981402331, "rows": 4021118,
               "created_at": [1793491200, 1793563911], "blake3": "6b1e0c…d40f", "sha256": "e3a7f1…90c2" } ]
}
```

```text
$ duckdb -init ./exports/2026-11/views.sql
D SELECT kind, level, count(*) AS events, count(content) AS with_content FROM bb.event GROUP BY ALL ORDER BY kind;
```

A query written against the instance's `bb.*` views runs on the export with no change. Measured reference: the Python corpus, 167.4 M events and 3.86 G sightings, takes 111 GB in Parquet (measured).

Exit tests: an export read with DuckDB has the schema and counts of its manifest; export then import gives the same rows ([data.md](data.md)); two exports of the same cut have equal file lists and checksums.

Open: byte-identical Parquet output from ClickHouse for the same cut (row group boundaries, metadata timestamps) is not verified. If the test fails, the promise becomes "equal rows and equal manifests, sorted", and the checksums compare the sorted rows.

Release: v0.4.

Decides: C-API-12, C-API-13, C-API-14, C-API-15, R-02 (export on demand, round-trip test).

<a id="archive-relay"></a>
## Archive relay

`serve` runs a read-only Nostr relay at `ws://host:7070/relay`: same port, same token, the root path stays with the web interface. It serves only `full` events.

| Message | Behaviour | Limit |
|---|---|---|
| `REQ` | each filter runs through the core with its own `limit`, then the results are merged as a distinct union, `created_at` DESC; then `EOSE`; then the live tail | `max_limit` 500, default 100; 20 subscriptions per connection |
| `CLOSE` | ends the subscription | — |
| `COUNT` | NIP-45 `{"count": n}`, always exact | the request budget |
| `NEG-OPEN` | NIP-77 on the filter set; the client asks for what it lacks with `REQ {ids}` | 1,000,000 records per session (start value, see the `Open:` line below); 2 sessions per connection, 16 per instance (start values) |
| `EVENT` | refused: `["OK", id, false, "blocked: read-only archive"]` | — |
| `AUTH` | needed outside loopback in `token` mode: a token in the `Authorization` header of the upgrade request, or NIP-42 with a pubkey listed in the tokens file | 8 connections per client address |

Conformance rules:

- Same subscription id: the new `REQ` replaces the old one; the old `EOSE` never reaches the new one.
- `limit: 0`: no history, `EOSE` at once, then the live tail.
- Replaceable and addressable kinds: only the current version (the `current` table).
- Events marked deleted (NIP-09) or expired (NIP-40) are not served. HTTP and SQL show them with marks.
- A filter whose kinds are all stored `lean` or `meta`: `CLOSED` with `"unsupported: not stored in full here"`, never a silent empty answer.
- A filter with no read path inside the budget: `CLOSED` with `"blocked: …"` and the fields to add.
- A slow client whose send buffer passes 1 MiB (start value): `CLOSED` with `"error: slow consumer"`. No unbounded buffer.
- The live tail reads the store at each acknowledged epoch (2 s), by insert epoch, not by `created_at`: backdated events that history finds are included. Only acknowledged rows go out, so no event leaves the relay before it is in the store.
- Prefixes are the NIP-01 ones: `blocked`, `rate-limited`, `invalid`, `restricted`, `auth-required`, `unsupported`, `error`.
- The NIP-11 document is generated from the effective limits, never written by hand.

```text
t      dir  message
0.000  →    ["REQ","old",{"authors":["74b5e5ee…9742"],"kinds":[1],"until":1704067200,"limit":3}]
0.031  ←    ["EVENT","old",{"id":"5e0b…","kind":1,"created_at":1703980811,…}]
0.032  ←    ["EOSE","old"]
0.410  →    ["COUNT","c1",{"kinds":[7],"#e":["9d2dc522…f06b"]}]
0.433  ←    ["COUNT","c1",{"count":409}]
1.020  →    ["NEG-OPEN","n1",{"kinds":[1],"since":1793491200,"until":1796083200},"6100…"]
1.044  ←    ["NEG-ERR","n1","blocked: 61228311 records, limit 1000000; narrow the filter"]
2.100  →    ["EVENT",{"id":"ffe0…","kind":1,…}]
2.101  ←    ["OK","ffe0…",false,"blocked: read-only archive"]
```

```json
{
  "name": "bigbrotr archive",
  "description": "Read-only archive of this BigBrotr install. Events are served unchanged and verifiable.",
  "software": "bigbrotr", "version": "0.7.0",
  "supported_nips": [1, 11, 42, 45, 50, 77],
  "limitation": { "max_message_length": 131072, "max_subscriptions": 20, "max_limit": 500,
                  "default_limit": 100, "auth_required": false, "restricted_writes": true }
}
```

Exit tests of v0.7: strfry syncs from the archive relay with NIP-77; the relay equals HTTP on 1,000 filters.

Open: the NIP-77 records cap per session, 1,000,000 records computed on demand (start value); cost and concurrency are not measured. It is measured before v0.7 and written here.

Release: v0.7.

Decides: C-API-16, C-API-17, C-API-18.

<a id="search"></a>
## Text search (NIP-50)

NIP-50 search arrives with a ClickHouse text index on `content`, on the `search` field of `/v1/events`, the archive relay and the web search page.

- Grammar: terms are joined by AND; `"…"` is a phrase; unknown `key:value` tokens are ignored; an empty query is refused.
- One declared, versioned analyzer for index and query (tokenizer, case folding, Unicode normalization), named in `/v1/meta`.
- Ranking: whole match, phrase match, number of distinct terms, then `created_at` DESC, then `id`. Top-K is computed over the full candidate set; a query whose candidate set is over the budget gets `422`. Search never re-ranks a recent prefix.
- Index states in `/v1/meta`: `disabled`, `building`, `ready`, `lagging`.
- Substring search over content stays available in SQL (recipe 10).

Open: the cost and speed of the text index at full size, and the cost of a substring scan (for example `nsec1`) with and without the index (a study before v0.7).

Release: v0.7.

Decides: the NIP-50 row of the archive relay; the search contract (audit proposal A4).

<a id="mcp"></a>
## MCP

An MCP server with typed tools on the core. An agent reads with the rules of the API: bounded results, a cursor, `as_of`. Two transports: Streamable HTTP at `/mcp` inside `serve`, and `bigbrotr mcp --stdio` for an agent on the same machine. MCP is outside the v0.5 freeze until its own release.

| Tool | Input | Output | Limit |
|---|---|---|---|
| `get_event` | id (hex or NIP-19) | event, level, sighting summary | content cut at 4 KB with `truncated` |
| `query_events` | NIP-01 filter, relay, cursor | page of events | 50 per call |
| `event_provenance` | id, cursor | relays, method, first seen, gone and back | 100 per call |
| `count_events` | filter | count, basis | the request budget |
| `get_relay` | URL | state, health, latest checks, NIP-11, history coverage | — |
| `find_relays` | scope, state, health, network, nip, software | page of relays | 50 per call |
| `get_author` | pubkey or npub | current profile, counts per kind, declared relays | — |
| `collection_status` | — | roles, lag, alerts | authenticated callers only |
| `sql` | one SELECT | rows (at most 1,000) and columns | as `reader`; stdio, or HTTP with a token; never anonymous |

Each response has one sentence for the model that says how much is missing ("Showing 3 of 27; more with cursor") and `structuredContent` that follows `outputSchema`. Tool descriptions state the data rules: "A relay not listed is unknown, not absent."

```json
{
  "name": "event_provenance",
  "title": "Which relays had an event, first seen when",
  "description": "Lists the relays that served or announced a Nostr event in this install, with the method (live, req, neg, import), the first time each relay was seen with it, and later gone/back checks. A relay not listed is unknown, not absent.",
  "annotations": { "readOnlyHint": true, "openWorldHint": false },
  "inputSchema": { "type": "object", "required": ["id"],
    "properties": { "id": { "type": "string" }, "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 25 },
                    "cursor": { "type": "string" } } },
  "outputSchema": { "type": "object", "required": ["id", "relays_total", "items", "next", "as_of_ms"] }
}
```

```text
$ bigbrotr mcp --stdio --check
mcp: stdio · 9 tools (sql enabled: local caller) · query core ok · clickhouse ok as reader
```

Open: support for `outputSchema` and `structuredContent` in the `rmcp` crate is not verified.

Release: v0.7.

Decides: C-API-19, C-API-20.

<a id="releases"></a>
## What arrives when

| Release | API and SQL |
|---|---|
| v0.3 | query core; read-only SQL (`reader`, `bb.*`, recipes, `bigbrotr sql`); `/v1/meta`, events, sightings with coverage, event list and query, count, relays, relay counts and sessions, coverage, status and config; OpenAPI; access modes `loopback` and `token` |
| v0.4 | checks, NIP-11 documents, health, relay counts by health and country, authors, statistics resources, deletion and expiry marks, current-state views; `public` mode with trusted proxies and per-address quotas; export files |
| v0.5 | `/v1`, the `bb.*` views and the export format freeze |
| v0.6 | resources of the analytics tables (propagation, availability) as they arrive ([statistics.md](statistics.md)) |
| v0.7 | archive relay, NIP-50 search, MCP; adapter conformance test |
| v0.8 | graph and ranking resources, designed in the v0.8 plan |

Release: v0.3 to v0.8, as in the table.

Decides: C-OUT-1, C-OUT-3 (rule: a resource ships with the data it shows), R-45.
