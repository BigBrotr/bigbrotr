# Census: relays, discovery and measurement

The census finds relays, decides what a relay is, measures each relay and each host, and keeps every result. It runs as the `census` role of the one binary (`bigbrotr census`, crate `census`). It never writes events to the record. It writes the relay registry and its candidates to PostgreSQL, and measurements to ClickHouse. The `collect` role reads the registry and connects only to `active` relays. Publication of measurements as NIP-66 events is optional and is specified in [nip66.md](nip66.md).

Numbers marked (measured) come from the Python corpus (`/work/archive/bigbrotr-python-2026`, 2026-03-15 to 2026-06-15) unless the line names another source.

<a id="overview"></a>
## Overview

| Part | Release |
|---|---|
| URL rules v1, the registry, seeds, `relay add` / `block` / `unblock`, validation of candidates, the dial guard, import of the Python corpus with its alias map | v0.3 |
| Discovery from the record, the live alias test, the checks, health and the full life cycle, the canary, the write probe, NIP-66 publication, Tor | v0.4 |
| I2P and Lokinet | later row (trigger: a relay population on these networks, see [networks](#networks)) |

```mermaid
flowchart LR
  S[sources] --> N[URL rules v1]
  N --> C[candidate table]
  C --> V[validation]
  V -->|catch-all host| A[alias test]
  A -->|alias| AL[relay: alias]
  A -->|separate| R[relay: active]
  V -->|routes by path| R
  R --> K[checks every round]
  K --> CH[(ClickHouse: checks, docs, certs, ip_info)]
  K --> P[nip66 publisher, optional]
  R --> COL[collect connects]
```

The registry decides who is contacted. A mention in an event is never a permission to connect: each URL goes through the URL rules, the candidate queue and validation.

Why the census exists in this form: in the corpus, 19,286 relay URLs are 1,969 host names (measured), and most URLs are copies of one relay under many paths. Without the alias rule a product syncs one relay many times and counts it as many relays.

Release: v0.3 (registry), v0.4 (census).
Decides: R-30, R-32, R-38.

<a id="sources"></a>
## Where URLs come from

| Source | `source` value | What it reads | Level the kind needs | When |
|---|---|---|---|---|
| NIP-65 | `event` | `r` tags of kind 10002 | `full` or `lean` | every 10 min over the current insert day, and once when the insert day closes |
| Old contacts | `event` | the JSON relay map in the content of kind 3 | `full` | same |
| Other monitors | `nip66` | `d` tags of kind 30166 from any author | `full` or `lean` | same |
| Links in events | `event` | each tag value of any other kind that is a valid `ws://` or `wss://` URL (covers NIP-51 lists and `e`/`p`/`a` relay hints) | `full` or `lean` | once per insert day, in the job of that insert day |
| Seed | `seed` | `config/seeds.txt`, shipped in the binary | none | first start and each upgrade |
| User | `operator` | `bigbrotr relay add URL` or `--file` | none | by hand |
| External directory | `directory:<name>` | an HTTP API that returns URLs | none | off by default; daily when configured |

Rules:

- **Insert day, never `created_at`.** Discovery selects source events by insert day (`ins`), so an old event imported today is read today. The position is a job row in PostgreSQL (`job`: name `discover:<source>`, last insert day, last pass time). The per-insert-day job that builds the statistics also runs the "links in events" pass ([statistics.md](statistics.md)).
- **Cap per source event:** at most 100 URLs from one event (start value). An event with 10,000 `r` tags gives its first 100. The cap is counted (`bb_census_discover_capped_total`).
- **Cap per host per day:** at most 50 new candidates per host name per UTC day (start value). URLs over the cap are dropped and counted (`bb_census_discover_host_capped_total`; no host label, the hosts show in `census discover --dry-run`). A real path that is dropped comes back at its next mention. Why: one spammer who publishes random paths on a real host must not fill the queue.
- **Known URLs are skipped.** A URL already in the registry or in the candidate table only updates `last_mentioned_at` of that row.
- **Own small subscription.** When kinds 10002 and 30166 are both stored at `meta` or `skip`, or are not collected, the census opens one live subscription for kinds 10002 and 30166 on at most 20 `active` relays (the ones with the most up rounds), reads the URLs and drops the events. It is a few tens of KB/s (estimate). `config check` reports when this subscription is on and why.
- **External directories** are off by default. Each one is a TOML entry `{ name, url, path }` in `[census] directories`; `path` is a JSON path to the URL list. One HTTP GET per day, through the dial guard. Why off: a third-party service can change its format or disappear, and the Nostr sources already cover the same relays.
- **Seeds.** `config/seeds.txt` holds the relays that answered in a test census run in CI at release time, one canonical URL per line, ordered by up rounds (about 1,800 lines, estimate). Seeds enter as candidates with `source = seed` and are validated at once, by the role that validates ([validation](#validation)), at its first start and at its first start after an upgrade. A seed URL that is already a relay or a candidate is skipped.
- **Excluded URLs.** Placeholder relays of an import (`network = import`, [data.md](data.md)) are never candidates, never measured, never published, never counted as relays. From v0.7 the instance's own archive relay URL (from `[serve]`) is never a candidate.
- **Discovery provenance.** Each registry row keeps `discovered_at`, `discovered_source` and `discovered_from` (the id of the first source event, empty for seed, operator and directory). No later job can rebuild these facts.

Example: a pass that writes nothing.

```
$ bigbrotr census discover --dry-run --since 24h
discovery pass over rows inserted 2026-12-08 14:00 → 2026-12-09 14:00 UTC
  source              events read   urls found   distinct
  nip65 (10002)            41,207      388,912      9,114
  kind 3 content            2,016       21,544      1,903
  nip66 (30166)            34,880       34,880      1,977
  links in tags           611,402       73,018      3,446
  after URL rules v1                                11,602
  rejected                                           1,388
    private or reserved address 612 · bad host 401 · userinfo 97
    bad scheme 203 · invalid overlay name 75
  capped per event        2 events (kept the first 100 URLs)
  capped per host         3 hosts, 1,140 URLs dropped (bot paths)
  already known                                     11,077
  new candidates                                       525
    clearnet 503 · tor 19 · i2p 3 · loki 0
dry run: nothing written.
```

Release: v0.3 (seed, operator), v0.4 (event, nip66, directories, own subscription).
Decides: C-CEN-1, C-CEN-3, C-CEN-4, R-34.

<a id="scope"></a>
## Which relays the census measures

The census follows `[collect] relays`. There is no separate key.

- `relays = "discovered"`: the census validates candidates and measures every `active` relay of the registry, and runs the slow checks on `dormant` relays.
- `relays = [list]`: the census measures only the listed relays. Discovery still writes candidates; they wait in the queue, not validated, until the user changes to `"discovered"`.
- The URLs of a `[collect] relays` list enter the registry directly as `active` with health `unknown`. The list is the user's explicit permission.
- `alias`, `blocked` and `expired` rows are never contacted.

Release: v0.4.
Decides: C-CEN-2.

<a id="url-rules"></a>
## URL rules v1

A relay has one identity: a canonical URL and a numeric id in PostgreSQL that is never reused, not even after a restore. The rules are the canonical form of the Python predecessor, with one difference: the scheme stays as given. Each registry row stores `norm_version = 1`, so a future v2 knows which rows to convert. The rules freeze at v0.3. They live in `core::url`.

| Rule | Statement |
|---|---|
| R1 | Leading and trailing spaces removed. More than 2,048 characters: rejected. |
| R2 | Scheme and host in lower case. Allowed schemes: `ws` and `wss`. Any other scheme: rejected. |
| R3 | The scheme stays. `ws://h` and `wss://h` are two relays. `relay show` reports "same host also as wss://…". |
| R4 | Host: percent-decoded, trailing dot removed, IDN converted to punycode, IPv6 compressed and in square brackets. |
| R5 | Userinfo (`user:pass@`) present: rejected. No credential enters the registry. |
| R6 | Default port removed (443 for `wss`, 80 for `ws`). Port outside 1-65535: rejected. |
| R7 | Path: `.` and `..` segments resolved, double slashes merged, trailing slash removed. The root is the empty path. |
| R8 | Query and fragment removed. They are not part of the identity, and they often hold tokens. A relay that needs `?token=` fails validation with reason `auth-required` or `protocol`. |
| R9 | Network from the host: `.onion` → `tor`, `.i2p` → `i2p`, `.loki` → `loki`, otherwise `clearnet`. Overlay names are validated: onion v3 = 56 base32 characters, i2p `.b32` = 52 base32 characters, Lokinet = 52 characters. The network value is the NIP-66 `n` value everywhere: no translation. |
| R10 | Host that is `localhost` or a literal address in a private, loopback or reserved block (the address table of the [dial guard](#dial-guard)): rejected. A host name is checked again at each connection by the dial guard. |
| R11 | Secret path: a path segment of 32 or more hex characters, or of 40 or more characters from the base64url or base58 alphabet, sets `secret_path = true` (start value). The URL is kept and measured, but never published in a NIP-66 `d` tag and never printed in public mode. Example: `nwc.primal.net/<token>` (132 URLs in the corpus, measured). |

At publication the root is written with a slash (`wss://relay.example.com/`), see [nip66.md#layer-1](nip66.md#layer-1). The internal form has no slash.

Test vectors. Each row is a test in `core::url`. The v0.3 exit requires all of them to pass and no collision on the 19,286 URLs of the Python corpus.

| Input | Canonical form | Rule |
|---|---|---|
| `WSS://Relay.Example.COM` | `wss://relay.example.com` | R2 |
| `wss://relay.example.com/` | `wss://relay.example.com` | R7 |
| `wss://relay.example.com:443` | `wss://relay.example.com` | R6 |
| `ws://relay.example.com:80/` | `ws://relay.example.com` (a different relay from the line above) | R3, R6, R7 |
| `wss://relay.example.com:7777` | `wss://relay.example.com:7777` | non-default port stays |
| `wss://relay.example.com.` | `wss://relay.example.com` | R4 |
| `wss://relay.example.com/?token=abc#top` | `wss://relay.example.com` | R8, R7 |
| `wss://relay.example.com//nostr/./v1/` | `wss://relay.example.com/nostr/v1` | R7 |
| `wss://relay.example.com/a/../b` | `wss://relay.example.com/b` | R7 |
| `wss://bücher.example` | `wss://xn--bcher-kva.example` | R4 |
| `wss://[2a01:4f8:0:0::1]` | `wss://[2a01:4f8::1]` | R4 |
| `wss://[2001:0db8:0:0::1]:443` | rejected: reserved address (documentation) | R10 |
| `ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion` | unchanged, network `tor` | R9 |
| `ws://abc.onion` | rejected: invalid onion name | R9 |
| `wss://alice:secret@relay.example.com` | rejected: userinfo | R5 |
| `https://relay.example.com` | rejected: scheme not allowed | R2 |
| `wss://192.168.1.20:4848` | rejected: private address | R10 |
| `wss://localhost:7777` | rejected: local | R10 |
| `wss://relay.example.com:99999` | rejected: port out of range | R6 |
| `wss://nwc.example.com/4f1c8e…(64 hex)` | kept, `secret_path = true` | R11 |

```
$ bigbrotr relay normalize 'WSS://Relay.Example.COM:443//nostr/?token=abc#x' 'ws://abc.onion'
wss://relay.example.com/nostr   clearnet · R2 R6 R7 R8
✗ ws://abc.onion   rejected: onion name must be 56 base32 characters (v3)
$ echo $?
3
```

Exit code 3 means at least one URL was rejected ([cli.md](cli.md)).

Release: v0.3 (frozen).
Decides: C-CEN-5, C-CEN-6.

<a id="dial-guard"></a>
## Dial guard

Every connection that `census` or `collect` opens to a relay, and every HTTP request for NIP-11 or a directory, goes through one function, `dial`. This section is the rule of R-51; [security.md](security.md) lists it in the threat model.

1. Overlay names (`.onion`, `.i2p`, `.loki`) are never resolved. The full name goes to the SOCKS5 proxy of that network.
2. A clearnet host name is resolved once per connection (A and AAAA, with `hickory-resolver` and the host's resolver configuration). An IP literal in the URL counts as the answer. Every final answer (after any CNAME chain; a name in between is never checked) is checked against the address table. IPv4-mapped (`::ffff:a.b.c.d`) and NAT64 (`64:ff9b::/96`) addresses are checked as the embedded IPv4 address.
3. If any answer is in a blocked block, the connection is refused with reason `blocked-address` (a local decision, not a relay fault). Why all answers: a name that returns one public and one private address is a rebinding attempt.
4. The connection goes to a checked address. It never resolves again for the same connection. TLS keeps the host name for SNI and certificate checks.
5. HTTP redirects (NIP-11, directories): at most 3. Each target passes the URL rules (with `http`/`https`) and steps 1-4. A redirect from `https` to `http` is refused. A WebSocket upgrade never follows a redirect: a 3xx answer is `fail` with reason `http` and the status.
6. The check runs again at each connection: a relay whose name now points to a private address is refused even if it was public yesterday.
7. Host forms. A host written as a single integer (`2130706433`), with hex or octal parts (`0x7f.0.0.1`, `0177.0.0.1`) or with fewer than four parts (`127.1`) is parsed as an IPv4 address by the WHATWG URL rules, then checked against the table. A host with an IPv6 zone id (`[fe80::1%25eth0]`) is rejected by the URL rules ([URL rules](#url-rules)).
8. Engine endpoints. The guard also refuses the resolved addresses of the configured ClickHouse and PostgreSQL endpoints, so a relay URL never reaches an engine port, also when the engines run on public addresses.
9. No switch. The release binary has no setting to allow a blocked range. Tests that run the replay server on loopback use a build with the Cargo feature `test-dial`, which differs from a release build only in the allow list; the release build job of hosted CI checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` ([collect.md#dial-guard](collect.md#dial-guard)).

The SOCKS5 proxy address of an overlay network is infrastructure from the environment, not a relay URL; the guard does not apply to it.

Address table (blocked):

| IPv4 | IPv6 |
|---|---|
| 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.0.0.0/24, 192.0.2.0/24, 192.88.99.0/24, 192.168.0.0/16, 198.18.0.0/15, 198.51.100.0/24, 203.0.113.0/24, 224.0.0.0/4, 240.0.0.0/4, 255.255.255.255/32 | ::/128, ::1/128, 100::/64, 2001::/23, 2001:db8::/32, 2002::/16 (6to4, all of it), 3fff::/20, fc00::/7, fe80::/10, fec0::/10, ff00::/8; ::ffff:0:0/96 and 64:ff9b::/96 by their IPv4 part |

Test vectors (each a test of `dial`):

| Name resolves to | Result |
|---|---|
| 93.184.215.14 | allowed |
| 2a01:4f8::1 | allowed |
| 10.1.2.3 | refused |
| 93.184.215.14 and 127.0.0.1 | refused (one blocked answer) |
| ::ffff:192.168.1.1 | refused (mapped private) |
| 64:ff9b::a00:1 | refused (NAT64 of 10.0.0.1) |
| fe80::1 | refused |
| fec0::1 | refused (site-local) |
| 3fff::1 | refused (documentation, RFC 9637) |
| 2002:c0a8:101::1 | refused (6to4) |
| 100.64.1.1 | refused (shared address space) |
| `wss://2130706433`, `wss://0x7f.0.0.1`, `wss://0177.0.0.1`, `wss://127.1` | refused (each is 127.0.0.1) |
| `wss://[fe80::1%25eth0]` | rejected by the URL rules (zone id) |
| the resolved address of the configured ClickHouse endpoint | refused (engine endpoint) |
| 93.184.215.14, then 127.0.0.1 on a second lookup | the second lookup never happens: one resolution per connection |
| 203.0.113.45 | refused (documentation block) |
| NIP-11 at `https://a.example` redirects to `http://a.example` | refused (downgrade) |
| NIP-11 redirect chain of 4 | refused after the third redirect |
| NIP-11 redirect to `https://10.0.0.5/` | refused |
| `x.onion` with Tor off | not dialled; check status `skip`, reason `not-applicable` |

The documentation addresses (203.0.113.0/24, 2001:db8::/32) used in the examples of this spec are blocked by this table. They appear only in examples.

How the vectors run. `dial` takes the guard and the resolver as arguments. The binary passes `Guard::default()` and the `hickory-resolver` resolver, which reads `/etc/resolv.conf` and `/etc/hosts`. The vector tests pass `Guard::strict()` and a fixed table of answers per host name, in process, with no DNS server. `Guard::strict()` ignores the `test-dial` feature, so every loopback and private vector gives its refusal in every build, the `test-dial` build included; `test-dial` widens only `Guard::default()` ([collect.md#dial-guard](collect.md#dial-guard)).

Release: v0.1 (`dial`, address table, host forms, engine endpoints, and the vectors of these, used by collect); v0.4 (census, NIP-11 redirects, Tor, and their vectors: the three NIP-11 redirect rows and `x.onion`). At v0.1 collect connects to clearnet only, so an overlay URL is refused before any dial.
Decides: R-51.

<a id="relay-identity"></a>
## What a relay is

A relay is a canonical URL with its path. Two URLs on one host can be two relays (for example a haven inbox and outbox, or `lang.relays.land/<xx>`). Two URLs can also be one relay answering on any path. The second case is an **alias**: an address proved to be a copy of another relay on the same host.

What the corpus shows (measured):

| Fact | Number |
|---|---|
| Relay URLs / host names | 19,286 / 1,969 |
| URLs with a path | 17,398 |
| URLs whose last path segment is 1-3 words of a known bot word list (`yankee-ivory-whiskey`, `xenon`, …) | 16,688 (86.5%) on 746 hosts |
| Hosts with 2 or more URLs that all return one NIP-11 document | 536 of 672 (12,094 of 15,391 URLs) |
| Share of a path URL's events also on the host's main URL: bot paths | median 0.983; 69.4% of 8,916 URLs at 0.9 or more |
| Same measure between large relays on different hosts | median 0.033, p90 0.326 |
| The alias rule applied to the whole corpus | 5,232 addresses merge into 297 relays; sightings per event fall from 23.08 to 9.69 |
| Addresses the corpus cannot decide (sync periods differ) | 3,941; the live test decides them |
| If every host were one relay | about 4.0 sightings per event (3.96 on a sample of 2.6 M events of bucket 00) |
| `nos.lol` | 28 addresses, 27 of them copies |

Most aliases come from URL poisoning: bots publish random-word paths for real hosts, and hosts that answer on any path pass a plain validation. An alias is a false fact: "on 28 relays" for one relay.

Different hosts are never merged. One backend can serve several host names (`nostr.land`, `eden.nostr.land` and others reach 0.999 containment, measured) and still apply different policies per name (paid and free). The alias test stays inside one scheme, host and port.

Release: v0.3 (import map), v0.4 (live test).
Decides: R-30, C-CEN-22.

<a id="alias-test"></a>
## The alias test

Scope: a candidate URL and a reference URL with the same scheme, host and port. The reference is the root URL of that scheme, host and port if it is an `active` relay, otherwise the oldest `active` URL with the same scheme, host and port. If no `active` URL exists there, no test runs: the candidate becomes the first relay of that host.

| Step | Test | Cost | Decision |
|---|---|---|---|
| 1. Host behaviour (once per scheme, host and port; cached 30 days) | Open `<scheme>://<host>:<port>/bb-<16 random hex>`, a path that cannot exist. Send `["REQ", <sub>, {"limit":1}]`. | 1 connection | No upgrade (404 or other refusal), or no valid NIP-01 answer: the host **routes by path**. Its paths are separate relays; no further step. A valid NIP-01 answer: the host is **catch-all**; go to step 2. |
| 2. Document | NIP-11 of candidate and reference, raw sha256 (both already fetched by validation) | none | Different sha256: **separate**. Equal, or both absent: step 3. |
| 3. Content, at the same moment | On both URLs in parallel: `["REQ", <sub>, {"until": <now − 300>, "limit": 50}]`. The `until` freezes the window, so a busy relay gives the same answer twice. Also compare the access answer: an `AUTH` challenge or a `CLOSED` prefix on one URL and not on the other. | 2 REQs | Access answers differ: **separate**. Both return 10 or more events and the id sets have Jaccard overlap of 0.9 or more: **alias**. Overlap below 0.5: **separate**. Otherwise, or fewer than 10 events on either side: **inconclusive**. |
| 4. NIP-77 (only when step 3 is inconclusive and both URLs declare NIP-77) | Send the same `NEG-OPEN` for `{"since": <now − 3600>, "until": <now − 300>}` with the empty-set initial message to both | 2 short sessions | Byte-equal first replies: **alias**. Different: **separate**. |

All thresholds of steps 1-4 are start values.

Open: the thresholds of steps 1-4 (10 events, overlap 0.9 and 0.5, `until = now − 300`) and the 3,941 addresses the corpus cannot decide wait for the live alias test on real relays (R-30).

- **Inconclusive is separate.** The URL becomes a normal relay and the test runs again within 30 days. Why: a missed alias costs some duplicate sightings; a false alias hides a real relay.
- **The bot word list is a hint, not a rule.** URLs that match it are tested first in a pass, but a URL is never rejected by its pattern. The word list is a constant in `census`.
- **The target is the existing relay.** When a root URL turns out to be an alias of an older path relay, the path relay stays the target. Relay ids are never swapped.

| Error | Cases | What limits it |
|---|---|---|
| False positive (alias, but really a separate relay) | One store with a different write policy per path (`/paid` and `/free` on one database). Two empty or almost empty relays. | The access answers are compared at step 3. At least 10 events. The write probe, when on, shows policy differences at the next re-test. |
| False negative (separate, but really an alias) | Random or sampled answers; relays that answer only after AUTH; a cluster with replication lag; a rate limit on the second REQ. | `until = now − 300`; overlap threshold 0.9; inconclusive is re-tested; step 4. |
| Not a test error | Paths that carry secrets | R11 sets `secret_path`; such a URL is never published. |

Release: v0.4.
Decides: R-30, C-CEN-22.

<a id="alias-row"></a>
## What an alias row keeps

An alias is a row of the relay registry with `state = alias`.

| It keeps | It never has |
|---|---|
| canonical URL, network, host | a socket from `collect`, a history session |
| `alias_of`: the relay id of the target | checks, rounds, write probes |
| discovery provenance: `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at` | sightings: a sighting for this URL (only from an import) is written for the target |
| the latest alias test: `alias_method` (`live-v1` or `corpus-v1`), `alias_at`, and the full test row in `alias_tests` | a NIP-66 event, a place in relay counts or statistics |
| `recheck_at` | a role as canary or seed |

Every alias test writes one row to `alias_tests` in ClickHouse: candidate relay, reference relay, step reached, catch-all result, both NIP-11 sha256, event counts on both sides, overlap, access answers, verdict, method version, time.

Release: v0.3 (rows from the corpus map), v0.4.
Decides: C-CEN-22.

<a id="alias-retest"></a>
## Re-testing aliases

- **Schedule.** Steps 2-3 run again every 30 days for each alias and for each `active` path relay on a catch-all host. Step 1 runs again every 30 days for each host (start values).
- **Triggers that move the re-test forward:** the target goes `down` while the alias URL is still mentioned in fresh discovery passes; step 1 finds that the host is no longer catch-all; the NIP-11 document of the host changes.
- **Result "separate" for an alias.** The row is validated again ([validation](#validation)). If it passes, it becomes `active` with the same id. History before that moment stays with the target. The change is dated in `relay_state_log`, so an analysis can split at that time.
- **Result "alias" for an active relay.** The row becomes `alias` of the target. Its past sightings stay on its own id. From that time `collect` stops and statistics count it no more.
- **First pass.** When the census starts, every endpoint that was never tested (`catch_all` empty: relays validated without step 4, by `collect` at v0.3) gets step 1 in the first 30 days; its path relays on a catch-all endpoint then get steps 2-3.
- **Cost.** Bounded by hosts, not URLs: the 746 bot-hit hosts of the corpus need one random-path test each per 30 days.

Release: v0.4.
Decides: C-CEN-22.

<a id="corpus-import"></a>
## Import of the Python corpus

The import (`bigbrotr import corpus`, [cli.md](cli.md), [data.md](data.md)) applies this relay rule:

1. Normalise the 19,286 URLs with the URL rules v1.
2. Build the alias map offline, inside one scheme, host and port. A URL becomes an alias of the host's reference URL (the URL with the most events on that scheme, host and port) when the two share at least one successful NIP-11 sha256 at any time (or neither has one), at least 90% of its events on the days where the reference has events are also on the reference, and it has at least 50 events on those days. Why any document in time: nos.lol changed its document during the corpus, and a rule on the latest document kept 18 of its 28 URLs apart. This rule gave the measured 5,232 aliases on 297 relays. All other URLs stay separate relays. The map has `alias_method = corpus-v1`.
3. Sightings: `(event, alias URL, seen_at)` becomes `(event, target relay, seen_at)`. For duplicates `(event, target)` the earliest `seen_at` stays.
4. Nothing is lost. The URL-level sightings stay in the read-only archive (`events/*.parquet`, `seen_on`). The import writes a provenance row (`import = python-6.6.9`, alias map version), so the step can run again with a better map.
5. Python check rows (`relay_metadata`) of alias URLs are not imported as checks of the target. Host-level facts (DNS, TLS, net, geo) are imported once per host.
6. Every corpus alias is tested live within the first 30 days of v0.4.

Release: v0.3.
Decides: R-31.

<a id="validation"></a>
## Candidates and validation

A candidate is a row of the `candidate` table in PostgreSQL: canonical URL, network, `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at`, `attempts`, `next_attempt_at`, `last_reason`, `status` (`waiting` or `expired`). A candidate has no relay id. It gets one when it enters the registry.

What proves "this is a Nostr relay". All of these, within the open and read timeouts:

1. The WebSocket upgrade returns 101. Without it, nothing else runs.
2. `["REQ", <sub>, {"limit":1}]` gets a valid NIP-01 answer: `EOSE`, an `EVENT` with the right subscription id, `CLOSED` with a reason, or an `AUTH` challenge. A `NOTICE` alone is not enough.
3. Every `EVENT` received has a valid id and signature (the verification of [collect.md](collect.md)). One forged event fails the validation.
4. If the scheme, host and port are catch-all ([alias test](#alias-test) step 1), the alias test runs. Alias: the row enters the registry as `alias`. Otherwise: `active`, health `unknown` until its first round.

NIP-11 is fetched and recorded but not required: many valid relays have none (`hypertuna.com`: 295 paths, no NIP-11 on any of them, measured; most Tor relays). A relay that requires AUTH for everything is still a relay, because the AUTH challenge is a NIP-01/NIP-42 answer.

Attempts: at +0, +10 min, +1 h, +1 day, +7 days after discovery (5 attempts, start values). After the fifth failure the candidate is `expired`. An expired candidate is `waiting` again when a discovery source mentions it 30 days or more after it expired, or at once on `relay add`. Each attempt stores its reason in `last_reason`; validation results are not rows of `checks`, because a candidate is not a relay.

`relay add URL` creates a candidate with `source = operator` and makes its first attempt at once, in the CLI process. The command prints the result. `relay add` on a URL that is already in the registry changes nothing and prints its state; a `blocked` URL needs `relay unblock`.

**Who validates.** One validation function (steps 1-4), two possible executors, as for the state ([life cycle](#life-cycle)):

- When the census role runs, the census makes every attempt after the first one of `relay add`.
- When the census role does not run, `collect` makes them in its scheduler round, with the same function and the same attempt ladder. This is always the case at v0.3, because the census role starts at v0.4. Without the census, step 4 never runs (no alias test): a candidate on a catch-all host enters as `active`, and the first alias re-test after the census starts decides it ([re-test](#alias-retest)).

Release: v0.3 (steps 1-3, by `collect` and the CLI), v0.4 (step 4, by the census).
Decides: R-35, C-CEN-10.

<a id="life-cycle"></a>
## Life cycle

Two fields, with the words of [product.md](product.md) (C-PRD-14). **State** (`relay.state` in PostgreSQL) decides who is contacted: `active`, `dormant`, `alias`, `blocked`. **Health** (`relay.health`) says how the last rounds went, only inside `active`: `up`, `flaky`, `down`, `unknown`. The candidate queue (`waiting`, `expired`) is a separate table. A relay down for an hour is `active` and `down`, not `dormant`.

```mermaid
stateDiagram-v2
  direction LR
  state "candidate table" as CT {
    waiting --> expired: 5 failed attempts
    expired --> waiting: mentioned again after 30 d, or relay add
  }
  waiting --> active: validated, separate
  waiting --> alias: validated, alias test = alias
  state active {
    unknown --> up: 1 ok open
    unknown --> flaky: 1 failed open
    up --> flaky: 1 failed open
    flaky --> up: 1 ok open
    flaky --> down: 3 failed opens in a row
    down --> up: 1 ok open
  }
  active --> dormant: down for 7 days
  dormant --> active: 1 ok open
  active --> alias: re-test = alias
  alias --> active: re-test = separate, then validated
  waiting --> blocked: relay block
  expired --> blocked: relay block
  active --> blocked: relay block
  dormant --> blocked: relay block
  alias --> blocked: relay block
  blocked --> dormant: relay unblock, re-check at once
```

| From | To | Rule (start values) | Evidence |
|---|---|---|---|
| discovery | candidate `waiting` | a new canonical URL that passes the URL rules and the caps | [sources](#sources) |
| `waiting` | `active` · `unknown` | validation passes; alias test says separate or is not needed | [validation](#validation) |
| `waiting` | `alias` | alias test says alias | [alias test](#alias-test) |
| `waiting` | `expired` | 5 failed attempts at +0, +10 min, +1 h, +1 d, +7 d | |
| `expired` | `waiting` | mentioned by a source 30 days or more after expiry, or `relay add` | |
| `active` · `unknown` | `active` · `up` | 1 successful `open` (the first round after validation, or after the census starts) | |
| `active` · `unknown` | `active` · `flaky` | 1 failed `open` in a round that is not unknown | |
| `active` · `up` | `active` · `flaky` | 1 failed `open` in a round that is not unknown | in the corpus 95.3% of single failures recover (measured) |
| `active` · `flaky` | `active` · `up` | 1 successful `open` | |
| `active` · `flaky` | `active` · `down` | 3 failed `open` in a row, the one that made it `flaky` included | runs of 2 to 4 failures recover in about 96% (measured): down is a state to watch, not a verdict |
| `active` · `down` | `active` · `up` | 1 successful `open` | |
| `active` · `down` | `dormant` | down for 7 days: the health is `down` and the last successful `open` is 7 days old or more (or validation, if there was none). Unknown results never make a relay `down`, so they never make it `dormant` | outages of 3-7 days recovered in 73.2%, of 7-14 days in 60.2% (measured): dormant keeps re-checks |
| `dormant` | `active` · `up` | 1 successful `open`; then the normal rules apply. A row that was never validated (`relay block` created it for an unknown URL, so `relay_state_log` has no change into `active` or `alias`) must pass validation steps 1-4 instead | |
| `dormant` | `dormant` | re-check once a day for 30 days, then once a week, for ever; never deleted | 28.1% of outages longer than 30 days still recovered in the window (measured) |
| `active` | `alias` | a re-test finds the URL is an alias | [re-test](#alias-retest) |
| `alias` | `active` · `unknown` | a re-test says separate and validation passes (the attempt ladder of [validation](#validation)) | |
| `alias` | `alias` | a re-test says separate, but all 5 validation attempts fail: the row stays an alias and the next re-test comes after 30 days | |
| candidate `waiting` or `expired`, `active`, `dormant`, `alias` | `blocked` | `relay block` by the user only; a candidate row is removed and a `blocked` relay row takes its place | |
| `blocked` | `dormant` | `relay unblock` by the user: same id, `recheck_at` = now, so the dormant re-check runs at once | [cadence](#cadence) |
| `active` | no change | the round failed the canary: no transition is counted | [canary](#canary) |

A `dormant` row is never re-tested as an alias: the alias test needs an answer from both URLs, so the row first returns to `active`. Health is `unknown` in every state other than `active`; a row that leaves `active` gets `unknown`, and a row that returns gets the result of the `open` that brought it back.

Rules:

- **Only the user blocks.** Failures, discovery and policy never write `blocked`. `relay block URL` on a URL that is not in the registry creates a `blocked` row, so discovery skips it.
- **One writer of the state.** The census owns `relay.state`, `relay.health` and these thresholds, because it also measures relays that `collect` does not connect to. The rule lives in one place: `core::relay_state`. `collect` keeps only its own socket backoff in RAM. The CLI writes only the user's transitions (`relay add`, `block`, `unblock`).
- **Census off.** When the census role does not run, `collect` applies the same 7-day rule to its own connection attempts (7 days without a successful session → `dormant`; a dormant relay is tried once a day for 30 days, then once a week; one successful session → `active`), validates candidates ([validation](#validation)), and health stays `unknown`. This is always the behaviour of v0.3.
- **How collect knows.** The census holds the PostgreSQL advisory lock `pg_try_advisory_lock(0x626263656e737573)` ("bbcensus") on a session it keeps open, and exits with code 1 if the lock is taken (one census per database, [deploy.md#more-than-one-host](deploy.md#more-than-one-host)). At each scheduler round `collect` reads `pg_locks` for this lock: held means the census runs and `collect` makes no life-cycle change and no validation attempt (it still writes a new URL of a `[collect] relays` list as `active`); free means `collect` is the executor for that round. A lock ends with its session, so a dead census hands the work back to `collect` within one round.
- **Every change is logged.** Each state or health change writes a row to `relay_state_log` in PostgreSQL: relay, time, from, to, reason, round.
- **Rate of 1 · 3 · 7 days.** At standard cadence `down` comes after 15 minutes of failures; `dormant` after a week.

| State · health | What `collect` does | What `census` does | NIP-66 (if it publishes) |
|---|---|---|---|
| candidate `waiting` | nothing; validation attempts when the census does not run | validation attempts | nothing |
| `active` · `up` | live, history, audit | full cadence | 30166 every 4 h or on change |
| `active` · `flaky` | same as up; sockets retry with backoff | full cadence | nothing new (its latest `open` failed); the last event stays until it expires |
| `active` · `down` | reconnects with backoff up to 15 min; no new history session | the retry ladder of [cadence](#cadence) | nothing new; the last event expires |
| `active` · `unknown` | connects normally | first round as soon as possible | nothing |
| `dormant` | no connection; the dormant re-check when the census does not run | the dormant re-check | nothing |
| `alias` | no connection | re-test every 30 days | never |
| `blocked` | no connection; past sightings stay | nothing | never |
| candidate `expired` | nothing | nothing until a new mention after 30 days | nothing |

Thresholds that need a live measurement (all start values; the v0.4 7-day run sets them):

| Threshold | Why it is not settled | Measurement |
|---|---|---|
| flaky after 1, down after 3 | The corpus cadence was about 4.6 h, not 5 min; short blips will be more frequent | run lengths of failures and recovery rates over 7 days of rounds |
| dormant after 7 days | The corpus rates are cut at the end of the window and include monitor-side faults | the same 7 days, then the first month |
| 5 candidate attempts over 7 days | Junk URLs are now mostly aliases, not failures | candidates by outcome in the first month |
| alias test: 10 events, 0.9 overlap, `until = now − 300` | Built from the corpus, not from synchronous live REQs | steps 1-3 on the 746 bot-hit hosts and on hosts with real paths (haven, `hypertuna.com`, `lang.relays.land`) |

Release: v0.3 (states, census-off rule), v0.4 (health and full cycle).
Decides: R-35, C-CEN-10, C-CEN-21.

<a id="checks"></a>
## Checks

Each fact is measured at its real level. Why: 19,286 URLs are 1,969 hosts and 1,131 IPv4 addresses (measured); keyed by URL, host facts repeat about ten times and can disagree with themselves across the paths of one host.

| Check | Level | What it does exactly | Networks | Default | Timeout (start value) |
|---|---|---|---|---|---|
| `open` | relay | Dial through the dial guard, TCP, TLS for `wss`, WebSocket upgrade until 101. `ms` = from dial start to upgrade complete (DNS + TCP + TLS + upgrade). Records the address and family (v4/v6) used. | all | on | clearnet 10 s, tor 30 s, i2p 45 s, loki 30 s |
| `read` | relay | On the `open` socket: `["REQ", <sub>, {"limit":1}]`. `ok` when `EOSE` or a matching `EVENT` arrives. `ms` = REQ sent → first `EVENT` or `EOSE`. `events` = events before `EOSE` (0 or 1). `CLOSED` with a prefix: `fail` with that reason. An `AUTH` challenge is not answered: the census reads as an anonymous client (R-39). | all | on | 10 s |
| `write` | relay | The write probe: see [write probe](#write-probe). `ms` = EVENT sent → OK. | all | off | 10 s |
| `stored` | relay | Read-back of the probe event on a second connection. | all | with `write` | 10 s, one retry after 2 s |
| `retained` | relay | Read of the previous probe events before the new write. | all | with `write` | 10 s |
| `nip11` | relay | HTTP GET of the relay URL with `https` for `wss` and `http` for `ws`, path kept, header `Accept: application/nostr+json`. Body at most 1 MiB. Redirects per the dial guard. `ok` when the status is 200 and the body is a JSON object. Stores the raw body by sha256 in `docs` and the extracted fields in the row. | all | on | 10 s |
| `http` | relay | No extra request: the status and `Server` header of the upgrade response of `open`. `Server` is stored up to 64 characters. | all | on | — |
| `dns` | host | Full resolution of the host name with the system resolver: A, AAAA, CNAME, NS, and the PTR of the first A record. Lists sorted. The resolver TTL is not stored (it is the remaining cache time: 98% "changes", no meaning, measured). | clearnet | on | 5 s |
| `ssl` | host and port | One TLS handshake with SNI and chain verification for the host name. The certificate is read from the same handshake, verified or not. `verify` holds the result: `ok`, `expired`, `not-yet-valid`, `hostname`, `untrusted`, `self-signed`, `incomplete-chain`, `revoked`, `error`. Status `ok` only when `verify = ok`; otherwise `fail` with reason `tls` and the `verify` value. | clearnet `wss` | on | 10 s |
| `net` | address | Lookup of the address in the user's ASN database: ASN, AS organisation, announced prefix. | clearnet | when `asn_database` is set | — |
| `geo` | address | Lookup of the address in the user's geo database: country, latitude and longitude as given, accuracy radius. | clearnet | when `geo_database` is set | — |

Rules:

- **One handshake for TLS.** The `ssl_valid` boolean of the Python predecessor came from two separate operations and flipped on 17,153 of 18,206 relays in the corpus (measured). The `verify` result of one handshake replaces it. For `collect`, a certificate error is a connection failure: no session opens over an invalid certificate ([collect.md#dial-guard](collect.md#dial-guard)). The `ssl` check records the certificate facts; no AUTH and no NIP-66 publication is ever sent over an unverified certificate.
- **Address-level checks run on change.** `net` and `geo` run when an address is first seen by `dns` or `open`, and again when the database edition changes. A changed address in a `dns` check makes them run in the same round. The result goes to `ip_info`, keyed by (address, edition). Its observation time for publication is the time of the latest `dns` check that returned the address.
- **Dependencies.** If `open` fails, `read`, `write`, `stored`, `retained` and `http` are `skip` with reason `dependency`. `nip11` still runs (it is a separate HTTP request and tells why a relay is down). `stored` runs only after `write` is `ok`.
- **Not applicable.** `dns`, `ssl`, `net`, `geo` on overlay networks, and `ssl` on `ws`, are `skip` with reason `not-applicable`.
- **NIP-11 fields used elsewhere.** `software`, `version`, `supported_nips`, `pubkey`, `self`, `limitation.*` (`max_message_length`, `max_subscriptions`, `max_limit`, `max_event_tags`, `max_content_length`, `auth_required`, `payment_required`, `restricted_writes`, `min_pow_difficulty`, `created_at_lower_limit`, `created_at_upper_limit`), `attributes`, `tags`, `language_tags`, `payments_url`, `fees`. Conformance errors are counted with the NIP-11 conformance rules v1 and stored with `rule_version`. `collect` uses `max_limit` (page size `min(500, max_limit)`), `max_message_length` and `max_subscriptions`.
- **Default set.** `open`, `read`, `nip11`, `http`, `dns`, `ssl`. `net` and `geo` turn on when the user gives the databases. `write`, `stored` and `retained` only with `write_probe = true`.
- **A failure is never 0 ms.** A phase not reached has no `ms`.

```
$ bigbrotr relay check wss://relay.example.com
wss://relay.example.com · clearnet · relay 4127 · active (up)
  check   status  result                                                 time
  open    ok      203.0.113.45 v4                                        187 ms
  read    ok      1 event before EOSE                                    243 ms
  write   skip    disabled (write_probe = false)
  nip11   ok      strfry 1.0.4 · NIPs 1 2 4 9 11 22 28 40 70 77          211 ms
                  max_limit 500 · max_message_length 131072 · no auth
                  document unchanged since 2026-11-02 (sha256 9f1c…e2a0)
  http    ok      101 · server nginx/1.26.2
  dns     ok      A 203.0.113.45 · AAAA none · NS 2 (host check, 2 relays)  18 ms
  ssl     ok      verify ok · Let's Encrypt · TLSv1.3 · expires 2027-01-28 (50 d)
  net     skip    no-database (asn_database empty)
  geo     skip    no-database (geo_database empty)
  canary  ok      3 of 3 canary relays and DNS reachable
one-off check: printed, not stored. Add --store to write it as a round.
```

Release: v0.4.
Decides: R-32, C-CEN-7.

<a id="check-result"></a>
## The result of a check

One row per check per subject per round in `checks` (ClickHouse), never updated, never deleted, never re-dated. Key order `(type, host, relay, at)`; `relay = 0` for host-level and address-level rows.

| Field | What it holds |
|---|---|
| `type` | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo` |
| `relay`, `host` | relay id (0 at host and address level), host id (always set) |
| `at` | start of the check, ms |
| `port` | `ssl`: the port of the handshake; 0 otherwise |
| `round`, `monitor`, `method` | round id; vantage id of this census; version of the check definition (raised when a probe changes) |
| `status` | `ok`, `fail`, `skip`, `unknown` |
| `reason` | closed list below; empty only with plain `ok` |
| `reason_text` | the raw text of the relay or the error, with URLs and addresses replaced by placeholders, at most 200 characters |
| `http_status` | the HTTP status when the reason is `http`, and the upgrade status for `http` checks |
| `ms` | duration of the phase; empty when not reached |
| `family`, `ip` | v4 or v6, and the address used (`open`, `dns`, `ssl`) |
| `events` | `read`: events before `EOSE` |
| `doc`, `doc_norm` | `nip11`: sha256 of the raw body; sha256 without volatile fields |
| `server` | `http`: `Server` header |
| `a`, `aaaa`, `cname`, `ns`, `ptr` | `dns`: sorted answers; an empty list is "answered, no record"; empty field is "query failed" |
| `cert`, `verify`, `tls_version` | `ssl`: fingerprint, verification result, protocol |
| `ip_edition` | `net`, `geo`: edition of the database used |
| `probe_event`, `probe_slot`, `probe_age_s` | `write`, `stored`, `retained`: probe event id, slot, age of the event found |

Status meaning:

- `ok`: the check ran and succeeded. A value that is empty with `ok` means "ran, no such value" (an AAAA query answered with no record).
- `fail`: the check ran and the relay or host failed it. A reason is required.
- `skip`: the check did not run. A reason is required: `disabled`, `not-applicable`, `no-database`, `dependency`, `monitor` (a pace decision of the census, not relay evidence).
- `unknown`: the result cannot be held against the relay: the round failed the canary, or the fault is on the census side. Kept for diagnosis, never counted as relay evidence, never published.

Reason list (closed, versioned with `method`):

| Group | Values |
|---|---|
| connection | `timeout`, `dns`, `refused`, `unreachable`, `tls`, `http`, `protocol` |
| relay answer (NIP-01 `OK` and `CLOSED` prefixes, as written) | `auth-required`, `payment-required`, `pow`, `restricted`, `blocked`, `rate-limited`, `invalid`, `duplicate`, `mute`, `error` |
| write probe | `missing`, `replaced`; `after-auth` as the qualifier of an `ok` write |
| not run | `disabled`, `not-applicable`, `no-database`, `dependency`, `monitor` |
| local | `blocked-address` (dial guard), `monitor` (census side) |

An unknown prefix from a relay is stored as `error` with the text in `reason_text`. `duplicate` on a write is `ok`.

**Dial guard refusals.** A check that the dial guard refuses is `fail` with reason `blocked-address`. For `open` it counts as a failed `open` in the [life cycle](#life-cycle): the relay cannot be reached under the rules, so it goes `down` and then `dormant` like any unreachable relay. It is never published ([nip66.md#internal-model](nip66.md#internal-model)).

**Local faults.** These are census-side faults: status `unknown`, reason `monitor`. A SOCKS5 proxy that refuses the connection. An OS "network is unreachable" error (`ENETUNREACH`), which means the census host has no route for that family. Why: in the corpus 70,203 rows of "network is unreachable" were recorded as relay failures (measured); they were almost certainly a missing IPv6 route on the monitor.

**Content-addressed documents.**

| Table | Key | What it holds |
|---|---|---|
| `docs` | sha256 of the raw NIP-11 body | the raw bytes and the first time seen. Global, not per relay: the 536 one-document hosts of the corpus store each document once. Change detection uses `doc_norm`, a hash that drops `limitation.created_at_lower_limit` and `limitation.created_at_upper_limit`, which some relays recompute per request (3,784 distinct documents become 2,230 without them, measured). |
| `certs` | SHA-256 fingerprint of the DER | the DER bytes and parsed columns: subject CN, SAN list, issuer organisation, issuer CN, not before, not after, key type |
| `ip_info` | (address, database edition) | ASN, AS organisation, prefix, country, latitude, longitude, accuracy radius in km |

No other check result is a document: DNS answers are sorted typed lists in the row (331,184 distinct DNS documents of the corpus become 6,972 without the TTL and with sorted lists, measured).

Release: v0.4.
Decides: R-33.

<a id="canary"></a>
## A local fault is not a relay fault

Before a round counts, the census proves that its own network works.

- **Canary relays.** The 3 `active` relays with the most up rounds in the last 7 days, on 3 different hosts, chosen automatically at the start of each round. Until 7 days of rounds exist, the first 3 lines of `seeds.txt`. `[census] canary = [URL, …]` sets them by hand.
- **Canary probe.** `open` and `read` on each canary relay, and a fresh resolution of their host names by the system resolver. The probe passes when 2 of 3 relays answer and DNS answers.
- **When.** At the start and at the end of each round.
- **Mass-failure guard.** If more than 50% of the relays that were `up` in the previous round fail `open` in this round, the round is unknown even when the canary passed (start value).
- **Unknown round.** If a canary probe or the guard fails, the round is `unknown`: its `fail` rows are stored as `unknown` with reason `monitor`, `ok` rows stay `ok`, no state or health change is applied, and nothing is published from it. The round row in `rounds` (round, monitor, started, finished, canary result, status `ok` or `unknown`) says so.
- **Per family.** The canary runs over IPv4, and over IPv6 when the host has an IPv6 route. When the IPv6 canary fails and the IPv4 one passes, IPv6 connection failures are `unknown` with reason `monitor`, and relays reachable only over IPv6 keep their health.

```
2026-12-09T14:10:02Z WARN census round 1733: canary 0/3 reachable, DNS timeout
2026-12-09T14:10:02Z WARN round 1733 unknown · 1,812 relays not judged · nothing published
2026-12-09T14:15:01Z INFO census round 1734: canary 3/3 ok · resumed
```

Logs are text on a terminal and JSON when stderr is not a terminal.

Release: v0.4.
Decides: C-CEN-11.

<a id="cadence"></a>
## Cadence

Not every fact changes at the same speed. Latency changes from minute to minute; a certificate every 60 to 90 days.

`[census] cadence = "standard"` (default; all intervals are start values, set by the 7-day run):

| Check | Level | `active` · up / flaky | `active` · down | `dormant` | candidate |
|---|---|---|---|---|---|
| `open` + `read` | relay | every round (5 min) | retry ladder: +1 round, +3 rounds, +15 min, +1 h, +6 h, then every 6 h | once a day for 30 days, then once a week | the attempt ladder of [validation](#validation) |
| `nip11` | relay | 1 h (a `docs` row only on change) | at the first successful `open` | with the dormant re-check | at validation |
| `http` | relay | 6 h (from the `open` of that round) | 6 h | with the dormant re-check | at validation |
| `dns`, `ssl` | host | 6 h | 6 h | with the dormant re-check | at validation |
| `net`, `geo` | address | on a new address or a new database edition | same | same | — |
| `write` + `stored` + `retained` | relay | at most 1 per hour, if on | — | — | — |

A host-level check runs at the fastest cadence any relay of that host needs.

`cadence = "light"` for small machines: `open` + `read` every 30 min (the round), `nip11` 6 h, the rest 24 h.

All intervals are start values.

Release: v0.4.
Decides: C-CEN-9.

<a id="pace"></a>
## Pace per host and per address

The census never probes the relays of one host together, and never puts one machine under load.

1. **Spread inside the round.** Each relay has a fixed offset in the round: `hash(relay id) mod round length`. Fifty real relays on one host spread over the round.
2. **Per host name:** at most 2 connections at the same time, and at least 1 s between two connection starts (start values). Host names are compared in lower case after the URL rules.
3. **Per resolved address:** at most 8 connections at the same time (start value). Addresses whose ASN is in the shared-CDN list are exempt, because thousands of unrelated hosts share them (3,993 corpus URLs on Cloudflare, measured). The list is a constant: 13335 (Cloudflare), 54113 (Fastly), 20940 and 16625 (Akamai). Without an ASN database, no address is exempt.
4. **Token buckets** per host and per address enforce points 2-3 when offsets collide.
5. **Back-off per host.** When one host answers `rate-limited` or refuses connections on 3 or more relays in one round (start value), its other relays in that round get `skip` with reason `monitor`.
6. **Parallel checks per network:** clearnet 200, tor 20, i2p 10, loki 10 (start values).

Round duration at standard cadence: 1,800 answering relays × 1 s / 200 + 2,000 silent relays × 10 s / 200 ≈ 2 min (estimate).

Release: v0.4.
Decides: R-32, C-CEN-9.

<a id="write-probe"></a>
## The write probe

The only way to know whether a relay accepts, stores and keeps an event from an unknown honest key. Off by default: `[census] write_probe = true` turns it on. An `OK` does not prove storage: in the Python monitor the ephemeral probe was read back on 48% of strfry relays and on 0% of chorus relays (measured), because strfry keeps ephemeral events for 300 s and chorus never stores them. It measured the software.

Three facts, in this order at each probe:

| Order | Fact | `type` | How | Result |
|---|---|---|---|---|
| 1 | retained | `retained` | Before writing: `["REQ", s1, {"ids":[<previous id of this slot>]}]` and `["REQ", s2, {"kinds":[30078], "authors":[<probe key>], "#d":[<slot>]}]` | `ok` with `probe_age_s` = now − previous `created_at`; `fail` `missing` (id and address gone); `fail` `replaced` (the address holds another id) |
| 2 | accepted | `write` | Send the new probe event; wait for `OK` | `ok` (`OK true`, also `duplicate:`); `fail` with the prefix |
| 3 | stored | `stored` | After `OK true`, on a **second** connection: `["REQ", s3, {"ids":[<new id>]}]`; if absent, once more after 2 s | `ok`; `fail` `missing`; no row if the read itself failed (`skip` `dependency`) |

Why read before write: the new event replaces the old one. Why a second connection: a relay can answer from a per-connection cache, or deliver to live subscribers without storing.

The event:

```json
{
  "kind": 30078,
  "pubkey": "<probe key of this installation>",
  "created_at": 1796825112,
  "tags": [["d", "nip66-probe:h"], ["expiration", "1796835912"]],
  "content": "NIP-66 write probe. One event per monitor, replaced each hour. Details: <monitor npub or https://github.com/BigBrotr/bigbrotr>"
}
```

- **Kind 30078** (NIP-78, addressable, registered): each write replaces the previous one for (key, kind, `d`). A registered kind is refused less often by kind allow-lists than an invented one.
- **Slots.** `nip66-probe:h` at each probe (at most 1 per hour). `nip66-probe:d` in place of `h` once a day. At most 2 stored events per relay per probe key, ever. The `h` slot measures retention at about 1 h, the `d` slot at about 24 h.
- **Expiration.** `h`: `created_at` + 3 h; `d`: `created_at` + 3 days. The retention read comes before expiry, so a missing event is a real deletion. The tag is added only when the relay's NIP-11 declares NIP-40 (NIP-40: clients SHOULD NOT send expiration events to relays that do not support it). 13,779 of 16,046 relays declare NIP-40 (measured). Relays without NIP-40 keep one event per slot until it is replaced.
- **No NIP-09 deletion.** A kind 5 event is itself stored for ever and doubles the footprint.

**The probe key.** One stable key per installation, separate from the NIP-66 publication key. `bigbrotr init` writes it as the secret file `secrets/probe_key` (`init --secrets` adds it to an older installation), and census reads it from `BIGBROTR_PROBE_KEY_FILE` ([deploy.md#secrets](deploy.md#secrets)); census never writes a key, because its container file system is read-only. With `write_probe = true` and no key file, census does not start (exit 2). PostgreSQL keeps only the public key (`probe_key`). A kind 0 for the probe key says what it is ("BigBrotr write probe of <monitor npub or instance>") and goes to the publish relays when publication is on, otherwise to the canary relays, once a day at most and only on change. Why stable: it measures "an unknown but honest key"; allow-list and web-of-trust relays answer `restricted` or `blocked`, which is the correct public fact; operators can identify, allow or block it. Why not the publication key: relays that allow-list known monitors would answer "open", which is false for the public.

**AUTH, payment, PoW.**

- `auth-required` on `EVENT`: stored. The census then authenticates with the probe key (NIP-42) and retries once. The second answer is the result, with `after-auth` in `reason` when it is `ok`. Storage keeps both answers. NIP-78 says relays SHOULD require AUTH for kind 30078, so an `auth-required` from the probe alone never sets the NIP-66 requirement `auth` ([nip66.md#layer-1](nip66.md#layer-1)).
- `payment-required`: never paid; stored as the result.
- `pow`: never mined; stored with the difficulty from the message or from NIP-11 `min_pow_difficulty` in `reason_text`. PoW write probes are a later row (trigger: a user asks for writability on PoW relays).

**Limits.**

- At most 1 write per relay per hour, the daily slot included.
- Only on `active` relays with health `up` or `flaky`. Never on `dormant`, `alias` or `blocked` relays.
- After a `rate-limited` answer, no probe on that relay for 24 h.
- At 1,500 relays: 36,000 writes per day and about 72,000 short reads (estimate).

**What cannot be known.**

- Whether others can read the event. The relay may serve it only to this address, or only to the authenticated author (a shadow ban).
- Whether other kinds, keys, sizes or contents get the same treatment. Retention can depend on kind, key reputation and payment.
- The real storage. "Present" may come from a cache or from one replica of a cluster. "Missing" may be another replica behind a load balancer, a reset, a purge, a retention policy, or a relay that keeps only the newest version of an addressable event (which is correct).
- Retention between reads. Only bounds: "kept at least 1 h", "kept at least 24 h".
- Retention beyond 24 h: the slots are replaced.

Open: the probe kind (30078, or a dedicated addressable kind proposed upstream if many relays apply the NIP-78 AUTH rule) and the AUTH behaviour wait for the live test (R-36).

Release: v0.4.
Decides: R-36, C-CEN-8.

<a id="networks"></a>
## Networks

Overlay networks go through a SOCKS5 proxy in a container next to BigBrotr. The dial guard never sends an overlay name to public DNS.

| Network | Proxy | Open timeout (start value) | Parallel checks (start value) | Checks | Release |
|---|---|---|---|---|---|
| clearnet | none | 10 s | 200 | all | v0.3 (collect), v0.4 (census) |
| tor | `socks5h://tor:9050` (`BIGBROTR_TOR_PROXY`) | 30 s | 20 | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http` | v0.4 |
| i2p | `socks5h://i2pd:4447` | 45 s | 10 | as tor | later row |
| loki | `socks5h://lokinet:1080` | 30 s | 10 | as tor | later row |

Timeouts are the Python predecessor's defaults; parallelism values are start values. `dns`, `ssl`, `net` and `geo` have no meaning behind a proxy (no public address, usually no certificate): `skip` with reason `not-applicable`.

- **Tor off by default.** `bigbrotr init` offers it (a question on a terminal, `--tor` in scripts). The `large` preset turns it on. `.onion` candidates are recorded anyway, so turning Tor on later validates them at once. `networks = ["clearnet", "tor"]` in `[collect]` and the Compose profile `tor` turn it on ([deploy.md](deploy.md), [config.md](config.md)).
- **Proxy down.** A refused proxy connection is a local fault (`unknown`, reason `monitor`); `bigbrotr doctor` names the missing Compose profile.
- **I2P and Lokinet** are a later row. Trigger: a measurable population (the NIP-66 feed today has 5 Tor, 0 I2P and 0 Lokinet relays, measured 2026-12). The URL rules already validate their names, so their candidates are recorded from v0.3.

Open: Lokinet is a network tunnel with its own DNS, not a SOCKS5 proxy; the container may need its own SOCKS server (not verified).

Release: v0.4 (Tor), later row (I2P, Lokinet).
Decides: R-38, C-CEN-18.

<a id="geo"></a>
## Geolocation and ASN

BigBrotr does not ship or download geolocation databases. The `geo` and `net` checks run only when the user gives files in MaxMind DB format (`.mmdb`, used by several providers).

```toml
[census]
geo_database = "/var/lib/bigbrotr/geo/country.mmdb"   # geo check; empty = skipped
asn_database = "/var/lib/bigbrotr/geo/asn.mmdb"       # net check; empty = skipped
geohash_precision = 4                                 # most precise g tag; 0 = no g tag
```

- The edition is read from the file's metadata (`database_type` and `build_epoch`) and stored with each `ip_info` row. The file is read again when its modification time changes. `bigbrotr doctor` reports a file older than 60 days.
- Stored: country, latitude and longitude as the database gives them, accuracy radius, ASN, AS organisation, prefix. Not stored: city, region, postal code, time zone, continent (false precision or derived from country).
- Published: only a geohash whose cell is not smaller than the accuracy radius (20 km → precision 4, 200 km → 3, 1,000 km → 2), at most `geohash_precision`. IP accuracy is 20 km for most relays and 200-1,000 km for 3,289 relays (measured). Precision 9 (5 m, the Python default) is false precision. Without an accuracy radius in the file, the precision is `geohash_precision`. See [nip66.md#layer-1](nip66.md#layer-1).

| Geohash precision | Cell (about) |
|---|---|
| 2 | 1,250 × 625 km |
| 3 | 156 × 156 km |
| 4 | 39 × 20 km |
| 9 | 5 × 5 m |

Release: v0.4.
Decides: C-CEN-19, C-CEN-20.

<a id="storage"></a>
## Where the census writes

The DDL is in [data.md](data.md). The census needs these objects:

| Object | Engine | What it holds |
|---|---|---|
| `relay` | PostgreSQL | registry: id (never reused), url, norm_version, network, host id, `state`, `health`, `alias_of`, `alias_method`, `alias_at`, `recheck_at`, `secret_path`, `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at` |
| `candidate` | PostgreSQL | the queue: see [validation](#validation) |
| `host` | PostgreSQL | one row per host name: id, name, network |
| `endpoint` | PostgreSQL | one row per (host, scheme, port): `catch_all`, `catch_all_at` (the catch-all result of the alias test, step 1) |
| `relay_state_log` | PostgreSQL, with a ClickHouse copy | every state and health change: relay, time, from, to, reason, round |
| `probe_key` | PostgreSQL | the public probe key and its creation time |
| `job` | PostgreSQL | discovery positions per source |
| `outbox` | PostgreSQL | signed NIP-66 events, exact bytes ([nip66.md#outbox](nip66.md#outbox)) |
| `relays`, `hosts` | ClickHouse | copies of the registry rows for joins |
| `rounds` | ClickHouse | one row per round: round, monitor, started, finished, canary result, status |
| `checks` | ClickHouse | [check results](#check-result) |
| `docs`, `certs`, `ip_info` | ClickHouse | [documents](#check-result) |
| `alias_tests` | ClickHouse | one row per alias test ([alias row](#alias-row)) |
| `relay_latest` | ClickHouse, derived | latest row per (relay or host, type); updated each round; read by every surface and by publication |
| `relay_health_day` | ClickHouse, derived | per day and relay: state and health at the end of the day, rounds, `open_ok`, `read_ok`, `write_ok`, median times, the NIP-11 document at the end of the day. (The statistics table `relay_day` is a different table: events per relay and day, [statistics.md](statistics.md#relay-day).) |
| `bb.relay_check_latest` | ClickHouse view | the stable public view of `relay_latest`, with host-level results joined to each relay |

Release: v0.3 (`relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `relays`, `hosts`), v0.4 (the rest).
Decides: R-33.

<a id="reading"></a>
## Reading the census

The same measurements, on four surfaces. This section fixes the content; the look is in [web.md](web.md) and [cli.md](cli.md).

**CLI** (`--json` gives the same fields with `"format": "bigbrotr.census.status/1"`):

```
$ bigbrotr census status
census · running since 2026-12-02 09:14 UTC · round 1748 every 5 min · last 1 min 52 s
  registry   19,090 relays · 611 candidates waiting · 2,940 expired · 5,232 aliases
  active      2,183   up 1,742 · flaky 96 · down 345 · unknown 0
  dormant    16,904   re-checked daily or weekly
  blocked         3
  network    up     flaky  down  dormant  median open
  clearnet   1,721  90     331   16,612   212 ms
  tor        21     6      14    292      2,140 ms
  last 24 h  discovered 525 · validated 61 · aliases found 212 · went down 38 · came back 44
  checks     1,121,402 rows · 0 rounds unknown · canary nos.lol, relay.damus.io, relay.primal.net
  probe      off (write_probe = false)
  publish    off ([census.publish] enabled = false)
```

`bigbrotr relay show URL` prints state, health, discovery provenance, the latest result of each check with its time, the aliases of the relay (count and the latest alias test) or, for an alias, its target, and alerts (certificate expiry within 14 days, NIP-11 changed in the last 24 h).

**SQL** (read-only user, [api.md](api.md)):

```sql
-- latest result of every check of one relay (stable view)
SELECT type, status, reason, at FROM bb.relay_check_latest
WHERE relay_url = 'wss://relay.example.com';

-- share of active relays that declare NIP-77, per day
SELECT h.day, round(100 * countIf(has(JSONExtract(d.body, 'supported_nips', 'Array(UInt16)'), 77)) / count(), 1) AS pct_nip77
FROM relay_health_day h JOIN docs d ON d.sha256 = h.doc
WHERE h.state = 'active' GROUP BY h.day ORDER BY h.day;

-- certificates that expire within 14 days (host level)
SELECT h.name, c.not_after, c.issuer_org
FROM relay_latest l JOIN certs c ON c.fingerprint = l.cert JOIN hosts h ON h.id = l.host
WHERE l.type = 'ssl' AND c.not_after < now() + INTERVAL 14 DAY ORDER BY c.not_after;
```

**HTTP** (`/v1/relays/{scheme}/{host}[/{path}]`, [api.md](api.md)). Times are integer milliseconds with the `_ms` suffix. A check that was not measured is `null`, not absent.

```json
{
  "url": "wss://relay.example.com", "network": "clearnet",
  "state": "active", "health": "up", "collected": true,
  "aliases": ["wss://relay.example.com/inbox", "wss://relay.example.com/nostr"],
  "discovered": { "at_ms": 1710144171000, "source": "event" },
  "latest": {
    "open":  { "at_ms": 1796825112000, "status": "ok", "ms": 187 },
    "read":  { "at_ms": 1796825112000, "status": "ok", "ms": 243, "events": 1 },
    "write": null,
    "nip11": { "at_ms": 1796824803000, "status": "ok", "software": "strfry", "version": "1.0.4",
               "supported_nips": [1, 2, 4, 9, 11, 22, 28, 40, 70, 77], "conformance_errors": [], "rule_version": 1 },
    "ssl":   { "at_ms": 1796817641000, "status": "ok", "verify": "ok", "not_after_ms": 1801180799000, "issuer": "Let's Encrypt" },
    "dns":   { "at_ms": 1796817641000, "status": "ok", "a": ["203.0.113.45"], "aaaa": [] },
    "http":  { "at_ms": 1796817641000, "status": "ok", "http_status": 101, "server": "nginx/1.26.2" },
    "net": null, "geo": null
  },
  "open_success": { "window": "7d", "attempted": 2016, "ok": 1998, "unknown": 0 },
  "links": { "checks": "/v1/relays/wss/relay.example.com/checks",
             "docs": "/v1/relays/wss/relay.example.com/docs",
             "sessions": "/v1/relays/wss/relay.example.com/sessions" },
  "as_of_ms": 1796825200000
}
```

`open_success` gives counts, not an "uptime" percentage: rounds attempted, ok, and unknown (left out). The check history is under `/checks` with the envelope `{items, next, plan, as_of_ms}` ([api.md#pagination](api.md#pagination)).

**Web** (relay page, [web.md](web.md)): URL, health, network, software, discovery date and source; a strip of the last 4 hours of rounds (ok, failed, unknown); the latest `open`, `read` and `write` values; certificate and DNS (host-level, with the count of relays on the host); what NIP-11 declares; the aliases of the relay; the collection facts from the record (sightings, events only here, history covered, method).

Release: v0.3 (relay list and page from the registry), v0.4 (checks on every surface).
Decides: C-CEN-21.

<a id="costs"></a>
## What the census costs

At standard cadence, 1,800 `active` relays on about 1,000 host names, 17,000 `dormant` relays (estimates from the corpus and the Python seeder).

| Item | Value | Status | Calculation |
|---|---|---|---|
| `open` + `read` rows per day, active | 1,036,800 | estimate | 1,800 × 288 rounds × 2 |
| `nip11` rows per day | 43,200 | estimate | 1,800 × 24 |
| `http` rows per day | 7,200 | estimate | 1,800 × 4 |
| `dns` + `ssl` rows per day | 8,000 | estimate | 1,000 hosts × 4 × 2 |
| dormant re-check rows per day | ≈ 34,000 | estimate | 17,000 × 2 (daily phase) |
| `checks` rows per day, total | ≈ 1.13 M | estimate | sum |
| bytes on disk per day | ≈ 68 MB | estimate | about 60 B per compressed row; measured by S28 |
| network traffic | ≈ 3 GB per day (≈ 36 KB/s) | estimate | 518,400 probes × about 6 KB (TLS handshake, upgrade, one REQ) |
| alias tests | ≈ 750 random-path tests and a few thousand REQ pairs per 30 days | estimate | 746 bot-hit hosts |
| write probe, if on | 36,000 writes and ≈ 72,000 reads per day at 1,500 relays | estimate | 1,500 × 24 × (1 + 2) |
| NIP-66 publication, if on | ≈ 10,800 30166 events per day | estimate | [nip66.md#cadence](nip66.md#cadence) |
| parallel connections | 200 clearnet, 20 Tor | start value | [pace](#pace) |
| round duration | ≈ 2 min | estimate | [pace](#pace) |

The `light` cadence divides the `open` + `read` rows by 6.

Release: v0.4.
Decides: none (costs of C-CEN-7, C-CEN-9).

<a id="exit-tests"></a>
## Tests that close the census

- URL rules: every vector of [URL rules](#url-rules) and [dial guard](#dial-guard) passes; no collision on the 19,286 corpus URLs (v0.3).
- 5,000 candidates validated (v0.4).
- 1,500 relays measured every 5 min for 7 days; the run sets the thresholds of [life cycle](#life-cycle) and [pace](#pace) (v0.4).
- The alias test runs on the 746 bot-hit hosts and on the hosts with real paths; every corpus alias is re-tested (v0.4).
- 5 Tor relays measured (v0.4).
- Outage drill: all egress of the census container dropped; the rounds are stored as unknown, no state changes, nothing is published (v0.4).

```
round 1748  canary ok      checks 1,512  stored 1,512  published 30166: 1,488  10166: 1
-- test drops all egress of the census container --
round 1749  canary failed  checks 1,512  stored as unknown  published 0
round 1750  canary failed  checks 1,512  stored as unknown  published 0
round 1751  canary ok      checks 1,512  stored 1,512  published 30166: 1,491  10166: 1
```

Release: v0.3, v0.4.
Decides: none.

<a id="open"></a>
## Open points

- Open: the thresholds of the life cycle, the alias test and the pace wait for the v0.4 7-day run (start values above).
- Open: the probe kind (30078 or a dedicated kind) and the AUTH behaviour of the probe wait for a live test (R-36).
- Open: whether hosts with real paths (haven, `hypertuna.com`, `lang.relays.land`) refuse the random path of step 1; measured in the alias run.
- Open: S28, one census round on all 19,286 corpus relays: bytes per row and round duration.

Release: v0.4

Decides: R-30, R-35, R-36.
