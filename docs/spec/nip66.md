# NIP-66: what is stored, what is published

BigBrotr measures relays ([census.md](census.md)) and stores every measurement first. Publication is a second, optional step: when the user turns it on, the census publishes NIP-66 events signed by the installation's identity key. By default an event carries today's NIP-66 tags unchanged, plus one small addition that is proposed upstream: one `c` outcome tag per check. The other facts (TLS, DNS, network, HTTP, write retention) stay in storage, SQL and the API; publishing them as extra tags is an opt-in setting, declared by one tag in the monitor's own 10166. No monitor has to adopt BigBrotr's format, and no reader breaks.

Numbers marked (measured) name their source: the test corpus (2026-03-15 to 2026-06-15), or live public relays read on 2026-12-10.

<a id="scope"></a>
## Scope

- **Storage first.** Every check result is stored in `checks` and its documents tables, whether or not publication is on: `open` and `read` from v0.3, every check from v0.5 ([census.md#check-result](census.md#check-result)). Any later publication form is built from storage.
- **Publication is opt-in** and needs an explicit setting ([enable](#enable)).
- **Publication never probes.** The builder reads the census rows of `checks` of the last 24 h with the documents and the addresses that they name, `rounds`, the outcome of the round that the census has just judged with the time of its evidence (G1, [rules](#rules)), and the socket state of the relay in `relay_status`. It never opens a connection to a measured relay.

Release: v0.5.

<a id="today"></a>
## Today's NIP-66

Text read in `nostr-protocol/nips` at commit `7b2b463` (2026-12-02). Status `draft` `optional` `relay`.

- **Kind 30166** (addressable, one per author and `d`): relay characteristics from NIP-11 or from probing. The only required tag is `d`, the relay's normalised URL (or a hex pubkey for relays without URL). Other tags: `rtt-open`, `rtt-read`, `rtt-write` (ms), `n` (`clearnet`, `tor`, `i2p`, `loki`), `T` (relay type, PascalCase, enumerated only in an issue), `N` (supported NIPs), `R` (requirements `auth`, `writes`, `pow`, `payment`, `!` for false), `t` (topic), `k` (accepted kinds, `!` for rejected), `g` (NIP-52 geohash). `content` MAY hold the NIP-11 document. The example also uses `["l","en","ISO-639-1"]`, which the list does not define.
- **Kind 10166** (replaceable): a monitor's intent to publish 30166 at a regular frequency. Tags `frequency` (s), `timeout` (text: index 1 = ms, index 2 = check; example: the reverse), `c` (checks, with example values `open`, `read`, `write`, `auth`, `nip11`, `dns`, `geo`; the example event uses `ws` and `ssl`), `g`. Monitors SHOULD also publish kind 0 and kind 10002.
- **Risk mitigation:** clients MUST NOT require 30166 to work; monitors may be wrong or malicious; clients SHOULD NOT trust one source.

Upstream history (read with `gh` on `nostr-protocol/nips`): PR #1986 (2025-08) removed the meaning "published when the relay is online" and the global tags such as `p`. On issue #2171 the NIP-66 author wrote that output definitions were removed deliberately, because every attempt to define them stalled the NIP, and proposed dot-notation label namespaces. The owner's PR #2241 is open since 2026-02-26 with 0 reviews.

Other practice: nostr.watch relaymon re-checks a healthy relay when its result is 1 day old, publishes state changes as kinds 1066 and 20166 (ephemeral, `status` up or down) and trust scores as kind 30385, and merges path URLs by NIP-11 hash plus per-host overrides written by hand (measured, the relaymon configuration and code of nostr.watch).

Release: none (reference).

<a id="weak-points"></a>
## Weak points

| # | Weak point | Evidence |
|---|---|---|
| W1 | `timeout` order: text and example disagree | live: 44 monitors write the check first, 16 the ms first (measured) |
| W2 | check names are examples, not a vocabulary | live `c` values: `open read write nip11 ssl dns geo net http ws info` (measured) |
| W3 | `ssl`, `dns`, `geo` can be announced but have no result tags | text |
| W4 | no failure meaning: a missing tag can mean not run, failed, not supported or no value; a missing event can mean down, not monitored or monitor offline | text; the "published only when online" rule was removed in 2025-08 |
| W5 | no time per measurement; `created_at` has no stated meaning | text |
| W6 | staleness: the 30166 of a relay that stopped answering stays for ever | live: 3,333 events from 46 monitors, the oldest from 2025-01-04; 0 use `expiration` (measured) |
| W7 | `d` form unclear: `wss://host/` or `wss://host` | live: 1,897 `d` values for 1,553 relays; one large monitor writes no root slash, the others 85-100% (measured) |
| W8 | `R` mixes NIP-11 claims and probe results; `R pow` has no difficulty | live: `["R","pow","16"]`, `["R","ssl"]` (measured) |
| W9 | `T` points to an issue, not a list | live: `T` in 1.2% of events (measured) |
| W10 | `g` precision is free; monitors write ladders | live: 7.4 `g` tags per event on average, up to 27 (measured) |
| W11 | `l`/`L` used but not defined; namespaces differ per monitor | live: `countryCode`, `host.asn`, `host.as`, `ISO-639-1`, `nip11.version`, … (measured) |
| W12 | read and write RTT have no definition | the crawler of the test corpus counted "no events returned" as a read failure: 198,575 checks (measured, test corpus) |
| W13 | content size unbounded | NIP-11 documents: p50 663 B, p99 1,174 B, max 87,453 B (measured, test corpus) |
| W14 | common tags not in the text: `s`, `p`, `r`, `client`, `W`, `l`/`L` | live (measured) |
| W15 | kind 30166 is also used by relays to describe themselves | 469 keys published 30166 in the test corpus window, 42 with `rtt-open` (measured) |
| W16 | no version or extension marker | nostr.watch writes `["l","draft7","nip66.draft"]` (measured, live) |
| W17 | no vantage, data source or probe definition | text |

The weakness is not the number of tags. A reader cannot tell what an absent value means. BigBrotr answers W1, W4, W5 and W6 with the `c` tag of layer 2, the rule of [expiration](#expiration) and the liveness rule of [readers](#readers); W7, W8 and W10 with its own writing rules in layer 1; W16 with the `extension` tag of the 10166 ([extended tags](#extended)). The rest stays as upstream defines it.

Release: none (reference).

<a id="internal-model"></a>
## The internal model in brief

The census stores one row per check per subject per round with a `status` (`ok`, `fail`, `skip`, `unknown`) and a `reason` from a closed list; NIP-11 documents, certificates and address data are stored once by content ([census.md#check-result](census.md#check-result); DDL in [data.md](data.md)). Host facts are measured once per host and address facts once per address ([census.md#checks](census.md#checks)).

How storage maps to publication:

| Stored | Published |
|---|---|
| `ok` | `["c", <check>, "ok", …]` and the value tags of that check |
| `fail` | `["c", <check>, "fail", <time>, <reason>, …]`, no value tags for that check |
| `skip` (disabled, not applicable, no database, dependency, pace) | no `c` tag for that check; for `open` and `read` the check before it counts (G1), but not after a `dependency`: there the `open` ran and failed |
| `unknown` (canary failed, local fault) | never published: an unknown round publishes nothing; a single `unknown` row in a round that is ok gets no `c` tag, as if not run; for `open` and `read` the check before it counts (G1) |
| `fail` with reason `blocked-address` (the dial guard refused the address) | no `c` tag: a local rule, not a relay fact |
| an `open` or `read` answer of the `refused` class ([census.md#refused](census.md#refused)), a `CLOSED blocked:` to the `read` included: it says what the relay does to this monitor, not what the relay is | no event from that round: the relay did not answer NIP-01 on that connection, and BigBrotr never reads a refusal as "down"; while no later round answers, the last event expires |
| a `limited` round (a fresh connection failed or was refused while a socket of this installation delivered, [census.md#health-evidence](census.md#health-evidence)) | no event from that round; the next round that is answered, by the same socket too, gives it (G1) |
| the newest census check that ran did not answer, and a later round was answered by collect | no tag for the part that failed or was refused: no `c open` and `rtt-open`, or no `c read` and `rtt-read` (G1) |

For `ssl`, the stored row has the result in `verify`. A certificate that does not verify has the stored reason `tls`, and the published reason is the `verify` value (`expired`, `hostname`, …). When `verify` is `error` (the handshake itself failed), the published reason is the stored one, what ended the handshake: `tls`, `timeout` or `protocol`.

Release: v0.5.

<a id="enable"></a>
## Turning publication on

```toml
[census.publish]
enabled = true
relays = ["wss://relay.damus.io", "wss://nos.lol"]   # where 30166, 10166, 10002 and the kind 0 are pushed
# extended = false                                  # true: also publish the extended tags
# vantage = "auto"                                  # g of the 10166: "auto", a 2-character geohash, or "" for none
# key_file = "/run/secrets/nip66_key"              # sign with this key instead of identity_key
```

- **The key.** Events are signed by `identity_key` (`BIGBROTR_IDENTITY_KEY_FILE`), the installation's one name on the network, or by the file of `key_file` for a user who already runs a public monitor key ([census.md#keys](census.md#keys)). A missing key file is an error (exit 2) that prints the command that makes it. The probe key never signs NIP-66.
- **The setting.** Nothing is published without `enabled = true` (P12), so a key file alone never starts publishing. Before v0.9 `enabled = true` without `relays` is an error (exit 2). From v0.9 `relays` may be empty when `"relay"` is in `[serve] surfaces`: the events are then only served by the relay interface ([own events](#own-events)); with neither it is an error.
- **The kind 0** is published with the first event; its `name` and `nip05` come from the `[identity]` table, and without them it still says what the key is ([monitor identity](#monitor-identity)).
- **The clock.** While the clock of the host is off by more than 60 s (start value; the offset of [census.md#clock](census.md#clock)), the census signs no own event and no probe event, and collect answers no AUTH. Everything else goes on: the checks, and the sends of the events that are signed already. Signing starts again at the first offset at or under the limit. `status` names the stop (`clock off by 90 s: nothing is signed`); an offset that is not known stops nothing, and `status` says `clock offset unknown`. Why: `created_at` would be wrong, relays refuse such events (NIP-42 checks about 10 minutes; relays state a `created_at_upper_limit` of 900 s), and a refusal for this host's clock must never be stored or published as a fact of a relay.
- **`OK true` is not proof.** A relay can answer `OK true` and not keep an event, and the deliverer reads nothing back ([own events](#own-events)). `relaypag.es` and `relay.nostr.watch`, two of the three default NIP-66 relays of nostr.watch, answered `OK true` to the 10166 and the 30166 of three new keys and dropped each one that carried an `expiration` tag ([expiration](#expiration)); they kept the same events without the tag, the form that BigBrotr publishes. A user who doubts a relay reads the events back there with a `REQ` by the signing key.
- Events are pushed only to `[census.publish] relays`, through the dial guard, and never over a connection with an unverified certificate; the relay interface also serves them to a `REQ` by the signing key ([own events](#own-events)).
- `config check` shows what will go out:

```
$ bigbrotr config check
publication
  effect    census publishes NIP-66: yes
  key       identity_key (BIGBROTR_IDENTITY_KEY_FILE) · mode 0600
            npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg
  served    the relay interface answers REQ by the signing key (access private:
            a token, or NIP-42 with a key of the tokens file and [serve] url)
  relays    2 relays: wss://relay.damus.io, wss://nos.lol
            strictest max_event_tags 2000
  30166     every hour per relay · about 43,200 events/day at 1,800 relays
  10166     on change · checks open read nip11 http ssl dns geo
  extended  off (the facts stay in SQL and the API; extended = true publishes
            them)
  kind 0    no name ([identity] name is not set): it says what the key is
  g tag     at most 4 characters (39 × 20 km), fewer by the accuracy radius of
            geo_database; none for CDN addresses
  vantage   u0 in the 10166 (auto: egress address in geo_database)
```

This is the file above with a `[census] geo_database`. The relays of the line `30166` are the active ones with health `up`. The limits are those of the stored NIP-11 of each publish relay; one that no census has read counts as having none. A publish relay below the smallest event of a relay that answered every check has a line of its own: `left out of the 30166 delivery: wss://relay.example.org (max_event_tags 13, the smallest event has 14 tags)` ([size](#size)). The place is the one of the newest round. Without the engines these are not known, and a note says why. With the publication off the block is the one line `effect    census publishes NIP-66: no`, also with a key in place. A key file that breaks a file rule is an error (exit 2), and what the edit changes is said with every other change ([config.md#config-check](config.md#config-check)). `served` says who can read the events from the installation's own relay interface; without `"relay"` in `[serve] surfaces` it says `no`, and an empty `relays` is then an error.

Release: v0.5.

<a id="layers"></a>
## What an event carries

| Part | What | Defined by | Published | Upstream |
|---|---|---|---|---|
| Layer 1: base | today's tags, unchanged in name and form: `d n rtt-open rtt-read rtt-write N R t g l L`, NIP-11 in `content`; and `s`, a common tag that is not in the NIP ([layer 1](#layer-1)) | today's NIP-66 | always | already there |
| Layer 2: outcome | one tag per check: `["c", <check>, ok\|fail, <time>?, <reason>?, <detail>?]` | a short addition to NIP-66 | always | the one small PR of [upstream](#upstream) |
| Extended tags | TLS, DNS, network, HTTP and write-retention facts, in BigBrotr's format `bigbrotr-1` | BigBrotr; declared by one `extension` tag in its 10166 | only with `[census.publish] extended = true` | not proposed |

A reader that knows only layer 1 keeps working, because layer 2 and the extended tags only add tags.

Release: v0.5.

<a id="layer-1"></a>
## Layer 1: base tags

| Tag | Value form | Unit | Required | Rule in BigBrotr | Example |
|---|---|---|---|---|---|
| `d` | relay URL: canonical form of [census.md#url-rules](census.md#url-rules), root written as `/` | | yes | RFC 3986 §6.2.3 gives `/` for an empty path; it is the majority form (W7). A path URL has no trailing slash. A URL with `secret_path` is never published. | `["d","wss://relay.example.com/"]` |
| `n` | `clearnet`, `tor`, `i2p`, `loki` | | yes | network of the URL | `["n","tor"]` |
| `rtt-open` | integer, decimal | ms | with `c open` (G1) | the median `ms`, of the nearest rank, of the `ok` census `open` checks of the 24 h before `created_at` (start value): TCP connect start → WebSocket upgrade complete (TCP + TLS + upgrade, no DNS, [census.md#checks](census.md#checks)) | `["rtt-open","187"]` |
| `rtt-read` | integer | ms | with `c read` `ok` (G1) | the median of the `ok` census `read` checks of the same 24 h: `REQ` sent → first `EVENT` or `EOSE` | `["rtt-read","243"]` |
| `rtt-write` | integer | ms | when `write` is ok | probe `EVENT` sent → `OK true` | `["rtt-write","198"]` |
| `N` | integer, one per tag | | when `nip11` is ok | `declared_nips` (NIP-11 `supported_nips`), each number once and at most 64 tags, and none of a list over 4,096 bytes ([census.md#nip11-rules](census.md#nip11-rules)): what the relay declares, as NIP-66 defines `N` | `["N","77"]` |
| `s` | NIP-11 `software`, as the relay states it | | when `nip11` is ok | no tag when it has more than 128 characters or holds a control character: a part of it would name another software; the tag by which a reader filters relays by software (`#s`). Not in the text of NIP-66, and common: 17 of the 36 monitors of the test corpus that write `rtt-open` write it, on 62% of their events (measured, one file of 64) | `["s","git+https://github.com/hoytech/strfry.git"]` |
| `R` | `auth`, `payment`, `writes`, `pow`, `!` for false; `pow` may carry a 3rd element, the difficulty in bits | | when a source exists | derivation table below | `["R","pow","16"]` |
| `t` | topic | | when `nip11` is ok | NIP-11 `tags`, each text once and at most 64 tags; a text of more than 128 characters or with a control character gives none | `["t","bitcoin"]` |
| `L` / `l` `ISO-639-1` | language code | | when `nip11` is ok | the first part of each NIP-11 `language_tags` entry that is a code of two letters (`en` of `en-419`; none for `*`), in lower case, each code once and at most 64; one `L` per namespace | `["L","ISO-639-1"]`, `["l","en","ISO-639-1"]` |
| `g` | geohash, one per tag | | when `geo` is ok and the address is not in the CDN ranges | first `g` = the location at the precision whose cell, by its diagonal, is not smaller than the accuracy radius (20 km → 4, 200 km → 3, 1,000 km → 2), at most 4, and 2 where the file gives no radius; then every shorter prefix down to 1, for `#g` prefix search. Never for an address in the shipped CDN ranges: the database gives the place of the edge, not of the relay ([census.md#geo](census.md#geo)) | `["g","u0yj"],["g","u0y"],["g","u0"],["g","u"]` |
| `content` | the raw NIP-11 bytes as fetched, or empty | | — | only when `nip11` is ok and at most 28,800 s old, the body is valid JSON and at most 16 KiB; otherwise empty | |

BigBrotr writes no `T` (only an issue defines it, and a monitor must not invent it from heuristics), no `k` (no measured source beyond the probe's own kind), and no `p` (the NIP-11 `pubkey` can notify operators in some clients; upstream removed it as a global tag).

`R` derivation. A measured answer wins over NIP-11; NIP-11 `limitation` is the source only where no measurement exists. A refusal of the probe is not a measurement of the relay: it may be about the probe's kind.

| Key | `R` true | `R` false (`!`) |
|---|---|---|
| `auth` | `read` failed with `auth-required` | `read` ok without AUTH and with no `AUTH` challenge on that connection, **and** either `write` ok without `after-auth` or NIP-11 `auth_required = false`. Otherwise no `auth` value |
| `payment` | `write` failed with `payment-required`; else NIP-11 `payment_required = true` | `write` ok; else NIP-11 `payment_required = false` |
| `writes` | NIP-11 `restricted_writes = true` | `write` ok without `after-auth`; else NIP-11 `restricted_writes = false` |
| `pow` | `write` failed with `pow` (3rd element: the difficulty); else NIP-11 `min_pow_difficulty > 0` (3rd element: that value) | `write` ok; else a NIP-11 `limitation` whose `min_pow_difficulty` is absent or 0 |

A `write` that failed with `auth-required` never sets `R auth`: NIP-78 asks relays to require AUTH for the probe's kind 30078, so the answer may be about the kind, not the relay ([census.md#write-probe](census.md#write-probe)). A `write` that failed with `restricted` or `blocked` sets no `writes` value: a relay with a kind allow-list refuses kind 30078 and accepts the kinds people publish; NIP-11 then decides. A `write` that is ok `after-auth` sets no `writes` value from the probe; it does say `!payment` and `!pow`, as the relay took the event of a key that paid nothing and made no work. The difficulty of a refused `write` is the largest number from 1 to 256 in the answer of the relay, which can also name the smaller one of the event ("difficulty 2 is less than 30"); with no such number, or with a `min_pow_difficulty` over 256, `pow` has no 3rd element. A document with no `limitation`, or with a `min_pow_difficulty` that is no number, says nothing of `pow`. Why `!auth` needs the write side: clients read `R` to choose where to publish, and a relay that needs AUTH only to write (an inbox, a paid relay with free reads, a web-of-trust relay) answers anonymous reads; a relay that sends an `AUTH` challenge and an empty `EOSE` to anonymous reads hides what it holds behind AUTH.

Release: v0.5.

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

Check vocabulary (the same names as the `c` values of 10166):

| Check | What it measures | Layer 1 value tags when `ok` |
|---|---|---|
| `open` | WebSocket handshake | `rtt-open` |
| `read` | `REQ` with `limit:1` until `EVENT` or `EOSE` | `rtt-read` |
| `write` | the probe event is accepted (`OK true`) | `rtt-write`; informs `R` |
| `stored` | the accepted probe event is read back on a second connection | none |
| `retained` | the probe event of the day before is still there, about 24 h after its write | none (extended: `write-age`) |
| `nip11` | GET with `Accept: application/nostr+json` | `content`, `N`, `R`, `t`, `l` |
| `ssl` | TLS handshake with chain verification for the host name | none (extended: `ssl-*`) |
| `dns` | A, AAAA, CNAME, NS | none (extended: `dns-*`) |
| `net` | ASN and prefix of the address used by `open` | none (extended: `net-*`) |
| `geo` | location of the same address | `g` |
| `http` | headers of the WebSocket upgrade response | none (extended: `http-server`) |

Readers SHOULD map the earlier names that other monitors still publish: `ws` = `open` + `read`; `info` = `nip11`.

Reason vocabulary:

| Group | Values |
|---|---|
| connection | `timeout`, `no-name`, `dns`, `port-closed`, `unreachable`, `tls`, `http`, `protocol` |
| NIP-01 `OK` and `CLOSED` prefixes, as written (NIP-42 adds `auth-required`) | `auth-required`, `payment-required`, `pow`, `restricted`, `blocked`, `rate-limited`, `invalid`, `unsupported`, `mute`, `error` |
| probe | `missing`, `replaced` |
| `ssl` verification | `expired`, `not-yet-valid`, `hostname`, `untrusted`, `self-signed`, `incomplete-chain`, `revoked` (and `tls` when the handshake itself failed) |

A reader keeps an unknown reason as text and treats it as `error`.

Release: v0.5

<a id="rules"></a>
### Rules

- **G1. When BigBrotr publishes.** BigBrotr publishes a 30166 for a relay only when the relay is up: its last judged round is `answered` by the health rule of the census ([census.md#health-evidence](census.md#health-evidence)). The evidence of that round is the `open` + `read` check of the census, a new connection of collect whose `REQ` got an answer, or a `live` row: a socket that collect holds to the relay delivered. A `limited`, failed, refused or unknown round gives no event. `created_at` is the time of that evidence: the `at` of the connection that answered, or the newest `last_at` of its `live` rows when no new connection gave the round its outcome. So each event says that the relay answered this installation at `created_at`. The interval of the checks sets one bound, in [cadence](#cadence). This is BigBrotr's own rule, not a rule of NIP-66: upstream removed the meaning "published when online" in 2025-08, so a reader of other monitors reads the `c open` tag, not this rule.

  `c open` and `c read` come from one census check, the newest one that ran, and carry its time. A check that is `skip` (its host is paused, for example), `unknown` or in an unknown round did not run: the health rule takes nothing from it, and the check before it counts. `c open` is `ok` or left out. `c read` is written when the health rule takes the `read` as an answer (`ok`, or `fail` with a reason such as `auth-required`), and left out after a refusal (`rate-limited`, `blocked`) or no answer (`timeout`, `protocol`); a `c open` that is `ok` stays. Why left out: a reader takes `c open` `fail` as "down", and this relay has answered since.
- **G2. Values** are strings. Integers are decimal, without sign or leading zeros. Times are Unix seconds. Durations are integer milliseconds. A failed or not-run measurement never appears as `0`.
- **G3. Absence.** No `c` tag for a check: not run, or not reported. `c … ok` and no value tag: it ran and there is no such value (for example no AAAA record). `c … fail`: it ran and failed, and the reason says why. Local faults and unknown rounds are never published.
- **G4. Age.** A value observed before `created_at` carries its time in its `c` tag. A monitor never re-dates a value. BigBrotr publishes no value older than 28,800 s, but the facts of the write probe, `write`, `stored` and `retained`, which it takes once a day: they hold for 90,000 s (25 h). A value tag appears only when its `c` tag is `ok` and within that age, and a `c` tag older than that age is left out too. So a relay on the weekly write probe ([census.md#write-probe](census.md#write-probe)) has its `write` outcome in its 30166 for 25 h after each probe and no `c write` tag between two probes: the refusal stays in SQL, the API and the CLI. `rtt-open` and `rtt-read` are the medians of the 24 h before `created_at` (start value). Their time is that of the newest check, which `c open` and `c read` carry, and each is left out when its `c` tag is left out or `fail`, also when the 24 h hold older `ok` checks.
- **G5. Unknown tags** are ignored by readers (NIP-01). A tag never changes meaning, unit or form; a change needs a new tag name. No version numbers in layers 1 and 2.
- **G6. Detection.** A 30166 with at least one `c` tag carries outcomes.

Times in BigBrotr: `open`, `read` share `created_at` (no time element) when their check is the evidence of the event; in an event that rests on a socket or a connection of collect they carry the time of their check. `write`, `stored`, `retained` carry the probe time. `nip11` (hourly), `http`, `dns`, `ssl` (6-hourly) carry their check time. `net` and `geo` carry the time of the latest `dns` check that returned the address ([census.md#checks](census.md#checks)), and that of the `open` when the host of the URL is an IP address, which no `dns` check resolves.

Release: v0.5.

<a id="expiration"></a>
## Expiration

A 30166 expires 3 × `frequency` after its `created_at`; with `frequency = 3600` that is `created_at + 10800`. Nothing in the event says so: it carries no `expiration` tag (NIP-40). A reader takes the time from `created_at` and the `frequency` of the monitor's 10166.

- **What it gives.** With the liveness rule of [readers](#readers), a reader can tell "relay not reached" (its event expired while the monitor publishes for other relays) from "monitor dead" (no fresh 30166 at all). This answers W6 for a reader that applies the rule, with no new tag. One reader already counts this way: applesauce keeps a report for 3 × `frequency`, and for at most 1 h unless the application sets more ([readers](#readers)).
- **Why no tag.** `relaypag.es` and `relay.nostr.watch`, two of the three relays that nostr.watch reads by default, drop an event that carries the tag and keep the same event without it. Three new keys sent a 10166 and, 1 minute later, one 30166 to both relays at the same time: one key with an `expiration` 3 h ahead on every event, one with 12 h, one with none. Each relay answered `OK true` to all six events. At each of six reads, from 1 minute to 2 h after the 30166, each relay served both events without the tag and none of the four with it; 9 h after the send `relaypag.es` still served the two without it (measured 2026-12-14, the `tools/longrun` job `nip66-keep`, study #1112). So the cause is the tag: not the key, not the size ([size bounds](#size)), and not the time left. Both relays declare NIP-40 and have one operator; what in them removes the events is not known. A tag that takes the event from the relays where readers look answers nothing, and no other monitor writes it: 0 of 25,428 kind 30166 events on the two relays, 0 of 333,560 in the test corpus (measured).
- **On a publish relay** the last 30166 of a relay that is no longer up stays until a newer one replaces it, as for every monitor of the feed: at most one event per relay.
- **In the installation** the census removes each expired own 30166 from `own_events` at its next round ([own events](#own-events)). From v0.9 the relay interface serves what the table holds and has no rule for the age ([api.md#archive-relay](api.md#archive-relay)): it serves the `own_events` row of an expired 30166 for at most one census round (30 minutes, start value) while the census runs, and for as long as the census is stopped.
- **In the archive** a copy of an own 30166 that collect fetched from a relay is an event of the network ([own events](#own-events)), and the bound above is not for it. Without the tag it has no NIP-40 mark, so the relay interface serves it as any archived event, with no age rule, while it is the current version of its address. So the last 30166 of a relay that is no longer up stays served there after its `own_events` row is gone: at most one event per relay, as on a publish relay. The reader's rule is the same on each of these ways.
- The write probe's event is no 30166 and has its own rule ([census.md#write-probe](census.md#write-probe)).
- An alias or blocked relay gets no new event; its old one expires. No NIP-09 deletion is sent, for these or for a relay that is no longer up: a kind 5 for each outage is one more event on the relay each time.

Release: v0.5.

<a id="extended"></a>
## Extended tags (opt-in)

`[census.publish] extended = true` adds the tags below to every 30166, in BigBrotr's format `bigbrotr-1`. Off by default: the same facts are in SQL, the API and the CLI for anyone who reads BigBrotr's storage, no other reader of these tags is known, and they add about 37% to the tags of an event.

**Declaration.** One tag in the monitor's own 10166 names the format and the page that describes it:

```json
["extension", "bigbrotr-1", "https://bigbrotr.com/nip66/bigbrotr-1"]
```

- A 30166 carries no marker of its own: a reader finds the format in the 10166 of the same author.
- The page is part of the documentation site, and the format is a constant of the binary. From v1.0 a published version never changes; a change is the next name (`bigbrotr-` and the next number), and the 10166 then names the new one. Before v1.0 a change edits `bigbrotr-1` ([README.md#no-trail](README.md#no-trail)).
- No project key, no signed article and no `a` tag: the declaration is the monitor's own statement about its own events. A signed description is a later row (trigger: a reader asks for these tags in 30166).

Principles: flat two-element tags (except the NIP-32 labels), one fact per tag, no JSON in tags; units fixed by the format; only fields with analytic value; a value only when its check is `c … ok`.

| Tag | Value | Unit | From check | Example |
|---|---|---|---|---|
| `W` | one NIP-11 `attributes` entry per tag, within the bounds of `t` | | `nip11` | `["W","Search"]` |
| `ssl-expires` | certificate notAfter | Unix s | `ssl` | `["ssl-expires","1801180799"]` |
| `ssl-issuer` | issuer organisation (O), at most 128 characters | | `ssl` | `["ssl-issuer","Let's Encrypt"]` |
| `ssl-protocol` | negotiated TLS version | | `ssl` | `["ssl-protocol","TLSv1.3"]` |
| `ssl-fingerprint` | SHA-256 of the DER certificate, lower-case hex | | `ssl` | `["ssl-fingerprint","970c…7771"]` |
| `dns-a` | one IPv4 address per tag, sorted, at most 4 | | `dns` | `["dns-a","203.0.113.45"]` |
| `dns-aaaa` | one IPv6 address per tag, sorted, at most 4 | | `dns` | `["dns-aaaa","2001:db8::45"]` |
| `dns-cname` | CNAME target, at most 128 characters | | `dns` | `["dns-cname","relay.example.net"]` |
| `net-ip` | the address `open` connected to | | `net` | `["net-ip","203.0.113.45"]` |
| `net-prefix` | announced prefix of that address; no tag for a text over 128 characters or with a control character | CIDR | `net` | `["net-prefix","203.0.113.0/24"]` |
| `net-asn-org` | AS organisation; no tag for a text over 128 characters or with a control character | | `net` | `["net-asn-org","Hetzner Online GmbH"]` |
| `L` / `l`, ASN namespace | AS number, decimal, no `AS` prefix | | `net` | `["L","IANA-asn"]`, `["l","24940","IANA-asn"]` |
| `L` / `l`, country namespace | alpha-2 country of `net-ip`; never for an address in the CDN ranges | | `geo` | `["L","ISO-3166-1"]`, `["l","DE","ISO-3166-1"]` |
| `net-cdn` | the CDN provider when `net-ip` is in the shipped CDN ranges: the ASN and the prefix are then those of the edge network, not of the relay's host | | `net` | `["net-cdn","cloudflare"]` |
| `http-server` | `Server` header of the upgrade response, at most 64 characters | | `http` | `["http-server","nginx/1.26.2"]` |
| `write-age` | age of the probe event that `retained` found | s | `retained` | `["write-age","86390"]` |
| `read-empty` | `1` when `read` got `EOSE` with no event | | `read` | `["read-empty","1"]` |

With the extension on, the 10166 also carries one `source` tag per database: `["source", <check>, <edition>]`, from the `.mmdb` metadata (`["source","geo","DBIP-Country-Lite 2026-12-01"]`).

Kept in storage, never published: DNS NS, PTR; SAN and certificate dates other than expiry; latitude and longitude; NIP-11 conformance errors; `reason_text`; the NIP-11 `pubkey`.

Rules for a reader:

1. Layers 1 and 2 are enough for liveness, latency, NIPs, requirements, location and check outcomes.
2. A reader that does not know the format named in the 10166 ignores every other tag. It never guesses a meaning from a tag name, even when two monitors use the same name.
3. It MAY open the page named in the `extension` tag and show it to a person.
4. It never treats the absence of extended tags as a result. Only `c` tags carry outcomes.

**Label namespaces.** The ASN labels use the namespace `IANA-asn` and the country labels `ISO-3166-1`. These names are final for `bigbrotr-1`. Why: each names the registry that owns the values, as `ISO-639-1` already does in live events and in NIP-32. BigBrotr publishes its format without waiting for an upstream agreement: a different name agreed before v1.0 edits `bigbrotr-1` ([README.md#no-trail](README.md#no-trail)); one agreed after v1.0 is the next format version, and a reader tells the two apart by the `extension` tag of the 10166.

Release: v0.5.

<a id="size"></a>
## Size bounds

Measured on example 1 below: 38 tags, about 1.7 KB signed with a 0.5 KB NIP-11 document (estimate from the example). Example 2 adds 14 extended tags: 52 tags, about 2 KB.

Relays do not refuse this size. One 30166 of 38 tags and 1,988 bytes, with layer 2 and an `expiration`, signed by a key with no other event, went to 22 relays: the two of [enable](#enable) and the 20 that served the most 30166 events in 24 h. 20 accepted it and 18 served it back by id (measured 2026-12-13, `gates/nip66-readers/run`). No relay named the size: `relay.cloistr.xyz` asked for AUTH, `relay.nostr.watch` sent no `OK`, `relaypag.es` answered `OK true` and did not serve the event, and `relay.damus.io` answered `OK true` and then HTTP 503 to the read-back connections. `relaypag.es` and `relay.nostr.watch` serve larger events of other keys: 143 and 148 of their newest 500 have at least 38 tags and 1,988 bytes (measured). A 10166 does not change this. A second new key published its 10166 first, then one 30166 after 1 minute and one after 1 h, each with an `expiration`: each of the two relays served the first 30166 within 20 s and not 59 minutes later, and never the 10166 or the second 30166; `relaypag.es` answered `OK true` to all three, `relay.nostr.watch` to one (measured 2026-12-13, the `tools/longrun` job `nip66-feed`). Both relays serve the single 30166 of keys with no 10166 for longer than 1 h. They dropped these events for the `expiration` tag: the same 30166 without it (37 tags, 1,960 bytes), from a third new key, stayed on both ([expiration](#expiration)).

| Part | Tags (clearnet relay, all checks) |
|---|---|
| layer 1 | `d n` + 3 `rtt` + `N` (p50 10, p90 15 per relay, measured) + `s` + 4 `R` + `t` + up to 4 `g` + one `L`/`l` pair ≈ 27 |
| layer 2 | up to 11 `c` |
| extended (opt-in) | about 14 |

Relays with low limits exist: 200 hosts of the test corpus state `max_event_tags`, 33 of them 100 or less, a few 10 or 14 (measured); strfry's default is 2,000.

Rule: the builder makes one event for the strictest publish relay, from the `max_event_tags` and `max_message_length` that the census read in their NIP-11. A publish relay that the census does not measure gets its NIP-11 fetched by the deliverer at start and once a day, through the dial guard; a publish relay without these limits counts as having none. Over a limit, it drops in this order:

1. all extended tags;
2. the `g` prefixes (the first `g` stays);
3. `N` beyond 20;
4. the `content` (empty);
5. the rest of `N`, then `t`, the language labels, `s` and the first `g`, each whole and only while the event is still over the limit: what is left is the smallest event.

It never drops layer 2 and never cuts the middle of a part. A reader sees a coherent event or a smaller coherent event. A publish relay whose limits are below the smallest event (`d n rtt-* R` + layer 2) is left out of the 30166 delivery and named by `config check`; it does not shrink the event for the others.

Release: v0.5.

<a id="cadence"></a>
## When a 30166 is published

- Every 3,600 s per relay (start value): each relay has a fixed point in the hour, `hash(installation value, relay id) mod 3,600 s` ([census.md#pace](census.md#pace), rule 1), and the first answered round that starts after it gives the event of that hour, so the events of all relays are spread over the hour. A change of the tag set goes out with the next event. About 43,200 events per day at 1,800 relays (arithmetic: 1,800 × 24). Why 3,600 and not the 14,400 s of the crawler of the test corpus: the main readers judge freshness by the hour ([readers](#readers)), and each round of 5 min brings evidence of a relay that collect reads, so a monitor that reports every 4 h reads as stale there for most of each cycle.
- **A relay that the census checks less often than every 2 h is announced only while collect holds a live socket to it** (socket state `connected`, [collect.md#backoff](collect.md#backoff), while the `collect` part of the `governor` row is fresh, [flow.md#governor](flow.md#governor): a collect that stopped leaves its last state in the rows). That is a relay on a host with more than 12 `active` relays where collect runs, or more than 60 in a monitor-only installation, which has no live socket ([census.md#host-part](census.md#host-part)). A live socket gets a pong every 60 s, so each 5-min round has a `live` row, and the event comes each hour, with `c open` at the time of its check or without it.
- About the other relays of such a host BigBrotr says nothing, also when a check answers or a history session leaves a `live` row (the daily walk of a relay in `revisit`). Their event would expire hours before the next one, and a reader would take a relay that is up for one not reached; a missing event is no claim ([readers](#readers)). `status census` prints how many they are ([census.md#reading](census.md#reading)). A relay whose live socket is gone for 3 h reads as not reached: collect could not connect again, or does not run. When a host grows past the bound, the last event of each relay with no live socket expires once.
- Up to an interval of 2 h each answered round counts. Two checks are at most the interval + 1 h apart, so at 2 h the next event comes when the last one expires at the latest (3 h, [expiration](#expiration)).
- Only for relays that are up by rule G1 ([rules](#rules)).
- Never for `down`, `dormant`, `alias`, `blocked` or `secret_path` relays, never for candidates, never from a failed, refused, `limited` or unknown round. While no round of the relay is answered it gets no new event: the detail stays in SQL, the API and the CLI, and the old event expires.
- Never re-dated: a value older than the age of [G4](#rules) is left out, not refreshed.

Release: v0.5.

<a id="own-events"></a>
## Own events and their delivery

Every event that the installation signs for the network is an *own event*: NIP-66 (30166, 10166, the kind 10002 and kind 0 of the signing key) and, from v0.10, NIP-85 (30382, kind 5 deletions and the kind 0 of the service key, [nip85.md#signing](nip85.md#signing)). One PostgreSQL table, `own_events`, keeps them with their exact bytes ([data.md#postgresql](data.md#postgresql)), and they leave in two ways, the same for every publication and both off by default (P12):

- **Pushed** to the relays that the operator lists for that publication (`[census.publish] relays`, `[rank.publish] relays`; default empty: the program never chooses where to publish), by the delivery rules below.
- **Served**, from v0.9, by the installation's relay interface to a `REQ` whose `authors` names one of the installation's signing keys, or whose `ids` name the event, under the access rules of the archive relay ([api.md#archive-relay](api.md#archive-relay)).

```mermaid
flowchart LR
  R[stored checks of a judged round] --> B[nip66 builder]
  B -->|every hour per relay| S[sign with identity_key]
  K[rank run] -->|changed assertions| S2[sign with the service key]
  S --> O[(own_events, PostgreSQL: exact bytes)]
  S2 --> O
  O -->|due sends, every 10 s| D[deliverer]
  D -->|EVENT| P[listed relays]
  P -->|OK true| D
  D -->|timeout or OK false: again at 1, 5, 30 min| O
  O -->|REQ by a signing key| A[relay interface, v0.9]
```

- The census holds the identity key (or the file of `[census.publish] key_file`) and signs NIP-66; maintain derives the service key and signs NIP-85.
- **One event per address.** The table keeps the newest event per signing key and address: `kind:d` of a replaceable or addressable event (`d` = `''` for 10166, 10002 and kind 0). A kind 5 of NIP-85 takes the address that it deletes. A newer event of an address replaces the older one and drops its undelivered sends, because a relay keeps only the newest version. An event leaves the table only when a newer event or a deletion replaces it, or when it expires: only a 30166 does, and at each round the census removes each one whose `created_at` is more than 3 × `frequency` ago ([expiration](#expiration); the table has no column for it); never because it was delivered or because a delivery gave up. Three exceptions: the last kind 0 and the kind 62 of a NIP-85 view that ended, each of which goes when its relays took it, or after 7 days ([nip85.md#signing](nip85.md#signing)); the NIP-66 events of an earlier signing key, which speak for a monitor that is no more: a census that starts with the publication on removes them before anything goes out, also the kind 0 of a probe key that is not in use now; and a `restore`, which brings back no NIP-66 event ([deploy.md#restore](deploy.md#restore)). The key of a kind 62 is `62:`.
- **Delivery** to each listed relay has its own row in `own_event_send`: `sent_at`, the last answer, the attempts. Exact bytes, so a retry delivers the same event (same id), never a re-dated one. A send is done at `OK true`; the deliverer reads no event back (`DECISIONS.md`, NIP-66 feed relays). After the first try it is tried again at 1, 5 and 30 minutes, then every 30 minutes. A send of a 30166 gives up after 28,800 s (its values are then too old); a send of any other event does not give up while the event is in the table. At most 10 events per second go to one relay (start value), all on one connection, which stays open between the rounds: a new connection for each round would take the 12 that the checks and collect share ([collect.md#limits](collect.md#limits)). The deliverer sends no AUTH. A relay that answers a batch and takes no event of it gets the next batch of that publication by the same steps, its new events with it: the other publication goes on. A relay that gives no connection or no `OK`, or that asks to slow down, rests by the same steps for every publication, and from the first step again after an event that it took. A connection on which a batch got no `OK` is closed. A new connection leaves the live sockets their part of the hour ([collect.md#limits](collect.md#limits)). A relay that the user lists later gets the stored 10166, kind 10002 and kind 0 with their bytes, and from `[rank.publish] relays` every stored event of the view in force; one that is off the list gets nothing more of that publication. The census brings the sends to the list when it starts. Only the events of a publication that is on go out: the deliverer reads what is due of a publication from the table alone, so it needs no signing key, and the last events of an ended NIP-85 view still go. A relay that answers `rate-limited:` or `auth-required:` gets the next try by the retry steps. A relay can also refuse an event for its age: `relaypag.es` answered `invalid: created_at too early` to three kind 5 events signed about 2 h before their send (measured 2026-12-14); such a send goes on by the retry steps: the send of a 30166 up to its limit, another one with no end. The due sends of a publication to one relay go newest first (by `created_at`), at most 500 at a time, and those of NIP-66 before those of NIP-85: a first push of ranks takes hours, and a 30166 is of use for 3 h. A relay that refuses every NIP-85 event has a bound: after 10 answers in a row of `OK false` with a prefix other than `rate-limited:` and `auth-required:` (start value), it gets one NIP-85 send in 30 minutes, the newest due one, until an `OK true`; then the retry steps and the cap of 10 a second hold again (`DECISIONS.md`, "A relay that refuses every NIP-85 own event"). Through the dial guard, never over a connection with an unverified certificate.
- **No secret path.** An own event never names a relay by a URL with `secret_path` ([census.md#url-rules](census.md#url-rules), R11), for each of them goes to every listed relay and to every reader. The 30166, the kind 10002 and the kind 62 of a NIP-85 view are made without such a URL, and the one function that writes the table refuses an event that has one in a `d`, `r` or `relay` tag, so a mistake of a later kind stops there.
- **Served** events are read from `own_events`, never from `events`: own events are not rows of `events` or `sightings`. A copy that the collector later fetches from a relay is stored as any event of the network.
- The write probe's test events are not own events: they are probes, signed by the probe key, sent to the probed relay only and never served, under the rules of [census.md#write-probe](census.md#write-probe). The probe key's kind 0 belongs to the write probe too.

Release: v0.5 (pushed: the table, delivery, NIP-66); v0.9 (served); v0.10 (NIP-85).

<a id="announcement"></a>
## The monitor announcement: kind 10166

| Tag | Value | Required | Rule | Example |
|---|---|---|---|---|
| `frequency` | seconds | yes | the real interval between two 30166 of an up relay (longer, up to 2 h, for a relay with no live socket on a host with 7 to 12 `active` relays, or 35 to 60 in a monitor-only installation, [cadence](#cadence)); readers use 2 × `frequency` for monitor liveness ([readers](#readers)) | `["frequency","3600"]` |
| `timeout` | check name, then ms | per check | written `["timeout", <check>, <ms>]` (the NIP example; 44 of 60 live monitors, measured). A reader accepts both orders: the integer element is the ms. The values are the clearnet values. | `["timeout","open","10000"]` |
| `c` | check name | per check | only the checks that really run, from the [vocabulary](#layer-2). `write`, `stored`, `retained` only with the write probe; `net`, `geo` only with their database. | `["c","ssl"]` |
| `extension` | format name, then the URL of its page | only with `extended = true` | [extended tags](#extended) | `["extension","bigbrotr-1","https://bigbrotr.com/nip66/bigbrotr-1"]` |
| `source` | check name, then the edition | per database, only with `extended = true` | data source and edition, from the `.mmdb` metadata | `["source","geo","DBIP-Country-Lite 2026-12-01"]` |
| `method` | the URL of the method page | yes | one constant, [monitor identity](#monitor-identity) | `["method","https://bigbrotr.com/nip66"]` |
| `g` | geohash of the vantage, 2 characters (start value: a cell of about 1,250 × 625 km) | when known and not turned off | `[census.publish] vantage`: `"auto"` (default) takes the census's own egress address and looks it up in `geo_database`; a 2-character geohash sets it by hand; `""` leaves it out | `["g","u0"]` |
| `content` | empty | | | |

The vantage `g` is the tag NIP-66 gives so that a reader can read the RTT values: every latency, and every relay this monitor does not reach, is a fact of one place. With `vantage = "auto"` the census reads its egress address from the source address of its own connections (the address the system picks for a connection to a canary relay); an address in a private or shared block (behind NAT) gives no place, and `config check` then says "vantage unknown: set [census.publish] vantage". The address is never stored or published; only the 2-character cell is, and the same cell goes into each `rounds` row ([census.md#canary](census.md#canary)). `config check` and the start line of the census print the vantage that the 10166 carries when publication is turned on. The 10166 is published when publishing starts and at once when its tags change. It does not expire and is not a liveness signal.

Release: v0.5.

<a id="monitor-identity"></a>
## Kind 0 and kind 10002

- **Kind 10002:** the relays of `[census.publish] relays`, marked `write`, but one whose URL has `secret_path`: such a URL is never published; from v0.9, with `"relay"` in `[serve] surfaces` and `[serve] url` set ([config.md#serve](config.md#serve)), also the installation's own relay URL. It tells readers where to find the 30166 events, also when they are only served. With no relay to name there is no kind 10002.
- **Kind 0:** always while publication is on. Content: `name` and `nip05` only when `[identity]` sets them ([census.md#identity](census.md#identity)); an `about` that says what the key is (a NIP-66 monitor run with BigBrotr, its version, the operators page, and the `[identity] contact` when set); `website`, the method page. No name is invented on the user's behalf (P12): without `[identity] name` the profile has no `name`, and `config check` says so. Why always: NIP-66 says that monitors SHOULD publish a kind 0, readers list monitors by it, and a key that publishes facts about relays with no profile gives a reader nothing to weigh.
- **The method page:** `https://bigbrotr.com/nip66`, a page of the documentation site, not versioned, one constant in the binary. It says what BigBrotr's events mean beyond the text of NIP-66: rule G1, the 24 h medians and their clock, the expiry at 3 × `frequency`, the `c` tag, the `g` and CDN rules, and what a refusal hides. The kind 0 names it in `website`, and every 10166 in its `method` tag ([announcement](#announcement)).
- **Probe key kind 0:** when the write probe is on, a kind 0 for the probe key says only "BigBrotr write probe", with the operators page as `website`, and never names the identity key; it goes only to `[census.publish] relays` while publication is on ([census.md#write-probe](census.md#write-probe)).

Release: v0.5.

<a id="readers"></a>
## How readers behave

- **Old reader** (knows only today's NIP-66): unchanged. It reads `d`, `n`, `rtt-*` (medians over 24 h, measured from the place of the 10166 `g`), `N`, `R`, `g` (the first `g` is the location; absent for a relay behind a CDN), `t`, `l`, and the NIP-11 content. It ignores `c` and any extended tag. The root slash in `d` is the form most monitors already write.
- **The three main readers** (code read on 2026-12-13: nostr.watch at commit `66bb28e`, applesauce-common 7.1.2 with applesauce-extra 7.5.0, Amethyst 1.22.2 with quartz 2.35.1; measured):
  - `rtt-read`: all three read a number of ms. nostr.watch and Amethyst, as monitors, stop the read clock at `EOSE`; BigBrotr stops it at the first `EVENT` or `EOSE`. With `limit:1` the two differ by at most 1 ms on 23 relays (measured), so the values compare.
  - `timeout`: nostr.watch and Amethyst read the check first, as BigBrotr writes it. The `rstate` service of nostr.watch (`apps/rstate/src/services/normalization.ts`) and Amethyst (`TimeoutTag.kt`) read only this order: they drop a tag with the ms first. The nostr.watch kit (`packages/napplets/kit/nip66.ts`) reads both orders: the element of digits is the ms. applesauce reads only the ms first: BigBrotr's tag gives it no number, and nothing in applesauce uses the value.
  - Liveness: applesauce takes a fresh 30166 with an `rtt-read` as "the relay answers reads", and one without as "unknown". Rule G1 and the layer 1 table give both `rtt-*` tags this meaning. Amethyst has two readers. The relay store of quartz counts a relay as dead when no report of the last 24 h, from any monitor, has an `rtt-open`; one report with it from another monitor is enough for "live", and in 1.22.2 only the command line tool `amy` reads this store, to skip relays in a crawl. The relay finder of the app (branch `main`, 2026-12-23) takes a missing `rtt-open` as "unknown". So an event with no `rtt-open` (G1) can read as "dead" in `amy`. For a relay that refuses the new connections of this installation that is not false. It is false where only the last `open` is older than 28,800 s: on a host with 43 or more `active` relays, for a part of each interval. This is accepted: a value tag without its `c … ok` would say more than was measured (G4).
  - Freshness: applesauce keeps a report for 3 × `frequency`, and for at most 1 h unless the application sets more. The nostr.watch page shows a relay as online while its newest report is younger than the median `frequency` of the monitors the user enabled, times 1 to 2. A monitor that states 14,400 s is fresh there for a part of each cycle only. Of 46 monitor announcements, 17 state 14,400 s or more and 28 state 3,600 s or less (measured); so the cadence is 3,600 s ([cadence](#cadence)).
- **New reader, monitor liveness:** a monitor is alive when its newest 30166, for any relay, is younger than 2 × the `frequency` of its 10166. Why the margin: a monitor that publishes its relays in one batch, or whose delivery retries (1, 5 and 30 min, [own events](#own-events)) delay a batch, would otherwise read as dead for minutes in each cycle. The data that proves it already exists; nothing new is published for it.
- **New reader, relay liveness:** for a monitor that is alive, a 30166 that has not expired (its `created_at` is less than 3 × the `frequency` of the monitor's 10166 ago, [expiration](#expiration)) means the relay was up at `created_at`; an expired 30166 means this monitor has not reached the relay since then; a missing one is no claim. For a monitor that is not alive, no claim about any relay: a dead monitor never turns every relay into "down".
- **New reader, detail:** read the `c` tags first, then the value tags of the checks with `ok`. An event of BigBrotr with no `c open` says that the relay answered at `created_at` and that no recent `open` can be shown (G1); it never says "down".
- **Reader of the extended tags:** the four rules of [extended tags](#extended).
- **Filters that work on relays:** `#n`, `#N`, `#R`, `#g` (prefix ladder), `#l` with `#L` (language; with the extension also country and ASN), `#c` (events that report a check), `#s`.

What can break: content that is not NIP-11 (already a bug).

Release: v0.5.

<a id="examples"></a>
## Examples

**1. A healthy clearnet relay, all checks, write probe on, default publication** (38 tags):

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
    ["s", "git+https://github.com/hoytech/strfry.git"],
    ["R", "!auth"], ["R", "!payment"], ["R", "!writes"], ["R", "!pow"],
    ["t", "bitcoin"], ["L", "ISO-639-1"], ["l", "en", "ISO-639-1"],
    ["g", "u0yj"], ["g", "u0y"], ["g", "u0"], ["g", "u"],

    ["c", "open", "ok"], ["c", "read", "ok"],
    ["c", "write", "ok", "1796821400"], ["c", "stored", "ok", "1796821401"],
    ["c", "retained", "ok", "1796821399"],
    ["c", "nip11", "ok", "1796824803"], ["c", "http", "ok", "1796817641"],
    ["c", "ssl", "ok", "1796817641"], ["c", "dns", "ok", "1796817641"],
    ["c", "net", "ok", "1796817641"], ["c", "geo", "ok", "1796817641"]
  ]
}
```

An old reader sees today's fields. A new reader also knows that every check ran and passed, when each one ran, that the probe event was accepted and stored, and that the one of the day before was still there. With the `frequency` of the 10166, 3,600 s, the event expires 3 h after the `open`.

**2. The same relay with `extended = true`** (52 tags): example 1, plus these tags after the `c` tags:

```json
    ["ssl-expires", "1801180799"], ["ssl-issuer", "Let's Encrypt"], ["ssl-protocol", "TLSv1.3"],
    ["ssl-fingerprint", "970c1d531fbabe5b148fdf0a55ad2736b8e6847dd92f4e64ab0475ee0ffc7771"],
    ["dns-a", "203.0.113.45"], ["net-ip", "203.0.113.45"], ["net-prefix", "203.0.113.0/24"],
    ["net-asn-org", "Hetzner Online GmbH"], ["L", "IANA-asn"], ["l", "24940", "IANA-asn"],
    ["L", "ISO-3166-1"], ["l", "DE", "ISO-3166-1"],
    ["http-server", "nginx/1.26.2"], ["write-age", "86390"]
```

**3. Reachable; reads need AUTH; writes only after AUTH; certificate expired; NIP-11 returns 404:**

```json
{
  "kind": 30166,
  "created_at": 1796825400,
  "content": "",
  "tags": [
    ["d", "wss://private.example.org/"], ["n", "clearnet"],
    ["rtt-open", "412"], ["rtt-write", "455"],
    ["R", "auth"], ["R", "!payment"], ["R", "!pow"],

    ["c", "open", "ok"], ["c", "read", "fail", "", "auth-required"],
    ["c", "write", "ok", "1796824990", "after-auth"], ["c", "stored", "ok", "1796824990"],
    ["c", "nip11", "fail", "1796824700", "http", "404"],
    ["c", "http", "ok", "1796818000"],
    ["c", "ssl", "fail", "1796818000", "expired"]
  ]
}
```

Today this relay looks like "no NIP-11, no read or write data". Here the reader knows why: the relay answered the `REQ` with `CLOSED auth-required:`, so it is up and reads need AUTH; NIP-11 answered 404; the certificate is expired; writes succeed for any key that authenticates. No `rtt-read`: its check failed. No `R writes`: an `after-auth` write is not a claim either way. It was taken without a payment and without work, so `!payment` and `!pow` are measured. No `dns`, `net`, `geo` outcome: those checks did not run on this installation (no `c` tag means not run or not reported).

**4. A Tor relay** (`dns`, `ssl`, `net`, `geo` are not applicable, so they have no `c` tag):

```json
{
  "kind": 30166,
  "created_at": 1796826000,
  "content": "{\"name\":\"onion relay\",\"software\":\"https://github.com/scsibug/nostr-rs-relay\",\"supported_nips\":[1,11,40]}",
  "tags": [
    ["d", "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion/"], ["n", "tor"],
    ["rtt-open", "2140"], ["rtt-read", "1310"],
    ["N", "1"], ["N", "11"], ["N", "40"], ["s", "https://github.com/scsibug/nostr-rs-relay"],
    ["c", "open", "ok"], ["c", "read", "ok"], ["c", "nip11", "ok", "1796825100"],
    ["c", "http", "ok", "1796822000"]
  ]
}
```

**5. The monitor announcement, with `extended = true`:**

```json
{
  "kind": 10166,
  "created_at": 1796821200,
  "content": "",
  "tags": [
    ["frequency", "3600"],
    ["c", "open"], ["c", "read"], ["c", "write"], ["c", "stored"], ["c", "retained"],
    ["c", "nip11"], ["c", "http"], ["c", "ssl"], ["c", "dns"], ["c", "net"], ["c", "geo"],
    ["timeout", "open", "10000"], ["timeout", "read", "10000"], ["timeout", "write", "10000"],
    ["timeout", "stored", "10000"], ["timeout", "retained", "10000"],
    ["timeout", "nip11", "10000"], ["timeout", "ssl", "10000"], ["timeout", "dns", "5000"],
    ["extension", "bigbrotr-1", "https://bigbrotr.com/nip66/bigbrotr-1"],
    ["source", "geo", "DBIP-Country-Lite 2026-12-01"],
    ["source", "net", "DBIP-ASN-Lite 2026-12-01"],
    ["method", "https://bigbrotr.com/nip66"],
    ["g", "u0"]
  ]
}
```

With `extended = false` the `extension` and `source` tags are absent; with `vantage = ""` the `g` tag is absent.

Release: v0.5.

<a id="upstream"></a>
## Upstream proposal

One small pull request to `nostr-protocol/nips`, opened by the owner after v0.5 is built. A talk with the NIP-66 author before it is welcome; it is not a condition of any stage, and BigBrotr's own format does not wait for it ([extended tags](#extended)). Why small: upstream removed output definitions deliberately to stop long debates (#2171), and a large PR has had no review in 10 months (#2241).

The PR proposes three things, each with BigBrotr as an implementation:

1. **`timeout` order.** The text follows its own example and the majority: `["timeout", <check>, <ms>]` (44 of 60 live monitors write the check first, measured); readers accept both orders. One reader already does: the nostr.watch kit (`packages/napplets/kit/nip66.ts`) takes the element of digits as the ms. The `rstate` service of nostr.watch and Amethyst read only the check first, and applesauce only the ms first ([readers](#readers)).
2. **When a 30166 expires.** A reader ignores a 30166 older than 3 × the `frequency` of its monitor's 10166 ([expiration](#expiration)). No tag: the two feed relays drop an event that carries a NIP-40 `expiration` (measured), and applesauce already counts a report's life as 3 × `frequency`.
3. **The `c` outcome tag** in 30166: the form of [layer 2](#layer-2), the check names of the 10166 `c` values, and reasons from the NIP-01 prefixes and the connection reasons.

Not proposed: G1 and the `p` tag (upstream removed both in #1986), the `d` root slash, the `g` precision rule and the CDN rule, the 24 h median and the clock of `rtt-open`, `R pow <bits>`, the 28,800 s age, `source`, the `s` and `method` tags, the extended tags and the `extension` tag, the size rule. They stay BigBrotr behaviour, documented on this page.

Owner steps: the owner opens the small PR and closes #2241 when the small PR is ready.

Release: after v0.5 is built (BigBrotr is the implementation the PR points to).

<a id="adoption"></a>
## Adoption order

1. **Store** every measurement: `open` and `read` from v0.3, every check from v0.5. Nothing published depends on it; every later form is built from it.
2. **Publish layers 1 and 2** with the identity key (v0.5, opt-in with `enabled = true`). Layer 2 is harmless to old readers and gives BigBrotr's events a meaning that today's events lack. The extended tags go out only with `extended = true`.
3. **Open the small PR** (owner step, after v0.5 is built) with BigBrotr as the implementation.
4. **Follow review.** If reviewers rename an element of the `c` tag or the `timeout` rule before merge, BigBrotr follows in the next release. From v1.0 a change to the extended format is the next name, and `bigbrotr-1` stays valid; before v1.0 the change edits `bigbrotr-1` ([README.md#no-trail](README.md#no-trail)).

Release: v0.5.

<a id="open"></a>
## Open points

- `rtt-read` under this installation's own load. The census `read` runs while collect may read history from the same host, and a relay that queues the requests of one address then answers this monitor more slowly than a client with no load. The `open` rows hold `host_sockets`. The 7-day run of v1.0 compares, per software family, the median `read` time of the rows with and without a history session of this installation on the host; when they differ, only the idle rows enter the published median.

Release: v0.5
