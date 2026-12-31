# Subject 3: collecting whole

The connections (`subject-3-connections.md`) are the first part of this subject. This page replaces the simple live and pages of the first path (subject 1).

## What a person has when it is done

As many relays as the machine carries are read live, the most useful first, and what they send is readable in seconds. The past comes in from now backwards. For each relay the program says which time it has read, and never says so for a time that it did not read. After a dropped socket, a sleep or a stop of the database the missing time is asked again alone. A relay that hides or loses events is found and named.

## Promises

1. (promise) No time is claimed that was not read: not after a kill, a sleep, a pause, a closed socket, or an answer that was cut.
2. (promise) No false event enters: form, id and signature of each are checked.
3. (promise) A gap of live is asked again without a command, first of all.
4. (promise) History never makes live wait, and one relay never makes the others wait.
5. (promise) What a page or a comparison brought and claimed is kept, whatever ends the session.
6. (promise) An id that a relay listed and did not serve is never counted as held by it.
7. (promise) A relay that did not show what it holds is marked, and from then on its silence proves nothing. This can take a day.
8. (promise) "Not there" is never said of private kinds.
9. (feature) The most live relays that fit, in the order of what they bring.
10. (feature) One monthly number for traffic that live and history respect.
11. (feature) An audit says what a relay lost, with the day of its proof.
12. (feature) Login to relays with the key of the installation, off by default.

## The form

### Who does what

One task for each relay. It owns all that is known of the relay. Its live part and its history part run inside it, so no message passes between them. All tasks give their rows to one writer (subject 1) through one call, `put(rows)`. One small task, `places`, says once a day which relays are live and gives the 100 history places.

| Type | Holds |
|---|---|
| `Facts` | class, page size, last piece that worked, takes open filters, login wanted, leaves events out, marks, `next_try`. One function `learn(answer)` changes it |
| `Ledger` | the stretches of time already read, each with its list of kinds; the named holes |
| `Live` | `Away{gap}`, `Unproven{gap, sub}` or `Reads{session, gap}` |
| `Order` | purpose, window, kinds: what a session is for |
| `Session` | one record from its order to its row; `end(self, why) -> row` |

**Order of the rows.** The writer puts events first, who had them second, claims third, with a sync between them. A session row is a claim. A history session gives its row again with each batch that holds pages of it: same id, larger window; the engine keeps the last one. For live, each batch says one time, `live_to`: every live message read before it is in this batch or an earlier one. A start closes each open live session at the last `live_to` and asks the gap from 180 s before.

**Needed from subject 1:** `put(rows)` in the lanes live and history; `live_to`; "is this id there?" for a list of ids (T10); the rule of removals at the door; `sessions` with these columns in place of the text `filter`: `purpose`, `asked_from`, `asked_to`, `kinds` (a name in `kind_lists`), `access`, `t_from`, `t_to`, `short` (list of from, to, why: `second`, `cut`, `unclaimed`), `listed_not_served`, `rejected`, `number`. A start reads the ledger from the table of read time that the engine fills at insert (2.37), holes included, relays with a live place first.

### Which relays are live

- First what the person named. Then by order: the relay with the most new events that no relay above it gave. The function is `greedy` of `gates/seeds`; it moves into `core` and also writes the seed list. Its input is a sample of at most 500,000 ids of the last 7 closed days with the relays of each, read once a day after the day closes.
- Until the first such day the order is the seed list.
- Take from the top until the places are full. With more relays than places the groups take turns (`core::group`).
- A relay that goes down frees its place; it comes back at the next daily choice, or into a free place.
- `transfer_per_month`: history runs while `used + mean of live × hours left` is under the number. When live alone is over it, places are taken from the end of the order until it fits.

### Live

One subscription with `limit: 0` that names the kinds: all known kinds, at most 2,000; when refused the public ones; then no filter. The filter that worked is kept until the next probe. A relay that answers `limit: 0` with its stored events is known by `Facts`, and gets `since` = now in its place.

`Unproven` becomes `Reads` at the end-of-stored of this subscription, and only for a relay that is known to answer questions without ids. A session begins at that second; the time before it belongs to the gap.

**When live stops being true.** Each second the task compares the two clocks of the machine. Any of these ends the session at the last moment that was good: the socket closed; two pings of 60 s with no answer; a stretch over 10 s in which we did not read; the clocks apart by more than 5 s (a sleep); a `CLOSED`; more than 500 events a second beyond a store of 5,000. One function, one answer: `Away{gap}`. An event waits for its place in the room before its time is stamped as read.

