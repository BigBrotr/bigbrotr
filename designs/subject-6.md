# Subject 6: Asking

GitHub: #2947, #3097, #3107, #2599, and the API part of #3063. The questions of the statistics are in `subject-5-questions.md`; the pages that draw the answers in `subject-7.md`. Second page of this subject: `subject-6-doors.md`.

## 1. What a person has when it is done

A person asks the archive in five ways: a page, HTTP, the terminal, a Nostr client, SQL. All five give the same answer to the same question. A list goes on to its end, with nothing twice and nothing missing. A program that was away for an hour asks for what came meanwhile. When something is not here, the answer says whether that is known and why. Strangers can ask as much as the machine can give, and nobody waits behind the second request of another. Private messages are seen only by the one who proves the key, and nobody learns that they exist.

## 2. Promises

| # | Promise | Kind |
|---|---|---|
| 1 | The same filter gives the same events by HTTP, in the terminal and on the relay | promise |
| 2 | A list walked to its end has each event once. A short page always has a "next" that moves | promise |
| 3 | "Not here" is said only when the index is whole and no batch on its way has the id. Else: "not known yet" | promise |
| 4 | Presence of an event on a relay is one of four words, with a time and a link to its proof | promise |
| 5 | A deleted, expired, vanished or replaced event says so, also when the request came a minute ago | promise |
| 6 | What an answer leaves out stands in one list: what, which, why | promise |
| 7 | A stranger learns nothing of hidden kinds: not from rows, counts, errors, times or the length of a page | promise |
| 8 | Private: nobody reads without a token. Public: everybody reads; only the right `operate` sees the machine | promise |
| 9 | A site gets a first place while one is free. Live and jobs do not wait for readers | promise |
| 10 | No request is refused because of what one author, relay or event has. A list gets a short page; a part of a document gets a word | promise |
| 11 | Exact counts, followers with their day, new events by arrival, NIP-50, NIP-77, NIP-42, CSV, SQL, OpenAPI | feature |

## 3. The form

### 3.1 One core, four owners (`crates/query`)

| Owner | Holds | Rule |
|---|---|---|
| **Account** (`account.rs`) | who asks, engine user, rows and time left, its place | the only one that sends a statement, to either engine. Handed on as `&mut`, so two statements at one place do not compile |
| **Selection** (`selection.rs`) | the filter, whose events, newest version or all | made once. Lists, counts, REQ, COUNT, NIP-77 and new events all take it |
| **Road** (`road.rs`; the table of ways in `way.rs`) | where the walk stands | a pure function `next(position, answer) -> statement or end` |
| **Page** (`page.rs`) | items, bytes, position | ends in one of four ways: data, full, cut (the position moved), refused (it did not) |

At the start of a request one read of PostgreSQL gives the **ground**: first number that is not told, last closed day, running removal, the flag "index incomplete". It is kept 1 s for all requests. Nothing looks a second time. Whether a relay was read at a time comes from `core::claim::reads` and the view `bb.read_time`; nobody compares the columns of `sessions` again.
Limits, held by the engine: visitor 20 M rows, 5 s, 1 GB; token 200 M rows, 10 s. A page has at most 500 events and 1 MiB (one event may be larger).

### 3.2 Finding rows

**The rule by the form of the filter.** The first line that fits decides. Keys, tables and what each index can test: `0001_record.sql`.

| The filter has | Leads | Tested there | Tested after |
|---|---|---|---|
| ids | `id_index`, and in the same statement `by_arrival` from the first open number | | all else in the event |
| an address (kind, author, `d`) or only newest versions of authors | `current` to its day, and `events` since | kind, author | |
| words | the text index | | kind, author, time |
| one tag | `tags` | kind, author | relay in `sightings` |
| several tags | the rarest one, by one count of the index for each; ends at 100,000 | kind, author | the others as sets of `tags` in the same range |
| authors and kinds | **two ways**: `events` by its key (kind, author), or `by_time` | | relay in `sightings` |
| authors | `by_author` | kind | relay in `sightings` |
| relay and kinds | **two ways**: `by_time` with a test in `sightings`, or `sightings` with its kind | | |
| relay | `sightings` | | |
| kinds | `by_time` | | |
| only a time, or nothing | `sightings`, each event once | | |

*Two ways:* each is tried with a limit of 20,000 rows, in the order of the table; the first that is not refused gives the page. Both refused: 2 M rows. `events` with no kind and no author is never a way.
*The range:* first the whole rest of the time. Refused by the limit: half of it, the newer half first. A cut is a pair (second, id), so also one second with millions of rows has a smallest piece. Where the kind stands between second and id (`by_author`, `tags`), `by_time` or `sightings` leads that one second.
*The end of the limits:* the page ends with what it has and `next`. HTTP and the terminal give that short page. The relay goes on by itself until its time ends, then sends `CLOSED` with a reason and the second down to which it is whole. A slow answer makes the next piece half as large.
*Hidden kinds:* a visitor's statement counts only rows that he may know. If rows of hidden kinds stand between, the page must not end earlier because of them (T6).

