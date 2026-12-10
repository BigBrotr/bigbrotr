<a id="deploy"></a>
# Install and operate

BigBrotr is one program, `bigbrotr`, that runs in four roles plus a migration step, next to two engines: ClickHouse 26.8 (store of record and read engine) and PostgreSQL 18 (coordination only). There are two ways to install it, and they give the same system: Docker Compose on one host (first), and the static binary with systemd and the user's own engines (second). This file covers both, the sizing with measured numbers, backup and restore, upgrades, more than one host, hardening and signed releases, monitoring, and the staging instance.

Commands: [cli.md](cli.md). Keys: [config.md](config.md). Threat model and its tests: [security.md](security.md).

<a id="services"></a>
## What runs

Each role is a separate process of the same binary, with its own memory limit. Only collect writes the record. census writes only its own tables; serve reads with a read-only user; maintain runs the periodic jobs. If a role dies the others continue, and Compose or systemd restarts it. The roles talk only through the engines.

| Service | Command | ClickHouse user | Ports (internal network only, unless said) | Compose profile | From |
|---|---|---|---|---|---|
| `clickhouse` | `clickhouse/clickhouse-server:26.8` | — | 8123, 9000 | always | v0.1 |
| `postgres` | `postgres:18` | — | 5432 | always | v0.1 |
| `migrate` | `bigbrotr migrate` | `admin` | — | always; runs once, then exits | v0.1 |
| `collect` | `bigbrotr collect` | `collect`: the only user that writes the record | metrics 9464 | always | v0.1 |
| `census` | `bigbrotr census` | `census`: writes only checks and documents | metrics 9465 | `census` | v0.4 |
| `serve` | `bigbrotr serve` | `reader` (profile `bb_reader`) | HTTP 7070, published on `127.0.0.1:7070`; metrics 9466 | `serve` | v0.3 |
| `maintain` | `bigbrotr maintain` | `admin` (OPTIMIZE, BACKUP) | metrics 9467 | always | v0.3 |
| `cli` | `bigbrotr …` | `reader` for reads, `admin` for backup, restore, prune | — | `cli`, only with `docker compose run` | v0.3 |
| `tor` | Tor SOCKS proxy | — | SOCKS 9050 | `tor` | v0.4 |
| `prometheus`, `alertmanager` | the observe profile | — | 9090, 9093 | `observe` | v0.3 |

`init` writes `COMPOSE_PROFILES` into `.env` from the preset: every preset turns on `serve`, and from v0.4 `census`; `large` and `--tor` add `tor` (v0.4). Each overlay network has its own profile, named after its value in `[collect] networks`: `tor` at v0.4; `i2p` and `loki` when their later row comes. `config env` reads `networks` and writes the matching profiles into `COMPOSE_PROFILES`, so the user never types them, and only the networks in use start. `config check` reports a network in `networks` whose profile is off. A role can run alone: census without collect measures the relays named by `[collect] relays`, and serve without collect serves a restored or imported archive.

Release: v0.1 (engines, migrate, collect), v0.3 (first installable)

Decides: C-DEP-2, C-SYS-3, C-SYS-7, C-SYS-17, R-42

<a id="compose"></a>
## Install with Compose

Requirements: Linux with Docker Engine 24 or newer and the Compose v2 plugin. macOS (Docker Desktop or Colima) and Windows (WSL2) work to try, not for 24-hour use. A laptop runs the same Compose stack as a server, with real ClickHouse and PostgreSQL: there is no embedded or lighter engine mode, so there is one code path and one test path. An idle ClickHouse uses a few hundred MB (estimate). An empty folder, one file downloaded, one command to generate the rest, one to start.

```
$ mkdir bigbrotr && cd bigbrotr
$ curl -fsSLO https://github.com/BigBrotr/bigbrotr/releases/download/v0.4.0/compose.yaml
$ docker run --rm -it -v "$PWD:/work" -w /work ghcr.io/bigbrotr/bigbrotr:0.4.0 init --preset small --yes
machine   4 cores · 16.0 GB RAM · 233 GB free on /home · Docker 27.4 found
✓ wrote bigbrotr.toml   preset small · 20 seed relays · memory = "8GB"
✓ wrote secrets/        5 passwords (ch_admin, ch_collect, ch_census, ch_reader, pg_bigbrotr) and the probe key, mode 600
✓ wrote deploy/         clickhouse: storage policies, memory overlay, admin user · observe: prometheus, alert rules
✓ wrote .env            image, memory limits, COMPOSE_PROFILES=census,serve
$ alias bigbrotr='docker compose run --rm cli'
$ bigbrotr config check
$ docker compose up -d
[+] Running 8/8
 ✔ Network bigbrotr_default      Created   0.1s
 ✔ Container bigbrotr-postgres-1    Healthy   4.2s
 ✔ Container bigbrotr-clickhouse-1  Healthy   6.8s
 ✔ Container bigbrotr-migrate-1     Exited    8.9s
 ✔ Container bigbrotr-collect-1     Started   9.2s
 ✔ Container bigbrotr-census-1      Started   9.2s
 ✔ Container bigbrotr-serve-1       Started   9.2s
 ✔ Container bigbrotr-maintain-1    Started   9.2s
$ bigbrotr status
```

The files in the folder:

| File | What it is |
|---|---|
| `compose.yaml` | from the release; never edited; upgrades replace it |
| `compose.override.yaml` | optional: volume paths, published ports, the NIP-66 key, the serve tokens; Compose merges it |
| `bigbrotr.toml` | what to collect and how many resources; read-only in every role |
| `.env` | written by `bigbrotr config env`: image digest, memory limits, `COMPOSE_PROFILES`, `BIGBROTR_BACKUP_URL`; no secrets; written again after each change of `[resources]`, `networks` or `[census]` |
| `secrets/` | one file per secret, mode 600, mounted as Docker secrets; each service gets only its own |
| `deploy/` | written by `init` and `config env`: ClickHouse config (storage policies, memory overlay, admin user), observe profile files |