**The gap.** The new live socket asks it itself, at once: pages from now + 900 s down to the gap less 180 s, by the rules of pages below, at most 5 pages. What is left is an ordinary window, first in the queue. This costs no connection and no history place (47,415 gaps in 40 hours were measured).

**A long stall.** After 10 s without reading, `CLOSE` goes to every relay; the sockets stay open. When reading goes on, all subscribe, and 20 relays at a time ask their gap.

**A row in `checks`** at each opened and each lost live socket, and no other.

### History

**The queue of one relay**, first to last:
1. what a person asked (`relay check`);
2. the newest time not read: the rest of a gap; for a relay with no live place its newest time, each hour by comparison and once a day by pages;
3. while live reads it: the last 48 hours by comparison, once a day (T5);
4. the questions of the day: the test, the deletions;
5. the past, from now down to `since`;
6. kinds 0, 3, 10002 and 62 from before `since`;
7. windows that failed, when their wait is over;
8. audits.

One request at a time. One pure function works the queue out from ledger, facts and clock: `next(...) -> Order`. Nothing of it is stored. Each task says how much it has read and how long the rest takes at its pace; `status` says when nearly all relays are done, and counts the slow ones apart.

**Places.** 100. A relay keeps its socket while it has work and closes it after. When others wait, its turn ends at the first stored page after 15 minutes. Groups take turns. One address of a server walks its past, the others wait.

**Pages.** `net::proof` and `net::walk` say what an answer proves and what comes next. They are moved whole. Each stored page claims the time above its oldest event. A second with more events than one page is named (`second`) after that one page, and the walk goes on below it. An empty answer proves something only at a relay that is known to answer such questions. A question whose answer broke off is never sent again unchanged: less time, half the events. The page grows from 500 to what comes, at most 5,000 and a sixteenth of the room of history.

**Comparison (NIP-77).** One straight function for one piece:
1. Read our ids of the piece, page by page. Over 250,000: halve the piece.
2. Compare, at most 100 rounds. Over 250,000 ids that we lack: stop and halve. So a set of any size needs the same memory.
3. Ids that both have are "announced". So are ids that we lack here and hold from another relay. The others are asked by id, at most 500 in a question and never over the limit that the relay states.
4. An id that is not served: no "seen", it is counted in `listed_not_served`, and nobody asks again. A served event that we do not keep, or that fails its check, does not count as unserved.
5. One page below the oldest id of the set. An event there that the set did not name shows that the set was cut: the piece claims nothing and is read by pages.
6. The piece is claimed.

Our list holds all copies seen on the relay, less those whose last row says `gone`, less those below its horizon, also a horizon of one kind. Else an event that came back would stay "absent" for ever.

A refused piece is halved, a good one makes the next one twice as large; the size is kept in `relay_status.piece_s`. An hour that is refused is read by pages. After three refusals in a row that is so until the next probe: some relays count our live subscription in the cost.

**Pause.** Subject 2 gives one value: `Run` or `Waits(cause)` (parts, disk). The answer on its way is still taken and stored, and no new question goes out. The session goes on after it. `waits` and `turn over` are two words.

**A relay that fails** waits `wait(since, now)` of the connections part; the failed window goes last. A window that covered something ends the run.

### What a relay can do

Once a week four questions on the history socket: `limit: 0`; a comparison of the last hour with an empty list; the newest event older than one hour; when there was none, an id we know. The answers give `nip77`, `paged` or `live`. A failed session orders a new probe; nothing else changes the class. A step that was lost (socket closed, silence) proves nothing and is asked again an hour later.

### The daily test

One read a day for all relays gives a sample of 20,000 ids: half of the last 7 closed days, half of one month by lot, each held by three relays or more, none private, deleted, expired or replaced. Each relay is asked for 20 of them that lie in time and kinds it claims and that we never saw there.

- None served: `test_good_at` moves. Nothing else is written.
- One served: its hour is asked again as a list. In the list now: it came late, all is well. Still missing: the relay hides. A row in `relay_mark(relay, from, to, why)` begins at the last good test. While it is open, no reader takes the silence of this relay as proof.
- It closes after 7 good tests in a row. A relay that hides 5 % is found within a week in 99.9 % of cases (theme-b.md), one that hides 1 % in weeks.

**Deletions.** In the same turn: up to 20 events that deletion requests of this relay named, one to seven days ago. Asked by id; the answers go to `samples`. Subject 5 counts them.

