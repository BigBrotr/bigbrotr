<a id="flow"></a>
# Flow: queues, permits, governor

This file says where work can wait between a relay socket and a confirmed epoch, how much room each step has, what happens when a step is full, and who decides how much history comes in. What collect asks relays and how it verifies is in [collect.md](collect.md). Table DDL is in [data.md](data.md). The `[resources]` keys are in [config.md](config.md); the memory shares between services are in [deploy.md](deploy.md).

<a id="principles"></a>
## Principles

In real time the relays produce little and the machine is almost idle. In history, import and rebuilds the opposite holds: the producer is much faster than the store (3 to 33 times, estimate). A queue without a limit between the two grows until the process dies; an earlier collector did this, with an unlimited queue in front of one writer (up to 54 GB of resident memory, measured).

Three rules, and only three:

1. **One limit per step.** Every place where bytes wait has a written cap and a written behaviour when full. The normal behaviour is "stop reading", never "drop". No step drops data silently.
2. **Byte permits.** Every byte between a socket and a confirmed epoch holds a permit from one of two pools: live (reserved) and history (its size is the credit). An actor without a permit stops reading its socket; TCP slows only that relay.
3. **One governor.** Every 10 s it reads the engine and sets the history credit: up when the machine is idle, halved when it heats, zero when needed.

**The unit is bytes**, everywhere between socket and confirmation. A Nostr event weighs 0.2 to 500 KB, so 10,000 rows can be 2 MB or 5 GB; a limit in rows or messages does not limit memory.

Expected result: live lag p95 under 5 s whatever history does; collector memory flat under its share; history uses the part of the machine that live leaves idle.

Release: v0.2.

Decides: C-FLO-2

<a id="path"></a>
## The path of one copy

```mermaid
flowchart LR
    R[relay] -->|1 kernel buffer| S[socket]
    S -->|2 message limit| A[actor]
    A -->|3 byte permit| V[verify pool]
    V -->|4| D{dedupe map}
    D -->|known| W[writer]
    D -->|miss, body in hand| F[5 fallback read]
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
| 1 | Kernel receive buffer | `SO_RCVBUF` 128 KiB, read back after setting (the kernel may cut it to `rmem_max`) | the TCP window closes; the relay slows | nothing |
| 2 | WebSocket message; send buffer | 512 KiB per message, 2 MiB inside a NIP-77 session; send buffer 1 MiB (library defaults: 64 MiB and no limit) | message too large: request closed with a named gap; send full: error and reconnect | that message; the gap is written in the session |
| 3 | Actor → verify pool → writer | byte permits, two pools ([#permits](#permits)) | that actor stops reading | at most live arrival seconds (they return as `req`) |
| 4 | Verify pool | one thread per core; what waits is already under a permit | the actor waits for the result | nothing |
| 5 | Dedupe fallback reads | 50,000 ids in queue | history waits; only a live copy is written again | some repeated bodies (target < 0.1%) |
| 6 | Cold partition buffer | 512 MB in total (smaller on small machines, [#permits](#permits)); 32 MB per relay; 4 cold parts per epoch | credit 0; the relay over its quota is not read | nothing; that relay's live cursor stays pinned |
| 7 | Epoch and chain | 2 s, or 128 MB of `events` rows, or 1,000,000 rows in one buffer; one chain in flight | the next epoch waits; permits stay taken; actors slow down | nothing |
| 8 | Writer → PostgreSQL | one transaction per epoch, timeout 5 s | no confirmation; sockets stop | nothing (at least once) |
| 9 | Parts waiting for merge | governor thresholds 150 · 300 · 600 parts per partition | credit halved, then 0; then a longer epoch | nothing |
| 10 | Locator inserts (`id_index`, `tags`, `by_time`, `by_author`) | 2 s deadline; skipped while the table has more than 300 parts in a partition | skipped; the insert day is marked in `marked_day` and rebuilt | freshness of that locator for that day |
| 11 | Ids without body | `wanted` rows: 1,000,000 per relay; above 5,000,000 in total (about 10 min of fetch) | credit halved; a relay at its cap gets no NIP-77 credit | nothing |
| 12 | census → `checks`, `docs` | the same writer module, 10 s epochs | the measurement round waits | nothing; no measurement is re-dated |

Each limit has an owner: the relay (1, 2, 6, 11), history (3, 5, 9), the whole process (4, 7, 8), the locators (10), census (12). One limit on total memory would say "full" without saying whom to slow down. Without steps 1 and 2, 2,000 idle sockets would hold 12 GB of kernel buffers, and an attack with 64 MiB messages would ask for 128 GB (estimate).

Release: v0.2 (all steps), v0.4 (step 12).

Decides: C-FLO-1 (limits part), R-50 (input size limits)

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
3. A history request reserves its worst case before it goes out: page × the relay's p95 event size (2,500 B until the relay has a measurement; for a `NEG-MSG`, twice the last answer, at most 2 MiB). After admission the difference returns. If an answer is larger than the reservation, the actor asks for a top-up before reading the next message; without one it stops reading (at most one message, inside the socket reserve).
4. The local set of a running NIP-77 session (about 40 B per id) and its held `neg` sightings and transitions (about 48 B per id, until the 20-id sample passes) hold history permits.
5. The frame being parsed sits in the fixed socket reserve, outside the pools.

A test checks that every pool returns to zero when the process is idle.

**The fixed socket reserve.** Socket buffers exist while a socket is open, so they do not use permits. Each socket takes a fixed reserve from the collector share at start:

```
R = 2 × SO_RCVBUF + read buffer + message limit + write slack
  = 2 × 128 KiB + 128 KiB + 512 KiB + 64 KiB = 960 KiB ≈ 0.94 MiB per socket   (estimate)
