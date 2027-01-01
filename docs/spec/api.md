<a id="api"></a>
# Reading an installation

Why the answers are as they are. What a program can ask, with every parameter, every key and every refusal, is in `/openapi.json`, which is made from the code; [Ask over HTTP](../guide/http.md) is the page for a person. The columns of SQL are in [SCHEMA.md](../../migrations/clickhouse/SCHEMA.md).

<a id="query-core"></a><a id="surfaces"></a><a id="resources"></a><a id="documents"></a>
## One answer for everybody

Each place (an event, a relay, a statistic, this installation) is asked once, in `crates/query`, and its answer has one type. The page shows it, the terminal prints it, and `/v1` gives it as it is. So a page, a command and a program never say two things, and nobody writes a query beside it. `/openapi.json` comes from the same types.

- <a id="res-index"></a><a id="res-meta"></a>`/v1` names the places, and `/v1/installation` says what was looked at and what was not.
- <a id="res-event"></a><a id="extras"></a>**An answer has one thing that it needs, and the rest beside it.** The page of an event needs the event. What takes too long beside it is `null`, and the page stays.
- <a id="res-relays"></a><a id="res-relay"></a><a id="relay-facts"></a>**What a relay states and what was seen of it stand apart.** A relay can say that it is free and ask for money; both are shown.
- <a id="relay-path"></a>**Nothing follows a relay in an address.** The path of a relay comes from a stranger, and `wss://example.com/checks` is a relay too. So the lists of a relay are parameters.
- <a id="res-status"></a><a id="res-status-hours"></a>**The state comes from PostgreSQL alone,** so `status` answers while ClickHouse is down, and that is when somebody asks.

<a id="conventions"></a><a id="denominators"></a>
## What an answer never does

- **`null` is "no data", and `0` is a count.** A number that was not measured is never 0.
- **A number that depends on what was asked says what was asked.** "Seen on 12 relays" means nothing without the number of relays that were read for that time; it stands beside it.
- **A time of this installation ends in `_ms`.** `created_at` is in seconds and is what a stranger wrote, any number up to 2^64 − 1.
- **A client skips a key that it does not know.**
- <a id="errors"></a>**A refusal is a document too,** with a `type` that never changes its name. "Not found" is said only when the index is whole; else the answer is "ask again later" (`503`), because a program that reads "not found" does not ask again. Each refusal says what to change or when to come back.

<a id="time-values"></a><a id="query-encoding"></a>
**One reader of times** for the API, the terminal and the pages (`core::time`): a day, a month, an instant, a span back from now, or Unix seconds. Both ends are included, as in NIP-01. An unknown parameter is refused, as a program would else trust a filter that nobody read.

<a id="read-paths"></a><a id="count-windows"></a>
## How a list is read

Each event is in some lists: of its pubkey, of its kind, of each of its tags. All lists are in the order of time (`crates/query/src/lists.rs`).

1. **The shortest list leads,** and the others are asked at its times. ClickHouse says from its index how long a list is, and reads nothing for it.
2. **It is read from its end.** The last hour first, then each time 16 times as much. So a quiet author costs a few steps and a busy kind one. ClickHouse counts the whole range that a statement names against its limit, also when a `LIMIT` ends it after 100 rows; that is why the range is cut, and not only the answer.
3. **The event itself decides.** A list has parts of ids, and a stranger can make two that begin alike.

A page that took a second ends with what it has. So it can be short, or empty, and still have a `next`.

<a id="pagination"></a>
**`next` is a place in plain words:** the time and the id of the last event. New events move nothing, and serve keeps nothing of a walk, so a restart ends none.

<a id="arrival"></a>
### What came since

A program that follows an installation asks in the order of arrival, never by `created_at`: history brings old events every day, and it would never see them. Each event has the number of its epoch, and the walk ends below the oldest epoch that is still open. So no event comes in behind the place where a program stands. One can come twice, after a stop, and a program looks at the id.

<a id="budget"></a><a id="cost"></a>
## What a question may cost

| Who asks | Rows | Time | At once |
|---|---|---|---|
| with a token, or in the terminal | 200 M | 10 s | 16 |
| without one, in `public` mode | 20 M | 5 s | 8, and 4 of one site |
| SQL | no limit | 600 s, up to 3,600 | the 16 above |

All are start values (`query::Budget`, `serve::http::share`).

- **A question that does not fit is refused before it runs,** and the refusal says what to add. A limit of time alone would do the work and then give nothing. ClickHouse holds the same limits for each statement, so a wrong estimate costs no more.
- **What a quota counts is rows, not requests.** An id costs some thousands and a scan millions. A statement whose reader went away counts 20 M rows for each second, or else going away would be free.
- **There is no quota of all strangers together:** a few of them would use it up, and shut out everybody else. Each site has its own, and the sites take turns. A whole IPv6 /48 is one site.

<a id="access"></a>
## Who may read

`private` is the start: nobody without a token. In `public` everybody reads the record as it is stored; a token opens only what is about this machine, and the secret path of a relay that somebody pays for.

