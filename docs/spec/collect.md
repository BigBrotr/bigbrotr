<a id="collect"></a>
# Collect: acquisition

`bigbrotr collect` is the role that talks to relays and writes the record. It keeps one live subscription on every relay it collects, fetches history by NIP-77 or by paged `REQ`, verifies every byte, stores each event body once, and writes one session row for each window it asks for. This file says how. Queues, permits, the epoch chain, the governor and the disk thresholds are in [flow.md](flow.md). Table DDL is in [data.md](data.md). Configuration keys are in [config.md](config.md).

Words used in this file:

| Word | Meaning |
|---|---|
| copy | One event as one relay sent it to us, once. |
| sighting | The record row that says: relay R gave us (or announced) event E, first at time T, by method M. |
| method | How a sighting was obtained: `live`, `req` (served on request), `neg` (announced in a NIP-77 set). |
| class | How the history of a relay is fetched: `nip77`, `paged`, `live` (no history served). A property of the relay. |
| window | A range of `created_at` that history asks one relay for. |
| session | One relay, one method, one access, one window, one result. The only proof of coverage. |
| W | The live watermark: the receive time up to which every live row of every relay is in a confirmed epoch. |

<a id="role"></a>
## The role and its parts

All the hot path runs in one process, because two things in it cannot cross a process boundary well: the dedupe map (tens of millions of ids) and the byte permits (a counter that stops reading a socket at the moment memory is full). A queue between two processes would hide the bottleneck that the governor must see.

