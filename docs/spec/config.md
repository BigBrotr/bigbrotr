<a id="config"></a>
# Configuration: bigbrotr.toml

The person who installs BigBrotr answers four questions: which relays, what to store of each event, how far back, and how much memory. `bigbrotr init` writes the answers into one TOML file, together with every other key as a commented line that shows its default and why. Everything else is a constant of the program. This file gives the rule of a default, the line between `init` and the file, every table and key, the exact meaning of the storage levels and of provenance, the filters, how resources become limits, how a change is checked and applied, how space is freed, and five example files.

Commands named here are specified in [cli.md](cli.md); the `init` session itself is in [cli.md#init](cli.md#init). The install files around `bigbrotr.toml` (`.env`, `secrets/`, `compose.yaml`) are in [deploy.md](deploy.md). The tables that the levels and provenance shape are in [data.md](data.md).

<a id="rules"></a>
## The rules of the file

- One file, `bigbrotr.toml`. The commands read it. A role reads a file of its own, which `bigbrotr config env` writes from it with the keys of that role alone, so a role runs only what was applied ([How a change is applied](#reload)). Default path of both, each in its container: `/etc/bigbrotr/bigbrotr.toml`, read-only; `-c <file>` or `BIGBROTR_CONFIG` names another.
- Format: TOML 1.0. Sub-tables (`[collect.kinds]`) in place of long inline tables, so each rule can carry a comment. Numeric keys go in quotes (`"7"`), because a bare TOML key cannot be a number.
- The file holds no secrets. Passwords, keys and tokens are files named by `BIGBROTR_*_FILE` variables ([deploy.md#secrets](deploy.md#secrets)).
- An unknown key is an error. From v1.0 a renamed key is an error that names the new key ([deploy.md#upgrade](deploy.md#upgrade), the promise); before v1.0 a renamed key is an unknown key, because the code keeps no old name ([README.md#no-trail](README.md#no-trail)). The file has no version key: the error already explains.
- Only `memory` is required. Every other key has a default, `relays` included (`"discovered"`) ([Defaults](#defaults)), and `bigbrotr config check` prints each value used with its origin: a line of the file, the default, or a computation.
- The program never writes the file. Only `bigbrotr init` creates it, and `init` never overwrites an existing file.
- Run-time state is not configuration. Relays added or blocked by hand live in the registry and change through the CLI (`bigbrotr relay add | block | unblock`), at once, without a restart. No setting is stored in the database, and no panel writes settings.
- A key controls one or two mechanisms. No key changes the meaning of a row that is already written.
- A constant becomes a key only when two real installations need different values. The constants are listed in [Constants](#constants).

Why: a file can be versioned, reviewed and copied, and a short file needs no resolver.

Release: v0.1 (the file and `config check`); the format is settled at the tag `0.1.0`; v1.0 (the format is frozen: from v1.0 no key is removed or renamed without an error that names the new form, and each release tests that the `bigbrotr.toml` of the release before it passes `config check` with no error).

<a id="defaults"></a>
## One set of defaults

The default installation is the key defaults. There is no second set of values: `init` writes no value in place of a default. A user who deletes a line goes back to exactly what Enter at every `init` question gives.

A value is a default only when it meets three rules:

1. **The project runs it.** The project's staging instance ([deploy.md#staging](deploy.md#staging)) runs the default installation. A default that the staging instance does not run is a defect.
2. **It is safe on the smallest supported machine.** On that machine the default stays inside its ceilings, deletes nothing, and loses nothing without a trace. Where the machine cannot hold a default (the memory that the whole network needs, for example), `init` says so before it writes and names the narrower answer; it never narrows an answer by itself.
3. **Its reason is written next to it.** In the table below, in the commented line that `init` writes, and in `config check`.

The smallest supported machine: 4 cores, 4 GB of RAM with `memory = "3GB"` for BigBrotr, 250 GB of SSD, amd64 and arm64 (start values). That disk holds the best 20 relays for about 2 months with the answers `init --yes --relays seeds:20 --since 30d --content-max 16KiB --search off` (estimate, with the seed list of 2026-12-25). At `"3GB"` collect holds the best 63 relays of the seed list with their history pool, and 107 live sockets for the whole network ([Shares](#shares)); the text index has room while the largest part holds at most 48 GB of text (estimate, [What the index costs](#search-cost)); when the estimated month is larger, `init` names `--search off`. `memory` below what the services need together is an error, not a warning: `"3GB"` at the default keys, more with Tor or the ranking. On a machine with less available memory than the answers need, `init` writes nothing and exits 2 ([Machine detection](#detection)).

Every key, its default and why. The meaning of each key is in the section of its table.

| Key | Default | Why this default | Mark |
|---|---|---|---|
| `[collect] relays` | `"discovered"` (`init` always writes the answer of question 1 as an active line) | the whole network is the product's sentence and the v0.3 target; at v0.3 and v0.4 `"discovered"` means the relays of the seed list plus the relays the user adds, and discovery from events arrives at v0.5; the 20 best hosts give only 64.8% of the distinct events, the 100 best 83.6% (by host, bucket 00 of the test corpus), so a short default list is a biased sample | measured |
| `[collect] networks` | `["clearnet"]` | Tor is a separate legal and technical choice and starts one more service; never on silently | — |
| `[collect] since` | `"all"` | an observatory measures the whole history, and history costs bandwidth once | — |
| `[collect] keep` | `"off"` | the file never deletes unless the user writes it | — |
| `[collect] provenance` | `"all"` | 52 B per event against 368 to 646 B for the rest; without it history loses its per-relay NIP-77 sets | measured (whole test corpus); totals estimate |
| `[collect] default` | `"full"` | every byte an analysis can read stays, and an event can be served back as it was signed | — |
| `[collect] content_max` | `"none"` | the product is a record: it takes nothing from an event unless the operator writes it. 1.07% of the events that staging stores `full` have a content above 16 KiB, and hold 53% of the bytes of content; `init` and `config check` say what `"16KiB"` saves | measured (staging, 12.9 M events, 2026-12-23) |
| `[collect] max_event_size` | `"512KiB"` | 73 of 167.4 M test corpus events (0.00004%) are above 512 KiB; no kind with 1,000 events or more has 0.2% of its events above it; at 1 MiB one small kind is still above 1% of its events, so 1 MiB fixes nothing | start value; shares measured (test corpus, #522) |
| `[collect] auth` | `"off"` | 41 of 1,960 hosts with a NIP-11 document declare `auth_required` (2.1%), 78 of 1,476 relays carry `R auth` in the NIP-66 feed (5.3%); the largest AUTH-gated class, direct messages for the involved key, is closed to every key | measured (test corpus; live NIP-66 feed) |
| `[collect.kinds] encrypted` | `"lean"` | ciphertext has no use for analysis; the encrypted kinds are 9.8% of events and 43.5% of the raw content bytes; the sender, the recipient tag, the time and the size stay. A relay backup writes `"full"` | measured (buckets 00 and 01) |
| ephemeral kinds (no rule) | `skip` | relays do not store them, so history can never cover them | — |
| `[identity] name`, `contact`, `nip05`, `licence` | unset | nobody is named without consent (P12); relays see the software and the operators page; an export states no licence | — |
| `[census] canary` | `[]`: a pool of 9 `active` relays on 9 hosts with the largest share of answered census checks in the last 7 days, 3 per probe ([census.md#canary](census.md#canary)) | a fault of this machine's network reads `unknown`, not a relay fault | start value |
| `[census] directories` | `[]` | an outbound connection only to a list the user names | — |
| `[census] write_probe` | `false` | a write to Nostr needs a key and consent (P12) | — |
| `[census] geo_database`, `asn_database` | `""`: the check is `skip` | the files carry a licence that the user accepts | — |
| `[census.publish] enabled` | `false` | P12: no writes to Nostr without a key and an explicit setting | — |
| `[census.publish] relays` | `[]` | the program never chooses where to publish; required with `enabled = true` before v0.9; from v0.9 empty means served only, by the relay interface | — |
| `[census.publish] key_file` | unset: the identity key | one name per installation on the network | — |
| `[census.publish] extended` | `false` | the extended facts have no known reader on public relays; the published events stay small | — |
| `[census.publish] vantage` | `"auto"`: the 2-character geohash of the egress address from `geo_database`; none when the address is private or no database is given | NIP-66 gives the 10166 `g` so that readers can read the RTT values; 2 characters (about 1,250 × 625 km) name a region, not a house | start value (the length) |
| `[rank] seeds` | `[]`: no ranking | a personalized rank is a point of view; the program never chooses whose | — |
| `[rank.publish] enabled` | `false` | P12: no event signed for the network without a key and an explicit setting | — |
| `[rank.publish] relays` | `[]`: served only, by the relay interface | the program never chooses where to publish; the floor set is tens of thousands of events | — |
| `[search] enabled` | `true` | a searchable archive is part of the product; the search costs about 2.04 × the compressed text of its kinds on disk and memory by the text of the largest part ([What the index costs](#search-cost)); `init --search off` writes `false` | disk measured; memory estimate (text-index study) |
| `[search] kinds` | `"text"` | a person who searches looks for what people wrote: these kinds hold 46% of the content bytes of an event at the default levels, and their search takes about 86 B per event; `"all"` takes about 247 B, for JSON, copied events, ids and ciphertext that no one looks up by a word ([The kinds of the search](#search-kinds)) | measured, test corpus bucket 00 |
| `[alerts] notify` | `"action"` | a message that needs no act teaches its reader to ignore the next one: live 9 s behind sent two in 16 minutes, and each ended by itself | — |
| `[resources] memory` | `init` writes the computed need of the answers, rounded up to a whole GB (required) | never a share of the RAM: the machine may run other services | — |
| `[resources] cores` | `"auto"`: every core of the machine but one, at least one | the history of a network takes every core that it gets (80 to 95% of the 4 cores of staging, measured), and the machine may run other services | start value |
| `[resources.memory_parts] clickhouse`, `collect`, `postgres`, `serve`, `census`, `maintain` | `"auto"`: what the service needs, and the rest of `memory` to ClickHouse and collect | the needs are measured on the release ([Shares](#shares-measured)); a person who knows better writes one part and the others follow | measured |
| `[resources] disk_free_min` | `"auto"`: max(10 GB, 1.2 × the largest record partition), computed again at each governor tick | compaction needs about one partition of free space; a share of the disk leaves terabytes idle on a large disk and too little on a small one | start value |
| `[resources] bandwidth` | `"5MB/s"` | the history of the whole network in about 20 to 33 days: the request budget of the largest hosts sets the end, not bandwidth (`"20MB/s"` ends it 5 to 15% sooner, [deploy.md#history-days](deploy.md#history-days)); 40 Mbit/s fits a common home line | start value; days estimate ([deploy.md#history-days](deploy.md#history-days)) |
| `[resources] transfer_per_month` | `"0"` (no limit) | the project instance has no cap; `init` and `config check` print the expected live traffic next to this key | — |
| `[resources] new_connections_per_second` | `20` | not a measured limit: through a tunnel to a rented server the development host carried 600 of 600 new connections at 20 a second and 1,500 of 1,500 at 50; through the carrier-grade NAT of its ISP its path broke at 20 and at 5 a second and held 1 for an hour (measured, [DECISIONS.md](../../DECISIONS.md)); there the census learns a lower pace ([collect.md#learned-pace](collect.md#learned-pace)). At 20 collect opens the live sockets of the example in about 2.6 min and the census part holds about 5,740 relays ([resources](#resources)) | start value |
| `[resources] requests_per_minute` | `60` | the most that the pace of one relay host grows to, from 18 at the start ([collect.md#pace](collect.md#pace)): four relays gave 42 of 42 answers at one request a second for 42 s (measured, 2026-12-23) | start value |
| `[resources] page_max` | `5000` | the largest answer that 8 of 36 relays gave to one request (measured, 2026-12-23); each relay gets the page that it gives ([collect.md#page](collect.md#page)) | start value |
| `[resources] own_hosts` | `[]` | the program cannot know which machines are the user's, and everywhere else the limits of a host keep it polite | — |
| `[resources] arrivals` | `"35 days"` | a client of `sort=arrived_ms` that was away for a month still goes on from its cursor; 15.6 bytes for each event that arrives in it | start value |
| `[resources] backups` | `"35 days"` | a month of daily backups, and two days more than a part can go without a proof | start value |
| `[resources] quiet_hour` | `"03:00"`; `init` writes the offset of the machine from UTC when the command of the installation gives it, `"03:00+09:00"` | the daily jobs read and write a large part of the record; 03:00 UTC is noon in East Asia | start value |
| `[resources] connections` | `"auto"`: live first, one socket per active relay, then the history pool, at least the history floor of 20 sockets, capped by the collect share | the user cannot know the number, and the program can compute it ([Shares](#shares)) | start value (factors) |
| `[serve] access` | `"private"` | the peer address is never a security boundary; every request needs a token | — |
| `[serve] allowed_origins` | `[]` | no origin may send a token; an anonymous read in `public` mode answers `*` without it | — |
| `[serve] trusted_proxies` | `[]` | `X-Forwarded-For` is believed only from a known proxy; the `edge` subnet of the `proxy` service (without its gateway address) is trusted without this key, by the one rule of [security.md#public-mode](security.md#public-mode) | — |
| `[serve] surfaces` | `["web", "api", "relay"]`, every surface | a surface the user does not want is turned off, not turned on | — |
| `[serve] url` | `""`: none | the program does not know the name under which the world reaches it | — |

Release: v0.3

<a id="init-rule"></a>
## The line between init and the file

`init` asks a question only when all three hold:

1. **The program cannot know it.** It cannot detect, measure or safely compute the answer from other answers.
2. **It changes the installation by a factor or changes its purpose.** Disk, memory or traffic change by 2× or more, or the answer changes which user the installation serves ([product.md#users](product.md#users)).
3. **A newcomer can answer it from their aim, in one line,** without kind numbers or BigBrotr internals.

Every other choice is a key with a default. `init` writes nothing that an answer did not set: Enter at every question gives exactly the key defaults.

| Candidate | 1 | 2 | 3 | Result |
|---|---|---|---|---|
| Which relays | yes | 100× | yes | question 1 |
| What to store of each event | yes | about 640 → 200 B per event, or nothing | yes, by aim | question 2 |
| How far back | yes | about 1.4 billion events of history, or live only | yes | question 3 |
| Memory | the need can be computed; the free share of the machine cannot be known | yes | yes | question 4; default: the computed need |
| Which kinds | yes | 10× for a service that needs four kinds | no: needs kind numbers | flag `--kinds`; the file shows a commented example |
| Encrypted content | yes | about 1.3× the bytes per event | no: needs to know what is encrypted | flag `--encrypted full`; the summary says what is not stored and the line that keeps it |
| Provenance | yes | no: 10 to 15% | no: its traffic cost is hidden | flag `--provenance off` |
| Search, and its kinds | yes; the kinds that people write to be read | about 2.04 × the compressed text of its kinds on disk; memory by the text of the largest part | no: its cost shows only with the size of the archive | flag `--search` (v0.9); the summary prints its cost |
| Where the data goes | can be defaulted (`./data`) and measured | no | yes | flag `--data`; the summary shows the file system and its free space |
| Tor | yes | no: a few % of relays, 256 MiB | yes | key `networks`: a separate legal and technical choice |
| Disk guard, connections | computable | — | no | computed; key as override |
| Bandwidth, monthly transfer | partly | yes on a metered host | yes | keys; the summary shows the expected traffic and the key that caps it |
| NIP-66, AUTH, serve access, alert targets | — | — | needs keys, consent or a secret URL | never in `init` |
| `keep` | yes | yes | yes | never asked: when the disk reaches the history guard in less than 3 months at these answers, the summary says so and writes the proposed `keep` as a commented line |

The figures in the table are estimates from [deploy.md#sizing](deploy.md#sizing) and the kind shares of [data.md#kind-groups](data.md#kind-groups).

Release: v0.3

<a id="questions"></a>
### The four questions

| # | Question | Answers | Flag | Default | Written into the file |
|---|---|---|---|---|---|
| 1 | Which relays? | `discovered`: every active relay of the registry · `seeds:N`: the best N relays of the seed list on the networks of the file ([below](#seeds-networks)) · your own URLs | `--relays discovered\|seeds:N`, `--relay <url>` (repeatable) | `discovered` | `relays = "discovered"`, or the list of URLs; `seeds:N` is written as the N URLs, never as a name |
| 2 | What to store of each event? | `full` · `lean` · `meta` (the [level](#levels) names); from v0.5 also `nothing`: measure relays only | `--store full\|lean\|meta\|nothing` | `full` | `full`: nothing. `lean`: `default = "lean"`. `meta`: `default = "meta"` and `encrypted = "meta"`. `nothing`: `default = "skip"` and `encrypted = "skip"`. Beside them the two lines of [the requests](#requests-whole) |
| 3 | How far back should history go? | `all` · a duration (`180d`) · a month (`2025-01`) or a date · `none` (live only) | `--since` | `all` | `since`, unless `all`: a duration in its long form (`180d` → `since = "180 days"`), a month as its first day (`2025-01` → `since = "2025-01-01"`) |
| 4 | How much memory may BigBrotr use? | a size | `--memory` | the computed need of answers 1 to 3, rounded up to a whole GB; with search on, at least the `memory` of the row of the estimated month in [What the index costs](#search-cost) | `memory` |

At v0.3 and v0.4 `"discovered"` means the relays of the seed list plus the relays the user adds (`bigbrotr relay add`); discovery from events arrives at v0.5.

<a id="seeds-networks"></a>**The seed list and `networks`.** The seed list also holds relays on Tor, and the file that `init` writes reads `clearnet`. So `seeds:N` takes the best N lines on the networks of the file, and every count and estimate of the list, of `init` and of `config check`, reads those lines alone. Each line keeps its numbers, which count the lines above it that the file does not read: an estimate is never too low for that. With fewer lines than N the file has all of them, and `init` says how many, and that `networks` brings the others. Test: `init::seeds_on_the_networks_of_the_file`.

The other flags, which no question asks:

| Flag | Written into the file |
|---|---|
| `--kinds <list>` (numbers and closed ranges, for example `0,3,10002,10050`) | `default = "skip"`, `encrypted = "skip"`, and one line per kind or range at the level of question 2, each with the name of the kind as a comment |
| `--encrypted <level>` (`full` in the documentation; any level is accepted) | `encrypted = "<level>"`, in place of the `encrypted` line that `--store` or `--kinds` would write |
| `--provenance off` | `provenance = "off"` |
| `--content-max 16KiB` | `content_max = "16KiB"` |
| `--search <kinds>` (`off`, `text`, `all`, or a list as for `--kinds`; v0.9) | `[search] enabled = false` for `off`; `[search] kinds` for `all` and for a list; nothing for `text`, the default |
| `--data <dir>` | nothing in `bigbrotr.toml`: the data folder goes into `.env` ([deploy.md#compose](deploy.md#compose)) |
| `--yes` | nothing: no questions; every question takes its flag or its default |
| `--force` | nothing: `init` writes the files on a machine below the smallest supported memory, for another host ([Machine detection](#detection)) |
| `--backup <url>` | nothing in `bigbrotr.toml`: the backup target goes into `.env` as `BIGBROTR_BACKUP_URL` ([deploy.md#backup](deploy.md#backup)); a URL that is not `file://` or `s3://` exits 2 |

`--store meta` also writes `encrypted = "meta"`, and `--store nothing` and `--kinds` also write `encrypted = "skip"`, because `encrypted` ranks above `default` ([Kinds](#kinds)): without that line the encrypted kinds would stay `lean` and be stored richer than every other kind. `--encrypted` wins over the `encrypted` line that `--store` or `--kinds` would write: `--kinds 0,3 --encrypted full` writes `encrypted = "full"`. The file then says the truth on its own.

<a id="requests-whole"></a>**The requests stay whole.** Each file of `init` that stores any event stores the deletion and vanish requests at `full`: where its other lines would give less, `init` adds `"5" = "full"` and `"62" = "full"`, with the comments `# deletion requests: kept whole, so each proves itself` and `# vanish requests: kept whole, so each proves itself`. Without the requests deleted events show as live ([Filters](#filters)). A request can end in a removal for good (`prune --marked`), so it must prove itself, in this record and in one that imports it, and that takes its content, which is small ([deploy.md#request-bytes](deploy.md#request-bytes)).

`--store nothing` (from v0.5) makes every kind `skip`. When every kind resolves to `skip`, collect does not run: `config env` writes `scale: 0` for the `collect` service ([deploy.md#services](deploy.md#services)), and the census measures the relays that `relays` names. This is the monitor-only installation. `config check` says it in a note: `collect does not run: every kind is skip; census measures the relays of [collect] relays`.

Release: v0.3; `--store nothing` v0.5

<a id="init-files"></a>
### What init writes into bigbrotr.toml

- A header of six comment lines, always in this form and order: `# bigbrotr.toml · written by bigbrotr init <version> on <date>`; `# this machine: <cores> cores · <total> GB RAM (<available> GB available) · <free> free on <data folder> (<disk type>)`; `# answers: relays <answer> · store <answer> · since <answer> · memory <size>` (plus `kinds`, `encrypted` or `provenance` when a flag set them); `# same file: bigbrotr init --yes` followed by the flags of every answer that differs from its default, `--memory` only when it differs from the computed need; then `# A line that starts with "#" shows the default and why. The value of every key: bigbrotr config check -v` and `# Check a change before a restart: bigbrotr config check`.
- `relays` (the answer of question 1) and `memory` as active lines, always, and the keys an answer or a flag set, each with a comment that says why.
- Every other key of the release as a commented line that shows its default and its reason, in the order of its table in this file. An earlier release writes only the keys it knows.
- The keys that a person rarely sets (`canary`, `directories`, `connections`, `new_connections_per_second`, `requests_per_minute`, `page_max`, `own_hosts`, `arrivals`, `backups`, the parts of `[resources.memory_parts]`) stand last, after `# advanced: rarely set; to set one, write its line under the name of its table`, each below the name of its table in a comment. TOML does not take one table twice, so their lines are for copying; a key in another table than its own is an error that names its table.
- A commented example of a kind list in `[collect.kinds]`.
- With `seeds:N`: the URLs in coverage order, with the date of the seed list and the share of events they covered as a comment.

The estimates that `init` prints (disk per month, history once, live traffic per month, the memory need, months until the history guard) read the header of the seed list that ships with the release (`config/seeds.txt`, [census.md#seeds](census.md#seeds)), never a constant of the code: the network rate, the bytes per kind, the NIP-77 share `f` (the range of the bytes of the history download, by the model of [collect.md#traffic](collect.md#traffic); a seed list with no `nip77_share` line gives those bytes as `null`, and the text says why), and for each line the cumulative event share and the mean relays per event of the first N lines. For `seeds:N` the rate is the network rate × the share of the first N lines, and r is the mean relays per event of those lines; for `"discovered"` the rate is the network rate and r is the relays per event that the staging instance measured over its whole registry (a header line too). For another choice from the seed list, one relay of it included, the copies are those that each relay serves alone, together ([census.md#seeds](census.md#seeds), "Per line"); the events are no more than the copies and no more than the share of the last of these lines, and since the list does not say how many of them are the same, the sizes on the disk say "at most". For a listed URL that is not in the seed list the disk and traffic estimates say `unknown until 24 h of collection`, and `status` prints them then. The check of `transfer_per_month` cannot wait for that: there such a relay counts as the relay with the most events on the list, at least 17.8% of the network (the largest relay of the test corpus, for a list of small relays), and the text says so.

The download of history follows the answers: its bytes and its days go with the share of the history events that `since` and the kinds ask for, and its bytes also with the events of the relays and with r × 35 ÷ the relays per event of the whole registry, because history finds an event on 35 relays ([deploy.md#sizing](deploy.md#sizing)); a part of a day counts as one. The days are those of [deploy.md#history-days](deploy.md#history-days): the range of 20 MB/s from `bandwidth = "20MB/s"` up and with no limit, else the range of 5 MB/s, and below `"5MB/s"` the text says that `bandwidth` can set the end.

Months until the history guard use one rule: (free space − history once − the history guard) ÷ disk per month, where the history guard is the one of the steady partition size: 5/3 × max(10 GB, 1.2 × one month of `events` at the answers' rate) ([resources](#resources)). With search on, history, a month and the partition each count their text index ([What the index costs](#search-cost)): a partition of ClickHouse holds it. At 3 M events a day a month of `events` is 25.7 GB and its text index 7.8 GB, so `disk_free_min` is about 41 GB and the history guard about 68 GB; with search off, 31 GB and 52 GB (estimate). When the result is below 3 months, the summary says so and writes a proposed `keep` as a commented line: free space − 2 × that history guard, rounded down to 10 GB ([keep](#keep)). A disk with no room for that size gets the line of the default.

Exit check of v1.0, the same sentence in every file that states it: in the 7-day run, the bytes per event of each kind group that holds at least 1% of the events, and the bytes per event in total, are each inside the range that `init` prints, or within 30% of its middle, that of the two printed numbers; so a group with one number has ±30% of it ([../EXIT.md#v1.0](../EXIT.md#v1.0)).

Release: v0.3

<a id="detection"></a>
### Machine detection

`init` reads the machine for three uses only:

- to print facts: cores, total and available RAM (`MemAvailable`), the free space and type of the disk under the data folder, how fast that disk and the processor are, and the most relays that the machine carries with the memory for them ([deploy.md#host-probe](deploy.md#host-probe));
- to check feasibility: the computed memory need against the available RAM, the months until the history guard at the answers given, and the speed of the disk and of the processor against the need of the relays;
- to write the settings of the engines and the limits of the processor from `memory` and `cores`, through `config env`.

It never uses the machine to choose relays, kinds, the level or the history window, to take more memory than the need, or to set `keep` or any deletion. When the need does not fit, `init` says so and names the narrower answers that fit, with their numbers: the largest `seeds:N` whose computed need fits in the available memory, or a shorter `since`. Search is on by default, so from v0.9 it also names `--search off`: before the others when the text index is the part that does not fit, else with the larger `seeds:N` or the longer `since` that it leaves room for. It changes nothing itself. With `--yes` it writes the file and prints the same warning, and `config check` repeats it. With less memory than the need, the relays beyond the live sockets get the daily `req` revisit ([Which relays](#which-relays)), and the sessions record what was covered.

When the available memory is below what the services need together at the answers (`"3GB"`, more with Tor or the ranking), no answer fits: `init` says that BigBrotr does not run on this machine, names the smallest supported machine ([Defaults](#defaults)), writes nothing and exits 2, with `--yes` too. `--force` writes the files anyway, for a file prepared here for another host; `config check` on this machine then warns that `memory` is above the available RAM.

Release: v0.3

<a id="init-tests"></a>
### How the answers are tested

1. **Golden files** (`init::golden_files`). For every valid combination of the flag forms (relays 3 × store 4 × kinds 2 × encrypted 2 × provenance 2; store 3 before v0.5; from v0.9 `--search off` with each value of provenance, and `--search all` and a list with the default one), `init --yes` writes a file byte-identical to its golden copy. The test fixes the machine facts (16 cores, 64.0 GB RAM with 58.2 GB available, 3.6 TB free) and the clock, so the header and the memory line do not depend on the runner. `config check --strict` passes on every golden file with no warning, except the files with `--provenance off` and those where `--search` lists a kind that `--store` keeps without its content: these carry a warning by design, so `--strict` exits 3 on them by intent. From v0.9 the test also checks the need of question 4 with and without search: with search on it is the larger of the need of [Shares](#shares) and the `memory` of the row of the estimated month in [What the index costs](#search-cost); with `--search off` it is the need of [Shares](#shares) alone. Enter at every question equals `init --yes` with no flags; its active lines are `relays` and `memory` only. One more golden case, `init::refuses_below_smallest_memory`: a machine with 3.4 GB available, where `init --yes` writes nothing and exits 2, and `init --yes --force` writes the default file.
2. **Two load tests named by what they test:** the smallest supported memory (`"3GB"`, with `--relays seeds:20`, [flow.md#load-test](flow.md#load-test); a fast row on replay in [../EXIT.md#v0.3](../EXIT.md#v0.3)), and the whole network with the computed memory (the scale test: one step at v0.3, the whole test a row of [../EXIT.md#v1.0](../EXIT.md#v1.0)).
3. **Estimate check:** the exit check above, in its one sentence.
4. **Seed check:** a release fails when `config/seeds.txt` is older than 60 days, or when a seed URL is an alias or a second URL on the same host ([census.md#sources](census.md#sources)).

Release: v0.3 (`init` with the four questions; `--store nothing` at v0.5)

<a id="tables"></a>
## The tables

| Table | Family | Read by | From |
|---|---|---|---|
| `[collect]`, `[collect.kinds]` | what to collect and store | collect; census, maintain and `migrate` read some keys ([How a change is applied](#reload)) | v0.1 |
| `[identity]` | who runs the installation, as relays and readers see it | collect, census, maintain; the read commands, `export` and serve read `name` and `licence` | v0.4 (`name`, `licence`), v0.5 (`contact`, `nip05`) |
| `[census]`, `[census.publish]` | what to measure and publish | census | v0.3 (`canary`), v0.5 (the rest) |
| `[rank]`, `[rank.publish]` | the seed keys of the ranking; whether to publish it as NIP-85 | maintain; census reads `[rank.publish] relays` | v0.10 |
| `[resources]` | how much of the machine | every role, `config env` | v0.1 |
| `[serve]` | who may read the instance | serve | v0.6 |
| `[search]` | whether the text index of NIP-50 search is built, and over which kinds | maintain | v0.9 |
| `[alerts]` | which alerts are messages | maintain | v0.6 |

What is not in the file, and where it lives:

| What | Where | Why not in the file |
|---|---|---|
| Engine passwords (also `ch_reader_public` of the public reader user, v0.6), the identity key, the probe key, the NIP-85 secret (`nip85_key`, v0.10), serve tokens, the serve cookie key (`serve_cookie_key`, v0.6), backup credentials, alert target URLs | files named by `BIGBROTR_*_FILE` (`BIGBROTR_IDENTITY_KEY_FILE`, `BIGBROTR_PROBE_KEY_FILE`, `BIGBROTR_NIP85_KEY_FILE`, `BIGBROTR_TOKENS_FILE`, `BIGBROTR_NOTIFY_URL_FILE`, `BIGBROTR_HEARTBEAT_URL_FILE`, …; the list is in [security.md#secrets](security.md#secrets)), mounted as Docker secrets or mode 0600 files | a secret never goes into a file that people copy, show or back up |
| Engine addresses, listen address, ports, the data folder, the name of the installation in notifications, the MTU and IPv6 of the Compose network | `compose.yaml`, `compose.override.yaml`, `.env`: `BIGBROTR_CLICKHOUSE_URL`, `BIGBROTR_POSTGRES_URL`, `BIGBROTR_LISTEN`, `BIGBROTR_TOR_PROXY` (default `socks5h://tor:9050`), `BIGBROTR_DATA`, `BIGBROTR_INSTANCE` (written by `init`: the name of the install folder; `[identity] name` wins when set), `BIGBROTR_MTU` (default 1280) and `BIGBROTR_IPV6` (default `true`; both [deploy.md#network](deploy.md#network)) | facts of the machine, not of the product |
| Backup target | `BIGBROTR_BACKUP_URL` (`file:///…` or `s3://…`) plus a credentials secret | an address with credentials, closer to secrets than to collection choices |
| Alert targets | two optional secret files: `notify_url` (`BIGBROTR_NOTIFY_URL_FILE`: maintain posts there the alerts that `[alerts] notify` names, when they start and when they end) and `heartbeat_url` (`BIGBROTR_HEARTBEAT_URL_FILE`: one request every 5 minutes, start value, while the status verdict is not `fail`, for a dead-man service outside the host); either works without the other. `config check` refuses an alert target written in the file and names the secret file ([Errors](#errors)). Alert rules: [flow.md#alerts](flow.md#alerts); setup: [deploy.md#monitoring](deploy.md#monitoring) | a chat or webhook URL is a credential |
| Relays added, blocked, unblocked | registry in PostgreSQL, through the CLI | state, applied at once, kept across file changes |
| Epoch, per-relay limits, governor thresholds, memory shares, job schedules | code constants ([Constants](#constants)) | each exposed constant is a contract and an untested combination |
| Scheduled exports | a host timer that calls `bigbrotr export` | an export is a command with a filter, not a state |

Release: v0.1

<a id="collect"></a>
## [collect]

Defaults and their reasons: [Defaults](#defaults).

| Key | Type | Meaning | From |
|---|---|---|---|
| `relays` | array of URLs, or `"discovered"` | which relays get an actor ([Which relays](#which-relays)) | v0.1 (list, required), v0.3 (`"discovered"`, the default) |
| `networks` | array of `"clearnet"`, `"tor"` | which networks are contacted; each overlay network turns on its proxy service | v0.1 (`clearnet`), v0.5 (`tor`) |
| `since` | `"all"`, a date `"YYYY-MM-DD"`, a duration (`"180 days"`), or `"none"` | oldest `created_at` that history asks for ([Time window](#time-window)) | v0.2 |
| `keep` | `"off"`, a duration in months or years (`"18 months"`), or a size (`"400GB"`) | the oldest whole `created_at` months are removed by maintain past the duration or above the size ([keep](#keep)) | v0.4 |
| `provenance` | `"all"` or `"off"` | write sightings or not ([Provenance](#provenance)) | v0.3 |
| `default` | level: `"full"`, `"lean"`, `"meta"` or `"skip"` | level of a kind that no rule covers ([Levels](#levels)) | v0.3 |
| `content_max` | `"none"`, or a size, `"1KiB"` to `"512KiB"` | an event of a kind that people do not read, with a larger content, is stored `lean` ([Large contents](#content-max)) | v0.5 |
| `max_event_size` | size, `"1KiB"` to `"512KiB"` | an event whose canonical size is larger than this is rejected and counted; the WebSocket message limit is this value + 1 KiB ([Event size](#event-size)) | v0.1 |
| `auth` | `"off"` or `"on"` | `"on"`: answer NIP-42 challenges with the identity key after a relay refuses a read ([AUTH](#auth)) | v0.5 |
| `[collect.kinds]` | table: rule → level | level per kind, range, the `encrypted` group or NIP-01 class ([Kinds](#kinds)) | v0.3 |

Release: per row

<a id="levels"></a>
## Storage levels

A level says how much of an event of a kind is stored. Verification always happens first, on the whole event, at admission ([collect.md](collect.md)): the id is computed again and the signature is checked. The level decides only what is written after that. A `lean` or `meta` event was checked exactly as much as a `full` one.

| Level | Stored fields | Not stored |
|---|---|---|
| `full` | `id`, `pubkey`, `created_at`, `kind`, `tags`, `content`, `sig`, plus `content_len` | nothing |
| `lean` | `id`, `pubkey`, `created_at`, `kind`, `tags`, `sig`, plus `content_len` | `content` (stored as `''`) |
| `meta` | `id`, `pubkey`, `created_at`, `kind`, the tags `d` (addressable kinds) and `expiration`, plus `content_len` | the other `tags`, `content`, `sig` (stored as zeros) |
| `skip` | nothing; the event is counted per kind in its session | everything |

`content_len` is the byte length of the received content. It is not signed; it keeps byte statistics exact at every stored level. The levels are ordered: `full` > `lean` > `meta` > `skip`. In the schema they are `meta = 10`, `lean = 20`, `full = 30`, so the version rule of `events` keeps the richest row, except of a marked event that was lowered ([Marked events](#marked)), and a future level can sit between two of them ([data.md#events](data.md#events)). The same three names are the answers of the `init` store question: one vocabulary.

Why the signature stays at `lean` and not at `meta`: the id is the sha256 of six fields and the signature signs the id. At `lean` the id, the tags and the signature stay, so if the content comes back later from another source, the id and the signature can be checked without trust. At `meta` the fields that the id covers are gone, so a signature would only prove "key P signed hash E"; `meta` is for counting and dating.

What each level still allows:

| After storage | `full` | `lean` | `meta` | `skip` |
|---|---|---|---|---|
| Verification at admission, on the whole event | yes | yes | yes | no: counted before the check, marked unverified |
| Check the signature again later | yes | yes (on the id) | no | — |
| Prove that the id matches the fields | yes | no | no | — |
| Provenance and NIP-77 sets (need id and `created_at`) | yes | yes | yes | no |
| Queries by tag (`#e`, `#p`, `#t`, `#d`) | yes | yes | only `#d` of addressable kinds | no |
| Current state of replaceable events | yes | yes (a `lean` kind 0 has no profile fields) | yes | no |
| Deletion and vanish marks (kinds 5 and 62) | yes | yes | no: the `e`, `a` and `relay` tags are gone | no |
| Text search (v0.9) | yes | no | no | no |
| Serve the event back (API, archive relay, JSONL) | yes, a valid signed event | API: partial object, `"level": "lean"`, `content` null; never on the archive relay or in JSONL | API: partial object, `"level": "meta"`, `content`, `tags` and `sig` null | no |
| Export | Parquet and JSONL | Parquet only, with the level column | Parquet only | the manifest names the kind as skipped |
| Counts of events, authors, bytes per kind | exact | exact | exact | copies seen per session, unverified |

Size per event, whole test corpus in ClickHouse (167.4 M events, content mean 539 B raw; development disk):

| Level | Bytes in `events` | Source |
|---|---|---|
| `full` | 447 B (content 278, tags 66, sig 64, id 32, pubkey 7, time 2) | measured, whole test corpus |
| `lean` | about 169 B | estimate: the measured columns without content |
| `meta` | about 42 B | estimate: the measured id, pubkey, time and kind columns |

Content in newer data is larger than in this test corpus, so `full` grows with it; `lean` and `meta` do not.

The one rule that no line of the file shows: ephemeral kinds (20000 to 29999) are `skip` unless a rule names them by number or range. Relays do not store them, so history never covers them. An explicit number or range in 20000 to 29999 at `meta` or `full` is allowed: those kinds are collected live only, and their coverage is always "unknown" ([collect.md#sessions](collect.md#sessions)). `lean` for an ephemeral kind is an error, because its signature can never be checked against a body that comes back later. `config check` prints the rule as a default.

Release: v0.3 in the file; the level column is settled in the schema at the tag `0.1.0`; frozen at v1.0.

<a id="content-max"></a>
## Large contents

A level says what is stored of a kind; `content_max` says it of one event. A few authors use relays as a store of files and of program state: on staging the events with a content above 16 KiB are 1.07% of those stored `full` and hold 53% of the bytes of content (measured, 12.9 M events, 2026-12-23). The largest of these kinds are 30078, 9467 and 7250, but one author with a kind of its own can hold half of an archive, so no list of kinds finds them.

With `content_max = "16KiB"` an event is stored `lean` when its kind is at `full`, people do not read its kind, and its content is longer than 16,384 bytes; at 16,384 bytes it is stored `full`. The id, the author, the time, the tags, the signature, the size and every sighting stay: the content goes. The kinds that people read are those with the flag `text` in the registry ([data.md#kind-registry](data.md#kind-registry)), the default of the search too; they have no limit. A kind at `lean`, `meta` or `skip` keeps its level at any size.

- One function gives the level of an event from its kind and its size, `KindPolicy::level_of`; collect, an import and a refetch use it, so the same event has the same level by each way in. `config_log` keeps the limit of each start ([data.md#small-record](data.md#small-record)).
- A refetch ([cli.md#refetch](cli.md#refetch)) asks for no content that the limit leaves out. When the limit goes up, or to `"none"`, `bigbrotr refetch --kinds 0-65535` asks the relays for the contents that fit now, and `facet_month` is rebuilt as after a raise of a level ([statistics.md#level-raise](statistics.md#level-raise)).
- A lower limit takes nothing that is stored.
- The default is `"none"`. `init` and `config check` say what `"16KiB"` saves: by the header of the seed list ([census.md#seeds](census.md#seeds)), and `config check` by the archive once there is one. That reads the partitions of `events` with the most content, up to 50 M rows, for 15 s at most, and takes their share of the content before compression. A large content compresses less than a short one (to 71% of its bytes against 32%, measured on 523,848 events of bucket 00), so the saving is larger than the number.

Tests: `policy::content_max_limits_what_nobody_reads`, `import::a_large_content_as_collect_stores_it`, `refetch::a_limited_content_is_not_asked`, `level_raise::a_higher_content_max_is_a_raise`, `large::is_what_the_limit_leaves_out`.

Release: v0.5

<a id="kinds"></a>
## Kinds, ranges, the encrypted group and classes

A rule has a kind, a range, the group `encrypted` or a NIP-01 class on the left and a level on the right. Kinds go from 0 to 65535 (the column is `UInt16`); an event outside that range is rejected at admission.

| Left side | Meaning | Example |
|---|---|---|
| `"7"` | one kind, in quotes, no leading zeros | `"7" = "meta"` |
| `"30000-30099"` | a closed range, both ends included | `"30000-30099" = "lean"` |
| `encrypted` | the kinds whose content is ciphertext by their NIP (list below) | `encrypted = "full"` |
| `regular`, `replaceable`, `addressable` | a NIP-01 class | `replaceable = "full"` |
| `default` (in `[collect]`) | every kind that no rule covers | `default = "lean"` |

The class `ephemeral` is not a valid left side: ephemeral kinds are reached only by number or range ([Levels](#levels)). The kinds 45 to 999 and from 40000 up have no NIP-01 class; only numbers, ranges and `encrypted` reach them.

Precedence: the most specific rule wins. A single kind beats a range; a narrower range beats a wider one; a range beats `encrypted`; `encrypted` beats a class; a class beats `default`. Two ranges that overlap without one containing the other are an error. So the level of a kind never depends on the order of lines.

`config check --kinds <list>` explains the level of each kind of a comma-separated list: the rule that decides it, the line of the rule and the NIP-01 class, then what the request filters ask for ([below](#filters)). Screen: [config/check-kinds.txt](../../crates/bigbrotr/screens/config/check-kinds.txt).

Test: `check::kinds_flag`.

Release: v0.3

<a id="encrypted"></a>
### The encrypted group

| Kind | What it is | NIP |
|---|---|---|
| 4 | encrypted direct message | NIP-04 |
| 13 | seal | NIP-59 |
| 445 | group event (MLS) | Marmot (NIP-EE) |
| 1059 | gift wrap | NIP-59 |
| 1234 | draft checkpoint | NIP-37 |
| 7374, 7375, 7376 | Cashu wallet tokens and history | NIP-60 |
| 10013 | private event relay list | NIP-37 |
| 17375 | Cashu wallet | NIP-60 |
| 30024 | long-form draft, self-encrypted with NIP-04 (NIP-23 now sends drafts to NIP-37; still on relays: 430 events in test corpus buckets 00 and 01, measured) | NIP-23 |
| 31234 | draft wrap | NIP-37 |

The group is the lines of the kind registry with the mark `encrypted` ([data.md#kind-registry](data.md#kind-registry)): the code holds no second list. A kind is in the group only when its NIP says that its content is ciphertext. A kind that is only heavy or carries application data (30078) is not in it, and neither is a kind whose content may hold some encrypted items (the NIP-51 lists). Ephemeral ciphertext kinds (21059, 24133, the NIP-47 requests) are not in it: they follow the ephemeral rule. In the test corpus the group is 9.8% of events and 43.5% of the raw content bytes; kinds 4 and 1059 alone are 58% of the compressed content (measured on buckets 00 and 01; the compressed share on bucket 00). With `encrypted = "lean"` the default event takes about 480 B in total instead of about 640 B with every kind `full` (estimate, from the coefficients of [deploy.md#sizing](deploy.md#sizing)).

The group is a storage group only: it decides how much of an event is stored, never what a session can prove. Which kinds a relay serves only to an authenticated party, so that their absence is never claimed, is a separate set, `restricted` (kinds 4, 78, 1059 and 30078), owned by [collect.md#restricted](collect.md#restricted) and part of the logical model; this file has no key for it. The group is the only named list of kinds in the file. It is defined by a fact of the protocol, not by taste, so it changes only when a NIP defines a new ciphertext kind. Such a change comes with a release: its notes name the kind, and `config check` after the upgrade shows the kind's new level as a change against the running configuration, so nothing changes without a line the user can read. A user who wants another level for one encrypted kind writes that kind by number, which ranks above the group. No other themed group (`dm`, `social`) exists: `init --kinds` expands a list into numbers once, and the file holds only numbers.

Release: v0.3

<a id="filters"></a>
### What the request filters ask relays for

- With at most 64 kinds kept in total (start value), the REQ and NEG-OPEN filters list the kept kinds, so relays send nothing else: `default = "skip"` and a short list, the form that `init --kinds` writes, or an open default whose rules skip all the other kinds. The filters of history count without the ephemeral kinds, which they never ask for.
- Otherwise history asks for all kinds and admission drops the skipped ones: NIP-01 filters have no negation. Live asks for the known kinds, those that a NIP names and those of the record, when the levels keep more than half of the kinds that relays store (the default); else for all kinds, as history does ([collect.md#live-filter](collect.md#live-filter)). `config check` says which case applies, and with no collect to run `none: collect does not run`.
- `skip` inside an open default: relays keep those events and list their ids in NIP-77 sets, so every audit would fetch them again to drop them. The dedupe map holds the newest dropped ids as skipped; `config check` warns and proposes `meta` (about 42 B per event, estimate), which stops the refetch.
- Kinds 5 and 62 carry the deletion and vanish requests. When a file stores an event and has one of the two below `full`, `config check` warns and proposes `"5" = "full"` and `"62" = "full"`: at `skip` and `meta` deleted and vanished events show as live ([data.md#current-state](data.md#current-state)), at `lean` a request proves nothing in another installation ([The requests stay whole](#requests-whole)). Tests: `init::every_answer_keeps_the_requests_whole`, `check::requests_below_full_warn`.

A kept ephemeral kind (`"24133" = "full"`) is asked from live only: relays do not keep it, so its history has no coverage and `config check` says `24133 is ephemeral: only live asks for it, history does not`.

Open: the limit of 64 listed kinds waits for a measurement of the filter length that real relays accept (the 7-day run of v1.0; the soak on staging reports it earlier, [code.md#staging](code.md#staging)).

Release: v0.3

<a id="provenance"></a>
## Provenance

| Value | What collect writes |
|---|---|
| `"all"` (default) | one sighting per relay and event: the relay, the first time the event was seen there (milliseconds), and the method (`live`, `req`, `neg`) |
| `"off"` | no sighting at all, and no relay link of any kind. There is no "first relay only" form. |

What `off` costs and what it loses:

| | `all` | `off` |
|---|---|---|
| Bytes per event for provenance | 52 B: 9.69 sightings × 5.38 B (measured, whole test corpus after the alias merge, times in seconds); live times in milliseconds add 1.53 B per sighting (measured on the live staging record, [data.md#codecs](data.md#codecs)), about 67 B per event in total (estimate) | 0 |
| Which relays had an event, presence and absence, replication, overlap, arrival spread, respect of deletions | yes | "not recorded" for the period |
| Relay statistics (`relay_day`, `seen_only_here`, `overlap`, …; they read sightings) | yes | not built for the period ([statistics.md](statistics.md)) |
| History and audit with NIP-77 | a local set per relay: only differences travel, 64 B per id once (measured) | no set per relay: each full audit round downloads the ids of every relay again (about 3.1 TB per round at 1.4 billion events, estimate) |
| `gone` and `back` transitions | yes | no |

Provenance is never an `init` question: it saves 10 to 15% of the bytes per event (estimate) and its cost in traffic is hidden. The flag `init --provenance off` writes the key.

Provenance can be turned off after it was on, and on again. Collect records each change with its start time. A question about a period without provenance answers "not recorded", never "zero relays". Turning it on again writes sightings from that moment; for the past, the audit rebuilds presence as `neg` and `req` sightings, but never the arrival times. The tables are separate and split by month, so no row moves.

`config check` with `provenance = "off"` prints a warning (not an error): the refetch cost per audit round and the reads that will show "not recorded".

Why `off` keeps nothing: the first relay alone means nothing.

Release: v0.3

<a id="which-relays"></a>
## Which relays

| Value of `relays` | Which relays get an actor | What happens to a new relay |
|---|---|---|
| `["wss://…", …]` | only the listed ones, after the canonical form of the URL rules ([census.md#url-rules](census.md#url-rules)); a duplicate after normalization is a warning; a listed URL that the registry knows as an alias is replaced by its target relay, with a warning that names both; a listed URL that is new enters the registry as `active` | nothing: the user adds it to the file |
| `[]` | none. The installation holds what you import ([data.md#import](data.md#import)): collect and the census do not run (a census runs there only to send the ranking to the relays of `[rank.publish]`), and the levels of `[collect]` still say what of an imported event is kept. `config check` says so in a note | nothing: a relay that an import names enters as `dormant` |
| `"discovered"` (the default) | every active relay of the registry in `networks` | a relay added with `bigbrotr relay add`: the census validates it and makes it active; from v0.5 the census also discovers it |

A relay also passes three more filters: its network is in `networks`, its state is `active` (not `blocked`, not `dormant`), and it is not an alias of another relay. An alias is never connected ([census.md](census.md)).

With `"discovered"` the registry starts from the seed list that ships with the release (`config/seeds.txt`) and validation steps 1 to 3 ([census.md#sources](census.md#sources), [census.md#validation](census.md#validation)). At v0.3 and v0.4 `"discovered"` means the relays of the seed list plus the relays the user adds (`bigbrotr relay add`); discovery from events arrives at v0.5. The seed list is made from the project's staging instance: alive, answers, serves verified events, readable without AUTH or payment, not an alias, one URL per host, in greedy coverage order, so its first N lines are the best N relays. The `init` answer `seeds:N` writes those N URLs into the file as a list, with the date of the list as a comment; `config check` then reports listed relays that are no longer active.

`bigbrotr relay add <url>` creates a candidate in the registry and validates it at once. With `"discovered"` a validated relay is connected without a restart. With a list, the command prints the line to add to the file; the file stays the one source of "what is collected".

The live sockets are the number that the collect share holds after the fixed parts and the history floor of 20 sockets ([Shares](#shares)), with at most 32 live sockets per non-CDN address ([Constants](#constants)): live comes before the history pool, never after it. When the active relays are more than the live sockets, the relays left out get no live socket: they get the daily `req` revisit of the last 48 h ([collect.md#scheduler](collect.md#scheduler)), so their events arrive within a day, without arrival times in milliseconds. There is no rotation. `bigbrotr status` and `config check` name the relays out of live and their count.

Census measures the relays that collect has: with a list, the listed relays; with `"discovered"`, the whole registry. Census runs without collect in the monitor-only installation ([product.md#roles](product.md#roles)).

No `top:N` form and no patterns in the file: both would change the collected set without the user knowing.

Release: v0.1 (list), v0.3 (`"discovered"`, from the seed list and validation), v0.5 (discovery grows it)

<a id="time-window"></a>
## Time window

One grammar for durations in `since` and `keep`, the same on the command line ([cli.md#grammar](cli.md#grammar)): a whole number and a unit, long (`"180 days"`, `"12 months"`, `"2 years"`; the singular too) or short (`"180d"`, `"12mo"` or `"12m"`, `"2y"`). `since` also takes `"all"` (the default: no lower bound), a date `"YYYY-MM-DD"` (UTC) or `"none"` (live only, no history). `keep` takes months or years, or a size (`"400GB"`), because it removes whole months. `init` writes the long form: `--since 180d` becomes `since = "180 days"`, and `--since 2025-01` the first day of the month, `since = "2025-01-01"`. Durations resolve when the role starts; `config check` prints the resulting date.

`since` limits what history asks for, not what is kept. It does not limit the present state of people: the newest profile, contact list and relay list of each author (kinds 0, 3 and 10002) are asked down to the bottom of each relay, whatever `since` and `keep` say, and stand in the record with their own date ([collect.md#present-state](collect.md#present-state)). So are the requests to vanish, but not those to delete one event: a profile from before `since` can be one that its author asked to delete, and no answer here knows it. The way to leave them out is the level `skip` of their kind, or `since = "none"`, which asks no history at all. An event older than `since` that arrives live, or with another event, is kept: an arrival is an observed fact with its own first time. Live has no window: it starts at the EOSE of the subscription.

| Change | What happens | What does not happen |
|---|---|---|
| `since` further back | the planner opens the new windows; relays get them when the governor gives credit | no covered window is asked again |
| `since` further forward | history stops asking for the oldest months, but for the present state of people | no row is deleted |
| `since` in the future | error | — |
| event with `created_at` before 2020 or after 2040 | kept in one of the two overflow partitions ([data.md#partitions](data.md#partitions)) | it does not open new partitions |
| `since` older than `keep` | history asks from the first month that `keep` keeps ([#keep](#keep)) | no older month is asked, but for the present state of people; an import or a republished event can still bring one |

Release: v0.2 (`since`), v0.4 (`keep`)

<a id="event-size"></a>
## Event size limit

`max_event_size` is the one global size limit. It is measured on the canonical compact NIP-01 serialization of the event: the bytes that the id hash covers, plus `id`, `pubkey` and `sig` (the length of the id preimage plus 253 B). It is never measured on the bytes as received: one relay can send the same event with more whitespace or `\uXXXX` escapes than another, and the size must give one verdict per event. A larger event is rejected at admission with the reason `too_large`, on every relay that serves it, counted per relay and per kind, and leaves no row ([collect.md#verification](collect.md#verification)). The count per kind shows what the limit costs. A lower value only rejects more. There is no size limit per kind: `lean` already covers "this kind is too large to keep whole", and [`content_max`](#content-max) "this content is".

The WebSocket message limit is `max_event_size` + 1 KiB (start value): 513 KiB at the default, and 2 MiB inside a NIP-77 session ([flow.md#path](flow.md#path)). The envelope `["EVENT","<subscription id>",` … `]` takes at most 77 B (13 B plus a subscription id of at most 64 B); the rest of the 1 KiB is room for whitespace. A message above the message limit is a message-limit gap of the session it belongs to, named in its `filter`. Its bytes are read and dropped as they arrive, never held, and the socket stays open: its first 128 B name its subscription. It counts once in the `messages` of that session, with its bytes up to there; the rest of its bytes count in the `bytes` of the session of that subscription that runs when they arrive, also when the socket ends before the message does ([collect.md#sessions](collect.md#sessions): the cost of the session). A live session ends at that message, and the next one starts at once on the same subscription (`"start":"resume"`), so the message costs no new connection and no recovery. When 2 live sessions of the relay ended this way in the last hour, the running live session holds the gap and reads on instead, as the recovery `req` does, and the socket stays (the count and the span of the no-thrash rule, [collect.md#live](collect.md#live), start values): a relay makes at most 2 such session ends an hour, so at most 2 more session rows, and no such message costs a new connection of the connection budget ([collect.md#limits](collect.md#limits)). The gap of that session then names the whole session, not one instant. Such an end is no step of the violation ladder and resets none ([collect.md#backoff](collect.md#backoff)). The recovery `req` and the early answer to the live `REQ` hold the gap and read on; a history request closes with the gap, and so does the history socket. A request of bodies by id closes only when more such messages come than it has ids: the others hold bodies that the record does not keep, and the ids after them come on the same socket. A message above the limit that is no `EVENT` cannot be read, so the socket ends, each of its sessions with the gap; it counts in the live session. A binary message is no NIP-01 message: it is read and dropped at any size, and counts nowhere. A text message in fragments is held until it ends or passes the limit, so at most the limit, as the WebSocket library held it before; only then is it a message to permit and parse. Where the HTTP answer to the upgrade ends, and so where the frames start, is the decision of the WebSocket library alone: an answer with bare `\n` line ends, which it takes, is read like one with `\r\n`. It is a fact about that relay, not about the event, which can still come from another relay.

A socket reserves 128 KiB for one message; a message above that borrows from a shared pool of byte permits ([Shares](#shares)). In the whole test corpus (167,425,709 events, canonical compact JSON) 0.063% of events are above 64 KiB, 0.0075% above 128 KiB and 73 (0.00004%) above 512 KiB; the largest is 1,966,548 B (kind 20000) (measured on the test corpus, #522). strfry's default frame limit is 131,072 B.

Release: v0.1

<a id="auth"></a>
## AUTH to relays

`auth = "off"` (default): collect never answers a NIP-42 challenge. A relay that requires AUTH gets sessions with the outcome `refused_auth`, and `relay show` says that it asks for a login.

`auth = "on"`: collect answers a challenge only after a relay refuses a read with `auth-required:` or `restricted:`, with the identity key from the file named by `BIGBROTR_IDENTITY_KEY_FILE`, and repeats the refused request as a new session with `access = auth` ([collect.md#auth](collect.md#auth)). The identity key is stable: one key per installation, never one per session, so a relay operator can recognise it, allow it or ban it ([security.md#secrets](security.md#secrets)). Data read after AUTH stays apart (`access = auth`), so an allow-list cannot change anonymous coverage.

What AUTH gains: a relay that accepts any key gives everything; a member or paid relay gives data only to a key it admitted, so the user imports that key with `bigbrotr key import identity <file>`; a relay that serves direct messages only to the involved key (NIP-17; strfry's shipped configuration for kinds 4 and 1059) gives nothing to any installation key. About 2 to 5% of relays declare AUTH (measured: 2.1% of hosts by NIP-11 on the test corpus, 5.3% of relays by `R auth` in the NIP-66 feed).

`auth = "on"` without the identity key file is an error (exit 2) that names `bigbrotr key new identity`.

Release: v0.5

<a id="identity"></a>
## [identity]

Optional. Who runs this installation, as relays and readers see it.

| Key | Type | Meaning |
|---|---|---|
| `name` | one line of text, at most 64 characters (start value) | the name of the person or group that runs the installation. It names the installation in every `cite` line and in the manifest of an export (`cut.source.name`, [api.md#cut](api.md#cut)) |
| `contact` | a URI: `https:`, `mailto:` or `nostr:npub1…`, at most 200 characters (start value) of visible ASCII without `(`, `)` and `\` | how a relay operator reaches them |
| `nip05` | a NIP-05 identifier in lower case | shown in the identity key's kind 0 |
| `licence` | an SPDX identifier (`CC0-1.0`, `CC-BY-4.0`) of the SPDX License List in the binary, without the deprecated ones | the licence that the operator gives to the observations of this installation (its sightings, sessions and checks) in an export folder: the key `licence` of the manifest and a line of its `README.md` ([data.md#export](data.md#export)). Unset: the manifest says `null` and the README says "no licence stated". It says nothing about the events: they belong to their authors |

Every WebSocket upgrade and every HTTP request sends `User-Agent: bigbrotr/<version> (+<operators page URL>)` ([Constants](#constants)). The operators page says what BigBrotr asks, how often, and how to rate-limit or block it. With `contact` set, the contact is added to each one that goes to a relay or a directory: `bigbrotr/0.5.0 (+https://bigbrotr.com/operators; mailto:ops@example.org)`. A notification goes to a target of the operator, so it does not carry the contact. The `User-Agent` is never a browser value and never random.

The name of the installation in notifications (the `instance` field) is `[identity] name` when set; otherwise it is `BIGBROTR_INSTANCE` in `.env`, which `init` writes with the name of the install folder (from v0.3, [deploy.md#monitoring](deploy.md#monitoring)). Never the host name: inside a container it changes at each recreate.

A document and an export folder name the installation by `[identity] name` only, and by `null` when it is not set: `BIGBROTR_INSTANCE` is the name of a folder on the operator's disk and does not leave the machine. The second name of the source is the public part of the identity key ([census.md#keys](census.md#keys)). `bigbrotr config env` is its one writer: at each run it reads `secrets/identity_key` and writes the public part as the line `BIGBROTR_IDENTITY_NPUB` inside the marked block of `.env` ([deploy.md#compose](deploy.md#compose)); with no key file the block has no such line. `init`, `bigbrotr key new identity` and `bigbrotr key import identity` run it, and a restore runs it after the kept key is copied in ([deploy.md#restore](deploy.md#restore), step 5), so the line never names a key that was thrown away. The read commands and serve name the installation from this line, without the key file, which only the roles that sign hold ([security.md#secrets](security.md#secrets)). `export` does not read the line: it takes `source.npub` from the key file that signs its manifest ([data.md#export](data.md#export)).

When NIP-66 publishing is on, the identity key publishes a kind 0: `name` and `nip05` when set, and an `about` line made from the version and `contact` ([nip66.md#monitor-identity](nip66.md#monitor-identity)). Without `[identity]` the kind 0 has no `name` (P12: no name is invented), and `config check` prints the line `relays see  bigbrotr/<version> (+https://bigbrotr.com/operators), no operator contact` ([config check](#config-check)).

Release: v0.3 (the `User-Agent`), v0.4 (`name`, `licence`, `BIGBROTR_IDENTITY_NPUB`), v0.5 (`contact`, `nip05`, the kind 0)

<a id="census"></a>
## [census]

Census reads `[collect] relays` and `networks` to know what to measure; there is no scope key, and no key is a switch of the census: the `census` service runs where the file gives it a relay to check or a ranking to send ([deploy.md#services](deploy.md#services)). `docker compose stop census` stops it; then `/v1/meta` says `census: "off"` and `docker compose up -d --no-recreate census` starts it again ([api.md#res-meta](api.md#res-meta)). Every key below has a default, so a file without `[census]` is valid. The mechanisms are in [census.md](census.md) and [nip66.md](nip66.md). How often each check runs is a constant, not a key: a fresh `open` + `read` every 30 minutes for every `active` relay (start value), and for relays that collect reads, the collect socket gives the fast signal ([census.md](census.md)).

| Key | Type | Meaning | From |
|---|---|---|---|
| `canary` | array of URLs, clearnet | relays that tell whether this machine's network is down | v0.3 |
| `directories` | array of `{ name, url, path }` | external HTTP relay lists as a discovery source; `name` has 1 to 32 lower-case letters, digits, `.`, `-` or `_`, once in the list; `url` is an `http` or `https` URL of a public host with no user and no password, and `config check` prints only its host, because a query can hold a token; `path` is the JSON path to the URL list in the answer, as `$.relays[*].url` ([census.md#sources](census.md#sources)) | v0.5 |
| `write_probe` | boolean | the write probe: retained, accepted, stored, signed by the probe key; one write per relay per day ([census.md#write-probe](census.md#write-probe)) | v0.5 |
| `geo_database` | path to a `.mmdb` file | country and place check, from a city file ([census.md#geo](census.md#geo)) | v0.5 |
| `asn_database` | path to a `.mmdb` file | network (ASN) check | v0.5 |

`[census.publish]`:

| Key | Type | Meaning | From |
|---|---|---|---|
| `enabled` | boolean | publish NIP-66 events (10166, 30166) signed with the identity key | v0.5 |
| `relays` | array of URLs | where 10166, 30166 and the monitor's relay list go; required with `enabled = true` | v0.5 |
| `key_file` | path | `"/run/secrets/<name>"`, the file `secrets/<name>` ([deploy.md#secrets](deploy.md#secrets)): publish with this key in place of the identity key, for a user who already publishes NIP-66 under an existing key | v0.5 |
| `extended` | boolean | also publish the extended facts as extra tags; the monitor's own 10166 then carries one tag that names the format and its documentation URL ([nip66.md](nip66.md)) | v0.5 |
| `vantage` | string: `"auto"`, a 2-character geohash, or `""` | the `g` tag of the monitor's own 10166 and the `vantage` of each `rounds` row: where this installation measures from ([nip66.md#announcement](nip66.md#announcement)); `""` leaves it out of both. `config check` prints the value in force when publication is on | v0.5 |

Keys: the identity key (`BIGBROTR_IDENTITY_KEY_FILE`) is the installation's one name. It signs NIP-66 when publishing is on and answers AUTH when `auth = "on"`; `init` makes it from v0.3; `export` signs `MANIFEST.sig` with it from v0.4 ([data.md#export](data.md#export)), and the roles use it from v0.5 (AUTH and publication); `bigbrotr key new identity` makes a new one. The probe key (`BIGBROTR_PROBE_KEY_FILE`) is separate and made only when the write probe is turned on (`bigbrotr key new probe`): a relay that allow-lists the monitor would otherwise answer "open" to the probe. One separation rule: the probe key is never the identity key and never the `key_file` key; `config check` refuses the same key in two of these roles. The key file format is in [census.md#keys](census.md#keys). `bigbrotr key show` prints both npubs and the roles that use them ([cli.md](cli.md)).

The NIP-85 secret (`BIGBROTR_NIP85_KEY_FILE`, `nip85_key`, v0.10) is a third key file, made only by `bigbrotr key new nip85`; the separation rule covers it ([[rank]](#rank)).

Restart: census (the geo files are read again when they change on disk).

Release: v0.3 (`canary`), v0.5 (the rest); v0.9 (`relays` may be empty)

Open: the kind of the probe event and its AUTH behaviour wait for a test on live relays.

<a id="rank"></a>
## [rank]

| Key | Type | Meaning | From |
|---|---|---|---|
| `seeds` | array of keys (`npub1…` or hex) | the keys whose point of view the ranking takes: the personalized PageRank restarts at these keys ([statistics.md#rank](statistics.md#rank)); empty: no ranking | v0.10 |

With no seeds there is no ranking job and no rank on any surface; `status` and `doctor` print on their `setup` line: "ranking off: set `[rank] seeds`, for example your own key". The job runs in maintain once a day, under the governor. Its memory bound is `memory` / 16 (start value), or what a part of maintain set by hand has above 64 MiB ([Shares](#shares), point 4): with seeds set, the part of maintain grows by the bound and serve gets it once more for the estimates from one key, so ClickHouse and collect share twice the bound less ([Shares](#shares)); at `memory = "6GB"` the bound is 375 MB, which holds the graph of the test corpus, 6.7 M keys and 50.7 M edges, in about 0.37 GB (estimate: 4 B per edge, 24 B per key, [statistics.md#rank](statistics.md#rank)). Before it loads the graph, the job counts keys and edges; over the bound it does not run, and `status` says so with the counts, the need and the bound. `config check` prints the number of seeds, their hash and the bound, and the floor set of the last run.

`[rank.publish]` (v0.10, [nip85.md#enable](nip85.md#enable)):

| Key | Type | Meaning | From |
|---|---|---|---|
| `enabled` | boolean | after each run, sign the NIP-85 assertions of the floor set whose content changed and keep them as own events, with the kind 0 of the service key and a kind 5 for each key that left the floor set; needs `[rank] seeds` and the `nip85_key` file | v0.10 |
| `relays` | array of URLs | push the own events of the service key to these relays; empty: served only, which needs `"relay"` in `[serve] surfaces` | v0.10 |

The NIP-85 secret (`BIGBROTR_NIP85_KEY_FILE`, `nip85_key`) never signs: the service key of each view is derived from it, the algorithm version and the seed hash ([nip85.md#service-key](nip85.md#service-key)). It is never the identity key, the probe key or the `key_file` key: the separation rule covers all four. A change of `[rank] seeds` gives a new service key; `config check` says so and prints the new npub. `config check` prints where the events go (served, pushed, or both) and warns, with the size of the floor set of the last run, for each listed relay that is not the operator's own.

Restart: maintain (the next run uses the new seeds and settings); census (the push list); serve, and with the first seed or without the last one the whole stack, whose memory limits change.

Release: v0.10

<a id="resources"></a>
## [resources]

The keys are limits, not targets, but `quiet_hour`. When one bites, the program gives up work always in the same order: history, audit, rebuilds, then live reads, of every relay at once. Live is last because it is the only data that cannot be fetched again with the same arrival time. The governor applies the order every 10 s ([flow.md#give-up-order](flow.md#give-up-order)).

| Key | Type | Meaning | From |
|---|---|---|---|
| `memory` | size, at least what the services need together: `"3GB"` at the default keys | the whole stack, engines included, but for the three small services of [Shares](#shares), point 6; every other memory limit comes from it | v0.1 |
| `cores` | `"auto"` or a whole number from 1 | the processor that ClickHouse and collect may use together ([below](#cores)) | v0.3 |
| `disk_free_min` | `"auto"`, a size (`"200GB"`), or a percent (`"10%"` to `"50%"`) | free space on the ClickHouse volume where inserts are refused; history stops at × 5/3, live at × 4/3 ([flow.md#disk](flow.md#disk)) | v0.2 (size and percent), v0.3 (`"auto"`) |
| `bandwidth` | rate (`"5MB/s"`), `"0"` = no limit | ceiling of history and audit download; live has no ceiling | v0.2 |
| `transfer_per_month` | size (`"500GB"`), `"0"` = no limit | traffic of the calendar month (UTC), live included; history is spread over the days left ([flow.md#transfer](flow.md#transfer)), and live is on as many relays as the limit holds ([flow.md#live-cap](flow.md#live-cap)) | v0.3 |
| `connections` | `"auto"` or an integer | sockets open at one time: live first, then the history pool | v0.1 (`"auto"` from the listed relays), v0.2 (the history pool) |
| `new_connections_per_second` | a whole number from 1 to 1,000 | the most new connections a second of the whole host, to all relays together: collect opens at 3/4 of it, the census at 1/4 | v0.3 |
| `requests_per_minute` | a whole number from 1 to 120 | the most requests of collect to one relay host in any minute; each host gets the pace that its answers show ([collect.md#pace](collect.md#pace)) | v0.3 |
| `page_max` | a whole number from 500 to 10,000 | the most events that one request of history asks for; each relay gets the page that it gives, and a small memory gives less ([collect.md#page](collect.md#page)) | v0.3 |
| `own_hosts` | array of host names, each as in the URLs of its relays, with no port | the machines of the user, where the limits of a host and of its address do not hold ([below](#own-hosts)) | v0.6 |
| `quiet_hour` | a time of the day, `"HH:MM"` in UTC or `"HH:MM+HH:MM"` with an offset from it | when the heavy daily jobs of maintain start ([below](#quiet-hour)) | v0.3 |
| `arrivals` | `"7 days"` to `"3650 days"` | how far back the walk `sort=arrived_ms` goes ([data.md#arrival-window](data.md#arrival-window)); no event goes with it | v0.5 |
| `backups` | `"33 days"` to `"3650 days"` | how long a daily backup stays at the target ([below](#backups)) | v0.6 |

Units are required and exact: `GB` = 10^9 bytes, `GiB` = 2^30, `MB/s`, `TB`, `KiB`, `%`. A bare number is an error, except `cores`, `connections`, `new_connections_per_second`, `requests_per_minute` and `page_max`. `"0"` means "no limit".

`memory` is written in the file and never detected at start. `init` writes the computed need of the answers, rounded up to a whole GB, never a share of the RAM. `config check`: `memory` below what the services need together is an error that names the smallest value of this file ([Shares](#shares)); above the RAM of the machine is a warning (`MemTotal`: the installation that runs has its part of the free RAM already, and the limit of the container of the command is not that of the machine); below the computed need is a warning that names how many relays stay out of live or, when each has its live socket, how many sockets history gets of those that it would use. It is no error: an installation whose list grew goes on with what its memory holds.

<a id="memory-parts"></a>
**`[resources.memory_parts]`**: the part of `memory` that one service gets, kept as written. Each key is `"auto"` by default: what the work of the service needs, and the rest to ClickHouse and collect ([Shares](#shares)). `config check` prints each part with its reason.

| Key | Type | Meaning | From |
|---|---|---|---|
| `clickhouse` | `"auto"` or a size, at least `"1GiB"` | the part of ClickHouse; set it when a query or a merge runs out of memory, or the alert `ClickHouseRestarts` fires | v0.6 |
| `collect` | `"auto"` or a size, at least `"790MB"` | the part of collect; set it when history shall be faster, or ClickHouse shall have the rest | v0.6 |
| `postgres` | `"auto"` or a size, at least `"192MiB"` | the part of PostgreSQL; set it when the alert `PostgresRestarts` fires: the kernel ends its processes | v0.6 |
| `serve` | `"auto"` or a size, at least `"64MiB"` | the part of serve; set it when many readers reconcile large sets with the archive relay | v0.6 |
| `census` | `"auto"` or a size, at least `"32MiB"` | the part of the census; set it when it is killed for its memory, or the machine is very small | v0.6 |
| `maintain` | `"auto"` or a size, at least `"32MiB"` | the part of maintain; set it when the ranking needs more than `memory` / 16 | v0.6 |

<a id="cores"></a>**`cores`.** `config env` reads the cores of the machine and writes the limit of each service into `deploy/compose.yaml` (`cpus`): ClickHouse gets three quarters of `cores`, collect one quarter, so together they never use more. The parts are those of staging, live and history on 4 cores for 4.7 h: ClickHouse 1.96 cores, collect 0.58, PostgreSQL 0.07 (measured, 2026-12-23). PostgreSQL, the census and maintain have no limit, because a small one makes each commit of collect wait. So with `[rank] seeds` maintain takes a quarter of `cores` beside these, at least one, for the minutes of the ranking after each closed insert day ([statistics.md#rank](statistics.md#rank)). The rest follows the limit: ClickHouse and the pool of collect that checks signatures count their cores under it; the merge threads of ClickHouse are at most `cores` ([deploy.md#sizing](deploy.md#sizing)); `migrate` gives reads half of the cores of ClickHouse ([flow.md#reader-limits](flow.md#reader-limits)). `config env` and `config check` refuse a number above the cores of the machine, because Docker starts no service with it. After a change of the machine `"auto"` gives other limits: `config check` says `generated files stale`. Fewer cores make history slower and never drop a copy. Tests: `config_env::engine_settings_follow_the_machine`, `services::cores`.

`disk_free_min = "auto"`: max(10 GB, 1.2 × the largest partition of a record table) (start values). Before v0.3, which reads `"auto"`, a file without the key uses its floor, 10 GB. The governor computes it again at each tick (every 10 s) from `system.parts`, which it reads anyway, so the guard follows a month that grows by tens of GB in hours during the first history backfill; the engine setting follows the value ([flow.md#disk](flow.md#disk)). `config check` prints the value and where it comes from. On a new installation the 10 GB floor applies; at 3 M events a day a month of `events` is about 34 GB with its text index, so the value grows to about 41 GB and the history guard to about 68 GB; with search off, 25.7 GB, 31 GB and 52 GB (estimate). The estimates of `init` and of `config check` use this steady value, never the floor of a new installation ([What init writes](#init-files)). A size or a percent written by the user overrides it. Why not a percent: compaction needs about the size of the partition it merges, not a share of the disk; 15% of 8 TB is 1.2 TB idle, and 15% of 250 GB is less than one busy month. What each threshold stops and when it resumes: [flow.md#disk](flow.md#disk); values on common disks: [deploy.md#disk-thresholds](deploy.md#disk-thresholds).

`bandwidth` limits only history and audit, so arrival times stay true. History sends no REQ page and no NIP-77 message without a byte permit for the expected reply, so the ceiling holds without dropping data.

`transfer_per_month`: the daily history quota of [flow.md#transfer](flow.md#transfer) (one formula, owned there), and the relays that are live ([flow.md#live-cap](flow.md#live-cap)). When the expected live traffic is over the limit, fewer relays are live and the others are read each hour or each day: `init`, `config check` and `status` say on how many of them live is. A pause does not burn the budget; it is used later in the month. Live of the whole network is about 2.2 TB a month at 3 M events a day (estimate: events × 9.69 relays × 2,500 B).

<a id="quiet-hour"></a>**`quiet_hour`.** The time at which maintain starts its heavy daily jobs: the ranking, the backup and its verify, compaction, the round of `keep` and the monthly work, and once a week the scrub ([code.md#maintain-jobs](code.md#maintain-jobs)). A backup that is due while a long job runs waits for its end, until one hour after `quiet_hour` at most; then it goes between two steps of that job. It does not wait for a job that stands still itself, under a disk guard or behind a late live ([flow.md#jobs-wait](flow.md#jobs-wait)). Two kinds of work do not wait for it. The statistics of a day are computed from 00:15 UTC on, when the day has ended. What the record needs to answer in full starts at once: the rebuild of a table or of a read index, the rewrite of a heavy migration, the index of the search, and the first ranking after `[rank] seeds` changed. A job that missed its hour, because maintain was down or because the key changed to an hour that has passed since its last run, starts at once. The offset is a number and no name of a zone: a name needs the zone files, and summer time moves the hour by one, which this key can bear. The days of the statistics stay days in UTC. Tests: `config::cores_and_quiet_hour_are_checked`, `jobs::due_times`.

<a id="own-hosts"></a>**`own_hosts`.** A person who runs many relays on one machine writes its host name here: `own_hosts = ["relays.example.com"]`. Then every relay of that host is live, and each is checked as often as a relay alone on its host; [collect.md#own-hosts](collect.md#own-hosts) says which limits go and which stay. A name that is not yours takes away the limits that keep this installation polite there: its operator sees every socket and request of yours at once, can block your address, and then you lose the live events of all relays of that host. An entry is one exact name: no wildcard, no port and no URL. `config check` warns of a name on which the registry has no relay.

<a id="backups"></a>**`backups`.** Each run of `backup run` and each daily backup removes the backups that are older, and the pieces that no other backup needs. Some stay longer: the newest one, the newest of an upgrade, the newest with another tag, and the last one that is proven to restore ([deploy.md#backup](deploy.md#backup), step 1). The lowest value is the time after which a part with no new proof is late, 33 days ([deploy.md#backup-verify](deploy.md#backup-verify)): each part has its turn once in 30 days, so with a shorter time the backup that was proven would be gone before the next proof. More days take more room at the target, about 1.3 times a month of new events for each 35 of them ([deploy.md#target-room](deploy.md#target-room)); `config check` shows the need. A pruned event leaves the backups after these days, so more of them also keep longer what a person asked to delete. A `backup run` that could not read the file removes no backup for its age. Test `backup::kept_by_the_key`.

`new_connections_per_second` is the pace of the new connections of the whole host, beside the 4 opens a second of each address ([collect.md#limits](collect.md#limits)). The limit is the network path's, and collect and the census dial at once, so the key is their total and each role has a fixed part. This key gives up no work: an open waits for its turn. Each process that dials relays paces its own address table with a gap between two opens, in whole milliseconds, rounded up:

| Process | Part | Gap between two opens | At 20 | At 1 |
|---|---|---|---|---|
| collect | 3/4 | ⌈4,000 / (3 × value)⌉ ms | 67 ms | 1,334 ms |
| census | 1/4 | ⌈4,000 / value⌉ ms | 200 ms | 4,000 ms |
| `relay add` of more than one URL | the census gap, beside the two roles | ⌈4,000 / value⌉ ms | 200 ms | 4,000 ms |

So the two roles together open at most the value a second on average, and at most the value + 1 in any one second (each part rounds up; the value itself when it is a multiple of 4). While a `relay add` of a list runs, the host can pass the value by a quarter. A command that dials one relay opens a few connections, outside the pace. A dial of a host name with both address families takes two turns, one for each family: 30.8% of the URLs of the test corpus that opened have both (measured), so a dial costs 1.31 turns on average. `config check` prints both gaps on the row of the key; it refuses 0, which opens nothing, and a value above 1,000, which paces nothing (the 2,212 sockets of the [example](#example-default) open in about 6 s). The value is the most: where the network carries less, both roles open at the lower pace that the census learns, and `status` says so ([collect.md#learned-pace](collect.md#learned-pace)).

What a value costs (estimates, at 1.31 turns a dial):

- collect opens the 1,812 live sockets of the example in about 2.6 min at 20, 26 min at 2 and 53 min at 1. A relay that is not open yet has no live arrival times; its gap returns as `req` ([collect.md#live](collect.md#live)).
- the census part holds the checks of about 287 `active` relays for each unit of the value, 5,740 at 20, with the daily re-check of the dormant relays ([census.md#costs](census.md#costs)); about 188 for each unit if the v0.5 checks open through the same table. Above that the checks come late ([census.md#pace](census.md#pace)).
- at a first start with `"discovered"` the census validates the seed list at its part, and collect reads a relay only after its validation: a seed list of 1,812 URLs takes about 8 min at 20, 40 min at 4 and 2.6 h at 1.

Which value: the default is right for most, because a line that carries less is found and held to what it carries. A person who knows that a line carries little writes that number, 1 for a carrier-grade NAT like the one below: then nothing breaks while the census learns it. A server with a direct path can write more than 20. The two paths of the development host: through the NAT of its ISP every connect failed after about 320 opens at 20 a second and after about 150 at 5 a second, and 1.22 a second held for an hour; through a tunnel to a rented server 1,500 of 1,500 passed at 50 a second ([DECISIONS.md](../../DECISIONS.md), the row of this key).

`connections = "auto"`: one live socket per active relay first, then the history pool, at least the history floor of 20 sockets, capped by what the collect share holds ([Shares](#shares)); `config check` prints the number and its parts. An integer caps the sockets lower, and the cap takes from the history pool first, down to the history floor, then from live; an integer that the collect share cannot hold is an error that names the largest valid value.

Release: per row

<a id="shares"></a>
## Shares: how memory becomes limits

A service gets the memory that its work needs first. What `memory` has beyond that goes to ClickHouse and collect, which turn it into speed: to collect up to what its relays use, and from there to ClickHouse alone. The part of a service is also called its share.

1. **What each service needs.** PostgreSQL, serve, the census and maintain keep the part of this table at every size of the installation: their work does not grow with `memory`, and grows little with the relays (the [measured table](#shares-measured)).

| Part | Need | What it holds | What makes it grow |
|---|---|---|---|
| `clickhouse` | 1.25 GiB | the server, inserts, merges, the reads of a page | the events and the text index ([What the index costs](#search-cost)): from the rest |
| `collect` | 786 MB: 64 MiB of messages, 0.5 GB of work, 0.2 GB of pools, 40 sockets | the sockets, the messages, the dedupe map, the lists of history | 464 KiB a socket: from the rest, up to [its most](#collect-most) |
| `postgres` | 256 MiB | 1/8 shared buffers, 30 connections at rest at 2 to 4 MiB each, a health check of 4.5 MiB, sorts, autovacuum, a backup and the journal of collect: 185 MiB with all of them at once | the relays, a little |
| `serve` | 256 MiB; 128 MiB without `"relay"` in `[serve] surfaces` | the answers on their way to a reader, those that it gives again ([api.md#kept](api.md#kept)), and what says how complete a count is ([api.md#count-windows](api.md#count-windows)), each 4 MiB at most for a class of callers; 128 MiB for the NIP-77 sessions of the archive relay | the records that open sessions hold, which have a bound ([api.md#relay](api.md#archive-relay)); not the NIP-85 floor set: with 82,000 assertions, 6 subscriptions open on all of them, both places of its answers taken, 16 sessions on it and 12 `COUNT`s of it at one moment, serve grows by 135 MB, 52 MB of them the records of the sessions (measured on 27 December 2026, in the test `a_floor_set_is_in_no_memory`) |
| `census` | 128 MiB; 384 MiB with `geo_database` or `asn_database` | a round of checks, with at most 8 MiB of documents and certificates ([census.md#round-memory](census.md#round-memory)), the addresses that it hears; each database whole, and a new edition beside the one before while it is read: DB-IP City Lite of December 2026 has 125 MB (measured) | the relays, a little; the databases: for files above 128 MB together write `census` by hand, twice their size and 128 MiB |
| `maintain` | 64 MiB | its jobs: their data stays in the engines. What passes through the process does so a part at a time: the different relay URLs of the lists for the URL rules, at most 512 KiB at once ([statistics.md#relay-urls](statistics.md#relay-urls)) | the ranking (point 3); a little the relays: a row for each in the relay map and in the health of a day |
| the Tor proxy, when it runs | 256 MiB (start value) | | |

2. **The rest.** ClickHouse gets 69% of it and collect 31%, until collect has its most; ClickHouse gets all that is left then. Where collect does not run ([the questions](#questions)), its part is 0 and ClickHouse gets all of the rest.

   <a id="collect-most"></a>**The most of collect** is what it can use for its relays: 64 MiB of messages, 0.5 GB of work, for each relay a live and a history socket of 464 KiB, and 4.1 GB of pools, where one relay has the most cold rows that it ever gets, 32 MB ([flow.md#permits](flow.md#permits)). At 5 MB/s `bandwidth` is what holds its history there, and no longer collect: 80 MB of events of an old month from one relay at 5 MB/s took 120 s with 3.9 MB of cold rows, 39 s with 14.1 MB and 20 s with 32 MB (measured on 29 December 2026). The relays are those of the list in whole thousands, so a relay more gives no engine another limit: 5.61 GB up to 1,000 relays, which collect has from `"19GB"` on. With `"discovered"` they are 4,000, as the file does not say how many the registry has, and one that grows gets its live sockets: 8.46 GB, from `"28GB"` on. 4,000 is no limit: more active relays get their live sockets from the memory of the pools, 16,179 of them at most. The others are read by the daily revisit, `status` says so of each, and `config check` names the `collect` by hand that holds them all. No key but `relays` moves the most, so a new `bandwidth` or `connections` changes the part of no service, and no engine starts again for it. Why a most: 31% of `"512GB"` is 158.6 GB, and nothing in collect fills it. On staging collect held 0.68 of its 2.07 GB with 1,204 live relays at 20 MB/s, and 0.03 of the 0.81 GB of its pools (one reading, 28 December 2026). 4,000 is a start value.
3. **The ranking.** With `[rank] seeds` set (v0.10), maintain adds the ranking bound, `memory` / 16 ([[rank]](#rank)), and serve adds the same amount, for the graph of rank from another key and the counters of its walks: 4 B per edge and 20 B per node, about 0.34 GB for the test corpus graph (estimate, [statistics.md#rank](statistics.md#rank)). The computation needs 4 B per edge and 24 B per node, so a run that maintain could compute always fits in serve, and `config env` needs no number of a run.
4. **A part by hand.** Each part is a key of `[resources.memory_parts]`, `"auto"` by default. A size keeps that part as written; the other parts share what is left. With `clickhouse` by hand nobody takes what is above the most of collect: `config check` says how much of `memory` goes to no service. The ranking is inside it: with `maintain` by hand its bound is the size less 64 MiB, and with `serve` by hand the graph gets what the answers and the NIP-77 sessions leave, at most the bound of maintain. `config check` prints both numbers. One reason to set one: `serve` for a public archive relay with many NIP-77 sessions; `postgres` when its log names a killed backend; `clickhouse` when its queries run out of memory. A part below the least size of the service is an error, and so are parts that need more than `memory` together: the error names the keys and the memory that holds them ([Errors](#errors)).
5. `bigbrotr config env` writes each limit in bytes into its marked block of `.env` (`BIGBROTR_MEM_<SERVICE>`), which the release `compose.yaml` reads as `mem_limit`, and writes the settings of ClickHouse and PostgreSQL that follow their parts ([deploy.md#sizing](deploy.md#sizing)). It never touches a line of `.env` outside its block; `config check` and `status` report a block that differs from the one the file computes.
6. Three services have a fixed limit that is not a part of `memory`: `reader` 256 MiB, always; Caddy 256 MiB, with the profile `proxy`; Prometheus 512 MiB, with the profile `observe` ([deploy.md#compose-yaml](deploy.md#compose-yaml)). `init` compares only `memory` with the available memory of the machine. `reader` was far below its limit in each measurement ([deploy.md#reader-service](deploy.md#reader-service)).

The parts at the default keys:

| `memory` | ClickHouse | collect | PostgreSQL | serve | census | maintain |
|---|---|---|---|---|---|---|
| `"3GB"` | 1.43 GB | 0.83 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"4GB"` | 2.12 GB | 1.14 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"5GB"` | 2.81 GB | 1.45 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"7GB"` | 4.19 GB | 2.07 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"9GB"` | 5.57 GB | 2.69 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"16GB"` | 10.40 GB | 4.86 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"32GB"` | 22.80 GB | 8.46 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"64GB"` | 54.80 GB | 8.46 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"128GB"` | 118.80 GB | 8.46 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |
| `"512GB"` | 502.80 GB | 8.46 GB | 0.27 GB | 0.27 GB | 0.13 GB | 0.07 GB |

<a id="parts-by-relays"></a>The parts of ClickHouse and collect by the relays, the other keys at their defaults; the other parts are those above:

| `memory` | 1 relay | 100 relays | 2,000 relays | `"discovered"` |
|---|---|---|---|---|
| `"3GB"` | 1.43 + 0.83 GB | 1.43 + 0.83 GB | 1.43 + 0.83 GB | 1.43 + 0.83 GB |
| `"8GB"` | 4.88 + 2.38 GB | 4.88 + 2.38 GB | 4.88 + 2.38 GB | 4.88 + 2.38 GB |
| `"64GB"` | 57.65 + 5.61 GB | 57.65 + 5.61 GB | 56.70 + 6.56 GB | 54.80 + 8.46 GB |
| `"512GB"` | 505.65 + 5.61 GB | 505.65 + 5.61 GB | 504.70 + 6.56 GB | 502.80 + 8.46 GB |

<a id="shares-measured"></a>**Measured** on 24 December 2026, build 23f206e0f, the release Compose on 4 cores, history and live on, limits so wide that no service met one: the most that each service held at one moment, in MiB. File pages that the kernel can take back are not counted. A first start and a restart of each case; with 100 relays every number stood still after five minutes, and with `"discovered"` the census brings the relays in over hours. The last column is one reading of an installation with a record of days, 4 hours after the start of its containers; the most since that start, with file pages counted, was 3,273 for ClickHouse and 1,696 for collect.

| Service | 1 relay | 100 relays | 1,000 relays | discovered, first 20 minutes | a record of days, 2,000 relays |
|---|---|---|---|---|---|
| live relays, by `status` near the peaks | 1 | 97 | 740 | 934 | not noted |
| ClickHouse | 317 | 927 | 897 | 606 | 1,244 |
| collect | 14 | 713 | 883 | 607 | 1,246 |
| PostgreSQL | 107 | 232 | 231 | 225 | 250 |
| census | 11 | 12 | 40 | 30 | 26 |
| maintain | 7 | 9 | 12 | 7 | 2 |
| serve | 12 | 9 | 10 | 8 | 4 |

PostgreSQL has 30 connections at rest: collect 10, census 8, serve 7, maintain 5; collect had 9 in these cases. These cases had 99 MiB of shared buffers, which count here; the part has 32. With the settings of the part ([deploy.md#sizing](deploy.md#sizing)) in a container of 256 MiB with its health check, beside a table of 1.5 M rows under writes, 30 connections that had each read every table held 147 MiB. Writers, two vacuums, a backup, 4 large sorts and the journal of the largest epoch of both lanes at the same moment made it 174, and 23 large sorts 185 at most in four runs, one of them on a disk that writes 25 MB/s; the kernel killed nothing. The rest is file pages, which it takes back when it needs them and they are on the disk: without `backend_flush_after` it killed a backend in 4 of 6 runs with 23 sorts, while 62 MiB of pages waited for a disk of 90 MB/s. With a limit of 110 MiB and 100 relays the kernel killed its first backend after 2 minutes and 19 in 11 minutes; each kill ends the connections of every role.

The collect part holds the sockets, the large-message pool, working memory, and in the rest, by eighths, the dedupe map, the pools and the lists of history ([flow.md#permits](flow.md#permits)). Live sockets come first: live is the only data that cannot be fetched again with its arrival time. History takes what remains, never less than the history floor, so that the daily `req` revisit of the relays out of live still runs.

```
needs           = the sum of point 1    # 2.87 GB at the default keys
R               = 464 KiB per socket    # 2 × SO_RCVBUF 128 KiB + 16 KiB read + 128 KiB message + 64 KiB
collect part    = min(786 MB + 31% × (memory − needs),
                      message pool + working memory + relays × 2 × R + 4.1 GB)
                                        # relays: those of the list in whole thousands,
                                        # 4,000 with "discovered"
message pool    = 64 MiB                # shared byte permits for messages above 128 KiB
working memory  = 0.5 GB
pool floor      = 0.2 GB                # the least rest: the map, the pools, the lists (flow.md#permits)
history floor   = 20 sockets
socket room     = (collect part − message pool − working memory − pool floor) ÷ R
live sockets    = min(active relays in networks with at most 32 per non-CDN address
                      that `transfer_per_month` leaves live and that do not refuse live,
                      socket room − history floor)
history pool    = min(active relays, max(80 per MB/s of bandwidth, history floor),
                      socket room − live sockets)                                   # 400 at 5MB/s
sockets         = live sockets + history pool                                       # connections = "auto"
rule            socket room ≥ history floor, else an error (below)
computed need   = needs + (what (active relays that do not refuse live + min(relays, max(80 per MB/s, history floor))) × R
                   + message pool + working memory + pool floor is above 786 MB) ÷ 0.31
```

The computed need gives every active relay that can be live a live socket and the full history pool, and is never below `needs`: that is the smallest `memory`, 3 GB at the default keys. With less memory than the computed need the installation stays correct: the relays beyond the live sockets get the daily `req` revisit ([Which relays](#which-relays)), and `config check` and `status` name them. Where `config check` reads the registry, it counts its active relays in place of those of the list, as collect does ([flow.md#sizes-follow](flow.md#sizes-follow)), and no live socket for one that refuses what live asks ([collect.md#no-live](collect.md#no-live)); what its warning says to write gives each of them a live socket and history its full pool (test `check::the_connections_follow_the_registry`); where that is above [the most of collect](#collect-most), it is `collect` by hand and the `memory` for it. A `collect` part set by hand never goes below the fixed parts and 40 sockets, so the history floor always fits. Where every kind is `skip`, collect does not run ([the questions](#questions)): the relays bring no event, the computed need is the sum of the other parts, 2.08 GB, and `init` writes `"3GB"`.

The events a day do not change the need: what the rest holds of the dedupe map is a part of the memory, and an id that it lost costs a read of the record ([collect.md#dedupe-map](collect.md#dedupe-map)).

**Without a seed list.** A build can have no `config/seeds.txt`. A file that names its relays needs none: the memory follows their number. The disk and the traffic of these relays are not known, as for each URL outside a list. The census proves its own network with the listed relays, and `config check` says so with the key that names others (`[census] canary`). `relays = "discovered"` starts from the list, so there it is an error (rule `seeds`) that names both ways out. Test: `init::own_relays_need_no_list`.

Worked cases at `bandwidth = "5MB/s"` (estimates):

| Case | `memory` | Relays | Socket room | Live + history | Computed need |
|---|---|---|---|---|---|
| the default | `"7GB"` | 1,812 | 2,736 | 1,812 + 400 = 2,212 | 6.2 GB → `"7GB"` |
| a shared machine, discovered | `"5GB"` | 1,812 | 1,431 | 1,411 + 20 = 1,431; 401 relays on the revisit | 6.2 GB |
| the smallest memory, discovered | `"3GB"` | 1,812 | 127 | 107 + 20 = 127; 1,705 relays on the revisit | 6.2 GB |
| the smallest memory, `seeds:20` | `"3GB"` | 20 | 127 | 20 + 20 = 40 | 2.9 GB → `"3GB"` |
| `seeds:100` | `"4GB"` | 100 | 779 | 100 + 100 = 200 | 3.1 GB → `"4GB"` |
| one relay outside the seed list | `"3GB"` | 1 | 127 | 1 + 1 = 2 | 2.9 GB → `"3GB"` |

The default in numbers: 2,212 sockets × 464 KiB = 1.05 GB, with 0.07, 0.5 and 0.2 GB beside them 1.82 GB for collect; that is 1.03 GB above its need, so the need of the file is 2.87 GB + 1.03 GB ÷ 0.31 = 6.2 GB, written as `"7GB"`. The smallest memory with `"discovered"`: the collect part of `"3GB"` = 0.83 GB; minus 0.07, 0.5 and 0.2 leaves 0.06 GB; ÷ 464 KiB = 127 sockets; 127 − 20 = 107 live, and the history pool is the floor of 20.

All factors are estimates or start values: 464 KiB per socket is a formula, its parts checked on 1,000 sockets ([flow.md#socket-memory](flow.md#socket-memory)), the pool of 64 MiB, the history pool of 80 sockets per MB/s, the history floor of 20 sockets, 0.5 GB of work and the 0.2 GB pool floor are start values; the v0.2 load test measures the history pool, and the scale test of v1.0 (whole network, computed memory) and the smallest-memory test measure the rest. Memory is measured on the cgroup, never on RSS. A need changes only by such a measurement or a row of [DECISIONS.md](../../DECISIONS.md), never to make a test pass: work that runs out of memory at its part in a test is a product defect, fixed inside the part.

Tests: `relays::live_first_under_memory` (at `"3GB"` and 1,812 active relays, collect opens 107 live sockets and a history pool of 20, and every relay out of live gets its daily revisit), `config::derived::each_service_gets_what_it_needs`, `env::memory_goes_where_it_is_used` (the limits of `config env` at each size and each number of relays of the table), `check::memory_of_no_service_is_named`, `deploy::memory::memory_of_the_answers` (the release at the memory that `init` proposes for 1 and for 100 relays: no service is out of memory), `init::smallest_memory_of_the_answers` (what `init` proposes for 1, 100, 1,000 and 2,000 relays, and what `config check` says one GB below it).

Release: v0.1 (parts), v0.2 (history pool), v0.3 (`config env` block, the computed need, live first with the history floor; these `connections` semantics are settled at the tag `0.1.0`; frozen at v1.0)

<a id="serve"></a>
## [serve]

| Key | Type | Meaning | From |
|---|---|---|---|
| `access` | `"private"` or `"public"` | who may read: [access modes](#access-modes) | v0.6 |
| `allowed_origins` | array of origins | the origins whose pages may send a token or a cookie, and any origin in `private` mode; an anonymous `GET` in `public` mode answers `*` without it ([api.md#access](api.md#access)) | v0.6 |
| `trusted_proxies` | array of addresses or CIDR blocks | proxies whose `X-Forwarded-For` serve believes, besides the `edge` subnet without its gateway address; the per-address rate limit uses the rightmost address of `X-Forwarded-For` that is not a trusted peer. One rule: [security.md#public-mode](security.md#public-mode). A block with the prefix 0 is refused, because each client could then name itself another address; so is a block whose address has bits after its prefix, and the error writes the block | v0.6 |
| `surfaces` | array of `"web"`, `"api"`, `"relay"`, at least one | which read surfaces serve opens; the page of the error types (`/docs/problems`), the page of how each number is counted (`/docs/methods`) and the files of a page are in every serve, because each error and each number leads there | v0.6 (`web`, `api`), v0.9 (`relay`) |
| `url` | a `ws` or `wss` URL, or absent | the public URL of the relay interface, for example `wss://observatory.example.org/relay`; empty: none. serve checks the `relay` tag of a NIP-42 answer against it. With no `url` no client can prove its key: nobody gets an event of the restricted kinds from the relay ([api.md#restricted-events](api.md#restricted-events)), and in `private` mode no key of the tokens file opens it; a token still does. The line `relay` of `config check` says so; census and collect keep it out of the registry and of collection, as `relay discover` does ([census.md#sources](census.md#sources)); the kind 10002 of the monitor key names it ([nip66.md#monitor-identity](nip66.md#monitor-identity)). No role opens a connection to it, also when an old row of the registry has it, and `relay add` rejects it. `config check` refuses a value that the URL rules refuse and a list of relays that holds the `url`, and warns when `"relay"` is a surface in `public` mode with no `url`. Read by serve, census and collect ([How a change is applied](#reload)) | v0.9 |

Release: per row

<a id="access-modes"></a>
### Access modes

The peer address is never a security boundary. Every operator resource needs a token, in both modes.

| Mode | Token | What is served without a token | Listen address |
|---|---|---|---|
| `private` (default) | required on every request, from the file named by `BIGBROTR_TOKENS_FILE`; `init` writes one operator token, and `bigbrotr open` prints a login URL that sets a signed cookie | nothing | any; the release `compose.yaml` publishes the port on `127.0.0.1:7070` only |
| `public` | required for operator resources and credentials only ([api.md#access](api.md#access)) | every other page and route, the record as it is stored, read-only, through their own reader user, with a budget per request and a rate limit per address | any; TLS from a reverse proxy, for example the `proxy` Compose profile ([deploy.md#compose-override](deploy.md#compose-override)) |

serve listens on `BIGBROTR_LISTEN`, an address and port, by default `127.0.0.1:7070`: the release `compose.yaml` sets `0.0.0.0:7070`, the address of the container. serve refuses to start without a tokens file or a cookie key (exit 2), and on an address that is taken (exit 1). At its start it logs `public mode without a proxy` as `doctor` does ([cli.md#doctor](cli.md#doctor)). It also warns of plain HTTP on an address that is not a loopback one, unless the profile `proxy` is on, a trusted proxy is named, or it runs in the release `compose.yaml`, which publishes the address of the container on `127.0.0.1` only. The budgets, quotas and error forms are in [api.md](api.md); the threat model and its tests are in [security.md](security.md).

`config check` has a row for each key of `[serve]` that the file sets; the values at their defaults stand in the block `exposed` ([config check](#config-check)).

Tests: `config::serve_defaults`, `config::serve_errors` (no message holds a token or the path of a URL), `config::serve_url`, `config::proxy_needs_domain`.

Restart: serve; for `surfaces` also the census, for `url` the census and collect.

Release: v0.6

<a id="search"></a>
## [search]

| Key | Type | Meaning | From |
|---|---|---|---|
| `enabled` | boolean | default `true`: build and keep the text index `search_text` of NIP-50 search ([api.md#search](api.md#search)) | v0.9 |
| `kinds` | `"text"`, `"all"`, or an array of kinds and ranges | default `"text"`; `[1, 30023, "30000-30009"]`: the kinds whose content a search reads ([The kinds of the search](#search-kinds)) | v0.9 |

An operator who does not need search turns it off: `enabled = false`, or `init --search off`. What it costs is in [What the index costs](#search-cost). The column `search_text` and its index of the same name stay in the schema in both states ([data.md#events](data.md#events)); only their data changes. The schema file also sets the table setting `text_index_max_memory_usage_before_flush = 268435456` (256 MiB): with the default of 1 GiB each merge with the index holds about 1.6 GB, even a merge of 1.3 M rows (measured, [api.md#search](api.md#search)). Three per-index settings carry the key; the global settings `materialize_skip_indexes_on_insert` and `materialize_skip_indexes_on_merge` are not used, because they would also stop `ins_mm`:

| Setting | Where | Set by | Effect while it names `search_text` |
|---|---|---|---|
| `exclude_materialize_skip_indexes_on_merge` | table setting of `events` | maintain (`MODIFY SETTING` / `RESET SETTING`) | a merge neither builds nor keeps the index |
| `exclude_materialize_skip_indexes_on_insert` | user setting of `collect` | maintain (`ALTER USER collect MODIFY SETTINGS` / `DROP SETTINGS`) | an insert of collect does not build the index |
| `exclude_materialize_skip_indexes_on_insert` | profile of `admin` in `deploy/clickhouse/users.d` | `config env` (ClickHouse refuses `ALTER USER` on a user that a file defines; it reads a new `users.d` by itself) | an insert of an import, a restore or a rebuild does not build the index |

**The normal case.** A new installation with the key on has no build: the archive is empty, so the On procedure below finds no partition to build and the state is `ready` from the first insert. Each insert builds the index of its part, and each merge keeps it. The memory cost grows with the merges, as the parts grow ([What the index costs](#search-cost)). A build happens only when the key is turned on over data, or after a stop for memory.

maintain takes the engine to the whole target state of the key at each tick, with statements that can run again after a crash or a failed step; the build alone is a job, `text_index` ([code.md#maintain-jobs](code.md#maintain-jobs)):

- Off: a pending `MATERIALIZE INDEX search_text` mutation is killed (`KILL MUTATION`); then the table setting, the user setting of `collect`, then `ALTER TABLE events CLEAR INDEX search_text, CLEAR COLUMN search_text` while the column holds kinds or `system.data_skipping_indices` shows data of the index, with `alter_sync = 0`: else the statement waits for the merges that run, and holds the tick and every other `ALTER` of the table (code 473 after 120 s, measured). The schema file adds the index with the table setting already set; what an insert of collect builds before the first tick of maintain is cleared by it. Last, the column gets the expression `''` and no comment, so no row brings text any more.
- On: the change is done when the comment of the column names the kinds of the key and neither the table setting nor the user setting of `collect` names `search_text`; maintain does nothing then. When its status row holds a stop for memory ([The memory guard](#search-guard)), maintain applies Off instead; a start with the key off or with other kinds clears the stop. Else, in this order: the user setting of `collect` (it marks a change that is not done); when the comment names other kinds, `CLEAR INDEX` and `CLEAR COLUMN` as above, and `MODIFY COLUMN` with the expression and the comment of the new kinds ([The kinds of the search](#search-kinds)); `RESET SETTING` of the table setting; `ALTER TABLE events MATERIALIZE COLUMN search_text IN PARTITION ID …, MATERIALIZE INDEX search_text IN PARTITION ID …` for each partition, one after the other, from the newest one, that of 2040 and later, back to the oldest ([api.md#search](api.md#search-building)), each when no such mutation and no `CLEAR INDEX` is pending (a part that takes both in one mutation has no index, measured) and the inserts that ran before it are done (one that began under the kinds before writes these; heavy mutations in the background, under the governor, [deploy.md#upgrade](deploy.md#upgrade); one partition at a time, because the build of all partitions at once holds the memory of all of them: +7.6 GB at 120.4 M events, measured); when the last one is done, or with no partition at once, `DROP SETTINGS` of the user setting of `collect`. A crash at any step leaves the mark, so the next start runs the rest again. A partition whose build fails is tried again an hour later, and its mutation is killed until then, because a failed mutation holds back the others of the table. A restart goes on after the months that the last status row names (`text_index.from`), and builds again only the month that it cut; where the engine has no index of these kinds, as after a restore, it starts at the newest one again. Parts that collect writes during the build have no index until their first merge, which builds it; search gives the right rows on them, it only reads them in full.

Measured on ClickHouse 26.8 (text-index study, part 2): with both exclusions, no part has index data (`system.data_skipping_indices` 0 B) after inserts and merges; a change of the user setting applies to the next insert of the user, with no restart of collect; a merge while the table excludes the index drops the index data of its parts; `MATERIALIZE INDEX` builds the index while the table still excludes it. A search on parts without the index still gives the right rows (12 of 12 terms); it reads every part in full (265 s for one term at 120.4 M events). Turning the key on over data costs one build of each partition: 333 s for all 79 parts at once on 12 cores at 120.4 M events with content (measured); one partition builds on one core. Turning it off costs one `CLEAR INDEX` (3.8 s at 1 M events, measured).

<a id="search-kinds"></a>
### The kinds of the search

`kinds` says which kinds a search reads. The column `search_text` of `events` holds the content of an event of these kinds and is empty for every other one, and the text index is over that column. The column is `MATERIALIZED`, and maintain sets its expression from the key, so every writer (collect, an import, a rebuild) fills it alike and with no code of its own: `if(kind IN (…) OR kind BETWEEN … AND …, content, '')`, `content` for `"all"`, `''` with search off. A comment on the column names the kinds (`0-1, 9, 11`), and it is what maintain compares with the key: ClickHouse writes an expression back in a form of its own. A restore copies whole parts into a new table, whose comment is empty, so maintain builds every partition again after it. A second index over `content` with the kind in the preprocessor is not possible: the preprocessor of a text index takes one column.

- `"text"`, the default: the kinds of the table below, whose content a person writes to be read. The kind registry marks them (`text`, [data.md#kind-registry](data.md#kind-registry)), and the code holds no second list.
- `"all"`: every kind. It adds what no one looks up by a word: JSON, copied events, ids, ciphertext.
- A list, with the forms of [Kinds](#kinds) for a kind and a range: `kinds = [1, 30023, "30000-30009"]`. Exactly these kinds, not beside those of `"text"`. An empty list is an error: `enabled = false` says it.

A kind that is stored without its content (`lean`, `meta`, `skip`) has nothing to search; when the list names one, `config check` warns (`search-kinds`). A search whose filter asks only for kinds outside the set is refused, with the set in the answer ([api.md#search](api.md#search)).

**A change of the kinds** over data is one build: the state is `building` until every partition is built again. The index of the kinds before is cleared first, for `MATERIALIZE INDEX` passes over a part that has an index, also when the same statement writes the column again (measured on ClickHouse 26.8).

**The rule of the mark `text`.** The content is text that a person wrote for others to read, in any language, also a title, a description or a profile. Not marked: a content that is empty, JSON for a program, a copied event (6, 16), one symbol (7), an address or an id, ciphertext, the output of a machine (the job results 6000 to 6999), private notes, and the list kinds, whose text is in the tags. Kind 0 is marked though its content is JSON: a name and a biography are what people search most.

| Kind | Name | Defined by |
|---|---|---|
| 0 | user metadata | NIP-01 |
| 1 | short text note | NIP-10 |
| 9 | chat message | NIP-C7 |
| 11 | thread | NIP-7D |
| 20 | picture | NIP-68 |
| 21 | video | NIP-71 |
| 22 | short video | NIP-71 |
| 24 | public message | NIP-A4 |
| 31 | external web reference | — |
| 32 | hardcopy reference | — |
| 33 | prompt reference | — |
| 40 | channel creation | NIP-28 |
| 41 | channel metadata | NIP-28 |
| 42 | channel message | NIP-28 |
| 54 | podcast episode | NIP-F4 |
| 818 | wiki merge request | NIP-54 |
| 1010 | text note edit | — |
| 1063 | file metadata | NIP-94 |
| 1068 | poll | NIP-88 |
| 1111 | comment | NIP-22 |
| 1301 | workout record | — |
| 1311 | live chat message | NIP-53 |
| 1312 | live activity raid | — |
| 1313 | live activity clip | — |
| 1337 | code snippet | NIP-C0 |
| 1617 | git patch | NIP-34 |
| 1618 | git pull request | NIP-34 |
| 1621 | git issue | NIP-34 |
| 1622 | git reply | NIP-34 |
| 1630 | git status: open | NIP-34 |
| 1631 | git status: applied, merged or resolved | NIP-34 |
| 1632 | git status: closed | NIP-34 |
| 1633 | git status: draft | NIP-34 |
| 1971 | problem tracker | — |
| 1984 | report | NIP-56 |
| 1986 | relay review | — |
| 2003 | torrent | NIP-35 |
| 2004 | torrent comment | NIP-35 |
| 7516 | geocache log | NIP-CC |
| 8828 | timeline act | — |
| 9041 | zap goal | NIP-75 |
| 9802 | highlight | NIP-84 |
| 10154 | podcast metadata | NIP-F4 |
| 30017 | market stall | NIP-15 |
| 30018 | market product | NIP-15 |
| 30020 | auction product | NIP-15 |
| 30023 | long-form content | NIP-23 |
| 30041 | curated publication content | — |
| 30063 | software release | NIP-82 |
| 30296 | interactive story prologue | — |
| 30297 | interactive story scene | — |
| 30315 | user status | NIP-38 |
| 30402 | classified listing | NIP-99 |
| 30818 | wiki article | NIP-54 |
| 30828 | timeline card | — |
| 31436 | gopherhole document | — |
| 31922 | date-based calendar event | NIP-52 |
| 31923 | time-based calendar event | NIP-52 |
| 31924 | calendar | NIP-52 |
| 31925 | calendar event rsvp | NIP-52 |
| 32267 | software application | NIP-82 |
| 33863 | fundraiser | — |
| 34235 | addressable video | NIP-71 |
| 34236 | addressable short video | NIP-71 |
| 37516 | geocache listing | NIP-CC |
| 39701 | web bookmark | NIP-B0 |

Tests: `search::kinds_text`, `search::kinds_all`, `search::kinds_list`, `search::kinds_change_rebuilds`, `search::kind_outside_is_refused`; `config::search_kinds` for the forms of the key.

The state comes from the engine, never from the file: maintain reads it at each tick and writes it into its status row, and `/v1/meta` reads that row. `disabled` while the table setting names `search_text`; `building` while a `MATERIALIZE INDEX search_text` mutation is pending (`system.mutations`, with `parts_to_do` for the progress) or the user setting of `collect` still names it; else `ready`. A stop for memory reads `disabled` on every public surface; the reason is for the operator ([The memory guard](#search-guard)).

Release: v0.9

<a id="search-cost"></a>
### What the index costs

Two numbers, from the source rule of the estimates of `init` ([What init writes](#init-files)): with no data in the archive, the header lines `text` and `text_all` of the shipped seed list give the text of history and of one month at the answers' rate ([census.md#seeds](census.md#seeds)), marked `estimate` with the date of the list; with data, the facts of the archive replace it. ClickHouse gives the size of a column only for a part above 10 MB, so an archive with no such part keeps the numbers of the seed list. The text of the kinds of the search in an archive is the column `content` × their share of the content bytes of `kind_day`, over the kinds stored at `full`. The seed list knows no single kind, so with a list of kinds its numbers are those of every kind, and the lines say "at most".

1. **Disk:** the compressed text of the kinds of the search × 2.04: once for the column, 1.04 × for its index (measured, [api.md#search](api.md#search)).
2. **Memory:** the row of the table below for the text of the largest part of `events`: the uncompressed bytes of the text of these kinds in one part (`system.parts_columns`). Before data the largest part is one month at the answers' rate. A value between two rows takes the higher row.

| Text in the largest part | Rows of such a part (study data) | Memory of the index | `memory` that holds it |
|---|---|---|---|
| up to 48 GB | 102.8 M | 0.65 GB | `"3GB"` |
| up to 238 GB | 434.4 M | 2.14 GB | `"8GB"` |

Every number of the table is an estimate. Its basis: a study on copied test text (the test corpus, copied 2.6 times with new ids into one month), on a study engine (ClickHouse 26.8), not on the product. The `memory` column puts the memory of the index at half of the ClickHouse part of [Shares](#shares) at the default keys (one margin of 2: ClickHouse limits itself below its container, and inserts, queries and other merges share the engine), rounded up to a whole GB. Above the last row there is no row: `config check` prints the last row with "at least", for more is not known. The build under the product's own load at the `memory` of the last row is a test of v0.9 (#866), and that test corrects the table.

Per stored event, measured on 647,568 events of bucket 00 of the test corpus (ids with one fixed hex digit), in one merged part at the default levels, on ClickHouse 26.8:

| `kinds` | Text, plain · compressed | Index | The table grows by |
|---|---|---|---|
| `"text"` | 143 B · 42 B | 40 B | 82 B |
| `"all"` | 311 B · 121 B | 143 B | 267 B |

At 3 M events a day `"text"` takes 7.8 GB a month and 120 GB for all history, `"all"` 23 GB and 346 GB.

Three limits of the basis, handled by [The memory guard](#search-guard): other text, with more distinct words than copied text, can need more; while the index runs at the limit of the engine, other queries and inserts can fail on memory too, so the record rests on the resend of the epoch; and that merges without the index pass under the limit after a stop is not measured.

Where the user sees it:

- **`init`.** With search on, the summary names the index in the disk estimate and in the memory need. The months until the history guard, the proposed `keep` and whether history fits the disk count it ([What init writes](#init-files)). The computed memory need, the default of question 4, is the larger of the need of [Shares](#shares) and the `memory` of the table row for the estimated month; the first row fits in the smallest supported memory and changes no need. When the available memory is below it, the rule of [Machine detection](#detection) applies: `init` says so and names what fits, `--search off` among it; it changes nothing itself.
- **`config check`, the values.** The lines `search.enabled` and `search.kinds` with their origin, and the computed lines `search`: disk, memory against the ClickHouse share and the text of the largest part, marked `estimate` (with the seed-list date, and that the archive gives its own numbers) or `archive`; the memory need counts the row as `init` does. A `memory` below the one of the row is a warning, never an error: it names the `memory` of the row and `enabled = false`, and says what happens otherwise: the index stops by itself and collection goes on. A listed URL that is not in the seed list gives "unknown until 24 h of collection", as the disk estimate does.
- **`config check`, the change block** ([config check](#config-check)): `enabled` `false → true`, or a change of `kinds`, over data prints that maintain builds the newest months first and that a search reads those that are ready, and about how long the whole build takes: the stored events at 21,000 a second (measured: 21 M events in 16 min; the time is an estimate, and longer while live or an import has the engine); the disk and the memory stand in the lines `search`. `true → false` prints that the index is cleared, which frees its disk, and that a search answers that it is off.

```
search      text index about 36 GB
            memory 0.65 GB of the clickhouse part 4.19 GB,
            for 5.2 GB of text in the largest part
            (archive)
```

```
changes since the last bigbrotr config env
  search.enabled  false → true                                     bigbrotr.toml:51
      maintain builds the text index of the stored events, the newest months
      first: about 1 h 35 min for 120 M events (estimate). Until the end a
      search reads the months that are ready, and says from which one
apply       bigbrotr config env && docker compose up -d
            it restarts maintain
```

Release: v0.9

<a id="search-guard"></a>
### The memory guard

The table is a plan; the guard acts on facts of the engine, so search never stops collection. While the index is on (state `building` or `ready`), maintain reads at each tick the memory errors that ClickHouse counted since its start (`system.errors`, which it holds in memory). When one is new, maintain reads the last 10 minutes of the logs ([deploy.md#system-logs](deploy.md#system-logs)), from its own start on, and again at each tick until 60 s after that error (start value), as ClickHouse counts an error before it logs it. With no new error it reads no log: such a read first writes the logs to the disk, one small part each. One failure with `MEMORY_LIMIT_EXCEEDED` (code 241) stops the index: an insert into `events` (`system.query_log`), or a merge or a mutation of its parts (`system.part_log`), as the build is one. An insert into another table that reads `events` is none of them: a statistics job over its memory cuts its slice and goes on ([statistics.md#slice-cut](statistics.md#slice-cut)). Neither is a query of a person that has no memory: it is one more error of the engine, for which maintain reads the logs and finds no failed write. A write can also fail because a large query beside it holds the memory; maintain cannot tell the two causes apart, and the record comes first: in the study a merge or a build that failed on memory failed again at each new try, every 10 to 15 s, and inserts failed beside a build.

Then maintain applies Off and keeps in its status row that it stopped, with the write that failed and the time. Collection goes on: the chain sends the epoch of an insert that failed again, as when ClickHouse is down ([collect.md#start-stop-crash](collect.md#start-stop-crash); an epoch sent again adds no second row, [data.md#transitions](data.md#transitions)), and merges go on without the index. Nothing starts the index again but the operator, who turns the key off and on, each time with `bigbrotr config env && docker compose up -d`, or changes `kinds`, for fewer kinds need less memory: a restart, or more memory alone, does not.

The operator sees it in `maintain.text_index` of Status ([api.md#res-status](api.md#res-status)), in `bigbrotr status`, on the Status page ([web.md#status](web.md#status)), as the alert `TextIndexStopped` ([flow.md#alerts](flow.md#alerts)) and in [deploy.md#troubleshooting](deploy.md#troubleshooting): "text index stopped: not enough memory for a merge" (or "for an insert", "for its build").

Test: `config::search_cost` (v0.9):

| Case | `config check` prints | Exit |
|---|---|---|
| no archive, `seeds:20` or fewer, `memory = "3GB"`, search on | the `search` lines of the estimated month, marked `estimate` with the seed-list date; the first row; no warning | 0 |
| no archive, `discovered`, 6 M events a day, `kinds = "all"`, `memory = "7GB"` (57 GB of text a month) | the last row and the warning: names `memory = "8GB"` and `enabled = false`, and that the index stops by itself and collection goes on | 0 (`--strict`: 3) |
| an archive with little text, `discovered`, `"7GB"` | the `search` lines marked `archive`, the first row; no warning | 0 |
| `enabled` `false → true` over data | the change block: the newest months first, a time marked estimate; the `search` lines: disk, memory against the share | 0 |
| `enabled` `true → false` | the change block: index data cleared, disk freed, "search off" | 0 |
| `kinds` a list, no archive | the `search` lines with "at most", by `text_all` | 0 |
| a listed URL not in the seed list, no data | "unknown until 24 h of collection" | 0 |

Test: `maintain::search_memory_stop` (v0.9):

| Case | Pass value |
|---|---|
| an insert of collect into `events` fails with code 241 while the index is on | the index is off, as by the key, and collect writes on; `maintain.text_index` has `"state": "disabled"` and `stop` with `reason`, `step` and `at_ms`; `status` prints the line above; `TextIndexStopped` fires |
| a merge of `events` fails so | the same, with the step `merge` |
| maintain starts again with the key on | the index stays off, with the same `stop` |
| maintain starts with the key off, then with the key on; or with other `kinds` | the stop is gone and the alert ends; the On procedure runs, and the old failure stops nothing |

Restart: maintain; for the `admin` profile, `config env`.

Release: v0.9

<a id="alerts"></a>
## [alerts]

| Key | Type | Meaning | From |
|---|---|---|---|
| `notify` | `"action"` or `"all"` | default `"action"`: `notify_url` gets the alerts on which a person must act ([flow.md#sent](flow.md#sent)); `"all"`: every alert and every warning | v0.6 |

The key changes the messages alone. `status`, the status page, the API and the metrics have every alert, and the heartbeat follows the verdict. The URL of a target is a credential and never stands here: it is in the secret file `notify_url` or `heartbeat_url` ([deploy.md#monitoring](deploy.md#monitoring)).

Release: v0.6

<a id="constants"></a>
## Constants

Each value is in the code, the same for everyone. A constant becomes a key only with a row in DECISIONS.md that shows two real installations that need different values. Mechanisms: [flow.md](flow.md), [collect.md](collect.md), [census.md](census.md).

| Constant | Value (start value unless marked) | Why fixed |
|---|---|---|
| Write chain epoch | live: 2 s, or 16 MB of events, or 125,000 rows; history: 10 s, or 112 MB, or 875,000 rows ([flow.md#epoch-length](flow.md#epoch-length)); open past its length while a chain of its lane runs | durability: at most two epochs of each lane in RAM are lost in a crash and fetched again |
| Sockets per relay | 1 live, 1 history (one subscription, one page in flight) | respect for relays; at network scale bandwidth is the limit, and parallel requests only load one relay more |
| Per resolved address | at most 4 opens per second, 32 live sockets and 16 other sockets (history, audit, census checks: collect 12, census 4) per non-CDN address; CDN addresses (the ranges in `config/cdn-ranges.txt`) are exempt from the socket caps; one table for collect and census ([collect.md#limits](collect.md#limits)) | many relays share one machine: 52 hosts (1,522 URLs) sit on one address (measured on the test corpus) |
| New connections | 12 per relay, one back each 5 min, and 60 per host, one back each minute, for all roles together; census lengthens its interval for a crowded host; of these, history leaves live 6 to a relay and 30 to a host; a `refused` pause wins over the budget ([collect.md#limits](collect.md#limits)) | a polite crawler on hosts that carry many relays |
| Requests per host | collect starts at 18 a minute and goes up to the key `requests_per_minute` as the answers of the host allow ([collect.md#pace](collect.md#pace)), and the census sends 2; a refusal halves the pace of collect | the khatru default is 20 filters a minute per address (from its code) |
| Refusal pause | `Retry-After` when present, else 60 s, doubling to 6 h, shared by collect and census per host; a `refused` answer never changes health | a rate limit is "slow down", not "broken" |
| Relay life cycle | `down` after 3 failed rounds in a row, `dormant` after 7 days `down` (reason `down-7d`); "waiting (rate limit)" for a run of refused rounds shorter than 7 days, "refuses this installation" from 7 days, `dormant` after 30 days (reason `refused-30d`); an HTTP 503 without `Retry-After` is `limited` for at most 7 days after the last answered round ([census.md#life-cycle](census.md#life-cycle)) | one rule on every surface; the 7-day run of v1.0 sets the values |
| Published RTT | `rtt-open` and `rtt-read` are the medians of the `ok` census checks of the 24 h before `created_at` ([nip66.md](nip66.md)) | one slow round must not move a published value |
| Census check rhythm | a fresh `open` + `read` every 30 min per `active` relay; the write probe once a day | how fast `down` is known, against politeness; the collect socket gives the fast signal |
| `User-Agent` | `bigbrotr/<version> (+https://bigbrotr.com/operators)`, plus `; <contact>` when `[identity] contact` is set; the URL is the operators page of the documentation site ([product.md#smaller-outputs](product.md#smaller-outputs)) | a relay operator can see who connects and how to reach or block them |
| Live per relay | 500 events/s, burst 5,000; more than 1% invalid ids or signatures: disconnect, wait from 15 min | a hostile relay does not slow the others |
| Keepalive | a ping every 60 s on each live socket; two missed answers close it | a dead socket must not look like coverage |
| Socket buffers, message limit | `SO_RCVBUF` 128 KiB, read 16 KiB, message reserve 128 KiB; a message above it borrows from the shared 64 MiB pool; message limit `max_event_size` + 1 KiB (513 KiB at the default; 2 MiB in a NIP-77 session) | they give the reserve of 464 KiB per socket |
| History pool | 80 sockets per MB/s of `bandwidth`, at most one per relay, from what the live sockets leave; never below the history floor of 20 sockets | history is capped by bandwidth; more sockets only hold memory; the floor keeps the daily revisit of the relays out of live running |
| Listed ids without a body | in the memory of the NIP-77 sessions: those of one piece of each relay, at most a fifth of what is free there ([flow.md#history-memory](flow.md#history-memory)); 3 attempts | a relay that lists ids it does not serve must not stop the others |
| NIP-77 sample proof | 20 random announced ids fetched per session, and 20 ids of the `have` list | a relay can announce ids it does not hold, and leave out ids it holds |
| Governor | every 10 s; parts > 300, merges > 0.9 with 150 parts, or chain > 50% of the epoch: credit halved; parts > 600: credit 0 | thresholds from the load test, not taste |
| Hot months | 2: the current and the previous one | each hot month is one more part per epoch; the rows of the others wait for each other ([flow.md#hot-and-cold](flow.md#hot-and-cold)) |
| Memory of each service | what its work needs, then ClickHouse 69% and collect 31% of the rest, collect at most what its relays use ([Shares](#shares)) | measured; `[resources.memory_parts]` sets one by hand |
| Smallest supported memory | the needs together, `"3GB"` at the default keys; below it `config check` exits 2, and on a machine with less available memory `init` writes nothing and exits 2 (`--force` writes) | the release runs there with one relay (`deploy::memory::memory_of_the_answers`) and the small-memory load test (`seeds:20`) |
| REQ page | min(500, the page size that the probe measures on the relay); from v0.5 also at most the NIP-11 `max_limit`, which the census fetches | the relay shows its own limit; no NIP-11 fetch before v0.5 ([collect.md#class](collect.md#class)) |
| Dedupe map | 1/8 of the rest of the collect share, no time limit ([flow.md#permits](flow.md#permits)) | an id that it no longer holds costs a read, never a second body |
| NIP-77 server | 1,000,000 records per session, 2 sessions per connection, 16 per instance, and all sessions together 3,355,443 at the default part of serve: one for each 40 B that the part has above 128 MiB ([api.md#archive-relay](api.md#sync-memory)) | a record takes 40 B: its second and its id |
| Reader limits | from the ClickHouse share and the cores: per query share / 4 and 4 threads, all reader queries share / 2, from 4 to 16 concurrent reader queries, half of the CPU slots; written by the user step of `migrate` at each start into the profile `bb_reader` and the workload `reads` ([flow.md#reader-limits](flow.md#reader-limits)) | reads never slow the writer, on the smallest machine too |
| Compaction | maintain merges a partition when its part count or its known repeated rows pass a threshold, or when a `prune` deleted rows in it since its last compaction; quiet partitions below the engine's merge limit get its own forced merge; exact reads never depend on compaction ([data.md#compaction](data.md#compaction)) | one rule for everyone |
| Backups | daily backup, coordination dump hourly, every piece that a backup of the days of `[resources] backups` needs is kept; `backup verify` proves a thirtieth of the partitions a day at least, and restores one of them ([deploy.md#backup](deploy.md#backup)) | one rule for everyone |
| Alert heartbeat | one request every 5 minutes to `heartbeat_url` while the status verdict is not `fail` | a dead-man service outside the host learns of a dead host |
| Seed list and CDN range age | a release fails when `config/seeds.txt` or `config/cdn-ranges.txt` is older than 60 days | every default installation starts from them |

Release: v0.1

<a id="config-check"></a>
## config check

`bigbrotr config check [FILE]` reads the file, validates it, and translates it into effects. It changes nothing. `config env` runs the same code before it writes, and a role runs it on its own keys at start, so no role starts on a file that `config check` refuses ([How a change is applied](#reload)).

The first line is the answer: the count of errors and of warnings, and what to do ([cli.md#first-screen](cli.md#first-screen), rule 5); a line `error:` or `warning:` for each stands under it, then the effects, then the values. It prints:

- the hash of the file and how many keys it sets, and the running roles that the file is not applied to, from the status row of each (`not applied: <roles>`, [How a change is applied](#reload));
- in a pipe the values that the file sets, and with `-v` or `--json` every value used, under the table of the file that holds its key, with its origin: `bigbrotr.toml:<line>` for a written value, `default`, or `computed` for `connections` and `disk_free_min`, with the inputs on a line under the value. A key of `[identity]`, `[census]` or `[census.publish]` that the file does not set has a line only when its default says something: `canary`, `enabled`, and `vantage` while publication is on. A value prints as the file writes it (`11GB`, `512KiB`), a list prints its count and its first three items (`200 relays: wss://nos.lol, wss://relay.ditto.pub, wss://relay.dreamith.to … 197 more`; `--json` has them all), and no line is longer than 80 columns ([cli.md#first-screen](cli.md#first-screen));
- what is collected: relays and their count (with `"discovered"` the active relays of the registry in `networks`; where the registry is not read, those of the seed list, and the line says `seed list`), networks, history window, `keep`, provenance, the level of every kind group (rules, `encrypted` with its kinds, the ephemeral rule, `default`), and the request filters;
- with `"tor"` in `networks`, a warning `tor: proxy not reachable, N relays waiting` when the proxy does not answer in 5 s and the registry has active Tor relays ([collect.md#tor](collect.md#tor));
- what census measures and whether it publishes, and what relays see of this installation (the `User-Agent`);
- from v0.6 one block `exposed`: what this installation serves and sends with the values of this file, the rows of [product.md#outbound](product.md#outbound). It is printed in every access mode, so the answer to "what do strangers get" is one command before the change and after it. In `private` mode it is the line `pages, api    with a token only`, the line of the relay interface with its two ways in, and a line for each of NIP-66 and NIP-85 that is on. In `public` mode it has every line: what goes to anyone and what needs a token, by the one rule of [api.md#access](api.md#access); the limits of one request, of one address and of all anonymous readers ([api.md#budget](api.md#budget)); that marked events are served as they are stored, with their marks ([marked](#marked)); the relay interface, NIP-66 and NIP-85; and whether a proxy stands in front;
- the live sockets, the history pool and the relays out of live, the memory split, the collect share and, with `-v`, what it holds (sockets, message pool, dedupe map, work, pool floor), the disk guard and the thresholds in bytes, the network limits and the expected live traffic;
- an estimate of bytes per event, disk for history and disk per month, from the header of the seed list ([What init writes](#init-files)), and the download of history: the most bytes (the mixed row of [deploy.md#sizing](deploy.md#sizing)) and the days to finish with their cause, the request budget of the largest hosts ([deploy.md#history-days](deploy.md#history-days)), marked "estimate"; a header that does not give the bytes prints `not read` with its line; from v0.9 the `search` line ([What the index costs](#search-cost));
- with `keep` as a size: the free space when the ClickHouse data reaches that size, against the history guard at the steady partition size, and a warning when it is below ([keep](#keep));
- which alert target is on, when one is: `alerts  notify on · heartbeat off`, never a URL; with both off, the `setup` line says it;
- one `setup` line, the same as in `status`: it names only the gaps (`setup  backup none · notify off · heartbeat off · ranking off: set [rank] seeds, for example your own key` when all four are open; no line when none is), never a URL. A setup gap is neither a note nor a warning. With or without a target the estimate says what one needs, `a backup target needs about 216 GB, then about 25 GB a month`, the number `estimate.backup_target_bytes` of the document ([deploy.md#target-room](deploy.md#target-room));
- notes (encrypted content not stored, a registry or a machine memory that cannot be read). Notes do not count as warnings, so `--strict` passes on every file that `init` writes, except a file with `provenance = "off"` ([How the answers are tested](#init-tests));
- in an install folder, whether `deploy/` and the `.env` block that `config env` owns match the file, whether every bind source under `BIGBROTR_DATA` and the `file://` backup folder is owned by `BIGBROTR_UID` ([deploy.md#data-folder](deploy.md#data-folder)), and the free space of the data folder. An install folder is a working folder whose `.env` sets `BIGBROTR_DATA` and whose `bigbrotr.toml` is the file that is checked; elsewhere these lines are not printed and `files` of `--json` is `null`, as for a file with an error;
- in an install folder, each key whose value is another than in the file of the last `config env`, which is the copy in `deploy/config/` ([deploy.md#install-files](deploy.md#install-files)): the key, its old and its new value (a key that a file does not hold has its default) and its line; what a list gains and loses, with the path of a secret relay hidden; and for a level what it does to new events and to the rows already stored ([Changing a level](#change-level)). A raise names the `refetch` command and the derived tables that maintain rebuilds after it ([statistics.md#level-raise](statistics.md#level-raise)). A lower level, and a kind that is no longer collected, give the count of the stored events above the new level, the space of them, and the `prune` command that frees it: the plan of its `--dry-run`. Each command is whole on one line, however long its list of kinds is, so that it can be copied. A key that moves a limit of ClickHouse or PostgreSQL names the engines that Compose makes again. The counts take 15 s at most (start value); after that the check prints the commands alone, and a note says so. The document has these as `changes`, each with the roles that read the key. The line `not applied` is another question: after `config env` no key is left to compare, and the roles that run something older are still named. A copy that is missing or has an error is a note, and no key is named. With no status row read (PostgreSQL down) a note says that no role is compared;
- an `apply` line, only when the file is not applied to a running role or the generated files are stale: the one way of [How a change is applied](#reload), and under it the roles that it restarts, which are all of them when an engine is made again (tests `check::apply_line_is_the_one_way`, `config::an_engine_restarts_every_role`); with a file that stores no kind it says that collect stops (test `config::commands_whole_and_collect_stops`).

**The first screen.** On a terminal with no `-v` it has the answer, the errors and the warnings, the changes, `exposed` with no limits and no kinds of a party, `apply`, what the file costs in three rows (`memory`, `disk`, `traffic`), the notes, `setup`, and the files of the install folder when something is wrong with them. The other rows of the list above stand under `-v`, in a pipe and in `--json`.

Screens, the default installation, then with `-v`: [config/check.txt](../../crates/bigbrotr/screens/config/check.txt), [config/check-detail.txt](../../crates/bigbrotr/screens/config/check-detail.txt). Under `file` stand the changes since the last `config env`, the block `exposed` (what a stranger gets: for a private installation the line `pages, api    with a token only` and the one of the relay interface) and the way to apply the file; then what the values give, then the values.

While a role of a build does not apply a value yet, the line `not applied yet: <what it does instead>` stands under the value; under a default there is none.

With `keep` set, a block follows the estimate. The months come from the record; without the engines the first line says `the first month kept is not known here`, and an engine that does not answer is a note. With a size it also gives the bytes of removed months that wait for the rebuild of the locators, when there are some, and the free space against the history guard ([keep](#keep)):

```
keep        18 months → 2025-11 is the first month kept
            history asks no month before it, whatever since says,
            but for the newest profiles, contact and relay lists
            2025-10 goes on 2027-05-13
            after a rebuild relay_span, author_kind and
            author_relay cover only the months still in the record
keep        360GB → 2025-11 is the first month kept
            no month goes now
            140 GB free when the data reaches it;
            history stops at 68 GB free (estimate)
            after a rebuild relay_span, author_kind and
            author_relay cover only the months still in the record
```

Example, a change; under it stands what the file costs: [config/check-change.txt](../../crates/bigbrotr/screens/config/check-change.txt).

```
$ bigbrotr config check
0 errors, 1 warning in bigbrotr.toml. It is not applied yet.
warning: bigbrotr.toml:23:7: kinds."7" = "skip" with default = "full": relays
  keep kind 7, so every audit downloads those bodies again to drop them;
  consider "meta" (about 42 B per event)
changes since the last bigbrotr config env
  collect.kinds."5"           meta → full                 bigbrotr.toml:22
      new and imported events of kind 5 are stored full
      rows already stored stay meta. To make them full:
        bigbrotr refetch --kinds 5
      it asks the relays that served each id; an id that no relay serves any
      more stays meta
      then maintain rebuilds deletion, facet_day, facet_month
  collect.kinds."30023"       meta → lean                 bigbrotr.toml:21
      new and imported events of kind 30023 are stored with tags and signature
      rows already stored stay meta. To make them lean:
        bigbrotr refetch --kinds 30023
      it asks the relays that served each id; an id that no relay serves any
      more stays meta
      then maintain rebuilds facet_day, facet_month
  collect.kinds.encrypted     full → lean                 line removed: default
      new events of kinds 4, 13, 445, 1059, 1234, 7374-7376, 10013, 17375,
      30024, 31234 are stored without content
      30,122,940 events are stored above lean and stay as they are; the file
      never deletes. Once it is applied, this frees 9.8 GB (estimate):
        bigbrotr prune --kinds 4,1059 --to lean
  collect.kinds."7"           full → skip                 bigbrotr.toml:23
      kind 7 is counted and dropped; sessions name it in their filter
      past absence of kind 7 stays unknown, never zero
      214,803,117 events of it are stored and stay; the file never deletes. Once
      it is applied, this frees 41 GB (estimate):
        bigbrotr prune --kinds 7
exposed
  pages, api    with a token only
  relay         with a token only
apply       bigbrotr config env && docker compose up -d
            it restarts collect, census and serve: live sockets close for a few
            seconds, and the gap is fetched again as req
```

The raises come first, then what goes down, what is no longer collected, what is collected again, and the other keys. In a pipe each change is one row that starts with `change`.

Tests: `config::change_block_renders` (the example, line by line), `config::changes_of_levels` (each row of [Changing a level](#change-level)), `config::changes_of_other_keys`, `config::commands_whole_and_collect_stops`, `config::engines_made_again_are_named`, `config::change_level_refetch`, `changes::changes_per_role`, `changes::no_longer_collected` (real engines: the count is that of the test, and the command that is printed runs with `--dry-run`), `changes::role_file_missing`.

Example, the change to public mode (v0.6), with `-v`; the first screen has no line for the limits and for the marked events: [config/check-public.txt](../../crates/bigbrotr/screens/config/check-public.txt):

```
$ bigbrotr config check -v
0 errors, 0 warnings in bigbrotr.toml. It is not applied yet.
file        hash 9e04d117 · not applied: serve
changes since the last bigbrotr config env
  serve.access  private → public                        bigbrotr.toml:61
      anyone who reaches the port reads the pages, /v1 and the archive relay
      with no token
exposed
  pages, api    to anyone, read-only: the record as it is stored
                with a token only: the status and configuration pages,
                the path of a relay with a secret path,
                direct messages and private app data (kinds 4, 78, 1059, 30078)
                never on this port: SQL, /metrics
  one request   at most 20 M rows, 5 s, 1 GB
  one address   200 M rows a minute, 4 requests at once
  all readers   with no token, together: 2 G rows a minute (then 429),
                8 requests at once and 64 waiting (then 503)
  events        marked deleted, vanished or expired: served as they are
                stored, with their marks
                To take their content out:
                bigbrotr prune --marked --to lean
  relay         to anyone, read-only:
                only events that are stored full, each as its author signed it
                direct messages and private app data (kinds 4, 78, 1059, 30078):
                only to their author and to the keys that they name, after a
                login with that key
  published     NIP-66 off · NIP-85 off
  proxy         ✓ COMPOSE_PROFILES holds proxy · BIGBROTR_DOMAIN is set
apply       bigbrotr config env && docker compose up -d
            it restarts serve
then        from another network:
              curl -sI https://bigbrotr.example.org/          → 200
              curl -s  https://bigbrotr.example.org/v1/status → 401
              curl -s  https://bigbrotr.example.org/relay     → 426
```

The line `relay` says that the archive relay sends only events that are stored full, so a lowered event is never on it; without `"relay"` in `[serve] surfaces` it is `off: "relay" is not in [serve] surfaces`. In `private` mode it names the ways in: a token, and with a `[serve] url` a login with a key of the tokens file (NIP-42). It also says who gets the events of the restricted kinds ([api.md#restricted-events](api.md#restricted-events)): their parties, or with no `url` nobody.

The lines `then` stand for a change from private to public, with the public name of `.env` while the profile `proxy` is on, one for each surface of the file.

Tests: `config::change_to_public` (the words of the change and the lines `then`), `check::exposed_block_private` (the default file: `pages, api` says `with a token only`, and there is no limit of an anonymous reader), `check::exposed_block_public` (the example above, line by line; no warning, and `--strict` exits 0), `check::public_says_marked` (the line `events`, in `public` mode only).


A valid file with two warnings: [config/check-warnings.txt](../../crates/bigbrotr/screens/config/check-warnings.txt).

`--json` prints one `bigbrotr.config.check/1` document ([cli.md#json-contract](cli.md#json-contract)); each value carries `origin`. `--strict` treats warnings as errors (exit 3). `--kinds <list>` explains the level of each kind of the list ([Kinds](#kinds)). `-q` prints only warnings and errors.

A file that is refused prints the count, its errors and its warnings, and nothing that the file would have decided (no value, no `relays see` line, no `setup` line): [config/check-refused.txt](../../crates/bigbrotr/screens/config/check-refused.txt). A message that is longer than a line goes on at column 2, and so does a word that is wider than a line, such as a URL or a path: nothing of it is cut. A file that is not there is one error with the two ways to name a file: [config/check-missing.txt](../../crates/bigbrotr/screens/config/check-missing.txt).

Tests: `check::default_example` (the default file and its screens), `check::text_fits_80_columns` (the default file, a file with 200 relays and each example file of [Example files](#examples): no line of the text is longer than 80 columns, and `--json` holds every relay), `check::refused_file_prints_only_errors`, `check::missing_file_is_one_error`, `check::values_print_as_written`.

Release: v0.1; origins, the computed values and the effects of changes at v0.3; the `refetch` line at v0.5

<a id="reload"></a>
## How a change is applied

A file change applies when the role that reads it is made again. There is one code path: quotas and reserves are computed at start.

**One way to apply any change**, the same for every key and in every text that says how to change the file (the configuration page, [deploy.md#troubleshooting](deploy.md#troubleshooting)): `bigbrotr config check`, to read what the change does; then `bigbrotr config env && docker compose up -d`. No key and no state of the table below needs another command. A surface that says what is left to do on this installation (the `apply` line of `config check`, the `fix` line of `status`, the warning of `doctor`) prints that one line, and `config_fix` of `bigbrotr.status/1` holds it, or `[]` ([api.md#res-status](api.md#res-status)). Why not `docker compose restart <role>`: a person had to choose the command from the key, and `docker compose up -d` alone after an edit of `bigbrotr.toml` applied nothing and said nothing. A restart closes live sockets for a few seconds; open sessions end `interrupted`, and the gap is fetched again as `req` from the watermark minus 120 s. No acknowledged data is lost: the write chain is at least once, and cursors move only after the data is written. Registry state from the CLI applies at once.

**One file for each role.** A role never reads `bigbrotr.toml`. `config env` runs every check of `config check` on the whole file (an error is exit 2, and nothing is written), then writes one file for each service that reads the configuration: `deploy/roles/<service>.<hash>.toml` for `migrate`, `collect`, `census`, `maintain` and `serve`. The file holds the keys of the rows of that service in the table below, each with the value of `bigbrotr.toml`, and no key at its default. Equal values give equal bytes, so a comment, the order of the keys or a key of another service changes no file. `deploy/compose.yaml` mounts the file of each service at `/etc/bigbrotr/bigbrotr.toml` ([deploy.md#compose-yaml](deploy.md#compose-yaml)). So a changed key changes the Compose definition of exactly the services that read it, and `docker compose up -d` makes those again and no other: a change of `[serve]` does not close a socket of collect. Where a key also moves a limit, a `scale` or a profile, its Effect cell says so, and the same command makes or starts those services.

A container reads the file that it was made with, at each of its starts. So a restart, a crash or a reboot between an edit and its apply loads the values last applied: a typing error in `bigbrotr.toml` stops no role, a role never sizes its pools for a `memory` that its limit does not have, and a key that needs a secret is not read before the secret is mounted. `docker compose up -d` alone after an edit changes nothing, also for `migrate`, which Compose starts again at every `up`: it writes the reader limits from its own file ([flow.md#reader-limits](flow.md#reader-limits)).

<a id="in-a-role"></a>**A command in the container of a role.** The file there cannot say what the installation has set for a key that the role does not read: the key is not in it, as a key at its default is not. So `config env` writes beside the mount which service the file is of (`BIGBROTR_FILE_OF_ROLE: "maintain:/etc/bigbrotr/bigbrotr.toml"`), and a command that shows such a key, or works by it, ends before it reads anything, with exit 2, the names of the keys and itself as the command of the install folder: `this container has not the setting canary`, `./bigbrotr status census`. A name that two tables have comes with its table (`[census.publish] enabled`). These are the parts of `status` but `relays` and `backup`, `config check`, `config env`, `migrate --dry-run`, `doctor`, `meta`, `rank`, `author`, `stats cited`, `export`, `import`, `refetch`, `rebuild`, `prune`, `backup run` and `verify`, `relay show`, `check`, `sync --dry-run`, `add` and `discover`, and `key`, each where the role lacks a key of it: `status history` answers in collect, `backup run` in maintain, `meta` and `relay add` of one URL (only a list goes by `new_connections_per_second`) in serve; `relay check`, which goes by keys of collect and of the census, `doctor --probe` and `export` answer in no role. Every other command goes by no key that a running role lacks. Two answer without one and name it on stderr: the first screen of `status`, in every role (it goes by no bandwidth there, never by the default one; while the network is slow, its most of new connections is the default), and `doctor`, in collect and maintain, which then does not say that a public serve has no proxy in front (`access`). No role and no `health` reads the variable, so nothing that it holds stops one. Without it, on the host, in the services `reader` and `cli` and with the file of `-c`, a file is a whole one and no key is missing. Tests: `applied::a_role_names_the_setting_that_it_has_not`, `config::only_the_file_of_a_role_lacks_a_key`, `config::a_role_needs_no_key_of_another`, `config::a_command_names_every_key_that_it_goes_by`.

| Key | Effect | Read by |
|---|---|---|
| `relays` | new relays: actor and history from `since`; removed relays: sockets closed, rows stay; the list that `ListedRelayDown` watches ([flow.md#alerts](flow.md#alerts)); from no relay to some or back, collect stops or starts and the parts change; they change too where a list passes a whole thousand and collect has its most ([Shares](#collect-most)) | collect, census, maintain, migrate, serve |
| `networks` | turns a network on or off; the `tor` service starts or stops (`scale`); with `"tor"` the 256 MiB of the proxy change the parts of ClickHouse and collect ([Shares](#shares)) | collect, census, maintain (from v0.5), migrate (from v0.5), serve |
| `since` | further back: new windows; further forward: history stops asking for old months | collect |
| `keep` | shorter or smaller: maintain removes the months that fell out, at most one per round, announced 24 h before; longer, larger or `"off"`: removal stops, nothing comes back; history asks no window below the first kept month | maintain, collect (from v0.4) |
| `provenance` | from now on; rows already written stay; `status` in the container of each role says that nobody writes the relays down | collect, census, maintain, serve |
| `default`, `[collect.kinds]` | new levels and filters for new copies; when every kind becomes `skip` or stops being `skip`, the `collect` service stops or starts (`scale`), the parts change ([Shares](#shares)), and maintain writes the `governor` row and does not judge collect while none is to run ([flow.md#governor](flow.md#governor), [flow.md#alerts](flow.md#alerts)); the census opens its own subscription when kinds 10002 and 30166 are not stored with tags ([census.md#sources](census.md#sources)) | collect, census (from v0.5), maintain, migrate, serve |
| `content_max` | for new copies; a content that is stored stays, and one that was left out comes back only with `refetch` ([Large contents](#content-max)) | collect, census, maintain |
| `max_event_size`, `auth` | from now on | collect |
| `[identity] name`, `contact` | the `User-Agent` and the kind 0; the name of the installation in notifications and on the pages of serve; `name` also in the next answer of a read command and the next export, which read `bigbrotr.toml` at each run | collect (from v0.5), census (from v0.5), maintain, serve |
| `[identity] nip05` | the kind 0 | collect (from v0.5), census (from v0.5), maintain |
| `[identity] licence` | the next export, which reads `bigbrotr.toml` at its run | — |
| `memory` | the collect share and its sockets ([Shares](#shares)), the memory limit of a check of maintain, the reader limits that `migrate` writes ([flow.md#reader-limits](flow.md#reader-limits)); the limit of every service, so Compose makes again each one whose limit changed, the engines too | collect, maintain, migrate, serve |
| `[resources.memory_parts] clickhouse`, `collect`, `postgres`, `serve`, `census`, `maintain` | the same as `memory`: the limit of that service, and those of ClickHouse and collect, which share the rest; `serve` also bounds the records of the NIP-77 sessions ([api.md](api.md#sync-memory)) | collect, maintain, migrate, serve |
| `cores` | the limits of the processor of ClickHouse and collect, which Compose makes again, the CPU slots of reads that `migrate` writes, and the threads of the ranking ([below](#cores)) | collect, maintain, migrate |
| `connections` | new socket count | collect |
| `disk_free_min` | new governor thresholds; maintain writes the engine setting | collect, maintain |
| `bandwidth`, `transfer_per_month` | new governor limits | collect |
| `new_connections_per_second` | the new gap between two opens of each role ([resources](#resources)) | collect, census |
| `requests_per_minute`, `page_max` | the new bounds of the pace and of the page; what collect learned of each relay below them stays | collect |
| `own_hosts` | the limits of a host hold there no more, or again ([below](#own-hosts)) | collect, census, serve |
| `quiet_hour` | the hour of the heavy daily jobs ([below](#quiet-hour)) | maintain |
| `arrivals` | the next daily run of the job `keep`; a longer window takes back nothing that is gone ([data.md#arrival-window](data.md#arrival-window)) | maintain |
| `backups` | the next backup, which removes the older ones ([below](#backups)) | maintain |
| `[census] canary`, `directories`, `write_probe` | the canary pool, the sources of discovery, the write probe | census |
| `[census] geo_database`, `asn_database` | the checks `geo` and `net`; from no database to one or back, the parts change ([Shares](#shares)) | census, collect, maintain, migrate, serve |
| `[census.publish] enabled`, `relays` | publishing and where: serve gives the events of this installation in its answers, and takes the two keys only together | census, serve |
| `[census.publish] key_file`, `extended`, `vantage` | with which key and with what | census |
| `[rank] seeds` | the seeds of the next run; from none to some or back, the parts change ([Shares](#shares)) | maintain, collect, migrate, serve |
| `[rank.publish]` | NIP-85 publication: maintain signs, the census pushes | maintain, census, serve |
| `[serve] access`, `allowed_origins`, `trusted_proxies` | who may read, and through what | serve |
| `[serve] surfaces` | the surfaces that serve opens; the kind 10002 of the monitor key names the relay interface while it is open; with and without `"relay"` the parts differ ([Shares](#shares)) | serve, census, collect, maintain, migrate |
| `[serve] url` (v0.9) | the public URL of the relay interface: serve checks NIP-42 against it, census and collect keep it out of the registry and of collection | serve, census, collect |
| `[search] enabled` | on: maintain builds the text index (heavy, in the background); off: no new index data, the old data is cleared; the `admin` profile of ClickHouse changes | maintain |
| `[search] kinds` | maintain clears the text index and builds it over the new kinds (heavy, in the background); until the end a search reads the months that are ready ([api.md#search](api.md#search-building)) | maintain |
| `[alerts] notify` | the alerts that start from now on; an end goes out where its start did ([below](#alerts)) | maintain |

**The start of a role.** A role takes from its file the keys of its rows; a key that is missing has its default. `memory`, the one key with no default, is an error only when it is missing for a service whose row names it: the file of the census has none. A check across keys runs in a role only when its rows name every key of the check. A role that is given the whole `bigbrotr.toml` by hand (a Compose file of your own, the development stack) takes the same keys from it and no other. So a role cannot run a value that its hash does not hold: a reader that a row lacks shows as a role that ignores the key, in the test of that feature, never as a wrong `applied`. A service marked "(from vX.Y)" reads the key from that release. `migrate` reads the keys that set the ClickHouse share. <a id="serve-shows"></a>serve also shows the whole file, on `/v1/config` and on its page, and the state of the installation is judged by it: it reads for that the file that the last `config env` made (`deploy/shown/bigbrotr.toml`, named by `BIGBROTR_SHOWN_CONFIG`), and reads it again within 10 s of a change. That file holds every key that is not at its default, no comment, and of each entry of `directories` the host of its URL alone: serve is the service that the outside reaches, and only the census needs the token that a URL can hold. So a key that only the pages show has no serve in its row, and a change of it does not make serve again: a reader of the pages and a client of the relay lose nothing when `bandwidth` changes. The page can be ahead of a role for the time between the two commands; `not applied` names that role. Without the variable (a Compose file of your own, the development stack) the file of `-c` is shown, as it was at the start of serve. A command (`status`, `doctor`, `relay add`) reads `bigbrotr.toml` at each run and has no row.

**The files stay.** No command deletes a file of `deploy/roles/` or gives a name other bytes. A container that was made before the last `config env` still names its file, and without the file it does not start again. Measured on Docker 29.10.1 with Compose v5.8.1, with the file of a running container deleted: the container reads on; `docker compose restart` fails with `open …: no such file or directory`, and `docker compose up -d` with `bind source path does not exist`; Docker makes no folder of that name, because the mount has `create_host_path: false`; once the file is there again, the same container starts. `config env` writes a file when none has its name, so an edit taken back names the first file again; it writes again, new and renamed into place, a file whose bytes are not those that it computes, which a person or a fault changed. Two runs at once, and a run that stops half way, leave no half file and no name without its file ([deploy.md#one-run](deploy.md#one-run)). Nobody cleans the folder, on purpose: no command sees which file a container names. It gains one file for each service whose keys changed, at a `config env` after a change. A file is some hundred bytes with `relays = "discovered"` or `"seeds:N"` (the keys of the largest file of [Examples](#examples) are 199 B), and about 30 B larger for each listed relay: 6.2 KB with 200 relays. 1,000 applied changes of such a list, each in the files of collect, census and maintain, are 3,000 files and under 20 MB (computed). After a `docker compose up -d` that ended with no error, every container names a file of `deploy/compose.yaml`, and a person may delete the other files by hand.

**The hash of a role,** one for the name of its file, for its status row and, from v0.6, for `/v1/config`: SHA-256 over the bytes of the file, the lines of `.env` that the service gets, and the names of the alert targets that it is given, `notify_url` and `heartbeat_url` ([deploy.md#secrets](deploy.md#secrets); `backup_credentials` is no input, because an `s3://` target always has it and no other target does). The lines are `BIGBROTR_BACKUP_URL` for `migrate` and `maintain`, and `BIGBROTR_INSTANCE` for `maintain`. `config env` writes their values into `deploy/compose.yaml` for these services and for the `cli`, and `compose.yaml` passes neither: an edit of `.env` reaches a role by the one way alone, as an edit of the file does. The environment of the `cli` so holds the values last applied, and `config env`, `config check`, `status` and `doctor` read the two lines from the file `.env`. Measured: with both lines passed by `compose.yaml` to every service, a changed `BIGBROTR_BACKUP_URL` and `docker compose up -d` alone made every container again, collect too, with the new line and with no `config env`. The file name holds the first 16 characters of the hash, the status row all 64, and a screen prints the first 8.

The hash holds nothing that can be a credential. It takes the backup target as parsed, never the line: the kind, then the folder, or the bucket, the prefix, the scheme, host and port of the endpoint, and the region ([deploy.md#backup](deploy.md#backup)). The rules of the target give a credential no place: they refuse a user, a password, a path or a query in the endpoint, and every query key but `endpoint` and `region`. A line that they refuse counts as the one word `refused`; `config check` and `config env` exit 2 on it, and `config env` writes nothing ([Errors and warnings](#errors)). The content of a secret file is in no hash of a role, so a new key or a new password has its own steps ([deploy.md#secrets](deploy.md#secrets), [cli.md#key](cli.md#key)). The hash is shown in three places, each open to the operator alone: a file name in the install folder; `config_loaded` in PostgreSQL, and so in the PostgreSQL copy of a backup, beside your lines of `.env` in `config/env`; and `/v1/config`, which needs the operator token.

**What `applied` means.** A role computes its hash at its start from what it loaded, with the function of `config env`: the file again from the keys that it took, the two lines from its environment, the secret files from their variables. It writes the hash into its status row as `config_loaded`, and each tick writes it again: collect into the `collect` part of `governor.stages`, which the tick of a job keeps while collect is away, the other roles into `fields` of `role_status` ([data.md#postgresql](data.md#postgresql)). `status`, `doctor` and `config check` compute the hash of each role from the install folder, as `config env` would write it now. The file is applied to a role when the two are equal. The configuration is `applied` when that holds for every role whose state is `running`, `idle` or `paused`; else those roles are named. A role that is `stopped`, `late` or `stale`, or that has given no tick since its start, is not compared: its row says what an earlier moment loaded. With no role to compare nothing is said (`null`). <a id="engine-hash"></a>The two engines are compared in the same way. `config env` computes a hash for each: over its part of the release `compose.yaml`, the lines of `.env` that this part names, its share of `memory`, and what `deploy/compose.yaml` and `deploy/clickhouse/config.d` give it; not `users.d`, which ClickHouse reads again while it runs. The container gets the hash at its start: ClickHouse as the macro `bigbrotr`, from the variable `BIGBROTR_APPLIED`; PostgreSQL as the setting `bigbrotr.applied`. maintain reads both and writes them into its row, so an engine is compared while maintain runs. `docker compose up -d` makes the container of a changed engine again, and every role ends its work and waits meanwhile; so under `not applied: clickhouse` stands `applying restarts clickhouse: collection waits for them`. A person who starts one service uses `--no-recreate`, which leaves the change to that one way ([cli.md#repairs](cli.md#repairs)). Beside it, `generated files stale` says that an input of `config env` changed after its last run: `bigbrotr.toml` (a comment too: the copy that a backup holds is then old), a line of `.env`, the list of the secret files, `ch_admin` or, from v0.4, `identity_key` ([deploy.md#compose](deploy.md#compose)). The hash of the whole file only names the file (`config 7a1d0e4b`); it is not what is compared, because a change of `[serve]` leaves the file of collect as it was.

Every state that an edit of your files and the two commands can reach, with the file going from A to B:

| State | The role runs | `status` says (`applied` with `-v`) | The fix |
|---|---|---|---|
| no edit | A | `applied` | — |
| edit, no command; also after a restart, a reboot or `docker compose up -d` alone | A | `not applied: <roles>` · `generated files stale` | the one way |
| edit, `config env` alone, or with an `up` that failed before it made the role again; also after a restart or a reboot | A | `not applied: <roles>` | the one way |
| edit, both commands | B | `applied` | — |
| edit, taken back before `config env` | A | `applied` | — |
| edit, `config env` alone, the edit taken back | A | `applied` · `generated files stale` | the one way; it makes no container again |
| edit, both commands, the edit taken back | B | `not applied: <roles>` · `generated files stale` | the one way |
| `BIGBROTR_BACKUP_URL` or `BIGBROTR_INSTANCE` changed, an optional secret file added or removed | the old one | `not applied: <roles>` · `generated files stale`; after `config env` alone, `not applied: <roles>` | the one way |
| any other input of `config env` changed: a comment of the file, a key that no running role reads, another line of `.env`, `ch_admin`, `identity_key` (from v0.4) | A | `applied` · `generated files stale` | the one way |
| edit with an error in the file | A | `bigbrotr.toml has an error, and the roles run on without the edit`, with the first error; every other line as of the file applied last | `bigbrotr config check` |
| a value of an engine changed: `memory`, `[resources.memory_parts]`, `cores`, a port, the data folder, the image of an upgrade | A | `not applied: <roles>` with each engine that the apply starts again: ClickHouse alone for `memory` and `cores`, because PostgreSQL has the same part at every `memory` ([Shares](#shares)); every role stops before an engine goes and starts after the new one, also a role whose container stays, so each stop is a clean one; `generated files stale` until `config env` ran | the one way |
| the role is stopped, late or stale | — | not compared; its line says which | — |

A generated file that a person changed by hand is outside the table. `config env` writes it again; a role that had started on a changed file of `deploy/roles/` runs those values and is named `not applied` until `docker compose restart <role>`, because the name of its file did not change and Compose makes no container again ([deploy.md#troubleshooting](deploy.md#troubleshooting)).

`applied` judges the roles and the two engines. After `config env` alone with a line of `.env` changed that none of them gets (`COMPOSE_PROFILES`), `status` says `applied` and nothing more, and the change waits for the `docker compose up -d` that `config env` prints as its last line: `status` sees no profile of Compose. ClickHouse mounts the folders of `deploy/clickhouse/`, not a file with a hash in its name, so a restart of it after `config env` alone reads their new files (by reading `compose.yaml`, not measured).

`status` prints the state on lines of its own: the services on the first, what the apply costs, then the generated files, so that every name fits 80 columns ([cli.md#status](cli.md#status)):

```
config    not applied: collect, census, serve, maintain, clickhouse, postgres !
          applying restarts clickhouse and postgres: collection waits for them !
          generated files stale !
          fix: bigbrotr config env && docker compose up -d
```

Tests: `config::role_files_follow_the_table` (each key that the parser accepts has a row of the table, and the table in the code equals it, a service marked "from vX.Y" from that release; a change of a key gives a new file to the services of its row and to no other, and a changed comment gives none), `config::role_starts_from_its_keys` (a file with every key at a value that is not its default: what each role starts from has the value of the file for each key of its rows and the default for every other one; the file of the census has no `memory`, and a file of collect with none is exit 2), `config::role_file_is_a_fixpoint` (the file of each service, read by its role and written again, has the same bytes, so the hash that a role computes is the hash in its file name; a role that is given the whole `bigbrotr.toml` computes the same hash), `deploy::up_recreates_only_changed_roles` (after a change of `[collect] since` and the one way, the container of collect is new and those of census, maintain and serve are the same; after the change is taken back and the one way, collect mounts the first file again; after a change of `bandwidth` serve runs since the same instant and `/v1/config` has the new value), `deploy::restart_keeps_the_applied_file` (three runs of `config env` with no `up`, then a typing error and a changed `memory` in the file, then a restart: every role starts with the file that it had, the reader limits are the same, and no file of `deploy/roles/` changed), `deploy::up_alone_keeps_the_applied_file` (with a typing error in the file, and with a changed `memory`, `docker compose up -d` alone changes neither a role nor the reader limits; the one way, with another part of PostgreSQL too, then makes both engines again: each role ended before the first of them got its stop signal, collect had a clean stop, and the census has started after the new engines in the container that it had), `deploy::missing_role_file` (with the file of collect deleted, `docker compose up -d` exits with an error and makes no folder of that name; `config env` writes the file again, and `up` then starts collect), `deploy::env_lines_through_config_env` (an edit of `BIGBROTR_BACKUP_URL` and `docker compose up -d` alone makes no container again; the one way makes maintain again and not collect), `deploy::env_value_as_written` (a `BIGBROTR_INSTANCE` that holds `$`, `"`, a space and `#` reaches maintain and the `cli` unchanged), `config::role_hash_inputs` (a changed `BIGBROTR_INSTANCE` changes the hash of maintain alone, a changed backup target that of `migrate` and maintain, an added `notify_url` that of maintain; two targets that differ only in a password inside the endpoint give one hash), `deploy::refused_target_writes_nothing` (with such a password, or a query key other than `endpoint` and `region`, `config check` and `config env` exit 2, print no part of the value and change no file), `serve::serve_runs_its_own_file` (serve starts on its file; a changed key of `[serve]` names serve, the canary of `[census]` the census, and `/v1/config` has the hash of each running role).

There is no hot reload. It is a reserved mechanism with a trigger: a load test shows that a collect restart on the whole network takes more than one minute, or coverage shows gaps from restarts.

Release: v0.1 (a change applies at a start); v0.3 (the one way, one file for each role, the hash of a role and `applied`)

<a id="change-level"></a>
## Changing a level

- Raising a level (`lean` → `full`, `meta` → `lean`): new and imported events are stored at the new level. Rows already stored keep their level: the dedupe map and the per-relay sets know their ids, so no live copy or audit brings the body again. From v0.5, `bigbrotr refetch --kinds <list> [--since <date>]` makes them richer: it reads the ids of kind K below the target level from `events`, asks the relays that served each id (`REQ {"ids": […]}`, 500 per filter, with the credit of history), writes the richer row with the stored `ins`, and ends the wait of `level_raise` ([cli.md](cli.md), [statistics.md#level-raise](statistics.md#level-raise)). An id that no relay serves any more keeps its level, and `refetch` prints how many. Before v0.5 an import of full JSONL events (v0.4) is the only path.
- Raising a level from `meta`: as above, and the derived tables that read tags of that kind (`deletion` for kinds 5 and 62) are marked for a rebuild that maintain runs once `refetch` has ended. Every raise, from `meta` or from `lean`, also marks `facet_month`, which counts the events of each kind per level ([statistics.md#level-raise](statistics.md#level-raise)). `config check` names each table.
- Lowering a level (`full` → `lean`): new copies are stored at the new level. Rows already written stay as they are. `config check` prints the space they hold and the `prune` command that frees it.
- `skip` for a kind that was stored: rows stay; sessions from now on name the kind in their filter, so its absence stays "unknown", never "zero".
- `skip` → a stored level: past sessions had the kind in their filter, so past absence stays unknown until the audit (v0.5) covers it again.

Test: a raise of one kind on a replay instance, then `refetch`; every id that the replay server still serves is at the new level with its first `ins`, and the others are counted.

Release: v0.3 (raise for new events), v0.4 (imports), v0.5 (`refetch`)

<a id="prune-keep"></a>
## Freeing space: prune and keep

The file never deletes. To declare is reversible; to destroy is explicit. A typing error in the file never deletes data. One key acts on stored rows, and it is off by default: `keep` removes the oldest months. No key acts on an event because its author took it back: only the command does ([Marked events](#marked)).

Statistics count what was observed. `prune` and `keep` remove rows from the record and from the locators, not from the statistics tables. `prune` says so before it asks, and `bigbrotr rebuild <table> --drop-removed` removes the pruned rows from a statistics table on request ([cli.md#rebuild](cli.md#rebuild)). Two exceptions: `--author` takes that author out of them ([data.md#stays-removed](data.md#stays-removed)), and `--import` starts their rebuild without the rows of that import.

Release: v0.3 (`prune --before`), v0.4 (`keep`), v0.5 (the other forms of `prune`)

<a id="prune"></a>
### prune

`bigbrotr prune` deletes. It shows what it would delete, then asks for confirmation (the object name on a terminal, `--confirm=<name>` in a script). Grammar and output: [cli.md#prune](cli.md#prune).

| Form | Deletes | How space returns | From |
|---|---|---|---|
| `--before YYYY-MM` | events, sightings and transitions of whole `created_at` months before that month, but not the newest profile, contact list and relay list of each author, nor the requests that name one ([data.md#present-state](data.md#present-state)), and the `samples` of the `asked_at` months before it | at once: whole partitions go | v0.3 |
| `--provenance --before YYYY-MM` | sightings and transitions of whole months before that month; events stay | at once: whole partitions are dropped | v0.5 |
| `--kinds <list> [--to lean\|meta] [--before YYYY-MM]` | the stored rows of these kinds, or only their content (`--to lean`) or their content, signature and tags but `d` and `expiration` (`--to meta`) | when maintain compacts each partition it touched | v0.5 |
| `--marked --to lean\|meta` | of every event that is deleted, vanished or expired up to the last closed insert day: its content (`--to lean`), or its content, signature and tags but `d` and `expiration` (`--to meta`), for good; not of kinds 5 and 62, nor of what this installation signed | when maintain compacts each partition it touched | v0.5 |
| `--author <pubkey>` | every stored event of one author, with its sightings and transitions; with none stored nothing, and what the author dated up to then stays away all the same | when maintain compacts each partition it touched | v0.5 |
| `--id <id>` | one event with its sightings and transitions | when maintain compacts each partition it touched | v0.5 |

The rewriting forms delete rows with a lightweight delete, or with `--marked` write a row that wins over the old one ([data.md#marked-level](data.md#marked-level)); neither frees space by itself. Every prune writes a `prune_log` action; a partition with a `prune_log` action since its last compaction is compacted by maintain with `OPTIMIZE TABLE … PARTITION … FINAL`, under the same order and free-space rules as every compaction ([data.md#compaction](data.md#compaction)). So space returns after the prune, not when a partition happens to pass a part-count threshold.

`--kinds <list> --to lean|meta` writes the poorer copy first and then deletes the richer rows, partition by partition under the governor, so a crash between the two steps loses nothing ([data.md#prune](data.md#prune)). The rewrites that return space run under the history guard but never under the collection guard, smallest partition first, and only while free space minus the partition size stays above the engine refusal; each rewrite returns space before the next starts. `--marked` rewrites nothing itself, so it needs only the room of the rows it writes ([data.md#marked-level](data.md#marked-level)). So a full disk is freed by `--before` at once, and by the other forms as soon as free space is above the collection guard. Under it, or with no room for its next partition, a rewrite exits 1 (not enough disk) and changes nothing; one that loses its room between two partitions exits 1 too, with its row `running`, and the next prune or start of maintain with room goes on ([data.md#prune](data.md#prune)). `prune` and `status disk` say which forms free space now, and list the partitions that can be dropped now, with their sizes.

`prune` stops (exit 2) when the file still collects what it would delete:

- `--kinds <list>` while the file stores kind N at a level richer than the target (change `[collect.kinds]` first);
- `--before M` while history asks for months before M by `since`, or by a duration in `keep` that begins later (move `since` forward first);
- `--provenance --before M` while `provenance = "all"` and history asks for months before M.

The file has no author or id filter. What `--author` or `--id` removed stays away all the same: no copy of a relay and no import brings it back ([data.md#stays-removed](data.md#stays-removed)), and `prune` says so before it asks. `--marked` is refused by no value of the file.

<a id="marked"></a>**Marked events.** An event is marked when its author deleted it (a kind 5) or vanished (a kind 62 with `ALL_RELAYS`), or when its `expiration` passed. A mark is an observation beside the event: the event stays at the level of its kind, and every surface serves it as it is stored. `--marked --to lean|meta` is the one way to take the content of marked events out ([data.md#marked-level](data.md#marked-level)).

- It is for good: no later copy, import, `refetch` or raised level brings the content back. Only a restore does, and then the command must run again ([deploy.md#restore](deploy.md#restore)).
- The marks, and where and when the event was seen, stay, so the answers about deletion do not change. The requests (kinds 5 and 62) are never lowered, and neither are the events of a key that signs for this installation.
- An event that becomes marked after a run stays whole until the next run. The command says so before it asks. An operator who wants it again and again runs it from a timer, with `--confirm=marked`, once in 90 days (start value), not every day: the events that become marked in one day are in almost every month, so each run makes almost every month due for a compaction (its cost: [cli.md#prune](cli.md#prune)) and for a new base in the backup. A run each day would keep up to 35 copies of `events` at the backup target ([deploy.md#backup](deploy.md#backup)).
- When the content is gone from the disk and from the backups: [data.md#marked-gone](data.md#marked-gone). An operator who wants the whole record and a public face without the content of marked events runs two installations.

Each prune of a period leaves a `removed` marker ([data.md#prune](data.md#prune)). The marker is an input of the presence rule and of `bb.coverage`: a question about that period and that data answers `unknown` with the reason `removed` ([data.md#presence](data.md#presence)), never `absent`, "covered" or "zero". Sessions and census checks are never pruned, so past coverage stays readable.

Tests: `prune_keeps_statistics` (after `prune --kinds`, `prune --before` and one `keep` round, every statistics table equals its value before, and the presence rule answers `unknown` with the reason `removed` for the pruned windows); `prune::marked::rewrites_keep_statistics` (the same tables after `--provenance`, `--marked`, `--kinds [--to]` and `--id`, and after `--author` without the rows of that author); `keep_removes_whole_months` (months removed by duration and by size; [../EXIT.md#v0.4](../EXIT.md#v0.4) row 11).

Release: v0.3 (`--before`), v0.5 (the other forms)

<a id="keep"></a>
### keep

`keep` is the one automatic form that removes rows. Two shapes:

- **A duration** (`keep = "18 months"`): once a day maintain removes the oldest whole `created_at` month while all of it is older than the duration: with `"4 months"`, 2026-01 goes from 2026-06-01 on, and in July 2026-03 is the first month kept. The months count back from now, UTC, or from the end of the newest month of the record when that is earlier: so a record that no longer grows keeps its last months, however old they get.
- **A size** (`keep = "360GB"`): once a day maintain removes the oldest whole `created_at` month that is not small while the ClickHouse data of the installation on disk (record with its text index, locators, statistics tables and the copies of [data.md#prune-stats](data.md#prune-stats), without the tables of one run, [flow.md#growth](flow.md#growth)) is above the size (test `keep::a_run_takes_no_month`). So the size maps to the disk the user knows. The statistics tables are never removed and keep growing slowly (about 41 B per event, estimate, [data.md#prune](data.md#prune)), so over the years the same size holds a little fewer months of record. Bitcoin Core states pruning as a size the same way.

Both remove from events, sightings and transitions, and the `samples` of the `asked_at` months before the first kept month, with the same marker as `prune`. The newest profile, contact list and relay list of each author stay, however old, with the requests to delete or to vanish that name one, as with `prune --before` ([data.md#present-state](data.md#present-state)). Protections:

- `config check` prints the first kept month and the date of the next removal, and the limit of `keep` for the entity statistics tables: after a rebuild (for example after a change of the relay map) `relay_span`, `author_kind`, `author_relay`, `current` and `deletion` cover only the months still in the record, and the comments of their views say "A removed month leaves it at the next rebuild"; the period tables keep the removed months ([statistics.md#rebuild](statistics.md#rebuild)). Not printed: in `delay_first` a rebuild can change the rows of the other months too, for a burst that had events in a removed month ([statistics.md#rebuild](statistics.md#rebuild), step 5, [statistics.md#delay-first](statistics.md#delay-first));
- maintain removes at most one month per round, and `status` announces it 24 h before (`maintain.keep` of [api.md#res-status](api.md#res-status)). When `keep` has another value than the announcement, maintain runs the round at its start, at any hour: the announcement goes, or it has the new value, and no month goes earlier than announced;
- a copy of what goes: export the announced month alone, with `bigbrotr export --month <YYYY-MM>`, after the round of a day (`quiet_hour`). It has the time up to the next round, which removes that month. The announcement of a month stops no export; a removal stops each export that runs, of any month ([data.md#export-prune](data.md#export-prune)). So while one month goes a day, an export of the whole record that needs more than 24 h cannot end: for that one, write `keep = "off"`, and the smaller `keep` again after its end (test `keep::an_announced_month_is_exported`);
- a month is small below a tenth of a month: 1/30 of the bytes of the 3 newest months (start value). A removal costs the same whatever it frees: a pause of collect and the locators built again.
  - With a size a small month stays, whether it was removed before or not, and its bytes count as not freed. Why: the first years of the network hold little, and events of a removed month arrive again, live, at any time; with these months first, one a day, a small disk fills before a month goes that frees space.
  - With a duration a month that was not removed before goes however little it holds, once, the oldest first. Two kinds of month go only when none of these is left, the largest first, and not while they are small: one that was removed before and holds rows again, and one that holds only what history asks below its bottom ([collect.md#present-state](collect.md#present-state)). What a removal leaves counts for nothing in both. So the removals end, and a few rows stay;
- with a size, `status` and `config check` warn when the data stays above it once every month that goes is gone, with its rows in `id_index`, `tags`, `by_time` and `by_author`, and give the bytes above it (estimate): only the newest months, the small ones, their locators, `by_arrival`, which keeps the rows of removed months until their arrival leaves its window, and the statistics tables are left, and `keep` frees no more. The way out is a larger size, a larger disk, or `prune --before <month>`, which removes every month before that one in one action, the small ones too;
- with a size, these four locators hold the rows of a removed month until maintain has built them again ([data.md#prune](data.md#prune)). Until then the data can stay above the size by these bytes: `status` and `config check` give them, and no further month goes for them. Why: the rebuild frees them, and a removed month does not come back. Under a disk guard these bytes count as data, and further months go for them: a guard keeps the rebuild stopped ([flow.md#disk](flow.md#disk)), so only a removal frees the disk;
- a month goes only once every statistics table of the day job counts it, and every other one is built ([data.md#prune-stats](data.md#prune-stats)): while one waits for its rebuild, as each one before its first and after a restore, while one lacks an insert day that has ended, or while a day of the statistics is counted, the round waits and tries again each minute. Under a disk guard it does not wait for a rebuild, which stands still there, for only a removal ends the guard; past the history guard it still waits for the days of the statistics that have room, which go on there ([flow.md#days](flow.md#days)), but for no table whose last day failed and for none that reads it: the day can fail each time, and at the next guard live stops. A table that is not built or lacks a day then never counts all of the month, and the log of maintain names it. What a table counted stays for good, in the record too ([data.md#prune-stats](data.md#prune-stats)); tests `keep::waits_for_the_statistics`, `keep::waits_for_a_day_past_the_history_guard`, `keep::waits_for_no_day_that_fails`;
- the 3 newest months are never removed: a duration below 3 months is an error (exit 2), and when the 3 newest months alone are above a size, `status` and `config check` warn and nothing is removed;
- a date in the future, which anyone can write, moves neither the end of the record nor its 3 newest months: a month counts for both only when an event of it arrived in that month or later, by its insert day. Two cases stay open, and in both the months go one a day, each announced for 24 h. A clock that is far ahead while collect writes: an event that arrives then with a date near that clock counts, and the months go as if the clock were right. An import into a record that stands still: every event of a file arrives on the day of the import, so a date that was ahead when the file was made counts once it is past, and the record ends there;
- the two overflow partitions, sessions and census checks are never touched;
- history asks no window below the bottom that `keep` sets ([collect.md#history-asks](collect.md#history-asks)): with a duration the first kept month; with a size the month after the newest month it removed or announced, so the bottom stays up after a removal. A removed month is not fetched again, also not from a relay added later, but for the present state of people ([collect.md#present-state](collect.md#present-state)). With a duration a `since` older than the first kept month has no effect: `config check` says so, and plans history from that month;
- with a size, `config check` prints the free space when the ClickHouse data reaches that size (free space now + ClickHouse data now − the size), against the history guard at the steady partition size ([resources](#resources)), and warns when it is below: such a size would stop history before `keep` removes a month.

`init` never writes `keep` as an active line. When the disk reaches the history guard in less than 3 months at the answers given, the `init` summary says so and writes a proposed `keep` as a commented line: the free space − 2 × the history guard at the steady partition size, rounded down to 10 GB. On a 500 GB disk at 3 M events a day: 500 − 2 × 68 = 363, written as `"360GB"`, which leaves about 140 GB free at that size, above the history guard of 68 GB (estimate). Making `keep` longer or larger, or `"off"`, stops the removal; removed months do not come back.

Release: v0.3 (`prune --before`), v0.4 (`keep`), v0.5 (the other forms of `prune`)

<a id="errors"></a>
## Errors and warnings

An error stops: `config check` and `config env` exit 2, so nothing of the file is applied, and the roles run on, and start again, on the files last applied ([How a change is applied](#reload)); a role that is given a file with an error by hand does not start. A warning flags a valid but costly combination: it does not block, `status` repeats it while it applies, and `config check --strict` turns it into exit 3. A note gives a fact (encrypted content not stored); it never changes the exit code. A setup gap (no backup target, notify or heartbeat off) is printed on the one `setup` line, as in `status`, and is neither a note nor a warning. A message shows the value as written, but of a URL no more than its host, in whatever key it stands: its path and its query can hold a token. Only the path of a relay URL is shown, unless it is a secret one ([census.md#url-rules](census.md#url-rules)). Test `outward::no_message_shows_the_token_of_a_url`.

| Errors (exit 2) | Warnings |
|---|---|
| unknown or renamed key; wrong type; missing unit; unknown unit | `provenance = "off"` (refetch cost, reads that show "not recorded") |
| `[search] kinds = []`; credentials in a relay URL; a URL that the URL rules refuse; the `[serve] url` in a list of relays | `skip` inside an open default for a kind that relays keep (audit refetch); proposes `meta` |
| `since` in the future; `keep` below 3 months | a `keep` size below the 3 newest months; a `keep` size that the data stays above once every month that goes is gone; a `keep` size at which the free space falls below the history guard |
| unknown level; `lean` or a class rule for ephemeral kinds; kind out of 0 to 65535; partly overlapping ranges | a file that stores an event with kind 5 or 62 below `full` |
| a relay in a list of the file whose network `networks` does not hold; a secret key (`nsec1…`) in a value: the message never shows it | `memory` above the RAM of the machine; `memory` below the computed need (names the relays out of live, or the sockets that history lacks) |
| `memory` below what the services need together (rule `smallest-memory`), or below parts that the file sets (rule `memory-parts`, which names the keys); a part of `[resources.memory_parts]` below the least of its service; a `connections` number that the collect share cannot hold beside the message pool, working memory and the pool floor | expected live traffic above `transfer_per_month` |
| `[census.publish] enabled = true` without `relays`, before v0.9 or without `"relay"` in `[serve] surfaces`; publishing without the identity key file and without `key_file`; a `key_file` of another folder than `secrets/`; `auth = "on"` without the identity key file; a `vantage` that is not `"auto"`, `""` or 2 geohash characters | `[census.publish] enabled = true` with `[collect] relays = []`: nothing is measured, so nothing is signed; a duplicate relay after normalization; a listed relay that the registry holds as `blocked`, `dormant` or an alias; publishing with `vantage = "auto"` and no place found ("vantage unknown: set [census.publish] vantage") |
| `write_probe = true` without `BIGBROTR_PROBE_KEY_FILE`; a key file that a value needs and that breaks a file rule or the key format ([security.md#secrets](security.md#secrets)): the message names the file and the rule; the same key in two of the roles identity key, probe key, `nip85_key`, `key_file` | `generated files stale`: the `.env` block or a file of `deploy/` differs from what `config env` writes now, or a bind folder is missing; the message names what changed |
| `[rank.publish] enabled = true` without `BIGBROTR_NIP85_KEY_FILE` (names `bigbrotr key new nip85`) or without `[rank] seeds`; empty `relays` without `"relay"` in `[serve] surfaces`; a seed that is not a valid key | `[rank] seeds` differ from the seeds of the last run with publication on: a new service key (prints its npub); a `[rank.publish] relays` entry that is not the operator's own relay (prints the floor set of the last run); `relays` with `enabled = false`: nothing goes to them, as in a file that `restore` wrote |
| in an install folder, a missing secret file that `init` writes and `compose.yaml` gives to a service (names each one and `bigbrotr init --secrets`): Docker starts no service without it; a tokens file that serve refuses: no token in it, a line that does not parse, a file rule | `"relay"` in `[serve] surfaces` in `public` mode with no `url`; a list in `[search] kinds` that names a kind stored without its content (the search finds nothing there) |
| an alert target in the file (a key `notify_url` or `heartbeat_url` in any table, and in `[alerts]` any key but `notify`): the message names the secret file `notify_url` or `heartbeat_url` and never prints the value ([deploy.md#monitoring](deploy.md#monitoring)) | |
| a bind source under `BIGBROTR_DATA`, or the folder of a `file://` backup target, that exists and is not owned by `BIGBROTR_UID`: the message names the folder and the fix `sudo chown -R <uid>:<gid> <folder>`; `config env` creates the missing ones, owned by the operator ([deploy.md#data-folder](deploy.md#data-folder)); one whose links lead in a circle | |
| `COMPOSE_PROFILES` in `.env` holds `proxy` and `BIGBROTR_DOMAIN` is empty or no host name (v0.6): the message names the line to set in `.env` ([deploy.md#public](deploy.md#public)) | |
| `BIGBROTR_BACKUP_URL` in `.env` that the rules of the target refuse (a user or a password, a query key other than `endpoint` and `region`): the message names the rule and never prints the value ([deploy.md#backup](deploy.md#backup)) | |
| in an install folder, a `.env` that `config env` refuses ([deploy.md#env-file](deploy.md#env-file)); no `secrets/ch_admin`, or an `s3://` target and no `secrets/backup_credentials` | |
| an entry of `[resources] own_hosts` that is no host name | a host of `own_hosts` on which the registry has no relay |
| a network or a key of a later release | |

The check runs in two phases. Phase one: syntax, keys, types, units. Phase two, only if phase one is clean: checks across keys. All errors of a phase come out together. Each message says where (file, line, column), which key and value, which rule, and one fix. No message shows a credential, because a role logs the same messages: of a value with an `@` it leaves out all from the first `//` to the last `@`.

```
$ bigbrotr config check
7 errors, 1 warning in bigbrotr.toml. Checks across keys did not run. Nothing
was started.
error: bigbrotr.toml:4:1: unknown key `relay` in [collect]; did you mean
  `relays`?
error: bigbrotr.toml:7:3: relays[3] = "wss://…@relay.example.com": credentials
  in a relay URL are refused; remove the part up to "@"
error: bigbrotr.toml:10:9: since = "2027-03-01" is in the future (today is
  2026-12-10); write a past date, a duration such as "12 months", or "all"
error: bigbrotr.toml:15:7: kinds."7" = "header": unknown level "header";
  levels are "full", "lean", "meta", "skip"
error: bigbrotr.toml:16:1: kinds."1000-2000" overlaps kinds."1500-2500" (line
  17) and neither contains the other; split them, for example "1000-1499" and
  "1500-2500"
error: bigbrotr.toml:22:10: memory = "32G": unknown unit "G"; write "32GB" or
  "29GiB"
error: bigbrotr.toml:25:13: bandwidth = 60: a bare number has no unit; write
  "60MB/s"
warning: bigbrotr.toml:14:1: kinds."30078" = "skip" with default = "full":
  relays keep kind 30078, so every audit downloads those bodies again to drop
  them; consider "meta" (about 42 B per event)
$ echo $?
2
```

```
$ bigbrotr config check
1 error, 1 warning in bigbrotr.toml. Nothing was started.
error: bigbrotr.toml:20:15: connections = 6000 needs 2.85 GB of socket reserve
  (6000 × 464 KiB), plus 0.07 GB of message pool, 0.50 GB of working memory and
  the 0.20 GB pool floor: 3.62 GB; the collect part at memory = "7GB" is
  2.07 GB. Write connections <= 2736, "auto", or memory >= "13GB"
warning: provenance = "off": no per-relay NIP-77 sets; each full audit round
  downloads the ids of every relay again (about 3.1 TB per round at 1.4 billion
  events, estimate); relay presence, overlap and arrival spread will show "not
  recorded"
$ bigbrotr config check --json | jq '.errors[0]'
{ "key": "resources.connections", "value": 6000, "rule": "collect-share",
  "needs_bytes": 3617924864, "has_bytes": 2067502686,
  "fix": ["connections <= 2736", "connections = \"auto\"", "memory >= \"13GB\""] }
```

A role reads a file that `config env` checked. One that is given another file by hand runs the checks of its keys at start: with an invalid file it logs the same messages as JSON lines on stderr and exits 2, and with no file at its path it logs `no configuration file at /etc/bigbrotr/bigbrotr.toml` and `not started; run: bigbrotr config env && docker compose up -d`, and exits 2 (`migrate`, whose output a person reads, prints the same as its problem, [cli.md#errors](cli.md#errors)):

```
collect-1 | {"level":"error","msg":"configuration invalid","errors":1,"file":"/etc/bigbrotr/bigbrotr.toml"}
collect-1 | {"level":"error","msg":"connections = 6000 needs 2.85 GB of socket reserve …; write connections <= 2736, \"auto\", or memory >= \"13GB\""}
collect-1 | {"level":"info","msg":"not started; run: bigbrotr config check"}
collect-1 exited with code 2
```

The exact text of TOML syntax errors comes from the `toml` crate.

Release: v0.1

<a id="examples"></a>
## Example files

Five files, as `bigbrotr init` of v0.6 writes them, with the edits a user makes after. The first is complete; the others show the lines that differ from it. An earlier `init` writes only the keys its release knows. The numbers in the comments are those of a network rate of 3.0 M new events a day (estimate; a real `init` reads the rate from the header of the seed list). Each file passes `config check --strict`. Who each file serves: [product.md#users](product.md#users).

The smallest valid file, by hand:

```toml
[collect]
relays = ["wss://relay.damus.io", "wss://nos.lol"]

[resources]
memory = "3GB"
```

The default `relays = "discovered"` runs at `"3GB"` too, with 107 of its relays live; `"7GB"` gives every relay a live socket ([Shares](#shares)).

Release: v0.3

<a id="example-default"></a>
### The default installation

Enter at every question, or `bigbrotr init --yes`. The active lines are `relays` and `memory`; every other line shows a default and its reason.

```toml
# bigbrotr.toml · written by bigbrotr init 0.6.0 on 2027-11-12
# this machine: 16 cores · 64.0 GB RAM (58.2 GB available) · 3.6 TB free on ./data (NVMe)
# answers: relays discovered · store full · since all · memory 7GB
# same file: bigbrotr init --yes
# A line that starts with "#" shows the default and why. The value of every key: bigbrotr config check -v
# Check a change before a restart: bigbrotr config check

[collect]
relays = "discovered"                # every active relay; the census adds new ones
# networks = ["clearnet"]            # add "tor" to reach .onion relays; it starts the Tor service
# since = "all"                      # oldest created_at that history asks for: "all", a duration, a date, "none"
# keep = "off"                       # remove the oldest whole months: a duration ("18 months") or a size ("400GB")
# provenance = "all"                 # "off": no sightings; saves about 67 B per event, NIP-77 history costs more
# default = "full"                   # level of a kind no rule names: "full", "lean" (no content), "meta" (id, author, kind, time, tags d and expiration), "skip"
# content_max = "none"               # "16KiB": no larger content of a kind that people do not read; saves about 45 B per event
# max_event_size = "512KiB"          # a larger event is rejected and counted
# auth = "off"                       # "on": answer NIP-42 with the identity key when a relay refuses a read

[collect.kinds]
# encrypted = "lean"                 # 4, 13, 445, 1059, 1234, 7374-7376, 10013, 17375, 30024, 31234: ciphertext not stored
# A list of kinds only: default = "skip" and encrypted = "skip" above, then one line per kind:
# "0" = "full"                       # profiles; "30000-30099" = "lean" for a range; replaceable = "full" for a class

[identity]
# name = ""                          # who runs this installation; nobody is named unless you write it
# contact = ""                       # https:, mailto: or nostr:npub1…; added to the User-Agent relays see
# nip05 = ""
# licence = ""                       # SPDX licence of your observations in an export folder ("CC0-1.0"); empty: none stated

[census]
# write_probe = false                # test writes with the probe key; first: bigbrotr key new probe
# geo_database = ""                  # your own MaxMind city file; empty: no geo check
# asn_database = ""                  # your own MaxMind ASN file; empty: no net check

[census.publish]
# enabled = false                    # publish NIP-66 with the identity key; pushed to relays below
# relays = []
# key_file = ""                      # empty: the identity key (bigbrotr key show)
# extended = false                   # also publish the extended facts as extra tags
# vantage = "auto"                   # g of the 10166: from your egress address; "u0" by hand; "" for none

[rank]
# seeds = []                         # npub1… or hex keys whose view the ranking takes, for 1/8 of memory; empty: none

[rank.publish]
# enabled = false                    # sign NIP-85 assertions of the floor set; first: bigbrotr key new nip85
# relays = []                        # push them here; empty: served only by the relay interface

[search]
# enabled = true                     # the text index of the search; false: no index, no search
# kinds = "text"                     # the kinds that people write to be read; "all", or a list such as [1, "30000-30009"]

[resources]
memory = "7GB"                       # the whole installation; computed need for these answers: 6.2 GB
# cores = "auto"                     # ClickHouse and collect together: every core but one, or a number
# disk_free_min = "auto"             # max(10 GB, 1.2 × the largest partition); history stops at × 5/3
# bandwidth = "5MB/s"                # the ceiling of history and audit; the live traffic comes beside it
# transfer_per_month = "0"           # "0" = no limit; live alone is about 2.2 TB a month (estimate), and less keeps fewer relays live
# quiet_hour = "03:00"               # start of the heavy daily jobs; UTC, or "03:00+09:00"; the statistics at 00:15 UTC

[serve]
# access = "private"                 # every request needs a token (bigbrotr open); "public": anyone reads the pages, /v1 and the relay
# allowed_origins = []
# trusted_proxies = []
# surfaces = ["web", "api", "relay"]
# url = ""                           # the address of the relay for Nostr clients, as "wss://…/relay"; empty: none can log in with its key, and nobody gets direct messages and private app data (kinds 4, 78, 1059, 30078) from it

# advanced: rarely set; to set one, write its line under the name of its table
# [alerts]
# notify = "action"                  # the alerts that notify_url gets: those on which you must act; "all": every one
# [census]
# canary = []                        # empty: a pool of the 9 relays that answered best in 7 days
# directories = []                   # external relay lists as a discovery source
# [resources]
# connections = "auto"               # now 2,212: live first, one per active relay, then 400 for history
# new_connections_per_second = 20    # the whole host: collect opens one every 67 ms, the census every 200 ms
# requests_per_minute = 60           # the most to one relay host; collect finds what each host takes, from 18 up
# page_max = 5000                    # the most events of one request; less when the relay or the memory gives less
# own_hosts = []                     # your own machines, by name: no limit per host or address holds there
# arrivals = "35 days"               # how far back sort=arrived_ms goes; the events themselves stay
# backups = "35 days"                # how long a daily backup stays at the target; the newest, and one with a tag, longer
# [resources.memory_parts]
# clickhouse = "auto"                # now 4.19 GB: 1.34 GB to work, and 69% of what is left
# collect = "auto"                   # now 2.07 GB: 0.79 GB to work, and 31% of what is left
# postgres = "auto"                  # now 0.27 GB: buffers, connections and a health check
# serve = "auto"                     # now 0.27 GB: answers and the archive relay
# census = "auto"                    # now 0.13 GB: a round of checks
# maintain = "auto"                  # now 0.07 GB: its jobs
```

Release: v0.3; the `[search]` lines v0.9; the `[rank]` and `[rank.publish]` lines v0.10

<a id="example-small-disk"></a>
### A small disk

The whole network on a 500 GB disk. With all history, `init` says that history does not fit (about 793 GB with its text index, estimate). The user answers question 3 with `180d`: `bigbrotr init --since 180d`. History is then about 377 GB once, 71 GB of it for the profiles, contact lists and relay lists from before ([collect.md#present-state](collect.md#present-state)), and the disk grows about 52 GB a month, all with the text index; the history guard at the steady partition size is about 68 GB free, so the summary says that the disk reaches it in about 1 month: (500 − 377 − 68) ÷ 51.7 = 1.1 (estimate, [What init writes](#init-files)). The user then takes away the `#` of the proposed `keep = "360GB"`: 500 − 2 × 68 = 363, rounded down to 10 GB, the rule of [keep](#keep). `config check` prints that at 360 GB of ClickHouse data about 140 GB stay free, above the history guard. The lever is the time window, not the kinds. The other lines are as in the default installation and are left out here.

```toml
# bigbrotr.toml · written by bigbrotr init 0.6.0 on 2027-11-12
# this machine: 8 cores · 32.0 GB RAM (29.1 GB available) · 500 GB free on ./data (SSD)
# answers: relays discovered · store full · since 180 days · memory 7GB
# same file: bigbrotr init --yes --since 180d

[collect]
relays = "discovered"                # every active relay; the census adds new ones
since = "180 days"                   # history about 320 GB once, then about 44 GB a month (estimate); profiles, contact and relay lists of any age
keep = "360GB"                       # written by the user: all ClickHouse data at most 360 GB; about 140 GB stay free

[resources]
memory = "7GB"                       # the whole installation; computed need for these answers: 6.2 GB
```

Release: v0.3; the `keep` line v0.4

<a id="example-kinds"></a>
### A list of kinds for a service

A service that needs profiles, follow lists and relay lists of the whole network: `bigbrotr init --kinds 0,3,10002,10050`. `init` adds kinds 5 and 62 at `full` ([The requests stay whole](#requests-whole)): without them deleted and vanished profiles show as live.

```toml
# bigbrotr.toml · written by bigbrotr init 0.6.0 on 2027-11-12
# this machine: 8 cores · 32.0 GB RAM (29.1 GB available) · 1.8 TB free on ./data (NVMe)
# answers: relays discovered · store full · kinds 0,3,10002,10050 · since all · memory 7GB
# same file: bigbrotr init --yes --kinds 0,3,10002,10050

[collect]
relays = "discovered"                # every active relay; the census adds new ones
default = "skip"                     # only the kinds below; relays are asked only for them

[collect.kinds]
encrypted = "skip"                   # without this line the encrypted kinds would stay lean
"0" = "full"                         # user metadata
"3" = "full"                         # follow list
"5" = "full"                         # deletion requests: kept whole, so each proves itself
"62" = "full"                        # vanish requests: kept whole, so each proves itself
"10002" = "full"                     # relay list metadata
"10050" = "full"                     # direct message relay list

[resources]
memory = "7GB"                       # the whole installation; computed need for these answers: 6.2 GB
```

These six kinds are 14.9% of the events (measured, test corpus buckets 00 and 01). The header of the seed list has the shares of the kind groups and of no single kind, so the need counts every event: it is mostly sockets. For the same reason the estimates of the disk say `at most` with a list: each group that holds a kind of the list counts whole.

Release: v0.3

<a id="example-shared"></a>
### A shared machine

A strong machine that runs other services, with a small footprint: `bigbrotr init --relays seeds:100`. The computed need is 3.1 GB, written as `"4GB"` ([Shares](#shares)). The lever is memory: it defaults to the need, never to a share of the RAM. A shared machine that gives BigBrotr `"5GB"` with `"discovered"` runs 1,411 relays live and 401 on the daily revisit; `config check` names them.

```toml
# bigbrotr.toml · written by bigbrotr init 0.6.0 on 2027-11-12
# this machine: 32 cores · 128.0 GB RAM (41.0 GB available) · 2.0 TB free on ./data (NVMe)
# answers: relays seeds:100 · store full · since all · memory 4GB
# same file: bigbrotr init --yes --relays seeds:100

[collect]
relays = [                           # the best 100 of seeds.txt (2027-01-20), in coverage order: 83.6 % of events
  "wss://relay.damus.io",
  "wss://nos.lol",
  # … 98 more URLs, one per line
]

[resources]
memory = "4GB"                       # the whole installation; computed need for these answers: 3.1 GB
```

Release: v0.3

<a id="example-relay"></a>
### One relay, encrypted content kept

A relay operator who watches one relay from outside and keeps a safe copy of all its events, direct messages included: `bigbrotr init --relay wss://relay.example.org --encrypted full`. The relay is not in the seed list, so the disk and traffic estimates say `unknown until 24 h of collection`.

```toml
# bigbrotr.toml · written by bigbrotr init 0.6.0 on 2027-11-12
# this machine: 4 cores · 16.0 GB RAM (14.2 GB available) · 900 GB free on ./data (SSD)
# answers: relays wss://relay.example.org · store full · encrypted full · since all · memory 3GB
# same file: bigbrotr init --yes --relay wss://relay.example.org --encrypted full

[collect]
relays = ["wss://relay.example.org"] # your relay

[collect.kinds]
encrypted = "full"                   # keep the ciphertext of direct messages, gift wraps and drafts: a whole backup

[resources]
memory = "3GB"                       # the whole installation; computed need for these answers: 2.9 GB; the smallest that this file can have
```

A relay that serves direct messages only to the involved key keeps them from every installation, with or without AUTH ([AUTH](#auth)); the copy then holds what the relay gives to an anonymous reader. The `restricted` kinds of such a relay never count as absent ([collect.md#restricted](collect.md#restricted)).

Release: v0.3 (each file is a golden file of the `init` tests of its release)
