# Theme (d): limits and sharing

Read at `b09c0d1881`, 31 December. I built and ran nothing. Each number says where it is from: **measured**, **computed** (by me, with the rules of `config/derived.rs`), or **estimate**.

## The owner's question: how many relays can be live at each size of memory?

The network has 1,812 relays that can be live (config.md). The number of live places, computed:

| `memory` | Today, 464 KiB a connection | Proposed, 160 KiB | Proposed, and 180 MB taken back from the small services |
|---:|---:|---:|---:|
| 3 GB | **107** | 349 | 1,448 |
| 4 GB | 759 | **2,241** (all) | 3,340 |
| 5 GB | 1,412 | 4,133 | 5,232 |
| 6 GB | 2,064 (all) | 6,025 | 7,124 |
| 7 GB | 2,717 | 7,917 | 9,016 |
| 8 GB | 3,369 | 9,809 | 10,908 |
| 16 GB | 8,589 | 24,946 | 26,045 |
| **All 1,812 live from** | **5.6 GB** | **3.8 GB** | **3.2 GB** |

These are places that the memory of collect allows. They do not prove that ClickHouse keeps up at 3 or 4 GB with the live of the whole network. **That is not known**, and one test decides it (below).

### What the 464 KiB are, and what is really used

| Part | Reserved | Real use | Verdict |
|---|---:|---|---|
| Kernel receive buffer: 128 KiB, which the kernel counts double | 256 KiB | measured, 600 samples from about 12 s after a restart of collect: at most 8.7 MB **for all** 3,146 connections; half of the samples under 0.26 MB | true only when nobody reads. Make it smaller |
| First part of a message | 128 KiB | 99% of events are under 8.7 KB (#2640, measured) | not needed: larger messages can borrow from the shared pool of 64 MiB, which exists. Set `RESERVE` in `limit.rs` from 128 to 16 KiB |
| Read buffer and the rest | 80 KiB | 37 to 50 KiB with TLS (measured on 1,000 connections) | about right |

- The whole process grew by 91 KiB for each new connection between 300 and 2,000 connections (measured, my fit over the same samples). This includes the map and the pools, so it is an upper bound. It also shows that **64 KiB, the proposal of item 9.13, is too small**. I take 96 KiB for our own memory.
- In #2640 the reserve was compared with a calm moment. The restart is a harder test and gives the same answer.

**One correction to `lead-answers.md`.** The 6.2 MB in one connection cannot be a relay: a relay's buffer ends at 256 KiB. It is most likely a connection to ClickHouse or PostgreSQL (`ss` counts those too; estimate). So a shared pool is not needed for it. But relay buffers did fill to their end: the largest was 265,472 bytes, which is a full buffer, and at one second 7 connections were over 256 KiB.

### A small machine with a slow disk, where nobody reads for a while

This is the case that the samples do not show. What happens today, step by step:

1. ClickHouse stalls. collect goes on reading until its pool for live is full. At 3 GB that pool is about 25 MB: about 12 s at the 2.1 MB/s of staging (computed).
2. collect stops reading. Now the **kernel** fills the buffer of each connection. It asks nobody.
3. After 10 s without reading, each live session ends in the record. But the subscription stays open ("on collect's side it closes nothing", collect.md), so the relays go on sending.
4. At the mean speed of a relay, a buffer of 128 KiB is full after about 110 s (computed). With all 1,812 full: **475 MB**.

What each kind of bound does then:

| Bound | In the stall | What it costs |
|---|---|---|
| **For each connection: a smaller receive buffer** | Holds always, also when our process is frozen, because the kernel keeps it. All 1,812 full: 475 MB at 128 KiB, 238 at 64, **119 at 32**, 59 at 16 (computed) | A buffer also limits speed. At 32 KiB and 150 ms of distance: about 218 KB/s for one relay. The mean live relay sends 1.2 KB/s; all of live together was 2.1 MB/s. The fastest single relay: **not known** |
| **A shared pool in our program** | Does **not** bound the kernel. When it is full we stop reading, and that is exactly what fills the kernel. It is still needed for our own memory and for large messages | nothing new: it exists |
| **Close the subscriptions when a stall passes 10 s** | Bounds the sum: about 10 s of traffic, some 20 to 40 MB for all. The session has ended by then anyway, so nothing more is lost in the record | Needs our process to be alive. Afterwards all relays subscribe again |

**So the bound for each connection is the one to trust, and a shared pool alone is wrong.** Proposal: live connections get a receive buffer of 32 KiB (64 in the kernel's count), history connections keep 128. With our own 96 KiB that is 160 KiB, and it is a full reserve: the case "all buffers full" is paid for. No guess and no new mechanism are in it. Closing the subscriptions in a long stall is a good second step, because it also stops traffic that nobody reads. It is not needed for the count.

What a relay does when we do not read: nostr-rs-relay drops events after 16,384 waiting, strfry closes after 32 MiB (from their code, in collect.md). A buffer smaller by 96 KiB is about 40 events of 2,500 bytes, so it changes nothing there.

### What else stands in the way, in order

1. **The reserve** (above). It decides everything under 5.6 GB.
2. **Memory kept for services that do not use it.** serve, census and maintain have 0.47 GB together and used under 0.07 GB (measured on staging). About 180 MB could move. Care: serve grew by 135 MB in the hardest test of its floor set (measured), so serve must keep about 200 MB or give up something. This step alone lifts 3 GB from 349 to 1,448 places.
3. **0.77 GB that collect takes before the first connection:** 0.5 GB of work, 0.2 GB of pools, 64 MiB for messages. These are start values. The samples support the 0.5 GB on a *large* record (355 MB at 117 connections). For a small one: not known.
4. **The split 69 to 31** of what is left. It stops nobody once 1 and 2 are done.
5. **Not memory:** 81 relays were waiting after a failure and 63 refused (30 December, measured). No memory changes that.
6. **32 live connections for one address** (collect.md:71; addresses shared by a CDN are exempt). Right as it is: it protects us from being blocked.
7. **A home router.** One line broke at 320 connections. With the learned pace all 1,000 relays were live after 14 minutes; at a fixed pace 593 of 1,000, the others never (measured, collect.md). So on a home line the router can be the limit and not the memory.
8. **Traffic.** 2.1 MB/s is about 5.4 TB a month (computed from 6.3 h; deploy.md estimates 2.2 TB). For a capped line this is the true limit.

With 100 well-chosen places one gets 97.4% of the events, with 200 it is 99.4% (simulation of the lead, #2640). So 3 GB is less bad today than "107 of 1,812" sounds. What is missing is the answer "which relay has it" for all the others.

### The one test that is needed

3 GB and 4 GB, 1,812 relays of the replay program at real speed, 160 KiB. Stop ClickHouse for 10 minutes, then start it. Look at: highest memory of collect, kills, how long until all relays are live again, and whether ClickHouse keeps up before and after. Before that, one read on staging: the bytes per second of the fastest live relay.

## Every place that limits or shares

"Reader" is the verdict of the area. A number after DECISIONS is the line in that file.

| Items | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 9.13 live places by memory | 367 | An error here is a kill, not a slowdown (flow.md:159) | the reason yes, the number no | other way | **change the number**: 160 KiB, not 64 |
| 9.4 division of memory | 593 | A percentage gave PostgreSQL 110 MB; it was killed 26 times in 8 minutes (#2774) | true: a need, not a percentage | simpler | **simpler**: fixed limits for small services |
| 1.41, 9.42 byte permits, pools | 1,781 + 326 | A collector with an open queue took 54 GB; staging was killed by one session of 2.67 M ids (0.8 GB) | true | simpler, keep | **leave the rule**, shorten the code |
| 2.1 two lanes | 487 | Live never waits for history | true | simpler | **leave** the lanes |
| 1.2 which relays are live | 653 | More relays than places | rare from 4 GB on with the new number | simpler | **simpler**: a fixed good order |
| 1.6 pauses of live | 388 | A relay drops events when we do not read | true | simpler | simpler; add the close in a long stall |
| 1.32, 2.17 credit and governor | 526 + 1,062 | Too many parts stop all inserts. 49 of 52 halvings came from a slow batch with at most 19 parts, where 150 is calm (measured) | the danger yes, the fine steps never shown | simpler | **simpler**: run or wait |
| 2.13 cold months | 661 | Many months in one insert make many small parts | true | other way | theme (a) |
| 2.18 jobs wait for live | 137 | Live was late beside a job | measured the other way: the job took 2.7 times longer and live was late longer in all (1,730 s against 690 s). The form of 15 s was never measured | go | **go** |
| 2.21 limits of readers and jobs | 1,136 | Two heavy reads cut the writer from 300,000 to about 200,000 rows a second (measured) | true | simpler | **leave** the limits in ClickHouse; simplify the count in the process |
| 2.20 disk guards | 845 | A full disk stops ClickHouse and cannot be freed (#3094) | true | simpler | **leave** three steps; fewer lines |
| 4.4 cut a piece in two | 789 | A table failed for a day, 15 tries over 4.19 GiB | true. 514 of 953 statements were refused in one table on 30 December | simpler | **join**: one cut for all |
| 4.5 pieces of 15 s | 173 | Live should not wait for a job | excluded by the workload limits | go | **go** |
| 4.7, 4.17 locks and waits of jobs | 202 + 190 | One heavy job at a time | true | simpler | simpler |
| 6.3, 6.4 price and slices of a read | 891 + 568 | A read must not take all | true, done twice: the engine has a limit on rows | other way | theme (e) |
| 6.5, 6.33, 6.34, 6.35 budgets and turns of visitors | 504 + 453 + 258 + 495 | One visitor must not block the others | true for turns; the quota for each minute was never shown | simpler, go | **join** in one type |
| 6.12, 6.13 waiting numbers, kept answers | 297 + 359 | Fewer reads | not measured | go, other way | theme (e) |
| 7.9 100 KB for a page | 205 | Small pages | true; one test holds it | simpler | simpler |
| 1.33, 5.39 connections in an hour, shared | 1,488 + 638 | Two roles together must not pass 12 for a relay, 60 for a host | true | the readers disagree | **fixed parts for each role** (below) |
| 1.34, 1.36, 9.43, 1.21, 5.42 pace, refusals, rests | 393 + 523 + 1,141 + 278 + 202 | Relays block us | true | simpler | **join** in one ladder |
| 1.37, 5.40 learned pace of the line | 334 + 201 | 593 against 1,000 live relays (above) | true; one such line is known | ask | **leave**: it serves the first aim |
| 1.35 places for history | 406 | History must not take all | simulation: 100 places end history as soon as 400 (26.4 and 26.0 days) | simpler | **100 places**, frees 300 connections |
| 1.3, 2.19, 9.8 monthly traffic | 293 + 309 + 257 | A capped line (DECISIONS 15) | true for some; staging never used it | ask | **ask**; my advice: keep one simple form |
| 1.7, 5.7 class probe, Tor | 1,076 + 208 | What can this relay do | true | simpler | other areas |
| 5.20, 5.23 queue and documents of the census | 445 + 207 | Strangers send addresses and large documents | first true; second: largest round 225 KB against a bound of 8 MiB | simpler, go | as the readers say, but keep a limit on each document |
| 9.2, 9.9, 9.10 keys, search memory, forecast | 292 + 294 + 1,104 | Numbers for people who differ | partly | ask, simpler | simpler |

## Could one mechanism do several of these?

Issue #2640 proposes: "what is scarce is a permit with a name", one type `Room` for all. I tested it on each user.

| Scarce thing | One type fits? | Why |
|---|---|---|
| Bytes of live, of history, large messages, lists of NIP-77 | **yes** | all are "take n, wait in order, give back". Two rooms (live, history), and live keeps its own |
| Statements in ClickHouse, for each role | **yes** | the same with n = 1 |
| Visitors | **yes, with one addition** | a site may take a second place only while enough stay free |
| Connections in an hour | **no** | this is a rate: it returns with time, not when somebody gives it back |
| Pace of a host, rests after a failure | **no** | a time, not a number of places |
| Disk | **no** | nobody gives it back; it is measured |
| Kernel buffers | **no** | the kernel does not ask us |

So: **one type for what is held, one for what comes back with time, and the disk stays a measurement.** The sum of the readers' estimates for these places is about 1,500 lines (estimate); I did not count it again. The rule "live has its own room" must stay written in the types. One room for both would let history make live wait.

**Connections in an hour.** One reader wants fixed parts, the other wants to keep the shared count in PostgreSQL. I take fixed parts: census 10, live 30, history 20 for each host. Today each new connection writes one row, and collect reads all rows every 10 s. What we lose: a part that one role does not use stays unused, and the count is forgotten at a restart. The pace of one connection each 20 s still holds then, so the worst case is 180 an hour for a host and not 60.

## What stays, and why it earns its place

- **A reserve for each connection at all.** Without it, 4,000 connections in a stall take 1 GB that nobody planned. The number was wrong, not the idea.
- **Separate memory for live and history.** Both faults on record (54 GB; 0.8 GB for one session) came from missing bounds.
- **The limits inside ClickHouse.** They were measured, they cost 212 lines of SQL, and the engine keeps them.
- **The disk guards in their order:** history first, then live, then the engine. Past the first guard only history waits, and it can be had again.
- **The learned pace of the line.** Long, and for few people, but for them it is the difference between 593 and 1,000 live relays.

## What I tried to break, and what broke

| Attack | Result |
|---|---|
| 64 KiB for each connection (item 9.13) | **broke**: the process grew by 91 KiB for each |
| Reserve only what was measured, and share the rest in a pool | **broke**: the kernel fills its buffers without asking the pool. In a stall that is 475 MB nobody counted |
| Close subscriptions in a stall, and keep the 128 KiB | **half broke**: when the process itself is frozen (a hung disk, a laptop that sleeps) nobody closes |
| After a stall all 1,812 relays send their gap at once: up to 500 events each, about 2.3 GB in all (computed) | **broke** with 128 KiB: the buffers fill again, up to 475 MB. With 32 KiB they end at 119 MB, which is reserved. I found no pacing of this moment in the text; it needs one |
| 32 KiB is too slow | **open**: a gap of 1.25 MB takes about 6 s and not 1.5 s at 150 ms. Harmless for the mean relay; the fastest one is not known |
| A hostile relay sends messages of 512 KiB, on many connections | holds: they wait for the shared pool. But with `RESERVE` at 16 KiB more honest messages wait there too, and a few hostile relays can hold it. They need a bound for each relay. **Not solved here** |
| A library buffer that stays large after one large message | **not known**; look at it in the test |
| All places used at 3 GB, ClickHouse with 1.4 GB | **not known**; the test above |
| 100 places for history | holds in the simulation; not tried on staging |
| Fixed parts for connections, and a role that crashes again and again | **weaker** than today: up to 180 an hour, not 60 |
| Governor with two states, and a disk that is slow for hours | holds in thought: history writes one batch after the other, so a slow disk slows it. The danger is a swing between run and wait; it needs two different limits for stop and start |
| 10 billion events | none of these limits grows with the record. The map of known ids has a fixed size; a larger record means more questions to ClickHouse |

## Order that I recommend

1. `RESERVE` to 16 KiB and the receive buffer of live to 32 KiB: two numbers, one formula, one sentence in the text. First read the fastest live relay on staging, then run the test.
2. Fixed limits for serve, census and maintain.
3. Close the subscriptions in a long stall, and pace the return.
4. Governor with two states, 100 places for history, no waiting of jobs for live.
5. The two types for sharing, when these parts are written again.