Release: v0.3

Decides: C-DEP-1, C-DEP-4, C-SYS-4, R-42

<a id="compose-yaml"></a>
## compose.yaml

The one `compose.yaml` of the product, as attached to the release (v0.4 form; v0.3 is the same without `census` and `tor`).

```yaml
# compose.yaml · BigBrotr 0.4.0 · attached to the release; do not edit, override in compose.override.yaml.
# Image, memory limits and COMPOSE_PROFILES come from .env (bigbrotr config env). Secrets are files in ./secrets.
name: bigbrotr
x-bigbrotr-env: &bbenv
  BIGBROTR_CLICKHOUSE_URL: http://clickhouse:8123/bigbrotr
  BIGBROTR_POSTGRES_URL: postgres://bigbrotr@postgres:5432/bigbrotr
  BIGBROTR_BACKUP_URL: ${BIGBROTR_BACKUP_URL:-}
x-bigbrotr: &bb
  image: ${BIGBROTR_IMAGE:?run bigbrotr config env}       # pinned by digest
  volumes: ["./bigbrotr.toml:/etc/bigbrotr/bigbrotr.toml:ro"]
  environment: *bbenv
  user: "10001:10001"
  read_only: true
  tmpfs: ["/tmp:size=64m"]
  cap_drop: [ALL]
  security_opt: ["no-new-privileges:true"]
  stop_grace_period: 30s            # collect stops reading, acknowledges the last epoch, closes sessions
  restart: unless-stopped
  logging: {driver: local, options: {max-size: "50m", max-file: "5"}}
  depends_on:
    migrate: {condition: service_completed_successfully}
services:
  clickhouse:
    image: ${BB_CLICKHOUSE_IMAGE}   # clickhouse/clickhouse-server:26.8 pinned by digest
    mem_limit: ${BB_CLICKHOUSE_MEMORY}
    ulimits: {nofile: {soft: 262144, hard: 262144}}
    security_opt: ["no-new-privileges:true"]
    volumes:
      - clickhouse:/var/lib/clickhouse
      - ./deploy/clickhouse/config.d:/etc/clickhouse-server/config.d:ro
      - ./deploy/clickhouse/users.d:/etc/clickhouse-server/users.d:ro
    healthcheck: {test: ["CMD", "wget", "--spider", "-q", "http://127.0.0.1:8123/ping"], interval: 5s, retries: 30}   # needs no user
    restart: unless-stopped
  postgres:
    image: ${BB_POSTGRES_IMAGE}     # postgres:18 pinned by digest
    mem_limit: ${BB_POSTGRES_MEMORY}
    security_opt: ["no-new-privileges:true"]
    environment: {POSTGRES_USER: bigbrotr, POSTGRES_PASSWORD_FILE: /run/secrets/pg_bigbrotr}
    secrets: [pg_bigbrotr]
    volumes: ["postgres:/var/lib/postgresql"]
    healthcheck: {test: ["CMD", "pg_isready", "-U", "bigbrotr"], interval: 5s, retries: 30}
    restart: unless-stopped
  migrate:
    <<: *bb
    command: migrate
    secrets: [ch_admin, ch_collect, ch_census, ch_reader, pg_bigbrotr]   # sets the passwords of the users it creates
    restart: "no"
    depends_on: {clickhouse: {condition: service_healthy}, postgres: {condition: service_healthy}}
  collect:
    <<: *bb
    command: collect
    secrets: [ch_collect, pg_bigbrotr]
    mem_limit: ${BB_COLLECT_MEMORY}
    ulimits: {nofile: {soft: 65536, hard: 65536}}
    healthcheck: {test: ["CMD", "bigbrotr", "health", "collect"], interval: 15s}
  census:
    <<: *bb
    command: census
    profiles: [census]
    secrets: [ch_census, pg_bigbrotr, probe_key]
    environment: {<<: *bbenv, BIGBROTR_PROBE_KEY_FILE: /run/secrets/probe_key}
    mem_limit: ${BB_CENSUS_MEMORY}
    healthcheck: {test: ["CMD", "bigbrotr", "health", "census"], interval: 30s}
  serve:
    <<: *bb
    command: serve
    profiles: [serve]
    secrets: [ch_reader, pg_bigbrotr]
    environment: {<<: *bbenv, BIGBROTR_LISTEN: "0.0.0.0:7070"}   # inside the container network only
    mem_limit: ${BB_SERVE_MEMORY}
    ports: ["127.0.0.1:7070:7070"]                          # this computer only: the boundary of access = "loopback"
    healthcheck: {test: ["CMD", "bigbrotr", "health", "serve"], interval: 15s}
  maintain:
    <<: *bb
    command: maintain
    secrets: [ch_admin, pg_bigbrotr]
    mem_limit: ${BB_MAINTAIN_MEMORY}
    healthcheck: {test: ["CMD", "bigbrotr", "health", "maintain"], interval: 60s}
  cli:
    <<: *bb
    profiles: [cli]                 # only for: docker compose run --rm cli ...
    secrets: [ch_reader, ch_admin, pg_bigbrotr]
    restart: "no"
    depends_on: {}                  # works with the roles stopped, for restore
  tor:
    image: ${BB_TOR_IMAGE}
    profiles: [tor]
    mem_limit: 256m
    read_only: true
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    restart: unless-stopped
  prometheus:
    image: ${BB_PROMETHEUS_IMAGE}
    profiles: [observe]
    mem_limit: 512m                 # start value
    security_opt: ["no-new-privileges:true"]
    volumes: ["./deploy/observe:/etc/prometheus:ro"]
  alertmanager:
    image: ${BB_ALERTMANAGER_IMAGE}
    profiles: [observe]
    mem_limit: 128m                 # start value
    security_opt: ["no-new-privileges:true"]
    volumes: ["./deploy/observe/alertmanager.yml:/etc/alertmanager/alertmanager.yml:ro"]
secrets:
  ch_admin: {file: ./secrets/ch_admin}
  ch_collect: {file: ./secrets/ch_collect}
  ch_census: {file: ./secrets/ch_census}
  ch_reader: {file: ./secrets/ch_reader}
  pg_bigbrotr: {file: ./secrets/pg_bigbrotr}
  probe_key: {file: ./secrets/probe_key}
volumes: {clickhouse: {}, postgres: {}}
```