connections = 100   →   98 MB
connections = 3000  →  2.95 GB
connections = 6000  →  5.90 GB
```

The kernel doubles `SO_RCVBUF` for its metadata, and cgroup v2 charges this memory to the container: an error here is an OOM, not a slowdown. collect measures its memory on the cgroup (`memory.current`), never on RSS.

**How the collector share is split.** The configuration has one memory key (`memory`, the whole stack). The fixed amounts for census and maintain come off first (2.15 GB), then the shares (ClickHouse 62%, collector 28%, serve 7%, PostgreSQL 3%; [deploy.md](deploy.md)). Inside the collector share:

| | Laptop | Load test machine | Server |
|---|---|---|---|
| memory · connections · new events per day | 8 GB · 100 · 1 M | 24 GB · 3,000 · 10 M | 58 GB · 6,000 · 10 M |
| collector share: (memory − 2.15 GB) × 28% | 1.64 GB | 6.12 GB | 15.64 GB |
| socket reserve: connections × 960 KiB | 0.10 GB | 2.95 GB | 5.90 GB |
| rest | 1.54 GB | 3.17 GB | 9.74 GB |
| live pool: 1/64 of the rest, at least 16 MB | 24 MB | 50 MB | 152 MB |
| history cap: min(1 GB, 1/8 of the rest) | 192 MB | 396 MB | 1.00 GB |
| cold buffers: min(512 MB, 1/8 of the rest) | 192 MB | 396 MB | 512 MB |
| dedupe map, last 48 h: 2 × events per day × 64 B | 0.13 GB | 1.28 GB | 1.28 GB |
| working memory (runtime, parsing, epoch buffers) | 0.50 GB | 0.50 GB | 0.50 GB |
| left for open windows of the dedupe map | 0.50 GB | 0.55 GB | 6.30 GB |

All values are estimates (the shares, the 2.15 GB, R, the 64 B per entry and the 0.5 GB). The pools are fractions of the rest, so they shrink by themselves and cannot make the calculation fail. `config check` checks the fixed part: **collector share ≥ socket reserve + 48 h map + 0.5 GB**. The events per day for the 48 h map are measured over the last 7 days, or taken as 10 M before there is data. The scheduler sizes history windows to the last row ([collect.md#dedupe-map](collect.md#dedupe-map)).

```
$ bigbrotr config check
error: connections = 6000 needs 5.90 GB of socket reserve, plus 1.28 GB of dedupe map
       (10 M events a day) and 0.50 GB of working memory; the collect share at
       memory = "24GB" is 6.12 GB. Use connections <= 4413, or memory >= "30GB"
1 error. Nothing was started.
```

Calculation: (6.12 − 1.28 − 0.50) GB ÷ 960 KiB = 4,413 sockets; (5.90 + 1.28 + 0.50) ÷ 0.28 + 2.15 = 29.6 GB, rounded up to 30.

**How full the live pool is.** Little's law: bytes in flight = flow × time in RAM. A live byte stays at most one epoch plus one chain: 2 s + 0.27 s (the chain p50 measured at 100,000 sightings/s, more than live; [#epoch](#epoch)).

| Case (estimate, 2,500 B per copy) | Raw flow | Raw bytes in flight | In flight with permits reduced after admission | Live pool |
|---|---|---|---|---|
| Laptop, 20 relays (1,000 copies/s, 50 new/s) | 2.5 MB/s | 5.7 MB | 0.4 MB | 24 MB |
| Server, 1 × live (2,671 copies/s, 116 new/s) | 6.7 MB/s | 15.2 MB | 0.9 MB | 152 MB |
| Server, 10 × live | 66.8 MB/s | 152 MB | 9.4 MB | 152 MB |
| Load test machine, 10 × live | 66.8 MB/s | 152 MB | 9.4 MB | 50 MB |

Counting raw bytes until confirmation would fill the live pool at 10 × live (read pauses, load test row 1 fails); counting what stays in RAM needs about 10 MB.

**The credit is not a speed brake.** History at 60 MB/s of mostly known copies holds a few MB in RAM. `bandwidth` caps the speed; the credit caps the history memory in flight. The credit matters when the store slows down: new bodies pile up in the epoch, the chain grows, permits do not return, the credit runs out and actors stop reading.

Release: v0.2.

Decides: C-FLO-3, C-FLO-4, C-FLO-5, C-CFG-13 (collector side)

Open: the 48 B per known copy, the reserve R and the pool sizes are checked by load test row 1 and the 72 h run of v0.2.

<a id="epoch"></a>
## The writer and the epoch

The writer collects rows in RAM for one **epoch**: 2 s, or 128 MB of `events` rows, or 1,000,000 rows in one buffer, whichever comes first. Then it seals the epoch and hands it to the **chain**, the only durability rule of the system. Only one chain is in flight: the next epoch fills while the chain runs, and waits if the chain is not done when it closes.

**The chain, in order.** Each step waits for the acknowledgement of the step before. Each record table has `fsync_after_insert = 1`, so an acknowledgement means the part is on disk.

1. `relays` rows of relays that have no row yet (before their first sighting).
2. `events`: one INSERT per partition.
3. In parallel: `sightings`, `transitions`, and the derived locators `id_index`, `tags`, `by_time` and `by_author` (from v0.3) ([data.md#locators](data.md#locators)). From v0.2, each locator insert has a 2 s deadline and is skipped while its table has more than 300 parts in a partition; the insert day is then marked in `marked_day` and rebuilt by maintain; a read that misses while a mark is open answers "index incomplete". At v0.1 a locator insert has no deadline and no skip: the chain waits for it like any other step.
4. `sessions` (a session row is coverage evidence, so it comes after the data it covers).
5. One PostgreSQL transaction: the `batch` row (W of all relays), the history cursors that moved, `pinned` updates, the deleted `wanted` rows.

Only after the commit is the epoch acknowledged and its permits free. With `provenance = "all"`, a new body and at least one sighting of it are always in the same epoch, so every stored event has a sighting (the statistics jobs rely on it, [statistics.md](statistics.md)). `async_insert = 0`. Every row gets the insert day `ins` = the UTC day of the epoch seal; it is the only axis that moves forward ([data.md](data.md)).

```sql
-- one PostgreSQL transaction per epoch, after every ClickHouse step returned
BEGIN;
INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms)   -- one row per epoch: W of all relays
VALUES (918204, 'collect', '2026-12-09 10:42:18.000+00', 20796, 41877, 352);
UPDATE cursor SET pos = 1793502011                      -- a REQ walk reached this created_at
 WHERE relay = 17 AND stream = 'history:0';
