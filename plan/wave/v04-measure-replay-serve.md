Title: bigbrotr-replay serve --events serves a file of signed events as relays, and each push run pushes its image
Type: Feature
Milestone: v0.4
Lane: measure
Locks: ci

**Goal.** `bigbrotr-replay serve --events <file.jsonl> [--relays N] [--listen <addr:port>]` serves the events of a file as N relays, and each push run of `dev` pushes the image `ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha>`, so that a held-out script gives an installation events that it made and signed itself.

**Context.** `docs/spec/code.md#replay-serve`: relays at `ws://<listen>/r0` to `/r<N-1>`, each with every event of the file, for paged `REQ`, NIP-77, `COUNT` and live, with the served log. `docs/spec/code.md#artefacts` (the image in the row of `candidate-test-dial`) and its Release line: the image from v0.4. `tests/acceptance/v0.4-roundtrip.sh` runs `docker run … "$rimg" serve --events /events/events.jsonl --listen 0.0.0.0:7777` on the Compose network of A and reads `ws://acc-replay:7777/r0`. `crates/replay/src/main.rs` has `loadtest`, `crash-drill` and `generate`; the replay server of the load test serves generated events. The candidate builds of a push run are the v0.3 issue of plan PR #1913 (`ci.yml`, the same `ci` lock); `tests/load/Dockerfile` is the collect image of the load test, not this one. A push run stays under 600 s (`tests/acceptance/v0.1-ci.sh`).

**Design.** A subcommand `serve` of `bigbrotr-replay` that loads the file once (one NIP-01 event per line, each checked: id and signature; a bad line exits 2 with its line number) and runs the existing relay server on it with no hostile mode. An image built from a new `crates/replay/Dockerfile` (the binary alone, a non-root user), pushed in a job of `ci.yml` beside `release-build` on push runs only. Out of scope: the candidate builds, a release of this image.

**Acceptance**
- [ ] `serve::events_file`: a file of 3 made events served as 2 relays: a paged `REQ`, a NIP-77 session and `COUNT` on `/r0` and `/r1` each give the 3 ids; a live subscription gets them; the served log lists each copy
- [ ] `serve::bad_line`: a file with a wrong signature on line 2 exits 2 and names line 2, and no relay starts
- [ ] The image of `crates/replay/Dockerfile`, run as `v0.4-roundtrip.sh` runs it, serves `/r0` to a `REQ` from another container of its network (in the PR); the push run of the merge pushes it as `ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha>` with the OCI label `org.opencontainers.image.revision`, and a train run pushes nothing
- [ ] That push run takes under 600 s, start to end (`tests/acceptance/v0.1-ci.sh`)
