# What a release must show

`tools/gate full` and hosted CI prove everything that a test can show: the release build is green in both, with no open fuzz crash and no open advisory, and the security tests are those of [security.md](spec/security.md#exit-tests). `release-check` holds the two lists that a release ships, the seeds and the ranges of the CDNs, to an age of at most 60 days, and each artefact of a release has an SBOM and an attestation that verify (#566). This page holds the rest: what only a run on a real installation shows. Each question has one script in `tests/acceptance/`, and this page is the home of its pass values.

A script judges the commit `COMMIT` (default: the head of `origin/dev`), from the artefacts that CI built of it ([code.md](spec/code.md#artefacts)), by its own SQL and with a reader of its own. It exits 0 when every value passes, and else says which one did not. A measure that the harness does not have yet fails with its name. Most pass values are start values: a measurement may move them, in a pull request that says why. A script with changes that are not committed judges nothing.

**A proof counts for a release** only when it passed on a commit that is an ancestor of it, and nothing that the proof measures changed in between. So a repair repeats the proof that failed and those whose question it touches, and after the last piece of #2640 every proof of this page runs again before `1.0.0`.

**A proof that stops a role, kills an engine or changes the memory** runs on a stack of its own, never on the one of a run or of staging, and stops no other stack.

Which of them come before `0.1.0` is the list of #2095. The rest come before `1.0.0`: the days (#2845), the whole load test (#1769) and the reviews (#944).

<a id="release"></a>
## In a day and a night

| Question | Script and time | Passes if |
|---|---|---|
| Does a person with a clean host get an archive that works? | `install.sh`, 1 h 30 | `init --yes --json` gives the bytes per event of the header of `config/seeds.txt`, for each kind group over 1% of the events and in total. `migrate` fills two empty engines, each ledger equals its files ([data.md](spec/data.md#migrations)), and `doctor` exits 0. On a host with an empty image cache, a user that is not root runs `init --yes` and `docker compose up -d --wait`; after 1 h of collect `config check` and `doctor` exit 0, `event` prints an event that the live oracle got, with its presence, and `sql` returns it as `reader`. Each image starts on arm64. By hand, once: the same on a host with SELinux on |
| Is the record right while it runs? | `run.sh 65m` on staging with every relay; `run.sh 12h` with `memory = "3GB"` and `--relays seeds:20`, over a night | [The run](#run) |
| Does a closed session of history hold what a second reader finds? | `history.sh`, 1 h, in a run | 20 relays of 5 families by `REQ`: 0 ids missing. 5 relays by NIP-77, strfry and one other family: 0 missing but those that the session counted unserved, each id that only the record has explained, and at most 70 bytes for each id over the sessions with 10,000 ids or more |
| Does the census find relays and tell a copy from a relay? | `census.sh`, 2 h, on staging with Tor on | 5,000 candidates validated. Each change of the registry has its row in `relay_state_log`, each address that was tested its row in `alias_tests`. An alias decision moves the counts of `relay_day` and changes no sighting. 5 Tor relays opened. `oom_kill` 0, no insert rejected |
| Does it hold the load? | `load.sh`, 6 h, with `BB_CORPUS` naming a copy of the test corpus (there is no default: with none the harness ends with exit 2) | Rows 0 to 7 and the read load of [the load test](#load-test); the byte pools empty after rows 3, 5 and 7; `oom_kill` 0. In row 3 the statistics ran at least 360 s beside the load, with no gap over 120 s between two epochs |
| | `load.sh scale`, 30 min | 5,000 relays with 2,500 live sockets for 20 min: row 0, the 1 × values of row 1, collector memory of the last 10 min at most 1.1 × the first |
| | `load.sh small`, 2 h | At 3 GB with 20 relays: rows 0, 1, 3, 4 and 7, with the history of row 3 at 90% to 105% of `bandwidth`, and collector memory of the last 10 min at most 1.1 × the 10 before |
| | `load.sh public`, 1 h | 1,000 anonymous addresses at their limit and 10,000 of one IPv6 /48, at 10 × live: live p95 at most 5 s, no read pause, each request over its budget refused with 422, 429 or 503 and none slower than its budget; the point reads of the operator p99 at most 200 ms and never `busy` |
| | `load.sh serve`, 1 h | The read load with its point reads through `serve` |
| Does an acknowledged epoch survive a crash? | `crash.sh`, 2 h | 20 cycles of the [crash drill](spec/code.md#crash-drill), each with unsynced bytes lost and an epoch acknowledged: every acknowledged epoch present, each of its events in the locators and in `by_arrival`, each statistics table equal to its rebuild, each invariant 0, and over the cycles a relay with a pinned time at a kill. Then the [power-cut test](spec/code.md#power-cut) |
| Does a restore bring everything back? | `restore.sh`, 45 min; `restore.sh FOLDER LENGTH` for the record of a run of staging | `backup verify --all` exits 0. On an empty host with new engine passwords the rows of each table and partition equal `BACKUP.json`, less the events that came back with no sighting ([data.md](spec/data.md#after-a-restore)), and no job and no derived table is lost. `doctor` exits 0, and collect fetches the gap from the history of the relays |
| Does an export hold the record, and does an import bring it back? | `import.sh`, 2 h, from 22:20 UTC; `import.sh EXPORT EVENTS` for an export of staging with at least so many events | Two exports of one cut are equal, and an open day is refused. DuckDB reads each file with the rows and the columns that the manifest names. The import into an empty installation gives the same events, signatures, sightings and aliases, the registry rules of [data.md](spec/data.md#import), nothing else, and the rows of A01 to A08 ([api.md](spec/api.md#reference-analyses)), but A06 and A07, which are compared with DuckDB on the source alone: on the importing side only at size |
| Does an upgrade keep the record, and does the way back work? | `upgrade.sh 12h`, over a night | The documented upgrade to the same build with one more migration, the rollback from the `pre-` backup and the upgrade again: each time `doctor` exits 0 and each scan view of `bb` has the rows of the backup, to its last insert day (not `relay_check_latest`, `relay_health_day` and `derived_state`, which no backup holds). The upgrade during a backup of a base: `migrate` exits 0, both ledgers are right, collect writes within 300 s, the next backup proves whole. A database of another schema file is refused: exit 2, nothing written, and the message says how to start again |
| Do the alerts leave the host, and nothing else? | `alerts.sh`, 1 h 10 | With no target set nothing leaves in 10 min in which an alert fires. One heartbeat each 5 min, none while the verdict is `fail` or after `docker compose stop`. `BackupLate` arrives as `firing` and then `resolved`, each within 10 min |
| Does a visitor get the pages? | `pages.sh`, 1 h, on staging | Each `curl` example of [api.md](spec/api.md) answers as documented, by the schema of `/openapi.json`. Each kind of page of the public view: status 200, 0 errors of the Nu HTML Checker, 0 violations of the WCAG 2.2 A and AA rules by axe-core. A new installation goes public by the steps of [deploy.md](spec/deploy.md#public), and there `/` gives 200 and `/v1/status` 401 to a client with no token |
| Does the archive relay say what the API says? | `relay.sh`, 2 h, on a stack at 3 GB | The 1,000 filters of the fixture answer as HTTP does ([api.md](spec/api.md#relay-equals-http)). strfry syncs a window by NIP-77 and holds each of its ids. Sessions at their cap stay in the memory of `serve`: 1, 2 and 16 at one moment at 3 GB, 16 together at 4 GB with `serve = "850MB"` |
| Is the rank of a real graph right and in time? | `rank.sh corpus`, 10 min | On the graph of the test corpus, 6,728,225 nodes and 50,676,898 edges, with the seeds of `tests/acceptance/data/rank-seeds.tsv`: the run ends in 2 min; the estimate from one key gives at least 97% of the exact top 1,000, with each scaled rank within 2 of the exact one (measured: 98.8% and 1) |

<a id="run"></a>
### The run

`run.sh start LENGTH`, then `run.sh check LENGTH`, for a run of any length on a stack that is up. Every value counts from the start.

| Part | Passes if |
|---|---|
| Record | sightings over the whole length, of at least 90% of the active relays; at least 1,000 events in the first hour; both invariants of `doctor` 0; under a day `scrub` finds each stored id and signature right |
| Live | over the first hour, or from 48 h over the last 24 h, five relays with a second reader, each with at least one pair that both of its sockets got: 0 missing of those pairs inside a covered window, and at least 90% of the pairs covered ([code.md](spec/code.md#acceptance)) |
| Engines | each container is the one of the start, never restarted, with `oom_kill` 0; no insert rejected; copies resolved in RAM at least 99% and repeated bodies at most 1%, in each sample; a sample with bytes of a cold month |
| Memory of collect | from 6 h: the last hour at most 1.1 × hour 3; at 7 days: day 7 at most 1.1 × day 2 |
| Credit and history | credit settles within 5 min inside 25% ([flow.md](spec/flow.md#credit-settles)); history at least 90% of `bandwidth` while work is left, or a stage is named that holds it back ([flow.md](spec/flow.md#status)) |
| Disk | free space above the history guard, by `status` and by `df` |
| Census | no change of health from an unknown or refused round; `relay_state_log` equals the states that the oracle computes again from the checks ([census.md](spec/census.md#life-cycle)); new connections inside the budget of [collect.md](spec/collect.md#limits); no event of the write probe in `own_events` |
| Refusals | from 24 h: at most 5% of the relays refused over 10% of the attempts of a day |
| Alerts | each alert that fired has its fix; a time with no history credit has the text of `status history` beside it |
| At 7 days | each check of the census reached 1,500 relays; no role opened a connection to an address that is no relay, no engine and nothing the operator set ([security.md](spec/security.md#outbound)) |

Reported: refusals, session ends and flags per family, connections that reached nothing, the bytes of `sessions` a day.

<a id="load-test"></a>
### Load test

Setup: [flow.md](spec/flow.md#load-test). The harness judges a run by `crates/replay/src/loadtest/pass.rs`, which holds each number of a cell in the same order (`pass_values_match_exit_md`), so a cell cites a limit of another document and does not repeat its number. `oom_kill` is 0 in every row ([code.md](spec/code.md#load-report)).

| Row | Passes if |
|---|---|
| 0 | each copy a replay relay sent inside a live arrival window, and each event it holds inside an `ok` history window, has a sighting for that relay, but an id that a `neg` session counted unserved: 0 missing; per `ok` `neg` session the ids without a sighting at most its `missing`, each in its `unserved` when `missing` is at most the limit of that list ([data.md](spec/data.md#sessions)); no sighting of a pair never served or announced: 0 extra |
| 1 | 1 ×: collector at most 1 core, ClickHouse 2; 10 ×: live p95 ≤ 5 s, chain ≤ 50% of the epoch, parts ≤ 100, 0 read pauses |
| 2 | the whole collect path (sockets, admission, dedupe, chain) on the replay server: at least 3,858 events/s and 135,000 sightings/s (start values); 0 memory errors; the stage that gives way named |
| 3 | 1 × live + unlimited history, 1 h: live p95 ≤ 5 s; credit settles within 5 min inside 25%; collector memory, last 10 min ≤ 1.1 × the first; history 18 to 21 MB/s; parts < 600; 0 delayed or rejected inserts |
| 4 | ClickHouse stopped 60 s: each live session ends where reading stopped; resume under 30 s; no confirmed epoch lost |
| 5 | hostile relays: others' live p95 changes under 10%, lag under 5 s; 0 sightings from false signatures or unserved announcements; broad-filter relay flagged, no `ok` session; the sessions of the relay that leaves ids out of its NIP-77 set, and of the relay that hides an event from its set and from broad `REQ` answers, `inconsistent`; the slow-reader relay's live sessions end at each pause and row 0 passes for it; no connection or request to the 429 host before 120 s; requests to the rate-limited host under its limit after the first refusal; the relay at 5,000 events/s has at most 3 live sessions ended by the pause limit in any hour, then its live subscription closed for the hour; no sample and no absence for kinds 4 and 1059; the relay that ignores `until` (`IgnoreUntil`) is not class `paged`; the 30-day relay (`DepthLimit`) keeps class `paged` with a depth limit |
| 6 | `id_index` rebuild at 10 × live: live p95 ≤ 5 s |
| 7 | 8 GiB volume: credit 0 within 2 ticks; the guard closes each live subscription, 0 rejected inserts; `prune --before` frees space; resume under 60 s, gaps return as `req` |
| read | the writer is fed 300,000 sightings/s and 20,000 events/s with no socket, beside 128 clients of the lookup views and 32 of heavy scans as `reader`: chain p50 under the 2 s epoch; point reads p99 at most 200 ms, relays of an event at most 500 ms; while the scans run the writer holds 300,000 sightings/s and 20,000 events/s |

<a id="days"></a>
## In days

| Question | Script and time | Passes if |
|---|---|---|
| Does it stay right for a week? | `run.sh 7d` on staging with every relay; `run.sh 72h` at 3 GB with 20 relays | [The run](#run) |
| Does the size that `init` names hold? | `estimate.sh`, after the 7 days | the bytes per event of each kind group over 1% of the events, and in total ([data.md](spec/data.md#kind-group-ids)), inside the range that `init` prints or within 30% of its middle |
| Does the audit reach every relay, and what does the record miss? | `audit.sh`, after the 7 days | each relay with NIP-77 at the start had an audit that ended in the 7 days; under 1% of the ids of the v0l dumps of those days missing, each whole day of them covered. Reported: what relays removed ([statistics.md](spec/statistics.md#relay-removal-month)) |
| Is each shipped seed worth starting from? | `seeds.sh`, after the 7 days | the window of the list is at least 48 h; each seed is in the registry, no alias, the only one of its host, and met the criteria of [census.md](spec/census.md#seeds) over that window and over the 7 days |
| Does the record of a week come back? | `restore.sh FOLDER 7d`, then `import.sh EXPORT` with at least 1,000,000,000 events ([flow.md](spec/flow.md#size-data-set)) | as above; A01 to A08 equal DuckDB on the export; the report of the import equals its manifest. Reported: time and peak disk |
| Does an upgrade hold with a day of record? | `upgrade.sh 24h` (#2094) | as above |
| How much does NIP-85 sign in a day? | `rank.sh change`, 4 days | reported: assertions, deletions and bytes of 3 runs in a row after the first run of the view |
| Does a full month fit? | `load.sh density`, 11 h, as soon as the schema is final | 10 G sightings in a month: chain under 50% of the epoch; the month compacts inside the free disk; each path of [api.md](spec/api.md#read-paths) at most 2 × its p99 on the test corpus, at 1, 10, 30 and 100 parts; the same rows after an import with the oldest day first and with the newest first; a count by kind over each view in the 4 GB of `reader`. Reported: the day pass and the rebuild of the month |
| Do many months fit? | `load.sh multimonth`, 2 days, as soon as the schema is final | a sync into 6 full months: backlog cleared in 48 h; peak disk at most 1.4 × the largest partition (measured on a full month: 1.34); no rewrite starts before the parts of the one before it are gone ([data.md](spec/data.md#compaction)); reads and chain as in a full month. Reported: the chain p95 while an `OPTIMIZE FINAL` runs |
| Does it hold on the disks it is made for? | `disks.sh`, a day, on a host with two mirrored SATA SSDs and no other installation (#2085) | rows 0 to 4 of the load test and `crash.sh`; an event by its id with cold disks p95 at most 200 ms over 1,000 ids. Reported for the release notes: the restore of the 7-day backup, one `OPTIMIZE FINAL` of the largest month, the longest fsync of 4 KiB under a write of 34 GB |

## Before the schema freezes

A reader who built none of it reviews each critical mechanism ([code.md](spec/code.md#review-rule)) and the security of the whole, and finds no must-fix (#944). A review counts while no file that it read changed between its commit and the tag; else it is made again.

The schema freezes at `1.0.0` ([data.md](spec/data.md#freeze), #922): the runs of the days were on the same files, `git diff --stat <commit of the run> <candidate> -- migrations/` prints nothing. The first installation that keeps data is #927.