UPDATE cursor SET pinned = 1796811422                   -- relay 4417 still has cold rows in RAM
 WHERE relay = 4417 AND stream = 'live';
UPDATE cursor SET pinned = NULL                         -- relay 977: its cold rows are written
 WHERE relay = 977 AND stream = 'live';
DELETE FROM wanted WHERE (id, relay) IN (…);            -- bodies that arrived in this epoch
COMMIT;
```

One `batch` row per epoch is the live watermark for all relays and, as a series, its history. One live cursor per relay would be 1,800 updates every 2 s, 78 M per day (estimate). If the transaction does not answer in 5 s, the epoch is not confirmed: rows are in ClickHouse, cursors are not, and the same range is asked again; content keys make the repeat harmless.

**Hot and cold months.** Each partition an epoch touches adds a part per table. At most 4 months are **hot**: the current month, the previous month, and at most 2 months of history windows ([collect.md#scheduler](collect.md#scheduler)). All other months are **cold**: their rows wait in a buffer and go out at 8,192 rows or after 300 s, at most 4 cold parts per epoch, oldest first. The cold buffer has two quotas: 512 MB in total (or 1/8 of the rest, [#permits](#permits)) and 32 MB per relay. A relay over its 32 MB is not read until its rows go out. In the same epoch transaction its live cursor gets `pinned` = the receive time of its oldest unconfirmed row, so after a crash only that relay resumes from there. Why: a relay can serve valid events spread over 242 months (with the two overflow partitions); without these quotas one relay would stall the chain for everyone. A cold row can wait up to 300 s before it is readable.

**Measured chain times** (development disk: a virtual disk on two SATA SSDs, not the production disks; ClickHouse 26.8; fsync on; 2 s epochs; one INSERT per month for 2 months of `events` (2 partitions each), then `sightings` and `id_index` in parallel; a reader running; no `tags`, no `sessions`, no PostgreSQL step, no real sockets):

| Load (sightings/s + events/s) | Reached | Chain p50 / p95 / max | Parts max per partition |
|---|---|---|---|
| 100,000 + 5,000 | yes | 0.27 / 0.43 / 0.57 s | 11 |
| 300,000 + 20,000 (the need) | yes | 0.59 / 1.03 / 2.61 s | 14 |
| 1,000,000 + 20,000 | yes | 1.15 / 1.82 / 3.93 s | 18 |
| 2,000,000 + 20,000 | yes | 1.35 / 2.48 / 4.33 s | 21 |
| 3,000,000 + 20,000 | no: 2,750,000 + 18,300, lag 12.6 s after 2 min | 1.53 / 7.12 / 7.39 s | 31 |

In every step: 0 delayed and 0 rejected inserts; ClickHouse tracked memory at most 2.2 GB. The `events` INSERT gives most of the tail. One 4 KiB fsync: p50 1.01 ms, p95 2.02 ms, p99.9 19.5 ms (measured; the design had assumed 5 ms). The chain is bound by parts and insert latency, not by rows: an epoch of 10 rows costs almost as much as one of 100,000.

**The epoch length.** 2 s (`EPOCH_MIN`), fixed; not a configuration key. Only the governor makes it longer, up to 10 s, when the credit is already 0 and parts stay above 300 ([#governor](#governor)). It never goes below 2 s.

**Disk stall.** On the development disk, a first run of 34 GB of buffered writes stalled every fsync for about 8 minutes (one fsync took 12 to 17 s), then recovered (measured). Bulk work must not build large dirty buffers: import runs in blocks of at most 1,000,000 rows and waits for the governor between blocks. A bulk import runs with fsync off and one final sync, because with fsync on one import stream reaches only about 30,000 events/s (measured; [cli.md](cli.md)).

Release: v0.1 (chain, epoch), v0.2 (hot and cold months, quotas, derived deadline).

Decides: C-FLO-1, C-SYS-10, C-SYS-11, C-SYS-12, R-03 (insert day on every row), R-09 (no dependency on merges), R-18 (sighting invariant, import fsync)

Open: the chain with 4 hot months, cold parts, `tags`, `sessions` and the PostgreSQL step, and the p95 at the need (1.03 s against 1.0 s), wait for the load test with real sockets (v0.2) and for the engine tests on the production disks (v0.3).

<a id="governor"></a>
## The governor

The governor is one loop inside collect, every 10 s. It reads the engine, not the processes, so every role sees the same truth, also when the load comes from an import started by hand. It sets the history credit, the epoch length, and the go-ahead for bulk work. It writes the result in the `governor` row in PostgreSQL every tick; maintain and the import read that row before each block, and treat a row older than 30 s as "no go-ahead".

**Inputs, every 10 s:**

| Signal | Source | Meaning |
|---|---|---|
| P | `SELECT max(c) FROM (SELECT count() c FROM system.parts WHERE active AND database = 'bigbrotr' GROUP BY table, partition)` | most active parts in one partition |
| M | `system.metrics`: `BackgroundMergesAndMutationsPoolTask` / `BackgroundMergesAndMutationsPoolSize` | merge pool use, 0 to 1 |
| L | the writer: median chain time of the epochs in the last tick / epoch length | how much of the epoch the chain uses |
| delayed, rejected | `system.events`: `DelayedInserts`, `RejectedInserts` (a missing row means 0); the governor keeps the last value and uses the difference | the engine's own defences fired |
| disk | `system.disks`: lowest `free_space / total_space` of the policy | [#disk](#disk) |
| wanted | PostgreSQL: `SELECT count(*) FROM wanted` | ids waiting for a body |

These names were read on ClickHouse 26.8 in the engine probe.

**The rule, in order of evaluation** (`crates/store/src/governor.rs`, a pure function tested with case tables, without engines):

```rust
pub fn decide(s: &Signals, now: &State, max: u64, g: &Guards) -> State {
    let disk = g.disk(s.disk_free, now.disk);                        // None, History or Collection; a guard is
                                                                     // left only 1/15 of disk_free_min above it (#disk)
    if disk == Disk::Collection {                                    // disk: stop live reads too
        return State { credit: 0, live: Live::Paused, bulk: Bulk::Stop, disk, ..*now };
    }
    let now = &State { live: Live::Reading, disk, ..*now };
    if s.parts > 600 || disk == Disk::History {                      // hard stop for history and bulk work
        return now.with_credit(0).with_bulk(Bulk::Pause);
    }
    let hot = s.parts > 300 || s.merge_pool > 0.9 || s.chain_ratio > 0.5
        || s.delayed_inserts > 0 || s.wanted > 5_000_000;
    if hot {                                                         // halve; below 1% of max is 0, and bulk pauses
        let c = now.credit / 2;
        return if c < max / 100 { now.with_credit(0).with_bulk(Bulk::Pause) } else { now.with_credit(c) };
    }
    let calm = s.parts < 150 && s.merge_pool < 0.7 && s.chain_ratio < 0.25;
    if calm {
        if now.epoch > EPOCH_MIN { return now.with_epoch((now.epoch / 2).max(EPOCH_MIN)); } // live latency first
        return now.with_credit((now.credit + max / 20).min(max)).with_bulk(Bulk::MayStart);
    }
    *now                                                             // dead band
}
```

The caller remembers the previous tick: when the credit is 0 and P > 300 for two ticks in a row, it doubles the epoch, up to 10 s.

`bulk` has three values. `may_start`: bulk work may start its next block. `pause`: the running block finishes and the next one waits. `stop`: the same as `pause` for bulk work; it is set while the collection guard holds, when live reads are paused too. `bulk` goes back to `may_start` only on a calm tick at the normal epoch length.

- **Credit law.** Up by 5% of the cap per calm tick, down by half per hot tick, a dead band between the thresholds (150 and 300 parts, 0.7 and 0.9 of merges, 0.25 and 0.5 of the epoch). From the cap to 0 in about 7 ticks; from 0 to the cap in 20 ticks (200 s). Fast down and slow up, like TCP congestion control; the sawtooth is intended.
- **Epoch return.** On calm ticks the epoch first halves back to 2 s; only then does the credit rise. Live latency is given back before history.
- **Constants.** The thresholds and the 10 s cadence are constants in the code (start values until the v0.2 load test), changed only by a release that passes the load test again. Every installation behaves the same way, so a problem can be reproduced.
- At the measured need (300,000 sightings/s + 20,000 events/s), L is about 0.30 (chain p50 0.59 s, measured): the dead band. ClickHouse's own limits (delayed inserts from 1,000 parts, refusal at 3,000) are the last guard, never the control.

<a id="give-up-order"></a>
### Give-up order

Under pressure, work is given up always in the same order: first what can be fetched again later without loss, last what never comes back. History of a past month can be fetched tomorrow; the arrival milliseconds of a live event cannot.

| Step | What gives way | Mechanism | Who |
|---|---|---|---|
| 1 | history backlog | the credit halves; audit requests get permits before backlog | governor, scheduler |
| 2 | audit | at credit 0 the hourly audit also stops; its sessions close `budget` | governor |
| 3 | import, rebuilds, compaction, statistics jobs | the current block (one INSERT of at most 1,000,000 rows, or one partition) finishes; the next waits for `bulk = may_start`; they start only on a calm tick, one at a time | import, maintain |
| 4 | epoch length | doubles up to 10 s: the same rows in fewer parts | writer, on the governor's order |
| 5 | live reads | actors stop reading; on resume each relay asks its gap from W − 120 s as `req` | governor (disk), or permits used up (engine stopped) |

Even at step 5 nothing confirmed is lost. Import cannot make the live epoch longer: it pauses at step 3 before step 4 is reached by its load.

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

One log line only when something changes, with the condition that caused it. `bigbrotr status --why credit` explains the current value ([cli.md](cli.md)).

**Bandwidth.** `bandwidth` caps the bytes received for history and audit, measured on the sockets. Live has no cap: slowing live would make arrival times false. A history request without room in the bandwidth budget does not go out, so the cap holds without dropping anything.

**Monthly transfer.** `transfer_per_month` counts all bytes, live included, per calendar month in UTC. Each day history gets a quota = (cap − bytes used this month) ÷ days left − the live bytes of the last day. When the day's quota runs out: credit 0 until 00:00 UTC; open history sessions close as `budget`. Live is never cut. If live alone exceeds the cap, `config check` warns before the start and `status` repeats it. A pause for other reasons does not burn the quota; it is used later. Example: at 10 M events per day and r = 23.08, live alone is about 17.3 TB in 30 days on a server (estimate); a user who sets 500 GB must ask relays for fewer kinds.

The `governor` row holds: time, credit, cap, epoch length, `live` (`reading`, `paused`), `bulk` (`may_start`, `pause`, `stop`), P, M, L, delayed, rejected, disk free, wanted, and the reason of the last change ([data.md](data.md)).

Release: v0.2 (governor, credit, epoch rule), v0.3 (bulk go-ahead for import and maintain, monthly transfer).

Decides: C-FLO-6, C-FLO-7, C-FLO-8, C-FLO-9, C-FLO-10, C-SYS-6, C-CFG-14, C-CFG-15

Open: credit settling (within 25% in 5 min) is checked by load test row 3.

<a id="disk"></a>
## Disk thresholds

One key, `disk_free_min` (a percentage or a size), sets four thresholds: the engine refusal at × 1, the collection guard at × 4/3, the history guard at × 5/3, and the alert at × 2 (start values). The fuller the disk, the more stops, in the give-up order. The last threshold is the engine's defence and must never fire.

| Threshold | With `"15%"` | With `"200GB"` | What stops | Resumes | What is lost |
|---|---|---|---|---|---|
| alert `DiskLow` | free < 30% | < 400 GB | nothing | — | nothing |
| history guard | < 25% | < 333 GB | credit 0: history, audit, import, rebuilds, compaction | above 26% (333 + 13 GB) | nothing: history is fetched later |
| collection guard | < 20% | < 267 GB | live reads too; sockets stay open | above 21% (267 + 13 GB), within 60 s | arrival instants; events return as `req` from W − 120 s |
| ClickHouse | < 15% | < 200 GB | the engine refuses inserts (`min_free_disk_ratio_to_perform_insert` or `min_free_disk_bytes_to_perform_insert`) | by itself | nothing confirmed; `InsertRejected` fires |

A guard resumes when free space is above it by 1/15 of `disk_free_min` (1 point with `"15%"`), so it does not flip at each merge. The engine refusal is the table setting of the record tables ([data.md](data.md)): `migrate` sets it from `disk_free_min` (`min_free_disk_ratio_to_perform_insert` for a percentage, `min_free_disk_bytes_to_perform_insert` for a size) with `ALTER TABLE … MODIFY SETTING`; a change of the key reaches the engine at the next `migrate` run, which Compose runs before the roles at every `docker compose up -d`. There is no automatic deletion: the person decides how to free space (more disk, `bigbrotr prune`, fewer kinds; [cli.md](cli.md)). The only automatic form is `keep`, off by default ([config.md](config.md)).

Why percent by default: merges need free space in proportion to the parts they merge. 15% is 37 GB on a 250 GB disk and 900 GB on a 6 TB disk; both hold a day's merges. A user with a very large disk can give a size.

```
01:02:10 alert DiskLow firing · free 29.9% of 1.8 TB · history stops at 25%, live at 20%
03:31:40 governor credit 0 (disk free 24.9% < 25%, history guard) · history, audit, import stop
07:31:20 governor live reads paused on 1,744 sockets (disk free 19.9% < 20%, collection guard)
08:36:05 governor disk free 34.2% · live reads resume · 1,744 relays fetch their gap as req from W − 120 s
08:36:15 governor credit 50 MB (+5%) · history resumes
```

Release: v0.2.

Decides: C-FLO-14, C-DEP-14

<a id="reader-limits"></a>
## Reads never slow the writer

Every read surface (HTTP API, read-only SQL, CLI reads, later the archive relay and MCP) uses the ClickHouse user `reader` with its own limits. The writer has no such limit.

| Rule | Value |
|---|---|
| threads per query | `max_threads = 4` (start value) |
| memory per query | `max_memory_usage = 4 GB` (start value) |
| concurrent reader queries | 16 (start value); more wait in queue |
| CPU share | the `reader` workload gets at most half of the CPU slots (ClickHouse workload scheduling; start value) |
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

Release: v0.3.

Decides: R-27, R-53 (reader side)

Open: the CPU share and the concurrency cap are measured before v0.3; reads of `by_time` and `by_author` under load are not measured yet.

<a id="scenarios"></a>
## Stages per scenario

Five ways to load the same machine; which stage saturates first, and who reacts. Measured values are from the development disk; the rest are estimates on the reference machine (disk about 300 MB/s, line about 312 MB/s).

| Stage | A · live | B · `REQ` history | C · NIP-77 history | D · local import | E · rebuild |
|---|---|---|---|---|---|
| Producer | 2,671 copies/s at r = 23.08 (4,050 at r = 35) | 1,070 relays × 2 bands × 500/s = 1.07 M copies/s | 641 relays × 15,625 ids per round trip | the local file | inside ClickHouse |
| Line | 2 to 3% | capped by `bandwidth` | about 6% | — | — |
| CPU (parse, id, signature) | 0.05 core | about 1.3 core | about 0.3 core | about 1.6 core | sort |
| `sightings` writes | 1% | about 8% of the 300,000/s need at 24,000 copies/s | the writer: 2 M/s held, 3 M/s falls behind (measured) | 705,500 rows/s per INSERT stream (measured) | — |
| `events` writes | 116/s | high with new bodies | body fetch 8,000/s | about 30,000/s with fsync on (measured); 46,225/s without (measured) | — |
| Chain | well under 0.27 s p50 (measured bound) | — | 0.59 s p50 at the need (measured) | own blocks | — |
| Bottleneck | none: the relays | `bandwidth` and relay rules; with new bodies, `events` writes | the relays, then the body fetch when more than 2.7% of ids have no body | `events` writes and merges | sort CPU: `id_index` 16.1 M rows/s, `tags` 2.1 M events/s (measured) |
| Who reacts | nobody; the governor gives credit | credit, bandwidth | credit, the `wanted` rule | go-ahead, step 3 | go-ahead; derived deadline |

The same on a laptop (8 cores, 16 GB, NVMe, 100 Mb/s line; `bandwidth = "5MB/s"`; estimates):

| Scenario | Producer | Bottleneck | Note |
|---|---|---|---|
| live, 20 relays | about 1,000 copies/s, 2.5 MB/s (20% of the line) | the relays | under 0.1 core; fewer kinds in the live filter cut bytes ([collect.md#live](collect.md#live)) |
| `REQ` history | about 2,000 copies/s | `bandwidth` | a relay with 10 M events in about 1.4 h |
| NIP-77 history, 7 relays | tens of thousands of ids/s | the relays (round trips) | about 66 B per id; each body once |
| local import | the local file | not measured (NVMe, 8 cores) | starts only on a calm tick, as on the server |

In live the machine is almost idle; that is why the governor raises the credit when calm instead of holding a fixed safe value. The earlier weak point, one `sightings` insert stream at 300,000 rows/s, is measured with a wide margin. The weak points now: the chain p95 tail from the `events` INSERT, disk stalls under large buffered writes, and reader CPU.

Release: v0.2.

Decides: none (analysis)

<a id="metrics"></a>
## Metrics

From v0.2 collect exposes every governor input, the lag per stage, the permits and the read pauses. Names carry the prefix of the crate that registers them ([code.md](code.md)). No metric has a relay label: with 20,000 relays that would be 20,000 series per metric. Per-relay detail is in `bigbrotr status relay` ([#status](#status)).

Lag per stage, in seconds (age of the oldest item not yet passed) and rows (how many wait):

| Stage | From → to | Normal (estimate) | Metric |
|---|---|---|---|
| record | received → epoch confirmed | p95 about 3 s | `bb_bigbrotr_live_lag_seconds` |
| read indexes | confirmed → the locators `id_index`, `tags`, `by_time`, `by_author` (a marked day counts until rebuilt) | as the record | `bb_store_derived_lag_seconds` |
| statistics | insert day closed → its job done | minutes | `bb_jobs_lag_seconds{job="stats"}` |
| compaction | partition received rows → compacted | hours | `bb_jobs_lag_seconds{job="compact"}` |
| backup | last successful backup | < 24 h | `bb_jobs_lag_seconds{job="backup"}` |

Metrics per stage:

| Stage | Metrics | Question |
|---|---|---|
| socket | `bb_net_sockets{state}` · `bb_net_bytes_received_total{method}` · `bb_net_read_pause_seconds_total` | is the network arriving? is someone stalled because we do not read? |
| permits | `bb_core_permits_bytes{pool}` · `bb_core_permits_capacity_bytes{pool}` | how full are the two pools? |
| admission | `bb_bigbrotr_admitted_total{result}` · `bb_bigbrotr_dedupe_hit_ratio` · `bb_store_repeated_bodies_ratio` · `bb_bigbrotr_fallback_queue` | new, known, rejected, skipped? is the map wrong? |
| writer and chain | `bb_store_epoch_rows_total{table}` · `bb_store_epoch_bytes` · `bb_store_chain_seconds{step}` · `bb_store_cold_bytes` | how heavy is an epoch? which chain step is slow? |
| engine | `bb_store_parts_max{table}` · `bb_store_merge_pool_ratio` · `bb_store_inserts_delayed_total` · `bb_store_inserts_rejected_total` | does ClickHouse keep up with parts? |
| governor | `bb_store_governor_credit_ratio` · `bb_store_epoch_seconds` · `bb_store_wanted_rows` · `bb_store_marked_days` | how much history comes in, and why not? |
| machine | `bb_store_disk_free_ratio` · `bb_bigbrotr_clock_offset_seconds` · cgroup CPU and memory | disk, clock, memory under the share? |
| census (v0.4) | `bb_census_relays{state,health}` (count of relays per value, no relay label) · `bb_census_round_seconds` · `bb_census_canary_ok` · `bb_census_discover_capped_total` · `bb_census_discover_host_capped_total` | how many collected relays are up, flaky or down? did the last round run, and was the local network sound? how many discovered URLs did the caps drop ([census.md#sources](census.md#sources))? |

Release: v0.2 (collect metrics); v0.4 (census metrics).

Decides: C-DEP-12 (flow metrics part)

<a id="alerts"></a>
## Alerts

The alert rules ship in the `observe` profile ([deploy.md](deploy.md)).

| Alert | Condition (start value) | What it says |
|---|---|---|
| `LiveLagHigh` | live lag p95 > 5 s for 5 min | the chain or the engine cannot keep up, or the epoch has grown |
| `HistoryCreditZero` | credit 0 for 30 min | the engine has been saturated for half an hour: parts, merges, disk or wanted |
| `InsertRejected` | any rejected insert | the governor did not brake in time; the engine's last defence fired |
| `RepeatedBodies` | > 1% | the dedupe map leaks: memory or a bug |
| `DerivedLag` | read indexes or statistics > 24 h behind | searches by id or tag, or statistics, are incomplete |
| `DiskLow` | free below 2 × `disk_free_min` for 10 min | the history guard is near |
| `ClockOffset` | absolute offset > 100 ms | first-seen times can no longer be compared across relays |
| `SoleSourceHigh` | one relay gives more than 25% of the day's new bodies | keep, ask for fewer kinds, or block: the person decides; `bigbrotr status relay <url>` shows its kinds |
| `BackupLate` | last successful backup > 26 h ago | the backup schedule fails |
| `RoleDown` | `up == 0` for 2 min: a role's metrics disappear | the role is down or restarts again and again |

Two warnings wake nobody but show in `status` and on the status page: `PartsHigh` (P > 300 for 10 min) and `ChainSlow` (chain > 50% of the epoch for 10 min). They come about half an hour before `LiveLagHigh`.

A relay operator who collects only their own relay writes one rule of their own in `deploy/observe/rules/` on the census count, because the metric has no relay label: `bb_census_relays{health=~"flaky|down"} > 0` for 5 min. With the census thresholds ([census.md#life-cycle](census.md#life-cycle)) it fires 5 minutes after the first failed round, before the relay reads `down`. `bigbrotr relay show <url>` gives the reason.

Release: v0.2 (rules), v0.3 (`observe` profile).

Decides: C-FLO-12, C-FLO-13

Open: the 25% of `SoleSourceHigh` is a start value, set after 7 days on all relays (v0.3).

<a id="status"></a>
## Status views

collect writes two kinds of rows in PostgreSQL, so `status` works when ClickHouse is down and shows the last state when collect is stopped:

- the `governor` row, every 10 s ([#governor](#governor)), with the stage summary;
- one per-relay status row, upserted at the 10 s tick for the relays whose values changed: socket state, attempts, next attempt, last error, live rate and bucket, read pauses, credit in flight, bytes served today, cold bytes, `pinned`, wanted rows, invalid shares, silence closes, sole-source share ([data.md](data.md)).

`bigbrotr status --stages` shows each stage and names the bottleneck:

```
$ bigbrotr status --stages
collect · up 6 d 03 h · epoch 2.0 s · governor tick 10:42:10Z
STAGE       IN FLIGHT        OLDEST   RATE            USE
sockets     1,744 live       —        10.2 MB/s in    read pauses 0 s (10 min)
            214 requests     —        59.8 MB/s in    bandwidth 60 MB/s     ▮▮▮▮▮▮▮▮▮▯ 100%
