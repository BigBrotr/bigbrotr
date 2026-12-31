# Subject 4: relays

"Census" is the role that finds relays, asks them and says how they stand. Every connection of it goes through `net::open(Census, ...)` (`subject-3-connections.md`).

## What a person has when it is done

A relay that somebody names in an event is found, tried and shown. Each real relay stands once, also when bots name a thousand paths of it. One sentence says how it stands: up, down since when, or up but it refuses us. A fault of our own line never makes a relay look down. A person can add, block and test a relay by hand. An installation that only watches relays is a normal one with two lines in its settings.

## Promises

1. (promise) A relay is never shown as down for a fault of our own network, machine or clock.
2. (promise) "It refuses us" is never shown as "down".
3. (promise) A relay is down only after three failures in a row.
4. (promise) One relay counts once; every "this is a copy" has a stored proof and can be undone by hand.
5. (promise) A stranger with 10,000 names slows no honest relay by more than one turn.
6. (promise) Nothing that a stranger adds for free grows without a bound: names that wait, documents, rows.
7. (promise) A relay that the person blocked is never asked. A host whose operator asked to leave is not in the seed list.
8. (feature) A check of each relay every 30 minutes, every 6 hours beside a live socket.
9. (feature) Document, certificate, DNS, country and network owner of each relay, each with the day of its last change.
10. (feature) `relay list`, `show`, `add`, `check`, `block`, `unblock`, `alias`.

## The form

### Tables

PostgreSQL decides. ClickHouse gets a copy after it, in tables that merge equal rows; a mark `copied` says that it arrived.

| Table | Change |
|---|---|
| `relay` | stays, with its numbers. New: `next_check_at`, `failed_run`, `failed_since`, `refused_since`, `next_try`, `doc_at`. Gone: `evidence_at`, `health_until`, `recheck_at` |
| `endpoint` (host, scheme, port, parent path) | `tested_at`, `answers` (`no`, `relay`, `unclear`), `target` (relay), `doc_norm`, `access`, `until`, `ids` (at most 50). Gone: the other columns |
| `candidate` | `url`, `source`, `from_event`, `tries`, `next_try`, `reason`, `state` (`waiting`, `expired`), `at` |
| `relay_now` | one ready row for each relay (below) |
| `relay_ask` | `relay`, `asked_at`, `census_done_at`, `collect_done_at`: "test this relay now" |
| `relay_state_log` | stays, `copied` with it |
| Gone | `alias_journal`, `candidate_day`, `path_pace`, tables of kept answers |

ClickHouse: `checks` keeps its columns less `tcp_v4`, `tcp_v6`, `cf_mitigated`, `host_sockets`, and the types `write`, `stored`, `retained`. `rounds` is `round, from, to, trusted, why, checked, failed, new_ok, new_all, clock_offset_s`. `relay_state_log` becomes a table that merges by its whole key. `alias_tests`, `docs`, `certs`, `ip_info` stay. One view, `checks_trusted`, leaves out every row whose time lies in a round that is not trusted or in no round. All readers use it, also for the rows of collect. The words of each column stand once, in `core::relay_state`.

### The check

`relay.next_check_at` is the only timetable. The census takes the relays that are due, oldest first, groups in turns (`core::group`), at most 200 at once and 20 for Tor.

| State | Next check after |
|---|---|
| active and up | 30 min |
| read by a live socket | 6 h |
| down | `wait(failed_since, now)`, at least 30 min, at most a day |
| dormant (7 days down) | a day, for ever: 28 % of long outages came back |
| refuses | the wait of the ladder, which is a day from the second day on |

One check is one connection: open, one question (`kinds [0,1,3,10002]`, limit 1), first answer. One reader in `net` serves the check, the validation and the test of copies. Its result is one of `answered`, `failed`, `refused`, `limited`; a 503 while our live socket to the host works is `limited` and changes nothing.

**Once a day, with that check:** the certificate is read from the same connection (a second handshake only after a TLS failure, to say why); the document (NIP-11) with one GET; DNS. A row is written only when something changed. An address that is new is looked up once in the files of country and network owner; with no file there is no row.

**The document.** At most 256 KiB. One table `field, type, rule` over the JSON value gives facts and codes; old documents are not judged again. A new version is written at most once a day for a relay and 16 MiB a day for a group; over that only its facts and its hash are kept.

### The round

A round is five minutes of time, no more. Its number comes from PostgreSQL, never from the last row. Checks are written when they end, documents first (three steps of subject 1, number of the writer `census`). At its end the census judges the round and writes its row:

