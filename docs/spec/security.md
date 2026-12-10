<a id="security"></a>
# Security

Security is a lane with exit tests at every release. Every byte from outside is hostile: events, relay messages, NIP-11 documents, NIP-77 messages, URLs, dates, HTTP requests. This file is the threat model: who can attack what, the rule that stops it, and the test that proves the rule. Where another file holds the rule in full, this file links to it and adds only the test and what is missing.

<a id="scope"></a>
## What is protected

| Asset | Why it matters |
|---|---|
| The integrity of the record | a forged event or a false sighting is a false fact in an archive whose value is evidence; arrival times cannot be fetched again |
| The resources of the host | collection shares CPU, memory and disk with reads, jobs and imports; a stalled writer loses live arrival times |
| The operator's network | relay URLs come from strangers; a URL must never reach the engines or the local network |
| Secrets and keys | engine passwords, API tokens, the NIP-66 monitor key, the probe key, the AUTH key |
| The reader's browser | event content and NIP-11 text are written by strangers |
| The supply chain | dependencies and release artefacts run with the operator's data |

Release: v0.1.

Decides: R-56 (assets of the threat model).

<a id="threat-model"></a>
## Threat model

| Attacker | Can try to | Rule | Test | Release |
|---|---|---|---|---|
| Hostile relay | send forged events or forged copies of real events | verification chain: id recomputed always; full signature check for a new id; 8-byte fingerprint of the verified signature for a copy, full check when it differs; no row on failure ([collect.md](collect.md)); only `admit` builds `Admitted` ([code.md](code.md#admitted)) | differential test against the `nostr` crate; replay modes `BadSigs`, `ForgedCopy`; load test row 5 | v0.1, v0.2 |
| Hostile relay | crash or block a parser with malformed or huge input | size limit on every input ([Input limits](#input-limits)); strict parser with the closed reject list (R-26); no `panic`, no `unwrap` on outside bytes (lints) | fuzz targets every night ([code.md](code.md#fuzz)); replay modes `Huge`, `Malformed` | v0.1 |
| Hostile relay | starve other relays or the writer (floods, hostile dates, slow sockets, dead sockets) | per-relay limits, byte permits, cold-part quotas, silence timeout, keepalive ping every 60 s with two misses closing the socket, disconnect above 1% invalid ([flow.md](flow.md), [collect.md](collect.md)) | replay modes `Flood`, `Slow`, `SameSecond`, `NoPong`, `BadSigs`; load test row 5 | v0.2 |
| Hostile relay | claim coverage it does not have (NIP-77 announcements without bodies) | a `neg` sighting means "announced"; 20 random announced ids fetched per session; not served: session `violation`; at most 1 M wanted ids per relay ([collect.md](collect.md)) | replay modes `Advertise`, `AdvertisePopular` | v0.2 |
| Hostile relay operator | multiply itself with generated paths on one host | the alias test, a cap of new candidates per host per day, one pace per resolved address ([census.md](census.md#alias-test)) | replay mode `CatchAll` | v0.4 |
| Hostile URL (in an event, a NIP-11, a directory, a redirect) | make BigBrotr connect to loopback, the engines, the LAN or a reserved range | URL rules and the dial guard ([Dial guard](#dial-guard)) | the guard vectors; replay mode `Rebind`; release image refuses `wss://127.0.0.1` | v0.1 |
| Hostile event author | inject script or tracking into the web interface; terminal escapes into logs | escaped output, no remote requests, CSP ([Output](#output)); no Nostr bytes in logs ([Logs](#logs)) | hostile-content page test; `logs_hold_no_relay_bytes` | v0.1, v0.3 |
| Hostile event author | fill the store with absurd dates or huge events | one global event size limit; overflow partitions and the future rule ([data.md](data.md)); spam is data for an observatory, and `lean` covers large kinds | integration tests on the overflow partitions | v0.2 |
| Hostile reader of the API or the web | exhaust CPU, memory or disk with heavy requests; slow the writer | budget per request, refusal before work (422), reader limits and CPU share, quotas per token and per address ([Hostile reader](#hostile-reader)) | read-load and public-load tests ([code.md](code.md#load-test)); integration tests of 422 and 429 | v0.3, v0.4 |
| Hostile reader | write through SQL or reach operator data | `reader` is read-only; operator resources need a token outside loopback; `/metrics` and the SQL port are never on the public listener ([Public mode](#public-mode)) | `reader_cannot_write`; `/v1/status` gives 401 in public mode | v0.3, v0.4 |
| Hostile client behind or around a proxy | spoof its address to escape the per-address limit | forwarded headers only from `trusted_proxies` ([Public mode](#public-mode)) | trusted-proxy tests | v0.4 |
| Compromised dependency | forge verification, leak data, run code at build time | few pinned dependencies, own verification, `cargo audit`, SBOM, attestations, least-privilege containers and engine users ([Supply chain](#supply-chain)) | T2 `cargo audit`; release workflow checks | v0.1, v0.5 |
| Careless operator | open the instance to the network, leak a key, delete data by a typo | safe defaults and refusals ([Careless operator](#operator)) | refusal tests; `config check` tests | v0.3 |

Release: v0.1 onward, as in the table.

Decides: R-56.

<a id="input-limits"></a>
## Input limits

| Input | Limit (start value) | Over the limit | Where the rule lives |
|---|---|---|---|
| WebSocket message from a relay | 512 KiB; 2 MiB inside a NIP-77 session | request closed, gap marker, reconnect | [flow.md](flow.md) |
| Event | one global size limit, `max_event_size`, 512 KiB (start value) | rejected with reason `too_large`, counted per relay | [config.md](config.md#event-size), [collect.md](collect.md) |
| Event JSON | strict: valid UTF-8, no duplicate key, seven fields with the right types and forms | rejected with its reason; an unknown extra key is dropped and counted | [collect.md](collect.md) |
| Invalid share per relay | more than 1% invalid ids or signatures | disconnect, wait from 15 min; the state does not change | [collect.md](collect.md) |
| Live rate per relay | 500 events/s, burst 5,000 | the actor stops reading; TCP slows the relay | [flow.md](flow.md) |
| Silence inside a request | 30 s | gap marker; permit returned | [collect.md](collect.md) |
| Keepalive | ping every 60 s; two missed answers | socket closed | [collect.md](collect.md) |
| NIP-77 announced ids without body | 1 M per relay | the relay loses its NIP-77 credit | [collect.md](collect.md) |
| NIP-11 document | 1 MiB | check `fail`, nothing stored past the limit | [census.md](census.md#checks) |
| Relay URL | 2,048 characters, URL rules v1 | rejected | [census.md](census.md#url-rules) |
| HTTP request line and headers | 8 KiB URL, 16 KiB headers; header read timeout 10 s (start values) | 414, 431, or connection closed | this file |
| POST body | 64 KiB | `413 body-too-large` | [api.md](api.md#errors) |
| Filter lists | 1,000 values per list (start value); `limit` at most 500 | `400 invalid-filter` | this file; `limit` in [api.md](api.md#pagination) |
| Cursor | at most 512 bytes after decoding (start value); the filter hash must match | `400 cursor-filter-mismatch` or `400 invalid-filter` | this file; hash in [api.md](api.md#pagination) |
| Archive relay frames (v0.7) | 20 subscriptions per connection, 8 connections per client address ([api.md](api.md#archive-relay)); 128 KiB per client message, 1 MiB send buffer (start values, this file) | `CLOSED`, `NOTICE` or close | [api.md](api.md#archive-relay) |

Every parser of outside bytes has a fuzz target that runs every night ([code.md](code.md#fuzz)). A crash becomes an issue with the minimized input and then a unit test.

Release: v0.1; HTTP limits v0.3; relay frames v0.7.

Decides: R-50, R-26 (the reject list is the parser contract).

<a id="dial-guard"></a>
## Dial guard

Threat: a relay URL, a NIP-11 redirect or a DNS answer makes a socket of `collect` or `census` reach loopback, the engines, the local network or a reserved range (server-side request forgery). The ClickHouse HTTP port on the same host is the obvious target.

Rule: every connection to a relay and every HTTP request for NIP-11 or a directory goes through one function, `net::dial`, whose rules, address table and test vectors are in [census.md](census.md#dial-guard); [collect.md](collect.md#dial-guard) adds the rules of a relay socket (no redirect on the upgrade, certificate check). The URL rules reject literal special addresses and `localhost` before a URL enters the registry ([census.md](census.md#url-rules)). A mention is not permission to dial: only `active` relays and validation attempts are dialled.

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

Also covered, by the rules of [census.md](census.md#dial-guard): numeric host forms (`2130706433`, `0x7f.0.0.1`, `0177.0.0.1`, `127.1`), IPv6 zone ids, `fec0::/10` and `3fff::/20`, the addresses of the engine endpoints, and the final answers after a CNAME chain. A name with any blocked answer is refused.

Release: v0.1 (collect); v0.3 (URL rules v1, registry); v0.4 (census, NIP-11 redirects, Tor).

Decides: R-51.

<a id="output"></a>
## Output

Threat: event content, tags, profile names, NIP-11 fields and relay URLs are written by strangers. In a browser they can carry script, tracking images, misleading links and Unicode tricks; in a CSV they can carry spreadsheet formulas.

Rules:

- Templates auto-escape every value (`askama`). No template marks outside data as safe. Event content is plain text, always.
- Links are shown as text and never made clickable or fetched. No remote image, avatar, font or script: the avatar is generated from the pubkey. NIP-05 is shown as written and never fetched. The page never sends a request to another host.
- Content over 4 KB is cut, with "show all" on its own URL. The signed event and NIP-11 documents are shown as escaped JSON text.
- Bidirectional and invisible Unicode controls (U+202A to U+202E, U+2066 to U+2069, U+200B to U+200F) in names and URLs are shown as visible escapes.
- Headers on every HTML response: `Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`.
- JSON responses are `application/json` with `nosniff`; an error echoes input only as a JSON string cut at 256 characters.
- CSV export: a cell that starts with `=`, `+`, `-`, `@`, tab or carriage return gets a leading `'`.

Tests:

- `hostile_content_is_inert`: a fixture event with `<script>`, `"><img src=x onerror=…>`, `javascript:` links, a remote image URL, U+202E, a 1 MB content and a kind 0 with HTML in `name`; the rendered event, author and relay pages contain no unescaped tag, no attribute from the content, no external URL in `src` or `href`, and the CSP header.
- `csv_cells_are_not_formulas`: relay software `=HYPERLINK(…)` comes out with a leading `'`.
- The demo snapshot is checked at each release with an HTML validator and the accessibility check ([web.md](web.md)).

Release: v0.3.

Decides: R-52 (output), C-WEB-11.

<a id="logs"></a>
## Logs

Threat: a log line that holds relay bytes can carry terminal escapes, control characters, secrets that users pasted in events, or illegal content; logs are copied into issues and support threads.

Rule: no Nostr bytes in logs: no content, tags, relay URL, NIP-11 field, `NOTICE` or `CLOSED` text. A relay is its `RelayId`. The log helpers accept ids and counts, not relay strings ([code.md](code.md#logs)). Secrets never enter logs: tokens are logged by name, keys by public key.

Test: `logs_hold_no_relay_bytes` runs the replay server with marker strings in content, tags, URLs, NIP-11 documents, `NOTICE` and `CLOSED` reasons, captures the logs of `collect` and `census`, and fails if a marker appears. `secrets_not_logged` starts `serve` with a known token and the census with a known key file and greps the logs for both.

Release: v0.1; census markers v0.4.

Decides: R-52 (logs).

<a id="hostile-reader"></a>
## Hostile reader

Threat: a script, an agent or a stranger sends requests that read billions of rows, hold many connections, or slow the writer that shares the machine.

Rules:

- Budget per request (rows, time, memory), compared with an estimate before the query runs; over budget: `422` with the fields to add. ClickHouse enforces the same values as hard limits ([api.md](api.md#budget)).
- The ClickHouse user `reader` is read-only (`readonly = 2`), has fixed memory and threads per query, at most 16 concurrent queries, and the `reads` workload, which gets at most half of the CPU slots ([flow.md](flow.md#reader-limits), [api.md](api.md#sql-limits)). `serve`, the CLI reads and SQL users all run as `reader`.
- Feeds and active authors read lookup and statistics tables; no API path scans the record ([api.md](api.md#read-paths)).
- Quotas in rows read per minute: per token when the tokens file sets one; per client address for anonymous requests in `public` mode; at most 4 requests at once per address in `public` mode ([api.md](api.md#access)).
- HTTP timeouts: header read 10 s, idle keep-alive 60 s; at most 1,024 open connections per `serve` (start value).
- The MCP `sql` tool runs only over stdio with a token, as `reader` ([api.md](api.md#mcp)).

Tests: `budget_refuses_before_running` (a scan filter gets 422 and ClickHouse shows no started query); `reader_cannot_write` (INSERT, ALTER, DROP, CREATE as `reader` fail); `reader_cannot_raise_limits` (SET of memory, threads or workload fails); `quota_counts_rows` (429 after the token's rows); the read-load and public-load tests ([code.md](code.md#load-test)).

Release: v0.3; per-address quotas v0.4; MCP v0.7.

Decides: R-53, R-27.

<a id="public-mode"></a>
## Public mode and trusted proxies

Threat: an operator publishes a dashboard; strangers try to reach operator data, to escape limits by spoofing their address, or to read what the instance should not serve.

Rules ([api.md](api.md#access), [config.md](config.md#serve)):

- `public` serves the read-only API and the public web pages to anonymous requests. Never public: `/v1/status`, `/v1/config`, the status and configuration pages, SQL, the MCP `sql` tool, `/metrics`. A valid token gives the operator view.
- `/metrics`, `/healthz` and `/readyz` listen on a separate port on the internal network only. ClickHouse and PostgreSQL publish no port ([deploy.md](deploy.md#hardening)).
- The client address is the TCP peer. Only when the peer is in `trusted_proxies` (empty by default) does `serve` read `X-Forwarded-For` or `Forwarded`, and it takes the rightmost address that is not a trusted proxy. The per-address key is the IPv4 address or the IPv6 /64.
- In `loopback` mode `serve` answers only peers on this machine, so a port published to the network by mistake gives strangers nothing ([api.md](api.md#access)).
- In `public` mode an event marked deleted (NIP-09) or expired (NIP-40) is served without content, tags and signature, as the archive relay does.
- CORS is off unless `allowed_origins` names an origin. The browser session cookie is `HttpOnly`, `SameSite=Strict` and `Secure` behind TLS; the only POST routes are `/login` and `/logout`.
- TLS is the job of a reverse proxy; `serve` warns at start when it listens on plain HTTP outside loopback.

Tests: `public_hides_operator_resources` (anonymous `/v1/status`, `/v1/config`, `/status`, `/config` give 401; `/metrics` is not routed on the main port); `xff_ignored_from_untrusted_peer` (a spoofed header from a non-proxy peer does not change the rate-limit key); `xff_used_from_trusted_proxy` (the rightmost untrusted address is the key; a client-supplied left part is ignored); `loopback_refuses_remote_peer`; `public_withholds_deleted_content`; the public-load test.

Release: v0.4 (`loopback` peer rule v0.3).

Decides: R-54, C-OUT-4.

<a id="secrets"></a>
## Secrets and keys

| Secret | Who reads it | Where it lives | Rules |
|---|---|---|---|
| Engine passwords (`ch_admin`, `ch_collect`, `ch_census`, `ch_reader`, `pg_bigbrotr`) | each role only its own | files with fixed names in `BIGBROTR_SECRETS_DIR` (Docker secrets in Compose) ([deploy.md](deploy.md#secrets)) | never in environment values or in `bigbrotr.toml`; `init` writes them with mode 600 ([deploy.md](deploy.md#secrets)) |
| API tokens | `serve` | the file named by `BIGBROTR_TOKENS_FILE` | refused when readable by group or others; compared in constant time; logged by name only |
| NIP-66 monitor key | `census` only | `BIGBROTR_MONITOR_KEY_FILE`, in `compose.override.yaml` only | publishing needs the key and `enabled = true`; never in the automatic backup ([nip66.md](nip66.md)) |
| Probe key | `census` only | `BIGBROTR_PROBE_KEY_FILE` | one per installation, separate from the monitor key; PostgreSQL keeps only the public key ([census.md](census.md#write-probe)) |
| AUTH key | `collect` only | `BIGBROTR_AUTH_KEY_FILE` | used only to answer NIP-42 after a refused read; never publishes; never the monitor or probe key ([collect.md](collect.md)) |
| Backup credentials | `maintain`, CLI | `backup_credentials` in `BIGBROTR_SECRETS_DIR` | never in the backup URL ([deploy.md](deploy.md#backup)) |

Key file loading, for every secret file (passwords, keys, tokens, credentials): a regular file (not a FIFO, socket or device), owned by the running user, not readable by group or others (mode 0400 or 0600), at most 4 KiB read. Anything else stops the role with exit 2 and the reason. The configuration page, `/v1/config`, `config check`, exports and backups never show or copy a secret. After a restore from backup, NIP-66 publishing stays off until the operator turns it on again, so no event is signed with a `created_at` older than one already published.

Tests: `key_file_rules` (group-readable, FIFO, oversized and missing files refused with exit 2); `keys_are_distinct` (the same key in two roles is a `config check` error); `config_view_has_no_secrets`; `backup_has_no_keys`.

Release: v0.3 (engine secrets, tokens); v0.4 (monitor, probe and AUTH keys).

Decides: R-36 (probe key separate from the publication key), R-39 (dedicated AUTH key).

<a id="containers"></a>
## Containers

The rules are in [deploy.md](deploy.md#hardening): BigBrotr containers run as user 10001, with a read-only root file system, a small `/tmp` tmpfs, all capabilities dropped and `no-new-privileges`; images pinned by digest; a memory limit per service; each service gets only its own secrets; engines publish no port; the systemd unit drops every capability. The image holds the static binary and CA certificates only: no shell, no package manager, no curl.

Test: a CI job starts the release `compose.yaml` and checks these settings on the running containers (`docker inspect`: user, read-only root, capabilities, security options, published ports). The release image refuses `wss://127.0.0.1` (no `test-dial`).

Release: v0.3.

Decides: R-55 (containers).

<a id="supply-chain"></a>
## Supply chain and releases

- Exact dependency versions in one list; a new dependency needs a `DECISIONS.md` row ([code.md](code.md#dependencies)). Few dependencies in the hot path; no `nostr-sdk`; verification on `sha2` and `secp256k1` directly, with no library cache (RUSTSEC-2026-0224).
- `cargo audit` on every push to `dev` (T2). An advisory opens an issue at once.
- `unsafe_code = "forbid"` in the workspace.
- Engine users have least privilege: `collect` SELECT and INSERT on `bigbrotr`; `census` INSERT only on its tables; `reader` SELECT only; `admin` only for `migrate`, `maintain` and restore.
- The release workflow is the only place that builds release artefacts, from a commit whose T2 run is green, without `test-dial`.
- Each release attaches `SHA256SUMS`; from v0.5 every binary and the image also carry an SBOM (SPDX JSON) and a build provenance attestation (GitHub artifact attestations, Sigstore), verifiable with `gh attestation verify` ([deploy.md](deploy.md#signed-releases)).
- After the first installable release, the one exception to "no patch releases" is a serious security or data-loss defect ([product.md#releases](product.md#releases)).

Release: v0.1 (pins, audit); v0.3 (`SHA256SUMS`); v0.5 (SBOM, attestations).

Decides: R-55 (signed releases with a list of dependencies), R-21, R-45 (security exception).

<a id="operator"></a>
## Careless operator

| Mistake | What stops it |
|---|---|
| Publishes the port to the network in `loopback` mode | `serve` answers only peers on this machine ([api.md](api.md#access)) |
| Sets `token` mode without tokens | `serve` refuses to start |
| Leaves a tokens or key file readable by others | the role refuses to start (exit 2) |
| Puts a secret in an environment value or the TOML | `config check` reports it; secrets are read only from files |
| Mounts a NIP-66 key and forgets `enabled`, or the reverse | configuration error (exit 2): nothing is published by mistake |
| Removes a kind from the file | the file never deletes: `config check` prints the `prune` command; `prune` shows what it would delete and asks ([config.md](config.md#prune-keep)) |
| Runs plain HTTP outside loopback | a warning at start and in `doctor` |
| Runs two `collect` on one database | the second exits on the PostgreSQL advisory lock ([collect.md](collect.md)) |

Release: v0.3; `prune` v0.4.

Decides: R-14 (no deletion by a typo), R-07.

<a id="exit-tests"></a>
## What each release must pass

| Release | Security exit tests |
|---|---|
| v0.1 | dial guard vectors (with the additions above); release image refuses `wss://127.0.0.1`; differential verification test; fuzz targets `event_parse`, `relay_msg`, `url_canonical` in the nightly job with no open crash; `logs_hold_no_relay_bytes`; lints and `unsafe_code = "forbid"`; `cargo audit` clean |
| v0.2 | replay hostile modes `Flood`, `Huge`, `BadSigs`, `ForgedCopy`, `Slow`, `SameSecond`, `Advertise`, `AdvertisePopular`, `Malformed`, `NoPong`; load test row 5; `neg_msg` fuzz target |
| v0.3 | URL rules v1 vectors; `reader_cannot_write`, `reader_cannot_raise_limits`; `budget_refuses_before_running`; `loopback_refuses_remote_peer`; token mode refusal; `hostile_content_is_inert`, CSP, `csv_cells_are_not_formulas`; `key_file_rules` for tokens; container settings check; read-load test; fuzz targets `http_filter`, `cursor`, `nip19` |
| v0.4 | `public_hides_operator_resources`, `public_hides_secret_paths`, trusted-proxy tests, `public_withholds_deleted_content`, public-load test; NIP-11 fetch and redirects through the guard; overlay names never resolved; replay mode `CatchAll`; `keys_are_distinct`, `key_file_rules` for the three keys, `backup_has_no_keys`; `nip11_doc` fuzz target |
| v0.5 | SBOM and attestations on every artefact, verified by a script on the release; the independent review of every mechanism of [code.md](code.md#critical); no open fuzz crash, no open advisory |
| v0.7 | archive relay limits and `relay_client_msg` fuzz target; MCP `sql` refused without a token; search refusal over budget |

Release: as in the table.

Decides: R-50, R-51, R-52, R-53, R-54, R-55, R-56.
