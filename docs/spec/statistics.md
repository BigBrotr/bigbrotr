<a id="statistics"></a>
# Statistics

What this installation counts from its record, by which rule, and when. maintain makes all of it in four parts:

| Part | What it makes | When |
|---|---|---|
| [The counts](#counts) | the numbers of the pages: events, copies, relays, pubkeys, tags, zaps | each night, and each month anew |
| [The day job](#day-job) | the present state of people: newest versions, lists, requests to delete, counts of a pubkey | each night, before nothing else waits for it |
| [Rebuilds](#rebuild) | a table of the day job, whole, from the record | when its rows are not whole |
| [The ranking](#rank) | how near a pubkey is to the seeds of this installation | once a day, with seeds set |

The columns of each table have their comments in `migrations/clickhouse/0001_record.sql` and `statistics.sql`. The record is in [data.md](data.md).

<a id="rules"></a>
## Rules

1. **Of this record, never of Nostr.** A number says what the relays gave to this installation. A number of copies or of losses depends on what was asked.
2. **An event counts once, a copy once for each relay.** The URLs of one relay are one relay ([census.md#relay-identity](census.md#relay-identity)).
3. **The days and months are of the time in the event** (`created_at`), which its author writes. The days of a night are insert days: when a row was stored.
4. **What was removed counts no more**, but for what nobody can count again: a month that was removed whole keeps its numbers, and so does what the rule of what is kept took. What comes in again with a wider rule is not counted twice.
5. **Who signs once is nobody.** An event of a kind with a key for one time (`one_time_kinds`, such as a gift wrap) counts as an event and as no pubkey.
6. **What a stranger states is shown as stated.** An amount in a receipt, a software name and a time are what somebody wrote.
7. **What is not known is not 0** ([#not-known](#not-known)).

<a id="counts"></a>
## The counts

<a id="counted"></a>**A count writes rows under its number and changes none.** It adds the new state of each event that changed and takes the old one away, as rows below zero. So a number is always a sum. The table `counted` has one row for each count that ended, written last; the newest row names the numbers that stand. A count that was killed has no row there, so nobody sees its rows, and the next count deletes them.

```sql
-- the events of each relay in November 2026, as the last count says
SELECT relay_id, sum(events), sum(held) FROM relay_day
WHERE month = 202611 AND number IN (SELECT number FROM counted_now) GROUP BY relay_id;

-- the same as it stood at the end of a past day: the numbers up to that day
... AND number IN (SELECT n.number FROM (SELECT arrayJoin(numbers) AS n FROM (SELECT numbers FROM counted ORDER BY number DESC LIMIT 1))
                   WHERE n.day <= toUInt16(toDate('2026-12-01')))
```

Read `counted` once for all numbers of one answer, else a count that ends between two reads gives a page of two states.

<a id="when"></a>**When.** maintain looks each minute, and makes the first of these that is due:

| Count | When | What it reads |
|---|---|---|
| the open day | while no day is closed yet: from the first events on, and again after ten times what the last one took, a minute at least. So it takes a tenth of one job at most, on any machine | the whole record, which is small then |
| a night | a [closed day](#day-closed) is not counted yet; one day at a time | the events of which a copy or a body came on that day, what a removal took, and what another relay map moves |
| old numbers become one | the days of a month that ended more than 90 days ago have more than one number | the results alone: the state at the end of that month stays, the days in it go |
| a month | a week after the last one, the next month | every event of that month from nothing; what differs is told and mended. Not a month of which the rule took a part |

The first night takes the place of the open day. `counted.until` says up to when the numbers are true: the end of the day, or the start of a count of the open day. `counted.wrong` has the rows that a month found wrong.

<a id="one-cut"></a>**One cut.** All numbers of one count are of the same rows of the record, so a part is never above its whole. A closed day gets no more rows. The open day does: its count takes the last block number of `events` and of `copy_changes` when it begins, and each of its statements reads only the rows up to there. The engine keeps that number for each row (`enable_block_number_column`).

A removal while a count reads stops it, and the next one begins again. A removal that ended is taken out by the next night.

<a id="moved"></a>When two URLs become one relay, or are no longer one, the next night counts again the events that these URLs have.

<a id="results"></a>
### What each result means

<a id="of-relays"></a>Of the relays of an event:

| Table | It says | Rule |
|---|---|---|
| `copies_per_event` | on how many relays an event is | `ever`: that ever gave or listed it; `now`: that still have it |
| `relay_day` | events of a relay by day, and those that it still has | the oldest day that it still has says how far down it goes, but for kinds of which only the newest version counts |
| `relay_kind_month` | events of a relay by kind | `open`: those that it ever gave without auth |
| `events_in_common` | events that two relays both have or had | each pair once, the lower number first |
| `relay_others_month` | on how many other relays the events of a relay are | 0: no other relay ever had them |
| `delay_day` | from the time in an event to the first, second and fifth relay that gave it live | only where the first copy of all came live, and the time in the event is not after it; not for keys of one time, whose time is false by design |
| `first_relay_day` | which relay gave an event first, and how late | the first of `delay_day` |

<a id="of-events"></a>Of the events:

| Table | It says | Rule |
|---|---|---|
| `kind_hour` | events of each kind by hour, and the bytes of their text | |
| `facet_month` | the length of the text, whether a note is a reply, a quote or neither, the words of reports | the length is a number of bits: 9 is 256 to 511 bytes |
| `tag_month` | events with a tag of each name, and the tags | a name has 64 characters at most |
| `tag_30_days` | events, pubkeys and different values of each tag name | the values: about 1 in 100 away from the true number |
| `tag_value_30_days` | the values that most pubkeys used | at most 1,000 of each tag; ids and pubkeys are no values; the tag '' has the hosts of files |
| `cited_day` | the events that most pubkeys cited on a day | 1,000 of a day, and of each way to cite; an event that is not here, or not any more, can be in it |

<a id="zaps"></a>Of zaps, as the receipts state them; nobody can prove a receipt:

| Table | It says | Rule |
|---|---|---|
| `zap_day` | receipts by service, by what was zapped, by amount | the amount is that of the invoice; 0: it states none, or more than 21,000,000 BTC |
| `zap_pubkey_month` | what each pubkey received and paid | the payer is the one that signed the request in the receipt; who zapped without a name is left out |

`msat` has 128 bits: five receipts can state more than 64 hold.

<a id="of-pubkeys"></a>Of pubkeys, all made from `pubkey_day` (events of a pubkey by day and kind):

| Table | It says | Rule |
|---|---|---|
| `pubkey_volume`, `pubkeys_30_days` | how many pubkeys signed so many events, in a month and in the last 30 days | four steps for each power of two; kind -1: of any kind, so its sum of `pubkeys` is the active pubkeys, each once |
| `pubkey_cohort` | of the pubkeys that began in a month, how many signed in each later one | `month_before`: they had also signed in the month before it |
| `pubkey_life` | the pubkeys by the day of their last event, their life and how much they signed | all its rows together are all pubkeys |
| `pubkey_followers` | how many pubkeys have so many followers | by the newest follow list of each pubkey |

<a id="losses"></a>Of losses, lists and requests:

| Table | It says | Rule |
|---|---|---|
| `lost_30_days` | copies that a relay had and has no more | `any` has each once. The other words are what else is known, and no proof of a cause: a newer version, a request to delete, an expiration, older than all that the relay still has. `found_again`: it came back |
| `deletion_day` | copies that a relay had when it got a request to delete them, and those that it still had 30 days later | requests that name an event by its id, signed by its author |
| `relay_lists` | how many newest relay lists name a relay, and how many relays a list names | `writes`: named for writing |
| `events_on_lists` | of the events of 30 days, those found on a relay that their author names for writing | of pubkeys with such a list; `relay_id` 0: on any of them |

<a id="sets"></a>Of sets of relays, for the last full month:

| Table | It says | Rule |
|---|---|---|
| `relays_for_most` | how many online relays are enough for most events | first the relay with the most, then each time the one that adds the most |
| `group_month` | events on the relays of one company, network, country, software or operator, and those on no other relay | a relay of which this is not known is outside each group; behind a CDN the company is the CDN |
| `copies_apart` | on how many relays an event is, when mirrors count as one | mirrors: 99 in 100 of the events of each are on the other, and 10,000 or more |

<a id="no-whole-month"></a>**No whole month.** `[keep]` never takes one of the 3 newest months for its age or for the size, so these numbers end only where the record begins late: with `new` or a day, until a month after it is over. Then the pages and `/v1` say from which day on events are kept (`no_whole_month`), and give no number.

<a id="sample"></a>**Few are all, many are a sample.** What is counted of sets of relays reads all events while the last full month and the last 30 days together have at most 40,000,000, and else one in 16, by the last byte of the id. `counted.sample` says which: 1 is all. Multiply nothing that is a share.

<a id="not-known"></a>
## What is not known

A number that cannot be made is not given, and the reason is: `null` and a word in `missing` ([api.md#conventions](api.md#conventions)), "No data" on a page, no tag in a signed event ([nip85.md#events](nip85.md#events)). `Periods` (`crates/store/src/periods.rs`) decides it for numbers over tags: an event stored without its tags ([data.md#levels](data.md#levels)) says nothing of them.

<a id="untagged"></a>**A filter by a tag** can miss such events. What it finds stands, and the answer says "at least" and names the kinds. When it finds nothing, the number is not known, and never 0.

<a id="day-job"></a><a id="settle"></a>
## The day job

<a id="day-closed"></a><a id="clean-stop"></a>**When a day is closed.** The UTC day has ended, and every writer that wrote on it has written on a later day or has stopped. An import has stopped when nobody holds its lock and none of its inserts is open. The lanes of collect have stopped when the mark `clean` of `collect_stop` is set: collect sets it after its last write, and clears it when it starts. A collect that was killed leaves its last day open until it has started again and written. While `live_journal` holds rows of a day, the day is open too.

<a id="new"></a><a id="no-sighting"></a>**What a day has.** An event is new on the first day on which its body was stored. The job finds it in `events`, never through its copies, so an event without a copy is not missed.

| Table | It holds | Goes in place |
|---|---|---|
| <a id="author-kind"></a>`author_kind` | events of a pubkey by kind, the first and the last | once |
| <a id="current"></a>`current` | the newest version of each replaceable and addressable event | once |
| <a id="deletion"></a>`deletion` | requests to delete (kind 5) and to vanish (kind 62) | again is no harm |
| <a id="lists"></a><a id="list-span"></a><a id="follows"></a><a id="follow-span"></a><a id="mutes"></a>`list_span` | whom a pubkey followed (kind 3) or muted (kind 10000), from when to when | again is no harm |
| <a id="write-relay-span"></a><a id="relay-list"></a><a id="relay-urls"></a>`write_relay_span` | the relays that a pubkey named (kind 10002), from when to when. `core::url` decides which URL is a relay, and reads each different URL once | again is no harm |
| <a id="author-counts"></a>`author_counts` | by pubkey and insert day: notes, replies, reactions and reports received | again is no harm |

A version holds from its `created_at` to that of the next one. The author of a list decides what it says at a time, and never the day on which it came here.

<a id="slices"></a><a id="parts"></a><a id="slice-cut"></a><a id="lists-of-one"></a>**No statement holds a whole day.** The days that wait together are copied once into working tables, and each step reads them in slices of `created_at` that fit the memory. A slice that does not fit is cut in two, down to one event, and the lists of one author between two of them.

<a id="slice-time"></a><a id="streams"></a>A statement takes about 15 s, because live waits for the end of the one that runs: the next slice has as many rows as the last one did in that time. Statements that hold no key take more rows at once.

<a id="one-copy"></a><a id="tag-blocks"></a>The bodies are copied in the order of the slices, with few events in a block: a stranger can write events of any length side by side, and the memory of such a copy is that of its blocks.

<a id="working-new"></a><a id="working-merges"></a><a id="pass-kept"></a>A working table is made new and never emptied: a statement whose client is gone goes on and would write into it. It stays until the next pass, so a step that failed needs no second copy.

<a id="in-place"></a>**Rows go in place whole.** A step writes `<table>_next`, puts it on the disk and then adds it with one statement, so a reader sees a day whole or not at all.

<a id="sum-once"></a>**Once.** `author_kind` and `current` hold sums, and a day that is added twice is wrong. Their state is `failed` from just before the rows go in place until the checkpoint is written: whoever finds it so makes the table again.

<a id="checkpoint"></a>**The checkpoint.** `derived` in PostgreSQL has the last day, the state and the number of the rebuild of each table, and is right when ClickHouse says another thing. It is written first to ClickHouse and then there.

<a id="reach-cut"></a>**The health of the relays** (`relay_health_day`) has one row for each relay and ended day of the checks. It waits for the round that ran at the end of the day, because the checks of that round can have a time in it.

<a id="limits"></a><a id="spills"></a>**Limits.** Every statement of these jobs goes through one door, with a limit of memory and threads, one at a time, when the governor lets it ([flow.md#jobs-limits](flow.md#jobs-limits)). A statement that had to write to the disk for lack of memory is told in the log of maintain.

<a id="failed"></a>**A failure is said where the number is asked.** A step that fails writes at once what failed, since when, how often and why, in few words: no memory, no room, too long, or the name of the error of the engine. `status`, `doctor` and the pages show it with the time of the next try. <a id="failed-unknown"></a>When maintain does not run, or nobody can read what it wrote, that is said instead.

<a id="rebuild"></a><a id="lost-rows"></a>
## Rebuilds

A rebuild writes one table of the day job again from the record, a month at a time, beside the old one, and then takes its place. maintain does it by itself when a table was never made, was lost in a restore, stopped in the middle of a sum, or misses <a id="richer-rows"></a>**richer rows**: an event that was stored without its tags and got them later keeps its insert day, so no day job sees it. Those that an import brought are counted again at once; those of live a week after the last time, together. `bigbrotr rebuild <table>` asks for one.

The counts need no rebuild: each month is counted from nothing again in its turn.

<a id="rank"></a>
## The ranking

How near a pubkey is to the seeds (`[rank] seeds`, [config.md#rank](config.md#rank)) by the follow lists of this record. It is the view of the seeds and no measure of worth, and always stands beside counts. With no seeds there is none.

- **The graph.** The follows of the newest list of each pubkey at the end of an insert day, the cut. Each follow counts the same. A list whose tags are not stored follows nobody, and a key for one time is not followed.
- **The score.** PageRank that starts again at the seeds: a follow is taken with probability 0.85. It ends when a pass changes less than 10⁻⁸ together, and after 256 passes without that it has no result and the last one stays.
- **The rank**, 0 to 100, with n pubkeys and the largest score `max`: 0 when the score is not above 1/n, 100 for the largest, else `min(99, ⌊100 × ln(n × score) / ln(n × max)⌋)`. So each step is the same factor, and 0 means no nearer than a pubkey picked at random. `core::rank` alone computes it.
- **When.** Once for each cut, in the quiet hour; at once after another seed or a restore. The last two results that ended are kept, each with its graph.
- **Its bound.** 4 bytes for a follow and 24 for a pubkey, at most 1/16 of `memory`. A larger graph is not ranked, and `status` says what it needs.

<a id="rank-steps"></a>The steps are in `crates/jobs/src/graph`: seeds, followed keys, follows, pubkeys with their number, edges, scores, and the row of `rank_runs`, which comes last and makes the others count. <a id="rank-seeds"></a>The numbers that its tests compare with are those of `crates/core/tests/data/rank_reference.py`.

<a id="measures"></a>
## Measures

On the development disk, ClickHouse 26.8.73, November 2026 of the test corpus (47.7 M events, 188 M copies), 2 threads and a limit of 4 GB for a statement:

| What | Time | Memory |
|---|---|---|
| a night of 6.7 M copies: which events changed, and their relays | 37 s | 1.3 GiB |
| the same night: `events_in_common` | 9 s | |
| the relays of a month from nothing | 377 s | |
| a result of pubkeys | 1.1 s at most | 0.9 GiB |
| sets of relays, of 12 M, 24 M and 47 M events | 2.5, 5 and 12 min | 2.3, 2.3 and 2.7 GiB |

Not measured: a night on a small machine with its own disk, and `lost_30_days`, `deletion_day`, `relay_lists` and `pubkey_followers` on a large record.
