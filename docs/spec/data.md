<a id="data"></a>
# Data

Why the tables are as they are, and what was measured. What a column means stands beside it in `migrations/clickhouse/0001_record.sql`, `statistics.sql` and `migrations/postgres/0001_record.sql`; what a person can ask, with every column, in [SCHEMA.md](../../migrations/clickhouse/SCHEMA.md). What is counted from the record is in [statistics.md](statistics.md).

"Measured" means: on the development disk, a virtual disk on two SATA SSDs with 28 cores. "Test corpus" means: 167,425,709 events and 3,864,316,584 copies, collected from 2026-03-15 to 2026-06-15. No number here is from a production disk.

<a id="engines"></a>
## Two engines

| Engine | Holds | Never does |
|---|---|---|
| ClickHouse | the record, the indexes, the counts | decide who may write: it has no lock and no transaction over two tables |
| PostgreSQL | what has to change together and weighs megabytes: the relays and their state, the numbers of the epochs, the jobs, what a person removed | hold an event, but on its way to ClickHouse |

There is no third one. An event by its id takes 20.5 ms cold and 8.7 ms warm (p95, measured) from ClickHouse alone; an id store in front of it would take 37 to 40 B of disk for each id, and a filter in memory 17 to 20 GB at 2.5 billion ids.

<a id="tables"></a><a id="conventions"></a>
## Two kinds of tables

**The record** is what nobody can give back: the events, when and where each was found, what was asked of the relays, and what the census saw. A row of it that is lost is lost for good, so it stands on the disk before anybody counts on it. **Everything else is made from the record**: the indexes, the counts, the views. It can be thrown away at any time.

- **The time that a stranger writes decides nothing.** `created_at` is any number up to 2^64 − 1. What has to go forward goes by the day on which a row was stored (`insert_day`, UTC).
- **A month is a partition** of `events` and `copy_changes`. All before 2020 is one, all from 2040 on is one, and the kinds that say who somebody is or what has to go (0, 3, 5, 62, 10002) are one for all times, so an old month can go whole and takes no name, no list and no request to delete with it (`crates/store/src/partition.rs`).
- **A part of an id only finds a row.** Indexes hold the first 4 or 8 bytes of an id or a pubkey; the whole one in `events` decides what is shown.
- <a id="codec-rule"></a>**Every column of the record names its codec**, a measured one or `LZ4`, so a new default of the engine changes nothing.

<a id="events"></a>
## events

One row for each event, as it was signed. The id is computed again and the signature checked before it is stored.

