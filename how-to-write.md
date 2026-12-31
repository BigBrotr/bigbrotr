# How the new code is written

For everybody who writes a part of BigBrotr: code, SQL, tests, texts. State of the examples: `dev` at b09c0d1881.
Each point decides a real case. If none decides yours, ask the lead, in one line. What `parts.tsv` proposes is a proposal: the code is read again first.

## 1. First the need, then the mechanism
Before a line, say which kind of need it is. Each kind has its own proof:
- **a promise** (nothing false is said, what is private stays private, what was removed stays away, a backup comes back): it needs no frequency. Ask only for its cheapest form;
- **a fault**: how often, and what it costs when it comes. A restore once in years is worth much;
- **a feature**: one sentence that a stranger says after using it. We have no users to count, so "nobody uses it" proves nothing.

Before a feature is left out, ask: **what other tool gives a person this answer?** If there is none, it is not dropped. It gets a cheaper form, or it comes later.

No answer, no code.
- **Good:** presence of one event (`docs/spec/data.md`, transitions). It is long, but each of its four words came from a fault that was seen.
- **Bad:** `prune --marked` (`crates/store/src/ops/prune/marked.rs`). 422 lines to store deleted events poorer. Nobody asked, and they are few.
- **So:** leave out what has no answer. Do not leave out something only because it is long, nor keep it only because it is there.

## 2. A protection is worth what it saves
Write what it costs (code, disk, delay, tests) beside what is lost without it, in numbers. Look first what else already covers the case.
- **Good:** synced merges. Without them 7 of 22 power cuts lost rows, with them none.
- **Bad:** `live_journal` (`crates/store/src/pg/rows/open_epoch.rs:244`). It writes every row of live a second time. It saves about 6 events a stop, and the relays still have most of them. It also lets live go on before the disk is sure (live waited 16 to 36 s, #2936): the new form must keep that.
- **So:** what can be had again needs no second copy. What happens once (the time of arrival, a removed relay version) may.

## 3. A row that speaks for another goes after it
An event speaks for nothing. A sighting says "this event is stored". A session says "all of this time was read". So: events, disk sync, sightings, disk sync, claims.
- **Good:** history makes two syncs today (for live it is trial T1). 0 of 38 power cuts lost anything.
- **Bad:** all together with one sync. It lost rows in 4 of 38.
- **So:** a crash then leaves only something that is asked again. Never a claim with nothing behind it.

## 4. Make the fault impossible, do not guard it
When a second guard is needed for the first one, the form is wrong. Look for the one door through which every row goes, and put the rule there.
- **Good:** in most tables two equal rows merge into one. So "written twice" is no fault there. Three tables of the census do not merge today; in the new form they do.
- **Bad:** a removal. It has a pause (`crates/store/src/ops/prune.rs:1668`), a sign of life while waiting (`:1679`), a fence, a lock for copies and a last delete, because collect does not know what is being removed.
- **So:** a rule that each writer reads when it takes its number. Deleting is then only cleaning. (Trial T2: until it holds, ask the lead.)

## 5. Work that can be done twice needs no memory
Cut long work into pieces of some seconds to minutes. Each piece can run again with the same result. One mark for each piece that is done.
- **Good:** the rebuild of a statistic, month by month.
- **Bad:** an unfinished comparison that is kept in memory for the next turn: 22,909 of 23,444 such sessions covered nothing.
- **So:** three forms are enough: a list of pieces, an open number, a decision with a copy to send. A count that is written twice is false, so its rows carry the name of their run. Do not press all into one form: that was tried and broke.

## 6. Give the databases what they are good at
ClickHouse wants large and seldom, and likes equal rows. PostgreSQL holds few rows that change. Neither is a queue, and the disk is not memory.
- **Good:** one `syncfs` for all inserts (`crates/store/src/disk_sync.rs`) in place of about 100 waits.
- **Bad:** asking the engine for its price before each read (`crates/query/src/walk/estimate.rs:128`): 277 to 332 ms for one question on `events` (2 to 8 ms on the small indexes).
- **So:** count the bytes written for each byte kept. What is written to be deleted needs a reason with a number. First look whether the engine does it by itself, in the source of our version.

## 7. A limit stands where the thing is used up
Give each scarce thing one limit, held by the one who hands it out. Live, a person who waits, history, jobs: in this order one gives way to the other.
- **Good:** live and history have separate memory. Both faults on record (54 GB; 0.8 GB for one session) came from a missing bound.
- **Bad:** 464 KiB set aside for each connection (`crates/net/src/limit.rs:53` is 128 of them), by an estimate. At 3 GB it lets 107 of 1,812 relays be live.
- **So:** a pool in our program does not bound the kernel. Reserve what is really used, measured in the worst moment, and give more to the few that need it.

## 8. Say it once
One rule, one sentence, one question stands in one place. The page, the terminal, the API and SQL draw from it.
- **Good:** `crates/core/src/doc/stats/meaning.rs:210` lists for each question its sentence, parameters and view.
- **Bad:** for one event the page says "on 3 of 4 write relays" (`crates/serve/templates/event.html:10`, served) and the terminal can say 4 (`crates/bigbrotr/src/render/event.rs:117`, served and announced).
- **So:** join two things when they have the same reason to change. Leave them apart when only their lines look alike. If three users of one description need a field of their own, stop: it becomes a language.

## 9. Never say more than was seen
Unknown is not zero. A value carries its time and, when it is missing, its reason. A statement about a relay needs a proof with a date.
- **Good:** "announced" beside "seen": a list of ids alone proves no copy.
- **Bad:** "new authors" from `author_cohort`. In October 97 % of the keys signed a relay list, nearly all of them a profile too; 0.6 % wrote a note.
- **So:** before a number is shown, take the ten largest rows and look what they really are.

## 10. A person reads one fact once
A fact has value, time, judgement (good, look, act, not known), reason and repair. An alert exists only when a person can do something.
- **Good:** `status` answers from PostgreSQL alone, also when ClickHouse is dead.
- **Bad:** the status page reads the text of the terminal back and looks for words such as "alerts" and "try".
- **So:** no screen makes a judgement of its own. Little text: what a person does not need now is one step away.

## 11. A test asks from outside for something we promise
It stands at the cheapest place where the thing can go wrong, and it is red when the promise is broken. Each real fault keeps one test. Questions share a filled database; what writes has its own, with many cases in it.
- **Good:** the independent witness, which has no code of ours. It found live covered at 69 % and at 16 %, which no test saw.
- **Bad:** 356 stored screens. They did not see that five screens gave five different counts.
- **So:** do not test how it is done. A test that must be written again when the form changes and the promise does not, is a wrong test. No wait for a time: wait for the event.

## 12. Measure before a dear form, and know when to stop
A new or dear form is tried small, on real data, against the simplest one. Write before the trial what result ends it.
- **Good:** the two syncs of history: 38 power cuts with each form, 4 with a loss against 0, then the choice.
- **Bad:** a brake with 49 of 52 stops for "a batch was slow", with at most 19 parts where 150 is calm.
- **So:** a part is done when its promises are shown from outside, its list of real faults is covered, and a reader who does not know it can name the need of each mechanism. Not when nobody finds a word to change.

## Text and comments
A comment says why, never what. The specification holds promises, forms of data and reasons, and not the way of the code. A sentence that a program can print from the code is not written by hand. Simple Technical English.
