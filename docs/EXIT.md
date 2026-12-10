# Exit tables

Lock: `plan`. One table per stage: a check, its pass value with its mark, and the script in `tests/acceptance/` or the gate tests that judge it. This file is the one home of every pass value; `docs/spec/` links its rows. A row that goes is deleted, the rows after it are renumbered, and the same plan PR updates every reference to them. The tables of v0.4 to v0.10 hold the rows that `docs/spec/` names; the planner adds rows at the end of a table when it plans the stage. A stage closes when its issues are closed, every row of its table passes on its code, and every release test that [code.md](spec/code.md#release-tests) names for the stage passes in the full gate on the commit of the tag (one box of the Close issue: a named test that no table row runs is still a condition of the close). `tests/acceptance/run vX.Y` runs the scripts of one stage. The planner drafts them when it plans the stage; the owner merges them. A script whose command does not exist yet fails with a clear message.

**Fast rows, v0.1 to v0.10.** Each row of a build stage runs in at most about two hours of wall time (estimate): the gate, a load test on replay, the crash drill, the oracles on a run of about one hour, an install, an upgrade and a restore on a data set of minutes. Every longer proof is a row of [v1.0](#v1.0). No stage waits for a long run or a study, and the soak on staging gates nothing ([deploy.md](spec/deploy.md#staging)).

**Runs** (65 min at a stage; 72 h and 7 days at v1.0). A run uses the staging stack (`/work/staging`, project `bigbrotr-staging`), not the stack of the gate: the run's build and relays replace the soak for the time of the run, and the soak goes on after it. The script's `start` mode writes `RUN_START` (Unix ms) into the run folder; the check counts only rows written since then, by its own SQL. A failed run, or a merge into the record path (`crates/core/`, `crates/net/`, `crates/store/`, `crates/bigbrotr/src/collect/`, `migrations/`), starts the run again. In v1.0 no gate needs the cores, so up to three staging stacks run at once, each its own Compose project: cores 0-7, 8-15 and 16-27, the memory of each from its own `bigbrotr.toml`. The 7-day run sets the length of v1.0.

<a id="early-proofs"></a>
**Early proofs.** A long proof of [v1.0](#v1.0) may run before v1.0. It counts for v1.0 when it ran on a build made after the close of the stage that completes its mechanism, and no file of the paths it exercises changed since. The run records its commit; the v1.0 issue checks that `git diff --stat <commit>..<tag> -- <paths>` is empty, else the proof runs again. Only the 7-day run (row 2) must run on the final build. So a long proof starts as soon as its stage closes, beside the build.

**Families**: the fixture `tests/acceptance/data/families.tsv`, which the scripts and the oracle read. It holds one line per relay URL with its software family: the last path part of the newest NIP-11 `software` of that relay in the test corpus. The project tool `gates/corpus/` built it once. A relay that is not in the file is `unknown` and counts toward no family.

<a id="upgrades"></a>
**Upgrades.** No stage before v1.0 keeps data ([deploy.md](spec/deploy.md#upgrade)), so the upgrade rows of a stage test the mechanism only: rows 1 and 2 of each stage table from v0.4. U1 `vX.Y-upgrade.sh`: `migrate` applies every migration of the stage to an empty database: exit 0, then `doctor` exit 0. U2 `vX.Y-upgrade-refuse.sh`: the tag before, 10 minutes of collect (start value), then `migrate` of this build on that database: exit 2, nothing written, and the message names the rebuild (the data folder to delete). No row before v1.0 checks the `bigbrotr.toml` of an older stage: the configuration promise starts at v1.0. The upgrade and the rollback with data kept run once, at size, from the v0.10 tag ([v1.0](#v1.0) rows 11 and 12).

<a id="v0.1"></a>
## v0.1 tracer

On the staging stack (`/work/staging`), not the stack of the gate.

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | 65 min of `collect` on the 20 relays of `config/tracer-relays.txt` ([code.md](spec/code.md#acceptance)) | since `RUN_START`: events at least 1,000 (start value; the network: 75,000 an hour, measured); sightings at least events; relays with sightings at least 18 (start value); `first_seen` span at least 3,600 s; invariants 0 | `v0.1-collect.sh` |
| 2 | Live oracle: a client with no product code listens to the first 4 tracer relays for 3,600 s ([code.md](spec/code.md#acceptance)) | it ran at least 3,540 s; each logged pair inside a covering live session (2 s margin; [data.md](spec/data.md#sessions)) has a `live` or `live_auth` sighting: 0 missing, 0 found only by another method; each relay reached has sightings; covered pairs at least 90% (start value) | `v0.1-oracle.sh` |
| 3 | Scrub of every stored event ([cli.md](spec/cli.md#short-commands)) | `checked` at least events, events above 0, `bad` 0 | `v0.1-scrub.sh` |
| 4 | Verification vectors ([code.md](spec/code.md#tests)) | `vectors: 38 checked, 0 wrong` | `v0.1-verify.sh` |
| 5 | Hosted CI on `dev` ([code.md](spec/code.md#ci)) | the newest 5 green push runs each under 600 s; the artefact prints `bigbrotr 0.1.0` | `v0.1-ci.sh` |
| 6 | Security exit tests of v0.1 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full`; no open fuzz crash | gate |

Why: the tracer relays are among the busiest; 2 of 20 may be down for the hour; a relay that drops `collect` but not the oracle, on the same address, for over 6 minutes of the hour is a defect to read.


<a id="v0.2"></a>
## v0.2 engine

The logical model is settled at the close ([data.md](spec/data.md#freeze)): columns, types, enum values, the version rule, `ins`, `src`, the meaning and statuses of `sessions` (with `remote_ids`), relay identity (URL rules v1). It freezes at v1.0. No v0.3 mechanism is in this table. The locator rebuild, `prune --before` and the repair after an unclean stop are v0.3 rows. The 72 h run is [v1.0](#v1.0) row 1.

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | Load test rows 1 to 5 ([setup](spec/flow.md#load-test)), `memory = "24GB"`, `connections = "auto"` (3,600) | [Load test](#load-test) | `v0.2-loadtest.sh` |
| 2 | Load test row 0 after each step and in rows 3 to 5 ([flow.md](spec/flow.md#load-test)) | [Load test](#load-test) | `v0.2-loadtest.sh` |
| 3 | Crash drill ([code.md](spec/code.md#crash-drill)), 20 cycles at 10 × live | 20 of 20; each lost unsynced bytes; 0 acknowledged epochs lost; each locator gap in a `marked_day` day; invariants 0 | `v0.2-crash.sh` |
| 4 | 65 min run on staging: 200 relays, at least 5 families, 5 NIP-77 relays (strfry and one other) ([code.md](spec/code.md#acceptance)) | since `RUN_START`: span at least 3,600 s, relays with sightings at least 180 (start value); invariants 0; copies resolved in RAM at least 99%, repeated bodies at most 1%; `oom_kill` 0 for collect and ClickHouse; the live oracle of the hour as v0.1 row 2; no `InsertRejected`; each `HistoryCreditZero` with its `status --why credit` text, its cause in the Close comment; reported: refusals per family from the `relay_status` day counters, `refused` and `inconsistent` shares and broad-filter flags per family | `v0.2-run.sh` |
| 5 | History oracle: 20 relays of the row 4 run, at least 5 families ([code.md](spec/code.md#acceptance)) | per relay, a REQ walk of a random sub-window (at most 1 h) of one closed `ok` `req` session of the run: 0 ids missing from its record | `v0.2-history-oracle.sh` |
| 6 | NIP-77: 5 relays of the row 4 run, strfry and one other ([code.md](spec/code.md#acceptance)) | per relay, the walk of row 5 on an `ok` `neg` session within 15 min of its end: 0 missing; each record id the walk lacks was seen there before the session (its `have` side), is an older version of a replaceable or addressable event, is named by a kind 5 the relay serves, or expired (NIP-40): 0 other; bytes per remote id over `ok` `neg` sessions since `RUN_START` with at least 10,000 `remote_ids`: at most 70 B (start value) | `v0.2-nip77.sh` |
| 7 | Logical model settled ([data.md](spec/data.md#freeze)) | `schema::tables_match_data_md`, `schema::frozen_ddl_hash` (the logical hash, pinned at this close), `schema::src_rows_stay_apart` (rows with `src` 0 and N on one key stay apart, `min(first_seen)` per `src`, `DELETE … WHERE src = N` removes only N) and `schema::canon_map_equals_merged` (`dictGetOrDefault` over address rows equals the merged count) pass | `v0.2-settled.sh` |
| 8 | URL rules v1 and the dial guard ([census.md](spec/census.md#exit-tests)) | every vector passes; no collision on the 19,286 URLs of the test corpus | gate |
| 9 | Security exit tests of v0.2 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |

<a id="load-test"></a>
### Load test

Setup: [flow.md](spec/flow.md#load-test). Start values. Memory passes on the cgroup (`oom_kill` 0). Each part runs in under two hours: the four steps of rows 1 and 2 take 80 min, row 3 takes 1 h (estimates).

| Row | Stage | Passes if |
|---|---|---|
| 0 | v0.2 | each copy a replay relay sent inside a live arrival window, and each event it holds inside an `ok` history window, has a sighting for that relay: 0 missing; no sighting of a pair never served or announced: 0 extra |
| 1 | v0.2 | 1 ×: collector at most 1 core, ClickHouse 2; 10 ×: live p95 ≤ 5 s, chain ≤ 50% of the epoch, parts ≤ 100, 0 read pauses |
| 2 | v0.2 | the whole collect path (sockets, admission, dedupe, chain) on the replay server: at least 3,858 events/s and 135,000 sightings/s (start values); 0 memory errors; the stage that gives way named |
| 3 | v0.2 | 1 × live + unlimited history, 1 h: live p95 ≤ 5 s; credit settles within 5 min inside 25%; collector memory, last 10 min ≤ 1.1 × the first; history 18 to 21 MB/s; parts < 600; 0 delayed or rejected inserts |
| 4 | v0.2 | ClickHouse stopped 60 s: each live session ends where reading stopped; resume under 30 s; no confirmed epoch lost |
| 5 | v0.2 | hostile relays: others' live p95 changes under 10%, lag under 5 s; 0 sightings from false signatures or unserved announcements; broad-filter relay flagged, no `ok` session; the sessions of the relay that leaves ids out of its NIP-77 set, and of the relay that hides an event from its set and from broad `REQ` answers, `inconsistent`; the slow-reader relay's live sessions end at each pause and row 0 passes for it; no connection or request to the 429 host before 120 s; requests to the rate-limited host under its limit after the first refusal; the relay at 5,000 events/s has at most 3 live sessions ended by the pause limit in any hour, then its live subscription closed for the hour; no sample and no absence for kinds 4 and 1059; the relay that ignores `until` (`IgnoreUntil`) is not class `paged`; the 30-day relay (`DepthLimit`) keeps class `paged` with a depth limit |
| 6 | v0.3 | `id_index` rebuild at 10 × live: live p95 ≤ 5 s |
| 7 | v0.3 | 8 GiB volume: credit 0 within 2 ticks; the guard closes each live subscription, 0 rejected inserts; `prune --before` frees space; resume under 60 s, gaps return as `req` |

<a id="v0.3"></a>
## v0.3 keep

The physical layout is settled at the close and freezes at v1.0. Install, backup, restore and upgrade are proven on a data set of minutes; at size they are [v1.0](#v1.0) rows. Known limit, in the release notes: no automatic deletion (`keep` is v0.4); `status` counts down to the guard, `DiskLow` warns 14 days before, `prune --before` frees space.

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | 65 min run on staging, every relay of the registry ([code.md](spec/code.md#acceptance)) | v0.2 row 4, with relays with sightings at least 90% of the `active` relays of the registry (start value) in place of 180, refusals from the `checks` rows; live oracle on 5 relays for at least 3,540 s; credit settles within 5 min inside 25%; free disk above the history guard; history at least 90% of `bandwidth` while work is left, else the stage named; each fired alert with its `fix` and cause in the Close comment; reported: refusals per family | `v0.3-run.sh` |
| 2 | Scale, one step ([code.md](spec/code.md#load-test)): 5,000 relays, 2,500 live sockets, 1 × live for 20 min | load test row 0; `oom_kill` 0 | `v0.3-scale.sh` |
| 3 | Upgrade and rollback on a data set of minutes: this build installed, 10 min of collect, a backup; the documented upgrade with `upgrade --from <dir>` to this build with one added `online` test migration ([cli.md](spec/cli.md#upgrade)); the documented rollback from the `pre-` backup ([deploy.md](spec/deploy.md#upgrade)) | `doctor` exit 0 and equal `bb.*` counts after the upgrade and after the rollback | `v0.3-upgrade.sh` |
| 4 | Install on a clean host, non-root ([deploy.md](spec/deploy.md#exit-tests)) | `init --yes`, `docker compose up -d --wait`, 1 h of collect: `config check`, `doctor` exit 0; `bigbrotr event <id>` of an oracle id prints it with its presence; `bigbrotr sql` as `reader` returns it from `bb.event` | `v0.3-install.sh` |
| 5 | Backup, verify, restore on an empty host, new engine passwords, of 10 min of collect ([deploy.md](spec/deploy.md#restore)) | `backup verify` exit 0; `doctor` exit 0 (events with no restored sighting removed, counted); `bb.*` counts equal the manifest less that count; collect fetches the gap | `v0.3-restore.sh` |
| 6 | Estimate printed ([config.md](spec/config.md#init-files)) | `init --yes` prints the bytes per event of each kind group over 1% of events, and in total, equal to the header of `config/seeds.txt`; reported: the bytes per event of the row 1 run beside them | `v0.3-estimate.sh` |
| 7 | Header of the shipped seed list and CDN ranges ([census.md](spec/census.md#seeds)) | `config/seeds.txt` and `config/cdn-ranges.txt` dated at most 60 days before the tag (start value); the seed header names the staging instance, a validation pass of at least 6 h (start value), the criteria, the network rate, the relays per event over the whole staging registry and the bytes per kind, and each line carries its cumulative share and mean relays per event; each range names its source. The pass is a build step on staging: it decides only the content of the list | `v0.3-seeds.sh` |
| 8 | Physical layout settled ([data.md](spec/data.md#freeze)) | `schema::tables_match_data_md` and `schema::frozen_ddl_hash` (the physical hash, pinned at this close) pass | `v0.3-settled.sh` |
| 9 | Census on replay relays ([census.md](spec/census.md#exit-tests)); outage drill: no egress for 40 min, collect running | each test passes, `cycle::live_socket_limits` (a relay whose socket delivers while fresh connections fail stays `up` and collected for 30 simulated days), `cycle::refused_never_judges` (the refusal words, `dormant` with `refused-30d`), `dial::both_families`, `cycle::state_log_outcomes` and `cycle::address_counts` included; no health change in the drill | gate |
| 10 | Security exit tests of v0.3 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |
| 11 | Census in the row 1 run ([census.md](spec/census.md#exit-tests)) | no health change from an unknown or refused round; `relay_state_log` equals the state computed again from the `checks` rows; new connections per hour from `checks` at most 12 per relay, 60 per host (start values); connections that write no `checks` row counted from their metric, and the script says so | `v0.3-run.sh` |
| 12 | Load test rows 6 and 7 ([flow.md](spec/flow.md#load-test)) | each row passes its value | `v0.3-loadtest.sh` |
| 13 | Crash drill after `maintain`'s repair of an unclean stop ([code.md](spec/code.md#crash-drill)) | `id_index` has a row for each acknowledged event: 0 locator gaps | `v0.3-crash.sh` |
| 14 | Smallest memory: load test rows 1, 3, 4, 7 at `memory = "6GB"`, `--relays seeds:20`, about 2 h (estimate) ([flow.md](spec/flow.md#load-test)) | each passes; collector memory, last 10 min at most 1.1 × the 10 before (start value); `oom_kill` 0 | `v0.3-smallmem.sh` |
| 15 | Alerts leave the host ([deploy.md](spec/deploy.md#monitoring)) | `notify_url` gets `firing` and `resolved` for a forced `BackupLate`; `heartbeat_url` gets one request each 5 min, none in `fail` or after `docker compose stop`; with neither set nothing leaves | `v0.3-alerts.sh` |
| 16 | Retention keeps bases ([deploy.md](spec/deploy.md#backup)) | `backup_expiry_keeps_bases`, a partition pruned between two backups | gate |
| 17 | Read load ([code.md](spec/code.md#load-test)): the harness feeds the store write chain directly at 300,000 sightings/s and 20,000 events/s (the peak need of a history sync, measured on the engine probe; no sockets and no admission, so the row measures whether reads slow the chain, not how fast collect ingests: that is load test row 2); 128 clients of the `bb.*` lookup views and 32 clients of heavy scans as `reader` | the writer keeps its rate (chain p50 under the 2 s epoch); point reads p99 at most 200 ms, relays of an event at most 500 ms; the heavy scans do not lower the writer rate (start values) | `v0.3-readload.sh` |
| 18 | The `samples` record table ([data.md](spec/data.md#samples), [collect.md](spec/collect.md#spot-checks)) | `samples::one_row_per_asked_id`, `samples::written_with_final_row`, `samples::no_row_without_request`, `samples::restricted_never_written`, `spot::samples_rows_match_outcomes` and `spot::missing_known_counts_all` pass; a backup and restore of row 5 brings the `samples` rows back, count for count | gate |
| 19 | Restartable prune ([data.md](spec/data.md#prune-restart)) | `prune::restart_after_crash` passes: a `prune --before` killed between step 2 and step 3; `doctor` exit 0 with `prune in progress` and the two invariants not counted; a start of maintain finishes it; then the row is `done`, `events_without_sighting` and `sightings_without_event` are 0, and the record equals the same prune without a crash | gate |

<a id="v0.4"></a>
## v0.4 read

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.4 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.4-upgrade.sh` |
| 2 | U2: a database of the v0.3 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.4-upgrade-refuse.sh` |
| 3 | Round trip between two installations ([data.md](spec/data.md#import), [api.md](spec/api.md#reference-analyses)): installation A with 10 min of collect and at least 3 aliases set with `relay alias`; one relay of A is a replay relay ([code.md](spec/code.md#replay)) that serves events which the script makes and signs at the run with keys made for it, of kinds that A keeps `full`: some with the string `nsec1` in the content, some with it in a tag, the kind 0 profile of each such key, and kind 3 lists of other made keys that tag them, so the set `S` of the analyses holds every such key and is never empty; collect of A stops before the export, so the export holds every row of A; installation B with no record rows and a registry that holds some addresses of A, one of them in another state that is not an alias decision, so A and B have the same canonical relays; `export` of A, then `import export` into B | each of the reference analyses A01 to A08 returns the same rows on A and on B (A06 in its ClickHouse form; `T` the cut of the export), and `S` holds every made key with `nsec1`; every address of A's relays file is one relay of B with its own id (no address merged into another); an address new to B takes the state and the alias decision of the folder (`alias_method = import`); an address that B held keeps its row and state, and the import report lists the conflict | `v0.4-roundtrip.sh` |
| 4 | Export round trip ([api.md](spec/api.md#export), [deploy.md](spec/deploy.md#exit-tests)): `export` of a cut of 10 min of collect, then `import export` into an empty installation | DuckDB reads the schema and counts of the manifest; the same rows and `bb.*` counts after the import, `sig` equal on every event row; two exports of the same cut have equal file lists and checksums | `v0.4-export.sh` |
| 5 | Relay map undo ([data.md](spec/data.md#canonical)) | `relay_map_undo`: after `relay alias <url> --none` and the rebuild, relay statistics equal those before; no `sightings` row changed | gate |
| 6 | Arrival walk ([api.md](spec/api.md#arrival)) | `arrival_walk_survives_locator_skip`: a client polling `order=arrival` across a forced locator skip gets every id once | gate |
| 7 | Coverage and statistics ([statistics.md](spec/statistics.md#coverage), [code.md](spec/code.md#integration)) | `coverage_tables_equal_sessions`, reasons included; `count_is_exact_after_replay`, `stats_as_of_after_rebuild`: each table of the first statistics set equals its direct query | gate |
| 8 | Census of v0.4 ([census.md](spec/census.md#exit-tests)) | `cycle::operator_alias` passes | gate |
| 9 | Crash drill with the statistics ([code.md](spec/code.md#crash-drill)), 20 cycles at 10 × live | 20 of 20; after maintain's repair `author_kind` and `current` equal a rebuild, `by_arrival` has a row for each acknowledged event; invariants 0 | `v0.4-crash.sh` |
| 10 | Security exit tests of v0.4 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |
| 11 | Keep ([config.md](spec/config.md#keep)), on a small data set of 6 `created_at` months | `keep_removes_whole_months`: with `keep = "4 months"` two rounds remove the 2 oldest whole months, one per round, and a third round removes none; with a size below all ClickHouse data of the installation (record, locators, statistics, from `system.parts`) and above that data without the oldest month, one round removes the oldest month and the next removes none; after each case the record holds exactly the expected months; every statistics table keeps its rows; presence answers `unknown` with the reason `removed` for the removed months | gate |
| 12 | Tests of the claims of v0.4 ([statistics.md](spec/statistics.md#claim-tests)) | `write_relay_span_equals_versions`, `authors_exclude_gift_wrap_keys`, `seen_only_here_equals_direct`, `overlap_groups_two_way`, `replication_month_equals_direct`, `outbox_share_direct`, `deletion_targets_same_author`: each table equals its direct query on a fixture with its confounding case | gate |

<a id="v0.5"></a>
## v0.5 observatory

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.5 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.5-upgrade.sh` |
| 2 | U2: a database of the v0.4 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.5-upgrade-refuse.sh` |
| 3 | Audit and removals on replay relays ([collect.md](spec/collect.md#audit)) | the audit gate tests pass, `audit::walk_gone_rows` included; `removal_table_equals_audit_rows`; the tests of the claims of v0.5 ([statistics.md](spec/statistics.md#claim-tests)): `removal_causes_equal_direct`, `relay_lag_declared_only`, `delay_first_late_classes`, `replication_month_equals_direct` with `held_at_last_audit` | gate |
| 4 | Census of v0.5 on replay relays ([census.md](spec/census.md#exit-tests)) | the census checks, `probe::read_back_authenticated`, `alias::volatile_nip11`, `nip66::r_auth_write_only`, `nip66::r_writes_kind_refusal`, `nip66::cdn_no_location` and `nip66::rtt_median_vantage` pass; the outage drill publishes nothing | gate |
| 5 | Census on real relays, on staging, at most about 2 h (estimate) ([census.md](spec/census.md#exit-tests)) | 5,000 candidates validated; the alias test on real relays that the census finds, the hosts with many URLs and the catch-all hosts, and on the hosts with real paths (haven, `hypertuna.com`, `lang.relays.land`), writes a verdict to `alias_tests` for every URL it tests; a changed alias decision changes the relay statistics after the rebuild and no `sightings` row; 5 Tor relays measured | `v0.5-census.sh` |
| 6 | NIP-66 events ([nip66.md](spec/nip66.md#readers)) | every published 30166 and 10166 event passes the reader checks of nip66.md | gate |
| 7 | Security exit tests of v0.5 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |
| 8 | Own events, pushed ([nip66.md](spec/nip66.md#own-events)) | on replay relays: `own_events::one_per_address` (a newer 30166 of a relay replaces the stored one and drops its undelivered sends), `own_events::retry_same_bytes`, `own_events::send_gives_up_event_stays` (a NIP-66 send gives up after 28,800 s and the event stays in `own_events`), `own_events::expired_removed`; the write probe writes no row of `own_events` | gate |
| 9 | The census tables, `transitions` and `retention` settled ([data.md](spec/data.md#freeze)) | `schema::tables_match_data_md` passes with these tables; `schema::frozen_ddl_hash` passes with their hash, pinned at this close | `v0.5-settled.sh` |

<a id="v0.6"></a>
## v0.6 surfaces

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.6 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.6-upgrade.sh` |
| 2 | U2: a database of the v0.5 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.6-upgrade-refuse.sh` |
| 3 | API equals CLI ([api.md](spec/api.md#documents)) | `cli_equals_http`: every CLI read command and the HTTP request for the same resource return the same document | gate |
| 4 | Anonymous limits ([api.md](spec/api.md#sql-limits)) | `public_budget_enforced_by_engine`: an anonymous read over 20 M rows is refused with the estimate skipped; `public_reads_scan_views`: `bb.event` runs as `reader_public` | gate |
| 5 | Public load ([code.md](spec/code.md#load-test)): `public` mode, anonymous reads from 1,000 client addresses at the per-address limits plus 10,000 addresses of one IPv6 /48, writer at 10 × live; one token request per second, `bigbrotr event` and `bigbrotr sql` from the operator | live p95 at most 5 s; 0 read pauses; every over-budget anonymous request refused with 422, 429 or 503, none slower than its budget; the operator's requests keep the point-read p99 of v0.3 row 17 (200 ms) and get no `503 busy` (start values) | `v0.6-publicload.sh` |
| 6 | Read load through `serve` ([code.md](spec/code.md#load-test)) | v0.3 row 17 with the point reads through `serve` | `v0.6-readload.sh` |
| 7 | Going public behind the proxy ([deploy.md](spec/deploy.md#public), [security.md](spec/security.md#public-mode)), with the internal CA of Caddy | the steps of the section: `/` gives 200 and `/v1/status` gives 401 to an anonymous client; `xff_ignored_from_edge_gateway` passes | `v0.6-public.sh` |
| 8 | Documentation and pages ([web.md](spec/web.md#demo)) | every documentation example against a real instance validates against its schema ([api.md](spec/api.md)); the demo snapshot of `bigbrotr serve snapshot` has 0 errors in the Nu HTML Checker and 0 WCAG 2.2 A and AA violations in `axe-core` ([web.md](spec/web.md#demo)); the arm64 images start | `v0.6-docs.sh` |
| 9 | Security exit tests of v0.6 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |
| 10 | States matrix ([web.md](spec/web.md#states)) | `web_states_matrix`: every page of v0.6 on every installation shape of `crates/serve/src/web/shapes.toml` (default; provenance off; provenance off then on; every kind `lean`; every kind `meta`; one kind `skip`; monitor only; a relay list of 3 relays; census off; empty; imported) prints the words of its case, and the API document and the CLI text of the same block use the same words; every page and every `/v1` resource answers HTTP 200 or its documented error, never a server error; no unknown reads as 0 | gate |

<a id="v0.7"></a>
## v0.7 stable

The `--json` documents, `/v1`, the views and the configuration format are settled at the close; they freeze at v1.0.

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.7 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.7-upgrade.sh` |
| 2 | U2: a database of the v0.6 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.7-upgrade-refuse.sh` |
| 3 | Settled formats ([code.md](spec/code.md#migrations)) | the schema diff of `/v1`, the `--json` documents, the views and the configuration against the settled forms; `schemas::frozen_documents_are_additive` passes | gate |
| 4 | Independent review of the critical mechanisms: reviewer mode `record` for `walk`, `nip77`, `permits`, `alias`, `views`, `day-job`, `delete`, `parsers`, `dial-guard`, `access`, `escaping`, `keys`, `release` ([code.md](spec/code.md#critical)) | per mechanism a comment `Record review: <mechanism>: no must-fix` with its `Head:` and `Paths:`, by a reviewer who did not build it, on the Close issue of the stage that completed the mechanism (v0.1 to v0.7) and accepted by the rule of [Early proofs](#early-proofs): no file of its `Paths:` changed between its `Head:` and the tag; else the review runs again ([code.md](spec/code.md#review-rule)) | `v0.7-review.sh` |
| 5 | Security exit tests of v0.7 ([security.md](spec/security.md#exit-tests)) | SBOM and build attestation verified on every artefact of the release; every row of the threat model has its test; each passes in `tools/gate full` | gate |

<a id="v0.8"></a>
## v0.8 analytics

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.8 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.8-upgrade.sh` |
| 2 | U2: a database of the v0.7 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.8-upgrade-refuse.sh` |
| 3 | Analytics tables ([statistics.md](spec/statistics.md#v08)) | each table of v0.8 equals its direct query on a fixture that holds its confounding cases: `arrival_spread_equals_direct`, `id_checks_equals_direct`, `id_checks_rates_never_pooled`, `deletion_compliance_equals_direct`, `no_holder_left_equals_direct`, `selective_absence_equals_direct` ([code.md](spec/code.md#confounding-cases)) | gate |
| 4 | The check of deleted targets ([collect.md](spec/collect.md#spot-checks)) | `spot::deleted_target_after_request` | gate |
| 5 | Names ([statistics.md](spec/statistics.md#v08)) | `stats_words_v08`: no v0.8 document, CLI text or page prints "propagation", "censorship", "evidence", "lost from Nostr" or "availability" for a number of these tables | gate |
| 6 | States matrix, v0.8 ([web.md](spec/web.md#states)) | v0.6 row 10 with the v0.8 pages and relay blocks | gate |

<a id="v0.9"></a>
## v0.9 protocols

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.9 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.9-upgrade.sh` |
| 2 | U2: a database of the v0.8 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.9-upgrade-refuse.sh` |
| 3 | Archive relay ([api.md](spec/api.md#archive-relay)) | the relay returns the events HTTP returns on the 1,000 filters of `crates/serve/tests/data/filters-1000.jsonl`; strfry syncs from the archive relay with NIP-77 | `v0.9-relay.sh` |
| 4 | Security exit tests of v0.9 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |
| 5 | NIP-77 server memory ([api.md](spec/api.md#archive-relay)) | the memory of one session at 1,000,000 records and of 16 at once is measured and written in the close; 16 sessions fit the serve share of the smallest memory, or the cap is lowered until they do | `v0.9-neg-memory.sh` |
| 6 | Search analyzer ([api.md](spec/api.md#search)) | `search::analyzer_v1_vectors`: NFKC, lower case and the split give the committed tokens for the vector file, index and query side alike | gate |
| 7 | Own events, served ([api.md](spec/api.md#archive-relay)) | `own_events::served_equals_pushed`: a `REQ` by the identity key returns the newest 30166 of each relay and the 10166, byte-equal to the events pushed to the replay relays; a `REQ` that matches stored network events and own events returns both, merged; no own event is a row of `events` or `sightings`; with `[census.publish] enabled = false` no own event is served | gate |

<a id="v0.10"></a>
## v0.10 graph

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | U1: the migrations of v0.10 on an empty database ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.10-upgrade.sh` |
| 2 | U2: a database of the v0.9 tag refused ([Upgrades](#upgrades)) | as [Upgrades](#upgrades) | `v0.10-upgrade-refuse.sh` |
| 3 | The graph and the rank ([statistics.md](spec/statistics.md#rank)) | `follow_span_equals_direct` (the graph at four cuts equals a direct query; no cut equals `follows`); `rank_equals_reference` (each score within 10⁻¹² of the reference); `rank_at_past_cut` (a run at an earlier `as_of`, after more days were stored, gives the scores of the run made on that day); `rank::threads_same_bytes`; `rank_no_output_without_convergence`; `rank_over_bound_does_not_run`; one run on the test corpus graph through `gates/corpus/` within 2 min (start value), with the 10 seeds of the fixture `tests/acceptance/data/rank-seeds.tsv` ([statistics.md](spec/statistics.md#rank-seeds)) | gate |
| 4 | Rank from another key ([statistics.md](spec/statistics.md#rank)) | `rank::walk_vectors`; `rank::walks_threads_same_counts` (1, 2 and 8 threads give equal counts, so two answers are equal); on the test corpus graph the answer from the source of the fixture `tests/acceptance/data/rank-seeds.tsv` ([statistics.md](spec/statistics.md#rank-seeds)) overlaps the exact top 1,000 by at least 97%, and the scaled rank of each of those keys is within 2 of the exact one (start values; measured 98.8% and 1) | gate |
| 5 | NIP-85 ([nip85.md](spec/nip85.md#tests)) | `nip85::derivation_vectors`, `nip85::event_vector`, `nip85::changed_only` (two runs of a fixture: only changed assertions are signed, the others keep their bytes), `nip85::leave_floor_deletes`, `nip85::served_equals_pushed` (a `REQ` by `#d` and by author twice returns the stored events, valid and byte-equal to the pushed ones), `nip85::floor_set_complete`, `nip85::no_event_below_floor`, `nip85::off_signs_nothing`, `nip85::key_separation`, `nip85::seed_change_new_key` | gate |
| 6 | Facts and zaps ([statistics.md](spec/statistics.md#v010)) | `author_counts_equals_direct`, `relay_reach_equals_direct`, `zap_amount_vectors` (every vector of the table in ClickHouse, with its class), `zap_month_equals_direct` (with a self-zap, a receipt signed by the receiver and an implausible invoice) | gate |
| 7 | States matrix, v0.10 ([web.md](spec/web.md#states)) | v0.6 row 10 with the v0.10 pages, plus the shapes "no seeds", "seeds set", "graph over the memory bound", "NIP-85 off", "NIP-85 served only" and "NIP-85 pushed" | gate |
| 8 | NIP-85 daily change on staging ([nip85.md](spec/nip85.md#signing)) | reported, no pass value: the signed assertions, deletions and bytes of 3 runs in a row on staging, written in the close and in nip85.md | `v0.10-nip85-change.sh` |
| 9 | Security exit tests of v0.10 ([security.md](spec/security.md#exit-tests)) | each passes in `tools/gate full` | gate |

<a id="v1.0"></a>
## v1.0 validate

The last stage: every long proof, on the code of the tag; a proof that ran before v1.0 counts by the rule of [Early proofs](#early-proofs). At the tag the logical model and the physical layout freeze, and from v1.0 upgrades are supported from the release before. An error found here is fixed here; a fix in the record path starts again the runs it touches. The owner's steps of v1.0 (the run on the target disks, the domain, the production install) are in `ROADMAP.md`.

| # | Check | Pass value | Script |
|---|---|---|---|
| 1 | 72 h run on staging: 200 relays, at least 5 families, 5 NIP-77 relays (strfry and one other) ([code.md](spec/code.md#acceptance)) | since `RUN_START`: span at least 259,200 s, relays with sightings at least 180 (start value); invariants 0; copies resolved in RAM at least 99%, repeated bodies at most 1%; `oom_kill` 0 for collect and ClickHouse; collector memory, last hour at most 1.1 × hour 3 (start value); one sampled hour of live oracle as v0.1 row 2; no `InsertRejected`; each `HistoryCreditZero` with its `status --why credit` text, its cause in the Close comment; refusal: relays with refusals in over 10% of their connection attempts on a day at most 5% of the run's relays (start value), per family, from the `checks` rows; reported: `refused` and `inconsistent` shares and broad-filter flags per family, `sessions` bytes per day | `v1.0-run72h.sh` |
| 2 | 7-day run on staging, every relay of the registry ([code.md](spec/code.md#acceptance)) | row 1, with relays with sightings at least 90% of the `active` relays of the registry (start value) in place of 180; live oracle on 5 relays for the last 24 h; collector memory day 7 at most 1.1 × day 2; credit settles within 5 min inside 25%; free disk above the history guard; history at least 90% of `bandwidth` while work is left, else the stage named; each fired alert with its `fix` and cause in the Close comment | `v1.0-run7d.sh` |
| 3 | Census in the 7-day run, every check of the census on at least 1,500 relays ([census.md](spec/census.md#exit-tests)) | no health change from an unknown or refused round; `relay_state_log` equals the state computed again from the `checks` rows; new connections per hour from `checks` at most 12 per relay, 60 per host (start values); connections that write no `checks` row counted from their metric, and the script says so | `v1.0-run7d.sh` |
| 4 | Estimate check ([data.md](spec/data.md#kind-groups)) | 7-day run: bytes per event of each kind group over 1% of events, and in total, within ±30% of `init` (start value) | `v1.0-estimate.sh` |
| 5 | Scale test ([code.md](spec/code.md#load-test)): 5,000 relays, 2,500 live sockets, 1 × live | load test rows 0 and 1; collector memory, last 10 minutes at most 1.1 × the first; `oom_kill` 0 | `v1.0-scale.sh` |
| 6 | Full density: one month at 10 G sightings written and read; one `OPTIMIZE FINAL` of a full-density `events` partition; lookups at 1, 10, 30 and 100 parts; the month through `export` and `import` in several orders; `SELECT kind, count() … GROUP BY kind` on `bb.event` and `bb.sighting` as `reader`; the day pass with a simulated audit day | chain under 50% of the epoch at 1 × live; the compaction of the month fits in free disk; the reads of [api.md](spec/api.md#read-paths) within 2 × the test corpus values; equal rows after each import order; each scan within the reader's 4 GB; reported: the time of the day pass and of the month's rebuild (start values) | `v1.0-density.sh` |
| 7 | Multi-month: 6 full months, then one history sync into all 6 ([code.md](spec/code.md#load-test)) | backlog cleared within 48 h; peak disk need at most 1.2 × the largest partition; `bb.*` reads within 2 × the test corpus values; chain under 50% of the epoch (start values) | `v1.0-multimonth.sh` |
| 8 | Owner's run on the target disks: 2 mirrored SATA SSDs, the named disk class (R-25; [flow.md](spec/flow.md#load-test)). This row is the one statement of its scope: load test rows 1 to 4; the disk stall test of the engine probe; event by id cold; the crash drill of 20 cycles; one `OPTIMIZE FINAL` of a full partition; a restore of the backup of the row 9 record. The disk probe scripts are files of `tests/acceptance/`, written by the issue of this row | rows 1 to 4 pass; event by id p95 cold at most 200 ms; the crash drill passes; reported, into the release notes: the stall, merge and restore times, from which the restore time objective is written ([deploy.md](spec/deploy.md#exit-tests)) | `v1.0-disks.sh` |
| 9 | Restore drill at size: backup, verify, restore of the 7-day record on an empty host, new engine passwords ([deploy.md](spec/deploy.md#restore)) | `backup verify` exit 0; `doctor` exit 0 (events with no restored sighting removed, counted); `bb.*` counts equal the manifest less that count; collect fetches the gap | `v1.0-restore.sh` |
| 10 | Seed list validated over days ([census.md](spec/census.md#seeds)) | `config/seeds.txt` of the tag is written by the first refresh of `gates/seeds/` with the 30-day window; each seed met the criteria over that window and over the 7 days of row 2; `config/seeds.txt` and `config/cdn-ranges.txt` dated at most 60 days before the tag (start value); each range names its source | `v1.0-seeds.sh` |
| 11 | Upgrade and rollback with data kept, from the v0.10 tag ([deploy.md](spec/deploy.md#upgrade)) | install the v0.10 tag, 24 h of collect, a backup; the documented upgrade to the candidate build, its image pinned by digest, with `upgrade --from` the files of its push run ([cli.md](spec/cli.md#upgrade)): `doctor` exit 0, equal `bb.*` counts; the documented rollback from the `pre-` backup: the same; then the upgrade again: the same | `v1.0-upgrade.sh` |
| 12 | Upgrade during a backup, at size ([deploy.md](spec/deploy.md#upgrade)) | the upgrade of row 11 while `backup run` copies a base of its record: the migrations apply in one `docker compose up -d`, collect resumes within 5 min (start value), the next backup and `backup verify` exit 0; a `migrate` that gives up fails the row | `v1.0-upgrade-busy.sh` |
| 13 | Independent review of the record path: reviewer mode `record` for `chain`, `verification`, `dedupe`, `url-identity`, `backup`, `restore` ([code.md](spec/code.md#critical)) | per mechanism a comment `Record review: <mechanism>: no must-fix` with its `Head:` and `Paths:`, on the Close issue of the stage that completed it or of v1.0, and accepted by the rule of [Early proofs](#early-proofs): no file of its `Paths:` changed between its `Head:` and the tag; else the review runs again ([code.md](spec/code.md#review-rule)) | `v1.0-review.sh` |
| 14 | Security review of the whole ([security.md](spec/security.md#exit-tests)) | every row of the threat model with its test passing; the security exit tests of every stage pass in `tools/gate full` on the v1.0 build; no open fuzz crash; no open advisory | gate |
| 15 | Audit round ([collect.md](spec/collect.md#audit), [statistics.md](spec/statistics.md#relay-removal-month)) | a full audit round over all NIP-77 relays ends in less than 7 days; over the window it is given, here the days of the 7-day run of row 2 (one month in normal operation, [collect.md](spec/collect.md#audit)), less than 1% of the ids of an outside reference list (the v0l JSONL dumps of those days) is missing from the record (start value); the `gone` rows and retention facts per sighting are measured and written; reported: the size and the day-step time of `relay_removal_month` | `v1.0-audit.sh` |
| 16 | Freeze ([data.md](spec/data.md#freeze)) | `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pass on the tag with the logical, physical and census hashes pinned at the v0.2, v0.3 and v0.5 closes or by a later plan PR; rows 1 to 8 ran on that DDL | `v1.0-freeze.sh` |
| 17 | Smallest memory over 72 h: a run on staging at `memory = "6GB"`, `--relays seeds:20` ([flow.md](spec/flow.md#load-test)) | `oom_kill` 0; collector memory, last hour at most 1.1 × hour 3 (start value); invariants 0; no `InsertRejected` | `v1.0-smallmem.sh` |
| 18 | Import at size: the export folder of the size data set, at least 1 G events (start value): the staging record after row 2, topped up by the event generator ([flow.md](spec/flow.md#size-data-set)), imported with `import export` into an empty installation ([data.md](spec/data.md#import), [api.md](spec/api.md#reference-analyses)) | the reference analyses A01 to A08 give in ClickHouse the numbers that DuckDB gives on the export folder with its `views.sql`; the counts equal the manifest; reported: the events of each part of the data set, the size of the set `S` of A05, the import time and the peak disk | `v1.0-import.sh` |
