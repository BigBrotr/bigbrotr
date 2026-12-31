# Subject 1: what all others share

The author of the skeleton writes each thing below, once. This page becomes `SHARED.md` of the branch. **Before you write a helper, look here. Do you need one that is not here? Ask the owner of the place; nobody writes a second one.** A thing comes into this list when two areas need it, not before.

The skeleton makes each of these real with the first path. It adds no method that the first path does not call, except where the last column says so.

## Layout

The eleven crates and their edges are those of subject 0, 3.1. Cargo holds the edges. A place below is `crates/<crate>/src/<file>`. Owner of `core`, `store`, `kit`, `replay`: the author of the skeleton (area A of `WORK.md`); of the frames: the area that owns the crate.

## Types and rules: `core`

| Thing | Place | One line | Who else |
|---|---|---|---|
| `EventId, PubKey, Kind, RelayId, SessionId, Number, Event` | `core/lib.rs` | one type for each number that must not be mixed up | all |
| `Second, Millis, Day, Month` | `core/time.rs` | `created_at`, receive time, insert day, partition; `Month::of(second)`; `clock::Clock` gives now | all |
| `Method, Access, Level, Status, Purpose` | `core/session.rs` | the closed lists; number in the engine and word, both from here | 3, 5, 6 |
| `parse`, `verify` | `core/event.rs`, `verify.rs` | bytes to a checked event, or a word why not | 3, 8 |
| `url::Relay` | `core/url.rs` | the one written form of an address; the group of an address | 3, 4, 8 |
| `kinds` | `core/kinds.rs` | name, class (replaceable, addressable, ephemeral), restricted, one-time key; the SQL list is made from it | all |
| `Levels` | `core/policy.rs` | what is stored of a kind: skip, lean, full | 2, 3, 8 |
| `claim::reads` | `core/claim.rs` | was this kind at this time read by this session | 3, 5, 6 |
| `rule::lets` | `core/rule.rs` | does a removal rule let this row in | 2, 3, 8 |
| `group` | `core/group.rs` | who is behind an address, and turns between groups | 3, 4 |
| `named(event)`, `stands(row)` | `core/named.rs`, `relay_state.rs` | addresses that an event names; the one sentence about a relay. Subject 4 writes them | 3, 7, 8 |
| `mark::of` | `core/mark.rs` | deleted, vanished, expired, replaced: one function, subject 6 writes it | 5, 6, 8 |
| `wait(since, now, told)` | `core/retry.rs` | the one ladder of all repeats | all |
| `Room` | `core/room.rs` | bytes that are held; waits in order, gives back when dropped | 3, 4, 8 |
| `Stranger` | `core/stranger.rs` | a text that did not come from us; no `Display`; only the two drawers can open it | all |
| `num` | `core/num.rs` | numbers, bytes, durations, dates as words; the same on page and terminal | 7 |

## What a person sees: `core`

| Thing | Place | One line |
|---|---|---|
| `Fault { what, class, repair }` | `core/fault.rs` | the only error that a person reads. `class` gives exit code and HTTP type. Inside a crate errors are plain enums; they become a `Fault` at one place for each crate |
| `Repair` | `core/repair.rs` | a closed list of functions that give a command, with its arguments. No repair is a free text. One test runs each |
| `Fact { name, value, since, judgement, reason, repair }` | `core/fact.rs` | judgement: good, look, act, not known. `verdict(facts)` is the worst one. Status, doctor, alerts and page draw facts |
| `Sheet { title, says, facts, parts, left_out, as_of }` | `core/sheet.rs` | one answer. `Part` is `Facts`, `Table(columns, rows)`, `Picture`, `Text(Stranger)`, `Links`. Page, terminal and JSON are three drawers of one sheet |
| `Question`, `Column`, `Count` | `core/questions/` | a question is one value (`3102-form`); one file each |
| `Key` | `core/keys.rs` | one row for each setting: name, type, default, limits, who reads it, one sentence |
| `Plan` | `core/plan.rs` | what an act will do, with sizes, and the word to type back (9.38) |

