<a id="security"></a>
# Security

Security is a lane with exit tests at every release. Every byte from outside is hostile: events, relay messages, NIP-11 documents, NIP-77 messages, URLs, dates, HTTP requests. This file is the threat model: who can attack what, the rule that stops it, and the test that proves the rule. Where another file holds the rule in full, this file links to it and adds only the test and what is missing.

<a id="scope"></a>
## What is protected

| Asset | Why it matters |
|---|---|
| The integrity of the record | a forged event, a false sighting or a false absence is a false fact in an archive whose value is evidence; arrival times cannot be fetched again |
| The resources of the host | collection shares CPU, memory and disk with reads, jobs and imports; a stalled writer loses live arrival times |
| The operator's network | relay URLs come from strangers; a URL must never reach the engines or the local network |
| Secrets and keys | engine passwords, serve tokens, backup credentials, the `identity_key` (the installation's name on the network), the `probe_key` |
| The operator's identity | nothing about the person who runs an installation leaves the host unless they set `[identity]` |
| The reader's browser | event content and NIP-11 text are written by strangers |
| The supply chain | dependencies and release artefacts run with the operator's data |

Release: v0.1.

<a id="threat-model"></a>
## Threat model

| Attacker | Can try to | Rule | Test | Release |
|---|---|---|---|---|
| Hostile relay | send forged events or forged copies of real events | verification chain: id recomputed always; full signature check for a new id; 8-byte fingerprint of the verified signature for a copy, full check when it differs; no row on failure ([collect.md#verification](collect.md#verification)); only `admit` builds `Admitted` ([code.md#admitted](code.md#admitted)) | `differential::admit_agrees_with_nostr` (`cargo test -p bigbrotr-core --test differential`, [code.md#admitted](code.md#admitted)); replay modes `BadSigs`, `ForgedCopy`; `docs/EXIT.md#v0.2` row 1 (load test row 5) | v0.1, v0.2 |
| Hostile relay | crash or block a parser with malformed or huge input | size limit on every input ([Input limits](#input-limits)); strict parser with the closed reject list; no `panic`, no `unwrap` on outside bytes (lints) | fuzz targets every night ([code.md#fuzz](code.md#fuzz)); replay modes `Huge`, `Malformed` | v0.1 |
| Hostile relay | starve other relays or the writer (floods, hostile dates, slow sockets, dead sockets) | per-relay limits, byte permits, cold-part quotas, silence timeout, keepalive ping every 60 s with two misses closing the socket, disconnect above 1% invalid ([flow.md](flow.md), [collect.md](collect.md)) | replay modes `Flood`, `Slow`, `SameSecond`, `NoPong`, `BadSigs`; `docs/EXIT.md#v0.2` row 1 (load test row 5) | v0.2 |
| Hostile relay | fill the disk within its own rate cap, so live stops for every relay | past the history guard, live reads pause first for the relays above the seen-on-no-other share; they recover as `req`; nothing is dropped ([flow.md#give-up-order](flow.md#give-up-order)) | `governor::no_other_closes_first` (one `Flood` relay past the history guard: the other relays keep live, the flooder's gap is fetched as `req`) | v0.3 |
| Hostile relay | claim coverage it does not have (NIP-77 announcements without bodies) | a `neg` sighting means "announced"; 20 random announced ids whose body is known fetched per session, and up to 5,000 more when one is not served; ids not served after 3 attempts (unserved) above 1% of the relay's set and at least 10, summed over the sessions of a window: `violation`, else no sighting, counted in `missing`, no absence claimed; at most 1 M wanted ids per relay, fewer on a small PostgreSQL share ([flow.md#wanted-share](flow.md#wanted-share)) | replay modes `Advertise`, `AdvertisePopular`; `neg::unserved_id_covers_window` | v0.2 |
| Hostile relay | claim an absence it does not have (leave served ids out of a NIP-77 set, answer a REQ window empty) | spot checks in every history session: 20 ids of the NIP-77 `have` list asked by id; after a REQ walk, a sample of the ids already seen on that relay in that window and missing from the walk asked by id; a served id ends the session `violation` or `inconsistent`, which covers nothing ([collect.md#spot-checks](collect.md#spot-checks)) | replay modes `HideFromSet` and `EmptyAnswer` ([code.md#replay](code.md#replay)) | v0.2 |
| Any relay that follows NIP-04, NIP-17 or NIP-78 | hide an event of a kind it serves only to a party of the event, so that its silence reads as loss | the `restricted` set (kinds 4, 1059, 78, 30078): no spot check samples them and absence is never claimed for them, in any session, anonymous or authenticated, because the installation's keys are never a party ([collect.md#restricted](collect.md#restricted)) | `spot::restricted_never_sampled`; `presence::restricted_is_unknown` | v0.2, v0.3 |
| Hostile relay operator | multiply itself with generated paths on one host | the alias test, a cap of new candidates per host per day, one pace per resolved address ([census.md#alias-test](census.md#alias-test)) | replay mode `CatchAll` | v0.5 |
| Hostile URL (in an event, a NIP-11, a directory, a redirect) | make BigBrotr connect to loopback, the engines, the LAN or a reserved range | URL rules and the dial guard ([Dial guard](#dial-guard)) | `dial::vector_*`, one test per row of both guard vector tables; replay mode `Rebind`; release image refuses `wss://127.0.0.1` and `wss://loopback.bigbrotr.test` ([collect.md#dial-guard](collect.md#dial-guard)) | v0.1 |
| Hostile event author | inject script or tracking into the web interface or a CSV; terminal escapes into logs or notifications | escaped output, no remote requests, CSP ([Output](#output)); no Nostr bytes in logs ([Logs](#logs)) or in notifications ([Outbound connections](#outbound)) | `hostile_content_is_inert`; `csv_cells_are_not_formulas`; `logs_hold_no_relay_bytes`; `notify_has_no_relay_bytes` | v0.1, v0.3, v0.6 |
| Hostile event author | fill the store with absurd dates or huge events | one global event size limit; overflow partitions and the future rule ([data.md](data.md)); spam is data for an observatory | `partitions::overflow_dates` (events with `created_at` 0, 1,577,836,799, 2,208,988,800 and 2^64 − 1 land in partition 0 or 1, and no new partition opens) | v0.2 |
| Hostile reader of the API, the web or SQL | exhaust CPU, memory or disk with heavy requests; slow the writer | budget per request, refusal before work (422), reader limits and CPU share, quotas per token and per address; the query ids of the writer end in a token that no reader can read ([Hostile reader](#hostile-reader)) | `chain::foreign_query_holds_no_chain_id`; `docs/EXIT.md#v0.3` row 17 (read load), `docs/EXIT.md#v0.6` rows 5 and 6 (public load; read load through `serve`) ([code.md#load-test](code.md#load-test)); `budget_refuses_before_running` (422); `access::global_cap` (429) | v0.2, v0.3, v0.4, v0.6 |
| Hostile reader | write through SQL or reach operator data | `reader` is read-only; every request needs a token in `private` mode, every operator resource in `public` mode; the peer address is never a boundary ([Public mode](#public-mode)) | `reader_cannot_write`; `private_requires_token`; `gateway_address_is_not_trusted`; `public_hides_operator_resources` | v0.3, v0.6 |
| Hostile client behind or around a proxy | spoof its address to escape the per-address limit | forwarded headers only by the one trust rule: the declared `edge` subnet without its gateway address, plus `trusted_proxies` ([Public mode](#public-mode)) | `xff_ignored_from_edge_gateway`, `xff_ignored_from_untrusted_peer`, `xff_used_from_trusted_proxy`, `gateway_address_is_not_trusted` ([Access modes](#public-mode)) | v0.6 |
| Anyone who sees the traffic (a relay operator, a network observer) | learn that a host runs BigBrotr and which version, and aim at a known flaw of that version | the `User-Agent` names the software and version by design, so a relay operator can limit or block the collector; a serious flaw ships as the security exception release ([Supply chain](#supply-chain)); no person is named unless `[identity]` is set ([Outbound connections](#outbound)) | `user_agent_is_fixed` | v0.3 |
| Whoever reads a notification or learns an alert URL | learn secrets or relay content from alerts; post to the operator's chat; send false heartbeats | a notification holds the alert name, numbers, fix and docs link, relays by id and host only, no Nostr bytes, no secret; the heartbeat has no body; both URLs are secret files, never printed, logged, exported or backed up, because a false heartbeat can hide an outage from the operator's own receiver ([Secrets and keys](#secrets), [Outbound connections](#outbound)) | `notify_has_no_relay_bytes`; `notify_has_no_secrets`; `alert_urls_never_printed` | v0.3 |
| Compromised download during an upgrade | swap `compose.yaml` and so the images | `upgrade` checks `compose.yaml` against `SHA256SUMS` of the release; every image is pinned by digest in that file; from v0.7 attestations ([deploy.md#upgrade](deploy.md#upgrade)) | `upgrade_checks_sha256sums` (a changed byte refuses the upgrade, exit 3, nothing written) | v0.3 |
| Compromised dependency | forge verification, leak data, run code at build time | few pinned dependencies, own verification, `cargo audit`, SBOM, attestations, least-privilege containers and engine users ([Supply chain](#supply-chain)) | `ci.yml` (`cargo audit`, T2); `release.yml` (every image pinned by digest in `compose.yaml`, `SHA256SUMS`; SBOM and attestations from v0.7) ([code.md#ci](code.md#ci)) | v0.1, v0.7 |
| Careless operator | open the instance to the network, leak or lose a key, delete data by a typo, keep a backup on the same disk | safe defaults and refusals ([Careless operator](#operator)) | `config::refusals_exit_2`; `collect::second_instance_exits_1` | v0.3 |

Each Test cell names its tests in backticks: a test function, a replay mode, an exit row with its script, or a CI workflow. From v0.7 `threats::every_row_names_a_test` and `threats::every_name_resolves` check the table in the full gate ([../EXIT.md#v0.7](../EXIT.md#v0.7) row 5).

Release: v0.1 onward, as in the table.

<a id="input-limits"></a>
## Input limits

| Input | Limit (start value) | Over the limit | Where the rule lives |
|---|---|---|---|
| WebSocket message from a relay | `max_event_size` + 1 KiB (513 KiB at the default); 2 MiB inside a NIP-77 session | read and dropped, never held; a message-limit gap of its session; the socket stays for an `EVENT`, and ends for a message that is no `EVENT` | [config.md#event-size](config.md#event-size), [flow.md](flow.md#path) |
| Event | one global size limit, `max_event_size`, 512 KiB (start value), on the canonical compact serialization | rejected with reason `too_large`, counted per relay and kind | [config.md#event-size](config.md#event-size), [collect.md](collect.md) |
| Event JSON | strict: valid UTF-8, no duplicate key, seven fields with the right types and forms | rejected with its reason; an unknown extra key is dropped and counted | [collect.md](collect.md) |
| Invalid share per relay | more than 1% invalid ids or signatures | disconnect, wait from 15 min; the state does not change | [collect.md](collect.md) |
| Live rate per relay | 500 events/s, burst 5,000 | the actor stops reading; a pause longer than 10 s ends the live session (`interrupted`) and the gap is fetched again as `req` | [collect.md#live](collect.md#live) |
| Silence inside a request | 30 s | gap marker; permit returned | [collect.md](collect.md) |
| Keepalive | ping every 60 s; two missed answers | socket closed | [collect.md](collect.md) |
| NIP-77 announced ids without body | 1 M per relay, fewer on a small PostgreSQL share ([flow.md#wanted-share](flow.md#wanted-share)) | the ids past it are dropped and their session covers nothing; from half of it on the relay starts no NIP-77 session until its rows go down | [collect.md#wanted-room](collect.md#wanted-room), [collect.md#limits](collect.md#limits) |
| NIP-11 document | 1 MiB | check `fail`, nothing stored past the limit | [census.md#checks](census.md#checks) |
| Relay URL | 2,048 characters, URL rules v1 | rejected | [census.md#url-rules](census.md#url-rules) |
| Event reference on the command line or in the web box | hex, `note`, `nevent`, `naddr`, `kind:pubkey:d`, `npub`, `nprofile`; 1 KiB | exit 2 or `400 invalid-filter` | [cli.md#event](cli.md#event) |
| HTTP request line and headers | 8 KiB URL, 16 KiB headers; header read timeout 10 s (start values) | 414, 431; the connection is closed when the head passes 64 KiB or its time | this file |
| POST body | 64 KiB | `413 body-too-large` | [api.md#errors](api.md#errors) |
| Filter lists | 1,000 values per list (start value); `limit` at most 500 | `400 invalid-filter` | this file; `limit` in [api.md#pagination](api.md#pagination) |
| Words of a `search` (v0.9) | 32 KiB together after analysis (start value) | `400 invalid-filter` | this file; the grammar in [api.md#search](api.md#search) |
| Cursor | at most 512 bytes after decoding (start value); the filter hash must match | `400 cursor-filter-mismatch` or `400 invalid-filter` | this file; hash in [api.md#pagination](api.md#pagination) |
| Archive relay frames (v0.9) | 20 subscriptions per connection, 8 connections per client address, 256 in all ([api.md#archive-relay](api.md#archive-relay)); 128 KiB and 10 filters per client message, 10 proven keys per connection, 20 messages a second, 1 MiB send buffer (start values, this file) | `CLOSED`, `NOTICE` or close; a connection over the 8 of its address gets HTTP 429 with `Retry-After` at the upgrade | [api.md#archive-relay](api.md#archive-relay) |

Every parser of outside bytes has a fuzz target that runs every night ([code.md#fuzz](code.md#fuzz)). A crash becomes an issue with the minimized input and then a unit test.

Release: v0.1; event references v0.3; HTTP limits v0.6; relay frames v0.9.

<a id="dial-guard"></a>
## Dial guard

Threat: a relay URL, a NIP-11 redirect or a DNS answer makes a socket of `collect` or `census` reach loopback, the engines, the local network or a reserved range (server-side request forgery). The ClickHouse HTTP port on the same host is the obvious target.

Rule: every connection to a relay and every HTTP request for NIP-11 or a directory goes through one function, `net::dial`, whose rules, address table and test vectors are in [census.md#dial-guard](census.md#dial-guard); [collect.md#dial-guard](collect.md#dial-guard) adds the rules of a relay socket (no redirect on the upgrade, certificate check). The URL rules reject literal special addresses and `localhost` before a URL enters the registry ([census.md#url-rules](census.md#url-rules)). A mention is not permission to dial: only `active` relays and validation attempts are dialled. The connections that the operator names (the notify URL, the backup target) never take a URL from a relay or an event, and do not go through the guard, because they may point to the operator's own network ([Outbound connections](#outbound)).

| Case | Covered by |
|---|---|
| Private, loopback, link-local, shared, reserved, documentation, multicast IPv4 blocks | address table |
| IPv6 loopback, unspecified, ULA, link-local, multicast, discard, documentation, Teredo and other `2001::/23` blocks | address table |
| IPv4-mapped, NAT64 and 6to4 forms | checked by their embedded IPv4 |
| DNS rebinding | one resolution per connection; all answers checked; connect only to a checked address; TLS keeps the name for SNI |
| A name that was public yesterday and private today | the check runs at each connection |
| HTTP redirects (NIP-11, directories) | at most 3; each target through the URL rules and the guard; no `https` → `http` |
| WebSocket upgrade redirect | never followed: `fail` with reason `http` |
| Overlay names | never resolved; the full name goes to the SOCKS5 proxy (`socks5h`) |
| Tests that need loopback | the Cargo feature `test-dial`, never in a release build, which changes only the allow list of the guard; the release build job of hosted CI checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` ([collect.md#dial-guard](collect.md#dial-guard)) |

Also covered, by the rules of [census.md#dial-guard](census.md#dial-guard): numeric host forms (`2130706433`, `0x7f.0.0.1`, `0177.0.0.1`, `127.1`), IPv6 zone ids, `fec0::/10` and `3fff::/20`, the addresses of the engine endpoints, and the final answers after a CNAME chain. A name with any blocked answer is refused.

Release: v0.1 (collect); v0.3 (URL rules v1, registry, the census `open` and `read` checks); v0.5 (NIP-11 redirects, directories, Tor).

<a id="plain-ws"></a>
## Plain `ws` connections

A `ws` connection on clearnet has no transport protection. An on-path party can withhold events (a false absence), and can replay valid signed events as if the relay held them (a false sighting). It cannot forge an event, because admission verifies every signature ([collect.md#verification](collect.md#verification)). BigBrotr dials the scheme as declared and never tries the other one ([census.md#url-rules](census.md#url-rules), R3). The scheme is part of every relay URL, so every record that names a relay carries it (`url` and `network` of `bb.relay`), and a reader can leave out the `ws` relays on clearnet. collect answers NIP-42 on such a connection too; the reason is in [collect.md#auth](collect.md#auth). An overlay name (`.onion`) authenticates and encrypts by itself; `wss` on an overlay name gets the normal certificate checks ([census.md#networks](census.md#networks)).

Release: v0.1 (the `ws` dial), v0.5 (AUTH, Tor).

<a id="outbound"></a>
## Outbound connections

The complete list of connections an installation opens to other hosts. Nothing else leaves the host: no telemetry, no update check.

| To | Opened by | When | What it sends | Guard |
|---|---|---|---|---|
| The DNS server of the host | each service, for the hosts of its own rows below | before a connection to a host name, unless the answer is still cached; never for an overlay name | the host name, in one question for its A records and one for its AAAA records; the `dns` check of the census (v0.5) also asks for CNAME, NS and PTR ([census.md#checks](census.md#checks)) | an operator setting (`/etc/resolv.conf` of the host); every answer for a relay goes through the dial guard |
| Relays (WebSocket upgrade, REQ, NIP-77) | collect, census; the CLI for `relay add` (validation), `relay check` and `relay sync` | always (the CLI only when the operator runs one of these) | the requests of the collection; `User-Agent` below. The CLI dials through the same per-relay and per-host connection budget as the roles ([collect.md#limits](collect.md#limits)) | dial guard |
| Relay NIP-11 documents and relay directories (HTTPS) | census | from v0.5 | a GET; `User-Agent` below | dial guard |
| Relays listed for a publication (`[census.publish] relays`, `[rank.publish] relays`) | census | only when that publication is on and its list is not empty (NIP-66 v0.5, NIP-85 v0.10) | own events: NIP-66 signed by the `identity_key` (or `key_file`), NIP-85 signed by a service key derived from `nip85_key` ([nip66.md#own-events](nip66.md#own-events)) | dial guard |
| Tor | collect, census through the `tor` service | only when `networks` holds `"tor"` (v0.5) | relay traffic to `.onion` relays | SOCKS5, names never resolved |
| The notify URL | maintain; the `cli` service for `bigbrotr notify test`, on request | only when the secret file `notify_url` exists (v0.3) | a `bigbrotr.notify/1` POST when an alert starts and when it ends ([deploy.md#monitoring](deploy.md#monitoring)) | an operator secret; never from relay data |
| The heartbeat URL | maintain; the `cli` service for `bigbrotr notify test`, on request | only when the secret file `heartbeat_url` exists (v0.3) | one GET with no body every 5 minutes (start value) while the verdict is not `fail` | an operator secret; never from relay data |
| The backup target | ClickHouse (pieces), maintain and cli (manifest, PostgreSQL files) | only when `BIGBROTR_BACKUP_URL` is `s3://…` (v0.3) | the backup; credentials through the named collection `bb_backup` | an operator setting |
| GitHub releases | cli | only during `bigbrotr upgrade` | GETs of the list of the releases, and of `compose.yaml` and `SHA256SUMS` of one; `User-Agent` below | fixed URLs in the binary; a redirect of GitHub to the host of its files is followed over HTTPS only |
| Let's Encrypt or another ACME server | the `proxy` service | only with the `proxy` profile (v0.6) | the certificate request for `BIGBROTR_DOMAIN` | Caddy |

**What a relay sees.** Every WebSocket upgrade and every HTTP request to a relay or directory sends `User-Agent: bigbrotr/<version> (+https://bigbrotr.com/operators)`: one constant URL, the operators page of the documentation site ([product.md#project-choices](product.md#project-choices)), which says what BigBrotr asks, how often, how to rate-limit it and how to block it by this token. With `[identity] contact` set, the contact is added to the header ([config.md](config.md)); a build that is not a release adds its commit to the version ([collect.md#user-agent](collect.md#user-agent)). Never a browser `User-Agent` or a random one, and no other header names the installation. Keys are stable, never per session ([Secrets and keys](#secrets)): a relay operator can recognise and ban the installation, which is the honest form.

**What a DNS question tells.** The DNS server of the host learns the name of each host of the rows above: the relays that this installation dials, a host that the NIP-11 `GET` of a relay redirects to, which a stranger chooses, the hosts that the operator set, and the fixed hosts of the upgrade and of the `proxy` profile; and from the PTR question of the `dns` check the address of a relay. The name of a Compose service can reach it too: the DNS server of Docker answers it itself only while the container of that service runs and passes every other name on, so a role that waits for a stopped engine asks for `postgres` there too, also with a search domain of the host behind it.

**What a notification holds.** The heartbeat holds nothing: a GET with no body, the `User-Agent` above and no query added to the URL. An alert body holds the alert name, its value, the verdict, the fix, the docs link, the instance name, the BigBrotr version. A relay is named by its id and host, never by its full URL, because a URL is a stranger's text. No event bytes, no secret, no token, no file path of a secret.

Tests: `user_agent_is_fixed` (the replay server records the header of every upgrade and HTTP request: it equals the constant form, with the contact only when `[identity] contact` is set); `notify_has_no_relay_bytes` (marker strings in relay URLs, content and `NOTICE` texts; a forced `SeenOnNoOtherHigh` and a forced `BackupLate` produce bodies with no marker); `notify_has_no_secrets` (the bodies hold no byte of any secret file); `no_other_outbound` (a run of at most one hour at v0.3, and the 7-day run at v1.0, record every destination that is not a relay, an alert URL or the backup target, and every DNS question that is not for the host of one of them: none); `alert_urls_never_printed` (with marker URLs in both files, the output of `config check`, `status`, `doctor`, `/v1/config`, the logs, an export and a backup holds no byte of either URL; `status` and `config check` print that both are on).

Release: v0.3; NIP-11, directories, publication and Tor v0.5; the proxy v0.6.

<a id="output"></a>
## Output

Threat: event content, tags, profile names, NIP-11 fields and relay URLs are written by strangers. In a browser they can carry script, tracking images, misleading links and Unicode tricks; in a CSV they can carry spreadsheet formulas.

Rules:

- Templates auto-escape every value (`askama`). No template marks outside data as safe. Event content is plain text, always.
- Links are shown as text and never made clickable or fetched. No remote image, avatar, font or script: the avatar is generated from the pubkey. NIP-05 is shown as written and never fetched. The page never sends a request to another host.
- Content over 4 KB is cut, with "show all" on its own URL. The signed event and NIP-11 documents are shown as escaped JSON text.
- Bidirectional and invisible Unicode controls (U+202A to U+202E, U+2066 to U+2069, U+200B to U+200F) in names and URLs are shown as visible escapes, in the web interface and in terminal output.
- Headers on every HTML response: `Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`. `font-src 'self'` lets the embedded font files load, and `connect-src 'self'` lets the one script, on the status page, fetch its own address; without them `default-src 'none'` refuses both (measured 2026-12-22, a design page served with the header in Chromium: 0 of 8 font faces loaded, a same-origin `fetch` refused).
- No page holds a `style` attribute, a `<style>` element or an inline script. The position and the size of a chart mark are SVG attributes (`x="0.63%"`, `width="2.07%"`): `style-src 'self'` refuses an inline style, and a chart whose marks are placed by one is drawn empty (measured the same day: 68 inline styles refused on one page, a column 0 px wide). The header is not relaxed for a chart.
- In `private` mode every response carries `X-Robots-Tag: noindex, nofollow`; in `public` mode the pages of events, keys, search and the resolver carry `noindex` ([web.md#crawlers](web.md#crawlers)). A title, a description or a share tag of a page never holds content of a stranger ([web.md#share](web.md#share)).
- JSON responses are `application/json` with `nosniff`; an error echoes input only as a JSON string cut at 256 characters.
- CSV output (`bigbrotr sql --out x.csv`, export): a cell that starts with `=`, `+`, `-`, `@`, tab or carriage return gets a leading `'`.

Tests:

- `web::no_inline_style_or_script`: every HTML route, rendered on a fixture with charts, holds no `style` attribute, no `<style>` element and no `<script>` without `src`; everything that a page loads is on the same origin (every `src`, every `<link href>`, every `url()` of the stylesheet); an `<a href>` may lead to the documentation site (`https://bigbrotr.com/…`: the operators page, the page of an alert) and to no other host; the header holds `font-src 'self'` and `connect-src 'self'`.
- `hostile_content_is_inert`: a fixture event with `<script>`, `"><img src=x onerror=…>`, `javascript:` links, a remote image URL, U+202E, a 1 MB content and a kind 0 with HTML in `name`; the rendered event, author and relay pages contain no unescaped tag, no attribute from the content, no external URL of the content in `src` or `href`, and the CSP header.
- `csv_cells_are_not_formulas`: relay software `=HYPERLINK(…)` comes out with a leading `'`.
- `terminal_output_is_inert`: `bigbrotr event` on the same fixture prints no control byte; U+202E comes out as a visible escape.
- The demo snapshot is checked at each release with an HTML validator and the accessibility check ([web.md](web.md)).

Release: v0.3 (terminal and CSV); v0.6 (web).

<a id="logs"></a>
## Logs

Threat: a log line that holds relay bytes can carry terminal escapes, control characters, secrets that users pasted in events, or illegal content; logs are copied into issues and support threads.

Rule: no Nostr bytes in logs: no content, tags, relay URL, NIP-11 field, `NOTICE` or `CLOSED` text. A relay is its `RelayId`. The log helpers accept ids and counts, not relay strings ([code.md#logs](code.md#logs)). Secrets never enter logs: tokens are logged by name, keys by public key, the alert targets by their name (`notify`, `heartbeat`) only, never their URL.

Test: `logs_hold_no_relay_bytes` runs the replay server with marker strings in content, tags, URLs, NIP-11 documents, `NOTICE` and `CLOSED` reasons, captures the logs of `collect`, `census` and `maintain`, and fails if a marker appears. `secrets_not_logged` starts `serve` with a known token, the census with a known key file and maintain with known alert URLs and S3 secret, and greps the logs for all of them.

Release: v0.1; census and maintain markers v0.3; NIP-11 markers and keys v0.5; tokens v0.6.

<a id="hostile-reader"></a>
## Hostile reader

Threat: a script, an agent or a stranger sends requests that read billions of rows, hold many connections, or slow the writer that shares the machine.

Rules:

- Budget per request (rows, time, memory), compared with an estimate before the query runs; over budget: `422` with the fields to add (exit 2 in the CLI). ClickHouse enforces the same values as hard limits ([api.md#budget](api.md#budget)).
- The ClickHouse user `reader` is read-only (`readonly = 2`), has fixed memory and threads per query, at most 16 concurrent queries, and the `reads` workload, which gets at most half of the CPU slots ([flow.md#reader-limits](flow.md#reader-limits), [api.md#sql-limits](api.md#sql-limits)). `bigbrotr sql`, the CLI reads and `serve` for requests with a token run as `reader`. Anonymous requests in `public` mode run as the second read-only user `reader_public` (password in the secret file `ch_reader_public`), with lower limits of its own; nobody else gets its password ([api.md#sql-limits](api.md#sql-limits)).
- Feeds and active authors read lookup and statistics tables; no API path scans the record ([api.md#read-paths](api.md#read-paths)).
- Quotas in rows read per minute: per token when the tokens file sets one; per client address for anonymous requests in `public` mode; at most 4 requests at once per address in `public` mode ([api.md#access](api.md#access)).
- HTTP timeouts: header read 10 s, body read 10 s, idle keep-alive 60 s, and 60 s without a byte read by a client whose answer is written; at most 1,024 open connections per `serve` (start values). A connection above the limit waits until another one ends.
- A reader cannot hold a query id of the writer. ClickHouse keeps a query id unique across all users, and a reader chooses the id of its own query. So each chain query id of collect ends in a token that lives in PostgreSQL, whose one user for reads is that of the service `reader`, which runs the commands of the operator and gives nobody a statement on PostgreSQL ([deploy.md#reader-service](deploy.md#reader-service)); and no read-only user of ClickHouse can read a query id of another user: `system.processes`, `system.errors` and the `system.*_log` tables are never granted to `census`, `reader` or `reader_public`. `doctor` and the prune count a query as an insert of the chain only by its whole id ([data.md#writer-stopped](data.md#writer-stopped)).
- Agents read through the official ClickHouse MCP server, which the documentation shows with the `reader` user, so it inherits every limit above. Own MCP tools are a later row ([ROADMAP.md](../../ROADMAP.md)).

Tests: `reader_cannot_write` (INSERT, ALTER, DROP, CREATE as `reader` fail); `reader_cannot_raise_limits` (SET of memory, threads or workload fails); `reader_limits_never_break` (no overflow mode can leave `'throw'`, also while other databases migrate, [api.md#overflow](api.md#overflow)); `budget_refuses_before_running` (a scan filter gets 422 or exit 2, and ClickHouse shows no started query); `quota_counts_rows` (429 after the token's rows); the read-load and public-load tests ([code.md#load-test](code.md#load-test)); `chain::foreign_query_holds_no_chain_id` (while `reader` holds the public start of a chain id, the next epoch is acknowledged and the start of collect goes on; `reader` gets code 497 on `system.processes` and `system.query_log`) and `doctor::foreign_query_is_no_chain_insert`.

Release: v0.2 (the chain query ids); v0.3 (`reader` and its limits); v0.4 (budget in the query core); v0.6 (HTTP, quotas).

<a id="public-mode"></a>
## Access modes and trusted proxies

Threat: an operator opens serve to the network or publishes a dashboard; strangers try to reach operator data, to escape limits by spoofing their address, or to read what the instance should not serve.

Rules ([api.md#access](api.md#access), [config.md#serve](config.md#serve), [deploy.md#public](deploy.md#public)):

- The peer address is never a security boundary. Inside a container, Docker can replace a remote client's address with the gateway address (a published IPv6 port without `ip6tables`, rootless Docker, the userland proxy), so "this machine" cannot be told apart from a stranger by address. The token is the boundary.
- `[serve] access = "private"` (default): every request needs a valid token, from any address, `127.0.0.1` included, and an unknown path is `401` too; the only routes with no token are `/login`, `/robots.txt`, the stylesheet, the font files and the icon. `"public"`: a token is needed only for operator resources and credentials, by the one rule of [api.md#access](api.md#access). `/metrics` is never on the main port.
- `init` writes one `ops` token. The CLI needs no token (it talks to the engines); `bigbrotr open` prints the login link. The browser exchanges the token at `/login` for a cookie that holds the token name and the expiry, signed with the key in the secret file `serve_cookie_key` (made by `init` when serve first needs it, v0.6). So a cookie survives a restart of serve; a cookie ends when its token leaves the tokens file (serve checks the name at each request), and every cookie ends when `serve_cookie_key` is made again (`init --secrets` after deleting it). The cookie is `HttpOnly`, `SameSite=Strict`, and `Secure` behind TLS; the only POST routes that change a session are `/login` and `/logout`, and the one other POST route, `POST /v1/events/query`, reads. The MAC also covers the secret of the token, so a cookie ends when the line of its token goes or gets another secret.
- The port is published on `127.0.0.1` by default: a second wall, not the boundary.
- `/metrics`, `/healthz` and `/readyz` listen on a separate port on the internal network only. PostgreSQL publishes no port; ClickHouse publishes only its HTTP port on `127.0.0.1`, for SQL as `reader` from the host. Every user that can log in through that port needs a password; the one user without a password, `canon_loader`, is refused there ([Secrets and keys](#secrets), [deploy.md#hardening](deploy.md#hardening)).
- **The one trust rule for forwarded headers.** The client address is the TCP peer. `serve` reads `X-Forwarded-For` or `Forwarded` only from a trusted peer: an address of `BIGBROTR_EDGE_SUBNET` (the `edge` subnet that `compose.yaml` declares; only the `proxy` service is on it) other than the gateway address of that network, or an address of `[serve] trusted_proxies`. It takes the rightmost address that is not a trusted peer. The gateway is left out because Docker's userland proxy forwards a published port with the gateway as the source, so a stranger can arrive with it. `serve` cannot know whether the `proxy` profile is on, so the rule does not depend on it. The address keys only the per-address quotas; access never depends on it. [deploy.md#public](deploy.md#public), [api.md#access](api.md#access) and [config.md#serve](config.md#serve) cite this rule and keep no second copy. The per-address key is the IPv4 address or the IPv6 /64.
- A token has a scope. `read` opens the public resources: in `private` mode it is the way in, and in both modes it has the operator budget and a quota of its own in place of the anonymous ones. Beside the events of the restricted kinds (below) it reads nothing that an anonymous reader of a `public` installation does not read. It opens no operator resource and sees no path of a relay with `secret_path`, which is the credential of a third party: every caller but an `ops` token gets the `/…` form and no way to the path (no lookup by the full URL, no `links`, no match of `q` on the path, no URL in a cursor); the bytes of an event are not changed, so a relay list whose author wrote the path is served as it was signed. `ops` is everything. A `read` token on `/v1/status`, `/v1/config` or their pages gets `403 token-scope`. The tokens file has four fields per line (`name secret rows-per-minute scope`); a line that does not parse stops the start, and at `SIGHUP` it leaves the list in force and writes one log line with the line number. Tests `access::read_token_is_not_ops`, `public_hides_secret_paths` ([api.md#access](api.md#access)).
- Other origins. In `public` mode an anonymous `GET` or `HEAD` of a public resource, and an anonymous `POST /v1/events/query`, answers `access-control-allow-origin: *` and never `access-control-allow-credentials`, on a `200` and on a problem; a preflight never allows `authorization`. Every request with a token or a cookie, every request in `private` mode, and every operator resource is refused across origins unless `allowed_origins` names the origin. What a page of another origin can do with this: read what an anonymous reader reads, under the anonymous budget, the quota of the visitor's own address and the global anonymous cap. What it cannot: send the session cookie (`SameSite=Strict`, and a browser sends no credential to a `*` answer), read an operator resource, or pass a limit. One threat it adds: a page of any site, opened by a visitor, reads an installation that only the visitor's network reaches (`public` on a LAN or behind a VPN); that installation gives the same answer to every device of that network already, and an operator who wants no anonymous reader keeps `private`. An anonymous answer has `vary: authorization, cookie, accept-encoding, origin`, so a shared cache never gives it to a token holder; an operator resource and every problem have `no-store`. Test `access::public_cors_is_anonymous_only`: an anonymous `GET` of `/v1/events` with an `Origin` header gets `*`; the same with a token or a cookie, and any request to `/v1/status`, gets no CORS header; a preflight that asks for `authorization` from an origin that is not listed gets no allow header.
- **Without a token a `public` installation shows no event of the restricted kinds** ([collect.md#restricted](collect.md#restricted)) and no answer that tells that a person has some: who wrote to whom, and when, is in the tags of a private message, which are stored also where its content is not. The engine holds the rule and no route does: the row policy `restricted` on each table with a kind beside an id or a key hides these rows from `reader_public`, `tags`, `by_author` and `author_relay` keep them in a partition of their own, and the policy `closed` hides the tables whose ids and keys come with no kind and that no answer reads. `migrate` makes the policies from the schema file at each start, and a restore does too; a user with no policy reads every row, so nothing changes with a token or in `private` mode. `reader_public` has no other right. What an answer says in their place: [api.md#without-a-token](api.md#without-a-token). The rows of a read by a person, its estimate and its quota do not tell it either ([api.md#restricted-cost](api.md#restricted-cost)). Those of a read by id would for an id that starts a block of the index, so no answer states its rows without a token ([api.md#cost](api.md#cost)).
- The archive relay gives an event of the restricted kinds (private messages, gift wraps, application data: [collect.md#restricted](collect.md#restricted)) only to a party that has proven its key on the connection, in both modes and beside a token, and its answers to anybody else are those of a record without such events ([api.md#restricted-events](api.md#restricted-events)).
- TLS is the job of the `proxy` profile or the operator's own reverse proxy; `serve` warns at start, and `doctor` warns, when `public` runs without a proxy in front: `access = "public"` while `COMPOSE_PROFILES` does not hold `proxy` and `[serve] trusted_proxies` is empty ([cli.md#doctor](cli.md#doctor)).

Tests: `xff_ignored_from_edge_gateway` (a request from the gateway address of `edge` with a spoofed header keeps the gateway as its rate-limit key); `private_requires_token` (in `private` mode every route but `/login`, `/robots.txt`, the stylesheet, the font files and the icon gives 401 without a token, an unknown path too, from `127.0.0.1`, from the Docker gateway address and from a remote IPv6 client through a `7070:7070` binding); `gateway_address_is_not_trusted` (a request from the gateway address gets no more than a remote one); `public::no_restricted_event_without_a_token` (each route and page of the router, by its path and by each parameter that can aim at an event, and each table and view as `reader_public`: no trace of a restricted event; the same with a token gives them), `public::counts_do_not_tell` (counts, an author, a list and an event are equal on a record with such events and on one without), `public::an_id_tells_nothing` (each route and page that takes an id gives the id of a restricted event and one that nothing has the same status, headers and body), `party::a_visitor_pays_the_same_for_everybody` (the rows of a read, the estimate of a refusal and the plan are the same for a person with none and with 20,000 restricted events), `schema::public::policy_on_each_table` (each table that the engine lists with a kind and an id or a key hides them; a new table is red until it does); `public_hides_operator_resources` (anonymous `/v1/status`, `/v1/config`, `/status`, `/config` give 401; `/metrics` is not routed on the main port); `cookie_survives_restart` (and dies when its token leaves the tokens file, and when `serve_cookie_key` changes); `xff_ignored_from_untrusted_peer` (a spoofed header from a peer outside `edge` and `trusted_proxies` does not change the rate-limit key); `xff_used_from_trusted_proxy` (the rightmost untrusted address is the key; a client-supplied left part is ignored); `public_serves_the_record` (an event marked deleted, vanished or expired is the same document for an anonymous reader as for a token holder); the public-load test.

Release: v0.6.

<a id="secrets"></a>
## Secrets and keys

| Secret | Who reads it | Where it lives | Rules | From |
|---|---|---|---|---|
| Engine passwords (`ch_admin`, `ch_collect`, `ch_census`, `ch_reader`, `ch_reader_public`, `pg_bigbrotr`, `pg_reader`) | each role only its own (`serve` reads `ch_reader` and `ch_reader_public`); the service `reader` `ch_reader` and `pg_reader` alone, so what stays up for the commands cannot write; `migrate` all; the `cli` all, because `restore` sets the password of each SQL user as `migrate` does, while it logs in only as `admin` and `reader`; `config env` reads `ch_admin` only to write its SHA-256 | files with fixed names in `BIGBROTR_SECRETS_DIR`: Compose secrets for the roles; for the `cli`, `secrets/` of the install folder that it mounts anyway, so a missing file stops only the command that reads it ([deploy.md#cli-secrets](deploy.md#cli-secrets)) | never in environment values, `.env` or `bigbrotr.toml`; written by `init`; no copy off the host is needed. A new password takes effect in the place where its user lives: `admin` through `config env`, the SQL users through `migrate`, the PostgreSQL role through one `ALTER ROLE` over the local socket of its container ([deploy.md#secrets](deploy.md#secrets)) | v0.3; serve reads `ch_reader_public` from v0.6 |
| Backup credentials | `migrate` (it looks for the backup before an upgrade), `maintain`, cli | `backup_credentials` (`BIGBROTR_BACKUP_CREDENTIALS_FILE`), one line `<key id> <secret>` | never in the backup URL; given to ClickHouse only as the named collection `bb_backup`, never in a query text ([deploy.md#backup](deploy.md#backup)). ClickHouse stores that collection in plain text in the data folder (`clickhouse/named_collections/`), so a copy of the data folder holds this credential: it must give access to the backup bucket only | v0.3 |
| `identity_key` | `collect` when `auth = "on"`; `census` when NIP-66 publishing is on; `cli` for `export` | `BIGBROTR_IDENTITY_KEY_FILE`, mounted only into the roles that use it; the `cli` reads the file in `secrets/` | the installation's one name: it answers NIP-42, signs NIP-66 and the `MANIFEST.json` of each export folder ([data.md#export](data.md#export)); stable, never per session; `[census.publish] key_file` overrides it for publication; written by `init` from v0.3, so the name exists before it is used; never in a backup | v0.3 (made); v0.4 (exports); v0.5 (relays) |
| `probe_key` | `census` only, when the write probe is on | `BIGBROTR_PROBE_KEY_FILE` | made by `bigbrotr key new probe` when the probe is turned on; never the `identity_key` or the `key_file` key; its kind 0 never names the identity key ([census.md#write-probe](census.md#write-probe)) | v0.5 |
| `nip85_key` | `maintain` only, when `[rank.publish] enabled = true` | `BIGBROTR_NIP85_KEY_FILE`, mounted only into maintain | 32 random bytes that never sign: the service key of each view (algorithm version and seed list) is derived from it with HKDF-SHA256 ([nip85.md#service-key](nip85.md#service-key)), and only the derived key signs the NIP-85 assertions, their deletions and the kind 0; the derived secret lives in memory only, never in a file or a log; made only by `bigbrotr key new nip85`, never by `init` or by default; never in a backup | v0.10 |
| Serve tokens | `serve`; cli prints the login link | `serve_tokens`, one line per token: `name secret rows-per-minute scope`, and from v0.9 an optional `npub` | compared in constant time; logged by name only; `init` writes the `ops` token | v0.6 |
| Cookie key | `serve` only | `serve_cookie_key`, 32 random bytes as 64 hex characters on one line | the MAC key of the session cookie; made by `init` when serve first needs it; never derived from another secret | v0.6 |
| Alert targets `notify_url`, `heartbeat_url` | `maintain`; the `cli` service reads them from the install folder for `bigbrotr notify test` ([cli.md#short-commands](cli.md#short-commands)) | `BIGBROTR_NOTIFY_URL_FILE`, `BIGBROTR_HEARTBEAT_URL_FILE`; each optional, mounted only when its file exists ([deploy.md#monitoring](deploy.md#monitoring)) | one `https://` or `http://` URL on one line, then at most one newline; a chat or webhook URL is a credential, so never a key of `bigbrotr.toml` or a line of `.env`; `config check` and `status` print only `on` or `off`; a failed request is logged with the target name (`notify`, `heartbeat`) and the HTTP status, never the URL; written by the operator with an editor or from standard input, never with the URL as a command argument, so it stays out of the shell history ([deploy.md#monitoring](deploy.md#monitoring)) | v0.3 |

**Two stated exceptions.** Secrets are never read except by the role that uses them, and no secret is stored outside `secrets/`, with two exceptions, each for a reason the engine gives:

- `config env` reads `secrets/ch_admin` and writes its SHA-256 (`password_sha256_hex`) into the generated `deploy/clickhouse/users.d`. ClickHouse refuses to change a user that a configuration file defines (`ACCESS_STORAGE_READONLY`), so `admin` must be defined there; the file holds a hash, never the password, and has mode 0600.
- ClickHouse keeps the named collection `bb_backup` in plain text in the data folder (above; measured on 26.8.59.11: `clickhouse/named_collections/bb_backup.sql`, mode 0640, while `system.query_log` and `system.named_collections` show `[HIDDEN]`).

**One user without a password.** The ClickHouse user `canon_loader` is defined in the generated `deploy/clickhouse/users.d` with no password, `networks` `127.0.0.1` and `::1` only, and one grant: `SELECT` on `bigbrotr.relay_canon`. The dictionary that maps relay addresses to canonical relays reads its source as this user ([data.md#canonical](data.md#canonical)), because the `default` user is removed and a dictionary source names its user. It has no password because the table holds no secret (relay ids and versions) and no client outside the ClickHouse container can log in as it: a login from the published port or from another container fails with `AUTHENTICATION_FAILED`, and a `SELECT` of any other table fails with `ACCESS_DENIED` (measured on 26.8.59.11). A password would be a secret in a configuration file, which is worse.

**Key file format.** One key per file: `nsec1…` (NIP-19) or 64 lowercase or uppercase hex characters, then at most one newline. Nothing else: no `npub`, no second line, no spaces. The `key` commands write this form.

**File rules,** for every secret file (passwords, keys, tokens, credentials, alert URLs): a regular file (not a FIFO, socket or device), owned by the running uid, not readable by group or others (mode 0400 or 0600), at most 4 KiB read. Anything else stops the role with exit 2 and the reason. The owner has one exception, for a command that root runs on the files of an installation and never for a role: `config env` and `key` read there a file that the uid of `.env` owns, with every other rule as it is ([deploy.md#root](deploy.md#root)). Under Compose this holds by construction: every service runs as the operator's uid, which owns the files ([deploy.md#secrets](deploy.md#secrets)).

**One separation rule.** The `identity_key`, the `probe_key`, the `nip85_key` and the key of `[census.publish] key_file` are four different keys, and no derived service key equals one of the other three: a probe event never names the installation, and an assertion of the ranking never speaks for the installation's NIP-66 name or for another view. `config check` refuses two equal keys among them (exit 2). A new `nip85_key` changes every service key, so readers must update their kind 10040; a change of seeds changes only the key of that view.

**The key commands** ([cli.md#key](cli.md#key)). `key show` prints npubs only, never a secret. `key new identity|probe|nip85` keeps the old file as `<name>.old-<UTC date>` (mode 0600), warns that relays which allow-listed the old key must be told, and asks for confirmation. `key import identity <file>` checks the format and the file rules before it copies. `init`, `key new` and `doctor` say which files need a copy off the host: the keys, and no other secret.

The configuration page, `/v1/config`, `config check`, exports, backups and notifications never show or copy a secret. After a restore from backup, NIP-66 and NIP-85 publishing stay off until the operator turns them on again, because the host that made the backup can still publish with the same key: two hosts with one key replace the events of each other on every relay. The own events are in the backup with PostgreSQL: they are public, signed events. `restore` leaves out those of NIP-66 and keeps those of NIP-85, which the next signing dates again ([deploy.md#restore](deploy.md#restore)).

Tests: `canon_loader_local_only` (with the release Compose: `canon_loader` logs in from inside the ClickHouse container and reads `relay_canon`; from the host port and from the `collect` container the login fails; a read of another table fails); `key_file_rules` (group-readable, FIFO, oversized and missing files refused with exit 2); `key_file_format` (`nsec` and hex accepted; `npub`, 63 hex characters, a space inside and two lines refused); `probe_key_is_not_identity_key` (the same key in the probe file and in the identity or `key_file` file is a `config check` error; from v0.10 also `nip85_key` and each derived service key against each of the three); `nip85_derived_not_logged` (the derived secret appears in no log, document or file); `secrets_readable_under_compose` (the release Compose run as a non-root host user: each role reads its own secret files, mode 0600); `deploy::cli::restore_sets_each_user_from_its_file` (in the `cli` service of an install folder, `restore` on empty engines sets each SQL user's password from its file in `secrets/`; a missing or unreadable file is exit 2 with its path, and no password is set); `config_view_has_no_secrets`; `backup_has_no_keys`; `s3_credentials_not_in_query_log` (after a backup and a verify step to S3, `system.query_log` and the logs hold no byte of the secret).

Release: v0.3 (engine secrets, backup credentials, alert targets, the `identity_key` made by `init`, `canon_loader`); v0.5 (the keys used, the `probe_key`); v0.6 (tokens, `ch_reader_public`, `serve_cookie_key`); v0.10 (`nip85_key` and the derivation).

<a id="containers"></a>
## Containers

The rules are in [deploy.md#hardening](deploy.md#hardening): BigBrotr containers and both engines run as the operator's uid (never root), BigBrotr containers with a read-only root file system, a small `/tmp` tmpfs, all capabilities dropped and `no-new-privileges`; images pinned by digest in the release `compose.yaml`; a memory limit per service; each service gets only its own secrets; PostgreSQL publishes no port and ClickHouse only its HTTP port on `127.0.0.1`. The image holds the static binary only: no shell, no package manager, no curl, and no CA certificate file, because every TLS client of the binary trusts the `webpki-roots` roots compiled into it, never a system store ([code.md#dependencies](code.md#dependencies), [collect.md#dial-guard](collect.md#dial-guard)).

Test: a CI job starts the release `compose.yaml` as a non-root host user and checks these settings on the running containers (`docker inspect`: user, read-only root, capabilities, security options, published ports) and that each role read its secrets. The release image refuses `wss://127.0.0.1` and `wss://loopback.bigbrotr.test` (no `test-dial`; [collect.md#dial-guard](collect.md#dial-guard)).

Release: v0.3.

<a id="supply-chain"></a>
## Supply chain and releases

- Exact dependency versions in one list; a new dependency needs a `DECISIONS.md` row ([code.md#dependencies](code.md#dependencies)). Few dependencies in the hot path; no `nostr-sdk`; verification on `sha2` and `secp256k1` directly, with no library cache (RUSTSEC-2026-0224).
- `cargo audit` on every push to `dev` (T2). An advisory opens an issue at once.
- `unsafe_code = "forbid"` in the workspace.
- Engine users have least privilege: `collect` SELECT and INSERT on `bigbrotr`, never a delete (a crash between two chain steps is repaired from the epoch journal, [flow.md#epoch](flow.md#epoch)); `census` INSERT only on its tables; `reader` and `reader_public` SELECT only, under their profiles; `canon_loader` SELECT on `bigbrotr.relay_canon` only, from inside the ClickHouse container only; `admin` only for `migrate`, `maintain` and restore.
- The release workflow is the only place that builds release artefacts, from a commit whose T2 run is green, without `test-dial`. A build runs the code of every dependency (build scripts and macros), so the jobs that build have a token that only reads; one other job, which compiles nothing, publishes and signs. Its actions are pinned by commit. Test: `release::release_jobs`.
- Each release attaches `SHA256SUMS`, and `bigbrotr upgrade` checks `compose.yaml` against it; from v0.7 every binary, `compose.yaml` and the image also carry an SBOM (SPDX JSON) and a build provenance attestation (GitHub artifact attestations, Sigstore), verifiable with `gh attestation verify` ([deploy.md#signed-releases](deploy.md#signed-releases)).
- From v1.0, the one exception to "no patch releases" is a serious security or data-loss defect ([deploy.md#upgrade](deploy.md#upgrade)).

Release: v0.1 (pins, audit); v0.3 (`SHA256SUMS`, checked by `upgrade`); v0.7 (SBOM, attestations).

<a id="operator"></a>
## Careless operator

| Mistake | What stops it |
|---|---|
| Publishes the serve port to the network by mistake | every request needs a token in `private` mode, every operator resource in `public` mode; the address of the caller grants nothing ([Access modes](#public-mode)) |
| Deletes the tokens file | `serve` refuses to start; `init --secrets` writes a new `ops` token |
| Leaves a tokens or key file readable by others | the role refuses to start (exit 2) |
| Puts a secret in an environment value, `.env` or the TOML | `config check` reports it; secrets are read only from files |
| Uses the identity key or the `key_file` key as the probe key | `config check` error (exit 2): the separation rule of [Secrets and keys](#secrets) |
| Loses the `identity_key` | `init`, `key new` and `doctor` name it as the one file to copy off the host; a lost key means a new name on every relay, not lost data |
| Turns on publishing or AUTH without the key file | configuration error (exit 2) that names `bigbrotr key new identity` (an installation made by `init` already has it): nothing is published or signed by mistake |
| Points the backup at the data disk | `backup run` and `doctor` refuse a `file://` target on the same file system as the ClickHouse data (exit 2) |
| Points two installations at one backup target, or restores a copy beside a machine that still runs | the target names its installation, by a random id with no key and no name; another one is refused before it writes, until a person runs `backup run --take-over` ([deploy.md#target-owner](deploy.md#target-owner)) |
| Trusts a backup that is damaged | `backup list` and `status backup` say what is proven and what is not; `restore` reads every file of what it brings back against its checksum before ClickHouse gets it ([deploy.md#files-first](deploy.md#files-first)), and names each month that it could not bring back ([deploy.md#proofs](deploy.md#proofs), [deploy.md#damaged-backup](deploy.md#damaged-backup)) |
| Upgrades with no backup | `upgrade` asks for confirmation without a target; with a target, `migrate` refuses a migration without the `pre-<version>` backup unless `--no-backup` |
| Removes a kind from the file | the file never deletes: `config check` prints the `prune` command; `prune` shows what it would delete and asks ([config.md#prune-keep](config.md#prune-keep)) |
| Runs `public` without TLS | a warning at start and in `doctor` |
| Runs two `collect` on one database | the second exits on the PostgreSQL advisory lock ([collect.md](collect.md)) |
| Sets no alert target or no backup target | the `setup` line of `status` and `doctor` names each gap with the command that closes it; a gap never sets the verdict, so a real warning is not hidden behind it ([deploy.md#setup-gaps](deploy.md#setup-gaps)) |
| Turns on the `proxy` profile without `BIGBROTR_DOMAIN` | `config check` exit 2; Compose itself still runs, because the variable is optional in `compose.yaml` |
| Changes `pg_bigbrotr` and expects the engine to follow | the file alone changes nothing on an existing data folder; `doctor` names the failed login, and [deploy.md#secrets](deploy.md#secrets) gives the one command |
| Puts an alert URL in `bigbrotr.toml` | there is no such key: `config check` names the unknown key and the secret file that takes the URL (exit 2) |

Release: v0.3; key rows v0.5; serve rows v0.6.

<a id="exit-tests"></a>
## What each stage must pass

The security row of each exit table in [../EXIT.md](../EXIT.md) runs these tests: the row "Security exit tests" of [v0.1](../EXIT.md#v0.1), [v0.2](../EXIT.md#v0.2), [v0.3](../EXIT.md#v0.3), [v0.4](../EXIT.md#v0.4), [v0.5](../EXIT.md#v0.5), [v0.6](../EXIT.md#v0.6), [v0.7](../EXIT.md#v0.7), [v0.9](../EXIT.md#v0.9) and [v0.10](../EXIT.md#v0.10), all fast checks in `tools/gate full`; v0.8 adds no security test. Each test passes or fails by its own assertion; [../EXIT.md](../EXIT.md) holds every other pass value, and this file keeps no copy.

| Stage | Security exit tests |
|---|---|
| v0.1 | dial guard vectors (with the additions above); release image refuses `wss://127.0.0.1` and `wss://loopback.bigbrotr.test`; differential verification test; fuzz targets `event_parse`, `relay_msg`, `url_canonical` in the nightly job with no open crash; `logs_hold_no_relay_bytes`; lints and `unsafe_code = "forbid"`; `cargo audit` clean |
| v0.2 | replay hostile modes `Flood`, `Huge`, `BadSigs`, `ForgedCopy`, `Slow`, `SameSecond`, `Advertise`, `AdvertisePopular`, `Malformed`, `NoPong`, `HideFromSet`, `EmptyAnswer` (spot checks), `Refuse`, `DropWhenUnread`, `IgnoreUntil`, `DepthLimit`; `spot::restricted_never_sampled` (anonymous sessions; the authenticated case at v0.5); load test row 5; `neg_msg` fuzz target |
| v0.3 | URL rules v1 vectors; `reader_cannot_write`, `reader_cannot_raise_limits`, `reader_limits_never_break`; `terminal_output_is_inert`, `csv_cells_are_not_formulas`; `key_file_rules` for engine secrets, backup credentials, alert URLs and the `identity_key`; `key_file_format`; `secrets_readable_under_compose`; container settings check; `user_agent_is_fixed`; `notify_has_no_relay_bytes`, `notify_has_no_secrets`, `alert_urls_never_printed`; `no_other_outbound` on a run of at most one hour (the 7-day form is a v1.0 row); `backup_has_no_keys`; `s3_credentials_not_in_query_log`; `upgrade_checks_sha256sums`; `canon_loader_local_only`; `presence::restricted_is_unknown`; census and maintain markers in `logs_hold_no_relay_bytes`; the flood test past the history guard; fuzz target `nip19` (every event reference form) |
| v0.4 | `budget_refuses_before_running` in the query core; fuzz targets `filter_json` (the NIP-01 filter of `query`) and `cursor` |
| v0.5 | NIP-11 fetch and redirects through the guard; overlay names never resolved; replay mode `CatchAll`; `key_file_format` and `key_file_rules` for the `probe_key`, `probe_key_is_not_identity_key`; `secrets_not_logged` with keys; `nip11_doc` fuzz target |
| v0.6 | `private_requires_token`, `gateway_address_is_not_trusted`, `xff_ignored_from_edge_gateway`, `public_hides_operator_resources`, `public_hides_secret_paths`, `cookie_survives_restart`, `key_file_rules` for `ch_reader_public` and `serve_cookie_key`, trusted-proxy tests, `public_serves_the_record`, `quota_counts_rows`; `hostile_content_is_inert`, CSP; read-load and public-load tests; `secrets_not_logged` with tokens; fuzz target `http_filter` |
| v0.7 | SBOM and attestations on every artefact, verified by a script on the release; the independent review of every critical mechanism of [code.md#critical](code.md#critical) outside the record path; every row of the threat model has its test; no open fuzz crash, no open advisory |
| v0.9 | archive relay limits and `relay_client_msg` fuzz target; search refusal over budget; `own_events_not_writable` (an `EVENT` signed by the identity key is refused like any other: own events enter only from the signing roles) |
| v0.10 | `nip85::derivation_vectors`; `key_file_rules` and `key_file_format` for `nip85_key`; `probe_key_is_not_identity_key` with `nip85_key` and the derived service keys; `nip85_derived_not_logged`; `secrets_readable_under_compose` with `nip85_key` mounted only into maintain |
| v1.0 | the security review of the whole: every row of the threat model with its test passing, every stage's tests of this table passing on the v1.0 build, no open fuzz crash, no open advisory ([../EXIT.md#v1.0](../EXIT.md#v1.0)) |

The independent review of the record path (chain, verification, dedupe, URL identity, backup, restore) is row 13 of the v1.0 exit ([../EXIT.md#v1.0](../EXIT.md#v1.0)).

Release: as in the table.