A YAML merge key (`<<`) is shallow: a key that a service writes replaces the key of the anchor. So each service writes its `secrets` list in full, and a service that adds a variable merges the shared variables with `<<: *bbenv` (checked with `docker compose config`). An override file is merged deeply by Compose: its `environment` adds variables and its `secrets` adds entries. The ClickHouse health check calls `/ping`, which needs no user, because `deploy/clickhouse/users.d` removes the passwordless `default` user. The image of every third-party service is pinned by digest in `.env`.

The `compose.yaml` at the root of the source repository is a different file: the development stack of the project (the two engines only, fixed development passwords in environment values, engine ports on `127.0.0.1`), used by the tests and the gate. It is never attached to a release.

Release: v0.3

Open: not yet run on a real stack: profiles turned on only by `COMPOSE_PROFILES` in `.env`; the override file adds the monitor key to census without removing its other secrets; the old `collect` stops before the new `migrate` runs during `docker compose up -d`; the `tor` container with a read-only root (it needs a writable data folder). A v0.3 CI job runs these cases, and the `tor` case from v0.4 (`docker compose run --rm cli` with the `cli` profile off already works: Compose turns on the profile of the service it runs).

Decides: C-DEP-2, R-42, R-55

<a id="secrets"></a>
## Secrets and the override file

Secrets are files, never environment values that `docker inspect` shows.

