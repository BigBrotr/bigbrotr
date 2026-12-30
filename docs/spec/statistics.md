<a id="statistics"></a>
# Statistics

The derived tables that answer the statistics questions, the job per insert day that fills them in bounded slices, the replay rules, the limits of the jobs, and the release of each table. The record tables they read are in [data.md](data.md). The locators `by_time` and `by_author` are in [data.md#locators](data.md#locators).

Every number marked `(measured)` comes from the whole test corpus (167,425,709 events, 1,621,771,175 pairs of an event and a canonical relay under the offline alias rule of [census.md#relay-identity](census.md#relay-identity)), loaded as 16 insert days of about 10.5 M events and 101 M sightings each, on the development disk (QEMU disk on two SATA SSDs, 28 vCPU, 72 GB RAM, ClickHouse 26.8.59.11). One insert day of the test corpus has the volume of one production day. "Direct" is the same answer computed from the record, warm, 28 threads. A number marked "own engine" is one run of 2026-12-22 on an engine of its own on the same machine under load: one test corpus bucket as one insert day (10,466,541 events, 241,554,259 address sightings with no relay map), or the month 2026-03 of the whole test corpus (12,554,003 events, 210,230,949 address sightings).

<a id="rules"></a>
## Rules

1. **One mechanism.** A job per insert day builds every statistic. No insert-time view, no projection, no refreshable view over a large table ([#rejected](#rejected)).
2. **The input is closed.** The job for insert day *d* runs once day *d* is closed ([#day-job](#day-job)). It reads only rows with `ins ≤ d`. A re-run of day *d* sees the same input and writes the same rows.
3. **Per-period tables are replaced, not added.** A table with `ins` in its key is a `ReplacingMergeTree`; the job writes the rows of (…, *d*); a re-run writes the same keys and the merge or `FINAL` keeps one.
4. **Entity tables use idempotent aggregates.** `min`, `max` and sets: the same rows give the same result.
5. **A sum is written once.** `author_kind` and `current` hold a `sum`. The job marks such a table before it puts a day in place and clears the mark with the checkpoint; a table found with the mark is rebuilt, never written twice ([#sum-once](#sum-once)). There is no insert token.
6. **Reads are exact.** Reads use `FINAL` or `GROUP BY` the key, through the `bb.*` views ([#reads](#reads)). Each value is exact as of an insert day.
7. **Event statistics read `events`; relay statistics read `sightings`.** The relay tables need provenance `all`. A `created_at` month counts as recorded only when provenance was `all` on every insert day that wrote an event of that month: with provenance `off` the events are written and their sightings are not ([data.md#sightings](data.md#sightings)), so a month that history fills on such a day lacks the sightings of those events. The surfaces count "provenance recorded for N of M months" by this rule ([web.md#states](web.md#states)).
8. **Relays are canonical.** Every table with a relay column holds canonical relays: the day pass and the rebuilds map each address through the loaded relay map ([data.md#canonical](data.md#canonical)). The `derived` row of each table keeps the map version it was built with (`canon`). After a map reload each such table is counted again for the addresses that changed ([#moved](#moved)). Two exceptions: `relay_reach` keeps the address, as `relay_state_log` does, and its read maps it, so the `canon` of its answers is the newest version of the map ([#relay-reach](#relay-reach)); and a burst and a session of `delay_first` are of an address ([#delay-first](#delay-first)).
9. **Imported evidence counts as presence, never as time.** Pairs (event, relay) come from every source: an imported sighting on a real address says that relay had the event. Pseudo relays of imports (network `import`) are no relay evidence and make no pair. Every time statistic (`delay_first`, `relay_lag`, the spread) reads only local live rows (`src = 0`, method `live` or `live_auth`); the first and last times of `relay_span` read only local rows (`src = 0`). They are times of the clock of this host. The rows of a time in which it was wrong are counted as they are, in `delay_first`, `relay_lag` and `arrival_spread` too: `clock_offset_s` of the table `rounds` names these rounds ([census.md#clock](census.md#clock)).
10. **Statistics count what was observed.** A removal of whole months (`prune --before`, `--provenance`, `keep`) removes rows from the record and the locators, never from the statistics tables, and a rebuild takes those months from the copy that the removal made of them ([#rebuild](#rebuild), [data.md#prune-stats](data.md#prune-stats)). A row that arrives again later in a removed month counts only in `readded` ([#day-job](#day-job)). The partial forms of `prune` (`--kinds`, `--author`, `--id`, `--to`) leave their month in the record: the counts stay until the next rebuild, which computes the month again from the record. But no row stays under the name of an author whom a person removed: the end of `--author` takes it out of every table ([data.md#stays-removed](data.md#stays-removed)). An import is not an observation of this installation: `prune --import N` starts a rebuild of every table, and the result has no row of import N. A statistic changes otherwise only by a rebuild, which says so.
11. **A statistic says what was measured, and its name claims no more** ([README.md#claims](README.md#claims)). Its name survives a reader who knows Nostr: clients send events to relays, some relays copy events from others and none has to, a relay may drop what the NIPs let it drop, and one installation is one point of view. A statement that a relay holds, lacks or is late on an event counts only events that the relay was expected to hold: events whose author declares it ([#write-relay-span](#write-relay-span)), inside covered windows, and with removals classed by cause ([#removal-causes](#removal-causes)). Every number has a named denominator, a count of things, shown with it. An author statistic counts authors only ([README.md#vocabulary](README.md#vocabulary)): no event of a one-time key enters it. Words that assert intent or value ("censorship", "mirror", "quality", "cannot be replaced", "dead", "on purpose", "loses data") name no statistic.
12. **The work follows the change, in bounded slices.** The job of day *d* reads only the events that got a row on day *d*, one slice at a time ([#slices](#slices)); a monthly table is computed one month at a time; a rebuild reads one month at a time, and one table is rebuilt alone. No statement computes over the whole record.
13. **Zero is a count.** A number that this installation cannot make is never 0, and no sentence says "none" or "nothing" in its place ([#not-known](#not-known)).

<a id="not-known"></a>
## What is not known

A number that this installation cannot make is not given, and the reason is: a document has `null` and the word in `missing` ([api.md#conventions](api.md#conventions)), a terminal and a page have the words of it, and a signed event has no tag ([nip85.md#events](nip85.md#events)). One function decides it for the numbers over tags, for every surface and for the signer: `Periods` in `crates/store/src/periods.rs`. A view of `bb.*` counts the tags that the record holds, whatever `bigbrotr.toml` says, and its comment says what an event at `meta` counts for; a share or a count that rests on an audit is NULL with none.

| Why it cannot be made | Word | Which numbers |
|---|---|---|
| Collect does not run, or `[collect.kinds]` has the kind at `skip` | `not_collected` | each number of that kind; of several kinds, when none of them comes |
| An event of the kind can be stored with no tags: the kind is at `meta`, a period of `config_log`, an import or a prune left it there, and no refetch brought the tags back since, or the table that has the number was not built again after it ([#level-raise](#level-raise)) | `not_measured` | each number over the tags of the kind |
| Events arrived with provenance `off` (rule 7) | `not_recorded` | each number of relays and of arrivals |
| The census does not run, or it knows the fact of none of the relays | `not_measured`; `not_tested` for the write probe | each number of relays by that fact, and of events by a fact of their relays |
| No `ok` audit covers the events | `not_audited` | what an audit alone tells |
| The time in which the events may still come is not over, or the job has not come to it | `not_yet` | the first rows of a statistic, with their day where it is more than the next one |

**A number of one insert day** follows the levels of that day and not those of today: what came on a day does not change later. With the kind at `skip` at any time of the day the number is not known (`not_collected`), and with it at `meta` for any time, not until a raise and a rebuild (`not_measured`). The removals of a day are classed by every request that the record has on it ([#removal-causes](#removal-causes)), so there a time at `meta` before the day counts too, until a raise: a month with such a day has no number of `deleted`. The causes of one event are read by the requests that are here now. A removal with no known request is `expired` or `unexplained`, so where both are 0 the number of `deleted` is known all the same. A number over the whole record needs the kind at `lean` or `full` today and in each period. A time at `skip` before that is not a missing number: the count is of the stored events, history asks for the kind once it is collected, and the coverage says how far it is ([#coverage](#coverage)). The tables of the zap receipts count those that came with no tags, so with kind 9735 at `lean` or `full` today each month of `zaps` says itself what it lacks ([api.md#zaps-unknown](api.md#zaps-unknown)).

<a id="untagged"></a>**A filter by a tag** finds an event by the tags that the record holds of it. So a list and a count look at each kind of the filter, those of its coordinates too, or at every kind when it names none: a kind is **untagged** for the filter when a stored event of it can be without a tag that the filter asks for. That is by the second row of the table: the kind is at `meta` now, or a period, an import or a prune left it there and no refetch brought the tags back since. The `d` of an addressable kind and an `expiration` stay at `meta` ([data.md#levels](data.md#levels)). `since` and `until` leave no period out: an author can write any date, so an old event can come later and one that is dated in the future came before. Of a walk by arrival only the periods of its window count.

The rule looks at the levels and reads no event. When some kind is untagged, what is found stands, and each surface names the kinds and says that it is the least: "at least 12". When nothing is found, the number and the list are not known (`not_measured`), and never 0. A kind at `skip` in the filter has the word of the first row, and a restricted kind that the caller does not get is not named.

Tests: `periods::known_by_level`, `periods::known_on_a_day`, `periods::known_by_requests_of_a_day`, `periods::bare_in_a_time`, `not_known::no_zero_with_kind_7_at_meta`, `a_tag_that_a_kind_can_have_lost`.
13. **Rows go in place whole.** A step writes into `<table>_next`, and one statement puts the rows in place ([#in-place](#in-place)): a reader sees the table before or after it, never between.
14. **The jobs take nothing from the writer or the readers, and freshness gives way first** ([product.md#principles](product.md#principles), P13). Every job statement has a thread and a memory limit and starts on the governor's go-ahead ([#limits](#limits)); past the history guard only the daily job goes on ([flow.md#days](flow.md#days)). A table that a step of the job fills from the working tables is one day behind, or more while history fills old months; a table that needs a whole month, or the whole record of each author, is computed once a month ([#monthly](#monthly)); every answer is exact for the `as_of` it names.

Release: v0.4

<a id="day-job"></a>
## The job per insert day

`maintain` runs the job. It is the only writer of the statistics tables.

**When a day is closed.** Every writer (the lanes `live` and `bulk` of collect, [flow.md#lanes](flow.md#lanes); a running import) writes one `batch` row per acknowledged epoch, with the insert day of its rows ([data.md#postgresql](data.md#postgresql)). Day *d* is closed when the UTC day *d* has ended and every writer that wrote rows on day *d* has an acknowledged batch with `ins > d` below its lowest open epoch number ([flow.md#epoch-number](flow.md#epoch-number)), or has stopped. While the journal of live holds rows of day *d*, the day stays open: a power cut can take rows of these epochs, and the next start of collect writes them again ([flow.md#one-sync](flow.md#one-sync)). An import has stopped here when nobody holds its job lock `import:<id>` and it has no open epoch number: a killed import's last insert, with the `ins` of its seal, still lands after its lock is free, and its number is released only when no query with an import id of that run runs ([data.md#writer-stopped](data.md#writer-stopped)). `maintain` releases it at its next tick, so a killed import holds its days open for one tick, and one that a person stopped between two blocks holds none. The rule asks PostgreSQL alone, because the discovery pass reads it as `census` and as `reader`, which may not read `system.processes` (test `discover::cut_import_stops_no_pass`). <a id="clean-stop"></a>`collect` has stopped only after a clean stop: it sets `collect_stop.clean` when the chains of both lanes end normally, after their last acknowledged epochs (a clean stop, and a pause that closes the writer, [collect.md#prune-pause](collect.md#prune-pause) step 2), and the next writer of collect clears it when it takes the lock, before its first request ([data.md#postgresql](data.md#postgresql)). A database where collect never ran starts with the mark set (from v0.4): nothing of collect is there to wait for, so an installation without collect (installation B of [../EXIT.md#v0.4](../EXIT.md#v0.4) row 3, the monitor-only install of v0.5) closes the days of its imports, and the first take of the lock clears the mark as after a clean stop ([data.md#postgresql](data.md#postgresql), "Clean stop"). A free collect lock is not enough, for two reasons. A live collect has no lock session from a failed or timed-out epoch transaction until its retry takes the lock again ([collect.md#role](collect.md#role)), and the retry writes the epoch that it sealed on day *d*, with `ins` = *d*: measured (study #1500, PostgreSQL stopped 12 s under a live chain, 20 runs), the lock was taken again 15 ms to 4.84 s (median 3.79 s) after PostgreSQL accepted connections. And inside an epoch, a session that ends after the lock check leaves the later steps running: between the `sightings` and `sessions` steps no insert with a chain id runs for up to 2 s (the locator deadline, [flow.md#epoch](flow.md#epoch)), so `system.processes` shows nothing. While collect runs, and after an unclean stop (a crash, a kill), the mark is false: day *d* waits for a batch of each lane with `ins` > *d*, after an unclean stop the first ones of the next start, which first writes the journaled sightings of a cut epoch with their `ins` ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0; test `doctor::journal_keeps_day_open`). Why this is enough: a writer takes its epoch numbers in the order of its seals and writes its ClickHouse rows before the commit, so once a batch of day *d* + 1 is acknowledged and no lower number of that writer is open, no row of day *d* can still come. A lane of collect has one epoch in flight, so its first batch of day *d* + 1 is enough; it seals an epoch at each length, with rows or with none, so a history that is off holds no day. The blocks of an import run beside each other and end in any order: a block sealed at 23:59:59 of day *d* can still write when a block sealed after midnight is acknowledged, and its open number keeps day *d* open (test `import_writer::open_block_keeps_its_day_open`). After a clean stop nothing of that writer is left (every epoch acknowledged, no journal row, no insert in flight), and the next writer clears the mark before its first request and writes only rows of its own seal days, which come after the end of day *d*. This holds for one collect per database, a stated limit ([collect.md#role](collect.md#role)): a second collect B beside a live A that lost its lock session clears the mark at its first take, and its clean stop sets it while A still writes ([data.md#writer-stopped](data.md#writer-stopped), "Not covered"). A clear at every take would not close that gap: A can lose its session inside an epoch and send its next steps with no take. After an unclean stop with no new start, every later day stays open, so `doctor` names the cause and the fix (`collect-unclean-stop`, [cli.md#doctor](cli.md#doctor)). `maintain` checks at 00:15 UTC (start value) and then every 5 minutes. The day closure runs from v0.3, for the invariant checks of each closed day ([data.md#write-chain](data.md#write-chain)); the statistics steps start at v0.4.

**Discovery.** The census reads the links in the events of day *d* itself, once the day is closed by this rule ([census.md#sources](census.md#sources)).

**Order.** Let L be the last closed day. The job takes the oldest day first: day *x* is the lowest `done_ins + 1` of all tables, up to L. <a id="days-together"></a>One run makes one pass, for the days *x* to *y* that wait together: *y* is the last day that every table with `done_ins = x − 1` can take, not after the `done_ins` of a table that is ahead or left out, and the days have at most 32 K rows together in `batch`, or the pass has the one day *x* (start value). A pass costs one read of the months that its days touch, so ten waiting days cost about what one costs. For these days it builds the working tables that these steps read once (the day pass below), then runs the step of every table whose `done_ins = x − 1`, each followed by its checkpoint with *y* ([#checkpoint](#checkpoint)). When more days wait, the run ends and `maintain` starts the next one after the other heavy job that is due, so a long catch-up holds back no backup. The result is that of one day at a time: a step file takes a range of insert days, as in a rebuild (tests `day::several_at_once`, `day::copy_equals_slices`); only `relay_removal_month` reads `current` as of *y*, as a rebuild does. The pass checks the invariants of its days too, with a position of their own, `invariant_day` ([data.md#write-chain](data.md#write-chain)): a day whose checks are stored is closed, so when the closure gives no day, L is the newest checked day. While a prune runs, the checks wait and the tables go on; a later pass fills the working tables for the checks alone. A table never runs a day at or below its `done_ins`, so a plain repeat of the job changes nothing, and a run after `maintain` was killed makes the steps that had not ended and no other (test `day::a_killed_day_goes_on`). The steps run in the order of this file, but those of the tables that the headlines read come first ([#headline-log](#headline-log)): `kind_day`, `relay_day`, `relay_kind_month`, `seen_day`, `replication`, `coverage_month`, `author_day`, `active_authors`, `relay_census_day`. So `seen_day` is before `relay_span`, and the [count of sightings](#sighting-count) and its relays are of one day. They have these dependencies: `active_authors` after `author_day`; `relay_lag` and `relay_first` after `write_relay_span`; `zap_month` and `zap_signer_month` after `zap_invoice`; `day_tags` is filled in the pass, so `facet_month`, `facet_day` and `cited_day` wait for no table. A table in state `rebuilding` is left out until its rebuild ends. <a id="whole-last"></a>Two tables over all authors, `relay_declared` and `relay_list_stats`, have their step once, at the end of the run after which no day waits: they need `write_relay_span`, `author_relay`, `current` and `author_day` at day L, and an answer for a day before L is never read.

**Lock.** The job holds the job lock `day_pass` while it uses the working tables; a rebuild uses them too and holds the same lock ([#rebuild](#rebuild)), and so does a removal of whole months ([data.md#prune-stats](data.md#prune-stats)). The step of each table runs under the job lock `day:<table>` ([data.md#postgresql](data.md#postgresql)), which the roll-up of the table also takes ([#roll-up](#roll-up)); while another session holds it, the run leaves out that table and the tables that read it. One PostgreSQL session holds these locks and writes the checkpoints, and it never connects again: a run that lost its session writes no checkpoint. Each statement that fills a table is sent after the go-ahead, which can take hours, and after a proof on that session, so a run that lost the lock sends nothing into a table of the run that has it now. A statement that the engine works on when the session ends is neither waited for nor killed: its rows follow the table that it opened, and the other run drops that table before its own first fill ([#working-new](#working-new), [#in-place](#in-place)).

**Failure.** A step that fails sets `state = 'failed'` on its table and keeps its `done_ins`; the steps that come after it in the order of dependencies wait for it, and the other tables go on. The run then makes one more pass, so a table that fails at every try is the oldest one in each run and still holds back no other one. `maintain` tries the failed table again at the next check; a failed `author_kind` or `current` is rebuilt instead ([#sum-once](#sum-once)). Its delay grows and the `DerivedLag` alert fires after 24 h ([flow.md#alerts](flow.md#alerts)). A table without a `derived` row is new (a migration added it): `maintain` builds it with a rebuild ([#rebuild](#rebuild)), which creates the row.

<a id="failed"></a>**A failure is said where the number is asked.** A step, a month or a rebuild that fails writes it at that moment, under the lock of its table, and not at the end of its run, which can come hours later: the position of the job `failed:<table>` has for each piece of the table (`day`, a month, `month_end`, `rebuild`, `map`, `relays` of the coverage ([#left-out](#left-out)), and `run` of the ranking, whose table is `rank`) since when it fails, the failed tries since then, the last of them, and why. The end of a run at the history guard is no failure, and a run that was killed writes none ([flow.md#alerts](flow.md#alerts), `DerivedLag`). So a restart of maintain keeps it, and it leaves just before the checkpoint that makes the piece good: a run that is killed between the two leaves a piece that is due, never a failure that is over. The new relay map has an end in each table: one that counts by it is good, whatever the other tables of the run do. A month that is not due any more, or that is kept, takes its failure with it. A restore ends every failure of the backup, because it makes the tables again. A monthly table is `ok` in `derived` only when none of its months is failed, so a good month does not hide a failed one. When one read for many tables fails, as the pass of a day, the checks of that day or the events of a month, each table that waited for it has the failure. The pass of a day also holds back a table that waits for a later day: the checks alone can lack a day after a rebuild, and one table can lag behind the others.

Why is a word and a clause: `memory`, "there was not enough memory for it"; `space`, "the disk has no room for it"; `time`, "it took longer than it may"; `other`, the engine with the name and the code of its error, "ClickHouse refused a statement (CANNOT_PARSE_TEXT, code 6)", or words of our own. The text of the engine is in the log of maintain alone: it can quote a row, a path or a size of the host, and every reader sees this one. A table that waits behind a failed one says so and has its cause: `replication_month` for a month that `overlap` does not have, and a table of the day job, or one of the month end that is due, that reads the failed one.

maintain reads these positions at each tick and writes them with the next try, which is when the job of the piece is due, into its status row. That row is the one source of `status`, `doctor`, the page and the resource of the status ([api.md#res-status](api.md#res-status), `maintain.failed`), and of the answer of each statistic ([api.md#first-count](api.md#first-count), `failed`). `failed` is no other word for "not counted yet", and an answer never says that nothing failed when it does not know it: the numbers are in ClickHouse, and with PostgreSQL gone, as while it restarts, they are given with `failed` as `null` and the word `not_read` for it in `missing`; `maintain.failed` is `null` while maintain has not read the positions. The numbers that the table had before stay, with the day that they are of. A run of the ranking writes it under the lock `rank`, and it leaves just before the row of `rank_runs`, or when the view has its run at this cut; while one of the three tables that a run reads is failed, the ranking waits for it, and with no `[rank] seeds` nothing is said of it. The discovery of relays is a job of the census and says its failure in the same list, as `discovery`, with its own next try ([census.md#read-left](census.md#read-left)). Tests: `stats::a_failed_month_is_said`, `stats::a_failed_day_is_said`, `stats::a_failed_check_is_said`, `stats::a_failed_check_of_a_first_day_is_said`, `stats::a_failed_pass_of_one_table_is_said_of_all`, `stats::a_failure_of_the_map_ends_with_its_own_table`, `rank::a_failed_run_is_said`, `http::the_answers_stay_without_postgres`, `web::an_unknown_failure_is_said`, `web::a_first_count_in_doubt_is_said`, `serve::a_failed_statistic_is_said_everywhere`.

<a id="pass-kept"></a>**A pass is kept until the next one.** The working tables stay after a run, and the position of the job `day_pass` says what they hold: the days, the tables that were filled and the rows in each, the version of the relay map, the last removal and a hash of the statements. The pass writes it at its end, not when a removal or a new map came meanwhile, and the next fill, of a day or of a rebuild, takes it away before it makes the first table new. A run that needs working tables for the same days, with all of this as it was, reads them as they are. So a step that failed costs the next run that step alone, and so does a run that `maintain` had to stop after its pass (tests `day::a_failed_step_needs_no_second_pass`, `day::a_killed_day_goes_on`). When other days wait too, the run that met the failure takes them, and the pass of the table left behind is made again.

<a id="slices"></a><a id="day-slices"></a><a id="wide-day"></a>**Slices.** The job never holds the keys of a whole day in memory. A slice is a range of `created_at` with at most K rows of day *d*, counted in the tables that the fill reads: the `sightings` rows and the `events` rows of the two counts below together for the day job, the `events` rows alone for a fill that reads only `events` (the rebuild of `kind_day`, `author_kind`, `author_day`, `deletion` or `facet_month`); K is the jobs memory divided by 400 B (start value): 5.8 M rows at `memory = "11GB"`, 1.2 M at `"3GB"` ([#limits](#limits)); the statements that hold no key take up to 4 K ([#streams](#streams)); how many rows a slice has within that follows from the time of the one before it ([#slice-time](#slice-time)); a slice that does not fit is cut in two ([#slice-cut](#slice-cut)). One query per record table counts the rows of day *d* per `created_at` hour:

```sql
SELECT intDiv(created_at, 3600) AS h, count() AS n FROM bigbrotr.sightings WHERE ins = {d} GROUP BY h ORDER BY h;
SELECT intDiv(created_at, 3600) AS h, count() AS n FROM bigbrotr.events    WHERE ins = {d} GROUP BY h ORDER BY h;
```

The job packs whole hours into slices, the oldest first, and splits an hour above K by minute, then by second; a second above K is one slice. Each statement of the pass reads one slice `[{a}, {b}]`, so what it holds is of the keys of a slice. Both ends are in the slice: a relay can send `created_at` = 2^64 − 1 ([data.md#conventions](data.md#conventions)), and no `UInt64` end is above it. A key took 150 to 220 B (measured, 4 threads, a month of 29.6 M rows: the pass of 1.32 M keys took 287 MiB in key order and 1.22 GiB with a hash `GROUP BY`). So a history day of 91 M events is 20 to 45 slices, not one set of 13 to 20 GB (estimate).

<a id="slice-cut"></a>**A slice that does not fit is cut in two.** A number of rows bounds no memory: the tags of an event also count, and a stranger writes them. So a statement of a slice that fails with code 241 or 734 is sent again for each half of its slice. Code 241 is the refusal of memory; the same refusal answers with 734 (`CANNOT_WRITE_AFTER_BUFFER_CANCELED`) when it stops one thread of the statement while another thread writes a block or a spill, and the write is the first to report. Code 734 can have another cause, such as a full disk: then each half fails too, down to one event, and the fill fails as with any other code. The halves are the range packed again with half of its rows as K, or, for one second, cut halfway between its lowest and its highest id. A range whose events share one second is sent again as that second. The cut is not at the middle id, because a query for it holds every id of the second and may not fit either (measured: `GROUP BY` over 20 M ids failed at a limit of 763 MiB with the spill at half of it; the lowest and the highest took 5 to 7 MiB); ids that an author chose can make the two halves uneven, but a second is never cut more than 256 deep. A half that fails is cut again, down to one event; only then the fill fails, and no other code is tried again. In a pass, and in a step that goes by its slices, the next slice of the same statement has at most the size of the largest part that fitted, and never under a 64th of its rows for that (start value): a statement that finds too little memory has read most of its rows before it fails, and one heavy second, which a stranger can write, must not make every later slice small. Tests `run::a_slice_begins_with_what_fitted`, `run::a_heavy_second_costs_its_own_slice`. So each statement of a slice also names a range of ids, `AND id >= {i} AND id <= {j}` beside each range of `created_at` (the examples of this file leave it out): every id, but in a part of one second. One set has none: the hours of the days in `day_known.sql`. It writes no row, it only says which granules to open, and for a part of one second it holds the hour of that second: the ids beside it say which rows go in. A failed statement can leave whole blocks behind, so each one writes into `<table>_slice`. The order is the same for each part, also for a half after a failure: a proof of the job lock, `<table>_slice` made empty, the go-ahead, a proof, the statement, a proof, `ATTACH PARTITION`. A `<table>_slice` that the same session filled last for the same table by a statement that ended well is truncated; any other one, also after a failure, is made new ([#working-new](#working-new)): the engine writes the definition of each new table to the disk, 95 ms on busy disks (2,831 tables took 269 s of the first closed day of an installation of 60 relays). Without the first proof, a run that lost its lock empties the table that the run with the lock fills: the statement of that run ends well and its attach adds nothing (measured). The attach adds the rows to the table that the slices fill: a working table, the `<table>_next` of a monthly table, or the `<table>_part` of a step in slices ([#parts](#parts)). This holds for every fill in slices of `created_at`: the day pass, a rebuild, a monthly table. One fill is not cut so: step 1 of `author_volume_month` ([#author-volume-month](#author-volume-month)) reads ranges of `kind`, and a cut by `created_at` or by `id` would write an author of a kind twice, and step 2 would count two authors (measured). It is cut in two ranges of `kind`, and one kind in two ranges of `pubkey`, the next column of the key. What a month finds once ([#month-events](#month-events), [#deletion-compliance](#deletion-compliance)) is cut by the author, by the id or by a hash of what a row is of: its files read the whole month in each part, `{first}` to `{last}`, so no part ends inside a second, and a row is in one part. The steps that read lists are cut by the author ([#changed-authors](#changed-authors)), the one of the relay lists also between two lists of one author ([#lists-of-one](#lists-of-one)), and the count of `cited_day` by the target ([#cited-day](#cited-day)).

<a id="harm"></a>**A stranger stops no table.** An event can be as long as `max_event_size` ([config.md#event-size](config.md#event-size)), a stranger writes as many as they like, and one event is the smallest slice. So every statement keeps these rules. What an event names (relays, ids) is joined as rows, and no value is looked up in the whole text once for each relay or event. A text that can be as long as the event stands once and not beside each of the relays that gave it: a hash stands for it there. An array that can name every relay stands beside no row of its own relays: 19,000 relays, each beside all of them, are 1.35 GiB. Of an author with many lists a statement holds those that its slice asks for, and the rows of one author are cut too: by list ([#lists-of-one](#lists-of-one)), by the key that the lists name ([#list-span](#list-span)), by relay ([#relay-list-stats](#relay-list-stats)). A condition on a long text runs after the read (`optimize_move_to_prewhere = 0`): the engine reads the text of a condition that it moves to the front with no bound in bytes when the rows stay (measured: 5.50 GiB for 5,000 requests to vanish of 400 KB that name the relay asked for, and 79 MiB so). The tests `harm::the_day_and_the_month_end_…`, `harm::a_rebuild_ends_…`, `harm::a_prune_ends_…` and `harm::the_other_jobs_and_a_visitor_end_…`, each `with_lists` and `with_texts`, hold the worst event of each kind, on 2,000 relays, with a registry of 19,000 relays and the memory of the smallest installation: every table ends `ok`, and the counts of the ordinary notes beside them are right. <a id="month-authors"></a>A list and a request to vanish stand once for their author in a month too: of both, `month_events` keeps only the relays with a copy of the event. A run copies the whole ones once into two working tables of its own, `month_lists_part` (author, version, and of the relays that it names those with a copy of an event of the month or a session that asked for it) and `month_vanished_part` (author, relay, time of the last request), and `selective_absence` joins them for the relays that a list names and that have no copy. These two are cut by the author, and one author can have any number of lists and of requests: the first statement holds none of them, for it reads the lists in the order of their table and has the registry on the other side of its join, and the second holds one time for each relay of the registry (measured at 454 MiB, for one author: 400 lists of 19,000 relays took 48 MB, 8,000 requests that name 19,000 relays each 244 MB).

The runner bounds the blocks of these statements too: `min_insert_block_size_rows = 262144`, `min_insert_block_size_bytes` = 32 MiB, `aggregation_in_order_max_block_bytes = 1000000` (start values). With the defaults of the engine (1,048,449 rows, 256 MiB, 50 MB) the blocks, not the keys, filled the memory of a small machine. The third one counts once for each part of a table that a statement reads in order: with 8 MB, `day_pairs` over 85 parts of `sightings` failed under a limit of 624 MiB, and with 1 MB it took 425 (measured). `day_events` names 250,000 bytes itself, because its blocks hold arrays: with 1 MB it took 207 MiB over 3 parts of `day_pairs` and failed over 50 under a limit of 454, and with 250 kB it took 387 over 50. `day_pairs` names 100,000 bytes and blocks of 1,024 rows: a read in order holds a block of each part, and a fill can meet very many. Measured under a limit of 454 MiB, 2 threads: 3.6 M sightings of one day in 80 parts took 397 MiB with blocks of 8,192 rows and 1 MB, and 284 with these, for 20 CPU s in place of 13; a whole later day over 465 parts 400 and 315, for 16 CPU s both times. `day_new` has blocks of 1,024 rows too, and it reads tables that the pass fills with a part for each slice. Measured under the same limit on one slice of 749,000 events, with `day_bodies` and `day_events` in 7, 20 and 50 parts each: 410 MiB, 444 and a refusal with blocks of 8,192 rows, and 357, 374 and 426 with these, for 4.5 CPU s in place of 3.5. So the parts still count: with more of them such a slice can be refused, and then it is [cut in two](#slice-cut).

<a id="spills"></a>**A slice that spills is told.** A statement whose groups pass half of its memory writes them to the disk ([flow.md#jobs-limits](flow.md#jobs-limits)) and does not fail, so nothing cuts it, and a count of rows that is wrong for a record shows in no error. So after a job of maintain has ended, one line of the log names each step with a spill since the last look: `step`, the `statements` that did and `of` how many, and the `bytes` on the disk. The look is the last step of a tick, so a ClickHouse that does not answer holds nothing else of the tick; the next tick with an answer looks again. They come from `system.query_log`, by the ids of the bulk door. Tests `a_step_that_spilled_is_told`, `maintain::jobs::tests::a_spill_is_told`, `maintain::jobs::tests::a_job_that_ended_holds_no_tick`.

<a id="slice-time"></a>**A statement of a slice takes about 15 s.** The jobs give way to a late live between two statements ([flow.md#jobs-wait](flow.md#jobs-wait)), so live waits for the end of the one that runs. The memory says how many rows a slice can have, and nothing of its time: on a slow disk that is the time of its bytes. A row of `day_pairs`, `day_events` and `day_new` has an id and an author, 64 bytes that no codec makes smaller, so a slice of 2 M events writes 126 to 134 MB for each of them, which is 85 to 90 s at 1.5 MB/s.

So the first slice of these three has 500,000 rows, and each next one as many as the engine does in 15 s by the time of the one before it: at most twice the size that was set for that one and what the memory allows, at least half of the first (start values). Every other fill of the pass, and each step that goes by its slices, begins with all the rows that fit, and follows the time from there: it writes little, and more slices would leave more rows of one key apart. The time is that of the statement alone, without its wait for live. A statement also has a cost whatever its rows, for the files that it opens; two statements of different sizes tell it. Where it is more than half of the 15 s, the next statement takes twice as long as that cost: a smaller one would end no sooner, and there would be more of them. `day_known` reads the whole month for each slice, so one of 8 K is cheaper than two. The slices follow from the one count of the day: whole hours while they fit, and an hour that does not is cut as if its rows lay evenly in its time. Where they lie close together, one part of it can have up to K rows more than its size and take longer; one that does not fit the memory is cut ([#slice-cut](#slice-cut)).

More slices read more rows at their ends alone, a granule in each part. So the five working tables whose key is that of a slice have granules of 1,024 rows. Measured on ClickHouse 26.8.73, 2 threads, a limit of 454 MiB, the three statements together (rows read in millions):

| Record of the pass | Slices | Rows read, granules of 8,192 | Granules of 1,024 | MB written |
|---|---|---|---|---|
| 2 M new events of 28 hours, one relay each | 1 | 15.9 | 15.7 | 406 |
| | 9 | 20.4 | 16.7 | 406 |
| 4 M sightings of 24 months, a half of them of known events, beside 20 M older ones | 1 | 65.7 | 65.5 | 1,163 |
| | 14 | 73.7 | 67.0 | 855 |

The one slice of `day_new` found too little memory in both. So its row lacks the rows that the two halves read, and its MB are computed: those of the other two statements, and those of `day_new` in the slices of the row below.

`day_pairs` also writes less in small slices: the engine sorts its pairs for the join, and above 64 MB it writes them to the disk a second time. The whole job on a day of 2 M events, with `day_new` in blocks of 1,024 rows, on a disk of 8 MB/s read and 1.5 MB/s written, with live beside it at 115 events a second and no wait for it, one run each:

| Slices | `day_pairs`, `day_events`, `day_new`: the longest statement | The longest other one, `day_known` | The job | MB written | Rows read | Lag of live: median, over 10 s |
|---|---|---|---|---|---|---|
| as large as the memory allows | 131 s, 102 s, 162 s | 39 s | 780 s | 513 | 94.7 M | 8.4 s, 43% of the time |
| by the time, granules of 8,192 | 14 s, 17 s, 23 s | 22 s | 1,061 s | 514 | 119.7 M | 6.4 s, 11% |
| by the time, granules of 1,024 | 17 s, 16 s, 21 s | 24 s | 880 s | 517 | 95.8 M | 7.1 s, 6% |

In each run a backup went beside the statistics in the first minute. Its longest statement took 26 to 27 s, longer than any of the job with short slices.

The small granules cost 3.5 MB in `day_bodies`, whose blocks compress a little less. Tests `run::sliced::a_statement_takes_the_wanted_time`, `run::slices_pack_hours`.

<a id="streams"></a>**The pairs, the events and the new events are streams.** What a slice pays whatever its rows is the files of the record that it opens: one for each part and column in its range. Measured on 60 relays (ClickHouse 26.8.73 with 2 GB, cold files), a slice with 0.65 M pairs of 24 parts opened 212 files and waited 30 of its 39 s for them, so a slice of 0.9 M sightings cost about what one of 4.9 M did. So these three statements hold no key: `day_pairs`, `day_events` and `day_new` read their tables in the order of the key (`optimize_aggregation_in_order`), and join them with a merge join, whose two sides have that order. They take up to 4 K rows at once (start value), as `day_known` takes 8 K. Two sets are left. On a day with older rows in the slice, `day_pairs` has 8 bytes for each id of the days, and the hours of the days, which let the engine open only the granules that these touch; with no older row it has none. And `day_new` groups only the events with more than one row, because a group holds the tags of its event. The minimum of a pair by its first insert day and its time is one number, the day above the milliseconds: `argMin` with a tuple goes row by row. Measured on one later day of the same record (0.7 M of its events had older rows), the three statements together with a limit of 454 MiB, 2 threads; before: with the keys of a slice in sets and hash tables:

| Slice | Before: CPU s, highest MiB | After: CPU s, highest MiB |
|---|---|---|
| 0.14 M pairs | 2.1, 173 | 1.4, 89 |
| 1.68 M pairs | `day_pairs` failed after 6.1 s and went in halves | 15.0, 386 |
| 3.40 M pairs, the whole day | three slices, of which two failed | 27.3, 415 |

<a id="tag-blocks"></a>**A statement that reads the tags of the record takes few events at a time** (`max_block_size`, with `use_query_condition_cache = 0`): the copy of the bodies of a pass and of a month, the relays and the keys of the lists, and the insert into the locator `tags`. Such a statement holds no key, so its memory is that of its blocks, whatever the number of its rows, and a smaller slice of `created_at` needs the same. The engine takes the rows of a block from the average row of the part, and with the query condition cache on it reads no block smaller than a granule. With granules of 1,024 events a run of events with long tags, side by side in the key of `events`, was one block of 94 MiB in each thread, and each expression over the tags made a copy of it. The other way costs CPU: the copy of a pass computes some 40 expressions on each block, and the call of one costs the same for 10 events as for 100. So the copy of the bodies takes 512 events at a time and gathers 262,144 rows for a part of the table, and one that finds too little memory (code 241 or 734) is sent again with 64 and 4,096, then with 8 and 2,048, and only then for the halves of its months (start values). The other statements take 128 and are cut by the author or the id. Measured (ClickHouse 26.8.73 with 2 GB):

| Events in a block | 1,000,000 notes with 2 tags, but 3,000 in a row with 1,500 each: peak in MiB | 2.6 million events of the test corpus, both sends: CPU s |
|---|---|---|
| 128 | 217 | 31.9 |
| 256 | 327 | 21.3 |
| 512 | 479 | 15.1 |
| 1,024 | 741 | 14.3 |

The insert into `tags` with 128: 285 MiB in place of 659, on the test corpus 319 in place of 572. Test `run::long_tags_in_a_row_fit`.

With 1 and with 28 threads, and with 4 and with 28 insert threads, the first two slices pass as well. One second of 120,000 events, cut by its ids, gave the rows of one slice in the three tables. The drop, the create and the attach around a statement took 72 ms (load 78).

A day costs what it changed. Live data touches the newest one or two months and a few late rows: the late-row test read one month in 0.67 s (measured). A day with rows spread over every month (a history import, from v0.5 every audit day) reads every granule that holds one of its keys, at most the whole `sightings` table: 3.23 G rows in 20.9 s per test corpus day (measured), about 10.5 to 22 min at 10 G events (estimate, linear). The job cannot skip old months: a late row in any month changes its statistics.

**The day pass.** Working tables, made new at the start of each pass ([#working-new](#working-new)) and filled slice by slice; each step reads them once. They hold no tag that a step does not read: those of a request to delete, and the `d` of an addressable event. Two lists from `prune_log` enter the pass as parameters: `{removed_ev}`, the partition values (`mon(created_at)`, [data.md#conventions](data.md#conventions)) of the months removed as a whole from `events` (`what` = `months` or `keep`), and `{removed_sg}`, the same for `sightings` (`months`, `keep` or `provenance`). A row of a removed month is marked `readded` and counts only there ([#rules](#rules)).

The pass and every step file take a range of insert days `{d1}` to `{d2}`. The day job runs them with the days of the pass and the key filter `{keys}`; a rebuild runs the same files with `d1 = 0`, `d2 = D` and no key filter ([#rebuild](#rebuild)), so the two cannot differ in a count. Where an example of this file names one day `{d}`, its file takes the first insert day of the row (`mi` of a pair, `fi` of an event, `x` of a change). A step that joins a table of the current state (`write_relay_span` in `relay_lag`, `current` and `deletion` in `relay_removal_month`) reads it as of the last day of the pass, as a rebuild does.

<a id="one-copy"></a>**The bodies of the days are read once.** The key of `events` begins with the kind and the author, so a slice of `created_at` prunes no granule of it: a pass that asked `events` per slice read the month once per slice. So the pass copies the body rows of its days one time, with no grouping, into `day_bodies`, whose key is that of a slice. A statement copies at most K ÷ 8 rows, or 10,000 when that is more (start values): whole months, or an equal range of the authors of a month that has more. So each one reads the files of its own rows alone, the partition of a month or one range of the key, and the live writes wait for no long statement. Measured on a month of 1.13 M new rows (ClickHouse 26.8.73, 2 threads): a quarter of the authors read 103,424 rows for 93,567, and took a quarter of the CPU of the month. Every statement after it reads the copy: `day_new` takes the row that counts, `day_pairs` its author. One question is left to the old rows, "was this body stored before *d1*?": `day_known.sql` answers it with one read of the key columns of the months of the days, for 8 K keys at a time, by the hour and the first 8 bytes of the id, and adds the old rows to `day_bodies`, where `ins < {d1}` tells them; another id with the same 8 bytes is a row that no slice joins. The day job needs it, a rebuild does not (`d1 = 0`).

```sql
-- The body rows with ins in d1..d2, one row for each row of events; and of the events with a sighting or a body on these
-- days the rows with ins < d1, with kind, pubkey, created_at, id and ins alone
CREATE TABLE bigbrotr.day_bodies (
  kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32), content_len UInt32,
  level Enum8('meta' = 10, 'lean' = 20, 'full' = 30),
  tags Array(Array(String)),   -- only for kinds 5 and 62; else []
  d String,                    -- the value of the first d tag, only for kinds 30000-39999; else ''
  facets Array(Tuple(String, String)),  -- the (facet, value) pairs of the row (#day-tags); [] at meta, and in a rebuild whose tables read none
  receipt Array(Tuple(          -- what a zap receipt states, one element (#zap-month); [] for every other event, at meta, and when no table asks for it
    class   Enum8('counts' = 1, 'invalid' = 2, 'implausible' = 3, 'self' = 4, 'receiver_signed' = 5),
    msat    UInt64, invoice FixedString(16),
    targets Array(Tuple(target_type Enum8('p' = 1, 'e' = 2, 'P' = 3), target FixedString(32))))),
  ver UInt32, ins UInt16
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- Every (event, canonical relay) pair of the events of the pass, with ins <= d2
CREATE TABLE bigbrotr.day_pairs (
  created_at UInt64, id FixedString(32), relay UInt32, kind UInt16,   -- relay: canonical
  pubkey FixedString(32),  -- the author, from day_bodies; 32 zero bytes: no body row
  mi UInt16,               -- min(ins) of the pair over all its addresses, methods and sources: its first insert day
  fs DateTime64(3),        -- first_seen of the pair on its first insert day (mi), any method, any source
  fo Nullable(DateTime64(3)),  -- first_seen on the first insert day that has a local row (src 0), any method; NULL: none
  fl Nullable(DateTime64(3)),  -- first_seen on the first insert day that has a local live arrival (src 0, method live, live_auth); NULL: none
  fl_address UInt32,       -- the address of that arrival; 0: none
  ll UInt16,               -- that insert day of fl; 0: none
  la UInt16,               -- the first insert day with a local row that the relay served with no AUTH (src 0, method live or req); 0: none
  readded UInt8            -- 1: the created_at month of the pair is in {removed_sg}
) ENGINE = MergeTree ORDER BY (created_at, id, relay) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- One row per event of day_pairs and insert day x of d1..d2 on which a pair of the event is new
CREATE TABLE bigbrotr.day_events (
  created_at UInt64, id FixedString(32), kind UInt16,
  x UInt16,                -- the insert day of the change
  k_before UInt32,         -- relays with mi < x
  k_after  UInt32,         -- relays with mi <= x
  fs DateTime64(3),        -- first sighting anywhere among the pairs with mi <= x
  fl Nullable(DateTime64(3)),  -- first local live arrival among the pairs with ll <= x; NULL: none
  fl_relay UInt32,         -- the relay of that first local live arrival; 0: none
  pubkey FixedString(32),  -- the author, as in day_pairs
  lr Array(UInt32),        -- the relays with a local live arrival of the event on insert day x (ll = x), in the order of arrival
  fa Nullable(DateTime64(3)),  -- first local live arrival on the first insert day with one, up to x; NULL: none
  fa_address UInt32        -- the address of that arrival, the same by every relay map; 0: none
) ENGINE = MergeTree ORDER BY (created_at, id, x) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events whose first body row has an insert day of d1..d2, with the columns the steps need
CREATE TABLE bigbrotr.day_new (
  kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32),
  content_len UInt32, level Enum8('meta' = 10, 'lean' = 20, 'full' = 30),
  tags Array(Array(String)),   -- only for kinds 5 and 62; else []
  d String,                    -- the value of the first d tag, only for kinds 30000-39999; else ''
  fi UInt16,                   -- the first insert day of the event
  arrival DateTime64(3),       -- first sighting among the pairs with mi <= fi, when one of them is new on day fi; else the end of that day
  readded UInt8,               -- 1: the created_at month of the key is in {removed_ev}
  facets Array(Tuple(String, String)),  -- the (facet, value) pairs of the event (#day-tags); [] at meta, in a rebuild whose tables read none, and for every event before v0.8
  receipt Array(Tuple(          -- as in day_bodies
    class   Enum8('counts' = 1, 'invalid' = 2, 'implausible' = 3, 'self' = 4, 'receiver_signed' = 5),
    msat    UInt64, invoice FixedString(16),
    targets Array(Tuple(target_type Enum8('p' = 1, 'e' = 2, 'P' = 3), target FixedString(32)))))
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events of the pass that can break an invariant of the record (#day-faults)
CREATE TABLE bigbrotr.day_faults (
  created_at UInt64, id FixedString(32),
  has_body UInt8,              -- 1: a body with no sighting on d1..d2; 0: a sighting with no body
  ins UInt16                   -- the first insert day of that row in d1..d2
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;
```

First the copy, for all `created_at` at once, and its old rows for the slices of 8 K rows; then the pairs, the changes and the new events, one table after the other, each in slices `[{a}, {b}]` of up to 4 K. `{keys}` is, in the day job, the events with a sighting on the days: `AND intDiv(created_at, 3600) IN (…) AND reinterpretAsUInt64(id) IN (SELECT reinterpretAsUInt64(id) FROM bigbrotr.sightings WHERE ins BETWEEN {d1} AND {d2} AND created_at >= {a} AND created_at <= {b})`; a pair more, of an id with the same 8 bytes, has no row on the days. A rebuild leaves it out, and so does a slice that has no sighting with `ins < {d1}`. `mon(t)` is the partition value of [data.md#conventions](data.md#conventions):

```sql
INSERT INTO bigbrotr.day_bodies
SELECT kind, pubkey, created_at, id, content_len, level,
       if(kind IN (5, 62), tags, []), if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], ''),
       if(level = 'meta', [], arrayConcat({facets}, if({content} AND level = 'full', {content_facets}, []))),   -- #day-tags
       {receipt},   -- of a kind 9735 with its tags, by the rules of #zap-month; else []
       ver, ins
FROM bigbrotr.events
WHERE ins BETWEEN {d1} AND {d2}
  AND if({content}, kind IN (0, 1, 7, 42, 1111, 30023), kind NOT IN (0, 1, 7, 42, 1111, 30023));

INSERT INTO bigbrotr.day_bodies (kind, pubkey, created_at, id, ins)      -- day_known.sql
WITH touched AS (SELECT created_at, reinterpretAsUInt64(id) AS id8 FROM bigbrotr.day_bodies
                 WHERE created_at >= {a} AND created_at <= {b}
                 UNION ALL
                 SELECT created_at, reinterpretAsUInt64(id) FROM bigbrotr.sightings
                 WHERE ins BETWEEN {d1} AND {d2} AND created_at >= {a} AND created_at <= {b}),
     hours AS (SELECT intDiv(created_at, 3600) AS hour FROM bigbrotr.day_bodies
               WHERE created_at >= {a} AND created_at <= {b}
               UNION ALL
               SELECT intDiv(created_at, 3600) FROM bigbrotr.sightings
               WHERE ins BETWEEN {d1} AND {d2} AND created_at >= {a} AND created_at <= {b})
SELECT kind, pubkey, created_at, id, ins FROM bigbrotr.events
WHERE created_at >= {a} AND created_at <= {b} AND ins < {d1}
  AND intDiv(created_at, 3600) IN (SELECT hour FROM hours)
  AND reinterpretAsUInt64(id) IN (SELECT id8 FROM touched);

INSERT INTO bigbrotr.day_pairs
WITH bitShiftLeft(toUInt64(ins), 48) + toUInt64(toUnixTimestamp64Milli(first_seen) + 140737488355328) AS seen
     -- day_of(x) and time_of(x): the two parts of such a number
SELECT p.created_at, p.id, p.canon, p.kind, a.pubkey, day_of(p.first), time_of(p.first),
       if(p.first_own = 0, NULL, time_of(p.first_own)), if(p.first_live = 0, NULL, time_of(p.first_live)),
       toUInt32(bitAnd(p.live, 4294967295)), day_of(p.first_live), p.la,
       has({removed_sg}, mon(p.created_at))
FROM (SELECT created_at, id,
             dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canon,
             any(kind) AS kind, min(seen) AS first,           -- each time on the first insert day that has such a row
             minIf(seen, src = 0) AS first_own,
             minIf(bitShiftLeft(toUInt128(seen), 32) + relay, method IN ('live', 'live_auth') AND src = 0) AS live,
             toUInt64(bitShiftRight(live, 32)) AS first_live,  -- with the address, the lowest id at an equal time
             minIf(ins, method IN ('live', 'req') AND src = 0) AS la          -- served with no AUTH: never neg, never *_auth
      FROM bigbrotr.sightings
      WHERE created_at >= {a} AND created_at <= {b} {keys} AND ins <= {d2}
        AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')   -- pseudo relays
      GROUP BY created_at, id, canon) AS p
LEFT ANY JOIN (SELECT created_at, id, pubkey FROM bigbrotr.day_bodies
               WHERE created_at >= {a} AND created_at <= {b}) AS a
       ON a.created_at = p.created_at AND a.id = p.id
SETTINGS optimize_aggregation_in_order = 1, join_algorithm = 'full_sorting_merge';

-- re-added pairs of a removed month never move the relay counts of an event
INSERT INTO bigbrotr.day_events
WITH arraySort(arrayFilter(t -> t.3 <= x, lives)) AS lv
SELECT created_at, id, kind, x,
       toUInt32(arrayCount(m -> m < x, mis)), toUInt32(arrayCount(m -> m <= x, mis)),
       arrayMin(arrayFilter((f, m) -> m <= x, firsts, mis)),
       if(empty(lv), NULL, lv[1].1), if(empty(lv), 0, lv[1].2), pubkey,
       arrayMap(t -> t.2, arraySort(arrayFilter(t -> t.3 = x, lives))),
       if(empty(arraySort(t -> (t.3, t.1, t.4), lv) AS la), NULL, la[1].1), if(empty(la), 0, la[1].4)
FROM (SELECT created_at, id, any(kind) AS kind, any(pubkey) AS pubkey, groupArray(mi) AS mis, groupArray(p.fs) AS firsts,
             groupArrayIf((assumeNotNull(p.fl), relay, ll, fl_address), ll > 0) AS lives
      FROM bigbrotr.day_pairs AS p
      WHERE readded = 0 AND created_at >= {a} AND created_at <= {b} GROUP BY created_at, id)
ARRAY JOIN arrayDistinct(arrayFilter(m -> m BETWEEN {d1} AND {d2}, mis)) AS x
SETTINGS optimize_aggregation_in_order = 1;

-- New in d1..d2: the first body row of the key has ins = fi. Checked on the body store, never on sightings
INSERT INTO bigbrotr.day_new
SELECT e.kind, e.pubkey, e.created_at, e.id, e.content_len, e.level, e.tags, e.d, e.fi,
       if(de.x = 0, toDateTime64(toDate(e.fi) + 1, 3, 'UTC'), de.fs),
       has({removed_ev}, mon(e.created_at)), e.facets, e.receipt
FROM (SELECT kind, pubkey, created_at, id, any(content_len) AS content_len,      -- the file groups only the keys with two rows
             argMax(level, ver) AS level, argMax(tags, ver) AS tags, argMax(d, ver) AS d,
             argMax(facets, ver) AS facets, argMax(receipt, ver) AS receipt,                 -- of the row that FINAL keeps
             min(ins) AS fi
      FROM bigbrotr.day_bodies
      WHERE created_at >= {a} AND created_at <= {b}
      GROUP BY kind, pubkey, created_at, id
      HAVING fi >= {d1}) AS e                                 -- else stored on an earlier day: not new
LEFT JOIN (SELECT created_at, id, x, fs FROM bigbrotr.day_events
           WHERE created_at >= {a} AND created_at <= {b}) AS de
       ON de.created_at = e.created_at AND de.id = e.id AND de.x = e.fi
SETTINGS optimize_aggregation_in_order = 1, join_algorithm = 'full_sorting_merge';
```

The pass finds what is new in the body store, never in `sightings` ([#no-sighting](#no-sighting)). The file of the copy holds the expressions `{facets}` and `{content_facets}` of [#day-tags](#day-tags) as its text: a job file is one statement, and only a value is a parameter. The job sends it twice with the `Bool` parameter `{content}`: `true` for the content kinds, and `false` for every other kind, where the content facets are `[]` and the engine reads no `content` column (measured on 26.8.59.11: `system.query_log` names none for that send); so `content` is read for the content kinds only. Then one statement per slice fills `day_tags` from the `facets` of `day_new`. A rebuild of tables that read neither `facets` nor `day_tags` sends the copy once, for every kind, with `{with_facets}` false (the parameter `facets` of the file): it computes no facet and reads no `content`.

<a id="day-faults"></a>**The checks are counted by the pass.** Both invariants of a closed day ([data.md#write-chain](data.md#write-chain)) ask whether an event has a body and a sighting, and the pass has both at hand. `day_faults` gets the events of each slice that can break one: a sighting of the days with no row in `day_bodies`, and a body of the days with no sighting on them (an event that only an import holds has a sighting on its pseudo relay, and that one counts here). Most slices give no row. `day_faults_left` then asks the record about these events alone, by their keys: a body can have its first sighting on another day, and `prune_kept` names the ones that a prune left on purpose. The copy can hold a body that a prune took since, so the counts are stored only when no prune action began since the start of the run; else the next run counts the days again (test `checks::a_prune_inside_the_pass_is_no_fault`). Tests `checks::found_by_the_pass`, `doctor::stored_invariants`.

Run on a fixture (ClickHouse 26.8.59.11; 60,000 events, 83,741 sighting rows, 11,990 of them imported with an earlier time on a later insert day, 5 insert days, 2 slices): as the day job and as a rebuild the statements gave equal rows for `kind_day`, `relay_day`, `author_kind`, `author_relay`, `replication`, the times of `day_events`, the arrivals of `day_new`, the first and last times of `relay_span` and the pairs that `relay_lag` reads; `kind_day`, `relay_day` and the first time of `relay_span` equalled the direct answers (measured). That is why each time column of a pair is taken on the first insert day that has such a row, and not over every row up to `d2`: with `min(first_seen)` over the rows up to `d2`, a rebuild saw a row that came after the first row of the pair, and 772 of 25,040 `day_events` rows differed from the day job (measured on the first fixture of the study, with 69,130 sighting rows).

<a id="in-place"></a>**Rows go in place whole.** Each step first makes `<table>_next` new (`DROP TABLE IF EXISTS <table>_next`, then `CREATE TABLE <table>_next AS <table>`, with the drop settings of [data.md#drop-limits](data.md#drop-limits)), so it has the columns of the table as the last migration left them, then writes its rows there, puts them on the disk ([#settle](#settle)), then puts them in place with one statement:

| Step of | Statement | A reader sees |
|---|---|---|
| an insert day | `ALTER TABLE <table> ATTACH PARTITION ALL FROM <table>_next`: the rows are added | the table without the day or with the whole day |
| a month of a monthly table | `ALTER TABLE <table> REPLACE PARTITION M FROM <table>_next` ([#month-replace](#month-replace)) | the old month or the new month |
| a whole table (`relay_declared`, a rebuild) | `EXCHANGE TABLES <table>_whole AND <table>`, after `ALTER TABLE <table>_whole ATTACH PARTITION ALL FROM <table>_next` ([#settle](#settle)) | the old table or the new table |

A failure before that statement leaves the table as it was, and the step runs again from the drop. A `<table>_next` kept from before a migration would not match the table: an attach from it is refused (code 122, measured). An attach from an empty `<table>_next` changes nothing. `ALL` and not `tuple()`: the engine refuses that one on a table with a partition key, as `author_relay` (code 248, measured). Measured on ClickHouse 26.8.59.11: 3,000 reads during 300 partition replaces saw each time one whole version, and 3,000 reads during 300 attaches of a source of 3 parts never saw a part of it. So it is with two partitions, as `author_kind` and `author_relay` have them: 223 reads during 600 attaches of 3 parts in each saw no attach by half (26.8.73).

<a id="settle"></a>**The rows of a step are synced once.** A row of `<table>_next` is no result before it is in place: after a power loss the step runs again from the drop. So `<table>_next`, and each `<table>_slice` made as it, has the settings of the table but `fsync_after_insert = 0`, `fsync_part_directory = 0`, `min_rows_to_fsync_after_merge = 1` and `lock_acquire_timeout_for_background_operations = 86400`. When all rows are there, and before the mark of a sum table ([#sum-once](#sum-once)), the step sends `OPTIMIZE TABLE <table>_next FINAL`: one merge of each partition, which syncs every file of the one part that it leaves. Only a removal of an author can write into `<table>_next` after it: the numbers that others gave that author stay ([data.md#stays-removed](data.md#stays-removed)), and with them the step sends the merge again. It writes a partition of one part again too, so no part goes in place that was not synced; with the default of the third setting ClickHouse syncs no merge, and with that of the last one `FINAL` waits 120 s for a merge that already runs, then fails with code 388. An attach and a replace take that part alone. An exchange would take the parts too that the merge replaced and that ClickHouse keeps for 8 min: a power loss breaks them, and a start would take that for lost rows and queue a rebuild ([data.md#unclean-stop](data.md#unclean-stop)). So the part goes into `<table>_whole`, a new copy of the table, and that one takes its place, with the settings of the table. ClickHouse syncs no exchange, so a change of a setting to the value that it has follows it, before the state says `ok`: ClickHouse syncs the definition that this writes, and the exchange goes to the disk with it ([code.md#power-cut](code.md#power-cut), forms `exchange` and `exchange-bare`); a `<table>_whole` that a stopped run left goes when the next step of the table begins. An exchange syncs nothing itself: the synced insert into `derived_state`, before the commit in PostgreSQL ([#checkpoint](#checkpoint)), puts its rename on the disk (132 cuts after an exchange, ext4 and xfs). The working tables of a pass have no sync at all: no checkpoint rests on them ([#working-new](#working-new)). Measured on ClickHouse 26.8 with 20 inserts of 5,000 rows: 260 syncs of a file, 60 of a directory and 6.0 s with synced inserts; none in the inserts, and 0.4 s for the merge, in this form. Tests `the_rows_of_a_step_are_synced_once`, `the_counts_of_others_are_synced_too`, `place_is_one_statement`.

<a id="parts"></a>**A step in slices.** `delay_first` and `relay_lag` join two working tables, and that join of a whole day does not fit one statement, no more than the authors of every cited event of a day do (`cited_day`). And a statement that groups by the author holds a row for each author of its events, so its memory grows with the day: `author_day`, `author_kind`, `author_relay`, `author_counts` and `current`. The spill does not hold it: each spilled part has a buffer in the merge (on staging `current` failed at 1.30 GiB after 167 spills). So the file of each of these runs once per slice of the pass, cut as [#slice-cut](#slice-cut) says; that of `zap_month` and of `zap_signer_month`, whose rows are few beside those that a slice counts, runs once for all of them, and is cut in the same way. Two slices can have rows of one key. The engines of `author_day`, `author_kind` and `current` make the right one of the two, so their slices go into `<table>_next`; that of any other table would keep one of the two. So the slices go into `<table>_part`, a plain `MergeTree` that no migration holds and that each run makes new as it makes `<table>_next`; then `<table>_sum.sql` writes `<table>_next` from it, and `<table>_part` is dropped. That statement reads the part in the order of its key and holds none, and the sums of `author_relay` and `author_counts` bound its blocks (1 MB, and 8 MiB for a part of the table): with those of the engine 1.6 M rows of `author_counts` took 432 MiB, with these 64 (measured, 2 threads). The parts that a merge of it replaced go at once (`old_parts_lifetime = 0`). `author_dist` has such a table for its lists ([#lists-once](#lists-once)). A rebuild does the same over all of its months ([#rebuild](#rebuild), step 4). <a id="range-slices"></a>`arrival_spread` and `relay_removal_month` read the record itself and no working table. Their slices count the rows that the step starts from, so a day of few rows is one statement and a cut halves what the statement holds: for `arrival_spread` the sightings with an insert day 8 to 7 days before the pass, for `relay_removal_month` the `transitions` of its days (test `range::cut_by_the_day`). Their rows go the same way. The horizons and the audits of `relay_removal_month` are windows, which no id cuts: a second statement, `relay_removal_month_windows.sql`, adds them once.

<a id="working-new"></a>**A working table is made new, never truncated.** A statement whose client is gone runs on in the engine, and `TRUNCATE` does not stop it: its later blocks land in the truncated table, and the next run counts them with its own rows. Measured on ClickHouse 26.8.59.11: a fill of 400 rows whose client was killed after 40 rows, then `TRUNCATE`, wrote the other 360 rows into the table; into a table made new it wrote none. So a run makes each working table new before its first fill, as a `<table>_next`: it makes `<table>_next` new, then `EXCHANGE TABLES <table>_next AND <table>`, then `DROP TABLE <table>_next`, with the drop settings of [data.md#drop-limits](data.md#drop-limits). The late blocks follow the old table, which is dropped, and the schema file stays the one place of the columns. The day job does it at the start of each pass, a rebuild before each month, a monthly run at its start: `day_bodies`, `day_pairs`, `day_events`, `day_new`, `day_tags`, `day_faults`, `list_versions`, `month_bodies`, `month_events`, `author_month_work`, `holder_groups` and `absence_pairs`; the ranking at the start and the end of a run: `rank_seeds`, `rank_targets`, `rank_follows`, `rank_nodes` and `rank_scores` ([#rank-steps](#rank-steps)).

<a id="working-merges"></a>**A working table of the day is not merged while it has few parts.** Its rows live for one pass and each step reads them once, so a merge only writes them a second time, and takes the disk from live. Measured on ClickHouse 26.8.73 with a disk of 8 MB/s read and 1.5 MB/s written, a pass over a day of 2 M events with the checks alone, so the copy of the bodies and `day_faults`: the engine merged the copy twice, as `day_bodies_slice` and as `day_bodies`, 217 MB in 155 s. Beside that pass the lag of live was 20.4 s at the 95th percentile with these merges, and 10.6 to 12.2 s in six runs without them. So the six tables of the pass, and each `<table>_slice` and `<table>_next` made as one of them, have `min_parts_to_merge_at_once = 50` (start value). The pass of a small day merges nothing: one of 2 M events had 28 active parts at most. That of a large one, or a month of a rebuild, merges 50 parts or more at a time. That is long before the 1,000 at which the engine slows an insert, and mostly below the 150 parts of one partition up to which the governor is calm; above 300 it holds history back ([flow.md#governor](flow.md#governor)). Most active parts at a time, without and with the setting: 96 and 134 with 1,500 parts on the slow disk and a pool of 4, 59 and 171 with 400 parts in 3 s and a pool of 16. Test `day::few_parts_are_not_merged`.

Measured, median of 14 normal days, without slices: day pass 20.9 s (18.5–22.9), reading 3.23 G `sightings` rows; bodies 24.5 s (15.6–43.9), reading the `events` rows of 10.5 M new ids. All table steps of both sets together add 8.9 s (7.22 first set + 1.65 second set). Total 54.3 s per day for every table (measured, sum of step medians). The working tables hold 68 MB (measured on the first design; in this definition `day_new` alone held 1.07 GiB for one test corpus day, 301 MiB of it ids, and 1.24 GiB with `facets`: measured, own engine). The relay map adds nothing measurable to the pass: the densest month through the map, 4.2–4.7 s against 3.6–4.8 s on merged rows (measured, [data.md#canonical](data.md#canonical)). The test corpus as imported has 23.08 address rows per event instead of 9.69, so a day that touches the test corpus months reads 2.4 times the rows (estimate). The pass in slices is not measured at size. One statement for a whole day does not fit a job: the fill of `day_new` for one test corpus day failed with code 241 at a limit of 1.83 GB after 3.6 M rows, and ran in 33.7 to 54.7 s with the limit lifted (measured, own engine, 7 threads).

Release: v0.3 (day closure, for the invariant checks); v0.4 (the statistics steps)

<a id="new"></a>
## What "new" means

| Unit | New on day *d* when | Source |
|---|---|---|
| Event | it has a body row with `ins = d`, and no body row of the same key with `ins < d` | `events` by `ins`, checked on the `events` key |
| (event, relay) pair | its first sighting row, over every address of the canonical relay, every method and every source, has `ins = d` (`mi = d`) | `day_pairs` |

Every `method` makes a pair, `neg` and `import` included: a NIP-77 set lists the ids a relay holds, and an imported sighting names a real address. Sightings on an import pseudo relay (network `import`) make no pair: they are not relay evidence ([data.md#import](data.md#import)).

`events.ins` is the first insert day of the id: a richer row of a stored id keeps the stored `ins` ([data.md#events](data.md#events)); the tables that need the richer rows are rebuilt ([A level raise](#level-raise)). The check on the `events` key catches a body that was written again after a missed dedupe.

Consequences:

- **A repeat is not new.** A copy from the same address on a later day has the same key, so `mi < d`: it adds nothing. A copy from a second address of the same canonical relay, or from an import, is not a new pair either.
- **A late sighting** of an old event, from a new relay: the event is not new, so event counts (`kind_day`, `author_kind`, `author_day`) do not change. The pair is new, so `relay_day`, `relay_kind_month`, `relay_span` and `author_relay` add one.
- **A changed relay count** moves the event in the replication histogram: −1 at `k_before`, +1 at `k_after` (signed deltas). The count "seen only here" is computed again by the monthly job for the month of the event ([#seen-only-here](#seen-only-here)).

Measured late-row test (r3): 300,000 sightings on insert day 20637 for events of month 2023-03 (200,000 on a new relay, 100,000 on relay 7, 50,000 of them already stored). `relay_day` grew by exactly 300,000; the repeated sightings were not counted; `relay_day`, `relay_kind_month`, `replication` and `delay_first` equal the direct query with 0 differences. The pass read one month in 0.67 s.

Release: v0.4

<a id="no-sighting"></a>
## Events without sightings

Invariant: every stored event has at least one sighting when provenance is `all` ([data.md#write-chain](data.md#write-chain)). It can break: a crash between the `events` and `sightings` steps, a provenance `off` period, a pruned provenance month, and in the test corpus 840,232 events (0.5%) that its crawler stored without a relay (measured). The first version of the job found new events only through `sightings` and missed all of them: `kind_day` differed in 38,655 rows and `author_kind` in 134,619 rows from a rebuild (measured).

So the job finds new events in `events` by `ins` and checks them on the `events` key (the `day_new` query above), never through `sightings`. An event without sightings counts in every event statistic and in no relay statistic. Its arrival for the future rule is the end of its insert day. An import gives such events one sighting on the pseudo relay of the source ([data.md#import](data.md#import)); the day pass leaves pseudo relays out, so they stay events without sightings here.

Release: v0.4

<a id="replay"></a>
## Replay safety

| Form | Tables | Why a re-run is safe |
|---|---|---|
| `ReplacingMergeTree` with `ins` in the key | `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `delay_first`, `relay_lag`, `author_relay`, `relay_removal_month`, `arrival_spread`, `id_checks`, `zap_month`, `zap_signer_month`, `author_counts`, `seen_day`, `facet_month`, `facet_day`, `cited_day`, `relay_first`, `restricted_served` | a re-run writes the same key with the same value |
| `ReplacingMergeTree` keyed by the day of the fact | `relay_reach`, `relay_census_day` | the day is closed when the census round in progress at its end has finished ([#reach-cut](#reach-cut)); a re-run writes the same row |
| Idempotent aggregates or sets | `relay_span`, `deletion`, `author_day`, `active_authors`, `zap_invoice` | `min`, `max` and a set of the same rows give the same result |
| `sum`, written once | `author_kind`, `current` | the mark below |
| Recomputed for the cells a day touches | `coverage_span`, `coverage_month` | the latest `as_of` replaces the cell |
| Rewritten in part | `list_span`, `write_relay_span` | a day writes the rows that it changed: of two rows of one key the newer one counts |
| The rows that stand, and what the day changes | `relay_declared` | a mark before the exchange, as below: a table that has it is counted whole ([#relay-declared](#relay-declared)) |
| Rebuilt as a whole | `relay_list_stats`, once a month `author_cohort` and `author_dist`, and per month `overlap`, `seen_only_here`, `replication_month`, `holder_month`, `author_volume_month`, `deletion_compliance`, `no_holder_left`, `selective_absence`, `selective_absence_author` | a full rewrite after its input changes; the latest `as_of` replaces the cell |
| Written once per closed day, never again | `headline_log`, `deletion_log` | record tables: one row per (`insert_day`, `name`, `start`), and one per insert day; a day that has its rows is not written again, and no rebuild touches them ([#headline-log](#headline-log), [#deletion-log](#deletion-log)) |
| One partition per run | `rank` (with its row in `rank_runs`) | a run that stops writes no partition; a new run takes a new number; the scores of a run at the same `as_of` are equal ([#rank](#rank)) |

<a id="sum-once"></a>**The two `sum` tables.** A second attach of one day would count its events twice, and the table cannot say whether it holds the day. So the step of `author_kind` or `current` for day *d* first fills `<table>_next`, on the go-ahead, and then takes three writes with no go-ahead between them: `state = 'failed'` in the `derived` row; the attach ([#in-place](#in-place)); `done_ins = d` with `state = 'ok'` in one transaction. So a pause of the governor never falls between the mark and the checkpoint, and a step that fails while it fills `<table>_next` leaves no mark and runs again. Only a failure after the mark, or a process that dies before the checkpoint, leaves `failed`. The job never runs a step of a `failed` sum table: `maintain` rebuilds it ([#rebuild](#rebuild)), and the day job goes on from the D of that rebuild. The cost of that rebuild in slices is not measured. `author_kind` reads `events` only: 17.8 s on the test corpus as one pass of the first design (measured). `current` also reads `sightings`, for the arrival of its future rule: 70.1 s as one pass (measured), and in slices the class of the `relay_day` rebuild (389 s as one pass, measured; 6.5 h at 10 G events, estimate).

Measured replay tests:

| Test | Result |
|---|---|
| r1: the job of insert day 20623 run a second time | `relay_day`, `replication`, `author_relay` equal to a rebuild; `kind_day` and `author_kind` unchanged (sum of `n` = 166,585,477; measured with an insert token on `author_kind`, where the checkpoint now skips the second run) |
| r2: bucket 03 inserted a second time as insert day 20636 (101.5 M sightings, 10.47 M events) | the job finds 0 new pairs and 0 new events; all fingerprints unchanged; pass 21.7 + 3.6 s |
| r3: 300,000 late sightings in an old month | exact counts ([#new](#new)) |

Replay tests of the harden phase (not run yet), each against a rebuild:

| Test | Case |
|---|---|
| r4 | events stored with provenance `off`, then provenance `all`, then a copy of each arrives: no event counted twice |
| r5 | `prune --provenance` of a month, then a copy of its events arrives: no event counted twice |
| r6 | a crash between the `events` and `sightings` steps, then the replay of the epoch: counts equal a rebuild |
| r7 | an export of another installation imported: no local `first_seen` changes, `delay_first`, `relay_lag` and the times of `relay_span` unchanged, pairs counted once |
| r8 | `prune --before` of a month, then an old event of that month arrives again: `kind_day.readded` and `relay_day.readded` add one; `n`, `author_kind` and `replication` do not change |

A plain `count()` on the record after r2 was wrong: 1,723,310,453 sightings and 177,893,010 events instead of 1,621,771,175 and 167,425,709 (measured). Only the job and the exact forms gave the right numbers.

Release: v0.4

<a id="checkpoint"></a>
## Checkpoint

Each table has a row in the PostgreSQL table `derived` (`tbl`, `done_ins`, `epoch`, `canon`, `canon_removed`, `kept_months`, `moved_months`, `rolled`, `state`) ([data.md#postgresql](data.md#postgresql)). After each step the job writes the new values first to ClickHouse, then commits them to PostgreSQL, which is the authority. The rows of a step are on the disk before they go in place ([#settle](#settle)), and `derived_state` syncs the files and the rename of each part on insert ([data.md#engines](data.md#engines)), so after a power loss a committed `done_ins` never points past rows that were lost. `epoch` counts the rebuilds of the table. The run of a whole table of the month end reads it, to see that no table that it reads was rebuilt between two of its chunks ([#monthly-whole](#monthly-whole)).

```sql
CREATE TABLE bigbrotr.derived_state (
  tbl      LowCardinality(String),
  done_ins UInt16,
  epoch    UInt32,
  canon    UInt32,                         -- relay map version the table was built with
  canon_removed Nullable(UInt32),          -- oldest map version of the rows that a rebuild kept for removed months; NULL: none
  kept_months Array(UInt32),               -- months (YYYYMM) a monthly job keeps because their source was removed (#month-kept)
  moved_months Array(UInt32),              -- months (YYYYMM) of a monthly table that still count by an older map than canon (#moved)
  state    Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3),
  updated  DateTime64(3)
) ENGINE = ReplacingMergeTree(updated) ORDER BY tbl
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

The delay of a derived table (q-63) is today minus `done_ins`. Each surface shows it; a stopped table is stale, never empty.

Release: v0.3 (locators), v0.4 (statistics)

<a id="rebuild"></a>
## Rebuilds

A rebuild writes one table again from the record. It runs the day pass and the step file of the table, the files of the day job, for the insert days 0 to D, one `created_at` month at a time and each month in slices ([#slices](#slices), K rows of the month). So one month never asks for more memory than one slice. It fills only the working tables that the step file reads, which the head of the file names: `day_new` without its `arrival` for `kind_day`, `author_kind`, `author_day`, `deletion` and `facet_month`, which then read `events` only; `day_pairs` and that `day_new` for `seen_day`; all three for `current`, whose future rule reads `arrival`, and for `delay_first`; `day_pairs`, and `day_events` for `replication` and `relay_lag`, for the relay tables; the `facets` of `day_new` and `day_tags` for the tables of the facets (v0.8, [#day-tags](#day-tags)), and those `facets` alone for `author_counts` (v0.10); the `receipt` of `day_new` for the zap tables (v0.10). When every table of a fill reads some kinds alone, the copy of the bodies takes these kinds and no other: `deletion`, `cited_day` and the zap tables. When several tables are due at once (`prune --import`), `maintain` rebuilds them in one run: steps 1 to 7 for each table, one fill of the working tables per month.

Rebuild of one table:

1. In PostgreSQL: `state = 'rebuilding'`, `epoch = epoch + 1`. Reads keep reading the current table, its last good state, and say "rebuilding since T" with the day of that state: the documents answer `200` with `rebuilding` on every surface ([api.md#res-stats](api.md#res-stats)).
2. `DROP TABLE IF EXISTS <table>_next`, then create it as the table ([#in-place](#in-place)).
3. D = the last closed insert day at the start; the relay map is the loaded one.
4. For each `created_at` month of the record that still has record rows and that step 5 does not copy: fill the working tables with the slices of the month, with no key filter and `ins ≤ D`, then run the step file of the table with `d1 = 0`, `d2 = D` into `<table>_next`. A month that step 5 copies holds what the table saw up to the last insert day of the copy, so only the insert days after it are read for that table, with the key filter: they add its re-added counts. `relay_removal_month` has also the months with no stored event in which an audit had its window or found a horizon, or an event gone or back, as its day step counts them; of a removed month, whose sessions stay when it goes, only the days after its copy, so an audit of the day of the removal counts as in the day job (tests `rebuild::equals_day_job`, `rebuild::every_table_keeps_a_removed_month`, `rebuild::an_audit_of_the_day_of_a_removal_stays`). The tables keyed by the first `ins` of a key get that `ins`, rolled up as [#roll-up](#roll-up) does for the insert days up to `rolled`. `author_relay` and `author_counts` have no `created_at` in their key, so two months can write one key: their months go into `<table>_part` ([#parts](#parts); `CREATE TABLE <table>_part AS <table> ENGINE = MergeTree ORDER BY` the key of the table), and one statement sums it by the key into `<table>_next`. The months of `delay_first` and `relay_lag` go into their `<table>_part` too, because each month is in slices and a burst of `delay_first` can have events of two months. `arrival_spread` and `relay_removal_month` read the record itself for the month, with no working table, into their `<table>_part` too ([#parts](#parts)); the months of `relay_removal_month` run when `current` and `deletion` are in place, because the causes read both whole, and those of `zap_month` and `zap_signer_month` when `zap_invoice` is ([#zap-month](#zap-month)): one more walk of the months for the tables that wait.
5. For tables keyed by `created_at` day or month: put into `<table>_next` the rows of the months removed as a whole, from the newest copy in `prune_stats` ([data.md#prune-stats](data.md#prune-stats)), never from the table itself: `prune_log.what` = `months` or `keep` for every such table, and also `provenance` for the tables that read `sightings`; `id_checks` has the `asked_at` months that `samples` lost ([#id-checks](#id-checks)), an invoice of `zap_invoice` the month of the receipt that counts, and a row of `write_relay_span` the month of its list ([#write-relay-span](#write-relay-span)). Those rows hold the re-added counts of the month too (`readded`), and a row of an author whom `prune --author` removed after the copy stays out. So a rebuild never erases what the statistics observed (rule 10); only `bigbrotr rebuild <table> --drop-removed` skips this step, for the months of the plan that a person confirmed: another removed month is copied ([cli.md#rebuild](cli.md#rebuild)). `active_authors` and `author_cohort` have a month and are made from `author_day`, so they copy nothing and lose a month when they are counted again after `author_day` lost it: the plan of `author_day` names them; what came again after the removal still counts in `readded` alone, as the day job counts it. The rebuild reads `prune_log` again after the last month: when a prune began meanwhile, it starts again from step 2, because the rows of a month can be gone before they were read. Nothing else is copied: the months of a partial `prune` are computed again, and a removed import is in no row (rule 10). A month that is still in the record is computed from the record as it is, and one table reads other months for it: `delay_first`, whose burst can lie in two months. So after a removal its rows of the other months can change in a rebuild ([#delay-first](#delay-first)). The copied rows keep the relay map of the build that wrote them: `canon_removed` = the oldest map version among the copied rows, which the copies name. It is NULL when step 5 copies no row, and never 0 for that: 0 is the map before the first alias decision ([data.md#canonical](data.md#canonical)). The cut names it apart from `canon` ([#reads](#reads)). The entity tables (`relay_span`, `author_kind`, `author_relay`, `current`, `deletion`) and `cited_day` have no month in their key: every rebuild computes them from the record as it is, so after `prune` or `keep` they cover only the months still in the record; `author_dist` reads two of them and covers the same months; the comments of their `bb.*` views say so, the rebuild report names the removed months they no longer count, and `config check` prints this limit when `keep` is set ([config.md#keep](config.md#keep)). A removed month leaves four more tables at the next rebuild: `author_counts`, which has no month in its key either; `relay_declared`, which counts the pairs of `author_relay`; `coverage_span`, whose spans hold no removed month; and `list_span`, whose replaced versions of that month are gone ([#lists-of-removed](#lists-of-removed)). Test `rebuild::every_table_keeps_a_removed_month`, which wants each table either here, in the list of those that keep the month, or in the list of those that a prune does not touch.
6. The merge of `<table>_next` that puts its rows on the disk ([#settle](#settle)), then the exchange ([#in-place](#in-place)), then drop the old table, `<table>_next` and `<table>_part`. The drop and every `TRUNCATE` of a rebuild carry the drop settings of [data.md#drop-limits](data.md#drop-limits): `tags` passes the engine's 50 GB limit after about three full-density months (16.6 GB a month, measured, #523).
7. `done_ins = D`, `canon` = the loaded map version (of a table made from other tables: the oldest `canon` of those with a relay column, when it is older, so the table stays due until they are rebuilt), `canon_removed` as in step 5, `state = 'ok'`. The daily job continues at D + 1.

<a id="lost-rows"></a>**A table that lost rows waits for its rebuild.** Two events take rows of a table with no rebuild at work, and each writes `state = 'rebuilding'` in the transaction that queues the job. After a restore the table is empty, as no backup holds one: its row has `done_ins = 0` too, no `canon_removed` and no `kept_months`, so it reads as a table whose first rebuild did not end, never as one with the numbers of the day of the backup, and no other table is made from it. After a broken part the other rows are there: `done_ins` stays, and reads keep the table and say "rebuilding since T". The rebuild brings the removed months back in both cases, because it takes them from the record (step 5). In both cases, until the rebuild ends, the day job writes no day into the table, no headline of it goes into `headline_log`, and no whole table of the month end and no run of the ranking is made from it. Tests: `maintain::jobs::tests::statistics_after_a_restore`, `repair::broken_statistics_part`.

A rebuild takes two job locks before step 1: the lock of the table, `rebuild:<table>`, and then `day_pass` ([#day-job](#day-job)). `bigbrotr rebuild` exits with an error when another process holds `rebuild:<table>`, and waits for `day_pass` while the day job of `maintain` holds it, with one line that says so. While a rebuild holds `day_pass`, it counts the closed days itself: before each month, and before each table that is not filled by months, it writes the relay health of the days that have ended and runs one pass of the day job for the invariant checks and the tables that it neither writes nor reads (a source that got a day between two months would give its rows to one of them only). A headline needs its tables at its day ([#headline-log](#headline-log)), so when one of a day waits for a table of the rebuild, no table goes past that day: the second day that closes during such a rebuild waits for its end. A step that fails there ends no rebuild; the next run of the day job tries it again (test `rebuild::a_day_closes_during_a_rebuild`). The rebuild takes the lock `day_job` for these days, so it counts none beside a removal ([data.md#prune-stats](data.md#prune-stats)), and a day that meets the history guard ends there: each table keeps its state and its last day (test `rebuild::a_day_that_meets_the_history_guard_fails_no_table`). A rebuild asks the go-ahead before each month. A rebuild that stops is started again from step 1 for each table that had not ended: a table in state `rebuilding` whose lock `rebuild:<table>` is free is due, and so is one whose `job` row is still `running`, which ends in the statement of step 7 that makes its table `ok`, and not with the run. The marks of a [level raise](#level-raise) end right before that statement. So a table that ended is made again only with a table of its step that had not: the three zap tables are one step, and so are `selective_absence` and `selective_absence_author` (tests `rebuild::a_killed_rebuild_goes_on`, `rebuild::a_table_ends_with_its_row`, `rebuild::a_raise_ends_with_its_table`). A table whose statement fails keeps its rows and that state, a table of the same run that reads it does not run, and the others go on. `overlap`, `seen_only_here`, `replication_month`, `holder_month`, `author_volume_month` and the month tables of v0.8 (`deletion_compliance`, `no_holder_left`, `selective_absence`, `selective_absence_author`) are rebuilt by running the monthly job for every month, all of them that are due together, one month at a time ([#month-events](#month-events)); `list_span`, `write_relay_span`, `relay_declared`, `relay_list_stats`, `author_cohort` and `author_dist` by their own step; `active_authors` by its own step over every period of `author_day`, as `author_cohort` over every month of it (both with `--drop-removed` without the days of the removed months, [#author-cohort](#author-cohort)); a table that is made from other tables is made after those of the same run, and its `done_ins` is their lowest (`relay_lag` is filled month by month and reads `write_relay_span`, so a run with both makes `write_relay_span` before the months: it needs the record alone); `relay_census_day` by its day step for every day, as `relay_reach`; `coverage_span` and `coverage_month` by their step from no row, over the sessions of the insert days up to D ([#coverage-step](#coverage-step)); `relay_reach` by its day step for every day, from `relay_state_log` and `checks`. `rank` is not rebuilt: the next daily run writes it; `rank_runs`, `headline_log` and `deletion_log` are never rebuilt ([#rank](#rank), [#headline-log](#headline-log), [#deletion-log](#deletion-log)).

**Locators** (`id_index`, `tags`, `by_time`, `by_author`, `by_arrival`) take steps 1, 3 and 7 directly on the table (after a `TRUNCATE`), and for step 4 one `INSERT ... SELECT` per `created_at` month that reads every row of `events` in the month, with no `ins` limit, because the chain keeps writing the locators during the rebuild (a duplicate row merges away), and one for each half of the ids of a month or of a marked day that does not fit (test `repair::a_day_of_tags_that_does_not_fit_is_cut`); from v0.5 the read for `tags`, and that of a marked day ([data.md#locators](data.md#locators)), has `FINAL`, so a tag that a lowered row left out does not come back ([data.md#marked-gone](data.md#marked-gone); tests `rebuild::tags_reads_winner`, `repair::marked_day_of_tags_reads_the_winner`); their `derived` row is used only for `state`, and that of `by_arrival` also for the last insert day that it no longer holds, which its rebuild leaves out ([data.md#arrival-window](data.md#arrival-window)). Step 1 also deletes the marked days of the locator, in the transaction that writes `'rebuilding'` ([data.md#locators](data.md#locators)). While `state` is `'rebuilding'` or `'failed'`, a miss in the locator answers "index incomplete", as with an open mark ([data.md#locators](data.md#locators)); a rebuild that stops leaves `'rebuilding'`, a restore writes it, as no backup holds a locator ([deploy.md#restore](deploy.md#restore)), and so does a broken part of the locator ([data.md#unclean-stop](data.md#unclean-stop)). The epoch of a row of `by_arrival`, and the open epochs that its rebuild waits for: [data.md#locators](data.md#locators). Maintain rebuilds such a locator with no command ([code.md#maintain-jobs](code.md#maintain-jobs)).

Why per month and in key order: all sightings of an event share its `created_at`, so a month is exact on its own, and a one-pass rebuild of `relay_day` or `author_relay` needed 34 to 40 GB of memory on the test corpus (measured). The pairs of a month of 29.6 M rows, grouped in the order of the `sightings` key, took 64 MiB; with a hash they passed 1.86 GiB (measured, 4 threads).

When a table is rebuilt:

| Trigger | Tables |
|---|---|
| a migration adds or changes the table | that table |
| a relay map reload ([data.md#canonical](data.md#canonical)) | what the changed addresses touch, in `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `author_relay`, `relay_lag`, `relay_first`, `restricted_served`, `arrival_spread` and `seen_day` (its `events_on_relays`); the touched months of `overlap`, `seen_only_here`, `replication_month`, `holder_month`, `deletion_compliance`, `no_holder_left`, `selective_absence` and `selective_absence_author`; whole, when they are touched: `coverage_span`, `coverage_month`, `id_checks`, `relay_removal_month`, `relay_census_day`, `relay_declared`, `relay_list_stats` and `author_dist` (its `seen_on_relays`) ([#moved](#moved)) |
| a `refetch` of kind 5 or 62 that ended ([A level raise](#level-raise), rule 5) | `deletion` |
| a `refetch` of kind 3, 10000 or 10002 that ended (rule 5 too), and a prune action but `--author` that took events or sightings of these kinds, or lowered marked events to `meta` ([#changed-authors](#changed-authors)) | `list_span`, `write_relay_span`; not `write_relay_span` after `prune --before` or a round of `keep`, for it keeps the lists of a removed month |
| a level raise from `meta` ([A level raise](#level-raise)) | `deletion`, `author_counts`, `cited_day`, `zap_invoice`, `zap_month`, `zap_signer_month`, `facet_month`, `facet_day` |
| a raise of a kind from `lean` to `full` ([A level raise](#level-raise)) | `facet_month` |
| a release that moves a kind to another family or NIP of the kind registry ([data.md#kind-registry](data.md#kind-registry)) | `author_volume_month`, for the months with events of that kind |
| a restore, which leaves each of them empty ([#lost-rows](#lost-rows)) | every table but `rank_runs`, `headline_log` and `deletion_log`, which the backup brings back, and `rank` and `rank_edges`, which the next run fills ([#rank](#rank)) |
| `prune --import N` ([data.md#prune](data.md#prune)) | every table but `rank`, `rank_edges`, `rank_runs`, `headline_log` and `deletion_log` |
| `prune --author` of an author who signed a stored zap receipt: another receipt can count in its place ([data.md#stays-removed](data.md#stays-removed)) | `zap_invoice`, `zap_month`, `zap_signer_month` |
| a broken part of the table set aside by the engine ([data.md#unclean-stop](data.md#unclean-stop)) | that table, which waits from then on ([#lost-rows](#lost-rows)); for a working table nothing: each pass makes it new |
| a rebuild that stopped | that table |
| a step of a `sum` table that did not end ([#sum-once](#sum-once)) | `author_kind`, `current` |
| the user asks: `bigbrotr rebuild <table>` ([cli.md#rebuild](cli.md#rebuild)) | that table; with `--drop-removed` it is the one way to remove pruned rows from the statistics |

No other prune form and no `keep` round is a trigger ([#rules](#rules)). At 10 G events (60 times the test corpus) a rebuild of `relay_day` takes about 60 × 389 s = 6.5 h, and of all relay tables, each month read once for all of them, about 10 h (estimate, linear, from the one-pass times). Open: the sliced form and the month-by-month times at 10 G events are not measured; the full-density run of [../EXIT.md#v1.0](../EXIT.md#v1.0) measures one month.

<a id="moved"></a>
### After another relay map

An alias moves the counts of the events of its address and of no other one. So `maintain` counts again what the changed addresses touch, and builds a table again whole only where the events of these addresses do not say all of the change. `map_part` gets the addresses that count as another relay in the loaded version than in the version of the table (`canon`), and one statement counts what the record has of them: sightings, authors with a relay list that names one, history sessions, samples, what audits found, and the requests to vanish that name one. Then, for the tables of one `canon` and one `done_ins` together:

| Tables | What `maintain` does |
|---|---|
| a table that none of these rows can move (for `relay_day` no sighting, for `coverage_span` no session, for `id_checks` no sample) | writes the loaded version as its `canon`; its rows and its `epoch` stay |
| the sums over events: `relay_day`, `relay_kind_month`, `seen_day`, `replication`, `author_relay`, `arrival_spread`, `relay_lag`, `relay_first`, `restricted_served` | *rows* − *rows of the moved events by the map before* + *rows of the moved events by the loaded map*, in `<table>_next`, which an exchange puts in place |
| `relay_span` | takes in the times of the moved events by the loaded map; a relay whose first or last time was that of a moved event, and is that of none by the loaded map, is read again from the addresses that it has now |
| the monthly tables | marks the months with a sighting of a changed address, and every month when one has what the table reads of a relay beside its sightings: a list that names it (`seen_only_here`), an audit or a request to vanish (`replication_month`), these and a session (`deletion_compliance`, `no_holder_left`), all of them (the two tables of the absences); each one runs again at once when these sightings are 1% of its pairs, else 30 days after its last run (start values, as [#monthly-hold](#monthly-hold)). The table has the loaded version as its `canon` from then on, and names the marked months in `moved_months` until each one ran, so an answer names those that it has ([api.md#cut](api.md#cut)) |
| the others | the rebuild of above: they read the sessions, the samples, the audits, the registry or other tables, never the events |

**The moved events** are those with a sighting on a changed address and, for `relay_lag` and `relay_first`, those of an author with a list that names one. These two count an event by the lists that were stored up to its insert day ([#relay-lag](#relay-lag)), so both counts read the lists that the table counted by. Their sightings and the columns of their bodies that count go once into `sightings_part` and `events_part`. The statements of the day job then run on these copies twice, each time from the insert day 0: with the dictionary `canon_was`, the map of the version `canon`, into `<table>_was`, and with `canon` into `<table>_now`. An event outside the two copies has the same relays by both maps, so it gives the same rows, and the difference is exact. The names of the two tables and of the dictionary are parameters of the files (`{sightings}`, `{events}`, `{canon}`), so the repair, the day job and a rebuild cannot differ in a count. One statement adds the three tables up: they have one key and are read side by side in its order, so its memory does not follow the table (24 M rows: 163 MiB with 2 threads, measured, 26.8.73).

**What it leaves to a rebuild.** A table goes to the rebuild of above when the moved events are more than a quarter of the events (start value: each is counted twice), when a statement does not fit the memory, and when `<table>_next` does not add up: a number under zero, or a row of an address that is an alias now, but for the removed months, whose rows stay by the map before (`canon_removed`). This last one happens after a `prune` of some events of a month, which the table still counts. `author_relay` and `relay_span` go there in any case once whole months were removed: their rows name no month, so they still have what the removed months gave them, by the map before, and no count says how much. In the first two cases `relay_lag` and `relay_first` go there first, and the others are counted without the events that only a list moves: the authors who list one address can have most of the events, when few are on it (test `moved::drawn_days`). These two go there also when `write_relay_span` was built again since their own rebuild, or waits for that: a list can have lost its relays then, or got some, and nothing says by which of the two an event was counted (tests `moved::a_list_that_lost_its_relays`, `moved::lists_that_wait_for_their_rebuild`).

Measured with one alias of a small relay on 6 M events, 18 M sightings and the lists of 200,000 authors (ClickHouse 26.8.73, 4 threads, a limit of 763 MiB, a loaded host): the repair of the ten sums reads 65 M rows in 2.9 s of the engine, 146 MiB; a rebuild of the ten 492 M rows in 83 s.

**What a repair makes for itself** goes at its end, also after an error. A run that was killed leaves it, up to a quarter of the record, to the next run of the day job, which drops it first. Both hold `day_pass`, and prove it before the first drop (test `moved::what_a_kill_left_goes`).

**No row by two maps.** The dictionary holds its own version beside the map (`version`, the same in each row), so a job reads which map its statements count by from the place that they read it from. The day job leaves out a table whose `canon` is not that version, and puts no row in place when the version changed while it counted, and neither does this repair, nor when a removal of whole months began while it counted; a rebuild whose map changed leaves the table `rebuilding`, and it is due again. The state is `rebuilding` between the exchange and the checkpoint of a repaired table: a run that stops there would take the moved events out twice, so the table is rebuilt (test `moved::a_repair_that_stops_after_an_exchange`).

`delay_first` counts by address, so no map moves it ([#delay-first](#delay-first)). Tests: `moved::equals_a_rebuild`, `moved::drawn_days`, `moved::a_list_that_came_later`, `moved::months_without_a_sighting`, `moved::a_parted_alias_after_a_removal`, `moved::a_removal_beside_the_repair`, `moved::an_undone_import_before_the_map`, `rebuild::kept_rows_name_their_relay_map`, `month::another_map_runs_its_months`, `relay_map_undo`.

Release: v0.3 (locators), v0.4 (statistics tables)

<a id="roll-up"></a>
## Roll-up

A table keyed by `(…, ins)` grows with the insert days times the cells each day touches, not with events: `replication` had 1.68 M rows after 16 wide days (measured), about 190 M after 1,800 insert days (estimate), and every read sums them all.

Once a month `maintain` rolls each per-period table up. It rolls only whole insert months that ended before today − 90 days: the rows with `ins` in such a month become one row per key and insert month, with `ins` = the last day of that month, and `rolled` in the table's `derived` row is the last day of the newest rolled month. It builds `<table>_next` with the rolled rows and the newer rows unchanged, swaps it in with `EXCHANGE TABLES` (drop settings of [data.md#drop-limits](data.md#drop-limits)), and holds the job lock of the table's day step and `rebuild:<table>` from the build to the swap, so no day is attached to the old table between the two.

Tables: `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `delay_first`, `relay_lag`, `author_relay`, `relay_removal_month`, `arrival_spread`, `id_checks`, `zap_month`, `zap_signer_month`, `author_counts` (its counts are summed and `first_ca` takes the minimum), `facet_month`, `relay_first`, `restricted_served`. `facet_day` keeps `keys` per insert day, `cited_day` is of the day alone and `seen_day` is small: none of them is rolled up.

What it keeps: a value "as of insert day T" stays exact for any T after `rolled`, so for any T in the last 90 days, and for the last day of every month up to `rolled` ([#reads](#reads)); a cut in the middle of a month would break this. A rebuild writes the same rolled rows ([#rebuild](#rebuild)).

No table has a row to roll before an installation is about 120 days old (90 days and a whole insert month). Until the roll-up runs, `rolled` is 0 and every insert day is exact. The 90-day cut is a start value.

Release: v1.0 (the harden phase)

<a id="level-raise"></a>
## A level raise

`events.ins` stays the first insert day of the id when a level is raised ([data.md#events](data.md#events)). So a richer row of an old event never enters `day_new`, and a daily step that reads `tags` from `day_new` never sees it. This section closes that gap.

A stored row becomes richer only by a new body row: an import of full events (v0.4) or `bigbrotr refetch --kinds <list> [--since …]` (v0.5), which asks the relays that hold each id of those kinds below the target level by `ids` and writes the richer row with the stored `ins` ([collect.md#levels](collect.md#levels)). A live or history copy of a stored id writes only its sighting; a live copy that the chain finds richer than the stored row also writes its body, with the stored `ins` ([data.md#events](data.md#events)). Before v0.5 a raise applies to new events and imports only, and `config check` says exactly that and prints no count of rows that will become richer ([config.md#config-check](config.md#config-check)).

A raise from `meta` to `lean` or `full` gives a row the tags that `meta` left out; `d` and `expiration` were there ([data.md#levels](data.md#levels)), so `current` does not change. A lowered row of a marked event never becomes richer ([data.md#marked-level](data.md#marked-level)). Byte counts use `content_len`, kept at every level. The facet `level` of `facet_month` counts the events of each kind per level ([#facet-month](#facet-month)), and from v0.8 two facets read `content` ([#day-tags](#day-tags)): so every raise of a kind marks `facet_month`. No other derived table changes by a raise from `lean` to `full`. A higher `content_max` is such a raise, of every kind that people do not read ([config.md#content-max](config.md#content-max)). What each table that reads tags does after a raise of kind K from `meta`:

| Table | Reads tags of | After a raise from `meta` |
|---|---|---|
| `deletion` | kinds 5 (`e` and `a` tags) and 62 (`relay` tags) | marked for rebuild when K is 5 or 62 |
| `list_span` | the `p` tags of kinds 3 and 10000, from `events` | marked for rebuild when K is 3 or 10000, raised from `meta` |
| `write_relay_span` | the `r` tags of kind 10002, from `events` | marked for rebuild when K is 10002, raised from `meta` |
| `author_counts` | kinds 1 (`e` tags), 7 and 1984 (`p` tags), from the `facets` of `day_new` | marked for rebuild when K is 1, 7 or 1984 |
| `cited_day` | kinds 1, 6, 7, 16, 1111 and 9735 (`e` and `q` tags), from the `facets` of `day_new` | marked for rebuild when K is one of them |
| `facet_month` | the level of every kind, from `day_new` (v0.4); the tags of every kind and the content of the content kinds, from `day_tags` (v0.8) | marked for rebuild for any K, raised from `meta` or from `lean` |
| `facet_day` | the tags of every kind, from `day_tags` (v0.8) | marked for rebuild for any K raised from `meta` |
| `zap_invoice`, `zap_month`, `zap_signer_month` | kind 9735 (`bolt11`, `p`, `e`, `P` and `description` tags), from the `receipt` of `day_new` (v0.10, [#zap-month](#zap-month)) | marked for rebuild when K is 9735 |
| `tags` (locator) | every kind | no mark: the chain writes the locator rows of every body row it writes, a richer row of a stored id included ([data.md#locators](data.md#locators)) |

A table added later that reads tags or content from `day_new` joins this table, in the issue that adds it.

The rule:

1. `maintain` compares the levels of each `config_log` row with the row before it ([data.md#small-record](data.md#small-record)), at the start of each run of the day job. A row that gives kind K the level `skip`, or whose levels cannot be read, is passed over: a raise from `meta` through `skip` is a raise. The `raised` of a mark is the time of its `config_log` row, so a raise with its mark is not marked again. For each kind K that is raised and each table that the table above marks for that raise (from `meta`: each table that reads K; from `lean` to `full`: `facet_month` alone), it writes a `level_raise` row (table, K) in state `waiting` ([data.md#postgresql](data.md#postgresql)).
2. The mark waits while a `refetch` of kind K waits or runs, also with richer rows in `late`, and until it ends ([collect.md#refetch](collect.md#refetch)). It waits no longer than that: a refetch that started after the raise makes the rebuild due at the next check once it has ended, and so does one cancelled before its start, after the raise. With no such refetch, it waits one day.
3. `maintain` then runs the rebuild of the table ([#rebuild](#rebuild)) and sets the mark to `done`. The rebuild covers the whole table: `deletion` holds several kinds per part, and a rebuild is cheaper than a delete mutation (`deletion` about 20 s on the test corpus in one pass, estimate; the sliced form is not measured).
4. A richer row of kind K written after that rebuild (an import, a later `refetch`, a live copy richer than its stored row) adds 1 to `late` of the mark, in the PostgreSQL transaction of its `batch` row. `maintain` runs the rebuild again when `late > 0` and the last rebuild of the table is at least 7 days old, then sets `late = 0`. `list_span` and `write_relay_span` need this with no raise too, because a day reads only the authors with a new version ([#changed-authors](#changed-authors)): for them the first richer row of a kind with no mark makes one, `done` since that moment.
5. The end of a `refetch` of kind 5 or 62 makes the rebuild of `deletion` due at the next check, with or without a mark: `deletion` is due while its last rebuild started before that end. The same holds for `list_span` with kinds 3 and 10000, for `write_relay_span` with kind 10002, for `author_counts` with kinds 1, 7 and 1984, for the zap tables with kind 9735, and for `cited_day` with the kinds that cite an event. So the marks of the events that a request at `meta` names are known again soon, also for a kind that an import or a prune left at `meta` and no `config_log` row raised ([data.md#import-meta-kinds](data.md#import-meta-kinds)).
6. While a mark is `waiting` or `rebuilding`, each surface that reads the table says "level raise of kind K: rebuild pending since T" next to the answer, as for a stale table.

`config check` names, for each raise, the tables that will be rebuilt ([config.md#config-check](config.md#config-check)), and no time: none is measured.

Release: v0.3 (the mark and the `config check` text), v0.4 (`deletion`, `facet_month`), v0.5 (the wait for `refetch`), v0.8 (`facet_day`, `cited_day`), v0.10 (`author_counts`, the zap tables)

<a id="monthly"></a>
## Monthly jobs

These tables need the whole set of relays of each event of a month, so one job builds them per month, not per day: `overlap` (every pair of relays of an event), `seen_only_here` (the events of exactly one relay, [#seen-only-here](#seen-only-here)), `replication_month` (relays per event counted after removals and over content groups, [#replication-month](#replication-month)) and `holder_month` (each event by a property of its set of relays, [#holder-month](#holder-month)). A fifth needs every event of each author of a month: `author_volume_month` ([#author-volume-month](#author-volume-month)), which reads the month in the order of the `events` key and not the working table below. The tables of [#v08](#v08) ask what became of each copy, and are made by the same job.

- It runs for month M on the first closed day after M ends: when `relay_day` holds an insert day after the last day of M. The `as_of` of a run is the last insert day that `relay_day` holds (its `done_ins`), so the run and the count of its pairs read the same days. The time before 2020 is one month (0) that has ended; the time from 2040 (1) has no end, so no run takes it.
- <a id="monthly-hold"></a>It runs again for M when both hold (start values): the last run of M is at least 30 days old; and `relay_day` shows that M got at least 1% more (event, relay) pairs since that run, those that came again after a removal (`readded`) included, or, for a table that counts the pairs after the removals (`replication_month`), `relay_removal_month` that the relays removed at least 1% of the month's pairs since then, all causes together. So a month runs again only for a change that can move its numbers, and at most 12 times a year, also while history fills it. Another relay map has a rule of its own ([#moved](#moved)). The job takes one due month at a time, the one with the oldest run of a table first and a month that failed last, and every table that is due for it. The last run of each month, its `as_of`, is in the checkpoint of the job row `monthly:<table>`, so a month that wrote no row is not run again for that. For `author_volume_month` the growth is 1% more events of M in `kind_day` ([#author-volume-rerun](#author-volume-rerun)): it reads no pair.
- `overlap` covers the 1,000 relays with the most events in M (from `relay_day`). For a relay outside them, a read of `overlap` runs the direct pair count of that one relay against all others for M (about 1 s for a large relay on the test corpus, measured), and the answer says which form answered ([#overlap](#overlap)). `seen_only_here` and `replication_month` cover every relay.
- <a id="month-events"></a>**One read of the month serves every table.** A run takes one month and every table that is due for it, so all of them have one `as_of`. It first copies the body rows of M once, in one streaming statement, into `month_bodies`, whose key is that of a slice, as the pass of a day does ([#one-copy](#one-copy)). From it and `sightings` it fills the working table `month_events`: one row per event of M with a sighting up to *d*, with all that a table asks of an event; an event with no body up to *d* has the zero key as its author, and the tables that ask for an author leave it out: its facts, whether a newer version, a request or its expiration covers it ([#removal-causes](#removal-causes)), of the write relays of its author at `created_at` ([#write-relay-span](#write-relay-span)) those with a copy of it, and an array of its copies, one per canonical relay seen holding it, each with the way it came, its first time, whether an audit of that relay asked for it, and the cause of a removal in force. The fill goes in slices `[{a}, {b}]` of `created_at`, each with at most K rows ([#slices](#slices)): the event with the facts joined to it is eight of them, and each of its copies two. So a slice has fewer events where each has more copies, and one of K stays under the half of the memory from which the engine writes to the disk (measured at 454 MiB: 243, 242 and 205 MB with 1, 5 and 20 copies for each event, and nothing written to the disk). A slice is exact, because all sightings of an event share its `created_at`. The slices go by the hours of the copies as well as of the bodies, so an event with no body is in one of them also when no body is near it (test `month::an_hour_with_no_body_is_counted`). <a id="smallest-slice"></a>The smallest one is an event ([#slice-cut](#slice-cut)). Of that event a statement holds its copies, which are no more than the relays that this installation reads; of the one list in force at its second the relays that this installation reads, and of the requests of its author those with a copy; and of `current` and `deletion` the rows of its own keys ([#removal-causes](#removal-causes)). So no stranger decides how much that is. A relay can drop many kinds, each by a horizon of its own in each audit, so no pair carries a list of horizons: it joins one range of kinds of its relay and one step of time there (`horizon_kinds` and `horizon_steps`, [data.md#views](data.md#views), "Helper views"), and a horizon that a later one covers has no step. The statements of `deletion_compliance` and `selective_absence` read the same views, the first with every horizon of the range, as it asks what was gone when a request came. Test: `horizons::relays_that_drop_kinds_fit` (200 relays that each drop 20 kinds, 30 audits in a month, at the memory of the smallest installation). Then each table is one statement over `month_events` with no `GROUP BY` per event, so its memory follows its result cells. Two tables join rows of other tables to the events and go slice by slice, `selective_absence` and `deletion_compliance`: a copy that stands in `month_events` holds less than one that is grouped, so it is one row of their K (measured); the second also reads the requests that it finds by their keys, which can lie in another month. Both tables are made new at the start of a run and at its end ([#working-new](#working-new)), under the job lock `month_events`. Test `month::one_read_for_all`. <a id="many-relays"></a>No statement over `month_events` holds a list of an event once for each of its relays: a lambda that reads a whole list (`x -> has(list, x)`), or `arrayJoin` beside the arrays of the event, copies the list for each element, so 8,192 events on 200 relays have 328 M elements at once, and a cut helps little, as one event has the square too. The relays of an event become rows with the clause `ARRAY JOIN`, which ends a block at `max_block_size`, and a look into a list is by the place of the element (test `overlap::events_on_many_relays_fit`).

  ```sql
  CREATE TABLE bigbrotr.month_bodies (     -- working table of the month: its body rows, one row for each row of events
    kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32), content_len UInt32,
    tags Array(Array(String)),             -- the d and expiration tags
    ver UInt32, ins UInt16
  ) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

  CREATE TABLE bigbrotr.month_events (     -- working table of the month: one row per event with a sighting up to d
    created_at UInt64, id FixedString(32), kind UInt16,
    pubkey FixedString(32),                -- 32 zero bytes: no body row
    size UInt32,                           -- bytes of the content
    d String,                              -- the d tag of an addressable event
    restricted UInt8,                      -- 1: a relay serves the kind only to a party
    superseded UInt8,                      -- 1: a version that is not the current one
    deleted UInt8,                         -- 1: its author asked to delete it, or it is a request to vanish
    vanished Array(UInt32),                -- the canonical relays that its author vanished from at or after it; 0: every relay
    expires UInt64,                        -- Unix seconds; 0: never
    list_known UInt8,                      -- 1: the relay list of the author at created_at is held with its tags
    write_relays Array(UInt32),            -- the canonical relays that this list names to write
    first DateTime64(3, 'UTC'),            -- its first sighting anywhere
    copies Array(Tuple(                    -- one per canonical relay seen holding it
      relay UInt32,
      given UInt8,                         -- 1: a copy came from there, by any source
      served UInt8,                        -- 1: to this installation
      audited UInt8,                       -- 1: an ok audit of the relay asked for it after its first sighting there
      since DateTime64(3, 'UTC'),          -- that sighting
      own Array(DateTime64(3, 'UTC')),     -- the first time of each method that gave it to this installation
      open UInt8,                          -- 1: an anonymous session got it there; else only an authenticated audit speaks of it
      removed Enum8('' = 0, 'retention' = 1, 'superseded' = 2, 'deleted' = 3, 'expired' = 4, 'unexplained' = 5)))  -- the cause of a removal in force
  ) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
  ```

- One run does `overlap` first and puts it in place for M ([#month-replace](#month-replace)). Then it does `replication_month`, which reads the content groups from the `overlap` rows of M ([#overlap](#overlap)): M waits for it only when `overlap` ran for M or is due too, because with no pair every relay would be a group of one. What a run reads beside the record (the stored set of `overlap`, the content groups) it reads once. The fill reads only the rows with `ins ≤ d`, where d is the `as_of` of the run ([#rules](#rules)).
- Each table keeps only its latest state per month (`as_of`), so a request with `as_of` gets `422 cut-not-kept` ([api.md#cut](api.md#cut)).
- <a id="monthly-whole"></a>**The whole tables of the month end.** `author_cohort` ([#author-cohort](#author-cohort)) and `author_dist` ([#author-dist](#author-dist)) need every month, or the whole record, of each author. The job computes each of them whole, in chunks, on the first closed day after a month ends, and puts it in place with one exchange ([#in-place](#in-place)); a run that stops starts again from its first chunk, and one that the disk has no room for waits ([#lists-once](#lists-once)). The day is the lowest `done_ins` of the tables that it reads, and it is the `as_of` of the run; the checkpoint of the job row `whole:<table>` has the last month that had ended then, so a new installation computes them on its first closed day, and none runs twice for one month. A run holds the locks `rebuild:<table>` and `day:<table>` of each table that it reads, so no day goes in between two chunks: the day job leaves those tables out until the run ends ([#day-job](#day-job)). It does not start while one of them is `failed` or `rebuilding`: that table can hold a part of a day. It reads their `epoch` before the first chunk and after the last one: when a rebuild began in between, the chunks can be of two states of a table, so nothing goes in place and the table stays due. Between two runs they are up to a month old, and their `as_of` says so. They take no part in the re-run rule above.

<a id="month-replace"></a>**How a run replaces month M.** Each monthly table is a `MergeTree` with `PARTITION BY month`: one partition per `created_at` month. A run writes the month whole into `<table>_next` and puts it in place in one step ([#in-place](#in-place)), so no row of an earlier run of M can stay:

1. Make `<table>_next` new ([#in-place](#in-place)). A run that stops is started again from this step.
2. One `INSERT … SELECT` from `month_events`, or for `deletion_compliance` one per slice, put into `<table>_next` whole ([#slice-cut](#slice-cut)), every row with `month = M` and `as_of` = the last closed insert day. Rows of one key from two slices stay apart, and the view sums them by the key ([#reads](#reads)): the slices are disjoint by `created_at` and `id`, so the sum is exact. One table is not summed: `selective_absence_author` counts distinct days and keeps a cell by that count, and a slice can cut a day, so its rows are written once, from `absence_pairs`, after the last slice of the month ([#selective-absence](#selective-absence)).
3. `ALTER TABLE <table> REPLACE PARTITION M FROM <table>_next`, with the drop settings of [data.md#drop-limits](data.md#drop-limits) (also in step 1). When the run wrote no row for M, `ALTER TABLE <table> DROP PARTITION M` instead: ClickHouse 26.8 refuses `REPLACE PARTITION` from an empty source partition (measured on 26.8.59.11, `BAD_ARGUMENTS`), so an empty month needs its own step. The job names the partition by its id, which is the value of `month` as text: `YYYYMM` for a table that holds the number of `mon` (`0` and `1` for its two overflow values), and `YYYYMMDD`, the first day of the month, for a table that holds the month as a `Date` (`author_volume_month`, `holder_month`). A wrong id finds no row in `<table>_next` and drops a partition that does not exist, which the engine answers with no error: measured on 26.8.59.11, a run of 2026-03 sent with the id `202603` to a table with a `Date` month left the rows of the run before in place, and with `20260301` replaced them.

Only step 3 writes into the table, and a repeated run replaces the month again. A run holds the job lock `rebuild:<table>` of each of its tables from step 1 to step 3, as a rebuild does ([#rebuild](#rebuild)), so a monthly run and a rebuild of one table never fill the same `<table>_next`. Test `month_replace_leaves_no_old_row`: a run for M writes a key that the next run of M does not write; after the second run the key is gone, and a third run that writes nothing for M leaves the partition empty.

<a id="month-kept"></a>**A month whose source was removed is never computed again.** A run for M replaces the month with what the record holds now. After a removal of whole months that would erase what was observed, against rule 10 ([#rules](#rules)). So before step 1 the job reads `prune_log` (state `done` or `running`): when a row removed month M as a whole from a table the job reads (the list of step 5 of [#rebuild](#rebuild)), the job does not run M: it keeps the stored rows of M, adds M to `kept_months` of the table's `derived` row (and its copy in `derived_state`), and its output names the month with "kept: source removed (prune <id>)". It reads `prune_log` again after the last slice, before step 3: a prune writes its row before it removes the first one, so a run with no row at that point read a whole month. A month in `kept_months` is not due again. A rebuild takes the month from its copy (step 5). A read of M from such a table carries the note "computed on <as_of>, before the removal of its source", from `kept_months`. The months of a partial `prune` are computed again (rule 10). Test `month_kept_after_source_removed`, a test of the runner, which holds this rule for every monthly table: a month is computed, then `prune --before` removes it from the record, then the re-run rule is passed with re-added rows: the job and a rebuild leave its rows byte-equal and `kept_months` names it.

Measured: top 1,000, densest month 2026-03, the pair count as a self join of the pairs: 9.9 s and 12.8 GB; top 200, all 267 months, 83.5 s. The pair count per event in key order ([#overlap](#overlap)) took 0.91 GiB for a synthetic month of 29.6 M sightings and 0.95 GiB for one eighth of it (1,000 relays, 4 threads); the self join took 1.72 GiB for that eighth and passed 8.8 GiB for the month (measured). At 10 G events a dense month has about 18 times the sightings of 2026-03: about 3 min (estimate, linear).

The v0.8 tables `deletion_compliance`, `no_holder_left`, `selective_absence` and `selective_absence_author` follow the same rules, each for its own month M: they run for M on the first closed day after M ends, and again for M when the last run is at least 30 days old and its inputs grew by at least 1% since then (start values): the sightings of M (`relay_day`), the `transitions`, `retention` and `samples` rows that name events of M, and the `ok` history sessions whose windows hold M. They read M in the same slices. A run replaces the month as [above](#month-replace): every cell of M with `as_of` = the day, and no cell of an earlier run. Each input counts by the insert day of its rows and is compared with its own count at the last run, so a large one does not hide the growth of a small one. `selective_absence` and `selective_absence_author` are one step: one run holds both locks, writes both `_next` tables and puts them in place one after the other, and a rebuild, a `--drop-removed` or a failure of one of the two is of both. Tests: `runs_after_month_end`, `reruns_on_one_percent`, `slices_sum`, `rebuild_runs_every_month`.

Open: the re-run values (30 days, 1%) are start values; the first live month sets them. The time of a whole month of `seen_only_here` and `replication_month` and of a month step of the v0.8 tables is not measured. One slice of 2.0 M events with 10.0 M sightings on 1,000 relays peaked at 487 MiB for `overlap`, 650 MiB for `seen_only_here` and 168 MiB for `replication_month`, each in under 3 s (measured on synthetic rows, ClickHouse 26.8.59.11, 4 threads, a limit of 763 MiB, a loaded host).

Release: v0.4; the v0.8 tables v0.8

<a id="limits"></a>
## The limits of the jobs

Every statement of the day job, the monthly job, a rebuild and the roll-up runs with the limits of the bulk door, which the store sets ([flow.md#jobs-limits](flow.md#jobs-limits)): one statement at a time, after the governor's go-ahead ([flow.md#governor](flow.md#governor); these reads do not wait for it: the removed months of `prune_log`, and in a rebuild the months of the record in `system.parts`, the written relay map in `relay_canon`, the removed months that a table still counts, which are the plan of `--drop-removed` too, and the last count of its rows), in the workload `jobs` under the writers and the reads, with at most a quarter of the cores and a third of the ClickHouse share as its memory (the jobs memory: 2.32 GB at `memory = "11GB"`, 0.48 GB at `"3GB"`, start values); a `GROUP BY` or a sort above half of it, a sixth of the share, goes to disk; `day_pairs` names an earlier limit for its sort ([#streams](#streams)), and three files that read few rows name none for their `GROUP BY`. K, the size of a slice ([#slices](#slices)), is the jobs memory ÷ 400 B. A slice over the limit is cut in two ([#slice-cut](#slice-cut)); any other statement over it fails alone, and its step runs again at the next check. Measured (4 threads, a month of 29.6 M sightings): a hash `GROUP BY` of 29.6 M keys that passed a limit of 1.86 GiB ran in 614 MiB with a spill limit of 500 MB.

A read never waits for a job and never computes what a job did not finish: every statistics answer is a read of a ready table by its key ([#reads](#reads)), exact for the `as_of` it names. When the jobs are behind, the tables are older.

Release: v0.4

<a id="v03"></a>
## The tables and their sets

Four sets, by release. Every table reads only the record, so a set follows what its first user needs, not a dependency.

| Set | Release | Tables | Size on the test corpus | Job per day |
|---|---|---|---|---|
| first | v0.4 | `kind_day`, `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `author_kind`, `coverage_span`, `coverage_month`, `author_day`, `active_authors`, `current`, `deletion`, `list_span`, `write_relay_span`, `author_relay`, `relay_declared`; monthly: `overlap`, `seen_only_here`, `replication_month` (its `content_groups` count); `seen_day`, `facet_month` (`size`, `hour`, `level`), `relay_list_stats`, the record tables `headline_log` and `deletion_log`; monthly `holder_month`, `author_volume_month`; at the month end `author_cohort`, `author_dist` | 6.80 GB, 40.6 B per event (measured on an earlier definition of the set: a daily table of 0.42 MB of the events seen on one relay in place of the monthly `seen_only_here`, and `author_day` with kind 1059 rows; coverage tables, `write_relay_span`, `relay_declared`, `seen_only_here` and `replication_month` not measured) | shared pass 45.4 s + steps 7.22 s (measured on that earlier definition of the set: 0.05 + 0.43 + 0.55 + 0.13 + 0.07 + 0.02 + 0.67 + 0.47 + 1.31 + 0.55 + 2.97, the 0.02 s of its daily one-relay step included), plus 26 s to rebuild `follows` and `relay_list` after `current` (measured); `write_relay_span` and `relay_declared` not measured |
| second | v0.5 | `delay_first`, `relay_lag`, `relay_removal_month`; the `held_at_last_audit` count of `replication_month`; `relay_first`, `restricted_served`, `relay_census_day`, the census dims of `holder_month`, and `relay_reach` | 0.02 GB, 0.1 B per event (measured on the earlier definitions of `delay_first` and `relay_lag`; `relay_removal_month` not measured) | steps 1.65 s (measured on the earlier definitions: 0.03 + 1.62); on a sample with 159,817 new events in the day and a made census of 5,000 relays over 8 days, in seconds of CPU and rows read: `relay_first` 0.36 and 0.9 M, `restricted_served` 0.06 and 2.2 M, `relay_census_day` 1.98 and 4.2 M, the groups of `holder_month` 0.58 and 4.2 M per month: they read every `open` and `nip11` row that the census stored, twice, so with a year of such a census 26 and 190 M (estimate, linear) |
| third | v0.8 | `arrival_spread`, `id_checks` (daily); `deletion_compliance`, `no_holder_left`, `selective_absence`, `selective_absence_author` (monthly); the facets and `day_tags`, the tag and content facets of `facet_month`, `facet_day`, `cited_day` | not measured | not measured; the monthly steps read whole months ([#monthly](#monthly)) |
| fourth | v0.10 | `zap_invoice`, `zap_month`, `zap_signer_month`, `author_counts` (daily); the graph metrics of `author_dist`; `rank`, `rank_runs` (the daily ranking job) | not measured | one ranking run within 2 min (start value) |

Why `relay_reach` is in the second set: it needs only the census, and the reachable time is the first thing that a person who chooses a relay asks. Why `list_span`, `write_relay_span`, `author_relay` and `relay_declared` are in the first set: the v0.4 author document and its outbox check read them ([api.md#res-author](api.md#res-author)), and they cost little: `author_relay` 2.97 s per day (measured), the two tables of lists what the authors of the day cost ([#changed-authors](#changed-authors)). `delay_first` and `relay_lag` stay in the second set, so `stats delay` and the lag part of `stats relay` are v0.5.

The sections below give each table in the order of the job. Every statistics table but `relay_reach` names one codec for all its columns, `ZSTD(3)`, in the setting `default_compression_codec` ([data.md#codec-rule](data.md#codec-rule)); the sizes below were measured on DDL that named none.

Release: per row

<a id="kind-day"></a>
### kind_day

```sql
CREATE TABLE bigbrotr.kind_day (
  day   Date,             -- day(created_at)
  kind  UInt16,
  ins   UInt16,
  n     UInt64,           -- new events
  bytes UInt64,           -- sum of content_len
  readded UInt64          -- events of a removed month that arrived again; never in n or bytes
) ENGINE = ReplacingMergeTree ORDER BY (day, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.kind_day
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, fi,
       countIf(readded = 0), sumIf(content_len, readded = 0), countIf(readded = 1)
FROM bigbrotr.day_new GROUP BY day, kind, fi;
```

Questions: q-12, q-73, q-78, q-79, q-107. The NIP-01 class is computed from `kind` at read time. Needs: any level, any provenance. Measured: 7.4 MB, 1.15 M rows; 0.05 s per day; rebuild 13.6 s; 90 days by class 20 ms (direct 542 ms); content bytes per kind and month 13 ms (direct 7.45 s).

Release: v0.4

<a id="relay-day"></a>
### relay_day

```sql
CREATE TABLE bigbrotr.relay_day (
  relay UInt32, day Date, ins UInt16,
  n     UInt64,           -- new (event, relay) pairs
  readded UInt64          -- pairs of a removed month that arrived again; never in n
) ENGINE = ReplacingMergeTree ORDER BY (relay, day, ins)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         default_compression_codec = 'ZSTD(3)', storage_policy = 'derived';

INSERT INTO bigbrotr.relay_day
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, mi,
       countIf(readded = 0), countIf(readded = 1)
FROM bigbrotr.day_pairs WHERE mi BETWEEN {d1} AND {d2} GROUP BY relay, day, mi;
```

Questions: q-37, q-41, q-78, part of q-49 (relays with events per day, not relays online). Needs: provenance `all`. Measured: 151 MB, 47.5 M rows; 0.43 s per day; rebuild 389 s, 34.0 GB; one relay over 90 days 1–3 ms (direct 78–137 ms); relay page p50 6.1 ms (224 ms with the day first in the key).

Release: v0.4

<a id="relay-kind-month"></a>
### relay_kind_month

```sql
CREATE TABLE bigbrotr.relay_kind_month (
  relay UInt32, month UInt32, kind UInt16, ins UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         default_compression_codec = 'ZSTD(3)', storage_policy = 'derived';

INSERT INTO bigbrotr.relay_kind_month
SELECT relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, mi, count()
FROM bigbrotr.day_pairs WHERE mi BETWEEN {d1} AND {d2} AND readded = 0 GROUP BY relay, month, kind, mi;
```

Questions: q-39, q-41. Needs: provenance `all`. Measured: 68 MB, 19.8 M rows; 0.55 s per day; all relays and kinds of one month 15 ms (direct 1.90 s). Rebuild about 390 s (estimate, same input as `relay_day`).

Release: v0.4

<a id="relay-span"></a>
### relay_span

```sql
CREATE TABLE bigbrotr.relay_span (
  relay      UInt32,
  first_ca   SimpleAggregateFunction(min, UInt64),
  last_ca    SimpleAggregateFunction(max, UInt64),
  first_seen SimpleAggregateFunction(min, Nullable(DateTime64(3))),  -- first local sighting on this relay
  last_seen  SimpleAggregateFunction(max, Nullable(DateTime64(3)))   -- latest first local sighting on this relay
) ENGINE = AggregatingMergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.relay_span
SELECT relay, min(created_at), max(created_at), min(fo), max(fo)
FROM bigbrotr.day_pairs WHERE readded = 0 GROUP BY relay;   -- every pair of the pass, not only the new ones: a local row can come after the first row of a pair
```

`first_seen` and `last_seen` are times of this installation (`fo`: `src = 0`, any method), never of an import ([#rules](#rules)); a relay known only from imported rows has `NULL` there. Questions: q-41. Needs: provenance `all`. Measured: 0.18 MB, 7,260 rows; 0.13 s per day; relay summary with `relay_day` and `relay_kind_month` 2–5 ms (direct 0.63–0.81 s). Rebuild about 400 s (estimate).

Release: v0.4

<a id="replication"></a>
### replication

```sql
CREATE TABLE bigbrotr.replication (
  month UInt32, kind UInt16,
  k     UInt32,           -- relays that hold the event
  ins   UInt16,
  delta Int64             -- signed: the sum over ins is the histogram
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, k, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.replication
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, b.1 AS k, x, sum(b.2)
FROM bigbrotr.day_events
ARRAY JOIN arrayFilter(b -> b.1 > 0, [(k_before, toInt64(-1)), (k_after, toInt64(1))]) AS b
GROUP BY month, kind, k, x   -- x: the insert day of the change; every day_events row is a change
HAVING sum(b.2) != 0;
```

`k` counts canonical relays, from every source ([#rules](#rules)), that were seen holding the event at any time: a relay that served or announced it once counts, also after it removed it. So the statistic is named "relays seen holding at any time". Two counts sit beside it in `replication_month` ([#replication-month](#replication-month)): "held at last audit" (k less the relays with a removal of the event in force, [data.md#presence](data.md#presence)) and the same k counted over distinct content groups ([#overlap](#overlap)), because one operator often runs many relay addresses on one database and an aggregator holds what other relays hold. The view `bb.replication` gives k as `relays` and the sum of `delta` over `ins` as `events` (events seen on exactly that number of relays at any time). Every read names its denominator: `bb.replication` adds, per (month, kind), `relays_collected(M)`, `relays_covered(M, K)` and `weighted_share(M, K)` as [#coverage](#coverage) defines them, and `low_coverage`, true below `low_coverage_ratio`. A histogram compared across months without these numbers would mix network change with collector change.

Questions: q-64. Needs: provenance `all`. Measured: 6.0 MB, 1.68 M rows; 0.07 s per day; rebuild 45.8 s; all months 19 ms (direct 35.0 s). Equal to the direct query after the 16 days, after r2 and after r3. On the test corpus it describes the crawler that collected it, not when clients sent the events.

Release: v0.4

<a id="author-kind"></a>
### author_kind

```sql
CREATE TABLE bigbrotr.author_kind (
  pubkey    FixedString(32),
  kind      UInt16,
  n         SimpleAggregateFunction(sum, UInt64),
  first_ca  SimpleAggregateFunction(min, UInt64),
  last_ca   SimpleAggregateFunction(max, UInt64),
  first_ins SimpleAggregateFunction(min, UInt16),
  restricted UInt8 MATERIALIZED kind IN (4, 78, 1059, 30078)   -- 1: hidden from a reader without a token
) ENGINE = AggregatingMergeTree PARTITION BY restricted ORDER BY (pubkey, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.author_kind      -- a sum: written once (#sum-once)
SELECT pubkey, kind, count(), min(created_at), max(created_at), min(fi)
FROM bigbrotr.day_new WHERE readded = 0 GROUP BY pubkey, kind;
```

**One-time keys.** Some kinds are each signed by a fresh random key, by their NIP: 1059 (NIP-59, a gift wrap) and 445 (NIP-EE, a group message). Such a key is no person, so its event makes no author. Measured: 93,417 events of kind 445 had 93,272 keys (staging, 2026-12-23), and with this kind the authors of a month of the test corpus were 46 to 47% too many (on one eighth of the keys), so the growth of one messenger read as the growth of the network. The rule is a mark of the kind registry, `one_time_key` ([data.md#kind-registry](data.md#kind-registry)); the view `one_time_kinds` gives the kinds with it, and every statement about authors reads the view and names no kind. A person who signs such a kind with the real key loses that event only.

`author_kind` keeps every key and kind, those kinds included, so the one-time keys can be counted. Every author read leaves these rows out ([README.md#vocabulary](README.md#vocabulary)): a key with no other row is in no author answer, and a key with other rows is counted without them. The reads:

```sql
-- New authors per created_at month (q-75): the entry of an author is the month of its first created_at
SELECT toYYYYMM(toDateTime(least(first_ca, 4294967295))) AS month, count() AS new_authors
FROM (SELECT pubkey, min(first_ca) AS first_ca FROM bigbrotr.author_kind WHERE kind NOT IN bigbrotr.one_time_kinds GROUP BY pubkey)
GROUP BY month;

-- New to this installation per insert month: the only use of first_ins, always with this name
SELECT toYYYYMM(toDate(first_ins)) AS month, count() AS new_to_this_installation
FROM (SELECT pubkey, min(first_ins) AS first_ins FROM bigbrotr.author_kind WHERE kind NOT IN bigbrotr.one_time_kinds GROUP BY pubkey)
GROUP BY month;

-- One-time keys: every row of the key is of such a kind
SELECT count() AS one_time_keys
FROM (SELECT pubkey FROM bigbrotr.author_kind GROUP BY pubkey HAVING countIf(kind NOT IN bigbrotr.one_time_kinds) = 0);
```

"New authors in month M" is on the `created_at` axis, the axis of `author_day`, so a retention cohort enters and is active on one axis. It is shown with the kind-less coverage denominator of M ([#coverage](#coverage)): a month that few relays covered has fewer new authors. `first_ins` is the day this installation first stored an event of the key: on a new installation every history walk makes old authors new to it, so it is published only as "new to this installation", never as "new authors". Authors measured on the test corpus: 24,681,122 keys, of which 8,575,041 (34.7%) signed only gift wraps, so 16,106,081 authors (measured with DuckDB on the test corpus).

Questions: q-5 (the kinds of an author), q-7, q-75 (new authors by the first `created_at`), q-80 (by kind), q-102, q-103, q-105. Needs: any level, any provenance. Measured: 1.24 GB, 30.3 M rows; 0.67 s per day; rebuild 17.8 s; author summary 2 ms (direct 13 ms); new authors per month by `first_ins` 0.68 s (direct 2.03 s; the read by `first_ca` not measured); events per pubkey 0.82 s (direct 0.98 s).

Release: v0.4

<a id="coverage"></a>
### coverage_span and coverage_month

The coverage that every count rests on: which windows of `created_at` each canonical relay answered completely, per access and method, and which asked windows it did not answer. One source for the event coverage line, `bb.coverage`, `bigbrotr coverage`, the coverage resource of the API and the denominators of every count by month.

**The denominators.** This section owns them; every other file links here.

- `relays_collected(M)`: the canonical relays that collect read at any time from the start of month M to the cut: a relay with a `sessions` row whose `started` is at or after the start of M, or an `open` or `read` row of collect in `checks` (`method` = 128, `collect-v1`) with `at` at or after it ([data.md#census-tables](data.md#census-tables)). The `live` rows of collect, the most of the table, are not read: a live session is renewed each day ([collect.md#live](collect.md#live)), so a relay that delivers has a session of the day. The row of a month that a restore lost (`"lost":true`) is no read ([data.md#collect-span](data.md#collect-span)). A relay read today counts for an old month, because a history session can still cover it; a relay that refuses every connection counts too (its `checks` rows).
- `relays_covered(M, K)`: the relays of `relays_collected(M)` that could have held events of M and whose sessions covered M: their `coverage_month` row for M (the best of its access and method rows) has `covered_s ≥ 0.9 × window_s` (start value) and K in no run of `kinds_skipped`; they have a pair in `relay_day` with a `created_at` day at or before the end of M, as of the cut (a relay whose oldest event is younger than M held nothing of M; at the current cut this is `relay_span.first_ca`); and the horizons of the relay as of the cut, the ranges `[t_from, t_min)` of its `retention` rows, hold together at most 0.1 × `window_s` of M (start value), whatever kinds their audits asked: of that part the relay keeps nothing. The horizons of one kind ([data.md#transitions](data.md#transitions), "The horizon of a kind") count for that kind alone, as if its sessions had skipped it. Why a share: a relay that deleted the oldest event of a month has a horizon too, up to its next event, of some seconds or minutes, and it still gave the month. No relay is covered for a kind K of the `restricted` set. What the silence of a relay proves is the one rule of [data.md#silence](data.md#silence): its lines of one id, one second and one version say nothing of a whole month. The kind-less form, for counts with no kind (`seen_only_here`, events per day, active authors, new authors): no kind that history asks for under the configuration is in a run of `kinds_skipped`. A month with `window_s = 0` is outside the configured time window and has no denominator.
- `weighted_share(M, K)`: the same ratio weighted by events. The weight of a relay is its events in `relay_day` over the 3 `created_at` months before M (start value); `weighted_share` is the weight of the covered relays over the weight of the collected relays. It is `null` when the collected relays have no events in those 3 months. Why: a month whose three largest relays are not covered has a fine relay ratio and has lost most of its events; the count of relays cannot show it.
- `low_coverage_ratio = 0.8` (start value): a month is "low coverage" when `relays_covered / relays_collected` or `weighted_share` is below it, month-wide, for every count of that month.

So `relays_covered ≤ relays_collected` always holds. The test `coverage_tables_equal_sessions` holds a relay whose first event is younger than M, a relay with a horizon over more than 10% of M, both collected and not covered for M, one with a horizon of a minute, which is covered, and one with a horizon of a kind over all of M, which is covered but for that kind.

**The present state of people is in no coverage.** Below `since` history asks the kinds 0, 3, 62 and 10002 alone, with `"present":true` in the `filter` ([collect.md#present-state](collect.md#present-state)). These sessions are in neither of the two tables, in no window of [data.md#session-span](data.md#session-span), in no denominator, and in none of the sessions by which a month table says that a relay was asked for an event ([#selective-absence](#selective-absence), condition 4). So a month below `since` has none, and a count of these kinds, as of any, says that it knows the time from `since` on. Test: `coverage::present_state_covers_no_count`.

<a id="kind-runs"></a>**The skipped kinds are runs.** Both tables hold them in one form: closed runs `(first, last)`, sorted, each at least two kinds after the one before it, so two equal sets of kinds are two equal arrays. A session whose note is `kept` ([collect.md#sessions](collect.md#sessions)) skips the complement of its list: with n runs, at most n + 1. So no flag says which form a row has. Why runs: history skips the 10,000 ephemeral kinds in each session, 20 KB as single kinds in each row of `coverage_month`. Measured on 168,000 synthetic rows (ClickHouse 26.8.59.11): 62.9 MiB on disk and 3.14 GiB uncompressed as `Array(UInt16)`, a month read in 0.21 to 0.32 s; 30.6 KiB, 7.2 MiB and 0.006 to 0.013 s as runs. The note of a session is runs already, so `sessions` does not change.

```sql
CREATE TABLE bigbrotr.coverage_span (        -- the merged covering windows of one relay, access and method
  relay  UInt32,                             -- canonical
  access Enum8('anon' = 1, 'auth' = 2),
  method Enum8('req' = 2, 'neg' = 3),
  spans  Array(Tuple(t_from UInt64, t_to UInt64, skipped Array(Tuple(UInt16, UInt16)))),  -- sorted, disjoint;
                                             -- skipped kinds as runs (first, last): both included, sorted, never touching
  holes  Array(UInt64),                      -- saturated seconds inside the spans
  failed Array(Tuple(t_from UInt64, t_to UInt64, status LowCardinality(String))),  -- asked windows that did not cover, by final status
  as_of  UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.coverage_month (
  relay     UInt32,                          -- canonical
  month     UInt32,                          -- YYYYMM of created_at
  access    Enum8('anon' = 1, 'auth' = 2),
  method    Enum8('req' = 2, 'neg' = 3),
  windows   Array(Tuple(t_from UInt64, t_to UInt64)),  -- covered windows inside the month, sorted, disjoint, removed windows kept
  covered_s UInt32,                          -- their seconds
  window_s  UInt32,                          -- seconds of the month inside the configured time window (since) and before the end of day as_of
  kinds_skipped Array(Tuple(UInt16, UInt16)),  -- kinds skipped by any session that covered part of the month, as runs
  statuses  Map(LowCardinality(String), UInt32),  -- sessions that asked the month, by final status
  as_of     UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, month, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

<a id="coverage-step"></a>**The step of day *d* costs the sessions of day *d*, not the archive.** It takes the rows that stand of the relays (mapped to canonical) with a closed `req` or `neg` session of insert day *d* ([data.md#session-day](data.md#session-day)), and puts these sessions into them. `coverage_span`: the written windows join the spans by the rules of [data.md#sessions](data.md#sessions) (two windows join only when their skipped kinds are equal; where windows overlap, a kind is skipped only when each of them skipped it, so the skipped runs there are the complement of the union of the kinds they asked for), and the asked window (the `since` and `until` of the filter) of each session that covered less than it asked goes into `failed` with its status. `coverage_month`: the cells of every month that one of the sessions asked, covered or not, get their windows, skipped kinds and statuses, with `as_of = d`; no other month of the relay changed. A union gives the same whatever the order, and a cell counts no session of a day that its `as_of` has, so the rows are those that all sessions give, and the same day done twice changes nothing. So a relay that refused the window 2024 with `refused_age` has a `failed` entry and `coverage_month` rows for 2024 with `covered_s = 0`: presence answers `unknown` with the reason `refused` there, never `not_asked` ([data.md#presence](data.md#presence)). A `req` session whose filter has no `until` asked no window: it holds the events that a relay sent before the `EOSE` of a live `REQ` ([collect.md#live](collect.md#live)), so it is in no span, no `failed` window and no month. Live sessions never cover: presence needs `req` or `neg`. A removed window (`prune_log`) is cut out of the spans of `coverage_span` only, so it reads `unknown` with the reason `removed`, not covered. On a day in which a `months`, `provenance` or `keep` action began (`at`), the step writes the `coverage_span` rows of every relay, or a relay with no session since would keep the removed month as covered. `coverage_month` keeps the windows of a removed month, so its counts have their denominator at a cut from the time when history asked for that month. At a later cut the counts stay, without "N of M relays" (`NULL` in the views): history asks for no month that `keep` removed ([collect.md#history-asks](collect.md#history-asks)), and `prune --before` is refused while `since` asks for the month ([config.md#prune](config.md#prune)). A rebuild runs the same files from no row, over ranges of insert days of at most K sessions ([#slices](#slices)), the oldest first.

<a id="coverage-memory"></a>**The memory does not follow the archive.** A relay that takes only lists of kinds ([collect.md#second-filter](collect.md#second-filter)) notes the list with each session, up to 2,000 runs of kinds, and the list has other kinds from day to day. So no statement holds such a set with each session, beside another set, or its runs beside each other:

1. Each set of skipped kinds stands once for a relay, with its windows made one. Windows are made one from their starts and their ends, each in order: one ends and the next begins where start n + 1 is after end n. No window stands beside another one, and windows that are equal count once.
2. The sets that cover each stretch of time are found by their ids, counted at the ends of their windows in the order of time.
3. The skipped kinds of each combination of sets are found once: they are the gaps between all the runs that its sets ask, from their starts and their ends in the same way. The stretches with the same skipped kinds are the spans.

A month takes a set once too, not with each session, and makes the union of the runs of its sets in the same way.

What a statement holds is the sets once, 16 bytes for a window, and the rows that it writes. One that does not fit is cut ([#slice-cut](#slice-cut)): between its relays, and one relay between its insert days. The smallest piece is one relay on one day, with its row. A relay that drops our socket makes pieces, but it gets about 300 new connections a day ([collect.md#limits](collect.md#limits)). The row of `coverage_span` has no bound: it holds every span of the relay with its set, and a span ends where the set changes or a gap begins. At the least memory of an installation (454 MiB for a statement) a relay whose row has 14,000 spans of 1,085 runs gets its next day and one with 17,000 does not; with sets of 64 runs one with 200,000 does. A row that is cut by time too is not built yet: #3038.

<a id="left-out"></a>**A relay that does not fit fails alone.** Every relay and every day of a step stands in one part, and a part is made, or is one relay that is left out and named, or the step fails whole. So a relay is left out only by a statement that had this one relay alone: a part with more ids is cut between its relays, one relay between its days, and what the cut saw of them says only where, never what the part has. The others get their day, and the table is made for it. The position of the job `left:<table>` has the relay with the first insert day that it lacks; its row stays that of the day before. Each later step asks the relay first for the days that it lacks, and then with the others for the new one, so when it fits nothing is missing; one that still does not fit costs one statement a day for each time that these days are cut in two, and one more. A rebuild leaves it out in the same way. So its row says less than the relay gave: a time that it lacks is `not_asked`. A month that a prune removed meanwhile still stands in it, so the readers of the windows take no row older than the last removal of months: they say nothing of the relay until it fits. While a relay is left out the table is in the status with the piece `relays` ([#failed](#failed)), which names it by its id. With more than 16 of them (start value) no relay is too large but the host is short of memory, and the step fails as any other. Tests: `a_step_accounts_for_each_relay_and_day` over random parts, `a_relay_that_does_not_fit_fails_alone`, `a_relay_beside_one_that_does_not_fit_has_every_day`, `more_than_sixteen_stop_the_step`.

Measured on made rows of the shape of staging (2,000 relays, one with about 700 sessions a day and lists of 1,085 runs), at 454 MiB, with the parts as the inserts wrote them (91) and the dictionary of the relay map loaded before, 3 runs: `coverage_span` 61 MiB at the peak and `coverage_month` 49, where the statements before this form were refused. One relay with 200,000 windows and 1,000 sets of 64 runs, 25 parts, 3 runs: 321 and 120 MiB. Tests: `coverage_fits_the_least_memory`, `a_long_list_of_kinds_fits_the_least_memory`, `equal_windows_count_once`.

Reads: `bb.coverage` and the coverage documents read `coverage_span` (one row per relay, access and method: about 10,000 rows for 5,000 relays); they never scan `sessions`. The presence of one event needs the session that proves it, so it reads the windows in `sessions` ([api.md#res-event-relays](api.md#res-event-relays)). An event whose second is in `holes` is tested against `sessions` directly. `relays_collected(M)` reads `sessions` and the `checks` rows of collect since the start of M. Coverage at an earlier cut, and so the denominators of a count with `as_of`, is computed again from the `sessions` rows up to that insert day: sessions are never pruned. Test `coverage_tables_equal_sessions` (v0.4, [code.md#release-tests](code.md#release-tests)) compares both tables, the `failed` windows and the presence reasons with a computation from `sessions`.

**The SQL of the denominators.** One query (`crates/store/sql/denominators.sql`, sent by `store::coverage::denominators`) gives the denominators of all the counts of one answer at one cut, each a month and a kind, or a month alone. A statement before it (`collected.sql`) reads `collected`, from the first month of the answer on, so the rows of `checks` and those of `relay_day` do not add up to one row limit. The two blocks below show it for one of them. Parameters: `{M}`, the month (YYYYMM); `{K}`, the kind, or `NULL` for the kind-less form; `{T}`, the cut, an insert day. Two more come from the configuration in force at the cut, the last `config_log` row with `at` before the end of insert day T ([data.md#small-record](data.md#small-record)): `{since}`, its column `since`, and `{cfg_skipped}`, the runs of the kinds that history does not ask for under its `levels`: those at level `skip`, and every ephemeral kind, also one that the file keeps from live ([collect.md#levels](collect.md#levels)). The function that makes the note of a `req` session makes them, as skipped runs in both forms ([#kind-runs](#kind-runs)): `Kinds::history` in `core`, beside `KindPolicy`, because `store` does not depend on `net`. There is no second copy of it: one without its cap of 64 runs would make no relay covered when the rules give more. With no `config_log` row before the cut history asked for nothing, and `{since}` is 2^64 − 1. So an earlier cut has the `since` of that time, whatever the file says today. At the current cut, `{T}` is the smaller `done_ins` of `coverage_month` and `relay_day`, whose steps do not wait for each other, and `cov` reads `coverage_month` when that day is its own. At an earlier cut, `cov` is computed again from the `sessions` rows up to that insert day (the second block); the rest of the query does not change. The file holds both forms and chooses by the newest `as_of` of the table: after `{T}`, or with no row, it reads the sessions. Of `relay_day`, where the block shows every day, it reads the days from 3 months before the first to the last of the months `{weighed}`, whose weights the caller asks for, and takes the oldest event of each relay from `relay_span`. At an earlier cut, and while the steps of the next day run, `relay_span` has events that the cut does not: the row of the day of that oldest event, with `ins` up to the cut, says whether the cut has it. A collected relay that is not known in this way is looked up in all its own days: one whose oldest event came after the cut, one with no row in `relay_span`, and, after a removal of whole months, which a rebuild does not find again, one with no event there up to the first month. So the cost follows the relays and the months whose weights are asked for, not the age of the record. A month out of `{weighed}` has `weighted_share` `null`. In place of `{M}` and `{K}` it takes the list `{of}` of (month, true for a count with no kind, kind), reads each table once for all of them, and gives one row for each with the four values that a document prints. The store leaves out of the list each month with `window_s = 0`.

```sql
WITH
  makeDate(intDiv({M}, 100), {M} % 100, 1)            AS m_day,    -- first day of M
  addMonths(m_day, 1)                                  AS m_next,   -- first day after M
  toUInt64(toUnixTimestamp(toDateTime(m_day, 'UTC')))  AS m_from,
  toUInt64(toUnixTimestamp(toDateTime(m_next, 'UTC'))) AS m_to,     -- M is [m_from, m_to)
  toDateTime64(toDate({T}) + 1, 3, 'UTC')              AS cut,      -- the end of insert day T
  greatest(m_from, {since})                            AS w_from,   -- UInt64 to the end: {since} can be 2^64 - 1
  least(m_to, toUInt64(toUnixTimestamp(cut)))          AS w_to,
  if(w_from < w_to, w_to - w_from, 0)                  AS window_s,
  collected AS (   -- relays_collected(M): a session started, or a collect check, from the start of M to the cut
    SELECT DISTINCT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(addr), addr) AS relay
    FROM (SELECT relay AS addr FROM bigbrotr.sessions
          WHERE started >= toDateTime64(m_day, 3, 'UTC') AND started < cut AND NOT JSONExtractBool(filter, 'lost')
          UNION ALL
          SELECT relay AS addr FROM bigbrotr.checks
          WHERE type IN ('open', 'read') AND method = 128 AND relay != 0
            AND at >= toDateTime64(m_day, 3, 'UTC') AND at < cut)),
  cov AS (         -- one row per (relay, access, method) for M; {T} = done_ins of coverage_month
    SELECT relay, covered_s, kinds_skipped FROM bigbrotr.coverage_month FINAL WHERE month = {M}),
  covered AS (     -- relays_covered(M, K)
    SELECT DISTINCT relay FROM cov
    WHERE window_s > 0 AND covered_s >= 0.9 * window_s
      AND if({K} IS NULL,
             arrayAll(r -> arrayExists(c -> c.1 <= r.1 AND r.2 <= c.2, {cfg_skipped}), kinds_skipped),
             NOT arrayExists(r -> {K} BETWEEN r.1 AND r.2, kinds_skipped))
      AND relay IN (SELECT relay FROM collected)
      AND relay IN (SELECT relay FROM bigbrotr.relay_day FINAL         -- an event of M or older, at the cut
                    WHERE ins <= {T} AND day < m_next AND n > 0)
      AND relay NOT IN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay)
                        FROM bigbrotr.retention                        -- a horizon that meets M, at the cut
                        WHERE at < cut AND t_from < t_min AND t_from < m_to AND t_min > m_from)),
  weight AS (      -- events per relay in the 3 created_at months before M
    SELECT relay, sum(n) AS w FROM bigbrotr.relay_day FINAL
    WHERE ins <= {T} AND day >= addMonths(m_day, -3) AND day < m_day
    GROUP BY relay)
SELECT {M} AS month, window_s,
       count() AS relays_collected,
       countIf(c.relay IN covered) AS relays_covered,
       relays_covered / nullIf(relays_collected, 0) AS ratio,
       sumIf(weight.w, c.relay IN covered) / nullIf(sum(weight.w), 0) AS weighted_share,
       ifNull(ratio < 0.8, 1) OR ifNull(weighted_share < 0.8, 0) AS low_coverage
FROM collected AS c
LEFT JOIN weight ON weight.relay = c.relay
HAVING window_s > 0;    -- no row: M is outside the configured time window, so it has no denominator
```

```sql
-- cov at an earlier cut: replaces the cov above. Same rows, from the sessions
  cov AS (         -- the same rows, from the closed req and neg sessions of the insert days up to T
    SELECT r AS relay, sum(greatest(0, toInt64(b) - toInt64(greatest(a, prev_b)))) AS covered_s,  -- union length
           arrayFold((acc, r) -> if(notEmpty(acc) AND r.1 <= acc[-1].2 + 1,            -- the union of the runs of
                                    arrayPushBack(arrayPopBack(acc), (acc[-1].1, greatest(acc[-1].2, r.2))),
                                    arrayPushBack(acc, r)),                            -- the sessions that covered part of M
                     arraySort(groupUniqArrayArrayIf(skipped, b > a)),
                     CAST([], 'Array(Tuple(Int64, Int64))')) AS kinds_skipped
    FROM (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS r, access, method,
                 greatest(t_from, m_from) AS a, least(t_to, m_to) AS b,    -- the written window, cut to M
                 JSONExtract(filter, 'kept', 'Array(Tuple(Int64, Int64))') AS kept,
                 if(JSONHas(filter, 'kept'),                               -- the complement of the kept runs
                    arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                          arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
                    JSONExtract(filter, 'skipped', 'Array(Tuple(Int64, Int64))')) AS skipped,
                 max(b) OVER (PARTITION BY r, access, method ORDER BY a, b
                              ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS prev_b
          FROM bigbrotr.sessions FINAL
          WHERE method IN ('req', 'neg') AND status != 'open' AND ins <= {T}
            AND NOT JSONExtractBool(filter, 'present') AND t_from < m_to AND t_to > m_from)
    GROUP BY r, access, method),
```

What the SQL fixes, where the words above leave a choice:

- **The note holds closed runs.** A session row writes its skipped or kept kinds as closed runs `[[first,last],...]` ([collect.md#sessions](collect.md#sessions), `filter`). The query and the step read them as pairs and never expand a run; read as `Array(UInt16)`, ClickHouse gives `[]` for every row, so no kind would ever be skipped.

- **One row passes alone.** The relay is covered when one of its (access, method) rows passes both tests: `covered_s ≥ 0.9 × window_s` (start value) and the kind test. Rows are not added. A relay that covered half of M by `req` and the other half by `neg` is not covered.
- **"Could have held events of M" reads `relay_day`.** The relay has a pair whose `created_at` day is before the first day after M, with `ins ≤ T` and `n > 0`. At the current cut this is the same fact as `relay_span.first_ca` at or before the end of M: both tables read the pairs with `readded = 0`, and a month ends at a day boundary. So there the query asks `relay_span`, and `relay_day` only for a relay that `relay_span` can lack the old events of. At an earlier cut only `relay_day` has the insert day; `relay_span` has none. After a removal of whole months, `relay_day` keeps the months and `relay_span` does not ([#rules](#rules), rule 10). While the steps of a day run, `relay_span` can be a day ahead of the cut: a relay whose first event up to M came on that day then counts one day early.
- **`window_s`** is the seconds of M inside `[since, end of day T)`, computed once from the configuration at the cut, for both forms. With `since = "none"` it is 0 for each month: history asks for nothing. So the month that is still running is judged up to the cut. `covered_s` is the seconds of M inside the union of the written windows. Saturated seconds (`holes`) are not taken out: a few seconds in a month never change the 0.9 test.
- **An earlier cut.** A session counts for coverage when the insert day of its final row is T or before ([data.md#session-day](data.md#session-day)). A session still open at the cut covers nothing at that cut, but its relay is collected (`started` is before the cut). The filter is correct before or after `FINAL`: the open row fails `status != 'open'` and the final row fails `ins <= T`. The session form writes no row for a relay that covered nothing of M; such a row never passes the test, so the result is the same.
- **The kind-less form.** No kind that history asks for is skipped when each run of `kinds_skipped` lies inside one run of `{cfg_skipped}`: the runs of one set never touch, so a run of the other is never spread over two. Every session skips the ephemeral kinds, so without them in `{cfg_skipped}` one rule that keeps such a kind would make no relay covered for any count with no kind. A kind that was skipped then and is stored now makes the relay not covered for counts with no kind, also when a later session asked for it, because `kinds_skipped` is the union over the sessions: too few relays covered, never too many.
- **Retention.** Any access. A row counts when its `at` is before the cut, and when `[t_from, t_min)` is not empty and meets M.
- **Weights.** `n` of `relay_day` (never `readded`), `ins ≤ T`, for the days of the 3 months before M (start value). A collected relay with no row has weight 0.
- **Empty cases.** With no collected relay, the ratio is `null` and the month is low coverage. With `weighted_share` `null`, only the relay ratio decides. With `window_s = 0` the query returns no row: the month has no denominator.
- **Relays are canonical.** `sessions`, `checks` and `retention` hold addresses, so the query maps them through the loaded relay map ([data.md#canonical](data.md#canonical)). `coverage_month` and `relay_day` are already canonical.

The query was run on ClickHouse 26.8.59.11 on the DDL of this specification, with a fixture of the cases of `coverage_tables_equal_sessions` (40 collected relays: a large relay that refused M, 30 small relays that covered it, a relay whose first event is younger than M, a relay with a horizon inside M, a relay with only a collect check, a live-only relay, an alias address): at the current cut 40 collected, 34 covered, ratio 0.85, `weighted_share` 0.142, low coverage set by the weighted ratio only; both forms gave the same values; at an earlier cut another set of 34 relays; every value equalled the count by hand (measured). This shows what the query computes, not its cost at size. With runs of skipped and of kept kinds (300 relays with random notes and windows, 8 configurations, kinds 1, 7, 20001 and the kind-less form, two cuts), both forms gave in each of the 64 cases the counts of a form that writes out every kind (measured).

Questions: q-58, q-59, q-60. Needs: any level, any provenance. Measured on a synthetic record, because the test corpus has no session (ClickHouse 26.8.59.11, 4 threads, a host at a load of 60): 5,000 relays with 400 closed sessions each over 84 months, 2 M `checks` rows of collect in one year, 12.5 M `relay_day` rows. The step of one day 1.7 s (`coverage_span`) and 1.0 s (`coverage_month`), 268 MiB at most; a build from all sessions 2.8 s and 2.4 s, 372 MiB; 10,500 rows in 2.8 MiB and 818,903 rows in 3.6 MiB. The coverage line of one event, over every relay: 24 ms. `relays_collected(M)` of a month one year back: 29 ms. The denominators of a month: 0.5 s in both forms with every day of `relay_day` read, most of it that read, and the same values. At the current cut, for the last complete month (26.8.73, 2,000 relays, 45.1 M `relay_day` rows of 44 months): 6.8 M rows, 0.2 to 0.7 s on a loaded host; 7.2 M rows with 20 of the relays not in `relay_span`.

Release: v0.4 (first set)

<a id="v04"></a>
## The tables that read authors, the current state and time

`author_day`, `active_authors`, `current`, `deletion`, `list_span`, `write_relay_span`, `author_relay`, `relay_declared` and the monthly tables `overlap`, `seen_only_here` and `replication_month` belong to the first set (v0.4); `delay_first`, `relay_lag` and `relay_removal_month` to the second set (v0.5) ([The tables and their sets](#v03)). The tables from `seen_day` to `relay_census_day` follow them, each with its release. [Removal causes](#removal-causes) is the rule that every count of copies that are gone follows.

Release: v0.4 (first set), v0.5 (second set)

<a id="author-day"></a>
### author_day and active_authors

```sql
CREATE TABLE bigbrotr.author_day (       -- exact set of active authors per day (no event of a one-time key)
  day Date, pk8 FixedString(8)
) ENGINE = ReplacingMergeTree ORDER BY (day, pk8)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.author_day
SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day,
       toFixedString(substring(pubkey, 1, 8), 8)
FROM bigbrotr.day_new WHERE readded = 0 AND kind NOT IN bigbrotr.one_time_kinds;

CREATE TABLE bigbrotr.active_authors (   -- exact counts per period, recomputed for the periods day d touched
  period Enum8('day' = 1, 'week' = 2, 'month' = 3),
  start  Date,
  n      UInt64,
  as_of  UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (period, start)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.active_authors
SELECT 'month', toStartOfMonth(day) AS start, uniqExact(pk8), {d2}
FROM bigbrotr.author_day
WHERE toStartOfMonth(day) IN (SELECT DISTINCT toStartOfMonth(toDate(toDateTime(least(created_at, 4294967295))))
                              FROM bigbrotr.day_new WHERE readded = 0 AND kind NOT IN bigbrotr.one_time_kinds)
GROUP BY start                           -- the same for 'day' (start = day) and 'week' (start = toMonday(day))
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000;
```

An author is active on day D when it has a stored event with `created_at` on D whose kind is not one that one-time keys sign ([#author-kind](#author-kind)): every key in `author_day` is an author ([README.md#vocabulary](README.md#vocabulary)), and no one-time key is. Why: one NIP-17 message makes two or more gift wraps, each with its own key. On the test corpus the monthly active keys of April 2026 are 2,141,660 with the kind 1059 events and 302,262 authors without them (measured with DuckDB), so a count with the wraps is 7.1 times the authors. The active-authors document carries `one_time_keys`, the keys whose every stored event is of such a kind: it reads the count from `author_dist` ([#author-dist](#author-dist)), which is computed at each month end, so the count is as of the last month end and not of the cut of the answer.

A day can touch every period, so a statement that held all of them would grow with the archive. The key of `author_day` begins with the day, and in its order the statement holds the authors of one period at a time. Measured on 72 M rows, 180 days of 400,000 authors, with a limit of 454 MiB (ClickHouse 26.8.73, 2 threads): the days and the weeks failed with a hash table, spill and all, and took 170 and 169 MiB in the order; the months took 198.

Questions: q-74, q-75 (retention cohorts: entry by the first `created_at` of the author from `author_kind`, activity from `author_day`, one axis). Needs: any level, any provenance. Measured `author_day`: 274 MB, 8 B per row, with the kind 1059 rows (measured on the earlier definition); without them 25,751,235 rows of (day, key) in place of 34,327,850 (measured with DuckDB on the test corpus), about 206 MB (estimate at 8 B per row); 0.47 s per day; DAU of a month 5 ms (direct 88 ms); MAU over all months 0.60 s (direct 1.07 s) (times measured on the earlier definition). `pk8` collisions at 16.1 M authors: about 7.0 × 10⁻⁶ pairs (estimate). `active_authors` exists because MAU computed with `uniqExact` at read time slowed the writer at 32 clients (measured); a read of `active_authors` is one row. Neither table keeps `ins`, so active authors at an earlier cut cannot be computed again (a late event adds an author to an old day for ever): a request with `as_of` gets `422 cut-not-kept`, and a SQL recipe gives the number at a cut from the record ([api.md#cut](api.md#cut)).

Release: v0.4

<a id="current"></a>
### current

```sql
CREATE TABLE bigbrotr.current (
  kind     UInt16,
  pubkey   FixedString(32),
  d        String,                                                   -- '' for replaceable kinds
  w        SimpleAggregateFunction(max, Tuple(UInt64, FixedString(32))),  -- (created_at, bitNot(id))
  versions SimpleAggregateFunction(sum, UInt64)
) ENGINE = AggregatingMergeTree ORDER BY (kind, pubkey, d)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.current          -- a sum: written once (#sum-once)
SELECT kind, pubkey,
       d, max((created_at, bitNot(id))), countIf(readded = 0)
FROM bigbrotr.day_new
WHERE (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999
       OR kind BETWEEN 30000 AND 39999)
  AND created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400     -- the future rule
GROUP BY kind, pubkey, d;
```

The rules (winner, future rule, marks) are in [data.md#current-state](data.md#current-state). A version of a removed month can win, as the newest profile, contact list and relay list of an author outlive their month ([data.md#present-state](data.md#present-state)); `versions` counts it as `readded` does, not a second time. Questions: q-23, q-24, q-25 (also direct), q-26, q-29 (with `deletion`). Needs: any level. Measured: 20,993,745 winners (kind 0: 6,778,477; kind 3: 6,410,641; kind 10002: 1,879,050; addressable: 5,683,855) of 25,652,715 versions; 1.46 GB; 1.31 s per day; rebuild 70.1 s, 38.6 GB; kind 3 equal to the record over all time; latest kind 0 of 10,000 pubkeys 22–26 ms (direct 33–36 ms). Exit test: the latest kind 0 of one author reads in less than 20 ms (start value).

Release: v0.4

<a id="deletion"></a>
### deletion

```sql
CREATE TABLE bigbrotr.deletion (
  tk     Enum8('e' = 1, 'a' = 2, 'v' = 3),   -- id, coordinate, vanish (kind 62)
  target String,                             -- id bytes, 'kind:pubkey:d', or pubkey bytes
  author FixedString(32),
  scope  String,                             -- v: '' for ALL_RELAYS, 'none' with no relay tag, else the relay tags,
                                             --    canonical, sorted, space-separated
  del_ca SimpleAggregateFunction(max, UInt64),
  last   SimpleAggregateFunction(max, Tuple(UInt64, FixedString(32))),  -- v: (created_at, id) of the last one; else zeros
  hit    SimpleAggregateFunction(max, Tuple(at UInt64, found UInt8, kind Int32)) DEFAULT (0, 0, -1),   -- e: #deletion-log
  INDEX hit_mm hit.at TYPE minmax GRANULARITY 1
) ENGINE = AggregatingMergeTree ORDER BY (tk, target, author, scope)
SETTINGS index_granularity = 1024, min_compress_block_size = 16384,  -- the marks of a page ask for single targets
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.deletion (tk, target, author, scope, del_ca)
SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, '', max(created_at)
FROM (SELECT * FROM bigbrotr.day_new WHERE kind = 5) ARRAY JOIN tags AS t   -- readded rows too: a mark is about a stored event, it counts nothing
WHERE length(t) >= 2 AND (t[1] = 'a' OR (t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$')))   -- unhex of another text is no id
GROUP BY tk, target, pubkey;

INSERT INTO bigbrotr.deletion (tk, target, author, scope, del_ca, last)   -- vanish requests (kind 62): the target is the author
SELECT 'v', substring(pubkey, 1, 32), pubkey, scope, max(created_at), max((created_at, id))
FROM (SELECT pubkey, created_at, id, arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags)) AS r,
             multiIf(length(r) = 0, 'none', has(r, 'ALL_RELAYS'), '', arrayStringConcat(arraySort(r), ' ')) AS scope
      FROM bigbrotr.day_new WHERE kind = 62)
GROUP BY pubkey, scope;
-- each relay tag is in canonical form (#relay-urls): a tag that the rules reject is left out, and a request with no other
-- relay tag gets 'none'
```

Both statements go in slices of `created_at`, cut where one does not fit ([#slice-cut](#slice-cut)). Two slices can have a row of one key: the engine of the table keeps the largest `del_ca` and `last`, as it does for two days (test `run::deletion_in_parts`).

A vanish request with `ALL_RELAYS` (empty `scope`) marks the author's earlier events for the whole archive; one with a list of relays marks them only in the reads about those relays ([data.md#current-state](data.md#current-state)). A request with no `relay` tag at all is invalid under NIP-62 and is stored with `scope = 'none'`, which marks nothing; without the first branch of the `multiIf` it would get `''`, the scope of `ALL_RELAYS` (measured on the probe), and one malformed event would hide an author in the whole archive.

The table holds what a request names, whoever its author is: NIP-09 makes a request for another author's event invalid, and each read leaves such a target out ([#deletion-log](#deletion-log) has the rule by `tk`).

Questions: q-29. Needs: `lean` or `full` for kind 5 and kind 62. Measured: 10.1 M rows, 0.49 GB; 0.55 s per day; 84,732 winners deleted by id, 742,580 by coordinate, 12,534 expired before the test corpus end. Rebuild about 20 s (estimate). The `v` rows are not measured.

Release: v0.4

<a id="deletion-log"></a>
### deletion_log

What the requests ask for, after each closed insert day: how many distinct targets of their own authors they name (`ids_stored`, `ids_not_stored`, `coordinates`, `vanish_requests`), and how many current events they mark (`marked_by_id`, `marked_by_coordinate`, `marked_by_vanish`). The DDL is in [data.md#small-record](data.md#small-record): the table is of the record, because a mark goes away with a newer version of the event, so no later count gives the numbers of an earlier day. The deletions resource reads the row of its day ([api.md#res-stats](api.md#res-stats)); its `requests` per month are the counts of kind 5 and kind 62 in `kind_day`.

**The targets**, of the same author only, by `tk`:

- `e`: the stored event with the target id has the request's author (`ids_stored`). An id that is not stored counts apart, as `ids_not_stored`: its author is not known. So does one of a restricted kind, and the marks leave these kinds out: the requests are public, so a number with such events would say that their author has some ([api.md#without-a-token](api.md#without-a-token)).
- `a`: the pubkey part of the coordinate `kind:pubkey:d` equals the author.
- `v`: the target is the author, always.

**The marks** are those of the current events ([data.md#current-state](data.md#current-state)): the winners of `current` that a request of their author names by id, by a coordinate at or after them, or that a request to vanish everywhere covers. The number of marked events in the whole record is a SQL recipe, not a column.

**A day looks up what is new.** `deletion.hit` keeps what the record had of an `e` target when the job last looked: a number of the look (`at`), 2 for an event of the author, 1 for one of another author, 0 for none, and the kind of the first. At the end of the job of day *d* a look takes the requests that have none (`hit.at = 0`: those of the day, and after a rebuild of `deletion` all of them) through `id_index` to the key of `events`, and the events that arrived since the last look to the requests that name them; the first look, and one after more new events than there are ids asked for, takes every request and asks for no arrival, so an import costs at most a first look. So a target that comes after its request counts from the day on which it comes. A removal takes events of any day: after one, the look takes the requests with an event again. The numbers are then counts over `deletion` in the order of its key, and the marks are read from the requests: only the winners that one can mark, by the key of `current`. A statement that does not fit is cut by the range of the target or of the author ([#slice-cut](#slice-cut)). Tests: `each_day_equals_the_whole_record`, `the_requests_fit_the_least_memory`.

**When a row is written.** When `deletion` and `current` stand at one closed day and the log has no row of it: at the end of the job of that day, or in the first run after a rebuild that made them, so a new installation has the numbers without a wait for the next day. A pass over several days writes the row of the last one. After a rebuild of `deletion` the row of the last day is written again: its numbers are those of the record as it is now. While `id_index` can lack rows the job writes none and tries again: an id that the index lacks would count as one that is not stored (test `a_day_waits_for_the_index`).

**A row from before a raise is not given.** A request at `meta` has no targets, so the rows counted meanwhile are too low once a raise has brought them ([#level-raise](#level-raise)). The rows from before the removal of an import count its requests. Those of the days before the last one stay in the log as they were counted; the deletions resource takes only the rows written since the last rebuild of `deletion` where a request was ever at `meta`, and since the last removal of an import (test `a_count_from_before_a_raise_is_not_given`).

Measured on the whole test corpus (167.4 M events, 9.5 M rows of `deletion`, 21.0 M of `current`; 4 threads, 256 MiB for one statement), a day of 36,284 requests and 509,266 events: the look 11 s of CPU, `deletion_targets` 17 s, `deletion_marked` 46 s in 7 parts. The first look, which takes all 7.1 M event ids: 427 s of CPU in 16 parts, 4 min 13 s. The look after a removal: 512 s of CPU in 8 parts, 12 min 35 s.

Questions: q-29. Needs: as `deletion` and `current`.

Release: v0.4

<a id="lists"></a><a id="list-span"></a><a id="follows"></a><a id="follow-span"></a><a id="mutes"></a>
### list_span: follows, follow_span and mutes

Which key an author named in a list, from when to when: the follows (kind 3) and the public mutes (kind 10000). One table answers the current state and the history, and three views read it: `bb.follows` and `bb.mutes` are its open rows, `bb.follow_span` is its history.

```sql
CREATE TABLE bigbrotr.list_span (
  kind       UInt16,           -- 3 follows, 10000 mutes
  target     FixedString(32),  -- a named key; 32 zero bytes on the row of a version itself
  author     FixedString(32),
  t_from     UInt64,           -- created_at of the first version of the span
  list       FixedString(32),  -- id of that version
  t_to       UInt64,           -- created_at of the first version after the span; 18446744073709551615: none, the span is open
  ins        UInt16,           -- insert day of the first version of the span
  tags_known UInt8,            -- 0: the version is stored at meta, so the keys that it names are not known
  written    UInt16,           -- the last insert day of the step that wrote the row
  gone       UInt8             -- 1: no such span any more, because a late version moved its start
) ENGINE = ReplacingMergeTree(written, gone) ORDER BY (kind, target, author, t_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.list_versions (   -- working table of the step (#changed-authors); not read by any surface
  kind       UInt16,           -- 3, 10000 or 10002 (write_relay_span)
  author     FixedString(32),
  now        UInt8,            -- 1: the state with every version; 0: the state before the insert days of the step
  created_at UInt64,
  id         FixedString(32),
  ins        UInt16,           -- insert day of the version
  tags_known UInt8,            -- 0: the version is stored at meta, so what it names is not known
  n          UInt32,           -- place among the versions of the author that hold; from 2147483650, two apart: one that holds for no time
  t_to       UInt64            -- created_at of the next competing version of the author; 18446744073709551615: none
) ENGINE = MergeTree ORDER BY (kind, author, now, n) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

**A span is unbroken.** The versions of an author are in the order of the current state ([data.md#current-state](data.md#current-state)); a row holds for a run of versions next to each other that all name the key, not for one version. A client that sends its whole list again for each new follow writes one new row and not one per follow. Measured on 1/64 of the authors of the test corpus, kind 3: 1,947,870 rows with one per version and key, 829,308 with one per span, 797,183 of them open. So the history costs 4% beside the current state (about 53 M rows for the test corpus and not 125 M, estimate, × 64), and one table holds both. Beside the spans each version has one row of its own with the zero key: it can never be a named key (no secp256k1 point has x = 0, because 7 is not a square modulo the field prime), it lies at the start of the key order of its kind, and it lets an empty list end every span of its author.

**The rules of a version** are those of `current`: the future rule (a version more than 86,400 s after its arrival does not compete) and the order at an equal `created_at` (the lowest id wins; the other version holds for no time: each key that it names has a row of its own, `t_to = t_from`). The arrival is the one that `current` reads, the `arrival` of `day_new` ([#day-job](#day-job)): each pair on its first insert day, and only the pairs known by the first insert day of the version. So an import that brings an earlier sighting on a later day changes neither table, and a version competes in both or in none, also one that comes again after its month was removed (`readded`). A key is valid with 64 hex digits, when it is not 32 zero bytes and not the author. Mutes are not subtracted from follows: a follow is what the author declared. The private part of a mute list is encrypted in `content` and is never read.

<a id="changed-authors"></a>**A day writes what it changed.** The step reads the versions of the authors with a new list in `day_new`, and no other author, and for them no row of `sightings`: `day_new` has the arrival of a new version, and an older one competes exactly when the table has the row of the version itself, because the arrival of a version never changes after its first insert day. So the rows that a day reads do not grow with the record (test `whole::a_day_reads_no_sighting_for_its_lists`). For these authors it makes two states of `list_versions`, the versions that compete with the time each one held: *now*, with every version up to the last day of the pass, and *before*, with those stored before its first day. The spans of both states come from one statement, which writes only the difference: a span that is new, a span that ends at another time, and with `gone = 1` a span that begins at another version now. So a version that arrives late, between two older ones, repairs the spans that it cuts, and the table equals a rebuild after each day (test `whole::changed_authors_equals_rebuild`). A read takes `FINAL`, or the newest `written` of a key. The authors go in parts of at most half of K rows, a row for each version and each tag, by the first bytes of their keys: each key that a list names is a group of its own, and of K rows the groups pass the half of the memory from which the engine writes to the disk (454 MiB, 1.2 M rows: 37 MB written and 1.8 µs of CPU a row; 0.6 M: nothing and 1.5 µs); a part that does not fit is cut between its lowest and its highest author ([#slice-cut](#slice-cut)), and one author between two of the keys that the lists name: a span is of one key, so no half cuts one, and the rows of the versions themselves go with the lowest half (test `harm::the_lists_of_one_author_are_cut`: a stranger can name more keys than the memory holds, 1,000 lists of 7,000 are 7 million). The versions of one author are not cut: 1,000,000 follow lists of one key pass at the memory of the smallest installation, 2,000,000 do not. A rebuild is the same step with every author and an empty *before*. It has to ask the record for the arrivals, but only of the few versions that one can refuse: those with a sighting more than 86,400 s before their `created_at`, which one read of three columns of `sightings` finds for all authors (`list_early.sql`), and those dated more than 86,400 s after the end of their insert day. No bound by the insert day can stand for that read: an imported sighting is years older than its insert day, and one that waited in a stopped writer is days older. A removal of lists from the record changes no author of a day: `maintain` rebuilds the table after a prune action that took events of its kinds, or their sightings, which give a version its arrival, or lowered marked events to `meta`, which takes the tags of a list ([#rebuild](#rebuild)), but not after `--author`, which takes the spans of its one author out itself; until then the day job leaves the table out, so no table that reads it counts a day by a list that is gone. `write_relay_span` keeps the lists of a month that was removed whole, so `prune --before` and `keep` ask for no rebuild of it ([#lists-of-removed](#lists-of-removed)). A richer row of a stored list is no new version either: its rebuild follows [A level raise](#level-raise). Tests `whole::days_add_up_to_a_rebuild`, `whole::a_refetched_list_has_its_keys`, `whole::a_prune_of_sightings_rebuilds_the_lists`, `whole::a_lowered_list_rebuilds_the_lists`.

```sql
-- list_versions of the authors of the pass; now: the state with every version up to {d2}, and 0 the one before {d1}
INSERT INTO bigbrotr.list_span
SELECT kind, target, author, t_from, list, if(is_now, to_now, to_before), ins, known, {d2}, NOT is_now
FROM (SELECT kind, target, author, t_from, list, any(fi) AS ins, any(tags_known) AS known, max(now) = 1 AS is_now,
             min(now) = 0 AS is_before, maxIf(t_to, now = 1) AS to_now, maxIf(t_to, now = 0) AS to_before
      FROM ({spans})      -- the runs of n next to each other, per kind, key, author and state, and a row per version
      GROUP BY kind, target, author, t_from, list)
WHERE NOT (is_now AND is_before AND to_now = to_before);
```

`ins` is the first insert day of a version, never a sighting time: `events.ins` never moves back, while `first_seen` moves back when an import adds an older sighting and does not exist with provenance `off`. So the graph at a past cut is the same when it is read again ([#rank](#rank)).

Followers gained and lost by key P in the window [t0, t1), for the author page:

```sql
WITH s AS (SELECT author, t_from, t_to FROM bigbrotr.list_span FINAL
           WHERE kind = 3 AND target = unhex({P:String}) AND t_from < t_to),
 v AS (SELECT author, t_from, t_to FROM bigbrotr.list_span FINAL
       WHERE kind = 3 AND target = toFixedString('', 32) AND t_from < t_to AND tags_known = 1)
SELECT (SELECT count() FROM s WHERE t_from >= {t0:UInt64} AND t_from < {t1:UInt64}
          AND (author, t_from) IN (SELECT author, t_to FROM v)) AS gained,      -- after a list that did not name it
       (SELECT count() FROM s WHERE t_to >= {t0:UInt64} AND t_to < {t1:UInt64}
          AND (author, t_to) IN (SELECT author, t_from FROM v)) AS lost;           -- before a list that does not
```

A follow is gained when a version names P and the version before it of the same author did not; the first list of an author is not a gain, because nothing tells when the author first followed. A follow is lost when the next version does not name P, an empty list included. A version at `meta` says neither: the follow before it is not lost, and the one after it is not gained. **Limit, stated wherever the table is used: only the versions that this installation stored count;** a version that no relay served is not known, and the spans before it hold longer. So it is with a version whose `created_at` month was removed ([#lists-of-removed](#lists-of-removed)).

Fixture (`graph::follow_span_equals_direct`): author A with three versions (B and C; then B and D with a duplicate, a value that is not hex, a self-follow and the zero key; then an empty list), author E with a version stored two days after its `created_at`, two versions of one author at the same `created_at`, a version at `meta`, a version dated in the future, and keys with no list (B, C, D). At the cuts 2026-11-10, 11-11, 11-12 and 11-13 the graph has 5, 5, 3 and 4 edges, each equal to a direct query on `events` and `sightings`.

Questions: q-22, q-27, q-81, q-82, q-86 (with `author_relay`), q-97. Needs: `lean` or `full` for kinds 3 and 10000. Measured on the test corpus: 50,676,158 current follows; followers per key p50 1, p90 48, p99 431, max 2,259,849. On a sample of it (a quarter of the events of three months) the table has 2.24 M rows and 92 MB, and the edges of the rank at a past cut are read in 0.4 s of CPU; the size of the whole corpus is not measured.

Release: v0.4 (first set)

<a id="write-relay-span"></a><a id="relay-list"></a>
### write_relay_span and relay_list

"R is a declared write relay of event E" means: the kind 10002 version of E's author that held at `created_at(E)` lists R with no marker or with the `write` marker (NIP-65). A version holds from its `created_at` to the `created_at` of the author's next stored version; the newest has no end. Every statement that a relay holds, lacks or is late on an event of an author reads this table: the event document (`write_relays`), the outbox check, the arrival delay of copies on a relay (`relay_lag`), "seen only here", selective absence and the order of the seed list. Nothing judges an old event against the author's current list. The table has the read relays of a version too, so the current lists are its open rows: `relay_list` is a view of the database `bigbrotr`, which `relay_declared`, `relay_list_stats` and `bb.relay_list` read.

```sql
CREATE TABLE bigbrotr.write_relay_span (
  pubkey     FixedString(32),
  url        String,          -- a relay of the version, canonical by the URL rules v1; '' on the row of the version itself
  marker     LowCardinality(String),  -- 'read', 'write', '' for both, or 'other': a text that NIP-65 does not know
  t_from     UInt64,          -- created_at of the version
  list       FixedString(32), -- id of the version
  t_to       UInt64,          -- created_at of the author's next competing version; 18446744073709551615: none
  tags_known UInt8,           -- 0: the version is stored at meta, so its relays are not known
  ins        UInt16           -- insert day of the version
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, url, marker, t_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE VIEW bigbrotr.relay_list AS
SELECT pubkey, url, if(l.marker = 'other', '', toString(l.marker)) AS marker FROM bigbrotr.write_relay_span AS l FINAL
WHERE t_to = 18446744073709551615 AND url != '';
```

The step is that of [#list-span](#list-span): the versions of the authors with a new list, in the two states of `list_versions`, with the same rules of a version. The table keeps one row per version and relay, and not one per span, because its reads ask for one instant of one author and a relay list is short. So a day writes the rows of the versions that are new, or that end at another time now; `ReplacingMergeTree` keeps the newer row, and a read takes `FINAL`. It reads only the new versions in the record: an older one, with its relays, is in the table itself, also after its month was removed.

<a id="lists-of-removed"></a>**The lists of a removed month stay.** A list holds until the next one, often for years, so what it says is of the events of the months after it. `prune --before` and `keep` copy its rows into `prune_stats` with those of the other statistics ([data.md#prune-stats](data.md#prune-stats)), the days go on from the rows that stand, and a rebuild puts the copy into `write_relay_span_next` before it reads the record (step 5 of [#rebuild](#rebuild)). The end of such a span is that of the author's next list of all of them. `list_span` has no such copy: a follow list of a removed month is in no row after its rebuild. Tests `whole::changed_authors_equals_rebuild`, `delays::a_list_holds_after_its_month_is_removed`.

Each URL of the `r` tags of a new version is in canonical form ([#relay-urls](#relay-urls)); one that the rules reject has no row, and two forms of one relay in a version have one, so `url` joins `relays.url` directly. A marker other than `read` or `write` is stored as `other`: NIP-65 does not know it, so it declares nothing for writing, and `relay_list` shows it as no marker; beside a tag with no marker it has no row. Every read of the write relays takes the markers `''` and `write`.

<a id="relay-urls"></a>**The URL rules read each different URL once.** The rules v1 are code of the program (`core::url`, [census.md#url-rules](census.md#url-rules)), so a URL passes through the process of `maintain`, and nothing else of a list does: the lists of one day of a large record have more rows than its memory holds ([config.md#shares](config.md#shares)). The step writes the different URLs that its events name into `relay_urls_part`, a table that it makes new and drops at its end; one of more than 8,192 bytes is left out, because the rules take 2,048 characters at most beside the spaces at its ends. The process reads them in their order, at most 20,000 and 512 KiB at a time (start values: a page takes about 20 times its bytes in the process, with the forms, which can be three times as long, and the statement that writes them), and writes the canonical form beside each one that the rules take. The step itself is then one statement for each part of the authors, with a merge join, which holds no table of URLs in memory. `deletion` does the same for the relay tags of kind 62. Measured, one author with 500,000 relays in 2,500 versions (2 threads, 456 MiB for one statement): 256 MiB. Tests `memory::a_day_stays_in_the_part`, `memory::full_pages_of_relays_stay_in_the_part`, `writes::write_relay_span_equals_versions`.

<a id="lists-of-one"></a>**One author can have more lists than the memory holds.** Each can name all the relays that fit an event, about 19,000, so 100 of them are 1.9 million rows of one author. The part of one author is therefore cut between two of the lists, in the order of `created_at` and id (`list_halves.sql`), down to one list; the spans were set before that, in `list_versions`, so a half writes the same rows. The statements that ask which list held at an instant do not read the relays of the others: `month_events` takes the lists in force in its slice, `relay_lag` and `relay_first` hold the last list before it and those that begin in it, one for each second, and `relay_declared` reads those of the two lists that it compares. Measured (454 MiB for one statement): 1,000 lists of 19,000 relays of one author on one day pass the day, the month, a rebuild and a prune. Tests `harm::the_lists_of_one_author_are_cut`, `harm::the_list_that_held_is_read_alone`, `delays::relay_lag_declared_only`.

The read, for author P, relay R and instant T (a `created_at`):

```sql
SELECT multiIf(countIf(url = '') = 0, 'unknown',        -- no_list: no stored version held T
               max(tags_known) = 0, 'unknown',          -- list_not_kept: the version is stored at meta
               countIf(url != '') > 0, 'yes', 'no') AS declared
FROM bigbrotr.write_relay_span FINAL
WHERE marker IN ('', 'write') AND pubkey = {P} AND t_from <= {T} AND {T} < t_to
  AND (url = '' OR url IN (SELECT url FROM bigbrotr.relays
                           WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) = {R}));
```

The answer is `yes`, `no` or `unknown` with one reason: `no_list` or `list_not_kept`. The read maps `url` through `relays` and the relay map, so a URL that is an alias counts for its canonical relay. **Limit, stated wherever the table is used: only the kind 10002 versions that this installation stored count.** A version that no relay of the installation served is not known, and the version before it then holds longer than it did. Questions: q-36 (the event page), q-42, q-66, q-86, q-38. Needs: `lean` or `full` for kind 10002; a version at `meta` makes its span `unknown`. Measured on the test corpus: 4,977,293 relays in the current lists; 3,963,703 stored kind 10002 versions of 1,881,571 authors, with 8,065,427 write relays (DuckDB). Size, build time and read time of this form not measured.

Release: v0.4 (first set)

<a id="author-relay"></a>
### author_relay

```sql
CREATE TABLE bigbrotr.author_relay (
  pk8 FixedString(8), relay UInt32, ins UInt16,
  restricted UInt8,                      -- 1: the pairs of the restricted kinds
  n   UInt64                             -- new (event, relay) pairs of this author
) ENGINE = ReplacingMergeTree PARTITION BY restricted ORDER BY (pk8, relay, ins, restricted)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.author_relay
SELECT toFixedString(substring(pubkey, 1, 8), 8) AS pk8, relay, mi, has({restricted}, kind) AS of_party, count()
FROM bigbrotr.day_pairs               -- the author of each pair is in day_pairs: no join, no key set
WHERE mi BETWEEN {d1} AND {d2} AND readded = 0 AND kind NOT IN bigbrotr.one_time_kinds   -- authors only
  AND pubkey != toFixedString('', 32)                             -- a pair with no body row has no author
GROUP BY pk8, relay, mi, of_party;
```

The pairs of the restricted kinds have rows of their own in a partition of their own, so that the row policy of a reader without a token leaves them out and its read costs the same whatever the author has ([data.md#restricted-partition](data.md#restricted-partition)); every other read sums both. The author comes first in the key because the main read is "relays of an author"; "authors of a relay" was measured fast enough on this key. Pairs of events of one-time keys are left out, so every `pk8` is an author ([README.md#vocabulary](README.md#vocabulary)). `bb.author_relay` gives beside the events of each (author, relay) its `first_insert_day`, the smallest `ins` of the key, at no cost: a first sighting time in milliseconds per (author, relay) would more than double the table, from 3.4 B to about 8 B a row (+1.6 to 2.3 GB on the 390.3 M rows of the test corpus, estimate from the measured bytes of `first_seen`), and is not kept. Questions: q-40, q-42, q-80 (by relay), q-86. Needs: provenance `all`. Measured (on the earlier definition, with the kind 1059 pairs): 390.3 M rows, 1.34 GB; 2.97 s per day; rebuild 704.7 s, 40.0 GB; relays of an author 4–5 ms (direct 68 ms); distinct authors of a large relay 0.14 s (direct 130.5 s). The author of each pair comes from `events` in the day pass, one slice at a time (188 M rows read on the replay day, measured on the first design, where this step read them).

Release: v0.4 (first set)

<a id="relay-declared"></a>
### relay_declared

For each relay: how many of the (event, relay) pairs of its authors come from authors that list the relay in their current kind 10002 (any marker). The author document gives it beside each relay that holds the author's events: a low share says that other people's clients send them there, as to an aggregator, or to an inbox relay that NIP-65 clients write replies to ([api.md#res-author](api.md#res-author)).

```sql
CREATE TABLE bigbrotr.relay_declared (
  relay    UInt32,          -- canonical
  events   UInt64,          -- (event, relay) pairs of authors on this relay, from author_relay
  declared UInt64,          -- of them, the pairs of authors whose current kind 10002 lists the relay
  authors_seen UInt64,      -- authors with an event seen on this relay (author_relay)
  declared_authors UInt64   -- of them, the authors whose current kind 10002 lists the relay
) ENGINE = MergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

<a id="declared-by-day"></a>**A day adds what its authors change.** The four numbers of a relay are sums over the authors, and a day changes the part of few of them: those with a new pair in `author_relay`, and those with a new list. So a run writes `relay_declared_next` from the rows that stand and, for the authors of the insert days since the last one of the table, what they give now less what they gave then; an exchange puts it in place. Both come from the insert days in the two tables: the pairs with `ins` up to a day, and as the current list of that day the newest version with `ins` up to it. The statement `crates/jobs/sql/relay_declared.sql` goes over the authors, in halves where one does not fit ([#slice-cut](#slice-cut)), into `relay_declared_part`, and `relay_declared_sum.sql` adds up. It counts every author, in parts of 8 K pairs (start value), in a rebuild and in three more cases, for which the table needs no rebuild:

- after a run that stopped between the exchange and its checkpoint. The table can hold the day already, so its state is `failed` from before the exchange to the checkpoint;
- after a rebuild of `author_relay` or `write_relay_span`, whose rows of earlier days can be others then. The `epoch` of both is kept with the table (the position `sources:relay_declared` of the jobs), as it is for `relay_lag` and `relay_first` ([#moved](#moved)). None is kept of a count beside such a rebuild or before it: `epoch` has its number from its start on, and the rows are still the old ones. Tests `writes::relay_declared_beside_the_rebuild_of_its_source`, `moved::lists_that_wait_for_their_rebuild`;
- after a removal of an author, which takes the rows of the author out of both tables with no rebuild ([data.md#stays-removed](data.md#stays-removed)). What the author gave stands in the table until that count, and an author who writes again would count twice. The number of the removals that had ended when the count began is kept beside the two `epoch`. Test `prune::a_removed_author_who_writes_again_counts_once`.

Measured on drawn rows (90.6 M pairs of 1.5 M authors, 18 M rows of lists; ClickHouse 26.8.73, 4 threads, a limit of 763 MiB, a loaded host): a day with 15,000 authors takes 7.2 CPU s and 134 MiB, one with 270,000 authors 19 CPU s and 560 MiB, and a part of the whole count with 5.7 M pairs 2.0 CPU s and 318 MiB. Test `writes::relay_declared_by_the_authors_of_a_day`.

`declared / events` is the declared share of a relay. `authors_seen` is the authors with an event seen on the relay, and `declared_authors` those of them whose current list names it; the authors that declare a relay, seen there or not, are in `relay_list_stats` ([#relay-list-stats](#relay-list-stats)). Questions: q-42, q-113. Needs: provenance `all`, `lean` or `full` for kind 10002. `pk8` collisions are as in `author_relay`.

Release: v0.4 (first set)

<a id="delay-first"></a>
### delay_first

```sql
CREATE TABLE bigbrotr.delay_first (
  month UInt32, kind UInt16,
  b     Int8,             -- -1: first live arrival before created_at; 0: same second; i: 2^(i-1) <= delay < 2^i s
  late  Enum8('no' = 0, 'unclassified' = 1, 'sync' = 2, 'backdated' = 3),
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, b, late, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.delay_first_part (   -- #parts
  month UInt32, kind UInt16, b Int8, ins UInt16,
  relay UInt32, minute UInt32, second UInt64,   -- a late one: fa_address, the UTC minute of the arrival, created_at; else 0
  n UInt64
) ENGINE = MergeTree ORDER BY (ins, relay, minute) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- one slice
INSERT INTO bigbrotr.delay_first_slice
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(delay < 0, toInt8(-1), delay = 0, toInt8(0), toInt8(floor(log2(delay)) + 1)) AS b, fi AS ins,
       if(delay >= 3600, address, 0) AS relay, if(delay >= 3600, intDiv(arrived, 60), 0) AS minute,
       if(delay >= 3600, created_at, 0) AS second, count()
FROM (
  SELECT n.created_at AS created_at, n.kind AS kind, n.fi AS fi, e.fa_address AS address, e.arrived AS arrived,
         if(created_at > arrived, -1, toInt64(arrived - created_at)) AS delay
  FROM (
    SELECT created_at, id, kind, fi FROM bigbrotr.day_new
    WHERE created_at BETWEEN {a} AND {b}
      AND readded = 0 AND kind != 1059
  ) AS n
  INNER JOIN (
    SELECT created_at, id, x, fa_address, toUInt64(toUnixTimestamp(assumeNotNull(fa))) AS arrived FROM bigbrotr.day_events
    WHERE created_at BETWEEN {a} AND {b}
      AND fa IS NOT NULL
  ) AS e ON e.created_at = n.created_at AND e.id = n.id AND e.x = n.fi)
GROUP BY month, kind, b, ins, relay, minute, second;

-- then each insert day {d} of delay_first_part
INSERT INTO bigbrotr.delay_first_next
WITH
  toDateTime64(toDate({d}), 3, 'UTC') AS day_from,
  burst AS (
    SELECT relay, minute FROM bigbrotr.delay_first_part WHERE ins = {d} AND minute != 0
    GROUP BY relay, minute HAVING sum(n) >= 20),
  alone AS (
    SELECT DISTINCT second, kind, relay FROM bigbrotr.delay_first_part
    WHERE ins = {d} AND minute != 0 AND (relay, minute) NOT IN burst
      AND NOT has({restricted}, kind)),
  walks AS (
    SELECT relay AS r, t_from, t_to,   -- the address
           JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept,
           -- with a list of kept kinds, the skipped ones are the kinds between its runs
           if(JSONHas(filter, 'kept'),
              arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1, kept), 0),
                                                    arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           arrayDistinct(arrayFilter(x -> t_from <= x AND x < t_to,
                                     JSONExtract(filter, 'saturated',
                                                 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second)) AS full
    FROM bigbrotr.sessions FINAL
    WHERE method IN ('req', 'neg') AND status != 'open' AND ins < {d} AND t_from < t_to),
  covered AS (
    SELECT DISTINCT second, kind, r AS relay
    FROM (
      SELECT second, kind, r, arrival,
             sum(step) OVER (PARTITION BY skipped ORDER BY second, arrival) AS every,
             sum(step) OVER (PARTITION BY skipped, r ORDER BY second, arrival) AS own
      FROM (
        -- a window begins and ends, and a saturated second is a gap in it
        SELECT r, skipped, end.1 AS second, end.2 AS step, 0 AS arrival, 0 AS kind
        FROM walks
        ARRAY JOIN arrayConcat([(t_from, 1), (t_to, -1)], arrayMap(x -> (x, -1), full),
                               arrayMap(x -> (x + 1, 1), full)) AS end
        UNION ALL
        SELECT relay, skipped, second, 0, 1, kind
        FROM alone CROSS JOIN (SELECT DISTINCT skipped FROM walks) AS notes
        WHERE NOT arrayExists(k -> kind BETWEEN k.1 AND k.2, skipped)))
    WHERE arrival = 1 AND every > own)
SELECT month, kind, b, late, {d}, sum(n)
FROM (
  SELECT month, kind, b, n,
         multiIf(minute = 0, 'no', (relay, minute) IN burst, 'sync', (second, kind, relay) IN covered, 'backdated',
                 'unclassified') AS late
  FROM bigbrotr.delay_first_part
  WHERE ins = {d})
GROUP BY month, kind, b, late;
```

From `day_new` joined with `day_events`: the first live arrival minus `created_at` of each new event, in whole seconds. A `created_at` up to 2^64 − 1 is compared before the subtraction, so a date that far in the future is −1 and not a delay. Only local sightings (`src = 0`) of method `live` (and `live_auth`) count: a `req`, `neg` or `import` time says when BigBrotr asked or what an archive wrote, and a time from another installation is not an arrival here ([data.md#sightings](data.md#sightings)). A new event without a live sighting has no delay and is not in the table. Kind 1059 is left out: NIP-59 sets the `created_at` of a wrap up to 2 days in the past by design of the protocol, so its delay says nothing. Every surface shows the table by kind.

**Late first live arrival.** An arrival with a delay of at least 1 h (start value) is a late first live arrival. A late arrival has three common causes that are not backdating: NIP-59 dates, a rebroadcast or relay sync of old events that this installation never stored, and history coverage that is partial. So `late` classes it, in this order:

- `sync`: the address of the first live arrival (`fa_address`) delivered at least 20 late first live arrivals of the insert day in the same UTC minute (start values): a burst of old `created_at` values is a sync or a rebroadcast.
- `backdated`: a history session of another address covered `created_at(E)` for its kind, outside a saturated second, on an insert day before that of E, so before E arrived anywhere. That relay was asked for E's time and did not have E: the event was signed with a `created_at` before it existed on that relay. E is new on day *d*, so no relay had a sighting of E before that day. A session of day *d* that ended before the arrival is not used. An event of the restricted set ([collect.md#restricted](collect.md#restricted)) is never `backdated`: no session proves that a relay did not have it.
- `unclassified`: the rest.

**The sessions of a class.** The day job and a rebuild both read `sessions`, which are never pruned, up to the insert day before *d*. `coverage_span` holds the same windows, but only as of its own last day: a second run of day *d*, or one after the coverage step, would find the sessions of day *d* too, give an event another class and add a second row for it, because `late` is in the key ([#replay](#replay)). A session gives the ends of its window, with a gap of 1 s at each saturated second, and a running sum over these ends counts the windows that hold a second, per set of skipped kinds: of every address, and of that of the arrival. The table counts by address and not by canonical relay, so another relay map moves no event from its class ([#moved](#moved)). The event is covered when the first count is above the second. A plain join of the late arrivals with the sessions compares each pair: 100 arrivals took 4.7 s, so 100,000 more than an hour (estimate).

**Limit: a rebuild counts a burst without its removed events.** After a removal of whole months, a rebuild copies the rows of these months, and the late arrivals of the other months get their class from the record as it is. A burst of 20 with 10 events in a removed month then has 10, and these are `backdated` or `unclassified`, no longer `sync`: the record cannot say that there were more. The day job gives a class once, so without a rebuild nothing changes.

`b = -1` is a first live arrival before `created_at`: the event is dated in the future of its arrival. Questions: q-32, q-67 (late first live arrival by class: large b; future: b = -1). Needs: provenance `all`. Measured (on the earlier definition, without `late`): 0.65 MB; 0.03 s per day; all months 10 ms (direct 20.6 s). Rebuild about 46 s (estimate), and the classes of each insert day with an arrival: about 20 minutes for 365 days at the 2,000,000 sessions below (estimate). Measured on synthetic rows (ClickHouse 26.8.73.10, 4 threads, a host at a load of 60): a slice of 400,000 new events in 0.4 to 1.0 s, 85 MiB; the classes of a day with 100,000 late arrivals against 2,000,000 closed sessions of 5,000 relays in 3.1 to 3.6 s, 406 MiB, and equal to the plain join on three random sets of 70 sessions and 6,000 arrivals.

Release: v0.5

<a id="relay-lag"></a>
### relay_lag

```sql
CREATE TABLE bigbrotr.relay_lag (
  relay UInt32, month UInt32,
  b     Int8,             -- 0: lag < 1 ms; i: 2^(i-1) <= lag < 2^i ms, lag = first live arrival on this relay − first live arrival anywhere
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- one slice; relay_lag_part has the columns of the table (#parts)
INSERT INTO bigbrotr.relay_lag_slice
WITH lists AS (  -- by author and insert day the last list before the slice and those that begin in it, one for each second
  SELECT pubkey, day, l.1 AS t_from, l.2 AS list
  FROM (
    SELECT pubkey, day, maxIf(t_from, t_from <= {a}) AS since,
           arrayJoin(arrayFilter(l -> l.1 >= since, groupArray((t_from, list)))) AS l
    FROM (
      SELECT l.pubkey AS pubkey, d.day AS day, l.t_from AS t_from, min(l.list) AS list
      FROM bigbrotr.write_relay_span AS l
      INNER JOIN (
        SELECT DISTINCT pubkey, mi AS day FROM bigbrotr.day_pairs
        WHERE created_at BETWEEN {a} AND {b} AND mi BETWEEN {d1} AND {d2} AND ll = mi
      ) AS d ON d.pubkey = l.pubkey
      WHERE l.url = '' AND l.ins <= d.day AND l.t_from <= {b}
        AND l.pubkey IN (  -- by the key of the table: the join alone reads every author
          SELECT pubkey FROM bigbrotr.day_pairs
          WHERE created_at BETWEEN {a} AND {b} AND mi BETWEEN {d1} AND {d2} AND ll = mi)
      GROUP BY pubkey, day, t_from)
    GROUP BY pubkey, day))
SELECT p.relay AS relay, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month,
       if(p.lag = 0, toInt8(0), toInt8(floor(log2(p.lag)) + 1)) AS b, p.mi AS ins, count()
FROM (
  SELECT p.created_at AS created_at, p.relay AS relay, p.pubkey AS pubkey, p.mi AS mi,
         dateDiff('millisecond', e.fl, p.fl) AS lag
  FROM (
    SELECT created_at, id, relay, pubkey, mi, assumeNotNull(fl) AS fl FROM bigbrotr.day_pairs
    WHERE created_at BETWEEN {a} AND {b}
      AND mi BETWEEN {d1} AND {d2} AND ll = mi AND readded = 0
  ) AS p
  INNER JOIN (
    SELECT created_at, id, x, assumeNotNull(fl) AS fl FROM bigbrotr.day_events
    WHERE created_at BETWEEN {a} AND {b}
  ) AS e ON e.created_at = p.created_at AND e.id = p.id AND e.x = p.mi
) AS p
ASOF INNER JOIN lists AS l ON l.pubkey = p.pubkey AND l.day = p.mi AND l.t_from <= p.created_at
WHERE p.created_at < 18446744073709551615  -- the end of the newest list
  AND (l.list, p.relay) IN (
    SELECT w.list, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)
    FROM bigbrotr.write_relay_span AS w INNER JOIN bigbrotr.relays AS r ON r.url = w.url
    WHERE w.marker IN ('', 'write') AND (w.pubkey, w.list) IN (SELECT pubkey, list FROM lists))
GROUP BY relay, month, b, ins;

INSERT INTO bigbrotr.relay_lag_next
SELECT relay, month, b, ins, sum(n) FROM bigbrotr.relay_lag_part GROUP BY relay, month, b, ins;
```

The statistic is named "arrival delay of copies on R, measured from this host". Clients send events to relays, and some relays copy events from others, so a copy that reaches R late was sent late by the author's client, sent again by someone, or copied from another relay: the lag does not say which. So the table counts only the pairs whose author declares R as a write relay at `created_at` ([#write-relay-span](#write-relay-span)): the copies that the author's client is expected to send to R. A version that names two addresses of R counts the pair once. <a id="lists-by-day"></a>**The list of a pair is one that was stored by its insert day**: the last version before `created_at` among those with `ins` up to the first insert day of the pair, at an equal `created_at` the one with the lowest id. A list that history brings later says nothing of the pairs before it. So the day job, a rebuild and the repair after another relay map ([#moved](#moved)) count a pair by the same list, and the answer at an earlier `as_of` stays as it was. A list of a removed month counts as before ([#lists-of-removed](#lists-of-removed)). A slice reads the lists of its own authors, by the key of `write_relay_span` (test `delays::a_day_reads_the_lists_of_its_authors`). The lag is in milliseconds, from the first local live arrival anywhere to the first local live arrival on R, as in `delay_first`: a pair whose first sighting on day *d* has no `live` row is not in the table. It holds the network distance from this host to each relay, and only relays with a live socket enter it ([collect.md#relays](collect.md#relays)). The lag of a pair is fixed on the day the pair is new; a later, earlier live arrival on another relay does not change it. Questions: q-66. Needs: provenance `all`, `lean` or `full` for kind 10002. Measured (on the earlier definition, in whole seconds over every pair): 19 MB; 1.62 s per day; one month 5 ms (direct 4.1 s). Rebuild about 400 s (estimate). Measured on drawn rows (ClickHouse 26.8.73, 4 threads, a limit of 763 MiB, a loaded host): a slice of 2.0 M pairs of 200,000 authors with a `write_relay_span` of 18 M rows in 2.3 s, 509 MiB; the same slice of `relay_first` in 2.1 s, 562 MiB. At a limit of 454 MiB that slice is cut ([#slice-cut](#slice-cut)): its two halves end at 453 and 425 MiB, those of `relay_first` at 454 and 449 (tests `delays::a_join_over_the_limit_is_cut`, `first::relay_first_over_the_limit_is_cut`). A slice of 500 pairs of 50 authors reads 0.45 M rows, that of `relay_first` 0.05 M.

The measurements of `delay_first` and `relay_lag` were taken on the test corpus over all sightings, before the live-only rule; they are an upper bound of the cost. With the rule both tables are empty on the test corpus: its `first_seen` values are crawl times, not arrivals, and a row with method `import` is never an arrival ([data.md#import](data.md#import)). The `fo` and `fl` columns add two nullable timestamps per row to the working tables (cost not measured).

Release: v0.5

<a id="removal-causes"></a>
### Removal causes

A relay may drop events that the NIPs let it drop: an older version of a replaceable or addressable event (NIP-01), an event its author deleted (NIP-09) or vanished (NIP-62), an expired event (NIP-40), and every event past its retention. So every statistic that counts a copy that is gone (a `gone` transition, or an id below a `retention` horizon, [data.md#transitions](data.md#transitions)) classes it by cause. The statistics job computes the cause from the record, the first that holds, in this order:

| Cause | When |
|---|---|
| `retention` | the id is below a horizon of the relay, or of its kind there, that says something of it ([data.md#transitions](data.md#transitions), "Horizon"): not of a kind that its audit did not ask, nor of a replaced version |
| `superseded` | the event is a version of a replaceable kind (0, 3, 10000 to 19999) or an addressable kind (30000 to 39999, with its `d` tag), and not the current one: `current` holds a winner after (`created_at`, id) of the event, or the event is dated more than 86,400 s after its arrival, so it never wins ([data.md#current-state](data.md#current-state)) |
| `deleted` | a kind 5 of the same author names the id (`e`), and the event is no kind 5 itself; or it names the coordinate (`a`) of a replaceable or addressable event, with a `created_at` at or after the event's; or a kind 62 of the author, at or after the event, is scoped to `ALL_RELAYS` or to any address of this relay (`deletion`); or the event is a kind 62 itself |
| `expired` | the event has an `expiration` tag (NIP-40) that is not after the end of the audit session (`ended`): a relay can have dropped it while the session ran ([data.md#two-times](data.md#two-times)) |
| `unexplained` | the rest |

Only `unexplained` is called loss, used to sort relays, or summed into a share. The other causes are behaviour that the NIPs allow, and the surfaces show them as removals by cause. A cause is fixed on the day the job classes the row; a deletion or a newer version stored later does not change an old row. The audit writes no `gone` row for a version that the record already knows as replaced ([collect.md#audit](collect.md#audit)), so `superseded` names a copy whose newer version came after the audit. The rule reads `current` and `deletion` as of the day of the step, and holds at every level: `meta` keeps the tags `d` and `expiration` ([data.md#levels](data.md#levels)). The cause `deleted` needs kinds 5 and 62 at `lean` or `full`; below that such a copy counts as `unexplained`, and the surfaces give no number of `deleted` ([#not-known](#not-known)). Restricted kinds have no `gone` row ([collect.md#restricted](collect.md#restricted)).

The classification is one view of the database `bigbrotr`, `event_causes` ([data.md#views](data.md#views), "Helper views"): for each event of a range, whether a newer version is stored, whether its author deleted it, and when it expires. It names its source of bodies as a parameter: `events`, or `month_bodies`, the copy that a run of a month makes. The fill of `month_events` reads it for every event of the month ([#month-events](#month-events)), and with the sightings that it reads at once it finds the cause of each removal in force. `gone_causes` puts it on the `gone` rows of a day, for `relay_removal_month`. The relays that an author vanished from are of a pair of an author and a relay, so they are no column of the view: one request can name every relay, and an author can have many events. Each of the two joins them to its pairs, from the view `vanish_relays`, which has one row for each relay that a request names. `bb.presence` says the same rule for its one event, by the keys of `current` and `deletion`: through the view a read cost twice as much, all of it planning (measured on a fixture, ClickHouse 26.8.73.10: 45 subqueries before the causes, 142 with the view, 57 by key; 0.20, 0.60 and 0.21 s of CPU). `removal_causes_equal_direct` holds the two equal, case by case:

```sql
SELECT created_at, id, relay, at, ins, session, kind, cause  -- relay: canonical; one row per gone row
FROM gone_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String},    -- the range of created_at and id
                 d1 = {d1:UInt16}, d2 = {d2:UInt16})                                -- the insert days
```

It reads the winner of the coordinate from `current` by its whole key, and the requests from `deletion`: by the 32 bytes of the id (`e`) and by the coordinate (`a`), each with the author of the event, and by the author (`v`) for each relay in the scope. So a statement holds of an author with millions of addresses, and of a target that as many other keys named, only what is of its events (test `overlap::an_author_with_many_addresses_fits`). A scope names a relay by any of its addresses, through the relay map. A stranger writes it, up to the size of an event, so it can name the whole registry: no reader of `deletion` compares it with each relay or keeps its text as a key. The names become rows that join the registry by `url`, and where a statement tells requests apart it holds the hash of the scope (test `overlap::a_request_that_names_the_registry_fits`). The same author made the event and the request. `retention` is no cause of a `gone` row: such a copy is in a `retention` row. An event with no stored body, or of a restricted kind, has no row.

What counts as replaced or deleted follows [data.md#current-state](data.md#current-state):

- Only a replaceable or addressable kind has a coordinate. An `a` tag `1:<pubkey>:` names no event.
- A request against a kind 5 has no effect (NIP-09), so it is no cause for a relay that drops a kind 5. A kind 62 has a cause on every relay: NIP-62 says only that relays "MAY store" it "for bookkeeping".
- A version that `current` does not hold is not superseded by that alone: `current` also lacks one that no day pass has read yet. A version that never wins is found by its own dates: its arrival is its first sighting, but not one on the pseudo relay of an import, and at the latest the end of its insert day. The older version that it replaced on a relay stays the current one here, so a copy of that one that is gone counts as `unexplained`.

Test `removal_causes_equal_direct` (v0.5, [code.md#integration](code.md#integration)): a fixture relay drops a superseded kind 0 version, an addressable version, an event deleted by `e` and one by `a`, versions dated more than a day after their arrival, beside an older one, alone, and with no sighting (`superseded`), one dated a day after it (`unexplained`), an event that a kind 5 of another author names (`unexplained`), a note of an author whose request names the coordinate `1:<pubkey>:` (`unexplained`), a kind 5 that a kind 5 names (`unexplained`), a kind 62 for another relay (`deleted`), an addressable event newer than the `a` request that names its coordinate (`unexplained`), an event of an author who vanished for that relay and one for another relay, an expired event, one deleted by `a` and one expired that are stored at `meta`, an event deleted by `e` whose id ends with a zero byte, one event with no cause, and one gone on an alias address (counted for its canonical relay); each row gets its cause, and the counts of `relay_removal_month` equal this query run directly, with `audited` from two passes over the same windows on two days counted once.

Release: v0.5

<a id="relay-removal-month"></a>
### relay_removal_month

```sql
CREATE TABLE bigbrotr.relay_removal_month (
  relay    UInt32,          -- canonical
  month    UInt32,          -- YYYYMM of the start of the audit (at), also for audited
  w_month  UInt32,          -- YYYYMM of the created_at window that the rows fall in
  ins      UInt16,          -- the insert day of the audit
  retention UInt64, superseded UInt64, deleted UInt64, expired UInt64,
  unexplained UInt64,       -- ids gone, by removal cause (#removal-causes)
  back     UInt64,          -- back transitions
  audited  UInt64           -- ids that one audit pass of this day compared in this window
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, w_month, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The step of day *d* writes, per canonical relay and `created_at` window month: the `gone` rows of the transitions of insert day *d*, each counted under its cause ([#removal-causes](#removal-causes)); the `n` of the `retention` rows of day *d* under `retention` (window month: that of `t_from`); the `back` rows of day *d*; and `audited`, the ids of one pass over the window: the sum of `compared` over the parts of the pass, the `ok` audit sessions (`neg`, `compared > 0`) of the relay with a written window in that month. The parts go down the month, so one that reaches above the bottom of the part before it begins the next pass. A pass whose parts have two insert days counts on each of them with all of its parts so far, so the last day has the whole pass; of two passes that have a part on day *d* the larger one counts.

**The audited denominator counts ids, not comparisons.** The audit visits months younger than 30 days once a day and older months once a week ([collect.md#scheduler](collect.md#scheduler)), so a sum of `compared` over a month would count one id about 30 times or about 4 times, by the age of the relay's data. The view takes, per relay, period and window month, the largest `audited` of the period (one pass), and sums that over the window months:

```sql
CREATE VIEW bb.relay_removal_month AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_removal_month') AS done
SELECT r.url AS relay, t.month AS month, t.retention AS retention, t.superseded AS superseded, t.deleted AS deleted,
       t.expired AS expired, t.unexplained AS unexplained, t.back AS back, t.audited AS audited,
       if(t.audited = 0, NULL, t.unexplained / t.audited) AS unexplained_share, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, toDateOrZero(toString(m * 100 + 1)) AS month, sum(retention) AS retention, …, sum(pass) AS audited
      FROM (SELECT relay, month AS m, w_month, sum(retention) AS retention, …, max(audited) AS pass
            FROM bigbrotr.relay_removal_month FINAL WHERE ins <= done GROUP BY relay, m, w_month)
      GROUP BY relay, m) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay;
```

"Unexplained removals" of a relay in a month is `unexplained`, always shown with `audited` as its denominator, and `unexplained_share` is the only share; the surfaces sort on it. A relay with `audited = 0` (a paged relay: its `gone` rows come from the sampled spot checks of its walks, at most 20 ids per check and month, [collect.md#audit](collect.md#audit); or a relay that the audit never reached) reads "not asked again yet", never a share: its counts by cause are shown as counts. `retention` is shown beside the NIP-11 `retention` that the relay declares, which the census extracts ([census.md#checks](census.md#checks)). Events of a kind in the `restricted` set never count, in any session ([data.md#transitions](data.md#transitions)). Questions: which relays stop serving events they had, by cause (product question; no catalogue number). Needs: provenance `all` and the audit. Not measured. Open: its size per event and the time of its day step are measured in the audit round of [../EXIT.md#v1.0](../EXIT.md#v1.0) row 15, the first live audit data.

Release: v0.5

<a id="overlap"></a>
### overlap

```sql
CREATE TABLE bigbrotr.overlap (
  r1 UInt32, month UInt32, r2 UInt32,
  n  UInt64,              -- events held by both (r1 = r2: events of the relay)
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (r1, month, r2)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
-- each pair is stored in both directions, so a read by one relay hits the key;
-- one row r1 = r2 per relay of the stored set holds its events of the month
```

Built by the monthly job ([#monthly](#monthly)). A run writes every pair both ways, and one row per relay of the stored set with `r1 = r2`, where `n` is the events of that relay. `bb.overlap` publishes, per pair and month (rows with `r1 ≠ r2`), the columns `month, relay_a, relay_b, shared, events_a, events_b, jaccard, a_in_b, b_in_a, as_of`: `shared` the n of the pair, `events_a` and `events_b` the events of r1 and of r2, the Jaccard index n / (events(r1) + events(r2) − n), and the containment of r1 in r2, `a_in_b` = n / events(r1), and of r2 in r1, `b_in_a` = n / events(r2). It takes events(r) from the row `r1 = r2 = r` of the same run. Why not from `relay_day`: the pairs are counted as of the `as_of` of the run. After the roll-up, `relay_day` with `ins ≤ as_of` is not exact when `as_of` is not a month end ([#roll-up](#roll-up)), and without the `ins` filter it counts pairs that came after the run. Then a relay could fall under the 0.99 threshold against its own stored pairs. The `r1 = r2` rows also keep the stored set, so a relay of the 1,000 that shares no event is still a group of one. They add at most 1,000 rows per month.

```sql
-- once per run of month M: {top}, the stored set: the relays with the most events in M; a tie goes to the lower id
SELECT relay FROM bigbrotr.relay_day FINAL
WHERE multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day)) = {M} AND ins <= {d}   -- M is a partition value
GROUP BY relay ORDER BY sum(n) DESC, relay LIMIT {top_relays};      -- 1,000 (#monthly)

-- month M (monthly job): the events that two relays of the stored set share, each pair both ways, and one row per relay
-- of the set with r1 = r2 and n = its events
INSERT INTO bigbrotr.overlap_next
SELECT r1, {M} AS month, r2, count() AS n, {d} AS as_of
FROM (SELECT rs, r1                           -- each pair both ways, and (r, r)
      FROM (SELECT arrayFilter(r -> r IN {top}, copies.relay) AS rs FROM bigbrotr.month_events)
      ARRAY JOIN rs AS r1)
ARRAY JOIN rs AS r2
GROUP BY r1, r2
SETTINGS max_block_size = 8192;               -- an event on k relays has k x k pairs: a block holds 8,192 of them at most
```

The pairs come from the relays of each event, not from a join of the pairs with themselves: the join holds every pair of the month in memory (12.8 GB for the densest test corpus month, measured), and this form holds the cells of the result ([#monthly](#monthly)), at most 1,000,000. The two gave the same rows (test `overlap::overlap_equals_pair_join`). A block carries the relays of its events, at most 8,192 lists of 1,000 ids. One array of all pairs of an event has no such bound: 8,192 events on 120 relays are 118 M pairs at once, and the statement ended there for memory on a large installation (2.58 GiB). With the two joins 65,536 events on 200 relays each take 28 MiB, and 8,192 events on 400 relays 73 MiB (ClickHouse 26.8.73, measured; test `overlap::events_on_many_relays_fit`).

**Content groups.** Groups are not stored: the grouping is a parameter of the read. Two relays join one group only when each holds at least 0.99 of the other's events of the month (containment in both directions) and they share at least 10,000 events (start values); the groups are the connected components of these pairs, and a relay in no such pair is a group of one. The number of groups is "distinct content groups", and every answer states the parameters it used. One-way containment joins nothing: it is published per pair as "the events of R are also on X" (containment of R in X at least 0.99). Why: a small relay whose users' clients also write to a large relay, the normal case under the outbox model (NIP-65), is contained in that relay without any copy between the two; and one aggregator that contains many relays would join them all into one group through itself. Partial history coverage also makes a relay look contained, so a pair is read with the coverage of both relays. A read for a relay outside the 1,000 of the month runs the direct pair count for that relay and says so ([#monthly](#monthly)). Open: the default thresholds are set on the first months of live data. Questions: q-71, q-72. Needs: provenance `all`. Measured: top 1,000 over all months 27.6 MB one way; top 200 1.5 MB; equal to the bitmap method in every pair; a read is milliseconds. `overlap` keeps only its latest state per month (`as_of`), so a request with `as_of` gets `422 cut-not-kept` ([api.md#cut](api.md#cut)).

**The content groups query.** The groups are one `SELECT` over the `overlap` rows of M. The read of `/v1/stats/overlap` runs it with the thresholds of the request (`{group_containment}`, `{group_min_shared}`). The monthly job runs it with the start values (0.99 and 10,000) for `replication_month` ([#replication-month](#replication-month)). Nothing of it is stored: only the counts of `replication_month` are. A read with other thresholds changes the groups of that read only, never `replication_month`.

```sql
-- The content groups of month M: the connected components of the pairs contained both ways.
-- One row per relay of the stored set: relay, grp = the lowest relay id of its group.
WITH
p AS (SELECT r1, r2, sum(n) AS n FROM bigbrotr.overlap WHERE month = {M} GROUP BY r1, r2),  -- sums the slices
ev AS (SELECT r1 AS relay, n FROM p WHERE r1 = r2),                -- the stored set, events per relay
e AS (           -- the pairs that join a group, both ways, and each relay of the set with itself
  SELECT p.r1 AS a, p.r2 AS b FROM p
  INNER JOIN ev AS ea ON ea.relay = p.r1
  INNER JOIN ev AS eb ON eb.relay = p.r2
  WHERE p.r1 = p.r2 OR (p.n >= {group_min_shared}
    AND p.n / ea.n >= {group_containment} AND p.n / eb.n >= {group_containment})),
g AS (           -- ids[i]: the i-th relay of the set, by id; adj[i]: the positions of its partners and its own
  SELECT arrayMap(x -> x.1, s) AS ids, arrayMap(x -> x.2, s) AS adj
  FROM (SELECT arraySort(groupArray((a, nb))) AS s
        FROM (SELECT a, groupArray(i) AS nb FROM (SELECT a, dense_rank() OVER (ORDER BY b) AS i FROM e) GROUP BY a))),
f AS (           -- lab[i]: the lowest relay of the group of ids[i] in the pairs so far; at first each one is alone
  SELECT ids, arrayFold(
    (lab, nb) -> arrayMap(l -> if(has(arrayDistinct(arrayMap(j -> lab[j], nb)) AS met, l), arrayMin(met), l), lab),
    adj, ids) AS lab FROM g)    -- one step per relay: the groups that its partners are in become one
SELECT x.1 AS relay, x.2 AS grp FROM f ARRAY JOIN arrayZip(ids, lab) AS x
-- the read: distinct content groups = uniqExact(grp); a relay outside the stored set is a group of one
```

Why this method. The query keeps the whole state in one row: an array with one label per relay of the stored set, at first its own id. It takes the relays one after the other: the groups that the relay and its partners are in become one, under their lowest label. When a relay has had its step, it and all its partners have one label, and a later step changes equal labels together, so after the last relay two relays have one label exactly when a path of pairs joins them. The result is exact, not an estimate, and it needs no second pass over the pairs. Bound: one step per relay, at most 1,000, and each step passes once over the labels; the steps together join at most 999 groups.

<a id="no-recursion"></a>**No recursive statement.** No statement that runs in a workload with CPU slots ([flow.md#reader-limits](flow.md#reader-limits)) uses `WITH RECURSIVE`. The server runs each round of it in an inner pipeline while the outer one keeps its slot; when the slots are taken, the statement waits for itself until its time limit, and every other read of the workload waits too. Measured with 2 slots, as on a host with 4 cores (ClickHouse 26.8.73.10, 4 cores, 1,000 relays): a recursive form of this query stood in 3 of 3 runs on 500 groups of two, with no other statement beside it; the form above ended in 292 of 292 rounds of 6 at once over months of five shapes, each in at most 0.41 s, and in 63 of 63 rounds with 1 slot.

Measured on synthetic months of 1,000 relays at the start values (the same server, 2 slots, best of 3): one chain, with ids in order or scrambled, 0.04 s; 500 groups of two 0.04 s; two groups of 500 where each relay is paired with every other 0.19 s; one such group of all (999,000 rows) 0.26 s; at most 72 MB. Twelve such months, 4 at once as the read asks them: 0.3 s for groups of two, 1.8 s for one group of all. Real months have few qualifying pairs; their time is not measured.

Release: v0.4 (first set)

<a id="seen-only-here"></a>
### seen_only_here

```sql
CREATE TABLE bigbrotr.seen_only_here (
  relay    UInt32, month UInt32,                    -- canonical relay, created_at month
  declared Enum8('yes' = 1, 'no' = 2, 'unknown' = 3),  -- the author declares the relay at created_at (#write-relay-span)
  n        UInt64,                                  -- events of the month seen on this relay and on no other collected relay
  as_of    UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (relay, month, declared)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- month M (monthly job): the events with exactly one canonical relay, all sources
INSERT INTO bigbrotr.seen_only_here_next
SELECT copies.relay[1] AS r, {M} AS month,
       multiIf(list_known = 0, 'unknown',          -- no version of its time, or it is at meta
               has(write_relays, r), 'yes', 'no') AS declared, count() AS n, {d} AS as_of
FROM bigbrotr.month_events
WHERE length(copies.relay) = 1 AND NOT restricted      -- restricted kinds: served only to a party
  AND pubkey != toFixedString('', 32)                   -- an event with no body: no author to ask
GROUP BY r, declared;
```

The statistic is named "seen only here": events of the month seen on this relay and on no other collected relay of this installation. It says what this installation saw, not what the network holds:

- A copy can sit on a relay that is not collected, that refuses this installation, or that serves the event only to a party (the `restricted` kinds 4, 78, 1059 and 30078 are left out for this reason: a relay that serves them to anyone would get the credit for the relays that follow NIP-17 and NIP-78).
- For an old month, other relays may have held the event and dropped it past their retention before this installation asked. The surfaces print this for every month that ended more than 30 days (start value) before the cut.
- An event that every other relay refused (spam, for example) is seen only here too.

So the count is split by `declared`: whether the author declares this relay as a write relay at `created_at` (`yes`), does not (`no`), or no stored list version tells (`unknown`, [#write-relay-span](#write-relay-span)). It is always shown with its denominator: the view `bb.seen_on_no_other` adds `relays_covered`, `relays_collected` and `weighted_share` for the month in their kind-less form ([#coverage](#coverage)) ("on no other relay among 1,301 relays that covered 2026-11"), and below `low_coverage_ratio` its `low_coverage` is true and the surfaces mark it "low coverage". It is never hidden. A list version stored after the run of a month changes `declared` at the next run of that month. Questions: q-38. Needs: provenance `all`. Not measured (the daily form of the earlier definition: all months 6 ms, direct 35.6 s, measured).

Release: v0.4 (first set)

<a id="replication-month"></a>
### replication_month

```sql
CREATE TABLE bigbrotr.replication_month (
  month UInt32, kind UInt16,
  count_by Enum8('held_at_last_audit' = 1, 'content_groups' = 2),
  k     UInt32,           -- relays (held_at_last_audit) or distinct content groups (content_groups) that hold the event
  n     UInt64,           -- events
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, kind, count_by, k)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

Built by the monthly job ([#monthly](#monthly)), beside `replication`, which counts "relays seen holding at any time" ([#replication](#replication)). Per event of month M:

- `held_at_last_audit`: the canonical relays that were seen holding it, less the relays with a removal of it in force ([data.md#presence](data.md#presence)). A horizon has no effect on a kind of the `restricted` set ([collect.md#restricted](collect.md#restricted)). A relay that was never audited counts as holding. Release v0.5, with the audit.
- `content_groups`: the distinct content groups among the relays seen holding it, with the default parameters of [#overlap](#overlap) and the `overlap` rows of M; a relay outside the 1,000 of `overlap` is a group of one. Release v0.4.

The job runs this after `overlap` of M is in place ([#monthly](#monthly)). The content groups are those of the query of [#overlap](#overlap) for M with the start values (`{group_containment}` = 0.99, `{group_min_shared}` = 10,000). It counts every kind, as `replication` does. The groups are not stored: a run computes them once from the `overlap` rows of M and gives them to the statement as two arrays, `{relays}` and `{groups}`: the relays that are not the lowest one of their group, and that lowest one for each.

```sql
-- month M (monthly job): per event, the distinct content groups among its relays, and the relays left
INSERT INTO bigbrotr.replication_month_next
SELECT {M} AS month, kind, c.1 AS count_by, toUInt64(c.2) AS k, count() AS n, {d} AS as_of
FROM bigbrotr.month_events
ARRAY JOIN [('content_groups',                              -- every other relay stands for itself
             arrayUniq(arrayMap(r -> transform(r, {relays}, {groups}, r), copies.relay))),
            ('held_at_last_audit', toUInt64(countEqual(copies.removed, '')))] AS c      -- no removal of the event in force
GROUP BY kind, count_by, k;
```

The two counts are of one pass, so they are of the same events: `held_at_last_audit` takes away the removals in force at the end of the insert day *d* ([data.md#views](data.md#views), "Helper views"). An event that every one of its relays removed is in the row with `k = 0`, so both counts have the same events of M.

`bb.replication_month` carries the same denominators as `bb.replication`. An event on 30 relays that each hold the other's events (one operator's copies of one relay) counts 1 content group; an event on a small relay and on an aggregator that contains it counts 2, because one-way containment joins no group. Questions: q-64. Needs: provenance `all`; the audit for `held_at_last_audit`. Not measured.

Release: v0.4 (`content_groups`); v0.5 (`held_at_last_audit`)

<a id="seen-day"></a>
### seen_day

```sql
CREATE TABLE bigbrotr.seen_day (
  ins    UInt16,            -- the insert day
  month  Date,              -- mon_date(created_at) of the events (data.md#conventions)
  events UInt64,            -- events first stored on the day
  received_bytes UInt64,     -- their content bytes (sum of content_len)
  events_on_relays UInt64   -- (event, relay) pairs first known on the day
) ENGINE = ReplacingMergeTree ORDER BY (ins, month)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.seen_day
SELECT ins, month, sum(events), sum(received_bytes), sum(events_on_relays) FROM (
  SELECT fi AS ins, mon_date(created_at) AS month, count() AS events, sum(content_len) AS received_bytes, 0 AS events_on_relays
  FROM bigbrotr.day_new WHERE fi BETWEEN {d1} AND {d2} AND readded = 0 GROUP BY ins, month
  UNION ALL
  SELECT mi, mon_date(created_at) AS month, 0, 0, count()
  FROM bigbrotr.day_pairs WHERE mi BETWEEN {d1} AND {d2} AND readded = 0 GROUP BY mi, month)
GROUP BY ins, month;
```

What each insert day brought, per month of the events. Its sums over `ins` are the totals of the installation on the insert-day axis, the axis that moves forward: events seen in all, their content bytes, events on relays. A total reads one row per insert day and month that the day touched (one or two on a live day), where the same total from `kind_day` and `relay_day` reads every row of them (47.5 M rows of `relay_day` on the test corpus), above the budget of an anonymous request ([api.md#budget](api.md#budget)). The values are "seen by this installation, by the day it stored them": on a new installation the history walk makes old events new to it.

The month is in the key so that the table keeps what was seen (rule 10): a rebuild copies the rows of a month that was removed as a whole unchanged ([#rebuild](#rebuild), step 5), and a relay map reload, which moves `events_on_relays` alone, cannot lower another total. The totals of authors are not here: to know that a key is new, the step would look up each key of the day in `author_kind`, which read the whole table for one test corpus day (measured, [#rejected](#rejected)). They are in `author_dist` ([#author-dist](#author-dist)), once a month.

Questions: q-108 (the totals), q-139 (what each insert day brought). Needs: any level; provenance `all` for `events_on_relays`. Measured: the `day_new` half for one test corpus day in 0.43 s, 6 MiB (own engine).

Release: v0.4

<a id="headline-log"></a>
### headline_log

The record of what this installation showed: the DDL and the rule of the table are in [data.md#small-record](data.md#small-record). One row per (`insert_day`, `name`, `start`): the value of the headline `name` for the period that starts on `start`, as the `bb.*` views gave it at the cut `insert_day`, with the coverage of the period. The headlines are a fixed list in the job (`crates/jobs/sql/headline.sql`, one `SELECT` per name over the `bb.*` views); a new name starts on the day it is added. Which headline stands for which question of the API, and how the log is read, is in [api.md#res-stats-index](api.md#res-stats-index).

**When a row is written.** The job writes each headline of day *d* once, as soon as every table that it reads stands at exactly *d*: a table of the day job has `done_ins = d`; a monthly or whole table has had its newest run that is due at *d*. So no number waits for a table that it does not read, and the tables that the headlines read come first in the order of the steps ([#day-job](#day-job)); test `headline::each_when_its_tables_are_done`. A pass over several days that wait shows only the last of them, so only that day has rows. A name that has no row when a table of it starts day *d* + 1 has none for *d*, and none is written later: several tables keep only their last state, so a value read after the pass of *d* + 1 would be the value of another cut, in a table that no rebuild corrects. The runs of the month end begin after the first closed day of a month, and the names of their tables get the rows of that day after them. The first closed day of an installation has no job, because a table with no `derived` row is made by a rebuild ([#rebuild](#rebuild)): a rebuild after which no pass can bring a table to this day gives it its turn, and the next runs of the job write each name when its tables are made, also when a person rebuilt one table first (tests `headline::a_first_day_has_its_rows`, `headline::one_table_first`). After a restore the last closed day gets its rows in the same way, and the days between the backup and it have none: the log says what was shown.

The tables of the coverage (`coverage_month`, `relay_kind_month`, `replication`) are among those that a name with a coverage reads. Of a table that is computed per month, the runs of the two months of the name count: a run that waits for an older month holds back no row.

The names that are ready together are one `INSERT`. The job row `headline` holds the last day of the newest pass that began, and the names that had their turn on it: a run that stopped leaves the others to the next one, which writes them before a table starts *d* + 1. An `INSERT` that fails is a failed step as any other: it holds back no table, and the next run tries it again. A name that had its turn and has no row had no event in its periods, or cannot be counted here: `authors_note_month`, `one_relay_share` and `relays_p50` need kind 1, and the numbers of relays need arrivals that were recorded, so `events_on_relays_total` has no row while no arrival was. The answers have the word for each, `not_yet` until its turn ([api.md#res-stats-summary](api.md#res-stats-summary)). A pass beside a rebuild takes no table past that day while one of its headlines still waits for a table of the rebuild.

| Name | Period | Value | From |
|---|---|---|---|
| `events_total`, `received_bytes_total`, `events_on_relays_total` | all time (`start` = 1970-01-01 in the table, NULL in `bb.headline_log`) | the sums of `seen_day` up to the cut | `seen_day` |
| `authors_total`, `authors_one_event`, `one_time_keys` | all time | the authors, the authors with one stored event, the one-time keys, as of the last month end | `author_dist` |
| `events_day`, `events_month` | the last ended `created_at` day and the day before; the last ended month and the month before | events whose `created_at` is in the period | `kind_day` |
| `authors_day`, `authors_week`, `authors_month` | the last ended day, week and month, and the one before each | authors of the period | `active_authors` |
| `authors_new_month`, `authors_two_days_month`, `authors_note_month` | the last ended month and the month before | authors whose first month it is; authors with an event on two or more days of it; authors with a kind 1 event | `author_cohort`, `author_volume_month` |
| `relays_month` | the last ended month and the month before | relays with an event of the month | `holder_month` (`rank` rows) |
| `relays_half`, `relays_90` | the same | the smallest number of relays, in the order of size, that hold half and 90% of the events | `holder_month` (`cover` rows) |
| `one_relay_share`, `relays_p50` | the same | of kind 1: the share of the events seen on one relay, and the median relays per event | `replication` |
| `relays_answered` (v0.5) | the last ended census day and the day before | relays with an answered round | `relay_census_day` |

Two rows of one (`name`, `start`) at two cuts give the revision of a past period; two rows of one (`insert_day`, `name`) give the change against the period before. A change is read only between two ended periods of one grain, and with the coverage of both. The last ended day of the cut *d* is *d* itself; the last ended week and month are those before the ones of *d*, as for a run of the month end ([#monthly](#monthly)). A period of which the view has no row, as the one before the first day of an installation, and a value that is NULL have no row. The coverage is the kind-less one of the month in which the period starts, 0 for a value of all time. A value that rests on the entity tables (`authors_total` and its two neighbours) covers the months still in the record after a `prune` or `keep` and a rebuild of `author_kind` ([#rebuild](#rebuild), step 5): from then on its row has the oldest month that `author_kind` counts in `start`. At most 30 rows per insert day.

Questions: q-108 (the change, the revision). Needs: the tables it reads. Not measured.

Release: v0.4; `relays_answered` v0.5

<a id="sighting-count"></a>
**The one count of sightings.** Each surface that says how many sightings there are prints one number: each event once for each relay that gave or announced it, an alias counted as its relay ([data.md#canonical](data.md#canonical)). With it go the relays that they are on, the first and the last arrival, and the time between them. All of it is of one cut, which the surface prints: "up to 2027-05-17" for the last closed insert day, "so far, at 10:14 UTC" before the first one. One function reads it, `sightings` of `crates/query/src/sightings.rs`; `status`, `GET /v1/status` and its page, the home and `doctor` call it, and none counts anything of its own. A visitor of a `public` installation gets the number of the operator ([api.md#without-a-token](api.md#without-a-token)).

- **After the first closed day** it is one read of two small tables: the count is the sum of `events_on_relays` of `seen_day` ([#seen-day](#seen-day)), as in the headline `events_on_relays_total`, and the relays and the times are from the one row of each relay of `relay_span` ([#relay-span](#relay-span)). A time is one of this installation, never of an import. A removal of whole months does not lower the count, as no other sum of `seen_day` ([data.md#exact-counts](data.md#exact-counts)).
- **Before it** the function counts the table `sightings` itself, by the same rules, up to 2 M rows (start value; measured with 2 threads, below the 4 of a reader: 0.6 s, and 1.9 s for 4 M). A new installation has more after some minutes, 15 M after 90 (measured on the staging), so from there on there is no count (`not_yet`), and `count_at_most` has the number of the rows, from the marks of the parts: no row is read for it, also after a [prune](data.md#prune), whose hidden rows it still counts. It is an upper bound, and each surface says "at most"; a short form of it is rounded up. An event that came again from the same relay by another method is one row more, an alias has its own rows, and rows that wait for a merge count twice: 0.7 % more than the pairs in a sample of 1/32 of that staging. The count, the relays and the times wait for the first closed day.

It has 3 s for all of it, and the read of each pair 1 s of them (start values); no other statement of it reads more rows than a request of a visitor may. A value that is not there has its word ([api.md#conventions](api.md#conventions), "Missing words"):

| Word | When |
|---|---|
| `not_yet` | no insert day is closed, and the record has more rows than the first read takes or that read did not end in its time. With an import from a dump that names no relay there is no `count_at_most` either: its rows are on no relay, and only a read of each row leaves them out; the relays and the times alone, while the step of `seen_day` fails and `relay_span` is a day ahead |
| `not_recorded` | there are events and not one sighting: provenance was always off |
| `not_read` | ClickHouse did not give it in the time: it is down or slow, or it refused the read |
| `no_login` | `status` runs where no password of a ClickHouse user is, so nobody asked |

Tests: `one_count::sightings_are_one_count`, `one_count::first_day_so_far`, `web::a_visitor_misses_no_number`, `cli::reads_at_once` (each container).

<a id="facet-month"></a>
### facet_month

```sql
CREATE TABLE bigbrotr.facet_month (
  facet  LowCardinality(String),   -- the facets of the table below and of #day-tags
  month  Date,                     -- mon_date(created_at)
  kind   UInt16,
  value  String,                   -- '': the uses of the values that the bound left out (#day-tags)
  ins    UInt16,
  events UInt64                    -- new events of the kind with this value
) ENGINE = ReplacingMergeTree ORDER BY (facet, month, kind, value, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- v0.4: three facets that need no tag, in one read of day_new
INSERT INTO bigbrotr.facet_month
SELECT f.1 AS facet, mon_date(created_at) AS month, kind, f.2 AS value, fi, count()
FROM bigbrotr.day_new
ARRAY JOIN [
  ('size', toString(if(content_len = 0, 0, toUInt8(floor(log2(content_len))) + 1))),
  ('hour', toString((toDayOfWeek(toDateTime(least(created_at, 4294967295), 'UTC')) - 1) * 24
                    + toHour(toDateTime(least(created_at, 4294967295), 'UTC')))),
  ('level', toString(level))] AS f
WHERE readded = 0 GROUP BY facet, month, kind, value, fi;
```

One table for every count of events by a property of the event itself. The table counts the new events per month, kind and value, with `ins` in the key, so it is exact as of an insert day as `kind_day` is.

| Facet | Value | Counts | Release |
|---|---|---|---|
| `size` | `0`: no content; `i`: 2^(i−1) ≤ `content_len` < 2^i bytes | every new event | v0.4 |
| `hour` | the hour of the week of `created_at`, UTC: 0 = Monday 00:00 to 167 = Sunday 23:00 | every new event | v0.4 |
| `level` | `meta`, `lean`, `full`: the storage level of the event when the pass read it | every new event | v0.4 |
| the tag and content facets | [#day-tags](#day-tags) | events stored at `lean` or `full` | v0.8 |

`size` counts content bytes as the author signed them (`content_len`, kept at every level), not the bytes of the event: a follow list has its bytes in the tags. `hour` is on the clock of `created_at`, which the author sets. `level` is the base of every facet that needs tags or content: the events of a kind and month stored at `lean` or `full` are the denominator of a tag facet, and those at `full` of a content facet. It is also the share of `lean` and `meta` rows per kind (q-62) as a table. A raise of the level of a kind marks the table for a rebuild ([#level-raise](#level-raise)).

Questions: q-128 (`size`), q-129 (`hour`), q-62 (`level`). Needs: any level. Measured on one test corpus day (10,466,541 events of 247 months; own engine, 7 threads): `size` 23,776 rows in 0.13 to 0.52 s, `hour` 234,640 rows in 0.14 to 0.20 s, each as a statement of its own. The statement of the three on 5 M synthetic rows (ClickHouse 26.8.59.11, 4 threads, a loaded host): 56,916 rows in 0.53 to 0.75 s, at most 94 MiB.

Release: v0.4 (`size`, `hour`, `level`); v0.8 (the tag and content facets)

<a id="author-volume-month"></a>
### author_volume_month

```sql
CREATE TABLE bigbrotr.author_volume_month (
  month   Date,                    -- the first day of the month; the two overflow values of mon have no row
  scope   Enum8('all' = 1, 'family' = 2, 'nip' = 3, 'kind' = 4),
  kind    UInt16,                  -- scope kind: the kind; else 0
  label   LowCardinality(String),  -- scope family or nip: its name in the kind registry (data.md#kind-registry); else ''
  b       UInt8,                   -- 0: every author of the group; i: the authors with 2^(i-1) <= events < 2^i in the group
  authors UInt64,                  -- authors with an event of the group whose created_at is in the month
  events  UInt64,                  -- their events of the group
  in_no_other UInt64,              -- of them, the authors whose every event of the month is in the group
  top     Array(UInt64),           -- b = 0: the events of the 1,000 authors with the most events of the group, largest first
  as_of   UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, scope, kind, label, b)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.author_month_work (   -- working table of the month step: events per author and kind of one month
  pubkey FixedString(32), kind UInt16, n UInt64
) ENGINE = MergeTree ORDER BY (pubkey, kind)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- step 1 of month M: the events of each author and kind, in the order of the events key; one statement per range of kinds
INSERT INTO bigbrotr.author_month_work
SELECT pubkey, kind, count() AS n
FROM (SELECT kind, pubkey, created_at, id FROM bigbrotr.events
      WHERE mon(created_at) = {M} AND kind BETWEEN {first} AND {last} AND kind NOT IN bigbrotr.one_time_kinds
        AND pubkey BETWEEN {p} AND {q} AND ins <= {d}     -- every author, but in a part of one kind
      GROUP BY kind, pubkey, created_at, id)              -- one row per event, whatever the parts hold
GROUP BY kind, pubkey
SETTINGS optimize_aggregation_in_order = 1;

-- step 2: one row per group and bucket, in the order of the working table
-- {m}: the first day of M
INSERT INTO bigbrotr.author_volume_month_next
WITH r AS (SELECT groupArray(kind) AS kinds, groupArray(toString(nip)) AS nips,     -- the kind registry (data.md#kind-registry)
                  groupArray(toString(family)) AS families FROM bigbrotr.kinds),
a AS (SELECT groupArray((kind, n)) AS ks, sum(n) AS total,
                  sumMap([transform(kind, (SELECT kinds FROM r), (SELECT nips FROM r), '')], [n]) AS ns,
                  sumMap([transform(kind, (SELECT kinds FROM r), (SELECT families FROM r), 'other')], [n]) AS fs
           FROM bigbrotr.author_month_work GROUP BY pubkey),
g AS (             -- one row per author and group, with no second grouping of the authors
  SELECT x.1 AS scope, x.2 AS kind, x.3 AS label, x.4 AS n, total
  FROM (SELECT total, arrayJoin(arrayConcat(
          arrayMap(k -> ('kind', k.1, '', k.2), ks),
          arrayMap((l, v) -> ('nip', toUInt16(0), l, v), ns.1, ns.2),
          arrayMap((l, v) -> ('family', toUInt16(0), l, v), fs.1, fs.2),
          [('all', toUInt16(0), '', total)])) AS x FROM a))
SELECT {m}, scope, kind, label, b, count(), sum(n), countIf(n = total),
       if(b = 0, arrayMap(x -> toUInt64(-x), groupArraySorted(1000)(-toInt64(n))), []), {d}
FROM (SELECT scope, kind, label, n, total, toUInt8(floor(log2(n)) + 1) AS b FROM g)
GROUP BY GROUPING SETS ((scope, kind, label), (scope, kind, label, b))
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000, max_block_size = 8192;
```

People, not volume: how many authors signed an event of a kind, of a NIP, of a family or of any kind in a month, how the events are spread over them, and how many authors did nothing else. An author is counted once per group, so the row of a family or a NIP is the union of its kinds and not their sum. The kinds of one-time keys are left out, so every key is an author ([#author-kind](#author-kind)); their events of a month are in `kind_day`. The family and the NIP of a kind come from the kind registry ([data.md#kind-registry](data.md#kind-registry)).

Built by the monthly job ([#monthly](#monthly)), with its partition replace, for the months 2020-01 to 2039-12. The two overflow values of `mon` have no row: a bucket that spans years is not a month ([data.md#conventions](data.md#conventions)), and a number named "per month" for it would claim more than was observed. The authors of events with such a `created_at` stay counted where a day is the grain (`author_day`, `kind_day`). It cannot be cut by `created_at`: a slice would cut the events of one author. So step 1 reads the month once in the order of the `events` key, where the events of one author and kind lie together, and holds one group at a time; a month above K events is read in ranges of `kind`, the first column of the key ([#slices](#slices)), packed from the events of each kind in `kind_day`; together they are the kinds 0 to 65,535, so an event that `kind_day` lacks is read too. A range that does not fit is cut again, at the kind that brings its first part to half of its events, and one kind by `pubkey`, halfway between its lowest and its highest author ([#slice-cut](#slice-cut)). Step 2 reads the working table in its order, one author at a time, and keeps per group only its counts and its 1,000 largest values. Its blocks are bounded in the statement: the working table has a part per range, and the engine holds a block of each part (measured: with the 50 MB of the engine 2 M rows in 40 parts failed at a limit of 763 MiB, and with these bounds they took 145 MiB). The working table is made new at the start of a run and again at its end ([#working-new](#working-new)). <a id="author-volume-rerun"></a>The re-run rule of this table reads events, not pairs: a month runs again when its last run is at least 30 days old and `kind_day` shows at least 1% more events of the month since then, the kinds of one-time keys left out and those that came again (`readded`) included. The `as_of` of a run is the `done_ins` of `kind_day`, and only a removal of the events of a month keeps it ([#month-kept](#month-kept)): a `provenance` row of `prune_log` does not. So the table is kept also with provenance `off`. A release that moves a kind to another family or NIP runs again the months whose last run counted events of that kind, whatever the day of that run: the checkpoint of the job row `names:author_volume_month` has per month a number over the NIP and the family of each such kind, read before step 2, and a month is due when `kinds` gives another number now.

The view gives `top10`, `top100` and `top1000` as the sums of the first 10, 100 and 1,000 values of `top`, and each bucket as its two bounds, `events_min` and `events_max`. The reads: the share of the most active authors is `top10 / events` and so on (q-80, with its time dimension); "authors that wrote a note" is the row of kind 1 with `b = 0`; "authors that only reacted" is `in_no_other` of the family of the reactions; the authors with one event of a kind are the row `b = 1`.

Questions: q-110, q-80 (by kind, with a time dimension), q-105 (at the level of kinds, families and NIPs), q-103 (per month). Needs: any level, any provenance. Measured, month 2026-03 of the whole test corpus (12,554,003 events, 9,165,212 of them not kind 1059, by 906,874 authors; own engine, 4 threads, a memory limit of 0.80 GB): step 1 in 3.21 s with a peak of 433 MiB, 1,158,348 working rows (33 MiB); 4,728 rows, 107 KiB. Step 2 on synthetic authors in 40 parts, under the same limit (26.8.59.11, 2 threads, a loaded host): 194 MiB for 4 M authors with 8 M working rows, 180 MiB for 8 M with 16 M, in 36 and 90 s; a first form that grouped the authors a second time failed with code 241 at 2 M. Step 1 reads the id column of the month: about 14 GB at full density (estimate, 433 M events).

Release: v0.4

<a id="author-cohort"></a>
### author_cohort

```sql
CREATE TABLE bigbrotr.author_cohort (
  class   Enum8('cohort' = 1, 'flow' = 2, 'days' = 3, 'first_month' = 4),
  month   Date,                    -- the first day of the created_at month
  key     LowCardinality(String),
  authors UInt64,
  as_of   UInt16
) ENGINE = MergeTree ORDER BY (class, month, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- one chunk c of C: the active months of each author, from author_day
INSERT INTO bigbrotr.author_cohort_next
WITH per AS (SELECT pk8, toStartOfMonth(day) AS m, uniqExact(day) AS days
             FROM bigbrotr.author_day
             WHERE cityHash64(pk8) % {C} = {c} AND day >= '2020-01-01' AND day < {run_month}   -- the first day of the running month
             GROUP BY pk8, m),
a AS (SELECT arraySort(groupArray((m, days))) AS ms FROM per GROUP BY pk8)
SELECT cell.1 AS class, cell.2 AS month, cell.3 AS key, count(), {d}
FROM a ARRAY JOIN arrayConcat(
  arrayMap(x -> ('cohort', x.1, formatDateTime(ms[1].1, '%Y-%m')), ms),
  arrayMap((x, i) -> ('flow', x.1, multiIf(i = 1, 'new', ms[i - 1].1 = addMonths(x.1, -1), 'stayed', 'returned')),
           ms, arrayEnumerate(ms)),
  arrayMap(x -> ('flow', addMonths(x.1, 1), 'left'),
           arrayFilter((x, i) -> addMonths(x.1, 1) < {run_month} AND (i = length(ms) OR ms[i + 1].1 != addMonths(x.1, 1)),
                       ms, arrayEnumerate(ms))),
  arrayMap(x -> ('days', x.1, multiIf(x.2 = 1, '1', x.2 <= 3, '2-3', x.2 <= 7, '4-7', x.2 <= 15, '8-15', '16+')), ms),
  [('first_month', ms[1].1, multiIf(length(ms) = 1 AND ms[1].2 = 1, 'one_day', length(ms) = 1, 'one_month', 'more'))]) AS cell
GROUP BY class, month, key;
```

What the authors of a month did before and after it. The table reads the active days from 2020-01-01 to the end of the last ended month, and every word below is inside that range. The first month of an author is the month of its first active day in the range; an author with an earlier active day has another first month in the reads of [#author-kind](#author-kind).

| Class | Key | Authors of month M |
|---|---|---|
| `cohort` | the first month of the author, `YYYY-MM` | active in M, by their first month: the retention matrix |
| `flow` | `new`, `stayed`, `returned`, `left` | `new`: M is their first month. `stayed`: active in M and in the month before. `returned`: active in M, not in the month before, and their first month is earlier. `left`: active in the month before M and not in M |
| `days` | `1`, `2-3`, `4-7`, `8-15`, `16+` | active in M, by their number of active days in M |
| `first_month` | `one_day`, `one_month`, `more` | M is their first month: active on one day only in the range, in that month only, or later too |

`new` + `stayed` + `returned` is the row of M in `active_authors`. Only months that ended before the run have rows: in a month that still runs, an author who has not written yet would count as `left`. A cell says what this installation stored: an author whose events of a month sit only on relays that were not covered reads as `left`, so every cell is read with the kind-less coverage of its months ([#coverage](#coverage)).

A whole table, in chunks: every month is computed in one pass over `author_day`, because the classes of a month need the months before it. A chunk is the authors with `cityHash64(pk8) % C = c`; C is the rows of `author_day` divided by 4 × K, rounded up, and at least 1 ([#slices](#slices)); the rows before the merge count too, so C is never too low. Each chunk reads `author_day` once. The chunks write into `author_cohort_next`, the view sums them, and one exchange puts the table in place ([#monthly-whole](#monthly-whole)). It keeps only its latest state. It counts the days that `author_day` holds, so a month that `prune` or `keep` removed stays in it. `bigbrotr rebuild author_cohort --drop-removed` leaves the removed months out, until the next month end counts `author_day` again: rebuild `author_day` with `--drop-removed` first.

Questions: q-111, q-75 (the cohorts). Needs: any level, any provenance. Measured on `author_day` of the whole test corpus (16,106,081 authors, 43.2 M rows before the merge, 322 MiB; own engine, 4 threads): one chunk in 11.5 s with a peak of 1.10 GiB, under a limit of 1.83 GB; 3,903 rows, 20 KiB. The largest chunk with 0.80 GB, 8.0 M rows of as many synthetic authors (26.8.59.11, 4 threads, limit 763 MiB): 524 MiB.

Release: v0.4

<a id="author-dist"></a>
### author_dist

```sql
CREATE TABLE bigbrotr.author_dist (
  metric  LowCardinality(String),
  b       UInt32,
  authors UInt64,           -- the keys with this value: authors, but in the row one_time_keys; edges in the rows of mutual
  as_of   UInt16
) ENGINE = MergeTree ORDER BY (metric, b)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- one chunk of keys, in the order of the author_kind key
INSERT INTO bigbrotr.author_dist_next
SELECT m.1 AS metric, m.2 AS b, count(), {d}
FROM (SELECT toUInt64(last - first) AS life, if(kinds = 0, [('one_time_keys', toUInt32(0))],
                [('events', toUInt32(floor(log2(greatest(events, 1))) + 1)),   -- greatest: the engine can compute log2(0) for a key with no event here, and fails
                 ('kinds', toUInt32(least(kinds, 50))),
                 ('lifetime', toUInt32(multiIf(life = 0, 0, life < 4294967296, floor(log2(greatest(life, 1))) + 1,
                                               floor(log2(greatest(intDiv(life, 4294967296), 1))) + 33))),   -- log2 rounds up from 2^49 - 1
                 ('first_ins', toUInt32(toYYYYMM(toDate(fi))))]) AS ms
      FROM (SELECT sumIf(n, signed) AS events, countIf(signed) AS kinds,
                   minIf(first_ca, signed) AS first, maxIf(last_ca, signed) AS last,
                   minIf(first_ins, signed) AS fi
            FROM (SELECT pubkey, kind, kind NOT IN bigbrotr.one_time_kinds AS signed, sum(n) AS n, min(first_ca) AS first_ca, max(last_ca) AS last_ca, min(first_ins) AS first_ins
                  FROM bigbrotr.author_kind WHERE pubkey >= {p_from} AND pubkey <= {p_to} GROUP BY pubkey, kind)
            GROUP BY pubkey))
ARRAY JOIN ms AS m GROUP BY metric, b
SETTINGS optimize_aggregation_in_order = 1;

-- relays per author, in the order of the author_relay key
INSERT INTO bigbrotr.author_dist_next
SELECT 'seen_on_relays', toUInt32(least(k, 100)) AS b, count(), {d}
FROM (SELECT pk8, count() AS k
      FROM (SELECT pk8, relay FROM bigbrotr.author_relay FINAL
            WHERE pk8 >= {k_from} AND pk8 <= {k_to} GROUP BY pk8, relay HAVING sum(n) > 0)
      GROUP BY pk8)
GROUP BY b
SETTINGS optimize_aggregation_in_order = 1;
```

The distributions over the authors of the record: one row per metric and value, the authors that have it. For `events`, `kinds`, `lifetime` and `first_ins` the sum over `b` is the authors in all.

| Metric | `b` | Release |
|---|---|---|
| `events` | `i`: 2^(i−1) ≤ stored events of the author < 2^i (`1`: one event) | v0.4 |
| `kinds` | the kinds of the author; 50: 50 or more | v0.4 |
| `lifetime` | `0`: one `created_at`; `i`: 2^(i−1) ≤ seconds from the first to the last `created_at` < 2^i (an author can sign any date: the last row is 64) | v0.4 |
| `first_ins` | the insert month (YYYYMM) of the first stored event of the author: "new to this installation" ([#author-kind](#author-kind)) | v0.4 |
| `one_time_keys` | `0`: the keys whose every stored event is of a kind that one-time keys sign ([#author-kind](#author-kind)) | v0.4 |
| `seen_on_relays` | the relays that an event of the author was seen on, from `author_relay` ([#author-relay](#author-relay)); 100: 100 or more. The sum over `b` is the authors with such a pair | v0.4 |
| `followers`, `follows` | `0`: none; `i`: 2^(i−1) ≤ the count < 2^i; over the keys of `bb.follows`. The row `follows` 0 is the followed keys that name nobody in the record: also those with no list in it, or one at `meta` | v0.10 |
| `list_age` | the age of the current kind 3 list in whole years at the cut: floor((86,400 × (cut + 1) − `created_at`) / 31,536,000), 0 for a list whose `created_at` is after the cut; over the authors with a list | v0.10 |
| `mutual` | `1`: the edges of `bb.follows` that have their reverse edge; `0`: the others | v0.10 |
| `muted_by`, `reports_recd` | as `followers`, over the keys of `bb.mutes` and of `author_counts` | v0.10 |

The row `one_time_keys` is the count that the document of `stats authors` carries ([#author-day](#author-day)). The row `events` 1 is "authors with one stored event", which a total of authors is read with: 12.3 M of the 16.1 M authors of the test corpus (measured, [#author-kind](#author-kind)). The table reads `author_kind`, `author_relay`, `list_span`, `current` and `author_counts`, which hold the months still in the record: after a `prune` or `keep` it covers those months only, as the entity tables of [#rebuild](#rebuild) step 5, and the comment of its view says so.

The sum over `b` of `followers`, as that of `follows`, is the keys of the follow graph, and the sum of `mutual` is its follows. It is the graph of what the current lists declare, with no seeds: a followed one-time key counts, which is no node of a ranking, and so does a list dated after the cut ([#rank](#rank)). A metric with nothing to count has no row, never "0: every key": `followers`, `follows` and `mutual` with no follow in the record, `muted_by` with no mute, `list_age` with no list, `reports_recd` with no report. The kind can be stored at `meta`, or not at all, and then the numbers are not known; the comment of the view says so.

A whole table. The metrics of `author_kind` and `author_relay` go in chunks by the first byte of the key, at most 256; a byte that no key begins with has none. Each statement reads its range in the order of the input key, and the view sums the chunks. It runs at each month end ([#monthly-whole](#monthly-whole)) and keeps only its latest state. The table holds counts of keys, never a key.

The statements of the graph metrics (`crates/jobs/sql/`) follow them. `author_dist_list_age` reads `current`, and `author_dist_reports` reads `author_counts` up to the cut, each in one pass in the order of its key.

<a id="lists-once"></a>**The lists are read once.** `followers`, `follows`, `mutual` and `muted_by` group the open rows of `list_span` by a key of the row and by the pair of its two keys, and the table has neither in order. So `author_dist_groups` reads the rows once and writes the groups of each into `author_dist_part`: a hash of 128 bits of the key or of the two keys in byte order, with the lists that name it and the keys that it names; the merges of the table add up the rows of a group. Then `author_dist_lists` reads that table once in the order of the groups, one group in memory at a time. So the memory does not grow with the graph, and the time grows as the graph does. The disk gives the room:

- `author_dist_part` is made new by each run, before the statement that fills it, and dropped by it ([#parts](#parts)), each time after a proof of the job lock: without the lock it can be the table of another run. A run that fails drops it, a run that is killed or has lost the lock leaves it; the next one drops what is left before anything else and reads none of it. No backup, no export and no size of the tables counts it ([flow.md#growth](flow.md#growth)).
- **The space is known before the start**: 110 B for each row of the lists in `list_span` (start value). A follow whose two keys are in no other follow takes 54 B, and twice that while a merge writes its rows again (measured, 109 B on such a graph, at most 56 B on the follows of the test corpus). When the free space less that is not above the history guard ([flow.md#disk](flow.md#disk)), the run does not start and changes nothing: `status` names the table, the space and what is missing ([api.md#res-status](api.md#res-status), `maintain.waits_for_space`), and maintain tries again each hour. While the history guard itself holds, no such job starts, and `status` names the guard. `bigbrotr rebuild author_dist` ends with the same words.

Measured on the follows of the test corpus (57.3 M rows of `list_span` with those of the versions, 50.98 M follows), on half of them and on two copies with other keys; own engine, 4 threads, 0.80 GB for a statement of a job, a loaded host. Beside it the same metrics in chunks by a hash, a chunk of 4 × K rows, each of which reads the lists:

| Rows of the lists | Read once: time | Memory, at most | Disk, at most | Written, with the merges | In chunks: reads of the lists | Time | Memory, at most |
|---|---|---|---|---|---|---|---|
| 28.7 M | 37 s | 454 MB | 1.6 GB | 1.6 GB | 8 | 23 s | 467 MB |
| 57.3 M | 68 s, 79 s | 481 MB | 2.3 GB | 3.2 GB | 16 | 75 s, 73 s | 480 MB |
| 114.6 M | 175 s | 401 MB | 5.9 GB | 8.0 GB | 30 | 275 to 330 s (estimate) | not measured |

So with 0.80 GB for a job one read is the faster form from about the size of the test corpus on, and with 1.8 GB, where a chunk holds 2.25 times the rows, from about 2.5 times that size (estimate). Below that size it takes some seconds more, and the disk of the table, where the chunks take none. Ten times the test corpus is about 15 min in one read, and about two hours in chunks (estimate).

The ranking reads the same lists and has no use for this table: each of its parts reads its own range of the follows, so a run reads them three times, whatever the parts, and its graph is another one, that of the cut and without the one-time keys ([#rank-steps](#rank-steps)).

Questions: q-113, q-108 (the total of authors with its row of one event), q-102 and q-103 (the SQL on `author_kind` stays for another cut), q-136 (v0.10). Needs: any level for the metrics of `author_kind` and for `list_age`; provenance `all` for `seen_on_relays`; `lean` or `full` for the kinds 3, 10000 and 1984 (the other graph metrics). Measured: one pass over `author_kind` of the whole test corpus in the order of its key (32.9 M rows before the merge, 1.32 GiB) in 7.1 s (own engine, 4 threads). `list_age` on 1.60 M lists of the test corpus, from seven parts, 128 MB, `reports_recd` on 4.8 M made rows 118 MB, each under 1 s. The metrics of the lists: [#lists-once](#lists-once). Not measured: the statements of `author_kind` at size, the `seen_on_relays` pass (`author_relay`: 390.3 M rows, 1.34 GB).

Release: v0.4 (the metrics of `author_kind` and `author_relay`); v0.10 (the graph metrics)

<a id="holder-month"></a>
### holder_month

```sql
CREATE TABLE bigbrotr.holder_month (
  month    Date,                   -- the first day of the month; the two overflow values of mon have no row
  dim      LowCardinality(String), -- rank, cover, no_other_host, no_other_network (v0.4); the census dims (v0.5)
  key      String,                 -- rank, cover: the relay id; no_other_*: the value of the group
  position UInt32,                 -- rank, cover: the place of the relay by its events of the month, 1 = the most; else 0
  events   UInt64,                 -- rank: the events of the relay. cover: events whose best-placed holder is this relay.
                                   -- no_other_*: events whose every holder is in this one group
  notes    UInt64,                 -- of them, kind 1 (0 in the rank rows)
  on_one_relay UInt64,             -- of them, events on exactly one relay (0 in the rank rows)
  as_of    UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, dim, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- a working table, not read by any surface: the group of each relay with a rank row in each census dim
CREATE TABLE bigbrotr.holder_groups (
  dim   LowCardinality(String), -- no_other_address, no_other_asn, no_other_country, no_other_operator, no_other_software
  relay UInt32,
  grp   UInt32,                 -- the number of the group in the dim, from 1: what the statement compares
  name  String                  -- the group: the key of its holder_month rows
) ENGINE = MergeTree ORDER BY (dim, relay)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

For each event of a month, one fact about the set of relays that were seen holding it, counted over the events. Each event is counted once per dim. The statements: `crates/jobs/sql/holder_month_rank.sql`, `holder_groups.sql` and `holder_month.sql`, in this order.

- `rank`: one row per relay with an event of M: its events, and its place by them (a tie goes to the lower id).
- `cover`: the events whose best-placed holder is the relay at place *p*. The sum of `events` over the places 1 to *N* is the events of M that a reader of the *N* largest relays sees. So the cumulative sum is the curve "relays read, in the order of size, against events seen", and its three numbers are the smallest *N* that reaches 50%, 90% and 99%. It is the order of size, not the smallest set of relays that covers the events. The denominator is the sum of the `cover` rows: the events of M with a holder.
- `no_other_host`, `no_other_network`: the events whose every holder has one host name, or is in one network. `on_one_relay` tells the events on one relay from the events on several relays of the group. The key is the host id of `relays.host`, or the name of the network.
- The census gives five more groups, each from the latest census row of the relay at the run, however old, and with none from that of an alias: `no_other_address` (the address of the latest answered `open` check), `no_other_asn` and `no_other_country` (`ip_info`, by the last `net` and `geo` look-up of that address: two databases, each with an edition of its own), `no_other_operator` (the `pubkey` of the latest NIP-11 document, when it is 64 lower-case hex characters) and `no_other_software` (its `software`, cut at 64 characters; a name that begins with `relay:` is no value, because that is the key of a relay). An address in the CDN ranges is the group `cdn:<provider>` in the first three: thousands of hosts share such an address ([collect.md#limits](collect.md#limits)). A relay with no value of a dim is a group of its own there, with the key `relay:<id>`. The groups are those of the run, not of the time of the event: a relay that moved to another host or network counts in its new group, and the row says so with its `as_of`. An operator key and a software name are what the relay states.

<a id="holder-groups"></a>**The relays of a run are rows, never parameters** ([#rejected](#rejected)). The statement reads the place of each relay from the rank rows of the run and its host and network from `relays`, as arrays in one scalar subquery. A group that is a text has two arrays: its number, which the statement compares, and its name, which becomes the key. A run writes the group of each relay with a rank row in each census dim, with a number per group, into the working table `holder_groups`: once, after the rank rows, into a table made new ([#working-new](#working-new)). The statement reads it as it reads the network, so a run counts with one set of groups while the census writes. Before the first round of the census every relay is a group of its own.

The names say what this installation saw: "seen on no other host", never "would be lost". The limits of "seen only here" hold for every `no_other_*` row ([#seen-only-here](#seen-only-here)). The restricted kinds are left out of every dim but `rank`.

Built by the monthly job ([#monthly](#monthly)), for the months 2020-01 to 2039-12: the two overflow values of `mon` have no row, as in `author_volume_month` ([#author-volume-month](#author-volume-month)). The statement holds one event at a time and its result cells. `bb.holder_month` adds the kind-less coverage of M; `bb.relay_cover` gives the `cover` rows with the relay, the events of the relay and the cumulative share. The table keeps only its latest state per month. `stats one-group` ([api.md#res-stats](api.md#res-stats)) reads the rows `no_other_*`, over the sum of the rows `cover`.

Questions: q-112 (`cover`), q-114 (`no_other_*`), q-104, q-115 (the share of the largest relays, from the `rank` rows). Needs: provenance `all`; the census of v0.5 for its dims. Measured, month 2026-03 of the whole test corpus (210,230,949 address sightings; own engine, 4 threads, a memory limit of 0.80 GB, one slice, address rows with no relay map, the arrays sent with the statement): 26.3 s, a peak of 584 MiB, 9.40 GiB read; 1,510 rows, 35 KiB. Run with the arrays read by the statement, on a fixture of 3,009 events and 40 relays (ClickHouse 26.8.59.11): the rows of a direct query, in one slice and in two; 56 MiB with 30,037 relays with a rank row. Not measured: this form on a whole month.

Release: v0.4 (`rank`, `cover`, `no_other_host`, `no_other_network`); v0.5 (the census dims)

<a id="relay-list-stats"></a>
### relay_list_stats

```sql
CREATE TABLE bigbrotr.relay_list_stats (
  class   Enum8('relay' = 1, 'size' = 2, 'age' = 3, 'known' = 4, 'active' = 5),
  key     String,
  authors UInt64,           -- authors (current kind 10002 lists)
  declarations  UInt64,     -- classes relay and known: (author, URL) rows of relay_list; else 0
  write_authors UInt64,     -- class relay: authors that declare it for writing (no marker, or write); else 0
  read_authors  UInt64,     -- class relay: authors that declare it for reading (no marker, or read); else 0
  as_of   UInt16
) ENGINE = MergeTree ORDER BY (class, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

What the current relay lists declare, over all authors. Made at the end of a run of the day job from `relay_list`, `current`, `author_day` and the registry, one statement per class, put in place at once. The class `relay` holds each pair of an author and a relay, and 1,000 lists that each name 19,000 relays are 19 million of them: where they do not fit, its statement is cut in two between its lowest and its highest relay ([#slice-cut](#slice-cut)). Test `relay_list_stats::lists_of_every_relay_are_cut`.

| Class | Key | Row |
|---|---|---|
| `relay` | the canonical relay id | the authors whose list names the relay (through `relays.url` and the relay map), and of them those that declare it for writing and for reading |
| `size` | the number of URLs of a list; 20: 20 or more | the lists of that size; a list with no URL has no row in `relay_list`, so the size 0 comes from the kind 10002 winners of `current` |
| `age` | the age of the list in whole years at the cut, as `list_age` of [#author-dist](#author-dist) | the lists of that age |
| `known` | `not_known`: the URL is no relay of the registry; else the state and health of the relay at the end of insert day *d*: `up`, `down`, `unknown`, `dormant`, `blocked` | the declarations, and the authors with one |
| `active` | `listed`, `not_listed` | the authors of the last ended month (`author_day`), by whether they have a list |

The list of a removed month counts in `relay`, `size` and `known`, for `relay_list` keeps it ([#lists-of-removed](#lists-of-removed)); `age` and `active` read `current`, which loses it at its next rebuild.

The state and health of class `known` are those of the latest `relay_state_log` row of the canonical relay with `at` before the end of day *d*, so a second run for the day writes the same rows; a relay with no such row, or an active one with no health yet, is `unknown`. A URL that the URL rules reject is in no row (`relay_list` drops it). "Declared relays that do not answer from this installation" is the `down` and `dormant` rows; "not known here" is `not_known`: a relay that no source of this installation named ([census.md#sources](census.md#sources)). Health is the health of [census.md#life-cycle](census.md#life-cycle), from this installation.

Questions: q-116. Needs: `lean` or `full` for kind 10002. Measured on synthetic rows (6.0 M rows of `relay_list` from 1.5 M lists, 10,000 relays; 26.8.59.11, 4 threads, limit 763 MiB, a loaded host): the five statements in 14 s together, the largest with a peak of 492 MiB.

Release: v0.4

<a id="relay-first"></a>
### relay_first

```sql
CREATE TABLE bigbrotr.relay_first (
  relay    UInt32, month Date,                      -- canonical relay, mon_date(created_at)
  declared Enum8('yes' = 1, 'no' = 2, 'unknown' = 3),  -- the author declares the relay at created_at (#write-relay-span)
  ins      UInt16,
  arrived_first UInt64,     -- events whose first local live arrival came from this relay
  arrived_live  UInt64      -- events that the relay delivered live on the insert day of their first pair: the denominator
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, declared, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The statistic is named "first live arrival at this host came from R". Of the events that R delivered on a live socket on the day they were first seen (`arrived_live`), `arrived_first` counts those whose first local live arrival, in milliseconds, came from R; at equal milliseconds the lower relay id takes it, as in `day_events`. It is not "R is the fastest relay": the time holds the network distance from this host to each relay, and only relays with a live socket enter ([collect.md#relays](collect.md#relays)). The split by `declared` answers "does an event arrive first on a relay that its author declares".

The step is the job file `crates/jobs/sql/relay_first.sql`, slice by slice ([#parts](#parts)): the events with no pair before the insert day (`k_before = 0`) and a live arrival, each joined with the version of its author's list that held at `created_at`, one row for each relay of `lr`. It reads `day_events` and `write_relay_span` only: the pass keeps there the author of each event and the relays with a live arrival on the day of the change (`pubkey`, `lr`, [#day-job](#day-job)). Only local live rows count, and an event with no live arrival is in no row, as in `delay_first` ([#delay-first](#delay-first)). The kinds that one-time keys sign (`one_time_kinds`, [#author-kind](#author-kind)) are left out: such a key declares no relay, and its events would fill `unknown`. The two counts of an event are fixed on the day it is first seen; `declared` rests on the versions stored up to that day, as in `relay_lag` ([#lists-by-day](#lists-by-day)). A version that `prune --marked --to meta` lowered ([data.md#marked-level](data.md#marked-level)) has no tags, so a rebuild after it says `unknown` too. An event with `created_at` 2^64 − 1 has `declared` = `unknown`, here and in `seen_only_here` ([#seen-only-here](#seen-only-here)); measured on the fixture of the claims (22 cells, all in the month 2040-01-01). The table has no partition key, as every table of a day step ([#in-place](#in-place)): the answer over all relays for a month reads the table whole. Questions: q-117. Needs: provenance `all`, live collection, `lean` or `full` for kind 10002 (else `declared` is `unknown`). Not measured: the test corpus has no live arrival times.

Release: v0.5

<a id="restricted-served"></a>
### restricted_served

```sql
CREATE TABLE bigbrotr.restricted_served (
  relay  UInt32, month Date, kind UInt16,          -- canonical relay, mon_date(created_at), a restricted kind
  ins    UInt16,
  events UInt64             -- events of the kind that the relay gave this installation with no AUTH
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The step is the job file `crates/jobs/sql/restricted_served.sql`: a count of the rows of `day_pairs` whose `la` is one of the insert days.

"Restricted kinds served with no AUTH": the events of the restricted kinds ([collect.md#restricted](collect.md#restricted)) that a relay returned to this installation on a `live` or `req` request with no NIP-42 AUTH. The installation is never a party of such an event, so a relay that follows NIP-17 and NIP-42 returns none. `la` of `day_pairs` is the insert day of the first such row of the pair (`src = 0`, method `live` or `req`); a `neg` row announces an id and gives no event, and a `live_auth` or `req_auth` row was served after AUTH, so neither counts. It is read beside the events of the kind on the relay (`relay_kind_month`), and it says nothing about a relay that this installation does not read by `live` or `req`. Questions: q-144. Needs: provenance `all`; the kind stored at any level. Not measured.

Release: v0.5

<a id="gone-month"></a>
### gone_month

A view, with no table and no step: `bb.gone_month` sums `relay_removal_month` over the relays, per audit month and month of the event. It answers "what did the audited relays stop returning, by cause, and how old were the events". It reads the whole table, because the relay is first in its key: a row per relay, audit day and window month. On rows made up, with 2 threads: 2 M rows, about one audit month of 5,000 relays, took 0.15 s, and 24 M took 1.9 s; no live audit data yet.

`audited` keeps the rule of that table: per relay the ids of one pass, the largest of the days of the month, then the sum. The one share is `unexplained_audited / audited`: a relay with `audited` = 0 (a paged relay, whose `gone` rows come from spot checks) has no denominator, so its `unexplained` rows are in `unexplained` and not in the numerator of the share. The other causes are removals that the NIPs allow. `relays` is per audit month and month of the event: a relay audited in several windows is in several rows, so its sum over the rows of an audit month is not "relays audited"; that number is the relays with `audited` above 0 in `bb.relay_removal_month` for the month. Both months are calendar months (`toYYYYMM`), never an overflow value of `mon`. Questions: q-118. Needs: provenance `all` and the audit.

Release: v0.5

<a id="relay-census-day"></a>
### relay_census_day

```sql
CREATE TABLE bigbrotr.relay_census_day (
  day    Date,
  scope  Enum8('known' = 1, 'answered' = 2),   -- every relay of the registry at the end of the day; those with an answered round on the day
  dim    LowCardinality(String),
  value  String,
  relays UInt32,            -- relays of the scope with this value
  counted UInt32,           -- relays of the scope that the dim counted: the denominator of the row
  addresses     UInt32,     -- distinct addresses of the relays of the row outside the CDN ranges
  addresses_cdn UInt32      -- distinct addresses of the relays of the row inside them
) ENGINE = ReplacingMergeTree ORDER BY (day, scope, dim, value)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The relays as a population, per ended UTC day: how many relays have each value of each fact. A step of the day job (`crates/jobs/sql/relay_census_day.sql`) with the days of the census, as `relay_reach`: it writes a day once a census round has finished after its end ([#reach-cut](#reach-cut)) and `relay_health_day`, whose job runs before the day job, has the day. It reads the row of each relay in `relay_health_day` and its latest census check of each type that ran in the 7 days up to the end of the day (start value). A re-run reads the same rows and writes the same rows; a rebuild runs the step for every day. A read names its scope: the row `all` of scope `known` is "relays known", the relays of the registry at the end of the day, and the row `all` of scope `answered` is "relays answered", the headline `relays_answered`, with 0 on a day that no relay answered; a share of a dim is taken inside one scope.

| Dim | Values | `counted`: the relays of the scope with | From |
|---|---|---|---|
| `all` | `''` | a row in the registry | `relays` |
| `state`, `health` | the state and the health at the end of the day | a state; a health (the active relays) | `relay_health_day` |
| `network`, `source` | the network; the discovery source | a row in the registry | `relays` |
| `country`, `asn`, `cdn` | the country, the AS number, the CDN provider of the address of the latest answered `open` check; a CDN address has the country `cdn` | such an address | `checks`, `ip_info` |
| `ipv6` | `yes`, `no`: the latest `open` check that tells it connected over IPv6 (`tcp_v6` = `ok`) | an `open` check that tried IPv6, or that found another address and none of IPv6: not a relay of an overlay network, nor one whose IPv6 address this host has no route to | `checks` |
| `software`, `version` | the NIP-11 `software`; `software` and `version` joined by a space | a NIP-11 document at the end of the day | `relay_health_day.doc`, `docs.facts` |
| `nip_declared` | one row per declared NIP | a document | `docs.facts` |
| `nip_tested` | `11`, `42`: the NIPs of `tested_nips` that a check shows ([census.md#checks](census.md#checks)), in the 7 days; not 77, which is the class of a relay now and has no day | a `nip11` check; a `read` check: one denominator per NIP | `checks` |
| `requires` | one row per stated requirement: `auth`, `payment`, `restricted_writes`, `pow` | a document | `docs.facts` |
| `retention_declared` | `yes`, `no`: the document states a retention entry | a document | `docs.facts` |
| `read` | the status and reason of the latest `read` check (`ok`, `auth-required`, `payment-required`, `restricted`, another reason) | a `read` check | `checks` |
| `write` | the status and reason of the latest write probe (`ok`, `ok after-auth`, `auth-required`, `payment-required`, `pow`, `restricted`, another reason), and `stored` and `retained` as one value more, read together by the table of [census.md#write-probe](census.md#write-probe): "stored, kept 24 h" for an event that both found. It is that of the newest event that has its answer a day later, because the event of the last probe never has it yet; without one, "stored" or "not readable yet" of the newest event | a write of the probe | `checks` |
| `tls_verify`, `tls_issuer` | the `verify` result and the issuer organisation of the latest `ssl` check of the host | an `ssl` check (`wss` relays) | `checks`, `certs` |
| `operator` | the `pubkey` that the document states, 64 lower-case hex characters, for a key that at least 2 relays state; `''` for the keys of one relay | a stated key | `docs.body` |
| `operator_relays` | the number of relays of one stated key; 20: 20 or more | `relays` and `counted` count stated keys here, not relays | `docs.body` |

Every row carries its denominator, `counted`: the rows of a dim do not add up to it where a relay has several values (`nip_declared`, `nip_tested`, `requires`) or none (a document that states no `software`). `addresses` and `addresses_cdn` are distinct counts of one row and are never summed over rows. Declared values are what the relay states (`software`, `version`, `nip_declared`, `requires`, `retention_declared`, `operator`); measured values are what this installation's checks got (`read`, `write`, `nip_tested`, `tls_verify`, `ipv6`): the two are never one row. Each value follows the rule of the same field of the relay document ([api.md#res-relay](api.md#res-relay)), on the rows of the day's window; a relay page shows the latest rows, which can be newer. A check that did not run (`skip`), one with the status `unknown` and a row of a round stored `unknown` are no evidence. The AS and the country of an address are those of its last look-up up to the end of the day, however old: `net` and `geo` run when an address or an edition is new ([census.md#checks](census.md#checks)). An alias URL is counted under its canonical relay, whose own rows come before those of the alias. A free-text value is cut at 64 characters. `stats relay-census` ([api.md#res-stats](api.md#res-stats)) reads every dim but `operator_relays`, and `/map` the dim `network`.

Questions: q-120, q-49 (relays answered, new and `dormant` per day, as counts), q-46 and q-47 (over time), q-115 (the share of the largest software, AS and country). Needs: the census (v0.3 for `all`, `state`, `health`, `network`, `source`, `ipv6`; v0.5 for the rest). Not measured: about 2,000 to 3,000 rows a day (estimate).

Release: v0.5

<a id="claim-tests"></a>
### Tests of the claims

Each statistic that rule 11 names has one test. The test builds a fixture that holds the case that the name must survive, runs the table's job, and checks that the table equals its direct query on the record ([code.md#integration](code.md#integration)). The direct query is the definition of this file written as one plain SQL query over `events`, `sightings`, `sessions`, `transitions` and `retention`, with no working table.

| Test | Release | The confounding case in the fixture |
|---|---|---|
| `write_relay_span_equals_versions` | v0.4 | an author with three versions out of arrival order, two versions with the same `created_at` (the lowest id wins, the other gets an empty span), a version dated more than 86,400 s after its arrival (it does not compete), a version at `meta` (`unknown`, `list_not_kept`), a `read` relay (never a write relay), an alias URL (counts for its canonical relay) |
| `authors_exclude_one_time_keys` | v0.4 | a key with only kind 1059 events, one with only a kind 445 event, and a key with kinds 1059, 445 and 1: the first two are in `one_time_keys` and in no row of `author_day`, `active_authors`, `author_relay` or the new-author counts; the third is an author, counted by its kind 1 events only |
| `seen_only_here_equals_direct` | v0.4 | an event on one relay and on an alias of it (seen only here), on two canonical relays (not), on one relay and an import pseudo relay (seen only here), a kind 4 event on one relay (left out), and one event each with `declared` `yes`, `no` (the author's list of that time names another relay, the current list names this one) and `unknown` (no list version, a version at `meta`) |
| `overlap_groups_two_way` | v0.4 | a small relay whose events are all on an aggregator (one-way: two groups, "the events of A are also on B"), two relays that hold the same events (one group), and an aggregator that contains three small relays (four groups, never one) |
| `replication_month_equals_direct` | v0.4, v0.5 | an event on two relays of one content group (`content_groups` 1, `seen_at_any_time` 2); from v0.5 an event with a `gone` row and no `back` on one of its relays (`held_at_last_audit` one less), one with `gone` then `back` and one with `gone` then a sighting by another method and no `back` (no change), and a kind 4 event below a horizon (no change) |
| `coverage_tables_equal_sessions` | v0.4 | a relay whose first event is younger than M and a relay with horizons over more than a tenth of M (both `partial`, not `relays_covered`); a large relay that refused M and many small relays that covered it (`weighted_share` below the plain ratio, `low_coverage` set by it) |
| `outbox_share_direct` | v0.4 | an author with events before and after a list change (only the events of the version that names R are expected on R), a kind 4 event (not expected), an event outside every covered window of R (not expected), an event below a retention horizon of R (not expected), a replaced version, a deleted event and an expired event, each with a sighting on R (in neither number, [api.md#outbox-counted](api.md#outbox-counted)), an event of a month that a `provenance` row of `prune_log` removed after the last closed day (not expected, and `reason` `removed` where every event is of such a month), a relay that is not collected (`reason` `not_collected`), and undeclared relays with a `declared_share` of 0, 0.49 and 0.5 (each in the list, with its share) |
| `deletion_targets_same_author` | v0.4 | a kind 5 that names an event of another author (left out), one that names an id that is not stored (`id_not_stored`), and one that names a coordinate of another author (left out) |
| `removal_causes_equal_direct` | v0.5 | the fixture of [#removal-causes](#removal-causes) |
| `removal_table_equals_audit_rows` | v0.5 | a relay audited every day in a month younger than 30 days: `audited` is the ids of one pass, not 30 passes; a paged relay with `gone` rows from spot checks only (`audited` 0, "not audited", no share); restricted kinds in the audit sessions (never counted) |
| `relay_lag_declared_only` | v0.5 | copies on a relay that the author declared at `created_at` (counted, with a lag under 1 s in its millisecond bucket) and copies on a relay that the author does not declare, or declared only in a later version or in one that came on a later day (not counted) |
| `author_volume_month_equals_direct` | v0.4 | an author with events of two kinds of one family (one author of the family, not two), keys with kind 1059 or kind 445 events only (in no row), an author with one event (`b` = 1, and `in_no_other`), 1,001 authors of one kind (`top` holds 1,000) |
| `author_cohort_equals_direct` | v0.4 | an author active in three months with a gap (`new`, `left`, `returned`), an author of one day (`one_day`), an author with an event before 2020 (its first month is its first month from 2020), an event with a `created_at` after the run (in no cell), the running month (no row) |
| `holder_month_equals_direct` | v0.4 | an event on two relays of one host (`no_other_host`, not `on_one_relay`), on a relay and its alias (one relay), on a clearnet and a Tor relay (no `no_other_network` row), a kind 4 event (left out), and an event that the largest relay does not hold (`cover` at the second position) |
| `relay_first_live_only` | v0.5 | two live arrivals of one event 1 ms apart (the first relay gets it), a `req` sighting before both (not counted), an event first seen the day before (in no row), an author with no list version (`unknown`), a live kind 1059 and a live kind 445 event (in no row) |
| `restricted_served_anon_only` | v0.5 | a kind 1059 event served by `live` (counted), by `live_auth` (not), announced by `neg` (not), imported (not); a rebuild gives the rows of the day job (no row with `ins` 0) |
| `facets_say_what_was_tagged` | v0.8 | a kind 1 with only `mention` `e` tags (a note), a positional reply, a quote; a `client` value of one key and of three keys, and one note with two rare hashtags (each in a row of its own, because the table has room); a hashtag of nine 3-byte characters (whole); a reaction with empty content (`+`); a note stored at `lean` (no `nsec` row); a kind 1059 event and one of kind 445 (no facet) |
| `delay_first_late_classes` | v0.5 | a burst of 20 late first live arrivals on one address in one minute (`sync`), a late event whose `created_at` a history session of another address covered and that ended the day before (`backdated`), a late event with a session that ended on the insert day (`unclassified`), and a kind 1059 event 2 days old (not in the table) |

The SQL of this file for `write_relay_span` (input and read), `day_events`, `author_kind` (reads), `author_day`, `active_authors`, `author_relay`, `relay_declared`, `seen_only_here`, the removal causes and `bb.relay_removal_month` was run on ClickHouse 26.8.59 on one fixture with the cases above (alias, import pseudo relay, list versions with a tie and a future version, a `meta` version, one-time keys, a sync burst, a covered and a saturated second, a skipped kind, each removal cause, two audit passes): each result equalled a direct computation of the definition from the raw rows (measured). It shows what the steps compute, not their cost at size. The coverage denominators ([#coverage](#coverage)) were run the same way on their own fixture. The SQL of `overlap`, the content groups and `replication_month` (`content_groups`) was run the same way on a fixture with the cases of `overlap_groups_two_way` and `replication_month_equals_direct`, a chain of three relays where the two ends do not pair, a pair under the shared-events threshold, a relay outside the stored set, an alias address, an import pseudo relay and a sighting after `as_of`, in two slices and in one: each result equalled the hand values and a direct computation of the definition (measured). The outbox check is in [api.md#res-author](api.md#res-author), run the same way on the fixture of `outbox_share_direct`.

Release: v0.4 (first set); v0.5 (the audit and the second set)

<a id="v08"></a>
## The tables of v0.8

Five questions about what relays give and keep, each answered only on events that the relay was expected to hold or was asked for, each with its denominator ([#rules](#rules)). Two tables are per period (`arrival_spread`, `id_checks`) and run in the job per insert day; so do the facets at the end of this section ([#day-tags](#day-tags), [#facet-day](#facet-day)). Four are recomputed per month by the monthly job ([#monthly](#monthly)): `deletion_compliance`, `no_holder_left`, `selective_absence` and `selective_absence_author`; they keep only their latest state, so a request with `as_of` gets `422 cut-not-kept`, as for `overlap` ([api.md#cut](api.md#cut)). Three shared blocks are inputs and are defined once elsewhere: the declared write relays of an author at a time (the block `write_relay_span` of this file), the removal causes (the section on removal causes of this file) and the author (the vocabulary row "author" of [README.md#vocabulary](README.md#vocabulary)).

Each step below ran on a small fixture in the design pass (ClickHouse 26.8.59.11): `arrival_spread` and `id_checks` equal their direct queries in both directions, also after a step ran twice; the four month tables equal a fresh run at a later `as_of`, and their classes match the cases the fixture was built with (measured; condition 5 of selective absence, the NIP-11 limits, was not in the fixture). Sizes and times are not measured.

Names: the test `stats_words_v08` checks that no v0.8 document, CLI text or page prints "propagation", "censorship", "evidence", "lost from Nostr" or "availability" for a number of these tables ([../EXIT.md#v0.8](../EXIT.md#v0.8) row 5). It reads what the product prints (documents, CLI text, pages), never the sentences of this specification, which name the words to say what is not printed.

Start values of this section: k = 3 other relays, the horizon H = 7 days, the margin of 1 h, the list-honour rate 0.8, 20 expected events on 5 distinct days, the selective shares 0.9 and 0.1, the grace of 1 h after a deletion request.

Release: v0.8

<a id="arrival-spread"></a>
### arrival_spread

"Arrival spread across relays": for one published event, the time between its first and its last live arrival here from distinct relays, within 7 days of the first one, by the clock of this host. H is these 7 days, and the clock counts also while it was wrong. It is not propagation: it does not say how an event came to each relay. Clients send to several relays, other clients send again, and some relays copy events from others. It is measured from this host, on the relays it holds live sockets to.

```sql
CREATE TABLE bigbrotr.arrival_spread (
  month UInt32,           -- YYYYMM of created_at
  kind  UInt16,
  kb    UInt8,            -- band of k, the relays with a live arrival within H: 2, 3 (3-4), 5 (5-9), 10 (10-19), 20 (20-49), 50 (50 and more)
  b     Int8,             -- 0: spread under 1 ms; i: 2^(i-1) <= spread < 2^i ms
  ins   UInt16,           -- the insert day of the step
  n     UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, kb, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- the step of insert day d: the events whose first local live arrival is on day d - 8, so their horizon has ended
INSERT INTO bigbrotr.arrival_spread
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, toInt8(0), toInt8(floor(log2(s)) + 1)) AS b, {d}, count()
FROM (
  SELECT created_at, id, any(kind) AS kind, groupArray(t) AS ts, arrayMin(ts) AS t0,
         arrayFilter(x -> x <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM (SELECT created_at, id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS r,
               any(kind) AS kind, min(toUnixTimestamp64Milli(first_seen)) AS t   -- first live arrival on r, ms
        FROM bigbrotr.sightings
        WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings
                                   WHERE ins IN ({d} - 8, {d} - 7) AND method IN ('live', 'live_auth') AND src = 0
                                     AND toDate(first_seen) = toDate({d} - 8))
          AND method IN ('live', 'live_auth') AND src = 0 AND ins <= {d}
          AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
        GROUP BY created_at, id, r)
  GROUP BY created_at, id
  HAVING toDate(toDateTime64(t0 / 1000, 3, 'UTC')) = toDate({d} - 8) AND k >= 2)
GROUP BY month, kind, kb, b;
```

Rules: only local live arrivals (`src = 0`, `live` or `live_auth`) count, as in `delay_first`; a `req`, `neg` or `import` time is never an arrival ([#rules](#rules)). An event is in the table once, on the step 8 days after its first live arrival, so the first rows are those of the insert day 8 days after the first start of collect, and until then the answer names that day (`first_day`); a live arrival after the horizon does not change it. A live row is written within seconds of its arrival, so its `ins` is the day of `first_seen` or the day after (an epoch sealed after midnight); the step reads both. A rebuild reads one month of `created_at` at a time, cut where a statement does not fit ([#slice-cut](#slice-cut)), and gives each event the insert day of its step, 8 days after its first live arrival, up to the last closed day, so it writes the rows of the day job. An event of a removed month that came again has no row: its earlier arrivals are gone, so its first one is not known. The read gives, per (month, kind, band of k), the bucket of the nearest-rank p50 and p95 and the largest bucket, always with `n` and the band: the spread grows with k, so two bands are never pooled. The view `bb.arrival_spread` gives the buckets, each with its two bounds, its band and its events, and the read finds these three among them. Questions: q-65. Needs: provenance `all`, live collection. Not measured on real data: the test corpus has no live arrival times, so the table is empty there ([#delay-first](#delay-first)). Test: `arrival_spread_equals_direct` (a fixture with a live arrival after the horizon, a `req` sighting, an alias address, an import pseudo relay and a step run twice).

Release: v0.8

<a id="id-checks"></a>
### id_checks

"Answers to id checks": what a relay did when this installation asked it for one event by its id. That request is a spot check ([data.md#samples](data.md#samples)). The claims select different ids, so the table keeps them apart and the read publishes two rates, never one pooled rate:

- **announced and not served**: of claim `announced`, `not_served / (served + not_served)`. The relay listed the id in its NIP-77 set and did not give it.
- **claimed absent and served by id**: of claims `known` and `elsewhere`, `served / (served + not_served)`. The walk or the set said "not here", and the relay gave the id when asked by id. A `not_served` answer here is the expected outcome (most such ids are gone, or were never sent to the relay), so only `served` carries information. The rate is about kinds without versions: a spot check takes no id of a replaceable or addressable kind ([collect.md#spot-checks](collect.md#spot-checks)), so `served` is never a replaced version that the relay is right to leave out.

Claim `deleted_target` is read by `deletion_compliance` only. A rate is printed only with at least 20 classified answers (`served + not_served`); `not_checkable` is printed beside it and is never a zero.

```sql
CREATE TABLE bigbrotr.id_checks (
  relay UInt32,           -- canonical
  month UInt32,           -- YYYYMM of asked_at
  claim Enum8('known' = 1, 'announced' = 2, 'elsewhere' = 3, 'deleted_target' = 4),
  ins   UInt16,
  served UInt64, not_served UInt64, not_checkable UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, claim, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- {m1} to {m2}: every month in the step of a day, one month in a rebuild
INSERT INTO bigbrotr.id_checks
SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical,
       toYYYYMM(asked_at) AS month, claim, ins,
       countIf(outcome = 'served'), countIf(outcome = 'not_served'), countIf(outcome = 'not_checkable')
FROM bigbrotr.samples FINAL
WHERE ins BETWEEN {d1} AND {d2}
  AND toYYYYMM(asked_at) IN (SELECT toYYYYMM(asked_at) FROM bigbrotr.samples
                             WHERE ins BETWEEN {d1} AND {d2} AND toYYYYMM(asked_at) BETWEEN {m1} AND {m2})
GROUP BY canonical, month, claim, ins
SETTINGS defer_partition_pruning_after_final = 0;
```

The step reads only the partitions of `samples` with a row of its insert days. By default the engine skips no partition under `FINAL`, because a key can be in two of them; a sample written again has the same `asked_at`, so here it cannot (measured on 1 M rows in 9 months, ClickHouse 26.8: 0.26 M rows read, with the default 1.35 M).

A rebuild reads `samples` per `asked_at` month, the partition of that table, in place of the `created_at` month of step 4 ([#rebuild](#rebuild)). `samples` months that `prune --before` or `keep` removed keep their rows here (step 5). A prune that removes only samples writes no row of `prune_log` ([data.md#prune](data.md#prune)), so the copies of the rows in `prune_stats` say which months these are: `samples` holds no row of an insert day that the copy counts ([data.md#prune-stats](data.md#prune-stats)). Samples of such a month that come later are of later insert days, and add to it. The view `bb.id_checks` adds the two rates and their counts. Questions: q-68. Needs: history collection (spot checks run in every history session). Measured: on the fixture only. Test: `id_checks_equals_direct`, `id_checks_rates_never_pooled` (a paged relay with only `known` samples has no "announced" rate, not a rate of 0).

Release: v0.8

<a id="deletion-compliance"></a>
### deletion_compliance

What each relay did with the published events that a deletion request of their author names, when it held them as the request reached it. R is such a relay, the request a valid one, and each of the events a target. A target that R gave before, and whose removal was in force ([data.md#presence](data.md#presence)) when the request came, is not one that R held; an audit that still ran then proves no such removal ([data.md#two-times](data.md#two-times)). R counts only when R has a sighting of the request itself, because a relay that never received the request cannot comply with it. Targets are those of the same author only ([#deletion](#deletion)): the event of an `e` tag (not a kind 5 or 62: a request on a request has no effect), every version of an `a` coordinate at or before the request, and for a kind 62 scoped to R or to all relays (`ALL_RELAYS`) the author's events at or before it. An event of the `restricted` set ([collect.md#restricted](collect.md#restricted)) is no target here, and neither is a gift wrap that tags the author with `p` (NIP-62): no check samples one and no audit marks one gone, so nothing is known of it but its number, and that number beside the public request would say how many private messages its author has. Of the requests of one author that name a target in one way, the last one counts, by `created_at`; `t_req` is the first sighting on R of any request that counts. The ways are the id, the coordinate, and each scope of a kind 62 ([#deletion](#deletion)): a request asks only the relays of its own scope, also when the author signs one per relay in the same second, and of two with one scope and one `created_at` the higher id counts. So a second request takes the place of the first: a relay that removed the target after the first one leaves the table, because it held nothing when the second one came, and so does a relay that never got the second one; a relay that kept the target and got the second one stays. Authors who ask again lower the share of the relays that complied.

| Class | Latest evidence on R after `t_req` + 1 h (`t_req`: the first sighting of the request on R) |
|---|---|
| `still_served` | a spot check of claim `deleted_target` served the target ([collect.md#spot-checks](collect.md#spot-checks)), also when its session wrote a `back` row for that answer, or a `req` session got it: a `back` row of a walk; or an `ok` audit after one of these, which ended with no removal of the target in force: it says no more than the relay said before, as a relay can serve a target that it leaves out of its set |
| `still_announced` | a `back` row of a NIP-77 session that did not get the target by its id, or an `ok` audit of R whose window holds the target, that did not skip its kind and that ended with no removal of it in force ([data.md#presence](data.md#presence)), after no answer that served it: the target is still in R's NIP-77 set. Not of a replaced version, of which the silence of an audit says nothing ([data.md#silence](data.md#silence)) |
| `removed` | the check was not served; a `gone` row of the target on R, or a horizon of R that says something of it ([data.md#transitions](data.md#transitions), "Horizon"); or such an audit ended with a removal of it in force: the audit did not find it again, and it writes no second row. None of the three counts when a sighting of the target on R is at or after it: R then gave the target again |
| unknown | no evidence |

```sql
CREATE TABLE bigbrotr.deletion_compliance (
  month UInt32,            -- YYYYMM of created_at of the target
  relay UInt32,            -- canonical
  kind  UInt16,            -- kind of the target
  told  UInt64,            -- targets R held when the request reached R, with a sighting of the request on R
  still_served    UInt64,
  still_announced UInt64,
  removed         UInt64,  -- unknown = told - still_served - still_announced - removed
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The month step is the job file `crates/jobs/sql/deletion_compliance.sql`. The run finds the requests once for the month, into four working tables of its own that it drops at its end: `deletion_hits_part` (what the requests name of the events by their id or address; it looks in `deletion` only for the events that `month_events` says are asked for, once for each), `deletion_asked_part` (when each relay first gave a request of an id or an address that they name, once for it and not beside each event, because an address can have many versions and one second many requests) and `deletion_vanished_part` (the same for the requests to vanish, by author, because an author can have many events and many requests), and `deletion_checked_part` (the spot checks of these events). Each is cut by its keys when it does not fit ([#slice-cut](#slice-cut)), `deletion_vanished_part` by the hash of the author and the scope, so that the requests of one author are cut too, and `deletion_asked_part` by the target and then by the id of the request, because one second can have any number of requests that name one target. A slice reads of each only what its own events and their authors need. Tests `deletions::the_requests_of_others_hold_no_slice`, `deletions::an_address_asked_for_many_times_stands_once`, `deletions::the_requests_of_one_second_are_cut`. Then the slices of the targets, from `month_events`, read those by their keys: the relays that held a target when the first of its requests reached them, and the latest evidence after it. So the cost follows the events of the month: no slice reads `deletion`, whose targets lie all over its key, or `samples`, which is in the order of its relays. Measured (ClickHouse 26.8.73, 4 threads): 1 M events of a month, 2 M rows in `deletion`, 8 slices: 19 M rows read and 9 s of CPU; twice of each and 16 slices: 43 M and 17 s. A target carries every audit and every horizon of its relay, so the statement takes 1,024 rows at a time, and its evidence is a list as long as those. The fixture test compares it with a direct computation written apart.

The read publishes, per relay and month, `still_served`, `still_announced` and `removed` with `told` as the denominator and unknown beside them. On a NIP-77 relay without an id check the answer is "still announced", never "still serves". Questions: q-30. Needs: `lean` or `full` for kinds 5 and 62, provenance `all`, the audit for `still_announced`. Test: `deletion_compliance_equals_direct` (a fixture with a relay that never had the request, a relay that served the target to the id check, a relay with a `gone` row, one with a `gone` row and one with a horizon over the target, each followed by an `ok` audit with no row (`removed`), a relay with a `gone` row and then a sighting by another method (not `removed`), an audit that skipped the kind (unknown), an audit after a served check (served), a target gone before the request (not told), and gift wraps for an author who vanished (not told)).

Release: v0.8

<a id="no-holder-left"></a>
### no_holder_left

"No audited holder still has it": published events whose copy is gone from every relay that this installation saw holding them, each audited after it was seen there. Other relays may still hold them. A holder is a canonical relay with a sighting of the event, from any source, no pseudo relay. An event counts in `none_left` only when every holder had an `ok` audit whose window holds the event after the first sighting there, and on every holder a removal of cause `unexplained` (the removal causes of this file) is in force ([data.md#presence](data.md#presence)). An event with a holder that was never audited is `not_audited` (unknown); an event with a removal of any other cause in force on a holder (retention, superseded, deleted, expired) is `caused` and out of the set. It does not say that the event is gone from Nostr.

```sql
CREATE TABLE bigbrotr.no_holder_left (
  month UInt32,            -- YYYYMM of created_at
  kind  UInt16,
  events      UInt64,      -- events with at least one holder
  not_audited UInt64,      -- a holder had no ok audit after its first sighting there: unknown
  caused      UInt64,      -- a holder's copy is gone for a stated cause: out of the set
  none_left   UInt64,      -- on every holder, audited, the copy is gone with the cause unexplained
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The month step is the job file `crates/jobs/sql/no_holder_left.sql`, one statement over the copies of `month_events` ([#month-events](#month-events)): whether an audit of the relay asked for the event (`audited`; an anonymous one says nothing of a copy that only authenticated sessions got, [data.md#silence](data.md#silence)), and the cause of a removal in force (`removed`). A removal of a horizon has the cause `retention`.

Restricted kinds are out: no `gone` row is written for them. Questions: q-69. Needs: provenance `all` and the audit (v0.5). Test: `no_holder_left_equals_direct` (a fixture with an event gone with the cause unexplained on every audited holder, an event back on one holder, an event that one holder gave again by another method after its `gone` with no `back`, an event with an unaudited holder, an event below a horizon, one below a horizon whose audit did not ask its kind, one that only an authenticated session got, and a superseded version).

Release: v0.8

<a id="selective-absence"></a>
### selective_absence and selective_absence_author

"Author-selective absence": standing events that a relay was expected to hold and does not, by relay and kind, and the authors whose events are missing on a relay that keeps those of others. R is the relay in this section; the counts are per (relay, kind) and per (relay, author, kind). This measurement cannot show censorship: the author's client may not have sent the events to the relay, the relay may admit writes per author (payment, allow lists, proof of work, NIP-70 protected events, size, rate or clock limits), and a removal can have a cause that no event records. BigBrotr never sends another person's event to a relay to learn R's own answer ([#later](#later)).

**Expected on R.** An event E of month M is expected on the canonical relay R when all of these hold:

1. R is a declared write relay of E's author at `created_at(E)` (the block `write_relay_span` of this file), and the author's events reach the author's other declared write relays at a rate of at least 0.8, which shows that the author's client honours the list: of the pairs of an event of M and a declared relay other than R that conditions 3 to 5 keep, the share with a sighting on that relay. An author who declares no other relay with such a pair shows nothing, and the condition does not hold. Or R served E to this installation before (a local sighting by a session that got the event, not by a comparison of ids), whatever the author declares.
2. At least k = 3 other canonical relays served E (any source, no pseudo relay).
3. The kind of E is not in the `restricted` set, and E has no removal cause (the removal causes of this file) other than `retention` and `unexplained`: a superseded version, a deleted event, an event of an author who vanished from R, and an event that expired by the end of the day of the run are out. A request that did not come here, or is stored without its tags ([#not-known](#not-known)), takes no event out.
4. An `ok` `req` or `neg` session on R, but one of the [present state](collect.md#present-state) alone, holds `created_at(E)` in its written window, does not skip the kind, and has its time of proof ([data.md#presence](data.md#presence)) at least 1 h after the first sighting of E anywhere, so that E existed when R was asked.
5. R's current NIP-11 document states none of `limitation.payment_required`, `limitation.restricted_writes`, a `limitation.min_pow_difficulty` above 0, or a `limitation.max_content_length` below `content_len(E)`. A relay that states one of the first three is reported apart, under its stated limit; an event above a stated size limit is out.

**Missing.** An expected event is `refused_or_never` when R has no sighting of it at all, inside the window of condition 4; `removed` when R served it before and a removal of it by an audit of R, of cause `unexplained`, is in force ([data.md#presence](data.md#presence)). `removed` counts only on relays with an `ok` audit that covers the event, and its denominator is `audited`, the expected events that a session of condition 4 asked for in an audit: with none of them audited `removed` is not known, and neither is the share of the missing events unless some were refused ([#not-known](#not-known)). An event that is gone with no such audit is not missing: what R has now is not known. A horizon of R in force above `created_at(E)` takes the event out of the set, also when R never gave it: a relay that keeps 30 days refuses nothing older.

**Selective.** The read publishes, per relay and month: the missing share `(refused_or_never + removed) / expected` per kind, and the (author, kind) cells with at least 20 expected events on at least 5 distinct `created_at` days whose missing share is at least 0.9 while the (relay, kind) share is below 0.1. Twenty events on one day are one failure of one client, so the day count is part of the cell.

```sql
CREATE TABLE bigbrotr.selective_absence (
  month UInt32,            -- YYYYMM of created_at
  relay UInt32,            -- canonical
  kind  UInt16,
  expected UInt64,
  refused_or_never UInt64,
  removed  UInt64,
  audited  UInt64,         -- expected events inside an ok audit of R: the denominator of removed
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.selective_absence_author (
  month UInt32, relay UInt32, author FixedString(32), kind UInt16,
  expected UInt64,
  days     UInt16,         -- distinct created_at days of the expected events
  refused_or_never UInt64, removed UInt64, audited UInt64,
  as_of UInt16
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, author, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The month step fills the working table `absence_pairs` from `month_events` slice by slice (made new at the start of each run and at its end, [#working-new](#working-new)): one row per pair of an event and a relay that conditions 3 to 5 keep and that condition 1 could make expected. Condition 1 needs every pair of the author's month, so the view `expected_pairs` applies it over the whole table. Then the step writes both tables from that view, once, after the last slice, so `days` counts each day of the month once:

```sql
CREATE TABLE bigbrotr.absence_pairs (    -- working table of the month step; not read by any surface
  relay UInt32, author FixedString(32), kind UInt16, created_at UInt64, id FixedString(32),
  class Enum8('present' = 1, 'refused_or_never' = 2, 'removed' = 3,
              'out' = 4),    -- fewer than 3 other relays served it: the pair counts for the rate of condition 1 alone
  audited  UInt8,            -- 1: inside an ok audit of the relay
  declared UInt8,            -- 1: a declared write relay of the author at created_at
  served   UInt8,            -- 1: the relay served the event to this installation
  reached  UInt8             -- 1: a sighting on the relay, by any method and source
) ENGINE = MergeTree ORDER BY (relay, author, kind)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- the view expected_pairs: conditions 1 and 2
WITH lists AS (
  SELECT author, relay, sum(n) OVER of_author - n AS others, sum(got) OVER of_author - got AS there
  FROM (SELECT author, relay, count() AS n, countIf(reached) AS got FROM bigbrotr.absence_pairs
        WHERE declared GROUP BY author, relay)
  WINDOW of_author AS (PARTITION BY author))
SELECT relay, author, kind, created_at, class, audited FROM bigbrotr.absence_pairs
WHERE class != 'out' AND (served OR declared AND (author, relay) IN (
  SELECT author, relay FROM lists WHERE others > 0 AND there * 5 >= others * 4));

INSERT INTO bigbrotr.selective_absence
SELECT {m}, relay, kind, count(), countIf(class = 'refused_or_never'), countIf(class = 'removed'), countIf(audited), {d}
FROM bigbrotr.expected_pairs GROUP BY relay, kind;

INSERT INTO bigbrotr.selective_absence_author
SELECT {m}, relay, author, kind, count() AS expected,
       uniqExact(toDate(toDateTime(least(created_at, 4294967295)))) AS days,
       countIf(class = 'refused_or_never'), countIf(class = 'removed'), countIf(audited), {d}
FROM bigbrotr.expected_pairs GROUP BY relay, author, kind
HAVING expected >= 20 AND days >= 5;
```

The SQL that fills `absence_pairs` is the job file `crates/jobs/sql/selective_absence.sql`; the fixture test compares it and the view with a direct computation written apart. Every surface prints the word "evidence" for no number of this table: it prints "expected", "missing" and the denominator, and the list of other explanations above. Questions: q-70. Needs: provenance `all`, the audit for `removed` (v0.5), `lean` or `full` for kind 10002 (`write_relay_span`), the census NIP-11 check for condition 5 (v0.5); a period without provenance reads "not recorded". Test: `selective_absence_equals_direct` with its confounding cases ([code.md#confounding-cases](code.md#confounding-cases)): an author whose client writes to one declared relay only (out by condition 1), 20 events on 4 days (no author row), a superseded version and a deleted event (out), a session that ended before the event was first seen (not covered), a relay that states `payment_required` (reported apart), a horizon (out) and a `gone` row on an audited relay (`removed`).

Release: v0.8

<a id="day-tags"></a>
### The facets of an event and day_tags

A facet is a name and a rule that gives an event zero or more values. The pass computes the facets of each new event once, in the statement that copies the bodies, from the tags that it reads there (`facets`, [#day-job](#day-job)): no step reads `events` again for a tag. An event stored at `meta` has no facet, and an event of a kind that one-time keys sign ([#author-kind](#author-kind)) has none: its key is no author. An event of a restricted kind ([collect.md#restricted](collect.md#restricted)) has none either: a facet table can name a word that one key used, and a reader with no token sees no word of such an event ([security.md](security.md)). `size`, `hour` and `level` count these kinds.

| Facet | Value | Events | Read by |
|---|---|---|---|
| `tag` | each tag name of the event, cut at 32 characters | every kind | `facet_month` |
| `hashtag` | each `t` value in lower case, cut at 64 characters | kind 1 | `facet_day` |
| `client` | the second element of the first `client` tag, cut at 64 characters | every kind | `facet_month`, `facet_day` |
| `bridge` | the protocol of the first `proxy` tag (NIP-48: its third element), lower case, cut at 32 characters | every kind | `facet_month`, `facet_day` |
| `media_host` | the host of each `url` entry of the `imeta` tags (NIP-92), lower case, cut at 80 characters | every kind | `facet_month` |
| `report_type` | the third element of the `p` and `e` tags (NIP-56), lower case, cut at 32 characters | kind 1984 | `facet_month` |
| `note` | `reply`: an `e` tag whose NIP-10 marker is not `mention` (a marked or a positional reply); else `quote`: a `q` tag; else `note` | kind 1 | `facet_month`, `facet_day`, `author_counts` |
| `reaction` | `+` (also empty content), `-`, `custom` (a `:shortcode:`), `short` (any other content of at most 8 characters), `other` | kind 7 stored at `full` | `facet_month` |
| `nsec` | `form`: the content holds a string of the form `nsec1` and 58 bech32 characters | kinds 0, 1, 42, 1111 and 30023 stored at `full` | `facet_month` |
| `reacted` (v0.10) | the key of the last `p` tag, 32 bytes, when it is not the author | kind 7 | `author_counts` |
| `reported` (v0.10) | each key of a `p` tag, 32 bytes, once, when it is not the author | kind 1984 | `author_counts` |
| `cited` | an event that this one refers to: a letter for the kind of reference, then the 32 bytes of the id ([#cited-day](#cited-day)) | kinds 1, 6, 7, 16, 1111 and 9735 | `cited_day` |

```sql
-- {facets}: the facets of one event, over tg = its tags at its richest level
if(kind IN bigbrotr.one_time_kinds OR has({restricted}, kind), [], arrayDistinct(arrayConcat(
  arrayMap(t -> ('tag', substringUTF8(t[1], 1, 32)), arrayFilter(t -> length(t) >= 1, tg)),
  if(kind = 1, arrayMap(t -> ('hashtag', substringUTF8(lowerUTF8(t[2]), 1, 64)),
                        arrayFilter(t -> t[1] = 't' AND length(t) >= 2 AND t[2] != '', tg)), []),
  arrayMap(t -> ('client', substringUTF8(t[2], 1, 64)),
           arraySlice(arrayFilter(t -> t[1] = 'client' AND length(t) >= 2 AND t[2] != '', tg), 1, 1)),
  arrayMap(t -> ('bridge', substringUTF8(lowerUTF8(t[3]), 1, 32)),
           arraySlice(arrayFilter(t -> t[1] = 'proxy' AND length(t) >= 3 AND t[3] != '', tg), 1, 1)),
  arrayMap(u -> ('media_host', substringUTF8(lowerUTF8(domain(u)), 1, 80)),
           arrayFilter(u -> domain(u) != '', arrayFlatten(arrayMap(
             t -> arrayMap(x -> substring(x, 5), arrayFilter(x -> startsWith(x, 'url '), arraySlice(t, 2))),
             arrayFilter(t -> t[1] = 'imeta', tg))))),
  if(kind = 1984, arrayMap(t -> ('report_type', substringUTF8(lowerUTF8(t[3]), 1, 32)),
                           arrayFilter(t -> t[1] IN ('p', 'e') AND length(t) >= 3 AND t[3] != '', tg)), []),
  if(kind = 1, [('note', multiIf(arrayExists(t -> t[1] = 'e' AND (length(t) < 4 OR t[4] != 'mention'), tg), 'reply',
                                 arrayExists(t -> t[1] = 'q', tg), 'quote', 'note'))], []),
  if(kind = 7, arrayMap(t -> ('reacted', unhex(t[2])), arrayFilter(t -> unhex(t[2]) != pubkey, arraySlice(arrayReverse(
       arrayFilter(t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$'), tg)), 1, 1))), []),
  if(kind = 1984, arrayMap(t -> ('reported', unhex(t[2])), arrayFilter(
       t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$') AND unhex(t[2]) != pubkey, tg)), []),
  -- refs = the e and q tags of the six kinds with a well-formed id, cites = the e tags among them
  arrayMap(x -> ('cited', x), arrayConcat(
    arrayMap(t -> concat(multiIf(kind = 7, '+', kind IN (6, 16), 'x', kind = 9735, 'z', 'r'), unhex(t[2])), arraySlice(multiIf(
      kind IN (1, 1111), arrayConcat(arrayFilter(t -> t[4] = 'reply', cites), arrayFilter(t -> t[4] = 'root', cites),
                                     arrayReverse(arrayFilter(t -> t[4] != 'mention', cites))),
      kind = 7, arrayReverse(cites), cites), 1, 1)),
    arrayMap(t -> concat('q', unhex(t[2])), arraySlice(arrayFilter(t -> t[1] = 'q' AND kind IN (1, 1111), refs), 1, 100)))))))

-- {content_facets}: the two facets that read content; computed only in the send with {content} true
arrayConcat(
  if(kind = 7, [('reaction', multiIf(content IN ('+', ''), '+', content = '-', '-',
       startsWith(content, ':') AND endsWith(content, ':'), 'custom', lengthUTF8(content) <= 8, 'short', 'other'))], []),
  if(kind != 7 AND position(content, 'nsec1') > 0 AND match(content, 'nsec1[02-9ac-hj-np-z]{58}'), [('nsec', 'form')], []))
```

**The content kinds.** Two facets read `content`: they are the first derived values that do. The pass reads `content` only for the kinds 0, 1, 7, 42, 1111 and 30023 (start value: the kinds whose content is text that a person wrote, and the reactions): the statement that copies the bodies runs twice, with `{content}` true for these kinds and false for every other kind, where it reads no `content` ([#day-job](#day-job)). One pass serves both facets; no pass over `content` exists for one question alone ([../../DECISIONS.md](../../DECISIONS.md), "The statistics questions q-108 to q-145"). `nsec` is "strings of the form of a private key": the checksum is not checked, the owner is not known, and the table holds counts, never an id. Measured on one test corpus day (own engine, 7 threads): the content of these five text kinds is 1.04 GiB of the 5.09 GiB of the day and holds 1,308 of the 1,518 events with such a string; the test took 0.71 s, and the class of the 2.7 M reactions 0.21 s.

```sql
-- per key, created day and kind: the new events with each facet value; filled slice by slice from day_new
CREATE TABLE bigbrotr.day_tags (
  facet LowCardinality(String), value String,
  pk8   FixedString(8), day Date, kind UInt16, fi UInt16,
  n     UInt32             -- new events of the key with this value
) ENGINE = MergeTree ORDER BY (facet, value, pk8, day, kind, fi) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived', min_parts_to_merge_at_once = 50;

INSERT INTO bigbrotr.day_tags
SELECT f.1 AS facet, f.2 AS value, toFixedString(substring(pubkey, 1, 8), 8) AS pk8,
       toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, fi, count()
FROM bigbrotr.day_new ARRAY JOIN facets AS f
WHERE created_at >= {a} AND created_at <= {b} AND readded = 0 AND f.1 NOT IN ('reacted', 'reported', 'cited')
GROUP BY facet, value, pk8, day, kind, fi;
```

`day_tags` is a working table of the pass with no event id: a row is one key, day, kind and value with its count of events, so the steps count events with `sum(n)` and keys with the distinct `pk8`. Rows of one key from two slices stay apart and add up.

**The bound of free text.** A tag name, a hashtag, a client name, a protocol, a host and a report type are text that any key can write. A value is kept among the 1,000 values with the most keys (start value; of two with as many keys the one with more uses comes first, then the lower one), counted per insert day and month in `facet_month`, and per insert day and created day in `facet_day`. The 1,000 are what bounds a table, and nothing else leaves a value out: on a day with fewer values each one has its row, also when one key alone used it. Why no second limit, as at least 3 keys: on the test corpus the notes of a day in January 2023 have 270 hashtags in the median and those of the first week of October 2025 2,411; that limit left out 62% and 68% of the uses, and the order alone leaves out none and 22%, for 267 and 912 rows a day in place of 8 and 91 (measured). The price is on a day of history: 524,000 events of the corpus over 2,173 created days give 74,000 rows of hashtags and clients, not 2,700, so one row for about seven events (measured). Keys are free, so a value with many keys is not one of many people. The day job and a rebuild keep the same values, because both see the same events of a month with the same first insert day. The count of a value is the events of the insert days on which it passed the bound. The uses of the other values count in the row with the value `''`, which the views give as NULL: for the facets with one value per event (`client`, `bridge`) it is a number of events; for `tag`, `hashtag`, `media_host` and `report_type` it counts (event, value) pairs, so it is no number of events. `note`, `reaction`, `nsec`, `size`, `hour` and `level` have a closed list of values and no bound.

```sql
-- the tag and content facets of facet_month (#facet-month), v0.8
INSERT INTO bigbrotr.facet_month
WITH kept AS (
  SELECT fi, month, facet, value FROM (
    SELECT fi, month, facet, value, row_number() OVER (PARTITION BY fi, month, facet ORDER BY keys DESC, uses DESC, value) AS place
    FROM (SELECT fi, mon_date(day) AS month, facet, value, uniqExact(pk8) AS keys, sum(n) AS uses
          FROM bigbrotr.day_tags WHERE facet IN ('tag', 'client', 'bridge', 'media_host', 'report_type')
          GROUP BY fi, month, facet, value))
  WHERE place <= 1000)
SELECT facet, mon_date(day) AS month, kind,
       if(facet IN ('note', 'reaction', 'nsec') OR (fi, month, facet, value) IN (SELECT fi, month, facet, value FROM kept),
          value, '') AS v, fi, sum(n)
FROM bigbrotr.day_tags
WHERE facet IN ('tag', 'client', 'bridge', 'media_host', 'report_type', 'note', 'reaction', 'nsec')
GROUP BY facet, month, kind, v, fi;
```

The denominators. A tag facet counts among the events of the kind and month stored at `lean` or `full`, and a content facet among those at `full`: both are rows of the facet `level` ([#facet-month](#facet-month)). The rows `expiration`, `content-warning`, `-` (NIP-70) and `nonce` of `tag` are the events with those marks. A `client` share is a share of the events that carry the tag (5.0% of the events of the test corpus), never of all events, and the value is what the publisher states. The reposts, reactions, comments and zap receipts of a day are `kind_day`.

Questions: q-123 (`tag`), q-124 (`client`, `bridge`), q-126 (`note`, `reaction`), q-131 (`media_host`), q-132 (`report_type`), q-134 (`nsec`); q-18 and q-77. Needs: `lean` or `full` for the tag facets, `full` for `reaction` and `nsec`. Measured on one test corpus day as one insert day (10,466,541 events; own engine, 7 threads, host under load, with the gift wraps not yet left out): the facets add 8.2 s, 6.6 s and 23.0 s to the fill of `day_new` in three pairs of runs, as one statement for the day with the memory limit lifted; `facets` holds 32,529,406 values, 3.11 per event, in 146 MiB. `day_tags`: 13,039,528 rows, about 110 MiB, filled in 8.4 s with a peak of 999 MiB at a limit of 1.83 GB. The step: 1.09 s with a peak of 648 MiB, and 1.74 s with 387 MiB at the limit of 0.80 GB; 51,631 rows for a day that spreads over 247 months. Not measured: the fill in slices.

Release: v0.8 (the facets, `day_tags`, the tag and content facets of `facet_month`, `cited`); v0.10 (`reacted`, `reported`)

<a id="facet-day"></a>
### facet_day

```sql
CREATE TABLE bigbrotr.facet_day (
  facet  LowCardinality(String),   -- hashtag, client, bridge, note
  day    Date,                     -- day(created_at)
  value  String,                   -- '': the uses of the values that the bound left out
  ins    UInt16,
  events UInt64,                   -- new events with this value whose created_at is on the day; in the row '': uses
  keys   UInt64                    -- keys that signed them, among the events first stored on this insert day; 0 in the row ''
) ENGINE = ReplacingMergeTree ORDER BY (facet, day, value, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.facet_day
WITH c AS (
  SELECT fi, day, facet, value, sum(n) AS events, uniqExact(pk8) AS keys,
         row_number() OVER (PARTITION BY fi, day, facet ORDER BY keys DESC, events DESC, value) AS place
  FROM bigbrotr.day_tags WHERE facet IN ('hashtag', 'client', 'bridge', 'note')
  GROUP BY fi, day, facet, value)
SELECT facet, day, if(kept, value, '') AS v, fi, sum(events), sumIf(keys, kept)
FROM (SELECT fi, day, facet, value, events, keys, facet = 'note' OR place <= 1000 AS kept FROM c)
GROUP BY facet, day, v, fi;
```

The facets that are read by key and by day: which hashtags the notes of a day carry, how many keys used each client and each bridge on a day, how many keys wrote notes, replies and quotes. `events` adds up over `ins`. `keys` is a distinct count inside one insert day: the keys among the events of the day that were first stored on that insert day. It does not add up, over insert days or over values. So the row `''` has no `keys` (0 in the table, NULL in the view), and `bb.facet_day` gives two bounds per (facet, day, value): `keys_min`, the largest `keys` of one insert day, and `keys_max`, their sum over the insert days, with `insert_days` beside them. On a live day the events of a day arrive on that day and the two are equal; in a history walk they move apart, and the keys of the day lie between them. The exact set per day would be a table of (day, value, key), as `author_day` is for the authors ([#later](#later)). A list of hashtags orders by `keys_min`.

Questions: q-125 (the hashtags of a day), q-124 (keys per client and bridge), q-126 (keys that wrote notes, replies and quotes); q-15 stays a read of `tags`. Needs: `lean` or `full`. Measured on the same day: 0.74 s with a peak of 702 MiB, and 0.99 s with 392 MiB at the limit of 0.80 GB, for a day that spreads over 4,171 created days; 9.8 bytes a row.

Release: v0.8

<a id="cited-day"></a>
### cited_day

```sql
CREATE TABLE bigbrotr.cited_day (
  ins       UInt16,            -- the insert day of the references
  ref       Enum8('any' = 0, 'reply' = 1, 'quote' = 2, 'reaction' = 3, 'repost' = 4, 'zap' = 5),   -- what gives the event its place
  target    FixedString(32),   -- the id that the references name; the event can be unknown here
  authors   UInt64,            -- different authors of the references of the kind ref, or of all of them
  ranked    UInt64,            -- of these, the keys above 1/n in the ranking of run (v0.10)
  replies   UInt64,            -- the different authors of each kind of reference, whatever ref is
  quotes    UInt64,
  reactions UInt64,
  reposts   UInt64,
  zaps      UInt64,
  run       UInt32             -- the newest converged run of the ranking when the row was written; 0: there was none
) ENGINE = ReplacingMergeTree ORDER BY (ins, ref, target)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

The most cited events of an insert day: those that the most different authors referred to. It is a count of what the collected relays gave, not a recommendation, and it never says "best" or "trending".

| Reference | The event it names | Kinds |
|---|---|---|
| `reply` | the parent: the `e` tag with the marker `reply`, else `root`, else the last one that is no `mention` (NIP-10); of a comment its `e` tag (NIP-22) | 1, 1111 |
| `quote` | the id in each of the first 100 `q` tags with one; an address there is no event | 1, 1111 |
| `reaction` | the last `e` tag (NIP-25) | 7 |
| `repost` | the first `e` tag (NIP-18) | 6, 16 |
| `zap` | the first `e` tag (NIP-57) | 9735 |

Rules:

- One author counts once for an event, a day and a kind of reference, and once in `authors` of `any`. So 10,000 replies of one key are one. The order is `authors`, then the id. It is never the number of events, which one key can make alone, and never a score that mixes the kinds.
- An author who refers to an own event does not count. `id_index` gives the author of an event by 4 bytes of the key ([data.md#locators](data.md#locators)). A key that begins with the same 4 bytes is taken for this author, and all such keys together take one author from a count: a number is one too low at most. An own reference to an event that the record does not hold counts, and so does one to an event of a restricted kind ([collect.md#restricted](collect.md#restricted)), since the number goes to readers from whom this event is hidden, and one to an event that `id_index` lacks at that moment (a skipped insert whose day is still marked, a whole rebuild of the locator): such a number is one too high; a rebuild of `cited_day` knows the authors of all the events that are there then.
- <a id="cited-ranked"></a>`ranked` counts, of `authors`, the keys of the ranking ([#rank](#rank)): those with a score above 1/n, which it puts closer to its seeds than a key picked at random. Keys are free to make, so a count of authors alone says nothing of who they are; this one is the opinion of the seeds, beside the count and never in its place: the order stays that of `authors`. The run is the newest converged one with its keys in `rank` when the day is counted, and the row names it, because `rank` keeps two runs and `rank_runs` every one. So the day job, which comes before the run of its day, counts with the run of the day before, and a rebuild counts every day with the newest run. With no such run `run` is 0 and nothing is known: so it is for each day before the first run, and after a restore for every past day, because the tables are built again before the next run. A rebuild of `cited_day` after that run gives them their number.
- An event gives at most 101 rows: its parent and 100 quotes (start value): among 793,328 notes and comments of the test corpus none has more than 8 quotes (measured), and an event of 512 KiB has room for 7,000 (estimate).
- The author of a zap receipt is the service that signed it. The payer that a receipt names is a claim that anyone can write 10,000 times, so it counts for nothing, and `zaps` is a small number.
- The day is the insert day of the reference, as in `seen_day`. A reference dated long ago counts on the day that it came.
- An event that the record does not hold has its row, and so has one that its author deleted.
- A row has no `created_at`, so a rebuild counts the references that the record still holds: a removed month leaves the table at the next rebuild ([#rebuild](#rebuild), step 5).
- Authors are keys, not people, and one person can hold many.

The table keeps for each insert day the 1,000 events with the most authors of each kind of reference and of all of them: ten times the 100 that a page shows, so one key more or less at the edge moves no event that a reader sees.

How: the facet `cited` holds the references of each new event, so the step reads no table for them ([#day-tags](#day-tags)). `cited_day.sql` writes one row for a target and an author into `cited_day_part`, with the kinds of reference as bits, slice by slice; `cited_day_sum.sql` counts them for each insert day ([#parts](#parts)). The key of the part gives the targets one after the other, so the statement holds the authors of a few at a time and no table of all of them. An own reference takes one author from a count at most. So only the events whose count is at most one below that of the last place can have a place, and only their authors are looked up: the result is exact. Where the last place of a kind of reference has one or two authors, that is every event with such a reference. The keys of the ranking are one set for the statement, 1% of the graph, and the author of each reference is looked up in it: 80,000 of them add 0.7 CPU s and 15 MiB to a day with 1.6 million events of the six kinds (measured). A day whose count does not fit goes in ranges of the target, each with places of its own; the places of the day are among them, and the other rows are deleted from `cited_day_next` before it goes in place (`cited_day_places.sql`, test `run::cited_day_in_parts`). 20 million made-up references to 4.8 million events, a day of a walk through the history, take 160 MiB and 70 CPU s without the ranking, which adds about a tenth to both (measured; 26.8.73, 4 threads, the limits of the jobs at `memory = "6GB"`).

Tests: `cited::equals_direct_count` (own references, one author with 1,000 replies, a repeated reaction, an unknown event, a deleted one, a late one, the keys of the newest converged run; the day job in slices and a rebuild), `cited::one_key_cannot_lead`, `cited::one_place_for_an_event`, `cited::an_event_quotes_a_hundred`, `cited::a_day_names_its_run`.

Question: q-127. Needs: `lean` or `full` for the six kinds. Measured on the test corpus, one insert day of 637,797 events in a record of 3.9 million (own engine, 26.8.73, 4 threads, one round before and one after, a loaded host): the whole day job reads 408.5 million rows with the table and the two kinds of one-time keys, 404.9 million before them. `cited_day.sql` reads 0.6 million rows in 0.2 CPU s, `cited_day_sum.sql` 3.9 million in 0.5 CPU s and 107 MiB, nearly all of them `id_index`, which so small a record gives whole. A day has at most 6,000 rows, 167 KiB.

Release: v0.8; v0.10 (`ranked`, `run`)

<a id="v010"></a>
## The tables of v0.10

The follow history, the counts per key, the ranking and the zap receipt amounts, in that order of need: facts first, then the rank, which is an opinion of the seeds. The section of `relay_reach` stays here; its table is built with the second set (v0.5, [The tables and their sets](#v03)). None is a score of a relay or of a person: each is a measurement of this installation, named for what it measured ([#rules](#rules)).

Release: v0.10

<a id="relay-reach"></a>
### relay_reach

Two numbers per relay, each from this installation and never combined into one score: the part of the measured time in which it could be reached, and the median time of its answers.

- **Availability**: reachable time over judged time, `reachable_s / (reachable_s + unreachable_s)`, from the intervals of `relay_state_log`, which both writers feed (the census rounds and collect's own connections, [census.md#life-cycle](census.md#life-cycle)). Time with health `unknown`, before the first health, in a census round with status `unknown`, outside every `rounds` slice (a census gap: the census did not run, so nothing was judged, [census.md#canary](census.md#canary)), and while the host was paused for a refusal, is left out of both terms: the answer has it beside the share, as `unknown_s` and `refused_s`.
- **Latency**: the median of the census `open` and `read` times of the window, the clock of [census.md#checks](census.md#checks). It is compared only between relays of one network (clearnet, Tor): a Tor circuit adds seconds that say nothing about the relay.

```sql
-- codecs: not measured; chosen as for the small record tables, with Delta on the sorted key and ZSTD on the arrays (data.md#codec-rule)
CREATE TABLE bigbrotr.relay_reach (
  relay  UInt32        CODEC(Delta, ZSTD(1)),  -- the address, as relay_state_log; an alias address keeps its own rows
  day    Date          CODEC(Delta, ZSTD(1)),
  reachable_s   UInt32 CODEC(ZSTD(1)),         -- health up, and the latest round outcome not refused or unknown
  unreachable_s UInt32 CODEC(ZSTD(1)),         -- health down, and the latest round outcome not refused or unknown
  unknown_s     UInt32 CODEC(ZSTD(1)),         -- the rest: health or round outcome unknown, no health yet, a census gap, an unknown round
  refused_s     UInt32 CODEC(ZSTD(1)),         -- the latest round outcome refused, whatever the health
  checks  UInt32        CODEC(ZSTD(1)),        -- census open checks of the day with status ok or fail
  open_ms Array(UInt32) CODEC(ZSTD(3)),        -- open times of the answered census open checks of the day
  read_ms Array(UInt32) CODEC(ZSTD(3))         -- REQ to the first EVENT or EOSE of the answered census read checks
) ENGINE = ReplacingMergeTree ORDER BY (day, relay)   -- a read is of the last days of every relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- the row of each address of day {d} = [s0, s1), in unix seconds: each relay_state_log row (health and round outcome)
-- holds until the next row of the relay, in whole seconds (a row counts from the next whole second)
-- R: the last census round that started before s1; the step runs only after round R has finished (cut by round)
-- a second outside every slice of a round with status ok (a census gap, an unknown round) is judged by no row: unknown_s
INSERT INTO bigbrotr.relay_reach_next (relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms)
WITH
  toInt64({d}) * 86400 AS s0, s0 + 86400 AS s1,
  toDateTime64(s0, 3, 'UTC') AS t0, toDateTime64(s1, 3, 'UTC') AS t1,
  (SELECT max(round) FROM bigbrotr.rounds WHERE started < t1) AS R,
  -- each round from the end of those before it: after the clock was set back two rounds hold the same seconds
  (SELECT groupArray((greatest(a, reach), z))
   FROM (SELECT intDiv(toUnixTimestamp64Milli(started) + 999, 1000) AS a,
                intDiv(toUnixTimestamp64Milli(finished) + 999, 1000) AS z,
                max(z) OVER (ORDER BY a, z ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
         FROM bigbrotr.rounds WHERE round <= R AND status = 'ok' AND finished > t0 AND started < t1)
   WHERE z > reach) AS slices,
  held AS (   -- the last row of each second, and the last one before the day
    SELECT relay, greatest(intDiv(toUnixTimestamp64Milli(at) + 999, 1000), s0) AS a,
           argMax((health, round_outcome), at) AS h
    FROM bigbrotr.relay_state_log
    WHERE at < t1 AND round <= R
    GROUP BY relay, a
    HAVING a < s1),
  spans AS (
    SELECT relay, h.1 AS health, h.2 AS outcome, a,
           leadInFrame(a, 1, s1) OVER (PARTITION BY relay ORDER BY a ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS z,
           toUInt32(arraySum(s -> greatest(0, least(z, s.2) - greatest(a, s.1)), slices)) AS judged
    FROM held)
SELECT relay, toDate({d}) AS day, sum(up) AS reachable, sum(down) AS unreachable,
       86400 - reachable - unreachable - refused, sum(no) AS refused, sum(n),
       arraySort(groupArrayArray(opens)), arraySort(groupArrayArray(reads))
FROM (
  SELECT relay, sumIf(judged, health = 'up' AND outcome NOT IN ('refused', 'unknown')) AS up,
         sumIf(judged, health = 'down' AND outcome NOT IN ('refused', 'unknown')) AS down,
         sumIf(judged, outcome = 'refused') AS no,
         toUInt64(0) AS n, CAST([], 'Array(UInt32)') AS opens, CAST([], 'Array(UInt32)') AS reads
  FROM spans GROUP BY relay
  UNION ALL
  SELECT relay, 0, 0, 0, countIf(type = 'open' AND status IN ('ok', 'fail')),
         groupArrayIf(assumeNotNull(ms), type = 'open' AND status = 'ok' AND ms IS NOT NULL),
         groupArrayIf(assumeNotNull(ms), type = 'read' AND status = 'ok' AND ms IS NOT NULL)
  FROM (   -- a row can be there twice (data.md#equal-rows)
    SELECT DISTINCT relay, type, at, status, ms FROM bigbrotr.checks
    WHERE type IN ('open', 'read') AND method < 128 AND at >= t0 AND at < t1
      AND round IN (SELECT round FROM bigbrotr.rounds WHERE round <= R AND status = 'ok'))
  GROUP BY relay)
GROUP BY relay;
```

A day has one row per address that has a state at its end or an open or read check of it, so also a relay that no round of the day reached has its 86,400 seconds, as `unknown_s`. A check of a round with status `unknown` is no evidence ([census.md#canary](census.md#canary)), so neither `checks` nor the two arrays hold it.

<a id="reach-cut"></a>**The cut by round.** A census check takes `at` at its start and is written in a census epoch after it ends, and the life cycle judges a relay when its round ends, so a round that runs across midnight writes `checks` and `relay_state_log` rows with `at` before `{t1}` after the day has ended. The step of day *d* therefore waits until the round in progress at `{t1}` (the last round with `started` before `{t1}`, `R`) has `finished`, and reads only rows of rounds up to `R` (and the rows with `round = 0`, which no round writes and which are written at once: an operator action, a validation). `rounds` gets the row of a round when the round has finished, and rounds follow each other, so the wait is over when a round finished at `{t1}` or later. The days of the table are those of the census: it needs no closed insert day, so an installation that collects nothing has it too, and a census that is stopped leaves it at its last whole day until a round ends again. The first rebuild starts at the day of the first round, and before one has ended a day there is no table to build (`bigbrotr rebuild relay_reach` says so). After that no row with `at` before `{t1}` can arrive, so a re-run of the step reads the same rows and writes the same row.

The seconds of the step equal a direct count of the health and round outcome of each second of the day on a fixture with sub-second change times, a refused and an unknown round, a `limited` round, a relay with no row before the day and a relay down all day (measured, ClickHouse 26.8.59.11, on an earlier form of the step, without the cut to the round slices; the test below checks this one). `relay_health_day` of the census ([census.md](census.md)) keeps the state at the end of each day and the daily medians; `relay_reach` keeps the seconds per health and the latency values, so the share and the median of a window are exact. The read shows the row of the canonical relay; an alias address keeps the rows of the time before it became an alias, so no second is counted twice. Refused time is the time whose latest round outcome in `relay_state_log` is `refused` (census or collect rows, [census.md#health-evidence](census.md#health-evidence)); a `limited` round counts under the health it leaves unchanged. The view `bb.relay_reach(days)` reads the trailing window (30 days, start value): the reachable share with its four second counts, and the nearest-rank median of `open_ms` and of `read_ms` with the number of values. A share needs at least 5 checks in the window; with fewer it reads "not measured". "Online on day D" (q-49) is a day with at least one answered round; its hours come from this table. A read of the trailing window over every relay (the distribution of the share over the relays of one network, and the place of one relay among them, q-121) reads the days of the window alone: the day is first in the key, as the table grows by one row per relay and day (7.3 M rows a year at 20,000 relays, estimate). The relay map is asked once for each address and not for each row, and the times are read for the relays of the page alone: at 20,000 relays, 30 days and 46 checks a day the shares of every relay take 0.6 s and 24 MiB, the medians of a page of 100 relays 0.7 s and 22 MiB (measured with one thread, as `reader_public`, at a host load of 40; with the map asked for each row and the medians of every relay it was 10 s and 500 MiB). Questions: q-85, q-52, q-121. Needs: the census (v0.3 for `open` and `read`). Test: `relay_reach_equals_direct` (a fixture with a census gap, a refusal pause, a round with status `unknown`, a `limited` round (a live socket while fresh dials fail), a Tor relay, and collect's evidence of an outage that the census did not see); `relay_reach::day_after_its_round`; `relay_reach::a_clock_set_back_counts_each_second_once`.

Release: v0.5 (the table and its view); v0.10 (the documents of [api.md#res-stats](api.md#res-stats))

<a id="author-counts"></a>
### author_counts

Per key and insert day, the counts that the author document and the NIP-85 assertions show beside the rank. One step per insert day; the sum over `ins ≤ C` is the count at cut C, so an assertion of a run keeps its bytes.

```sql
CREATE TABLE bigbrotr.author_counts (
  pubkey         FixedString(32),
  ins            UInt16,
  first_ca       UInt64,   -- smallest created_at of the new events of the key, those of one-time keys and of the restricted kinds left out; 18446744073709551615: none
  posts          UInt64,   -- kind 1 of the key that is no reply: no e tag, or only e tags with the marker mention
  replies        UInt64,   -- kind 1 of the key with an e tag whose NIP-10 marker is not mention
  reactions_recd UInt64,   -- kind 7 of another author whose last p tag is the key
  reports_recd   UInt64,   -- kind 1984 of another author with a p tag that names the key
  reports_sent   UInt64    -- kind 1984 of the key
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

INSERT INTO bigbrotr.author_counts
WITH n AS (SELECT kind, pubkey, created_at, level, fi, facets FROM bigbrotr.day_new WHERE readded = 0),
x AS (
  SELECT substring(pubkey, 1, 32) AS k, fi, min(created_at) AS f, 0 AS po, 0 AS re, 0 AS rr, 0 AS pr, 0 AS ps FROM n WHERE kind NOT IN bigbrotr.one_time_kinds AND NOT has({restricted}, kind) GROUP BY k, fi
  UNION ALL SELECT substring(pubkey, 1, 32), fi, 18446744073709551615,      -- a union of pubkey with f.2 drops trailing zero bytes
                   countIf(has(facets, ('note', 'note')) OR has(facets, ('note', 'quote'))), countIf(has(facets, ('note', 'reply'))),
                   0, 0, countIf(kind = 1984 AND level != 'meta')
            FROM n WHERE kind IN (1, 1984) GROUP BY pubkey, fi
  UNION ALL SELECT f.2, fi, 18446744073709551615, 0, 0, 1, 0, 0 FROM n ARRAY JOIN facets AS f WHERE f.1 = 'reacted'
  UNION ALL SELECT f.2, fi, 18446744073709551615, 0, 0, 0, 1, 0 FROM n ARRAY JOIN facets AS f WHERE f.1 = 'reported')
SELECT toFixedString(k, 32), fi, min(f), sum(po), sum(re), sum(rr), sum(pr), sum(ps) FROM x GROUP BY k, fi;   -- fi: the insert day
```

Rules: a reply is a kind 1 with an `e` tag whose NIP-10 marker is not `mention`: a marked reply (`root`, `reply`) or a positional one (no marker); a kind 1 that only mentions events, or quotes one with a `q` tag, is no reply and counts in `posts`. A reaction counts for the key of its last `p` tag (NIP-25), whatever its content (`+`, `-`, an emoji); self-reactions and self-reports do not count. The step reads the `facets` of `day_new` (`note`, `reacted`, `reported`, [#day-tags](#day-tags)), which the pass computed from the tags it read once: no statement reads `events` again. A key with no stored event has no `first_ca`. An event of a restricted kind ([collect.md#restricted](collect.md#restricted)) gives none and makes no row: a reader without a token and everybody who reads the assertions get this number, and it would be the time of a private message. A kind stored at `meta` does not keep the tags that these counts read, so its events count only in `first_ca`; `config check` says so for kinds 1, 7 and 1984. Questions: q-7, q-21, q-22. Needs: `lean` or `full` for kinds 1, 7 and 1984. Size and step time not measured. Test: `author_counts_equals_direct` (a fixture with a marked reply, a positional reply, a note whose only `e` tag is a `mention` (no reply), a quote, a reaction with two `p` tags, a self-reaction, two reports of one author against one key, an older event of each restricted kind, a key with a kind 4 alone, an event re-added in a removed month, a key that ends with a zero byte).

Release: v0.10

<a id="rank"></a>
### rank and rank_runs

A personalized PageRank over the follow graph, from the seed keys that the user declares in `[rank] seeds` ([config.md#rank](config.md#rank)). It says how close a key is to the seeds in the declared follows of this record, from the point of view of the seeds. It is an opinion of the seeds, shown beside measured counts (followers, muted by, reports, the age of lists), never in place of them. With no seeds there is no rank, and the `setup` line of `status` says: "set `[rank] seeds`, for example your own key".

**The cut.** A run reads the graph at a cut: an insert day C (`as_of`). T is the first second of day C + 1 in Unix seconds. The kind 3 winner of an author at the cut is its version with the greatest `created_at` (at equal `created_at` the lowest id) among the version rows of `list_span` with `t_from < T` and `ins ≤ C`. A run of the day takes C = the last closed day that `list_span`, `author_kind` and `author_counts` all hold. The same C gives the same graph when it is read again later, except after a `prune` or `keep` that removed kind 3 versions or lowered them to `meta`, and after a level raise that gave them their tags; an import of a later day does not change it, because the future rule reads the pairs known by the first insert day of a version ([#follow-span](#follow-span)).

```sql
-- lists_at(kind = 3, cut): the winner of each author at the cut; known = 0: it is stored at meta, or no version competes.  T = (cut + 1) × 86400
SELECT author, win.1 AS list, win.2 AS t_from, win.3 AS t_to, win.4 AS known
FROM (SELECT author, argMaxIf((list, t_from, t_to, tags_known), (t_from, bitNot(list)), t_from < T AND ins <= {cut}) AS win
      FROM bigbrotr.list_span FINAL WHERE kind = 3 AND target = toFixedString('', 32) GROUP BY author);

-- named_at(kind = 3, cut): the edges of the graph at the cut
SELECT f.target, f.author
FROM bigbrotr.list_span AS f FINAL                                             -- kind = 3 AND target != the zero key
LEFT JOIN (SELECT *, 1 AS hit FROM lists_at(kind = 3, cut = {cut})
           WHERE author IN (SELECT author FROM bigbrotr.list_span              -- a version after the cut
                            WHERE kind = 3 AND target = toFixedString('', 32) AND (t_from >= T OR ins > {cut}))) AS w
  ON w.author = f.author
-- the span that the winner is in; a version that lost at its created_at has rows of its own
WHERE if(w.hit = 0, f.t_to = 18446744073709551615,
         w.known = 1 AND if(w.t_to > w.t_from, f.t_from <= w.t_from AND w.t_from < f.t_to, f.list = w.list));
```

Both are views of the database `bigbrotr`, the one place of the rule, for a kind of list: 3 gives the graph, 10000 the public mutes that the author document counts at the cut of its run ([api.md#res-author](api.md#res-author)). The winner of an author with no version after the cut is its current list, so its edges are its open rows. Only the authors with a later version, those of one day at the usual cut, need the state of the past: the read is one pass over the table, and the join holds these authors alone.

**The graph.** One edge per row of that answer, from the follower to the followed key, unweighted; the mass of a node is split evenly over its out-edges. The nodes are the keys of an edge and the seeds, numbered 0 to n − 1 in ascending byte order of the key. A winner at `meta` or an empty winner gives no edge. So a list that `prune --marked --to meta` lowered ([data.md#marked-level](data.md#marked-level)) names nobody from the rebuild of `list_span` on: its author follows no one, and the version before it does not come back; a deletion request alone changes no edge (test `stats::rank::a_lowered_list_follows_nobody`). A follow of a one-time key gives no edge either: a followed key whose every stored event with an insert day up to C is of `one_time_kinds` ([#author-kind](#author-kind)) is no node. An event of a restricted kind ([collect.md#restricted](collect.md#restricted)) counts here as one that the record does not hold, so a followed key that signed nothing but gift wraps is a node like one with no event: every reader gets the ranking, and a key missing from it would tell of a hidden event. The lists still say what their authors declared, in `bb.follows`, `bb.follow_span` and their files. A node with no out-edge is *dangling*: its mass goes back to the seeds. Mutes and reports are not edges ([#later](#later)). ClickHouse gives the job the edges as pairs of node numbers, sorted by (target, source), so the job holds no keys.

**The computation.** s is the uniform vector over the seeds; r₀ = s; r_{t+1} = α · M · r_t + ((1 − α) + α · D_t) · s, where α = 0.85, M moves the score of each node evenly to its out-edges, and D_t is the score of the dangling nodes in r_t. The scores sum to 1. It stops when the L1 change ‖r_{t+1} − r_t‖₁ is below 10⁻⁸, or after 256 passes. Without convergence the run row says so (`converged = 0`, `passes = 256`) and no `rank` row is written: the newest converged run stays in force on every surface, and with no converged run at all the state is `no_converged_run`. `status` prints the last run with its number, `passes` and `converged: false` (`roles.maintain.rank` of [api.md#res-status](api.md#res-status)); no alert fires for it, because the next run starts from a newer cut ([api.md#res-rank](api.md#res-rank)). A pass takes the L1 change times α or less, so the change of pass t is at most 2 × 0.85ᵗ and every graph converges by pass 118: the limit of 256 passes ends a run whose arithmetic is wrong, never one of a hard graph. A run that stops at the change l₁ leaves each score at most α / (1 − α) × l₁ from the exact solution: 5.7 × 10⁻⁸ at 10⁻⁸ (2.7 × 10⁻⁸ the largest on 400 random graphs, measured). So a reference that the scores must equal to 10⁻¹² stops at the same pass. Each pass is a pull over the in-edges of each node in source order, and every sum is taken in chunks of 65,536 nodes whose sums are added in chunk order, so the result is the same bytes for any number of threads.

**The scale.** The scaled rank of a key with score s, with n the nodes and s_max the largest score of the run, is the first line that holds:

```
rank = 0                                          when s is not above 1/n: n × s ≤ 1.000000001
rank = 100                                        when s = s_max
rank = min(99, ⌊100 × ln(n × s) / ln(n × s_max)⌋) otherwise
```

"Above 1/n" is one comparison of `Float64` values, `n × s > 1.000000001`, for this scale and for `floor`. `core::rank` computes the scale, the floor and the positions, and no SQL says one of them again. The margin of 10⁻⁹ is there because a score can be 1/n by the rule and be computed a step above it: every score of a graph with no edge and only seeds, which is the first run of an installation that stored no follow list yet. The rounding of such a score is below 1.3 × 10⁻¹⁰ of 1/n on any graph of fewer than 2³² nodes and 2³² edges (a bound: sums of at most 65,536 terms and 65,536 chunks, carried over the passes). The margin hides no score that a run can tell from 1/n: at n = 6,728,225 it is 1.5 × 10⁻¹⁶, and for every n at most 10⁻⁹, while the stop alone leaves a score up to 5.7 × 10⁻⁸ from the exact solution. A graph with no edge has no such error, and there the seeds are above 1/n by at least one part in n − 1, which is more than the margin up to n = 9 × 10⁸, a graph far past the memory bound of the job. In an estimate by walks a score above 1/n is above it by at least one part in the visits of the answer, about 1.5 × 10⁻⁷. The limit of 99 keeps 100 for the largest score, when the quotient of a score next to it rounds to 1.

0 means "no closer than a key picked at random", 100 the closest key of the run, and each step is the same factor of score. Worked values, run of the test corpus graph with 10 seeds (n = 6,728,225, s_max = 1.902 × 10⁻², ln(n × s_max) = 11.760, measured):

| Score | n × score | rank |
|---|---|---|
| 1.486 × 10⁻⁷ (1/n) | 1.00 | 0 |
| 2.973 × 10⁻⁷ | 2.00 | 5 |
| 10⁻⁶ | 6.73 | 16 |
| 10⁻⁵ | 67.3 | 35 |
| 10⁻⁴ | 673 | 55 |
| 10⁻³ | 6,728 | 74 |
| 1.902 × 10⁻² | 127,983 | 100 |

On that run the keys at positions 1, 10, 100, 1,000 and 10,000 have rank 100, 99, 74, 58 and 34; 78,171 keys have a rank of 1 or more, and 81,855 a score above 1/n (measured). Why not a percentile: an integer percentile gives 99 or 100 to 67,305 keys of that run, so the top 1,000 cannot be told apart; the scale spreads them over 33 values (measured).

**The job.** One run a day in maintain, a heavy job, under the governor. It is due when the newest row of `rank_runs` has another cut, other seeds, another algorithm or another service key than a run of now would have, or when it converged and its keys are gone, as after a restore or a broken part. With another cut alone it starts at the first `[resources] quiet_hour` after that insert day ([config.md#quiet-hour](config.md#quiet-hour)); with anything else at the next check, within 5 min, because a person who changed the file or restored a backup waits for it. So a view has one run at each cut, also one that does not converge. While no run has its keys, the state of the ranking is `computed_anew`, or `failed` once a try of the new run failed ([#failed](#failed)), and `status` gives as `due_ms` the time from which the new run is due: `null` while a table that it reads is rebuilt, because nobody knows the end of a rebuild ([api.md#res-status](api.md#res-status)). It is the time of the first check that found the run due: a run that failed and a restart of maintain do not move it (test `maintain::the_due_time_stands`). A restore writes the state itself into the row of maintain that it brings back, so every surface has it before maintain runs. A run whose tables are not whole, or are held by the day job or a rebuild, waits.

**The memory** of the computation is 4 B per edge (sources) and 24 B per node (the offsets, the out-degrees and two `f64` score arrays): 0.37 GB for the test corpus graph (estimate; measured on a random graph of 6.7 M nodes and 47.6 M edges: 293 MB in the last pass, with the arrays of the build already freed). The bound is 1/16 of `memory` (start value), counted as a fixed amount of maintain when `[rank] seeds` is set ([config.md#shares](config.md#shares)). The job counts nodes and edges in SQL before it loads the graph. Over the bound it loads nothing and takes no number; `status` prints the nodes, the edges, the need and the bound, and the job tries again at the next cut, or at the next check when the seeds or the bound change. So a graph ten times the one of the test corpus (67 M keys, 507 M edges: 3.6 GB) has a ranking from `memory` = 59 GB on, and below it the installation keeps its last ranking and says why.

**The time** has a bound too: at most 118 passes, each of which reads each edge once, on a quarter of `[resources] cores`, at least one (start value, [config.md#cores](config.md#cores)). Between two passes the job looks whether maintain stops: a stop waits for one pass, never for a run. A backup that is due waits for one statement of the run, never for the run: the job takes turns with it, and the computation, which sends no statement, holds none ([code.md#maintain-jobs](code.md#maintain-jobs)). Measured on the random graph above, on a host with 90 runnable threads on 28 cores: 1.9 s a pass with 1 thread, 0.8 s with 7.

<a id="rank-steps"></a>**The steps.** The numbers of the nodes are made in ClickHouse, in working tables that each run makes new ([#working-new](#working-new)):

1. `rank_seeds`: the seeds. A list of seeds can be longer than a parameter.
2. `rank_targets`: the followed keys at the cut, the one-time keys left out, each with its place among them and its followers.
3. `rank_follows`: the follows of these keys, each as the follower and the place of the followed key, now in the order of the follower.
4. `rank_nodes`: the keys of 2 and 3 and the seeds in byte order, each with its number, its two degrees and its list at the cut. Its counts are the columns of `rank_runs`, and the need against the bound.
5. `rank_edges`: the follows as two node numbers, under the number of the run. The computation reads them by followed key; the walks of serve read them by follower.
6. `rank_scores`: what the computation gives, by node: the score, the scaled rank and the position.
7. `rank`: the keys with 6, their followers and the counts of `author_counts` with `ins ≤ C` ([#author-counts](#author-counts)).
8. The row of `rank_runs`. It comes last, and only it makes the rows of 5 and 7 count: a run that stops or is killed before it leaves nothing that a reader takes, and the next run drops its rows.

Each step from 2 to 7 goes in parts of the keys, a part for each 2 K rows of the follows, and a part that does not fit is cut in two halves of its range, down to one key ([#slice-cut](#slice-cut)). Each part reads its range by the key of its tables and holds the keys of its range alone, so the memory of a statement does not grow with the graph; step 5 also holds the numbers of the followed keys, 48 B each. The sort of step 5 for the computation goes to disk as any other ([#limits](#limits)). A run counts the follows after steps 2, 3 and 5 and the keys after step 7, and fails when two counts differ. The job lock `rank` keeps a second run out, `day:list_span`, `day:author_kind` and `day:author_counts` the day job; a rebuild that puts another table in place meanwhile ends the run with no row.

Measured on random rows of the size of the test corpus (6.8 M nodes, 52.7 M edges, 58.9 M rows of `list_span`, own engine, 4 threads, limit 800 MB, 15 parts): 178 s of CPU for steps 2 to 7, at most 373 MB for one statement, 435 MB for the sort of step 5; `rank_edges` takes 176 MB on disk and `rank` 318 MB per run, the working tables 1.4 GB, which are free again when the run ends.

```sql
CREATE TABLE bigbrotr.rank_runs (                -- one row per computation, kept for ever
  run          UInt32 CODEC(ZSTD(3)),                   -- a PostgreSQL sequence, never reused
  as_of        UInt16 CODEC(ZSTD(3)),                   -- the cut C: an insert day
  started      DateTime64(3) CODEC(ZSTD(3)),
  ended        DateTime64(3) CODEC(ZSTD(3)),
  seeds        Array(FixedString(32)) CODEC(ZSTD(3)),   -- sorted in byte order, no duplicates
  seeds_hash   FixedString(32) CODEC(ZSTD(3)),          -- sha256 of the concatenated sorted seeds
  algorithm    UInt16 CODEC(ZSTD(3)),                   -- 1: this section
  nodes        UInt32 CODEC(ZSTD(3)),                   -- n: keys of an edge and the seeds
  listed       UInt32 CODEC(ZSTD(3)),                   -- nodes whose winner at the cut has known tags
  dangling     UInt32 CODEC(ZSTD(3)),                   -- nodes with no out-edge
  edges        UInt64 CODEC(ZSTD(3)),                   -- at the cut, without those of an author who was removed
  aged_lists   UInt32 CODEC(ZSTD(3)),                   -- listed winners with created_at before T - 365 days
  passes       UInt16 CODEC(ZSTD(3)),
  l1           Float64 CODEC(ZSTD(3)),                  -- the last L1 change
  converged    UInt8 CODEC(ZSTD(3)),
  floor        UInt32 CODEC(ZSTD(3)),                   -- keys with a score above 1/n
  max_score    Float64 CODEC(ZSTD(3)),                  -- s_max
  service_key  FixedString(32) CODEC(ZSTD(3))           -- NIP-85 service key of this view; zeros: publication is off
) ENGINE = ReplacingMergeTree(ended) ORDER BY run
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.rank (                     -- the last 2 converged runs in full
  run            UInt32 CODEC(ZSTD(3)),
  below          UInt8 CODEC(ZSTD(3)),                  -- 1: the score is not above 1/n
  pubkey         FixedString(32) CODEC(ZSTD(3)),
  node           UInt32 CODEC(ZSTD(3)),                 -- the node number: position of the key in byte order
  score          Float64 CODEC(ZSTD(3)),
  rank           UInt8 CODEC(ZSTD(3)),                  -- the scaled rank, 0 to 100
  position       UInt32 CODEC(ZSTD(3)),                 -- 1 = the largest score; ties by pubkey ascending
  followers      UInt32 CODEC(ZSTD(3)),                 -- in-degree in the run's graph
  first_ca       UInt64 CODEC(ZSTD(3)),                 -- author_counts at the cut; 18446744073709551615: none
  posts          UInt64 CODEC(ZSTD(3)),
  replies        UInt64 CODEC(ZSTD(3)),
  reactions_recd UInt64 CODEC(ZSTD(3)),
  reports_recd   UInt64 CODEC(ZSTD(3)),
  reports_sent   UInt64 CODEC(ZSTD(3)),
  INDEX node node TYPE minmax GRANULARITY 1
) ENGINE = MergeTree PARTITION BY run ORDER BY (below, pubkey)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.rank_edges (               -- the graphs of the same 2 runs
  run    UInt32 CODEC(ZSTD(3)),
  source UInt32 CODEC(Delta, ZSTD(3)),                  -- the follower: its node in rank
  target UInt32 CODEC(Delta, ZSTD(3))                   -- the followed key: its node in rank
) ENGINE = MergeTree PARTITION BY run ORDER BY (source, target)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- the working tables of a run
CREATE TABLE bigbrotr.rank_seeds (
  pubkey FixedString(32)
) ENGINE = MergeTree ORDER BY pubkey SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.rank_targets (
  place     UInt32,           -- place of the key among the followed keys in byte order, from 0
  target    FixedString(32),
  followers UInt32
) ENGINE = MergeTree ORDER BY target SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.rank_follows (
  author FixedString(32),
  place  UInt32               -- the followed key: its place in rank_targets
) ENGINE = MergeTree ORDER BY author SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.rank_nodes (
  node      UInt32,
  pubkey    FixedString(32),
  followers UInt32,
  place     UInt32,           -- in rank_targets; 0 with no follower
  follows   UInt32,
  listed    UInt8,            -- 1: a list at the cut whose follows are known
  list_at   UInt64            -- created_at of that list; 0: none
) ENGINE = MergeTree ORDER BY pubkey SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.rank_scores (
  node     UInt32,
  score    Float64,
  rank     UInt8,
  position UInt32
) ENGINE = MergeTree ORDER BY node SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

The keys above 1/n come first in `rank`, those of `floor`: 1.2% of the keys on the test corpus (measured). They are what a page of the ranking and the signing of the assertions read, so neither grows with the graph. A key is found by its bytes in both parts of the order, and a node by the index, because in each part the nodes follow the keys.

Before and after each run maintain drops every partition of `rank` and `rank_edges` but those of the two newest converged runs (with the drop settings of [data.md#drop-limits](data.md#drop-limits)), and then `rank_slice` and `rank_edges_slice`. `rank_runs` is of the record: it is never truncated or rebuilt, and a backup holds it. A backup does not hold `rank` and `rank_edges`: each run fills them new, so a backup that held them would copy the whole ranking each day (494 MB a run, measured above), and a run after a restore makes it again. They are synced all the same, because the row in `rank_runs`, which comes last, says that they are whole. A run counts only while its keys are in `rank`: with the newest run gone the one before it is in force. Every surface that prints a rank prints its run: as_of, the seeds and their hash, nodes, listed, dangling, edges, passes, converged. A rank without its seeds and cut cannot be cited. Measured on the test corpus beside the rank: 94% of the kind 3 winners (6,035,340) are older than one year (`aged_lists`), and 527,115 nodes are dangling.

**From another key, on request.** `GET /v1/rank?from=<pubkey>` ([api.md#res-rank](api.md#res-rank)) and `bigbrotr rank --from <key>` estimate the personalized PageRank from one key over the graph of the last converged run, by Monte Carlo walks. The rule, exact so that two implementations give the same counts:

1. The graph: the out-edges of each node, sorted by target number, from the rows of the run in `rank_edges`: the graph that the run itself read, whatever a prune or an import changed since. serve reads it once per run: about 230 MB for the test corpus graph (estimate: 4 B per edge and per node). With the counters of two requests, 16 B per node, it needs less than the computation of the run did, and the shares give serve that much when seeds are set ([config.md#shares](config.md#shares)).
2. The generator is SplitMix64 on 64-bit words with wrapping arithmetic: `state += 0x9E3779B97F4A7C15; z = state; z = (z ^ (z >> 30)) × 0xBF58476D1CE4E5B9; z = (z ^ (z >> 27)) × 0x94D049BB133111EB; output z ^ (z >> 31)`.
3. The seed s₀ is the first 8 bytes, read little-endian, of SHA-256(`"bigbrotr/rank-walk/1"` ‖ the source key, 32 bytes ‖ the run, 4 bytes big-endian). Walk w (from 0) uses its own SplitMix64 whose state starts at output w of a SplitMix64 started at s₀.
4. Walk: v = the source. Repeat: add 1 to `visits[v]`; stop when this walk has 1,000 visits; draw r₁ and stop when r₁ < 2,767,011,611,056,432,742 (⌊0.15 × 2⁶⁴⌋, an integer constant); if v has no out-edge, v = the source with no draw; else draw r₂ and go to out-edge ⌊r₂ × d / 2⁶⁴⌋ of v (128-bit product), d being its out-degree.
5. 1,000,000 walks. The score of a key is its visits over all visits. The counters are integers and the walks are fixed by their number, so any split of the walks over threads gives the same counts.
6. The rank of an answer uses the scale above with n of the run and s_max of the answer.

The document says "estimate by 1,000,000 walks". Error against the exact computation from one source on the test corpus graph (Python implementation of this rule, measured): overlap of the top 100 98%, of the top 1,000 98.8%, of the top 10,000 96.3%; median relative error of the score 0.5% for scores of 10⁻³ or more, 1.7% from 10⁻⁴, 5.4% from 10⁻⁵, 15.7% from 10⁻⁶; the scaled rank of the exact top 1,000 differs by at most 1; the walks split in 7 parts give equal counts. Time 0.39 s (numpy, measured); 0.33 s with 4 threads in `core::rank` on a random graph of that size (measured); counters 54 MB per request, 8 B per node for any number of threads (estimate). At most 2 requests run at once per instance (start value); a third gets `429 rate-limited` with `Retry-After`.

<a id="rank-seeds"></a>**The test keys.** The 10 seeds and the source of the numbers above are the fixture `tests/acceptance/data/rank-seeds.tsv`: arbitrary test keys, not a recommendation of whom to trust. The study chose them on the test corpus graph (the newest kind 3 list of each author, 6,728,225 nodes, 50,676,898 edges, measured): 10 keys drawn at random from the 1,000 keys with the most followers (numpy `default_rng(7)`), the first drawn being the source. Running the study script again gave the same 10 keys and every number of this section again (measured). One difference from this rule: the study gave step 3 a 64-bit stand-in of the source key, not its 32 bytes, so a run of the rule draws other walks than the study. The pass values of [../EXIT.md#v0.10](../EXIT.md#v0.10) rows 3 and 4 are bounds (at least 97% overlap, a scaled rank within 2), not equal counts, so they hold for the walks of the rule as well.

**The module.** The graph, the power iteration, the scale and the walks are one pure module, `core::rank`, with no I/O ([code.md#workspace](code.md#workspace)): the job and serve feed it node-number pairs.

Questions: q-83, q-97. Needs: `lean` or `full` for kind 3. Tests: `rank_equals_reference` (the job equals a dense reference written apart, on fixture graphs with a dangling node, a cycle, a node with no list and two seeds, to 10⁻¹² per score), `rank_at_past_cut` (a run at an earlier `as_of` after more days were stored gives the same scores as the run made on that day), `rank_no_output_without_convergence` (a run whose stop has fewer passes than its graph needs), `rank_over_bound_does_not_run`, `the_two_newest_runs_are_kept`, `a_run_is_no_lost_part` (a run after a daily snapshot leaves `doctor` with no uncovered part and no slice among the record tables), `seeds_with_no_list`, `no_run_on_a_held_table`, `a_key_with_very_many_follows`, `rank_daily_after_follow_span` (the schedule), `rank::stops_between_two_passes`, `rank::threads_same_bytes` (1, 2 and 8 threads give equal score bytes), `rank::walk_vectors` (the SplitMix64 and seed vectors of [code.md#unit](code.md#unit)), `rank::walks_threads_same_counts`.

Release: v0.10

<a id="zap-month"></a>
### zap_month

"Receipt amounts (unverified)": the amounts that published kind 9735 zap receipts state, per month and, when asked, per receiver, zapped event or stated sender. A receipt is a claim of its publisher: BigBrotr does not fetch the receiver's LNURL server, so it cannot show that the receiver's wallet signed it, and it does not check the signature of the embedded zap request. Every surface says so.

**Which receipts count.** A receipt counts when all of these hold, checked in SQL:

1. Its `bolt11` tag gives a valid amount by the rule below.
2. Its `description` tag parses as a JSON object of a kind 9734 event; the `p` tag of that request equals the `p` tag of the receipt, a key; and each `amount` tag of the request, when there is one, equals the invoice amount in msat, digit by digit.
3. No other receipt that passes 1 and 2 with the same `bolt11` string (lower case) came before it: one invoice counts once, at the first of its receipts by insert day, then `created_at`, then id. So a receipt that comes later never takes the place of one that counted, also when it is dated earlier, and one that fails 1 or 2 takes no invoice: else anybody could keep an invoice out with a bad copy. A copy with a request that matches, dated earlier and stored on the same insert day, does take it: who counts is a claim too.

Of several tags with one name the first one is read, in the receipt and in the request. The receiver is the receipt's `p` tag, the zapped event its `e` tag, the stated sender the receipt's `P` tag, else the `pubkey` of the embedded request; a value that is not 64 lower-case hex characters is none. An anonymous or a private zap (a request with a tag `anon`, NIP-57) has no stated sender: its key is made for that zap alone, and on the test corpus such keys were 362,692 of the 414,455 that counted receipts name (measured). A zap to an address (`a` tag) with no `e` tag counts for its receiver alone. A receipt that fails 1 or 2 counts in `invalid`; one that fails 3 counts in `repeated`. A receipt of a removed month that comes later, again or for the first time, counts in nothing and takes no invoice.

**Classes counted apart.** A receipt that passes 1 to 3 goes into exactly one class, checked in this order; only `counts` enters `receipts`, `msat` and the median:

| Class | Rule | Why apart |
|---|---|---|
| `implausible` | the invoice amount is above 1,000,000 sats (10⁹ msat, start value) | the sum of all receipts of the test corpus is 2.77 × 10¹⁵ sats, more than all bitcoin, because a few receipts state absurd amounts (measured); Primal caps a zap at 1.1 M sats (study) |
| `self` | the stated sender equals the receiver | a self-zap moves no value between two people (57,278 on the test corpus, measured) |
| `receiver_signed` | the receipt's `pubkey` equals the receiver | the receiver signed the claim of its own income (154,299, measured) |
| `counts` | every other receipt | — |

```sql
-- the class of one receipt but for the repeat; msat by the amount rule, 0: none; matches: rule 2 for the kind and the p tag;
-- request_amounts: the values of the amount tags of the request; sender = P, else the pubkey of the request; none with a tag anon
multiIf(msat = 0 OR NOT matches OR arrayExists(a -> a != toString(msat), request_amounts), 'invalid',
        msat > 1000000000, 'implausible',
        sender = p, 'self',
        pubkey = p, 'receiver_signed',
        'counts') AS class
```

On a fixture of 8 receipts (a counted receipt, a self-zap, a receipt signed by the receiver, 2,000,000 sats, exactly 1,000,000 sats, a receipt with no `P`, a request whose `p` differs, a request whose `amount` differs) the classes are `counts`, `self`, `receiver_signed`, `implausible`, `counts`, `counts`, `invalid`, `invalid` (measured, ClickHouse 26.8.59.11).

**Concentration of signers.** `zap_signer_month` counts the receipts per month and receipt `pubkey` (the LNURL server that signed), each receipt in one row and in one of its counts. So its sums over a period are every receipt of it, also an `invalid` one that names no receiver, sender or event and has no row in `zap_month`, and `unknown`: the receipts stored at `meta`, whose tags were not kept. Every surface prints, beside the sums, the share of the receipts that count in the period (`receipts`, those of the sums) that the 10 largest signers signed: in the test corpus 10 of 1,657 signers signed 90% of the 4.78 M receipts that count, and 10 of 4,015 signers 87% of all 5.03 M (measured), so the sums say more about those servers than about the network.

**Without a token.** The three tables hold kind 9735 alone, which is not a restricted kind, so they have no row policy ([security.md#public-mode](security.md#public-mode)). A zapped event can be of a restricted kind; its id is in the tags of a receipt that everybody can read, so a row tells no more than the receipt does.

**The amount rule.** The amount is read from the human-readable part of the invoice (BOLT 11): the text before the last `1` of the string, which is the bech32 separator (the data part has no `1`). The string must be all lower or all upper case. The human-readable part must be `lnbc`, then an amount with no leading zero, then at most one multiplier: none = 10¹¹ msat (1 BTC), `m` = 10⁸, `u` = 10⁵, `n` = 10², `p` = 0.1 msat; a `p` amount that does not end in 0 is a fraction of a millisatoshi and invalid. Mainnet only: `lntb`, `lntbs` and `lnbcrt` do not match. An amount above 21,000,000 BTC is invalid. The checksum and the invoice signature are not checked: the receipt's truth already rests on its publisher. No Rust parser and no dependency: the job SQL holds the rule.

```sql
-- the msat of one bolt11 string s; 0: no valid amount. tenths: the amount in the unit p, 0.1 msat
WITH if(s = lower(s) OR s = upper(s), lower(s), '') AS l,
     substring(l, 1, length(l) - position(reverse(l), '1') + 1) AS head,        -- up to the separator, the last 1
     extractGroups(head, '^lnbc([1-9][0-9]{0,19})([munp]?)1$') AS amount,
     toUInt128OrZero(amount[1]) * transform(amount[2], ['', 'm', 'u', 'n'], [1000000000000, 1000000000, 1000000, 1000], 1) AS tenths
SELECT if(tenths % 10 = 0 AND tenths <= 21000000000000000000, toUInt64(intDiv(tenths, 10)), 0) AS msat
```

```sql
CREATE TABLE bigbrotr.zap_invoice (               -- the receipt that counts of each invoice: the repeat check
  invoice FixedString(16),                        -- the 7 characters after the separator, then 9 bytes of the sha256 of the bolt11 string, lower case
  first   SimpleAggregateFunction(min, Tuple(UInt16, UInt64, FixedString(8)))   -- (ins, created_at, the first 8 bytes of the id) of its first valid receipt
) ENGINE = AggregatingMergeTree ORDER BY invoice
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.zap_month (
  month       UInt32,                             -- YYYYMM of created_at of the receipt
  target_type Enum8('p' = 1, 'e' = 2, 'P' = 3),   -- receiver, zapped event, stated sender
  target      FixedString(32),
  ins         UInt16,
  receipts    UInt64,                             -- receipts of the class counts
  msat        UInt64,                             -- their amounts
  amounts     Array(UInt64),                      -- the same amounts, for the median
  invalid     UInt64,                             -- receipts that fail rule 1 or 2
  repeated    UInt64,                             -- receipts of an invoice counted before
  implausible UInt64,                             -- receipts of the class implausible: not in msat
  self_n      UInt64,                             -- receipts of the class self
  self_msat   UInt64,
  recv_n      UInt64,                             -- receipts of the class receiver_signed
  recv_msat   UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, target_type, target, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE bigbrotr.zap_signer_month (          -- each receipt in one row and in one count
  month       UInt32,
  signer      FixedString(32),                    -- the receipt's pubkey
  ins         UInt16,
  receipts    UInt64,                             -- receipts of the class counts
  invalid     UInt64,
  repeated    UInt64,
  implausible UInt64,
  self_n      UInt64,
  recv_n      UInt64,
  unknown     UInt64                              -- receipts stored at meta: their tags are not known
) ENGINE = ReplacingMergeTree ORDER BY (month, signer, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
```

**The parse is done once.** The statement that copies the bodies ([#one-copy](#one-copy)) reads the tags of a receipt and writes what it states into the column `receipt`: its class but for the repeat, its amount, the key of its invoice and its targets. `day_new` takes it over, no step parses a text again, and no working table holds the tags of a receipt. The parse has no limit of its own: `max_event_size` bounds one receipt ([config.md#event-size](config.md#event-size)), a copy that does not fit is cut ([#slice-cut](#slice-cut)), and a text that is no JSON, or one nested deeper than the engine reads, is `invalid`.

**The steps.** The one of `zap_invoice` adds a row for each valid receipt of the days; `min` keeps the first, so a day run again changes nothing. The ones of `zap_month` and `zap_signer_month` come after it. A valid receipt is the one that counts when its (`ins`, `created_at`, id) is the `first` of its invoice; else it is `repeated`. The insert day comes first in that order, so a later day never changes the answer for an earlier one: it is the same day by day, for several days in one pass, and when `zap_invoice` is days ahead. Both write one statement for the days, which is cut where it does not fit, through `<table>_part` ([#parts](#parts)).

**The key of an invoice** begins with the time in it: the 7 characters after the separator are its timestamp in seconds (BOLT 11). So the invoices of a day lie together in the key, and a day reads the granules of its own invoices, not the table: measured on the 5.0 M invoices of the test corpus, the lookup of one day (4,786 receipts) read 2.0 MB with this key and the whole table, 335 MB, with a key of the SHA-256 alone and the whole id. The table takes 21 B an invoice, with that key 70 B. The 9 bytes of the hash after the time keep two invoices apart; a stranger who finds two of his own with one key makes one of them a repeat.

**A rebuild** fills `zap_invoice` over every month before it counts the first one, because an invoice can have receipts in two months; then one walk of the months serves both counts. The counts are right only beside the invoices of the same record, also after a prune that took a receipt, so a rebuild of any one of the three tables makes all of them, and alone they read the bodies of kind 9735 and no other. The invoices of a removed month are copied as its rows are: a receipt that comes later stays a repeat, and no row of another month changes. `bigbrotr rebuild <table> --drop-removed` of one of the three takes the month out of all of them, and its plan says so: then the next receipt of such an invoice counts. The rows of the month leave the two counts, and their copies in `prune_stats` go, right before a `zap_invoice` without its invoices is in place, so a run that stops there leaves no invoice that counts in two months (test `zaps::a_dropped_month_and_a_stop`). A raise of kind 9735 from `meta` marks the three tables ([#level-raise](#level-raise)).

Measured on the 5.03 M receipts of the test corpus as one statement each (4 threads, own engine): the copy with its parse 35.6 s of CPU and 288 MiB, of which about 18 s are the parse, 3.6 µs a receipt; another event costs the copy 0.2 µs. `zap_invoice` 2.1 s and 195 MiB; `zap_month` 26.5 s and 1.95 GiB, so at the 0.80 GB of the jobs of a small host it runs in four parts; `zap_signer_month` 13.1 s and 807 MiB; the sum of `zap_month` 10.7 s and 391 MiB. For a day of 4,786 receipts the two counts took 37 and 38 ms of CPU and 14 and 12 MiB. A day with no receipt reads the column `kind` of `day_new`, and nothing of `zap_invoice`.

The view `bb.zap_month` gives beside each sum the median of the concatenated `amounts` (nearest rank) and the counts of the other classes; `bb.zap_signer_month` gives each count per signer. Questions: q-84. Needs: `lean` or `full` for kind 9735. Tests: `zap_amount_vectors` (the vectors below, in ClickHouse), `zap_month_equals_direct` (1,000 receipts of every class over three months and three insert days, a third of them with an invoice that another one has: day by day, in one pass and in a rebuild), `zaps::one_invoice_in_two_months`, `zaps::text_of_a_stranger`, `zaps::an_invoice_of_a_removed_month`, `zaps::one_table_after_a_prune`, `zaps::a_dropped_month_and_a_stop`, `zaps::cut_where_it_does_not_fit`.

| bolt11 (shortened after the separator) | msat | Class | Why |
|---|---|---|---|
| `lnbc1pvjluez…` | 0 | invalid | no amount |
| `lnbc21pvjluez…` | 200,000,000,000 | implausible | 2 BTC, no multiplier |
| `lnbc20m1pvjluez…` | 2,000,000,000 | implausible | `m`: 2,000,000 sats |
| `lnbc10m1pvjluez…` | 1,000,000,000 | counts | exactly 1,000,000 sats: the limit counts |
| `lnbc10000010n1pvjluez…` | 1,000,001,000 | implausible | 1 sat above the limit |
| `lnbc2500u1pvjluez…` | 250,000,000 | counts | `u` |
| `lnbc10n1pvjluez…` | 1,000 | counts | `n` |
| `lnbc9678785340p1pwmna7l…` | 967,878,534 | counts | `p` ending in 0 (BOLT 11 test vector) |
| `lnbc25p1pvjluez…` | 0 | invalid | `p` not ending in 0: a fraction of a msat |
| `LNBC2500U1PVJLUEZ…` | 250,000,000 | counts | all upper case |
| `lnBC2500u1pvjluez…` | 0 | invalid | mixed case |
| `lntb20m1pvjluez…` | 0 | invalid | testnet |
| `lnbcrt50u1pvjluez…` | 0 | invalid | regtest |
| `lnbc0u1pvjluez…` | 0 | invalid | leading zero |
| `lnbc2500x1pvjluez…` | 0 | invalid | unknown multiplier |
| `lnbc999999999999999999991pv…` | 0 | invalid | above 21,000,000 BTC |
| `hello`, empty, `lnbc` | 0 | invalid | garbage |

Every row is measured with the amount rule and the class rule in ClickHouse 26.8.59.11 (the class of a valid amount assumes a request that matches and a sender other than the receiver).

Release: v0.10

<a id="reads"></a>
## Reads

One `bb.*` view per statistics table ([data.md#views](data.md#views)). Each view reads with `FINAL` (or `GROUP BY` the key), sums over `ins` up to `as_of`, and adds `as_of` from `derived_state`: a step writes its rows before its checkpoint, so without the bound a view would count a day that its `as_of` does not name. So such a table with no checkpoint gives no row. A table that its step swaps in whole ([#in-place](#in-place)) has no bound: its view gives every row, with `as_of` NULL until the first checkpoint. The monthly tables are plain `MergeTree` ([#month-replace](#month-replace)): their views `GROUP BY` the key, sum the slice rows, and take `as_of` from the rows:

```sql
CREATE VIEW bb.relay_day AS   -- FROM bb.relay_day(relay = '…'); '' is every relay
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_day') AS done
SELECT r.url AS relay, t.day AS day, t.events AS events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, day, sum(n) AS events FROM bigbrotr.relay_day FINAL
      WHERE ins <= done AND ({relay:String} = '' OR relay IN (   -- on the key: a filter on the URL comes after the join
        SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays WHERE url = {relay:String}))
      GROUP BY relay, day HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay   -- t.relay is canonical
COMMENT 'Distinct events seen on one relay per UTC day of created_at.';
```

A table with no `ins` that a day step adds to (`relay_span`, `author_kind`, `author_day`, `current`, `deletion`, the coverage tables) has no bound either: between the rows of a day and its checkpoint, a moment, its view holds that day too.

**The relay of a row** of a table that counts distinct events is the one that the table counted, until it counts by a new relay map ([data.md#views](data.md#views), "Canonical relays"). `relay` in `bb.relay_list` and `bb.write_relay_span` is no count: it takes the loaded map at the read.

**The sentence of each document.** `meaning` of a statistics document says in one sentence what is counted, on which axis and among what ([api.md#res-stats](api.md#res-stats)). A sentence of a question that counts events says whether they are published or standing ([api.md#published-standing](api.md#published-standing)). `core` holds the sentences in one list, with the theme of each question; those of the documents of v0.8 and v0.10 are in the sections of their tables.

| Document | `meaning` |
|---|---|
| `stats.events` | Published events by kind, NIP or family, or all together, and by the day or month that their author wrote in them, among the events that this installation stored. |
| `stats.replication` | Published events by kind and by the month that their author wrote in them, by the number of relays on which this installation saw each one at any time; counted at the last audit, by the number of these relays less those where an audit found it gone; counted by content group, by the number of distinct content groups of these relays. |
| `stats.authors` | Authors with a published event in a day, week or month, by the date that they wrote in it, among the authors that this installation stored; a key with only events of the kinds that one-time keys sign is no author. |
| `stats.author_volume` | Authors with a published event of a kind, a NIP or a family in a month, by the date that they wrote in it, and how those events are spread over them, among the events that this installation stored; an author counts once in each group, and the kinds that one-time keys sign are left out. |
| `stats.cited` | The most cited events of one insert day: how many different authors, the author of the event left out, referred to each one in the published events that reached this installation on that day. An author is a key, and one person can hold many. |
| `stats.delay` | Published events by kind and by the month that their author wrote in them, by the time from that date to their first live arrival at this installation, by the clock of its host, also while that clock was wrong. |
| `stats.deletions` | Published deletion and vanish requests by the month that their author wrote in them, among the events that this installation stored. |
| `stats.overlap` | Pairs of relays by the published events that this installation saw on both, by the month that their author wrote in them. |
| `stats.relay` | One relay, by the published events that this installation saw on it. |

**The cut.** Every statistics answer names the cut it rests on: `as_of` (the insert day of the table's `done_ins`), the installation that counted (`source`), the relay map version (`canon`), the oldest map version of the rows kept for removed months (`canon_removed`, `null` when a rebuild kept none, [#rebuild](#rebuild)), the import runs whose rows are in the counts (`imports`, the `src` values), the configuration hash of `config_log` and the schema version. The same query with the same cut gives the same number. Relay numbers depend on the relay map, so `canon` is part of the cut. The `cite` string that prints a cut has one format, owned by [api.md#cut](api.md#cut).

**A number as of an insert day T** (q-78) is the same sum with `ins ≤ T`. It is exact for any T after `rolled` (so for any T in the last 90 days) and for the last day of every month up to `rolled` (the roll-up keeps that grain, [#roll-up](#roll-up)), for every per-period table: the tables of the roll-up list, `replication` included, also after a rebuild ([#rebuild](#rebuild)). The query core accepts it as `as_of` ([api.md#cut](api.md#cut)); in SQL it is `ins ≤ T` on the table. Some tables keep only their latest state and are not exact at an earlier cut: `active_authors`, `overlap`, `seen_only_here`, `replication_month`, `holder_month`, `author_volume_month`, `author_cohort`, `author_dist`, `relay_list_stats` and `relay_census_day` refuse `as_of` (`422 cut-not-kept`; a SQL recipe gives the number at a cut from the record), as do the month tables of v0.8, `relay_reach` (one row per relay and day, no insert day) and `rank`, and the coverage tables, so the denominators of a count with `as_of`, are computed again from `sessions` ([#coverage](#coverage)). Test: after a rebuild, `as_of` at each month end gives the same rows as before it.

A relay statistic for a period with provenance `off` reads "not recorded"; a removed window keeps its counts ([#rules](#rules), [data.md#exact-counts](data.md#exact-counts)).

<a id="view-names"></a>**The views of the tables from `seen_day` to `facet_day`** carry the names and types of the items of their documents ([data.md#views](data.md#views), [README.md#vocabulary](README.md#vocabulary)): a month as a `Date`, the insert day and `as_of` as a `Date` (`insert_day`, never `ins`), a count under the name of the thing counted, a bucket as its two bounds (`events_min` and `events_max` in `author_volume_month`; `value_min` and `value_max` in `author_dist`, whose `metric` says what the value counts; `received_bytes_min` and `received_bytes_max` for `size`), and NULL where the table holds a marker value (the row `''` of a facet: `value` and `events` are NULL there and `uses` holds the number; `keys` of that row). These tables hold the month as a `Date` already, the `mon_date` value of [data.md#conventions](data.md#conventions), so a filter on `month` of the view reaches the key, and in a monthly table its partition. The views of the first sets have the columns that [data.md#views](data.md#views) gives. Measured on ClickHouse 26.8.59.11 (a table of 24 month partitions and 240,000 rows, the filter `month = '2026-03-01'` on a view): the month as a `Date` in the table reads 1 of 24 parts; what a view over a number reads depends on its expression ([data.md#conventions](data.md#conventions), `mon_date`).

<a id="summary-views"></a>**Summaries are views, not tables.** Where an answer is a small read of a ready table, a view gives it and nothing is stored:

| View | Columns | Reads |
|---|---|---|
| `bb.replication_summary` | `month, kind, events, relays_mean, relays_p50, relays_p90, one_relay, one_relay_share` with the denominators and the `as_of` of `bb.replication` | the histogram of `replication`: the events of the month and kind, the mean and the nearest-rank median and 90th percentile of the relays per event (`relays_p50` and `relays_p90` are one whole number each, never a range), and the events and the share on one relay |
| `bb.delay_summary` (v0.5) | `month, kind, events, events_live, p50_from_s, p50_to_s, p95_from_s, p95_to_s, as_of` | `delay_first` and `kind_day`: the events of the month and kind, those with a live arrival (the denominator of the histogram), and the buckets of the nearest-rank median and 95th percentile; both tables are read up to the last insert day that both hold (`as_of`), so the two counts have one cut; the same two buckets per relay and month from `relay_lag` in `bb.relay_lag_summary`, in milliseconds |
| `bb.relay_cover` | `month, position, relay, relay_events, events, notes, events_cum, share_cum, as_of` | the `rank` and `cover` rows of `holder_month` ([#holder-month](#holder-month)): `relay_events` are the events of the relay, `events` those that it adds to the relays before it; a relay that adds none has no row |
| `bb.retention_horizon` (v0.5) | `relay, access, kind, observed_at, session, t_from, t_min, horizon_s, kinds_skipped, declared` | per canonical relay and access (`retention.relay` is an address: the view maps it through the relay map, as the other views do), and per kind that has horizons of its own (`kind`, NULL for the others), the `retention` row with the newest horizon of the latest audit day, of the horizons over more than 3 days of `created_at` (start value; a relay that deleted the oldest event of a month has one up to its next event, which says nothing of how far back it reaches): `horizon_s` = `observed_at` − `t_min`, the measured bound "the relay holds nothing older than this in the audited window, of the kinds outside `kinds_skipped`"; `declared` is the retention entries of the relay's NIP-11 document (`docs.facts`), a policy that the relay states. It reads `retention` whole: one row per horizon that an audit session found (not measured; a table of the latest row per relay is a `later` row) |
| `bb.overlap` | gains `covered_share_a`, `covered_share_b` | the covered share of the month of each relay of a pair (`coverage_month`, the best row), so a pair is read with the coverage of both ([#overlap](#overlap)) |

**Concentration is a read.** For a list of things with a count each (relays by pairs, the `cover` rows, the values of a census dim, the declared relays, clients, zap signers), the documents give the same five numbers from the shares s: the share of the 1, 5 and 10 largest, the sum of the squared shares, and the smallest number of items that reaches half. They are computed at read time from the rows of the list, with the list beside them; no table stores them and no single number stands for a relay or for the network ([../../DECISIONS.md](../../DECISIONS.md), "No relay quality score").

**Change is a read.** A change compares two ended periods of one grain, with the value and the coverage of both; a month that still runs has no change. For the tables with `ins` in the key, the same period at two cuts is the revision by late rows; for the others `headline_log` keeps what was shown ([#headline-log](#headline-log)).

Release: v0.4

<a id="rejected"></a>
## Mechanisms rejected

| Mechanism | Measured reason |
|---|---|
| Insert-time materialized view with `sum` or `count` | Counted twice on a replay: 1,723,310,453 instead of 1,621,771,175; counted the 50,000 repeats of r3; the `sightings` insert went from 40.2 s to 133.0 s with 3 views (3.3×) |
| Insert-time view with `uniqExactState` | Exact, but its state was 9.99 GB, more than `sightings` (9.4 GB) |
| Insert-time view with `uniqCombined64State` | Approximate (1,621,749,069), 5.36 GB |
| Projection `(day, relay)` on `sightings` | Counted twice until a merge: 68,406,780 instead of 67,406,780 after 1 M replayed rows; needs `deduplicate_merge_projection_mode = 'rebuild'`; +53% on a full insert in the probe |
| Refreshable view over a large table | A full recompute at each refresh: 270 s for the `relay_day` query. Allowed only for small recomputes |
| Bitmaps per (month, relay) with an event ordinal | 8.3 GB of state (`relay_bitmap` 2.30 GB + `ev_ord` 5.88 GB) and 14.8 s per day; at 1,000 relays the direct pair count is as fast (9.9 s against 11.1 s for the densest month); all months in one join ran out of memory (41 GB) |
| HLL sketches for active authors | `uniq` 188 MB and `uniqCombined64` 280 MB, with error up to 0.26%; the exact set is 274 MB and reads as fast |
| `pk8` in `sightings` | 0.475 B per row, but "relays of an author" still scans a month |
| Day first in the key of per-relay tables | Relay page 224 ms against 6 ms with the relay first |
| A month seal for correctness | Late rows are normal; `ins` carries correctness instead |
| Insert tokens for the two `sum` tables | A token is matched per block: the same `INSERT ... SELECT` run again with another block size added 300,000 of 1,000,000 rows (measured), so every job `INSERT` had to pin three settings; a token survives `TRUNCATE`, so a rebuild needed a new epoch; the token log is not synced, so a host restart rebuilt both tables anyway. The mark of [#sum-once](#sum-once) needs none of it |
| Every table computed again per `created_at` month, with no job per insert day | The work follows the size of the month, not the change: the hot month is read whole each day (30 times the rows of its last day, estimate), and a thin late row costs its whole month. The job per insert day reads the granules of the day's keys |
| The pair count of `overlap` as a join of the pairs with themselves | 12.8 GB for the densest test corpus month (measured); per event in key order 0.91 GiB for any month size ([#monthly](#monthly)) |
| A lookup of the keys of each day in `author_kind`, for the new keys and authors per insert day | The 2.2 M keys of one test corpus day read the whole table: 43.4 M rows, 7.1 s, 802 MiB (measured, own engine). The totals of authors are in `author_dist`, once a month |
| A tag working table with one row per event and value | 32.5 M rows and 1.31 GiB for one test corpus day, 969 MiB of it event ids (measured, own engine); `day_tags` per key and day holds 13.0 M rows in about 110 MiB |
| The metrics of the lists in chunks by a hash of the key, each read from `list_span` | Neither the keys nor the pairs are in the order of the table, so each chunk reads the lists whole: 16 reads at the size of the test corpus, and ten times the graph is a hundred times the rows (measured, own engine, [#lists-once](#lists-once)) |
| `author_volume_month` in chunks of the pubkey, each read from `events` | A range of the second key column does not cut the read: 8.8 to 15.5 s a chunk for 8 chunks, against 3.2 s for the month in the order of the key (measured, own engine) |
| A distinct count or a join per event in `holder_month` | `uniqExact` states: code 241 at 0.80 GB after 13 M rows; a join with the relay attributes: code 241 after 17 s; fixed-size states in key order: 584 MiB for 210 M rows (measured, own engine) |
| The relays of a month of `holder_month` as query parameters | The engine refuses a parameter value above 128 KiB (`http_max_field_value_size`), about 18,000 relay ids: the arrays of 30,037 relays were refused ("Field value too long"); the statement that reads its arrays ran on them (measured, ClickHouse 26.8.59.11) |
| A pass over `content` for one statistic | The content of one test corpus day is 2.75 GiB against 0.74 GiB of tags (measured, own engine); the pass reads the content of six kinds once, for two facets ([#day-tags](#day-tags)) |
| Merging alias sightings into the target relay at write or import time | A wrong alias decision could never be undone, and a late decision never reached the statistics; the relay map at read time costs nothing measurable ([data.md#canonical](data.md#canonical)) |

Release: v0.4

<a id="later"></a>
## Later

Each row has its trigger; nothing here is built before it. The rows that change the plan are also in `ROADMAP.md`.

| What | Why it waits | Trigger |
|---|---|---|
| The relay's own `OK` answer to an event sent again | it would tell "never sent" from "refused" for selective absence; BigBrotr never writes another person's event to a relay | never as a default; a user who runs a relay study asks, with the relays' consent |
| LNURL check of zap receipts | fetches the receiver's LNURL-pay endpoint to check the receipt's signer; a new outbound connection class | a user asks |
| Zap tags in NIP-85 assertions (`zap_amt_recd` and the other `zap_*` tags) | receipt amounts are unverified claims of their publishers | the LNURL check exists |
| Loss estimate on paged relays from `sessions.missing_known` | the missing known ids of a walk, beside the sampled count, give an estimate with an interval in place of a count capped at 20 | the first months of v0.8 data |
| Rank history of one key beyond two runs | `rank` keeps the last 2 runs in full; `rank_runs` keeps every run | a user asks |
| Other edge kinds of the ranking (mutes, zaps, reposts, weights) | each changes what the rank means and needs its own service key | a user asks |
| A page that draws the follow graph | a node-link picture of millions of edges answers no question; the edges are in the export | a user asks with a question it answers |
| NIP-85 event, address and identifier assertions (kinds 30383, 30384, 30385) | no count of this record is defined for them yet | a user asks, with the counts it needs |
| A NIP-85 service key per user (the view byte 0x02 of [nip85.md#service-key](nip85.md#service-key), a rank from the user's own key) | the NIP asks for one key per user point of view, and each user's floor set is a full run | a user asks |
| What other monitors publish about a relay beside own checks, and the assertions of other NIP-85 providers (q-122) | a comparison with other observers is not a goal of the product; their events are stored, `tags` reads them (q-55, q-56), and `author_volume_month` counts their authors and events by kind | a user asks, with a question about the network that the comparison answers |
| Current profiles by NIP-05 domain, by lightning address domain and by the `bot` field (q-130) | it reads the content of every current kind 0 (282 B a profile on the test corpus, measured): a pass over content for one question | a second question needs the content of the current profiles |
| Repeated text (q-133) | a pass over the content of a month of notes for one question | a user asks, with the measured cost of one month |
| The writing script of notes (q-135) | a pass over the content of notes for one question; it is not the language | a user asks |
| Follows added and removed per month (q-137) | one more pass over `list_span` | a user asks |
| Deleted events by kind and by time to deletion (q-141) | the kind and the date of a target need a lookup by id per target: 412,099 kind 5 events with 731,543 `e` targets in one test corpus day (3.94% of its events, measured), so a month of targets reads the id locator whole (2.72 GB on the test corpus) | a user asks; or the targets get their kind and date when they are stored |
| What a second point of view saw (q-145) | it needs the export of a second installation | a user imports one |
| Relay hints: is the hinted relay a holder of the event | one lookup per tag, millions a day | a client developer asks |
| The numeric limits of NIP-11 as counts over relays | many values per limit, each shown on the relay page | a user asks |
| The exact keys per facet value and day | a set table of (day, value, key), as `author_day` is for the authors | the two bounds of `bb.facet_day` are measured too far apart |
| The latest retention horizon per relay as a table | `bb.retention_horizon` reads `retention` whole | that read is measured above the budget of a request |
| The mutual edges of the follow graph by one pass of the ranking job | the job holds the graph only when seeds are set | the `mutual` statement of `author_dist` is measured too slow |
| NIP-85 tags for facts only this archive has (for example first seen by an archive, relays that hold a key's events) | the NIP defines no such tag; a proposal is a later owner step, #1187 ([ROADMAP.md](../../ROADMAP.md)) | the proposal is merged upstream |

Release: later

<a id="question-map"></a>
## Question map

Every question of the catalogue: the table that serves it, a direct query, or why it is dropped. "Direct" names the record path. Times are measured unless marked.

| q | Question | Answer | Release |
|---|---|---|---|
| q-1 | Event by id | `id_index` → `events` (p95 20.5 ms cold) | v0.1 |
| q-2 | Batch of 1 to 10 k ids | `id_index` → `events`, batched | v0.1 |
| q-3 | Do you have X, since when, on how many relays | `id_index` → `sightings` key | v0.1 |
| q-4 | Event by naddr | `events` key (kind, pubkey) + `d` | v0.1 |
| q-5 | Timeline of an author, all kinds | `by_author` (4–7 ms) | v0.3 |
| q-6 | Author and kind | direct, `events` key | v0.1 |
| q-7 | Summary of an author | `author_kind` (2 ms); a one-time key says so | v0.4 |
| q-8 | Activity of an author, 90 days | `by_author` | v0.3 |
| q-9 | Global feed of kind K | `by_time` (2–3 ms) | v0.3 |
| q-10 | All events of kind K in month M | direct, `events` partition and key | v0.1 |
| q-11 | Everything since T | `by_time` per kind, or a `sightings` window (0.06 s per day) | v0.3 |
| q-12 | Content bytes per kind and month | `kind_day` (13 ms) | v0.4 |
| q-13 | Events that cite pubkey P | `tags` #p (1–3 ms) | v0.1 |
| q-14 | Replies, reactions, reposts, zaps of X | `tags` #e | v0.1 |
| q-15 | Hashtag search; the daily trend of one hashtag | `tags` #t (count 1–2 ms); the hashtags of a day by keys: q-125 | v0.1 |
| q-16 | References to a coordinate, NIP-22 roots | `tags` #a, #A, #E, #I | v0.1 |
| q-17 | Searches by #d | `tags` #d | v0.1 |
| q-18 | Multi-letter tags | the tag names in use per kind and month: `facet_month` (`tag`, q-123); the values of a multi-letter tag stay in the body | v0.8 |
| q-19 | Tag plus kind plus author | `tags` key, then `kind` and `pk4` | v0.1 |
| q-20 | Full thread of root X | direct: `tags` #e, then bodies (NIP-10 markers in the body) | v0.1 |
| q-21 | Interaction counts of one event | `tags` #e count (2–3 ms); the events with the most different authors on a day: `cited_day` (q-127) | v0.1, v0.8 |
| q-22 | Reports and mutes against P | `tags` #p with kind 1984 or 10000 (v0.1); the counts beside the rank: reports received and sent from `author_counts`, muted by N from `bb.mutes` | v0.1, v0.10 |
| q-23 | Latest kind 0 / 3 / 10002 of P | direct with the future rule (1–4 ms); `current` | v0.1, v0.4 |
| q-24 | Latest for 10 k–100 k pubkeys | `current` (22–26 ms for 10 k) | v0.4 |
| q-25 | Latest addressable | direct; `current` | v0.1, v0.4 |
| q-26 | All current kind 0 / 3 / 10002 | `current` | v0.4 |
| q-27 | Followers of P | `bb.follows`; followers gained and lost in a window from `list_span` ([#list-span](#list-span)) | v0.4, v0.10 |
| q-28 | Profile history of P | direct, `events` key | v0.1 |
| q-29 | Deleted, expired, vanished | direct through `tags` (one event); `deletion` + `current` (all) | v0.1, v0.4 |
| q-30 | Relays that still serve deleted events | `deletion_compliance`, only on relays with a sighting of the request ([#deletion-compliance](#deletion-compliance)) | v0.8 |
| q-31 | Which relays had E, first seen when | `sightings` key (2.0 ms) | v0.1 |
| q-32 | First sighting anywhere; delay (local live arrivals only, by kind, kind 1059 out) | `sightings` key; distribution in `delay_first` | v0.1, v0.5 |
| q-33 | Is E on R at T | presence rule, `bb.presence` | v0.3 |
| q-34 | Proven absence per access class | presence rule with `sessions.access` | v0.5 |
| q-35 | Spread across relays of a set of events | direct, `sightings` key per event | v0.3 |
| q-36 | Page of an event | direct: `sightings`, `coverage_span`, the author's kind 10002 version at `created_at` (`write_relay_span` from v0.4); `transitions` and `retention` with their removal causes from v0.5 | v0.3 |
| q-37 | What do you keep of my relay R | `relay_day` (1–3 ms) | v0.4 |
| q-38 | Events seen only on R in month M, by whether the author declares R | `seen_only_here` (monthly job; not measured) | v0.4 |
| q-39 | Counts per kind and relay | `relay_kind_month` (15 ms) | v0.4 |
| q-40 | Authors per relay; relays of an author | `author_relay`, authors only (4–5 ms; 0.14 s, measured with the kind 1059 pairs) | v0.4 |
| q-41 | Summary of a relay | `relay_day` + `relay_span` + `relay_kind_month` (2–5 ms); authors from `author_relay` | v0.4 |
| q-42 | Outbox check: an author's events on the relays it declared | direct per author: the `events` key, `current`, `deletion`, `write_relay_span`, `sessions`, `retention`, the `sightings` key; undeclared holders from `author_relay` with `relay_declared` (not measured) | v0.4 |
| q-43 | List of relays with state, NIP-11, RTT | `bb.relay`, `relay_latest` | v0.5 |
| q-44 | Health history of R | `relay_health_day`, `checks` | v0.5 |
| q-45 | NIP-11 history, conformance | `checks` (nip11) + `docs` | v0.5 |
| q-46 | Software and versions over time | `relay_health_day.doc` + `docs`; relays per software and version per day: `relay_census_day` (q-120) | v0.5 |
| q-47 | NIPs declared (NIP-11 `supported_nips`) and NIPs tested (`tested_nips`, [census.md#checks](census.md#checks)) | `relay_latest` + `docs` (declared); the relay documents of [api.md#res-relays](api.md#res-relays) (tested); relays per declared and per tested NIP per day: `relay_census_day` (q-120) | v0.5 |
| q-48 | Relays and events per network | `relays.network` + `relay_day` | v0.5 |
| q-49 | Relays online (at least one answered round on the day, `relay_health_day.answered`), new, gone `dormant` per day, with their distinct addresses; the online hours are in `relay_reach` | `relay_health_day`, `relay_state_log`; the counts per day: `relay_census_day` (q-120) | v0.5 |
| q-50 | TLS expiry, DNS, country, ASN | `checks` + `certs` + `ip_info` | v0.5 |
| q-51 | Relays that ask AUTH, payment, limit writes | `relay_latest` (reasons) + `docs` | v0.5 |
| q-52 | Availability, latency per relay and day | `relay_health_day` (the daily state and medians); reachable seconds and latency values from this installation: `relay_reach` ([#relay-reach](#relay-reach)) | v0.5 |
| q-53 | Behaviour of R toward collection | direct on `sessions` (status counts) | v0.3 |
| q-54 | Build the 30166 of R | `relay_latest` ([nip66.md](nip66.md)) | v0.5 |
| q-55 | The 30166 of other monitors | `tags` #d with kind 30166 | v0.5 |
| q-56 | Census of the monitors | direct on kinds 10166 and 30166 | v0.5 |
| q-57 | Candidate URLs from stored events | discovery job ([census.md#sources](census.md#sources)) | v0.5 |
| q-58 | Coverage of R: windows, holes, skipped kinds | `coverage_span`; direct on `sessions` for an earlier cut | v0.4 |
| q-59 | Coverage matrix per month | `coverage_month` (not measured) | v0.4 |
| q-60 | A count with an honest denominator | the count with `relays_covered` and `relays_collected` from `coverage_month` and `relay_kind_month` | v0.4 |
| q-61 | Completeness against other sets | direct on `sessions` (`found`, `missing`) of NIP-77 history | v0.5 |
| q-62 | Share of lean and meta rows per kind | events per kind, month and level: `facet_month` (`level`); the rows of the record now: SQL only, direct on `events` per partition | v0.3; v0.4 |
| q-63 | Delay of derived tables, watermark | `derived_state`, `batch` | v0.3 |
| q-64 | Relays seen holding an event at any time, per kind and month; held at last audit; distinct content groups | `replication` (19 ms); `replication_month` (not measured) | v0.4; v0.5 (held at last audit) |
| q-65 | Arrival spread across relays, live only | `arrival_spread`, by band of k ([#arrival-spread](#arrival-spread)) | v0.8 |
| q-66 | Arrival delay of copies on R, measured from this host (live arrivals, authors that declare R) | `relay_lag` (5 ms per month, measured on the earlier definition) | v0.5 |
| q-67 | Publication delay by kind; late first live arrival (`backdated`, `sync`, unclassified); future (live arrivals only) | `delay_first` (10 ms, measured on the earlier definition) | v0.5 |
| q-68 | Answers to id checks: ids announced and not served, ids claimed absent and served by id | `id_checks`: two rates, never pooled ([#id-checks](#id-checks)) | v0.8 |
| q-69 | Events that no audited holder still has | `no_holder_left`: no audited holder still has it ([#no-holder-left](#no-holder-left)) | v0.8 |
| q-70 | Author-selective absence | `selective_absence`, `selective_absence_author` ([#selective-absence](#selective-absence)) | v0.8 |
| — | Which relays stop serving events they had, by removal cause | `relay_removal_month`, with `audited` (ids) as the denominator; unexplained removals only in the share; over all relays: q-118 | v0.5 |
| q-71 | Overlap, Jaccard, containment, distinct content groups | `overlap` | v0.4 |
| q-72 | Relays that also hold the events of R | `overlap` (containment of R in each relay); outside the top 1,000, the direct pair count for R (about 1 s) | v0.4 |
| q-73 | Events per day by kind and class | `kind_day` (20 ms for 90 days) | v0.4 |
| q-74 | Active authors per day, week, month; one-time keys apart | `active_authors`, `author_day`; the one-time keys from `author_dist`, as of the last month end | v0.4 |
| q-75 | New authors by their first `created_at`, retention cohorts; new to this installation | `author_cohort` (`flow` `new`, `cohort`: q-111); new to this installation per insert month: `author_dist` (`first_ins`); SQL only for another cut: `author_kind` + `author_day` | v0.4 |
| q-76 | New and unknown kinds per month | direct on `kind_day` (first month of each kind 16 ms) | v0.4 |
| q-77 | Client usage | events that carry a `client` tag, by value: `facet_month`, `facet_day` (q-124) | v0.8 |
| q-78 | Reproducible numbers at an instant | sums with `ins ≤ T` over `kind_day`, `relay_day` | v0.4 |
| q-79 | Content byte share of each kind | `kind_day` (`bytes` is the sum of `content_len`: the bytes of the content, not of the event) | v0.4 |
| q-80 | Concentration of authors per relay or kind | per kind and month: `author_volume_month` (`top10`, `top100`, `top1000`: q-110); per relay: SQL only, direct on `author_relay` (390 M rows) | v0.4 |
| q-81 | Follow edges | `bb.follows`; the followed list from the kind 3 winner; the history of each edge in `bb.follow_span` | v0.4, v0.10 |
| q-82 | Mutuals, 2-hop set | `bb.follows` by key | v0.4 |
| q-83 | PageRank, NIP-85 | personalized PageRank from `[rank] seeds`: `rank`, `rank_runs` ([#rank](#rank)); from any key on request by walks; NIP-85 assertions of the floor set ([nip85.md](nip85.md)) | v0.10 |
| q-84 | Zaps received and sent | receipt counts: `tags` #p and #e with kind 9735 (v0.1); receipt amounts (unverified) by receiver, event and stated sender, with the median, the classes counted apart and the share of the 10 largest signers: `zap_month`, `zap_signer_month` ([#zap-month](#zap-month), v0.10) | v0.1; v0.10 |
| q-85 | Comparison of relays by reachability and latency | no score: availability and latency apart, from this installation, `relay_reach` ([#relay-reach](#relay-reach)); over the relays of one network: q-121 | v0.5 |
| q-86 | Recommended relays | SQL only: `bb.follows` + `author_relay`; not measured | v0.4 |
| q-87 | Attestation of a compromised key | `tags` #p with the attestation kind | v0.1 |
| q-88 | Substring search | direct scan of `content` through read-only SQL | v0.3 |
| q-89 | NIP-50 full-text search | text index ([api.md](api.md)) | v0.9 |
| q-90 | Profile search by name or NIP-05 | text index over `current` kind 0 | v0.9 |
| q-91 | Daily rebuild of an analysis | read-only SQL with `ins > last` | v0.3 |
| q-92 | Export of a month | `bigbrotr export` with a month filter ([data.md#export](data.md#export)) | v0.4 |
| q-93 | Daily delta by insert day | `bigbrotr export --after` | v0.4 |
| q-94 | Custom slice, JSONL | `bigbrotr export` | v0.4 |
| q-95 | Provenance of a relay in a file | `bigbrotr export` of `sightings` for one relay | v0.4 |
| q-97 | Graph and ranking in Parquet | export of `bb.follows` and `bb.follow_span`, and of `rank` and `rank_runs` ([data.md#export](data.md#export)) | v0.10 |
| q-102 | Lifetime classes of authors | `author_dist` (`lifetime`); SQL only for another cut: `author_kind` (first, last) without the kinds of one-time keys | v0.4 |
| q-103 | Events per author; authors with one event | `author_dist` (`events`: the row 1 is the authors with one event), per month `author_volume_month` (`b` = 1); SQL only for another cut: direct on `author_kind` without the kinds of one-time keys (0.82 s, measured with kind 1059); on the test corpus 20,845,965 keys have one event, 8,572,499 of them gift-wrap keys (measured with DuckDB) | v0.4 |
| q-104 | Coverage of the top N relays | `holder_month` (`cover`): q-112 | v0.4 |
| q-105 | Intersections of author sets per kind | per month the authors of a kind, a NIP or a family, and those of one group only: `author_volume_month`; any other set: SQL only, `author_kind` (one scan of 1.24 GB) | v0.4 |
| q-106 | RTT distribution, clearnet against Tor | direct on `checks` with `relays.network` | v0.5 |
| q-107 | Monthly share per kind | `kind_day` (13 ms) | v0.4 |
| q-108 | The totals of the installation and what changed: events, content bytes and events on relays seen in all; authors in all, with the authors of one event; each headline as it was shown on each day | `seen_day`; `author_dist` (once a month); `headline_log` (the change and the revision); the values of a day and a month are reads of `kind_day`, `active_authors` and `bb.replication_summary` | v0.4 |
| q-109 | Events and content bytes by defining NIP and by family | `kind_day` through the kind registry: `bb.kind_day` gives `name`, `nip` and `family` ([data.md#kind-registry](data.md#kind-registry)) | v0.4 |
| q-110 | Authors per kind, NIP, family and month; events per author; the share of the most active authors | `author_volume_month` (4.7 s for a month, 4,728 rows, measured) | v0.4 |
| q-111 | Cohorts; authors that are new, stayed, returned and left; active days | `author_cohort` (11.5 s for the whole table, 3,903 rows, measured) | v0.4 |
| q-112 | Relays read, in the order of size, against events seen | `holder_month` (`rank`, `cover`), `bb.relay_cover` (26.3 s for a month, 1,510 rows, measured) | v0.4 |
| q-113 | Relays per author; authors seen on one relay; authors per relay | `author_dist` (`seen_on_relays`); `relay_declared` (`authors_seen`, `declared_authors`) | v0.4 |
| q-114 | Events seen only inside one group of relays: `stats one-group` | `holder_month`: `no_other_host`, `no_other_network` (v0.4); address, AS, country, stated operator and software (v0.5) | v0.4; v0.5 |
| q-115 | Concentration: the share of the 1, 5 and 10 largest, the sum of the squared shares, the smallest number for half | a read of one ranked list ([#reads](#reads)): relays by pairs and `cover` (`holder_month`), a dim of `relay_census_day`, the declared relays (`relay_list_stats`), clients (`facet_month`), zap signers (`zap_signer_month`); no table | v0.5 |
| q-116 | Relay lists: how many, how long, how old; the relays that authors declare; declared relays that do not answer or are not known | `relay_list_stats` | v0.4 |
| q-117 | The relay of the first live arrival at this host, by whether the author declares it | `relay_first` | v0.5 |
| q-118 | Events gone from relays, over all relays, by removal cause and by the month of the event | `bb.gone_month`, a view of `relay_removal_month` | v0.5 |
| q-119 | Measured retention horizons, beside the declared retention | `bb.retention_horizon`: a view over `retention` and `docs` ([#reads](#reads)) | v0.5 |
| q-120 | The relays as a population over time, by each census fact: `stats relay-census` | `relay_census_day` | v0.5 |
| q-121 | Reachable time over the relays of one network; one relay beside the others | a read of `relay_reach` for the window over every relay: the days of the window (600,000 rows for 30 days at 20,000 relays) | v0.5 |
| q-122 | What other monitors publish about a relay, beside own checks | later row | later |
| q-123 | Tag names in use per kind and month; events with an expiration, a content warning, a protected mark | `facet_month` (`tag`) | v0.8 |
| q-124 | Clients and bridges: events that state them, keys per day | `facet_month`, `facet_day` (`client`, `bridge`) | v0.8 |
| q-125 | The hashtags of a day, by keys | `facet_day` (`hashtag`) | v0.8 |
| q-126 | Interactions per day: reposts, reactions, comments and zap receipts; notes, replies and quotes; reactions by their content | `kind_day` (v0.4); `facet_month` and `facet_day` (`note`), `facet_month` (`reaction`) | v0.4; v0.8 |
| q-127 | The events that the most different authors replied to, quoted, reacted to, reposted or zapped on a day | `cited_day` ([#cited-day](#cited-day)) | v0.8 |
| q-128 | Content size per kind | `facet_month` (`size`) | v0.4 |
| q-129 | Activity by hour of the week | `facet_month` (`hour`) | v0.4 |
| q-130 | Current profiles by NIP-05 domain, lightning address domain and the `bot` field | later row | later |
| q-131 | Media hosts | `facet_month` (`media_host`) | v0.8 |
| q-132 | Reports by type | `facet_month` (`report_type`); the reporters: `author_volume_month`, kind 1984 | v0.8 |
| q-133 | Repeated text | later row | later |
| q-134 | Strings of the form of a private key in the content of the text kinds | `facet_month` (`nsec`) | v0.8 |
| q-135 | The writing script of notes | later row | later |
| q-136 | The follow graph with no seeds: size, degrees, mutual edges, the age of lists; mutes and reports as distributions | `author_dist` (the graph metrics) | v0.10 |
| q-137 | Follows added and removed per month | later row | later |
| q-138 | Zap receipt totals per month, amounts, receivers | a read of `zap_month` for the month (its `p` rows) and of `zap_signer_month` | v0.10 |
| q-139 | What a day of collection brought; what this installation asks of one relay | `seen_day`; direct on `sessions` by relay | v0.4 |
| q-140 | Events expected on declared relays and seen, over all relays | a read of `selective_absence` for the month | v0.8 |
| q-141 | Deleted events by kind and by time to deletion | later row | later |
| q-142 | One author's events of the last 90 days on relays: relays per event, events on one relay, events on no declared relay | `relays_per_event` of the author document ([api.md#res-author](api.md#res-author)): the `events` and `sightings` keys, `write_relay_span`; at most the latest 2,000 events of the window (start value; 452 events read 579,810 `sightings` rows in 0.18 s, measured, own engine) | v0.4 |
| q-143 | One author's deletion requests and what each relay did | `deletions` of the author document ([api.md#res-author](api.md#res-author)): the key of `events` (kind 5), the targets through `id_index`, then the keys of `sightings` and `transitions`; at most the latest 20 requests and ten targets of each (start values) | v0.8 |
| q-144 | Relays that serve restricted kinds with no AUTH | `restricted_served` | v0.5 |
| q-145 | What a second point of view saw that this one did not | later row | later |

The catalogue has no q-96 and no q-98 to q-101. **SQL only** marks an answer that is a scan above the budget of a resource read ([api.md#budget](api.md#budget)): it is a recipe for `bigbrotr sql`, never a document.

Release: v0.1 to v0.10

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data; every figure at 10 G events is a linear estimate.
- Rebuilds of `relay_kind_month`, `relay_span`, `relay_lag`, `delay_first`, `author_day`, `deletion`: estimated from tables with the same input.
- `write_relay_span`, `seen_only_here`, `replication_month` and the `weighted_share` denominator: size and time not measured.
- The future rule (the test corpus has no future-dated event), the `v` deletion rows, `active_authors`.
- The direct pair count for the top 1,000 relays over all months (one month measured).
- Month-by-month rebuilds at 10 G events.
- The reads marked "not measured" in the question map.
- `coverage_span` and `coverage_month` on real sessions: the numbers of [#coverage](#coverage) are of a synthetic record.
- `relay_removal_month`, the removal causes, `transitions` and `retention`: no live audit data yet.
- The tables of v0.8 and v0.10: sizes and step times; each was run only on a fixture of the design pass (ClickHouse 26.8.59.11), where it equalled its direct query. The `samples` bytes per row on real rows.
- Replay tests r4 to r8, the rebuild with `EXCHANGE TABLES` and the kept months of removed data, the roll-up under the day-job lock.
- The slice value of 400 B a key on real rows at full size, and the rebuild of a `sum` table in slices ([#sum-once](#sum-once)).
- The whole-table steps in 256 chunks, and one read of a month at full density.
- The cost of `relays_collected(M)` and of the denominators at an earlier cut.
- That `fsync_part_directory` keeps a statistics part across a real power loss, that an attach keeps its rows across one, and the rebuild of a `sum` table at full size.
- The day pass on a day that touches every month at full density (an audit day).
- The tables of q-108 to q-145: every number marked "own engine" is one run on a loaded host, on address rows with no relay map; the pass with the facets in slices; `relay_first`, `restricted_served`, `relay_census_day`, the `seen_on_relays` rows of `author_dist`, the reads of q-143 and of `bb.retention_horizon`; `author_volume_month` and `holder_month` on a full-density month; the rebuild of the facet tables.

Release: —