1. **Did our network work?** Look at the new connections of this round, of census and collect, to relays that were well in the last trusted round. Under 10 of them: ask seeds until there are 10. None answered: not trusted, `no network`.
2. **More than half failed together,** counted by groups, at least 5 of them, or more than half of the live sockets were lost: not trusted, `mass failure`.
3. **One kind of network** (only IPv4, only IPv6, Tor): when every relay of the round that has only this kind was silent, none of them is judged.
4. The round is as long as both clocks say; else not trusted, `sleep`.

Then, only for a trusted round, one transaction in PostgreSQL moves the counters and states of the relays that were checked, writes their log rows and `relay_now`. Three failures in a row, the last in a trusted round: down. One answer: up. Seven days down: dormant. A refusal sets `refused_since` and touches nothing of "failed". A kill loses one round at most.

What collect saw of its live sockets (opened at, lost at) stands in its status row in PostgreSQL and counts as a check.

**Clock.** The `Date` of every HTTP answer of the last hour, the upgrade included, the median over 10 hosts or more. Over 60 s off, nothing is signed and `status` says it. With fewer hosts it is not known.

### One ready row for each relay

`relay_now`: relay, url, name, state, health, since, refused since, reason, class, live since, last check, ms, software, country, network owner, end of the certificate, `at`. Written at the end of a round where it changed. Lists, counts, the map and the pages read it and judge nothing again. `core::stands(row)` gives the one sentence for every screen.

### New relays

`core::named(event)` gives the addresses that an event names: `r` of 10002, relays of 3, the relay of a 30166, and links and hints in every other kind; at most 100 for an event. Collect calls it when an event is new, an import calls the same. Known addresses are left out by a set of 8 bytes each in memory, read at the start and once a day. Each 10 s the rest goes to `candidate` in one statement. Nothing is read again from the record.

**The queue.** At most 100,000 waiting, 10,000 of one group. When it is full the youngest of the largest group leaves. The census takes groups in turns, 10 names of one group in a pass. Three tries: now, after an hour, after a day. Then `expired`, and the row goes after 30 days; who is named again after that is new. A refusal or a round that is not trusted is no try. What a person named and the seed list stand outside all bounds.

**A try** is one connection. A relay is who gives a valid answer of the protocol: an event with a true signature, an end, a closing word or a challenge. Then the test of copies, then it is `active`, and its first check is this one.

`relay add` writes a candidate that goes first, reads one address, a file or a pipe, and says "waiting for the census". An address that names a private network is refused at once.

### Copies

**The rule: an address is a copy when it answers like a path that cannot exist on the same endpoint. The relay is the one whose content that path gives.**

1. **The endpoint, once.** The census opens `<parent path>/bb-<16 hex>` and asks `kinds [0,1,3,10002]`, limit 50, `until` = now − 300 s, and the document. No relay answers: `no`, every path here is its own relay. A relay answers: its ids, its `until`, its document and its access word are kept on the row. Then the root is asked the same; it is the target when it gives the same. Else the other relays of this endpoint are asked, at most 4. When a path is the first address that is named, the root is tried first.
2. **An address, once,** in the connection of its try: the same question with the same `until`. So the answers can be compared on any later day. A document of its own, which the made-up path does not give: a relay of its own. Else, with 10 events or more on both sides: 9 of 10 ids the same is a copy, under half is its own relay. Else the same access word and the same document, or none on both, is a copy.
3. **Not clear** (no events at a relay that holds many, a silence, half the same): `unclear`, again after a day, then each week. It is never written as a copy.
4. **Again** after 30 days the endpoint alone. When its answer changed (`no`, or another target), its copies are tried again as candidates.
5. **`ws` is a copy while `wss` of the same host and path is up.** `relay alias URL --none` parts any two and holds for ever; `relay alias URL --of URL` joins two.

The rows of the test go to ClickHouse first, then after the sync the verdict to PostgreSQL. A kill between them leaves a test with no verdict; it is made again.

**The map** (address to relay, small) is written whole into a new table from the registry and exchanged, by the first step of the night job, when it changed. So a day counts by one map. Sightings keep the address that gave them. What is counted again is said by subject 5.

### By hand

`relay check` writes `relay_ask` and wakes the roles (`NOTIFY`). The census checks this relay first, collect probes its class first, and the command prints `relay show`. With no role running it says so. `unblock` does the same. No command dials.

### Relays only

No mode. The guide page monitor-only shows two settings: the kinds to store are 10002 and 30166, `since` is `none`. Collect then finds relays from live, and the census does the rest.

### Who runs a relay

