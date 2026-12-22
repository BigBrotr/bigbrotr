<a id="web"></a>
# Web interface

The web interface is a set of pages that the `serve` role renders on the same port as the HTTP API: a home with one search box and an overview of the network as this installation sees it, relays, events with their provenance, coverage, authors, statistics, and the operator's status and configuration. This file specifies what each page shows, which query feeds it, how it behaves when data is missing, and when it arrives. The visual design (tokens, components, layout) is in `design/study/system/`. The API is in [api.md](api.md); access modes in [api.md](api.md#access); threats in [security.md](security.md).

Every page arrives at v0.6, together with the HTTP API and `public` mode. Before v0.6 an installation is read with the CLI and SQL ([api.md#surfaces](api.md#surfaces)).

Release: v0.6; search v0.9; analytics pages v0.8; graph pages v0.10.

<a id="technology"></a>
## Technology

| Topic | Rule |
|---|---|
| Where | Inside the binary, in the `serve` role. Same port, same version, same access rules as the API. No extra Compose service. |
| HTML | Rendered by the server in Rust with compiled templates (`askama`). Templates auto-escape every value. |
| Charts | SVG drawn by the server. Every chart has a table with the same numbers on the same page. |
| CSS | One file, built from `design/study/system/` tokens and embedded in the binary. |
| JavaScript | One embedded file of about 20 lines: it refreshes the status page every 10 s. Every page is complete and correct without it. |
| Copy | A value meant to be copied (the cite line, the signed event, a full id) is selected whole by one click, with CSS `user-select: all`; no script and no copy button. |
| URLs | Every state is a URL: filters, sort, page, tab. A page can be bookmarked, shared and copied into a script (the parameters equal those of the API). |
| Third parties | None. No CDN, no web font, no remote image, no analytics. The page never sends a request to another host. |
| Toolchain | No Node. One language, one test harness on real engines. |
| Accessibility | Target WCAG 2.2 AA: contrast, keyboard use, labels, words next to every colour. `axe-core` checks the demo snapshot at each release ([#demo](#demo)). |
| Size | About 3,700 lines of Rust and templates in total (estimate, [What arrives when](#releases)). |

Why server HTML: the interface can never be a different version than the API, it works through a slow SSH tunnel and in a terminal browser, and the static demo is a copy of files.

Release: v0.6.

<a id="data-source"></a>
## Where the pages read

- Every page reads through the query core, like the API. The interface has no queries of its own. Each page ends with links to the equivalent `/v1/…` resource and, where it helps, the SQL view and the CLI command.
- The role status (lag, permits, governor, disk, alerts) is not in ClickHouse. Each role writes one status row (versioned JSON) to PostgreSQL at each governor tick, every 10 s, and `maintain` writes the alert state; `serve` reads them. So the status page works when ClickHouse is down.
- Rule: a page shows only data that a CLI command with `--json` also shows. The CLI and the page read the same core function and the same document ([api.md#documents](api.md#documents)), with its one exception: `config_hash` and `config_applied` of `bigbrotr.status/1` are `null` for the page, because serve does not see the file on disk; the header and the configuration page show the roles that are not applied from `/v1/config` ([api.md#res-status](api.md#res-status)). A page whose document has no CLI twin (`/v1/meta`, `/v1/config`, `/v1/relays/counts`, `…/-/docs`, [api.md#documents](api.md#documents)) links its JSON only.
- The header of every page shows the version, the configuration hash that `serve` loaded and "data as of" (`as_of_ms`). Before the first acknowledged epoch it says `no data yet` in place of "data as of". For a token holder, when a running role is not applied (`applied` per role of `/v1/config`: against the newest `config_run` row, [api.md#res-status](api.md#res-status)), the header names that role and its hash: `census runs 3c1f9a02`.
- A command that a page prints is written `bigbrotr <command>`, the form of every surface ([cli.md#grammar](cli.md#grammar)).

Release: v0.6.

<a id="access"></a>
## Read-only, and the operator view

- The interface never changes state. It has no form that writes, no configuration editor, no user management. Actions (add or block a relay, backup, prune) go through the CLI ([cli.md](cli.md)). The only POST routes are `/login` and `/logout`.
- The operator view is the status page, the configuration page, jobs and alerts. It needs a token in both access modes ([api.md#access](api.md#access)).
- In `private` mode (the default) every page needs a token. In `public` mode an anonymous visitor sees the public pages. One rule: a page is public exactly when the API route of its document is public ([api.md#access](api.md#access)); `/go` and `/login` follow the home, which reads no document of its own. So the public pages are home, relays, relay pages, events, event list, authors, coverage, statistics, map, search and about; `/rank` is not public, because `/v1/rank` is not. The navigation hides what the visitor cannot open.
- The navigation bar holds the mark (a link to the home), the places Relays, Events, Coverage, Statistics, Rank (from v0.10, after Statistics), Map, then Status and Config for a token holder, and the universal box. It has no Authors place: there is no list of all authors, and an author page is reached by its key through the box. Search has no place: the box sends free text to it (v0.9). In `private` mode the bar of a visitor with no session holds the mark alone, the header says `private mode`, and the footer link "operator login" leads to `/login`.
- Login: `bigbrotr open` prints a link `http://127.0.0.1:7070/login?token=…`; the browser opens it once, gets a signed session cookie that survives a restart of `serve`, and lands on `/` with the token gone from the address bar. A form on `/login` takes a token too. A link "operator login" is in the footer. `/logout` clears the cookie and lands on `/`. The rate of tries is in [api.md#access](api.md#access).

Why read-only: a panel that writes is a second product, with strong login, permissions and a second path that changes state. The file plus the CLI is one path that can be versioned and reviewed.

Release: v0.6.

<a id="pages"></a>
## Map of the pages

| Route | Shows | Reads | Data from |
|---|---|---|---|
| `/` | home for everyone: the universal box and the overview | `/v1/relays/counts`, `/v1/stats/events`, `/v1/stats/active-authors`, `/v1/coverage?by=month` | v0.4 |
| `/go?q=…` | the target of the universal box: a redirect to the page of the input | the resolver of the core | v0.3 |
| `/status` | operator status, linked from the header | `/v1/status` | v0.3 |
| `/relays` | relay list with filters | `/v1/relays`, `/v1/relays/counts` | v0.3; checks v0.5 |
| `/relays/{scheme}/{host}[/path]` | one relay; sub-views by `?view=` (`checks`, `sessions`, `docs`) | `/v1/relays/{relay}`, `…/-/sessions`, `…/-/checks`, `…/-/docs` | v0.3; checks and removals v0.5 |
| `/events/{id}` | one event with its provenance; `{id}` is any id form, an `naddr` or a coordinate | `/v1/events/{id}`, `…/sightings` | v0.3 |
| `/events?…` | event list by filter, newest first or by arrival, with the exact count of the filter | `/v1/events`, `/v1/count`; a kind at level `skip` answers with `missing` ([api.md#res-events](api.md#res-events)) | v0.4 |
| `/authors/{pubkey}` | one author | `/v1/authors/{pubkey}`, `/v1/events?authors=` | v0.4 |
| `/coverage` | history coverage of the collected relays | `/v1/coverage` | v0.4 |
| `/stats`, `/stats/{question}` | statistics pages, one per question | `/v1/stats/*` | v0.4; delay, arrival delay of copies and removals v0.5; the analytics questions v0.8; relay reach and zaps v0.10 |
| `/rank` | the ranking: the newest converged run and its keys; the estimate from one key | `/v1/rank`, `/v1/rank?from=` | v0.10 |
| `/map` | relays by country and network | `/v1/relays/counts?by=country`, `?by=network` | v0.5 (country) |
| `/config` | configuration, read-only (operator) | `/v1/config` | v0.3 |
| `/about` | this installation: version, access mode, provenance, levels, imports, surfaces, statistics state | `/v1/meta` | v0.3 |
| `/login`, `/logout` | token login, session cookie | — | — |
| `/search` | NIP-50 search | `/v1/events?search=`; the index state from `/v1/meta` | v0.9 |

Every route of the table arrives at v0.6, except `/search` (v0.9), `/rank` (v0.10) and the statistics pages of later questions, which arrive with their data. No page draws the follow graph ([statistics.md#later](statistics.md#later)). The column "Data from" is the release whose data the page needs. A relay page keeps the relay URL as path segments, as the API does ([api.md#relay-path](api.md#relay-path)); its sub-views are query parameters, so a relay path can never be read as a sub-view.

Release: v0.6; the analytics pages v0.8; search v0.9; relay reach, zaps and the ranking page v0.10.

<a id="home"></a>
### Home: the universal box and the overview

One home for every visitor. At the top, one box that takes any identifier and goes to its page. Below it, an overview of the network as this installation sees it, from the statistics tables, each number with its "complete to" day.

```text
http://localhost:7070/
BigBrotr · 0.6.0 · config 3c1f9a02 · data as of 2027-06-02 10:41:12Z                 status ●ok · operator
[ paste an event id, note1, nevent1, naddr1, npub1, nprofile1 or a relay URL                    ] Go
The network as this installation sees it
relays     1,482 collected on 1,103 addresses (+58 CDN) · up 1,301 · flaky 61 · down 120 · 21,604 known   as of 10:41Z
events     58.2 M stored in 2027-05 · per day (30 d):  ▁▂▂▃▃▃▄▃▃▄▅▄  2027-05 by kind: 7 23.9 M · 1 15.1 M · 1059 3.5 M
authors    431,877 active in 2027-05 · 61,204 on 2027-06-01 · gift-wrap keys apart   complete to 2027-06-01
coverage   2027-05: 1,301 of 1,604 collected relays covered the month · 151 partly · 96 refused · 11 paused · 45 not asked
Each number links to its page and its JSON. Counts are what this installation saw, among the relays it covered.
```

- The overview reads four resources through the core: relays per health (`/v1/relays/counts?by=health`, with its distinct addresses `addresses` and `addresses_cdn` and the total of each scope in `scopes`), events per day of the last 30 days and per kind of the last complete month (`/v1/stats/events` with `period=day` and `period=month`), active authors of the last complete day and month, gift-wrap keys left out (`/v1/stats/active-authors`), and coverage of the last complete month (`/v1/coverage?by=month`). Every number on the page is a field of one of these documents. The coverage line uses the words of the coverage resource ([api.md#res-coverage](api.md#res-coverage)); its parts add up to `relays_collected` of that month, which counts every relay collected at any time from the start of the month to the cut ([statistics.md#coverage](statistics.md#coverage)) and so can be larger than today's collected relays. Each block shows its own "complete to" or "as of" and links to its statistics page.
- The header carries the verdict of `/v1/status` ("status ●ok") for a token holder, linked to `/status`; an anonymous visitor in `public` mode sees no status.
- On a new installation, before the first complete insert day, the overview block says "the overview appears after the first complete insert day (expected 2027-06-03 00:30Z)", and a token holder sees the first-start list of [Status](#status) in its place.

The universal box sends `GET /go?q=<input>`. The resolver of the core decides the target. `serve` answers `303` to the page of the target, `200` with the choice page when an input names two things, and `404 not-found` with the forms it tried when nothing matches; a secret key gets `400 invalid-filter`, and the answer never echoes the input:

| Input | Target |
|---|---|
| 64 hex characters | the event page when `id_index` has the id; the author page when an event of that pubkey is stored; a choice page when both are true; "not found here" otherwise |
| `note1…`, `nevent1…` | the event page |
| `naddr1…`, `kind:pubkey:d` | the event page of the current version of that address |
| `npub1…`, `nprofile1…` | the author page |
| `ws://…`, `wss://…`, or a bare host name (it has at least one dot; one word without a dot is text) | the relay page of the canonical URL (`wss://` is assumed for a bare host); "not known here" with the URL rules that applied when the relay is not in the registry |
| `nsec1…` or 64 hex characters typed after "nsec" | refused with `400 invalid-filter` and "this looks like a secret key: never paste it anywhere"; the input is not stored, not logged and not echoed |
| anything else | the search page from v0.9, which says "search off" and lists the accepted forms when `search` is `disabled`; before v0.9, a page that lists the accepted forms |

The request log holds the route template, never the query string, so nothing typed into the box is logged.

Release: v0.6.

<a id="status"></a>
### Status (operator)

The operator screen, at `/status`. At the top the verdict and the numbers that matter, then the lag per stage, the governor, memory and disk, the roles, the alerts. Every threshold shown is the one in [flow.md](flow.md); the page reads it, it does not restate it. `bigbrotr status` prints the same document ([api.md#res-status](api.md#res-status)), and only it fills `config_hash` and `config_applied`, from the file on disk.

| Block | Content | Source |
|---|---|---|
| Summary | verdict and its first reason (the name of an alert or a warning of [flow.md#alerts](flow.md#alerts)), the setup line (`backup none · notify off · heartbeat off`, only the gaps; it never sets the verdict), roles running, alerts, relays live, new events per s, copies per s, receive → queryable p95, events and sightings stored | status rows, `alert_state`; `bb.*` exact views for the stored counts, cached per minute |
| Lag per stage | socket → admitted; admitted → epoch closed; epoch → chain acknowledged; acknowledged → derived; total receive → queryable; with the alert rule | status row of `collect` |
| Chain | chain time per epoch, repeated bodies, dedupe map hit rate, read pauses in the last 10 min | status row of `collect` |
| Collect | live sockets, history sockets (NIP-77, paged REQ), relays paused (rate limit) and relays that refuse this installation ([census.md#refusals](census.md#refusals)), relays collected by the daily revisit only (beyond the live budget or the per-address cap), history download rate, ids waiting for a body, open sessions and those ended in the last hour by status, oldest open history window, hot partitions | status row of `collect` |
| Governor | history credit and its trend; each input with its two thresholds (halve, zero) | status row of `collect` |
| Memory | budget and the share of each service; the reading is cgroup `memory.current`, not RSS; `oom_kill` since start | status rows |
| Disk | used and free on the data volume; the engine refusal and the collection and history guards in bytes ([flow.md#disk](flow.md#disk)); growth over 7 days; days until the history guard (estimate) | status row, ClickHouse system tables |
| Census | round, relays checked, health counts, candidates waiting, local outage guard (canary relays), NIP-66 publishing state | status row of `census` |
| Maintain | backup (last, increment size, next), last `backup verify`, scrub cycle, derived rebuilds (insert days marked), statistics complete to, clock offset; from v0.9 the text index: state and progress, and after a stop for memory the reason, the text of the largest part, the ClickHouse share and the fix ([config.md#search-guard](config.md#search-guard)) | status row of `maintain` |
| Alerts | each alert with its rule, the current value, its severity and its state; resolved in the last 24 h; `notify: on|off, heartbeat: on|off` with the last delivery of each, never the URLs | `alert_state` ([flow.md#alerts](flow.md#alerts)) |

A block whose source row is stale (its role has no heartbeat for 3 ticks) shows the last values of that row with their time and the words "no sign of life since T" ([#states](#states)); so with collect stale the disk block shows the last measured disk values with their time.

How it reads: if receive → queryable grows, the stage at fault is the one that grows. The admitted → epoch segment is always about the epoch (2 s). The history credit is the only knob the system turns by itself.

The page refreshes by polling every 10 s with the embedded script, which replaces the content. The rate equals the governor tick: a faster refresh shows no new data. Without JavaScript the page stays valid and the user reloads by hand.

First start. In the first minutes of a new installation the summary is a list of checks, not a dashboard of zeros. The same text comes out of `bigbrotr status`.

```text
http://localhost:7070/status
Welcome. Collection has started.                         started 26 s ago · refreshes every 10 s
No events stored yet. Live subscriptions are open; the first events usually arrive within seconds
and become queryable about 2 to 4 s after they arrive (one write epoch plus indexing).
 ✓ ClickHouse reachable · migrations applied · users reader and reader_public exist
 ✓ PostgreSQL reachable · migrations applied · relay registry has 50 relays (seed list)
 ✓ collect running since 10:41:04Z · memory 1.64 GB of 7 GB (bigbrotr.toml; the computed need 6.1 GB, rounded up)
 ◐ Connecting · 41 of 50 relays connected · wss://relay.primal.net: TLS handshake, attempt 2
 ◐ History queued for 50 relays · window from since = "all" · starts when live is stable (about 1 min)
 ✓ census running · open and read checks every 30 min · candidates from events are validated as they arrive
 ✓ Provenance on (provenance = "all"): each event will show which relays had it and when.
 ○ setup: backup none · notify off · heartbeat off · these do not change the verdict; alerts reach
   nobody outside this page: set BIGBROTR_BACKUP_URL, write the secret files notify_url and heartbeat_url
   (bigbrotr.com/docs/0.6/monitoring), then bigbrotr config env and docker compose up -d
What you asked for: relays discovered · store full · encrypted lean · since all · memory computed
From a terminal: bigbrotr status --watch · bigbrotr relay list · bigbrotr config check
JSON: /v1/status          No fake zeros: a count that is not known yet shows "—".
```

A place of the bar whose data does not exist yet (Events before the first stored event) is shown disabled with the reason in its title.

Release: v0.6.

<a id="relay-list"></a>
### Relay list

Two scopes: `collected`, the relays that collect reads now (`collected: true`, [api.md#res-relays](api.md#res-relays)), and `known`, every relay of the registry, the collected ones included. The `scope` filter chooses one; the default is `collected`, with the count of `known` next to it and one click to switch. With collect off (a monitor-only installation, `collection.roles` is `["census"]`) `scope=collected` holds no relay: the relay list and the home then open on `scope=known` and say "checked by the census" in place of "collected" ([#states](#states)). The filters are URL parameters, the same as `GET /v1/relays`.

```text
http://localhost:7070/relays?scope=collected&state=active&network=clearnet,tor&nip=77&sort=events_30d
Relays  1,482 collected on 1,103 addresses (+58 CDN) · 21,604 known      open and read checks every 30 min, from this installation
scope collected|known · state active|dormant|alias|blocked · network clearnet|tor|i2p|loki
health up|flaky|down|unknown · NIP-77 tested|NIP-42 tested|NIP-50 declared|NIP-45 declared · requires auth|payment   411 match · Export CSV
paused (rate limit) 9 · refuse this installation 3 · 1,184 candidates · 27 aliases
relay                       health  RTT p50 24 h  software    NIPs declared (tested)     seen 30 d  seen only here (of covering)  unexplained 2026-11   coverage       last check
wss://relay.damus.io        up      88 ms         strfry 1.0  11 42 45 50 77 (11 42 77)  31.4 M     0.4 % (1,294)                 0 % of 9.1 M ids      since 2021-01  2 min
wss://relay.nostr.band      flaky   612 ms        strfry 0.9  11 45 50 77 (11 77)        18.6 M     0.2 % (1,294)                 0.030 % of 4.4 M ids  history 41%    3 min · timeout 10:35Z
ws://b4voatfe…ct52c63.onion up      1.9 s         strfry 1.0  11 77 (11 77)              0.41 M     7.2 % (1,294)                 0.00026 % of 0.38 M ids since 2024-06  4 min
wss://nostr.oxtr.dev        down    —             strfry 1.0  11 77 (11)                 0.38 M     9.1 % (1,294)                 not audited           interrupted    5 min · dns, 4th round in a row
1–4 of 411 · sorted by seen 30 d, then URL                                                       Next page →
JSON: /v1/relays?scope=collected&state=active&network=clearnet,tor&nip=77&sort=events_30d
```

- "seen 30 d": `events_30d`, the events of the last 30 days seen by this installation on the relay; the column title says "seen by this installation", because the number depends on what this installation could read there.
- "seen only here": share of the relay's events of the last complete month seen on no other collected relay, restricted kinds left out; the number of relays that covered that month, `relays_covered`, is in brackets ([api.md#denominators](api.md#denominators), definitions in [statistics.md#coverage](statistics.md#coverage)). The cell's title splits it by whether the author declares the relay (`seen_only_here.declared`). The coverage rule is month-wide, so every row of one month has the same bracket. When the month has low coverage every cell says "low coverage" next to the number; the number is never hidden. It counts what this installation saw: a copy on a relay it does not collect, an event that other relays refused, and, for an old month, a copy that other relays dropped before this installation asked are all "seen only here".
- "unexplained": the copies of the last complete month that the relay stopped serving with no removal cause in the record (`removals.unexplained`), as a share of the ids that the audit compared there, with that count (v0.5). Removals for the causes that the NIPs allow (older versions, deletions, expiry, retention) are on the relay page, never in this column. A relay with no audit reads "not audited". The column sorts with `sort=unexplained_share`, the parameter of the API.
- "coverage": a summary of the history sessions of the relay, not of the presence of events.
- "reach 30 d" (v0.10): the `reach` of the item ([api.md#res-relays](api.md#res-relays)): the availability share with its judged hours in the title ("97.1 % of 696 h judged, 24 h unknown"). The column sorts with `sort=availability`; latency sorts only inside one network filter, because a Tor circuit adds seconds that say nothing about the relay. No column combines the two.
- A list may shorten a long host in the middle (`b4voatfe…ct52c63.onion`); the title of the cell and the link keep the full address.
- State words are `active`, `dormant`, `alias`, `blocked`; health words `up`, `flaky`, `down`, `unknown`, each from this installation; the title of `down` reads "unreachable from this installation" ([census.md](census.md#life-cycle)). Candidates are not in the list. Refusals follow the one rule of [census.md#refusals](census.md#refusals): "paused (rate limit) until …" in "last check" beside the health word for a run shorter than 7 days; "refuses this installation since …" in place of the health word from 7 days; "blocked by the CDN's bot protection since …" for a run of HTTP 403 with `cf-mitigated`. A `dormant` relay shows its reason: "dormant (down since …)" or "dormant (refused since …)".
- "RTT p50 24 h" is `open_ms_p50`: the median of the census `open` checks of 24 h, TCP connect to upgrade, from this installation; it is compared only inside one network (clearnet, Tor), and a relay behind a CDN shows "edge" next to it, because the time is to the CDN edge.
- "NIPs declared (tested)": the NIP-11 declaration, and in brackets the NIPs this installation saw work ([census.md#checks](census.md#checks)). The NIP filter uses the tested value for 42 and 77 and the declared value for the others, and says which.
- The interface does not compute health; it reads the word that the census wrote ([census.md](census.md)). API, CLI, SQL and web show the same word for the same relay at the same moment. Latency never enters the word. Health `unknown` is grey, never red. The rule is in the column's title and in the documentation.
- One rule is added at read time, in the query core, so every surface applies it the same way: when the census does not run, or the newest evidence of the relay is older than 3 × its longest interval (the census fell behind; the rule, the evidence and the intervals are defined in [api.md#conventions](api.md#conventions)), the health reads `unknown`, beside the time of the relay's last check (`last_check_ms`). A stale `up` never shows as current.
- Before v0.5 the census runs only the `open` and `read` checks: software, declared NIPs and country show "—" with "not checked before v0.5 data".
- "Export CSV" returns the same page as `text/csv` (`format=csv`). The totals in the title come from `/v1/relays/counts`; "411 match" is `matching`; the line under the filters ("paused (rate limit) 9 · refuse this installation 3 · 1,184 candidates · 27 aliases") and the addresses in the title are `counts`; the "coverage" column comes from the `history` field of each item, "seen 30 d" from `events_30d`, "seen only here" from `seen_only_here`, "unexplained" from `removals`, "last check" from `last_check_ms` and its reason from `last_check_reason` ([api.md#res-relays](api.md#res-relays)). A relay in a refusal pause shows its last check that ran before the pause, with its age: the census writes `skip` rows during the pause, and `last_check_ms` names the latest check that ran.

Release: v0.6.

<a id="relay"></a>
### Relay page

Four questions about a relay: is it healthy (checks over time), what do I have from it (events seen, how many seen only there), which copies did it stop serving and why (removals after an audit, by cause), how much do I know of it (history coverage, window by window). A relay without history sessions is "not asked", not "empty".

| Block | Content | Reads | Data from |
|---|---|---|---|
| Header | URL, state with its reason, health, network, collected or not, aliases, "same host also as <twin>", known since, discovery source; the refusal words of [census.md#refusals](census.md#refusals) with the pause in force when they apply; the alert facts about the relay | `/v1/relays/{relay}`: `state`, `state_reason`, `health`, `collected`, `aliases`, `twin`, `discovered`, `refused`, `alerts` | v0.3 |
| Numbers | RTT open and read (median 24 h, from this installation, with the vantage: "v4 and v6 · g u0 · AS 24940"), open success in 7 d as counts (attempted, ok; `limited`, refused and unknown left out; `open_success`), the live session and its sockets, copies in 24 h and since start with the rejected ones and the NIP-77 ids apart, events seen by this installation in 30 d, share seen only here in the last complete month with its denominator, unexplained removals in that month with the ids audited (or "not audited"), history covered | `/v1/relays/{relay}`: `latency` (with `latency.vantage`), `open_success`, `live`, `copies`, `collection` | v0.3 (open, read, live, copies); v0.4 (collection); v0.5 (removals, the place and AS of the vantage) |
| Health, 30 days | RTT open and read, daily median; a strip of the rounds of each day by outcome: answered, `limited`, failed, refused and unknown; days with no round grey ("census stopped: unknown") | `/v1/relays/{relay}`: `health_days` (`relay_health_day`) | v0.5 |
| Latest checks | one row per check type with status, reason and detail; `open` with its phases (DNS apart, TCP, TLS, upgrade), the family and the TCP outcome of each family; host-level checks marked "shared by the host"; an address in the CDN ranges as "behind CDN <provider>", with no country and its ASN as "edge network"; the write probe as three facts (retained, accepted, stored) or "write probe off" | `…/-/checks` | v0.5 |
| NIP-11 document | declared NIPs beside tested NIPs; `limitation` and `retention` as the relay states them; the current document as escaped text, the time fetched, a diff against the previous version | `/v1/relays/{relay}`: `latest.nip11`, `tested_nips`; `…/-/docs` | v0.5 |
| Events seen, 30 days | events seen by this installation on this relay per `created_at` day (`relay_day`); the share seen only here in the last complete month, "seen only here among 1,294 relays that covered 2026-11", split by whether the author declares the relay; for a month older than 30 days, "other relays may have held these events before their retention" | `/v1/relays/{relay}`: `collection.days`, `collection.seen_only_here` | v0.4 |
| Removals | per month: copies gone by cause (retention, superseded, deleted, expired, not classifiable, unexplained), copies back, ids audited, the unexplained share or "not audited"; the NIP-11 `retention` that the relay declares beside the `retention` count; the link to the list of gone events (`bb.transition`) | `/v1/stats/relays/{relay}` | v0.5 |
| Arrival delay of copies | per month, the delay of this relay's first live copy behind the first live copy anywhere, in milliseconds, for authors that declare the relay, with the title "measured from this host" | `/v1/stats/relays/{relay}`: `arrival_delay` | v0.5 |
| History coverage | one band per method (`req`, `neg`) on the `created_at` axis, coloured by session result; the gaps left empty with the legend "never asked = unknown, not empty"; the percentage next to the band | `…/-/sessions` (v0.3 data); `/v1/coverage?relay=` from the coverage tables (v0.4 data) | v0.3; v0.4 |
| Sessions by status, 7 days | a table method × status with the meaning of each status (`inconsistent` and `refused` included) | `…/-/sessions` | v0.3 |
| Answers to id checks | the two rates of `id_checks` per month, each with its counts and `not_checkable` beside it; "fewer than 20 answers" in place of a rate | `/v1/stats/id-checks?relay=` | v0.8 |
| Deletion compliance | per month: targets told, still served, still announced, removed, unknown | `/v1/stats/deletion-compliance?relay=` | v0.8 |
| Selective absence | per kind: expected, missing as never or refused and as removed, with denominators; the author cells that pass the thresholds, each with the list of other explanations; the relay's stated limits | `/v1/stats/selective-absence?relay=` | v0.8 |
| Reach, 30 days | availability with reachable, unreachable, unknown and refused hours, the open and read medians with the number of values, the network of the relay | `/v1/stats/relay-reach?relay=` | v0.10 |

The page of an alias address shows "alias of <relay>" with the link and the date of the test, and nothing else.

A known relay that is not collected (`collected: false`: it is not `active`, `[collect] relays` is a list that does not name it, or collect is off) shows the census blocks (header, the census numbers, health, latest checks, NIP-11 document, reach) and says "not collected" on every block of the record (live session, copies, events seen, removals, history coverage, sessions, the analytics blocks). A relay that no census round checks (outside a `[collect] relays` list) says "not measured by this installation" on the census blocks too.

Release: v0.6.

<a id="event"></a>
### Event page

The page that no other Nostr tool gives: one event, whether it is where its author says they write, which relays had it, when each one first had it, with which proof, and whether a relay stopped serving it.

```text
http://localhost:7070/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b
Event · kind 1 (text note)   id recomputed ✓  signature ✓  level: full   note1n5ku2g4lx5m8…p4sp9yzg7
On 3 of the author's 4 write relays (their kind 10002 of 2026-10-01, the list of that time stored here) · absent as of 2026-12-01 on 1: wss://nostr.example.org
Of 1,482 collected relays, at 2026-12-02 10:42Z: served by 24 · announced by 2 · absent at the last check on 1,204 · not asked 230 · unknown: refused 14 · cannot be proved 8
< 2 s first live sighting after created_at · 1 relay stopped serving it (no cause in the record) · cited by 14 notes · reactions 31 · reposts 3 · zaps 2
Content (plain text · links not followed)
  mara · npub1wj67tmnqhygm8…q7gemf6 · mara@example.org (NIP-05 not checked)
  Ran the relay overlap numbers again on last month. …
  created_at 1795874591 · 2026-11-28 14:03:11Z · tags: t ×2
Signed event (exactly as stored) · one click selects it
Provenance timeline: x = time after created_at, log scale · live sightings
Seen on 26 relays: served 24 · announced 2 · first seen per relay and method
relay                     presence  method  first seen                 after created_at  later                  session
wss://relay.damus.io      served    live    2026-11-28 14:03:11.412Z   < 2 s             —                      #81,204,331
wss://relay.nostr.bg      served    req     2026-11-28 17:05:02.118Z   found by history  —                      #81,266,012
wss://nostr.oxtr.dev      announced neg     2026-11-30 18:01:44.530Z   listed by NIP-77  —                      #81,402,118
Absent at the last check: 1,204 relays · list them with their proofs       Unknown: 252 relays · list them with the reason
wss://relay.snort.social  absent    live    2026-11-28 14:03:11.902Z   < 2 s             gone 2026-12-02 15:10Z, unexplained #81,630,044
JSON: /v1/events/9d2d…f06b · /v1/events/9d2d…f06b/sightings   SQL: bb.sightings_of(id = '9d2d…')   CLI: bigbrotr event 9d2d…f06b
```

- The first line after the title answers the question a person has first: is the event on the relays where its author writes? It reads `write_relays` of the event document ([api.md#res-event](api.md#res-event)): the author's kind 10002 version that held at the event's `created_at`, never the current list. It names that version with its date, says that only the versions stored here count, and names each declared relay where the event is `absent` (with its date, "absent as of D") or `unknown`. Without a stored version for that time it says "the author's relay list of that time is not stored here".
- The second line is the presence line in words, with its denominator and its instant: "served by", "announced by", "absent with proof on", "absent at the last check on" (each relay's proof has its own date, `absent_as_of_ms`), then `unknown` split by its reason from `presence.unknown_by_reason` ([api.md#presence](api.md#presence)): "not asked" (`not_asked`), "unknown: refused", "unknown: cannot be proved" (`not_provable`), "unknown: restricted kind" (`restricted_kind`), "unknown: removed here" (`removed`). A reason with 0 relays is not printed. The parts add up to the denominator. The page never says that a relay lacks the event only because it is missing from the list.
- The third line takes each number from one field: "first live sighting after created_at" is `sightings.first_live_ms` minus `created_at` ("no live sighting" when it is `null`; "< 2 s" under 2 s, because `created_at` has whole seconds and client clocks differ by seconds); "relays stopped serving it" is `presence.stopped`, with its causes from `presence.stopped_by_cause` (only `unexplained` has no cause in the record); the counts after it are `references`.
- The timeline has a logarithmic x axis of time after `created_at`, with ticks at 1 s, 1 min, 1 h, 1 d. It shows only `live` sightings: their time is the arrival at this host. `req` and `neg` sightings are in the table as "found by history" or "listed by NIP-77" with their first-seen time, never as a delay.
- "Seen on" is only a heading; it always splits into served and announced. The table lists the served and announced relays; the two links open the absent relays with their proofs (a session or a `gone` transition) and the unknown relays with their reasons. A relay that served the event and stopped serving it later is listed under "absent" with its first sighting, the `gone` row and its removal cause, and it is one of `presence.stopped`.
- "cited by 14 notes · reactions · reposts · zaps" are the exact counts of `references` ([api.md#res-event](api.md#res-event)), through `tags` (`#e`). "Cited by notes" counts kind 1 events that tag the event: replies, mentions and quotes alike.
- Content is plain escaped text. Links are visible as text and not followed. No remote images or avatars: the avatar is generated from the pubkey. Content over 4 KB is cut, with "show all" as a separate URL. NIP-05 is shown as written and never fetched.
- The signed event block shows the event exactly as stored, as escaped JSON text, selected whole by one click ([#technology](#technology)). For `lean` and `meta` it says which fields were not kept.
- An address (`naddr1…` or a coordinate) shows the current version, with "current version of 30023:74b5…:my-post · 4 versions stored"; an older version opened by its id says "replaced by a newer version" with the link.
- In `public` mode an anonymous visitor of an event marked deleted, vanished or expired sees its metadata and the mark, without content, tags or signature.
- The author line shows the npub, and the name and NIP-05 from `/v1/authors/{pubkey}`.

Release: v0.6 ("relays stopped serving it" needs `presence.stopped`, v0.5).

<a id="coverage"></a>
### Coverage

For the collected relays: what part of the history each relay was asked for, by method, and with which result. One row per relay with a small coverage band on the `created_at` axis, the share covered by an `ok` session, the interrupted and refused windows, and the queue position of the next window. Filters: network, state, method, status. It answers "how much of the past do I really have, and where are the holes". It reads `GET /v1/coverage` with `by=relay` ([api.md#res-coverage](api.md#res-coverage)); a month table at the top reads `by=month`, the same data as `bigbrotr coverage`, with the columns of that resource: collected, covered, partly, refused, paused, not asked; the five parts add up to collected, and a month with `low_coverage` says "low coverage". These months are the denominators that the statistics pages print ([api.md#denominators](api.md#denominators)).

Release: v0.6.

<a id="events"></a>
### Event list

A form with the NIP-01 filter fields (ids, addresses, authors, kinds, tags, since, until, relay) and the order (newest first, or by arrival), a table of events, a "next page" link with the cursor, and the count with its basis (`/v1/count` with the same filter). The URL carries the filter in the API's encoding. A filter over the budget shows the `422` text with the fields to add, as a list of links that add them. With "by arrival" each row shows its arrival time (`arrived_ms`), and the last page keeps a "check for new events" link with the cursor ([api.md#arrival](api.md#arrival)).

- A deleted, vanished, expired or replaced event stays in the list, with its mark (`marks` of the item: "deleted", "vanished", "expired", "replaced") beside its level. In `public` mode an anonymous visitor sees a deleted, vanished or expired item without content, tags and signature, as on the event page.
- A kind of the filter at level `skip` gets the line "kind 20001 is not collected by this installation (level `skip`)", from `skipped_kinds`; when every kind of the filter is at `skip` the list is not drawn (`items` is `null` and `missing` says "not collected"), never an empty list ([api.md#res-events](api.md#res-events)).

Release: v0.6.

<a id="author"></a>
### Author page

For one pubkey: the current profile, what it published and where.

| Block | Content | Reads |
|---|---|---|
| Header | name, npub, about, NIP-05 as written (not checked), the date of the profile version and the number of stored versions | `/v1/authors/{pubkey}`: `profile` (`current`) |
| Numbers | events stored, first and last `created_at`, kinds, follows | `events`, `kinds`, `follows` (`author_kind`, `follows`) |
| Events by kind | kind, name, events, storage level of the kind | `kinds` (`author_kind`) |
| Outbox check | each relay of the current kind 10002 with its marker and `seen_90d` of `expected_90d`: the author's events of the last 90 days that the relay was expected to hold (declared at their `created_at`, inside its covered windows, above its retention horizon) and was seen holding; when nothing was expected, the reason (not collected, not covered, below retention, no events, a read relay); the relays not declared that hold 90% or more of the author's events, only when most of their events come from authors who declare them (`declared_share` at least 0.5): an aggregator or an inbox relay is not listed | `relay_list`, `found_on` (`relay_list`, `write_relay_span`, `coverage_span`, `retention`, `author_relay`, `relay_declared`) |
| Activity | events per month by `created_at` | `months` (`by_author`) |
| Latest events | a page of the author's events | `/v1/events?authors=` (`by_author`) |
| Rank and counts (v0.10) | the measured counts first: followers, muted by, reports received and sent, posts, replies, reactions received, first `created_at`, the cut; then the rank (0 to 100), its position and score, with the run line (cut, seeds and their hash, nodes, with a stored list, with no out-edge, edges, passes, converged; [statistics.md#rank](statistics.md#rank)) and the sentence "an opinion from the point of view of these seeds"; "no ranking: set [rank] seeds, for example your own key", "no converged run yet", "the follow graph is over the memory bound" or "not in the follow graph" in place of a rank; the counts stay | `counts`, `rank` (`author_counts`, `mutes`, `rank`, `rank_runs`) |
| Follows gained and lost (v0.10) | followers gained and lost in the last 30 days, with "only the follow lists this installation stored" | `follows_change` (`follow_span`) |

A kind stored `lean` says "counts are exact, content is not kept". A gift-wrap key (`gift_wrap_key`) says "every event of this key is a kind 1059 gift wrap: it is in no author statistic".

Release: v0.6.

<a id="stats"></a>
### Statistics

One page per statistics question of [api.md#res-stats](api.md#res-stats), each a chart with its table: events per day and per month and kind (`/stats/events`), relays seen holding each event at any time, held at the last audit or over distinct content groups, with the relays that covered each month (`/stats/replication`), daily, weekly and monthly active authors with the gift-wrap keys apart (`/stats/active-authors`), deletion and vanish requests per month with the targets and the current events they mark (`/stats/deletions`), overlap between relays (`/stats/overlap`), delay of the first live arrival by kind with the late first live arrivals by class (`/stats/delay`, data from v0.5). Relay statistics are on the relay page.

- The form fields are the parameters of the question with the same names: `since`, `until`, `month`, `kinds`, `period`, `as_of`, on the replication page `count_by`, and on the overlap page `group_containment`, `group_min_shared`. A question that does not take a field does not show it.
- Each page says "complete to <insert day>" and ends with a "cite this" line: the `cite` string of the document, printed unchanged and selected whole by one click ([#technology](#technology), [api.md#cut](api.md#cut)). The form field `as_of` shows the numbers as they were at an earlier insert day; on the active-authors and overlap pages it is not offered, and the page links the SQL recipe instead ([api.md#sql-recipes](api.md#sql-recipes)).
- The replication, events and active-authors pages print the denominator of each month under the chart from `coverage`: "1,301 of 1,482 collected relays covered 2026-11 for kind 1, 93 % weighted by events" (the denominator of the kind; a page of every kind prints the kind-less form, "1,294 of 1,482 collected relays covered 2026-11, 91 % weighted by events"); a month with low coverage is drawn hatched with the words "low coverage".
- The deletions page prints `requests` per month and kind (5, 62), and under it `targets` and `marked` as totals, with the sentence "events in the whole record that requests mark: SQL recipe 11".
- The overlap page lists pairs with their Jaccard index and both containments, "the events of A are also on B" for a one-way containment, and the distinct content groups (connected components of the pairs contained both ways) formed with the thresholds in the form (defaults containment 0.99 both ways, 10,000 shared events, start values); changing a threshold changes the URL, never a stored fact. Two form fields `a` and `b` (two relay URLs) show the stored pair of these two relays with each one's events; a pair outside the stored set says "not in the stored set" and links SQL recipe 13 ([api.md#res-stats](api.md#res-stats)).
- The analytics pages of v0.8 ([statistics.md#v08](statistics.md#v08)): `/stats/arrival-spread` (a histogram of the buckets per band of k, one band per chart, never pooled, "live arrivals at this host only"); `/stats/id-checks` (the two rates per relay, each with its counts, sorted by the `sort` parameter: `not_served_rate`, the default, `served_rate` or `relay`); `/stats/deletion-compliance` (per relay: told, still served, still announced, removed, unknown); `/stats/no-holder-left` (per month and kind: none left, caused, not audited, with the line "relays outside this installation may still hold these events"); `/stats/selective-absence` (per relay and kind with denominators and `missing_share`, the missing share of the relay for the kind, then the author cells; the page heading is "Author-selective absence", the list of other explanations is under the heading, and the words "censorship" and "evidence" appear on no number).
- `/stats/relay-reach` and `/stats/zaps` arrive at v0.10. The zaps page is titled "Receipt amounts (unverified)" and says under the title that receipts are claims of their publishers. The amounts in msat have their median beside them (`msat_median`); the class sums (implausible, self and receiver-signed receipts) are counts with their msat, shown apart, with no median; the line "N% of these receipts were signed by 10 servers" heads the page. The relay reach page and the reach block of the relay page name the latency medians "Open, median" and "Read, median"; the window (`days`, 30 by default) is in the title of the page and of the block.

Release: v0.6; v0.8; v0.10.

<a id="map"></a>
### Map

Relays by country and by network, from the `geo` check, read through `GET /v1/relays/counts` with `by=country` and `by=network` ([api.md#res-relays](api.md#res-relays)), each count with its distinct addresses. The page is a table and an SVG chart; a map drawing is a visual design choice made in `design/study/system/`. Relays on addresses in the shipped CDN ranges are one group outside the map, "behind a CDN: N relays on M addresses", never in the country of the CDN edge ([census.md#geo](census.md#geo)). The page says that every place is the place of the address the relay answered on, seen from this installation. Without a geo database given by the user the page says "location not measured: no geo database in [census]" and shows only the network split and the CDN group.

Release: v0.6.

<a id="config"></a>
### Configuration (operator)

The configuration in force and the values the binary derived from it at start (memory shares, connections, socket reserve, permit pool, disk guards, kinds stored, history start). The page does not change anything. Secrets come from secret files and are never shown. Each role's loaded hash is listed; a role whose `applied` of `/v1/config` is false (it does not run, on a key that it reads, the value of the newest `config_run` row, [config.md#reload](config.md#reload)) is marked "restart needed", so a role that keeps an older hash after a change of another role's key is not. The page reads no file: an edit that no role has loaded yet shows only in `bigbrotr status` and `bigbrotr config check`. At the bottom, how to change it: edit the file, then the steps of [config.md#reload](config.md#reload) (`bigbrotr config check`, `bigbrotr config env` and `docker compose up -d` when the generated files are stale, `docker compose restart <role>`).

Release: v0.6.

<a id="about"></a>
### About this instance

Renders `/v1/meta`: version, access mode, the operator's identity (`[identity] name` and `contact`, when set: the same contact that the `User-Agent` sends to relays, [product.md](product.md)), provenance periods, storage levels per kind, imports, surfaces enabled, census and geo on or off, text index state, statistics complete to, request budget, the links to the API reference and the documentation. It is a page linked from the footer, not the home.

Release: v0.6.

<a id="rank"></a>
### Ranking

One page for the ranking of [statistics.md#rank](statistics.md#rank): the run first (cut, seed keys with their profiles, seeds hash, nodes, with a stored list, with no out-edge, edges, lists older than one year, passes, the last L1 change, converged, the floor), then a page of keys by position with rank, profile name and followers, and a field to find one key. Under the run: "Personalized PageRank over the kind 3 follows that this installation stored, from the point of view of these seeds. It is an opinion of the seeds." A second field, "From another key", shows the estimate of `/v1/rank?from=` with the line "estimate by 1,000,000 walks". When NIP-85 publication is on, the service key, where its events go (served, pushed) and the number of stored assertions, which is the `floor` count of the run: once a run is signed, every key of its floor set has one stored assertion and no other key has one ([nip85.md#signing](nip85.md#signing)). With no seeds the page shows the setup line of `status`, not an empty table; over the memory bound it shows the counts, the need and the bound; with seeds and no converged run it says "no converged run yet" with the last run (its passes, `l1` and `converged: false`). A run that does not converge leaves the newest converged run in force ([statistics.md#rank](statistics.md#rank)). Scores are printed in e-notation with three significant figures (`3.10e-6`). No graph drawing: the edges are in the export. The page is not public ([#access](#access)).

Release: v0.10.

<a id="search"></a>
### Search

A search box with the grammar of [api.md](api.md#search), a page of results ordered as the API orders them, and the index state (`search` of `/v1/meta`). From v0.9 the universal box sends unrecognized input here.

- `/search` without `q` shows the box, the grammar and the index state, and runs no search.
- Each result shows why it is where it is, from `match` of the item (phrase match, terms matched). The head says "results 1 to N of M", M being `matching` of the answer.
- A query over the budget shows the `422 query-too-broad` text with `estimate.candidates` and `budget.max_candidates`; a query that gives no token shows the `422 invalid-filter` text.
- With `search` `building` the page says "text index building (41 %)" from `search_progress`; with `disabled` it says "search off" and lists the accepted forms of the box. The words are the ones of [#states](#states).

Release: v0.9.

<a id="states"></a>
## When data is missing

One rule: unknown is not zero. Each block knows why it has no number and says three things: what is missing, why, what to do. The word of a missing value comes from the `missing` field of the document ([api.md#conventions](api.md#conventions)) or from `/v1/meta`, never from a page's own logic.

| Case | How the page knows | What it shows | What it never shows |
|---|---|---|---|
| Empty installation | no events yet | the first-start list of the status page; on the home, when the overview appears | a dashboard of zeros |
| Provenance off for the period | provenance periods in `/v1/meta` (also in the export manifest) | "Which relays had it: not recorded in this install"; turning it on records sightings from then on | "0 relays" or "1 relay" |
| Kind stored `lean` or `meta` | `level` on the row | the stored fields, "content not kept for kind 7", "this event cannot be served as a valid Nostr event" | an empty content as if it were real |
| Lookup table rebuilt for an insert day | `503 index-incomplete` | "Not found yet, index incomplete for insert day D (73%). The event may be stored." | "not found" |
| Census stopped or behind | the census does not run, or the newest evidence of the relay is older than 3 × its longest interval ([api.md#conventions](api.md#conventions)) | "health unknown · last check at T" (T: `last_check_ms`), grey | `down` in red |
| Relay refuses this installation | `refused` on the relay | the refusal line of [census.md#reading](census.md#reading), unchanged: "paused (rate limit) until T2 (…)" before 7 days, "refuses this installation since T (…; host paused until T2)" after; health unchanged | `down`, or a word that claims what the operator wants |
| New connections fail while a socket answers | `open_success.limited` | "limited: N rounds in 24 h, new connections fail while the sockets of this installation get answers"; health unchanged | a failure |
| ClickHouse down | `503 store-unavailable` | every page that reads ClickHouse answers `503 store-unavailable` with the problem text; `/status`, `/config` and `/about` answer from PostgreSQL and the file; the home shows the last numbers that `serve` read, each with its `as_of_ms` (serve keeps the last answer of each home document in memory) | numbers at zero |
| Window never asked | no `ok` session covers it | "unknown, not zero: no history session has covered this window yet (queue position N)" | empty bars as absence |
| Low coverage | `low_coverage` in the document | the number, with "low coverage" and the denominator | the number alone, or no number |
| Statistics behind | `complete_to` older than yesterday | the chart with "complete to D" and the lag | a recent drop that is only missing data |
| Statistics table being rebuilt | `rebuilding` in the document ([api.md#res-stats](api.md#res-stats)) | the last good numbers with "rebuilding since T; numbers as of D" | an error page, or numbers of a half-built table |
| A part not kept per insert day | `missing` of the document names it `not kept per insert day`: an answer with an `as_of` before the current cut (`targets` and `marked` of deletions; `seen_only_here`, `overlap` and `reach` of the statistics of a relay, [api.md#cut](api.md#cut)) | the parts from per-period tables at that insert day; in place of the part, "not kept per insert day: only its last state is kept", with a link to the same page without `as_of` | a zero, an empty block, or the last state as the number of that day |
| Stale role | heartbeat older than 3 ticks | the role as "no sign of life since T" | the last values as current |
| Deleted, vanished or expired, `public` mode | marks | metadata and the mark | content, tags, signature |
| Monitor only | `collection.roles` is `["census"]` | relay pages with checks and health; the relay list and the home on `scope=known`, with "checked by the census" in place of "collected" (`scope=collected` is empty, [#relay-list](#relay-list)); on every event, sighting and statistics block: "not collected: this installation runs only the census" | "0 events", "0 relays", an empty chart, "collected" for a relay that collect never read |
| Kind not collected (`skip`) | `levels` in `/v1/meta`; `skipped_kinds` on the event list | "kind 20001 is not collected by this installation (level `skip`)" on the event list, the counts and every statistic by kind | "0 events" for that kind |
| An input kind stored at `meta` | `levels` in `/v1/meta`; `missing` of the document | "not measured by this installation: kind 7 is stored at `meta`, which keeps no tags", with the `[collect.kinds]` line that raises it and `bigbrotr refetch` for the stored rows | a count of 0 |
| Provenance off, then on; provenance months pruned | provenance periods in `/v1/meta` | each period apart: numbers where provenance was on, "not recorded" for the other months, drawn hatched; a total across both says "provenance recorded for 7 of 12 months" (a month counts as recorded by the rule of [statistics.md#rules](statistics.md#rules)) | one line drawn through the months without provenance, or a drop at the switch |
| A relay list in place of the registry | `collection.scope` is `list` in `/v1/meta` | every network-wide word becomes "of the N relays this installation collects" (replication, seen only here, overlap, reach); a relay outside the list: "not collected" | "the network", "on no other relay" |
| Census off | `surfaces.census` is `"off"`: the census role does not run ([api.md#res-meta](api.md#res-meta)) | health, checks and reach: "not measured by this installation", with `docker compose up -d census`; collection data stay | health `down` or `unknown` as a measurement |
| A surface or job off | `surfaces` in `/v1/meta`: `nip66`, `nip85`, `rank`, `search`, `relay` | the about page lists each with its state; the block that needs it says which: "no ranking: set [rank] seeds, for example your own key", "the follow graph is over the memory bound (N keys, M edges; need X, bound Y)", "text index building (41 %)" or "search off", "NIP-85 publication off", "NIP-66 publication off", "archive relay off"; the measured counts of the author page stay with no ranking | an empty table, a zero rank, "no results" for a search that did not run |
| Imported data only | `collection.roles` empty, `imports` set | the data with "imported from <source> on <day>"; presence words from the import only; coverage, loss, health and reach: "not collected" or "not measured by this installation" | "absent", "0 % covered", "lost" |

```text
/events/c49f…40d5   Level: lean
Content not kept for kind 7 ("7" = "lean"). Signature was checked at admission on the full event.
Kept: id, pubkey, kind, created_at, tags, sig, content length 2 B. This event cannot be served back as a valid Nostr event.

/relays/wss/relay.nostr.bg   Events before 2024
Unknown, not zero. No history session has covered 2020-01 → 2023-12 on this relay yet (queued, position 212 of 1,388).
0 sightings in that range means "not asked", not "absent".
```

The words are the five of the closed list of [api.md#conventions](api.md#conventions), on every surface: "not recorded" (provenance was off), "not collected" (this installation did not ask: a role, a kind, a relay or a period outside its scope), "not audited" (no `ok` audit covers it), "not measured by this installation" (the census or a job that would measure it is off, or an input kind is stored at `meta`, which keeps no tags), "not kept per insert day" (an `as_of` before the current cut asks for a part whose table keeps only its last state). The API and the CLI use the same words for the same cases. All three surfaces read the case of the installation from `/v1/meta` ([api.md#res-meta](api.md#res-meta), [cli.md#stats](cli.md#stats)) and the case of one answer from its `missing` field. The matrix test `web_states_matrix` renders each page on each installation shape of `crates/serve/src/web/shapes.toml` and checks the words ([code.md#integration](code.md#integration)).

Release: v0.6; the rows of v0.8 and v0.10 surfaces as they arrive.

<a id="conventions"></a>
## Conventions

| What | On the page | In the API and SQL |
|---|---|---|
| Absolute time | `2026-11-28 14:03:11Z`, UTC; local time in the title | `created_at` in seconds, `*_ms` in milliseconds |
| Relative time | `2 min`, `3 h 12 min`, `6 d 0 h` | never: only absolute |
| Large numbers | `24.2 M`, `1.28 G`; the exact value in the title | exact integer |
| Shares | one decimal (`97.1 %`); a share above 0 and under 0.1 % with two significant digits (`0.00026 %`, `0.030 %`), so it never reads as zero; 0 is `0 %` | a ratio from 0 to 1 |
| Scores | e-notation with three significant figures (`3.10e-6`) | `Float64` |
| Estimates | marked `est` (only true estimates, such as days until a disk guard) | — |
| Bytes | GB = 10^9, GiB = 2^30, as in the configuration | integer bytes |
| Ids | short hex `9d2d…f06b`, copy gives the full id; npub for authors | full lowercase hex |
| State | a word next to every colour; colour alone never carries a state | the same word |
| Presence | "served by", "announced by", "absent with proof on", then the unknown split: "not asked" (unknown: never asked), "unknown: refused", "unknown: cannot be proved", "unknown: restricted kind", "unknown: removed here"; "seen on" only as a heading that splits into served and announced | `served`, `announced`, `absent`, `unknown` with `reason`; counts in `unknown_by_reason` |
| Denominator | next to every number that has one: "(of 1,294 covering)", "of 9.1 M audited"; "low coverage" when flagged | `relays_covered`, `relays_collected`, `audited`, `low_coverage` |
| The word | "sighting", "first seen"; panel titles explain it ("which relays had it") | `sightings`, `first_seen_ms` |

Release: v0.6.

<a id="demo"></a>
## Demo snapshot

The project runs no live instance. At each release from v0.6, a static snapshot of the aggregate pages (home overview, relay list, relay pages, coverage, statistics) of the staging instance goes to `/demo/` on the project site, with one example event signed by a project test key. The operator status page is not in the snapshot. Every page says "snapshot of <date>, not live". Pages use relative links and work without JavaScript, so the snapshot is a copy of files. The universal box of the snapshot is disabled with the words "search needs a running instance".

- **One command makes it:** `bigbrotr serve snapshot --out <dir> [--event <id>]` renders those pages with the templates of serve, reading the engines as `reader`, into static files with relative links, and writes nothing else ([cli.md](cli.md#command-tree)).
- **Two named checkers judge it,** in `tests/acceptance/v0.6-docs.sh` ([../EXIT.md#v0.6](../EXIT.md#v0.6) row 8) and again at each later release: the Nu HTML Checker (`vnu-jar`, the W3C validator engine, MIT, run offline with a pinned version) must report 0 errors, and `axe-core` (through `@axe-core/cli` in headless Chromium, MPL-2.0, pinned version) must report 0 violations of the WCAG 2.2 A and AA rules. Both are test tools of the development host, never part of the image.
- **The Close attaches it.** Staging is not reachable from hosted CI, so the Close issue of each release from v0.6 makes the snapshot from staging on the development host, runs the two checkers, and attaches the folder as `demo-<version>.tar.gz` to the draft release; the site build publishes it to `/demo/`.

Release: v0.6.

<a id="releases"></a>
## What arrives when

| Release | Pages |
|---|---|
| v0.6 | layout and CSS, home with the universal box and the overview, status with first start, relay list, relay page, event page with the author's write relays and the presence line, event list, author page, coverage, statistics pages with "cite this", map, configuration, about; token login with the signed cookie; `public` mode pages; demo snapshot |
| v0.8 | the analytics pages (arrival spread, id checks, deletion compliance, no holder left, selective absence) and their blocks on the relay page |
| v0.9 | search; the universal box sends unrecognized input to it |
| v0.10 | reach on the relay list and the relay page, the relay reach page, the zaps page, the rank and counts block and follows gained and lost of the author page, the ranking page with the estimate from one key |

| Part | Lines (estimate) |
|---|---|
| Layout, CSS, base template, generated avatar | 600 |
| Home: universal box, resolver page, overview | 200 |
| Status page and first start | 400 |
| Relay list, relay page, event page, coverage | 750 |
| SVG charts (lines, bars, bands, timeline) with table twins | 800 |
| Author, event list, statistics pages, map | 800 |
| Login with token, signed cookie | 150 |
| Search (v0.9) | 100 |
| Analytics pages and relay blocks (v0.8) | 350 |
| Reach, zaps, rank and counts block, follows gained and lost, ranking page (v0.10) | 300 |

The sum is about 4,450 lines; about 3,700 at v0.6 (estimate).

Out of the interface by choice: configuration editing, user management, admin actions, user-configurable charts (SQL and any BI tool connected as `reader` cover them).

Release: v0.6 to v0.10, as in the table.
