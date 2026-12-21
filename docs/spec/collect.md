<a id="collect"></a>
# Collect: acquisition

`bigbrotr collect` is the role that talks to relays and writes the record. It keeps one live subscription on every relay that its live budget holds, fetches history by NIP-77 or by paged `REQ` with one history subscription per relay, verifies every byte, checks every claim of absence by id, stores each event body once, and writes one session row for each window it asks for. This file says how. Queues, permits, the epoch chain, the governor, the disk thresholds and the alerts are in [flow.md](flow.md). Table DDL is in [data.md](data.md). Configuration keys are in [config.md](config.md). The relay life cycle and the census checks are in [census.md](census.md).

Words used in this file:

| Word | Meaning |
|---|---|
| copy | One event as one relay sent it to us, once. |
| sighting | The record row that says: relay R gave us (or announced) event E, first at time T, by method M, from source `src` (`0` = this installation). |
| method | How a sighting was obtained: `live`, `req` (served on request), `neg` (announced in a NIP-77 set). |
| class | How the history of a relay is fetched: `nip77`, `paged`, `live` (no history served). A property of the relay. |
| window | A range of `created_at` that history asks one relay for. |
| session | One relay, one method, one access, one window, one result. The only proof of coverage. |
| known id | An id that this installation has a sighting of on that relay (any `src`). |
| spot check | A request by id that tests a claim of a session ([#spot-checks](#spot-checks)). |
| refused | The class of answers that mean "the relay is alive and does not want this installation now" ([census.md#refused](census.md#refused)). |
| W | The live watermark: the receive time up to which every live row of every relay is in a confirmed epoch. |

<a id="role"></a>
## The role and its parts

All the hot path runs in one process, because two things in it cannot cross a process boundary well: the dedupe map (tens of millions of ids) and the byte permits (a counter that stops reading a socket at the moment memory is full). A queue between two processes would hide the bottleneck that the governor must see.

| Task inside collect | How many | What it holds | Limit |
|---|---|---|---|
| actor | 1 per relay | 1 live socket (when the live budget holds it), 1 history socket, the state of its sessions | fixed socket reserve, 576 KiB per socket (estimate), see [flow.md#permits](flow.md#permits) |
| verify pool | 1 thread per core | id recomputation (SHA-256), Schnorr checks | 58 to 89 µs per signature (estimate: libsecp256k1 benchmark, hardware not stated) |
| dedupe map | 1 | id, `created_at`, signature fingerprint, epoch tag; per-relay local sets of open windows | [#dedupe-map](#dedupe-map) |
| writer | 1 | buffers per table and partition | [flow.md#epoch](flow.md#epoch) |
| chain | 1 in flight | the sealed epoch while it is written | [flow.md#epoch](flow.md#epoch) |
| scheduler | 1 | open windows, cursors, who gets history credit, the per-host and per-address budgets | [#scheduler](#scheduler), [#limits](#limits) |
| governor | 1 | the history credit, the `governor` row | [flow.md#governor](flow.md#governor) |
| metrics and health | 1 | `/metrics`, `/healthz`, `/readyz` on a separate port (9464), internal network only ([deploy.md](deploy.md)) | — |

Rules:

- **Only collect writes the event record** (`events`, `sightings`, `transitions` from v0.5, `sessions`, and the locators `id_index`, `tags`, `by_time`, `by_author`, and `by_arrival` from v0.4, in the same chain), plus the `relays` copy of each relay before its first row. From v0.3 collect also writes the `checks` rows of its own new connections, the census evidence ([#backoff](#backoff)). census writes only its own tables ([census.md#storage](census.md#storage)), with the same writer module. maintain works inside ClickHouse with SQL. Import is the one bulk path outside the live chain: it runs the same admission and the same `store::Writer` (only `Admitted` rows), in blocks of at most 1,000,000 rows, and waits for the governor go-ahead before each block ([flow.md#give-up-order](flow.md#give-up-order), [cli.md](cli.md)).
- **collect never writes relay state.** State and health (`relay.state`, `relay.health`) have one executor, the census ([census.md#life-cycle](census.md#life-cycle)). collect writes the outcome of each of its new connections as a `checks` row; the census reads those rows as evidence ([#backoff](#backoff)).
- **One door to the record.** The writer accepts only the type `Admitted`. Only the verify function can build an `Admitted`. BigBrotr does its own verification and uses no verification cache of a Nostr library. Why: a cache in a Nostr library passed forged events (RUSTSEC-2026-0224). The compiler enforces the rule.
- **One collect per database.** This is a stated limit. At start, collect takes the PostgreSQL advisory lock `pg_try_advisory_lock(0x6262636f6c6c6563)` on the session of its writer, which it keeps open. If the lock is taken, collect exits with code 1 and the message `another collect holds this database`. Every request of the writer runs on a session that holds the lock: the start repair, the blocks of session ids ([#sessions](#sessions)) and each epoch, checked before its first row. When that session ends while collect runs (a PostgreSQL restart, a terminated backend), the next request opens a new session and takes the lock on it first. A hold by the backend of the ended session is waited out, up to 5 s; a hold by any other backend makes collect exit 1 at once, with no clean stop: its last epoch would be written without the lock. From v0.3 the new session also compares the token of the collect fence, and collect exits 1 the same way when a prune or the start of another collect replaced the token while the writer had no session ([#collect-fence](#collect-fence)). Compose restarts it and the start path runs ([#start-stop-crash](#start-stop-crash)). Why: the dedupe map and the flow control live in the RAM of one process.
- **Only `store`, `query` and `jobs` know the engines.** collect reaches ClickHouse and PostgreSQL only through `Writer::commit(Epoch)` and the store reads ([code.md](code.md)).
- Each role is one process in one container. A panic aborts the process (`panic = "abort"`); Compose restarts it; recovery is the normal crash path ([#start-stop-crash](#start-stop-crash)).

Release: v0.1 (actor, verify, writer, chain), v0.2 (dedupe map, scheduler, governor), v0.3 (collect writes no relay state; its connections as `checks` rows).

<a id="relays"></a>
## Which relays collect connects to

A relay is a canonical URL with its path (URL rules v1, [census.md#url-rules](census.md#url-rules)). A relay gets an actor only if all these hold:

1. It matches `[collect] relays`: either a listed URL (after the canonical form), or `"discovered"`, which means every relay of the registry that passes the next rules.
2. Its network is in `[collect] networks` (`clearnet`, `tor`; `i2p` and `loki` are a later row).
3. Its registry state is `active`.
4. It is not one of these, which collect **never** connects to:

| Never connected | Why |
|---|---|
| `candidate` (a row of the candidate table, not yet a relay) | Not validated. A mention is not permission to dial. |
| `dormant` | Down for 7 days; only the census checks it, once a day ([census.md#life-cycle](census.md#life-cycle)). |
| `blocked` | Only the user blocks and unblocks. Past rows stay. |
| `alias` | An address proved to be a copy of another relay on the same endpoint (scheme, host and port), or a `ws` address proved to be a copy of a `wss` relay of the same host on the default ports ([census.md#scheme-pair](census.md#scheme-pair)). Recorded, never connected, never measured; its past sightings keep their own relay id ([census.md](census.md)). |
| `network = import` | A placeholder relay for imported data ([data.md](data.md)). |
| the instance's own archive relay URL (from v0.9) | A sighting on our own archive relay would distort every replication count. |

There is no author filter and no tag filter (a later row; trigger: a user asks), and no list of blocked authors: only a relay can be blocked. Spam is data for an observatory.

**Listed URLs.** A listed URL that the registry knows as an alias is replaced by its target relay; `config check` prints a warning with both URLs. A listed URL that is new enters the registry as `active` with health `unknown`: the list is the user's explicit permission, so writing that row is a user transition, like `relay add`, and any process that reads the file applies it at start and at reload ([census.md#scope](census.md#scope)). It is not a judgment of collect: from v0.3 the census alone moves state and health after that. With `"discovered"`, new relays come from the registry: from v0.3 the seed list and validated candidates (`relay add`); from v0.4 also the relays of an imported export folder; from v0.5 also discovery in the record ([census.md#overview](census.md#overview)). `bigbrotr relay add` writes a candidate; with a list in the file it also prints the line to add ([cli.md](cli.md)).

collect reads the registry every 30 s (start value). A relay that becomes `blocked`, `dormant` or `alias` loses its sockets at the next read; its open sessions close as `interrupted` at the last instant read. A relay that becomes `active` gets an actor that starts from the probe.

**The live budget. No rotation.** Every collected relay wants one live socket. The number of live sockets that collect can hold, the live budget, is computed from the collect share ([flow.md#permits](flow.md#permits)) and capped at 32 live sockets per non-CDN address ([#limits](#limits)). **Live comes first**: the live budget is what the share holds after the fixed parts and a history floor of 20 sockets (start value); the history pool gets what remains, up to its own cap. The floor keeps the daily `REQ` revisit of the relays out of live running. When the share cannot hold the fixed parts and the history floor, `config check` gives an error that names the largest `seeds:N` that fits ([config.md#errors](config.md#errors)). When the active relays are more than the budget:

1. A relay that has a live socket keeps it. Nothing rotates.
2. A free place goes first to the relay with the highest share of copies that no other collected relay sent in the last 7 days, then in the order of the seed list, then by relay id. Why this order: the arrival time of an event that only one relay has can come from no other socket.
3. A relay without a live socket has socket state `revisit`: it gets the daily `REQ` walk of the last 48 h and its normal history ([#scheduler](#scheduler)), so its events arrive within a day, without arrival times in milliseconds. `status`, `relay show` and `relay list` name it with the reason (`live budget` or `address cap`).
4. `config check` prints the live budget, the relays out of live, and the `memory` that gives every active relay a live socket ([config.md#resources](config.md#resources)).

Why no rotation: rotation closes and reopens sockets in turns, so it loses arrival times anyway; it is a second mechanism for a memory shortage; and its natural order (fewest copies leave first) removes the small relays whose events no other relay has.

Tests: `relays::live_budget_order` (a case table: budget, shares, seed order), `relays::no_rotation` (a relay with a live socket keeps it when a new relay enters), `relays::live_first_under_memory` (a case table of `memory` and active relays: live sockets take the share before the history pool; the history pool never goes below the floor; a share below the fixed parts plus the floor is a `config check` error).

Release: v0.1 (list), v0.3 (`"discovered"` from the seed list and the census, the computed live budget with live first; it is settled with the meaning of `connections` at the tag `0.10.0`; frozen at v1.0), v0.4 (relays of an imported export folder), v0.5 (discovery, aliases), v0.9 (own URL excluded).

<a id="class"></a>
## Relay class and probe

The class decides how history is fetched. A relay can list NIP-77 in its NIP-11 document and answer `NEG-ERR`, or serve NIP-77 without declaring it. So the class and the limits come from a short probe on the real socket, never from NIP-11. collect fetches no NIP-11 document: the census fetches it from v0.5 ([census.md#checks](census.md#checks)).

The probe sends at most four requests:

| Step | Message | Pass |
|---|---|---|
| 1. live | `REQ {"limit":0}` | `EOSE` arrives. A `CLOSED auth-required:` or `restricted:` sets `auth_required` |
| 2. NIP-77 | `NEG-OPEN` on the last hour with an empty local set | the reconciliation completes (an empty set on the last hour is the worst case: if it passes, real windows of the same size pass) |
| 3. history | `REQ {"until": now − 1 h, "limit": 1}` | one event arrives with `created_at` ≤ `until` (an event above `until` means the relay ignores `until`: no pass) |
| 4. broad filters | only when step 3 ended with `EOSE` and no `EVENT` before it: `REQ {"ids":[…]}` with the newest known id of that relay; when the relay has no known id, with the pool of [#spot-checks](#spot-checks) "absence of ids held elsewhere": up to 20 of the most replicated ids that the archive holds from other relays, with `created_at` in the last 24 h and at most `now − 1 h`, outside the [restricted set](#restricted) | — (a spot check, [#spot-checks](#spot-checks)) |
| 5. classify | — | step 2 passes → `nip77`; else step 3 passes → `paged`; else `live`. Step 4 serves an id → flag `broad filters refused` (so only after an empty step 3) |

Why step 3 asks `now − 1 h` and not further back: a new relay, or one that keeps only 7 or 14 days, has history to serve. History finds what the relay keeps by asking: each month below its retention ends as an empty session, and a relay that still serves older ids by id gets a depth limit ([#history-asks](#history-asks), [#spot-checks](#spot-checks)). A deeper probe would give such a relay no history at all.

Why step 4 follows only an empty step 3: the flag claims "answers a broad filter with an immediate empty `EOSE`" (below), and ends the live subscription. A relay that ignores `until` and sends newer events, stays silent, or answers `CLOSED` has not made that claim; flagged, it would lose the live coverage that it serves.

Why step 4 also uses ids held elsewhere: a relay that refuses broad filters never gives a fresh installation a sighting, so it never has a known id there. Without the pool it would stay class `live` with open live sessions that claim a stream the relay never sent.

**Limits from measurement.** The page size starts at 500 (start value) and is written to `page`. A page that ends with `EOSE` with fewer events than asked, followed by a page that still has new ids, shows that the relay cuts at its own limit: `page` becomes that count ([#req-walk](#req-walk)). A request by ids carries at most 500 ids (about 33 KB). The client's NIP-77 frames are limited to the size of the largest frame the relay sent in step 2, at least 4,096 B (the smallest frame limit that the negentropy reference implementation accepts) and at most 500,000 B (the strfry frame). A relay that closes the socket or answers `NOTICE` right after one of our NIP-77 frames halves its frame limit, down to 4,096 B, until the next probe; a `NOTICE` that refuses the request ([#backoff](#backoff), rule 5) halves nothing, as a refusal says nothing of the frame size. From v0.5 a NIP-11 `max_limit` below 500 in the census's latest `nip11` check lowers the first page size; it is a hint, and the measured value wins.

**Broad filters refused.** A relay that serves an id by `ids` but answers a broad filter with an immediate empty `EOSE` ignores us for every filter that is not by id: nostr-rs-relay with `limit_scrapers`, which its configuration recommends, does this for a filter with fewer than 2 of ids, authors, kinds and tags (from its code). A live subscription there stays open and receives nothing, so it would claim coverage it does not have. A flagged relay gets no live subscription and no `REQ` walk; it keeps NIP-77 if step 2 passed, and it serves bodies to the body fetcher by id. `status` and `relay show` name the flag.

The probe runs when the actor starts a relay with no class, every 7 days, and after 3 NIP-77 errors in a row. Two rules move a relay down one class until the next probe: history requests that end 3 times in a row without `EOSE` ([#req-walk](#req-walk), rule 8); and 3 sessions in a row of one method that end `violation` or `inconsistent` (`nip77` → `paged`, `paged` → `live`; [#spot-checks](#spot-checks)), except an `inconsistent` session below a depth limit. The result goes to the relay's status row: `class`, `probed_at`, `page`, `auth_required`, the broad-filters flag ([data.md#postgresql](data.md#postgresql)). A new probe clears the depth limit. `bigbrotr relay probe` prints the probe; it writes the class only when collect is not using that relay at that moment. It dials through the same budget as the roles ([#limits](#limits)).

```
$ bigbrotr relay probe wss://nos.lol
wss://nos.lol · relay 17 · clearnet
  live     REQ {"limit":0} → EOSE in 212 ms                         ✓
  nip-77   NEG-OPEN last 1 h, empty set → 3 rounds, 3,912 ids in 1.4 s · largest frame 125,184 B ✓
  history  REQ until now−1h limit 1 → 1 event (2026-12-09 21:14:07)  ✓
  class    nip77 (was nip77) · access anon · page 500 · broad filters served · next probe 2026-12-16
```

`relay probe --json` prints `bigbrotr.relay.probe/1`: the URL, the class, `auth_required`, `page`, the frame limit of a `nip77` relay, and the broad-filters flag (`null` when the probe had no id to ask). A probe with no class prints a problem and writes nothing: a refusal (`relay-refused`), no answer to measure (`relay-unreachable`) and no class after 180 s (`relay-timeout`: a silent relay ends four steps of an open timeout and a silence in 160 s; a relay that keeps a step alive with `EVENT`s of its subscription, the only frames that start its silence again ([#req-walk](#req-walk), rule 8), or a NIP-77 relay with many slow rounds, each with its own silence, reaches it) exit 1; a host whose address the dial guard refuses (`blocked-address`) exits 2.

`relay probe` prints no `nip-11` line before v0.5. From v0.5 it adds one line from the census's latest `nip11` check (software, `declared_nips`, `max_limit`), marked as declared, not measured ([census.md#checks](census.md#checks)).

Names: the method values in the data are `live`, `req`, `neg` (like the `NEG-*` messages); the relay classes in the CLI are `nip77`, `paged`, `live`. A class is a property of a relay; a method is a proof about data.

Tests: `probe::classify` (case table of the four answers), `probe::broad_filters_refused` (a replay relay that answers broad filters with an empty `EOSE` and serves ids: flagged, no live subscription, no walk; run twice: with a known id of that relay, and on a fresh database with no sighting of it, where step 4 uses the ids held elsewhere), `probe::until_ignored_is_not_paged` (a replay relay that returns its newest event for any `until`: step 3 does not pass), `probe::page_from_short_page` (a replay relay that cuts at 300: `page` becomes 300).

Release: v0.2 (the probe and the limits from measurement), v0.5 (the NIP-11 hint and the `nip-11` line).

<a id="dial-guard"></a>
## Connection and the dial guard

Every byte from a relay is hostile. A relay URL never reaches a private, loopback or reserved address. collect dials through the one function `net::dial`; its full rules, the address table and the shared test vectors are in [census.md](census.md#dial-guard). This section adds what is specific to a relay socket.

Procedure for one connection (clearnet):

1. Resolve the host once (A and AAAA) with `hickory-resolver` and the host's resolver configuration ([census.md#dial-guard](census.md#dial-guard)). An IP literal in the URL counts as the answer.
2. Check every answer against the address table of [census.md](census.md#dial-guard) (mapped and NAT64 forms by their embedded IPv4).
3. If any answer is in a blocked range, the connection is refused with reason `blocked-address`; the relay goes on the failure ladder ([#backoff](#backoff)). Why all answers: a name that returns one public and one private address is a rebinding attempt.
4. Check the per-host and per-address budgets and the host's refusal pause ([#limits](#limits), [#backoff](#backoff)); a connection that has no room waits.
5. Connect to a checked address, both families by RFC 8305: the first IPv6 address first, the first IPv4 address 250 ms later when no TCP connection exists yet; the first that completes wins ([census.md#health-evidence](census.md#health-evidence)). A broken AAAA record costs 250 ms, not the connection. TLS SNI and the HTTP `Host` header keep the host name. The connection never resolves the name again.
6. The WebSocket upgrade carries the `User-Agent` of [#user-agent](#user-agent) and must return `101`. HTTP 429 or 403, and HTTP 503 with a `Retry-After` header, are refusals: the host pauses, and health does not change ([#backoff](#backoff)). HTTP 503 without `Retry-After`, and any other status, are failures with reason `http <status>` on the failure ladder. The census reads a 503 without `Retry-After` as `limited` while this installation holds a socket to the host and the relay answered in the last 7 days, and as a failed round otherwise, so a relay whose process is gone behind a proxy that answers 503 still becomes `down` and then `dormant` ([census.md#refused](census.md#refused)). collect does not follow redirects on a relay socket: a `3xx` is a failure with reason `http 3xx`. Why: the URL is the relay's identity. (census follows NIP-11 redirects with the same guard on each target, [census.md](census.md).)
7. `wss` needs a valid certificate chain for the host name, checked against the `webpki-roots` trust roots compiled into the binary, never the system store. Why compiled in: the static musl binary has no dependable system store, and the same roots give the same result on every host. A certificate error is a connection failure with reason `tls: <cause>`. Why: an attacker in the middle could omit events and make a false absence. census records certificate facts separately ([census.md](census.md)).

Test vectors specific to collect (`net::dial`, each one a test; the address vectors are in [census.md](census.md#dial-guard)):

| Input | Answer from DNS | Result |
|---|---|---|
| `wss://relay.example.com` | `93.184.215.14` | connect to `93.184.215.14`, SNI `relay.example.com` |
| `wss://rebind.example` | `127.0.0.1` | refused: `blocked-address` |
| `wss://mixed.example` | `10.0.0.5`, `93.184.215.14` | refused: `blocked-address` (one blocked answer) |
| `wss://[::ffff:192.168.1.1]` | — | refused (mapped private IPv4) |
| `wss://[64:ff9b::a00:1]` | — | refused (NAT64 of `10.0.0.1`) |
| `wss://[2002:c0a8:101::1]` | — | refused (6to4 of `192.168.1.1`) |
| `wss://[fe80::1]` | — | refused (link-local) |
| `wss://100.64.1.1` | — | refused (shared address space) |
| `wss://relay.example.com` | `93.184.215.14`, then `127.0.0.1` on a second lookup | the second lookup never happens: one resolution per connection |
| `wss://relay.example.com` | `93.184.215.14`; upgrade answers `301 Location: ws://127.0.0.1/` | refused: `http 3xx`, no redirect followed |
| `wss://relay.example.com` | `93.184.215.14`; upgrade answers `429`, `Retry-After: 120` | refused class: host paused 120 s, no failure counted |
| `wss://relay.example.com` | `93.184.215.14`; upgrade answers `503` without `Retry-After` | failure `http 503`: the failure ladder; for the census a `limited` round while collect holds a socket to the host, else a failed round |
| `wss://relay.example.com` | AAAA `2a01:4f8::1` (no answer), A `93.184.215.14` | IPv4 starts 250 ms after IPv6 and wins; the `open` row records `family = v4` |
| `ws://<56-char v3>.onion` | — | the name goes to the SOCKS5 proxy unresolved; no public DNS query (v0.5; before v0.5 collect connects to clearnet only and refuses an overlay URL before any dial) |
| `wss://<56-char v3>.onion` | — | through the SOCKS5 proxy, then TLS with SNI the onion name and the normal certificate checks; a self-signed certificate fails with reason `tls: <cause>` and no upgrade is sent (v0.5) |

Overlay names never touch public DNS: the full name goes to the SOCKS5 proxy (`socks5h`). The proxy address is infrastructure from the environment, not a relay URL, so the guard does not apply to it.

Engine endpoints (step 8 of [census.md#dial-guard](census.md#dial-guard)). At start, once the engines answer, collect takes each host of the two engine URLs (`store::engine_hosts`) and resolves it as its engine client does: an IP literal is its own answer; any other text goes to the system resolver (`getaddrinfo`), not to `hickory-resolver`. Why: a legacy number form (`2130706433`), a scope id (`fe80::1%eth0`) or a one-label name of a search domain (a Compose service) reaches an engine only by the rules of `getaddrinfo`. Every answer of every host goes to the guard, A and AAAA. A host with no answer is an engine that does not answer: collect tries again for 60 s, then exits 1; no relay is dialled before. The addresses are read once per start: an engine that moves to a new address while collect runs is refused from the next start of collect. Loopback and the private ranges of a Compose network are in the address table, so this gap is only for an engine on a public address that changes while collect runs: a layout that the product does not support before its trigger, which then resolves the hosts again while a role runs ([deploy.md#more-than-one-host](deploy.md#more-than-one-host)). Tests: `collect::engine_address_refused`, `collect::engine_name_gives_every_address`, `collect::engine_name_resolved_as_its_client_does`.

The release binary has no switch to allow blocked ranges. Tests that talk to the replay server on loopback or on a Compose network, the load test included, use a build with the Cargo feature `test-dial`. That build differs from a release build only in the allow list of the guard: loopback and the Compose test network are allowed, every other rule stays. The release build job of hosted CI checks the release binary without the feature: it adds `127.0.0.1 loopback.bigbrotr.test` to `/etc/hosts`, gives the binary `wss://loopback.bigbrotr.test`, and expects the refusal `blocked-address` from the guard at dial time (the resolver of the guard reads `/etc/hosts`). The guard judges the resolved address, and an IP literal in the URL counts as the answer, so a URL with a literal blocked address such as `wss://127.0.0.1` is refused in the release image like any blocked address. URL rule R10 already refuses it before it enters the registry ([census.md#url-rules](census.md#url-rules)), so the same job checks both: `wss://127.0.0.1` refused, and `wss://loopback.bigbrotr.test` refused with `blocked-address`, which proves the guard itself.

Connection limits: open timeout 10 s on clearnet, 30 s on Tor. WebSocket limits (message `max_event_size` + 1 KiB, 2 MiB inside a NIP-77 session, send buffer 1 MiB, `SO_RCVBUF` 128 KiB) are in [flow.md#path](flow.md#path). `permessage-deflate` is not used (the WebSocket crate does not implement it); it is a later row with the trigger "history stuck at `bandwidth` for 7 days".

Release: v0.1 (guard, vectors, the two-family dial of RFC 8305), v0.2 (refused upgrade answers), v0.3 (the per-family outcomes in the `checks` rows, [census.md#health-evidence](census.md#health-evidence)), v0.5 (Tor).

<a id="user-agent"></a>
## What relays see

A relay operator sees the connections of an installation and nothing else. So the installation names itself on every connection, and its total load on one relay is written down and enforced ([#limits](#limits)).

Every WebSocket upgrade and every HTTP request of the installation (collect, the census checks, the NIP-11 fetch, the write probe) sends one header:

```
User-Agent: bigbrotr/0.3.0 (+https://bigbrotr.com/operators)
User-Agent: bigbrotr/0.5.0 (+https://bigbrotr.com/operators; mailto:ops@example.org)
```

- The URL is one constant in `net`: the operators page `https://bigbrotr.com/operators` of the documentation site `https://bigbrotr.com` ([product.md#project-choices](product.md#project-choices)). That page says what BigBrotr asks of a relay and how often (the budget table of [#limits](#limits)), how to slow it down (HTTP 429 with `Retry-After`, or `CLOSED rate-limited:`; both are obeyed per host, [#backoff](#backoff)), how to block it (by this `User-Agent` token, with HTTP 403), and what a block costs the relay after that: a relay that answers only 403 for 7 days gets no new connection from collect, only one census check a day, and after 30 days of refusals it is `dormant` with the reason `refused-30d` ([#backoff](#backoff), rules 6 and 7).
- With `[identity] contact` set (from v0.5, [config.md#identity](config.md#identity)), the contact follows after `; `. Without it the header names the software and the operators page only, and `config check` prints `relays see: bigbrotr <version>, no operator contact`.
- Never a browser value, never a random value, never a value per session. A relay operator must be able to recognise, rate-limit or block the installation; an installation that hides leaves the operator only an IP ban, and the product only the signal "down".

The identity on the Nostr layer (the identity key that answers NIP-42 when `auth = "on"`) is in [#auth](#auth).

Tests: `net::user_agent_on_every_request` (a replay relay records the headers of every upgrade and every HTTP request of collect and census: all equal the constant form, with the contact only when set).

Release: v0.3 (the header and the operators page), v0.5 (the contact from `[identity]`).

<a id="backoff"></a>
## Socket states, retries and refusals

Two levels, never mixed:

- The **registry state** (`relay.state`: `active`, `dormant`, `alias`, `blocked`) and the **health** (`up`, `flaky`, `down`, `unknown`) are written by the census only ([census.md#life-cycle](census.md#life-cycle)). collect never writes them. At v0.1 and v0.2 there is no life cycle: listed relays stay `active`.
- The **socket state** lives in the actor's RAM and in the per-relay status row: `probe`, `connected`, `backoff` (waiting on the failure or violation wait), `refused` (its host is paused), `revisit` (no live socket: live budget or address cap, [#relays](#relays)). After a restart every active relay starts again from `probe`.

**collect's evidence for the census.** From v0.3 collect writes the outcome of each new connection it opens as rows of the census table `checks` ([data.md#census-tables](data.md#census-tables)), through its own writer, in its own epochs (chain step 3, [flow.md#epoch](flow.md#epoch)), with `method` = `collect-v1` (the check definition of collect's connections, [census.md#checks](census.md#checks)):

- one `open` row for every new connection (live, history, audit, body fetch): `ok`, or `fail` with its reason (`timeout`, `dns`, `tls`, `http`, `blocked-address`, …), or the refused answer (`rate-limited`, `http` with its status), with `ms` and the phase times on the clock of [census.md#checks](census.md#checks), the address and family used, `cdn`, `host_sockets`, and the kept headers of an answer other than 101;
- for a new live connection, one `read` row from the answer of its live `REQ`: `ok` on `EOSE` or an event, `CLOSED` with its prefix, or an `AUTH` challenge (an answer, [census.md#health-evidence](census.md#health-evidence)), with `auth_challenge`;
- one `live` row per relay and 5-min UTC bucket in which a socket of collect to the relay (live, history or audit) received an `EVENT`, an `EOSE`, an `OK`, a `NEG-MSG` or a pong: `at` the first, `last_at` the last, `events` the `EVENT` count. It is written when the bucket ends, and at a clean stop for the bucket in progress.

The census judges the rows of each round by `at`, together with its own checks: a reconnect whose live `REQ` got an answer is an answered round, a connection that opened with no `read` row (history, audit, body fetch) is no round, three failed reconnects in a row are one failed round, and a refused reconnect never counts. A `live` row makes every failed or refused fresh connection of its round a `limited` round on its own, which does not count toward the three: a relay that answers on a socket of collect is never judged by the connections it limits. A round that the canary makes `unknown` discards the collect rows of its time too, so a local outage of the host never turns collected relays `down`. So the socket that collect already holds gives the fast signal, the census needs no extra connection to a relay that collect reads, and every health change has its evidence in kept rows. The status row (`relay_status`, [data.md#postgresql](data.md#postgresql)) keeps the last outcome and `failed_run` only as counters for `status`; the census never reads them as evidence. At v0.2 there is no census and no `checks` table: the status row holds the outcome alone.

**Three classes, one function.** `core::retry` gives the next wait for each class of close. collect and the census use the same function.

| Class | Answers | Wait (start values, ±20% random spread) | Health |
|---|---|---|---|
| failure | socket closed, TLS error, DNS error, timeout, `blocked-address`, `http 3xx`, HTTP 503 without `Retry-After` or another HTTP status outside the refused class on the upgrade, other `CLOSED`, two missed pongs, 3 silences in a row, `tor: proxy not reachable` | the failure ladder below | the census counts it ([census.md#health-evidence](census.md#health-evidence)), except `tor: proxy not reachable`, a local fault, and except when the round is `limited` (a socket of collect to the relay delivered in it, or the 503 rule) |
| refused | HTTP 429 or 403 on the upgrade, or HTTP 503 with a `Retry-After` header; `CLOSED` with `rate-limited:`; a `NOTICE` that contains `rate`, `limit` or `slow` and no other answer to the request ([census.md#refused](census.md#refused)) | the host pause: the first pause is the larger of 60 s and the relay's own value (`Retry-After`, or the `rate-limited` milliseconds parameter of NIP-01), and a relay's own value is obeyed up to 24 h; each further refusal in a row doubles the pause, up to 6 h | never changes |
| violation | the 1% rule ([#verification](#verification)); unserved ids above 1% of the need ids and at least 10 ([#nip77](#nip77)); a sampled announced id not served ([#spot-checks](#spot-checks)) | 15 min, doubling up to 24 h | never changes; only the user blocks |

The spread keeps 1,000 relays that fail together (one provider, one network) from returning at the same instant. The spread never ends a refusal pause before the relay's own value: that value is obeyed. A successful request (an `EOSE`, an `OK`, a complete NIP-77 round, a live session that started at its first event: no `EOSE` within 30 s, [#live](#live)) resets the failure ladder and the refusal wait of that relay or host.

**The failure ladder.**

| Time since the first failure in a row | Wait between attempts |
|---|---|
| the first hour | 2 s, doubling up to 15 min |
| from 1 h to 24 h | 1 h |
| from 24 h | 6 h |

collect follows the whole ladder for every relay it reads; its reconnects are the census rounds for that relay, so a relay that does not answer gets one schedule from one installation, not two. The census uses the same ladder only for the `down` relays that collect does not read ([census.md#cadence](census.md#cadence)). After 7 days down the census makes the relay `dormant`; collect drops its actor and never connects to it again until the census brings it back.

<a id="history-wait"></a>**The history wait.** The ladder above runs in the live loop of the actor. History has a wait of its own, in the scheduler, per relay and in RAM. While it runs, the plan gives the relay no new history session, so its window closes ([#scheduler](#scheduler), rule 2). Why: a relay that fails or violates at each history session would get a session at each step of the plan, its window would never close, and 2 such relays in 2 months of history would stop history for every relay.

| Run | What adds one | Wait |
|---|---|---|
| failures | a history session of the relay that covers nothing, ended by a close of the failure class on the relay's own history connection (its dial, its socket, silence, another `CLOSED`) | the failure ladder, by the count and the time since the first failure of the run |
| violations | a history session of the relay that ended `violation`; a body request to the relay past the 1% rule that ended no session of it ([#verification](#verification)) | the violation wait, by the count |

The relay waits while either wait runs. Only a history session of the relay that covers a window ends both runs. A successful request does not: a relay can answer every request and cover nothing. Every other end adds nothing and ends nothing: `refused` (the host pause holds the relay back), `budget`, `refused_auth`, `refused_size`, `refused_age`, `inconsistent`, and a NIP-77 session that ended because a body request to another relay did not go out ([#nip77](#nip77)): a relay does not wait for what another relay did. An id that the relay announced and did not serve is no failure either: its session ends by the rule of [#nip77](#nip77). A live recovery is no history session.

This wait is beside the ladder of the live loop, with its own counts: the two share no state, so a relay that does not answer gets the attempts of both, inside the new connections per relay of [#limits](#limits). The census still judges the reconnects of the live loop only: a history connection is no round. The history socket itself has no wait. A body request that a session of another relay sends to a waiting relay still goes out; each copy of its answer passes the whole verification chain, as every copy does.

**The refusal pause is per host and shared by both roles.** The limits of the common relay software are per IP address or per process, not per URL and not per role: khatru by default allows 1 new connection per 5 min per IP after a burst of 100 and answers HTTP 429 beyond it, and answers more than 20 filters a minute per IP with `CLOSED rate-limited:` (from its code). So a refusal pauses the whole host:

1. The role that gets the refusal writes the pause end (`refused_until`) and the current wait (`refused_wait`) into the relay status rows (`relay_status`) of every relay of that host ([data.md#postgresql](data.md#postgresql)). Both roles read them before every new connection and every new request to that host. collect reads them from one table in RAM that all its actors share: it writes each new pause of that table into the rows at once and again at each 10 s tick while the pause is in force, and takes the pauses of the rows into the table at its start and at each tick. So a pause whose write failed (PostgreSQL down) is written at the next tick and holds across a restart, and a pause that another role wrote holds in collect within 10 s. A write keeps the later end of two pauses of a host (`GREATEST`), so a pause written late never shortens a newer one. A refusal pause always wins over the connection budget ([#limits](#limits)).
2. During the pause no new connection and no new request goes to any relay of that host. Established live subscriptions stay open: they cost the relay nothing new.
3. A session whose next request cannot go out ends `refused` at the point reached ([#sessions](#sessions)). A live subscription closed with `rate-limited:` ends `refused`; after the pause the actor subscribes again and asks the gap as `req` ([#live](#live)).
4. collect's request rate to that host halves at each refusal ([#limits](#limits)). A refusal that comes while the pause of its host runs answers a request sent before the pause: it is counted and reported, and it lengthens the pause to its own value at most, but it does not double the pause or halve the rate again. So sessions of one host refused in the same instant are one refusal.
5. A `NOTICE` counts as a refusal only by its words, and only while a request of its socket waits and got no other frame of its subscription and no refused `NOTICE` yet: one `NOTICE` refuses every request that waits on its socket, and a request gives one refused `NOTICE` at most (its `CLOSED rate-limited:` still counts, rule 4), so a flood of them gives one pause and one report. A history request ends there, a live subscription stays open. Its text is relay input: it is counted, never logged.
6. The words follow one rule on every surface ([census.md#refusals](census.md#refusals)): "paused (rate limit)" while the relay's run of refused rounds is shorter than 7 days, "refuses this installation" from 7 days, never `down`; after 30 days of refusals the census makes the relay `dormant` with the reason `refused-30d`, and collect drops its actor. The rule is per relay, not per host. A round in which a socket of collect to the relay delivered is `limited`, not refused, so a relay that streams on its live socket while it refuses new connections stays `up` and is never shown as refusing.
7. A relay whose every refused round for 7 days was HTTP 403 on the upgrade: the census sets the pause of its host to 24 h (`refused_wait` = 86,400 s) and renews it at each further 403; while the pause is longer than 6 h, collect drops the actors of that host's relays that hold no open socket, so the census's daily re-check is the only new connection ([census.md#refusals](census.md#refusals)). A socket that is open and delivers is never closed by this rule. The first answer that is not a 403 ends the rule, and collect takes the relays up again from the probe. Why: the pause doubles only up to 6 h, so without this rule a relay that refuses the installation would still get about 4 connections a day for ever. The operators page states it ([#user-agent](#user-agent)).

Why a refusal never changes health: a rate limit is the relay operator's polite "slow down", not "down". Read as a failure, it makes a live relay `flaky`, `down` and `dormant`, and a retry every few seconds spends a new token each time and keeps the limit on. How common: the crawler of the test corpus, at about one connection per 4.6 h, got HTTP 429 from 36 hosts, 503 from 41, 403 from 17, and a `rate-limited` text from 18 in three months (measured, test corpus 2026-03-15 to 2026-06-15).

```
$ bigbrotr relay list --health down --sort since
URL                       STATE   HEALTH  DOWN FOR  SOCKET   ATTEMPTS  NEXT  LAST ERROR
wss://relay.example.net   active  down    6 d 23 h  backoff  58        4 h   tls: certificate expired
wss://nostr.example.com   active  down    2 h 05 m  backoff  14        55 m  dns: NXDOMAIN
wss://r.example.io        active  down    0 h 21 m  backoff  10        11 m  http 502 on upgrade
… 64 more · active 1,812 (up 1,702 · flaky 42 · down 68) · dormant 412 · blocked 3
$ bigbrotr relay list --socket refused
URL                       STATE   HEALTH  SOCKET   REFUSED FOR  NEXT  LAST REFUSAL
wss://paid.example.org    active  up      refused  0 h 16 m     8 m   http 429 on upgrade · Retry-After 600
wss://busy.example.com    active  up      refused  2 h 40 m     52 m  CLOSED rate-limited
… 3 more · hosts paused 5 of 1,240
```

STATE and HEALTH come from the registry; SOCKET, ATTEMPTS, NEXT and the last error come from the per-relay status row that collect writes ([flow.md#status](flow.md#status)).

Tests: `retry::ladder` (case table: wait after n failures and t since the first), `retry::refused_never_changes_health`, `retry::retry_after_honoured` (a replay relay answers 429 with `Retry-After: 120`: no connection and no request from either role to that host for 120 s), `retry::pause_shared_by_roles`, `retry::notice_words`, `retry::violation_ladder`, `ladder::down_relays_free_months` and `ladder::violating_relays_free_months` (2 relays that fail, or end `violation`, at each history session, each with its gap in its own month of history: both windows close, a third relay gets a third month, and each of the 2 gets the sessions of its wait, not one at each step of the plan), `retry::blocked_403_drops_actor` (a replay relay that answers 403 for 7 simulated days: the host pause is 86,400 s and collect drops the actor; one census check a day; an answer that is not a 403 gives it back; a relay of the same host whose live socket delivers keeps it), `evidence::collect_rows_are_checks` (every new connection of collect writes one `open` row, every new live connection one `read` row, every 5-min bucket with a delivery one `live` row; the census recomputes health from `checks` and `rounds` alone).

Release: v0.1 (failure ladder), v0.2 (the refused class with the shared host pause, the violation ladder, the history wait), v0.3 (the census executes the life cycle from collect's `checks` rows, `live` rows included; collect writes no state; rules 6 and 7).

Open: one ladder per relay for the live loop and history, which the plan reads, in place of the two. The ladder steps, the refusal waits and the `NOTICE` words are start values; the 7-day run of v1.0 on all relays sets them from the refusal measure ([#limits](#limits)), and the soak on staging reports the measure earlier ([code.md#staging](code.md#staging)).

<a id="live"></a>
## Live subscriptions

Live is one subscription per relay with `{"limit":0}`: nothing stored, only what arrives from now. It gives two things no other method gives: the arrival time of each copy in milliseconds, and old events that someone publishes late. A live session covers **arrival time** `[started, ended)`: from the reception of its `EOSE` (or its first event, or the end of 60 s of reading without a pause after a pause) to the instant it closed or reading stopped. Live never moves history coverage, which is on the other axis (`created_at`).

**The filter.** Live lists the kept kinds (those at a level other than `skip`) when they are at most 64 kinds in total; otherwise it asks for all kinds and drops the rest at admission: NIP-01 has no negation. With `default = "skip"` and a short list of kept kinds, live lists them; with another default it asks for all kinds, unless the rules skip all but 64 kinds or fewer. Why the count and not the default: the actor gets the resolved level of each kind (`KindPolicy`), not the default, and a listed filter is right whatever the default was. The recovery `REQ` of the live socket asks the same kinds. The filter is written in `sessions.filter` of each live session, with the kept kinds (key `kept`) when it lists them, else with the skipped kinds (key `skipped`; no key when no kind is skipped), so the absence of a kind that was not asked for stays unknown.

**A pause in reading ends the session.** collect stops reading a live socket when the relay's token bucket is empty, when no live permit is free, when the relay's cold quota is full ([flow.md#epoch](flow.md#epoch)), or when the chain cannot confirm (ClickHouse down). The relay does not wait for a reader that stops: nostr-rs-relay keeps 16,384 events of its stream for each subscriber and skips the rest without a message, and strfry closes a connection with more than 32 MiB unsent (from their code; nostr-rs-relay is the most common software by host, 673 hosts, measured on the test corpus NIP-11 documents). So a pause is a possible loss, and no session may cover it:

1. **The live pause limit.** When the actor has not read a live socket for more than 10 s in total within the last 60 s (start values; this is the live pause limit that code.md and the load test cite), the live session ends `interrupted` at the instant reading first stopped in that span. Each such pass of the limit counts once, also when no session runs: the sum starts again with the next stop, so a long stop passes the limit once. A stop that ends at the instant it began is no pause: it adds no unread time, it is never the instant at which a session ends, and it does not start the 60 s of rule 2 again.
2. A new live session starts on the same subscription only after the socket has been read without a pause for 60 s (start value); it starts at the end of those 60 s. The events read in those 60 s are stored as `live` copies, and no session covers that time. The gap up to the start of the new session is asked as `req` by the normal recovery below: from the instant reading stopped − 120 s, or from the start of an older gap that no recovery answered.
3. **No thrash.** A relay whose live session the pause limit ended 3 times within 1 h (start values; in the wait of rule 2, a pass of the limit while the token bucket holds the reads counts too) gets `CLOSE` for its live subscription for 1 h (the `sole_closed` mechanism of [flow.md#governor](flow.md#governor), for one relay); its socket stays open with pings. After the hour it subscribes again and asks one recovery `req` for the whole span (the recovery below). Why: a relay that stays above the token bucket would otherwise end and reopen a session about every 10 s, about 180 sessions and 180 recovery requests an hour, and its own recoveries would fill its request budget. Why the passes of the bucket in the wait count: such a relay never gives 60 s of reading without a pause, so the pause limit ends only its first session; counted by sessions alone it would keep its subscription for ever, read at the bucket rate with no session. A wait on collect's side (permits, cold quota, ClickHouse down) is no fault of the relay: past the session it ends, it closes nothing.
4. The disk guards do not hold sockets unread: past the history guard the relays above the sole-source value, and past the collection guard every relay, get `CLOSE` for their live subscription; their sessions end `interrupted` at that instant; the sockets stay open with their pings; on resume each relay subscribes again and asks its gap ([flow.md#give-up-order](flow.md#give-up-order)).

Why 10 s in 60 s: at the live rate cap of 500 events/s, 10 s is 5,000 events, under the 16,384 of nostr-rs-relay; and a sum over a window also catches a relay that floods above the bucket for minutes with many short pauses.

| Case | What collect does | Session status |
|---|---|---|
| `EOSE` arrives | The live session starts at the reception time of `EOSE`. | `open` |
| Events arrive before `EOSE` (the relay ignores `limit:0`) | They are `req` copies of a separate session. The subscription is replaced with one that has `since` = now, written in the session filter. The relay gets `req` visits of the last 48 h ([#scheduler](#scheduler)). | separate `req` |
| No `EOSE` within 30 s, but events arrive | The live session starts at the first event received, written in the filter. | `open` |
| `CLOSED` with `auth-required:` or `restricted:` | End of session. With `auth = "on"`, NIP-42 and a new session with `access = auth` ([#auth](#auth)). | `refused_auth` |
| `CLOSED` with `rate-limited:` | End of session; the host pause ([#backoff](#backoff)); after it, a new subscription and the recovery `req`. | `refused` |
| A `NOTICE` of the refused class | The host pause; the live subscription stays open and is read. | stays open |
| Other `CLOSED`, socket closed, TLS error, two missed pongs | End of session, failure ladder. | `interrupted` |
| Reading paused more than 10 s in 60 s (bucket, permits, cold quota, ClickHouse down) | Ends at the instant reading stopped; after 60 s of reading without a pause a new session and the recovery `req`; the third such end within 1 h: `CLOSE` for 1 h, then one recovery `req`. | `interrupted`, then a new `open` |
| `CLOSE` sent by a disk guard | Ends at that instant; the socket stays; on resume a new subscription and the recovery `req`. | `interrupted` |
| More than 1% invalid ids or signatures | Close, violation wait from 15 min. | `violation` |
| 24 h since the session opened | Close the subscription and open a new one on the same socket; the switch is covered by the recovery `req` (below). | `ok`, then a new `open` |
| Clean stop of collect | Each session closes at the last confirmed instant W. | `ok` |
| Crash | At restart, open sessions close at W, or at the relay's `pinned` time if it is earlier. | `interrupted` |
| Relay flagged `broad filters refused` | No live subscription ([#class](#class)). | — |

**Who sets the status of a live session.** The actor ends each live session and sets its status and its `ended`; collect changes neither. collect tells the actor why it stops (`Stop`, [code.md#interfaces](code.md#interfaces)): at a clean stop or a migration announcement the live session ends `ok`, at a registry change it ends `interrupted` ([#relays](#relays)). With both, `ended` is the instant the actor stopped reading, and every open `req` or `neg` session ends `interrupted`. collect sends a final row to the chain only when W covers its `ended`, and from v0.2 never before an earlier row that moves the same cursor ([flow.md#move-order](flow.md#move-order)); after the last actor has ended it moves W to the end of the last session. So at a clean stop each session closes at W or before. A session that no actor ended is closed by the repair at the next start ([#start-stop-crash](#start-stop-crash)).

**Keepalive.** Every live socket sends a WebSocket ping every 60 s. Two missed pongs close the socket; the session ends `interrupted` and the normal recovery runs. Why: a half-open socket without a ping looks like coverage that does not exist. The 24 h renewal catches a relay that keeps the socket but drops the subscription.

**Live subscription ids.** The first live `REQ` of a socket has the id `live`. A live `REQ` after a `CLOSE` of the actor (the 24 h renewal, a `CLOSE` of collect, of a disk guard or of the no-thrash hour) has an id of its own: `live-<n>` for the one that n others preceded on the socket. A live `REQ` after a `CLOSED` of the relay, and the `REQ` that replaces a subscription that ignored `limit:0`, keep the id. A `CLOSED` or an `EOSE` of the closed id answers nothing. Its events are copies of the switch of the 24 h renewal until the first answer of the new id, as the events of the new id are then (the relay sent them before it read the `CLOSE`); else they answer nothing. Why: NIP-01 allows a relay to answer a `CLOSE` with `CLOSED`, and the relay can send it after it read the next `REQ`; with one id that `CLOSED` would end the subscription that replaced the closed one, and the socket with it.

**Recovery after a gap.** When a live subscription comes back, the actor asks `req` for the gap: `since` = the start of the relay's oldest gap that no recovery answered − 120 s, `until` = the time of the request. In a run that start is the end of the live session that opened the gap; a later recovery of the same gap asks from the same start. Every recovery of a relay asks from that start, whatever ended the live session (a drop, the pause limit, the no-thrash hour, a disk guard, the 24 h renewal): its `EOSE` ends the gap up to its request, so a recovery that asked from a later time would end a gap that it did not ask. The `EOSE` of a recovery sets the start to the earliest time, at or after the recovery request, that no live session read; when there is no such time, it clears the start. A live session reads only from its own start to its own end. So that time is one of two. When no live session runs at the request, it is the time of the request. When one runs, it is the first end of a live session after the request: the first, not the last, whatever ended the session and whatever subscription a later session belongs to; when the pause limit puts that end before the request, it is the time of the request. A session that opens after the request moves nothing: the session of the 60 s restart (rule 2 above) and the session of a later subscription did not read the time before their start. There is one exception: a live subscription that still waited for the answer to its `REQ` when the recovery `REQ` went out (its `REQ` sent, no `EOSE`, no first event after 30 s, and no `CLOSE` or `CLOSED` for it yet). It was open at the relay from before the request, so when its session starts, that session has read the time from the request on: the request time is no gap start any more, before the `EOSE` of the recovery or after it. So the order of the two `EOSE`s changes nothing and the actor asks no second recovery. The `REQ` that replaces a subscription that ignored `limit:0` continues that subscription; a live `REQ` after a `CLOSED` or a `CLOSE` (so also the `REQ` of the 24 h renewal) is a new one, and its session is no exception. A subscription whose session the pause limit ended has its answer, so its 60 s restart is no exception either. A recovery that ends with no `EOSE` (a `CLOSED`, a lost socket, a newer recovery in its place) changes no start. Each recovery `REQ` of a socket has its own subscription id: `gap` for the first, `gap-<n>` for the one that n others preceded on the socket. A newer recovery goes out after a `CLOSE` of the one that still runs. A frame of an earlier recovery (its `EOSE`, an event, a `CLOSED`), which the relay can send after the newer `REQ`, answers nothing. Why: a relay replaces a subscription of the same id and sends one `EOSE` only (NIP-01), so with one id the `EOSE` of the earlier request would end the newer recovery and clear a gap up to a time that no answer covered. The next recovery asks the gap from the start that is kept. After a start it is the earliest of W, the relay's `pinned` time and its live cursor `pos` (below); at v0.1 it is W. The 120 s margin covers the usual clock error of relays and authors; the dedupe map recognises the repeated copies. A relay with a live socket gets no other recent walk: the windows of its recoveries are its recent revisit ([#recent-walk](#recent-walk)). Events of the gap get method `req` and lose only their arrival seconds, inside the limits below. The recovery request counts in the host's request budget like any other ([#limits](#limits)).

**The session of a recovery.** The recovery is one `REQ` with no `limit`: no page walk ([#req-walk](#req-walk)) and no spot check ([#spot-checks](#spot-checks)). A relay ends its answer at its own page (500 events on strfry), so an `EOSE` does not prove that the relay holds nothing more in the window. So the `req` session of a recovery claims no window ([#sessions](#sessions)). It ends `interrupted` at its `EOSE`, and also when the socket closes or the actor stops first, each time with `t_from` = `t_to` = `until` + 1. Its asked window is the `since` and `until` of its `filter`. A reader of the record can conclude only this: the relay served each event that has a `req` sighting from the session. An event of the asked window without such a sighting is `unknown` (`not_asked`), never `absent` ([data.md#presence](data.md#presence)). The live sessions before and after the gap cover arrival time only. A live recovery is the `req` row whose `t_to` is above the second of its `started`; no other row has that shape. From v0.2 its asked window, `[since, t_to)`, is history work ([#history-asks](#history-asks)): history asks each second of it again, by the method of the relay's class and with its spot checks, until a closed history session holds it; that session's row claims what it covered. Why: the answer of a `REQ` with no `limit` ends at the relay's own cut, 100 to 1,000 events measured, newest first, so it loses the oldest events, the start of the gap; on the busiest relays the 120 s margin alone holds more (`DECISIONS.md`, the live gap row).

**Limits at v0.1, and the kept start of a gap (v0.2).** At v0.1 a gap is complete only when the relay sends all of it in one answer and the `EOSE` of that answer comes before collect stops. Two cases lose part of a gap, and no row claims that part. First: a gap with more events than the relay's page; from v0.2 history asks that part again ([#history-asks](#history-asks)), except with `since = "none"` and on a relay that has no history (class `live`), where it stays `unknown`. Second: a stop, clean or not, while a relay has a gap that no recovery answered: the relay is down on the failure ladder, or its recovery waits, was refused (`CLOSED`) or was cut. The next start asks from W − 120 s, W is past the start of the gap, and no request asks the span before W − 120 s again (`collect::kill_during_gap`). From v0.2 the second case is closed. The live cursor `pos` of a relay ([data.md#postgresql](data.md#postgresql)) holds the start of its oldest gap that no recovery answered, NULL when there is none. The actor keeps that value, asks each recovery from it, and reports it with the final row of each live session and each recovery. collect sends it as the cursor move of that row, in the row's chain item, so it commits in the epoch transaction of that row and waits with the row for its relay's cold rows ([flow.md#cold-wait](flow.md#cold-wait)). The move changes only `pos`, and a `pinned` move only `pinned`, so when both of one relay fall in one epoch, both commit. The moves of one relay's live cursor are written in the order in which its actor reported them ([flow.md#move-order](flow.md#move-order)). So the start of a gap is written once the live session that opened it is acknowledged, and NULL once the recovery that answered it is acknowledged with its sightings. A crash can lose only the last of these moves. A lost NULL asks an answered gap again, and the cost is copies. A lost start is the case of a crash in an open live session: the `pos` statement of the next start writes W or `pinned` in its place. W can be past the lost start by the time that the actor ended the session in the past: at most 60 s for the pause limit, inside the 120 s margin, but up to about 180 s for two missed pongs, which end the session at its last frame. So the `pos` statement starts the gap of a stop 180 s before W: a crash while a socket is silent, or before the row of such an end is acknowledged, still asks from 120 s before the last frame (at v0.1 it asked from up to 60 s after it). The `pos` statement: at start, before the first epoch, collect sets the live `pos` of each relay to the earliest of W − 180 s, the relay's `pinned` time and its `pos`. Why: the gap of the stop starts where the stop ended the live coverage of the relay: at W, up to 180 s before it for a session that two missed pongs ended and whose row the stop lost, or at `pinned` when the stop lost its cold rows. Cost: each start asks each relay 180 s more, copies that the dedupe map recognises (`collect::kill_during_silence`: a replay relay that stops its pongs and its events, `NoPong`, and gets an event 150 s before W; collect is killed after two missed pongs ended the session and before its row is acknowledged; the next start asks from W − 300 s, and the event has a `req` sighting of that relay). Step 6 asks from that `pos`, so the start that is asked is the start that is kept until a recovery answers, also when `pinned` is cleared before that. A missing W or a W of 0 writes nothing: no live row was confirmed, and no gap is asked ([#start-stop-crash](#start-stop-crash), step 6). A clean stop ends each live session `ok` and opens no gap in the actor: the next start asks from W − 300 s, and W is the end of the last session. An actor that starts in a run (from v0.3: a relay that becomes `active`, [#relays](#relays)) starts after the relay's earlier actor has ended, from the start that this actor last reported, else from the relay's live `pos`. A relay with no live socket (from v0.3: `revisit`, or broad filters refused) keeps its `pos` until it gets one; its first recovery then asks from it, inside the page limit above. A `pos` is never after W, so no cursor is beyond the acknowledged data.

**Live rate per relay.** A token bucket per relay: 500 events/s, burst 5,000. The unit is events because events cost CPU (one id and, if new, one signature each); the message limit (`max_event_size` + 1 KiB) already bounds bytes. 500/s is about 4 times all new events of the network at the planning rate (116/s, estimate). A relay that stays above the bucket loses its live session by the pause rule, then its live subscription for an hour at a time by the no-thrash rule, and its excess comes in by history, under `bandwidth`. An internal constant, 100 to 2,000, not a configuration key.

Tests: `live::keepalive`, `live::recovery_from_gap`, `live::pause_ends_session` (a replay relay with a 16,384-event buffer that drops for a slow reader; a 60 s stall of the chain: the live session ends at the stall start, and every event the relay dropped arrives as `req`), `live::guard_closes_subscriptions` (at each disk guard no live socket is held unread; resume asks every gap), `live::no_thrash_above_bucket` (a replay relay sends 600 events/s for 1 h: at most 3 live sessions ended by the pause limit, then `CLOSE` for 1 h and one recovery `req` for the span; row 0 of the load test passes for it).

Release: v0.1 (live, keepalive, recovery), v0.2 (token bucket, renewal, the pause rule, the 60 s restart and the no-thrash rule, `CLOSE` at the disk guards, the kept start of a gap).

Open: the recovery margin (120 s) is checked in v0.2 by counting copies that arrive between W − 10 min and W − 120 s. How many recoveries a relay has, and so what asking each recovery window again costs: the record of the 65-minute v0.2 run ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 4) gives the drops per hour, not the 24 h renewal, which adds at least one recovery per relay and day; one recovery window costs 2 to 31 pages (measured, `DECISIONS.md`). The pause limit (10 s in 60 s), the 60 s restart and the no-thrash rule (3 in 1 h) are checked by load test rows 0 and 5 ([flow.md#load-test](flow.md#load-test)).

<a id="req-walk"></a>
## History by paged REQ

A relay without NIP-77 is read by pages. NIP-01 sorts newest first, with `since` and `until` both included, and a maximum page that the relay decides (500 on strfry, 5,000 by default on nostr-rs-relay, from their code).

Walk rules:

1. The walk starts at the top of the window (`t_to`) and moves back.
2. Page n sets `until` to the oldest `created_at` of page n − 1, **included**. The boundary second is asked twice; ids already seen are dropped, so no event of that second is lost. A page shorter than the page size whose events are all already seen and all at the `until` second means that second is complete: the next page sets `until` to that second − 1. An event of a kind at `skip` ([#levels](#levels)) is no copy, but admission read its id and `created_at` (steps 1 to 4 of [#verification](#verification)), so it is an event of its page as any other: it moves `until`, it is seen or new by its id, and a page of only such events is no empty page. It is counted `skipped` once, not again when its second is asked again. Outside the window of the request it moves nothing, as an event that fails admission. Why: a relay keeps the kinds that `encrypted = "skip"`, a kind rule or `default = "skip"` drop, and a walk that took them as failed events stopped `interrupted` at a page of only them, covered nothing, and asked the same window again at the next plan step (#1784).
3. Only `EOSE` ends a page. A walk ends at an **empty page** or at an `until` below `since`, and only together with its spot check ([#spot-checks](#spot-checks)). A short page with new ids is not the end: some relays cut below their limit.
4. Page size = the relay's `page` ([#class](#class)): 500 (start value) until a page shows a lower cut. A page that ends with `EOSE` with fewer events than asked, followed by a page with new ids, sets `page` to that count. NIP-11 is not read for it. When that short page was one that rule 2 took as a complete second, the cut shows that the second filled a page: the walk asks it as a saturated second (below), then asks again under it. A cut that no later page shows (no event of the window under that second) stays unseen; the spot check is the guard there.
5. **One history subscription per relay, pages in sequence.** A relay has at most one history subscription at a time, on its one history socket, with at most one request in flight. The recent revisit, the backlog, the audit and the spot checks of that relay take turns on it. Each request (a page, a spot check, a request of a body fetch) has a subscription id of its own: when the relay holds the subscription of the request before open (after its `EOSE`), that subscription gets its `CLOSE` first. A frame of an earlier subscription answers nothing: it is counted in the session's bytes and dropped. Why the new id: after an `EOSE`, NIP-01 lets a relay push new events that match the open filter until it reads the next request; with one id they come as events of the next page, out of its filter when they lie above its `until` (rule 9) and moving its boundary when they lie below it (measured on a replay relay, #1652: 242 events published during a walk gave 242 of the 243 events of one page out of filter, and 7 of 40 walks ended `violation`). Why one subscription: at network scale `bandwidth` is the limit, not the number of walks, so parallel walks on one relay add no throughput; they only put deep scans in parallel on one machine, and a single-relay installation would hit its own relay with several.
6. **The request ceiling.** Every request (a `REQ`, also the one of the next page; a `COUNT`; a `NEG-OPEN`; a request by ids) counts in the host's request budget ([#limits](#limits)). A request without room waits. Waiting for room is not silence: the silence clock runs only while a request is out.
7. A request goes out only if the actor holds the permit for its expected answer ([flow.md#permits](flow.md#permits)). Without a permit the request does not go out, so the silence rule never fires because of our own brake.
8. **Silence.** 30 s without an answer inside a request (90 s on Tor) closes it as `interrupted`, with a gap at the point reached. The answer of a `REQ` is an `EVENT`, the `EOSE` or a `CLOSED` of its subscription; each `EVENT` starts the 30 s again. Any other frame (a ping, a `NOTICE` that refuses nothing, an `OK`, a frame of another subscription) does not, so a relay that sends only such frames is cut at the limit, as a NIP-77 session is ([#nip77](#nip77)). After 3 sessions in a row that end this way, the relay becomes class `live` until the next probe. Silence is never treated as `EOSE`.
9. **Out of filter.** An event outside the window or outside the asked kinds is counted and dropped: no row, no boundary moves. Above 1% of a page, the session ends as `violation`. An event of a kind at `skip` is counted `skipped` instead (rule 2), and an event of a kept ephemeral kind, which history never lists ([#levels](#levels)), is a copy, as on a walk over every kind: a relay that ignores `kinds` sends both to a walk that lists the kept kinds.
10. An event with `created_at` = 2^64 − 1 is read only by `REQ` (it cannot enter a NIP-77 set).
11. NIP-67 `EOSE` hints are not read (a later row; a session status for them is a new enum value and needs no table rewrite).

**The saturated second.** If a relay holds more events in one second than its page, `until` cannot split that second. A full page whose events all have the same `created_at` becomes a saturated gap; the same second is then asked once per kind present, never a kind at `skip` or an ephemeral kind ([#levels](#levels): history never asks for one). If one kind still fills a page, the gap stays, with the second and the kind written in the session `filter` (key `saturated`). A walk with a kinds list then asks the kinds of its list that were on no page, together, at that second; a full page of them is split the same way, and a full page with none of the kinds asked (only events of a kind at `skip`, from a relay that ignores `kinds`) leaves each kind asked a gap, as the same request would get the same page; when no request fills a page, the second is complete and no gap stays. A walk over all kinds cannot ask the kinds that were on no page (NIP-01 has no negation), so its second stays a gap even when no kind fills a page. Then the walk goes on with `until` = that second − 1, so it never loops on one second. A spot check leaves out the ids of a saturated second: the walk claims nothing there.

```mermaid
stateDiagram-v2
    [*] --> Request: permit and budget room held
    Request --> Page: EOSE
    Request --> Interrupted: 30 s silence / socket closed
    Request --> Refused: CLOSED rate-limited / host paused
    Request --> RefusedAuth: CLOSED auth-required / restricted
    Request --> Budget: credit removed / monthly cap, nothing walked since the last check; or at credit 0 a message past the reservation, at the last passed check, socket dropped
    Request --> Check: credit removed / monthly cap, a stretch walked since the last check
    Page --> Check: empty page, until below since, or 100 pages since the last check
    Page --> Saturated: full page, one second
    Page --> Violation: out of filter > 1% or invalid > 1%
    Page --> Request: until = oldest created_at (included)
    Saturated --> Request: same second, one kind at a time; then until = second − 1
    Check --> Inconsistent: a missing known id is served by id
    Check --> Request: checkpoint passed, the walk goes on
    Check --> Done: end of the walk, check passed
    Check --> Budget: credit removed / monthly cap, check passed; or at credit 0 a message past the reservation, unproved, socket dropped
    Done --> [*]: status ok
    Interrupted --> [*]
    Refused --> [*]
    RefusedAuth --> [*]
    Budget --> [*]
    Violation --> [*]
    Inconsistent --> [*]
```

Every exit other than `ok` is a session row that says where coverage stops; the next visit starts there ([#sessions](#sessions)).

Messages on the wire (window of November 2026, page 500):

```
→ ["REQ","h7",{"since":1793491200,"until":1796083199,"limit":500}]
← ["EVENT","h7",{"id":"9f2c…","created_at":1796083187,"kind":1,…}]
   … 499 events, the oldest with created_at 1796071422
← ["EOSE","h7"]
→ ["CLOSE","h7"]
→ ["REQ","h8",{"since":1793491200,"until":1796071422,"limit":500}]   // a new id for each request
← ["EVENT","h7",{"id":"b712…","created_at":1796080004,…}]           // pushed before the relay read the CLOSE: dropped
← ["EVENT","h8",{"id":"3ab0…","created_at":1796071422,…}]           // already seen: dropped
   …
→ ["REQ","h40",{"since":1793491200,"until":1793502011,"limit":500}]
← ["EVENT","h40",{"id":"c41d…","created_at":1793502011,…}]         // only seen ids of that second
← ["EOSE","h40"]                                                     // short page: second complete
→ ["CLOSE","h40"]
→ ["REQ","h41",{"since":1793491200,"until":1793502010,"limit":500}]
← ["EOSE","h41"]                                                     // empty page: end of the walk
→ ["CLOSE","h41"]
→ ["REQ","h42",{"ids":["5d0a…","e817…", … 14 ids]}]                  // known ids the walk did not return
← ["EOSE","h42"]                                                     // none served: the absence holds; ok
→ ["CLOSE","h42"]
```

Tests that fix these rules: `walk::boundary_second_not_lost`, `walk::saturated_second`, `walk::no_infinite_loop`, `walk::short_page_is_not_end`, `walk::out_of_filter_counted`, `walk::one_request_in_flight`, `walk::host_ceiling` (a replay host counts requests per minute: never above the budget; after a `rate-limited:` the rate halves), `walk::refused_ends_at_point_reached`, `walk::budget_checks_the_walked_stretch`, `walk::budget_in_a_split_second`, `walk::check_at_credit_zero` and `walk::page_at_credit_drop` (a check goes out at credit 0, from the reservation), `walk::check_after_spent_reservation`, `walk::budget_check_flooded` and `walk::page_past_reservation_ends_budget` (at credit 0 nothing waits for credit), `walk::page_cut_sends_no_check`, `walk::page_flood_after_events` and `walk::sync_after_page_cut` (a page cut at credit 0 ends the walk with no check, on a socket that drops), `walk::absence_spot_check` ([#spot-checks](#spot-checks)), `walk::pushed_between_pages` and `walk::stop_at_a_page_boundary` (rule 5), `walk::other_frames_do_not_hold_a_page` and `fetch::other_frames_do_not_hold_a_fetch` (rule 8), `walk::blocked_report_is_no_silence` (rule 7), `walk::skipped_kinds_page_as_copies`, `walk::skipped_page_moves_until` and `actor::skipped_copy_at_the_oldest_second` (an event of a kind at `skip`, rule 2).

Release: v0.2.

Open: page size and the request ceiling are checked in v0.2 on real relays (pages per second, refusals).

<a id="nip77"></a>
## History by NIP-77

NIP-77 (negentropy) compares two sets of ids in a few rounds without sending them whole. The **local set is per relay**: the ids this installation saw on that relay in that window (sightings with `src = 0`), minus the ids that the audit records as gone from that relay (from v0.5). Why per relay: against the whole archive the difference would be "everything this relay does not have", and the gain would disappear. Why only `src = 0`: an imported sighting is another observer's evidence; NIP-77 lists that id again and this installation writes its own `neg` sighting. The body is known, so only the id travels.

The result has two lists:

- **need**: ids the relay has and we did not see there. An id whose body we have becomes a `neg` sighting. An id without a body becomes a `wanted` row.
- **have**: ids we saw there that the relay no longer has. They are spot-checked ([#spot-checks](#spot-checks)); from v0.5 the audit records them as gone ([#audit](#audit)), except ids of the [restricted set](#restricted).

The session writes the size of the relay's set for the window in `remote_ids`: the local ids in the window − `have` + `need`. It is the denominator of the bytes per id on the wire.

**Windows.** The unit is a month of `created_at`, the same as the partition and the scheduler window: one month `[0, 2020-01-01)` before 2020 ([#scheduler](#scheduler), rule 2). Before `NEG-OPEN`, a `COUNT` (NIP-45) sizes the window; above 1,000,000 events it is cut into pieces of at most 1,000,000 by `COUNT`. On `NEG-ERR blocked`, the actor uses the maximum in the 4th element when present; otherwise it halves the window, down to 1 h. A window still refused at 1 h ends `refused_size`, and that window goes to paged `REQ`. A refusal for age ends `refused_age`; no smaller retry, no new attempt further back. A relay without `COUNT` starts with whole months and halves on `NEG-ERR`; a `COUNT` answered with `CLOSED`, a `NOTICE`, nothing within the silence limit, or a frame that breaks NIP-45 makes the relay one without `COUNT` for that session. A cut by `COUNT` makes ⌈count ÷ maximum⌉ pieces of equal length, none shorter than 1 h, each counted again; the maximum is 1,000,000, or the lower one that a `NEG-ERR` of the session named. The pieces go newest first, as a walk goes back. NIP-77 answers `blocked` for size and for age alike, so a `blocked` is a refusal for age only when the relay's own numbers rule out size: the `COUNT` of the piece proves its size, and that size is 0, at most the maximum in the 4th element, or at most a set that the relay reconciled in the same session (the `remote_ids` of a piece). A `COUNT` proves a size only when NIP-45 does not mark it `approximate` and it is 0 or lower than another such `COUNT` of the same session. Why: relays cut `COUNT` at a limit of their own that no answer names (the month `COUNT` of the study "NIP-77 share" was cut at 1,000,000 on 12 relay URLs and at 10,000 on 15; its row in `DECISIONS.md`), and a cut count is one number for every set above the limit; so the lower of two counts is below the limit, and a count that no other exceeds can be the limit. Any other count sizes a cut but rules out nothing: its piece is cut or halved, and the counts of the parts can then prove their sizes. `refused_age` asks nothing further back, so it needs that proof. The proof must hold twice: before the session ends `refused_age`, it asks the `COUNT` of the refused piece again, and the size that count proves must also rule out size (a piece that no second count proves is cut like one refused for its size). Why: a set can grow between its `COUNT` and its `NEG-OPEN`, from at most the maximum to above it, and one request at the end of a session closes that. A relay without `COUNT` never ends `refused_age`. A session counts its `NEG-OPEN` and `NEG-MSG` frames both ways in `messages` and `bytes`. strfry limits (from its code): `maxSyncEvents` = 1,000,000 per `NEG-OPEN`, frames of 500,000 bytes (15,625 ids), `COUNT` up to 1,000,000. Each `COUNT` and `NEG-OPEN` counts in the host's request budget; the `NEG-MSG` rounds of an open reconciliation do not, and no host pause stops them (the permit of each answer waits for room under the credit). At credit 0 a session waits for no credit: a `COUNT` or a `NEG-OPEN` does not go out, also one whose slot of the host comes after the credit fell, the answer of a `COUNT` or a message past the reservation of its request is not read, and the next round gets no permit, so the session ends `budget` ([#scheduler](#scheduler), "Budget"), with a `NEG-CLOSE` for a reconciliation that the relay still holds. A refusal of a `COUNT` or a `NEG-OPEN` is one of [#backoff](#backoff): a `CLOSED`, or a `NEG-ERR`, with `rate-limited:`, a rate `NOTICE` before any other answer, or a refused upgrade of the history socket. It pauses the host and ends the session `refused`; a `NEG-OPEN` refused by a `NOTICE` gets its `NEG-CLOSE`. A complete reconciliation is a successful request.

**Local sets come from one scan per window.** The scheduler loads a window once: one read of `sightings` over the `created_at` range fills the dedupe map and the per-relay local sets of all relays that have a history session in that window ([#dedupe-map](#dedupe-map)). The local set of a running NEG session (about 40 B per id: `created_at` and id) holds history permits for the session's life, except while the history socket is dialled: a dial holds no history permit, as it can wait long for a place of its address ([flow.md#idle-pools](flow.md#idle-pools)), and the set takes its permit again once the socket is open. At credit 0 it does not get it again: the request after the dial does not go out, and the session ends `budget` ([#scheduler](#scheduler), "Budget").

**Announced is not served.** A `neg` sighting means "the relay announced E", not "the relay served E". Each NEG session samples both lists by id: 20 need ids whose body is known, and 20 have ids; and it asks up to 20 ids held elsewhere that neither list names ([#spot-checks](#spot-checks)). The `neg` sightings of a session (and from v0.5 its gone records) are handed to the writer only after all three samples pass; until then they hold history permits (about 48 B per id, estimate).

**Wanted rows and the body fetch.** Rule: no sighting before its body; each sighting points to a verified event. An id without a body becomes a row `wanted(id, relay, at, attempts)` in PostgreSQL: the pending sighting, on disk, so a crash does not lose the announcement. At most 1,000,000 wanted rows per relay; a relay at the cap gets no NIP-77 credit until its rows go down. The fetcher has 16 connections in total, taken from the history pool; it asks bodies by id, up to 500 ids per filter, each request inside the host's budget:

1. First the relay that announced it in the current session.
2. After a failure, a holder not yet asked, the one with the fewest bytes served in the last 24 h, ties by relay id; when each holder was asked, the one asked fewest times, ties the same way. So a sole announcer is asked 3 times.

Only an id asked and not served is a failed attempt. A request that does not go out (a host pause, a refusal, a failed dial) counts nothing and ends the session that sent it, `refused` or `interrupted`, once its other requests are back: no id waits for a relay that cannot be asked, and the id keeps its count in `wanted`. A request that credit 0 stops, before it goes out or in its answer (a message past the reservation of the request, [flow.md#permits](flow.md#permits), item 3), counts nothing in the same way and ends the session `budget` ([#scheduler](#scheduler), "Budget"): its ids that did not come failed no attempt, and the relay failed nothing ([#history-wait](#history-wait)).

Only a holder with a running actor is asked ([#relays](#relays)): a wanted row outlives the actor of its relay (`blocked`, `dormant`, `alias`), and such a holder is skipped. A relay has at most one open body request. The free connections go to the relays in turn, and the requests to one relay go to its sessions in turn. So a relay with 1,000,000 wanted ids holds one connection and asks inside its 18 a minute, and the bodies of other relays do not wait behind it ([#limits](#limits)).

When a body arrives: the relay that served it gets a `req` sighting, every other relay that announced it gets a `neg` sighting, and its wanted rows are deleted in the epoch transaction, never before those sightings. A sighting of a cold month waits in the cold buffer ([flow.md#cold-wait](flow.md#cold-wait)), so the delete of each relay's wanted rows waits in the writer for every cold row of that relay sent before it, whatever its month. With no such row, the sightings and the delete go in the same epoch; else the delete goes in the epoch that writes the last of those rows. An epoch transaction deletes the keys it reaches in about 1.5 s, and the rest wait for the next ones, oldest first, at most 1,000,000 of them: the writer drops the newest keys past that limit, and their rows stay in `wanted` until the sweep takes them ([below](#sweep), [flow.md#wanted-delete](flow.md#wanted-delete)). A crash, a stop or a dropped key leaves the wanted row, never a relay with neither its row nor its sighting. A cold row of the relay sent after the delete does not hold it. The actor keeps the open wanted ids of each NEG session in RAM; the session writes its final row when the last of them is fetched or has failed 3 times. After a crash the open NEG sessions close `interrupted` ([#start-stop-crash](#start-stop-crash)); their wanted rows stay and are still fetched, by a later session of their relay or by the sweep.

<a id="sweep"></a>**The sweep.** A row that no running session waits on is fetched by the sweep: the rows of a NEG session that a crash or a stop closed, and the rows of keys that the writer dropped. While history runs (not with `since = "none"`), the scheduler reads `wanted` in key order, a page of 8,000 rows at a time (16 connections × 500 ids), from its first row to its last: one pass, then the next pass at the next plan step after it; but when the last pass gave the fetch no id, or no request of the sweep has gone out with an id since its start, at the first plan step 10 min or more after its end. It reads a page only while the history credit is above 0, its open rows in the fetch are fewer than a page and no `wanted` key waits in the writer (`Writer::wanted_keys`), at most 16 pages at once: at a plan step, and at the end of a request of its own that went out whole. The end of another session's request reads no page, so a pass over rows that it leaves never delays the fetch of the NEG sessions. At credit 0 no request goes out ([#scheduler](#scheduler), "Budget"), so the pass stands where it is and goes on at the first plan step with credit. A request of the sweep that did not go out whole (credit 0 came after its page, a host pause, a failed dial) reads no page and counts no attempt: its ids leave the fetch, their rows stay for the next pass, and the pass goes on at the next plan step. Each id goes to the fetch as a wanted id of each of its relays that has an actor and no host pause, with the attempts of its rows, so the order and the 3 attempts above hold. The sweep leaves an id to a running NEG session of one of its relays, which may want it; to the fetch that holds it; and to a delete on its way: the bodies whose rows the stage holds, and the relays of a delete that no acknowledged epoch holds yet (one whose W is above the W sent before the delete). So it asks no body again for a row whose delete the stage has sent, but for a delete that waits for cold rows, which the stage does not hold yet: such a body is fetched once more, and nothing is lost. A body of the sweep goes to the chain as any copy; then, in batches of up to 500 and at the end of each request, its `wanted` rows go as those of a body that arrives: each other announcer gets its `neg` sighting, then the rows are deleted. A body already stored is asked again: its copy is a sighting, and its rows go with it. A relay with no actor is not asked, and its rows stay. A row past its last attempt is asked once more, so its next failure deletes it. Why a walk of `wanted` and not a delete of the rows whose body is stored: the walk also fetches the rows of the closed sessions, whose bodies are not stored, and the delete of a body's rows keeps one path, after the sightings that replace them. Why it waits for the waiting keys: their rows are on the way out, and their bodies would be asked twice. Why the rest after a pass that gave no id or of which none went out: the rows that every pass leaves (of relays with a running NEG session, with no actor or in a host pause) and the rows of a relay that takes no request would be read again and again: 5,000,000 such rows are 625 pages, 40 plan steps of 16 pages. With the rest, such a pass is followed by 10 min with no read, and a row of a crashed session waits at most 10 min more. Why an unsent request reads no page: its end fetched nothing and frees its open rows at once, so a read at each such end would walk the whole table at the speed of those ends: measured at credit 0 before this rule, 138 pages in 8 plan steps for 300,000 rows (38 pages), with no body fetched.

**Unserved ids.** An id that a relay announces and does not serve after the 3 attempts of `wanted` is **unserved by that relay**. The count is made once, at the final row, from two facts and not from their order: each need id of the session whose third attempt failed (it left `wanted`) and that has no acked sighting on the session's relay at that row counts in `missing`, and the session keeps the first 100 such ids in `unserved`, so research can retry them. So a body and the third failure never race: a body whose epoch gave the relay its sighting before the final row takes the id out of the count; a body whose epoch comes after the third failure finds no wanted row of that relay, gives it no sighting, and the id counts. A sighting acked after the final row leaves the id counted too, which is safe: presence takes the sighting first ([data.md#presence](data.md#presence)). An id still open at the final row (an `interrupted` end) does not count: it stays in `wanted`. The third failure is a fact of the id, not of the session that asked: it deletes every wanted row of the id, so the id has failed in every open NEG session that has it open, on each relay that announced it. A session keeps the two facts only for its wanted ids, the open ones and the failed ones, so this memory follows its wanted rows and not its need ids (an id with a body cannot fail). A wanted row can outlive its session (an `interrupted` or `refused` end, a crash), with its attempts. So a session holds every need id without a body, also one whose wanted row an earlier session left: when that row has its third failure, the id counts in the session that holds it then. It keeps at most 1,000,000 failed ids: a failure above that number counts with no id kept, and from then on no later sighting lowers the count, so it can only be too high, the safe side. The counter `bb_bigbrotr_unserved_ids_total` adds the `missing` of each final `neg` row ([flow.md#metrics](flow.md#metrics)). Without a body the kind of the id is unknown, so the [restricted set](#restricted) exempts no unserved id: an attempt answered with `CLOSED restricted:` or `auth-required:` fails as one answered with `EOSE` does.

Unserved ids do not block the window. A NIP-77 session whose pieces all completed and whose samples all passed ends `violation` when its unserved ids are more than 1% of its need ids (the ids of the `need` lists of all its pieces) and at least 10 (`missing` × 100 > need and `missing` ≥ 10), the shape of the 1% rule for invalid ids and signatures ([#verification](#verification)); else it ends `ok` and covers its window. Any other end is `interrupted`, `refused`, `budget`, `violation` or `inconsistent` by its own rule, with `missing` and `unserved` counted the same way. Why: the scheduler asks the newest gap of a relay first, so a window kept open by one id that its relay never serves stopped the history of that relay at that window for ever; the smallest count keeps a window with few need ids from `violation` for a few such ids (the owner, 2026-12-15). A covered window proves no absence of its unserved ids ([data.md#presence](data.md#presence)).

A NIP-77 session is all or nothing for coverage: it covers its window only when it ends `ok` ([#sessions](#sessions)).

```
$ bigbrotr relay sync wss://nos.lol --window 2026-11 --dry-run
wss://nos.lol · nip77 · window created_at 2026-11-01 → 2026-12-01 (1793491200 → 1796083199)
  local set   1,904,117 ids seen on this relay by this installation (sightings scan 3.1 s)
  count       COUNT → 2,288,402 · over 1,000,000: split into 3 windows by COUNT
  window 1/3  11-01 → 11-11  762,956 remote · 641,002 local · 7 rounds · 2.8 s
              need 121,978 · 118,344 bodies known (neg sightings) · 3,634 wanted · have 24
  window 2/3  11-11 → 11-21  771,535 remote · 650,311 local · 7 rounds · 2.9 s
              need 121,233 · 119,870 known · 1,363 wanted · have 9
  window 3/3  11-21 → 12-01  753,847 remote · 612,804 local · 6 rounds · 2.6 s
              need 141,074 · 139,201 known · 1,873 wanted · have 31
  checks      20 need ids and up to 20 have ids per window would be asked by id
  total       384,285 sightings to add · 6,870 bodies to fetch (14 REQ by ids) · 64 have
  wire        26.4 MB ids · about 17 MB bodies · REQ walk of the same month: about 5.7 GB
dry run: nothing written. Without --dry-run a job row is queued and the role collect runs it.
```

Without `--dry-run`, `relay sync` writes nothing to the record: it queues one `job` row (`name` `sync:<relay id>`, `args` the window, state `queued`; [data.md#postgresql](data.md#postgresql)), prints its id and exits 0. collect takes the row in its own schedule, under the governor and the relay's limits, and runs the session; only collect writes the record. While no collect role runs, the row stays `queued`.

**With `provenance = "off"`** no sightings exist, so the per-relay set does not exist. The local set is then every event id of the window (read from `events`); the need list is the bodies to fetch; the have list is ignored; no `neg` sightings, no gone records, no samples. The traffic of each round grows with the difference between the relay and the whole archive; `config check` prints a warning with an estimate.

**Interoperability, held-out (v0.2 exit).** The client (`net::neg`) and the replay server share one implementation of negentropy, so a test against the replay server cannot find a protocol difference with real relays. A held-out script in `tests/acceptance/` ([code.md#acceptance](code.md#acceptance)) checks, on at least 5 real NIP-77 relays (strfry and at least one other implementation), within 15 minutes after an `ok` NIP-77 session ends, that every id of an independent paged `REQ` walk of its window is in the record of that relay or is one of the session's unserved ids, and that every id of the record that the walk does not return is in the session's `have` list or is an older version of a replaceable or addressable event (NIP-01 lets a relay keep only the latest). The bytes per id on the wire are the `NEG-MSG` bytes over `remote_ids`, summed over the `ok` NIP-77 sessions with at least 10,000 remote ids. The pass values are [../EXIT.md#v0.2](../EXIT.md#v0.2) row 6.

**The share `f`.** The study "NIP-77 share" ([../../DECISIONS.md](../../DECISIONS.md)) sent step 2 of the class probe ([#class](#class)) to the relays of the NIP-66 feed on 2026-12-13, with a `COUNT` on the last full month and one on the last hour. `NEG-OPEN` completed on 735 of the 2,489 relay URLs that connected (29.5%), and on 580 of 1,509 with one URL per host (38.4%). By `COUNT`, those relays hold 0.41 of the copies with every URL counted and 0.72 with one URL per host (measured): this range is `f` of the history traffic model ([#traffic](#traffic)). The feed lists catch-all paths of relays that do not serve NIP-77, so the lower number counts their events several times. A declaration is no proof: 576 of the 675 connected relays that declare NIP-77 in the feed completed, and 159 completed with no declaration. Most relays that do not serve NIP-77 send no `NEG-ERR`: 1,162 answered with a `NOTICE` only and 357 with nothing in 30 s, against 145 with `NEG-ERR`.

Tests: `neg::local_set_own_sightings_only`, `neg::window_cut_by_count`, `neg::need_sample`, `neg::have_sample`, `neg::wanted_survives_crash`, `neg::wanted_above_the_bound` (a restart with `wanted` above a lowered bound of the governor: the sweep fetches the rows of the closed sessions, a made-up id is asked 3 times and its row goes, the row of a relay with no actor stays, and no NIP-77 session starts before `neg` is `may_start`), `neg::dropped_wanted_keys_leave` (a writer limit of 200 keys and one statement for each transaction: the 500 dropped keys of 1,200 leave `wanted`, each body asked once more), `neg::sweep_reads_at_steps` (600,000 rows of a relay with no actor and a NEG session whose fetch ends bring no body: at most 16 pages from one plan step to the next, and the next pass 10 min of plan time after a pass that asked nothing), `neg::sweep_waits_for_credit` (16,500 rows at their last attempt, of ids that their relay never serves: no page and no request while the credit is 0, from the start and in the middle of a pass; a request that credit 0 stops reads no page and counts no attempt; with the credit back each id is asked once and its row goes), `neg::sweep_rests_after_unsent` (20,000 rows of a relay whose name does not resolve: a request that does not go out reads no page, and the next pass comes 10 min of plan time after a pass of which no id went out), `neg::remote_ids` (a replay relay with a known set: `remote_ids` equals its size for the window), `neg::unserved_id_covers_window` (a replay NIP-77 relay announces 1 id of 10,000 that it never serves, in its newest month: its first two `neg` sessions cover both months, `ok`, and the first has `missing` 1).

Release: v0.2 (NIP-77 history, wanted, body fetch, the samples, `remote_ids`, the interoperability check, the probe of `f`; `remote_ids` is settled with the logical model at the tag `0.10.0`; frozen at v1.0), v0.3 (NIP-77 on every relay of the registry that serves it), v0.5 (audit and gone records).

Open: window cutting, ids per second and the bytes per id are measured in v0.2 on at least 5 real NIP-77 relays, strfry and at least one other implementation ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 6); a first sync, with an empty local set, costs 64.0 B per id (measured on 735 relays, the study "NIP-77 share").

<a id="spot-checks"></a>
## Spot checks: what makes an answer proof

A session claims two kinds of fact about a relay: "it has E" (an `EVENT`, a NIP-77 need id) and "it does not have E" (the end of a walk, a NIP-77 have id). Bytes that arrive are verified ([#verification](#verification)). Bytes that do not arrive are the harder claim: a relay that refuses broad filters, refuses deep `until` values, or leaves kinds out of its NIP-77 set for an anonymous reader looks exactly like a relay that does not have the events. Real cases (from their code): nostr-rs-relay with `limit_scrapers` answers a broad filter with an immediate empty `EOSE`; strfry's shipped configuration leaves kinds 4 and 1059 out of `REQ` answers and out of the NIP-77 set for a reader who is not authenticated and involved; and a hostile relay can leave any event out of its NIP-77 set while it still serves it. So every claim is sampled by id, the one filter that every relay serves.

| Claim | Sample (at most 20, random; all if fewer) | Asked | Fails when | Result |
|---|---|---|---|---|
| NIP-77 need: "I have E" | need ids whose body is known | `REQ {"ids":[…]}`, up to 3 attempts | a sampled id is still not served | `violation` |
| NIP-77 have: "I no longer have E" | have ids | `REQ {"ids":[…]}`, once | a sampled id is served | `inconsistent` |
| REQ walk: "nothing more in this stretch" | the missing known ids: known ids of that relay in the walked stretch, of an asked kind, that the walk did not return | `REQ {"ids":[…]}`, once, at the end of the walk, every 100 pages (start value), and when the credit stops the next page | a sampled id is served | `inconsistent` |
| REQ walk and NIP-77: "absence of ids held elsewhere" | ids of the window, of an asked kind, that the archive holds from other relays (the most replicated first) and that are in neither the relay's local set, its need list, nor the walk's pages | `REQ {"ids":[…]}`, once, right after the walk or the reconciliation ends | a sampled id is served | `inconsistent` |
| deletion: "I no longer have E" after its author's request (v0.8) | targets that this relay held, of a kind 5 or kind 62 request of the same author that this relay served: the `e` targets, the versions of an `a` target at or before the request, and for a kind 62 scoped to the relay or to all relays the author's events at or before it (at most 20, random) | `REQ {"ids":[…]}`, once, at the first history session of the relay at least 1 h (start value) after the request's first sighting there | never: it measures compliance, it tests no claim of the session | `samples` rows of claim `deleted_target` only ([statistics.md#deletion-compliance](statistics.md#deletion-compliance)) |
| probe: "nothing older than 1 h" | the newest known id of that relay; with no known id, the ids held elsewhere of the last 24 h, at most `now − 1 h` | `REQ {"ids":[…]}`, once | an id is served | flag `broad filters refused` ([#class](#class)) |

Why ids held elsewhere: a relay that hides an event from its NIP-77 set or from broad `REQ` answers, and still serves it by id, hides it best when this installation never saw it there. Such an id is in no local set of that relay, so the other samples never test it, and presence would answer `absent`. The same row tests a relay that refuses deep `until` values on an installation with no old sightings there. Cost: one `REQ` by ids per session.

Rules for every check:

- **Not checkable.** No id of a kind in the [restricted set](#restricted) is sampled, in any session, anonymous or authenticated. An id refused with `CLOSED auth-required:` or `restricted:` counts as "not checkable", never as served or not served; so does an id whose request got no `EOSE` (silence, a closed socket, another `CLOSED`): a NIP-77 need id so answered is not asked again. A copy of an asked id that passes the verification proves it served, whatever ends the answer.
- Every served body passes the full verification. A served id whose body fails verification counts as not served, and in the 1% rule.
- A check request counts in the host's request budget and takes its permit from the session's reservation. The reservation of a NIP-77 session is taken at its start beside its local set and held, as the set is, for the session's life but for the dials of the history socket ([#nip77](#nip77)): one answer of the p95 event size (2,500 B until the relay has a measurement, [flow.md#permits](flow.md#permits), item 3) for each id of the three samples, 3 × 20 × 2,500 B = 150,000 B. The first check request of a NIP-77 session asks its three samples together, and each later one the need ids that no answer served yet. It goes out even at credit 0, so a session that already walked can still prove its stretch: a walk that the credit stops before its next page checks the stretch walked since its last check, then ends `budget` with it. At credit 0 a request reads only what is left of the reservation: a message of its answer past it ends the request, and the walk ends `budget` at its last passed check, with no wait for credit and no check of what it walked since. A check with no reservation left at credit 0 does not go out either: it holds no permit for its answer ([#req-walk](#req-walk) rule 7). Nor does a check at credit 0 whose history socket must be dialled first (the socket dropped after a failed `CLOSE` or `NEG-CLOSE`): the dial gives the reservation back, as every dial does ([flow.md#idle-pools](flow.md#idle-pools)), and at credit 0 it does not come back. The socket drops with the request: the rest of its answer would come before the answer of the next request on it ([#scheduler](#scheduler), "Budget"). It does not go out during a host pause.
- With 20 samples, a relay that hides or fakes 15% of its claims is caught with probability 96% (arithmetic: 1 − 0.85^20).
- A stretch with no missing known ids needs no check: there is nothing to test, and the check passes. An empty answer over a stretch where this installation knows no id of that relay is accepted: it is the one absence a check cannot test. A later sighting of that relay in that stretch then answers `served` from its first-seen time on ([data.md#presence](data.md#presence)).
- Why missing known ids are sampled and not all required: relays delete events (NIP-09 deletions, limited retention), so a known id that a walk does not return is most often truly gone. The check asks whether the relay still serves it by id; only then is the walk's empty answer false.

What a failed check does:

- `inconsistent`: the session covers nothing. Its `neg` sightings and gone records are dropped and its `wanted` rows are deleted; the `req` sightings of bodies that the relay did serve stay, because the relay served them. The window is asked again at the next visit.
- `violation`: the same, plus the violation wait ([#backoff](#backoff)).
- 3 sessions in a row of one method that end `violation` or `inconsistent` move the relay down one class for that method until the next probe: `nip77` → `paged`, `paged` → `live`. Why: a deterministic policy (a kind filtered in `REQ` but not in NEG, a relay that ignores `until`) would otherwise fail the same way every visit, at the cost of a full download each time.
- **Depth limit.** An `inconsistent` `req` session whose window is older than the window of an `ok` `req` session of the same relay in the last 7 days shows a relay that serves recent windows and refuses deeper scans. It does not count toward the 3 in a row. The scheduler writes the top of that window as the relay's depth limit (`depth_limit`) in its status row ([data.md#postgresql](data.md#postgresql)) and asks no history below it until the next probe; the windows below stay unknown. The relay keeps its class and its daily 48 h walk. `relay show` names the depth limit.

What each check writes, from v0.3: one `samples` row per id asked ([data.md#samples](data.md#samples)), in the chain step of the session's final row ([flow.md#epoch](flow.md#epoch)). Collect holds the outcomes in RAM until the session closes. The rows hold every case, also the cases that change no other row:

| Check | Id | `claim` | `outcome` | Other rows it writes |
|---|---|---|---|---|
| NIP-77 need | served within 3 attempts | `announced` | `served` | the `req` sighting of the body |
| NIP-77 need | not served after 3 attempts, or a body that fails verification | `announced` | `not_served` | none: the session ends `violation` |
| NIP-77 have | served | `known` | `served` | the `req` sighting; the session ends `inconsistent` |
| NIP-77 have | not served | `known` | `not_served` | none |
| REQ walk, missing known id | served | `known` | `served` | the `req` sighting; the session ends `inconsistent` |
| REQ walk, missing known id | not served | `known` | `not_served` | from v0.5, a `gone` row when the session ends `ok` ([data.md#transitions](data.md#transitions)) |
| Held elsewhere, after a walk or a reconciliation | served | `elsewhere` | `served` | the `req` sighting; the session ends `inconsistent` |
| Held elsewhere | not served | `elsewhere` | `not_served` | none |
| Any of the above | `CLOSED auth-required:` or `restricted:`; no `EOSE` (timeout, socket closed, another `CLOSED`) | as above | `not_checkable` | none |
| Deleted target (v0.8) | served | `deleted_target` | `served` | none: the status of the session does not change |
| Deleted target (v0.8) | not served | `deleted_target` | `not_served` | none |
| Probe step 4 | any | — | — | no row: the probe is not a session; it sets only the flag |

An id whose request never went out (a host pause began, the session ended first) has no row. A `req` session also writes `missing_known`, the count of all missing known ids of its stretches, of which the check samples at most 20 ([data.md#sessions](data.md#sessions)).

Tests: `spot::need_sample_not_served_is_violation`, `spot::have_sample_served_is_inconsistent`, `spot::walk_missing_known_id_served_is_inconsistent`, `spot::walk_missing_known_id_gone_is_ok`, `spot::absent_elsewhere_served_is_inconsistent` (a replay relay leaves an event out of its NIP-77 set and out of broad `REQ` answers and serves it by id; this installation holds it from another relay only: the session ends `inconsistent`), `spot::restricted_never_sampled` (a replay relay that serves kinds 4 and 1059 only to a party, as strfry's shipped configuration does; this installation holds ids of the restricted set from another relay: no such id is put into a sample, the session ends `ok`, no absence is claimed for them; at v0.2 in an anonymous session, from v0.5, when AUTH exists, also in an authenticated one), `spot::auth_refusal_not_checkable`, `spot::three_in_a_row_move_down`, `spot::depth_limit_keeps_class` (a replay relay that serves 30 days and answers deeper windows with an empty `EOSE` while it serves old ids by id: the recent windows stay `ok`, the class stays `paged`, a depth limit is written), `probe::broad_filters_refused`, `spot::samples_rows_match_outcomes` (v0.3: for each row of the table above, a replay relay gives that outcome and the `samples` row has that claim and outcome), `spot::missing_known_counts_all` (v0.3: a walk misses 57 known ids; 20 are sampled and `missing_known` is 57), `spot::deleted_target_after_request` (v0.8: a replay relay serves a kind 5 and keeps its target; the next session at least 1 h later writes a `deleted_target` row `served`; a relay that never served the request is not asked; a target of kind 1059 is never asked). The hostile relays of load test row 5 include one of each case ([flow.md#load-test](flow.md#load-test)).

Release: v0.2; the `samples` rows and `missing_known` v0.3; the check of deleted targets v0.8.

Open: how many relays refuse broad filters, refuse deep `until` values, or filter `REQ` and NEG differently: no NIP-11 field says it. The 65-min runs of v0.2 and v0.3 report the flags, and the 72 h and 7-day runs of v1.0 count them, the depth limits and the `inconsistent` sessions per relay software family, taken from the families fixture of the acceptance tests ([../EXIT.md](../EXIT.md)). A client that broadcasts an old event to the relay between the walk and its check makes an id held elsewhere served without any hiding; the same runs count how often a served id held elsewhere is the only failure of a session, and whether the row needs 2 served ids to fail.

<a id="restricted"></a>
## The restricted set: kinds whose absence is never claimed

Some kinds are served by relays only to a party of the event, after NIP-42 AUTH. The keys of the installation are never a party: the identity key and the probe key are not the author, nor a `p` tag, of any event they did not make. So no session of this installation, anonymous or authenticated, can prove that a relay does not have such an event. These kinds form the **`restricted` set**:

| Kind | Who is the party | Why relays restrict it |
|---|---|---|
| 4 | the author and the `p`-tagged receiver | NIP-04 says to use it only with relays that restrict who can fetch kind 4 by AUTH; strfry's shipped configuration serves it only to an authenticated key in the filter's `authors` or `#p` (from its configuration) |
| 1059 | the `p`-tagged receiver | NIP-17: relays SHOULD serve kind 1059 only to the users it `p`-tags, enforced with AUTH; strfry's shipped configuration does so |
| 78 | the author | NIP-78: relays SHOULD serve kinds 78 and 30078 only to the authenticated author |
| 30078 | the author | NIP-78, as kind 78 |

The rule, in every session and for every access:

1. **No spot check samples them** ([#spot-checks](#spot-checks)): not as need ids, not as have ids, not as missing known ids, not as ids held elsewhere, not in the probe.
2. **Absence is never claimed for them.** Presence answers `unknown` with the reason `restricted_kind` for (E, R) when `kind(E)` is in the set and there is no sighting of E on R ([data.md#presence](data.md#presence)). A sighting still answers `served` or `announced`.
3. **No `gone` row and no `retention` effect** is written for them ([#audit](#audit)); an id of the set in a `have` list is dropped.
4. **Removal statistics leave them out** ([statistics.md#relay-removal-month](statistics.md#relay-removal-month)).

Collection is not changed: these kinds are asked, verified and stored at their level like any kind. A relay that serves them to anyone gives sightings like any other. Which relays serve them to an anonymous reader is itself an observation: recipe 14 of [api.md#sql-recipes](api.md#sql-recipes) lists them per relay and kind.

The set is part of the logical model: it is settled at the tag `0.10.0` and frozen at v1.0, with the other items of [data.md#freeze](data.md#freeze). A change follows the rule for settled items before v1.0 and for frozen items from v1.0, because it moves presence answers of kept data. It is not the `encrypted` group of [config.md#encrypted](config.md#encrypted): that group is a storage group only, a release may add kinds to it, and it decides nothing about absence. Kinds 4 and 1059 are in both lists; kinds 78 and 30078 are in the restricted set only.

Tests: `spot::restricted_never_sampled` ([#spot-checks](#spot-checks)), `presence::restricted_is_unknown` (a closed `ok` history session covers a kind 1059 event of another relay: presence on this relay answers `unknown` with `restricted_kind`, under `anon` and `auth`).

Release: v0.2 (the set and the rule; settled at the tag `0.10.0`; frozen at v1.0); v0.3 (`presence::restricted_is_unknown`, with the presence rule).

<a id="verification"></a>
## Verification chain

Every message from a relay passes these steps, in this order. A message that fails leaves **no row**: only a counter per relay and reason. Before step 1 the WebSocket message limit (`max_event_size` + 1 KiB) bounds the message: a larger message is a message-limit gap of the session ([#limits](#limits)), not a reject.

| # | Check | Reject reason (counter) |
|---|---|---|
| 1 | Valid UTF-8 and valid JSON | `bad_json` |
| 2 | No key appears twice in the event object | `duplicate_key` |
| 3 | All seven fields present: `id`, `pubkey`, `created_at`, `kind`, `tags`, `content`, `sig` | `missing_field` |
| 4 | Field forms: `id`, `pubkey` lower-case hex of 64 characters, `sig` lower-case hex of 128; `kind` an integer 0 to 65535; `created_at` a non-negative integer that fits UInt64; `tags` a list of lists of strings; `content` a string | `bad_field` |
| 5 | Canonical size ≤ the event size limit (`max_event_size`, 512 KiB (start value); [config.md](config.md#event-size)): the length of the canonical compact NIP-01 serialization, the bytes that the id hash covers plus `id`, `pubkey` and `sig`, never the bytes as received; counted per kind | `too_large` |
| 6 | The id is computed again from the received bytes, **always, also for copies**: SHA-256 of `[0, pubkey, created_at, kind, tags, content]` (NIP-01 serialization) equals `id` | `bad_id` |
| 7 | New id (not in the dedupe map): full Schnorr check of `sig` | `bad_sig` |
| 8 | Known id: the 8-byte fingerprint of `sig` equals the fingerprint of the signature that was verified; a different fingerprint gets a full Schnorr check | `bad_sig` |

Not errors, counted and dropped (no row): an event of a kind at level `skip` (`skipped`, counted after the shape checks, steps 1 to 4, and **before** any other check, so the count carries the label "unverified"; a REQ walk pages by its `created_at`, [#req-walk](#req-walk), rule 2); an event that does not match the request (`out_of_filter`, [#req-walk](#req-walk)).

Accepted with a note: an event with an extra unknown key; the key is dropped and counted (`extra_key`). The id and signature cover six fields only, so an extra key changes nothing; a repeated key is read differently by different parsers, so it is rejected. A valid event with an absurd date is accepted; it goes to an overflow partition ([data.md](data.md)).

**The fingerprint** is the first 8 bytes of SHA-256 over the 64 signature bytes. It is set when a signature passes the full check and kept in the dedupe map entry. Why: the id does not cover `sig`, so without this a relay could serve a copy with a broken signature and still get a sighting. The fingerprint checks every copy at almost no cost (one SHA-256 of 64 bytes). Why not a full Schnorr check on every copy: at the saturation target of 135,000 copies/s it costs 7.8 to 12 cores, while new bodies at 3,858/s cost 0.35 core (estimate, 58 to 89 µs per check). An id loaded into the map from the record has no fingerprint yet: its first copy gets a full check, which then sets the fingerprint.

**The 1% rule.** Per session, when invalid ids and signatures (`bad_id` + `bad_sig`) are more than 1% of the copies received and at least 10, the actor closes the session as `violation` and the relay gets the violation wait, from 15 min doubling up to 24 h ([#backoff](#backoff)). The registry state does not change. A body fetch by id ([#nip77](#nip77), [#sweep](#sweep)) has no row of its own: the rule counts over the copies of each fetch request, and its rejects count in the metric, in the day of the relay that served them and, for a NIP-77 session, in the row of the session that asked. A request to the session's own relay past the rule ends that session `violation`; a request of the sweep, or to another relay that holds the ids, ends no session, and its relay gets the violation wait all the same.

**Where counters go.** Each session row carries its counts by reason; `too_large` is counted per kind, with the key `too_large:<kind>`. The per-relay totals of the day are in the per-relay status row ([flow.md#status](flow.md#status)). The metric `bb_bigbrotr_admitted_total{result}` (result: `new`, `known`, `skipped`, `out_of_filter`, `extra_key`, or a reject reason) has no relay label.

**The `Admitted` type.** Only `core::verify::admit` returns an `Admitted`: the event, its relay, method and receive time, the signature fingerprint and the level, all in private fields ([code.md#admitted](code.md#admitted)). It applies the level of the kind after the checks: verification always happens on the full event, before content is removed ([#levels](#levels)).

At v0.1 every copy gets a full Schnorr check (20 relays, low rate). The fingerprint arrives with the dedupe map at v0.2.

Release: v0.1 (steps 1 to 7, full check of every copy), v0.2 (step 8).

<a id="dedupe-map"></a>
## Dedupe map

With many copies per event (23.08 per event by URL and 9.69 per canonical relay, measured on the test corpus), most copies that arrive are ids already known. The map in RAM answers "do I know this id?" in nanoseconds. Only doubtful cases read ClickHouse.

**What an entry holds:** id (32 B), `created_at` (8 B), signature fingerprint (8 B), `kind` (2 B, the `kind` column of a `neg` sighting that cites the id), the epoch that carries it, and a flag `skipped`. About 64 B per entry with the hash table (estimate). A loaded window also keeps its ids sorted by `created_at` (48 B per id): the base of its local sets, and the set of a NIP-77 session with `provenance = "off"`.

**Fill rules:**

| Rule | Why | Size at 10 M events/day | Size at 1 M events/day |
|---|---|---|---|
| ids of the last 48 h of arrival | live and the recovery after a reconnection | 2 × 10 M × 64 B = 1.28 GB (estimate) | 128 MB (estimate) |
| ids of the windows the scheduler has open, plus per-relay local sets (4 B per sighting) of every relay with a history session in the window | NIP-77 needs the local set; the walk's spot check needs the known ids | what is left of the collector share ([flow.md#permits](flow.md#permits)) | same |
| strays resolved in the last hour | do not read the same doubtful id again | small | small |
| ids of a kind at `skip`, for 48 h, flagged `skipped` | NIP-77 does not fetch them again within 48 h | small | small |

**When an id enters.** An id enters the map when its event has passed the signature check and is in an epoch, even an epoch not yet confirmed. The entry carries that epoch. If the epoch fails, its ids leave the map. Both halves matter:

- After the signature: a first copy with a false signature does not enter, so it cannot hide the real event that arrives later.
- In an open epoch: the second copy arrives some milliseconds later from another relay and becomes only a sighting. If ids entered only at confirmation, every copy in the 2 s of an epoch plus its chain would miss the map, the fallback read would not find rows not yet written, and the same body would be verified and written again.

**How long an id stays.** The copy that enters it chooses its rule: a copy of `live`, or of the recovery `req` after a reconnection, holds the id 48 h from its arrival (fill rule 1); a history copy, of a session that the scheduler runs (a `req` walk, a NIP-77 session and its fetch, a sweep), only while an open window covers its `created_at` (fill rule 2), so a backfill does not fill the map with 48 h of history. Either way the id stays while its epoch is not confirmed. A later copy of an id that no rule holds any more is `Unsure`, and the fallback read finds its row.

**A skipped id** (fill rule 4) is the one entry without a signature check: its kind is counted before any check ([#verification](#verification)). It enters only when its id is the SHA-256 of its content, kind included. Why: else a relay could name the id of a kept event under a skipped kind and keep NIP-77 from fetching that event for 48 h. No body of it is stored, so it is no `KnownId` and not known to `lookup`: the NIP-77 need split counts it as present (no `neg` sighting, no wanted row). It holds 48 h from its last skipped copy; an open window does not hold it. A copy of it at a kept level (the level changed) goes the way of an unknown id; a window that loads it from the record makes it a known id. The flag lives only in RAM: after a restart a NIP-77 session can fetch it once again.

**Window load.** One read of `sightings` for the window's `created_at` range (`SELECT DISTINCT created_at, id` plus the relay and `src` for local sets, in RowBinary). Measured on the development disk: 22.0 M rows in 0.18 s (123 M rows/s). A 10 M-event day at 9.69 sightings per event (per canonical relay) is 97 M rows: about 0.8 s (estimate from the measured rate; 1.9 s at 23.08 copies per URL). A window that does not fit in the memory left is split by the scheduler into smaller windows.

**Fallback read: the body store decides.** A copy whose id is not in the map, with the body in hand, goes to one batched read on the `events` key:

```sql
SELECT kind, pubkey, created_at, id, min(ins) AS ins
FROM events
WHERE (kind, pubkey, created_at, id) IN (
  WITH unhex(concat({k0:String}, {k1:String}, ...)) AS bytes  -- the keys: 74 B each, in hex, in string parameters
  SELECT reinterpretAsUInt16(substring(k, 1, 2)), toFixedString(substring(k, 3, 32), 32),
         reinterpretAsUInt64(substring(k, 35, 8)), toFixedString(substring(k, 43, 32), 32)
  FROM (SELECT arrayJoin(arrayMap(n -> substring(bytes, n * 74 + 1, 74), range(intDiv(length(bytes), 74)))) AS k))
GROUP BY kind, pubkey, created_at, id
```

The body gives all four key columns, so the read is a key lookup. It returns the `ins` of the stored key ([data.md#events](data.md#events)): `min(ins)` gives the first insert day also while a repeated row of the same key waits for a merge (checked on ClickHouse 26.8.59.11: two unmerged rows of one key with `ins` 20500 and 20510 return 20500, also with the keys sent as an external table and as hex parameters). Why the body store and not `sightings`: an event can be stored without sightings (a period with `provenance = "off"`, a month after `prune --provenance`, a crash between the `events` and `sightings` steps); a read on `sightings` would call it new, write the body again with today's `ins`, and the statistics would count it a second time. Why not `id_index`: it is a derived table, not synced, and can miss rows after an unclean stop ([flow.md#epoch](flow.md#epoch)). The batch is sent as the bytes of the keys, 74 B each (`kind` 2 B and `created_at` 8 B little-endian, `pubkey` and `id` 32 B), never as a literal list (the literal list costs 0.4 to 2 s of parsing, measured). The bytes go in hex as string parameters of the query, cut into fields of 128 KiB (`http_max_field_value_size`): 50,000 keys are 7,400,000 hex characters, so 57 of the 1,000 fields of `http_max_fields`. The `clickhouse` client sends them as it sends every query, and plain functions cut them into keys, so the read needs `SELECT` on `events` and no other grant: it runs as the user `collect` ([code.md#roles](code.md#roles)). Why not the table function `format` on the same bytes: it needs the grant `CREATE TEMPORARY TABLE ON *.*`, which `collect` does not have (code 497, ACCESS_DENIED). Why not an external table: the client sends no file part, and a request of our own would open a socket outside `net::dial`. Measured on ClickHouse 26.8.59.11, 5 M rows, 50,000 keys of which half are stored, 20 reads of each form in turn on a busy host (median): 0.50 s with the keys cut by functions, 0.47 s with `format`, 0.30 s as an external table, 0.73 s as parameters of type `Array(Tuple(...))` (107 fields). The queue holds 50,000 ids. A found id is a known copy: it gets a full signature check (the map had no fingerprint for it) and enters the map for 1 h. A not-found id is a new body.

When the queue is full, history waits. A live copy never waits: it is treated as new, verified and written; the engine merges the repeat. This is the only source of repeated bodies.

Rows that the writer knows to repeat a stored key (every row of an epoch replayed after a crash, a `req` page of a window already covered) are counted per record partition in the PostgreSQL table `repeats` in the epoch transaction; compaction reads that count ([data.md#compaction](data.md#compaction)). A live copy treated as new goes to the chain as `Unsure`. Before the `events` step of its epoch, beside the relay copies, the chain reads the `events` keys of the `Unsure` bodies of the epoch with the same read, as the user `collect`; an epoch with no such body sends no read. No body of the epoch is written yet, so a key that the read finds was stored before: that body is a repeated body. It is counted in `repeats`, and in the total that each acknowledgement of the chain gives (`Ack.repeated`, since the chain started), which the share of repeated bodies of `status` reads ([cli.md#status](cli.md#status)). The read runs once per epoch, not at each attempt: after a failed `events` insert the engine can hold rows of the epoch itself (test `chain::unsure_read_once_before_any_body`). The engine's merges remove the repeat. Why not count after the write: a read of the key then finds the row just written, and a merge hides the repeat.

With `provenance = "off"` there are no sightings: window loads read `events` by `created_at` range; the fallback read is the same `events` key read.

**Sizing.** The fixed part (48 h map, socket reserve, message pool, working memory) must fit the collector share before the start, or `config check` refuses ([flow.md#permits](flow.md#permits)). The open windows use what is left; the scheduler sizes windows to fit. There is no cap with eviction and no Bloom filter: an eviction would turn known copies into repeated reads and bodies that nobody sees.

Targets: at least 99% of copies resolved in RAM; repeated bodies below 0.1% (alert above 1%, [flow.md#alerts](flow.md#alerts)).

<a id="prune-pause"></a>**A prune that removes bodies pauses collect.** A prune can remove the body of an id that the map holds: an id that arrived in the last 48 h, a stray of the last hour, an id of an open window. The map still answers `Known` for it, and each copy holds it for 48 h more (fill rule 1). So a copy that comes back after the prune is written as a sighting with no body: `sightings_without_event` is above 0 after a prune that ended `done`, and the body of that copy is not stored, against "Re-added rows of a removed month" ([data.md#prune](data.md#prune)). Measured with the real map on the engines (PR #1493): one copy committed, `prune --before` to `done`, a second copy from another relay: `Known`, 1 sighting and 0 events written, `doctor` exit 3. The map is not the only judge held in RAM: a cold row waits up to 300 s for its buffer ([flow.md#epoch](flow.md#epoch), "Hot and cold months"), the `neg` sightings of a NIP-77 session wait for its samples ([#nip77](#nip77)), and a window load reads `sightings` into the map. So the prune removes bodies only while collect holds nothing that it judged before, and collect goes on with a map that it built after:

1. **The prune asks.** Every form that removes events (`--before` from v0.3; `keep` and `--import` from v0.4; `--kind`, `--author`, `--id` from v0.5) takes the advisory lock `prune_pause` on its own session after its plan and its refusals, under the lock `prune` and before the row of step 0 ([data.md#prune-restart](data.md#prune-restart)), and holds it until it frees it itself after the last change of the record (step 4). Two prunes never wait for each other on it: the second has exited on the lock `prune`. Then it replaces the token of the collect fence (step 5), before its first read of the collect lock. `finish_running` does both before it runs a step of a `running` row. A form that keeps the bodies (`--provenance`, `--to`) takes no pause.
2. **collect pauses.** collect reads the lock at each governor tick (10 s), with the migration announcement. When a session holds it, collect pauses as for an upgrade ([#start-stop-crash](#start-stop-crash), "An upgrade"): it stops reading, writes every cold row and every held row and the last epoch, and closes every session at W. A NIP-77 session ends `interrupted`, so its held `neg` sightings are never written and its window is asked again. Then collect closes its writer, which ends the session of the collect lock.
3. **The prune waits until the writer of collect has stopped** ([data.md#writer-stopped](data.md#writer-stopped)): no session holds the collect lock and no insert with a chain id runs. From v0.4 it also waits until every import with a `running` job row has stopped by the same rule: no session holds its job lock `import:<id>` and no query with its import id runs. An import takes its lock and writes that row before it reads `prune_pause`, and reads it again on the session of its lock before each block; held, it ends the block it writes, frees its lock and waits until no session holds `prune_pause`, then takes its lock again and reads it once more, so an import and a prune never both go on. Its rows after the pause carry the insert day of their own seal, so a day that closes while the lock is free misses none of them ([statistics.md#day-job](statistics.md#day-job)). An import sends each insert only after a read on the session of its lock ([data.md#writer-stopped](data.md#writer-stopped)); one that lost that session sends no more inserts and exits 1; the same `import` again goes on from the checkpoint of its job row ([data.md#postgresql](data.md#postgresql), job lock). One rule covers a paused collect, a collect that does not run, and a killed collect whose last insert still lands (6.7 to 47.5 s after the kill, measured). The wait has the bound of `doctor` (300 s). After it the prune frees `prune_pause`, exits 1 and names collect. A collect that is frozen, that needs longer for its cold rows, or that waits for `migrate` with its lock ([#start-stop-crash](#start-stop-crash), "An upgrade") costs only this exit. The prune gave up before the row of step 0, so it wrote no `prune_log` row and removed nothing: every partition is there, the presence rule answers as before, and `doctor` counts as usual. Steps 0 to the end run only after the wait, inside the pause. A `finish_running` that gives up leaves its row as it found it (that row is `running` because a prune stopped in the middle: its months are going away) and returns the error; a start of maintain fails on it as on any other error of the finish, so no job runs beside a month that is removed in part.
4. **The prune proves its pause, and collect resumes with a new map.** `prune_pause` is a session lock, so it is free in three cases that collect cannot tell apart: the prune ended, its process died, or the session of the pause ended while the prune lives (a PostgreSQL restart, a terminated backend). After its wait the prune sends nothing on that session, and steps 2 to the end run in ClickHouse, so the prune does not see the third case by itself: collect would resume in the middle, learn an id as `Known` through the fallback read while its body is still there, and write a sighting with no body after `done`. So the prune frees the lock itself: `pg_advisory_unlock` on the session that took it, after the delete of the end (the last change of the record) and before the row `done`. Only the answer true lets it write `done`. PostgreSQL frees a session lock only at the unlock or at the end of the session, and the prune never opens that session again, so true proves that one session held the pause from before the wait through every step. With the answer false or a session error the prune exits 1 and the row stays `running`, as after a kill (below). When no session holds `prune_pause`, collect opens its writer, which takes the collect lock, and reads `prune_pause` again: held, it closes the writer and waits. Then it loads the map again (step 4 of [#start-stop-crash](#start-stop-crash)) and goes on as after a start: the `pos` statement of [#live](#live), then step 6. The map is the map of a start after the prune: it holds no removed id, the scheduler has no open window, and a window that opens later reads `sightings` after the last change of the prune. A start takes the collect lock and then reads `prune_pause` (step 2), in the order of step 4, so a start and a prune never both go on.
5. <a id="collect-fence"></a>**The fence stops a writer that lost its lock session.** A live collect does not hold its lock all the time. The session of the lock ends at each failed or timed-out epoch transaction (5 s), at a failed block of session ids, at a terminated backend and at a PostgreSQL restart, and the writer takes the lock again only at its next request ([#role](#role)): the retry after 100 ms to 5 s, or the next epoch. In that gap the writer looks stopped, so a prune can run to `done` before collect reads the pause, and the writer would go on with its old map. So PostgreSQL holds the one row `collect_fence` with a random token ([data.md#postgresql](data.md#postgresql)). A session that takes the collect lock reads the token once it holds the lock, in a statement of its own. The first session of a writer writes a new token (`gen_random_uuid()`) and keeps it, so a start of collect fences every earlier writer too: a writer that lost its session while another collect started, wrote epochs and stopped would else take the lock again and send an epoch whose number that collect already wrote in `batch`, and retry it with no end. A later session of the same writer compares: with another token the writer ends with the error `collect-fenced`, frees the lock on that session, and collect exits 1 at once, with no clean stop, as beside another holder of the lock; every later request of that writer is `collect-fenced` with no new session. Compose starts it again; that start waits for the pause (step 4) and loads a new map, and the rows that were not acknowledged return through the cursors. The prune writes the token (`gen_random_uuid()`) before it reads the lock, and the writer takes the lock before it reads the token, so one of the two sees the other: a session that read the old token took the lock before the prune read it, and the prune waits for that collect to pause; a session that takes the lock after that read finds the new token. The token is a random value: a writer reads only whether it changed, never an order. A restore gives back the token of the backup, and that is harmless: `restore` writes only into empty engines ([deploy.md#restore](deploy.md#restore)), so no writer lives across it, and a writer that starts after it writes a new token. A session that lives reads the token never again, so a prune costs a healthy collect only the pause.

Cost: live arrival seconds per prune, as for an upgrade (the gap returns as `req`); the new map about 1.6 s at 10 M events a day (estimate: 194 M sightings of 48 h at the measured window load rate of 123 M rows/s); an id of an older month that arrived in the last 48 h costs one fallback read, as after a start. The fence costs one `UPDATE` of one row at the first take of each writer and one read of one row at each later take ([DECISIONS.md](../../DECISIONS.md), "The collect fence"). While collect is paused its lock is free, as while collect is stopped: `doctor` takes the writer as stopped, which is true (it wrote and acknowledged all that it held), the day closure too once the pause has set the clean-stop mark ([statistics.md#clean-stop](statistics.md#clean-stop)), and `relay probe` can write a class ([#class](#class)), which the resume reads as a start does. The prune never holds the collect lock, so these three read nothing new while it runs.

A killed prune frees `prune_pause` with its session, and so does a prune whose pause session ended (step 4); collect resumes with a new map in both. When that comes after step 2, collect writes beside months that are removed in part, and its map can hold an id whose body a later step removes: each copy of it is a sighting with no body. The row is `running` in both: a killed prune wrote no `done`, and a prune without its pause writes none. So `doctor` warns and does not count the two invariants, and the next `prune` or start of maintain runs `finish_running` ([data.md#prune-restart](data.md#prune-restart)). It takes a new pause, so collect pauses again and drops that map. It runs the steps after the logged one ("Each step is idempotent"), and the delete of the end runs with the writer stopped: after it every sighting of the removed months has its body, also among the rows that collect wrote since. A copy that comes after `done` brings its body again. A prune that lost its pause session always leaves its row at step 3; one that lost it during its wait has run its steps too, because only the unlock reads the session.

Not covered, a stated limit (study #1500): an epoch (or the completion at start) that passed its lock check, lost its lock session after it, sends its next ClickHouse insert after the last read of `system.processes` by the prune, and lands after the delete of the end. The writer checks the lock before the first row of an epoch, not before each step. For bodies, the gap that matters is the one between the `events` and `sightings` steps (steps 2 and 3 of [flow.md#epoch](flow.md#epoch)): the building of the next rows in RAM, or the first 256 KiB of a request on its way ([data.md#writer-stopped](data.md#writer-stopped)), so milliseconds, while the prune sends several statements to both engines between its last read and the delete of the end. The longer gap after `sightings` (up to 2 s, the locator deadline, [statistics.md#clean-stop](statistics.md#clean-stop)) is harmless here: after it come only `sessions`, which no prune removes, `samples`, which no answer reads as absence ([data.md#prune](data.md#prune), "The `removed` marker"), and the PostgreSQL transaction; a locator insert carries no chain id in any step, and maintain rebuilds the locators of the touched months after a prune. The delete of the end removes such a sighting of a removed month when it lands before it; `doctor` counts one that lands later (exit 3), so it is never silent; the writer exits `collect-fenced` at its next take. The fix is the same `prune` again before the end of that insert day: it pauses collect, and its step 2 drops the sighting with its month, so the check of the open day gives 0 again. A day that closed with the sighting keeps its stored value above 0, which `doctor` reads: `doctor --full` counts the day again, but nothing writes the new value (a `later` issue). The day closure has no such gap: it takes collect as stopped only after a clean stop ([statistics.md#clean-stop](statistics.md#clean-stop)). That mark cannot serve the prune: a collect that the prune fenced starts again into the pause with the mark false, so the prune would give up each time. Rejected: the prune holds the chain query ids itself from its wait to the delete of the end, so that the engine answers code 216 to an insert of the writer ([data.md#writer-stopped](data.md#writer-stopped)). It adds one held query per table of the chain and stops only an insert sent during the hold: a writer stalled across the whole prune still lands after it, as without the hold.

Why not an acknowledgement on the `batch` row (the map forgets the ids of a `prune_log` row and the next epoch carries the prune id): the cold rows and the held `neg` sightings go out after that epoch, a window load between the forget and the end learns the removed ids again from `sightings`, a free collect lock is not a stopped writer, and after a restore a `batch` row can hold an id that `prune_log` gives again. Each needs a mechanism of its own; the pause closes all four with the path of the upgrade. Why not a second sweep after 48 h: each copy holds the id for 48 h more (with the real map, a copy at 40 h keeps the id `Known` at 60 h). Why not `Unsure` for each id of a removed month by a list of months in the map: `enter` still finds the old entry and answers `Known`. Why a new map and not a forget by month or by key: it is the load of a start, which every form gets with no case of its own. Why the prune does not hold the collect lock itself until its end, so that a writer without its session gets `another collect holds this database`: that stops only a writer whose next request comes before the end of the prune. Measured with the real writer on the engines (plan PR #1503): the session of the lock ended, another session took the lock and freed it, and the next commit of the writer was acknowledged at its first try on a new session. A writer is never quiet for long (an epoch is sealed and committed at each epoch length, also with no row), so the gap is the retry wait, 100 ms to 5 s; a prune of whole months can end inside it. `doctor`, the day closure and `relay probe` would also read a held lock for the whole prune. Why not the newest `prune_log` id in place of the token: `prune_log` is a ClickHouse table, which the writer would read at each take of a PostgreSQL lock, and `finish_running` writes no new id. Why the prune proves its pause with the unlock and does not watch the session: a watcher learns of the end some time after collect can read the lock free, so it can shorten the work but cannot decide `done`; the answer of the unlock is exact, costs one statement, and leaves the state of a killed prune, which the restart already finishes. Why no such proof for the token or the wait: no session holds the token, which is a committed row (its write fails before step 0, or it stays); and the wait reads the locks and the queries of other sessions, so all that the steps need from it afterwards is the pause, which the unlock proves from its take on.

Tests (v0.3): `collect::copy_after_prune_stores_its_body`, `collect::cold_rows_go_before_the_drop`, `collect::neg_session_open_across_the_pause`, `collect::start_waits_for_the_pause`, `collect::lost_lock_session_during_a_prune`, `prune::pauses_collect`, `prune::waits_for_a_killed_insert`, `prune::fences_a_writer_without_its_session`, `prune::give_up_writes_no_row`, `prune::pause_session_lost`, `prune::pause_lost_in_the_wait`, `prune::finish_loses_its_pause`, `collect_lock::new_fence_stops_the_writer`, `collect_lock::fence_or_lock_is_seen`; the forms of v0.4 and v0.5 add their case in their release. Tests (v0.4, the import): `prune::waits_for_an_import`, `prune::waits_for_a_killed_import_insert`, `import_writer::pauses_for_a_prune`.

Tests: `dedupe::stored_without_sighting_is_known` (three cases: provenance `off` then `all`; `prune --provenance` then a copy returns; a crash between the `events` and `sightings` steps; in each the copy becomes a sighting and no second body row is written).

Release: v0.2.

Open: the 99% target and the window sizes are checked in the 65-min run of v0.2 ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 4) and over days in the 72 h run of v1.0 ([../EXIT.md#v1.0](../EXIT.md#v1.0)); the soak on staging reports them from v0.2. The fallback read on the `events` key (50,000 keys per batch) is measured in the v0.2 load test; the measured 0.21 s cold and 0.15 s warm for 50,000 pairs were on the `sightings` key.

<a id="scheduler"></a>
## Scheduler

With thousands of relays the problem is not talking to one; it is deciding who talks when. Four rules:

1. **Live first.** Every collected relay inside the live budget keeps its live socket ([#relays](#relays)). History and audit use one history socket per relay, from the history pool ([flow.md#permits](flow.md#permits)).
2. **By windows.** History works by windows of `created_at`. A month here is a partition of [data.md#partitions](data.md#partitions): a UTC month from 2020-01-01, and one month `[0, 2020-01-01)` that holds every second before it (partition `0`); a window lies in one month. At most 6 months are hot at once: the current month, the previous month, and at most 4 months of history (v0.3; 2 before). A window closes 10 min after its last active relay; a late relay waits for the next visit. When the month changes, the old previous month becomes a month of history while its sessions still run, so 5 months of history can hold open windows: only the newest 4 get new sessions, the fifth closes when its sessions end, and its rows wait in the cold buffers meanwhile ([flow.md#cold-quota](flow.md#cold-quota)). Why a limit: each hot month adds parts to every epoch ([flow.md#epoch](flow.md#epoch)), and the dedupe map loads one window with one scan. Why 4: a slow relay keeps a shared month open and the others wait at the month boundary; with one walk per endpoint the simulation of 2026-12-21 at network size gives 25 to 43 days to finish with 2 history months and 20 to 33 with 4, and no limit (up to 79 hot months) only 19 to 26 (test `plan::history_months_four`). Before 2020 one partition holds every month, so a calendar month there would cost each relay one session and save no part: with `since = "all"` history asks a relay 85 months at 2026-12, not 684 (test `plan::partition_windows`).
3. **To the poorest.** History credit goes first to the relay with the fewest bytes served in the last 24 h, not to the fastest: small relays do not wait for large ones. Audit requests get credit before backlog.
4. **Politely.** Every connection and every request respects the host's refusal pause, the per-host budget and the per-address table ([#limits](#limits)), which collect and the census share.

**Order of the work.**

1. Local import, if the user runs one (from v0.4, [cli.md](cli.md)). It writes without the network and waits for the governor go-ahead.
2. Live on all relays inside the live budget. From here the archive is seconds behind, not days.
3. NIP-77 history on the relays of class `nip77`: ids first, each body once.
4. Paged `REQ` history on the relays of class `paged`.
5. Audit and revisits, forever.

History walks from the most recent month back to `since`. Recent months are the densest and the most used; the `REQ` walk moves back by nature.

<a id="history-asks"></a>**What history asks.** One rule says what history still asks a relay. The plan of the scheduler and the count `relays.history_done` of `status` ([flow.md#status](flow.md#status)) both follow it, and nothing else defines them. In the code one function gives both (`collect::scheduler::plan`): the plan takes the next window of a relay from it, and the count takes a relay as done when it gives no window. So the two cannot differ.

History asks a relay each second of `created_at` of its range until a closed history session of that relay (`req` or `neg`; a live recovery is not one) holds the second in its written window, `[t_from, t_to)` ([#sessions](#sessions)). After that it does not ask the second again: the revisits and the audit are other work. The second that a `saturated` session names is inside its written window, so history does not ask it again.

The range goes up to the start of the relay's first history session, also when that session was refused: live and the revisits bring what is newer. It goes down to `since`. With `since = "all"` (the default) the bottom is `created_at` 0, for a `nip77` relay and for a `paged` one: history asks each month of rule 2 above 0, the last one `[0, 2020-01-01)`, and a month in which the relay holds nothing costs one session. No request looks below a month for the relay's oldest event: each month is a session with its own spot check ([#spot-checks](#spot-checks)). The bottom is higher when history does not ask the relay below a point. There are five such points:

- from v0.4, the bottom that `keep` sets ([config.md#keep](config.md#keep)): the latest of the first month that a duration keeps, the month after the newest month that a `prune_log` row with `what = 'keep'` removed, and the month after the announced month. It is read from stored rows only, so it stays up after a removal, when the data is below a size again. collect reads it at its start, after each prune pause and once an hour (start value). Why: else `keep` removes a month that history then fetches again, every round, and a relay added later walks every removed month again (tests `plan::keep_bounds_history`, `plan::keep_size_stays_after_removal`);
- the relay's depth limit ([#spot-checks](#spot-checks)), until the next probe;
- the top of a history window that ended `refused_age`: no attempt further back;
- the top of a history window that ended `refused_auth` since the relay's last probe, when NIP-42 has no session left to try. With `auth = "off"` that is at once. With `auth = "on"` it is when the session with `access = auth` ended `refused_auth` too. Why at and below: history has no reason to expect another answer for an older window, and each one would cost the relay a refused request;
- the top of a history window that ended `refused_size` since the relay's last probe, on a relay with the broad-filters flag: that window goes to paged `REQ`, and a flagged relay gets no `REQ` walk ([#class](#class)). On a relay without the flag this is no such point: history asks that window by paged `REQ`, and goes on below it by NIP-77.

The windows below such a point stay `unknown`: no session claims them. A new probe ([#class](#class)) clears the depth limit and lets history ask the window of the last two points once more. "Since the relay's last probe" is read from stored values: the start of the session against `probed_at` of the relay's status row. So a point holds at every step of the plan and after a restart, and a refused window costs the relay one request for each probe, not one for each step. A window that ended `refused_age` is not asked again after a probe.

<a id="one-walk"></a>**One walk per endpoint.** From v0.3 a path relay walks no history when its endpoint is catch-all below its parent path (`endpoint.catch_all` is true: step 1 of the alias test, [census.md#alias-test](census.md#alias-test)) and it is not the reference of that endpoint. Its range is empty, so it counts as done; the reference walks the history of the endpoint. The census runs that step 1, without its NIP-11 GET, for each endpoint and parent path with two or more `active` relays, every 30 days (start value); until it has a result, every path walks. Live does not change: each path keeps its socket until the alias test of v0.5 decides. Why: 11,671 of the 12,492 test corpus URLs are on hosts with two or more URLs (516 hosts; `nos.lol` has 28), every path walks every month under one host budget, and a catch-all host serves the same events on each path. The simulation of 2026-12-21 at network size gives 123 to 263 days to finish with every path and 25 to 43 days with one walk per endpoint (5 MB/s, 2 history months). Limit: a catch-all host whose real paths hold other events (haven) gets their history from v0.5 on, when the document rule tells them apart. Tests: `plan::one_walk_per_endpoint`, `history::catch_all_reference_walks`.

<a id="recovery-windows"></a>**The windows of live recoveries.** The range also holds, above its top, the asked window `[since, t_to)` of each closed live recovery of the relay ([#live](#live), "The session of a recovery"), from `since` up. A recovery claims no window, and the relay's answer to it can end at its cut, so history asks those seconds again like any other second of the range: newest first, by the method of the relay's class, inside one month and an open window, until a closed history session holds them. The points above bound the range below their top only, so a recovery window above them is asked; a history session on it that ends refused is a new point. The history cursor `pos` of a relay is the lowest `created_at` that its history reached going back from the top of its range ([data.md#postgresql](data.md#postgresql)), and it moves only down. A history session moves it, to its `t_from`, only when its written window is not empty and starts below the top of the range. With a cursor, that top is `pos`: the newest position, also one whose move still waits for its epoch. With no cursor, it is the lowest top of the relay's history windows that ended `refused_age`, `refused_auth` or `refused_size`, also after a new probe, and the clock while the relay has no such window either. Every other session sends no move and gives the relay no cursor: a session on a recovery window at or above that top, and a session that covered nothing (`t_from = t_to`), as a refused one. So a relay whose first history session was refused has no cursor (`pos` is NULL) after each session on a recovery window, `ok` or refused, and its range still goes up to the start of that first session. Why: `pos` is the top of what history still asks below; a session on a recovery window that raised it, or set it on a relay with none, would put the whole span between the first history session and the recovery window, which live already brought, back into the range, and the next walk would read it again (about 10.8 M events a day on `nos.lol`, estimate from the sample of the live gap row). Every recovery counts, also one whose answer was short: a relay can cut below its `page`, and a short answer proves nothing. With `since = "none"` history asks nothing, so no recovery window either; a relay of class `live` has no history, so the part of its gap above its cut stays `unknown`.

A relay with no second left to ask is done. So a relay with no closed history session is not done. One `ok` session does not make a relay done while an older month waits. A relay whose older windows are refused is done: history asks it nothing more. Its next probe reopens only a window that ended `refused_auth` or `refused_size`.

**Revisits and audit.**

| Relay class | Recent window | Older months |
|---|---|---|
| `nip77` | NIP-77 on the last 48 h, every hour | from v0.5, the audit: NIP-77 over every month in turn: months younger than 30 days once a day, older months once a week; a full round in less than 7 days (target) |
| `paged` | with a live socket, none: live and the windows of its live recoveries ([#recovery-windows](#recovery-windows)) bring it; without one, the daily walk below | none: no deep re-verification on paged relays; older coverage comes from the history session only |
| `live` | nothing beyond live | none |

<a id="recent-walk"></a>**The daily walk.** A relay without a live socket (socket state `revisit`) that is not of class `nip77` gets one `REQ` walk of its recent window a day, inside a quarter of its host's request budget. The window starts 1 h below the top of the relay's newest closed walk in `sessions` and at most 48 h back: `[max(top − 1 h, now − 48 h), now)`, the last 48 h for a first walk. So two walks overlap by an hour, however long a walk takes. The walk is due 24 h after that top. One `COUNT` of the window comes first. When its pages (count ÷ 500 + 2), with the pages of the other daily walks of the host in the last 24 h, stay at most 6,480 (a quarter of the 25,920 requests a day of 18 a minute; start value), the walk asks the whole window. Else it asks the newest part that fits, the window × what fits ÷ its pages; the older part stays `unknown` (no session claims it), and `status` counts the relay ([cli.md#status](cli.md#status)). With no count in the answer (`CLOSED`, a `NOTICE`, a timeout), the walk asks the whole window and stops where the host's quarter ends. A path of a catch-all endpoint that walks no history ([#history-asks](#history-asks)) gets no daily walk: its reference has it. Why a quarter: a 48 h walk takes 2D ÷ 500 + 2 requests for a relay with D new events a day, so one relay above 6.48 M a day takes the whole host budget, and `nos.lol` at 10.8 M a day (study #1311) would take 167% of it, so history on that host would never move (the simulation of 2026-12-21; #1485). Why no walk with a live socket: live brings each event as it arrives, and history asks again each part of a gap that a recovery did not get ([#recovery-windows](#recovery-windows)). Tests: `revisit::by_class`, `revisit::window_from_top`, `revisit::host_quarter`, `revisit::kill_mid_walk`, `scheduler::paged_live_relay_no_walk`.

**Changes of `since`.** Further back: the scheduler opens the new windows; a window already covered by an `ok` session is not asked again. Further forward: history stops asking for the older months; no row is deleted. Events older than `since` that arrive on their own (live, revisits) are kept: `since` limits only what history asks for.

**Budget.** When the governor removes the credit, or the monthly transfer quota runs out ([flow.md#governor](flow.md#governor)), open history sessions close as `budget` at the point reached and restart when credit comes back.

Tests: `plan::recovery_window_asked` (over 1,000 steps of the plan with a moving clock, every second of each recovery window at or above `since` gets a history session until a covered window holds it, and none after; none with `since = "none"`), `scheduler::gap_above_page_asked_again` (a replay relay that cuts every answer at 500 events, mode `PageCap`, holds 2,000 events in a live gap: the recovery gets 500, then a history session of the relay's class covers the recovery window `ok` and the record has a sighting on that relay of each of the 2,000 events), `scheduler::recovery_window_keeps_cursor` (two recoveries one day apart: on a `paged` relay the history cursor is the same before and after each session on a recovery window; on a relay whose first history session was refused, mode `RefuseOld`, it is NULL after that session, after an `ok` session on a recovery window, after a restart and after a new probe; on both, no `REQ` with `until` asks a second above the top of the first history session and outside the recovery windows), `plan::refused_windows_stop` (over 1,000 steps of the plan with a moving clock, a relay whose window ended `refused_age`, `refused_auth`, or `refused_size` with the broad-filters flag, gets no history session at or below the top of that window, and none above it when that session was its first, outside the windows of live recoveries; after a new probe the last two get that window once more; a relay for which the function of the plan gives no window gets no session), `scheduler::refused_window_asked_once` (a replay relay that answers each read below a time with `CLOSED restricted:`, mode `RefuseOld`, receives one request for the refused window over 20 steps of the plan and a restart of collect, and one more after a probe), `scheduler::refused_size_window_goes_to_req` (a replay relay that refuses every NIP-77 set that is not empty gets one `neg` session per month, then the `req` sessions that cover it).

Release: v0.2 (rules 1 to 4, history order, the windows of live recoveries), v0.3 (revisits by class and the fair scheduler on every relay of the registry), v0.4 (the first kept month as a bottom of history), v0.5 (audit cycle).

Open: the 7-day audit round is measured in a row of [../EXIT.md#v1.0](../EXIT.md#v1.0). With `since = "all"` history asks each relay every month down to `created_at` 0, also below its oldest event: 85 months at 2026-12 (79 at the end of the test corpus, 2026-06: 0.99 M sessions over its 12,492 relay URLs, against 8.47 M by calendar month); with 2 months of history open at once and 600 s to close a window, about 7 h after a fresh start, against 57 h (measured 2026-12-15, the study "how history ends at the oldest event of a relay", `DECISIONS.md`). How many of these sessions find nothing, and their share of the request budget of a host, is read from the soak.

<a id="sessions"></a>
## Sessions and coverage

A session says: this relay, with this method, with this access, for this window, gave this result. It is the only proof of coverage; a gap is also a row. "We do not have it" and "we did not ask" are different answers: **unknown is not zero**. A session never claims a window it did not read, and never claims an absence that a spot check found false.

Session ids come from the PostgreSQL sequence `session_id`, taken in blocks of 1,000 per process and never reused, also after a restore. A session writes one row at open (`status = open`, `ended = 0`) and a final row at close; the table keeps the latest by `ended` ([data.md#sessions](data.md#sessions) has the DDL).

What collect writes in each session row:

| Field | Content |
|---|---|
| `relay`, `access` (`anon`, `auth`), `method` (`live`, `req`, `neg`) | who and how |
| `filter` | the filter as JSON, with the skipped kinds (key `skipped`, a sorted array of closed runs `[first,last]`, for example `[[7,7],[20000,29999]]`; when live lists the kept kinds ([#live](#live), "The filter"), the key `kept` in its place, the runs of the kinds at another level, and every other kind is skipped). At most 64 runs (start value), so the note is at most 907 B: past 64, the two runs with the fewest kinds between them become one, which can name a kept kind as skipped and so makes only its absence unknown, never a skipped kind kept. Why runs: the ephemeral kinds alone are 10,000, and as single kinds they were 60 KB in each live row, held in the writer by no permit; for live, how the start was set (`EOSE`, first event, `since`, resume); the asked window when it differs from the covered one; a saturated second |
| `t_from`, `t_to` | `req`, `neg`: the `created_at` window covered, `[t_from, t_to)` |
| `started`, `ended` | live: the arrival window covered, `[started, ended)`; all methods: when the session ran |
| `found`, `missing` | copies or ids found; `neg`: the ids unserved by the relay ([#nip77](#nip77)) |
| `remote_ids` | `neg`: the size of the relay's set for the window, local ids in the window − `have` + `need` ([#nip77](#nip77)); 0 for `live` and `req` |
| `bytes`, `messages`, `pages` | the cost of the session (spot check requests included) |
| `rejected` | counts by reject reason ([#verification](#verification)) |
| `unserved` | `neg`: the first 100 unserved ids |
| `status` | one of the eleven values below |

The status values, with their stored numbers ([data.md#sessions](data.md#sessions)): `open` 0, `ok` 1, `interrupted` 2, `saturated` 3, `refused_auth` 4, `refused_size` 5, `refused_age` 6, `refused` 7, `violation` 8, `budget` 9, `inconsistent` 10. Their meanings are settled with the logical model at the tag `0.10.0` and freeze with it at v1.0 ([data.md#freeze](data.md#freeze)).

| Status | When | Covers | Next |
|---|---|---|---|
| `open` | row written at open | not yet | the final row replaces it |
| `ok` | `req`: the walk ended (empty page, or `until` below `since`) and every spot check passed; `neg`: complete, unserved ids not above the rule of [#nip77](#nip77) (> 1% of the need ids and ≥ 10), every spot check passed; live: closed by us (renewal, clean stop) | `req`, `neg`: the whole window; live: `[started, ended)` | revisits and audit visit it again |
| `interrupted` | socket closed, 30 s silence, two missed pongs, crash; live: a reading pause over the limit, a `CLOSE` sent by a disk guard; a live recovery: always, also at its `EOSE` ([#live](#live)) | `req`: the stretch walked and checked; `neg`: nothing; live: `[started, ended)`, `ended` = the instant reading stopped; a live recovery: nothing | the next visit starts there; live: the recovery `req`; a live recovery: history asks its asked window ([#recovery-windows](#recovery-windows)); before its `EOSE` the next recovery also asks its gap again |
| `saturated` | a second with more events than the page, even split by kind | all but that second | the second stays a named gap |
| `refused_auth` | `CLOSED auth-required:` or `restricted:` | nothing | NIP-42 if `auth = "on"`; when NIP-42 has no session left to try, no history at or below the window until the next probe ([#history-asks](#history-asks)) |
| `refused_size` | NIP-77 refused even at a 1 h window | nothing | paged `REQ` on that window; on a relay with the broad-filters flag, no history at or below the window until the next probe ([#history-asks](#history-asks)) |
| `refused_age` | `neg` only: NIP-77 refused the window for its age | nothing | no attempt further back: no history at or below the window ([#history-asks](#history-asks)) |
| `refused` | the host pause began: `CLOSED rate-limited:`, or a refusal that stopped the next request | `req`: the stretch walked and checked; `neg`: nothing; live: `[started, ended)` | after the pause, the rest |
| `inconsistent` | a spot check found a claimed absence false | nothing | asked again at the next visit; 3 in a row: one class down |
| `violation` | invalid ids or signatures > 1%; unserved ids > 1% of the need ids and ≥ 10 ([#nip77](#nip77)); a sampled need id not served; out of filter > 1% of a page | nothing | violation wait from 15 min; its wanted rows are deleted |
| `budget` | the governor removed the credit, or the monthly cap | `req`: the stretch walked and checked; `neg`: nothing | restarts with credit |

**Partial coverage, one rule.** A `REQ` walk goes back from `t_to`. When it stops as `interrupted`, `refused` or `budget`, the final row sets `t_from` to the oldest `created_at` that both a complete page and the last passed spot check cover ([#spot-checks](#spot-checks)); a stretch with no missing known ids needs no check. So `[t_from, t_to)` is exactly the stretch walked and checked; the part after the last check is walked again at the next visit. A NIP-77 session is all or nothing: if it stops before the end, fails a sample or has unserved ids above 1% of its need ids and at least 10, the row sets `t_from = t_to` and covers nothing; the asked window stays readable in `filter`. A session that covers nothing (`refused_auth`, `refused_size`, `refused_age`, `inconsistent`, `violation`) also writes `t_from = t_to`. A live session's `[started, ended)` is exactly the time collect read its socket: it ends at the instant reading stopped, never later ([#live](#live)). So the written window of a closed session is always exactly what it covers (minus the named second of `saturated`). The two axes never mix: one hour of live covers no second of `created_at`, and the reverse.

**Presence: four answers.** Is event E on relay R at time T? The full rule is in [data.md#presence](data.md#presence); it reads this installation's evidence (`src = 0`) and labels imported evidence.

| Answer | When |
|---|---|
| `served` | a `live`, `req` or `import` sighting (E, R) with first seen ≤ T, and no later gone record |
| `announced` | only `neg` sightings (E, R) with first seen ≤ T, and no later gone record |
| `absent` | `kind(E)` outside the [restricted set](#restricted), and: a gone record of an `ok` audit or walk session with the same access (from v0.5); or a closed history session with the same access, ended ≤ T, whose written window covers `created_at(E)`, without E, that did not skip `kind(E)` (statuses `ok`, `saturated` outside its second, or the written stretch of `interrupted`, `refused`, `budget`) |
| `unknown` | every other case; a window removed by `prune` or `keep` answers `unknown` with the reason `removed` |

An absence count always says for which access it holds. Absence is never claimed for a kind of the [restricted set](#restricted), in any session: the answer is `unknown` with the reason `restricted_kind`. With `provenance = "off"`, presence answers "not recorded". Imported data writes no sessions, so its absence stays unknown.

```sql
-- seconds of created_at covered by method and status, one relay (reader user)
SELECT method, status, count() AS sessions, sum(t_to - t_from) AS seconds
FROM bigbrotr.sessions FINAL
WHERE relay = (SELECT id FROM bigbrotr.relays WHERE url = 'wss://nos.lol') AND method IN ('req', 'neg')
GROUP BY method, status ORDER BY method, status;
```

```
┌─method─┬─status───────┬─sessions─┬────seconds─┐
│ req    │ ok           │       14 │    1209600 │
│ req    │ interrupted  │        3 │      21877 │
│ req    │ saturated    │        1 │    2592000 │
│ neg    │ ok           │      211 │  172368000 │
│ neg    │ refused_size │        1 │          0 │
│ neg    │ inconsistent │        2 │          0 │
└────────┴──────────────┴──────────┴────────────┘
```

Seconds add up per session: two sessions on one window count twice. The union of intervals is the coverage view ([data.md](data.md)).

Tests: `session::written_window_is_read_window` (property test over random walks with stops, pauses and failed checks: the written window of every closed session equals the stretch read and checked), `session::pause_never_covered`, `session::nothing_covered_by_failed_check`. Held-out checks in `tests/acceptance/` ([code.md#acceptance](code.md#acceptance)), with no product code: at v0.1 an independent client holds live subscriptions to the first 4 tracer relays and logs `(relay, id)`; every logged pair inside a covered live span has a `live` or `live_auth` sighting, read with its own SQL ([../EXIT.md#v0.1](../EXIT.md#v0.1) row 2). In the exit table of v0.2, for 20 real relays of at least 5 software families (the family from the families fixture of the acceptance tests, [../EXIT.md](../EXIT.md)), every id that an independent paged `REQ` of a random sub-window (at most 1 h) of an `ok` history session returns is in the record ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 5).

Release: v0.1 (live sessions, the live oracle), v0.2 (history sessions, all statuses, `remote_ids`, the history oracle; the columns and status values are settled with the logical model at the tag `0.10.0`; frozen at v1.0).

<a id="audit"></a>
## Audit and transitions

From v0.5 the NIP-77 audit compares the relay's set with ours again, on the schedule of [#scheduler](#scheduler), and records what a relay no longer has. Before v0.5 the have list and the missing known ids of a walk are only spot-checked and nothing is written for them ([data.md#presence](data.md#presence) states this limit).

What an `ok` audit session records, after its spot checks pass:

- **Retention.** When the relay keeps only recent events, most of our ids in its old windows are gone together. The session writes one `retention` row with `t_min`, the oldest `created_at` that the relay still holds in the window: "relay R holds none of our ids with `created_at` below `t_min` in this window". No row is written per id below `t_min`.
- **Holes.** A have id at or above `t_min` (gone from a range the relay still serves) becomes one `gone` row of `transitions`: `(created_at, id, relay, at, session)`.
- **Returns.** The local set excludes the ids recorded as gone and the ids below the latest `t_min`, so the next audit sees a return as a need and writes a `back` row.
- **Denominator.** The session writes the size of the local set it compared in `sessions.compared`. The removal statistics count ids from it, one pass per window, never the sum of all passes ([statistics.md#relay-removal-month](statistics.md#relay-removal-month)).

The table forms are in [data.md#transitions](data.md#transitions); the removal statistics read these records and `sessions.compared`, and class each gone copy by cause ([statistics.md#removal-causes](statistics.md#removal-causes)).

Rules:

- Gone records come only from sessions that end `ok`, with the same access as the sightings they refer to: the NIP-77 audit above, and a `REQ` walk whose spot check asked a missing known id by id and found it not served. So a paged relay gets a `gone` row for each sampled known id that its walk did not return and that it no longer serves by id; the ids it did not sample stay as they are. A partial, refused, `inconsistent` or `violation` session writes none: a relay limit or a false set must not look like a deletion.
- No gone record and no retention effect for a kind of the [restricted set](#restricted).
- A sighting keeps one time (first seen) and its method; it is never updated. "Is it still there?" is answered by sessions and gone records, never by a last-seen time.
- Paged relays get no deep re-verification: no audit cycle, only the gone rows of their walks' spot checks.
- With `provenance = "off"`: no gone records.
- Asking a paged relay "do you still serve these ids?" (an id-check job) is a later row with a trigger ([../../ROADMAP.md](../../ROADMAP.md)).

Tests: `audit::walk_gone_rows` (a paged replay relay deletes 5 known ids: an `ok` walk whose check samples them writes 5 `gone` rows; an `inconsistent` walk writes none; a kind 1059 id writes none).

Exit tests of v0.5: the gate tests of the audit on replay relays, `audit::walk_gone_rows` included. Rows of [../EXIT.md#v1.0](../EXIT.md#v1.0), because they are long: a full audit round over all NIP-77 relays ends in less than 7 days; over the window the check is given, less than 1% of the ids of an external reference list (the v0l JSONL dumps of that window) is missing from the record (start value). The window is one month in normal operation; the v1.0 row ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 15) gives it the days of the 7-day run, because no stage keeps a month of data; the gone rows and retention facts per sighting are measured and written.

Release: v0.5.

Open: that the v0l monthly dumps are still published is not verified; without them the completeness exit uses the held-out oracle of [#sessions](#sessions) on a larger relay sample.

<a id="limits"></a>
## What one installation does to one relay

Permits protect the machine ([flow.md#permits](flow.md#permits)). These limits protect relays: a table of what one installation does to one relay in a day, the per-host budget that enforces it, the per-address table that both roles use, and the per-relay limits. When a limit is reached, only that relay, host or address waits.

**Per relay, per day** (an `active`, `up` relay of class `nip77` with a live socket; start values):

| What | Role | New connections a day | Requests a day |
|---|---|---|---|
| live subscription | collect | 1, kept open; renewed every 24 h on the same socket | 1 `REQ`, plus 1 recovery `REQ` after each reconnection or pause |
| keepalive | collect | — | 1,440 WebSocket pings (not requests) |
| recent revisit: NIP-77 on the last 48 h, every hour | collect | up to 24 (the history socket closes after 10 min idle) | 24 `COUNT` + 24 `NEG-OPEN` |
| backlog history and audit | collect | 1 per visit | in sequence, at most 18 a minute while it runs, with its spot checks |
| body fetch by id | collect | when the relay announced ids without a known body | `REQ` by ids, at most 500 ids each, inside the 18 a minute |
| `open` + `read` | census | 48 (every 30 min), or none while collect's reconnects are the rounds ([census.md#cadence](census.md#cadence)) | 48 `REQ` |
| NIP-11 and HTTP facts (v0.5) | census | — | HTTP `GET`s at the intervals of [census.md#cadence](census.md#cadence) |
| write probe (v0.5, only when turned on) | census | 4 | the `h` slot every 6 h, the `d` slot once a day in place of one `h` write; each written and read back ([census.md#write-probe](census.md#write-probe)) |

A `paged` relay with a live socket gets no recent revisit; one without a live socket gets one walk a day instead of 24 NEG sessions ([#recent-walk](#recent-walk)). A `down` relay gets only the failure ladder ([#backoff](#backoff)). A `dormant` relay gets one census check a day. A paused host gets nothing new until the pause ends.

**Per relay and per host, enforced** (start values; the 7-day run of v1.0 sets the final values):

| Limit | collect | census | Together | When reached |
|---|---|---|---|---|
| new connections per relay | the rest | 2 an hour | 12 an hour | the connection waits |
| new connections per host, all relays of the host | the rest | lengthens its interval for that host ([census.md#pace](census.md#pace)) | 60 an hour | the connection waits; a live reconnect goes before a history or census connection |
| requests (`REQ`, `COUNT`, `NEG-OPEN`, requests by ids) | 18 a minute | 2 a minute | 20 a minute | the request waits |
| after a refusal | collect's request rate halves (down to 1 a minute), then rises by 1 every 10 min without a refusal | — | the host pause ([#backoff](#backoff)) | nothing new goes out |

**The connection budget is shared through PostgreSQL.** Each role counts its new connections and NIP-11 `GET`s per relay and per host and UTC clock hour in the relay status rows (`relay_status`, columns `hour_start`, the start of that hour, and `conns_hour`; the count of a host is the sum over its relays), in the same statement that reads the host pause before a new connection ([data.md#postgresql](data.md#postgresql)). census writes its `open` + `read` connections, its other checks and its NIP-11 and HTTP `GET`s there too; collect writes its live, history, audit and body fetch connections. The CLI commands that dial a relay (the validation of `relay add`, `relay check`, `relay probe`, `relay sync`) go through the same statement: they read the host pause and count their connections and requests in the same columns. Every reader of the counts reads the same columns, so the total holds across processes. The columns hold only the current hour; the hourly counts of the past are the `checks` rows, because from v0.3 every new connection of collect and of the census writes one ([#backoff](#backoff)). The CLI writes no `checks` row; its connections are counted only in the budget columns. A `refused` pause always wins: during the pause nothing new goes out, whatever budget is left. The live socket of a relay uses about 1 new connection a day and the hourly revisit up to 24, so 12 an hour per relay leaves room for the failure ladder's first minutes.

Why these values: khatru's defaults allow 1 new connection per 5 min per IP and 20 filters a minute per IP, each after a burst of 100; nostr-rs-relay's configuration recommends about 10 subscriptions a minute (from their code and configuration). A host with many relay paths shares one budget: its relays take turns, and the census stretches its interval for them ([census.md#pace](census.md#pace)). One relay with 10 M events needs 20,000 pages: about 18.5 h at 18 pages a minute (estimate).

**Per resolved address: one table in `net`** (used by collect and the census; start values):

| Limit | collect | census | When reached |
|---|---|---|---|
| connection opens | 4 a second, shared | (shared) | opens wait |
| live sockets | 32 | — | the relays beyond get no live socket (socket state `revisit`, [#relays](#relays)) |
| other sockets (history, audit, body fetch; census checks) | 12 | 4 | requests wait |

Shared CDN addresses are exempt from the socket caps, not from the open rate, because thousands of unrelated hosts share them (3,993 URLs of the test corpus on Cloudflare, measured). An address is a CDN address when it is inside the published address ranges of a CDN provider that publishes them, Cloudflare first. The release ships these ranges in one small file, `config/cdn-ranges.txt`, made by `gates/seeds/` from the providers' published lists together with `config/seeds.txt`, refreshed by a pull request before each release; the release check refuses either file when it is older than 60 days ([code.md](code.md)). No ASN database and no file from the user is needed. Every other rule still holds for a CDN address. Why caps: one non-CDN address of the test corpus carries 52 host names (1,522 URLs), another 20 hosts (288 URLs), and 8 addresses carry 10 or more hosts (measured on the test corpus).

**New connections of the host.** Beside the 4 opens a second of each address, every open waits for its turn in the pace of the host, `[resources] new_connections_per_second` ([config.md#resources](config.md#resources)). collect opens one connection every ⌈4,000 / (3 × value)⌉ ms over all addresses (3/4 of the value; 67 ms at the default 20), and the census one every ⌈4,000 / value⌉ ms ([census.md#pace](census.md#pace)). A host name with both address families takes two turns. The wait is no part of the open timeout. A start with 1,812 live sockets opens them in about 2.6 min at 20 (estimate); a relay that is not open yet has no live arrival times, and its gap returns as `req` ([#live](#live)).

**Per relay:**

| Limit | Value (start value) | When exceeded |
|---|---|---|
| Sockets | 1 live + 1 history; body fetch connections when the fetcher asks there | history waits its turn |
| History subscriptions | 1, at most one request in flight | the next page waits |
| Live rate | 500 events/s, burst 5,000 | the socket is not read until tokens return; a pause over 10 s in 60 s ends the live session ([#live](#live)) |
| Message | `max_event_size` + 1 KiB (513 KiB at the default); 2 MiB inside a NIP-77 session | request closed, message-limit gap of the session |
| Silence inside a request | 30 s without bytes (90 s on Tor) | request closed `interrupted`, named gap |
| Keepalive | ping every 60 s; 2 missed pongs | socket closed, session `interrupted` |
| Invalid ids or signatures | > 1% of copies and ≥ 10, per session | close, `violation`, violation wait |
| Out of filter | > 1% of a page | `violation` |
| Cold rows in RAM | per relay 1/8 of the cold total, from 2 MiB to 32 MB ([flow.md#permits](flow.md#permits)); at most 512 MB in total | that relay is not read; its live cursor stays pinned; a pause over the limit ends its live session; at the total: no new history permit ([flow.md#cold-quota](flow.md#cold-quota)) |
| Ids without body | 1,000,000 wanted rows per relay | no NIP-77 credit for that relay until they go down |
| Credit share | to the relay with the fewest bytes served in 24 h | large relays wait their turn |
| New bodies | no cap | alert `SoleSourceHigh`; past the history guard its live subscription closes first ([flow.md#give-up-order](flow.md#give-up-order)) |

These are constants in the code, not configuration keys ([config.md#constants](config.md#constants)). A constant becomes a key only when two real installations need different values.

**The refusal measure.** From v0.3 collect and the census count, per relay and day: new connection attempts, requests, refusals by answer (429, 403, 503 with `Retry-After`, `rate-limited:`, a refused-class `NOTICE`), and connections refused after a success in the last 24 h (columns `conns_day`, `requests_day`, `refusals_day`, `refused_after_success` of the per-relay status row; per host by sum, [data.md#postgresql](data.md#postgresql)). A connection refused after a success is a refused upgrade at most 24 h after the success time of the relay, which is the newest of a new connection of this installation that the relay answered and an event received on collect's live socket (`live_event_at`); a refused request on an open socket is not one. A refusal of the upgrade opens no session, so the measure counts connection attempts, not sessions. Both long runs of v1.0 use one pass value: the relays with refusals in more than 10% of their connection attempts on any day of the run are at most 5% of the relays of the run (start value), reported per relay software family, with the share of sessions closed `refused` reported beside it ([../EXIT.md#v1.0](../EXIT.md#v1.0)). One source: the `checks` rows, from v0.3, so the v0.3 run and both long runs of v1.0 read `checks`. At v0.2 nothing writes these counters (`DECISIONS.md`, the day counters row), so the v0.2 run reports in place of the measure the relays whose host was paused in the run (`refused_until`), per family ([../EXIT.md#v0.2](../EXIT.md#v0.2) row 4). The software family comes from the families fixture of the acceptance tests ([../EXIT.md](../EXIT.md)): no NIP-11 is fetched before v0.5. In production the alert `RefusedHigh` reads the counters: more than 5% of the active hosts refused this installation more than once on the current UTC day ([flow.md#alerts](flow.md#alerts)).

Tests: `addr::table_matches_spec` (the per-address table in the code equals this one), `addr::cdn_exempt` (an address inside the shipped ranges has no socket cap; one outside has), `host::budget_enforced` (a replay host with 40 relays counts the connections and requests of both roles over 2 h: never above 12 an hour per relay, 60 an hour per host, 20 requests a minute), `host::refused_wins` (a host that answers 429 with `Retry-After: 120` gets nothing new for 120 s with budget left), `host::cli_in_budget` (`relay probe` and `relay check` on a host at its hourly ceiling wait; their connections are counted).

Release: v0.1 (4 opens a second per address), v0.2 (per relay, the per-address table, the request ceiling), v0.3 (the connection budget shared with the census and the CLI, the pace of new connections of the host, the refusal counters, the shipped CDN ranges, the refusal measure from `checks` rows).

Open: every value of this section is a start value; the 7-day run of v1.0 sets them from the refusal measure, and the soak on staging reports the measure earlier.

<a id="levels"></a>
## Storage levels and provenance, as seen by collection

Verification always runs on the full event at admission. The level of a kind decides only what stays after ([config.md#levels](config.md#levels), [data.md](data.md)).

| Choice | Effect on collection | Effect on NIP-77 |
|---|---|---|
| `full`, `lean`, `meta` | the same: the event is fetched whole and verified; then everything is kept, or all but the content (`lean`: tags and signature stay), or id, author, kind and time (`meta`) | works: only id and `created_at` are needed |
| `skip` | counted (unverified) and dropped; the kind goes into `sessions.filter`, so its absence stays unknown; with `default = "skip"` live and history ask only for the kept kinds (≤ 64) | the filter lists the kept kinds; with an open default, skipped ids that relays store come back at each audit: they stay in the map 48 h as `skipped`, and `config check` warns and proposes `meta` |
| the `encrypted` group (default `lean`) | like any kind at its level | like any kind; a storage group only. Absence and sampling follow the [restricted set](#restricted), which holds kinds 4 and 1059 of this group and kinds 78 and 30078 outside it |
| a kind raised from `lean` or `meta` to `full` | old rows stay as stored; new events and imports get the new level. From v0.5 `bigbrotr refetch --kind K [--since]` starts the refetch job: it reads the ids of kind K below the new level, asks their holders by id (500 per filter, the body fetcher, its credit and the host budget) and writes the richer row with the stored `ins` ([cli.md#refetch](cli.md#refetch)) | NIP-77 lists only ids outside the local set, so it never sees a known id again: only `refetch` makes old rows richer |
| `provenance = "off"` | no sightings, no gone records; copies after the first are counted and not written | global local set ([#nip77](#nip77)); traffic warning in `config check` |
| `provenance` back to `"all"` | sightings resume from that moment; the period without them reads "not recorded", never "zero relays"; the fallback read on `events` keeps stored bodies from being written again ([#dedupe-map](#dedupe-map)) | per-relay sets rebuild from the new sightings |
| `since` further back | new windows; nothing already done is repeated | new windows |

Ephemeral kinds (20000 to 29999) are `skip` by default. An explicit number or range in that span at `meta` or `full` is kept from live only: relays do not store ephemeral events, so history never asks for them, and their history coverage stays unknown. So every `req` or `neg` row names them skipped in its `filter` ([#sessions](#sessions)), also the `req` rows of the live socket: its recovery, which asks the kinds of live ([#live](#live), "The filter"), and the events that come before `EOSE`.

Release: v0.2 (the mechanism), v0.3 (the keys `default`, `provenance`, `since` and `[collect.kinds]` with the `encrypted` group, [config.md](config.md)), v0.5 (`refetch`).

<a id="auth"></a>
## AUTH to relays

NIP-42 AUTH is **off by default** (`[collect] auth = "off"`, [config.md#auth](config.md#auth)). Without it, a relay that needs AUTH to read gives sessions with status `refused_auth`, and the relay reads "auth required" in `relay show`. Why off: about 2 to 5% of relays declare AUTH: 41 of 1,960 hosts with a NIP-11 document state `auth_required: true` (2.1%, measured on the test corpus), and 78 of 1,476 relays carry `R auth` in the NIP-66 feed (5.3%, measured on live relays, two days of kind 30166 read 2026-12-10). The largest AUTH-gated class of events, direct messages, is closed to every installation key by design (NIP-17).

With `auth = "on"`, collect answers with the **identity key**: the installation's one stable name on the network, read from the file named by `BIGBROTR_IDENTITY_KEY_FILE` (`init` makes it at v0.3; the file rules are in [security.md#secrets](security.md#secrets), the file format in [census.md#keys](census.md#keys)). The same key signs the NIP-66 events when publishing is on, unless `[census.publish] key_file` names another key. One separation rule holds: the probe key (`BIGBROTR_PROBE_KEY_FILE`, made by `bigbrotr key new probe` only when the write probe is turned on), the identity key and a `key_file` key are three different keys, and `config check` refuses two equal ones. The identity key is never the user's personal key. `bigbrotr key show` prints its npub and the roles that use it; `bigbrotr key new identity` makes a new one (relays that allow-listed the old key must be told); `bigbrotr key import identity <file>` takes a key that a paid or member relay already admitted ([cli.md](cli.md)).

Why one stable key and not a key per session or per relay: on a relay that accepts any key, a stable key gets everything and the operator can recognise and ban it; on a member or paid relay, only the admitted key works; on a relay that serves protected events only to the involved key, no installation key works. A key per session gains nothing over a stable key and only escapes bans. A key derived per relay is a later row (trigger: a user asks for AUTH without a linkable identity).

collect answers a challenge only after a `CLOSED` with `auth-required:` or `restricted:`; a challenge alone does not stop public reads. Then it re-sends only the refused request, as a new session with `access = auth`. Copies seen only behind AUTH never mix with anonymous ones in presence answers. collect never pays a relay.

```
← ["AUTH","b1d9e7…"]                                   // challenge after the socket opens
→ ["REQ","L1",{"limit":0}]
← ["CLOSED","L1","auth-required: this relay serves authenticated users"]
→ ["AUTH",{"kind":22242,"created_at":1796817600,"pubkey":"<identity key>",
           "tags":[["relay","wss://paid.example.org"],["challenge","b1d9e7…"]],
           "content":"","id":"…","sig":"…"}]
← ["OK","4be1…",true,""]
→ ["REQ","L1",{"limit":0}]                             // new session, access = auth
← ["EOSE","L1"]
```

AUTH is never sent over a connection that failed TLS checks (such connections do not exist: [#dial-guard](#dial-guard)). It is sent over a `ws` connection on clearnet, which has no TLS ([security.md#plain-ws](security.md#plain-ws)): the signed answer names the relay URL and the challenge, so a copy that an on-path party takes is of use only against that relay for that challenge. Replay relays are `ws` ([code.md#replay](code.md#replay)), so every AUTH test on them covers it.

Release: v0.5.

<a id="tor"></a>
## Tor

`.onion` relays go through a SOCKS5 proxy (`BIGBROTR_TOR_PROXY=socks5h://tor:9050`; the `tor` service, which `config env` starts when `networks` holds `"tor"`, [deploy.md#services](deploy.md#services)). The proxy resolves the name; the name never reaches public DNS. Open timeout 30 s; silence inside a request 90 s. Everything else is the same: class, sessions, spot checks, admission.

**Proxy down.** If `networks` has `tor` and the proxy does not answer, at start or later, collect starts and runs anyway. `.onion` relays go on the failure ladder with reason `tor: proxy not reachable`, which the census never counts against a relay; no sessions are written, so their coverage stays unknown. The start line and `config check` say `tor: proxy not reachable, N relays waiting`. When the proxy returns, the ladder reconnects them. Why: a dead proxy must not stop thousands of clearnet relays.

I2P and Lokinet are a later row, with their own trigger ([../../ROADMAP.md](../../ROADMAP.md)).

Release: v0.5.

<a id="start-stop-crash"></a>
## Start, stop and crash

Collection is at least once and idempotent: write, wait for the acknowledgement with fsync, then move the cursors in one PostgreSQL transaction. Progress is never ahead of the data. Rows written twice have the same key and merge ([flow.md#epoch](flow.md#epoch)).

**Start.**

1. Read and check the configuration; refuse to start on any error (exit 2).
2. Take the advisory lock ([#role](#role)). Take the schema lock in shared mode and read the migration announcement row ([deploy.md#upgrade](deploy.md#upgrade), [data.md#postgresql](data.md#postgresql)); check the schema versions of both engines. From v0.3 also read the lock `prune_pause` ([#prune-pause](#prune-pause)): while a session holds it, collect closes its writer, which frees the advisory lock, and waits. With an announcement or an older database, collect waits for `migrate`; with a newer database or a different fingerprint it exits 2 (the table of [deploy.md#upgrade](deploy.md#upgrade)).
3. Repair what an unclean stop left, with no step for a person. A clean stop leaves no `open` session, so any `open` session row is the sign of an unclean stop. Each step is idempotent and deletes no row of the record. The close goes last: a stop during the repair leaves the sign, and the next start runs the whole repair again.
   0. From v0.2, at every start: first stop what an earlier process left running: one `SELECT 1` with each chain query id and `replace_running_query = 1`, which cancels such an insert and returns after it ended ([data.md#writer-stopped](data.md#writer-stopped)). A chain id ends in the token of `chain_token`, so no other ClickHouse user can hold one and stop the start. When the engine answers code 216 (it could not stop the insert in the 60 s of `replace_running_query_max_wait_ms`), collect logs the table of the id, never the id, and exits 1 before it reads a key or writes a row; Compose starts it again, and that start sends the replace again. So the completion never runs beside an insert of the earlier process that it reads. A locator insert of the earlier process has no chain id and can still run: nothing of the repair reads a locator. Then complete each epoch of collect that has an `epoch_journal` row ([flow.md#epoch](flow.md#epoch)). The fallback read on the `events` key ([#dedupe-map](#dedupe-map)) finds which of its bodies `events` holds; the sightings of those bodies are written with the journal's `ins`, `relay`, `method` and `first_seen` (the relay copies first, as in chain step 1); from v0.3 the samples of the row whose session has a final row in `sessions` (any status but `open`) are written with the journal's `ins`; then the journal row is deleted. A sighting whose body is not stored is not written (no sighting before its body); that body was not written, and the range again fetches it. A sample whose session has no final row is not written: the crash came before `sessions` was acknowledged, step 3.3 closes that session `interrupted`, and such a session has no rows ([data.md#samples](data.md#samples)). The stop above ended every insert of the earlier process, so no final row lands after this read ([flow.md#epoch](flow.md#epoch), step 4). The step writes only rows that the epoch already had, so a second run writes the same keys, which merge. One log line per epoch: its number, the sightings written, the bodies not found. A journal row exists only for an epoch that was not acknowledged, so after a clean stop the step reads one empty table.
   1. Check the cursors, at every start: every cursor with a position, because the `batch` rows do not name the cursors that an epoch moved. A history cursor holds when the written window `[t_from, t_to)` of a closed `req` or `neg` session of its relay holds it; a live cursor holds at or below W. A cursor ahead of its sessions moves back to what the sessions prove (a history cursor to the nearest `t_from` above it, or to no position), so a missing window is fetched again and never read as covered. A history cursor is always the `t_from` of a window that is not empty ([#recovery-windows](#recovery-windows)), so only a lost session row leaves one ahead; the nearest `t_from` above it can then be that of a session on a recovery window, and history reads again the span from the lost window up to that session. After a clean stop no cursor is ahead, so nothing moves. Each move is one log line that names the relay, the stream and both positions. This is the cursor part of `bigbrotr reconcile`.
   2. After an unclean stop, from v0.2: mark the insert days of the last 24 h for a rebuild of the locators (`id_index`, `tags`, `by_time`, `by_author`) in `marked_day` ([data.md#postgresql](data.md#postgresql)). `by_arrival` (v0.4) is not marked: it is synced and written in the step of the bodies, so an acknowledged epoch always has it ([flow.md#epoch](flow.md#epoch)). At v0.1 there is no `marked_day` and no mark: the locator inserts have no deadline and no skip, so an acknowledged epoch always has its locator rows ([flow.md#epoch](flow.md#epoch)).
   3. After an unclean stop: close every `open` session at W (or at the relay's `pinned` time) as `interrupted`.
4. Load the dedupe map: one scan of the ids with a `created_at` in the last 48 h ([#dedupe-map](#dedupe-map)); they hold for 48 h, as the ids that arrive (fill rule 1).
5. Read cursors, the registry and the host pauses; compute the live budget ([#relays](#relays)); dial relays at 4 opens per second per address, inside the per-host budget.
6. Queue the live recovery of every relay: at v0.1 from W − 120 s; from v0.2 from its live cursor `pos` − 120 s, which the `pos` statement of [#live](#live) has set to the earliest of W − 180 s, its `pinned` time and its `pos`.

An unclean stop of ClickHouse or of the host while collect kept running leaves no `open` session; maintain finds it and repairs the derived tables ([flow.md#epoch](flow.md#epoch)). `bigbrotr doctor` keeps the cursor check as proof ([cli.md#doctor](cli.md#doctor)).

Before the first socket, collect prints its plan: engines, filters, memory split, sockets, relay classes. Then one line per status event (governor changes, windows opened and closed, repairs, grouped per-relay errors and refusals), never one line per Nostr event. Outside a terminal the same lines are JSON, one per line.

```
$ bigbrotr collect
bigbrotr 0.3.0 · collect · config ./bigbrotr.toml (3c41e0a2)
store     clickhouse 26.8 at 127.0.0.1:9000 · postgres 18 at 127.0.0.1:5432 · schema ok
collect   20 relays from the list · networks clearnet · since all
          kinds default full · encrypted lean · ephemeral skip · provenance all
resources memory 6 GB → collect 1.08 GB · sockets 20 live + 20 history × 576 KiB · message pool 64 MiB
          live pool 16 MB · history credit 0 → 30 MB · dedupe 48 h 0.25 GB · bandwidth 5 MB/s
relays    class   n   history
          nip77   7   NIP-77 ids, then bodies once
          paged   11  REQ pages back to the oldest event
          live    2   live only (no history served)
12:00:01 live 20 / 20 connected · first EOSE after 0.4 s
12:00:10 governor credit 2 MB (+5%) · parts 9 · merges 0.02 · chain 0.11
12:00:11 history nip77 wss://nos.lol 2026-12 · 1 window (88,410 ids by COUNT)
12:01:40 history nip77 wss://nos.lol 2026-12 ok · 88,410 ids · 31,277 new · 57,133 known · checks 20 + 4 passed
```

**Ready.** `/readyz` is true when the last epoch was acknowledged in the last 30 s. `bigbrotr health collect` is the Compose healthcheck ([deploy.md](deploy.md)).

**Clean stop (SIGTERM).** Within 30 s: stop reading sockets, write the last epoch, close every session at W, exit 0. After that only the live gap needs recovery at the next start (from v0.2 also each older gap that no recovery answered, [#live](#live)). From v0.3, after the last epoch, the chain sets the clean-stop mark `collect_stop.clean`, which lets the day closure take collect as stopped; the next writer clears it when it takes the lock, before its first request ([statistics.md#clean-stop](statistics.md#clean-stop)). When that write fails, collect exits 1 and the mark stays false: the closure then waits for the next start.

**An upgrade.** collect holds the schema lock in shared mode while it runs and reads the migration announcement at each governor tick (10 s). When it sees one, it does what a clean stop does without exiting: it stops reading, writes the last epoch, closes every session at W, releases the schema lock, and waits without writing until Compose replaces it ([deploy.md#upgrade](deploy.md#upgrade)). When `migrate` gives up and deletes the announcement, the old collect takes the shared lock again and resumes as after a start: the `pos` statement of [#live](#live), then step 6, so every relay asks its gap as `req` from its live `pos` − 120 s. So a failed upgrade costs live arrival seconds, never a stopped collection. A hold lost with its connection (a terminated backend, a PostgreSQL restart, a cut socket) is taken again at once, when collect sees the end of that socket, not at the next tick, on a new connection, which keeps it also through an announcement, and both ledgers are read again under it. With no hold within 2 s (another session holds the lock in exclusive mode: a `migrate` applies; or PostgreSQL does not answer), or with ledgers that changed or cannot be read while no hold was there, collect exits 1 at once with no clean stop, as beside another holder of the collect lock ([#role](#role)): its last epoch would be written with no hold that it can prove. Compose starts it again, and that start waits at step 2. A clean stop and a pause prove the hold the same way once more before they close a session, and watch its connection until their last epoch is acknowledged: an end during the stop is taken again the same way, so a SIGTERM between two ticks, during the take, or a hold that ends while the stop writes its last epoch, ends in that exit 1 too, with no clean-stop mark. No epoch is acknowledged beside such an exclusive hold, also in the span before collect sees the end: the epoch transaction writes its `batch` row only while no session holds the schema lock in exclusive mode ([deploy.md#upgrade](deploy.md#upgrade)), so the epoch is refused and sent again until collect exits. The ClickHouse steps of an epoch in that span can still land beside the hold, unacknowledged: its journal row stays, and the next start completes them (step 3.0), as after a kill.

**What a crash costs.**

| Where it stops | In ClickHouse | Repeated after | Lost | Why no wrong row |
|---|---|---|---|---|
| epoch filling or sealed | nothing of this epoch | live as after a start (step 6); history from the cursor | live arrival times of those events (they return as `req`, inside the limits of [#live](#live)) | nothing was written |
| cold rows waiting in RAM | nothing of those rows | that relay from its `pinned` time | nothing | `pinned` is written in the epoch transaction |
| after `events`, before `sightings` | bodies without sightings, and the epoch's journal row in PostgreSQL | at the next start, step 3.0 writes the journaled sightings of every stored body; then the range again | nothing (from v0.2; at v0.1 the sightings of bodies that no relay serves again) | no sighting before its body: the step reads each body first |
| after `sightings`, before `sessions` | bodies and sightings | rows arrive again and merge; the earliest first seen stays | nothing | no session row, no coverage claim |
| after `sessions`, before `samples` (from v0.3) | the final session rows without their samples, and the epoch's journal row in PostgreSQL | at the next start, step 3.0 writes the journaled samples of every session whose final row is stored | nothing | a sample only beside its final row: the step reads each final row first |
| after `sessions` (from v0.3 after `samples`), before the PostgreSQL commit | the whole epoch | the range again; the open session closes `interrupted` at W | nothing | cursors did not move |
| after the commit | everything | nothing | nothing | — |
| power loss | the synced record parts; locator rows of the last seconds may be lost | as above; the start repair marks the locator days | the unacknowledged page cache | fsync of the record before the acknowledgement; the locators are rebuilt ([flow.md#epoch](flow.md#epoch)) |

**ClickHouse down.** collect stops by itself and waits. The unacknowledged epoch holds its permits; when permits run out, actors stop reading; after a pause over the limit each live session ends `interrupted` at the instant reading stopped ([#live](#live)). When the engine returns, the chain resumes and every relay asks its gap as `req`. Memory stays bounded. Lost: live arrival seconds, which return as `req`.

**PostgreSQL down.** The epoch commit fails after 5 s; the epoch is not acknowledged and is written again; rows merge by key. The session of the collect lock ends too: the next session of the writer takes the lock again before its first request ([#role](#role)), and from v0.3 compares the collect fence ([#collect-fence](#collect-fence)). From v0.3 the hold of the schema lock ends with its session too; a PostgreSQL that does not answer within the 2 s of the take that follows ends collect with exit 1 ("An upgrade" above).

**Panic.** The process aborts, Compose restarts it, the alert `RoleDown` fires ([flow.md#alerts](flow.md#alerts)), and the start path above runs.

**After a restore.** `bigbrotr reconcile` rebuilds every cursor from `sessions`, copies missing relay rows between the two engines, and moves the relay and session sequences above the maximum in ClickHouse ([cli.md](cli.md)).

Tests: `start::cut_epoch_completed_at_start` (collect killed after the `events` step of an epoch and before its `sightings` step, and again while its `events` INSERT still runs on the server: after the next start every body of that epoch has its journaled sightings and the journal is empty, by SQL; `doctor --json` shows 0 in every invariant; a body planted with no sighting and no journal row still counts), `start::replace_refused_stops_the_start` (the test reads the token and holds the chain id of `events` with a query of another user, so the engine refuses the replace with no wait: collect exits 1, the journal row stays, none of its sightings is written, and the log names the table and holds no token; after that query ended, the next start completes the epoch), `start::repair_after_unclean_stop` (cursors moved ahead of their sessions by a lying-disk simulation move back; the log names each move), `start::repair_stopped_midway_runs_again` (a stop between the writes of the repair: the next start repeats it), `start::map_loaded_before_dial` (copies of the 48 h before a restart arrive again: no fallback read, no second body row), `start::announcement_pauses_and_resumes` (an announcement: collect closes its sessions at W, releases the shared lock and writes nothing; the announcement deleted: collect resumes and asks every gap), `start::lost_schema_lock_ends_collect` (the backend of the hold terminated and the lock taken in exclusive mode before the next tick: exit 1, no clean stop, the live sessions stay `open`), `start::sigterm_after_lost_schema_lock_is_no_clean_stop` (the same, with a SIGTERM before that tick and at it: exit 1, the live sessions stay `open`, the clean-stop mark stays false), `start::sigterm_takes_a_lost_schema_lock_again` (the backend of the hold terminated and no other holder, then a SIGTERM before the tick: the stop takes the lock again, closes the live sessions and exits 0 with the mark set).

Release: v0.1 (chain, crash path), v0.2 (crash drill, the repair at start), v0.3 (the schema lock and the announcement).

<a id="traffic"></a>
## Traffic and capacity

Model for the history of N events at r copies per event (estimates; bytes per copy from the ingest model: about 2,500 B for a full event; 64 B for an id in NIP-77, measured):

```
ids     = N × r × 64 B
REQ     = N × r × 2,500 B          (each full copy once)
mixed   = f × ids + (1 − f) × REQ   (f = share of copies on real NIP-77 relays)
bodies  = N × 2,500 B               (added for the NIP-77 part, each body once)
```

At N = 1.4 G and r = 35: REQ 122.5 TB; all NIP-77 plus bodies once about 6.6 TB (estimate). The real total depends on f, and f is 0.41 to 0.72 (measured on the relays of the NIP-66 feed, [#nip77](#nip77)): mixed is 37 to 74 TB (estimate), plus the bodies that only NIP-77 relays hold, at most 3.5 TB. Paged `REQ` carries 94 to 98% of the mixed bytes. A laptop with 2 M events at 8 copies: about 40 GB by `REQ`, about 6 GB by NIP-77 (estimate).

Live cannot be reduced by NIP-77: its purpose is each copy as soon as it arrives. At 10 M new events per day: 1,121 copies/s at r = 9.69 (per canonical relay) and 2,671 copies/s at r = 23.08, so 2.8 to 6.7 MB/s (estimate). `bandwidth` limits history, never live.

Capacity per method (estimates on the reference machine, except where marked):

| Method | Producer offers | Kept | Limited by |
|---|---|---|---|
| live | the network: 116 new events/s at the planning rate | all | the relays |
| paged `REQ` | 929 relays × 1 subscription × 18 pages a minute × 500 = 139,350 copies/s | `bandwidth` (60 MB/s ≈ 24,000 copies/s) | `bandwidth`; with new bodies, the `events` writes; on one relay, its request budget |
| NIP-77 | 580 relays × 15,625 ids per round trip | the sightings writes: 2 M/s held, 3 M/s falls behind (measured, development disk) | the relays and the writer |
| body fetch | 16 connections × 500 ids × 1 `REQ`/s = 8,000 bodies/s, spread over hosts inside their budgets | — | busy when more than 2.7% of NIP-77 ids have no body |
| local import | the file | about 30,000 events/s with fsync on (measured); faster with fsync off and a final sync | `events` writes and merges |

At network scale the per-host budget changes nothing: `bandwidth` is the limit. It matters for one relay: a relay with 10 M events takes about 18.5 h by pages (estimate).

Release: v0.2 (model; f and the bytes per id from the study "NIP-77 share").

Open: f is a range from one hour at one vantage point, and it moves the history traffic by a factor of two; the soak on staging measures it again on every relay of the registry from v0.3.
