<a id="web"></a>
# Web interface

The web interface is a set of pages that the `serve` role renders on the same port as the HTTP API: a home with one search box and the headline numbers of the network as this installation sees it, relays (a directory, one relay, a comparison), events with their provenance, authors, kinds, coverage, statistics, and the operator's status and configuration. This file specifies what each page shows, which document feeds it, the words it uses, how it behaves when data is missing, what it gives to share and to crawlers, and when it arrives. The visual design (tokens, components, layout) is in `design/study/system/`. The API is in [api.md](api.md); access modes in [api.md](api.md#access); threats in [security.md](security.md).

Every page arrives at v0.6, together with the HTTP API and `public` mode. Before v0.6 an installation is read with the CLI and SQL ([api.md#surfaces](api.md#surfaces)).

<a id="technology"></a>
## Technology

| Topic | Rule |
|---|---|
| Where | Inside the binary, in the `serve` role. Same port, same version, same access rules as the API. No extra Compose service. |
| HTML | Rendered by the server in Rust with compiled templates (`askama`). Templates auto-escape every value. |
| Charts | SVG drawn by the server. Every chart has a table with the same numbers on the same page, "The numbers"; `?tables=open` draws every such table open. The geometry of a mark is in SVG attributes (`x="0.63%"`, `width="2.07%"`), never in a `style` attribute: the header of [security.md#output](security.md#output) allows no inline style. The meter, one row of parts, is HTML: the width of a part is a class for each digit of its share in thousandths (`mh-8 mt-7 mu-3`). The forms and their rules: [#charts](#charts). |
| CSS | One file, built from `design/study/system/` tokens and embedded in the binary. |
| JavaScript | One embedded file of about 30 lines: it refreshes the status page every 10 s. No other page loads a script, and every page is complete and correct without it ([#no-script](#no-script)). |
| Copy | A value meant to be copied (the cite line, the signed event, a full id) is selected whole by one click, with CSS `user-select: all`; no script and no copy button. |
| URLs | Every state is a URL: filters, sort, page, tab, view. A page can be bookmarked, shared and copied into a script (the parameters equal those of the API). Each thing has one URL ([#pages](#pages)). |
| Time | The server does not know the time zone of the reader, and no script asks for it: every time is UTC and says so ([#conventions](#conventions)). |
| Third parties | None. No CDN, no web font, no remote image, no analytics. The page never sends a request to another host. |
| Toolchain | No Node. One language, one test harness on real engines. |
| Accessibility | Target WCAG 2.2 AA ([#accessibility](#accessibility)). Two checkers judge the pages at each release ([#page-checkers](#page-checkers)). |
| Speed | A budget per page: bytes, requests, reads ([#speed](#speed)). |
| Size | About 4,700 lines of Rust and templates at v0.6 (estimate, [What arrives when](#releases)). |

Why server HTML: the interface can never be a different version than the API, and it works through a slow SSH tunnel and in a terminal browser.

<a id="no-script"></a>**No script on a public page.** What the rule costs a reader, and what the page gives in its place:

| Without script a reader has no | The page gives |
|---|---|
| text that follows the pointer over a chart | the mark under the pointer, or the one that was tapped, changes colour and shows its period and its exact value, by rules of style alone; and "The numbers" for the keyboard and the screen reader |
| sort or filter inside the page | one link per sort and filter; the result is a URL |
| copy button | one tap selects the whole value (`user-select: all`) |
| local time | UTC, and on the page of one thing the age against "data as of" |
| zoom on a long series | period links; `since` and `until` in the form |
| page that updates by itself | "data as of"; only the status page refreshes |

The marks of a chart are not focus stops: thirty stops before each table cost a keyboard reader more than they give, and the table has the values.

<a id="data-source"></a>
## Where the pages read

- Every page reads through the query core, like the API. The interface has no queries of its own. Each page ends with links to the equivalent `/v1/…` resource and, where it helps, the CLI command. Its closed part "Cite, download, query" ([#text](#text)) names the views that it reads, one line for each document, with the JSON and the SQL that give the same numbers; a line prints neither word for a twin that it does not have.
- The role status (lag, permits, governor, disk, alerts) is not in ClickHouse. Each role writes one status row (versioned JSON) to PostgreSQL at each governor tick, every 10 s, and `maintain` writes the alert state; `serve` reads them. So the status page works when ClickHouse is down.
- Rule: a page shows only data that a CLI command with `--json` also shows. The CLI and the page read the same core function and the same document ([api.md#documents](api.md#documents)). A page whose document has no CLI twin (the table of [api.md#documents](api.md#documents) says which) links its JSON only.
- <a id="context"></a>The context line under the bar says whose page this is and of when. For an anonymous reader in `public` mode it reads `Example Observatory · a BigBrotr installation · data as of 2027-06-02 10:41 UTC · About`: the name is `[identity] name` of `/v1/meta` (with no name: `A BigBrotr installation · data as of …`), and "About" links to [#about](#about). For a token holder it shows the version and "data as of" (`as_of_ms`), and with the scope `ops` also the configuration hash that `serve` loaded and the verdict. It compares no two roles: each role has a file of its own, so their hashes always differ, and the page `/config` lists the hash that each role loaded. Whether the file is applied to a role is for `status` in a shell, because `serve` does not see the install folder ([config.md#reload](config.md#reload)). Before collect has written an event it says `nothing collected yet` in place of "data as of". The footer of every page holds the version, "read-only" and the access mode. Why the name stands in this line: most visits start on the page of one event, author or relay, from a link, and the first question of such a reader is what this site is; one line in one place answers it for every block of the page ([#context-rule](#context-rule)).
- A command that a page prints is written `bigbrotr <command>`, the form of every surface ([cli.md#grammar](cli.md#grammar)).

<a id="access"></a>
## Read-only, and the operator view

- The interface never changes state. It has no form that writes, no configuration editor, no user management. Actions (add or block a relay, backup, prune) go through the CLI ([cli.md](cli.md)). The only POST routes that do something are `/login` and `/logout`, for the session of the browser. The universal box and the form of the event list are POST forms too, so that what a reader types stands in no address before it was judged: each answers `303` to the page of the input, and changes nothing. A form of another site can do no more with them than a link.
- The operator view is the status page, the configuration page, jobs and alerts. It needs a token with the scope `ops` in both access modes ([api.md#access](api.md#access), [#words](#words)).
- In `private` mode (the default) every page needs a token. Only `/login`, `/robots.txt`, the stylesheet, the font files and the icon answer without one ([api.md#access](api.md#access)); `/healthz` is on the internal port only. In `public` mode an anonymous reader sees the public pages. One rule: a page is public exactly when the API route of its document is public ([api.md#access](api.md#access)); `/go` and `/login` follow the home, which reads no document of its own. So the public pages are home, relays, relay pages, the comparison of relays, events, event list, authors, kinds, coverage, statistics, the ranking, map and about. A token is needed only for the operator view and for the path of a relay with `secret_path`. The navigation hides what the visitor cannot open.
- The navigation bar holds the mark (a link to the home), the places Relays, Events, Kinds, Statistics, Coverage, Ranking (from v0.10), About, then for a token with the scope `ops` Status and Configuration, and the universal box. Kinds is a place because it is a list of things, as Relays and Events are. Relays has three tabs: List, By country and network ([#map](#map)), Compare ([#compare](#compare)). About is in the bar because it is the one place that says who runs the installation, how a number is counted and what a relay operator can do ([#about](#about)). It has no Authors place: there is no list of all authors, and an author page is reached by its key through the box. Search has no place: the event list is the search page, and the box sends free text to it. In `private` mode the bar of a visitor with no session holds the mark alone, the header says `private mode`, and the footer link "Operator login" leads to `/login`. **No link leads to nothing.** A page links only what this `serve` has and this reader can open: with the surface `api` alone, the reference of the API; with `web` alone, no document of the API. The name of a page that does not exist yet is plain text. The crawl of `web::every_link_leads_somewhere` follows each link of each page.
- Login: `bigbrotr open` prints a link `http://127.0.0.1:7070/login?token=…`; the browser opens it once, gets a signed session cookie that survives a restart of `serve`, and lands on `/` with the token gone from the address bar. A form on `/login` takes a token too. A link "operator login" is in the footer. `/logout` clears the cookie and lands on `/`. The rate of tries is in [api.md#access](api.md#access).

Why read-only: a panel that writes is a second product, with strong login, permissions and a second path that changes state. The file plus the CLI is one path that can be versioned and reviewed.

<a id="pages"></a>
## Map of the pages

| Route | Shows | Reads | Data from |
|---|---|---|---|
| `/` | home for everyone: the universal box and the headline numbers, or what is here so far | `/v1/relays/count`, `/v1/stats/events`, `/v1/stats/authors`, `/v1/coverage?by=month`; `/v1/stats/summary`, `/v1/stats/replication`; before the first complete month the status document, and before the first closed day its hours | v0.4 |
| `/go` | the target of the universal box: a redirect to the page of the input. The box is a `POST`; `GET /go?q=…` is for links | the resolver of the core | v0.3 |
| `/relays` | relay list with filters, in two views: `view=directory` and `view=collection` | `/v1/relays`, `/v1/relays/count` | v0.3; checks v0.5 |
| `/relays/compare?r=…&r=…` | two to four relays side by side | per relay `/v1/relays/{relay}` and `/v1/stats/relays/{relay}`; per pair `/v1/stats/overlap?relay_a=&relay_b=` | v0.4; checks v0.5 |
| `/relays/{scheme}/{host}[/path]` | one relay; sub-views by `?view=` (`checks`, `collection`, `sessions`, `docs`) | `/v1/relays/{relay}`, `/v1/stats/relays/{relay}`, `…/-/sessions`, `…/-/checks`, `…/-/nip11` | v0.3; checks and removals v0.5 |
| `/map` | relays by country and network: the second tab of Relays | `/v1/relays/count?by=country`, `?by=network`; `/v1/stats/relay-census?by=network` | v0.5 (country, relay census) |
| `/events/{id}` | one event with its provenance; `{id}` is any id form, an `naddr` or a coordinate | `/v1/events/{id}`, `…/relays` | v0.3 |
| `/events?…` | event list by filter, newest first or by arrival, with the number of matches; the search page | `/v1/events`, with `search` too; the state of the text index from `/v1/meta`; a kind that is not stored answers with `missing` ([api.md#res-events](api.md#res-events)) | v0.4 |
| `/authors/{pubkey}` | one author | `/v1/authors/{pubkey}`, `/v1/events?authors=` | v0.4 |
| `/kinds`, `/kinds/{kind}` | the kinds this installation saw; one kind | `/v1/kinds`, `/v1/stats/events?by=kind`, `/v1/stats/author-volume?by=kind`; for one kind also `/v1/stats/replication`, `/v1/stats/delay` | v0.4 |
| `/coverage` | history coverage of the collected relays | `/v1/coverage` | v0.4 |
| `/stats` | the statistics as a catalogue in five groups | `/v1/stats` | v0.4 |
| `/stats/{question}` | one statistics question, on one template | `/v1/stats/*` | v0.4; delay, arrival delay on a relay and removals v0.5; the most cited events of a day and the analytics questions v0.8; zaps v0.10 |
| `/stats/summary` | the headline numbers of the home, month by month | `/v1/stats/summary` | v0.4 |
| `/rank` | the ranking: the newest converged run and its keys; the estimate from one key | `/v1/rank`, `/v1/rank?from=` | v0.10 |
| `/about` | this installation: who runs it and from where, how to read a number, what it collects, for relay operators, how to cite, surfaces | `/v1/meta` | v0.3 |
| `/status` | operator status, linked from the context line | `/v1/status`, `/v1/status/hours` | v0.3 |
| `/config` | configuration, read-only (operator) | `/v1/config` | v0.3 |
| `/login`, `/logout` | token login, session cookie | — | — |
| `/robots.txt`, `/sitemap.xml` | what a crawler may read ([#crawlers](#crawlers)) | the registry, for the relay pages of the sitemap | v0.3 |

Every route of the table arrives at v0.6, except `/rank` (v0.10) and the statistics pages of later questions, which arrive with their data. Each field that this file names is a field of a document of [api.md](api.md), so no page is specified before its document is (test `doc::every_drawn_field_exists`); in the column "Reads" a name in brackets is a table. A q number in this file (q-108 to q-144) is a question of the map of [statistics.md#question-map](statistics.md#question-map). No page draws the follow graph ([statistics.md#later](statistics.md#later)). The column "Data from" is the release whose data the page needs. A relay page keeps the relay URL as path segments, as the API does ([api.md#relay-path](api.md#relay-path)); its sub-views are query parameters, so a relay path can never be read as a sub-view. `/relays/compare` cannot be a relay: the first segment of a relay path is `ws` or `wss`.

**One URL per thing.** An event page is `/events/<64 hex>`; a request with `note1…` or `nevent1…` answers `308` to it. An author page is `/authors/<npub>`; hex and `nprofile1…` answer `308` to it. The relay hints of `nevent1…` and `nprofile1…` are not used: no request leaves the host. Each public page names its URL in `<link rel="canonical">`, without the parameters that only change the view. Why: one link to share and one cache entry per thing.

**Permalinks.** A statistics page of a table kept per insert day prints its URL with the cut, `/stats/events?period=month&since=2026-12&until=2027-05&as_of=2027-06-01` ([api.md#cut](api.md#cut)). An event page prints its URL at an instant, `/events/<id>?at=<instant>`: presence is "at the instant `at`" ([api.md#conventions](api.md#conventions)).

**Links.** A thing is a link wherever a page names it: a relay URL to its relay page, an npub or a name to its author page, a short id to its event page, `kind 1` to its kind page. The link is there only while this `serve` has the page. A kind that says what the whole page is of (its title, its answer, the row of choices, a chart) is text. A count links to its rows when a bounded read exists: "reactions 31" on an event page to `/events?%23e=<id>&kinds=7`, "Events seen, 30 days" on a relay page to `/events?relay=…&since=…`, the events of a kind on an author page to `/events?authors=…&kinds=K`. In a list of kinds of a statistics question the number leads to the same question for this kind alone, and the name to the kind page. A count with no bounded read (a bucket of the replication histogram, the gone events of a relay) names its SQL view or recipe in place of a link.

<a id="names"></a>**Names.** One page has one name: Relays, Compare relays, Relays by country and network, Events, Kinds, Statistics, Coverage, Ranking, About, Status, Configuration, Operator login, HTTP API, How it is counted, Error types, and for a page of the statistics its question. The bar, the title, the path over a title and each link name the page with the same words, so a reader knows where a link leads and that he was there before. A link can add after a colon what the page answers: "Kinds: which are in use". Four links have other words: one to a view of a page, with a filter or an anchor, says what the view has; a tab stands under the name of its place and is shorter ("Compare"); the verdict of the context line says the state; the label over a number says what is counted. The names of the questions are the field `asks` of the core, those of the other pages one table of the web (`web::page::Place`). The crawl of `web::every_link_leads_somewhere` reads the words of each link.

**Breadcrumb and pages.** A statistics page says where it is in one line, `Statistics › Where the events are`; a page of the bar has no such line; a sub-view of an event says `Event 9d2d…f06b › absent relays`; the sub-views of a relay are tabs. A list pages by the cursor of the API: "Next page", and on every page after the first "First page"; the three page sizes are links (`50 · 100 · 500 rows`).

<a id="home"></a>
### Home: the universal box and the headline numbers

One home for every visitor. It answers: how large and how alive the network is as this installation sees it, what it is made of, and what changed. From the first complete month on, in order: the title "The Nostr network as this installation sees it"; one line that says what this is; the universal box; the headline numbers; the events of the last 30 days beside the families of the month; "What changed".

```text
http://localhost:7070/
Example Observatory · a BigBrotr installation · data as of 2027-06-02 10:41 UTC · About
The Nostr network as this installation sees it
BigBrotr reads public Nostr relays, keeps their events and counts them. This installation collects from 1,482 relays.
Open an event, an author, a relay or a kind
[ Event id, npub, relay, kind or words                                                        ] Go
Events seen, May 2027      Keys that signed an event, May 2027      Relays up, now
58.2 M                     431,877                                  1,362
↑ 4.0 % on April (56.0 M)  ↑ 2.1 % on April (423,004)               of 1,482, 120 down
▂▃▃▄▅▅▆▆▇                  ▃▃▄▄▄▅▅▅▆                                ▆▆▇▇▆▇▇▇▇
Events seen by day, last 30 days                          Events by family of kinds, May 2027
▅▆▅▆▇▇▆▅▆▆▅▆▇▇▆▅▆▆▅▆▇▇▆▅▆▆▅▆▇▇                            reaction 31.2 % ▇▇▇▇▇▇ · note 24.0 % ▇▇▇▇▇ · …
What changed
  The events of April 2027 rose from 55,300,000 to 56,000,000 after they were first counted.
```

**A headline number has one value, one change and one small chart.** What else is true of it stands on the page of its question, to which its label leads. Each value is a field of one document; the page computes nothing. A number is on the page as soon as the log has it, whatever other table of the day goes on.

| Label | Value | Under it | Small chart | Reads | Data from |
|---|---|---|---|---|---|
| Events seen, May 2027 | the events of the month (`events_month`) | the change on the month before, with its value | 13 months | `/v1/stats/summary` | v0.4 |
| Keys that signed an event, May 2027 | the keys of the month (`authors_month`) | the same | 13 months | `/v1/stats/summary` | v0.4 |
| Relays up, now | the collected relays with health `up` | "of 1,482, 120 down, 3 not checked yet or not sure": the parts add up to the collected relays | the relays that answered by day, 30 days (`relays_answered`) | `/v1/relays/count?by=health`, `/v1/stats/summary` | v0.3; chart v0.5 |

**The reads.** At most four documents ([#speed](#speed)): the headline numbers of the months and those of the days (`/v1/stats/summary`, two spans of one log), the relays by health, and the events of the month by family (`/v1/stats/events` with `by=family`, `period=month` and `sort=events`). No chart reads the events: they come from the log of the headline numbers and from the counts by kind and day, which the statistics keep. A chart has the periods that the log holds: two months in the first month of an installation, 13 after a year.

- <a id="home-shape"></a>**The first number is that of what the installation does.** Where events are stored it is theirs. Where only the census runs (monitor only) it is the relays up, of all the relays that the census checks (`scope=known`), with the days of `relays_answered` as its small chart. Where every event came by import it is "Events imported" (`stored`, with no `seen`). No tile stands for a thing that the installation does not do, and none says 0 for it.
- **The period is in the label.** The number is of one month; a label "Events" with "58.2 M" under it is read as a total. The month is the last complete one because every denominator of the product is a month ([api.md#denominators](api.md#denominators)).
- **"seen" is in the label of the events.** A headline number is the part of a page that is quoted and photographed alone, so one word travels with the number. Whose view it is stands in the context line ([#context-rule](#context-rule)).
- **"Keys that signed an event", not "active authors".** A reader of a home reads "authors" as people, and a zap server or a relay monitor signs events too.
- **A change shows both values**, `↑ 4.0 % on April (56.0 M)`: a percent alone cannot be checked. No change is printed against a running period. When the document flags either month with `low_coverage`, or says with `coverage_changed` that other shares of the relays gave the two, there is no percent: the value of the month before stands alone with the reason ("October: 56,012,300, low coverage"; "October: 56,012,300, not comparable"), and a later month with low coverage has the words in its own label. The difference of two months read from different shares of the relays is mostly the collector. The page uses the flags of the document; a month that has no coverage there counts as one with low coverage ([#state-of-a-period](#state-of-a-period)).
- **The relays are counted by their health words.** Under `up` stand the total, the relays that are `down` and those not checked yet or not sure, which add up to the total ([census.md#health-word](census.md#health-word)). The registry is free to read, so this number is of the minute; every other one is as old as "complete to", and the sentence that says so names those that the job of that day has not counted yet. "Known" relays are not on the home but where only the census runs ([#home-shape](#home-shape)): the largest count of the registry is the one that says least, and it stands on the relay list as a choice of scope.
- **The line under the title** is for a reader who has seen neither the project nor this installation. Its second sentence says what this one does: "This installation collects from 1,482 relays.", "This installation checks relays and collects no events.", or "This installation asks no relay: it shows what was imported." No notice says it again.
- **The coverage is on its own page.** The home says only whether it was low, beside the number that it changes, and then once under the numbers what that means, with the sentence that "How it is counted" of the other pages has, and while the past of a relay is not read: "The past is still being read: 12 of 92 relays done, 30 begun." While the job of the last day goes on, a line there names the numbers that are still of the day before: "Not counted up to 9 December 2026 yet: the events of the days."
- **"What changed"** holds at most six sentences, each with its two values and a link to the page of the number. It prints the list `changes` of `/v1/stats/summary` in its order, but for a number that the home does not show, which takes no place of the six: a past period now counts at least 1 % more or less than a week ago (`revised`), and the coverage of the last month fell (`coverage_fell`). The thresholds are fields of the document (`params`). With no change the block is not there.
- **The events of the last 30 days** are columns, one for each day. Where they end before the last day of the numbers, a line under the chart says that the events of that day are not counted here yet. The families are a ranked list, each with its count and its share of the month; the name leads to the question. The last row has those that the list does not show, and says how many they are: "5 more families".
- The context line carries the verdict of `/v1/status` ("status ●ok") for a token with the scope `ops`, linked to `/status`; an anonymous reader in `public` mode sees no status.
- <a id="first-day"></a>**The first day is a real page.** Before the first complete month the home shows what this installation has so far, from the status document ([api.md#res-status](api.md#res-status)), and says so beside each number: "so far, since 08:33 UTC" (with the date from the second day on). One notice says what the numbers are not: "No day is counted here yet. The numbers on this page are what this installation has so far, not yet numbers of the network. A day is counted after midnight UTC: come back at 2027-06-03 00:30 UTC." Once a day has ended it says "The days that ended are being counted now", and "One of the first counts failed" with the reason and the next try when one did not end well, while the others go on. The time is the one of every surface ([api.md#first-count](api.md#first-count)). It is true after a restore too, where the installation is not new.

  | What | From |
  |---|---|
  | Events stored, with the new events a second while collect runs, and under it `on relays: 8,301,557,004 sightings up to 2027-05-17`, the [one count](statistics.md#sighting-count); before the first closed day it has no day, and with many rows it says `at most` (`sightings.count_at_most`) | `stored`, `seen.since_ms`, `roles.collect.ingest.events_per_s`; `sightings.count`, `sightings.as_of` |
  | Relays up, now, as above | `/v1/relays/count?by=health` |
  | "New events by hour, since 08:33 UTC": a column for each hour from the first start on, that of now "so far"; after a day the last 24 hours. It stands until the first closed day has its events by day, which then take its place, and not before maintain wrote the row of an hour. All kinds are in it, the restricted ones too, as in the statistics | `/v1/status/hours` ([api.md#res-status-hours](api.md#res-status-hours)); every reader gets the events of it, and nothing else of that document |
  | The largest kinds, five of them, each with its events | a count of every kind while at most 500,000 rows are stored (start value), in `events` itself: on the first day the lookup tables still wait for maintain ([api.md#read-paths](api.md#read-paths)), and the home has its numbers; above that the primary index of `events`, whose key starts with the kind: right to about 1 in 100, and the line says "about". A visitor gets none of the restricted kinds in it ([api.md#without-a-token](api.md#without-a-token)) |
  | The past: "0 of 698 relays done, 357 begun", of every collected relay. Done is that nothing is left to ask: a relay can have refused a part, so the page never says that it gave everything | `roles.collect.relays`: the sum of its states, `history_done`, `history_begun` |

  With no event the notice is "No event is stored yet", there is no zero, and the place Events of the bar is closed. An installation that holds imports only has the events imported and its largest kinds. The page copies no block of `/status`: an operator has the link in the context line.
- On a phone the headline numbers stand one under the other, in the order of the table.

The universal box is a form that sends `POST /go`. The resolver of the core decides the target. `serve` answers `303` to the page of the target; `303` to `/go?q=<input>` when a page has to explain the input: the choice page (`200`) when it names two things, and `404 not-found` with what was tried when nothing matches. Two answers come on the `POST` itself and have no address: a secret key (`400 invalid-filter`, and the answer never echoes the input), and 64 hex characters that name nothing here, which can be a secret key too. `GET /go?q=` answers the same, for links. The placeholder of the box is "Event id, npub, relay, kind or words", and the one line under it "Never paste a secret key (nsec)."; the page of an empty box lists every form.

The box takes what people paste. A relay, a kind or an author named in a sentence of another site is found in it, and no other site is asked.

| Input | Target |
|---|---|
| 64 hex characters | the event page when `id_index` has the id; the author page when an event of that pubkey is stored; a choice page when both are true; "not found here" otherwise |
| `note1…`, `nevent1…` | the event page |
| `naddr1…`, `kind:pubkey:d` | the event page of the current version of that coordinate |
| `npub1…`, `nprofile1…` | the author page |
| any text with one of the forms above or `nostr:` before one, as a link of another client: `https://njump.example/nevent1…` | the first of them that is whole; "This id is not whole" when the text begins as one and is none |
| `ws://…`, `wss://…`, `https://…`, `http://…`, or a bare host name (it has at least one dot; one word without a dot, and a number such as `3.14`, is text) | the relay page of the canonical URL (`wss://` is assumed for a bare host and for `https://`, `ws://` for `http://`); nothing is fetched. Three answers, the same on the page, in `/v1/resolve` and in the CLI: the relay is in the registry; "waits for its first check" when it is a candidate of the census; "not known here", with the URL rules that applied. Until the relay page exists, the event list of the relay |
| `kind 1`, `kind:1`, a whole number from 0 to 65535, or the name of a kind as the pages print it (`follow list`) | the kind page `/kinds/1`: a bare number is never useful as search text |
| `#nostr` | the event list with the tag filter, `/events?%23t=nostr` |
| `name@example.org` (a NIP-05 name) | never resolved: a lookup would be a request to a host that a stranger chose ([security.md#output](security.md#output)). The page says "A NIP-05 name is not resolved: BigBrotr never asks another host. Paste the npub.", with a link to the search of the stored events for that text |
| `nsec1…` or `ncryptsec1…` anywhere in the input and in any case, a whole `nsec1…` with spaces inside it, 64 hex characters typed after "nsec", "private", "secret", "seckey" or "privkey", or the `secret=` of a remote signer or a wallet | refused with `400 invalid-filter` and "this looks like a secret key: never paste it anywhere"; the input is not stored, not logged and not echoed. The form of the event list refuses the same in each of its fields |
| anything else | the event list with these words, `/events?search=…`; while the search is off, or no month of its index is built, a page that says so and lists the accepted forms |

The request log holds the route template, never the query string, so nothing typed into the box is in it. ClickHouse writes each statement into `query_log`, with the words of a search in it, and keeps it for 14 days ([deploy.md](deploy.md)): the page of the box says so.

<a id="status"></a>
### Status (operator)

The operator screen, at `/status`. It answers in this order: whether all is well, and if not, what to do; how the installation went; every number of now, in closed parts. Every threshold shown is the one in [flow.md](flow.md); the page reads it, it does not restate it. `bigbrotr status` prints the same document ([api.md#res-status](api.md#res-status)).

| Part | Content | Source |
|---|---|---|
| Summary | the lines of the first screen of `bigbrotr status`, in its order: the verdict with its first reason (the name of an alert or a warning of [flow.md#alerts](flow.md#alerts)) and its fix; collect, census and maintain, each with its state mark, here and nowhere else on the page; `seen` (the events and sightings that collect has written since the first start, the relays that gave a sighting, the new events of today and of yesterday); history; traffic (only with `transfer_per_month`); disk; backup; memory (only when a service is above 90 % of its limit); the alerts that the verdict does not name; notify; the version line; the setup line (`backup none · notify off · heartbeat off`, only the gaps; it never sets the verdict) | status rows, `alert_state`; `seen` of the status document |
| Collect | the lag per stage (socket → admitted; admitted → epoch closed; epoch → chain acknowledged; acknowledged → derived; total receive → queryable; with the alert rule); the governor (history credit and its trend; each input with its two thresholds, halve and zero); the write chain (chain time per epoch, repeated bodies, dedupe map hit rate, read pauses in the last 10 min); live sockets, history sockets (NIP-77, paged REQ), ids waiting for a body, open sessions and those ended in the last hour by status, months of history done and to do; the memory of each service (budget and share; the reading is cgroup `memory.current`, not RSS; `oom_kill` since start) | status row of `collect`; status rows |
| History | what holds the history credit; the history download rate; the host that sets the end | status row of `collect` |
| Relays | relays waiting (rate limit) and relays that refuse this installation ([census.md#refusals](census.md#refusals)); relays read each hour or each day and not live (beyond the live budget, the per-address cap or the traffic limit); relays with no new connection left ([collect.md#limits](collect.md#limits)); the relays in backoff, each with its reason | status row of `collect` |
| Census | round, relays checked with their addresses, health counts, candidates waiting, local outage guard (canary relays), NIP-66 publishing state | status row of `census` |
| Disk | used and free on the data volume; the engine refusal and the collection and history guards in bytes ([flow.md#disk](flow.md#disk)); growth over 7 days; days until the history guard (estimate); "not known yet" before the first row that has them | status row, ClickHouse system tables |
| Backup | backup (last, increment size, next), the last proven one, last `backup verify` | status row of `maintain` |
| Maintain | scrub cycle, derived rebuilds (insert days marked), statistics complete to, clock offset; from v0.9 the text index: state and progress, and after a stop for memory the write that failed, the time and the fix ([config.md#search-guard](config.md#search-guard)); from v0.10 the ranking: the last run, a graph over the memory bound, and the run in force; the jobs that wait for live or for the end of another job; the run of the statistics that waits for free space; each statistic that failed, with the reason, the tries since when and the next one, and those that wait behind it ([statistics.md#failed](statistics.md#failed)); and that the daily statistics wait for a prune | status row of `maintain` |
| Roles | since when each role runs, and its last sign of life; that this page cannot say whether the files of the install folder are applied, and `bigbrotr status` on the host does | status rows |
| Alerts | whether something fires, with the link to it at the top of the page; what was resolved in the last 24 h, with its severity and its times; `notify: on|off, heartbeat: on|off` with the last delivery of each, never the URLs | `alert_state` ([flow.md#alerts](flow.md#alerts)) |

**The order.**

1. **The verdict** in large letters, with its first reason, and under it each firing alert with its value and its `fix` command. The question of the operator is "what must I do", and its answer is never far down. An alert stands there once.
2. <a id="status-movement"></a>**Over time.** Four charts of the document `bigbrotr.status.hours/1` ([api.md#res-status-hours](api.md#res-status-hours)): the new events, the delay from the relay to this page, the free disk, the memory of collect. One row of links chooses the span: 24 hours by hour, 30 days by day, 13 months by two weeks. The delay is the live part alone, from the receipt of an event to its row in the database, and its "i" says that a point is the highest minute of its period; history that is read later is not in it. An hour with no row is a gap with the words "not recorded": never a zero, and no line crosses it. An hour that was measured and had no live event says "no live event". While collect runs, the period of now says "not measured yet" of what has no sample yet, as in the first ten minutes of collect ([flow.md#hours](flow.md#hours)): never a small number, and never that no event came. A day or two weeks whose events are counted in a part of its hours alone is an outline, as the period of now is, and says "9 of 24 hours counted"; the label of the last one says "in part". The events of the period of now are those up to this moment, and say "so far". The first period of an installation says "not counted yet" before its first event. The charts read the rows of maintain in PostgreSQL, so they stand while ClickHouse is down, and the page never measures the host.
3. **Every part**, each one closed, with the command that prints it: the first screen of `bigbrotr status` with the same lines, in the same order and with the same words ([cli.md#status](cli.md#status)); then the parts in the order and with the names of `status <part>` (collect, history, relays, census, disk, backup); then maintain, roles, and the alerts that ended in the last 24 h with the deliveries. An address with the name of a part (`/status#disk`) opens it.

**What differs from the terminal, and only this.** The order above; the charts; an alert name links to its documentation anchor, a relay to its page, and a `fix` command is selected whole by one click; the title of the tab carries the verdict (`fail · CollectionPaused · Status`), so a pinned tab shows it.

A block whose source row is stale (its role has no heartbeat for 3 ticks) shows the last values of that row with their time and the words "no sign of life since T" ([#states](#states)); so with collect stale the disk block shows the last measured disk values with their time. While a prune has collect wait, the verdict says once what that means, each block of collect says "paused for a prune: these are the last values", and nothing says what limits it now.

How it reads: if receive → queryable grows, the stage at fault is the one that grows. The admitted → epoch segment is always about the epoch (2 s). The history credit is the only knob the system turns by itself.

The page refreshes by polling every 10 s with the embedded script, which replaces the content and sets the title of the tab. The rate equals the governor tick: a faster refresh shows no new data. The head of the page says "refreshes every 10 s · pause"; "pause" is the link `/status?refresh=off`, a page that loads no script and says "refresh paused · resume" (content that updates by itself needs a way to stop it, WCAG 2.2.2). A refresh never takes what the reader holds: the script skips a tick while the focus is inside the content or text is selected there, and it keeps each open disclosure open. Without JavaScript the page stays valid and the user reloads by hand.

First start. In the first hours of a new installation the first screen is open and leads, in the form that `bigbrotr status` prints then ([cli.md#first-start](cli.md#first-start)), in the same words: the verdict says `first start`, `seen` says since when, or `nothing yet`, and the commands of `try` stand at the end in place of `more`. The head of the block reads "Welcome. Collection has started."; before the first stored event a sentence under it says how long the first events usually take.

A figure that the status document does not hold is not on the page, and neither is a threshold that it does not hold: a part draws the fields of its object and no others.

A place of the bar whose data does not exist yet (Events on the home, before the first stored event) is shown disabled with the reason in its title.

<a id="relay-list"></a>
### Relay list

Two scopes: `collected`, the relays that collect reads now (`collected: true`, [api.md#res-relays](api.md#res-relays)), and `known`, every relay of the registry, the collected ones included. The `scope` filter chooses one; the default is that of [api.md#res-relays](api.md#res-relays), with the count of the other next to it and one click to switch, and one line beside it says what the two are: "Collected: this installation reads its events. Known: these, and those that it only checks." With collect off (a monitor-only installation, `collection.roles` is `["census"]`, or one that only imports) `scope=collected` holds no relay: the relay list, its second tab and the home then open on `scope=known`, the home says "checked by the census" in place of "collected" ([#states](#states)), and the list has the events of the whole record on each relay (`events`) in place of those of 30 days, and is sorted by them. The filters are URL parameters, the same as `GET /v1/relays`.

Two views of the one list, a choice over it, each with the name of its table. **What each relay offers** (`view=directory`) is for a person who chooses a relay: does it answer, how fast from here, does it take writes, does it keep events, who writes there. **What this installation has from each relay** (`view=collection`; "The relays that the census checks" where nothing is collected) is what the record has of it. An anonymous reader opens on `view=directory`, a token holder on `view=collection`.

```text
http://localhost:7070/relays?view=directory&scope=collected&network=clearnet,tor&sort=reachable_share
Relays   List · By country and network · Compare
1,482 relays are collected
1,204 up   261 down, 17 not checked yet or not sure
What each relay offers · What this installation has from each relay
Tor · NIP-77 tested · Search (NIP-50) · Paid · Largest
scope collected 1,482|known 21,604 · network clearnet|tor|i2p|loki · health up|down|unknown
requires auth|payment · NIP 77 tested|42 tested|50 declared|45 declared · [ a part of a host ]   411 match
[ ] relay                      health  reachable, 30 d   open, median 24 h  access         writes             keeps                    declared by      software, NIPs
[ ] wss://relay.damus.io       up      99.2 % of 696 h   88 ms              open           stored, kept 24 h  90 d measured            41,200 authors   strfry 1.0.4 · 11 42 45 50 77
[ ] wss://nostr.wine           up      98.8 % of 690 h   142 ms             auth, payment  not tested         not asked again yet      9,120 authors    nostr-rs-relay 0.9.0 · 11 42
[ ] ws://b4voatfe…ct52c63.onion up     97.1 % of 696 h   1.9 s              open           stored, kept 24 h  no limit seen            212 authors      strfry 1.0.4 · 11 77
[ ] wss://nostr.oxtr.dev       down    61.0 % of 696 h   —                  open           refused            not asked again yet      1,004 authors    strfry 1.0.4 · 11
Compare the ticked relays                                    1–4 of 411 · sorted by reachable, 30 d, then URL · 50 · 100 · 500 rows · Next page →
JSON: /v1/relays?scope=collected&network=clearnet,tor&sort=reachable_share

http://localhost:7070/relays?view=collection&scope=collected&state=active&sort=events_30d
relay                       health  events seen, 30 d  on no other relay, 2026-11, among 1,294 covering  gone with no cause, 2026-11  history                                last check
wss://relay.damus.io        up      31.4 M             0.4 %                                             0 % of 9.1 M ids             all of it, from 2021-01                2 min
wss://relay.nostr.band      up      18.6 M             0.2 %                                             0.030 % of 4.4 M ids         back to 2024-08, still asking          3 min · timeout 10:35 UTC
ws://b4voatfe…ct52c63.onion up      0.41 M             7.2 %                                             0.00026 % of 0.38 M ids      back to 2024-06, the relay refuses …   4 min
wss://nostr.oxtr.dev        down    0.38 M             9.1 %                                             not asked again yet          nothing yet, still asking              5 min · dns, 4th round in a row
```

The answer is the number of relays of the scope, whatever the other filters, and under it how many of them are up and down, from `/v1/relays/count?by=health`: the numbers of the home. "The numbers", closed at the end of the page, has the other counts of the document, each with what it is: the collected and the known relays with their distinct addresses and their CDN addresses (`addresses`, `addresses_cdn`), the aliases with the way to their list, the candidates, the relays that wait and those that refuse. "411 match" is `matching`. Candidates are not in the list.

**The columns of the directory.**

- "health": the word that the census wrote. The interface does not compute health; API, CLI and web show the same word for the same relay at the same moment ([census.md](census.md)). `bb.relay` of SQL has the word of the last round that judged the relay, also while the relay refuses this installation or its last check is too old. Latency never enters the word. Health `unknown` is grey, never red; the title of `down` reads "unreachable from this installation" ([census.md](census.md#life-cycle)). The rule is in the title of the column head.
- "reachable, 30 d": the `reach` of the item ([api.md#res-relays](api.md#res-relays)): the reachable share, and under it the hours it rests on ("of 696 h"); the hours with no verdict are in the title ("24 h unknown"). It sorts with `sort=reachable_share`. No column joins this share and a latency.
- "open, median 24 h": `open_p50_ms`, the median of the census `open` checks of 24 h, TCP connect to upgrade. A latency is compared only inside one network, so the column sorts only with one network in the filter; a Tor relay says "tor" under its value and a relay behind a CDN says "edge", because that time is to the CDN edge.
- "access": the words of `access`: `open`, `auth`, `payment` or both, from the NIP-11 `limitation` and from what the checks saw ([api.md#relay-facts](api.md#relay-facts)); the title says which of the two.
- "writes": the words of `writes`, from "stored, kept 24 h" to "refused"; "not tested" when the probe is off ([census.md#write-probe](census.md#write-probe)).
- "keeps": the measured retention horizon of `keeps` over the declared one: "90 d measured", "no limit seen" or "not asked again yet", with the kinds that the relay drops sooner ("no limit seen, kind 1: 7 d"), and "365 d declared" (q-119).
- "declared by": `declared_by.authors`, the authors whose current kind 10002 lists the relay, seen there or not (q-116).
- "software, NIPs": the NIP-11 software and the declared NIPs; a NIP that this installation saw work ([census.md#checks](census.md#checks)) is in the strong weight, and the title of the head says so. The NIP filter uses the tested value for 42 and 77 and the declared value for the others, and says which.
- One line under the relay name, only when `dm_without_auth` is there: "serves direct-message kinds without AUTH" (q-144).
- A column is drawn when a relay of the page has a value in it, so a fact that this installation has of no relay takes no place.

**The columns of the collection.**

- "events seen, 30 d": `events_30d`, the events of the last 30 days seen on the relay.
- "on no other relay": `seen_on_no_other`, the share of the relay's events of the last complete month seen on no other collected relay, restricted kinds left out ([api.md#denominators](api.md#denominators), definitions in [statistics.md#coverage](statistics.md#coverage)). The relays that covered that month, `relays_covered`, stand once, in the column head: the coverage rule is month-wide, so every row has the same number. The title of a cell splits it by whether the author declares the relay (`seen_on_no_other.declared`). When the month has low coverage every cell says "low coverage" next to the number; the number is never hidden.
- "gone with no cause": the events of the last complete month that the relay did not return to an audit, with no removal cause in the record (`removals.unexplained`), as a share of the ids that the audit compared there, with that count. Removals for the causes that the NIPs allow are on the relay page, never in this column. A relay with no audit reads "not asked again yet". The column sorts with `sort=unexplained_share`.
- "history": how far back the past of the relay is read and whether that goes on, in the words that the core makes of `history` ([api.md#history](api.md#history)). It says nothing of the presence of events. No share stands here: one of what was asked so far is near 100 % at every moment of the walk.
- "last check": `last_check_ms` and its reason from `last_check_reason`. A relay in a refusal pause shows its last check that ran before the pause, with its age.
- A column with no value in any relay of the page is not drawn; one line under the table names those columns with the word of the document ("not counted yet"), once and not in each row.

**Presets, filters, compare.**

- The presets are links above the filters, each a query that the API accepts: "Tor" (`network=tor`), "NIP-77 tested" (`nip=77`), "Search (NIP-50)" (`nip=50`), "Paid" (`requires=payment`), "Largest" (`sort=events_30d`).
- The filters of the API: `scope`, `state`, `health`, `network`, `nip`, `software`, `requires` (`auth`, `payment`), and `q`, a part of a host.
- The directory is sorted by `reachable_share`, and while no relay has a reach by `events_30d`. The collection is sorted by `events_30d`.
- Each row has a box to tick; "Compare the ticked relays" is a GET form to [#compare](#compare), for two to four relays. It needs no script.
- "What the columns count" is one closed disclosure under the table, with the definition of each column.
- "Export CSV" returns the same page as `text/csv`, with every field of the item ([api.md#res-stats](api.md#res-stats)).

**Words and states.**

- A list may shorten a long host in the middle (`b4voatfe…ct52c63.onion`); the title of the cell and the link keep the full URL.
- State words are `active`, `dormant`, `alias`, `blocked`; health words `up`, `down`, `unknown`; an `up` relay with failed checks says them beside the word ([census.md#failing](census.md#failing)). Refusals follow the one rule of [census.md#refusals](census.md#refusals): "waiting (rate limit) until …" in "last check" beside the health word for a run shorter than 7 days; "refuses this installation since …" in place of the health word from 7 days; "blocked by the CDN's bot protection since …" for a run of HTTP 403 with `cf-mitigated`. A `dormant` relay shows its reason: "dormant (down since …)" or "dormant (refused since …)".
- The health is the one word of [census.md#health-word](census.md#health-word), as on every surface: when the census gives no sign of life, or no check of the relay is current, it reads `unknown`, beside the time of the relay's last check (`last_check_ms`). A stale `up` never shows as current. With the census off there is no health word at all: "not measured here" ([#states](#states)).
- On a phone each relay is a block: its name and health, then the facts of the view with their labels, then its box.

<a id="relay"></a>
### Relay page

One page for two readers. A person who chooses a relay asks: does it answer, how fast from here, does it take writes, does it keep events, who writes there. The operator of the relay asks: how does this installation see my relay, what does it ask of it, how do I limit or block it. The page answers first, then gives the detail in tabs. A relay without history sessions is "not asked", not "empty".

```text
http://localhost:7070/relays/wss/relay.damus.io
Relay wss://relay.damus.io
active · up · clearnet · collected · known since 2024-03-11 · aliases /nostr /inbox
99.2 % reachable, of 696 h measured in 30 days
88 ms to open, median of 24 h · 31.4 M events seen in 30 days
Summary · Checks · Collection · Sessions · Documents
```

| Part | Content | Reads | Data from |
|---|---|---|---|
| Title and facts | URL; one line: state with its reason, health, network, collected or not, known since, aliases, "same host also as <twin>"; the refusal words of [census.md#refusals](census.md#refusals) with the pause in force when they apply; the alert facts about the relay | `/v1/relays/{relay}`: `state`, `state_reason`, `health`, `collected`, `aliases`, `twin`, `discovered`, `refused`, `alerts` | v0.3 |
| Answer | on the Summary: the reachable share with the hours that it rests on; under it the open median and the events seen in 30 days. A part whose field has no data is left out. Before reach has data the first part is the open success of 7 days with its counts, and before a round is judged the health word with the time of its check | `reach`, `open_success`, `health`, `latency`, `collection.events_30d` | v0.3; reach v0.10 |

The tabs are `?view=`; the Summary is the page without the parameter.

| Tab | Block | Content | Reads | Data from |
|---|---|---|---|---|
| Summary | Health, 30 days | open and read, daily median; a strip of the rounds of each day by outcome: answered, `limited`, failed, refused and unknown; a day with no round is an empty place ("census stopped: unknown"); before the first closed day one sentence says so, and no empty strip is drawn | `health_days` (`relay_health_day`), `open_success` | v0.5 |
| Summary | Events seen, 30 days | events seen on this relay per `created_at` day (`relay_day`); before the first closed day the events that its sessions received so far, "2,343 events received so far", those of its open sessions too, and how many open sessions have no number yet | `collection.days`; `received.total`, `received.open_sessions` | v0.4 |
| Summary | Fact sheet | six groups, each fact as "name: value", with its base beside it. **Reach**: the reachable share with its hours, the open and read medians of 24 h, the place among the relays of its network (q-121), once "measured from AS 24940, area u0, IPv4 and IPv6" (`latency.vantage`), and the way to its row on `/stats/relay-reach`, which has the unknown and the refused hours and the number of values of each median. **Access**: `open`, `auth` or `payment`; what the relay did with the event of the write probe, or "not tested"; the NIP-11 limits. **Keeps**: the measured retention horizon (q-119) beside the declared `retention`; the share gone with no cause, of the ids audited. **Holds**: events seen in 30 days; the share on no other relay; the share of new events that it delivered first (q-117). **Who writes there**: the authors that declare it; the share of its events from them (`declared_by.events_share`). **Software**: software and version, NIPs declared and tested, the country, or "behind CDN <provider>" | `/v1/relays/{relay}`, `/v1/stats/relays/{relay}` | v0.3 to v0.5 |
| Summary | On no other relay | the share of its events of the last complete month seen on no other collected relay, "among 1,294 relays that covered 2026-11", split by whether the author declares the relay; for a month older than 30 days, "other relays may have held these events before their retention" | `collection.seen_on_no_other` | v0.4 |
| Summary | For the operator of this relay | what this installation is to the relay, below | `live`, `asked`, `received`, `latency.vantage`; `[identity]` of `/v1/meta` | v0.3 |
| Checks | Latest checks | one row per check type with status, reason and detail; `open` with its phases (DNS apart, TCP, TLS, upgrade), the family and the TCP outcome of each family; host-level checks marked "shared by the host"; an address in the CDN ranges as "behind CDN <provider>", with no country and its ASN as "edge network"; the write probe as three facts or "write probe off"; then every check of 30 days, one of collect (`round` 0) as "of collect" | `latest`; `…/-/checks` | v0.5 |
| Collection | Removals | per month, the newest 12: events gone by cause (retention, superseded, deleted, expired, unexplained), events back, ids audited, the unexplained share or "not asked again yet"; the NIP-11 `retention` that the relay declares, when `latest.nip11` has it; the view of the gone events (`bb.transition`) | `/v1/stats/relays/{relay}` | v0.5 |
| Collection | Arrival delay on this relay | per month, the delay of the first live arrival on this relay behind the first live arrival anywhere, in milliseconds, for authors that declare the relay; the head says once "measured from this host"; with no month of it the block is not drawn | `/v1/stats/relays/{relay}`: `arrival_delay` | v0.5 |
| Collection | History coverage | one band per method (history, comparison of ids) on the `created_at` axis, coloured by session result; the gaps hatched with the legend "not asked", and under the bands "Not asked: nobody knows here what the relay has of this time"; the share of the asked time that each covered next to the band; above them, also before the first closed day, how far back the relay is, in words: those of the row of the relay on [/coverage](#coverage), so a window that the operator asked apart is told as it is drawn; "not asked" only where nothing is covered; under them, at a relay that was seen to leave events out of its answers, since when that is known and what can be missing ([collect.md#leaves-out](collect.md#leaves-out)) | `…/-/sessions` (v0.3 data); `/v1/coverage?relay=` (v0.4 data) | v0.3; v0.4 |
| Collection | Spot checks | the two shares of the spot checks per month, the last 12, each with its counts and `not_checkable` beside it; "fewer than 20 answers" in place of a share | `/v1/stats/spot-checks?relay=` | v0.8 |
| Collection | Deletion compliance | of the notes, per month, the last 12: targets told, still served, still announced, removed, unknown; the other kinds are on the page of the question | `/v1/stats/deletion-compliance?relay=` | v0.8 |
| Collection | Selective absence | of the last closed month, or of the one before it while that has no number, per kind, the 12 with the most: expected, missing as never or refused and as removed, with denominators; the author cells that pass the thresholds, each with the list of other explanations; the relay's stated limits | `/v1/stats/selective-absence?relay=` | v0.8 |
| Sessions | Sessions by status, 7 days | a table method × status with the meaning of each status (`inconsistent` and `refused` included), counted from the newest 500 sessions of 7 days, and it says when there are more; then every session | `…/-/sessions` | v0.3 |
| Documents | NIP-11 document | declared NIPs beside tested NIPs; `limitation` and `retention` as the relay states them; the current document as escaped text, the time fetched, a diff against the previous version | `latest.nip11`, `tested_nips`; `…/-/nip11` | v0.5 |

The fact sheet draws a row only when its field has a value or a word for none. The place among the relays of its network is `reach.place` of `reach.places` (q-121), the measured retention `keeps` with the day of the last audit (q-119), the first arrivals `collection.arrived_first` with its month and its live events (q-117), and the authors that declare the relay `declared_by` (q-116). "Reads" and "Writes" have the words of `access` and `writes`, those of the list.

- **One number for "is it reachable".** The headline is the reachable share of `reach`, with the hours it rests on. The open success of 7 days is its detail in the fact sheet, and the rounds of each day in "Health, 30 days".
- **The Summary shows before it lists.** The health and the events of 30 days stand first, each over the whole width; the facts come under them, each once, beside the share on no other relay and the block for the operator.
- **Why tabs.** The Summary reads two documents (the statistics with `since=` 30 days ago, so that they do not count every month), besides `/v1/meta`, which every page reads for its context line and `serve` keeps in memory, one copy for each class of caller. A page with every block reads six, and ten at v0.10, each against the anonymous quota ([api.md#access](api.md#access)), and it is twice as long on a phone.
- **For the operator of this relay.** The block speaks to the person who runs the relay:

```text
For the operator of this relay
This installation reads the relay as  bigbrotr/0.6.0 (+https://bigbrotr.com/operators)
In the last 24 h: 1 live socket · 0 history sockets · 45 checks · 1,110,526 events received
Today (UTC): 31 connections · 412 requests · 17 MB of history · 0 refusals
What it asks, how often, and how to limit or block it: bigbrotr.com/operators
Contact of this installation: ops@example.org
```

  The second line is `live`, `latency.checks` (the census checks of 24 h) and `received.last_24h` (what the relay sent, repeats of known events included). The third line is `asked`, in the words of `relay show` ([cli.md#relay](cli.md#relay)); with `asked` null it is not printed. The contact is `[identity] contact`; with none set the line is not printed. With a refusal in force the block opens with the refusal line and "The pause is respected: no request until 11:12 UTC."
- The place a network time was measured from stands once, in the Reach group. Health and the events seen say no more of whose view they are: the context line says it ([#context-rule](#context-rule)).

The page of an alias shows "alias of <relay>" with the link and "decided on" with the date of that decision (`alias_at_ms`: a test, an import or `relay alias`), and nothing else.

A known relay that is not collected (`collected: false`: it is not `active`, `[collect] relays` is a list that does not name it, its network is off, or collect is off) shows the census parts (title and facts, the Reach, Access and Software groups, health, the Checks and Documents tabs) and says "not collected" on every block of the record (the Holds and Keeps groups, events seen, the Collection and Sessions tabs), with the one of these causes that is true of it. A relay that no census round checks (outside a `[collect] relays` list) says "not measured here" on the census parts too.

<a id="compare"></a>
### Comparing relays

`/relays/compare?r=<url>&r=<url>` puts two to four relays side by side. It is the third tab of Relays, and the target of the compare form of the relay list.

- One column per relay that is known here, one row per fact, in the six groups of the fact sheet of [#relay](#relay). Each number keeps its own base ("99.2 % of 696 h").
- An address that has no facts here has one line over the table, and no column: "not known here" with what the URL rules changed in it, "no address of a relay" with the reason, or "waits for its first check".
- Under the table, per pair, the overlap of the last complete month in words: "70.8 % of the events of relay.damus.io are also on nos.lol; 79.3 % the other way", from the stored pair (`relay_a` and `relay_b` of `/v1/stats/overlap`). A pair outside the stored set says "not among the 1,000 relays with the most events of the month" and names SQL recipe 13. Before the first monthly run of `overlap` the page has no such lines.
- The health strips of 30 days, one under the other on one time axis. In "The numbers" the address of a relay stands once, beside all its days.
- A latency row is shown only when every relay is on one network; else the row says "not compared across networks".
- A relay whose read fails, or whose statistics alone do, has a notice over the table, and the other relays stand ([#speed](#speed)). With fewer than two of them the page is that failure: whether there is something to compare is not known.
- An alias is compared as its relay, the one at the end when its target is an alias too. With fewer than two relays that are known here, or with more than four, the page says how many it takes, with the list link and four fields that have the given addresses.
- The page reads, per relay, `/v1/relays/{relay}` and `/v1/stats/relays/{relay}`: the documents of `bigbrotr relay show` and `bigbrotr stats relay`. It has no document of its own.
- On a phone the table scrolls sideways with its first column fixed; two relays fit.

<a id="event"></a>
### Event page

The page that no other Nostr tool gives: one event, whether it is where its author says they write, which relays had it, when each one first had it, with which proof, and whether a relay did not return it when asked again.

```text
http://localhost:7070/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b
Event · kind 1 (text note)   id recomputed ✓  signature ✓   note1n5ku2g4lx5m8…p4sp9yzg7
27 of 1,482   relays had it
24 still serve it · 2 still announce it
< 2 s   after its date, first seen live
24 served it, 2 announced it · absent at the last check on 1,204 · not asked 230 · refused 14 · not provable 8
On 3 of the author's 4 write relays (their kind 10002 of 2026-10-01, the list of that time stored here) · absent as of 2026-12-01 on 1: wss://nostr.example.org
1 relay did not return it when asked again (no cause in the record) · cited by 14 notes · reactions 31 · reposts 3 · zaps 2
When each relay had it: time after the date of the event, log scale · live sightings
Content (plain text · links not followed)
  mara · npub1wj67tmnqhygm8…q7gemf6 · mara@example.org (as written, not checked)
  Ran the relay overlap numbers again on last month. …
  2026-11-28 14:03:11 UTC · tags: t ×2
Still on 26 relays: served 24 · announced 2 · first seen per relay and method
relay                     presence  method  first seen (UTC)           after its date    later                  session
wss://relay.damus.io      served    live    2026-11-28 14:03:11.412   < 2 s             —                      81204331
wss://relay.nostr.bg      served    req     2026-11-28 17:05:02.118   found by history  —                      81266012
wss://nostr.oxtr.dev      announced neg     2026-11-30 18:01:44.530   listed by NIP-77  —                      81402118
Absent at the last check: 1,204 relays · list them with their proofs       Unknown: 252 relays · list them with the reason
Not returned when asked again: 1 relay
wss://relay.snort.social  served 2026-11-28 14:03:11 · not returned 2026-12-02 15:10 (audit, session 81630044) · transition gone · no cause in the record
Signed event (exactly as stored) · one click selects it
How it is counted · Cite, download, query
```

- **The answer** is how many relays had the event, of those that have a word on it: those that collect read, and each other one that an import says had it. A relay had it when it gave or announced it once, so `served`, `announced` and `gone` of the presence are counted: one that lost it since had it too. Where some did, the line beside the number says how many "still serve it" and "still announce it", which is their last word: no audit since found them without it. One whose copies were removed here is unknown, and one that never gave it is not counted, also when it dropped all of that age. Under it stands the presence line, whose parts add up to that number of relays; no part is hidden because it is unknown.
- The next line says whether the event is on the relays where its author writes. It reads `write_relays` of the event document ([api.md#res-event](api.md#res-event)): the author's kind 10002 version that held at the event's `created_at`, never the current list. It names that version with its date, says that only the versions stored here count, and names each declared relay where the event is `absent` (with its date, "absent as of D") or `unknown`. Without a stored version for that time it says "the author's relay list of that time is not stored here".
- Under the presence line stands a meter of four parts (served, announced, absent, unknown), so that the share that is unknown is seen at once; with a relay that was not asked for the time of the event, one line says how many: "230 relays were not asked for the time of this event, so nobody knows here whether they have it." It promises no later answer: a relay whose history is off, or whose first asked day is later, is one of them.
- The presence line is in words, with its denominator and its instant: "served by", "announced by", "absent with proof on", "absent at the last check on" (each relay's proof has its own date, `absent_as_of_ms`), then `unknown` split by its reason from `presence.unknown_by_reason` ([api.md#presence](api.md#presence)): "not asked" (`not_asked`), "refused", "not provable" (`not_provable`), "private kind" (`restricted_kind`: relays give it only to the keys that it names), "removed here" (`removed`). A reason with 0 relays is not printed. The parts add up to the denominator. The page never says that a relay lacks the event only because it is missing from the list.
- Under the answer, smaller, stands "3.1 s after its date, first seen live": `sightings.first_live_ms` minus `created_at`, and "< 2 s" under 2 s, because `created_at` has whole seconds and client clocks differ by seconds. Where there is no such time, the lines under it say why: "never seen live: history found it" when the field is `null`, "never seen live: it came with an import" when `by_method` has no `req` and no `neg` either, and for an event whose author wrote a later time than its arrival "dated 59 min 58 s after we first saw it", never a minus, with no chart of the arrivals, whose axis is the time after the date. That chart is there from the second relay on that gave the event live. In the same lines "relays did not return it when asked again" is `presence.gone`, with its causes from `presence.gone_by_cause` (only `unexplained` has no cause in the record; "deleted not collected" stands beside them while the requests to delete are not known), and the counts are `references`, each a link to its rows ([#pages](#pages)).
- The timeline has a logarithmic x axis of time after `created_at`, with ticks at 1 s, 1 min, 1 h, 1 d. It shows only `live` sightings: their time is the arrival at this host. `req` and `neg` sightings are in the table as "found by history" or "listed by NIP-77" with their first-seen time, never as a delay. The first ten live sightings have a row each, and the later ones are marks on one shared row, where two marks closer than half a percent of the axis are one.
- "Seen on", or "Still on" where a relay did not return the event when asked again, is only a heading; it always splits into served and announced. The method of a copy that the relay gave only after a login says it ("live, after a login"), here, in the list of the relays and in the numbers of the timeline. The table lists the served and announced relays; the two links open the absent relays with their proofs (a session or a `gone` transition) and the unknown relays with their reasons. A relay that served the event and did not return it to a later audit is listed under the heading "Not returned when asked again", with its first sighting, the time of the audit that did not get it, and its removal cause; the values `gone` and `back` of the transition are printed as stored, and `horizon` stands for a relay whose horizon the event is below. It is one of `presence.gone` and counts as absent. The heading says what was observed: the audit asked and got no event; whether the relay serves it to another reader is not known, and a `back` row can follow.
- "cited by 14 notes · reactions · reposts · zaps" are the exact counts of `references` ([api.md#res-event](api.md#res-event)), through `tags` (`#e`). "Cited by notes" counts kind 1 events that tag the event: replies, mentions and quotes alike.
- Content is plain escaped text. Links are visible as text and not followed. No remote images or avatars: the avatar is generated from the pubkey. Content over 4 KB, or over 8 KB in the HTML, is cut, with "show all" as a separate URL, and a signed event over 12 KB in the HTML stands there alone. NIP-05 is shown as written and never fetched.
- The id stands in the title, whole, and in the signed event; the facts beside the content have what the title does not have. Its one source is in "Cite, download, query" ([#text](#text)).
- The page finds the event first. Then two reads run side by side, never more: where the event was seen (its sightings, its presence and the first relays, from one read of each view), and beside it the marks, the references and the profile of the author. The second one takes a slot only while half of the slots of the caller's class stay free after it; else the two run one after the other ([api.md#budget](api.md#budget)). All parts of the event share the time of one request. A read that fails takes its own part alone ([#speed](#speed)): without the relays no number and no word speaks of them, without the marks no line says which version it is, and without the profile the author line says "name not read".
- The signed event block shows the event exactly as stored, as escaped JSON text, selected whole by one click ([#technology](#technology)). For `lean` and `meta` it says which fields were not kept.
- A coordinate (`naddr1…` or `kind:pubkey:d`) shows the current version, with "current version of 30023:74b5…:my-post · 4 versions stored"; an older version opened by its id says "replaced by a newer version" with the link.
- The author line shows the npub, and the name and NIP-05 from `/v1/authors/{pubkey}`.
- **A deletion request that marks the event.** When `marks.deletion_requested` is true the page says "The author asked to delete this event on 2026-12-04 10:12 UTC (kind 5 event 7a3e…9017). Since then: not returned when asked by 19 relays · still served by 3 · still announced by 1 · unknown 1." The request is `deletion_request {id, created_at}` of the document; the last sentence is the presence of the page, split at the time of the request; a relay of which only the id came since is "still announced" ([statistics.md#deletion-compliance](statistics.md#deletion-compliance)). The page says "asked to delete", never "deleted": the event is on the page. A vanish request reads "The author asked to vanish on D" (`marks.vanish_requested`).
- **What this installation keeps** of the arrivals is said where it changes the number: "arrivals kept: of every relay", or since when. The level of the event stands in the signed event.
- **An encrypted kind.** The content block reads "Encrypted kind. The ciphertext is not kept (level lean). Kept: id, pubkey, kind, created_at, tags, sig, content length 412 B. BigBrotr never decrypts." For a restricted kind one line stands under the presence line: "Relays serve this kind only to the keys it names, so its absence cannot be shown."
- "Cite, download, query" gives the URL of the page at this instant, `/events/<id>?at=<instant>`, beside the JSON link.

<a id="coverage"></a>
### Coverage

How much of the past this installation really has, and where the holes are. Under the title one line says what the word means: "A relay covers a month when this installation has read at least 90 % of the month there." The answer is the share of the collected relays that covered the last complete month, with the change on the month before. Under it one chart: each month from the left to the right as a stacked column of five parts (covered, partly, refused, paused, not asked), which add up to the relays collected in that month, in the looks of the bands under it: green, yellow, a red outline, grey, and for "not asked" the hatch, which on this page means nothing else; the months with `low_coverage` stand under the chart, those in a row as one: "Low coverage, under 80 % covered: January 2026 to March 2026, June 2026". It reads `by=month` ([api.md#res-coverage](api.md#res-coverage)), the same data as `bigbrotr coverage`. These months are the denominators that the statistics pages print ([api.md#denominators](api.md#denominators)).

The month that still runs is an outline with "so far". Then one row for each relay, from `by=relay`: a small coverage band on the `created_at` axis, how far back the relay is and whether that goes on ([api.md#history](api.md#history)), with the share of the asked time that its sessions covered when a part of it is missing, and the number of its stopped windows, which leads to the sessions of the relay and what stopped each, 20 relays on a page at most, also with a higher `limit`, because each has a drawing: the next page has the others, and the document as many as `limit` says. A time that one method covered is covered, whatever the other one gave; the methods stand apart on [the page of the relay](#relay), and with the filter `method` a row is what that method alone gave. The bands stay bands: they show where the holes are. Under a pointer a window has its result and its days: the widest windows of each band first, as many as the page has room for ([#speed](#speed)), and on the page of one relay each window that a finger can meet. A band never draws a second as a month: times under a pixel of the narrowest band are joined, and the piece has the look that holds the most of its time. What is too short to see is in words: the title of a band has the time of each look ("covered up to a point: 11 seconds"), and beside the number of the stopped windows, and beside their months on the page of the relay, stands their time in all, where it is under a month. So the list and the page of a relay say the same of it. A time that no session asked for is a hatched hole, and a hole is a warning: one under 2 px, or one that no piece shows, breaks the band by 2 px, the longest ones first and 12 px apart, so that many of them do not look like one long hole. The rest of the last closed day after the last session is no hole, as long as it is under these 2 px. A row that takes more bytes leaves the bands less room: the words under a pointer go first, and then times under 2 px are joined. They are never joined further, because covered months would then be drawn as not asked: a page with very long addresses is longer than its budget. Filters: network and state; method and status, whose words are those of a session, are closed under "More filters" while neither is in force, and "How it is counted" says what each status covers.

The lists are counted once a day. Before the first time the page has none of them and no filter, but how far the history is, from the status document: "The past: 134 of 698 relays done, 223 begun. This installation asks the others in turn.", and when the lists come. It never says that nobody was asked while somebody was. An installation that reads no relay says that there is nothing to count, and promises no day.

<a id="events"></a>
### Event list

A form with the filter fields (words, ids, coordinates, authors, kinds, tags, since, until, relay) and the order (newest first, or as they arrived here), a table of events, a "next page" link with the cursor, and the number of matches. The URL carries the filter in the API's encoding. The form is a `POST` that answers `303` to that URL, so a secret key in a field gets into no address ([#access](#access)). With the order of arrival each row shows its arrival time (`arrived_ms`), and the last page keeps a "check for new events" link with the cursor ([api.md#arrival](api.md#arrival)).

- **The list is the search page.** The field "With the words" is always in the form, with the grammar of [api.md](api.md#search). While the search is off or its index is being built, the state stands beside the field: "search off on this installation", "text index building (41 %), the newest months first: a search reads the months that are ready". The page then says from which time on it read the events ([api.md#search](api.md#search-building)). The results are newest first. A page that its budget ended before it was full says to which time it read, with the link to go on.
- <a id="newest"></a>**The newest events end now**, at the second of the request, in the list and in a search: an event of the year 2100 would stand on top of the list for ever, and one dated 14 minutes ahead over every event of the last 14 minutes. The other lists give the clocks of authors 15 minutes ([api.md#newest](api.md#newest)). A line gives the number of the events that are dated later, with a link that shows them. A filter with an `until` of its own, with ids or coordinates, or that starts later has no such end. The next page goes on where the page stopped: its cursor holds the end. A count has no end of its own, so the link to it carries that of the list.
- <a id="total"></a>**The total.** The rows come first. On the first page the number stands over them: with no filter the events that the record has got, from relays and from imports, as `stored` of the status document has them ("2,431,118 events stored so far"); with a filter the exact number up to 10,000, then "More than 10,000 events match", with a link to `/v1/events/count`; for whole days of kinds the exact number at any size, where the statistics give the one of now ([api.md#count-of-days](api.md#count-of-days)) in the time that the page waits, less the events that are dated later; for words "At most M events match", M being `matching_at_most`, or without it the number of any other filter. With `untagged_kinds` the number is "At least 12 events match". The count runs beside the rows with a budget of its own, 10 M rows and a tenth of the time of the request (start values), and the page waits for it 0.5 s at most ([api.md#beside](api.md#beside)): over either the line says "More than" the rows of the page. After the number stands how complete it is, in the words of every other door ([api.md#counts](api.md#counts)): "5 events match, stored here so far; 1 of 3 relays read for this time". The number of all events stands alone: it asks for no time.
- **A filter that is refused keeps its form**, open, with every value as it was written and a sentence for each wrong one: "`note` is not a kind: a number from 0 to 65535". A filter over the budget shows the `422` text with the fields to add, as a list of links that add them. A query with no word, or a search that does not run, shows its text in the same way.
- A deleted, vanished, expired or replaced event stays in the list, with its mark (`marks` of the item: "deletion requested", "vanish requested", "expired", "replaced") behind its content.
- A column that would hold one value on every row is not drawn: Author with one author in the filter, Kind with one kind, the level while all rows have the same. The filter line prints `since` and `until` as dates ("created from 2026-11-01 00:00 UTC"), with the seconds in the title.
- A kind of the filter at level `skip` gets the line "kind 20001 is not collected by this installation", from `skipped_kinds`; when every kind of the filter is at `skip` the list is not drawn (`items` is `null` and `missing` says "not collected"), never an empty list ([api.md#res-events](api.md#res-events)). A kind of `untagged_kinds` gets a line too. The list stands under "There can be more events with this tag: stored events of kind 7 can be without their tags, so a filter by a tag can miss them"; with nothing found it is not drawn, and the line begins "Not measured by this installation" ([statistics.md#untagged](statistics.md#untagged)).
- For a reader without a token a line under the list names the kinds that it leaves out, from `restricted_kinds`: "The kinds 4, 78, 1059, 30078 (private messages and the data of applications) are left out, stored or not: this installation shows them only with a token." A line "Shown only with a token" has the asked coordinates of `restricted`. An asked id with no event here is "Not stored here, or shown only with a token", whatever the kinds of the filter are, and a list of which such kinds are left out is empty with "No event that is shown without a token matches this filter", and with no number: the words are the same whether a private message with this id is stored or not. Where there is no list, because every kind of the filter is such a kind or the others can have lost its tag, a notice names them. The author page says under its kinds that these are in none of its numbers ([api.md#without-a-token](api.md#without-a-token)).

<a id="author"></a>
### Author page

For one pubkey, the page answers the three questions of an author about their own key: where are my events and since when, are my deletions followed, what is kept of me. It answers first: the events seen, in large, with the relays that had them; the lines under it; and the events of each month as columns, in the first screen. Then come the latest events, then the detail. A block with nothing to show is not drawn: one line at the end names those blocks, with the reason ("Not here: the kinds of its events, the relays that had its events, its followers and other counts, the followers that it gained and lost (not counted yet). A day is counted after midnight UTC, by 00:30."). The name, the profile and the relay list are the current ones at the time of the request ([api.md#res-author](api.md#res-author)), so an author of today has them. The page may be read by anyone, so it never says "your events".

```text
http://localhost:7070/authors/npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
Author npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6
mara · mara@example.org (as written, not checked)
1,840 events seen on 37 relays, from 1 January 2023 to 8 December 2026
In 90 days: 4 events on one relay only · 2 on no declared relay
Declares 4 write relays (kind 10002 of 2026-12-05). Seen of expected, last 90 days: relay.primal.net 61 of 61 · relay.damus.io 59 of 61 · nos.lol 48 of 52 · paid.example.net not covered
Asked to delete the event 5e1f…1e0f on 6 December: 3 relays did not return it when asked · 1 still served it · 1 still announced it · 1 not known
Events per month, by the date that the author wrote   ▂▃▃▄▅▅▆▆▇▅▆▇
```

The answer is `events`, `found_on`, `relay_list` and `relays_per_event`; the lines under it are blocks of the page.

| Block | Content | Reads | Data from |
|---|---|---|---|
| Title and facts | the npub in full; the generated avatar, the name, the NIP-05 name "as written, not checked", the events seen, the first and last `created_at` | `profile` (`events`), `events`; before the first closed day the sum of `months` | v0.4 |
| Events per month | one column for each month of `created_at`, from the first one on | `months` (`by_author`) | v0.4 |
| Latest events | ten of the author's events, the newest first, by the same rule ([#newest](#newest)); a link to all of them | `/v1/events?authors=` (`by_author`) | v0.4 |
| Declared relays (outbox check, 90 days, or the newest 1,000 events of an author with more: the head then says so and from which day, [api.md#outbox-newest](api.md#outbox-newest)) | each relay of the current kind 10002, those to write to first, with its marker, the day since which the author declares it, and `seen` of `expected` as a meter: the author's events of the last 90 days that the relay was expected to hold (the current version, neither deleted nor expired, [api.md#outbox-counted](api.md#outbox-counted); declared at their `created_at`, arrived while provenance was on, removed by no prune, proved by a session of the relay, above its retention horizon) and was seen holding; when nothing was expected, the reason in words (not counted yet, over budget, not collected, not recorded, removed, not covered, below retention, no event of the 90 days that this relay has to hold, a read relay), never "0 of 0" | `relay_list` (`relay_list`, `events`, `deletion`, `write_relay_span`, `prune_log`, `sessions`, `retention`) | v0.4 |
| Where the events are | the ten relays with the most events of this author: relay, events, declared or not, the share of the events of the relay whose authors declare it (`declared_share`), the first insert day of an event of this author from it (`first_insert_day`) | `found_on` (`author_relay`, `relay_declared`) | v0.4 |
| Relays per event, 90 days | the author's events of 90 days by the number of relays seen holding them, as a distribution; two numbers: on one relay only, on no declared relay; how many of the events are counted, and how many have no relay in the record | `relays_per_event` | v0.4 |
| Deletion requests and what followed | the latest requests of the author: the request, its targets, and per target the relays that did not return it when asked after the request, those that still served it, those that still announced its id, and the unknown ones; each target links to its event page; a request that is stored without its tags says so | `deletions` | v0.8 |
| Events by kind | a ranked list: kind, name, events, their share; the storage level of the kind and what is kept, where it is not all | `kinds` (`author_kind`) | v0.4 |
| What is kept of this key | the words below | `kinds`; `levels` in the periods of `collect` and `[identity]` of `/v1/meta` | v0.4 |
| Profile | the "about" text, the date of the profile version and the number of stored versions | `profile` (`events`) | v0.4 |
| Rank and counts (v0.10) | the measured counts first: followers, muted by, reports received and sent, notes, replies, reactions received, first `created_at`, the cut; then the rank (0 to 100), its position and score, with the run line (cut, seeds and their hash, nodes, with a stored list, with no out-edge, edges, passes, converged; [statistics.md#rank](statistics.md#rank)) and the sentence "an opinion from the point of view of these seeds"; "no ranking: set [rank] seeds, for example your own key", "no converged run yet", "the follow graph is over the memory bound", "no ranking: the count of it failed, and it is tried again", "computed anew, back some minutes after the statistics are complete" or "not in the follow graph" in place of a rank; the counts stay. A count that is not known says why in place of its number: `not counted yet` for the own events of a key that is stored since today, never 0. The notes and the reports sent lead to the list of these events; beside a count of what others wrote stands the link to the list of the events that name the key, with the older versions of a list too. A seed is a text: this installation can hold no event of it | `counts`, `rank` (`author_counts`, `list_span`, `rank`, `rank_runs`) | v0.10 |
| Followers gained and lost (v0.10) | followers gained and lost in the last 30 days, with "only the follow lists this installation stored" | `follows_change` (`list_span`) | v0.10 |

"declared since" is `declared_since` of an item of `relay_list`; the first insert day is `first_insert_day` of an item of `found_on` (a day, not an instant: the table keeps no first-seen time per author and relay). Two blocks have a cap and say how many they counted: the relays per event (the newest 1,000 events of the window) and the deletion requests (the newest 20). A block whose field is `null` is not drawn, and a line at the end of the page says why.

**What is kept of this key.** The block states facts of this installation about the kinds of this key, and promises nothing:

```text
What is kept of this key
This installation stores public events that relays serve. It collects by relay, not by author.
Kept in full: kinds 1, 30023, 10002, 3, 0, 5.   Kept without content: kind 7 (level lean).
Encrypted kinds (4, 1059): the ciphertext is not kept. The id, the time, the tags and the
  signature are. BigBrotr never decrypts.
A deletion request is stored and marks its targets. A marked event stays in the record of this
installation, and every reader gets it as it is stored, with the mark.
The operator of this installation: Example Observatory, ops@example.org
```

  The kinds and levels come from `kinds`; the paragraph on deletion requests is the same on every installation ([config.md#marked](config.md#marked)); the last line is `[identity]` and is not printed when none is set. The project handles no removal requests ([product.md#out-of-scope](product.md#out-of-scope)); the contact is the operator's.

- **Words.** "events seen", never "all events of this key": the installation sees a part. "expected", with its three conditions said once in the head of the block. "not returned when asked on D", never "deleted from the relay". "still served on D", never "ignored the deletion": a relay may never have received the request.
- A kind stored `lean` says "counts are exact, content is not kept"; the level and these words are columns only for an author with such a kind. A one-time key (`one_time_key`) says "every event of this key is of a kind that a fresh key signs each time: it is in no author statistic".
- An author with no stored kind 10002: "No relay list of this key is stored here. So this page cannot say whether the relays that the author names have the events."

<a id="kinds"></a>
### Kinds

`/kinds` lists the kinds that this installation saw, and `/kinds/{kind}` is the page of one kind: what it is, how much of it there is, who uses it, where it is held. Every page that names a kind links here.

- A family has the word of the API for its name, but for `media`: a page says "media, files and torrents", because "media" is read as photos and video, and the family has every kind of a file and of a torrent too.
- `/kinds`: one table, sorted by events: the kind with its name, its NIP and its family, the events of the month, the change on the month before, the keys that signed it, a small series of 13 months; on a narrow screen each kind is a block, with the name of the column beside each value. The month is that of the answer of every question ([#stats-page](#stats-page)): the last closed one that has events, else the running one. A row of links keeps one family, under a line that says what a family is; 35 kinds on a page at most, also with a higher `limit`, because each has a drawing; the others by the cursor of the document. The rows are `/v1/stats/events` with `by=kind`, `period=month`, `sort=events` and `compare=previous`, which is the file of the page too (`format=csv`); the months of the series are the same document over the 12 months before, the keys `/v1/stats/author-volume` for the same month, and the name, the NIP and the family `/v1/kinds`, these three for the kinds of the page.
- `/kinds/{kind}`: the title "Kind 30023: long-form content"; the facts of `/v1/kinds?kinds=30023` in words: the NIP, the family, what becomes of an event ("a newer one of its author replaces it", "a newer one of its author with the same name replaces it", "relays need not store it"; nothing for a class `regular`) and what is kept of it here ("kept whole here", "kept here without its content", "kept here without its content and most of its tags"); then the link to the latest events, `/events?kinds=K`. The class and the level in the words of the protocol and of the file are in "How it is counted". Four figures, each a link to its question for this kind alone: events of the month with the change; keys that signed one, with the change and the share of the ten most active; the median relays seen holding one (`relays_p50`), with the share on one relay only; the p50 bucket of the first live arrival. Blocks: events by month; keys by month. "Where it is held" is one line of "How it is counted" that names the SQL view `bb.relay_kind_month`, with the statement under "Cite, download, query": a list of the relays of a kind reads about the whole of its table, which is the budget of one anonymous request ([api.md#res-kinds](api.md#res-kinds)), and a count with no bounded read names its view ([#pages](#pages)).
- Reads of the page of one kind: `/v1/kinds`, `/v1/stats/events`, `/v1/stats/author-volume`, `/v1/stats/replication` and `/v1/stats/delay`, each with `kinds=K`. A figure whose document has no number for the kind has the word of its case in its place ([#state-of-a-period](#state-of-a-period)): a gift wrap has no keys, no relays and no delay, "not counted for this kind", and in the first month the keys are "not counted yet", with the time of that count. Each figure has the state of its own document: the coverage of the relays is that of the kind.
- A kind at level `skip`: "kind 20001 is not collected by this installation", and no chart. A number with no name in the registry: the counts, with "no name in the kind registry of this release" in the place of the NIP and the family, and the number alone as the title. A kind with no event in the last 12 months: "No event of kind 9735 seen", with the time that was counted. Before the first counted month `/kinds` lists the 35 largest kinds so far, with the numbers of the home and what each kind is, and both pages say when the first count is. A number over 65535, or one that is not written as the kind is (`01`), is no page: `404`.

<a id="stats"></a>
### Statistics

`/stats` is the catalogue of the questions; each question has one page, `/stats/{question}`, on one template; `/stats/summary` holds the headline numbers month by month. Relay statistics are on the relay page.

<a id="stats-index"></a>**The index, `/stats`.** The questions stand in five groups by what they are about, not by release: a reader does not know what a release holds. Each group has a token: it is the value of `theme` in the list document and the anchor of the group on the page (`/stats#spread`). The anchors `size`, `protocol` and `money` lead to `published`, `outbox` to `relays`, `speed` to `spread`.

| Group | Token | Questions |
|---|---|---|
| What is published | `published` | events per day and per month and kind (`/stats/events`); events by family and by defining NIP (the parts of the same page); the kinds ([#kinds](#kinds)); clients and bridges (q-124); the most cited events of a day (`/stats/cited`, v0.8); receipt amounts (unverified) (`/stats/zaps`, v0.10); the headline numbers over time (`/stats/summary`), from `links.summary` of the list document |
| Who publishes | `keys` | the keys that signed an event per day, week and month, with the one-time keys apart (`/stats/authors`); keys per kind, NIP and family, and the share of the most active (`/stats/author-volume`); cohorts and returning authors (q-111); the ranking ([#rank](#rank)) |
| The relays | `relays` | the relays ([#relay-list](#relay-list)), with the authors that declare each (q-116); relay reach (`/stats/relay-reach`, v0.10); the relay census over time (`/stats/relay-census`); measured retention (q-119); relays by country and network ([#map](#map)) |
| Where the events are | `spread` | relays seen holding each event (`/stats/replication`); relays needed to see the events (q-112); overlap between relays (`/stats/overlap`); events seen only inside one group (`/stats/one-group`); relays per author (q-113); concentration (q-115); delay of the first live arrival (`/stats/delay`); which relays deliver first (q-117); arrival spread (`/stats/arrival-spread`, v0.8) |
| What is deleted or missing | `removal` | deletion and vanish requests (`/stats/deletions`); events gone by cause (q-118); what relays did with a deletion request (`/stats/deletion-compliance`, v0.8); answers to id checks (`/stats/spot-checks`, v0.8); author-selective absence (`/stats/selective-absence`, v0.8); no audited holder left (`/stats/no-holder-left`, v0.8) |

- One row per question: the question in words, as a link; "the answer now", one sentence with its period; a small series of 13 months where the question has one; the change on the period before. "complete to" stands once, in the head of the page; a question whose table is behind shows its own in its row.
- A question that this installation cannot answer has the word of its case in the place of the number, with the words of [#states](#states): "not collected: this installation runs only the census"; "not recorded" for the spread of an installation with provenance off; "not counted yet" before the first closed day; "not counted yet: an event has 7 days to arrive on other relays" for the arrival spread in the first week, which has its first numbers in the second one. A reason of three rows or more stands once, over the table ("not counted yet: a month is counted after its end"), and the rows have the word alone; the hour of the first count stands in the notice of the page alone; a reason of one row or two stands in the row. A question with no answer now, whose number the log does not have yet (`<question>.now` in `missing`), has the same words in the place of the number, never a 0. A question whose answer is no single number says what its page is: "a list of relays", "a list of events", or "its numbers are on its page". "What was seen on one relay?" has no page of its own: each relay page answers it, so the row "Relays: which there are, and what each offers" stands for it. A question whose page is not built yet says so in its row, with the way to its document and its command (`bigbrotr stats <question>`). A question of a later release is not listed.
- No row has an empty answer. Four pages that are no question of the list stand in it with a short answer of their own: the headline numbers ("of the 4 numbers here that have a change, 3 rose and 1 fell"; where all were read from different relays, "not comparable: the last two months were read from different relays"), the map (the country with the most relays, and with no place for any relay, or no geo database in the configuration, the network; with others that have as many, "DE and 2 more have the most"), the kinds (the kind with the most events of the month, and before the first counted month the largest kind so far, rounded as on the home; beside another with as many, "is one of those with the most") and the ranking (its first key, with its name beside it). With no answer a row has the word of its case, for the ranking the words of `/about` ("no ranking: no seeds"). The row "Relays" of the list of the relays has no answer of its own: it says "a list of relays".
- The questions come from one document, `GET /v1/stats` ([api.md#res-stats-index](api.md#res-stats-index)), and the answers of the four pages from one row each of their own documents: a read that fails takes its own row alone. The list document has each question with its name, `meaning`, `theme` (a token of the table above), `now` (the answer now, with its `change` and its `series`) and its state; a part of a row whose field is `null` is not drawn. A question with a q number enters the index with its document.

<a id="stats-page"></a>**One page per question.** Every question page has the same parts in the same order:

1. The question in words ("How many events were published?": one text for each question, in the core, the same on every surface: no page has another title), under its breadcrumb (`Statistics › Where the events are`), with its "i": the field `meaning` of the document, printed unchanged. A question as a title says what the page answers, and it is what a search engine shows.
2. **The answer: one large number**, its period in words and its change. At most two other numbers stand after it, on one line and smaller. It is of one month (of the relay census, of one day), by one rule on every question page: the last closed month of the request; while that has no number, the last month that has one, which can be the running one ("in December 2026 so far", with no change, because it has fewer days). The month is named in the words of the answer. With no number in any month, a notice stands in its place and says why in one sentence: the numbers end before the request, no month begins in it, the kind is not collected or left out of the question, the month is counted after its end, or none has a date in that time.
3. One row of links that change the question: the period (`30 days · 3 months · 12 months`, by month `3 months · 12 months · all`; so many months, the running one with them), by month or by day, and with a filter the kinds of it and the way out. "Other dates and filters" opens the form, whose fields are the parameters of the question with the same names: `since`, `until`, `month`, `kinds`, `as_of`, on the page of the headline numbers `name`, on the page of the most cited events `reference`, on the overlap page `largest`, `group_containment`, `group_min_shared`, `relay_a`, `relay_b`, on the pages of the relays `relay` and the numbers that a share or a row needs (`min_answers`, `author_share`, `relay_share`, `days`, `min_checks`, `network`). A question that does not take a field does not show it, and a parameter with no field (`period`, `family`) goes on with the form. The form is open when the request has a value that no link of the row has. A filter of more than 600 characters, hundreds of kinds, stands in the form alone: the row has the way out of it, `period` is a field, "Cite, download, query" has the document of the chart without those of the month, and a link says the start of its address.
4. **One chart over the whole width**, and under it one line of denominator from `coverage`: "1,301 of 1,482 collected relays covered November 2026" ("No relay was collected in November 2026" where there is none, as with imported data only; "No relay was asked for the history of June 2026" for a month before the history of the installation), and "for kind 1" after it where the document has the coverage of each kind (`replication`). Each period is drawn by its state ([below](#state-of-a-period)). By month or by day is a choice in the row above, never a second chart.
5. What the answer is made of: by family, by kind or by relay, as a ranked list or a table whose rows lead to the same question for that part, beside three pages to go on to. A table with many columns has the whole width, over them.
6. The three closed parts of every page ([#text](#text)). "Cite, download, query" begins with one line, selected whole by one click ([#technology](#technology)): the number of the answer in full with its words, then the `cite` string of the document that has it, unchanged ([api.md#cut](api.md#cut)), so its month and its relays are those of the number. Then the permalink with the cut and the CLI command. Then each document that the page read ("The chart", "The number", "The table"): its `cite` string and command where they are others than those above, JSON, CSV and, where the views have the same numbers, an SQL statement whose rows are the items of that document. A line, a command and a statement are always of the request that was read, so no choice of the page is lost in them; a filter that takes too much room stands in the first line alone. For a table that keeps only its last state it says, in place of the permalink, "This table keeps only its last state. A link shows the numbers of the day it is opened.", and links the SQL recipe where one exists ([api.md#sql-recipes](api.md#sql-recipes)).

One module draws this form (`web::question`): a question gives its numbers, its choices and its fields, and never the order. A question page with no chart in its first screen says why in its section below.

**What changes the reading of every number** stands between the question and the answer, and only while it is true: the statistics are behind ([#states](#states)), the table is being rebuilt, its last count failed, or the page is of an earlier insert day ("as counted on 1 December 2026, not the newest numbers"). A request with a value that cannot be read answers `400 invalid-filter` with the same page: each wrong value in one sentence, and the form, open, with everything that was written; the links over it leave the wrong values out. A form sends its empty fields too: the page answers `303` to the address without them.

"How it is counted" says "complete to <insert day>", and leads to the block of the question in `/docs/methods`. The form field `as_of` shows the numbers as they were at an earlier insert day; a question that keeps only its last state does not offer it. `compare=` gives the second value and the change of each figure, and two more columns in the numbers; the row of links offers the period before and the same period a year before. A chart goes up to the last day of the numbers or of the request. It has 400 days or 120 months at most, the last ones, and fewer in one form where a long filter takes their room ([#speed](#speed)): an author can write any date, so a line under the chart says from when on there are earlier ones, and leads to them. A chart begins with the first period that has a value; when the request begins before it, the line says so with the reason: "Nothing before 28 November 2026: no event seen." A document lists its oldest period first, so where one page of it does not have every period of the request, the page reads the newest ones that have room, and its links name that `since`. A request with a `cursor`, or with a smaller `limit`, walks the document from its first period: when the answer then has a next page, the line under the chart leads there ([api.md#res-stats](api.md#res-stats)). A link whose parameter the question does not take is not drawn.

<a id="state-of-a-period"></a>**The state of a period.** One rule for every question page, on its charts, in its tables and in its answer:

| State | On a chart | In a table |
|---|---|---|
| whole | a column, a point of a line | the number |
| low coverage | a hatched column; a hatched band under a line, which goes on | the number and "low coverage" |
| running | an outlined column; a ring beside a line that the line does not reach | the number and "so far"; "so far, low coverage" where the month has it |
| the last count of the month failed ([statistics.md#failed](statistics.md#failed)) | an outlined column; a ring beside a line | the number and "its last count failed" |
| not counted yet: a table that has a month after its end | an empty place with the words | "not counted yet" |
| a kind that the question never counts | an empty place with the words | "not counted for this kind" |
| a kind at the level `skip` | an empty place with the words | "not collected" |
| provenance was off | an empty place with the words | "not recorded" |
| counted, and nothing found | an empty place with the words | "no event seen", "no key seen", "no request seen" |

<a id="said-once"></a>**Words that every row has.** Words in the place of a number stand on one line, right as a number does. Where every cell of a column of numbers has the same words and no number, the line above the table says them once, with the name of the column ("Still served, Removed: not asked again yet"), and each of these cells has a dash. A cell with nothing in it, as the change of a month with no month before it, has no dash. Under "The numbers" of a chart, periods side by side that have no value for one reason are one row, "2026-12-05 to 2026-12-09: not recorded".

A month that is not in the `coverage` of its document was asked of no relay, because it is before the history of the installation ([api.md#denominators](api.md#denominators)): how many relays gave it is not known, and it has the mark of low coverage, never that of a whole month. "None seen" stands for a counted 0 alone: the document says which kinds it does not count (`skipped_kinds`, `left_out_kinds`, [api.md#res-stats](api.md#res-stats)).

**The pages.**

- `/stats/events`: the events seen, by day or by month; its parts are the families of kinds, the NIPs that define them or the kinds, and with a filter the kinds.
- A question that is read kind by kind (`replication`, `author-volume`, `delay`, `deletion-compliance`, `no-holder-left`, `selective-absence`) starts with the notes (kind 1) and takes 6 kinds at most, `arrival-spread` one, because it has a row for each number of relays: the row of links names the kinds, and the block of the kinds leads to each other one.
- `/stats/replication`: the share of the events seen on one relay only, by month, with the events, the median and the 90 % of the relays beside it in the numbers (`one_relay_share`, `events`, `relays_p50`, `relays_p90`); under it the last month as a histogram of the relays seen holding each event, and each kind of that month. The row of links has the ways to count (`count_by`): seen at any time, held at the last audit, or over distinct content groups. By the last two a month is counted after its end. At the last audit the histogram has a column for the events that every relay removed.
- `/stats/authors`: the day, the week and the month each have their own chart, never one: a distinct count of a month is not the sum of its days. The chart of the month has the authors active on two or more days beside the total. A week is named by its Monday. The one-time keys are one line, "2,940,117 one-time keys are counted apart", with the reason in "How it is counted".
- `/stats/author-volume`: the share of the events of the kind that the 100 most active keys of the month signed, by month, each counted after its end, with the keys and the share of the 10 most active beside it in the numbers, where a comparison has the other month's share and keys, and the change of the keys, which is the one of the document; the answer has the three of the last month; under it one row per kind, NIP or family of the last month with its keys, its events, the keys that did nothing else and the share of the 10, 100 and 1,000 most active; the line "the keys of a family are not the sum of its kinds: a key counts once" is in "How it is counted".
- `/stats/deletions`: `requests` per month, one small chart for each kind (5, 62), with the line of the coverage, and under it `targets` and `marked` as totals, with the sentence "events in the whole record that requests mark: SQL recipe 11".
- <a id="stats-by-relay"></a>**A list of relays is of one month.** `overlap`, `spot-checks`, `deletion-compliance` and `selective-absence` have a row for each relay (or pair) and month, thousands in a year, so their page is of one month, chosen by the rule of the answer (part 2), and the row of links names the last three closed months in place of a period. It has 75 relays (20 pairs), those with the most events of the question first and those of `spot-checks` by its `sort`, and the way to the next ones. But for `overlap`, whose answer is a number of contents, it has no large number and no chart: one event is on many relays, so a sum over relays is no number of events. With `relay` the page has the months of that relay, and its number of the month of the answer large; `overlap` has the pairs of that relay in the one month, whose answer is the largest share of its events on another relay, with no matrix and with the group that has its content, and the months of one pair with `relay_a` and `relay_b`. `relay-reach`, whose time is its window, has no large number either, and with `relay` the one row. In the row of a relay, `deletion-compliance` has a line of the four parts before their numbers, under one key: still served, still announced, removed, not known. The table keeps the columns of its parts apart: a relay that no check and no audit looked at has "not asked again yet" in place of its numbers, never 0.
- `/stats/overlap`: the answer is the number of different contents on the relays with the most events of the month: the distinct content groups (connected components of the pairs contained both ways), formed with the thresholds in the form (defaults containment 0.99 both ways, 10,000 shared events, start values); changing a threshold changes the URL, never a stored fact. Then the matrix of the 30 relays with the most events (one that shares no event with another of them has no pair, and is not in it); the five largest containments of one relay as a ranked list ("Also on nos.lol, 70.8 % of the events of relay.damus.io"), that of the request or the one with the most events; the pairs that share the most events, with their Jaccard index, both containments and what these say; and the groups of relays with one content. `relay_a` and `relay_b` (two relay URLs) show the stored pair of these two relays month by month, the two containments as two lines; a pair outside the stored set says "not among the 1,000 largest" and links SQL recipe 13 ([api.md#res-stats](api.md#res-stats)). On a phone the ranked list stands in place of the matrix, whose numbers are in the table of the numbers.
- `/stats/delay`: the answer is the time within which half of the events of the month that arrived live had done so, with that of 95 % beside it. The chart is the histogram of that month, because a delay is known by its bucket alone, with the late first live arrivals by class; two or more kinds have a chart each. Under it stand each month of the request (the newest 24 of more, fewer with 5 kinds or 6), which leads to its histogram, and each kind of the month. An event that arrived only from history or an import has no delay, and a line says how many of the events have one. A month that live did not hear from its first day has no number, and the page says from which day it heard it.
- `/stats/cited` (v0.8): no chart, but the 25 most cited events of the insert day, up to 100 with `limit=` (fewer when their bodies have no room on one page), with a link to the next ones, each with its number of different authors, of these the ranked ones where there is a ranking, the five numbers by kind of reference, the author, the kind, the first line of its text as text that does nothing, and the link to the page of the event; an event that the record does not hold is its id with "not in this record", and one that was not looked up ([api.md#extras](api.md#extras)) its id as a link with "not looked up for this page". Above the list stand two sentences: "Authors are keys: one person can hold many." and "The numbers are those of this record, not of the whole network." No word of the page is "best" or "trending", and no event is hidden or judged. The day before and the day after are links, where they have a list. With a ranking one line names the run that the ranked authors are of.
- The analytics pages of v0.8 ([statistics.md#v08](statistics.md#v08)): `/stats/arrival-spread` (one kind a page, "live arrivals at this host only"; the chart has a row for each band of k, never pooled, with a mark at the time of half of its events and one at that of 95 %; the histogram of each band is in the numbers; the answer is the time of half of the events of the band with the most; under it each month with the time of half of the events of each band; while the document has `first_day`, in the first week of an installation, the page says on which day the first numbers come); `/stats/spot-checks` (the two shares per relay, each with its counts, sorted by the `sort` parameter: `not_served_share`, the default, `served_share` or `relay`; "fewer than 20 answers" in place of a share of too few); `/stats/deletion-compliance` (per relay: told, still served, still announced, removed, unknown); `/stats/no-holder-left` (per month and kind: none left, caused, not asked again; a month in which no holder was asked again is a gap, "not asked again yet"; a line under the chart says that other relays may still hold them); `/stats/selective-absence` (per relay and kind with denominators and `missing_share`, the missing share of the relay for the kind, "not asked again yet" in place of a `removed` or a share that is not known, a dash in place of the two counts that are then not known either, then the author cells, at most 25; the relays that state a limit have a table of their own; the list of other explanations is under the title, before the first number, and the words "censorship" and "evidence" appear on no number).
- `/stats/relay-reach` has a row for each relay: the reachable share, the time that it is of, the time that nothing judged, the refused time, the checks, and the two latency medians, each with its number of values. Availability and latency stand side by side, never as one score.
- `/stats/relay-census`: by day, the relays that answered a check of the census, or every known one (`scope`), with their addresses. The answer is of the last counted day of the request, because a sum of days is no number of relays, with the relays of the other scope beside it. With `by`, one fact of the census, each of the four values with the most relays has a line, and the table has the values of that day, the most relays first and 50 at most: the relays, those of which the fact is known (`counted`), the share as a number and as a bar, the addresses, and the relays on the first day of the request. A fact with more values than its document has rows for has the table alone, and a line says so. The names say which facts a relay states ("stated software"), and a line that one relay can have several values of a fact, or none. A text that a relay states is cut in the answer and in the key of the chart, and whole in the table; an operator is the npub of its key, with the way to the page of the author, and those whose key one relay alone states are one row. A day with no census is a gap, and a last day on which nothing measured the fact says so, never "none".
- `/stats/one-group`: by month, the share of the events that were seen on one host only, with the events, those on one relay and those of which the host is not known. Under it the seven properties that relays have in common (host, address, AS, country, network, stated operator, stated software), each with its numbers, a bar of its share and the way to its own page: with `by` the chart is of that property, and the table has its groups in the month, 50 at most. A property that the census knew of no relay is "not measured here", never 0. The page says where the events were seen, and that a relay outside this installation can hold them too; never that no other relay has them.
- `/stats/zaps` arrives at v0.10. The page says "Receipt amounts (unverified)" under its title, that a receipt is a claim of its publisher and proves no payment, and "N% of all the receipts that count in the period were signed by the 10 servers that signed the most", also above the rows of one target. Its answer is the sats of the last month that has a number, its chart those of each month, and its table has a row for each month: the receipts that count, their sats and the median (`p50_msat`), and apart, with no median, those to self and those signed by the receiver, each with its sats, the implausible, the invalid and the repeated ones. With `target_type` the same page lists the 50 receivers, events or senders with the largest amount in the month of the answer, each a link to the page for itself. A month with `unknown` receipts says so beside its numbers, and with "not measured" in their place when it has none ([api.md#res-stats](api.md#zaps-unknown)). The relay reach page and the reach of the relay page name the latency medians "Open, median" and "Read, median"; the window (`days`, 30 by default) stands under the title of the page and in the title of the block.

<a id="stats-summary"></a>**The headline numbers over time, `/stats/summary`.** One row per headline number, one column per month, read from `/v1/stats/summary` ([api.md#res-stats-summary](api.md#res-stats-summary)). Each month has two values with their days: the first one that was shown for it and the last one (`first`, `last`). The log writes a month for about two months, so neither is the number of today: the month is a link to the page of its question, `links.now`, which gives it. A number quoted in March can so be read again in June as it was shown, also for the tables that keep only their last state. Where the log has shown one value alone, it stands once with "first and last". A month that the log does not have says "not in the log", and a number that this installation cannot make says why in place of its months ([statistics.md#not-known](statistics.md#not-known)). A page with no month of its range has that word only where each of its numbers has it. The rows are the headlines with a value for each month, each with its unit in the numbers; those of a day are in the document. The table goes back 24 months at most, and a line under it leads to the earlier ones. Each row has its small series; the page has `format=csv`.

**Comparing.** Two kinds: `kinds=1,7` on a question page gives one small chart per kind on one x axis and one column per kind in the numbers, for 2 to 6 kinds; with more, the page of the events has their sum in the chart and each kind in its list. Two periods: the period links and, with `compare=`, the second value and the change on each figure, and in the chart a thin mark at the second value over each column, with its name in the key. Two cuts: the permalink twice; the page of an earlier cut says "as counted on 1 December 2026" in its head. Two relays: [#compare](#compare). No page lets a reader build a chart ([#releases](#releases)): every comparison is a URL.

<a id="charts"></a>**The chart forms.** One form per kind of question; the drawings are in `design/study/system/` and `design/study/data.html`.

| Question | Form | Axes and scale | Series at most |
|---|---|---|---|
| events, keys, requests per month, week or day | columns, from the left to the right; more than 100 periods are a line. The ticks are months ("Nov", with the year under the first one and under each new year) or days ("8 Dec"; a week by its Monday) | linear from 0; UTC days | 1 |
| what the months of a whole are made of (the coverage) | stacked columns: the parts of each month add up | linear from 0 | 6 |
| events by family over time | small multiples: one small column chart per family on one x axis; of more than 50 periods a line, for its columns would be thinner than 3 px. A stack shows only the trend of its lowest part | each its own y from 0 | 6 and "others" |
| keys that signed an event, by day, week, month | one chart per period | linear from 0 | 2 by month (signed an event; on two days or more), as lines on one scale with a key |
| replication; the most active keys | columns by month of the share; for replication also columns by bucket of relays for the last month, with the cumulative share in the numbers | linear, 0 to 100 %; the buckets from 0 | 1; kinds as small multiples |
| how fast an event spreads | a row for each number of relays with two marks, a full one at the time of half of the events and a ring at that of 95 %, as the timeline of an event | x: log time after the first arrival | 6 rows |
| what a relay does with a deletion | a line of four parts in the row of each relay, in the lens forms of the page of an event | 0 to 100 % of the events that it was told of | 4 parts |
| relays needed to see the events (q-112) | a cumulative curve as a step line, with marks at 50 %, 90 % and 99 % | x: relays in order of size, log scale; y: share of events, linear | 2 |
| overlap | a matrix of 30 relays in five steps of one grey ramp; a ranked list per relay | — | 30 × 30 |
| delay; arrival delay on a relay | columns on buckets that double, the p50 and p95 buckets marked with their words ("half by here") | x: log time, by the ends of the bucket ("4 to 8 s"); y linear | 4 classes, as parts of a column |
| a ranking (first arrival, families, software) | a ranked list: position, name, value, share, the position of the period before, a last row for those that are not shown, "5 more families" | — | 20 rows |
| events gone by cause (q-118) | stacked columns per month, as the coverage | linear from 0 | 6 |
| the relay census over time (q-120) | lines with direct labels | linear from 0; census days | 4 per chart |
| measured retention (q-119) | columns on buckets (1 d, 7 d, 30 d, 90 d, 1 y, more) | buckets | 1 |
| cohorts (q-111) | a matrix, first month × months after | five steps | 12 × 12 |
| relay reach; relay health | a band of days with the lens forms | days | — |
| receipt amounts (unverified) | columns on buckets that double, the median marked | log buckets | 1 |

**The value under the pointer.** Each period of a chart is one target over the whole height, so a thin column is as easy to meet as a tall one. The mark under the pointer changes colour and shows its period in words and its exact values, by `:hover` alone; a tap does the same on a phone. A chart whose periods are thinner than 4 px on a phone of 390 px has no targets, because no finger and few pointers meet them, nor have small charts of more than 100 periods together: their numbers are in the table. The marks have no `<title>`: it would show the same text a second time, a second later.

Rules of every chart: counts start at zero; the axis of a share, and the room of its bar, end at 100 %, so two of them compare; a column is 48 px wide at most, and a chart of few periods is no wider than its columns need; nothing is smoothed and no line crosses a gap; a log scale says "log scale"; a time with no data is an empty place and named; a colour never works alone (a shape, a lens or a direct label repeats it: a line has its name at its end, and on a phone, where the numbers alone have room there, over or under the line); time is UTC and the axis says so. No stacked area: an area joins its points with a slope that was not measured, and a gap cannot be drawn inside a stack. At most four lines in one chart; more go to small multiples. In a chart over time the hatch is low coverage and nothing else: a column as high as its value, or a band under the lines. A period with no value is an empty place, never a mark: its reason stands in it, or over it with a line down to it, a few times at most, and where the drawing has no room, under the axis with its day ("No number: 8 December 2026 (not measured here)"). In a band of days and in a meter the hatch is the time that was not asked. A line has a direct label on its last, its largest and its smallest value, where the label meets no other one, and lines beside each other have a key; columns have it on the last and the largest, because a label over the smallest column covers the columns at its sides. A line goes on through a month with low coverage: the band under it says that the step there is mostly the collector. A running month is no point of a line: the step to it is mostly the time that is not over.

<a id="one-point"></a>**A chart begins with its second point.** One column or one point in half of a page says less than its number. So a chart whose numbers are all of one period, or of one bucket, is these numbers with their period, "620 MB 2026-12-29 05:00 UTC", and one with no number at all is its reasons, "not recorded November 2026 to December 2026". What the other periods lack stands behind it ("the rest: not recorded"), and "The numbers" has all of them. Small charts beside each other are drawn when one of them has two values; the small chart of a headline with one value is left out, for the headline has it.

<a id="map"></a>
### Relays by country and network

The second tab of Relays, at `/map`; every way to it has this title, because the page has no map of the world. Relays by country and by network, from the `geo` check, read through `GET /v1/relays/count` with `by=country` (of the relays with `network=clearnet`: an overlay relay has no address to place) and `by=network` ([api.md#res-relays](api.md#res-relays)), each count with its distinct addresses. The page is a table and an SVG chart: ranked bars of the ten countries with the most relays, each by its name with its code, "United States (US)", then the other countries as one row. The name is of a table in the binary, the short English one of ISO 3166-1; documents and filters have the code, and a code that the table does not hold stands alone. The answer is the number of countries and the first one of them, with its share. Before the first check of a relay has ended, the answer is the number of the relays with "not checked yet" in place of their addresses and of the CDN, and the table has a dash: `addresses` is `null` then. It draws no map of the world: a map gives the most ink to the largest land, the relays sit in a few countries, and the relays behind a CDN have no place. A second chart has one line for each network, over the last 30 ended days: the relays that answered a check on the day, from the relay census (`/v1/stats/relay-census` with `by=network`), whatever the choice between the collected and the known relays. A day with no census is a gap; before the first ended day, and with the census off, the block says why it has no chart. Relays on addresses in the shipped CDN ranges are one group outside the map, "behind a CDN: N relays on M addresses", never in the country of the CDN edge ([census.md#geo](census.md#geo)). "How it is counted" says that every place is the place of the address the relay answered on, seen from this installation. Without a geo database given by the user the page says "location not measured: no geo database in [census]" and shows only the network split and the CDN group.

<a id="config"></a>
### Configuration (operator)

The page begins with the file as the last `bigbrotr config env` read it ([config.md#serve-shows](config.md#serve-shows)): each key with its value. Then what follows from it on this machine (memory shares, connections, socket reserve, permit pool, disk guards, kinds stored, history start), how to change it, what an anonymous reader can open, and the hash that each role loaded (`config_loaded` of its status row). The page does not change anything. Secrets come from secret files and are never shown. The page does not say `not applied`: serve sees the copy of the last `config env`, and neither `bigbrotr.toml` nor `.env` as they are now, so `config_applied` is `null` on `/v1/status` ([api.md#res-status](api.md#res-status)); `bigbrotr status` and `bigbrotr config check` say it. To change it: edit the file, then the one way of [config.md#reload](config.md#reload) (`bigbrotr config check`, then `bigbrotr config env && docker compose up -d`).

One block answers the operator who opens the installation to others: "What an anonymous reader can open". It holds the access mode, the public pages and resources, the budget of one anonymous request and the quota per address ([api.md#budget](api.md#budget), [api.md#access](api.md#access)), that events marked deleted, vanished or expired are served as they are stored, with their marks ([config.md#marked](config.md#marked)), whether the relay interface is on, and whether a contact is set. In `private` mode it says "Nothing. Every page needs a token."

<a id="about"></a>
### About

The fixed place for what the other pages do not repeat: how to read a number, who runs the installation, what a relay operator can do. It is in the bar, and the context line of every public page links it. It renders `/v1/meta`, in six parts, the first for a reader who has just come:

1. **How to read a number here.** Words only: every number is what this installation saw on the relays that it reads; another installation sees other numbers; a count of a month can still grow. Then one line for each word that every page uses: collected, seen, covered, low coverage, audit, absent, unknown, kind, family, key. With links to [#coverage](#coverage) and to "How it is counted" of the statistics.
2. **Who runs it, and from where.** The operator's identity (`[identity] name` and `contact`, when set: the same contact that the `User-Agent` sends to relays, [product.md](product.md)); the key; the AS, the area and the address families it reads from (`vantage` of `/v1/meta`, not printed when it is `null`); the access mode.
3. **For relay operators.** The `User-Agent`, what the installation asks of a relay and how often, how to limit or block it, the link to the operators page ([config.md#identity](config.md#identity)).
4. **What it collects.** The scope of relays, what is kept of each kind, the periods in which it is recorded which relays had an event, the imports: in words, without the names of the configuration.
5. **How to cite and reuse.** The cite line of a statistic, the HTTP API, the export; the licence of the software.
6. **Surfaces and limits**, closed: the version, the commit and the schemas, the surfaces enabled, census and geo on or off, the text index state, statistics complete to, the SQL views, the request budget.

<a id="rank"></a>
### Ranking

One page for the ranking of [statistics.md#rank](statistics.md#rank). It is public, as `/v1/rank` is ([#access](#access)), and never shows a position without the run above it: whose seeds, of when, and over how many keys. From top to bottom:

1. "Personalized PageRank over the kind 3 follows that this installation stored, from the point of view of these seeds. It is an opinion of the seeds."
2. The run: its cut; the seeds, 20 at most, each with the name that its holder gives it ([api.md#declared-name](api.md#declared-name)); the keys in the graph, those with a stored list and those with no follow that is known (they follow nobody, or their list is not stored); the follows; the lists older than one year; the keys over the floor. A closed part has the rest: the passes, the last L1 change, the largest score, the start and the end, the algorithm, the hash of the seeds.
3. When NIP-85 publication is on, the service key, where its events go (served, pushed) and the number of stored assertions, which is the `floor` count of the run: once a run is signed, every key of its floor set has one stored assertion and no other key has one ([nip85.md#signing](nip85.md#signing)).
4. The keys by position, 50 on a page: position, rank, the key with the way to its page, its declared name, the score in e-notation with three significant figures (`3.10e-6`), the followers. Above them a choice of the least rank. A key has its name beside it and never in its place, as text that does nothing; a key with no stored name says "no name here". Where the names could not be read, or the followers are not known, a line says why.
5. Two fields. "Find a key" (`pubkey`) gives the place of one key. "From another key" (`from`) gives the estimate of `/v1/rank?from=` in the place of the run and its keys, with "estimate by 1,000,000 walks", the run of its graph, and how large its error is.

A key that is not in the graph gets "not in the graph of run N" over the run and its keys. In place of all of it one notice says why there is no ranking, with status 200 and never an empty table: with no seeds the setup line of `status`; over the memory bound the counts, the need and the bound; with seeds and no converged run, "no converged run yet" with the last run (its insert day, its passes, that it did not converge); after a run that failed, "The count of the ranking failed" with the reason, the tries since when and the next one ([statistics.md#failed](statistics.md#failed)). With a ranking in force that failure is a notice above its run, and the keys stay. A run that does not converge leaves the newest converged run in force ([statistics.md#rank](statistics.md#rank)). A third estimate at once gets the notice of [#states](#states) with the seconds to wait. No graph drawing: the edges are in the export. No page ranks persons by mutes or reports.

<a id="search"></a>
### Search

There is no search page: the event list with words is it, [#events](#events), and the box leads words there. The rows are those of `/v1/events?search=` in their order. What a search adds to the list:

- with the index `building` the list has the months that are ready, and a sentence under it says from which time on it read; the field of the words says "text index building (41 %)" from `search_progress`, and before the first month is ready that and the text of `503 search-building` are the page, with a link to the part of the range that the index has, if any, and for an operator to the status page, and a day in place of the seconds; with `disabled` it says "search off on this installation" and lists the accepted forms of the box. The words are the ones of [#states](#states), and no page says that nothing matches where no search ran;
- the text of a query that gives no token, `422 search-unavailable`, stands over the form;
- a page that the budget ends says to which time it read ([#events](#events)); only where the budget ends before the first step of the read is there no list, and the page shows the `422` text of a filter over the budget;
- a search reads the kinds of `[search] kinds` alone ([config.md#search-kinds](config.md#search-kinds)). A line under the list says so, with a link to these kinds on `/about`, and with nothing found the page says "No event that the search reads matches this filter".

Test: `web::search_page`, `web::search_over_budget`, `web::box_routes_free_text`.

<a id="states"></a>
## When data is missing

One rule: unknown is not zero. Each block knows why it has no number and says three things: what is missing, why, what to do. A command for the host stands on the pages of an operator alone, but in the JSON under an error, which is what the API answers to every reader; another reader is told what the operator can do. The word of a missing value comes from the `missing` field of the document ([api.md#conventions](api.md#conventions)) or from `/v1/meta`, never from a page's own logic.

| Case | How the page knows | What it shows | What it never shows |
|---|---|---|---|
| Empty installation | no events yet (`stored` is `null`) | the form of the first hours of the status page; on the home, "No event is stored yet" with the relays that the census has checked | a dashboard of zeros |
| First day: no complete day | `complete_to` is `null`; `missing` says `not_yet` | the numbers so far with "so far, since 08:33 UTC", and when the first complete ones come ([#first-day](#first-day)) | "not measured here", "no session has asked" |
| Provenance off for the period | provenance periods in `/v1/meta` (also in the export manifest) | "The relays that had it are not recorded."; turning it on records sightings from then on | "0 relays" or "1 relay" |
| Kind stored `lean` or `meta` | `level` on the row | the stored fields, "content not kept for kind 7" or, for a marked event below the level of its kind, "content not kept: the author asked to delete this event" (its mark), "this event cannot be served as a valid Nostr event" | an empty content as if it were real |
| A value of the address that is refused | `400 invalid-filter` | over the page, one box: a clause for each value, beginning with the name of its field, and the same page without them; the form, open, has what was written | "fix the fields shown" with no field |
| An event or a key that is not here | `404 not-found`, the index complete | the not-found page, and for a reader who followed a link one line: "An event that none of the relays this installation collects from served is not here." | "deleted", "does not exist" |
| Lookup table rebuilt | `503 index-incomplete` | "No whole answer yet: an index is being rebuilt", with the index, how much of it is there, and that a large record takes hours: "an answer now could miss events that the record holds". For an id or an author that is being stored: "No answer yet: it is being stored", and that it is found in a moment | "not found", "in a few minutes" |
| Census dead or behind | the row of the census is stale, or the newest evidence of the relay is older than 3 × its longest interval ([api.md#conventions](api.md#conventions)) | "health unknown · last check at T" (T: `last_check_ms`), grey | `down` in red |
| Relay refuses this installation | `refused` on the relay | the refusal line of [census.md#reading](census.md#reading), unchanged: "waiting (rate limit) until T2 (…)" before 7 days, "refuses this installation since T (…; host paused until T2)" after; health unchanged | `down`, or a word that claims what the operator wants |
| New connections fail while a socket answers | `open_success.limited` | "limited: N rounds in 24 h, new connections fail while the sockets of this installation get answers"; health unchanged | a failure |
| ClickHouse down | `503 store-unavailable` | every page that reads ClickHouse, the home too, is one page with `503 store-unavailable` and `Retry-After`: which engine is away and what it holds, "unknown now, not zero", and what still answers: `/about`, and for the operator `/status` and `/config`, which read PostgreSQL and the file. Once `EngineDown` fires it says "It had stopped answering before T": the time at which maintain said so, 60 s or more after the first silence. The head of a page reads nothing from ClickHouse | numbers at zero |
| Quota used, or the queue full | `429 rate-limited`, `503 busy`, each with `Retry-After` | the page of the problem: what happened, "try again in N s", what still answers | an empty page, a partial list that looks complete |
| Window that was not asked | no session asked for it | "not asked", and once "Not asked: nobody knows here what the relay has of this time." | empty bars as absence |
| Low coverage | `low_coverage` in the document | the number, with "low coverage" and the denominator | the number alone, or no number |
| Statistics behind | `complete_to` older than yesterday, from 06:00 UTC on (a start value: the statistics of a day need their time) | on the home and on each question page "Statistics are 3 days behind: complete to 5 December 2026" | a recent drop that is only missing data |
| Statistics table being rebuilt | `rebuilding` in the document ([api.md#res-stats](api.md#res-stats)) | the last good numbers with "rebuilding since T; numbers as of D" | an error page, or numbers of a half-built table |
| Statistic that failed | `failed` in the document, or in `first_count` of the problem ([api.md#first-count](api.md#first-count)) | the numbers that are there, under "The last count of these numbers failed": the table, the reason, the tries since when, the next one, and the day to which the numbers are complete. With no number yet, "failed, tried again" with the same sentence, and on the home "One of the first counts failed" | "being counted now", "not yet", or numbers with no word of it |
| Failure that nobody knows | `missing` of the document, or of `first_count` of the problem, has a word for `failed`, one for each cause ([statistics.md#failed-unknown](statistics.md#failed-unknown)) | the numbers that are there, with the day to which they are complete and the one cause: "Nothing is counted now: maintain does not run" for `not_measured`, with the command that starts it for an operator; "It is not known now whether the last count of these numbers failed" for the others, with "maintain has not read the state of its jobs yet" or "PostgreSQL does not answer". With no number yet, "maintain does not run, so nothing is counted now", or "the days that ended are not counted yet, and it is not known now whether their count failed" with its cause | a database that does not answer in the place of a role that does not run; "being counted now", or numbers with no word of it |
| A part not kept per insert day | `missing` of the document names it `not_kept_per_insert_day`: an answer with an `as_of` before the current cut (`seen_on_no_other`, `overlap` and `reach` of the statistics of a relay, [api.md#cut](api.md#cut)) | the parts from per-period tables at that insert day; in place of the part, "Not kept by day. Only the last count is kept.", with a link to the same page without `as_of` | a zero, an empty block, or the last state as the number of that day |
| Stale role | heartbeat older than 3 ticks | the role as "no sign of life since T" | the last values as current |
| Deleted, vanished or expired | marks | the stored fields and the mark, the same for every reader | the event with no mark |
| Monitor only | `collection.roles` is `["census"]` | relay pages with checks and health; on the home no event tiles, and the line under the title says "This installation checks relays and collects no events.", with the setting that would change it for the operator alone; the relay list and the home on `scope=known`, with "checked by the census" in place of "collected" (`scope=collected` is empty, [#relay-list](#relay-list)); on every event, sighting and statistics block: "The events by day and by month are not collected. This installation runs only the census." | "0 events", "0 relays", an empty chart, "collected" for a relay that collect never read |
| Import only | `collection.roles` is `[]`: `[collect] relays = []` ([config.md#which-relays](config.md#which-relays)), or neither role runs | on the home the line under the title says "This installation asks no relay: it shows what was imported."; the events and their relays as imported; on every block that needs coverage: "… are not collected. This installation holds imported data only." | "0 events", "checks relays", an empty chart |
| Kind not collected (`skip`) | `levels` in the periods of `collect` of `/v1/meta`; `skipped_kinds` on the event list | "kind 20001 is not collected by this installation" on the event list, the counts and every statistic by kind | "0 events" for that kind |
| Kinds that need a token (`public` mode) | `restricted_kinds`, `restricted` and `missing` of the document; the problem `restricted-kind` | which kinds are left out, stored or not; the page of a coordinate of such a kind says that a token opens it, and the page of any id with no event here that it is not stored, or of a kind that is shown only with a token, both with the link to the login | "0 events", "not found" or a number that has them |
| An input kind stored at `meta` | `levels` in the periods of `collect` of `/v1/meta`; `missing` of the document, and `untagged_kinds` on the event list | "not measured here: kind 7 is stored without the tags that it needs", with the `[collect.kinds]` line that raises it and `bigbrotr refetch` for the stored rows | a count of 0 |
| Provenance off, then on; provenance months pruned | provenance periods in `/v1/meta` | each period apart: numbers where provenance was on, "not recorded" for the other months, which are empty places in the chart; a total across both says "provenance recorded for 7 of 12 months" (a month counts as recorded by the rule of [statistics.md#rules](statistics.md#rules)) | one line drawn through the months without provenance, or a drop at the switch |
| A relay list in place of the registry | `collection.scope` is `list` in `/v1/meta` | every network-wide word becomes "of the N relays this installation collects" (replication, on no other relay, overlap, reach); a relay outside the list: "not collected" | "the network", "on no other relay" |
| Census off | `surfaces.census` is `"off"`: the census role does not run ([api.md#res-meta](api.md#res-meta)) | health, checks and reach: "not measured here", for the operator with `docker compose up -d --no-recreate census`; collection data stay | health `down` or `unknown` as a measurement |
| A surface or job off | `surfaces` in `/v1/meta`: `nip66`, `nip85`, `rank`, `search`, `relay` | the about page lists each with its state; the block that needs it says which: "no ranking: set [rank] seeds, for example your own key", "the follow graph is over the memory bound (N keys, M edges; need X, bound Y)", "no ranking: the count of it failed, and it is tried again", "computed anew, back some minutes after the statistics are complete", "text index building (41 %)" or "search off", "NIP-85 publication off", "NIP-66 publication off", "archive relay off"; the measured counts of the author page stay with no ranking | an empty table, a zero rank, "no results" for a search that did not run |
| A count over the budget of one request | `missing` names it `over_budget`: `references` of an event, `coverage` of a count, `months` of an author ([api.md#conventions](api.md#conventions)) | "over budget" in place of the count or the chart, with the link to its rows where a bounded read exists | a zero, a part of the count |
| A document of a later release | the route of the document answers `404 not-found` | the tile, the column or the block is not drawn | an empty frame, a zero, "coming soon" |
| Write probe off | the `write` check has status `skip` | "not tested" in the column "writes" | "refused", an empty cell |
| Imported data only | `collection.roles` empty, `imports` set | the data with "imported from <source> on <day>"; presence words from the import only, for the relays that it names: an event of which it names none says "The relays that had it are not recorded."; coverage, loss, health and reach: "not collected" or "not measured here" | "absent", "0 relays had it", "0 % covered", "lost" |

```text
/events/c49f…40d5   Level: lean
Content not kept for kind 7 ("7" = "lean"). Signature was checked at admission on the full event.
Kept: id, pubkey, kind, created_at, tags, sig, content length 2 B. This event cannot be served back as a valid Nostr event.

/relays/wss/relay.nostr.bg   Events before 2024
Unknown, not zero. No history session has covered 2020-01 → 2023-12 on this relay yet (queued, position 212 of 1,388).
0 sightings in that range means "not asked", not "absent".
```

The words are those of the closed list of [api.md#conventions](api.md#conventions), and a surface works none of them out again. Each has one label of four words at most, for a cell, a tile, the key of a chart and a line of the terminal. Where a whole block has no number, one sentence says which things are missing ("The events by day and by month are not counted yet."; under a head that names them "Not counted yet."), a second one why, and the command that changes it stands under them. No title has two colons. The thirteen:

| Word of `missing` | The label | In a sentence | When |
|---|---|---|---|
| `not_recorded` | "not recorded" | are not recorded | this installation did not store then which relays had an event (provenance off) |
| `not_collected` | "not collected" | are not collected | this installation did not ask: a role, a kind, a relay or a period outside its scope |
| `not_audited` | "not asked again yet" | were not asked again yet | no `ok` audit covers it: the relay was not asked yet whether it still has what it gave |
| `not_tested` | "not tested" | are not tested | the write probe is off, or it has not come to the relay yet |
| `not_measured` | "not measured here" | are not measured here | the census or a job that would measure it is off, or an input kind is stored at `meta`, which does not keep the tags it needs |
| `not_yet` | "not counted yet" | are not counted yet | the daily or the monthly job counts it, and has not come to it, as a mark of an event that arrived after the last closed day, or a month that has not ended |
| `failed` | "failed, tried again" | could not be counted | the job tried to count it and failed ([statistics.md#failed](statistics.md#failed)); the page of the statistic names the table, the reason, since when and the next try |
| `not_kept_per_insert_day` | "not kept by day" | are not kept by day | an `as_of` before the current cut asks for a part whose table keeps only its last state |
| `over_budget` | "over budget" | do not fit the budget of one request | a count that is too large for one request |
| `not_read` | "not read this time" | could not be read this time | the database did not answer in the time that a screen waits: the count of sightings of `/status`, which answers all the same, and a block whose read failed |
| `no_login` | "no login here" | cannot be read here | `status` where no password of a ClickHouse user is there, so no page has it |
| `restricted_kind` | "needs a token" | need a token | every kind of the filter needs a token here, [api.md#without-a-token](api.md#without-a-token) |
| `not_scanned` | "not in a scan" | are not in a scan | `event --scan` reads the body alone, so no page has it |

The API and the CLI use the same words for the same cases. All three surfaces read the case of the installation from `/v1/meta` ([api.md#res-meta](api.md#res-meta), [cli.md#stats](cli.md#stats)) and the case of one answer from its `missing` field. A change against a period that was read from different relays is "not comparable", and "How it is counted" says why. The matrix test `web_states_matrix` renders each page on each installation shape of `crates/serve/src/web/shapes.toml` and checks the words ([code.md#integration](code.md#integration)).

<a id="conventions"></a>
## Conventions

<a id="context-rule"></a>**Where the context of a number stands.** One rule for every label, heading and line of a page:

| Place | What stands there | Why |
|---|---|---|
| In the label | what was observed, and the period: "Events seen, 2027-05" | a label is quoted and photographed with its number |
| Beside the value | the unit; the base of a share ("of 61 expected", "of 696 h"); "low coverage" when the document flags it | a share with no base cannot be read; the flag changes the reading more than the last digit does |
| Once in the block, in its head or in one line | the time axis ("by created_at"); the denominator of the month; the place a network time was measured from | every number of the block shares it |
| Once on the page, in the context line | whose view it is, and the time of the data ([#context](#context)) | every block shares it |
| One click away: the "i", the closed parts at the end, the about page ([#text](#text)) | the definition, the cases left out, why two installations differ | the reader who needs it reads it once; on the page it would stand between every reader and the number |

A reader scans a page of numbers. Words that repeat beside every number are skipped after the second time, and then the words that matter ("low coverage", "not asked") are skipped with them. A condition moves one click away only when the name of the number does not claim more without it ([README.md#claims](README.md#claims), test 1). These stand beside their number each time: "as written, not checked" beside a NIP-05 name, a claim about an identity beside a key; "(unverified)" in the title of receipt amounts; the words in an empty place of a chart ("not recorded") and on a hatch ("not asked"), because an empty area reads as zero; "tor" and "edge" beside a latency in a list, because two rows of one column are compared; and every word that stands in the place of a number ([#states](#states)). A title attribute may repeat or expand what the page shows; it never holds the only copy of the base of a share or of a state reason, because a touch screen and a keyboard do not show it.

| What | On the page | In the API and SQL |
|---|---|---|
| Instant | `2026-11-28 14:03 UTC`; seconds and milliseconds only where they were measured (`14:03:11.412`); a column of instants says "(UTC)" in its head and its cells carry no suffix. Never the reader's local time: the server does not know the zone, and a record reads the same for two readers | `created_at` in seconds, `*_ms` in milliseconds |
| Age | on the page of one thing, once beside an instant: `11 d before the data time`, against "data as of", never against the reader's clock | never: only absolute |
| Relative time of the operator pages | `2 min`, `3 h 12 min`, `6 d 0 h` | never: only absolute |
| Day, month, week | in a table, a form, an address: `2026-12-08`, `2026-11`, `2026-W49` (ISO week, Monday first); in a title, a sentence and on an axis: "8 December 2026", "November 2026", "week of 7 December 2026" | the same strings |
| Exact count | `1,993,155`: the default, in a table, in a sentence and in a line under a figure | exact integer |
| Rounded count | `12.4 k`, `24.2 M`, `1.28 billion` (`G` only with bytes), only where the place is short: the large figure of a tile or of a block, the second value of a change, a sentence of "What changed", the description of a page, a column of a list whose values pass one million, the label of an axis; the exact value is in the title and in "The numbers"; one column uses one form | exact integer |
| Shares | one decimal (`97.1 %`); a share above 0 and under 0.1 % with two significant digits (`0.00026 %`, `0.030 %`), so it never reads as zero; 0 is `0 %` | a ratio from 0 to 1 |
| Change | `↑ 4.0 % on October (56.0 M)`: an arrow, which a screen reader and a copy have as "up" or "down" (a column of changes and the terminal have the sign, `+4.0 %`), the percent, the period before, its value. Only between two closed periods; no colour says that more is good. For a count under 1,000 the difference: `↑ 58 on last week (1,304)` | the two values |
| Scores | e-notation with three significant figures (`3.10e-6`) | `Float64` |
| Estimates | marked `est` (only true estimates, such as days until a disk guard) | — |
| Bytes | GB = 10^9, GiB = 2^30, as in the configuration | integer bytes |
| Ids | short hex `9d2d…f06b`, copy gives the full id; npub for authors; in full on its own page | full lowercase hex |
| State | a word next to every colour; colour alone never carries a state | the same word |
| Presence | "served by", "announced by", "absent with proof on", then the unknown split: "not asked", "refused", "not provable", "private kind", "removed here"; "seen on" only as a heading that splits into served and announced | `served`, `announced`, `absent`, `unknown` with `reason`; counts in `unknown_by_reason` |
| Denominator | the base of a share beside it ("of 9.1 M audited", "of 696 h"); the denominator of a month once in its block ("1,294 of 1,482 collected relays covered 2026-11"); "low coverage" beside each number when flagged | `relays_covered`, `relays_collected`, `audited`, `low_coverage` |
| The word | "sighting", "first seen"; panel titles explain it ("which relays had it") | `sightings`, `first_seen_ms` |

<a id="text"></a>**Where a text goes.** Before a text goes on a page, one question: without it, would the reader understand the number wrongly?

| Answer | Place |
|---|---|
| Yes: the number misleads without it ("low coverage", "not asked", "as written, not checked") | beside the number, always visible, in as few words as possible |
| It helps to understand what the number is | the "i" beside the title of the page or of the block: one or two short sentences |
| It is a method, a case left out, a definition | "How it is counted", closed |
| It is for a program or a citation (a view, SQL, JSON, CSV, a permalink, a command) | "Cite, download, query", closed |
| It repeats what the title, the axis or the chart shows | nowhere |

A number that explains itself gets no text and no "i".

- **The "i"** stands right behind the last word of the title, on its line. It is a `<button popovertarget>` with a native `popover`: no script and no inline style, it opens by keyboard and by tap and closes with Escape. A browser that cannot place it beside its button opens it in the middle of the screen. Its text is the field `meaning` of the document where the document has one, so the API, the CLI and the page say the same. At most one for a block, and a warning is never only in it.
- **The answer** is the first thing under the title: one large number, what it counts, its change; under it at most two other numbers, on one line and smaller.
- **Three closed parts end each page**, each one there once and only when it has something (the name of a view with a time, and no link, SQL or command, is nothing): "The numbers", one table for each chart (open in an address with `tables=open`), and on the relay list the other counts of its document; "How it is counted"; "Cite, download, query", with the views that were read, the time of the data, the address of each JSON document, the SQL and the command.
- <a id="go-on"></a>**"Go on"** stands before the closed parts: two or three links to what a reader of the page asks next, each with the words of what it leads to, the name of the place or the question. From the relays, their comparison and the map: which relays answer and how fast, the coverage. From a relay: its comparison with another one, the relays that hold the same events. From an event: its author, its kind. From an author: all its events, who writes the most, the ranking. From the kinds and from one kind: how many events were published, who writes the most. From the coverage: how to read a number here, how many events were published. From the ranking: who writes the most, the events that were cited the most. A question leads to three others. An empty page has them too. The home is made of links; the login, the reference, the status, the configuration and an error, which has its own ways forward, have none.
- **Dates in words** where a person reads: "November 2026", "8 December", "date written by the author". The forms below stay in tables, addresses, files and commands. An internal name (`created_at`, `bb.kind_day`, `as_of`) stands only in a closed part, a form of the API or a command, and in the `meaning` behind an "i", which is the text of the document unchanged.

<a id="words"></a>**The words of the pages.** The one vocabulary of the product is [README.md#vocabulary](README.md#vocabulary). A value of a closed list is printed as stored (`up`, `absent`), but the method and the end of a session have words, also in a filter, whose address keeps the stored value (`neg` is "comparison of ids", `refused_auth` "refused: login"); a `missing` word is printed as its label ([#states](#states)). A word of the project that a reader cannot know has no place on a public page: "insert day" is "stored here on" or "first day", a cut is "counted to", the statistics job is "counted once a day", a filter is not "a NIP-01 filter". The label of a field for people is the `title` of the field in its schema, written once: a page and a column head of the CLI read it there; a CSV has the field names. The field names of this file are those of the vocabulary. An example of `api.md` shows the earlier name of some of them until the issue of [api.md#names](api.md#names) changes it:

| Name in this file | In an example of `api.md` today |
|---|---|
| `coordinates` (the filter) | `addresses` |

| Label on the page | Field |
|---|---|
| Events seen, 2026-11 · "by the date of the events", once per block | `events`; `created_at` |
| Created · the date in the event · after year 9999 | `created_at`; a date that no calendar writes, on every surface |
| so far, since 08:33 UTC | `seen.since_ms` |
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
| coordinate 30023:52f2…:attic-log | `coordinates` (filter); the input `naddr1…` |
| on 1,103 addresses and 58 CDN addresses | `addresses`, `addresses_cdn`: an address is a network address |
| session 81388120 | `session` |
| ↑ 4.0 % on 2026-10 (56.0 M) | `change`, `compared` |
| family | `family` of the kind registry |
| Receipt amounts (unverified) · as written, not checked | `"verified": false`; a NIP-05 name |

The words that only a page prints, with no field:

| Words | Mean | Not used |
|---|---|---|
| this installation | the one BigBrotr installation that serves the page | "instance", "node", "server" |
| the operator of this installation; the operator of this relay | the person who runs the one, or the other | "operator" alone, where a page names both |
| context line | the line of a page that says whose view this is and the time of the data | "banner", "header" |
| What each relay offers · What this installation has from each relay | the two views of the relay list; Collection is a tab of the relay page | "Record" (the record is the fact tables) |
| How it is counted | the block with `meaning`, the time axis and what is left out | "Methodology", "Caveats" |
| Cite, download, query | the block with the cite line, the permalink, JSON, CSV, SQL and the command; the line keeps its name, `cite` | "Cite this" for the whole block |
| The numbers | the table of a chart | "Data", "Table" |
| now counts 56.0 M, 1.2 % more than a week ago | the same period at a later cut | "revised", "corrected" |
| Operator login · log out | the token session | "sign in": no account exists |

<a id="share"></a>
## What a page gives to share

Every public page carries a title, a description, `og:title`, `og:description`, `og:type`, `og:url`, `og:site_name` and one `og:image`, the brand card that the binary serves. In `private` mode a page has none of them.

| Page | Title | Description |
|---|---|---|
| home | `Nostr as seen by Example Observatory · BigBrotr` | `58.2 M events seen and 431,877 keys that signed an event in 2027-05. 1,301 of 1,482 collected relays up, on 1,103 addresses and 58 CDN addresses. Data to 2027-06-01.` |
| relay | `relay.damus.io · relay · Example Observatory` | `up · reachable 99.2 % of 696 h measured in 30 days · 31.4 M events seen in 30 days. As of 2027-06-02.` |
| statistics question | the question, then the name of the installation | the answer now, the sentence of the index |
| event | `Event 9d2d…f06b · kind 1` | `Served by 24 and announced by 2 of 1,482 relays at 2026-12-02.` |
| author | `npub1wj67…gemf6` | `1,840 events seen, 2023-01-01 to 2026-12-08, on 37 relays.` |
| kind | `Kind 30023 · long-form content` | the events and the keys of the last complete month |

- A title and a description hold no content of a stranger: no text of an event, no profile name, no NIP-05 name. Another site shows them under the URL of the installation, and a copied name would let anyone put words there. Ids, kinds, counts and dates only, with one exception: the host of a relay in the title of its page, escaped as on the page.
- With no `[identity] name` the words "a BigBrotr installation" stand in the place of the name: `Nostr as seen by a BigBrotr installation · BigBrotr`, `relay.damus.io · relay · a BigBrotr installation`.
- Each description names the installation or a date: it is read away from the page.
- A relay with `secret_path` is written with `/…` in place of its path in a title, in `og:url` and in the canonical link, as on every page that an anonymous reader gets ([api.md#access](api.md#access)).
- `og:url` and `og:image` are absolute. The origin is the one of the request, under the trusted-proxy rule ([api.md#access](api.md#access)).

<a id="crawlers"></a>
## Crawlers

| Mode | `/robots.txt` | Pages |
|---|---|---|
| `private` | `Disallow: /`, answered without a token | `X-Robots-Tag: noindex, nofollow` on every response |
| `public` | allows `/`, `/relays`, `/map`, `/kinds`, `/stats`, `/coverage`, `/about`; disallows `/events`, `/authors`, `/go`, `/rank`, `/v1/` and every URL with a query string (`/*?`): a filter, a sort or a comparison is not a page to walk | the pages of the allowed routes may be indexed; the event, event list, author, ranking and resolver pages carry `noindex` |

Why the pages of events and keys are not indexed: a crawler would walk one page per event against the anonymous budget ([api.md#budget](api.md#budget)); a search engine keeps its copy of a page after the author asked to delete the event; and the page of a key is not a profile that its holder made. The ranking is a list of keys, so it is public and not indexed, by the same reason. A reader who has the id still opens the page. `/sitemap.xml` (public mode) lists the pages of the allowed routes and one relay page per collected relay with no `secret_path`, so that an operator finds their relay by its host name. A page that this version of `serve` does not have is not in it. The pages of events and keys use both rules, and the first that a crawler meets decides: one that obeys `robots.txt` never fetches them, which keeps the anonymous budget, the first aim; one that fetches them anyway reads `noindex`.

<a id="speed"></a>
## Speed and caching

The budget of one page, as start values:

| What | Budget |
|---|---|
| HTML of one page | 100 KB, 15 KB compressed. The list of events, that of the cited ones and the ranking open with 25 rows, because each row is looked up (the text of an event, the name of a key); the list of the relays is one read and opens with 50; a reader who asks for 500 rows gets them, about 400 KB of events with ordinary texts |
| Requests | first view at most 9 (the page, the stylesheet, six font files, the icon); a later view 1; none to another host |
| Core reads of one anonymous page view | at most 4; the kind page 5; the tab Collection of a relay 7, and 8 while the last closed month has no number; the comparison 5 for two relays and 14 for four, run at most 4 at a time. A page of one month ([#stats-by-relay](#stats-by-relay)) has one more for each later month without a number, 13 more at most. A page is one request against the limit of 4 requests at once per address, which counts HTTP requests ([api.md#access](api.md#access)); the rows of its reads count against the quota of the address. What a page shows of closed insert days comes from the answers that `serve` keeps ([api.md#kept](api.md#kept)) |
| A block whose read fails or is refused | its notice in its place; the rest of the page answers, with status 200. The page is an error where the request is wrong, where the thing that it is of is not there, or where the read of that thing fails |

A chart has a wide and a narrow form, and the stylesheet shows the one that fits. A chart beside another one, the health of one relay and a chart of over 60 periods have the narrow form alone, because every mark of a form has its words with it.

The budget holds for every address of a question page, with six kinds beside each other, `compare=` and the whole record too. The whole columns of a chart are one path. A chart of more than 31 periods has the numbers of its newest 24 periods, and so has a table with a row for each month when they are more than 24 (19 with 5 kinds, 16 with 6): a line under the table says how many more there are and leads to the JSON, which has them. A list of relays has 75 rows (20 of pairs) at most, whatever `limit` says. No page gives a sum or a mean over periods that its document does not have.

<a id="stated"></a>**A text that a relay or an author states** takes 65 characters at most wherever it stands beside other things: the software, the version, the operator, a name, the path of an address, in a cell, a line, a headline or the key of a chart. A longer one has its start and its end with "…" between them, so that two texts with the same start do not read the same. The whole text is in the documents, that of an address is the title of its page, and that of a relay's document is on the page of the relay ([#relay](#relay)). The 62 characters of an onion address are never cut.

<a id="first-rows"></a>A list that a stranger can make as long as they want has its first rows on its page: 20 declared relays, 10 relays that had the events or the event, 10 that did not return it, 10 write relays of its author (when it has more, those that did not serve the event first), 10 sightings in the numbers of its timeline, 10 targets of deletion requests, 20 seeds of the rank, 20 tags, 60 declared NIPs of a relay beside those that were seen to work, 20 changed fields and 24 KB of its document, 50 groups or values of a fact on the page of a question; the ten kinds with the most events, and 20 kinds in a sentence. A text of an event in a list has 200 bytes of the event and 400 of the page. The rows of a list together have 800 bytes times this number, so relays with long names have fewer rows: the small ones take the room first, each in its place, and a long one hides none of them. A line under the list says how many more there are, with a link to the JSON or to the page of the relays of the event, which have them all ("at least" that many, where the page did not read the whole list); so does one under the table of the months of a key, which has the newest 24 when they are more than 60. Under the groups or the values of a question it says that these rows are those with the most, and leads to every row. Of a deletion request the JSON has the first ten targets ([api.md#res-author](api.md#res-author)): a second line says how many more the requests name.

The stylesheet of the design system gives the two faces fallback faces with matched metrics (`size-adjust`, `ascent-override`), so that a line keeps its width and height when the font arrives.

| Response | Headers |
|---|---|
| a public page, anonymous | `etag` of the body without the context line; `cache-control: public, max-age=60`; the `vary` of every answer ([api.md#conventions](api.md#conventions)) |
| any page with a session; `/status`, `/config`; a page with the notice of a block that was not read | `cache-control: no-store` |
| the stylesheet, the fonts, the icon | a path that holds the version; `cache-control: public, max-age=31536000, immutable` |

<a id="accessibility"></a>
## Accessibility

The target is WCAG 2.2 AA. The design system measures the contrast of every pair of colours and gives every state a form and a word ([`design/study/SPEC.md`](../../design/study/SPEC.md)). The pages add:

- One `main`, named `nav` landmarks, a skip link as the first stop, a visible focus ring, `aria-current` on the current place and tab.
- A notice that stands for a block or a page has a heading, so it is in the outline.
- Every chart has `role="img"`, a name, and `aria-describedby` to its table in "The numbers" of the page.
- The title of a page starts with the thing: `relay.damus.io · relay · Example Observatory`.
- Content of a stranger has `lang=""` and takes its direction line by line (`dir="auto"`).
- Each box of the compare form has a label with the name of its relay.
- A target (a pager link, a filter, a tab, a box) is at least 24 px high.
- Motion: none beyond a change of colour. The status page is the one page that updates by itself, and it can be paused ([#status](#status)).

<a id="page-checkers"></a>**Two named checkers judge the pages** of a running installation, each page kind as an anonymous reader of `public` mode gets it, in `tests/acceptance/pages.sh` ([../EXIT.md#release](../EXIT.md#release)): the Nu HTML Checker (`vnu-jar`, the W3C validator engine, MIT, run offline with a pinned version) must report 0 errors, and `axe-core` (through `@axe-core/cli` in headless Chromium, MPL-2.0, pinned version) must report 0 violations of the WCAG 2.2 A and AA rules. Both are test tools of the development host, never part of the image.

<a id="releases"></a>
## What arrives when

| Release | Pages |
|---|---|
| v0.6 | layout and CSS, the context line, home with the universal box and the headline numbers, status with first start, relay list in two views, relay page with its tabs and the block for the relay's operator, the comparison of relays, event page with the author's write relays and the presence line, event list with its search, author page, kind pages, coverage, the statistics index and the question pages on one template with "Cite, download, query", the headline numbers over time, relays by country and network, configuration, about; what a page gives to share, `robots.txt` and the sitemap, the cache headers; token login with the signed cookie; `public` mode pages |
| v0.8 | the analytics pages (arrival spread, spot checks, deletion compliance, no holder left, selective absence) and their blocks on the relay page |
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
| Search on the event list | 100 |
| Analytics pages and relay blocks (v0.8) | 350 |
| Reach, zaps, rank and counts block, followers gained and lost, ranking page (v0.10) | 300 |

The sum is about 5,450 lines; about 4,700 at v0.6 (estimate).

Out of the interface by choice: configuration editing, user management, admin actions, user-configurable charts (SQL and any BI tool connected as `reader` cover them).