How a role finds a secret. The engine passwords and the backup credentials are files with fixed names in the folder `BIGBROTR_SECRETS_DIR` (default `/run/secrets`, where Compose mounts Docker secrets; `/etc/bigbrotr/secrets` with the static binary). A role reads `ch_<its ClickHouse user>` and `pg_bigbrotr`; `migrate` reads every `ch_*` file. The keys and the tokens file have their own variables (`BIGBROTR_PROBE_KEY_FILE`, `BIGBROTR_MONITOR_KEY_FILE`, `BIGBROTR_AUTH_KEY_FILE`, `BIGBROTR_TOKENS_FILE`), because they are optional and a role must know whether the user gave one. Every file follows the key file rules of [security.md#secrets](security.md#secrets).

| Secret file | Read by | Written by |
|---|---|---|
| `ch_admin`, `ch_collect`, `ch_census`, `ch_reader` | migrate (all), each role its own, cli (`reader`, `admin`) | `init` |
| `pg_bigbrotr` | every role | `init` |
| `probe_key` | census (`BIGBROTR_PROBE_KEY_FILE`) | `init`; `init --secrets` adds it to an older installation |
| `monitor_key` | census (`BIGBROTR_MONITOR_KEY_FILE`), only when publishing | the user; never in the backup |
| `auth_key` | collect (`BIGBROTR_AUTH_KEY_FILE`), only with `auth = "required"` | the user |
| `serve_tokens` | serve (`BIGBROTR_TOKENS_FILE`), with `access = "token"` or `"public"` | the user: one line per token, `name secret [rows-per-minute]` |
| `backup_credentials` | maintain, cli (S3 credentials for `BIGBROTR_BACKUP_URL`) | the user |

<a id="compose-override"></a>
### compose.override.yaml

Publishing NIP-66 adds the monitor key only to census:

```yaml
# compose.override.yaml · with [census.publish] enabled = true
services:
  census:
    environment: {BIGBROTR_MONITOR_KEY_FILE: /run/secrets/monitor_key}
    secrets: [ch_census, pg_bigbrotr, probe_key, monitor_key]
secrets:
  monitor_key: {file: ./secrets/monitor_key}    # nsec or hex, mode 600; never in the backup
```

Opening serve beyond this computer changes the port and the access mode in the same step:

```yaml
# compose.override.yaml · serve on the network, behind a reverse proxy that does TLS
# and in bigbrotr.toml: [serve] access = "token" (or "public"), trusted_proxies = ["172.18.0.0/16"]
services:
  serve:
    ports: !override ["0.0.0.0:7070:7070"]
    environment: {BIGBROTR_TOKENS_FILE: /run/secrets/serve_tokens}
    secrets: [ch_reader, pg_bigbrotr, serve_tokens]
secrets:
  serve_tokens: {file: ./secrets/serve_tokens}
```

The documentation ships a Caddy example for the reverse proxy. `config check` prints the needed block when a key needs a secret that is missing (exit 2).

Release: v0.3 (engine secrets, tokens), v0.4 (probe key, monitor key, AUTH key)

Decides: C-CEN-12, C-OUT-4, R-39, R-54

<a id="static-binary"></a>
## Static binary with external engines

For users who already run ClickHouse and PostgreSQL, want systemd, or do not want Docker. The binary is static (musl): one file, no system libraries. Same commands and configuration; only the engine addresses change, and systemd applies the memory limits.

```
$ V=0.4.0; B=https://github.com/BigBrotr/bigbrotr/releases/download/v$V
$ curl -fsSLO $B/bigbrotr-$V-x86_64-linux-musl.tar.gz -O $B/SHA256SUMS
$ sha256sum --ignore-missing -c SHA256SUMS
$ tar xzf bigbrotr-$V-x86_64-linux-musl.tar.gz && sudo install -m 755 bigbrotr /usr/local/bin/
$ sudo bigbrotr init --preset medium --engines external --dir /etc/bigbrotr --yes
✓ wrote /etc/bigbrotr/bigbrotr.toml   preset medium · memory = "16GB"
✓ wrote /etc/bigbrotr/secrets/        5 passwords and the probe key, mode 600, owner bigbrotr
✓ wrote /etc/bigbrotr/env             BIGBROTR_CLICKHOUSE_URL, BIGBROTR_POSTGRES_URL (edit the hosts), BIGBROTR_SECRETS_DIR
$ bigbrotr config grants > grants.sql            # run once as the engines' administrators
$ bigbrotr doctor --engines
clickhouse   127.0.0.1:8123 26.8.56.12 ✓ needs 26.8 LTS
users        admin ✓ · collect ✓ (insert) · census ✓ (checks, documents) · reader ✓ (profile bb_reader)
storage      policies record ✗ missing · derived ✗ missing
             fix: bigbrotr config clickhouse | sudo tee /etc/clickhouse-server/config.d/bigbrotr.xml
                  then restart clickhouse-server
open files   262,144 ✓
postgres     127.0.0.1:5432 18.1 ✓ · role bigbrotr owns database bigbrotr ✓
clock        offset 2 ms ✓ (chrony)
✗ 1 problem · exit 3
$ sudo bigbrotr config env --format systemd
✓ wrote /etc/systemd/system/bigbrotr@collect.service.d/limits.conf    MemoryMax=3699M
✓ wrote /etc/systemd/system/bigbrotr@maintain.service.d/limits.conf   MemoryMax=1024M
✓ wrote /etc/systemd/system/bigbrotr@census.service.d/limits.conf     MemoryMax=1024M
clickhouse-server and postgresql are yours: set their memory to 8,191 MiB and 396 MiB
$ sudo bigbrotr migrate
$ sudo systemctl enable --now bigbrotr@collect bigbrotr@census bigbrotr@serve bigbrotr@maintain
```

The grants (`bigbrotr config grants`), in short: databases `bigbrotr` and `bb` (documented views); users `admin` (all on both), `collect` (SELECT, INSERT on `bigbrotr.*`), `census` (SELECT on `bigbrotr.*`, INSERT on its tables), `reader` (SELECT on `bigbrotr.*` and `bb.*`, settings profile `bb_reader`); a PostgreSQL role `bigbrotr` that owns database `bigbrotr`. The `bb_reader` profile sets `readonly = 2` and makes every limit `CONST` or gives it a `MAX`, so a reader can run `SET` but cannot lift a limit. Its values are in [flow.md#reader-limits](flow.md#reader-limits).

One systemd template for every role:

```ini
# /etc/systemd/system/bigbrotr@.service · bigbrotr@collect, @census, @serve, @maintain
[Unit]
Description=BigBrotr %i
After=network-online.target clickhouse-server.service postgresql.service
Wants=network-online.target
[Service]
User=bigbrotr
EnvironmentFile=/etc/bigbrotr/env
ExecStartPre=/usr/local/bin/bigbrotr migrate --check     # exit 2 when the schema is not the one this binary knows
ExecStart=/usr/local/bin/bigbrotr %i --config /etc/bigbrotr/bigbrotr.toml
Restart=on-failure
RestartSec=5
TimeoutStopSec=30
LimitNOFILE=65536
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
CapabilityBoundingSet=
[Install]
WantedBy=multi-user.target
```

Memory limits live in the `limits.conf` drop-ins, because systemd does not expand variables in `MemoryMax`. With the binary, `migrate` is not a service: run it after each upgrade; `migrate --check` stops roles from starting on another schema.

<a id="engine-requirements"></a>
### Requirements of external engines

| Engine | Version | Needs | Checked by |
|---|---|---|---|
| ClickHouse | 26.8 LTS | storage policies `record` and `derived` (two folders, may share a disk); users `admin`, `collect`, `census`, `reader` and the `bb_reader` profile; `nofile` at least 262,144; a local disk, not a network disk | `doctor --engines` |
| PostgreSQL | 18 | one database and one owner role; a few megabytes; no tuning | `doctor --engines` |
| Clock | — | NTP or chrony: sighting times are in milliseconds; a warning above 100 ms of offset | `doctor` |

Release: v0.3

Decides: C-DEP-1, R-42

<a id="platforms"></a>
## Platforms

| System | Compose | Binary | Use |
|---|---|---|---|
| Linux x86_64 | yes, tested in CI | yes (musl) | server, mini PC, VPS |
| Linux aarch64 | yes, tested in CI | yes (musl) | Raspberry Pi 5 with SSD, arm VPS, Ampere server |
| macOS (Apple Silicon) | the arm64 image in Docker Desktop or Colima | no | try, develop |
| Windows | WSL2 with Docker | no | try |

Supported means built and tested in CI on each push, with an image and a binary attached to the release. The load tests run on amd64 only. The image is `ghcr.io/bigbrotr/bigbrotr:<version>`, one multi-architecture image for every role and the CLI.

Release: v0.3

Open: the musl build of secp256k1 on aarch64 and the ClickHouse 26.8 arm64 image on a Raspberry Pi 5 are checked when the arm64 CI job first runs.

Decides: C-DEP-3

<a id="sizing"></a>
## Sizing

Disk and memory follow from five choices: how many relays, how many new events a day, how many relays an event is seen on (r), the level of each kind, and provenance. The coefficients below are measured where a measurement exists.

| Coefficient (per stored event unless said) | Value | Source |
|---|---|---|
| `full` body | 447 B | measured, whole corpus, after compaction (`9-statistics.md` §1.1); corpus content is short (539 B raw mean), newer data is larger |
| `lean` body | about 169 B | estimate: the measured columns without content |
| `meta` body | about 42 B | estimate: the measured id, pubkey, time and kind columns |
| Sighting | 5.38 B per row measured (times in seconds, after the alias merge); about 6.6 B with millisecond live times | measured `9-statistics.md` §1.1; +1.25 B estimate (`5-infra-probe.md` M9) |
| r, relays per event | 9.69 on the whole corpus after the alias merge | measured, whole corpus (`9-statistics.md` §1.2); 23.08 before the merge |
| `id_index` | 16.3 B | measured, whole corpus |
| `tags` (full and lean only) | 37 B | measured, whole corpus |
| Statistics tables, v0.3 + v0.4 sets, with the locators `by_time` and `by_author` | about 63 B | estimate from measured sizes: 5.3 GB + 5.4 GB on 167.4 M events |
| Other record (sessions, transitions, relays, checks) | 15 B | estimate |
| Dedupe map entry | 64 B per event, 48 h | estimate ([collect.md#dedupe-map](collect.md#dedupe-map)) |
| Socket reserve | 0.94 MiB per connection | formula ([config.md#shares](config.md#shares)) |
| One copy on the wire (live JSON) | 2,500 B | estimate from samples (1,477 to 3,056 B) |

The three presets, calculated:

| Step | `small` | `medium` | `large` |
|---|---|---|---|
| Inputs | 20 relays · 400 k events/day · r 6 (estimate) | 300 relays · 3 M/day · r 9 (estimate) | all reachable relays · 10 M/day · r 9.69 (measured) |
| Levels (share of events) | full 45 %, lean 30 %, meta 15 %, skip 10 % | full 85 %, lean 10 % (4, 1059), skip 5 % | full 90 %, lean 5 % (4, 1059), skip 5 % |
| Bodies | 258 B | 397 B | 411 B |
| Sightings | 0.90 × 6 × 6.6 = 36 B | 0.95 × 9 × 6.6 = 56 B | 0.95 × 9.69 × 6.6 = 61 B |
| Indexes, statistics, other | 113 B | 125 B | 125 B |
| Per received event | 406 B | 578 B | 596 B |
| Per day · per month | 0.16 GB · 4.9 GB | 1.7 GB · 53 GB | 6.0 GB · 181 GB |
| 12 months · disk to provision (÷ 0.70) | 59 GB · 85 GB | 0.63 TB · 0.90 TB | 2.2 TB · 3.1 TB |
| Sockets | 100 × 960 KiB = 0.10 GB | 900 × 960 KiB = 0.88 GB | 6,000 × 960 KiB = 5.90 GB |
| Dedupe map (2 days × 64 B) | 0.05 GB | 0.38 GB | 1.28 GB |
| Collect need (+ 0.5 GB work) | 0.65 GB | 1.77 GB | 7.68 GB |
| Minimum memory = need ÷ 0.28 + 2.15 GB | 4.5 GB → `"8GB"` | 8.5 GB → `"16GB"` | 29.6 GB → `"32GB"` |
| Live traffic = events × r × 2,500 B | 0.07 MB/s · 0.18 TB/month | 0.78 MB/s · 2.0 TB/month | 2.8 MB/s · 7.4 TB/month |
| Steady CPU | under 1 core | 1 to 2 cores | load test target: collect ≤ 1 core, ClickHouse ≤ 2 at 10 M events/day |

All rows are estimates except the measured coefficients. "Disk to provision" divides by 0.70 to leave the 15% guard and room for compaction. The whole Python corpus (167.4 M events, 1.62 G merged sightings) takes 83.6 GB of record (447 + 52 B per event) plus 9 GB of `id_index` and `tags` and 10.7 GB of statistics (measured).

History costs bandwidth once. To fetch 1.4 G events from relays that hold each one about 35 times (estimate):

| Method | Bytes on the wire | At 5 MB/s | At 20 MB/s |
|---|---|---|---|
| Python method: windows split in half, 3.4 downloads per kept event | 416 TB | 963 days | 241 days |
| Paged REQ, full body from each relay | 122.5 TB | 284 days | 71 days |
| NIP-77: ids from each relay (66 B), each body once | 6.7 TB | 15.5 days | 3.9 days |

So NIP-77 is the main history method; paged REQ only where a relay lacks it ([collect.md](collect.md)). With `provenance = "off"` NIP-77 loses its per-relay sets.

On a small machine: `config env` writes a ClickHouse overlay scaled to `memory`. Below 16 GB it lowers the mark cache to 256 MiB, turns off the uncompressed cache, uses 4 merge threads and at most 20 concurrent queries; above 16 GB it keeps the ClickHouse defaults. These are start values until the small-machine load test (v0.3).

Release: v0.3 (calculator in the documentation; `config check` prints the same arithmetic)

Open: bytes per event of newer data (larger content), the cost of millisecond times, backup increment sizes, and the full-density month (10 G sightings, R-25) are measured before the v0.3 exit.

Decides: C-DEP-6, C-DEP-13, R-01, R-05

<a id="disk-thresholds"></a>
## Disk thresholds

One key, `disk_free_min`, sets four thresholds on the ClickHouse volume: the alert at × 2, the history guard at × 5/3, the collection guard at × 4/3, and the engine refusal at × 1. The program first stops what can be fetched later, then live reading, and only then does ClickHouse refuse writes. No acknowledged row is lost. What each guard stops, when it resumes, and the log of a full episode: [flow.md#disk](flow.md#disk).

With the default `"15%"`, on common disk sizes:

| Threshold | Free share | 250 GB disk | 2 TB disk | 8 TB disk |
|---|---|---|---|---|
| alert `DiskLow` | 30 % | 75 GB | 600 GB | 2.4 TB |
| history guard: history, audit, import, rebuilds, compaction stop | 25 % | 62.5 GB | 500 GB | 2.0 TB |
| collection guard: live stops reading its sockets | 20 % | 50 GB | 400 GB | 1.6 TB |
| ClickHouse refuses inserts: the last defence | 15 % | 37.5 GB | 300 GB | 1.2 TB |

Compaction of a partition needs free space about the size of that partition; a month at 10 M events a day is about 180 GB (estimate, from [Sizing](#sizing)). Compaction waits when the space is not there, and `status` says so. On a disk above 4 TB a size (`"400GB"`) keeps less space idle than a percentage.

Release: v0.2 (thresholds), v0.3 (warning in `status` and `doctor`)

Decides: C-DEP-14, C-FLO-14

<a id="move-clickhouse"></a>
### Move ClickHouse to another disk

The ClickHouse data is one volume. To move it:

1. `docker compose stop` (every role and both engines stop; the last acknowledged epoch is on disk).
2. Copy the volume to the new disk with its owner and modes (`cp -a` or `rsync -aHAX`).
3. Point the `clickhouse` volume to the new path in `compose.override.yaml` (with the static binary: the ClickHouse `path` setting).
4. `docker compose up -d`, then `bigbrotr doctor --engines`: the row counts per table equal the counts before the move.

The old copy is deleted by hand only after `doctor` passes. A move to a disk of another host is a restore from a backup ([Restore](#restore)).

Release: v0.3

<a id="reads"></a>
## Reads never slow the writer

serve, `bigbrotr sql` and the CLI reads run as the ClickHouse user `reader` with the settings profile `bb_reader`, so reads cannot take the writer's resources. The values (threads, memory, concurrency, CPU share), the measurements under write load, and the rule that feeds and active authors read tables are in [flow.md#reader-limits](flow.md#reader-limits); the budget per request is in [api.md](api.md). Installation adds two things: `bigbrotr config grants` creates the profile with every limit `CONST` or with a `MAX`, so a reader can run `SET` but cannot lift a limit, and `doctor --engines` checks that the profile is there.

Release: v0.3

Decides: R-27, R-53

<a id="backup"></a>
## Backup

An archive holds what no relay returns: first sighting times, provenance, events that relays deleted. Backup is part of the product. `bigbrotr backup` makes incremental backups of the engines to the place the user names in `BIGBROTR_BACKUP_URL`: a second disk (`file:///backups`, mounted as a ClickHouse backups disk) or object storage (`s3://bucket/prefix`, credentials in a secret file). When a place is set, maintain runs it on a schedule. Without a place, BigBrotr starts anyway; `status`, `doctor` and the alert `BackupLate` say so every day.

| What | How | When |
|---|---|---|
| ClickHouse record (events, sightings, sessions, transitions, relays, checks, documents) and statistics tables | native `BACKUP` of the partitions that changed, with the last backup as base | daily |
| `id_index`, `tags` | not copied; rebuilt from the record after a restore (10.4 s and 80.7 s on the whole corpus, measured) | — |
| PostgreSQL (registry, cursors, jobs, outbox) | `pg_dump` | hourly |
| `bigbrotr.toml`, `.env` | copied into each backup | each backup |
| Secrets, the NIP-66 key | never in the backup; the user keeps a copy | — |

The base of an open month is made again every month, so an increment chain stays short; an old month that receives no rows keeps one base. Backups are kept 35 days (start value). `backup verify <id>` restores into a scratch database, compares counts with the source at backup time, checks ids and signatures on a sample, and drops it.

```sql
-- what maintain runs, per table and changed partition
BACKUP TABLE bigbrotr.events PARTITIONS '0-202705', '1-202705'
  TO S3('https://s3.example.org/my-bucket/bigbrotr/2027-05-08/events')
  SETTINGS base_backup = S3('https://s3.example.org/my-bucket/bigbrotr/2027-05-07/events');
-- which partitions changed since the last backup
SELECT table, partition_id, max(modification_time) AS changed
FROM system.parts
WHERE database = 'bigbrotr' AND active AND modification_time > {last_backup:DateTime}
GROUP BY table, partition_id;
```

Backup is not export: export writes open files for analysis and moving data, on demand ([cli.md#export](cli.md#export)). There is no continuous export.

Release: v0.3

Order across tables: maintain backs up the record tables in the reverse order of the write chain: `sessions` first, then `sightings` and `transitions`, then `events`. Each later table is newer than the one before, so a restored backup keeps the chain invariants (no sighting without its event, no session beyond the data; [data.md#write-chain](data.md#write-chain)).

Open: the size of increments while merges and compaction rewrite parts is measured at v0.3. Whether one `BACKUP` statement over several tables is consistent across them is tested at v0.3; until then the order above holds.

Decides: C-DEP-9, C-DEP-10, C-DEP-11, C-DATA-16, R-02

<a id="restore"></a>
## Restore

One procedure for a new machine after a failure, for a rollback after an upgrade, and for the drill:

1. A machine with the same BigBrotr version as the backup, or newer (migrations run after), and empty engines.
2. `bigbrotr restore <id>`: the PostgreSQL dump, then the ClickHouse record from the base plus increments. It writes only into empty engines.
3. Reconcile (part of restore): cursors rebuilt from sessions, relays copied between the engines where missing, relay and session ids moved above the maximum, so no id is ever reused.
4. maintain rebuilds `id_index` and `tags`. Until then a search by id answers "index incomplete", never "not found".
5. The roles start. The gap between the backup and now is fetched again from the relays; those events get their new arrival time as first seen. This is the only thing a restore cannot give back.

`bigbrotr restore --drill <id>` restores into a temporary database on the same machine with the roles' outbound network blocked (no collection, no NIP-66 publishing), compares the counts, and drops it. It needs free space equal to the backup. maintain proposes it once a month; `status` shows the date of the last successful drill.

Release: v0.3

Decides: C-DEP-8, R-02

<a id="exit-tests"></a>
## Exit tests

| Test | Passes when | Release |
|---|---|---|
| Restore on an empty host | a backup restores on a new machine with empty engines; `doctor` reports 0 in every invariant; counts equal the source at backup time; collection resumes and fetches the gap | v0.3 |
| Export then import | `export` of a cut, then `import export` into an empty installation, gives the same rows (events, sightings, sessions) and the same `bb.*` counts | v0.4 |
| Engine tests on the production disks | the load, crash, merge and restore-drill tests run on the disks of the production host, and their times go into the release notes | v0.3 |

Release: v0.3, v0.4

Open: a restore time objective is written after the drill on the production disks (v0.3).

Open: Parquet export and import in several orders at full density (one month, 10 G sightings) are still to test (R-02, R-25). The study "Parquet round trip" in `ROADMAP.md` tests it on the month that the study "Full-density month" wrote.

Decides: R-02, R-25

<a id="upgrade"></a>
## Upgrade and migrations

- Releases are `0.x.0`. A release can contain migrations and new keys. There are no patch releases; a fix goes into the next release. The one exception, after v0.3: a serious security or data-loss defect ships as `0.x.1`, with no migration and no new key.
- Migrations go forward only, are numbered in both engines, and each declares itself `online` or `heavy`. A test fails when a rewriting `ALTER` is not declared heavy.
- Online migrations run at start (the `migrate` service). A heavy one waits for `bigbrotr migrate --confirm=<migration>`; the roles wait for it. `migrate --plan` prints rows, disk needed and an estimate first.
- The schema keys and partitions of the record freeze at v0.2. After that a key change is a full rewrite and needs an explicit decision.
- Rolling back means restoring the backup tagged before the upgrade, with the old binary. No reverse migrations.
- Two versions never write at the same time: Compose stops the old collector before `migrate` runs, and the new one starts only if `migrate` exits 0.

```
$ bigbrotr backup run --tag pre-0.5.0
$ sed -i 's|bigbrotr:0.4.0@sha256:[0-9a-f]*|bigbrotr:0.5.0|' .env
$ curl -fsSLO https://github.com/BigBrotr/bigbrotr/releases/download/v0.5.0/compose.yaml
$ docker compose pull -q
$ bigbrotr migrate --plan
$ docker compose up -d
$ bigbrotr doctor -q
```

At start each role compares the last migration applied in each engine, and the fingerprint of each applied migration, with its own list:

| State | What the role does |
|---|---|
| equal | starts |
| database older | waits for `migrate` (Compose) or exits 2 with "run bigbrotr migrate" (systemd) |
| database newer | exits 2: "schema is newer than this binary … use bigbrotr 0.N.0 or newer, or restore the backup tagged before the upgrade" |
| fingerprint differs | exits 2 and names the migration; never runs on a schema it does not know |

From v0.3 the project keeps a short written promise to installers:

- An upgrade never loses data: migrations go forward only, online at start or heavy with `--confirm`.
- `bigbrotr.toml`: keys are only added. A renamed or removed key is an error that names the new key; it is never ignored ([config.md](config.md)).
- `--json`: the `format` field changes version when a field is renamed, removed or changes meaning ([cli.md](cli.md#json-contract)).
- Everything else (commands, metrics, pages) can change; the release notes say what changed.

The data of v0.1 and v0.2 is disposable. Their tags and release notes say "preview", and the binary says so at start. The `migrate` of v0.3 refuses an older schema with a message that says why and names the command that removes the test volumes (`docker compose down -v`).

The release notes have four sections: what you can do now, upgrade (migrations with type and estimate, new keys, Compose changes, which roles restart, "downgrade: restore the backup taken before the upgrade"), measured (the close numbers with their marks), known limits. They are written by hand. A release title is the number and one word (`v0.3.0 · archive`); the tag is `v0.3.0`, and the program prints only the number (`bigbrotr 0.3.0`).

Release: v0.1 (forward-only migrations, `--check`), v0.3 (upgrade between installable releases), v0.5 (upgrade from v0.3 tested)

Decides: C-DEP-7, C-DEP-8, C-SYS-8, C-RMP-6, C-RMP-7, C-RMP-11, C-RMP-12, R-45

<a id="more-than-one-host"></a>
## More than one host

One host is the product. Each role needs only two addresses, `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, so serve, or the engines, can run on another host by changing two URLs. Between hosts the engine URLs use TLS (`https://…:8443`, `sslmode=verify-full`) and the engine ports are never open to the internet.

| Layout | Status |
|---|---|
| serve on a second host, reading the engines of the first | supported; tested and documented at v0.4 |
| ClickHouse and PostgreSQL on a host apart from the roles | supported; tested and documented at v0.4 |
| two collect roles on one database | not supported: a stated limit. The dedupe map and the flow control live in the RAM of one process. |
| two census or two maintain roles on one database | not supported: a stated limit (double probes, double jobs); a second census exits on its advisory lock ([census.md#life-cycle](census.md#life-cycle)) |
| a cluster of ClickHouse nodes | not on the plan |
| more observation points | many independent installations |

Release: v0.4

Decides: R-07

<a id="reserved"></a>
## Reserved rows

These are configuration and documentation, not code. Each comes back when its trigger happens.

| Row | What it would be | Trigger |
|---|---|---|
| Read replica | a ClickHouse replica that serve reads from | reads of a real installation slow the writer despite the reader limits |
| Object storage disk | a ClickHouse S3 disk for old partitions | a real installation outgrows its local disks |
| Helm chart, Kubernetes | a chart for the same services | a user runs Kubernetes and asks |
| Homebrew, apt, Nix packages | packages of the static binary | a package maintainer offers to keep one |

Release: later

Decides: R-07, C-OUT-11

<a id="hardening"></a>
## Container hardening

- BigBrotr containers run as a non-root user (10001), with a read-only root file system, a small `/tmp` tmpfs, all capabilities dropped, and `no-new-privileges`.
- The engines run as their image users with `no-new-privileges`, keep only the capabilities their images need at start, and publish no port.
- Every image is pinned by digest. Each service has a memory limit and gets only its own secrets.
- The systemd template drops every capability and sets `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `NoNewPrivileges`.
- Relay sockets never reach private, loopback or reserved addresses, so a relay URL cannot reach the engines (dial guard, [security.md](security.md)).

A CI test starts the release `compose.yaml` and checks these settings on the running containers.

Release: v0.3

Decides: R-55

<a id="signed-releases"></a>
## Signed releases

Each release attaches the image digest, the static binaries, `compose.yaml` and `SHA256SUMS`. From v0.5 each release also attaches an SBOM (SPDX JSON) for the image and for each binary, and every artefact and the image carry a build provenance attestation signed by the release workflow (GitHub artifact attestations, Sigstore), so a user can check origin, not only integrity:

```
$ gh attestation verify bigbrotr-0.5.0-x86_64-linux-musl.tar.gz --repo BigBrotr/bigbrotr
$ gh attestation verify oci://ghcr.io/bigbrotr/bigbrotr:0.5.0 --repo BigBrotr/bigbrotr
```

`cargo audit` and the dependency rules are in [code.md](code.md).

Release: v0.3 (`SHA256SUMS`), v0.5 (attestations and SBOM)

Decides: R-55

<a id="monitoring"></a>
## Monitoring

Three levels: `bigbrotr status` for a look, `/metrics` on each role for Prometheus, and the `observe` Compose profile, which brings Prometheus, Alertmanager and the product alert rules. A dead process cannot raise its own alarm, so alerts live outside the binary. No Grafana dashboard ships; users who want graphs bring their own.

| Endpoint | Meaning |
|---|---|
| `/healthz` | the process is alive: 200 while it answers |
| `/readyz` | the role does its job (collect: engines reachable and an epoch acknowledged in the last 30 s); else 503 with the reason |
| `/metrics` | Prometheus metrics, names `bb_<crate>_…`, no per-relay label |
| `bigbrotr health <role>` | the same check from inside the container, for the Compose healthcheck; no curl in the image |

With the binary the endpoints listen on 127.0.0.1; in Compose on the container address, never published on the host. Metric names, the alert rules (`LiveLagHigh`, `HistoryCreditZero`, `InsertRejected`, `RepeatedBodies`, `DerivedLag`, `DiskLow`, `ClockOffset`, `SoleSourceHigh`, `BackupLate`, `RoleDown`) and their thresholds are in [flow.md#alerts](flow.md#alerts). Alertmanager sends notifications where the user chooses (email, webhook, ntfy, Matrix); the shipped file has a commented webhook. The operator view of the web interface shows the same data ([web.md](web.md)).

Release: v0.2 (`/metrics`), v0.3 (`observe` profile, health endpoints)

Decides: C-DEP-12, C-SYS-9, C-OUT-11

<a id="troubleshooting"></a>
## When something goes wrong

What comes from relays (bad signatures, slow relays, closed sockets) is not a system error: it becomes a session outcome and a counter, never a crash.

| Symptom | Where you see it | Likely cause | First action |
|---|---|---|---|
| History stopped for hours | `status`: credit 0 % | parts above 300, merges saturated, or disk below the history threshold | `bigbrotr status --why credit`; often waiting for merges is enough |
| High live lag | live p95 > 5 s | slow chain: slow disk (fsync), too many hot months | above 50 % of the epoch the disk cannot keep up; move ClickHouse to SSD |
| collect restarts again and again | `docker compose ps`: restarting; alert `RoleDown` | out of memory: too many connections for the share | `bigbrotr config check`; lower `connections` or raise `memory` |
| Repeated bodies above 1 % | `status` | dedupe map too small for the rate | more memory; no wrong data, only repeated work |
| Rejected inserts | `InsertRejected` | disk below `disk_free_min`, or too many parts | free disk; collection resumes by itself |
| A relay gives no events | `bigbrotr relay show <url>` | AUTH required, rate limits, down | the session outcome says which (`refused_auth`, `rate_limited`, `interrupted`) |
| Search by id: "index incomplete" | `DerivedLag` | `id_index` rebuilding after a restore or a delay | wait for maintain; the answer is not "not found" on purpose |
| `doctor` exits 3 | the invariants block | a broken invariant: bug or corruption | delete nothing; `bigbrotr reconcile`, then `bigbrotr scrub`; open an issue with `doctor --json` |

Release: v0.3

Decides: C-DEP-14

<a id="staging"></a>
## Staging instance

The project tests releases on a staging instance on the development VM, under `/work/staging`. It exists from the first milestone. It is test equipment, not a service: nothing on it is public and it holds no production credentials. Its data lives on the development pool, which has no redundancy, so it is never the only copy of anything.

It runs the Compose install exactly as a user does, from the release candidate files:

- a fresh install from the candidate `compose.yaml` and image, and an upgrade from the previous release;
- from v0.1: the 65-minute collect check of the v0.1 exit (`tests/acceptance/v0.1-collect.sh`). It runs on this stack, not on the development stack in the worktree that `tools/gate` starts, so a long run never blocks the gate and the gate never stops the run;
- from v0.3: the backup, the restore drill and the two exit tests;
- the long runs of a release (7 days at v0.3) that do not need the production disks; the engine tests on the production disks run on that host, as an exit criterion of v0.3 (R-25);
- the source of the static demo snapshot ([product.md#smaller-outputs](product.md#smaller-outputs)).

Release: v0.1 (the instance and the collect check), v0.3 (install, upgrade, backup, drill, long runs)

Decides: C-OUT-7
