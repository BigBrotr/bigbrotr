# Decisions

One row per decision that is costly to reverse. To change a decision, replace its row in a PR under the lock `plan` and give the new date and source; git history keeps the old row. A study ends here with its numbers. The mechanism of each row is in `docs/spec/`.

Sources: `R-xx` is a row of the design review of 2026-12-10, `C-XXX-n` a choice of the design preview, "study" a measurement of the engine probe (`/work/scratch/infra-probe`) or of the corpus statistics audit, "lead" the planning lead of 2026-12-10. The Python corpus: `/work/archive/bigbrotr-python-2026`.

## Product and releases

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-05 | Rust, one binary `bigbrotr` with roles as subcommands (`collect`, `census`, `serve`, `maintain`), Docker Compose on one host; the product is not reduced: every goal has a row in `ROADMAP.md` | The Python predecessor reached 27 to 54 GB RSS, and the original Rust plan failed on mechanisms, not on the language. | C-SYS-1, [product.md](docs/spec/product.md) |
| 2026-12-10 | Only `0.x` releases, each a row of the train; no patch release, a fix goes into the next release; one exception after the first installable release: a serious security or data-loss defect; the owner names a 1.0 | Few releases, each with a meaning. | R-45 (owner), [product.md](docs/spec/product.md#releases) |
| 2026-12-10 | Train: v0.1 tracer, v0.2 engine (keys and formats freeze), v0.3 archive (first installable), v0.4 observatory, v0.5 stable, v0.6 analytics, v0.7 protocols, v0.8 graph; later rows each with a trigger | A thin path first, then the product complete for a user at v0.4, then hardening before more surfaces. | C-OUT-1, R-43, R-45, [product.md](docs/spec/product.md#releases) |
| 2026-12-10 | A release ships when its exit criteria pass, not on its date; each gets an estimated due date in `ROADMAP.md` when its wave starts, and a release late by more than a week gets a thinner scope or a new date in a plan PR | Dates plan the work; criteria decide the tag. | C-RMP-8 |
| 2026-12-10 | While a release runs its long runs, the lanes take `pull-ahead` issues of the next release | No lane waits for a soak. | C-RMP-9 |
| 2026-12-10 | Data collected by v0.1 and v0.2 is throwaway, and the binary says so at start; from v0.3 a short written promise to installers (upgrade path, no silent data loss) | Keys and formats freeze only at v0.2. | C-RMP-6, C-RMP-7, [data.md](docs/spec/data.md#freeze) |
| 2026-12-10 | Release titles are the number and one word (`v0.3.0 · archive`); the program prints only the number; release notes have four hand-written sections | — | C-RMP-11, C-RMP-12, [deploy.md](docs/spec/deploy.md) |
| 2026-12-10 | Load test sizes: `memory = "24GB"` at v0.2, the `small` preset (8 GB, 20 relays) at v0.3, each with its own pass values | Each preset that ships has passed its own test. | C-RMP-5, [config.md](docs/spec/config.md) |
| 2026-12-10 | Out of scope, never product work: running a public data service, dataset publishing, privacy or legal frameworks, removal policies, crawler identity policy, the owner's infrastructure | The owner rejected them; the product keeps the user-side feature next to each. | plan deliverables, out of scope, [product.md](docs/spec/product.md#out-of-scope) |
| 2026-12-10 | One repository holds code, specification, design and site; issues only on GitHub; a second repository needs other users, another release rhythm and no shared build input | Every output today shares the build and the release. | C-OUT-3, C-OUT-9, C-OUT-10, [product.md](docs/spec/product.md#project-choices) |
| 2026-12-10 | The web interface is in the binary (`serve`), read-only, with an operator view behind a token; no panel that writes | A panel that writes is a second product with its own login and state. | C-OUT-2, R-41, [web.md](docs/spec/web.md) |
| 2026-12-10 | One TOML file `bigbrotr.toml`; state that changes at run time goes through the CLI; no settings in the database | Infrastructure configuration must be versioned, reviewed and copied. | R-40, [config.md](docs/spec/config.md) |
| 2026-12-10 | Access modes `loopback`, `token` (v0.3) and `public` read-only (v0.4); in public mode `/status` and `/config` are not served and trusted proxies are declared | A user may publish their own instance; the project runs none. | C-OUT-4, R-54, [api.md](docs/spec/api.md) |
| 2026-12-10 | Install: Compose with two engines, one migration and four roles; second path the static musl binary with systemd and the user's engines; amd64 and arm64 from v0.3 | The common way to self-host software on ClickHouse and PostgreSQL. | R-42, [deploy.md](docs/spec/deploy.md) |
| 2026-12-10 | One site from this repository on Pages; the owner points `bigbrotr.com` at it when v0.3 ships | One public face, one style. | C-OUT-6, C-OUT-8, [product.md](docs/spec/product.md#project-choices) |
| 2026-12-10 | Smaller outputs: OpenAPI, the `observe` profile, SQL recipes, replay server and load test, brand files yes; Grafana, client libraries, crates.io, packages, Helm no, each with a trigger | Each output is cheap alone and costly together. | C-OUT-11, [product.md](docs/spec/product.md#smaller-outputs) |
| 2026-12-05 | Image `ghcr.io/bigbrotr/bigbrotr`, tags `dev-<sha>` and release versions, never `latest`; production pulls by digest | A moving tag hides what runs. | earlier plan, [code.md](docs/spec/code.md#ci) |
| 2026-12-10 | Repository text in Simple Technical English | Agents and readers parse short sentences with common words best. | C-PRD-17, [README.md](docs/spec/README.md#vocabulary) |

## Engines and record

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-10 | ClickHouse 26.8 is the store of record and the read engine; PostgreSQL 18 holds coordination only; no RocksDB, no DuckLake | Measured on the whole corpus after the alias merge: 447 B per event, 5.38 B per sighting, 9.69 relays per event; id p95 20.5 ms cold; 2 M sightings/s with fsync against a need of 300,000. | R-01, study B1, B2, [data.md](docs/spec/data.md#engines) |
| 2026-12-10 | Only `store`, `query` and `jobs` depend on an engine client; the others use `Writer::commit(Epoch)` and `Query`; a test reads `cargo metadata` and fails the gate on another edge | An engine change stays inside three crates, and only a machine check holds such a rule. | R-06, C-CODE-2, [code.md](docs/spec/code.md) |
| 2026-12-10 | One row per sighting is the record: first time on that relay and the method; no "last seen", no bitmaps, no list of relays per event | First times never change and cannot be rebuilt; bitmaps cost 8.3 GB of state for no speed gain. | R-05, R-17, [data.md](docs/spec/data.md) |
| 2026-12-10 | The insert day `ins` is in every row of `events` and `sightings`; statistics and exports are computed per insert day and add up; a month is never closed for correctness | Late data is normal with history sync, so a month seal cannot carry correctness. | R-03, R-04, R-08, [statistics.md](docs/spec/statistics.md#rules) |
| 2026-12-10 | Every public count goes through the exact `bb.*` views; `maintain` compacts each partition that received rows; no plain `count()` on record tables | 15 minutes after a replay 74% of duplicate sightings were still present. | R-09, study B2, [data.md](docs/spec/data.md#exact-counts) |
| 2026-12-10 | Statistics: one job per insert day; first set at v0.3 (kind_day, relay_day, kinds per relay and month, relay first and last, replication, exclusive, author_kind, by_time, by_author), second set at v0.4 | A table read takes 2 to 20 ms against 0.5 to 35 s from the record, and replays gave exact counts. | R-08, R-18, [statistics.md](docs/spec/statistics.md) |
| 2026-12-10 | Levels per kind `full`, `lean` (no content; tags and signature kept), `meta`, `skip`; provenance `all` or `off`, switchable, the period without it reads "not recorded" | A level is a cheap write-time filter, and the first relay alone means nothing. | R-10, R-11, R-12, R-15, [config.md](docs/spec/config.md#levels) |
| 2026-12-10 | Filters: relays, networks, `since`, level per kind, one global event size limit; no author filter (later row), no blocked authors | Spam is data for an observatory. | R-13, [config.md](docs/spec/config.md#collect) |
| 2026-12-10 | The file never deletes; `prune` deletes explicitly (months, provenance, kind, author, id) after a preview; `keep` exists, off by default, from v0.4 | A typing error in the file must never delete data. | R-14, [config.md](docs/spec/config.md#prune-keep) |
| 2026-12-10 | Every version of an event is kept and marked; views show the current one; encrypted direct messages default to `lean` | It is an archive. | R-16, [data.md](docs/spec/data.md#current-state) |
| 2026-12-10 | Backup: incremental engine backups to a target the user names, scheduled by `maintain`; `export` writes Parquet or JSONL on demand; no continuous export; exit tests restore on an empty host (v0.3) and export then import gives equal rows (v0.4) | A disk loss is the operator's risk, and a backup covers it with little code. | R-02 (owner), [deploy.md](docs/spec/deploy.md#backup) |
| 2026-12-10 | One host is the product; serve or the engines move to another host by two URLs (tested at v0.4); one `collect` per database | The dedupe map and the flow control live in one process. | R-07, [deploy.md](docs/spec/deploy.md#more-than-one-host) |
| 2026-12-10 | Reserved: read replica, ClickHouse object storage disk | Triggers in `ROADMAP.md` (an installation outgrows one host or disk). | R-07, [deploy.md](docs/spec/deploy.md#reserved) |
| 2026-12-10 | Reserved: an id store in front of `events` (never RocksDB beside the engines) | Trigger: event by id p95 above 200 ms cold on a production disk. | C-DATA-1, R-01, [data.md](docs/spec/data.md#engines) |
| 2026-12-09 | Reserved: half-month partitions or NVMe for open months | Trigger: the full-density study below 300,000 sightings/s, or above 300 parts. | study C, [data.md](docs/spec/data.md#partitions) |
| 2026-12-09 | Reserved: group fsync (ClickHouse 26.11 or later) | Trigger: ClickHouse 26.11 or later, and the chain p95 above 1 s (half the epoch). | study C, [flow.md](docs/spec/flow.md#epoch) |
| 2026-12-09 | Reserved: permessage-deflate; a second observer with its own tables; class-1 bodies on a slow volume | Triggers in `ROADMAP.md`. | earlier plan, [collect.md](docs/spec/collect.md#dial-guard) |
| 2026-12-09 | Every column of the record tables names its codec; `insert_deduplicate` is not set | The server default is LZ4, and the setting does nothing on a non-replicated table. | earlier plan, study B1, [data.md](docs/spec/data.md#codecs) |
| 2026-12-10 | The key, partition, types, codecs and `method` values of `events` and `sightings` freeze at v0.2 (lock `schema`) | Every later table, export and backup depends on them. | [data.md](docs/spec/data.md) |

## Collection and verification

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-05 | At-least-once write chain: insert, wait for the acknowledgement, then move the cursors in one PostgreSQL transaction; content keys make a retry harmless | A crawler can fetch a lost event again; the original receipt cost 133,170 lines. | C-SYS-12, [flow.md](docs/spec/flow.md) |
| 2026-12-10 | Every byte is checked: size, shape, the id computed again for every copy, a full signature check for a new event (v0.1: for every copy), an 8-byte signature fingerprint for known copies from v0.2 | Without it a relay could serve a copy with a broken signature and still get a sighting. | R-20, R-26, [collect.md](docs/spec/collect.md) |
| 2026-12-10 | The writer accepts only `Admitted`, which only the verify function builds; no verification cache from a library | A verification cache in a Nostr library passed forged events (RUSTSEC-2026-0224, -0232). | R-21, [code.md](docs/spec/code.md#admitted) |
| 2026-12-10 | A `neg` sighting means "announced"; each NIP-77 session fetches 20 random announced ids, and a relay that does not serve them closes as `violation` (from v0.2) | A relay can announce ids it does not hold. | R-22, [collect.md](docs/spec/collect.md#nip77) |
| 2026-12-10 | A ping every 60 s on each live socket; two missed answers close it | A dead socket must not look like coverage. | R-23, [collect.md](docs/spec/collect.md#live) |
| 2026-12-10 | More than 1% invalid ids or signatures in a session: close as `violation`, wait from 15 minutes; the state does not change | A bad relay must not cost the others. | R-24, [collect.md](docs/spec/collect.md#limits) |
| 2026-12-05 | Dedupe: one RAM map plus one batched fallback read; v0.2 exit at least 99% of copies resolved in RAM and repeated bodies at most 1% | At 9.69 relays per event (measured, after the alias merge), about 90% of copies are known ids. | earlier plan, [flow.md](docs/spec/flow.md) |
| 2026-12-05 | Flow control: byte permits on every hand-off and one governor that sets history credit from ClickHouse system tables | Live latency and the record stay safe while history offers more than the store takes. | earlier plan, [flow.md](docs/spec/flow.md) |
| 2026-12-05 | Own connection actor on `nostr` (tests only) and `negentropy`; no `nostr-sdk` relay pool | Its 0.45.7 pool drops messages under load. | earlier plan, [code.md](docs/spec/code.md) |
| 2026-12-05 | Presence and coverage from `sessions` and `transitions`; unknown is not zero | A table of absences cannot store a return. | earlier plan, R-17, [collect.md](docs/spec/collect.md#sessions) |
| 2026-12-05 | Load test units: 1 x live = 10 M events per day = 115.7 events/s; saturation passes at 3,858 events/s and 135,000 sightings/s; 3,000 connections at `memory = "24GB"` | 10 M per day is an upper planning rate; the development VM must keep gates running beside the test. | earlier plan, [flow.md](docs/spec/flow.md) |
| 2026-12-09 | Crash drill: 20 cycles at 10 x live, each ended by a loss of the page cache (LazyFS, or a hard reset of a scratch VM) | `kill -9` leaves the page cache, so it passes with or without fsync. | C-CODE-12, [code.md](docs/spec/code.md#crash-drill) |
| 2026-12-10 | Scale test before v0.3: 5,000 registered relays, 2,500 live sockets, a full-density month; engine tests repeated on the production disks before v0.3 | The first installable release must hold the owner's target on the real disks. | R-25, [flow.md](docs/spec/flow.md#load-test) |
| 2026-12-10 | Readers have their own threads, memory and CPU share; feeds use lookup tables | Reads never slow the writer. | R-27, [flow.md](docs/spec/flow.md#reader-limits) |
| 2026-12-10 | AUTH to relays off by default (`auth = "off"`); when on (`auth = "required"`), a dedicated key from `BIGBROTR_AUTH_KEY_FILE`; without it such relays read "auth required" | A key that signs for a relay is a choice of the user. | R-39, lead, [collect.md](docs/spec/collect.md#auth) |
| 2026-12-10 | Dial guard: a relay URL never reaches a private, loopback or reserved address; the address is checked at each connection and after a redirect; the rules are test vectors | A relay URL must never reach the engines. | R-51, [census.md](docs/spec/census.md#dial-guard) |

## Relays and census

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-05 | Relay identity is the canonical URL with scheme and path; query always removed; `ws://h` and `wss://h` are two relays | The corpus URLs and the old NIP-66 `d` tags stay valid. | C-CEN-5, C-CEN-6, R-30, [census.md](docs/spec/census.md) |
| 2026-12-10 | A new path on a known host is tested before it becomes a relay (random path, NIP-11, the same request to both); the corpus import merges alias sightings | Two addresses can be one relay. | R-30, R-31, [census.md](docs/spec/census.md#alias-test) |
| 2026-12-10 | Checks per level: DNS, TLS, address, location per host or address; open, read, write, NIP-11, HTTP per relay; one row per check with a status and a closed reason | Host facts repeat ten times when keyed by URL, and `ssl_valid` flipped on 17,153 of 18,206 relays. | R-32, R-33, [census.md](docs/spec/census.md#checks) |
| 2026-12-10 | Discovery from the record, the seed file and the operator; external directories off by default | — | R-34, [census.md](docs/spec/census.md#sources) |
| 2026-12-10 | Life cycle: a candidate becomes `active` after a successful probe; health `flaky` after 1 failed round, `down` after 3; state `dormant` after 7 days down, checked once a day for 30 days, then once a week, never deleted; a candidate expires after 5 attempts; only the user sets `blocked`. States `active`, `dormant`, `alias`, `blocked`; health `up`, `flaky`, `down`, `unknown` | A relay that dies and returns is common. | R-35, [census.md](docs/spec/census.md#life-cycle) |
| 2026-12-10 | Write probe: retained, accepted, stored, in that order each round; a replaceable event with an expiration, signed by a probe key per installation (never the publication key); off by default; at most one write per relay per hour | Three separate facts; the kind waits for a live test. | R-36, [census.md](docs/spec/census.md#write-probe) |
| 2026-12-10 | Extended NIP-66 at v0.4: today's tags unchanged, one outcome tag per check with an expiration, a monitor profile; every measurement stored from the start | Old readers keep working, and new data is there when the extension is accepted. | R-37, [nip66.md](docs/spec/nip66.md) |
| 2026-12-10 | NIP-66 `timeout` tag written `["timeout", <check>, <ms>]`; readers accept both orders (the integer element is the ms); the final order is an owner answer of R-37 | 44 of 60 live monitors write the check first (measured). | C-CEN-15, R-37, [nip66.md](docs/spec/nip66.md#announcement) |
| 2026-12-10 | Tor at v0.4; I2P and Lokinet a later row | Some relays live only on Tor; none on I2P or Lokinet today. | R-38, [census.md](docs/spec/census.md#networks) |

## Security

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-10 | A size limit on each input; each relay parser fuzzed every night | Every byte from outside is hostile. | R-50, [security.md](docs/spec/security.md#input-limits) |
| 2026-12-10 | Event content is escaped text in the web interface; no Nostr bytes in logs | — | R-52, [security.md](docs/spec/security.md#output) |
| 2026-12-10 | A budget per request (time, rows, memory); the SQL user is read-only | — | R-53, [security.md](docs/spec/security.md#hostile-reader) |
| 2026-12-10 | Releases: `SHA256SUMS` at v0.3, attestations and SBOM at v0.5; containers without root, read-only file system, no extra capabilities | — | R-55, [deploy.md](docs/spec/deploy.md#signed-releases) |
| 2026-12-10 | One threat model page lists who can attack what and the test for each | — | R-56, [security.md](docs/spec/security.md) |

## Code and process

| Date | Decision | Reason | Source |
|---|---|---|---|
| 2026-12-10 | Nine crates (core, net, store, query, serve, census, jobs, replay, bigbrotr); a crate joins the workspace with its release (query, serve, jobs at v0.3; census at v0.4) | A crate is a compilation unit, a review area and a lane. | C-CODE-1, C-CODE-7, [code.md](docs/spec/code.md#workspace) |
| 2026-12-09 | Exact dependency versions in one `[workspace.dependencies]` list; a new dependency gets a row here | The lockfile is the first collision point between branches. | C-CODE-18, [code.md](docs/spec/code.md#dependencies) |
| 2026-12-10 | `idna` for URL rule R4 (IDN to punycode, UTS #46); `webpki-roots` as the only trust roots, never the system store | The standard library has no IDNA; the static musl binary has no dependable system store, and compiled-in roots give the same result on every host. | wave 1 planning, [code.md](docs/spec/code.md#dependencies) |
| 2026-12-10 | `schemars` generates the JSON Schema of each `--json` document from its Rust type; a test compares it with the saved file | One source for the document and its schema; a hand-written schema drifts. | wave 1 planning, [cli.md](docs/spec/cli.md#json-contract) |
| 2026-12-10 | Toolchain pinned to Rust 1.100.1, edition 2024; MSRV equals it | One compiler to test. | C-CODE-8, [code.md](docs/spec/code.md#quality) |
| 2026-12-10 | Tests on real engines (`compose.yaml`), one database per test; no mocks | A mock hides the engine behaviour the record depends on. | C-CODE-9, [code.md](docs/spec/code.md#tests) |
| 2026-12-10 | Profile: scale medium, budget high, stakes high; models opus/medium for most issues, opus/high for critical issues, review, planning and coordination, fable/high for escalation; never xhigh by default | The owner's model policy. | C-PLN-2 (owner) |
| 2026-12-10 | One PR is one complete mechanism inside one lane, with no line limit | Fewer, whole PRs; the review covers every PR instead. | C-PLN-1, lead |
| 2026-12-10 | A fresh reviewer reads every PR and each fix of a must-fix; fix rounds go on until the PR is good; from round 4 the escalation model fixes the defect; the train never blocks a PR for its round count | A stubborn defect needs a stronger fix, not a new plan. | lead |
| 2026-12-10 | A milestone close is a consolidation: dogfood with the escalation model, simplify, tests with mutants, CI | — | lead |
| 2026-12-10 | Optional `tools/project.json` keys: `models` (eight roles), `review` (`every` or `risk`) and `close`; the tools read them | The playbook tools had no place for these rules. | lead |
| 2026-12-10 | Word cap of `ROADMAP.md` 1,700 instead of 1,500 (`tools/profile`) | Eight releases with their exit criteria, lanes, studies, reserved mechanisms and owner steps do not fit in 1,500 words. | lead |
| 2026-12-09 | `host_slots` 3 | 8 GB of `tools/longrun` + 3 x 16 GB of gates = 56 GB, under 90% of the 70 GB VM. | earlier plan |
| 2026-12-09 | Cores 0 to 15 for gates and builds, 16 to 27 for measurements and `tools/longrun` | A measurement beside a build gives noisy numbers. | earlier plan |
| 2026-12-10 | One `compose.yaml` (project `bigbrotr-dev`, ports on 127.0.0.1) serves development, tests and the gate | One engine pair, one version check. | lead, [code.md](docs/spec/code.md#tests) |
| 2026-12-09 | Checks over 10 minutes are `tools/longrun` jobs (`density`, `mutants`, `crash`, `loadtest`), due only when their command is in `origin/dev`; fuzz runs nightly in hosted CI | No agent waits on a long run. | earlier plan, [code.md](docs/spec/code.md#ci) |
| 2026-12-09 | Hosted CI: Linux amd64 until v0.3; `tools/gate full --no-status` on a clean runner, the only release build, `cargo audit`, nightly fuzz | No check repeats one that ran on the same code. | C-CODE-13, C-CODE-14, [code.md](docs/spec/code.md#ci) |