Exit codes: 0 done, 1 failed, 2 refused or wrong words, 3 done and something was found. HTTP types: wrong question, no right, not found, too much, not now, our fault.

## The one door to each engine: `store`

| Thing | Place | One line |
|---|---|---|
| `ch::Client` | `store/ch.rs` | every statement: places for each user (one number), one repeat with `wait`, the query id, limits. A read names its class: live, person, history, job |
| `pg::Pool` | `store/pg.rs` | connections; `tx(waits: bool)` sets `synchronous_commit` |
| `Lock` | `store/lock.rs` | the seven: `collect, census, import, upkeep, prune, backup, schema`; a session lock; the text says who holds it |
| `Writer` | `store/write/` | `subject-1-writer.md`. No other `INSERT` into the record |
| `known` | `store/write/known.rs` | which of these ids are stored |
| `Walker` | `store/arrivals.rs` | new events in order of arrival from a place on; gives the next place. The only reader of `by_arrival` |
| `day::closed` | `store/day.rs` | the last closed day; closes one |
| `counted` | `store/counted.rs` | which rows of a count stand |
| `relay_map` | `store/relay_map.rs` | address to relay; read whole |
| `event::get` | `store/event.rs` | one event by id or address, with its relays |
| `Pieces` | `store/pieces.rs` | long work: a list of pieces in `job`, one mark for each piece done, runs again from the first piece with no mark. Counts, cleaning, backup, export use it |
| `disk` | `store/disk.rs` | free space of the disk of the engine, the three steps; `pause() -> Run or Waits(cause)` (subject 2 fills the causes) |
| `schema` | `store/schema.rs` | makes the tables, checks the fingerprint |
| `users` | `store/users.rs` | users, rights and limits, from one table |

SQL stands beside the function that sends it. A statement over 20 lines is a file in `store/sql/`. Names of tables and columns come from the schema file; no `format!` with a value of a stranger, only parameters.

## Frames: `bigbrotr`, `serve`

| Thing | Place | One line |
|---|---|---|
| `Role::run` | `bigbrotr/role.rs` | start, disk proof, lock, heartbeat each 10 s, clean stop in 30 s, exit code. All roles |
| `tick` | `bigbrotr/tick.rs` | works out the list of facts each 10 s; one function a fact |
| `Cli` | `bigbrotr/cli.rs` | one table of commands; help and page of commands come from it. `ask(plan)` is the one question before an act |
| `text::draw(sheet)` | `bigbrotr/text.rs` | the terminal |
| `page::draw(sheet)` | `serve/page.rs` | the browser: one template, one stylesheet |
| `answer` | `serve/answer.rs` | one HTTP answer from a sheet or a `Fault`, with rights and cache |
| `env` | `bigbrotr/env.rs` | applied copy, `.env`, users file, hash of the keys of each service |
| log line | `bigbrotr/log.rs` | one form; secrets have a type without `Debug` |

## Test kit: `kit`

The form is in subject 0, 3.6 to 3.8.

| Thing | One line |
|---|---|
| `kit::pair()` | a database in both engines, copied from a template |
| `kit::world(script)` | events, relays and times from one script; the script is also the truth |
| `kit::relays(script)` | made relays on `crates/replay` |
| `kit::stops(program, promises)` | a stop after each statement, in the four forms. Writer, removal, backup, restore and import use it |
| `kit::state` | the six filled states. The skeleton makes `fresh` and `normal`, area A the others |
| `kit::pairs(world, record)` | missing and extra pairs (relay, event), and time that is claimed and false |
| `kit::clock` | the clock that the test moves |
| `kit::whole(table)` | no column is 0 or empty in all rows (#2154) |

## Rules for this list

1. Only the owner changes or removes a line. Anybody adds a line when a second user comes.
2. A shared thing changes in one contribution with all its callers.
3. A thing with one caller goes back to its caller.
4. After wave 1 one reader looks for copies, with this list in the hand.
