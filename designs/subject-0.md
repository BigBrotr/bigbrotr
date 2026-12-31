# Subject 0: the ground

Everything here serves the writing. The part that the first author needs is ready to run (`setup.md`). The shared part comes with the core. The rest is written by author A beside it and after.

## 1. What a person has when it is done

A person who changes the product knows within minutes if it compiles, and within half an hour what broke. A red test says which promise broke, with a few events that show it. Whoever stops the program at any step finds that nothing is lost, because every step was stopped before in every way. Nobody has to learn how the tests are made: there is one way to make an event, a relay and a database. Agents can work without questions and cannot open the door to a release, to the record of staging or to the old branch.

## 2. Promises

1. (promise) What does not compile, or breaks format or lint, does not enter `next`.
2. (promise) An agent cannot publish, tag, force a push, merge into `main` or `dev`, read a token of GitHub, or change its own guards.
3. (promise) Each writer, removal and restore was stopped after each of its steps in the four forms, and kept its promises.
4. (promise) Each question was asked in each state in which its answer can differ.
5. (promise) No test touches a relay of others or a record of staging.
6. (promise) A test that fails is named, with its seed. None is run again until it is green.
7. (feature) All tests of a push take under 30 minutes on four machines of GitHub.
8. (feature) Each night, once wave 2 has begun: all stories, real kills, power cuts, random bytes. Each week: arm64 and the witness.

## 3. The form

### 3.1 Crates

Eleven, all made in the first commit, empty, with their edges and the outside dependencies of their old code. So nobody changes the workspace, and `Cargo.lock` seldom changes. The lint for unused dependencies is off until step 2 ends. A crate keeps its name of today where it stays.

| Crate | Knows | Holds |
|---|---|---|
| `core` | nothing | values and rules, no I/O: events, addresses, kinds, claims, keys, questions, facts, sheet |
| `net` | core | every connection to a relay |
| `store` | core | both engines, schema, writer, `counted`, disk |
| `collect` | net, store | live and history |
| `census` | net, store | checks, map, registry |
| `query` | store | the only place that reads for an answer |
| `jobs` | store, query | counts, ranking, cleaning, backup, restore, export, import |
| `serve` | query, net | HTTP, relay, pages |
| `bigbrotr` | all above | roles, commands, init, settings on disk |
| `replay` | core | made relays |
| `kit` | all | the rest that only tests need. Only tests depend on it |

