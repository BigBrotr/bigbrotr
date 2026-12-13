Title: The replay server plays a relay that lists NIP-42 and sends no challenge to a reader
Type: Task
Milestone: v0.5
Lane: measure
Depends on: #730

**Goal.** `replay::Hostile::NoReadChallenge` is a relay whose NIP-11 document lists 42 and that sends no `AUTH` challenge on a connection that only reads, in the three forms that the second relay of `probe::read_back_authenticated` needs.

**Context.** `docs/spec/code.md#replay`, row `NoReadChallenge`. The user is #probe-read-back-no-challenge: the row of `probe::read_back_authenticated` in `docs/spec/census.md#exit-tests`. No mode of #585 or #730 does it: `AuthorOnly` always sends a challenge, `EmptyAnswer` serves known ids by `ids`, `WriteAuth` refuses every `EVENT`. #730 gives the NIP-11 document, the stored `EVENT` writes and the NIP-42 check with `core::verify`. Measured (`DECISIONS.md`, the study of #953): 22 of the 33 live relays that list NIP-42 and took the write without AUTH sent no challenge to the reader.

**Design.** `NoReadChallenge { write: Open | AfterAuth, serve: bool }`. The NIP-11 document has 42 in `supported_nips`. A connection that sends no `EVENT` gets no `AUTH` frame, at connect or later. `write: Open`: an `EVENT` gets `OK` `true` and no challenge. `write: AfterAuth`: an `EVENT` on a connection with no valid AUTH gets one challenge, then `OK` `false` `auth-required:`; after a valid kind 22242 event the same `EVENT` gets `OK` `true`. `serve: true`: a stored event is served to every reader, by `ids` and by its address (`kinds`, `authors`, `#d`). `serve: false`: a filter that matches a stored write gets an `EOSE` with no event. The probe test uses (`Open`, `true`), (`Open`, `false`) and (`AfterAuth`, `false`). Out of scope: the census test and the probe; a late challenge to a reader.

**Acceptance**
- [ ] `replay::no_read_challenge_reader`: in each of the three forms the NIP-11 document lists 42, and a raw client that sends two `REQ`s and reads to each `EOSE` gets no `AUTH` frame
- [ ] `replay::no_read_challenge_open`: an `EVENT` of kind 30078 gets `OK` `true` and no `AUTH` frame; a second, anonymous connection gets the event by `ids` and by its address with `serve: true`, and an `EOSE` with no event for both filters with `serve: false`
- [ ] `replay::no_read_challenge_after_auth`: the first `EVENT` gets one `AUTH` challenge and then `OK` `false` `auth-required:`; an AUTH event with another challenge gets `OK` `false` and the `EVENT` stays refused; after a valid AUTH by its author the same `EVENT` gets `OK` `true`; a second connection gets an `EOSE` with no event for both filters and no `AUTH` frame
- [ ] `cargo test -p bigbrotr-replay replay::no_read_challenge` passes with no sleep, and `crate_edges_point_down` passes: `bigbrotr-replay` depends on `bigbrotr-core` only