**The table and the tries are `way.rs`.** Fallback, only in this file: the estimates of today (`walk/estimate.rs`) with three rules in place of eleven.

### 3.3 Documents

- **Event.** Marks by the one function `mark::of` (`core/mark.rs`) for a page, a list and one event; its rows come from one read, `query/marks.rs`. It reads `deletion` and `current`, and the requests of today by key. Presence:

| Word | Means | Proof |
|---|---|---|
| served | the relay gave the event | first and last time |
| announced | the relay listed the id and did not give it | the session |
| absent | the relay was asked for exactly this and did not have it, on that date | the session or check |
| unknown | not asked, or it cannot be told | one reason: not read for this time, kind not asked, refused, only after sign-in, or this relay was caught hiding (`relay_mark`) |

A new event with no relay yet says "just arrived". A removed relay row says "removed here", never "absent".
- **Author.** One row by kind and month from `author_kind`, the newest versions in one read, followers and follows from `follow` with their day, relays from `author_relay`. **Outbox check**, read only when it is opened: for the newest 500 events of 90 days and each write relay three numbers: has it; asked, not there; not asked. No test of retention or removal: the page says that these can be the reason.
- **Relay.** One ready row `relay_now` (N.21, subject 4), then three histories as lists: sessions, checks, documents.
- **Rank.** The last run: rank, key, known by, day. No run: which word, and why.
- **Coverage.** One row a month; for a relay its months, with "next" when there are more.
- **Meta.** One document: name, version, what is stored, kinds with their names and levels, which doors are on, limits, the day of the numbers, removals.
- A part that does not fit is null and stands in `left_out`; all others stay. A total is worked out from its parts, never read a second time. Every field is always there; `null` when not known.

**`left_out`**: `[{what: month|kind|relay|part, which: [...], more: n, why: <one of 13 causes>}]`. The sentence of the base ("1,294 of 1,482 relays read ...") is made from it and from `coverage_month`. On the first day it says when the first numbers come.

### 3.4 A question of the statistics

Route, command, form, columns, CSV, text of help and OpenAPI come from one `Question` (subject 5). A parameter is one value that reads, checks and describes itself. The same type is used for the parameters of all other routes. One walker of pages for all of them: the cursor is a row number under one `counted` row; when `counted` changed, it starts again and says so. A CSV is named `<question>-<installation>-<day>.csv`.
What was counted stands always. What is looked up beside it (the text of an event, a name) has a share of the time of its own; when that ends, the row says that its text is not here now.
Each answer has `cite`: question, installation, day, rule, version, address. There is no parameter for an older day.
No answer is kept in `serve`; browsers keep statistics for 60 s. **Check when it is there:** each question of subject 5 twice on staging. One that takes over 100 ms gets a ready row. Only if that cannot be done, a small memory for that one question.

### 3.5 New events

One task uses `Walker` (`store/arrivals.rs`), every 2 s while somebody listens. It goes up to the first number that is not told. It holds the last 16 MiB of texts once for all.

| Door | Takes from it |
|---|---|
| open REQ | events of live and of history that fit. After the stored events it starts 10 s before the end of the read; what came in these 10 s can come twice |
| `GET /v1/events?sort=arrived_ms` | the same walk from a cursor (number, id). Older than 35 days: the answer names `export --after` |

A client that does not read for 60 s, or is 16 MiB behind, gets `CLOSED` and asks again. After a stop of the writer a follower can meet an event twice, never miss one.

### 3.6 Counts

`count` gives an exact number for any filter, by day, month or kind when asked, by the same Road without bodies. A count over whole days of a kind reads `kind_day`; the answer says up to which day. `{"kinds":[3],"#p":[key]}` is answered from `follow` and marked `approximate` with its day. Several filters in one COUNT: refused with one sentence. A list has no number beside it.

### 3.7 to 3.11 The doors

HTTP, relay, who may read, fair turns, SQL: `subject-6-doors.md`.

### 3.12 What was refused

| Refused | Why |
|---|---|
| Asking the engine for a price first | 277 to 332 ms for one question on `events` (M); 1.4 s for a feed of 100 (M) |
| "The limit is the price" for all filters | 317 of 1,000 filters read over 4 times the best way (M): the engine refuses by the rows it could read |
| A hash of the filter in the cursor | it guards a client against itself |
| Kept answers, a number beside a list, a quota | ready rows; a question of its own; Room |
| Short ids | the page copies the whole id |
| Presence with a score | four words can be proved |

### 3.13 Trials T8 and T6, beside the writing

The run, the data and the numbers that decide stand in `subject-1-trials.md`. T8 can change `query/way.rs` alone, T6 the lines `restricted` of the schema alone. The author of this subject writes the forms, a second author runs them; the lead runs what reads staging. Nobody waits.
**Cases to add to T8 by hand,** because each was once a fault: 500 authors with one tag in a year (3.98 M rows, 1.9 GB); a relay with a kind (no page in 12 s); `#p` with `#t`; a quiet tag over all years; feeds of 10 and 100 people, to the first and to the last event; one second with 5 M sightings.
**If T8 fails** for some forms only, only their lines in the table go back to the estimate.
**To add to T6:** the page of a visitor ends at the same event with and without hidden events between.

