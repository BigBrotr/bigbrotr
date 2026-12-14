Title: A wss dial does its own TLS handshake with tokio-rustls, timed apart from the upgrade
Type: Task
Labels: critical, correctness
Milestone: v0.1
Lane: net
Locks: deps

**Goal.** `net::dial` does the TLS handshake of a `wss` dial itself, with the roots of its `Guard`, so #1230 can put its limit above TLS and `tls_ms` is measured.

**Context.** The `wss` half of the fix of the `correctness` issue #1230 (PR #1245 waits; all 20 tracer relays are `wss`); the label puts it first in lane `net`. Row: `DECISIONS.md`, "TLS of a relay socket". Roots: `docs/spec/census.md#dial-guard`, "How the vectors run". This issue also does the work of the closed #1125.

**Design.**
- `Cargo.toml`: `tokio-rustls = { version = "=0.26.6", default-features = false }` (no `aws-lc-rs`), in `net`.
- `Guard` holds the TLS client config: `Guard::default()` and `Guard::strict()` the one of today's `tls_config()`, in every build. One method gives other roots (for example `Guard::with_roots`); only test code calls it. No config key, no feature.
- `dial::upgrade`: for `wss`, `TlsConnector::connect` with the config of the guard and the host as server name, then `client_async_with_config` on `MaybeTlsStream::Rustls`; for `ws`, on `MaybeTlsStream::Plain`. `Phases` gets the end of the handshake.
- The TLS front, in `crates/net/tests/common/`: a loopback `TlsAcceptor` that forwards to a replay relay; the fixed resolver maps `relay.test` to it.
- `crates/net/tests/data/tls/`: `ca.der`, a leaf for `relay.test` and its key, valid to 9999. The README has the `openssl` commands: the CA with `-addext basicConstraints=critical,CA:TRUE`, the leaf with `basicConstraints=critical,CA:FALSE` (webpki refuses a CA as a leaf), `-not_after 99991231235959Z` (OpenSSL 3.4 or later). The CA key signs the leaf, then `rm`: never committed.

Out of scope: `Limit` above TLS (#1230); any other crate or feature; a trust anchor in any build.

**Acceptance**
- [ ] `dial::wss_through_the_tls_front`: a `wss` dial to `relay.test` with a guard whose roots are `ca.der` upgrades through the front; a `REQ` gets the replay events and `EOSE` (source of truth: the frame encoding of replay)
- [ ] `dial::tls_phase`: that dial has `tcp_ms`, `tls_ms` and `upgrade_ms` set and `ms` equal to their sum; the dial of the next box has `tls_ms`, no `upgrade_ms`
- [ ] `dial::default_roots_refuse_the_test_ca`: `Guard::default()` of a `test-dial` build, dialling the front, is refused with `tls: unknown issuer` (second source: no anchor of `webpki_roots::TLS_SERVER_ROOTS` has the subject of `ca.der`)
- [ ] `grep -rln 'data/tls' crates/*/src` prints nothing
- [ ] `git diff origin/dev --numstat -- Cargo.lock` prints `1 0 Cargo.lock`; `cargo tree --locked -e features,normal -i rustls -p bigbrotr-net` shows the features of `dev`
- [ ] `tools/gate fast` passes with `unused_dependencies` denied
