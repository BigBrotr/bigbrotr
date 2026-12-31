# Theme (f): telling a person

Status, doctor, alerts, metrics, errors, and texts that stand on two surfaces.

Read at `b09c0d1881`, 31 December. I built, ran and measured nothing. Each number has its source beside it. "Estimate" is a reader's or mine. "Not known" means that no source has it. A number after DECISIONS is the line of that file. An item such as 9.23 is a row of `items-9.tsv`.

## The answer in short

1. **The principle is right and came from real faults:** one verdict for every screen, a repair that touches nothing else, and an answer also when ClickHouse is dead (#2735, 13 faults seen by use). None of this may go.
2. **The length comes from judging after the fact.** A role writes many numbers; then other code works out what they mean, and each screen works it out again in words. Proposal: **one list of facts.** Each fact carries its value, its time, its judgement, its reason and its repair. Page, terminal, API, alerts and messages only draw it.
3. **Two proposals of the first round broke when I tested them.** "The collector writes the one word it waits for" would name the wrong cause (section 3, B). "A role is judged by its last sign of life alone" would bring back a false alarm that was already repaired (section 3, C).
4. **31 alert rules can become 12, and later 10.** Not 9: joining all rules of the disk into one would swallow the moment when live stops. "Only 5 of 31 ever fired" is true for three days, so it proves little.
5. **`doctor` looks for lost rows in the wrong place.** Its sample of 512 events would find a loss like the one real case (#1405) with a chance of about 1 in 9, on a day of 10 M events. It should look at the writes beside each hard stop.
6. **Missing for a person:** how much of the disk's work is waste, how far the past is in words that one understands, and one line that tells a visitor how fresh the numbers are.

## 1. Every place that tells a person something

Lines are those of the items: product code, without tests unless it is said. "Reader" is the verdict of the person who read that area. "Mine" is this theme. In "Still true": **yes**; **excluded** = another part prevents it now; **not worth it** = true, but too dear for this product; **never shown** = nobody has seen it happen.

### Is all well?

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 6.29 the status document and its verdict | 2,135 | Screens contradicted each other: `fail NothingLive` beside "Nothing to do" (#2735, rows 1 to 4) | yes | simpler | **join**: the one list of facts (A) |
| 9.19 `status`, one screen | 242 | The one thing that a person types; works with ClickHouse dead (DECISIONS 196) | yes | keep | **leave** |
| 9.20 six more screens, `--watch` | 1,333 | What holds it, when something is wrong | yes for relays, disk, backup | simpler | **simpler**: collect and history become one part, "what holds it" |
| 7.41 terminal text of status | 4,096 | Each screen explains its part | the judgement in the text: no. It belongs into the fact | simpler | **join** (A) |
| 7.17 status page | 813 | The same screen for a browser | it reads the terminal text back and looks for "alerts", "try", "!" (#3068) | simpler | **join** (A) |
| 7.18 four charts over time | 224 | The only place that shows when a fault began, with no other tool | yes | keep | **leave** |
| 6.30 the rule that names the bottleneck | 753 | "Why is it slow?" (#2655); a late live names its own reason (#3041) | yes | simpler | **simpler, but not as proposed** (B) |
| 1.43, 5.43 numbers of collect and census | 2,610 + 857 | The input of the rule and of the screens | about 12 of 32 columns answer a question of a person (2.22) | simpler | **simpler**, after B |
| 2.22 status rows and metrics in the store | 2,624 | The verdict needs PostgreSQL only (DECISIONS 196). The pause and budget of a host are shared through the same row | yes, both. But they are two needs in one row | simpler | **simpler**: split them |
| 4.15 the tick of maintain | 1,336 | Someone must look each 10 s | yes | simpler | **simpler** |
| 4.12 which count failed | 349 | A failed statistic was silent for a day on staging (#2794, #3018) | yes. The chain of causes: not worth it | simpler | **simpler**: table, since when, error, next try |
| 9.26 health of a process | 618 | `up --wait` needs it. A new installation once ended with "census is unhealthy" (#2640, row 60) | yes. A web server written by hand: no reason found | simpler | **simpler** |
| 5.16 one sentence for a relay | 174 | Five screens gave five counts of "up" (#2735, row 13) | yes | keep | **leave** |

### Tell me when I am not looking

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 9.23 19 rules that send a message | 469 | A full disk, a killed engine, a dead role: made or seen (#2735, #2774) | yes | simpler (9) | **join** to 12 (D) |
| 9.24 12 rules that send none | 255 | `LiveLagHigh` sent two messages in 16 minutes, and each ended by itself (DECISIONS 266) | as rules: no. Three of their facts: yes | go | **join** with the facts; the rules go (D) |
| 9.25 how rules are judged | 1,091 | A full disk said "resolved" three times while it was full, and first spoke of something else (#2735, rows 7 and 9) | yes, all three properties | simpler | **simpler** with fewer rules |
| 9.27 messages and heartbeat | 764 | Only the heartbeat tells of a dead host | yes | simpler | **simpler**: send the newest state, with both times |
| 9.28 metrics | 648 | Graphs for who has Prometheus; optional (DECISIONS 39) | yes, for nobody yet | ask | **simpler**: the rules file goes, a short list stays (section 4) |
| 2.23 text and table of alerts | 138 | The state must live through a restart | yes | simpler | **leave** the table |

### Is the record whole?

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 3.21, 9.21 `doctor` | 1,870 + 116 | One command says what is broken. It judges the record, `status` the installation (#2735, design 2) | yes; the border is right | simpler | **simpler** |
| 3.22 count of the whole record | 1,122 | One real find: 2,304 events with no sighting after a crash (#1405) | as a daily count: not worth it. 34 minutes a day, 0 faults in 2 days (#2640, comment 20) | simpler | **join** with `--full`; add E |
| 9.22 `doctor --report` | 587 | An issue form asks for it | never used; there are no outside users | go | **go** (section 4) |
| 2.51, 9.34 committed forms of documents | 160 + 75, and 6,926 generated | A reviewer sees the change (DECISIONS 304) | not before 1.0.0, when others read them | go / simpler | **go** until 1.0.0 |

### Words for faults and for what is missing

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 7.8 words for a missing number | 965 | "A 0 would read as a measurement"; each word names one cause (DECISIONS 47) | yes | simpler (5 words) | **join** in one type; keep the 13 causes, show 5 groups (F) |
| 6.31, 2.49 types of errors | 956 + 1,948 | Each fault has a cause and a repair | yes. 46 kinds in four lists by hand: no | simpler | **join** (G) |
| 9.35 the repair in an error is tested | 410 | `up -d collect` made ClickHouse again; `ps` without `-a` showed nothing (#2735, rows 5 and 6) | yes | keep | **leave**; the test gets smaller with G |
| 7.45 texts of strangers do no harm | 282 | A stranger's text could move the screen or speak for us | yes | keep | **leave** |

### Texts that stand on two surfaces, and long texts

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 7.40 terminal texts of what has a page | 6,522 | Each surface grew by itself | no: at least one contradiction (theme e, section 2) | other way | **join** with the sheet of theme (e), B |
| 7.42 texts of operations | 3,237 | They stand before steps that nothing can undo | the text: yes. A second form for a pipe beside JSON: no | simpler | **simpler** |
| 7.43 long answer of `config check` | 2,481 | What will a change cost? | yes, for memory, disk, traffic, and what is removed | simpler | **simpler** |
| 7.44 drawing in the terminal | 1,250 | 80 columns, thirteen signs (DECISIONS 273) | yes | simpler | **simpler** |
| 7.19 page of the configuration | 284 | What can a stranger open? | the question: yes. `config check` answers it | go | **go**, and `status` gets one line: "open to everybody: yes" |
| 9.40 login | 920 | A removed token must stop working (#2844: within 10 s) | yes | simpler | theme of access; not judged here |
| 3.32 schema as a command | 412 | One reference of the SQL views | yes, but not in the program | other way | **simpler**: a tool at build time |
| 3.45 progress and stop of long commands | 1,641 | A cut command left a statement running for hours | yes | simpler | **leave**; one form of progress |
| 3.46 guide for the operator | 0 | What machine, which disk, what to do when | yes | simpler | **leave** |
| 9.33, 7.49 356 stored screens and their tests | 6,741 of screens, 7,821 of tests | They keep the look. They did not see that five screens contradicted each other (#2735) | in part | simpler / other way | **simpler**: one screen in the normal state and one at its limit; the rest asks for facts |

## 2. Real faults that any new form must still prevent

- "Nothing to do" beside a verdict that is `fail`.
- A 0 that came from no data and read as good: "stored 0 ms after it arrives", with 0 of 5 relays live.
- A repair that restarts something else, or repairs nothing.
- A full disk that is told 4 minutes late, under another name, and "resolved" three times.
- A slow role called dead. Staging: a tick took 46 to 71 s, and status said `RoleDown` of a collect that was storing events (#2714).
- A statistic that fails for a day while the screen is calm.
- A look that harms: `doctor` read 124 M rows a slice while live was waiting (#2663).

## 3. Proposals

### A. One list of facts

**What it is.** A fact is one line:

    name        value        since    judgement   reason               repair
    disk free   245 GB       14:05    act         below the guard      free space: ...
    live delay  1.2 s        14:06    good
    statistics  29 December  03:10    look        one table failed     none, next try 04:10

The judgement has four words: **good, look, act, not known**. The verdict is the worst of them. A fact with no data is "not known", never good.

**How it is used.** The page, the terminal, `/v1/status`, the first line of `doctor`, the alerts and the messages all take this list. No screen makes a sentence of its own from numbers.

**What it replaces.** The judgement inside the texts of `collect.rs`, `history.rs` and `disk.rs` (about 700 lines, 7.41), the page that reads the terminal text back (about 600, 7.17), and part of the status document (about 1,200, 6.29). These are readers' estimates; they overlap. I would promise 2,000.

**What stays.** PostgreSQL alone is enough. And the reader works out the verdict himself with the same function: if maintain wrote it, a dead maintain would leave "ok" on the wall.

**Loss.** Some sentences about rare states.

### B. What holds history: ask each stage, but take the last one

**What it is today.** One rule reads about 25 numbers and names the stage that is full.

**The first-round proposal** (6.30): the collector knows what it waits for, so it writes that word. **This breaks.** When ClickHouse is slow, the writer waits for it, the check waits for the writer, and the sessions wait for the check. Nearly everybody then says "I wait for memory". That was the wrong answer in #2735, row 3. DECISIONS 196 already has the right rule: the full stage *furthest down the path*.

**Proposal.** Each stage measures one number: in how much of the last minute was it full? That is seven or eight shares in place of 25 numbers. The rule stays: take the last stage on the path with a share above one half. If none is full, take the reason that most relays wait for, as today.

**Gain.** About 350 lines and half of 700 test lines (my estimate; the reader said 500). **Loss.** The exact limits of each stage on the screen.

### C. How a role is judged

**What it is today.** Seven states, with rules for a clock that went back, a prune, a young session and a late round.

**The first-round proposal** (6.29): the last sign of life is enough. **This breaks.** On a slow disk each role writes its sign late. All look dead, and the advice is a restart, which makes it worse. This is the fault of #2663 and #2714.

**Proposal.** Keep two signs: the row, and the open session in PostgreSQL that ends with the process. They give four words:

| Row is fresh | Session is open | Word |
|---|---|---|
| yes | yes | works |
| no | yes | slow (and after 10 minutes: hangs) |
| no | no | down |
| says "stopped" | no | stopped by a person |

The clock rules go if PostgreSQL gives every time, for the row and for the look. Then there is one clock. What a role waits for is a word that it writes itself. The rule for the census that lives and ends no round stays: one real reason, one line.

**Gain.** About half of `roles.rs` (353 lines) and its tests (my estimate).

### D. Alerts: 12 rules, each with a repair of its own

**Rule for joining.** Two alerts become one if they have the same cause **and** the same repair. An alert gets a second message when it becomes worse.

| New rule | Takes the place of | Why |
|---|---|---|
| disk | `DiskLow`, `CollectionPaused`, `InsertRejected` | one cause with three depths. "Live has stopped" must send its own message |
| engine | `EngineDown`, `PostgresRestarts`, `ClickHouseRestarts`, `ClickHouseBusy` | one line says which engine and how; the repair follows from it |
| role down | `RoleDown` | |
| live | `NothingLive`, `LiveStopped` | nothing comes in; the reason stands in the value |
| statistics late | `DerivedLag` | |
| backup late | `BackupLate` | |
| backup damaged | `BackupVerifyFailed` | another repair than "late"; both can be true at once |
| record damaged | `RecordPartBroken`, `ScrubFailed` | the same repair: delete nothing |
| clock wrong | `ClockOffset` | every arrival time is wrong |
| search stopped | `TextIndexStopped` | |
| disk does not finish a sync | `DiskSyncLate` | goes when the journals go |
| a prune stands | `PruneStands` | goes when a removal stops live no more (theme g) |

**The 12 silent rules** lose their state, hold time, page and Prometheus rule. Their facts stay:

- **"Look" in the list, so the verdict is yellow:** a statistic failed for more than 2 hours, the search for new relays failed, history waits, live is late. The reader of 9.24 found no case for any of them but one. There is a second: a failed statistic was silent for a day (#3018).
- **On the relays:** a named relay that is down, relays that refuse us, one relay that gives a quarter alone. The last one is the only sign of a relay that floods the archive with junk, so it needs a visible place in the list of relays.
- **Inside other facts:** a slow commit, many parts and a slow chain are the shares of proposal B. A role that is late is the word "slow" of proposal C.
- **Nowhere:** a loop of aliases. The code maps such an address to itself, so nothing breaks (9.24).

**Gain.** About 200 lines of joined rules, 255 of silent rules, and about 450 of how they are judged (readers' estimates).

**Loss.** A separate name for each depth of a fault.

### E. Look where it breaks

**What it is today.** Each day the whole record is counted. Beside that, each `doctor` takes 16 epochs and 32 events of each.

**What is wrong with it.** The one real loss was 2,304 events after a crash. On a day of 10 M events, 512 random events find that with a chance of about 11% (computed: 1 − (1 − 2,304 / 10,000,000)^512). The newest epoch is always looked at, which helps only right after the crash.

**Proposal.**

1. After each start that follows a hard stop, check the epochs around that stop, whole. `role_start` already holds these times. That is a few epochs, not a day.
2. The whole count moves to `doctor --full`. Staging and the tests run it.
3. The table of checked days goes.

**Gain.** About 700 lines (reader's estimate) and 34 minutes of work a day on staging. **Loss.** A fault of our own code that no crash causes is found by staging, not by a user. A user could only report it anyway.

### F. One reason for a missing number

**What it is today.** 13 words. 91 calls in 41 files put them in place, 27 of them by hand (#3068). One page says "not counted yet" for each empty share and asks nobody.

**Proposal.** The value itself says "known" or "not, because". #3068 has decided this. The reader wants five words in place of 13. I tested that against the stranger's task 5: "45 relays: nobody knows" is right only with its two parts, 44 not asked and 1 that cannot be proven. So **keep the 13 causes in the document, and give each one of five groups for the eye**: not yet, not kept here, off, failed, nobody can know. The first word is the group; the sentence below says the cause and, when it is known, the hour.

**Gain.** About 550 lines (reader's estimate).

### G. One error, and repairs that are functions

**What it is today.** 46 kinds in the store, 65 types of problem, four lists by hand.

**Proposal.** One error with four fields: what class, what happened, exit code, repair. The repair is chosen from a short list of functions, for example `start(service)`, `log_of(service)`, `free_space()`.

**Why a list and not a text.** A repair written where the fault happens is exactly how the bad repairs of #2735 came to be. With a list, one test runs each repair once on the real installation. Today a test of 423 lines reads all texts of the source to find them (9.35).

**Gain.** About 900 lines in the store and 450 lines on the surfaces (readers' estimates).

**What must stay apart.** For HTTP the type words: a program acts on them. Few are enough: bad request, no such thing, too much, needs a token, engine away, busy.

## 4. What stays, what goes, and why

**Stays**

- **The verdict from PostgreSQL alone.** ClickHouse is the first thing that dies when the disk or the memory is short. That is just when a person looks.
- **`status` and `doctor` as two commands.** One is read each day in a second. The other may take longer and says if the record is whole.
- **The heartbeat.** Nothing inside a dead machine can say that it is dead.
- **"A value that was not read changes nothing", "one fault, one message", "the state lives through a restart".** Each came from a fault that was seen.
- **Four charts over time.** They answer "since when?" at three in the morning, with no other tool.
- **`/metrics`.** A counter costs a line. What costs is the promise: a row in the text, a test for each. Keep what has no other place, and the two that say it all: the verdict and what fires. I recommend about 15, as the reader does. Whether the optional Prometheus profile stays is the owner's choice; my advice is to drop it until somebody asks. Three metrics are named in `flow.md` as "not built yet": take these rows out.
- **The question of what a stranger can open.** Not as a page, but in `config check` and as one line of `status`.

**Goes**

- **`doctor --report`.** It searches for secrets that it knows and replaces them. A secret that it does not know goes into a public issue, and the text says that it is safe. If a report is wanted at 1.0.0, it takes only fields from a list of safe ones.
- **The page of the configuration, the committed forms of documents until 1.0.0, about 300 of the 356 stored screens.**

**Is missing**

| What | Why | Where the number is |
|---|---|---|
| Bytes written for each byte kept, and the waste apart | 500 GB in 10 hours were written only to be deleted, and no screen said it (#3063, comment 14) | the engine's own counters |
| How far the past is, in plain words: "82% of the months, half of the relays done" | A date once said 266 years (#2655; 1.43) | the sessions |
| One line for a visitor: "numbers complete to 29 December; this site has collected since ..." | The stranger did not find it on the first page (#2749, comment 32) | the day of the statistics |
| "What changed since yesterday" | An operator who looks once a day wants the difference | `status_hour` |

## 5. What I tried to break, and what broke

| Attack | Result |
|---|---|
| **B as first proposed:** the disk is slow, and each part writes what it waits for | **broke:** nearly all name memory, and none names the disk. Repair: a share for each stage, and the last one counts |
| B in my form: a stage that is full for 20 s of each minute | holds as "not full". A short burst is no cause. The limit of one half is a start value |
| **C as first proposed:** PostgreSQL takes 40 s for a commit | **broke:** every role looks dead. Repair: the session as second sign |
| C: the machine loses power, comes back, and PostgreSQL still has old rows | holds: no session, an old row, so "down" until the role starts |
| C: the clock of the host jumps back by an hour | holds if PostgreSQL gives all times. An age below zero reads as zero for that hour. The clock alert says so |
| **D: one alert for the disk** | **broke:** "disk low" was sent on Monday. On Friday live stops, and nobody hears it, because the alert is already open. Repair: a second message when it gets worse |
| **D: one alert for the backup** | **broke:** late and damaged at the same time have two repairs. They stay two |
| D: one fault hides another (engine down, and the clock is wrong) | holds: only what the first fault explains is held back |
| **D: the silent rules lose their hold time** | **broke:** live is 6 s late for one tick, and the verdict turns yellow and back each 10 s. Repair: such a fact is the value of the last 5 minutes |
| D: "5 of 31 fired, so the others are useless" | **does not hold:** the count is of three days, on one well-kept machine. I used the repair, not the count, to decide |
| **E: the sample finds what matters** | **broke** (11%, see above) |
| E: a kill in the middle of a write, then a start | holds: the start repairs from its journal, and the check then looks. If another theme removes the journal, this check is what shows whether the new form is right |
| E: collect dies each minute for an hour | the checks would add up. Repair: one check when it has run for 10 minutes |
| F: five words only | **broke** for "not asked" against "cannot be proven" |
| G: the fault is in PostgreSQL itself | holds: the repair is chosen without a read |
| G: a stranger puts text into a relay's answer that looks like a repair | holds only if a stranger's text is a type of its own (7.45). So 7.45 stays |
| A: maintain is dead | holds: the reader works out the verdict and sees the old row of maintain |
| A: PostgreSQL is dead | as today: one sentence and the command to start it. The heartbeat stops |
| A: a public site, and a visitor opens `/status` | holds: only the operator may. The visitor has his one line |
| Messages: the target is away for 2 hours, a fault begins and ends | with "newest state only" the person hears nothing. Repair: the end is sent with both times |
| The smallest machine | holds: fewer rows and fewer states. The 10 s tick stays |
| 10 billion events, 20,000 relays | the row for each relay is the only part that grows: up to 1,767 rows each 10 s today (9.19). A row once a minute, and at once when the state changes, is enough. Not measured |

## 6. Order that I recommend

1. A, C and F first. They decide the form of all screens. Do it for one screen on both surfaces, then stop and judge.
2. D after A, because then a rule is a fact that sends.
3. B when collect is written new, because each stage must count its own share.
4. E with the new writer. It is the proof of the new writer.
5. What goes alone, with no new design: 9.22, 7.19, the loop of aliases, the Prometheus rules file, the committed forms until 1.0.0.

**Known by nobody yet:** which 5 rules fired and what a person did then; how often each status row is written (questions 2 and 3 of `ask-9.md`); whether a full check of the epochs around a stop is quick on a small machine.