What holds the edges: Cargo.toml. `serve` cannot name `store`, so it sends no SQL. The two clients inside `store` are private; others call its functions (A.7). `crates/bigbrotr/clippy.toml` refuses the types of the doors to the engines, so no command has SQL of its own. There is no test about layers (8.22). *Refused:* `collect` inside `bigbrotr` as today (141,000 lines are compiled whole for each change, #2899); new names (`record`, `read`), a rename with no gain; fewer crates.

### 3.2 `SHARED.md`

It is the page `subject-1-shared.md`. The skeleton puts it at the root of the branch, with the owner of each crate (the table of areas in `WORK.md`). `quick` prints each place in it that is not there yet; once step 2 has ended that is a failure.

### 3.3 The branch and GitHub

| Rule | Value |
|---|---|
| `next` | no deletion, no forced push, pull request, squash, one required check: `quick`. No approval: all agents are one account |
| `main` | nobody updates it until the release. Without this an automatic merge into `main` needs no check |
| `dev` | as today |
| automatic merge | on |

`ci.yml` on `next`:

| Event | Jobs |
|---|---|
| pull request | `quick`: format, clippy of all targets, guards. Newer push cancels |
| push to `next` | `quick`; `tests` 1/3, 2/3, 3/3 and `states`; `image` for amd64, started, five stories. Not one stops another |
| branch `night/<date>` | `image`, all stories, stops with real kills, power cuts, fuzz (3.9) |
| branch `week/<date>` | arm64 |

The timer of the lead makes the branches `night/` and `week/`. GitHub runs a schedule only on the default branch, and `gh workflow run` finds only a workflow that stands there; a push needs neither. Six jobs for a push fit the 20 machines of the free plan. Taken from today's file: mirror of Docker Hub, cache of dependencies written only by a push, nextest 0.9.154, limit of 240 s for one test, smallest rights.
*Refused:* `tests` as a condition of the merge (people would wait); merge queue (it runs all tests before the merge); the train (2,278 lines); an issue for each flaky test (it is a line of the red list).
After the last round the required checks are `quick`, `tests`, `states` and `image`.

### 3.4 The guards

They are written and tested: `/work/scratch/guarantees/setup/.claude/` (`guard.py`, 279 lines in the place of 450; its self-test passes). The hook takes its rules from the deny list, so there is one list.

- **Gone:** rules about merge-train, tick, profile, promote, longrun, project.json, loop files, `tests/acceptance`; the hook that writes the beat.
- **Changed:** `gh pr merge*` leaves the deny list, because a refusal there wins over everything. The hook then passes only `gh pr merge <number> --auto --squash`. It passes `gh pr create` and `gh pr edit --base` only with `next`: the default would be `dev`. `tools/gate` and `ci.yml` may be edited; the lead reads each such change.
- **Stay:** tags, releases, force, `main`, `--no-verify`, statuses, workflows, tokens, deletions, `sudo`, global git settings, `/work/archive`, `/data`, `.claude/`, `CLAUDE.md`, `WORK.md`, `rust-toolchain.toml`. Attribution stays empty.
- Authors start in their own worktree of `next`. A session that starts in `/work/src` has no guards. Only the lead starts there.

This is no sandbox: a command that hides a path passes. It stops slips, not intent.

### 3.5 One script

`tools/gate`, under 300 lines, one word each: `quick`, `up`, `tests I/N`, `states`, `stories [--all]`, `night`. `up` starts the engines of `compose.yaml`: project `next-dev`, in memory, ClickHouse 18223 and 19100, PostgreSQL 15532, S3 18433, so they stand beside the old ones. nextest cuts the shares (`hash:I/N`). No weights, no second runner.

### 3.6 The kit: `kit` and `replay`

- **`kit::world(script)`**: events with keys from a seed, signed for real. A short text says what is meant: `note(ann, "2026-03-01")`, `delete(ann, note)`. The script is also the truth. No other way to make an event.
- **`kit::relays(script)`**: `crates/replay` without its load test and `outage`. A relay is events and a list of behaviours: `cuts_after(n)`, `silent`, `says_closed("…")`, `page(500)`, `hides(id)`, `lies_about_time`, `floods`. One table of behaviours, a few lines each. The proxy and the certificates come with it. The tool has no tests of its own.
- **`kit::pair()`**: a database pair for each test, with the real schema, copied from a template (`CREATE DATABASE … TEMPLATE`, `CLONE AS`; a copy of the large fill took 1.5 s, #3098). It gives connections of the users of the roles, never of the administrator (#1180).
- **`kit::clock`**: a decision takes `now` as a value. A role takes `core::time::Clock`; the clock of the test moves by hand. A real wait stands only in stories.

### 3.7 The four forms of a stop: `kit::stops`

The kit stands between the program and the engines. It is a small HTTP proxy for ClickHouse and a reader of frames for PostgreSQL. **Each statement is one step**, so the product has no hook for tests, and a new statement is stopped without a new test. A step has the name of its table, from the query id.

| Form | What the kit does with statement n |
|---|---|
| refused | does not send it on, cuts the connection |
| answer lost | sends it on, waits for the end, cuts |
| late | cuts, starts the program again, then sends it on |
| sleeps | holds the answer and does not run the program; starts a second one; then lets the first go on |

```
kit::stops(program, |record| promises(record))    // all steps × 4 forms, one database pair, other ids each time
```

After each stop: start, run to the end, ask the promises, print `step 3 sightings, form late, seed 7` when one fails. All writers, removals, restore, the switch of a count and the import are in one list; a new one adds a line. Budget: 400 test seconds. At night a child process gets a real `kill -9` at the same places.
*Fallback, if frames of PostgreSQL cannot be told apart:* the two client types in `store` take the place of the proxy, with one function that is compiled for tests only.
Lost data on the disk is not seen here. That is `tests/load/power-cut`, which stays: 300 cuts for T1, then each night the forms of the writer.

### 3.8 States: `kit::state`

| State | How it is made |
|---|---|
| fresh | the schema, nothing else |
| normal | 2,000 events, 6 relays, 3 days, through the real writer and the night. It holds the shapes: 300 versions of one address, one event cited by 500, one tag on 400, every kind of the table, a hidden kind |
| rebuilding | normal; a rebuild stopped half way |
| restored | backup of normal, restored into empty engines |
| removed | normal; an author, an event and a month taken out |
| twice | normal; every row that can stand twice does, and merges are off |

Made once for each run on the machine `states`, asked as the read-only user. The expected numbers are counted from the list of events in Rust, never by a second SQL. One table, question × state, stands in `crates/kit/tests/states.rs`: a cell is an answer, or empty with the reason why it cannot differ. In "twice" the answer equals "normal", for every question, with no cell to write (A.4). A page or endpoint adds its row when it is written.
The very large shapes (one author with 5 M events) are a story at night on the smallest machine.

### 3.9 Stories, night, witness

Ten stories, a real program and real engines: install by the guide; live and history; kill and go on; full disk; engine away for 5 minutes; backup and restore; removal while live runs; export and import; strfry; the smallest machine with the worst events. The first five on each push. After each story one general look: no column of a final row is 0 or empty in all rows (#2154), and no served number is 0 for ever (#2158).
Night: all ten, the 40 days of data, stops with kills, power cuts, eight fuzz programs of 5 minutes (event, relay message, NIP-11, address, HTTP filter, cursor, client message, import line).
**Witness** (`tests/witness.py`, from `oracle.py`): its own socket, none of our code, reads NIP-11 itself, listens to 20 relays for an hour, then asks our API for the same pairs. Each week and after a change of collecting. Below 99 % of the pairs in the time that we claim: a line of the red list.
**Load**: one run of an hour beside `next-live`; it prints lost, late, and the part that costs the most.
A second relay program beside strfry and nak comes with subject 3: nostr-rs-relay, pinned by digest.
**Look of the pages**: one page with every part in every state, drawn from examples, no engine; a browser reads it at three widths and two themes, once normal and once at the limit.

### 3.10 Trial T14, in wave 2

The lead draws twelve faults from `faults-*.tsv` with `shuf`: two of each kind, #1494 in the place of one of "order". A reader breaks the new code for each, one at a time. It holds when at least 10 of 12 are red where testing.md puts them, and at most 4 are seen only by a story. Else: those kinds get a story. The filling of "normal" takes at most 60 s; else it gets 500 events. A table is tested alone by 3 to 30 rows into its `Null` table (subject 5, 3.4); if that takes more than 50 lines to prepare, `kit` gets the helper.

### 3.11 Memory of the work

Two lists in `docs/lists/`: `features.tsv` (final.tsv with a column "taken in", "left out" or "not yet"), and `faults.tsv` (all `faults-*.tsv` with the path of the test). `DECISIONS.md` begins empty: one line for each decision, with need and evidence. One map of the crates: the table in 3.1. No specification beside the code.

## 4. Moved, written again, left

- **Moved:** the hook (now `guard.py`); `rust-toolchain.toml`, `clippy.toml`, versions in `Cargo.toml`; `compose.yaml` (new ports, new name); `crates/replay/src/{lib,serve,served,wire,neg,http,tap,stall,hostile,cases,fixtures,store}.rs`; `tests/load/{power-cut,lazyfs}`; fuzz programs of the parsers above; `design/study/tools` for the browser check; parts of `ci.yml` named in 3.3.
- **Written again:** `tools/gate`, `ci.yml`, `oracle.py`, kits of `tests/common`, `nextest.toml`.
- **Left:** all other files of `tools/`; `crates/replay/src/loadtest`; `tests/acceptance`; `tests/upgrade`; `gates/`; `.claude/agents`; `docs/{LOOP,EXIT,CODEMAP,ARCHITECTURE}.md`, `ROADMAP.md`; `docs/spec`; the 356 stored screens; tests about texts and layers.

## 5. Items

- Where tests stand and what they share: 2.50, 8.17, A.2, A.4, N.27, 8.3, N.35
- Tools of the tests: 8.10, A.1, A.3, 8.16, 3.44, 8.2, 9.48
- Stops and power: 8.12, 8.15
- Large and hostile: 8.11, A.5, 8.19
- From outside: 8.14, N.19, N.28
- Look: 7.4, 7.49, 9.33
- By hand, at the end: 8.8 (one file of `core`, `core::claim`)
- Held by the compiler: 8.22, A.7
- Work: N.30 (form in subject 1), 8.1, 8.4, 8.9, 8.20, 8.21, 8.23 (`cargo deny`, each night)
- Gone: 4.45, 8.5, 8.6 (a unit keeps the sessions), 8.7, 8.18, A.6 (the check of the PostgreSQL file goes to subject 2)

## 6. Faults that must stay impossible

#1494, #1500 (a write that lands late, a writer that comes back): forms three and four. #2154, #2158 (a number that is always 0): the general look. #2519 (not found, while an index is built), #2744 (empty tables called complete), #3132 (rows that stand twice): the states. #1180 (a right is missing only on a real machine): users of the roles. #2270, #2774: the smallest machine. All rows: `faults-W4.tsv`.

## 7. Order of work

1. **Lead:** `setup.md`, part 1.
2. **With the skeleton:** `SHARED.md`, the kit as far as the first path uses it, `tools/gate`, jobs `tests` and `image`.
3. **Author A, wave 1:** states with their table, all behaviours, stories, night, witness, two lists.
4. **Wave 2:** first whole run, T14, load.

No part needs two readers. The hook gets one reader who tries to pass it.

## 8. Done when

- A pull request that does not compile stays out; one that does enters with no hand.
- Thirty commands that the guards must refuse are refused, and the commands of `WORK.md` pass (self-test of the hook).
- The same writer with step A of the sync taken out is red in the power cuts, and with step 3 before step 2 red in the stops.
- Each question has its row in the table of states; each row of `faults.tsv` has a test that exists.
- A push takes under 30 minutes and at most 12,000 test seconds (today 49,692 in run 52935335569).
