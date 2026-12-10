<a id="web"></a>
# Web interface

The web interface is a set of pages that the `serve` role renders on the same port as the HTTP API: status, relays, events with their provenance, coverage, authors, statistics, configuration. This file specifies what each page shows, which query feeds it, how it behaves when data is missing, and when it arrives. The visual design (tokens, components, layout) is in `design/system/`. The API is in [api.md](api.md); access modes in [api.md](api.md#access); threats in [security.md](security.md).

<a id="technology"></a>
## Technology

| Topic | Rule |
|---|---|
| Where | Inside the binary, in the `serve` role. Same port, same version, same access rules as the API. No extra Compose service. |
| HTML | Rendered by the server in Rust with compiled templates (`askama`). Templates auto-escape every value. |
| Charts | SVG drawn by the server. Every chart has a table with the same numbers on the same page. |
| CSS | One file, built from `design/system/` tokens and embedded in the binary. |
| JavaScript | One embedded file of about 20 lines: it refreshes the status page every 10 s. Every page is complete and correct without it. |
| URLs | Every state is a URL: filters, sort, page, tab. A page can be bookmarked, shared and copied into a script (the parameters equal those of the API). |
| Third parties | None. No CDN, no web font, no remote image, no analytics. The page never sends a request to another host. |
| Toolchain | No Node. One language, one test harness on real engines. |
| Accessibility | Target WCAG 2.2 AA: contrast, keyboard use, labels, words next to every colour. A check on the demo snapshot runs at each release. |
| Size | About 3,500 lines of Rust and templates in total (estimate). |

Why server HTML: the interface can never be a different version than the API, it works through a slow SSH tunnel and in a terminal browser, and the static demo is a copy of files. The original Rust plan wrote 3,912 lines of Svelte and TypeScript before it connected to one relay (measured).

Release: v0.3.

Decides: C-WEB-1, C-WEB-2, C-OUT-2, R-52 (escaped output, see [security.md](security.md#output)).

<a id="data-source"></a>
## Where the pages read

- Every page reads through the query core, like the API. The interface has no queries of its own. Each page ends with links to the equivalent `/v1/…` resource and, where it helps, the SQL view and the CLI command.
- The role status (lag, permits, governor, disk) is not in ClickHouse. Each role writes one status row (versioned JSON) to PostgreSQL at each governor tick, every 10 s; `serve` reads it. So the status page works when ClickHouse is down.
- Rule: a page ships only after a CLI command with `--json` shows the same data. The CLI and the page read the same core function.
- The header of every page shows the version, the configuration hash and "data as of" (`as_of_ms`).

Release: v0.3.

Decides: C-WEB-3, C-OUT-3 (the CLI-first rule), C-SYS-16.

<a id="access"></a>
## Read-only, and the operator view

- The interface never changes state. It has no form that writes, no configuration editor, no user management. Actions (add or block a relay, backup, prune) go through the CLI ([cli.md](cli.md)). The only POST routes are `/login` and `/logout`.
- The operator view is the status page, the configuration page, jobs and alerts. It follows the access mode ([api.md](api.md#access)): open on loopback, behind a token in `token` and `public` mode.
- In `public` mode an anonymous visitor sees the public pages: home (as "About this instance"), relays, relay pages, events, event list, authors, coverage, statistics, search. Status and configuration need a token. The navigation hides what the visitor cannot open.
- Login: the browser sends a token once on `/login` and gets a session cookie ([api.md](api.md#access)). A link "operator login" is in the footer.

Why read-only: a panel that writes is a second product, with strong login, permissions and a second path that changes state. The file plus the CLI is one path that can be versioned and reviewed.

Release: v0.3; public pages v0.4.

Decides: R-41, C-WEB-13, C-WEB-14, R-54.

<a id="pages"></a>
## Map of the pages

| Route | Shows | Reads | Release |
|---|---|---|---|
| `/` | home: the status page for the operator; "About this instance" for an anonymous visitor in `public` mode | `/v1/status` or `/v1/meta` | v0.3 |
| `/status` | operator status | `/v1/status` | v0.3 |
| `/relays` | relay list with filters | `/v1/relays`, `/v1/relays/counts` | v0.3; health v0.4 |
| `/relays/{scheme}/{host}[/path]` | one relay | `/v1/relays/…`, `…/sessions`, `…/checks`, `…/docs` | v0.3; checks v0.4 |
| `/events/{id}` | one event with its provenance | `/v1/events/{id}`, `…/sightings` | v0.3 |
| `/coverage` | history coverage of the collected relays | `/v1/coverage` | v0.3 |
| `/events?…` | event list by filter | `/v1/events` | v0.4 |
| `/authors/{pubkey}` | one author | `/v1/authors/{pubkey}`, `/v1/events?authors=` | v0.4 |
| `/stats` | statistics pages | `/v1/stats/*` | v0.4; more at v0.6 |
| `/map` | relays by country and network | `/v1/relays/counts?by=country`, `?by=network` | v0.4 |
| `/config` | configuration, read-only (operator) | `/v1/config` | v0.3 |
| `/about` | this installation: version, access mode, provenance, levels, surfaces, statistics state | `/v1/meta` | v0.3 |
| `/search` | NIP-50 search | `/v1/events?search=` | v0.7 |
| graph pages | follow graph, ranking | designed in the v0.8 plan | v0.8 |

Release: as in the table.

Decides: C-OUT-3 (v0.3 pages: status, relay list, relay page, event page, coverage; v0.4: health, checks, map, public access), C-WEB-4 (replaced by C-OUT-3).

<a id="home"></a>
### Home and first start

The home page is the status page. In the first minutes of a new installation it is a list of checks, not a dashboard of zeros. The same text comes out of `bigbrotr status`.

```text
http://localhost:7070/
Welcome. Collection has started.                         started 26 s ago · refreshes every 10 s
No events stored yet. Live subscriptions are open; the first events usually arrive within seconds
and become queryable about 2 to 4 s after they arrive (one write epoch plus indexing).
 ✓ ClickHouse reachable · migrations 0001–0006 applied · user reader exists
 ✓ PostgreSQL reachable · migrations 0001–0004 applied · relay registry has 3 relays (from [collect] relays)
 ✓ collect running since 10:41:04Z · memory share 1.64 GB of 8 GB
 ◐ Connecting · 2 of 3 relays connected · wss://relay.primal.net: TLS handshake, attempt 2
 ◐ History queued for 3 relays · window from since = "2025-01-01" · starts when live is stable (about 1 min)
 ○ census not running · your relay list is fixed, so nothing to discover. Enable the census profile to check relay health.
 ✓ Provenance on (provenance = "all"): each event will show which relays had it and when.
What you asked for: relays 3 listed · kinds 0, 1, 3, 10002 full · 7 lean · rest skip · since 2025-01-01 · memory 8 GB
From a terminal: bigbrotr status --watch · bigbrotr relay add wss://nostr.wine · bigbrotr config check
JSON: /v1/status          No fake zeros: a count that is not known yet shows "—".
```

A navigation item whose data does not exist yet (Authors before the first stored profile) is shown disabled with the reason in its title.

Release: v0.3.

Decides: C-WEB-5.

<a id="status"></a>
### Status (operator)

The operator screen. At the top the numbers that matter, then the lag per stage, the governor, memory and disk, the roles, the alerts. Every threshold shown is the one in [flow.md](flow.md); the page reads it, it does not restate it.

| Block | Content | Source |
|---|---|---|
| Summary | roles running, alerts, relays live, new events per s, copies per s, receive → queryable p95, events and sightings stored | status rows; `bb.*` exact views for the stored counts, cached per minute |
| Lag per stage | socket → admitted; admitted → epoch closed; epoch → chain acknowledged; acknowledged → derived; total receive → queryable; with the alert rule | status row of `collect` |
| Chain | chain time per epoch, repeated bodies, dedupe map hit rate, read pauses in the last 10 min | status row of `collect` |
| Collect | live sockets, history sockets (NIP-77, paged REQ), history download rate, ids waiting for a body, open sessions and those ended in the last hour by status, oldest open history window, hot partitions | status row of `collect` |
| Governor | history credit and its trend; each input with its two thresholds (halve, zero) | status row of `collect` |
| Memory | budget and the share of each service; the reading is cgroup `memory.current`, not RSS; `oom_kill` since start | status rows |
| Disk | used and free on the ClickHouse volume; the three guards (history stops, live stops, inserts refused); growth over 7 days; days until the history guard (estimate) | status row, ClickHouse system tables |
| Census | round, relays checked, health counts, candidates waiting, NIP-66 publishing state, local outage guard (canary relays) | status row of `census` |
| Maintain | backup (last, increment size, next), scrub cycle, derived rebuilds (insert days marked), statistics complete to, clock offset | status row of `maintain` |
| Alerts | each alert with its rule, the current value and its state; resolved in the last 24 h | [flow.md](flow.md#alerts) alert list |

How it reads: if receive → queryable grows, the stage at fault is the one that grows. The admitted → epoch segment is always about the epoch (2 s). The history credit is the only knob the system turns by itself.

The page refreshes by polling every 10 s with the embedded script, which replaces the content. The rate equals the governor tick: a faster refresh shows no new data. Without JavaScript the page stays valid and the user reloads by hand.

Release: v0.3; census block v0.4.

Decides: C-WEB-6.

<a id="relay-list"></a>
### Relay list

Two sets: the relays the installation collects from, and the relays it knows (discovered, validated, not collected). The `scope` filter separates them; the default is `collected`, with the count of `known` next to it and one click to switch. The filters are URL parameters, the same as `GET /v1/relays`.

```text
http://localhost:7070/relays?scope=collected&state=active&network=clearnet,tor&nip=77&sort=events_30d
Relays  1,482 collected · 21,604 known                                   checks every 5 min
scope collected|known · state active|dormant|alias|blocked · network clearnet|tor|i2p|loki
health up|flaky|down|unknown · supports NIP-77|NIP-42|NIP-50|NIP-45 · requires auth|payment      411 match · Export CSV
relay                     health  RTT open  software    NIPs            events 30 d  only here  coverage       last check
wss://relay.damus.io      up      88 ms     strfry 1.0  11 42 45 50 77  31.4 M       0.4%       since 2021-01  2 min
wss://relay.nostr.band    flaky   612 ms    strfry 0.9  11 45 50 77     18.6 M       0.2%       history 41%    3 min · timeout 10:35Z
ws://b4voatfe…ct52c63.onion up    1.9 s     strfry 1.0  11 77           0.41 M       7.2%       since 2024-06  4 min
wss://nostr.oxtr.dev      down    —         strfry 1.0  11 77           0.38 M       0.0%       interrupted    5 min · dns, 4th round in a row
1–4 of 411 · sorted by events 30 d, then URL                                                    Next page →
JSON: /v1/relays?scope=collected&state=active&network=clearnet,tor&nip=77&sort=events_30d
```

- "only here": share of the relay's events of the last complete month seen on no other collected relay (`exclusive`). Only provenance can give it: it says how much a relay cannot be replaced.
- "coverage": a summary of the history sessions of the relay, not of the presence of events.
- State words are `active`, `dormant`, `alias`, `blocked`; health words `up`, `flaky`, `down`, `unknown` ([census.md](census.md#life-cycle)). Candidates are not in the list.
- The interface does not compute health; it reads the word that the census wrote ([census.md](census.md)). API, CLI, SQL and web show the same word for the same relay at the same moment. Latency never enters the word. Health `unknown` is grey, never red. The rule is in the column's title and in the documentation.
- One rule is added at read time, in the query core, so every surface applies it the same way: when the relay's last census round is older than 3 round intervals (the census stopped or fell behind), the health reads `unknown`, with the time of the last round. A stale `up` never shows as current.
- Before v0.4 (no census checks) the health, RTT, software and NIP columns show "—" with "census not running".
- "Export CSV" returns the same page as `text/csv` (`format=csv`). The totals in the title ("1,482 collected · 21,604 known") come from `/v1/relays/counts`; the "coverage" column from the `history` field of each item, the "last check" reason from `last_check_reason` ([api.md#res-relays](api.md#res-relays)).

Release: v0.3; health and check columns v0.4.

Decides: C-WEB-7, C-WEB-8.

<a id="relay"></a>
### Relay page

Three questions about a relay: is it healthy (checks over time), what do I have from it (events seen, how many only there), how much do I know of it (history coverage, window by window). A relay without history sessions is "not asked", not "empty".

| Block | Content | Reads | Release |
|---|---|---|---|
| Header | URL, state, health, network, collected or not, aliases, known since, discovery source | `/v1/relays/…`: `state`, `health`, `aliases`, `discovered` | v0.3 |
| Numbers | RTT open (median 24 h), open success in 7 d as counts (attempted, ok, unknown left out; `open_success`), events seen here in 30 d, share seen only here in the last complete month, history covered | `/v1/relays/…`: `latest`, `open_success`, `collection` | v0.3 (collection); v0.4 (checks) |
| Health, 30 days | RTT open and read, daily median; a strip of rounds ok, failed and unknown per day; days with no checks grey ("census stopped: unknown") | `…/checks` | v0.4 |
| Latest checks | one row per check type with status, reason and detail; host-level checks marked "shared by the host"; the write probe as three facts (retained, accepted, stored) or "write probe off" | `…/checks` | v0.4 |
| NIP-11 document | the current document as escaped text, the time fetched, a diff against the previous version | `…/docs` | v0.4 |
| Events seen, 30 days | events seen on this relay per `created_at` day (`relay_day`); the share seen only here in the last complete month (`exclusive`) | `/v1/relays/…`: `collection.days`, `collection.only_here` | v0.3 |
| History coverage | one band per method (`req`, `neg`) on the `created_at` axis, coloured by session result; the gaps left empty with the legend "never asked = unknown, not empty"; the percentage next to the band | `…/sessions` | v0.3 |
| Sessions by status, 7 days | a table method × status with the meaning of each status | `…/sessions` | v0.3 |

The page of an alias address shows "alias of <relay>" with the link and the date of the test, and nothing else.

Release: v0.3; checks and NIP-11 blocks v0.4.

Decides: C-WEB-9.

<a id="event"></a>
### Event page

The page that no other Nostr tool gives: one event, the relays that had it, when each one first had it, with which proof, and if a relay stopped serving it.

```text
http://localhost:7070/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b
Event · kind 1 (text note)   id recomputed ✓  signature ✓  level: full   note1n5ku2g4lx5m8…p4sp9yzg7
27 relays had it (live 10 · req 15 · neg 2) · 0.41 s first live sighting after created_at
1 relay stopped serving it · replies 14 · reposts 3 · zaps 2
Content (plain text · links not followed)
  mara · npub1wj67tmnqhygm8…q7gemf6 · mara@example.org (NIP-05 not checked)
  Ran the relay overlap numbers again on last month. …
  created_at 1795874591 · 2026-11-28 14:03:11Z · tags: t ×2
Signed event (exactly as received) · copy
Provenance timeline: x = time after created_at, log scale · live sightings
Sightings · 27 rows · first seen per relay and method
coverage over 1,482 collected relays: seen 27 · not seen in a covered window 1,203 · unknown 252 · list the 1,203 with their sessions
relay                     method  first seen                 after created_at  later                  session
wss://relay.damus.io      live    2026-11-28 14:03:11.412Z   0.41 s            —                      #81,204,331
wss://relay.snort.social  live    2026-11-28 14:03:11.902Z   0.90 s            gone 2026-12-02 15:10Z #81,203,990
wss://relay.nostr.bg      req     2026-11-28 17:15:02.118Z   found by history  —                      #81,266,012
wss://nostr.oxtr.dev      neg     2026-11-30 18:01:44.530Z   found by history  —                      #81,402,118
JSON: /v1/events/9d2d…f06b · /v1/events/9d2d…f06b/sightings   SQL: bb.sightings_of(id = '9d2d…')
```

- The timeline has a logarithmic x axis of time after `created_at`, with ticks at 1 s, 1 min, 1 h, 1 d. It shows only `live` sightings: their time is propagation. `req` and `neg` sightings are in the table as "found by history" with their first-seen time, never as a delay.
- The coverage line splits the collected relays into three states ([api.md](api.md#res-sightings)). The link opens the list of the second group, each with the session that is the proof. The page never says that a relay lacks the event only because it is missing from the list.
- "replies · reposts · zaps" are the exact counts of `references` in `/v1/events/{id}` ([api.md#res-event](api.md#res-event)), through `tags` (`#e`); they need the citing events' tags in the store.
- Content is plain escaped text. Links are visible as text and not followed. No remote images or avatars: the avatar is generated from the pubkey. Content over 4 KB is cut, with "show all" as a separate URL. NIP-05 is shown as written and never fetched.
- The signed event block shows the event exactly as stored, as escaped JSON text, with a copy link. For `lean` and `meta` it says which fields were not kept.
- In `public` mode an event marked deleted or expired shows its metadata and the mark, without content, tags or signature.
- The author line shows the npub; the name and NIP-05 next to it come from `/v1/authors/{pubkey}` and appear from v0.4.

Release: v0.3; replies, reposts and zaps counts v0.3; deletion marks v0.4.

Decides: C-WEB-10, C-WEB-11, C-PRD-11.

<a id="coverage"></a>
### Coverage

For the collected relays: what part of the history each relay was asked for, by method, and with which result. One row per relay with a small coverage band on the `created_at` axis, the share covered by an `ok` session, the interrupted and refused windows, and the queue position of the next window. Filters: network, state, method, status. It answers "how much of the past do I really have, and where are the holes". It reads `GET /v1/coverage` with `by=relay` ([api.md#res-coverage](api.md#res-coverage)); a month table at the top reads `by=month`, the same data as `bigbrotr coverage`.

Release: v0.3.

Decides: C-OUT-3 (page list).

<a id="events"></a>
### Event list

A form with the NIP-01 filter fields (ids, authors, kinds, tags, since, until, relay), a table of events, a "next page" link with the cursor, and the count with its basis. The URL carries the filter in the API's encoding. A filter over the budget shows the `422` text with the fields to add, as a list of links that add them.

Release: v0.4.

Decides: C-OUT-3 (page list).

<a id="author"></a>
### Author page

For one pubkey: the current profile, what it published and where.

| Block | Content | Reads |
|---|---|---|
| Header | name, npub, about, NIP-05 as written (not checked), the date of the profile version and the number of stored versions | `/v1/authors/{pubkey}`: `profile` (`current`) |
| Numbers | events stored, first and last `created_at`, kinds, follows | `events`, `kinds`, `follows` (`author_kind`, `follows`) |
| Events by kind | kind, name, events, storage level of the kind | `kinds` (`author_kind`) |
| Outbox check | each relay of the current kind 10002 with its marker and the share of the author's events found there in 90 days; "unknown" when the relay is not collected; the relays not declared that hold 90% or more of the author's events | `relay_list`, `found_on` (`relay_list`, `author_relay`) |
| Activity | events per month by `created_at` | `months` (`by_author`) |
| Latest events | a page of the author's events | `/v1/events?authors=` (`by_author`) |

A kind stored `lean` says "counts are exact, content is not kept".

Release: v0.4.

Decides: C-WEB-12 (the timeline reads the lookup table `by_author`).

<a id="stats"></a>
### Statistics

Charts with their tables for each statistics table that has a question in the catalog: events per day and kind, replication per month and kind, exclusive events per relay, kinds per relay and month, daily and monthly active authors. Each chart says "complete to <insert day>". Propagation and availability pages arrive at v0.6 with their tables ([statistics.md](statistics.md)).

Release: v0.4; v0.6.

Decides: C-OUT-3 (page list).

<a id="map"></a>
### Map

Relays by country and by network, from the `geo` check, read through `GET /v1/relays/counts` with `by=country` and `by=network` ([api.md#res-relays](api.md#res-relays)). The page is a table and an SVG chart; a map drawing is a visual design choice made in `design/system/`. Without a geo database given by the user the page says "location not measured: no geo database in [census]" and shows only the network split.

Release: v0.4.

Decides: C-OUT-3 (page list).

<a id="config"></a>
### Configuration (operator)

The configuration in force and the values the binary derived from it at start (memory shares, socket reserve, permit pool, disk guards, kinds stored, history start). The page does not change anything. Secrets come from secret files and are never shown. Each role's loaded hash is listed; a role that runs an older hash is marked "restart needed". At the bottom, how to change it: edit the file, `bigbrotr config check`, restart the role ([config.md](config.md)).

Release: v0.3.

Decides: C-OUT-3 (page list).

<a id="about"></a>
### About this instance

Renders `/v1/meta`: version, access mode, provenance periods, storage levels per kind, surfaces enabled, census and geo on or off, text index state, statistics complete to, request budget, the links to the API reference and the documentation. It is the home page for an anonymous visitor in `public` mode.

Release: v0.3.

Decides: C-OUT-3 (page list).

<a id="search"></a>
### Search

A search box with the grammar of [api.md](api.md#search), a page of results ordered as the API orders them, and the index state. A query over the budget shows the `422` text.

Release: v0.7.

Decides: C-OUT-3 (page list).

<a id="states"></a>
## When data is missing

One rule: unknown is not zero. Each block knows why it has no number and says three things: what is missing, why, what to do.

| Case | How the page knows | What it shows | What it never shows |
|---|---|---|---|
| Empty installation | no events yet | the list of checks of the home page | a dashboard of zeros |
| Provenance off for the period | provenance periods in `/v1/meta` (also in the export manifest) | "Which relays had it: not recorded in this install"; turning it on records sightings from then on | "0 relays" or "1 relay" |
| Kind stored `lean` or `meta` | `level` on the row | the stored fields, "content not kept for kind 7", "this event cannot be served as a valid Nostr event" | an empty content as if it were real |
| Lookup table rebuilt for an insert day | `503 index-incomplete` | "Not found yet, index incomplete for insert day D (73%). The event may be stored." | "not found" |
| Census off | no census status row | "health unknown · no checks", grey | `down` in red |
| ClickHouse down | `503 store-unavailable` | the last known value with its time; role status still from PostgreSQL | numbers at zero |
| Window never asked | no `ok` session covers it | "unknown, not zero: no history session has covered this window yet (queue position N)" | empty bars as absence |
| Statistics behind | `complete_to` older than yesterday | the chart with "complete to D" and the lag | a recent drop that is only missing data |
| Stale role | heartbeat older than 3 ticks | the role as "no sign of life since T" | the last values as current |
| Deleted or expired, `public` mode | marks | metadata and the mark | content, tags, signature |

```text
/events/c49f…40d5   Level: lean
Content not kept for kind 7 ("7" = "lean"). Signature was checked at admission on the full event.
Kept: id, pubkey, kind, created_at, tags, sig, content length 2 B. This event cannot be served back as a valid Nostr event.

/relays/wss/relay.nostr.bg   Events before 2024
Unknown, not zero. No history session has covered 2020-01 → 2023-12 on this relay yet (queued, position 212 of 1,388).
0 sightings in that range means "not asked", not "absent".
```

Release: v0.3; rows that need v0.4 data from v0.4.

Decides: R-15 (provenance off reads "not recorded"), R-09 (counts are exact: no "estimated" count state).

<a id="conventions"></a>
## Conventions

| What | On the page | In the API and SQL |
|---|---|---|
| Absolute time | `2026-11-28 14:03:11Z`, UTC; local time in the title | `created_at` in seconds, `*_ms` in milliseconds |
| Relative time | `2 min`, `3 h 12 min`, `6 d 0 h` | never: only absolute |
| Large numbers | `24.2 M`, `1.28 G`; the exact value in the title | exact integer |
| Estimates | marked `est` (only true estimates, such as days until a disk guard) | — |
| Bytes | GB = 10^9, GiB = 2^30, as in the configuration | integer bytes |
| Ids | short hex `9d2d…f06b`, copy gives the full id; npub for authors | full lowercase hex |
| State | a word next to every colour; colour alone never carries a state | the same word |
| The word | "sighting", "first seen"; panel titles explain it ("which relays had it") | `sightings`, `first_seen_ms` |

Release: v0.3.

Decides: C-WEB-15, C-WEB-16.

<a id="demo"></a>
## Demo snapshot

The project runs no live instance. At each release from v0.4, a static snapshot of the aggregate pages (status, relay list, relay pages, coverage, statistics) of the staging instance goes to `/demo/` on the project site, with one example event signed by a project test key. Every page says "snapshot of <date>, not live". Pages use relative links and work without JavaScript, so the snapshot is a copy of files.

Release: v0.4.

Decides: C-OUT-7.

<a id="releases"></a>
## What arrives when

| Release | Pages |
|---|---|
| v0.3 | layout and CSS, home and first start, status, relay list, relay page (collection and coverage), event page with provenance, coverage, configuration, about; token login |
| v0.4 | health and checks on relay list and relay page, NIP-11 documents, event list, author page, statistics, map, deletion marks, `public` mode pages; demo snapshot |
| v0.6 | propagation and availability pages |
| v0.7 | search |
| v0.8 | graph and ranking pages |

| Part | Lines (estimate) |
|---|---|
| Layout, CSS, base template, generated avatar | 600 |
| Status page and first start | 400 |
| Relay list, relay page, event page, coverage | 700 |
| SVG charts (lines, bars, bands, timeline) with table twins | 800 |
| Author, event list, statistics, map, search | 900 |
| Login with token, cookie | 150 |

Out of the interface by choice: configuration editing, user management, admin actions, user-configurable charts (SQL and any BI tool connected as `reader` cover them).

Release: v0.3 to v0.8, as in the table.

Decides: C-OUT-3, R-41.
