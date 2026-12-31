# Subject 9: the person who installs and runs it

Author A, after the core. Author D writes its second contribution. The core has already made: `core/{keys,fact,fault,repair,plan}.rs`, `bigbrotr/{role,tick,cli,text,env,log}.rs`, compose, users of the engines, a first `status` and `doctor` (`subject-1.md`, `subject-1-shared.md`). This page and `subject-9-settings.md` say how these are finished. Nothing here is made a second time.

## 1. What a person has when it is done

A person types one line on a Linux machine with Docker, answers four questions, reads one summary and starts. Within a minute `status` says "starting", then what is really going on. When something is wrong, one line names it and one command repairs it, and that command touches nothing else. A message reaches a phone when a person must act, and never for something that ends alone. A change of the settings says first what it will do. A year later the same person moves to another machine with the backup and one page of the guide.

## 2. Promises

1. (promise) From an empty folder to the first stored event: one command, four answers, one start. No command needs root.
2. (promise) Without an answer nothing is open to others, nothing is removed and nothing is sent.
3. (promise) A wrong settings file stops nothing that runs. The error names key, line and what is allowed, never the value.
4. (promise) Every screen, page, answer and message gives the same verdict, from the same facts.
5. (promise) What was not measured is "not known", never good.
6. (promise) Each printed repair repairs that fault and starts, stops or changes nothing else.
7. (promise) `status` works with ClickHouse dead. With PostgreSQL dead it says so within 3 s, with the command that starts it.
8. (promise) One fault gives one message, one more when it gets worse, and one at its end. A dead host is noticed by an outside service.
9. (promise) Looking never slows live.
10. (promise) What removes or replaces shows a plan first and wants its name typed back.
11. (feature) Released images for amd64 and arm64, with a proof where they were built.
12. (feature) Public address with HTTPS by one profile.
13. (feature) `/metrics` for a person who has Prometheus.

## 3. The form

### 3.1 to 3.5: settings, applied copy, memory, `init`, `config check`

The whole form is in `subject-9-settings.md`: 27 keys in one table, one applied copy for all roles with a hash for each service, fixed limits of memory for the small services, four questions with one summary, and a check that says what a change does.

### 3.6 Facts: the only thing that judges

`tick` in `maintain` works out the facts each 10 s; each reader works out again those that need only PostgreSQL, so a dead `maintain` is seen. One function for a fact. Times come from PostgreSQL, so there is one clock. A value of a moving thing is that of the last 5 minutes.

| Fact | look | act | Repair |
|---|---|---|---|
| disk | full in under 14 days; history has stopped | live has stopped; the engine refuses | `free_space()` |
| ClickHouse, PostgreSQL | started again once | no answer for 60 s; twice in 10 minutes | `start(engine)`, `log_of(engine)` |
| each role | slow | hangs, down | `start(role)`, `log_of(role)` |
| live | later than 5 s | none for 10 minutes; later than 30 minutes | `relays()`, `log_of(collect)` |
| history | waits, with its cause | | none |
| how far history is | in words: "82 % of the months, half of the relays done" | | |
| statistics | a table failed for 2 h, with next try | a closed day is missing for 24 h | `log_of(maintain)` |
| backup | off; due | none good for 26 h | `backup_now()` |
| backup is whole | | a piece does not read back | `backup_now()` |
| record is whole | an open number older than 10 minutes | a damaged or lost part; an event missing behind a sighting | `keep_all()`: delete nothing, `doctor --full`, guide |
| clock | | off by over 60 s | `clock()` |
| search | being built | stopped for lack of memory | `setting(search.enabled)` |
| relays | a named one is down; 5 % of hosts refuse us; one gives a quarter alone | | `relays()` |
| settings | the file differs from the applied copy, or has an error | | `apply()` |
| messages, outside watch | off | | `setup(notify)` |
| open to others | what a stranger reaches | | |
| bytes written for each byte kept | over 10 (start value), with the waste apart | | none |
| what changed since yesterday | | | from `status_hour`: events, relays, disk, faults |

"Off" for backup, messages and watch is a gap of the setup: it stands in the list and does not colour the verdict. A new installation is "starting" for 2 minutes after its tables were made.

**Four words for a role:**

| Row fresh (30 s) | Session open in PostgreSQL | Word |
|---|---|---|
| yes | yes | works |
| no | yes | slow; after 10 minutes: hangs |
| no | no | down |
| says "stopped" | no | stopped by a person |

A census that lives and ended no round for 30 minutes hangs too.

**What holds history.** Eight stages, in the order of the path: relays, sockets, memory, check, known, writer, ClickHouse, disk. Each writes one number: in how much of the last minute it was full. The cause is the **last** stage over one half. None is: the reason for which most relays wait.
*Refused:* each role writes what it waits for. With a slow disk all name memory (theme-f.md, B).

