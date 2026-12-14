Title: Replay serves a relay on every path below its path, and a default relay on every other path of a listener
Type: Task
Milestone: v0.5
Lane: measure

**Goal.** One replay listener can be a host that is catch-all only below a parent path, or a host with a real path beside a catch-all relay, as the tests of the document rule and of the parent path need.

**Context.** `docs/spec/code.md#replay-paths`. `Server::spawn_with_paths` and `Paths` in `crates/replay/src/lib.rs` (#1088): each relay of a shared listener has one exact path, and a path of no relay gets HTTP 404. The live hosts behind the two forms are in `docs/spec/census.md#alias-no-event`: 11 endpoints refuse `/bb-<16 hex>` at the root and answer on `/relay/<anything>`; haven serves `/inbox` as a relay of its own and sends `/inbox/<anything>` to its root relay. Users: `alias::document_rule_replay` and `alias::parent_path` (#alias-document-rule).

**Design.** An entry of `Paths` says how its path matches: the exact path, as today, or the path and every path below it. One relay of a listener can be its default: it takes every path of no other relay, `/` included. Match order: the exact path, then the longest path with a relay below it, then the default; with none of them, 404 as today. The NIP-11 GET, the upgrade, the hostile mode and the served log follow the relay that the path reaches, and the served log keeps the path of the request. `Handle::url` gives the own path of a relay, `/` for a default. `InvalidInput`: two defaults on one listener. Out of scope: the census code; TLS on replay; a relay with two paths.

**Acceptance**
- [ ] `hostile::paths_below`: a relay below `/relay` and no default: a raw client gets its events on `/relay`, `/relay/x` and `/relay/bb-<16 hex>`, and its NIP-11 document on each of them; `/x` and `/bb-<16 hex>` get 404, an upgrade too
- [ ] `hostile::paths_default`: a default relay and a relay at the exact path `/inbox`, each with its own NIP-11 document and its own events: `/`, `/x` and `/inbox/x` reach the default, `/inbox` the other; each GET gives the document of the relay it reaches, and each relay counts only its own upgrades
- [ ] `hostile::paths_refused` also refuses two defaults on one listener, and `served_log_names_the_path` holds for a path below a relay
