Title: The release Compose network has IPv6 and MTU 1280, so collect reaches relays with only an IPv6 address and hosts behind a tunnel reach every relay
Type: Feature
Milestone: v0.3
Lane: deploy
Depends on: #564

Replaces: #2171

**Goal.** The `default` network of the release `compose.yaml` has IPv6 and MTU 1280, and the `.env` lines `BIGBROTR_IPV6` and `BIGBROTR_MTU` change them, as `docs/spec/deploy.md#network` says.

**Context.** Boxes 1 (MTU) and 2 (IPv6) of #2171, left open by PR #2195. The answer of the plan: `docs/spec/deploy.md#compose-yaml`, `#network`, `#troubleshooting`, `#compose` (Docker 27 or newer) and its `DECISIONS.md` row. The release head is `crates/bigbrotr/src/deploy/release.yaml` of #564. The staging stack keeps its own MTU line (`deploy/staging/compose.override.yaml`).

**Design.** The release head gets `enable_ipv6: ${BIGBROTR_IPV6:-true}` and `driver_opts: {com.docker.network.driver.mtu: "${BIGBROTR_MTU:-1280}"}` under `networks: default`, if #564 has not written them from the specification. The tests run a release stack of their own (own Compose project and network name, `docs/spec/code.md#own-engine`), after `init --yes` as #564 does. The image has no shell, so a test reads the network of `collect` through a helper container in its network namespace (`--network container:<id>`). A test listener on the host is the IPv6 peer: the gate reaches no relay. Hostile, race and restricted cases: a word that is no boolean, an MTU that is not a number, an MTU below the IPv6 minimum, a change of a value on a running stack (the test waits with `--wait`, never a sleep). The PR also has `Closes #2171`. Out of scope: the root `compose.yaml` (the development stack: a network change there restarts the shared engines of every gate), `init` (it writes neither line), the troubleshooting text (in the specification).

**Acceptance**
- [ ] `deploy::release_network_ipv6`: after `docker compose up -d --wait`, the network namespace of `collect` has an address of the IPv6 subnet of the network and an IPv6 default route, and opens a TCP connection through the IPv6 gateway of the network to a listener of the test on the host; with `BIGBROTR_IPV6=false` added to `.env` and `docker compose up -d --wait`, it has no IPv6 address
- [ ] `deploy::release_network_mtu`: with no `BIGBROTR_MTU` line, and with an empty `BIGBROTR_MTU=`, `/sys/class/net/eth0/mtu` of `collect` and of `clickhouse` is 1280; with `BIGBROTR_MTU=1500` added and `docker compose up -d --wait`, both are 1500
- [ ] `deploy::release_network_refusals`: `BIGBROTR_IPV6=0` makes `docker compose config` exit non-zero with `enable_ipv6` in its error; `BIGBROTR_MTU=abc` makes `docker compose up` exit non-zero with `failed to parse com.docker.network.driver.mtu`; `BIGBROTR_MTU=1200` with IPv6 on makes `docker compose up` exit non-zero with `Cannot read IPv6 setup`, and with `BIGBROTR_IPV6=false` added the stack starts with MTU 1200