- **The address of the reader decides nothing.** 127.0.0.1 can be a proxy with the whole internet behind it. The address only tells two sites apart for their quota, and it is taken from a header only when the peer is a proxy that the file names.
- **No kind is hidden in `public`.** What should not be there is not stored, or is taken out.
- **The path of a paid relay is the key of somebody.** Without `ops` its URL ends in `/…` everywhere, also in a search, a cursor and an error.
- **A token never stands in a log or in an address that stays:** the login link opens once, and becomes a cookie.
- <a id="public-slots"></a>**A slow stranger stops nobody.** ClickHouse keeps an answer on its disk until the statement has ended, and only then sends it; serve takes all of it before it writes to its own client. Before that, one client that did not read held a CPU slot for 30 s, and another reader waited 4.1 s in place of 0.07 s (measured on 4 cores).
- **Strangers get less weight, never a lower priority.** With a priority one long scan of the operator ended each public read by its time, ten of ten; with half the weight the same read took 62 ms.

<a id="sql"></a><a id="sql-limits"></a><a id="sql-views"></a>
## SQL

`reader` is for a person, a notebook or an agent: it reads `bb`, and the tables behind it, and writes nothing. `reader_public` is for serve alone, and has in its grant each view that an answer needs.

- <a id="overflow"></a>**A limit gives an error, never a short answer that looks whole.** ClickHouse can also end with what it has; each such setting is fixed to `throw`.
- **Each setting that could pass a limit is fixed.** A reader may set the others. Without it `max_concurrent_queries_for_user = 1000` in a query ran 20 of 20 queries at once, and `max_execution_time = 0` meant no limit at all (measured).
- <a id="part-statistics"></a>**`use_statistics = 0`:** ClickHouse would read a file of every part before the first row, and again after each new part, and a table that collect fills always has a new one (125 files opened in place of 41, measured).
- <a id="sql-streams"></a>A long question over all copies can end with `SETTINGS optimize_aggregation_in_order = 1`: its groups then stay small in memory and do not go to the disk.
- The rights are in `access.sql`, each beside its reason ([data.md](data.md#migrations)).

<a id="archive-relay"></a>
## The relay

At `/relay` the installation is a relay that only reads. It gives what it has whole: no event without its text, as nobody could check its signature, and of a kind that is replaced the newest version alone.

- **`REQ`, `COUNT` and NIP-77 have one set.** Each id in a NIP-77 list can be asked for and comes. This installation asks other relays for just that, and would call itself a liar otherwise.
- <a id="relay-equals-http"></a>**It gives the events of `/v1`,** in the same order: a test asks both 1,000 filters.
- **A wish to delete is no order.** An event that its author asked to delete, or that is over, is given as long as it is stored; NIP-01 has no place for a mark, so the relay does not list NIP-09, NIP-40 or NIP-62.
- **It says what collect wants to hear from others:** how long to wait when it is too much, how many records a NIP-77 session may have, and after `EOSE` if that was all (NIP-67).
- **A slow client costs only itself.** serve reads its next message when it has taken the last answer. Live events wait once for everybody, and who is too far behind is closed.
- <a id="sync-memory"></a>**A NIP-77 session holds its whole list in memory,** 40 B a record. So one has at most a million records, and all together what the part of serve has room for. 16 sessions of a million at the same moment took 141 MB: two ended, the others were told to come back (measured).
- **What this installation signed comes from PostgreSQL,** with the bytes that were sent out. A copy that came back from the network never stands in its place.

<a id="search"></a>
## Search by words

The index has the text of the kinds that people write to be read, and it is off until `[search]` turns it on: it takes as much as the text itself (17.4 GB for 120 M events, measured).

- **The index and the question cut a text in the same way** (`crates/query/src/search/analyzer/v1.rs`, and its twin in SQL); a file of examples is asked of both. Chinese and Japanese signs and emoji are a word each, as nobody puts a blank between them.
- **Newest first, and no rank.** NIP-50 asks for the best first; this archive does not say what is good.
- **No word is refused for being common,** and the number beside a page says "at most": the index can know an event twice until a merge.
- **An empty page would be a lie** when the kinds of the question are not in the index, or while it is being built. That is refused, with the reason.

<a id="res-stats"></a><a id="cut"></a>
## Citing a number

A count changes as late events come in, and that is right. So each answer of a statistic says up to which day it counts (`counted_to`), and `as_of` asks for the numbers of an earlier day. The line to cite has the installation, its version, the day and the address that gives the number again: [How to cite](../guide/cite.md), and what each number counts is in [statistics.md](statistics.md).

<a id="openapi"></a><a id="versioning"></a>
## When it changes

Until `1.0.0` everything may change, and the release notes say what did. From then on a new major version stands beside the old one for two releases. The list "API changes" of each release is made from the `/openapi.json` of two builds (`crates/serve/src/http/changes.rs`), so nobody can forget a line.
