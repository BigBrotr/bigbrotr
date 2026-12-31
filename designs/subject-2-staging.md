# Subject 2, third part: the record of staging moves over

A script that is used twice and thrown away: once for one month, right after the gate, into `next-live`; once for all, at the end. It stands in `tools/move/`, not in the product. The lead runs it; nobody else touches staging. Two readers.

## 1. What a person has when it is done

The new product knows all that the old one collected: each event, each relay that gave it and when, each relay with its number, what was checked and what was removed. It claims only what was truly read. No relay is asked again for what is known.

## 2. Promises

1. Every event and every sighting of the old record is in the new one, or is named here with its reason.
2. First times and arrival days stay.
3. A relay keeps its number.
4. A claim goes over only when it is true by the rule of #3127.
5. The old installation is only read. It stays, stopped, until the new one has run for a week.

## 3. The way

**Both engines beside each other** on `/data` (5.4 TB free). The new ClickHouse reads the old one with `remote(<named collection>)`: a user of the old one that can only SELECT, the access in a configuration file, never in a statement. Nothing is attached: columns and keys change.

**One month** (`next-live`, the old one runs on):
1. Choose the heaviest closed month (374 M events or the most there is).
2. Set its limits: `max_threads = 4`, workload `jobs` on both sides, one statement at a time. Stop at once when live of staging is over its usual p95 for 5 minutes.
3. Take a number, writer `copy`. For one second range after the other (about 5 M rows each, cut at whole seconds): `events`, sync, `sightings` and `transitions`, sync. A range that is cut is done again: equal rows merge.
4. The four locators from the new `events`.
5. Registry and small tables whole, then the claims (below) for this month.
6. `line.last` at least the largest old number. Delete the number. The month goes into `recount`.
7. Compare (section 6).

**All** (the end): the roles of the old one stop, its engines stay up. Registry and PostgreSQL first, then months from the newest to the oldest, then the rest. Collect of the new one starts when the last three months are in, and asks the gap since the stop. History starts when all months are in; until then `since` stands at the last month that is there. So no relay is asked for a month that is on its way.

*How long* (computed, not measured): 460 M events and about 4.4 billion sightings; the writer took 300,000 events a second alone, a sighting is far cheaper; with four locators and the disk shared, one to two days. The first month gives the true number.

## 4. Which claims are true

The old build made claims by weaker rules until #3127 ran. So the move comes after #3127 has run on staging for at least 8 days: its weekly probe then has looked at each relay.

| Old session | In the new table |
|---|---|
| began after the build with #3127 | as it is |
| of a relay that leaves events out of its answers (`relay_status.leaves_out_at`), or whose set or page was once seen cut | the row, with nothing claimed |
| of a relay that never gave an event | the row, with nothing claimed |
| `live` of a relay that is not known to answer a question without ids | the row, with nothing claimed |
| `req` or `neg` that found nothing, of any other relay | claimed only when a later session of the same relay read a part of the same time and found nothing new there; else nothing |
| `open`, `violation`, `inconsistent`, all `refused_…` | the row, with nothing claimed (as before) |
| any other | as it is |

The script counts for each line: rows, seconds claimed before and after. Over a fifth of the claimed relay months lost: stop, and the lead looks. What is not claimed is asked again as an ordinary window.

**Columns:** `asked_from`, `asked_to` from the notes `since`, `until` (`until + 1`, as the old one had both ends inside). `purpose` from the notes: `live`; `sync` and `targets_to` -> `sync`; `lost` -> `lost`; `present`; `audit`; `revisit`; a live REQ that filled a gap -> `recovery`; else `history`. `kinds`: a row of `kind_lists` made from `kept` or `skipped`. `short`: the second of `saturated`. `listed_not_served` = `missing`. `number` = the last old number of the insert day. A note that the script does not know stops it.

## 5. Every table

### ClickHouse, the record

| Old table | Verdict | How, or why not |
|---|---|---|
| `events` | copied | without `lowered`, `search_text`. Level `meta`: becomes `lean` (none is expected; the count is printed) |
| `sightings` | copied | as it is |
| `sessions` | copied | section 4 |
| `transitions`, `retention` | copied | as they are; only from sessions after #3127 or of relays without a mark. The others are proofs from a cut set |
| `samples` | copied | claims `announced` and `elsewhere` have no reader: left out |
| `relays`, `hosts` | copied | same numbers |
| `relay_canon` | copied | only the newest version, as `relay_map` |
| `config_log`, `kind_lists`, `headline_log` | copied | `provenance` goes |
| `imports` | copied | the ids stay in `sightings.src` |
| `docs`, `certs`, `ip_info`, `alias_tests` | copied | equal rows once |
| `rounds` | copied | `from, to, trusted, why, …` from `started, finished, status, canary` |
| `checks` | copied | all types, also `write`, `stored`, `retained`: the write test comes later (5.28) and its history stays |
| `relay_state_log` | copied | with `copied` set in PostgreSQL |
| `rank_runs`, `rank` | copied | the newest run and one for each month |
| `rank_edges` | left out | made by the next ranking |
| `kinds` | made by the schema | |
| `prune_log`, `prune_keys`, `prune_kept`, `prune_stats` | left out | no removal ever ran on staging; the script stops if a row is there |
| `derived_state` | left out | `counted` takes its place |
| `id_index`, `tags`, `by_time`, `by_author` | filled again | from the new `events` |
| `by_arrival` | copied | the last 35 days, `epoch` is `n` |
| `collect_span`, `session_span`, `check_day`, `relay_latest`, `relay_health_day` | counted again | by the views at insert, or subject 5 |
| `deletion_log` | copied | its daily numbers become rows of `headline_log`: a rebuild cannot make them again |