## 4. Moved, written again, left

**Moved as it is:** `query/src/resolve.rs`, from `query/src/live.rs` the test of an event against filters in memory, `query/src/search/`, `filter/said.rs`, the parser in `filter.rs`; `core/src/{nip19,url}.rs`, `core/src/doc/{hidden,problem}.rs` (six types stay); `store/src/lookup/current.rs`; `serve/src/relay/{frame,auth,nip11,sync}.rs`, `serve/src/http/{conn,client,pack}.rs`, `serve/src/tokens.rs`; the SQL of `author_kind`, sightings of an event and presence; the views that stay; the fuzz targets and their inputs; `filters-1000.jsonl` and `relay_equals_http`; the tests of attacks in `serve/tests/http/access.rs` and `public.rs`.
**Written again:** the four owners, documents, Room, new events, routes. Read first: `walk.rs`, `walk/{marks,count,arrival}.rs`, `presence.rs`, `relay/session.rs`: they hold the cases.
**Left:** `short.rs`, `slice.rs`, `plan.rs`, `kept.rs`, `cost.rs`, `wait.rs`, `first_count.rs`, `so_far.rs`, `denominator.rs`, `complete.rs`, `walk/{estimate,own,served,seen}.rs`, `doors.rs`, `stats/`, `author/written.rs`; `serve/src/{http/{share,caller,front,relay_path,changes,origins,params}.rs, http/api/, relay/{tail,floor_sets}.rs}`. #2947 expects 27,014 lines before and 18,200 after; with the rows of final.tsv less.

## 5. Items

| Ids | Group |
|---|---|
| 6.1, 6.2, 6.3, 6.4, 6.5, 6.7 | one core, finding rows, pages, limits |
| 6.6, 2.36 | "not here" |
| 6.8, 6.9 | new events |
| 6.10, 6.11, 6.12, 6.13 | counts, kept answers |
| 4.14, 6.14, 6.15, 6.16, 7.46, 7.47 | day, base, `left_out`, documents |
| 6.17, 6.18, 6.20 | marks, presence, outbox |
| 6.22, 6.23, 6.24, 6.25, 6.26, 6.28, 9.36 | rank, relays, CSV, the box, meta, forms of ids |
| 6.27, 6.40, 9.30 | one description for each question and parameter |
| 6.31, 6.38, 6.41, 9.34 | errors, headers, schemas from 1.0.0 |
| 5.45, 6.32, 6.33, 6.34, 6.36, 6.37, 9.40 | who may read, fair turns |
| 6.42, 6.43, 6.44, 6.45 | relay, NIP-77, own events later, search |
| 2.42, 2.43, 2.54 to 2.64, 3.32, 6.39, N.33 | SQL, views, bulk doors |

## 6. Faults that must stay impossible

| Fault | Excluded by |
|---|---|
| "not found" while an index is built again (#2519, #2553) | the flag of the ground; the states test asks every door |
| A late insert made each search "incomplete" (#3037) | the open number names its rows; only a rebuild sets the flag |
| A hidden event cost a visitor more than an unknown id (#2801) | T6, and the test `hidden_rows_move_no_granule` |
| A list stuck at one crowded second (#2947, 75) | cut by (second, id) |
| The page of the largest author refused as a whole (#3097) | parts with a word |
| Followers of a person refused after 10 s (#3097) | `follow` |
| An index that lacked rows answered "absent" (#2633, #1706) | absent needs a proof with a date |
| A silent PostgreSQL held a list for ever (F3, F7) | the account's time covers both engines |
| Ten visitors kept out the eleventh | Room |

## 7. Order of work

Two contributions. Until subject 1 and 5 are there: against `theme-a.md` and `subject-5-tables.md`.
1. **The core with its lists, events, authors, relays, counts, new events, over HTTP, terminal and relay.** With Reader and Room, since each read takes them. *Proof:* `filters-1000` as list, REQ and COUNT against plain loops over the test record; each document in the five states; a client of the relay over a restart, midnight and a removal; 40 hostile sites beside an honest one at 256 MiB. **Two readers who do not see each other for `Reader`, tokens, NIP-42, row policies and pasted text.**
2. **Statistics doors, coverage, rank, SQL views, NIP-77, search, CSV, OpenAPI.** *Proof:* for every question and every parameter the printed command, the CSV and the SQL give the numbers of the JSON.

## 8. Done when

- Once, when all is there: the 1,000 filters, 200 events, 50 authors and 50 relays give the same ids and facts from the old and the new product on the copied month. Each difference has its line.
- `relay_equals_http` is green.
- Time, rows and memory of each address are in one table, old beside new, on staging, also while history and a count run. The slowest three were looked at.
- With a token, without, and with a key: a reader who did not write it tried to learn that a hidden event exists, and could not.