- **The key starts with the kind, then the author.** Most questions are of one kind, and what one author wrote lies together: 472.5 B an event, for 507.8 B in the order of time (measured).
- **Every version stays.** Which one counts is decided when somebody asks ([below](#current-state)).
- **The first insert day of an event stays** when its body comes again: the writer asks for it by the key and writes it once more. Of two rows the older one wins each merge.
- **256 rows to a granule, in blocks of 16 KiB.** A page of events from all over the record opens one granule for each:

| Rows, smallest block | 500 events from anywhere | CPU to insert all | Disk |
|---|---|---|---|
| 1,024, 64 KiB | 377 MB, 1.23 s of CPU, 197 MB of memory | 32.6 s | 1,284 MB |
| **256, 16 KiB** | 185 MB, 0.85 s, 48 MB | 45.1 s | 1,305 MB |
| 128, 64 KiB | 245 MB, 0.77 s, 48 MB | 66.9 s | 1,308 MB |

The price is 5 to 8 µs of CPU for each new event, and about 40 B of memory for each granule: 1.6 GB at 10 billion events (estimate).

<a id="copies"></a><a id="sightings"></a>
## copy_changes

One row each time that it changed whether a relay gives an event: found, not found any more, found again.

- **There is no "last seen".** It would change with every look and write the largest table again and again. Whether anybody looked since is in [`readings`](#readings): a copy says what changed, a reading says how far that can be trusted.
- **A copy names the URL that was read,** and never the relay behind it. Two URLs can turn out to be one relay, and back ([below](#canonical)), and no row of the record changes for it.
- **The import is in the key,** so what two sources say stands side by side, and an import can go again with nothing else.
- **The key starts with the time of the event.** Then "who had this event" reads one granule, and a stretch of time of one relay is read in one piece. For the reads of one relay each granule has the set of its URLs (`relay_url_set`): the newest 101 events of a quiet relay read 0.25 M rows in place of 31.2 M, and the index costs 0.4% of the disk. A second copy in the order of the relays would cost 46% (all measured on a month of 31.2 M rows).
- **No other form is smaller and as true.** A list of relays for each event takes 2.89 B a copy and a bitmap 0.53 B, for 3.00 B of a row; both lose the time and the way in which it was found.

<a id="readings"></a><a id="sessions"></a><a id="presence"></a>
## readings

What was asked of a relay, how far down it was read, and why it ended. It is what tells "not there" from "nobody looked": without a reading that holds the event, no answer says that an event is not at a relay. The rule for a person is in [Presence](../guide/presence.md) and in [What is not known](../guide/not-known.md); in SQL it is the view `event_copies`, under `bb.copy_at` and `bb.copies_at`.

Where the record loses something that it had, `not_read` says so, and the readings of that time count no more: history reads it again.

<a id="census-tables"></a><a id="census-derived"></a><a id="check-day"></a><a id="small-record"></a>
## What the census saw

- **The life of an IP answer, and the limits in a relay document that move with the clock, are no change.** Without the first, 331,184 DNS answers of the test corpus are 6,972; without the second, 3,784 documents are 2,230.
- **The certificate comes from the connection that was made,** never from a second one: a second look said "valid" and "not valid" in turn for 17,153 of 18,206 relays.
- <a id="alias-tests-key"></a>**The key of `alias_tests` is the whole row:** many URLs are compared with one at the same moment, and only a row that is equal in all is the same one sent twice.

<a id="locators"></a>
## Finding an event: ids, lists, by_arrival

`events` is in one order. Three small tables lead to a place in it, and prove nothing: the event itself is read then.

| Table | Leads from | Bytes an event (measured) |
|---|---|---|
| `ids` | the start of an id | 16.3 |
| `lists` | a pubkey, a kind, or a tag with one letter, each newest first | 47.6 |
| `by_arrival` | the order in which events came in | 15.6, for the last 35 days alone |

- **They are written with the event.** Before a writer sends a body, a journal in PostgreSQL names it, and stays until the body can be found; so a stop leaves no event that nobody finds.
- **While one is made again, a miss is no "not found".** The answer is "the index is being rebuilt", until the last month is in.
- **The blocks fit a read by one key.** ClickHouse unpacks a whole block, by default 64 KiB: 200 ids took 37 MB and 57 ms of CPU, with blocks of 4 KiB 4 MB and 22 ms. A merge costs 16% more, which is little beside what collect looks up.
- <a id="arrival-window"></a>**`by_arrival` has a window,** `arrivals` of `[serve]`, as only those who follow the newest read it: 5.5 GB at 10 million events a day, in place of 156 GB at 10 billion.

<a id="relays"></a><a id="canonical"></a><a id="url-rules"></a>
## Which relay a URL is

A relay is a URL with its path; the rules that make two spellings one are in `crates/core/src/url.rs`. An id of a URL is given once and never again, also not after a restore, as it stands in every copy.

Many URLs are the same relay. That is a judgement, and it can be wrong, so it stands apart: `relay_of_url` has a row for each change, each with a new version, and every read goes through it (`relay_of_url_now`). Undo the judgement, and every number is as it was before. Applying it costs nothing that can be measured (147.7 M pairs of a month in 4.2 to 4.7 s, with it or without).

**A change waits** until seven days after the last one, or for a person who asks: each new version has the counts of every month of the URL made again.

<a id="map-load"></a>**No statement may be the one that loads the map.** ClickHouse loads it outside the memory limit of the statement (measured: a statement with 100 MiB took 1,024 MiB, and ended well). So it is loaded when it is made, at the start of ClickHouse, and by maintain at each tick at which it is not there. Without it every read ends with an error that names the cause, never with a wrong number.

<a id="postgresql"></a>
## PostgreSQL

- **One collect, one census, one of each job.** Each holds an advisory lock on a session that stays open, so the lock ends with the process (`crates/store/src/pg/lock.rs` has all of them). A job that says "running" and whose lock nobody holds belongs to a dead process, and the next one goes on from its last position.
- **The session of a lock never connects again by itself.** An answer on it proves that the lock was held all the time.
- **A statement that waits for a lock does not read too:** it would read what was there before the wait.
- **The state of the relays and of each role is here, not in ClickHouse,** so `status` works while ClickHouse is down.

<a id="write-chain"></a>
## How a row comes in

collect writes in epochs of some seconds, live and history each for itself. An epoch writes in one order, each step after the last one is done:

1. its number, in PostgreSQL, and after it the rule of what is kept and what a person removed. A removal takes a number in the same way. So each epoch with a lower number ends by itself, and each later one knows of the removal;
2. the tray, the copies before the events: from now on it is known what can have landed;
3. the events, with their place in the order of arrival;
4. the copies and the indexes;
5. the readings;
6. one transaction in PostgreSQL, which ends the epoch.

So a copy never stands without its event, and a reading never speaks for an event that is not there. If a step fails, the same epoch goes again under its number; every row has a key, so nothing counts twice. `doctor` checks it for each day: `copies_without_event`, `events_without_copy` and `readings_beyond_data` have to be 0.

<a id="equal-rows"></a>**A row can be there twice, so that none is missing.** After a lost answer a writer sends it again. Tables that merge equal rows need `FINAL` or a `GROUP BY` of the key; `checks`, `rounds` and `relay_state_log` keep both, and need `DISTINCT` where rows are counted. The gate reads every statement for it. ClickHouse could leave out the second insert by a token, but it writes the token down before the rows are in place: when that fails, the rows are gone and the token says that they are there (measured on 26.8.73).

<a id="writer-stopped"></a><a id="census-ids"></a>
### When a writer is really gone

**A free lock does not prove that nothing more lands.** When a process is killed, ClickHouse goes on with its last insert: rows came in 6.7 to 47.5 s after the kill (measured). Therefore:

- Each insert has a query id that says whose it is, and ends with a secret token out of PostgreSQL (`crates/store/src/writer/chain_id.rs`). A writer is gone when nobody holds its lock and no query with such an id runs.
- At its start collect sends a small query under each of these ids, which ends the one that runs. ClickHouse answers when that is over, after 34 to 60 ms (measured). If it does not end within 60 s, collect does not start.
- The token is there because anybody who may ask ClickHouse could else take such an id, and hold up the writer. No user of SQL may see the ids of the others.
- One insert is not covered: one that the server has received and not yet listed. That takes less than 1 ms, and a start needs longer to come so far.

<a id="unclean-stop"></a><a id="lacking-locators"></a>
## After a stop

**A kill of ClickHouse loses nothing that it wrote.** The kernel has the pages (40 kills in the middle of inserts, no row was missing). Only a stop of the machine takes what was not yet on the disk.

**What was acknowledged is on the disk, or in a journal.** So there is only one thing to mend: the epoch that was cut. collect ends it at its next start, from the journal and the tray; the block of an import is ended by whoever comes first.

**A part that ClickHouse cannot read** is a loss only if it held something acknowledged. maintain knows from the last sync which blocks were on the disk, and so tells the two apart (`crates/store/src/ops/repair.rs`). A torn part with nothing acknowledged goes, with a line in the log. A lost part of an index or of a count makes that table new. A lost part of the record brings its month back from the backup; what no copy has goes into `not_read`, and `doctor` names it.

ClickHouse does not start with more than 100 broken parts in a table, and one cut epoch of history can leave 160. So the configuration lifts that limit, and the rule above says what is a loss.

<a id="partitions"></a><a id="compaction"></a><a id="exact-counts"></a>
## Parts, merges and exact numbers

**No number counts on a merge.** ClickHouse puts rows with the same key together when it likes: after two full repeats 74% of the double copies were still there 15 minutes later, and a plain `count()` said 724,662,777 for 241,554,259. `FINAL`, `GROUP BY` the key and `uniqExact` all gave the true number. The gate refuses a plain count of the record outside the views and the jobs.

**A count of a whole table goes month by month.** One `uniqExact` over 241 M keys took 28.8 GB of memory.

**A month is merged only when it does harm** (`crates/store/src/ops/compact.rs`): more than 30 parts, more than 5% of known double rows, or rows that were removed. A merge every night would write 270 to 690 TB a year at 10 billion events, and make no answer truer. Up to 30 parts cost little:

| Parts of a month of 434 M events | 1 | 10 | 30 | 100 |
|---|---|---|---|---|
| The relays of one event | 3.1 ms | 3.9 | 4.7 | 6.8 |
| An event by its id | 8.5 ms | 10.1 | 11.6 | 14.5 |
| The newest profile of a pubkey | 3.7 ms | 4.5 | 6.2 | 11.9 |

- A merge of a month needs up to 1.34 times its size free, so 1.4 times is asked for, and `disk_free_min = "auto"` goes by the largest month.
- <a id="replaced-parts"></a>The next merge waits until the parts that the last one replaced are gone: ClickHouse keeps them for some minutes, and two months together could fill the disk.
- ClickHouse makes no part above 150 GiB by itself, so a full month of large events stays in several parts.
- One epoch can write into every month, so the writers lift the limit of 100 partitions for one insert: with it, such an epoch would be refused for ever.

<a id="current-state"></a>
## The version that counts

- Of a kind that is replaced (0, 3, 10000 to 19999) the one with the highest `created_at` counts, of one that has a name (30000 to 39999) the one for each `d`. At the same time the lowest id wins (NIP-01).
- **A version from the future does not count:** one that is dated more than a day after it came in. Else a wrong clock would win for ever.
- **An empty version counts,** and replaces the list before it. So does one that its author asked to delete: it is shown as that, and no older one takes its place.
- A request to delete counts only for events of the same author. By an id it has no time; by a name it takes all up to its own time. A request to delete a request has no effect.

<a id="views"></a>
## The views

`bb` has what a person may ask, with the names of the documents; the tables behind it can change. Each view gives each thing once, whatever is merged. A view with a parameter in its name (`bb.events_of(...)`) reads by a key; the others read all that they cover.

<a id="kind-registry"></a>
## The kinds

`config/kinds.tsv` is the one list of kinds: the number, the name in its NIP, the NIP, the family, and marks (`encrypted`, `restricted`, `text`, `one_time_key`). Its form is in `crates/core/src/kinds.rs`, which reads it when the program is built. The names are those of the NIPs repository of 2026-12-13 and of `nostr-protocol/registry-of-kinds`.

<a id="import"></a>
## An import

**What an import says never stands as what this installation saw.** Each row has the number of the import. Each event also gets a copy at a relay of its own, `import:<name>`, at the time of the import: so no event is without a copy, and to undo an import is to take out the rows with its number, and then each event that has no copy left.

**An event is known when it has a copy,** and not when its body is there: the body can be one that a removal takes at this moment.

For a person: [Bring your own data](../guide/bring-your-own-data.md).

<a id="migrations"></a><a id="fold"></a><a id="earlier-database"></a>
## Changing a table

| File | What is in it | What another version of it does |
|---|---|---|
| `0001_record.sql`, one for each engine | the record, the registry | until `1.0.0` it is changed in place, and a database that was made from another one is refused: no data is kept. From then on it never changes, and a change is a new file that keeps every row |
| <a id="statistics-file"></a>`statistics.sql` | all that can be counted again | makes the changed tables new, and maintain counts them; the others keep their rows. Each table has the mark of its statement in its comment |
| <a id="views-file"></a>`views.sql` | the views and the relay map | runs whole, in about a second, and no row changes |
| <a id="access-file"></a>`access.sql` | the users, rights and limits | is in the configuration of ClickHouse, and counts from its next start |

- `bigbrotr migrate` does it, once, before the roles start. A role that finds another version waits for it, and says so.
- <a id="fingerprint"></a>A file is told by the SHA-256 of its words (`crates/store/src/migrations/fingerprint.rs`), so a comment or a blank makes no other table.
- **Rights are in no table on purpose.** ClickHouse writes the file of a user without a sync, and one that a power cut left empty stopped the next start or locked its user out. Now a start ends with exactly the rights of the file, or ClickHouse does not start.
- <a id="drop-limits"></a>ClickHouse refuses to drop a table or a partition over 50 GB. So each statement of the program that drops one lifts that limit for itself, and the limit stays for what a person types.

<a id="freeze"></a>What is frozen at `1.0.0`, and why each is costly to change, is in [ARCHITECTURE.md](../ARCHITECTURE.md#what-freezes).

<a id="sizes"></a><a id="codecs"></a>
## Sizes

Measured on the test corpus, merged:

| Table | Rows | Size | For each event |
|---|---|---|---|
| `events`, all with their text | 167,425,709 | 74.86 GB | 447.1 B |
| copies, one for each URL | 3,864,316,584 | 11.59 GB | 69.3 B (23.08 copies) |
| copies, one for each relay | 1,621,771,175 | 8.72 GB | 52.1 B (9.69 copies) |
| `events`, one month of 434 M | 434,401,737 | 195.9 GB | 450.9 B |

Of an event, the text takes 278.4 B, the tags 66.0, the signature 63.7, the id 31.9, the pubkey 7.1 and the rest about 3. Of a copy, the id takes 1.44 B, the time in milliseconds 1.26 to 2.08, the URL 0.48. The copies were measured with one row for each copy and before `copy_changes` had its name; those of today have a few bytes more of pubkey, not measured.

<a id="kind-groups"></a><a id="kind-group-ids"></a>**Encrypted kinds** are 10% of the events and 60% of what the texts take on the disk, as they do not get smaller. Without their text an event takes about 282 B (estimate).

<a id="projection"></a>At 10 billion events: 4.7 TB without the encrypted texts, 6.3 TB with them, 14.3 TB with long texts and 23 copies each (estimates, [ARCHITECTURE.md](../ARCHITECTURE.md#size-budget)).
