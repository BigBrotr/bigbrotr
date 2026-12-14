Title: A wss dial does its own TLS handshake with tokio-rustls, timed apart from the upgrade
Type: Task
Labels: critical
Milestone: v0.1
Lane: net
Locks: deps

**Goal.** `net::dial` does the TLS handshake of a `wss` dial itself, so that #1230 puts its message limit above TLS and `tls_ms` is measured.

**Context.** PR #1245 (#1230) waits for this issue. `tokio_tungstenite::client_async_tls_with_config` does TLS and the upgrade in one call; its TLS step is private, so no layer fits between TLS and tungstenite. All 20 relays of `config/tracer-relays.txt` are `wss`. The row: `DECISIONS.md`, "TLS of a relay socket". The set: `docs/spec/code.md#dependencies`. #1230 does not hold the lock `deps`. This issue also does the work of the closed #1125 (`tls_ms`, `docs/spec/census.md#check-result`). Replay has no TLS (`crates/replay/Cargo.toml`).

**Design.**
- `Cargo.toml`: `tokio-rustls = { version = "=0.26.6", default-features = false }` (the defaults turn on `aws-lc-rs`); `crates/net/Cargo.toml`: a normal dependency.
- `dial::upgrade`: for `wss`, `tokio_rustls::TlsConnector::from(tls_config())` `.connect` with the host as server name over the guarded `TcpStream`, then `tokio_tungstenite::client_async_with_config` on `MaybeTlsStream::Rustls`; for `ws`, on `MaybeTlsStream::Plain`. The `Socket` type and the `DialError` mapping stay. `Phases` gets the time at the end of the handshake.
- The TLS front of the tests, in `crates/net/tests/common/`: a loopback listener with `tokio_rustls::TlsAcceptor` that forwards each connection to a replay relay (`tokio::io::copy_bidirectional`).
- Test data `crates/net/tests/data/tls/`: a test CA with the name constraint `permitted;DNS:.test`, a leaf for the test names, a leaf for one name outside `.test` and a self-signed leaf, all DER, valid to 9999; its README has the `openssl` commands. A `test-dial` build adds this CA to the roots of `tls_config()`; a release build has only `webpki-roots`.

Out of scope: `Limit` above TLS (#1230); any other crate, feature or version.

**Acceptance**
- [ ] `dial::wss_through_the_tls_front`: a `wss` dial to replay behind the TLS front upgrades; a `REQ` gets the events of the replay archive and its `EOSE` (source of truth: the frame encoding of replay)
- [ ] `dial::tls_phase`: that dial has `tcp_ms`, `tls_ms` and `upgrade_ms` set and `ms` equal to their sum; a dial to a front with the self-signed leaf has `tls_ms`, no `upgrade_ms` and the reason `unknown issuer`
- [ ] `dial::test_ca_signs_only_test_names`: the leaf outside `.test`, served by the front and dialled by that name, is refused with a `tls` reason
- [ ] `git diff origin/dev -- Cargo.lock | grep -c '^+name = '` prints `0`; `git diff origin/dev --numstat -- Cargo.lock` prints `1 0 Cargo.lock`; `cargo tree --locked -e features,normal -i rustls -p bigbrotr-net` shows the features of `dev`
- [ ] `tools/gate fast` passes with `unused_dependencies` denied
