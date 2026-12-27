<a id="api"></a>
# HTTP API, read-only SQL and the protocol surfaces

This file specifies every way a program reads an installation: the documents that the CLI and the HTTP API share, the HTTP API, read-only SQL, the export files, and the later protocol surfaces (archive relay, NIP-50 search). It also says how an agent reads an installation through the official ClickHouse MCP server. The web interface is in [web.md](web.md). The command grammar of `bigbrotr sql`, `bigbrotr export` and the read commands is in [cli.md](cli.md). The `[serve]` keys are in [config.md](config.md). The threats and their tests are in [security.md](security.md).

Response bodies in this file are examples: the field names and the shape are the specification, the values are invented. Latencies marked `(measured)` come from the development disk (a virtual disk on SATA SSDs), full test corpus of 167.4 M events and 1.62 G sightings after the alias merge, with a writer at 300 k sightings/s and 20 k events/s.

Release: v0.2 to v0.10, as in [Releases](#releases).

<a id="surfaces"></a>
## Surfaces

| Surface | For whom | Goes through the query core | Release |
|---|---|---|---|
| Read commands of the CLI | everyone | `event`, `relay show`, `relay list`, `status`: the `bb.*` lookup views and the registry (v0.3); `author`, `coverage`, `stats`, `query`: yes (v0.4) | v0.3, v0.4 |
| Read-only SQL (`bigbrotr sql`, any ClickHouse client) | researchers, notebooks, BI tools, agents | no: the `bb.*` views | v0.3 base views; v0.4 statistics views and the reference "question → view" |
| HTTP API `/v1` | scripts, services, the web interface | yes | v0.6; settled at the tag `0.1.0`; frozen at v1.0 |
| Web interface | people who watch | yes | v0.6 ([web.md](web.md)) |
| Export files (Parquet, JSONL) | offline analysis, moving data | no: the same views in DuckDB form | v0.4 |
| Agents (MCP) | agents | no: the official ClickHouse MCP server as `reader` ([MCP](#mcp)) | documented from v0.4; own tools are a later row |
| Archive relay (NIP-01, NIP-11, NIP-45, NIP-77) | Nostr clients, strfry, other installations | yes | v0.9 |
| NIP-50 text search | API, relay, web | yes | v0.9 |

The first stage that installs (v0.3) is read with the CLI and SQL. The HTTP API and the web pages arrive together at v0.6, with `public` mode, so they are built once on a complete query core, are settled at the tag `0.1.0` and freeze at v1.0.

The project runs no instance. Every surface reads the user's own installation.

Release: as in the table.

<a id="query-core"></a>
## One query core

The CLI read commands, HTTP, the archive relay and the web interface translate a question into one type, `Filter`, of the `query` crate, and receive the document of the answer ([One document per object](#documents)). The adapters contain no queries: they translate and format. Each read path exists once, in the core. The core picks the read path, estimates the cost, applies the budget, and returns a page with the cursor, the plan name and the time of the data. SQL and export do not go through the core, but they read the same documented views.

```rust
// crates/query/src/lib.rs: the one input and the one output of every read surface
pub struct Filter {
    pub ids: Vec<EventId>,                    // hex, note1 or nevent1 at the edge; at most 1,000
    pub coordinates: Vec<Coordinate>,         // naddr1 or kind:pubkey:d at the edge; the current version
    pub authors: Vec<PubKey>,                 // hex, npub1 or nprofile1 at the edge; at most 1,000
    pub kinds: Vec<u16>,
    pub tags: BTreeMap<char, Vec<String>>,    // single-letter tags only, as NIP-01; at most 1,000 values and 128 KiB
    pub since: Option<u64>,                   // created_at, seconds, inclusive; a time value at the edge (#time-values);
                                              // `month` is its short form there and no field here
    pub until: Option<u64>,                   // created_at, seconds, inclusive
    pub relay: Option<RelayUrl>,              // extension: only events seen on this relay
    pub search: Option<String>,               // NIP-50, from v0.9
    pub sort: EventSort,                      // CreatedAt (newest first, default) or ArrivedMs (epoch number, oldest first)
    pub arrived_since: Option<u64>,           // with ArrivedMs: the instant where the walk starts, milliseconds (#arrival)
    pub arrived_until: Option<u64>,           // with ArrivedMs: the instant where it ends
    pub written: BTreeMap<Bound, String>,     // the bounds given as a span or `now`, as written, for the filter hash (#pagination)
    pub limit: u16,                           // default 100, at most 500
}
pub struct Budget { pub max_rows_to_read: u64, pub max_time: Duration } // memory: the profile of the user (#budget)
impl Query {
    pub async fn events(&self, f: &Filter, after: Option<&Cursor>, b: Budget) -> Result<EventsDoc, ReadError>; // bigbrotr.events/1
    pub async fn count(&self, f: &Filter, by: Option<GroupBy>, b: Budget) -> Result<CountDoc, ReadError>;      // bigbrotr.count/1
    pub async fn event_found(&self, input: &Input, at_ms: Option<i64>, b: Budget) -> Result<FoundEvent, ReadError>;
    // the two parts of bigbrotr.event/1, which a door reads side by side: SeenEvent::complete joins them
    pub async fn event_marked(&self, e: &FoundEvent) -> Result<EventDoc, ReadError>;
    pub async fn event_seen(&self, e: &FoundEvent, first: Option<(&[PresenceWord], u16)>) -> Result<SeenEvent, ReadError>;
    pub async fn event_relays(&self, e: &FoundEvent, at: Option<Time>, f: &EventRelayFilter, limit: u16,
                              after: Option<&str>) -> Result<EventRelaysDoc, ReadError>;                       // bigbrotr.event_relays/1
    pub async fn author(&self, pubkey: &PubKey, b: Budget) -> Result<AuthorDoc, ReadError>;                    // bigbrotr.author/1
    pub async fn coverage(&self, by: By, f: &CoverageFilter, limit: u16, after: Option<&str>,
                          b: Budget) -> Result<CoverageDoc, ReadError>;                                        // bigbrotr.coverage/1
    pub async fn resolve(&self, input: &str, b: Budget) -> Result<Target, ReadError>;                          // web.md#home
}
```

The values of one tag go to ClickHouse as one query parameter, a form field of at most 131,072 bytes (`http_max_field_value_size`, the default of the engine) once escaped: a tag whose values pass it gets `400 invalid-filter` naming the tag. A statement with parameters is a multipart form, and its own text is such a field too (measured on 26.8.59: "Field value too long" for 1,000 ids and 1,000 authors as literals).

The core applies the read rules on every surface: "index incomplete" instead of "not found" while a lookup table is incomplete ([Read paths](#read-paths)); deletion (NIP-09), vanish (NIP-62) and expiry (NIP-40) marks at read time; storage levels as `null` fields; the four presence words with their proofs ([Presence](#presence)); the denominator of every count that depends on what was asked ([Denominators](#denominators)). The crate boundary is in [code.md](code.md#interfaces).

The key reads that the CLI needs at v0.3 (one event, its sightings and its presence, one relay) are the `bb.*` lookup views of [data.md#views](data.md#views). The v0.3 commands call those views as `reader`; from v0.4 the core runs the same views for the same reads, by their text ([data.md#views](data.md#views)). So each key read is written once, in SQL, and the SQL user and the CLI see the same answer.

Exit tests: v0.6, every CLI read command and the HTTP request for the same resource return the same document ([One document per object](#documents)); v0.9, the archive relay returns the same events as HTTP on 1,000 filters (`crates/serve/tests/data/filters-1000.jsonl`).

Release: v0.3 (the lookup views behind `event` and `relay`); v0.4 (the core, the CLI reads); v0.6 (HTTP and web adapters); v0.9 (the relay adapter and its conformance test).

<a id="read-paths"></a>
## Read paths

A filter with `sort = arrived_ms`, `ids`, `coordinates` or `search` has one path, the first of these. Any other filter has a path for each of its fields that leads to events, and the core takes the cheapest. It estimates the rows to read (`EXPLAIN ESTIMATE`) before it runs. A page that its budget ends is short and has a `next`; a request that no part of a path fits gets a `422 query-too-broad` that says what to change. The core never starts a slow scan.

| The filter has | Path | Measured, p50 / p99 (clients) | Release |
|---|---|---|---|
| `ids` | `id_index` (8-byte id prefix, granules of 256 rows) → key of `events` | 5.5 / 10.3 ms (1); 83.7 / 183.5 ms (128) (measured) | v0.3 (`event`), v0.4 (core) |
| `coordinates` | key of `events` (kind, pubkey), then `d`; the current-state rules of [data.md#current-state](data.md#current-state), future rule included | latest kind 0 of one pubkey 1–4 ms warm, 36 ms cold (measured, test corpus) | v0.3 (`event`), v0.4 (core) |
| `search` | the text index of `events`, with the kinds, the authors, the tags and the dates of the filter beside it → key of `events` ([Text search](#search)). `sort=arrived_ms` with it is `400 invalid-filter` | (estimate) the rows of the granules with the words, and 1,024 rows a body in each part of its month | v0.9 |
| `authors` + `kinds` | key of `events` (kind, pubkey, created_at, id), its columns alone → `events` | (estimate) 10 to 50 ms | v0.4 |
| `authors` without `kinds` | `by_author` (pk8, created_at, kind, id8) → `events` | 4 to 7 ms single client, with bodies (measured); `author_kind` fallback 37 ms p50 (measured) | v0.4 |
| one single-letter tag (`#e`, `#p`, `#t`, …) | `tags` (name, value, created_at, …) → `events` | 4.1 / 17.6 ms (1); 39.3 / 126.1 ms (128) (measured) | v0.4 |
| `kinds` + time, no author, no tag (global feed) | `by_time` (kind, created_at, id8, pk4) → `events` | 2 to 3 ms for the latest 100 of kind 1 (measured) | v0.4 |
| only `since` / `until`, or no field | `by_time` on the `created_at` window alone, with no kind condition: the key skips the granules of each kind outside the window, so a statement reads about one granule (1,024 rows) of each kind in each part, plus the rows of the window → `events` | a window of 1 h: 308,480 rows estimated (2,284 in the window), 332,032 read, 26 ms, on one part of 20 M rows of 301 kinds; 3.09 M estimated on 20 parts (measured, synthetic); the estimate grows with the kinds times the parts, not with the window, so a shorter slice does not cut it, and a window over the budget is refused with "add kinds" | v0.4 |
| `sort = arrived_ms` | keyset walk by (epoch number, id) on the arrival locator `by_arrival` ([data.md#locators](data.md#locators)) → `events` ([Following new data](#arrival)) | pages of 100 with their bodies and marks: 248 / 592 ms (1), 8.0 / 10.3 s (128, of which 16 read at a time) (measured on a 64th of the test corpus, loaded host: [Following new data](#arrival), "Cost") | v0.4 |
| `relay` (extension) | `sightings` by created_at range with the relay predicate, its skip index `relay_set` | relay page (relay_day + relay_kind_month + last 20 events, 7 days): 6.1 / 13.5 ms (1), 89.1 / 187.6 ms (128) (measured) | v0.4 |

Rules:

- **The cheapest path.** A path reads one main table newest first, and each other condition goes to the first place that holds it:
  - a column of the main table: `events` has the authors, the kinds and the tags, `by_author` the kinds, `tags` and `by_time` the kinds and 4 bytes of the author, `sightings` the kinds;
  - a set: the rows of another locator in the same range, `(created_at, kind, pk4, id4) IN (SELECT …)`: a second tag on the path of `tags`, and the tags, else the authors, on the path of a relay. A set has at most 1,000,000 rows in one statement (the engine holds each in memory, about 270 bytes, measured on 26.8.73); a slice with more does not fit;
  - else the body, for a tag on another path, and `sightings`, for a relay on another path.

  The cost of a path in a range is the rows of its main table there, twice the rows of each set (3 M rows take 2.5 s as a set and 0.2 s as the main table, measured), and for a path that leaves a condition open 1,024 rows for the body of each event that it leads to, and 8,192 for its sightings. The bodies of a rare kind are neighbours in `events`, so a statement of them costs at most all the rows of the kinds of the filter there. All of it comes from estimates, which read nothing. An estimate counts whole granules, so the events of an open path with few rows are counted before the first slice, the path with the fewest rows first: together at most 131,072 rows, a sixteenth of the budget, and half of what the best path costs so far. A path that leads to no event shows that the range has none, and the page is empty with no other read. An estimate that the engine refuses is the largest cost, and of equal paths the first is taken.

  No path is the best before the walk knows how far its page goes: one costs a granule for each value of the filter however short its range, another the rows of the range. So the choice is made for each slice ("Slices"). A path in key order stops at the last row of its page, so it goes first: with the whole range when that costs at most twice the best path, else slice after slice while they cost no more together than the best path for the whole range. Each other slice is read by the path with the least cost in it, and as soon as a slice costs half of what the best path would take for all the rest, that path reads the rest. A page is the same by every path (test `walk::same_events_by_every_path`), so a walk changes its path between two slices, and its page is read for at most about twice the rows of the best path (test `plan::cheapest_path`). `plan` names the path of the first slice. A path with a locator that is being rebuilt is left out while another one is there. A count reads its whole range, so it takes one path ([Counts](#counts)).
- `id_index`, `tags`, `by_time` and `by_author` are written in the chain ([flow.md](flow.md)); `author_kind` by the job per insert day ([statistics.md](statistics.md)). A lookup table is incomplete while an insert day of it is marked, and while a rebuild of the whole table runs or has stopped before its end ([data.md#locators](data.md#locators)): then the core answers `503 index-incomplete` for a miss, never `404`, and for a list or a count that walks the table. The walk by arrival has the same rule for `by_arrival`, which has no marked days: while a rebuild of it runs or has stopped before its end, as after a restore, each of its pages is `503`, one that a budget would end too, so no client moves its cursor past a row that it did not get (test `incomplete::arrival_waits_for_its_rebuild`). The core looks at both signs in one function, before the read and, when a row is missing or a walk has ended, after it: a rebuild that began, ended or did both meanwhile also gives `503`. A read by id or address looks once at `id_index` when the index holds the event; the event document looks at `tags` too, before and after it counts its `references`.
- **Slices.** ClickHouse counts the rows of the ranges that a statement selects against `max_rows_to_read` before and while it reads, whatever its `LIMIT`, and under the same limit it refuses an `EXPLAIN ESTIMATE` of such a range of a plain `SELECT` or of one with `FINAL`, as the reads of the bodies are; with `DISTINCT`, as the rows of a path are read, it gives the estimate (measured on 26.8.59: the newest 101 rows of one kind of 3 M `by_time` rows, read in key order, read 704 to 4,800 rows; the engine counted 1.2 M to 3.0 M against `max_rows_to_read = 100000` and refused with code 158, sent with the statement and as `CONST` of a profile alike). So each path that reads newest first (`events_key`, `by_author`, `tags`, `by_time`, the window, `relay_sightings`) walks its `created_at` range in slices, newest first, and the core estimates each slice before it reads it:
  - **The first slice** is the hour before the start of the walk: the cursor, else `until`, else the time of the request. A start later than the request, or none, gives the hour before the request and everything after it, so an event dated after the request is on the first page. Such a slice counts as one hour in each rule below: for the limit of a slice, for the length of the next one, and when it is halved. A halving cuts only the time before the request, down to the second of the request, and keeps everything after it; when the events dated after the request alone do not fit, the request is refused, and an `until` at its own time leaves them out.
  - **The next slice.** A slice that is read to its end and leaves the page short is followed by the next one, 16 times as long as that slice was read, down to `since`: with no halving five slices reach back 8 years, six reach `created_at` 0. A slice estimated at 0 rows has no granule that can hold a row, so it is not read.
  - **The size.** A slice is halved at its older end, down to one second, until it fits two limits: the slices of a request together take at most three quarters of its budget, and a slice longer than one hour takes at most one quarter. So a quarter of the budget at least is left for the reads that follow a slice: `id_index`, the bodies, the sightings of a relay. An estimate that the engine refuses for its row limit does not fit.
  - **The whole range in one statement.** A path with no set whose key holds one value (one kind, one author, one tag value, one author with one kind) and `relay_sightings`, whose key starts with `created_at`, are read in key order, and the engine stops at the `LIMIT`. Such a request estimates its whole range first and reads it as one slice when it is at most a quarter of the budget. So a quiet author or tag value costs one statement, not five (measured, below). The key condition of one value is written with `=`: with `IN` of one value the engine reads and sorts the whole range.
  - **The rest of the range of a sorted read.** Every other read (the window, several kinds, authors or tag values, a path with a set) sorts every row of its slice, and every row of a long range can match. So it never takes its range whole for the one reason that the range fits the budget. But a statement over several key values costs about one granule of each part for each value, however short its slice. So beside each slice that fits with no halving, such a read also estimates the rest of its range, from the top of the slice down to `since`. When the rest costs at most twice the slice and fits the three quarters of the slices, the slice is the rest: each shorter slice costs half as much at least, so a walk of them would end its budget far from the end of the range. A slice that was halved has no such rest: a range that holds it fits no better. Several quiet values then cost one statement, and a range with many rows is never sorted whole: the rest reads at most twice the rows of the slice that the walk would read (measured, below).
  - **The slices of a search** are whole months, the partitions of `events`: the text index says which granules of a part hold a word, whatever their time, so a part of a month costs as much as the month. The month of the start comes first, with the share of a first slice; a halving goes down to one month. One statement gives up to 8,192 keys, because its cost does not grow with its `LIMIT`, and the walk reads the bodies of as many as the page lacks, then of 500 at a time ([Text search](#search)).
  - **More than one statement.** The walk decides a row when it has made every read that follows the rows of a batch for it: the `id_index` row on the path of a relay, the body, the sightings of the body for a `relay` condition on another path. When the conditions leave the page short, the walk goes on after the last row that it decided. In key order that is the same slice, counted once; a sorted read is a new slice of the same length, and pays its estimate again. So the first statement of a request takes the rows of its page and one more, and each next statement of a sorted read takes up to 500 rows (501 when the page still lacks them). In key order a statement costs only its rows, so each next one takes twice the rows of the one before it, up to 500: a page of 1 whose match is the 3,000th row takes 13 statements, not 1,500. So a request takes few statements for its range, and more only for the rows that its other conditions drop, one for each 500: the rows and the time of its budget end such a walk with a short page. After a cursor the first statement of a locator that holds a prefix of the id takes one row more, the row of the cursor again: only the bodies show which events of that prefix come after it. Before the walk makes a read for the rows of a batch, it estimates every read that follows them, on the rows themselves: the bodies, and for a `relay` condition on another path the sightings (`created_at` and the id prefix of a locator row begin the key of `sightings`). While these estimates do not fit together what is left, the walk keeps the first half of the batch, down to one row. So no body is read for a row that the cut drops. A cut ends at a whole group (one `created_at` and id prefix), and the next statement starts after it. One read cannot be estimated on the rows: on the path of a relay the key of a body needs the kind and the author that `id_index` gives. There the `id_index` read of the batch comes first, and it stays counted for the rows that a cut for the bodies drops. A small page with a rare match then takes as many statements as a large one, and a `relay` condition gets its page where the sightings of 500 rows do not fit (measured, below).
  - **A short page, and the refusal.** A request ends when its page is full, when its range is read, or when its budget ends: a slice of one second does not fit (`estimate` is that of the slice, none when the engine refused to estimate it), the reads that follow one row do not fit what is left, or the time is used. When its position has moved by then, the page has the events found so far, possibly none, and its `next` goes on after the last row that the walk decided, or at the end of the last slice that it read ([Pagination](#pagination)). So a rare match is reached by pages that each stay inside the budget, and a full page is short only for its budget: 500 bodies of 500 authors are about 0.42 M rows in each part of their month, measured; with a `relay` condition on another path each row costs also up to one granule of `sightings`, 8,192 rows, in each part of its month, so at 10 parts about 240 rows fill the budget of `reader_public` (estimate). A request whose position did not move gets `422 query-too-broad`: asked again, it does not move either. Test `walk::short_page_goes_on`. A filter with several key values meets it at a size that a client can count: each of its statements costs about one granule for each key value in each part, whatever the length of the slice, and after the first hour that cost must fit a quarter of the budget. At 20 parts that is about 30 tag values (a granule of `tags` holds 8,192 rows) or 240 authors (1,024 rows) for `reader_public`, and 10 times as many for `reader` (estimate). On `events_key` the key values are the pairs of author and kind: 500 authors with 2 kinds on the 10 parts of a month cost about 8.5 M rows a slice (estimate, 848 rows a key and part), so an anonymous request for them gets its newest hour or `422`. More kinds do not cut this cost, and a narrower `since` cuts it only below about one hour. So when the refused slice is one of a sorted read over several key values, `fix` names fewer values of that field (`fewer authors`, `fewer #e values`, `fewer kinds`) in place of the fields to add: the client asks for its values in several requests and merges the pages by (`created_at` DESC, id). The paths of `ids` and `addresses` look up every value before another field drops a row, so there `fix` names `fewer ids` or `fewer addresses`, and no field to add. With one value left to a list, only SQL is named.

  So the estimates of one request, added, never pass its budget, and each statement runs under the hard limits of its user ([Budget](#budget)). Measured on 4 M rows of three years in 8 parts, at a load of about 65 on 28 cores: the newest 100 of a tag value and of an author with about 100 events each, p50 at 16 clients, 92 and 98 ms with the whole range in one statement, 605 and 413 ms in 5 slices, 1,964 and 980 ms in 16 slices that double; the newest 101 of a kind of 2.8 M rows, 18,432 rows read with `kind = 1` and 2,802,688 with `kind IN (1)`; the newest 101 of every kind, 737,280 rows and 4 MiB for the last hour and 4,000,000 rows and 266 MiB for the whole range. The rest of the range, measured: 10 authors with 8 events each over three years, `by_author` in 8 parts of 40,960 rows, budget 340,000 (ten authors touch up to 80 granules, 81,920 rows, and a quarter must hold them): the hour costs 46,080 rows and each longer slice 73,728, as much as the whole range, so slices alone end in `422`, and the rest as the first slice gives the 80 events in one statement (73,728 rows, 123,167 with the bodies); with a tag that only the oldest of the 80 events holds, pages of 1, 5 and 20 give the event in two statements when the second takes up to 500 rows (about 199,000 rows read), and not in three of `limit` + 1 rows; the window on 60,000 rows of 3 kinds over 10 h still reads its hour (8,800 rows; the rest is 60,000). A `relay` condition, measured: 600 events of one author and one kind among 200,000 of one month, 301 of them on the relay, 8 sightings an event, 2 parts a table, budget 1,000,000: the sightings of 500 rows cost 1.29 M rows, so with a batch that is halved for its bodies only, pages of 1, 20 and 100 get no row; halved for the sightings too, they cost 715,776, 770,560 and 934,400 rows (27,648, 156,160 and 839,168 with statements of `limit` + 1 rows, which a rare match refuses); the arrival walk over 2,000 of these events in 4 epochs gives its 1,032 rows on the relay once, in order, in 35 requests for pages of 500, about 60 rows decided in each. Both estimates before a body is read, measured at 1/8 of the granules on 800,000 events of one month in 10, 20 and 30 parts, half of the rows on the relay: 4 tag values of 160 events each and 100 authors, pages of 20, 50 and 100, budgets of 1.25 M and 2.5 M rows (44 runs): statements of `limit` + 1 rows give 26 pages; batches of 500 whose bodies are read before their sightings are estimated give 22 and refuse 6 of the 26 (500 bodies cost 0.73 M rows at 30 parts, and most of them are read for rows that the cut then drops); with both estimates first the walk gives 33, refuses none of the 26, and each page equals the direct query. The arrival walk in one epoch of 1 M rows at 30 parts, budget 1.65 M: with the bodies read first, 12 of 25 cursors get `422` with no row decided, at every repeat (the slice and 500 bodies leave less than the 30,720 rows of the sightings of one row); with both estimates first each of the 25 requests decides 15 rows. A count has slices of its own ([Counts](#counts)). The arrival walk slices its epochs ([Following new data](#arrival)).
- **The bodies.** A path decides with prefixes, so the bodies of a batch are read by their keys, and `created_at` with the prefix of the id chooses the rows in `PREWHERE`, before the engine opens another column: these are columns of the key, the same in each version of a row. So the read finds every version of a body, takes the highest one itself (`LIMIT 1 BY` the key, by `ver`), and gives the rows of `FINAL` without its merge. The keys go in runs of 100 neighbours in the order of the table: the engine holds each key of a condition against each granule that it keeps. For 500 events that arrived together, on 3 M rows in 12 parts, the CPU time is 1.7 s, and 0.5 s for the estimate; with one condition and `FINAL` it was 3.8 s and 1.4 s (measured on 26.8). Measured on 1.2 M events of the test corpus: 101 bodies (60,984 rows of their granules) 28 MiB and 109 ms, with the same condition in `WHERE` 71 MiB and 161 ms; 11 versions of a follow list 15 MiB and 32 ms in place of 50 MiB and 60 ms (the fastest of 9 runs each).
- **The marks of the items** ([Event list](#res-events)) are read last, by the keys of `deletion` and `current`: the id, the author and the coordinate, which only the body holds. They are read for the items of the page alone, never for a row that a condition dropped or for the row that shows a next page. The other reads of a page leave a sixteenth of its budget for them (12.5 M rows for `reader`, 1.25 M for `reader_public`), and the marks can take all that is left. An item costs up to one granule (8,192 rows) in each part for each of its keys: its id and its author in `deletion`, and for a replaceable or addressable kind its coordinate in `deletion` and in `current`; so the sixteenth of `reader_public` holds about 150 kind 1 events of one author, or 38 profiles, on one part a table (estimate). They also leave an eighth of its time. When the marks of a page do not fit, it ends after the first half of its items, down to one, whose marks fit. A count reads no marks and keeps nothing for them.
- The latest events of a kind and the latest events of an author never read the record directly. Measured: the direct "latest 100 of a kind" on `events` slows the writer at 32 clients (chain p50 2.27 s against the 2 s epoch, writer at 180 k sightings/s); through `by_time` it reads 2 to 12 k rows instead of 5 to 54 M (measured).
- Daily and monthly active authors come from the small table `active_authors` (period → exact count, [statistics.md#author-day](statistics.md#author-day)), never from a count per request. Measured: `uniqExact` on `author_day` per request at 32 clients slows the writer to 210 k sightings/s.
- Every response carries `plan`: the name of the path (`id_index`, `address`, `events_key`, `by_author`, `tags`, `by_time`, `arrival`, `relay_sightings`, `search`, `kind_day`, `stored`, and the statistics and registry plans). `plan` is informative: its list grows, and a client must not branch on it.
- <a id="cost"></a>Beside `plan` stands `cost`, what this answer took: `rows`, the rows that ClickHouse read for it, all its statements together, and `ms`, the time of its reads. The rows are those that the quota counts ([Access](#access)). A request without a token on a `public` installation gets `null` for `rows`: in a walk by time or by arrival they count the rows that it does not get too ([The cost of a read](#restricted-cost)). The estimates of a read are in `ms` and read no row. `cost` is no fact of the answer, so the `etag` leaves it out. The CLI prints it with `-v`, and with `-vv` each statement with its own rows and time ([cli.md#output](cli.md#output)).

Release: v0.3 (the `ids` and `coordinates` paths behind `event`); v0.4 (every other path).

<a id="budget"></a>
## Budget per request

Every request through the core has a budget: rows to read, time, memory. The core compares the estimate with the budget before it runs; ClickHouse enforces the same values as hard limits (`max_rows_to_read`, `read_overflow_mode = 'throw'`, `max_execution_time`, `timeout_overflow_mode = 'throw'`, `max_memory_usage`). For an operator request the core sends the row and time settings with each statement (the profile `bb_reader` has `readonly = 2`, which allows it; the profiles of both users pin every overflow mode to `'throw'` with `CONST`, and a `CONST` setting accepts its own value); the row limit goes only with a statement that reads, because the engine refuses to plan an `EXPLAIN ESTIMATE` whose range is over it. Memory is the `max_memory_usage` of the profile `bb_reader`, a quarter of the ClickHouse part with `CONST` ([flow.md](flow.md#reader-limits)), and the core sends no memory setting: a statement of `reader` cannot change it (measured on 26.8.59: `max_memory_usage = 2000000000` as `reader` fails with code 452, `SETTING_CONSTRAINT_VIOLATION`). For an anonymous request the values are fixed in the profile `bb_public` with `CONST`, and `serve` sends no setting: the limit holds even when the estimate is wrong or skipped ([The reader users](#sql-limits)). A request over the budget gets `422 query-too-broad` with the estimate, the budget and the fields to add. The engine has one error code (241) for three limits of memory: a read over the memory of one query is too broad, and its answer is that `422`; over the memory of all the queries of its user, or of the server, the queries beside it count too, so the answer is a `503`: the same request can pass later ([cli.md#errors](cli.md#errors) gives the type of each refusal of the engine). The core never returns partial results that look complete: a page that its budget ended has a `next`, and a count is exact or refused.

| Caller | ClickHouse user | max_rows_to_read | max_time | max_memory | Queries at once | Queue in `serve` |
|---|---|---|---|---|---|---|
| operator: CLI reads of a resource, requests with a token | `reader` | 200 M rows (start value) | 10 s (start value) | a quarter of the ClickHouse part (the profile `bb_reader`) | 16 (start value) | 64 (start value) |
| operator: SQL (`bigbrotr sql`, any ClickHouse client) | `reader` | no limit | 600 s; a session may set up to 3,600 s | the same quarter | the same 16 | — |
| anonymous request in `public` mode | `reader_public` | 20 M rows (start value) | 5 s (start value) | 1 GB (start value), less on a small machine ([flow.md#reader-limits](flow.md#reader-limits)) | 8 (start value) | 64 (start value) |

The two users have separate query limits in ClickHouse and separate queues in `serve` ([The reader users](#sql-limits)). So anonymous traffic can fill only its own slots: an operator request, `bigbrotr event` and `bigbrotr sql` never wait behind it. `serve` has as many slots for a class of requests as places in ClickHouse ([deploy.md#places](deploy.md#places)): 2 to 8 for anonymous requests and 3 to 12 for those with a token, by the memory; the CLI and people read as `reader` too, in the places that `serve` leaves. A request sends one statement at a time in the slot that it holds; one that makes two reads side by side holds a second slot for them: a page ([web.md#event](web.md#event)), the document of an event ([Events](#res-event)), and a count with what stands beside it ([Counts](#counts)). A request that finds no slot waits in the queue of its class. One that finds the queue full, or whose statement ClickHouse refuses until its time budget ends, gets `503 busy` with `Retry-After`. A request of `serve` that has two reads to make runs them side by side, on a second slot, only while half of the slots of its class stay free after it, else one after the other. So at most a quarter of the slots are second ones, and an address with its 4 requests at once ([Access](#access)) holds at most 6 of 8 slots; where there are fewer, its other requests wait in the queue.

On top of the per-address quota of [Access](#access), `serve` counts the rows read by all anonymous requests together and refuses new anonymous requests with `429 rate-limited` above 2 G rows per minute (start value). So many client addresses (for example the 65,536 /64 networks of one IPv6 /48) cannot together take more than this share.

**A read of one resource has the budget and no estimate.** An event, the sightings of an event, a relay, the relay list, the checks and the sessions of a relay ([Events](#res-event), [Relays](#res-relays)), and the denominators of the counts of an answer ([Denominators](#denominators)) are lookups of the store, and the core asks for no estimate first. Nor does it for an author, whose reads go by the key of the author and by those of the relays of its list ([Author](#res-author)), for the coverage, whose tables follow the number of relays and of months, and whose `by=month` also reads `sessions` and `checks` from the first month of the page ([Coverage](#res-coverage)), and for the resolver of the universal box ([web.md#home](web.md#home)). The lookups of one event and of one relay read by a key. The relay list reads the registry, which is small, and of `checks` what its items show, so its size follows the number of relays and not the age of the record: the `open` and `read` rows of the last 30 days, and the `live` rows, the most of the table, only of the relays whose `health` hangs on them (an `active` relay whose other evidence is older than 3 times its interval outside a pause, [Conventions](#conventions), "Relay words"). ClickHouse counts these rows by whole months, so at most 61 days of them: 12.4 M rows at 1,800 `active` and 17,000 `dormant` relays, read in 0.6 s, inside the 20 M of an anonymous request; the `live` rows are a statement of their own, 10,000 rows for one relay and 4.4 M for all 1,800 (measured on 26.8.59, rows made at the pace of [census.md#costs](census.md#costs)). The values of the `collection` of a relay and of each item of the list ([Relays](#res-relays)) are statements of their own over the statistics tables, each one for every relay at once, before the page is sorted and cut: 30 days of `relay_day`, one month of `relay_kind_month` and of `seen_only_here` with the denominators of that month, and the closed `req` and `neg` sessions. For the document of a relay that collect does not read, none of them runs. The two tables have the relay first in their key, so a read of every relay costs at least one granule for each; with `index_granularity = 1024`, 3.0 M rows of `relay_day` and 2.7 M of `relay_kind_month` for 2,000 relays, 46 ms and 36 ms, where the default of 8,192 reads 17.3 M and 17.0 M, close to the 20 M of an anonymous request (measured on 26.8.73, made rows, 45 M and 20 M in the tables). The denominators of the last complete month read the days of `relay_day` from 3 months before it to its end, 6.8 M of the same 45 M rows (measured), so they too follow the number of relays and not the age of the record: whether a relay could have held events of the month comes from `relay_span`, and only a collected relay with no such event there is looked up in all its days ([statistics.md#coverage](statistics.md#coverage)). The relays that collect read are a statement before it, over the `open` and `read` rows of at most two months, those that the relay list reads too. The sessions are the one part that grows with the age of the record, a row for each session: 1 M in 96 ms. Each statement of a lookup in ClickHouse carries the row limit of the budget and the time that the request has left, in whole seconds rounded up (for an anonymous request its profile holds the limits), and a request with no time left sends no statement and gets no more of its answer. A statement ends with its client (`cancel_http_readonly_queries_on_client_close = 1`, sent for `reader`, in the profile of `reader_public`), so a request whose reader went away gives its slot back. A read over one of the two, or over the memory of one query, gets `422 query-too-broad` with the `budget` and no `estimate`, never a page that is cut short: a relay with more checks in its window than the budget reads is one. The time counts the wait of the query for a CPU slot too, so on a busy machine a read that fits can pass it. That is the same `422` and not `503 busy`: ClickHouse gives one error for both causes, and a `503` would invite the retry of a read that is slow by its shape.

SQL has no budget per request: the core sends no limit for the statement of `bigbrotr sql`, and the limits are the ones of the profile `bb_reader` ([The reader users](#sql-limits)). It sends two settings with the statement, and neither changes a limit. `wait_end_of_query = 1`: the server answers only after the query has ended, so a query that fails gives its error and no row ([#overflow](#overflow)); until then the server keeps the answer in a temporary file on its disk. `cancel_http_readonly_queries_on_client_close = 1`: a query whose client went away (Ctrl-C, a closed pipe) ends, and frees its slot of `reader`. Before the statement, `sql` sends one query of its own, `SELECT formatQueryOrNull('<the statement>')`, which reads no table: its answer says whether the statement chooses the form of its own answer, with a `FORMAT` clause or with a setting ([cli.md#sql](cli.md#sql)). That query carries `max_query_size`, set so that the statement fits as a literal; the statement itself runs under the `max_query_size` of the profile.

The temporary file holds the answer in the form that the client gets, compressed: the JSON text of the rows, or Parquet for `--out x.parquet` (its size was not measured). `max_result_bytes` does not bound the file: that limit counts the bytes of the result columns, and the text of a value can be many times its bytes in the column, by a ratio that depends on the type and has no upper bound. A `LowCardinality` column counts about one index byte for each row, and the text holds the whole string for each row. JSON writes one control byte as six (`\u0001`). Measured on 26.8.59 as `reader` with the two settings (the bytes of the file are `ExternalProcessingCompressedBytesTotal` of the query in `system.query_log`), a `LowCardinality` choice among 256 strings of 1,008 bytes: on 20,000 rows, 339,968 result bytes and a file of 20,984,700 bytes (61.7 times); on 200,000 rows, 1,499,136 result bytes and a file of 209,848,670 bytes (140 times). The ratio grows with the rows, towards the length of the string. Other answers, the text before compression and the file after it, each against the result bytes, on 20,000 rows of 1,000 bytes: one control byte repeated, 5.96 times and 0.02 times; random control bytes, 3.18 times and 1.46 times; random bytes, 0.92 times and 0.79 times; and on 2 M rows of a number and its text, 0.71 times and 0.30 times. So `max_result_bytes` and the 16 slots of `reader` give no bound of the ClickHouse disk that the answers hold: until the profile or the server caps temporary data, nothing but the free space of that disk bounds the file of a query. `sql` does not bound the file, because nothing that it can send does: `max_result_bytes` is `CONST`, and `max_temporary_data_on_disk_size_for_query` and `max_temporary_data_on_disk_size_for_user` at 1 MB, in the statement and as URL parameters, each let a file of 49.5 MB through (measured; the same value stops an external `GROUP BY` at 1.1 MB). The file is also no cost of `sql` alone: every HTTP client of `reader` gets it with the URL parameter `wait_end_of_query=1`. A cap on the temporary data of `reader` is a matter of its profile and of the server, not of one command: today the profile sets none, and the server setting `max_temporary_data_on_disk_size` is 0, no limit, on the engine of `compose.yaml`.

SQL is the path of a research scan, which is over the budget of a resource read by design. At full density (one month of 433 M events and 10 G sightings, measured): `bb.event` for one month, all kinds, 21.3 s; `bb.sighting` for one month, 254 s; one day of sightings with `FINAL`, 85 ms on one part and 2.5 s on 10 parts or more. A resource read that would scan that much gets `422 query-too-broad`; SQL and the export are the paths for it. `event --scan --since D` is the one read of the core under the limits of SQL (no row limit, 600 s, 4 GB): `created_at` is the third column of the key of `events`, so it reads whole months from the month of `D` on, and a row limit would refuse the one way to an event while `id_index` is rebuilt. A scan that one of these limits stops gets `422 query-too-broad` with no `budget`, and `fix` asks for a later `since`.

The budgets are tuned with the read-load and public-load tests ([code.md](code.md#load-test)).

Why a budget and not a timeout: a timeout spends the work and returns nothing; a budget refuses each statement before it starts, so a request reads at most its budget and never takes CPU from the writer ([Read paths](#read-paths), "Slices").

Release: v0.4 (operator values, core and CLI); v0.6 (`reader_public`, the queues, the anonymous values and the global cap).

<a id="conventions"></a>
## Conventions

| Topic | Rule |
|---|---|
| Ids | Output: lowercase hex, 64 characters (`sig`: 128). Input: hex, `note1…`, `nevent1…`, `npub1…`, `nprofile1…`, `naddr1…`, and a coordinate `kind:pubkey:d` (pubkey in hex). A 64-hex input on an event route is an event id; the web box resolves it as an event or an author ([web.md#home](web.md#home)). |
| Times | `created_at` in seconds, as signed: it is the author's number, any value up to 2^64 − 1 (`format: uint64` in the schema), so a client that verifies an id reads it with every digit. A time of this installation's clock is in milliseconds with the suffix `_ms` (`first_seen_ms`, `at_ms`, `as_of_ms`). A day is `YYYY-MM-DD` and a month `YYYY-MM`, in UTC. Every integer that BigBrotr computes is below 2^53. A time parameter takes a time value ([Time values](#time-values)). |
| Storage level | Field `level`: `full`, `lean`, `meta`. `lean`: `content` is `null`, `tags` and `sig` stay. `meta`: `content`, `tags` and `sig` are `null` (the two tags that the level keeps, [data.md#levels](data.md#levels), are no whole list of tags: `bb.event` shows them). The id and the signature were verified at admission on the full event in every case (`verified.at = "admission"`). Only a `full` event is a valid Nostr event. |
| Relay in a path | The scheme as the first segment, then the canonical URL after `://`; sub-resources after the reserved segment `-` ([Relay paths](#relay-path)). |
| Relay words | `state`: who is contacted (`active`, `dormant`, `alias`, `blocked`), with `state_reason`. `health`: how the last rounds went, from this installation, only inside `active` (`up`, `down`, `unknown`): the word of the census at the time of the read, by the one rule of [census.md#health-word](census.md#health-word). `unknown`: no check of the relay is current. `null`, with `not_measured` in `missing`: this installation does not measure the relay (the census is off, or the relay is outside `[collect] relays`); no value of the filter `health` finds it, and a count by `health` has it under `null`. Beside `unknown` the surfaces print `last_check_ms`, the newest census check that ran ([Relays](#res-relays)). `down` reads "unreachable from this installation". Refusals follow one rule: "waiting (rate limit)" before 7 days, "refuses this installation" after, with the health `unknown` ([census.md#refusals](census.md#refusals)). Candidates are not relays: they are a separate queue. |
| Evidence words | Every surface names the method of a sighting `live`, `req`, `neg` or `import`. The column of `sightings` has the same name, `method`. Its reserved values `live_auth`, `req_auth`, `neg_auth` (used only with AUTH on, [data.md#sightings](data.md#sightings)) appear on surfaces as the base method plus `"access": "auth"`. A sighting from an import carries `import_id`, the number of its import run; `import_id` is `null` for a sighting of this installation (the raw table keeps the storage key `src`, with `0`). The thing itself is a "sighting", its time "first seen". |
| Presence words | `served`, `announced`, `absent`, `unknown`, the four answers of [data.md#presence](data.md#presence), at the instant `at` (default: W, the time up to which what live received is stored; before collect gave a W, the time of the request). Every `absent` has its proof and its `absent_as_of_ms`; every `unknown` has its reason. "seen" is only a heading in CLI and web text, never a field ([Presence](#presence)). |
| Filter words | One vocabulary on the CLI, the API and the web forms, the words of NIP-01 and of the configuration: `since`, `until`, `limit`, and `month` as the short form of `since` and `until` over one month, on every resource that takes a time. Each takes a time value ([Time values](#time-values)), read on the axis of the resource: `created_at` on `/v1/events`, `/v1/events/count` and the coverage; the axis of the question on a statistic; this installation's clock on the checks and sessions of a relay. `until` includes its end. The CLI flags are the same words (`--since`, `--until`, `--limit`, `--month`, [cli.md#grammar](cli.md#grammar)). |
| Denominators | A count that depends on what was asked carries what it was counted among ([Denominators](#denominators)). |
| Delay | `delay_ms` = first seen minus `created_at`, only for `live` sightings. For `req`, `neg` and `import` it is `null`: the time says when BigBrotr asked, not when a client sent the event. `created_at` has whole seconds and client clocks differ by seconds, so the CLI and web print a delay under 2 s as "< 2 s"; the documents keep the value. |
| Unknown is not zero | Three forms, one meaning each. `null`: no value. None exists (`alias_of`, `next`, `import_id` of a sighting of this installation), or it is not known; a value that was not measured is `null`, never `0`, and when the cause is known `missing` names it. An absent key: the field does not belong to this answer, and the schema marks it optional (`arrived_ms` on a page by `created_at`, `behind_ms` there and on the last page of a walk, `disk_bytes` of `stats events` with `period=day`, `matching_at_most` on a page of a filter with no text search, or where the page did not read it, `relays` of an item of the event list without `with=relays`, `not_found` and `restricted` on a page of a filter with neither `ids` nor `coordinates`, `request_id` on the CLI, the fields of another problem type, `reason` and `reason_text` after an `ok`, a key of the `limitation` and of an entry of the `retention` of a relay that its NIP-11 document does not state, `alias` of a sighting that came by the relay's own URL, `complete_to` and `cut` of a count that no statistics table gave, `by` and `items` of a count with no groups, `kind`, `name`, `nip` and `family` of an item of `stats.events` and of `stats.author_volume` whose `by` does not ask for it, `rank_state` beside a rank, `compared`, `change` and `coverage_changed` of an item, `compare` in the `params` and `coverage` of `stats.deletions` of a statistic without `compare`, `network` in the `params` of an answer about every network). Every other key of a shape is always there, also when it is `null`, and the schema lists it as required. `0`: a count, never a sign for "none" or "unknown". |
| Names | One name for one thing on every surface. [README.md#vocabulary](README.md#vocabulary) owns the terms, the rules of a name and the closed lists; [The names that change with their issue](#names) lists what a built document still prints in an earlier form. |
| Enumerations | A value of a closed list is a snake_case token (`not_asked`, `refused_auth`, `not_recorded`); the reasons of a check and of a state keep the hyphen of the NIP-01 prefixes that they copy (`rate-limited`, `down-7d`). A list has one spelling. A sentence is never a value. The text printers write `_` as a space. The schema of each list says whether a release may add a value (`open`); a client accepts a value that it does not know. |
| Shares, ranges, spans | A part of a counted whole is `*_share`, 0 to 1: the quotient, which only a text or a page rounds. A percentile is `p50` or `p95`, with the unit last (`open_p50_ms`). `from_*` and `to_*` are a half-open range; `*_min` and `*_max` include both ends. A span that ends now is `last` (`"last": "7d"`); a `window` is a range on the `created_at` axis. |
| Missing words | Every document that can hold a missing value has the field `missing`: an object from the path of each `null` field that is missing for a known cause to one token of a closed list: `not_recorded` (provenance off), `not_collected` (the kind is `skip`, the relay is outside the collected set, or the installation runs only the census), `not_audited` (no `ok` audit covers it), `not_tested` (the write probe is off, or it has not come to the relay yet), `not_measured` (the census or the job that measures it is off, the census has not come to it, or an input kind is stored at `meta`, which does not keep the tags it needs), `not_yet` (the daily job counts it and has not closed the day of it: the first number is there at 00:30 UTC after the first whole day, and the mark of an item that arrived since comes with the next one), `not_kept_per_insert_day` (an `as_of` before the current cut asks for a part whose table keeps only its last state, [Citing a number](#cut)), `over_budget` (a part that does not fit the budget of the request: `references` of the event document, `coverage` of a count, `months` of the author document, `overlap` of `stats.relay`, `reach` of the relay document), `not_read` (the engine that holds it did not give it in the time that a screen waits: `sightings` of `bigbrotr.status/1`), `restricted_kind` (every kind of the filter needs a token here, [Access modes](#without-a-token)), `not_scanned` (`event --scan` found the event, and it reads the body only). Example: `"missing": {"sightings": "not_recorded", "presence": "not_recorded"}`. An empty object when nothing is missing. The CLI and web text print the label of the token, which is the token with a space for each `_` but for `not_measured` ("not measured by this installation"), `not_yet` ("not yet: after the next closed day"), `not_read` ("unknown: ClickHouse did not give it") and `not_scanned` ("not read: a scan gives the event only"), and never work the case out again ([web.md#states](web.md#states)). |
| Content types | `application/json`; errors `application/problem+json`; the relay NIP-11 document `application/nostr+json`; the relay list as CSV `text/csv; charset=utf-8`; HTML `text/html; charset=utf-8`. |
| Headers | Every answer: `x-request-id` (also in the logs and in the error body), `x-content-type-options: nosniff`, `vary: authorization, cookie, accept-encoding, origin` (one URL has a body for each class of caller, which differ only for a relay with `secret_path` and in the `limits` of `/v1/meta`, the headers of another origin, and two encodings), and every answer of the API `x-bigbrotr-as-of-ms` (with no read of the record, the time of the request; a statistic has no such header, [Citing a number](#cut)). Every resource: `etag`, weak (`W/"…"`), the BLAKE3 of the body that this caller gets, without its volatile keys (`as_of_ms`; for a statistic `complete_to` and `rebuilding`); a request with a matching `if-none-match` gets `304`. A request with a token: `cache-control: private, no-cache`, so a browser keeps the answer and asks again with its `etag` (with `no-store` it would never send `if-none-match`); an operator resource and every problem: `cache-control: no-store`, so no proxy hands the `429` of one address to everyone. An anonymous `200` in `public` mode: `cache-control: public, max-age=60`, so the reverse proxy can cache it. No answer is cached longer: also a statistic at a cut can change, with a reload of the relay map or a removed import ([Citing a number](#cut)). `HEAD` answers on every `GET` route with the headers of the `GET` and no body. `serve` compresses a body of 1 KiB or more with `zstd` when `accept-encoding` names it, so the answer is small also with no proxy in front; any other client gets the plain body, which a reverse proxy can compress. One encoder, the one that the binary has for the backups ([code.md#dependencies](code.md#dependencies)). An answer to a token that a quota counts, and every `429`, carries the RateLimit headers ([Access modes](#access)); an anonymous `200` does not, because a shared cache would hand the numbers of one reader to another. |

Release: v0.3 (the words and the input forms on the CLI); v0.4 (`not_kept_per_insert_day`, `over_budget`, the three forms of "no value" in every schema); v0.6 (headers).

<a id="time-values"></a>
### Time values

Every time parameter of the API, and every time flag of a read command of the CLI (`event`, `query`, `author`, `coverage`, `stats`, `relay list`, `relay show`), takes one of these forms, and no other:

| Form | Example | Read as |
|---|---|---|
| Unix seconds | `1795874591` | that second, as in NIP-01. An integer is always seconds: a `*_ms` value of a document is divided by 1,000 before it is sent |
| a day | `2026-11-28` | UTC: its first instant as a start (`since`, `at`, `arrived_since`), its last as an end (`until`, `arrived_until`) |
| a month | `2026-11` | UTC: its first instant or its last, by the same rule |
| an instant | `2026-11-28T14:03:11Z` | RFC 3339 with `Z`. On an axis in milliseconds it may have a fraction of up to 3 digits (`14:03:11.250Z`); on `created_at`, which has whole seconds, a fraction is refused |
| a span back from now | `24h`, `30d`, `30 days` | a whole number and `h`, `hours`, `d` or `days`, with or without a space |
| now | `now` | the time of the request; for `arrived_since` the end of the data ([Following new data](#arrival)) |

- **Nothing before 1970.** No event and no check has such a time, so a day, a month or an instant before 1970-01-01 is `400 invalid-filter`, and a span that reaches farther back starts there.
- **Both ends are included**, as in NIP-01. So `since=2026-11-01&until=2026-11-30` is the whole month, and `month=2026-11` is its short form on every resource that takes `since` and `until`; `month` beside `since` or `until` is refused. `since` after `until` is `400 invalid-filter`.
- **The axis is that of the resource:** `created_at`, in seconds, on the event list, the count and the coverage; the axis of the question on a statistic (`created_at` for most, the insert day, the time of the request to a relay or the census day where the statistics index says so, [The statistics index](#res-stats-index)); this installation's clock, in milliseconds, on the checks and the sessions of a relay, on `at`, on `arrived_since` and on `arrived_until`. On an axis in milliseconds a second, a day and a month as an end include their last millisecond (`.999`).
- **A statistics or coverage resource takes a day or a month only:** its axis has no finer grain, and another form there is `400 invalid-filter`. A period after `cut.as_of` is not in `items`; the period that holds the cut is there with the days that are complete ([Citing a number](#cut)).
- **In a JSON filter** (`POST /v1/events/query`, `bigbrotr query '<filter>'`) a time is a JSON number (seconds, as in NIP-01) or a string in one of the forms.
- **The other commands.** `export`, `refetch` and `relay discover` take the same forms. The rest keep those of [cli.md#grammar](cli.md#grammar), which are no times of a read: `--since all` and `--since none` of `init`, and `--before`. A read command refuses them.

One parser reads the forms for the API and for the read commands (`core::time`), so the two cannot differ. Test `time_values_one_grammar`: each form, on each parameter that takes it, as a CLI flag and in a filter, gives the same instant; `until=2026-11-30` includes an event of the last second of that day and not one of the next second, and a check at `23:59:59.999` of that day; a statistic takes the day and the month and refuses each other form; an integer after the year 3000 (a value in milliseconds) in `at`, `arrived_since` and `arrived_until`, and in `since` and `until` of the checks and the sessions of a relay, is refused with the hint "an integer is seconds"; in `since` and `until` of the event list every integer is taken, because an author can sign any number.

Release: v0.4 (the parser, the filter of the query core, the time flags of the read commands); v0.6 (HTTP).

<a id="relay-path"></a>
### Relay paths

A relay URL has a path, and the path comes from strangers: `wss://example.com/checks` is a relay, and so is `wss://example.com`. A sub-resource therefore never follows the relay URL directly. It follows the reserved segment `-`, as GitLab routes do:

```text
/v1/relays/wss/relay.primal.net                         the relay wss://relay.primal.net
/v1/relays/wss/relay.primal.net/-/checks                its checks
/v1/relays/wss/example.com/checks                       the relay wss://example.com/checks
/v1/relays/wss/example.com/checks/-/sessions            the sessions of that relay
/v1/relays/ws/abc….onion                                a Tor relay
/v1/relays/wss/example.com:4443/nostr/-/nip11/1f0c…     one NIP-11 version of wss://example.com:4443/nostr
/v1/relays/ws/%5B2606:4700:4700::1111%5D:7777/-/sessions an IPv6 literal host
/v1/relays/wss/example.com/%2D/x                        the relay wss://example.com/-/x
/v1/relays/wss/example.com/%252D                        the relay wss://example.com/%2D
```

Rules:

- The relay part is the canonical URL after `scheme://`, byte for byte ([census.md#url-rules](census.md#url-rules): already lower case, percent-encoded, no query, no fragment), with four substitutions, in this order: every `%` → `%25`; then `[` → `%5B` and `]` → `%5D` in an IPv6 host; then a path segment that is exactly `-` → `%2D`. After the first step no `%` of the URL itself is followed by `5B`, `5D` or `2D`, so the other three are never ambiguous.
- <a id="relay-references"></a>**One reader of a relay.** Whoever names a relay writes its URL (`wss://nos.lol`), its host with an optional port and path (`nos.lol`, read as `wss://`), its URL percent-encoded (`wss%3A%2F%2Fnos.lol`, what a client made from `openapi.json` sends) or the path form (`wss/nos.lol`). The path of a route, each parameter `relay`, a filter, the box of the web pages and every command read all four with one function (`url::reference`), and the answer has the canonical URL. Test `relay::one_reader`.
- The router works on the raw path, before any percent-decoding. It splits at the first segment that is exactly `-`, and in the part before it undoes the substitutions in the reverse order: a segment that is exactly `%2D` → `-`, `%5B` → `[`, `%5D` → `]`, and last `%25` → `%`. It looks the result up as a canonical URL. Every other byte stays as it is.
- Links in documents (`links.self`, `links.checks`) are written by the same function, so a client never builds a relay path by hand.
- The web pages use the same form (`/relays/wss/example.com/checks`); their sub-views are query parameters, not path segments ([web.md#pages](web.md#pages)).

Test `relay_path_vs_subresource`: six relays `wss://example.com`, `wss://example.com/checks`, `wss://example.com/-/checks`, `wss://example.com/%2D`, `wss://example.com/%5B` and `ws://[2606:4700:4700::1111]:7777/nostr` (a public IPv6 literal: URL rule R10 refuses the documentation block) are registered; every one of them and each of their sub-resources resolves to its own document, and the links in each document lead back to it.

Release: v0.6 (the routes); the path form is fixed from that release, so the web URLs that users bookmark never change.

<a id="presence"></a>
### Presence

Every surface that says whether a relay had an event uses the four words of [data.md#presence](data.md#presence), at an instant `at`. The default `at` is `as_of`, or the time of the request before collect gave a W ([Conventions](#conventions)); the parameter `at` (a time value, [Time values](#time-values)) asks for an earlier instant, and the CLI flag `bigbrotr event <id> --at <time>` does the same ([cli.md#event](cli.md#event)).

| Word | On the surface | Proof that comes with it |
|---|---|---|
| `served` | the relay sent the event (`live`, `req` or `import`), and no removal of it there is in force | the sighting: method, first seen, session |
| `announced` | the relay listed the id in a NIP-77 set and never sent it | the `neg` sighting and its session |
| `absent` | a closed history session covered the event's time and did not find it, or a later audit found it gone | `absent_as_of_ms` (the end of the proving session) and `proof.session` (the session: method, access, window, status, end) or `proof.transition` (the `gone` row, its session and its removal `cause`) or `proof.retention` (the horizon, cause `retention`) |
| `unknown` | anything else | `reason`, one of five: `not_asked` (no closed history session covers that time), `refused` (the sessions over that time ended `refused_auth`, `refused_size` or `refused_age`), `not_provable` (a session exists but cannot prove absence: a skipped kind, a saturated second, an `inconsistent` session), `restricted_kind` (the kind is in the `restricted` set of [collect.md#restricted](collect.md#restricted): relays serve it only to a party of the event, and the installation's keys are never one, so no session, anonymous or authenticated, proves its absence), `removed` (the window was removed by `prune` or `keep`, [data.md#presence](data.md#presence)) |

A relay that removed an event (a `gone` transition or a retention horizon) is `absent` while the removal is in force, and `served` before it and after the return ([data.md#presence](data.md#presence)). Counts of presence words always add up to the collected relays at `at`. A summary of presence (the event document, the page of its relays) carries more counts: `gone`, the relays among `absent` whose proof is a removal after they served the event (`null` before v0.5: no audit, no removal proof); `gone_by_cause`, the split of `gone` by removal cause ([statistics.md#removal-causes](statistics.md#removal-causes), computed at read time), which adds up to `gone`; and `unknown_by_reason`, the split of `unknown` by the five reasons, which adds up to `unknown`. A session proves absence at its end, so one relay prints "absent as of D" (`absent_as_of_ms`) and a summary prints "absent at the last check on N". The CLI and web text may group `served` and `announced` under the heading "seen on N", and must then split them ("seen on 26: served 24, announced 2"). They print `unknown` with its split ("unknown 252: not asked 230 · refused 14 · cannot be proved 8"), never "not asked" for the whole of it.

Test `presence_words_match_bb_presence`: for 1,000 (event, relay, instant) triples of a test database with sightings, closed sessions of every status, kinds of the `restricted` set and `gone`/`back` transitions, the event document, the page of its relays and `bb.presence` give the same word, the same reason, the same `absent_as_of` and the same removal cause.

Release: v0.3 (`served`, `announced`, `absent` from sessions with `absent_as_of_ms`, `unknown` with its five reasons); v0.5 (`absent` from transitions and retention, `gone` and `gone_by_cause`, with the audit).

<a id="denominators"></a>
### Denominators

A count of what BigBrotr saw depends on what it asked. Such a count always comes with its denominator, in the same document. The two coverage numbers have one definition each, owned by [statistics.md#coverage](statistics.md#coverage): `relays_collected(M)`, the canonical relays that collect read at any time from the start of month M to the cut (a `sessions` row, or a `checks` row of collect); `relays_covered(M, K)`, those of them whose `coverage_month` row covers at least 90% of the month's window for kind K, with K not skipped; for a number that has no kind, K is every kind that history asks for. So `relays_covered ≤ relays_collected` always.

| Number | Denominator | Fields |
|---|---|---|
| presence of one event | the collected relays at `at` | the four counts add up to `relays` |
| relays seen holding an event at any time, held at last audit, distinct content groups | per month and kind | `relays_covered`, `relays_collected`, `weighted_share`, `low_coverage` |
| "on no other relay" for a relay | per month, the kind-less form | `relays_covered`, `relays_collected`, `weighted_share`, `low_coverage` |
| events per day or month, active authors, new authors | per month, the kind-less form: a month in which many relays refused history has fewer events and fewer authors | `coverage[] {month, relays_covered, relays_collected, weighted_share, low_coverage}` |
| copies a relay removed, by cause | the ids that the audit compared on that relay in that month, one pass per window; "not audited" when there is none | `audited` |
| an author's events on a declared relay | the author's events of the last 90 days that the relay was expected to hold: declared at their `created_at`, arrived while provenance was on, removed by no prune, proved by a session of the relay, above its retention horizon, kind not restricted | `seen`, `expected`; `share` is `null` with a `reason` when `expected` is 0 |
| the arrival delay of copies on a relay | the copies of authors that declare the relay, with a live arrival on it | the `events` of each bucket |

<a id="published-standing"></a>**Published or standing.** A request to delete, a newer version and an expiration change what an event means now, not that it was published. So a count of events answers one of two questions, and says which:

| Word | What it counts | Where |
|---|---|---|
| published | every event that this installation observed, also when it was later replaced, deleted, vanished or expired | every count of volume and activity: [Counting](#counts), the counts of an author, a relay and a kind, and every statistics question but those of the next two rows |
| standing | the current versions with no deletion, vanish or expiration mark at the time of the read | a profile, a follow list, a relay list and each number built on them; `stats.selective_absence` |
| no events | the question counts something else | `stats.spot_checks` (answers), `stats.relay_reach` (time) |

The `meaning` of a statistics document holds the word (test `stats::meaning_names_published_or_standing`). No number subtracts marked events in silence: an author has the published count and, beside it, how many of these events carry each mark ([Author](#res-author)).

When `relays_covered / relays_collected` or `weighted_share` (the same ratio weighted by the relays' events in the 3 months before) is below `low_coverage_ratio` (0.8, start value, the one constant of [statistics.md#coverage](statistics.md#coverage)), the document sets `"low_coverage": true` and every text and page prints "low coverage" next to the number. The rule is month-wide, never per relay. The number is never hidden and never replaced by zero. The four values are those at the cut of the answer. They come from `coverage_month` and `relay_day`, whose steps do not wait for each other; while one of the two is behind that cut, they are those of the last insert day that both have closed, never the relays of one day over the coverage or the events of another. The core reads the denominators of all the counts of an answer together, inside what is left of its budget, and with them comes the insert day that they are of. The weights are the most of the cost, because they read `relay_day` for 3 months more. So a statistics answer over many months whose weights do not fit the rows of the budget, or half of the time that is left of it, keeps the relays of every month and has `weighted_share` `null`, with `coverage.weighted_share` in `missing` (`over_budget`; `seen_on_no_other.weighted_share` for one relay): there the relay ratio alone decides `low_coverage`. A visitor who asks for the whole past of a large installation gets it so; fewer months have the weights. A count of a month that history does not ask for has none of them. Neither has a count of a month that begins after that day, or any count while `relay_day` has closed no day: its denominators are not known yet, which is another answer than "not asked". The coverage source is `coverage_month` and `coverage_span`.

Release: v0.3 (presence of one event); v0.4 (replication, seen on no other relay, events, active authors, the outbox check, the coverage tables); v0.5 (removals, the arrival delay of copies).

<a id="cut"></a>
### Citing a number: the cut and `as_of`

A statistic changes as late rows arrive. That is correct, and a researcher must still be able to cite one value and let others get it again. So every statistics document carries its cut:

```json
"cut": { "as_of": "2026-12-09", "source": { "name": "observatory", "npub": "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj" }, "canon": 14, "canon_removed": null, "imports": [1], "config_hash": "e67d23e7820c", "schema": 8, "software": "0.4.0" },
"cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · replication 2026-11, kinds 1 · as of insert day 2026-12-09 · map 14 · imports 1 · config e67d23e7820c · schema 8 · relays covered 1,301 of 1,482 · bigbrotr stats replication --month 2026-11 --kinds 1 --as-of 2026-12-09"
```

- `cut.as_of` is the last insert day included: the last day that is closed and whose statistics job has ended, never the current day. A request with `as_of=<insert day>` gets the rows as they were with that day as the last one included.
- **A month of the monthly job has the day of its own run.** `overlap`, `replication_month` and `seen_only_here` count each month at once, and again only when it changed enough ([statistics.md#monthly-hold](statistics.md#monthly-hold)), so the months of one answer can be of different insert days. Every item of `overlap` and `replication`, and every item of `seen_on_no_other` and `overlap` of `relays/{relay}`, has `as_of`: the last insert day in its numbers (in `replication` with `count_by=seen_at_any_time` that of the cut). For `overlap`, and for `replication` with another `count_by`, `cut.as_of` is the newest day of the recorded months of the filter; when their first and last day differ, `cite` says both: their days are `as of insert days 2026-11-08 to 2026-12-09`. With no month in the table it is the last insert day of the job.
- **Where `as_of` is exact.** The per-period tables keep `ins` in their key: `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `delay_first`, `relay_lag`, `author_relay`, `relay_removal_month`, `facet_month`, `relay_first`, `restricted_served`, `arrival_spread`, `id_checks`, `zap_month`, `zap_signer_month`, `author_counts` (the roll-up list of [statistics.md#roll-up](statistics.md#roll-up)), and `seen_day`, `facet_day` and `cited_day`, which are never rolled up. For them the answer is exact for every insert day of the insert months that are not rolled up (at least the last 90 days) and for the last day of each rolled-up insert month, also after a rebuild ([statistics.md#reads](statistics.md#reads)). Another `as_of` gets `422 cut-not-kept` naming the days that can be asked. The denominators at an earlier cut (replication and the `coverage` of `events`) are computed again from `sessions` with `ended` before the cut, because sessions are never pruned ([statistics.md#coverage](statistics.md#coverage)).
- **Where it is not.** `active_authors`, `overlap`, `seen_only_here`, `replication_month`, `holder_month`, `author_volume_month`, `author_cohort`, `author_dist`, `relay_list_stats`, `relay_census_day`, `relay_span`, `deletion`, `current`, the coverage tables, the month tables of v0.8 (`deletion_compliance`, `no_holder_left`, `selective_absence`, `selective_absence_author`), `relay_reach` (one row per relay and day, no insert day) and `rank` keep only their last state. A request to `/v1/stats/authors`, `/v1/stats/author-volume`, `/v1/stats/overlap`, `/v1/stats/deletion-compliance`, `/v1/stats/no-holder-left`, `/v1/stats/selective-absence`, `/v1/stats/relay-reach` or `/v1/rank`, or to `/v1/stats/replication` with `count_by` other than `seen_at_any_time`, with `as_of` gets `422 cut-not-kept`. The problem links what can answer instead: for `authors` and `overlap`, the SQL recipe that gives the number at a cut from the record ([Recipes](#sql-recipes), recipes 12 and 13); for every other resource of this list, which has no such recipe, its block of the page "How it is counted" (for example `/docs/methods#deletion-compliance`, [Resources](#resources)), so the problem never points to a recipe that answers another question. In the document of `relays/{relay}`, the parts that read such a table (`since`, `overlap`, `seen_on_no_other`, and from v0.10 `reach`) are `null` in an answer whose `as_of` is before the `as_of` of the current cut (the cut of the same request without `as_of`), and `missing` names each of them with the word `not_kept_per_insert_day` ([Missing words](#conventions)): `"missing": {"seen_on_no_other": "not_kept_per_insert_day", "overlap": "not_kept_per_insert_day"}`. An `as_of` equal to that of the current cut gives them as they are now, as no later state exists; while the table of such a part has already closed the day after that cut, which waits for another table of the answer, the part is `null` with the same word. So the command of their `cite`, which carries `--as-of <as_of>`, gives the same answer while no later insert day is complete; after one, it gives the same per-period parts, and these parts `null` with the word. The parts from per-period tables are exact for every `as_of`.
- `canon` is the version of the relay map the tables were built with ([data.md#canonical](data.md#canonical)); for `relay-reach`, whose table holds addresses, it is the newest version. `canon_removed` is the map version of the rows of removed months that a rebuild carried over ([statistics.md#rebuild](statistics.md#rebuild)), `null` when no table of the answer that counts relays has one; 0 is a version, the map before the first alias decision. `imports` lists the import runs (`imports.id`, the `import_id` values) whose rows are in the counts ([data.md#import](data.md#import)). A map reload or a removed import changes the cut, so the same `as_of` with another cut is a different number, and `cite` says so.
- **One `cite` format**, defined here: `<source> · bigbrotr <version> · <question> <filter> · as of insert day <as_of> · map <canon>[ (removed months <canon_removed>)] · imports <list or none> · config <config_hash> · schema <schema> · <denominator> · <the CLI command that repeats the answer>`. `<source>` is `<name> (<npub>)`; with no name it is the `npub`, with no key the name, and with neither the words `unnamed installation` ("The cut names its source", below). The command is written `bigbrotr stats …`, the form of every surface ([cli.md#grammar](cli.md#grammar)). For a question kept per insert day it carries `--as-of <as_of>`, so a reader who runs it gets the same number. For a question that keeps only its last state (the list under "Where it is not" above) it has no `--as-of`, because the flag would get `422 cut-not-kept`; the number at an earlier cut is the SQL recipe or the section that the list names. `<list>` is the import ids joined by `, ` (`imports 1, 3`), so it never reads as one number with a thousands separator; the counts of the denominator have `,` between thousands (`1,301`). `cite` is a field: the CLI prints it unchanged under every `stats` answer, and the web prints it under every chart.
- **The line of a count** ([Counting](#counts)) has the same form: `count <filter in words> · as of <the second of as_of_ms>` (`the start of this record` before the first acknowledged epoch), the relays of its `coverage` or `denominator none`, and `bigbrotr query '<filter>' --count`. The record grows, so the command gives the same number again only with `basis` `statistics`, where the line says `as of insert day <complete_to>`. A filter longer than 1,000 bytes, or one that names a relay whose path is a secret, stands as `filter <its hash>`.
- **The denominator slot** of `cite`, per question:

  | Question | Denominator slot |
  |---|---|
  | `events`, `authors`, `author-volume` | `relays covered <relays_covered> of <relays_collected>` of the last month of the answer (the kind-less form), the same on every page of the walk |
  | `replication` | `relays covered <relays_covered> of <relays_collected>` of the last month of the answer and its first kind, the same on every page of the walk |
  | `relay` (`stats relay <url>`) | `relays covered <relays_covered> of <relays_collected>` of the last month of `seen_on_no_other`; `denominator none` in an answer whose `as_of` is before the current cut, where `seen_on_no_other` is `null` and no other part has a coverage denominator |
  | `delay`, `deletions`, `overlap` | `denominator none`: these questions count what was seen, with no coverage denominator |
  | the v0.8 questions, `relay-reach`, `zaps` | the `params` of the answer as `name value` pairs (`min_answers 20`; `days 30 · min_checks 5 · network clearnet`), or `params none` when `params` is `{}` |
  In place of `relays covered …` the slot is `denominator none` in an answer with no item, and when the month that it names has no denominators ([Denominators](#denominators)): history does not ask for it.
- An `as_of` before the first insert day of the installation, or before a `keep` boundary, gets `422 cut-not-kept` naming the first day that can be asked. The `keep` boundary is the first day of the month after the newest month that `keep` removed ([config.md#keep](config.md#keep)).
- Before the statistics job has ended its first insert day of a table that the question needs (a new installation; a restored one until the table is built again, [statistics.md#lost-rows](statistics.md#lost-rows); a table of the monthly job before its first run), no cut exists: the answer is `503 statistics-unavailable`, never an empty list.

**The cut in the words of the vocabulary.** The last insert day of a cut is `cut.as_of`, a date (`"2026-12-09"`), the same key and the same type in every statistics document, in `bigbrotr.count/1`, in the manifest of an export ([data.md#export](data.md#export)) and as the column `as_of` of the statistics views. It is the word of the parameter that asks for it (`as_of`, `--as-of`). A statistics document has no `as_of_ms`: that key says "every row received before this instant is in the answer", which is true of a read of the record and false of a statistic, whose numbers are complete to the insert day of its cut. For the same reason its answer over HTTP is the one without the header `x-bigbrotr-as-of-ms`: the time of the request would say that the numbers are of now. `complete_to` stays: the newest `as_of` that can be asked.

**The cut names its source.** `cut.source` is `{"name", "npub"}`. `name` is `[identity] name`, and `null` when the operator set none: the name of the install folder (`BIGBROTR_INSTANCE`) names the installation in the operator's own notifications and never leaves the machine in a document or in a folder. `npub` is the public part of the identity key, the one name of the installation on the network ([config.md#identity](config.md#identity)), and `null` on an installation with no key file. The read commands and `serve` do not hold the key: `config env` writes its public part into the marked block of `.env` as `BIGBROTR_IDENTITY_NPUB` at each run, and they read it there ([config.md#identity](config.md#identity)). The manifest of an export names its source with the same two keys, its `npub` from the key file that signs it ([data.md#export](data.md#export)). Two installations give two numbers for one question, so `cite` starts with the source. Test `read::cite_line`: the `cite` of each v0.4 question starts with the name and the `npub` of the test installation, holds "as of insert day" and the date of `cut.as_of`, and its command gives the same number again; with no name it starts with the `npub`, and with no name and no key with `unnamed installation`.

Test `stats_as_of_after_rebuild`: a statistics answer of each per-period table is saved with its cut; the table is rebuilt; the same request with `as_of` = the saved `cut.as_of` returns the same rows, byte for byte; a request with `as_of` to `authors` or `overlap` gets `422 cut-not-kept`.

Open: the cost of the replication denominator at an earlier cut, computed again from `sessions`, is not measured; it is measured before the tag `0.1.0` with the other read costs of the coverage tables.

Release: v0.4.

<a id="documents"></a>
## One document per object

An object has one JSON shape, defined in this file, and one schema name. The `--json` output of the CLI command and the HTTP body for the same object are the same document: same keys, same types, same order rules ([cli.md#json-contract](cli.md#json-contract)). The first key of every document is `"format": "bigbrotr.<name>/<major>"`, where `<name>` is the object name in lower case with `_` between words (statistics documents: `stats.<question>`); the same name is the key of the schema in `openapi.json` (`components.schemas`) and the argument of `bigbrotr schema json`.

**A document has the name of what it holds.** A thing is a singular noun and a list a plural noun (`relay`, `relays`, `backups`, `keys`). A part of a family is `family.part` (`stats.<question>`, `status.<part>`). The report of an action is the noun and the action (`backup.run`, `relay.add`, `config.check`). The name does not follow the words of the command that prints it: a rename of a command never renames a document, its schema file or its golden file. So `bigbrotr.maintain.rebuild/1` and `bigbrotr.relay.probe/1` keep their names when their commands become `rebuild` and `relay check`.

The text that a command prints for people is a rendering of its document and nothing more. The text printer of each command takes only the document as input (its Rust signature has no other argument), so a person never sees a fact that a script cannot get. A fact that is worth printing is first added to the document, with its source.

| Schema | Object | CLI with `--json` | HTTP (v0.6) | Kind |
|---|---|---|---|---|
| `bigbrotr.status/1` | the installation's roles, lag, disk, alerts, setup gaps | `bigbrotr status` (v0.2; verdict, alerts and setup v0.3) | `GET /v1/status` | object ([Status](#res-status)) |
| `bigbrotr.status.hours/1` | what the installation received and used over time, by hour, day or two weeks | — (the charts of the status page) | `GET /v1/status/hours` | object ([The status over time](#res-status-hours)) |
| `bigbrotr.event/1` | one event, its presence summary, the author's write relays at its `created_at` | `bigbrotr event <id>` (v0.3) | `GET /v1/events/{id}` | object ([Event](#res-event)) |
| `bigbrotr.event_relays/1` | every collected relay of one event: its presence word, its sightings and its proof | `bigbrotr event <id> --relays` (v0.4) | `GET /v1/events/{id}/relays` | page ([Relays of an event](#res-event-relays)) |
| `bigbrotr.relays/1` | relays matching a filter | `bigbrotr relay list` (v0.3) | `GET /v1/relays` | page ([Relays](#res-relays)) |
| `bigbrotr.relay/1` | one relay | `bigbrotr relay show <url>` (v0.3) | `GET /v1/relays/{relay}` | object ([Relay](#res-relay)) |
| `bigbrotr.sessions/1` | the sessions of one relay | `bigbrotr relay show <url> --sessions` (v0.3) | `GET /v1/relays/{relay}/-/sessions` | page |
| `bigbrotr.events/1` | events matching a filter | `bigbrotr query` (v0.4) | `GET /v1/events`, `POST /v1/events/query` | page ([Event list](#res-events)) |
| `bigbrotr.count/1` | an exact count and its basis | `bigbrotr query --count` (v0.4) | `GET /v1/events/count` | object ([Counts](#counts)) |
| `bigbrotr.author/1` | one author: profile, counts, relays | `bigbrotr author <pubkey>` (v0.4) | `GET /v1/authors/{pubkey}` | object ([Author](#res-author)) |
| `bigbrotr.coverage/1` | history coverage per relay or per month | `bigbrotr coverage` (v0.4) | `GET /v1/coverage` | page ([Coverage](#res-coverage)) |
| `bigbrotr.stats.events/1`, `.replication/1`, `.authors/1`, `.delay/1`, `.deletions/1`, `.overlap/1`, `.relay/1` | one statistics question | `bigbrotr stats events`, `replication`, `authors`, `deletions`, `overlap`, `relay <url>` (v0.4); `stats delay` (v0.5) | `GET /v1/stats/…` | page or object ([Statistics](#res-stats)) |
| `bigbrotr.stats.cited/1` | the events that the most different authors referred to on one insert day | `bigbrotr stats cited` (v0.8) | `GET /v1/stats/cited` | page ([Statistics](#res-stats)) |
| `bigbrotr.stats.author_volume/1` | how many authors signed an event of a kind, a NIP or a family, per month | `bigbrotr stats author-volume` (v0.4) | `GET /v1/stats/author-volume` | page ([Statistics](#res-stats)) |
| `bigbrotr.stats.arrival_spread/1`, `.spot_checks/1`, `.deletion_compliance/1`, `.no_holder_left/1`, `.selective_absence/1` | one analytics question | `bigbrotr stats arrival-spread`, `spot-checks`, `deletion-compliance`, `no-holder-left`, `selective-absence` (v0.8) | `GET /v1/stats/…` | page ([Statistics](#res-stats)) |
| `bigbrotr.stats.relay_reach/1`, `.zaps/1` | relay reach; zap receipt amounts | `bigbrotr stats relay-reach`, `zaps` (v0.10) | `GET /v1/stats/relay-reach`, `/v1/stats/zaps` | page ([Statistics](#res-stats)) |
| `bigbrotr.rank/1` | the newest converged ranking run and its keys | `bigbrotr rank`, `bigbrotr rank <pubkey>` (v0.10) | `GET /v1/rank` | page ([Rank](#res-rank)) |
| `bigbrotr.rank_estimate/1` | the ranking from one key, estimated by walks over the graph of that run | `bigbrotr rank --from <key>` (v0.10) | `GET /v1/rank?from=<pubkey>` | object ([Rank](#res-rank)) |
| `bigbrotr.checks/1` | the checks of one relay | `bigbrotr relay show <url> --checks [--since 30d]` (v0.3: the `open` and `read` checks) | `GET /v1/relays/{relay}/-/checks` | page |
| `bigbrotr.nip11/1` | the NIP-11 versions of one relay | `bigbrotr relay show <url> --nip11` | `GET /v1/relays/{relay}/-/nip11` | page |
| `bigbrotr.relay_counts/1` | relays per state, health, network or country | `bigbrotr relay list --count-by <field>` (`state`, `health`, `network` or `country`; v0.6) | `GET /v1/relays/count` | object |
| `bigbrotr.meta/1` | what this installation is and has | `bigbrotr meta` (v0.6) | `GET /v1/meta` | object ([Meta](#res-meta)) |
| `bigbrotr.stats/1` | every statistics question with its meaning, its parameters and its state | `bigbrotr stats` (v0.4) | `GET /v1/stats` | object ([The statistics index](#res-stats-index)) |
| `bigbrotr.stats.summary/1` | the headline numbers as this installation showed them, and what changed | `bigbrotr stats summary` (v0.4) | `GET /v1/stats/summary` | page ([The headline numbers over time](#res-stats-summary)) |
| `bigbrotr.kinds/1` | the kind registry: the name, the NIP, the family, the class and the level of each kind | `bigbrotr kinds` (v0.4) | `GET /v1/kinds` | object ([Kinds](#res-kinds)) |
| `bigbrotr.index/1` | every route of this build with its document | — (a name of the HTTP surface) | `GET /v1` | object ([The index](#res-index)) |
| `bigbrotr.resolve/1` | what an identifier is | — (every read command takes any identifier itself) | `GET /v1/resolve` | object ([The index](#res-index)) |
| `bigbrotr.nip11_doc/1` | one NIP-11 version of one relay | — (`relay show <url> --nip11` prints the list) | `GET /v1/relays/{relay}/-/nip11/{sha256}` | object |
| `bigbrotr.config/1` | the loaded configuration without secrets | — | `GET /v1/config` | object |
| `bigbrotr.problem/1` | an error | every failed command | every error (`application/problem+json`) | object ([Errors](#errors)) |

Rules:

- The CLI reads the engines directly; it never calls the HTTP API. Both build the document with the same Rust type (`core::doc`, [code.md#interfaces](code.md#interfaces)).
- A page is `{"format", "items", "next", "plan", "as_of_ms"}` plus the fields of its object ([Pagination](#pagination)). The CLI prints one page as one document; `--cursor` asks for the next page, and `--all` follows `next` and prints one page per line.
- **Links.** `links` is the last key of every document that a `GET` gives, and `links.self` is the path that gives the same document again. It holds the parameters of the request but those with their start value, each in its one form: hex ids, a list with commas, an instant of `created_at` in seconds and one on the clock of this installation as `2026-11-28T14:03:11Z`. A span stays a span, `since=24h`; only the `at` of one event stands there as the instant that it gave. One thing more is in it: `as_of`, for a statistic kept per insert day, so the link that a paper cites gives the same numbers later. It is `null` when the filter came in a body (`POST /v1/events/query`: 1,000 ids are no URL), when the path would be longer than a request may have (8 KiB), and for a relay whose path the caller may not see ([Access modes](#access)). In `bigbrotr.resolve/1` it is the path of the object that the input names. A statistics document also has `links.methods`, the block of the page "How it is counted" (`/docs/methods#<question>`, [Resources](#resources)). Other links stand only where a client would build a relay path by hand. A path is relative (`/v1/…`) and written from the question, not from the request line, so the CLI prints the same document; a document that only a command prints has no `links`.
- A resource document has no `ok` key: success is HTTP 2xx and exit 0. A failure is a `bigbrotr.problem/1` document on both surfaces: in the HTTP body, and on the stdout of the CLI with `--json` (the text for people goes to stderr, and the exit code is the one of [cli.md#exit-codes](cli.md#exit-codes)).
- Commands that are not objects have documents of their own, defined in [cli.md](cli.md) and named by the rule above (`bigbrotr.doctor/1`, `bigbrotr.backup.run/1`); only these carry `ok`. The keys that tests read are fixed here too:

| Schema | Command | Keys read by tests | Defined in |
|---|---|---|---|
| `bigbrotr.doctor/1` | `bigbrotr doctor` | `data.events`, `data.sightings`, `invariants` | [cli.md#doctor](cli.md#doctor) |
| `bigbrotr.scrub/1` | `bigbrotr scrub` | `checked`, `bad` (count of bad rows), `bad_id`, `bad_sig`, `bad_ids` | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.config.check/1` | `bigbrotr config check` | — | [config.md#config-check](config.md#config-check) |
| `bigbrotr.config.env/1` | `bigbrotr config env` | `files`, `folders`, `not_mounted`, `then` | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.status.collect/1`, `bigbrotr.status.history/1`, `bigbrotr.status.disk/1` | `bigbrotr status` with the part | — | [cli.md#status](cli.md#status), "Parts" |
| `bigbrotr.status.census/1` | `bigbrotr status census` | — | [cli.md#census](cli.md#census) |
| `bigbrotr.sql/1` | `bigbrotr sql` | — | [cli.md#sql](cli.md#sql) |
| `bigbrotr.candidates/1` | `bigbrotr relay list --candidates` (v0.3) | — | [cli.md#relay](cli.md#relay) |
| `bigbrotr.backups/1` | `bigbrotr backup list` | — | [cli.md#backup](cli.md#backup) |
| `bigbrotr.upgrade/1` | `bigbrotr upgrade` | `from`, `to`, `next` | [cli.md#upgrade](cli.md#upgrade) |
| `bigbrotr.backup.run/1` | `bigbrotr backup run` | `id` (the backup id, as `backup list` and `restore` name it) | [cli.md#backup](cli.md#backup) |
| `bigbrotr.export/1` | `bigbrotr export` (the manifest, and `stop`) | — | [Export files](#export) |
| `bigbrotr.export.plan/1` | `bigbrotr export --dry-run` | `stop` | [cli.md#export](cli.md#export) |
| `bigbrotr.init/1` | `bigbrotr init` | `estimate.bytes_per_event`, `estimate.event_share` | [cli.md#init](cli.md#init) |
| `bigbrotr.import/1` | `bigbrotr import` (also `imports/<N>.json`) | `import_id`, `name`, `source`, `signed`, `report`, `events`, `sightings`, `levels`, `not_read`, `relays`, `conflicts`, `manifest`, `stop` | [cli.md#import](cli.md#import) |
| `bigbrotr.refetch/1` | `bigbrotr refetch` (v0.5) | `action`, `since`, `kinds` | [cli.md#refetch](cli.md#refetch) |
| `bigbrotr.restore/1` | `bigbrotr restore` | `orphans_removed` | [cli.md#backup](cli.md#backup) |
| `bigbrotr.restore.plan/1` | `bigbrotr restore --dry-run` | — | [cli.md#backup](cli.md#backup) |
| `bigbrotr.backup/1` | `BACKUP.json`, the backup manifest | `tables`, `postgres` | [deploy.md#backup](deploy.md#backup) |
| `bigbrotr.backup.proof/1` | `PROOF.json`, what is known of the pieces of one backup | — | [deploy.md#proofs](deploy.md#proofs) |
| `bigbrotr.backup.installation/1` | `INSTALLATION.json`, whose backups the target holds | — | [deploy.md#target-owner](deploy.md#target-owner) |
| `bigbrotr.keys/1` | `bigbrotr key show` | — | [cli.md#key](cli.md#key) |
| `bigbrotr.open/1` | `bigbrotr open` | `link`, `tunnel`, `public_link` | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.config_keys/1` | `bigbrotr schema config` | — | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.alert_rules/1` | `bigbrotr schema alerts` | — | [cli.md#short-commands](cli.md#short-commands) |
| `bigbrotr.<noun>.<action>/1`, `bigbrotr.<action>/1` | the reports of `prune`, `migrate`, `backup verify`, `key new`, `key import` | — | [cli.md](cli.md) |

Tests: `text_renders_from_document` renders the text of every read command from a saved document and compares it with the text the command prints on the same database (v0.3). From v0.6, `cli_equals_http` runs each CLI command of the table and the HTTP request on the same database and compares the two documents byte for byte, after the volatile keys (`as_of_ms`, `heartbeat_age_s`) are removed and the escapes that only the CLI writes, for the hidden characters of a stranger's text on a terminal ([security.md#output](security.md#output)), are read as their characters. For `status` it first checks that the keys which serve cannot read (`config_hash`, `config_applied` of the document and of each role, `generated_current`, `config_fix`; [Status](#res-status)) are `null` in the HTTP body, then removes them from both documents. For `relay show` it removes `now` and `collect`, the two keys that the command alone has ([cli.md#relay](cli.md#relay)).

Committed schemas. A document is settled from the release whose held-out exit script reads it (`bigbrotr.doctor/1` from v0.1), and every document at the tag `0.1.0`; all are frozen at v1.0. The JSON Schema of each settled document is committed, one file per document, in the crate that defines its Rust type (`crates/<crate>/schemas/<name>-<major>.json`, for example `crates/store/schemas/doctor-1.json`), and it changes only by adding keys. The gate generates every schema and fails when a generated schema removes or changes a key of the committed one ([code.md#ci](code.md#ci)). Before v1.0 a breaking change is a plan pull request that updates the committed schema and every consumer; from v1.0 it is a new major (`/2`).

Release: v0.2 (`status`); v0.3 (`event`, `relays`, `relay`, `sessions`, `checks` of the `open` and `read` checks, the text rule, the names of the vocabulary on the v0.3 documents); v0.4 (`events`, `count`, `author`, `coverage`, `stats.*`, `stats`, `kinds`, `event_relays`); v0.5 (`stats.delay`, `checks` of every check); v0.6 (HTTP for all, `nip11`, `relay_counts`, `meta`, `config`); v0.8 (the analytics `stats.*`); v0.10 (`stats.relay_reach`, `stats.zaps`, `rank`).

<a id="names"></a>
### The names that change with their issue

[README.md#vocabulary](README.md#vocabulary) is the one vocabulary. The documents, the views and the files of v0.3, and the document types of v0.4 that the code already holds, were built before it, and some of their names are earlier ones. A gate test reads the examples of this file against the binary (`crates/core/tests/doc.rs`: each `$ curl` example and its golden file). So an example of this file shows a document as the binary prints it today, and the text around it uses the names of the example. This table gives each earlier name its name and the issue that changes it: an issue file of `plan/wave/` by its name until it is published, an open issue by its number. The pull request of that issue changes the example, the text, the golden file, the code and every consumer together, and takes its rows out of this table. No surface keeps the earlier name beside the new one ([README.md#no-trail](README.md#no-trail)); the pull request of the last row deletes this section.

| Earlier name (in an example, in a text or in the code) | Name | Where | The issue that changes it |
|---|---|---|---|
| `k`, `n`, `b`, `bytes`, `relay_url` and `r2_url`, `first_ca`, `last_ca`, `posts`, `ins`, a month as `YYYYMM`, in the column lists of the views in `statistics.md` | `relays`, `events`, a bucket as its two bounds (`*_min` and `*_max` for a closed range of a count, `from_*` and `to_*` for a range of a measure), `received_bytes`, `relay_a` and `relay_b`, `first_created_at`, `last_created_at`, `notes`, `insert_day`, a month as the `Date` of its first day | the statistics views ([data.md#views](data.md#views), the row `bb.<statistics table>`) | a view takes the names with the issue that builds it |

The names of `bigbrotr.status/1` and of the texts of the commands are in [cli.md](cli.md). A built name that the vocabulary refuses and that this table does not hold is a defect of the table: its fix adds the row with its issue.

Release: v0.3 and v0.4, each row with its issue.

<a id="query-encoding"></a>
## GET query encoding

`GET /v1/events` takes the NIP-01 filter fields as query parameters. `POST /v1/events/query` takes the same filter as a JSON body.

- `ids`, `authors` and `kinds` accept a comma list or repeated parameters: `kinds=1,30023` equals `kinds=1&kinds=30023`.
- Tag values are only repeated parameters and are never split: `%23t=a&%23t=b` is two values; `%23r=wss://x.example/a,b` is one value `wss://x.example/a,b`.
- An empty value is a value: `%23d=` asks for the tag `d` with the empty string.
- The parameters of `/v1/events` and `/v1/events/count` are `ids`, `coordinates` (repeated, each `naddr1…` or `kind:pubkey:d`), `authors`, `kinds`, `#<letter>`, `since`, `until`, `month`, `limit`, `relay`, `sort` (`created_at`, the default, or `arrived_ms`; `/v1/events` only), `arrived_since` and `arrived_until` (with `sort=arrived_ms` only, [Following new data](#arrival)), `cursor` (the `next` value of the previous page; `/v1/events` only) and, from v0.9, `search`. Unknown parameters are an error (`400 invalid-filter`), not ignored. `since`, `until`, `month`, `arrived_since` and `arrived_until` take a time value ([Time values](#time-values)).
- The body of `POST /v1/events/query` is one JSON object with the same keys: the NIP-01 fields and `coordinates`, `relay`, `month`, `sort`, `arrived_since`, `arrived_until` and `limit`. `cursor` is a query parameter of both routes, so the body of a walk never changes.
- `relay` is a canonical relay URL (the same rules as the registry).

A test sends a tag value that contains a comma and checks that it stays one value. A decoder that splits tag values on commas fails it.

Release: v0.6.

<a id="pagination"></a>
## Pagination

Every list is a page:

```json
{ "format": "bigbrotr.events/1", "items": [ … ], "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "marks_to": "2026-12-09", "until": 1796813837, "read_to": 1795874591, "next": "eyJrIjpb…", "plan": "events_key", "cost": { "rows": 41145, "ms": 97 }, "as_of_ms": 1796812937104, "links": { "self": "/v1/events?authors=74b5e5ee…9742&kinds=1,30023&since=1793491200&until=1796813837&limit=2" } }
```

- **The end is `next: null`, and nothing else is.** A page with a `next` can have fewer items than `limit`, also none, when its budget or its bytes ended first ([Read paths](#read-paths), "A short page"): ask again with `next`. Of the lists, only the events have such pages, and `stats cited`, whose items hold events.
- <a id="page-bytes"></a>**A page of events has at most 1 MiB of them** (start value), as JSON: the content and the tags of each, and 512 bytes for its other fields. An event with no room left is the first one of the next page, and an event above the limit is a page of its own, so a walk reaches each event. Why: `serve` holds an answer in its memory until its client has read it. With this limit an address in `public` mode, with its 4 requests at once ([Access](#access)), makes it hold 4 MiB, of the 256 MiB that `serve` has ([config.md#shares](config.md#shares)); without it, 500 events of the largest size ([security.md#input-limits](security.md#input-limits)) are one answer of 250 MiB. ClickHouse ends the read of the bodies at the same limit, so they are not in the memory of `serve` before the page is cut either. With `with=relays` a page has at most 10,000 sightings too (start value; about 1 MiB of JSON), by the same rule: an event whose sightings have no room left is the first one of the next page, and an event with more is a page of its own. Why: the 100 widest events of a part of the test corpus have 269,550 sightings, 26 MB in one answer. Tests: `walk::page_ends_at_its_bytes`, `page::events::page_ends_at_its_sightings`.
- `until`, on a page of events, is the end of the list in Unix seconds: the `until` of the filter, or the one that a list gets with none ([Event list](#newest)). No event of the list has a later `created_at`. It is `null` for a list with no end.
- `read_to`, on a page of events by `created_at`, says how far it read, in Unix seconds: every event of the filter with a `created_at` above it is on this page or on one before it. It is `null` where `next` is, and on a page by arrival, whose `next` says it. So a client that stops at a short page knows which part of the time it has.
- `next` is a stateless keyset cursor: base64url, with no padding, of `{"k": <sort key of the last row, or of the position reached>, "f": <filter hash>}`. The filter hash is the first 8 bytes of BLAKE3 over the canonical JSON of the filter, written as 16 lower-case hex characters. The canonical JSON leaves out `limit`: a walk may change its page size and keep its cursor ([Following new data](#arrival)). Every list of every surface uses this one form, and the CLI prints and takes the same string (`--cursor`). The cursor of the example of [Event list](#res-events) reads `{"k":[1795874591,"9d2dc522…f06b"],"f":"44e0c1f9a2b7d356"}`, the id in full. The server keeps no cursor state; a restart invalidates nothing.
- **All pages of a walk have one window.** The hash takes a span (`24h`) and `now` as written, and every other time value as its instant. The `until` that a list of events gets when its filter has none ([Event list](#newest)) is in the hash as `now`. The cursor of a filter with a span or `now` also holds the instants that these bounds had on page 1 (`b`: one for each of them, in the order `since`, `until`, `arrived_since`, `arrived_until`; for a list at one instant, that of `at`); a later page reads them there. This holds for every list that takes a time: the events, the checks and the sessions of a relay, the relays of an event. The instant of `now` is the end of the walk on page 1. So page 2 of `since=24h`, asked one hour later, has the window of page 1, and the CLI and the API print the same string.
- **All pages of a statistic have one cut.** The cursor of a statistics page holds the `as_of` of page 1 (`c`). Its filter hash is over the JSON array of the question and the arguments of the command in its `cite` line, without `--as-of`: one filter has one text there. For a question that reads a table of the monthly job, the array holds too each recorded month of the filter with the insert day of its run ([Citing a number](#cut)). A per-period table answers page 2 at the cut of page 1; `authors` with a newer state, and a question of the monthly job after a new run of one of its months, answer `400 cursor-filter-mismatch`: start again. A day that closes with no such run leaves the walk of the monthly job as it is.
- A cursor sent with another filter gets `400 cursor-filter-mismatch`.
- Fixed order per object: events by (`created_at` DESC, `id` ASC), or with `sort=arrived_ms` by (epoch number ASC, `id` ASC); the relays of an event with a sighting first, by (`first_seen_ms` ASC, relay URL ASC), then those with none by relay URL, whose sort key is `[null, <relay URL>]`, with the pair of the `/…` form and the number of the relay in the registry in place of the URL when it has `secret_path`; relays by the `sort` parameter, then URL; checks and sessions by time DESC; the coverage by relay URL, then method, or by month DESC.
- `sort` names the field that orders a list: `created_at` and `arrived_ms` for events; for relays `events_30d`, `relay`, `open_p50_ms`, `last_check_ms`. Each value has one fixed direction, written in the reference of its resource; no parameter turns it. A test checks that every value of `sort` is a field of the item it orders.
- `limit`: default 100, maximum 500. A `limit` above the maximum is `400 invalid-filter`, never cut to the maximum.
- A page of a filter with `ids` or `coordinates` has `not_found`: the asked ids with no stored event, then the asked coordinates with no current version, each list in the order of the request, `[]` when none is missing. Every page has all of them, and a stored event that another field, the cursor or the page size holds back is not one of them. So a batch read needs no comparison by the client. A page of another filter has no `not_found`. While `id_index` is incomplete and at least one asked id is missing, the answer is `503 index-incomplete`, as for one id: a miss then may be "not indexed yet".
- A walk by `created_at` is not a snapshot. An event that arrives during a walk with a sort key after the cursor appears on a later page; one before the cursor does not. To follow new data, walk by arrival ([Following new data](#arrival)). A fixed set comes from SQL or from an export with an insert-day cut ([Export files](#export)).
- `as_of_ms`: every row that collect put into an epoch before it, by live or by history, is in the answer. It is the smaller W of the two lanes of the writer ([flow.md#lanes](flow.md#lanes)). A row goes into the open epoch of its lane as it comes, but for one of a cold month, which waits up to about 300 s for its epoch ([flow.md#epoch](flow.md#epoch), "Hot and cold months"). History counts from its first epoch on: about 10 s after the first start of an installation.

Release: v0.4 (core and CLI); v0.6 (HTTP).

<a id="arrival"></a>
### Following new data: `sort=arrived_ms`

History sync writes old events every day. A client that polls by `since=<last created_at>` misses every event with an old `created_at` that history finds. A client that builds an index, a copy or a notifier walks by arrival instead:

```text
$ curl -s 'http://localhost:7070/v1/events?kinds=1&sort=arrived_ms&limit=2'
{ "format": "bigbrotr.events/1", "items": [ … ], "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "marks_to": "2026-12-09", "until": null, "read_to": null, "behind_ms": 2000, "next": "eyJrIjpbMTc5NjgxMjkzNTEwNCwiOWQyZGM1MjJiZjM1MzY3NWI5ZDNhNDBjNWMzOTIyODZlMDQ0NTQyOTY5MzNmZDJlZDk5MTRiNTVjYThiZjA2YiJdLCJmIjoiYjcxYzA0ZDJlOWEzZjE4NSJ9", "plan": "arrival", "cost": { "rows": 28861, "ms": 165 }, "as_of_ms": 1796812937104, "links": { "self": "/v1/events?kinds=1&sort=arrived_ms&limit=2" } }
$ curl -s 'http://localhost:7070/v1/events?kinds=1&sort=arrived_ms&limit=500&cursor=eyJrIjpbMTc5NjgxMjkzNTEwNCwiOWQyZGM1MjJiZjM1MzY3NWI5ZDNhNDBjNWMzOTIyODZlMDQ0NTQyOTY5MzNmZDJlZDk5MTRiNTVjYThiZjA2YiJdLCJmIjoiYjcxYzA0ZDJlOWEzZjE4NSJ9'
{ "format": "bigbrotr.events/1", "items": [], "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "marks_to": null, "until": null, "read_to": null, "behind_ms": 2000, "next": "eyJrIjpbMTc5NjgxMjkzNzEwNCwiZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZiJdLCJmIjoiYjcxYzA0ZDJlOWEzZjE4NSJ9", "plan": "arrival", "cost": { "rows": 28861, "ms": 165 }, "as_of_ms": 1796812939104, "links": { "self": "/v1/events?kinds=1&sort=arrived_ms&limit=500&cursor=eyJrIjpb…" } }
```

- The sort key is (epoch number, id), oldest first. The cursor holds the position that the walk reached: every row up to it that the filter matches was on a page. The locator `by_arrival` has a row for each body row of every writer, the chain of collect and an import, never skipped, and acknowledged with the body ([data.md#locators](data.md#locators)). A writer takes the number of an epoch when it seals it, and the number stays open until the epoch is acknowledged ([flow.md#epoch-number](flow.md#epoch-number)). The walk reads up to **the end of the walk**: the last acknowledged epoch below every open one. So a row never appears at or below a position that a cursor has passed, also when two writers acknowledge out of the order of their numbers: a client that keeps the last `next` gets every new row once, also across a day on which the other locators were skipped and rebuilt. While a block of an import is open, the epochs that collect acknowledges above it wait for it on this walk, up to the time of one block (at most 1,000,000 rows: under a minute with one stream, estimate); an epoch of history holds it in the same way for the time of its chain (0.8 to 9 s, [flow.md#epoch-length](flow.md#epoch-length)), because its number is taken at its seal; every other read finds their rows at once.
- `next` is the position that the request reached. It is `null` in one case only: the walk that `arrived_until` has ended ("Where the walk starts", below). A page whose `items` is `null` has no `next` either: no kind of its filter is stored ([Event list](#res-events)). The position moves in two ways only. After the walk has decided rows of `by_arrival`, it is the last of these rows, returned or not; a row is decided when every read that follows it is made: its body, for a `relay` condition the sightings of its body ([Read paths](#read-paths), "More than one statement"), and the marks of its item. When no row of a slice is left to read, it is the end of that slice; the end of an epoch has the id `ff…ff`. A full page ends at its last row. `limit` is at least 1 here: `0` gets `400 invalid-filter`, because its empty page would read as the end. **The end of the data** is the empty page of a request that read nothing, because its position is at the end of the walk. A request with a cursor then gets that cursor back as `next`. A request with no cursor gets the cursor of that end: `arrived_since=now`, or a record with no acknowledged epoch (then the cursor of the start of the data). Poll with it next time. Every other page is not the end, also when it is short or empty (the second answer above): the walk read up to `next`, so ask again at once. A cursor above the end of the walk is at the end of the data too and comes back as `next`: a number is a time, so after a restore of an older backup the new epochs are above every epoch that was lost, the walk goes on after the cursor, and no client starts again (while the clock of the host is not behind the lost epochs). `--all` stops only at the end, or with the error of a request. Polling more often than the epoch of live (2 s) gets nothing new.
- Each item of an arrival page carries `arrived_ms`: the number of the epoch of its `by_arrival` row, which is the millisecond of its seal ([flow.md#epoch-number](flow.md#epoch-number)). It says when this installation wrote the body, for an imported body too. It is not the time at which a relay sent the event: that is the `first_seen_ms` of [Relays of an event](#res-event-relays). Items of a page by `created_at` have no `arrived_ms`.
- The other filter fields apply as usual. A body that becomes richer later (a level raise, a refetch) is a new arrival of the same id, with the `arrived_ms` of that later epoch.
- **Slices of epochs.** The walk reads `by_arrival` in slices, oldest first, up to the end of the walk at its start, by the rule of [Read paths](#read-paths) ("Slices"). It is read in key order, so all the epochs left are one slice when they are at most a quarter of the budget. Else the first slice is the numbers of one hour after the cursor (3,600,000: about 1,800 epochs of collect), and each next one is 16 times as long. A slice is halved down to one number, which is one epoch. When the first slice of a request is one epoch and does not fit, it is halved by the value of `id8`, the next column of the key: after a rebuild of `by_arrival` all rows of an insert day have one epoch ([data.md#locators](data.md#locators)). The first statement of a request takes the rows of its page, each next one up to 8,192 of its slice, because every statement reads the granule of its start again; the walk decides these rows in batches that double up to 500 ([Read paths](#read-paths), "More than one statement"), so a page whose first rows match reads no body more. A slice whose estimate is no row is not read.
- **A page can be short.** The kinds and other fields of the filter are no part of the `by_arrival` key, so the walk to the next match can cost more than one budget: at 10 M events a day the slices of one request cover about 15 days for `reader` and 1.5 days for `reader_public`. A field that only the body holds (a tag) costs more: the walk reads the body of every row on its way, about 23,500 bodies in one request of `reader` at 10 parts, 3.4 minutes of arrivals (estimate, from 0.42 M rows a part for 500 bodies). When the rows or the time of the budget are used, or a hard limit of the budget stops a statement, the request ends with the rows it has, possibly none, and `next` is the position reached. Before the walk reads a body, it estimates the bodies of the rows found and, for a `relay` condition, their sightings, both on the rows of `by_arrival` ([Read paths](#read-paths), "More than one statement"). While the two do not fit together what is left, it keeps the first half of the rows, down to one row, and the page ends at the last row that it decided; no body is read for a row that the cut drops. A request with epochs left to read whose position did not move gets no page but `422 query-too-broad`: its first slice does not fit as one value of `id8`, the reads of its first row do not fit (its body and the sightings of its body together, then its marks), or its time ended before the last of them was read. Where the time ended, `fix` says to send the same request again. The rows are the same at each try and at each cursor, so no other refusal says it. The first two need a budget of a few granules of each part, or a long list of addresses ("Many addresses", below): the slices leave a quarter of the budget, no read is made before the first row is decided, and one row costs about one granule of `events` and, with `relay`, one of `sightings` in each part of its month, and its marks up to four of 8,192 rows in each part of their tables (measured on 50,000 rows in one part with a tag filter: never with a budget of 20,000 rows, at the 50th request with 5,000, at the first with 2,000). So every page before the end moves the cursor, however rare the matches, no walk stops for good, and a client never takes a request that read nothing for the end of the data.
- **How far behind.** A page with a `next` has `behind_ms`: the milliseconds from the position of `next` to the newest acknowledged epoch of any writer. 0 says that the client has everything that is stored now, so it can wait before it asks again; a page before the end has 1 at least, also inside the last epoch. A number that grows from page to page says that the client reads slower than this installation writes. While an epoch of the other lane or a block of an import holds the walk ("the end of the walk", above), it says by how much, so an empty page with a number above 0 is a walk that waits, not one that has everything. The `etag` leaves it out.
- **A whole copy is no walk.** A client that wants everything, or a long past, takes the files of `bigbrotr export` ([Export files](#export)) and then walks from the cut of the folder: an export reads the table in its own order, a walk pays about a granule for each event.
- **Cost.** Measured on 26.8.59 with 2.6 M events of the test corpus (one file of 64) in 301 parts of `events` and 5 of `by_arrival` (15.6 bytes a row), `deletion` and `current` empty, 4 threads a query, on a host at a load of 23 (1 client) to 73 (128 clients) on 28 cores: a page of 100 from a random position, with no other field, takes 248 ms (p50) and 592 ms (p99) at 1 client, and 8.0 and 10.3 s at 128 clients of which 16 read at a time, as many as `reader` has slots: the time holds the wait for a slot. It reads about 125,000 rows in 8 statements with their estimates. The locator is a small part: over the first 860 pages of the two runs, its read takes 27 ms (p50) and 14,000 rows, the bodies 304 ms and 114,000 rows, and their estimate 140 ms: events that arrive together have any author and any `created_at`, so each body costs about a granule of its own. Not measured: the full corpus, a calm host, marks tables with rows.
- **Many ids or coordinates.** Two fields cost rows before the first slice: which version of an address is current is known only when all its versions are read, and an id is in `not_found` only when `id_index` was read for it. Each request reads them again, also at the end of the data, and reads the end of the walk before them: an event stored after they were read is above that end, so the next page has it. Without a token the walk then asks `by_arrival` only for the ids that it found, so that the id of a hidden event costs what one that nothing has costs ([The cost of a read](#restricted-cost)); an id that an incomplete `id_index` lacks is `503 index-incomplete`, and the position stays. They take at most half of the budget, and the slices share what they leave by the rule above. So a list that passes at one cursor passes at the next one, and no walk stops in the middle for its addresses (while the parts of the tables do not grow much). A list that does not fit gets `422` at the first request that has an epoch to read, and `fix` names `fewer coordinates` or `fewer ids`: the client halves its list until it passes, and follows each part on a walk of its own. `fix` gives no number, because the cost of an address is known only after its versions are read: a granule of `events` in each part, and up to one of `sightings` for each version in each part of its month. With one version each, 20 parts of `events` and 3 of `sightings` in a month, that is about 220 addresses for `reader_public`, and all of the 1,000 of a list for `reader` (estimate). A cursor belongs to the list that made it, so to a request with a cursor `fix` says `fewer coordinates, without the cursor`; `arrived_since` starts the new walks where the old one was.
- The CLI has the same walk: `bigbrotr query --sort arrived_ms --cursor <next>`.
- **Where the walk starts.** With no bound the walk starts at the first epoch that the locator holds: it keeps the arrivals of a window, the newest 35 days by default ([data.md#arrival-window](data.md#arrival-window)). A cursor or an `arrived_since` before the window gets `422 arrival-not-kept`, because the walk would pass over what arrived in between with no word. The record still holds these events: `bigbrotr export`, then a walk with no cursor and `arrived_since` = the day after `as_of` in the `MANIFEST.json` of that folder. A client that polls each day never meets it (test `a_position_before_the_window_is_refused`). `arrived_since` starts it at an instant ([Time values](#time-values)): the first item is the first event of the first epoch whose number is at or after it. A number is a millisecond, so the instant is the position: no table is searched, whoever wrote the epochs. `arrived_since=now` starts at the end of the walk: the answer has no item and a `next` to poll with, so a service that begins today reads nothing old. `arrived_until` ends the walk at an instant. Both ends are included, as `until` is: an epoch whose number equals `arrived_since` or `arrived_until` is in the walk, and a day as `arrived_until` ends at its last millisecond. With `arrived_until`, the page that reaches the last epoch at or before it has `next` `null` once the end of the walk is at or after it: an epoch at or after it is acknowledged and no number at or before it is open, so no epoch at or before it can still come. Until then this walk ends as every other, at the end of the data. It is the one walk by arrival that ends.
- **What an arrival is.** The first body of an id, and a richer body of a stored id, whoever writes it: the chain of collect or an import ([data.md#import](data.md#import)). An id that an open block of an import and an epoch of collect both bring as new arrives twice. An event of an import that the record already holds is no arrival, and neither is a new sighting of a stored event: a reader who needs those reads `bb.sighting` by `insert_day`, or the files of `export --after` ([Export files](#export)). A `by_arrival` row whose body is not stored gives no item: an epoch that a crash cut wrote the row, and the body comes again as a new arrival.
- The live tail of the archive relay does not wait for the end of this walk: it reads the epochs of the two lanes of collect, each lane up to its own last one ([Archive relay](#archive-relay)).

Test `arrival_starts_at_an_instant`: with epochs before, at and after an instant T, a walk with `arrived_since=T` gives every id of the epoch at T and of the later ones once and none of the earlier ones; `arrived_until=T` gives the epoch at T as its last, and `next` is `null` once a later epoch is acknowledged; `arrived_since=now` gives no item and a cursor, and the next epoch comes with that cursor. The same with T inside a run of import blocks, with T after the last epoch of collect, and on a record that only an import wrote.

Test `arrival_waits_for_an_open_epoch`: an import block takes its number and stays open while collect acknowledges two epochs above it. A client that polls gets no row above the open number; after the block is acknowledged it gets the rows of the block, then those of the two epochs, each id once.

Test `arrival_walk_survives_locator_skip`: a client polls by arrival while the chain is forced to skip the `id_index`, `tags`, `by_time` and `by_author` inserts of one insert day, and `maintain` rebuilds that day; the client gets every id of the period exactly once.

Release: v0.4 (core and CLI); v0.6 (HTTP).

<a id="counts"></a>
## Counts

A count is the number of the events that are stored here: each is counted once, and none is an estimate. A count with no condition is the number that [Status](#res-status) shows (`stored`, [below](#count-of-all)). `GET /v1/events/count` counts the distinct events of the filter in its whole range, on the cheapest path ([Read paths](#read-paths)), and reads no body where the tables of the path hold every condition. A count that cannot be exact inside the budget gets `422 query-too-broad`. No surface returns a count of unmerged rows as a number of events ([data.md#exact-counts](data.md#exact-counts)). A count has no order and no page: over HTTP `sort`, `arrived_since`, `arrived_until` and `cursor` are `400 invalid-filter`, and `limit` changes nothing.

```text
$ curl -s 'http://localhost:7070/v1/events/count?kinds=7&%23e=9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'
{ "format": "bigbrotr.count/1", "count": 409, "basis": "locator",
  "coverage": { "since": 1767225600, "until": null, "relays_covered": 1294, "relays_collected": 1482, "low_coverage": false },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · count kinds 7, 1 of #e · as of 2026-12-09 10:42:17 UTC · map 14 · imports 1 · config e67d23e7820c · schema 8 · relays covered 1,294 of 1,482 · bigbrotr query '{\"#e\":[\"9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b\"],\"kinds\":[7],\"sort\":\"created_at\"}' --count",
  "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "plan": "tags", "cost": { "rows": 16947, "ms": 43 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/events/count?%23e=9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b&kinds=7" } }
$ curl -s 'http://localhost:7070/v1/events/count?kinds=1&%23t=relays&since=2026-11&by=month'
{ "format": "bigbrotr.count/1", "count": 5210, "basis": "locator", "by": "month", "items": [ { "start": "2026-11-01", "count": 3987 }, { "start": "2026-12-01", "count": 1223 } ],
  "coverage": { "since": 1793491200, "until": null, "relays_covered": 1287, "relays_collected": 1482, "low_coverage": false },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · count 2026-11-01.., kinds 1, 1 of #t · as of 2026-12-09 10:42:17 UTC · map 14 · imports 1 · config e67d23e7820c · schema 8 · relays covered 1,287 of 1,482 · bigbrotr query '{\"#t\":[\"relays\"],\"kinds\":[1],\"since\":1793491200,\"sort\":\"created_at\"}' --count --by month",
  "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "plan": "tags", "cost": { "rows": 16947, "ms": 43 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/events/count?%23t=relays&kinds=1&since=1793491200&by=month" } }
```

**Two counts, two questions.** `/v1/events/count` counts the events of any filter that are stored now. [`/v1/stats/events`](#res-stats) has the events of each day or month up to the last closed day, by kind, NIP or family, from a table of the daily job: it is the one to cite, and it answers for the whole record inside every budget. One month has two numbers while its last events still arrive.

**How complete it is.** A number of stored events says nothing of the relays that were not read yet, so `coverage` stands beside it: `relays_collected` is the number of the relays that this installation read at any time since `since` (a session that was open then or later, live or history, or a try of collect to connect), `relays_covered` that of those whose history sessions covered 90 % of the time of the filter for each of its kinds, and `low_coverage` is true when they are fewer than 80 % of the first, and when no relay was read. A count has no `weighted_share` ([Denominators](#denominators)), whose months are closed ones: so a month that a few large relays refused can say "low coverage" in its statistics and not here. `since` and `until` are the first and the last second of the filter that history asks for; `until` is `null` when the time goes on to the request. It is the state now, from the sessions themselves, so it is there before the first closed day. `coverage` is `null` with a word in `missing` when history asks for nothing of that time (`not_collected`) or when its read does not fit the rows of the budget, or the time that the request has for it (`over_budget`: the count is given all the same), and `null` with no word for a filter with `ids` or `coordinates`, which asks for no time. `cite` is the line of [Citing a number](#cut) for a count, `null` when `count` is `null`. Without a token the number, its `coverage` and its `cite` are of the kinds that the request gets: the words of a count over every kind then say "kinds all but 4, 78, 1059, 30078", which its command cannot. Every surface prints one sentence (`CountDoc::said`): "stored here so far; 1 of 427 relays read for this month".

`basis` says how it was counted; the number is the same:

| `basis` | Counted | When |
|---|---|---|
| `distinct_ids` | whole ids | on the key of `events` (`authors` with `kinds`) and of `sightings` (`relay`, alone or with `kinds`), and on the bodies where nothing less can say it: `search`, `ids`, `coordinates`, a condition that the tables of the path leave to the body or to `sightings`, and a locator that still has the rows of events that a prune removed, until its rebuild has ended ([data.md#locators](data.md#locators)) |
| `locator` | the distinct keys of a locator: the second, the kind, and 8 bytes of the author and of the id (4 and 4 in `tags`) | every other filter |
| `statistics` | the days of `kind_day` ([statistics.md](statistics.md)) | whole days of kinds that are over the budget |
| `stored` | what the writers have counted, event by event, as they stored them: `stored` of [Status](#res-status) | no condition and no `by` |

Two events with one key of a locator count as one. By chance that is rare: the events of one author with one kind in one second differ in `tags` only by 4 bytes of the id, and the 178 M events of the test corpus have about 604 M such pairs (estimate, from 2 of its 16 parts), so 0.14 pairs with one key. For the authors of a filter 4 bytes are not enough (about 11,600 pairs at 10 M authors, [data.md#locators](data.md#locators)), so there `by_author` is a set of the path, and 8 bytes decide an author, as in the statistics.

- <a id="count-of-all"></a>**No condition: how many events are here.** A filter with no field, or with `limit` alone, is a question about the whole record, and reading it row by row would take the longer the more it holds. So its count is the number that the writers keep: `stored` of [Status](#res-status), the same one on the command, on `/v1`, on the home and on the archive relay, in ms at every size. A caller who does not get the restricted kinds ([Without a token](#without-a-token)) gets it less the events of these kinds, which one statement counts by the start of the key of `events`; `restricted_kinds` names them. The writers never subtract, so a record from which `prune` or `keep` removed an event is counted as with any filter, and so is one that nobody has counted. A restore counts the events that it brought back, so a month that it lost is not in the number ([data.md#recount](data.md#recount)). What collect or an import wrote last before it was killed is in no count of the writers, so the number can be lower by it. An empty list (`{"kinds": []}`) is `400 invalid-filter`, never the count of everything.
- **`by=day|month|kind`** adds `by` and `items`, the number of each group: `{"start", "count"}`, the first day of each UTC day or month of `created_at` with events, oldest first, or `{"kind", "count"}`, by kind. A group with no event is no item, and the items add up to `count`. An event dated after the year 9999 has no such date: these are the last item, with `start` `null`. More than 5,000 groups get `422 query-too-broad`, whose `fix` names a `by` or a field with fewer. A count that is `null` ([Event list](#res-events), `skipped_kinds`) has no `items`.
- **The whole range is estimated first**, and it is what the count takes from the budget. The engine holds each key in memory (about 120 bytes, [data.md#exact-counts](data.md#exact-counts)), so one statement takes at most 4,000,000 rows of the main table and 1,000,000 of each set: a longer range is halved, and the numbers of the parts are added, since an event has one `created_at`. A set costs one granule of each part for each author, however short the range, so with some hundred authors no second of it fits: then the bodies are counted.
- **The time.** After each statement the count compares the rows that are left, at its pace so far, with the time that is left. When they do not fit it ends there, not at the end of its time, and the refusal says about how many seconds the whole count needs (4 M keys took 0.9 s, measured at a load of 80 on 28 cores).
- **Over the budget** of rows or of time, the whole days of kinds come from `kind_day`: a filter with no field but `kinds`, `since` and `until`, whose `since` starts a UTC day and whose `until` ends one or is not given. The document then says up to which insert day it is complete and carries the cut: `"basis": "statistics", "complete_to": "2026-12-09", "cut": {…}` ([Citing a number](#cut)). It counts every event that arrived until that day, one that a prune removed since too. Every other filter is refused, and `fits` names a `since` that passes ([Errors](#errors)).

Why: ClickHouse does not remove duplicate rows in useful time (15 minutes after a replay, 74% of duplicate sightings and 99.8% of duplicate events were still there (measured)). A fast count of rows is wrong after any replay.

Tests: `one_count::events_are_one_count`, `party::a_count_of_all_is_the_number_of_status`, `count::says_how_complete`, `count::locator_equals_bodies`, `count::by_day_month_kind`, `count::whole_days_from_the_statistics`.

Release: v0.4 (core, `query --count`); v0.6 (HTTP).

<a id="resources"></a>
## Resources

Every resource is served from v0.6. The column "Data from" gives the release whose data the resource needs; a field whose data comes later is `null` until then.

| Method and path | Returns | Reads | Data from |
|---|---|---|---|
| `GET /v1` | the index: every route with its document, the links to the reference ([The index](#res-index)) | — | v0.6 |
| `GET /v1/resolve?q=…` | what an identifier is (an event, a coordinate, an author, a relay) and the link to its document ([The index](#res-index)) | the resolver of the core | v0.4 |
| `GET /v1/meta` | what this installation has: version, schemas, access mode, the configuration periods, enabled surfaces, the span of the record, the limits, statistics state | PostgreSQL, configuration | v0.3 |
| `GET /v1/events/{id}` | signed event, storage level, presence summary, the author's write relays, marks, references; `{id}` is an id or a coordinate | `id_index` or the `events` key | v0.3 (marks v0.4) |
| `GET /v1/events/{id}/relays` | every collected relay of the event with its presence word, its sightings and its proof | the `bb.*` lookup views | v0.3 |
| `GET /v1/events?…` | page of events, newest first or by arrival | by filter | v0.4 |
| `POST /v1/events/query` | the same, with a NIP-01 filter in the body | by filter | v0.4 |
| `GET /v1/events/count?…` | exact count of the events of a filter, and its basis | by filter | v0.4 |
| `GET /v1/relays?…` | page of relays with filters, and the counts of the registry | registry, `candidate`, `relay_status`, `check_day`, `docs`, `checks` (the countries), statistics | v0.3 (state, health, collection, `counts`); v0.4 (`events_30d`, `seen_on_no_other`); v0.5 (checks, `removals`, `sort=unexplained_share`) |
| `GET /v1/relays/count?by=…` | number of relays per state, health, network or country | registry, `check_day`, `docs`, `checks` (the countries) | v0.3 (`state`, `health`, `network`); v0.5 (`country`) |
| `GET /v1/relays/{relay}` | one relay | registry, `relay_status`, `sessions`, `alert_state`, `check_day`, `docs`, checks, statistics | v0.3; v0.4 statistics; v0.5 checks and removals |
| `GET /v1/relays/{relay}/-/sessions` | sessions of the relay | `sessions` | v0.3 |
| `GET /v1/relays/{relay}/-/checks` | checks of the relay over time | `checks` | v0.3 (`open`, `read`); v0.5 (every check) |
| `GET /v1/relays/{relay}/-/nip11`, `…/-/nip11/{sha256}` | NIP-11 document versions (`bigbrotr.nip11/1`), one version (`bigbrotr.nip11_doc/1`) | `docs` | v0.5 |
| `GET /v1/coverage?…` | history coverage of the collected relays, per relay or per month | `coverage_month`, `coverage_span`, registry | v0.4 |
| `GET /v1/authors/{pubkey}` | current profile, counts per kind, follows, declared relays with the outbox check, where events are found, events per month; rank with its run and the counts beside it, followers gained and lost | `current`, `deletion`, `author_kind`, `list_span`, `write_relay_span`, `author_relay`, `relay_declared`, `by_author`, `config_log`, `prune_log`, `sessions`, `checks`, `retention`, `sightings`; `rank`, `rank_runs`, `author_counts` | v0.4; `rank`, `counts`, `follows_change` v0.10 |
| `GET /v1/stats/events`, `/replication`, `/authors`, `/delay`, `/deletions`, `/overlap`, `/relays/{relay}` | one statistics question | the tables of [Statistics](#res-stats) | v0.4; `delay`, `arrival_delay` and `removals` v0.5 |
| `GET /v1/stats/author-volume?…` | authors per month and kind, NIP or family | `author_volume_month` | v0.4 |
| `GET /v1/stats/cited?…` | the most cited events of a day | `cited_day`, `id_index`, `events` | v0.8 |
| `GET /v1/stats/arrival-spread`, `/spot-checks`, `/deletion-compliance`, `/no-holder-left`, `/selective-absence` | one analytics question | the v0.8 tables of [Statistics](#res-stats) | v0.8 |
| `GET /v1/stats/relay-reach`, `/zaps` | relay reach; zap receipt amounts (unverified) | `relay_reach`, `zap_month`, `zap_signer_month` | v0.10 |
| `GET /v1/rank?…` | the keys of the newest converged run, by position, with the run; with `from`, an estimate from one key by walks | `rank`, `rank_runs`; `rank_edges` | v0.10 |
| `GET /v1/status` | state of the roles, the verdict, the setup gaps, lag, governor, memory, disk, backup, alerts (operator) | PostgreSQL status rows, `alert_state` | v0.3 |
| `GET /v1/status/hours?last=` | what the installation received and used over time, by hour, day or two weeks (operator) | `status_hour` in PostgreSQL | v0.3 |
| `GET /v1/config` | loaded configuration without secrets, derived values, hash per role (operator) | PostgreSQL, the file | v0.3 |
| `GET /v1/stats` | the statistics index: every question with its meaning, its parameters and its state ([The statistics index](#res-stats-index)) | the list of the core | v0.4 |
| `GET /v1/stats/summary?…` | the headline numbers over time, first and last as shown, and what changed ([The headline numbers over time](#res-stats-summary)) | `headline_log` | v0.4 |
| `GET /v1/kinds?…` | the kind registry with the storage level of this installation ([Kinds](#res-kinds)) | the registry of the build, configuration | v0.4 |
| `GET /openapi.json`, `GET /docs` | OpenAPI 3.1 schema, HTML reference | — | v0.6 |
| `GET /docs/problems` | the error types | — | v0.6 |
| `GET /docs/methods` | "How it is counted": one block per statistics question, printed from the list of the statistics index, one of the headline numbers and one of the ranking, so `links.methods` works on an installation with no way out | the list of the core | v0.6 |

Every resource has its page in [web.md#pages](web.md#pages), except `POST /v1/events/query` and `GET /v1/events/count` (their CLI twins are `bigbrotr query` and `bigbrotr query --count`; the event list page reads `/v1/events`), `GET /v1` and `GET /v1/resolve` (the universal box of the pages is the resolver), and `/openapi.json`, `/docs`, `/docs/problems` and `/docs/methods`, which are the reference itself.

**Every document of a public resource has a CLI twin, but for three.** `bigbrotr meta` prints `bigbrotr.meta/1`, `bigbrotr relay list --count-by <state|health|network|country>` prints `bigbrotr.relay_counts/1`, `bigbrotr relay show <relay> --nip11` prints `bigbrotr.nip11/1`, `bigbrotr kinds` prints `bigbrotr.kinds/1`, and `bigbrotr stats` with no question prints the statistics index. The three with no command are names of the HTTP surface: the index (`bigbrotr.index/1`), `resolve` (every read command takes any identifier itself) and one NIP-11 version (`bigbrotr.nip11_doc/1`). So the test `cli_equals_http` covers every other document of the public resources ([cli.md](cli.md)).

Release: per row ("Data from"); every resource over HTTP from v0.6.

<a id="res-event"></a>
### Event

```text
$ curl -si http://localhost:7070/v1/events/note1n5ku2g4lx5m8twwn5sx9cwfzsmsyg4pfdyel6tkej994tj5t7p4sp9yzg7
HTTP/1.1 200 OK
content-type: application/json
cache-control: public, max-age=60
vary: authorization, cookie, accept-encoding, origin
etag: W/"6b1e0c41d40f"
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
  "insert_day": "2026-11-28",
  "provenance": "all",
  "sightings": { "rows": 27, "first_seen_ms": 1795874591412, "first_live_ms": 1795874591412,
                 "by_method": { "live": 10, "req": 15, "neg": 2, "import": 0 } },
  "presence": { "at_ms": 1796812937104, "relays": 1482,
                "served": 24, "announced": 2, "absent": 1204, "gone": 1, "unknown": 252,
                "gone_by_cause": { "retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 1 },
                "unknown_by_reason": { "not_asked": 230, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0 } },
  "write_relays": { "relay_list": "5c1e88a0…a0b2", "list_created_at": 1790812911, "declared": 4,
                    "served": 3, "announced": 0, "absent": 1, "unknown": 0 },
  "marks": { "deletion_requested": false, "expired": false, "vanish_requested": false, "replaced": false },
  "marks_as_of_ms": 1796812937104,
  "deletion_request": null,
  "vanish_request": null,
  "versions": null,
  "references": { "cited_by_notes": 14, "reactions": 31, "reposts": 3, "zaps": 2 },
  "missing": {},
  "links": { "self": "/v1/events/9d2dc522…f06b", "relays": "/v1/events/9d2dc522…f06b/relays" }
}
```

- `{id}` accepts every id form of [Conventions](#conventions). An address (`naddr1…` or a percent-encoded `kind:pubkey:d`) returns the current version by the rules of [data.md#current-state](data.md#current-state), future rule included; an older version asked by its id has `marks.replaced: true`.
- `sightings` counts the sighting rows by method (source: `sightings` through `bb.sightings_of`). `first_seen_ms` is the first sighting of any method and source; `first_live_ms` is the first `live` sighting of this installation (`src = 0`), `null` when no relay sent it live. Only `first_live_ms` minus `created_at` is an arrival delay; under 2 s the CLI and web print "< 2 s" ([Conventions](#conventions)).
- `presence` counts the collected relays by presence word at `at_ms` ([Presence](#presence)); the four numbers add up to `relays`, and `unknown_by_reason` adds up to `unknown` (source: `bb.presence_of`). `gone` counts the relays among `absent` whose proof is a removal after they served the event, and `gone_by_cause` splits it by removal cause ([statistics.md#removal-causes](statistics.md#removal-causes)). Here one relay that served the event later stopped serving it, with no cause in the record: it is in `sightings` (`live`), counted `absent` and `gone` in `presence`, with the cause `unexplained`.
- `write_relays` answers the question a person has first: is the event on the relays where its author said they write? It reads the author's kind 10002 version that held at the event's `created_at` (the relays with no marker or the `write` marker; [statistics.md#write-relay-span](statistics.md#write-relay-span)), never the current one, and gives the presence word of the event on each. `relay_list` is the id of that version and `list_created_at` its `created_at`. It is `null` when no stored version held that time, or that version is stored at `meta`. A declared relay that is not collected counts `unknown`. Only the versions that this installation stored count, and the page says so. At v0.3 the core reads the versions from the `events` key (kind 10002, the author), with the rules of [data.md#current-state](data.md#current-state); from v0.4 it reads `write_relay_span`.
- `versions` counts every stored version of the event's coordinate ([data.md#current-state](data.md#current-state)), this one included, so it is never 0; the CLI prints it as "current version of 3" ([cli.md#event](cli.md#event)). It is `null` for a kind that is neither replaceable nor addressable.
- `references`: exact counts of stored events that cite this event with an `e` tag, through `tags`: `cited_by_notes` (kind 1 events that tag the id: replies, mentions and quotes alike, because the NIP-10 marker stays in the body), reactions (kind 7), reposts (kinds 6 and 16), zaps (kind 9735). They are counted inside the request budget; when a count does not fit, `references` is `null`, never an inexact number, and `missing` names it `over_budget`. It is `null` too while `tags` is incomplete ([Read paths](#read-paths)), with `not_measured`, and where one of these kinds is stored at `skip` or `meta`: `missing` then names it `not_collected` or `not_measured`. A kind that an earlier period stored at `meta` (the `levels` of `config_log`) counts as stored at `meta`: a raise leaves its rows without their tags ([config.md#change-level](config.md#change-level)). So does a kind of which an import stored an event at `meta`, or that a prune took to `meta`, whatever the levels of the periods ([data.md#import-meta-kinds](data.md#import-meta-kinds)). `prune --marked` takes no kind there: an event that it lowered cites no more, and the counts of the others stand ([data.md#marked-gone](data.md#marked-gone)). The counts are back once a refetch of the kind that started after all of these has ended with no event left at `meta` ([collect.md#refetch](collect.md#refetch)). An event that a prune removed counts until maintain has rebuilt `tags` ([data.md#prune](data.md#prune)).
- `insert_day`: the day on which this installation wrote the first copy, a date: the value of the column `insert_day` of `bb.event` and of the export ([data.md#events](data.md#events)).
- `deletion_request` and `vanish_request` (v0.4) say which request marks the event: `{"id", "created_at"}` of the newest valid request of the author, of two in one second the lowest id; `null` when there is none. A `deletion_requested` or `vanish_requested` that is not known leaves its request `null` too, with the same word in `missing`; a request that the statistics job read and that the record holds no more, or without its tags, is `null` with `not_measured` beside a mark that is `true`. Only the event document has them: an item of a list has the marks.
- `marks.deletion_requested`: a kind 5 by the same author targets it (`e` or `a`). `marks.vanish_requested`: a kind 62 of the author with `ALL_RELAYS` covers it; one that names relays counts only in the reads about those relays (rules in [data.md#current-state](data.md#current-state)). `marks.expired`: a NIP-40 `expiration` in the past. `marks.replaced`: a newer version of a replaceable or addressable event exists. The direct current-state path gives `replaced` from v0.3; the other marks are `null` before v0.4. **For one event `deletion_requested` and `vanish_requested` are read from the record as it is now**: a kind 5 of the author through `tags` by the id and the coordinate, a kind 62 by the key of `events`, and `deletion` for a request that the record holds no more. `marks_as_of_ms` is the arrival up to which these requests are read, so a `false` says nothing of a later one; it is `null` before the first epoch of collect. Every surface prints one sentence (`EventDoc::asked`): "its author asked for its deletion 2026-12-24 06:36:53 UTC, request 867a18da…fefc; 6 relays served it, and no removal is known" (`presence.served`, which is no answer that came after the request; with an `at` before the request the part after the semicolon is not there). Each mark is `null`, never `false`, when it is not known, and `missing` names it: with no request found, where the kind of the request (5 or 62) is stored at `skip` (`not_collected`) or `meta` (`not_measured`), or has rows at `meta` from an earlier period, an import or a prune, as for `references`; while `tags` is incomplete (`not_measured`); and where the read of the requests does not fit the budget, or more than 5,000 requests of keys that begin as the author name the event (`over_budget`). After a refetch of 5 or 62 they are known. An item of a list has its marks from `deletion` ([Event list](#res-events)). `bb.event` and the export carry `deletion_requested`, `expired` and `vanish_requested` ([data.md#views](data.md#views)); `replaced` is not a column there, because the current version is the read of `bb.current_*` and of the `addresses` path.
- Provenance `off` for the event's insert period: `"provenance": "off"`, `sightings`, `presence` and `write_relays` are `null`, and `missing` names each of them with `not_recorded` ([Missing words](#conventions)). The surface says "not recorded", never "0 relays". The insert period is read from `config_log` and the insert day: it is `off` when a row with provenance `off` holds some instant of that day (the newest row at or before the start of the day, or a row inside it) and no sighting of this installation (`src = 0`) was written on that day; a day with a change of provenance and a recorded sighting reads `all`.
- `event --scan --since D` ([cli.md#event](cli.md#event)) finds the body by a read of `events` from `D`, with no `id_index`. It runs under the limits of SQL, not under the budget of a resource read ([Budget](#budget)). The lookup views of sightings and presence read through `id_index`, so in a scan answer `sightings`, `presence` and `write_relays` are `null` with `not_scanned` in `missing`, and the text says "provenance not read: a scan gives the event only"; for a period with provenance `off` they are `not_recorded`, as by the id. Its marks and its `references` are those of the document by id.
- An id not in `id_index` while the index is incomplete ([Read paths](#read-paths)): `503 index-incomplete`; the same for an event found by its address whose sightings the index hides, because the sightings and the presence are read through `id_index`. With the index complete: `404 not-found`.

Release: v0.3 (CLI `event`: the event, the presence summary with `unknown_by_reason`, `first_live_ms`, the write relays at `created_at`); v0.4 (marks, references, `write_relay_span`); v0.5 (`gone`, `gone_by_cause`); v0.6 (HTTP).

<a id="res-event-relays"></a>
### Relays of an event

`GET /v1/events/{id}/relays` and `bigbrotr event <id> --relays` give one item per collected relay, in one shape: the presence word of the event on that relay, the sightings that say so, and the proof of an absence.

```text
$ curl -s 'http://localhost:7070/v1/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b/relays?presence=absent,unknown&limit=3'
{
  "format": "bigbrotr.event_relays/1",
  "at_ms": 1796812937104,
  "provenance": "all",
  "presence": { "relays": 1482, "served": 24, "announced": 2, "absent": 1204, "gone": 1, "unknown": 252,
                "gone_by_cause": { "retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 1 },
                "unknown_by_reason": { "not_asked": 230, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0 } },
  "items": [
    { "relay": "wss://relay.snort.social", "presence": "absent", "reason": null, "absent_as_of_ms": 1796224200000,
      "first_seen_ms": 1795874591902,
      "sightings": [ { "method": "live", "access": "anon", "import_id": null, "first_seen_ms": 1795874591902, "delay_ms": 902, "session": 81204340 } ],
      "transitions": [ { "change": "gone", "at_ms": 1796224200000, "session": 81630044, "cause": "unexplained" } ],
      "proof": { "transition": { "change": "gone", "at_ms": 1796224200000, "session": 81630044, "cause": "unexplained" } } },
    { "relay": "wss://atlas.nostr.land", "presence": "absent", "reason": null, "absent_as_of_ms": 1796302818004,
      "first_seen_ms": null, "sightings": [], "transitions": [],
      "proof": { "session": { "id": 81388120, "method": "neg", "access": "anon", "t_from": 1795824000, "t_to": 1795910400, "status": "ok", "ended_ms": 1796302818004 } } },
    { "relay": "wss://bitcoiner.social", "presence": "unknown", "reason": "not_asked", "absent_as_of_ms": null,
      "first_seen_ms": null, "sightings": [], "transitions": [], "proof": null }
  ],
  "missing": {},
  "next": "eyJrIjpbbnVsbCwid3NzOi8vYml0Y29pbmVyLnNvY2lhbCJdLCJmIjoiYzhhMWYwZTI3YjkzZDRhNiJ9",
  "plan": "id_index", "cost": { "rows": 31932, "ms": 48 },
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/events/9d2dc522…f06b/relays?presence=absent,unknown&limit=3" }
}
```

- **One item per collected relay**, with its presence word at `at` (the parameter `at`, a time value; the default is W). Every item has every key: `reason` is `null` but for `unknown`; `absent_as_of_ms` and `proof` are `null` but for `absent`; `first_seen_ms` is the first sighting of any method on the relay, `null` when there is none.
- **The order** is: the relays with a sighting first, by (`first_seen_ms` ASC, relay URL ASC); then the relays with no sighting, by relay URL. The cursor holds the key of the last item, `[first_seen_ms, relay URL]`, and `[null, relay URL]` for a relay with no sighting: `{"k":[null,"wss://bitcoiner.social"],"f":"c8a1f0e27b93d4a6"}` in the example, whose first item is the one relay with a sighting among the absent and unknown ones.
- `sightings` holds the evidence rows of the relay, one per method, access and import run, in the order of `first_seen_ms`: `method`, `access`, `import_id` (`null`: this installation), `first_seen_ms`, `delay_ms` (for a `live` sighting of this installation, else `null`), `session` (the session of the relay and method that was open at `first_seen_ms`; `null` when no session of this installation held it), and `alias` when the sighting came by an alias URL of the relay (the key is absent when it came by the relay's own URL). A relay that served the event and no longer returns it keeps its sightings beside its proof. A sighting row keeps no session ([data.md#sightings](data.md#sightings)): of the sessions of the relay (any URL of it) and method that were open then, `session` is one with the `access` of the sighting before another, then the one that started last. An imported sighting is never counted as this installation's first arrival. The relay of an alias URL is the canonical one of the versioned relay map ([data.md#canonical](data.md#canonical)). When the first sighting came by two URLs in one millisecond, it came by the relay's own.
- `transitions` are the `gone` and `back` rows of later audits ([collect.md#audit](collect.md#audit)), each with its `change`, its instant, its session and, for a `gone`, its removal cause, computed at read time ([statistics.md#removal-causes](statistics.md#removal-causes)). The list is empty before the audit (v0.5).
- `proof` of an `absent` item is one of three ([Presence](#presence)): `{"session": …}`, the closed session that covered the event's time without it; `{"transition": …}`, the `gone` row of a later audit; or `{"retention": …}`, the horizon below which the relay holds nothing: the `retention` row of the relay whose `[t_from, t_min)` holds the event's `created_at` ([data.md#transitions](data.md#transitions)), with `at_ms` (the end of its audit session), `session`, `access`, `t_from`, `t_min`, and `cause`, always `retention`. `absent_as_of_ms` is `ended_ms` of the session, or `at_ms` of the row. A relay with no sighting below its horizon never served the event: it is `absent`, not `gone`. A retention proof: `{"relay":"wss://relay.example.org","presence":"absent","reason":null,"absent_as_of_ms":1796480412000,"first_seen_ms":1795885502118,"sightings":[{"method":"req","access":"anon","import_id":null,"first_seen_ms":1795885502118,"delay_ms":null,"session":81266012}],"transitions":[],"proof":{"retention":{"at_ms":1796480412000,"session":81711502,"access":"anon","t_from":1793491200,"t_min":1795910400,"cause":"retention"}}}`.
- A `neg` sighting means "announced". A session whose announced ids were not served by id (unserved ids) above 1% of the relay's set and at least 10 is a `violation`; else it covers its window, or the part of it that it finished, counts them in `missing` and proves no absence of them ([collect.md#nip77](collect.md#nip77)).
- With no sighting that counts, the word comes from the closed sessions, and from v0.5 first from a removal in force ([data.md#presence](data.md#presence)). The reasons `refused` and `not_provable` come from the asked windows that did not cover, the `since` and `until` of each session's `filter`. These are the columns `asked_from` and `asked_to` of `sessions`, so the read opens a `filter` only for the sessions that covered the event's time or asked for it. It reads no table of a job: the words are the same before the job of a day and after it, and while the job fails.
- Parameters: `presence` (a list of the four words; the default is `served,announced`), `relay` (one relay URL, an alias too: the answer is the one item of that relay, whatever its word, so "is this event on relay R, and since when" is one request; it has no `next`, and it takes no `cursor`), `at`, `limit`, `cursor`. The cursor is bound to the event, to `presence` as the set of its words, and to `at` when it is given ([Pagination](#pagination)).
- The summary `presence` is the one of the event document, with `gone` and `gone_by_cause`.
- Provenance `off` for the event's insert period: `"provenance": "off"`, `items` empty, `presence` `null`, and `missing` names both `not_recorded`. With provenance switched off and on again, each period reports its own value.
- The SQL twins keep their two grains: `bb.presence_of(id, at)` gives the word and the proof per relay, `bb.sightings_of(id)` the evidence rows ([data.md#views](data.md#views)).

Test `event_relays_one_shape`: on the fixture of `presence_words_match_bb_presence`, every item of every page validates against one item schema with no alternative; the words and the proofs equal `bb.presence_of`, and the nested sightings equal `bb.sightings_of`; a walk of every page gives each collected relay once, the relays with a sighting first; `relay=<url>` gives one item for a relay of each word and `404 not-found` for a URL that is no collected relay.

Open: the read of the presence summary scans the windows of the closed history sessions of the collected relays (about 2.1 M rows per year of history, estimate). It is measured at the session count of the 7-day run of v1.0; the soak on staging reports it earlier.

Release: v0.4 (the query core and the CLI); v0.5 (the proofs by transition and by retention, `transitions`); v0.6 (HTTP).

<a id="res-events"></a>
### Event list

```text
$ curl -s 'http://localhost:7070/v1/events?authors=npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6&kinds=1,30023&since=1793491200&until=2026-12-09T10:57:17Z&limit=2'
{
  "format": "bigbrotr.events/1",
  "items": [
    { "event": { "id": "c25bcd77…ea93", "pubkey": "74b5e5ee…9742", "created_at": 1796724012, "kind": 1,
                 "tags": [], "content": "gm. backfill of 2023 done on my box", "sig": "…" }, "level": "full",
      "marks": { "deletion_requested": false, "expired": false, "vanish_requested": false, "replaced": false } },
    { "event": { "id": "9d2dc522…f06b", "pubkey": "74b5e5ee…9742", "created_at": 1795874591, "kind": 1,
                 "tags": [["t","nostr"],["t","relays"]], "content": "Ran the relay overlap numbers…", "sig": "…" }, "level": "full",
      "marks": { "deletion_requested": false, "expired": false, "vanish_requested": false, "replaced": false } }
  ],
  "skipped_kinds": [],
  "restricted_kinds": [],
  "missing": {},
  "marks_to": "2026-12-09",
  "until": 1796813837,
  "read_to": 1795874591,
  "next": "eyJrIjpbMTc5NTg3NDU5MSwiOWQyZGM1MjJiZjM1MzY3NWI5ZDNhNDBjNWMzOTIyODZlMDQ0NTQyOTY5MzNmZDJlZDk5MTRiNTVjYThiZjA2YiJdLCJmIjoiNDRlMGMxZjlhMmI3ZDM1NiJ9",
  "plan": "events_key", "cost": { "rows": 41145, "ms": 97 },
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/events?authors=74b5e5ee…9742&kinds=1,30023&since=1793491200&until=1796813837&limit=2" }
}
```

Ids and signatures are shortened here; the API always returns them in full.

```text
$ curl -s http://localhost:7070/v1/events/query -H 'content-type: application/json' \
  -d '{ "kinds": [1], "#t": ["relays"], "since": 1796083200, "limit": 2, "relay": "wss://relay.nostr.bg" }'
{ "format": "bigbrotr.events/1", "items": [ … ], "skipped_kinds": [], "restricted_kinds": [], "missing": {}, "marks_to": "2026-12-09", "until": 1796813879, "read_to": null, "next": null, "plan": "tags", "cost": { "rows": 16947, "ms": 43 }, "as_of_ms": 1796812937104, "links": { "self": null } }
```

The body is one filter, a JSON object with the keys of [Query encoding](#query-encoding), at most 64 KiB; `cursor` is a query parameter. One filter per request: a union of filters is the job of the archive relay.

- <a id="newest"></a>**An author can write any date**, so a list from the latest `created_at` on would begin with an event of the year 2100, when there is one. A list with no `until` ends 15 minutes after its request, at the end of that minute (start value: the clocks of authors differ). This is one rule of the core, so `GET /v1/events`, `POST /v1/events/query` and `bigbrotr query` give the same list with the same `next`. The page `/events` and its search end at the second of the request ([web.md#newest](web.md#newest)): its first screen is seen by everyone, and in 15 minutes there is room for whoever sets the clock ahead. `until` in the document is the end that the list was read with. The next pages keep it: the cursor holds it, as it holds a span ([Pagination](#pagination)). A filter with an `until` of its own ends there. A list has no such end, and `until` is `null`, with `ids` or `coordinates`, with `sort=arrived_ms`, and with a `since` later than that end. A count is of every event of its filter, whatever its date; so are an export, `bigbrotr sql` and the archive relay, as NIP-01 knows no such end. The pages and the command say how many events of the filter are dated later, with the filter that gives them: a `since` after that end and `until=18446744073709551615` ([web.md#newest](web.md#newest)). A `created_at` that no calendar writes is "after year 9999" on every surface.
- An item holds the signed event alone under `event`, as in the event document: a verifier takes it as it is. Beside it are `level` and `marks`, the four marks of the event document ([Event](#res-event)): `expired` from the tags of the event, the other three from `deletion` and `current` (`null` before v0.4). A mark by a request is `null` in the cases of the event document, and `missing` names it once for the page, as `items.marks.deletion_requested` or `items.marks.vanish_requested`. The statistics job writes these two tables for each closed insert day ([statistics.md](statistics.md)), so a request or a newer version that arrived today marks the items of a list after the job of the day has run. `marks_to` is the last insert day whose requests are in the marks of the page: a `false` holds up to it, and an item that arrived after it has `null` for the two marks by a request, with `not_yet` in `missing`. It is `null` before the first closed day and on a page with no item. One event has its marks as of now ([Event](#res-event)). `replaced` compares with the winner of `current`: an event that came after it is not replaced. A marked event stays in the list.
- `skipped_kinds` lists the kinds of the filter that `[collect.kinds]` stores at `skip` (`[]` when none, and for a filter with no `kinds`). When every kind of the filter is at `skip`, `items` is `null`, `next` is `null` and `missing` is `{"items": "not_collected"}`: the installation never asked for these kinds, so an empty list would read as "none exist". `/v1/events/count` answers the same way, with `count` `null`.
- `restricted_kinds` names the restricted kinds that the answer leaves out because the request has no token, and `restricted` the asked coordinates of such a kind ([Access modes](#without-a-token)); `[]` with a token.
- An item of a page by arrival carries `arrived_ms` after `marks` ([Following new data](#arrival)).
- A search answer (`search`, v0.9) adds `matching_at_most` to the page ([Text search](#search)). `/v1/events/count` of a search is exact, as every count.
- `with=relays` adds `relays` to each item: the sightings of the event, one row per relay and method (`relay`, `method`, `first_seen_ms`), by the first sighting, with no proof; the addresses of one relay, an access after AUTH and an import run make no row of their own. An event with no sighting has `[]`. One that arrived while provenance was `off`, by the rule of the event document, has `null`, and `missing` names it once for the page, as `items.relays`: `not_recorded`. Without `with` the key is absent. In the body of `POST /v1/events/query` it is the key `"with": ["relays"]`, and on the CLI `query --with relays`. It is one read on the `sightings` key for the events of the page, inside the estimate of the request, so a page whose sightings do not fit the budget ends before it is full, as one whose marks do not; with it the maximum `limit` is 100 (`400 invalid-filter` over it, and for another value of `with`). It selects no event, so a walk may change it and keep its cursor, and `/v1/events/count` refuses it. It is the one expansion of this API: there is no `fields` and no `include`. Why: the value of this record is "event and relay", and a feed that shows "seen on", or a study of some thousands of events, else makes one request per event. Estimate from one measure (452 events of one author read 579,810 `sightings` rows in 0.18 s): under 0.9 M rows and under 1 s for 100 events; measured before the tag `0.1.0` with the other read costs. A larger set is the export: the problem `query-too-broad` names the command (v0.4 in the query core and the CLI; v0.6 over HTTP).

Release: v0.4 (core, CLI `query`, `marks`, `skipped_kinds`); v0.6 (HTTP); v0.9 (`matching_at_most`).

<a id="res-relays"></a>
### Relays

`GET /v1/relays` also takes `relay=<relay URL>` (v0.6): the page then holds the one relay of that URL, or no item, with its `links.self`; it looks in the whole registry, unless `scope` is given too. A client that will not build a relay path by hand ([Relay paths](#relay-path)) asks the list; for a relay with no `%`, no IPv6 literal and no path segment `-`, the path is the URL with `://` written as `/`. For the full URL of a relay with `secret_path` it gives no item to a caller that is no `ops` token ([Access modes](#access)).

`GET /v1/relays` filters: `scope` (`collected`, default: the relays with `collected` true; or `known`: every relay of the registry, the collected ones included; with collect off `collected` holds no relay, [web.md#relay-list](web.md#relay-list)), `state`, `health`, `socket` (what the live socket of collect does: `probe`, `connected`, `backoff`, `refused`, `spent`, `revisit`), `network` (`clearnet`, `tor`, `i2p`, `loki`), `nip` (a NIP of `tested_nips` uses the tested value, any other NIP the declared value, [census.md#checks](census.md#checks)), `software`, `requires` (`auth`, `payment`: the relays whose `access.asks` holds it), `writes` (one or more words of `writes.word`), `q` (a part of the host, never of the path), `sort` (`events_30d`, `relay`, `open_p50_ms`, `last_check_ms`, from v0.5 `unexplained_share`: `removals.unexplained / removals.audited` of the last complete month, highest first, relays that are not audited last; and from v0.10 `reachable_share`: `reach.reachable_share`, highest first, relays not measured last), `limit`, `cursor`, `format=csv`.

```text
$ curl -s 'http://localhost:7070/v1/relays?scope=known&network=tor&limit=2'
{
  "format": "bigbrotr.relays/1",
  "matching": 693,
  "counts": { "collected": 1482, "known": 21604, "paused": 9, "refusing": 3, "candidates": 1184, "aliases": 27,
              "addresses": { "collected": 1103, "collected_cdn": 58, "known": 11870, "known_cdn": 476 } },
  "items": [
    { "relay": "ws://b4voatfe…ct52c63.onion", "network": "tor", "state": "active", "state_reason": "validated", "health": "up",
      "down_since_ms": null, "failing": null, "collected": true,
      "live": { "socket": "connected", "attempts": 0, "next_attempt_ms": null, "last_error": null, "refused_since_ms": null },
      "class": "nip77", "software": "strfry", "version": "1.0.4",
      "declared_nips": [1, 11, 40, 77], "tested_nips": [11, 77],
      "access": { "asks": [], "stated": [], "seen": [] },
      "writes": { "word": "kept", "age_s": 86412, "reason": null, "at_ms": 1796780112000 },
      "keeps": { "audited_ms": 1796771000000, "horizon_s": null, "observed_ms": null, "declared": [ { "time": 31536000 } ] },
      "declared_by": { "authors": 212, "events_share": 0.41, "as_of": "2026-12-08" },
      "dm_without_auth": null,
      "open_p50_ms": 1904, "last_check_ms": 1796812800000, "last_check_reason": null, "country": null, "cdn": null,
      "events_30d": 410204,
      "seen_on_no_other": { "month": "2026-11", "as_of": "2026-12-09", "events": 29534, "share": 0.072,
                          "declared": { "yes": 25012, "no": 3990, "unknown": 532 },
                          "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false },
      "removals": { "month": "2026-11", "retention": 0, "superseded": 9, "deleted": 2, "expired": 0,
                    "unexplained": 1, "back": 0, "audited": 380112, "unexplained_share": 0.0000026 },
      "history": { "t_from": 1717200000, "covered_share": 1.0, "last_status": "ok" },
      "reach": { "reachable_share": 0.971, "measured_s": 2505600, "unknown_s": 86400, "place": 88, "places": 641 },
      "missing": {},
      "links": { "self": "/v1/relays/ws/b4voatfe…ct52c63.onion" } },
    { "relay": "ws://mlzqqphw…te63hyzr.onion", "network": "tor", "state": "dormant", "state_reason": "down-7d", "health": "unknown",
      "down_since_ms": null, "failing": null, "collected": false, "live": null, "class": null, "software": "nostr-rs-relay", "version": "0.9.0",
      "declared_nips": [1, 11, 42, 77], "tested_nips": [11],
      "access": { "asks": ["payment"], "stated": ["payment"], "seen": null }, "writes": null,
      "keeps": { "audited_ms": null, "horizon_s": null, "observed_ms": null, "declared": null },
      "declared_by": { "authors": 0, "events_share": null, "as_of": "2026-12-08" }, "dm_without_auth": null,
      "open_p50_ms": null, "last_check_ms": 1796812740000, "last_check_reason": "timeout", "country": null, "cdn": null,
      "events_30d": null, "seen_on_no_other": null, "removals": null, "history": null, "reach": null,
      "missing": { "writes": "not_tested", "keeps.audited_ms": "not_audited", "dm_without_auth": "not_collected",
                   "events_30d": "not_collected", "seen_on_no_other": "not_collected", "removals": "not_collected", "history": "not_collected",
                   "reach": "not_measured" },
      "links": { "self": "/v1/relays/ws/mlzqqphw…te63hyzr.onion" } }
  ],
  "next": "eyJrIjpbIndzOi8vbWx6cXFw…",
  "plan": "relays", "cost": { "rows": 25272, "ms": 68 },
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/relays?network=tor&scope=known&limit=2" }
}
```

- **The list shows the checks of the last 30 days** ([Budget per request](#budget)). `last_check_ms`, `last_check_reason`, `cdn` and the addresses of `counts` come from the latest check in this window: the longest one of an item, that of NIP 42 in `tested_nips`, and longer than the census leaves an `active` or a `dormant` relay without a check (a day, or the 7 days of a `down` relay that collect reads, [census.md#cadence](census.md#cadence)). A relay that no check has reached for 30 days (one that is `blocked` or an `alias`, a relay beside one under the 403 rule, every relay after the census stood still) has `null` in the three fields, sorts last by its last check, and adds no address to `counts`. The document of the relay gives its latest check of any age (`latest`), and `-/checks` all of them.
- `matching` is the exact number of relays that match the filter (the registry is small). `counts` gives the registry totals, whatever the filter: `collected` and `known` (registry), `paused` (collected relays whose current run of refused rounds is shorter than 7 days: "waiting (rate limit)"), `refusing` (collected relays whose run is 7 days or more: "refuses this installation", [census.md#refusals](census.md#refusals)), `candidates` (rows of the candidate queue, PostgreSQL `candidate`), `aliases` (registry rows in state `alias`), and `addresses`: the distinct addresses that the latest `open` of the collected and of the known relays connected to, with the addresses in the CDN ranges counted apart (`*_cdn`; an overlay relay counts its host name; `null` while no such check has ended). The latest `open` of a relay is its newest census row of `checks` that ran (`ok` or `fail`; a `skip` did not run, an `unknown` is no relay evidence, a collect row is life-cycle evidence only), and its address is the one of that row, none when it reached no address; an address is in the CDN ranges by its newest such row. `relay_latest` holds no address: the counts read `checks`. A relay is a URL, so two URLs on one server are two relays; the address count is printed beside every relay count ([census.md#reading](census.md#reading)). The CLI footer of `relay list` prints `matching` and `counts`, nothing else.
- `collected` is true when collect reads the relay now: the collect role runs, the relay is `active`, and `[collect] relays` holds it (`"discovered"` holds every `active` relay; a list holds the relays it names). A relay known but not collected has `events_30d: null`, not `0`, and every field of the record `null` with `not_collected` in `missing`.
- `down_since_ms` is the first failed round of a `down` or a `dormant` relay after its last answer, `null` for any other relay. `failing` holds the failed checks of an `up` relay in the last 24 h, `null` with none: `{"failed": 2, "checks": 3, "since_ms": 1796807100000}` ([census.md#failing](census.md#failing)). `live` is the status that collect writes of the relay every 10 s ([flow.md#status](flow.md#status)), `null` for a relay that is not collected and has none: `socket` (its socket state, `probe` before the first status), the failed `attempts` in a row, `next_attempt_ms` (the end of the backoff, of the pause of a refused host, or of the wait of `spent` for the next new connection), `last_error` (the reason word of the last failure or refusal, which stays after a socket connects again) and `refused_since_ms` (the first refused round of the current run, [census.md#refusals](census.md#refusals)).
- `events_30d` is the number of events of the last 30 days (by `created_at`) that this installation saw on the relay, from `relay_day`. It depends on what this installation could read there (anonymous or with AUTH, the kinds it skips, a live socket or the daily revisit), so every surface labels it "seen by this installation".
- `seen_on_no_other.events` is the number of events of the last complete month seen on this relay and on no other collected relay (`seen_only_here`, [statistics.md#seen-only-here](statistics.md#seen-only-here)), restricted kinds left out; `share` is that number over the relay's events of the month; `declared` splits it by whether the author declares this relay as a write relay at `created_at` (`yes`, `no`, `unknown`: no stored list version tells). `relays_covered` says how many collected relays covered the month and could have held its events, `relays_collected` how many were collected, and `weighted_share` the same ratio weighted by events ([Denominators](#denominators)). With `low_coverage` true the surfaces print "low coverage". For a month that ended more than 30 days before the cut the surfaces add "other relays may have held these events before their retention". Both need provenance `all`.
- `software`, `version` and `declared_nips` are of the NIP-11 document of the latest `nip11` check of the last 30 days: `null` when that check gave no document, the document does not state them, or there is no such check, as for a relay that is silent for longer; `latest.nip11` of the relay has the latest one of any age.
- `access`, `writes`, `keeps`, `declared_by` and `dm_without_auth` are the [facts of a choice](#relay-facts), the same in the document of the relay.
- `removals` gives, for the last complete month before the last closed insert day, the copies that the relay stopped serving, by removal cause ([statistics.md#removal-causes](statistics.md#removal-causes)), the `back` transitions, and `audited`, the ids that the audit compared on the relay in that month, one pass per window (`relay_removal_month`, [statistics.md#relay-removal-month](statistics.md#relay-removal-month)). `unexplained` is the one cause that no rule of the protocol accounts for, and `unexplained_share` is the only share. With `audited` 0 (a paged relay, or one the audit never reached) `unexplained_share` is `null` and the surfaces print "not audited". A collected relay with no audit and no `gone` row has every count 0.
- `history` summarises the relay's `req` and `neg` sessions ([data.md#sessions](data.md#sessions)): `t_from` is the oldest `created_at` that they covered (`null` with none), `covered_share` the share of the window from `[collect] since` to now that they covered, `last_status` the status of the latest one of history. What they covered is by the rule of the `ok` windows of [Coverage](#res-coverage), one function for both, over every method and up to now in place of the end of `complete_to`: the written window of each closed session, also of one that did not end `ok`, as history never asks a covered window again, without the seconds that it read as saturated and without the removed months ([statistics.md#coverage](statistics.md#coverage)). The sessions of every address of the relay count. A revisit of the recent window ([collect.md#recent-walk](collect.md#recent-walk)) covers as any other session, but it is no history, and neither is a live recovery, which covers nothing: they give no `last_status`, and a relay with nothing else has `history: null`. With `since = "all"` the window starts at the oldest `created_at` that a session of the relay asked or covered, as in Coverage, so the share is never over 1. `covered_share` is `null` when nothing is asked for (`since = "none"`). `history` is `null` for a relay that is not collected or was never asked.
- **What is not there yet.** `events_30d` and `seen_on_no_other` are of the last insert day that the statistics job closed. Before the first one they are `null` with `not_yet`, as is `seen_on_no_other` until the job of the month has run for the last complete month; with a month that is not recorded they are `null` with `not_recorded`. A collected relay with no event in the 30 days has `events_30d: 0`; one with no event in the month has `seen_on_no_other: null` and no word, as it has no share. While a table is rebuilt its last good state answers. A value that changes between two pages is no error: the cursor holds the value and the URL of the last item, so that relay can come twice or not at all.
- `last_check_ms` is the time of the latest census check of the relay that ran (status `ok`, `fail` or `unknown`; a `skip` is not a check that ran), and `last_check_reason` the reason of that check when it is `fail` or `unknown`, `null` after an `ok`. So a relay in a refusal pause, whose checks are `skip` with reason `monitor` ([census.md#cadence](census.md#cadence)), shows its last check before the pause. `country` is the ISO 3166 code of the latest `geo` check of the address that the latest `open` connected to, `null` when not measured and for an address in the CDN ranges; this check can be older than the 30 days of the list, because an address is looked up when it is new and when the edition of the database changes ([census.md#checks](census.md#checks)); `cdn` names the provider of such an address ("behind CDN <provider>", [census.md#geo](census.md#geo)). The filter `country` takes one or more codes (v0.5).
- `open_p50_ms` is the median `ms` of the `ok` census `open` checks of the last 24 h (start value): TCP connect to upgrade, from this installation ([census.md#checks](census.md#checks)). `state_reason` is the reason of the latest state change (`down-7d` or `refused-30d` for a `dormant` relay).
- `declared_nips` is what NIP-11 states; `tested_nips` is what this installation saw work ([census.md#checks](census.md#checks)).
- `reach` (v0.10) is the relay's item of `/v1/stats/relay-reach` with the default read parameters: `reachable_share`, `measured_s` (`reachable_s + unreachable_s`) and `unknown_s`, and beside them `place`, the place of the share among the `places` relays of its network that have one (from 1; relays with one share have one place), also for a relay that collect does not read; `null` with `"missing": {"reach": "not_measured"}` when that item has no share, or when there is none, and with `not_yet` before the census has ended its first day (`relay_reach`, [statistics.md#relay-reach](statistics.md#relay-reach)).
- At v0.3 and v0.4 the census runs the `open` and `read` checks only: `health`, `open_p50_ms` and `last_check_*` are measured, and `tested_nips` holds 42 and 77 when seen; `software`, `version`, `declared_nips`, `country` and the facts of a choice are measured from v0.5.
- `format=csv` returns the same page as a file, one row per relay, by the one CSV rule of [Statistics](#res-stats) ("As a file, and against another period").

<a id="relay-facts"></a>
**The facts of a choice.** Who chooses a relay asks whether it lets a stranger in, whether it takes and keeps an event, and who names it. Each item of `/v1/relays` and the document of the relay have the same five fields, from one read of all the relays of the page. Every surface prints the words of this table and works out none.

| Field | Content | Words of a surface | When it is `null` |
|---|---|---|---|
| `access` | `stated`: what the `limitation` of the latest NIP-11 document states (`auth_required`: `auth`; `payment_required`: `payment`), `null` with no document in the last 30 days; `seen`: what its answers asked for (`auth`: the latest `read` check failed with `auth-required`, the connection got HTTP 401, or collect was refused an anonymous read; `payment`: `payment-required` for the latest `read` or `write` check, or HTTP 402), empty after a check that read the relay, and `null` after one that got neither: a relay that does not answer, or that refuses the read in other words, is not open; `asks`: what either of them holds | "open" with an empty `asks`, else "auth", "payment" or "auth, payment" | with `not_measured`: neither source asks for something, and no check read the relay, whatever its document says |
| `writes` | what the relay did with the event of the write probe in the last 30 days, `word` by the table of [census.md#write-probe](census.md#write-probe): `kept`, `gone`, `readable_late`, `not_readable` for the newest event that was read a day later (`age_s`: the seconds from the write to that read); without one, `stored`, `not_readable_yet` or `accepted` for the newest event; `refused` or `no_answer` when the newest write failed, whatever the events before it. `reason`: that of the newest `write` check, such as `blocked`, or `after-auth` for one that it took after a login. `at_ms`: the time of the check that the word rests on | "stored, kept 24 h", "stored, gone after 24 h", "stored, readable late", "accepted, not readable after 24 h", "stored", "not readable yet", "accepted", "refused", "no answer" | with `not_tested`: the probe is off, or made no write there |
| `keeps` | `audited_ms`: when an audit last compared the relay with the record (`sessions.compared`); `horizon_s` and `observed_ms`: the newest horizon that an audit found, how far back the relay reached at that time (`bb.retention_horizon`, the anonymous one first); `declared`: the `retention` of the NIP-11 document as it is stated | "90 d measured", "no limit seen" or "not audited", beside "365 d declared", "no limit declared", "1000 events declared" or "declared by kind" | an alias; `audited_ms` alone is `null` with `not_audited` |
| `declared_by` | `authors`: the authors whose current kind 10002 names the relay, seen there or not (`relay_list_stats`); `events_share`: the part of its (event, relay) pairs that come from them (`relay_declared`), `null` with no pair; `as_of` | "41,200 authors" | before the first run of the statistics (`not_yet`), or with no collect (`not_collected`) |
| `dm_without_auth` | `events`: the events of the kinds 4 and 1059 that the relay gave this installation, which is no party of them, with no AUTH, in the 30 insert days up to `as_of` (`restricted_served`) | "serves direct-message kinds without AUTH", only when it is there | it gave none; `not_yet` and `not_collected` as above |

`GET /v1/relays/count?by=state|health|network|country&scope=collected|known` returns the number of relays per value (`state` when `by` is left out), with the same filters as `/v1/relays`, and beside each number the distinct addresses of those relays (`addresses`, `addresses_cdn`), of those that a check has reached: both are `null` while no check of one of them has ended, as in the first minutes, because not known is no 0. A relay without a value (no `geo` check) counts under `null`; with `by=country` the relays on CDN addresses count under `"cdn"`, never under a country. The value of the most relays is the first item, and `null` the last. `total` is the relays that match, the sum of the items: with no filter but `scope`, the relays of the scope; `addresses` and `addresses_cdn` at the top are the distinct addresses of all of them (an address shared by two values counts once, so the items need not add up to it); `scopes` gives the total of each scope, `{"collected", "known"}`, whatever the filter. It is the source of the totals on the relay list, the home overview and the map page. The same registry and the same rows of `checks` as `counts` of `/v1/relays`, with the same addresses.

```text
$ curl -s 'http://localhost:7070/v1/relays/count?by=network&scope=known'
{ "format": "bigbrotr.relay_counts/1", "by": "network", "scope": "known",
  "items": [ { "value": "clearnet", "relays": 20911, "addresses": 11177, "addresses_cdn": 476 },
             { "value": "tor", "relays": 693, "addresses": 693, "addresses_cdn": 0 } ],
  "total": 21604, "addresses": 11870, "addresses_cdn": 476, "scopes": { "collected": 1482, "known": 21604 },
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/relays/count?scope=known&by=network" } }
```

Release: v0.3 (CLI `relay list`: state, health, collection, `collected`, `last_check_ms`, `counts` with `addresses` and `scopes`); v0.4 (`events_30d`, `seen_on_no_other`); v0.5 (checks, `removals`, `sort=unexplained_share`); v0.6 (HTTP); v0.10 (`reach`, `sort=reachable_share`).

<a id="res-relay"></a>
### Relay

```text
$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com
{
  "format": "bigbrotr.relay/1",
  "relay": "wss://relay.example.com", "relay_id": 204, "network": "clearnet", "state": "active", "state_reason": "validated",
  "health": "up", "down_since_ms": null, "failing": null, "seen_up_by": null,
  "collected": true, "class": "nip77", "page": 500, "aliases": ["wss://relay.example.com/inbox", "wss://relay.example.com/nostr"],
  "twin": "ws://relay.example.com", "alias_of": null, "alias_at_ms": null,
  "discovered": { "at_ms": 1710144171000, "source": "event" },
  "refused": { "last": "7d", "count": 0, "by": { "login": 0, "rate": 0, "payment": 0, "blocked": 0 },
               "login_ms": null, "last_ms": null, "paused_until_ms": null, "since_ms": null,
               "words": null, "answer": null },
  "limited": { "last": "24h", "count": 0, "answer": null },
  "pace": { "interval_s": 7200, "base_interval_s": 7200, "stretched": false, "host": "relay.example.com",
            "host_active_relays": 2, "host_ceiling_per_h": 10 },
  "live": { "socket": "connected", "revisit_reason": null, "sockets": { "live": 1, "history": 1 }, "session": 4118022, "since_ms": 1796790000000 },
  "received": { "last_24h": 544918, "total": 1733207, "rejected": 0, "announced": { "last_24h": 0, "total": 9104331 },
                "open_sessions": 1 },
  "alerts": [],
  "latest": {
    "open":  { "at_ms": 1796825112000, "status": "ok", "ms": 187, "family": "v4", "ip": "203.0.113.45", "cdn": null,
               "phases_ms": { "dns": 18, "tcp": 61, "tls": 72, "upgrade": 54 }, "tcp_v4": "ok", "tcp_v6": null },
    "read":  { "at_ms": 1796825112000, "status": "ok", "ms": 243, "events": 1 },
    "write": null,
    "nip11": { "at_ms": 1796824803000, "status": "ok", "software": "git+https://github.com/hoytech/strfry.git", "version": "1.0.4",
               "declared_nips": [1, 2, 4, 9, 11, 22, 28, 40, 70, 77],
               "limitation": { "max_limit": 500, "max_message_length": 131072, "auth_required": false,
                               "payment_required": false, "restricted_writes": false },
               "retention": [ { "kinds": [1, 7], "time": 7776000 }, { "time": 31536000 } ],
               "conformance_errors": [], "rule_version": 1 },
    "ssl":   { "at_ms": 1796817641000, "status": "ok", "verify": "ok", "not_after_ms": 1801180799000, "issuer": "Let's Encrypt" },
    "dns":   { "at_ms": 1796817641000, "status": "ok", "a": ["203.0.113.45"], "aaaa": [] },
    "http":  { "at_ms": 1796817641000, "status": "ok", "http_status": 101, "server": "nginx/1.26.2" },
    "net": null, "geo": null
  },
  "tested_nips": [11, 77],
  "access": { "asks": [], "stated": [], "seen": [] },
  "writes": null,
  "keeps": { "audited_ms": 1796771000000, "horizon_s": 7776000, "observed_ms": 1796771000000,
             "declared": [ { "kinds": [1, 7], "time": 7776000 }, { "time": 31536000 } ] },
  "declared_by": { "authors": 41200, "events_share": 0.62, "as_of": "2026-12-08" },
  "dm_without_auth": null,
  "latency": { "last": "24h", "checks": 48, "open_p50_ms": 188, "read_p50_ms": 240,
               "vantage": { "families": ["v4", "v6"], "geohash": "u0", "asn": 24940 } },
  "health_days": [ { "day": "2026-12-08", "rounds": 288, "answered": 283, "limited": 2, "failed": 0, "refused": 0, "unknown": 3,
                     "open_p50_ms": 186, "read_p50_ms": 238 }, … ],
  "open_success": { "last": "7d", "attempted": 84, "ok": 79, "limited": 2, "refused": 0, "unknown": 3 },
  "reach": { "reachable_share": 0.992, "measured_s": 2505600, "unknown_s": 86400, "place": 214, "places": 19804 },
  "asked": { "day": "2026-12-09", "connections": 31, "requests": 412, "history_bytes": 17400000, "refusals": {} },
  "collection": { "events_30d": 38204117,
                  "seen_on_no_other": { "month": "2026-11", "as_of": "2026-12-09", "events": 152816, "share": 0.004,
                                      "declared": { "yes": 98204, "no": 50112, "unknown": 4500 },
                                      "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false },
                  "removals": { "month": "2026-11", "retention": 0, "superseded": 2611, "deleted": 340, "expired": 41,
                                "unexplained": 112, "back": 12, "audited": 1220400,
                                "unexplained_share": 0.000092 },
                  "arrived_first": { "month": "2026-11", "as_of": "2026-12-08", "events": 1204118, "first": 410220, "share": 0.341 },
                  "history": { "t_from": 1609459200, "covered_share": 0.98, "last_status": "ok" },
                  "days": [ { "day": "2026-11-12", "events": 1302118 }, … ] },
  "missing": { "writes": "not_tested" },
  "as_of_ms": 1796825190104,
  "links": { "self": "/v1/relays/wss/relay.example.com", "checks": "/v1/relays/wss/relay.example.com/-/checks",
             "nip11": "/v1/relays/wss/relay.example.com/-/nip11", "sessions": "/v1/relays/wss/relay.example.com/-/sessions" }
}
```

- One resource, not a page: no `items`, no cursor, always `as_of_ms`.
- `relay_id` is the number of the relay in the registry, which logs and notifications print in place of the URL and which a relay argument of the CLI takes ([cli.md#grammar](cli.md#grammar)).
- The check fields (`latest`, `tested_nips`, `latency`, `open_success`) are defined in [census.md](census.md#reading); this file adds `collection`, `refused`, `limited`, `pace`, `live`, `received`, `alerts`, `aliases`, `twin` and `alias_of`. The text of `relay show` prints these fields and the two keys that the command alone has, `now` and `collect` ([cli.md#relay](cli.md#relay)), and nothing else ([One document per object](#documents)). `latest` has one entry per check type: the newest census row of the type that ran (a `skip` did not run), of the relay, of its host (`dns`), of its host and the port of its URL (`ssl`), or of the address that its newest `open` reached (`net`, `geo`); `net` and `geo` are `null` when no database was given: the client tells "not measured" from "no value". Check status and reason words are those of [census.md](census.md) (`ok`, `fail`, `skip`, `unknown` with a reason from a closed list). A phase not reached is `null`, never `0 ms`. Host-level checks (DNS, TLS, address, location) are shared by every relay of the host.
- `refused` says each no of the relay. `by` counts them in 7 days by what the relay wants, in the checks of the census and in the sessions of collect: `login` (HTTP 401, `auth-required:`, `restricted:`), `rate` (HTTP 429, 503 with a `Retry-After` header, `rate-limited:`), `payment` (HTTP 402, `payment-required:`), `blocked` (HTTP 403 and 451, `blocked:`); a session of collect keeps no word for `payment` and `blocked`, so these two come from the checks. `login_ms` is the last time that the relay asked for a login in the place of an event, `null` when it gave something since: then nothing of it can be read without one. `count` has the times that the relay refused the connection of this installation in 7 days (HTTP 401, 402, 403, 429 or 451 on the upgrade, 503 with a `Retry-After` header, `CLOSED rate-limited:`, a rate `NOTICE`; [census.md#refused](census.md#refused)), the pause in force, and `since_ms`, the first refused round of the current run (`null` when the last round was not refused). `words` is the one rule of [census.md#refusals](census.md#refusals): `paused` (run shorter than 7 days: "waiting (rate limit)"), `refuses` (7 days or more: "refuses this installation"), `refuses_daily` (7 days or more of HTTP 403 alone: the same words, and the relay gets one connection a day), `bot_protection` (the same with `cf-mitigated` on each 403: "blocked by the CDN's bot protection"), `null` with no run. `answer` is the last refused answer with its kept headers (`{"http_status": 429, "retry_after": "600", "server": "nginx", "cf_mitigated": null, "via": null}`). A refusal never changes `health` ([census.md#life-cycle](census.md#life-cycle)); the surfaces print the refusal line of [census.md#reading](census.md#reading).
- `down_since_ms` and `failing` are those of [Relays](#res-relays). `seen_up_by` is the number of other monitors that saw a `down` relay up in the last 24 h, `null` for any other relay ([census.md#seen-by](census.md#seen-by)).
- `state_reason` is the reason of the latest state change; a `dormant` relay has `down-7d` or `refused-30d`, and the surfaces print "dormant (refused since <date>)" for the second.
- `latest.nip11.limitation` and `latest.nip11.retention` are the NIP-11 fields as the relay states them (`null` when absent): a declared policy, shown beside what this installation measured. Each holds the keys that the relay states and no other: `limitation` the fields of [census.md#checks](census.md#checks) that the census extracts, and a `retention` entry its `kinds`, `time` and `count`, a stated `null` kept. `latest.net` holds `ip` (the address that `open` used), `asn`, `as_org`, `prefix` and `edge`; `latest.geo` holds `ip`, `country` and `cdn`. `latest.geo` of an address in the CDN ranges has `country: null` and `cdn`, and `latest.net` labels its ASN "edge network" (`"edge": true`). `latest.ssl.issuer` is the organisation of the issuer, else its common name. A fact of a certificate or of an address that is not stored yet is `null`. Every entry of `latest` has `at_ms` and `status`, and `reason` and `reason_text` when the status is not `ok` (a `write` `ok` after AUTH keeps the reason `after-auth`); both are absent after an `ok`.
- `limited` counts the `limited` rounds of the relay in the last 24 h ([census.md#health-evidence](census.md#health-evidence): new connections failed or were refused while a socket of this installation got answers), with `answer`, what the new connection of the last one got, as its `checks` row keeps it: `reason`, `http_status` (with the reason `http`) and `retry_after` (`{"reason": "http", "http_status": 503, "retry_after": null}`); `answer` is `null` with `count` 0. The surfaces print the `limited` line of [census.md#reading](census.md#reading) when `count` is above 0.
- `pace` gives the interval of the `open` + `read` check of this relay and the facts that set it ([census.md#host-part](census.md#host-part)): `interval_s`; `base_interval_s`, the interval that [census.md#cadence](census.md#cadence) gives the relay by itself (1800 for an `active` relay that is `up`, 7200 while the socket of collect delivers, the step of the retry ladder for a `down` one, 86400 for a `dormant` relay and for an `active` one under the 403 rule); `stretched`, true exactly when the line of the host holds the check back, so `interval_s` is above `base_interval_s`; `host`, the host whose connections the budget counts; `host_active_relays`, its `active` relays; `host_ceiling_per_h`, the part of the census in the new connections of a host in an hour: 10, or 50 where collect does not run (it does not hold these checks on a host of the user, [collect.md#own-hosts](collect.md#own-hosts)). The surfaces print the pace line of [census.md#reading](census.md#reading) when `stretched` is true. A `down` relay that collect reads keeps its `pace`: the census makes no check of its own for it, and collect's reconnects are its `open` + `read` rows ([census.md#cadence](census.md#cadence), [collect.md#backoff](collect.md#backoff)). Its `base_interval_s` is the larger of 900 and the nominal wait after the relay's last failed connection: `core::retry::failure` of the failures of that run and the time from the first of them to the last, with no spread (900 in the first hour of the run, then 3600, then 21600). The run is the failed connections to the relay of both roles in a row, the `open` + `read` checks of the census and the connections of collect, up to that connection and with no answered connection between them. Each connection is judged alone, as a fresh connection of the census with no live socket and no earlier answer (the code: `failed_run`, through `relay_state::judge`): it is answered when its `REQ` got a valid answer, and failed when its `open` failed with a relay reason that is no refusal ([census.md#refusals](census.md#refusals)) or its `REQ` got no valid answer within the read timeout (10 s) ([census.md#health-evidence](census.md#health-evidence)). So no connection of the run is `limited`, and a refused or unknown connection, as a round stored `unknown`, neither counts nor ends the run. Its time is the `at` of its `open` row. So the reconnect that passes 24 h holds 21600, not the 3600 that ended at it, and a relay that collect begins to read when it is `down` keeps the value that the census's checks gave it. An answered reconnect ends the run and does not change the value: while the relay is `down`, until the census judges that round ([census.md#life-cycle](census.md#life-cycle)), `pace` holds the value of the run that just ended. Its `interval_s` is the interval of its host where that is longer, as a `down` relay stands in the line of the host too. 900 is the largest wait of the first hour, so the value holds through the doubling steps of that hour. The stale rule of [Conventions](#conventions) does not read `pace`: for a `down` relay it takes at least 6 h, the last step of the ladder, because the relay list reads no failure run. collect's own ladder starts again at 2 when it begins to read the relay or restarts, so its wait is never longer than this value. `pace` is `null` for a relay with no `open` + `read` rounds: an alias, a blocked relay, and a relay outside `[collect] relays` ([census.md#scope](census.md#scope)).
- `live` is the collect side of the relay at the time of the read: `socket`, its socket state from its `relay_status` row ([data.md#postgresql](data.md#postgresql)); `revisit_reason`, why that state is `revisit`: `live_budget` or `address_cap` ([collect.md#relays](collect.md#relays), rule 3), `null` in every other state; `sockets`, the live and history subscriptions open to it, counted from its open sessions (the `sessions` rows with `ended = 0`; at most one of each per relay, [collect.md#limits](collect.md#limits)); `session` and `since_ms`, the id and start of its open live session. `session` is `null` when no live session is open; `live` is `null` for a relay that is not collected.
- `received` counts the copies that the relay sent, from its closed sessions ([data.md#sessions](data.md#sessions)); a session is counted when it ends, and `open_sessions` says how many are not counted yet, so a 0 beside an open session is no answer of the relay: `last_24h`, the `found` of its `live` and `req` sessions that ended in the last 24 h; `total`, the `found` of all its `live` and `req` sessions (sessions are never pruned); `rejected`, the sum of `rejected` over all its sessions (bad signatures, out of filter, skipped kinds). `announced` holds the `found` of its `neg` sessions, `last_24h` and `total` the same way: ids that a NIP-77 set listed (audit passes included), which the relay did not send, so they are counted apart and never as copies. An open session counts when it ends. No field says which events reached this installation first from this relay: no table keeps it.
- `alerts` lists the alert facts about this relay, each with `name`, `since_ms` and `value`: from v0.3 the firing rules of [flow.md#alerts](flow.md#alerts) whose subject is this relay (`SeenOnNoOtherHigh` from `relay_status.seen_on_no_other`, `ListedRelayDown` from its rounds); from v0.5 the census facts of [census.md#reading](census.md#reading) (the certificate expiry from `latest.ssl`, a changed NIP-11 document from `-/nip11`). `[]` when there is none.
- `write` holds the three facts of the write probe (`retained`, `accepted`, `stored`) when the probe is on ([census.md](census.md#write-probe)): each is the latest row of its check type (`retained`; `write` for `accepted`; `stored`) with `at_ms`, `status`, `ms`, `probe_event` and `probe_age_s` (the age of the event that `retained` found, `null` for the other two), and `null` when that check has no row yet. `stored` alone does not say what the relay keeps: the surfaces read `stored` and `retained` of one `probe_event` together, by the table of [census.md#write-probe](census.md#write-probe).
- `access`, `writes`, `keeps`, `declared_by` and `dm_without_auth` are the [facts of a choice](#relay-facts), and `reach` is that of [Relays](#res-relays), also for a relay that collect does not read.
- `open_success` gives counts (census rounds attempted, ok; `limited`, refused and unknown left out of any judgement), never an uptime percentage. One round every 30 min (start value) gives 336 rounds in 7 days. `latency` gives the medians of the census checks of 24 h, from this installation; reachable time over days is `/v1/stats/relay-reach`. `latency.vantage` says where these values are measured from, from the latest `rounds` row ([census.md#canary](census.md#canary)): `families`, the address families whose canary passed (v0.3); `geohash`, the 2-character geohash of `[census.publish] vantage` (`rounds.vantage`, `null` when unknown or turned off); `asn`, the AS number of the egress address (`rounds.vantage_asn`, `null` without `asn_database`); the place and the AS are filled from v0.5. The surfaces print it as "v4 and v6 · g u0 · AS 24940" ([census.md#reading](census.md#reading)).
- `asked` is what this installation asked of the relay on the current UTC day, from the relay's status row ([data.md#postgresql](data.md#postgresql)): `day`, `connections` (`conns_day`: the new connection attempts of every role and of the CLI), `requests` (`requests_day`), `history_bytes` (`served_today`), and `refusals` (`refusals_day`, by answer: an answer that this build does not know keeps its own name); `null` for an alias and for a relay with no count of that day. `relay show` prints it as the line `asked`; the relay page takes it with the review of the web pages. Why: it is the answer to a relay operator who asks what an installation does to a relay ([census.md#operators](census.md#operators)), and the one place where the installer reads it.
- `health_days` gives the last 30 closed UTC days of the relay from `relay_health_day` ([data.md#census-derived](data.md#census-derived)), one item per day with the rounds of that day by outcome (`answered`, `limited`, `failed`, `refused`, `unknown`, which add up to `rounds`; a round of [census.md#health-evidence](census.md#health-evidence), so a relay whose collect socket delivers has one round per 5-min slice, 288 a day) and the daily medians `open_p50_ms` and `read_p50_ms`; a day with no round is absent from the list, and the surfaces draw it as "census stopped: unknown". `[]` with no stored day, `null` for an alias and before v0.5.
- `collection` comes from the statistics tables, which need provenance `all`, and from the sessions: `events_30d` (seen by this installation) and `days` (new (event, relay) pairs per `created_at` day, the last 30 days, a day with none left out) from `relay_day`; `arrived_first`, of the events of the last complete month that the relay delivered live, those of which the first live arrival at this host came from it (`relay_first`, [statistics.md#relay-first](statistics.md#relay-first)), `null` with no such event: the time holds the network distance from this host, so it is no measure of speed; `seen_on_no_other` and `removals` as in [Relays](#res-relays), with the NIP-11 `retention` that the relay declares beside `removals.retention` ([census.md#checks](census.md#checks)); `history` from the sessions, the same object as in the relay list. A part that is not there has its word in `missing` under its path (`collection.events_30d`, `collection.days`, `collection.seen_on_no_other`, `collection.removals`, `collection.arrived_first`), by the rules of the list. The object is `null` for a relay that is not collected.
- `aliases` lists the addresses that the relay map counts under this relay, a twin that is an alias of it included. `twin` is the URL that differs from this one only in the scheme ([census.md#url-rules](census.md#url-rules), R3) when it is a relay of the registry that is not an alias, else `null`; the surfaces print "same host also as <twin>".
- The path of an alias address returns that address with `"state": "alias"`, `"alias_of"`, `"alias_at_ms"` and no measurements: the objects that the document always has hold their empty form, so a reader needs no second shape: `refused` and `open_success` with their windows and every count 0 and every time `null`, `limited` with count 0, `latest` and `latency` with no check (`null` values), `pace` `null` and `tested_nips` `[]`. `alias_of` is the URL of the target that the registry keeps for the alias ([census.md#alias-row](census.md#alias-row)), and `alias_at_ms` the time of the last decision (`alias_at`: a test, an import, or `relay alias`); both are `null` for every other state.

```text
$ curl -s 'http://localhost:7070/v1/relays/wss/relay.primal.net/-/checks?type=open&since=1796688000&limit=2'
{
  "format": "bigbrotr.checks/1",
  "relay": "wss://relay.primal.net",
  "items": [
    { "type": "open", "round": 1748, "status": "ok", "ms": 71, "family": "v4", "ip": "203.0.113.45", "cdn": null,
      "phases_ms": { "dns": 3, "tcp": 20, "tls": 29, "upgrade": 22 }, "events": null,
      "probe_event": null, "probe_age_s": null, "software": null, "version": null, "declared_nips": null,
      "limitation": null, "retention": null, "conformance_errors": null, "rule_version": null, "http_status": null,
      "server": null, "a": null, "aaaa": null, "verify": null, "not_after_ms": null, "issuer": null, "asn": null,
      "as_org": null, "prefix": null, "edge": null, "country": null, "at_ms": 1796812803000 },
    { "type": "open", "round": 1746, "status": "fail", "reason": "timeout", "reason_text": "no TCP connect in 10 s",
      "ms": null, "family": null, "ip": null, "cdn": null,
      "phases_ms": { "dns": 12, "tcp": null, "tls": null, "upgrade": null }, "events": null,
      "probe_event": null, "probe_age_s": null, "software": null, "version": null, "declared_nips": null,
      "limitation": null, "retention": null, "conformance_errors": null, "rule_version": null, "http_status": null,
      "server": null, "a": null, "aaaa": null, "verify": null, "not_after_ms": null, "issuer": null, "asn": null,
      "as_org": null, "prefix": null, "edge": null, "country": null, "at_ms": 1796809203000 }
  ],
  "next": "eyJrIjpbMTc5NjgxMjQwMzAwMF0sImYiOiI3ZDNlMmE5MGM0YjFmNjU4In0", "plan": "checks", "cost": { "rows": 24125, "ms": 37 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/relays/wss/relay.primal.net/-/checks?type=open&since=2026-12-08T00:00:00Z&limit=2" }
}
```

`…/-/checks?type=&since=&until=` lists the checks of the relay and of its host, of the `ssl` rows only those of the port of its URL. An item carries the fields of its check type with the names of `latest`: an `open` row `family`, `ip`, `cdn` and `phases_ms` (a phase not reached is `null`, never `0 ms`), a `read` row `events`; from v0.5 a `write`, `stored` or `retained` row `probe_event`, `probe_age_s`, a `nip11` row `software`, `version`, `declared_nips`, `limitation`, `retention`, `conformance_errors`, `rule_version`, an `http` row `http_status`, `server`, a `dns` row `a`, `aaaa`, an `ssl` row `verify`, `not_after_ms`, `issuer`, a `net` row `ip`, `asn`, `as_org`, `prefix`, `edge`, a `geo` row `ip`, `country`, `cdn`; on a row of another type they are `null`. `bigbrotr relay show <url> --checks --since 30d` prints the same page, and it is the source of the 30-day health trend of the relay page ([web.md#relay](web.md#relay)). `…/-/nip11` lists the versions of the NIP-11 document, one item per body, over every address that the relay map counts as the relay: the SHA-256 of the body, and the first and the last time that the relay gave it; the one it gave last comes first, and a relay with none has a page with no item. A caller who sees no secret path gets nothing that such an address gave ([Access modes](#access)): a document can name the URL it came from. `…/-/nip11/{sha256}` is one version: `document` is the parsed JSON, or `null` with the body in `raw` when it is not valid JSON; `fetched_ms` is the last time that the relay gave it; a body that only another relay gave is `404 not-found`. `…/-/sessions?method=&status=&since=&until=` lists sessions with `id`, `method`, `access`, `t_from`, `t_to`, `started_ms`, `ended_ms` (`null` while the session is open), `found`, `missing`, `status` (the statuses of [collect.md#sessions](collect.md#sessions), `inconsistent` and `refused` included).

```text
$ curl -s 'http://localhost:7070/v1/relays/wss/relay.primal.net/-/sessions?limit=2'
{
  "format": "bigbrotr.sessions/1",
  "relay": "wss://relay.primal.net",
  "items": [
    { "id": 81402215, "method": "neg", "access": "anon", "t_from": 1795824000, "t_to": 1795910400,
      "started_ms": 1796302790118, "ended_ms": 1796302818004, "found": 1204, "missing": 0, "status": "ok" },
    { "id": 81266077, "method": "req", "access": "anon", "t_from": 1793491200, "t_to": 1795824000,
      "started_ms": 1795885500016, "ended_ms": 1795885711940, "found": 41022, "missing": 0, "status": "ok" }
  ],
  "next": "eyJrIjpbMTc5NTg4NTUwMDAxNl0sImYiOiI1YTBjOWUyZDQxYjc4ZjMzIn0", "plan": "sessions", "cost": { "rows": 33819, "ms": 99 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/relays/wss/relay.primal.net/-/sessions?limit=2" }
}
```

```text
$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com/-/nip11
{ "format": "bigbrotr.nip11/1", "relay": "wss://relay.example.com",
  "items": [ { "sha256": "1f0c7d5e9a3b48c2d6e1f4a7b0c39d82e5f6a1b4c7d0e3f69285a4b7c0d3e6f1",
               "first_fetched_ms": 1796302803000, "last_fetched_ms": 1796824803000 },
             { "sha256": "b7e2409c5d18f36a2c9e7b1d4f0a8356c1e9d27b5a4f8063e2d1c7b9a5f40e38",
               "first_fetched_ms": 1793538003000, "last_fetched_ms": 1796299203000 } ],
  "next": null, "plan": "checks", "cost": { "rows": 24125, "ms": 37 }, "as_of_ms": 1796825200000,
  "links": { "self": "/v1/relays/wss/relay.example.com/-/nip11" } }
$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com/-/nip11/1f0c7d5e9a3b48c2d6e1f4a7b0c39d82e5f6a1b4c7d0e3f69285a4b7c0d3e6f1
{ "format": "bigbrotr.nip11_doc/1", "relay": "wss://relay.example.com",
  "sha256": "1f0c7d5e9a3b48c2d6e1f4a7b0c39d82e5f6a1b4c7d0e3f69285a4b7c0d3e6f1", "fetched_ms": 1796824803000,
  "document": { "name": "relay.example.com", "software": "git+https://github.com/hoytech/strfry.git",
                "supported_nips": [1, 2, 4, 9, 11, 22, 28, 40, 70, 77], "version": "1.0.4" },
  "raw": null,
  "links": { "self": "/v1/relays/wss/relay.example.com/-/nip11/1f0c7d5e9a3b48c2d6e1f4a7b0c39d82e5f6a1b4c7d0e3f69285a4b7c0d3e6f1" } }
```

Release: v0.3 (CLI `relay show` with `live`, `received`, `asked`, `alerts`; `--sessions`, `--checks` with the `open` and `read` checks); v0.4 (`collection` from the statistics tables); v0.5 (every check, `-/nip11`, `removals`, the census alert facts, `health_days`, the place and AS of `latency.vantage`); v0.6 (HTTP).

<a id="res-author"></a>
### Author

`GET /v1/authors/{pubkey}` (hex, `npub1…`, `nprofile1…`): the current kind 0 (winner of `current`), the number of stored versions, counts per kind with their storage level (`author_kind`), first and last `created_at`, the follow count (`follows`), the declared relays of the current kind 10002 (`relay_list`), the relays where the author's events are found (`author_relay`), and the outbox check: for each declared relay, the share of the author's events of the last 90 days that the relay was expected to hold and was seen holding. `bigbrotr author <pubkey>` prints this document; the author's events are `bigbrotr query --authors <pubkey>`.

```text
$ curl -s http://localhost:7070/v1/authors/npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
{
  "format": "bigbrotr.author/1",
  "pubkey": "74b5e5ee…9742",
  "profile": { "id": "1c0f…a2d9", "created_at": 1795012003, "versions": 4,
               "content": "{\"name\":\"mara\",\"about\":\"…\",\"nip05\":\"mara@example.org\"}", "level": "full" },
  "events": { "total": 1840, "first_created_at": 1672531201, "last_created_at": 1796724012 },
  "marked": { "deletion_requested": 21, "vanish_requested": 0, "expired": 2, "replaced": 37 },
  "kinds": [ { "kind": 1, "events": 1203, "level": "full" }, { "kind": 7, "events": 590, "level": "meta" }, … ],
  "follows": 412,
  "restricted_kinds": [],
  "one_time_key": false,
  "last": "90d",
  "relay_list": [ { "relay": "wss://relay.damus.io", "marker": "", "seen": 54, "expected": 61, "share": 0.8852459016393442, "reason": null, "declared_since": 1672531201 },
                  { "relay": "wss://inbox.example.org", "marker": "read", "seen": null, "expected": null, "share": null, "reason": "not_declared_for_writes", "declared_since": null },
                  { "relay": "wss://paid.example.net", "marker": "write", "seen": 0, "expected": 0, "share": null, "reason": "not_covered", "declared_since": 1780272000 } ],
  "found_on": [ { "relay": "wss://relay.damus.io", "events": 1771, "declared": true, "declared_share": 0.62, "first_insert_day": "2026-10-02" }, … ],
  "months": [ { "month": "2026-11", "events": 61 }, … ],
  "rank": { "rank": 25, "score": 3.1e-6, "position": 20518,
            "run": { "run": 412, "as_of": "2026-12-09", "seeds": ["npub1qtvl…7dze", "npub1xapj…cnde", …], "seeds_hash": "be68…fa61", "nodes": 6728225,
                     "listed": 6420574, "dangling": 527115, "edges": 50676898, "passes": 80, "converged": true } },
  "counts": { "as_of": "2026-12-09", "followers": 1873, "muted_by": 12, "reports_recd": 3, "reports_sent": 0,
              "notes": 1203, "replies": 101, "reactions_recd": 4210, "first_created_at": 1672531201 },
  "follows_change": { "since": "2026-11-09", "gained": 41, "lost": 9 },
  "complete_to": "2026-12-09",
  "missing": {},
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/authors/74b5e5ee…9742" }
}
```

- `rank` (v0.10) is the scaled rank (0 to 100), the score and the position of the newest converged run ([statistics.md#rank](statistics.md#rank)); the run is always printed with the number: its cut, its seeds, and the coverage of the graph (`nodes`, `listed`, `dangling`, `edges`). It is `null` with, after it, a `rank_state` (a key of the document only then) of `"no_seeds"` (no `[rank] seeds`), `"no_converged_run"`, `"over_memory_bound"`, or `"not_in_graph"` (the key follows no one and no one follows it, or it is a one-time key by its events that are not of a restricted kind). A run that does not converge changes nothing here: `rank` stays the one of the newest converged run, and with no converged run at all the state is `"no_converged_run"` ([statistics.md#rank](statistics.md#rank)). The example run is the run of the 10 test seeds of [statistics.md#rank-seeds](statistics.md#rank-seeds) on the test corpus graph.
- `counts` (v0.10) are measured, at the cut of the same run: `followers` (in-edges of the run's graph; for a key outside it the lists at that cut that name it: none, but for a key that was a one-time key then), `muted_by` (the public kind 10000 lists of that day that name the key, [statistics.md#list-span](statistics.md#list-span)), reports received and sent, `notes` (every kind 1 event), `replies` (a part of `notes`), reactions received and the first `created_at` (`author_counts`, [statistics.md#author-counts](statistics.md#author-counts)). They exist with no seeds, and with seeds and no converged run, too: then their cut is the last closed day and `followers` comes from the open rows of `list_span`. A count over a kind that the installation does not store with its tags, today or in a period that left rows, would be too low: it is `null`, and `missing` has its path (`counts.followers`), `not_collected` or `not_measured` as for `follows`. A part that passes the budget of the request, the counts or `follows_change` of a key with very many followers, is `null` with `over_budget`, and the rest of the document stands. Both are `null` with `not_measured` for a one-time key, which is in no author statistic, and with `not_yet` before the first closed day. While every event of the key came after the last closed day, its `notes`, `replies` and `reports_sent` are `null` with `not_yet`: 0 would read as the number of now; what others wrote of the key is counted up to `as_of`. An event that `prune --marked --to meta` lowered takes only what it carried ([data.md#marked-level](data.md#marked-level)): the keys that a lowered list named have a follower less, `follows` of its author is `null` with `not_measured`, and nothing else is `null` for it. `author_counts` keeps what it counted until it is built again ([statistics.md#rebuild](statistics.md#rebuild)); from then on `notes`, `replies`, `reactions_recd`, `reports_recd` and `reports_sent` leave the lowered events out, as those of a kind at `meta`.
- `follows_change` (v0.10): the followers that the key gained and lost in the 30 days (start value) up to `complete_to`, by the `created_at` of the lists, from `list_span` ([statistics.md#list-span](statistics.md#list-span)); only the kind 3 versions this installation stored count. It is `null` where `counts.followers` is not known. A list that is stored without its tags is no loss for the keys of the list before it, and the list after it is no gain.
- `complete_to` is the last insert day that the job has closed for every table of the document (`author_counts`, `author_kind`, `author_relay`, `current`, `deletion`, `list_span`, `relay_declared`, `write_relay_span`); the counts of the statistics tables are of its end. [Below](#outbox-cut): what the outbox check reads at its end, and what as it is at the request. It is `null` before the first closed day; then `events`, `kinds` and `found_on` are `null` too, and no relay of `relay_list` has its counts.
- `profile` is `null` when no kind 0 is stored; `follows` and `relay_list` are `null` when no kind 3 or kind 10002 is stored at `full` or `lean`. The three come from `events`, by the key of the author, so they are the current versions at the time of the request, also of an author of today; the read takes the arrivals of the newest 64 versions of a kind, and of more only when none of these counts ([data.md#current-state](data.md#current-state)), so an author with many versions costs little more than one with few. `missing` ([Missing words](#conventions)) names them `not_collected` when the kind is at `skip` and none is stored, and `not_measured` when the current version is stored at `meta`. The outbox check of `relay_list` is of the last closed day: a relay that it does not have yet has null counts with the reason `not_yet`. A part that is `null` only because the author has none of its kind has no word.
- `events` and `kinds` come from `author_kind`, so an author whose events all came after the last closed day has `null` in both, `not_yet`. `kinds` has the most events first; its `level` is the level of the stored event of the kind with the latest `created_at`, `null` when a prune removed that event after the count. The events of kinds 445 and 1059 of a key that has other kinds too are in neither, nor in `months`.
- `events` counts the published events ([Published or standing](#published-standing)), and `marked` says how many of the same events carry each mark now, by the rules of [data.md#current-state](data.md#current-state): the author asked to delete it, by its id or its coordinate; the author asked every relay to vanish at or after it; its `expiration` is in the past; the author published a newer version. An event can carry several marks, so they add up to no total, and none is taken off `events`: a surface prints "1,840 published, 21 of them with a deletion request". A request by another author marks nothing. The marks grow with the events of the author, so like `months` they are `null` alone, with `over_budget`, when they do not fit the request; without a closed day they are `null` with `not_yet`. `deletion_requested` or `vanish_requested` alone is `null` when the requests (kind 5 or 62) were at some time stored without their tags (`marked.deletion_requested` in `missing`): the count would be too low.
- `found_on` is `null` with `not_recorded` when an event of the author, up to `complete_to`, was first written on a day with provenance `off`, the rule of a month that is not recorded ([Statistics](#res-stats)): nothing says which relays held that event, so each count would be too low. It is `null` with `not_measured` for a one-time key, whose pairs no table holds, and with `not_yet` before the first closed day and with `events`. It has the relays with the most events first.
- `one_time_key` is true when every stored event of the key is of a kind that a fresh key signs each time (445, 1059): such a key is not an author, and it is in no author statistic ([statistics.md#author-kind](statistics.md#author-kind)). The document still shows its kinds.
- **The outbox check** (`seen`, `expected`, `share` of an item of `relay_list`, over the span `"last": "90d"` of the document), for each relay R of the current `relay_list` with no marker or `write`, computed directly for this one author: `expected` counts the author's events with `created_at` in the last 90 days (`by_author`) whose kind is not in the `restricted` set and that a relay still has to hold (the current version, neither deleted nor expired: [below](#outbox-counted)), for which R was a declared write relay at `created_at` (the list version of that time, [statistics.md#write-relay-span](statistics.md#write-relay-span)), which arrived after provenance was last off (`config_log`), which no prune has removed (`prune_log`), which a session of R proves (`sessions`: were it not there, the presence of the event on R would be `absent`, [data.md#presence](data.md#presence)), and whose `created_at` is not below a retention horizon of R (`retention`). `seen` counts those of them with a sighting on R (the `sightings` key). `share = seen / expected`. When `expected` is 0 the share is `null` and `reason` says why: `not_collected` (also a write relay known only from an import: no session of this installation reads it), `not_recorded` (the events arrived while provenance was off, so no relay was written down), `removed` (a prune or `keep` removed those events or their months, so what the relay held is not known), `not_covered` (no session proves what R holds of those events: a refused or live-only relay, AUTH to read, an event that R announced and did not serve), `below_retention`, `no_events` (the record holds no event of the last 90 days that names it as a write relay and that it still has to hold), or `not_declared_for_writes` (a `read` relay). Why each condition: a relay the installation did not cover, that keeps less than 90 days, or that dropped an old version, would read as a low share for reasons that are not the author's client.
- `found_on` comes from `author_relay` and needs provenance `all`. `declared` says whether the current `relay_list` holds the relay; `declared_share` is the share of the relay's (event, relay) pairs that come from authors who list it (`relay_declared`, [statistics.md#relay-declared](statistics.md#relay-declared)). The web page lists a relay that the author does not declare and that holds 90% or more of the author's events only when its `declared_share` is at least 0.5 (start value): an aggregator, or an inbox relay that other clients write replies to (NIP-65), holds an author's events because other people's clients send them there.
- `months` counts the author's events per `created_at` month through `by_author`, inside the request budget. Its rows grow with every event of the author, and it is the last read of the request. So over the rows, the memory or the time of the budget it alone is `null`, with `over_budget`, and the rest of the document stands. One other read grows so: where provenance was ever `off`, `found_on` reads the author's rows of `events` for the days of their first write, and over the budget the whole document is `422 query-too-broad`. While `by_author` is incomplete ([Read paths](#read-paths)) it is `null` with `not_measured`.
- `declared_since` in an item of `relay_list` (v0.4): the `created_at` of the first stored list version, of the current run of versions, that names the relay: seconds of the author's clock, from `write_relay_span`, which the outbox check reads already. It answers "since when do I declare this relay" among the versions that this installation stored. It is `null` for a relay with the `read` marker: that table holds the write relays.
- `first_insert_day` in an item of `found_on` (v0.4): the first insert day on which this installation saw an event of the author on the relay, a date, from `author_relay`: "first seen there", to the day. A time to the millisecond would more than double that table.
- An author with no stored event: `404 not-found` (with the index complete).

**The outbox check in SQL.** The core runs one statement, `crates/query/sql/outbox.sql`, for one author at the cut, the end of the day `complete_to`. The window is the 90 days (start value) before the cut: an event dated after it, or that arrived after it, is not in it. The statement gives one row per relay of the current `relay_list`, with the events that pass each test and every one before it; the core makes `reason` and `share` of them. Each relay is read as its canonical relay: `relay_list`, `write_relay_span`, `sessions`, `checks`, `retention` and `sightings` name addresses, and the statement maps them through `relays` and the relay map ([data.md#canonical](data.md#canonical)).

The read stays bounded for an author with many events. `author_kind` gives the kinds of the author. The statement then reads `events` by its key (kind, pubkey, created_at) with the full pubkey, so a `pk8` collision adds no event. It reads `sightings` by its key `(created_at, id)`, `checks` by its key (type, host, relay, at), `current` by its key (kind, pubkey, d) with the coordinates of the window, `deletion` by its key (tk, target) with the author and, when `author_kind` has a kind 5 of the author, the ids and the coordinates of the window, and the other tables by their relay or pubkey key. The registry and `prune_log`, which are small, it reads whole. The core gives it the last insert day without provenance, from a read of `config_log`. So the rows read grow with the author's events of the 90 days and with the sessions and the checks of its relays, not with the record. A read over the budget gets `422 query-too-broad` ([#budget](#budget)). Measured on synthetic rows, 8 write relays, with 10.2 M rows in `deletion`, 21.1 M in `current` (the test corpus has as many) and 35.7 M in `sightings`: an author with 16,000 events in the window, about as many as the largest author with a relay list of that corpus (estimated from a sixteenth of it), and 1,920 requests to delete among them: 45.1 M rows, 77 MiB, 0.9 s; 9.3 M of these rows are of `deletion`, which such an author reads almost whole, because an id is anywhere in its key. An author with 215,600 versions of 100,000 coordinates and no request: 36.7 M rows, 527 MiB, 5.6 s.

<a id="outbox-counted"></a>**Which events the check counts.** A relay does not have to hold every event that it got. It keeps the current version of a replaceable event and drops the others (NIP-01), and it may drop what the author deleted (NIP-09, NIP-62) and what expired (NIP-40). So the check counts an event only when R still has to hold it, the rule of [README.md#claims](README.md#claims). These events are in neither number, as those of a `restricted` kind, also when R holds them. The rules are those of [data.md#current-state](data.md#current-state):

| Not counted | Rule |
|---|---|
| a version that is not the current one | the kind is replaceable or addressable, and `current` has another version as the winner of the coordinate, or none. A version dated more than 86,400 s after its arrival never wins, so it does not count |
| a deleted event | a kind 5 of the author names its id (`e`), or its coordinate (`a`) with a `created_at` at or after that of the event. A kind 5 takes no other kind 5 out |
| an event before a request to vanish | a kind 62 of the author has a `created_at` at or after that of the event: with `ALL_RELAYS` on every relay, with a list of relays only on those that it names, by any address of them |
| a request to vanish (kind 62) | always, on every relay |
| an expired event | its `expiration` is in the past at the request |

A deletion request (kind 5) counts, as any other event: NIP-09 says that relays "SHOULD continue to publish/share the deletion request events indefinitely". Only a request to vanish at or after it that holds for R (NIP-62 deletes "including NIP-09 Deletion Events") or its own `expiration` takes it out. A request to vanish (kind 62) does not count: NIP-62 says only that relays "MAY store" it "for bookkeeping", and a client sends one with a list only to the relays of the list, so a missing one proves nothing.

When the current version is deleted or expired, no older one takes its place: nothing of that coordinate counts. An event that a prune removed skips the first row, because `current` may no longer have its coordinate: test 3 below takes it out, so its reason stays `removed`.

| Case | What the check counts |
|---|---|
| Five profile versions and one note in the 90 days; R holds the newest version and the note | 2 of 2. With every version counted it was 2 of 6, and neither the author nor the relay did anything wrong |
| The same, and R holds an older version but not the newest | 1 of 2: the newest version is not on R |
| A note, or the current version, was seen on R; later its author asked to delete it, or it expired | it leaves both numbers, and the request (kind 5) counts as an event of its own. The sighting stays in the record |
| A new relay list and a new profile on one day: in the morning a kind 10002 names R1, at noon a kind 0 follows, in the evening a kind 10002 names R1 and R2 | R1: the profile and the evening list. R2: the evening list. The morning list does not count, but it still says where the profile of noon belongs: a version holds from its `created_at`, not from its day |
| A request to vanish that names R, then a new note | on R the note; on the other relays also the events before the request, and on none the request |

**What a reader sees when nothing is expected:** `expected` 0, `seen` 0, `share` `null` and the `reason`, which a surface prints in words, never "0 of 0" or "0%". An author whose events of the window are all out, such as expired ones or those before a request to vanish, has `no_events`: "no event of the last 90 days that this relay has to hold".

**Limits.** Only the versions and the requests that the record holds count. When a newer version or a request to delete reached R and not this installation, or a prune removed it here (`--id`, `--import`, `--kinds` with 5 or 62), the older event stays in `expected` and reads as a miss. So does a deleted event where kind 5 or 62 is stored at `skip` or `meta`, because its targets are not known, and the current version on a relay that replaced it by one dated in the future.

Each event that counts passes six tests, in this order:

1. declared: R is a write relay of the version that held at `created_at` (`write_relay_span`);
2. recorded: it arrived on an insert day after the last one on which provenance was off for some time (`config_log`): without provenance no sighting says which relays held it;
3. kept: no row of `prune_log`, done or running, removes it by the rule of [data.md#presence](data.md#presence): by its month (`months`, `provenance`, `keep`), its kind, its author or its id. The record no longer says which relays held it;
4. covered: a closed `req` or `neg` session of R (any access) proves it by the rule of [data.md#presence](data.md#presence). `created_at` is in the window that the session covered and in no saturated second, the filter does not skip the kind, and in a `neg` session R did not announce the event without serving it (`unserved`; no event is proved by a session with more such ids than its row lists);
5. expected: no `retention` row of R has `t_from ≤ created_at < t_min`;
6. seen: a sighting of the event on R, with any method and any source.

So a miss, an event that is expected and not seen, is one whose presence on R is `absent`, and an event of an `unknown` presence is never a miss (test `author::a_miss_is_an_absence`). An absence is not always a miss: a replaced version can be `absent` from R, and the check does not count it. Test 4 reads `sessions` and not `coverage_span` for this: the spans do not hold the ids that a relay announced and did not serve, and after an alias is undone they keep the windows of the other address until their rebuild.

<a id="outbox-cut"></a>**What is read at the cut, and what as it is at the request.** The events, the versions of the list, the sessions and the checks are those up to the cut. The prunes, the starts of collect (`config_log`), the horizons, the sightings, `current` and `deletion` are read as they are at the request, also the rows after the cut, and an event has expired or not at the instant of the request: each of them can only take a miss away, but for the prune of the limits above. So two answers with one `complete_to` can differ in `seen`, `expected`, `share` and `reason`. Why the sessions have the cut: while the next day is open, its sessions are in the record, and the events of that day, which they gave, are not counted yet.

Why test 3: a prune takes the sightings and leaves the sessions. `prune --provenance` keeps the events, so each of them would be declared, covered and not seen: a false miss. A prune by kind, author or id takes the events too, but they can arrive again ([config.md#prune](config.md#prune)), from another relay than R. An event that a prune removed is expected on no relay, also not on one that has given it since: those that did not come back would not be counted, so the share would be too high.

`reason` is decided in this order. The first row that holds wins:

| Order | `reason` | Holds when | `expected`, `seen` |
|---|---|---|---|
| 1 | `not_declared_for_writes` | the current list gives R the `read` marker | `null` |
| 2 | `not_collected` | no session of R was open between the window start and the cut, and no check of collect (`method` 128 or more) is in that time: the 90-day form of `relays_collected` ([statistics.md#coverage](statistics.md#coverage)) | `null` |
| 3 | `null` | `expected > 0`; then `share = seen / expected` | the counts |
| 4 | `no_events` | no event that counts has R as a declared write relay | 0 |
| 5 | `not_recorded` | such events exist, and each arrived before provenance was on for good | 0 |
| 6 | `removed` | recorded events exist, and a prune or `keep` removed each or its month | 0 |
| 7 | `not_covered` | kept events exist, and no session of R proves one of them | 0 |
| 8 | `below_retention` | covered events exist, and all are below a horizon of R | 0 |

A relay of the current list that the check of the last closed day does not have, because the list came after that day or no day is closed, has `not_yet` in place of all of these but the first: the next daily job checks it, and `expected` and `seen` are `null`.

Why this order: rows 1 and 2 are facts of the relay. They hold for every author, so they come first. Rows 4 to 8 follow the tests of `expected`: the reason names the first test that left no event, so each word is true. For example, `not_covered` for an author with no events there would say that events exist outside the covered windows, and that is false. A relay that is not collected has no covered window in the 90 days, because a session that covers a time in the window ends after that time. So row 2 never hides an expected event.

The current kind 10002 version is an event of its author too. So each write relay that a current version of the window names is expected to hold at least that version, when a session of the relay covers its time. `no_events` for a relay of the current list needs a current version that is older than 90 days, or that its author asked to delete, or that expired.

The listing rule of `found_on`, in SQL. The web lists a relay that the author does not declare and that holds 90% or more of the author's events (start value) only when its `declared_share` is at least 0.5 (start value). The share held is the `author_relay` pairs of the relay over the author's events in `author_kind`, kind 1059 left out in both. `author_relay` is keyed by `pk8`, so a `pk8` collision adds the pairs of the other key ([statistics.md#author-relay](statistics.md#author-relay)).

```sql
-- found_on of author {P}: where its events are, and whether the web lists an undeclared relay
WITH (SELECT sum(n) FROM bigbrotr.author_kind WHERE pubkey = {P} AND kind NOT IN bigbrotr.one_time_kinds) AS total
SELECT a.relay AS relay, a.events AS events, a.events / total AS held_share,
       a.relay IN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)
                   FROM bigbrotr.relay_list AS l INNER JOIN bigbrotr.relays AS r ON r.url = l.url
                   WHERE l.pubkey = {P}) AS declared,
       if(d.events = 0, NULL, d.declared / d.events) AS declared_share,
       declared OR held_share < 0.9 OR ifNull(declared_share, 0) >= 0.5 AS listed_on_web  -- 0.9, 0.5: start values
FROM (SELECT relay, sum(n) AS events FROM bigbrotr.author_relay FINAL
      WHERE pk8 = toFixedString(substring({P}, 1, 8), 8) GROUP BY relay) AS a
LEFT JOIN bigbrotr.relay_declared AS d ON d.relay = a.relay
ORDER BY events DESC, relay;
```

The test `outbox_share_direct` ([statistics.md#claim-tests](statistics.md#claim-tests)) runs the read on a real engine and holds each row against the value computed by hand. Beside the cases of the claim, its fixture has a relay that only the second list names, a kind that a covered window skips, a saturated second, an event and a sighting that came after the cut, an alias address (it counts for its canonical relay), another key with the same `pk8` (not counted), a relay with only a census check (`not_collected`), a relay that refuses reads (`not_covered`), a relay with all events below a horizon (`below_retention`), a second author whose only event of the window is kind 4 (`no_events`), and a month whose sightings a prune removes. The cases of [the events that count](#outbox-counted) have their own tests: `author::expected_is_the_current_version`, `author::deleted_and_expired_leave_both_numbers`, `author::vanish_counts_by_its_relays`. `author::a_miss_is_an_absence` asks the check and the presence for the same events on the same relays, over every reason of the presence rule and each way in which a prune names events. The tests show what the statement computes; its cost at size is with the read, above.

Release: v0.4 (CLI); v0.6 (HTTP).

<a id="res-stats"></a>
### Statistics

Statistics resources are named by the question, with readable columns. The storage tables behind them ([statistics.md](statistics.md)) were designed for the job per insert day (grain, signed deltas, prefixes); the query core maps each question to its tables, so a table can change its grain or split without a change of the resource. The CLI command `bigbrotr stats <question>` prints the same document, one document per command.

| Resource | CLI | Answers | Columns of an item | Storage behind it | Data from |
|---|---|---|---|---|---|
| `/v1/stats/events` | `stats events` | events per day or per month, by kind, NIP or family | `start`, the key of `by`, `events`, `received_bytes`, per month `disk_bytes`; `params.period` (`day` or `month`), `params.by`; per month `coverage` (kind-less) | `kind_day`, `coverage_month` | v0.4 |
| `/v1/stats/replication` | `stats replication` | on how many relays the events of a month were seen holding at any time; with `count_by`, how many held them at the last audit, or over how many distinct content groups | `month`, `kind`, `as_of`, `events`, `relays_mean`, `relays_p50`, `relays_p90`, `one_relay`, `one_relay_share`, `buckets` (`{relays_min, relays_max, events}`, both included); the document's `count_by`; per month and kind `coverage` | `replication` (`count_by=seen_at_any_time`, the default), `replication_month` (`held_at_last_audit`, `content_groups`), `coverage_month` | v0.4; `held_at_last_audit` v0.5 |
| `/v1/stats/authors` | `stats authors` | daily, weekly and monthly active authors, exact; the one-time keys apart | `start`, `authors`, `two_days`; `params.period` (`day`, `week`, `month`); per month `coverage` (kind-less); the document's `one_time_keys` | `active_authors`, `coverage_month`, `author_dist`, `author_cohort` | v0.4 |
| `/v1/stats/author-volume` | `stats author-volume` | how many authors signed an event of a kind, a NIP or a family in a month, how the events are spread over them, and how many did nothing else; the kinds of one-time keys (445, 1059) left out | `month`, `as_of`, the key of `by`, `authors`, `events`, `in_no_other`, `top10_share`, `top100_share`, `top1000_share`, `buckets` (`{events_min, events_max, authors, events}`); per month `coverage` (kind-less) | `author_volume_month`, `coverage_month` | v0.4 |
| `/v1/stats/cited` | `stats cited` | the events that the most different authors referred to on one insert day, the most authors first, then by id | `id`, `authors` (those of `params.reference`), `replies`, `quotes`, `reactions`, `reposts`, `zaps`; `event`, `level` and `marks` as in [Events](#res-events) | `cited_day`; the bodies by `id_index` and `events` | v0.8 |
| `/v1/stats/delay` | `stats delay` | how long after `created_at` events first arrive live, by kind, kind 1059 left out; the late first live arrivals by class | `month`, `kind`, `events`, `events_live`, `p50_s`, `p95_s`, `buckets` (`{from_s, to_s, late, events}`: `from_s ≤ delay < to_s`; `to_s` 0 with `from_s` `null` for arrivals before `created_at`), `late` (`no`, `unclassified`, `sync`, `backdated`); the document's `not_recorded` | `delay_first`, `kind_day` | v0.5 |
| `/v1/stats/deletions` | `stats deletions` | how many deletion (NIP-09) and vanish (NIP-62) requests there are, and how many current events they mark | items: `month` (of `created_at`), `kind` (5: deletion, 62: vanish), `requests` (events of that kind in the month); and `targets {id, id_not_stored, coordinate, vanish}` (targets of the same author only), `marked {deletion_requested_by_id, deletion_requested_by_coordinate, vanish_requested}` | `kind_day` (items), `deletion_log` (`targets`, `marked`) | v0.4 |
| `/v1/stats/overlap` | `stats overlap` | which relays hold the same events | `month`, `as_of`, `relay_a`, `relay_b`, `shared`, `events_a`, `events_b`, `jaccard`, `a_in_b`, `b_in_a`, `form`; and `groups` with `distinct_content_groups` and the read thresholds | `overlap` (`events_a` and `events_b` from its rows `r1 = r2`), `relay_day`; the direct pair count for a relay outside the stored set | v0.4 |
| `/v1/stats/relays/{relay}` | `stats relay <url>` | the statistics of one relay: events per day, kinds per month, seen on no other relay, the arrival delay of copies, removals by cause, the relays that also hold its events | one object, not a page (example below) | `relay_day`, `relay_kind_month`, `seen_only_here`, `coverage_month`, `relay_span`, `relay_lag`, `relay_removal_month`, `overlap`, `relay_reach` | v0.4; `arrival_delay` and `removals` v0.5; `reach` v0.10 |
| `/v1/stats/arrival-spread` | `stats arrival-spread` | arrival spread across relays, live only, by band of k | `month`, `kind`, `k_band`, `events`, `p50_ms`, `p95_ms`, `max_ms` (each a bucket, `[from_ms, to_ms)`), `buckets`, the histogram: `{from_ms, to_ms, events}` | `arrival_spread` | v0.8 |
| `/v1/stats/spot-checks` | `stats spot-checks` | answers to id checks, two shares never pooled | `relay`, `month`, `announced {served, not_served, not_checkable, not_served_share}`, `claimed_absent {served, not_served, not_checkable, served_share}`; a share is `null` under 20 classified answers; items ordered by `sort` | `id_checks` | v0.8 |
| `/v1/stats/deletion-compliance` | `stats deletion-compliance` | what relays did with the targets of a deletion request they received | `month`, `as_of`, `relay`, `kind`, `told`, `still_served`, `still_announced`, `removed`, `unknown` | `deletion_compliance` | v0.8 |
| `/v1/stats/no-holder-left` | `stats no-holder-left` | events that no audited holder still has | `month`, `as_of`, `kind`, `events`, `none_left`, `caused`, `not_audited` | `no_holder_left` | v0.8 |
| `/v1/stats/selective-absence` | `stats selective-absence` | author-selective absence: expected events missing on a relay | `month`, `as_of`, `relay`, `kind`, `expected`, `refused_or_never`, `removed`, `audited`, `missing_share` (`(refused_or_never + removed) / expected`, the (relay, kind) share that the read parameter `relay_share` bounds; `null` when `expected` is 0), `authors_standing_out` (the number of authors that pass the read thresholds), `stated_limit` (the limit of condition 5 that the relay's current NIP-11 document states, read at request time; `null` when none); and `authors`, the cells that pass the read thresholds, 1,000 of an item at most | `selective_absence`, `selective_absence_author` | v0.8 |
| `/v1/stats/relay-reach` | `stats relay-reach` | the reachable share and the latency of each relay from this installation, never one score | `relay`, `network`, `as_of` and `days` (the window), `reachable_s`, `unreachable_s`, `unknown_s`, `refused_s`, `reachable_share`, `checks`, `open_p50_ms`, `read_p50_ms`, `open_values` and `read_values` (the times that each median is of); items ordered by `reachable_share` descending, then `relay`; a relay with `reachable_share` `null` (not measured) last | `relay_reach` | v0.10 (the table and the view `bb.relay_reach(days)` from v0.5) |
| `/v1/stats/zaps` | `stats zaps` | receipt amounts (unverified) by receiver, zapped event or stated sender | `month`, `target_type` (`p`, `e`, `P`), `target`, `receipts`, `msat`, `p50_msat`, `invalid`, `repeated`, `implausible`, `self` (count, msat), `receiver_signed` (count, msat); only `msat` has a median: the classes counted apart are a count (`implausible`) or a count with its msat (`self`, `receiver_signed`); the document's `top10_signer_share` of the period and `"verified": false` | `zap_month`, `zap_signer_month` | v0.10 |

**The key of an item (`by`).** `events` and `author-volume` take `by`: `kind` (the default), `nip`, `family` or `all`. The item holds the key of its group: `kind`, with the `name`, the `nip` and the `family` of the kind registry beside it ([Kinds](#res-kinds)); or `nip` (`null` for the kinds that no NIP defines); or `family`; or no key with `all`, the total of the period. The events of a NIP or a family are the sum of its kinds. Its authors are not: an author is counted once per group, so the authors of a family are a number of their own (`author_volume_month`, [statistics.md#author-volume-month](statistics.md#author-volume-month)), and a sum over kinds counts a person once per kind (measured for 2026-03: 1,158,348 pairs of author and kind, 906,874 authors). `family` (one word or a list) keeps the kinds of these families, with `by=kind` and without `kinds`. `author-volume` takes `kinds` with `by=kind` alone: the authors of a chosen set of kinds are not counted together. `sort` is `start` (the default: the oldest period first, then the key) or `events` (the largest first), which needs one period: one month with `period=month` and for `author-volume`, one day with `period=day`; more than one is `400 invalid-filter`.

- `author-volume`: `in_no_other` is the authors whose every event of the month is in the group; `top10_share`, `top100_share` and `top1000_share` are the shares of the events that the 10, 100 and 1,000 authors with the most of them signed (1 when the group has no more authors than that); `buckets` splits the authors by how many events of the group they signed, `events_min` to `events_max`, both included. The table keeps only its last state, so an earlier `as_of` is `422 cut-not-kept`.

**One item, one month and kind.** An item of `replication` is a month and a kind: `month`, `kind`, `events`, `relays_mean`, `relays_p50`, `relays_p90`, `one_relay` (the events seen on one relay), `one_relay_share`, and the histogram in `buckets`, `{relays_min, relays_max, events}`. An item of `delay` (never of kind 1059, which NIP-59 dates in the past: `kinds` with it is `400 invalid-filter`) is `month`, `kind`, `events`, `events_live` (those with a live arrival, the total of the histogram), `p50_s` and `p95_s` (each the bucket `{from_s, to_s}` that holds the nearest-rank percentile, `null` with no live arrival) and `buckets`, `{from_s, to_s, late, events}`. The numbers equal those of `bb.replication_summary` and `bb.delay_summary` ([statistics.md#summary-views](statistics.md#summary-views)); with another `count_by` the same expressions run on its histogram. So a headline has a field, a page never cuts a histogram in two, and the summary and its histogram cannot come from two cuts.

**As a file, and against another period** (v0.4 on the CLI, v0.6 over HTTP). `format=csv` on every statistics route that returns items, and on the relay list, returns the items as `text/csv; charset=utf-8`, one row per item; the CLI flag is `--format csv`. One rule for every such file: the header is the field names, in the order of the item, a nested field as its path with `.` (`seen_on_no_other.share`); an array is its JSON text in one cell; `null` is an empty cell and an empty text is `""`; a cell that a spreadsheet would run as a formula gets a leading `'` ([security.md#output](security.md#output)). Each text stands in quotes and each number and boolean without them, and a line ends with CR LF (RFC 4180), as in the file of `bigbrotr sql --out x.csv`. The header comes from the type of the item, so a page with no item, or with a nested object that is `null`, has the same one. The file is for programs, and a title for people can hold a comma and changes with the wording. On the CLI, what a text says under its rows (the coverage, `missing`, the citation) goes to stderr beside the file, and `--format` with `--json` exits 2; `stats relay` has more than one list, so it has no `--format`. **A file is one page, and it says when more follows.** `limit` and `cursor` are those of the JSON page (100 items by default, 500 at most). A page with a `next` has the header `link: </v1/stats/events?…&cursor=…>; rel="next"` (RFC 8288); on the CLI one line on stderr says `more: 100 rows printed; next page: --cursor eyJrIjpb…`, and `--all` writes every row under one header. An answer with no `link` header is the whole list. The file name carries the source and the cut, so a file on a disk keeps its provenance with no comment line that would break a reader: `content-disposition: attachment; filename="bigbrotr-<source>-replication-2026-11-as-of-2026-12-09.csv"`, where `<source>` is `[identity] name` in lower case with each run of characters outside `a-z0-9` written as one `-` (at most 32 characters), or the 8 characters after `npub1` when no name is set, so no name can break the header.

`compare=previous` or `compare=year`, on a question that has a field for it in the table "Which number stands for a question" of [The statistics index](#res-stats-index), adds to each item `compared` (the `start` or `month` and the values of the item with the same key in the period before, or in the same period one year before; `null` when there is none), `change` (the relative change of that field, signed: from 0.16 to 0.14 it is -0.125; `null` when one of the two periods has not ended, there is no other item, or the other value is 0) and `coverage_changed` (true when either period has `low_coverage` or a coverage that is not known, or the covered shares differ by more than 5 points, start value; false where the calendar has no other period): a change that may be the collector and not the network says so. A change is a second read of the same small table at the same cut. The year before a day has the same date (none for the 29th of February), and a week stands against the one 52 weeks before. The numbers are those of the whole periods: nothing is scaled when one month has fewer days than the other. `params.compare` names the comparison, and `coverage`, `kept` and `not_recorded` have the months of both periods; `deletions` has a `coverage` only then. On a question with no field there, `compare` is `400 invalid-filter`: the items of `overlap` are pairs with no one series, and the median of `delay` is a bucket, whose bounds have no relative change.

Parameters, with the words of [Conventions](#conventions): `since`, `until` (days or months of `created_at`; of `spot-checks` those in which the relays were asked; `relay-reach` has a window, `days`, and takes none of the three), `month` (one month: `month=2026-11` equals `since=2026-11&until=2026-11`), `kinds`, `relay`, `period` (`day`, `week`, `month` where the question has periods), `count_by` (replication only: `seen_at_any_time`, `held_at_last_audit`, `content_groups`), `reference` (`cited` only: `any`, the default, `reply`, `quote`, `reaction`, `repost`, `zap`), `relay_a` and `relay_b` (overlap only, below), `by`, `family` and `sort` (`events` and `author-volume`, above), `compare`, `sort` of spot-checks (`not_served_share`, the default, highest first; `served_share`, highest first; `relay`; a share that is `null` sorts last, then `relay`), `as_of` (an insert day, [Citing a number](#cut)), `limit`, `cursor`. A parameter of a question that does not take it is `400 invalid-filter`. The CLI flags are the same words.

**Which periods an answer holds.** An item is in the range by the first day of its period (`start`, or the first day of `month`), and its numbers are those of the whole period: with `period=month`, `since=2026-11-15` starts at 2026-12. So the number of a month never depends on the range that asked for it. With no `until` the range ends with the day of the cut: an event can be dated later than it arrived, and its period is in the answer to a request whose `until` holds it. `period` is `day` when none is given. The tables of the monthly job keep the months before 2020 as one, and those from 2040 on as another ([data.md#conventions](data.md#conventions)): neither is a month, so `replication` with another `count_by`, `overlap` and `relay` have no item for them.

**An empty answer.** An empty list says that none exists. When that is not known, the list is `null` and `missing` names it: `not_collected` when `[collect.kinds]` stores every kind of the filter (of `deletions`: 5 and 62) at `skip`, the installation runs only the census, or collect does not read the relay of the filter now; `not_recorded` when a month of the filter is not recorded (below). The list is `items`, and `days`, `kinds`, `seen_on_no_other` and `overlap` of `relay`, and `authors` of `selective-absence`. Of `deletion-compliance` the kinds of the filter are those of the targets, so it is `not_collected` too when 5 and 62 are both at `skip`: with no request there is no target.

**A month that is not recorded.** `replication`, `delay`, `overlap` and `relay` count sightings (as four questions of v0.8, whose items say it, below), and with provenance `off` an event gets none. A month with an event that was first written on a day with provenance `off`, up to the insert day of its numbers, has no true number ([statistics.md#rules](statistics.md#rules), rule 7): no item is of it, and `not_recorded` lists it, on every page (`[]` when each month of the filter is recorded). The months before 2020 are recorded together or not at all, and so are those from 2040 on, as `seen_day` keeps each of the two as one. `events_30d` of a relay is `null` with `not_recorded` when a month of its 30 days is not recorded.

`/v1/stats/overlap` adds two read parameters (start values, the rule of [statistics.md#overlap](statistics.md#overlap)): `group_containment` (default 0.99) and `group_min_shared` (default 10,000 events). A pair of relays of one month joins one group when both containments (`a_in_b` and `b_in_a`) are at least `group_containment` and it shares at least `group_min_shared` events. The groups are the connected components of the graph of these pairs; a relay in no such pair is a group of one. `groups` holds the parameters used (`group_containment`, `group_min_shared`) and, for each month of the answer, `distinct_content_groups` (the number of groups) and `joined`, the groups of two or more relays, each its relay URLs; every other relay of the stored set is a group of one. One-way containment joins no group: a pair with only `a_in_b` at least `group_containment` reads "the events of relay_a are also on relay_b". Why: a small relay whose users' clients also write to a large relay is contained in it with no copy between the two, and one aggregator would join every relay it contains into one group. The thresholds are read parameters, never stored facts. An overlap item says `"form": "table"` when it comes from the stored pairs and `"form": "direct"` when the relay is outside the stored set and the pair count ran for that one relay. `relay_a` and `relay_b`, two relay URLs (both or neither), ask for one pair: the answer is the stored item of that pair for each month of the filter, with `events_a` and `events_b`, read from the rows the `overlap` table already has; no count runs for it. A pair of the stored set that shares no event has its item, with `shared` 0. A month in which `relay_a` or `relay_b` is outside the stored set has no item, and `not_stored` lists it with the SQL recipe that counts the pair from the record, `{"month", "recipe": 13}` ([Recipes](#sql-recipes), recipe 13); so does a month whose direct count does not fit the budget (below). It is `[]` when no month is left out, and the surfaces print "not in the stored set". With no `since` the months of `relay_a` and `relay_b` begin with the first month that has a stored set; a month in `not_stored` is on one page of a walk, in its place between the items.

The items of `overlap` are ordered by `month`, then `relay_a`, then `relay_b`. Each pair is one item, with `relay_a` before `relay_b` by URL; with `relay`, `relay_a` is that relay, and with `relay_a` and `relay_b` they are as asked. A pair that shares no event has no item, but for a pair that is asked for. The direct count pairs its relay with each relay of the stored set of the month, from the sightings up to the insert day of the run that stored the set, so `events_b` is the stored number. It scans the sightings of the month, and the direct counts of one answer have the rows of its budget and half of its time: a month whose count does not fit is in `not_stored`, and the stored months keep their pairs. A page of `overlap` holds the pairs of 12 months at most (a start value), as it computes the content groups of each of its months; `next` goes on with the month after them. A cursor names the two relays by their numbers in the registry, not by URL, because two long URLs would pass the size limit of a cursor ([security.md#input-limits](security.md#input-limits)).

Read parameters of v0.8 and v0.10, with their start values ([statistics.md#v08](statistics.md#v08)): `spot-checks` `min_answers` (20); `selective-absence` `author_share` (0.9), `relay_share` (0.1); `relay-reach` `days` (30), `min_checks` (5), `network` (latency is compared only inside one network). Every v0.8 and v0.10 document carries, beside its numbers, the words of its section: `selective-absence` lists the other explanations and never prints "censorship" or "evidence"; `no-holder-left` says "no audited holder still has it", never "lost from Nostr"; `zaps` says "unverified".

Three fields carry them: `meaning`, the sentence of its section that says what the number counts (a string, the same in every answer of one release); `params`, an object with every read parameter the answer used and its value, defaults included (`{"min_answers": 20}`; `{}` for a question without read parameters), so `cite` and the text need nothing else; and, in `selective-absence` only, `explanations`, the list of the other explanations of [statistics.md#selective-absence](statistics.md#selective-absence) in its order. The CLI text and the page print `meaning` and `explanations` unchanged, and `stats_words_v08` reads them.

The values that the table above names only by their column:

- `kinds` of `deletion-compliance`, `no-holder-left` and `selective-absence` with a restricted kind is `400 invalid-filter` that names it, as `delay` with 1059: no check asks for such an event, no audit marks one gone, and no relay is expected to give one.
- `k_band` is the lower bound of the band of k, one of 2, 3, 5, 10, 20, 50 (the column `kb`); `p50_ms`, `p95_ms` and `max_ms` are each a bucket `{"from_ms", "to_ms"}`, `from_ms ≤ spread < to_ms`: `b` 0 is `[0, 1)`, `b` i is `[2^(i-1), 2^i)` (the column `b` of [statistics.md#arrival-spread](statistics.md#arrival-spread)). The three are the nearest rank in `buckets`, which leaves out a bucket with no event; a page never cuts a histogram in two.
- A share of `spot-checks` needs at least one classified answer as well: with `min_answers` 0 and no answer it is `null`, never 0 / 0.
- `still_served` is `null` with `"missing": {"still_served": "not_measured"}` in its item until a spot check asks the relay for a target of a deletion request ([collect.md#spot-checks](collect.md#spot-checks)), up to the insert day `as_of` of the item: nothing was asked, so 0 would say that it serves none. `unknown` is what is left of `told`.
- `as_of` of an item of `deletion-compliance`, `no-holder-left` and `selective-absence` is the insert day of the run that counted its month, as in `overlap`.
- `stated_limit` is `{"payment_required", "restricted_writes", "min_pow_difficulty"}` as the relay's document states them, `false` or `0` for a limit it does not state, and at least one of them a limit; `null` when the document states none; and `null` with `"missing": {"stated_limit": "not_measured"}` in its item when the census does not run. Every item of `selective-absence` has `missing`, an empty object otherwise ([Missing words](#conventions)).
- A cell of `authors` has `month`, `relay`, `author`, `kind`, `expected`, `days`, `refused_or_never`, `removed`, `audited` and `missing_share`. The cells are of the items of the page, in their order, and of one item the most missing events come first. A page has 1,000 cells at most (a start value): it ends before the item whose cells do not fit, and an item with more is a page of its own that shows the first 1,000; the item says how many there are.
- In `arrival-spread`, `deletion-compliance`, `no-holder-left` and `selective-absence`, whose tables read `sightings`, a month that is not recorded ([statistics.md#rules](statistics.md#rules), rule 7) is one item that stands for every row of the month: its `month`, each other column `null`, and `missing` naming each of those columns `not_recorded`. It is never left out, never a row of zeros, and no row of its month is beside it. Every other item of the four has `missing` too, an empty object when each column has its value, so the items of a page have one set of keys. No two items of a page, and no two cells of `authors`, have one key.
- `days` of `relay-reach` is 1 to 366. Its `cut.as_of` is the last ended day of the census, and `cite` has the first and the last day of the window (`2026-11-10..2026-12-09`).
- `reachable_share` of `relay-reach` is `null` under `min_checks` checks, and for a relay with no judged second (it refused this installation all the time); `open_p50_ms` and `read_p50_ms` are `null` with no value. `params` has `network` only when the request named one. With the census off `items` is `null` with `"missing": {"items": "not_measured"}`, also when an earlier census left days: they are of a time gone by.
- In `zaps`, `self` and `receiver_signed` are `{"count", "msat"}`; `p50_msat` is `null` when `receipts` is 0; `top10_signer_share` is the share of the whole period, whatever the target, and `null` when the period has no receipt. When kind 9735 is stored at `skip` or `meta`, `items` and `top10_signer_share` are `null`, each named in `missing` (`not_collected`, `not_measured`). `target_type` and `target` are filters, not read parameters: `params` is `{}`.

**What came and what stays.** In `stats events`, `received_bytes` is the bytes of `content` of the events as they came, whatever the level keeps: a kind that is stored `lean` has its number too. With `period=month` each item has `disk_bytes` beside it: the compressed bytes that the events of the month and the kind take now in the table `events`, the closed days and the open one together. It is no estimate from a mean: the table is sorted by kind with a partition for each month, so the places of the marks of its parts say where each kind starts and ends, to a block of 64 KiB for each column and part. A kind whose events start no block of any part has `null`, with `not_measured`: it takes less than a block of each part. The months before 2020 have one partition together, and so have those from 2040 on: there `disk_bytes` is `null`, with `not_measured` in `missing`. The indexes and the locators are not in it: they have no kind. When the read leaves the budget, `disk_bytes` is `null` with `over_budget` in `missing`. Measured: 5 kinds of 3 M events in 12 parts, 1.183 of the 1.184 GB of their parts, 30 ms.

**The keys of every statistics document**, in this order: `format`, `meaning`, `params`, the fields of the question, `items`, `coverage`, `missing`, `complete_to`, `rebuilding`, `kept`, `cut`, `cite`, `next`, `plan`, `cost`, `links` (from v0.6). The fields of a question are its own keys beside `items`: `count_by` and `groups` (`replication`, `overlap`), `not_stored` (`overlap`), `not_recorded` (`replication`, `delay`, `overlap`), `one_time_keys` (`authors`), `authors` and `explanations` (`selective-absence`), `top10_signer_share` and `verified` (`zaps`), and `changes` and `unknown_names` of the summary (`summary`, [The headline numbers over time](#res-stats-summary)). `coverage` is on the documents that count what was asked for (below). `kept` is on the questions that read a table of the monthly job (`replication`, `author-volume`, `overlap`, `relay`, `deletion-compliance`, `no-holder-left`, `selective-absence`): the months of the answer whose numbers were computed before their source was removed and stay as they are ([statistics.md#month-kept](statistics.md#month-kept)), each `{"month", "as_of", "note"}` with the note "computed on <as_of>, before the removal of its source", and `[]` when none. `relay` reads two such tables, `seen_only_here` and `overlap`: a month that both kept on two days has two entries. `stats.relay/1` is one object and no page, so it has no `next`. Test `v08_keys_of_api_md` reads this order. `meaning` and `params` are on every statistics document, from the first set of v0.4 on, not only on those of v0.8 and v0.10: a number that travels without its sentence is read wrong. `meaning` says in one sentence what is counted, on which axis and among what; the definition in SQL and the cases left out are in the reference. `params` holds every read parameter of the answer with its value, `period` included, so an item of a question with periods has `start` and no `period` of its own. A statistics document has no `as_of_ms` ([Citing a number](#cut)).

Every statistics document has `complete_to` (the last insert day the job finished), `cut` and `cite` ([Citing a number](#cut)). A document whose numbers depend on what was asked carries `coverage`, one item per month `{month, relays_covered, relays_collected, low_coverage}` (per month and kind for `replication`), with the definitions of [Denominators](#denominators). Statistics count what was observed: rows later removed by `prune` or `keep` stay in the counts until a rebuild is asked for ([statistics.md#rebuild](statistics.md#rebuild)). One exception: an import is not an observation, so `prune --import N` starts a rebuild of the statistics tables without the rows of import N, and the cut then no longer lists N. A question of a later release: `404 not-found`. A table that is being rebuilt answers `200` with its last good state and `"rebuilding": {"since_ms", "good_as_of"}`: the time the rebuild started and the last insert day of the state served ([statistics.md#rebuild](statistics.md#rebuild)); `rebuilding` is `null` otherwise. The CLI exits 0 and prints the mark, and the pages print "rebuilding since T; numbers as of D" ([web.md#states](web.md#states)).

`deletions`: `requests` counts kind 5 and kind 62 events per `created_at` month from `kind_day`; one request can name many targets, and many requests can name one. `targets` is the number of distinct targets of the request's own author, by type: `id` (the stored event has the request's author), `id_not_stored` (no stored event has the id, so its author is not known; an event of a restricted kind counts here, as one that is not stored), `coordinate` (the coordinate names the request's author), `vanish` (the author). A target of another author is left out: NIP-09 makes it invalid ([statistics.md#deletion](statistics.md#deletion)). `marked` counts the current winners of `current` that a request marks, the restricted kinds left out. `targets` and `marked` are of every request, whatever the months of the filter, and of the insert day of the answer: the job counts them once at the end of each closed day and keeps them ([statistics.md#deletion-log](statistics.md#deletion-log)), so a request reads one row, and an earlier `as_of` gives the numbers of that day. Both are `null`, and `missing` names them, when kind 5 or kind 62 is stored at `skip` (`not_collected`) or `meta` (`not_measured`), or has rows at `meta` from an earlier period, an import or a prune, as for `references` of the event document; before the first count, and after a raise of one of the two kinds until the next day closes (`not_yet`); and for an earlier day that has none of its own, because the job closed it together with a later one, or whose count is from before that raise, when the record did not have all targets (`not_kept_per_insert_day`). The number of events in the whole record that requests mark is a scan, so it is a SQL recipe ([Recipes](#sql-recipes), recipe 11), not a field.

`cited`: the answer is of one insert day, that of `as_of` (the last closed one if none is given), so it takes no period: `since`, `until` and `month` are `400 invalid-filter`. Each number counts different authors, the author of the event left out, by the rules of [statistics.md#cited-day](statistics.md#cited-day); a day has at most 1,000 events for each `reference`. The bodies of a page have at most the 1 MiB of a page of events ([Page bytes](#page-bytes)): when they have no room, the page has fewer items than `limit` and a `next`. `event`, `level` and `marks` are `null` when the event is not in this record: the count is what the references say, and a surface prints the id with "not in this record". A number whose kinds are all stored at `skip` or `meta` is `null`, and `missing` names it as `items.replies` and so on (`not_collected` when all are at `skip`, else `not_measured`); `items` is `null` in the same way when it is the `reference` asked for. A surface that shows the list says what it is: authors are keys, one person can hold many, and the numbers are those of the relays that this installation collects.

`stats.relay/1` is one object for one relay, with the same field names as the rest of this file:

```text
$ curl -s 'http://localhost:7070/v1/stats/relays/wss/relay.example.com?since=2026-10&until=2026-11'
{ "format": "bigbrotr.stats.relay/1", "meaning": "…", "params": {},
  "relay": "wss://relay.example.com",
  "since": "2024-03",
  "days":     [ { "day": "2026-11-30", "events": 1302118 }, … ],
  "kinds":    [ { "month": "2026-11", "kind": 1, "events": 9104331 }, { "month": "2026-11", "kind": 7, "events": 15220456 }, … ],
  "seen_on_no_other": [ { "month": "2026-11", "as_of": "2026-12-09", "events": 152816, "share": 0.004, "declared": { "yes": 98204, "no": 50112, "unknown": 4500 },
                        "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false }, … ],
  "arrival_delay": [ { "month": "2026-11", "from_ms": 0, "to_ms": 1, "events": 1120044 }, { "month": "2026-11", "from_ms": 512, "to_ms": 1024, "events": 4410982 }, … ],
  "removals": [ { "month": "2026-11", "retention": 0, "superseded": 2611, "deleted": 340, "expired": 41,
                  "unexplained": 112, "back": 12, "audited": 1220400, "unexplained_share": 0.000092 }, … ],
  "overlap":  [ { "month": "2026-11", "as_of": "2026-12-09", "relay": "wss://relay.example.net", "shared": 30881204, "jaccard": 0.71, "a_in_b": 0.81, "b_in_a": 0.85, "form": "table" }, … ],
  "not_stored": [],
  "reach": { "relay": "wss://relay.example.com", "network": "clearnet", "as_of": "2026-12-09", "days": 30,
             "reachable_s": 2500200, "unreachable_s": 5400, "unknown_s": 86400, "refused_s": 0, "reachable_share": 0.9978448275862069,
             "checks": 1390, "open_p50_ms": 104, "read_p50_ms": 150, "open_values": 1387, "read_values": 1386 },
  "not_recorded": [], "missing": {},
  "complete_to": "2026-12-09", "rebuilding": null, "kept": [], "cut": { … }, "cite": "…", "plan": "stats.relay", "cost": { "rows": 43402, "ms": 158 },
  "links": { "self": "/v1/stats/relays/wss/relay.example.com?since=2026-10&until=2026-11&as_of=2026-12-09", "methods": "/docs/methods#relay" } }
```

- `since` is the month of the oldest event that the entity table `relay_span` has of the relay; after a rebuild with removed months the table covers only the months still in the record ([statistics.md#rebuild](statistics.md#rebuild)). The other parts follow the filter. It is `null` for a relay on which no event was seen, with `not_collected` in `missing` when collect does not read the relay. `relay` is the canonical relay of the address that was asked for.
- `days` from `relay_day`, `kinds` from `relay_kind_month`, `seen_on_no_other` from the table `seen_only_here` with `coverage_month`, `overlap` from `overlap` (the pairs of this relay, `relay` is the other one; a pair with `a_in_b` at least the containment threshold reads "the events of this relay are also on <relay>"), all v0.4. `arrival_delay` is the "arrival delay of copies on this relay, measured from this host": the first live arrival on the relay minus the first live arrival anywhere, in milliseconds, in log2 buckets (`from_ms ≤ delay < to_ms`), only for copies whose author declares the relay as a write relay at `created_at` (`relay_lag`, [statistics.md#relay-lag](statistics.md#relay-lag)). It and `removals` (from `relay_removal_month`) are `null` before v0.5. `reach` is the item of `/v1/stats/relay-reach` for this relay (`relay_reach`), with its own `as_of`, as its days are those of the census; `null` with `not_yet` before the census has ended its first day, with `not_measured` when there is none after it or the census is off, and before v0.10, and with `over_budget` when its reads do not fit what is left of the budget. With an `as_of` before the current cut, `since`, `overlap` and `seen_on_no_other`, and from v0.10 `reach`, are `null`, each named `not_kept_per_insert_day` in `missing` ([Citing a number](#cut)). The four values of the denominators of an item of `seen_on_no_other` are `null` for a month that has none ([Denominators](#denominators)). Before the first run of their tables `seen_on_no_other` and `overlap` are `null` with `not_yet`. `not_stored` lists each month in which the relay is outside the stored set and its direct count does not fit the budget, as in `/v1/stats/overlap`; `overlap` is `null` with `over_budget` only when the stored pairs do not fit what is left of the budget. The four lists are `null` with `not_collected` when they are empty and collect does not read the relay now.

```text
$ curl -s 'http://localhost:7070/v1/stats/replication?month=2026-11&kinds=1'
{ "format": "bigbrotr.stats.replication/1", "meaning": "…", "params": {}, "count_by": "seen_at_any_time", "not_recorded": [],
  "items": [ { "month": "2026-11", "as_of": "2026-12-09", "kind": 1, "events": 9918932, "relays_mean": 2.090798384342185, "relays_p50": 2, "relays_p90": 4,
               "one_relay": 4620117, "one_relay_share": 0.46578774811643026,
               "buckets": [ { "relays_min": 1, "relays_max": 1, "events": 4620117 }, { "relays_min": 2, "relays_max": 2, "events": 2190044 },
                            { "relays_min": 3, "relays_max": 3, "events": 1402118 }, { "relays_min": 4, "relays_max": 4, "events": 1001337 },
                            { "relays_min": 5, "relays_max": 5, "events": 705316 } ] } ],
  "coverage": [ { "month": "2026-11", "kind": 1, "relays_covered": 1301, "relays_collected": 1482, "weighted_share": 0.93, "low_coverage": false } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null, "kept": [],
  "cut": { "as_of": "2026-12-09", "source": { "name": "observatory", "npub": "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj" }, "canon": 14, "canon_removed": null, "imports": [1], "config_hash": "e67d23e7820c", "schema": 8, "software": "0.4.0" },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · replication 2026-11, kinds 1 · as of insert day 2026-12-09 · map 14 · imports 1 · config e67d23e7820c · schema 8 · relays covered 1,301 of 1,482 · bigbrotr stats replication --month 2026-11 --kinds 1 --as-of 2026-12-09",
  "next": null, "plan": "stats.replication", "cost": { "rows": 66971, "ms": 195 },
  "links": { "self": "/v1/stats/replication?month=2026-11&kinds=1&as_of=2026-12-09", "methods": "/docs/methods#replication" } }
$ curl -s 'http://localhost:7070/v1/stats/authors?period=month&since=2026-10&until=2026-11'
{ "format": "bigbrotr.stats.authors/1", "meaning": "…", "params": { "period": "month" }, "one_time_keys": 2940117,
  "items": [ { "start": "2026-10-01", "authors": 412004, "two_days": 263410 }, { "start": "2026-11-01", "authors": 431877, "two_days": 274002 } ],
  "coverage": [ { "month": "2026-10", "relays_covered": 1316, "relays_collected": 1508, "weighted_share": 0.92, "low_coverage": false },
                { "month": "2026-11", "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null, "cut": { … }, "cite": "…", "next": null, "plan": "stats.authors", "cost": { "rows": 52023, "ms": 191 },
  "links": { "self": "/v1/stats/authors?period=month&since=2026-10&until=2026-11", "methods": "/docs/methods#authors" } }
$ curl -s 'http://localhost:7070/v1/stats/delay?month=2026-11&kinds=1'
{ "format": "bigbrotr.stats.delay/1", "meaning": "…", "params": {}, "not_recorded": [],
  "items": [ { "month": "2026-11", "kind": 1, "events": 9918932, "events_live": 5989067,
               "p50_s": { "from_s": 1, "to_s": 2 }, "p95_s": { "from_s": 4096, "to_s": 8192 },
               "buckets": [ { "from_s": null, "to_s": 0, "late": "no", "events": 18204 },
                             { "from_s": 0, "to_s": 1, "late": "no", "events": 2210417 },
                             { "from_s": 1, "to_s": 2, "late": "no", "events": 1904332 },
                             { "from_s": 2, "to_s": 4, "late": "no", "events": 1102008 },
                             { "from_s": 4, "to_s": 8, "late": "no", "events": 320114 },
                             { "from_s": 4096, "to_s": 8192, "late": "sync", "events": 402118 },
                             { "from_s": 8192, "to_s": 16384, "late": "unclassified", "events": 9870 },
                             { "from_s": 8192, "to_s": 16384, "late": "backdated", "events": 22004 } ] } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null,
  "cut": { "as_of": "2026-12-09", "source": { "name": "observatory", "npub": "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj" }, "canon": 14, "canon_removed": null, "imports": [1], "config_hash": "e67d23e7820c", "schema": 8, "software": "0.5.0" },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.5.0 · delay 2026-11, kinds 1 · as of insert day 2026-12-09 · map 14 · imports 1 · config e67d23e7820c · schema 8 · denominator none · bigbrotr stats delay --month 2026-11 --kinds 1 --as-of 2026-12-09",
  "next": null, "plan": "stats.delay", "cost": { "rows": 42884, "ms": 144 },
  "links": { "self": "/v1/stats/delay?month=2026-11&kinds=1&as_of=2026-12-09", "methods": "/docs/methods#delay" } }
$ curl -s 'http://localhost:7070/v1/stats/deletions?month=2026-11'
{ "format": "bigbrotr.stats.deletions/1", "meaning": "…", "params": {},
  "targets": { "id": 301442, "id_not_stored": 18230, "coordinate": 52004, "vanish": 39 },
  "marked": { "deletion_requested_by_id": 6120, "deletion_requested_by_coordinate": 51877, "vanish_requested": 1204 },
  "items": [ { "month": "2026-11", "kind": 5, "requests": 210388 }, { "month": "2026-11", "kind": 62, "requests": 41 } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null,
  "cut": { "as_of": "2026-12-09", "source": { "name": "observatory", "npub": "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj" }, "canon": 14, "canon_removed": null, "imports": [1], "config_hash": "e67d23e7820c", "schema": 8, "software": "0.4.0" },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · deletions 2026-11 · as of insert day 2026-12-09 · map 14 · imports 1 · config e67d23e7820c · schema 8 · denominator none · bigbrotr stats deletions --month 2026-11 --as-of 2026-12-09",
  "next": null, "plan": "stats.deletions", "cost": { "rows": 59164, "ms": 184 },
  "links": { "self": "/v1/stats/deletions?month=2026-11&as_of=2026-12-09", "methods": "/docs/methods#deletions" } }
$ curl -s 'http://localhost:7070/v1/stats/overlap?month=2026-11&limit=1'
{ "format": "bigbrotr.stats.overlap/1", "meaning": "…",
  "params": { "group_containment": 0.99, "group_min_shared": 10000 },
  "groups": { "group_containment": 0.99, "group_min_shared": 10000,
              "months": [ { "month": "2026-11", "distinct_content_groups": 912,
                            "joined": [ ["wss://a.relay.example.org", "wss://b.relay.example.org"] ] } ] },
  "not_stored": [], "not_recorded": [],
  "items": [ { "month": "2026-11", "as_of": "2026-12-09", "relay_a": "wss://relay.example.com", "relay_b": "wss://relay.example.net", "shared": 30881204,
               "events_a": 38124449, "events_b": 36330828, "jaccard": 0.71, "a_in_b": 0.81, "b_in_a": 0.85, "form": "table" } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null, "kept": [],
  "cut": { "as_of": "2026-12-09", "source": { "name": "observatory", "npub": "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj" }, "canon": 14, "canon_removed": null, "imports": [1], "config_hash": "e67d23e7820c", "schema": 8, "software": "0.4.0" },
  "cite": "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr 0.4.0 · overlap 2026-11 · as of insert day 2026-12-09 · map 14 · imports 1 · config e67d23e7820c · schema 8 · denominator none · bigbrotr stats overlap --month 2026-11",
  "next": "eyJrIjpbMjAyNjExLDE3LDQyXSwiZiI6IjVhMGU5YzI3ZDFiNGY2MzgiLCJjIjoiMjAyNi0xMi0wOSJ9", "plan": "stats.overlap", "cost": { "rows": 51542, "ms": 178 },
  "links": { "self": "/v1/stats/overlap?month=2026-11&limit=1", "methods": "/docs/methods#overlap" } }
```

- `authors` counts authors: keys with a stored event of a kind that is not signed by one-time keys (445, 1059), active in a period when they have such an event with `created_at` in it ([statistics.md#author-day](statistics.md#author-day)). `one_time_keys` is the number of keys whose every stored event is of these kinds, as of the last month end, from `author_dist` ([statistics.md#author-dist](statistics.md#author-dist)): the table is computed once a month, so the count is older than the cut of the answer by up to a month; it is in no item. It is `null` with `not_yet` before the first run of that table. `two_days` is, for `period=month`, the authors with an event on two or more days of the month, from `author_cohort` ([statistics.md#author-cohort](statistics.md#author-cohort)), as of the same run: many keys of a month never write again, so the total alone reads as more people than stay. It is `null` for a day, for a week and for a month that had not ended at that run; before the first run, and at an earlier cut, `missing` names it as `items.two_days`.
- `delay` counts the events of each month and kind by the delay of their first local live arrival after `created_at`, in log2 buckets of whole seconds (`from_s ≤ delay < to_s`: `from_s` `null` with `to_s` 0 for an arrival before `created_at`, 0 to 1 for the same second, then 1 to 2, 2 to 4, …), each bucket split by `late` ([statistics.md#delay-first](statistics.md#delay-first)): `no` under 1 h, else `sync`, `backdated` or `unclassified`. Kind 1059 is left out.
- `replication` with `count_by=seen_at_any_time` counts the relays seen holding each event at any time, a relay that removed it later included; `held_at_last_audit` leaves out the relays with a removal of the event in force ([data.md#presence](data.md#presence)); `content_groups` counts distinct content groups ([statistics.md#replication-month](statistics.md#replication-month)). The text names the count in its header ("relays seen holding at any time").

Release: v0.4 (core and CLI); v0.6 (HTTP); the questions of v0.5, v0.8 and v0.10 as in the column "Data from".

<a id="res-index"></a>
### The index

`GET /v1` is the first request of a program that knows nothing of this installation, and of an agent that reads no prose. In `public` mode it is served to an anonymous reader.

```text
$ curl -s http://localhost:7070/v1
{
  "format": "bigbrotr.index/1",
  "software": { "version": "0.6.0", "commit": "3f9c2ab" },
  "access_mode": "public",
  "routes": [ { "method": "GET", "path": "/v1/events", "document": "bigbrotr.events/1", "access": "public" },
              { "method": "GET", "path": "/v1/events/{id}", "document": "bigbrotr.event/1", "access": "public" },
              { "method": "GET", "path": "/v1/status", "document": "bigbrotr.status/1", "access": "ops" }, … ],
  "bulk": [ "bigbrotr export", "bigbrotr sql" ],
  "links": { "self": "/v1", "meta": "/v1/meta", "stats": "/v1/stats", "openapi": "/openapi.json",
             "docs": "/docs", "problems": "/docs/problems", "methods": "/docs/methods" }
}
```

- `routes` lists every route of `/v1` that this build serves, in the order of the paths, with the document that it returns and its `access`: `public`, or `ops` (an operator resource, [Access modes](#access)). In `private` mode a `public` route needs a token too: `access_mode` says so. It is printed from the same list as `openapi.json`.
- The limits of the caller are in `/v1/meta` alone, at `links.meta`: the anonymous values for an anonymous request, the values of the token else.
- `bulk` names the paths for a read that passes the budget: this API has pages, not a download.

`GET /v1/resolve?q=<any identifier>` says what an input is. It is the resolver of the universal box of the pages ([web.md#home](web.md#home)), for a program: `{"format": "bigbrotr.resolve/1", "input", "type", "id", "also", "links": {"self"}}`, where `type` is `event`, `coordinate`, `author` or `relay`, `id` the canonical form (hex, the coordinate, the relay URL) and `links.self` the path of its document. A 64-character hex string that is both a stored event id and a key with events gives `type` `event` and a second entry under `also`, which is `[]` for every other input. An `nsec1…` input is refused (`400 invalid-filter`) and never logged. An input that is nothing stored is `404 not-found`, and so is a relay that is a candidate of the census: its title says "the census has not checked this URL yet", as the page of the box and `relay show` say. An identifier inside another text, as the link of another site, is found ([web.md#home](web.md#home)); a text that is no identifier (a kind, a hashtag, a NIP-05 name, a word) is `400 invalid-filter`. The full URL of a relay with `secret_path` is not found by a caller that is no `ops` token ([Access modes](#access)).

Test `index_lists_every_route`: every route of the router under `/v1` is in `routes` with the document name of its answer, and none else.

Release: v0.4 (the resolver in the core); v0.6 (HTTP).

<a id="res-stats-index"></a>
### The statistics index

`GET /v1/stats` and `bigbrotr stats` with no question list every statistics question of this build. One list in the code declares each question once; this document, the text of `openapi.json`, the page "How it is counted" of the documentation, the statistics index of the pages ([web.md#stats](web.md#stats)) and the rows of `bb.help` are printed from it.

```text
$ curl -s http://localhost:7070/v1/stats
{
  "format": "bigbrotr.stats/1",
  "items": [
    { "question": "events", "theme": "size",
      "meaning": "Published events by kind, NIP or family, or all together, and by the day or month of their created_at, among the events that this installation stored.",
      "counts": "published", "axis": "created_at", "periods": ["day", "month"],
      "params": [ { "name": "by", "default": "kind", "values": ["kind", "nip", "family", "all"] },
                  { "name": "family", "default": null, "values": null },
                  { "name": "kinds", "default": null, "values": null },
                  { "name": "period", "default": "day", "values": ["day", "month"] },
                  { "name": "sort", "default": "start", "values": ["start", "events"] } ],
      "denominator": "relays_covered of relays_collected, per month",
      "as_of": "per_insert_day", "views": ["bb.kind_day", "bb.coverage_month"],
      "available": true, "complete_to": "2026-12-09",
      "now": { "start": "2026-11-01", "field": "events", "value": 56204118, "unit": "events", "change": 0.07696657988331673, "coverage_changed": false,
               "as_of": "2026-12-09", "series": [49870221, 52187430, 56204118], "low_coverage": false },
      "links": { "self": "/v1/stats/events", "now": "/v1/stats/events?by=all&period=month&month=2026-11", "methods": "/docs/methods#events" } }, … ],
  "missing": { "delay": "not_recorded" },
  "links": { "self": "/v1/stats", "summary": "/v1/stats/summary" }
}
```

- `question` is the last part of the route and the word of the command. `theme` groups the questions for a page: one token of the list of themes of [web.md#stats-index](web.md#stats-index), the one home of that list (a closed list of [README.md#vocabulary](README.md#vocabulary)). `counts` says which events a count takes, `published`, `standing` or `no_events` ([Denominators](#published-standing)). `axis` says whose time the items are of: `created_at` of the events, `insert_day` (`cited`), `asked_at` of the requests to the relays (`spot-checks`), or `census_day` (`relay-reach`). `params` are the parameters of this question, each with the value of a request that does not give it (`default` `null`: the answer is of everything) and its words (`values` `null`: it takes other values); `as_of`, `limit` and `cursor` go with every question, `since`, `until` and `month` with every one that has `periods`, `compare` with every one that has a field in the table below, and none of them is in it. `as_of` is `per_insert_day` (an earlier cut is exact) or `last_state` (it is `cut-not-kept`). `links.self` asks the question with no parameter; it is `null` for `relay`, which is about one relay, `/v1/stats/relays/{relay}`.
- `available` is false for a question that this installation cannot answer: its document, asked with no parameter, has no list of items or is `503 statistics-unavailable`. `missing` then names the question with the word of that document: `not_yet` (a table that it needs has no closed day yet), `not_measured` (the census that it needs is off, or the events that it reads are stored without their tags, as `cited` with its kinds at `meta`), `not_collected` (the installation runs only the census, or stores the kinds of the question at `skip`), `not_recorded` (provenance is off).
- The document has no time of its own: how fresh a number is stands beside it. `complete_to` is the last insert day of the tables of the question, the `complete_to` of its document (`null` before the first one), and `now.as_of` the day at which the value of now was shown.
- `now` is the one headline value of the question for its last ended period, so that an index page draws one line per question from one request. It is the newest item of that headline in [the summary](#res-stats-summary), from one read of `bb.headline_log` for all questions: `start`, `field` (the field of an item of the question's document that holds the value; its `title` is the label, [OpenAPI](#openapi)), `value` with its `unit` and its `as_of` (the `last` of the summary), `change` and `coverage_changed` (those of the summary), `series` (the `last` values of the newest 13 ended periods that the log holds, oldest first, `null` for a period between two of them with no row) and `low_coverage`. `links.now` is the request whose one item holds the value in `field`. The log starts with the release that brings it: `series` has two values in the first month of an installation and grows by one each period; the whole past of a question is in its own document. `now` is `null` for a question with no headline (the table below), and `missing` does not name it: there is none. For an answered question whose headline the log does not have yet it is `null` too, never 0, and `missing` names it as `<question>.now`: `not_yet` before the first row of the log, `not_collected` where the kind of the headline is at `skip`, `not_recorded` with provenance off. With a log that has rows and none of this headline it has no word: the job looks at the last two ended periods, and they hold no event of it.

**Which number stands for a question.** This table is its one home, and the list in the code declares it: the field that `compare` reads ([Statistics](#res-stats)), the name of the headline in [statistics.md#headline-log](statistics.md#headline-log), and the item that holds the same number.

| Question | Field of `compare` and of `now` | Headline | Item |
|---|---|---|---|
| `events` | `events` | `events_month` | `by=all&period=month` |
| `authors` | `authors` | `authors_month` | `period=month` |
| `author-volume` | `authors` | `authors_note_month` | `kinds=1` |
| `replication` | `one_relay_share` | `one_relay_share` (kind 1) | `kinds=1` |
| `deletions` | `requests` | none: `now` is `null` | — |
| `delay`, `overlap`, `relays/{relay}`, every question of v0.8 and of v0.10 | none: `compare` is refused | none: `now` is `null` | — |

Test `stats_index_is_the_list`: the index has one item per question, which is each statistics route of the router and each `stats` command but the index itself and the summary, with the `meaning` that the document of the question carries; on an installation with the census off the questions that need it (the first is `relay-reach`, v0.10) have `available` false and their word.

<a id="res-stats-summary"></a>**The headline numbers over time.** `GET /v1/stats/summary` and `bigbrotr stats summary` read the headline log ([statistics.md#headline-log](statistics.md#headline-log)): what this installation showed, and when. It is no question of the index: it is the numbers of the index over time, and `links.summary` of the index names it.

```text
$ curl -s 'http://localhost:7070/v1/stats/summary?name=events_month&month=2026-10'
{
  "format": "bigbrotr.stats.summary/1",
  "meaning": "The headline numbers as this installation showed them: for each period the first and the last value that its log holds, each with the insert day of its cut.",
  "params": { "name": ["events_month"], "since": "2026-10", "until": "2026-10", "revised_share": 0.01, "coverage_fell_share": 0.05 },
  "changes": [ { "what": "revised", "name": "events_month", "start": "2026-10-01",
                 "before": { "value": 51640022, "as_of": "2026-12-02" }, "last": { "value": 52187430, "as_of": "2026-12-09" } } ],
  "unknown_names": [],
  "items": [ { "name": "events_month", "start": "2026-10-01", "unit": "events",
               "first": { "value": 51004118, "as_of": "2026-11-01" }, "last": { "value": 52187430, "as_of": "2026-12-09" },
               "compared": { "start": "2026-09-01", "value": 49870221 }, "change": 0.04646478306161908, "coverage_changed": false,
               "coverage": { "relays_covered": 1316, "relays_collected": 1508, "low_coverage": false },
               "links": { "now": "/v1/stats/events?by=all&period=month&month=2026-10" } } ],
  "missing": {}, "complete_to": "2026-12-09", "rebuilding": null, "cut": { … }, "cite": "…", "next": null, "plan": "stats.summary", "cost": { "rows": 52319, "ms": 199 },
  "links": { "self": "/v1/stats/summary?name=events_month&month=2026-10&as_of=2026-12-09", "methods": "/docs/methods#summary" } }
```

- One item per headline and period, by `name` in the order of the list there, then `start`, oldest first. `first` and `last` are the oldest and the newest row that the log holds for the period, each `{value, as_of}`. The log writes a period while it is the last ended one or the one before, so `last` of an older period is the last value that was shown, about one period after `first`; a count is a whole number and a `share` is from 0 to 1 (`unit`); a later change of the past (an import, a rebuild) is no row of the log. `links.now` is the request that gives the number as it is now, where a question has that headline (the table above), else `null`. So a number quoted in March is read again in June as it was shown and as it is, also from a table that keeps only its last state.
- A headline of all time (`events_total`, `authors_total`, …) has one item with `start` `null` (after a removal, the oldest month that a total of authors still covers): `first` is the oldest row of the log, `last` the newest, and `compared` and `change` are `null`.
- `compared` is the `last` value of the period before, `change` the relative change from it to `last`, and `coverage_changed` as with `compare`; `null` when the log has no such row. `coverage` is that of the row of `last`, `null` for a value with no coverage.
- `changes` says what moved behind the newest numbers, from the log alone, whatever the parameters: `revised`, an ended period whose `last` value differs by `revised_share` (1%, start value) or more from its value at the cut 7 days before; and `coverage_fell`, the last ended month whose share of covered relays is more than `coverage_fell_share` (5 points, start value) below that of the month before, with `before` and `last` as those shares. Newest first; `[]` when nothing passes.
- `unknown_names` has the names of the log that are no headline of this build, whatever the parameters: a newer or an older build wrote them. This build knows neither their unit nor their period, so their numbers are no items; the view `bb.headline_log` has them. `[]` for none.
- Parameters: `name` (a list), `since`, `until`, `month` (on `start`), `as_of`, `limit`, `cursor`, `format=csv`. With `as_of` the answer is the log up to that insert day: every day from the first row to the newest one can be asked, because the log is a record and not a rebuilt table; another day is `422 cut-not-kept`. `complete_to` is the day of the newest row. `since`, `until` and `month` leave out the headlines of all time, which have no period. An empty log gives `items` `[]`; before the first closed day the answer is `503 statistics-unavailable`, as for every question.

Release: v0.4 (the list in the core, the CLI, the summary); v0.6 (HTTP).

<a id="res-kinds"></a>
### Kinds

`GET /v1/kinds` and `bigbrotr kinds` print the kind registry of this build ([data.md#kind-registry](data.md#kind-registry)) with what this installation keeps of each kind: a reader who meets a number finds what it is, and whether its events are here.

```text
$ curl -s 'http://localhost:7070/v1/kinds?kinds=1,1059,30023'
{
  "format": "bigbrotr.kinds/1",
  "items": [
    { "kind_min": 1, "kind_max": 1, "name": "short text note", "nip": "10", "family": "note", "class": "regular", "level": "full", "marks": ["text"] },
    { "kind_min": 1059, "kind_max": 1059, "name": "gift wrap", "nip": "59", "family": "message", "class": "regular", "level": "lean", "marks": ["encrypted", "restricted", "one_time_key"] },
    { "kind_min": 30023, "kind_max": 30023, "name": "long-form content", "nip": "23", "family": "note", "class": "addressable", "level": "full", "marks": ["text"] }
  ],
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/kinds?kinds=1,1059,30023" }
}
```

- With no parameter: one item per line of the registry, in the order of `kind_min`; both bounds are included, and a line of one kind has them equal. A range whose kinds have more than one level or class here is split where it changes, so an item has one `level` and one `class`; a kind of the range that has a line of its own is in its own item, and says nothing of the range.
- `kinds` (a list, at most 1,000) gives one item per kind asked, also for a kind that no line names: `name` and `nip` `null`, `family` `other`, no mark. `family` keeps the lines of one family or of a list. The two do not go together (`400 invalid-filter`).
- `class` is the kind class of [README.md#vocabulary](README.md#vocabulary), `null` for a number outside the ranges of NIP-01. `level` is the level at which the running configuration stores the kind, `skip` when it is not collected. A change of level changes no stored event ([config.md#levels](config.md#levels)): the level of an event is in its document. With `[collect] content_max` set, `level` is the highest that an event of the kind can have: a larger content of a kind that people do not read is stored `lean` ([config.md#content-max](config.md#content-max)).
- The answer reads the build and the configuration, no engine, so it is whole and has no pages. How many events and authors a kind has: `/v1/stats/events?by=kind`, `/v1/stats/author-volume?by=kind`. Which relays hold a kind: the SQL view `bb.relay_kind_month`. Its table is keyed by relay, so a read of one month of one kind over all relays reads about the whole table (19.8 M rows on the test corpus, 15 ms), which is the whole budget of one anonymous request ([Budget](#budget)).

Release: v0.4 (the core, the CLI); v0.6 (HTTP).

<a id="res-rank"></a>
### Rank

`GET /v1/rank` (v0.10): the keys of the newest converged run ([statistics.md#rank](statistics.md#rank)), by `position`. Parameters: `limit`, `cursor`, `min_rank`, `pubkey` (one key: one item and the run, the twin of `bigbrotr rank <pubkey>`). The document starts with the run (`run`, `as_of`, `started_ms`, `ended_ms`, `seeds`, `seeds_hash`, `algorithm`, `nodes`, `listed`, `dangling`, `edges`, `aged_lists`, `passes`, `l1`, `converged`, `floor`, `max_score`, and `service_key` when NIP-85 publication is on), then `items` of `{pubkey, position, rank, score, followers}` and the keys of a page (`next`, `plan`, `as_of_ms`). `seeds` and `service_key` are npubs, as in the author document; `pubkey` and `seeds_hash` are hex. With no seeds, also when an earlier file had some: `404 not-found` with `what` `ranking`, the text "no ranking: set `[rank] seeds`, for example your own key" and the steps of the setup gap `ranking` as its `fix` (exit 4: a retry never helps). A `pubkey` that is no node of the graph: `404 not-found` with `what` `author`, "not in the graph of run N", never a rank of 0. With seeds and no converged run yet, or a graph over the memory bound: `503 rank-unavailable` with `state` (`no_converged_run`, `over_memory_bound`), the last run row (`last`), for a graph over the bound its counts, its need and the bound (`over`), and `retry_after_s` (exit 1): 300 before the first run, 3,600 when only the next insert day can give one (start values). A run that does not converge (256 passes with the L1 change still at 10⁻⁸ or more) writes no keys: the document stays the one of the newest converged run, and `status` prints the last run with its number, `passes` and `converged: false` from `roles.maintain.rank` ([Status](#res-status), [statistics.md#rank](statistics.md#rank)); no alert fires for it. `/v1/rank` is a public resource like every other reading of the record ([Access modes](#access)). A ranking is never shown alone: the document always has the run, its seeds (whose opinion it is) and its population (`nodes`, `listed`, `dangling`, `edges`), and every page prints them above the keys. `bigbrotr rank` prints the same document; `bigbrotr rank <pubkey>` prints one item and the run. **A walk stays in its run.** The cursor names the run: a walk that began before a newer run came goes on in its own run, whose keys stay until two newer runs converged, and the cursor of a run that is gone gets `400 cursor-filter-mismatch`. So no walk holds the keys of two runs. A position that no page gave gets `400 invalid-filter`.

`GET /v1/rank?from=<pubkey>` (v0.10): the personalized PageRank from that one key over the graph of the newest converged run, estimated by the walk rule of [statistics.md#rank](statistics.md#rank). The same key and run give the same document. It needs a converged run, not seeds of its own choosing: with no run it answers as above, and so for a key that is no node of the graph. It is a public resource too. Limits hold its cost, never a token: at most 2 at once per instance, for all callers together (start value), and a third gets `429 rate-limited` with `quota` `busy` and `Retry-After`; an anonymous caller also has the limits of [Budget](#budget). A caller that goes away ends its walks and gives its place back. One estimate takes about 0.4 s and 54 MB of counters (measured, estimate: [statistics.md#rank](statistics.md#rank)). The graph is read once per run, in the name of the installation, and stays in memory until an hour (start value) passes with no request. What it needs, 4 B per edge and 20 B per node, is counted against the part of `serve` ([config.md#shares](config.md#shares)) before it is read: over it, `503 rank-unavailable` with `over_memory_bound`. While the graph of a new run is read, the one before it answers, with its run, where the two fit; else the request waits, as the first one after a start does, and past the time of its budget it gets `503 busy` while the read goes on. Parameters: `limit` (default 100, at most 1,000).

```json
{
  "format": "bigbrotr.rank_estimate/1",
  "meaning": "The personalized PageRank from this one key, estimated by walks over the graph of the run: the median relative error of a score is 0.5% at 0.001 or more and 5.4% from 0.00001 (measured on the test corpus graph).",
  "from": "3bf0c63f…aefa459d",
  "run": { "run": 412, "as_of": "2026-12-09", "nodes": 6728225, "edges": 50676898 },
  "walks": 1000000,
  "visits": 6657805,
  "items": [ { "pubkey": "3bf0c63f…aefa459d", "position": 1, "rank": 100, "score": 0.1783 },
             { "pubkey": "82341f88…fbfbe6a2", "position": 2, "rank": 78, "score": 0.0094 }, … ],
  "links": { "self": "/v1/rank?from=3bf0c63f…aefa459d" }
}
```

Release: v0.10.

<a id="res-coverage"></a>
### Coverage

`GET /v1/coverage` answers "how much of the past did the relays give us". It reads the coverage tables `coverage_month` and `coverage_span` ([statistics.md](statistics.md)), which the job builds from the closed `req` and `neg` sessions ([data.md#sessions](data.md#sessions)). Parameters: `by` (`relay`, default, or `month`), `relay`, `network`, `state`, `method` (`req`, `neg`), `status`, `since` and `until` (a day or a month: a time inside a day is `400 invalid-filter`), `month`, `limit`, `cursor`. With `by=month` only the times are allowed: a month counts each collected relay, so a `relay`, `network`, `state`, `method` or `status` is `400 invalid-filter`. Statuses and the rule "a window without an `ok` session is unknown" are those of [data.md#sessions](data.md#sessions).

```text
$ curl -s 'http://localhost:7070/v1/coverage?network=clearnet&limit=1'
{ "format": "bigbrotr.coverage/1", "items": [ { "relay": "wss://relay.nostr.bg", "method": "req", "covered_share": 0.8465818759936407,
               "windows": [ { "t_from": 1704067200, "t_to": 1796083200, "status": "ok" },
                            { "t_from": 1688169600, "t_to": 1704067200, "status": "interrupted" } ],
               "refused": 0 } ],
  "complete_to": "2026-12-09", "next": "eyJrIjpb…", "plan": "coverage", "cost": { "rows": 32228, "ms": 56 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/coverage?network=clearnet&limit=1" } }
$ curl -s 'http://localhost:7070/v1/coverage?by=month&month=2026-11'
{ "format": "bigbrotr.coverage/1", "items": [ { "month": "2026-11", "relays_collected": 1482, "relays_covered": 1294, "partial": 92,
               "refused": 40, "paused": 12, "not_asked": 44, "weighted_share": 0.91, "low_coverage": false, "events": 58200000 } ],
  "complete_to": "2026-12-09", "next": null, "plan": "coverage", "cost": { "rows": 32228, "ms": 56 }, "as_of_ms": 1796812937104,
  "links": { "self": "/v1/coverage?by=month&since=2026-11-01&until=2026-11-30" } }
```

- `by=relay`: one item per canonical relay and method that history asked, by relay URL, then method; a relay of `relay=` that is in the registry and was never asked has no item, and one that is not in the registry is `404 not-found`. The accesses (anonymous, with AUTH) are joined: a second is covered when one of them covers it.
- `windows` lists the covered and failed windows on the `created_at` axis, the newest first, up to the end of the day `complete_to` and cut to `since` and `until`, merged when adjacent with the same status; a gap between windows was never asked and is unknown. A second that a session covered is in the `ok` window alone; one that a session read as saturated ([data.md#sessions](data.md#sessions)) and none covered is `saturated`; windows of two other statuses can overlap, as two sessions asked the same time in vain. `status` keeps the items that have such a window, each with all its windows.
- `covered_share` is the time of the `ok` windows over the time that history asks for: from `[collect] since` to the end of the day `complete_to`, cut to `since` and `until`. With `since = "all"` it starts at the oldest `created_at` that a session of the relay and the method asked or covered. It is `null` when nothing is asked for in that range.
- `refused` counts the sessions of the relay and the method, on any of its addresses, that ended `refused_auth`, `refused_size` or `refused_age` up to the end of the day `complete_to`. The document does not say which window comes next: the queue of the scheduler is only in the memory of `collect`.
- `by=month`: one item per `created_at` month that history asks for, up to the month of `complete_to`, the newest first. They start at the month of `[collect] since`; with `"all"` at the oldest month that a session asked, which can be 1970-01: so the newest come first. With `since = "none"` there is no item. Each relay of `relays_collected` ([Denominators](#denominators)) is counted once, in the first of these that holds for it, with the kind-less form: `relays_covered` (its sessions cover at least 90% of the month's window for every kind not skipped, and it could have held events of the month: its oldest event is not younger than the month and no retention horizon cuts the month, [statistics.md#coverage](statistics.md#coverage)); `partial` (covered, but less); `refused` (no covering session, and a session over the month ended `refused_auth`, `refused_size` or `refused_age`: the presence reason `refused`); `paused` (no covering session, and a session over the month ended `refused` at a host pause, which covers up to the point reached, [data.md#sessions](data.md#sessions)); `not_asked` (no session over the month yet, or none that gave a second of it or was refused: the presence reason `not_asked`). So `relays_covered + partial + refused + paused + not_asked = relays_collected` (a relay that could not have held the month counts as `partial`). `weighted_share` and `low_coverage` follow [Denominators](#denominators). `events` is the exact count of stored events of the month (`kind_day`).
- `complete_to` is the last insert day that the job has closed for the tables of the resource (`coverage_month`, `coverage_span`, `kind_day`, `relay_day`), on both forms; before the first one it is `null` and `items` is empty. The items of one page are all of one form. While the job closes the next day, a relay that gained the month on that day is in `partial`: the denominators are those of `complete_to`.
- The words are those of [Presence](#presence): one word, one meaning, on both resources.
- `bigbrotr coverage` prints this document.

Release: v0.4 (CLI); v0.6 (HTTP).

<a id="res-meta"></a>
### Meta

```text
$ curl -s http://localhost:7070/v1/meta
{
  "format": "bigbrotr.meta/1",
  "software": { "version": "0.6.0", "commit": "3f9c2ab" },
  "schema": { "clickhouse": 9, "postgres": 6 },
  "access_mode": "public",
  "source": { "name": "Example Observatory", "npub": "npub16277…af3ram" },
  "collect": [ { "from_ms": 1767312000000, "to_ms": null, "config_hash": "e67d23e7820c", "provenance": "all", "since": "all", "networks": ["clearnet"],
                 "levels": { "20000-29999": "skip", "default": "full", "encrypted": "lean" } } ],
  "record": { "first_insert_day": "2026-01-02", "complete_to": "2026-12-09", "covered_months": ["2026-01", "2026-11"] },
  "imports": [ { "import_id": 1, "name": "export:staging", "day": "2027-01-12" } ],
  "identity": { "name": "Example Observatory", "contact": "mailto:ops@example.org" },
  "surfaces": { "api": true, "web": true, "census": "full", "geo": false, "relay": false, "search": "disabled", "nip66": false, "nip85": "off", "rank": "no_seeds" },
  "collection": { "roles": ["collect", "census"], "scope": "registry", "relays": null },
  "statistics": { "complete_to": "2026-12-09" },
  "limits": { "page": { "default": 100, "max": 500 }, "ids": 1000, "body_bytes": 65536,
              "budget": { "max_rows_to_read": 20000000, "max_time_ms": 5000 },
              "quota": { "unit": "rows", "per_minute": 200000000, "requests_at_once": 4 } },
  "search_analyzer": null, "search_kinds": null, "search_progress": null,
  "as_of_ms": 1796812937104,
  "links": { "self": "/v1/meta" }
}
```

`/v1/meta` is the one source of what an installation has, for every surface: the web states, the API and the CLI read their "not recorded", "not collected" and "not measured by this installation" from it ([web.md#states](web.md#states)). One function of the core gives the reason of each missing word, from `collection`: the pages and the texts of the CLI print it after the label of the word. `collection.roles` lists the roles that ask relays here: `collect` unless the configuration stores no kind, `census` unless `surfaces.census` is `"off"` (`["census"]` for a monitor-only installation); `collection.scope` is `registry` (every relay of the registry) or `list` (only the relays of a list, with their count in `relays`); `census` is `"off"` or `"full"`: `"off"` when the census role does not run (no status row of `census`, or its `state` is `stopped`, [Status](#res-status)). No key of `bigbrotr.toml` turns the census off: the service runs always ([deploy.md#services](deploy.md#services)), and `docker compose up -d --no-recreate census` starts it again; a census that stopped without a clean exit is `stale`, keeps its level here, and its relays read health `unknown` ([Conventions](#conventions)). `search` is `"disabled"`, `"building"` or `"ready"`; `search_progress` is the share of the text index built, 0 to 100, while `search` is `building`, and `null` otherwise (read from the build of maintain, [Text search](#search)); `search_analyzer` names the analyzer of the text index, `{"name": "bigbrotr", "version": 1}` for analyzer v1, and `search_kinds` gives the kinds that a search reads, as closed runs (`[[0, 1], [9, 9]]`); both are `null` while `search` is `disabled` ([Text search](#search), v0.9); `rank` is `"no_seeds"`, `"no_converged_run"`, `"over_memory_bound"` or `"ready"`; `nip66` says whether NIP-66 publication is on; `nip85` is `"off"`, `"served"`, `"pushed"` or `"served_and_pushed"`. Provenance periods and the levels per kind are in `collect`, the configuration periods; an installation with only imported data has `collection.roles` empty and its imports in `imports` (`name`: what was read; `day`: the day on which the run ended). `identity` holds `[identity] name` and `contact` as the file writes them ([config.md#identity](config.md#identity)), each `null` when unset: the same contact that the `User-Agent` sends to relays; the page `/about` prints it.

**What meta holds for a reader from outside.** `access_mode` (the vocabulary keeps `access` for `anon` and `auth` of a session). `collect` is the list of the configuration periods, in the shape of the manifest of an export ([data.md#export](data.md#export)): `from_ms`, `to_ms`, `config_hash`, `provenance`, `since`, `networks`, `levels`; with it the `config_hash` of any cut resolves here, for a reader with no token. `levels` has the level of each kind rule, and with a limit on large contents `content_max` in bytes, a number ([config.md#content-max](config.md#content-max)). A start of collect that changes none of them begins no period. `since` is the oldest day that history asks for (`YYYY-MM-DD`), `"all"`, or `"none"` with no history. `source` is `{"name", "npub"}`, as in a cut. `record` gives the span of what can be read: `first_insert_day`, `complete_to`, and the first and the last `created_at` month that an `ok` session covers; `complete_to`, here and in `statistics`, is the last insert day that every daily table of the statistics has, `null` before the first one. While ClickHouse does not answer, `collect`, `record`, `imports` and `statistics` are `null` and the document is a `200`: the rest comes from PostgreSQL and the file, so the page `/about` stays. `limits` holds the limits of the caller, with `budget` inside ([The index](#res-index)); in `quota`, `per_minute` or `requests_at_once` is `null` for a caller without that limit. `bigbrotr meta` prints the document of a request with a token.

`/v1/meta` holds no host names, paths, relay lists or resource values. In `public` mode it is served to anonymous requests with the anonymous budget; in `private` mode it needs a token like every resource. The page `/about` renders it ([web.md](web.md#about)).

Release: v0.3 (the data, `identity`); v0.6 (HTTP, `bigbrotr meta`); v0.9 (`search_analyzer`, `search_kinds`, `search_progress`).

<a id="res-status"></a>
### Status and configuration

`/v1/status` is the resource of the status page and of an external check. `bigbrotr status --json` prints the same document. It reads the status row that each role writes to PostgreSQL every 10 s, and the table `alert_state` that `maintain` writes from those rows ([flow.md#alerts](flow.md#alerts)), so it works with ClickHouse stopped.

```text
$ curl -s -H "authorization: Bearer $OPS" http://localhost:7070/v1/status
{ "format": "bigbrotr.status/1", "bigbrotr": "0.6.0", "as_of_ms": 1815126000000,
  "verdict": { "state": "fail", "reason": "CollectionPaused", "value": "41 GB free, live stops below 41 GB",
               "fix": ["bigbrotr status disk"] },
  "setup": [ { "id": "heartbeat", "state": "off",
               "fix": ["write the URL into the secret file secrets/heartbeat_url", "bigbrotr config env",
                       "docker compose up -d"] } ],
  "config_hash": "5e1d07c2", "config_error": null, "config_applied": true, "not_applied": [], "generated_current": true, "config_fix": [],
  "schema": { "postgres": 6 }, "collects": true,
  "roles": {
    "collect": { "state": "paused", "config_applied": true, "since_ms": 1810107600000, "heartbeat_age_s": 4, "held_by": null,
      "relays": { "live": 0, "beyond_live_budget": 0, "connecting": 1641, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 159, "paused": 9, "refusing": 3,
                  "history": 1812, "history_done": 1211 },
      "ingest": { "events_per_s": 0.0, "received_per_s": 0.0, "dedupe_hit_share": 0.0, "repeated_bodies_share": 0.0 },
      "governor": { "credit_share": 0.0, "parts_max": 87, "merge_pool_share": 0.31, "wanted": 12408, "delayed_inserts": 0 },
      "history": { "days_left": null, "end": null },
      "bottleneck": "permits" },
    "census": { "state": "running", "config_applied": true, "since_ms": 1810107600000, "heartbeat_age_s": 7,
      "last_check_ms": 1815125760000, "last_round_ms": 1815125700000, "clock_offset_s": 0,
      "relays": { "up": 1684, "down": 125, "unknown": 3, "refusing": 3,
                  "addresses": 1240, "addresses_cdn": 61 } },
    "serve": { "state": "running", "config_applied": true, "since_ms": 1810107600000, "heartbeat_age_s": 0,
      "listen": "127.0.0.1:7070", "access_mode": "private", "requests": 1204 },
    "maintain": { "state": "idle", "config_applied": true, "since_ms": 1810107600000, "heartbeat_age_s": 9,
      "next": [ { "job": "backup", "at_ms": 1815126720000 }, { "job": "backup_verify", "at_ms": 1815128520000 } ],
      "keep": null, "text_index": null, "rank": null, "migration": null,
      "waits_for_space": null, "statistics_held_by": null, "refetch": null } },
  "stored": 859347126,
  "seen": { "events": 857204118, "relays": 1702, "since_ms": 1801563120000,
            "events_today": 401220, "events_yesterday": 1104871 },
  "sightings": { "count": 8301557004, "relays": 1688, "first_seen_ms": 1810113101000,
                 "last_seen_ms": 1810598289000, "span_s": 485188, "as_of": "2027-05-17", "so_far_ms": null,
                 "missing": {} },
  "imported": { "import_id": 3, "source": "export:Alice archive", "started_ms": 1810090443000,
                "ended_ms": 1810094043000, "events": 2143008, "ok": true },
  "traffic": { "month_bytes": 1500000000000, "cap_bytes": 6000000000000, "cap_reached_ms": null },
  "lag": { "admit_s": null, "epoch_s": 2.0, "chain_s": 0.31, "derived_s": 0.9, "live_p95_s": null },
  "disk": { "used_bytes": 412004118000, "free_bytes": 41000000000, "volume_bytes": 466000000000,
            "refuse_bytes": 31000000000, "collection_guard_bytes": 41300000000, "history_guard_bytes": 51700000000,
            "days_to_history_guard": 0 },
  "memory": { "collect": { "used_bytes": 402653184, "limit_bytes": 1638924288 },
              "clickhouse": { "limit_bytes": 3629046637 },
              "postgres": { "limit_bytes": 175599030 } },
  "backup": { "target": "s3", "last_ok_ms": 1815014400000,
              "verify": { "cycle_done": 41, "cycle_total": 112, "last_failure_ms": null,
                          "last_proven_ms": 1814089200000, "unproven": 0 } },
  "notify": { "on": true, "last_sent_ms": 1815124320000, "last_error": null },
  "heartbeat": { "on": false, "last_sent_ms": null, "last_error": null },
  "alerts": [ { "name": "CollectionPaused", "severity": "critical", "since_ms": 1815124320000,
                "value": "41 GB free, live stops below 41 GB", "fix": ["bigbrotr status disk"],
                "doc": "https://bigbrotr.com/docs/0.6/alerts#collection-paused" },
              { "name": "DiskLow", "severity": "warn", "since_ms": 1814872800000,
                "value": "41 GB free, below 62 GB", "fix": ["bigbrotr status disk"],
                "doc": "https://bigbrotr.com/docs/0.6/alerts#disk-low" },
              { "name": "HistoryCreditZero", "severity": "warn", "since_ms": 1815033480000,
                "value": "history speed 0 %", "fix": ["bigbrotr status history"],
                "doc": "https://bigbrotr.com/docs/0.6/alerts#history-credit-zero" },
              { "name": "BackupLate", "severity": "warn", "since_ms": 1815108000000,
                "value": "last backup 31 h ago", "fix": ["bigbrotr backup run"],
                "doc": "https://bigbrotr.com/docs/0.6/alerts#backup-late" } ],
  "alerts_ended": [ { "name": "RefusedHigh", "severity": "warn", "since_ms": 1815061200000, "ended_ms": 1815084600000 } ],
  "warnings": [],
  "pending": [ { "name": "LiveLagHigh", "since_ms": 1815125880000, "fires_ms": 1815126180000 } ],
  "wrong_values": [],
  "links": { "self": "/v1/status" } }
```

- `verdict` is the ten-second answer: `ok`, `warn`, `fail`, `starting` (the roles started in the last 30 s and maintain has evaluated no rule yet, or the first row of collect comes, for which it has 2 min) or `unknown`, with its first reason and that reason's fix, by the rule of [flow.md#alerts](flow.md#alerts): `fail` when the disk is below the collection guard, when a role is `stale` or when a firing alert has severity `critical`; `warn` when a role is `late`, or for any other firing alert or warning; `unknown` when no rule was evaluated in the last 30 s ([flow.md#who-watches](flow.md#who-watches)); `ok` otherwise. One reason vocabulary on every surface: `reason` is the name of an alert or a warning of [flow.md#alerts](flow.md#alerts) (`RoleDown` for a stale role, `RoleLate` for a late one, `DiskLow`, `PartsHigh`, …), `null` when the verdict is `ok`, `starting` or `unknown`; the CLI prints the same name. With a record that this release cannot use, as after an upgrade that did not end, `status` of the command gives the reason `SchemaRefused`, which is no alert: its `value` says what the two schemas are and its `fix` how to go on, in place of the roles that cannot start on it. `value` is what gave the verdict: the value of that alert, `collect late 47 s: a write takes long`, or why the verdict is `unknown` (`maintain does not run`) or `starting` (`the first numbers of collect come in the first 2 min`); `null` when it is `ok`. Two states are `warn` with a `null` reason, as no rule fires: a collect that its operator stopped (`value` is `collect is stopped: no relay is read`) and one that waits for a prune (`collect waits for a prune: no relay is read until it ends`).
- `setup` lists the parts of the installation that are not set up, each with its `id` from a closed list (`backup`: no backup target, or with the state `off` a target at which each `backup run` is refused, as after a restore ([deploy.md#target-owner](deploy.md#target-owner)); `notify`: no `notify_url`; `heartbeat`: no `heartbeat_url`; from v0.10 `ranking`: no `[rank] seeds`), its `state` (`none` or `off`) and the steps of its fix: each ends with `bigbrotr config env`, then `docker compose up -d`, also for a secret file, which a role gets only once `config env` has seen it; that of a refused backup is the way on of the refusal. A setup gap never sets the verdict: a new default installation answers `ok`, and a real `warn` stays visible. `BackupLate` fires only when a backup target is set. The CLI prints the list as one line, `setup  backup none · heartbeat off`, and prints no line when the list is empty. maintain, the role that reads the three targets, writes the list in the `fields` of its `role_status` row ([data.md#postgresql](data.md#postgresql)), so `setup`, `notify` and `heartbeat` are `null` until it has run.
- `collects` says whether the configuration names a relay and stores some kind, so that a collect is to run. With `false`, `relays` is `[]` ([config.md#which-relays](config.md#which-relays)) or every kind is `skip` ([config.md#questions](config.md#questions)), and an absent `roles.collect` is no fault; with `true`, it is a collect that has not given a first tick.
- `roles` is an object keyed by role name (`collect`, `census`, `serve`, `maintain`): a role is read as `.roles.collect`, and a role that does not run is absent. Each role has `state` (`running`, `idle`, `paused`, `stopped`, `late`, `stale`; `paused` is collect at the collection guard: every live subscription is closed, the sockets stay open with pings, and reading starts again by itself above the guard ([flow.md#disk](flow.md#disk)); the alert `CollectionPaused` fires while it holds; no role writes it: `status` reads it from `live = 'closed'` of the `governor` row, and `stopped`, `late` and `stale` win over it, because the row stays `closed` when collect stops at the guard; `paused` is also a collect that waits for a prune, with `held_by` `prune` and no alert, [flow.md#late-role](flow.md#late-role)) and `config_applied` (true when the file is applied to the role: the hash that the role loaded equals the hash of the role that the install folder gives now, [config.md#reload](config.md#reload); `null` for a `stopped` or `stale` role, which is not compared; the `config_applied` of the document is `true` when it is true for every role that is compared, `false` when one differs, and `null` when none is compared), `since_ms`, `heartbeat_age_s`, and the fields of its versioned status row ([flow.md#status](flow.md#status)): relays, ingest and governor for collect; the last check, the offset of the clock and the relays for census; listen address, access mode and the requests since its start for serve; next jobs for maintain. A role whose last sign of life is older than 3 ticks is `stale`; one whose process lives and whose heartbeat is older than 3 ticks is `late` for as long as it lives, also after the 10 min that make it `RoleDown` ([flow.md#late-role](flow.md#late-role)). `collect.held_by` is `prune` while collect waits for a prune, `chain` while an epoch of collect has been open for more than 3 ticks, else `null`.
- `maintain.keep` (v0.4) is the removal that `keep` has announced ([config.md#keep](config.md#keep)): `{"month", "at_ms", "keep"}`, the `created_at` month that goes, as `YYYY-MM`, the time from which maintain removes it (24 h after the announcement), and the value of the key that chose it; `null` while no removal is announced. maintain writes it in the `fields` of its `role_status` row from the announcement that the `keep` round keeps ([data.md#postgresql](data.md#postgresql)). `status` prints it on the maintain line as "keep removes 2025-06 in 23 h (keep = 18 months)".
- `maintain.text_index` (v0.9) is `{"state", "progress", "kinds", "stop"}`: the state of the text index and the share built, 0 to 100, the values of `surfaces.search` and `search_progress` of [Meta](#res-meta), from the build of maintain; `kinds` is the set of the search as closed runs, `[[0, 1], [9, 9]]`; `stop` is `null`, or after a stop for memory `{"reason": "memory", "step", "at_ms"}`, `step` being the write that failed: `insert`, `merge` or `build` ([config.md#search-guard](config.md#search-guard)); `status` prints it, and the alert `TextIndexStopped` has its fix. The whole field is `null` while search is `disabled` with no stop recorded. `maintain.rank` (v0.10) says where the ranking stands: `state`, the word of `surfaces.rank` of [Meta](#res-meta); `in_force`, the number of the newest converged run, whose keys every surface shows (`null` when there is none); `last`, the newest run of `rank_runs` (`{"run", "as_of", "passes", "converged"}`, `null` before the first); and `over`, the graph that did not fit in the memory bound, when no run came after it (`{"as_of", "nodes", "edges", "need_bytes", "bound_bytes"}`, else `null`). A run in force stays in force while a later graph is over the bound. The whole field is `null` with no seeds. `status` prints them as "text index build (41 %)" and "rank  run 413 of 2026-12-10 · 256 passes · converged: false · run 412 in force".
- `maintain.migration` (v0.10) is the heavy migration whose rewrite has not ended, of several the one with the lowest number ([cli.md#migrate](cli.md#migrate)): `{"name", "state", "partitions", "partitions_done", "bytes", "missing_free_bytes"}`, with `state` `waiting` (it asks for `--confirm`), `queued`, `running` or `failed`; `null` when there is none. `missing_free_bytes` is the free space that the next partition still needs, `null` when there is room. maintain writes it in the `fields` of its `role_status` row, from the ClickHouse ledger, the `job` row of the migration and the sizes of the moment. `status` prints it as the line `migration`, with the command `bigbrotr migrate --confirm=<name>` while it is `waiting` or `failed`.
- `maintain.waits_for_space` (v0.10) is the statistics table whose run did not start because the disk has no room for it ([statistics.md#author-dist](statistics.md#author-dist)), or `statistics` for the daily ones together ([flow.md#days](flow.md#days)): `{"table", "need_bytes", "missing_free_bytes"}`, the space that the run needs and the free space that was missing at its last try; `null` when there is none. maintain tries again each hour, and after a restart at once. `status` prints it on the line `maintain`.
- `maintain.refetch` is where the refetches stand ([collect.md#refetch](collect.md#refetch)), as maintain last read their `job` rows: `open`, the first one that is not done, with its `kind`, `started_ms` and `events` (`null` while it waits), the events below the level at its start, and those `asked` and with `no_holder` so far; `behind`, the kinds that wait after it, in their order; and `ended`, the last one that ended by itself, with `raised`, `not_served` and `no_holder`. `null` when none is open and none ended.
- `maintain.statistics_held_by` (v0.4) is `prune` while a `prune` or a `keep` removes whole months: no day of the statistics is counted until it ends ([data.md#prune-stats](data.md#prune-stats)). `null` while nothing is known to hold them. `status` prints it on the line `maintain`.
- `collect.relays.paused` and `collect.relays.refusing` count the relays whose host is paused after a refusal, by the one rule of [census.md#refusals](census.md#refusals): run of refused rounds shorter than 7 days ("waiting (rate limit)"), 7 days or more ("refuses this installation"); `beyond_live_budget` counts the relays beyond the live budget or the per-address cap, collected by the daily `req` revisit ([collect.md#relays](collect.md#relays)); `spent` counts the relays whose live socket waits for a new connection, as the shared budget of the relay or of its host is spent ([collect.md#limits](collect.md#limits)); `bigbrotr status relays` names them; `first_dial` counts those of `connecting` that wait for their first connection since collect started (not a relay flagged `broad filters refused`, which waits for its next probe, [collect.md#class](collect.md#class)), and `first_dial_s` is about how many seconds until each had it, `null` when none waits ([collect.md#turns](collect.md#turns)). `ingest.dedupe_hit_share` is the share of the received events that the dedupe map answered ([collect.md#dedupe-map](collect.md#dedupe-map)).
- `lag` gives seconds per stage: each stage is its own p95, and `live_p95_s` is the live lag, receive → queryable measured end to end, so the stages do not add up to it. The live lag is the largest of three numbers: the p95 of the copies acknowledged in the last minute, the age of the oldest live copy that no acknowledged epoch covers, and the age of the epoch of live in flight. Why the second: while an epoch is held, or each epoch ends with the same W, no copy is acknowledged, and a p95 alone would say 0. The third is what a chain that stands still leaves when no copy waits: it counts above 5 s (the target of the lag) and while the process that sealed it lives: one that a killed collect left is no lag of now. `epoch_s` and `chain_s` are of live ([flow.md#lanes](flow.md#lanes)): `chain_s` is the p95 of its last 30 epochs, or that same age when it is longer. How much of its epoch the chain of history takes is in `status collect` and `status history`. `status` prints this number, and `LiveLagHigh` reads it. `disk` gives the free bytes, the engine refusal and the collection and history guards in bytes as computed or set ([flow.md#disk](flow.md#disk)), and the days until the history guard at the 7-day growth (`null` while growth is not known). `memory` gives the limit and cgroup reading per service.
- `backup` gives the kind of the target (`s3` or `file`, never its address), the last good backup and what `backup verify` proved of it ([deploy.md#backup-verify](deploy.md#backup-verify)): the progress of the cycle, the last failed proof (`null` once the next backup starts that partition again), `last_proven_ms`, the start of the last proven backup (every partition of the newest one was proven on it or on a later one; `null` while a partition has no passed proof), and `unproven`, the count of those partitions, from the rows that maintain and the backup commands write ([data.md#postgresql](data.md#postgresql), "Backup runs"); `null` as a whole before maintain has run. `notify` and `heartbeat` say whether the secret files `notify_url` and `heartbeat_url` exist (`on`: no such gap in `setup`) and give the last delivery, from the rows of `alert_state`: `last_error` is `null` after a request that was answered with a 2xx, and `last_sent_ms` is its time. While requests fail, `last_error` is the error and `last_sent_ms` the time of the first change that no request has delivered since the last answered one, for `status` to print "failed since"; for the heartbeat, which is not retried, the time of the last request. A target that is off gives neither. The URLs are never printed ([deploy.md#monitoring](deploy.md#monitoring)).
- `alerts` lists the firing alerts (name, rule, value, severity, since_ms, `fix`, `doc`: the page `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`), evaluated by `maintain`; the same alerts go to `notify_url` when they start and when they end. `warnings` lists the firing warnings of [flow.md#alerts](flow.md#alerts) (`PartsHigh`, `ChainSlow`) with the same fields; they wake nobody. `alerts_ended` lists the alerts that ended in the last 24 hours (`name`, `severity`, `since_ms`, `ended_ms`), from `alert_state.resolved_at`. `pending` lists the rules whose condition holds and has not fired them yet: `name`, `since_ms`, and `fires_ms`, when the rule fires if the condition holds until then; `status` prints it beside the value that the rule judges. maintain writes it into its own status row, so it is `null` while maintain evaluates nothing.
- `wrong_values` names each value of the row of collect that no collect gives (`ingest.dedupe_hit_share 1.5 is not a share from 0 to 1`), after a crashed writer or a fault of this build: the document then holds the nearest value that is possible, and every other value as it was read, because a screen for a bad moment never goes empty. `[]` with none, `null` without a row of collect.
- `census.relays` counts the `active` relays that the census measures, by their word at the time of this answer ([census.md#health-word](census.md#health-word)): `up`, `down` and `unknown` add up to all of them, and `refusing` is the part of `unknown` that has refused this installation for 7 days. They are `null` while the census is stopped. `addresses` and `addresses_cdn` are of its last tick.
- `serve.listen` is the address of serve for the computer of this installation: `127.0.0.1` with the port that Compose publishes, `BIGBROTR_HTTP_PORT` of `.env` as the container has it; outside Compose, the address that serve listens on.
- `stored` is how many events the record has got: `events` of `seen`, the new events of each import, all its readings together ([data.md#import](data.md#import)), and what a restore found more or less than these say ([data.md#recount](data.md#recount)). It is the number of the first screen, and of a count with no condition ([Counts](#count-of-all)). It holds with ClickHouse down. A later removal does not lower it, but for an import that is undone; a restore counts the record, so the events removed before are then out of it. `null` before the first event of either.
- `seen` says what collect has written since the first start: `events`, `relays` (the relays that gave or announced one of them; `null` with `provenance = "off"`, when no row says which relay gave an event: not known is no 0), `since_ms`, and `events_today` and `events_yesterday` (new events of the two UTC days). The writer counts them at each acknowledged epoch and keeps them in the PostgreSQL table `seen`, one row for each lane of its writer, so they hold with ClickHouse down; an import is not in them. `seen` is `null` before the first acknowledged epoch: `migrate` seeds no row. `traffic` is `null` with no `transfer_per_month`; else `month_bytes`, `cap_bytes` and `cap_reached_ms`, the instant the cap is reached at the mean rate of this month so far, `null` when the month ends first ([flow.md#transfer](flow.md#transfer)). The history line of the first screen reads `relays.history` and `relays.history_done` of collect, and `days_left` of its `history` object (`null` while collect has run for less than an hour or no history is left; `end` names the host that sets the end, or `bandwidth`); it says `stopped at the history guard` while `disk.free_bytes` is below `disk.history_guard_bytes`, and no field holds the instant. The disk line reads `disk.used_bytes`, `disk.free_bytes` and `disk.volume_bytes`, the size of the file system of the data folder (the `store` part of the `governor` row has it); the document names no folder, because serve gives the same document and does not know it. These are the fields of the first screen of [cli.md#status](cli.md#status); a value with no field is not on the screen. The fields of the document take the words of the vocabulary: `dedupe_hit_share`, `repeated_bodies_share`, `credit_share` and `merge_pool_share` (a part of a counted whole is `*_share`), `received_per_s`, `collection_guard_bytes`, `history_guard_bytes`, `days_to_history_guard`, and `access_mode` of serve.
- `sightings` is the [one count of sightings](statistics.md#sighting-count): `count`, the `relays` that they are on, the first and the last arrival (`first_seen_ms`, `last_seen_ms`, `span_s`), all up to the closed insert day `as_of`, or, before the first one, at `so_far_ms`. It is the one part of this document that ClickHouse holds. It is read apart, in at most 1 s: with ClickHouse down each value is `null` with the word `not_read`, and every other field is as it was. Its `relays` are not those of `seen`, which has each address that gave an event up to now.
- `imported` is the import that started last ([data.md#import](data.md#import)), read from its `job` row: `import_id`, `source` (the name in `imports.source`, a text that the source can give), `started_ms`, `ended_ms` (`null` while it runs and after a stop: the same command goes on), `events` (the new events that it has stored) and `ok` (`false`: rows were left out; `null` before the end). `null` with no import. No rule reads it: an import never sets the verdict.
- Not read is `null` ([Conventions](#conventions), "Unknown is not zero"): a value that `status` did not read is `null`, never 0, `false`, `""` or `[]`, and its key stays. `governor.parts_max` and `governor.merge_pool_share` are `null` when the last governor tick could not read the engine (`p` and `m` of the `governor` row are NULL), `governor.credit_share` when the history cap is 0, `governor.delayed_inserts` (the inserts that the engine delayed in the last governor tick) when that tick did not measure them (no `delayed_inserts` key, or no count, in the `store` part of the `governor` row, [flow.md#status](flow.md#status)); each key of `lag` is `null` while its stage has no sample (no `collect` part in the `governor` row, no `batch` row of collect). `disk` is `null` until the first `governor` row is there ([flow.md#who-watches](flow.md#who-watches)). `memory` always has the three services `collect`, `clickhouse` and `postgres`, each with `limit_bytes`, its share of `memory` ([config.md#shares](config.md#shares)); `collect` has `used_bytes` too, `null` while it gave no reading, and no role reads the cgroup of an engine. `schema.postgres` is the highest `version` of the PostgreSQL ledger ([data.md#migrations](data.md#migrations)), read from v0.2; the ledger of ClickHouse has no key here, and `doctor` gives both. `config_applied` is read from the status rows: at its start a role writes the hash that it computed from what it loaded, with the function of `config env`, as `config_loaded`; `status` compares it with the hash that the same function gives for the role from the install folder ([config.md#reload](config.md#reload)). `config_hash` is the hash of the file that `status` reads. `generated_current` is `false` when an input of `config env` changed after its last run (`deploy::env::stale()`, [deploy.md#compose](deploy.md#compose)), and `null` where `status` reads no install folder. In the container of a role (`docker compose exec collect bigbrotr status`) there is none, and the file at the default path is that of the role: so `config_hash`, `generated_current`, `config_fix` and each `config_applied` are `null`, and `status` and `doctor` say nothing of the configuration and give no warning of it. `not_applied` names the services that run something else than the files say, `clickhouse` and `postgres` too: their compared state is the hash of the settings that `config env` wrote for them ([config.md#reload](config.md#reload)), and `[]` when every service runs the files. `config_error` is the first error of `bigbrotr.toml`, a key file that a value needs and that is not there too, but not in the service `reader`, which has no key file ([security.md#secrets](security.md#secrets)); `null` with none: the roles run on the file applied last, so the document says what they do, and the keys that need the wrong file are `null`. `config_fix` holds the commands of the one way, `["bigbrotr config env", "docker compose up -d"]`, `["bigbrotr config check"]` beside a `config_error`, and `[]` when the file is applied and the generated files are current. serve reads its own file and sees neither `bigbrotr.toml` nor the install folder, so on `/v1/status` these six keys and the `config_applied` of each role are `null`, and `/v1/config` gives the hash that each role loaded; the command reads the files of now. `setup`, `backup`, `notify`, `heartbeat`, `alerts` and `warnings` are `null` as a whole until `status` reads their source: inside them `[]` and `"target": null` mean "read, and none". The governor writes the `store` part with each `governor` row ([flow.md#status](flow.md#status)): a row whose `store` part lacks `tables_bytes`, `volume_bytes` or `disk_free_min_bytes` is broken, and `status` exits 1 with problem `status-row`, never 0 for `disk.used_bytes` and never the floor of the file for the thresholds. The verdict judges what the document holds: with `alerts` `null` no rule was ever evaluated, so it is `fail` or `warn` for a role, else `unknown`, never `ok`. The text prints `—` or "not read" for each such value ([cli.md#output](cli.md#output)); `status history` and `--json` say the same for the same row.

<a id="res-status-hours"></a>
**The status over time**, `GET /v1/status/hours?last=day|month|all`: what the status page draws ([web.md#status](web.md#status)), for an operator token. The source is the PostgreSQL table `status_hour`, one row an hour ([flow.md#hours](flow.md#hours)), so it answers with ClickHouse stopped.

```text
$ curl -s -H "authorization: Bearer $OPS" 'http://localhost:7070/v1/status/hours?last=day'
{ "format": "bigbrotr.status.hours/1", "as_of_ms": 1796707800000, "last": "day",
  "from_ms": 1796698800000, "step_ms": 3600000,
  "items": [
    { "events": 412877, "delay_p95_ms": 1240, "disk_free_bytes": 903400000000, "tables_bytes": 312004118000,
      "memory_bytes": 1250000000 },
    { "events": null, "delay_p95_ms": null, "disk_free_bytes": null, "tables_bytes": null, "memory_bytes": null },
    { "events": null, "delay_p95_ms": 980, "disk_free_bytes": 903100000000, "tables_bytes": 312311206000,
      "memory_bytes": 1210000000 } ],
  "links": { "self": "/v1/status/hours" } }
```

- `last` is how far back: `day` (without the parameter), the last 24 hours by hour; `month`, the last 30 days by day; `all`, the last 392 days by two weeks, each from a Monday on. `from_ms` is the start of the first item and `step_ms` the length of each one, in UTC. The list has no hole and ends with the period of now; it begins with the first row when the installation is younger.
- `events` are the new events that collect wrote in the period: the difference between the count of its first row and that of the first row of the next period, and for the period of now up to its newest row. `delay_p95_ms` is the time from the receipt of a live event to its row in ClickHouse, the 95th percentile of the last minute before the tick, and the highest of the period; it is of live events alone, never of history. `disk_free_bytes` is the lowest, `memory_bytes` (of collect) the highest and `tables_bytes` the last of the period.
- **A period with no row is null in every field**, never 0: maintain or ClickHouse was down. `events` is null too where the row at one of its two ends is missing, and `delay_p95_ms` where no live event came in the minutes that were measured.

`/v1/config` returns the configuration that serve loaded, the keys of its own file ([config.md#reload](config.md#reload)), without secrets, the values derived at start, and the hash that each running role loaded (`config_loaded`, `null` for a role that does not run or whose status row holds none). `values` has one `{"key", "value"}` per key in the order of [config.md#reload](config.md#reload), the value as the file writes it, the default where the file has none, `null` for a key with no default that is not set; a key that names a secret file gives its path, never its bytes, and `census.directories` gives the name and the host of each entry, as `config check` prints them, because a query can hold a token. The derived values are `memory`, `collect`, `disk`, `traffic` and `filters`, as `config check --json` has them, and `history_from`: the first day of history, `all`, or `none`. `collect` is `null` on a serve that has no seed list ([census.md#seeds](census.md#seeds)). The hashes come from the status rows in PostgreSQL, the rest from the start of serve: the document never reads ClickHouse. `/v1/status` and `/v1/config` are operator resources: they need a token in both access modes and are never served to an anonymous request.

Release: resources as in the table above; `status` on the CLI from v0.2, where `setup`, `backup`, `notify`, `heartbeat`, `alerts`, `alerts_ended` and `warnings` are `null` and the verdict judges the roles alone; the full verdict rule, `setup`, `alerts`, `warnings`, `backup`, `notify` and `heartbeat` from v0.3; `config_hash`, `config_applied`, `generated_current` and `config_fix` from v0.3; `collects` from v0.5; `maintain.keep` from v0.4, `maintain.text_index` from v0.9, `maintain.rank` and `maintain.migration` from v0.10.

<a id="errors"></a>
## Errors

Every error is `application/problem+json` (RFC 9457), schema `bigbrotr.problem/1`: `format`, `type`, `title`, `status`, `detail`, `fix`, `request_id`, and the fields of the type. The CLI prints the same document with `--json` when a command fails; there `status` is the HTTP status the same error has in the API, and `request_id` is absent. `type` is a relative path that the instance documents in `/docs/problems`.

```text
$ curl -si 'http://localhost:7070/v1/events/count?kinds=1&since=1577836800&until=1796083200&%23x=y'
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
  "fits": { "since": 1782442800, "estimate": true },
  "fix": ["add authors", "narrow since/until", "use SQL for scans"],
  "request_id": "01JEZ7B1Q0D5F8T2W6H4Y9M3KC"
}
```

The problem of `invalid-filter` has `errors`, one object per refused field, and no other type has the key: `field` is the name of the parameter (`#t` for a tag, empty when the whole filter is refused), and `reason` says why and which form is right. It begins with the value, as a JSON string, when the value has at most 40 characters and can hold no secret: no `nsec`, no 16 hex digits in a row, no address with a user or a path.

```text
$ curl -s 'http://localhost:7070/v1/events?kinds=70000&limit=501'
{
  "format": "bigbrotr.problem/1",
  "type": "/docs/problems#invalid-filter",
  "title": "The filter is not valid",
  "status": 400,
  "detail": "kinds: 70000 is not a kind: a number from 0 to 65535; limit: 501 is not a number from 0 to 500",
  "errors": [
    { "field": "kinds", "reason": "70000 is not a kind: a number from 0 to 65535" },
    { "field": "limit", "reason": "501 is not a number from 0 to 500" }
  ],
  "fix": ["fix the fields shown"],
  "request_id": "01JEZ7B1Q0D5F8T2W6H4Y9M3KD"
}
```

| type | status | When | What to do |
|---|---|---|---|
| `invalid-filter` | 400 | an unknown parameter, an invalid id, too many values, a `limit` above the maximum, a time that is no time value, a parameter that the question does not take; `errors[]` lists each field | fix the fields shown |
| `cut-not-kept` | 422 | the request is well formed and this installation cannot answer it at that cut: an `as_of` outside the days that can be asked, or on a question that keeps only its last state ([Citing a number](#cut)). Fields: `as_of`, `available` (`from`, `to` and `month_ends`: the days that can be asked; `null` for a question with no kept day), and `recipe` (the number of the SQL recipe that gives the number at a cut from the record) or `methods` (the block of `/docs/methods` that says how it is counted) | another day; the recipe |
| `arrival-not-kept` | 422 | `sort=arrived_ms` with a cursor or an `arrived_since` before the window of the walk ([Following new data](#arrival)) | `bigbrotr export`, then `arrived_since` = the day after `as_of` in its `MANIFEST.json`, with no cursor |
| `search-unavailable` | 422 | `search` while search is `disabled`, a `search` that gives no token, or one that asks only for kinds that the index does not hold ([Text search](#search)), v0.9 | — |
| `cursor-filter-mismatch` | 400 | a cursor of another filter, or a cursor of a statistic whose table keeps only its last state and has a newer one ([Pagination](#pagination)), or of a ranking run whose keys are gone ([Rank](#res-rank)) | start again without a cursor |
| `token-required` | 401 | no valid token where the mode or the resource needs one | `Authorization: Bearer …`, or log in |
| `restricted-kind` | 401 | a coordinate of a restricted kind, asked without a token on a `public` installation ([Access modes](#without-a-token)) | `Authorization: Bearer …`, or log in |
| `token-scope` | 403 | a token with the scope `read` on an operator resource; the field `needs` names the scope | a token with that scope |
| `not-found` | 404 | no such event, coordinate, author, relay, question, ranking or route, and the index is complete; or no such backup (`restore`, `backup verify`), token (`open`) or release (`upgrade`); the field `what` says which (`event`, `coordinate`, `author`, `relay`, `nip11` (a version of a NIP-11 document), `question`, `ranking`, `backup`, `token`, `release`, `route`) | — |
| `body-too-large` | 413 | POST body over 64 KiB | split the filter |
| `query-too-broad` | 422 | the request does not fit its budget, and `detail` says why in one sentence for each cause: the estimate is over the budget; the next read is over what the request has left for it (`estimate` is that of the read, so it can be under the budget); ClickHouse counted a read over its row limit; a read took more than the memory of one query; the rows fit and the time does not, and `detail` says about how many seconds the request needs; the time ended (`estimate` is what was estimated until then). Where the time is the cause, `detail` gives the time that a request has and no number of rows, for the rows are inside the budget; no path answers the filter; a read of one resource has no `estimate`, and a scan (`event --scan`) has no `budget` either, because its limits are those of SQL ([Budget per request](#budget)) | what `fix` names: fields to add, fewer values of a field ([Read paths](#read-paths), "A short page, and the refusal"); the `since` of `fits`; the same request again, for a walk by arrival whose time ended ([Following new data](#arrival)); or SQL. A cursor belongs to its filter, so a request with another filter starts without it |
| `rate-limited` | 429 | a quota is used; the field `quota` says which: `token`, `address`, `global` (all anonymous readers together) or `busy` (too many requests of this kind at once: a third `rank?from=` of all callers together) | wait for `retry_after_s` |
| `index-incomplete` | 503 | not found while a lookup table is rebuilt, a `prune --id` whose event the index can hide ([cli.md#prune](cli.md#prune)), or a `prune --marked` while `deletion` waits for its rebuild ([data.md#marked-level](data.md#marked-level)); the fields `insert_days` (the days that are rebuilt, a list of dates; empty while the whole table is rebuilt, or after that rebuild stopped) and `progress` (0 to 100, as in `/v1/status`) | wait for `retry_after_s` |
| `search-building` | 503 | a search while the text index is `building` ([Text search](#search)); the field `progress` (v0.9) | wait for `retry_after_s` |
| `rank-unavailable` | 503 | seeds are set and no ranking can be given yet; the field `state` says why: `no_converged_run`, `over_memory_bound` ([Rank](#res-rank)) (v0.10) | wait for `retry_after_s` |
| `statistics-unavailable` | 503 | a table that the statistics question needs has no complete insert day yet; `detail` names the table ([Citing a number](#cut)) | ask again after the next statistics job |
| `busy` | 503 | the query queue of the caller's class is full, or the graph of an estimate is still being read ([Rank](#res-rank)) | wait for `retry_after_s` |
| `store-unavailable` | 503 | ClickHouse does not answer | see `/v1/status` |
| `store-refused` | 503 | ClickHouse answered the read with an error of its own: over a limit that all reads share, a full disk, a missing table; `detail` says it without the text of the engine | ask again later |

One status per type: a program reads the type and never needs the status to tell two cases apart. **The wait is in the body.** `rate-limited`, `index-incomplete`, `search-building`, `rank-unavailable` and `busy` carry `retry_after_s`, the seconds of the `Retry-After` header: the CLI prints the same document and has no header, so a script that gets exit 1 reads there how long to wait. **The budget refusal says what would fit.** `query-too-broad` has `fits`. For a count whose whole range is over the budget it is `{"since", "estimate": true}`, a later `since` with the same `until`: the core halves the range at its older end until its estimate fits the rows and the time (at 4 M rows a second, or at half the pace that the count had), and most events are recent, so a time is found from estimates and not from a share of the time. `fits` is `null` when no second of the range fits (the filter needs an author or a tag, or fewer values), when the count was not refused by the estimate of its range (its time ended, it has too many groups, a read of its bodies passed what was left), and for every other read: a list is walked in slices and is not refused for its range. Its `fix` names the export command for the same filter, the path of a read that is a download. The 422 of `query-too-broad` says why, how much it would cost and which fields to add. The `503 index-incomplete` keeps "not indexed yet" from looking like "does not exist". An error body echoes input only as JSON strings, cut at 256 characters. On the CLI the exit code says whether a script may retry, not the status: a retry of a too-broad filter never succeeds and exits 2, and a 4xx type exits 1 only for a state that passes with no change of the command, as the table below gives it (another process runs the same job, a spent budget of connections, a statement that the engine refused); exit codes in [cli.md#exit-codes](cli.md#exit-codes).

An error of HTTP itself, which no type above names, has the type `about:blank` of RFC 9457: its status says all, and its title is the phrase of the status. They are `405` with `allow` (the route does not take the method), `408` (the body did not arrive in time), `414` and `431` (the limits of [security.md#input-limits](security.md#input-limits)). A head that is no HTTP gets `400`, and one of more than 100 lines `431`, with no body and no `x-request-id`: no request exists yet. A part of a path that does not decode, or that is no number where the route takes one, names nothing: `404 not-found`.

The CLI prints `bigbrotr.problem/1` with the types above where they apply (`not-found` exits 4, `index-incomplete`, `search-building`, `rank-unavailable` and `statistics-unavailable` 1, `cursor-filter-mismatch` and `arrival-not-kept` 2) and with these; the exit code follows the class of [cli.md#exit-codes](cli.md#exit-codes):

| type | status | exit | When |
|---|---|---|---|
| `usage`, `config` | 400 | 2 | arguments, or a `bigbrotr.toml`, that the command cannot run with |
| `unbuilt` | 501 | 2 | a command or a flag that this build reads but does not run yet |
| `relay-url`, `engine-url` | 400 | 2 | a relay URL that the URL rules refuse; an engine URL that is missing or does not parse |
| `not-applicable` | 400 | 2 | a relay of a network that this build does not dial |
| `blocked-address` | 400 | 2 | a host whose address the dial guard refuses |
| `store-unavailable` | 503 | 1; 2 for a refused login | ClickHouse or PostgreSQL does not answer, or refuses the login; the field `engine` names the one that does not answer (`clickhouse`, `postgres`), and `address` says where its URL looks for it, with no user and no password |
| `store-refused` | 503 | 1 | ClickHouse or PostgreSQL answered a statement with an error of its own ([cli.md#errors](cli.md#errors)) |
| `store-privilege` | 403 | 2 | ClickHouse refuses for a missing grant |
| `collect-locked`, `census-locked`, `collect-fenced`, `epoch-in-flight` | 503 | 1 | another process holds the lock of the role, or the fence or an unacknowledged epoch stops the write |
| `import-stopped` | 503 | 1 | the run of an import writes nothing more: another process writes it, an insert of its earlier process did not end in 300 s, a request of it failed, or a prune of another import set it back ([data.md#prune-import](data.md#prune-import)); the same command goes on after its last block, in the last case from the start of its source, and writes only the missing rows. Or it did not start: the disk has no room for it ([data.md#import](data.md#import)) |
| `schema-mismatch` | 409 | 2; 3 when the schema is behind | the engines and the migrations of this binary differ ([deploy.md#upgrade](deploy.md#upgrade)) |
| `schema-locked`, `schema-lost` | 503 | 1 | a migration holds the schema lock; collect lost it |
| `census-lock-lost` | 503 | 1 | the census lost its lock |
| `no-status` | 503 | 1 | no status row of collect (of maintain where no collect is to run), and none on its way ([flow.md#who-watches](flow.md#who-watches)): it does not run, or has run for 2 min without one |
| `status-row` | 500 | 1 | a status row that cannot be read |
| `serve-unavailable` | 503 | 1 | `bigbrotr open`: serve does not answer, or another program has its port |
| `relay-unreachable` | 503 | 1 | a probe with no class ([collect.md#class](collect.md#class)): the relay gave no answer to measure |
| `relay-timeout` | 504 | 1 | a probe with no class in its time |
| `relay-refused`, `host-paused`, `probe-limit` | 429 | 1 | a probe with no class: the relay refused this installation; its host is paused after a refusal; the new connections that all roles share are used, and `fix` names when the next one is there |
| `interrupted` | 499 | 130 | Ctrl-C |
| `backup-refused`, `restore-refused`, `export-refused`, `import-refused`, `prune-refused`, `refetch-refused`, `migrate-refused`, `sql-refused` | 400 | 2 | the command refuses its input; the fix names what to change |
| `upgrade-refused` | 400 | 2; 3 for a checksum that does not match | the installation cannot take that release, or a file is not the one it must be; nothing was changed ([cli.md#upgrade](cli.md#upgrade)) |
| `release-unavailable` | 503 | 1 | GitHub did not give the list of the releases or a file of one |
| `no-backup-target` | 400 | 2 | the command needs a backup target, and `BIGBROTR_BACKUP_URL` in `.env` names none |
| `backup-failed`, `restore-failed`, `export-failed` | 503 | 1 | a backup, a restore or an export that did not complete |
| `prune-running`, `rebuild-running` | 409 | 1 | another process runs the same job |
| `prune-no-room` | 507 | 1 | the disk has no room for the next partition of a prune |
| `collect-not-stopped` | 503 | 1 | a prune waited 300 s and collect, or an import, did not stop ([collect.md#prune-pause](collect.md#prune-pause)); the text names the writer and what still ran of it: its lock, or its inserts with the lock free. A prune of an import also exits at once, with no wait, while a process writes that import or another one of a folder ([data.md#prune-import](data.md#prune-import)) |
| `sql-failed` | 422 | 1 | ClickHouse refused the statement |
| `sql-out-failed` | 507 | 1 | the file of `sql --out` could not be written |
| `internal` | 500 | 1 | a fault of this process or its host; the fix is the logs |

Release: v0.3 (the CLI problems of `event` and `relay`); v0.6 (HTTP).

<a id="access"></a>
## Access modes

`serve` has two access modes, set in `[serve] access` ([config.md](config.md)). The same rules hold for the API, the web interface and the archive relay: they are one process and one listener. The peer address is never a security boundary: a connection from 127.0.0.1, from the Docker gateway or from the internet gets the same answer.

**The one rule of `public` mode.** A token is needed only for an operator resource (`/v1/status`, `/v1/status/hours`, `/v1/config`, their pages, SQL) and for a credential (the path of a relay with `secret_path`). Every other route and page answers without one, with the record as it is stored, but for the events of the restricted kinds ([below](#without-a-token)): an event marked deleted, vanished or expired is served as any other, with its marks. Limits hold the cost ([Budget](#budget)), never a token. What a stranger must not read, the installation does not keep: the levels of [config.md#levels](config.md#levels), and for marked events the command `prune --marked` ([config.md#marked](config.md#marked)).

| | `private` (default) | `public` |
|---|---|---|
| Anonymous request | `401 token-required` on every resource and page, an unknown path too, except `/login`, `/robots.txt`, the stylesheet, the font files and the icon (`/healthz` is on the internal port only) | the public resources and pages, which are all but the row "Operator resources": the index, `resolve`, meta, the kinds, events, the relays of an event, event list, counts, relays, relay pages, coverage, authors, the statistics with their index and their summary, the ranking and the estimate from one key, home, map, search, about, and the reference (`/openapi.json`, `/docs`, `/docs/problems`, `/docs/methods`); every kind at the level it is stored but the restricted kinds ([below](#without-a-token)), and a marked event as it is stored, with its marks ([Event](#res-event)) |
| A token with the scope `read`, or the session made with it | the public resources and pages, with the operator budget and the quota of the token | the same, under wider limits, and the events of the restricted kinds |
| A token with the scope `ops`, or the session made with it | everything | everything |
| Operator resources: `/v1/status`, `/v1/status/hours`, `/v1/config`, status and config pages | a token with the scope `ops` | a token with the scope `ops` |
| Budget per request | operator values | operator values with a token; anonymous values otherwise ([Budget](#budget)) |
| ClickHouse user of the request | `reader` | `reader` with a token; `reader_public` for anonymous requests, but the reads named [below](#without-a-token) |
| Quota | per token: each line of the tokens file has one | per token; per client address and the global anonymous cap for anonymous requests |
| `/metrics` | never on this listener | never |
| ClickHouse SQL port | never exposed by `serve` | never |

<a id="without-a-token"></a>**The restricted kinds without a token.** In `public` mode a request without a token gets no event of the `restricted` set ([collect.md#restricted](collect.md#restricted): private messages, gift wraps, the data of applications), and nothing that tells whether a person has one. The archive relay gives them to a party that proves its key ([Archive relay](#restricted-events)); HTTP has no such proof, so there only a token opens them. It has no configuration key, and `private` mode does not change.

- **One place holds the rule**: the engine, for the user `reader_public` ([security.md#public-mode](security.md#public-mode)). It has a grant on the tables and views that an answer reads, and a row policy on each of them that holds a kind beside an id, a key or a tag. The engine adds the condition to each read of that user, also through a view, so no route can forget it.
- **An id of such an event** gets the `404 not-found` of an id that nothing has, with one text for both: "not stored here, or of a kind that is shown only with a token". Ids stand in public events, as in the kind 5 with which an author deletes one, so another word would say whose event was a private message. The body, the headers and the read are the same, and so is the refusal of a list of ids over the budget, with its estimate ([The cost of a read](#restricted-cost)). The archive relay answers such an id as one that no event has.
- **A coordinate of such a kind** gets `401 restricted-kind`, whose `detail` starts with the word `restricted_kind`: the caller wrote the kind and learns what it lacks. One that no event has gets the same answer.
- **A list** leaves them out. `restricted_kinds` names the kinds of the set that the filter can match, stored or not (`[]` with a token). When the filter names no other kind, `items` is `null` and `missing` is `{"items": "restricted_kind"}`. A list by `ids` or `coordinates` has `restricted` beside `not_found`: every asked coordinate of these kinds. An id of such an event is in `not_found`, as one that nothing has.
- **A count** leaves them out in the same way, with the same field, whatever the filter has, so the count for a receiver is the same with and without such events. So do the numbers of an author ([Author](#res-author)): `events`, `kinds`, `months` and `found_on`; a key with no other event is `404 not-found`, as a key that has none.
- **The statistics** (`/v1/stats/…`) are the same for everybody. The counts by kind stay whole: they name nobody. A number that stands beside a public event of a person leaves these kinds out: `cited` and the `targets` of `deletions` take such an event as one that is not stored, and the `marked` of `deletions` and `deletion-compliance` do not count it.
- Six reads of a request without a token run as `reader`, with the anonymous budget in the settings of the statement and inside the anonymous slots and quotas of `serve`: the part of the relay that starts at a proven key, the exact pairs of `overlap`, whose number would be wrong without these events, the bytes on disk of each kind (`disk_bytes` of [`stats events`](#res-stats)), from the marks of the parts, which name nobody, the first epoch of a walk by arrival, which the engine takes from the keys only for a user with no policy, the number of the events of these kinds that the count of everything leaves out ([Counts](#count-of-all)), and the kinds with the most events on the home page of a record that has no closed month yet, from the index of `events`, which the engine refuses to a user with a policy.
- The cost, on 12 M events of which 17% are of the set (ClickHouse 26.8.73, medians of 300 runs of each statement, 2 threads, beside a load of 45 on 28 cores), as CPU time without and with the policy: the locator page of an author 7.3 and 7.8 ms, of the newest hour 17.4 and 17.6 ms, of one kind 8.6 and 9.4 ms, the bodies of a page 317 and 325 ms; so a page costs 2.5% more. The condition in the statement cost more than the policy (8.4 ms on the page of an author).

Rules:

- `init` writes one token named `ops` into `secrets/serve_tokens`. `bigbrotr open` prints `http://127.0.0.1:7070/login?token=…` with that token ([cli.md](cli.md)). The browser opens it once, gets a session cookie and is sent on to `/` without the token in the address bar. The request log holds the route template, never the query string, so the token is not logged.
- `serve` refuses to start without a tokens file that holds at least one token.
- `compose.yaml` publishes the port on `127.0.0.1` by default ([deploy.md](deploy.md)). This limits who can connect; it is not what keeps the data safe. A port published to the network by mistake still gives strangers nothing in `private` mode, and only the public resources in `public` mode.
- **The path of a relay with `secret_path`** ([census.md#url-rules](census.md#url-rules), R11) is the credential of a third party, and only a token with the scope `ops` sees it. Every other caller, anonymous or with a `read` token, gets the URL with the path replaced by `/…`, and no way to the path: the relay resource is not found by its full URL; `GET /v1/relays?relay=` gives no item for the full URL and `resolve` does not find it; the `links` of such a relay are `null`; `q` of the relay list matches a part of the host, never of the path; and a cursor that would hold the URL of such a relay holds its `/…` form and its registry number (base64url is no secret). A list in the order of the URLs tells no path by the place of an item: for every caller, also with an `ops` token, such a relay stands at its `/…` form, and those of one host stand in the order of their registry numbers, so one cursor holds for each caller. The rule is for what this installation says about relays, never for the bytes of an event: a relay list (kind 10002) that names the full URL is served as its author signed it. In `relay_list[]` of the author document, in `write_relays` of an event and in `found_on`, such a relay has the `/…` form and no link, because there the installation joins the list with its registry. No SQL user is ever served anonymously, so the raw `relays.url` stays an operator view. Test `public_hides_secret_paths`: for an anonymous caller and for a `read` token no body, header, link or cursor of any route holds the path outside the bytes of an event, `url=` and `resolve` with the full URL find nothing, and `q` with a part of the path matches nothing; an `ops` token gets the path.

```text
server$ bigbrotr serve
error: serve needs a tokens file with at least one token: secrets/serve_tokens is missing or empty
bigbrotr init writes it, and bigbrotr init --secrets writes a missing one; to add a token by hand:
  printf 'ops bbt_%s unlimited ops\n' "$(openssl rand -hex 24)" >> secrets/serve_tokens
server$ bigbrotr serve
INFO serve: listening addr=0.0.0.0:7070 access=private tokens=1 (ops)
WARN serve: plain HTTP on a non-loopback address; turn on the proxy profile for TLS
```

- The tokens file (named by `BIGBROTR_TOKENS_FILE`, [config.md](config.md#serve)) has one token per line, four fields: name, secret, quota in rows read per minute (`unlimited` or a number with `M`/`G`), and scope. `serve` refuses to start if the file is readable by group or others, or if a line does not parse. Secrets are compared in constant time. **serve looks at the file every 2 s** (start value), and a change is in force within 10 s, with no command: a change counts once two looks in a row found the same, so a file that is half written, or away for a moment, changes nothing. A file that a start would refuse (none, no token in it, a file rule, a line that does not parse) leaves the list in force, and one log line names the reason, with the line number and no byte of the file. A request that began with a token that is removed is answered to its end; the next one is refused, and so is the next one of a session. An open connection of the archive relay stays open: its next request, and the next events of each of its subscriptions, get `CLOSED auth-required:` in their place. A line may end with a fifth field, an `npub` (v0.9): a relay connection that proves that key by NIP-42 is a reader with the scope and the quota of that token; every other relay connection is anonymous ([Archive relay](#archive-relay)).
- **A token has a scope.** `read` opens the public resources: in `private` mode it is the way in, and in both modes it gives the operator budget and a quota of its own in place of the anonymous ones. It reads no fact that an anonymous reader of a `public` installation does not read: it does not open the operator resources, and it does not see the path of a relay with `secret_path`. `ops` adds `/v1/status`, `/v1/status/hours`, `/v1/config`, their pages and the full relay paths. `init` writes the token `ops` with the scope `ops`; `bigbrotr token new <name>` makes a `read` token unless `--ops`. A `read` token on an operator resource gets `403 token-scope`. A session has the scope of its token. Why: a token is what an operator gives to a researcher or to a service, and with one scope that gift held the status and the configuration of the machine. A secret starts with `bbt_`, so that a secret scanner finds a token that reached a repository or a log. Test `read_token_is_not_ops`: a `read` token gets `403 token-scope` on `/v1/status`, `/v1/config` and their pages, the `/…` form of a secret path, and on every public resource of the fixture the body of an anonymous reader in `public` mode, but for the `limits` of `/v1/meta`.

```text
# name    secret                                              rows per minute    scope
ops       bbt_9f2c4d0e…e1a7                                    unlimited          ops
laptop    bbt_41bd77a2…07c3                                    2G                 ops
agent     bbt_c0ffee19…3b19                                    200M               read
```

- A quota counts rows read, not requests: a lookup by id costs a few thousand rows, a scan millions. An answer to a token, and every `429`, carries the IETF RateLimit headers (draft); the `429` of too many requests at once has the policy alone, because the rows that are left would tell how many the last read took: `ratelimit-policy: "rows";q=200000000;w=60` and `ratelimit: "rows";r=161204331;t=41`. The limit "at most 4 requests at once" of an address counts HTTP requests, not the reads of the core behind one page.
- `public` mode: anonymous requests get the anonymous budget, a quota per client address of 200 M rows per minute and at most 4 requests at once (start values), and the global anonymous cap of [Budget](#budget). A request is one of the 4 until its client has the whole answer, because `serve` holds an answer that nobody reads in its memory: the kernel takes at most 64 KiB of it that it cannot send yet, so a large answer never leaves `serve` before its client reads. `/openapi.json` and `/docs` read no table, but they are large, so each request for them is one of the 4 too. The address is the IPv4 address, or the IPv6 /64. The address serves quotas only, never access.
- What a quota counts, for a token, for an address and for all anonymous requests: the rows that ClickHouse states with the answer of each statement. A statement with no answer (it met a limit, it failed, or its client went away) states none; it counts 20 M rows for each second that it ran (start value, the rate of the operator budget) and at most the rows that one statement may read. So a client that goes away before each answer uses its quota too.
- The client address is the TCP peer, unless the peer is a trusted proxy. Which peers are trusted, and which address of `X-Forwarded-For` (or `Forwarded: for=`) is then taken, is one rule, owned by [security.md#public-mode](security.md#public-mode): the declared `edge` subnet without its gateway address, plus `[serve] trusted_proxies`. From any other peer `serve` ignores these headers.
- A browser logs in with a token on `/login` (the link above, or a form) and gets a session cookie: the token name, the expiry and a MAC (keyed BLAKE3 with the key in `secrets/serve_cookie_key`), `HttpOnly`, `SameSite=Strict`, `Secure` when the request came through a trusted proxy over HTTPS, 12 h life (start value). The cookie survives a restart of `serve`. Removing a token from the tokens file ends the sessions made with it at the next request. `/logout` clears the cookie and lands on `/`. `/login` takes at most 10 tries a minute per client address (start value); more get `429 rate-limited`. Scripts use `Authorization: Bearer`. The MAC also covers the secret of the token, so a cookie ends when the line of its token goes or gets another secret.
- **Other origins.** In `public` mode an anonymous `GET` or `HEAD` of a public resource, and an anonymous `POST /v1/events/query`, answers `access-control-allow-origin: *`, with no `access-control-allow-credentials`, on a `200` and on a problem alike, and `access-control-expose-headers: etag, link, retry-after, ratelimit, ratelimit-policy, x-request-id, x-bigbrotr-as-of-ms`, without which a page of another origin reads none of them. A preflight (`OPTIONS`) of such a request gets `204` with `access-control-allow-origin: *`, `access-control-allow-methods: GET, HEAD, POST`, `access-control-allow-headers: content-type` and `access-control-max-age: 600`; it never allows `authorization`. A request with a token or a cookie, every operator resource, and every request in `private` mode, is allowed across origins only for an origin of `[serve] allowed_origins` (empty by default): the answer then names that origin with `access-control-allow-credentials: true`, so that its page can send the session cookie too, and allows `authorization`; each preflight of a listed origin gets this answer, because a preflight does not say whether a cookie comes. A preflight of any other origin gets `204` with no allow header. Why: most Nostr clients are web applications, and a public API that every origin but a listed one cannot read is closed to them. Why it is safe: `*` with no credentials makes the browser send no cookie, and the session cookie is `SameSite=Strict`; a page of another origin gets exactly the anonymous answer, under the anonymous budget, the quota of the visitor's own address and the global anonymous cap. The one thing it adds: a page of any site, opened by a visitor, can read an installation that only the visitor's network reaches (a `public` installation on a LAN or behind a VPN). That installation serves the same anonymous answer to every device of that network already; an operator who wants no anonymous reader keeps `private`, the default ([security.md#public-mode](security.md#public-mode)).
- TLS is the job of a reverse proxy. The optional `proxy` Compose profile runs Caddy with automatic HTTPS from `BIGBROTR_DOMAIN` on a declared internal network ([deploy.md](deploy.md)). The path to a public dashboard: set the domain, `access = "public"`, add the profile, `docker compose up -d`.

Why `public` exists: a user who wants a public dashboard of their own instance sets one key and one profile. The risk is a stranger who spends CPU and disk; the anonymous budget, the separate reader user, the per-address quota and the global cap bound it. The project itself runs no public instance.

Release: v0.6.

<a id="openapi"></a>
## OpenAPI

**Every field says what it is, and how a person reads it.** Each property of each document and each parameter of each route has a `description` and a `title`, from the Rust field. The `description` says what the value is, its unit or its closed values, and when it is `null`; it tells no history and names no file of the repository. The `title` is the label for people ("Reachable, 30 d"; "Events seen"): a field that writes none has its name as words, and one with no description of its own that of its type or of its name, which means one thing everywhere. The pages and the column heads of the CLI read it there, so the map from a field to its label is written once; a CSV has the field names, because it is read by programs ([README.md#vocabulary](README.md#vocabulary), rule 13). Each closed list says `open` or `closed` in its schema: a release may add a value to an open list, and a generated client must not fail on one. Each operation has a summary, one example answer taken from the tested examples of this file, the problem types that it can return, and its access as a security requirement: a `public` operation lists the scheme `bearer` as optional (it is needed in `private` mode), an `ops` operation as required, with the scope `ops`. A gate fails on a property or a parameter with no `description` or no `title`, as the SQL side fails on a view or a column with no `COMMENT`. So an agent that reads only `openapi.json` gets the meanings with the shapes. The page "Data dictionary" of the documentation is made from the same schemas and from the comments of the `bb.*` views: one row for each field and each column.

The schema is generated from the code (`utoipa`, OpenAPI 3.1). It is not committed: the gate generates it and checks that generation works and that every documented example validates against it; the schemas of the settled documents are the committed exception, checked as [One document per object](#documents) says; `bigbrotr schema openapi` prints it, and the site workflow `pages.yml` publishes it to the documentation site from the binary of each tag, as the JSON schemas and the metrics reference ([code.md#ci](code.md#ci), the row Release); `/openapi.json` serves the same bytes. `/docs` is an HTML reference that serve draws from this document at the first request, with no external script, font or style. Nobody writes the schema by hand. Users generate clients from it; the project ships no SDK.

**One name per document and per type.** A document has the name of [One document per object](#documents) under `components.schemas`, and its schema is the one that `bigbrotr schema json` prints, with one difference of place: the types that it uses are components beside it, where a client generator looks for them, and not in its own `$defs`. The name of an operation is its method and its document: `getEvent`, `getStatsEvents`. A refusal is the component `problem` with the types that the operation can answer with under that status, so a client knows them before it meets one.

```yaml
openapi: 3.1.0
info: { title: BigBrotr, version: 0.6.0 }
paths:
  /v1/events/{id}:
    get:
      operationId: getEvent
      summary: One event by its id or its coordinate, with its presence and its marks
      parameters:
        - { name: id, in: path, required: true, description: 'The event: …', schema: { type: string, title: Event } }
        - { name: at, in: query, required: false, description: 'The instant of the answer, …', schema: { type: string, title: At } }
      responses:
        '200': { description: bigbrotr.event/1, content: { application/json: { schema: { $ref: '#/components/schemas/event' } } } }
        '304': { description: 'The reader has this answer: …' }
        '404':
          description: not-found
          content:
            application/problem+json:
              schema:
                allOf:
                  - $ref: '#/components/schemas/problem'
                  - { type: object, properties: { type: { enum: ['/docs/problems#not-found'] } } }
      security: [ { bearer: [read] }, {} ]
components:
  schemas:
    event:                                    # the document bigbrotr.event/1
      type: object
      properties: { event: { $ref: '#/components/schemas/EventBody' }, … }
    EventBody:                                # a type of it
      type: object
      required: [id, pubkey, created_at, kind, tags, content, sig]
      properties:
        id: { type: string, pattern: '^[0-9a-f]{64}$' }
        kind: { type: integer, minimum: 0, maximum: 65535 }
        content: { type: [string, 'null'] }
        …
  securitySchemes:
    bearer: { type: http, scheme: bearer }
```

A test runs every example of the documentation against a real instance and validates the response against the schema. A documentation example is a line of this file that starts with `$ curl`; [EXIT v0.6](../EXIT.md#v0.6) row 8 runs each as written, with the host and port of the instance and the `ops` token in an `authorization: Bearer` header (the instance may run in `private` mode), and checks that its HTTP status is a response of the operation in `/openapi.json` and its body validates against that response's schema (JSON Schema 2020-12). Ids in the examples need not exist: a documented error with its schema passes.

Release: v0.6.

<a id="versioning"></a>
## Versioning

- Until the tag `0.1.0`, `/v1` and the `--json` documents may change; every change is in the "upgrade" section of the release notes.
- From the tag `0.1.0` they are settled: `/v1`, the `--json` documents, the `bb.*` views and the export format change only by adding fields, parameters, columns and resources, or by a plan pull request that updates every consumer.
- From v1.0 they are frozen: a breaking change makes the next major version of the path prefix and of the document names, which lives next to the one before for at least two releases.
- Before v1.0 the path prefix stays `/v1` and every document name stays `/1`: a change edits version 1 ([README.md#no-trail](README.md#no-trail)).
- A client must ignore unknown fields, and accept an unknown value of a list that its schema marks `open`.
- **What changed.** The documentation of each tag has a page "API changes", generated from the difference of the committed schemas and of `openapi.json` between that tag and the tag before: the keys, values, parameters and routes that were added, and before v1.0 those that changed. Nobody writes it by hand.

Release: v0.7; settled at the tag `0.1.0`; v1.0 (frozen).

<a id="sql"></a>
## Read-only SQL

Read-only SQL is the most powerful surface and the first one (v0.3). The migration creates the user `reader` with the profile `bb_reader` and two readable databases: `bigbrotr` with the raw tables (binary ids, internal columns) and `bb` with the documented views (hex ids, read rules applied). Tools, notebooks and agents use `reader`, never the write credentials. `bigbrotr sql` connects as `reader` with the Compose secret and prints a table on a terminal, JSONL off a terminal, or writes Parquet or CSV with `--out` ([cli.md](cli.md)). The official ClickHouse client works the same way.

Release: v0.3.

<a id="sql-limits"></a>
### The reader users and their limits

Two read-only users. `reader` serves the operator: the CLI reads, `bigbrotr sql`, BI tools, agents, and `serve` for requests with a token. `reader_public` serves only `serve`, for anonymous requests in `public` mode; nobody else gets its password, and it reads only the tables and views that an answer reads. A statement of the query core that reads another one needs its name in the grant of the schema file. Each has its own concurrency limit, so a crowd of anonymous requests cannot take the operator's slots.

```sql
-- migrations/clickhouse/0001_record.sql: the reader of v0.3. Each statement gives its object the definition of the
-- file on a server that has another one (data.md#global-objects). The password comes from the secret ch_reader at
-- migrate time.
CREATE SETTINGS PROFILE IF NOT EXISTS bb_reader;
ALTER SETTINGS PROFILE bb_reader SETTINGS
    readonly = 2,                              -- SELECT; SET only inside these constraints
    max_execution_time = 600 MIN 1 MAX 3600,   -- a session may raise it, up to one hour; 0 (no limit) is refused
    max_memory_usage = 4000000000 CONST,
    max_threads = 4 MIN 1 MAX 4,
    max_concurrent_queries_for_user = 16 CONST,  -- the operator's slots (start value)
    use_concurrency_control = 1 CONST,         -- 0 takes the query out of the CPU workload
    max_result_bytes = 1000000000 CONST,
    workload = 'reads_operator' CONST;
CREATE USER IF NOT EXISTS reader IDENTIFIED WITH sha256_password BY '…';
ALTER USER reader IDENTIFIED WITH sha256_password BY '…';   -- a reader that was there keeps no other password
GRANT SELECT ON bigbrotr.* TO reader;
GRANT SELECT ON bb.* TO reader;
GRANT dictGet ON bigbrotr.canon TO reader;   -- the relay map that every read applies (data.md#canonical)

-- the overflow modes, in a profile of their own (#overflow)
CREATE SETTINGS PROFILE IF NOT EXISTS bb_reader_modes;
ALTER SETTINGS PROFILE bb_reader_modes SETTINGS
    read_overflow_mode = 'throw' CONST,        -- every *_overflow_mode of 26.8: a limit fails the query (#overflow)
    read_overflow_mode_leaf = 'throw' CONST,
    timeout_overflow_mode = 'throw' CONST,
    timeout_overflow_mode_leaf = 'throw' CONST,
    result_overflow_mode = 'throw' CONST,
    sort_overflow_mode = 'throw' CONST,
    group_by_overflow_mode = 'throw' CONST,
    distinct_overflow_mode = 'throw' CONST,
    set_overflow_mode = 'throw' CONST,
    join_overflow_mode = 'throw' CONST,
    transfer_overflow_mode = 'throw' CONST;
ALTER USER reader SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes';

-- the CPU share of every read: at most half the cores, and the anonymous reads at most half of those; while both
-- wait for a slot, the operator takes two turns and the anonymous reads one (#public-slots); the writers have no
-- workload, so no statement of theirs waits for a slot
CREATE OR REPLACE RESOURCE cpu (MASTER THREAD, WORKER THREAD);
CREATE OR REPLACE WORKLOAD all;
CREATE OR REPLACE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = 14;   -- half the CPU slots (start value)
CREATE OR REPLACE WORKLOAD reads_operator IN reads SETTINGS priority = 0;
CREATE OR REPLACE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = 7;  -- half of reads (start values)

-- the anonymous reader of v0.6, in the same file. The password comes from the secret ch_reader_public.
CREATE SETTINGS PROFILE IF NOT EXISTS bb_public;
ALTER SETTINGS PROFILE bb_public SETTINGS
    readonly = 1,                              -- SELECT only; no query may change a setting
    max_rows_to_read = 20000000 CONST,         -- the anonymous budget of the Budget section (start values)
    max_execution_time = 5 CONST,
    max_memory_usage = 1000000000 CONST,
    max_threads = 2 CONST,
    max_concurrent_queries_for_user = 8,       -- the anonymous slots (start value)
    max_result_bytes = 100000000 CONST,
    read_overflow_mode = 'throw' CONST,        -- the same 11 modes as bb_reader_modes (#overflow)
    read_overflow_mode_leaf = 'throw' CONST,
    timeout_overflow_mode = 'throw' CONST,
    timeout_overflow_mode_leaf = 'throw' CONST,
    result_overflow_mode = 'throw' CONST,
    sort_overflow_mode = 'throw' CONST,
    group_by_overflow_mode = 'throw' CONST,
    distinct_overflow_mode = 'throw' CONST,
    set_overflow_mode = 'throw' CONST,
    join_overflow_mode = 'throw' CONST,
    transfer_overflow_mode = 'throw' CONST,
    use_skip_indexes = 1 CONST,                -- a search that skips the text index gives wrong rows (#search)
    use_skip_indexes_if_final = 1 CONST,
    use_skip_indexes_if_final_exact_mode = 1 CONST,   -- 0 finds a marked event by the content it no longer keeps
    use_query_condition_cache = 0 CONST,       -- else the rows of a search are not counted from the index alone
    http_wait_end_of_query = 1 CONST,          -- a client that does not read holds no CPU slot (#public-slots)
    cancel_http_readonly_queries_on_client_close = 1 CONST,   -- a query ends with its client
    read_in_order_use_buffering = 0 CONST,     -- a page of the newest rows stops near its last row
    max_block_size = 1024 CONST,
    max_bytes_before_remerge_sort = 16000000 CONST,   -- blocks of 1,024 rows: else a sort holds each match of a word
    memory_usage_overcommit_max_wait_microseconds = 0 CONST,   -- a wait for memory keeps a CPU slot: refuse at once
    workload = 'reads_public' CONST;
CREATE USER IF NOT EXISTS reader_public IDENTIFIED WITH sha256_password BY '…';
ALTER USER reader_public SETTINGS PROFILE 'bb_public';
GRANT SELECT ON bigbrotr.events, … TO reader_public;   -- each table and view that an answer reads, by its name
GRANT dictGet ON bigbrotr.canon TO reader_public;   -- the relay map that every read applies (data.md#canonical)

-- the restricted kinds, not for a reader without a token (#without-a-token); a user with no policy reads every row
CREATE ROW POLICY OR REPLACE restricted ON
    bigbrotr.events, bigbrotr.sightings, bigbrotr.by_time, bigbrotr.by_arrival, bigbrotr.current, bigbrotr.list_span,
    bigbrotr.selective_absence_author
  USING kind NOT IN (4, 78, 1059, 30078) TO reader_public;
-- The tables whose key starts with an id or a person: the hidden rows are a partition, so that the rows of a read do not
-- tell that the id is there, or how many this person has (#restricted-cost).
CREATE ROW POLICY OR REPLACE restricted ON
    bigbrotr.id_index, bigbrotr.tags, bigbrotr.by_author, bigbrotr.author_relay, bigbrotr.author_kind
  USING restricted = 0 TO reader_public;
```

- `serve` connects as `reader` for token requests and as `reader_public` for anonymous ones, so every API read is inside the CPU share. The writer users (`collect`, `census`, `admin`) have no workload: ClickHouse does not schedule a query with none, so a writer never waits for a CPU slot, and the share of the reads is their limit alone.
- `readonly = 2` lets a query of `reader` set every setting that the profile does not constrain, so each setting that would pass a limit of [flow.md](flow.md#reader-limits) has a constraint. Without one, on ClickHouse 26.8: `max_concurrent_queries_for_user = 1000` in the query ran 20 of 20 queries at once; `use_concurrency_control = 0` took the query out of `reads` (no CPU slot granted, 6 threads at peak); `max_execution_time = 0` passed `MAX 3600` and meant no time limit (measured). Settings that pass no limit stay free: `max_final_threads`, `max_streams_to_max_threads_ratio`, `aggregation_memory_efficient_merge_threads` and `max_download_threads` left a query at 4 cores of CPU time (CPU time over wall time 3.6 to 3.9), and `max_untracked_memory` with `memory_profiler_step` at 100 GB left the 4 GB cap in force (measured, the same engine).
- The file sets the password of `reader` also when the user is already there. `CREATE USER IF NOT EXISTS` leaves such a user as it is, and a `reader` with another password then refuses every login with the password that `migrate` knows (`AUTHENTICATION_FAILED`; met on the shared test engine, where a hand had made `reader` before the file ran). The statement is `ALTER USER reader IDENTIFIED …` alone: it sets one password in place of every older one and names no `SETTINGS`, so the profile list of `reader` stays as it is, and a login beside it is never refused (measured on 26.8.59: 600 logins beside 200 runs of the two statements). Tests (v0.3): `stale_reader_takes_the_url_password`, `reader_logs_in_while_the_file_runs`.
- `reader_public` has `readonly = 1` and its whole budget in the profile with `CONST`, so `serve` sends no setting for an anonymous request and ClickHouse refuses a read over the budget even when the core's estimate is wrong or skipped. A view that sets a setting inside its own definition still runs for this user, and so does a parametric view: on ClickHouse 26.8.59 a `readonly = 1` user ran a view and a parametric view whose definitions carry `SETTINGS do_not_merge_across_partitions_select_final = 1`, a query over the `CONST` row limit failed with `TOO_MANY_ROWS`, a query-level `SETTINGS` clause failed with `READONLY`, and `EXPLAIN ESTIMATE` worked (measured). It runs as a statement of its own only: `SELECT … FROM (EXPLAIN …)` needs the grant `CREATE TEMPORARY TABLE` and fails with `ACCESS_DENIED` for both readers (measured, the same engine). The row limit counts the rows of the whole statement: two subqueries of 15 M rows each fail together (measured). `EXPLAIN ESTIMATE` of a range over the `CONST` row limit fails with `TOO_MANY_ROWS` as the read does (measured on 26.8.59 with a profile of `max_rows_to_read = 100000 CONST`: 3.0 M counted) when the statement is a plain `SELECT` or has `FINAL`; one with `DISTINCT` or `ORDER BY` … `LIMIT` is estimated (3.1 M rows in 5 parts, the limit sent with the statement). So the core takes that error as an estimate that does not fit ([Read paths](#read-paths), "Slices").
- <a id="public-slots"></a>**No anonymous client stops the other reads.** On 4 cores, the smallest machine, `reads_public` has one CPU slot. A thread of ClickHouse that sends rows keeps its slot while the client does not read, up to the send timeout of the server (30 s), and the time that a statement waits for a slot counts in its `max_execution_time`. So four things are set:
  - `http_wait_end_of_query = 1`: the server keeps the answer in a temporary file on its disk, compressed, until the query has ended, and only then sends it. A client that does not read then holds one query slot and no CPU slot, and a query that fails gives its error and no row. The file has no bound of its own, as that of `sql` ([Budget per request](#budget)): `serve` bounds it by the page that it asks for.
  - `cancel_http_readonly_queries_on_client_close = 1`: the query of a client that went away ends and frees its slot. It is in the profile because `readonly = 1` refuses every setting that `serve` would send.
  - `memory_usage_overcommit_max_wait_microseconds = 0`: a query that finds the memory of all anonymous queries used (`max_memory_usage_for_user`, [flow.md](flow.md#reader-limits)) fails at once with code 241. With the default of ClickHouse it waits up to 5 s for memory that another query gives back, and it keeps its CPU slot while it waits.
  - A weight in the workload, not a lower priority. The priority of a ClickHouse workload is strict: while one long statement of the operator keeps the slots of `reads`, a class after it gets none. With the weight 0.5 the operator takes two turns, of 10 ms of CPU each, and the anonymous reads one, while both wait. From 4 cores on, the cap keeps half of `reads` for the operator in any case.

  Measured on 26.8.73 with 4 cores (`reads` 2 slots, `reads_public` 1): another anonymous read, of 40 to 70 ms of CPU.

  | Beside it | A lower priority, the answer not kept | These settings |
  |---|---|---|
  | 1 anonymous client that does not read its answer | 4.1 s | 63 to 78 ms |
  | 7 such clients | 29.4 s, then code 159 | 78 to 127 ms |
  | 1 scan of the operator (4 threads) | code 159 after 5 s, 10 of 10 | median 62 ms, at most 82 |
  | 1 such scan and 6 heavy anonymous reads | code 159, 10 of 10 | 310 ms, at most 515 |
  | the same and a writer of 12 threads | code 159, 10 of 10 | 1.5 s, at most 1.6 |
  | 7 anonymous reads that wait for the disk until their time ends | not measured | 183 to 219 ms |

  The same read as `reader`, in the fourth and the fifth row: 61 and 227 ms before, 52 and 284 ms with these settings. Seven queries whose clients went away left after 0.1 s, and after 1.4 s without the setting.

  The memory, on the same engine with limits of 299 MB for one query and for all: small reads of 40 ms, one after the other for 8 s, beside loops of reads that take up to 136 MB each, two runs. Beside 4 loops, 250 of 251 answered with the default and 282 of 282 with 0. Beside 7, 32 of 38 with the default, the slowest after 4.5 s, and 175 of 192 with 0, the slowest after 0.23 s; the other 17 found no query slot (code 202).

  The rest is the part of `serve`: it takes each answer of ClickHouse to its end before it writes to its own client. So a client that reads slowly holds a connection of `serve` ([security.md#hostile-reader](security.md#hostile-reader)), never a query slot. Tests: `public_fills_only_its_slots` (7 clients that do not read), `public_memory_makes_no_read_wait`, `operator_scans_stop_no_public_read`.
- Tests (v0.6): `public_budget_enforced_by_engine` (an anonymous request whose read is over 20 M rows, sent with the core's estimate turned off, is refused by ClickHouse with `TOO_MANY_ROWS` and reaches the client as `422 query-too-broad`); `public_reads_scan_views` (`bb.event` with a kind and a one-day range, and `bb.sightings_of`, run as `reader_public`).
- `max_concurrent_threads` is written by `migrate` from the core count of the ClickHouse host: half the CPU slots for `reads` and half of those for `reads_public` (start values). The limits are the ones of [flow.md](flow.md#reader-limits); this section is their SQL.
- The values were measured with readers at 4 threads and 4 GB: point reads (event by id, relays of an event, a tag, a relay page, `kind_day`, `replication`) kept the writer at full rate up to 128 clients, p99 under 200 ms except the relays of an event (494 ms at 128 clients) (measured).
- <a id="overflow"></a>A query that reaches a limit fails with an error, never with a short answer that looks complete. So the profiles of both users set every overflow mode of ClickHouse 26.8 to `'throw'` with `CONST`: the 11 rows of `system.settings` whose name holds `_overflow_mode` on 26.8.59, 9 that end in it and the 2 `_leaf` ones (the list in the SQL above). `reader` has them in the profile `bb_reader_modes`, its second profile; `reader_public` has them in `bb_public`. `max_memory_usage` and `max_concurrent_queries_for_user` have no mode: they always fail the query. The limits that `readonly = 2` leaves free to `reader` (`max_result_rows`, `max_rows_to_read`, `max_rows_to_group_by`, and the others of a mode) can then only make a query fail. Measured on 26.8.59 as a `readonly = 2` user without the pins: `max_execution_time = 1, timeout_overflow_mode = 'break'` gave `count()` = 10,479,372,117 over `numbers(100000000000)`, and `max_rows_to_read = 1000, read_overflow_mode = 'break'` gave 65,409 over 10 M rows, both with no error. With the pins: a `SETTINGS` clause, a session `SET` and an HTTP URL parameter that set a mode to `'break'` (`'any'` for `group_by_overflow_mode`) each fail with `SETTING_CONSTRAINT_VIOLATION`, and `'throw'` itself is accepted, so the core may still send it. Over HTTP a limit reached after the first block comes as rows, then an exception block, in a `200` response with `X-ClickHouse-Exception-Tag`; the `clickhouse` crate 0.15 turns that block into an error, and a caller takes no row of a failed query as a result. A session that set a mode before the pins keeps it until the session ends (measured: `getSetting` still `'break'` after the `ALTER`, `'throw'` in a new session); the pins come in v0.3, the stage of `reader`, so no tag has `reader` without them. The pins of `reader` are in a profile of their own: one statement of the schema file sets the whole of `bb_reader` at each run, and every test database runs it on the shared engines ([code.md#isolation](code.md#isolation)). One statement sets the profile list of `reader`, whole ([data.md#global-objects](data.md#global-objects)); the `CREATE USER IF NOT EXISTS` names the password only. The schema file also sets the password of `reader` to the password of the engine URL, the same value at every run, with `ALTER USER reader IDENTIFIED ...` alone, and the user step of `migrate` then sets the one of the secret file in the same form ([code.md#isolation](code.md#isolation)). That statement alone keeps both profiles (measured on 26.8.59: with it in the file, 0 of 162,533 probes were wrong in 9,668 runs and no login failed). No other file runs `ALTER USER reader ... SETTINGS` (the password statement with `SETTINGS` is one), `CREATE USER OR REPLACE reader` or a drop and create of `reader`: each removes `bb_reader_modes` from `reader` at every run. The loop was measured for the `SETTINGS` form only: with `ALTER USER reader IDENTIFIED ... SETTINGS PROFILE bb_reader` in the file, 16,225 of 51,951 probes ran with `'break'`; one run of each of the other two left `SHOW CREATE USER reader` with `bb_reader` alone. Measured on 26.8.59: 4 loops at once ran the statements of the reader, then those of the pins, then the password step of `migrate` (`ALTER USER reader IDENTIFIED ...`), while `reader` sent probes (a mode set to `'break'` or `'any'`, `max_memory_usage = 1`, `getSetting` of a pin and of a limit). With the pins added to `bb_reader` by `ALTER ... ADD SETTINGS`, 1,277 of 5,000 probes ran with `'break'` (119 runs). With `bb_reader_modes`, 0 of 15,000 probes were wrong (223 runs), and after any run `SHOW CREATE USER reader` names both profiles. An `INHERIT` of `bb_reader_modes` inside `bb_reader` does not survive a run of the statement that sets `bb_reader`. `SET profile = 'default'` removes no pin. `bb_public` holds its pins in its one profile statement, which sets it whole, so it needs no second profile; a change of `bb_public` edits that statement. Test (v0.3): `reader_limits_never_break`.

Open: the CPU share by workload and the nested workloads were not tested under the writer. The read-load test ([code.md](code.md#load-test)) checks `reads` before v0.3 and the public-load test checks `reads_public` before v0.6; if it does not hold, the fallback is `concurrent_threads_soft_limit_num` on the server and the concurrency limits alone.

```text
$ clickhouse client --host localhost --user reader --password "$(cat secrets/ch_reader)"
reader@localhost :) INSERT INTO bigbrotr.relays VALUES (1, 'wss://x', 1);
Code: 164. DB::Exception: reader: Cannot execute query in readonly mode. (READONLY)
reader@localhost :) SELECT count() FROM bigbrotr.events WHERE positionCaseInsensitive(content, 'negentropy') > 0;
Code: 159. DB::Exception: Timeout exceeded: elapsed 600.000312 seconds, maximum: 600. (TIMEOUT_EXCEEDED)
```

**The cost before the run.** `bigbrotr sql --dry-run "<query>"` does not run the statement: it prints what `EXPLAIN ESTIMATE` gives for it as `reader` (the rows, the parts and the marks that it would read, for each table) beside the limits of `bb_reader` (`max_execution_time`, `max_memory_usage`, `max_result_bytes`), so a reader learns the size of a scan before the scan. The rows are the most that the statement reads: a `LIMIT` can stop it before. ClickHouse estimates the tables of the record and of the counts; it gives no number for `numbers()` or a `system` table, nor for a `count()` that it answers from the metadata of a table. `--json` prints it as `bigbrotr.sql/1` with `estimate` (`tables[]`, `rows`, `parts`, `marks`, `subquery_rows`, `slow`, `limits`) and no item.

- **The rights and the limits are those of the run.** An estimate is a statement of `reader`: a table that `reader` may not read is refused with `ACCESS_DENIED`, a setting over its constraint with `SETTING_CONSTRAINT_VIOLATION`, a row limit in the statement with `TOO_MANY_ROWS` (measured on ClickHouse 26.8.59.11).
- **Subqueries.** The engine evaluates the scalar subqueries of the statement, and those of an `IN` on a column of the key, to make the estimate (measured on the same engine: the estimate of a statement took the 2.0 s of its subquery), under the limits of `bb_reader`. `subquery_rows` counts the rows that this read. An error of a subquery can quote a value of the record, as the error of the run can; nothing else of the record is in the output.
- **`slow`.** A read of the events or of the sightings that neither a `kind` nor a `created_at` range narrows reads the table whole; the text then says "slow: add a kind and a created_at range". The plan of the engine says it (`EXPLAIN json = 1, indexes = 1`: the columns that each index of the read uses), not a search of the text, so it holds for a view, a raw table, a join and a subquery. This second statement goes out only when the estimate names one of the two tables; it evaluates the subqueries once more, and `subquery_rows` counts both.
- **What has no estimate.** A syntax error is refused at its place in the statement, before the estimate, by the same parser query as for a run (`formatQuery`). A statement that is no `SELECT` (`INSERT`, `SET`, `SHOW`) has no estimate. Both, like two statements at once, are `sql-failed` with exit 1 ([cli.md#sql](cli.md#sql)).

Tests: `sql::dry_run_reads_no_row` (for a scan of `bb.event` with and without a kind and a range, the printed rows equal the engine's estimate, and `system.query_log` holds no statement that read a table; for a statement with a subquery, the output names the rows that the subquery read, and the statement itself did not run), `sql::dry_run_marks_a_scan`, `sql::dry_run_document`, `sql::dry_run_refusals`.

`bigbrotr sql` adds a hint to a timeout: "add kind and a created_at range, or raise max_execution_time for this statement (SETTINGS max_execution_time = 3600 at its end)". Each `bigbrotr sql` is one request with no session, so a `SET` holds for nothing after it. With `readonly = 2` the user can raise the time up to the profile maximum; memory, result size, the workload and every overflow mode stay fixed ([#overflow](#overflow)).

Release: v0.3 (`reader`, the workloads); v0.6 (`reader_public`).

<a id="sql-views"></a>
### The documented views

Three families. Statistics views answer counts in milliseconds. Lookup views are parametric views: they take an id, an author or a tag in hex, convert it once and hit the key. Scan views count and group over the record; they show hex ids and readable columns, and they are slow without a kind and a `created_at` range. A `WHERE id = '…'` on a scan view works but reads everything; the comment at the top of each view says so.

The list of views, their columns, their rules and the two example definitions (`bb.event`, a scan view, and `bb.sightings_of`, a lookup view with `access`, `import_id` and the relay map) are in [data.md#views](data.md#views); that section is the contract, and this file keeps no second copy.

Rules:

- Every scan view runs `FINAL` per partition (`do_not_merge_across_partitions_select_final = 1`), so its memory is bounded by the largest month, not by the table. A test runs `SELECT kind, count() FROM bb.event GROUP BY kind` and the same on `bb.sighting` as `reader` under the profile limits on the full-density month, and records the time and the peak memory; a run over 4 GB fails the test. It runs on the month of the full-density study when that exists, and it is a row of [../EXIT.md#v1.0](../EXIT.md#v1.0); no stage waits for it.
- The comments of the views and columns and the list `bb.help` are the only schema text. `bigbrotr schema docs` renders them into the reference and `SCHEMA.md`; a test checks that the file is fresh.
- **A view has the names and the types of the documents.** A column is named as the field of the JSON item that holds the same value (`relay`, `insert_day`, `events`, `relays`, `received_bytes`, `first_seen`), never as the storage key of the table behind it (`ins`, `src`, `n`, `k`, `b`). A day is a `Date`; a month is the `Date` of its first day, so it compares with a date and stands on a chart axis; a share is 0 to 1. Where a document has `null`, the view has `NULL`, never an empty string, a zero or the year 1970. So a reader who learned a name from a document writes it in SQL, and a query written on the instance runs on an export ([data.md#views](data.md#views), [#names](#names)).
- **The views describe themselves.** `bb.help` has one row per view: `view`, `family` (`lookup`, `statistics`, `scan`), `parameters`, `answers` (the question in one sentence), `cost` and `example` (a query that runs). `schema docs` prints the same row in the section of the view. A lookup view takes parameters and so shows no column in `system.columns`: `SELECT * FROM bb.help` is the first query of a notebook and of an agent.
- The views are a public interface from v0.3, settled at the tag `0.1.0` and frozen at v1.0 ([Versioning](#versioning)). The raw tables are not: they change with migrations.
- Every view has a test on real engines, and for each view that a folder has ([data.md#views](data.md#views), "Not in a folder") the same test runs on its DuckDB form over an export ([Export files](#export)).
- A view that only names and types the columns of its table costs a few milliseconds more than the raw-table query. A view that adds to them costs also what it adds: `bb.event` its marks, when the query names one, and `bb.replication`, `bb.replication_month`, `bb.replication_summary`, `bb.seen_on_no_other` and `bb.holder_month` always their denominators; these five stay under 1 s ([Question → view](#sql-questions)). The times are measured (ClickHouse 26.8, 2 M events) and no test holds them: a bound on time comes with the hardening.

The setting inside a view definition works on ClickHouse 26.8: the scan through a view that sets it took 1.1 s and 634 MiB, as without the view (measured, [data.md#exact-counts](data.md#exact-counts)), and the view runs for a `readonly = 1` user ([The reader users](#sql-limits)). What the v0.3 test above still checks is the full-density month under the reader limits.

Release: v0.3 (base and lookup views); v0.4 (statistics, coverage and current-state views).

<a id="sql-questions"></a>
### Question → view

The first page of the SQL reference. A researcher finds the question, then the view. Statistics views come first; scan views are last and marked slow.

| Question | View | Speed | From |
|---|---|---|---|
| Events per day and kind, with the name, the NIP and the family of the kind | `bb.kind_day` | ms | v0.4 |
| The numbers of the front page as they were on each day | `bb.headline_log` | ms | v0.4 |
| Of which months are the events that arrived on a day | `bb.seen_day` | ms | v0.4 |
| The sizes, hours and levels of the events of a month and kind | `bb.facet_month` (`facet`) | ms | v0.4 |
| Which tag names, clients, media hosts and report types the events use, per month and kind; which hashtags, clients and bridges the notes use, per day | `bb.facet_month`; `bb.facet_day` (`facet`) | ms | v0.8 |
| Which events the most different authors replied to, quoted, reacted to, reposted or zapped on a day | `bb.cited_day` (`insert_day`, `reference`) | ms | v0.8 |
| On how many relays the events of a month were seen at any time, held at the last audit, or over distinct content groups, with the relays that covered it | `bb.replication`, `bb.replication_month`; each relay: `bb.coverage_month` | under 1 s | v0.4 |
| On how many relays an event of a month and kind is, in one row: mean, median, 90th percentile, share on one relay | `bb.replication_summary` | under 1 s | v0.4 |
| How many relays hold half of the events of a month; which events are on relays of one host or one network only | `bb.relay_cover`; `bb.holder_month` | ms; under 1 s for `bb.holder_month` | v0.4 |
| Daily, weekly and monthly active authors (no one-time key) | `bb.active_authors` | ms | v0.4 |
| How the events of a month are spread over their authors; how many authors stay, come and leave; events, kinds, lifetime and relays per author | `bb.author_volume_month`; `bb.author_cohort`; `bb.author_dist` | ms | v0.4 |
| Which relays the current relay lists name, how long and how old the lists are | `bb.relay_list_stats` | ms | v0.4 |
| New events per relay and day | `bb.relay_day(relay)` | ms | v0.4 |
| Events seen on only one collected relay, by whether the author declares it | `bb.seen_on_no_other`, which carries its denominator | under 1 s | v0.4 |
| Kinds per relay and month; the oldest and the newest event of each relay | `bb.relay_kind_month(relay)`; `bb.relay_span` | ms | v0.4 |
| How long after `created_at` events arrive live, by kind; late first live arrivals by class | `bb.delay_first`; the median and the 95th percentile: `bb.delay_summary`, of the copies on one relay: `bb.relay_lag_summary` | ms | v0.5 |
| From which relays events first arrive live, and whether their author declares them; restricted kinds served with no AUTH | `bb.relay_first`; `bb.restricted_served` | ms | v0.5 |
| Which relays hold the same events | `bb.overlap` | under 1 s, with a month | v0.4 |
| How much history each relay gave, per month | `bb.coverage_month` | ms | v0.4 |
| Deletion and vanish requests per month, and the current events they mark | `bb.kind_day` (kinds 5 and 62), `bb.deletion`, `bb.current_*` | ms; seconds for `bb.deletion` and `bb.current_*` | v0.4 |
| Where an author's events are found; follows; declared relays now and at a past instant | `bb.author_relay`, `bb.follows`, `bb.relay_list`, `bb.write_relay_span` | seconds: they read every row. One key in ms: `bigbrotr.author_relay` by `pk8`, `bigbrotr.list_span` by `kind` and `target`, `bigbrotr.relay_list` and `bigbrotr.write_relay_span` by `pubkey`, each `= unhex('…')` | v0.4 |
| Authors active in any range of days; the kinds of every author; how many of the events on a relay come from authors who list it | `bb.author_day`, `bb.author_kind`; `bb.relay_declared` | seconds; ms for `bb.relay_declared` | v0.4 |
| Which copies a relay stopped serving, per month and removal cause | `bb.relay_removal_month`; over all relays, by the age of the events: `bb.gone_month`; one row per transition: `bb.transition` | ms; about 1 s for `bb.gone_month` | v0.5 |
| How far back each relay still holds events, beside the retention that it declares | `bb.retention_horizon` | ms | v0.5 |
| How many relays have each network, software, country, tested NIP or requirement, per day | `bb.relay_census_day` | ms | v0.5 |
| RTT and check results of a relay, per day | `bb.relay_health_day(relay)` | ms | v0.5 |
| Arrival spread across relays; answers to id checks; deletion compliance; events no audited holder still has; author-selective absence | `bb.arrival_spread`, `bb.id_checks`, `bb.deletion_compliance`, `bb.no_holder_left`, `bb.selective_absence`, `bb.selective_absence_author`; one row per asked id: `bb.spot_check` | ms | v0.8 |
| Relay reach | `bb.relay_reach(days)` | about 2 s with 20,000 relays and 30 days | v0.5 |
| Zap receipt amounts (unverified) | `bb.zap_month`, `bb.zap_signer_month` | under 1 s | v0.10 |
| Who followed a key, from when to when; who mutes it in public | `bb.follow_span`; `bb.mutes` | seconds for `bb.follow_span`, which reads every row: one key in ms is `bigbrotr.list_span` by `kind` and `target`; ms for `bb.mutes` | v0.10 |
| How many notes and replies a key signed, how many reactions and reports it got (no one-time key) | `bb.author_counts` | seconds: it reads every row. One key in ms: `bigbrotr.author_counts` by `pubkey` | v0.10 |
| How large the follow graph is, with no seeds: the followers and the follows of its keys, the follows with and without the follow back, the age of the lists; by how many lists a key is muted, and how many reports name it | `bb.author_dist` (`metric`) | ms | v0.10 |
| Which keys are closest to the seeds of this installation, with their followers and counts; every run, with its seeds and its graph | `bb.rank` (`position`); `bb.rank_runs` | under 1 s | v0.10 |
| Checks of one relay over time | `bb.relay_check_latest` (latest); the `checks` rows through `bigbrotr relay show <url> --checks` | ms | v0.3 |
| One event by id | `bb.event_by_id(id)` | ms | v0.3 |
| Which relays had an event, first seen when | `bb.sightings_of(id)` | ms | v0.3 |
| Did relay R have event E at instant T | `bb.presence(relay, id, at)` | ms | v0.3 |
| Everything of one author; events with a tag | `bb.events_of(author, kinds)`, `bb.tagged(name, value)` | ms | v0.3 |
| The current profile, follow list, relay list of every author; the current version of each coordinate | `bb.current_profile`, `bb.current_follows`, `bb.current_relay_list`; `bb.current` | seconds: they read the whole kind. One author: `bb.events_of(author, kinds)`, newest first, in ms (recipe 3) | v0.4 |
| Events in the record that requests mark; active authors or the overlap of two relays at an earlier cut | `bb.event`, `bb.sighting` (recipes 11 to 13) | slow: always with a kind and a `created_at` range | v0.4 |
| Anything else over events and sightings | `bb.event`, `bb.sighting` | slow: always with a kind and a `created_at` range | v0.3 |
| Anything else over sessions | `bb.session` | slow: always with a relay (`relay_id`, its registry number) | v0.3 |

Release: v0.4 (the page); the rows from the release in the table.

<a id="sql-recipes"></a>
### Recipes

The documentation ships SQL recipes: the fifteen questions below and the reference analyses ([A01 to A08](#reference-analyses)). Each recipe runs in a test against a test database. The reference analyses A01 to A08 are also the reference queries of import. At v0.4 they give equal numbers after an export of one installation and its import into another ([../EXIT.md#v0.4](../EXIT.md#v0.4) row 3): A01 to A05 and A08 on both installations, A06 and A07 on the first one and, in DuckDB, on the export folder. At v1.0 they give the same numbers in ClickHouse after an import at size as DuckDB gives on the export folder ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 18). The catalog row of each question is in [statistics.md#question-map](statistics.md#question-map).

```sql
-- 1. One event by id (q-1)
SELECT id, pubkey, kind, created_at, level, substring(content, 1, 48) AS content
FROM bb.event_by_id(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b');

-- 2. Which relays had it, seen when (q-31, q-32)
SELECT relay, method, first_seen, round(delay_ms / 1000, 2) AS delay_s
FROM bb.sightings_of(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b')
ORDER BY first_seen LIMIT 6;

-- 3. The latest profile of an author (q-23)
SELECT created_at, JSONExtractString(content, 'name') AS name, JSONExtractString(content, 'nip05') AS nip05
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = [0])
WHERE created_at <= toUnixTimestamp(now()) + 86400
ORDER BY created_at DESC, id LIMIT 1;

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

-- 7. On how many relays an event was seen at any time, by kind, in one month, with the relays that covered it (q-64)
SELECT kind, relays, events, relays_covered, relays_collected
FROM bb.replication
WHERE month = '2026-11-01' AND kind IN (0, 1, 3, 7, 10002)
ORDER BY kind, relays;

-- 8. Publication delay, live sightings only, by kind, gift wraps left out (q-67)
SELECT kind, round(quantile(0.5)(d), 2) AS p50_s, round(quantile(0.95)(d), 1) AS p95_s,
       countIf(d < -60) AS future_dated, count() AS events
FROM (SELECT id, kind, (toUnixTimestamp64Milli(min(first_seen)) - any(created_at) * 1000) / 1000 AS d
      FROM bb.sighting WHERE method = 'live' AND import_id IS NULL AND kind != 1059 AND created_at >= 1796083200 AND created_at < 1796774400 GROUP BY id, kind)
GROUP BY kind ORDER BY events DESC LIMIT 5;

-- 9. Coverage of a relay's history, per month (q-53, q-58): a month without an ok session is unknown, not empty
SELECT month, method, covered_s / nullIf(window_s, 0) AS covered, statuses
FROM bb.coverage_month WHERE relay = 'wss://relay.primal.net'
ORDER BY month DESC, method LIMIT 12;

-- 10. A substring search in the content (q-88): always with a kind and a time range
SELECT count() AS hits, uniqExact(pubkey) AS authors
FROM bb.event WHERE kind = 1 AND created_at >= 1790812800
  AND positionCaseInsensitive(content, 'negentropy') > 0;

-- 11. Events of one month in the record that a deletion (NIP-09) or vanish (NIP-62) request marks (q-29)
SELECT kind, countIf(deletion_requested) AS deletion_requested, countIf(vanish_requested) AS vanish_requested,
       count() AS events
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200
GROUP BY kind ORDER BY events DESC LIMIT 10;

-- 12. Monthly active authors of 2026-11 as of the end of insert day 2026-12-01 (q-78); one-time keys are not authors
SELECT uniqExact(pubkey) AS authors
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200 AND kind NOT IN (445, 1059)
  AND insert_day <= '2026-12-01';

-- 13. Events of 2026-11 held by two relays, as of the end of insert day 2026-12-01 (q-72)
SELECT count() AS shared FROM (
  SELECT id FROM bb.sighting
  WHERE created_at >= 1793491200 AND created_at < 1796083200 AND import_id IS NULL AND insert_day <= '2026-12-01'
    AND relay IN ('wss://relay.damus.io', 'wss://nos.lol')
  GROUP BY id HAVING uniqExact(relay) = 2);
-- 14. Relays that serve restricted kinds to an anonymous reader (collect.md#restricted): local sightings by live or req, without AUTH, per relay and kind
SELECT relay, kind, uniqExact(id) AS events, min(first_seen) AS first, max(first_seen) AS last
FROM bb.sighting
WHERE kind IN (4, 78, 1059, 30078) AND access = 'anon' AND method IN ('live', 'req') AND import_id IS NULL
  AND created_at >= 1793491200 AND created_at < 1796083200
GROUP BY relay, kind
ORDER BY relay, kind;
-- 15. Kinds that one-time keys sign: more than 95% of their keys signed one event in all, and they are more than 1% of all keys; on one key in 16
WITH signers AS (
  SELECT pubkey, sum(events) AS signed, groupArray(kind) AS kinds FROM bb.author_kind WHERE pubkey < '1' GROUP BY pubkey)
SELECT kind, count() AS keys, round(countIf(signed = 1) / keys, 4) AS single_use,
       round(keys / (SELECT count() FROM signers), 4) AS share_of_keys
FROM signers ARRAY JOIN kinds AS kind
GROUP BY kind
HAVING countIf(signed = 1) > 0.95 * keys AND keys > 0.01 * (SELECT count() FROM signers)
ORDER BY keys DESC, kind;
```

Live `first_seen` is the local receive time, by one clock for every relay: an offset of that clock ([census.md#clock](census.md#clock)) moves each delay after `created_at` in recipe 8, and no difference between two relays. Recipe 3 takes the newest stored version that is not dated more than a day ahead of now. `bb.current_profile` gives the current one of every author by the rule of [data.md#current-state](data.md#current-state), which compares the date with the arrival, and reads the whole kind for it. Recipe 7 reads the statistics table in milliseconds (all months 19 ms, measured) and its denominators from `relay_kind_month` in under 1 s; the raw form over `bb.sighting` reads one month in about 6 min (estimate) and is kept only as the test that the table is right. A recipe over a whole archive with no kind and no range hits the profile time limit by design. The view names of recipes 7 and 9 are those of [data.md#views](data.md#views). Recipe 14 shows which relays serve the restricted kinds to a reader without AUTH; that is itself an observation, and collection never leaves these kinds out ([collect.md#restricted](collect.md#restricted)). It scans one month of `bb.sighting`, like recipe 13.

<a id="reference-analyses"></a>
**The reference analyses A01 to A08.** They are the eight query shapes of the project's first analysis, exposed private keys (the string `nsec1` in events). They read only `bb.event`, `bb.sighting`, `bb.current_profile` and `bb.current_follows`, which an export folder holds in its DuckDB form, so each runs in ClickHouse and in DuckDB. They count no `bb.relay` row and never split sightings by `method` or `import_id`, because an import changes both by design ([data.md#import](data.md#import)). The set `S` is the authors of the events that A02 or A03 find. `T` is the end of the cut of the export (the first second after the day `cut.as_of` of its manifest), so a run gives the same numbers on both sides; a script puts `T` in place of the number 1796813892 in A08. Each analysis has one result: its rows in the order of its `ORDER BY`. Two runs agree when each of A01 to A08 returns the same rows.

```sql
-- A01. Snapshot counts: events, relays with a sighting, event-relay pairs
SELECT (SELECT count(*) FROM bb.event) AS events,
       (SELECT count(DISTINCT relay) FROM bb.sighting) AS relays_with_events,
       (SELECT count(*) FROM (SELECT DISTINCT id, relay FROM bb.sighting)) AS event_relay_pairs;

-- A02. Events whose content holds the string nsec1, by kind
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors
FROM bb.event WHERE content ILIKE '%nsec1%'
GROUP BY kind ORDER BY kind;

-- A03. Events whose tags hold the string nsec1, by kind
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors
FROM bb.event WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%'
GROUP BY kind ORDER BY kind;

-- A04. On how many relays the events of A02 and A03 were seen
WITH hits AS (SELECT id FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT relays, count(*) AS events
FROM (SELECT id, count(DISTINCT relay) AS relays FROM bb.sighting
      WHERE id IN (SELECT id FROM hits) GROUP BY id)
GROUP BY relays ORDER BY relays;

-- A05. Per key of S: events, first and last created_at
WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last
FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s)
GROUP BY pubkey ORDER BY pubkey;

-- A06. Followers of each key of S: current kind 3 lists that tag the key with p (ClickHouse form)
WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers
FROM bb.current_follows AS f ARRAY JOIN f.tags AS t
WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s)
GROUP BY pubkey ORDER BY pubkey;

-- A06, DuckDB form: the same rows
WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT t[2] AS pubkey, count(DISTINCT follower) AS followers
FROM (SELECT pubkey AS follower, unnest(tags) AS t FROM bb.current_follows)
WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s)
GROUP BY t[2] ORDER BY pubkey;

-- A07. The current profile of each key of S
WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, created_at, id, CAST(deletion_requested AS INTEGER) AS deletion_requested
FROM bb.current_profile WHERE pubkey IN (SELECT pubkey FROM s)
ORDER BY pubkey;

-- A08. Events of each key of S in the 90 days before the cut T (here T = 1796813892)
WITH s AS (SELECT DISTINCT pubkey FROM bb.event WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, count(*) AS events
FROM bb.event WHERE pubkey IN (SELECT pubkey FROM s)
  AND created_at >= 1796813892 - 7776000 AND created_at < 1796813892
GROUP BY pubkey ORDER BY pubkey;
```

A06 is the one analysis with two forms and one result: an array join has no spelling that both engines share, and a join by `LIKE` does not scale to 1 G events. Both forms give equal results (checked on ClickHouse 26.8 and DuckDB over the same rows). A test that compares ClickHouse with DuckDB ([EXIT v0.4](../EXIT.md#v0.4) row 3, [EXIT v1.0](../EXIT.md#v1.0) row 18) runs the form of each engine. A02 to A08 scan every content and tags column, so at 1 G events a script runs them with `max_execution_time = 3600`, the most that the `reader` profile allows. About 1 event in 10,000 of the test corpus holds `nsec1` (17 k of 167 M; estimate), so a small record can give an empty `S`, and then A04 to A08 compare nothing. A test that uses `S` defines its record so that `S` is not empty ([EXIT v0.4](../EXIT.md#v0.4) row 3), and fails when `S` is empty; a script reports the size of `S` beside the numbers.

Release: v0.3 (user, base views, recipes 1, 2, 4, 5, 6, 8, 10, 14); v0.4 (recipes 3, 7, 9, 11, 12, 13, 15, the statistics and current-state views, A01 to A08).

<a id="export"></a>
## Export files

`bigbrotr export` writes a self-contained folder for analysis outside ClickHouse, a readable copy without the system, and moving data between installations ([cli.md](cli.md) for the command). The real backup is `bigbrotr backup` ([deploy.md](deploy.md)). `bigbrotr import` reads the same folder ([data.md#import](data.md#import)).

```text
exports/2026-11/
├── README.md          # generated: what this folder is, who made it, its cut and filter, how to open it, how to cite it
├── MANIFEST.json      # written last: present = complete
├── MANIFEST.sig       # the signature of the manifest by the identity key, when its file exists
├── SHA256SUMS         # every data file; sha256sum -c SHA256SUMS works everywhere
├── SCHEMA.md          # the data dictionary, from the column comments: the same text as the SQL reference
├── views.sql          # the bb.* views in DuckDB form, over this folder or over a list of folders
├── relays/part-0000.parquet
├── sessions/part-0000.parquet …                   # sessions whose window overlaps the filter; transitions, retention, samples, checks, docs the same way
├── stats/kind_day/part-0000.parquet …             # one folder per statistics view of a per-period table, at the cut
├── events/month=2026-11/part-0000.parquet …
├── requests/part-0000.parquet …                   # the deletion and vanish requests of these events that the filter leaves out
└── sightings/month=2026-11/part-0000.parquet …
```

| Topic | Rule |
|---|---|
| Formats | Parquet (default, ZSTD level 3) and JSONL (ZSTD). CSV only through `bigbrotr sql --out x.csv`. |
| Partitions | Month of `created_at`, Hive style (`month=2026-11`), the same cut as the store partitions. |
| Files | One row group each: about 128 MiB before compression and at most 1 M rows, sorted like the store key ([data.md#export](data.md#export)). On the test corpus a file of events has about 53 MB, one of sightings 6 MB (measured). |
| Columns | As the `bb.*` views, with their names and types ([The documented views](#sql-views)): hex ids, `level`, `content` null when not kept, the marks, `insert_day` as a date, and `import_id` on sightings; `sig` in hex on events; `level`, `method` and `access` as text. Strings are UTF-8 (`output_format_parquet_string_as_string = 1`). DuckDB refuses invalid UTF-8, so `import` refuses it like intake ([collect.md#verification](collect.md#verification)). The Parquet files carry no custom metadata (the ClickHouse writer has no setting for it): the manifest holds the schema number and the list of the columns of each table with their types and meanings, the data dictionary for a program. |
| Selection | By first insert day, never by `created_at` alone. The cut is the last insert day that is closed and whose statistics job has ended, never the current day: a row that enters later on the day of the export is in the next folder, not lost between two. With no such day `export` exits 2, names the first day that can be exported and leaves no folder; the plan of the command counts the rows that entered after the cut and are in no folder ([data.md#export](data.md#export)). It is written in the manifest (`cut.as_of`, a date), with `canon`, the relay map version that the relay URLs of the files follow ([data.md#export](data.md#export)). `export` refuses a target folder that exists and is not empty. |
| What is not there | `removed` of the manifest names what the installation took from these rows on purpose, and `collect` the levels of each time: so a month that is empty by a decision never reads as a month in which the relays had nothing ([data.md#export-removed](data.md#export-removed)). `evidence` counts apart what the installation saw itself and what it imported ([data.md#export-evidence](data.md#export-evidence)). |
| Incremental | `--after <MANIFEST.json>`: every row that entered after that cut, whatever its `created_at`. Correct when history arrives late. The manifest of such a folder names its base (`cut.after`, `cut.base_sha256`), and `views.sql` reads a list of folders as one: one row per key, as the views of the instance give ([data.md#export](data.md#export)). Two limits, said in the `README.md` of the folder: a body that became richer after the first cut is not in a delta (a full export has it), and a folder whose filter has no kind 5 and 62 cannot show a deletion or vanish request made after its cut. |
| JSONL events | Exactly the signed event, nothing more. `lean` and `meta` events are not written to JSONL, because they are not valid Nostr events; the command counts them. |
| JSONL provenance | The sightings are files of their own, joined by id: `{"id", "url", "relay", "method", "access", "import_id", "first_seen_ms"}`, with the registry URL beside its canonical relay as in a Parquet row. No field is added to the event. A JSONL folder has the tree of a Parquet folder (`events/month=…/part-0000.jsonl.zst`, `sightings/month=…/part-0000.jsonl.zst`): one layout for both formats, and `import` reads it as an export folder. |
| Checksums | SHA-256 per file, in the manifest and in `SHA256SUMS`. `SHA256SUMS` lists every data file: every file but `MANIFEST.json`, `MANIFEST.sig` and itself; the manifest is the last file. One hash: `sha256sum` is on every machine, and a second one doubles the read of the folder. |
| For a stranger | `README.md` is generated: what the folder is, the installation that made it, the cut and the filter, how to open it (`duckdb -init views.sql`), three queries, the limits (one point of view; the levels; the coverage), how to cite it. The manifest has `licence` (one optional SPDX word for the observations of this installation; the events belong to their authors) and `cite`. |
| Public | `export --public` writes a folder that may leave the machine. The URL of a relay with `secret_path` is written with `/…`, in every file that names it, `MANIFEST.json` and `README.md` among them, and `checks` and `relays` have no text of a relay that can name one ([data.md#export](data.md#export)). Nothing else differs from the complete folder: every event is written as it is stored, with its content and with its marks as facts, as a reader with no token gets the record in `public` mode. The manifest says `"access_mode": "public"` and counts the paths replaced (`left_out.secret_paths`). Without the flag the folder is the complete copy for a move between installations (the count is 0), and the plan of the command says what a public folder would replace ([data.md#export](data.md#export)). |
| Statistics | `stats/` holds one folder of Parquet files per statistics view of a per-period table at the cut of the folder, with the columns of the view, for the whole installation and not for the filter of the folder; a table that keeps only its last state is not written ([Citing a number](#cut)). The four tables measured are 232 MB together on the test corpus, whose record is 111 GB as Parquet ([data.md#export](data.md#export)). Over several folders the statistics views read the folder with the newest cut only. A reader with no database reads every published number and can compare an own count with it. |
| Graph | From v0.10 the folder also holds the edge tables `follows/part-*.parquet` (`followed`, `follower`: the current edges) and `follow_span/part-*.parquet` (every column of `bb.follow_span`: the history of each edge, with a row per list), and `rank/part-*.parquet` (the keys of the newest converged run up to the cut) and `rank_runs/part-0000.parquet` (every run up to the cut), when the installation has them (q-97); keys as 64 lowercase hex. No page draws the graph: these files are for graph tools. `import` reads none of them and says so (`not_read`): they are derived, and the importing installation computes its own. |

The manifest, with its one example and its fields, is in [data.md#export](data.md#export).

```text
$ cd ./exports/2026-11 && duckdb -init views.sql
D SELECT kind, level, count(*) AS events, count(content) AS with_content FROM bb.event GROUP BY ALL ORDER BY kind;
```

DuckDB starts in the folder: `views.sql` names the files from there. A query written against the instance's `bb.*` views runs on the export with no change, for the views that a folder can give ([data.md#views](data.md#views), "Not in a folder"); a lookup view takes its parameters with `:=`, `FROM bb.event_by_id(id := '…')`. Measured reference: the test corpus, 167.4 M events and 3.86 G sightings, takes 111 GB in Parquet (measured).

Exit tests: an export read with DuckDB has the schema and counts of its manifest; export then import gives the same rows ([data.md](data.md)); two exports of the same cut have equal file lists and checksums ([../EXIT.md#v0.4](../EXIT.md#v0.4) row 4). At size, the full-density month goes through export and import in several orders with equal rows ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 6).

Two exports of the same rows by one version of BigBrotr and one of ClickHouse are byte-identical ([data.md#export](data.md#export)); `software` in the manifest names both, so a reader knows which checksums compare.

Release: v0.4.

<a id="mcp"></a>
## MCP: agents read through the official ClickHouse server

An agent reads an installation with SQL, as a researcher does. The documentation shows the official ClickHouse MCP server (`mcp-clickhouse`, github.com/ClickHouse/mcp-clickhouse) connected as `reader`, with the `bb.*` reference and the page "question → view" as the context the agent reads first. The server exposes `run_query`, `list_databases` and `list_tables`; with `CLICKHOUSE_ALLOW_WRITE_ACCESS` unset it runs every query with `readonly = 1`, and the `reader` grants are the real boundary. The profile limits of `bb_reader` bound each query.

```json
{
  "mcpServers": {
    "bigbrotr": {
      "command": "uv",
      "args": ["run", "--with", "mcp-clickhouse", "--python", "3.12", "mcp-clickhouse"],
      "env": {
        "CLICKHOUSE_HOST": "127.0.0.1",
        "CLICKHOUSE_PORT": "8123",
        "CLICKHOUSE_USER": "reader",
        "CLICKHOUSE_PASSWORD": "<the content of secrets/ch_reader>",
        "CLICKHOUSE_SECURE": "false",
        "CLICKHOUSE_DATABASE": "bb"
      }
    }
  }
}
```

Three facts are on that page, because the agent meets them. `reader` also reads the raw database `bigbrotr`: the registry with the paths marked secret, and stored ciphertext when `encrypted = "full"`; the example sets the database `bb`. The agent shares the slots of `reader`, 4 to 16 by the memory, with the CLI reads and the requests with a token, so a loop of heavy scans makes those wait. And `content` and `tags` are text from strangers: they can hold sentences written for a model, so an agent that reads event content gets no tool that writes or sends in the same session. The first query of an agent is `SELECT * FROM bb.help` ([The documented views](#sql-views)).

The agent runs on the installation's host or reaches the ClickHouse HTTP port through an SSH tunnel; the port is never published to the network ([deploy.md](deploy.md)). BigBrotr ships no MCP code. Own MCP tools on the query core are a later row with a trigger: a user asks for an agent answer that SQL through this server cannot give.

Release: v0.4 (the documentation page).

<a id="archive-relay"></a>
## Archive relay

`serve` runs a read-only Nostr relay at `ws://host:7070/relay`: same port, same token, the root path stays with the web interface. The path answers the upgrade and the NIP-11 document (`Accept: application/nostr+json`) to everyone in both modes, because a client reads the document and the challenge before it can prove a key; in `private` mode nothing else is sent before the proof. Any other request there gets HTTP 426. It serves only `full` events, and the installation's own events ([nip66.md#own-events](nip66.md#own-events)).

| Message | Behaviour | Limit |
|---|---|---|
| `REQ` | each filter runs through the core with its own `limit`, page after page while a page is short and has a `next`, and the results are merged as a distinct union, `created_at` DESC, sent page after page; then `EOSE`, never for a short page; then the live tail | `max_limit` 500, default 100; 20 subscriptions per connection; 10 filters per message (start value) |
| `CLOSE` | ends the subscription | — |
| `COUNT` | NIP-45 `{"count": n}`: the number of events that a `REQ` of the same filters would serve with no `limit`. It is exact, but for a filter with no condition, alone or among others: that is the count of the whole record ([Counts](#count-of-all)), with `"approximate": true`, because it has the replaced versions and the events without their content, which a `REQ` does not serve | the request budget; over it, `CLOSED` with `blocked:` (NIP-45: a refusal is a `CLOSED`). Several filters are counted by their ids, at most 100,000 in one message (start value): over it, `CLOSED` with `blocked:`, and each filter alone has no such limit |
| `NEG-OPEN` | NIP-77 on the filter set; the client asks for what it lacks with `REQ {ids}` | 1,000,000 records per session, 2 sessions per connection, 4 per client address, 16 per instance (start values), and the memory that serve has for all of them ([below](#sync-memory)); a session that gets no message for 60 s ends with `NEG-ERR` `closed:` (start value). Each message of a session counts its records as rows of its address |
| `EVENT` | refused: `["OK", id, false, "blocked: read-only archive"]` | — |
| `AUTH` | the first message of the relay on each connection is its challenge, in both modes and also with a token. An answer (NIP-42) proves one key, and each proven key of a connection counts, at most 10 (start value). In `private` mode the way in is a token in the `Authorization` header of the upgrade request, or a proven key that the tokens file lists. In both modes a proven key is a party of its own events ([below](#restricted-events)). A client that needs neither leaves the challenge without an answer. The `relay` tag of the answer must name `[serve] url` ([config.md#serve](config.md#serve)), and its `created_at` must be within 10 minutes; with no `url` no key can be proven | 8 connections per client address; one more gets HTTP 429 with `Retry-After: 60` (start value) at the upgrade. 256 connections in all (start value); one more gets HTTP 503. In `private` mode a connection that has proven nothing after 120 s is closed (start value) |

Conformance rules:

- A connection reads 20 messages a second, 100 at once (start values): the rest wait in its socket. The relay pings each connection every 30 s and closes one that is silent for 90 s. The time in which the relay reads nothing from a client, because too much waits for it, is no silence of the client. A message over 128 KiB closes the connection with the code 1009; at the stop of serve each connection is closed with 1001.
- Same subscription id: the new `REQ` replaces the old one; the old `EOSE` never reaches the new one.
- `limit: 0`: no history, `EOSE` at once, then the live tail.
- Replaceable and addressable kinds: only the current version (the `current` table).
- An event with the mark `deletion_requested` (NIP-09), `vanish_requested` (NIP-62) or `expired` (NIP-40) is served as any other, while it is stored `full` ([config.md#marked](config.md#marked)). A Nostr event has no place for a mark, so a client reads the requests themselves (kinds 5 and 62) or the marks over HTTP. The relay claims none of the three NIPs: `supported_nips` does not list 9, 40 or 62.
- A filter whose kinds are all stored `lean` or `meta`: `CLOSED` with `"unsupported: not stored in full here"`, never a silent empty answer.
- A filter with no read path inside the budget: `CLOSED` with `"blocked: …"` and the fields to add. It has no number of rows: the estimate also counts rows that this client does not get.
- `search` (NIP-50, v0.9): the events that hold the words, newest first, as every other filter; a common word is no reason for `CLOSED`. NIP-50 asks for an order by quality, and this archive judges none: the `description` of the NIP-11 document says "search: newest first".
- A slow client: serve holds the last 16 MiB of live events (start value, as JSON; about twice that with the parsed events), each one once for all the subscriptions and connections that wait for it. So all clients together hold no more than that, whatever they have read, and each one only the messages that are in line for its socket: 64 KiB of live events, or one. The oldest event leaves first, so the slowest client ends first: once an event that it has still to get is gone, or it is 64 batches of 256 KiB behind, every subscription of it ends with `CLOSED` `"error: slow consumer"`, and what waited is not sent. At 1 × live a client can stand still for more than a minute. The connection stays, and can subscribe again. While more than 1 MiB (start value) waits for the end of a history, a connection takes no more of the tail. An answer to a request is no part of the 16 MiB: serve reads the next page only when the client has taken the last one. Why not a copy for each subscription: one event of 500 kB then took 85 MiB for the 8 connections of one address (measured), of the 256 MiB that `serve` has ([config.md#shares](config.md#shares)). No unbounded buffer. Test: `slow_clients_hold_one_tail`.
- The live tail reads the acknowledged epochs of the two lanes of collect ([flow.md#lanes](flow.md#lanes)), each one once and in the order of its lane, from `by_arrival`. **Of the epochs of `live` it sends every body:** those that the live subscriptions and the recoveries of their gaps bring first. **Of those of `bulk` it sends the bodies created from 48 h before the subscription began on, and from the `since` of the filter on:** new events that only a relay without a live socket has, or that history stores before their live copy. The revisits of a relay ask for as much ([collect.md#relays](collect.md#relays)). A filter with no `since` and one with `since: 0` say the same. With all of history a client with a broad filter would soon be a slow one. NIP-01 says that a relay SHOULD send the new events that it receives. An older event that history finds, the bodies of an import and those of an epoch that a crash cut are not in the tail; the [walk by arrival](#arrival) has them all. The tail does not end below the lowest open number, as that walk does. A lane has one chain in flight ([flow.md#epoch-number](flow.md#epoch-number)), so none of its epochs comes late, and one position for each lane is enough: the tail reads each lane on its own, and an open epoch of history or a long read of one holds back no event of live. Only acknowledged rows go out, so no event leaves the relay before it is in the store. One walker of a serve reads each epoch once, every 2 s while a subscription is open, and each connection takes the events that its filters hold: `full` ones, no version that another one has replaced, whatever the `limit`. Of `bulk` it reads no body that is older than every open subscription asks for. A read is up to 500 events or 1 MiB (start values) in three statements, not some for each event: the rows, the bodies, the versions that replace some. When the bodies take more than the memory ([flow.md#reader-limits](flow.md#reader-limits)), the rows or the time (10 s) of one statement, it reads those of the first half. After a page that had no room for its rows, the next one asks for at most twice the rows that it had, so large bodies are not read for nothing. After one that was read again with half its rows it asks for no more than that page had, so the limit does not end each page. It goes out in batches of 256 KiB. The bodies are the time of a page. An event is new while its epoch began less than an hour after its time (start value). The new events of a page are asked by their times: the index of the times ([data.md#events](data.md#events)) leaves the older parts out, so they cost what is new and not what is stored. The old ones are asked by their authors too, in runs of 50 and in the same statement, for their times are in many granules. The engine refuses the statement over 4 M rows of `events`, and 102,400 more for each old event, before it reads (start values): a large part that was merged just now has the times of the new ones in all its granules. Then only an event of the last 5 minutes (start value) is new, for such a part has none of the minutes that its merge took. When this too is refused, or leaves all of the events new or none, all go by their authors. The statement has no estimate, which would plan it a second time. Measured on 30 M rows in 10 parts with 500,000 authors, where each part has an event dated in the future (release build of the core, own engine with 4 cores, a host at a load of 40 to 56, one run): 0.33 s for an epoch of 1 × live, 0.44 s for one of 10 × live, so 5,200 events a second where 1,157 arrive, and 6,100 a second when it is 40 epochs behind (these two while the engine did not sync its inserts). In a run while the disk stood still 1 × live took 0.9 s. By the authors alone it took 1.5 s, and 10 × live, at 256 events a second, was not reached. The bodies of 500 new events take 0.35 s on 300 M rows in 101 parts; those of 500 old ones about 1 s on the 30 M. A page with one old event takes 0.13 s on the 30 M rows and 0.7 s on the 300 M, where it takes 4.9 s when that one sends all of it by the authors; with 50 old ones 0.33 s and 2.7 s, in place of 0.9 s and 6.6 s (medians of 4 pages, bodies alone). A refusal takes its time too: 1.3 s on the 300 M rows with 50 old events in the page, and 3.4 s with 250 (one and two pages). A page with 250 old ones takes 10 s there, which is the time of one statement, so it can be read again with half its rows. 500 events of 520 kB in one epoch take 12 s. When it is more than 30 s (start value) behind the last epoch, all clients of the relay get new events late: serve logs it, and `bb_serve_tail_lag_seconds` says how far it is ([flow.md#metrics](flow.md#metrics)). An event that the history of the subscription gave does not come again; one that arrives a second time later (an import and collect, a raise) does. The words of a `search` are held against the content in memory, by the rules of the text index and for its kinds. A token that is no longer in the file ends the subscriptions with `auth-required:` at the next arrival.
- Prefixes are the NIP-01 ones: `blocked`, `rate-limited`, `invalid`, `restricted`, `auth-required`, `unsupported`, `error`.
- **The relay sends the signals that collect obeys** ([collect.md#backoff](collect.md#backoff), [collect.md#nip77](collect.md#nip77)): a `CLOSED` with `rate-limited:` carries the wait in milliseconds as its 4th element (NIP-01: a decimal text, `"60000"`; its absence "MUST NOT be read as an instruction to retry immediately"); a `NEG-ERR` for size carries the cap as its 4th element (NIP-77, a number), beside the text; a connection over the cap of its address gets HTTP 429 with `Retry-After`.
- **What a wrong request gets.** Before AUTH in `private` mode: `CLOSED` or `NEG-ERR` with `auth-required:`. An AUTH in `private` mode by a pubkey outside the tokens file, on a connection that nothing has opened: `OK false` with `restricted:`; with a wrong `relay` tag, challenge or time, or while `[serve] url` is not set: `OK false` with `invalid:`; an 11th key: `OK false` with `blocked:`. A filter that names a restricted kind before a key is proven: `CLOSED` or `NEG-ERR` with `auth-required:` and the kinds ([below](#restricted-events)). A token that the file does not hold: HTTP 401 at the upgrade. The 21st subscription of a connection: `CLOSED` with `blocked:` and the limit. One session of NIP-77 over a limit of its connection, its address or the instance: `NEG-ERR` with `rate-limited:` and the limit. A filter that is not valid: `CLOSED` with `invalid:`. A frame that is no JSON array, or an unknown verb: a `NOTICE` with `invalid:`, and the connection stays. What a refusal names has ended: a `CLOSED` for a `REQ` ends the open subscription of that id, a `NEG-ERR` the session.
- **NIP-67.** `EOSE` carries the completeness hint: `["EOSE", <sub>, ["finish"]]` when every stored event of the filters was sent, `["more"]` when the answer ended at a `limit` or at `max_limit`; the core knows it from its cursor. A filter with `limit: 0` asks for no stored event: its `EOSE` has two elements and no hint. An old client reads the first two elements. A `created_at` second that holds more matching events than `max_limit` cannot be paged with `until` on any NIP-01 relay: the hint is `more`, and NIP-77 or an export reads such a second whole.
- **One set for `REQ`, `COUNT` and NIP-77.** The set of a `NEG-OPEN` and the number of a `COUNT` with a condition are the events that a `REQ` of the same filters would serve: `full` events, current versions, and the own events for a filter whose `authors` names a signing key or that has `ids` alone. So every id of a NIP-77 set is served by `REQ {ids}`, and the relay passes the spot checks that collect runs on other relays ([collect.md#spot-checks](collect.md#spot-checks)).
- The live tail can carry an old event, which a relay sent as new or the recovery of a live gap found: a client that wants only new events sets `since`.
- The NIP-11 document is generated from the effective limits, never written by hand, and follows today's NIP-11: `software` is the URL of the project, `self` is the key that signs the NIP-66 own events, the identity key or the key of `[census.publish] key_file` (absent while no publication is on), `pubkey` or `contact` comes from `[identity] contact` (a `nostr:npub` gives `pubkey`, another URI `contact`; absent when not set), and the answer carries the three CORS headers of the NIP.

**Own events.** The events this installation signs (NIP-66, and NIP-85 from v0.10) are kept in `own_events` in PostgreSQL, never in `events` or `sightings`; no statistic counts them and HTTP shows them only on the pages of their publication. The relay serves them by these rules:

- A filter reads `own_events` when its `authors` names one of the installation's signing keys, or when it has `ids` and no `authors` (so a client can ask for each id of a NIP-77 set by its id alone); a filter with `search` never does, because the text index holds no own event. The signing keys are the identity key or the `key_file` key while NIP-66 publication is on, the service key of the current view while NIP-85 publication is on. Every other condition of the filter (`kinds`, `#d`, `since`, `until`, `ids`) applies to the own events as to any event.
- The same filter also runs through the core as before, because the store may hold network copies of the same events, fetched from relays. The two answers are merged by the relay's distinct union: an id in both is sent once, from `own_events`; `created_at` DESC; one `limit` for the whole filter. For an address with an own event and a stored copy of another version, the newer version wins by the rule of [data.md#current-state](data.md#current-state). A copy that is older than the own event is left out also when the own event does not meet the filter, because another version has replaced it. The core applies these rules, so a page, a `COUNT` and a NIP-77 set hold the same events.
- The whole floor set of a NIP-85 view is read by one filter with no `#d`: `{"kinds":[30382],"authors":[S]}` gives every stored assertion of the service key S in one answer, or the first `limit` ([nip85.md#serve](nip85.md#serve)); a filter with `#d` gives the assertions of the named keys.
- Own events have no live tail in v0.9: a new own event is found by a new `REQ`.
- A served own event is never older than the last pushed one: both read the same row. Its bytes are the stored bytes.
- No rule holds an own event back for its age, and none carries an `expiration` tag: the relay serves each row that the table holds. The census removes an expired 30166 at its next round, so its row is served for at most one census round after it expires while the census runs, and for as long as the census is stopped ([nip66.md#expiration](nip66.md#expiration)). This bound is for the `own_events` row only. A stored network copy of the same event comes from the core path of the rule above and is served as any archived event: it has no NIP-40 mark and no age rule, so it is still served after its row is gone, while it is the current version of its address.
- The NIP-11 `supported_nips` lists 66 and 85 while own events of that publication are stored.

<a id="restricted-events"></a>**The restricted kinds.** An event of the `restricted` set ([collect.md#restricted](collect.md#restricted): kinds 4, 78, 1059 and 30078) goes only to a party of it: its author, or a key in one of its `p` tags, proven by NIP-42 on that connection. The rule holds in both modes, and a token is no proof of a key. It has no configuration key.

- **A filter that names a restricted kind**, while no key is proven: the whole message gets `auth-required:` with the kinds, also when it names open kinds beside them or has another filter. `REQ` and `COUNT` get it as `CLOSED`, a `NEG-OPEN` as `NEG-ERR`. serve looks at the filter alone and reads nothing, so the answer is the same with and without such events. The client proves its key and asks again on the same connection.
- **A filter that names none** (by `ids`, `authors`, a tag, `since` and `until`, or an empty one) is answered as if no such event were stored: the same events, the same `EOSE` with the same hint, the same `COUNT` and the same set of NIP-77. An id of such an event is an id that no event has, also while `id_index` is not complete.
- **With a proven key**, the filter reads three parts that share no event: the open kinds, the restricted events that a proven key signed, and those of others that have a proven key in a `p` tag. The condition stands in the SQL of each part, and the read of a party starts at its key. So a page has no gap, and no row of a body is read for an event that the client does not get.
- **A proven key that is a party of nothing** gets an empty answer and no refusal: a refusal would say that there is something.
- **An AUTH in the middle.** A request and a subscription are read for the keys that were proven when they were sent. A subscription from before an AUTH gets no restricted event after it: the client sends its `REQ` again.
- A restricted event that is stored `lean` goes to nobody, because its bytes are not whole; when `[collect.kinds]` stores all kinds of the filter so, the answer is `unsupported:` before a key is asked for. The kinds 4 and 1059 are stored `lean` by default ([config.md#encrypted](config.md#encrypted)).
- No own event is of these kinds. A copy of an event that a key of the installation signed elsewhere, such as a kind 30078, goes to that key alone.
- <a id="restricted-cost"></a>**The cost of a read tells nothing**, here and over HTTP without a token, but for [a cursor written by hand](#arrival-cost). A read by one receiver (`#p`) or one author takes all the rows of this key in `tags`, `by_author`, `author_relay` or `author_kind`, and a read by an id takes the block of `id_index` where the id is or would be. The keys of these tables have the kind late or not at all, so the rows of the restricted kinds are a partition of their own there, which the policy closes ([data.md#restricted-partition](data.md#restricted-partition)). So the rows of the read, the estimate in a `422 query-too-broad`, the `plan` and the quota are the same whatever that person has, and the same for the id of such an event and for one that nothing has, also where the budget ends: a list of ids that is one row over the budget is refused with both, and one that just fits is answered with both. Here a filter by `ids` reads the partition 0 of `id_index` alone, for everybody and also in `private` mode; a party finds its own events under its key in `tags` and `by_author`. Measured on 26.8.73, a count as `reader_public` with 0 and with 1,000,000 hidden events of the person: 8,192 rows for a receiver and 1,024 for an author, both times; in one partition 1,007,616 and 1,000,448. What a visitor can still measure is of nobody: where a granule ends that also holds the rows of other keys, which every new event moves, and the hidden rows of all people together in a walk by time or by arrival, of which [the statistics](#without-a-token) say more. In `events` a read by key and time also depends on the least and the greatest time of such a granule ([data.md#events](data.md#events), "The index of the times"), so on the hidden rows in it. These are the rows of the kind before or after in the key, so of no person that the visitor names. They show in the estimate of a `422 query-too-broad` and in where the budget ends, and nowhere else: no answer without a token says its rows.
- <a id="arrival-cost"></a>**A cursor written by hand is the accepted exception**, over HTTP without a token, in a walk by arrival (`sort=arrived_ms`; the archive relay has none). An id in `ids` tells nothing there either, with a window of arrival or with none: the walk asks `by_arrival` only for the ids that `id_index` gave this reader ([Following new data](#arrival), "Many ids or coordinates"). But the key of `by_arrival` is (epoch number, id) with no cut by `restricted`, and a cursor is a position in it, so the rows of a walk change where its position passes a hidden row that starts a block of 1,024 rows, or that ends a part. No answer says the rows, but where the budget ends they decide whether a request is answered or refused, and at which `next` it stops. By a search over the position a visitor can find there the first 8 bytes of the id of such a row, and its epoch: 64 requests for one id. With `kinds` beside the cursor it can also find the kind, but only while the part of the row is smaller than one block, as that of a live epoch is until its merge: there the index holds the kind too. No answer shows the event, and its author and `created_at` do not move that edge (measured on 26.8.73, with a filter on each, in parts of one epoch, before and after a merge). A cut would make each insert of a live epoch into this table twice as long ([data.md#restricted-partition](data.md#restricted-partition)).

```text
t      dir  message
0.000  →    ["REQ","old",{"authors":["74b5e5ee…9742"],"kinds":[1],"until":1704067200,"limit":3}]
0.031  ←    ["EVENT","old",{"id":"5e0b…","kind":1,"created_at":1703980811,…}]
0.032  ←    ["EOSE","old",["finish"]]
0.410  →    ["COUNT","c1",{"kinds":[7],"#e":["9d2dc522…f06b"]}]
0.433  ←    ["COUNT","c1",{"count":409}]
1.020  →    ["NEG-OPEN","n1",{"kinds":[1],"since":1793491200,"until":1796083200},"6100…"]
1.044  ←    ["NEG-ERR","n1","blocked: 61228311 records, limit 1000000; narrow the filter",1000000]
2.100  →    ["EVENT",{"id":"ffe0…","kind":1,…}]
2.101  ←    ["OK","ffe0…",false,"blocked: read-only archive"]
```

```json
{
  "name": "a BigBrotr installation",
  "description": "Read-only archive of a BigBrotr installation. Events are served unchanged and verifiable.",
  "software": "https://github.com/BigBrotr/bigbrotr", "version": "0.9.0",
  "self": "d2a94b10…3f7c", "contact": "mailto:ops@example.org",
  "supported_nips": [1, 11, 42, 45, 50, 67, 77],
  "limitation": { "max_message_length": 131072, "max_subscriptions": 20, "max_subid_length": 64, "max_limit": 500,
                  "default_limit": 100, "auth_required": true, "restricted_writes": true }
}
```

Exit tests of v0.9: strfry syncs from the archive relay with NIP-77; the relay equals HTTP on 1,000 filters; a `REQ` by the identity key returns the newest 30166 and 10166, byte-equal to the pushed ones; a second installation collects from the archive relay, and its probe gives class `nip77` with no session that ends `violation` or `inconsistent` and no flag `broad filters refused` (`relay::judged_by_collect`): the relay passes the rules that collect applies to every other relay.

<a id="relay-equals-http"></a>**The relay equals HTTP.** `crates/serve/tests/data/filters-1000.jsonl` holds 1,000 lines, each one NIP-01 filter object with a `limit` of at most 500, over the read paths of [Read paths](#read-paths). For a filter, the events the relay sends up to `EOSE` equal, field by field and in order (both by `created_at` descending, then `id` ascending, [Pagination](#pagination)), the first `limit` servable items of `POST /v1/events/query` with the same filter, and with `until` = 18446744073709551615 where the filter has none (a list over HTTP ends 15 minutes after its request, the relay has no such end, [Event list](#newest)): the items whose event document (`GET /v1/events/{id}`) has a `level` other than `full`, or `marks.replaced` true, are taken out, and the next pages are read (the cursor) until `limit` items remain or the pages end, so the relay fills its `limit` with servable events as a NIP-01 relay does. The relay's `CLOSED` answers a filter that HTTP refuses (400 or 422; a 503 is asked again), with the prefix `invalid:` for 400 and `blocked:` for 422; a filter with `kinds`, each of them stored `lean` or `meta` by `[collect.kinds]`, gets `CLOSED` `unsupported:` (above), and no HTTP item of it may be at level `full`. Own events, the events whose id is a row of `own_events`, are taken out of the relay's answer: HTTP does not list them ([Own events](#archive-relay)), and the relay adds them only for a filter whose `authors` names a key of the installation, or that has `ids` and no `authors`. The events of the restricted kinds are taken out of the HTTP items: the relay gives them only to a party ([above](#restricted-events)), and refuses a filter that names one with `auth-required:`. Any other event, also a stored copy signed by a key of the installation, is compared as it is. The held-out check runs on a stack whose collect is stopped, so both reads see the same record ([EXIT v0.9](../EXIT.md#v0.9) row 3).

**The NIP-77 cap.** A `NEG-OPEN` over the cap gets `NEG-ERR` with the text `blocked: <n> records, limit <cap>; narrow the filter` and the cap as its 4th element, so a person and a program read the cap of the server from the answer. The cap is a constant ([config.md#constants](config.md#constants)).

<a id="sync-memory"></a>**The memory of the sessions.** A record takes 40 B in an open session; while a session opens, its list gives the memory back as its set takes it. Measured on 24 December 2026: 16 sessions that ask for 1,000,000 records at one moment add at most 141 MB to serve; two complete, the others are refused as below. All sessions together hold no more records than the part of serve has room for above its 128 MiB (and its graph, with a ranking): 3,355,443 at the default part, so two sessions at the cap, also when both open at one moment. A session takes at most half of all of it, so a small part of serve lowers the cap that the `NEG-ERR` names. While its list is read a session holds half of what was free when the read started; after that it holds its records. So 16 sessions with 190,000 records each fit when they open one after the other; of 16 that open at one moment four have that room, the fifth has it for 169,430 records. A walk reads the list in statements of at most 20,000 rows. A set that does not fit beside the open sessions gets `NEG-ERR` with `rate-limited: the sessions of this relay leave room for <n> records; ask later, or narrow the filter`, and no 4th element, because the cap of a session is not the reason. A part of 128 MiB or less, set by hand, has room for none. More memory for the sessions is a larger `serve` in `[resources.memory_parts]` ([config.md#shares](config.md#shares)): `"850MB"` holds 16 sessions at the cap, also at one moment, and needs a `memory` of at least `"4GB"`.

Release: v0.9.

<a id="search"></a>
## Text search (NIP-50)

NIP-50 search arrives with a ClickHouse `text` index (GA from ClickHouse 26.2, no setting; preprocessor = analyzer v1, tokenizer `splitByNonAlpha`) on the column `search_text` of `events`: the content of the kinds of `[search] kinds`, by default those that people write to be read ([config.md#search-kinds](config.md#search-kinds)). The schema file adds both with no data ([data.md#events](data.md#events)), and maintain fills them when `[search] enabled` is on ([config.md#search](config.md#search)). It serves the `search` field of `/v1/events`, the archive relay and the web search page. Until then the web box sends unrecognized input to a page that lists the accepted forms ([web.md#home](web.md#home)).

- Grammar: terms are joined by AND; `"…"` is a phrase, and so is a query word that gives more than one token (`比特币`, `e-mail`); unknown `key:value` tokens are ignored, a key being a letter with letters, digits, `_` or `-` after it, and a value that starts with `//` making a URL, which is a word; a `"` with no second one separates; a query that gives no token (empty, or only separators) is refused with `422 search-unavailable`, whose `detail` says that the query gives no token.
- Kinds: a search reads the kinds of `[search] kinds`. One with no `kinds`, or with some of them inside that set, is answered over these; one whose `kinds` are all outside it, for example a search in the reactions with the default, is refused with `422 search-unavailable`, whose `detail` names the kinds that the index holds: an empty page would say that no event has the word. `/v1/meta` gives the set as `search_kinds`.
- The index gives the rows that hold all tokens of a query. Then the core checks each phrase in SQL on the bodies of the newest of these rows: its tokens are adjacent and in order in the tokens of the event, and each run of Han, Hiragana and Katakana characters in it is a substring of the normal form of the event (`content` after the first four steps of analyzer v1). So `比特币` does not match `比特 币`. The experimental phrase search of the ClickHouse index is not used. The check costs 2 to 150 µs per event warm, by the length of the text (10 phrases, measured). A CJK word is the AND of its characters: on the 58 words of two to four characters among 100 random CJK words, the index gave 1.9 × the matches at p50 and 78 × at p90 (measured), so a page of a rare word can end short and go on at its `next`. An index of character pairs would give fewer rows but cannot find a word of one character (42 of the 100); the single characters stay.
- One declared, versioned analyzer for index and query, named in `/v1/meta` as `search_analyzer` (name and version). Analyzer v1: invalid UTF-8 is replaced (`toValidUTF8`), then Unicode NFKC normalization, then lower case, then every final sigma `ς` becomes `σ`. Then each Han, Hiragana and Katakana character is a token of its own, and so is each emoji: a character with the Unicode property `Extended_Pictographic` (Unicode 16.0). Any other token is a run of Unicode letters, marks and digits that starts with a letter or digit. Every other character separates tokens, so punctuation, emoji modifiers, the zero-width joiner and variation selectors are never tokens: `👍🏽` gives `👍`, `👨‍👩‍👧` gives `👨`, `👩`, `👧`, and `™️` gives `tm` as `™` does. The letters, marks and digits are those that the engine knows: Unicode 15.1 in ClickHouse 26.8 (measured on every code point). A letter of a later version separates, on both sides. No stemming and no stop words. CJK text has no spaces between words, so a token per character is the only split that finds a word inside a run: with one token per run, `比特币` was found in 1,182 events against 13,817 by a substring scan of the raw text (measured). Marks are part of a token: without them Hindi and Thai words are cut apart (हिन्दी gives ह, न, द). A query term goes through the same steps. A query whose analysis gives no token gets `422`. The fold of `ς` keeps a token free of its neighbours: Unicode lower case writes a final `Σ` as `ς` or `σ` by the characters around it and looks past `.` and `:`, so without the fold `ΟΔΟΣ` gives `οδος` and `ΟΔΟΣ.ΑΒ` gives `οδοσ` (measured, ClickHouse 26.8). From v1.0 a new analyzer is the next version and a full index rebuild; before v1.0 a change edits analyzer v1, and the index is built again ([README.md#no-trail](README.md#no-trail)).
- <a id="search-read"></a>Order and read. The answer is newest first, then by `id`, as every other list, so its cursor and its `read_to` are those of every list ([Event list](#res-events)). It has no ranking, no cap, and no word is refused. The read has two steps:
  - The newest keys that hold the words come from the text index, without `FINAL`, with the kinds, the authors, the tags and the dates of the filter as conditions beside it, month by month ("The slices of a search", [Read paths](#read-paths)).
  - The bodies of these keys come from `events`, the newest version of each, each by its key with its `created_at`: an event that is stored twice is there once. An id fixes its content, so the words are not tested again. `level = 'full'` drops an event that lost its content while no merge has replaced its old row, which the index still gives. A phrase is tested here, and a `relay` in `sightings`.

  With `ids` or `coordinates` the path is that of these fields, and the words are a condition on the body. Where the rows with the words in one month do not fit a request, so many events hold them that they are soon met by time: the walk takes the paths of the other fields, `by_time` with none, and tests the words on each body. So a page is short only for its budget, and then `read_to` says how far it read.

  Why two steps: `FINAL` over the rows of the index is exact only when it reads each granule that can hold a newer row of one of them, and the key starts with the kind and the author, so that is nearly the whole table. Measured (20 M events): 20.1 M rows for a word with 1,987 hits, and 0.2 M in two steps for 100 results of a word with 10,084 hits. The keys without the range of `created_at` read 15.8 M rows. Measured on 3 M synthetic events of 12 months in 12 parts: the keys of a word with 11 hits in the newest month 11,264 rows, against 1.87 M rows of `FINAL`; 101 and 8,192 keys of a word that half of the events hold 254,683 rows each, the whole month.
- Each page of a search answer carries `matching_at_most`: how many rows of the whole range of the filter match, phrases included, and never fewer than its events. It is no count: a row that a merge has not replaced yet is one more, so its name and its text say "at most" ([data.md#exact-counts](data.md#exact-counts)). For words alone the index gives it with no row read (p50 17 ms at 120.4 M events with content, measured), but only with `use_query_condition_cache = 0`: with a cached condition the engine reads the rows (measured, 26.8: 92 against 2.9 M rows of 3 M), so the core sends this setting and `bb_public` holds it. With a phrase, a date or another field, and without a token, where the row policy asks for the kind of each match ([Without a token](#without-a-token)), the rows are read, and the field is left out when they are more than the page took; it is always left out with `ids`, `coordinates` and `relay`.
- `/v1/events/count` of a search is exact, as every count ([Counts](#counts)): month by month, the keys of the rows that match, from the index, then `events FINAL` on these keys. Over the budget it is `422 query-too-broad` with `fits`.
- Index states in `/v1/meta`: `disabled`, `building`, `ready`, read from the engine by maintain at each tick ([config.md#search](config.md#search)) and from its status row by the other surfaces; in `building`, `search_progress` gives the share of the text index built, 0 to 100, from the build of maintain, and `status` prints "text index build (N %)" from `roles.maintain.text_index` ([Status](#res-status)). `disabled` is the state with `[search] enabled = false`: a request with `search` gets `422 search-unavailable` ("search is off on this installation"), the archive relay leaves NIP-50 out of its NIP-11 document, and the web page says "search off". Search runs only in `ready`. In `building` it answers `503 search-building` with `progress` and `retry_after_s` (exit 1 on the CLI), for the budget: a part without the index is read in full (a search with no index: 265 s for one term at 120.4 M events, measured). The rows on such a part stay right. ClickHouse gives wrong rows only when it skips the index: with `use_skip_indexes = 0` (measured: 2 of 20 terms right at 120.4 M events), or on the `ReplacingMergeTree` `events` with `FINAL` and `use_skip_indexes_if_final = 0` (measured on small tables, ClickHouse 26.8). So `use_skip_indexes = 1` and `use_skip_indexes_if_final = 1`, the defaults of the engine, are `CONST` in the profile `bb_public` ([The reader users](#sql-limits)), and the core sends no other value; an operator who writes SQL can change them (`readonly = 2`). In `ready` every insert builds the index of its new part, so the index never lags. A stop for memory ([config.md#search-guard](config.md#search-guard)) reads `disabled` here, with the same answers; the reason is only in [Status](#res-status).
- Substring search over content stays available in SQL (recipe 10).

Test: `search::analyzer_v1_vectors` (v0.9): the index side and the query side give the committed tokens of the vector file for `toValidUTF8`, NFKC, lower case, the fold of `ς`, the token per Han, Hiragana and Katakana character and per emoji, and the split (letters, marks and digits; punctuation, emoji modifiers, joiners and variation selectors separate). The vector file holds `ΟΔΟΣ`, `ΟΔΟΣ.ΑΒ`, `ΟΔΟΣ:ΑΒ` and `οδος`, each with the token `οδοσ`; `abc中def` (`abc`, `中`, `def`); `ｶﾀｶﾅ` (`カ`, `タ`, `カ`, `ナ`); `👍🏽` (`👍`); `👨‍👩‍👧` (`👨`, `👩`, `👧`); `❤️` (`❤`); `©` (`©`) and `™` (`tm`, NFKC); `1️⃣` (`1`). Test: `search::analyzer_v1_every_character` (v0.9): each code point of Unicode between two letters gives the same tokens on both sides; red after an upgrade of ClickHouse, it says that the classes of the engine changed and the index needs a rebuild. Test: `search::cjk_phrase` (v0.9): on a fixture, `比特币` finds `我爱比特币` and not `比特 币` or `比特，币`. Test: `search::kinds_text`, `kinds_all`, `kinds_list` (v0.9): the answers are those of a scan of the contents of these kinds; `search::index_is_used`: the plan of the statement that a search sends names the index and leaves no granule of a word that no event holds; `search::kind_outside_is_refused`. Test: `search::newest_first` (v0.9): the pages equal a scan of the contents, also with kinds, an author, dates and a phrase. Test: `search::reads_from_the_index` (v0.9): a word that few events hold reads a small part of a table of many parts and months (`system.query_log`). Test: `search::common_word_answers` (v0.9): a word that most events hold gives a full page, also where a month of it does not fit the budget. Test: `search::lowered_event` (v0.9): an event at `lean` whose old row is still there is in no answer, and one that is stored twice is there once. Test: `search::short_page_says_how_far` (v0.9): the pages under a small budget say how far they read and give every match once.

Measured (text-index study, 120.4 M events with content, ClickHouse 26.8; part 1 with the first analyzer, part 2 with the final analyzer v1; the index was over the content of every kind): the index takes 17.44 GB, 1.04 × the compressed `content` column (the first analyzer: 17.35 GB; one token per CJK character adds 21 MB, 0.12%; one token per emoji 59 MB more, 0.34%); the build takes 333 s on 12 cores when all 79 parts build at once (server memory +7.6 GB) and 83 s for the largest partition alone (10.9 M rows in one part, +0.38 GB); merges with the index peak at 1.76 GB against 0.31 GB without (background merges of the 20 M insert test), and one merge of a 10.9 M-row partition at 885 MB against 65 MB; bulk insert speed falls by 58% (515 k to 214 k rows/s at 20 M; the CJK and emoji tokens change it by less than the ±15% spread of the runs); one-term searches answered 29 of 32 terms within 30 s, against 0 of 32 with `tokenbf_v1(16384, 7)`; 0 differences against a full scan on 191 random terms, and on 100 random CJK words against a substring scan of the normal form; a rare term 60 ms cold, 28 ms warm; the searches of part 1 with at most 10,000 hits take the same time with the final analyzer (p50 193 against 186 ms cold, 116 against 112 ms warm, 18 searches); `比特币` finds 13,818 events, the same as a substring scan of the normal form (1,182 with one token per CJK run) from 15,359 rows of the index in 3.3 s cold; an emoji is counted from the index in 79 ms cold (`🤙`, 9,749,434 events, the same as a substring scan), and a search for `🦩` (5,949 events) takes 1.0 s cold, `🪭` (495) 0.25 s; a substring scan (`nsec1`) 19.4 s cold with 4 threads, which the text index does not serve. At 10 G events the index takes about 1.04 TB and the build about 5.5 h (estimate, linear: 333 s × 10 G / 166.8 M events).

Memory. The index needs memory in each insert, merge and build that writes it, and the need grows with the text of the part: about 0.65 GB up to 48 GB of text in one part, and 2.14 GB for one month of 238 GB of text (estimate, from a study on copied test text on a study engine, not on the product). The table setting `text_index_max_memory_usage_before_flush` is 256 MiB ([data.md#events](data.md#events)): with the default of 1 GiB each merge with the index held about 1.6 GB, even a merge of 1.3 M rows (measured). The build of one part of 434.4 M rows took 2.8 to 3.6 h on one core (measured on the study engine); a larger part builds more slowly per row than the 10.9 M rows above. maintain builds one partition at a time ([config.md#search](config.md#search)). The cost per installation, what `init` and `config check` print, and what happens when the index does not fit (it stops by itself, collection goes on) are in [config.md#search-cost](config.md#search-cost) and [config.md#search-guard](config.md#search-guard).

Release: v0.9.

<a id="releases"></a>
## What arrives when

| Release | API, documents and SQL |
|---|---|
| v0.2 | `bigbrotr.status/1` on the CLI |
| v0.3 | read-only SQL (`reader`, base `bb.*` views, recipes, `bigbrotr sql`); the documents `event`, `sightings`, `relays`, `relay`, `sessions`, `checks` (the `open` and `read` checks) on the CLI, with the four presence words, the five reasons of `unknown` and the author's write relays; the input forms hex, NIP-19 (`naddr` included) and coordinates; `status` with verdict, setup gaps and alerts |
| v0.4 | the query core with budgets, cursors and `sort=arrived_ms` from an instant; one time grammar; `event_relays`; the names of the vocabulary on every document and view ([#names](#names)); `cut-not-kept`; `sql --dry-run`; `bb.help`; an export folder as a dataset, with `--public`, `README.md` and `stats/`; the documents `events`, `count`, `author`, `coverage` and the statistics questions of the first set (all but `delay`) with their cut, `as_of` and denominators; the statistics and current-state views; the page "question → view"; deletion, vanish and expiry marks; export files; the MCP documentation page; on the CLI and in the query core: the statistics index and `stats summary`, the kind registry, authors per kind, NIP and family (`author-volume`), `by` on the events question, `with=relays`, `--format csv`, `compare`, `retry_after_s` and `fits` in a problem |
| v0.5 | `absent` from transitions, `gone` with its removal causes; removals by cause with their denominator and `sort=unexplained_share`; `stats delay` and the arrival delay of copies in `stats relay`; every check in the `checks` document; every census field, with `health_days` and the place and AS of `latency.vantage` in the relay document |
| v0.6 | the HTTP API for every document, the index `GET /v1`, `GET /v1/stats` with its summary, `GET /v1/kinds` and `GET /v1/resolve`, `links.self` in every document, `relay=` on the relay list, `/docs/methods`, OpenAPI with a `title` and a `description` on every field, ETags, `vary` and the cache rules, `HEAD`, compression, the statuses of the problems, the access modes `private` and `public`, tokens with the scopes `read` and `ops`, other origins in `public` mode, `format=csv`, `compare`, `with=relays`, the signed cookie, `reader_public`, the queues and the global anonymous cap, the `proxy` profile |
| v0.7 | the checks of the forms of `/v1`, the `--json` documents, the `bb.*` views and the export format; the forms are settled at the tag `0.1.0` and freeze at v1.0 |
| v0.8 | `/v1/stats/arrival-spread`, `spot-checks`, `deletion-compliance`, `no-holder-left`, `selective-absence` and their documents ([statistics.md#v08](statistics.md#v08)) |
| v0.9 | archive relay, NIP-50 search with analyzer v1, with `matching_at_most`, `search_kinds` and `search_progress`; the relay conformance test |
| v0.10 | `/v1/stats/relay-reach`, `/v1/stats/zaps`, `/v1/rank`, `/v1/rank?from=`, `rank`, `counts` and `follows_change` in the author document and `reach` in the relay statistics, `reach` and `sort=reachable_share` in the relay list ([statistics.md#v010](statistics.md#v010)); the NIP-85 assertions as own events ([nip85.md](nip85.md)) |

Release: v0.2 to v0.10, as in the table.
