# Census: relays, discovery and measurement

The census finds relays, decides what a relay is, measures each relay and each host, and keeps every result. It runs as the `census` role of the one binary (`bigbrotr census`, crate `census`). It never writes events to the record. It writes the relay registry and its candidates to PostgreSQL, and measurements to ClickHouse. It is the only role that judges relays: it alone writes `state` and `health`, from one kind of evidence ([life cycle](#life-cycle)). The `collect` role reads the registry and connects only to `active` relays; it never writes relay state. Publication of measurements as NIP-66 events is optional and is specified in [nip66.md](nip66.md). The keys of an installation and what a relay operator sees of it are in [keys](#keys) and [identity](#identity).

Numbers marked (measured) come from the Python corpus (`/work/archive/bigbrotr-python-2026`, 2026-03-15 to 2026-06-15) unless the line names another source.

<a id="overview"></a>
## Overview

The census arrives in two steps. v0.3 ships the minimal loop that every installation needs to keep data honestly: which relays exist, which are reachable, and when a relay is dead. v0.5 ships the full census.

| Part | Release |
|---|---|
| URL rules v1 and the dial guard. Relay identity (URL rules v1) is settled with the logical model at the v0.2 close; frozen at v1.0 | v0.1 |
| The minimal census loop: the registry, the seed list, `relay add` / `block` / `unblock`, validation steps 1 to 3, the `open` + `read` check on a fresh connection every 30 min, collect's connection rows in `checks`, the canary, health and the life cycle with one evidence and one executor, the dormant re-check, the `refused` class, the `User-Agent` and the operators page; the canonical mapping (the identity map until aliases exist) | v0.3 |
| The Python corpus, converted outside the binary into the export folder format and loaded with `import export`, with URL-level relay ids and the corpus alias map as the first aliases of the canonical mapping; `relay alias`, the user's alias decision | v0.4 |
| The full census: discovery from the record and from other monitors, validation step 4 (the alias test) and the re-test per endpoint, the checks `nip11`, `http`, `dns`, `ssl`, `net`, `geo`, the write probe, NIP-66 publication, Tor, the probe key and the use of the identity key, the `[identity]` table, the monitor-only installation | v0.5 |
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
  R --> K[checks]
  K --> CH[(ClickHouse: checks, docs, certs, ip_info)]
  K --> P[nip66 publisher, optional]
  R --> COL[collect connects]
  COL -->|connection rows in checks, collect-v1| K
```

The registry decides who is contacted. A mention in an event is never a permission to connect: each URL goes through the URL rules, the candidate queue and validation.

Why the census exists in this form: in the corpus, 19,286 relay URLs are 1,969 host names (measured), and most URLs are copies of one relay under many paths. Without the alias rule a product syncs one relay many times and counts it as many relays.

Release: v0.3 (minimal loop), v0.5 (full census).
Decides: R-30, R-32, R-38.

<a id="sources"></a>
## Where URLs come from

| Source | `source` value | What it reads | Level the kind needs | When |
|---|---|---|---|---|
| NIP-65 | `event` | `r` tags of kind 10002 | `full` or `lean` | every 10 min over the current insert day, and once when the insert day closes |
| Old contacts | `event` | the JSON relay map in the content of kind 3 | `full` | same |
| Other monitors | `nip66` | `d` tags of kind 30166 from any author | `full` or `lean` | same |
| Links in events | `event` | each tag value of any other kind that is a valid `ws://` or `wss://` URL (covers NIP-51 lists and `e`/`p`/`a` relay hints) | `full` or `lean` | once per insert day, in the job of that insert day |
| Seed | `seed` | `config/seeds.txt`, shipped in the binary ([seed list](#seeds)) | none | first start and each upgrade |
| User | `operator` | `bigbrotr relay add URL` or `--file` | none | by hand |
| External directory | `directory:<name>` | an HTTP API that returns URLs | none | off by default; daily when configured |

Rules:

- **Insert day, never `created_at`.** Discovery selects source events by insert day (`ins`), so an old event imported today is read today. The position is a job row in PostgreSQL (`job`: name `discover:<source>`, last insert day, last pass time). The per-insert-day job that builds the statistics also runs the "links in events" pass ([statistics.md](statistics.md)).
- **Cap per source event:** at most 100 URLs from one event (start value). An event with 10,000 `r` tags gives its first 100. The cap is counted (`bb_census_discover_capped_total`).
- **Cap per host per day:** at most 50 new candidates per host name per UTC day (start value). URLs over the cap are dropped and counted (`bb_census_discover_host_capped_total`; no host label, the hosts show in `census discover --dry-run`). A real path that is dropped comes back at its next mention. Why: one spammer who publishes random paths on a real host must not fill the queue.
- **Known URLs are skipped.** A URL already in the registry or in the candidate table only updates `last_mentioned_at` of that row.
- **Own small subscription.** When kinds 10002 and 30166 are both stored at `meta` or `skip`, or are not collected (always the case in a monitor-only installation, [scope](#scope)), the census opens one live subscription for kinds 10002 and 30166 on at most 20 `active` relays (the ones with the most answered rounds), reads the URLs and drops the events. It is a few tens of KB/s (estimate). `config check` reports when this subscription is on and why.
- **External directories** are off by default. Each one is a TOML entry `{ name, url, path }` in `[census] directories`; `path` is a JSON path to the URL list. One HTTP GET per day, through the dial guard. Why off: a third-party service can change its format or disappear, and the Nostr sources already cover the same relays.
- **Seeds.** `config/seeds.txt` is made as [seed list](#seeds) says. Seeds enter as candidates with `source = seed` and the census validates them at once ([validation](#validation)), at its first start and at its first start after an upgrade. A seed URL that is already a relay or a candidate is skipped.
- **Excluded URLs.** Placeholder relays of an import (`network = import`, [data.md](data.md)) are never candidates, never measured, never published, never counted as relays. From v0.9 the instance's own archive relay URL (from `[serve]`) is never a candidate.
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

At v0.3 and v0.4 the registry grows only from the seed list, `relay add`, a `[collect] relays` list and (from v0.4) the corpus import. So at v0.3 and v0.4 the answer `"discovered"` means the seed list plus the relays the user adds; discovery from events arrives at v0.5. An installation of these releases reads every `active` relay of that registry.

Release: v0.3 (seed, operator), v0.5 (event, nip66, directories, own subscription).
Decides: C-CEN-1, C-CEN-3, C-CEN-4, R-34.

<a id="seeds"></a>
## The seed list

`config/seeds.txt` decides the first relays of every default installation, the relays of `init --relays seeds:N`, and the canary until 7 days of rounds exist. So it lists relays that serve events, not relays that only answer an upgrade.

- **Source.** The project's staging instance ([deploy.md#staging](deploy.md#staging)): its own collect sessions and census rounds of the window: one validation pass of at least 6 h (start value) for the first list ([first list](#seeds-first)), 30 days for every refresh from v1.0. A runner in CI is not a source: it is one data-centre address, which some relays refuse or rate-limit.
- **Criteria.** A relay is listed only if all hold in the window: the `open` + `read` check answered in at least 90% of attempts (start value); its history sessions end `ok`, never `violation` or `inconsistent` ([collect.md#sessions](collect.md#sessions)); it served at least one verified event in the last 7 days of the window (in the whole window when the window is shorter); it is readable without AUTH and without payment; it is not an alias; it is the only URL of its host on the list. One URL per host also keeps every alias out: an alias shares its host with its target.
- **Order.** Greedy coverage. The first line is the relay with the most distinct events of the window; each next line is the relay that adds the most distinct events not yet covered by the lines above it. So "the first N lines" is the best N relays, with a stated reason. Why greedy and not "most events": by raw URL the top 25 of the corpus are almost all paths of `nos.lol` and `nostr.mom` (measured, audit study 1, M5).
- **Header.** Comment lines at the top: the date, the staging instance and its software version, the criteria above, the window, the measured network rate in distinct events per day, the relays per event over the whole staging registry (used for `"discovered"` from v0.5), and the bytes per kind: for each kind, its share of the events and its stored bytes per event, the table of [data.md#kind-groups](data.md#kind-groups). All are measured on the staging record of the window.
- **Per line.** Each URL line ends with a comment of two numbers for the first N lines, N being the line number: the cumulative share of distinct events that they cover, and the mean relays per event (over the events they cover, the mean number of those N relays that served each event). Example form: `wss://relay.example.com  # 0.648 2.9`.
- **What reads it.** The binary reads the header and the per-line numbers from the shipped file; no estimate uses a constant of the code. For `seeds:N`, `init` scales the network rate by the share of line N, and multiplies events by the mean relays per event of line N for the sightings. For `"discovered"` it uses, at every stage, the whole network rate and the relays per event over the whole staging registry (a header line), for the memory need and for the size estimates ([config.md#init-files](config.md#init-files)). Before v0.5 the registry holds the seed list and the relays the user adds, so the real traffic is lower than this estimate. A URL that is not in the list has no disk or traffic estimate until 24 h of collection ([cli.md#init](cli.md#init)); its memory need uses the rate of the first line ([config.md#shares](config.md#shares)).
- **Refresh.** From v1.0, before each release, the tool `gates/seeds/` writes the file again from staging with the 30-day window and opens a pull request; before v1.0 a stage ships the list of [the first list](#seeds-first); the diff is reviewed like code ([code.md](code.md)). The same tool and pull request refresh `config/cdn-ranges.txt`, the shipped file of published CDN address ranges ([pace](#pace)). The release check fails when the header date of either file is older than 60 days (start value).
- **At run time** seeds are only candidates. With `relays = "discovered"` discovery supersedes them from v0.5. With `init --relays seeds:N` the first N lines are written into `bigbrotr.toml` as a list ([config.md#which-relays](config.md#which-relays)), and `config check` names listed relays that are no longer `active`.

What the order buys, on the corpus (bucket 00, host as a proxy for the alias merge): the top 20 hosts hold 64.8% of the distinct events, the top 50 75.4%, the top 100 83.6%, the top 300 95.7%; 38.3% of the events were seen on one host only (measured, audit study 1, M5). The last number is why `"discovered"` stays the default: the best N relays never hold every event. One URL per host also keeps the relays per event of a seed set low: about 2 (1.56 at 20 lines, 2.04 at 100 lines, measured on bucket 00 by host), against 9.69 for the whole corpus with aliases mapped ([deploy.md#sizing](deploy.md#sizing)).

<a id="seeds-first"></a>
**The first list.** No seed list exists before the v0.3 census has run, and staging at v0.2 holds only the relays of its soak ([code.md#staging](code.md#staging)). So the first list has a one-off bootstrap in `gates/seeds/`:

1. Candidates: the relay URLs of the public NIP-66 feed (the `d` tags of kind 30166 from any author, read once) and the relay URLs of the Python corpus with a successful `open` in its last 30 days ([corpus import](#corpus-import) step 4).
2. Staging adds them with `relay add --file`; the v0.3 census validates them with steps 1 to 3 ([validation](#validation)) and checks them, and collect reads the `active` ones, in one validation pass of at least 6 h (start value).
3. The criteria and the order above then apply with the window of that pass.

The pass runs on staging as soon as validation steps 1 to 3 are in `dev`, beside the rest of the v0.3 work. Until v1.0 each stage ships the list of the latest pass; a new pass of the same form replaces it when the release check on its age would fail. The pass is a build step: it decides the content of the list and gates nothing else; v0.3 row 7 checks the header of the shipped list ([../EXIT.md#v0.3](../EXIT.md#v0.3)). Row 10 of [../EXIT.md#v1.0](../EXIT.md#v1.0) proves the list over days: the first refresh with the 30-day window, and the criteria over the 7 days of the 7-day run.

Open: the number of lines that pass the criteria, and the coverage curve above (top 20, 50, 100, 300: values of study M5), wait for the first pass; the header of the shipped list is the value the product uses.

Release: v0.3.
Decides: C-CEN-1.

<a id="scope"></a>
## Which relays the census measures

The census follows `[collect] relays`. There is no separate key.

- `relays = "discovered"`: the census validates candidates and measures every `active` relay of the registry, and runs the dormant re-check on `dormant` relays.
- `relays = [list]`: the census measures only the listed relays. Discovery still writes candidates; they wait in the queue, not validated, until the user changes to `"discovered"`.
- The URLs of a `[collect] relays` list enter the registry directly as `active` with health `unknown`. The list is the user's explicit permission, so writing these rows is a user transition, like `relay add` ([life cycle](#life-cycle)): any process that reads the file applies it at start and at reload.
- `alias`, `blocked` and `expired` rows are never contacted.

**Monitor-only installation.** A user who measures relays and stores no events runs census without collect (`init --store nothing`, from v0.5; the Compose side is in [deploy.md#services](deploy.md#services)). The census works the same, with two differences: health comes from the census checks alone, because no collect socket gives the fast signal; and discovery has no stored events to read, so the own small subscription of [sources](#sources) is on. `[collect] relays` still says which relays the census measures.

Release: v0.3 (scope), v0.5 (monitor-only installation).
Decides: C-CEN-2.

<a id="url-rules"></a>
## URL rules v1

A relay has one identity: a canonical URL and a numeric id in PostgreSQL that is never reused, not even after a restore. The rules are the canonical form of the Python predecessor, with one difference: the scheme stays as given. Each registry row stores `norm_version = 1`, so a future v2 knows which rows to convert. The rules are settled with the logical model at the v0.2 close and freeze with it at v1.0 ([data.md#freeze](data.md#freeze)). They live in `core::url`.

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

Test vectors. Each row is a test in `core::url`. The v0.2 exit requires all of them to pass and no collision on the 19,286 URLs of the Python corpus.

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

Release: v0.1 (built); settled at the v0.2 close; frozen at v1.0.
Decides: C-CEN-5, C-CEN-6.

<a id="dial-guard"></a>
## Dial guard

Every connection that `census` or `collect` opens to a relay, and every HTTP request for NIP-11 or a directory, goes through one function, `dial`. This section is the rule of R-51; [security.md](security.md) lists it in the threat model.

1. Overlay names (`.onion`, `.i2p`, `.loki`) are never resolved. The full name goes to the SOCKS5 proxy of that network.
2. A clearnet host name is resolved once per connection (A and AAAA, with `hickory-resolver` and the host's resolver configuration). An IP literal in the URL counts as the answer. Every final answer (after any CNAME chain; a name in between is never checked) is checked against the address table. IPv4-mapped (`::ffff:a.b.c.d`) and NAT64 (`64:ff9b::/96`) addresses are checked as the embedded IPv4 address.
3. If any answer is in a blocked block, the connection is not made, with reason `blocked-address` (a local decision, not a relay fault). Why all answers: a name that returns one public and one private address is a rebinding attempt.
4. The connection goes to a checked address. It never resolves again for the same connection. TLS keeps the host name for SNI and certificate checks.
5. HTTP redirects (NIP-11, directories): at most 3. Each target passes the URL rules (with `http`/`https`) and steps 1-4. A redirect from `https` to `http` is blocked. A WebSocket upgrade never follows a redirect: a 3xx answer is `fail` with reason `http` and the status.
6. The check runs again at each connection: a relay whose name now points to a private address is blocked even if it was public yesterday.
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
| 10.1.2.3 | blocked |
| 93.184.215.14 and 127.0.0.1 | blocked (one blocked answer) |
| ::ffff:192.168.1.1 | blocked (mapped private) |
| 64:ff9b::a00:1 | blocked (NAT64 of 10.0.0.1) |
| fe80::1 | blocked |
| fec0::1 | blocked (site-local) |
| 3fff::1 | blocked (documentation, RFC 9637) |
| 2002:c0a8:101::1 | blocked (6to4) |
| 100.64.1.1 | blocked (shared address space) |
| `wss://2130706433`, `wss://0x7f.0.0.1`, `wss://0177.0.0.1`, `wss://127.1` | blocked (each is 127.0.0.1) |
| `wss://[fe80::1%25eth0]` | rejected by the URL rules (zone id) |
| the resolved address of the configured ClickHouse endpoint | blocked (engine endpoint) |
| 93.184.215.14, then 127.0.0.1 on a second lookup | the second lookup never happens: one resolution per connection |
| 203.0.113.45 | blocked (documentation block) |
| NIP-11 at `https://a.example` redirects to `http://a.example` | blocked (downgrade) |
| NIP-11 redirect chain of 4 | blocked after the third redirect |
| NIP-11 redirect to `https://10.0.0.5/` | blocked |
| `x.onion` with Tor off | not dialled; check status `skip`, reason `not-applicable` |

The documentation addresses (203.0.113.0/24, 2001:db8::/32) used in the examples of this spec are blocked by this table. They appear only in examples.

How the vectors run. `dial` takes the guard and the resolver as arguments. The binary passes `Guard::default()` and the `hickory-resolver` resolver, which reads `/etc/resolv.conf` and `/etc/hosts`. The vector tests pass `Guard::strict()` and a fixed table of answers per host name, in process, with no DNS server. `Guard::strict()` ignores the `test-dial` feature, so every loopback and private vector gives its refusal in every build, the `test-dial` build included; `test-dial` widens only `Guard::default()` ([collect.md#dial-guard](collect.md#dial-guard)).

Release: v0.1 (`dial`, address table, host forms, engine endpoints, and the vectors of these, used by collect); v0.3 (census `open` + `read`); v0.5 (NIP-11 redirects, Tor, and their vectors: the three NIP-11 redirect rows and `x.onion`). Before v0.5 collect and census connect to clearnet only, so an overlay URL is refused before any dial.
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

**Alias decisions are a mapping, never written into the record.** A sighting always carries the relay id of the address that produced it, imported sightings included. Which relay an address counts as is a small versioned mapping, `relay → canonical`, built from the registry (`alias_of`) and `relay_state_log`. The day pass, the rebuilds and the `bb.*` views apply it ([data.md](data.md), [statistics.md#rebuild](statistics.md#rebuild)); a relay that is not an alias maps to itself, so until the first alias exists the mapping is the identity. Each change of alias state (a test says alias, a re-test says separate, or the user runs `relay alias`, [life cycle](#life-cycle)) writes one new mapping version and marks the relay statistics tables for a rebuild; the changes of one day are applied together, once a day. So a wrong alias decision is undone by the next version, and a late one (a bot path that collected as a relay at v0.3 and is found to be an alias at v0.5) is counted correctly after the rebuild. Measured cost of keeping URL-level rows: 11.59 GB of URL sightings against 8.72 GB merged, on the whole corpus ([data.md#sizes](data.md#sizes)).

A relay URL inside an event that a rule applies per relay (the `relay` tags of a NIP-62 vanish request) is matched to the registry with URL rules v1 and then the canonical mapping, so a request that names an alias URL applies to the relay it copies.

Release: v0.2 (relay identity, settled at the close; frozen at v1.0), v0.3 (the mapping table and dictionary, the identity map), v0.4 (corpus map, `relay alias`), v0.5 (live test).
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
| False negative (separate, but really an alias) | Random or sampled answers; relays that answer only after AUTH; a cluster with replication lag; a rate limit on the second REQ. | `until = now − 300`; overlap threshold 0.9; inconclusive is re-tested; step 4. A `refused` answer ([check result](#check-result)) on either URL stops the test without a verdict; it runs again after the host pause. |
| Not a test error | Paths that carry secrets | R11 sets `secret_path`; such a URL is never published. |

Release: v0.5.
Decides: R-30, C-CEN-22.

<a id="alias-row"></a>
## What an alias row keeps

An alias is a row of the relay registry with `state = alias`.

| It keeps | It never has |
|---|---|
| canonical URL, network, host | a socket from `collect`, a history session, a new sighting |
| `alias_of`: the relay id of the target | checks, rounds, write probes |
| discovery provenance: `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at` | a place of its own in relay counts or statistics: the canonical mapping counts its sightings for the target |
| the sightings it had before it became an alias (imported, or collected while it was `active`), on its own id | a NIP-66 event |
| the latest alias decision: `alias_method` (`live-v1`, `corpus-v1`, or `operator` for `relay alias`), `alias_at`, and for a test the full test row in `alias_tests` | a role as canary or seed |
| `recheck_at` | |

Every alias test writes one row to `alias_tests` in ClickHouse: candidate relay, reference relay, step reached, catch-all result, both NIP-11 sha256, event counts on both sides, overlap, access answers, verdict, method version, time.

Release: v0.4 (rows from the corpus map and from `relay alias`), v0.5 (live test).
Decides: C-CEN-22.

<a id="alias-retest"></a>
## Re-testing aliases

The re-test runs per endpoint (scheme, host, port), not per URL.

- **Endpoint test, every 30 days (start value) for each endpoint.** Step 1 on a new random path. If the endpoint routes by path, the test ends there. If it is catch-all, step 3 runs between the random path and the reference.
  - Still catch-all, and step 3 says the random path is an alias of the reference: every alias row of that endpoint stays an alias, without a test of its own. `alias_at` and `recheck_at` move forward on each row.
  - No longer catch-all, or step 3 does not say alias: every alias row of that endpoint gets its own steps 2-3 in the next pass.
- **Own test, every 30 days (start value).** Only `active` path relays on a catch-all endpoint get steps 2-3 of their own, because only they can turn out to be a copy.
- **Triggers that move a test forward:** the target goes `down` while an alias URL is still mentioned in fresh discovery passes; the NIP-11 document of the host changes.
- **Result "separate" for an alias.** The row is validated again ([validation](#validation)). If it passes, it becomes `active` with the same id, and a new version of the canonical mapping counts its sightings for itself ([what a relay is](#relay-identity)). The change is dated in `relay_state_log`, so an analysis can split at that time.
- **Result "alias" for an active relay.** The row becomes `alias` of the target. Its past sightings stay on its own id; the new mapping version counts them for the target, and the relay statistics are rebuilt. From that time `collect` stops connecting to it.
- **The user's decision stays.** A row whose latest alias decision came from `relay alias` (`alias_method = operator`, or a `relay_state_log` row with reason `operator` from `relay alias --none`) gets no endpoint test and no own test; only `relay alias` changes it again ([life cycle](#life-cycle)).
- **First pass.** When the v0.5 census starts, every endpoint that was never tested (`catch_all` empty: relays validated without step 4 at v0.3 and v0.4) gets step 1 in the first 30 days; its path relays on a catch-all endpoint then get steps 2-3. The aliases of the corpus map are covered by the endpoint test of their endpoint. Each address that the corpus could not decide (`dormant`, reason `corpus-undecided`, [corpus import](#corpus-import)) gets steps 2-3 against its reference in the same pass (separate at once when its endpoint routes by path), as the one exception to "a dormant row is never re-tested": alias → `alias`; separate or inconclusive → validation, then `active`, or an ordinary `dormant` row when validation fails.
- **Cost.** Bounded by endpoints: the 746 bot-hit hosts of the corpus need one random-path connection and two `REQ`s each per 30 days (estimate), plus the own tests of the `active` path relays on catch-all endpoints. The 5,232 corpus aliases need no test of their own while their endpoint stays catch-all.

Release: v0.5.
Decides: C-CEN-22.

<a id="corpus-import"></a>
## Import of the Python corpus

The corpus has one user, the owner, so the product has no command for it. A one-off converter outside the binary (the DuckDB script `gates/corpus-export/`, never part of the product, [code.md](code.md)) turns the Python Parquet into the export folder format of [data.md#export](data.md#export), and `bigbrotr import export <dir>` loads it like any export ([cli.md#import](cli.md#import), [data.md#import](data.md#import)). The converter applies this relay rule:

1. Normalise the 19,286 URLs with URL rules v1 (no collision: an exit test of v0.2).
2. Every URL keeps its own relay row. Sightings `(event, URL, seen_at)` become `(event, relay of that URL, first_seen = seen_at, method = import)`, with the source column of the import ([data.md#sightings](data.md#sightings)). No sighting is moved to another relay.
3. Build the alias map offline, inside one scheme, host and port. A URL becomes an alias of the host's reference URL (the URL with the most events on that scheme, host and port) when the two share at least one successful NIP-11 sha256 at any time (or neither has one), at least 90% of its events on the days where the reference has events are also on the reference, and it has at least 50 events on those days. Why any document in time: nos.lol changed its document during the corpus, and a rule on the latest document kept 18 of its 28 URLs apart. This rule gave the measured 5,232 aliases on 297 relays. A URL that passes the document test but has fewer than 50 events on the days where the reference has events is one the corpus **cannot decide**: their sync periods differ (3,941 addresses, measured). All other URLs are separate relays. The map is written as the first aliases of the canonical mapping ([what a relay is](#relay-identity)); the alias rows get `state = alias`, `alias_of`, and `alias_method = corpus-v1`.
4. Starting state of every other URL. An address the corpus cannot decide starts `dormant`, with reason `corpus-undecided` in its `relay_state_log` row: it leaves `dormant` only through the endpoint test of v0.5 ([re-testing aliases](#alias-retest)), and until then its daily re-check is stored and changes nothing ([life cycle](#life-cycle)). Why: with `"discovered"` each undecided address would get its own live socket, revisits and checks on the same hosts as the relay it may copy, and the host ceiling of [pace](#pace) would then starve the real relays of those hosts. Every decided URL is `active` when it had a successful `open` in the last 30 days of the corpus (start value), `dormant` otherwise. Active by `open` alone: 16,189 of 19,286 URLs, aliases included, on 1,199 hosts (measured, corpus `relay_metadata`, kind `nip66_rtt`, 2026-12-10); most of them are bot paths that the alias map of step 3 sets to `alias`. Why not "the last 7 days": the Python monitor checked only 343 URLs in its last week (a gap from 2026-06-08 to 2026-06-14, measured), so that rule starts 196 URLs as `active`. A decided `dormant` relay that is alive returns at its first daily re-check.
5. Only addresses new to the installation. The import writes a relay row, its starting state and its alias state only for an address that the installation's registry does not hold yet. An address it already holds keeps its row and state; when the export says otherwise (for example alias where the census holds `active`), the import lists the conflict and changes nothing ([data.md#import](data.md#import)). After the import the census is the only writer of every later change.
6. Python check rows (`relay_metadata`) are not converted into `checks` rows. They measured other things under other definitions (`ssl_valid` from two operations, a read failure for "no events returned", 70,203 local IPv6 faults as relay failures, [checks](#checks)). They stay in the read-only archive; step 4 uses only their `open` results.
7. Nothing is lost: the archive stays read-only, and the import has its own source id, so a bad import is removed with `bigbrotr prune --import <N>` ([cli.md#prune](cli.md#prune), [data.md#import](data.md#import)). A better alias map needs no new import: it is a new version of the mapping. A wrong corpus alias is undone before v0.5 with `relay alias <url> --none` ([life cycle](#life-cycle)).
8. Every corpus alias and every undecided address is tested live within the first 30 days of v0.5, through the endpoint test of [re-testing aliases](#alias-retest).

Release: v0.4.
Decides: R-31.

<a id="validation"></a>
## Candidates and validation

A candidate is a row of the `candidate` table in PostgreSQL: canonical URL, network, `discovered_at`, `discovered_source`, `discovered_from`, `last_mentioned_at`, `attempts`, `next_attempt_at`, `last_reason`, `status` (`waiting` or `expired`). A candidate has no relay id. It gets one when it enters the registry.

What proves "this is a Nostr relay". All of these, within the open and read timeouts:

1. The WebSocket upgrade returns 101. Without it, nothing else runs.
2. `["REQ", <sub>, {"limit":1}]` gets a valid NIP-01 answer: `EOSE`, an `EVENT` with the right subscription id, `CLOSED` with a reason, or an `AUTH` challenge. A `NOTICE` alone is not enough.
3. Every `EVENT` received has a valid id and signature (the verification of [collect.md](collect.md)). One forged event fails the validation.
4. If the scheme, host and port are catch-all ([alias test](#alias-test) step 1), the alias test runs. Alias: the row enters the registry as `alias`. Otherwise: `active`, health `unknown` until its first round. Step 4 starts at v0.5; at v0.3 and v0.4 a candidate on a catch-all host enters as `active`, and the first endpoint test of v0.5 decides it ([re-testing aliases](#alias-retest)). Its sightings stay on its own id, so a late alias verdict changes only the mapping.

A `refused` answer ([check result](#check-result)) is neither a pass nor a failure: the attempt does not count, and it is made again after the host pause.

NIP-11 is fetched and recorded but not required: many valid relays have none (`hypertuna.com`: 295 paths, no NIP-11 on any of them, measured; most Tor relays). A relay that requires AUTH for everything is still a relay, because the AUTH challenge is a NIP-01/NIP-42 answer.

Attempts: at +0, +10 min, +1 h, +1 day, +7 days after discovery (5 attempts, start values). After the fifth failure the candidate is `expired`. An expired candidate is `waiting` again when a discovery source mentions it 30 days or more after it expired, or at once on `relay add`. Each attempt stores its reason in `last_reason`; validation results are not rows of `checks`, because a candidate is not a relay.

`relay add URL` creates a candidate with `source = operator` and makes its first attempt at once, in the CLI process. The command prints the result. `relay add` on a URL that is already in the registry changes nothing and prints its state; a `blocked` URL needs `relay unblock`.

**Who validates.** One validation function (steps 1-4) and one executor: the census makes every attempt after the first one of `relay add`. `collect` never validates. When the census role does not run, candidates wait in the queue.

Release: v0.3 (steps 1-3, by the census and the CLI), v0.5 (step 4).
Decides: R-35, C-CEN-10.

<a id="life-cycle"></a>
## Life cycle

Two fields, with the words of [product.md](product.md) (C-PRD-14). **State** (`relay.state` in PostgreSQL) decides who is contacted: `active`, `dormant`, `alias`, `blocked`. **Health** (`relay.health`) says how the last rounds went, only inside `active`: `up`, `flaky`, `down`, `unknown`. The candidate queue (`waiting`, `expired`) is a separate table. A relay down for an hour is `active` and `down`, not `dormant`.

Release: v0.3

<a id="health-evidence"></a>
**One evidence.** Every judgement of a relay rests on one fact: **it answered NIP-01 on a fresh connection**. A *round* of a relay is one fresh connection to it and its outcome, which is one of four:

| Outcome | When | Effect |
|---|---|---|
| answered | `open` succeeded, and the `REQ` got `EOSE`, an `EVENT` with the right subscription id, `CLOSED` with a prefix other than `rate-limited:`, or an `AUTH` challenge, within the timeouts | an answered round |
| failed | `open` failed with a relay reason (`timeout`, `dns`, `port-closed`, `unreachable`, `tls`, `http` with a status outside the `refused` class, `protocol`, `blocked-address`), or the `REQ` got no valid answer within its timeout, or broke the protocol | a failed round |
| refused | an answer of the `refused` class ([check result](#check-result)) | none: health does not change |
| unknown | the round failed the canary, or the fault is on the census side ([canary](#canary)) | none: health does not change |

So **`up` means: the last round answered NIP-01 on a fresh connection.** A web server that returns 101 while its relay process never answers a `REQ` is not up. A relay that answers every read with `CLOSED auth-required:` is up: it speaks NIP-01, and only AUTH is missing ([collect.md#auth](collect.md#auth)). A relay that refuses this installation is not judged at all.

**Two sources of rounds, one executor.**

- **Census checks.** The `open` + `read` check on a fresh connection ([checks](#checks)), every 30 min for each `active` relay ([cadence](#cadence)).
- **collect connections.** collect writes each new connection it opens to a relay (live, history, audit, body fetch) as rows of `checks`, through its own writer ([collect.md#backoff](collect.md#backoff)): an `open` row, and for a new live connection a `read` row for the first answer to its live `REQ`, with `method = collect-v1`, `round = 0`, and the status, reason and `ms` of [check result](#check-result). A collect connection whose `REQ` got an answer is an answered round. Three failed collect connections in a row, with no answered one between them, are one failed round, and each further three are one more. A refused collect connection is a refused round.
- **Rows are judged by time.** At the end of each round the census reads the collect rows whose `at` falls inside that round's time slice ([canary](#canary)) and judges them with its own checks, in the order of `at`. The run of failed collect connections carries across rounds; a round stored as `unknown` discards every collect row inside it and ends the run. So 9 failed reconnects during a 40-min outage of the host give 0 failed rounds, not 3. The per-relay status row (`relay_status`) keeps `failed_run` only as a counter for `status`; the census never reads it as evidence.

Why both: a relay that collect reads already holds a live socket. When the socket is lost, collect's reconnects are fresh connections, so they are the same evidence at no extra cost to the relay, and they give `down` about 20 min after a relay dies (estimate, from the retry ladder of [collect.md#backoff](collect.md#backoff)), where the census checks alone need about 1 h. collect never writes `state` or `health`; its rows are facts like the census rows, so every health change can be computed again from `checks` and `rounds`.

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
    unknown --> up: 1 answered round
    unknown --> flaky: 1 failed round
    up --> flaky: 1 failed round
    flaky --> up: 1 answered round
    flaky --> down: 3 failed rounds in a row
    down --> up: 1 answered round
  }
  active --> dormant: down for 7 days
  dormant --> active: 1 answered round
  active --> alias: re-test = alias, or relay alias --of
  dormant --> alias: relay alias --of
  alias --> active: re-test = separate, then validated; or relay alias --none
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
| `active` · `unknown` | `active` · `up` | 1 answered round (the first round after validation, or after the census starts) | |
| `active` · `unknown` | `active` · `flaky` | 1 failed round | |
| `active` · `up` | `active` · `flaky` | 1 failed round | in the corpus 95.3% of single failures recover (measured) |
| `active` · `flaky` | `active` · `up` | 1 answered round | |
| `active` · `flaky` | `active` · `down` | 3 failed rounds in a row, the one that made it `flaky` included | runs of 2 to 4 failures recover in about 96% (measured): down is a state to watch, not a verdict |
| `active` · `down` | `active` · `up` | 1 answered round | |
| `active` · `down` | `dormant` | down for 7 days: the health is `down` and the last answered round is 7 days old or more (or validation, if there was none). Refused and unknown rounds never make a relay `down`, so they never make it `dormant` | outages of 3-7 days recovered in 73.2%, of 7-14 days in 60.2% (measured): dormant keeps re-checks |
| `dormant` | `active` · `up` | 1 answered round; then the normal rules apply. A row that was never validated (`relay block` created it for an unknown URL, so `relay_state_log` has no change into `active` or `alias`) must pass validation instead. A row whose change into `dormant` has reason `corpus-undecided` leaves only through the endpoint test of v0.5 ([re-testing aliases](#alias-retest)); its re-check rounds are stored and change nothing | |
| `dormant` | `dormant` | re-check once a day, for ever; never deleted | 28.1% of outages longer than 30 days still recovered in the window (measured) |
| `active` | `alias` | a re-test finds the URL is an alias | [re-test](#alias-retest) |
| `alias` | `active` · `unknown` | a re-test says separate and validation passes (the attempt ladder of [validation](#validation)) | |
| `alias` | `alias` | a re-test says separate, but all 5 validation attempts fail: the row stays an alias and the next re-test comes after 30 days | |
| candidate `waiting` or `expired`, `active`, `dormant`, `alias` | `blocked` | `relay block` by the user only; a candidate row is removed and a `blocked` relay row takes its place | |
| `blocked` | `dormant` | `relay unblock` by the user: same id, `recheck_at` = now, so the dormant re-check runs at once | [cadence](#cadence) |
| `active` or `dormant` | `alias` | `relay alias <url> --of <target>` by the user (from v0.4): `alias_of` = the target, `alias_method = operator`, reason `operator`. The target must be a relay of the registry that is not an alias, on the same scheme, host and port (different hosts are never merged, [what a relay is](#relay-identity)); otherwise the command changes nothing and exits 2 (4 when a URL is not in the registry) | a new mapping version, [what a relay is](#relay-identity) |
| `alias` | `active` · `unknown` | `relay alias <url> --none` by the user (from v0.4): `alias_of` cleared, reason `operator`; the first round comes as soon as possible | a new mapping version |
| `active` | no change | a refused round, or a round that failed the canary | [check result](#check-result), [canary](#canary) |

A `dormant` row is never re-tested as an alias: the alias test needs an answer from both URLs, so the row first returns to `active`. The one exception is an address the corpus could not decide ([re-testing aliases](#alias-retest)). Health is `unknown` in every state other than `active`; a row that leaves `active` gets `unknown`, and a row that returns gets the result of the round that brought it back.

Why one daily re-check for ever: a weekly step after 30 days would save about 14,500 short connections a day at 17,000 dormant relays (estimate), under 3% of the census load, and would find a returned relay up to 7 days late; 28.1% of the long outages of the corpus recovered.

Rules:

- **Only the user blocks.** Failures, refusals, discovery and policy never write `blocked`. `relay block URL` on a URL that is not in the registry creates a `blocked` row, so discovery skips it.
- **One executor.** The census owns `relay.state`, `relay.health` and these thresholds; the rule lives in one place, `core::relay_state`. collect keeps only its socket backoff ([collect.md#backoff](collect.md#backoff)) and writes connection rows, never state. The CLI, and every process that applies a `[collect] relays` list ([scope](#scope)), write only the user's transitions (`relay add`, `block`, `unblock`, `alias`, a listed URL). `import` writes the starting state of addresses new to the installation only ([corpus import](#corpus-import) step 5, [data.md#import](data.md#import)).
- **Census not running.** Nothing is judged. States and health stay as they are, collect keeps connecting to `active` relays with its socket backoff, and candidates wait. `status` and the alert on a stopped role name it ([flow.md#alerts](flow.md#alerts)). One census per database: the census holds the PostgreSQL advisory lock `pg_try_advisory_lock(0x626263656e737573)` ("bbcensus") on a session it keeps open, and exits with code 1 if the lock is taken ([deploy.md#more-than-one-host](deploy.md#more-than-one-host)).
- **A relay that refuses this installation.** The rule is per relay, in this file and in [collect.md#backoff](collect.md#backoff). Refused rounds leave health as it was. The census keeps the time of the first refused round of the current run of refusals of each relay (`refused_since` of `relay_status`, [data.md#postgresql](data.md#postgresql)), and clears it at the next answered or failed round. A round in which collect's live subscription to that relay received at least one event counts as answered for this rule (collect's status row holds the time of the last event on the live socket), so a relay that refuses the census's new connections while collect's live socket streams is never shown as refusing; health still changes only from fresh connections. When every round of a relay has been refused for 7 days in a row (start value), the surfaces show "refuses this installation since <date>" in place of the health word. Such a relay never becomes `down` or `dormant` from refusals, and nothing new is published for it ([nip66.md#cadence](nip66.md#cadence)). The per-host pause of [collect.md#backoff](collect.md#backoff), which both roles obey, doubles up to 6 h, so a refusing host gets a few connections a day.
- **A relay that blocks this installation.** When every refused round of the 7-day run was HTTP 403 on the upgrade, the relay blocks this installation on purpose ([operators](#operators)). The census then sets the pause of its host to 24 h (`refused_wait` = 86,400 s) and renews it at each further 403; collect drops the actors of that host's relays while the pause is longer than 6 h, so the census's daily re-check is the only connection: one a day per installation. The state stays `active` and health stays as it was. The first round that is not a 403 ends the block: the pause goes back to the refusal rule, and collect takes the relays up again.
- **Every change is logged.** Each state or health change writes a row to `relay_state_log` in PostgreSQL: relay, time, from, to, reason, round.
- **Speed.** From the census checks alone, `flaky` comes at the first failed check and `down` after 3 failed checks in a row, about 1 h; for a relay that collect reads, about 20 min (estimate); `dormant` after a week down.

| State · health | What `collect` does | What `census` does | NIP-66 (if it publishes) |
|---|---|---|---|
| candidate `waiting` | nothing | validation attempts | nothing |
| `active` · `up` | live, history, audit | `open` + `read` every 30 min, the other checks at their cadence | 30166 every 4 h or on change |
| `active` · `flaky` | same as up; sockets retry with backoff | same as up | nothing new (its latest round failed); the last event stays until it expires |
| `active` · `down` | reconnects on the retry ladder of [collect.md#backoff](collect.md#backoff); no new history session | the same ladder, only for relays that collect does not read ([cadence](#cadence)) | nothing new; the last event expires |
| `active` · `unknown` | connects normally | first round as soon as possible | nothing |
| `active`, refused | waits for the per-host pause | waits for the per-host pause | nothing new; the last event expires |
| `active`, blocks (7 days of HTTP 403 only) | no connection; actors dropped | one re-check a day | nothing new; the last event expires |
| `dormant` | no connection | the daily re-check | nothing |
| `alias` | no connection | the endpoint re-test every 30 days | never |
| `blocked` | no connection; past sightings stay | nothing | never |
| candidate `expired` | nothing | nothing until a new mention after 30 days | nothing |

Thresholds that need a live measurement (all start values; the 7-day run of v1.0 sets the life-cycle rows and the alias run of v1.0 the last row; the soak on staging reports them earlier):

| Threshold | Why it is not settled | Measurement |
|---|---|---|
| flaky after 1, down after 3; a check every 30 min | The corpus cadence was about 4.6 h, not 30 min; short blips will be more frequent | run lengths of failures and recovery rates over 7 days of rounds |
| dormant after 7 days | The corpus rates are cut at the end of the window and include monitor-side faults | the same 7 days, then the first month |
| refuses or blocks this installation after 7 days | No data on how long relays refuse one address | refused rounds per relay and answer over the same 7 days |
| 5 candidate attempts over 7 days | Junk URLs are now mostly aliases, not failures | candidates by outcome in the first month |
| alias test: 10 events, 0.9 overlap, `until = now − 300` | Built from the corpus, not from synchronous live REQs | steps 1-3 on the 746 bot-hit hosts and on hosts with real paths (haven, `hypertuna.com`, `lang.relays.land`) |

Release: v0.3 (states, health, the full life cycle, one executor, collect's connection rows as evidence, the refused and the block rules), v0.4 (`relay alias`, the starting states of an import), v0.5 (alias transitions from the live test).
Decides: R-35, C-CEN-10, C-CEN-21.

<a id="checks"></a>
## Checks

Each fact is measured at its real level. Why: 19,286 URLs are 1,969 hosts and 1,131 IPv4 addresses (measured); keyed by URL, host facts repeat about ten times and can disagree with themselves across the paths of one host.

| Check | Level | What it does exactly | Networks | Default | Timeout (start value) |
|---|---|---|---|---|---|
| `open` | relay | Dial through the dial guard, TCP, TLS for `wss`, WebSocket upgrade until 101, on a fresh connection (never a socket of collect). `ms` = from dial start to upgrade complete (DNS + TCP + TLS + upgrade). Records the address and family (v4/v6) used. | all | on (v0.3) | clearnet 10 s, tor 30 s, i2p 45 s, loki 30 s |
| `read` | relay | On the `open` socket: `["REQ", <sub>, {"limit":1}]`. `ok` when `EOSE` or a matching `EVENT` arrives. `ms` = REQ sent → first `EVENT` or `EOSE`. `events` = events before `EOSE` (0 or 1). `CLOSED` with a prefix: `fail` with that reason. An `AUTH` challenge is not answered: the census reads as an anonymous client (R-39). The status of `read` is the measurement; health uses the round outcome of [life cycle](#health-evidence), where `CLOSED auth-required:` is an answer. | all | on (v0.3) | 10 s |
| `write` | relay | The write probe: see [write probe](#write-probe). `ms` = EVENT sent → OK. | all | off | 10 s |
| `stored` | relay | Read-back of the probe event on a second connection. | all | with `write` | 10 s, one retry after 2 s |
| `retained` | relay | Read of the previous probe events before the new write. | all | with `write` | 10 s |
| `nip11` | relay | HTTP GET of the relay URL with `https` for `wss` and `http` for `ws`, path kept, header `Accept: application/nostr+json`. Body at most 1 MiB. Redirects per the dial guard. `ok` when the status is 200 and the body is a JSON object. Stores the raw body by sha256 in `docs` and the extracted fields in the row. | all | on (v0.5) | 10 s |
| `http` | relay | No extra request: the status and `Server` header of the upgrade response of `open`. `Server` is stored up to 64 characters. | all | on (v0.5) | — |
| `dns` | host | Full resolution of the host name with the system resolver: A, AAAA, CNAME, NS, and the PTR of the first A record. Lists sorted. The resolver TTL is not stored (it is the remaining cache time: 98% "changes", no meaning, measured). | clearnet | on (v0.5) | 5 s |
| `ssl` | host and port | One TLS handshake with SNI and chain verification for the host name. The certificate is read from the same handshake, verified or not. `verify` holds the result: `ok`, `expired`, `not-yet-valid`, `hostname`, `untrusted`, `self-signed`, `incomplete-chain`, `revoked`, `error`. Status `ok` only when `verify = ok`; otherwise `fail` with reason `tls` and the `verify` value. | clearnet `wss` | on (v0.5) | 10 s |
| `net` | address | Lookup of the address in the user's ASN database: ASN, AS organisation, announced prefix. | clearnet | when `asn_database` is set | — |
| `geo` | address | Lookup of the address in the user's geo database: country, latitude and longitude as given, accuracy radius. | clearnet | when `geo_database` is set | — |

Rules:

- **One handshake for TLS.** The `ssl_valid` boolean of the Python predecessor came from two separate operations and flipped on 17,153 of 18,206 relays in the corpus (measured). The `verify` result of one handshake replaces it. For `collect`, a certificate error is a connection failure: no session opens over an invalid certificate ([collect.md#dial-guard](collect.md#dial-guard)). The `ssl` check records the certificate facts; no AUTH and no NIP-66 publication is ever sent over an unverified certificate.
- **Address-level checks run on change.** `net` and `geo` run when an address is first seen by `dns` or `open`, and again when the database edition changes. A changed address in a `dns` check makes them run in the same round. The result goes to `ip_info`, keyed by (address, edition). Its observation time for publication is the time of the latest `dns` check that returned the address.
- **Dependencies.** If `open` fails, `read`, `write`, `stored`, `retained` and `http` are `skip` with reason `dependency`. `nip11` still runs (it is a separate HTTP request and tells why a relay is down). `stored` runs only after `write` is `ok`.
- **Not applicable.** `dns`, `ssl`, `net`, `geo` on overlay networks, and `ssl` on `ws`, are `skip` with reason `not-applicable`.
- **NIP-11 fields used elsewhere.** `software`, `version`, `supported_nips`, `pubkey`, `self`, `limitation.*` (`max_message_length`, `max_subscriptions`, `max_limit`, `max_event_tags`, `max_content_length`, `auth_required`, `payment_required`, `restricted_writes`, `min_pow_difficulty`, `created_at_lower_limit`, `created_at_upper_limit`), `attributes`, `tags`, `language_tags`, `payments_url`, `fees`. Conformance errors are counted with the NIP-11 conformance rules v1 and stored with `rule_version`. The census is the only role that fetches NIP-11, from v0.5. Before v0.5 nothing fetches it: collect takes the page size and the frame limits from what its probe measures ([collect.md#class](collect.md#class)), and the run harnesses of v0.2 and v0.3 take the software family from the NIP-11 documents of the corpus.
- **Default set.** `open` and `read` from v0.3; `nip11`, `http`, `dns`, `ssl` from v0.5. `net` and `geo` turn on when the user gives the databases. `write`, `stored` and `retained` only with `write_probe = true`.
- **What the relay sees.** Every connection and HTTP request of a check carries the `User-Agent` of [identity](#identity), and counts in the connection budget and the per-address table of [pace](#pace).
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

Release: v0.3 (`open`, `read`), v0.5 (the other checks).
Decides: R-32, C-CEN-7.

<a id="check-result"></a>
## The result of a check

One row per check per subject per round in `checks` (ClickHouse), never updated, never deleted, never re-dated. Key order `(type, host, relay, at)`; `relay = 0` for host-level and address-level rows. Two writers: the census, and from v0.3 collect, which writes one `open` row and one `read` row for each new connection it opens to a relay ([life cycle](#health-evidence)).

| Field | What it holds |
|---|---|
| `type` | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo` |
| `relay`, `host` | relay id (0 at host and address level), host id (always set) |
| `at` | start of the check, ms |
| `port` | `ssl`: the port of the handshake; 0 otherwise |
| `round`, `monitor`, `method` | round id (0 in collect rows: the census assigns them to a round by `at`); vantage id of this installation; version of the check definition (raised when a probe changes): census definitions are numbered from 1 (`census-v1` = 1), collect definitions from 128 (`collect-v1` = 128) |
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
- `unknown`: the result cannot be held against the relay: the round failed the canary, or the fault is on the census side. Kept for diagnosis, never counted as relay evidence, never published. A collect row is written before its round is judged, so it keeps the status it was written with; a collect row whose `at` falls inside a round stored as `unknown` is never evidence, whatever its status ([canary](#canary)).

Collect rows are evidence for the life cycle only. `relay_latest`, `relay_health_day`, `open_success` and publication read the census rows (`method` below 128).

Reason list (closed, versioned with `method`):

| Group | Values |
|---|---|
| connection | `timeout`, `dns`, `port-closed` (TCP connection refused: nothing listens), `unreachable`, `tls`, `http`, `protocol` |
| relay answer (NIP-01 `OK` and `CLOSED` prefixes, as written; NIP-42 adds `auth-required`) | `auth-required`, `payment-required`, `pow`, `restricted`, `blocked`, `rate-limited`, `invalid`, `unsupported`, `duplicate`, `mute`, `error` |
| write probe | `missing`, `replaced`; `after-auth` as the qualifier of an `ok` write |
| not run | `disabled`, `not-applicable`, `no-database`, `dependency`, `monitor` |
| local | `blocked-address` (dial guard), `monitor` (census side) |

An unknown prefix from a relay is stored as `error` with the text in `reason_text`. `duplicate` on a write is `ok`.

Release: v0.3 (`open`, `read` and the reason list), v0.5 (the reasons of the other checks)

<a id="refused"></a>
**The `refused` class.** Some answers mean "this relay is alive and does not want this installation now". They form one class, `refused`, defined once in `core` and used by both roles:

| Answer | Stored as |
|---|---|
| HTTP 429 or 403 on the WebSocket upgrade | `open` `fail`, reason `http`, `http_status` 429 or 403 |
| HTTP 503 on the upgrade **with** a `Retry-After` header (the relay says when to come back) | `open` `fail`, reason `http`, `http_status` 503, `reason_text` = the `Retry-After` value |
| `CLOSED` with `rate-limited:` | `read` `fail`, reason `rate-limited` |
| a `NOTICE` that contains `rate`, `limit` or `slow` and no other answer to the `REQ` | `read` `fail`, reason `rate-limited`, `reason_text` = `NOTICE` (the text itself is never stored or logged) |

HTTP 503 without `Retry-After` is not in the class: it is a failed round like any failed connection, so a dead relay behind a proxy that answers 503 still becomes `down` and then `dormant`.

The stored row is the fact; the class is read from it. A round with a `refused` answer **never changes health**: it is neither answered nor failed ([life cycle](#health-evidence)), it never counts toward `down` or `dormant`, and it is never published. It sets the per-host pause of [collect.md#backoff](collect.md#backoff) (from `Retry-After`, or the millisecond parameter of `rate-limited`, NIP-01, at least 60 s, doubling up to 6 h), which collect and census both obey, because the common relay limits are per IP address. Why: a rate limit is the relay operator's polite "slow down", and the most common relay software sends it on the upgrade. khatru's default allows 1 new connection per 5 min per IP after a burst of 100 and answers HTTP 429 beyond it (`fiatjaf/khatru`, `policies/sane_defaults.go`). The Python monitor, at about one connection per 4.6 h, got HTTP 429 from 36 hosts, 503 from 41, 403 from 17, and a `rate-limited` text from 18 (measured, audit study 4, corpus `nip66_rtt` logs). Read as failures, these relays would turn `down` and then `dormant` while they were up.

**Dial guard refusals.** A check that the dial guard refuses is `fail` with reason `blocked-address`. For `open` it counts as a failed round in the [life cycle](#life-cycle): the relay cannot be reached under the rules, so it goes `down` and then `dormant` like any unreachable relay. It is never published ([nip66.md#internal-model](nip66.md#internal-model)).

**Local faults.** These are census-side faults: status `unknown`, reason `monitor`. A SOCKS5 proxy that refuses the connection. An OS "network is unreachable" error (`ENETUNREACH`), which means the census host has no route for that family. Why: in the corpus 70,203 rows of "network is unreachable" were recorded as relay failures (measured); they were almost certainly a missing IPv6 route on the monitor.

**Content-addressed documents.**

| Table | Key | What it holds |
|---|---|---|
| `docs` | sha256 of the raw NIP-11 body | the raw bytes and the first time seen. Global, not per relay: the 536 one-document hosts of the corpus store each document once. Change detection uses `doc_norm`, a hash that drops `limitation.created_at_lower_limit` and `limitation.created_at_upper_limit`, which some relays recompute per request (3,784 distinct documents become 2,230 without them, measured). |
| `certs` | SHA-256 fingerprint of the DER | the DER bytes and parsed columns: subject CN, SAN list, issuer organisation, issuer CN, not before, not after, key type |
| `ip_info` | (address, database edition) | ASN, AS organisation, prefix, country, latitude, longitude, accuracy radius in km |

No other check result is a document: DNS answers are sorted typed lists in the row (331,184 distinct DNS documents of the corpus become 6,972 without the TTL and with sorted lists, measured).

The `checks` and `rounds` tables hold kept data from v0.3, with `open` and `read` rows of the census and of collect; the other check types add rows to the same tables at v0.5, with no change of columns.

Release: v0.3 (`checks`, `rounds`, the reason list, the `refused` class, collect rows with `method = collect-v1`), v0.5 (`docs`, `certs`, `ip_info`).
Decides: R-33.

<a id="canary"></a>
## A local fault is not a relay fault

Before a round counts, the census proves that its own network works. Without this, one hour without network on the census host would write false `down` periods into `relay_state_log`, which is kept data from v0.3. So the canary is part of the minimal loop.

- **Round.** A round is a slice of 5 min (start value), from `started` to `finished` of its `rounds` row. Each relay has its `open` + `read` check in every sixth round ([cadence](#cadence)); a collect row ([life cycle](#health-evidence)) belongs to the round whose slice holds its `at`.
- **Canary relays.** A pool of 9 `active` relays with the most answered rounds in the last 7 days, on 9 different hosts, chosen again each day. Each probe uses 3 of them in turn, so one canary relay gets 4 probes an hour and stays inside the budget of [pace](#pace). Until 7 days of rounds exist, the first 9 lines of `seeds.txt` (one URL per host). `[census] canary = [URL, …]` sets the pool by hand.
- **Canary probe.** `open` and `read` on 3 canary relays, and a fresh resolution of their host names by the system resolver. The probe passes when 2 of 3 relays answer and DNS answers.
- **When.** At each round boundary: one probe ends a round and starts the next. The results of a round are applied when the probe at its end has passed.
- **Mass-failure guard.** If more than 50% of the relays that were `up` and had a round in this round fail it, the round is unknown even when the canary passed (start value). Collect rows count here too: a local fault cuts collect's sockets as well.
- **Unknown round.** If a canary probe or the guard fails, the round is `unknown`: the census stores its own `fail` rows as `unknown` with reason `monitor`, `ok` rows stay `ok`, no state or health change is applied, and nothing is published from it. collect's rows of that slice are already written and stay as they are; the census discards them by time, and the run of failed collect connections ends. The round row in `rounds` (round, monitor, started, finished, canary result, status `ok` or `unknown`) says so, and every later reader of `checks` as evidence applies the same rule from it.
- **Gaps.** A time with no `rounds` row (the census was stopped) judges nothing: collect rows written then are never evidence, because no round holds them.
- **Per family.** The canary runs over IPv4, and over IPv6 when the host has an IPv6 route. When the IPv6 canary fails and the IPv4 one passes, IPv6 connection failures are `unknown` with reason `monitor`, and relays reachable only over IPv6 keep their health.

```
2026-12-09T14:10:02Z WARN census round 1733: canary 0/3 reachable, DNS timeout
2026-12-09T14:10:02Z WARN round 1733 unknown · 318 relays not judged · nothing published
2026-12-09T14:15:01Z INFO census round 1734: canary 3/3 ok · resumed
```

Logs are text on a terminal and JSON when stderr is not a terminal.

Release: v0.3.
Decides: C-CEN-11.

<a id="cadence"></a>
## Cadence

Not every fact changes at the same speed. Latency changes from minute to minute; a certificate every 60 to 90 days. There is one schedule and no configuration key for it: how often the census connects is a matter of politeness to relays and of how fast `down` is known, not of the size of the machine (the whole census is a few KB/s, [costs](#costs)).

| Check | Level | `active` · up / flaky | `active` · down | `dormant` | candidate | From |
|---|---|---|---|---|---|---|
| `open` + `read` | relay | every 30 min, on a fresh connection | the retry ladder of [collect.md#backoff](collect.md#backoff) (doubling from 2 s to 15 min in the first hour of failure, then 1 h, then 6 h), only for relays that collect does not read; for the others, collect's connection rows are the rounds | once a day | the attempt ladder of [validation](#validation) | v0.3 |
| `nip11` | relay | 1 h (a `docs` row only on change) | at the first answered round | with the dormant re-check | at validation | v0.5 |
| `http` | relay | 6 h (from the `open` of that round) | 6 h | with the dormant re-check | at validation | v0.5 |
| `dns`, `ssl` | host | 6 h | 6 h | with the dormant re-check | at validation | v0.5 |
| `net`, `geo` | address | on a new address or a new database edition | same | same | — | v0.5 |
| `write` + `stored` + `retained` | relay | the `h` slot every 6 h, the `d` slot once a day, if on ([write probe](#write-probe)) | — | — | — | v0.5 |

All intervals are start values; the 7-day run of v1.0 sets the `open` + `read` interval from the run lengths of failures. A host-level check runs at the fastest cadence any relay of that host needs. A relay whose host is paused after a `refused` answer gets `skip` with reason `monitor` until the pause ends. A relay that blocks this installation (7 days of HTTP 403 only, [life cycle](#life-cycle)) is checked once a day.

Why 30 min and not every round: for the relays that collect reads, collect's live socket gives the fast signal for free ([life cycle](#health-evidence)); a fresh connection every 5 min would cost each relay 288 connections a day per installation, exactly khatru's refill rate of 1 new connection per 5 min per IP, so every reconnect of collect would then spend the relay's burst. The Python monitor connected about once per 4.6 h, and nostr.watch re-checks a healthy relay when its result is 1 day old (measured, audit study 4, `ref/nostr-watch` relaymon configuration).

Release: v0.3 (`open` + `read`), v0.5 (the other checks).
Decides: C-CEN-9.

<a id="pace"></a>
## Pace per host and per address

The census never probes the relays of one host together, and never puts one machine under load. Its connections and collect's go to the same relays from the same address, so both roles count in the same limits.

1. **Spread.** Each relay has a fixed offset in the 30-min interval: `hash(relay id) mod 30 min`. Fifty real relays on one host spread over the interval.
2. **Per relay and per host: the shared budget.** Every census connection and HTTP request counts in the connection budget of [collect.md#limits](collect.md#limits), together with collect's: at most 12 new connections per relay per hour, and at most 60 new connections per host per hour from all roles together (start values; the 7-day run of v1.0 sets the final values). The census alone uses 2 per relay per hour. When a host with many relays would pass the host ceiling, the census lengthens its interval for that host: the interval becomes the smallest multiple of 30 min that keeps the host under the ceiling, and `relay show` prints the longer interval. Example: a host with 40 active relays gets 60 min (estimate, without collect's connections). For a relay that collect reads, a longer interval costs little, because collect's socket gives the fast signal. A `refused` answer always wins over the budget: the host pause applies whatever budget is left. Inside the budget the census keeps at most 2 connections to one host at the same time, and at least 1 s between two connection starts (start values). Host names are compared in lower case after the URL rules.
3. **Per resolved address: the one table.** The census uses the per-address table of [collect.md#limits](collect.md#limits): its connection opens count in the opens per second of an address, and its short check connections count in the other sockets of that address (census 4, collect 12). An address inside the published CDN ranges is exempt from the per-address socket cap; every other rule still holds. The ranges are one small file shipped in the release, `config/cdn-ranges.txt`, built by `gates/seeds/` from the address lists that CDN providers publish (Cloudflare first), refreshed with the seed list before each release and checked for age by the same release check ([seed list](#seeds)). No ASN database and no file from the user is needed. Why the exemption: thousands of unrelated hosts share CDN addresses (3,993 corpus URLs on Cloudflare, measured). Why the cap: one non-CDN address of the corpus carries 52 host names and 1,522 URLs, another 20 hosts and 288 URLs; 8 addresses carry 10 or more hosts (measured, audit study 4, corpus `nip66_dns`).
4. **Refusals.** A `refused` answer ([check result](#refused)) pauses the whole host for both roles ([collect.md#backoff](collect.md#backoff)). The relays of a paused host get `skip` with reason `monitor` until the pause ends; no health changes.
5. **Parallel checks per network:** clearnet 200, tor 20, i2p 10, loki 10 (start values).

Round load: each 5-min round checks about one sixth of the relays: 300 answering relays × 1 s / 200 + 330 silent relays × 10 s / 200 ≈ 18 s (estimate, at 1,800 answering and 2,000 silent relays).

Release: v0.3 (spread, the shared budget and table, refusals), v0.5 (overlay networks).
Decides: R-32, C-CEN-9.

<a id="write-probe"></a>
## The write probe

The only way to know whether a relay accepts, stores and keeps an event from an unknown honest key. Off by default: `[census] write_probe = true` turns it on. An `OK` does not prove storage: in the Python monitor the ephemeral probe was read back on 48% of strfry relays and on 0% of chorus relays (measured), because strfry keeps ephemeral events for 300 s and chorus never stores them. It measured the software.

Three facts for each probe event:

| Order | Fact | `type` | How | Result |
|---|---|---|---|---|
| 1 | accepted | `write` | Send the new probe event; wait for `OK` | `ok` (`OK true`, also `duplicate:`); `fail` with the prefix |
| 2 | stored | `stored` | After `OK true`, on a **second** connection (authenticated when the read-back rule under "AUTH, payment, PoW" says so): `["REQ", s1, {"ids":[<new id>]}]`; if absent, once more after 2 s | `ok`; `fail` `missing`; `skip` `not-applicable` for an empty answer after an `after-auth` write; `skip` `dependency` if the read itself failed |
| 3 | retained | `retained` | Slot `h`: 1 h after the write. Slot `d`: just before the next `d` write, about 24 h later. `["REQ", s2, {"ids":[<id of this slot>]}]` and `["REQ", s3, {"kinds":[30078], "authors":[<probe key>], "#d":[<slot>]}]`, on a new connection, authenticated by the same rule | `ok` with `probe_age_s` = now − `created_at` of the event found; `fail` `missing` (id and address gone); `fail` `replaced` (the address holds another id); `skip` `not-applicable` for two empty answers after an `after-auth` write |

Why a second connection: a relay can answer from a per-connection cache, or deliver to live subscribers without storing. Why the `d` read comes before the next `d` write: the new event replaces the old one. Retention at about 1 h needs one read 1 h after a write, not a write every hour; acceptance and `rtt-write` change rarely.

The event:

```json
{
  "kind": 30078,
  "pubkey": "<probe key of this installation>",
  "created_at": 1796825112,
  "tags": [["d", "nip66-probe:h"], ["expiration", "1796835912"]],
  "content": "BigBrotr write probe. One event per slot, replaced every 6 h (slot h) or every day (slot d). How BigBrotr reads relays: https://bigbrotr.com/operators"
}
```

- **Kind 30078** (NIP-78, addressable, registered): each write replaces the previous one for (key, kind, `d`). A registered kind is refused less often by kind allow-lists than an invented one.
- **Slots.** `nip66-probe:h` every 6 h (start value). `nip66-probe:d` once a day, in place of one `h` write. So 4 writes per relay per day, and at most 2 stored events per relay per probe key, ever. The `h` slot measures retention at about 1 h, the `d` slot at about 24 h. The content names no other key of the installation.
- **Expiration.** `h`: `created_at` + 3 h; `d`: `created_at` + 3 days. The retention read comes before expiry, so a missing event is a real deletion. The tag is added only when the relay's NIP-11 declares NIP-40 (NIP-40: clients SHOULD NOT send expiration events to relays that do not support it). 13,779 of 16,046 relays declare NIP-40 (measured). Relays without NIP-40 keep one event per slot until it is replaced.
- **No NIP-09 deletion.** A kind 5 event is itself stored for ever and doubles the footprint.

**The probe key.** The probe signs with `probe_key`, never with `identity_key` ([keys](#keys)). The user makes it with `bigbrotr key new probe` when turning the probe on; with `write_probe = true` and no key file, census does not start (exit 2) and prints that command. A kind 0 for the probe key says only "BigBrotr write probe" with the operators page, never names the identity key, and goes to the canary relays, once a day at most and only on change. Why stable: it measures "an unknown but honest key"; allow-list and web-of-trust relays answer `restricted` or `blocked`, which is the correct public fact; operators can identify, allow or block it. Why not the identity key: relays that allow-list known monitors would answer "open", which is false for the public.

**AUTH, payment, PoW.**

- `auth-required` on `EVENT`: stored. The census then authenticates with the probe key (NIP-42), never with the identity key, and retries once. The second answer is the result, with `after-auth` in `reason` when it is `ok`. Storage keeps both answers. NIP-78 says relays SHOULD require AUTH for kind 30078, so an `auth-required` from the probe alone never sets the NIP-66 requirement `auth` ([nip66.md#layer-1](nip66.md#layer-1)).
- **Read-backs.** Kind 30078 is in the `restricted` set of [collect.md#restricted](collect.md#restricted): NIP-78 says relays SHOULD serve it only to its authenticated author, so an anonymous empty answer proves nothing. When the write needed AUTH (`after-auth`), or the relay's NIP-11 lists NIP-42 in `supported_nips`, both read-backs (`stored` and `retained`) run on connections authenticated with the probe key, which is the author. An authenticated read-back that finds the event is `ok`. An empty read-back after an `after-auth` write is `skip` with reason `not-applicable`, never `missing`: the relay may serve the kind only on terms the probe cannot see. An empty read-back after a write that needed no AUTH is `missing`. The probe never answers AUTH with the identity key.
- `payment-required`: never paid; stored as the result.
- `pow`: never mined; stored with the difficulty from the message or from NIP-11 `min_pow_difficulty` in `reason_text`. PoW write probes are a later row (trigger: a user asks for writability on PoW relays).

**Limits.**

- At most 4 writes per relay per day, the daily slot included.
- Only on `active` relays with health `up` or `flaky`. Never on `dormant`, `alias` or `blocked` relays, and never on a relay that refuses this installation.
- After a `rate-limited` answer to a write, no probe on that relay for 24 h; a `refused` answer also pauses the host ([check result](#refused)).
- At 1,500 relays: 6,000 writes per day and about 12,000 short reads (estimate: 1,500 relays × 4 writes, each with 2 reads on their own connections).

**What cannot be known.**

- Whether others can read the event. The relay may serve it only to this address, or only to the authenticated author (a shadow ban).
- Whether other kinds, keys, sizes or contents get the same treatment. Retention can depend on kind, key reputation and payment.
- The real storage. "Present" may come from a cache or from one replica of a cluster. "Missing" may be another replica behind a load balancer, a reset, a purge, a retention policy, or a relay that keeps only the newest version of an addressable event (which is correct).
- Retention between reads. Only bounds: "kept at least 1 h" (slot `h`), "kept at least 24 h" (slot `d`).
- Retention beyond 24 h: the slots are replaced.

Open: the probe kind (30078, or a dedicated addressable kind proposed upstream if many relays apply the NIP-78 AUTH rule) and the AUTH behaviour wait for the live test (R-36).

Release: v0.5.
Decides: R-36, C-CEN-8.

<a id="networks"></a>
## Networks

Overlay networks go through a SOCKS5 proxy in a container next to BigBrotr. The dial guard never sends an overlay name to public DNS.

| Network | Proxy | Open timeout (start value) | Parallel checks (start value) | Checks | Release |
|---|---|---|---|---|---|
| clearnet | none | 10 s | 200 | all | v0.1 (collect), v0.3 (census) |
| tor | `socks5h://tor:9050` (`BIGBROTR_TOR_PROXY`) | 30 s | 20 | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http` | v0.5 |
| i2p | `socks5h://i2pd:4447` | 45 s | 10 | as tor | later row |
| loki | `socks5h://lokinet:1080` | 30 s | 10 | as tor | later row |

Timeouts are the Python predecessor's defaults; parallelism values are start values. `dns`, `ssl`, `net` and `geo` have no meaning behind a proxy (no public address, usually no certificate): `skip` with reason `not-applicable`.

- **Tor off by default.** `networks = ["clearnet", "tor"]` in `[collect]` turns it on; `config env` then gives the `tor` service `scale: 1` ([deploy.md#services](deploy.md#services), [config.md](config.md)); the file that `init` writes carries this line as a comment. `.onion` candidates are recorded anyway, so turning Tor on later validates them at once.
- **Proxy down.** A proxy that does not accept the connection is a local fault (`unknown`, reason `monitor`); `bigbrotr doctor` names the missing Compose profile.
- **I2P and Lokinet** are a later row. Trigger: a measurable population (the NIP-66 feed today has 5 Tor, 0 I2P and 0 Lokinet relays, measured 2026-12). The URL rules already validate their names, so their candidates are recorded from v0.3.

Open: Lokinet is a network tunnel with its own DNS, not a SOCKS5 proxy; the container may need its own SOCKS server (not verified).

Release: v0.5 (Tor), later row (I2P, Lokinet).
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

Release: v0.5.
Decides: C-CEN-19, C-CEN-20.

<a id="keys"></a>
## Keys

An installation has at most two Nostr keys. Neither is the user's personal key. This section is the one place that says what each key is for; the rules for loading a secret file are in [security.md#secrets](security.md#secrets), the Compose wiring in [deploy.md#secrets](deploy.md#secrets).

| Key | File | Made by | Used for | Never used for |
|---|---|---|---|---|
| `identity_key` | `BIGBROTR_IDENTITY_KEY_FILE` | `init` (from v0.3; used from v0.5); `bigbrotr key new identity`; `bigbrotr key import identity <file>` | the installation's one name on the network: it answers NIP-42 for collect reads when `[collect] auth = "on"` ([collect.md#auth](collect.md#auth)), and signs the NIP-66 kinds 30166, 10166, 10002 and the kind 0 when `[census.publish] enabled = true` ([nip66.md#enable](nip66.md#enable)) | the write probe |
| `probe_key` | `BIGBROTR_PROBE_KEY_FILE` | `bigbrotr key new probe`, when the user turns `write_probe` on | the write probe events, their kind 0, and NIP-42 for probe writes only ([write probe](#write-probe)) | NIP-66, collect AUTH |

- **Override for publishing.** `[census.publish] key_file` names another key file that signs the NIP-66 events in place of `identity_key`, for a user who already runs a public monitor key. AUTH still uses `identity_key`.
- **One rule of separation.** The probe key is never the identity key, and never the key of `key_file`. Both roles check it at start, and `config check` reports it as an error (exit 2). Why: relays that allow-list known monitors would answer "open" to the probe, which is false for the public. No other pair must differ.
- **Why AUTH and NIP-66 share one key.** Both mean "this installation speaking". A relay operator who sees an AUTH and NIP-66 events about the relay from the same npub can connect them; two npubs would hide that. Data read after AUTH is kept apart (`access = auth`, [collect.md#sessions](collect.md#sessions)), so a monitor allow-list cannot pollute any anonymous answer.
- **Stable, never per session.** The keys stay the same until the user replaces them. Three kinds of AUTH relay exist: (i) any key is accepted (AUTH only to stop anonymous scraping): a stable key gets everything, and the operator can recognise and ban it; (ii) a member list or payment (NIP-43, paid relays): only a key the relay admitted works, so the user imports that key with `key import identity`; (iii) reads for the involved key only (NIP-17: relays SHOULD serve kind 1059 only to the p-tagged user; strfry's shipped configuration does this for kinds 4 and 1059; NIP-78: kinds 78 and 30078 only to their authenticated author): no installation key gets anything, by design. These four kinds are the `restricted` set of [collect.md#spot-checks](collect.md#spot-checks): no session of this installation, anonymous or authenticated, ever claims their absence. The write probe is the one exception where an installation key is the author ([write probe](#write-probe)). A key per session gains nothing in (i), fails in (ii), and only escapes key bans. A key derived per relay is a later row (trigger: a user asks for AUTH without a linkable identity).
- **AUTH is off by default.** About 2 to 5% of relays declare AUTH: 41 of 1,960 hosts with a NIP-11 document say `auth_required: true` (2.1%, measured, audit study 4, corpus), and 78 of 1,476 relays (5.3%) carry `R auth` in the live NIP-66 feed (measured, audit study 4, 25 monitors, read 2026-12-10). The largest AUTH-gated class of events, direct messages, is closed to every installation key (case iii).

**Commands** ([cli.md#key](cli.md#key) has the grammar). `bigbrotr key show` prints the npub of each key, the roles that use it, its file, and the time it was made; at v0.3 and v0.4 it prints "used from v0.5" in place of the roles, because no role uses a key before v0.5, and it is the way to make the off-host copy of the key that `init` wrote. `bigbrotr key new identity` and `bigbrotr key new probe` write a new key file; replacing an existing key prints a warning that relays which allow-listed the old key must be told, and that NIP-66 events signed by the old key stay under the old npub. `bigbrotr key import identity <file>` copies a key the user already has, for example one registered on a paid relay. The commands run in the CLI container, which writes into the `secrets/` folder of the installation; collect and census only read keys, because their container file systems are read-only. A missing key file that a setting needs stops the role with exit 2 and the command that makes it.

**File format.** One format for both keys: one line, either a bech32 `nsec1…` string or 64 hexadecimal characters, with an optional final newline and nothing else. `init` and `key new` write the `nsec` form. `init`, `key new` and `key import` write the file with mode 0600 ([security.md#secrets](security.md#secrets)). Every other content is refused with exit 2. No table copies the public parts: `key show` reads them from the files, and each role logs the npub of every key it loads at start, so a key change is visible in `key show` and in the logs ([data.md#postgresql](data.md#postgresql)).

Release: v0.3 (`init` makes `identity_key`; `key show`, which prints "used from v0.5"; `key new identity`; `key import identity`), v0.5 (`key new probe`, the probe key, AUTH, publication).
Decides: R-36, R-39.

<a id="identity"></a>
## What a relay operator sees

An installation always says what it is. Whether it also says who runs it is the user's choice.

**`User-Agent`.** Every WebSocket upgrade and every HTTP request (NIP-11, directories) of collect and census sends:

```
User-Agent: bigbrotr/0.5.0 (+https://bigbrotr.com/operators)
User-Agent: bigbrotr/0.5.0 (+https://bigbrotr.com/operators; mailto:relays@example.org)   # with [identity] contact
```

The text is one constant in `core`: the software name, the version, the operators page, and the contact when `[identity] contact` is set. Never a browser `User-Agent` and never a random one: an operator who wants to limit or block BigBrotr can do it by this token.

**The `[identity]` table** (optional; keys in [config.md](config.md)): `name`, `contact` (a URI: `https:`, `mailto:` or `nostr:npub1…`), `nip05`.

| What the operator sees | Without `[identity]` | With `[identity]` |
|---|---|---|
| `User-Agent` | software, version, operators page | the same, and the contact |
| AUTH (only with `auth = "on"`) | the identity npub | the same npub |
| NIP-66 events (only with publishing on) | signed by the identity npub; no kind 0 | the same, and a kind 0 of that npub with `name`, `nip05`, and an `about` that names BigBrotr, the operators page and the contact |
| `config check` | `relays see: bigbrotr 0.5.0, no operator contact` | `relays see: bigbrotr 0.5.0, contact mailto:relays@example.org` |

No name is ever invented for the user (P12): without `[identity] name`, no kind 0 is published.

Release: v0.3 (`User-Agent` without contact), v0.5 (the contact)

<a id="operators"></a>
**The operators page** (`https://bigbrotr.com/operators`, a page of the documentation site, one constant in the binary). It is written for a relay operator, not for a user, and says:

- what one installation asks of a relay: one live subscription; one history subscription with one page in flight (paged `REQ` or NIP-77); one census `open` + `read` every 30 min on a fresh connection; from v0.5 a NIP-11 GET every hour; a write probe of 4 events a day, kind 30078 with an expiration, only when its user turns the probe on;
- how often at most: the connection budget of [collect.md#limits](collect.md#limits) (start values: 12 new connections per relay per hour, 60 per host per hour);
- how to slow it: HTTP 429, HTTP 503 with a `Retry-After` header, or `CLOSED` with `rate-limited:` and the NIP-01 parameter. BigBrotr pauses the whole host, doubles the pause up to 6 h, and never reads this as "down" ([check result](#refused));
- how to block it: HTTP 403 on the upgrade for the `User-Agent` token `bigbrotr`, or an IP block. A relay that refuses for 7 days is shown as "refuses this installation", not as dead. After 7 days of HTTP 403 only, an installation stops collecting from the relay and connects once a day to see whether the block has ended ([life cycle](#life-cycle));
- how to reach the person who runs an installation: the contact in the `User-Agent`, when its user set one. The project itself cannot reach installations: there is no telemetry;
- what BigBrotr never does: pay, mine proof of work, publish without its user's setting, change its key per session, hide its `User-Agent`.

No NIP lets a relay say "do not read me", and BigBrotr does not read `robots.txt`; that is a later row (trigger: a relay operator asks).

Release: v0.3 (`User-Agent` without contact, the operators page), v0.5 (`[identity]`, the contact, the kind 0).
Decides: R-39.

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
| the canonical mapping | PostgreSQL, with a ClickHouse dictionary | `relay → canonical`, one version per change of alias state, the identity until the first alias ([what a relay is](#relay-identity)); name and DDL in [data.md](data.md) |
| `relay_status` | PostgreSQL | the per-host pause and the connection counts that both roles obey, `refused_since` (written by the census), the time of the last event on collect's live socket, and status counters such as `failed_run`; never evidence of health (columns in [data.md#postgresql](data.md#postgresql)) |
| `job` | PostgreSQL | discovery positions per source |
| `outbox` | PostgreSQL | signed NIP-66 events, exact bytes ([nip66.md#outbox](nip66.md#outbox)) |
| `relays`, `hosts` | ClickHouse | copies of the registry rows for joins |
| `rounds` | ClickHouse | one row per round: round, monitor, started, finished, canary result, status |
| `checks` | ClickHouse | [check results](#check-result) of the census, and collect's connection rows (`method = collect-v1`) |
| `docs`, `certs`, `ip_info` | ClickHouse | [documents](#check-result) |
| `alias_tests` | ClickHouse | one row per alias test ([alias row](#alias-row)) |
| `relay_latest` | ClickHouse, derived | latest row per (relay or host, type); updated each round; read by every surface and by publication |
| `relay_health_day` | ClickHouse, derived | per day and relay: state and health at the end of the day, rounds, `open_ok`, `read_ok`, `write_ok`, median times, the NIP-11 document at the end of the day. (The statistics table `relay_day` is a different table: events per relay and day, [statistics.md](statistics.md#relay-day).) |
| `bb.relay_check_latest` | ClickHouse view | the stable public view of `relay_latest`, with host-level results joined to each relay |
| `bb.relay_health_day` | ClickHouse view | the stable public view of `relay_health_day`, with `relay_url` beside the relay id: the SQL path of the 30-day health and latency trend that the web relay page shows (DDL in [data.md](data.md)) |

Release: v0.3 (`relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `relays`, `hosts`, `rounds`, `checks`, `relay_latest`, `bb.relay_check_latest`, the canonical mapping; `relay_status` exists from v0.2), v0.5 (`outbox`, `docs`, `certs`, `ip_info`, `alias_tests`, `relay_health_day`, `bb.relay_health_day`, discovery positions in `job`).
Decides: R-33.

<a id="reading"></a>
## Reading the census

The same measurements, on four surfaces. This section fixes the content; the look is in [web.md](web.md) and [cli.md](cli.md).

**CLI** (`--json` gives the same fields with `"format": "bigbrotr.census.status/1"`):

```
$ bigbrotr census status
census · running since 2026-12-02 09:14 UTC · round 1748 (5 min) · open + read every 30 min · last 1 min 52 s
  registry   19,090 relays · 611 candidates waiting · 2,940 expired · 5,232 aliases
  active      2,183   up 1,742 · flaky 96 · down 345 · unknown 0 · refusing this installation 9
  dormant    16,904   re-checked daily
  blocked         3
  network    up     flaky  down  dormant  median open
  clearnet   1,721  90     331   16,612   212 ms
  tor        21     6      14    292      2,140 ms
  last 24 h  discovered 525 · validated 61 · aliases found 212 · went down 38 · came back 44
  checks     265,180 rows · 0 rounds unknown · canary pool of 9, now nos.lol, relay.damus.io, relay.primal.net
  probe      off (write_probe = false)
  publish    off ([census.publish] enabled = false)
```

`bigbrotr relay show URL` prints state, health, the refusal line and the pace line below when they apply, discovery provenance, the latest result of each check with its time, the aliases of the relay (count and the latest alias test) or, for an alias, its target, and alerts (certificate expiry within 14 days, NIP-11 changed in the last 24 h). Each printed fact is a field of `bigbrotr.relay/1` ([api.md#res-relay](api.md#res-relay)). `bigbrotr relay show URL --checks --since 30d` prints the check history instead, one row per check, as a `bigbrotr.checks/1` page with `--json` (the document of `/-/checks`).

The refusal and pace lines have this exact text (one constant each in `census`; `cli.md#relay` prints them unchanged):

```
refused   refuses this installation since 2026-11-02 (HTTP 429 with Retry-After; host paused until 14:32:10)
pace      checked every 60 min, not 30: host relay.example.com has 40 active relays (host ceiling 60 new connections an hour)
```

The `refused` line appears while the current run of refused rounds is older than 7 days; before that, the line reads `refused   host paused until <time> (<answer>)`. The `pace` line appears only when the host ceiling lengthened the interval.

**SQL** (read-only user, [api.md](api.md)):

```sql
-- latest result of every check of one relay (stable view)
SELECT type, status, reason, at FROM bb.relay_check_latest
WHERE relay_url = 'wss://relay.example.com';

-- health and median open time of one relay over 30 days (stable view)
SELECT day, health, rounds, open_ok, open_ms_p50 FROM bb.relay_health_day
WHERE relay_url = 'wss://relay.example.com' AND day >= today() - 30 ORDER BY day;

-- share of active relays that declare NIP-77, per day
SELECT h.day, round(100 * countIf(has(JSONExtract(d.body, 'supported_nips', 'Array(UInt16)'), 77)) / count(), 1) AS pct_nip77
FROM bb.relay_health_day h JOIN docs d ON d.sha256 = h.doc
WHERE h.state = 'active' GROUP BY h.day ORDER BY h.day;

-- certificates that expire within 14 days (host level)
SELECT h.name, c.not_after, c.issuer_org
FROM relay_latest l JOIN certs c ON c.fingerprint = l.cert JOIN hosts h ON h.id = l.host
WHERE l.type = 'ssl' AND c.not_after < now() + INTERVAL 14 DAY ORDER BY c.not_after;
```

**HTTP** (`/v1/relays/{scheme}/{host}[/{path}]`, sub-resources behind `/-/`, [api.md](api.md)). Times are integer milliseconds with the `_ms` suffix. A check that was not measured is `null`, not absent.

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
  "open_success": { "window": "7d", "attempted": 336, "ok": 331, "refused": 2, "unknown": 0 },
  "links": { "checks": "/v1/relays/wss/relay.example.com/-/checks",
             "docs": "/v1/relays/wss/relay.example.com/-/docs",
             "sessions": "/v1/relays/wss/relay.example.com/-/sessions" },
  "as_of_ms": 1796825200000
}
```

`open_success` gives counts, not an "uptime" percentage: census rounds attempted, answered (`ok`), refused and unknown (both left out of any judgement). The check history is under `/-/checks` with the envelope `{items, next, plan, as_of_ms}` ([api.md#pagination](api.md#pagination)).

**Web** (relay page, [web.md](web.md)): URL, health, network, software, discovery date and source; a strip of the last 4 hours of rounds (answered, failed, refused, unknown); the latest `open`, `read` and `write` values; certificate and DNS (host-level, with the count of relays on the host); what NIP-11 declares; the aliases of the relay; the collection facts from the record (sightings, events only here, history covered, method).

Release: v0.3 (`census status`, `relay show`, `relay list`, `bb.relay_check_latest` with `open` and `read`), v0.4 (`relay show --checks`), v0.5 (every check on these surfaces, `bb.relay_health_day`), v0.6 (HTTP and web).
Decides: C-CEN-21.

<a id="costs"></a>
## What the census costs

With the one schedule of [cadence](#cadence): 1,800 `active` relays on about 1,000 host names, 17,000 `dormant` relays (estimates from the corpus and the Python seeder).

| Item | Value | Status | Calculation |
|---|---|---|---|
| census connections per `active` relay per day | 48 | start value | one `open` + `read` every 30 min |
| `open` + `read` rows per day, active | 172,800 | estimate | 1,800 × 48 × 2 |
| `nip11` rows per day | 43,200 | estimate | 1,800 × 24 |
| `http` rows per day | 7,200 | estimate | 1,800 × 4 |
| `dns` + `ssl` rows per day | 8,000 | estimate | 1,000 hosts × 4 × 2 |
| dormant re-check rows per day | ≈ 34,000 | estimate | 17,000 × 2 (`open` + `read`, daily) |
| collect connection rows | 2 per new collect connection; at most 576 per relay per day | bound from the start values | 12 new connections per relay per hour × 24 × 2; a relay with a steady live socket writes a few; the 7-day run of v1.0 measures the real count |
| census `checks` rows per day, total | ≈ 265,000 | estimate | sum of the census rows above |
| bytes on disk per day | ≈ 16 MB | estimate | about 60 B per compressed row; measured by S28 |
| network traffic | ≈ 0.6 GB per day (≈ 7 KB/s) | estimate | (86,400 active + 17,000 dormant) connections × about 6 KB (TLS handshake, upgrade, one REQ) |
| canary | 12 probes an hour, 4 per pool relay | start value | [canary](#canary) |
| alias re-tests | ≈ 750 endpoint tests (1 connection and 2 REQs each) per 30 days, plus the own tests of `active` path relays on catch-all endpoints | estimate | 746 bot-hit hosts, [re-testing aliases](#alias-retest) |
| write probe, if on | 6,000 writes and ≈ 12,000 reads per day at 1,500 relays | estimate | [write probe](#write-probe) |
| NIP-66 publication, if on | ≈ 10,800 30166 events per day | estimate | [nip66.md#cadence](nip66.md#cadence) |
| parallel connections | 200 clearnet, 20 Tor | start value | [pace](#pace) |
| work per 5-min round | ≈ 18 s | estimate | [pace](#pace) |

At v0.3 only the `open` + `read`, dormant and canary rows of the census exist: about 209,000 rows and 13 MB a day (estimate), plus collect's connection rows.

Release: v0.3 (`open` + `read`), v0.5 (the rest).
Decides: none (costs of C-CEN-7, C-CEN-9).

<a id="exit-tests"></a>
## Tests that close the census

`docs/EXIT.md` holds every pass value and is the one list a release closes against ([../EXIT.md](../EXIT.md)). This section names the gate tests that its rows cite and links the long runs; it keeps no second copy of a pass value.

**Gate tests** (each runs in `tools/gate full` against replay relays; the module is in [code.md](code.md)):

| Release | Test | What it shows |
|---|---|---|
| v0.2 | the vectors of [URL rules](#url-rules) and [dial guard](#dial-guard), and the collision check on the 19,286 corpus URLs | [../EXIT.md#v0.2](../EXIT.md#v0.2), row 8 |
| v0.3 | `cycle::one_executor` | collect runs alone for 7 simulated days against replay relays that die; `relay.state` and `relay.health` do not change. Then the census runs; it alone moves them |
| v0.3 | `cycle::refused_never_judges` | a replay relay answers HTTP 429, 403, and 503 with `Retry-After` on the upgrade, `CLOSED rate-limited:`, and a rate `NOTICE`: after 100 rounds its health is unchanged, both roles obey the host pause (`Retry-After` and the NIP-01 parameter included), and after 7 simulated days `relay show` prints "refuses this installation". A replay relay that answers 503 without `Retry-After` becomes `down`, then `dormant` |
| v0.3 | `cycle::refusing_live_answers` | a replay relay refuses every new connection with HTTP 429 while collect's open live socket keeps receiving events: after 7 simulated days it is not shown as refusing |
| v0.3 | `cycle::blocked_403_daily` | a replay relay answers HTTP 403 to every upgrade: after 7 simulated days it gets one connection a day from the installation and none from collect; its first 101 brings collect back |
| v0.3 | `cycle::health_needs_answer` | a replay relay that returns 101 and never answers a `REQ` becomes `flaky`, then `down`; one that answers `CLOSED auth-required:` stays `up` |
| v0.3 | `cycle::collect_rows_by_time` | collect rows (`method = collect-v1`) of a dying relay make it `flaky`, then `down`; 9 failed collect rows inside rounds stored as `unknown` give no failed round; `relay_state_log` equals what `core::relay_state` computes again from the stored `checks` (both writers) and `rounds` |
| v0.3 | `cycle::outage_drill` | census and collect both run; all egress of the host is dropped for 40 min: the rounds are stored as `unknown`, collect's rows of those 40 min are not evidence, and no relay changes state or health. At v0.5 the same test also proves that nothing is published |
| v0.4 | `cycle::corpus_undecided_dormant` | an import marks an address undecided: it starts `dormant` with reason `corpus-undecided`, and an answered daily re-check leaves it `dormant` |
| v0.4 | `cycle::operator_alias` | `relay alias A --of B` makes A an alias with reason `operator` and a new mapping version; `relay alias A --none` makes it `active` again with another version; a target on another host changes nothing (exit 2). The statistics side of the undo is the test of [data.md#canonical](data.md#canonical) |
| v0.5 | `probe::read_back_authenticated` | a replay relay serves kind 30078 only to its authenticated author: `stored` and `retained` are `ok`, never `missing`; an empty read-back after an `after-auth` write is `skip` `not-applicable` |

**Long runs and loads** (pass values in `docs/EXIT.md`):

- v1.0, the 7-day run on every relay of the registry ([../EXIT.md#v1.0](../EXIT.md#v1.0)). It sets the thresholds of [life cycle](#life-cycle) and [cadence](#cadence). Its census part reads `checks` (rows of both writers) and `rounds`; its connection counts per relay and host per hour come from the `open` rows of `checks`.
- v0.3, the census rows on replay relays ([../EXIT.md#v0.3](../EXIT.md#v0.3), row 9): the gate tests of v0.3 above; and the census part of the 65-min run on every relay of the registry (row 11).
- v0.4: the corpus import ([../EXIT.md#v0.4](../EXIT.md#v0.4) row 4: every corpus URL keeps its own relay id, the alias rows and the first aliases of the map equal the corpus-v1 map of 5,232 URLs on 297 relays, the 3,941 undecided addresses are `dormant`) and the gate tests of v0.4 above (row 9).
- v0.5: the census checks on replay relays (row 5) and, on staging, 5,000 candidates validated, the alias test that decides every corpus alias and every undecided address, and 5 Tor relays measured ([../EXIT.md#v0.5](../EXIT.md#v0.5) row 6).
- v1.0, every check on at least 1,500 relays in the 7-day run, which sets the thresholds of the other checks ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 3).

```
round 1748  canary ok      census checks 305  collect rows 12  stored 305          published 30166: 38
-- test drops all egress of the host (census and collect) --
round 1749  canary failed  census checks 302  collect rows 96  stored as unknown   not evidence  published 0
round 1750  canary failed  census checks 306  collect rows 88  stored as unknown   not evidence  published 0
… rounds 1751 to 1756 the same (40 min in all)
round 1757  canary ok      census checks 303  collect rows 41  stored 303          published 30166: 41
```

Release: v0.2, v0.3, v0.4, v0.5, v1.0.
Decides: none.

<a id="open"></a>
## Open points

- Open: the thresholds of the life cycle and the 30-min interval are set by the 7-day run of v1.0; the thresholds of the alias test and of the other checks by the v1.0 runs (start values above). No stage waits for them.
- Open: the probe kind (30078 or a dedicated kind) and the AUTH behaviour of the probe wait for a live test (R-36).
- Open: whether hosts with real paths (haven, `hypertuna.com`, `lang.relays.land`) refuse the random path of step 1; measured in the alias run.
- Open: S28, one census round on all 19,286 corpus relays: bytes per row and round duration.
- Open: the number of seed lines that pass the criteria ([seed list](#seeds)).

Release: v0.5

Decides: R-30, R-35, R-36.
