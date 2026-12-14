Title: config check prints the NIP-66 publication block: what goes out, where, with which key and at which rate
Type: Task
Milestone: v0.5
Lane: app
Depends on: #726, #735, #739

Replaces: #740

**Goal.** With `[census.publish]` in the file, `config check` prints the publication block of `docs/spec/nip66.md#enable` line for line, from the configuration and the stored census rows, so the operator sees what goes out before it goes out.

**Context.** `docs/spec/nip66.md#enable`: the lines `changed`, `effect`, `served` (from v0.9 only, with `"relay"` in `[serve] surfaces`), `key` (`identity_key` or `key_file`, with its npub), `relays` (count and the strictest `max_event_tags` of their stored NIP-11), `30166` (cadence and the events per day at the relays in the registry), `10166` (on change, the checks it lists), `extended`, `kind 0` (only with `[identity] name`), `g tag` (precision from `geo_database` and its accuracy radius; none for CDN addresses), `vantage`, and the `ok` line of the key file mode. The block has no NIP-40 line: no published event carries `expiration` (the `DECISIONS.md` row "NIP-66 feed relays and expiration"). Nothing is published without `enabled = true` (P12). `docs/spec/config.md#config-check` (the form of the output). The keys and their errors are #726; the cadence and the tags come from the builder (#735) and its rules (#739). The limits: `docs/spec/nip66.md#size`.

**Design.** `config::publish_plan(&Config, &StoredFacts) -> Vec<Line>` is pure: `StoredFacts` holds the registry count, the stored NIP-11 facts of the publish relays and the geo database edition, read by one function. The printer takes only the plan. The cadence numbers come from the same constants that the census uses, never a copy. Out of scope: publication itself (#751), the keys (#737), the `served` line before v0.9.

**Acceptance**
- [ ] `config::publish_block_golden`: the file of the example gives the block of `docs/spec/nip66.md#enable` byte for byte, with the npub of a test key and 1,800 relays in the registry
- [ ] `config::publish_off_says_no`: without `enabled = true` the block prints `effect   census publishes NIP-66: no` and no other publication line, also with a key file present
- [ ] `config::publish_strictest_limit`: publish relays with stored `max_event_tags` 2000 and 30 print `strictest max_event_tags 30`; a publish relay with no stored NIP-11 counts as having no limit; a publish relay whose limits are below the smallest event is named as left out of the 30166 delivery