The page for operators (`docs/guide/operators.md`), our name in each connection, and `config/seeds-exclude.txt` (hosts that asked to leave the seed list) stay as they are.

### The seed list

`config/seeds.txt` is made at each release by `gates/seeds`: relays that are up, no copies, not excluded, in the order of the function `greedy` (new events that no line above gave). Good order: the first 100 give 97 % (simulation, #2640).

### The key

`init` makes one key. It signs the login to relays now, and later what we publish. `key show` prints the public name.

### Later

Not in this issue: a report of our checks (NIP-66) with the tags that known readers read, the ranking (NIP-85), and for each target one mark "sent up to here". The table of own events and the key wait for them.

### Refused forms

- A canary of nine relays: a round has dozens of new connections and is its own.
- Checks held back until the round closes: the same fact twice.
- Every address tested again each 30 days: 11 ever changed.

## Moved and written again

- **Moved as they are, read again:** `census/{documents,certificates,offset}.rs`, `places.rs` without the place that we measure from, `net/records.rs`, the comparison of two answers in `census/alias.rs` and the questions in `alias/dial.rs` of the branch `3055-one-rule`, `core/relay_state.rs`, `census/queue.rs` of `3038-queue` (turns and bounds), `gates/seeds`, `config/seeds*.txt`, the finding of addresses in the tags of an event from `census/discover.rs`. The tests of the known pairs (`tests/alias/records.json`).
- **Written again:** `census/{checks,cycle,judge,monitor,status,validate,nip11,epochs}.rs`, `alias/{run,plan}.rs`, `store/{alias,evidence}.rs`, the relay commands.
- **Left:** `census/{canary,canary/tor,discover,probe,pacer,hold,own,nip66,catch_all,by_hand,part}.rs`, `checks/periodic.rs`, `alias/kept.rs`, `store/{discover,census/copies}.rs`, all key commands but `show`.

## Trial: do links bring relays?

The author, on `next-live`; nobody waits. After a week count the new relays that are up and no copies by `source`. Links stay when they alone brought at least 1 %. Else that branch of `core::named` goes. T7 stands in the connections part; if it fails, `census/canary.rs` moves over and answers step 1 of the round.

## Items

- Tables and order: 2.29, 2.30, 2.31, 2.38, N.21
- Checks and life: 5.1, 5.2, 5.16, 5.42
- Round: 5.3, 5.4, 5.5, 5.6, 5.7, 5.41
- Copies: 5.8, 5.9, 5.10, 5.11, 5.12
- Finding: 5.13, 5.14, 5.15, 5.17, 5.18, 5.19, 5.20
- What a relay says of itself: 5.21, 5.22, 5.23, 5.24, 5.25, 5.26
- By hand and key: 1.44, 5.44, 9.39, 5.34, 9.45, N.32
- Gone, nothing to build: 5.30, 5.31
- Later: 2.32, 4.41, 5.28 (write test: its code is moved then, not written again; off by default), 5.29, 5.32, 5.33

## Faults that must stay impossible

These of `faults-W2.tsv` decided the form: 70,203 rows of the old product that said "down" while our network was gone; #3055 a root that was a copy of its own path, and relays named by bots; #3042 and #2736 a stranger or an import that stops the finding of relays; #2064 two tries counted as one; #1912 a round number used twice; #2234 a relay that refuses shown as down; #2735 five counts of "up"; #3038 a fetched document that ends the census, and 679 names of one domain; #2159 checks of relays that the person did not list.

## Order of work

**One contribution**, beside subjects 1, 2 and 3, against the signature of `net::open` and `put(rows)`. Inside: rules as pure code (`stands`, the judge, copies, the queue, `named`); then the census on the replay; then commands. One reader, once, for the whole.

Tests, written with it:
- Place 1: the judge with a table of rounds (no network, half lost, IPv6 gone, a sleep, 3 relays in all); copies against the recorded answers: none of the 132 known separate pairs and 56 real paths of haven is a copy, at least 433 of 460 known copies are found; root with a document, 404 elsewhere, login wanted; two relays on one endpoint; `/echo` named first.
- Place 1: 50 honest relays beside 10,000 names, the same with 10,000 onion names.
- Place 4: the network taken away for 30 minutes while collect and census run: no relay down. A kill after each of the three steps.

## Done when

Once, when all is there:
- Old and new judge the same day of recorded checks of staging: the same health for each relay, each difference with its line.
- Old and new on the registry of staging: relays, copies and targets compared; the two wrong hosts and the 194 bot names of #3055 are right.
- Nothing of the finding reads the record (`system.query_log`).
- A reader names the need of each mechanism.
