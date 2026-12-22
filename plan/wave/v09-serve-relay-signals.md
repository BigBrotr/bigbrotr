Title: The archive relay sends the signals that collect obeys, serves a NIP-11 document of today's text, and knows its own URL
Type: Feature
Labels: critical
Milestone: v0.9
Lane: serve, app, census, collect
Depends on: #864, #858, #856

**Goal.** A client program learns the limits of the relay from its answers, as BigBrotr's own collector does on other relays, and the relay checks NIP-42 against its own URL.

**Context.** `docs/spec/api.md#archive-relay` (the rules "The relay sends the signals that collect obeys", "What a wrong request gets", the NIP-11 rule and example, the `AUTH` row), `docs/spec/config.md#serve` (`url`), `docs/spec/census.md#sources`. Found by the network review (P6-P8, P14).

**Design.** `[serve] url` is a key of the configuration (a `ws` or `wss` URL through the URL rules; `config check` warns for a `relay` surface in `public` mode without it; a row of `docs/spec/config.md#reload` naming serve, census and collect, as a `Spec change:` line). serve: a `NEG-ERR` for size has the cap as its 4th element; each `CLOSED` with `rate-limited:` has its wait in milliseconds; the upgrade of a ninth connection of one address gets HTTP 429 with `Retry-After: 60`; the 21st subscription gets `CLOSED` with `blocked:`; a NIP-42 answer is checked for its `relay` tag (equal to `url` after the URL rules), its challenge and 10 minutes of `created_at`. The NIP-11 document has `software` as the project URL, `self` (the key that signs the NIP-66 own events), `pubkey` or `contact`, `max_subid_length` 64, and the three CORS headers. census and collect take `url` out of the registry and of collection, and the kind 10002 also names `url`. Hostile, race and restricted cases: with no `url`, NIP-42 answers get `invalid:` and a token still works; a `relay` tag that differs only by a trailing slash or the case of the host passes. Out of scope: NIP-67 and NIP-70 (#v09-serve-relay-hints-protected).

**Acceptance**
- [ ] `relay::signals_a_program_reads`: a `NEG-OPEN` over a low cap gets `NEG-ERR` with the cap as 4th element; a floor-set answer that finds both slots busy gets `CLOSED` `rate-limited:` with milliseconds; a ninth connection gets 429 with `Retry-After`
- [ ] `relay::auth_checks_own_url`: an AUTH event for another relay URL, with an old `created_at` or a wrong challenge gets `OK false` `invalid:`; a pubkey outside the tokens file `restricted:`; the right one opens the relay
- [ ] `relay::nip11_document`: the document has the fields above from the configuration, absent when not set, and the CORS headers; a JSON schema test holds its keys
- [ ] `config::serve_url`: `config check` refuses `url = "wss://127.0.0.1/relay"`, and warns for a public relay surface with no `url`; collect and census skip a registry row equal to `url`; the 10002 names `url`
