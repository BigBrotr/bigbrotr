# NIP-66: what is stored, what is published

BigBrotr measures relays ([census.md](census.md)) and stores every measurement first. Publication is a second, optional step: when the user gives a key, the census publishes NIP-66 events. The format is a soft fork of today's NIP-66: today's tags stay unchanged, one small outcome tag per check and an `expiration` are added and proposed upstream, and each monitor declares its own extra format as a profile. No monitor has to adopt BigBrotr's format, and no reader breaks.

Numbers marked (measured) name their source: the Python corpus (2026-03-15 to 2026-06-15), or live public relays read on 2026-12-10.

<a id="scope"></a>
## Scope

- **Storage first.** Every check result is stored in `checks` and its documents tables from v0.4, whether or not publication is on ([census.md#check-result](census.md#check-result)). Any later publication form is built from storage.
- **Publication is opt-in** and signed with the user's key ([enable](#enable)).
- **Publication never probes.** The builder reads `relay_latest` and `rounds`. It never opens a connection to a measured relay.

Release: v0.4.
Decides: R-37, C-CEN-16.

<a id="today"></a>
## Today's NIP-66

Text read in `nostr-protocol/nips` at commit `7b2b463` (2026-12-02). Status `draft` `optional` `relay`.

- **Kind 30166** (addressable, one per author and `d`): relay characteristics from NIP-11 or from probing. The only required tag is `d`, the relay's normalised URL (or a hex pubkey for relays without URL). Other tags: `rtt-open`, `rtt-read`, `rtt-write` (ms), `n` (`clearnet`, `tor`, `i2p`, `loki`), `T` (relay type, PascalCase, enumerated only in an issue), `N` (supported NIPs), `R` (requirements `auth`, `writes`, `pow`, `payment`, `!` for false), `t` (topic), `k` (accepted kinds, `!` for rejected), `g` (NIP-52 geohash). `content` MAY hold the NIP-11 document. The example also uses `["l","en","ISO-639-1"]`, which the list does not define.
- **Kind 10166** (replaceable): a monitor's intent to publish 30166 at a regular frequency. Tags `frequency` (s), `timeout` (text: index 1 = ms, index 2 = check; example: the reverse), `c` (checks, with example values `open`, `read`, `write`, `auth`, `nip11`, `dns`, `geo`; the example event uses `ws` and `ssl`), `g`. Monitors SHOULD also publish kind 0 and kind 10002.
- **Risk mitigation:** clients MUST NOT require 30166 to work; monitors may be wrong or malicious; clients SHOULD NOT trust one source.

Release: none (reference).
Decides: none.

<a id="weak-points"></a>
## Weak points

| # | Weak point | Evidence |
|---|---|---|
| W1 | `timeout` order: text and example disagree | live: 44 monitors write the check first, 16 the ms first (measured) |
| W2 | check names are examples, not a vocabulary | live `c` values: `open read write nip11 ssl dns geo net http ws info` (measured) |
| W3 | `ssl`, `dns`, `geo` can be announced but have no result tags | text |
| W4 | no failure meaning: a missing tag can mean not run, failed, not supported or no value; a missing event can mean down, not monitored or monitor offline | text; the "published only when online" rule was removed in 2025-08 |
| W5 | no time per measurement; `created_at` has no stated meaning | text |
| W6 | staleness: the 30166 of a dead relay stays for ever | live: 3,333 events from 46 monitors, the oldest from 2025-01-04; 0 use `expiration` (measured) |
| W7 | `d` form unclear: `wss://host/` or `wss://host` | live: 1,897 `d` values for 1,553 relays; one large monitor writes no root slash, the others 85-100% (measured) |
| W8 | `R` mixes NIP-11 claims and probe results; `R pow` has no difficulty | live: `["R","pow","16"]`, `["R","ssl"]` (measured) |
| W9 | `T` points to an issue, not a list | live: `T` in 1.2% of events (measured) |
| W10 | `g` precision is free; monitors write ladders | live: 7.4 `g` tags per event on average, up to 27 (measured) |
| W11 | `l`/`L` used but not defined; namespaces differ per monitor | live: `countryCode`, `host.asn`, `host.as`, `ISO-639-1`, `nip11.version`, … (measured) |
| W12 | read and write RTT have no definition | the Python monitor counted "no events returned" as a read failure: 198,575 checks (measured, corpus) |
| W13 | content size unbounded | NIP-11 documents: p50 663 B, p99 1,174 B, max 87,453 B (measured, corpus) |
| W14 | common tags not in the text: `s`, `p`, `r`, `client`, `W`, `l`/`L` | live (measured) |
| W15 | kind 30166 is also used by relays to describe themselves | 469 keys published 30166 in the corpus window, 42 with `rtt-open` (measured) |
| W16 | no version or extension marker | nostr.watch writes `["l","draft7","nip66.draft"]` (measured, live) |
| W17 | no vantage, data source or probe definition | text |

The weakness is not the number of tags. A reader cannot tell what an absent value means.

Release: none (reference).
Decides: none.

<a id="internal-model"></a>
## The internal model in brief

The census stores one row per check per subject per round with a `status` (`ok`, `fail`, `skip`, `unknown`) and a `reason` from a closed list; NIP-11 documents, certificates and address data are stored once by content ([census.md#check-result](census.md#check-result); DDL in [data.md](data.md)). Host facts are measured once per host and address facts once per address ([census.md#checks](census.md#checks)).

How storage maps to publication:

| Stored `status` | Published |
|---|---|
| `ok` | `["c", <check>, "ok", …]` and the value tags of that check |
| `fail` | `["c", <check>, "fail", <time>, <reason>, …]`, no value tags for that check |
| `skip` (disabled, not applicable, no database, dependency, pace) | no `c` tag for that check |
| `unknown` (canary failed, local fault) | never published: an unknown round publishes nothing; a single `unknown` row in a round that is ok gets no `c` tag, as if not run |
| `fail` with reason `blocked-address` (the dial guard refused the address) | no `c` tag: a local rule, not a relay fact |

For `ssl`, the stored row has reason `tls` and the result in `verify`. The published reason is the `verify` value (`expired`, `hostname`, …), or `tls` when `verify` is `error` (the handshake itself failed).

Release: v0.4.
Decides: R-33.

<a id="enable"></a>
## Turning publication on

Two conditions, both explicit:

```toml
[census.publish]
enabled = true
relays = ["wss://relay.damus.io", "wss://nos.lol"]   # where 30166, 10166, 10002 go; required

[census.publish.profile]   # optional: the monitor's kind 0
name = "Example monitor"
about = "Relay census run by …"
```

and the key in `BIGBROTR_MONITOR_KEY_FILE` (a file, mode 0400 or 0600, rules in [security.md#secrets](security.md#secrets)). One without the other is a configuration error (exit 2) that shows the missing line. Why: nothing is published by mistake, and a mounted key file alone never starts publishing.

- Events go only to `[census.publish] relays`, through the dial guard, and never over a connection with an unverified certificate.
- `config check` shows what will go out:

```
$ bigbrotr config check
  changed  [census.publish] enabled = false → true
  effect   census publishes NIP-66: yes
  key      BIGBROTR_MONITOR_KEY_FILE=/run/secrets/monitor_key · npub16277…af3ram
  relays   wss://relay.damus.io, wss://nos.lol (2) · strictest max_event_tags 2000
  30166    every 4 h per relay, or on change, at most 1/h · about 10,800 events/day at 1,800 relays
  10166    once a day and on change · checks open read nip11 http dns ssl geo
  profile  nip66-profile-bigbrotr-1 (layer 3 on)
  g tag    most precise 4 (from geo_database and its accuracy radius)
  warn     wss://nos.lol does not declare NIP-40: expiration tags may be ignored there
  ok       key file mode 0400, owner bigbrotr
```

Release: v0.4.
Decides: C-CEN-12.

<a id="layers"></a>
## The three layers

| Layer | What | Defined by | Upstream |
|---|---|---|---|
| 1. Base | today's tags, unchanged in name and form: `d n rtt-open rtt-read rtt-write N R t g l L`, NIP-11 in `content` | today's NIP-66 | already there; meaning made exact by PR 1 |
| 2. Outcome | one tag per check: `["c", <check>, ok\|fail, <time>?, <reason>?, <detail>?]`, plus NIP-40 `expiration` | a short addition to NIP-66 | PR 2 (`expiration` in PR 1) |
| 3. Profile | any other tags, in a format the monitor chooses; one `a` tag points to a signed article that describes it | the monitor, or whoever wrote the profile | only the declaration mechanism, in PR 2 |

A monitor can stop at layer 1 (as today), at layer 2, or add any profile, its own or one written by someone else. A reader that knows only layer 1 keeps working, because layers 2 and 3 only add tags. BigBrotr publishes all three.

Release: v0.4.
Decides: R-37, C-CEN-16.

<a id="layer-1"></a>
## Layer 1: base tags

| Tag | Value form | Unit | Required | Rule in BigBrotr | Example |
|---|---|---|---|---|---|
| `d` | relay URL: canonical form of [census.md#url-rules](census.md#url-rules), root written as `/` | | yes | RFC 3986 §6.2.3 gives `/` for an empty path; it is the majority form (W7). A path URL has no trailing slash. A URL with `secret_path` is never published. | `["d","wss://relay.example.com/"]` |
| `n` | `clearnet`, `tor`, `i2p`, `loki` | | yes | network of the URL | `["n","tor"]` |
| `rtt-open` | integer, decimal | ms | when `open` is ok | dial start → WebSocket upgrade complete (DNS + TCP + TLS + upgrade) | `["rtt-open","187"]` |
| `rtt-read` | integer | ms | when `read` is ok | `REQ` sent → first `EVENT` or `EOSE` | `["rtt-read","243"]` |
| `rtt-write` | integer | ms | when `write` is ok | probe `EVENT` sent → `OK true` | `["rtt-write","198"]` |
| `N` | integer, one per tag | | when `nip11` is ok | NIP-11 `supported_nips`, at most 64 tags | `["N","77"]` |
| `R` | `auth`, `payment`, `writes`, `pow`, `!` for false; `pow` may carry a 3rd element, the difficulty in bits | | when a source exists | derivation table below | `["R","pow","16"]` |
| `t` | topic | | when `nip11` is ok | NIP-11 `tags` | `["t","bitcoin"]` |
| `L` / `l` `ISO-639-1` | language code | | when `nip11` is ok | NIP-11 `language_tags`; one `L` per namespace | `["L","ISO-639-1"]`, `["l","en","ISO-639-1"]` |
| `g` | geohash, one per tag | | when `geo` is ok | first `g` = the location at the precision whose cell is not smaller than the accuracy radius (20 km → 4, 200 km → 3, 1,000 km → 2), at most `geohash_precision`; then every shorter prefix down to 1, for `#g` prefix search | `["g","u0yj"],["g","u0y"],["g","u0"],["g","u"]` |
| `content` | the raw NIP-11 bytes as fetched, or empty | | — | only when `nip11` is ok within `max-age`, the body is valid JSON and at most 16 KiB; otherwise empty | |

BigBrotr writes no `T` (only an issue defines it, and a monitor must not invent it from heuristics) and no `k` (no measured source beyond the probe's own kind).

`R` derivation. A measured answer wins over NIP-11; NIP-11 `limitation` is the source only where no measurement exists.

| Key | `R` true | `R` false (`!`) |
|---|---|---|
| `auth` | `read` failed with `auth-required` | `read` ok without AUTH |
| `payment` | `write` failed with `payment-required`; else NIP-11 `payment_required = true` | `write` ok; else NIP-11 `payment_required = false` |
| `writes` | `write` failed with `restricted` or `blocked`; else NIP-11 `restricted_writes = true` | `write` ok without `after-auth`; else NIP-11 `restricted_writes = false` |
| `pow` | `write` failed with `pow` (3rd element: the difficulty); else NIP-11 `min_pow_difficulty > 0` (3rd element: that value) | `write` ok; else NIP-11 `min_pow_difficulty` absent or 0 |

A `write` that failed with `auth-required` never sets `R auth`: NIP-78 asks relays to require AUTH for the probe's kind 30078, so the answer may be about the kind, not the relay ([census.md#write-probe](census.md#write-probe)). A `write` that is ok `after-auth` sets no `writes` value from the probe.

Release: v0.4.
Decides: R-37, C-CEN-20.

<a id="layer-2"></a>
## Layer 2: outcome tags

`["c", <check>, <status>, <time>?, <reason>?, <detail>?]`

| Position | Content |
|---|---|
| 1 | check name, from the vocabulary below |
| 2 | `ok` or `fail` |
| 3 | Unix seconds of the observation; empty or absent = `created_at` |
| 4 | with `fail`: the reason, required. With `ok`: absent, except the qualifier `after-auth` for `write` |
| 5 | optional detail: the HTTP status for reason `http`; the difficulty in bits for reason `pow` |

Check vocabulary (the same names in 10166):

| Check | What it measures | Value tags when `ok` |
|---|---|---|
| `open` | WebSocket handshake | `rtt-open` |
| `read` | `REQ` with `limit:1` until `EVENT` or `EOSE` | `rtt-read` |
| `write` | the probe event is accepted (`OK true`) | `rtt-write`; informs `R` |
| `stored` | the accepted probe event is read back on a second connection | none |
| `retained` | the previous probe events are still there before the next write | (profile) |
| `nip11` | GET with `Accept: application/nostr+json` | `content`, `N`, `R`, `t`, `l` |
| `ssl` | TLS handshake with chain verification for the host name | (profile) |
| `dns` | A, AAAA, CNAME, NS | (profile) |
| `net` | ASN and prefix of the address used by `open` | (profile) |
| `geo` | location of the same address | `g` |
| `http` | headers of the WebSocket upgrade response | (profile) |

Readers SHOULD map the legacy names seen live: `ws` = `open` + `read`; `info` = `nip11`.

Reason vocabulary:

| Group | Values |
|---|---|
| connection | `timeout`, `dns`, `refused`, `unreachable`, `tls`, `http`, `protocol` |
| NIP-01 `OK` and `CLOSED` prefixes, as written | `auth-required`, `payment-required`, `pow`, `restricted`, `blocked`, `rate-limited`, `invalid`, `mute`, `error` |
| probe | `missing`, `replaced` |
| `ssl` verification | `expired`, `not-yet-valid`, `hostname`, `untrusted`, `self-signed`, `incomplete-chain`, `revoked` (and `tls` when the handshake itself failed) |

A reader keeps an unknown reason as text and treats it as `error`.

<a id="rules"></a>
### Rules

- **G1. Meaning of the event.** A monitor publishes a 30166 for a relay only after an `open` that succeeded. `created_at` is the time of that `open`. So `c open` is always `ok` in a published event; it is still written, because it marks layer 2 and one rule covers every check.
- **G2. Values** are strings. Integers are decimal, without sign or leading zeros. Times are Unix seconds. Durations are integer milliseconds. A failed or not-run measurement never appears as `0`.
- **G3. Absence.** No `c` tag for a check: not run, or not reported. `c … ok` and no value tag: it ran and there is no such value (for example no AAAA record). `c … fail`: it ran and failed, and the reason says why. Local faults and unknown rounds are never published.
- **G4. Age.** A value observed before `created_at` carries its time in its `c` tag. A monitor never re-dates a value. A monitor does not publish a value older than its `max-age` in 10166 (BigBrotr: 28,800 s). A value tag appears only when its `c` tag is `ok` and within `max-age`.
- **G5. Unknown tags** are ignored by readers (NIP-01). A tag never changes meaning, unit or form; a change needs a new tag name. No version numbers in layers 1 and 2.
- **G6. Detection.** A 30166 with at least one `c` tag follows layer 2.

Times in BigBrotr: `open`, `read` share `created_at` (no time element). `write`, `stored`, `retained` carry the probe time. `nip11` (hourly), `http`, `dns`, `ssl` (6-hourly) carry their check time. `net` and `geo` carry the time of the latest `dns` check that returned the address ([census.md#checks](census.md#checks)).

Release: v0.4.
Decides: R-33, R-37, C-CEN-14.

<a id="expiration"></a>
## Expiration

Each 30166 carries `["expiration", <created_at + 3 × frequency>]` (NIP-40); with `frequency = 14400` that is `created_at + 43200`.

- The event of a relay that goes down disappears from relays that support NIP-40, and readers can ignore it after that time. This fixes W6 with an existing NIP.
- `frequency` (10166) together with `expiration` lets a reader tell "relay down" (event expired, monitor still announcing) from "monitor dead" (10166 old).
- The tag is on every 30166. `config check` warns when a publish relay does not declare NIP-40 (NIP-40 says clients SHOULD NOT send expiration events to such relays); the user chooses the relays.
- An alias or blocked relay gets no new event; its old one expires. No NIP-09 deletion is sent.

Release: v0.4.
Decides: C-CEN-13, C-CEN-14.

<a id="layer-3"></a>
## Layer 3: the monitor profile

<a id="profile-declaration"></a>
### How a profile is declared

One tag in each 30166 and in the 10166:

```json
["a", "30023:<profile author pubkey>:nip66-profile-bigbrotr-1", "<relay hint>", "profile"]
```

- The `a` tag references an addressable event, a NIP-23 long-form article (kind 30023), signed by the profile author, that describes the profile. Name and version are in its `d`.
- The 4th element `profile` marks the role, as NIP-10 markers do on `e` tags.
- One profile per 30166. A 10166 lists every profile the monitor uses, one `a` tag each.
- A new version is a new `d` (`…-2`). A published version is never edited; the old article stays.
- The article is markdown. It SHOULD carry `["t","nip66-profile"]` for discovery and one `["tag", <name>]` per tag it defines, so a tool can list them without parsing markdown.
- `{"kinds":[30166], "#a":["30023:<pubkey>:nip66-profile-bigbrotr-1"]}` returns every event of that profile, from any monitor.
- The author in the coordinate is the profile author, not the monitor. A monitor that adopts BigBrotr's profile references the same coordinate.

Why an `a` tag: one indexed single-letter tag gives name, version and location; no new kind and no new tag name; the description is signed and lives where the events live. A NIP-32 label carries no pointer to a description, and a new multi-letter tag is not indexed.

Rules for a reader that does not know the profile:

1. It reads layers 1 and 2. They are enough for liveness, latency, NIPs, requirements, location and check outcomes.
2. It ignores every other tag. It never guesses a meaning from a tag name, even when two profiles use the same name.
3. It MAY fetch the article, show the description to a person, and list the unknown tags raw.
4. It never treats the absence of profile tags as a result. Only `c` tags carry outcomes.

<a id="bigbrotr-profile"></a>
### BigBrotr's profile `nip66-profile-bigbrotr-1`

Principles: flat two-element tags (except the NIP-32 labels), one fact per tag, no JSON in tags; units fixed by the profile; only fields with analytic value; a value only when its check is `c … ok`.

| Tag | Value | Unit | From check | Optional | Example |
|---|---|---|---|---|---|
| `a` (marker) | the profile coordinate, relay hint, `profile` | | — | required in the profile | see above |
| `s` | NIP-11 `software` | | `nip11` | when present | `["s","git+https://github.com/hoytech/strfry.git"]` |
| `W` | one NIP-11 `attributes` entry per tag | | `nip11` | when present | `["W","Search"]` |
| `ssl-expires` | certificate notAfter | Unix s | `ssl` | yes | `["ssl-expires","1801180799"]` |
| `ssl-issuer` | issuer organisation (O) | | `ssl` | yes | `["ssl-issuer","Let's Encrypt"]` |
| `ssl-protocol` | negotiated TLS version | | `ssl` | yes | `["ssl-protocol","TLSv1.3"]` |
| `ssl-fingerprint` | SHA-256 of the DER certificate, lower-case hex | | `ssl` | yes | `["ssl-fingerprint","970c…7771"]` |
| `dns-a` | one IPv4 address per tag, sorted, at most 4 | | `dns` | when answered | `["dns-a","203.0.113.45"]` |
| `dns-aaaa` | one IPv6 address per tag, sorted, at most 4 | | `dns` | when answered | `["dns-aaaa","2001:db8::45"]` |
| `dns-cname` | CNAME target | | `dns` | when answered | `["dns-cname","relay.example.net"]` |
| `net-ip` | the address `open` connected to | | `net` | yes | `["net-ip","203.0.113.45"]` |
| `net-prefix` | announced prefix of that address | CIDR | `net` | yes | `["net-prefix","203.0.113.0/24"]` |
| `net-asn-org` | AS organisation | | `net` | yes | `["net-asn-org","Hetzner Online GmbH"]` |
| `L` / `l` `IANA-asn` | AS number, decimal, no `AS` prefix | | `net` | yes | `["L","IANA-asn"]`, `["l","24940","IANA-asn"]` |
| `L` / `l` `ISO-3166-1` | alpha-2 country of `net-ip` | | `geo` | yes | `["L","ISO-3166-1"]`, `["l","DE","ISO-3166-1"]` |
| `http-server` | `Server` header of the upgrade response, at most 64 characters | | `http` | when present | `["http-server","nginx/1.26.2"]` |
| `write-age` | age of the oldest probe event that `retained` found | s | `retained` | yes | `["write-age","3594"]` |
| `read-empty` | `1` when `read` got `EOSE` with no event | | `read` | only then | `["read-empty","1"]` |

Kept in storage, not published: DNS NS, PTR; SAN and certificate dates other than expiry; latitude and longitude; NIP-11 conformance errors; `reason_text`. The NIP-11 `pubkey` (`p` tag) is not published in v0.4 (it can notify operators in some clients).

Readers filter labels with `{"kinds":[30166], "#L":["ISO-3166-1"], "#l":["DE"]}`. In 30166 the three label namespaces do not collide: lower-case 2 letters (language), upper-case 2 letters (country), digits (ASN).

<a id="profile-article"></a>
### The profile article

The project publishes the article once per profile version, signed by the BigBrotr project key; the coordinate is a constant of the binary. Every BigBrotr installation references the same coordinate.

```json
{
  "kind": 30023,
  "pubkey": "<BigBrotr project pubkey>",
  "created_at": 1796800000,
  "tags": [
    ["d", "nip66-profile-bigbrotr-1"],
    ["title", "NIP-66 profile bigbrotr-1"],
    ["summary", "Extra 30166 tags published by BigBrotr monitors: TLS, DNS, network, HTTP and write-probe facts."],
    ["published_at", "1796800000"],
    ["t", "nip66-profile"],
    ["tag", "s"], ["tag", "W"],
    ["tag", "ssl-expires"], ["tag", "ssl-issuer"], ["tag", "ssl-protocol"], ["tag", "ssl-fingerprint"],
    ["tag", "dns-a"], ["tag", "dns-aaaa"], ["tag", "dns-cname"],
    ["tag", "net-ip"], ["tag", "net-prefix"], ["tag", "net-asn-org"],
    ["tag", "l:IANA-asn"], ["tag", "l:ISO-3166-1"],
    ["tag", "http-server"], ["tag", "write-age"], ["tag", "read-empty"]
  ],
  "content": "# NIP-66 profile bigbrotr-1\n\nEach tag below appears only when the `c` tag of its check is `ok`.\n\n| Tag | Value | Unit | Check |\n|---|---|---|---|\n| `ssl-expires` | certificate notAfter | Unix s | ssl |\n…"
}
```

The article content is the table of [BigBrotr's profile](#bigbrotr-profile) with the principles above. The `content` here is cut.

Release: v0.4.
Decides: R-37, C-CEN-16.

<a id="size"></a>
## Size bounds

Measured on example 1 below: 54 tags, about 2 KB signed with a 0.5 KB NIP-11 document (estimate from the example).

| Layer | Tags (clearnet relay, all checks) |
|---|---|
| 1 | `d n` + 3 `rtt` + `N` (p50 10, p90 15 per relay, measured) + 4 `R` + `t` + up to 4 `g` + one `L`/`l` pair ≈ 26 |
| 2 | up to 11 `c` + `expiration` = 12 |
| 3 | `a` + about 15 = 16 |

Relays with low limits exist: 200 hosts of the corpus state `max_event_tags`, 33 of them 100 or less, a few 10 or 14 (measured); strfry's default is 2,000.

Rule: the builder makes one event for the strictest publish relay, from the `max_event_tags` and `max_message_length` that the census read in their NIP-11. A publish relay that the census does not measure gets its NIP-11 fetched by the deliverer at start and once a day, through the dial guard; a publish relay without these limits counts as having none. Over a limit, it drops in this order:

1. the whole profile, including its `a` tag;
2. the `g` prefixes (the first `g` stays);
3. `N` beyond 20;
4. the `content` (empty).

It never drops layer 2 and never cuts the middle of a layer. A reader sees a coherent event or a smaller coherent event. A publish relay whose limits are below the smallest event (`d n rtt-* R` + layer 2) is left out of the 30166 delivery and named by `config check`; it does not shrink the event for the others.

Release: v0.4.
Decides: R-37.

<a id="cadence"></a>
## When a 30166 is published

- Every 14,400 s per relay (the Python cadence), and at once when the tag set changes, at most once per hour per relay. A change is any tag change other than the `rtt-*` values, `c` times, `write-age` and `expiration`. About 10,800 events per day at 1,800 relays (estimate: 1,800 × 6, plus changes).
- Only for `active` relays whose latest `open` is ok in a round that is not unknown.
- Never for `down`, `dormant`, `alias`, `blocked` or `secret_path` relays, never for candidates, never from an unknown round. A down relay gets no new event: the failure detail stays in SQL, the API and the CLI, and the old event expires.
- Never re-dated: a value older than `max-age` is left out, not refreshed.

Release: v0.4.
Decides: C-CEN-13, C-CEN-14.

<a id="outbox"></a>
## The path of a published event

```mermaid
flowchart LR
  R[round results in relay_latest] --> B[nip66 builder]
  B -->|tag set changed, or 4 h; max 1/h| S[sign with the monitor key]
  S --> O[(outbox, PostgreSQL: exact bytes)]
  O -->|LISTEN/NOTIFY| D[deliverer]
  D -->|EVENT| P[publish relays]
  P -->|OK true| D
  D -->|timeout or OK false: retry 1, 5, 30 min| O
```

- The census role holds the key and signs.
- The outbox stores the exact signed bytes, so a retry delivers the same event (same id), never a re-dated one. Each publish relay has its own `sent_at` and last answer.
- Retries at 1, 5 and 30 minutes, then every 30 minutes. After 28,800 s (the `max-age`) an undelivered event is dropped from the outbox. A newer signed event with the same kind and `d` drops the older undelivered one, because a relay keeps only the newest version of an addressable event.

Release: v0.4.
Decides: C-CEN-13.

<a id="announcement"></a>
## The monitor announcement: kind 10166

| Tag | Value | Required | Rule | Example |
|---|---|---|---|---|
| `frequency` | seconds | yes | the real interval between two 30166 of an up relay | `["frequency","14400"]` |
| `timeout` | check name, then ms | per check | written `["timeout", <check>, <ms>]` (the NIP example; 44 of 60 live monitors). A reader accepts both orders: the integer element is the ms. The values are the clearnet values; longer overlay timeouts are in the profile article. | `["timeout","open","10000"]` |
| `c` | check name | per check | only the checks that really run, from the [vocabulary](#layer-2). `write`, `stored`, `retained` only with the write probe; `net`, `geo` only with their database. | `["c","ssl"]` |
| `n` | network | per network | the networks measured | `["n","tor"]` |
| `max-age` | seconds | yes | the oldest value the monitor publishes (G4) | `["max-age","28800"]` |
| `source` | check name, then free text | per database | data source and edition, from the `.mmdb` metadata | `["source","geo","DBIP-Country-Lite 2026-12-01"]` |
| `k` | `30166` | yes | the kind published | `["k","30166"]` |
| `a` | profile coordinate, hint, `profile` | per profile | [declaration](#profile-declaration) | |
| `content` | empty | | | |

BigBrotr writes no `g` in 10166 (no configured vantage location). The 10166 is published once a day and at once when its tags change.

Release: v0.4.
Decides: C-CEN-15, R-37.

<a id="monitor-identity"></a>
## Kind 0 and kind 10002

- **Kind 10002:** yes, with the `[census.publish] relays` marked `write`. It tells readers where to find the 30166 events.
- **Kind 0:** only when the user writes `[census.publish.profile]` (`name`, `about`). No invented name on the user's behalf.
- **Probe key kind 0:** when the write probe is on, a kind 0 for the probe key says what it is ([census.md#write-probe](census.md#write-probe)).

Release: v0.4.
Decides: C-CEN-17.

<a id="readers"></a>
## How readers behave

- **Old reader** (knows only today's NIP-66): unchanged. It reads `d`, `n`, `rtt-*`, `N`, `R`, `g` (the first `g` is the location), `t`, `l`, and the NIP-11 content. It ignores `c`, `expiration` and the profile. NIP-40 relays drop expired events, which only removes stale data. The root slash in `d` is the form most monitors already write.
- **New reader, liveness:** for each chosen monitor, a 30166 not expired = up at `created_at`. Expired or missing while the monitor's 10166 is fresh = not reachable. 10166 stale = no claim.
- **New reader, detail:** read the `c` tags first, then the value tags of the checks with `ok`.
- **Reader of a profile it does not know:** the four rules of [declaration](#profile-declaration).
- **Filters that work on relays:** `#n`, `#N`, `#R`, `#g` (prefix ladder), `#l` with `#L` (language, country, ASN), `#c` (events that report a check), `#a` (events of one profile), `#s`.

What can break: a monitor that today publishes 30166 for relays it could not open becomes non-conforming under G1 (live: 74 of 3,333 events lack `rtt-open`, measured); content that is not NIP-11 (already a bug).

Release: v0.4.
Decides: R-37.

<a id="examples"></a>
## Examples

**1. A healthy clearnet relay, all checks, write probe on** (54 tags):

```json
{
  "kind": 30166,
  "created_at": 1796825112,
  "content": "{\"name\":\"example relay\",\"software\":\"git+https://github.com/hoytech/strfry.git\",\"version\":\"1.0.4\",\"supported_nips\":[1,2,4,9,11,22,28,40,70,77],\"language_tags\":[\"en\"],\"tags\":[\"bitcoin\"],\"limitation\":{\"max_message_length\":131072,\"max_limit\":500,\"auth_required\":false,\"payment_required\":false,\"restricted_writes\":false}}",
  "tags": [
    ["d", "wss://relay.example.com/"], ["n", "clearnet"],
    ["rtt-open", "187"], ["rtt-read", "243"], ["rtt-write", "198"],
    ["N", "1"], ["N", "2"], ["N", "4"], ["N", "9"], ["N", "11"],
    ["N", "22"], ["N", "28"], ["N", "40"], ["N", "70"], ["N", "77"],
    ["R", "!auth"], ["R", "!payment"], ["R", "!writes"], ["R", "!pow"],
    ["t", "bitcoin"], ["L", "ISO-639-1"], ["l", "en", "ISO-639-1"],
    ["g", "u0yj"], ["g", "u0y"], ["g", "u0"], ["g", "u"],

    ["c", "open", "ok"], ["c", "read", "ok"],
    ["c", "write", "ok", "1796823004"], ["c", "stored", "ok", "1796823004"],
    ["c", "retained", "ok", "1796823004"],
    ["c", "nip11", "ok", "1796824803"], ["c", "http", "ok", "1796817641"],
    ["c", "ssl", "ok", "1796817641"], ["c", "dns", "ok", "1796817641"],
    ["c", "net", "ok", "1796817641"], ["c", "geo", "ok", "1796817641"],
    ["expiration", "1796868312"],

    ["a", "30023:<BigBrotr project pubkey>:nip66-profile-bigbrotr-1", "wss://relay.example.org/", "profile"],
    ["s", "git+https://github.com/hoytech/strfry.git"],
    ["ssl-expires", "1801180799"], ["ssl-issuer", "Let's Encrypt"], ["ssl-protocol", "TLSv1.3"],
    ["ssl-fingerprint", "970c1d531fbabe5b148fdf0a55ad2736b8e6847dd92f4e64ab0475ee0ffc7771"],
    ["dns-a", "203.0.113.45"], ["net-ip", "203.0.113.45"], ["net-prefix", "203.0.113.0/24"],
    ["net-asn-org", "Hetzner Online GmbH"], ["L", "IANA-asn"], ["l", "24940", "IANA-asn"],
    ["L", "ISO-3166-1"], ["l", "DE", "ISO-3166-1"],
    ["http-server", "nginx/1.26.2"], ["write-age", "3594"]
  ]
}
```

An old reader sees today's fields. A new reader also knows that every check ran and passed, when each one ran, that the probe event was stored and kept for at least 3,594 s, and that the event expires 12 h after the `open`.

**2. Reachable; writes only after AUTH; certificate expired; NIP-11 returns 404:**

```json
{
  "kind": 30166,
  "created_at": 1796825400,
  "content": "",
  "tags": [
    ["d", "wss://private.example.org/"], ["n", "clearnet"],
    ["rtt-open", "412"], ["rtt-read", "390"], ["rtt-write", "455"],
    ["R", "!auth"],

    ["c", "open", "ok"], ["c", "read", "ok"],
    ["c", "write", "ok", "1796824990", "after-auth"], ["c", "stored", "ok", "1796824990"],
    ["c", "nip11", "fail", "1796824700", "http", "404"],
    ["c", "ssl", "fail", "1796818000", "expired"],
    ["c", "http", "ok", "1796818000"],
    ["expiration", "1796868600"],

    ["a", "30023:<BigBrotr project pubkey>:nip66-profile-bigbrotr-1", "wss://relay.example.org/", "profile"],
    ["http-server", "Caddy"]
  ]
}
```

Today this relay looks like "no NIP-11, no write data". Here the reader knows why: NIP-11 answered 404, the certificate is expired, and writes succeed for any key that authenticates. No `ssl-*` tags: their check failed. No `R writes`: an `after-auth` write is not a claim either way. No `dns`, `net`, `geo` outcome: those checks did not run on this installation (no `c` tag means not run or not reported).

**3. A Tor relay** (`dns`, `ssl`, `net`, `geo` are not applicable, so they have no `c` tag):

```json
{
  "kind": 30166,
  "created_at": 1796826000,
  "content": "{\"name\":\"onion relay\",\"software\":\"https://github.com/scsibug/nostr-rs-relay\",\"supported_nips\":[1,11,40]}",
  "tags": [
    ["d", "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion/"], ["n", "tor"],
    ["rtt-open", "2140"], ["rtt-read", "1310"],
    ["N", "1"], ["N", "11"], ["N", "40"],
    ["c", "open", "ok"], ["c", "read", "ok"], ["c", "nip11", "ok", "1796825100"],
    ["c", "http", "ok", "1796822000"],
    ["expiration", "1796869200"],
    ["a", "30023:<BigBrotr project pubkey>:nip66-profile-bigbrotr-1", "wss://relay.example.org/", "profile"],
    ["s", "https://github.com/scsibug/nostr-rs-relay"]
  ]
}
```

**4. The monitor announcement:**

```json
{
  "kind": 10166,
  "created_at": 1796821200,
  "content": "",
  "tags": [
    ["frequency", "14400"], ["max-age", "28800"],
    ["n", "clearnet"], ["n", "tor"],
    ["c", "open"], ["c", "read"], ["c", "write"], ["c", "stored"], ["c", "retained"],
    ["c", "nip11"], ["c", "http"], ["c", "ssl"], ["c", "dns"], ["c", "net"], ["c", "geo"],
    ["timeout", "open", "10000"], ["timeout", "read", "10000"], ["timeout", "write", "10000"],
    ["timeout", "stored", "10000"], ["timeout", "retained", "10000"],
    ["timeout", "nip11", "10000"], ["timeout", "ssl", "10000"], ["timeout", "dns", "5000"],
    ["source", "geo", "DBIP-Country-Lite 2026-12-01"],
    ["source", "net", "DBIP-ASN-Lite 2026-12-01"],
    ["k", "30166"],
    ["a", "30023:<BigBrotr project pubkey>:nip66-profile-bigbrotr-1", "wss://relay.example.org/", "profile"]
  ]
}
```

Release: v0.4.
Decides: R-37.

<a id="upstream"></a>
## Upstream proposals

Two pull requests to `nostr-protocol/nips`, so the small one can merge without the debate of the large one. Each item links BigBrotr as an implementation.

**PR 1: "NIP-66: fixes".** It replaces the content of the owner's open PR #2241 and closes issue #2171.

- `timeout`: writers use `["timeout", <check>, <ms>]`; readers accept both orders.
- A `c` vocabulary table for 10166: `open read write stored retained nip11 ssl dns net geo http`, with the legacy names `ws` and `info`.
- Define `l`/`L` for language (`ISO-639-1`) and the meaning of `created_at` (the time of the `open` check).
- G1 (an event means `open` succeeded) and G2 (strings, units, never `0` for a failure).
- `expiration` RECOMMENDED at `created_at + 3 × frequency`.
- `d`: the root written as `/`.
- `g`: the first tag is the location, at a precision not finer than the accuracy; shorter prefixes allowed.
- `R pow <bits>`.
- Document `s` and `p` as current practice.

**PR 2: "NIP-66: check outcomes and monitor profiles".**

- The `c` outcome tag in 30166, its check vocabulary and its reason vocabulary; G3-G6.
- `max-age` and `source` in 10166.
- The profile declaration: `a … profile` in 30166 and 10166, the NIP-23 description with `["t","nip66-profile"]` and `["tag", <name>]`, and the four reader rules.
- The size rule of [size](#size).

No family tags: those belong to profiles. BigBrotr's profile article is the first example. nostr.watch can declare its current tag set as a profile with no change to its events; ask its maintainer to review the label namespaces, because many live keys use `countryCode` and `host.asn`.

Release: v0.4 (PR 1), after PR 1 feedback (PR 2).
Decides: R-37.

<a id="adoption"></a>
## Adoption order

1. **Store** every measurement (v0.4). Nothing published depends on it; every later form is built from it.
2. **Publish layers 1, 2 and 3** with the user's key (v0.4, opt-in). Layer 2 is harmless to old readers and gives BigBrotr's events a meaning that today's events lack. The project publishes the profile article with the v0.4 release.
3. **Open PR 1** when v0.4 ships, with BigBrotr as the implementation.
4. **Open PR 2** after PR 1 has had feedback, with two implementations if possible (BigBrotr, and nostr.watch declaring its profile).
5. **Follow review.** If reviewers rename a layer-2 element before merge, BigBrotr follows in the next release. A change to BigBrotr's profile is a new profile version (`nip66-profile-bigbrotr-2`); version 1 stays valid.

Release: v0.4.
Decides: R-37, C-CEN-16.

<a id="open"></a>
## Open choices for the owner

Each line states the decision this spec uses.

- Open: `timeout` order (owner, R-37). Written check first, read both, because 44 of 60 live monitors write the check first (measured).
- Open: `expiration` on every 30166. Used: yes, `created_at + 3 × frequency`.
- Open: the operator pubkey (`p`). Used: not published in v0.4.
- Open: label namespaces. Used: `ISO-3166-1` and `IANA-asn` (NIP-32 style), coordinated with nostr.watch in PR 2.
- Open: the profile article signed by the BigBrotr project key, so every installation references one coordinate. Used: yes.
- Open: PR 1 as a rewrite of #2241 or a new PR. Used: rewrite #2241.
- Open: the probe kind and the probe's AUTH behaviour wait for a live test ([census.md#write-probe](census.md#write-probe)).
- Open: which `rtt-read` definition and which `timeout` order the main readers (nostr.watch, applesauce, Amethyst) use, and how many publish relays accept a 54-tag, 2 KB 30166 from a new key (studies S17, S18).

Release: v0.4

Decides: R-37, R-36.
