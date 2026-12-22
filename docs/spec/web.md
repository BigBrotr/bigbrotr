<a id="web"></a>
# Web interface

The web interface is a set of pages that the `serve` role renders on the same port as the HTTP API: a home with one search box and the headline numbers of the network as this installation sees it, relays (a directory, one relay, a comparison), events with their provenance, authors, kinds, coverage, statistics, and the operator's status and configuration. This file specifies what each page shows, which document feeds it, the words it uses, how it behaves when data is missing, what it gives to share and to crawlers, and when it arrives. The visual design (tokens, components, layout) is in `design/study/system/`. The API is in [api.md](api.md); access modes in [api.md](api.md#access); threats in [security.md](security.md).

Every page arrives at v0.6, together with the HTTP API and `public` mode. Before v0.6 an installation is read with the CLI and SQL ([api.md#surfaces](api.md#surfaces)).

Release: v0.6; search v0.9; analytics pages v0.8; graph pages v0.10.

<a id="technology"></a>
## Technology

| Topic | Rule |
|---|---|
| Where | Inside the binary, in the `serve` role. Same port, same version, same access rules as the API. No extra Compose service. |
| HTML | Rendered by the server in Rust with compiled templates (`askama`). Templates auto-escape every value. |
| Charts | SVG drawn by the server. Every chart has a table with the same numbers on the same page, "The numbers"; `?tables=open` draws every such table open. The geometry of a mark is in SVG attributes (`x="0.63%"`, `width="2.07%"`), never in a `style` attribute: the header of [security.md#output](security.md#output) allows no inline style. The forms and their rules: [#charts](#charts). |
| CSS | One file, built from `design/study/system/` tokens and embedded in the binary. |
| JavaScript | One embedded file of about 30 lines: it refreshes the status page every 10 s. No other page loads a script, and every page is complete and correct without it ([#no-script](#no-script)). |
| Copy | A value meant to be copied (the cite line, the signed event, a full id) is selected whole by one click, with CSS `user-select: all`; no script and no copy button. |
| URLs | Every state is a URL: filters, sort, page, tab, view. A page can be bookmarked, shared and copied into a script (the parameters equal those of the API). Each thing has one URL ([#pages](#pages)). |
| Time | The server does not know the time zone of the reader, and no script asks for it: every time is UTC and says so ([#conventions](#conventions)). |
| Third parties | None. No CDN, no web font, no remote image, no analytics. The page never sends a request to another host. |
| Toolchain | No Node. One language, one test harness on real engines. |
| Accessibility | Target WCAG 2.2 AA ([#accessibility](#accessibility)). `axe-core` checks the demo snapshot at each release ([#demo](#demo)). |
| Speed | A budget per page: bytes, requests, reads ([#speed](#speed)). |
| Size | About 4,700 lines of Rust and templates at v0.6 (estimate, [What arrives when](#releases)). |

Why server HTML: the interface can never be a different version than the API, it works through a slow SSH tunnel and in a terminal browser, and the static demo is a copy of files.

<a id="no-script"></a>**No script on a public page.** What the rule costs a reader, and what the page gives in its place:

| Without script a reader has no | The page gives |
|---|---|
| exact value under the finger on a chart (a `<title>` needs a pointer) | a direct label on the last, the largest and the smallest value of a series, and "The numbers" one tap away |
| sort or filter inside the page | one link per sort and filter; the result is a URL |
| copy button | one tap selects the whole value (`user-select: all`) |
| local time | UTC, and on the page of one thing the age against "data as of" |
| zoom on a long series | period links; `since` and `until` in the form |
| page that updates by itself | "data as of"; only the status page refreshes |

The marks of a chart are not focus stops: thirty stops before each table cost a keyboard reader more than they give, and the table has the values.

Release: v0.6.

<a id="data-source"></a>
## Where the pages read

- Every page reads through the query core, like the API. The interface has no queries of its own. Each page ends with links to the equivalent `/v1/…` resource and, where it helps, the SQL view and the CLI command.
- The role status (lag, permits, governor, disk, alerts) is not in ClickHouse. Each role writes one status row (versioned JSON) to PostgreSQL at each governor tick, every 10 s, and `maintain` writes the alert state; `serve` reads them. So the status page works when ClickHouse is down.
- Rule: a page shows only data that a CLI command with `--json` also shows. The CLI and the page read the same core function and the same document ([api.md#documents](api.md#documents)). A page whose document has no CLI twin (the table of [api.md#documents](api.md#documents) says which) links its JSON only.
- <a id="context"></a>The context line under the bar says whose page this is and of when. For an anonymous reader in `public` mode it reads `Example Observatory · a BigBrotr installation · data as of 2027-06-02 10:41 UTC · About`: the name is `[identity] name` of `/v1/meta` (with no name: `A BigBrotr installation · data as of …`), and "About" links to [#about](#about). For a token holder it shows the version and "data as of" (`as_of_ms`), and with the scope `ops` also the configuration hash that `serve` loaded and the verdict; when another role runs another hash (the hash per role of `/v1/config`), it names that role: `census runs 3c1f9a02`. Before the first acknowledged epoch it says `no data yet` in place of "data as of". The footer of every page holds the version, "read-only" and the access mode. Why the name stands in this line: most visits start on the page of one event, author or relay, from a link, and the first question of such a reader is what this site is; one line in one place answers it for every block of the page ([#context-rule](#context-rule)).
- A command that a page prints is written `bigbrotr <command>`, the form of every surface ([cli.md#grammar](cli.md#grammar)).

Release: v0.6.

<a id="access"></a>
## Read-only, and the operator view

- The interface never changes state. It has no form that writes, no configuration editor, no user management. Actions (add or block a relay, backup, prune) go through the CLI ([cli.md](cli.md)). The only POST routes are `/login` and `/logout`.
- The operator view is the status page, the configuration page, jobs and alerts. It needs a token with the scope `ops` in both access modes ([api.md#access](api.md#access), [#words](#words)).
- In `private` mode (the default) every page needs a token. Only `/login`, `/healthz`, `/robots.txt`, the stylesheet, the font files and the icon answer without one ([security.md#public-mode](security.md#public-mode)); `/robots.txt`, the fonts and the icon are added to the list of [api.md#access](api.md#access) by the API plan ([#words](#words)). In `public` mode an anonymous reader sees the public pages. One rule: a page is public exactly when the API route of its document is public ([api.md#access](api.md#access)); `/go` and `/login` follow the home, which reads no document of its own. So the public pages are home, relays, relay pages, the comparison of relays, events, event list, authors, kinds, coverage, statistics, map, search and about; `/rank` is not public, because `/v1/rank` is not. The navigation hides what the visitor cannot open.
- <a id="withheld"></a>**The anonymous reader and the withheld kinds.** The withheld kinds are the encrypted and the restricted kinds together, 14 kinds ([README.md#vocabulary](README.md#vocabulary)). In `public` mode no page lists such events for an anonymous reader, and none shows them per key: these events can be read on the relays, but a page that lists who wrote to whom and when, per author, for any visitor turns public metadata into a ready tool against a person, and the value of an installation does not need it. The rule of their counts (the lead, 2026-12-22): "Counts of withheld kinds are given only over all collected relays together, for a UTC day or month that has ended; never per relay, per author, per id, per coordinate or per tag; never for a narrower window or for the running period; and no count at all when fewer than three relays are collected. The detail per relay is for a token." Reason: with windows of a second, the counts of two relays show who wrote to whom and when, and on a relay of one person a count per day is that person's message volume. A threshold of authors per relay is not used: fake keys pass it. A token holder sees all. What follows for the pages:
  - **Over all relays, ended periods.** The home, the statistics, `/kinds` and the kind page of a withheld kind keep its count for each ended day and month. A period has ended when its last day is not after `cut.as_of`, the last closed insert day: the number is read from a statistics table at that cut, never from the events, so the same page asked again gives the same number until the next insert day is closed. For a later day or month an anonymous reader gets no item of a withheld kind, and a total over kinds of such a period leaves these kinds out.
  - **One relay.** The relay page, the relay list, the comparison and "where it is held" of a kind page give an anonymous reader no number of a withheld kind. A number of one relay, of a pair of relays or of a group of relays (a host, a network, a country) that no kind splits leaves these kinds out or is not given, so that no difference of two numbers gives their count. The events seen in 30 days (also as the sort key) and per day leave them out. So does each count and share of the collection ("on no other relay", the removals, the arrival delay, the first-arrival share, the overlap) whose table can; one whose table cannot is not given. A counter that holds every kind is not given: the events received in 24 h, and `found` and `missing` of a session.
  - **One key.** No number, date, link, title, description, status code or error of a page depends on whether an author, an id, a coordinate or a tag has such an event. The author page counts and dates as if these events were not stored, and a key with only such events is not found, also through `/go` ([#author](#author)). The event list draws no row of a withheld kind and gives no count of one for a filter with a key ([#events](#events)). One such event opened by its id shows the marked form: its metadata and the mark, without content, tags and signature, as a deleted event does, with no number of versions and no link to another version. Opened by its coordinate it is `401` with "listed for the operator only", the same answer whether it is stored or not ([#event](#event)); `/go` answers as the page of its target does.
  - **Fewer than three collected relays.** No count of these kinds at all: with one collected relay a count over all relays is the count of that relay, and with two the operator of one subtracts their own. The kind page of a withheld kind then prints "listed for the operator only" in place of its figures and charts, and every total leaves these kinds out.
  - **The words.** "listed for the operator only" stands in place of a list or a number that is not given (the `missing` word `token_required`). "withheld kinds left out" stands once on the page or in the block of a number that leaves them out (the answer names the kinds in `withheld_kinds`). `anonymous.withheld_kinds` of `/v1/meta` gives the 14 kinds. The words follow the request, never the data: a relay or a key with no such event gets the same words as one with many.
  - **Where the rule lives.** The API plan writes it in [api.md#access](api.md#access) ([#words](#words)); the query core applies it by the class of the caller, and the pages filter no row and hold back no number by themselves.
- The navigation bar holds the mark (a link to the home), the places Relays, Events, Statistics, Coverage, About, then for a token holder Rank (from v0.10) and, with the scope `ops`, Status and Config, and the universal box. Relays has three tabs: List, By country and network ([#map](#map)), Compare ([#compare](#compare)). About is in the bar because it is the one place that says who runs the installation, how a number is counted and what a relay operator can do ([#about](#about)). It has no Authors place: there is no list of all authors, and an author page is reached by its key through the box. Search has no place: the box sends free text to it (v0.9). In `private` mode the bar of a visitor with no session holds the mark alone, the header says `private mode`, and the footer link "operator login" leads to `/login`.
- Login: `bigbrotr open` prints a link `http://127.0.0.1:7070/login?token=…`; the browser opens it once, gets a signed session cookie that survives a restart of `serve`, and lands on `/` with the token gone from the address bar. A form on `/login` takes a token too. A link "operator login" is in the footer. `/logout` clears the cookie and lands on `/`. The rate of tries is in [api.md#access](api.md#access).

Why read-only: a panel that writes is a second product, with strong login, permissions and a second path that changes state. The file plus the CLI is one path that can be versioned and reviewed.

Release: v0.6.

<a id="pages"></a>
## Map of the pages

| Route | Shows | Reads | Data from |
|---|---|---|---|
| `/` | home for everyone: the universal box and the headline numbers | `/v1/relays/counts`, `/v1/stats/events`, `/v1/stats/authors`, `/v1/coverage?by=month`; `/v1/stats/summary`, `/v1/stats/replication` | v0.4 |
| `/go?q=…` | the target of the universal box: a redirect to the page of the input | the resolver of the core | v0.3 |
| `/relays` | relay list with filters, in two views: `view=directory` and `view=collection` | `/v1/relays`, `/v1/relays/counts` | v0.3; checks v0.5 |
| `/relays/compare?r=…&r=…` | two to four relays side by side | per relay `/v1/relays/{relay}` and `/v1/stats/relays/{relay}`; per pair `/v1/stats/overlap?a=&b=` | v0.4; checks v0.5 |
| `/relays/{scheme}/{host}[/path]` | one relay; sub-views by `?view=` (`checks`, `collection`, `sessions`, `docs`) | `/v1/relays/{relay}`, `/v1/stats/relays/{relay}`, `…/-/sessions`, `…/-/checks`, `…/-/nip11` | v0.3; checks and removals v0.5 |
| `/map` | relays by country and network: the second tab of Relays | `/v1/relays/counts?by=country`, `?by=network` | v0.5 (country) |
| `/events/{id}` | one event with its provenance; `{id}` is any id form, an `naddr` or a coordinate | `/v1/events/{id}`, `…/relays` | v0.3 |
| `/events?…` | event list by filter, newest first or by arrival, with the exact count of the filter | `/v1/events`, `/v1/events/count`; a kind at level `skip` answers with `missing` ([api.md#res-events](api.md#res-events)) | v0.4 |
| `/authors/{pubkey}` | one author | `/v1/authors/{pubkey}`, `/v1/events?authors=` | v0.4 |
| `/kinds`, `/kinds/{kind}` | the kinds this installation saw; one kind | `/v1/stats/events`, `/v1/stats/replication`, `/v1/stats/delay`, the documents of q-109 and q-110 | v0.4 |
| `/coverage` | history coverage of the collected relays | `/v1/coverage` | v0.4 |
| `/stats` | the statistics as a catalogue by theme | `/v1/stats` | v0.4 |
| `/stats/{question}` | one statistics question, on one template | `/v1/stats/*` | v0.4; delay, arrival delay on a relay and removals v0.5; the analytics questions v0.8; zaps v0.10 |
| `/stats/summary` | the headline numbers of the home, month by month | `/v1/stats/summary` | v0.4 |
| `/rank` | the ranking: the newest converged run and its keys; the estimate from one key | `/v1/rank`, `/v1/rank?from=` | v0.10 |
| `/about` | this installation: who runs it and from where, how to read a number, what it collects, for relay operators, how to cite, surfaces | `/v1/meta` | v0.3 |
| `/status` | operator status, linked from the context line | `/v1/status` | v0.3 |
| `/config` | configuration, read-only (operator) | `/v1/config` | v0.3 |
| `/login`, `/logout` | token login, session cookie | — | — |
| `/search` | NIP-50 search | `/v1/events?search=`; the index state from `/v1/meta` | v0.9 |
| `/robots.txt`, `/sitemap.xml` | what a crawler may read ([#crawlers](#crawlers)) | the registry, for the relay pages of the sitemap | v0.3 |

Every route of the table arrives at v0.6, except `/search` (v0.9), `/rank` (v0.10) and the statistics pages of later questions, which arrive with their data. A page or a block whose document is not specified yet in [api.md](api.md) is marked "fields provisional" in its section: `/v1/stats/summary` (q-108), the kind registry (q-109), authors per kind (q-110) and `/v1/stats` as the list of the questions are accepted questions of the statistics plan, and their fields are fixed there. A q number in this file (q-108 to q-144) is a question of the question map that the statistics plan (#2285) adds to [statistics.md#question-map](statistics.md#question-map). Five accepted improvements have no q number: I1, the summary of a month and kind in the replication document (events, the median bucket, the share on one relay); I2, the p50 and p95 buckets and the events of the month in the delay document; I7, per relay the authors that declare it and its share of the events of the month; I8, relay reach in the group of v0.5; I10, `meaning` and `params` on every statistics document. No page draws the follow graph ([statistics.md#later](statistics.md#later)). The column "Data from" is the release whose data the page needs. A relay page keeps the relay URL as path segments, as the API does ([api.md#relay-path](api.md#relay-path)); its sub-views are query parameters, so a relay path can never be read as a sub-view. `/relays/compare` cannot be a relay: the first segment of a relay path is `ws` or `wss`.

**One URL per thing.** An event page is `/events/<64 hex>`; a request with `note1…` or `nevent1…` answers `308` to it. An author page is `/authors/<npub>`; hex and `nprofile1…` answer `308` to it. The relay hints of `nevent1…` and `nprofile1…` are not used: no request leaves the host. Each public page names its URL in `<link rel="canonical">`, without the parameters that only change the view. Why: one link to share and one cache entry per thing.

**Permalinks.** A statistics page of a table kept per insert day prints its URL with the cut, `/stats/events?period=month&since=2026-12&until=2027-05&as_of=2027-06-01` ([api.md#cut](api.md#cut)). An event page prints its URL at an instant, `/events/<id>?at=<instant>`: presence is "at the instant `at`" ([api.md#conventions](api.md#conventions)).

**Links.** A thing is a link wherever a page names it: a relay URL to its relay page, an npub or a name to its author page, a short id to its event page, `kind 1` to its kind page. A count links to its rows when a bounded read exists: "reactions 31" on an event page to `/events?%23e=<id>&kinds=7`, "Events seen, 30 days" on a relay page to `/events?relay=…&since=…`, a kind row of a statistic to `/events?kinds=K&since=…&until=…`. A count with no bounded read (a bucket of the replication histogram, the gone events of a relay) names its SQL view or recipe in place of a link. For an anonymous reader a count of a withheld kind has no link to its rows ([#withheld](#withheld)).

**Breadcrumb and pages.** A statistics page says where it is in one line, `Statistics › Spread and dependence`; a sub-view of an event says `Event 9d2d…f06b › absent relays`; the sub-views of a relay are tabs. A list pages by the cursor of the API: "Next page", and on every page after the first "First page"; the three page sizes are links (`50 · 100 · 500 rows`).

Release: v0.6; the analytics pages v0.8; search v0.9; zaps and the ranking page v0.10.

<a id="home"></a>
### Home: the universal box and the headline numbers

One home for every visitor. In one screen it answers: what this page is, how large and how alive the network is as this installation sees it, what changed, and where to go. In order: the title "The Nostr network as this installation sees it"; the universal box; four tiles for the last complete month (six from v0.5); one line for the last complete day; the coverage of the month; "What changed"; four entry points. Below the first screen: the events per day of the last 30 ended days, and the events of the month by family.

```text
http://localhost:7070/
Example Observatory · a BigBrotr installation · data as of 2027-06-02 10:41 UTC · About
The Nostr network as this installation sees it
Open an event, an author, a relay or a kind
[ Event id, npub, relay, kind or #hashtag                                                     ] Go
Events seen, 2027-05          Keys that signed an event, 2027-05   Relays up, now                                               Relays seen holding a note, 2027-05
58.2 M  ▂▃▃▄▅▅▆▆▇             431,877  ▃▃▄▄▄▅▅▅▆                   1,301                                                        3 to 5
+4.0 % on 2027-04 (56.0 M)    +2.1 % on 2027-04 (423,004)          of 1,482 collected on 1,103 addresses and 58 CDN addresses   median · 30.6 % of notes on one relay only
1,993,155 on 2027-06-01       212,400 wrote a note · 38,100 new    flaky 61 · down 120                                          5 relays were seen holding half of all events, 41 holding 90 %
2027-06-01: 1,993,155 events · 61,204 keys signed an event
Coverage of 2027-05: 1,301 of 1,604 collected relays covered the month · 151 partly · 96 refused · 11 paused · 45 not asked · complete to 2027-06-01
What changed since 2027-05-25
  wss://relay.example.com has not answered for 3 d (it held 4.1 % of the events of 2027-05)
  Long-form articles (NIP-23): 41,200 in 2027-05, +38 % on 2027-04 (29,900)
  2027-04 now counts 56.0 M events, 1.2 % more than a week ago (55.3 M)
Relays: find and compare · Statistics: 31 questions in 9 themes · Coverage: what was asked, and what was not · About and method
```

The tiles. Each value is a field of one document; the page computes nothing.

| Tile | Label | Value | First line under it | Second line under it | Small series | Reads | Data from |
|---|---|---|---|---|---|---|---|
| 1 | Events seen, 2027-05 | the events of the month (`/v1/stats/events`, `period=month`) | the change on the month before, with its value (q-108) | the events of the last complete day (`period=day`) | 13 months (q-108) | `/v1/stats/events`, `/v1/stats/summary` | v0.4 |
| 2 | Keys that signed an event, 2027-05 | the authors of the month (`/v1/stats/authors`, `period=month`) | the change on the month before, with its value (q-108) | the keys that wrote a note (q-110) and the new keys (q-111) | 13 months (q-108) | `/v1/stats/authors`, `/v1/stats/summary` | v0.4 |
| 3 | Relays up, now | the collected relays with health `up` | "of N collected on A addresses and C CDN addresses" | `flaky` and `down` with their lens | none; 30 days with q-120 | `/v1/relays/counts?by=health` | v0.3; series v0.5 |
| 4 | Relays seen holding a note, 2027-05 | the median bucket of kind 1 | the share of notes on one relay only | the relays that were seen holding half and 90 % of the events (q-112) | none | the summary of `/v1/stats/replication` (I1); q-112 | v0.4 |
| 5 | First live arrival of a note, 2027-05 | the p50 bucket of the delay of kind 1 | the p95 bucket | the notes with a live arrival | none | `/v1/stats/delay` with its summary (I2) | v0.5 |
| 6 | Gone with no cause, 2027-05 | the share with the cause `unexplained` | the count, of the ids asked again | the relays audited | 13 months | the removals over all relays (q-118) | v0.5 |

The values of tiles 1 to 3, the line of the last complete day and the coverage line read documents that `api.md` has today (the question `authors` under its earlier name, [#words](#words)). The rest comes from the statistics plan (#2285), each from a table or view that it names: the change and the later value of a month from the headline log (`bb.headline_log`: per name and period `value`, `relays_covered`, `relays_collected`, `low_coverage`, written once per closed insert day); the keys that wrote a note from `author_volume_month` (the `authors` of kind 1), the new keys from `author_cohort` (class `flow`, key `new`); the series of tile 3 from `relay_census_day` (the dim `health`, value `up`: `relays`, `addresses`, `addresses_cdn`); tile 4 from `bb.replication_summary` (the median bucket, `one_relay_share`) and `bb.relay_cover` (`position`, `share_cum`); tile 5 from `bb.delay_summary` (the p50 and p95 buckets, `events_live`); tile 6 from `gone_month` (`unexplained_audited` of `audited`, `unexplained`, `relays`). Fields provisional: the document `/v1/stats/summary` that carries them to the page, and the source of two lines of "What changed" (a relay that went quiet or came back; a kind or a family that moved), which the log does not hold. A tile, a line or a series whose document does not exist is not drawn.

- **The period is in the label.** The number is of one month; a label "Events" with "58.2 M" under it is read as a total. The month is the last complete one because every denominator of the product is a month ([api.md#denominators](api.md#denominators)).
- **"seen" is in the label of tile 1.** A tile is the part of a page that is quoted and photographed alone, so one word travels with the number. Whose view it is stands in the context line ([#context-rule](#context-rule)).
- **"Keys that signed an event", not "active authors".** A reader of a home reads "authors" as people, and a zap server or a relay monitor signs events too. The line under it gives the count that is nearer to people.
- **A change shows both values**, `+4.0 % on 2027-04 (56.0 M)`: a percent alone cannot be checked, and a phone has no hover. No change is printed against a running period. When the document flags either month with `low_coverage`, the line reads `2027-04: 56.0 M, low coverage` and has no percent: the difference of two months read from different shares of the relays is mostly the collector. The page uses the flag of the document and adds no mark of its own.
- **Tile 3 counts the health word `up`.** The registry is free to read, so this tile is of the minute; every other tile is as old as "complete to". "Known" relays are not on the home: the largest count of the registry is the one that says least, and it stands on the relay list as a choice of scope.
- **The coverage line** uses the words of the coverage resource ([api.md#res-coverage](api.md#res-coverage)); its parts add up to `relays_collected` of that month, which counts every relay collected at any time from the start of the month to the cut ([statistics.md#coverage](statistics.md#coverage)) and so can be larger than today's collected relays. The same five parts are drawn as one meter beside it.
- **"What changed"** holds at most five sentences, each with its two values and one link. It prints the changes that the summary document lists (a relay that held more than 1 % of the events of the month went quiet or came back; a kind or a family moved by more than its threshold; the coverage of a month fell; a past month now counts more than 1 % more). The thresholds are fields of the document. With none: "No change passed a threshold this week."
- **Below the first screen.** Events per day of the last 30 ended days, as columns (`/v1/stats/events` with `period=day`). The events of the month by family, as a ranked list: the six largest families and "others", each with its count, its share and its change (`group=family`, q-109).
- **The withheld kinds.** Every count of events and of keys of the home is over all collected relays, for a month or a day that has ended, so it holds the withheld kinds. Two cases leave these kinds out for an anonymous reader and say so ("withheld kinds left out"): a sentence of "What changed" about one relay, and every number when fewer than three relays are collected ([#withheld](#withheld)).
- The context line carries the verdict of `/v1/status` ("status ●ok") for a token with the scope `ops`, linked to `/status`; an anonymous reader in `public` mode sees no status.
- On a new installation, before the first complete insert day, the page says "The overview appears after the first complete insert day (expected 2027-06-03 00:30 UTC)", and a token with the scope `ops` sees the first-start list of [Status](#status) in its place.
- On a phone the tiles are rows (the label at the left, the value at the right, the change under them), in the order of the table.

The universal box sends `GET /go?q=<input>`. The resolver of the core decides the target. `serve` answers `303` to the page of the target, `200` with the choice page when an input names two things, and `404 not-found` with the forms it tried when nothing matches; a secret key gets `400 invalid-filter`, and the answer never echoes the input. The placeholder of the box is "Event id, npub, relay, kind or #hashtag", and the one line under it "Never paste a secret key (nsec)."; the page that an unknown input gets lists every form.

| Input | Target |
|---|---|
| 64 hex characters | the event page when `id_index` has the id; the author page when an event of that pubkey is stored; a choice page when both are true; "not found here" otherwise |
| `note1…`, `nevent1…` | the event page |
| `naddr1…`, `kind:pubkey:d` | the event page of the current version of that coordinate |
| `npub1…`, `nprofile1…` | the author page |
| `ws://…`, `wss://…`, or a bare host name (it has at least one dot; one word without a dot is text) | the relay page of the canonical URL (`wss://` is assumed for a bare host); "not known here" with the URL rules that applied when the relay is not in the registry |
| `kind 1`, `kind:1`, or a whole number from 0 to 65535 | the kind page `/kinds/1`: a bare number is never useful as search text |
| `#nostr` | the event list with the tag filter, `/events?%23t=nostr` |
| `name@example.org` (a NIP-05 name) | never resolved: a lookup would be a request to a host that a stranger chose ([security.md#output](security.md#output)). Before v0.9 the page of the accepted forms, with the line "A NIP-05 name is not resolved: BigBrotr never asks another host. Paste the npub."; from v0.9 the search of the stored profiles for that text, headed "Profiles that state this name (as written, not checked)" |
| `nsec1…` or 64 hex characters typed after "nsec" | refused with `400 invalid-filter` and "this looks like a secret key: never paste it anywhere"; the input is not stored, not logged and not echoed |
| anything else | the search page from v0.9, which says "search off" and lists the accepted forms when `search` is `disabled`; before v0.9, a page that lists the accepted forms |

The request log holds the route template, never the query string, so nothing typed into the box is logged.

Release: v0.6; tiles 5 and 6 with the data of v0.5.

<a id="status"></a>
### Status (operator)

The operator screen, at `/status`. At the top the verdict, then the first screen of `bigbrotr status`, then its parts. Every threshold shown is the one in [flow.md](flow.md); the page reads it, it does not restate it. `bigbrotr status` prints the same document ([api.md#res-status](api.md#res-status)).

| Part | Content | Source |
|---|---|---|
| First screen | the lines of the first screen of `bigbrotr status`, in its order: the verdict with its first reason (the name of an alert or a warning of [flow.md#alerts](flow.md#alerts)) and its fix; the setup line (`backup none · notify off · heartbeat off`, only the gaps; it never sets the verdict); the version line; collect, census and maintain, each with its state mark; `seen` (the events and sightings that collect has written since the first start, the relays that gave a sighting, the new events of today and of yesterday); history; traffic (only with `transfer_per_month`); disk; backup; memory (only when a service is above 90 % of its limit); alerts; notify | status rows, `alert_state`; `seen` of the status document |
| Collect | the lag per stage (socket → admitted; admitted → epoch closed; epoch → chain acknowledged; acknowledged → derived; total receive → queryable; with the alert rule); the governor (history credit and its trend; each input with its two thresholds, halve and zero); the write chain (chain time per epoch, repeated bodies, dedupe map hit rate, read pauses in the last 10 min); live sockets, history sockets (NIP-77, paged REQ), ids waiting for a body, open sessions and those ended in the last hour by status, oldest open history window, hot partitions; the memory of each service (budget and share; the reading is cgroup `memory.current`, not RSS; `oom_kill` since start) | status row of `collect`; status rows |
| History | what holds the history credit; the history download rate; the host that sets the end | status row of `collect` |
| Relays | relays paused (rate limit) and relays that refuse this installation ([census.md#refusals](census.md#refusals)); relays collected by the daily revisit only (beyond the live budget or the per-address cap); the relays in backoff, each with its reason | status row of `collect` |
| Census | round, relays checked with their addresses, health counts, candidates waiting, local outage guard (canary relays), NIP-66 publishing state | status row of `census` |
| Disk | used and free on the data volume; the engine refusal and the collection and history guards in bytes ([flow.md#disk](flow.md#disk)); growth over 7 days; days until the history guard (estimate) | status row, ClickHouse system tables |
| Backup | backup (last, increment size, next), last `backup verify` | status row of `maintain` |
| Maintain | scrub cycle, derived rebuilds (insert days marked), statistics complete to, clock offset; from v0.9 the text index: state and progress, and after a stop for memory the reason, the text of the largest part, the ClickHouse share and the fix ([config.md#search-guard](config.md#search-guard)) | status row of `maintain` |
| Roles | the last status row of each role: state, since, last sign of life | status rows |
| Alerts | each alert with its rule, the current value, its severity and its state; resolved in the last 24 h; `notify: on|off, heartbeat: on|off` with the last delivery of each, never the URLs | `alert_state` ([flow.md#alerts](flow.md#alerts)) |

**The order.** The first block is the first screen of `bigbrotr status`: the same lines, in the same order, with the same words ([cli.md#status](cli.md#status)). The parts follow in the order and with the names of `status <part>` (collect, history, relays, census, disk, backup), each with an anchor (`/status#disk`).

**What differs from the terminal, and only this.**

1. When the verdict is not `ok`, the line `alerts` leaves its place and stands directly under the verdict, as a block with each firing alert, its value and its `fix` command. The question of the operator is "what must I do", and on a page its answer is never far down. The other lines keep their order.
2. The page has three blocks that are no part of their own in the terminal: maintain, roles, and the alerts in full with those resolved in the last 24 h.
3. An alert name links to its documentation anchor, a relay to its page, and a `fix` command is selected whole by one click.
4. The title of the tab carries the verdict (`fail · CollectionPaused · Status`), so a pinned tab shows it.
5. The page draws no chart of the past: the status rows hold the last state only.

A block whose source row is stale (its role has no heartbeat for 3 ticks) shows the last values of that row with their time and the words "no sign of life since T" ([#states](#states)); so with collect stale the disk block shows the last measured disk values with their time.

How it reads: if receive → queryable grows, the stage at fault is the one that grows. The admitted → epoch segment is always about the epoch (2 s). The history credit is the only knob the system turns by itself.

The page refreshes by polling every 10 s with the embedded script, which replaces the content and sets the title of the tab. The rate equals the governor tick: a faster refresh shows no new data. The head of the page says "refreshes every 10 s · pause"; "pause" is the link `/status?refresh=off`, a page that loads no script and says "refresh paused · resume" (content that updates by itself needs a way to stop it, WCAG 2.2.2). A refresh never takes what the reader holds: the script skips a tick while the focus is inside the content or text is selected there, and it keeps each open disclosure open. Without JavaScript the page stays valid and the user reloads by hand.

First start. In the first minutes of a new installation the summary is a list of checks, not a dashboard of zeros. The same text comes out of `bigbrotr status`.

```text
http://localhost:7070/status
Welcome. Collection has started.                         started 26 s ago · refreshes every 10 s
No events stored yet. Live subscriptions are open; the first events usually arrive within seconds
and become queryable about 2 to 4 s after they arrive (one write epoch plus indexing).
 ✓ ClickHouse reachable · migrations applied · users reader and reader_public exist
 ✓ PostgreSQL reachable · migrations applied · relay registry has 50 relays (seed list)
 ✓ collect running since 10:41:04 UTC · memory 1.64 GB of 7 GB (bigbrotr.toml; the computed need 6.1 GB, rounded up)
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

Two views of the one list, chosen by `view`. **Directory** answers what a relay offers, for a person who chooses a relay: does it answer, how fast from here, does it take writes, does it keep events, who writes there. **Collection** answers what this installation has from it. An anonymous reader opens on `view=directory`, a token holder on `view=collection`.

```text
http://localhost:7070/relays?view=directory&scope=collected&network=clearnet,tor&sort=reachable_share
Relays   List · By country and network · Compare
1,482 collected on 1,103 addresses and 58 CDN addresses · 21,604 known on 11,870 addresses and 476 CDN addresses
1,184 candidates · 27 aliases · 9 paused (rate limit) · 3 refuse this installation
Tor · NIP-77 tested · Search (NIP-50) · Paid · Largest
view directory|collection · scope collected|known · network clearnet|tor|i2p|loki · health up|flaky|down|unknown
requires auth|payment · NIP 77 tested|42 tested|50 declared|45 declared · [ a host or a name ]   411 match · Export CSV
[ ] relay                      health  reachable, 30 d   open, median 24 h  access         writes          keeps                    declared by      software, NIPs
[ ] wss://relay.damus.io       up      99.2 % of 696 h   88 ms              open           accepted, kept  90 d measured            41,200 authors   strfry 1.0.4 · 11 42 45 50 77
[ ] wss://nostr.wine           up      98.8 % of 690 h   142 ms             auth, payment  not tested      not audited              9,120 authors    nostr-rs-relay 0.9.0 · 11 42
[ ] ws://b4voatfe…ct52c63.onion up     97.1 % of 696 h   1.9 s              open           accepted, kept  365 d declared           212 authors      strfry 1.0.4 · 11 77
[ ] wss://nostr.oxtr.dev       down    61.0 % of 696 h   —                  open           refused         not audited              1,004 authors    strfry 1.0.4 · 11
Compare the ticked relays                                    1–4 of 411 · sorted by reachable, 30 d, then URL · 50 · 100 · 500 rows · Next page →
JSON: /v1/relays?scope=collected&network=clearnet,tor&sort=reachable_share

http://localhost:7070/relays?view=collection&scope=collected&state=active&sort=events_30d
relay                       health  events seen, 30 d  on no other relay, 2026-11, among 1,294 covering  gone with no cause, 2026-11  history covered  last check
wss://relay.damus.io        up      31.4 M             0.4 %                                             0 % of 9.1 M ids             since 2021-01    2 min
wss://relay.nostr.band      flaky   18.6 M             0.2 %                                             0.030 % of 4.4 M ids         history 41%      3 min · timeout 10:35 UTC
ws://b4voatfe…ct52c63.onion up      0.41 M             7.2 %                                             0.00026 % of 0.38 M ids      since 2024-06    4 min
wss://nostr.oxtr.dev        down    0.38 M             9.1 %                                             not audited                  interrupted      5 min · dns, 4th round in a row
```

The line of totals is `counts` of the document, each relay count with its distinct addresses and its CDN addresses beside it (`addresses`, `addresses_cdn`); "411 match" is `matching`. Candidates are not in the list.

**The columns of the directory.**

- "health": the word that the census wrote. The interface does not compute health; API, CLI, SQL and web show the same word for the same relay at the same moment ([census.md](census.md)). Latency never enters the word. Health `unknown` is grey, never red; the title of `down` reads "unreachable from this installation" ([census.md](census.md#life-cycle)). The rule is in the title of the column head.
- "reachable, 30 d" (with the data of relay reach: v0.10 in `api.md` today; the statistics plan #2285 builds `relay_reach` at v0.5, and the pages then have it from the start): the `reach` of the item ([api.md#res-relays](api.md#res-relays)): the reachable share, and under it the hours it rests on ("of 696 h"); the hours with no verdict are in the title ("24 h unknown"). It sorts with `sort=reachable_share`. No column joins this share and a latency.
- "open, median 24 h": `open_p50_ms`, the median of the census `open` checks of 24 h, TCP connect to upgrade. A latency is compared only inside one network, so the column sorts only with one network in the filter; a Tor relay says "tor" under its value and a relay behind a CDN says "edge", because that time is to the CDN edge.
- "access" (fields provisional: the list item has no access field): `open`, `auth`, `payment` or both, from the NIP-11 `limitation` and from what the checks saw.
- "writes" (fields provisional: the list item has no field of the write probe): the write probe as words: "accepted, kept", "accepted", "refused"; "not tested" when the probe is off ([census.md#write-probe](census.md#write-probe)).
- "keeps": the measured retention horizon with the declared one, "90 d measured", "365 d declared", "no limit seen", or "not audited" (q-119: `horizon_s` and `declared` of `bb.retention_horizon`; fields provisional in the list item).
- "declared by": the authors whose current kind 10002 lists the relay, seen there or not (I7 and q-116: `authors` of `relay_list_stats`, class `relay`; fields provisional in the list item).
- "software, NIPs": the NIP-11 software and the declared NIPs; a NIP that this installation saw work ([census.md#checks](census.md#checks)) is in the strong weight, and the title of the head says so. The NIP filter uses the tested value for 42 and 77 and the declared value for the others, and says which.
- One line under the relay name, only when true and only for a token holder: "serves direct-message kinds without AUTH" (q-144: a row of kind 4 or 1059 in `restricted_served`; the table also holds kinds 78 and 30078, which are application data and set no flag; fields provisional in the list item). An anonymous reader gets no fact of a withheld kind per relay ([#withheld](#withheld)).
- A column whose field is not in the document of the release is not drawn.

**The columns of the collection.**

- "events seen, 30 d": `events_30d`, the events of the last 30 days seen on the relay.
- "on no other relay": `seen_on_no_other`, the share of the relay's events of the last complete month seen on no other collected relay, restricted kinds left out ([api.md#denominators](api.md#denominators), definitions in [statistics.md#coverage](statistics.md#coverage)). The relays that covered that month, `relays_covered`, stand once, in the column head: the coverage rule is month-wide, so every row has the same number. The title of a cell splits it by whether the author declares the relay (`seen_on_no_other.declared`). When the month has low coverage every cell says "low coverage" next to the number; the number is never hidden.
- "gone with no cause": the events of the last complete month that the relay did not return to an audit, with no removal cause in the record (`removals.unexplained`), as a share of the ids that the audit compared there, with that count (v0.5). Removals for the causes that the NIPs allow are on the relay page, never in this column. A relay with no audit reads "not audited". The column sorts with `sort=unexplained_share`.
- "history covered": a summary of the history sessions of the relay, not of the presence of events.
- "last check": `last_check_ms` and its reason from `last_check_reason`. A relay in a refusal pause shows its last check that ran before the pause, with its age.
- For an anonymous reader every number of events of this view leaves the withheld kinds out or is not given ("listed for the operator only"), and the head of the table says once "withheld kinds left out" ([#withheld](#withheld)). `sort=events_30d` orders by the number that the reader gets, in both views.

**Presets, filters, compare.**

- The presets are links above the filters, each a query that the API accepts: "Tor" (`network=tor`), "NIP-77 tested" (`nip=77`), "Search (NIP-50)" (`nip=50`), "Paid" (`requires=payment`), "Largest" (`sort=events_30d`). A preset "Open, answered all week" is drawn when its filter exists.
- The filters of the API: `scope`, `state`, `health`, `network`, `nip`, `software`, `requires` (`auth`, `payment`), and `q`, a part of a host or of a name. Filters for writes and for "keeps" arrive with their fields.
- The directory is sorted by `reachable_share` from v0.10, and before by `events_30d`. The example above shows the columns of v0.10.
- Each row has a box to tick; "Compare the ticked relays" is a GET form to [#compare](#compare), for two to four relays. It needs no script.
- "What the columns count" is one closed disclosure under the table, with the definition of each column.
- "Export CSV" returns the same page as `text/csv` (`format=csv`), with the columns of the view.

**Words and states.**

- A list may shorten a long host in the middle (`b4voatfe…ct52c63.onion`); the title of the cell and the link keep the full URL.
- State words are `active`, `dormant`, `alias`, `blocked`; health words `up`, `flaky`, `down`, `unknown`. Refusals follow the one rule of [census.md#refusals](census.md#refusals): "paused (rate limit) until …" in "last check" beside the health word for a run shorter than 7 days; "refuses this installation since …" in place of the health word from 7 days; "blocked by the CDN's bot protection since …" for a run of HTTP 403 with `cf-mitigated`. A `dormant` relay shows its reason: "dormant (down since …)" or "dormant (refused since …)".
- One rule is added at read time, in the query core, so every surface applies it the same way: when the census does not run, or the newest evidence of the relay is older than 3 × its longest interval (the census fell behind; the rule, the evidence and the intervals are defined in [api.md#conventions](api.md#conventions)), the health reads `unknown`, beside the time of the relay's last check (`last_check_ms`). A stale `up` never shows as current.
- Before v0.5 the census runs only the `open` and `read` checks: software, declared NIPs, access, writes and country show "—" with "not checked before v0.5 data".
- On a phone each relay is a block: its name and health, then the facts of the view with their labels, then its box.

Release: v0.6; the column "reachable" with relay reach (v0.10); "access", "writes", "keeps", "declared by" and the flag with their fields.

<a id="relay"></a>
### Relay page

One page for two readers. A person who chooses a relay asks: does it answer, how fast from here, does it take writes, does it keep events, who writes there. The operator of the relay asks: how does this installation see my relay, what does it ask of it, how do I limit or block it. The page answers first, then gives the detail in tabs. A relay without history sessions is "not asked", not "empty".

```text
http://localhost:7070/relays/wss/relay.damus.io
Relay wss://relay.damus.io
active · up · clearnet · collected: live and history · known since 2024-03-11 · aliases /nostr /inbox
Reachable 99.2 % of 696 h in 30 days · open 88 ms (median, 24 h) · open to read and write · 31.4 M events seen in 30 days · declared by 41,200 authors
Reachable, 30 d  99.2 % of 696 h measured   Open, median 24 h  88 ms · read 131 ms   Events seen, 30 d  31.4 M   Keeps  90 d measured · declared 90 d
Summary · Checks · Collection · Sessions · Documents
```

| Part | Content | Reads | Data from |
|---|---|---|---|
| Title and facts | URL; one line: state with its reason, health, network, collected or not, known since, aliases, "same host also as <twin>"; the refusal words of [census.md#refusals](census.md#refusals) with the pause in force when they apply; the alert facts about the relay | `/v1/relays/{relay}`: `state`, `state_reason`, `health`, `collected`, `aliases`, `twin`, `discovered`, `refused`, `alerts` | v0.3 |
| Answer line | one sentence: the reachable share with its hours, the open median, the access, the events seen in 30 days, the authors that declare it; a part whose field has no data is left out | the fields of the fact sheet | v0.3; reach v0.10 |
| Figures | Reachable, 30 d · Open, median 24 h · Events seen, 30 d · Keeps; before reach has data the first figure is "Open success, 7 days" with its counts | `reach`, `open_success`, `latency`, `collection`; q-119 | v0.3; v0.4; reach v0.10 |

The tabs are `?view=`; the Summary is the page without the parameter.

| Tab | Block | Content | Reads | Data from |
|---|---|---|---|---|
| Summary | Fact sheet | six groups. **Reach**: the reachable share with its hours, the open and read medians of 24 h, the place among the relays of its network (q-121), and once "measured from AS 24940, area u0, IPv4 and IPv6" (`latency.vantage`). **Access**: `open`, `auth` or `payment`; the write probe as three facts (retained, accepted, stored) or "not tested"; the NIP-11 limits. **Keeps**: the measured retention horizon (q-119) beside the declared `retention`; the share gone with no cause, of the ids audited. **Holds**: events seen in 30 days; the share on no other relay; the share of new events that it delivered first (q-117). **Who writes there**: the authors that declare it (I7); the share of its events from them (`declared_share`). **Software**: software and version, NIPs declared and tested, the country, or "behind CDN <provider>" | `/v1/relays/{relay}`, `/v1/stats/relays/{relay}` | v0.3 to v0.5 |
| Summary | Health, 30 days | open and read, daily median; a strip of the rounds of each day by outcome: answered, `limited`, failed, refused and unknown; days with no round grey ("census stopped: unknown"); open success in 7 days as counts (attempted, ok; `limited`, refused and unknown left out) | `health_days` (`relay_health_day`), `open_success` | v0.5 |
| Summary | Events seen, 30 days | events seen on this relay per `created_at` day (`relay_day`) | `collection.days` | v0.4 |
| Summary | On no other relay | the share of its events of the last complete month seen on no other collected relay, "among 1,294 relays that covered 2026-11", split by whether the author declares the relay; for a month older than 30 days, "other relays may have held these events before their retention" | `collection.seen_on_no_other` | v0.4 |
| Summary | For the operator of this relay | what this installation is to the relay, below | `live`, `received`, `latency.vantage`; `[identity]` of `/v1/meta` | v0.3 |
| Checks | Latest checks | one row per check type with status, reason and detail; `open` with its phases (DNS apart, TCP, TLS, upgrade), the family and the TCP outcome of each family; host-level checks marked "shared by the host"; an address in the CDN ranges as "behind CDN <provider>", with no country and its ASN as "edge network"; the write probe as three facts or "write probe off"; then every check of 30 days | `…/-/checks` | v0.5 |
| Collection | Removals | per month: events gone by cause (retention, superseded, deleted, expired, not classifiable, unexplained), events back, ids audited, the unexplained share or "not audited"; the NIP-11 `retention` that the relay declares beside the `retention` count; the view of the gone events (`bb.transition`) | `/v1/stats/relays/{relay}` | v0.5 |
| Collection | Arrival delay on this relay | per month, the delay of the first live arrival on this relay behind the first live arrival anywhere, in milliseconds, for authors that declare the relay; the head says once "measured from this host" | `/v1/stats/relays/{relay}`: `arrival_delay` | v0.5 |
| Collection | History coverage | one band per method (`req`, `neg`) on the `created_at` axis, coloured by session result; the gaps left empty with the legend "never asked = unknown, not empty"; the percentage next to the band | `…/-/sessions` (v0.3 data); `/v1/coverage?relay=` (v0.4 data) | v0.3; v0.4 |
| Collection | Spot checks | the two rates of the spot checks per month, each with its counts and `not_checkable` beside it; "fewer than 20 answers" in place of a rate | `/v1/stats/spot-checks?relay=` | v0.8 |
| Collection | Deletion compliance | per month: targets told, still served, still announced, removed, unknown | `/v1/stats/deletion-compliance?relay=` | v0.8 |
| Collection | Selective absence | per kind: expected, missing as never or refused and as removed, with denominators; the author cells that pass the thresholds, each with the list of other explanations; the relay's stated limits | `/v1/stats/selective-absence?relay=` | v0.8 |
| Sessions | Sessions by status, 7 days | a table method × status with the meaning of each status (`inconsistent` and `refused` included); then every session | `…/-/sessions` | v0.3 |
| Documents | NIP-11 document | declared NIPs beside tested NIPs; `limitation` and `retention` as the relay states them; the current document as escaped text, the time fetched, a diff against the previous version | `latest.nip11`, `tested_nips`; `…/-/nip11` | v0.5 |

Four rows of the fact sheet come from the statistics plan (#2285): the place among the relays of its network (q-121, a read of `relay_reach` of the window), the measured retention (q-119, `bb.retention_horizon`), the first-arrival share (q-117, `arrived_first` of `arrived_live` in `relay_first`) and the authors that declare the relay (I7, `authors` of `relay_list_stats`, class `relay`). Fields provisional: their names in the relay document. A row whose field does not exist is not drawn.

- **One number for "is it reachable".** The headline is the reachable share of `reach`, with the hours it rests on. The open success of 7 days and the rounds per day are its detail, in "Health, 30 days". Before reach has data the answer line starts with the health word, and the first figure is the open success of 7 days.
- **Why tabs.** The Summary reads two documents, besides `/v1/meta`, which every page reads for its context line and `serve` keeps in memory. A page with every block reads six, and ten at v0.10, each against the anonymous quota ([api.md#access](api.md#access)), and it is twice as long on a phone.
- **For the operator of this relay.** The block speaks to the person who runs the relay:

```text
For the operator of this relay
This installation reads the relay as  bigbrotr/0.6.0 (+https://bigbrotr.com/operators)
In the last 24 h: 1 live socket · 0 history sockets · 45 checks · 1,110,526 events received
What it asks, how often, and how to limit or block it: bigbrotr.com/operators
Contact of this installation: ops@example.org
```

  The second line is `live`, `latency.checks` (the census checks of 24 h) and `received.last_24h` (what the relay sent, repeats of known events included). For an anonymous reader the line ends after the checks: `received` counts every kind over 24 h and is not given ([#withheld](#withheld)). The contact is `[identity] contact`; with none set the line is not printed. With a refusal in force the block opens with the refusal line and "The pause is respected: no request until 11:12 UTC."
- **The withheld kinds.** For an anonymous reader the page has no number of a withheld kind, and every number of the record leaves these kinds out or is not given: the events seen in 30 days and per day, "on no other relay", the removals, the arrival delay and the first-arrival share. The page says so once, under the answer line: "withheld kinds left out"; a number that is not given reads "listed for the operator only". The Sessions tab draws no `found` and no `missing` ([#withheld](#withheld)).
- The place a network time was measured from stands once, in the Reach group. Health and the events seen say no more of whose view they are: the context line says it ([#context-rule](#context-rule)).

The page of an alias shows "alias of <relay>" with the link and the date of the test, and nothing else.

A known relay that is not collected (`collected: false`: it is not `active`, `[collect] relays` is a list that does not name it, or collect is off) shows the census parts (title and facts, the Reach, Access and Software groups, health, the Checks and Documents tabs) and says "not collected" on every block of the record (the Holds and Keeps groups, events seen, the Collection and Sessions tabs). A relay that no census round checks (outside a `[collect] relays` list) says "not measured by this installation" on the census parts too.

Release: v0.6; the blocks of v0.8 with their data; reach v0.10.

<a id="compare"></a>
### Comparing relays

`/relays/compare?r=<url>&r=<url>` puts two to four relays side by side. It is the third tab of Relays, and the target of the compare form of the relay list.

- One column per relay, one row per fact, in the six groups of the fact sheet of [#relay](#relay). Each number keeps its own base ("99.2 % of 696 h").
- Under the table, per pair, the overlap in words: "70.8 % of the events of relay.damus.io are also on nos.lol; 79.3 % the other way", from the stored pair (`a` and `b` of `/v1/stats/overlap`). A pair outside the stored set says "not in the stored set" and names SQL recipe 13.
- The health strips of 30 days, one under the other on one time axis.
- A latency row is shown only when every relay is on one network; else the row says "not compared across networks".
- For an anonymous reader each cell is the cell of the relay page: no number of a withheld kind, and the overlap of a pair leaves these kinds out or is not given; the page says "withheld kinds left out" once, under the table ([#withheld](#withheld)).
- A relay that is not in the registry has its column with "not known here" and the URL rules that applied. With one relay, or more than four, the page says how many it takes and shows the list link.
- The page reads, per relay, `/v1/relays/{relay}` and `/v1/stats/relays/{relay}`: the documents of `bigbrotr relay show` and `bigbrotr stats relay`. It has no document of its own.
- On a phone the table scrolls sideways with its first column fixed; two relays fit.

Release: v0.6.

<a id="event"></a>
### Event page

The page that no other Nostr tool gives: one event, whether it is where its author says they write, which relays had it, when each one first had it, with which proof, and whether a relay did not return it when asked again.

```text
http://localhost:7070/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b
Event · kind 1 (text note)   id recomputed ✓  signature ✓  level: full   note1n5ku2g4lx5m8…p4sp9yzg7
On 3 of the author's 4 write relays (their kind 10002 of 2026-10-01, the list of that time stored here) · absent as of 2026-12-01 on 1: wss://nostr.example.org
Of 1,482 collected relays, at 2026-12-02 10:42 UTC: served by 24 · announced by 2 · absent at the last check on 1,204 · not asked 230 · unknown: refused 14 · cannot be proved 8
< 2 s first live sighting after created_at · 1 relay did not return it when asked again (no cause in the record) · cited by 14 notes · reactions 31 · reposts 3 · zaps 2
Content (plain text · links not followed)
  mara · npub1wj67tmnqhygm8…q7gemf6 · mara@example.org (as written, not checked)
  Ran the relay overlap numbers again on last month. …
  created_at 1795874591 · 2026-11-28 14:03:11 UTC · tags: t ×2
Signed event (exactly as stored) · one click selects it
Provenance timeline: x = time after created_at, log scale · live sightings
Seen on 26 relays: served 24 · announced 2 · first seen per relay and method
relay                     presence  method  first seen (UTC)           after created_at  later                  session
wss://relay.damus.io      served    live    2026-11-28 14:03:11.412   < 2 s             —                      81204331
wss://relay.nostr.bg      served    req     2026-11-28 17:05:02.118   found by history  —                      81266012
wss://nostr.oxtr.dev      announced neg     2026-11-30 18:01:44.530   listed by NIP-77  —                      81402118
Absent at the last check: 1,204 relays · list them with their proofs       Unknown: 252 relays · list them with the reason
Not returned when asked again: 1 relay
wss://relay.snort.social  served 2026-11-28 14:03:11 · not returned 2026-12-02 15:10 (audit, session 81630044) · transition gone · no cause in the record
JSON: /v1/events/9d2d…f06b · /v1/events/9d2d…f06b/relays   SQL: bb.sightings_of(id = '9d2d…')   CLI: bigbrotr event 9d2d…f06b
```

- The first line after the title answers the question a person has first: is the event on the relays where its author writes? It reads `write_relays` of the event document ([api.md#res-event](api.md#res-event)): the author's kind 10002 version that held at the event's `created_at`, never the current list. It names that version with its date, says that only the versions stored here count, and names each declared relay where the event is `absent` (with its date, "absent as of D") or `unknown`. Without a stored version for that time it says "the author's relay list of that time is not stored here".
- Under the presence line stands a meter of four parts (served, announced, absent, unknown), so that the share that is unknown is seen at once; while relays wait in the history queue, one line says how many: "230 relays not asked yet; the history pass asks them."
- The second line is the presence line in words, with its denominator and its instant: "served by", "announced by", "absent with proof on", "absent at the last check on" (each relay's proof has its own date, `absent_as_of_ms`), then `unknown` split by its reason from `presence.unknown_by_reason` ([api.md#presence](api.md#presence)): "not asked" (`not_asked`), "unknown: refused", "unknown: cannot be proved" (`not_provable`), "unknown: restricted kind" (`restricted_kind`), "unknown: removed here" (`removed`). A reason with 0 relays is not printed. The parts add up to the denominator. The page never says that a relay lacks the event only because it is missing from the list.
- The third line takes each number from one field: "first live sighting after created_at" is `sightings.first_live_ms` minus `created_at` ("no live sighting" when it is `null`; "< 2 s" under 2 s, because `created_at` has whole seconds and client clocks differ by seconds); "relays did not return it when asked again" is `presence.gone`, with its causes from `presence.gone_by_cause` (only `unexplained` has no cause in the record); the counts after it are `references`, each a link to its rows ([#pages](#pages)).
- The timeline has a logarithmic x axis of time after `created_at`, with ticks at 1 s, 1 min, 1 h, 1 d. It shows only `live` sightings: their time is the arrival at this host. `req` and `neg` sightings are in the table as "found by history" or "listed by NIP-77" with their first-seen time, never as a delay.
- "Seen on" is only a heading; it always splits into served and announced. The table lists the served and announced relays; the two links open the absent relays with their proofs (a session or a `gone` transition) and the unknown relays with their reasons. A relay that served the event and did not return it to a later audit is listed under the heading "Not returned when asked again", with its first sighting, the time of the audit that did not get it, and its removal cause; the values `gone` and `back` of the transition are printed as stored. It is one of `presence.gone` and counts as absent. The heading says what was observed: the audit asked and got no event; whether the relay serves it to another reader is not known, and a `back` row can follow.
- "cited by 14 notes · reactions · reposts · zaps" are the exact counts of `references` ([api.md#res-event](api.md#res-event)), through `tags` (`#e`). "Cited by notes" counts kind 1 events that tag the event: replies, mentions and quotes alike.
- Content is plain escaped text. Links are visible as text and not followed. No remote images or avatars: the avatar is generated from the pubkey. Content over 4 KB is cut, with "show all" as a separate URL. NIP-05 is shown as written and never fetched.
- The signed event block shows the event exactly as stored, as escaped JSON text, selected whole by one click ([#technology](#technology)). For `lean` and `meta` it says which fields were not kept.
- A coordinate (`naddr1…` or `kind:pubkey:d`) shows the current version, with "current version of 30023:74b5…:my-post · 4 versions stored"; an older version opened by its id says "replaced by a newer version" with the link.
- In `public` mode an anonymous reader of an event marked deleted, vanished or expired sees its metadata and the mark, without content, tags or signature.
- The author line shows the npub, and the name and NIP-05 from `/v1/authors/{pubkey}`.
- **A deletion request that marks the event.** When `marks.deletion_requested` is true the page says "The author asked to delete this event on 2026-12-04 10:12 UTC (kind 5 event 7a3e…9017). Since then: not returned when asked by 19 relays · still served by 3 · unknown 2." The request is `deletion_request {id, created_at}` of the document; the last sentence is the presence of the page, split at the time of the request. The page says "asked to delete", never "deleted": the event is on the page. A vanish request reads "The author asked to vanish on D" (`marks.vanish_requested`).
- **An encrypted kind.** The content block reads "Encrypted kind. The ciphertext is not kept (level lean). Kept: id, pubkey, kind, created_at, tags, sig, content length 412 B. BigBrotr never decrypts." For a restricted kind one line stands under the presence line: "Relays serve this kind only to the keys it names, so its absence cannot be shown." An anonymous reader who opens an event of a withheld kind by its id gets the marked form, with "listed for the operator only": the page prints no number of versions and no link to another version. By its coordinate an event of a withheld kind gives an anonymous reader `401` with "listed for the operator only", the same whether it is stored or not ([#withheld](#withheld)).
- The footer of the page gives its URL at this instant, `/events/<id>?at=<instant>`, beside the JSON link.

Release: v0.6 ("not returned when asked again" needs `presence.gone`, v0.5).

<a id="coverage"></a>
### Coverage

For the collected relays: what part of the history each relay was asked for, by method, and with which result. One row per relay with a small coverage band on the `created_at` axis, the share covered by an `ok` session, the interrupted and refused windows, and the queue position of the next window. Filters: network, state, method, status. It answers "how much of the past do I really have, and where are the holes". It reads `GET /v1/coverage` with `by=relay` ([api.md#res-coverage](api.md#res-coverage)); a month table at the top reads `by=month`, the same data as `bigbrotr coverage`, with the columns of that resource: collected, covered, partly, refused, paused, not asked; the five parts add up to collected, and a month with `low_coverage` says "low coverage". Each month row starts with the meter of five parts that the home draws for one month, so that the months read as one picture. These months are the denominators that the statistics pages print ([api.md#denominators](api.md#denominators)).

Release: v0.6.

<a id="events"></a>
### Event list

A form with the filter fields (ids, coordinates, authors, kinds, tags, since, until, relay) and the order (newest first, or by arrival), a table of events, a "next page" link with the cursor, and the count with its basis (`/v1/events/count` with the same filter). The URL carries the filter in the API's encoding. A filter over the budget shows the `422` text with the fields to add, as a list of links that add them. With "by arrival" each row shows its arrival time (`arrived_ms`), and the last page keeps a "check for new events" link with the cursor ([api.md#arrival](api.md#arrival)).

- A deleted, vanished, expired or replaced event stays in the list, with its mark (`marks` of the item: "deletion requested", "vanish requested", "expired", "replaced") beside its level. In `public` mode an anonymous reader sees a deleted, vanished or expired item without content, tags and signature, as on the event page.
- A column that would hold one value on every row is not drawn: Author with one author in the filter, Kind with one kind. The filter line prints `since` and `until` as dates ("created from 2026-11-01 00:00 UTC"), with the seconds in the title.
- A filter that selects a withheld kind, from an anonymous reader in `public` mode: no row of that kind is drawn, and the page says "kind 4: listed for the operator only"; the rows of the other kinds of the filter stay. The count holds such a kind only where the rule gives it ([#withheld](#withheld)): the filter names the kind, has nothing else but `since`, `until` or `month`, and its window is whole UTC days that have ended. In every other case the count leaves the withheld kinds out and says so ("withheld kinds left out"): a filter with `relay`, `ids`, `authors`, `coordinates`, a tag or `search`; a narrower window; the running day; a filter with no `kinds`.
- A kind of the filter at level `skip` gets the line "kind 20001 is not collected by this installation (level `skip`)", from `skipped_kinds`; when every kind of the filter is at `skip` the list is not drawn (`items` is `null` and `missing` says "not collected"), never an empty list ([api.md#res-events](api.md#res-events)).

Release: v0.6.

<a id="author"></a>
### Author page

For one pubkey, the page answers the three questions of an author about their own key: where are my events and since when, are my deletions followed, what is kept of me. It answers first, in three lines under the title, then gives the detail. The page may be read by anyone, so it never says "your events".

```text
http://localhost:7070/authors/npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
Author npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
mara · mara@example.org (as written, not checked) · 1,840 events seen · 2023-01-01 to 2026-12-08
Declares 4 write relays (kind 10002 of 2026-12-05). Seen of expected, last 90 days: relay.primal.net 61 of 61 · relay.damus.io 59 of 61 · nos.lol 48 of 52 · paid.example.net not covered
Seen on 37 relays in all. In 90 days: 4 events on one relay only · 2 on no declared relay
Asked to delete 31 events in 90 days: 22 not returned at the last check · 6 still served · 3 unknown
```

Line 1 is `relay_list`. Line 2 is `found_on` and the field of q-142. Line 3 is `deletions` (q-143). A line whose field does not exist is not drawn.

| Block | Content | Reads | Data from |
|---|---|---|---|
| Title and facts | the npub in full; the generated avatar, the name, the NIP-05 name "as written, not checked", the events seen, the first and last `created_at` | `profile` (`current`), `events` | v0.4 |
| Declared relays (outbox check, 90 days) | each relay of the current kind 10002 with its marker, the day since which the author declares it, and `seen` of `expected` as a meter: the author's events of the last 90 days that the relay was expected to hold (declared at their `created_at`, inside its covered windows, above its retention horizon) and was seen holding; when nothing was expected, the reason in words (not collected, not covered, below retention, no events, a read relay) | `relay_list` (`relay_list`, `write_relay_span`, `coverage_span`, `retention`) | v0.4 |
| Where the events are | the ten relays with the most events of this author: relay, events, declared or not, the first insert day of an event of this author from it (`first_insert_day`); then the relays not declared that hold 90% or more of the author's events, only when most of their events come from authors who declare them (`declared_share` at least 0.5): an aggregator or an inbox relay is not listed | `found_on` (`author_relay`, `relay_declared`) | v0.4 |
| Relays per event, 90 days | the author's events of 90 days by the number of relays seen holding them, as a distribution; two numbers: on one relay only, on no declared relay | the field of q-142 | v0.4 |
| Deletion requests and what followed | the latest requests of the author: the request, its targets, and per target the relays that did not return it when asked after the request, those that still served it, and the unknown ones; each target links to its event page | `deletions` (q-143) | v0.8 |
| Events by kind | kind, name, events, storage level of the kind, what is kept | `kinds` (`author_kind`) | v0.4 |
| What is kept of this key | the words below | `kinds`; `levels` in the periods of `collect` and `[identity]` of `/v1/meta` | v0.4 |
| Activity | events per month by `created_at` | `months` (`by_author`) | v0.4 |
| Latest events | a page of the author's events | `/v1/events?authors=` (`by_author`) | v0.4 |
| Profile | the "about" text, the date of the profile version and the number of stored versions | `profile` (`current`) | v0.4 |
| Rank and counts (v0.10) | the measured counts first: followers, muted by, reports received and sent, notes, replies, reactions received, first `created_at`, the cut; then the rank (0 to 100), its position and score, with the run line (cut, seeds and their hash, nodes, with a stored list, with no out-edge, edges, passes, converged; [statistics.md#rank](statistics.md#rank)) and the sentence "an opinion from the point of view of these seeds"; "no ranking: set [rank] seeds, for example your own key", "no converged run yet", "the follow graph is over the memory bound" or "not in the follow graph" in place of a rank; the counts stay | `counts`, `rank` (`author_counts`, `mutes`, `rank`, `rank_runs`) | v0.10 |
| Follows gained and lost (v0.10) | followers gained and lost in the last 30 days, with "only the follow lists this installation stored" | `follows_change` (`follow_span`) | v0.10 |

"declared since" is `declared_since` of an item of `relay_list`; the first insert day is `first_insert_day` of an item of `found_on` (a day, not an instant: the table keeps no first-seen time per author and relay). Two blocks are reads of the statistics plan (#2285) with a cap, and say how many they counted: the relays per event of 90 days (q-142: the latest 2,000 events of the window) and the deletion requests (q-143: the latest 20 requests). Fields provisional: their names in the author document. A column or a block whose field does not exist is not drawn.

**What is kept of this key.** The block states facts of this installation about the kinds of this key, and promises nothing:

```text
What is kept of this key
This installation stores public events that relays serve. It collects by relay, not by author.
Kept in full: kinds 1, 30023, 10002, 3, 0, 5.   Kept without content: kind 7 (level lean).
Withheld kinds (14): listed for the operator only. Of the encrypted kinds the ciphertext is
  not kept (level lean); the id, the time, the tags and the signature are. BigBrotr never decrypts.
A deletion request is stored and marks its targets. The marked events stay in the record of this
installation; an anonymous reader sees them without content, tags and signature.
The operator of this installation: Example Observatory, ops@example.org
```

  The kinds and levels come from `kinds`. For an anonymous reader the line of the withheld kinds is the same for every key: it gives the levels of these kinds in this installation, never the kinds of this key; for a token holder the block names the withheld kinds of this key under their levels, as the other kinds. The last line is `[identity]` and is not printed when none is set. The project handles no removal requests ([product.md#out-of-scope](product.md#out-of-scope)); the contact is the operator's.

- **Words.** "events seen", never "all events of this key": the installation sees a part. "expected", with its three conditions said once in the head of the block. "not returned when asked on D", never "deleted from the relay". "still served on D", never "ignored the deletion": a relay may never have received the request.
- **Withheld kinds.** For an anonymous reader every number and date of the page leaves these kinds out, in the description of the page too, and the page says so once: "withheld kinds left out". The 14 kinds are named the same for every key, in one line of "Events by kind" with the words "listed for the operator only" and no link to their events, so the page never says whether this key has such events. "Latest events" holds none of them. A deletion target of a withheld kind is left out and not counted. A key with only such events is not found, also through `/go`: it gets the page of an unknown key ([#withheld](#withheld)).
- A kind stored `lean` says "counts are exact, content is not kept". A gift-wrap key (`gift_wrap_key`) says to a token holder "every event of this key is a kind 1059 gift wrap: it is in no author statistic"; for an anonymous reader such a key is not found.
- An author with no stored kind 10002: "No relay list of this key is stored here. The outbox check needs one."

Release: v0.6; the deletion block v0.8; rank, counts and follows v0.10.

<a id="kinds"></a>
### Kinds

`/kinds` lists the kinds that this installation saw, and `/kinds/{kind}` is the page of one kind: what it is, how much of it there is, who uses it, where it is held. Every page that names a kind links here.

- `/kinds`: one table from the kind registry (q-109: `name`, `nip` and `family` of a kind, [data.md](data.md) in the statistics plan #2285; shipped with the release as the seed list is): the storage level here, the events of the last complete month, the change on the month before, the keys that signed it (q-110: `authors` of `author_volume_month`, scope `kind`), a small series of 13 months. Sorted by events; a filter by family; `format=csv`.
- `/kinds/{kind}`: the title "Kind 30023 · long-form content · NIP-23"; the facts: family, class, level here ("full", "lean: content not kept", "skip: not collected"). Figures: events of the last complete month with the change; keys that signed it; the median relays seen holding one; the p50 bucket of its first live arrival. Blocks: events per month; keys per month (q-110); where it is held (the ten relays with the most events of the kind; fields provisional: no document gives the relays of a kind); the latest events, as a link to `/events?kinds=K`.
- Reads: `/v1/stats/events?kinds=K`, `/v1/stats/replication?kinds=K`, `/v1/stats/delay?kinds=K`, and the documents of q-109 and q-110. Fields provisional for both.
- A kind at level `skip`: "kind 20001 is not collected by this installation (level `skip`)", and no chart. A number with no name in the registry: the counts, with "no name in the kind registry of this release". A withheld kind, for an anonymous reader: its counts over all collected relays for the months that have ended (events, keys, the series), and "listed for the operator only" in place of "where it is held" and of the link to its events; with fewer than three collected relays the words stand in place of every figure and chart, and in its row of `/kinds` ([#withheld](#withheld)).

Release: v0.6.

<a id="stats"></a>
### Statistics

`/stats` is the catalogue of the questions; each question has one page, `/stats/{question}`, on one template; `/stats/summary` holds the headline numbers month by month. Relay statistics are on the relay page.

<a id="stats-index"></a>**The index, `/stats`.** The questions are grouped by theme, not by release: a reader does not know what a release holds. Each theme has a token: it is the value of `theme` in the list document and the anchor of the theme on the page (`/stats#spread`).

| Theme | Token | Questions |
|---|---|---|
| Size and growth | `size` | events per day and per month and kind (`/stats/events`); the headline numbers over time (`/stats/summary`); events by defining NIP and by family (q-109) |
| Keys and authors | `keys` | the keys that signed an event per day, week and month, with the gift-wrap keys apart (`/stats/authors`); authors per kind (q-110); cohorts and returning authors (q-111) |
| Relays | `relays` | relay reach (`/stats/relay-reach`, v0.10); the relay census over time (q-120); measured retention (q-119); relays by country and network ([#map](#map)) |
| Spread and dependence | `spread` | relays seen holding each event (`/stats/replication`); relays needed to see the events (q-112); overlap between relays (`/stats/overlap`); events seen only inside one group (q-114); relays per author (q-113); concentration (q-115) |
| Speed | `speed` | delay of the first live arrival (`/stats/delay`); which relays deliver first (q-117); arrival spread (`/stats/arrival-spread`, v0.8) |
| Removal and deletion | `removal` | deletion and vanish requests (`/stats/deletions`); events gone by cause (q-118); deletion compliance, no audited holder left, author-selective absence, spot checks (v0.8) |
| The outbox model | `outbox` | relay lists (q-116) |
| Protocol | `protocol` | the kinds ([#kinds](#kinds)); clients and bridges (q-124) |
| Money and graph | `money` | receipt amounts (unverified) (`/stats/zaps`, v0.10); the ranking ([#rank](#rank)) |

- One row per question: the question in words, as a link; "the answer now", one sentence with its period; a small series of 13 months where the question has one; the change on the period before. "complete to" stands once, in the head of the page; a question whose table is behind shows its own in its row.
- A question that this installation cannot answer says why in its row, with the words of [#states](#states): "not collected: this installation runs only the census"; "not measured by this installation: kind 5 is stored at `meta`, which keeps no tags" for the deletion requests. A question of a later release is not listed.
- The page reads one document, `GET /v1/stats` (the API plan, [#words](#words)): the list of the questions, each with its name, `meaning`, `theme` (a token of the table above), `now` (the answer now, with its `change` and its `series`) and its state; a part of a row whose field does not exist is not drawn. The questions with a q number are questions of the statistics plan (#2285) and enter the index with their documents.

<a id="stats-page"></a>**One page per question.** Every question page has the same parts in the same order:

1. The breadcrumb, `Statistics › Spread and dependence`.
2. The title: the question in words ("On how many relays was each event seen?"). A question as a title says what the page answers, and it is what a search engine shows.
3. The answer: up to four figures, each with its period and its change, in the form of the tiles of the home.
4. One sentence of meaning: the field `meaning` of the document, printed unchanged.
5. The chart with "The numbers", and under it one line of denominator from `coverage`: "1,301 of 1,482 collected relays covered 2026-11 for kind 1" (the denominator of the kind; a page of every kind prints the kind-less form, "1,294 of 1,482 collected relays covered 2026-11"). A month with low coverage is drawn hatched with the words "low coverage".
6. "Change the question": a form whose fields are the parameters of the question with the same names: `since`, `until`, `month`, `kinds`, `period`, `as_of`, on the replication page `count_by`, on the overlap page `group_containment`, `group_min_shared`, `a`, `b`. A question that does not take a field does not show it. Above the form, period links (`last month · 3 months · 12 months · all`). The form is open on every screen and stands after the chart in the source order, so on a phone it is under the answer and not before it. No part of a page is open on a wide screen and folded on a narrow one: that needs a script or two copies of the form.
7. The detail tables (by kind, by relay).
8. "How it is counted", a closed disclosure: what is counted and on which time axis (`created_at`, the insert day, the census day); what is left out (kinds at `skip`, kind 1059, restricted kinds; for an anonymous reader the withheld kinds of a period that has not ended and of every number by relay, [#withheld](#withheld)); the definition of the denominator, with the link to [#coverage](#coverage); what makes two installations differ. The sentences that explain a number stand here, once, and not between the heading and the chart ([#context-rule](#context-rule)).
9. "Use these numbers": the `cite` string of the document, printed unchanged and selected whole by one click ([#technology](#technology), [api.md#cut](api.md#cut)); the permalink with the cut; JSON; CSV; the SQL recipe; the CLI command. For a table that keeps only its last state the block says, in place of the permalink, "This table keeps only its last state. A link shows the numbers of the day it is opened.", and links the SQL recipe where one exists ([api.md#sql-recipes](api.md#sql-recipes)).
10. Related questions, three links.

Each page says "complete to <insert day>". The form field `as_of` shows the numbers as they were at an earlier insert day; a question that keeps only its last state does not offer it. Fields provisional: `meaning` on the documents of v0.4 and v0.5 (I10), `format=csv` on a statistics route and `compare=` (the second value and the change on each figure, two more columns in the numbers) are asked of [api.md#res-stats](api.md#res-stats); a link whose parameter the route does not take is not drawn.

**The pages.**

- `/stats/events`: events per day and per month and kind, with the content bytes.
- `/stats/replication`: relays seen holding each event at any time, held at the last audit or over distinct content groups, with the relays that covered each month; the figures are the summary of the month and kind (events, the share on one relay, the median bucket).
- `/stats/authors`: the title is "How many keys signed an event?"; the day, the week and the month each have their own chart, never one: a distinct count of a month is not the sum of its days. The gift-wrap keys are one line, "2,940,117 gift-wrap keys are counted apart", with the reason in "How it is counted".
- `/stats/deletions`: `requests` per month and kind (5, 62), and under it `targets` and `marked` as totals, with the sentence "events in the whole record that requests mark: SQL recipe 11".
- `/stats/overlap`: per relay, the five largest containments as a ranked list ("70.8 % of the events of relay.damus.io are also on nos.lol"); the matrix of the 30 relays with the most events; the pairs with their Jaccard index and both containments; the distinct content groups (connected components of the pairs contained both ways) formed with the thresholds in the form (defaults containment 0.99 both ways, 10,000 shared events, start values); changing a threshold changes the URL, never a stored fact. Two form fields `a` and `b` (two relay URLs) show the stored pair of these two relays with each one's events; a pair outside the stored set says "not in the stored set" and links SQL recipe 13 ([api.md#res-stats](api.md#res-stats)). On a phone the ranked list stands in place of the matrix.
- `/stats/delay` (data from v0.5): delay of the first live arrival by kind, with the late first live arrivals by class.
- The analytics pages of v0.8 ([statistics.md#v08](statistics.md#v08)): `/stats/arrival-spread` (a histogram of the buckets per band of k, one band per chart, never pooled, "live arrivals at this host only"); `/stats/spot-checks` (the two rates per relay, each with its counts, sorted by the `sort` parameter: `not_served_share`, the default, `served_share` or `relay`); `/stats/deletion-compliance` (per relay: told, still served, still announced, removed, unknown); `/stats/no-holder-left` (per month and kind: none left, caused, not audited, with the line "relays outside this installation may still hold these events"); `/stats/selective-absence` (per relay and kind with denominators and `missing_share`, the missing share of the relay for the kind, then the author cells; the page heading is "Author-selective absence", the list of other explanations is under the heading, and the words "censorship" and "evidence" appear on no number).
- `/stats/relay-reach` and `/stats/zaps` arrive at v0.10. The zaps page is titled "Receipt amounts (unverified)" and says under the title that receipts are claims of their publishers. The amounts in msat have their median beside them (`msat_p50`); the class sums (implausible, self and receiver-signed receipts) are counts with their msat, shown apart, with no median; the line "N% of these receipts were signed by 10 servers" heads the page. The relay reach page and the reach of the relay page name the latency medians "Open, median" and "Read, median"; the window (`days`, 30 by default) is in the title of the page and of the block.

<a id="stats-summary"></a>**The headline numbers over time, `/stats/summary`.** One row per headline number of the home, one column per month. Each month has two values: the first one that the log has for it (the first cut after the month ended) and the value at the current cut. A number quoted in March can so be read again in June, also for the tables that keep only their last state. Each row has its small series; the page has `format=csv`. It reads the headline log (q-108: `bb.headline_log`) through `/v1/stats/summary` (fields provisional: the document).

**Comparing.** Two kinds: `kinds=1,7` on a question page gives one small chart per kind on one x axis and one column per kind in the numbers. Two periods: the period links and, with `compare=`, the second value and the change on each figure. Two cuts: the permalink twice; the page of an earlier cut says "as of <insert day>" in its head. Two relays: [#compare](#compare). No page lets a reader build a chart ([#releases](#releases)): every comparison is a URL.

<a id="charts"></a>**The chart forms.** One form per kind of question; the drawings are in `design/study/system/` and `design/study/data.html`.

| Question | Form | Axes and scale | Series at most |
|---|---|---|---|
| events per month | horizontal bars, one row per month: each row has room for the exact count and the words "low coverage" | linear from 0 | 1 |
| events per day | columns | linear from 0; UTC days | 1 |
| events by family over time | small multiples: one small column chart per family on one x axis. A stack shows only the trend of its lowest part | each its own y from 0 | 6 and "others" |
| keys that signed an event, by day, week, month | one chart per period | linear from 0 | 2 (signed an event; wrote a note) |
| replication | horizontal bars by bucket of relays, with the cumulative share in the numbers | linear from 0 | 1; kinds as small multiples |
| relays needed to see the events (q-112) | a cumulative curve as a step line, with marks at 50 %, 90 % and 99 % | x: relays in order of size, log scale; y: share of events, linear | 2 |
| overlap | a matrix of 30 relays in five steps of one grey ramp; a ranked list per relay | — | 30 × 30 |
| delay; arrival delay on a relay | columns on buckets that double, the p50 and p95 buckets marked | x: log time, ticks at 1 s, 1 min, 1 h, 1 d; y linear | 4 classes, as parts of a column |
| a ranking (first arrival, families, software) | a ranked list: position, name, value, share, the position of the period before, a last row "others" | — | 20 rows |
| events gone by cause (q-118) | stacked columns per month: the causes make a whole | linear from 0 | 6 |
| the relay census over time (q-120) | lines with direct labels | linear from 0; census days | 4 per chart |
| measured retention (q-119) | columns on buckets (1 d, 7 d, 30 d, 90 d, 1 y, more) | buckets | 1 |
| cohorts (q-111) | a matrix, first month × months after | five steps | 12 × 12 |
| relay reach; relay health | a band of days with the lens forms | days | — |
| receipt amounts (unverified) | columns on buckets that double, the median marked | log buckets | 1 |

Rules of every chart: counts start at zero; nothing is smoothed and no line crosses a gap; a log scale says "log scale"; a time with no data is hatched and named; a colour never works alone (a shape, a lens or a direct label repeats it); time is UTC and the axis says so. No stacked area: an area joins its points with a slope that was not measured, and a gap cannot be drawn inside a stack. At most four lines in one chart; more go to small multiples. A hatched mark with a height is the value of a month with low coverage; a hatched band with no height is no value. A series has a direct label on its last, its largest and its smallest value.

Release: v0.6; v0.8; v0.10.

<a id="map"></a>
### Relays by country and network

The second tab of Relays, at `/map`. Relays by country and by network, from the `geo` check, read through `GET /v1/relays/counts` with `by=country` and `by=network` ([api.md#res-relays](api.md#res-relays)), each count with its distinct addresses. The page is a table and an SVG chart: ranked bars of the ten countries with the most relays, then the other countries as one row. It draws no map of the world: a map gives the most ink to the largest land, the relays sit in a few countries, and the relays behind a CDN have no place. With the relay census over time (q-120; fields provisional) a second chart shows the relays that answered per day by network. Relays on addresses in the shipped CDN ranges are one group outside the map, "behind a CDN: N relays on M addresses", never in the country of the CDN edge ([census.md#geo](census.md#geo)). The page says once, in its first line, that every place is the place of the address the relay answered on, seen from this installation. Without a geo database given by the user the page says "location not measured: no geo database in [census]" and shows only the network split and the CDN group.

Release: v0.6.

<a id="config"></a>
### Configuration (operator)

The configuration in force and the values the binary derived from it at start (memory shares, connections, socket reserve, permit pool, disk guards, kinds stored, history start). The page does not change anything. Secrets come from secret files and are never shown. Each role's loaded hash is listed; a role that runs an older hash is marked "restart needed". At the bottom, how to change it: edit the file, then the steps of [config.md#reload](config.md#reload) (`bigbrotr config check`, `bigbrotr config env` and `docker compose up -d` when the generated files are stale, `docker compose restart <role>`).

One block answers the operator who opens the installation to others: "What an anonymous reader can open". It holds the access mode, the public pages and resources, the budget of one anonymous request and the quota per address ([api.md#budget](api.md#budget), [api.md#access](api.md#access)), whether the relay interface is on, and whether a contact is set. In `private` mode it says "Nothing. Every page needs a token."

Release: v0.6.

<a id="about"></a>
### About this installation

The fixed place for what the other pages do not repeat: who runs the installation, from where it reads, how a number is counted, what a relay operator can do. It is in the bar, and the context line of every public page links it. It renders `/v1/meta`, in six parts:

1. **Who and from where.** The operator's identity (`[identity] name` and `contact`, when set: the same contact that the `User-Agent` sends to relays, [product.md](product.md)); "one BigBrotr installation" with its version; the network, the AS and the area it reads from (fields provisional: `vantage` of `/v1/meta`, under the rule of `[census.publish] vantage`; not printed when that key is empty); the access mode.
2. **How to read a number here.** Words only: every number is what this installation saw on the relays it collects from; what "seen", "covered", "absent" and "unknown" mean; a count of a month can still grow; another installation sees other numbers. With links to [#coverage](#coverage) and to "How it is counted" of the statistics.
3. **What it collects.** The scope of relays, the storage levels per kind, the provenance periods, the imports.
4. **For relay operators.** The `User-Agent`, what the installation asks of a relay and how often, how to limit or block it, the contact, the link to the operators page ([config.md#identity](config.md#identity)).
5. **How to cite and reuse.** The cite line of a statistic, the API reference, the SQL views, the export; the licence of the software.
6. **Surfaces and state.** The surfaces enabled, census and geo on or off, the text index state, statistics complete to, the request budget.

Release: v0.6.

<a id="rank"></a>
### Ranking

One page for the ranking of [statistics.md#rank](statistics.md#rank): the run first (cut, seed keys with their profiles, seeds hash, nodes, with a stored list, with no out-edge, edges, lists older than one year, passes, the last L1 change, converged, the floor), then a page of keys by position with rank, profile name and followers, and a field to find one key. Under the run: "Personalized PageRank over the kind 3 follows that this installation stored, from the point of view of these seeds. It is an opinion of the seeds." A second field, "From another key", shows the estimate of `/v1/rank?from=` with the line "estimate by 1,000,000 walks". When NIP-85 publication is on, the service key, where its events go (served, pushed) and the number of stored assertions, which is the `floor` count of the run: once a run is signed, every key of its floor set has one stored assertion and no other key has one ([nip85.md#signing](nip85.md#signing)). With no seeds the page shows the setup line of `status`, not an empty table; over the memory bound it shows the counts, the need and the bound; with seeds and no converged run it says "no converged run yet" with the last run (its passes, `l1` and `converged: false`). A run that does not converge leaves the newest converged run in force ([statistics.md#rank](statistics.md#rank)). Scores are printed in e-notation with three significant figures (`3.10e-6`). No graph drawing: the edges are in the export. No page ranks persons by mutes or reports. The page is not public ([#access](#access)).

Release: v0.10.

<a id="search"></a>
### Search

A search box with the grammar of [api.md](api.md#search), a page of results ordered as the API orders them, and the index state (`search` of `/v1/meta`). From v0.9 the universal box sends unrecognized input here.

- `/search` without `q` shows the box, the grammar and the index state, and runs no search.
- A NIP-05 name from the universal box arrives as a phrase over kind 0, and the head says "Profiles that state this name (as written, not checked)" ([#home](#home)).
- Each result shows why it is where it is, from `match` of the item (phrase match, terms matched). The head says "results 1 to N of M", M being `matching` of the answer.
- A query over the budget shows the `422 query-too-broad` text with `estimate.candidates` and `budget.max_candidates`; a query that gives no token shows the `422 search-unavailable` text.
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
| An event or a key that is not here | `404 not-found`, the index complete | the not-found page, and for a reader who followed a link one line: "An event that none of the relays this installation collects from served is not here." | "deleted", "does not exist" |
| Lookup table rebuilt for an insert day | `503 index-incomplete` | "Not found yet, index incomplete for insert day D (73%). The event may be stored." | "not found" |
| Census stopped or behind | the census does not run, or the newest evidence of the relay is older than 3 × its longest interval ([api.md#conventions](api.md#conventions)) | "health unknown · last check at T" (T: `last_check_ms`), grey | `down` in red |
| Relay refuses this installation | `refused` on the relay | the refusal line of [census.md#reading](census.md#reading), unchanged: "paused (rate limit) until T2 (…)" before 7 days, "refuses this installation since T (…; host paused until T2)" after; health unchanged | `down`, or a word that claims what the operator wants |
| New connections fail while a socket answers | `open_success.limited` | "limited: N rounds in 24 h, new connections fail while the sockets of this installation get answers"; health unchanged | a failure |
| ClickHouse down | `503 store-unavailable` | every page that reads ClickHouse answers `503 store-unavailable` with the problem text; `/status`, `/config` and `/about` answer from PostgreSQL and the file; the home shows the last numbers that `serve` read, under the line "ClickHouse does not answer. These are the last numbers read, at T." (serve keeps the last answer of each home document in memory; after a restart of `serve` it has none, and the home answers `503 store-unavailable` as the other pages) | numbers at zero |
| Quota used, or the queue full | `429 rate-limited`, `503 busy`, each with `Retry-After` | the page of the problem: what happened, "try again in N s", what still answers | an empty page, a partial list that looks complete |
| Window never asked | no `ok` session covers it | "unknown, not zero: no history session has covered this window yet (queue position N)" | empty bars as absence |
| Low coverage | `low_coverage` in the document | the number, with "low coverage" and the denominator | the number alone, or no number |
| Statistics behind | `complete_to` older than yesterday | the chart with "complete to D" and the lag; on the home "Statistics are 3 days behind: complete to D." | a recent drop that is only missing data |
| Statistics table being rebuilt | `rebuilding` in the document ([api.md#res-stats](api.md#res-stats)) | the last good numbers with "rebuilding since T; numbers as of D" | an error page, or numbers of a half-built table |
| A part not kept per insert day | `missing` of the document names it `not kept per insert day`: an answer with an `as_of` before the current cut (`targets` and `marked` of deletions; `seen_on_no_other`, `overlap` and `reach` of the statistics of a relay, [api.md#cut](api.md#cut)) | the parts from per-period tables at that insert day; in place of the part, "not kept per insert day: only its last state is kept", with a link to the same page without `as_of` | a zero, an empty block, or the last state as the number of that day |
| Stale role | heartbeat older than 3 ticks | the role as "no sign of life since T" | the last values as current |
| Deleted, vanished or expired, `public` mode | marks | metadata and the mark | content, tags, signature |
| Monitor only | `collection.roles` is `["census"]` | relay pages with checks and health; on the home one notice in place of the event tiles, "This installation checks relays and collects no events."; the relay list and the home on `scope=known`, with "checked by the census" in place of "collected" (`scope=collected` is empty, [#relay-list](#relay-list)); on every event, sighting and statistics block: "not collected: this installation runs only the census" | "0 events", "0 relays", an empty chart, "collected" for a relay that collect never read |
| Kind not collected (`skip`) | `levels` in the periods of `collect` of `/v1/meta`; `skipped_kinds` on the event list | "kind 20001 is not collected by this installation (level `skip`)" on the event list, the counts and every statistic by kind | "0 events" for that kind |
| An input kind stored at `meta` | `levels` in the periods of `collect` of `/v1/meta`; `missing` of the document | "not measured by this installation: kind 7 is stored at `meta`, which keeps no tags", with the `[collect.kinds]` line that raises it and `bigbrotr refetch` for the stored rows | a count of 0 |
| Provenance off, then on; provenance months pruned | provenance periods in `/v1/meta` | each period apart: numbers where provenance was on, "not recorded" for the other months, drawn hatched; a total across both says "provenance recorded for 7 of 12 months" (a month counts as recorded by the rule of [statistics.md#rules](statistics.md#rules)) | one line drawn through the months without provenance, or a drop at the switch |
| A relay list in place of the registry | `collection.scope` is `list` in `/v1/meta` | every network-wide word becomes "of the N relays this installation collects" (replication, on no other relay, overlap, reach); a relay outside the list: "not collected" | "the network", "on no other relay" |
| Census off | `surfaces.census` is `"off"`: the census role does not run ([api.md#res-meta](api.md#res-meta)) | health, checks and reach: "not measured by this installation", with `docker compose up -d census`; collection data stay | health `down` or `unknown` as a measurement |
| A surface or job off | `surfaces` in `/v1/meta`: `nip66`, `nip85`, `rank`, `search`, `relay` | the about page lists each with its state; the block that needs it says which: "no ranking: set [rank] seeds, for example your own key", "the follow graph is over the memory bound (N keys, M edges; need X, bound Y)", "text index building (41 %)" or "search off", "NIP-85 publication off", "NIP-66 publication off", "archive relay off"; the measured counts of the author page stay with no ranking | an empty table, a zero rank, "no results" for a search that did not run |
| Withheld kind, anonymous reader | `missing` names the part `token_required`, or the answer names the kinds it left out in `withheld_kinds`; the kinds are `anonymous.withheld_kinds` of `/v1/meta` ([#withheld](#withheld)) | the count over all collected relays of a day or a month that has ended; "listed for the operator only" in place of a list and of a number per relay, author, id, coordinate or tag; "withheld kinds left out" with a number that leaves them out; the marked form of one event opened by its id | a list of such events, "0 events", a number that moves while its day runs, content, tags or a signature |
| A count over the budget of one request | `missing` names it `over_budget`: `references` of an event, `months` of an author ([api.md#conventions](api.md#conventions)) | "over budget" in place of the count or the chart, with the link to its rows where a bounded read exists | a zero, a part of the count |
| A document of a later release | the route of the document answers `404 not-found` | the tile, the column or the block is not drawn | an empty frame, a zero, "coming soon" |
| Write probe off | the `write` check has status `skip` | "not tested" in the column "writes" | "refused", an empty cell |
| Imported data only | `collection.roles` empty, `imports` set | the data with "imported from <source> on <day>"; presence words from the import only; coverage, loss, health and reach: "not collected" or "not measured by this installation" | "absent", "0 % covered", "lost" |

```text
/events/c49f…40d5   Level: lean
Content not kept for kind 7 ("7" = "lean"). Signature was checked at admission on the full event.
Kept: id, pubkey, kind, created_at, tags, sig, content length 2 B. This event cannot be served back as a valid Nostr event.

/relays/wss/relay.nostr.bg   Events before 2024
Unknown, not zero. No history session has covered 2020-01 → 2023-12 on this relay yet (queued, position 212 of 1,388).
0 sightings in that range means "not asked", not "absent".
```

The words are those of the closed list of [api.md#conventions](api.md#conventions), on every surface, each printed as its label ([#words](#words)); besides them, "listed for the operator only" (`token_required`, [#withheld](#withheld)). The six: "not recorded" (provenance was off), "not collected" (this installation did not ask: a role, a kind, a relay or a period outside its scope), "not audited" (no `ok` audit covers it), "not measured by this installation" (the census or a job that would measure it is off, or an input kind is stored at `meta`, which keeps no tags), "not kept per insert day" (an `as_of` before the current cut asks for a part whose table keeps only its last state), "over budget" (a count that does not fit the budget of one request). The API and the CLI use the same words for the same cases. All three surfaces read the case of the installation from `/v1/meta` ([api.md#res-meta](api.md#res-meta), [cli.md#stats](cli.md#stats)) and the case of one answer from its `missing` field. The matrix test `web_states_matrix` renders each page on each installation shape of `crates/serve/src/web/shapes.toml` and checks the words ([code.md#integration](code.md#integration)).

Release: v0.6; the rows of v0.8 and v0.10 surfaces as they arrive.

<a id="conventions"></a>
## Conventions

<a id="context-rule"></a>**Where the context of a number stands.** One rule for every label, heading and line of a page:

| Place | What stands there | Why |
|---|---|---|
| In the label | what was observed, and the period: "Events seen, 2027-05" | a label is quoted and photographed with its number |
| Beside the value | the unit; the base of a share ("of 61 expected", "of 696 h"); "low coverage" when the document flags it | a share with no base cannot be read; the flag changes the reading more than the last digit does |
| Once in the block, in its head or in one line | the time axis ("by created_at"); the denominator of the month; the place a network time was measured from | every number of the block shares it |
| Once on the page, in the context line | whose view it is, and the time of the data ([#context](#context)) | every block shares it |
| One click away: the about page, "How it is counted", a title | the definition, the cases left out, why two installations differ | the reader who needs it reads it once; on the page it would stand between every reader and the number |

A reader scans a page of numbers. Words that repeat beside every number are skipped after the second time, and then the words that matter ("low coverage", "not asked") are skipped with them. A condition moves one click away only when the name of the number does not claim more without it ([README.md#claims](README.md#claims), test 1). These stand beside their number each time: "as written, not checked" beside a NIP-05 name, a claim about an identity beside a key; "(unverified)" in the title of receipt amounts; the words on a hatch ("not recorded", "never asked: unknown, not zero"), because an empty area reads as zero; "tor" and "edge" beside a latency in a list, because two rows of one column are compared; and every word that stands in the place of a number ([#states](#states)). A title attribute may repeat or expand what the page shows; it never holds the only copy of the base of a share or of a state reason, because a touch screen and a keyboard do not show it.

| What | On the page | In the API and SQL |
|---|---|---|
| Instant | `2026-11-28 14:03 UTC`; seconds and milliseconds only where they were measured (`14:03:11.412`); a column of instants says "(UTC)" in its head and its cells carry no suffix. Never the reader's local time: the server does not know the zone, and a record reads the same for two readers | `created_at` in seconds, `*_ms` in milliseconds |
| Age | on the page of one thing, once beside an instant: `11 d before the data time`, against "data as of", never against the reader's clock | never: only absolute |
| Relative time of the operator pages | `2 min`, `3 h 12 min`, `6 d 0 h` | never: only absolute |
| Day, month, week | `2026-12-08`, `2026-11`, `2026-W49` (ISO week, Monday first) | the same strings |
| Exact count | `1,993,155`: the default, in a table, in a sentence and in a line under a figure | exact integer |
| Rounded count | `12.4 k`, `24.2 M`, `1.28 billion` (`G` only with bytes), only where the place is short: the large figure of a tile or of a block, the second value of a change, a sentence of "What changed", the description of a page, a column of a list whose values pass one million, the label of an axis; the exact value is in the title and in "The numbers"; one column uses one form | exact integer |
| Shares | one decimal (`97.1 %`); a share above 0 and under 0.1 % with two significant digits (`0.00026 %`, `0.030 %`), so it never reads as zero; 0 is `0 %` | a ratio from 0 to 1 |
| Change | `+4.0 % on 2026-10 (56.0 M)`: the sign, the percent, the period before, its value. Only between two closed periods; no colour says that more is good. For a count under 1,000 the difference: `+58 on last week (1,304)` | the two values |
| Scores | e-notation with three significant figures (`3.10e-6`) | `Float64` |
| Estimates | marked `est` (only true estimates, such as days until a disk guard) | — |
| Bytes | GB = 10^9, GiB = 2^30, as in the configuration | integer bytes |
| Ids | short hex `9d2d…f06b`, copy gives the full id; npub for authors; in full on its own page | full lowercase hex |
| State | a word next to every colour; colour alone never carries a state | the same word |
| Presence | "served by", "announced by", "absent with proof on", then the unknown split: "not asked" (unknown: never asked), "unknown: refused", "unknown: cannot be proved", "unknown: restricted kind", "unknown: removed here"; "seen on" only as a heading that splits into served and announced | `served`, `announced`, `absent`, `unknown` with `reason`; counts in `unknown_by_reason` |
| Denominator | the base of a share beside it ("of 9.1 M audited", "of 696 h"); the denominator of a month once in its block ("1,294 of 1,482 collected relays covered 2026-11"); "low coverage" beside each number when flagged | `relays_covered`, `relays_collected`, `audited`, `low_coverage` |
| The word | "sighting", "first seen"; panel titles explain it ("which relays had it") | `sightings`, `first_seen_ms` |

<a id="words"></a>**The words of the pages.** The one vocabulary of the product is [README.md#vocabulary](README.md#vocabulary). A value of a closed list is printed as stored (`up`, `absent`, `refused_size`); a `missing` word is printed as its label: the token with spaces ("not recorded", "not collected", "not audited", "not kept per insert day", "over budget"), but "not measured by this installation" for `not_measured` and "listed for the operator only" for `token_required`. The label of a field for people is the `title` of the field in its schema, written once: a page, a column head of the CLI and a CSV header read it there. The labels that this file names, each with its field. The field names of this file are those of the vocabulary of 2026-12-22, and the API plan brings them to `api.md`: #2291 (the query documents, v0.4) and #2292 (the HTTP API, v0.6, with the row of the withheld kinds at its anchor `#withheld` inside `api.md#access`, the token scopes, `GET /v1/stats`, `format=csv` and `compare=`). Until they are merged `api.md` has the earlier name of the same field, or no field yet:

| Name in this file | In `api.md` today |
|---|---|
| `/v1/stats/authors`, `/stats/authors` | `/v1/stats/active-authors` |
| `/v1/stats/spot-checks`, `/stats/spot-checks` | `/v1/stats/id-checks` |
| `/v1/events/{id}/relays` | `/v1/events/{id}/sightings` |
| `/v1/events/count` | `/v1/count` |
| `…/-/nip11` | `…/-/docs` |
| `coordinates` (the filter) | `addresses` |
| `notes` | `posts` |
| `cut.as_of` | `cut.ins_max` |
| `levels` in the periods of `collect` of `/v1/meta` | `levels` of `/v1/meta` |
| `not_served_share`, `served_share`, `sort=not_served_share` | `not_served_rate`, `served_rate`, `sort=not_served_rate` |
| `422 search-unavailable` | `422 invalid-filter` |
| `msat_p50` | `msat_median` |
| `reachable_share`, `sort=reachable_share`, `measured_s` | `availability`, `sort=availability`, `judged_s` |
| `open_p50_ms`, `read_p50_ms` | `open_ms_p50`, `read_ms_p50` |
| `received.last_24h` | `copies.d1` |
| `seen_on_no_other`, `collection.seen_on_no_other` | `seen_only_here`, `collection.seen_only_here` |
| `presence.gone`, `gone_by_cause`, `transitions[].change` | `presence.stopped`, `stopped_by_cause`, `transitions[].state` |
| `marks.deletion_requested`, `marks.vanish_requested` | `marks.deleted`, `marks.vanished` |
| `seen`, `expected`, `share` with `"last": "90d"` | `seen_90d`, `expected_90d`, `share_90d` |
| `deletion_request {id, created_at}`, `declared_since`, `first_insert_day` of an item of `found_on` | no field yet |
| `anonymous.withheld_kinds` of `/v1/meta`, `withheld_kinds` of an answer, the `missing` word `token_required`, the row of the withheld kinds in `api.md#access` | no field and no row yet |
| the `missing` word `over_budget` | no word yet |
| a token with the scope `ops` (Status, Config, the verdict and the hashes of the context line); every other token has the scope `read` | one kind of token, which opens everything |
| `GET /v1/stats` with `theme` and `now` (with `change` and `series`) per question, `format=csv` and `compare=` on a statistics route, `meaning` on every statistics document | not there yet |
| `/robots.txt`, the font files and the icon without a token in `private` mode | `api.md#access` names `/login`, `/healthz` and the stylesheet |

| Label on the page | Field |
|---|---|
| Events seen, 2026-11 · "by created_at", once per block | `events`; `created_at` |
| Keys that signed an event | `authors` of `/v1/stats/authors` |
| note · reply | `notes`, `replies` |
| collected · "the relays it collects from" · known | `collected`, `scope` |
| Reachable, 30 d · of 696 h measured · 24 h unknown | `reachable_share`, `measured_s`, `unknown_s` |
| Open, median 24 h · Read, median | `open_p50_ms`, `read_p50_ms` |
| measured from AS 24940, area u0, IPv4 and IPv6 | `latency.vantage` |
| events received, 24 h | `received.last_24h` |
| On no other relay | `seen_on_no_other` |
| Gone with no cause in the record | `removals.unexplained` |
| Seen on 26 relays | no field: `served` and `announced` of `presence`, as a heading |
| Not returned when asked again · back | `presence.gone`, `gone_by_cause`; `transitions[].change` |
| asked again by id (a spot check) | `/v1/stats/spot-checks` |
| Declared relays · declares · declared since D · seen 59 of 61 expected | `relay_list[]` with `marker`, `declared_since`, `seen`, `expected`, `share`, `reason`; `"last": "90d"` |
| kept · kept without content · not kept, with the level word beside it | `level` |
| The author asked to delete it on D · The author asked to vanish on D | `marks.deletion_requested`, `deletion_request {id, created_at}`; `marks.vanish_requested` |
| listed for the operator only | `anonymous.withheld_kinds` of `/v1/meta`; the `missing` word `token_required` |
| withheld kinds left out | `withheld_kinds` of the answer |
| coordinate 30023:52f2…:attic-log | `coordinates` (filter); the input `naddr1…` |
| on 1,103 addresses and 58 CDN addresses | `addresses`, `addresses_cdn`: an address is a network address |
| session 81388120 | `session` |
| +4.0 % on 2026-10 (56.0 M) | `change`, `compared` |
| family | `family` of the kind registry |
| Receipt amounts (unverified) · as written, not checked | `"verified": false`; a NIP-05 name |

The words that only a page prints, with no field:

| Words | Mean | Not used |
|---|---|---|
| this installation | the one BigBrotr installation that serves the page | "instance", "node", "server" |
| the operator of this installation; the operator of this relay | the person who runs the one, or the other | "operator" alone, where a page names both |
| context line | the line of a page that says whose view this is and the time of the data | "banner", "header" |
| Directory · Collection | the two views of the relay list; Collection is also a tab of the relay page | "Record" (the record is the fact tables) |
| How it is counted | the block with `meaning`, the time axis and what is left out | "Methodology", "Caveats" |
| Use these numbers | the block with the cite line, the permalink, JSON, CSV, SQL and the command; the line keeps its name, `cite` | "Cite this" for the whole block |
| The numbers | the table of a chart | "Data", "Table" |
| now counts 56.0 M, 1.2 % more than a week ago | the same period at a later cut | "revised", "corrected" |
| operator login · log out | the token session | "sign in": no account exists |
| Snapshot of D, not live | the demo | "demo", "sample data" |

Release: v0.6.

<a id="share"></a>
## What a page gives to share

Every public page carries a title, a description, `og:title`, `og:description`, `og:type`, `og:url`, `og:site_name` and one `og:image`, the brand card that the binary serves. In `private` mode a page has none of them.

| Page | Title | Description |
|---|---|---|
| home | `Nostr as seen by Example Observatory · BigBrotr` | `58.2 M events seen and 431,877 keys that signed an event in 2027-05. 1,301 of 1,482 collected relays up, on 1,103 addresses and 58 CDN addresses. Data to 2027-06-01.` |
| relay | `relay.damus.io · relay · Example Observatory` | `up · reachable 99.2 % of 696 h measured in 30 days · 31.4 M events seen in 30 days. As of 2027-06-02.` |
| statistics question | the question, then the name of the installation | the answer now, the sentence of the index |
| event | `Event 9d2d…f06b · kind 1` | `Served by 24 and announced by 2 of 1,482 collected relays at 2026-12-02.` |
| author | `npub1wj67…gemf6` | `1,840 events seen, 2023-01-01 to 2026-12-08, on 37 relays.` |
| kind | `Kind 30023 · long-form content` | the events and the keys of the last complete month |

- A title and a description hold no content of a stranger: no text of an event, no profile name, no NIP-05 name. Another site shows them under the URL of the installation, and a copied name would let anyone put words there. Ids, kinds, counts and dates only, with one exception: the host of a relay in the title of its page, escaped as on the page.
- With no `[identity] name` the words "a BigBrotr installation" stand in the place of the name: `Nostr as seen by a BigBrotr installation · BigBrotr`, `relay.damus.io · relay · a BigBrotr installation`.
- Each description names the installation or a date: it is read away from the page.
- A relay with `secret_path` is written with `/…` in place of its path in a title, in `og:url` and in the canonical link, as on every page of `public` mode ([api.md#access](api.md#access)).
- `og:url` and `og:image` are absolute. The origin is the one of the request, under the trusted-proxy rule ([api.md#access](api.md#access)).

Release: v0.6.

<a id="crawlers"></a>
## Crawlers

| Mode | `/robots.txt` | Pages |
|---|---|---|
| `private` | `Disallow: /`, answered without a token | `X-Robots-Tag: noindex, nofollow` on every response |
| `public` | allows `/`, `/relays`, `/map`, `/kinds`, `/stats`, `/coverage`, `/about`; disallows `/events`, `/authors`, `/search`, `/go`, `/rank`, `/v1/` and every URL with a query string (`/*?`): a filter, a sort or a comparison is not a page to walk | the pages of the allowed routes may be indexed; the event, event list, author, search and resolver pages carry `noindex` |

Why the pages of events and keys are not indexed: a crawler would walk one page per event against the anonymous budget ([api.md#budget](api.md#budget)); a search engine keeps its copy of a page after the author asked to delete the event; and the page of a key is not a profile that its holder made. A reader who has the id still opens the page. `/sitemap.xml` (public mode) lists the pages of the allowed routes and one relay page per collected relay with no `secret_path`, so that an operator finds their relay by its host name. The pages of events and keys use both rules, and the first that a crawler meets decides: one that obeys `robots.txt` never fetches them, which keeps the anonymous budget, the first aim; one that fetches them anyway reads `noindex`.

Release: v0.6.

<a id="speed"></a>
## Speed and caching

The budget of one page, as start values:

| What | Budget |
|---|---|
| HTML of one page | 100 KB, 15 KB compressed |
| Requests | first view at most 9 (the page, the stylesheet, six font files, the icon); a later view 1; none to another host |
| Core reads of one anonymous page view | at most 4; the kind page 5; the comparison 5 for two relays and 14 for four, run at most 4 at a time. A page is one request against the limit of 4 requests at once per address, which counts HTTP requests ([api.md#access](api.md#access)); the rows of its reads count against the quota of the address. The home reads its documents from the answers that `serve` keeps in memory, refreshed every 60 s ([#states](#states), the row "ClickHouse down") |
| A block whose read fails or is refused | its notice in its place; the rest of the page answers |

The stylesheet of the design system gives the two faces fallback faces with matched metrics (`size-adjust`, `ascent-override`), so that a line keeps its width and height when the font arrives.

| Response | Headers |
|---|---|
| a public page, anonymous | `etag` of the body without the context line; `cache-control: public, max-age=60`; `vary: cookie` |
| any page with a session; `/status`, `/config` | `cache-control: no-store` |
| the stylesheet, the fonts, the icon | a path that holds the version; `cache-control: public, max-age=31536000, immutable` |

Release: v0.6.

<a id="accessibility"></a>
## Accessibility

The target is WCAG 2.2 AA. The design system measures the contrast of every pair of colours and gives every state a form and a word ([`design/study/SPEC.md`](../../design/study/SPEC.md)). The pages add:

- One `main`, named `nav` landmarks, a skip link as the first stop, a visible focus ring, `aria-current` on the current place and tab.
- A notice that stands for a block or a page has a heading, so it is in the outline.
- Every chart has `role="img"`, a name, and `aria-describedby` to its "The numbers".
- The title of a page starts with the thing: `relay.damus.io · relay · Example Observatory`.
- Content of a stranger has `lang=""` and takes its direction line by line (`dir="auto"`).
- Each box of the compare form has a label with the name of its relay.
- A target (a pager link, a filter, a tab, a box) is at least 24 px high.
- Motion: none beyond a change of colour. The status page is the one page that updates by itself, and it can be paused ([#status](#status)).

`axe-core` and the Nu HTML Checker judge the demo snapshot ([#demo](#demo)).

Release: v0.6.

<a id="demo"></a>
## Demo snapshot

The project runs no live installation. At each release from v0.6, a static snapshot of the aggregate pages (home, relay list, relay pages, one comparison of relays, relays by country and network, kinds, coverage, statistics with the headline numbers over time, about) of the staging installation goes to `/demo/` on the project site, with one example event signed by a project test key. The operator status page is not in the snapshot. Every page says "snapshot of <date>, not live". Pages use relative links and work without JavaScript, so the snapshot is a copy of files. The universal box of the snapshot is disabled with the words "Search needs a running installation." A form does nothing in a static page: every form of the snapshot is disabled with the same words, and the period, sort and view links that the snapshot holds stay links.

- **One command makes it:** `bigbrotr serve snapshot --out <dir> [--event <id>]` renders those pages with the templates of serve, reading the engines as `reader`, into static files with relative links, and writes nothing else ([cli.md](cli.md#command-tree)). Each page is the one that an anonymous reader of `public` mode gets, whatever the mode of the installation: the snapshot leaves the machine ([#withheld](#withheld)).
- **Two named checkers judge it,** in `tests/acceptance/v0.6-docs.sh` ([../EXIT.md#v0.6](../EXIT.md#v0.6) row 8) and again at each later release: the Nu HTML Checker (`vnu-jar`, the W3C validator engine, MIT, run offline with a pinned version) must report 0 errors, and `axe-core` (through `@axe-core/cli` in headless Chromium, MPL-2.0, pinned version) must report 0 violations of the WCAG 2.2 A and AA rules. Both are test tools of the development host, never part of the image.
- **The Close attaches it.** Staging is not reachable from hosted CI, so the Close issue of each release from v0.6 makes the snapshot from staging on the development host, runs the two checkers, and attaches the folder as `demo-<version>.tar.gz` to the draft release; the site build publishes it to `/demo/`.

Release: v0.6.

<a id="releases"></a>
## What arrives when

| Release | Pages |
|---|---|
| v0.6 | layout and CSS, the context line, home with the universal box and the headline numbers, status with first start, relay list in two views, relay page with its tabs and the block for the relay's operator, the comparison of relays, event page with the author's write relays and the presence line, event list, author page, kind pages, coverage, the statistics index and the question pages on one template with "Use these numbers", the headline numbers over time, relays by country and network, configuration, about; what a page gives to share, `robots.txt` and the sitemap, the cache headers; token login with the signed cookie; `public` mode pages; demo snapshot |
| v0.8 | the analytics pages (arrival spread, spot checks, deletion compliance, no holder left, selective absence) and their blocks on the relay page |
| v0.9 | search; the universal box sends unrecognized input to it |
| v0.10 | reach on the relay list, the relay page and the comparison, the relay reach page, the zaps page, the rank and counts block and follows gained and lost of the author page, the ranking page with the estimate from one key |

| Part | Lines (estimate) |
|---|---|
| Layout, CSS, base template, generated avatar | 600 |
| Home: universal box, resolver page, tiles, what changed | 300 |
| Status page and first start | 400 |
| Relay list in two views, relay page with tabs, comparison, event page, coverage | 1,000 |
| SVG charts (lines, bars, bands, timeline, ranked list, cumulative curve, small multiples, stacked columns) with table twins | 1,000 |
| Author, event list, kind pages, statistics index, question template, headline numbers over time, map | 1,100 |
| Share text, crawlers, sitemap, cache headers | 150 |
| Login with token, signed cookie | 150 |
| Search (v0.9) | 100 |
| Analytics pages and relay blocks (v0.8) | 350 |
| Reach, zaps, rank and counts block, follows gained and lost, ranking page (v0.10) | 300 |

The sum is about 5,450 lines; about 4,700 at v0.6 (estimate).

Out of the interface by choice: configuration editing, user management, admin actions, user-configurable charts (SQL and any BI tool connected as `reader` cover them).

Release: v0.6 to v0.10, as in the table.