**Tables in PostgreSQL:** `role` (one row each 10 s: role, at, started, stopped, stages, waits), `fact` (once a minute and at each change of judgement: name, value, since, judgement, reason, repair), `hour` (one row an hour, for charts and "since yesterday"), `alert`.

### 3.7 Alerts and messages

An alert is a fact on "act". Ten, in this fixed order: disk, ClickHouse, role, live, record, backup damaged, backup late, statistics, clock, search. PostgreSQL has none: the state is in it; its death stops the heartbeat.

| Rule | Form |
|---|---|
| One fault, one message | the first holds back what it explains: disk refuses → live, statistics, backup late; ClickHouse → live, statistics, search; role collect → live |
| Worse | a second message when a fact goes one step deeper (disk: full soon → live stopped → refuses) |
| Not read | changes nothing |
| Through a restart | `alert(name, depth, since, told, ended)` |
| Send | the newest state, one try and two repeats after 10 and 60 s. An end carries both times, also when the start was never sent |
| Disk full, nothing can be written | the state is held in memory and the message goes out |

One JSON body with `text` and `content`, the same line in both: instance, what, since, repair, page of the guide. `heartbeat_url` gets one request each 5 minutes, unless disk (from "live stopped"), ClickHouse, a role or live is on "act". `notify test` sends one of each now.

### 3.8 The commands

| Command | What |
|---|---|
| `status` | the verdict and its first reason, then the facts. `--watch`, `--json` |
| `status relays` / `disk` / `backup` | the three on which a person acts; checks of relays are part of the first |
| `status history` | what holds it, with the eight shares |
| `doctor` | first line: "status says act: …". Then: tables of this build, rights of each user, files and secrets, versions of Docker and Compose, the newest 16 numbers both ways. Under 10 s, limits of the reader user |
| `doctor --full` | one SQL file counts events without a sighting and sightings without an event, by month; then `CHECK TABLE`. Asks before it starts, and says how long |
| `config check`, `config env`, `init`, `notify test`, `health <role>`, `completions` | |

- **After a hard stop**, 10 minutes after the start, the numbers around the stop are checked whole, once. An event that `complete(n)` finished may have no relay: it counts against `written.unsure`. `system.detached_parts` is read at each start. Neither a daily count nor a daily list of parts.
- **Repair:** `start(x)` is `docker compose up -d --no-deps --no-recreate x`. No repair is text by hand.
- **Output:** the sheet of subject 7, as text or JSON. A pipe gets the same text without colour. Progress is one line with done, of, and time left. Ctrl-C ends the running statement in ClickHouse too.
- **Help** of clap, with the examples of the table of commands; a test parses each example.
- **`./bigbrotr`** runs reads in the container `reader` (0.1 s and not 1.3 to 6 s) and changes in a new one. A path inside the install folder is turned into its path in the container.
- **HTTP of a role:** hyper, two routes, `/readyz` and `/metrics`. Ready: lock taken, both engines answered within 30 s. It asks for no work, so `up --wait` ends.
- **`/metrics`:** the verdict, each alert as 0 or 1, and 13 numbers: events and bytes stored, received, live delay, relays live, age of the last batch, seconds of a sync, parts, disk free, memory of the role, connections opened and failed, wait for ClickHouse, requests answered and refused. No rules file and no Prometheus in Compose; the guide has three lines for who has one.
- **Upgrade until 1.0.0:** three lines in the guide: backup, new `compose.yaml` with its sum checked, `config env && up -d`.

### 3.9 Release, guide, first page

- **Release** by a tag `v*`: builds amd64 and arm64, each on its own machine; runs each image (`migrate`, `/readyz`, the refusal of a private address by name in the log); pushes by digest; `compose.yaml` names every image by digest; `SHA256SUMS`; the statement of GitHub for files and image; draft. A person publishes. No list of parts.
- **Two scripts, in the list of the release issue:** *install by the guide* on a clean Debian 13 and on a machine with SELinux, as a plain user; *restore on an empty host* from the backup alone.
- **Guide typed in CI:** install, backup, restore. The first minute is judged: `status` right after `up` says "starting" or "works", nothing else.
- **Guide:** pages of today, one version. Out: provider, NIP-85, upgrade of today, terminal screens, API changes, signed exports. "Check relays, store nothing" becomes a page with settings (kinds 10002 and 30166, `since = "none"`). One page holds the words that a user meets. One page says what the product is and is not. Sizes, disks and alerts stand once. References are printed by the program; dead links and commands that do not parse stop the build.
- **First look:** `README.md` (what, a picture, the install line, licence), `SECURITY.md` (private report, which versions get a repair), `CONTRIBUTING.md` (one page), a form for a fault that asks for `status` and `doctor`. Both articles stay; pictures are made at a release.
- **Security page:** the rules stay. A row of the table of threats has the path of a test that exists.

