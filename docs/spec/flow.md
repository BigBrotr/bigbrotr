<a id="flow"></a>
# Flow: queues, permits, governor

This file says where work can wait between a relay socket and a confirmed epoch, how much room each step has, what happens when a step is full, who decides how much history comes in, what the disk guards stop, and which alerts the binary raises. What collect asks relays and how it verifies is in [collect.md](collect.md). Table DDL is in [data.md](data.md). The `[resources]` keys are in [config.md](config.md); the memory shares between services are in [config.md#shares](config.md#shares).

<a id="principles"></a>
## Principles

In real time the relays produce little and the machine is almost idle. In history, import and rebuilds the opposite holds: the producer is much faster than the store (3 to 33 times, estimate). A queue without a limit between the two grows until the process dies; an earlier collector did this, with an unlimited queue in front of one writer (up to 54 GB of resident memory, measured).

Three rules, and only three:

1. **One limit per step.** Every place where bytes wait has a written cap and a written behaviour when full. The normal behaviour is "stop reading", never "drop". No step drops data silently.
2. **Byte permits.** Every byte between a socket and a confirmed epoch holds a permit from one of two pools: live (reserved) and history (its size is the credit). An actor without a permit stops reading its socket; only that relay is affected.
3. **One governor.** Every 10 s it reads the engine and sets the history credit: up when the machine is idle, halved when it heats, zero when needed.

**Stopping is safe for us, not for the relay.** A relay does not wait for a reader that stops: nostr-rs-relay keeps 16,384 events of its stream per subscriber and skips the rest without a message, and strfry closes a connection with more than 32 MiB unsent (from their code). History is pull, so a history request that waits loses nothing. A live socket that stays unread is a possible loss, so a live pause longer than 10 s in 60 s ends the live session at the instant reading stopped, and the gap is fetched again as `req` ([collect.md#live](collect.md#live)). The disk guards close live subscriptions instead of holding sockets unread ([#disk](#disk)). No session claims a window that collect did not read.

**The unit is bytes**, everywhere between socket and confirmation. A Nostr event weighs 0.2 to 500 KB, so 10,000 rows can be 2 MB or 5 GB; a limit in rows or messages does not limit memory.

Expected result: live lag p95 under 5 s whatever history does; collector memory flat under its share; history uses the part of the machine that live leaves idle.

Release: v0.2.

<a id="path"></a>
## The path of one copy

```mermaid
flowchart LR
    R[relay] -->|1 kernel buffer| S[socket]
    S -->|2 message limit| A[actor]
    A -->|3 byte permit| V[verify pool]
    V -->|4| D{dedupe map}
    D -->|known| W[writer]
    D -->|miss in a proven range: new| W
    D -->|any other miss, body in hand| F[5 fallback read]
    F --> W
    D -->|id without body| Q[11 wanted rows]
    Q -->|body fetch| A
    W -->|6 cold buffer| W
    W -->|7 epoch| C[chain]
    C -->|ClickHouse inserts| CH[(ClickHouse)]
    C -->|8 one transaction| PG[(PostgreSQL)]
    CH -.->|9 parts, merges| G[governor]
    Q -.->|wanted count| G
    G -.->|credit| A
```

| # | Step | Limit (start value) | When full | What is lost |
|---|---|---|---|---|
| 1 | Kernel receive buffer | `SO_RCVBUF` 128 KiB, read back after setting (the kernel may cut it to `rmem_max`) | the TCP window closes; the relay slows, or drops for us | nothing claimed: a live pause over the limit ends the live session ([#principles](#principles)) |
| 2 | WebSocket message; send buffer | `max_event_size` + 1 KiB per message (513 KiB at the default, [config.md#event-size](config.md#event-size)), 2 MiB inside a NIP-77 session; the first 128 KiB sit in the socket reserve, the rest comes from the shared message pool (live) or from the request's history permit; send buffer 1 MiB (library defaults: 64 MiB and no limit) | message above the limit: read and dropped unheld, a message-limit gap of its session, counted once in it; a live session ends there and the next starts on the same socket, at most 2 an hour; past that the running live session holds the gap and reads on, and the socket stays ([config.md#event-size](config.md#event-size)); message pool empty: that socket waits; send full: error and reconnect | that message; the gap is written in the session |
| 3 | Actor → verify pool → writer | byte permits, two pools ([#permits](#permits)) | that actor stops reading; a live pause over 10 s in 60 s ends its live session | live arrival times of the gap (the events return as `req`) |
| 4 | Verify pool | one thread per core; what waits is already under a permit | the actor waits for the result | nothing |
| 5 | Dedupe fallback reads | 50,000 ids in queue | history waits; only a live copy is written again | some repeated bodies (target < 0.1%) |
| 6 | Cold partition buffer | 512 MB in total (smaller on small machines, [#permits](#permits)); per relay 1/8 of the total, from 2 MiB to 32 MB; 4 cold parts per epoch | total: no new history permit, and the cold buffers go out at once ([#epoch](#epoch)); per relay: that relay is not read, and a live pause over the limit ends its live session | live arrival times of that relay's gap; its live cursor stays pinned |
| 7 | Epoch and chain | 2 s, or 128 MB of `events` rows, or 1,000,000 rows in one buffer; one chain in flight | the next epoch waits; permits stay taken; actors slow down | nothing |
| 8 | Writer → PostgreSQL | one transaction per epoch, timeout 5 s, longer when commits are slow ([#commit-limit](#commit-limit)) | no confirmation; sockets stop | nothing (at least once) |
| 9 | Parts waiting for merge | governor thresholds 150 · 300 · 600 parts per partition | credit halved, then 0; then a longer epoch | nothing |
| 10 | Locator inserts (`id_index`, `tags`, `by_time`, `by_author`; not `by_arrival`, which is written before the bodies, [#epoch](#epoch)) | 2 s deadline; skipped while the table has more than 300 parts in a partition | skipped; the insert day is marked in `marked_day` and rebuilt | freshness of that locator for that day |
| 11 | Ids without body | `wanted` rows: what the PostgreSQL share holds, at most 5,000,000 in total (about 35 min of fetch at the 2,400 bodies/s of [collect.md#traffic](collect.md#traffic)), and at most a fifth of that per relay ([#wanted-share](#wanted-share)) | no session adds a row past the cap of its relay, and from half the cap the relay starts no new NIP-77 session; above the total no new NIP-77 session starts and a running one adds no row (`neg`, [#governor](#governor)); the body fetch goes on with the credit | nothing |
| 12 | census → `checks`, `docs` | the same writer module, 10 s epochs | the measurement round waits | nothing; no measurement is re-dated |

Each limit has an owner: the relay (1, 2, 6, 11), history (3, 5, 9), the whole process (4, 7, 8), the locators (10), census (12). One limit on total memory would say "full" without saying whom to slow down. Without steps 1 and 2, 2,000 idle sockets would hold 12 GB of kernel buffers, and an attack with 64 MiB messages would ask for 128 GB (estimate).

Release: v0.2 (all steps), v0.3 (step 12, the minimal census).

<a id="permits"></a>
## Byte permits

A permit is a number of bytes taken from a pool and returned later.

At v0.1 a bounded channel from the actors to the writer limits the memory of collect: a full channel stops the socket reads. `permit::Pool` exists with a fixed size and no governor. The byte permits of this section, their pools and the credit come at v0.2.

- The **live pool** is reserved: history never takes from it.
- The **history pool** has a cap; the governor sets its level, the **credit**, between 0 and the cap. The credit starts at 0 after every start and only the governor raises it, never the configuration.

**History and audit are pull.** A `REQ` page or a `NEG-MSG` goes out only when the actor already holds the permit for the expected answer. So history never enters a queue that live uses, and the 30 s silence rule never fires because of our own brake. Credit goes first to the relay with the fewest bytes served in the last 24 h.

**What a permit counts: the bytes that stay in RAM.**

1. A live copy takes a permit for its received size when it is read, before parsing.
2. After admission the permit drops to the bytes of the kept row: about 48 B for a known copy (id, relay, time, method; estimate), the whole row for a new body until its epoch is confirmed.
3. A history request reserves its worst case before it goes out: page × the relay's p95 event size (2,500 B until the relay has a measurement; for a `NEG-MSG`, twice the last answer, at most 2 MiB). After admission the difference returns. If an answer is larger than the reservation, the actor asks for a top-up before reading the next message; without one it stops reading (at most one message, inside the socket reserve). At credit 0 no history request asks for a top-up or waits for its reservation: the message past the reservation ends the request and its socket drops, and a request without its reservation does not go out. A walk ends `no_credit` at its last passed check, a NIP-77 session ends `no_credit`, a body fetch names the ids that did not come unsent, and a probe gives no result ([collect.md#scheduler](collect.md#scheduler), "Budget"). The spot check requests of a session take their permit from the session's reservation ([collect.md#spot-checks](collect.md#spot-checks)).
4. The ids that a running NIP-77 session keeps hold no history permit: they are no bytes of a request. The need and have ids of its reconciliation have a share of their own ([#neg-lists](#neg-lists)); its local set, its held `neg` sightings and gone records and its other lists count in the memory of history ([#history-memory](#history-memory)). A session that waits for room in the history pool, or whose history socket dials again, holds nothing of that pool meanwhile: the last frame that it read is gone, and the reservation of its samples goes back and comes again in one take with the bytes that the session waits for (`net::actor::history`, `take` and `open`). Why: a dial can wait for minutes, and the bytes serve other requests meanwhile; and sessions that each keep a part of the pool while they wait for the parts of the others wait for ever. With 64 NIP-77 relays that each kept the frame of a round while they waited for the permit of the next answer, no session of more than one hour ended in 20 min (a replay run, #2270).
5. The first 128 KiB of the frame being parsed sit in the fixed socket reserve, outside the pools. A live message above 128 KiB takes the rest from the shared **message pool** (64 MiB, start value) before it is read; while the pool is empty that socket waits, and the pause rule applies. Why a shared pool: 0.008% of events are larger than 128 KiB (measured, test corpus buckets 00 and 01), and strfry's default frame limit is 131,072 B, so a reserve of the whole message limit on every socket would hold memory that is almost never used.

<a id="neg-lists"></a>**The lists of the reconciliations.** A NIP-77 session keeps the need and the have ids of a reconciliation in RAM until its last round. The relay decides how many come, so they have a share of their own, one for the process: 1/8 of the rest, at 40 B an id (`created_at` and id). It is a part of the last row of the table below (`net::neg::ListRoom`).

Where the bytes of a NIP-77 session count:

- The need and have ids, from the `NEG-OPEN` until collect has read the lists: this share.
- The local set, from the start of the session until its last reconciliation ends, also while it waits: the memory of history ([#history-memory](#history-memory)).
- What collect keeps for the ids of the lists that it read, the wanted ids and the held sightings: the memory of history too.
- The answer of a request, and the reservation of the samples: the history pool (items 3 and 4 above).

The rules of the share:

1. **One take, before `NEG-OPEN`:** room for the 65,536 ids that the two lists may hold. The number of reconciliations at once so follows the memory, not the sockets. A take that does not fit waits, first come, first served.
2. **The wait holds nothing that another session needs.** The dial, the wait for a place under the request ceiling of the host, and the hold of a relay with too many cold bytes ([#path](#path), step 6) come before it, and the session holds no byte of the history pool while it waits. It keeps its open socket and answers its pings: a frame that the relay sends meanwhile takes its own bytes for the time of its read, never the reservation of the samples. When the relay closes the socket, the session keeps its turn and dials again with the room in hand, for at most the silence limit. The wait ends `no_credit` within 1 s of credit 0, and `interrupted` at a stop. The slot of the request comes last, with the room in hand: a slot counts its request in the minute in which it is given, so one taken before a wait would let a host get more than its ceiling at once. When another request of the host took the place in between, the session waits for the next one with its room.
3. **Every end gives the room back:** the last round, a refusal, a closed socket, silence, credit 0, a stop. The lists that go to collect keep their part until collect has read them. The next piece of the window takes its room again, behind the sessions that wait.
4. **Lists above their room cut the window,** as a `NEG-ERR blocked` that names no maximum does ([collect.md#nip77](collect.md#nip77), "Windows"): the client closes the reconciliation, and the halves run one after the other. An id that the relay names again counts once. A window of 1 h has no smaller part, so it runs once more with all the room that one session can have, at most 1,000,000 ids; above that the session ends `refused_size`.
5. **A reconciliation has 10 min of the time that the relay takes for its answers.** Then the client closes it, and its window is cut as in 4. Our own waits do not count. Why: a relay that answers each round just inside the silence limit, with no end, would keep the room from the others.

The start values, and why. 1/8 of the rest is the part of the history cap and of the cold buffers. It holds 0.7 M ids on the default machine and 6.7 M on the load test machine: 10 and 102 reconciliations at once. That is no brake: a relay lists 65,536 ids in 5 frames of strfry, and collect fetches 2,400 bodies a second. 65,536 ids are two messages of the largest size (2 MiB of hex, 32,768 ids), so one message does not fill the lists; the bodies of that many ids take 132 requests, so one more `COUNT` and `NEG-OPEN` for the next piece adds under 2%. 10 min: the largest set, 1,000,000 ids, takes 64 frames of strfry, 5.3 min at 5 s a frame. No configuration key: the share follows `memory`. Why a share at all: with none, a session holds the need ids of its whole window, and 64 NIP-77 relays held 250 MB of them in a collect of 1.9 GB (a replay run, #2270). With it, sessions that start in one step take 2.6 MB each, and the others wait.

Tests: `neg::more_sessions_than_the_room` (six sessions, room for two: the room never holds more, and each window is covered), `neg::set_above_the_largest_is_cut`, `neg::hour_above_the_lists_gets_all_the_room`, `neg::endless_relay_is_cut`, `neg::endless_relay_gives_the_room_back`, `neg::have_ids_count_in_the_room`, `neg::relay_closes_while_the_session_waits`, `neg::dial_with_the_room_in_hand_ends`, `neg::frame_in_the_wait_for_the_room_holds_no_byte`, `neg::room_comes_while_the_pool_is_empty`, `neg::wait_for_the_room_ends`, `neg::held_relay_has_no_room`, `neg::full_host_has_no_room`, `neg::two_sessions_in_a_small_pool`, `neg::ten_sessions_start_at_once` (a pool with room for two answers: each window is covered), `neg::local_set_holds_no_room`.

<a id="idle-pools"></a>Every pool returns to zero when the process is idle: no permit is held after its session and its rows are gone. Idle: no relay can send (the replay server is stopped, or its `Handle` dropped, so its listeners are gone and collect cannot reconnect), the cold bytes are 0 (`bb_store_cold_bytes`: a cold row can keep its permit until it is written, [#cold-quota](#cold-quota)), and one quiet minute has passed. `flow::pools_return_to_zero_when_idle` checks it in the gate after a replay run that also sends a live frame above 128 KiB, so the message pool is used. `flow::history_pool_returns_to_zero` checks the history pool after sessions that end `ok`, `refused`, `interrupted` by the stop of their relay and with a failed fetch, beside 2 whose dial waits for a place of a full address: a dial that waits holds no permit (#1861). The gate test reads `/metrics` of the role, a process that no paused tokio clock of the test reaches, and the gate has no sleep: so it does not wait the quiet minute but scrapes until the cold bytes and every pool are 0. A leaked permit never returns, so a leak fails it at its deadline (3 min). The load test checks it once per run, after its last row ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 10): in a run of rows 0 to 5 the harness starts collect once on each of its two stacks (load test row 3 has its own, [code.md#load-row3](code.md#load-row3)) and never restarts it ([code.md#load-report](code.md#load-report)), and the report has the `Id` and `State.StartedAt` of each collect container (`docker inspect`), read after its `up` and again at its idle reading. The row needs them equal: every start of a process changes `StartedAt`, so a process that ended without its reading fails the row. Both read `bb_core_permits_bytes{pool}` on `/metrics` ([#metrics](#metrics)). Not after each step of the load test: history runs through the steps, so a pool is never idle there; a leaked permit never comes back, so one reading at the end of each process sees every leak of every row it ran: the hour of history of row 3 on its stack, the steps and rows 4 and 5 on the other. Neither reading sees a permit that is held past its bytes and freed when its session ends: the readings bound leaks, not the hold time.

**Sockets are computed.** The number of sockets is not a guess of the user ([config.md#resources](config.md#resources), `connections = "auto"`):

```
R              = 2 × SO_RCVBUF + read buffer + message part + write slack
               = 2 × 128 KiB + 128 KiB + 128 KiB + 64 KiB = 576 KiB per socket   (estimate)
message pool   = 64 MiB
sockets held   = (collector share − message pool − 48 h map − 0.5 GB working memory − 0.2 GB) ÷ R
history floor  = 20 sockets                                              (start value)
live sockets   = min(active relays in networks, sockets held − history floor),
                 at most 32 per non-CDN address                         # the live budget
history pool   = min(relays with history,
                     max(80 per MB/s of bandwidth, history floor),
                     sockets held − live sockets)                       # 400 at 5MB/s; body fetch included
socket reserve = (live sockets + history pool) × R
rule           sockets held ≥ history floor, else config check error
```

**Live comes first.** Live is the only data that cannot be fetched again ([#give-up-order](#give-up-order)), so the live budget takes the share before the history pool; the history pool gets what remains, up to its own cap, and never less than the history floor. The floor keeps the daily `REQ` revisit of the relays out of live, and their history, running. When the share cannot hold the fixed parts (message pool, 48 h map, working memory, the 0.2 GB) and the history floor, `config check` gives an error (exit 2) that names the largest `seeds:N` that fits, computed from the per-line event shares of the seed list header ([config.md#errors](config.md#errors), [census.md#seeds](census.md#seeds)); collect does not start on such a file. Why the history pool follows `bandwidth`: history is capped by `bandwidth`, so more history sockets than the bandwidth can feed only hold memory; the floor holds for a small `bandwidth` too, or history would have no socket at all. The pool caps the open sockets, the idle ones included ([collect.md#limits](collect.md#limits)). Each relay has at most one history socket ([collect.md#req-walk](collect.md#req-walk)). When the live budget is below the active relays, the relays beyond it get no live socket and are read by the daily revisit; there is no rotation ([collect.md#relays](collect.md#relays)).

The kernel doubles `SO_RCVBUF` for its metadata, and cgroup v2 charges this memory to the container: an error here is an OOM, not a slowdown. collect measures its memory on the cgroup (`memory.current`), never on RSS.

**How the collector share is split.** The configuration has one memory key (`memory`, the whole stack). The fixed amounts for census and maintain come off first (2.15 GB), then the shares (ClickHouse 62%, collector 28%, serve 7%, PostgreSQL 3%; [config.md#shares](config.md#shares)). Inside the collector share:

| | Small machine | Whole network, default | Load test machine |
|---|---|---|---|
| memory · active relays · `bandwidth` · new events a day | 6 GB · 20 (`seeds:20`) · 5 MB/s · 1.94 M | 11 GB · 1,812 · 5 MB/s · 3 M | 24 GB · 2,000 · 20 MB/s · 10 M |
| sockets: live + history pool | 20 + 20 = 40 | 1,812 + 400 = 2,212 | 2,000 + 1,600 = 3,600 |
| collector share: (memory − 2.15 GB) × 28% | 1.08 GB | 2.48 GB | 6.12 GB |
| socket reserve: sockets × 576 KiB | 0.02 GB | 1.30 GB | 2.12 GB |
| message pool | 0.07 GB | 0.07 GB | 0.07 GB |
| dedupe map, last 48 h and the live range: 2 × events a day × 64 B | 0.25 GB | 0.38 GB | 1.28 GB |
| working memory (runtime, parsing, epoch buffers) | 0.50 GB | 0.50 GB | 0.50 GB |
| rest: pools and open windows | 0.24 GB | 0.22 GB | 2.15 GB |
| live pool: 1/64 of the rest, at least 16 MB | 16 MB | 16 MB | 34 MB |
| history cap: min(1 GB, 1/8 of the rest) | 30 MB | 28 MB | 269 MB |
| cold buffers: min(512 MB, 1/8 of the rest) | 30 MB | 28 MB | 269 MB |
| cold per relay: 1/8 of the cold buffers, from 2 MiB to 32 MB | 3.7 MB | 3.5 MB | 32 MB |
| left for open windows of the dedupe map, for the lists of the history sessions, and 1/8 of the rest for the lists of the running reconciliations ([#history-memory](#history-memory), [#neg-lists](#neg-lists)) | 0.16 GB | 0.15 GB | 1.58 GB |

All values are estimates (the shares, the 2.15 GB, R, the 64 B per entry, the 0.5 GB and the 0.2 GB). The pools are fractions of the rest, so they shrink by themselves; the 0.2 GB floor keeps room for them and for the smallest window. The events a day for the 48 h map are measured over the last 7 days. Before there is data, `init`, `config check` and collect use the network rate in the header of the seed list scaled by the coverage share of the chosen relays: for `seeds:N` the cumulative event share of the first N lines of the header; for `"discovered"` the whole rate; for a listed URL that is not in the seed list the rate of the first line, an upper bound for one relay ([config.md#shares](config.md#shares)), until 24 h of collection give a measurement ([census.md#seeds](census.md#seeds), [deploy.md#sizing](deploy.md#sizing)). The computed need of the whole network is about 11 GB at 3 M events a day and about 15 GB at 10 M ([config.md#shares](config.md#shares)). The scheduler sizes history windows to their part of the last row ([collect.md#dedupe-map](collect.md#dedupe-map)). On the default machine the small history cap (28 MB) limits history pages in flight, not correctness: the walk is slower and `status history` says so.

```
$ bigbrotr config check
…
warning: memory = "8GB" holds 826 sockets: 806 live and the history floor of 20
         (bandwidth 5MB/s would use 400). 1,006 of 1,812 active relays get no live socket;
         they are read by the daily req revisit of the last 48 h, without arrival times.
         memory >= "11GB" gives every active relay a live socket and the full history pool.
```

Calculation: collector share at 8 GB = (8 − 2.15) × 28% = 1.64 GB; minus the message pool 0.07, the map 0.38 (3 M events a day), 0.5 and 0.2 leaves 0.49 GB; ÷ 576 KiB = 826 sockets held (rounded down, with 2 GiB fixed and 64 MiB of message pool); live = min(1,812, 826 − 20) = 806; history pool = min(1,812, 400, 826 − 806) = 20. At 11 GB the share is 2.48 GB and holds 2,250 sockets: 1,812 live and a history pool of min(400, 438) = 400 (the column "Whole network" above). At 10 GB it holds 1,776 sockets, so 1,756 live: 11 GB is the smallest whole number of GB that gives every relay a live socket.

A share that cannot hold the fixed parts is an error, not a warning:

```
$ bigbrotr config check
…
error: memory = "6GB" cannot hold the fixed parts of relays = "discovered": collect needs
       1.16 GB of its share (message pool 0.07 · map 0.38 · working 0.5 · pools 0.2 ·
       history floor 0.01) and has 1.08 GB. Largest seed list that fits: relays = "seeds:N",
       from the header of config/seeds.txt.
```

Calculation: at 6 GB the share is (6 − 2.15) × 28% = 1.08 GB; the fixed parts at 3 M events a day are 0.07 + 0.38 + 0.5 + 0.2 = 1.15 GB, plus 20 × 576 KiB = 0.01 GB for the floor. The printed N is the largest number of seed lines whose scaled map still fits; it depends on the header of the release.

**How full the live pool is.** Little's law: bytes in flight = flow × time in RAM. A live byte stays at most one epoch plus one chain: 2 s + 0.27 s (the chain p50 measured at 100,000 sightings/s, more than live; [#epoch](#epoch)).

| Case (estimate, 2,500 B per copy) | Raw flow | Raw bytes in flight | In flight with permits reduced after admission | Live pool |
|---|---|---|---|---|
| Small machine, 20 relays (1,000 copies/s, 50 new/s) | 2.5 MB/s | 5.7 MB | 0.4 MB | 16 MB |
| Whole network, 1 × live (2,671 copies/s, 116 new/s) | 6.7 MB/s | 15.2 MB | 0.9 MB | 16 MB |
| Load test machine, 10 × live | 66.8 MB/s | 152 MB | 9.4 MB | 34 MB |

Counting raw bytes until confirmation would fill the live pool at 10 × live (read pauses, load test row 1 fails); counting what stays in RAM needs about 10 MB.

**The credit is not a speed brake.** History at 60 MB/s of mostly known copies holds a few MB in RAM. `bandwidth` caps the speed; the credit caps the history memory in flight. The credit matters when the store slows down: new bodies pile up in the epoch, the chain grows, permits do not return, the credit runs out and actors stop sending history requests.

Tests: `relays::live_first_under_memory` ([collect.md#relays](collect.md#relays)).

Release: v0.2 (pools, credit, the history pool, the message pool), v0.3 (computed sockets, live first with the history floor, the live budget on every relay of the registry; the meaning of `connections` is settled at the tag `0.1.0`; frozen at v1.0).

Open: the 48 B per known copy, R, the message pool and the pool sizes are checked by load test rows 1 and 3 (v0.2) and by the 72 h run of v1.0; the history pool of 80 sockets per MB/s and the history floor of 20 by the smallest-memory run (v0.3), and on real relays by the scale test and the 7-day run of v1.0.

<a id="epoch"></a>
## The writer and the epoch

The writer collects rows in RAM for one **epoch**: 2 s, or 128 MB of `events` rows, or 1,000,000 rows in one buffer, whichever comes first. Then it seals the epoch and hands it to the **chain**, the only durability rule of the system. From v0.4 the epoch takes its number at the seal ([the number of an epoch](#epoch-number)). Only one chain is in flight: the next epoch fills while the chain runs, and waits if the chain is not done when it closes.

**The chain, in order.** Each step waits for the acknowledgement of the step before. Each record table has `fsync_after_insert = 1`, so an acknowledgement means the part is on disk.

1. `relays` rows of relays that have no row yet (before their first sighting); in parallel, the read of the `events` keys of the `Unsure` bodies of the epoch, as the user `collect`, which finds the live copies that repeat a stored body, with its first insert day and its level (none for an epoch with no such body; [collect.md#dedupe-map](collect.md#dedupe-map)); its time is the step `unsure` of `bb_store_chain_seconds`; in parallel, from v0.2, the journal row of the epoch in PostgreSQL: every sighting of the epoch whose id has a body row in the epoch and, from v0.3, every `samples` row of the epoch (step 4), in one `epoch_journal` row ([data.md#postgresql](data.md#postgresql)). An epoch with neither writes none. Why: a crash after `events` and before `sightings` leaves bodies that no relay may serve again (an ephemeral kind, a replaced version: 2,272 of the 2,304 bodies that one kill left on #528; the other 32 were behind recoveries that the relay cut at its page, and history asks those windows again from v0.2, but not with `since = "none"` or on class `live`, [collect.md#recovery-windows](collect.md#recovery-windows)), and only the journal still holds their sightings; the next start of collect writes them ([collect.md#start-stop-crash](collect.md#start-stop-crash)). It costs one PostgreSQL row per epoch, 87 B per sighting (the `events` key, `relay`, `method`, `first_seen`) and 64 B per sample (a `samples` row without `ins`): with 104 B per body, 8.2 ms (median) at 100 and at 1,000 bodies, 12.3 ms at 10,000, 124 ms at 150,000, whose `events` step took 8 to 33 s on the same host (measured on ClickHouse 26.8.59.11 and PostgreSQL 18 with corpus bodies, #1446).
2. From v0.4 first `by_arrival`, one INSERT ([data.md#locators](data.md#locators)); then `events`, one INSERT per month partition. `by_arrival` is written in the step of the bodies and before them, synced like the record tables, with no deadline and no skip: an epoch is never acknowledged without its `by_arrival` rows, and no body is stored before its row, so a client that walks by arrival never misses a row (about 11 B per event, estimate). Why no skip: a skipped row would be rebuilt later under an older epoch, behind the cursor of a client that already walked past it ([api.md#arrival](api.md#arrival)). Why before the bodies: a crash can cut the step. A body that landed is known when its range is asked again, and a known body writes only a sighting, so no later epoch would write its row. A row that landed without its body gives no item, and the body comes again as a new arrival: a client can get an id of a cut epoch twice, never not at all. Cost: the insert no longer runs beside the `events` inserts, so its time adds to the chain (one synced part of about 11 B a row; not measured: it counts in the chain time that row 1 of the load test judges, [#load-test](#load-test)).
3. In parallel: `sightings`, `transitions` and `retention` (from v0.5), the `checks` rows of collect's own new connections (from v0.3, [collect.md#backoff](collect.md#backoff)), and the derived locators `id_index`, `tags`, `by_time` and `by_author` (from v0.3) ([data.md#locators](data.md#locators)). From v0.2, each locator insert has a 2 s deadline and is skipped while its table has more than 300 parts in a partition; the insert day is then marked in `marked_day` and rebuilt by maintain; a read that misses while a mark is open answers "index incomplete". The server goes on with an insert that passed its deadline, so a locator insert carries no chain query id and the same insert of the next epoch runs beside it ([data.md#writer-stopped](data.md#writer-stopped)). At v0.1 a locator insert has no deadline and no skip: the chain waits for it like any other step.
4. `sessions` (a session row is coverage evidence, so it comes after the data it covers); then, from v0.3, `samples`: the spot-check outcomes of each session whose final row is in the epoch ([data.md#samples](data.md#samples)), sent only after `sessions` is acknowledged. A sample is the proof of a final status, so it is written in the epoch of that row and never before it. A final row waits for the cold rows of its relay ([Hot and cold months](#cold-wait)). A crash before `sessions` is acknowledged can leave a part of the final rows of the epoch, the parts that ClickHouse wrote before the crash, and no sample: the start writes the samples of each final row that landed from the journal row, and closes the other sessions `interrupted`, which have no rows (`chain_3.rs`, the test of a crash in the `sessions` step). A crash between the two leaves final rows without their samples. The journal row of the epoch holds the samples, because the epoch is not acknowledged, and the next start of collect writes the samples of each session whose final row `sessions` holds, before it deletes the row and before it closes any session ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). Until then a reader sees those final rows without their samples. Why this order: no order of two inserts gives "neither" after a crash. With `samples` first, a crash leaves samples of a session that the start closes `interrupted`, and only a delete on the record removes them, which `collect` may not run (`SELECT` and `INSERT` only, [security.md#supply-chain](security.md#supply-chain)). With `sessions` first, what is missing is written by an insert at the next start (#1779). Cost: one more synced insert in the chain of each epoch with samples, at 1,000 relays about every epoch (about 12 rows/s, [data.md#samples](data.md#samples)). Its time is about that of one fsync of a small part: on the development host (Docker data on ZFS, host load 11) 4 rows took 29 to 484 ms, median 44 ms, over 30 inserts, and 3 to 6 ms without fsync (ClickHouse 26.8.59.11, #1779); one 4 KiB fsync of the earlier development disk took 1.01 ms (p50, below).
5. One PostgreSQL transaction: the `batch` row (W of all relays), the history cursors that moved (each down, to the `t_from` of a session whose written window is not empty and starts below the top of the range; no other session moves or sets one, [collect.md#recovery-windows](collect.md#recovery-windows)), from v0.2 the live `pos` changes ([collect.md#live](collect.md#live)), `pinned` updates, the deleted `wanted` rows ([below](#wanted-delete)), from v0.2 the deleted `epoch_journal` row of the epoch, from v0.4 its deleted `open_epoch` row ([the number of an epoch](#epoch-number)), and from v0.5 the `late` count of each richer row of a kind whose table was rebuilt after a level raise ([statistics.md#level-raise](statistics.md#level-raise), rule 4). So a journal row exists exactly while its epoch is not acknowledged. A cursor move changes only the columns it names, so a `pos` change and a `pinned` change of one cursor in one epoch both commit; of two changes of one column, the later one is written ([the order of cursor moves](#move-order)).

Only after the commit is the epoch acknowledged and its permits free. With `provenance = "all"`, a new body and at least one sighting of it are always in the same epoch, so every stored event has a sighting (the statistics jobs rely on it, [statistics.md](statistics.md)). `async_insert = 0`, and `max_partitions_per_insert_block = 0`: an epoch has no bound on its months ([data.md#partitions](data.md#partitions)). Every row gets the insert day `ins` = the UTC day of the epoch seal; it is the only axis that moves forward ([data.md](data.md)).

**What the acknowledgement covers, and the repair after an unclean stop.** The acknowledgement covers the record tables and `by_arrival` (from v0.4), which are synced. The locators are derived: storage policy `derived`, no fsync ([data.md#engines](data.md#engines)). The statistics tables are derived too, but they are written with fsync: one insert per table per insert day costs no chain time, and a re-run of a day is not safe for the sum tables ([data.md#unclean-stop](data.md#unclean-stop), [statistics.md#checkpoint](statistics.md#checkpoint)). A power loss in the seconds after an acknowledgement can drop the newest locator parts while the acknowledgement survives; nothing would then repair them, because a rebuild runs only on a mark. So:

1. After an unclean stop of collect, collect marks the locator insert days of the last 24 h at start ([collect.md#start-stop-crash](collect.md#start-stop-crash)).
2. After an unclean stop of ClickHouse or of the host, maintain finds it at start or at its next tick (the server start time is newer than the one it saw last) and writes `marked_day` rows for the insert days of the last 24 h of every locator; after an unclean stop of the host it also rebuilds the two sum tables `author_kind` and `current` (from v0.4; [data.md#unclean-stop](data.md#unclean-stop) has the steps and their measured cost). A broken part of a derived table in `system.detached_parts` starts a rebuild of that table; a broken part of a record table raises `RecordPartBroken` ([#alerts](#alerts)).

Both are idempotent and cheap: a locator day costs a few seconds. The crash drill checks them ([#load-test](#load-test)): at v0.2 every locator gap is inside a marked day; from v0.3, after maintain's repair, `id_index` covers every acknowledged event; from v0.4 every statistics table equals its rebuild. Why not fsync on the locators: it costs chain time that the p95 target cannot spare.

```sql
-- one PostgreSQL transaction per epoch, after every ClickHouse step returned
BEGIN;
INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms)   -- one row per epoch: W of all relays
VALUES (1796812938212, 'collect', '2026-12-09 10:42:18.000+00', 20796, 41877, 352);  -- from v0.4 the number is the millisecond of the seal
UPDATE cursor SET pos = 1793502011                      -- a REQ walk reached this created_at
 WHERE relay = 17 AND stream = 'history';
UPDATE cursor SET pinned = 1796811422000                -- relay 4417 still has cold rows in RAM (Unix ms)
 WHERE relay = 4417 AND stream = 'live';
UPDATE cursor SET pinned = NULL                         -- relay 977: its cold rows are written
 WHERE relay = 977 AND stream = 'live';
DELETE FROM wanted WHERE (id, relay) IN (…);            -- bodies that arrived: 500 keys a statement, for 1.5 s
DELETE FROM epoch_journal WHERE epoch = 1796812938212   -- from v0.2: the epoch is acknowledged; by its content,
   AND ins = 20796 AND n = 512 AND rows = …             -- so a row that another writer wrote stays
   AND m = 6 AND samples = …;                           -- from v0.3: its samples too
DELETE FROM open_epoch WHERE epoch = 1796812938212;     -- from v0.4: the number is no longer open
COMMIT;
```

<a id="epoch-number"></a>**The number of an epoch (v0.4).** The record has more than one writer of bodies: the chain of collect, and each import with its blocks ([data.md#import](data.md#import)). The walk by arrival reads `by_arrival` in the order of the epoch numbers and never goes back ([api.md#arrival](api.md#arrival)), so an epoch must never become readable below a position that a reader has passed. One rule holds for every writer of a body row:

1. **A number is taken at the seal, in one place.** Before a writer sends the first row of an epoch, it takes the number: one row of the PostgreSQL table `open_epoch` ([data.md#postgresql](data.md#postgresql)). The number is the millisecond of the seal on the writer's clock, or 1 above the highest number of `batch` and `open_epoch` when that is higher. A take is one transaction: it takes the advisory lock `epoch_number`, then one statement computes the number and writes the row. The lock comes first, so the statement reads after every earlier take has committed. So a number is above every acknowledged and every open number, whoever took them, also when a clock goes back. The take of collect runs on the connection that holds the collect lock, and its transaction, after the lock `epoch_number`, first deletes every `open_epoch` row of the writer `collect`. One chain of collect is in flight, so at the seal each earlier epoch of collect is acknowledged: a row that is left is that of a take whose answer was lost, and no insert was sent under it. A take of an import that gets no answer ends the run, and rule 3 frees its row.
2. **The number is open until its epoch is acknowledged.** The transaction of the acknowledgement deletes the `open_epoch` row and writes the `batch` row (step 5; for an import, the transaction of the block). An epoch that is sent again keeps its number and its row.
3. **A number with no acknowledgement is released only after its writer has stopped** ([data.md#writer-stopped](data.md#writer-stopped)), so that no row can land under it later. The start of collect deletes the rows of the writer `collect` after it has stopped the inserts of the earlier process and completed its journal rows ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). An import that goes on from its checkpoint deletes its own rows after the same wait. `maintain` deletes at each tick the rows of an import that has stopped, under the job lock of that run, so a killed import that nobody runs again does not hold the walk, and no run starts between the check and the delete. The row of an import holds the insert days of the bodies of its block, and both of these releases mark them for the four locators in the same statement, as nobody writes the locator rows of a cut block later ([data.md#import](data.md#import)). `maintain` does the same for a collect that nobody starts again (killed and then turned off, or a restored record on which collect never runs), whose row holds the walk of the imports. When the heartbeat of collect (`at_ms` of the `collect` part of the `governor` row, [#status](#status); never the time of the row, which the tick of an import makes new) is absent or more than 10 min old (start value), one transaction tries the collect lock with no wait; with the lock, and with no query with a chain id, it writes a new token of the collect fence and deletes the rows of `collect`. Why the heartbeat: a live collect has no lock session for up to 5 s after a failed transaction, and it keeps the number that it holds. Why the token: a writer that comes back after the delete ends at its next take of the lock ([collect.md#collect-fence](collect.md#collect-fence)), so it sends nothing under the freed number. A collect that starts in the milliseconds of that transaction exits 1, and Compose starts it again. The release is as sure as that rule: its one gap, a writer whose lock session ends in the milliseconds between its read of the lock and its insert, is the gap of the release too.
4. **The end of the walk** is the last acknowledged epoch below every open one: the smaller of the highest `batch.epoch` and the lowest `open_epoch.epoch` minus 1, read in one statement. A reader of `by_arrival` reads no row above it.

Why it holds: a row lands under a number only while the number is open. When a reader reads the end of the walk, a number that is open is above it, and a number taken later is above every acknowledged one, so above it too. Any other number at or below it is acknowledged, or was released after its writer stopped, and gets no row any more. Why a time and not a counter: `arrived_since` and `arrived_until` are positions, with no search and for any mix of writers; the `arrived_ms` of an item is its epoch number, with no read of `batch`, also for an epoch that a crash cut; and after a restore of an older backup the clock gives numbers above every lost one, so a cursor stays good, where a counter gives the new epochs the positions that a client has passed. The limit of a time: after a clock that ran ahead, the numbers stay ahead of the time until the time passes them; the order holds, and `arrived_ms` is ahead by that much (the alert `ClockOffset`, [#alerts](#alerts)). Cost: one more PostgreSQL transaction for each epoch of collect (one row of two columns; the journal row of step 1 takes 8.2 ms at 1,000 bodies, median, measured; this transaction is not measured: it counts in the chain time that row 1 of the load test judges, [#load-test](#load-test)). And while a block of an import is open, the walk by arrival ends below it: the new rows of collect reach that walk up to the time of one block later (at most 1,000,000 rows: under a minute with one stream, estimate from the 30,000 events a second of one synced stream, [data.md#import](data.md#import); with four streams, the time of a block under four). Every other read finds them at once, and the chain of collect never waits for an import. A database of an earlier stage, where collect counted its epochs from 1, is refused as every database that an earlier schema file made ([data.md#migrations](data.md#migrations)).

Tests: `epoch::numbers_rise_across_writers` (two writers take numbers in turn, with clocks that differ and one that goes back: each number is above every acknowledged and every open one, and a take that starts while another holds the lock reads after it), `epoch::end_of_walk` (a case table of `batch` and `open_epoch` rows: no row, only open rows, an open row below, between and above the acknowledged ones), `epoch::lost_take_leaves_no_open_row` (an open row of `collect` that a lost answer left beside a running writer is gone after the next acknowledged epoch), `maintain::tick_frees_a_dead_collect` (rule 3), `status::chain_row_shows_the_seal_time` ([#status](#status)), `arrival_waits_for_an_open_epoch` ([api.md#arrival](api.md#arrival)).

<a id="wanted-delete"></a>**The deleted `wanted` rows.** The transaction deletes the `wanted` keys of the bodies that arrived, in statements of 500 keys, each in key order, and sends no statement after its first once it is 1.5 s old: a slow engine still deletes keys. The keys it does not reach wait in the writer, and the next transactions delete them before their own, oldest first. A key waits only after the sightings that replace its row are acknowledged, so a row still never leaves before them ([collect.md#nip77](collect.md#nip77)). At most 1,000,000 keys wait, as many as one buffer of an epoch holds: the writer drops the newest keys past them and logs how many. A crash or a stop does not wait for the keys either. The row of a key that no transaction deletes stays in `wanted`, and its sightings are already acknowledged ([collect.md#nip77](collect.md#nip77)). After a crash or a stop these are at most the keys that waited. A dropped key is not such a rare case: while bodies come faster than the transactions delete their keys, every key past the limit is dropped. Its relay has its sighting, so no session asks for the id again, and the row counts toward the cap of its relay and the bound of the governor ([#wanted-share](#wanted-share)) until the sweep of collect takes it: once no key waits, the sweep asks its body again, and its rows go as those of any body ([collect.md#sweep](collect.md#sweep)). The writer publishes the number of waiting keys and the limit on a watch (`Writer::wanted_keys`) at each acknowledgement that changes the number, before the `Ack` goes out, so collect can read them; the watch ends with the chain. A test may lower the limit (`Writer::with_wanted_limit`). So the keys in RAM stay bounded, collect takes its rows at the rate they come, and a stop never waits for a key. Why not hold the intake while keys wait: that holds live too, and it holds a stop: the stage of collect closes its rows only after the last rows of its actors, which a chain that takes no row does not read, so the stop waits for the keys past its 30 s ([collect.md#start-stop-crash](collect.md#start-stop-crash)). Why bounded statements: each key of a delete is one descent of the primary key and one heap page, and the ids are random, so the pages are too. On the PostgreSQL share of staging (205 MB, `shared_buffers` 32 MB) with 5,000,000 rows, a key costs about 1 ms at a host load of 20, and one statement of 100,000 keys ran 64 s, its backend holding 40 MB (68 MB at 300,000 keys): staging lost 22 epoch transactions to the 5 s limit and three backends to the memory limit of the share in such statements (#1782, measured on a server with those limits). Statements of 500 keys hold 18 kB of keys each, and a transaction that stops at 1.5 s ends inside its 5 s on that share. Tests: `chain::wanted_delete_inside_the_staging_share` (a server with the limits of staging and 5,000,000 rows: an epoch with 1,000,000 keys commits at its first attempt, with one statement of 500 keys that reads `wanted` by its primary key, the next epoch deletes the next 500, `oom_kill` stays 0), `chain::wanted_keys_wait_for_the_next_epochs`, `chain::wanted_keys_past_the_limit_are_dropped` (the newest keys, of a later epoch; the oldest go next), `chain::wanted_keys_on_the_watch_at_each_ack` (the watch at each ack against the keys sent and the rows deleted by SQL, a lowered limit), `chain::stop_leaves_the_waiting_rows`, `chain::stop_with_a_million_keys_waiting`.

One `batch` row per epoch is the live watermark for all relays and, as a series, its history. One live cursor per relay would be 1,800 updates every 2 s, 78 M per day (estimate). If the transaction does not answer in its limit, the epoch is not confirmed: rows are in ClickHouse, cursors are not, and the same range is asked again; content keys make the repeat harmless.

<a id="commit-limit"></a>**The limit of the epoch transaction.** The writer keeps the time of its last 100 epoch transactions (start value): until the answer, or the limit of one that ended without a commit at or past it; a transaction that failed before the limit adds no time. The limit of the next transaction is 3 × their p99 (nearest rank), between 5 s and 60 s, as a whole number of milliseconds, rounded up; it is both the writer's wait for the whole transaction and the `statement_timeout` of each of its statements, and of the clean-stop mark ([statistics.md#clean-stop](statistics.md#clean-stop)). Either timer can reach the writer first: the error of PostgreSQL (57014) comes after the limit too, because both timers get the one limit in whole milliseconds, the unit of `statement_timeout`, and the writer starts its wait before PostgreSQL starts the statement; it counts as the limit, as the writer's own wait does. Why whole milliseconds: with a limit of 5.444921 s PostgreSQL got 5,444 ms, its error came before the writer's limit, and such an attempt added no time: in 6 of 20 runs on the development host, each with a part below 1 ms of 0.71 ms or more (measured, #1908). Below 100 times the p99 is the slowest one, so one transaction that did not answer in 5 s gives the next one 15 s, then 45 s, then 60 s. Why: a commit on a busy disk took over 5 s on the development host (fsync about 100 ms; the dev Compose runs PostgreSQL with `fsync=off` since), and with a fixed 5 s an installation whose every commit takes longer confirms no epoch at all, while each retry sends the same transaction again. Why still a limit: it is a guard; a server that does not answer, or a lock that another session holds, ends the wait, the connection is opened again, and nothing is lost (at least once). Why 60 s: a chain in flight longer than half an epoch already makes the governor hot ([#governor](#governor)), and a wait past 60 s holds the next epoch longer than any stall measured so far (29 s, staging). The last backend of the writer of collect holds the collect lock until its statement ends, at most one limit after the writer gave up; a new connection waits 5 s for it, and the chain sends the epoch again until it ends. The limit is the metric `bb_store_epoch_commit_limit_seconds` ([#metrics](#metrics)); the governor copies it into the `store` part of its row as `commit_limit_ms`, for `CommitSlow` ([#alerts](#alerts)). Tests: `writer::tests::commit_limit_cases` (also times that are not whole milliseconds), `writer::tests::commit_time_cases` (the time that an attempt adds, also when PostgreSQL's error comes first), `writer::tests::slow_commits_confirm_once_the_limit_adapts` (a server on which each transaction needs 7 s confirms at the second attempt, 20 s at the third, 50 s at the fourth, by either timer, PostgreSQL's at its limit in whole milliseconds, also after a commit of 1.814973667 s; with a fixed 5 s, with no time for PostgreSQL's error, or with a limit of 5.444921001 s for the writer alone, the 7 s server never confirmed), `pg::held_commit_raises_the_limit` (a lock on `batch` holds the first attempt past the limit: nothing confirmed, the limit 15 s, by either timer; the second attempt confirms the epoch), `pg::held_commit_past_a_limit_rounded_up` (after a given commit of 1.666999667 s, `Writer::with_commit_times`, the held attempt gives 15.003 s, 3 × the 5.001 s of both timers), `pg::governor_row_carries_the_commit_limit`.

<a id="move-order"></a>**The order of cursor moves.** From v0.2 the value of a cursor depends on the order of its moves. The live `pos` of a relay is set at the start of a gap and cleared when a recovery answers the gap ([collect.md#live](collect.md#live)), so a clear that passes a later set loses the start of a gap. One rule holds from the report of the actor to the commit: the changes of one cursor column are written in the order in which they were reported. Each stage keeps it:

1. **The report.** An actor reports the final rows that move one cursor in the order in which it ended their sessions, and collect reads them in that order. A cursor move is a part of its final row. A relay has one actor at a time ([collect.md#live](collect.md#live)).
2. **The two waits.** collect holds a final row until W covers its `ended` ([collect.md#live](collect.md#live)), and the writer holds it for the cold rows of its relay ([below](#cold-wait)). At both waits a row goes on only after every row reported before it that moves the same cursor, also when its own wait is over. This is not the order of `ended`: the pause limit ends a live session in the past, so a row reported later can have the earlier `ended`.
3. **The epoch.** A later change of a column replaces an earlier one of the same epoch.
4. **The chain.** One chain is in flight. An epoch that failed is sent again unchanged, and the next epoch waits for it. So epochs commit in the order of their seals.
5. **Outside the epoch transaction,** two statements write a live `pos`. The `pos` statement of a start ([collect.md#live](collect.md#live)) runs between epochs: after the last epoch of the stop, or of the pause for an upgrade, is acknowledged, and before the first row of the run. No final row is held then: a clean stop and the pause close every session ([collect.md#start-stop-crash](collect.md#start-stop-crash)), so they write every cold row and every held row first. `reconcile` moves a live `pos` only back, to W when it is above W (to no position while collect has no `batch` row: nothing was acknowledged, and no gap is asked), and only from the value it read; a move that collect made since then stays.

So the committed value of a cursor column is always the last change of an unbroken first part of what was reported for it. A crash can lose the last changes, never one in the middle; [collect.md#live](collect.md#live) says what a lost last change of the live `pos` costs. Tests: `chain::cursor_move_to_null`, `admit::final_rows_keep_order`, `chain::held_moves_keep_order`, `chain::moves_never_go_back`.

**Hot and cold months.** Each partition an epoch touches adds a part per table. At most 6 months are **hot**: the current month, the previous month, and at most 4 months of history windows ([collect.md#scheduler](collect.md#scheduler)). All other months are **cold**: their rows wait in a buffer and go out at 8,192 rows or after 300 s, at most 4 cold parts per epoch, oldest first (the buffer whose first row came first; a tie by month). The first row of a month that goes into the open epoch while the month is hot takes the buffer of that month with it, and an epoch sealed while a month is hot takes its buffer too. So no sighting goes out before its body, also when a month is hot for only part of an epoch. The cold buffer has two quotas: 512 MB in total (or 1/8 of the rest, [#permits](#permits)) and per relay 1/8 of the total, at least 2 MiB (four events of the largest size) and at most 32 MB. A relay over its quota is not read until its rows go out; a pause over 10 s in 60 s ends its live session and its gap returns as `req` ([collect.md#live](collect.md#live)). In the same epoch transaction its live cursor gets `pinned` = the receive time of its oldest unconfirmed row, so after a crash only that relay resumes from there. Why: a relay can serve valid events spread over 242 months (with the two overflow partitions); without these quotas one relay would stall the chain for everyone. Why a part of the total: a fixed 32 MB is above the whole total at `"6GB"` to `"11GB"` (28 to 30 MB), so one relay with old months would fill the total alone and stop history for every relay; at 1/8, eight such relays fill it only together (#1828). A cold row can wait up to 300 s before it is readable.

<a id="cold-quota"></a>**The total cold quota.** A row that enters a cold buffer moves its bytes from its permit to the cold quota. The writer publishes the cold bytes, per relay and in total, on a `watch` channel at each change, and collect acts on it at once. The governor does not read it: its 10 s tick is too slow for a memory bound. While the total is at its quota:

1. The history pool gives no new permit: the effective credit is 0. The governor's credit keeps its value, so history does not pay the 200 s climb again after the hold.
2. The cold buffers go out without waiting for 8,192 rows or 300 s, still at most 4 parts per epoch, oldest first.
3. A new cold row, live or history, keeps its permit until it is written; so does the row whose bytes would take the total past the quota, and the hold starts at it. So the pools bound what arrives after the quota, and the quota is never passed. A `neg` sighting of a fetched body ([collect.md#nip77](collect.md#nip77)) has no permit: in the hold it waits outside the total too (48 B for each relay that announced the body).

The hold ends when the total is below 3/4 of the quota (start value). `status history` names it. Why this way: the quota protects memory, so it acts before the next tick; history can be fetched again, so it stops first; live is given up last ([#give-up-order](#give-up-order)): a live row of a cold month still enters, under its live permit.

<a id="history-memory"></a>**The memory of history.** What history keeps in RAM for each id has one account, whatever the number of relays, against the last row of the collector share ([#permits](#permits)) less 1/8 of the rest, which is not of this account ("What the account does not count", below). Half of it is for the open windows, half for the lists of the sessions. A list leaves the account when its holder ends, on every path: also with a session that waits in the queue of an actor that stops.

| In the account | Bytes | Half |
|---|---|---|
| the loads of the open windows, and the two reads beside them | [collect.md#dedupe-map](collect.md#dedupe-map), "The memory left" | windows |
| the ids that history brought into an open window since its load | 64 B an id | windows |
| the ids above the 48 h part of the map, counted when the first window opens: more arrivals, or more ids in the live range ([collect.md#proven-ranges](collect.md#proven-ranges)), than expected; those of later count as the row above until no window is open | 64 B an id, at most 3/4 of the half | windows |
| the local set of a NIP-77 session until its last reconciliation ends, also while its socket dials again; that of a revisit from its read on | 40 B an id: the client of each piece reads the set in place | sessions |
| the wanted ids of a NIP-77 session, each while it is open or failed | 500 B an id (start value, from the live bytes of a heap profile, #2270). The session takes its first 500 ids (250 kB) at its start and keeps their bytes to its end, so each one can want some | sessions |
| a held `neg` sighting or gone record, until the spot checks pass | 48 B an id | sessions |
| the copies of a walk since its last spot check: `created_at` and a hash of the id | 16 B a copy, 0.8 MB taken at its start (100 pages × 500) | sessions |
| the `samples` rows of the spot checks of a session, until its final row | 64 B a row, at most 60 for a NIP-77 session, 5,060 for one whose need sample failed, and 40 for each 100 pages of a walk | sessions |

1. A window opens when it fits what is left to the windows, and never in what the sessions took past their half. Arrivals above their 48 h part never take the last quarter of the half (start value): history goes on in smaller windows.
2. Walks and NIP-77 sessions each have a part of the half of the sessions, so no method waits for the other. The walks have what the NIP-77 sessions leave, from a quarter to a half of it; the NIP-77 sessions have what the walks leave, from a half to three quarters.
3. A walk starts when its part has room for its 0.8 MB, a NIP-77 session when a quarter of its part stays free after its first bytes. One that is alone always starts, so a set larger than the part never stops history for good. A session is alone when no other one of its method and of its kind has its actor at work. A session that only waits for its bodies can do so for days, and it stops no other relay. The kinds are the sessions of history and the revisits ([collect.md#recent-walk](collect.md#recent-walk)): some revisit runs at nearly every step on an installation with many relays, and it must not keep a large set of history out for good, nor the reverse. A NIP-77 session that does not fit is passed by no other NIP-77 session in that step, so a large relay has its turn. The start that waits is one `info` line.
4. The wanted ids of a session take at most a fifth of what the other sessions leave of the part, and its first 500 in any case. So one relay that gives no body holds a fifth of the part, three hold a half and six three quarters; from there on NIP-77 sessions start one at a time. It is a part of the room of the session, which takes no piece past it ([collect.md#nip77](collect.md#nip77), "Pieces"): the session ends `no_credit` with the stretch of the pieces that it finished, and the next one starts right below.
5. A revisit takes its 0.8 MB, or its first 250 kB, before it asks the `COUNT` or reads its local set, and one that finds no room waits for the next step. Its set counts as it is read, and ends where the room ends: it holds a quarter of the part of the NIP-77 sessions at most, and the revisit asks the newest part of its window that the set covers.

Why no smaller parts: on the default machine the half of the sessions is about 60 MB. A quarter of it holds 19 walks at once, and 19 hosts at 18 requests a minute give 171,000 events a minute, more than `bandwidth` takes (120,000 of 2,500 B at 5 MB/s).

**The hold.** Once a second collect compares the account with its room, and its cgroup with its limit: `memory.current` less the page cache (`active_file` and `inactive_file` of `memory.stat`), which the kernel takes back before it ends a process, against `memory.max`. The governor does not read them: its 10 s tick is too slow for a memory bound, as for the [cold quota](#cold-quota). The hold starts when the memory reaches 7/8 of the limit, or when the half of the windows is full and the ids that history brought are a quarter of it or more. So the windows pass their half by at most a quarter, and each hold gives at least that quarter back: with fewer ids it would come again at once. A cgroup with no `memory.max` (`max`: a process outside a container) also holds other programs, so only the account counts there.

In the hold history gives back all that it can, and waits for no relay:

- The effective credit is 0, as in the hold of the cold quota: a session at work ends `no_credit` in its actor, and so does a revisit, which runs in no window. No session starts. The set of a revisit that is still being read takes no more room and is dropped.
- The next step of the plan, at most 30 s later, does the rest before it reads anything, as a read that fails must not keep the memory. First, a session that only waits for its bodies ends, also with a body request in flight: `no_credit`, or by what stopped it before (a refusal, a violation). The bodies of that request are stored, but its session is over: their `wanted` rows stay, so the sweep asks for them once more, at most 500 a relay. The map holds them as any copy of history ([collect.md#dedupe-map](collect.md#dedupe-map), "How long an id stays").
- Then the rows of the sweep that no request carries leave the fetch. They stay in `wanted`, and the first pass after the hold asks for them.
- Then every window closes, also one whose session still runs or whose final row the stage has still to send. The ids that history brought leave with their windows. The relay of a session that lost its window gets no other session before that one ends.

A session that lost its window claims only what it can still prove, as the map no longer knows what the store has there:

- **A walk** goes on. Its copies take the fallback read, and its spot checks need no window ([collect.md#spot-checks](collect.md#spot-checks)).
- **A NIP-77 session** wants no more ids, asks no id held elsewhere, and covers nothing. It ends `no_credit` when its reconciliation ends and waits for no body: the sweep has its rows.

The hold ends when no window is open and the memory is below 3/4 of the limit (the shares are start values). Neither a slow relay nor the number of arrivals decides that. While what is not of history holds 3/4 of the limit or more, the hold stays: history has nothing more to give, and with its half the process would come near the limit again. Live goes on. collect logs each change as a `governor` line of its own, whose reason names the memory; the line of the governor itself does not know the hold, and `status` shows the memory of collect beside its limit.

**What the account does not count.**

- **The need and have ids of a running reconciliation**, which its actor keeps to the last round. They stay inside a share of their own, 1/8 of the rest ([#neg-lists](#neg-lists)), so neither half counts on it: this account says how many sessions start, that share how many reconcile at once.
- **The open rows of the sweep**, which have a bound of their own ([collect.md#sweep-room](collect.md#sweep-room)). A hold gives back those that no request carries.
- **A read before its rows are counted**: one part of the set of a revisit, at most 4 at once, and the ids of one spot check whose session has no window. These last as long as the read, and only the cgroup sees them.

Why an account beside the cgroup: the cgroup says that the memory is short, not who holds it, and at its limit the kernel ends the process: 12 kills on staging, the last with 1.87 GB of anonymous memory (#2270). The page cache is under 20 MB in replay runs of that shape, so it ends no process. Tests: `memory::over_its_share_history_stops`, `memory::stays_inside_its_share`, `room::little_memory_for_the_sessions`, `room::slow_bodies_stop_no_other_relay`, `room::slow_walks_stop_no_nip77_relay`, `room::lists_leave_with_their_holder`, `room::local_set_counts_once`, `room::queued_session_leaves_with_its_actor`, `room::hold_ends_whatever_one_relay_does`, `room::step_in_a_hold_opens_nothing`, `room::hold_needs_no_read`, `room::hold_takes_the_rows_of_the_sweep`, `room::lost_window_waits_for_no_body`, `room::late_bodies_hold_by_window`, `asks::hold_keeps_a_violation`, `admit::late_body_leaves_no_session`, `memory::arrivals_hold_no_history`, `memory::set_of_a_revisit`, `memory::guard_case_table_of_the_account`, `memory::guard_case_table_of_the_cgroup`.

<a id="cold-wait"></a>**A session waits for its cold rows.** The final row of a session, the rows that go out only with it (its samples, its `transitions` and `retention` rows) and its cursor move (history, or from v0.2 the live `pos` of a live session or a recovery) wait in the writer while its relay has a cold row received before the session's `ended`. They go out in the first epoch after which the relay's oldest unwritten cold row (its `pinned`) is absent or received after `ended`, and never before an earlier held row that moves the same cursor ([the order of cursor moves](#move-order)). Why: a final row is coverage evidence. If it were acknowledged first, a crash would lose the cold rows while the row claims them, and no visit would ask them again. Until then the open row stands, and a crash closes it at the relay's `pinned` time as `interrupted` ([collect.md#start-stop-crash](collect.md#start-stop-crash)). Cost: a final row waits up to the 300 s flush (estimate); coverage reads see the session a few minutes later.

**Measured chain times** (development disk: a virtual disk on two SATA SSDs, not the named disk class; ClickHouse 26.8; fsync on; 2 s epochs; one INSERT per partition for 2 months of `events`, measured with 2 partitions per month, where the layout now has one; then `sightings` and `id_index` in parallel; a reader running; no `tags`, no `sessions`, no PostgreSQL step, no real sockets):

| Load (sightings/s + events/s) | Reached | Chain p50 / p95 / max | Parts max per partition |
|---|---|---|---|
| 100,000 + 5,000 | yes | 0.27 / 0.43 / 0.57 s | 11 |
| 300,000 + 20,000 (the need) | yes | 0.59 / 1.03 / 2.61 s | 14 |
| 1,000,000 + 20,000 | yes | 1.15 / 1.82 / 3.93 s | 18 |
| 2,000,000 + 20,000 | yes | 1.35 / 2.48 / 4.33 s | 21 |
| 3,000,000 + 20,000 | no: 2,750,000 + 18,300, lag 12.6 s after 2 min | 1.53 / 7.12 / 7.39 s | 31 |

In every step: 0 delayed and 0 rejected inserts; ClickHouse tracked memory at most 2.2 GB. The `events` INSERT gives most of the tail; with one partition per month it writes half the parts it wrote in the measurement, so these times are an upper bound (estimate). One 4 KiB fsync: p50 1.01 ms, p95 2.02 ms, p99.9 19.5 ms (measured; the design had assumed 5 ms). The chain is bound by parts and insert latency, not by rows: an epoch of 10 rows costs almost as much as one of 100,000.

**The epoch length.** 2 s (`EPOCH_MIN`); not a configuration key. Only the governor makes it longer, up to 10 s: when the credit is already 0 and parts stay above 300, and when the measured chain needs a longer epoch to be calm (the chain floor, [#chain-floor](#chain-floor)). It never goes below 2 s.

**Disk stall.** On the development disk, a first run of 34 GB of buffered writes stalled every fsync for about 8 minutes (one fsync took 12 to 17 s), then recovered (measured). Bulk work must not build large dirty buffers: import runs in blocks of at most 1,000,000 rows and waits for the governor between blocks. Each insert of an import is synced, so a block leaves no dirty buffer behind; one import stream reaches about 30,000 events/s so (measured; [data.md#import](data.md#import)).

Tests: `chain::samples_with_final_row` (v0.3: a refused `sessions` leaves neither the final rows nor a sample; a refused `samples` leaves the final rows, and the journal row holds the samples), `chain::step_4_crash_repaired_at_start` (v0.3: collect killed before `sessions` is acknowledged, between `sessions` and `samples`, and after both: after the start repair every session is `interrupted` with no sample, or has its final status with every sample, and the journal is empty), `chain::start_repair_stopped_in_its_completion`, `chain::completion_stops_a_running_final_rows_insert` (v0.3: the `sessions` insert of the killed process still runs at the next start); `chain::by_arrival_never_skipped` (the other locators have more than 300 parts in a partition and skip; `by_arrival` holds a row for every body row of every acknowledged epoch, also after a page-cache loss; a client cursor over `sort=arrived_ms` misses no row); `chain::cold_total_holds_history` (v0.2: the total quota set to 64 MB, 40 replay relays serve 242 months by history and live: the cold bytes never pass the quota, no history permit is given while it holds, permits return below 3/4 of it, the buffers go out without the 300 s wait, and no live session ends while the live pool has room); `chain::cold_flush_and_session_order` (v0.2: a cold month goes out at 8,192 rows or after 300 s, oldest first; a final session row and its cursor move land only with the older cold rows of its relay; a crash before that leaves the open row, closed at `pinned`; sessions beyond data and cursors beyond acknowledged stay 0 over 200 random epochs with failures).

Release: v0.1 (chain, epoch), v0.2 (hot and cold months, quotas, derived deadline), v0.3 (the repair of the derived tables after an unclean stop of the engine or the host; collect's `checks` rows in step 3; `samples` in step 4), v0.4 (`by_arrival` in step 2; the number of an epoch). The fsync policy is settled with the physical layout at the tag `0.1.0`; frozen at v1.0.

Open: the chain with 6 hot months, cold parts, `tags`, `sessions` and the PostgreSQL step, and the p95 at the need (1.03 s against 1.0 s), wait for the load test with real sockets (v0.2), for the write path study before the fsync policy is settled (a `Study:` issue of v1.0, [../../ROADMAP.md#studies](../../ROADMAP.md#studies)), and for the disk class run of v1.0.

<a id="governor"></a>
## The governor

The governor is one loop inside collect, every 10 s. It reads the engine, not the processes, so every role sees the same truth, also when the load comes from an import started by hand. It sets the history credit, the epoch length, the live state and the go-ahead for bulk work. It writes the result in the `governor` row in PostgreSQL every tick; maintain and the import read that row before each block, and treat a row older than 30 s as "no go-ahead". One exception: when no session holds the collect lock ([data.md#postgresql](data.md#postgresql); `pg_locks`), no live collection is there to protect, so the job runs one governor tick itself before each block and goes ahead by its result: the disk guards and the parts limit hold the same. The job gives that tick the `disk_free_min` of the configuration file that collect runs with (`governor::go_ahead(store, disk_free_min)`), never a guessed value. A command run by hand takes it from the file of `-c`, as `backup verify` does, and without it is refused ([cli.md#rebuild](cli.md#rebuild)). `prune` takes it from the engine refusal of the record tables, which maintain writes from that value at its tick ([#disk](#disk)) and which the room check of a rewrite reads already. An engine on which no maintain has written the refusal reads 0: then the tick has no disk guard, and the room checks only that the partition fits in the free space. The tick has no writer, no collect and no history pool: L 0, credit 0 and cap 0, and its row has no `collect` key ([#status](#status)). So no alert rule reads that credit as collect's ([#alerts](#alerts), `HistoryCreditZero`), and the bottleneck of `status` reads it only while the `collect` part is fresh ([#status](#status), "The bottleneck"). A test that writes the row as collect's holds the collect lock while it does (`Store::collect_lock`), as collect does; with no session on the lock the go-ahead is the tick, and the row is not read. So an import into an installation with collect stopped runs ([../EXIT.md#v0.4](../EXIT.md#v0.4) row 3).

Where every kind of the file is `skip`, no collect runs ([config.md#questions](config.md#questions)). maintain then runs the tick of a job at each of its own ticks, so `status` and the rules of the disk have their row; while a session holds the collect lock, it writes none.

**Inputs, every 10 s:**

| Signal | Source | Meaning |
|---|---|---|
| P | `SELECT max(c) FROM (SELECT count() c FROM system.parts WHERE active AND database = 'bigbrotr' GROUP BY table, partition)` | most active parts in one partition |
| M | `system.metrics`: `BackgroundMergesAndMutationsPoolTask` / `BackgroundMergesAndMutationsPoolSize` | merge pool use, 0 to 1 |
| L | the writer: the longer of the median chain time of the epochs acknowledged in the last tick and the age of the chain in flight at the tick, / epoch length; 0 when no epoch ended and no chain is in flight | how much of the epoch the chain uses |
| delayed, rejected | `system.events`: `DelayedInserts`, `RejectedInserts`; rejected adds the count of the error `NOT_ENOUGH_SPACE` with `remote = 0` in `system.errors` (a missing row means 0). Why: `RejectedInserts` counts only a refusal for too many parts; an insert refused for free disk (code 243, [#disk](#disk)) leaves it as it was and adds 1 to that error count, once per insert (measured on 26.8.59, #1936). Both are counts of the server, so a refusal in another database counts too. The governor keeps the last value and uses the difference; after a server restart (a lower `uptime()`, or a value below the last one) the new value | the engine's own defences fired |
| disk | `system.disks`: lowest free space of the policy, against the thresholds of [#disk](#disk); with `"auto"` the thresholds are recomputed in the same tick from the partition sizes in `system.parts` | [#disk](#disk) |
| wanted | PostgreSQL: the sum of `n` in `wanted_count`, never a count of the rows but at the first tick of a collect ([data.md#wanted-count](data.md#wanted-count)) | ids waiting for a body; above the bound of [#wanted-share](#wanted-share) no new NIP-77 session starts |

The writer sends the chain time of each epoch at its acknowledgement, and publishes the time at which the chain took the epoch in flight (none after the acknowledgement). In a disk stall no part is written and no insert is delayed, so P and the delayed inserts stay calm and only the age of the stuck chain shows it, at the first tick at which the chain is older than half an epoch. The age, not the time since the last acknowledgement, because at an 8 or 10 s epoch a healthy chain can end no epoch inside a 10 s tick. With no chain in flight nothing waits on the disk, so L is 0: an idle writer, and the governor tick of a job while collect is stopped, which no writer feeds, read L = 0. No signal from the engine is no proof of calm, so an engine that cannot be read halves the credit and holds new NIP-77 sessions ([#neg](#neg)), and before its first read the governor writes no row (an absent or old row is no go-ahead).

These names were read on ClickHouse 26.8 in the engine probe. The cold quota is not a signal: it acts at once, outside the tick ([#cold-quota](#cold-quota)).

<a id="chain-floor"></a>**The epoch follows the chain.** The governor keeps the chain times of the last 30 acknowledged epochs (start value: 1 min at the 2 s epoch). The chain floor is 5 × their p95 (nearest rank), between 2 s and 10 s, and 2 s before the 20th time: with fewer, the p95 is the slowest one, and one slow chain at a start (a cold cache) would hold a long epoch; from 20 on, the slowest one alone does not move it. The epoch is never below the floor: each tick first raises a shorter epoch to it, in every branch of the rule, and a calm tick halves a longer epoch only down to it. L divides by that epoch, so a chain that takes a fixed time takes at most 1/5 of its epoch for 95% of the chains: L 0.2, under the calm 0.25. Why: the chain is bound by fsync and insert latency, not by rows ([#epoch](#epoch): an epoch of 10 rows costs almost as much as one of 100,000), so on a disk where the chain alone takes 0.5 s or more, L is 0.25 or more at the 2 s epoch whatever the load, no tick is calm, and history, audit, maintain and import never start; staging on the development host saw a chain of 29 s (#1800). Why the p95 and not the median that L reads: the floor must hold for nearly every chain, or the next slow one makes the tick a dead band again. The cost is live latency, which the epoch delays: a p95 chain of 0.6 s gives a 3 s epoch, and above a p95 of 1 s the epoch passes 5 s, so the live p95 passes the 5 s of `LiveLagHigh` ([#alerts](#alerts)), which then names the slow disk. Above a p95 of 2 s the floor is 10 s, and such a disk stays out of calm. Tests: `governor::chain_floor_cases` (the p95, the 20 times and the bounds), `governor::epoch_never_below_the_chain_floor` (each branch of the rule), `governor::slow_chain_lets_bulk_start` (the epochs of a real chain, each with a given chain time of 0.8 s: at the 2 s epoch no tick of 50 epochs was calm; with the floor the epoch grows to 4 s from the 20th, the chain opens its next epoch at that length, and a calm tick gives `may_start`).

**The rule, in order of evaluation** (`crates/store/src/governor.rs`, a pure function tested with case tables, without engines):

```rust
pub fn decide(s: &Signals, now: &State, max: u64, wanted_max: u64, g: &Guards) -> State {
    let neg = if s.wanted > wanted_max { Neg::Hold } else { Neg::MayStart }; // above the bound new NIP-77
    let now = &State { neg, ..now.with_epoch(now.epoch.max(s.chain_floor)) }; // sessions wait, not the credit
                                                                     // ([#neg](#neg)); never below the chain floor
    let disk = g.disk(s.disk_free, now.disk);                        // None, History or Collection; a guard is
                                                                     // left only 1/15 of disk_free_min above it (#disk)
    if disk == Disk::Collection {                                    // close every live subscription
        return State { credit: 0, live: Live::Closed, bulk: Bulk::Stop, disk, ..*now };
    }
    let live = if disk == Disk::History { Live::NoOtherClosed } else { Live::Reading }; // past the history guard the
    let now = &State { live, disk, ..*now };                         // relays above the seen-on-no-other value close first
    if s.parts > 600 || disk == Disk::History {                      // hard stop for history and bulk work
        return now.with_credit(0).with_bulk(Bulk::Pause);
    }
    let hot = s.parts > 300 || s.merge_pool > 0.9 || s.chain_ratio > 0.5
        || s.delayed_inserts > 0;
    if hot {                                                         // halve; below 1% of max is 0, and bulk pauses
        let c = now.credit / 2;
        return if c < max / 100 { now.with_credit(0).with_bulk(Bulk::Pause) } else { now.with_credit(c) };
    }
    let calm = s.parts < 150 && s.merge_pool < 0.7 && s.chain_ratio < 0.25;
    if calm {
        if now.epoch > s.chain_floor { return now.with_epoch((now.epoch / 2).max(s.chain_floor)); } // live first
        return now.with_credit((now.credit + max / 20).min(max)).with_bulk(Bulk::MayStart);
    }
    *now                                                             // dead band
}
```

The caller remembers the previous tick: when the credit is 0 and P > 300 for two ticks in a row, it doubles the epoch, up to 10 s.

`live` has three values. `reading`: every live subscription is read. `no_other_closed`: the relays whose seen-on-no-other share ([below](#seen-on-no-other)) is above the `SeenOnNoOtherHigh` value ([#alerts](#alerts)) get `CLOSE` for their live subscription; the others are read. `closed`: every live subscription gets `CLOSE`; the sockets stay open with their pings. A closed subscription ends its session at that instant, and on resume each relay subscribes again and asks its gap as `req` ([collect.md#live](collect.md#live)). The same per-relay `CLOSE` serves the no-thrash rule (rule 3 of [collect.md#live](collect.md#live), which says which passes of the live pause limit count): a relay with 3 such passes in 1 h is closed for 1 h, whatever the governor state.

<a id="seen-on-no-other"></a>**Seen on no other.** The share of the bodies that a live event made new and that no other relay gave. One definition for `no_other_closed`, `SeenOnNoOtherHigh` and `relay_status.seen_on_no_other` ([data.md#postgresql](data.md#postgresql)): of the bodies that a live copy made new in the last 24 h, the share whose first copy came on this relay's live subscription and of which no other relay gave a copy, by any method, in that time. collect counts it in admission, in hourly buckets, on a sample: the ids whose hash under a key of the process falls in 1 of 64. While the sample holds fewer than 1,000 ids in all (after a start: about 30 min at 3 M new events a day), no relay has a share: `no_other_closed` closes none, `SeenOnNoOtherHigh` does not start and `seen_on_no_other` is NULL. An alert that fires then ends only when the sample covers the 24 h: a younger one says "not known yet", an older one "too few new bodies for a share", so the flood is over. For this, collect writes the key `no_other` into its part of the `governor` row: `since_ms`, since when the sample counts (it is new at each start and after each pause), and `enough`, whether it holds the 1,000 ids. Only a relay with a running actor has a share: the next tick of collect sets it to NULL in the row of any other, also of one that left while collect was down, so a share of before a `relay block` starts no alert after `relay unblock`. The alert reads the shares only while the part of collect is fresh and says `enough`, and only of the relays that collect asks: `active`, and of the list when `[collect] relays` is one. A relay whose `refused_daily` is true and that has no share, while the sample holds the 1,000 ids, counts as asked no more: the 403 rule dropped its actor ([collect.md#backoff](collect.md#backoff), rule 7) and can hold its host for weeks. The alert ends when no known share is above 25% and the share of the relay that it names is known, or collect asks that relay no more; while another known share is above, it goes on, with its `since`, and names the relay with the highest share. So `relay block` ends it at the next evaluation of maintain, also while the sample is new or collect is down. Why: the key and the buckets are new at each start, and a share of a few ids is noise; at 1,000 ids the standard error at 25% is 1.4 points, and a flood of 500 events/s alone fills the sample in about 2 min. Why only this relay: past the history guard, history adds no rows, and closing a relay saves only the bodies that no other relay gives. Measured on staging on 2026-12-17 (124 relays, 929,749 bodies that live copies made new in 24 h): counted by the first copy, two relays held 33.7% and 28.1%, both above 25%, while 7.6% and 4.4% came from them alone, and no relay held more than 7.6% alone. Why live only: a relay whose history was walked in the last 24 h would pass 25% with no live flood, and its history bodies would hide a live flooder. The recovery `req` that follows a live session ended by the pause limit is not counted: it asks one page per such end, and the no-thrash rule bounds the ends of a relay above its token bucket (3 in 1 h, then closed for 1 h). Why a sample: the exact count needs the first relay of each id of the 48 h map, 4 to 8 B more per entry by layout (today `dedupe::Entry` is 24 B at an alignment of 8, so a `u32` more makes it 32 B, and 64 B with its key): 24 to 48 MB at 3 M new events a day, 80 to 160 MB at 10 M, and every number of [config.md#shares](config.md#shares) moves. The sample holds 1 in 64 of the ids that the map holds, each under 64 B, so under 1 B per map entry, inside the 64 B start value of a map entry (the pair is 56 B): it has no cap of its own, and it grows only with the map. At 10 M new events a day it holds about 156,000 ids, about 5 MB, and on the same staging day it gave every share within 0.2 points of the exact one (14,673 sampled ids). The key keeps a relay from choosing ids outside the sample. Limits: two URLs that send the same flood count as two relays, and neither is alone; one operator with two paths on one host is one relay from the alias test of v0.5 ([census.md#alias-test](census.md#alias-test)), and the threat model has one hostile relay ([security.md#threat-model](security.md#threat-model)). A hostile operator that also publishes its flood to an open public relay that the installation reads makes neither relay alone, so nothing closes; the rate limit of that public relay then bounds the flood.

`bulk` has three values. `may_start`: bulk work may start its next block. `pause`: the running block finishes and the next one waits. `stop`: the same as `pause` for bulk work; it is set while the collection guard holds. `bulk` goes back to `may_start` only on a calm tick at the epoch of the chain floor. Work that frees disk space has its own rule under the disk guards ([#disk](#disk)).

<a id="neg"></a>`neg` has two values. `may_start`: collect may start new NIP-77 sessions. `hold`: it starts none, and a running one adds no `wanted` row: it is cut at its first piece with an id to fetch ([collect.md#wanted-room](collect.md#wanted-room)): one session of a large relay can name more ids than the table has room for. The governor of collect gives `neg` to its history scheduler and its admission stage at each tick, `hold` at a tick that gives no state. `neg` is `hold` while `wanted` has more rows than the bound of [#wanted-share](#wanted-share) (`Governor::with_wanted_max`, at most `governor::WANTED_MAX`), after a start until the first read, and after a tick that cannot read the engines. The bound holds only the work that adds `wanted` rows. The body fetch that removes them takes its history permits as every request does, so the credit follows the engine alone. Why not halve the credit: the fetch takes its permits from the same credit, so a credit that `wanted` lowered also stopped the fetch that lowers `wanted`, and at credit 0 history stopped for good (staging, #1783: credit 0 for 3 h at 5,274,600 rows). A change of `neg` is a change of the state with its reason (`wanted 5274600 > 5000000: no new NIP-77 session`); the `governor` row keeps `wanted`, the reason and the bound (`stages.store.wanted_max`), which `status` prints and judges by, and no column of its own. The tick of a job while collect is stopped keeps the bound of the row, as it does not know the configuration of collect. Tests: `governor::wanted_holds_nip77_not_the_credit` (the case table of `decide`), `governor::wanted_above_the_bound_holds_nip77` (the `wanted` rows by SQL, a lowered bound), `governor::wanted_counts_read_no_row_of_the_table` (a bound of 1,000,000, at it and one row above), `neg::wanted_above_the_bound` (collect: no NIP-77 session starts before `may_start`, and the sweep brings `wanted` below the bound, [collect.md#sweep](collect.md#sweep)).

<a id="history-start"></a>**When history starts.** The history scheduler steps every 30 s ([collect.md#relays](collect.md#relays)), and at once when it may start what it could not before: when the credit rises from 0 (the first credit after a start, or the end of a cold hold, [#cold-quota](#cold-quota)), and when `neg` goes to `may_start`. The credit is set before the scheduler is woken, so its step finds both. A change that comes during a step gives one more step; after a stop no step starts, and with `since = "none"`, when history asks nothing, no change gives one. Why: the first step of a start comes before the first tick, at credit 0, so history stood still until the next one, 30 s later. Tests: `flow::history_is_woken_when_it_may_start_more` (each change of the credit and of `neg`), `credit::starts_at_its_first_credit` (a step only every hour: the credit starts the walks, then `may_start` the NIP-77 sessions), `credit::credit_during_a_step_gives_the_next`, `credit::no_step_after_the_stop`, `credit::no_step_with_history_off`.

<a id="wanted-share"></a>**`wanted` and the PostgreSQL share.** A row takes about 180 B with its primary key (staging: 3,605,021 rows in 616 MiB). The bound on `wanted` is the rows that the PostgreSQL share holds, share ÷ 180 B, at most 5,000,000; the cap of one relay is a fifth of what the other relays leave of it: 0.2 × (bound − rows of the others). One function gives the bound and the cap of a relay alone (`WantedRows::of`, `config/derived.rs`), one the cap beside others (`share::cap`):

| `memory` ([config.md#shares](config.md#shares)) | bound | cap of a relay alone |
|---|---|---|
| `"6GB"` | 642,086 | 128,417 |
| `"9GB"` | 1,142,086 | 228,417 |
| `"16GB"` | 2,308,752 | 461,750 |
| `"64GB"` | 5,000,000 | 1,000,000 |

So relays at their cap never fill the table, however many they are: each leaves the others 0.8 of what it found, 33% of the bound after five and 11% after ten. With a fifth of the whole bound for each, five relays at their cap took all of it, `neg` went to `hold`, and no relay started a NIP-77 session: 82% of the time on staging (2026-12-23, 01:13 to 03:51 UTC). The rows of every relay count, also of one that walks pages now or has no actor: collect counts all relays at its first step, then those with rows and the NIP-77 ones. The cap of a relay that others joined later can fall below the rows that it has: it adds none until they go down. A relay starts a NIP-77 session while it has fewer rows than half of its cap and the others leave at least a tenth of the bound: with less room a session compares a whole window for a few rows. `neg` holds the sessions of all relays only above the bound, which the caps alone never reach: rows that were there before the bound was lowered can. The need ids that wait for PostgreSQL count as rows ([collect.md#wanted-room](collect.md#wanted-room)). Tests: `share::relays_at_their_cap_leave_room`, `sweep::relays_at_their_cap_leave_room_for_another` (five relays that announce ids nobody has, each at its cap: the session of a sixth ends `ok`, and `neg` never holds), `sweep::rows_from_before_a_start_count` (4,900 of 5,000 rows of a paged relay, from before the start: a NIP-77 relay starts no session until they go).

Why the share: at 5,000,000 rows the table takes about 900 MB, more than the share of a `memory` below 32 GB. Staging, with 205 MB, ran at 3.6 M rows, and one insert of the need ids of a session took over 100 s (2026-12-22, #2507). The share also holds other tables, and a delete leaves dead rows until the next `VACUUM`, so no statement that runs again and again may read the table: the numbers of rows come from `wanted_count` ([data.md#wanted-count](data.md#wanted-count)), the sweep reads pages of 8,000 rows in key order ([collect.md#sweep](collect.md#sweep)), and every other statement finds its rows by the primary key. What grows with the table is the cost of a key: the ids are random, so each key needs a page of the primary key and a page of the table, which come from the disk once the share does not hold them. Measured on a PostgreSQL with the limits of staging (205 MB, `shared_buffers` 32 MB, so a bound of about 1.1 M rows), one statement at a time, on a disk that other work kept busy:

| `wanted` rows | size | insert of 10,000 ids | delete of 500 keys |
|---|---|---|---|
| 600,000 | 82 MiB | 0.52 s | 1.6 ms |
| 1,200,000 | 164 MiB | 0.36 s | 13 ms |
| 2,500,000 | 342 MiB | 0.66 s | 10 ms |
| 5,000,000 | 684 MiB | 3.4 to 7.1 s | 109 to 206 ms |

These tables were loaded in one go and are denser than one that collect fills: 143 B a row.

- **Credit law.** Up by 5% of the cap per calm tick, down by half per hot tick, a dead band between the thresholds (150 and 300 parts, 0.7 and 0.9 of merges, 0.25 and 0.5 of the epoch). From the cap to 0 in about 7 ticks; from 0 to the cap in 20 ticks (200 s). Fast down and slow up, like TCP congestion control; the sawtooth is intended.
- **Epoch return.** On calm ticks the epoch first halves back to the chain floor, 2 s on a fast disk; only then does the credit rise. Live latency is given back before history.
- **Constants.** The thresholds and the 10 s tick are constants in the code (start values until the v0.2 load test), changed only by a release that passes the load test again. Every installation behaves the same way, so a problem can be reproduced.
- At the measured need (300,000 sightings/s + 20,000 events/s), L is about 0.30 (chain p50 0.59 s, measured): the dead band. ClickHouse's own limits (delayed inserts from 1,000 parts, refusal at 3,000) are the last guard, never the control.

Release: v0.2 (the governor, the credit law, the epoch rule), v0.3 (the bulk go-ahead for import and maintain, the monthly transfer), v0.4 (the tick of a job while no session holds the collect lock).

<a id="give-up-order"></a>
### Give-up order

Under pressure, work is given up always in the same order: first what can be fetched again later without loss, last what never comes back. History of a past month can be fetched tomorrow; the arrival milliseconds of a live event cannot.

| Step | What gives way | Mechanism | Who |
|---|---|---|---|
| 1 | history backlog | the credit halves; audit requests get permits before backlog | governor, scheduler |
| 2 | audit | at credit 0 the hourly audit also stops; its sessions close `no_credit` | governor |
| 3 | import, rebuilds, compaction, statistics jobs | the current block (one INSERT of at most 1,000,000 rows, or one partition) finishes; the next waits for `bulk = may_start`; they start only on a calm tick, one at a time | import, maintain |
| 4 | epoch length | doubles up to 10 s: the same rows in fewer parts | writer, on the governor's order |
| 5 | live of the relays above the seen-on-no-other value | past the history guard their live subscriptions close; they recover as `req` when history resumes | governor (disk) |
| 6 | live of every relay | past the collection guard every live subscription closes; on resume each relay asks its gap from the start of its oldest gap that no recovery answered − 120 s as `req` ([collect.md#live](collect.md#live)) | governor (disk) |

The memory of collect follows the same order inside step 1: the sessions of history end first, then its windows close, and live gives up nothing for it ([#history-memory](#history-memory)).

Why step 5: one relay inside its own rate cap can send 500 events/s, about 21 GB a day at 481 B per event (estimate, [data.md#kind-groups](data.md#kind-groups)), several times a whole installation's daily growth. Without step 5 that relay fills the disk to the collection guard, and every other relay loses its live arrival times for the flood of one. With step 5 the flooding relay gives way first; nothing is dropped, it returns as `req`. The person still decides whether to block it (`SeenOnNoOtherHigh`).

Even at step 6 nothing confirmed is lost, and no session claims the time it did not read. Import cannot make the live epoch longer: it pauses at step 3 before step 4 is reached by its load. A live pause that the engine causes (ClickHouse down, permits used up) follows the pause rule of [collect.md#live](collect.md#live), not this table.

**Worked example** (server, cap 1 GB, so +5% = +50 MB per tick; an import with 4 streams starts at tick 0; invented numbers that follow the rule):

| Tick | P | M | L | Rule | Credit after | Epoch | Import |
|---|---|---|---|---|---|---|---|
| 0 | 92 | 0.41 | 0.17 | calm, already at cap | 1.00 GB | 2 s | starts |
| 1–2 | 164–238 | 0.66–0.84 | 0.19–0.22 | dead band | 1.00 GB | 2 s | runs |
| 3 | 312 | 0.93 | 0.26 | hot: ÷ 2 | 500 MB | 2 s | runs |
| 4–8 | 356–452 | 0.95–0.98 | 0.30–0.36 | hot: ÷ 2 each | 16 MB | 2 s | runs |
| 9 | 461 | 0.98 | 0.37 | ÷ 2 = 8 MB < 1%: 0 | 0 | 2 s | pauses between blocks |
| 10 | 433 | 0.97 | 0.31 | credit 0, P > 300, 2nd tick: epoch × 2 | 0 | 4 s | paused |
| 11 | 362 | 0.93 | 0.22 | same | 0 | 8 s | paused |
| 12–14 | 288–163 | 0.88–0.72 | 0.12–0.09 | dead band | 0 | 8 s | paused |
| 15 | 141 | 0.67 | 0.09 | calm: epoch ÷ 2 first | 0 | 4 s | paused |
| 16 | 128 | 0.61 | 0.14 | calm: epoch ÷ 2 | 0 | 2 s | paused |
| 17 | 119 | 0.58 | 0.16 | calm: + 50 MB | 50 MB | 2 s | resumes |

The credit slows only history; the import pushed P on its own until step 3 paused it. For about 50 s live lag rose toward 8 s (the alert waits 5 minutes).

```
10:40:30 governor credit 500 MB (halve: parts 312 > 300, merges 0.93 > 0.9)
10:41:30 governor credit 0 (halve below 1% of max) · import paused between blocks
10:41:40 governor epoch 4 s (credit 0 and parts 433 > 300 for 2 ticks)
10:42:30 governor epoch 4 s (calm: parts 141, merges 0.67, chain 0.09)
10:42:50 governor credit 50 MB (+5%) · import resumes
```

One log line only when something changes, with the condition that caused it. `bigbrotr status history` explains the current value ([cli.md](cli.md)).

**Bandwidth.** `bandwidth` caps the bytes received for history and audit, measured on the sockets. Live has no cap: slowing live would make arrival times false. One budget per process holds the cap: it fills at `bandwidth` bytes per second, holds at most 1 s of them, and is empty at the start. A history or audit request (a `REQ` page, a `COUNT`, a `NEG-OPEN` or `NEG-MSG`, a request by ids) goes out only when it has taken its first take from the budget: the bytes that its history permit reserves for the answer, at most 1 s of `bandwidth`. Why the cap: a `REQ` page reserves 500 × 2,500 B = 1.25 MB and a `NEG-MSG` up to 2 MiB, more than the budget holds at `"1MB/s"`, so without it such a request would never go out. The bytes read beyond the first take are taken from the budget as they come; a history socket with no budget left is not read until the budget fills again, and that wait is not silence. Every take waits in one queue, first in, first out, so small takes (requests by ids, small `NEG-MSG`) cannot keep a large one waiting for ever. What an answer did not use returns at its end. So from the start, the bytes read for history up to any instant t stay within `bandwidth` × t. A later span [a, b] stays within `bandwidth` × (b − a), plus what the budget held at a (at most 1 s of `bandwidth`), plus the first takes of the requests in flight at a (at most 1 s of `bandwidth` each): a full budget can go out at once, and a first take is paid before its answer is read, so after a stall of the line the answers of the requests sent in it can come at once. The cap holds without dropping anything. `bandwidth = "0"` sets no budget.

<a id="transfer"></a>**Monthly transfer.** `transfer_per_month` counts all bytes, live included, per calendar month in UTC. This is the one formula of the daily history quota:

```
quota of the day = (cap − bytes used this month) ÷ days left, today included − live bytes of the last 24 h
```

The expected live traffic of the rest of the month is the live bytes of the last 24 h times the days left, so the formula is the same as (cap − used − expected live) ÷ days left. When the day's quota runs out: credit 0 until 00:00 UTC; open history sessions close as `no_credit`. Live is never cut. If live alone exceeds the cap, `config check` warns before the start and `status` repeats it. `status history` says when history goes on, at the live bytes of the last two days: at 00:00 UTC when the next day has a quota; else on the 1st of the next month, because the cap is reached or live alone uses what it leaves; with live above what a day of a new month gives, no time. A pause for other reasons does not burn the quota; it is used later. Example, with the traffic model of [deploy.md#sizing](deploy.md#sizing) (live traffic = events × r × 2,500 B; r = 9.69 copies per event, one per canonical relay, because aliases are never connected; measured on the test corpus): at 10 M events per day live alone is about 7.4 TB in a month of 30.4 days on a server (estimate); a user who sets 500 GB must ask relays for fewer kinds.

The `governor` row holds: time, credit, cap, epoch length, `live` (`reading`, `no_other_closed`, `closed`), `bulk` (`may_start`, `pause`, `stop`), the disk guard (`none`, `history`, `collection`), P, M, L, delayed, rejected, disk free, wanted and its bound, and the reason of the last change ([data.md#postgresql](data.md#postgresql)).

Tests: `governor::decide` (case tables), `governor::no_other_closes_first` (past the history guard only the relays above the value close; at the collection guard all close; while the sample holds fewer than 1,000 ids none closes for its share).

Release: v0.2 (governor, credit, epoch rule, the live states), v0.3 (bulk go-ahead for import and maintain, monthly transfer, the seen-on-no-other step).

Open: credit settling (within 25% in 5 min) is checked by load test row 3.

<a id="disk"></a>
## Disk thresholds

One key, `disk_free_min`, sets four thresholds: the engine refusal at × 1, the collection guard at × 4/3, the history guard at × 5/3, and the alert floor at × 2 (start values). The fuller the disk, the more stops, in the give-up order. The engine refusal is the engine's own defence and must never fire.

**The default is computed.** `disk_free_min = "auto"` (the default, [config.md#resources](config.md#resources)) = max(10 GB, 1.2 × the largest partition of a record table) (start values; the query and the measured partition sizes are in [data.md#partitions](data.md#partitions)). The governor recomputes it at each tick (10 s) from `system.parts`, which it reads for P anyway, so the guards follow a month that the first history backfill grows by tens of GB in hours, on exactly the small disk that the guards protect. maintain computes it with the same function at its own tick and writes the engine setting when the value changed (`min_free_disk_bytes_to_perform_insert` on the record tables, with `ALTER TABLE … MODIFY SETTING`, which ClickHouse 26.8 applies per table, tested), so a change reaches the engine without a `migrate` run. A written size or percent overrides it (a percent sets `min_free_disk_ratio_to_perform_insert`). Why computed and absolute: what needs room is a merge, and a merge needs about the size of the parts it merges, bounded by the largest partition, not by the size of the disk. With `auto` the history guard sits at 2 × the largest partition, so compaction, which runs only above the history guard, always has room for one partition: an `OPTIMIZE FINAL` of a full-density month (196 GB, 13 parts) took 1.07 × the partition free at its peak and 1,985 s (`sightings`: 1.34 ×; maintain reserves 1.4 ×), and the old parts went 651 s after its end (measured, [data.md#compaction](data.md#compaction)). A percent idles terabytes on a large disk (15% of 8 TB is 1.2 TB) and is less than one busy month on a small one (15% of 250 GB is 37 GB). `config check` prints the value and where it comes from.

| Threshold | With `"auto"`, largest partition 150 GB (`disk_free_min` = 180 GB) | With `"15%"` | What stops | Resumes | What is lost |
|---|---|---|---|---|---|
| alert `DiskLow` | the 7-day growth reaches the history guard in less than 14 days, or free < 360 GB | free < 30% | nothing | — | nothing |
| history guard | < 300 GB | < 25% | credit 0: history, audit, import, rebuilds, compaction; live of the relays above the seen-on-no-other value closes | above 312 GB (300 + 12) | nothing: history is fetched later |
| collection guard | < 240 GB | < 20% | every live subscription closes; sockets stay open with pings | above 252 GB (240 + 12), within 60 s | arrival instants; events return as `req` by the recovery of each relay ([collect.md#live](collect.md#live)) |
| ClickHouse | < 180 GB | < 15% | the engine refuses inserts | by itself | nothing confirmed; `InsertRejected` fires |

In `bigbrotr.status/1` the thresholds are free-space values in bytes: `disk.refuse_bytes` (the engine refusal), `disk.collection_guard_bytes` (the collection guard), and `disk.history_guard_bytes` (the history guard), with `disk.days_to_history_guard` from the 7-day growth ([cli.md#status](cli.md#status)).

A guard resumes when free space is above it by 1/15 of `disk_free_min` (12 GB with 180 GB; 1 point with `"15%"`), so it does not flip at each merge.

**Time until the history guard: one rule.** Every estimate of the months or days left (`init`, `config check`, `status`, `DiskLow`) counts down to the history guard at the steady partition size, never to the floor of a new installation: with `auto`, 5/3 × max(10 GB, 1.2 × the largest month of the record at the rate in use). At 3 M events a day that month is 26 GB of bodies (31 days × 282 B per event, estimate), so the guard is 52 GB free ([deploy.md#disk-thresholds](deploy.md#disk-thresholds)). `init` and `config check` use the estimated rate ([#permits](#permits)); `status` and `DiskLow` use the growth of the last 7 days.

<a id="growth"></a>**The growth of the last 7 days.** Its source is the PostgreSQL table `disk_day` ([data.md#postgresql](data.md#postgresql)): at its first tick of each UTC day maintain writes the bytes on disk of the active parts of every ClickHouse table, record and derived, because both fill the disk that the guard watches. The growth is in bytes a day. It starts at the newest reading that is at least 7 days before the last one, and it is the bytes added between each two readings in a row over the time between them. Two readings between which the tables shrank are left out: a prune, `keep` or a compaction freed more than came in, and that says nothing of the days to come, so the days left are right also on the day after a prune. When the tables shrank between all of them, the growth is 0. The growth is not known (`null` in `bigbrotr.status/1`, and the growth rule of `DiskLow` does not hold) while the readings do not span 7 days, which is the first 7 to 8 days of an installation, and when the last reading is older than 2 days, because maintain does not tick. The table keeps the readings of 14 days. The read needs PostgreSQL alone, so `status` shows the growth while ClickHouse is down.

**Freeing space under the guards.** There is no automatic deletion except `keep` ([config.md#keep](config.md#keep)), off until the user writes it; the person decides how to free space (more disk, `bigbrotr prune`, fewer kinds; [cli.md](cli.md)). The guards must not block the way out:

- Dropping whole partitions (`prune --before`, `keep`) frees space at once. It runs under every guard, also the collection guard.
- A prune that rewrites (`prune` by import from v0.4, by kind, author or id from v0.5: a lightweight delete or an insert of the poorer copy, freed only when the partition merges) needs room for one partition; `prune --marked`, which lowers marked events, needs room only for the rows it writes ([data.md#marked-level](data.md#marked-level)). A prune that rewrites runs under the history guard, never under the collection guard: one partition at a time, smallest first, and only when free space minus the partition's size stays above the engine refusal threshold, so each rewrite returns space before the next starts.
- Compaction, rebuilds and imports stay stopped under both guards.

`bigbrotr status disk` lists the partitions that can be dropped now, with their sizes, and says which prune forms free space now and which only above the history guard ([cli.md#status](cli.md#status)).

Two facts of that screen that no guard needs, `tables_bytes` and `months`, stand in the `store` part of the governor row ([#status](#status)). "Other files" is the volume less the free space less `tables_bytes`, so ClickHouse's own logs and the parts that a merge has replaced are in it. `prune --before` names the month after the last of the oldest three; `before 2020` is every `created_at` before 2020, one partition.

```
01:02:10 alert DiskLow firing · history guard in 9 days at 6.1 GB/day · free 355 GB of 1.8 TB
03:31:40 governor credit 0 (disk free 299 GB < 300 GB, history guard) · history, audit, import stop
03:31:40 governor live closed on 2 relays above the seen-on-no-other value (wss://flood.example.net 61%)
07:31:20 governor live closed on 1,744 relays (disk free 239 GB < 240 GB, collection guard)
07:52:02 prune --before 2025-01 dropped 4 partitions · 148 GB freed
07:52:10 governor disk free 387 GB · live subscriptions open again · 1,744 relays fetch their gap as req
07:52:20 governor credit 50 MB (+5%) · history resumes
```

Tests: `disk::auto_value` (case table of partition sizes; a partition that grows within one tick moves the guards at the next tick), `governor::prune_under_history_guard` (rewrites run smallest first under the history guard, never under the collection guard; drops run under both).

Release: v0.2 (thresholds, a size or a percent), v0.3 (`"auto"` recomputed by the governor at each tick and written to the engine by maintain, the time-left rule and alert, drops under the guards with `prune --before`), v0.5 (rewriting prune forms under the history guard).

<a id="reader-limits"></a>
## Reads never slow the writer

Every read surface (read-only SQL and CLI reads, then the HTTP API, later the archive relay) uses the ClickHouse user `reader` with its own limits; an anonymous request of the HTTP API (v0.6) uses `reader_public`, with lower ones ([api.md#sql-limits](api.md#sql-limits)). The writer has no such limit. S is the ClickHouse share of `memory` ([config.md#shares](config.md#shares)).

| Rule | Value |
|---|---|
| threads per query | `max_threads = 4` (start value) |
| memory per query | `max_memory_usage` = min(4 GB, S / 4), at least 256 MiB (start values) |
| memory of all reader queries | `max_memory_usage_for_user` = S / 2, at least the memory per query (start value) |
| concurrent reader queries | `max_concurrent_queries_for_user` = the memory of all reader queries / 256 MiB, from 4 to 16 (start values); more wait in queue |
| memory of the anonymous queries (v0.6) | of `reader_public`: `max_memory_usage` = min(1 GB, S / 8), at least 256 MiB; `max_memory_usage_for_user` = S / 8, at least the memory per query (start values). With S / 2 of `reader` and S / 3 of a job statement the sum stays below S |
| CPU share | the `reads` workload gets `max_concurrent_threads` = max(1, cores / 2) CPU slots, and `reads_public` in it half of them, at least 1, with half of the operator's weight ([api.md#public-slots](api.md#public-slots); ClickHouse workload scheduling; start values) |
| budget per request | time, rows, memory ([api.md](api.md)) |
| feeds | latest of a kind and latest of an author read the lookup tables `by_time` and `by_author`, never a scan of `events` |
| monthly and weekly active authors | read from a table, never `uniqExact` over the record |
| exact counts | through the `bb.*` views, per partition, never one `count()` over a record table ([data.md](data.md)) |

Measured with the writer at 300,000 sightings/s + 20,000 events/s (development disk, reader threads 4, closed loop):

| Read | Writer keeps its rate | p99 at 32 clients | p99 at 128 clients |
|---|---|---|---|
| event by id | up to 128 clients | 37 ms | 184 ms |
| relays of an event | up to 128 clients | 34 ms | 494 ms |
| one tag, latest 100 | up to 128 clients | 24 ms | 126 ms |
| relay page (relay-first tables) | up to 128 clients | 40 ms | 188 ms |
| kind per day, 90 days | up to 128 clients | 73 ms | 373 ms |
| latest 100 of a kind, scan of `events` | **slows at 32 clients** (180,000 sightings/s) | 1,343 ms | 4,967 ms |
| monthly active authors by `uniqExact` | **slows at 32 clients** (210,000 sightings/s) | 929 ms | 3,957 ms |

The two heavy reads used 26 to 28 of 28 cores: the cause is CPU, not memory or disk. That is why feeds and active authors use tables, and why the reader has a CPU share.

**The limits follow the machine.** The cores are those that the `migrate` container sees (its cgroup and its CPU set). `migrate` computes S from its own file, the keys of `bigbrotr.toml` that set the share as the last `config env` wrote them ([config.md#reload](config.md#reload)): so the limits change with the memory limit of ClickHouse, at the `docker compose up -d` of an apply, and never at an `up` after an edit that was not applied. A `migrate` that a person runs in the `cli` computes S from `bigbrotr.toml` of now: with a change of the share that is not applied it writes the limits of the new share, `status` names the roles of that key as `not applied`, and the next `docker compose up -d` writes the limits again from the file of the service. The user step of `migrate` ([deploy.md#secrets](deploy.md#secrets)) writes the limits into the profiles `bb_reader` and `bb_public` and the workloads `reads` and `reads_public` at each start, also with nothing pending, after it made the users again, so a resize or a restore takes the new values at the next start. All are written at each start: the statements of the users have just given them the definition of the schema file ([data.md#global-objects](data.md#global-objects)). At `memory = "6GB"` (S = 2.39 GB) a query takes at most 597 MB and all reader queries 1.19 GB, 4 at a time; at `"24GB"` (S = 13.5 GB) 3.39 GB, 6.77 GB and 16; with 4 cores reads get 2 CPU slots, with 28 cores 14. The anonymous queries take at most 299 MB at `"6GB"`, and 1 GB each and 1.69 GB together at `"24GB"`; without the bound their 8 slots of 1 GB are over S at `"6GB"`. Why: at `"6GB"` two reader scans of 3 GB reached the server limit, and the next allocation could fail an INSERT of the writer. The profiles and the workloads are global on the engine. A start that gets no S from the binary (`restore`) writes no limit: they are those of the schema file again (4 GB per query, 16 queries, no limit of all reader queries, half the cores of the ClickHouse host; 1 GB per anonymous query, 8 queries, a quarter of the cores). `TempDb` runs no user step, so the test databases that migrate at once never write other values ([code.md#isolation](code.md#isolation)). Tests: `limits::limits_follow_the_share_and_the_cores` (the formulas, their bounds), `users::earlier_objects_take_the_file`, its case `limits_follow_the_machine` (S of `"6GB"` and `"24GB"`, 4 and 28 cores, on a ClickHouse server of its own).

<a id="jobs-limits"></a>**The jobs have limits too.** Every `INSERT … SELECT` and `SELECT` that `maintain` and the statistics jobs send through the bulk door (the ids `bulk:<database>:` of [data.md](data.md#compaction): rebuild, repair, scrub, the reads of `backup verify`; from v0.4 the statements of `crates/jobs`) runs in the workload `jobs`, under `all` after `reads`, with at most a quarter of the CPU slots, a memory limit of a third of the ClickHouse share per statement, and its `GROUP BY` and sort spilled to disk above a sixth (start values; `migrate` writes them from the share and the cores at each run, as the reader limits). A statement over its limit fails alone (code 241) and its job tries again at its next run, a statistics job at once with half of the slice ([statistics.md#slice-cut](statistics.md#slice-cut)); the writer keeps its memory. The door is the one path from `crates/jobs` to ClickHouse: `Store::job_query`, which gives a statement its id and the profile of the workload; `crates/jobs` holds no client of its own (a layer test). The statements that put the rows of a statistics job in place (`ATTACH PARTITION … FROM`, `REPLACE PARTITION`, `EXCHANGE TABLES`, and the drop and the create of `<table>_next`, [statistics.md#in-place](statistics.md#in-place)) go through the door too, for their id; they move parts and read no rows, so the memory limit does not bind them. `BACKUP`, `RESTORE` and the `OPTIMIZE` of compaction are not in this rule: the engine runs them outside the query (the backup threads, a merge), where the settings of the query do not reach. Measured: an `OPTIMIZE FINAL` sent with `max_memory_usage` 2 MB merged at a peak of 18.9 MB (`system.part_log`), while a `SELECT … GROUP BY` with the same limit failed with 241. A merge is bounded by the server's limit for merges and mutations, and compaction runs one `OPTIMIZE` at a time ([data.md#compaction](data.md#compaction)). Why the rule: one block of a job can be a whole partition, and the go-ahead of the governor between two blocks is its only brake; at the server limit the engine stops any query, an INSERT of the writer too (#2025: 2.83 GiB reached in a load test at the small machine).

Release: v0.3 (the `reader` user and its limits for `bigbrotr sql`; the workload `jobs`), v0.4 (the query core; the statements of the jobs crate in `jobs`).

Open: the CPU share and the concurrency cap are measured before v0.3; reads of `by_time` and `by_author` under load are not measured yet.

<a id="scenarios"></a>
## Stages per scenario

Five ways to load the same machine; which stage saturates first, and who reacts. Measured values are from the development disk; the rest are estimates on the reference machine (disk about 300 MB/s, line about 312 MB/s).

| Stage | A · live | B · `REQ` history | C · NIP-77 history | D · local import | E · rebuild |
|---|---|---|---|---|---|
| Producer | 2,671 copies/s at r = 23.08 (4,050 at r = 35) | 929 relays × 1 subscription × 18 pages a minute × 500 = 139,350 copies/s | 580 relays × 15,625 ids per round trip | the local file | inside ClickHouse |
| Line | 2 to 3% | capped by `bandwidth` | about 6% | — | — |
| CPU (parse, id, signature) | 0.05 core | about 1.3 core | about 0.3 core | about 1.6 core | sort |
| `sightings` writes | 1% | about 8% of the 300,000/s need at 24,000 copies/s | the writer: 2 M/s held, 3 M/s falls behind (measured) | 705,500 rows/s per INSERT stream (measured) | — |
| `events` writes | 116/s | high with new bodies | body fetch at most 2,400/s | about 30,000/s with fsync on (measured); 46,225/s without (measured) | — |
| Chain | well under 0.27 s p50 (measured bound) | — | 0.59 s p50 at the need (measured) | own blocks | — |
| Bottleneck | none: the relays | `bandwidth` and the per-host budgets; with new bodies, `events` writes | the relays, then the body fetch when more than 2.7% of ids have no body | `events` writes and merges | sort CPU: `id_index` 16.1 M rows/s, `tags` 2.1 M events/s (measured) |
| Who reacts | nobody; the governor gives credit | credit, bandwidth | credit, the `wanted` rule | go-ahead, step 3 | go-ahead; derived deadline |

The same on a laptop (8 cores, 16 GB, NVMe, 100 Mb/s line; `bandwidth = "5MB/s"`; estimates):

| Scenario | Producer | Bottleneck | Note |
|---|---|---|---|
| live, 20 relays | about 1,000 copies/s, 2.5 MB/s (20% of the line) | the relays | under 0.1 core; fewer kinds in the live filter cut bytes ([collect.md#live](collect.md#live)) |
| `REQ` history | about 2,000 copies/s over 20 relays | `bandwidth`; on one relay, its request budget | one relay with 10 M events in about 18.5 h (one subscription, 18 pages a minute) |
| NIP-77 history, 7 relays | tens of thousands of ids/s | the relays (round trips) | 64 B per id (measured); each body once |
| local import | the local file | not measured (NVMe, 8 cores) | starts only on a calm tick, as on the server |

In live the machine is almost idle; that is why the governor raises the credit when calm instead of holding a fixed safe value. The earlier weak point, one `sightings` insert stream at 300,000 rows/s, is measured with a wide margin. The weak points now: the chain p95 tail from the `events` INSERT, disk stalls under large buffered writes, and reader CPU.

Release: v0.2.

<a id="metrics"></a>
## Metrics

From v0.2 collect exposes every governor input, the lag per stage, the permits, the read pauses, the refusals and the spot checks. Names carry the prefix of the part of the product that each measures and follow the name rule of [code.md#metrics](code.md#metrics).

Built today: #2421 replaces the names `bb_bigbrotr_…` and `bb_core_…` of the tables below, which a gate test reads (`metrics::every_metric_has_help_and_unit`). Each row of the tables below names one metric, its type and its unit (`count` or `state` for none); the gate checks each row against the name rule and each registered metric against its row. A metric with no row gets one first ([code.md#metrics](code.md#metrics)). No metric has a relay label: with 20,000 relays that would be 20,000 series per metric. Per-relay detail is in `bigbrotr status relay` ([#status](#status)).

Lag per stage, in seconds: the age of the oldest item not yet passed, 0 when no item waits. How many items wait is the `IN FLIGHT` column of `bigbrotr status collect` ([#status](#status)).

| Stage | From → to | Normal (estimate) | Metric | Type | Unit |
|---|---|---|---|---|---|
| record | received → epoch confirmed | p95 about 3 s | `bb_bigbrotr_live_lag_seconds` | gauge | seconds |
| read indexes | confirmed → the locators `id_index`, `tags`, `by_time`, `by_author` (a marked day counts until rebuilt) | as the record | `bb_store_derived_lag_seconds` | gauge | seconds |
| statistics | insert day closed → its job done | minutes | `bb_jobs_lag_seconds{job="stats"}` | gauge | seconds |
| compaction | partition received rows → compacted | hours | `bb_jobs_lag_seconds{job="compact"}` | gauge | seconds |
| backup | rows received → in a successful backup | < 24 h | `bb_jobs_lag_seconds{job="backup"}` | gauge | seconds |

What each job of maintain measures: `stats`, the time since the end of the oldest closed insert day that a table of the day job has not done (the lowest `done_ins` of `derived`, also of a table that is rebuilt; a table of the monthly job runs for a month, not for a day, and does not count, and neither does a table whose first build runs: it has done no day yet, `done_ins` 0; no series before a table of the day job has done a day); `compact`, the time since the end of the first daily run that left a partition which the rule of the compaction names ([data.md#compaction](data.md#compaction)), `waits_since` of the checkpoint of the job row `compact`; `backup`, the time since the start of the newest complete backup (no series without a backup target, or before the first backup). maintain sets the three at each tick; while PostgreSQL does not answer they keep their last value. A time later than now, of a clock that was ahead, gives 0.

Metrics per stage:

| Stage | Metric | Type | Unit | Question |
|---|---|---|---|---|
| socket | `bb_net_sockets{state}` | gauge | count | is the network arriving? is someone stalled because we do not read? how many live sessions did a pause end? |
| | `bb_net_received_bytes_total{method}` | counter | bytes | |
| | `bb_net_read_pause_seconds_total` | counter | seconds | |
| | `bb_net_live_pause_ends_total` | counter | count | |
| politeness | `bb_net_refused_total{answer}` | counter | count | do relays slow us down? how many hosts are paused now? how many relays are out of the live budget? |
| | `bb_net_hosts_paused` | gauge | count | |
| | `bb_net_requests_total` | counter | count | |
| | `bb_net_connections_opened_total` | counter | count | |
| | `bb_bigbrotr_relays_without_live` | gauge | count | |
| permits | `bb_core_permits_bytes{pool}` | gauge | bytes | how full are the pools (live, history, message)? |
| | `bb_core_permits_capacity_bytes{pool}` | gauge | bytes | |
| admission | `bb_bigbrotr_admitted_total{result}` | counter | count | new, known, rejected, skipped? is the map wrong? how many ids does it hold? |
| | `bb_bigbrotr_dedupe_hit_ratio` | gauge | ratio | |
| | `bb_store_dedupe_entries` (the ids that the dedupe map holds, of every fill rule of [collect.md#dedupe-map](collect.md#dedupe-map), read at collect's 10 s tick ([#status](#status))) | gauge | count | |
| | `bb_store_repeated_bodies_ratio` | gauge | ratio | |
| | `bb_bigbrotr_fallback_queue` | gauge | count | |
| spot checks | `bb_bigbrotr_spot_checks_total{kind,result}` (kind: `need`, `have`, `walk`, `elsewhere`, `probe`, and from v0.8 `deleted_target`, the target of a deletion request, which tests no claim of the session ([collect.md#spot-checks](collect.md#spot-checks)); result: `passed`, `failed`, `not_checkable`) | counter | count | are the claims of relays true? |
| | `bb_bigbrotr_unserved_ids_total` (ids that a relay announced by NIP-77 and did not serve after the 3 attempts of `wanted`: the sum of `missing` over the final `neg` rows, [collect.md#nip77](collect.md#nip77)) | counter | count | |
| writer and chain | `bb_store_epoch_rows_total{table}` | counter | count | how heavy is an epoch? which chain step is slow? |
| | `bb_store_epoch_bytes` | gauge | bytes | |
| | `bb_store_chain_seconds{step}` | histogram | seconds | |
| | `bb_store_epoch_commit_limit_seconds` (the limit of the epoch transaction, [#commit-limit](#commit-limit)) | gauge | seconds | |
| | `bb_store_cold_bytes` | gauge | bytes | |
| engine | `bb_store_parts_max{table}` | gauge | count | does ClickHouse keep up with parts? |
| | `bb_store_merge_pool_ratio` | gauge | ratio | |
| | `bb_store_inserts_delayed_total` | counter | count | |
| | `bb_store_inserts_rejected_total` | counter | count | |
| governor | `bb_store_governor_credit_ratio` | gauge | ratio | how much history comes in, and why not? |
| | `bb_store_epoch_seconds` | gauge | seconds | |
| | `bb_store_wanted_rows` | gauge | count | |
| | `bb_store_days_marked` (insert days marked for a locator rebuild) | gauge | count | |
| machine | `bb_store_disk_free_ratio` | gauge | ratio | disk, clock, memory under the share? |
| | `bb_store_disk_free_min_bytes` | gauge | bytes | |
| | `bb_bigbrotr_clock_offset_seconds` | gauge | seconds | |
| census | `bb_census_relays{state,health}` (count of relays per value, no relay label; v0.3) | gauge | count | how many collected relays are up, flaky or down? did the last round run, and was the local network sound? how many discovered URLs did the caps drop ([census.md#sources](census.md#sources))? |
| | `bb_census_last_round_timestamp_seconds` (the end of the last finished round; v0.3) | gauge | timestamp_seconds | |
| | `bb_census_canary_ok` (v0.3) | gauge | state | |
| | `bb_census_discover_capped_total` (v0.5) | counter | count | |
| | `bb_census_discover_host_capped_total` (v0.5) | counter | count | |
| alerts | `bb_jobs_alerts_firing{alert}` (1 while the alert fires) | gauge | state | what fires, and does the notification reach its target? |
| | `bb_jobs_notify_failed_total` | counter | count | |
| | `bb_jobs_heartbeat_sent_total` | counter | count | |

The memory and the CPU of the cgroup, which the machine question also reads, have no row yet: a metric of them gets its row first.

Release: v0.2 (collect metrics), v0.3 (census metrics of the minimal loop, alert metrics), v0.4 (the lag of each job of maintain), v0.5 (discovery metrics).

<a id="alerts"></a>
## Alerts

The binary evaluates the alert rules. maintain evaluates every rule at each 10 s tick, from the PostgreSQL status rows that collect, census and serve write, the `governor` row and the engine. One code path fills `bigbrotr status`, the status resource and page (from v0.6), and the notifications. Prometheus and the `observe` Compose profile are optional, for graphs; they are not the alert path. Why in the binary: on the default installation no other process would watch, and a solo operator learns of a full disk or a dead role only if something tells him.

Each rule is defined once in the code, with its condition, its severity, what it says, the first thing to do (`fix`), and a stable anchor on the documentation page `alerts`: `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`, the name in lower case with hyphens (`DiskLow` → `#disk-low`). The notification, `status`, the status page and the generated Prometheus rules file show the same `fix` and anchor.

**Severity and verdict.** Each alert has one severity: `critical` (the record or a role is at risk now) or `warn` (the installation works, a person must act soon). A firing `critical` alert or a stale role makes the status verdict `fail`; any other firing alert or warning makes it `warn`; else it is `ok`. The worst event of normal use is in the first group: at the collection guard collect closes its live subscriptions and its role state is `paused`, `CollectionPaused` fires, the verdict is `fail` and the heartbeat stops, so the operator hears of it when live collection stops, not at the earlier `DiskLow` only ([cli.md#status](cli.md#status), [api.md#res-status](api.md#res-status)). **Setup gaps are not alerts**: no backup target, `notify_url` off, `heartbeat_url` off. `status` shows them on their own line (`setup  backup none · notify off · heartbeat off`), and they never set the verdict. So the default installation, which has none of the three, answers `ok` when it is healthy, and a real `warn` stays visible.

| Alert | Severity | Condition (start value) | What it says | Fix |
|---|---|---|---|---|
| `LiveLagHigh` | `warn` | live lag > 5 s for 5 min (`lag.live_p95_s`, [api.md#res-status](api.md#res-status)) | the chain or the engine cannot keep up, or the epoch has grown | `bigbrotr status collect` names the slow stage; with parts high, `bigbrotr status history` |
| `HistoryCreditZero` | `warn` | credit 0 for 30 min (only while collect ticks: the `collect` part of the `governor` row is fresh; the tick of a job with collect stopped has no history pool and writes credit 0, [#governor](#governor)) | history has had no credit for half an hour: the engine is saturated (parts, merges or disk) or cannot be read, or the day's share of the monthly transfer limit is spent | `bigbrotr status history` |
| `CollectionPaused` | `critical` | collect has closed its live subscriptions at the collection guard ([#disk](#disk)): its role state is `paused` | live collection is stopped: what relays send now is not read, and its first-seen times cannot be had later | `bigbrotr status disk` |
| `InsertRejected` | `critical` | any rejected insert | the engine refused an insert: its last defence fired | `bigbrotr status disk`; free space with `bigbrotr prune --before` or more disk |
| `RepeatedBodies` | `warn` | > 1% | the dedupe map leaks: memory or a bug | `bigbrotr status collect` (dedupe line); report it with `bigbrotr doctor --report` |
| `DerivedLag` | `warn` | read indexes or statistics > 24 h behind | searches by id or tag, or statistics, are incomplete | `bigbrotr status` (derived line); check that maintain runs: `docker compose ps maintain` |
| `DiskLow` | `warn` | the 7-day growth reaches the history guard in less than 14 days, or free below 2 × `disk_free_min` for 10 min | history stops at the history guard, then live at the collection guard | `bigbrotr status disk` |
| `ClockOffset` | `warn` | absolute offset > 100 ms | first-seen times can no longer be compared across relays | check time synchronisation on the host (`timedatectl status`) |
| `SeenOnNoOtherHigh` | `warn` | the seen-on-no-other share of one relay is above 25% ([#seen-on-no-other](#seen-on-no-other)) | past the history guard its live subscription closes first; keep, ask for fewer kinds, or block: the person decides | `bigbrotr status relay <url>` shows its kinds; `bigbrotr relay block <url>` if the person decides so |
| `RefusedHigh` | `warn` | more than 5% of the active hosts refused this installation more than once on the current UTC day: the day counters of `relay_status`, summed per host; a host is active with a row of that day ([collect.md#limits](collect.md#limits)) | relays rate-limit or block this installation; coverage falls where they do | `bigbrotr relay list --socket refused`; the operators page says what relays see |
| `BackupLate` | `warn` | a backup target is set, and the last successful backup is more than 26 h old (or, with no backup yet, the target was set more than 26 h ago); without a target the rule does not exist. The rule reads the `job` rows `backup` ([data.md#postgresql](data.md#postgresql)): the `ended` of the newest backup run in state `done`, else the `started` of the row in state `queued` that maintain writes when it first sees the target | the backup schedule fails | `bigbrotr backup run` shows the error; `bigbrotr backup list` |
| `RoleDown` | `critical` | a role's status row is older than 3 ticks (30 s) and does not say `stopped` (a clean stop: the operator stopped the role), or a role restarted more than 3 times in 10 min (maintain counts the changes of `since`; collect counts those of maintain) | the role is down or restarts again and again | `docker compose ps`; `docker compose logs <role>` |
| `ListedRelayDown` | `warn` | with an explicit `[collect] relays` list: a listed relay is `flaky` or `down` for 5 min | the relay does not answer NIP-01 on a fresh connection | `bigbrotr relay show <url>` gives the reason |
| `BackupVerifyFailed` | `warn` | a `backup verify` step found a piece that does not restore, or counts that differ ([deploy.md#backup-verify](deploy.md#backup-verify)) | a backup is damaged at the target; the record itself is not touched | the failed verify marks the backup chain of that partition bad, and the next backup starts a new base for it: `bigbrotr backup run` does it now; `bigbrotr backup verify <id> --all` checks the other pieces; delete nothing |
| `RecordPartBroken` | `critical` | `system.detached_parts` holds a broken or unexpected part of a record table ([data.md#unclean-stop](data.md#unclean-stop)) | the engine set record rows aside; a record row cannot be rebuilt | delete nothing; `bigbrotr doctor --report` into an issue; if the rows matter, restore a backup into a new data folder |
| `ScrubFailed` | `critical` | maintain's daily scrub sample found a stored event whose id or signature does not verify ([code.md#roles](code.md#roles)) | record rows are damaged: the disk, memory or a bug | delete nothing; `bigbrotr scrub` over every row, then open an issue with its `--json` output |
| `TextIndexStopped` | `warn` | maintain stopped the text index for memory, and the key is still on ([config.md#search-guard](config.md#search-guard)) | search answers as off; collection and merges go on without the index | `bigbrotr status` names the largest part and the ClickHouse share; raise `memory` to the row of [config.md#search-cost](config.md#search-cost), then `bigbrotr config env && docker compose up -d`, or set `[search] enabled = false` ([deploy.md#troubleshooting](deploy.md#troubleshooting)) |
| `CommitSlow` | `warn` | the limit of the epoch transaction above 5 s for 10 min (`commit_limit_ms` of the `store` part of the `governor` row, [#commit-limit](#commit-limit)) | epoch transactions in PostgreSQL take seconds at p99: a slow or full disk, or a busy PostgreSQL; each one can now hold the chain up to the limit | `bigbrotr status collect` (chain line); check the disk and the load of PostgreSQL |
| `RelayMapCycle` | `warn` | the relay map holds an alias chain longer than 8 steps or a cycle ([data.md#canonical](data.md#canonical)); the value names each address of it by its number, 20 at most and then the count of the others | the addresses of that chain map to themselves, so their sightings count apart | `bigbrotr relay show <url>` for each address named; report it with `bigbrotr doctor --report` |

**Which roles `RoleDown` judges.** The file decides for collect: where it stores some kind, a collect that has no status row is down as one whose row is old; where every kind is `skip`, no collect is meant to run, so the rule never names it, also with a row that an earlier file left ([config.md#questions](config.md#questions)). The rules on the values of collect (`LiveLagHigh`, `HistoryCreditZero`, `RepeatedBodies`, `SeenOnNoOtherHigh`) do not exist there, so one that fires when the file changes ends at the next tick. A census that never ran has no row, and is not judged.

maintain evaluates every rule; collect evaluates only `RoleDown` for maintain, so the death of the evaluator is shown in `status`: at each of its ticks it reads the `role_status` rows, and nothing that a stalled chain holds, and writes the key `maintain` into its part of the `governor` row: `down`, the value of the rule, and `restarts`, the starts of maintain in the last 10 minutes. While that part is fresh and `down` is set, the verdict is `fail` with the reason `RoleDown` and the fix for maintain. maintain cannot count its own starts, so it takes `restarts` from a fresh part: its own `RoleDown` then fires too, is posted, and stops the heartbeat, as `status` says `fail`. Only maintain sends to `notify_url`, so off the host a dead maintain is reported only by the heartbeat, which stops.

Two warnings wake nobody (no change of them is posted, and they stop no heartbeat) but show in `status` and on the status page, with the fields of an alert ([api.md#res-status](api.md#res-status)), so each has what it says and a `fix` too. They come about half an hour before `LiveLagHigh`.

| Warning | Condition (start value) | What it says | Fix |
|---|---|---|---|
| `PartsHigh` | P > 300 for 10 min | merges fall behind the inserts: the parts of one partition pile up | `bigbrotr status collect` (engine line); `bigbrotr status history` |
| `ChainSlow` | chain > 50% of the epoch for 10 min | the chain uses more than half of each epoch: the engine or the disk slows the writer | `bigbrotr status collect` (chain line); with parts high, `bigbrotr status history` |

**Where alerts go.** Two optional secret files turn on the two outputs; either can exist without the other. They are secrets, not configuration, because a chat or webhook URL is a credential; the file rules are in [security.md#secrets](security.md#secrets), and [deploy.md#monitoring](deploy.md#monitoring) shows how to set them. `config check` and `status` print which of the two is on (`notify on · heartbeat off`), never a URL.

- **`notify_url`** (`BIGBROTR_NOTIFY_URL_FILE`). maintain sends an HTTP POST with a JSON body (`bigbrotr.notify/1`, [deploy.md#monitoring](deploy.md#monitoring)) when an alert starts and when it ends. The body holds the alert name, its severity, `firing` or `resolved`, the time it started, the value, what it says, the `fix`, the documentation anchor, one line for a person in the keys `text` and `content` (the keys that a Slack, a Mattermost and a Discord webhook show, [deploy.md#monitoring](deploy.md#monitoring)) and the installation name (`[identity] name` when set, else `BIGBROTR_INSTANCE` from `.env`, which `init` writes with the name of the install folder; never the container's host name, which changes at each recreate); relays appear by id and host only, never with Nostr bytes ([security.md#outbound](security.md#outbound)).
- **`heartbeat_url`** (`BIGBROTR_HEARTBEAT_URL_FILE`). maintain sends one HTTP GET with no body every 5 minutes (start value) while the status verdict is not `fail`. A dead-man service outside the host alarms when the requests stop, so it learns within minutes of a dead host, a dead maintain, a stale role or a firing `critical` alert. A `warn` alert does not stop the heartbeat: it goes to `notify_url` only, so a late backup does not look like a dead host. A dead host cannot post a notification; only the heartbeat covers it.

A failed post is retried 3 times (after 1, 5 and 15 min; start values), counted, and shown in `status` as "notify failed since …"; it never blocks maintain. `bigbrotr notify test` sends one post of type `test` and one heartbeat request by hand, from the `cli` service, and prints the HTTP answer of each: the proof of a target on the day it is set ([cli.md#short-commands](cli.md#short-commands)). It writes nothing into `alert_state`. A missed heartbeat is not retried: the next one comes 5 minutes later. Both requests carry the `User-Agent` of [collect.md#user-agent](collect.md#user-agent). The targets are the operator's infrastructure, often on the local network, so the dial guard does not apply to them, as for the Tor proxy; both are listed with the outbound connections of the product ([product.md#project-choices](product.md#project-choices)).

**The alert state.** maintain writes the result of each evaluation to the PostgreSQL table `alert_state`, every row of a tick in one transaction, one row per rule: `alert` (the name), `severity`, `state` (`firing` or `resolved`), `since`, `value`, `resolved_at`, `notified_at` and `notify_error` (the last delivery to `notify_url`) and `reading` (the counter that `InsertRejected` compared, [#status](#status)), plus one row `heartbeat` with the time and error of the last heartbeat request ([data.md#postgresql](data.md#postgresql)). `status`, `/v1/status` and the status page read this table, and show a rule whose `resolved_at` is in the last 24 hours as ended (`alerts_ended` of the document), so a person who was away sees what fired at night; it is backed up with the other PostgreSQL tables.

maintain reads the table once, at its first tick after a start, and evaluates no rule before that read, so it never writes a blank state over the stored one. A rule that fires through a restart keeps its `since`; the hold time of a condition that has not fired yet starts again. The starts of a role are counted in memory, by maintain and by collect, so that count starts again too: a `RoleDown` that the restarts of a role fired goes on until its counter has seen the last 10 minutes, or until that role did not start in them. The row of `InsertRejected` keeps its last reading also while the `governor` row is old. Each tick writes the rows first and lets the requests go after, so a process that dies between the two loses no change: the first evaluation after a start posts again each stored change that no request delivered (a rule that fires, and a rule that ended after a post for its start went out). A receiver can so get one change twice, with the same `since` and `at`; it gets no change of a time when `notify_url` was off, but the rules that fire. The next heartbeat goes 5 minutes after the stored request, also after a restart. A PostgreSQL that takes no write holds back no post: the alert may be about it, and the next tick writes every row again. **A value that was not read ends no alert**: a rule that fires keeps its state, its `since` and its value at a tick that did not read its input, and ends at the first tick that reads it with nothing wrong. So `DiskLow` goes on while collect is down and its `governor` row is old, `PartsHigh` while ClickHouse does not answer, and `SeenOnNoOtherHigh` after a start of collect until the share of its relay is known again, or collect asks that relay no more ([#seen-on-no-other](#seen-on-no-other)); without it, each start of the host would post an end that did not happen. While a `migrate` waits or applies, maintain may write no state ([deploy.md#upgrade](deploy.md#upgrade), step 2), and a change that is posted but not stored is lost to the maintain that Compose starts after it: so maintain evaluates no rule and sends no post, and the heartbeat stops for the time of the migration. After it, the same maintain or the new one goes on from the stored state and posts each change that still holds. **A role that starts beside maintain has 30 s**: after each start, and after a migration, maintain evaluates no rule and sends no heartbeat while the row of a role is old enough for `RoleDown`, for at most 30 s. Such a row says only that the role was paused or that the host was off; so a migration and a start of the host post no `RoleDown`, and a role that does not come back is reported 30 s later.

**The relay operator.** A relay operator who collects only their own relay lists it in `[collect] relays`; `ListedRelayDown` then fires 5 minutes after the relay turns `flaky`. collect's live socket gives the fast signal: three failed reconnects in a row (after 2, 4 and 8 s) are a failed round ([census.md#health-evidence](census.md#health-evidence)), applied at the next 5-minute round, which makes the relay `flaky`; the alert waits 5 minutes more. So the alert comes about 5 to 10 minutes after the relay stops answering (estimate); with census checks alone, about 1 h.

Tests: `alerts::collection_paused_is_critical` (with collect at the collection guard its role state is `paused`; the next tick of maintain fires `CollectionPaused`, the verdict is `fail`, the heartbeat stops, and one `firing` post goes out; above the guard the state is `running` and one `resolved` post goes out), `alerts::notify_text_for_chat` (`text` and `content` of each post are the same one line, with the instance, the severity, the alert, its value, the first fix and the page, and no byte of a relay), `notify::test_reaches_both_targets`, `notify::test_names_a_dead_target`, `notify::test_with_no_target` and `notify::test_writes_no_alert_state` (`bigbrotr notify test` against local receivers), `alerts::ended_in_the_last_day` (a rule that resolved 23 h ago is in `alerts_ended`, one that resolved 25 h ago is not), `alerts::every_rule_has_fix_and_anchor` (every rule has a severity, a fix and an anchor that exists on the documentation page), `alerts::notify_delivers` (a local webhook receives `firing` and `resolved`; a dead webhook is retried and counted), `alerts::heartbeat_stops_when_unhealthy` (a local receiver gets one request every 5 min; a firing `warn` alert keeps them; a forced `RoleDown` or a stopped maintain stops them), `alerts::targets_never_printed` (`config check`, `status` and the logs hold no byte of either URL), `maintain::tick::tests::state_survives_a_restart` (over eight runs each change is posted, `since` stays, a refused insert between two runs fires `InsertRejected`, a start of the host posts nothing while collect comes back, and `RoleDown` 30 s later when it does not), `maintain::tick::tests::restarts_of_maintain_stop_the_heartbeat` (four starts of maintain in 10 min: one post, no heartbeat), `maintain::tick::tests::warnings_wake_nobody` (`PartsHigh` and `ChainSlow` start and end with no post), `maintain::tick::tests::a_migrate_holds_the_alerts` (a change during a `migrate` is posted once, after the first tick of collect that follows it, by the same maintain and by a new one), `maintain::tick::tests::seen_on_no_other_ends` (NULL ends the alert with a sample of 24 h and not with a new one), `maintain::tick::tests::a_block_ends_it_whatever_collect_does` (a sample with a share, a new one, a collect that is down), `maintain::tick::tests::an_old_share_starts_nothing` (the share of before a `relay block` starts no alert after `relay unblock`: with collect running, down, and started again), `alerts::eval::tests::a_reading_that_fails_ends_no_alert` (each rule, with its input missing), `alerts::rules_file_matches_code` (the Prometheus rules file is generated from the same list), `alerts::setup_gaps_do_not_set_verdict` (a default installation with no backup target and no alert files: verdict `ok`, the `setup` line names the three gaps, `BackupLate` is not evaluated).

Release: v0.2 (the metrics and the `status` lines that the rules read, but `rejected_inserts` of `InsertRejected`; no rule is evaluated), v0.3 (the rules: maintain evaluates them, writes `alert_state` and delivers them; severities, the verdict and the `setup` line; the `notify_url` and `heartbeat_url` secret files; `rejected_inserts` in the `governor` row; the time-left `DiskLow`, `RefusedHigh`, `ListedRelayDown`, `BackupVerifyFailed`, `RecordPartBroken`; the optional `observe` profile with the generated rules file; `CollectionPaused` with the role state `paused`, the keys `text` and `content` of the post, `notify test`, the ended alerts), v0.4 (`RelayMapCycle`: the relay map exists from v0.3, and imports and `relay alias` can bring alias chains from v0.4; `HistoryCreditZero` only while collect ticks, with the tick of a job).

Open: the 25% of `SeenOnNoOtherHigh` and the 5% of `RefusedHigh` are start values, set after the 7-day run on every relay of the registry (v1.0). With 3 reconnects to a failed round, every relay restart longer than about 14 s writes a `flaky` row; the same run decides whether a failed round from collect needs more reconnects.

<a id="status"></a>
## Status views

collect writes two kinds of rows in PostgreSQL, so `status` works when ClickHouse is down and shows the last state when collect is stopped:

- the `governor` row, every 10 s ([#governor](#governor)), with the stage summary in `stages`: `transfer` (the count of the month, [#transfer](#transfer)) and `store` (`tables_bytes`, the bytes of the active parts of every table of the record and of what is derived from it; `volume_bytes`, the size of the volume; `disk_free_min_bytes`, the value of the tick, and `largest_partition`, `{table, partition, bytes}`, its source with `"auto"` ([#disk](#disk)): `status` takes the four disk thresholds from this row, never from the file, which gives `"auto"` only its floor: from a stale row too, as the last state ([web.md#status](web.md#status)); a row with no `disk_free_min_bytes`, which only an older build writes, is broken: `status` exits 1 with problem `status-row`, as for `tables_bytes` and `volume_bytes` ([api.md#res-status](api.md#res-status)); the alerts take them from a fresh row, as they take `disk_free`; the tick of a job whose value is 0 (a prune on an engine where no maintain has written the refusal) keeps the `disk_free_min_bytes` of the row, and writes 0 only when the row has none; from v0.3 `commit_limit_ms`, the limit of the epoch transaction of the writer of collect when it has sent one ([#commit-limit](#commit-limit)), `wanted_max`, the bound on `wanted` of this tick ([#wanted-share](#wanted-share)), and `delayed_inserts` and, from v0.3, `rejected_inserts`, the delayed and the rejected inserts of its tick: the columns `delayed` and `rejected` are the engine counters since its start, and the bottleneck rule reads the first difference; `InsertRejected` ([#alerts](#alerts)) reads no key but compares the column `rejected` with its own last reading (a value below it is a server restart: the new value), so a job's tick with no key or a restart of collect loses no refusal, and the alert ends after a refusal; maintain keeps that reading in the column `reading` of the `alert_state` row of the rule, so a refusal while maintain restarts fires the alert at its first tick after the start; no key at the first tick of a governor, which has no earlier value, and at a tick that could not read the counters, so no reader takes an unmeasured 0; and, for the parts of `status`, `most_parts` (`{table, partition}`, the partition of P), `months` (the whole months before the current one that `events` or `sightings` hold: their count and bytes, and the oldest three with theirs) and, while the history credit is 0, `credit_zero_since_ms`) from the governor, and `collect`, which collect builds at its own 10 s tick and gives the governor on a `watch` channel: the time of that tick (`at_ms`), its start, the relay counts, the ingest rates and shares, the lag of admission, of the locators and of live, its memory, the history line and its rows of `status collect`. `status` owns the shape of `collect`. A governor that no collect feeds (the tick of a job while collect is stopped, or a tick before the first value of collect) writes no `collect` key, and the upsert keeps the `collect` part of the row as it was, so `status` shows the last state. A job's tick makes the row new, so `status` reads the state of collect and its heartbeat age from `at_ms`, never from the time of the row: `at_ms` older than 3 ticks (30 s) is `stale`;
- one per-relay status row, upserted at the 10 s tick for the relays whose values changed: socket state, the outcome of the last connection and the failed run (counters for `status`; the census evidence is the `checks` rows, [collect.md#backoff](collect.md#backoff)), attempts, next attempt, last error, live rate and bucket, read pauses and the live sessions they ended, credit in flight, bytes served today, cold bytes, `pinned`, wanted rows, invalid shares, silence closes, spot checks today, the broad-filters flag, the depth limit, seen-on-no-other share ([data.md#postgresql](data.md#postgresql)); from v0.3 also the new connections, requests and refusals of the day, each counted when it happens and read per host ([collect.md#limits](collect.md#limits)).

`bigbrotr status collect` shows each stage and names the bottleneck:

```
$ bigbrotr status collect
collect   ● running   up 6 d 3 h · last tick 3 s ago
STAGE     IN FLIGHT         OLDEST  RATE              USE
sockets   1,744 live        —       10.2 MB/s         read pauses 0 s in 10 min
                                                      0 relays out of live
          214 requests      —       59.8 MB/s         █████████▁ 99 % of 60MB/s
hosts     3 paused          —       —                 11 of 1,240 hosts
                                                      refused in 24 h
                                                      0 hold a due request
                                                      at most 20 connections/s
permits   live 4.1 MB       —       —                 █▁▁▁▁▁▁▁▁▁ 3 % of 152 MB
          history 612 MB    —       —                 █████████▁ 96 % of 640 MB
admission 0.3 MB            8 ms    27,970 events     new 2.1 %
                                    received/s        verify busy 20 %
dedupe    fallback 1,204    41 ms   —                 █▁▁▁▁▁▁▁▁▁ 2 % of 50,000
                                                      map 6,120,334 ids
                                                      unproven 0.4 % of new
writer    hot 3 months      1.2 s   —                 cold 41 MB
                                                      █▁▁▁▁▁▁▁▁▁ 8 % of 512 MB
chain     epoch 10:42:08Z   —       0.31 s (p95)      ██▁▁▁▁▁▁▁▁ 16 % of 2 s
engine    parts 87          —       —                 slow above 300 parts,
                                                      history stops above 600
                                                      merges 31 %
                                                      delayed inserts 0
wanted    12,408 ids        6 min   2,400 ids/s       █▁▁▁▁▁▁▁▁▁ 1 %
                                                      of 2,308,752
derived   id_index, tags    1.4 s   —                 marked days 0

governor  credit 100 % · parts 87 · merges 31 % · wanted 12,408
chain     0.31 s of the 2 s epoch (16 %)
lag       admission 0.03 s (p95) · locators 0.9 s (p95) · live 1.9 s behind
dedupe    answered by the dedupe map 99.6 %
          repeated bodies 0.02 %
memory    collect 2.1 of 2.48 GB
          clickhouse — of 5.49 GB
          postgres — of 0.27 GB
bottleneck now: history bandwidth (60MB/s).
```

Each cell breaks between its words in its own column, two cells always have a space between them, and the second line of `sockets` is history and that of `permits` the history pool. The bar has ten cells: one for each tenth that has begun, the last one only at the limit. `epoch 10:42:08Z` = the last acknowledged epoch of collect, by the time of its seal: from v0.4 the number of an epoch is that time in milliseconds ([#epoch-number](#epoch-number)), and the view prints it as a time of day (UTC). In a pipe a stage is one record: its name, the four cells, then the other facts of the last cell. `map` = the ids that the dedupe map holds at collect's tick: one read of the map gives this part and `bb_store_dedupe_entries` ([#metrics](#metrics)). The read never waits for the map: a tick that finds the map being written keeps the count of the tick before, in the part and in the gauge; the gauge keeps its last value until the next read. `map —` when the part has no count: a part written before collect counted the map, or a tick before collect's first read of it. The line after `map` gives `unproven` (`unproven_share`): the share of the new events, since collect started or went on after a pause, that lay in no proven range of the map ([collect.md#proven-ranges](collect.md#proven-ranges)), so that a fallback read decided them, or nothing did while its queue was full; `unproven —` before the first new event, or in a part of an older collect. `verify busy` = the time that the threads of the verify pool worked since the tick before, over that time of every thread; `verify busy —` at the first tick of a run, which has no tick before: the bottleneck rule reads a share that is not measured as not busy. `repeated bodies` = the bodies that the chain found stored (`Ack.repeated`, [collect.md#dedupe-map](collect.md#dedupe-map)) over the bodies sent to it, both since the chain started: a pause starts a new chain. The last line answers the question of this file: what limits now. It names no idle resource: no row holds the idle cores or the disk write, and no exit row reads them; a load test report that needs what stays idle is the trigger to add them (#1419). `status --json` carries it as `roles.collect.bottleneck`: a name of the `STAGE` column, `bandwidth`, or `none` ([cli.md#status](cli.md#status)).

**History work.** `relays.history` counts the relays that history asks: the collected relays of class `nip77` or `paged` ([collect.md#class](collect.md#class)); it is 0 with `since = "none"`. `relays.history_done` counts those of them with no second of `created_at` left to ask. One rule says which seconds are left: "What history asks" of the scheduler ([collect.md#history-asks](collect.md#history-asks)). `status` has no rule of its own: collect counts both at its tick, and it takes a relay as done when the function that gives the plan of the scheduler the next window of that relay gives none. One code path gives both results, so `relays.history_done` is below `relays.history` exactly while the scheduler has a window left to ask. History work is left when `relays.history_done` is below `relays.history` or `governor.wanted` is above 0. `status` judges this on the fields of the document that it prints, so a reader of the document judges the same.

**The bottleneck.** `status` finds it from the row, in this order:

1. History at `bandwidth`: the bytes of every method but live that collect received in the 60 s before its tick (the counter `bb_net_received_bytes_total`; `bandwidth` limits history, the audit and the revisits) are 90% of 60 s of `bandwidth` or more. With history work left the answer is `sockets`, the stage whose row holds the `bandwidth` meter, and the text line says `history bandwidth (60MB/s)`. With no history work left the answer is `bandwidth`. With `bandwidth = "0"` (no limit) this step never answers.
2. The stage at its limit that is furthest down the path. A stage at its limit fills the stages before it ([#path](#path)): a slow engine holds the chain, the chain holds the permits. So the order of the check is `engine` (P above 300, M above 0.9 or a delayed insert in the last tick), `chain` (L above 0.5), `writer` (the cold total at its quota, [#cold-quota](#cold-quota)), `dedupe` (the fallback queue at 90% of its 50,000 ids or more), `admission` (the verify pool 90% busy or more: the time its threads worked since the tick before, over that time of every thread), `wanted` (above its bound in the row, `stages.store.wanted_max`), `permits` (the live pool 90% in use or more; or, while the `collect` part is fresh, the history credit 90% in use or more, or at 0). Why fresh: with collect stopped, the tick of a job writes credit 0 with no history pool ([#governor](#governor)), and that 0 says nothing of the permits of collect. These are the hot values and the `wanted` bound of [#governor](#governor) and the holds of [#path](#path).
3. With history work left: `hosts` when, at the tick, a host holds history work that is due: only a host pause, the request ceiling, or the connection budget of the relay or its host ([collect.md#limits](collect.md#limits)) keeps the request from going out. Else `sockets`: the relays send less than `bandwidth`.
4. `none`: no history work is left and no stage is at its limit.

So with history work left the answer is always a name of the `STAGE` column, never `bandwidth` or `none`, at any history rate. Why: the checks of [../EXIT.md#v0.3](../EXIT.md#v0.3) row 1 and [../EXIT.md#v1.0](../EXIT.md#v1.0) row 2 judge the minute after a status sample by the name in that sample. A name that only tells the rate of the last minute would fail a correct collect when history falls in the next one: the cold total reaches its quota, or a host pauses.

`bigbrotr status relay <relay>` shows one relay's sockets and limits:

```
$ bigbrotr status relay wss://relay.example.org
wss://relay.example.org · relay 912 · paged
  socket    ● connected
  live      412 events/s · bucket 1,840 · read pauses today 41 s
            asks the known kinds
  history   2.1 MB of credit in flight · 3.40 GB served today
  host      requests today 8,204 (at most 20 a minute) · refusals today 0
            no pause
            new connections this hour 3 of 12 (host 7 of 60)
  checks    spot checks today 6 passed · 0 failed
            broad filters served · no depth limit
  cold      6.2 MB of 32 MB · oldest unconfirmed 2027-05-12 08:50:02 UTC
  wanted    0 ids
  invalid   none today
  silence   0 requests closed after 30 s today
  no other  0.4 % of the bodies that live made new in the last 24 h
            came from no other relay
  written   2027-05-12 08:53:58 UTC
```

One group of facts a line, and one mark, that of the socket: `●` connected and `revisit`, `◌` before a probe, `○` `backoff` and `refused`, with the failed attempts, the next one and the last error; under those two the command `bigbrotr relay show 912`, by the number of the relay, because a URL can hold what a shell reads as more than text. `asks` is the kinds of the last live subscription that the relay took ([collect.md#live-filter](collect.md#live-filter)): the kinds of the configuration, the known kinds, the known kinds but the private ones, or all kinds. `written` is the last write of the row. The host line counts what both roles and the CLI asked of the host against the limits of [collect.md#limits](collect.md#limits): `status` runs in a process of its own and sees the counts of the row, so it gives the requests of the day beside the most in any minute, and no rate. The checks line gives the spot checks of the day by result, `not checkable` only when there is one, then what the relay refuses: `broad filters refused`, and with a depth limit `no history before` its time.

While `seen_on_no_other` is NULL ([#seen-on-no-other](#seen-on-no-other)) the line is `no other  not measured: collect does not ask this relay, or its sample holds fewer than 1,000 ids`, and the document of `--json` carries `null` ([cli.md#json-contract](cli.md#json-contract)). An installation that gets fewer than about 64,000 new bodies from live in 24 h (1,000 × 64; the sample varies with the key) shows this line all the time.

The status page of the web interface shows the same stages ([web.md](web.md)).

Release: v0.2 (`status`), v0.3 (the politeness and spot-check lines; `rejected_inserts` in the `store` part of the `governor` row), v0.4 (the credit of the bottleneck only while the `collect` part is fresh), v0.6 (status page).

<a id="load-test"></a>
## Flow tests

A queue between two stages hides a bottleneck until it is full. The load test finds it first. Rows 0 to 5 are rows of the v0.2 exit; rows 6 and 7 need commands of v0.3 (`rebuild`, `prune --before`) and are rows of the v0.3 exit ([../EXIT.md#v0.2](../EXIT.md#v0.2), [../EXIT.md#v0.3](../EXIT.md#v0.3)). Every row runs on the replay server, so each is a fast check of its stage. The test runs again at each release that changes the write path or adds a background job. Thresholds are written before measuring. The harness and the replay server are in [code.md#load-test](code.md#load-test) and [code.md#replay](code.md#replay).

Setup: real sockets, real engines, the real binary built with `test-dial`, which differs from a release build only in the allow list of the dial guard ([collect.md#dial-guard](collect.md#dial-guard)); the replay server serves the test corpus as 2,000 relays. `memory = "24GB"`, `bandwidth = "20MB/s"`, `connections = "auto"` (3,600 sockets: 2,000 live + a history pool of 1,600, [#permits](#permits)), reads running. Steps of 20 minutes at 1, 10, 50 and 100 × live, up to the first stage that saturates; the report names it. Memory passes or fails on the cgroup `memory.current` and on `oom_kill` = 0 as the report counts it, a kill of the main process that a restart follows included ([code.md#load-report](code.md#load-report)), never on RSS. Units: 1 × live = 10 M events per day = 115.7 events/s = 2,671 copies/s at r = 23.08 (a high planning rate; the test corpus averages 1.8 M per day, measured). The saturation target (estimate) is 10 G events in 30 days at r = 35: 3,858 events/s and 135,000 sightings/s.

| # | Test | Passes if |
|---|---|---|
| 0 | Completeness, after every step and in rows 3 to 7: the replay server logs every copy it serves or announces `(relay, id, method)`; the harness compares the log with `sightings FINAL` and checks every `ok` session | every event a replay relay sent inside a live session's arrival window, and every event it holds inside a history session's window, has a sighting for that relay (`live`, `req` or `neg`), but an id that the `neg` session counted unserved ([collect.md#nip77](collect.md#nip77)): 0 missing; per `ok` `neg` session the ids without a sighting are at most its `missing`, each in its `unserved` when `missing` is at most the limit of that list ([data.md#sessions](data.md#sessions)); no sighting of a pair the server never served or announced: 0 extra |
| 1 | 1 × and 10 × live | at 1 ×: collector at most 1 core, ClickHouse 2; at 10 ×: live p95 ≤ 5 s, chain ≤ 50% of the epoch, parts ≤ 100, 0 read pauses |
| 2 | Saturation of the whole collect path (sockets, admission, dedupe, chain) | at least 3,858 events/s and 135,000 sightings/s (start values); 0 memory errors; the stage that gives way is named. The chain alone at 300,000 sightings/s with reads running is the read load ([code.md#load-test](code.md#load-test)): a different path |
| 3 | 1 × live + unlimited history (NIP-77 included), 1 h | live p95 ≤ 5 s; credit settles within 5 min inside 25%; collector memory in the last 10 min ≤ 1.1 × the first, under the share; ClickHouse under its share; history between 18 and 21 MB/s with the computed history pool; parts < 600; 0 delayed, 0 rejected inserts |
| 4 | ClickHouse stopped 60 s | sockets stop being read; every live session ends at the instant reading stopped and its gap returns as `req` (row 0); memory under the limit; resume under 30 s; no confirmed epoch lost |
| 5 | Hostile relays: 242 months at 5,000 events/s; one 64 MiB message; 10,000 false signatures/s; one at 1 B/s; 600 events in one second; one that announces 1 M ids and serves none; one that announces popular ids it does not hold; one that answers broad filters with an empty `EOSE` and serves ids; one that leaves ids out of its NIP-77 set and serves them by `REQ`; one that drops live events for a slow reader beyond 16,384; one that answers the upgrade with 429 and `Retry-After: 120`; one that answers more than 20 requests a minute with `CLOSED rate-limited:`; one that leaves an event out of its NIP-77 set and out of broad `REQ` answers and serves it by id, while this installation holds it from another relay only; one that serves kinds 4 and 1059 only to a party; one that ignores `until` (`IgnoreUntil`); one that serves 30 days and answers deeper windows with an empty `EOSE` while it serves old ids by id (`DepthLimit`); the replay modes of each are in [code.md#replay](code.md#replay) | the pass values of row 5 of [../EXIT.md#load-test](../EXIT.md#load-test) ([collect.md#live](collect.md#live), [collect.md#spot-checks](collect.md#spot-checks)) |
| 6 | `id_index` rebuild at 10 × live | live p95 ≤ 5 s |
| 7 | ClickHouse data on an 8 GiB volume | history guard: credit 0 within 2 ticks and the live subscriptions of the relays above the seen-on-no-other value closed; collection guard: every live subscription closed (none held unread), 0 inserts rejected; `prune --before` frees space under the collection guard; space freed: resume under 60 s and every gap returns as `req` (row 0) |

<a id="credit-settles"></a>**Credit settles within 5 min inside 25%.** One meaning wherever a row says it: in each window of 3,600 s from the start of the load (the start of history, or `RUN_START` of a run), the governor's credit samples of the 10 s tick after the first 300 s of the window each lie within ±25% of the median of those samples. The measure `credit_spread` is the largest |sample − median| ÷ median over the windows; it passes at most 0.25.

A held-out script that needs relays with events it made itself runs the replay server on a file of events ([code.md#replay-serve](code.md#replay-serve)) beside an installation of the `test-dial` build; no script sends an event to a public relay.

Next to it:

- **Crash drill** ([code.md#crash-drill](code.md#crash-drill), [../EXIT.md#v0.2](../EXIT.md#v0.2) row 3): 20 cycles at 10 × live, each ended by the loss of the page cache. At v0.2, after each cycle: no acknowledged event is lost, every locator gap is inside a marked day, and the start repair left no cursor ahead of its sessions. From v0.3, after maintain's repair: `id_index` covers every acknowledged event (a row of the v0.3 exit). From v0.4: every statistics table equals its rebuild. `kill -9` alone does not test fsync.
- **Scale test** (one step of 20 min at v0.3, [../EXIT.md#v0.3](../EXIT.md#v0.3) row 2; the whole test a long row of [../EXIT.md#v1.0](../EXIT.md#v1.0)): 5,000 registered relays and 2,500 live sockets with the replay server, at the computed memory; a full-density month (10 G sightings) on the engines.
- **Multi-month test** (a long row of [../EXIT.md#v1.0](../EXIT.md#v1.0)): 6 months at full density, then a simulated history sync that inserts into all six at once; measured: the compaction backlog time, the peak free-disk need, the `bb.*` read times during it, and the chain p95 while an `OPTIMIZE FINAL` of a month that the sync writes into runs ([code.md#load-test](code.md#load-test)).
- **Disk class run** ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 8, which states its scope): the owner's run on the named disk class (two mirrored SATA SSDs), an owner step of v1.0. Its disk probe scripts are files of `tests/acceptance/`.
- **Smallest supported memory** (a fast row of [../EXIT.md#v0.3](../EXIT.md#v0.3) on replay, about 2 h; 72 h at that memory on staging, a row of [../EXIT.md#v1.0](../EXIT.md#v1.0)): rows 1, 3, 4 and 7 at `memory = "6GB"` with `--relays seeds:20`, with live units and history scaled to that file; from v0.9 with search on, the default: the parts of these runs stay in the first row of [config.md#search-cost](config.md#search-cost) (estimate). `config check` refuses a smaller `memory` (exit 2) ([config.md#resources](config.md#resources)).
- **Small machine** (`tools/longrun` jobs `machine-ssd` and `machine-hdd`; they gate nothing, [../../DECISIONS.md](../../DECISIONS.md)): the stack on 4 cores, its data disk throttled to a small-SSD or an HDD profile (`tests/load/machine.yaml`), with the setup of the smallest supported memory above. On the SSD profile rows 0, 1 and 3 pass, with the steps 1 and 10 × live: the promise of [../EXIT.md#v0.3](../EXIT.md#v0.3) row 14 on the smallest supported machine ([config.md#defaults](config.md#defaults)). A row that fails there is a product defect, fixed inside the shares, never by a raised limit ([config.md#shares](config.md#shares)). An HDD is not supported ([deploy.md#platforms](deploy.md#platforms)): on the HDD profile only row 0 at 1 × live is judged, so nothing is lost, and `doctor --probe` and `init` on that disk name the HDD as the usual cause of slowness. Rows 1 and 3 are not judged there. The HDD profile lets about 15 write operations pass in each 100 ms and holds the next one to the end of it, and a synced 4 KiB write costs 2 of them on XFS: at most 75 synced writes a second finish, 6 in 7 at the speed of the host disk and 1 after about 95 ms (measured in a container with the profile on the development host, kernel 6.12, #2034; the pattern with pairs of direct writes, because the host disk was busy). So the disk class counts synced writes a second; a median or a p75 of their times reads the host disk ([cli.md#doctor](cli.md#doctor)).

**Long runs.** Their pass values are rows of the v1.0 exit ([../EXIT.md#v1.0](../EXIT.md#v1.0)), and this file keeps no copy: the 72 h run on staging and the 7-day run on every relay of the registry. No stage v0.1 to v0.10 waits for them: a stage has a 65-min run on staging (v0.2 and v0.3, rows of their tables), and the soak on staging reports the same measures earlier, as issues ([code.md#staging](code.md#staging)). Both runs report the refusal measure, the `inconsistent` sessions, the broad-filter flags and the depth limits per relay software family, taken from the families fixture of the acceptance tests ([../EXIT.md](../EXIT.md), [collect.md#limits](collect.md#limits), [collect.md#spot-checks](collect.md#spot-checks)). Each runs in the harden phase; [../EXIT.md#early-proofs](../EXIT.md#early-proofs) says which changes run it again and when a run on an earlier build counts.

For those who install: the test is in the repository, run with `cargo run --release -p bigbrotr-replay -- loadtest` against their own Compose stack, plus a 10-minute `--quick` profile on a synthetic corpus generated on the spot. The product binary has no test code.

<a id="event-generator"></a>**The event generator.** `cargo run --release -p bigbrotr-replay -- generate --events <N> --seed <S> --out <file.jsonl.zst>` writes N valid signed Nostr events, one per line: fresh keys from the seed, kinds and content sizes drawn from the distribution of the test corpus (a small table that the project tool `gates/corpus/` writes once), and the string `nsec1` in content at the rate of the test corpus, so the reference analyses find a set ([api.md#reference-analyses](api.md#reference-analyses)). The same seed gives the same file. The `--quick` profile and the size data set use it.

<a id="size-data-set"></a>**The size data set (v1.0).** The rows of v1.0 that need at least 1 G events (start value) use one data set, made once after the 7-day run: the record of the staging installation after [../EXIT.md#v1.0](../EXIT.md#v1.0) row 2 (part 1), topped up to at least 1 G events by the event generator (part 2), imported into that installation with `import <file> --source generator`, so its events carry `src` of that import and never count as local observations. Then `export` writes it as one folder. The test corpus (167.4 M events, measured) is too small to be the data set alone. A row that uses it reports the two parts with their event counts. Rows: [../EXIT.md#v1.0](../EXIT.md#v1.0) row 18 (the import at size, checked against DuckDB).

```
$ cargo run --release -p bigbrotr-replay -- loadtest --compose compose.yaml --corpus ./corpus --steps 1,10,50,100
replay 0.2.0 · corpus ./corpus (Parquet, 167,425,709 events, 3,864,316,584 sightings)
stack  compose.yaml · memory = "24GB" · 2,000 relays · sockets 2,000 live + 1,600 history · clickhouse 26.8 · postgres 18
units  1 x live = 115.7 events/s = 2,671 copies/s (r = 23.08) · 20 min per step · reads running
step   events/s  copies/s  live p95  chain  parts  pauses  missing  collector  clickhouse
1 x         116     2,671     2.4 s    16%     14       0        0    1.31 GB      5.2 GB
10 x      1,157    26,710     3.1 s    31%     58       0        0    1.88 GB      8.9 GB
50 x      5,785   133,550     4.6 s    47%    212       0        0    3.02 GB     12.1 GB
100 x     6,016   138,900         —    92%    288  14,212        0    3.10 GB     12.4 GB
first stage to saturate: sightings insert stream at 52 x live (6,016 events/s, 138,900 sightings/s)
row  test                               result
0    completeness                       PASS   0 missing · 0 extra over 4 steps (1,422 live and 9,804 history sessions)
1    1 x and 10 x live                  PASS   1 x: collector 0.31 core, clickhouse 1.4 · 10 x: p95 3.1 s, chain 31%, parts 58, 0 pauses
2    saturation                         PASS   6,016 ≥ 3,858 events/s · 138,900 ≥ 135,000 sightings/s · oom_kill 0
…
report .git/loadtest/2026-12-09T1042Z/report.md · metrics.parquet
```

The output above fixes the content of the report: one line per step with the stage measures, the first stage that saturates, then the verdict per row. Its numbers are invented until the test runs. Read pauses at the 100 × step are expected: it is past saturation; row 0 still passes there, because each pause ends its live session and the gap returns as `req`.

What still waits for this test (the engine probe used one local driver over HTTP, no relays, no signature checks, no permits, no governor): the chain with 6 hot months, cold parts, `tags`, `sessions` and the PostgreSQL step; the permit occupancy and the 48 B per known copy; the socket reserve and the message pool; the history pool; the governor settling; the per-relay limits under hostile relays; the dedupe hit rate and the fallback read on the `events` key; NIP-77 bytes per id on real relays; collector memory under the share.

Release: v0.2 (rows 0 to 5, the crash drill without the locator check, the 65-min run), v0.3 (rows 6 and 7, the locator check of the crash drill, the smallest-memory run on replay, one step of the scale test, the 65-min run), v0.4 (the statistics check of the crash drill), v1.0 (the 72 h run, the 7-day run, the scale test, the multi-month test, the disk class run; the physical layout freezes after them).

Open: the full-density month and the multi-month test run first as studies, in the harden phase (`tools/longrun` job `density`); a result that changes the physical layout arrives before the freeze as a plan pull request. The scale test of v1.0 repeats the month.
