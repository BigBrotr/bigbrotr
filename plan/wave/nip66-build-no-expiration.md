Title: The census builds the 30166 with no `expiration` tag, and the 10166, kind 0 and kind 10002, and each passes the reader checks of nip66.md
Type: Task
Milestone: v0.5
Lane: census
Depends on: #733, #734

Replaces: #735

**Goal.** `census::nip66::build` turns stored census results into the NIP-66 events of nip66.md, and every 30166 and 10166 it builds passes the reader checks.

**Context.** `docs/spec/nip66.md#scope` (never probes; it reads stored rows), `#internal-model`, `#layers`, `#layer-1`, `#layer-2`, `#rules` (G1 to G6), `#expiration` (no tag; the `DECISIONS.md` row "NIP-66 feed relays and expiration"), `#extended`, `#size`, `#cadence`, `#announcement`, `#monitor-identity`, `#readers`, `#examples`, `#adoption`. A `secret_path` URL is never published (`docs/spec/census.md#url-rules`, R11).

**Design.** `build` is pure: stored rows, `[census.publish]`, `[identity]` and the limits of the strictest publish relay in; unsigned events out. It writes `d` (root `/`), `n`, `rtt-write`, `N` (`declared_nips`, at most 64), `t`, `L`/`l` `ISO-639-1`, the `g` ladder, `content` (NIP-11 at most 28,800 s old, 16 KiB), one `c` per check (the `ssl` reason is the `verify` value), no `expiration` tag (the life, 3 × `frequency`, is a constant that #751 reads); extended tags only with `extended = true`; the size drop order. Cadence: G1 relays only, every 14,400 s or on a tag change, at most 1/h. Also the 10166 (`frequency`, `timeout` check first, `c` of the checks that run, `extension` and `source` with `extended`), the 10002 (publish relays marked `write`), the kind 0 only with `[identity] name`, and the probe key kind 0. The format name `bigbrotr-1`, its page URL and the two label namespaces `IANA-asn` and `ISO-3166-1` are constants of one module (`docs/spec/nip66.md#extended`). Out of scope: `R`, the `rtt-open` and `rtt-read` medians, the CDN rule, the 10166 `g` (#739); outbox and delivery (#751).

**Acceptance**
- [ ] `nip66::examples_without_rules`: stored rows for examples 1 to 5 of `docs/spec/nip66.md#examples` give their tags exactly, less `R`, `rtt-open`, `rtt-read` and the 10166 `g`; no event has an `expiration` tag
- [ ] `nip66::stored_status_to_tags`: `skip`, `unknown` and `blocked-address` give no `c` tag; a refused, `limited` or `unknown` round gives no event; no value tag without its `c … ok` within 28,800 s
- [ ] `nip66::cadence` (fake clock): `flaky`, `down`, `dormant`, `alias`, `blocked` and `secret_path` relays get no event; an up relay gets one per 14,400 s; a tag change gives one at once, no second inside the hour
- [ ] `nip66::size_drop_order`: a publish relay with `max_event_tags` 30 gets the drops in order and every `c` tag; a relay below the smallest event is left out
- [ ] Part of `docs/EXIT.md#v0.5` row 6: every 30166 and 10166 built on replay relays in the gate passes the reader checks of nip66.md
