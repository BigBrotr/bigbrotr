# Census: relays, discovery and measurement

The census finds relays, decides what a relay is, measures each relay and each host, and keeps every result. It runs as the `census` role of the one binary (`bigbrotr census`, crate `census`). It never writes events to the record. It writes the relay registry and its candidates to PostgreSQL, and measurements to ClickHouse. It is the only role that judges relays: it alone writes `state` and `health`, from one kind of evidence ([life cycle](#life-cycle)). The `collect` role reads the registry and connects only to `active` relays; it never writes relay state. Publication of measurements as NIP-66 events is optional and is specified in [nip66.md](nip66.md). The keys of an installation and what a relay operator sees of it are in [keys](#keys) and [identity](#identity).

Numbers marked (measured) come from the test corpus (2026-03-15 to 2026-06-15, [README.md#vocabulary](README.md#vocabulary)) unless the line names another source.

<a id="overview"></a>
## Overview

The census arrives in two steps. v0.3 ships the minimal loop that every installation needs to keep data honestly: which relays exist, which are reachable from this installation, and when a relay stops answering it. v0.5 ships the full census.

| Part | Release |
|---|---|
| URL rules v1 and the dial guard. Relay identity (URL rules v1) is settled with the logical model at the tag `0.1.0`; frozen at v1.0 | v0.1 |
| The minimal census loop: the registry, the seed list, `relay add` / `block` / `unblock`, validation steps 1 to 3, the `open` + `read` check on a fresh connection every 30 min, collect's connection rows in `checks`, the canary, health and the life cycle with one evidence and one executor, the dormant re-check, the `refused` class, the `User-Agent` and the operators page; the canonical mapping (the identity map until aliases exist) | v0.3 |
| The alias states that `import` brings from another installation, as aliases of the canonical mapping ([data.md#import](data.md#import)); `relay alias`, the user's alias decision | v0.4 |
| The full census: discovery from the record and from other monitors, validation step 4 (the alias test) and the re-test per endpoint, the checks `nip11`, `http`, `dns`, `ssl`, `net`, `geo`, the write probe, NIP-66 publication, Tor, the probe key and the use of the identity key, the keys `contact` and `nip05` of the `[identity]` table, the monitor-only installation | v0.5 |
| I2P and Lokinet | later row (trigger: a relay population on these networks, see [networks](#networks)) |

```mermaid
flowchart LR
  S[sources] --> N[URL rules v1]
  N --> C[candidate table]
  C --> V[validation]
  V -->|catch-all host| A[alias test]
  A -->|alias| AL[relay: alias]
  A -->|separate| R[relay: active]
  V -->|routes by path| R
  R --> K[checks]
  K --> CH[(ClickHouse: checks, docs, certs, ip_info)]
  K --> P[nip66 publisher, optional]
  R --> COL[collect connects]
  COL -->|connection rows in checks, collect-v1| K
```

The registry decides who is contacted. A mention in an event is never a permission to connect: each URL goes through the URL rules, the candidate queue and validation.

Why the census exists in this form: in the test corpus, 19,286 relay URLs are 1,969 host names (measured), and most URLs are copies of one relay under many paths. Without the alias rule a product syncs one relay many times and counts it as many relays.

Release: v0.3 (minimal loop), v0.5 (full census).

<a id="sources"></a>
## Where URLs come from

| Source | `source` value | What it reads | Level the kind needs | When |
|---|---|---|---|---|
| NIP-65 | `event` | `r` tags of kind 10002 | `full` or `lean` | once an hour, what arrived since the last pass |
| Old contacts | `event` | the JSON relay map in the content of kind 3 | `full` | same |
| Other monitors | `nip66` | `d` tags of kind 30166 from any author | `full` or `lean` | same |
| Links in events | `event` | each tag value of every kind but 10002 and 30166 that is a valid `ws://` or `wss://` URL (covers NIP-51 lists and `e`/`p`/`a` relay hints) | `full` or `lean` | once per insert day, when it closes |
| Seed | `seed` | `config/seeds.txt`, shipped in the binary ([seed list](#seeds)) | none | first start and each upgrade |
| User | `operator` | `bigbrotr relay add URL` or `--file` | none | by hand |
| External directory | `directory:<name>` | an HTTP API that returns URLs | none | off by default; daily when configured |

Rules:

- **By arrival, never by `created_at`.** An old event imported today is read today. The lists (kinds 10002 and 3) and the monitors are read by epoch number: a pass takes the rows of `by_arrival` ([data.md#locators](data.md#locators)) after its position, up to the last epoch below every open one ([flow.md#epoch-number](flow.md#epoch-number)), and reads their tags and content in `events`. So it reads each event once, one of an import that ends late too, and with nothing new it reads and writes nothing (test `each_arrival_is_read_once`). Every writer takes its numbers from one sequence, so one position is enough. One read of `by_arrival` counts what arrived for the three kinds together, and a kind that got nothing is not looked for (test `one_count_for_every_source`). No key of `events` holds the epoch: to find the new rows, a pass also reads `created_at` and `id` of the rows of these kinds that came on the insert days of those epochs. Some bodies have an older day: a richer body keeps the first insert day of its id ([data.md#events](data.md#events)), and an epoch that a crash cut has no `batch` row when collect completes it. So a pass counts the events that it found of a kind, at any level, and when `by_arrival` has more it looks again over every insert day (tests `a_body_of_an_older_day_is_read`, `a_body_with_no_url_is_not_missing`). Measured with 2,000 new lists beside 2,000,000: 8,597 rows on their day, 2.0 M rows and 82 MB over every day. That second read comes at each pass only while a raised level brings bodies back (`refetch`, an import of full events). A rebuild of `by_arrival` that begins during a pass leaves the position where it was, so the next pass reads these events again (test `a_rebuild_beside_a_pass_moves_no_position`). A gap of some days is read an insert day at a time, with the position written after each, so a pass that stops goes on there. Whole insert days (`ins`) are read where `by_arrival` cannot tell what is new: for a source with no position, from its first insert day; with a position before the arrivals that the table keeps ([data.md#arrival-window](data.md#arrival-window)); and while a rebuild fills the table (test `a_pass_goes_on_from_its_position`). The links are in every kind, so a read of them costs the tags of all that arrived: they are read by whole insert day, once, when it closes ([statistics.md](statistics.md)). A read of whole insert days does not see a body that became richer after its day was read. A position is a job row in PostgreSQL (`job`: the epoch or the last closed insert day read, the place in the day after it, what is [left](#read-left), and the time of the pass that wrote it): `discover:event` for kinds 10002, 3 and 30166, `discover:links`, and `discover:directory:<name>`.
- **One pass at a time.** The census makes a pass at its start, one 10 min later, and then one an hour (start values): at the first start of an installation the events come after the first pass. `relay discover` makes one when called. The job lock `discover` lets one of them write.
- **Cap per source event:** at most 100 URLs from one event (start value). An event with 10,000 `r` tags gives its first 100. The cap is counted (`bb_census_discover_capped_total`), an event once a UTC day, also when the own subscription hears it on several relays.
- **Cap per read:** one read takes about 250,000 events of one source ([how a read is cut](#read-cut)) and gives at most 50,000 different URL texts and 16 MiB of them (start values), those that the most events name first. An answer is read whole before the first URL is written, because ClickHouse ends a statement whose client reads nothing for 30 s (test `a_slow_write_holds_no_read`). What the own subscription hears between two passes takes at most 16 MiB of texts (start value): a text over the 2,048 characters of [R1](#url-rules) is left out, and so is a new text that finds the 16 MiB or the 50,000 texts full. A text gives its room back once a pass wrote it; one whose write PostgreSQL refuses waits for the next pass (test `a_refused_write_loses_nothing_that_was_heard`). The log line of a pass that ended has both numbers (`heard_too_long`, `heard_no_room`), as a text left out for the room can be a relay.
- **Cap per host per day:** at most 50 new candidates per host name per UTC day (start value). URLs over the cap are dropped and counted (`bb_census_discover_host_capped_total`, each once a UTC day; no host label, the hosts show in `relay discover --dry-run`). The URLs of the user and of the seed list count in no cap. A real path that is dropped comes back at its next mention. Why: one spammer who publishes random paths on a real host must not fill the queue. What a pass holds for it has a bound ([below](#discovery-memory)).
- **Known URLs are skipped.** A URL already in the registry or in the candidate table only updates `last_mentioned_at` of that row, at its first mention of a UTC day and at the first one after an alias test of a relay ([alias-retest](#alias-retest)); an `expired` candidate can wait again ([validation](#validation)).
- **Own small subscription.** When kinds 10002 and 30166 are both stored at `meta` or `skip`, or are not collected (always the case in a monitor-only installation, [scope](#scope)), the census opens one live subscription for kinds 10002 and 30166 on at most 20 `active` relays (the ones with the most answered rounds of the last 7 days; with a `[collect] relays` list, only listed ones), reads the URLs and drops the events. Each asks for the last 500 stored events, or for the `max_limit` that the relay states when that is less ([collect.md#stated-limits](collect.md#stated-limits)), then the live ones; an event counts when its id and signature are right, and at most 100 a second are read of one relay (start values). A subscription that ends, or is silent for 30 min, gives its place to the next relay, and its relay is not asked again for 1 h (start values). It is a live socket for the budgets, so it takes no place of the checks. It is a few tens of KB/s (estimate). `config check` reports when this subscription is on and why.
- **External directories** are off by default. Each one is a TOML entry `{ name, url, path }` in `[census] directories`; `path` is a JSON path to the URL list: `$`, then steps of the forms `.name`, `['name']` and `[*]`, as `$.relays[*].url`. One HTTP GET per day, through the dial guard, of at most 4 MiB (start value); an answer that gives no list is a line in the log, and the next GET comes a day later. When its host, or the host that it redirects to, takes no connection now, the next pass asks again (test `a_redirect_with_no_room_waits_for_the_next_pass`). Why off: a third-party service can change its format or disappear, and the Nostr sources already cover the same relays.
- **Seeds.** `config/seeds.txt` is made as [seed list](#seeds) says. Seeds enter as candidates with `source = seed` and the census validates them at once ([validation](#validation)), at its first start and at its first start after an upgrade. A seed URL that is already a relay or a candidate is skipped.
- **Excluded URLs.** Placeholder relays of an import (`network = import`, [data.md](data.md)) are never candidates, never measured, never published, never counted as relays. From v0.9 the installation's own archive relay URL (`[serve] url`, [config.md#serve](config.md#serve)) is never a candidate.
- **Discovery provenance.** Each registry row keeps `discovered_at`, `discovered_source` and `discovered_from` (the id of the first source event, empty for seed, operator and directory). No later job can rebuild these facts.

<a id="read-cut"></a>**How a read is cut.** A stranger decides how many events one kind, one author and one second hold: on staging one author had 6.3 M events of one kind that arrived on one day. So a read takes the events between two places in the order of `events` ([data.md#events](data.md#events): kind, author, `created_at`, id), and a place can stand inside one second of one author. The reads of a day follow each other in that order, so the engine reads each row about once (tests `each_event_is_in_one_read`, `a_closed_day_is_read_once`).

The places come from a random sample of the rows that wait: one row of 1,953 for reads of 250,000 events, and each 128th of the sample ends a read. The engine draws it, so nobody can write ids that it misses. The statement holds the key of the sampled rows alone: 0.04 bytes for each row that waits, so 40 MB for a day of a billion events, which take 800 GB of disk (computed). What arrived is cut in the same way by what `by_arrival` holds, 4 bytes of the author and 8 of the id. The sample counts the ids of a kind up to 10,000 (start value), which an hour of a list does not reach; of more ids each read counts those of its own part. Two ids with the same 8 bytes cost a stranger some minutes, and a read full of them costs more than anybody has.

A sample gives ends that are only likely, and the writer of an event decides how much text is in it. One read in 10^10 has 1.7 times its size (computed), and no size is the largest. So a read that the engine refuses for its memory is cut in four by a new sample, and a part that is refused again too, down to one event. The parts that fit are read once (test `what_does_not_fit_holds_nothing`). Such texts are cheap to write: 250,000 events with 20 URLs of their own each do not fit in 256 MiB, a quarter of them does, and 345 events with 100 texts of 4,000 characters each do not (measured).

<a id="read-left"></a>**What the engine refuses holds nothing.** One event that does not fit alone, or a read that the engine refuses for another cause, as a damaged part, is left: the pass goes on with the read after it, and the position keeps the range that is left. Each later pass tries that range again and nothing else that is read. One of what arrived is read again by number while `by_arrival` holds it ([data.md#arrival-window](data.md#arrival-window)); after that, or when a rebuild empties the table, by whole insert days from the first one, between the same two places, which can be more than what is left. After three refusals with no read between them the pass leaves the rest of the day too, because the cause is then most often not in the rows, and the next pass begins there with a count of its own (start value). A pass that leaves something, or that ends early, has failed: `discovery` stands in the list of what failed ([statistics.md#failed](statistics.md#failed)), so `status`, `doctor`, `/status` and `/v1/status` say why, since when, the days whose relays can be missing and the next try, and after 2 h the warning `DiscoveryFailed` fires ([flow.md#alerts](flow.md#alerts)). It leaves with the first pass that leaves nothing. `relay discover` ends with the error, after it has read the rest. A lost connection, or a `migrate` that ends the statement, ends the pass, and the next one goes on from the position.

**A closed day goes on where it stopped.** The position of the links is written after each read: the last insert day that is read whole, and in the day after it the place up to which it is read. The place is the key of an event and no number of a part, so a pass that makes other reads goes on there, also when that event is gone (test `a_closed_day_goes_on_where_it_stopped`). A stop between a read and its position reads that one part again and writes no URL twice.

<a id="discovery-memory"></a>**What a pass holds.** A stranger decides how many URLs, hosts and events a day has, so a pass holds no list of them. It keeps marks of 8 bytes, at most 450,000 (start value) of each: the URL texts that it met, the hosts with their candidates of the day, and over the UTC day the URLs and the events that the two counters of the caps have. A report names 10,000 hosts over their cap at most (start value), and counts the URLs of all of them. The marks of the hosts take twice their room after the first time that some leave, so with the 50,000 texts of one read a pass takes about 60 MiB of the 128 MiB of the census (estimate).

- The candidates of the day per host come from PostgreSQL, once a pass, when the first URL is new: the 450,000 hosts with the most. When the marks of the hosts are full those with the fewest candidates leave, and a host with no mark counts as if it had as many as the last one that left. So no host passes its cap, and on a day with more hosts one can meet it early, by one URL for each 450,000 hosts more (test `the_cap_of_a_host_over_random_days`).
- When the marks of the URL texts are full they start again. A text that comes back later counts again in the report and in the counters, and never in the queue, because the tables say which URLs are known.
- Then the report says so: `upper_bounds` of `relay discover --json`, the line `upper bounds` of its text, and the log line of the pass.

Measured: beside 60,000 candidates of the day with URLs of 2,000 characters a pass takes 4 MiB, where a list of these URLs takes 238 (test `a_pass_holds_nothing_of_the_day`). For the count of the hosts PostgreSQL reads all of `candidate` and `relay`, as no index holds the time of discovery, so it takes longer as the queue grows: 2.2 to 4.0 s for 500,000 candidates of the day, each of a host of its own, beside 1.5 M older ones, and 5.8 to 9.0 s with URLs of 2,000 characters, with the 256 MiB of the smallest installation and one worker.

Measured with the limits of the smallest installation (256 MiB for a statement, [flow.md#jobs-limits](flow.md#jobs-limits)) and 4 threads, on a made-up day beside 8 M older rows in 90 parts. 2.2 M events of 300 kinds: 10 statements, 11.0 M rows, 1.59 GiB read and 7.1 s of processor. With 6.3 M events more of one author and one kind: 35 statements, 19.7 M rows, 2.97 GiB and 14.2 s; the largest read had 313,000 events, and no statement took more than 63 MiB. One read of 1.2 M events of that author is refused at 256 MiB (test `one_author_with_more_than_a_read_holds`). A read of 250,000 contact lists takes 140 MiB.

Screen, a pass that writes nothing: [relay/discover.txt](../../crates/bigbrotr/screens/relay/discover.txt).

The command reads whole insert days: `--since D` starts at the day that holds D, reads every source from there to now, and moves no position; without it the pass goes on from the positions, as a pass of the census. Each URL counts once after the rules, whatever sources name it: `after URL rules v1` is `already known`, the URLs dropped per host and `new candidates` together. It does not read the directories nor the own subscription. While another pass writes, it exits 1 with the problem `busy`; with `--dry-run` it takes no lock. `--json` prints `bigbrotr.relay.discover/1`.

At v0.3 and v0.4 the registry grows only from the seed list, `relay add`, a `[collect] relays` list and (from v0.4) `import`. So at v0.3 and v0.4 the answer `"discovered"` means the seed list plus the relays the user adds; discovery from events arrives at v0.5. An installation of these releases reads every `active` relay of that registry.

Release: v0.3 (seed, operator), v0.5 (event, nip66, directories, own subscription).

<a id="seeds"></a>
## The seed list

`config/seeds.txt` decides the first relays of every default installation, the relays of `init --relays seeds:N` ([config.md#seeds-networks](config.md#seeds-networks)), and the canary until 7 days of rounds exist. So it lists relays that serve events, not relays that only answer an upgrade.

- **Source.** The project's staging instance ([deploy.md#staging](deploy.md#staging)): its own collect sessions and census rounds of the window: one validation pass of at least 6 h (start value) for the first list ([first list](#seeds-first)), 48 hours of staging record for every refresh (the owner, 2026-12-20). Rounds of the census with status `ok` cover at least 90% of the window (start value): the tool writes no list of a window in which the installation was stopped or installed again, because its relays would be judged by few rounds and its network rate would be too low. A runner in CI is not a source: it is one data-centre address, which some relays refuse or rate-limit.
- **Criteria.** A relay is listed only if all hold in the window: the `open` + `read` check answered in at least 90% of attempts (start value); its history sessions end `ok`, never `violation` or `inconsistent` ([collect.md#sessions](collect.md#sessions)); it served at least one verified event in the last 7 days of the window (in the whole window when the window is shorter); it is readable without AUTH and without payment; it is not an alias; its URL lasts and is its own: no IP address, no name of a quick tunnel or of an address (`trycloudflare.com`, `sslip.io` and their like, a list in `gates/seeds/`), and no path whose last segment is one to three words of the word list of the bots ([alias test](#alias-test)); it is the only URL of its host on the list. One URL per host also keeps every alias out: an alias shares its host with its target.
- **Order.** Greedy coverage of authors. The first line is the relay that the most authors declare as a write relay in the window; each next line is the relay that the most authors not yet covered by the lines above declare. "Declares" reads `write_relay_span` ([statistics.md#write-relay-span](statistics.md#write-relay-span)): an author declares a relay when one of its spans overlaps the window. Limit: only the kind 10002 versions that staging stored. When no listed relay adds a declaring author, the next lines cover the authors with no stored kind 10002: each next line is the relay that served a kind 0 of the most such authors (counted as distinct authors, [statistics.md#rules](statistics.md#rules)) not yet covered. A tie goes to the relay with more distinct events of the window. So the first N lines reach the authors that a greedy choice of N relays reaches, with a stated reason. Why authors and not events: a relay that holds the most events can hold them because it accepts what other relays reject; an author's own declaration says where the author's readers look. Why greedy: by raw URL the top 25 of the test corpus are almost all paths of `nos.lol` and `nostr.mom` (measured on bucket 00).
- **Header.** Comment lines at the top: the date, the staging instance and its software version, the criteria above, the window, the measured network rate in distinct events per day, the relays per event over the whole staging registry (used for `"discovered"` from v0.5), the share `f` of the copies on relays whose NIP-77 session completes, with every URL counted and with one URL per host, the shortest, the lower value first (the measure of [collect.md#nip77](collect.md#nip77), "The share `f`", on the relays of the staging registry: the copies are those of the window, a session completes when a `neg` session of the window ended `ok`, and a relay with no history session in the window was not asked, so its copies are in no sum), and the bytes per kind: for each kind, its share of the events and its stored bytes per event, the table of [data.md#kind-groups](data.md#kind-groups). All are measured on the staging record of the window; staging runs the default levels ([deploy.md#staging](deploy.md#staging)), so the bytes are those of the default levels. The header lines, in this order, each `# <key>: <value>`:

```
# date: 2026-12-25
# staging: /data/staging · bigbrotr 0.1.0 · commit 7b343cf09e8cf0bff2a336a502676e6ad2b3b117
# criteria: open+read answered >= 0.90 · history sessions ok, never violation or inconsistent · a verified event in the last 7 days · read without AUTH or payment · not an alias · one URL per host
# window: 2026-12-24T20:48Z/2026-12-25T02:48Z
# network_rate: 8462948
# relays_per_event: 3.32
# nip77_share: 0.52 0.56
# bytes: encrypted 0.208 144 0
# bytes: app 0.039 3736 1989
# bytes: social 0.489 274 0
# bytes: other 0.265 981 632
# bytes: total 1 835
# text: 157 43
# text_all: 706 394
```

`network_rate` is in distinct events per day; `nip77_share` gives the two values of `f` that set the range of the history download ([collect.md#traffic](collect.md#traffic)); each `bytes` line is a kind group of [data.md#kind-groups](data.md#kind-groups), its share of the stored events, the bytes of its `events` rows per event, and the part of these bytes that is content above 16 KiB of kinds that people do not read ([config.md#content-max](config.md#content-max)), and `total` the bytes of the whole record per event, without the [working tables](statistics.md#working-new) of the jobs, which hold the rows of the last run, measured as that section says; `text` is the content of the default kinds of the search per stored event, uncompressed and compressed, and `text_all` that of every kind; every list carries both, and the binary reads them from v0.9, for the cost of the text index ([config.md#search-cost](config.md#search-cost)) (the header above is that of the first list).
- **Per line.** Each URL line ends with a comment of two numbers for the first N lines, N being the line number: the cumulative share of distinct events that they cover, and the mean relays per event (over the events they cover, the mean number of those N relays that served each event). Both have six decimals: the events that relay N holds alone, as a share of the network, are `share(N) × mean(N) − share(N−1) × mean(N−1)`, and fewer decimals make that difference wrong by up to 1% of the network. Example form: `wss://relay.example.com  # 0.648213 2.913402`.
- **What reads it.** The binary reads the header and the per-line numbers from the shipped file; no estimate uses a constant of the code. The variable `BIGBROTR_SEEDS` names another file of the same form, read in its place: the tests read a fixture list through it, and a build that ships no list needs it for `relays = "discovered"` and for `seeds:N` (`config check` then names it in its error). A file that names its relays needs no list ([config.md#shares](config.md#shares)). With `"discovered"` collect and the census need it, and so do `config check`, `config env`, `status` and `relay show`, which show its estimates; each refuses a missing one by its name. `migrate`, `maintain`, `serve` and every other command run without one: serve then has no plan of collect to show, and says so on its page and in its log. For `seeds:N`, `init` scales the network rate by the share of line N, and multiplies events by the mean relays per event of line N for the sightings; for another choice from the list it adds what each relay serves alone. For `"discovered"` it uses, at every stage, the whole network rate and the relays per event over the whole staging registry (a header line), for the memory need and for the size estimates ([config.md#init-files](config.md#init-files)). Before v0.5 the registry holds the seed list and the relays the user adds, so the real traffic is lower than this estimate. A URL that is not in the list has no disk or traffic estimate until 24 h of collection ([cli.md#init](cli.md#init)); against a monthly limit it counts as the largest relay of the list ([config.md#init-files](config.md#init-files)).
- **Refresh.** The tool `gates/seeds/` writes the file again from the last 48 hours of the soak and opens a pull request: when the release check on its age would fail; for v1.0 once before the tag `0.1.0`, so the long runs of v1.0 measure the list that v1.0 ships and the 7-day run checks it over its 7 days ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 10); from v1.0 before each release. The binary carries both files, so a refresh runs again every long proof of the binary ([../EXIT.md#early-proofs](../EXIT.md#early-proofs)). Until the first refresh a stage ships the list of [the first list](#seeds-first); the diff is reviewed like code ([code.md](code.md)). The same tool and pull request refresh `config/cdn-ranges.txt`, the shipped file of published CDN address ranges ([pace](#pace)): a first line `# date: <YYYY-MM-DD>`, then one line per range, `<CIDR> <provider> <source URL>`, the URL being the provider's published list it came from. The release check fails when the header date of either file is older than 60 days (start value).
- **At run time** seeds are only candidates. With `relays = "discovered"` discovery supersedes them from v0.5. With `init --relays seeds:N` the first N lines on the networks of the file are written into `bigbrotr.toml` as a list ([config.md#which-relays](config.md#which-relays)), and `config check` names listed relays that are no longer `active`.

How events spread over relays, on the first list (6 h of staging, 2026-12-24T20:48Z to 2026-12-25T02:48Z, 8.46 M distinct events a day): 723 relays passed; the first 20 hold 31.7% of the distinct events, the first 50 33.4%, the first 100 59.2%, the first 300 70.3% and all of them 97.1%. The order is that of authors, so a relay with many events and few authors can stand far down. One night is a small sample of the network: a refresh reads 48 hours.

How they spread over hosts, on the test corpus (bucket 00, host as a proxy for the alias merge, hosts in greedy event order): the top 20 hosts hold 64.8% of the distinct events, the top 50 75.4%, the top 100 83.6%, the top 300 95.7%; 38.3% of the events were seen on one host only (measured). The last number is why `"discovered"` stays the default: the best N relays never hold every event. One URL per host also keeps the relays per event of a seed set low: about 2 (1.56 at 20 lines, 2.04 at 100 lines, measured on bucket 00 by host), against 9.69 for the whole test corpus with aliases mapped ([deploy.md#sizing](deploy.md#sizing)).

<a id="seeds-first"></a>
**The first list.** A new staging holds only the relays of its soak ([code.md#staging](code.md#staging)). So the first list has a one-off bootstrap in `gates/seeds/`:

1. Candidates: the relay URLs that the record of staging names: the `d` tags of its kind 30166 events of the last day, from any author, and its registry. The tool reads them with the commands `query` and `relay list` of the installation, so no relay is asked for them. A record with no such event is an error that says so; the other way is the public NIP-66 feed (`--feed`: the same tags, read once from the relays of the feed). Any list of relay URLs the project holds can be added (the test corpus is one, through the project tool `gates/corpus/`, [code.md](code.md)). A URL with a secret path ([R11](#url-rules)) is no candidate: it can come on no list.
2. Staging adds them with `relay add --file`; the v0.3 census validates them with steps 1 to 3 ([validation](#validation)) and checks them, and collect reads the `active` ones, in one validation pass of at least 6 h (start value).
3. The criteria and the order above then apply with the window of that pass.

`gates/seeds/pass` does the three steps and writes both files; its head says what it needs. It keeps each step that ended in a folder, so it can end at any point and be started again: it gives the candidates to `relay add` 200 at a time, and the window starts after the last of them. When the installation gets another build before the window ends, the candidates are asked again and the window starts again, so one window is the work of one build.

The pass runs on staging as soon as validation steps 1 to 3 are in `dev`, beside the rest of the v0.3 work. Until v1.0 each stage ships the list of the latest pass or refresh; a refresh replaces it when the release check on its age would fail. The pass is a build step: it decides the content of the list and gates nothing else; v0.3 row 7 checks the header of the shipped list ([../EXIT.md#v0.3](../EXIT.md#v0.3)). Row 10 of [../EXIT.md#v1.0](../EXIT.md#v1.0) proves the list over days: a refresh with the window of 48 hours, and the criteria over the 7 days of the 7-day run.

<a id="seeds-exclude"></a>**Relays that ask to leave.** `config/seeds-exclude.txt` lists the relays whose operator asked the project to leave them out of the default seeds: one canonical URL or host name per line, with the date and the issue of the request, in the form `<URL or host>  # <YYYY-MM-DD> #<issue>`; a line that starts with `#` is a comment. Each line, also one with a URL, stands for its host and so for each URL of it: most URLs of a host are one relay under many paths, and the list has one URL of a host, so another path, port or scheme would take the place of the one that left. A name below the host is another host, with a line of its own. `gates/seeds/` reads the file: a refresh never puts such a relay into `seeds.txt`, and the release check refuses a `seeds.txt` that holds one. The file has to be there, with a comment alone when nobody asked: without it the tool writes no list, `deploy::seeds_file_parses` refuses the list of the checkout, and the release check fails, because a missing file would bring back each relay that asked to leave. This is the project's care of its own list, not a suppression list for installations ([product.md#out-of-scope](product.md#out-of-scope)): an installation that already knows the relay, or finds it by discovery, still reads it, and the operator blocks it as the operators page says.

Release: v0.3.

<a id="scope"></a>
## Which relays the census measures

The census follows `[collect] relays`. There is no separate key.

- `relays = "discovered"`: the census validates candidates and measures every `active` relay of the registry, and runs the dormant re-check on `dormant` relays.
- `relays = [list]`: the census measures only the listed relays. Discovery still writes candidates; they wait in the queue, not validated, until the user changes to `"discovered"`.
- `relays = []`: the census has nothing to measure, so it does not run ([deploy.md#services](deploy.md#services)), unless `[rank.publish]` has it send the ranking to a relay: then it makes no round, no check, and no probe of the [canary](#canary), which is a connection to a relay too. The events of `[census.publish]` say what a round measured, so with no relay there is none to sign, and `config check` warns of it. `relay check` then asks the relay that it names and no other one.
- The URLs of a `[collect] relays` list enter the registry directly as `active` with health `unknown`. The list is the user's explicit permission, so writing these rows is a user transition, like `relay add` ([life cycle](#life-cycle)): any process that reads the file applies it at start and at reload.
- `alias`, `blocked` and `expired` rows are never contacted, but for a redirect of a NIP-11 `GET` to the URL of an `expired` candidate ([dial guard](#dial-guard), step 5), and by `relay check`, when a person asks for that one relay ([checks](#checks)).

**Monitor-only installation.** A user who measures relays and stores no events runs census without collect (`init --store nothing`, from v0.5; the Compose side is in [deploy.md#services](deploy.md#services)). The census works the same, with two differences: health comes from the census checks alone, because no collect socket gives the fast signal; and discovery has no stored events to read, so the own small subscription of [sources](#sources) is on. `[collect] relays` still says which relays the census measures.

Release: v0.3 (scope), v0.5 (monitor-only installation).

<a id="url-rules"></a>
## URL rules v1

A relay has one identity: a canonical URL and a numeric id in PostgreSQL that is never reused, not even after a restore. Each registry row stores `norm_version = 1`. From v1.0 a change of the rules is the next version, and the column says which rows to convert; before v1.0 a change edits the rules of version 1 ([README.md#no-trail](README.md#no-trail)). The rules are settled with the logical model at the tag `0.1.0` and freeze with it at v1.0 ([data.md#freeze](data.md#freeze)). They live in `core::url`.

| Rule | Statement |
|---|---|
| R1 | Leading and trailing spaces removed. More than 2,048 characters: rejected. |
| R2 | Scheme and host in lower case. Allowed schemes: `ws` and `wss`. Any other scheme: rejected. |
| R3 | The scheme stays. `ws://h` and `wss://h` are two relays, and no URL rule and no dial changes a scheme or tries the other one. Only an alias decision makes one address count as another relay. Two canonical URLs that differ only in the scheme are **twins**. `relay show` prints "same host also as <twin>" for a twin that is a relay of its own ([reading](#reading)). Whether two twins are one relay is decided by the [alias test](#alias-test) (the pair test), never by a URL rule. |
| R4 | Host: percent-decoded, trailing dot removed, IDN converted to punycode, IPv6 compressed and in square brackets. |
| R5 | Userinfo (`user:pass@`) present: rejected. No credential enters the registry. |
| R6 | Default port removed (443 for `wss`, 80 for `ws`). Port outside 1-65535: rejected. |
| R7 | Path: `.` and `..` segments resolved, double slashes merged, trailing slash removed. The root is the empty path. |
| R8 | Query and fragment removed. They are not part of the identity, and they often hold tokens. A relay that needs `?token=` fails validation with reason `auth-required` or `protocol`. |
| R9 | Network from the host: `.onion` → `tor`, `.i2p` → `i2p`, `.loki` → `loki`, otherwise `clearnet`. Overlay names are validated: onion v3 = 56 base32 characters, i2p `.b32` = 52 base32 characters, Lokinet = 52 characters. The network value is the NIP-66 `n` value everywhere: no translation. |
| R10 | Host that is `localhost` or a literal address in a private, loopback or reserved block (the address table of the [dial guard](#dial-guard)): rejected. A host name is checked again at each connection by the dial guard. |
| R11 | Secret path: a path segment that holds a run of 32 or more hex characters (single dashes between them allowed, as in a UUID) or a run of 40 or more characters from the base64url or base58 alphabet, or that is 20 or more ASCII letters and digits with at least one letter and one digit, sets `secret_path = true` (start value). A run, not the whole segment, so that a key joined to a name (`<npub>:<name>`) is caught too. The URL is kept and measured, but never published in a NIP-66 `d` tag and never printed in public mode. Example: `nwc.primal.net/<token>`, a token of 30 lower-case letters and digits (122 of the 132 `nwc.primal.net` URLs in the test corpus, measured; no other segment of the corpus is caught by the third form). The rule marks 447 of the 19,286 URLs of the test corpus; the runs add 7 to the whole-segment forms: 6 with an npub joined to a name by `:` and 1 with a UUID (measured). |

At publication the root is written with a slash (`wss://relay.example.com/`), see [nip66.md#layer-1](nip66.md#layer-1). The internal form has no slash.

Test vectors. Each row is a test in `core::url`. The v0.2 exit requires all of them to pass and no collision on a list of 19,286 real relay URLs (the URLs of the test corpus, a fixture of the gate).

| Input | Canonical form | Rule |
|---|---|---|
| `WSS://Relay.Example.COM` | `wss://relay.example.com` | R2 |
| `wss://relay.example.com/` | `wss://relay.example.com` | R7 |
| `wss://relay.example.com:443` | `wss://relay.example.com` | R6 |
| `ws://relay.example.com:80/` | `ws://relay.example.com` (a different relay from the line above: its twin) | R3, R6, R7 |
| `ws://relay.example.com:443` | `ws://relay.example.com:443` (443 is not the default port of `ws`; not a twin of `wss://relay.example.com`) | R3, R6 |
| `wss://relay.example.com:7777` | `wss://relay.example.com:7777` | non-default port stays |
| `wss://relay.example.com.` | `wss://relay.example.com` | R4 |
| `wss://relay.example.com/?token=abc#top` | `wss://relay.example.com` | R8, R7 |
| `wss://relay.example.com//nostr/./v1/` | `wss://relay.example.com/nostr/v1` | R7 |
| `wss://relay.example.com/a/../b` | `wss://relay.example.com/b` | R7 |
| `wss://bücher.example` | `wss://xn--bcher-kva.example` | R4 |
| `wss://[2a01:4f8:0:0::1]` | `wss://[2a01:4f8::1]` | R4 |
| `wss://[2001:0db8:0:0::1]:443` | rejected: documentation address (2001:db8::/32) | R10 |
| `ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion` | unchanged, network `tor` | R9 |
| `ws://abc.onion` | rejected: onion name must be 56 base32 characters (v3) | R9 |
| `wss://alice:secret@relay.example.com` | rejected: userinfo | R5 |
| `https://relay.example.com` | rejected: scheme not allowed | R2 |
| `wss://192.168.1.20:4848` | rejected: private address (192.168.0.0/16) | R10 |
| `wss://localhost:7777` | rejected: local | R10 |
| `wss://relay.example.com:99999` | rejected: port out of range | R6 |
| `wss://nwc.example.com/4f1c8e…(64 hex)` | kept, `secret_path = true` | R11 |
| `wss://nwc.example.com/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad` (30 letters and digits) | kept, `secret_path = true` | R11 |
| `wss://relay.example.com/3f2a9c1e-7b4d-4e8a-9c0f-1d2e3f4a5b6c` (a UUID) | kept, `secret_path = true` | R11 |
| `wss://groups.example.com/npub1…(63 characters):myroom` | kept, `secret_path = true` | R11 |

```
$ bigbrotr relay normalize 'WSS://Relay.Example.COM:443//nostr/?token=abc#x' 'ws://abc.onion'
wss://relay.example.com/nostr  clearnet · lower case (R2) · no default port (R6) · path resolved (R7) · no query, no fragment (R8)
✗ ws://abc.onion                 rejected: onion name must be 56 base32 characters (v3) (R9)
$ echo $?
3
```

Exit code 3 means at least one URL was rejected ([cli.md](cli.md)).

Release: v0.1 (built); settled at the tag `0.1.0`; frozen at v1.0.

<a id="dial-guard"></a>
## Dial guard

Every connection that `census` or `collect` opens to a relay, and every HTTP request for NIP-11 or a directory, goes through one function, `dial`. [security.md](security.md) lists this rule in the threat model.

1. Overlay names (`.onion`, `.i2p`, `.loki`) are never resolved. The full name goes to the SOCKS5 proxy of that network.
2. A clearnet host name is resolved once per connection (A and AAAA, with `hickory-resolver` and the host's resolver configuration). An IP literal in the URL counts as the answer. Every final answer (after any CNAME chain; a name in between is never checked) is checked against the address table. IPv4-mapped (`::ffff:a.b.c.d`) and NAT64 (`64:ff9b::/96`) addresses are checked as the embedded IPv4 address.
3. If any answer is in a blocked block, the connection is not made, with reason `blocked-address` (a local decision, not a relay fault). Why all answers: a name that returns one public and one private address is a rebinding attempt.
4. The connection goes to a checked address. It never resolves again for the same connection. TLS keeps the host name for SNI and certificate checks.
5. HTTP redirects (NIP-11, directories): at most 3. Each target passes the URL rules (with `http`/`https`) and steps 1-4. A redirect from `https` to `http` is blocked. A redirect of a NIP-11 `GET` to the URL of an `alias` or a `blocked` relay is not followed ([scope](#scope)): the check is `fail` with reason `http` and the status of the redirect. One to the URL of an `expired` candidate is followed: the candidate says that no relay answered there, and a document can be there all the same. A WebSocket upgrade never follows a redirect: a 3xx answer is `fail` with reason `http` and the status.
6. The check runs again at each connection: a relay whose name now points to a private address is blocked even if it was public yesterday.
7. Host forms. A host written as a single integer (`2130706433`), with hex or octal parts (`0x7f.0.0.1`, `0177.0.0.1`) or with fewer than four parts (`127.1`) is parsed as an IPv4 address by the WHATWG URL rules, then checked against the table. A host with an IPv6 zone id (`[fe80::1%25eth0]`) is rejected by the URL rules ([URL rules](#url-rules)).
8. Engine endpoints. The guard also refuses the resolved addresses of the configured ClickHouse and PostgreSQL endpoints, so a relay URL never reaches an engine port, also when the engines run on public addresses.
9. No switch. The release binary has no setting to allow a blocked range. Tests that run the replay server on loopback use a build with the Cargo feature `test-dial`, which differs from a release build only in the allow list; the release build job of hosted CI checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` ([collect.md#dial-guard](collect.md#dial-guard)).

The SOCKS5 proxy address of an overlay network is infrastructure from the environment, not a relay URL; the guard does not apply to it.

Address table (blocked):

| IPv4 | IPv6 |
|---|---|
| 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.0.0.0/24, 192.0.2.0/24, 192.88.99.0/24, 192.168.0.0/16, 198.18.0.0/15, 198.51.100.0/24, 203.0.113.0/24, 224.0.0.0/4, 240.0.0.0/4, 255.255.255.255/32 | ::/128, ::1/128, 100::/64, 2001::/23, 2001:db8::/32, 2002::/16 (6to4, all of it), 3fff::/20, fc00::/7, fe80::/10, fec0::/10, ff00::/8; ::ffff:0:0/96 and 64:ff9b::/96 by their IPv4 part |

Test vectors (each a test of `dial`):

| Name resolves to | Result |
|---|---|
| 93.184.215.14 | allowed |
| 2a01:4f8::1 | allowed |
| 10.1.2.3 | blocked |
| 93.184.215.14 and 127.0.0.1 | blocked (one blocked answer) |
| ::ffff:192.168.1.1 | blocked (mapped private) |
| 64:ff9b::a00:1 | blocked (NAT64 of 10.0.0.1) |
| fe80::1 | blocked |
| fec0::1 | blocked (site-local) |
| 3fff::1 | blocked (documentation, RFC 9637) |
| 2002:c0a8:101::1 | blocked (6to4) |
| 100.64.1.1 | blocked (shared address space) |
| `wss://2130706433`, `wss://0x7f.0.0.1`, `wss://0177.0.0.1`, `wss://127.1` | blocked (each is 127.0.0.1) |
| `wss://[fe80::1%25eth0]` | rejected by the URL rules (zone id) |
| the resolved address of the configured ClickHouse endpoint | blocked (engine endpoint) |
| 93.184.215.14, then 127.0.0.1 on a second lookup | the second lookup never happens: one resolution per connection |
| 203.0.113.45 | blocked (documentation block) |
| NIP-11 at `https://a.example` redirects to `http://a.example` | blocked (downgrade) |
| NIP-11 redirect chain of 4 | blocked after the third redirect |
| NIP-11 redirect to `https://10.0.0.5/` | blocked |
| `x.onion` with Tor off | not dialled; check status `skip`, reason `not-applicable` |

The documentation addresses (203.0.113.0/24, 2001:db8::/32) used in the examples of this spec are blocked by this table. They appear only in examples.

How the vectors run. `dial` takes the guard and the resolver as arguments. The binary passes `Guard::default()` and the `hickory-resolver` resolver, which reads `/etc/resolv.conf` and `/etc/hosts`. The vector tests pass `Guard::strict()` and a fixed table of answers per host name, in process, with no DNS server. `Guard::strict()` ignores the `test-dial` feature, so every loopback and private vector gives its refusal in every build, the `test-dial` build included; `test-dial` widens only `Guard::default()` ([collect.md#dial-guard](collect.md#dial-guard)). The guard also holds the trust roots of a `wss` dial: both constructors give the `webpki-roots` roots, in every build, the `test-dial` build included; a test that dials `wss` through the TLS front of the tests gives a guard with the test CA of `crates/net/tests/data/tls/` as its roots, as it gives its resolver. The binary never does: it has no setting for the roots, so no build trusts the test CA.

Release: v0.1 (`dial`, address table, host forms, engine endpoints, and the vectors of these, used by collect); v0.3 (census `open` + `read`); v0.5 (NIP-11 redirects, Tor, and their vectors: the three NIP-11 redirect rows and `x.onion`). Before v0.5 collect and census connect to clearnet only. A URL of a network that `networks` does not hold is refused before any dial.

<a id="relay-identity"></a>
## What a relay is

A relay is a canonical URL with its path. Two URLs on one host can be two relays (for example a haven inbox and outbox, or `lang.relays.land/<xx>`). Two URLs can also be one relay answering on any path. The second case is an **alias**: an address proved to be a copy of another relay on the same host.

What the test corpus shows (measured):

| Fact | Number |
|---|---|
| Relay URLs / host names | 19,286 / 1,969 |
| URLs with a path | 17,398 |
| URLs whose last path segment is 1-3 words of a known bot word list (`yankee-ivory-whiskey`, `xenon`, …) | 16,688 (86.5%) on 746 hosts |
| Hosts with 2 or more URLs that all return one NIP-11 document | 536 of 672 (12,094 of 15,391 URLs) |
| Share of a path URL's events also on the host's main URL: bot paths | median 0.983; 69.4% of 8,916 URLs at 0.9 or more |
| Same measure between large relays on different hosts | median 0.033, p90 0.326 |
| An offline alias rule on the whole test corpus (same scheme, host and port; a shared NIP-11 sha256 at any time; at least 90% of the URL's events also on the host's main URL, and at least 50 of them) | 5,232 addresses merge into 297 relays; sightings per event fall from 23.08 to 9.69 |
| Addresses that rule cannot decide (sync periods differ) | 3,941: offline data does not decide every alias, so the census tests live |
| If every host were one relay | about 4.0 sightings per event (3.96 on a sample of 2.6 M events of bucket 00) |
| `nos.lol` | 28 addresses, 27 of them copies |
| Hosts with both a `ws` and a `wss` URL | 0: the 18,459 clearnet URLs are all `wss` and the 827 Tor URLs all `ws`, because the earlier implementation forced the scheme by network. So the test corpus cannot say how many hosts answer on both |

Most aliases come from URL poisoning: bots publish random-word paths for real hosts, and hosts that answer on any path pass a plain validation. An alias is a false fact: "on 28 relays" for one relay.

Different hosts are never merged. One backend can serve several host names (`nostr.land`, `eden.nostr.land` and others reach 0.999 containment, measured) and still apply different policies per name (paid and free). Different ports are never merged, with one exception below.

<a id="scheme-pair"></a>**Scope of an alias.** An **endpoint** is one scheme, host and port. The **scheme pair** of a host is its two default endpoints: `ws` on port 80 and `wss` on port 443 (URLs with no port in their canonical form, R6). An alias and its target are on one endpoint, or the alias is on the `ws` endpoint of a scheme pair and its target on the `wss` endpoint of the same host. Why the pair: when one server answers on port 80 and on port 443, `ws://h/p` and `wss://h/p` are one relay; as two relays, its events count twice and the host gets two sets of connections. Why the `wss` side is the target: its transport is protected ([security.md#plain-ws](security.md#plain-ws)). The test corpus cannot say how many hosts answer on both (0 hosts with both schemes, table above). The live run can: a relay answers on `ws://h` for 55 of 655 hosts with a `wss://h` URL ([measured](#alias-measured)).

**Alias decisions are a mapping, never written into the record.** A sighting always carries the relay id of the address that produced it, imported sightings included. Which relay an address counts as is a small versioned mapping, `relay → canonical`, built from the registry (`alias_of`) and `relay_state_log`. The day pass, the rebuilds and the `bb.*` views apply it ([data.md](data.md), [statistics.md#rebuild](statistics.md#rebuild)); a relay that is not an alias maps to itself, so until the first alias exists the mapping is the identity. Each change of alias state (a test says alias, a re-test says separate, or the user runs `relay alias`, [life cycle](#life-cycle)) writes one new mapping version, which the relay statistics tables follow ([statistics.md#moved](statistics.md#moved)); the changes of one day are applied together, once a day. So a wrong alias decision is undone by the next version, and a late one (a bot path that collected as a relay at v0.3 and is found to be an alias at v0.5) is counted correctly from then on. Measured cost of keeping URL-level rows: 11.59 GB of URL sightings against 8.72 GB merged, on the whole test corpus ([data.md#sizes](data.md#sizes)).

A relay URL inside an event that a rule applies per relay (the `relay` tags of a NIP-62 vanish request) is matched to the registry with URL rules v1 and then the canonical mapping, so a request that names an alias URL applies to the relay it copies.

Release: v0.2 (relay identity, settled at the tag `0.1.0`; frozen at v1.0), v0.3 (the mapping table and dictionary, the identity map), v0.4 (alias states from an import, `relay alias`), v0.5 (live test).

<a id="alias-test"></a>
## The alias test

<a id="one-document"></a>**One document ends the test.** A candidate on an endpoint and parent path that is known as catch-all (step 1, at most 30 days old) is asked one thing before its validation: its NIP-11 document, one GET. When its `doc_norm` is the one of the random path there, and no test of this host ever said "separate" (a census reads once which hosts have such a test, and adds each of its own before it writes the row), the URL is an alias of the reference of its endpoint: its test ends, and no socket is opened. Its row has `step = 'one-document'`. In every other case (another document, none on one of the two, one "separate" on the host, no reference, a `ws` URL whose `wss` twin is `active`) the URL goes through [validation](#validation) and the full test, which does not ask for the document again. Why: a path that cannot exist gives this document there, so a URL with the same one shows nothing of its own. Most candidates of a poisoned host are such paths, and the full test takes 3 connections or more for each. In the two runs of the [measure](#alias-no-event), 452 and 441 pairs on such hosts gave the document of the random path; the full test said alias on each of them that gave an answer. One known pair gives one document and is separate, by its events, and its host has a "separate" verdict from its first test on.

Two tests compare a URL with a reference URL, inside the [scope of an alias](#scheme-pair). Both use steps 2 and 3 below.

- **Path test.** A URL and the reference of its endpoint. Step 1 says whether the endpoint is catch-all below the parent path of the URL; steps 2 and 3 run only when it is. The **parent path** of a URL is its path without the last segment: the root for the root URL and for a path of one segment, `/relay` for `/relay/x`. The **reference of an endpoint** is its root URL if that is an `active` relay; else, if the root is an `alias` and the end of its `alias_of` chain in the registry (followed by the rule of the relay map, [data.md#canonical](data.md#canonical), not the loaded map) is `active`, that relay; else the oldest `active` URL of the endpoint. If there is none, no test runs: the candidate becomes the first relay of that endpoint.
- **Pair test.** A `ws` URL with no port and its `wss` twin (R3) as the reference: `ws://h/p` and `wss://h/p`. It runs when the `wss` twin is an `active` relay and the `ws` URL is a candidate, an `active` relay, or a pair alias at its re-test ([re-testing aliases](#alias-retest)). It has no step 1, so no random path and no [document rule](#document-rule): the events of step 3 decide, and step 2 is recorded. A `ws` URL whose `wss` twin is not an `active` relay gets no pair test: it is a normal relay of its endpoint.

A candidate gets the pair test first, when it applies. If it says alias, no path test runs. Otherwise the path test of its endpoint runs, as for any candidate.

**No alias points to an alias when it is decided.** A reference is always an `active` relay, and `relay alias` refuses a target that is an alias. The change (a verdict, `relay alias`) runs in one transaction that locks the reference or target row and reads it again: if a reference is no longer `active`, or the target of `relay alias` is now an alias (another test or `relay alias` changed it meanwhile), the change is not written (`relay alias` exits 2), the attempt does not count (as a `refused` answer, [validation](#validation)), and the test runs again in the next pass. A transaction that PostgreSQL aborts on a deadlock is such a dropped change; the CLI tries it again once. `alias_of` keeps the decided target and is never rewritten by a later change of that target. When the target later becomes an alias itself, the alias counts under the end of the chain, because the relay map follows `alias_of` to the first relay that is not an alias, at most 8 steps ([data.md#canonical](data.md#canonical)); when the target leaves the `alias` state, the alias counts under it again, so an undo restores what was decided, a user's decision included. Example: `wss://h` is `active`, and `ws://h` is the reference of the path alias `ws://h/x`. The pair test makes `ws://h` an alias of `wss://h`; `ws://h/x` keeps `alias_of = ws://h` and now counts under `wss://h`. The reference of the `ws` endpoint is now `wss://h` (the end of the chain of its root), so a new path URL `ws://h/y` is compared with `wss://h`, and an alias verdict points to `wss://h`. If a pair re-test later makes `ws://h` a relay again, `ws://h/x` counts under `ws://h` again.

| Step | Test | Cost | Decision |
|---|---|---|---|
| 1. Host behaviour (path test only; once per endpoint and parent path; cached 30 days) | Open `<scheme>://<host>:<port><parent>/bb-<16 random hex>`, a path that cannot exist, below the parent path of the URL. Send the `REQ` of the [`read` check](#read-filter). After a valid answer, one NIP-11 GET of the same path. | 1 connection, 1 GET | No upgrade, with an HTTP status below 500 other than 429 (404, 403 or another refusal of the path): the host **routes by path** there. Its paths below that parent path are separate relays; no further step. A valid NIP-01 answer ([validation](#validation), step 2) other than `CLOSED` with `rate-limited:`: the host is **catch-all** below that parent path; go to step 2. The step keeps what the random path answered, for the [document rule](#document-rule): its access answer, whether it returned an event, and the `doc_norm` of its document (empty when it has none). Every other case is **no result**: no HTTP answer (a DNS, connect, TLS or timeout error), HTTP 429, a status of 500 or more, `CLOSED` with `rate-limited:`, or an upgrade with no valid NIP-01 answer. Nothing is cached, the test ends with the verdict inconclusive ([its row](#alias-row)), and step 1 runs again at the next test of the endpoint. So the [`refused` class](#refused) has one reading on the random path: HTTP 403 routes by path, and every other answer of the class is no result. Each sets the host pause, as everywhere; none stops the test without a verdict. |
| 2. Document | The `doc_norm` of the NIP-11 documents of the URL and of the reference: of the stored document of an `active` relay ([checks](#checks)); any other URL, and a relay with none stored, is asked for it. An alias is asked too: it has no checks, so its stored document is of the time when it was a relay. The reference is asked only when the URL has a document, as there is nothing to set beside it else. A redirect is followed on the same host only | at most 2 GETs | Recorded; past [the first GET](#one-document) it decides nothing alone: every case goes to step 3, and only the [document rule](#document-rule) reads it. Equal `doc_norm` alone is a hint; different or absent proves nothing, because a catch-all host can serve its document only at `/`, and some relays recompute volatile fields on each request. |
| 3. Content, at the same moment | On both URLs in parallel: `["REQ", <sub>, {"kinds":[0,1,3,10002], "until": <now − 300>, "limit": 50}]` ([the kinds](#read-filter)). The `until` keeps new events out of the window. Also compare the access answer: an `AUTH` challenge or a `CLOSED` prefix on one URL and not on the other. A comparison that does not say alias and had something to compare (different access answers, or 10 or more events on both sides) is made a second time in the same test: the same two `REQ`s once more. | 2 REQs; 4 in about 2% of the tests (measured) | One comparison: access answers differ: separate. Else fewer than 10 events on either side: alias by the [document rule](#document-rule), else inconclusive, whatever the overlap. Else a Jaccard overlap of the id sets of 0.9 or more: alias; below 0.5: separate; between them: inconclusive. The verdict: **alias** when a comparison says alias; **separate** when both comparisons say separate; else **inconclusive**. |

Why another document decides nothing: with the raw hash, relays that recompute `created_at_lower_limit` per request differ on every fetch (3,784 documents are 2,230 without the volatile fields, measured), and 136 of the 672 hosts with several URLs do not give one document on every path (measured); with a decisive step 2, each such copy would be a separate active relay.

Why step 1 reads the `refused` class so. An HTTP 429 says "slow down" and nothing about the path: read as a refusal of the path, it caches a catch-all host as "routes by path" for 30 days, and each new path of that host becomes a relay with no comparison. 4 endpoints with 52 bot URLs answered 429 in both runs, 2 of them haven endpoints (measured). An HTTP 403 on a path that cannot exist is the answer of a host that refuses the paths it does not know: on 1 of the 3 endpoints that answered 403, a path answers while the root and the random path get 403 (measured). Under the rule of [validation](#validation) (the attempt does not count) no path of such a host would ever leave the candidate table. A 403 that refuses this installation, not the path, stops a candidate at its own URL, before step 4; only an endpoint test can read it as "routes by path" (the error table below).

<a id="document-rule"></a>**The document rule** decides a pair that gives no event to compare, in the path test only. A comparison with equal access answers and fewer than 10 events on a side says alias when all three hold:

1. Both sides returned the same set of ids. The empty set counts: `CLOSED` on both, or `EOSE` with no event on both.
2. The random path of step 1 gave the same access answer, and an event when the URL returned one and none when it returned none.
3. The URL, the reference and the random path each have a `doc_norm`, and the three are equal.

Else the comparison is inconclusive. The `doc_norm` of the URL and of the reference are those of step 2; the answers of the random path are those that step 1 kept, at most 30 days old. A missing or changed value makes the rule say inconclusive, never alias. The row of a verdict by this rule has `step = 'document'` ([its row](#alias-row)). In an endpoint test the tested URL is the random path of that test, so the rule compares it with the reference alone.

Why: such a URL gives an anonymous reader nothing that a path that cannot exist does not give: the same document, the same access answer, the same events. The known software with real paths on a catch-all endpoint, haven, gives another document on each real path: the rule calls alias 0 of 56 known separate pairs and 433 of 460 known alias pairs ([measured](#alias-no-event)). Conditions 1 and 2 keep out a URL with events beside an empty reference, and a host whose unknown paths reach another relay than the reference; they cost no measured alias.

**Why step 1 runs in the parent path.** A host can refuse an unknown path at the root and answer on every path below one of its paths (`/relay/<anything>`): on 11 endpoints step 1 at the root says "routes by path" while bot paths below a parent path answer, and each would be a relay (measured). The reference stays the reference of the endpoint, not the parent path: haven sends `/inbox/<anything>` to its root relay, not to its inbox (36 pairs on 20 endpoints, measured).

- **Inconclusive is separate.** The URL becomes a normal relay and the test runs again within 30 days. Why: a missed alias costs some duplicate sightings; a false alias hides a real relay. The same access answer on both URLs is never a proof: the inbox and the outbox of a haven give one `CLOSED` prefix (37 pairs, measured). The document rule also needs one document on the URL, the reference and the random path.
- **One comparison decides only an alias.** A relay does not always give one answer twice, so a first comparison that says separate, or that finds an overlap below 0.9, is checked by a second one. A verdict "separate" needs both.
- **The bot word list is a hint, not a rule.** In a pass the root URL of an endpoint goes first, so that a path is compared with it and not it with a path; then the URLs that match the list; then the rest. A URL is never rejected by its pattern. The word list is a constant in `census`.
- **The target is the existing relay.** When a root URL turns out to be an alias of an older path relay, the path relay stays the target. Relay ids are never swapped. In the pair test the `wss` URL is always the target, also when the `ws` relay is older.

| Error | Cases | What limits it |
|---|---|---|
| False positive (alias, but really a separate relay) | One store with a different write policy per path (`/paid` and `/free` on one database), or per port of a scheme pair. Two empty or almost empty relays. Two relays that give one document, one access answer and no event to an anonymous reader (the document rule). | The access answers are compared at step 3. At least 10 events, or the document rule: one id set, one `doc_norm` on the URL, the reference and the random path, and a random path that answers as the URL does. The write probe, when on, shows policy differences at the next re-test. `relay alias --none` undoes a verdict. Measured: 0 alias verdicts on 132 known separate pairs; by the document rule 0 on 56, all real paths of haven, the only known separate sample. |
| False negative (separate, but really an alias) | An answer that changes between the two `REQ`s (measured; its cause is not); random or sampled answers; relays that answer only after AUTH; a cluster with replication lag; a rate limit on the second REQ; a failed upgrade or an HTTP 429 at step 1; an HTTP 403 at an endpoint test that refuses this installation, not the path; a parent path that is a relay other than the reference of its endpoint (1 of 11 endpoints, measured); no NIP-11 document on the URL or the random path where there is no event to compare (27 of 460 pairs, measured). | `until = now − 300`; overlap threshold 0.9; the second comparison; the document rule; step 1 in the parent path of the URL; no result at step 1 for a failed connection, an HTTP 429, a status of 500 or more or a silent upgrade; inconclusive is re-tested. "Routes by path" is cached 30 days at most; after the next step 1 that says catch-all, each `active` path relay of the endpoint gets its own test ([re-testing aliases](#alias-retest)). At step 3 a `refused` answer ([check result](#check-result)) on either URL stops the test without a verdict; it runs again after the host pause. |
| Not a test error | Paths that carry secrets | R11 sets `secret_path`; such a URL is never published. |

<a id="alias-measured"></a>**What the live run measured.** The numbers of steps 1 and 3 (10 events, overlap 0.9 and 0.5, `until = now − 300`) are decided, not start values. The probe `gates/alias/run` ran on 2026-12-13 on the 758 clearnet endpoints of the test corpus with 2 or more URLs: 2 runs 1 h apart, up to 5 pairs per endpoint, 5,395 pairs. It asked with no kinds. 177 endpoints gave no HTTP answer in either run. Known answers: a bot path on a catch-all endpoint is an alias; the three real paths of haven and the paths of `lang.relays.land` are separate. Two numbers in a cell are run 1 and run 2.

| Fact | Number |
|---|---|
| Step 1 | catch-all 384 and 390 endpoints, routes by path 193 and 187. It changed on 8 endpoints: 7 went from a 502, a 503 or an upgrade with no answer to catch-all. The 100 endpoints that refused with a status below 500 other than 429 did so in both runs. 3 of them answered 403 (49 bot URLs): on 1 a path answers while the root and the random path get 403; on 2 every URL asked gets 403. 4 more endpoints answered 429 in both runs (52 bot URLs; 2 are haven endpoints); the probe ended an endpoint there, so no pair of them is measured. No step 1 got a 503 with `Retry-After` or a `CLOSED` with `rate-limited:`; 1 got a `NOTICE` and no answer to the `REQ`, and the probe keeps no text of it. The probe did not count an upgrade answered only by an `AUTH` challenge as a valid answer (4 and 3 endpoints, counted as routes by path); the test does ([validation](#validation), step 2) |
| A bot path that answers where the random path is refused with a status below 500 | at the root: 0 endpoints. Below a parent path (`/v1/<words>`): 11 endpoints; step 3 says alias on 25 and 19 of their 50 pairs. Step 1 at the root does not see these, so step 1 runs in the parent path ([the second run](#alias-no-event)) |
| Known aliases with 10 or more events on both sides | overlap 1.0 on 1,197 of 1,220 pairs and on 1,199 of 1,229; 0.9 or more on 99.4% and 98.9%. All 21 pairs with 10 to 19 events: 1.0 |
| One relay, asked the same `REQ` again some seconds later (the reference of an endpoint, once per pair) | another answer on 20 of 273 and 36 of 272 endpoints: the `until` does not freeze the answer. The cause is not measured |
| One comparison with the start values, and a NIP-77 step after it | 11 of 3,356 verdicts on known aliases say separate (5 by overlap, 5 by NIP-77, 1 by access); 0 of 132 on known separate pairs say alias; 1.2% of the verdicts change between the runs |
| 20 events, overlap 0.95 and 0.3 | 10 say separate; 6 and 7 more pairs are inconclusive |
| The second comparison, replayed on the records for the 22 known aliases that the first one does not call alias | with the next pair of the endpoint, asked some seconds later, as the second: 15 alias, 3 inconclusive, 0 separate (4 have no next pair). With the same pair 1 h later: 19 alias, 2 inconclusive, 0 separate (1 has no such pair). The 24 known separate pairs that step 3 calls separate are separate in both runs |
| A NIP-77 step (one `NEG-OPEN` with the empty set to both URLs when step 3 is inconclusive; equal first replies: alias, different: separate) | both URLs reply on 52 pairs. 6 replies differ, all on known aliases. 46 are equal, 20 of them the reply of an empty set. With the second comparison in place, a step that says only alias, and only on 10 or more ids, decides 1 pair more in the two runs: the test has no such step |
| haven | catch-all on 59 of the 74 endpoints that answer: it sends every path but its three real ones to one relay. Its real paths in each run: 24 pairs separate (23 by the access answer), 37 inconclusive (`CLOSED` on both URLs), 0 alias |
| `hypertuna.com`, `lang.relays.land` | both route by path at step 1 (404; 200 with no upgrade), in both runs |
| No event to compare | 114 catch-all endpoints give `CLOSED` or fewer than 10 events on a side of every known alias pair, in each run. They hold 2,874 and 2,885 of the 16,346 clearnet bot URLs of the test corpus. Steps 1 to 3 without the document rule leave them relays ([the second run](#alias-no-event)) |
| `ws://h` beside `wss://h` | a relay answers on port 80 for 55 of the 655 hosts asked in run 1 (462 answer with a redirect), and for 55 of 646 in run 2. Step 3 on the pair: alias 35 and 36, inconclusive 18 and 17, separate 0 |

<a id="alias-no-event"></a>**What the second run measured.** The step `gates/alias/run --no-event` ran on 2026-12-13 on the 127 endpoints that the first run left open: 116 that were catch-all with no event to compare in either run, and 11 that are catch-all only below a parent path. The same pairs, 2 runs 1 h apart, 1,192 pairs; no endpoint was left unmeasured. It adds the NIP-11 document of the random path to each step 1, the documents of the URL and of the reference to each pair, and a step 1 below each parent path. Its report replays the document rule on the records.

| Fact | Number |
|---|---|
| Step 1 at the root | catch-all 114, routes by path 12, refused 1, in both runs |
| Pairs with no event to compare, on catch-all endpoints | 509 and 499 on 111 and 109 endpoints: known alias 460 and 450, known separate 35 and 35, no known answer 14 and 14 |
| The document rule on known aliases | alias 433 of 460 and 423 of 450. The other 27 have no document on the URL and on the random path. 415 pairs are alias in both runs, 27 in neither, 0 in one only |
| The document rule on known separate pairs (the real paths of haven) | alias 0 of 35 and 0 of 35 with no event to compare; 0 of 56 and 0 of 56 over every such pair with a step 3 result. Each has another `doc_norm` than the root |
| Pairs with no known answer | alias 14 of 14: 11 are `/outbox` or `/output` on haven endpoints, which haven sends to the root relay; 3 are paths of two wallet relay services |
| By endpoint | the rule decides every measured pair on 105 and 103 of the 116 endpoints; these hold 2,685 and 2,655 of the 2,923 bot URLs of the 116 |
| Conditions 1 and 2 of the rule | they change no verdict. Every pair with no event to compare, one access answer and one `doc_norm` on the three URLs (447 and 437) had one id set on both sides (no event on 442 and 432, the same 9 ids on 5 and 5) and a random path that agreed |
| The documents | the three raw documents are equal bytes on every pair with one access answer and one `doc_norm` (452 and 442, with the 5 that step 3 decides). The reference gives one raw document at every fetch of a run on 117 of 121 and 115 of 119 endpoints (the other 4 give none), and in run 2 the `doc_norm` of run 1 on 116 of 116. 6 documents are behind a 302, which the probe does not follow |
| Step 1 below a parent path | a valid answer on 11 of 11 endpoints in both runs, and below 22 of 22 parent paths of the catch-all endpoints |
| The 50 bot pairs of the 11 endpoints | alias by overlap 25 and 24, by the document rule 24 and 24. 1 is separate in both runs: the root and the parent path are two relays there. 1 is inconclusive in run 2 (50 events against 6) |
| Below a real path of haven (`/inbox/<words>`) | 36 and 37 pairs on 20 and 19 endpoints: the URL, the root and the random path below the real path give one `doc_norm`, that of the root |
| Parent paths in the test corpus | 1,499 of the 16,346 bot URLs are below a parent path, on 70 endpoints and 86 pairs of endpoint and parent path; the 11 endpoints hold 190 of them |

Release: v0.3 (step 1 of the endpoint test, without its NIP-11 GET, so that history walks once per endpoint: [collect.md#one-walk](collect.md#one-walk)), v0.5 (the whole test).

<a id="alias-row"></a>
## What an alias row keeps

An alias is a row of the relay registry with `state = alias`.

| It keeps | It never has |
|---|---|
| canonical URL, network, host | a socket from `collect`, a history session, a new sighting |
| `alias_of`: the relay id of the target | checks, rounds, write probes |
| discovery provenance: `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at` | a place of its own in relay counts or statistics: the canonical mapping counts its sightings for the target |
| the sightings it had before it became an alias (imported, or collected while it was `active`), on its own id | a NIP-66 event |
| the latest alias decision: `alias_method` (`live-v1`, `import` for an alias state that an import brought, or `operator` for `relay alias`), `alias_at`, and for a test the full test row in `alias_tests` | a role as canary or seed |
| `recheck_at` | |

Every alias test writes one row to `alias_tests` in ClickHouse: candidate relay, reference relay, step reached, catch-all result, both NIP-11 `doc_norm`, event counts on both sides, overlap, access answers, verdict, method version, time. A pair test has no catch-all result (empty). A verdict by the [document rule](#document-rule) has `step = 'document'`, one by [the document alone](#one-document) `step = 'one-document'`, with the `doc_norm` of the tested URL and no answer of the reference.

<a id="alias-journal"></a>**One insert for a round.** A verdict writes the rows of its tests into the PostgreSQL table `alias_journal`, in its own transaction, so the decision and its evidence are there together or not at all. No row that a verdict changes could carry them: one verdict can have two tests (pair and path), an endpoint test is of no relay, and the row of a candidate goes away. The census epoch of the round that ends next sends the waiting rows to `alias_tests` as one insert, before its `rounds` row, and then deletes them: at most 10,000 (start value), the oldest first, and the others with the round after it. A round with no test writes nothing. Rows whose delete did not come, after a lost answer or a stop, go again, and `alias_tests` merges the two ([data.md#alias-tests-key](data.md#alias-tests-key)). So a row is in ClickHouse up to one round after its verdict, or when a census that was off runs again. No page waits for it: the pages and the API read an alias from the registry. A backup copies PostgreSQL before ClickHouse, so it holds each row in one of the two or in both, and the first round after a restore sends the waiting ones as any other round.

**A path test that ends at step 1 writes its row too.** The row has the tested URL (the random path for an endpoint test), the reference, `step = 'random-path'`, no `doc_norm`, counts and overlap 0, and empty access answers.

**A cached step 1 is step 1.** The result is cached per endpoint and parent path, 30 days, with what the random path answered. While it is cached, the path test of a URL of that endpoint and parent path makes no step 1 connection and no GET of a random path. It writes the same row as a test that made the step, with the cached `catch_all`, and the document rule reads the cached answers. On an endpoint cached as "routes by path", the row of a candidate has its URL, `step = 'random-path'`, `catch_all = 0` and the verdict `separate`, and no connection is made. On an endpoint cached as catch-all, steps 2 and 3 run and the row has `catch_all = 1`.

| Step 1 | `catch_all` | `verdict` | What follows |
|---|---|---|---|
| Routes by path | 0 | `separate` | a candidate enters as `active`; after an endpoint test, each path alias of the endpoint gets its own test ([re-testing aliases](#alias-retest)) |
| No result | empty (NULL) | `inconclusive` | as for any inconclusive verdict ([the alias test](#alias-test)): a candidate enters as `active` and is tested again within 30 days; an endpoint test changes nothing else ([re-testing aliases](#alias-retest)) |

Why no result and a cached "routes by path" have a row: the check of [../EXIT.md#v0.5](../EXIT.md#v0.5) row 5 makes its own step 1, and where that says catch-all it asks for the row of each candidate that was validated there with a reference. An endpoint with no result can be catch-all an hour later (7 of the 93 endpoints with a status of 500 or more or no valid answer, measured). An endpoint cached as "routes by path" can be catch-all within the 30 days: 0 of the 100 such endpoints moved in 1 h (measured), and the 30 days are not measured.

A **pair alias** is an alias whose target is its `wss` twin. Every other alias is a **path alias**.

Release: v0.4 (rows from an import and from `relay alias`), v0.5 (live test).

<a id="alias-retest"></a>
## Re-testing aliases

The path test is re-tested per endpoint (scheme, host, port) and parent path, not per URL. The pair test is re-tested per pair.

- **Endpoint test, every 30 days (start value) for each endpoint with a reference: at the root, and in each other parent path that holds an `active` path relay or a path alias of the endpoint.** Step 1 on a new random path there. If the endpoint routes by path there, the test ends. If it is catch-all, step 3 runs between the random path and the reference of the endpoint, with the [document rule](#document-rule). An endpoint with no reference ([the alias test](#alias-test)) gets no endpoint test: there is nothing to compare. Its test is due when it has a reference again.
  - Still catch-all, and step 3 says the random path is an alias of the reference: every path alias of that endpoint and parent path stays an alias, without a test of its own, and `alias_at` and `recheck_at` move forward on each row; where [one document ends the test](#one-document), each of them is asked instead for its document at its own time, as below.
  - No result at step 1: the test writes its row ([alias row](#alias-row)) and changes nothing else: no `endpoint` row, no `relay` row, no mapping version. The endpoint test runs again 1 day later (start value). The census keeps this wait in memory only: after a restart it tries each such endpoint once more. A comparison to which a URL gave no valid answer says as little of the aliases: the `endpoint` row gets the result of step 1, no `relay` row changes, and the test waits the same day.
  - Routes by path, or step 3 does not say alias: every path alias of that endpoint and parent path gets its own steps 2-3 after it, against the reference of the endpoint. An alias verdict is a new decision: `alias_of` becomes that reference.
  - A pair alias is never decided by the endpoint test of its endpoint.
- **The document of a path alias, every 30 days (start value)**, where [one document ends the test](#one-document) and its target is not `down`: one GET. The document of the random path there: it stays an alias. Another one or none: it gets steps 2-3 of its own.
- **Own test, every 30 days (start value).** Only `active` path relays whose endpoint is catch-all below their parent path get steps 2-3 of their own, because only they can turn out to be a copy. An own test or a pair test in which a URL gives no valid answer decides nothing: a relay stays a relay, an alias stays one while its target is not `down`, and the test runs again 1 day later.
- **Pair test, every 30 days (start value) for each pair.** Every `active` `ws` relay whose `wss` twin is an `active` relay gets the pair test again. A pair alias (an alias whose `alias_of` is its `wss` twin) gets its re-test by the state of that twin:
  - twin `active`: step 3 between the alias and its target, as above;
  - twin `dormant`: the result is "separate" with no connection, because a `ws` URL whose `wss` twin is not `active` is a normal relay. Its `alias_tests` row has `step = 'none'`, verdict `separate`, counts and overlap 0;
  - twin `blocked`: no test and no connection; the alias stays, because a user's block is never dialled, also not through its alias;
  - twin `alias`: no test; the alias stays and counts under the canonical relay of its twin. It is tested again when its twin is `active` again.
- **Triggers that move a test forward:** the target goes `down` while an alias URL is still mentioned in fresh discovery passes; the NIP-11 document of the host changes (each of these two moves a test at most once a day, as some documents change on every fetch); a `ws` or `wss` relay becomes `active` (validated, or back from `dormant`) while its twin is an `active` relay (their pair test); the target of a pair alias becomes `dormant` (its pair test).
- **Result "separate" for an alias.** The row is validated again ([validation](#validation)). If it passes, it becomes `active` with the same id, and a new version of the canonical mapping counts its sightings for itself ([what a relay is](#relay-identity)). The change is dated in `relay_state_log`, so an analysis can split at that time. If it fails, the row stays an alias and is tested again at the next step of the ladder of validation, which the census keeps in memory; after the fifth failure it stays an alias until its next test, 30 days later.
- **Result "alias" for an active relay.** The row becomes `alias` of the target. Its past sightings stay on its own id; the new mapping version counts them for the target, and the relay statistics are rebuilt. From that time `collect` stops connecting to it.
- **The user's decision stays.** A row whose latest alias decision came from `relay alias` (`alias_method = operator`, or a `relay_state_log` row with reason `operator` from `relay alias --none`) gets no endpoint test, no own test and no pair test; only `relay alias` changes it again ([life cycle](#life-cycle)).
- **Room and time (start values).** A test starts only while the relay that counts for its reference has more than 6 new connections left and the host more than 30, so the live sockets keep their part ([collect.md#limits](collect.md#limits)); a test that started goes on while more than the 5 that are for live only are left ([collect.md#live-only](collect.md#live-only)), and so it ends inside the 12 and the 60. A test with no room at its start or on its way, and one that a `refused` answer or a pause stops, holds the tests of its host for an hour or to the end of the pause, and changes nothing. A pass starts no test and no validation 5 min after its start: the next pass goes on. The two connections of a comparison share one turn of the host, held until both URLs answered, so the census never has a third connection there. At most 3 comparisons open their connections at the same time over all hosts, one fewer than the census sockets of an address: as many as the sockets could each hold one and wait for the other.
- **First pass.** When the v0.5 census starts, every endpoint with a reference whose `catch_all` is empty or whose step 1 ran without its NIP-11 GET (v0.3 and v0.4 test only an endpoint and parent path with two or more `active` relays, without that GET: the Release line of [#alias-test](#alias-test)) gets step 1 in the first 30 days, at the root and in each parent path of its path relays; its path relays where it is catch-all then get steps 2-3. Every `active` `ws` relay whose `wss` twin is `active` gets the pair test in the same 30 days. The alias rows that an import brought are covered by the endpoint test of their endpoint, or by the pair test when they are pair aliases.
- **Cost.** Bounded by endpoints: the 746 bot-hit hosts of the test corpus need one random-path connection and two `REQ`s each per 30 days (estimate), plus the own tests of the `active` path relays on catch-all endpoints. Path aliases need no test of their own while their endpoint stays catch-all. A parent path below the root adds one endpoint test: 86 pairs of endpoint and parent path in the test corpus (measured). Each step 1 with a valid answer adds one NIP-11 GET. Each pair adds two `REQ`s per 30 days; a relay answers on `ws://h` for 8.4% of the hosts with a `wss://h` URL (55 of 655, measured). A second comparison adds two `REQ`s to about 2% of the tests (32 of 1,808 and 40 of 1,802 pairs, measured). An endpoint with no result at step 1 adds one connection a day until it has a result, and one for each candidate validated there. In the live run 264 of the 758 endpoints had no result in both runs, by the rule of step 1: at most 264 connections a day, against 86,400 census connections a day (estimate). 177 of the 264 gave no HTTP answer; such an endpoint has no reference once its relays are `dormant`, and then no test.

Release: v0.5.

<a id="validation"></a>
## Candidates and validation

A candidate is a row of the `candidate` table in PostgreSQL: canonical URL, network, `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at`, `attempts`, `next_attempt_at`, `last_reason`, `status` (`waiting` or `expired`). A candidate has no relay id. It gets one when it enters the registry.

What proves "this is a Nostr relay". All of these, within the open and read timeouts:

1. The WebSocket upgrade returns 101. Without it, nothing else runs.
2. The `REQ` of the [`read` check](#read-filter) gets a valid NIP-01 answer: `EOSE`, an `EVENT` with the right subscription id, `CLOSED` with a reason, or an `AUTH` challenge. A `NOTICE` alone is not enough.
3. Every `EVENT` received has a valid id and signature (the verification of [collect.md](collect.md)). One forged event fails the validation.
4. The [alias test](#alias-test): the pair test if the URL is `ws` with no port and its `wss` twin is an `active` relay; then, unless the pair test said alias, the path test of its endpoint when that has a reference. Alias: the row enters the registry as `alias`. Otherwise: `active`, health `unknown` until its first round. When a test of step 4 has no room, or a pause stops it, the attempt does not count and is made again then. `relay add` makes steps 1 to 3 and enters its URL as `active`; the next pass of the census tests it, as it has no alias decision yet. Why: with a `[collect] relays` list the census validates no candidate and tests no alias, so a candidate that waited for step 4 would never enter. Step 4 starts at v0.5; at v0.3 and v0.4 such a candidate enters as `active`, and the first pass of v0.5 decides it ([re-testing aliases](#alias-retest)). Its sightings stay on its own id, so a late alias verdict changes only the mapping.

A `refused` answer ([check result](#check-result)) is neither a pass nor a failure: the attempt does not count, and it is made again after the host pause. This holds for the candidate's own URL (steps 1 to 3) and for both URLs of step 3 of the alias test. On the random path of step 1 of the alias test, no answer stops the validation: step 1 says what each one is ([the alias test](#alias-test)).

NIP-11 is fetched and recorded but not required: many valid relays have none (`hypertuna.com`: 295 paths, no NIP-11 on any of them, measured; most Tor relays). A relay that requires AUTH for everything is still a relay, because the AUTH challenge is a NIP-01/NIP-42 answer.

Attempts: at +0, +10 min, +1 h, +1 day, +7 days after discovery (5 attempts, start values). After the fifth failure the candidate is `expired`. A host name that does not exist (`no-name`) gets two attempts, one now and one a day later: a second `no-name` in a row makes the candidate `expired`. When the resolver of this host gives no answer, that is a fault of this host: the attempt does not count, and it is made again an hour later. An error of the resolver (`SERVFAIL`) can come from the servers of the name, so it counts as any failure (`dns`). An expired candidate is `waiting` again when a discovery source mentions it 30 days or more after it expired, or at once on `relay add`; its `next_attempt_at` holds the time from which a mention counts. Each attempt stores its reason in `last_reason`; validation results are not rows of `checks`, because a candidate is not a relay. A URL that becomes `expired` counts in `candidate_day`, one row for each UTC day, network and reason: how many URLs that the network names are no relay, and why, over time.

`relay add URL` creates a candidate with `source = operator` and makes its first attempt at once, in the CLI process. The command prints the result. `relay add` on a URL that is already in the registry changes nothing and prints its state; a `blocked` URL needs `relay unblock`.

**Who validates.** One validation function and one executor: the census makes every attempt after the first one of `relay add`, and every alias test. `collect` never validates. A pass reads the 1,000 oldest due candidates of each network that the census dials, so the queue of one keeps no other out. When the census role does not run, candidates wait in the queue.

Release: v0.3 (steps 1-3, by the census and the CLI), v0.5 (step 4).

<a id="life-cycle"></a>
## Life cycle

Two fields, with the words of [product.md](product.md). **State** (`relay.state` in PostgreSQL) decides who is contacted: `active`, `dormant`, `alias`, `blocked`. **Health** (`relay.health`) says how the last rounds went, only inside `active`: `up`, `down`, `unknown`. The candidate queue (`waiting`, `expired`) is a separate table. A relay down for an hour is `active` and `down`, not `dormant`.

Release: v0.3

<a id="health-evidence"></a>
**One evidence.** Every judgement of a relay rests on one fact: **it answered this installation**, with NIP-01 on a fresh connection, or on a socket that this installation already holds. A *round* of a relay is one fresh connection to it and its outcome, or one round slice ([canary](#canary)) in which a socket of collect to the relay delivered and no fresh connection with an outcome was made. The outcome is one of five:

| Outcome | When | Effect |
|---|---|---|
| answered | a fresh connection: `open` succeeded, and the `REQ` got `EOSE`, an `EVENT` with the right subscription id, `CLOSED` with a prefix other than `rate-limited:` and `blocked:`, or an `AUTH` challenge, within the timeouts. Or a slice with a `live` row of the relay (below) and no fresh connection (an `open` with no `read` row does not count, [below](#health-evidence)) | an answered round |
| limited | a fresh connection failed or was refused while a `live` row of the relay overlaps its slice: the relay answers on the sockets this installation holds and limits new ones. Or `open` got HTTP 503 without `Retry-After` while this installation held a socket to a relay of the same host (`host_sockets` above 0, [check result](#check-result)) and the relay had an answered round in the last 7 days (start value). A failure with reason `blocked-address` is never `limited`: the dial guard wins | none: health does not change; it ends a run of refusals |
| failed | `open` failed with a relay reason (`timeout`, `no-name`, `dns`, `port-closed`, `unreachable`, `tls`, `http` with a status outside the `refused` class, `protocol`, `blocked-address`) in every address family it tried (below), or the `REQ` got no valid answer within its timeout, or broke the protocol; and the round is not `limited` | a failed round |
| refused | an answer of the `refused` class ([check result](#check-result)), and no `live` row overlaps its slice | none: health does not change |
| unknown | the round failed the canary or the mass-failure guard, or the fault is on the census side ([canary](#canary)) | none: health does not change |

So **`up` means: the relay answered this installation, and no 3 rounds in a row failed since**. An answer is NIP-01 on a fresh connection, or a message or a pong on a socket that this installation holds. A web server that returns 101 while its relay process never answers a `REQ` is not up. A relay that answers every read with `CLOSED auth-required:` is up: it speaks NIP-01, and only AUTH is missing ([collect.md#auth](collect.md#auth)). A relay that refuses this installation is not judged at all. Every health word means "from this installation": a relay that is `down` here is unreachable from this installation, and may answer other clients.

<a id="health-word"></a>
**One word on every surface.** The census alone judges a relay. Beside the word of its last judged round it writes two times into the `relay` row: `evidence_at`, the newest evidence of the relay, and `health_until`, until when that evidence keeps the word. Evidence is what a round is made of ([health evidence](#health-evidence)): a census check that the relay answered, failed or refused, a `read` of collect, or a message on a socket at its last time; for a `down` relay, which the census does not check while collect reads it, also a connection of collect that failed. A round stored `unknown` gives none. `health_until` is 3 of the longest intervals of the relay later: the interval of its host ([host part](#host-part)), and for a `down` relay at least 6 h, the last step of the retry ladder ([collect.md#backoff](collect.md#backoff)). A check that the pause of the host left out moves `health_until` on by the same time, up to 3 days after the evidence: the census kept its turn, and a relay that no role contacted for 3 days has no current word.

Every surface reads the word through one expression (`store::pg::rows::health`), at the time of the read:

| The word | When |
|---|---|
| `null`, "not measured by this installation" | no census runs (no `role_status` row of it, or one that is `stopped`), or the relay is outside the list of `[collect] relays` or on a network that `[collect] networks` does not hold |
| `unknown`, "not checked yet" | the last heartbeat of the census is older than 3 ticks (30 s), or `health_until` is over or was never written: a relay that only collect has reached has no word yet. Also a relay that has refused this installation for 7 days ([refusals](#refusals)), whose own words stand in the place of this one |
| `up`, `down` | else, the stored word |

So `up`, `down` and `unknown` add up to the `active` relays that the census measures, and `status`, `/v1/status`, `status census`, `relay list --count-by health`, `/v1/relays/count` and the home page give the same three numbers. "Down" is a word of the census alone. What collect says of its sockets has words of its own: a relay whose last connection failed "does not connect now".

<a id="failing"></a>
**One failure is a fact, not a word.** In the test corpus 95.3% of single failures recover (measured), so a failed round changes no health until it is the third in a row. The surfaces say it beside the word: `failing` of the relay document has the census `open` + `read` checks of the last 24 h from the first failed one on. `since_ms` is the time of that one, `checks` counts those that the relay answered or failed, and `failed` the failed ones: "2 of 3 checks failed since 14:05". A refused, a skipped and an `unknown` check are not among them. It is `null` with no failed check in 24 h, and for a relay that is not `up`.

<a id="sentence"></a>
**One sentence.** What a relay is to this installation now is one sentence. One function makes it (`core::relay_state::sentence`), and each surface that says it prints that text, with the times in UTC. The first row that applies holds; the documents have the word of the first two as `not_asked` (`network_off`, `imported`). A relay whose network is off is not measured, so no surface has a word on its health and no count by health has it:

| Relay | Sentence |
|---|---|
| its network is not in `[collect] networks`, `active` or `dormant` | "its network is off: this installation does not ask it; [collect] networks turns it on", or "this release asks no relay of its network" of `i2p` and `loki` |
| `dormant` since an import brought it, with no failed and no refused round | "not asked by this installation" |
| `alias` | "it is a copy of wss://relay.example.com" |
| `blocked` | "you blocked it" |
| in a run of refusals ([refusals](#refusals)) | "it refuses this installation since 2026-11-02 14:05 UTC (HTTP 403)", from the first refused round, with the last answer |
| `active`, `up` or `unknown` or with the census off, that asked for a login the last time that a session or a check read it | "it asks for a login (NIP-42): nothing can be read without it"; `relay show` adds what `[collect] auth` does about it, or with `"on"` that the relay does not let the identity key read ([collect.md#auth](collect.md#auth)) |
| after `relay unblock`, before the first check: `active` with the health `unknown`, or `dormant` with no failed round since | "unblocked, being checked" |
| `active`, `up` | "it answers", or "it answers, but 2 of 3 checks failed since 2026-12-09 14:05 UTC" ([a failure](#failing)) |
| `active`, `down`, and `dormant` | "it does not answer since 2026-12-09 14:05 UTC", from the first failed round after its last answer and its last `relay unblock`; without the time when no round tells it |
| `active`, `unknown` | "not known yet" |
| `active`, or `dormant` after `relay unblock`, when nothing measures it: the census is off, or the relay is not in its list | "its health is not measured by this installation" |

<a id="seen-by"></a>
**Who else sees it.** A relay that is `down` here can answer others: this installation has one place in the network. The other monitors of the network say so already, in the events of kind 30166 that collect stores: a monitor gives one to a relay that it reaches and none to another ([NIP-66](nip66.md#readers)). So the document of a `down` relay has `seen_up_by`: the number of other keys with such an event of the last 24 h whose `d` tag is the URL of the relay. The keys of this installation do not count. `relay show` prints "seen up by 3 other monitors in 24 h", and 0 as it is: it says that no monitor whose events are stored here sees the relay. It is a hint and never evidence: it changes no health.

**Live evidence.** collect writes one `live` row of `checks` per relay and per 5-min UTC bucket (the length of a round, start value) in which a socket of collect to the relay (live, history or audit) received an `EVENT`, an `EOSE`, an `OK`, a `NEG-MSG` or a WebSocket pong ([collect.md#backoff](collect.md#backoff)). `at` is the first such message of the bucket, `last_at` the last one, `events` the `EVENT` count. A `live` row counts for every round whose slice overlaps `[at, last_at]`. With the keepalive ping every 60 s ([collect.md#live](collect.md#live)), each slice of a socket that works holds a pong.

Why `limited`: nginx `limit_conn` and `limit_req` reject with HTTP 503 and no `Retry-After` by default. A relay with a per-address connection cap that already holds collect's live and history sockets answers the census's third connection in that way, and a host that drops new connections from one address answers with `timeout`. Read as failures, these rounds made a relay that streams to this installation `down`, then `dormant`, and collect dropped it. The socket that delivers is the stronger evidence. Why the 7-day bound on the 503 rule: a path relay whose process is gone, behind one proxy with path relays that live, also answers 503; after 7 days without an answer of its own, its 503 is a failed round again.

**Both address families.** A dial of a host name with A and AAAA records follows RFC 8305 (built once in `net::dial` at v0.1, [collect.md#dial-guard](collect.md#dial-guard); v0.3 adds only the recording of each family's outcome in the `checks` rows): the first IPv6 address first, the first IPv4 address 250 ms later when no TCP connection exists yet (the Connection Attempt Delay that RFC 8305 recommends), and the first TCP connection that completes wins. A family whose attempt fails at once lets the next one start at once. `open` fails only when every family it tried failed. Each `open` row of the census records the TCP outcome of each family (`tcp_v4`, `tcp_v6`); the attempt that lost runs on to the open timeout and is then closed without TLS, so a broken AAAA record shows as `tcp_v6 = timeout` beside an answered round, at no extra connection. An `ENETUNREACH` of one family is a local fault, as the per-family canary says ([canary](#canary)). collect dials the same way and records only the family that won.

**Three sources of rounds, one executor.**

- **Census checks.** The `open` + `read` check on a fresh connection ([checks](#checks)), every 30 min for each `active` relay, every 2 h while the socket of collect to it delivers ([cadence](#cadence)).
- **collect connections.** collect writes each new connection it opens to a relay (live, history, audit) as rows of `checks`, through its own writer ([collect.md#backoff](collect.md#backoff)): an `open` row, and for a new live connection a `read` row for the first answer to its live `REQ`, with `method = collect-v1`, `round = 0`, and the status, reason and `ms` of [check result](#check-result). A collect connection whose `REQ` got an answer is an answered round. An `open` that succeeded with no `read` row (a history, audit or body-fetch connection) is no round: it proves no answer, and the slice is judged as if it were not there. Three failed collect connections in a row, with no answered one between them, are one failed round, and each further three are one more. A refused collect connection is a refused round. In a slice with a `live` row, each failed or refused collect connection is one `limited` round at once, and it does not count toward the three.
- **collect deliveries.** The `live` rows above.
- **Rows are judged by time.** 60 s after the end of each round (start value: collect commits the `live` rows of a slice after its end, in epochs of 10 s) the census reads the collect rows whose `at` falls inside that round's time slice, and the `live` rows that overlap it ([canary](#canary)), and judges them with its own checks, in the order of `at`. The run of failed collect connections carries across rounds; a `limited` or answered round ends it; a round stored as `unknown` discards every collect row inside it and ends the run. So 9 failed reconnects during a 40-min outage of the host give 0 failed rounds, not 3. The per-relay status row (`relay_status`) keeps `failed_run` and `live_event_at` only as counters for `status`; the census never reads them as evidence.

Why all three: a relay that collect reads already holds a live socket. While the socket delivers, the relay answers, and a failed fresh connection is a limit on new connections, not an outage. When the socket is lost, collect's reconnects are fresh connections, so they are the same evidence at no extra cost to the relay, and they give `down` about 20 min after a relay stops answering (estimate, from the retry ladder of [collect.md#backoff](collect.md#backoff)), where the census checks alone need about 1 h. collect never writes `state` or `health`; its rows are facts like the census rows, so every health change can be computed again from `checks` and `rounds`.

```mermaid
stateDiagram-v2
  direction LR
  state "candidate table" as CT {
    waiting --> expired: 5 failed attempts, or 2 on a name that does not exist
    expired --> waiting: mentioned again after 30 d, or relay add
  }
  waiting --> active: validated, separate
  waiting --> alias: validated, alias test = alias
  state active {
    unknown --> up: 1 answered round
    unknown --> down: 3 failed rounds in a row
    up --> down: 3 failed rounds in a row
    down --> up: 1 answered round
  }
  active --> dormant: down for 7 days
  active --> dormant: refused for 30 days
  dormant --> active: 1 answered round
  active --> alias: re-test = alias, or relay alias --of
  dormant --> alias: relay alias --of
  alias --> active: re-test = separate, then validated; or relay alias --none
  waiting --> blocked: relay block
  expired --> blocked: relay block
  active --> blocked: relay block
  dormant --> blocked: relay block
  alias --> blocked: relay block
  blocked --> active: relay unblock of a relay that was active
  blocked --> dormant: relay unblock of any other, re-check at once
```

| From | To | Rule (start values) | Evidence |
|---|---|---|---|
| discovery | candidate `waiting` | a new canonical URL that passes the URL rules and the caps | [sources](#sources) |
| `waiting` | `active` · `unknown` | validation passes; alias test says separate or is not needed | [validation](#validation) |
| `waiting` | `alias` | alias test says alias | [alias test](#alias-test) |
| `waiting` | `expired` | 5 failed attempts at +0, +10 min, +1 h, +1 d, +7 d; for a host name that does not exist 2, at +0 and +1 d | |
| `expired` | `waiting` | mentioned by a source 30 days or more after expiry, or `relay add` | |
| `active` · `unknown` | `active` · `up` | 1 answered round (the first round after validation, or after the census starts) | |
| `active` · `up` or `unknown` | the same | 1 or 2 failed rounds in a row; the surfaces say it ([a failure](#failing)) | in the test corpus 95.3% of single failures recover (measured) |
| `active` · `up` or `unknown` | `active` · `down` | 3 failed rounds in a row | runs of 2 to 4 failures recover in about 96% (measured): down is a state to watch, not a verdict |
| `active` · `down` | `active` · `up` | 1 answered round | |
| `active` · `down` | `dormant` | down for 7 days: the health is `down` and the last answered round is 7 days old or more (or validation, if there was none); reason `down-7d`. Refused, `limited` and unknown rounds never make a relay `down` | outages of 3-7 days recovered in 73.2%, of 7-14 days in 60.2% (measured): dormant keeps re-checks |
| `active` (any health) | `dormant` | refused for 30 days (start value): the first refused round of the current run of refusals is 30 days old or more, and every round since then was refused or unknown; reason `refused-30d`. A `limited` or answered round ends the run, so a relay whose socket delivers to this installation never reaches it | the 7-day rule of [refusals](#refusals) already spares the relay most connections; `dormant` keeps the daily re-check |
| `dormant` | `active` · `up` | 1 answered round; then the normal rules apply. A row that was never validated (`relay block` created it for an unknown URL, so `relay_state_log` has no change into `active` or `alias`) must pass validation instead. | |
| `dormant` | `dormant` | re-check once a day, for ever; never deleted | 28.1% of outages longer than 30 days still recovered in the window (measured) |
| `active` | `alias` | a re-test finds the URL is an alias | [re-test](#alias-retest) |
| `alias` | `active` · `unknown` | a re-test says separate and validation passes (the attempt ladder of [validation](#validation)) | |
| `alias` | `alias` | a re-test says separate, but all 5 validation attempts fail: the row stays an alias and the next re-test comes after 30 days | |
| candidate `waiting` or `expired`, `active`, `dormant`, `alias` | `blocked` | `relay block` by the user only; a candidate row is removed and a `blocked` relay row takes its place | |
| `blocked` | `active` · `unknown` | `relay unblock` by the user of a relay that was `active` when it was blocked: same id; collect connects to it at its next read of the registry, and the census checks it at once | [cadence](#cadence) |
| `blocked` | `dormant` | `relay unblock` by the user of any other relay: same id, `recheck_at` = now, and the census checks it at once | [cadence](#cadence) |
| `active` or `dormant` | `alias` | `relay alias <url> --of <target>` by the user (from v0.4): `alias_of` = the target, `alias_method = operator`, reason `operator`. The target must be a relay of the registry that is not an alias, inside the [scope of an alias](#scheme-pair): on the same endpoint, or the address on the `ws` endpoint of a scheme pair and the target on its `wss` endpoint. Otherwise the command changes nothing and exits 2 (4 when a URL is not in the registry) | a new mapping version, [what a relay is](#relay-identity) |
| `alias` | `active` · `unknown` | `relay alias <url> --none` by the user (from v0.4): `alias_of` cleared, reason `operator`; the first round comes as soon as possible | a new mapping version |
| `active` | no change | a refused or `limited` round, or a round that failed the canary or the mass-failure guard | [check result](#check-result), [canary](#canary) |

A `dormant` row is never re-tested as an alias: the alias test needs an answer from both URLs, so the row first returns to `active`. Health is `unknown` in every state other than `active`; a row that leaves `active` gets `unknown`, and a row that returns gets the result of the round that brought it back.

Why one daily re-check for ever: a weekly step after 30 days would save about 14,500 short connections a day at 17,000 dormant relays (estimate), under 3% of the census load, and would find a returned relay up to 7 days late; 28.1% of the long outages of the test corpus recovered.

Rules:

- **Only the user blocks.** Failures, refusals, discovery and policy never write `blocked`. `relay block URL` on a URL that is not in the registry creates a `blocked` row, so discovery skips it.
- **One executor.** The census owns `relay.state`, `relay.health` and these thresholds; the rule lives in one place, `core::relay_state`. collect keeps only its socket backoff ([collect.md#backoff](collect.md#backoff)) and writes connection rows, never state. The CLI, and every process that applies a `[collect] relays` list ([scope](#scope)), write only the user's transitions (`relay add`, `block`, `unblock`, `alias`, a listed URL). `import` writes the starting state of addresses new to the installation only ([data.md#import](data.md#import)).
- **Census not running.** Nothing is judged. States and health stay as they are, collect keeps connecting to `active` relays with its socket backoff, and candidates wait. `status` and the alert on a stopped role name it ([flow.md#alerts](flow.md#alerts)). One census per database: the census holds the PostgreSQL advisory lock `pg_try_advisory_lock(0x626263656e737573)` ("bbcensus") on a session it keeps open, and exits with code 1 if the lock is taken ([deploy.md#more-than-one-host](deploy.md#more-than-one-host)). A start waits until every insert of an earlier census has ended: after the take it stops each one that still runs on the server ([data.md#census-ids](data.md#census-ids)), and only then reads the number of its last round. So a start after a crash or a lost lock never numbers a round twice. When ClickHouse cannot stop such an insert in 60 s, the census exits 1, and the next start tries again.
- <a id="registry-writes"></a>**Registry writes.** The census commits each PostgreSQL write of its judgement (a change of state or health with its `relay_state_log` row, `recheck_at`, `refused_since`, the pause of the 403 rule, a candidate's attempt or its entry) in a transaction on the session that holds its lock, so a census that lost its lock commits none. A judgement writes a change with one conditional update of the `relay` row, which holds only while the row has the state and health that the census judged from; else it writes nothing, and the census reads the relay again. So no judgement writes over a `relay block`, and each `from_state` of `relay_state_log` is the state that the row held. Each writer of a URL (the census, `relay add`, `relay block`, a listed URL, an import) first takes a lock on that URL and reads its rows only then, so one URL gives one row. One writer writes `relay` rows by URL without that lock: the reconcile of `relay` rows in `restore`; it inserts with `ON CONFLICT DO NOTHING`, so a row that another writer committed meanwhile stays the one row of the URL, and a locked writer whose insert finds that row reads its id (`store::registry`, "a writer without the URL lock"). Of the locked writers: a listed URL of a candidate removes the candidate, as `relay block` and an import do, and the relay keeps the candidate's discovery columns. A user transition writes PostgreSQL only; the census alone writes the ClickHouse copies of `relay_state_log`, at each round end, from the rows that PostgreSQL marks as not yet copied. A row that a stopped census sent and did not mark goes again when it can be missing on the disk ([flow.md#doubt](flow.md#doubt)), and can then be there twice. Until that copy, the record in ClickHouse shows the state before the transition. A pause after a refused answer is a fact of that answer, not a judgement: each role writes it ([collect.md#backoff](collect.md#backoff), rule 1). collect never writes `refused_since`.
- **Every change is logged.** Each change of state, of health or of the round outcome writes a row to `relay_state_log` in PostgreSQL: relay, time, from, to, health, round outcome, reason, round. A block or an unblock is always after the newest row of its relay: where the clock says no later time, it is written 1 ms after that row. So the interval between two rows says what the latest round of the relay said at every moment of it ([data.md#relays](data.md#relays)); time outside every `rounds` slice is not judged.
- **In a row.** A failed round adds to the run toward `down`; an answered or `limited` round ends it, and so does a round stored as `unknown` (as for the collect rows above); a refused round changes no health, so it neither adds to the run nor ends it.
- **Speed.** From the census checks alone, `down` comes after 3 failed checks in a row, about 1 h; for a relay that collect reads, about 20 min (estimate); `dormant` after a week down.

<a id="refusals"></a>
**Refusals: one rule on every surface.** The rule is per relay, in this file and in [collect.md#backoff](collect.md#backoff). Refused rounds leave the stored health as it was. The census keeps the time of the first refused round of the current run of refusals of each relay (`refused_since` of `relay_status`, [data.md#postgresql](data.md#postgresql)) and clears it at the next answered, `limited` or failed round; an unknown round neither ends nor clears the run. A relay whose socket delivers to this installation has `limited` rounds, so it never shows as refusing. The API, the CLI and the web pages print the same words from the same fields of the relay document (`refused`, `state_reason`, [api.md#res-relay](api.md#res-relay)):

| Run of refused rounds | Words | What happens |
|---|---|---|
| shorter than 7 days (start value) | "waiting (rate limit) until <time>", beside the health word | the per-host pause of [collect.md#backoff](collect.md#backoff): at least 60 s, doubling up to 6 h; both roles obey it |
| 7 days or more | "refuses this installation since <date>", in place of the health word | the same pause; nothing new is published ([nip66.md#cadence](nip66.md#cadence)) |
| 7 days or more, every refused round of the run a flat no: HTTP 401, 402, 403 or 451 on the upgrade, or `CLOSED blocked:` (the 403 rule) | "refuses this installation since <date> (HTTP 403)", with the status of the last answer, or "(blocked)" for a run of `blocked:` answers; when the 403 answers carry the header `cf-mitigated`, "blocked by the CDN's bot protection since <date>" | the pause of the host is 24 h (`refused_wait` = 86,400 s), renewed at each further one; collect drops the actors of the host's relays that hold no open socket, so the census's daily re-check is the only new connection: one a day per installation |
| 30 days or more (start value) | `dormant` with the reason `refused-30d`: "dormant (refused since <date>)" | the daily re-check of dormant relays; one answered round makes it `active` again |

The first round that is not refused ends the run, and with it the 403 rule: the pause goes back to the refusal rule, and collect takes the relays up again. An established socket that delivers is never closed by any of these rules. Why a flat no has a rule of its own: the server is alive and says no whatever the rate, for a login (401), a payment (402), a block (403) or a law (451); read as failures, these answers would make it `down`. Why the words name no intention: an operator who blocks the `User-Agent` answers 403; so does a CDN bot challenge (Cloudflare Bot Fight Mode answers 403 with `cf-mitigated: challenge` to every client that is not a browser), and so does a domain whose relay is gone and which now serves a plain web site. The kept headers of the answer (`Retry-After`, `Server`, `cf-mitigated`, `Via`, [check result](#check-result)) tell the bot challenge apart; no word claims what the operator wants. The crawler of the test corpus got HTTP 403 from 17 hosts (measured on the test corpus). Why `dormant` after 30 days: without it a relay that refuses this installation stays `active` for ever, gets a few connections a day and counts among the active relays.

| State · health | What `collect` does | What `census` does | NIP-66 (if it publishes) |
|---|---|---|---|
| candidate `waiting` | nothing | validation attempts | nothing |
| `active` · `up` | live, history, audit | `open` + `read` every 30 min, or every 2 h beside a live socket that delivers; the other checks at their cadence | 30166 every hour; on a host with many relays only with a live socket ([nip66.md#cadence](nip66.md#cadence)) |
| `active` · `up`, its last round failed | same as up; sockets retry with backoff | same as up | nothing new; the last event stays until it expires |
| `active` · `down` | reconnects on the retry ladder of [collect.md#backoff](collect.md#backoff); no new history session | the same ladder, only for relays that collect does not read ([cadence](#cadence)) | nothing new; the last event expires |
| `active` · `unknown` | connects normally | first round as soon as possible | nothing |
| `active`, `limited` round | keeps its sockets; new connections wait for the pause, when one is set | same as up | nothing from this round; the next answered round gives the event ([nip66.md#rules](nip66.md#rules), G1) |
| `active`, waiting (rate limit) or refuses this installation | waits for the per-host pause; established sockets stay | waits for the per-host pause | as `up` while an established socket delivers (at an interval above 2 h: nothing new during the pause); else nothing new, and the last event expires |
| `active`, a flat no for 7 days (the 403 rule) | no new connection; actors without an open socket dropped | one re-check a day | nothing new; the last event expires |
| `dormant` (reason `down-7d` or `refused-30d`) | no connection | the daily re-check | nothing |
| `alias` | no connection | the endpoint test (path alias) or the pair test (pair alias) every 30 days | never |
| `blocked` | no connection; past sightings stay | nothing | never |
| candidate `expired` | nothing | nothing until a new mention after 30 days | nothing |

Thresholds that need a live measurement (all start values; the 7-day run of v1.0 sets them; the soak on staging reports them earlier):

| Threshold | Why it is not settled | Measurement |
|---|---|---|
| `down` after 3 failed rounds in a row; a check every 30 min | The test corpus cadence was about 4.6 h, not 30 min; short blips will be more frequent | run lengths of failures and recovery rates over 7 days of rounds |
| dormant after 7 days | The test corpus rates are cut at the end of the window and include monitor-side faults | the same 7 days, then the first month |
| refuses this installation after 7 days; `dormant` after 30 days of refusals | No data on how long relays refuse one address | refused rounds per relay and answer over the same 7 days, then the first month |
| a 503 without `Retry-After` is `limited` for at most 7 days after the last answered round | No data on per-address connection caps | `limited` rounds per relay and answer over the same 7 days |
| 5 candidate attempts over 7 days | Junk URLs are now mostly aliases, not failures | candidates by outcome in the first month |

Release: v0.3 (states, health, the full life cycle, one executor, collect's connection rows and `live` rows as evidence, `limited`, the per-family outcomes `tcp_v4` and `tcp_v6` of the `open` rows, the refusal rule with its words and `dormant` after 30 days of refusals), v0.4 (`relay alias`, the starting states of an import), v0.5 (alias transitions from the live test).

<a id="checks"></a>
## Checks

Each fact is measured at its real level. Why: 19,286 URLs are 1,969 hosts and 1,131 IPv4 addresses (measured); keyed by URL, host facts repeat about ten times and can disagree with themselves across the paths of one host.

| Check | Level | What it does exactly | Networks | Default | Timeout (start value) |
|---|---|---|---|---|---|
| `open` | relay | Dial through the dial guard (both address families, [life cycle](#health-evidence)), TCP, TLS for `wss`, WebSocket upgrade until 101, on a fresh connection (never a socket of collect). `ms` = from the start of the TCP attempt that won to upgrade complete (TCP + TLS + upgrade): DNS is not in it. Each phase has its own time: `dns_ms`, `tcp_ms` (through the SOCKS5 proxy on an overlay network: the proxy's answer to `CONNECT`), `tls_ms`, `upgrade_ms`. Records the address and family used, the TCP outcome of each family, whether the address is in the CDN ranges ([pace](#pace)), the sockets this installation held to the host at the start, and for an answer other than 101 the headers `Retry-After`, `Server`, `cf-mitigated` and `Via`. | all | on (v0.3) | clearnet 10 s, tor 30 s, i2p 45 s, loki 30 s |
| `read` | relay | On the `open` socket: `["REQ", <sub>, {"kinds":[0,1,3,10002],"limit":1}]` ([the kinds](#read-filter)). `ok` when `EOSE` or a matching `EVENT` arrives. `ms` = REQ sent → first `EVENT` or `EOSE`. `events` = the matching events before `EOSE`: 0 or 1 from a relay that keeps `limit`, more from one that ignores it (the column is `UInt32`, every event counted). `CLOSED` with a prefix: `fail` with that reason. An `AUTH` challenge is not answered: the census reads as an anonymous client; `auth_challenge` records that one arrived. The status of `read` is the measurement; health uses the round outcome of [life cycle](#health-evidence), where `CLOSED auth-required:` is an answer. | all | on (v0.3) | 10 s |
| `write` | relay | The write probe: see [write probe](#write-probe). `ms` = EVENT sent → OK. | all | off | 10 s |
| `stored` | relay | Read-back of the probe event on a second connection. | all | with `write` | 10 s, one retry after 2 s |
| `retained` | relay | Read of the previous probe events before the new write. | all | with `write` | 10 s |
| `nip11` | relay | HTTP GET of the relay URL with `https` for `wss` and `http` for `ws`, path kept, header `Accept: application/nostr+json`. Body at most 256 KiB. Redirects per the dial guard. `ok` when the status is 200 and the body is a JSON object. Stores the raw body by sha256 in `docs` with the fields it extracted (`facts`), and the conformance errors with their rule version in the row. | all | on (v0.5) | clearnet 10 s, tor 30 s, redirects included |
| `http` | relay | No extra request: the status and `Server` header of the upgrade response of `open`. `Server` is stored up to 64 characters. | all | on (v0.5) | — |
| `dns` | host | Full resolution of the host name with the system resolver: A, AAAA, CNAME, NS, and the PTR of the first A record, asked only when the [dial guard](#dial-guard) lets a connection go to that address: for a private address, or that of an engine, the resolver of the operator can answer with a name of its own network, and a relay may point its name there. Lists sorted, each with at most 64 records: a host names its own records, so their number has a bound. The resolver TTL is not stored (it is the remaining cache time: 98% "changes", no meaning, measured). | clearnet | on (v0.5) | 5 s |
| `ssl` | host and port | One TLS handshake with SNI and chain verification for the host name. The certificate is read from the same handshake, verified or not. `verify` holds the result: `ok`, `expired`, `not-yet-valid`, `hostname`, `untrusted`, `self-signed`, `incomplete-chain`, `revoked`, `error`. A chain with no known root is `self-signed` when the issuer of the certificate is its own subject, `incomplete-chain` when the host sent the certificate alone, `untrusted` otherwise. `error` is a handshake that did not end and gave no fault of a certificate: the host took the connection, and then no certificate came, as from a port that speaks plain HTTP, or one came that verifies and the handshake failed after it. Without a TCP connection there is no handshake, so no `verify`: the reason is that of the connection. Status `ok` only when `verify = ok`; otherwise `fail` with the `verify` value and reason `tls`, or with `error` the reason that ended the handshake (`tls`, `timeout`, `protocol`). | clearnet `wss` | on (v0.5) | 10 s |
| `net` | address | Lookup of the address in the user's ASN database: ASN, AS organisation, announced prefix. | clearnet | when `asn_database` is set | — |
| `geo` | address | Lookup of the address in the user's geo database: country, latitude and longitude as given, accuracy radius. | clearnet | when `geo_database` is set | — |

Rules:

- <a id="read-filter"></a>**The census asks what a client asks.** The `read` check, [validation](#validation) and the [alias test](#alias-test) ask for four kinds: the profile, the notes, the follows and the relay list. A relay with none of them answers `EOSE`, which is `ok`. Why not a filter with no kinds: some software closes it with `blocked:` for every client, so a relay that serves people would read as one that refuses. Measured on 2026-12-23, one connection to each of 95 relays: 36 closed the filter with no kinds with `blocked:`, and with the four kinds 29 of these 36 sent an event (all 20 haven relays), 6 closed it and 1 said `rate-limited:`. Of the 59 others 54 sent an event, 4 `EOSE` alone, and 1 closed it. The kinds 0 and 10002 alone gave the same answers; the alias test needs more events to compare.
- **One handshake for TLS.** A boolean `ssl_valid` built from two separate operations flipped on 17,153 of 18,206 relays in the test corpus (measured). The `verify` result of one handshake replaces it. For `collect`, a certificate error is a connection failure: no session opens over an invalid certificate ([collect.md#dial-guard](collect.md#dial-guard)). The `ssl` check records the certificate facts; no AUTH and no NIP-66 publication is ever sent over an unverified certificate.
- **Address-level checks run on change.** `net` and `geo` run when an address is first seen by `dns` or `open`, and again when the database edition changes. A changed address in a `dns` check makes them run in the same round. The result goes to `ip_info`, keyed by (address, edition); an address that the database does not hold is `ok` with a row that has no value. A database that fails on an address gives `unknown` with reason `monitor` and no `ip_info` row, and the address is looked up again when a check sees it next. Without the database, the host gets `skip` with reason `no-database` with each of its `dns` checks. Its observation time for publication is the time of the latest `dns` check that returned the address; a host that is an IP address has no such check, and the time is that of the latest `open` that reached it.
- **Dependencies.** If `open` fails, `read` and `http` are `skip` with reason `dependency`; so is a check of the write probe, which opens its own connection, when that connection fails. `nip11` still runs (it is a separate HTTP request and tells why a relay is down). `stored` runs only after `write` is `ok`.
- **Not applicable.** `dns`, `ssl`, `net`, `geo` on overlay networks, `dns` on a host that is an IP address, and `ssl` on `ws`, are `skip` with reason `not-applicable`. Such an `ssl` row has port 0: a `ws` relay has no port of a handshake, and a `wss` relay of the same host and port keeps its own row.
- **NIP-11 fields used elsewhere.** `software`, `version`, `supported_nips` (shown as `declared_nips`, below), `pubkey`, `self`, `limitation.*` (`max_message_length`, `max_subscriptions`, `max_limit`, `max_event_tags`, `max_content_length`, `auth_required`, `payment_required`, `restricted_writes`, `min_pow_difficulty`, `created_at_lower_limit`, `created_at_upper_limit`), `retention` (the list of `{kinds, time, count}` entries as the relay states them), `attributes`, `tags`, `language_tags`, `payments_url`, `fees`. The relay document shows `limitation` and `retention` as the relay states them, beside what this installation measured ([api.md#res-relay](api.md#res-relay)): a declared retention of 30 days is a policy, and the removal statistics show it beside the `retention` count ([api.md#res-relay](api.md#res-relay)). Conformance errors are counted with the NIP-11 conformance rules v1 ([below](#nip11-rules)) and stored with `rule_version` in the `nip11` row. The census extracts once: the fields go with the document into `docs.facts`, and no reader parses the body or the rules again; the NIP-66 events, which the census builds itself, take `tags`, `language_tags` and `attributes`, which no relay document has, from the stored body by the same parser ([../../DECISIONS.md](../../DECISIONS.md), "The census extracts NIP-11 once"). The census is the only role that fetches NIP-11, from v0.5; collect reads `max_limit` and `max_message_length` from its rows and asks no relay for more ([collect.md#stated-limits](collect.md#stated-limits)). The run harnesses of v0.2 and v0.3 take the software family from the NIP-11 documents of the test corpus.
- <a id="nip11-rules"></a>**NIP-11 conformance rules v1.** Each rule adds one code to `conformance_errors`, at most once per field; the list is sorted; `rule_version` = 1. A key outside the fields below is never an error: NIP-11 lets a relay add fields. From v1.0 a changed rule is the next version, and stored rows keep their version; before v1.0 a change edits version 1 ([README.md#no-trail](README.md#no-trail)).

  | Code | Error when |
  |---|---|
  | `cors` | the answer has no `Access-Control-Allow-Origin` header (NIP-11: a relay MUST accept CORS requests) |
  | `type:<field>` | a field has the wrong JSON type: a string for `name`, `description`, `banner`, `icon`, `pubkey`, `self`, `contact`, `software`, `version`, `terms_of_service`, `payments_url`; an array of integers from 0 to 65535 for `supported_nips`; an object for `limitation` and `fees`; in `limitation`, an integer ≥ 0 for each number and a boolean for `auth_required`, `payment_required`, `restricted_writes`. `<field>` is the path, for example `type:limitation.max_limit` |
  | `hex:<field>` | `pubkey` or `self` is a string but not 64 lower-case hex characters |
  | `url:software` | `software` is a string that is not a URL with a scheme (NIP-11: "this MUST be a URL to the project's homepage") |
  | `legacy:<field>` | a field that an earlier NIP-11 text defined and today's text does not (`privacy_policy`, `posting_policy`, `relay_countries`, `language_tags`, `tags`, `attributes`, `retention`) has the wrong JSON type, or a `retention` entry whose `kinds` is not an array of integers from 0 to 65535 or two-integer ranges of them, or whose `time` or `count` is neither an integer ≥ 0 nor `null`. It is counted apart and never shown as an error of NIP-11: the relay follows a text that is no longer the NIP (read at `nostr-protocol/nips` `6de9d24`, 2026-12-16) |
  | `long:<field>` | `software`, `version`, `supported_nips` or `retention` takes more than 4,096 bytes as JSON (start value). NIP-11 has no such limit, so it is counted apart from the errors too: a body has up to 256 KiB, and the relay list reads the facts of every relay at once ([api.md#relay-facts](api.md#relay-facts)). A person sees no value of the field and this code, which says that the relay states one; the body in `docs` stays whole |

  A field with a `type:`, `hex:`, `legacy:` or `long:` code is stored as absent in the extracted fields, never guessed. `url:software` only counts: the field is a string and is kept as the relay states it, for `latest.nip11.software` and for the `s` tag ([nip66.md#layer-1](nip66.md#layer-1)).
- **Default set.** `open` and `read` from v0.3; `nip11`, `http`, `dns`, `ssl` from v0.5. `net` and `geo` turn on when the user gives the databases. `write`, `stored` and `retained` only with `write_probe = true`.
- **What the relay sees.** Every connection and HTTP request of a check carries the `User-Agent` of [identity](#identity), and counts in the connection budget and the per-address table of [pace](#pace).
- **A failure is never 0 ms.** A phase not reached has no `ms`.
- **Declared and tested NIPs.** `declared_nips` is the NIP-11 `supported_nips` of the latest `nip11` check: what the document says. It is often a copy of a template, and a static file on a proxy can serve it without the relay process. `tested_nips` holds the NIPs whose behaviour this installation saw: 11 (the latest `nip11` check is `ok`), 42 (an `AUTH` challenge in a `read` row of either writer in the last 30 days, start value, or a `write` `ok` with `after-auth`), 77 (relay class `nip77`: the probe completed a NIP-77 session, [collect.md#class](collect.md#class)). A filter on a NIP of `tested_nips` uses the tested value; a filter on any other NIP uses the declared value, and the surfaces say "declared".

Screens: [relay/check.txt](../../crates/bigbrotr/screens/relay/check.txt), [relay/check-down.txt](../../crates/bigbrotr/screens/relay/check-down.txt), [relay/check-tor.txt](../../crates/bigbrotr/screens/relay/check-tor.txt), [relay/check-alone.txt](../../crates/bigbrotr/screens/relay/check-alone.txt).

**One relay by hand.** `relay check` makes every check of the census on one relay once, whatever is due and in any state, also a blocked one, and prints one line of each: `open`, `read`, `write`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`, then `host`, whether the own network of this host works ([canary](#canary)), then the line "one-off check: printed, not stored". A check that did not run says why: `write` with `write_probe = false`; `net` and `geo` with no address database; with the probe on, the census still writes its one event a day and the check by hand writes none. After a canary that failed, or that asked nobody, a failure with no answer of the relay (an HTTP status, or an answer to the `REQ`) says nothing of it: it is "not known". For a relay on Tor the line `host` says also whether Tor reached a relay, this one or another: when this one and each other one that was asked are silent, its silence is "not known" too, and when no other one could be asked, the text says that it is not known whether Tor works. The `GET` and the handshake come 1 s after the open before, as in the CLI, not 20 s. Its connections count in the shared budget ([collect.md#limits](collect.md#limits)): 3 of the 12 of a `ws://` relay with the class probe that follows, 4 of a `wss://` one. A relay that answers over each address family that it was tried on, also with a refusal, shows that the network of this host works, so no other relay is asked. After an `open` that failed the probe of the canary goes to 3 relays of its pool, or more until it is settled, with 1 connection to each and a second one where a family is asked apart; a relay of the pool that is checked itself can so get 1 or 2 more. It asks a relay of the pool only while more is left than the last 5 of its live socket and the connections of the next probe of the census, 2, or 1 in a pool below 3: a person who checks one relay after the other takes neither. It asks no relay whose host the registry does not hold: no row counts its connections or keeps its pause for the next check. A check that could ask none of them says so.

Release: v0.3 (`open`, `read`), v0.5 (the other checks).

<a id="check-result"></a>
## The result of a check

One row per check per subject per round in `checks` (ClickHouse), never updated, never deleted, never re-dated. Key order `(type, method, host, relay, at)`, so a reader of the rows of one writer reads no row of the other; `relay = 0` for host-level and address-level rows. Two writers: the census, and from v0.3 collect, which writes one `open` row and one `read` row for each new connection it opens to a relay, and one `live` row per relay and 5-min bucket in which its sockets delivered ([life cycle](#health-evidence)).

| Field | What it holds |
|---|---|
| `type` | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`, and `live` (collect only) |
| `relay`, `host` | relay id (0 at host and address level), host id (always set) |
| `at` | start of the check, ms |
| `port` | `ssl`: the port of the handshake; 0 otherwise |
| `round`, `monitor`, `method` | round id: the number of the census round in the installation, counted from 1 and never reset, so round 1748 is the 1,748th round since the first start (0 in collect rows: the census assigns them to a round by `at`); vantage id of this installation; version of the check definition (from v1.0 raised when a probe changes; before v1.0 a change edits version 1): census definitions are numbered from 1 (`census-v1` = 1), collect definitions from 128 (`collect-v1` = 128) |
| `status` | `ok`, `fail`, `skip`, `unknown` |
| `reason` | closed list below; empty only with plain `ok` |
| `reason_text` | the raw text of the relay or the error, with URLs and addresses replaced by placeholders, at most 200 characters |
| `http_status` | the HTTP status when the reason is `http`, and the upgrade status for `http` checks |
| `ms` | duration of the phase; empty when not reached. `open`: TCP connect start to upgrade complete. A `read` row of collect: empty also when collect stopped reading the socket (a brake of its own) between the `REQ` and the answer, because the time of the answer is then not known |
| `dns_ms`, `tcp_ms`, `tls_ms`, `upgrade_ms` | `open`: the time of each phase; empty when not reached or not used (`dns_ms` for an IP literal or an overlay name, `tls_ms` for `ws`) |
| `family`, `ip` | v4 or v6, and the address used (`open`, `ssl`), the first A record (`dns`: the address of its `ptr`; empty without one) or the address looked up (`net`, `geo`: the key of `ip_info` with `ip_edition`) |
| `tcp_v4`, `tcp_v6` | `open` of the census: the TCP outcome of each family: `ok`, `not-tried` (the other family connected first), `timeout`, `port-closed`, `unreachable`, `monitor` (no route on this host); empty when the host has no address of that family |
| `cdn` | `open`: the provider when the address used is in the shipped CDN ranges ([pace](#pace)), empty otherwise |
| `host_sockets` | `open`: the sockets of this installation open to relays of the same host when the connection started |
| `retry_after`, `server`, `cf_mitigated`, `via` | `open` with an answer other than 101: those headers of the answer, each at most 64 characters; `server` also holds the `Server` header of `http` checks |
| `auth_challenge` | `read`: 1 when an `AUTH` challenge arrived on the connection; `write`: 1 when the result is the relay's answer after AUTH with the probe key, so its first answer was `auth-required` |
| `events` | `read`: events before `EOSE`; `live`: `EVENT` messages in the bucket |
| `last_at` | `live`: the last message or pong of the bucket (`at` is the first) |
| `doc`, `doc_norm` | `nip11`: sha256 of the raw body; sha256 without volatile fields |
| `conformance`, `rule_version` | `nip11`: the codes of the [conformance rules](#nip11-rules) for this answer, sorted, `cors` included, and the version of those rules; `[]` and 0 on a row of another type and on a `nip11` row with no document |
| `a`, `aaaa`, `cname`, `ns`, `ptr` | `dns`: sorted answers. `a`, `aaaa`, `ns`: in an `ok` row an empty list is "answered, no record". A host name that does not exist makes the check `fail` with reason `no-name` and `NXDOMAIN` in `reason_text`; an A, AAAA or NS query that fails (no answer within the timeout, `SERVFAIL`, `REFUSED`) with reason `dns` (`timeout` when the 5 s ran out) and the failed record types in `reason_text`; the lists of that row hold only the queries that answered. `cname`, `ptr`: `''` is "answered, no record" (also `NXDOMAIN`, and a `ptr` with no address to ask for); NULL is "the query failed", or for `ptr` "not asked", as the dial guard refuses the address; both leave the check `ok`: the one exception to the NULL rule of [data.md#census-tables](data.md#census-tables) |
| `cert`, `verify`, `tls_version` | `ssl`: fingerprint, verification result, protocol |
| `ip_edition` | `net`, `geo`: edition of the database used |
| `probe_event`, `probe_age_s` | `write`, `stored`, `retained`: probe event id, age of the event found |

Status meaning:

- `ok`: the check ran and succeeded. A value that is empty with `ok` means "ran, no such value" (an AAAA query answered with no record); NULL in `cname` or `ptr` is the one exception (above).
- `fail`: the check ran and the relay or host failed it. A reason is required.
- `skip`: the check did not run. A reason is required: `disabled`, `not-applicable`, `no-database`, `dependency`, `monitor` (a pace decision of the census, not relay evidence).
- `unknown`: the result cannot be held against the relay: the round failed the canary, or the fault is on the census side. Kept for diagnosis, never counted as relay evidence, never published. A collect row is written before its round is judged, so it keeps the status it was written with; a collect row whose `at` falls inside a round stored as `unknown` is never evidence, whatever its status ([canary](#canary)).

Collect rows (`open`, `read`, `live`) are evidence for the life cycle only. `relay_latest`, `open_success`, the latencies and publication read the census rows (`method` below 128); `relay_health_day.answered` counts the answered rounds of both writers ([data.md#census-derived](data.md#census-derived)).

Reason list (closed, versioned with `method`):

| Group | Values |
|---|---|
| connection | `timeout`, `no-name` (the host name does not exist, or has no address), `dns` (the resolver of this host gave no answer or an error), `port-closed` (TCP connection refused: nothing listens), `unreachable`, `tls`, `http`, `protocol` |
| relay answer (NIP-01 `OK` and `CLOSED` prefixes, as written; NIP-42 adds `auth-required`) | `auth-required`, `payment-required`, `pow`, `restricted`, `blocked`, `rate-limited`, `invalid`, `unsupported`, `duplicate`, `mute`, `error` |
| write probe | `missing`, `replaced`; `after-auth` as the qualifier of an `ok` write |
| not run | `disabled`, `not-applicable`, `no-database`, `dependency`, `monitor` |
| local | `blocked-address` (dial guard), `monitor` (census side) |

An unknown prefix from a relay is stored as `error` with the text in `reason_text`. `duplicate` on a write is `ok`.

Release: v0.3 (`open`, `read` and the reason list), v0.5 (the reasons of the other checks)

<a id="refused"></a>
**The `refused` class.** Some answers mean "this relay is alive and does not want this installation now". They form one class, `refused`, defined once in `core` and used by both roles:

| Answer | Stored as |
|---|---|
| HTTP 429 on the WebSocket upgrade ("slow down"), or a flat no: HTTP 401, 402, 403 or 451 | `open` `fail`, reason `http`, `http_status` that status |
| HTTP 503 on the upgrade **with** a `Retry-After` header (the relay says when to come back) | `open` `fail`, reason `http`, `http_status` 503, `retry_after` = the header value |
| `CLOSED` with `rate-limited:` | `read` `fail`, reason `rate-limited` |
| `CLOSED` with `blocked:` that answers the `read` `REQ`, or the live `REQ` of collect ([collect.md#backoff](collect.md#backoff), rule 8) | `read` `fail`, reason `blocked` |
| a `NOTICE` that contains `rate`, `limit` or `slow` and no other answer to the `REQ` | `read` `fail`, reason `rate-limited`, `reason_text` = `NOTICE` (the text itself is never stored or logged) |

HTTP 503 without `Retry-After` is not in the class. While this installation holds a socket to a relay of the same host, it is a `limited` round for at most 7 days after the relay's last answered round (the per-address caps of nginx answer so, [life cycle](#health-evidence)); otherwise it is a failed round like any failed connection, so a relay whose process is gone behind a proxy that answers 503 still becomes `down` and then `dormant`.

The stored row is the fact; the class is read from it. A round with a `refused` answer **never changes health**: it is neither answered nor failed ([life cycle](#health-evidence)), it never counts toward `down` or `dormant`, and it is never published. It sets the per-host pause of [collect.md#backoff](collect.md#backoff) (from `Retry-After`, or the millisecond parameter of `rate-limited`, NIP-01, at least 60 s, doubling up to 6 h), which collect and census both obey, because the common relay limits are per IP address. Why: a rate limit is the relay operator's polite "slow down", and the most common relay software sends it on the upgrade. khatru's default allows 1 new connection per 5 min per IP after a burst of 100 and answers HTTP 429 beyond it (`fiatjaf/khatru`, `policies/sane_defaults.go`). The crawler of the test corpus, at about one connection per 4.6 h, got HTTP 429 from 36 hosts, 503 from 41, 403 from 17, and a `rate-limited` text from 18 (measured, test corpus `nip66_rtt` logs). Read as failures, these relays would turn `down` and then `dormant` while they were up.

**Dial guard refusals.** A check that the dial guard refuses is `fail` with reason `blocked-address`. For `open` it counts as a failed round in the [life cycle](#life-cycle): the relay cannot be reached under the rules, so it goes `down` and then `dormant` like any unreachable relay. It is never published ([nip66.md#internal-model](nip66.md#internal-model)).

**Local faults.** These are census-side faults: status `unknown`, reason `monitor`. A SOCKS5 proxy that refuses the connection or fails itself ([collect.md#tor](collect.md#tor), "What the proxy answers"). An OS "network is unreachable" error (`ENETUNREACH`), which means the census host has no route for that family. Why: in the test corpus 70,203 rows of "network is unreachable" were recorded as relay failures (measured); they were almost certainly a missing IPv6 route on the monitor.

**Content-addressed documents.**

| Table | Key | What it holds |
|---|---|---|
| `docs` | sha256 of the raw NIP-11 body | the raw bytes, the first time seen, and `facts`: the fields that the census extracted from the body, as the keys of `latest.nip11` from `software` to `retention` ([api.md#res-relay](api.md#res-relay)), with the `rule_version` of the rules that made them. The census writes the row of a body again under newer rules (same sha256, bytes and first time; its `facts` and `rule_version`) when the `nip11` row with a document before it, of the same relay, has a lower `rule_version`: it extracts the stored body that this row names, so a volatile document stays one version. Each write of a stored body keeps its first time. The table keeps the row of the newest rules, so an older `nip11` row shows the facts of the newest rules beside its own codes. Global, not per relay: the 536 one-document hosts of the test corpus store each document once. Change detection uses `doc_norm`, a hash that drops `limitation.created_at_lower_limit` and `limitation.created_at_upper_limit`, which some relays recompute per request (3,784 distinct documents become 2,230 without them, measured). |
| `certs` | SHA-256 fingerprint of the DER | the DER bytes and parsed columns: subject CN, SAN list, issuer organisation, issuer CN, not before, not after, key type |
| `ip_info` | (address, database edition) | ASN, AS organisation, prefix, country, latitude, longitude, accuracy radius in km |

<a id="round-memory"></a>**What a round holds.** A round is stored at its end, so the bodies of its new documents and its certificates wait in memory: at most 8 MiB of them together (start value), a sixteenth of the memory of the census ([config.md#shares](config.md#shares)). The 1,701 documents that staging had on 30 December 2026 take 2.3 MB, and the round that brought the most of them 225 KB. A document that the relay had already takes nothing. Over the bound the heaviest goes out, whoever came first. Its weight is its bytes divided by the number of times that the check was asked, this one included, so 99 of 100 documents, which have less than 8 KB, always pass before the largest, and one that waits passes those of its size that came later. A check that goes out gets a row `skip` with reason `monitor` and the text "no room was left in this round, the next check asks again". It is no evidence: no health reads it, the document of the relay keeps the last result before it, and the next check of the relay makes it again. One line of the log says how many a round put out, and how often the one that waits longest was asked. The stored bodies that a round writes again under newer rules have the same bound, apart. A restart forgets who waited, and nothing else. Tests: `nip11::a_round_holds_what_fits`, `nip11::older_bodies_have_the_bound`.

No other check result is a document: DNS answers are sorted typed lists in the row (331,184 distinct DNS documents of the test corpus become 6,972 without the TTL and with sorted lists, measured).

The `checks` and `rounds` tables hold kept data from v0.3, with `open` and `read` rows of the census and of collect; the other check types add rows to the same tables at v0.5, and the `nip11` rows add two columns, `conformance` and `rule_version`, each with a default ([data.md#census-tables](data.md#census-tables)).

Release: v0.3 (`checks`, `rounds`, the reason list, the `refused` class, collect rows with `method = collect-v1`), v0.5 (`docs`, `certs`, `ip_info`).

<a id="canary"></a>
## A local fault is not a relay fault

Before a round counts, the census proves that its own network works. Without this, one hour without network on the census host would write false `down` periods into `relay_state_log`, which is kept data from v0.3. So the canary is part of the minimal loop.

- **Round.** A round is a slice of 5 min (start value), from `started` to `finished` of its `rounds` row. Each relay has its `open` + `read` check in every sixth round ([cadence](#cadence)); a collect connection row ([life cycle](#health-evidence)) belongs to the round whose slice holds its `at`, and a `live` row to every round whose slice overlaps `[at, last_at]`.
- **Vantage.** Each `rounds` row records where this installation measured from: `families` (the address families whose canary passed), `vantage` (the 2-character geohash of [nip66.md#announcement](nip66.md#announcement), empty when unknown or turned off) and `vantage_asn` (the AS number of the egress address from `asn_database`, empty without it or with `vantage` turned off). Every latency and every "unreachable" is a fact of this vantage. The egress address is the source address of a canary connection of the round, the IPv4 one when both families passed. It is never stored.
- **Canary relays.** A pool of 9 `active` relays with the largest share of answered census checks (fresh connections) in the last 7 days, on 9 different hosts, chosen again each day. Rounds answered only by a socket of collect do not count here: the probe makes fresh connections, and a relay that limits them would fail it. A share and not a count: a relay beside a live socket is checked every 2 h and another one every 30 min, and the probes of a pool relay are checks too. A relay with fewer than 84 checks, the 7 days at one in 2 h, has its answers divided by 84, so one with a few good checks comes after those that are proved. Lines of `seeds.txt` on other hosts fill a pool of fewer than 9: a relay that is its own canary would make each round `unknown` when it stops, and never be `down`. A probe asks no `blocked` relay, and leaves out a relay with no new connection left but those of its live socket ([collect.md#live-only](collect.md#live-only)), or whose host has none or is paused, for the next one: it never waits for a connection, as the rounds would wait with it. Each probe uses 3 of them in turn, so one canary relay gets 4 probes an hour and stays inside the budget of [pace](#pace). Until 7 days of rounds exist, 9 of the first 50 lines of `seeds.txt` (one URL per host), chosen by the installation value ([pace](#pace), rule 1), so new installations do not all probe the same 9 relays. In a build with no seed list the relays that `bigbrotr.toml` names take the place of its lines ([config.md#shares](config.md#shares)). `[census] canary = [URL, …]` sets the pool by hand, with clearnet relays only. Of a pool of fewer than 9 a probe asks a third first, and 1 at least, so that a relay gets at most 4 probes an hour here too, and has room for collect and for the probes in which another one does not answer. A pool of 1 or 2 has less room: 12 or 6 probes an hour for each relay. The NIP-11 `GET` of a relay of the pool, and a redirect that counts for it ([pace](#pace), rule 2), leaves its next probe the connections (1 in a pool of 1 or 2, else 2, one for each address family), and goes with a later check when that leaves none for it. Relays on one host are asked last, and one after the other: a probe holds one connection to a host at a time, so with a validation the census holds at most 2 ([pace](#pace), rule 2).
- **Canary probe.** `open` and `read` on 3 canary relays, and a fresh resolution of their host names by the system resolver. The probe passes when 2 of 3 relays answer and DNS answers. A probe that asks fewer passes with one answer, and asks one more relay while it has none, until two did not answer: then it fails. Why one is enough: an answer on a fresh connection needs a network that works, and one relay without an answer can have stopped. A probe that can ask no relay fails too: without a proof the round does not count, and its failed checks are made again (**Checks taken back**, below). The rows of a probe are census checks, in the round that starts with it, with the counters of a check ([collect.md#limits](collect.md#limits)); a relay that has its result there gets no second `open` + `read` check in that round, only the `nip11`, `http` and host checks that are due with it ([cadence](#cadence)). A relay that a probe asked twice, once per address family, answered when one of the two did; its `http` row is the `ok` one, and of two alike the first.
- **When.** At each round boundary: one probe ends a round and starts the next. When most dials to relays that were up fail, one more inside the round says whether the network takes new connections ([a broken path](collect.md#broken-path), [the pace](collect.md#learned-pace)); the round is `unknown` when it fails, because the network can be back before the round ends. The opens of every probe go before all others that wait for the pace, and those of the probe inside the round wait for no other connection of the census to the host. The probe starts 0 to 20 s after the boundary, by the installation value, and after the checks of the round: a NIP-11 `GET`, which goes 20 s after its `open`, can end after the boundary, and one with redirects up to about 2.5 min after it ([pace](#pace), rule 2). The results of a round are applied when the probe at its end has passed. The checks of a round come after the judgement of the round before, at least 60 s after the end of that round. When that probe failed, a failed check is stored `unknown` with reason `monitor` also in a round whose own probe passes, because the network can have come back between the check and the probe at the end.
- **Checks taken back.** A relay whose failed check in a round is `unknown` because a probe failed, the one at the start or the one at the end, is due again in the first round that a passed probe starts, before its next check point. During the fault it keeps its [cadence](#cadence): one more check in each round would tell nothing. When the mass-failure guard or a lost family took the check back, the relay waits for its next check point: no probe says that this fault is over, and a round of those relays alone can be too small for the guard. A new relay and a `dormant` one stay due in each round until one of their checks counts.
- **Tor.** A Tor that has no network takes each connection and then says nothing, or "host unreachable", as it does for a relay that is gone ([collect.md#tor](collect.md#tor), known limit), and a clearnet canary does not see it. So a round in which a Tor relay had `timeout` or `unreachable`, and no Tor relay gave any other result, asks 3 other Tor relays with its probe (start value): `active` ones that are not `down`, then Tor lines of `seeds.txt`, other ones each round. When none gives another result, or there is none to ask, the failed checks of Tor relays are `unknown` with reason `monitor` and the relays wait for their next check point; the clearnet relays are judged as in any round. The same holds for these failed checks in the round after it, as Tor can have come back in between. A round without such a silence asks no relay. The connections of collect to Tor relays that ended `timeout` or `unreachable` count only in a round at whose start Tor worked and in which a Tor relay gave another result, to the census or to collect.
- **Mass-failure guard.** If more than 50% of the relays that were `up` and had a round in this round fail it, the round is unknown even when the canary passed (start value). The guard needs at least 10 such relays (start value): in a round of one or two relays, one that stops is more than half of them, and it would never be `down`. Collect rows count here too: a local fault cuts collect's sockets as well. A `limited` round is not a failure here; a local fault that stops only new connections (a full connection table, no free file descriptor) leaves the sockets that deliver, so it moves no health either.
- **Unknown round.** If a canary probe or the guard fails, the round is `unknown`: the census stores its own `fail` rows as `unknown` with reason `monitor`, `ok` rows stay `ok`, no state or health change is applied, and nothing is published from it. collect's rows of that slice are already written and stay as they are; the census discards them by time, and the run of failed collect connections ends. The round row in `rounds` (round, monitor, started, finished, canary result, status `ok` or `unknown`) says so, and every later reader of `checks` as evidence applies the same rule from it.
- **Gaps.** A time with no `rounds` row (the census was stopped) judges nothing: collect rows written then are never evidence, because no round holds them.
- **Per family.** The canary runs over IPv4, and over IPv6 when the host has an IPv6 route. A connection over IPv6 says nothing of IPv4, so a family that no relay was asked over is asked of a relay that answered over the other one, on a second connection after the first has ended; a pool of 1 or 2 has no room for it. A family passes and fails by the rule of the probe: one answer passes, and two relays that do not answer fail it, so after one that did not another relay is asked over this family. One relay with a broken address record is no fault of this host. When a relay that has both families gives no connection over the one it was asked over, its check is `unknown`: it says nothing of the other family. When the IPv4 canary fails and the IPv6 one passes, the same rules hold with the families changed over. When the IPv6 canary fails and the IPv4 one passes, IPv6 connection failures are `unknown` with reason `monitor` (`tcp_v6 = monitor`), and relays reachable only over IPv6 keep their health. A dual-stack relay is judged on the family that answered ([life cycle](#health-evidence)).

```
2026-12-09T14:10:02Z WARN census round 1733: canary 0/3 reachable, DNS no answer
2026-12-09T14:10:02Z WARN round 1733 unknown · 318 relays not judged · nothing published
2026-12-09T14:15:01Z INFO census round 1734: canary 3/3 ok · resumed
```

Logs are text on a terminal and JSON when stderr is not a terminal.

Release: v0.3.

<a id="clock"></a>
### The clock of this host

Every time that this installation stores or signs is the clock of its host. A wrong clock is a local fault too, and the census finds it with the answers that it gets anyway:

- **The value of a host.** A NIP-11 answer names the time of its host in `Date`. The value is our time at the middle between the request and the head of the answer, less that `Date` (and less half a second, as `Date` drops the part of its second). An answer with `Age` is an older one that a cache kept and gives no value.
- **The offset** is the median over the hosts, with the last value of each: the hosts of the last 5 min, or the last 10 when these are fewer, none older than 7 h. With fewer than 10 hosts it is not known (start values). It is good to about 1 s. Why 10 hosts and the median: a host can have a wrong clock itself, and one that has says nothing here and is no fact that we publish. Why more than one round: a relay gives its document once in 6 h, so with fewer than 720 relays a round has fewer than 10 of them.
- **Where it stands.** `rounds.clock_offset_s` holds the offset at the end of each round, `clock_offset_s` of the census in `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)) and `bb_census_clock_offset_seconds` ([flow.md#metrics](flow.md#metrics)) the last one. Above 0 the clock of this host is ahead. Not known is `NULL`, `null` and no series.
- **Above 60 s, ahead or behind** (start value), nothing is signed for the network ([nip66.md#enable](nip66.md#enable), "The clock") and the alert `ClockOffset` fires ([flow.md#alerts](flow.md#alerts)). An offset that is not known stops nothing.
- **Once it is set right.** A clock that was ahead goes back. By more than 5 min before the start of the open round, the census drops that round as at a stop, and what the hosts said, and starts a round at the new time; it waits out a shorter step. No 30166 tells a check with a wrong time: those of a round with an offset above 60 s, and of the one after it, which can hold checks from before the change, give none, and a relay is announced after its next check.
- **The stored rows stay.** The arrival times and the check times of a wrong clock are not changed: `rounds.clock_offset_s` says which rounds they are, and the statistics of delays count them ([statistics.md#rules](statistics.md#rules), rule 9).

The census does not ask the kernel whether its clock is synchronised: a wrong time server looks right there.

Tests: `median_of_hosts` (9 hosts give no offset; 3 wrong ones among 30 change nothing; a clock that is set right is seen after one round, with few hosts once more than half of the last 10 said a time after it), `clock::offset_from_dates` (30 hosts that say a time 90 s behind ours, 3 of them a year more: the alert fires, is posted, and ends once the hosts agree with the clock), `own_events::no_signing_when_off`, `own_events::a_wrong_time_is_never_signed`, `own_events::signs_again_once_the_clock_is_set_back`, `probe::no_write_when_clock_off`.

Release: v0.5.

<a id="cadence"></a>
## Cadence

Not every fact changes at the same speed. Latency changes from minute to minute; a certificate every 60 to 90 days. There is one schedule and no configuration key for it: how often the census connects is a matter of politeness to relays and of how fast `down` is known, not of the size of the machine (the whole census is a few KB/s, [costs](#costs)).

| Check | Level | `active` · up | `active` · down | `dormant` | candidate | From |
|---|---|---|---|---|---|---|
| `open` + `read` | relay | every 30 min, on a fresh connection; every 2 h while the socket of collect delivers (below) | the stages of the retry ladder of [collect.md#backoff](collect.md#backoff) at their largest wait (below), only for relays that collect does not read; for the others, collect's connection rows are the rounds | once a day | the attempt ladder of [validation](#validation) | v0.3 |
| `nip11` | relay | 6 h (a `docs` row only on change); 2 intervals of the relay where that is longer | at the first answered round | with a dormant re-check that is answered | at validation | v0.5 |
| `http` | relay | 6 h (from the `open` of that round) | 6 h | with the dormant re-check | at validation | v0.5 |
| `dns`, `ssl` | host | 6 h | 6 h | with the dormant re-check | at validation | v0.5 |
| `net`, `geo` | address | on a new address or a new database edition | same | same | — | v0.5 |
| `write` + `stored` + `retained` | relay | once a day, if on ([write probe](#write-probe)) | — | — | — | v0.5 |

**An `active` · `down` relay.** Its interval is the largest wait of the stage of the retry ladder at its age: 15 min in the first hour, 1 h up to 24 h, then 6 h, at its fixed offset ([pace](#pace), rule 1). The age is the time since the newest row of its state log, the change into `down` or a later one; its failures are at least that old, so its stage is never a later one than collect's ladder. Why not the doubling of the first hour (2 s to 15 min): a relay has at most one check point in a round of 5 min, so a wait under a round is not possible; and the census's own checks need about 1 h of failures for `down` ([life cycle](#health-evidence)), so that hour has mostly passed when the relay becomes `down`.

**An `active` relay whose socket delivers.** Each round with a `live` row is answered without a check ([health evidence](#health-evidence)), so while every round since the last check of a relay has one, that of the check included, its next check comes after 2 h (start value), at an offset of the relay in the 2 h. Such a check decides no state: it measures the times of a fresh connection, the addresses and the certificate. The first round with no `live` row brings the 30 min back: the check at the next offset of the relay says whether a new connection is answered. A round that is stored `unknown` with no `live` row does the same. What it saves: a relay that delivers gets 16 connections of the census a day in place of 52.

**Unblocked.** The user waits for the first check after `relay unblock`, so it does not wait for a round: every 30 s (start value) the open round reads the relays that a user unblocked since it began, and checks each at once, with the turn and the budget of its host as any other. Its rows are of that round, so its state is known once the round is judged.

All intervals are start values; the 7-day run of v1.0 sets the `open` + `read` interval from the run lengths of failures. A host-level check runs at the fastest cadence any relay of that host needs. The 6 h of `nip11`, `http`, `dns` and `ssl` are intervals at a fixed offset of the relay, the host, or the host and its port, so that the checks of all hosts are spread over them: a subject that has no row in the current interval is due with the next check of one of its relays. A `skip` takes the turn of the interval. An `unknown` does not, nor does an `open`, a `nip11` or an `ssl` with `skip` and reason `monitor`: this installation held it back, so it is due with the next check. The host checks of a `down` relay that collect reads go on in the same way, though the census does not open it: an expired certificate is often the reason why it is `down`. A relay whose host is paused after a `refused` answer gets `skip` with reason `monitor` until the pause ends. A relay under the 403 rule ([refusals](#refusals)) is checked once a day, like a `dormant` relay.

Why 30 min and not every round: for the relays that collect reads, collect's live socket gives the fast signal for free ([life cycle](#health-evidence)); a fresh connection every 5 min would cost each relay 288 connections a day per installation, exactly khatru's refill rate of 1 new connection per 5 min per IP, so every reconnect of collect would then spend the relay's burst. The crawler of the test corpus connected about once per 4.6 h, and nostr.watch re-checks a healthy relay when its result is 1 day old (measured on the test corpus; the relaymon configuration of nostr.watch).

Release: v0.3 (`open` + `read`), v0.5 (the other checks).

<a id="pace"></a>
## Pace per host and per address

The census never probes the relays of one host together, and never puts one machine under load. Its connections and collect's go to the same relays from the same address, so both roles count in the same limits.

1. **Spread.** Each relay has a fixed offset in the 30-min interval (on a host with a longer interval the host has one, [the part of the census](#host-part)): `hash(installation value, relay id) mod 30 min`, and its check starts at that point of its round, not at the round start. Fifty real relays on one host spread over the interval. The installation value is the 64-bit `system_identifier` of the installation's PostgreSQL cluster (`pg_control_system()`; measured: the role of the installation may read it), read once at the start of the census: it differs between installations and stays the same across restarts. Why: with the relay id alone, every installation with the same seed list opens its check of one relay in the same seconds of each interval, because rounds end at multiples of 5 min of the clock; each installation is inside its budget, and their sum has none.
2. **Per relay and per host: the shared budget.** Every census connection and HTTP request counts in the connection budget of [collect.md#limits](collect.md#limits), together with collect's: 12 new connections per relay, one back each 5 min, and 60 per host, one back each minute, for all roles together (start values; the 7-day run of v1.0 sets the final values). A relay that answers gets at most 3 an hour from the census: two checks and one NIP-11 `GET` (the write probe, when it is on, adds 3 in one hour of the day, a relay of the canary pool gets its probes too, and a `GET` that is redirected adds one for each redirect). Of the 60 of a host the census takes at most its own part ([the part of the census](#host-part)). A `refused` answer always wins over the budget: the host pause applies whatever budget is left. Inside the budget the census keeps at most 2 connections to one host at the same time. Its connections to a host go in turns, at least 20 s from the end of one turn to the start of the next (start values): a turn is one connection, or the two that a comparison of the alias test opens together, and the `GET` of a check is a turn of its own. So is each redirect of the `GET`: a turn of the host that it leads to, with the pause and the budget of that host at that time. A redirect counts for the relay whose URL it leads to; for another URL it counts for the relay of the check, or on another host for the relay of that host with the lowest id. To another host it goes only while the relay that it counts for has more than 6 of its connections left, and that host more than 30 (start values), so relays that redirect there leave the live sockets their part, 6 to a relay and 30 to a host ([collect.md#limits](collect.md#limits)). A redirect with no room is late: the check writes no `nip11` row but a `debug` line of the log, and the next check of the relay makes the `GET` again. A redirect is late too when its turn comes 2 min or more after the end of the round (start value), so a host to which many relays redirect does not hold the round; a check that starts at that end needs up to 100 s for its `open`, its `GET` and three redirects. Why 20 s: collect reads the counts of the others every 10 s, so at most one turn falls between two of its reads, also when a read comes up to 10 s late, and collect knows the most that can still come ([collect.md#limits](collect.md#limits)). The handshake of an `ssl` check, one in 6 h for a port of a host, is a turn of its own too, late after the same 2 min, and counts for the relay whose check made it due; with no room in the shared budget it writes no row, and the next check of a relay of the host makes it. The CLI keeps 1 s. Host names are compared in lower case after the URL rules.
3. **Per resolved address: the one table.** The census uses the per-address table of [collect.md#limits](collect.md#limits): its connection opens count in the opens per second of an address, and its short check connections count in the other sockets of that address (census 4, collect 12). An address inside the published CDN ranges is exempt from the per-address socket cap; every other rule still holds. The ranges are one small file shipped in the release, `config/cdn-ranges.txt`, built by `gates/seeds/` from the address lists that CDN providers publish (Cloudflare first), refreshed with the seed list before each release and checked for age by the same release check ([seed list](#seeds)). No ASN database and no file from the user is needed. Why the exemption: thousands of unrelated hosts share CDN addresses (3,993 URLs of the test corpus on Cloudflare, measured). Why the cap: one non-CDN address of the test corpus carries 52 host names and 1,522 URLs, another 20 hosts and 288 URLs; 8 addresses carry 10 or more hosts (measured, test corpus `nip66_dns`).
4. **Refusals.** A `refused` answer ([check result](#refused)) pauses the whole host for both roles ([collect.md#backoff](collect.md#backoff)). The relays of a paused host get `skip` with reason `monitor` until the pause ends; no health changes.
5. **Parallel checks per network:** clearnet 200, tor 20, i2p 10, loki 10 (start values). The 20 of Tor are for the whole census: its rounds, the write probe, the canary and validation, which takes at most 10 of them, share one proxy. At most 20 of them are NIP-11 `GET`s (start value): the turns of rule 6 go in no order, and more of them would hold up the `open`s, which are late once their round ends.
6. **New connections of the host.** Every open of the census, for a check or for a validation attempt, waits for its turn in the census part of `[resources] new_connections_per_second` ([config.md#resources](config.md#resources)): one open every ⌈4,000 / value⌉ ms over all addresses, 200 ms at the default 20, or more where the network carries less ([collect.md#learned-pace](collect.md#learned-pace)). A host name with both address families takes two turns. The wait is no part of the open timeout or of `ms`, and a check that waits is late, never failed: when its round ends before its turn (for a `GET` and a TLS handshake 2 min after the round), it makes no connection, the budget gets it back, and it is due in the next round. Of the relays that are due at once the one whose last check is the oldest goes first, so at a pace that carries fewer checks than are due each relay has its turn. So a low pace makes no round longer; at 1 connection a second the last of 200 checks would wait 13 min, and the probe that can raise the pace would come after it. Its row keeps the `at` of its start, the instant of its count in the shared budget, so the connections counted from `checks` are those of the budget, but for the redirects of a `GET`, and a `GET` whose redirect was late, which have no row. Without this pace a round would start its 200 parallel checks in one second.

<a id="host-part"></a>**The part of the census.** On a [host of the user](collect.md#own-hosts) the checks of the `active` relays have no part and keep their 30 min, and the whole part is for the rest. On every other host, of the 60 new connections that a host gets back in an hour the census has a part: 10 where collect runs, 50 where it does not (start values). collect runs unless every kind of the configuration is `skip` (the monitor-only installation, [scope](#scope)); the census and `relay show` read that from the file. With collect the 60 of an hour are 30 for its live sockets, 20 for its history and 10 for the census, so on a host with many relays a live socket that drops still finds a new connection. Without collect the 10 beside the part are for the CLI. The rules:

- **Active relays first.** The checks of the `active` relays of a host are planned at no more than 8/10 of the part: one connection for each check and one for each `GET` ([cadence](#cadence)). Their interval is the smallest multiple of 30 min that does it; from 3 h on a `GET` goes with every second check, so from there it is ⌈3 × relays ÷ (0.8 × part)⌉ × 30 min. One function of `core` computes it, for the census and for `relay show`, which prints an interval that the host lengthened. The plan does not count on live sockets: a relay whose socket delivers takes less than its part of the plan, and no host is over its part when all its sockets drop.

  | `active` relays on the host | With collect | Monitor only |
  |---|---|---|
  | 1 to 3 | 30 min | 30 min |
  | 5 | 60 min | 30 min |
  | 10 | 2 h | 30 min |
  | 20 | 4 h | 60 min |
  | 40 | 7.5 h | 90 min |
  | 53 | 10 h | 2 h |
  | 100 | 19 h | 4 h |
  | 1,000 | 187.5 h | 37.5 h |

- **One line per host.** At an interval of 30 min each relay keeps its own offset (rule 1). Above it the host has a check point every interval ÷ relays, moved by the offset `hash(installation value, host)`, and at each point the census checks the `active` relay whose last check is the oldest; a relay with no check yet goes first. So no hour gets more checks than another, and nothing jumps when relays join or leave the host. A `down` relay stands in the line once the step of its ladder has passed, and a relay whose socket delivers once its last check is 2 h old, so neither is checked more often than the others. The last checks are read from the record at a start, of 16 days at most, so a restart begins no line again.
- **The rest is for everything else.** What the plan of the active relays leaves of the part, at least 2/10 of it, goes to the re-checks of `dormant` relays, validation, the alias test, the `ssl` check and the write probe, by turns when more than one of them waits: the one whose last turn is the oldest goes first, and of the `dormant` relays the one whose last check is the oldest. A redirect of a NIP-11 `GET` is not in the plan: it counts in the rest of the host that it leads to, by turns with the others there and only when it opens a connection (test `a_redirect_with_no_room_takes_no_part`), and so does a `GET` that is made again because its redirect was late. One of them is open at a time on a host, with all its connections, and the others wait at most 15 min for one that asks no more. One starts only while their connections in this hour are fewer than the rest, and all those of the census fewer than its part. One that has started ends, so an hour can pass the part by the end of one of them. So neither `dormant` relays nor candidates take the room of an `active` relay. The probes of the [canary](#canary), 4 an hour to each of 9 hosts, are outside the part, and so are the connections to the relays that take the own events ([nip66.md#own-events](nip66.md#own-events)): the 60 of all roles hold for them.
- **No room.** A check with no room is late and stays first in the line. A validation pass takes the oldest due candidates of the hosts that have room, so the candidates of a full host hold up no other host.
- The census counts its part in its memory, so a restart begins the count of the hour again. The 60 of all roles are counted in PostgreSQL and hold through a restart.

A model of these rules, with a `GET` at every second check at each interval, which takes more room than the plan above (20 days of one host, each size from 1 to 76 `active` relays with collect and to 139 without, with 0, 20 and 100 `dormant` ones, with and without candidates that never end) agrees with the rule: a check with no room goes in the next hour, so two checks of an `active` relay are at most the interval + 1 h apart. That holds too on a host that grows to 50 relays while its candidates are validated, and a new relay gets its first check within 1 h. A `dormant` relay gets its re-check each day; with 100 of them on a host with collect every 2 days, and every 4 to 5 days while candidates wait too (without collect at most 1.5 days). The clearnet URLs of the test corpus as candidates, at most 50 a host and each live one a relay of its own: 6,685 of 17,745 are validated after 2 h and 16,146 after 24 h; with a pass that also takes candidates with no room, 3,018 after 2 h.

What it costs: from the census checks alone `down` comes after 3 failed checks, so after 8 to 12 h on a host with 20 relays, and a host with hundreds of relays has no useful health from them. Where collect reads the relay, its socket and its reconnects give the signal in about 20 min ([health evidence](#health-evidence)). A relay with an interval above 2 h gets a 30166 only while collect holds a live socket to it ([nip66.md#cadence](nip66.md#cadence)). How many hosts carry many relays that are not aliases is not measured: of the 1,449 hosts of the test corpus with a URL that answered a read, 926 have one such URL and 275 have 20 or more (measured), and many of these are generated paths, which the [alias test](#alias-test) removes.

Round load with no live socket: each 5-min round checks about one sixth of the relays: 300 answering relays × 1 s / 200 + 330 silent relays × 10 s / 200 ≈ 18 s (estimate, at 1,800 answering and 2,000 silent relays). At the default pace of the host the opens take longer than the answers: 630 checks and 25 NIP-11 `GET`s × 1.31 turns × 200 ms ≈ 172 s of the 300 s (estimate).

Release: v0.3 (spread, the shared budget and table, refusals, the pace of the host), v0.5 (the part of the census, overlay networks).

<a id="write-probe"></a>
## The write probe

The only way to know whether a relay accepts, stores and keeps an event from an unknown honest key. Off by default: `[census] write_probe = true` turns it on. An `OK` does not prove storage: in the test corpus the ephemeral probe was read back on 48% of strfry relays and on 0% of chorus relays (measured), because strfry keeps ephemeral events for 300 s and chorus never stores them. It measured the software.

One probe a day (start value), on three connections. It reads the event of the day before, writes the new one, which replaces it, and reads that one. So each event gives three facts, the third one a day after the others:

| Order | Fact | `type` | How | Result |
|---|---|---|---|---|
| 1 | accepted | `write` | Send the new probe event; wait for `OK` | `ok` (`OK true`, also `duplicate:`); `fail` with the prefix |
| 2 | stored | `stored` | After `OK true`, on a **second** connection: `["REQ", s1, {"ids":[<new id>]}]`; if absent, once more after 2 s, on the same connection, authenticated when the relay sent a challenge ("Read-backs" below) | `ok`; `fail` `missing`; `skip` `not-applicable` for an empty answer after an `after-auth` write; `skip` `dependency` if the read itself failed |
| 3 | retained | `retained` | At the start of the next probe, about 24 h after the write: `["REQ", s2, {"ids":[<its id>]}]`; if absent, `["REQ", s3, {"kinds":[30078], "authors":[<probe key>], "#d":["nip66-probe"]}]`, on a new connection, authenticated by the same rule | `ok` with `probe_age_s` = now − `created_at` of the event found; `fail` `missing` (id and address gone); `fail` `replaced` (the address holds another id); `skip` `not-applicable` for two empty answers after an `after-auth` write; `skip` `dependency` if the read itself failed |

**How the facts are read.** Relays differ in the time from an `OK` to the moment when readers find the event, so `stored` alone does not say what the relay keeps:

| `stored` | `retained` of the same event | What a surface says |
|---|---|---|
| `ok` | not read yet | "stored" |
| `ok` | `ok` | "stored, kept 24 h" (the time is `probe_age_s`) |
| `ok` | `missing` | "stored, gone after 24 h" |
| `missing` | not read yet | "not readable yet" |
| `missing` | `ok` | "stored, readable late" |
| `missing` | `missing` | "accepted, not readable after 24 h" |

No surface says that a relay "does not store" an event: a `missing` says what this installation could read, not what the relay has on its disk.

Why a second connection: a relay can answer from a per-connection cache, or deliver to live subscribers without storing. Why `retained` comes before the next write: the new event replaces the old one. Why once a day: acceptance, storage and retention change rarely, and each write is an event of a stranger on somebody's relay.

The event:

```json
{
  "kind": 30078,
  "pubkey": "<probe key of this installation>",
  "created_at": 1796825112,
  "tags": [["d", "nip66-probe"], ["expiration", "1797084312"]],
  "content": "BigBrotr write probe. One event, replaced every day. How BigBrotr reads relays: https://bigbrotr.com/operators"
}
```

- **Kind 30078** (NIP-78, addressable, registered): each write replaces the previous one for (key, kind, `d`). No dedicated kind: what a relay answers to an unknown key depends little on the kind. On 300 active relays of the NIP-66 feed, one per host, a new key was accepted, with or without AUTH, on 84 relays with kind 30078, on 80 with an unregistered addressable kind and on 80 with kind 1; 164, 170 and 173 relays answered `blocked:` or `restricted:` (measured 2026-12-13, the study of #953).
- **Once a day.** One `d` tag, so 1 write per relay per day, and at most 1 stored event per relay per probe key, ever. The probe of a relay has a fixed time of the day, which follows from the installation and the relay as its check points do ([pace](#pace)), so a restart moves none. It starts in the 6 h from that time (start value) or not that day: a pause of the host or a full budget can hold it that long. A probe whose time came before the census started is not made, so a restart never writes twice in one day. The next probe of a relay reads what it needs of the ones before (the event to read again, a run of refusals) from their `checks` rows of the last 4 weeks. The content names no other key of the installation.
- **Expiration.** `created_at` + 3 days. The retention read comes before expiry, so a missing event is a real deletion. The tag is added only when the relay's NIP-11 declares NIP-40 (NIP-40: clients SHOULD NOT send expiration events to relays that do not support it). 13,779 of 16,046 relays declare NIP-40 (measured). Relays without NIP-40 keep one event until it is replaced. The tag does not cost the event: on 84 relays that list NIP-40, took both events of a new key (one with a tag 3 h ahead, one without) and answered the read 1 h later, 80 served both, 4 neither, and none only the one without the tag (measured 2026-12-14, the `tools/longrun` job `probe-keep`, study #1190). So a `retained` `missing` on such a relay is a deletion, not the probe's own tag. The two relays that drop each 10166 and 30166 with the tag and keep them without it ([nip66.md#expiration](nip66.md#expiration)) answer `blocked` to the probe event, so the probe has no event to read there. A tag 3 days ahead, read at about 24 h, is not measured. A `retained` read that comes at or after the `expiration` of the event it reads (the census was stopped, or the relay was paused) is `skip` with the reason `not-applicable`, never `missing`: the relay did what the tag asks.
- **No NIP-09 deletion.** A kind 5 event is itself stored for ever and doubles the footprint.

**The probe key.** The probe signs with `probe_key`, never with `identity_key` ([keys](#keys)). The user makes it with `bigbrotr key new probe` when turning the probe on; with `write_probe = true` and no key file, census does not start (exit 2) and prints that command. A kind 0 for the probe key says only "BigBrotr write probe" with the operators page, never names the identity key, and goes only to `[census.publish] relays` while NIP-66 publication is on, with the own events of that publication and only on change: a probed relay gets the probe events and nothing else, and no relay that the installer did not list gets an event (P12). With no publication there is no kind 0: the probe event names the operators page in its content. Why stable: it measures "an unknown but honest key"; allow-list and web-of-trust relays answer `restricted` or `blocked`, which is the correct public fact; operators can identify, allow or block it. Why not the identity key: relays that allow-list known monitors would answer "open", which is false for the public.

**AUTH, payment, PoW.**

- `auth-required` on `EVENT`: stored. The census then authenticates with the probe key (NIP-42), never with the identity key, and retries once. The second answer is the result, with `after-auth` in `reason` when it is `ok`. Storage keeps both answers. NIP-78 says relays SHOULD require AUTH for kind 30078, so an `auth-required` from the probe alone never sets the NIP-66 requirement `auth` ([nip66.md#layer-1](nip66.md#layer-1)). Few relays follow that rule: of the 48 relays that answered `auth-required` to kind 30078, 45 answered the same to kind 1 and 3 only to kind 30078; after AUTH the write was accepted on 6 (measured, the same run).
- **Read-backs.** Kind 30078 is in the `restricted` set of [collect.md#restricted](collect.md#restricted): NIP-78 says relays SHOULD serve it only to its authenticated author, so an anonymous empty answer proves nothing. When the write needed AUTH (`after-auth`), or the relay's NIP-11 lists NIP-42 in `supported_nips`, both read-backs (`stored` and `retained`) are made for an authenticated reader. The first request is anonymous, and an answer with the event is `ok`. After an answer without it the probe waits for an `AUTH` challenge, 2 s at most, authenticates with the probe key, which is the author, and asks once more. On any other relay it authenticates in the same way when a challenge is there already. An `AUTH` that the relay does not accept is `skip` `dependency`: nothing was read. An empty read-back after an `after-auth` write is `skip` with reason `not-applicable`, never `missing`: the relay may serve the kind only on terms the probe cannot see. An empty read-back after a write that needed no AUTH is `missing`. A relay that sends no `AUTH` challenge on the read-back connection cannot be authenticated to: that read-back is anonymous, and the same two rules judge its empty answer. The probe never answers AUTH with the identity key. Measured on the same run: after an `after-auth` write (6 relays) the anonymous read-back found the event on 1 relay and the authenticated one on 4 more, and 1 relay did not answer the `AUTH` of the read-back connection (`skip`); of the 33 relays that list NIP-42 and took the write without AUTH, 22 sent no challenge on the read-back connection before its answer, or within 2 s of an answer without the event, and AUTH changed no answer on the other 11. After a write without AUTH (78 relays) the anonymous read-back found the event on 71, got no `EOSE` or a `CLOSED` on 4 (`skip` `dependency`) and an empty `EOSE` on 3 (`missing`; 2 of 76 for kind 1); none of these 7 sent a challenge.
- `payment-required`: never paid; stored as the result.
- `pow`: never mined; stored with the difficulty from the message or from NIP-11 `min_pow_difficulty` in `reason_text`. PoW write probes are a later row (trigger: a user asks for writability on PoW relays).

**Limits.**

- At most 1 write per relay per day.
- Only on `active` relays with health `up`. Never on `dormant`, `alias` or `blocked` relays, and never on a relay that refuses this installation.
- After 3 writes in a row that a relay refused with the same fixed prefix (`blocked`, `restricted`, `payment-required`, `pow`, or `auth-required` after AUTH), one probe a week on that relay (start value), at the same time of the day, until a write gets another answer. Why: 164 of 300 relays answered `blocked:` or `restricted:` to kind 30078 from a new key (measured, the study of #953), and without this rule each of them gets a refused write a day for ever from each installation that probes. What the 30166 of such a relay carries is rule G4 ([nip66.md#rules](nip66.md#rules)).
- No probe event is signed while the clock of the host is off by more than 60 s ([clock](#clock)): the probe has a `write` row `skip` with reason `monitor`, and the read-backs wait, as the AUTH that one may need states the time too.
- A `refused` answer to a write or a read-back also pauses the host ([check result](#refused)).
- At 1,500 relays: 1,500 writes per day and about 3,000 short reads (estimate: each write with 2 reads on their own connections).

**What cannot be known.**

- Whether others can read the event. The relay may serve it only to this address, or only to the authenticated author (a shadow ban).
- Whether other kinds, keys, sizes or contents get the same treatment. Retention can depend on kind, key reputation and payment.
- The real storage. "Present" may come from a cache or from one replica of a cluster. "Missing" may be another replica behind a load balancer, a reset, a purge, a retention policy, or a relay that keeps only the newest version of an addressable event (which is correct).
- Retention between reads: only the bound "kept at least 24 h". A `missing` does not say when the event went.
- Retention beyond 24 h: the next write replaces the event.

Release: v0.5.

<a id="networks"></a>
## Networks

Overlay networks go through a SOCKS5 proxy in a container next to BigBrotr. The dial guard never sends an overlay name to public DNS. An overlay name authenticates and encrypts the connection by itself, so `ws` needs no TLS there. A `wss` URL on an overlay name is dialled as declared: TLS runs inside the proxy connection with the normal certificate checks for that name, and a certificate that does not verify fails `open` with reason `tls`, as it does for clients ([collect.md#dial-guard](collect.md#dial-guard)).

| Network | Proxy | Open timeout (start value) | Parallel checks (start value) | Checks | Release |
|---|---|---|---|---|---|
| clearnet | none | 10 s | 200 | all | v0.1 (collect), v0.3 (census) |
| tor | `socks5h://tor:9050` (`BIGBROTR_TOR_PROXY`) | 30 s | 20 | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http` | v0.5 |
| i2p | `socks5h://i2pd:4447` | 45 s | 10 | as tor | later row |
| loki | `socks5h://lokinet:1080` | 30 s | 10 | as tor | later row |

Timeouts are the values of the crawler of the test corpus; parallelism values are start values. `dns`, `ssl`, `net` and `geo` have no meaning behind a proxy (no public address, usually no certificate): `skip` with reason `not-applicable`.

- **Tor off by default.** `networks = ["clearnet", "tor"]` in `[collect]` turns it on, for the checks and for `relay add`; `config env` then gives the `tor` service `scale: 1` ([deploy.md#services](deploy.md#services), [config.md](config.md)); the file that `init` writes carries this line as a comment. `.onion` candidates are recorded anyway, and stay due with no attempt, so turning Tor on later validates them at once. A `.onion` relay of the registry with Tor off, as after a time with it on, is not dialled: at its check points each of its checks is `skip` with reason `not-applicable`, and its state and health stay.
- **Proxy down.** A proxy that does not accept the connection, or fails itself ([collect.md#tor](collect.md#tor), "What the proxy answers"), is a local fault (`unknown`, reason `monitor`); `bigbrotr doctor` names the missing Compose profile.
- **I2P and Lokinet** are a later row. Trigger: a measurable population (the NIP-66 feed today has 5 Tor, 0 I2P and 0 Lokinet relays, measured 2026-12). The URL rules already validate their names, so their candidates are recorded from v0.3.

Open: Lokinet is a network tunnel with its own DNS, not a SOCKS5 proxy; the container may need its own SOCKS server (not verified).

Release: v0.5 (Tor), later row (I2P, Lokinet).

<a id="geo"></a>
## Geolocation and ASN

BigBrotr does not ship or download geolocation databases. The `geo` and `net` checks run only when the user gives files in MaxMind DB format (`.mmdb`, used by several providers). `geo_database` is a **city** file: a country file has no place, so no relay gets a point on the map and no event a `g` tag. `config check` reads the first addresses of the file and warns (`geo-places`, exit 0) when none has a latitude and a longitude; a file that it cannot read is the census's to say. Test: `outward::geo_file_with_no_place`.

Put the files into a folder of their own, for example `geo/` of the install folder with `geo_database = "geo/city.mmdb"`: a path that does not start with `/` is one of the install folder. `config env` mounts that folder, not the file, read-only at the same path into the census, so the census reads a file that you replace, and no container is made again. It refuses (exit 2) a folder that holds other files of a service: the install folder itself, `secrets/`, `deploy/`, the data of the engines, a folder that the image or Compose uses, and a path with `..`. Test: `deploy::config_env_refuses_before_it_writes`.

```toml
[census]
geo_database = "/var/lib/bigbrotr/geo/city.mmdb"      # geo check, a city file; empty = skipped
asn_database = "/var/lib/bigbrotr/geo/asn.mmdb"       # net check; empty = skipped
```

- The edition is read from the file's metadata (`database_type` and `build_epoch`) and stored with each `ip_info` row, as `<database_type> <day of build_epoch>`: `DBIP-Country-Lite 2026-12-01`. The file is read again when its modification time changes; a file that cannot be read is said once in the log, and the edition read before stays in use. One that the census may not open is tried again in each round, as a change of its permissions does not change its time. **Old database.** When `build_epoch` of a file is more than 60 days old (start value), `bigbrotr doctor` and `config check` warn `geo database <file> is <N> days old` (a warning, exit 0), and `status` repeats it on its `census` line; the checks go on with the old file. This is the one place of the rule ([cli.md#doctor](cli.md#doctor) reads it).
- Stored: country, latitude and longitude as the database gives them, accuracy radius, ASN, AS organisation, prefix. Not stored: city, region, postal code, time zone, continent (false precision or derived from country).
- Published: only a geohash whose cell, measured by its diagonal at the equator, is not smaller than the accuracy radius (20 km → precision 4, 200 km → 3, 1,000 km → 2), at most 4: a region, never a house. IP accuracy is 20 km for most relays and 200-1,000 km for 3,289 relays (measured). Precision 9 (5 m) is false precision. Without an accuracy radius in the file nobody measured how far the place is off, so the precision is 2. See [nip66.md#layer-1](nip66.md#layer-1).
- **CDN addresses.** For an address in the shipped CDN ranges (`config/cdn-ranges.txt`, [pace](#pace)) the geo database gives the anycast or registered place of the edge, not the place of the relay. The `geo` and `net` rows keep what the databases say (storage first), and `ip_info.cdn` names the provider. Every surface and every publication then reads: country "behind CDN <provider>" (`country: null`, `cdn: "<provider>"` in the API), no `g` tag and no country label, and the ASN with the label "edge network". The map shows these relays in one group outside the map ([web.md#map](web.md#map)). The test corpus has 3,993 URLs on Cloudflare addresses (measured). The same holds for the edge of a tunnel (Cloudflare Tunnel, ngrok), whose addresses are in the same file. A dual-stack relay whose two addresses give two places shows the place of the address that `open` used, with the family.

| Geohash precision | Cell (about) |
|---|---|
| 2 | 1,250 × 625 km |
| 3 | 156 × 156 km |
| 4 | 39 × 20 km |
| 9 | 5 × 5 m |

Release: v0.5.

<a id="keys"></a>
## Keys

An installation has at most three Nostr keys. None is the user's personal key. This section is the one place that says what each key is for; the rules for loading a secret file are in [security.md#secrets](security.md#secrets), the Compose wiring in [deploy.md#secrets](deploy.md#secrets).

| Key | File | Made by | Used for | Never used for |
|---|---|---|---|---|
| `identity_key` | `BIGBROTR_IDENTITY_KEY_FILE` | `init` (from v0.3; used from v0.4, when `export` signs `MANIFEST.sig` with it, [data.md#export](data.md#export); by the roles from v0.5); `bigbrotr key new identity`; `bigbrotr key import identity <file>` | the installation's one name on the network: it answers NIP-42 for collect reads when `[collect] auth = "on"` ([collect.md#auth](collect.md#auth)), and signs the NIP-66 kinds 30166, 10166, 10002 and the kind 0 when `[census.publish] enabled = true` ([nip66.md#enable](nip66.md#enable)) | the write probe |
| `probe_key` | `BIGBROTR_PROBE_KEY_FILE` | `bigbrotr key new probe`, when the user turns `write_probe` on | the write probe events, their kind 0, and NIP-42 for probe writes only ([write probe](#write-probe)) | NIP-66, collect AUTH |
| `nip85_key` | `BIGBROTR_NIP85_KEY_FILE` | `bigbrotr key new nip85`, when the user turns NIP-85 publication on (v0.10) | read by maintain only: the secret from which the service key of each view is derived; the derived key signs the NIP-85 assertions, their deletions and the kind 0 ([nip85.md#service-key](nip85.md#service-key)) | signing anything itself; NIP-66, AUTH, the write probe |

- **Override for publishing.** `[census.publish] key_file` names another key file that signs the NIP-66 events in place of `identity_key`, for a user who already runs a public monitor key. AUTH still uses `identity_key`.
- **One rule of separation.** The probe key is never the identity key, and never the key of `key_file`. Both roles check it at start, and `config check` reports it as an error (exit 2). Why: relays that allow-list known monitors would answer "open" to the probe, which is false for the public. From v0.10 the `nip85_key` and every service key derived from it also differ from every other key ([nip85.md#service-key](nip85.md#service-key)).
- **Why AUTH and NIP-66 share one key.** Both mean "this installation speaking". A relay operator who sees an AUTH and NIP-66 events about the relay from the same npub can connect them; two npubs would hide that. Data read after AUTH is kept apart (`access = auth`, [collect.md#sessions](collect.md#sessions)), so a monitor allow-list cannot pollute any anonymous answer.
- **Stable, never per session.** The keys stay the same until the user replaces them. Three kinds of AUTH relay exist: (i) any key is accepted (AUTH only to stop anonymous scraping): a stable key gets everything, and the operator can recognise and ban it; (ii) a member list or payment (NIP-43, paid relays): only a key the relay admitted works, so the user imports that key with `key import identity`; (iii) reads for the involved key only (NIP-17: relays SHOULD serve kind 1059 only to the p-tagged user; strfry's shipped configuration does this for kinds 4 and 1059; NIP-78: kinds 78 and 30078 only to their authenticated author): no installation key gets anything, by design. These four kinds are the `restricted` set of [collect.md#spot-checks](collect.md#spot-checks): no session of this installation, anonymous or authenticated, ever claims their absence. The write probe is the one exception where an installation key is the author ([write probe](#write-probe)). A key per session gains nothing in (i), fails in (ii), and only escapes key bans. A key derived per relay is a later row (trigger: a user asks for AUTH without a linkable identity).
- **AUTH is off by default.** About 2 to 5% of relays declare AUTH: 41 of 1,960 hosts with a NIP-11 document say `auth_required: true` (2.1%, measured on the test corpus), and 78 of 1,476 relays (5.3%) carry `R auth` in the live NIP-66 feed (measured on live relays, 25 monitors, read 2026-12-10). The largest AUTH-gated class of events, direct messages, is closed to every installation key (case iii).

**Commands** ([cli.md#key](cli.md#key) has the grammar). `bigbrotr key show` prints the npub of each key, the roles that use it, its file, and, in its document, the time it was made; it names the export, which signs `MANIFEST.sig` with the identity key ([data.md#export](data.md#export)), from the release that signs, and it is the way to make the off-host copy of the key that `init` wrote. `bigbrotr key new identity` and `bigbrotr key new probe` write a new key file; replacing an existing key prints a warning that relays which allow-listed the old key must be told, and that NIP-66 events signed by the old key stay under the old npub. `bigbrotr key import identity <file>` copies a key the user already has, for example one registered on a paid relay. The commands run in the CLI container, which writes into the `secrets/` folder of the installation; collect and census only read keys, because their container file systems are read-only. A missing key file that a setting needs stops the role with exit 2 and the command that makes it.

**File format.** One format for both keys: one line, either a bech32 `nsec1…` string or 64 hexadecimal characters, with an optional final newline and nothing else. `init` and `key new` write the `nsec` form. `init`, `key new` and `key import` write the file with mode 0600 ([security.md#secrets](security.md#secrets)). Every other content is refused with exit 2. No table copies the public parts: `key show` reads them from the files, and each role logs the npub of every key it loads at start, so a key change is visible in `key show` and in the logs ([data.md#postgresql](data.md#postgresql)).

Release: v0.3 (`init` makes `identity_key`; `key show`; `key new identity`; `key import identity`), v0.4 (the export signature; `key show` names it), v0.5 (`key new probe`, the probe key, AUTH, publication).

<a id="identity"></a>
## What a relay operator sees

An installation always says what it is. Whether it also says who runs it is the user's choice.

**`User-Agent`.** Every WebSocket upgrade and every HTTP request (NIP-11, directories) of collect and census sends:

```
User-Agent: bigbrotr/0.5.0 (+https://bigbrotr.com/operators)
User-Agent: bigbrotr/0.5.0 (+https://bigbrotr.com/operators; mailto:relays@example.org)   # with [identity] contact
```

The text is built in `net` ([collect.md#user-agent](collect.md#user-agent)): the software name, the version, the operators page, and the contact when `[identity] contact` is set. Never a browser `User-Agent` and never a random one: an operator who wants to limit or block BigBrotr can do it by this token.

**The `[identity]` table** (optional; keys in [config.md#identity](config.md#identity)): `name` and `licence` from v0.4, which the documents and the export folders read; `contact` (a URI: `https:`, `mailto:` or `nostr:npub1…`) and `nip05` from v0.5, which the relays see.

| What the operator sees | Without `[identity]` | With `[identity]` |
|---|---|---|
| `User-Agent` | software, version, operators page | the same, and the contact |
| AUTH (only with `auth = "on"`) | the identity npub | the same npub |
| NIP-66 events (only with publishing on) | signed by the identity npub; a kind 0 with no `name`, which says what the key is ([nip66.md#monitor-identity](nip66.md#monitor-identity)) | the same, and a kind 0 of that npub with `name`, `nip05`, and an `about` that names BigBrotr, the operators page and the contact |
| the line `relays see` of `config check` | `bigbrotr/0.5.0 (+https://bigbrotr.com/operators), no operator contact` | `bigbrotr/0.5.0 (+https://bigbrotr.com/operators; mailto:relays@example.org)` |

No name is ever invented for the user (P12): without `[identity] name`, the kind 0 has no `name`.

Release: v0.3 (`User-Agent` without contact), v0.5 (the contact)

<a id="operators"></a>
**The operators page** (`https://bigbrotr.com/operators`, a page of the documentation site, one constant in the binary). It is written for a relay operator, not for a user. A test compares its limits and its days with the constants of the code, and it ends with a dated list of the changes of this behaviour. It says, in this order:

1. **What this is.** Software that a person installs; each installation has its own operator. The project runs one test installation (staging, [deploy.md#staging](deploy.md#staging)): the page names it and its contact.
2. **How to recognise it.** The `User-Agent` form, with the commit of a build that is not a release ([collect.md#user-agent](collect.md#user-agent)). No list of addresses exists, and anyone can send the same header: the page says so. The identity npub, when AUTH or NIP-66 is on.
3. **What it asks.** One row per request, with the filter as sent: the live `REQ`, the recovery `REQ`, the history page, `COUNT`, `NEG-OPEN`, the request by ids (spot checks and bodies), the census `open` + `read` on a fresh connection every 30 min, or every 2 h while the socket of collect delivers; the daily walk of a relay without a live socket ([collect.md#recent-walk](collect.md#recent-walk)); from v0.5 the NIP-11 GET every 6 h ([cadence](#cadence)) and the path that cannot exist of the [alias test](#alias-test).
4. **How much.** The budget of [collect.md#limits](collect.md#limits) (start values: 12 new connections per relay, one back each 5 min, 60 per host, one back each minute, 62 requests a minute at most (collect starts at 18 and goes up to 60 as the answers of the host allow, the census sends 2), one live and one history socket). Bytes: the public events that the relay stores, once, then its live stream, inside the bandwidth of the installation.
5. **What it reads in the answers.** HTTP 401, 402, 403, 429 and 451, and 503 with `Retry-After`; the `CLOSED` prefixes; the `rate-limited` milliseconds of NIP-01; the `NOTICE` words; `NEG-ERR blocked` with its maximum; from v0.5 the NIP-11 `max_limit`.
6. **How to slow it.** HTTP 429, HTTP 503 with a `Retry-After` header, or `CLOSED` with `rate-limited:` and the NIP-01 parameter. BigBrotr pauses the whole host, doubles the pause up to 6 h, and never reads this as "down" ([check result](#refused)).
7. **How to block it.** Every installation: HTTP 403 on the upgrade for the `User-Agent` token `bigbrotr`, or `CLOSED blocked:` to its live `REQ`. One installation: its address. A relay that refuses for 7 days is shown as "refuses this installation", never as unreachable. After 7 days of HTTP 401, 402, 403, 451 or `blocked:` only, an installation opens no new connection to the relay but one a day, to see whether the block has ended; after 30 days of refusals the relay is `dormant` with the reason `refused-30d` and gets the same daily connection ([refusals](#refusals)). An IP block that drops packets reads as `timeout`, so the relay is "unreachable from this installation", then `dormant`. No NIP lets a relay say "do not read me", and BigBrotr reads no `robots.txt`: there is no opt-out file (a later row; trigger: a relay operator asks).
8. **What it writes.** Nothing by default. The write probe, only when its user turns it on: kind 30078, one event a day in place of the last, an expiration, its own key ([write probe](#write-probe)). NIP-66 events about the relay, on the relays that the installer lists.
9. **What it does with what it reads.** It stores public events with the relay that had them, encrypted kinds without the ciphertext by default; its user may serve and export them. The project holds no data: a request about data goes to the operator of the installation.
10. **How a relay is shown.** The words "waiting (rate limit)", "refuses this installation" and `down` (unreachable from this installation, with the other monitors that see it up, [who else sees it](#seen-by)), and the session words `violation` and `inconsistent` ([collect.md#spot-checks](collect.md#spot-checks)), each with what it means and how to report a wrong one.
11. **Contact.** The person who runs an installation: the contact in the `User-Agent`, when its user set one. The project cannot reach installations (no telemetry). It takes the report of a build that misbehaves in an issue of the repository, and it takes a relay out of the default seed list on request ([seed list](#seeds-exclude)).
12. **What BigBrotr never does.** Pay, mine proof of work, publish without its user's setting, change its key per session, hide its `User-Agent`.

Release: v0.3 (`User-Agent` without contact, the operators page), v0.4 (`[identity] name` and `licence`, [config.md#identity](config.md#identity)), v0.5 (`[identity] contact` and `nip05`, the kind 0).

<a id="storage"></a>
## Where the census writes

The DDL is in [data.md](data.md). The census needs these objects:

| Object | Engine | What it holds |
|---|---|---|
| `relay` | PostgreSQL | registry: id (never reused), url, norm_version, network, host id, `state`, `health`, `evidence_at` and `health_until` ([one word](#health-word)), `alias_of`, `alias_method`, `alias_at`, `recheck_at`, `secret_path`, `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at` |
| `candidate` | PostgreSQL | the queue: see [validation](#validation) |
| `candidate_day` | PostgreSQL | the URLs that became `expired`, by UTC day, network and reason |
| `host` | PostgreSQL | one row per host name: id, name, network |
| `endpoint` | PostgreSQL | one row per (host, scheme, port, parent path): `catch_all`, `catch_all_at` (the catch-all result of the path test, step 1) and what the random path of that step answered (`random_access`, `random_event`, `random_doc_norm`), for the document rule. The pair test has no step 1 and writes no `endpoint` row: its result is in the `relay` row (`alias_of`, `alias_at`, `recheck_at`) and in `alias_tests` |
| `relay_state_log` | PostgreSQL, with a ClickHouse copy | every change of state, health or round outcome: relay, time, from, to, health, round outcome, reason, round |
| the canonical mapping | PostgreSQL, with a ClickHouse dictionary | `relay → canonical`, one version per change of alias state, the identity until the first alias ([what a relay is](#relay-identity)); name and DDL in [data.md](data.md) |
| `relay_status` | PostgreSQL | the per-host pause and the connection counts that both roles obey, `refused_since` (written by the census), the time of the last event on collect's live socket, and status counters such as `failed_run`; never evidence of health (columns in [data.md#postgresql](data.md#postgresql)) |
| `job` | PostgreSQL | discovery positions per source |
| `own_events`, `own_event_send` | PostgreSQL | the events this installation signs (NIP-66 here, NIP-85 from v0.10), exact bytes, and their delivery to each listed relay ([nip66.md#own-events](nip66.md#own-events)); the write probe's test events are not among them |
| `relays`, `hosts` | ClickHouse | copies of the registry rows for joins |
| `rounds` | ClickHouse | one row per round: round, monitor, started, finished, canary result, status, the vantage (families, coarse place, ASN) |
| `checks` | ClickHouse | [check results](#check-result) of the census, and collect's connection rows and `live` rows (`method = collect-v1`) |
| `docs`, `certs`, `ip_info` | ClickHouse | [documents](#check-result) |
| `alias_journal` | PostgreSQL | the rows of the alias tests until a round sends them to `alias_tests` ([one insert for a round](#alias-journal)) |
| `alias_tests` | ClickHouse | one row per alias test ([alias row](#alias-row)) |
| `relay_latest` | ClickHouse, derived | latest row per (relay or host, type), but no `nip11` or `ssl` that this installation held back; updated each round; read by every surface and by publication |
| `check_day` | ClickHouse, derived (written by a view of `checks`, [data.md#check-day](data.md#check-day)) | per day and relay: the newest check of each kind and the runs of the day; read by the relay list and the relay document |
| `relay_health_day` | ClickHouse, derived (written by the day job of maintain, [data.md#census-derived](data.md#census-derived)) | per day and relay: state and health at the end of the day, rounds, answered rounds of both writers, `open_ok`, `read_ok`, `write_ok`, median times, the NIP-11 document at the end of the day. (The statistics table `relay_day` is a different table: events per relay and day, [statistics.md](statistics.md#relay-day).) |
| `bb.relay_check_latest` | ClickHouse view | the stable public view of `relay_latest`, with host-level results joined to each relay |
| `bb.relay_health_day(relay)` | ClickHouse view | the stable public view of `relay_health_day`, one row per day of one relay, or of each canonical relay with `relay = ''`, with `relay`, the canonical URL, in place of the relay id: the SQL path of the 30-day health and latency trend that the web relay page shows (DDL in [data.md](data.md)) |

Release: v0.3 (`relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `relays`, `hosts`, `rounds`, `checks`, `relay_latest`, `bb.relay_check_latest`, the canonical mapping; `relay_status` exists from v0.2), v0.5 (`own_events`, `own_event_send`, `docs`, `certs`, `ip_info`, `alias_tests`, `relay_health_day`, `bb.relay_health_day`, discovery positions in `job`).

<a id="reading"></a>
## Reading the census

The same measurements, on four surfaces. This section fixes the content; the look is in [web.md](web.md) and [cli.md](cli.md).

**CLI** (`--json` gives the same fields with `"format": "bigbrotr.status.census/1"`):

Screen: [status/census.txt](../../crates/bigbrotr/screens/status/census.txt).

Where the file names no relay the screen says that the census has nothing to do, or that it runs only to send the signed ranking, and the document has `measures` `false`. A census that does not run prints `○ not running`, the age of its last check and `fix: docker compose up -d --no-recreate census`. `up`, `down`, `not checked yet` and `refuse` add up to the `active` relays that the census measures ([one word](#health-word)); in the document `unknown` holds the last two, and `active.refusing` says how many of them refuse this installation for 7 days or more ([refusals](#refusals)); after a round that judged nothing the first lines say `the last round is unknown: it judged no relay !`.

With `-v` one line per network stands between `blocked` and `vantage`, and after `checks` what changed in 24 h and what goes out of this installation: [status/census-detail.txt](../../crates/bigbrotr/screens/status/census-detail.txt).

**A refused publication is seen.** While publication is on, a row `publish` for each relay says how many of the events kept now it took, how many it did not take with its last answer and the time of the next try, and how many wait for their first try. A relay that refused more than it took stands in the first lines, with what to do; a few refused ones are sent again by themselves. The `active` relays that no event speaks of ([nip66.md#cadence](nip66.md#cadence)) have a row before them, when there are any. In the document: `publish.relays`, `publish.not_announced`. Screen: [status/census-refused.txt](../../crates/bigbrotr/screens/status/census-refused.txt).

There is one line per network with relays (aliases are none): its `active` relays by health (`up`, `down`), its `dormant` relays, and the median `ms`, of the nearest rank, of the `ok` census `open` checks of its `active` and `dormant` relays in 24 h (`—` with none; `null` in the document). The document has the relays with no current word in `unknown`, and those of them that refuse this installation in `refusing`. `last 24 h` counts, over the 24 h before the read: `discovered`, the relays and candidates whose `discovered_at` is in them; `validated`, the `relay_state_log` rows with reason `validated`; `aliases found`, the rows to state `alias` with reason `alias-test` or `alias-retest`; `went down`, the rows that set health `down` (not a row of a relay that its row before has `down`: that one changes the round outcome only); `came back`, the rows that set health `up` on a relay whose row before set `down`. `no relay` counts the URLs that became `expired` in the last 30 UTC days, today included, by the reason of their last attempt, the most frequent first (`no_relay_30d`). `probe` and `publish` print `off` with the key that turns them on, or `on` with their counts, the probe over the 24 h and publication at the read: `probe     on · 24 h: 412 relays written · write ok 388 · not ok 24` (the relays with a `write` row, and those rows by status: `not ok` is `fail`, `skip` and `unknown`, which the document gives apart) and `publish   on · 2,183 events kept · 4,366 of their sends acknowledged · 12 waiting` (the `own_events` rows of NIP-66, the kind 0 of the probe key with them, their `own_event_send` rows answered `OK true`, and those that wait for a send or a retry). These are not the events of a day: a newer event replaces the one of its address with its sends, and a 30166 leaves the table 3 h after its `created_at` ([nip66.md#own-events](nip66.md#own-events)), so a relay that is announced each hour counts once, and one that is announced no more soon counts no more. The events of NIP-85 are in no count here. Off, each count is `null` in the document, also while the tables hold rows of a time when it was on. With publication on and at least one such relay, a line of its own says of how many relays this monitor does not speak: `68 active relays not announced: not checked every 2 h, no live socket` (`publish.not_announced`). It counts, at the read, the `active` relays outside the list of `[collect] relays`, which no role asks, and those that the rule of [nip66.md#cadence](nip66.md#cadence) leaves out, by the function that the census publishes with; `relay list --socket` and the `pace` line of `relay show` give the two facts of one relay.

`bigbrotr relay show URL` prints state, health, the refusal line and the pace line below when they apply, discovery provenance, the latest result of each check with its time, the aliases of the relay (count and the latest alias test; a twin that is an alias of it is listed there like any other) or, for an alias, its target, the line "same host also as <twin>" when its twin (R3) is a relay of the registry that is not an alias, and alerts (certificate expiry within 14 days, NIP-11 changed in the last 24 h). Each printed fact is a field of `bigbrotr.relay/1` ([api.md#res-relay](api.md#res-relay)). The two census facts of `alerts` come after the rules of [flow.md#alerts](flow.md#alerts): `CertificateExpiring` while the `not_after_ms` of `latest.ssl` is less than 14 days after the read, an expired certificate included (`since_ms` is `not_after_ms` minus 14 days, `value` the day `YYYY-MM-DD` of `not_after_ms`); `Nip11Changed` while the newest change of the relay's document is less than 24 h old: the change is the newest `nip11` row with a document whose `doc_norm` differs from that of the `nip11` row with a document before it (a failed check is no change), so with two changes in 24 h the alert names the second (`since_ms` the `at` of that row, `value` the sha256 of its `doc`, the key of `…/-/nip11/{sha256}`). `bigbrotr relay show URL --checks --since 30d` prints the check history instead, one row per check, as a `bigbrotr.checks/1` page with `--json` (the document of `/-/checks`).

The refusal and pace lines have this exact text (one constant each in `core`; `cli.md#relay` prints them unchanged):

```
refused   waiting (rate limit) until 14:32:10 (HTTP 429 with Retry-After 600)
refused   refuses this installation since 2026-11-02 (HTTP 429 with Retry-After; host paused until 14:32:10)
refused   refuses this installation since 2026-11-02 (HTTP 403; one connection a day)
refused   refuses this installation since 2026-11-02 (blocked; one connection a day)
refused   blocked by the CDN's bot protection since 2026-11-02 (HTTP 403, cf-mitigated challenge; one connection a day)
limited   12 rounds in 24 h: new connections fail while the sockets of this installation get answers (HTTP 503 without Retry-After)
pace      checked every 7.5 h, not every 30 min: host relay.example.com has 40 active relays (the census opens at most 10 new connections an hour to a host)
```

The `refused` line follows the rule of [refusals](#refusals): the first form while the current run of refused rounds is shorter than 7 days, then the second, or, under the 403 rule, one of the last three. A `dormant` relay with the reason `refused-30d` prints `state dormant (refused since <date>)` in the header. The `limited` line appears when the relay had `limited` rounds in the last 24 h. The `pace` line appears only when the host lengthened the interval ([the part of the census](#host-part)); its last number is 10, or 50 where collect does not run. Addresses beside a relay count are the distinct addresses that the latest `open` of each counted relay connected to (an overlay relay counts its host name); addresses in the CDN ranges are one number of their own, because thousands of unrelated relays share them. A relay is a URL ([URL rules](#url-rules)), so two URLs on one server are two relays; the address count says how many servers they can be at most, as seen from here.

**SQL** (read-only user, [api.md](api.md)):

```sql
-- latest result of every check of one relay (stable view)
SELECT type, status, reason, checked_at FROM bb.relay_check_latest
WHERE relay = 'wss://relay.example.com';

-- health and median open time of one relay over 30 days (stable view)
SELECT day, health, rounds, open_ok, open_p50_ms FROM bb.relay_health_day(relay = 'wss://relay.example.com')
WHERE day >= today() - 30 ORDER BY day;

-- share of active relays that declare NIP-77, per day
SELECT h.day, round(100 * countIf(has(JSONExtract(d.body, 'supported_nips', 'Array(UInt16)'), 77)) / count(), 1) AS pct_nip77
FROM bb.relay_health_day(relay = '') h JOIN bigbrotr.docs d ON d.sha256 = toFixedString(unhex(h.doc), 32)
WHERE h.state = 'active' GROUP BY h.day ORDER BY h.day;

-- certificates that expire within 14 days (host level)
SELECT h.name, c.not_after, c.issuer_org
FROM bigbrotr.relay_latest l JOIN bigbrotr.certs c ON c.fingerprint = l.cert JOIN bigbrotr.hosts h ON h.id = l.host
WHERE l.type = 'ssl' AND c.not_after < now() + INTERVAL 14 DAY ORDER BY c.not_after;
```

**HTTP** (`/v1/relays/{scheme}/{host}[/{path}]`, sub-resources behind `/-/`, [api.md](api.md)). Times are integer milliseconds with the `_ms` suffix. A check that was not measured is `null`, not absent. The example is an excerpt of `bigbrotr.relay/1`: the keys of the relay and of its checks, in the order of the document, each with its whole value; the other keys are in [api.md#res-relay](api.md#res-relay).

```json
{
  "relay": "wss://relay.example.com", "network": "clearnet",
  "state": "active", "health": "up", "collected": true,
  "aliases": ["wss://relay.example.com/inbox", "wss://relay.example.com/nostr"],
  "discovered": { "at_ms": 1710144171000, "source": "event" },
  "latest": {
    "open":  { "at_ms": 1796825112000, "status": "ok", "ms": 187, "family": "v4", "ip": "203.0.113.45", "cdn": null,
               "phases_ms": { "dns": 18, "tcp": 61, "tls": 72, "upgrade": 54 }, "tcp_v4": "ok", "tcp_v6": null },
    "read":  { "at_ms": 1796825112000, "status": "ok", "ms": 243, "events": 1 },
    "write": null,
    "nip11": { "at_ms": 1796824803000, "status": "ok", "software": "git+https://github.com/hoytech/strfry.git", "version": "1.0.4",
               "declared_nips": [1, 2, 4, 9, 11, 22, 28, 40, 70, 77],
               "limitation": { "max_limit": 500, "max_message_length": 131072, "auth_required": false },
               "retention": null, "conformance_errors": [], "rule_version": 1 },
    "ssl":   { "at_ms": 1796817641000, "status": "ok", "verify": "ok", "not_after_ms": 1801180799000, "issuer": "Let's Encrypt" },
    "dns":   { "at_ms": 1796817641000, "status": "ok", "a": ["203.0.113.45"], "aaaa": [] },
    "http":  { "at_ms": 1796817641000, "status": "ok", "http_status": 101, "server": "nginx/1.26.2" },
    "net": null, "geo": null
  },
  "tested_nips": [11, 77],
  "latency": { "last": "24h", "checks": 48, "open_p50_ms": 188, "read_p50_ms": 240,
               "vantage": { "families": ["v4", "v6"], "geohash": "u0", "asn": 24940 } },
  "open_success": { "last": "7d", "attempted": 336, "ok": 329, "limited": 2, "refused": 2, "unknown": 3 },
  "as_of_ms": 1796825200000,
  "links": { "self": "/v1/relays/wss/relay.example.com", "checks": "/v1/relays/wss/relay.example.com/-/checks",
             "nip11": "/v1/relays/wss/relay.example.com/-/nip11",
             "sessions": "/v1/relays/wss/relay.example.com/-/sessions" }
}
```

`open_success` gives counts, not an "uptime" percentage: census rounds attempted, answered (`ok`), `limited`, refused and unknown (the last three left out of any judgement). `latency` gives the medians of the `ok` census checks of the last 24 h (start value) on the clock of [checks](#checks), with their count: the same values as `rtt-open` and `rtt-read` ([nip66.md#layer-1](nip66.md#layer-1)). `tested_nips` and `latest.nip11.declared_nips` follow [checks](#checks); `latest.nip11.limitation` and `retention` are the NIP-11 fields as the relay states them, `null` when absent. The check history is under `/-/checks` with the envelope `{items, next, plan, as_of_ms}` ([api.md#pagination](api.md#pagination)).

**Web** (relay page, [web.md](web.md)): URL, health, network, software, discovery date and source; a strip of the last 4 hours of rounds (answered, `limited`, failed, refused, unknown); a strip of 30 days of rounds by outcome, with the daily medians of `open` and `read` (`health_days`, from `relay_health_day`, v0.5); the latest `open`, `read` and `write` values; certificate and DNS (host-level, with the count of relays on the host); what NIP-11 declares; the aliases of the relay and its twin; the collection facts from the record (sightings, events seen only here, history covered, method).

Release: v0.3 (`status census`, `relay show` and `relay show --checks`, `relay list`, `bb.relay_check_latest`, each with `open` and `read`), v0.5 (every check on these surfaces, `bb.relay_health_day`), v0.6 (HTTP and web).

<a id="costs"></a>
## What the census costs

With the one schedule of [cadence](#cadence): 1,800 `active` relays on about 1,000 host names, 17,000 `dormant` relays (estimates from the test corpus).

| Item | Value | Status | Calculation |
|---|---|---|---|
| census connections per `active` relay per day | 16 beside a live socket that delivers, 52 without | start value | one `open` + `read` every 2 h or 30 min and 4 NIP-11 `GET`s; fewer on a host with 4 or more relays where collect runs ([pace](#host-part)) |
| `open` + `read` rows per day, active | 43,200 (172,800 with no live socket) | estimate | 1,800 × 12 × 2 |
| `nip11` rows per day | 7,200 | estimate | 1,800 × 4 |
| `http` rows per day | 7,200 | estimate | 1,800 × 4 |
| `dns` + `ssl` rows per day | 8,000 | estimate | 1,000 hosts × 4 × 2 |
| dormant re-check rows per day | ≈ 34,000 | estimate | 17,000 × 2 (`open` + `read`, daily) |
| collect connection rows | 2 per new collect connection; at most 600 per relay per day | bound from the start values | 12 new connections per relay and 12 back in an hour × 24, × 2; a relay with a steady live socket writes a few; the 7-day run of v1.0 measures the real count |
| collect `live` rows | at most 288 per collected relay per day; ≈ 518,400 per day at 1,800 collected relays | estimate | one row per relay and 5-min bucket with a delivery; the rows of one relay differ in `at`, `last_at` and `events` only |
| census `checks` rows per day, total | ≈ 100,000 (229,000 with no live socket) | estimate | sum of the census rows above |
| bytes on disk per day | ≈ 6 MB (14 MB with no live socket) | estimate | about 60 B per compressed row; read on staging, with the relays that exist |
| network traffic | ≈ 0.3 GB per day (≈ 3 KB/s); 0.7 GB with no live socket | estimate | (1,800 × 16 + 17,000) connections × about 6 KB (TLS handshake, upgrade, one REQ) |
| canary | 12 probes an hour, 4 per pool relay | start value | [canary](#canary) |
| alias re-tests | ≈ 750 endpoint tests (1 connection, 1 NIP-11 GET and 2 REQs each) per 30 days, 86 more for the parent paths below the root (measured on the test corpus), plus the own tests of `active` path relays on catch-all endpoints, plus 2 REQs per scheme pair (8.4% of the hosts with a `wss` URL, measured); plus one connection a day per endpoint with no result at step 1 (264 of 758 endpoints in the live run) and one per candidate validated there | estimate | 746 bot-hit hosts, [re-testing aliases](#alias-retest) |
| write probe, if on | 6,000 writes and ≈ 12,000 reads per day at 1,500 relays | estimate | [write probe](#write-probe) |
| NIP-66 publication, if on | ≈ 43,200 30166 events per day | estimate | [nip66.md#cadence](nip66.md#cadence) |
| parallel connections | 200 clearnet, 20 Tor | start value | [pace](#pace) |
| work per 5-min round | ≈ 18 s | estimate | [pace](#pace) |

Release: v0.3 (`open` + `read`), v0.5 (the rest).

<a id="exit-tests"></a>
## Tests that close the census

`docs/EXIT.md` holds every pass value and is the one list a release closes against ([../EXIT.md](../EXIT.md)). This section names the gate tests that its rows cite and links the long runs; it keeps no second copy of a pass value.

**Gate tests** (each runs in `tools/gate full` against replay relays; the module is in [code.md](code.md)):

| Release | Test | What it shows |
|---|---|---|
| v0.2 | the vectors of [URL rules](#url-rules) and [dial guard](#dial-guard), and the collision check on the 19,286 URLs of the test corpus | [../EXIT.md#v0.2](../EXIT.md#v0.2), row 8 |
| v0.3 | `cycle::one_executor` | collect runs alone for 7 simulated days against replay relays that die; `relay.state` and `relay.health` do not change. Then the census runs; it alone moves them |
| v0.3 | `cycle::refused_never_judges` | a replay relay answers HTTP 429, 401, 402, 403, 451, and 503 with `Retry-After` on the upgrade, `CLOSED rate-limited:`, and a rate `NOTICE`: after 100 rounds its health is unchanged, both roles obey the host pause (`Retry-After` and the NIP-01 parameter included), `relay show` prints "waiting (rate limit)" before 7 simulated days and "refuses this installation" after, and after 30 simulated days the relay is `dormant` with the reason `refused-30d`, re-checked once a day; its first answered round makes it `active`. A replay relay that answers 503 without `Retry-After`, with no socket of this installation to its host, becomes `down`, then `dormant` |
| v0.3 | `cycle::refusing_live_answers` | a replay relay refuses every new connection with HTTP 429 while collect's open live socket keeps receiving events: every round is `limited`; after 30 simulated days it is not shown as refusing, stays `active` and `up`, and collect still reads it |
| v0.3 | `cycle::live_socket_limits` | replay mode `LimitConn`: the relay accepts 2 connections per address and answers the third with HTTP 503 without `Retry-After`; a second relay drops new connections (`timeout`) while its live socket delivers. Over 30 simulated days every census round of both is `limited`, health stays `up`, neither becomes `down` or `dormant`, collect keeps both sockets, and `relay_state_log` holds the `limited` outcome. Then the first relay's process stops and its proxy keeps answering 503: 7 simulated days after its last answered round its rounds are failed, it becomes `down`, then `dormant` |
| v0.3 | `cycle::blocked_403_daily` | a replay relay answers HTTP 403 to every upgrade: after 7 simulated days it gets one connection a day from the installation and none from collect, and `relay show` prints "refuses this installation since <date> (HTTP 403)"; a second one adds `cf-mitigated: challenge` and prints "blocked by the CDN's bot protection"; its first 101 brings collect back. A third relay on the same host keeps its live socket, which delivers, through the whole test |
| v0.3 | `dial::both_families` | replay mode `BrokenAaaa`: the host name has an AAAA record whose address refuses TCP and an A record that answers: the relay is `up`, every census `open` row has `tcp_v6 = port-closed`, `tcp_v4 = ok`, and `ms` equals `tcp_ms + tls_ms + upgrade_ms` |
| v0.3 | `cycle::state_log_outcomes` | over the simulated days of the tests above, `relay_state_log` holds one row per change of state, health or round outcome, equal to what `core::relay_state` computes again from `checks` (both writers, `live` rows included) and `rounds`; for each relay and day the intervals of the five outcomes, cut by the `rounds` slices, add up to the judged time of the day |
| v0.3 | `cycle::address_counts` | 6 replay relays on 2 addresses and 3 on an address in a test CDN ranges file: `status census` and `relay list --json` print 9 relays on 2 addresses and 1 CDN address |
| v0.3 | `cycle::health_needs_answer` | a replay relay that returns 101 and never answers a `REQ` is never `up` and becomes `down` at its third round; one that answers `CLOSED auth-required:` stays `up` |
| v0.5 | `candidate::no_such_name` | a candidate on a host name that does not exist has two attempts, now and a day later, then it is `expired`; a resolver that gives no answer uses none; an error of the resolver counts on the ladder |
| v0.5 | `relay_state::three_words` | each sequence of up to 6 rounds of the five outcomes on a new relay gives `up`, `down` or `unknown` and no other word; the failed rounds before the third in a row change none; the sentence of each standing is a row of [one sentence](#sentence) |
| v0.3 | `cycle::collect_rows_by_time` | collect rows (`method = collect-v1`) of a dying relay make failed rounds, and the third in a row makes it `down`; 9 failed collect rows inside rounds stored as `unknown` give no failed round; `relay_state_log` equals what `core::relay_state` computes again from the stored `checks` (both writers) and `rounds` |
| v0.3 | `cycle::outage_drill` | census and collect both run; all egress of the host is dropped for 40 min: the rounds are stored as `unknown`, collect's rows of those 40 min are not evidence, and no relay changes state or health. At v0.5 the same test also proves that nothing is published |
| v0.4 | `cycle::operator_alias` | `relay alias A --of B` makes A an alias with reason `operator` and a new mapping version; `relay alias A --none` makes it `active` again with another version; a target on another host changes nothing (exit 2). The statistics side of the undo is the test of [data.md#canonical](data.md#canonical) |
| v0.4 | `cycle::operator_alias_pair` | `relay alias ws://h --of wss://h` and `relay alias ws://h/x --of wss://h` make aliases (exit 0). `relay alias wss://h --of ws://h` (a `ws` target), `relay alias ws://h:8080 --of wss://h:8443` (not the default ports), `relay alias ws://h:443 --of wss://h` (port 443 is not the default of `ws`) and `relay alias ws://h --of wss://g` (another host) exit 2 and change nothing. `relay alias ws://h --of wss://h/x` while `wss://h/x` is an alias exits 2. With `ws://h/x` an alias of `ws://h` (by the user), `relay alias ws://h --of wss://h` leaves `alias_of` of `ws://h/x` at `ws://h`, and the relay map counts it under `wss://h`; `relay alias ws://h --none` makes it count under `ws://h` again. Two steps deep: after `relay alias wss://h/o --of wss://h/r`, `relay alias wss://h/r --of wss://h/t`, `relay alias wss://h/t --of wss://h/u` and `relay alias wss://h/r --none`, `wss://h/o` counts under `wss://h/r`; after `relay alias ws://h/o --of ws://h`, `relay alias ws://h --of wss://h`, `relay alias wss://h --of wss://h/p`, `relay alias wss://h --none` and `relay alias ws://h --none`, `ws://h/o` counts under `ws://h`. `alias_of` never changes but by a decision about that row |
| v0.5 | `checks::host_part` | a host with 20 `active` relays, 20 `dormant` ones and candidates that never end, over 48 simulated hours: the census opens at most 10 new connections in a UTC hour and the end of one attempt, no `active` relay waits more than its interval + 1 h for its next check, and `dormant` relays and candidates both get theirs. A relay that joins gets its first check within the hour. Where collect does not run, the same host gets its checks every 60 min |
| v0.5 | `checks::rare_while_live` | one simulated day of a relay whose socket delivers in each round: the census opens 16 connections to it; without collect 52. The first round with no `live` row brings the interval of 30 min back |
| v0.5 | `checks::line_of_a_host` | a host with an interval above 30 min: after a restart of the census the relay with the oldest check goes first; a relay that joins goes before all; a `down` relay is not checked before the step of its ladder has passed |
| v0.5 | `validate::pass_skips_full_hosts` | 1,200 due candidates on hosts with no room left and one newer candidate on a free host: the next pass validates that one |
| v0.5 | `alias::volatile_nip11` | replay mode `CatchAll` with a NIP-11 document whose `limitation.created_at_lower_limit` changes on every request, served only at `/`: the alias test reaches step 3 and says alias |
| v0.5 | `alias::same_document_ends_the_test` | on a known catch-all endpoint a candidate with the `doc_norm` of the random path becomes an alias after one `GET` and no socket, `step = 'one-document'`; with another document, none, an old step 1 or one "separate" on the host it gets the full test, which asks for no document twice |
| v0.5 | `alias::pair_rules` | registry rows and recorded answers, one case each: `ws://h` with an `active` `wss://h` gets the pair test with `wss://h` as reference; `ws://h:8080` with `wss://h:8443`, `ws://h:443` with `wss://h`, and `ws://g` with `wss://h` get none; a `ws` URL whose `wss` twin is a candidate, `dormant` or an alias gets none, and gets the path test when its endpoint is catch-all; a pair verdict alias ends the test, separate and inconclusive go on to the path test; with `ws://h` a pair alias of `wss://h`, a path candidate `ws://h/y` on the catch-all `ws` endpoint has the reference `wss://h`; a pair alias verdict for an `active` `ws://h` that is the target of a path alias `ws://h/x` leaves its `alias_of` at `ws://h`, and the relay map counts it under `wss://h`; the endpoint test of the `ws` endpoint leaves the pair alias `ws://h` as it is; a pair alias whose twin is `dormant` gets "separate" with no connection, an `alias_tests` row with `step = 'none'`, and is validated again with the same id; when `ws://h` then becomes `active` again, `ws://h/x` counts under `ws://h` again; a pair alias whose twin is `blocked` gets no test and no connection, and one whose twin is an alias gets no test and keeps its row; a path verdict for `ws://h/y` against `ws://h` is not written when the pair test made `ws://h` an alias while it ran, the attempt does not count, and the test runs again in the next pass; `wss://h` becoming `active`, and `ws://h` coming back from `dormant`, each start the pair test in the next pass, as does the first pass of v0.5; an `operator` row gets no pair test; the document of `wss://h` lists its pair alias `ws://h` in `aliases` and has `twin` `null`, and with `ws://h` a separate relay `twin` is `ws://h`; no test writes an alias whose `alias_of` is an alias |
| v0.5 | `alias::pair_same_server` | replay mode `TwoPorts`: one relay on two listeners is an alias at step 3, with an empty catch-all result in `alias_tests` and no `endpoint` row written; two relays with other events on the two listeners are separate; an `AUTH` challenge on one listener only is separate. The test gives the pair step the socket of the first listener as the `ws` side and that of the second as the `wss` side, because replay has no TLS. A real pair is tested only where the census on staging finds one ([../EXIT.md#v0.5](../EXIT.md#v0.5) row 5) |
| v0.5 | `nip66::r_auth_write_only` | replay mode `WriteAuth`: reads open, writes answer `auth-required:`, NIP-11 `auth_required: true`: the 30166 has no `R auth` value; a second relay that sends an `AUTH` challenge and an empty `EOSE` also has none |
| v0.5 | `nip66::r_writes_kind_refusal` | replay mode `KindAllowList`: the probe kind 30078 gets `blocked:`, kind 1 is accepted, NIP-11 `restricted_writes: false`: the 30166 has `["R","!writes"]` from NIP-11, never `["R","writes"]` from the probe |
| v0.5 | `nip66::cdn_no_location` | a relay on an address of a test CDN ranges file, with a geo and an ASN database: the 30166 has no `g` and no country label, `net-cdn` names the provider with `extended = true`; the API gives `country: null`, `cdn` and the ASN label "edge network"; the map counts it in the CDN group |
| v0.5 | `nip66::rtt_median_vantage` | 48 census checks of one relay in 24 h with known phase times: `rtt-open` is the median of `tcp_ms + tls_ms + upgrade_ms`, without `dns_ms`; `rtt-read` the median of the `read` times; with the newest `open` failed or older than 28,800 s there is no `rtt-open`, though the 24 h hold `ok` checks; the 10166 carries the `g` of `[census.publish] vantage`, and none with `vantage = ""` |
| v0.5 | `probe::once_a_day` | on the fake clock a relay gets, in each day, 1 write and 3 connections of the probe: `retained` with the age of the event of the day before, `write`, `stored`; the relay counts the connections and the events |
| v0.5 | `probe::read_back_authenticated` | a replay relay serves kind 30078 only to its authenticated author: `stored` and `retained` are `ok`, never `missing`; an empty read-back after an `after-auth` write is `skip` `not-applicable`. A second replay relay (mode `NoReadChallenge`) lists 42 in the `supported_nips` of its NIP-11 document and sends no `AUTH` challenge on a connection that only reads: where it serves the event, `stored` and `retained` are `ok`; where it took the write without AUTH and answers the read-back with an empty `EOSE`, both are `fail` `missing`, never `skip`; where it took the write only after AUTH (`after-auth`) and answers the read-back with an empty `EOSE`, both are `skip` `not-applicable`. On the fake clock each result of the second relay is written at most 2 s after the relay's first answer (the 2 s of the `stored` repeat, and the wait of the probe of the study of #953): no read-back waits for a challenge until the read timeout |

**Long runs and loads** (pass values in `docs/EXIT.md`):

- v1.0, the 7-day run on every relay of the registry ([../EXIT.md#v1.0](../EXIT.md#v1.0)). It sets the thresholds of [life cycle](#life-cycle) and [cadence](#cadence). Its census part reads `checks` (rows of both writers) and `rounds`; its connection counts per relay and host per hour come from the `open` rows of `checks`.
- v0.3, the census rows on replay relays ([../EXIT.md#v0.3](../EXIT.md#v0.3), row 9): the gate tests of v0.3 above; and the census part of the 65-min run on every relay of the registry (row 11).
- v0.4: the round trip between two installations ([../EXIT.md#v0.4](../EXIT.md#v0.4) row 3: every relay keeps its id, and the alias states follow the import rule of [data.md#import](data.md#import)) and the gate tests of v0.4 above (row 8).
- v0.5: the census checks on replay relays (row 4) and, on staging, 5,000 candidates validated, the alias test on real relays that the census finds (hosts with many names, catch-all hosts), and 5 Tor relays measured ([../EXIT.md#v0.5](../EXIT.md#v0.5) row 5).
- v1.0, every check on at least 1,500 relays in the 7-day run, which sets the thresholds of the other checks ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 3).

```
round 1748  canary ok      census checks 305  collect rows 12  stored 305          published 30166: 38
-- test drops all egress of the host (census and collect) --
round 1749  canary failed  census checks 302  collect rows 96  stored as unknown   not evidence  published 0
round 1750  canary failed  census checks 306  collect rows 88  stored as unknown   not evidence  published 0
… rounds 1751 to 1756 the same (40 min in all)
round 1757  canary ok      census checks 303  collect rows 41  stored 303          published 30166: 41
```

Release: v0.2, v0.3, v0.4, v0.5, v1.0.

<a id="open"></a>
## Open points

- Open: the thresholds of the life cycle and the 30-min interval are set by the 7-day run of v1.0; the thresholds of the other checks by the v1.0 runs (start values above). No stage waits for them.

Release: v0.5
