# Subject 3, first part: every connection to a relay goes through one door

The rest of subject 3 and subject 4 call this part. They are written at the same time, against the signature below. "Role" means `collect` or `census`.

## What a person has when it is done

The program opens as many connections as the machine and the line can carry, and no relay has a reason to block it. On a home line that breaks under many new connections it slows down alone, and later speeds up alone. When the line is gone, no relay is called down for it. When a relay says "not now", it is left alone for a time that doubles, up to a day. On a machine with 3 GB more than 300 relays stay live, and with 4 GB all of them. A stop of the database for ten minutes kills nothing.

## Promises

1. (promise) No connection ever goes to a private address, to this machine or to an engine of the program, also after a redirect and after a change of DNS.
2. (promise) In a running program one host gets at most 60 new connections an hour in all: census 10, live 30, history 20. One relay gets at most 12: 3, 6 and 3.
3. (promise) A host that refused is not asked again before its wait ends, by no role, also after a restart.
4. (promise) A failure of our own line is never counted against a relay.
5. (promise) On a line that breaks at 20 and at 5 new connections a second, all relays that live come up, and the program finds the pace alone.
6. (promise) The bytes on their way never pass the memory of collect, whatever relays send. History never takes the room of live.
7. (feature) At 3 GB at least 349 live relays, at 4 GB all 1,812 relays of the measured installation (theme-d.md, computed; T15 proves it).
8. (feature) Relays behind Tor, off by default.

## The form

### One door

```
net::open(role, relay, now) -> Open(Socket, Facts) | Failed(Reason) | Refused(Reason, wait) | NotNow(until, Why)
```

`Role` is `Census`, `Live` or `History`. Nobody else dials: checks, validation, alias tests, NIP-11 and redirects are `Census`. The steps, in this order:

1. **Address.** `core::url` gives the one written form (5.37). A blocked relay ends here.
2. **Wait of the host.** `NotNow` until `host.wait_until`.
3. **Part of the hour.** Two counters in memory, one for the relay and one for the host, each for this role. A counter starts full and gets one back each `hour / part`. Between two connections to one host: 20 s for census and history, 1 s for live.
4. **Sockets on one resolved address:** live 32, history 12, census 4. A CDN address has no such limit (`config/cdn-ranges.txt`, 5.27).
5. **Pace of the line** (below).
6. **Guard, then dial.** Every resolved address is checked, against private ranges and the addresses of our engines (their names are asked again each minute), and the dial goes to that address, never to the name again. IPv6 starts, IPv4 250 ms later, the first that answers wins, the other is dropped. The row says which kind connected.

`NotNow` costs nothing and is no failure. The caller sleeps until `until` and shows `Why`.

The counters are not shared between roles and are forgotten at a restart. This is accepted: an hour with one restart gives a host at most twice its part. A command never dials; it leaves a row, and a role takes it (subject 4). Hosts in `own_hosts` have no limits of steps 3 and 4.

### A server that refuses: one ladder

One pure function in `core`: `wait(since, now, told) = max(told, clamp(now − since, 60 s, 24 h))`. A wait as long as the trouble so far is a ladder that doubles. It needs no counter. The same function serves a relay that fails (subject 3, second part).

What is a refusal: at the upgrade HTTP 401, 402, 403, 429, 451, and 503 with `Retry-After`; `CLOSED` with `rate-limited:` or `blocked:`; a `NOTICE` that speaks of rate, limit or "slow down". `auth-required:` is no refusal: it is a fact of the relay (login). A 503 without `Retry-After` is a failure.

Table `host` in PostgreSQL gets two columns, and `path_pace` with the columns of the shared count goes:

| Column | Meaning |
|---|---|
| `refused_since` | first refusal of this run; null when none |
| `wait_until` | nobody opens before this; a wait that the relay told is obeyed up to 24 h |