### 3.10 Refused

| Refused | Why |
|---|---|
| One settings file for each role | the hash as a label does the same with one file |
| `doctor --report` | it can only hide secrets that it knows |
| Weights of memory, 6 keys | the percentage was the fault (#2774) |
| Alerts for what nobody acts on | they are "look" in the list |
| Repair as text at the place of the fault | that is how the wrong repairs of #2735 came to be |
| A page of the settings | `config check` says it |

## 4. Moved, written again, left

- **Moved:** `bigbrotr/deploy/{dotenv,owner}.rs`; `deploy/install.sh`; `deploy/{proxy,staging}`; `config/{kinds.tsv,seeds.txt,seeds-exclude.txt,cdn-ranges.txt}`; `config/{size,kinds}.rs`; `host.rs`; `caller.rs`; `heartbeat.rs`; `docs/guide` with `guide.py` and `session.py`, less what goes; `docs/blog`; `Dockerfile`.
- **Written again, after reading:** `config/{mod,keys,edit,exposed,estimate,derived}.rs`, `deploy/env.rs`, `init/*`, `machine/probe.rs`, `alerts/{eval,notify,metrics}.rs`, `maintain/tick.rs`, `metrics/*`, `status/*`, `store/ops/doctor*`, `cli/*`, `release.yml`.
- **Left:** `config/{phase_two,role,census,live_cap,loaded,here}.rs`, `config/identity.rs` (list of licences), `init/files.rs` with 288 stored files, `report.rs`, `alerts/rules_file.rs`, `upgrade/`, `around.rs`, `deploy/observe`, stored screens, `store/ops/scrub*`, table `invariant_day`.

## 5. Items

| Ids | What |
|---|---|
| 9.1, 9.2, 9.3, 9.6, 9.7, 9.8, 9.9, 9.12, 9.5, 9.46 | keys |
| 9.14, 9.15, 3.40, 3.33, 9.47 | one applied copy, users, start of a role |
| 9.4, 9.13 | memory (places: subject 3) |
| 9.16, 9.17, 9.10, 9.18, 3.41 | `init` |
| 9.11, 7.43 | `config check` |
| N.20, 2.22, 6.29, 6.30, 7.41, 5.43, 4.12, 4.15, N.13, N.14, N.15, 9.19, 9.20, N.34 | facts and `status` |
| 3.21, 3.22, 3.23, 3.24, 2.40, 4.3, 9.21, 9.22, N.16 | `doctor` |
| 2.23, 9.23, 9.24, 9.25, 9.27 | alerts and messages |
| 9.26, 9.28 | HTTP of a role, metrics |
| 2.49, 9.35, 9.38, 3.45, 7.42, 9.31, 9.32, 9.37 | errors, repairs, output |
| 6.35, N.31, 5.35, 2.51 | open to others; rules of security; number of the installation |
| 9.29, 3.42, 8.13, 3.43 | upgrade, release, two scripts, staging |
| 3.46, 9.49, 9.50, 9.51, 9.52, 8.24, 8.25, 8.26 | guide, site, first look |

Begun in the skeleton: 9.1, 9.14, 3.33, 9.46, 9.47, 2.22, N.20, 6.29, N.16, 2.49. The door of HTTP (6.35) is written by subject 6; here stands only its setting.

## 6. Faults that must stay impossible

#2735 (thirteen: "nothing to do" beside a fault, a repair that changed another container, "resolved" while the disk was full): one list of facts, repairs as functions. #2714, #2663 (a slow role called dead; looking made live late): two signs; limits of the reader. #1404, #1499, #1408 (false alarms; "ok" for nothing): only closed numbers; "not known". #2774 (PostgreSQL killed): fixed limits. #2213 (the alert had another limit than the guard): one function. #2313 (no alert while a batch stood): the age of what waits. #3018 (a failed statistic was silent). #1410, #2155 (`config check` said what collect did not do): one resolver. All rows: `faults-W4.tsv`.

## 7. Order of work

1. **First contribution (A):** keys, `config env`, `init`, `config check`, facts, `status`, `doctor`, alerts, messages, metrics, with their decision tables.
2. **Second (D):** guide, site, release, two scripts, first look.

One reader. Two for the file that says what is open to others and for the reader of secret files.

## 8. Done when

- On the same installation the old and the new `status` name the same fault in eleven made states: each role stopped, each engine stopped, disk at three depths, no relay up, clock off, backup target away, a wrong settings file. Each difference is one line.
- Each repair was run in its state, repaired it, and `docker ps` shows no other container younger than before.
- The old forecast and the new one differ by under 30 % for four answers, against the bytes that staging has.
- A person who does not know the project installs by the guide on a clean machine, and one with SELinux; restore on an empty host works from the backup alone; one alert and one stopped heartbeat arrived outside.
- The rows above say taken or left out in `features.tsv`.