**Audit.** A comparison as above for a piece already read. Months under 30 days each week, older ones each month. Ids that we have and the set does not, without replaced and deleted ones (a relay may serve those and not list them, #2628): 500 of them are asked by id. None served: all are written as `gone`; when everything below one time is missing, one horizon in place of them. One served: nothing is written as gone, and its hour is asked again as in the test.

### Checks of each event

A semaphore with one permit for each core, live first, before `spawn_blocking`. A bad event is dropped and counted. Over 1 % of a page and at least 20: the page claims nothing. Over half of 1,000 events: the session ends as a failure.

### Login

Off by default. With `auth = "on"` the challenge is answered only when a question was refused for it, once for each socket, with the identity key, and never while our clock is off by more than 60 s.

### Refused forms

- A check by ids before each claim: 249 GB in 40 hours claimed nothing.
- `COUNT` to size a piece: one of three of its requests.
- A mechanism of its own for gaps or newest hours: the same window asked again.
- A mark after one served id: a late event would mark an honest relay.

## Moved and written again

- **Moved as they are, read again:** `net/{proof,walk,neg,msg,auth,refused,probe,live,stream}.rs`, `core/{event,verify,kinds,policy,sign,session}.rs`, `gates/seeds/src/greedy.rs`, `crates/replay` whole with `hostile.rs`. In `walk.rs` only the end is changed: each page claims. In `probe.rs` only the import from `actor`.
- **Written again:** `net/actor*` (about 11,000 lines), `net/verify.rs` (a semaphore), and in `collect/`: `history.rs`, `admit.rs`, `rows.rs`, `mod.rs`, `flow.rs`, `scheduler/*`, `removals.rs` (audit), `spot.rs`, `evidence.rs`, `relays.rs`.
- **Left:** all other files of `collect/`, `bigbrotr/relay/sync.rs`, `net/{publish,read_back}.rs`.

## Trial T5: what does live miss?

The author, beside the writing, by reads on staging that the lead allows. How often the last 48 hours are compared is one constant in `next()`.
1. Take 7 closed days, and the relays that were read live at least 23 h of each (`sessions`).
2. Take the copies that came first by comparison (`sightings.src`). Count them by kind, by age at arrival (under 1 h, to 48 h, older), and by place: in a live session, in a gap, or a kind outside the live filter.
3. Once a day is enough when at most 1 % of all first copies are young, inside a live session and of an asked kind. When they sit at a few relays, only those are compared each hour.
4. Fallback: each hour, as today.

## Items

- Task, places, traffic: 1.1, 1.2, 1.3, 1.35, 1.22, 1.43
- Live: 1.4, 1.5, 1.6, 1.31, 1.42, N.17
- Pages and claims: 1.8, 1.9, 1.10, 1.17
- Comparison: 1.11, 1.12, 1.13, 1.14, 1.19
- Queue and waits: 1.7, 1.20, 1.21, 1.23, 1.24, 1.25, 1.32
- Test, deletions, audit: 1.15, 1.16, 1.26
- Checks and login: 1.18, 9.41, 1.40
- Removals beside collect: 1.30
- Traffic of a month, rows of checks and deletions: 2.19, 2.28
- Gone, nothing to build: 1.27, 1.28, 1.29

## Faults that must stay impossible

These of `faults-W2.tsv` decided the form: #3104, #1315 and #1409 time claimed and not read; #1310 claims in the wrong order; #1405 a stored event with no relay after a kill; #2507 one relay stops live for all; #2513 a failed window asked without a wait; #2628 an old version taken as a lie; #2635 a kind that we drop counted as not served; #2639 a cut session that keeps nothing; #2556 and #2253 a month that does not fit in memory; #1555 and #1582 an answer to an old question taken for the new one (each question has its own subscription name); #1784, #1792 and #1706 kinds that we skip; #3023 a cut set taken as whole.

## Order of work

The connections part is the first contribution, this the second and last. It is written beside subjects 1, 2 and 4 against the forms above, and waits for no trial. Inside it: `next()`, `Ledger` and `Live` as pure code; the task on the replay; test, deletions, audit.

Tests, written with it:
- Place 1: `next`, `Live`, `Ledger`, marks; the nine cases of false live time (#3121). Random relays against a model: nothing is claimed that the relay held and the record lacks.
- Place 4, on the replay, the strfry program and at night a second relay program: 40 normal relays beside each hostile mode of #592; a stop in its four forms during live, pages and comparison; a list of 3 M ids, then 6 M with the same peak of memory; a relay that closes every question for 500 events.

One reader, once, for the whole, who writes the cases of "what is claimed when" before reading the code.

## Done when

Once, when all is there:
- On the same replay (40 normal relays, all hostile modes, a kill) the new record has every pair (relay, event) of the served log and no other, and claims at least the time that the old one claims. Each difference has its line.
- At most the requests and bytes of the old one there.
- T15 and T5 have their numbers.
- A reader names the need of each mechanism.