The role that was refused writes both in one statement. The other role reads the changed rows of `host` once a minute, with the time of the last change. A run of refusals ends after 10 minutes with answers and no refusal, not at the first answer: a relay that serves one request and refuses the next would else never leave the first step (#2265).

When another relay of the same host answered in the last 10 minutes, a 401, 402, 403, 451 or `blocked:` holds for the one relay, in `relay.refused_since` and `relay.next_try`. A rate word always holds for the host.

### The pace of the line

Key `new_connections_per_second`, 20 by default: collect takes three quarters, the census one quarter, each in its own memory.

- **Window:** 10 s, longer until it holds 10 dials to relays that answered within the last day, at most 60 s. Dead relays do not count.
- **More than half of them failed:** the pace halves, not below 1 a second.
- **5 minutes with no such window:** the pace doubles, up to the part of the role.
- **A failure counts against a relay only when its window was good** and held at least one success on another host. A failure with no other dial in its window waits: collect opens one relay of the seed list, and that answer decides. Each seed is asked at most once an hour.
- **Window with no success at all:** the line is "out". One dial each 10 s goes on, `status` says "no connection to the network since 14:02", nothing counts.
- Open sockets prove nothing: they go on while names cannot be resolved. Only new connections count (theme-b.md).

At a start, relays go in the order of live places (second part of this subject). There is no other queue.

### Memory: two rooms and small buffers

One type for what is held: `Room::take(n)`. It waits in order and gives back when dropped. Collect has two, `live` and `history`. History can never take from `live`. Where the ids of a running comparison and the lists of a session are held, they are taken from `history`.

| Part | Size | From |
|---|---|---|
| a live connection | 32 KiB receive buffer (64 KiB in the count of the kernel) + 96 KiB of ours = 160 KiB | the process grew by 91 KiB for each connection (theme-d.md) |
| a history connection | 128 KiB receive buffer (256) + 96 = 352 KiB, 100 of them: 34 MiB | as today |
| 32 large live sockets | 256 KiB receive buffer (512): 16 MiB | 14 of 1,975 relays pass 218 KB/s and bring 77.5 of 212.7 GB a day |
| room `live` | an eighth of the memory of collect, at least 24 MiB | about 12 s of live at 2.1 MB/s |
| room `history` | the rest | |

`live places = (memory of collect − fixed part − history − large sockets − both rooms at their least) / 160 KiB`, at most the key `connections`. One function; `init`, `status` and collect call it.

**A message** up to 16 KiB sits in the connection. A larger one takes its bytes from the room of its role before it is read; the socket waits meanwhile. A message over the limit (513 KiB, or 2 MiB in a comparison) is dropped as it arrives, and the socket stays open (`net::limit`, moved). One relay holds at most an eighth of the room in such messages, and always one. So a few hostile relays cannot hold it.

**A large socket.** A live relay that passed 100 KB/s over one minute gets one of the 32 places; the slowest of them loses its place when a faster one comes. The buffer grows with `setsockopt(SO_RCVBUF)` on the open socket. T15 says if it does. Fallback: large from the next connection.

**Bandwidth.** The key `bandwidth` holds one number under one lock: "the next byte is free at". History waits for it, live never.

### Tor

Off by default. `networks` turns it on, and then onion addresses go through the proxy. A refused proxy address has two reasons: "not a proxy", "cannot reach it". The pace, the parts and the ladder are the same. All onion names are one group (below).

### One name for "who is behind it": the group

`core::group(address)`: the registrable domain (public suffix list), the network block of a bare address (/24, /48), one group for all onion names. A relay that the person named, and a seed, has no group and never waits for one. One function gives turns: when there is room nobody is limited; without room the groups take turns, and inside a group the order of the caller holds. Users: live places and history places here, candidates and checks in subject 4. Nobody writes a rule of its own. Measured: 2,194 relays in 1,370 domains, the largest has 48 (#3038).

### Refused forms

- A count shared through PostgreSQL: a write for each connection and a read of all rows each 10 s.
- One room for live and history: history would make live wait.
- Large buffers for all: 475 MB in a stall with 1,812 relays.
- A lower fixed pace: the line that broke at 20 broke at 5 too.
- A canary of nine relays: see subject 4.

## Moved and written again

- **Moved as they are, read again:** `net/{limit,socks,stream,refused,fetch,records}.rs`, `net/addr/cdn.rs`, `core/url.rs`, the guard, the TLS part and the errors of `net/dial.rs`, `config/cdn-ranges.txt`. In `limit.rs` two numbers change (16 KiB in place of 128, and whose room it asks); in `fetch.rs` a redirect is a new call of `open`.
- **Written again:** `net/addr.rs` (2,461 lines), the race in `dial.rs`, `net/bandwidth.rs`, `net/neg/room.rs`, `core/{refusal,retry}.rs`, `collect/{budget,share,memory}.rs`.
- **Left:** `core/{path,pace}.rs`, `census/pacer.rs`, table `path_pace`.

## Trials

Both run beside the writing. Nobody waits for them.

**T7. A new line without a canary.** The author, in one test file with a paused clock. What it may change is one module, `net::pace`.
1. The line: a new connection fails when more than 300 were opened in the last W seconds; W is 75, 150 and 280. Such a line breaks at 5 a second and holds at 1, as the measured one did. Each once with failed dials counted and once not. Open sockets stay.
2. 1,000 relays, 50 of them dead. Run the old learner (`core/path.rs` with its canary) and the new rule.
3. Then: a good line where 300 relays of one hoster fail together; a line that is out for an hour; one relay that fails alone in a quiet hour.
4. Decides: all 950 live, the last one after at most 1.1 times the time of the old learner (14 min on the real line); the pace never falls for the hoster; no failure counted in the hour; the lone failure counted.
5. When only the number of breaks is worse, one rule more: a pace that broke is not tried again for 24 h. When a relay stays out, the fallback: `core/path.rs` moves over as it is, with the canary as its signal.

**T15. A small machine and all relays.** The author on the development machine, as soon as collecting runs; the lead reads it. What it may change is three numbers in `net::room`.
1. Containers with 3 GB, then 4 GB in all. A replay of 1,812 relays that sends 2.1 MB/s in all, the 14 fast ones at their measured speed, and one relay that sends messages of 512 KiB without end.
2. One hour. `docker pause` ClickHouse for 10 minutes. One hour more.
3. Again with 10, 20 and 50 gaps asked at once. Again with the large buffer set on an open socket: read `ss -m` before and after, and see if the library keeps a large buffer after one large message.
4. Write down: highest memory of collect; kills; relays live before; time until all are live again; time until all gaps are read; whether ClickHouse keeps up.
5. Decides: no kill; 349 live at 3 GB and 1,812 at 4 GB; memory at most 95 % of the limit; every event of the stall in the record. The number of gaps at once is the one that ends first without a kill.
6. Fallback: 464 KiB for each connection, as today (107 and 759 relays), and the guide says so.

## Items

- One door and the parts: 1.33, 1.38, 1.46, 5.36, 5.37, 5.39, 5.27, 1.45
- Pace, refusals, the line: 1.34, 1.36, 1.37, 5.40, 9.43
- Memory and bytes: 1.41, 9.42, N.18, N.26
- Tor: 1.39

## Faults that must stay impossible

From `faults-W2.tsv`: #1230 a large message costs a new connection; #1861 a place held while a dial waits; #2160 and #2215 two passes on one host at once; #2226 a failed row with no address; #2265 a ladder that a single answer sets back; #2556 and #3038 ids of a comparison that no limit counts; #2702 a name asked outside the network of the program; #1271 the guard keeps old addresses of the engines (read them again when the resolver gives another one). Each has its test at place 1 on a paused clock, but #1230 (place 4).

## Order of work

**One contribution**, the first of subject 3, in this order: the signature and a simple body on the first day, so that others can call it; the ladder and the parts; rooms and buffers; the pace; groups. One reader, once, who writes the table of answers and waits before reading the code, and looks at the guard first.

Tests, written with it:
- Place 1, on a paused clock: each answer with its wait; 10,000 random dials never pass a part; random takes from a room always return to zero; the cases of T7.
- Place 1, groups: 50 honest relays beside 10,000 names of one stranger are done in the same time as without them, within one turn; 48 relays of one domain with room are not slowed.
- Place 4: large messages of a hostile relay beside 40 normal ones, which lose nothing.

## Done when

- On the replay of the old product (40 normal relays, each hostile mode) the normal relays get at most as many connections as before, and a paused host none.
- From the rows of opened sockets on `next-live`: no host over 60 new connections in an hour without a restart. Nobody waits for it.
- T7 and T15 have their numbers, and the module that failed has its fallback.