permits     live 4.1 MB      —        —               152 MB                ▮▯▯▯▯▯▯▯▯▯ 3%
            history 612 MB   —        —               credit 640 MB         ▮▮▮▮▮▮▮▮▮▯ 96%
admission   0.3 MB           8 ms     27,970 cps      new 2.1%
dedupe      fallback 1,204   41 ms    —               of 50,000             ▯▯▯▯▯▯▯▯▯▯ 2%
writer      hot 3 months     1.2 s    —               cold 41 MB of 512 MB  ▮▯▯▯▯▯▯▯▯▯ 8%
chain       epoch 88214      —        0.31 s          of 2.0 s              ▮▮▯▯▯▯▯▯▯▯ 16%
engine      parts 87         —        —               150 / 300 / 600       merges 31%
wanted      12,408 ids       6 m      8,000 /s fetch  of 5,000,000          ▯▯▯▯▯▯▯▯▯▯ 0%
derived     id_index, tags   1.4 s    —               marked days 0
bottleneck now: history bandwidth (60 MB/s). Idle: 24 cores, 81% of disk write.
```

`cps` = copies per second. The last line answers the question of this file: what limits now, and what stays idle.

`bigbrotr status relay <url>` shows one relay's sockets and limits:

```
$ bigbrotr status relay wss://relay.example.org
wss://relay.example.org · relay 912 · active · clearnet · paged
  sockets  live 1 · history 2 of 2 · address 198.51.100.4 (1 relay on it)
  live     412 events/s · bucket 1,840 of 5,000 · read pauses today 3 (41 s)
  history  2.1 MB of credit in flight · 3.4 GB served today · rank 211 of 1,066 (fewest bytes first)
  cold     6.2 MB of 32 MB · oldest unconfirmed 10:37:02 · live cursor pinned
  wanted   0 of 1,000,000
  invalid  0.00% ids · 0.00% signatures · 0 out of filter
  silence  0 requests closed after 30 s today
  sole     0.4% of today's new bodies came only from this relay