### ClickHouse, the counts

**None is copied.** Rows count by a new rule (`fill`, `counted`), and a copied number could not be checked against its source.

| Old tables | New |
|---|---|
| `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `author_kind`, `author_day`, `active_authors`, `current`, `deletion`, `author_relay`, `overlap`, `id_checks`, `facet_month`, `cited_day`, `author_volume_month`, `author_cohort`, `holder_month`, `restricted_served`, `relay_census_day`, `coverage_month`, `author_counts`, `zap_month`, `zap_signer_month`, `write_relay_span` | counted again under the same name (columns of subject 5) |
| `facet_day` | in `facet_month` |
| `delay_first`, `relay_lag`, `arrival_spread`, `relay_first` | in `arrival` |
| `list_versions`, `list_span` | in `follow` |
| `deletion_compliance` | in `obeyed_month` |
| `relay_removal_month`, `no_holder_left`, `selective_absence`, `selective_absence_author` | left out: they never held a checked case. The questions come later in a new form (4.36), from the audit rows, which are copied |
| `relay_reach` | in `relay_state_day` |
| `seen_only_here`, `replication_month`, `seen_day`, `holder_groups`, `relay_span`, `coverage_span`, `relay_declared`, `relay_list_stats`, `author_dist` | the question is answered by another table, or left (subject 5) |
| `day_bodies`, `day_faults`, `day_pairs`, `day_events`, `day_new`, `day_tags`, `month_bodies`, `month_events`, `author_month_work`, `absence_pairs`, `zap_invoice`, `rank_seeds`, `rank_targets`, `rank_follows`, `rank_nodes`, `rank_scores` | left out: working tables |

### PostgreSQL

| Old table | Verdict | How, or why not |
|---|---|---|
| `host`, `relay` | copied | numbers, states, aliases. `discovered_from` left out |
| sequences of sessions, imports, rankings | copied | the last value |
| `installation` | left out | the new one has its own number |
| `cursor` | copied | `pos` only |
| `batch`, `seen` | copied | summed into `written`: one row for a day and writer; `bulk` is `history` |
| `candidate` | copied | those that wait; tries as they are |
| `relay_status` | copied in part | what probes learned (class, page size, piece, filter, `leaves_out_at`) into the columns of subject 3; counts and times of the day begin again |
| `endpoint` | left out | the new test of copies has other columns; a copy keeps its state in `relay` and is tested in its turn |
| `relay_state_log` | copied | marked `copied` |
| `own_events`, `own_event_send` | copied | the network holds them; a later delete needs their ids |
| `status_hour` | copied | charts go on |
| `job` | left out | the old one must have no open import, removal or export: checked before the stop |
| `open_epoch`, `open_body`, `epoch_journal`, `live_journal` | left out | must be empty after a clean stop and one last start repair; the script stops if not |
| `collect_fence`, `collect_stop`, `chain_token`, `migration_announce`, `alias_journal`, `repeats`, `refetch`, `richer_rows`, `invariant_day`, `part_snapshot`, `backup_proof`, `candidate_day`, `path_pace`, `derived`, `schema_migrations` | left out | their mechanism is gone |
| `governor`, `role_status`, `role_start`, `statement_wait`, `alert_state` | left out | state of now |

A script reads the table names of both old engines and stops when one is not in these lists.

## 6. The proof

**For each month:** number of events and of (event, relay) with `uniqExact`, sum of `cityHash64` over key and level of `events FINAL`, and over the key and first time of `sightings FINAL`, are equal on both sides, less what section 5 leaves out. 1,000 ids by lot: every field equal.

**Ten questions, answered by the old and the new program for the copied month:**
1. events by day and kind; 2. ten events by id, one of them hidden, one unknown; 3. the relays of 100 events with first times; 4. the newest 500 of a person; 5. one hashtag over a week; 6. events that cite one event; 7. newest profile, follow list and relay list of 20 persons; 8. events of one relay over a day, and how many it alone has; 9. presence of 100 events at 5 relays, with the word and its day; 10. what was read of 10 relays in this month.
Each difference is a repair, or one line that says why the new answer is right.

**No relay is asked:** after a day of `next-live`, `sessions` holds no history session that asks a claimed part of that month (`asked_from`, `asked_to`), but those of section 4 and the audits.

**When it fails:** the new database is dropped and made again. Nothing of the old one was touched.