| Task inside collect | How many | What it holds | Limit |
|---|---|---|---|
| actor | 1 per relay | 1 live socket, at most 2 history sockets, the state of its sessions | fixed socket reserve, about 0.94 MiB per socket (estimate), see [flow.md#permits](flow.md#permits) |
| verify pool | 1 thread per core | id recomputation (SHA-256), Schnorr checks | 58 to 89 µs per signature (estimate: libsecp256k1 benchmark, hardware not stated) |
| dedupe map | 1 | id, `created_at`, signature fingerprint, epoch tag; per-relay local sets of open windows | [#dedupe-map](#dedupe-map) |
| writer | 1 | buffers per table and partition | [flow.md#epoch](flow.md#epoch) |
| chain | 1 in flight | the sealed epoch while it is written | [flow.md#epoch](flow.md#epoch) |
| scheduler | 1 | open windows, cursors, who gets history credit | [#scheduler](#scheduler) |
| governor | 1 | the history credit, the `governor` row | [flow.md#governor](flow.md#governor) |
| metrics and health | 1 | `/metrics`, `/healthz`, `/readyz` on a separate port (9464), internal network only ([deploy.md](deploy.md)) | — |

Rules:

- **Only collect writes the event record** (`events`, `sightings`, `transitions`, `sessions`, and the locators `id_index`, `tags`, `by_time`, `by_author` in the same chain), plus the `relays` copy of each relay before its first row. census writes only its own tables ([census.md#storage](census.md#storage)), with the same writer module. maintain works inside ClickHouse with SQL. Import is the one bulk path outside the live chain: it runs the same admission and the same `store::Writer` (only `Admitted` rows), in blocks of at most 1,000,000 rows, and waits for the governor go-ahead before each block ([flow.md#give-up-order](flow.md#give-up-order), [cli.md](cli.md)).
- **One door to the record.** The writer accepts only the type `Admitted`. Only the verify function can build an `Admitted`. BigBrotr does its own verification and uses no verification cache of a Nostr library. Why: a cache in a Nostr library passed forged events (RUSTSEC-2026-0224). The compiler enforces the rule.
- **One collect per database.** This is a stated limit. At start, collect takes the PostgreSQL advisory lock `pg_try_advisory_lock(0x6262636f6c6c6563)` on a session that it keeps open. If the lock is taken, collect exits with code 1 and the message `another collect holds this database`. Why: the dedupe map and the flow control live in the RAM of one process.
- **Only `store`, `query` and `jobs` know the engines.** collect reaches ClickHouse and PostgreSQL only through `Writer::commit(Epoch)` and the store reads ([code.md](code.md)).
- Each role is one process in one container. A panic aborts the process (`panic = "abort"`); Compose restarts it; recovery is the normal crash path ([#start-stop-crash](#start-stop-crash)).

Release: v0.1 (actor, verify, writer, chain), v0.2 (dedupe map, scheduler, governor).

Decides: C-SYS-3, C-SYS-5, C-SYS-6, C-SYS-14, R-06, R-07, R-21

<a id="relays"></a>
## Which relays collect connects to

A relay is a canonical URL with its path (URL rules v1, [census.md](census.md)). A relay gets an actor only if all these hold:

1. It matches `[collect] relays`: either a listed URL (after the canonical form), or `"discovered"`, which means every relay of the registry that passes the next rules.
2. Its network is in `[collect] networks` (`clearnet`, `tor`; `i2p` and `loki` are a later row).
3. Its registry state is `active`.
4. It is not one of these, which collect **never** connects to:

| Never connected | Why |
|---|---|
| `candidate` (a row of the candidate table, not yet a relay) | Not validated. A mention is not permission to dial. |
| `dormant` | Down for 7 days; only census checks it ([census.md](census.md)). collect checks it only when census does not run ([#backoff](#backoff)). |
| `blocked` | Only the user blocks and unblocks. Past rows stay. |
| `alias` | An address proved to be a copy of another relay on the same host. Recorded, never connected, never measured, no sightings ([census.md](census.md)). |
| `network = import` | A placeholder relay for imported data ([data.md](data.md)). |
| the instance's own archive relay URL (from v0.7) | A sighting on our own mirror would distort every replication count. |

There is no author filter and no tag filter (a reserved row; trigger: a user asks), and no list of blocked authors: only a relay can be blocked. Spam is data for an observatory.

A listed URL that the registry knows as an alias is replaced by its target relay; `config check` prints a warning with both URLs. A listed URL that is new enters the registry as `active` (collect writes the `relay` row): the list is the user's decision, and census is optional. With `"discovered"`, new relays come from the registry: at v0.3 from the imported Python corpus, the seed list and validated candidates (`relay add`); from v0.4 also from discovery in the record ([census.md#overview](census.md#overview)). `bigbrotr relay add` writes a candidate; with a list in the file it also prints the line to add ([cli.md](cli.md)).

collect reads the registry every 30 s (start value). A relay that becomes `blocked`, `dormant` or `alias` loses its sockets at the next read; its open sessions close as `interrupted` at the last confirmed instant. A relay that becomes `active` gets an actor that starts from the probe.

**More relays than live sockets.** Live may use up to 90% of `connections`. If the active relays are more than that, live rotates: the relays beyond that number, those with the fewest copies in the last 24 h first, give up their live socket for one round (30 min, start value); at the next round the relays out longest come back first. Each rotation closes the live session (`ok` for the time covered); the gap is recovered as `req`. `status` shows how many relays are out of live. `config check` warns before the start when the listed relays exceed 90% of `connections`.

Release: v0.1 (list), v0.3 (`"discovered"` from the imported registry), v0.4 (census validation, aliases), v0.7 (own URL excluded).

Decides: C-CFG-16, R-13, R-30, C-COL-12 (rotation part)

<a id="class"></a>
## Relay class and probe

The class decides how history is fetched. NIP-11 says what a relay declares, not what it serves: a relay can list NIP-77 and answer `NEG-ERR`, or serve NIP-77 without declaring it. So the class comes from a short probe on the real socket. NIP-11 is a hint that sets only the limits (maximum page `max_limit`, maximum message `max_message_length`).

The probe sends four messages:

| Step | Message | Pass |
|---|---|---|
| 1. live | `REQ {"limit":0}` | `EOSE` arrives |
| 2. NIP-77 | `NEG-OPEN` on the last hour with an empty local set | the reconciliation completes (an empty set on the last hour is the worst case: if it passes, real windows of the same size pass) |
| 3. history | `REQ {"until": now − 30 d, "limit": 1}` | one event arrives |
| 4. classify | — | step 2 passes → `nip77`; else step 3 passes → `paged`; else `live` |

The probe runs when the actor starts a relay with no class, every 7 days, and after 3 NIP-77 errors in a row. A relay whose history requests end 3 times without `EOSE` becomes `live` until the next probe ([#live](#live)). The result goes to the relay's status row: `class`, `probed_at`, `page`, `auth_required` ([data.md#postgresql](data.md#postgresql)). `bigbrotr relay probe` prints the probe; it writes the class only when collect is not using that relay at that moment.

```
$ bigbrotr relay probe wss://nos.lol
wss://nos.lol · relay 17 · clearnet
  nip-11   strfry · supported_nips 1 2 4 9 11 22 28 40 42 45 70 77
           max_limit 500 · max_message_length 131,072 · auth_required false
  live     REQ {"limit":0} → EOSE in 212 ms                         ✓
  nip-77   NEG-OPEN last 1 h, empty set → 3 rounds, 3,912 ids in 1.4 s ✓
  history  REQ until now−30d limit 1 → 1 event (2026-11-08 14:21:07)  ✓
  class    nip77 (was nip77) · access anon · page 500 · next probe 2026-12-16
```

Names: the method values in the data are `live`, `req`, `neg` (like the `NEG-*` messages); the relay classes in the CLI are `nip77`, `paged`, `live`. A class is a property of a relay; a method is a proof about data.

Release: v0.2.

Decides: C-COL-1, C-COL-17

<a id="dial-guard"></a>
## Connection and the dial guard

Every byte from a relay is hostile. A relay URL never reaches a private, loopback or reserved address. collect dials through the one function `net::dial`; its full rules, the address table and the shared test vectors are in [census.md](census.md#dial-guard). This section adds what is specific to a relay socket.

Procedure for one connection (clearnet):

1. Resolve the host once (A and AAAA) with `hickory-resolver` and the host's resolver configuration ([census.md#dial-guard](census.md#dial-guard)). An IP literal in the URL counts as the answer.
2. Check every answer against the address table of [census.md](census.md#dial-guard) (mapped and NAT64 forms by their embedded IPv4).
3. If any answer is in a blocked range, the connection is refused with reason `blocked-address`; the relay goes into backoff. Why all answers: a name that returns one public and one private address is a rebinding attempt.
4. Connect to a checked address. TLS SNI and the HTTP `Host` header keep the host name. The connection never resolves the name again.
5. The WebSocket upgrade must return `101`. collect does not follow redirects on a relay socket: a `3xx` is a failure with reason `http 3xx`. Why: the URL is the relay's identity. (census follows NIP-11 redirects with the same guard on each target, [census.md](census.md).)
6. `wss` needs a valid certificate chain for the host name, checked against the `webpki-roots` trust roots compiled into the binary, never the system store. Why compiled in: the static musl binary has no dependable system store, and the same roots give the same result on every host. A certificate error is a connection failure with reason `tls: <cause>`. Why: an attacker in the middle could omit events and make a false absence. census records certificate facts separately ([census.md](census.md)).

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
| `ws://<56-char v3>.onion` | — | the name goes to the SOCKS5 proxy unresolved; no public DNS query (v0.4; at v0.1 collect connects to clearnet only and refuses an overlay URL before any dial) |

Overlay names never touch public DNS: the full name goes to the SOCKS5 proxy (`socks5h`). The proxy address is infrastructure from the environment, not a relay URL, so the guard does not apply to it.

The release binary has no switch to allow blocked ranges. Tests that talk to the replay server on loopback or on a Compose network, the load test included, use a build with the Cargo feature `test-dial`. That build differs from a release build only in the allow list of the guard: loopback and the Compose test network are allowed, every other rule stays. The release build job of hosted CI checks the release binary without the feature: it adds `127.0.0.1 loopback.bigbrotr.test` to `/etc/hosts`, gives the binary `wss://loopback.bigbrotr.test`, and expects the refusal `blocked-address` from the guard at dial time (the resolver of the guard reads `/etc/hosts`). A literal loopback URL such as `wss://127.0.0.1` would prove nothing about the guard: URL rule R10 refuses it before any dial ([census.md#url-rules](census.md#url-rules)).

Connection limits: open timeout 10 s on clearnet, 30 s on Tor. WebSocket limits (message 512 KiB, 2 MiB inside a NIP-77 session, send buffer 1 MiB, `SO_RCVBUF` 128 KiB) are in [flow.md#path](flow.md#path). `permessage-deflate` is not used (the WebSocket crate does not implement it); it is a reserved row with the trigger "history stuck at `bandwidth` for 7 days".

Release: v0.1.

Decides: R-51, R-50 (input limits on the relay socket)

<a id="backoff"></a>
## Socket states, backoff and dormant

Two levels, never mixed:

- The **registry state** (`relay.state` in PostgreSQL: `active`, `dormant`, `blocked`; `alias` from v0.3, from the alias map of the corpus import) says which relays collect connects to. census writes it, and collect when census does not run ([census.md#life-cycle](census.md#life-cycle)). The **health** (`up`, `flaky`, `down`, `unknown`) is the judgment of census on its last rounds, not the state of a socket.
- The **socket state** (`probe`, `connected`, `backoff`) lives in the actor's RAM only. After a restart every active relay starts again from `probe`.

A closed socket is the normal life of thousands of relays. The actor waits and tries again:

| Close reason | First wait (start value) | Next waits (start values) |
|---|---|---|
| socket closed, TLS error, DNS error, timeout, other `CLOSED` | 2 s | doubles up to 15 min, ±20% random spread |
| `CLOSED` with `rate-limited:` | 60 s | doubles up to 15 min, ±20% |
| violation (the 1% rule, [#verification](#verification)) | 15 min | doubles up to 15 min (stays at 15 min), ±20% |
| `tor: proxy not reachable` | 2 s | as the first row |

The spread keeps 1,000 relays that fail together (one provider, one network) from returning at the same instant. A successful session resets the wait to 2 s. A violation never changes the registry state; only the user blocks.

**Dormant when census does not run.** census owns the life cycle (candidate → active after a successful probe; flaky after 1 failed round; down after 3; dormant after 7 days down; back to active when it answers). When census does not run (v0.1 to v0.3, or a user who leaves it off), collect applies the same rule, from the same code (`core::relay_state`): an active relay with no successful session for 7 days becomes `dormant`. collect then tries a dormant relay once a day for 30 days, then once a week, and moves it back to `active` after one successful session. A relay is never deleted. One rule, two possible executors, never two thresholds.

```
$ bigbrotr relay list --health down --sort since
URL                       STATE   HEALTH  DOWN FOR  SOCKET   ATTEMPTS  NEXT  LAST ERROR
wss://relay.example.net   active  down    6 d 23 h  backoff  676       11 m  tls: certificate expired
wss://nostr.example.com   active  down    2 h 05 m  backoff  17        14 m  dns: NXDOMAIN
wss://r.example.io        active  down    0 h 21 m  backoff  9         4 m   http 502 on upgrade
wss://paid.example.org    active  down    0 h 16 m  backoff  8         60 s  CLOSED rate-limited: slow down
… 64 more · active 1,812 (up 1,702 · flaky 42 · down 68) · dormant 412 · blocked 3
```

STATE and HEALTH come from the registry; SOCKET, ATTEMPTS, NEXT and LAST ERROR come from the per-relay status row that collect writes ([flow.md#status](flow.md#status)).

Release: v0.1 (backoff), v0.3 (dormant by collect), v0.4 (census owns the life cycle).

Decides: C-COL-2, R-24, R-35, C-CEN-10 (executor rule)

Open: the backoff numbers and the 7-day threshold are start values; they are tuned after the 7-day run on all relays (v0.3).

<a id="live"></a>
## Live subscriptions

Live is one subscription per relay with `{"limit":0}`: nothing stored, only what arrives from now. It gives two things no other method gives: the arrival time of each copy in milliseconds, and old events that someone publishes late. A live session covers **arrival time** from the reception of its `EOSE` to its close. Live never moves history coverage, which is on the other axis (`created_at`).

**The filter.** With a `default` level other than `skip`, live asks for all kinds: NIP-01 has no negation. With `default = "skip"`, live lists the kept kinds when they are at most 64 kinds in total; otherwise it asks for all kinds and drops the rest at admission. The filter is written in `sessions.filter`, with the skipped kinds, so the absence of a kind that was not asked for stays unknown.

| Case | What collect does | Session status |
|---|---|---|
| `EOSE` arrives | The live session starts at the reception time of `EOSE`. | `open` |
| Events arrive before `EOSE` (the relay ignores `limit:0`) | They are `req` copies of a separate session. The subscription is replaced with one that has `since` = now, written in the session filter. The relay gets `req` visits of the last 48 h ([#scheduler](#scheduler)). | separate `req` |
| No `EOSE` within 30 s, but events arrive | The live session starts at the first event received, written in the filter. | `open` |
| `CLOSED` with `auth-required:` or `restricted:` | End of session. With AUTH on, NIP-42 and a new session with `access = auth` ([#auth](#auth)). | `refused_auth` |
| `CLOSED` with `rate-limited:` | End of session; wait 60 s; recovery; new session. | `rate_limited` |
| Other `CLOSED`, socket closed, TLS error, two missed pongs | End of session, backoff. | `interrupted` |
| More than 500 events/s beyond a burst of 5,000 | collect stops reading only that socket until the bucket refills; TCP slows the relay. Nothing is dropped. | stays open |
| More than 1% invalid ids or signatures | Close, backoff from 15 min. | `violation` |
| 24 h since the session opened | Close the subscription and open a new one on the same socket; the switch is covered by a `req` visit from the old end − 120 s. | `ok`, then a new `open` |
| Clean stop of collect | Each session closes at the last confirmed instant W. | `ok` |
| Crash | At restart, open sessions close at W, or at the relay's `pinned` time if it is earlier. | `interrupted` |

**Keepalive.** Every live socket sends a WebSocket ping every 60 s. Two missed pongs close the socket; the session ends `interrupted` and the normal recovery runs. Why: a half-open socket without a ping looks like coverage that does not exist. The 24 h renewal catches a relay that keeps the socket but drops the subscription.

**Recovery after a gap.** When a live socket comes back, the actor asks `req` for the gap: `since` = W − 120 s (or its `pinned` time if earlier), `until` = the new `EOSE`. The 120 s margin covers the usual clock error of relays and authors; the dedupe map recognises the repeated copies. A relay that already sent events out of order also gets `req` visits of the last 48 h. Events of the gap get method `req` and lose only their arrival seconds.

**Live rate per relay.** A token bucket per relay: 500 events/s, burst 5,000. The unit is events because events cost CPU (one id and, if new, one signature each); the 512 KiB message limit already bounds bytes. 500/s is about 4 times all new events of the network at the planning rate (116/s, estimate). An internal constant, 100 to 2,000, not a configuration key.

Release: v0.1 (live, keepalive, recovery), v0.2 (token bucket, renewal).

Decides: C-COL-3, C-COL-4, C-COL-9 (live part), C-FLO-11, R-23

Open: the recovery margin (120 s) is checked in v0.2 by counting copies that arrive between W − 10 min and W − 120 s.

<a id="req-walk"></a>
## History by paged REQ

A relay without NIP-77 is read by pages. NIP-01 sorts newest first, with `since` and `until` both included, and a maximum page that the relay decides (500 on strfry, 5,000 by default on nostr-rs-relay, from their code).

Walk rules:

1. The walk starts at the top of the window (`t_to`) and moves back.
2. Page n sets `until` to the oldest `created_at` of page n − 1, **included**. The boundary second is asked twice; ids already seen are dropped, so no event of that second is lost. A page shorter than the page size whose events are all already seen and all at the `until` second means that second is complete: the next page sets `until` to that second − 1.
3. Only `EOSE` ends a page. Only an **empty page** ends the walk, or an `until` below `since`. A short page with new ids is not the end: some relays cut below their limit.
4. Page size = min(500, NIP-11 `max_limit`).
5. A window is split into **bands**: independent walks on disjoint pieces of the window. 2 bands per relay, up to 8 when the history credit is above half of its cap (start value) and the relay has not answered `rate-limited:` in this window. Each band is a subscription on one of the 2 history sockets.
6. A request goes out only if the actor holds the permit for its expected answer ([flow.md#permits](flow.md#permits)). Without a permit the request does not go out, so the silence rule below never fires because of our own brake.
7. **Silence.** 30 s without bytes inside a request (90 s on Tor) closes it as `interrupted`, with a gap at the point reached. After 3 sessions in a row that end this way, the relay becomes class `live` until the next probe. Silence is never treated as `EOSE`.
8. **Out of filter.** An event outside the window or outside the asked kinds is counted and dropped: no row, no boundary moves. Above 1% of a page, the session ends as `violation`.
9. An event with `created_at` = 2^64 − 1 is read only by `REQ` (it cannot enter a NIP-77 set).
10. NIP-67 `EOSE` hints are not read (a reserved row; a session status for them is a new enum value and needs no table rewrite).

**The saturated second.** If a relay holds more events in one second than its page, `until` cannot split that second. A full page whose events all have the same `created_at` becomes a saturated gap; the same second is then asked once per kind present. If one kind still fills a page, the gap stays, with the second and the kind written in the session `filter` (key `saturated`). Then the walk goes on with `until` = that second − 1, so it never loops on one second.

```mermaid
stateDiagram-v2
    [*] --> Request: permit held
    Request --> Page: EOSE
    Request --> Interrupted: 30 s silence / socket closed
    Request --> RateLimited: CLOSED rate-limited
    Request --> RefusedAuth: CLOSED auth-required / restricted
    Page --> Done: empty page
    Page --> Saturated: full page, one second
    Page --> Violation: out of filter > 1% or invalid > 1%
    Page --> Request: until = oldest created_at (included)
    Saturated --> Request: same second, one kind at a time; then until = second − 1
    Request --> Budget: credit removed / monthly cap
    Done --> [*]: status ok
    Interrupted --> [*]
    RateLimited --> [*]
    RefusedAuth --> [*]
    Violation --> [*]
    Budget --> [*]
```

Every exit other than `ok` is a session row that says where coverage stops; the next visit starts there ([#sessions](#sessions)).

Messages on the wire (window of November 2026, one band, page 500):

```
→ ["REQ","h7",{"since":1793491200,"until":1796083199,"limit":500}]
← ["EVENT","h7",{"id":"9f2c…","created_at":1796083187,"kind":1,…}]
   … 499 events, the oldest with created_at 1796071422
← ["EOSE","h7"]
→ ["REQ","h7",{"since":1793491200,"until":1796071422,"limit":500}]   // same id: replaces the subscription
← ["EVENT","h7",{"id":"3ab0…","created_at":1796071422,…}]           // already seen: dropped
   …
→ ["REQ","h7",{"since":1793491200,"until":1793502011,"limit":500}]
← ["EVENT","h7",{"id":"c41d…","created_at":1793502011,…}]           // only seen ids of that second
← ["EOSE","h7"]                                                      // short page: second complete
→ ["REQ","h7",{"since":1793491200,"until":1793502010,"limit":500}]
← ["EOSE","h7"]                                                      // empty page: session ok
→ ["CLOSE","h7"]
```

Tests that fix these rules: `walk::boundary_second_not_lost`, `walk::saturated_second`, `walk::no_infinite_loop`, `walk::short_page_is_not_end`, `walk::out_of_filter_counted`.

Release: v0.2.

Decides: C-COL-5, C-COL-6, C-COL-9 (history part), R-26 (out-of-filter part)

Open: page size and band count are checked in v0.2 on real relays (pages per second, `rate-limited:` answers).

<a id="nip77"></a>
## History by NIP-77

NIP-77 (negentropy) compares two sets of ids in a few rounds without sending them whole. The **local set is per relay**: the ids we already saw on that relay in that window, minus the ids whose latest transition on that relay is `gone`. Why per relay: against the whole archive the difference would be "everything this relay does not have", and the gain would disappear.

The result has two lists:

- **need**: ids the relay has and we did not see there. An id whose body we have becomes a `neg` sighting. An id without a body becomes a `wanted` row.
- **have**: ids we saw there that the relay no longer has. They become `gone` transitions ([#audit](#audit)).

**Windows.** The unit is a month of `created_at`, the same as the partition and the scheduler window. Before `NEG-OPEN`, a `COUNT` (NIP-45) sizes the window; above 1,000,000 events it is cut into pieces of at most 1,000,000 by `COUNT`. On `NEG-ERR blocked`, the actor uses the maximum in the 4th element when present; otherwise it halves the window, down to 1 h. A window still refused at 1 h ends `refused_size`, and that window goes to paged `REQ`. A refusal for age ends `refused_age`; no smaller retry, no new attempt further back. A relay without `COUNT` starts with whole months and halves on `NEG-ERR`. strfry limits (from its code): `maxSyncEvents` = 1,000,000 per `NEG-OPEN`, frames of 500,000 bytes (15,625 ids), `COUNT` up to 1,000,000.

**Local sets come from one scan per window.** The scheduler loads a window once: one read of `sightings` over the `created_at` range fills the dedupe map and the per-relay local sets of all relays that will reconcile that window ([#dedupe-map](#dedupe-map)). The local set of a running NEG session (about 40 B per id: `created_at` and id) holds history permits for the session's life.

**Announced is not served.** A `neg` sighting means "the relay announced E", not "the relay served E". In each NEG session, collect draws 20 random ids from the need list among those whose body is known (all of them if fewer than 20), by reservoir sampling during the reconciliation. After the last `NEG-MSG` it asks the same relay for them with one `REQ {"ids":[…]}`; an id not returned is asked again up to 3 attempts. Every returned body passes the full verification ([#verification](#verification)). If any sampled id is still not served, the session ends `violation`: its `neg` sightings and `gone` transitions are dropped, and its `wanted` rows are deleted. The `neg` sightings and transitions of a session are handed to the writer only after the sample passes; until then they hold history permits (about 48 B per id, estimate). With 20 samples, a relay that fakes 15% of its announced ids is caught with probability 96% (arithmetic).

**Wanted rows and the body fetch.** Rule: no sighting before its body; each sighting points to a verified event. An id without a body becomes a row `wanted(id, relay, at, attempts)` in PostgreSQL: the pending sighting, on disk, so a crash does not lose the announcement. At most 1,000,000 wanted rows per relay; a relay at the cap gets no NIP-77 credit until its rows go down. The fetcher asks bodies by id, up to 500 ids per filter:

1. First the relay that announced it in the current session.
2. After a failure, the holder with the fewest bytes served in the last 24 h.

When a body arrives, in the same epoch: the relay that served it gets a `req` sighting, every other relay that announced it gets a `neg` sighting, and its wanted rows are deleted in the epoch transaction. After 3 failed attempts an id leaves `wanted` and counts in the session's `missing`; the session keeps the first 100 unserved ids so research can retry them. The actor keeps the open wanted ids of each NEG session in RAM; the session writes its final row when the last of them is fetched or has failed 3 times. A NEG session ends `ok` only with `missing` = 0; otherwise `interrupted`. After a crash the open NEG sessions close `interrupted` ([#start-stop-crash](#start-stop-crash)); their wanted rows stay and are still fetched. A relay that does not serve more than 1% of the ids it announced ends `violation`.

A NIP-77 session is all or nothing for coverage: it covers its window only when it ends `ok` ([#sessions](#sessions)).

```
$ bigbrotr relay sync wss://nos.lol --window 2026-11 --dry-run
wss://nos.lol · nip77 · window created_at 2026-11-01 → 2026-12-01 (1793491200 → 1796083199)
  local set   1,904,117 ids seen on this relay (sightings scan 3.1 s, gone excluded)
  count       COUNT → 2,288,402 · over 1,000,000: split into 3 windows by COUNT
  window 1/3  11-01 → 11-11  762,980 remote · 641,002 local · 7 rounds · 2.8 s
              need 121,978 · 118,344 bodies known (neg sightings) · 3,634 wanted · have 24 (gone)
  window 2/3  11-11 → 11-21  771,544 remote · 650,311 local · 7 rounds · 2.9 s
              need 121,233 · 119,870 known · 1,363 wanted · have 9
  window 3/3  11-21 → 12-01  753,878 remote · 612,804 local · 6 rounds · 2.6 s
              need 141,074 · 139,201 known · 1,873 wanted · have 31
  sample      20 announced ids per window would be fetched and verified
  total       384,285 sightings to add · 6,870 bodies to fetch (14 REQ by ids) · 64 gone
  wire        26.4 MB ids · about 17 MB bodies · REQ walk of the same month: about 5.7 GB
dry run: nothing written. Without --dry-run the role collect does this in its own schedule.
```

**With `provenance = "off"`** no sightings exist, so the per-relay set does not exist. The local set is then every event id of the window (read from `events`); the need list is the bodies to fetch; the have list is ignored; no `neg` sightings, no transitions, no sample. The traffic of each round grows with the difference between the relay and the whole archive; `config check` prints a warning with an estimate.

Release: v0.2 (NIP-77 history, wanted, body fetch, the 20-id sample), v0.4 (NIP-77 on every relay that serves it, audit).

Decides: C-COL-7, C-COL-8, R-22

Open: window cutting and ids per second are measured in v0.2 on 3 strfry relays (exit: at most 70 B per id on the wire).

<a id="verification"></a>
## Verification chain

Every message from a relay passes these steps, in this order. A message that fails leaves **no row**: only a counter per relay and reason.

| # | Check | Reject reason (counter) |
|---|---|---|
| 1 | Message size ≤ the event size limit (`max_event_size`, 512 KiB (start value), equal to the WebSocket message limit; [config.md](config.md#event-size)) | `too_large` |
| 2 | Valid UTF-8 and valid JSON | `bad_json` |
| 3 | No key appears twice in the event object | `duplicate_key` |
| 4 | All seven fields present: `id`, `pubkey`, `created_at`, `kind`, `tags`, `content`, `sig` | `missing_field` |
| 5 | Field forms: `id`, `pubkey` lower-case hex of 64 characters, `sig` lower-case hex of 128; `kind` an integer 0 to 65535; `created_at` a non-negative integer that fits UInt64; `tags` a list of lists of strings; `content` a string | `bad_field` |
| 6 | The id is computed again from the received bytes, **always, also for copies**: SHA-256 of `[0, pubkey, created_at, kind, tags, content]` (NIP-01 serialization) equals `id` | `bad_id` |
| 7 | New id (not in the dedupe map): full Schnorr check of `sig` | `bad_sig` |
| 8 | Known id: the 8-byte fingerprint of `sig` equals the fingerprint of the signature that was verified; a different fingerprint gets a full Schnorr check | `bad_sig` |

Not errors, counted and dropped (no row): an event of a kind at level `skip` (`skipped`, counted **before** any check, so the count carries the label "unverified"); an event that does not match the request (`out_of_filter`, [#req-walk](#req-walk)).

Accepted with a note: an event with an extra unknown key; the key is dropped and counted (`extra_key`). The id and signature cover six fields only, so an extra key changes nothing; a repeated key is read differently by different parsers, so it is rejected. A valid event with an absurd date is accepted; it goes to an overflow partition ([data.md](data.md)).

**The fingerprint** is the first 8 bytes of SHA-256 over the 64 signature bytes. It is set when a signature passes the full check and kept in the dedupe map entry. Why: the id does not cover `sig`, so without this a relay could serve a copy with a broken signature and still get a sighting. The fingerprint checks every copy at almost no cost (one SHA-256 of 64 bytes). Why not a full Schnorr check on every copy: at the saturation target of 135,000 copies/s it costs 7.8 to 12 cores, while new bodies at 3,858/s cost 0.35 core (estimate, 58 to 89 µs per check). An id loaded into the map from the record has no fingerprint yet: its first copy gets a full check, which then sets the fingerprint.

**The 1% rule.** Per session, when invalid ids and signatures (`bad_id` + `bad_sig`) are more than 1% of the copies received and at least 10, the actor closes the session as `violation` and waits 15 min ([#backoff](#backoff)). The registry state does not change.

**Where counters go.** Each session row carries its counts by reason. The per-relay totals of the day are in the per-relay status row ([flow.md#status](flow.md#status)). The metric `bb_bigbrotr_admitted_total{result}` (result: `new`, `known`, `skipped`, `out_of_filter`, `extra_key`, or a reject reason) has no relay label.

**The `Admitted` type.** Only `core::verify::admit` returns an `Admitted`: the event, its relay, method and receive time, the signature fingerprint and the level, all in private fields ([code.md#admitted](code.md#admitted)). It applies the level of the kind after the checks: verification always happens on the full event, before content is removed ([#levels](#levels)).

At v0.1 every copy gets a full Schnorr check (20 relays, low rate). The fingerprint arrives with the dedupe map at v0.2.

Release: v0.1 (steps 1 to 7, full check of every copy), v0.2 (step 8).

Decides: R-20, R-21, R-24, R-26, C-COL-15, C-CFG-21

<a id="dedupe-map"></a>
## Dedupe map

With many copies per event (23.08 per event by URL and 9.69 after the alias merge, measured on the corpus), most copies that arrive are ids already known. The map in RAM answers "do I know this id?" in nanoseconds. Only doubtful cases read ClickHouse.

**What an entry holds:** id (32 B), `created_at` (8 B), signature fingerprint (8 B), the epoch that carries it, and a flag `skipped`. About 64 B per entry with the hash table (estimate).

**Fill rules:**

| Rule | Why | Size at 10 M events/day | Size at 1 M events/day |
|---|---|---|---|
| ids of the last 48 h of arrival | live and the recovery after a reconnection | 2 × 10 M × 64 B = 1.28 GB (estimate) | 128 MB (estimate) |
| ids of the windows the scheduler has open, plus per-relay local sets (4 B per sighting) | history works only there | what is left of the collector share ([flow.md#permits](flow.md#permits)) | same |
| strays resolved in the last hour | do not read the same doubtful id again | small | small |
| ids of a kind at `skip`, for 48 h, flagged `skipped` | NIP-77 does not fetch them again within 48 h | small | small |

**When an id enters.** An id enters the map when its event has passed the signature check and is in an epoch, even an epoch not yet confirmed. The entry carries that epoch. If the epoch fails, its ids leave the map. Both halves matter:

- After the signature: a first copy with a false signature does not enter, so it cannot hide the real event that arrives later.
- In an open epoch: the second copy arrives some milliseconds later from another relay and becomes only a sighting. If ids entered only at confirmation, every copy in the 2 s of an epoch plus its chain would miss the map, the fallback read would not find rows not yet written, and the same body would be verified and written again.

**Window load.** One read of `sightings` for the window's `created_at` range (`SELECT DISTINCT created_at, id` plus the relay for local sets, in RowBinary). Measured on the development disk: 22.0 M rows in 0.18 s (123 M rows/s). A 10 M-event day at 9.69 sightings per event (after the alias merge) is 97 M rows: about 0.8 s (estimate from the measured rate; 1.9 s at 23.08 copies per URL). A window that does not fit in the memory left is split by the scheduler into smaller windows.

**Fallback read.** A copy whose id is not in the map, with the body in hand, goes to one batched read on the `sightings` key: `SELECT created_at, id FROM sightings WHERE (created_at, id) IN <external table> GROUP BY created_at, id`. The batch is sent as an external table, never as a literal list (the literal list costs 0.4 to 2 s of parsing, measured). The queue holds 50,000 ids. Measured for 50,000 pairs: 0.21 s cold and 0.15 s warm on a merged table; 2.5 s cold and 1.0 s warm with 34,477 unmerged parts. A found id is a known copy: it gets a full signature check (the map had no fingerprint for it) and enters the map for 1 h. A not-found id is a new body.

When the queue is full, history waits. A live copy never waits: it is treated as new, verified and written; the engine merges the repeat. This is the only source of repeated bodies.

With `provenance = "off"` there are no sightings: window loads and the fallback read use `events` by `created_at` range and `id_index` by id.

**Sizing.** The fixed part (48 h map, socket reserve, working memory) must fit the collector share before the start, or `config check` refuses with "fewer sockets" or "more memory" ([flow.md#permits](flow.md#permits)). The open windows use what is left; the scheduler sizes windows to fit. There is no cap with eviction and no Bloom filter: an eviction would turn known copies into repeated reads and bodies that nobody sees.

Targets: at least 99% of copies resolved in RAM; repeated bodies below 0.1% (alert above 1%, [flow.md#alerts](flow.md#alerts)).

Release: v0.2.

Decides: C-COL-16, C-CFG-9 (the 48 h `skipped` flag)

Open: the 99% target and the window sizes are checked in the 72 h run of v0.2.

<a id="scheduler"></a>
## Scheduler

With thousands of relays the problem is not talking to one; it is deciding who talks when. Four rules:

1. **Live first.** Every collected relay keeps its live socket. History and audit use at most 2 sockets per relay and always at least 10% of `connections`.
2. **By windows.** History works by windows of `created_at`. At most 4 months are hot at once: the current month, the previous month, and at most 2 months of history. A window closes 10 min after its last active relay; a late relay waits for the next visit. Why: each hot month adds parts to every epoch ([flow.md#epoch](flow.md#epoch)), and the dedupe map loads one window with one scan.
3. **To the poorest.** History credit goes first to the relay with the fewest bytes served in the last 24 h, not to the fastest: small relays do not wait for large ones. Audit requests get credit before backlog.
4. **By address.** Per resolved address: at most 4 connection opens per second, live sockets without a cap, history and audit at most 16 sockets.

**Order of the work.**

1. Local import, if the user runs one ([cli.md](cli.md)). It writes without the network and waits for the governor go-ahead.
2. Live on all relays. From here the archive is seconds behind, not days.
3. NIP-77 history on the relays of class `nip77`: ids first, each body once.
4. Paged `REQ` history on the relays of class `paged`.
5. Audit and revisits, forever.

History walks from the most recent month back to `since`. Recent months are the densest and the most used; the `REQ` walk moves back by nature.

**Revisits and audit.**

| Relay class | Recent window | Older months |
|---|---|---|
| `nip77` | NIP-77 on the last 48 h, every hour | NIP-77 in rotation by age band: months younger than 30 days once a day, older months once a week; a full round in less than 7 days (target) |
| `paged` | one `REQ` walk of the last 48 h, once a day | none: no deep re-verification on paged relays; older coverage comes from the history session only |
| `live` | nothing beyond live | none |

A relay that showed events out of order on live also gets the daily 48 h `REQ` visit, whatever its class.

**Changes of `since`.** Further back: the scheduler opens the new windows; a window already covered by an `ok` session is not asked again. Further forward: history stops asking for the older months; no row is deleted. Events older than `since` that arrive on their own (live, revisits) are kept: `since` limits only what history asks for.

**Budget.** When the governor removes the credit, or the monthly transfer quota runs out ([flow.md#governor](flow.md#governor)), open history sessions close as `budget` at the point reached and restart when credit comes back.

Release: v0.2 (rules 1 to 4, history order), v0.4 (audit cycle, revisits by class, fair scheduler at full scale).

Decides: C-COL-11, C-COL-12, C-CFG-11

Open: the 7-day audit round is measured in the 7-day run of v0.4.

<a id="sessions"></a>
## Sessions and coverage

A session says: this relay, with this method, with this access, for this window, gave this result. It is the only proof of coverage; a gap is also a row. "We do not have it" and "we did not ask" are different answers: **unknown is not zero**.

Session ids come from the PostgreSQL sequence `session_id`, taken in blocks of 1,000 per process and never reused, also after a restore. A session writes one row at open (`status = open`, `ended = started`) and a final row at close; the table keeps the latest by `ended` ([data.md](data.md) has the DDL).

What collect writes in each session row:

| Field | Content |
|---|---|
| `relay`, `access` (`anon`, `auth`), `method` (`live`, `req`, `neg`) | who and how |
| `filter` | the filter as JSON, with the skipped kinds and, for live, how the start was set (`EOSE`, first event, `since`) |
| `t_from`, `t_to` | `req`, `neg`: the `created_at` window actually covered, `[t_from, t_to)` |
| `started`, `ended` | live: the arrival window covered, `[started, ended)`; all methods: when the session ran |
| `found`, `missing` | copies or ids found; ids announced and never served |
| `bytes`, `messages`, `pages` | the cost of the session |
| `rejected` | counts by reject reason ([#verification](#verification)) |
| `unserved` | up to 100 ids announced and never served |
| `status` | one of the ten values below |

| Status | When | Covers the window? | Next |
|---|---|---|---|
| `open` | row written at open | not yet | the final row replaces it |
| `ok` | walk ended by an empty page; NIP-77 complete with `missing` = 0; live closed cleanly | yes | done; revisits and audit visit it again |
| `interrupted` | socket closed, 30 s silence, two missed pongs, crash, `missing` > 0 | `req`: the stretch walked; `neg`: nothing | the next visit starts there |
| `saturated` | a second with more events than the page, even split by kind | all but that second | the second stays a named gap |
| `refused_auth` | `CLOSED auth-required:` or `restricted:` | no | NIP-42 if AUTH is on |
| `refused_size` | NIP-77 refused even at a 1 h window | no | paged `REQ` on that window |
| `refused_age` | the relay refuses dates past an age | no | no attempt further back |
| `rate_limited` | `CLOSED rate-limited:` | `req`: the stretch walked; `neg`: nothing | wait, then the rest |
| `violation` | invalid ids or signatures > 1%; announced and not served > 1%; a sampled id not served; out of filter > 1% of a page | no | backoff from 15 min; its wanted rows are deleted |
| `budget` | the governor removed the credit, or the monthly cap | `req`: the stretch walked; `neg`: nothing | restarts with credit |

**Partial coverage, one rule.** A `REQ` walk goes back from `t_to`. When it stops as `interrupted`, `rate_limited` or `budget`, the final row sets `t_from` to the oldest `created_at` covered by a complete page. So `[t_from, t_to)` is exactly the stretch walked. A NIP-77 session is all or nothing: if it stops before the end or ends with `missing` > 0, the row sets `t_from = t_to` and covers nothing; the asked window stays readable in `filter`. A session that covers nothing (`refused_auth`, `refused_size`, `refused_age`, `violation`) also writes `t_from = t_to`. So the written window `[t_from, t_to)` of a closed session is always exactly what it covers (minus the named second of `saturated`). The two axes never mix: one hour of live covers no second of `created_at`, and the reverse.

**Presence: four answers.** Is event E on relay R at time T? The full rule is in [data.md#presence](data.md#presence).

| Answer | When |
|---|---|
| `served` | a `live`, `req` or `import` sighting (E, R) with first seen ≤ T, and no later `gone` transition |
| `announced` | only `neg` sightings (E, R) with first seen ≤ T, and no later `gone` transition |
| `absent` | a `gone` transition from an `ok` session with the same access; or a closed history session with the same access, ended ≤ T, whose written window covers `created_at(E)`, without E, that did not skip `kind(E)` (statuses `ok`, `saturated` outside its second, or the stretch walked of `interrupted`, `rate_limited`, `budget`) |
| `unknown` | every other case |

An absence count always says for which access it holds. Absence is never claimed for an encrypted kind in an anonymous session. With `provenance = "off"`, presence answers "not recorded". Imported data writes no sessions, so its absence stays unknown.

```sql
-- seconds of created_at covered by method and status, one relay (reader user)
SELECT method, status, count() AS sessions, sum(t_to - t_from) AS seconds
FROM sessions FINAL
WHERE relay = (SELECT id FROM relays WHERE url = 'wss://nos.lol') AND method IN ('req', 'neg')
GROUP BY method, status ORDER BY method, status;
```

```
┌─method─┬─status───────┬─sessions─┬────seconds─┐
│ req    │ ok           │       14 │    1209600 │
│ req    │ interrupted  │        3 │      21877 │
│ req    │ saturated    │        1 │    2592000 │
│ neg    │ ok           │      211 │  172368000 │
│ neg    │ refused_size │        1 │          0 │
└────────┴──────────────┴──────────┴────────────┘
```

Seconds add up per session: two sessions on one window count twice. The union of intervals is the `coverage` view ([data.md](data.md)).

Release: v0.1 (live sessions), v0.2 (history sessions, all statuses; the columns freeze with the schema).

Decides: C-COL-10, R-17 (sessions answer "is it still there")

<a id="audit"></a>
## Audit and transitions

The NIP-77 audit compares the relay's set with ours again, on the schedule of [#scheduler](#scheduler). Each id in the **have** list (we saw it there, the relay no longer has it) becomes a `gone` transition: `(created_at, id, relay, at, state = gone, session)`. The local set of a relay excludes its `gone` ids, so the next audit sees a return as a need and writes `back`.

Rules:

- Transitions come only from NIP-77 sessions that end `ok`, with the same access as the sightings they refer to. A partial or refused session writes none: a relay limit must not look like a deletion.
- Transitions are handed to the writer with the session's `neg` sightings, after the 20-id sample passes ([#nip77](#nip77)).
- A sighting keeps one time (first seen) and its method; it is never updated. "Is it still there?" is answered by sessions and transitions, never by a last-seen time.
- Paged relays get no transitions: no deep re-verification.
- With `provenance = "off"`: no transitions.
- Asking a paged relay "do you still serve these ids?" (an availability job by id) is a later row with a trigger ([../../ROADMAP.md](../../ROADMAP.md)).

Exit tests of v0.4: a full audit round over all NIP-77 relays ends in less than 7 days; over one month, less than 1% of the ids of an external reference list (the v0l JSONL dumps of that month) is missing from the record (start value); the transitions per sighting are measured and written.

Release: v0.4.

Decides: R-17

<a id="limits"></a>
## Per-relay and per-address limits

Permits protect the machine ([flow.md#permits](flow.md#permits)). These limits protect relays from each other: when one is exceeded, only that relay slows down or stops.

| Limit | Value (start value) | When exceeded |
|---|---|---|
| Sockets per relay | 1 live + 2 history | history requests wait for a free socket |
| Live rate | 500 events/s, burst 5,000 | that socket is not read until tokens return; TCP slows the relay; nothing dropped |
| Message | 512 KiB; 2 MiB inside a NIP-77 session | request closed, named gap |
| Silence inside a request | 30 s without bytes (90 s on Tor) | request closed `interrupted`, named gap |
| Keepalive | ping every 60 s; 2 missed pongs | socket closed, session `interrupted` |
| Invalid ids or signatures | > 1% of copies and ≥ 10, per session | close, `violation`, backoff 15 min |
| Out of filter | > 1% of a page | `violation` |
| Cold rows in RAM | 32 MB per relay | that relay is not read; its live cursor stays pinned ([flow.md#epoch](flow.md#epoch)) |
| Ids without body | 1,000,000 wanted rows per relay | no NIP-77 credit for that relay until they go down |
| Credit share | to the relay with the fewest bytes served in 24 h | large relays wait their turn |
| Per resolved address | 4 opens/s (from v0.1); live without a cap; history and audit ≤ 16 sockets | opens wait; extra history sockets wait |
| New bodies | no cap | alert when one relay gives more than 25% of the day's new bodies ([flow.md#alerts](flow.md#alerts)) |

These are constants in the code, not configuration keys. A constant becomes a key only when two real installations need different values.

Release: v0.2, except the limit of 4 opens per second per address: v0.1 (start step 5 of [Start, stop and crash](#start-stop-crash) uses it).

Decides: C-COL-12, C-FLO-11, C-FLO-12 (no cap part)

<a id="levels"></a>
## Storage levels and provenance, as seen by collection

Verification always runs on the full event at admission. The level of a kind decides only what stays after ([config.md](config.md), [data.md](data.md)).

| Choice | Effect on collection | Effect on NIP-77 |
|---|---|---|
| `full`, `lean`, `meta` | the same: the event is fetched whole and verified; then everything is kept, or all but the content (`lean`: tags and signature stay), or id, author, kind and time (`meta`) | works: only id and `created_at` are needed |
| `skip` | counted (unverified) and dropped; the kind goes into `sessions.filter`, so its absence stays unknown; with `default = "skip"` live and history ask only for the kept kinds (≤ 64) | the filter lists the kept kinds; with an open default, skipped ids that relays store come back at each audit: they stay in the map 48 h as `skipped`, and `config check` warns and proposes `meta` |
| a kind from `lean` or `meta` to `full` | old rows stay partial until a body fetch replaces them (version rule on `events`) | the audit sees ids already known: an explicit body fetch is needed, not a difference |
| `provenance = "off"` | no sightings, no transitions; copies after the first are counted and not written | global local set ([#nip77](#nip77)); traffic warning in `config check` |
| `provenance` back to `"all"` | sightings resume from that moment; the period without them reads "not recorded", never "zero relays" | per-relay sets rebuild from the new sightings |
| `since` further back | new windows; nothing already done is repeated | new windows |

Ephemeral kinds (20000 to 29999) are always `skip`.

Release: v0.2 (the mechanism, with the built-in rules); v0.3 (the keys `default`, `provenance` and `[collect.kinds]`, [config.md](config.md)).

Decides: R-10, R-11, R-15 (collection side)

<a id="auth"></a>
## AUTH to relays

NIP-42 AUTH is **off by default**. Without it, a relay that needs AUTH to read gives sessions with status `refused_auth`, and the relay reads "auth required" in `relay show`.

When the user turns it on (`[collect] auth = "required"`, [config.md](config.md)), collect uses a **dedicated key**, read from the file named by `BIGBROTR_AUTH_KEY_FILE` (mode 0600). It is not the NIP-66 publication key, not the write-probe key, and never the user's personal key. collect answers a challenge only after a `CLOSED` with `auth-required:` or `restricted:`; a challenge alone does not stop public reads. Then it re-sends only the refused request, as a new session with `access = auth`. Copies seen only behind AUTH never mix with anonymous ones in presence answers. collect never pays a relay.

```
← ["AUTH","b1d9e7…"]                                   // challenge after the socket opens
→ ["REQ","L1",{"limit":0}]
← ["CLOSED","L1","auth-required: this relay serves authenticated users"]
→ ["AUTH",{"kind":22242,"created_at":1796817600,"pubkey":"<auth key>",
           "tags":[["relay","wss://paid.example.org"],["challenge","b1d9e7…"]],
           "content":"","id":"…","sig":"…"}]
← ["OK","4be1…",true,""]
→ ["REQ","L1",{"limit":0}]                             // new session, access = auth
← ["EOSE","L1"]
```

AUTH is never sent over a connection that failed TLS checks (such connections do not exist: [#dial-guard](#dial-guard)).

Release: v0.4.

Decides: R-39, C-COL-13

<a id="tor"></a>
## Tor

`.onion` relays go through a SOCKS5 proxy (`BIGBROTR_TOR_PROXY=socks5h://tor:9050`; the Compose profile `tor`, [deploy.md](deploy.md)). The proxy resolves the name; the name never reaches public DNS. Open timeout 30 s; silence inside a request 90 s. Everything else is the same: class, sessions, admission.

**Proxy down.** If `networks` has `tor` and the proxy does not answer, at start or later, collect starts and runs anyway. `.onion` relays go into backoff with reason `tor: proxy not reachable`; no sessions are written, so their coverage stays unknown. The start line and `config check` say `tor: proxy not reachable, N relays waiting`. When the proxy returns, normal backoff reconnects them. Why: a dead proxy must not stop thousands of clearnet relays.

I2P and Lokinet are a later row, with their own trigger ([../../ROADMAP.md](../../ROADMAP.md)).

Release: v0.4.

Decides: C-COL-14, R-38

<a id="start-stop-crash"></a>
## Start, stop and crash

Collection is at least once and idempotent: write, wait for the acknowledgement with fsync, then move the cursors in one PostgreSQL transaction. Progress is never ahead of the data. Rows written twice have the same key and merge ([flow.md#epoch](flow.md#epoch)).

**Start.**

1. Read and check the configuration; refuse to start on any error (exit 2).
2. Take the advisory lock ([#role](#role)); check the schema versions of both engines.
3. If the last stop was unclean (a clean stop leaves no `open` session, so any `open` session row is the sign): close every `open` session at W (or at the relay's `pinned` time) as `interrupted`. From v0.2: mark the insert day for a rebuild of the locators (`id_index`, `tags`, `by_time`, `by_author`) in `marked_day` ([data.md#postgresql](data.md#postgresql)). At v0.1 there is no `marked_day` and no mark: the locator inserts have no deadline and no skip, so an acknowledged epoch always has its locator rows ([flow.md#epoch](flow.md#epoch)).
4. Load the dedupe map for the last 48 h (one scan, [#dedupe-map](#dedupe-map)).
5. Read cursors and the registry; dial relays at 4 opens per second per address.
6. Queue the live recovery from W − 120 s for every relay.

Before the first socket, collect prints its plan: engines, filters, memory split, relay classes. Then one line per status event (governor changes, windows opened and closed, grouped per-relay errors), never one line per Nostr event. Outside a terminal the same lines are JSON, one per line.

```
$ bigbrotr collect
bigbrotr 0.3.0 · collect · config ./bigbrotr.toml (3c41e0a2)
store     clickhouse 26.8 at 127.0.0.1:9000 · postgres 18 at 127.0.0.1:5432 · schema ok
collect   20 relays from the list · networks clearnet · since 2025-01-01
          kinds 0 1 3 6 7 10002 full · 9735 meta · others skip · provenance all
resources memory 8 GB → collect 1.64 GB · 100 sockets × 0.94 MiB reserve
          live pool 24 MB · history credit 0 → 192 MB · dedupe 48 h 0.13 GB · bandwidth 5 MB/s
relays    class   n   history
          nip77   7   NIP-77 ids, then bodies once
          paged   11  REQ pages back to since
          live    2   live only (no history served)
12:00:01 live 20 / 20 connected · first EOSE after 0.4 s
12:00:10 governor credit 10 MB (+5%) · parts 9 · merges 0.02 · chain 0.11
12:00:11 history nip77 wss://nos.lol 2026-12 · 1 window (88,410 ids by COUNT)
12:01:40 history nip77 wss://nos.lol 2026-12 ok · 88,410 ids · 31,277 new · 57,133 known
```

**Ready.** `/readyz` is true when the last epoch was acknowledged in the last 30 s. `bigbrotr health collect` is the Compose healthcheck ([deploy.md](deploy.md)).

**Clean stop (SIGTERM).** Within 30 s: stop reading sockets, write the last epoch, close every session at W, exit 0. After that only the live gap needs recovery at the next start.

**What a crash costs.**

| Where it stops | In ClickHouse | Repeated after | Lost | Why no wrong row |
|---|---|---|---|---|
| epoch filling or sealed | nothing of this epoch | live from W − 120 s; history from the cursor | live arrival times of those events (they return as `req`) | nothing was written |
| cold rows waiting in RAM | nothing of those rows | that relay from its `pinned` time | nothing | `pinned` is written in the epoch transaction |
| after `events`, before `sightings` | bodies without sightings | the range again: same bodies (same key), then sightings | nothing | no sighting before its body |
| after `sightings`, before `sessions` | bodies and sightings | rows arrive again and merge; the earliest first seen stays | nothing | no session row, no coverage claim |
| after `sessions`, before the PostgreSQL commit | the whole epoch | the range again; the open session closes `interrupted` at W | nothing | cursors did not move |
| after the commit | everything | nothing | nothing | — |
| power loss | only synced parts | as above | the unacknowledged page cache | fsync before the acknowledgement |

**ClickHouse down.** collect stops by itself and waits. The unacknowledged epoch holds its permits; when permits run out, actors stop reading; TCP slows the relays. When the engine returns, the chain resumes. Memory stays bounded. Lost: live arrival seconds, which return as `req`.

**PostgreSQL down.** The epoch commit fails after 5 s; the epoch is not acknowledged and is written again; rows merge by key.

**Panic.** The process aborts, Compose restarts it, the alert `RoleDown` fires, and the start path above runs.

**After a restore.** `bigbrotr reconcile` rebuilds every cursor from `sessions`, copies missing relay rows between the two engines, and moves the relay and session sequences above the maximum in ClickHouse ([cli.md](cli.md)).

Release: v0.1 (chain, crash path), v0.2 (crash drill).

Decides: C-COL-18, C-SYS-9, C-SYS-12, C-SYS-13, C-SYS-15

<a id="traffic"></a>
## Traffic and capacity

Model for the history of N events at r copies per event (estimates; bytes per copy from the ingest model: about 2,500 B for a full event, about 66 B for an id in NIP-77):

```
ids     = N × r × 66 B
REQ     = N × r × 2,500 B          (each full copy once)
mixed   = f × ids + (1 − f) × REQ   (f = share of copies on real NIP-77 relays)
bodies  = N × 2,500 B               (added for the NIP-77 part, each body once)
```

At N = 1.4 G and r = 35: REQ 122.5 TB; all NIP-77 plus bodies once about 6.7 TB (estimate). The real total depends on f, which is not measured: in the NIP-66 feed 641 of 1,711 relays with NIP tags declare NIP-77 (37.5%, measured). A laptop with 2 M events at 8 copies: about 40 GB by `REQ`, about 6 GB by NIP-77 (estimate).

Live cannot be reduced by NIP-77: its purpose is each copy as soon as it arrives. At 10 M new events per day: 1,121 copies/s at r = 9.69 (after the alias merge) and 2,671 copies/s at r = 23.08, so 2.8 to 6.7 MB/s (estimate). `bandwidth` limits history, never live.

Capacity per method (estimates on the reference machine, except where marked):

| Method | Producer offers | Kept | Limited by |
|---|---|---|---|
| live | the network: 116 new events/s at the planning rate | all | the relays |
| paged `REQ` | 1,070 relays × 2 bands × 500 copies/s | `bandwidth` (60 MB/s ≈ 24,000 copies/s) | `bandwidth`; with new bodies, the `events` writes |
| NIP-77 | 641 relays × 15,625 ids per round trip | the sightings writes: 2 M/s held, 3 M/s falls behind (measured, development disk) | the relays and the writer |
| body fetch | 16 connections × 500 ids × 1 REQ/s = 8,000 bodies/s | — | busy when more than 2.7% of NIP-77 ids have no body |
| local import | the file | about 30,000 events/s with fsync on (measured); faster with fsync off and a final sync | `events` writes and merges |

Release: v0.2 (model), v0.4 (f measured).

Decides: none beyond the sections above (model and capacity)

Open: f is measured on the first month of v0.4; it moves the history traffic by an order of magnitude.
