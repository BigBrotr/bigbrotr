Title: The monitor key always has a profile, names its method page, writes the software tag, and reports each relay every hour
Type: Feature
Milestone: v0.5
Lane: census
Depends on: #1189, #739, #1188

**Goal.** A reader of BigBrotr's NIP-66 events finds who and what the monitor is, how its numbers are made, the software of each relay, and reports that the main readers take as fresh.

**Context.** `docs/spec/nip66.md#monitor-identity` (kind 0 always, the method page), `#announcement` (the `method` tag), `#layer-1` (`s`), `#cadence` (3,600 s), `#enable` (the `config check` lines); `DECISIONS.md`, "What a NIP-66 reader gets by default". #1189 builds the events and #1188 the block of `config check`; their bodies follow the plan of 2026-12-22. Found by the review of the network side (P15 to P18).

**Design.** In `census::nip66::build`: the kind 0 is built whenever publication is on, with `name` and `nip05` only from `[identity]`, an `about` that names BigBrotr, its version, the operators page and the contact when set, and `website` = the method page constant; the 10166 carries `["method", <that URL>]`; the 30166 carries `["s", <NIP-11 software>]` after the `N` tags when `nip11` is ok, cut at 128 characters; the cadence constant is 3,600 s, and `frequency` says it. `config check` prints `kind 0   no name ([identity] name is not set): it says what the key is` and `30166    every hour per relay`. Hostile, race and restricted cases: a `software` value with control characters is published as the relay states it only when it is valid UTF-8 with no control character, else no `s` tag. Out of scope: the page itself (#758); the kind 10002 with the own URL (v0.9).

**Acceptance**
- [ ] `nip66::kind0_without_name`: with no `[identity]` the kind 0 has no `name`, an `about` with the operators page, and `website` the method page; with `name` and `nip05` set it has both
- [ ] `nip66::announcement_names_method`: the 10166 has one `method` tag with the constant, and `frequency` `3600`
- [ ] `nip66::software_tag`: a relay whose NIP-11 states `software` gets one `s` tag in layer 1 with `extended = false`; a failed `nip11` check gives none
- [ ] `nip66::cadence` (fake clock): an up relay gets one 30166 per 3,600 s, and a tag change goes out with the next one
- [ ] The golden text of the publication block of `config check` has the two lines above