```

The status page of the web interface shows the same stages ([web.md](web.md)).

Release: v0.2 (`status`), v0.3 (status page).

Decides: none beyond the sections above (views of the same data)

<a id="load-test"></a>
## Flow tests

A queue between two stages hides a bottleneck until it is full. The load test finds it first. It is the exit of v0.2, and it runs again at each release that changes the write path or adds a background job. Thresholds are written before measuring. The harness and the replay server are in [code.md](code.md).

Setup: real sockets, real engines, the real binary built with `test-dial`, which differs from a release build only in the allow list of the dial guard ([collect.md#dial-guard](collect.md#dial-guard)); the replay server serves the corpus as relays. `memory = "24GB"`, `connections = 3000`, reads running. Steps of 20 minutes at 1, 10, 50 and 100 × live, up to the first stage that saturates; the report names it. Memory passes or fails on the cgroup (`memory.current`, `oom_kill` = 0), never on RSS. Units: 1 × live = 10 M events per day = 115.7 events/s = 2,671 copies/s at r = 23.08 (a high planning rate; the corpus averages 1.8 M per day, measured). The saturation target (estimate) is 10 G events in 30 days at r = 35: 3,858 events/s and 135,000 sightings/s.

| # | Test | Passes if |
|---|---|---|
| 1 | 1 × and 10 × live | at 1 ×: collector at most 1 core, ClickHouse 2; at 10 ×: live p95 ≤ 5 s, chain ≤ 50% of the epoch, parts ≤ 100, 0 read pauses |
| 2 | Saturation | at least 3,858 events/s and 135,000 sightings/s; 0 memory errors; the stage that gives way is named |
| 3 | 1 × live + unlimited history (NIP-77 included), 1 h, `bandwidth = "20MB/s"` | live p95 ≤ 5 s; credit settles within 5 min inside 25%; collector memory in the last 10 min ≤ 1.1 × the first, under the share; ClickHouse under its share; history ≤ 21 MB/s; parts < 600; 0 delayed, 0 rejected inserts |
| 4 | ClickHouse stopped 60 s | sockets stop being read; memory under the limit; resume under 30 s; no confirmed epoch lost |
| 5 | Hostile relays: 242 months at 5,000 events/s; one 64 MiB message; 10,000 false signatures/s; one at 1 B/s; 600 events in one second; one that announces 1 M ids and serves none; one that announces popular ids it does not hold | live p95 of the other relays changes by less than 10%; their watermark lag under 5 s; no sighting from the false signatures or the unserved announcements |
| 6 | `id_index` rebuild at 10 × live | live p95 ≤ 5 s |
| 7 | ClickHouse data on an 8 GiB volume | history guard: credit 0 within 2 ticks; collection guard: live paused, 0 inserts rejected; space freed: resume under 60 s |

Next to it:

- **Crash drill**: 20 cycles at 10 × live, each ended by the loss of the page cache; after each cycle every confirmed epoch is present. `kill -9` alone does not test fsync.
- **Scale test**: 5,000 registered relays and 2,500 live sockets with the replay server; a full-density month (10 G sightings) on the engines.
- **72 h run** (v0.2 exit): at least 99% of copies resolved in RAM; repeated bodies ≤ 1%.
- **Production disks**: rows 1 to 4 and the disk stall test of the engine probe are repeated on the production disks at v0.3, before the first installable release (R-25).

For those who install: the test is in the repository, run with `cargo run --release -p bigbrotr-replay -- loadtest` against their own Compose stack, plus a 10-minute `--quick` profile on a synthetic corpus generated on the spot. The product binary has no test code.

```
$ cargo run --release -p bigbrotr-replay -- loadtest --compose compose.yaml --corpus ./corpus --steps 1,10,50,100
replay 0.2.0 · corpus ./corpus (Parquet, 167,425,709 events, 3,864,316,584 sightings)
stack  compose.yaml · memory = "24GB" · connections = 3000 · clickhouse 26.8 · postgres 18
units  1 x live = 115.7 events/s = 2,671 copies/s (r = 23.08) · 20 min per step · reads running
step   events/s  copies/s  live p95  chain  parts  pauses  collector  clickhouse
1 x         116     2,671     2.4 s    16%     14       0    1.31 GB      5.2 GB
10 x      1,157    26,710     3.1 s    31%     58       0    1.88 GB      8.9 GB
50 x      5,785   133,550     4.6 s    47%    212       0    3.02 GB     12.1 GB
100 x     6,016   138,900         —    92%    288  14,212    3.10 GB     12.4 GB
first stage to saturate: sightings insert stream at 52 x live (6,016 events/s, 138,900 sightings/s)
row  test                               result
1    1 x and 10 x live                  PASS   1 x: collector 0.31 core, clickhouse 1.4 · 10 x: p95 3.1 s, chain 31%, parts 58, 0 pauses
2    saturation                         PASS   6,016 ≥ 3,858 events/s · 138,900 ≥ 135,000 sightings/s · oom_kill 0
…
report target/loadtest/2026-12-09T1042Z/report.md · metrics.parquet
```

The output above fixes the content of the report: one line per step with the stage measures, the first stage that saturates, then the verdict per row. Its numbers are invented until the test runs. Read pauses at the 100 × step are expected: it is past saturation.

What still waits for this test (the engine probe used one local driver over HTTP, no relays, no signature checks, no permits, no governor): the chain with 4 hot months, cold parts, `tags`, `sessions` and the PostgreSQL step; the permit occupancy and the 48 B per known copy; the socket reserve; the governor settling; the per-relay limits under hostile relays; the dedupe hit rate; NIP-77 bytes per id on real relays; collector memory under the share.

The `small` preset has its own run before v0.3: rows 1, 3, 4 and 7 on the `small` file (`memory = "8GB"`, its seed relays), with live units and the history share scaled to that file. It passes with the collector memory flat over the last 10 minutes and `oom_kill` 0; its pass values are written with the run (start values). `config check` then uses its memory as the smallest tested value ([config.md](config.md#resources)).

Release: v0.2 (rows 1 to 7, crash drill, 72 h run), v0.3 (scale test, production disks and the `small` run, before the first installable release).

Decides: C-FLO-15, C-FLO-16, R-25, C-SYS-13 (row 4), C-RMP-5

Open: the full-density month (10 G sightings) is a study before the v0.2 freeze (`tools/longrun` job `density`, R-25); the scale test repeats it at v0.3.
