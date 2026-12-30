<a id="deploy"></a>
# Install and operate

BigBrotr is one program, `bigbrotr`, that runs in four roles plus a migration step, next to two engines: ClickHouse 26.8 (store of record and read engine) and PostgreSQL 18 (coordination only). There is one way to install it: Docker Compose on one Linux host. This file covers the install folder, where the data lives, secrets, sizing with measured numbers, disk thresholds, backup and restore, upgrades, power loss, alerts, going public, the handover to a second person, hardening and signed releases, and the staging instance. Each operator path ends with the command that proves it worked.

Commands: [cli.md](cli.md). Keys: [config.md](config.md). Threat model and its tests: [security.md](security.md). Exit tables: [../EXIT.md](../EXIT.md).

<a id="services"></a>
## What runs

Each role is a separate process of the same binary, with its own memory limit. Only collect writes the live record ([collect.md#role](collect.md#role)). census writes only its own tables; serve reads with a read-only user; maintain runs the periodic jobs and evaluates the alert rules. If a role dies the others continue, and Compose restarts it. The roles talk only through the engines.

| Service | Command | ClickHouse user | Ports (internal network only, unless said) | Starts | From |
|---|---|---|---|---|---|
| `clickhouse` | `clickhouse/clickhouse-server:26.8` | — | 8123, 9000; HTTP 8123 also published on `127.0.0.1` at `BIGBROTR_SQL_PORT` of `.env`, 8123 by default (SQL from this computer) | always | v0.1 |
| `postgres` | `postgres:18` | — | 5432 | always | v0.1 |
| `migrate` | `bigbrotr migrate` | `admin` | — | always; runs once, then exits | v0.1 |
| `collect` | `bigbrotr collect` | `collect`: the only user that writes the record | metrics 9464 | always; not in a monitor-only installation, nor in one that only imports | v0.1 |
| `census` | `bigbrotr census` | `census`: writes only relay state, checks and documents | metrics 9465 | always; not where `[collect] relays` names none and no ranking goes to a relay | v0.3 |
| `maintain` | `bigbrotr maintain` | `admin` (OPTIMIZE, BACKUP, RESTORE of verify steps, the named collection of the backup target) | metrics 9467 | always | v0.3 |
| `serve` | `bigbrotr serve` | `reader` (profile `bb_reader`) for token requests; `reader_public` (profile `bb_public`) for anonymous requests in `public` mode | HTTP 7070, published on `127.0.0.1` at `BIGBROTR_HTTP_PORT` of `.env`, 7070 by default; metrics 9466 | always | v0.6 |
| `tor` | Tor SOCKS proxy | — | SOCKS 9050 | when `[collect] networks` holds `"tor"` | v0.5 |
| `reader` | `bigbrotr wait` | `reader`, and the PostgreSQL user `reader`: it can only read ([The service `reader`](#reader-service)) | — | always | v0.3 |
| `cli` | `bigbrotr …` | `reader` for reads, `admin` for backup, restore, prune and the read of `system.processes` by `doctor` ([data.md#writer-stopped](data.md#writer-stopped)) | — | profile `cli`, only with `docker compose run` | v0.3 |
| `prometheus` | metrics history for graphs | — | 9090 | profile `observe` (optional) | v0.3 |
| `proxy` | Caddy: HTTPS for a public instance | — | 80, 443 on the host | profile `proxy` (optional) | v0.6 |

The roles and `tor` are plain services: `docker compose up -d` starts what the configuration needs. Three of them depend on `bigbrotr.toml`, and `bigbrotr config env` writes the result into the generated file `deploy/compose.yaml` ([The install folder](#compose)):

- `collect` runs with `scale: 0` when `bigbrotr.toml` names no relay (`relays = []`, an installation that only imports, [config.md#which-relays](config.md#which-relays)), and when it stores no events (the monitor-only installation, `init --store nothing`, v0.5; [census.md#scope](census.md#scope)). census then measures the relays alone.
- `census` runs with `scale: 0` when `bigbrotr.toml` names no relay and has no `[rank.publish]` with a relay: there is nothing to measure or to send.
- `tor` runs with `scale: 1` when `[collect] networks` holds `"tor"`. An overlay network of a later row (`i2p`, `loki`) gets its own service the same way.

Profiles are only for the optional add-ons that the operator chooses: `observe` and `proxy`, turned on by the line `COMPOSE_PROFILES` in `.env`; and `cli`, which only `docker compose run` starts: `./bigbrotr` runs it for each command that the service `reader` cannot run ([The wrapper](#wrapper)). A role can run alone: census without collect measures relays, and serve without collect serves a restored or imported archive.

Release: v0.1 (engines, migrate, collect), v0.3 (the first stage that installs), per row

<a id="compose"></a>
## Install with Compose

Requirements: Linux on x86_64 or aarch64 ([Platforms](#platforms)) with Docker Engine 27 or newer and the Compose plugin 2.29.4 or newer ([Which Compose](#compose-versions)). Docker 27 is the first engine that gives the IPv6 network of the release `compose.yaml` an address range and a NAT by itself ([The network](#network)); some distributions ship an older one (Debian 13: 26.1), so an install takes Docker's own packages (`https://docs.docker.com/engine/install/`). A laptop runs the same Compose stack as a server, with real ClickHouse and PostgreSQL: there is no embedded or lighter engine mode, so there is one code path and one test path. An idle ClickHouse uses a few hundred MB (estimate). An empty folder, no file to fetch, one command that asks four questions, one to start.

<a id="compose-versions"></a>**Which Compose.** What each version does with the release `compose.yaml`:

| Compose plugin | The file | A change that makes an engine again ([config.md#reload](config.md#reload)) |
|---|---|---|
| before 2.20.2 | refused, no command works: `healthcheck Additional property start_interval is not allowed` | |
| 2.20.2 to 2.29.3 | works; before 2.24 `scale: 0` counts for nothing, so `tor` runs where no relay needs it, and collect where the file names no relay | the engine stops first, under its roles: collect ends with no clean stop. `./bigbrotr doctor` warns ([cli.md#doctor](cli.md#doctor)) |
| 2.29.4 to 2.34 | works | the roles stop first. A change of ClickHouse alone starts PostgreSQL again too |
| 2.35.0 or newer | works | the roles stop first; the other engine runs on |

Measured on Docker 29.10.1: the file of an installation with 2.17.0, 2.20.1, 2.20.2, 2.24.6, 2.26.1, 2.29.3, 2.29.4, 2.34.0, 2.35.0 and v5.8.1, and the order of the stops, in a small project with the same `depends_on`, with 2.20.2, 2.24.6, 2.29.3, 2.29.4, 2.34.0, 2.35.0 and v5.8.1; `scale: 0` with 2.20.2, 2.21.0, 2.22.0, 2.23.3 (one container) and 2.24.0, 2.24.6, 2.26.1, 2.29.3, 2.29.4 (none).

What it needs and what it costs, before the first command: estimates that `config check` prints for these answers with the seed list of 2026-12-25 ([census.md#seeds](census.md#seeds)); the months are those that `init` prints on a new disk of that size with ext4, of which 93% is free. [Sizing](#sizing) has the arithmetic, on the values of the test corpus.

| | The best 20 relays of the seed list, 180 days | The whole network, all history (the default) |
|---|---|---|
| Machine | 4 cores, 4 GB of RAM, 1 TB of SSD: room for about 5 months | the memory of the next row available to BigBrotr, and 4 TB of SSD: room for about 8 months (2 TB: less than a month) |
| Memory for BigBrotr | 3 GB | 5 GB for the relays of the seed list, 7 GB for 2,000 relays |
| Disk, the events | about 258 to 367 GB once, then about 47 to 67 GB a month | about 826 GB to 1.17 TB once, then about 152 to 215 GB a month |
| Disk, the search in their text (`--search off`: none) | about 39 GB once, then about 7.1 GB a month | about 123 GB once, then about 23 GB a month |
| Traffic | about 0.45 TB a month, and at most 10 to 11 TB once for the history, over 20 to 33 days | about 2.1 TB a month, and at most 56 to 60 TB once for the history, over 20 to 33 days |
| The command | `init --yes --relays seeds:20 --since 180d` | `init --yes` |

The smallest supported machine has 250 GB of SSD and does not hold the first column. The answers of `init` that fit it: `init --yes --relays seeds:20 --since 30d --content-max 16KiB --search off`, about 70 GB once and 47 GB a month, which it holds for about 2 months; 23 GB of the 70 are the profiles, contact lists and relay lists from before ([collect.md#present-state](collect.md#present-state)).

To try it first: `init --yes --relays seeds:20 --since 7d` collects within a minute; to leave: [Remove an installation](#remove).

<a id="one-line"></a>**The short line.** `curl -fsSL https://bigbrotr.com/install | sh` is the first command of the guide, and the long line of the session below stands under it as "The same by hand". It runs `deploy/install.sh`, a script for any POSIX `sh`. The script looks at the host, makes the folder, and gives Docker the words of the long line and the path of the folder, so the folder is the same. It installs no Docker, calls no `sudo`, downloads nothing but the image of its release, and starts no service, because a person reads the answers first.

What it looks at, in this order. What does not fit is one sentence and the way to repair it, on stderr, with exit 1; the folder is made after the last check, so nothing is left.

| It needs | Because |
|---|---|
| `BIGBROTR_VERSION`, when it is set, in the form `X.Y.Z` | the variable picks another release, and goes into the name of the image. With none the script takes the release that it belongs to, never `latest` |
| Linux, also in WSL | on a Mac BigBrotr is only to try ([Platforms](#platforms)): the way is the long line |
| `docker` that is not podman under this name, whose context is a socket of this host (`unix://`) | a Docker of another host makes the folder there |
| an answer of Docker to this user | each cause has a repair of its own: a missing right, a stopped Docker, a socket or a context that is gone, and a `docker` that is no client and only prints what to do (as in WSL without the integration of Docker Desktop) |
| Docker and Compose at the oldest versions above | `init` runs in a container and sees neither |
| no rootless Docker and no `userns-remap` | a container with the uid of the person cannot write a folder of that person there (measured with Docker 29.4.3) |
| no SELinux in the security options of Docker | a container can then use only a folder with a label for containers ([Docker](https://docs.docker.com/engine/storage/bind-mounts/#configure-the-selinux-label)), and no mount of `init` or of `compose.yaml` sets one. The packages of Docker itself leave it off; those of a distribution can have it on (not tried on such a host) |
| a terminal, or a flag of `init` | stdin of the shell is the script, so `init` reads `/dev/tty`. With no terminal it can ask nothing |
| a folder that is not there or is empty, can be written, and has no `:` in its path | `bigbrotr`, or the first argument when that does not start with `-`. Every other argument goes to `init`. A folder with a `bigbrotr.toml` is an installation: the way is to go on there |

It ends with what `init` prints and with its exit code. A script cannot change the folder of the shell that called it, so it gives `init` the whole path of the folder as `BIGBROTR_FOLDER`: `next:` then begins with `cd <folder>`, and the `chown` of a run as root names that path and no `.`, so that no order of the lines gives another folder away (with `/root` of another user, sshd refuses the key of root). When `init` wrote nothing (an error, `--help`, Ctrl-C), a folder that the script made is gone again. Where no Docker is, the way is the script of Docker, `https://get.docker.com`, which a person types; for an older Docker or Compose it is the page of Docker, because that script breaks half way over the packages of Debian 13 (tried on 2026-12-28).

- **A download that was cut runs nothing.** The script is one function that the last line calls, and that line is a group in braces: a script that ends at any byte before the last brace is no whole command.
- **One version, one place.** The file in the repository is the file of the release and of the site, byte for byte. A test holds its version against `Cargo.toml`, and its oldest versions against those of `doctor`, of this section and of the guide.
- **When it is there.** The site has `/install` from the first public release on, always from the tag of the newest one: `docs/guide/build` takes the public releases as `--released`, apart from the tags, because the image comes between the two. The site workflow names each public release vX.Y.Z, a corrective one too, and runs when one is published. GitHub Pages sends a file with no suffix as a download, so the same bytes are at `/install.txt` for a browser.
- **What a person trusts.** With the short line: `bigbrotr.com`, which is GitHub Pages of this repository, and TLS. The registry comes after it, as with the long line, which a person can read whole before typing it. The signature adds that the bytes come from the release workflow and a tag of this repository, whoever serves them ([Signed releases](#signed-releases)).

Tests: `one_line::each_refusal_names_its_repair`, `one_line::it_runs_the_long_line`, `one_line::it_leaves_no_empty_folder`, `one_line::a_script_that_was_cut_runs_nothing` (each in dash, bash and the shell of busybox), `one_line::it_says_what_the_repository_says` (with shellcheck), `init::next_begins_in_the_folder` and `init::root_types_the_printed_lines`; the docs job types the short line and the long one on a real Docker and compares the two folders, but for the secrets, their sums, and what the host has free at that moment ([product.md#smaller-outputs](product.md#smaller-outputs)).

The session with the long line. From `mkdir` on it is one command: where the folder is there already, `docker run` alone would make the installation in the folder above.

```
$ docker version --format '{{.Server.Version}}'        # 27 or newer
27.4.0
$ mkdir bigbrotr && cd bigbrotr && \
  docker run --rm -it --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
    ghcr.io/bigbrotr/bigbrotr:0.5.0 init
  … four questions, a summary, the files written: the full session is in cli.md#init
$ docker compose up -d
[+] Running 10/10
 ✔ Network bigbrotr_default         Created   0.1s
 ✔ Network bigbrotr_edge            Created   0.1s
 ✔ Container bigbrotr-postgres-1    Healthy   4.2s
 ✔ Container bigbrotr-clickhouse-1  Healthy   6.8s
 ✔ Container bigbrotr-migrate-1     Exited    8.9s
 ✔ Container bigbrotr-collect-1     Started   9.2s
 ✔ Container bigbrotr-census-1      Started   9.2s
 ✔ Container bigbrotr-maintain-1    Started   9.2s
 ✔ Container bigbrotr-serve-1       Started   9.2s
 ✔ Container bigbrotr-reader-1      Started   9.2s
$ ./bigbrotr status
$ ./bigbrotr open                                      # the link that opens the pages in a browser
```

`init` writes `compose.yaml` itself, so the version is named once and no second download can bring another one. An image cannot hold a file that names its own digest, so a release is built in three steps: the runtime image (the binary, the one that every service runs; one for each machine under one name, [Platforms](#platforms)), pushed with a tag of its own, `<version>-runtime`, so that no registry cleanup takes it for an image that nothing names; then `compose.yaml`, which pins that image and the engines by digest; then the image of the tag, `ghcr.io/bigbrotr/bigbrotr:<version>`, which is the runtime image plus one layer with the file at `/usr/share/bigbrotr/compose.yaml`. `init` copies that file: its bytes are the release attachment, and the digest in it is that of the runtime image, built before. The services of the installation run the runtime image by its digest; the image of the tag runs only `init`. Test: `release::tag_image_holds_the_release_compose` (the file in the image of the tag equals the attachment, and its `image:` line names the digest of the runtime image, which is the image of the tag less its last layer). `init` runs in a container and cannot see the Docker version, so the check comes before it, in the script of the [short line](#one-line) or as the first line by hand; an older Docker fails later, at `docker compose up -d`, with the network error of [When something goes wrong](#troubleshooting). `./bigbrotr config check` is not a step: `init` has checked the file that it wrote.

`--user "$(id -u):$(id -g)"` makes `init` write every file as the person who runs it, and `init` records that uid and gid in `.env`. Every BigBrotr service and both engines then run as the same uid, so the secret files and the data folder belong to the operator ([Secrets](#secrets), [Where the data lives](#data-folder)). With `--data` outside the install folder, mount that folder at the same path too (`-v /mnt/big:/mnt/big`), so `init` can measure it. `-e TZ="$(date +%z)"` gives `init` the offset of the host from UTC, which a container does not see; `init` writes it into `quiet_hour` ([config.md#quiet-hour](config.md#quiet-hour)), and without it the daily jobs start at 03:00 UTC.

<a id="two-installations"></a>**Two installations on one host.** Compose keeps the containers of a project by its name, so two folders with one project name are one installation: `docker compose up -d` in the second makes the containers of the first again, on the other data folder. `init` therefore writes `COMPOSE_PROJECT_NAME` into `.env`, with the name of the install folder as Compose would write it (lower-case letters, digits, `-`, `_`), and `config env` prints it. Two folders with one name in two places need another value in one of them. The program sees no Docker, but the wrapper does: when the containers of the project belong to another folder that is there, `./bigbrotr` of the second folder refuses every command with exit 2, names that folder, and gives the line to write in `.env`. `docker compose up -d` itself asks nobody, so in the second folder the first command is `./bigbrotr status` or `config env`, not `up`. A folder that was moved is no other one: the old place is gone, and the next `docker compose up -d` makes the containers again from the new one. The second installation also needs another `BIGBROTR_SQL_PORT`, `BIGBROTR_HTTP_PORT` and `BIGBROTR_EDGE_SUBNET`: with a port of the first Docker refuses to start its ClickHouse or its serve (`port is already allocated`), with its subnet to make the network `edge` (`Pool overlaps with other one on this address space`), and the first runs on. Only one of them can have the profile `proxy`, which takes the ports 80 and 443 of the host. Tests: `services::two_beside` (both up; `docker compose down` of the second leaves each container of the first running), `init::env_names_the_project`, `cli::reads_at_once` (its case `a_project_of_another_folder`).

<a id="root"></a>**Run as root.** On a server where the only login is root, `$(id -u)` is 0, and no service of BigBrotr runs as root. So one rule holds for `init`, for `init --secrets` and for each command that writes into the install folder (`config env`, `key new`, `key import`, `upgrade`): with the effective uid 0 the command gives each folder and file that it made to the user of the installation. For a new installation that is uid and gid 65532, the user of the image (`USER` of the `Dockerfile`), which `init` writes as `BIGBROTR_UID` and `BIGBROTR_GID`; for one that is there it is what `.env` says. It is the same under `sudo`: no command reads `SUDO_UID`, so an operator with a login of their own runs `init` as that user.

- A folder or a file that the command did not make keeps its owner. The install folder itself is one, and `./bigbrotr` runs as uid 65532 and writes a new `.env` in it, so the `next:` block of `init` starts with `chown 65532:65532 .`, or with the `cd` and the whole path after the [short line](#one-line).
- A new file has its mode (0600 for a secret) from its first byte, so no other user can read a secret before it has its owner.
- As root a command goes through no symbolic link to a place where it makes or gives something: a file of the install folder, `secrets/`, the data folder, `local/observe`, the folder of a `file://` backup target, and each folder on the way to them. The user of the installation can make one, and it could name any folder or file of the host. The command says which link it is and writes nothing; and it opens each folder of the way from the one before, so a link that is put there while it runs ends it too. A folder that is there and belongs to the right user is not checked, because nothing is made in it.
- A file system that refuses the change of owner ends the command with an error, and no file or folder of root stays.
- A caller with a uid that is neither 0 nor `BIGBROTR_UID` is refused as before.
- Every other command runs as the uid of `.env`. `token` is one of them: it makes no file, it writes `secrets/serve_tokens` in place, and as root it refuses a file of another uid.

**The install folder.** One rule: a file is either generated or yours, never both.

| File | Written by | Edit by hand |
|---|---|---|
| `compose.yaml` | `init`, which copies it from the image of the tag (the bytes of the release attachment); `bigbrotr upgrade` replaces it and keeps the old one as `compose.yaml.<old version>` | never. It holds every image digest |
| `bigbrotr.toml` | `init`, once; then you | yes. No command writes it ([cli.md#rules](cli.md#rules)) |
| `.env` | `init` writes your lines once; `config env` writes only the marked block | your lines yes; the block never |
| `secrets/` | `init`, `init --secrets`, the `key` commands | you add `backup_credentials`, and copy keys in on a restore |
| `deploy/` | `config env` (also run by `init`) | never: written again at each `config env`, but `deploy/roles/`, where no file is deleted |
| `local/` | you | yes: your own Prometheus rules (`local/observe/rules/`) and Caddy additions (`local/caddy/`); no command writes here |
| `compose.override.yaml` | you, optional | yes; `config env` adds it to `COMPOSE_FILE` when it exists |
| `data/` | the engines (default data folder; `--data` moves it) | never by hand |
| `bigbrotr` | `config env` (also run by `init`): the wrapper ([The wrapper](#wrapper)) | never: written again at each `config env` |
| `README` | `init`: what this folder is, its files, the first commands, the docs URL | no; the handover document ([Taking over](#handover)) |

`.env` holds only facts of the machine. Example, as `init` writes it:

```
# .env · BigBrotr install folder · written by bigbrotr init 0.5.0 on 2027-05-12
# Lines outside the marked block are yours; no command changes them.
BIGBROTR_DATA=./data
BIGBROTR_UID=1000
BIGBROTR_GID=1000
BIGBROTR_INSTANCE=bigbrotr                  # the name in notifications; [identity] name wins when set
COMPOSE_PROJECT_NAME=bigbrotr               # the name of its containers; each installation of a host has its own
BIGBROTR_SQL_PORT=8123                      # SQL on 127.0.0.1 of this host; a second installation needs another
BIGBROTR_HTTP_PORT=7070                     # the pages and the API on 127.0.0.1; a second installation needs another
BIGBROTR_EDGE_SUBNET=172.31.255.0/28        # the network of serve and its proxy; a second installation needs another
BIGBROTR_BACKUP_URL=
COMPOSE_PROFILES=
# BIGBROTR_DOMAIN=bigbrotr.example.org      # the public name, for the proxy profile (v0.6)
# >>> bigbrotr config env · generated · do not edit between these lines
COMPOSE_FILE=compose.yaml:deploy/compose.yaml
BIGBROTR_MEM_CLICKHOUSE=6954299809          # the memory limits in bytes, from memory: bigbrotr config check
BIGBROTR_MEM_POSTGRES=268435456
BIGBROTR_MEM_COLLECT=3307502686
BIGBROTR_MEM_CENSUS=134217728
BIGBROTR_MEM_MAINTAIN=67108864
BIGBROTR_MEM_SERVE=268435456
BIGBROTR_IDENTITY_NPUB=npub1lycg5qvjtcp3qjf5f7zl382j9x6nrjz9sdhenvyxq8c3808qxmus6vq6j2
BIGBROTR_GENERATED=0.5.0 toml:5e1d07c2 env:9a41c3d0 secrets:3b07e911
# <<< bigbrotr config env
```

`config env` reads `bigbrotr.toml`, your lines of `.env` and the names of the files in `secrets/`, then writes `deploy/` and the marked block, creates the bind folders ([Where the data lives](#data-folder)), and touches nothing else. It never reads the content of a secret file, with two exceptions. It writes the SHA-256 of `secrets/ch_admin` into `deploy/clickhouse/users.d` as `password_sha256_hex`, because ClickHouse refuses to change a user that a configuration file defines (`ACCESS_STORAGE_READONLY`, measured on 26.8.59.11). It writes the public part of `secrets/identity_key` into the marked block as `BIGBROTR_IDENTITY_NPUB`, the name that the read commands and serve give to the installation ([config.md#identity](config.md#identity)). The block records the version and the hashes of its inputs, the SHA-256 of `ch_admin` and the public part of `identity_key` among them. `config check`, `status` and `doctor` compare them with the current files and the binary: after an edit of `bigbrotr.toml`, of `BIGBROTR_BACKUP_URL`, `BIGBROTR_INSTANCE` or `COMPOSE_PROFILES`, after a new `ch_admin` or another `identity_key`, or after adding or removing an alert target file, they say `generated files stale` until `config env` has run. That is one half. The other is whether each role runs the result: a role whose keys, lines of `.env` or secret files changed is named `not applied` until `docker compose up -d` has made it again, also after `config env` alone. Both have the one fix, `bigbrotr config env && docker compose up -d` ([config.md#reload](config.md#reload)).
<a id="env-file"></a>**How `config env` reads and writes `.env`.** It reads a value as Docker Compose does: the quotes, a comment after ` #`, the last of two lines with one key (test: `config_env::config_env_reads_the_values_of_compose`, against `docker compose config`). It writes the block with the line ends of the file, keeps the mode of the file, and follows a link to it. When every file is current it writes none. It refuses the following with exit 2 before it writes anything; the message names the line by its number or its key, never by its text:

- a line that Compose does not read, or a key of the block on a line outside it;
- a block with no end or no begin, or a second block: the fix is to delete what is left of the block, then the `docker run` command that writes it again without Compose ([When something goes wrong](#troubleshooting)), because Compose starts nothing without the limits of the block, not the `cli` either;
- a value of `BIGBROTR_DATA`, `BIGBROTR_UID`, `BIGBROTR_GID`, `BIGBROTR_BACKUP_URL`, `BIGBROTR_INSTANCE` or `COMPOSE_PROFILES` that only the shell of Compose knows: a key with no `=`, a `$` outside single quotes, a `\` between double quotes;
- no `BIGBROTR_DATA`, `BIGBROTR_UID` or `BIGBROTR_GID`: the fix is a `printf` command that adds each of the three that is missing and no other, because the last line of a key is the one that counts, and that first ends a last line with no line end; a uid or a gid that is not a number;
- a `BIGBROTR_DATA` that does not start with `/` or `./` (Compose takes a bare name for a volume), or that holds `..` or `:`;
- a link whose file is not there: the `cli` sees only the install folder.

It also refuses a run as another uid than `BIGBROTR_UID`, whose files the services could not read (root gives them to that uid: [Run as root](#root)), and a file of `-c` that is not the `bigbrotr.toml` of the install folder, which the services read. A `.env` that is read-only is a file that cannot be written: exit 1, and nothing is written.

<a id="one-run"></a>**One run at a time, and never half of one.** `config env` holds an exclusive lock on the folder `deploy/` (`flock`) from its first read to its last write. A second run waits for it, then reads the files and writes; the lock ends with the process. In a folder with no `deploy/` yet it first makes every check once without the lock, so a run that is refused leaves no `deploy/`. Measured on Docker 29.10.1: a second container with the same install folder waited for the first. A run reads each input once, so the checks, the files of the roles, the copy for the backup and the hashes of the block come from the same bytes: an edit of `bigbrotr.toml` or of a secret file that is saved while it runs gives `generated files stale`. An edit of your lines of `.env` ends the run with exit 1 before it writes the block ("it changed while config env ran"), so the edit stays; run it again. It writes each file new beside its place, syncs it and renames it, in this order: `deploy/roles/`, `deploy/config/` and `deploy/shown/`, the other folders, `deploy/compose.yaml`, the marked block last. So when a run stops half way (a full disk, a folder that it cannot write: exit 1), `deploy/compose.yaml` names only whole files, the running roles and their files are as they were, and `status` says `generated files stale` until a run has ended.

The memory limits are lines of the marked block (`BIGBROTR_MEM_<SERVICE>`, in bytes), and `compose.yaml` reads them, so the limits have one home. What `deploy/` holds, all generated: `deploy/made` (the SHA-256 of each file that the run read and wrote but a secret file that it made, mode 0600: with it the wrapper sees that no file changed since, [The wrapper](#wrapper)), `deploy/roles/` (one file for each role with the keys that the role reads, mode 0600, owned by `BIGBROTR_UID`; `config env` deletes none and gives no name other bytes, [config.md#reload](config.md#reload)), `deploy/config/` (below), `deploy/shown/` (`bigbrotr.toml` with the keys that serve shows, no comment and no token ([config.md#serve-shows](config.md#serve-shows)), mode 0600: a folder of its own, because serve is the service that the outside reaches and `deploy/config/` holds your lines of `.env` too), `deploy/compose.yaml` (for each role the mount of its file of `deploy/roles/`, so that one command applies any change; for `migrate`, `maintain`, `reader` and the `cli` the value of `BIGBROTR_BACKUP_URL`, and for `maintain`, `reader` and the `cli` that of `BIGBROTR_INSTANCE`, each as the line of `.env` has it; for `reader` the hash of each role, which `status` compares with the running ones; the mount of `deploy/config/` in `maintain`; the folder of each database of `[census]` in `census` ([census.md#geo](census.md#geo)); the `scale` of collect and tor; the `cpus` of ClickHouse and collect, and the settings of PostgreSQL ([Sizing](#engine-settings)); the secrets that a key of `bigbrotr.toml` turns on or that exist in `secrets/` (the alert targets), the backup folder mount), `deploy/clickhouse/config.d` (the listen addresses, the database `bigbrotr`, the storage policies with the local disk `backups` for a `file://` target, the settings that follow the machine ([Sizing](#engine-settings)), the system logs of [The system logs of ClickHouse](#system-logs)), `deploy/clickhouse/users.d` (the `default` user removed, the `admin` user with the SHA-256 of `ch_admin` and a profile that names the text index with `[search] enabled = false` ([config.md#search](config.md#search)), and the `canon_loader` user of [Secrets](#secrets)), `deploy/observe/` (Prometheus configuration and the alert rules exported as a file), `deploy/caddy/Caddyfile` while the profile `proxy` is on ([Going public](#public)). The file of `users.d` holds the hash of a password, so its mode is 0600; `deploy/compose.yaml`, `config.d`, `deploy/observe/` and `deploy/caddy/` hold nothing secret and have 0644. The mount of `deploy/clickhouse/config.d` hides the folder of the image, which holds only the listen addresses (`::` and `0.0.0.0`); without them ClickHouse listens on the loopback of its container and no role can reach it (measured on 26.8.59.11), so the generated folder writes them again. ClickHouse makes the database `bigbrotr` itself, before it listens (`startup_scripts`), so `migrate`, `backup list` and `restore` find it on a new data folder; `CLICKHOUSE_DB` of the image makes none here, because its script logs in as `default`, which `users.d` removes.

<a id="install-files"></a>**The copy for the backup.** `deploy/config/` holds `bigbrotr.toml`, the bytes of the file that `config env` checked, and `env`, your lines of `.env`, each with mode 0600 and owned by `BIGBROTR_UID`; `config env` writes each new and renames it into place. `deploy/compose.yaml` mounts the folder read-only at `/etc/bigbrotr/install` into `maintain`; the `cli` reads it in the install folder, which it mounts whole, and `backup run` in the container of maintain reads the mount, so the `cli` starts also when the folder is missing. Every backup, nightly or by hand, copies these two files ([Backup](#backup)). maintain has no other way to the file: its own file holds only its keys, and the install folder holds the secrets. A folder, not the two files: a container that mounts one file keeps the old bytes after an editor or `sed -i` replaced the file by a rename, and a folder mount shows the new file at once, to the same container (measured on Docker 29.10.1: a file written new and renamed into the folder, a `sed -i` and an added file were read by the container that was running). So a backup holds the configuration as the last `config env` read it; after a later edit `status` says `generated files stale`. Test: `backup::nightly_copies_the_install_files` (after a change of `[collect] since` and of `BIGBROTR_INSTANCE`, and `config env` alone, the next backup of the running maintain holds the new file and the new line; a backup by hand holds the same two files).

Release: v0.3

<a id="compose-yaml"></a>
## compose.yaml

The one `compose.yaml` of the product, as attached to the release (v0.6 form; each service shows its first release in a comment). `crates/bigbrotr/src/deploy/release-files` writes it: `release.yaml` beside it, with the piece of each role (`deploy/collect.yaml`, `deploy/census.yaml`, `deploy/maintain.yaml`, `deploy/serve.yaml`) and of each optional service (`deploy/observe/compose.yaml`, `deploy/proxy/compose.yaml`) in its place, the image of the build and its version. The engines and Prometheus are pinned in the source files, so two builds of one commit differ only in the image and the version. Tests: `deploy::stack::release_compose_matches_spec` (Compose reads the same services from that file and from the text below), `deploy::stack::secrets_readable_under_compose`.

```yaml
# compose.yaml · BigBrotr 0.6.0 · attached to the release; never edited. `bigbrotr upgrade` replaces it.
# Every image is pinned by digest here. Machine facts and memory limits come from .env; generated settings from deploy/compose.yaml.
name: bigbrotr
x-bigbrotr-env: &bbenv
  BIGBROTR_CLICKHOUSE_URL: http://clickhouse:8123/bigbrotr
  BIGBROTR_POSTGRES_URL: postgres://bigbrotr@postgres:5432/bigbrotr
  BIGBROTR_TOR_PROXY: socks5h://tor:9050  # read only when networks holds "tor" (v0.5)
x-health: &health {interval: 30s, timeout: 10s, start_period: 2m, start_interval: 2s}   # some seconds after its start; health asks the role, which answers from memory
x-bigbrotr: &bb
  image: ghcr.io/bigbrotr/bigbrotr:0.6.0@sha256:5b0c…e41a
  environment: *bbenv
  user: "${BIGBROTR_UID:?run bigbrotr init}:${BIGBROTR_GID:?run bigbrotr init}"
  read_only: true
  tmpfs: ["/tmp:size=64m"]
  cap_drop: [ALL]
  security_opt: ["no-new-privileges:true"]
  stop_grace_period: 45s            # collect ends its live sessions, acknowledges the last epoch, closes sessions: 30 s
  restart: unless-stopped
  logging: &log {driver: local, options: {max-size: "50m", max-file: "5"}}
  depends_on:
    migrate: {condition: service_completed_successfully}
    clickhouse: &engine {condition: service_healthy, restart: true}   # an engine that is made again: the roles stop before it and start after it
    postgres: *engine
x-disk: &disk ${BIGBROTR_DATA:?run bigbrotr init}/disk:/disk:ro   # an empty folder of the data disk: a role reads its free space there, and one that writes syncs the disk there
services:
  clickhouse:                       # v0.1
    image: clickhouse/clickhouse-server:26.8.73.10@sha256:9c1e…07b2
    hostname: clickhouse   # a name of the container itself, so a change of the network keeps it
    user: "${BIGBROTR_UID}:${BIGBROTR_GID}"
    mem_limit: ${BIGBROTR_MEM_CLICKHOUSE:?run bigbrotr config env}
    stop_grace_period: 2m           # a slow disk; a kill makes the next start read as after a crash
    ulimits: {nofile: {soft: 262144, hard: 262144}}
    security_opt: ["no-new-privileges:true"]
    volumes:
      - ${BIGBROTR_DATA:?run bigbrotr init}/clickhouse:/var/lib/clickhouse
      - ./deploy/clickhouse/config.d:/etc/clickhouse-server/config.d:ro
      - ./deploy/clickhouse/users.d:/etc/clickhouse-server/users.d:ro
    ports: ["127.0.0.1:${BIGBROTR_SQL_PORT:-8123}:8123"]   # SQL from this computer as reader (BI tools, mcp-clickhouse); every user reachable here needs its password
    healthcheck: {test: ["CMD", "wget", "--spider", "-q", "http://127.0.0.1:8123/ping"], interval: 5s, retries: 30}   # needs no user
    logging: *log
    restart: unless-stopped
  postgres:                         # v0.1
    image: postgres:18.7@sha256:41d7…c90e
    hostname: postgres
    user: "${BIGBROTR_UID}:${BIGBROTR_GID}"
    mem_limit: ${BIGBROTR_MEM_POSTGRES:?run bigbrotr config env}
    stop_grace_period: 2m
    security_opt: ["no-new-privileges:true"]
    environment: {POSTGRES_USER: bigbrotr, POSTGRES_PASSWORD_FILE: /run/secrets/pg_bigbrotr}
    secrets: [pg_bigbrotr]
    depends_on: {clickhouse: {condition: service_started}}   # both made again: this one too goes after the roles have stopped
    volumes: ["${BIGBROTR_DATA}/postgres:/var/lib/postgresql"]
    healthcheck: {test: ["CMD", "pg_isready", "-h", "127.0.0.1", "-p", "5432", "-U", "bigbrotr"], interval: 5s, retries: 30}   # over TCP
    logging: *log
    restart: unless-stopped
  migrate:                          # v0.1
    <<: *bb
    command: migrate
    secrets: [ch_admin, ch_collect, ch_census, ch_reader, ch_reader_public, pg_bigbrotr, pg_reader]   # creates missing users, sets every password
    volumes: [*disk]
    environment: {<<: *bbenv, BIGBROTR_DISK_DIR: /disk}
    restart: "no"
    depends_on: {clickhouse: {condition: service_healthy}, postgres: {condition: service_healthy}}
  collect:                          # v0.1
    <<: *bb
    hostname: collect
    command: collect
    mem_limit: ${BIGBROTR_MEM_COLLECT:?run bigbrotr config env}
    secrets: [ch_collect, pg_bigbrotr]
    volumes: [*disk]
    environment: {<<: *bbenv, BIGBROTR_DISK_DIR: /disk}
    ulimits: {nofile: {soft: 65536, hard: 65536}}
    healthcheck: {<<: *health, test: ["CMD", "bigbrotr", "health", "collect"]}
  census:                           # v0.3
    <<: *bb
    hostname: census
    command: census
    mem_limit: ${BIGBROTR_MEM_CENSUS:?run bigbrotr config env}
    secrets: [ch_census, pg_bigbrotr]
    volumes: [*disk]
    environment: {<<: *bbenv, BIGBROTR_DISK_DIR: /disk}
    healthcheck: {<<: *health, test: ["CMD", "bigbrotr", "health", "census"]}
  maintain:                         # v0.3
    <<: *bb
    hostname: maintain
    command: maintain
    mem_limit: ${BIGBROTR_MEM_MAINTAIN:?run bigbrotr config env}
    secrets: [ch_admin, pg_bigbrotr]
    volumes: [*disk]
    environment: {<<: *bbenv, BIGBROTR_DISK_DIR: /disk}
    healthcheck: {<<: *health, test: ["CMD", "bigbrotr", "health", "maintain"]}
  serve:                            # v0.6
    <<: *bb
    hostname: serve
    command: serve
    mem_limit: ${BIGBROTR_MEM_SERVE:?run bigbrotr config env}
    secrets: [ch_reader, ch_reader_public, pg_bigbrotr, serve_tokens, serve_cookie_key]
    environment: {<<: *bbenv, BIGBROTR_LISTEN: "0.0.0.0:7070", BIGBROTR_TOKENS_FILE: /run/secrets/serve_tokens,
                  BIGBROTR_HTTP_PORT: "${BIGBROTR_HTTP_PORT:-7070}",   # the port of the host, which status names
                  BIGBROTR_DISK_DIR: /disk,
                  BIGBROTR_IDENTITY_NPUB: "${BIGBROTR_IDENTITY_NPUB:-}",   # no identity key: empty
                  BIGBROTR_EDGE_SUBNET: "${BIGBROTR_EDGE_SUBNET:-172.31.255.0/28}",   # trust rule: security.md#public-mode
                  COMPOSE_PROFILES: "${COMPOSE_PROFILES:-}",   # its start warns of public mode without a proxy
                  BIGBROTR_SHOWN_CONFIG: /etc/bigbrotr/shown/bigbrotr.toml}   # every key: config.md#serve-shows
    volumes:
      - {type: bind, source: ./deploy/shown, target: /etc/bigbrotr/shown, read_only: true, bind: {create_host_path: false}}
      - *disk
    networks: [default, edge]
    ports: ["127.0.0.1:${BIGBROTR_HTTP_PORT:-7070}:7070"]   # this computer only
    healthcheck: {<<: *health, test: ["CMD", "bigbrotr", "health", "serve"]}
  tor:                              # v0.5
    image: dockurr/tor:0.4.9.18@sha256:71fee4a190be2506c81c43c756b1dadc4c8c33c02966685486532b37c6c23c16
    hostname: tor
    entrypoint: [tor, --allow-missing-torrc, --defaults-torrc, /nonexistent, -f, /nonexistent,
                 --SocksPort, "0.0.0.0:9050", --DataDirectory, /var/lib/tor, --Log, "notice stdout"]
    scale: 0                        # deploy/compose.yaml sets 1 when networks holds "tor"
    user: "${BIGBROTR_UID}:${BIGBROTR_GID}"
    mem_limit: 256m
    read_only: true
    tmpfs: ["/var/lib/tor:size=64m,uid=${BIGBROTR_UID},gid=${BIGBROTR_GID},mode=0700"]
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    healthcheck: {test: ["CMD", "nc", "-z", "127.0.0.1", "9050"], interval: 5s, retries: 30}   # that of the image needs its entrypoint
    restart: unless-stopped
  reader:                           # v0.3: stays up, so that ./bigbrotr has the answer of a read at once; it can only read
    <<: *bb
    hostname: reader
    command: wait
    mem_limit: 256m                 # for all reads that run at one time; six at once took 49 MB (measured)
    secrets: [ch_reader, pg_reader]
    volumes:
      - {type: bind, source: ./deploy/config, target: /etc/bigbrotr/install, read_only: true, bind: {create_host_path: false}}
      - *disk
    environment:
      <<: *bbenv
      BIGBROTR_DISK_DIR: /disk
      BIGBROTR_POSTGRES_URL: postgres://reader@postgres:5432/bigbrotr
      BIGBROTR_CONFIG: /etc/bigbrotr/install/bigbrotr.toml       # the copy that the last config env made
      BIGBROTR_IDENTITY_NPUB: "${BIGBROTR_IDENTITY_NPUB:-}"
    labels: {bigbrotr.made: "${BIGBROTR_GENERATED:-}"}           # ./bigbrotr uses it only while this is the last config env
  cli:                              # v0.3
    <<: *bb
    profiles: [cli]                 # only for: docker compose run --rm cli ..., a container for each command that writes
    init: true                      # Ctrl-C ends a question: the kernel gives the first process of a container no default for a signal
    volumes:                        # a missing file stops the container; the short form makes a folder of root in its place
      - .:/run/bigbrotr
      - {type: bind, source: ./bigbrotr.toml, target: /etc/bigbrotr/bigbrotr.toml, read_only: true, bind: {create_host_path: false}}
    working_dir: /run/bigbrotr      # writes deploy/, .env block, secrets/, compose.yaml, *.restored
    environment:
      <<: *bbenv
      BIGBROTR_DISK_DIR: "${BIGBROTR_DATA:?run bigbrotr init}"   # which it sees; a mount would make the folder of root before config env
      BIGBROTR_SECRETS_DIR: /run/bigbrotr/secrets   # every engine password, from secrets/ (#secrets)
      BIGBROTR_IDENTITY_NPUB: "${BIGBROTR_IDENTITY_NPUB:-}"      # no identity key: empty
      BIGBROTR_BACKUP_CREDENTIALS_FILE: /run/bigbrotr/secrets/backup_credentials
      BIGBROTR_NOTIFY_URL_FILE: /run/bigbrotr/secrets/notify_url         # a file that is not there: that target is off
      BIGBROTR_HEARTBEAT_URL_FILE: /run/bigbrotr/secrets/heartbeat_url
      LANG:                         # no value: that of the shell which runs ./bigbrotr, and none when it has none
      LC_ALL:
      LC_CTYPE:
      TERM:
      NO_COLOR:
      COLUMNS:
    restart: "no"
    depends_on: {}                  # works with the roles stopped, for restore
  prometheus:                       # v0.3, optional
    image: prom/prometheus:v3.5.0@sha256:e2f8…3b1d
    profiles: [observe]
    user: "${BIGBROTR_UID}:${BIGBROTR_GID}"
    mem_limit: 512m                 # start value
    security_opt: ["no-new-privileges:true"]
    volumes: ["./deploy/observe:/etc/prometheus:ro", "./local/observe:/etc/prometheus/local:ro",
              "${BIGBROTR_DATA}/prometheus:/prometheus"]
  proxy:                            # v0.6, optional
    image: caddy:2.11.9@sha256:0d3a…8c55
    profiles: [proxy]
    user: "${BIGBROTR_UID}:${BIGBROTR_GID}"
    mem_limit: 256m                 # start value; Caddy keeps its heap below it
    read_only: true
    tmpfs: ["/config:size=1m,uid=${BIGBROTR_UID},gid=${BIGBROTR_GID},mode=0700"]
    environment: {BIGBROTR_DOMAIN: "${BIGBROTR_DOMAIN:-}"}   # a new name makes the container again; never ":?": Compose reads every service, active or not
    networks: [edge]
    ports: ["80:80", "443:443"]
    cap_drop: [ALL]
    cap_add: [NET_BIND_SERVICE]
    security_opt: ["no-new-privileges:true"]
    volumes:                        # config env makes all three; a missing one stops the start, and no folder of root takes its place
      - {type: bind, source: ./deploy/caddy/Caddyfile, target: /etc/caddy/Caddyfile, read_only: true, bind: {create_host_path: false}}
      - {type: bind, source: ./local/caddy, target: /etc/caddy/local, read_only: true, bind: {create_host_path: false}}
      - {type: bind, source: "${BIGBROTR_DATA}/caddy", target: /data, bind: {create_host_path: false}}
    restart: unless-stopped
networks:
  default: &net                     # facts of the host from .env; a change makes the network again: #network
    enable_ipv6: ${BIGBROTR_IPV6:-true}
    driver_opts: {com.docker.network.driver.mtu: "${BIGBROTR_MTU:-1280}"}
  edge:                             # serve and proxy only; which addresses serve trusts: security.md#public-mode
    <<: *net
    ipam: {config: [{subnet: "${BIGBROTR_EDGE_SUBNET:-172.31.255.0/28}"}]}
secrets:
  ch_admin: {file: ./secrets/ch_admin}
  ch_collect: {file: ./secrets/ch_collect}
  ch_census: {file: ./secrets/ch_census}
  ch_reader: {file: ./secrets/ch_reader}
  ch_reader_public: {file: ./secrets/ch_reader_public}     # v0.6
  pg_bigbrotr: {file: ./secrets/pg_bigbrotr}
  pg_reader: {file: ./secrets/pg_reader}
  serve_tokens: {file: ./secrets/serve_tokens}             # v0.6
  serve_cookie_key: {file: ./secrets/serve_cookie_key}     # v0.6
```

The generated file adds only what depends on `bigbrotr.toml` and `.env`, other than the memory limits. Example for an installation that publishes NIP-66 and backs up to a second disk:

```yaml
# deploy/compose.yaml · generated by bigbrotr config env 0.6.0 · bigbrotr.toml 7c4e19a3 · .env 9a41c3d0 · do not edit
x-file: &file {type: bind, target: /etc/bigbrotr/bigbrotr.toml, read_only: true, bind: {create_host_path: false}}
services:
  clickhouse:
    cpus: 11.25                      # [resources] cores = "auto" on 16 cores
    volumes: [{type: bind, source: "/mnt/usb/bigbrotr-backups", target: "/backups", bind: {create_host_path: true}}]
  postgres:
    command: [postgres, -c, shared_buffers=32MB, -c, work_mem=1024kB, …]   # from its part of memory
  migrate:                           # reads the target: the backup before an upgrade (#upgrade)
    environment: {BIGBROTR_BACKUP_URL: "file:///mnt/usb/bigbrotr-backups",
                  BIGBROTR_FILE_OF_ROLE: "migrate:/etc/bigbrotr/bigbrotr.toml"}   # config.md#in-a-role
    volumes:
      - {<<: *file, source: ./deploy/roles/migrate.0c94e1b7a25d3f68.toml}
      - {type: bind, source: "/mnt/usb/bigbrotr-backups", target: "/backups", bind: {create_host_path: true}}
  collect:
    cpus: 3.75
    environment: {BIGBROTR_FILE_OF_ROLE: "collect:/etc/bigbrotr/bigbrotr.toml"}
    volumes: [{<<: *file, source: ./deploy/roles/collect.5be091c2d7a4e630.toml}]
  census:
    secrets: [identity_key]          # [census.publish] enabled = true
    environment: {BIGBROTR_FILE_OF_ROLE: "census:/etc/bigbrotr/bigbrotr.toml",
                  BIGBROTR_IDENTITY_KEY_FILE: /run/secrets/identity_key}
    volumes: [{<<: *file, source: ./deploy/roles/census.a81f3c5e09b7d264.toml}]
  maintain:
    environment: {BIGBROTR_BACKUP_URL: "file:///mnt/usb/bigbrotr-backups", BIGBROTR_INSTANCE: "bigbrotr",
                  BIGBROTR_FILE_OF_ROLE: "maintain:/etc/bigbrotr/bigbrotr.toml"}
    volumes:
      - {<<: *file, source: ./deploy/roles/maintain.63d7b0a9f1c2e845.toml}
      - {<<: *file, source: ./deploy/config, target: /etc/bigbrotr/install}   # what a backup copies
      - {type: bind, source: "/mnt/usb/bigbrotr-backups", target: "/backups", bind: {create_host_path: true}}
  reader:                            # what status needs of the install folder, which it does not see
    environment: {BIGBROTR_BACKUP_URL: "file:///mnt/usb/bigbrotr-backups", BIGBROTR_INSTANCE: "bigbrotr",
                  BIGBROTR_ROLES: "migrate:0c94e1b7… collect:5be091c2… census:a81f3c5e… maintain:63d7b0a9…"}   # each hash in full
  serve:                             # v0.6
    environment: {BIGBROTR_FILE_OF_ROLE: "serve:/etc/bigbrotr/bigbrotr.toml"}
    volumes: [{<<: *file, source: ./deploy/roles/serve.7a1d0e4b93c65f12.toml}]
  cli:
    environment: {BIGBROTR_BACKUP_URL: "file:///mnt/usb/bigbrotr-backups", BIGBROTR_INSTANCE: "bigbrotr"}
    volumes:                         # and a BIGBROTR_DATA outside the install folder at its own path (#outside-folder)
      - {type: bind, source: "/mnt/usb/bigbrotr-backups", target: "/backups", bind: {create_host_path: true}}
secrets:
  identity_key: {file: ./secrets/identity_key}    # paths are relative to the install folder
```

A role mounts one file of `deploy/roles/`, named with the hash of the role, in the long form with `create_host_path: false`: with a missing file Docker refuses to make the container (`bind source path does not exist`) and makes no folder of root with that name, which the short form does (measured, Docker 29.10.1 and Compose v5.8.1). The `cli` names no such mount, so `./bigbrotr config env` runs whatever file of a role is missing (measured: `docker compose run cli` ends 0 while the file of a role is missing); without `deploy/compose.yaml` itself no command of Compose runs ([When something goes wrong](#troubleshooting)). The mount of the backup folder has the long form too, with `create_host_path: true` in each service: a backup disk that is not mounted must not stop the archive. Docker then makes the missing folder as root, the services start and collect goes on. Only the backup fails (`Permission denied`), and maintain runs to send `BackupLate` (test: `generated::clickhouse_runs_on_the_generated_files`, which starts ClickHouse again with the folder away). With an `s3://` target `migrate` and `maintain` get the Compose secret `backup_credentials` instead of the mount. The values of the two lines of `.env` are written as YAML strings with each `$` doubled, so Compose passes them as they are (measured with a value that holds `$`, `"`, a space and `#`).

`config env` writes each limit into the `.env` block in bytes, because Compose reads the suffix `m` as MiB: `mem_limit: 2480m` becomes 2,600,468,480 B, 5% more than 2.48 GB (measured with `docker compose config`). The block above holds the limits for `memory = "11GB"` ([config.md#shares](config.md#shares)). `mem_limit: ${BIGBROTR_MEM_COLLECT:?…}` reads the byte value as it is (measured with `docker compose config`, Compose v5.8.1).

The `cli` service also passes the variables of the terminal of the person: `NO_COLOR`, `TERM`, `LANG`, `LC_ALL`, `LC_CTYPE` and `COLUMNS`, each named with no value in its `environment`, so Compose gives the container the value of the shell that runs `./bigbrotr`. So `NO_COLOR` holds through the wrapper, a locale that is not UTF-8 gives the ASCII marks, and the binary knows the width ([cli.md#output](cli.md#output)). 
The mount of `bigbrotr.toml` has the long form, so a command in a folder with no such file ends before a container starts (`bind source path does not exist`) and Docker makes no folder of root with its name (test: `deploy::stack::cli_service_terminal_and_config`).

Compose merges the files of `COMPOSE_FILE` deeply: a later file adds `environment` variables, `secrets` and `volumes` entries, and replaces single values such as `scale`. A YAML merge key (`<<`) inside one file is shallow, so each service writes its own `secrets` list in full and a service that adds a variable merges the shared ones with `<<: *bbenv`. Compose interpolates the variables of every service, also those of a profile that is off, so a required variable (`${VAR:?…}`) in the `proxy` service would stop every `docker compose` command, the `bigbrotr` wrapper included, on an installation without a domain. The `proxy` service therefore reads `${BIGBROTR_DOMAIN:-}`, and `config check` exits 2 when `COMPOSE_PROFILES` holds `proxy` and `BIGBROTR_DOMAIN` is empty.

The ClickHouse health check calls `/ping`, which needs no user, because `deploy/clickhouse/users.d` removes the passwordless `default` user. The one user without a password that remains, `canon_loader`, is accepted only from inside the ClickHouse container (its `networks` are `127.0.0.1` and `::1`): a login from the host port or from another container fails with `AUTHENTICATION_FAILED` ([Secrets](#secrets)). So the HTTP port can be published on `127.0.0.1`: every user reachable through it needs its password, and the port is a second wall, not the boundary ([security.md#public-mode](security.md#public-mode)). `bigbrotr sql` needs no published port (the `cli` service is on the Compose network); the port is for BI tools and the ClickHouse MCP server on the host ([api.md#mcp](api.md#mcp)). PostgreSQL publishes no port. The `edge` subnet is declared, not guessed; if it collides with a network of the host, the operator sets another one in the line `BIGBROTR_EDGE_SUBNET` of `.env`, which the network and serve both read. Which addresses of it serve trusts is one rule in [security.md#public-mode](security.md#public-mode).

<a id="network"></a>**The network.** collect and census dial both address families ([collect.md#dial-guard](collect.md#dial-guard)), so the `default` network has IPv6: with no subnet in the file, Docker 27 or newer takes a ULA `/64` from its own pool, which no other network of the host has, and NATs it to the address of the host (`ip6tables`, on by default from Docker 27). The engines get an address of that range too; the dial guard refuses every ULA address ([security.md#dial-guard](security.md#dial-guard)), so no relay URL reaches them over IPv6. Its MTU is 1280, the smallest MTU that IPv6 allows, so the packets of a container fit a host path below 1500 (a tunnel, PPPoE, a cloud network of 1460) with no setting. Two lines of `.env`, facts of the machine that `init` does not write, change the two keys: `BIGBROTR_MTU=1500` on a host whose whole path to the internet carries 1500, and `BIGBROTR_IPV6=false` on a host whose kernel or Docker has no IPv6. An empty line takes the default. Compose reads `BIGBROTR_IPV6` as a boolean (`true`, `false`, `yes`, `no`) at every command and refuses another word (`BIGBROTR_IPV6=0`: "invalid boolean"). It passes `BIGBROTR_MTU` as text, and Docker refuses at `docker compose up` an MTU that is not a number (`BIGBROTR_MTU=abc`: "failed to parse com.docker.network.driver.mtu value") and an MTU below 1280 on a network with IPv6 ("Cannot read IPv6 setup for bridge"). A new, changed or removed line is a change of your lines of `.env`, so it takes the steps of [config.md#reload](config.md#reload): `bigbrotr config check`, `bigbrotr config env`, then `docker compose up -d`, which makes the network again and restarts every container of the stack, so live sockets close for a few seconds. Compose v5.8.1 then connects the stopped containers without their service names (measured), so each service that another one calls has its name also as `hostname`, which Docker answers for as well. On a host with no IPv6 route the network keeps IPv6: the IPv6 attempt of a dial fails in about 1 s with `ENETUNREACH`, the IPv4 attempt starts after the 250 ms of RFC 8305, and the census counts those failures as a local fault ([census.md#canary](census.md#canary)); `BIGBROTR_IPV6=false` removes the 250 ms.

Measured on Docker 29.10.1 with Compose v5.8.1, on the development host, whose route to the internet is a tunnel of MTU 1280 (2026-12-22): on a network of MTU 1500, 6 of 6 relays that send full-size packets and do no path-MTU discovery never ended the TLS handshake (8 s timeout; the 6 relays of PR #2059); on a network of MTU 1280 each ended it in under 0.27 s, with a segment size of 1,228 bytes; the one address of an IPv6-only relay answered over the network with IPv6, and TLS ended in 0.49 s. The cost of 1280 on a path of 1500 is 0.6% to 1.3% more bytes on the wire (computed: IPv4 segments of 1,228 bytes in place of 1,448, +0.62% at the IP layer and +1.05% with the Ethernet frame; IPv6 segments of 1,208 in place of 1,428, +0.87% and +1.30%) and about 18% more packets. Traffic between two containers stays the same (4 GB in a median 1.36 s at MTU 1280 and 1.38 s at 1500, 8 and 9 runs), because the bridge passes large segments. In a Docker-in-Docker container, Docker 26.1.4 refuses the network ("could not find an available, non-overlapping IPv6 address pool among the defaults to assign to the network"), and with a fixed ULA subnet it writes no IPv6 NAT rule, so its containers reach no IPv6 address outside the host. With IPv6 turned off by `sysctl` there (a host with no IPv6 route), Docker 29.10.2 still makes the network, its container starts, and a TCP connect to an IPv6 address fails in 1.0 s with `ENETUNREACH` (4 of 4); a kernel started with `ipv6.disable=1` is not measured.

<a id="postgres-health"></a>The PostgreSQL health check asks over TCP, at `127.0.0.1` in the container, as the user `bigbrotr`. On a new data folder the entrypoint of the image first runs a server for its setup that listens on its socket only (`listen_addresses` empty), stops it, and then starts the real server. `pg_isready` on the socket passes on that first server, so `up --wait` can return before the real server listens, and `migrate`, which connects once, then fails with "PostgreSQL does not answer" (4 of 12 new stacks started 6 at a time, measured in PR #1699). Over TCP the check passes only on the real server, the one that stays: between the two servers nothing listens, and the check fails. It needs no published port and no password: `pg_isready` sends none, and it counts a server that asks for one as accepting. It names the user because without `-U` it logs in as the user of the container, which is no role, and the server logs a failed login at each try (as root, `FATAL: role "root" does not exist`, measured). Tests: `deploy::postgres::health_fails_on_the_init_server` holds the first server with an init script and runs the check through the start; `deploy::postgres::tcp_answers_right_after_up_wait` connects at once after `up --wait` on each of 6 stacks started together, whose first server an init script holds until Docker has checked it (the socket form fails each of the 6 connects, measured; with no hold it failed 21 of 48).

Measured with the pinned images (ClickHouse 26.8.59.11, `postgres:18`, Docker Compose v5.8.1): both engines start as the operator's uid on bind-mounted folders, ClickHouse with a read-only `users.d` that removes `default` (its entrypoint then skips its own user setup); the deep merge of `volumes`, `secrets` and `environment` from `deploy/compose.yaml`; `depends_on: {}` on `cli`; `scale: 0` on `tor`; `${BIGBROTR_DOMAIN:-}` with the `proxy` profile off; ClickHouse reads a new `users.d` within 2 s without a restart.

The `compose.yaml` at the root of the source repository is a different file: the development stack of the project (the two engines, fixed development passwords in environment values, engine ports on `127.0.0.1`), used by the tests and the gate. It is never attached to a release.

<a id="test-s3"></a>**The S3 server of the tests.** The development stack also has a service `s3`: SeaweedFS `chrislusf/seaweedfs:4.57`, pinned by digest (`sha256:ac75168c58bd25cb9a01ae7e41647373c53a20894ed5696f3aa2d17f12a29e6f`), started as `server -s3` with a tmpfs data folder, one test key in a config file, and a bucket made by the test fixture. It runs in the network of the service `clickhouse` (`network_mode: service:clickhouse`) and listens on port 18333, which `clickhouse` publishes on 127.0.0.1: so ClickHouse (the pieces) and a test on the host (the files of the binary) reach it at one address, `http://127.0.0.1:18333`, the `endpoint` of the test target. It has the profile `test`, so no other command starts it; the tests start it (`docker compose up -d --wait --no-recreate s3`) unless `BB_TEST_S3` names another server, and `tools/gate` starts it with the engines before its tests, so that no two test processes of a gate start it at the same time ([code.md#test-groups](code.md#test-groups)). After a recreate of `clickhouse` (a changed service, or the repair of [code.md#isolation](code.md#isolation)), `s3` keeps the network of the old container: it stays healthy, and neither ClickHouse nor the host reaches it (measured). So the tests first read its health URL from ClickHouse (`url('<endpoint>/healthz', RawBLOB)`, the body read: `count()` of it is 1 with no connection, measured), and when that fails they run the repair once, under a file lock that other test processes share: `docker compose up -d --wait --no-deps --force-recreate s3` (its data is in memory, and no test could reach it). With `BB_TEST_S3` set they only fail with that command. Each test writes under a folder named as its database. The collection `bb_backup` belongs to the whole server, and tests and gates that run at once share it: every test writes the same test values into it, and no test puts another content into it. A step that needs another content (a wrong secret, a stale key, a key that no `ALTER` removes) writes a collection of its own, `bb_backup_<its database>`, through the same product write, and drops it at its end, as it drops its database: a wrong secret in `bb_backup` made 19 of 135 `BACKUP`s of other tests fail with `403` (measured by the plan review of #1510). The test `clickhouse` also declares the disk `backups` as a folder of its data volume, so on the file system of the data: the test of that refusal uses it. It is used only by the tests of an `s3://` target ([#backup](#backup)): `docker compose up -d --wait --no-recreate clickhouse postgres` does not start it, and it is never in the release `compose.yaml`. The service joins the root file with the first issue that tests an `s3://` target. Why not MinIO: its images are no longer public (Docker Hub `minio/minio` refuses the pull and `quay.io/minio/minio` has no manifest, checked 2026-12-10). Why not the AWS Emulator (`github.com/aws/aws-emulator`, v1.0.1172, compared on 2026-12-10): it refuses a request body above 16 MiB with `413`, so a ClickHouse `BACKUP` with default settings fails (the 17,210,698 B `id.bin` of the test table went as one PUT; a 17 MiB single PUT got `413`, measured); its objects live in memory only, at most 1 GiB; it speaks HTTPS only, with a new certificate for `127.0.0.1` at each start; and it has no public image to pin. Checked with ClickHouse 26.8.59.11: a partition `BACKUP` to `S3(...)`, an increment with `base_backup` on it, and a `RESTORE` from the increment gave back every row (measured).

Release: v0.3 (v0.6 form shown)

<a id="tor-image"></a>**The `tor` image.** `dockurr/tor` 0.4.9.18 (Tor 0.4.9.18; amd64, arm64 and armv7 in one index), pinned by digest. Its own entrypoint writes `/etc/tor/torrc`, which a read-only root forbids, so the service runs `tor` directly with every setting on the command line and no torrc. Checked on 2026-12-10 with `docker run` and the settings above (uid 1000, read-only root, the tmpfs, no capabilities, `no-new-privileges`): Tor bootstrapped to 100% in about 20 s, a SOCKS5 greeting on port 9050 got `05 00`, a `CONNECT` by host name through it succeeded, and the container used 65.6 MiB (measured). Why an outside image: the Tor Project publishes none, and a Tor build of our own would add a second image to every release. The health check of the image asks the control port, which only its entrypoint opens, so with it the container never becomes healthy and `docker compose up -d --wait` fails; the service has its own, a connection to the SOCKS port, which Tor opens before it has a circuit (measured, 2026-12-23). The image follows the periodic dependency sweep. The v0.3 CI job runs the release Compose as a non-root host user ([Exit tests](#exit-tests)).

<a id="secrets"></a>
## Secrets

Secrets are files, never environment values that `docker inspect` shows, and never lines of `bigbrotr.toml` or `.env`.

How a role finds a secret. The engine passwords and the cookie key are files with fixed names in the folder `BIGBROTR_SECRETS_DIR` (default `/run/secrets`, where Compose mounts each secret file). The engine URLs of `compose.yaml` hold no password: a ClickHouse URL that names no user, and a PostgreSQL URL that names `bigbrotr` and no password, get their login from these files, and a URL that holds a login is used as it is (the development stack). A role reads `ch_<its ClickHouse user>` and `pg_bigbrotr` (serve also `ch_reader_public` and `serve_cookie_key`); `migrate` reads every `ch_*` file and `pg_reader`; the service `reader` reads `ch_reader` and `pg_reader`, because its PostgreSQL URL names the user `reader`. The keys, the tokens file, the backup credentials and the two alert targets have their own variables (`BIGBROTR_IDENTITY_KEY_FILE`, `BIGBROTR_PROBE_KEY_FILE`, `BIGBROTR_TOKENS_FILE`, `BIGBROTR_BACKUP_CREDENTIALS_FILE`, `BIGBROTR_NOTIFY_URL_FILE`, `BIGBROTR_HEARTBEAT_URL_FILE`), because a role must know whether it was given one. Every file follows the key file rules and the key format of [security.md#secrets](security.md#secrets).

<a id="cli-secrets"></a>The `cli` service is not a role: it reads the engine passwords from the install folder that it mounts, with `BIGBROTR_SECRETS_DIR=/run/bigbrotr/secrets`, and has none of them as a Compose secret. The backup credentials and the two alert targets it reads there too, each by its variable. It runs `restore`, whose user step is the one of `migrate`: it sets the password of each SQL user of the binary (`migrations::users::USERS`) from `ch_<user>` ([Restore](#restore) step 6), so it needs every `ch_*` file, and from v0.6 also `ch_reader_public`. A Compose secret whose file is missing stops `docker compose run` of its service before the binary starts (exit 1, `bind source path does not exist`), while a missing file of another service does not (measured with Docker Compose v5.8.1). As Compose secrets, the files would stop every `./bigbrotr` command when one is missing, also `config env` and `init --secrets`, which write a missing one. From the folder, a missing or unreadable file stops only the command that reads it, with exit 2 and the path: `restore` then says `secret file /run/bigbrotr/secrets/ch_census: missing` and changes no password. The folder gives the `cli` no more than it has: it mounts the install folder anyway, to write `secrets/`, and runs as the uid that owns the files. It logs in only as `admin` and `reader` ([What runs](#services)): the other passwords it only sets. The service `reader` is the opposite: `ch_reader` and `pg_reader` are its two Compose secrets, and it has no other file of the installation but the folder `deploy/config`, the copies of `bigbrotr.toml` and of your lines of `.env` ([The service `reader`](#reader-service)). Test: `deploy::cli::restore_sets_each_user_from_its_file`.


| Secret file | Read by | Written by | Keep a copy off the host? | From |
|---|---|---|---|---|
| `ch_admin` | migrate, maintain, cli; `config env` writes its SHA-256 into `deploy/clickhouse/users.d` | `init` | no: a new one takes effect after `config env` (ClickHouse reads the new `users.d` by itself) | v0.3 |
| `ch_collect`, `ch_census`, `ch_reader` | migrate (all), each role its own, cli (all: it logs in as `reader`, and `restore` sets each password) | `init` | no: `migrate` sets the password of each SQL user from its file at every start | v0.3 |
| `ch_reader_public` | migrate, serve (anonymous requests in `public` mode, from v0.6), cli (`restore` sets its password) | `init`, or `config env` when it is missing | no, as above | v0.3 |
| `pg_reader` | migrate, the service `reader` | `init`, or `config env` when it is missing | no: `migrate` makes the PostgreSQL user `reader` and sets its password at every start | v0.3 |
| `pg_bigbrotr` | every role | `init` | no, but a new one on an existing data folder needs one command (below) | v0.3 |
| `identity_key` | collect when `[collect] auth = "on"`; census when NIP-66 publishing is on (both from v0.5) | `init` (from v0.3); `key new identity`, `key import identity` | **yes**: it is the installation's name on the network; never in a backup | v0.3 |
| the key of `[census.publish] key_file` | census, in place of `identity_key`, while NIP-66 publishing is on. `key_file = "/run/secrets/<name>"` names the file `secrets/<name>`: `config env` refuses a path of another place, the name of another secret of this table and a file that is missing | the operator | yes: it is the name of the monitor that it signs for | v0.5 |
| `probe_key` | census, only when the write probe is on | `key new probe`, when the operator turns the probe on | yes, if relays allow-listed it | v0.5 |
| `serve_tokens` | serve; cli prints the login link from it | `init` (one `ops` token, from v0.6); the operator adds lines | no: a new token is a new line | v0.6 |
| `serve_cookie_key` | serve: the MAC key of the session cookie ([security.md#public-mode](security.md#public-mode)) | `init`, or `config env` when it is missing | no: a new key only ends the open cookies | v0.6 |
| `backup_credentials` | migrate (it looks for the backup before an upgrade), maintain, cli (S3 key id and secret, one line: `<key id> <secret>`) | the operator | it lives in the storage provider's account. ClickHouse also keeps it, in plain text, in the data folder ([Backup](#backup)): give this credential access to the backup bucket only | v0.3 |
| `notify_url`, `heartbeat_url` | maintain, each only when its file exists ([Monitoring](#monitoring)) | the operator, with an editor or from standard input | no: the receiver's account holds it | v0.3 |

A missing `ch_reader_public`, `pg_reader` or `serve_cookie_key` is written by `config env`, mode 0600: an upgrade can need it, and a new one loses nothing. A service that runs has the old file: after a new `ch_reader_public` or `serve_cookie_key`, `docker compose restart serve`, else anonymous requests get `503` (a new password) and the open cookies go on (a new key); after a new `pg_reader`, `docker compose up -d --force-recreate reader`, else PostgreSQL refuses the login of each read. Every other secret of `init` is an error of `config env` and `config check`, which names each missing file and `bigbrotr init --secrets`: Docker starts no service whose secret file is not there, and a new password of an engine that has data has more steps (below).

The file rule "owned by the running uid, mode 0400 or 0600" ([security.md#secrets](security.md#secrets)) holds under Compose by construction. Compose delivers each secret by bind-mounting the file into the container, and the `cli` sees the bind-mounted install folder, so the file keeps its host owner and mode. `init` runs as the operator's uid and writes `BIGBROTR_UID` and `BIGBROTR_GID` into `.env` (as root it gives the files to uid 65532 and writes that one: [Run as root](#root)); every BigBrotr service runs as `"${BIGBROTR_UID}:${BIGBROTR_GID}"`. So the role and the file owner are the same uid, the mode can be 0600, and the operator reads the files without `sudo`. A CI case runs the release Compose as a non-root host user with real secret files and checks that each role starts and reads its secret ([Exit tests](#exit-tests)).

**Engine passwords need no copy off the host.** On a new host `init` writes new ones and the new engines take them; `restore` runs the user step of `migrate` ([Restore](#restore)). On an existing data folder each password changes its own way, because each user lives in another place:

| User | Where it lives | A new password takes effect |
|---|---|---|
| ClickHouse `admin` | `deploy/clickhouse/users.d`, generated | `bigbrotr config env`: it writes the new SHA-256, and ClickHouse reads the file within seconds (measured: 2 s) |
| ClickHouse `collect`, `census`, `reader`, `reader_public` | SQL users that `migrate` creates | at the next start of `migrate` (`docker compose up -d`): its user step creates a missing user and sets each password from its file (`ALTER USER … IDENTIFIED WITH sha256_password BY …`, measured) |
| ClickHouse `canon_loader` | `deploy/clickhouse/users.d`, generated | it has no password: it reads only the relay map table and logs in only from inside the ClickHouse container ([security.md#secrets](security.md#secrets)) |
| PostgreSQL role `reader` | the data folder; `migrate` makes it, with the right to read every table and no right to write | at the next start of `migrate`, as the SQL users of ClickHouse; then `docker compose up -d --force-recreate reader` |
| PostgreSQL role `bigbrotr` | the data folder: `POSTGRES_PASSWORD_FILE` acts only when the image creates the database, so a new file alone changes nothing (measured: the old password still works) | the command below, over the local socket of the container, where the image's `pg_hba.conf` trusts local connections |

```
$ rm secrets/pg_bigbrotr
$ ./bigbrotr init --secrets                                # writes the missing pg_bigbrotr, mode 0600
$ docker compose up -d --force-recreate postgres          # the container sees the new file
$ docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -v ON_ERROR_STOP=1 <<'EOF'
\set pw `cat /run/secrets/pg_bigbrotr`
ALTER ROLE bigbrotr PASSWORD :'pw';
EOF
$ docker compose up -d --force-recreate                    # every role reads the new file
```

The password never appears in a command argument: `psql` reads the file inside the container (measured on `postgres:18`: after the command the new password logs in over TCP and the old one is refused). A recreate is needed because Compose bind-mounts the file, and a new file is a new inode that a running container does not see. `init --secrets` runs in the `cli` service while `pg_bigbrotr` is missing, because the `cli` reads the engine passwords from `secrets/` and has none of them as a Compose secret ([above](#cli-secrets)).

The keys are different: without the same `identity_key`, the installation has a new name on every relay, and its NIP-66 events come from another author. `init`, `key new` and `doctor` say which files to copy off the host.

**A new content of a secret file is not a change of the configuration.** The hash of a role holds the content of no secret file, so `status` says `applied` before and after ([config.md#reload](config.md#reload)), and the one way makes no container again for it. The service that reads the file is made again by name, `docker compose up -d --force-recreate <service>`: the engine passwords have the steps above, and `key new` and `key import` print the line for a key ([cli.md#key](cli.md#key)). A secret file that is added or removed is a change of the list, and the one way applies it.

Release: v0.3 (engine secrets, backup credentials, alert targets, the `identity_key`), v0.5 (the `probe_key`), v0.6 (serve tokens, `ch_reader_public`, `serve_cookie_key`)

<a id="compose-override"></a>
### Your own changes

Your changes go into two places that no command writes:

- `compose.override.yaml`, for Compose settings: another published address for serve (the port binding is not a security boundary, [security.md#public-mode](security.md#public-mode)), a CPU limit, a disk for an import or an export (`services: {cli: {volumes: ["/mnt/big:/mnt/big"]}}`, [cli.md#import](cli.md#import)). `config env` adds it to `COMPOSE_FILE` when it exists.
- `local/`, for files that the generated configuration includes: your own Prometheus rules in `local/observe/rules/`, your own Caddy directives in `local/caddy/`.

A key that needs a secret needs no hand edit of Compose: `config env` adds the secret to the right service in `deploy/compose.yaml`. When the file is missing, `config check` names it and the command that makes it (exit 2): for example `bigbrotr key new probe` when `[census] write_probe = true`.

Release: v0.3

<a id="data-folder"></a>
## Where the data lives

All data of an installation lives under one folder, `BIGBROTR_DATA` in `.env`, as bind mounts: `clickhouse/`, `postgres/`, and for the optional add-ons `prometheus/` and `caddy/` (certificates). The default is `./data` inside the install folder; `init --data <dir>` puts it elsewhere, for example on a large data disk while the system disk stays small. `init` creates the folder with `clickhouse/` and `postgres/` (mode 0700) owned by the operator, measures that file system, and prints its device, type and free space in the summary. It is never a question: the default works, and the flag is for a host with a separate data disk.

**Every bind folder exists before Compose starts.** Docker creates a missing bind source as root, and a service that runs as the operator's uid then cannot write into it (measured: ClickHouse as uid 1000 on such a folder cannot start). So `config env` creates, owned by `BIGBROTR_UID` and `BIGBROTR_GID`, every bind source that the Compose files name under `BIGBROTR_DATA` (`clickhouse/`, `postgres/`, `disk/`, and `prometheus/` and `caddy/` when their profile is on) and the folder of a `file://` backup target, before the next `docker compose up -d`. This covers a new data folder of a rollback, a profile turned on later, and a backup disk mounted later. `config check` refuses (exit 2) a bind source that exists and is not owned by `BIGBROTR_UID`, and `doctor` has a problem for each beside its other checks. Both print the `chown` command that fixes it, and before it, for a folder of uid 0, the question `is its disk mounted?`: Docker makes that folder too when the backup disk is away. With the profile `observe` on, `config env` also creates the folder `local/observe` when it is missing, because `prometheus` mounts it, and with the profile `proxy` on the folder `local/caddy`; it writes nothing into them.

<a id="disk-folder"></a>**The folder `disk/` is empty and stays empty.** collect, census, maintain, serve, `migrate` and the `reader` mount it read-only at `/disk` (`BIGBROTR_DISK_DIR`). All but the first two and `migrate` ask the file system under it for its free space; those that write rows make their one sync of the disk through it ([flow.md#one-sync](flow.md#one-sync)). The `cli` asks the data folder itself, which it sees: its first run in a folder is the `config env` that makes the data folder, and a mount would have made that folder for root before it. So the free space of the data disk is read by the program that names it, also when ClickHouse and PostgreSQL cannot write any more ([flow.md#alerts](flow.md#alerts)), and none of them sees a file of an engine.

<a id="outside-folder"></a>**A folder outside the install folder.** `./bigbrotr` runs in a container, which sees the install folder and what Compose mounts. So `deploy/compose.yaml` mounts a `BIGBROTR_DATA` that lies elsewhere into the `cli` at its own path, and the folder of a `file://` target at `/backups`, as into the other services. The run of `config env` that first writes such a mount does not have it yet, and a folder that it made would go with its container. So this run makes no such folder. It names each one as not mounted, prints the command that makes them on the host before `docker compose up -d` (`sudo install -d -m 700 -o <uid> -g <gid> <folder>…`; a folder that is there keeps its content), and exits 0, because its files are written. From the next command on, `config env` and `config check` read the owner of the folder. They read the owner of a `file://` folder at `/backups`, and only when the `deploy/compose.yaml` that is there names that folder as the source: after a change of the target, `/backups` is still the earlier one (test: `generated::the_cli_reads_the_owner_at_the_mount_of_the_target`). When the command for the host was left out, Docker makes the mounted folder as root. A `file://` folder is then refused with the `chown` command. In a `BIGBROTR_DATA` of root `config env` cannot make `clickhouse/` and `postgres/`: it ends with exit 1 and prints the command for the host again. Test: `generated::config_env_runs_in_the_cli`.

Two kinds of data folder get no mount in the `cli`. The services use them as any other, because Docker finds them on the host; `config env` and `config check` name them as not mounted on each run and read neither their owner nor their free space, and the command for the host can run again at any time. Test: `generated::the_cli_names_a_folder_that_it_has_not`.

- A `BIGBROTR_DATA` at or below `/run/bigbrotr` or `/backups`: there the container has the install folder (a host empties `/run` at each start, so no data folder is there) and the backup target, so a mount below them would leave an empty folder of root in one of the two, and a mount at one of them would hide it.
- A folder behind a link that leaves the install folder, also through a second link, for example `./data` as a link to `/mnt/big`: the container cannot follow it. `BIGBROTR_DATA=/mnt/big` names the same folder and gives it its mount. Links that lead in a circle, or more than the 40 that Linux follows, name no folder: `config env` and `config check` refuse them with exit 2 (test: `config_env::config_env_follows_as_many_links_as_linux`).

Rules:

- Nothing of the installation lives under `/var/lib/docker`: no named volume. So the disk guard measures the disk that holds the record, and a copy of the folder is a copy of the installation, with one secret in it: the credential of an `s3://` backup target, which ClickHouse stores in `clickhouse/named_collections/` ([Backup](#backup)).
- The data folder is never edited by hand while the stack runs. To move it: [Move the data to another disk](#move-clickhouse).
- `clickhouse/`, `postgres/` and `disk/` are on the file system of the data folder, with no other disk mounted below it: the guards come from the size of the disk of ClickHouse, and each reader compares them with the free space of this folder ([flow.md#disk](flow.md#disk)).
- The backup target is on another file system ([Backup](#backup)).

Release: v0.3

<a id="system-logs"></a>
### The system logs of ClickHouse

ClickHouse writes its own history into tables of its database `system`. They are in the data folder, on the disk that the disk guards watch ([Disk thresholds](#disk-thresholds)). With the settings of the image, 22 such logs are on and 17 of them have no TTL (measured on 26.8.59.11): on the staging stack, after a few days of a small soak, `text_log` held 901 MiB, `query_log` 281 MiB, `processors_profile_log` 261 MiB and `trace_log` 76 MiB, and on a server with more queries the same settings reached 78 GiB and kept its disk busy with their writes and merges (2026-12-18). So the release configuration holds one file, `logs.xml` in `deploy/clickhouse/config.d`: the two logs that the product reads keep their rows for 14 days, every other log is off, and the server log files are bounded.

| Log | Who reads it | TTL |
|---|---|---|
| `query_log` | maintain, for the inserts that failed on memory ([config.md#search-guard](config.md#search-guard)); the check of a run that no insert was rejected since `RUN_START` ([../EXIT.md#runs](../EXIT.md#runs)); the operator, for what ran, for how long and with how much memory | `event_time + INTERVAL 14 DAY DELETE` |
| `part_log` | maintain, for the guard of the text index ([config.md#search-guard](config.md#search-guard)); the restore drills of v0.3 and v1.0, for the rows that a merge collapsed since the restore ([../EXIT.md](../EXIT.md)) | `event_time + INTERVAL 14 DAY DELETE` |

- **14 days (start value), on the time of the row.** The longest window that a reader asks for is 7 days, and it is read after its end: the check of the 7-day run of v1.0 counts the rejected inserts since `RUN_START` when the 604,800 s have passed, so with a TTL of 7 days the first rows of the run would be gone before the check reads them. 14 days leave 7 days for the checks of that run. The TTL is on `event_time`, not on `event_date`: a row leaves 14 days after its own time, so a read of the last 14 days finds every row, also while a merge removes older ones (`release_clickhouse_keeps_two_logs_with_a_ttl`, its case `the_ttl_keeps_the_last_14_days_under_reads`; a TTL on the day removes a row up to one day early).
- **One short row per query.** The profile `default` of `users.xml` sets `log_queries_min_type = 'QUERY_FINISH'` and `log_queries_cut_to_length = 2000`: `query_log` gets one row when a query ends or fails, none when it starts, with at most the first 2,000 bytes of its text. With the settings of the image it held two rows per query and up to 100,000 bytes of text in each: on staging it grew 1.75 GiB in 2.6 h of a fresh collection, 1.40 GiB of it the keys in the text of reads by id (2026-12-23), so 14 days would be about 220 GiB (computed). A rejected insert keeps its row: a failure while the query runs is `ExceptionWhileProcessing`, and one before it runs is `ExceptionBeforeStart`; both come after `QUERY_FINISH` in the order of that setting (`release_clickhouse_keeps_two_logs_with_a_ttl`, its case `query_log_has_one_short_row_per_query`). What a query of a crash was doing is not in the table: a server that dies writes no row for the queries that ran.
- **Off:** `aggregated_zookeeper_log`, `asynchronous_insert_log`, `asynchronous_metric_log`, `background_schedule_pool_log`, `backup_log`, `blob_storage_log`, `crash_log`, `delta_lake_metadata_log`, `error_log`, `iceberg_metadata_log`, `metric_log`, `opentelemetry_span_log`, `processors_profile_log`, `query_metric_log`, `query_thread_log`, `query_views_log`, `s3queue_log`, `text_log`, `trace_log`, `zookeeper_connection_log`. No feature, `doctor`, `status` or run script reads one of them: the state they would show is read from tables that ClickHouse keeps in memory (`system.backups`, `system.errors`, `system.metrics`, `system.events`). A log that a later feature reads is turned on in the same change, with a TTL.
- **The server log is bounded.** ClickHouse writes its text log to two files of its container, `clickhouse-server.log` and `clickhouse-server.err.log` (the errors), outside the data folder, so no disk guard counts them. With the settings of the image they are at level `trace` and each keeps up to 10 old files of 1,000 MB: the shared test server held 3 GB of them after 23 hours (measured on 26.8.59.11). So `logs.xml` also holds `<logger><level>information</level><size>100M</size><count>3</count></logger>`: each file is at most 100 MB with 3 old files, at most 800 MB for the two. At level `information` a start writes about 30 KB, and 400 queries with a merge 0.3 KB more (measured). The copy of the text log in the table `text_log` is off (above).
- **No role reads a log.** The grants of `collect` on `system` name no log table, and `census` and `reader` have no grant on `system` ([data.md#writer-stopped](data.md#writer-stopped)): the logs are for `admin` only, and the logs that are off take nothing from a role (`release_roles_read_no_system_log`).
- **A data folder that an older start made.** ClickHouse does not change the table of a log that exists. At its first write after the start with a new `logs.xml` it renames a table whose definition differs to `<name>_0` and makes a new one, and it leaves the table of a log that is now off as it is; both take no further row, and a start with the same file renames nothing (measured on 26.8.59.11, `release_clickhouse_bounds_the_logs_of_an_older_start`). A table that is left behind with a TTL still removes its rows by that TTL (measured). Every log of a release has a TTL from the first release, so an upgrade that changes this file leaves no table that grows and none that keeps its rows past its TTL. Only a data folder older than this file (a staging volume of v0.2) holds log tables without a TTL: they stay as they are until `DROP TABLE system.<name>`, which ClickHouse allows at any time.

The staging stack has the file that `config env` writes, as every installation has ([Staging](#staging)). Tests, on a ClickHouse with the generated `config.d`: `release_clickhouse_keeps_two_logs_with_a_ttl` (after `SYSTEM FLUSH LOGS`, which makes the table of every log that is on, `system` holds the two tables, each with the TTL, and no other log table), `release_clickhouse_bounds_the_logs_of_an_older_start`, whose case `server_log_is_bounded` reads the `logger` values as ClickHouse reads its configuration and finds no line below `information` in the server log, where the settings of the image write `trace` lines, and `release_roles_read_no_system_log`.

Release: v0.3

<a id="static-binary"></a>
## The static binary

<a id="wrapper"></a>**The wrapper.** `config env` writes `./bigbrotr` into the install folder (mode 0755; `init` runs `config env`): a shell script (`crates/bigbrotr/src/deploy/bigbrotr.sh`) that needs `sh`, the core utilities and `docker`, so every command of [cli.md](cli.md) works with no binary on the host, from any folder (cron and a systemd timer call it by its path) and through a link in `/usr/local/bin`, and prints nothing but the answer.

A new container for each command costs 1.3 to 2.3 s, and 3 to 6 s on a host with load (measured, Docker 29.10.1 and Compose v5.8.1); `docker exec` in one that runs costs 0.1 s. So the wrapper decides where a command runs, by one list that the binary gives (`caller::OWN`), which `config env` writes into it:

| The command | Where it runs |
|---|---|
| `status`, `sql`, `query`, `event`, `author`, `kinds`, `stats`, `rank`, `coverage`, `meta`, `relay list`, `relay show`, `relay normalize`, `schema`, `completions`; `health`; `--version` and the `--help` of every command; a word that is no command, which has its error at once | the service `reader`, by `docker exec` |
| a command of the list: it writes, or it needs a secret of `admin` or a file of the install folder (`config check` reads your edit) | a container of its own, `docker compose run --rm cli` |
| one of the first row with `-c`, `--out` or `--watch`, and `rank --from` | a container of its own: it needs a file, runs until Ctrl-C, or reads the whole graph into its memory, `memory` / 16 at most, more than `reader` has |
| one of the first row while `reader` does not run, or while a file that `config env` reads or wrote is another one now (`sha256sum -c deploy/made`, and the presence of the files that count by their name) | a container of its own, which sees the install folder as it is now |

A wrong choice for the service `reader` writes nothing, because that service cannot.

**What the wrapper started ends with it.** Ctrl-C, a `kill` and a terminal that closes end the command with exit 130, 143 and 129. For a container of its own the wrapper sends SIGINT, waits for the end of the command, at most 120 s (ClickHouse needs up to 97 s to cancel a backup, measured), and removes that container by its full name, `<project>-cli-run-<pid>-<time>`, and nothing else. A read in the service `reader` gets no terminal: with one, the program in the container does not see that its caller is gone, and runs on (measured). It gets a stdin that is open as long as the wrapper is there, and ends when that closes, so also after `kill -9` of the wrapper and of all that it started; ClickHouse ends its statement with it. One read lasts 3,600 s at most, the longest that a statement of `reader` can ask for. The wrapper gives the terminal by variables: which streams are one, its width and its locale. For `doctor` it gives the version of the Compose plugin too, which no container sees. So a pipe gets the pipe form and a terminal the marks, the colours and the width of [cli.md#output](cli.md#output), as with a terminal of its own.

A path argument is a path inside the install folder, the backup target, or a folder that the operator mounts into the service `cli`: it sees nothing else ([cli.md#rules](cli.md#rules)). A printed command has the name that the person typed ([cli.md#grammar](cli.md#grammar)). Tests: `deploy::wrapper_from_any_folder` (a call by path from `/`, a call through a link, and a pipe: each prints the answer of the binary and nothing before it), `caller::each_command_has_its_place`, `cli::reads_at_once` (no container for a read; no read goes on after a kill; its case `printed_commands_run_as_printed`), `cli::containers_of_their_own` (none left after a kill or a closed terminal; a container with a near name stays; a question on a terminal).

<a id="reader-service"></a>**The service `reader`.** It stays up and runs `bigbrotr wait`, which does nothing until SIGTERM. What it has is what a read needs and no more: the password of the ClickHouse user `reader`, which is read-only; the password of the PostgreSQL user `reader`, which reads every table, starts each transaction read-only and has no right to write; and the folder `deploy/config` with the copies of `bigbrotr.toml` and of your lines of `.env`, read-only. It has no other secret, no published port, and the read-only root and no capabilities of each BigBrotr container ([Container hardening](#hardening)). Two reads run at one time (start value) and the others wait for their turn, at most 10 s: without it 20 reads that began at once ended a PostgreSQL with 110 MiB, and ClickHouse refused some of 6 (measured). `mem_limit` is 256 MiB for all reads that run at one time, outside `memory` ([config.md#shares](config.md#shares)): at rest it used 6 MB, and at most 49 MB with three answers of `sql` of 250 MB each and three `status` at one time (measured): an answer goes through it row by row. One row of more than about 20 MB does not fit: Docker ends that read alone, with exit 137, and the wrapper gives the command that runs it in a container of its own. Its label `bigbrotr.made` is the line `BIGBROTR_GENERATED` of `.env`: `config env` changes it, so the next `docker compose up -d` makes the container again, and until then the wrapper sees that the container is older than the files. It depends on `migrate` as the roles do, and no role depends on it: when it stops, each read takes a container of its own and is slower. Why a service of its own and not `cli`: `cli` mounts the install folder with every secret and writes there, and `docker compose run` needs it as it is. Tests: `cli::reads_at_once` (its case `the_reader_cannot_write`), `cli::containers_of_their_own` (its case `an_edit_ends_the_reader`).

**The binary.**

Each release also attaches the static binary (`bigbrotr-<version>-x86_64-linux-musl.tar.gz`, from v0.6 also `bigbrotr-<version>-aarch64-linux-musl.tar.gz`). It is the program of the image: `release-attachments` copies it out of the image of that machine. Its supported use is the CLI outside Compose: `config check` of a file before an install, `relay normalize`, `schema json`. Running the roles under systemd with engines the user already runs is a later row with a trigger ("a user cannot run Compose", [ROADMAP.md](../../ROADMAP.md)), because every operator path of this file (backup, restore, upgrade, alerts, the disk guard) would be written and tested twice.

Release: v0.3

<a id="platforms"></a>
## Platforms

| System | Compose | Use | From |
|---|---|---|---|
| Linux x86_64 | yes, tested in CI | server, mini PC, VPS | v0.3 |
| Linux aarch64 | yes, tested in CI | Raspberry Pi 5 with SSD, arm VPS, Ampere server | v0.6 |
| macOS (Apple Silicon), Windows (WSL2) | the arm64 or amd64 image in Docker Desktop or Colima | try and develop, not for 24-hour use | v0.6 (arm64 image) |

Supported means built and tested in CI on each push, with an image in the release. The load tests and the tests of the workspace run on amd64 only. The image is `ghcr.io/bigbrotr/bigbrotr:<version>`, from v0.6 one name for both machines, for every role and the CLI: Docker takes the image of the machine that it runs on, and the digest in `compose.yaml` is that of the pair.

The `Dockerfile` builds for the machine that it runs on, so each image is built on a hosted runner of its kind, with no emulation. Before a job hands its image over, the image refuses a relay on loopback ([collect.md#dial-guard](collect.md#dial-guard)); on arm64 a push run also makes a whole installation of the build with ClickHouse 26.8 and PostgreSQL 18 (`crates/bigbrotr/tests/deploy/install-check`: the binary is static and of this machine, `init --yes`, every role runs, `doctor` passes, `/healthz` of serve answers 200), as the release tests do on amd64. Then one job joins the two images that passed (`release-index`), and publishes that pair by its digest (`release-publish`). The engines, `tor` and the base of the build are pinned by a digest that holds both machines.

The data folder needs an SSD ([config.md#defaults](config.md#defaults)). An HDD is not supported: on an HDD the product loses nothing, but live lag, the write chain and merges are not held, and `init` and `doctor --probe` name the HDD, or a disk as slow as one, as the usual cause of slowness ([#host-probe](#host-probe)).

Release: v0.3, v0.6 (arm64)

Open: ClickHouse 26.8 on a Raspberry Pi 5. The hosted runner has another arm64 processor, so its job does not answer this; a user with the board does.

<a id="host-probe"></a>
## The probe of the host

`init` and `bigbrotr doctor --probe` measure the host with one probe and print one result: whether its disk, its processor and its memory carry the configured relays. The probe needs no engine. It takes 2 s on a good or a busy disk, less on a fast one, and at most 10 s (start values). `doctor` without `--probe` writes nothing and says nothing of the speed.

| Part | What is measured | What the relays need |
|---|---|---|
| disk | synced writes a second: 4 KiB at one place of a file, each with an fsync, one after the other; their count over the sum of their times | 200 (start value), for every list of relays: PostgreSQL syncs each commit, and where one call does not cover an epoch ClickHouse syncs each file of its parts, so an epoch of 10 rows costs almost as much as one of 100,000 ([flow.md#one-sync](flow.md#one-sync)) |
| processor | signature checks a second of one core: the fastest of 64 batches of 16, so neither the load of the host nor the limit of a container makes a fast core slow | one check for each new event: the events a day of the relays ÷ 86,400, and `bandwidth` ÷ 2,500 B from history. Collect has a quarter of `cores` for it ([config.md#cores](config.md#cores)). The default relays bring at most 2,035 a second |
| memory | the total and the available memory | the computed need of the relays ([config.md#shares](config.md#shares)), and that of the text index where it is more ([config.md#search-cost](config.md#search-cost)) |

The rate in bytes is not measured: live makes PostgreSQL write about 2 MB a second at the most ([what the disk writes](#disk-writes)), and history brings at most `bandwidth`. The network is not measured either: the result says so in `not_measured`, with every part that this run could not measure and its reason.

<a id="disk-class"></a>**An HDD, or a busy SSD.** The measured speed decides, never the kernel flag `queue/rotational`, which Linux sets on every virtio-blk disk. An HDD of 7,200 turns a minute gives at most 120 synced writes a second, one a turn; the HDD profile of the load test gives at most 75 ([flow.md#load-test](flow.md#load-test), "Small machine"); a small SSD gives about 1,000 (one 4 KiB fsync has a p50 of 1.01 ms, measured, [flow.md#epoch](flow.md#epoch)). So 200 is 1.7 times what an HDD can do and a fifth of what a small SSD does. A median would not do: the HDD profile lets 6 writes in 7 pass at the speed of the host. The file system of the data folder counts too: on ext4 and XFS an epoch waits for one sync of the disk, on any other (ZFS, btrfs, a network folder, Docker Desktop) for a sync of each insert, about a hundred ([flow.md#one-sync](flow.md#one-sync)). `bigbrotr doctor` says which one runs.

The other limit is the load: on a host where other programs hold the disk, one fsync of an SSD can take more than 10 s (measured). A disk under 200 is therefore called as slow as an HDD only when the probe saw no sign of a faster one:

| `state` | When | What `init` and `doctor` say |
|---|---|---|
| `ok` | 200 synced writes a second or more | the number; and the longest write, from 1 s on |
| `busy` | under 200, and the disk gave 200 a second in its best half second, or did 200 operations a second for other programs meanwhile (the counters of the whole disk in `/sys`) | the disk is slow now, and what else used it; measure again when the other programs are quiet; a disk that stays this slow is as slow as an HDD, which is not supported |
| `too_slow` | under 200 and neither | it is an HDD or as slow as one: an HDD is not supported, and a disk this slow is the usual cause of slowness; on an SSD: `init --data <dir>`, or [move the data](#move-clickhouse) |

After 2 s the probe ends as soon as the disk is `ok` or `busy`: on a disk that others use, more writes would only load it more, and never more than one of them waits at a time. Only a disk with no sign of a faster one is measured for up to 10 s, so a loaded one has the time for a calm half second. A write that does not end is counted with the time that it has had; when none ends, the disk has no number and its line says why. A file system for which Linux names no one disk, as btrfs, ZFS or one of the network, has no counters: its own best half second decides. An HDD that reads one large file for another program can do 200 operations a second too: it is `busy` until that program is quiet. In an installation that runs, the engines are such other programs.

**A warning, never more.** Each part that falls short is one warning with its numbers: `init` writes the same files with it and without it, and `doctor` exits 0 (3 with `--strict`). A slow processor makes history take longer, live comes first. The memory of `init` has the narrower answers of [config.md#detection](config.md#detection). `init` also prints the most relays that the machine carries with the defaults, all of them live and with the text index, and the `memory` for them; a machine whose disk is `too_slow` carries none that are supported.

**What it writes.** One file of 4 KiB, `.bigbrotr-probe`, in the data folder that it judges, or, before that folder is there, in the nearest one above it, which is on the same disk. A folder that is a link is measured where the link leads. The file goes at the end, at Ctrl-C (exit 130) and at SIGTERM; after a kill or a closed terminal the next probe removes it. A probe holds a lock on the folder, because two at once would each see half of the disk: the second says that another one runs. A folder that the probe cannot write (another owner, a full disk, a link to nowhere) has no number, and a warning with its reason and the way forward. The commands run in a container that has the install folder and what is in it; for a data folder in another place the way forward is the command that mounts it: `docker compose run --rm -v <dir>:<dir> cli doctor --probe`.

Tests: `probe::names_a_slow_disk` (each limit on both sides, the HDD profile, one stall), `probe::ends_in_its_time`, `probe::leaves_the_folder_as_it_was`, `probe::folders_that_cannot_be_measured`, `probe::two_probes_at_once`, `probe::a_stop_leaves_nothing` (Ctrl-C, SIGTERM, a kill), `probe::warns_for_each_part`, `init::names_a_slow_disk`, `cli::doctor_probes_the_host`.

Release: v0.3

<a id="sizing"></a>
## Sizing

Disk, memory and traffic follow from the answers of `init` ([cli.md#init](cli.md#init)): which relays, what to store, how far back. The inputs come from the header of the shipped `config/seeds.txt`, measured on the staging instance at each refresh ([census.md#seeds](census.md#seeds)): the network rate (new events a day), the bytes per kind, and for each line the cumulative event share and the mean relays per event of the first N lines. `init` and `config check` print the arithmetic below with those values, never with a constant. For `seeds:N` they scale the network rate by the event share of the first N lines and take r from the same line. For a relay URL that is not in the seed list there is no rate: the estimate says "unknown until 24 h of collection", and `status` prints it then. The numbers in this section use the test corpus values and a network rate of 3 M new events a day; the seed list of 2026-12-25 measured 8.46 M on 6 h of staging, 835 B per event at the default answers, and 31.7% of the events at 20 lines.

**Bytes per kind group.** The estimate is built per kind group, not per level, because the content bytes are not spread evenly. The coefficients are those of [data.md#kind-groups](data.md#kind-groups). The `encrypted` group is the list of [config.md#encrypted](config.md#encrypted): 9.8% of events, 43.5% of the raw content bytes and 59.5% of the compressed content (measured, test corpus buckets 00 and 01).

| Part of a stored event | Bytes per received event | Source |
|---|---|---|
| The event without content (id, pubkey, `created_at`, kind, tags, signature: a `lean` body) | about 169 B | estimate from the measured columns of the whole test corpus |
| Content of the `encrypted` group | about 165 B | the whole list holds 59.5% of the content column (278 B per event, measured); test corpus bucket 00, Parquet ZSTD(6) as a proxy within 8% of ClickHouse ([data.md#kind-groups](data.md#kind-groups)) |
| Content of every other kind | about 113 B | the same study: 40.5% of 278 B |
| `full` body, all three parts | 447 B | measured, whole test corpus, after compaction; test corpus content is short (539 B raw mean), newer data is larger |
| `meta` body | about 42 B | estimate: the measured id, pubkey, time and kind columns |
| Sightings, at r relays per event | 5.38 B per row measured (times in seconds); about 6.9 B with millisecond live times; 67 B per event at r = 9.69 | measured, whole test corpus; +1.53 B per row measured on the live staging record ([data.md#codecs](data.md#codecs)) |
| r, relays per event | 9.69 on the whole test corpus with aliases mapped to their relay | measured; 23.08 per address |
| Locators and statistics tables | 117 B at `full` and `lean` (`id_index` 16.3 B and `tags` 37 B measured; the rest estimate from 5.3 GB + 5.4 GB on 167.4 M events); 80 B at `meta` (of the tags only the `d` of an addressable event) | measured and estimate |
| Other record (sessions, relays, checks) | 15 B | estimate |
| One copy on the wire (live JSON) | 2,500 B | estimate from samples (1,477 to 3,056 B) |

<a id="request-bytes"></a>**The requests.** `init` and the advice of `config check` keep the deletion and vanish requests (kinds 5 and 62) at `full` whatever the level of the other kinds is ([config.md#requests-whole](config.md#requests-whole)). Deletion requests are 3.94% of the events (6,601,220 of the whole test corpus, 200 vanish requests beside them). 30% of them have a content, 8.6 B in the mean and 0.4 B after compression (measured), so `full` takes 0.02 B per event of the network more than `lean`. The estimate counts them apart where their group is stored at a lower level: 169.4 B each and the locators of a `lean` body, about 6 B per event more at `--store meta`.

**A range, not one number.** The content of a stored event differs between two archives far more than its other bytes. The test corpus has 113 B of it per event at the defaults and staging 336 B (17.9 M events, 2026-12-23), so `events` takes 282 B there and about 510 B here, and the whole record 481 B and about 660 B; the signature and the tags agree. The difference is content above 16 KiB of kinds that people do not read, written by a few authors: 53% of the bytes of content on staging, before compression. So the header of the seed list gives, for each kind group, the part of its bytes that is such content, and `init` and `config check` print each size from the one without it to the one with it, as `about 436 to 481 B per event`. The free space, the guards and `keep` count with the higher number. With `content_max = "16KiB"` or less the two are one ([config.md#content-max](config.md#content-max)). The tables below have the higher number of the test corpus.

<a id="disk-writes"></a>**What the disk writes** is more than what it keeps: PostgreSQL holds each epoch of live whole until a sync has covered it ([flow.md#one-sync](flow.md#one-sync)), in a table that stays at about 50 MB, 512 MB at most while the disk is late, and is written again all the time. With 245 new events and 2,000 sightings a second, twice the new events of the load test, it writes 6.7 GB an hour, 160 GB a day (measured for 30 min, 2026-12-28). An SSD that is rated for 600 TB takes that for 10 years. Fewer events write less.

**Per answer.** All rows are estimates built from the coefficients above; provenance `all` in every row.

| Answers | Relays · new events a day · r | Per event | Per month | All history (1.4 G events) | Live traffic a month | Memory need |
|---|---|---|---|---|---|---|
| the default: `discovered`, `full` (encrypted content not stored), `all` | about 1,800 · 3 M · 9.69 | 282 + 67 + 117 + 15 = 481 B | 44 GB | 673 GB | 2.2 TB | 7 GB |
| the same with `--encrypted full` | same | 646 B | 59 GB | 904 GB | 2.2 TB | 7 GB |
| `--store lean` | same | 368 B | 34 GB | 515 GB | 2.2 TB | 7 GB |
| `--store meta` | same | 210 B | 19 GB | 294 GB | 2.2 TB | 7 GB |
| `--relays seeds:100 --since 180d` | 100 · 2.51 M (83.6% of events) · 2.04 | 282 + 14 + 117 + 15 = 428 B | 33 GB | 238 GB (180 days) | 0.39 TB | 4 GB |
| `--relays seeds:20 --since 180d` | 20 · 1.94 M (64.8% of events) · 1.56 | 282 + 11 + 117 + 15 = 425 B | 25 GB | 183 GB (180 days) | 0.23 TB | 3 GB |
| the default at the planning rate | about 1,800 · 10 M · 9.69 | 481 B (4.8 GB a day) | 146 GB | 673 GB | 7.4 TB | 7 GB |

The table is the record without the text index: with search on it adds about 86 B per event (estimate, [config.md#search-cost](config.md#search-cost)), at the default answers 7.8 GB a month and 120 GB for all history, and `init` counts it; with `[search] kinds = "all"` about 247 B, 23 GB and 346 GB. Monthly figures use 30.4 days. Live traffic = events × r × 2,500 B. Sightings cost about 6.9 B per copy (67 B at r = 9.69). For `seeds:N` the share of events is the coverage curve of the seed-list header (64.8% and 83.6% at 20 and 100 lines, measured on the test corpus), and r is the mean relays per event of the first N lines, one relay per host (1.56 and 2.04, measured on test corpus bucket 00) ([census.md#seeds](census.md#seeds)). Memory need is the computed need of [config.md#shares](config.md#shares): one live socket per active relay plus a history pool sized from `bandwidth`, with the per-socket reserve of that section; the whole network needs 6.2 GB, written as `"7GB"`, and 20 relays 2.9 GB, written as `"3GB"`; the events a day do not change it. The history pool and the per-socket reserve are start values that the v0.2 and v0.3 load tests measure. With less memory than the need, the installation stays correct and live comes first: the live sockets get the memory before the history pool, which keeps a floor of 20 sockets (start value) for the daily `req` revisit of the relays that get no live socket; `status` names those relays ([config.md#shares](config.md#shares), [collect.md#relays](collect.md#relays)).

The smallest supported memory is an error, not a warning: `config check` exits 2 below what the services of the file need together (`"3GB"` at the default keys, [config.md#shares](config.md#shares)), and `init` exits 2 without writing on a machine whose available memory is below it ([cli.md#init](cli.md#init)). The needs are measured on the release; the smallest-memory load test runs at that value, a fast row on replay at v0.3 ([../EXIT.md#v0.3](../EXIT.md#v0.3) row 14), and a 72 h run at that memory is a row of v1.0 ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 17). The other load test is the whole network with the computed memory (the scale run, a row of [../EXIT.md#v1.0](../EXIT.md#v1.0)).

**Check of the estimate.** One check, in the 7-day run, a row of the v1.0 exit ([../EXIT.md#v1.0](../EXIT.md#v1.0)): the bytes per event of each kind group that holds at least 1% of the events, and the bytes per event in total. A measure passes inside the range that `init` prints, or within 30% of its middle, that of the two printed numbers; so a group with one number has ±30% of it. The whole test corpus (167.4 M events, 1.62 G sightings with aliases mapped) takes 83.6 GB of record (447 + 52 B per event) plus 9 GB of `id_index` and `tags` and 10.7 GB of statistics (measured). One sighting per address (3.86 G rows), as an import keeps them, is 69 B of sightings per event, about 2.9 GB more on the whole test corpus ([data.md#sizes](data.md#sizes)).

History costs bandwidth once. To fetch 1.4 G events from relays that hold each one about 35 times (estimate):

| Method | Bytes on the wire | At 5 MB/s | At 20 MB/s |
|---|---|---|---|
| The method of the crawler of the test corpus: windows split in half, 3.4 downloads per kept event | 416 TB | 963 days | 241 days |
| Paged REQ, full body from each relay | 122.5 TB | 284 days | 71 days |
| NIP-77: ids from each relay (64 B), each body once | 6.6 TB | 15.4 days | 3.8 days |
| Mixed: NIP-77 where a relay serves it, on 0.72 to 0.41 of the copies (measured, [collect.md#nip77](collect.md#nip77)), paged REQ on the rest | 37 to 74 TB | 85 to 170 days | 21 to 43 days |

So NIP-77 is the first history method on every relay that serves it, and paged REQ is the method where a relay lacks it ([collect.md](collect.md)). The NIP-77 row is the floor: the mixed row is what the network of 2026-12 gives when every URL walks, and paged REQ carries 94 to 98% of its bytes. <a id="history-days"></a>Bytes do not set the end of history: the request budget of the largest hosts does ([collect.md#limits](collect.md#limits)): 18 requests a minute of 500 events in these figures, so a host whose [pace](collect.md#pace) or [page](collect.md#page) grows ends sooner. The simulation of 2026-12-21 (the relay sizes of the test corpus scaled to 1.4 G events; its tables are on PR #2102, https://github.com/BigBrotr/bigbrotr/pull/2102#issuecomment-7922706477) gives about 20 to 33 days to finish with one walk per endpoint and 4 history months at 5 MB/s, and 18 to 30 days at 20 MB/s; history then uses 1 to 2.5 MB/s on average. So `init` and `config check` print that range of days with its cause, and the mixed row as the most bytes. These days are the one estimate that the binary does not read from the seed list, which holds no size per host. From v0.3 `status` prints the days left from what history has measured, and the host that sets the end ([cli.md#status](cli.md#status)). With `provenance = "off"` NIP-77 loses its per-relay sets.

<a id="engine-settings"></a>**The settings of the engines follow the machine.** `config env` writes them from `memory` and `cores` ([config.md#cores](config.md#cores)):

| Setting | Value | At `"3GB"`, 4 cores | At `"24GB"`, 28 cores |
|---|---|---|---|
| `cpus` of ClickHouse and of collect | 3/4 and 1/4 of the cores | 2.25 and 0.75 | 20.25 and 6.75 |
| ClickHouse, merge threads (`background_pool_size`) | the cores, from 2 to 16; at most 4 with a part below 10 GB | 3 | 16 |
| ClickHouse, with a part below 10 GB | a mark cache of an eighth of the part, at most 256 MiB, no uncompressed cache | these, 179 MB of marks | the defaults of ClickHouse |
| ClickHouse, statements at one time (`max_concurrent_queries`) | the places of every part of the program together ([below](#places)) | 46 | 64 |
| ClickHouse, broken parts at a start (`max_suspicious_broken_parts`, `max_suspicious_broken_parts_bytes`) | 1,000,000 and 1 EB, so no limit: a stop of the host can cut one part in each month that it wrote, and with the limits of ClickHouse (100, 1 GB) it would not start ([data.md#unclean-stop](data.md#unclean-stop)) | these | these |
| ClickHouse, dictionaries (`dictionaries_lazy_load`) | false: the relay map loads at the start and when it is made, not in the first statement that reads it, which would have no memory limit ([data.md#map-load](data.md#map-load)) | this | this |
| PostgreSQL `shared_buffers` | an eighth of its part ([config.md#shares](config.md#shares)): shared memory counts in the limit of the container, beside the connections | 32 MB of 256 MiB | the same |
| PostgreSQL `work_mem`, `hash_mem_multiplier` | a 256th of its part, 1: a large sort or hash in every session at once fits the part, and what does not fit in one goes to disk | 1 MB | the same |
| PostgreSQL `maintenance_work_mem` | a 16th of its part, for each of 2 autovacuum workers | 16 MB | the same |
| PostgreSQL `backend_flush_after` | 256 kB: a session gives what it writes to the disk at once. The kernel can take a file page back only when it is on the disk, so pages that wait for a slow disk count in the part | 256 kB | the same |
| PostgreSQL `max_connections`, parallel workers, JIT | 50 (30 are open at rest), none, off: each takes memory of its own, and no statement of the product needs one | these | these |

The merge tree of ClickHouse counts the free slots of the pool, two for each merge thread, in three thresholds (`number_of_free_entries_in_pool_to_execute_mutation`, `…_to_lower_max_size_of_merge`, `…_to_execute_optimize_entire_partition`). Their defaults, 20, 8 and 25, are those of 32 slots, and with fewer slots ClickHouse 26.8 does not start (measured), so each keeps its part of the slots. The defaults of PostgreSQL do not fit in its part: 128 MB of `shared_buffers` and 64 MB of `maintenance_work_mem` for each of 3 autovacuum workers. The limits of reads follow the same two keys ([flow.md#reader-limits](flow.md#reader-limits)). A clean stop has its time: 45 s for the roles, which end within 30 s ([collect.md#start-stop-crash](collect.md#start-stop-crash)), and 2 minutes for the engines, where the 10 s of Docker end a slow disk with a kill. The parts of memory are measured ([config.md#shares-measured](config.md#shares-measured)); the thresholds are start values. Test: `config_env::engine_settings_follow_the_machine`.

<a id="places"></a>**Each part of the program has places of its own in ClickHouse.** ClickHouse runs a number of statements at one time and refuses the next one, whose it is, with code 202. So a role that sends hundreds at once takes the places of all the others. Each part therefore sends at most this many at one time (start values), and its next statement waits in the process, in the order of arrival. No part waits for another one: live goes on while history fills its places, and the ticks while the jobs do.

| Part | At `"3GB"`, 4 cores | At `"24GB"`, 28 cores |
|---|---|---|
| collect: the chain of live | 6 | 6 |
| collect: the chain of history | 8 | 8 |
| collect: the reads of history | 4 | 4 |
| collect: the known reads | 2 | 2 |
| collect: its ticks | 2 | 2 |
| census | 4 | 4 |
| maintain: its ticks | 2 | 2 |
| maintain: its jobs | 4 | 4 |
| serve: the requests with a token | 3 | 12 |
| serve: the requests without a token | 2 | 8 |
| people who read as `reader` beside serve | 1 | 4 |
| commands | 8 | 8 |
| the sum: `max_concurrent_queries` | 46 | 64 |

The places of the two reader users follow the memory ([flow.md#reader-limits](flow.md#reader-limits)): serve takes three quarters of those of `reader`, and all of `reader_public`, which it alone has. The places of the commands are for a command, for the start of a role and its look at the engines, and for a statement that ClickHouse has not ended yet when its role has died.

**A refusal is a wait.** With the sum as its limit, ClickHouse refuses a statement only when another program takes places. A refused statement never ran. It keeps its place in its part and goes out again after 0.1 s, then after twice as long each time, at most 2 s (start values), until ClickHouse takes it or the role stops; so it does at the start of a role too, and a stop never waits for it. Two callers do not wait that long: a request of serve, with a token or without, gets `503 busy` at the end of its time budget ([api.md#budget](api.md#budget)), and a locator insert is skipped after its 2 s and its day marked ([flow.md#epoch](flow.md#epoch)). One transaction of PostgreSQL waits for ClickHouse, that of the repair after a start, which writes `derived_state` before it commits ([data.md#unclean-stop](data.md#unclean-stop)); in any other its rows would hold up other roles. `bb_store_statements_refused_total` counts each refusal ([flow.md#metrics](flow.md#metrics)), and the log says it after 5 s, then once a minute. After 60 s the alert `ClickHouseBusy` names the roles that wait and the users whose statements run ([flow.md#alerts](flow.md#alerts)).

**The places count statements, not memory.** The number of the setting follows from the table alone; the memory is a second limit, the one of the server ([Engine settings](#engine-settings)). Measured at `"3GB"`, where the server takes 1.29 GB, with the sizes of the statements of staging (1.77 million in 48 h): 46 statements of the median size take 290 MB together and all run; 46 of the 99th percentile would take 7.1 GB, and ClickHouse refuses with code 241 what does not fit and runs on. A role that runs does not end by it: collect sends its epoch again, a tick or a job works at its next run, and serve answers `503 store-refused` ([api.md#problems](api.md#problems)). A role that gets it at its start can end, with exit 1 and nothing lost, and Docker starts it again. Few places are in use at one time: on staging, of 50, at most 20 by collect and 4 each by the census, maintain and `reader`, and no statement found the memory of the server taken.

Tests: `chain::a_locator_waits_for_no_place_of_its_lane`, `walk::a_refused_read_is_busy`, `places::the_table_is_the_program`, `places::a_full_part_waits_alone`, `places::a_refused_statement_goes_out_again`, `stop::a_busy_engine_ends_no_collect` (at its start, in its work and at its stop), `cycle::a_busy_engine_ends_no_census` (at its start), `maintain::a_busy_engine_is_named`.

Release: v0.3 (`init` and `config check` print the same arithmetic)

Open: bytes per event of newer data (larger content), the cost of millisecond times and backup increment sizes are measured on the soak on staging; the full-density month (10 G sightings) is a study of the harden phase and a row of [../EXIT.md#v1.0](../EXIT.md#v1.0) (row 6). The smallest supported memory follows from the measured needs, and its load test runs there.

<a id="disk-thresholds"></a>
## Disk thresholds

One key, `disk_free_min`, sets four thresholds on the file system of the ClickHouse data: the engine refusal at × 1, the collection guard at × 4/3, the history guard at × 5/3, and the alert `DiskLow` at × 2 or earlier when the growth predicts the history guard within 14 days. The program first stops what can be fetched later, then live reading, and only then does ClickHouse refuse writes. No acknowledged row is lost. What each guard stops, when it resumes, the per-relay step for a flooding relay, and the log of a full episode: [flow.md#disk](flow.md#disk), [flow.md#give-up-order](flow.md#give-up-order).

What needs free space is absolute: a merge or a compaction needs about the size of the partition it rewrites, whatever the disk size. So the default is `disk_free_min = "auto"`: max(10 GB, 1.2 × the largest record partition), recomputed at each governor tick (10 s) from `system.parts`, so the guard follows a first history backfill that grows a month by tens of GB in hours; maintain writes the engine setting in steps, when the value goes to another one ([config.md#resources](config.md#resources), [flow.md#disk](flow.md#disk)). A size or a percentage can still be written. The thresholds therefore depend on the rate, not on the disk (partition sizes are estimates from [Sizing](#sizing); the floor of 10 GB and the factor 1.2 are start values):

| Threshold | 400 k events a day (largest partition about 3 GB) | 3 M a day (about 26 GB) | 10 M a day (about 86 GB) |
|---|---|---|---|
| ClickHouse refuses inserts: the last defence | 10 GB (the floor) | 31 GB | 103 GB |
| collection guard: live reads stop | 13 GB | 42 GB | 138 GB |
| history guard: history, audit, import, rebuilds, compaction, the ranking and the monthly statistics stop | 17 GB | 52 GB | 172 GB |
| alert `DiskLow` (or 14 days before the history guard) | 20 GB | 62 GB | 206 GB |

The largest record partition is one month of `events` bodies at the default levels (282 B per event, estimate, [data.md#kind-groups](data.md#kind-groups)). With search on it holds the text index too, about 30% more ([config.md#search-cost](config.md#search-cost)): at 3 M a day about 34 GB, so the four thresholds are 41, 55, 68 and 82 GB. On a 2 TB disk at 3 M a day, history stops with 68 GB free, not with 500 GB. Every estimate of the months or years before the history guard (`init`, `config check`, the examples of [config.md](config.md)) uses one rule: the guard at the steady partition size of the answers, not the floor of a new installation. `status` shows the days left before the history guard at the growth of the last 7 days.

Release: v0.2 (thresholds), v0.3 (`auto`, recomputed at each tick; warning in `status` and `doctor`)

<a id="move-clickhouse"></a>
### Move the data to another disk

The data is one folder ([Where the data lives](#data-folder)). To move it to a bigger disk of the same host:

1. `docker compose stop` (every role and both engines stop; the last acknowledged epoch is on disk).
2. `rsync -aHAX data/ /mnt/big/bigbrotr-data/` (the files keep their owner, the operator, so no `sudo` is needed).
3. `rsync -aHAXn --itemize-changes data/ /mnt/big/bigbrotr-data/`: a second pass that must list nothing.
4. In `.env`, set `BIGBROTR_DATA=/mnt/big/bigbrotr-data`.
5. `bigbrotr config env`, which mounts the new folder into the `cli` ([Where the data lives](#outside-folder); the copy is there, so the command that it prints for the host changes nothing), then `docker compose up -d`, then `bigbrotr doctor`: no broken or unexpected detached parts, every invariant 0, and no uncovered block range: every part that maintain recorded in its last daily `part_snapshot` lies inside an active part of the moved folder ([data.md#postgresql](data.md#postgresql), [cli.md#doctor](cli.md#doctor)).

The old copy is deleted by hand only after `doctor` passes. `disk_free_min = "auto"` needs no change. A move to another host is a restore from a backup ([Restore](#restore)).

Release: v0.3

<a id="reads"></a>
## Reads never slow the writer

`bigbrotr sql`, the CLI reads and serve run as the ClickHouse user `reader` with the settings profile `bb_reader`, so reads cannot take the writer's resources. `migrate` creates the profile with every limit `CONST` or with a `MAX`, so a reader can run `SET` but cannot lift a limit, and `doctor` checks that it is there. The values (threads, memory, concurrency, CPU share), the measurements under write load, and the rule that feeds and active authors read tables are in [flow.md#reader-limits](flow.md#reader-limits); the budget per request is in [api.md#budget](api.md#budget).

Release: v0.3

<a id="backup"></a>
## Backup

An archive holds what no relay returns: first sighting times, provenance, events that relays deleted. Backup is part of the product. maintain makes a backup every day to the target named in `.env`, keeps the backups of the last 35 days (`[resources] backups`) (start value), and proves them every day in bounded space ([Backup verify](#backup-verify)). Without a target BigBrotr starts anyway: the `setup` line of `status` and `doctor` names the missing target, and the verdict stays as the rest of the installation sets it. The alert `BackupLate` exists only when a target is set ([flow.md#alerts](flow.md#alerts)).

**Target.** `BIGBROTR_BACKUP_URL` in `.env`, one of:

- `file:///mnt/usb/bigbrotr-backups`: a folder on this host, on another file system than the data folder. `config env` creates the folder if it is missing (owned by the operator, [Where the data lives](#data-folder)), mounts it at `/backups` in `clickhouse`, `migrate` (which looks there for the backup before an upgrade, [Upgrade](#upgrade)), `maintain` and `cli`, and declares it in `deploy/clickhouse/config.d` as the local disk `backups` with `allowed_disk`. Pieces are written as `Disk('backups', '<path>')`, so the base reference that ClickHouse stores in each piece is the disk name and the path inside it, not a host path (measured: the `.backup` file of a piece holds the expression text). `doctor` and `backup run` refuse a folder on the same file system as the ClickHouse data (exit 2: "this is not a backup"); they compare the disks `backups` and `default` as ClickHouse sees them (`system.disks`; measured: a disk on the same file system shows the same values). ClickHouse reads the two disks one after the other, so a write between them moves the free bytes of one file system: under a loop of inserts, 162 of 1,000 reads differed, by at most 624 KiB (measured on 26.8.59.11), and an equal-only check passed a same-file-system target. So the check reads `system.disks` 3 times and refuses when any read shows the same total bytes and free bytes at most 64 MiB apart: a false refusal is safe, a false pass writes the backup next to the data.
- `s3://bucket/prefix`: object storage. The full form is `s3://<bucket>[/<prefix>][?endpoint=<http(s)://host[:port]>&region=<region>]`: with no `endpoint` it is AWS S3 at `https://s3.<region>.amazonaws.com`, region `us-east-1` by default; any other store (SeaweedFS, Backblaze, Hetzner) names its endpoint. Requests use the path style (`<endpoint>/<bucket>/<key>`), and the collection `url` is `<endpoint>/<bucket>/`. The key id and secret are in `secrets/backup_credentials` (`BIGBROTR_BACKUP_CREDENTIALS_FILE`, default `/run/secrets/backup_credentials`). Every command that has ClickHouse read or write the target (maintain before each backup and each verify step, `backup run`, `backup verify`, `restore`, `upgrade`) first writes them into the ClickHouse named collection `bb_backup`, once it holds the job lock `backup` ([One writer at the target](#backup)), so a new host and a changed credential work without a start of maintain. `backup list` and `doctor` read the target through their own process and do not write the collection: it belongs to the whole host, and a process with another `BIGBROTR_BACKUP_URL` (`.env` edited while maintain still runs with the old one) that wrote it without the lock would send the next `BACKUP` of a backup that runs to its target (review of #1721). ClickHouse 26.8 has no `CREATE OR REPLACE NAMED COLLECTION` (a syntax error, measured), so the command runs, as `admin` (the user needs `named_collection_control`), `CREATE NAMED COLLECTION IF NOT EXISTS bb_backup AS url = …, access_key_id = …, secret_access_key = …` and then `ALTER NAMED COLLECTION bb_backup SET url = …, access_key_id = …, secret_access_key = … DELETE <key>, …` (measured on 26.8.59.11). The `DELETE` names every other key that `system.named_collections` shows for `bb_backup` (the key names show, the values are `[HIDDEN]`), and is left out when there is none: an `ALTER … SET` keeps each key it does not name (measured), so a hand-made or older collection would keep acting. The command reads each key name as `hex` and writes it as an identifier in backquotes with each byte as `\xHH`, so a name that is not UTF-8, or that holds a backquote or a backslash, needs no other rule and cannot stop the command (measured: an unquoted `my-key` is a `SYNTAX_ERROR`; in this form one `ALTER` removed 255 keys, `k` and one byte of each value but `[`, and another removed `k[0]`). When the `ALTER` fails, the command reads the keys again and runs it once more: of two commands that delete the same key at once, one fails with `BAD_ARGUMENTS` (measured). When the second try fails too, the command fails with the ClickHouse error: a CLI command exits 1, or 2 when the error is a missing grant ([cli.md#exit-codes](cli.md#exit-codes)); in `maintain` the backup run or the verify step fails, and the role runs on. This is also the end for a key name that no `ALTER` removes: ClickHouse reads `.` and `[n]` in a name as a path, and with `url[0]` beside `url` every `ALTER` of the collection fails (`Key … already exists`, measured; one `DELETE` of `a`, then `a.b`, fails too). The command then fails each time, until the operator runs `DROP NAMED COLLECTION bb_backup`; the next command creates the collection again. Not `DROP` then `CREATE`: the collection belongs to the whole server, and between the two a `BACKUP` of another command finds no collection (`BAD_ARGUMENTS`; 80 to 89 of 200 parallel `BACKUP`s failed, against 0 of 200 with the `ALTER`, measured). The next `BACKUP` and `RESTORE` use the written keys with no restart (measured). While a key is rotated the last write wins: a `BACKUP` that starts after another command wrote the old key gets `403` and fails, and the next run writes the new key. Every `BACKUP` and `RESTORE` names the collection, so no credential appears in a query text; `system.query_log` and `system.named_collections` show the values as `[HIDDEN]` (measured). ClickHouse stores the collection in plain text in `clickhouse/named_collections/bb_backup.sql` of the data folder (mode 0640, owned by the operator; measured), so the data folder holds this credential ([security.md#secrets](security.md#secrets)): give it access to the backup bucket only, never to the rest of the account.

**What a backup holds.**

| What | How | When |
|---|---|---|
| ClickHouse: every record table of [data.md#tables](data.md#tables) (events, sightings, sessions, samples, relays, the census tables, `relay_state_log`, `relay_canon`; `retention`, `prune_kept`, `prune_stats`, `headline_log` and `deletion_log` from v0.4, `transitions` from v0.5, `rank_runs` from v0.10); the keys of the ranking are computed again after a restore ([statistics.md#rank](statistics.md#rank)), the other statistics tables are built again after a restore ([statistics.md#rebuild](statistics.md#rebuild)), the months that `keep` or a prune removed from their copies in `prune_stats` ([data.md#prune-stats](data.md#prune-stats)) | native `BACKUP` of each partition that changed, as a piece: incremental on the piece that the newest complete manifest names for that partition | daily |
| PostgreSQL (registry, cursors, jobs, own events, alert state, `backup_proof`) | the binary copies every table but `part_snapshot` and `live_journal` itself in one `REPEATABLE READ READ ONLY` transaction, so all tables come from one instant (`COPY … TO STDOUT`, text format, zstd), with the schema version; no `pg_dump` in the image. A table goes to the target in parts of 4 MiB of text (start value), and a proof and a restore load it part by part, so maintain holds one part and not a whole table (test `verify::a_large_table_is_copied_in_parts`). The text format, not the binary one, because PostgreSQL documents the binary format as less portable across server versions | with each backup |
| `part_snapshot` | not copied: it holds block numbers of this ClickHouse, and `RESTORE` gives each part new ones; maintain writes it again each day ([data.md#postgresql](data.md#postgresql)) | — |
| `live_journal` | not copied: it holds what a sync of this disk has not covered yet ([flow.md#one-sync](flow.md#one-sync)), and the pieces of the record have those rows: a stop of the host can have taken them from ClickHouse, and the start of collect writes them again. So `backup run` first waits until each epoch that the table holds at that moment has left it, some 10 s with a good disk. It is refused with no collect, and names the command that starts it, and after 60 s (start value) | — |
| `bigbrotr.toml` and your lines of `.env` | copied as the last `config env` read them: the two files of `deploy/config/` ([The copy for the backup](#install-files)) | with each backup |
| Locators (`id_index`, `tags`, `by_time`, `by_author`) | not copied; rebuilt from the record after a restore (`id_index` 10.4 s, `tags` 80.7 s on the whole test corpus, measured) | — |
| The migration ledgers ([data.md#migrations](data.md#migrations)) | copied: the ClickHouse ledger `bigbrotr.schema_migrations` as a piece like a record table, the PostgreSQL ledger `schema_migrations` in the PostgreSQL copy like every PostgreSQL table; so the restored tables and their ledger come from one backup, and `migrate` after a restore sees the backup's own migrations and fingerprints | daily |
| The working tables: `prune_keys`, and those of the statistics jobs, which [statistics.md#working-new](statistics.md#working-new) names | not copied: a run deletes its rows of `prune_keys` when it ends, and makes each of the others new at its start | — |
| `relay_latest`, `relay_health_day`, `derived_state` | not copied; written again by their writers after a restore: census writes `relay_latest` after each round, maintain writes `relay_health_day` for each ended day and `derived_state` after each job ([data.md#tables](data.md#tables)); `restore` writes the rows of the locators ([Restore](#restore), step 8) | — |
| `collect_span`, `session_span`, `check_day` | not copied; `restore` computes them from the restored `sessions` and `checks` ([data.md#collect-span](data.md#collect-span)) | — |
| Secrets and keys | never in a backup | — |

**Layout and manifest.** A backup is a manifest plus pieces:

```
<target>/INSTALLATION.json                           the id of the installation whose backups the target holds
<target>/pieces/<table>/<partition>/<backup id>/     one ClickHouse BACKUP of one partition (base or increment)
<target>/backups/<backup id>/postgres/<table>.copy.zst          the first part of a table; the next ones are <table>.copy.zst.2, .3
<target>/backups/<backup id>/config/bigbrotr.toml, env
<target>/backups/<backup id>/PROOF.json              what is known of its pieces and PostgreSQL files (Proofs, below)
<target>/backups/<backup id>/BACKUP.json             written last: if it is there, the backup is complete
```

`BACKUP.json` (`bigbrotr.backup/1`) names, for every record table, every partition that exists at backup time (`system.parts`, active parts), the piece that holds its data, the chain of pieces that piece depends on, and the row count of that piece; the files of each piece (their number, their bytes and a hash of their names and sizes); then the PostgreSQL files with rows, parts, bytes and BLAKE3, both of all parts one after the other; the config files; the id of the installation; the number of the backup ([below](#backup-order)); the BigBrotr version, the schema version of both engines, the last acknowledged epoch and the insert day of the cut. The keys:

```json
{ "format": "bigbrotr.backup/1", "id": "2027-02-02T0300Z", "number": 34, "tag": null,
  "installation": "0d9b1c5e-7a34-4b1e-9d0a-5a1f6c2b8e47", "bigbrotr": "0.3.0",
  "schema": { "clickhouse": 14, "postgres": 9 }, "epoch": { "last_acked": 1801537190031, "insert_day": "2027-02-02" },
  "schema_files": { "clickhouse": ["9f2c…", "…"], "postgres": ["41d0…", "…"], "statistics": { "kind_day": "day Date, kind UInt16, …" } },
  "database": "bigbrotr", "bytes_written": 612004118, "rebuilt_bytes": 610204118016,
  "tables": [ { "table": "events", "partition": "202701", "rows": 51872310, "bytes": 18530227114,
                "content": "a07c…", "compacted_ms": null,
                "piece": "pieces/events/202701/2027-02-02T0300Z", "chain": ["pieces/events/202701/2027-01-05T0300Z"] } ],
  "files": { "pieces/events/202701/2027-01-05T0300Z": { "files": 31, "bytes": 18011604228, "names": "77d1…", "list": "e51b…" },
             "pieces/events/202701/2027-02-02T0300Z": { "files": 12, "bytes": 518622886, "names": "c04e…", "list": "90af…" } },
  "postgres": [ { "table": "relay", "rows": 19286, "file": "postgres/relay.copy.zst", "parts": 2, "bytes": 812044,
                  "blake3": "3b1f6a2e9c0d47b85e1a6f3c2d9b8e7a4c5f60718293a4b5c6d7e8f9a0b1c2d3" } ],
  "config": [ "config/bigbrotr.toml", "config/env" ] }
```

`schema` holds the highest `version` of each engine's ledger, and `schema_files` the fingerprint of each file of that ledger in the order of the versions, by which `restore` and `backup verify` know a backup of other schema files ([Restore](#restore), step 6); its `statistics` holds the columns of each statistics table of which the backup has the numbers of a removed month ([data.md#statistics-file](data.md#statistics-file)), and is empty with no such month; `partition` is the `partition_id` of `system.parts` (`all` for a table with no `PARTITION BY`); `rows` is the rows that a restore of the piece with its chain gives (below; not `sum(rows)` of `system.parts`, which still counts the rows that a lightweight `DELETE` hides until a merge: 100 inserted, 30 deleted gives 100 there and 70 by `count()`, measured); `piece`, `chain`, `file` and `config` are paths under the target (`file` and `config` under the backup's folder); `chain` lists the pieces under `piece`, oldest first (empty for a base). `database` is the ClickHouse database the pieces were copied from: a `RESTORE … AS` names it. `bytes` of a partition is `total_size` of its `BACKUP` in `system.backups`: the size of the whole partition, its chain included (measured on 26.8.59.11: 233,923 for 232,676 `bytes_on_disk`), so it is the space a restore of the piece takes, at most; the verify step asks for that room (step 4 of [Backup verify](#backup-verify)). `content` says what the parts of the piece hold, and `compacted_ms` when maintain compacted the partition last, as `repeats` had it before the copy: by these two the next backup decides ([below](#backup-changed)). `bytes_written` is what this backup wrote at the target: the `compressed_size` of each `BACKUP` it ran (only the new bytes of an increment), plus its PostgreSQL and config files; `backup list` prints it. An unchanged partition is not copied again: the manifest names the same piece as the manifest before, which can be months old. A partition that `prune` or `keep` dropped has no active part, so it leaves the next manifest, and its pieces expire with the last kept manifest that names them; a restore never brings back pruned months. A backup and a prune hold different locks, so a partition can be dropped while a backup runs, after the read of the parts of its table: its `BACKUP` then passes and copies nothing (measured on 26.8.59.11), or, when it did not change, its old piece holds the pruned month. So the run reads the active parts again after its last `BACKUP`, and names a partition only when a part that the first read saw, or a merge or mutation of such a part, is still active: `min(min_block_number)` of the second read is at most `max(max_block_number)` of the first. A drop removes every part, and a part written later has a higher block number (measured: blocks 1 to 3 before the drop, 6 after; a merge, a lightweight `DELETE` and a mutation kept 1 to 3), so a partition that was dropped and then got a row leaves that manifest too, and the next backup copies it as a base. The pieces that the run wrote for a partition it does not name go in its own expiry. A partition dropped after the second read stays named, and the manifest is true: its piece was copied before the drop and holds its `rows`. Tests: `backup::partition_dropped_under_the_run`, `backup::partition_dropped_after_the_second_read`.

**The files of a piece.** ClickHouse says how many files it wrote for a piece and how many bytes they have (`system.backups`: `num_entries` and the one file `.backup`, and `compressed_size`; equal to the listing of the target, measured on 26.8.73.10). The run lists the new piece, ends with exit 1 when the target kept less, and writes into the manifest, for each piece and each member of a chain, the number of the files, their bytes, one hash of their names and sizes, and the hash of its `.backup` (`files`), the list in which ClickHouse writes the checksum of each file. Each later command compares the first three with one listing of `pieces/`, and reads no data for it:

- `backup run`: a partition whose piece, or a member of its chain, lost a file or has a short one is copied whole in the same run, also when it did not change (test `backup::missing_piece_of_a_quiet_month`);
- `restore --dry-run` names each such month before anything is written, and `restore` does not try such a piece ([A damaged backup](#damaged-backup));
- `backup list` and `doctor` (`backup.files`) call that backup damaged.

A listing asks an object store once for each 1,000 files, whatever the size of the data: it is made by prefix, never piece by piece (measured: 15 pieces of 11.3 GB are 1,460 files, 2 requests, and the plan of a restore took 0.2 s). It does not see a changed byte: only a proof does ([Backup verify](#backup-verify)).

A manifest that a hand changed is data, never an instruction: every name of it has to be one that a path and a statement take unquoted, and every path the one of its table, partition and backup, so no path leads out of the target.

<a id="unreadable-backup"></a>**A backup that does not read.** Any other manifest, a damaged one and that of a build before 1.0.0 with another form included, holds back no other backup. `restore` and `backup verify` refuse the backup when it is the one that is asked for, with exit 1: `BACKUP.json … is not a manifest that this build reads: another build, bigbrotr <version>, wrote it, or it was changed since`. Every command goes on with the others: `backup list` names it as `unreadable` among them, `backup run` in its document (`unreadable`) and on its line `unread`, `restore` in a warning, and `doctor` in the warning `backup.manifest`, exit 0, which also says when no other backup is complete there. The next backup stands on the newest one that reads. No one knows which pieces the backup names, so the expiry deletes no piece of its time or older while it is one of the days of `[resources] backups`; then it goes as any other one, by the time that its name has. When no backup at the target reads, as after an update that changes the form, the last of them stays at any age until a new one is complete, as the newest complete one does. So the target needs more room for that time; to end it, move the folder `backups/<id>` out of the target. No build before 1.0.0 reads the form of another: to restore such a backup, use the build that made it. Tests: `backup::damaged_target`, `backup::a_failed_run_keeps_the_last_that_does_not_read`, `verify::doctor_reports_the_cycle`, `list::list_reads_manifests`.

**The rows of a piece.** `rows` is what a restore of the piece with its chain gives, and the run finds it without a restore. No count of the table is that number, because the table changes while the run copies, in both directions: collect inserts rows; a merge of repeat rows removes some (`events` is a `ReplacingMergeTree`, `sightings` an `AggregatingMergeTree`, and maintain runs `OPTIMIZE … FINAL`, [data.md#compaction](data.md#compaction)); `prune` deletes rows of `sightings` with a lightweight `DELETE` under its own lock ([data.md#prune-restart](data.md#prune-restart)), and `--kinds` and `--import` delete more. But a part never changes: a merge, a mutation and a lightweight `DELETE` write a part of another name. So the run counts by part:

1. Just before the `BACKUP` of a partition it reads the name and the `rows` of each part of the partition from `system.parts`. The `rows` of a part under a lightweight `DELETE` still count the hidden rows, so the mask of those parts is read: `SELECT _part, countIf(_row_exists) FROM <table> WHERE _part IN (…) GROUP BY _part SETTINGS apply_deleted_mask = 0`. It reads one small column, and it gives a line also for a part with every row hidden, which is how the run tells it from a part that is gone.
2. While the `BACKUP` runs it reads the parts again every 2 s (start value), the inactive ones too, because collect writes a part about every 2 s, so one can come between the first read and the `BACKUP`. A part that a merge replaced stays in `system.parts` for `old_parts_lifetime` (8 min), and ClickHouse holds it for a `BACKUP` only until that part is copied (measured on 26.8.73.10 with a life of 2 s: gone 4.5 s after the start of a `BACKUP` of 39 s). So after a `BACKUP` of more than 8 min it is gone, and only a read during the `BACKUP` finds it. After the `BACKUP` the run reads the file `.backup` of the piece at the target. That file names each file that the piece holds with its chain, as `data/<database>/<table>/<part>/<file>`: so the parts. A mutation that waits is there under `mutations`, and is no part.
3. `rows` is the sum over those parts. When one of them is in no read, the run reads the parts once more, for a `BACKUP` shorter than those 2 s. A part that is in no read at all, or whose mask can no longer be read because it is inactive, was replaced between two of them: the run removes the piece and copies the partition again. After 3 copies (start value) it ends with exit 1 and no manifest.

`content` is made of the same parts in the same way ([Which partition is copied](#backup-changed)). A partition that is not copied keeps the `rows` of the entry that names its piece.

The cost at the target: ClickHouse and the run read the `.backup` of the base, the run that of the new piece and the manifests, and nobody reads the data of an older piece. The run reads the list of the base first: when its hash is not the one of the manifest, ClickHouse does not get it, and the partition gets a new base. Nothing is written on the disk of the record. So the backup needs no room there: it runs with less free space than the largest partition, and also while a disk guard holds ([Disk thresholds](#disk-thresholds)), which is when a copy of the record is needed most.

What the run does not find is a changed byte at the target. A base with one takes an increment that passes: `backup verify` finds it at the turn of that partition, at most 30 days later ([Backup verify](#backup-verify)), and the next backup then starts a new base.

A backup copies the two files of `deploy/config/`, never the file of `-c` ([The copy for the backup](#install-files)). With one of them missing `backup run` is refused before the job lock (exit 2), with the fix `bigbrotr config env`, and so is one that is not a regular file (a FIFO, a device), `<path> is not a regular file, so its lines cannot be copied`: the open of a FIFO waits for a writer. The type is read on the path, so such a file there is never opened, and again on the opened file, which is opened with `O_NONBLOCK`: a FIFO put in its place between the two reads returns at once and is refused the same way.

Tests: `backup::count_without_restore`, `backup::hidden_rows_are_counted`, `backup::rows_while_the_parts_change`, `backup::unknown_part_is_copied_again`, `backup::rows_are_the_rows_of_the_piece`, `backup::delete_after_the_piece_is_written`, `backup::on_a_full_disk_to_a_folder` and `backup::on_a_full_disk_to_an_object_store` (deploy tests), `backup::only_verify_needs_disk_free_min`, `backup::backup_run_copies_only_a_regular_file`, and the unit tests `ops::backup::tests::fifo_after_the_check_is_refused_at_once` and `ops::backup::tests::env_only_a_regular_file`.

Which piece is the base of a new increment: the piece that the newest complete manifest names for that partition, never the newest folder at the target. An interrupted backup leaves a piece without its `.backup` file, and ClickHouse refuses such a piece as a base (`BACKUP_NOT_FOUND`, measured), so a base read from the folders would make every later backup of that partition fail. A partition gets a new base piece when its chain reaches 30 pieces (start value), so a restore reads a bounded chain, when a file of the chain is not at the target ("The files of a piece"), when a proof of its chain failed ([Backup verify](#backup-verify)), and from v0.5 when `maintain` compacted it, or a removal of whole months left only the present state of people in it ([data.md#present-state](data.md#present-state)), after the copy that the newest complete manifest names: `repeats.compacted_at` ([data.md#compaction](data.md#compaction)) is not the `compacted_ms` of that entry. The manifest format is settled at the tag `0.1.0` and frozen at v1.0, the first release whose backups a user keeps.

Why a new base after a compaction: a compaction is what takes the rows of a prune, and the old rows of lowered events, off the disk ([data.md#marked-gone](data.md#marked-gone)). An increment on the old chain would keep the old pieces, with those rows, for as long as the month is quiet. With a new base every backup that needs them began before the end of the compaction, so expiry removes them that many days after it, or later while a backup is kept for longer (a tag, or a proof that is late: step 1 of the retention below). The cost is at most one copy of the partition at the target, and an increment is close to it: after a rewrite that changed 400 of 400,000 rows it wrote 12.9 MB, the base 14.5 MB, because it shares only the column files that did not change (measured, ClickHouse 26.8.59.11). The largest case is `prune --marked`: maintain then rewrites every month in which it lowered an event, which is almost every month, so the backups after its compactions write each of those months whole while the old pieces wait for the end of their days. For that time the target needs room for up to one more copy of `events`, for each run of the last 35 days ([config.md#marked](config.md#marked) gives the interval of a timer). The parts cannot tell a compaction from another change, so `repeats` does.

```sql
-- what maintain runs, per table and changed partition (file:// target; an s3:// target names S3(bb_backup, '<path>'))
BACKUP TABLE bigbrotr.events PARTITIONS '202705'
  TO Disk('backups', 'pieces/events/202705/2027-05-16T0911Z')
  SETTINGS base_backup = Disk('backups', 'pieces/events/202705/2027-05-15T0910Z');
-- the partitions that exist now, and what each holds
SELECT table, partition_id, groupArray(hash_of_all_files) AS parts
FROM system.parts
WHERE database = 'bigbrotr' AND active
GROUP BY table, partition_id;
```

<a id="backup-order"></a>**Which backup is the newest.** The one that was made last. Its id is the time of its start by the clock of its host, and that clock can be wrong. So the manifest has `number`: one more than the highest number at the target, 1 for the first backup, and the order of the backups is that of their numbers. All that names a newest or an older backup takes this order: the base of an increment, the retention below, the partitions that `backup verify` proves, the older piece that stands in for a damaged month, the backup with a tag, and the one that `backup list` marks. `backup list` prints the rows by their times. When some are later than the clock of this host, it says how many (`ahead`):

- A clock was ahead when they were made. Without the number, such a backup would stay the newest until its date, and the list would name old data as what to restore.
- The clock of this host is behind. A rule by the clock ("what is later than now is old") would then mark a backup that is older than the last good one.

The age of a proof ([Backup verify](#backup-verify)) goes by the time of the backup on which it was made: the earliest of its own time, those of the backups made after it, and now. So a proof on a backup of a clock that was ahead gets old like any other, before that date and after it.

The days of the retention go by the id. So a backup of a clock that was ahead stays until its date and those days, and its pieces with it. One that a clock behind makes removes nothing, and once a newer one is complete it goes by its own early date.

Tests: `list::a_clock_that_was_ahead`, `list::a_clock_that_is_behind`, and the unit test `ops::backup::manifest::tests::the_newest_is_the_last_one_made`.

<a id="backup-changed"></a>**Which partition is copied.** What a partition holds decides, never a clock and never a number of rows. ClickHouse has a hash of each part (`hash_of_all_files` of `system.parts`, from the checksums of its files, so no data is read), and it stays the same when the part gets another name, on another host and after a restore (measured on 26.8.73.10). The manifest has one hash over those of the parts that the piece holds, sorted: `content`. Before the run copies a table it makes the same hash of the active parts of each partition. With the hash of the newest complete manifest, the partition is not copied, and the new manifest names its entry again. Else its copy is an increment on the piece of that entry. So a backup whose clock was ahead hides no change; a lightweight `DELETE` in one month, which gives the parts of every other month new names, copies that month alone; and a record that was restored from the target and takes it over copies only what changed since. A merge makes another part of the same rows, so a month with a merge after its copy gets one more increment; a closed month comes to rest within days.

A partition is copied whole, with no base, also when it holds the same: when it is new; when its chain has 30 pieces; when its piece or a member of its chain lost a file at the target; when maintain compacted it after the copy that the manifest names; and when a proof of its piece, or of one that shares a piece with it, failed. A failed proof is a mark in PostgreSQL (`backup_proof.chain_bad`, [data.md#postgresql](data.md#postgresql)) or an entry in a `PROOF.json` at the target ([Proofs](#proofs)), which is all that an installation knows after `--take-over`. A partition that is damaged in the record itself gets no new base ([Backup verify](#backup-verify), "A failed proof").

Tests: `backup::changed_by_content`, `backup::chains_on_manifest`, `backup::new_base_after_compaction`, `list::a_proof_outlives_its_backup`.

<a id="target-owner"></a>**The installation of a target.** Two installations that write to one target expire each other's pieces, and the job lock below holds only the commands of one. So a target belongs to one installation. Each record has an id, a random UUID that `migrate` writes once into the PostgreSQL table `installation` ([data.md#postgresql](data.md#postgresql)): no key, no name, no address, and it opens nothing. The first backup on an empty target writes it into `INSTALLATION.json`, and each manifest has it as `installation`. `backup run` and `backup verify` read that file first. With another id they are refused (exit 2) and change nothing. So they are with a file that does not read, and with backups but no such file; then the text says what the newest backup says: of another installation, or "the backup target holds the backups of this installation, but its file INSTALLATION.json is gone or damaged", and `--take-over` writes the file again:

```
$ ./bigbrotr backup run
error: the backup was refused: the backup target holds the backups of another
installation; nothing was written
fix: when the machine that made them is gone, or this record was restored from
them: bigbrotr backup run --take-over. Else give this installation a target of
its own: write it as BIGBROTR_BACKUP_URL in .env, then bigbrotr config env &&
docker compose up -d
```

A person chooses, never the program: only a person knows if the other machine still runs. `--take-over` writes the id of this installation in the place of the other one. From then on the backups there are its own: its expiry removes them by the rules below, and an installation that still runs elsewhere is refused at its next command. The file is read again before the manifest, before each delete of the expiry and before each proof that `backup verify` writes, so a run that is in hand while another installation takes the target over ends with exit 1, and writes and deletes nothing more there (tests `owner::taken_over_in_an_expiry`, `owner::taken_over_in_a_verify`). The first backup after it stands on the pieces of the other installation: it names again those that hold what the partition holds here, and the copies of the others are increments ([Which partition is copied](#backup-changed)). `backup list`, `restore` and `doctor` only read, so they take every target; `doctor` warns with `backup.installation`, exit 0: every record is in that state after a restore.

A restore gives the record a new id. So after every restore the backups are off until a person takes one of the two ways, as publishing is ([Restore](#restore)): the machine that made the backup can still run. Nobody has to find that out alone: `init --restore` and the last lines of `restore` say it, and the first daily backup is due with the first ticks of maintain, not at the quiet hour (`restore` forgets when that of the old installation ran). It is refused, and from then on the first screen of `status` says `setup  backup off`, `status backup` the reason and both ways. With another target in `.env` it is the first backup there. The id is not in `.env`, and `init` does not make it: a new empty data folder with the old `.env`, and a rollback on the same host, are other records too, and their first backup would expire the pieces of the first one. Tests: `owner::target_of_another_installation`, `owner::two_installations_at_once`, `install::restore_on_another_host`.

<a id="target-room"></a>**The room of the target.** The target holds the record tables, not the locators and not the statistics, but for the small copy of each removed month ([data.md#prune-stats](data.md#prune-stats)): about the record, and the versions that a month in hand had in the days that a backup is kept. In a simulation of 30 days in one month the backups of it together had 2.3 times its bytes, so the need is about the record and 1.3 times one month for each 35 days of `[resources] backups` (`backup_target_bytes` of `init` and `config check`, "a backup target needs about 216 GB, then about 25 GB a month"). `prune --marked` can need up to one more copy of `events` for these days ("Why a new base after a compaction", above). Each `backup run` lists the target at its end and says on its line `room` what it uses, what is free, and about what it will use in 30 days: the backups that expiry then still keeps, and 30 times what a day wrote since the oldest backup; the first backup copies everything, so its bytes do not count, and before the backups span a day there is no such number; then how many days each backup is kept. `status backup` shows the same line from PostgreSQL alone, with `!` when the target is full before the 30 days end. An object store gives no free bytes. A full target ends the run with exit 1: the backups before it stay, and the next run removes what this one wrote.

**A refused run.** A check that ends `backup run` or `backup verify` before its first write is a refusal, exit 2: no copy of the configuration, a credentials file that breaks its rules, a target on the file system of the data or of another installation. It is no failed backup. A complete backup of the same minute is none: the run waits for the next minute ([cli.md#backup](cli.md#backup)), and says of another installation before that wait. Its `job` row has the state `refused`, `status backup` says on its line `refused` why and what to do until a run of the same command ends after it, and the last backup stays the last backup. A target of which the backups stay away raises `BackupLate` at its time ([flow.md#alerts](flow.md#alerts)). Test `owner::refused_run_is_no_failure`.

**One writer at the target.** Every command that writes or deletes at the target holds the PostgreSQL job lock `backup`: maintain's daily backup and expiry, maintain's verify step, `backup run`, `backup verify`, `restore` and the pre-upgrade backup of `upgrade`. A command waits at most 60 s (start value) for the lock, then exits 1 and names the job that holds it; a daily job of maintain that waited as long is tried again an hour later ([code.md#maintain-jobs](code.md#maintain-jobs)). So expiry never deletes a piece that another run is writing and has not yet named in a manifest. A `BACKUP` of a killed run goes on in ClickHouse after its process and its lock ended (measured), so before expiry a run waits while `system.backups` shows a `BACKUP` to the target in `CREATING_BACKUP`, at most 1 h (start value), then exits 1 with nothing written or deleted.

**A target that does not answer.** ClickHouse asks an S3 target that does not answer 1,000 times, more than an hour for one partition, and the run would hold the job lock, and in maintain the turn of the heavy jobs, for that time with no error. So a `BACKUP` asks it 120 times (`backup_restore_s3_retry_attempts`, start value): it ends 9.5 min after a refused connection (measured on 26.8.73.10), and after about 29 min when the network drops the packets (estimate, from 2.5 min with 12 times). Not fewer: a backup that ends starts again from zero, and the first copy of 500 GB at 50 Mbit/s takes 22 h, so a run that a new start of the router ends would never come to its end on a line that has one each day. A `RESTORE` of `backup verify` asks 12 times (start value), about half a minute at a refused connection: a verify that ends loses no proof. A `RESTORE` of `restore` asks 120 times, as a `BACKUP` does: a restore does not continue, so one that ends starts again on new engines. It ends with exit 1, and its error names the partition, the answer, the command that reads the target and the way to a new restore; test `restore::a_target_that_goes_away_ends_the_restore`. When the target does not come back, the backup run ends with exit 1: its error names the partition, the answer, the backup that is not complete and the command that reads the target. The backups before it stay, the next run removes what this one wrote, and maintain tries again an hour later ([code.md#maintain-jobs](code.md#maintain-jobs)). Test `backup::a_target_that_goes_away_ends_the_run`.

**Order across tables.** maintain backs up the record tables in the reverse order of the write chain: `sessions` and `samples` first, then `sightings` and `transitions`, then `events`; and after every other table `prune_log` and `prune_stats`, so a backup that lacks a month which a removal took meanwhile has the statistics of it ([data.md#prune-stats](data.md#prune-stats)). A restored backup therefore has no sighting without its event and no session beyond the data. The opposite case remains: an event written while `sightings` and `events` were being copied is in the restored `events` with no sighting. `restore` removes those events ([Restore](#restore), [data.md#write-chain](data.md#write-chain)).

**Retention that never deletes a base in use.** Expiry runs after each backup, and also before it, so the pieces of an interrupted backup go first. Three steps:

1. The kept set: every backup of the days of `[resources] backups` ([config.md#backups](config.md#backups)), 35 by default; the newest complete backup, at any age; the newest backup whose tag starts with `pre-` (`pre-0.5.0`, taken by `upgrade`: the rollback point); the newest backup with any other tag (`backup run --tag <name>`); and, for each partition and PostgreSQL file of the newest complete backup, the newest backup on which a proof of it passed ([Backup verify](#backup-verify)), when that one holds another piece of it. The two tagged backups are kept apart, so a later manual tag never ends the rollback point. A proven backup is one of these days as long as `backup verify` runs, because each partition has its turn in 30 days and the key takes no less than 33. When the proofs are held up for longer (no room on the disk, no go-ahead of the governor), it stays at any age until a newer piece of that partition is proven: with a chain damaged at the target, the newer backups can all be damaged, and it is the last one that is known to restore. The newest complete backup stays until a newer one is complete: the expiry before a backup runs while the new backup has no manifest, and after a pause of more than these days with no tag it would delete every backup, so a run that then failed (the target stops answering, a piece is refused) would leave no backup at the target.
2. The needed pieces: the union of every piece and every chain member that a kept manifest names.
3. Delete the manifests outside the kept set first, then every piece outside the needed set, the pieces that no manifest names included, but those that a backup which does not read can name ([above](#unreadable-backup)). Before the first manifest goes, what is known of its pieces is written beside each backup that stays ([Proofs](#proofs)).

A piece is deleted only when no kept backup needs it, so an old month that receives no rows keeps its one base piece for as long as any kept backup names it. A crash between two steps leaves extra pieces, never a kept manifest without its pieces; the next run deletes them. So the plan of a `prune` says until when the newest backup holds what goes, at least the days of the key after its start, and whether that backup is proven ([cli.md#prune](cli.md#prune)). The two tagged backups keep what a later prune took out of the record, at any age: a new backup with a tag of the same sort (`backup run --tag <name>`) takes the place of the older one. So does a proven backup that is kept past its days, for each partition that it names, also one that a prune dropped since: `backup verify` proves the newer pieces, and the next backup removes the older one.

Tests: `backup::new_base_after_compaction` (v0.5). `backup_expiry_keeps_bases`: 40 simulated days with one partition unchanged since day 1, and one partition dropped by `prune --before` on day 20; on day 36 and day 40 every kept backup restores, partition by partition; no manifest after day 20 names the dropped partition, and its pieces are gone once no kept manifest names it. `backup_after_killed_piece`: a backup killed in the middle of a piece; the next backup chains on the piece of the newest complete manifest and passes; expiry deletes the unnamed piece; a restore of the new backup passes. `backup_lock_single_writer`: `backup run` started during maintain's backup waits, then exits 1 with the holder's name. `backup::failed_run_keeps_the_newest`: one backup 36 days old with no tag; a run that fails after its expiry leaves it complete at the target, and the next run that passes chains on it and then removes it. `verify::last_proven_backup_stays`: the second backup is damaged and the third one is never proven; 40 days later the first one, the last proven one, is still there and restores, and it goes once the newest one is proven.

Backup is not export: export writes open files for analysis and moving data, on demand ([cli.md#export](cli.md#export)). There is no continuous export.

Release: v0.3 (the mechanism, with a fast proof on a small data set: the tests above); v1.0 (the restore drill at size, [../EXIT.md#v1.0](../EXIT.md#v1.0))

Open: `rows` is the count of the piece as written, and `RESTORE` gives exactly that; a merge in the restored table can then remove repeat rows (`events`, `sightings`), so the verify step must count before such a merge (the tests stop the merges of the table they restore into), and the count of `doctor` after a restore (step 9 of [Restore](#restore)) can be lower than the manifest by the repeat rows. Open: the size of increments while merges and compaction rewrite parts is measured at v0.3; in a small test a merged part was copied whole into the next increment (measured). Whether one `BACKUP` statement over several tables is consistent across them is tested at v0.3; until then the order above and the clean-up of `restore` hold. The `s3://` path is checked end to end against an object store in the v0.3 CI case; only the parse of `S3(bb_backup, '<path>')` and the named collection are measured.

<a id="backup-verify"></a>
### Backup verify

A backup that is never restored is a hope. One mechanism proves it, `backup verify`, and maintain runs it every day, in bounded space, without a person. Each step holds the job lock `backup` ([Backup](#backup)):

1. **Clean first.** Each step, and maintain at its start, first drops what an interrupted step left: `DROP DATABASE IF EXISTS bigbrotr_verify SYNC` (`<database>_verify` for a record database of another name) with the drop settings of [data.md#drop-limits](data.md#drop-limits) (a restored month passes the engine's 50 GB limit) and the scratch schema in PostgreSQL. Then it creates `bigbrotr_verify` again, because `RESTORE … AS` needs the database to exist (`UNKNOWN_DATABASE` otherwise, measured). The space check of step 4 counts what is left on the disk after the drop.
2. **The partitions whose turn it is, of the newest backup.** Those with no row in `backup_proof` ([data.md#postgresql](data.md#postgresql)) go first, the newest piece first; then the partition whose last proof is oldest, whether it changed since or not. A day proves a thirtieth of the partitions, rounded up, and beyond them only those with no passed proof on this backup or on one of the last 30 days, for up to 1 h (start values): so the proofs that a pause held up (the host was off, no backup was made) come with the first runs after it, not with the turns of the next 30 days. So a month proves the backup about once, which downloads it once and the parts that are restored a second time ([Two ways](#proof-ways)): a run that filled its hour with partitions already proven would download a record of 100 GB every day, 3 TB a month. A proof whose time is later than now, by a clock that was ahead, counts as the oldest. Each partition has its turn at least once in 30 daily runs, however many of them change each day: the current month gets a new increment every day, and an order that put a changed partition first would never reach the others. One queue goes before that order, and takes no turn from it: a partition whose last proof failed is proven again as soon as the newest backup names another piece for it, at least one such partition a day. maintain brings a partition back, with its chain of pieces, into `bigbrotr_verify`, or reads its files alone when they passed a restore before ("Two ways", below): it reads every file of the piece and compares its checksum ("The files first", below), then restores it (first the empty table, `structure_only = 1`, then `SYSTEM STOP MERGES` on it, then the data: the count comes before any merge), compares the row count with the manifest, checks the checksums of every part (`CHECK TABLE`, one row per part). These four steps, files, `RESTORE`, count and checksums, are one function, and `restore` proves each partition by the same one. It then recomputes ids and checks signatures on a sample of 10,000 rows (start value), writes the `backup_proof` row and the proof at the target ("Proofs", below), then drops the scratch table. The `detail` of a failed proof starts with the step that failed: `file`, `restore`, `count`, `checksum`, `id`, `signature`; of a PostgreSQL file `blake3`, `load`, `count`. A step that cannot write the named collection, and a restore that fails for another reason than the data of the piece, writes no proof and marks no chain: it proved nothing about the chain ("A failed proof", below).
3. **PostgreSQL.** Each day it also loads the PostgreSQL files of the newest backup into a scratch schema, compares the row counts with the manifest, and drops the schema. The schema is made by the PostgreSQL migrations of this binary up to the backup's schema, and only for a backup whose schema files are those of this binary: `backup verify` refuses another backup before its lock and its scratch schema, as `restore` does ([Restore](#restore), step 6). So the files load as a restore loads them, foreign keys included: a file that fails leaves the files whose foreign keys name its table failed too, as in a restore. Each file writes a row `pg:<table>` (`partition` empty, `cycle` 0). Then it looks up each config file that the manifest names (`bigbrotr.toml`, your lines of `.env`) at the target: a missing one is named in `config_missing` of the document and makes the exit code 3, with no row and no marked chain, because the record restores without it; the next `bigbrotr backup run` copies the files again.
4. **Only with room.** Each partition is proven only when the governor says `bulk = may_start`, and restored only when free space minus the bytes of that partition stays above the history guard. One whose files passed a restore before is then proven by a read of them ([Two ways](#proof-ways)), which needs no room; with `--all` it waits like the others. With no go-ahead before the part of the day is done, the run waits, and the log of maintain says so. A partition with no room holds back no other one: the run goes on with the next, and names the one that it left in `no_room` of the document, with its size ("no room events 202704 needs 26.0 GB above the history guard"). When it could prove none, it waits ("verify waits: needs 26.0 GB above the history guard"). The restore needs that room because its table is on the disk of the record until its drop: with a month of `events` of 85 GB and `disk_free_min = auto`, the engine refuses inserts at 102 GB and history stops at 170 GB, so that month is proven only with more than 255 GB free.

<a id="proof-ways"></a>**Two ways.** Each proof reads every file of the piece and of its chain against its checksum. The restore after it says that this ClickHouse can bring the piece back, with the rows of the manifest and with ids and signatures that verify. It says the same each time while the files and the engine are the same, and it is the dear part: for a month of 12 M events, 1.73 GB in a folder, the read took 13 to 22 s, the `RESTORE` 80 to 149 s and the `CHECK TABLE` 11 s, and each `RESTORE` wrote the 1.9 GB to the disk of the record (26.8.73.10, 6 cores, a host at a load of 50). So a partition is restored at its first turn, and again when one of these changed: a file of its piece or its chain (the hash of the list `.backup`), the version of ClickHouse, the settings that its configuration gives every table, the schema files. At every other turn the files are read alone. One partition a day is restored all the same, the one whose restore is the oldest of the partitions whose turn it is: a change that nobody listed is found within days, and with at most 30 partitions every turn is a restore. `backup verify <id> --all` restores each partition.

The row of `backup_proof` has what the last restore brought back and when (`restored`, `restored_at`); a failed proof empties both. The document says of each partition which way it was (`way`: `restore` or `read`). A read is a passed proof like a restore: it moves the turn, and the words `proven` of `backup list` count it. Test `verify::a_piece_is_restored_once`.

<a id="files-first"></a>**The files first.** One damaged file at the target must never end a ClickHouse server that runs, and it can: with one changed byte in the head of `skp_idx.packed`, the small skip indexes of a part, a `RESTORE` ends the server of 26.8.73.10, exit 139 (`MergeTreeData::Transaction::commit` reads the file where nothing catches the error). It does so with a part that has no text index ([search](config.md#search) is off), once the server knows the column sizes of the table, and a `count()`, or a read of `system.columns` by anybody, is enough: a restore that counts each month ended the server at the second one (18 of 48 changed bytes, measured). A part with the text index gave an error in each try. Most other damage gives an error, and a changed byte in the data gives none: it passes `RESTORE` and `count()`. The next version can have another such file, so the rule names none: **ClickHouse gets no piece before every file of it has passed.** The setting that writes no such file (`packed_skip_index_max_bytes = 0`) covers one name of one version, and no backup that is already there.

ClickHouse writes the checksum of each file into the list `.backup` of a piece: CityHash128 (1.0.2) of the bytes as they lie at the target, over blocks of 2,048 bytes, each with the hash of those before it as its seed. Only an empty file has none, and no piece holds one. The manifest holds the BLAKE3 of the list, so the proof goes from the manifest to the list and from the list to each file. For the files of the data, the marks and the indexes ClickHouse takes the checksum that it gave the file when it wrote the part, so the read also finds a part that went bad on the disk of the server before its backup. Five small files have a checksum that is made at the backup, so damage from before it does not show: with `checksums.txt`, `columns.txt` and `columns_substreams.txt` the `RESTORE` then fails, and a changed `default_compression_codec.txt` or `metadata_version.txt` passes and changes no row (measured, a byte in six places of each file; none ended the server).

Before each `RESTORE` the process reads the lists of the piece and of its chain, the oldest first, and one listing of each: a list with another hash, a file that is not there and a file of another size end the proof with no read of the data. Then it reads every file that the `RESTORE` reads, each once. A file that a piece takes from its base is found in the list of the base by its size and its checksum, as ClickHouse finds it; a file that grew between two backups (the text of a table) has its first bytes in the base and the others in the piece, and one checksum over both. A file that the disk refuses to give (`EIO`) is damaged too. A failed proof names the file: `file: pieces/events/202603/…/skp_idx.packed has other bytes than ClickHouse wrote`. Any other error is of the target ("A failed proof", below): a read from a bucket goes on at the byte where the connection broke, and asks as often as the `RESTORE` after it, 12 times in `backup verify` and 120 in `restore`.

What it costs, for a month of 12 M events, 2.34 GB in 414 files, on 26.8.73.10 and a busy host: from a bucket on the same host 2.2 to 4.2 s, with one request for a listing and one for each file, eight at a time; from a folder, one file at a time, 3.8 s with the files in memory and 7.8 to 16.8 s from the disk; 0.5 to 1.4 s of one core for each GB, and 4 to 12 MB of memory. The `RESTORE` of that month took 30 to 35 s and its `CHECK TABLE` 3 s. Over a line each byte that is restored comes twice: a restore of 100 GB at 50 Mbit/s downloads for 9 h, not 4.4 h. In 30 days `backup verify` downloads the record once, and once more the parts that it restores.

What stays: a file that goes bad between this read and that of ClickHouse, seconds to minutes later.

Tests: `deploy::backup::a_damaged_file_ends_no_server` (each kind of file of a part, on a server of its own), `verify::verify_fails_on_each_damage`, and the unit tests of `ops::backup::files` (the checksums that ClickHouse wrote) and `ops::backup::target` (a connection that breaks).

A run that leaves a partition whose turn it is writes why into its `job` row ([data.md#postgresql](data.md#postgresql), "Backup runs"), and `bigbrotr status backup` shows it on its line `waits`: "events/202704 needs 26.0 GB above the history guard (100.0 GB free, history stops at 86.0 GB)", or that the governor gives no go-ahead.

<a id="proofs"></a>**Proofs.** The proofs of a backup stand beside its manifest, because the PostgreSQL of the machine that made them goes with that machine. `PROOF.json` (`bigbrotr.backup.proof/1`) has one entry for each piece and each PostgreSQL file of its backup that was proven: the path, the time, passed or not, and the step that failed. `backup verify` writes it after each proof, whole or not at all (a file is written beside the old one and renamed; an object store takes one `PUT`), so a run that is killed leaves the file before the proof or the one after it. A proof is of a piece, and backups share pieces, so what is known of a piece is its newest proof in any `PROOF.json` at the target; `backup run` writes what is known of the pieces that it shares into the file of the new backup, before its manifest, and before it removes an old backup into the file of each one that stays. So expiry takes no knowledge away: a month that is damaged in a backup with a tag stays damaged in the list, also when only the proof of a later backup said so. A passed proof that a later failure on the same chain put in doubt is not written there, so its part reads `not proven yet` (test `list::a_proof_outlives_its_backup`). A target that takes no file does not hold up the expiry, which gives it room: the run logs it, and the pieces are proven again at their turn. When the target takes no file, the proofs of the run stay in PostgreSQL, the run says so and exits 3. A `PROOF.json` that does not read, or that names another backup, proves nothing and stops nothing.

`backup list` reads the target alone: the manifests, these files and one listing. So it says the same words on the old machine and on a new one with empty engines, one of these for each backup:

| Words | When |
|---|---|
| `proven` | each partition and each PostgreSQL file passed its last proof, and no later piece that stands on the same one failed since: a proof reads the whole chain, so the damage can be in the shared piece |
| `proven in part: 12 of 112` | some did, and nothing is known against the others |
| `damaged: events March 2026` | the last proof of a part failed, or a file of it is not at the target; whatever the others say |
| `not proven yet` | no part has a proof |

It marks the one to take: the newest backup with no known damage but in months. A restore of it takes a damaged month from the newest older backup that has it whole ([A damaged backup](#damaged-backup)), so an older backup, though nothing is known against it, gives no more of that month and lacks all that came after it. "The backup works" is said by `status backup` only when each partition of the newest backup has passed a proof; before that it says how many did. Test `list::proofs_on_an_empty_host`.

**How far it is.** The space needed is one partition, never the whole backup (about 86 GB at most at 10 M events a day, estimate). A backup that is made is not yet a backup that is proven, so `status`, `status backup` and `doctor` show both: "last ok 3 h ago" and "last proven 12 d ago". The last proven time is the start of the oldest of the backups that proved each partition and each PostgreSQL file of the newest one: every part of the record was proven on that backup or on a later one. While a partition has no passed proof there is no such time, and they say "1 of 112 partitions not proven" in its place. When that oldest proof is 33 days old (start value: a cycle, and three days for a run that waits), the alert `BackupLate` fires with the number of late partitions, and `doctor` has the problem `backup.proven`; a partition with no passed proof counts from the oldest backup at the target that names it, or from its failed proof. So a partition that never has room is seen, though the others pass every day. Tests: `verify::a_partition_never_proven_is_late`, `ops::backup::verify::tests::as_old_as_the_oldest_proof`.

`status backup` shows "verified 41 of 112 partitions" from the rows of the current cycle: a partition counts when its row of the current cycle passed, whichever piece it proved, because the piece of the current month is another one the next day. A cycle ends when every partition of the newest backup counts; a failed partition holds it open until a new base of it passes. Tests: `verify::every_partition_gets_a_turn` and the unit test `ops::backup::verify::tests::a_turn_within_the_cycle` (200 partitions, 10 of them changed each day and one that always fails: no partition waits more than 30 days), `verify::verify_order`, `verify::a_passed_proof_is_not_made_again`, `verify::a_pause_is_caught_up`, `verify::a_partition_with_no_room_holds_back_no_other`.

**A failed proof.** The `backup_proof` row gets `result = 'fail'` and `chain_bad`: the chain of that partition is damaged at the target. The next backup starts a new base for each marked partition, copies every PostgreSQL file again, and ends every mark once its manifest is written, also that of a partition that left the record since (`prune`, `keep`): a later backup chains only on the pieces that this manifest names. `bigbrotr backup run` does it now (test `verify::backup_facts_of_real_runs`). A failed step is a `doctor` problem, a `status` warning, and the alert `BackupVerifyFailed`, sent to the notify target when it is on ([Monitoring](#monitoring)). The three end together, with the mark: the new base is not proven yet, and not damaged. Nothing is deleted at the target: the damaged pieces expire like any other.

<a id="record-bad"></a>**When the record is damaged too.** A `BACKUP` copies the files of a part and checks none of them, so a part that went bad on the data disk is damaged in each copy. The proof cannot tell this from damage at the target: in both cases a file has other bytes than ClickHouse wrote. So after each failed proof of a partition the step checks the same partition of the record (`CHECK TABLE`, with the limits of bulk work). It reads files and changes none, and it is safe for the server that runs: with one changed byte in three places of each of the 20 files of a part it named the part for each file that has a checksum, and the server went on (measured on 26.8.73.10). When the record is damaged, the detail of the proof goes on with `the data disk of this host is damaged, this partition of the record is bad too: part …`, and the row gets `record_bad` in place of `chain_bad`: a new base would copy the damage again, with the bytes of the whole month, each day. Then:

- the alert `RecordPartBroken` fires ([flow.md#alerts](flow.md#alerts)), and stays until a proof of the partition finds the record whole, or the partition leaves the record;
- the problem `backup.verify` of `doctor` says how to save the month: the last backup with a proven copy of it stays at the target at any age (step 1 of the retention, [Backup](#backup)), and a restore of it into a new data folder, on another disk, brings the month back;
- the next backups copy only what changed in that partition.

A check that does not run to its end (it is cancelled, or has no memory) says nothing, and the proof marks the chain as any other. Test `deploy::backup::a_damaged_record_is_named`.

Only an answer about the data is a failed proof: a file of the piece is missing, short or changed ([The files first](#files-first)), or ClickHouse says so with one of the codes that it gives for such a file (measured on 26.8.73.10 with files damaged by hand, in a bucket and in a folder), and `BACKUP.json` of that backup is still at the target. Any other error says nothing about the piece: a target that does not answer or refuses the key, a bucket or a disk that holds nothing any more (every file of a disk that is not mounted is missing), no memory, no space. The run then ends with exit 1 and an error that names the partition, the proofs before it stay, and no chain is marked: a mark would make the next backup copy a whole partition again, and there would be one for each partition after the first. The next run begins with that partition. How long a restore asks an S3 target that does not answer: [Backup](#backup), "A target that does not answer". Test `verify::a_target_that_goes_away_damages_nothing`.

`bigbrotr backup verify` runs the next step now; `backup verify <id> --all` proves every partition of one backup, one at a time, in the same bounded space ([cli.md#backup](cli.md#backup)). A whole restore on another host is proven on a small data set at v0.3 and at size at v1.0 ([Exit tests](#exit-tests)).

Release: v0.3 (the daily step, proven on a small data set); v1.0 (a whole cycle at size)

<a id="restore"></a>
## Restore

`restore` writes only into empty engines and never merges into a running record. One procedure serves a new host after a failure and a rollback after an upgrade; only the place of the empty engines differs.

**On a new host.** The two kept keys (`identity_key`, and `probe_key` if the write probe was on) are the only files that come from outside the backup.

```
$ mkdir -p bigbrotr/secrets && cd bigbrotr                # copy identity_key into secrets/, mode 0600
$ docker run --rm -it --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -v /mnt/big:/mnt/big -w /run/bigbrotr \
    ghcr.io/bigbrotr/bigbrotr:0.5.0 init --restore file:///mnt/usb/bigbrotr-backups --data /mnt/big/bigbrotr-data
$ ./bigbrotr backup list
$ ./bigbrotr restore 2027-05-12T0300Z                     # in tmux
$ docker compose up -d
$ ./bigbrotr doctor --full
$ ./bigbrotr backup run --take-over                       # the old machine is gone; before it no backup is made
```

`init --restore` ([cli.md#init](cli.md#init-restore)) makes the folder, `./bigbrotr` starts the two engines for the commands of the restore while `bigbrotr.toml` is the placeholder, and `restore` puts the `bigbrotr.toml` of the backup in its place and runs `config env`. Its exit code is that of the restore; when the file of the backup has an error on this host, the restore stands, and the error comes after it with exit 2. One command cannot do it all: `init` runs in a container, which starts no engine. Test: `install::restore_on_another_host` (first proven with each step by hand). What happens, step by step, is the same as by hand, which is also the way for a folder that is not empty:

1. `mkdir bigbrotr && cd bigbrotr`; the image of step 2 is that of the backup's version or a newer one, and `init` writes its `compose.yaml`.
2. `docker run --rm -it --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -v /mnt/big:/mnt/big -w /run/bigbrotr ghcr.io/bigbrotr/bigbrotr:0.5.0 init --yes --data /mnt/big/bigbrotr-data --backup <the old target>`. The second `-v` mounts the data disk at the same path, so `init` can create and measure the folder ([Install with Compose](#compose)). This writes new engine passwords and the folder layout; its `bigbrotr.toml` is a placeholder that step 7 replaces.
3. For an `s3://` target, write `secrets/backup_credentials` (mode 0600). `--backup` of step 2 has written `BIGBROTR_BACKUP_URL` into `.env`.
4. Copy the kept keys into `secrets/` (mode 0600). `bigbrotr key show` prints their npubs: compare with the old ones.
5. `bigbrotr config env` (it writes `deploy/clickhouse/users.d` with the new `admin` password and creates the folder of a `file://` target), then `docker compose up -d clickhouse postgres`.
6. `bigbrotr backup list`, which says what is known of each backup and marks the one to take ([Proofs](#proofs)), then `bigbrotr restore <id> --dry-run`, which prints the plan and writes nothing, then `bigbrotr restore <id>`, in `tmux`: a restore that stops starts again at zero ([cli.md#backup](cli.md#backup)). `restore` first reads the manifest: it holds the fingerprint of each schema file of the database that the backup was taken from (`schema_files`, the `sha256` column of each ledger, [data.md#migrations](data.md#migrations)), and `restore` takes only a backup whose fingerprints are those of the files of this binary. Another backup is refused with exit 2 before anything is written, also before the lock and the named collection: `backup <id> was made by bigbrotr <version> with other schema files … nothing was written`, and `restore` names the way on: the `compose.yaml` of that build, or a new backup of this one. `backup verify` names the new backup alone: that build refuses the record of this one, so its `compose.yaml` helps only on empty engines. Why: `restore` makes the tables from the files of this binary, the PostgreSQL files are loaded with `COPY`, which names no column, and until the tag `1.0.0` a schema change edits the one file of its engine, so the schema number of every such build is 1 ([data.md#earlier-database](data.md#earlier-database)); a backup of another content of the file would stop half way or fill the wrong columns (measured in the review of #2272: two timestamp columns of `job` loaded into each other, exit 0). A manifest with no fingerprint, of a build before this key, is refused the same way. Test `restore::backup_of_other_schema_files_is_refused`. `restore` writes the named collection `bb_backup` for an `s3://` target once it holds the job lock `backup`; `backup list` reads the target through its own process ([Backup](#backup)). `restore` holds the job lock `backup`, checks that both engines are empty and that this binary knows the backup's schema number (equal or older: a backup of a newer build of the same files is refused with `restore with the version that made the backup, or a newer one`), writes `bigbrotr.toml.restored`, runs the migrations of this binary up to the backup's schema (the tables, users, grants, profiles, views and seeded rows that each migration makes; engines that only `migrate` filled count as empty), runs the user step of `migrate` (the SQL users created with the new passwords), restores the tables with no month, loads the PostgreSQL files in one transaction, gives the record a new installation id ([The installation of a target](#target-owner)), restores each month from its piece and chain, each partition proven as it comes back ([A damaged backup](#damaged-backup)), reconciles (cursors rebuilt from sessions, relays and hosts copied between the engines where missing ([data.md#write-chain](data.md#write-chain)), relay and session ids moved above the maximum, so no id is reused; the load itself moves the sequence of each PostgreSQL table that has one, `host`, `relay` and `job`, above the loaded rows, so the next row of each takes a new id: test `restore::rows_written_during_the_backup`), and checks ids and signatures on a sample. `bigbrotr.toml.restored` comes before the first write into the engines: a folder that cannot take it stops the restore while they are empty, so the same command runs again (test `restore::unwritable_config_stops_before_the_engines`). A backup whose copy of `bigbrotr.toml` is gone at the target restores without it: the command warns, `config` of its document is `null`, and the operator writes the file by hand (test `restore::lost_config_file_stops_no_restore`).
   Then it removes the events that the backup order leaves without a sighting: for each insert day at and after the insert day of the cut, the events with no row in the restored `sightings`, and their rows of `transitions` ([Backup](#backup), [data.md#write-chain](data.md#write-chain)). It prints the count of the events ("events without a restored sighting: 1,204 removed; collect fetches them again"). They were written while the backup ran, after `sightings` was copied; collect fetches them again from the relays, with their new arrival time, like the rest of the gap.
7. `mv bigbrotr.toml.restored bigbrotr.toml`, `bigbrotr config check`, `bigbrotr config env`.
8. `docker compose up -d`, then `bigbrotr backup run --take-over` when the old machine is gone ("After a restore the backups are off", below). A backup of an older version is migrated now by `migrate`. No backup holds the locators, so `restore` writes the state `rebuilding` of each of them, from v0.4 of `by_arrival` too, with the first rows of the record. Only a whole rebuild of a locator ends its state ([statistics.md#rebuild](statistics.md#rebuild), "Locators"): maintain rebuilds each of them, `id_index` first and `by_arrival` last, and `bigbrotr rebuild <locator>` rebuilds one now. The rebuild of the marked insert days ends no state; the whole rebuild closes the marks of its table, those of the backup too. Until its state ends, a search that misses in a locator, and a page by arrival, answers "index incomplete", never "not found" and never an empty page, and `doctor` warns and names the locator (tests `restore::old_day_is_never_not_found`, `restore::locators_state_ends_by_whole_rebuild`, `restore::arrival_walk_waits_for_its_rebuild`). From v0.4 maintain also rebuilds each statistics table that the installation had: no backup holds one, so it is empty. `restore` has queued one `rebuild:<table>` row for each and written its state `rebuilding` with no day, in the transaction of its first rows ([statistics.md#rebuild](statistics.md#rebuild), the trigger "a restore"; tests `restore::queues_statistics_rebuild`, `maintain::jobs::tests::statistics_after_a_restore`). Until its rebuild ends a number is missing and never wrong: a question that needs the table answers `statistics-unavailable` ([api.md#cut](api.md#cut)), and the day job, the headline log and the ranking wait for it. The backup has the runs of the ranking and no key of them: every surface says that the ranking is computed anew, back some minutes after the statistics are complete ([statistics.md#rank](statistics.md#rank)).
9. `bigbrotr doctor --full` exits 0, with the warning `derived` while a locator is not rebuilt: every invariant 0, counts equal to the manifest less the removed events and their transitions. Without `--full` it proves less: the stored checks of the closed insert days came with the backup, so they count the record of the old host ([data.md#write-chain](data.md#write-chain)), and closed days that had no check yet are only named (`invariants_not_checked`, [cli.md#doctor](cli.md#doctor)).

<a id="restore-room"></a>**Room on the disk.** A restore that fills the disk stops after hours and starts again at zero, so its size is compared with the free space before the first write, by `--dry-run` too. The bytes of each partition are in the manifest as `RESTORE` writes them. ClickHouse says what is free, because its data can be on another disk than the one that the command sees.

- **The backup and 1.1 times its largest month do not fit**: exit 2, with the sizes. Nothing was written. At its end a restore deletes the events that the backup has with no sighting (step 6), and ClickHouse starts a `DELETE` only with 1.1 times the largest part free: with less it waits, with no error (measured on 26.8.73). The files and the log of PostgreSQL, often on the same disk, are not in this sum: 98 MB on staging, where the sum is about 121 GB.
- **It fits, and what comes after it does not**: the plan warns with the number of bytes that are missing, and the restore goes on. After it the locators and the statistics are built again; the manifest has what they took when the backup was made (`rebuilt_bytes`). And history, the rebuilds and the other bulk work wait below the history guard ([flow.md#disk](flow.md#disk)), which the plan computes for `disk_free_min = "auto"` and the largest month of the backup.

Tests: `restore::a_disk_with_no_room`, `ops::restore::tests::the_room_of_a_backup`.

<a id="restore-proof"></a>**No whole restore runs by itself.** `backup verify` reads every byte of a backup once in 30 days and restores each partition in the space of one ([Verify](#backup-verify)). What only a whole restore finds is of two kinds. A fault of this program after the data is back is the same for every installation: `deploy/staging/restore-drill` finds it on staging, once a week and at size before a release. A fault of one installation (the kept key, the credentials of the target, the image, the size of the disk) is found in minutes by the rehearsal of the guide ([restore.md](../guide/restore.md#rehearsal)), which ends with `--dry-run`. A whole restore of 100 GB would take 0.6 to 2.9 h from a target nearby and 9 h at 50 Mbit/s, and about 1.3 times the record of free disk (computed from the rates of this page); on 8 GB of memory a second pair of engines has no room beside the first.

<a id="damaged-backup"></a>**A damaged backup.** `restore` reads everything that it brings back: each partition goes through the one function of `backup verify` (the files of the piece, `RESTORE`, count, `CHECK TABLE` of every part), and a progress line counts the bytes. So it never says that a record is restored over damaged data. The check costs little beside the rest: a restore of 11.3 GB (34 M events, 102 M sightings) from an object store on the same host took 203 s without the `CHECK TABLE` and 220 s with it, 10 s of them in those statements while the restored files were still in memory; from the disk they take 40 s (measured on 26.8.73.10, a busy host). The plan of `--dry-run` compares names and sizes only, so it names a month that lacks a file and not a changed byte. What a damaged part costs:

| The part | What `restore` does | The end |
|---|---|---|
| a month of a table (`events`, `sightings`, `transitions`, `samples` …) | it takes the newest older piece of that month at the target that passes, of a backup with the same schema files; with none the month stays empty. Every other month is as in the backup | `backup 2027-05-16T0911Z is restored, with 1 damaged month; next:`, exit 3, and one line for each: `events March 2026 · as in the backup 2027-05-15T0911Z`, or `empty: no older backup has it whole` |
| a table with no month (`sessions`, `relays`, `config_log`, `imports` …), or a PostgreSQL file | the record is no record without it, so the restore stops. It takes every row of the backup out of the engines again, so the next restore starts at once | `the restore was refused: backup 2027-05-16T0911Z is damaged: relays, a part that every restore needs, cannot be brought back (…). Nothing of the backup stays in the engines`, exit 2, with the command that restores the newest older backup that may be good |

These parts come first for that reason: a damaged one ends the restore after minutes, not after the months. A lack that a listing shows refuses the restore before its first write.

A damaged month is no proof of anything any more, so before `restore` ends it makes the record say only what it can prove:

- no row of `sightings`, `transitions` or `prune_kept` names an event whose body is gone, and no journal of a cut epoch brings one back, so collect takes no id for known without its body;
- the rows of an older piece are those of before each later prune. What such a prune took out of the month goes out again: an event with no sighting in the undamaged `sightings`, and a row of `sightings` or `transitions` whose event is not in the undamaged `events`;
- an event that lost its sightings stays, and is named in `prune_kept` as one that a prune left with none ([data.md#prune-kept](data.md#prune-kept));
- the month goes out of the written window of each history session, and each relay that was collected in it or since gets a row that says that the month was asked and gave nothing ([data.md#sessions](data.md#sessions), "A lost month"). So an answer about the month is "unknown", never "not seen", and collect asks the relays for it again by itself, also where its history had reached the end;
- each damaged part gets a failed proof in `backup_proof`, so the next backup copies that month whole.

What the relays no longer hold of a lost month stays lost: its first sighting times, and the events that they deleted. Tests: `damaged::one_bad_partition`, `damaged::a_pruned_event_stays_out`, `damaged::bad_registry_stops`, `restored::damaged_month_is_asked_again`.

The gap between the backup and now is fetched again from the relays; those events get their new arrival time as first seen. This is the only thing a restore cannot give back.

**A restore brings back what was removed after the backup.** The record is as the backup holds it, so the rows of each later `prune` are there again, `prune --marked` included: `restore` ends with a line that says so, and the operator runs those prunes again (test `restore_says_what_is_back`), `prune --marked` once maintain has rebuilt the table `deletion`: before that it changes nothing and says so ([data.md#marked-level](data.md#marked-level)). A month that an older backup gives in place of a damaged one ([A damaged backup](#damaged-backup)) is as that older one holds it, so the prunes after that one run again too, and the line says it. What a `prune` by author or by id removed before the backup stays away: its row is in the backup ([data.md#stays-removed](data.md#stays-removed)).

**After a restore the backups are off** until a person says whose the target is ([The installation of a target](#target-owner)): `bigbrotr backup run --take-over` when the old machine is gone, or another `BIGBROTR_BACKUP_URL` in `.env` when it still runs. The end of `restore` says so on its line `backups`, `status backup` on its line `refused`, and `BackupLate` fires when nobody chooses.

After a restore, NIP-66 and NIP-85 publishing stay off until the operator turns them on again: a table `[census.publish]` or `[rank.publish]` that the backup has with `enabled = true` is in `bigbrotr.toml.restored` with `enabled = false`, below a comment line that names the restore; nothing else of the file changes ([security.md#secrets](security.md#secrets)). `restore` removes the NIP-66 own events of the backup: the relays can hold newer ones, so a publication that is turned on again signs each anew and sends none of the backup. It keeps those of NIP-85, because a key that is in them and leaves the floor set needs its deletion, and writes its own time beside them: the next signing dates every event after it ([nip85.md#signing](nip85.md#signing)).

**Rollback on the same host** (after an upgrade that went wrong). The live data stays untouched until the rollback is proven:

1. `docker compose down` (containers removed, data folder kept).
2. `mv compose.yaml.0.4.0 compose.yaml` (the file `upgrade` kept), and in `.env` set `BIGBROTR_DATA=./data-rollback`.
3. `bigbrotr config env` (it creates `data-rollback/clickhouse` and `data-rollback/postgres` owned by the operator; a folder that Docker created would belong to root, [Where the data lives](#data-folder)), `docker compose up -d clickhouse postgres`, `bigbrotr restore pre-0.5.0`.
4. `docker compose up -d`, then `bigbrotr doctor --full`, which reads every restored day. The backups are off: the target is still that of the record before the rollback. Once the rollback stays, `bigbrotr backup run --take-over`.
5. Only after it passes, delete the old data folder by hand.

This needs free space for a second copy of the record. Without it, restore onto another disk (set `BIGBROTR_DATA` to a folder there).

Release: v0.3 (both procedures, proven on a small data set at the stage: [../EXIT.md#v0.3](../EXIT.md#v0.3)); v1.0 (the restore at size and the rollback across stages, [../EXIT.md#v1.0](../EXIT.md#v1.0))

<a id="upgrade"></a>
## Upgrade and migrations

- v0.1 to v0.10 are build stages, names of groups of features and not versions. The first release is `0.1.0`, at the end of the harden phase; other releases follow (`0.1.1`, `0.2.0` and on), and `1.0.0` comes after it ([product.md#releases](product.md#releases)). v1.0 "validate" is the last stage and the first release that keeps data. A stage can contain migrations and new keys. From v1.0 there are no patch releases; a fix goes into the next release. The one exception: a serious security or data-loss defect ships as a patch release, with no migration and no new key.
- **Before v1.0 an installation is for trying the stage.** No stage before v1.0 promises to keep data: until the tag `1.0.0` a change of the tables needs no migration path, and a later build may need the data dropped and built again. Every other upgrade keeps the data. One that changes a table of the statistics empties that table alone, and maintain counts it again from the record; until then its answers say that they are being rebuilt ([data.md#statistics-file](data.md#statistics-file)). One that changes a view, a right, a limit or a comment of the schema, or nothing of it, touches no stored row ([data.md#views-file](data.md#views-file)). `migrate` says so and refuses to guess: on a schema that the build cannot migrate it exits 2, writes nothing, runs no user step, says why, and names the data folder to delete by its key: `migrations/clickhouse/0001_record.sql: another build made this database, and no build before the release 1.0.0 keeps data: stop the installation, delete the folder BIGBROTR_DATA (./data by default) and start again`. A schema that the build cannot migrate is a database whose ledger has a row with a fingerprint that differs from this binary's file of that number, or a ClickHouse database that another content of a file left half built: the mark of its ledger names another fingerprint, or it has tables with no ledger row and no mark ([data.md#migrations](data.md#migrations), "Run again"). Until the tag `1.0.0` every change of a table edits the one file of its engine ([data.md#fold](data.md#fold)), so that is every database that a build with other tables made; there is no other stage check. `migrate` checks the fingerprints first, before it looks for a newer database. How each development, staging and test database is made new: [data.md#earlier-database](data.md#earlier-database). From v1.0 a fingerprint that differs is exit 2 that names the migration, as for a role (the table below).
- **Nothing built on the way leaves a trail** ([README.md#no-trail](README.md#no-trail)): before v1.0 a change replaces what it changes, with every consumer, and every version mark stays 1.
- Until the tag `1.0.0` each engine has one file of its tables, `0001_record.sql`, and a schema change edits it in place ([data.md#fold](data.md#fold)). `statistics.sql` of ClickHouse makes the tables that can be counted again ([data.md#statistics-file](data.md#statistics-file)) and `views.sql` what keeps no row ([data.md#views-file](data.md#views-file)); both are edited in place always. From that tag migrations go forward only, are numbered in both engines, and a merged file is never edited. Each file declares itself `online` or `heavy`. A test fails when a rewriting `ALTER` is not declared heavy.
- The logical model of the record and the physical layout freeze at `1.0.0` ([../ARCHITECTURE.md](../ARCHITECTURE.md)). From then a schema change is a migration that keeps data; a key or partition change is a full rewrite that keeps data and needs an explicit decision.
- <a id="which-release"></a>Which release an installation can take; `bigbrotr upgrade` decides by the numbers alone. Before 1.0.0: any higher version up to 1.0.0 and its patches, so nobody passes through each corrective release; every build holds all the migrations. From 1.0.0 upgrades are supported from the release before only: the next minor release with any patch, or a higher patch of the same one, and `upgrade` refuses a jump ("1.4.0 → 1.6.0: upgrade to 1.5.0 first"). A version that is not higher is refused in both.

**The steps.**

```
$ ./bigbrotr upgrade 0.5.0
$ docker compose up -d
$ ./bigbrotr doctor
```

What happens, step by step (test `install::upgrade`):

1. `bigbrotr upgrade` with no argument names the next release. `upgrade 0.5.0` runs in the old binary. It checks that this installation can take 0.5.0 ([which release](#which-release)), downloads its `compose.yaml` and `SHA256SUMS` from the GitHub release (or reads them from a folder with `--from <dir>`, for a candidate build that is not a release yet: [cli.md#upgrade](cli.md#upgrade)), checks the checksum, takes the pre-upgrade backup with the tag `pre-0.5.0` (when a target is set; without one it says that a rollback is then impossible and asks for the version as confirmation, `--confirm=0.5.0` in a script), keeps the old file as `compose.yaml.0.4.0`, and writes the new `compose.yaml`. The new file pins every image by digest, BigBrotr's and the engines', so the engines move with the release.
2. When `upgrade` has changed `compose.yaml`, the wrapper runs `config env` at once, in the new binary (the `cli` service uses the new image), so an error of a key stops there and the roles run on. `config env` also compares the schema of the two engines, when they answer, with that of the binary: on a record that this release cannot use it exits 2, writes nothing and says the way back, the `compose.yaml` that `upgrade` kept, so no role stops for a release that would not start. Without the wrapper (`docker compose run`) `upgrade` prints it as the first command of the next ones. It writes `deploy/` and the marked block of `.env` for the new release, writes the secret files that the new release needs and that are missing and that a new one can replace ([Secrets](#secrets)), and checks `bigbrotr.toml` against the new keys: from v1.0 a renamed or removed key is an error that names the new key; before v1.0 it is an unknown key ([config.md#rules](config.md#rules)).
3. `./bigbrotr migrate --dry-run`, for a person who wants to read it first, prints each pending migration with its type, rows, disk needed and an estimate.
4. `docker compose up -d`, when no `rebuild` and no `prune` of yours runs ([below](#by-hand)): Compose pulls the new images, `migrate` applies the migrations, the roles start on the new schema.
5. `doctor` proves the result.

**An installation with no `deploy/roles/`** (made by a build that had no file for each role, or with the folder deleted) needs no step of its own. Step 2 writes `deploy/roles/`, `deploy/config/` and the mounts, and step 4 makes every role again. Where step 2 is left out, the new `compose.yaml` gives a role no file: `migrate` prints that there is no file at its path, with the fix `bigbrotr config env && docker compose up -d`, and exits 2; Compose, which has made the container of every role again by then, starts none (measured with Compose v5.8.1), and `status` says `generated files stale`; the two commands then start everything. An installation that has the folder starts without step 2 on the files of the release before, and a key that a role reads only from the new release has its default; `status` says `generated files stale`, because the block records the version, until the two commands have run. The same holds for the variable that names the file of a role ([config.md#in-a-role](config.md#in-a-role)): in an installation whose `deploy/compose.yaml` is older than it, every role runs, and a command in the container of a role takes the file for a whole one, so it can show a default as the setting. The two commands add it and make the containers of the roles again; no data is touched, and with step 2 there is nothing more to do. A rollback ([Restore](#restore)) runs the `config env` of the old `compose.yaml`: it writes `deploy/compose.yaml` again, with the files of its own table, or with no role file for a build that had none, whose `compose.yaml` mounts `bigbrotr.toml` itself. The files of the newer build stay in `deploy/roles/` and `deploy/config/`, a few KB that nothing names, and the next upgrade writes its own.

**Two versions never write at the same time.** The rule lives in the binary, not in the order in which Compose recreates services. Every role holds the PostgreSQL schema advisory lock in shared mode while it runs and reads the table `migration_announce` at each governor tick (10 s) ([data.md#postgresql](data.md#postgresql)). `migrate` compares the migrations applied in each engine with its own list, the marks of the statistics tables with `statistics.sql`, and `views.sql` with its newest run ([data.md#statistics-file](data.md#statistics-file), [data.md#views-file](data.md#views-file)); another one is pending work as a migration is. With nothing pending it exits 0 at once: it announces nothing, takes no schema lock and changes no schema, so a plain `docker compose up -d`, which starts the exited `migrate` again, never pauses collect. Four steps still run at such a start: the user step ([Secrets](#secrets)); from v0.4, the write of the table `kinds`, only when its rows are not those of the file of this build ([data.md#kind-registry](data.md#kind-registry)), and the mark of a database where collect never ran ([data.md#postgresql](data.md#postgresql), "Clean stop"), which writes only on such a database; and from v0.10, the `done` row of a heavy migration whose tables hold no part ([cli.md#migrate](cli.md#migrate)). With a migration pending:

1. `migrate` writes the announcement row, then waits for the schema lock in exclusive mode. A role takes the row as live only while a `migrate` holds its own advisory lock on a session that began before the row was written, so a row that a killed `migrate` left pauses no role; the next `migrate` deletes such a row under its lock, also with nothing pending. A role takes its shared hold on a connection named `bigbrotr <role>` (`application_name`), so step 4 names it.
2. An old role that sees the row finishes its epoch, ends its sessions, releases the lock and waits until Compose replaces it, with no write but the `role_status` row of its tick ([data.md#postgresql](data.md#postgresql)). maintain also stops its jobs and cancels its running bulk statements (a backup, a verify step, a compaction, a rebuild, the repair of a marked day, a scrub, the check of a closed insert day) with `KILL QUERY ... SYNC`, until a `KILL QUERY` finds none, and the rewrite of a heavy migration with `KILL MUTATION` ([cli.md#migrate](cli.md#migrate)). Each such statement has a query id of its database, `bulk:<database>:<kind>.<16 hex digits>` (an `OPTIMIZE` of compaction its id of [data.md#compaction](data.md#compaction)), so the cancel also finds the statements of a killed maintain, which the engine goes on with. It cancels only the statements of its own ClickHouse user `admin`: the statement that a `bigbrotr backup run` on the same database runs at that moment is cancelled too (a run that is between two statements at that moment is not cancelled), a statement of another user never. A cancel is no damage: a backup or a verify step that gets the engine's cancel (code 394) stops there, with no new base and no failed proof; the one statement after it is the `DROP` of the scratch table of a verify step, so no table of the step is left. A cancelled backup leaves a piece that no manifest names, which the next expiry deletes ([Backup](#backup)).
3. `migrate` waits at most 300 s (start value). When it has the lock, it applies the migrations, deletes the row and exits 0; Compose then starts the new roles.
4. When the 300 s pass first, `migrate` deletes the row, exits 1, and names the roles that still hold the lock and the statement maintain is cancelling. Old roles that still run, as beside a `./bigbrotr migrate`, see that the row is gone and resume as before. An `up` with a new image has removed them by then ([below](#by-hand)): Compose does not start the new roles, and `docker compose up -d` a few minutes later tries again.

A shared hold ends with its connection (a terminated backend, a PostgreSQL restart). collect sees that end at once and takes the lock again on a new connection, for up to 20 s while PostgreSQL restarts; with no hold then, with no hold within 2 s once PostgreSQL answers, or with a schema that changed meanwhile, it exits 1 with no clean stop ([collect.md#start-stop-crash](collect.md#start-stop-crash), "An upgrade"). The census ends at once with exit 1; maintain sees the end at its next tick and takes the lock at the one after. A role that ends so prints the problem `schema-lost` ("<role> lost its schema lock and ended with no clean stop", fix `docker compose ps -a <role> migrate`). PostgreSQL fences the epoch for the span before the role sees the end: the trigger `batch_fence` of the table `batch` (`migrations/postgres/0001_record.sql`) takes the schema lock in shared mode for the transaction of each `batch` row, with no wait, and refuses the row (SQLSTATE 55P03) while a session holds the lock in exclusive mode. So no epoch of any writer is acknowledged while `migrate` applies, and a transaction that wrote its row holds `migrate` off until it ends (test `migrate::batch_row_fenced_by_the_schema_lock`). The fence acts on the live table only: `backup verify` loads its copy of `batch` into a scratch schema that the same migrations make, with this trigger off, so a verify neither fails beside `migrate` nor holds it off (test `verify::verify_beside_an_exclusive_schema_hold`).

A cancel is not instant: ClickHouse 26.8 stops a running `BACKUP` only between files, and one large column file is copied to its end (measured on 26.8.59.11 with a 1.6 GiB partition: `KILL QUERY … SYNC` returned after 81 s and 97 s, and one of the two backups finished anyway). The wait of 300 s holds these cancels, so one `docker compose up -d` applies the migrations; step 4 is the path when a cancel takes longer. Test `upgrade_during_backup` (the gate at v0.3, on a small partition throttled so that the cancel takes 100 s): an upgrade started while a base backup runs applies the migrations in one `docker compose up -d`; a second case throttled past 300 s shows step 4: `migrate` exits 1, the row is gone, collect writes again within 2 ticks, and a second `docker compose up -d` applies them; the next backup and a restore pass. The exit row of the upgrade during a backup ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 12) passes only with the migrations applied in one `docker compose up -d`.

<a id="by-hand"></a>**A `rebuild` or a `prune` that a person started** runs in a container of its own, and an `up` does not end it. When the release makes tables of the statistics new, `migrate` cannot work beside it and is refused with exit 2 ([data.md#statistics-file](data.md#statistics-file)). Compose has removed the old roles by then, so no relay is read: `up` ends with `service "migrate" didn't complete successfully: exit 2`, the new roles stay `Created`, and `./bigbrotr` says that they do not run. Nothing starts by itself when the command has ended, for `migrate` has `restart: "no"` and Docker restarts no container that never ran (measured with Compose v5.8.1). So:

- Before the `up`, `docker compose --profile cli top cli` lists the commands that run in such a container, and prints nothing when there is none. `status` does not name them.
- Let the command end first, or end it with Ctrl-C. A rebuild can take hours: on staging a run of all 43 tables took 2 h 40 min, and one of three small tables 2 min 19 s (measured, 2026-12-30). A rebuild of a table that the release makes new is lost work, because maintain counts that table again.
- After a refusal: the same, then `docker compose up -d` again.

At start each role compares the last migration applied in each engine, the fingerprint of each applied migration, and `statistics.sql` and `views.sql` with its own:

| State | What the role does |
|---|---|
| equal | starts |
| database older, or a migration announced | waits for `migrate`; on an older database collect waits before it takes its lock, because the take writes tables that `migrate` makes ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 2) |
| database newer | exits 2: "schema is newer than this binary … use bigbrotr 0.N.0 or newer, or restore the backup tagged before the upgrade" |
| fingerprint differs | exits 2 and names the migration; never runs on a schema it does not know |
| `statistics.sql` or `views.sql` of another build, older or newer, or a run of it that stopped | waits for `migrate`, which gives the database the file of its own build. `status` says `SchemaBehind`, `doctor` the finding `schema.statistics` or `schema.views`, all with `bigbrotr migrate` |

**A backup before every migration.** When a backup target is set, `migrate` refuses to apply a migration unless a successful backup with the tag `pre-<its version>` exists (the version without a suffix, as `upgrade` takes it: `pre-0.4.0` for the candidate build `0.4.0-next`, [cli.md#upgrade](cli.md#upgrade)), or the installation was restored from a backup and nothing was written since, neither a migration nor an epoch (exit 2, with the command `bigbrotr backup run --tag pre-0.5.0`). One that this build does not read is no such backup ([above](#unreadable-backup)), and the message says so. A `restore` that passes its checks writes the mark of that, a `job` row `restore` in state `done` with the id of the backup; it holds while its end is newer than each row of both ledgers and than `w` of each `batch` row, so for one `migrate` with work before collect starts ([Restore](#restore), step 8): what comes in later is in no backup, so a later migration needs its `pre-` backup. A mark in the rows of the backup, of an earlier restore, stays, and the newest one counts. Tests `migrate::restored_installation_needs_no_pre_backup`, `restore::backup_verify_restores_counts`. A database without record rows needs no such backup: on a new installation whose `.env` names a target before the first `docker compose up -d`, every migration is pending and there is nothing to lose. `bigbrotr migrate --no-backup` goes on without one, and says that a rollback is then impossible. Without a target, `upgrade` has already asked.

**Heavy migrations run in the background.** A heavy migration (it rewrites old data, for example a codec change) is a ClickHouse mutation: mutations are asynchronous and do not block inserts, and rows written after it starts are already in the new form. `migrate` applies the schema part at once, and the roles keep running on the new schema. The rewrite itself waits for consent to its cost, `bigbrotr migrate --confirm=<migration>`, because it needs disk and hours; then maintain runs it partition by partition under the governor's bulk gate, like a rebuild ([flow.md#give-up-order](flow.md#give-up-order)). Until consent, collection runs and `status` shows the pending migration with its size. Only a migration that the new write path cannot run without would stop the roles; none is planned, since the record is settled at the tag `0.1.0` and frozen at v1.0.

**The promise to installers**, from v1.0:

- An upgrade from the release before never loses data: migrations go forward only, and the backup before them is taken by `upgrade` and checked by `migrate`.
- `bigbrotr.toml`: keys are only added. A renamed or removed key is an error that names the new key; it is never ignored ([config.md](config.md)).
- `--json`: the `format` field changes version when a field is renamed, removed or changes meaning ([cli.md#json-contract](cli.md#json-contract)).
- Everything else (commands, metrics, pages) can change; the release notes say what changed.

**How it is proven.** The commands and mechanisms of this section (`upgrade`, the schema lock, `migration_announce`, the backup check) are built at v0.3, each with a fast proof on a small data set at its stage: the gate tests named here, `upgrade_during_backup` included. The exit tables test the mechanism only, once, as rows 1 and 2 of v0.10: `migrate` applies the schema file of each engine to an empty database, and on a database of an earlier build it exits 2, writes nothing and names the rebuild ([../EXIT.md#upgrades](../EXIT.md#upgrades)). The proofs with data kept are rows of the v1.0 exit in [../EXIT.md#v1.0](../EXIT.md#v1.0), from a build to the same build with one more migration: the upgrade and the rollback, with the rollback steps of [Restore](#restore) in the same job; the upgrade during a backup at size. Their pass values live there.

Before v1.0 a tag and its release notes say "for trying the stage", and the binary says so at start.

The release notes have four sections: what you can do now, upgrade (migrations with type and estimate, new keys, Compose changes, which roles restart, "downgrade: restore the backup taken before the upgrade"), measured (the close numbers with their marks), known limits. They are written by hand. A release title is the number and the name of the release (`v1.0.0 · validate`); the tag is `v1.0.0`, and the program prints only the number (`bigbrotr 1.0.0`).

Release: v0.1 (forward-only migrations), v0.3 (`upgrade`, the schema lock and `migration_announce`, the backup check, each with its fast proof); v0.2 (one file of tables per engine, edited in place until the tag `1.0.0`, and `views.sql`); v0.10 (the background rewrite of a heavy migration, with its fast proof on a test file); v1.0 (the upgrade promise, the upgrade and rollback with data kept)

<a id="power-loss"></a>
## After a power loss

Nothing to type, but after [an `up` that was cut short](#cut-short). An acknowledged epoch is on the disk, or the journal of live has it whole ([flow.md#one-sync](flow.md#one-sync)), and the program repairs the rest at start:

- collect moves each cursor above W back to W at every start, and it logs how many moved; first it sends the last epochs of live again from its journal, ends the epoch of history that the stop cut, and marks the insert days of the events of that one for a rebuild of the locators; last it closes the open sessions of the unclean stop, so a stop during the repair leaves the sign and the next start repairs again. So a gap of live is asked from data that the record holds, and what history covers is what `sessions` says ([collect.md#start-stop-crash](collect.md#start-stop-crash), start step 3).
- maintain sees that the host started again and looks at the parts that ClickHouse moved aside at its start as broken. It removes those that were newer than the last sync, with a line in the log: nobody acknowledged them, or collect sends them again; another broken part of a derived table starts a rebuild of that table ([data.md#unclean-stop](data.md#unclean-stop)). Where ClickHouse syncs each insert, it also marks the last 24 h of the locators. A restart of ClickHouse alone, as in an update, marks nothing: every read answers from the first moment.
- `doctor` counts the others: a broken part of a record table with acknowledged rows is a problem.
- `migrate` makes the SQL users again. ClickHouse 26.8 writes the file of a user, a settings profile or a workload with no fsync, so a power loss can leave such a file empty or older while the ledger names its migration as applied; the password step rewrites the file of each user at every start. At each start the user step, and a run of `views.sql` before it, drops a user whose file ClickHouse cannot read (code 515: no statement on that user works until then). The user step runs again each statement of the applied ClickHouse files that makes a user, a grant, a revoke, a settings profile, the CPU resource or a workload (these two only when the server holds another definition, [data.md#global-objects](data.md#global-objects)), then sets each password ([Secrets](#secrets)). Test: `schema::users::earlier_objects_take_the_file`, its case `user_step_repairs_after_a_power_loss`. Not covered yet (#2038), because `migrate` cannot run: an empty file of a settings profile stops ClickHouse at start (code 515, exit 3), and with the file of a workload that has children lost or empty ClickHouse starts and answers no statement (`all`) or ends by a signal (`reads`, exit 139). The file of the resource or of a workload with no child comes back.

<a id="cut-short"></a>**An `up` that was cut short.** `docker compose up -d` stops the roles, makes the engines again, waits until they answer, and starts the roles last. When it ends before that (Ctrl-C, a terminal or an SSH session that closes, a power loss, `dependency failed to start`), every role and `reader` stay stopped, also after a reboot: Docker starts no container that Compose has stopped, and none that has never run. Nothing that was acknowledged is lost, but no relay is read. Then `./bigbrotr` says `collect, census, maintain and serve do not run`, and `doctor` says it too, both with the one command `docker compose up -d`: the same `up` again, which ends the change too. A role that ended with no clean stop meanwhile is down, so the verdict is `RoleDown` with that role alone, and the command is the same.

`--no-recreate` would not end the change. An `up` with a new image for the roles, ended while they stopped, can leave two containers of each role. `up -d --no-recreate` then ran the new `migrate` and started the roles of the old image, each time that it was typed (2.20.2, 2.29.4, 2.34.0 and 2.35.0). `up -d` starts the new ones, but not always the first time. That of v5.8.1 only removes the old containers: it exits 0 and starts no role, `./bigbrotr` still says that they do not run, and the same command once more starts them. A Compose before 2.29.4 can end with `Conflict. The container name … is already in use`, with 2.29.3 up to four times in a row. `docker compose down` repairs that, typed again when it ends with an error, and then `docker compose up -d`. All measured on Docker 29.10.1, in a small project with the same `depends_on`.

No form of `compose.yaml` has the roles come back by themselves. `restart: always` starts no container that has never run: with an `up` that makes engines and roles again, ended by SIGINT, the roles were still `Created` 65 s later, beside engines that answered (Docker 29.10.1, Compose v5.8.1). And, by the documentation of Docker, it would start at a reboot what `docker compose stop` has stopped, also while its data folder is [on the way to another disk](#move-clickhouse).

The operator runs `bigbrotr status` (the verdict line) and `bigbrotr doctor`. If `doctor` names a broken part of a record table, delete nothing: open an issue with the file of `doctor --report`; if the rows matter, restore into a new data folder as in the rollback steps of [Restore](#restore).

Release: v0.3

<a id="monitoring"></a>
## Monitoring and alerts

A person alone with an installation for a year must learn about a full disk, a dead role or a failed backup without typing a command, and must learn that the host itself is down. So the binary evaluates the alerts and sends them off the host.

- **The verdict.** `bigbrotr status` starts with one line: `ok`, `warn` or `fail`, with the first reason. This is the ten-second answer; `/v1/status` carries the same `verdict` (v0.6). Setup gaps never set it ([Setup gaps](#setup-gaps) below), so a healthy default installation answers `ok`.
- **The rules.** maintain evaluates the alert rules of [flow.md#alerts](flow.md#alerts) at every tick, from the status rows that collect, census and serve write in PostgreSQL every 10 s. A role with no sign of life for 3 ticks is down (`RoleDown`); one whose process lives and whose heartbeat is older than 3 ticks is late (`RoleLate`, [flow.md#late-role](flow.md#late-role)). One code path fills `status`, `doctor`, `/v1/status`, the status page and the notifications, so they never disagree. Each rule carries its `fix` (the commands to type) and a docs anchor (`https://bigbrotr.com/docs/<version>/alerts#backup-late`), shown everywhere the alert is shown.
- **Two targets, two secret files.** A chat or webhook URL is a credential, so the targets are secret files, never keys of `bigbrotr.toml` or lines of `.env`. Each is optional, and either works without the other:

  | Secret file | Variable | What maintain sends |
  |---|---|---|
  | `secrets/notify_url` | `BIGBROTR_NOTIFY_URL_FILE` | an HTTP POST with a JSON body (`bigbrotr.notify/1`) for each alert on which a person must act, when it starts and when it ends ([flow.md#sent](flow.md#sent)); `[alerts] notify = "all"` sends every alert |
  | `secrets/heartbeat_url` | `BIGBROTR_HEARTBEAT_URL_FILE` | one HTTP GET with no body every 5 minutes (start value) while the verdict is not `fail` |

  To turn one on, write the URL on one line into the file, with mode 0600, then `bigbrotr config env` and `docker compose up -d`, then `bigbrotr notify test`, which sends one test post and one test request now and prints the answer of each target ([cli.md#short-commands](cli.md#short-commands)): a wrong URL shows at once, not at the first real alert. Write it with an editor, or paste it into standard input as in the example: the URL is never a command argument, so it stays out of the shell history and the process list. `umask 077` first makes the file unreadable by others from the start. `config env` mounts each file into maintain only when it exists in `secrets/` ([Secrets](#secrets)). The file rules are in [security.md#secrets](security.md#secrets). Both are outbound connections that the operator names ([security.md#outbound](security.md#outbound)). `config check` and `status` print only which of the two is on (`notify on · heartbeat off`), never a URL.

  ```
  $ umask 077
  $ cat > secrets/notify_url          # paste the URL, press Enter, then Ctrl-D
  $ cat > secrets/heartbeat_url       # the same for the dead-man service
  $ ./bigbrotr config env && docker compose up -d
  $ ./bigbrotr notify test
  notify     ✓ 200 in 0.31 s
  heartbeat  ✓ 200 in 0.12 s
  ```
- **The dead host.** Only a service off the host can see that the host is down. A dead-man service (Healthchecks, Uptime Kuma push, or another) at `heartbeat_url` alarms when the requests stop. That covers power loss, a kernel panic, a stopped Docker daemon, a dead maintain, and a `fail` verdict (a firing `critical` alert or a stale role); a `warn` alert keeps the heartbeat. A chat or ntfy hook at `notify_url` gets one message at the start and one at the end of an alert, never the heartbeat.
- **Without `notify_url`** no alert leaves the host; without `heartbeat_url` nobody learns that the host is down. `status` and `doctor` name each one that is off on their `setup` line.

<a id="setup-gaps"></a>
**Setup gaps.** Four parts of an installation are choices of the operator that the default install leaves open: the backup target, `notify_url`, `heartbeat_url` and, from v0.10, the seeds of the ranking (`[rank] seeds`, [config.md#rank](config.md#rank)); its line reads "ranking off: set [rank] seeds, for example your own key". A backup target at which each backup is refused is a gap too, `backup off`: after a restore a person has to choose ([The installation of a target](#target-owner)). A missing one is a setup gap, not a fault: `status` and `doctor` print it on their own `setup` line, and `status --json` gives each with the steps that close it. A gap never sets the verdict or a `doctor` warning. Without this rule the default install would answer `warn` for ever and hide a real warning. With every part set, the line is not printed.

```
setup     backup none · notify off · heartbeat off
```

`BackupLate` and `BackupVerifyFailed` exist only when a target is set; a set target that fails is an alert like any other ([flow.md#alerts](flow.md#alerts)). The document field is `setup` in `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)).

```json
{ "format": "bigbrotr.notify/1", "type": "firing", "alert": "BackupLate", "severity": "warn", "verdict": "warn",
  "instance": "attic", "bigbrotr": "0.5.0", "since": "2027-05-17T08:12:00Z", "at": "2027-05-17T08:12:00Z",
  "value": "last backup 31 h ago", "says": "the backup schedule fails, or the proof of a backup does not come",
  "text": "[attic] warn · BackupLate: last backup 31 h ago · fix: bigbrotr backup run · https://bigbrotr.com/docs/0.5/alerts#backup-late",
  "content": "[attic] warn · BackupLate: last backup 31 h ago · fix: bigbrotr backup run · https://bigbrotr.com/docs/0.5/alerts#backup-late",
  "fix": ["bigbrotr backup run", "bigbrotr backup list", "bigbrotr status backup"],
  "doc": "https://bigbrotr.com/docs/0.5/alerts#backup-late" }
```

`type` is `firing`, `resolved` or `test` (only from `bigbrotr notify test`, with the alert name `Test` and no `since`); `text` and `content` hold the same one line for a person: the instance, the severity (`resolved` or `test` in its place in a post of that type), the alert with its value, the first fix and the page. An alert that ended has no fix. The line has at most 2,000 characters, the most that Discord takes in `content`: a longer value is cut there, with `…` at its end, and `value` has it whole. They are there because the common receivers read one key each and refuse or misprint a body without it: an incoming webhook of Slack or Mattermost shows `text`, a Discord webhook shows `content`, and both ignore the other keys; ntfy shows the whole body unless its URL names a field with a message template. The documentation page of the alert targets gives the URL form of each, tried against the real service before a release. `at` is the time of the change (`since` for `firing`, the end for `resolved`), so a receiver orders the posts of one alert, and maintain sends them one at a time in that order, a newer change replacing a retry that waits; `severity`, `says` and `fix` are those of the rule ([flow.md#alerts](flow.md#alerts)), `fix` as its commands. `instance` is `[identity] name` when set (v0.5), else `BIGBROTR_INSTANCE` from `.env`, which `init` writes as the name of the install folder (`bigbrotr` for `~/run/bigbrotr`); the operator may change it. Never the host name: inside a container that is the container id, which changes at each recreate. A notification names a relay by its id and host, never by its full URL, and carries no Nostr bytes and no secret.

| Endpoint | Meaning |
|---|---|
| `/healthz` | the process is alive: 200 while it answers |
| `/readyz` | the role is [ready](#ready): 200; else 503 with the reason |
| `/metrics` | Prometheus metrics, names `bb_<part>_…` after the part of the product that each measures ([code.md#metrics](code.md#metrics)), no per-relay label |
| `bigbrotr health <role>` | the answer of `/readyz`, for the Compose healthcheck: it asks the port of the role in its container, with no login and no engine; no curl in the image. Through `./bigbrotr` it asks the service of that name |

<a id="ready"></a>**Ready: one rule for every role.** A role is ready when it has taken its lock on the schema of its binary and both engines answered its last look, at most 30 s ago. Each role looks at its engines in the tick of 10 s that writes its row (collect with the signals of the governor, maintain also when it takes the schema lock), so `/readyz` answers from the memory of the process, and a health check costs the engines nothing. While a role waits for a `migrate`, or collect for a prune, it stays ready: a paused collect looks at them each time that it reads whether the wait is over. Ready asks for no work, so `docker compose up -d --wait` ends with 0 some seconds after the start, whatever the relays do: the first round of checks of a census takes up to 5 minutes, and that no round has ended yet is a fact in `status` and `doctor`, not a fault. A role that is ready and whose work stands still is found by the [verdict](flow.md#late-role), by the age of that work. Tests: `ready::up_beside_slow_relays`, `ready::up_with_no_relay_that_answers`, `late_is_ready` (live 40 s behind, as PostgreSQL holds the end of each epoch), `endpoints` of each role, `a_look_holds_for_three_ticks`, `each_tick_looks_at_both_engines`, `health_gives_the_last_look`.

The endpoints are always open: no key turns them off. In Compose they listen on the container address, never published on the host: `BIGBROTR_METRICS_LISTEN` (an address and port) sets the address, default `0.0.0.0` with the port of the role in the table of services, so a test or a second role on one host takes a port of its own. Graphs are optional: the `observe` profile adds Prometheus with its history in `${BIGBROTR_DATA}/prometheus` (a folder that `config env` creates when the profile is on) and the product rules exported as a file in `deploy/observe/rules/`; own rules go into `local/observe/rules/`. The alerts leave the host through maintain only. No Grafana dashboard ships. A Prometheus outside Compose reads the roles through a published port, which only `compose.override.yaml` opens: `services: {collect: {ports: ["127.0.0.1:9464:9464"]}}`, and the same for 9465 (census) and 9467 (maintain); the metrics hold the version (the info family `bb_build`), the verdict (`bb_verdict`) and each firing alert (`bb_jobs_alerts_firing`), so that Prometheus needs no rules file to show what `status` shows.

Release: v0.1 (`bigbrotr health <role>`), v0.2 (`/metrics`, `/healthz` and `/readyz` of collect), v0.3 (verdict, the `setup` line, alert evaluation in maintain, `notify_url`, `heartbeat_url`, `BIGBROTR_INSTANCE`, the endpoints of the other roles, the Compose health checks, `observe`)

Open: the 5-minute heartbeat and the 3-tick `RoleDown` are start values, set after the 7-day run (v1.0).

<a id="public"></a>
## Going public

serve has two access modes, `[serve] access` ([config.md#serve](config.md#serve), [api.md#access](api.md#access)):

- `"private"` (default): every request needs a token, read or operator.
- `"public"`: anonymous requests may read the public API and pages, with a budget per request and a rate limit per address; the operator view (`/status`, `/config`, SQL) still needs a token.

The peer address is never a security boundary: inside a container, a remote client can arrive with the Docker gateway address. The token is the boundary, and the port bound to `127.0.0.1` is only a second wall. `init` writes one `ops` token into `secrets/serve_tokens`. `bigbrotr open` prints `http://127.0.0.1:7070/login?token=…`; the browser exchanges it for a signed cookie that survives a restart of serve. Over SSH, forward the port first (`ssh -L 7070:127.0.0.1:7070 host`).

To make the pages public, with HTTPS from Caddy:

1. In `.env`: `BIGBROTR_DOMAIN=bigbrotr.example.org` and `COMPOSE_PROFILES=proxy`. The name must point to the host, and ports 80 and 443 must reach it. `config check` exits 2 when the profile is on and the domain is empty or no host name.
2. In `bigbrotr.toml`, in `[serve]`: `access = "public"` and `url = "wss://bigbrotr.example.org/relay"`, the address against which a Nostr client proves its key ([config.md#serve](config.md#serve)); `bigbrotr config check`. Its block `exposed` says what an anonymous reader gets and what needs a token (private messages and the data of applications too, [api.md#without-a-token](api.md#without-a-token)), the limits that protect the machine, and that an event marked deleted, vanished or expired is served as it is stored, with the command that takes its content out ([config.md#config-check](config.md#config-check)): read it before step 3.
3. `bigbrotr config env`, then `docker compose up -d`. Caddy gets the certificate by itself and forwards to serve over the `edge` network.
4. Check from another network: `curl -sI https://bigbrotr.example.org/` gives 200, and `curl -s https://bigbrotr.example.org/v1/status` gives 401.

While the profile `proxy` is on, `config env` writes `deploy/caddy/Caddyfile`, one site block with the name of `BIGBROTR_DOMAIN`; every file `local/caddy/*.caddy` is imported into it, so your additions survive `config env`:

```
bigbrotr.example.org {
	import /etc/caddy/local/*.caddy
	reverse_proxy tcp4/serve:7070
}
```

Caddy reads your additions at its start: after a change of one, `docker compose restart proxy`. `BIGBROTR_DOMAIN` is one host name (letters, digits, `-` and `.`): `config check` and `config env` exit 2 on another text, which would else be configuration of Caddy.

A test without a public name puts `tls internal` in `local/caddy/tls.caddy`: Caddy then signs the certificate with its own CA, whose root is `${BIGBROTR_DATA}/caddy/caddy/pki/authorities/local/root.crt`, and the client of the test trusts that file ([../EXIT.md#v0.6](../EXIT.md#v0.6) row 7).

**The container of Caddy.** It runs as `BIGBROTR_UID`, which owns `${BIGBROTR_DATA}/caddy`, with a read-only root and a small tmpfs for the copy of its configuration. As root with `cap_drop: [ALL]` it cannot open that folder, whose mode is 0700 (measured on `caddy:2.10`: it exits at its start). `NET_BIND_SERVICE` is a capability of the file of its binary: without it in the container the binary does not start (`operation not permitted`, measured). The `edge` network has the IPv6 of the `default` one ([The network](#network)): without it a visitor over IPv6 is refused where Docker runs with no userland proxy (measured), and else arrives with the gateway address, so that all of them share the quota of one address. Caddy reaches serve over IPv4 (`tcp4/`), because serve trusts the declared IPv4 subnet.

Tests: `serve::serve_starts` (serve healthy on `127.0.0.1` alone, its metrics on 9466), `serve::public_behind_proxy` (the image of the build behind Caddy with its internal CA, the WebSocket of the relay too), `config_env::proxy_needs_domain`, `config_env::proxy_files`.

serve trusts `X-Forwarded-For` only by the one rule of [security.md#public-mode](security.md#public-mode) (the declared `edge` subnet without its gateway address, plus `trusted_proxies`), so per-address quotas see the real visitor. The address only keys those quotas; access never depends on it. The operator keeps using `127.0.0.1:7070` (the port is `BIGBROTR_HTTP_PORT` of `.env`) or the public name with the token.

Release: v0.6

<a id="troubleshooting"></a>
## When something goes wrong

What comes from relays (bad signatures, slow relays, closed sockets, refusals) is not a system error: it becomes a session outcome and a counter, never a crash. Each alert has its own anchor on the page `https://bigbrotr.com/docs/<version>/alerts`, with the same `fix` as `status` ([flow.md#alerts](flow.md#alerts)).

| Symptom | Where you see it | Likely cause | First action |
|---|---|---|---|
| Disk filling | `DiskLow`; `status`: days before the history guard | the record grows faster than planned, or other files share the file system | `bigbrotr status disk`: growth, who uses the file system, partitions that can be dropped now with sizes, and the ways forward below |
| Disk full: live paused | `status`: collect paused at the collection guard | as above, and nobody acted | free space or move the data ([Move](#move-clickhouse)); collection resumes within 60 s by itself. To free space now: `prune --before <month>` drops whole months at once; other prune forms rewrite partitions and free space only above the history guard ([cli.md#prune](cli.md#prune)). To stay within the disk: `keep = "<size>"` (v0.4), a size that counts all ClickHouse data and leaves the history guard free ([config.md#keep](config.md#keep)) |
| History stopped for hours | `HistoryCreditZero` with `history speed 0 %` | parts above 300, merges saturated, or disk below the history guard | `bigbrotr status history`; often waiting for merges is enough |
| Falling behind | `status collect` says what limits collect, and with `-v` it names the bottleneck; the `history` line of `status` and `relay show` show what is not yet covered; `coverage` per month from v0.4 | history bandwidth, merges, or relays beyond the live budget | the bottleneck line says what limits; relays beyond the live budget get the daily `req` revisit; raise `memory` to give them live sockets |
| High live lag | `LiveLagHigh`, and above 30 min `LiveStopped`; `status`: live lag > 5 s | the value of the alert and `status collect` say it: mostly the database on a slow disk (fsync) | when the chain takes seconds the disk cannot keep up; move the data to an SSD, and `bigbrotr doctor --probe` measures the one that it has |
| No sync of the disk | `DiskSyncLate`; `docker compose logs collect`: `the disk did not take every row` | a disk that hangs or fails, or a program that writes without an end on it | `sudo dmesg --level err,warn`. No event is lost: PostgreSQL keeps those of live until a sync ends well ([flow.md#one-sync](flow.md#one-sync)); do not empty its data folder |
| One relay floods | `SeenOnNoOtherHigh`; `bigbrotr relay show <url>` | one relay alone gives more than 25 % of the bodies that live made new in the last 24 h | with free space above `DiskLow` nothing urgent: you decide to keep it, ask for fewer kinds, or `relay block`. Nothing closes one relay for its size ([flow.md#give-up-order](flow.md#give-up-order)) |
| Relays time out that another host reaches at once | `bigbrotr relay show <url>`: `timeout` at each attempt | `BIGBROTR_MTU` in `.env` above the MTU of the host's path to the internet (`ip route get 1.1.1.1` names the device, `ip link show <device>` its MTU), or a path below 1280 | remove the line (MTU 1280); for a path below 1280, `BIGBROTR_IPV6=false` and `BIGBROTR_MTU` of that path; then `bigbrotr config check`, `bigbrotr config env` and `docker compose up -d` ([config.md#reload](config.md#reload)); `up -d` makes the network again and restarts the stack ([The network](#network)) |
| Relays with only an IPv6 address get no session | `bigbrotr status census`: the vantage holds `v4` only; `bigbrotr relay show <url> --checks --type open`: `unknown` with reason `monitor`, a local fault, so the relay keeps its health ([census.md#canary](census.md#canary)) | `BIGBROTR_IPV6=false` in `.env`, or no IPv6 route on the host | none while the host has no IPv6; once it has, remove the line, then `bigbrotr config check`, `bigbrotr config env` and `docker compose up -d` ([config.md#reload](config.md#reload)); `up -d` makes the network again and restarts the stack ([The network](#network)) |
| `docker compose up` stops at the network | its error: `could not find an available, non-overlapping IPv6 address pool`, `Cannot read IPv6 setup for bridge`, or `failed to parse com.docker.network.driver.mtu value` | Docker older than 27 (the first error); `BIGBROTR_MTU` below 1280, or a kernel without IPv6 (the second); `BIGBROTR_MTU` not a number (the third) | Docker 27 or newer from Docker's own packages ([Install with Compose](#compose)); else `BIGBROTR_MTU` a number of 1280 or more, or `BIGBROTR_IPV6=false` in `.env`, which reaches no relay that has only an IPv6 address, then `bigbrotr config check`, `bigbrotr config env` and `docker compose up -d` ([config.md#reload](config.md#reload)); `up -d` makes the network again and restarts the stack |
| `docker compose up` stops at a port: `port is already allocated`, or `address already in use` | its error, with the port; the roles beside that service stay `Created` or `Exited` | another program of the host, or another installation, has the port of serve (7070), that of SQL (8123), or 80 or 443 with the profile `proxy` | a free port in `BIGBROTR_HTTP_PORT` or `BIGBROTR_SQL_PORT` of `.env`, then `bigbrotr config env` and `docker compose up -d`; 80 and 443 have no other port: end the other program |
| No role runs, and `./bigbrotr` says `collect, census, maintain and serve do not run` | `docker compose ps -a`: the roles are `Exited` or `Created`, and the engines `healthy` | a `docker compose up -d` ended before it started them: Ctrl-C, a closed terminal, a power loss ([more](#cut-short)); or somebody stopped them | `docker compose up -d`, and once more if it still says so. When it ends with `Conflict. The container name … is already in use` (Compose before 2.29.4): `docker compose down`, again when it ends with an error, then `docker compose up -d`. `down` removes the containers with their logs and the network, and touches nothing in the data folder |
| `docker compose up` stops at the network: `container … is not connected to the network`, also when typed again | its error; `docker compose ps -a`: every service is `Exited`, the engines too | an `up` that made the network again (a change of `BIGBROTR_MTU` or `BIGBROTR_IPV6`) ended while the services stopped: Compose had taken their containers off the network (measured with Compose v5.8.1) | `docker compose down && docker compose up -d`: it makes the network and every container again, and touches nothing in the data folder |
| `docker compose up` ends with `dependency failed to start`, and no role runs | its error, with the engine that `is unhealthy`; `docker compose ps -a`: the roles are `Exited` | an engine was made again and did not answer within its 30 checks (150 s): a slow disk, or a large record that it reads at its start. The roles stopped before it, and Compose starts them only after it | `docker compose logs <engine> --tail 50`; when `docker compose ps` calls the engine `healthy`, the same `docker compose up -d` starts the roles |
| `docker compose up` stops at the network `edge`: `Pool overlaps with other one on this address space` | its error | another network of the host, or another installation, has the subnet | a free one in `BIGBROTR_EDGE_SUBNET` of `.env`, then `bigbrotr config env` and `docker compose up -d` |
| An engine does not answer | `EngineDown`, or `cannot reach ClickHouse` or `cannot reach PostgreSQL` from a command | its container was stopped, or it does not start | `docker compose up -d --no-recreate clickhouse` (or `postgres`), which starts it when it does not run; else `docker compose logs clickhouse --tail 50`, where the engine writes its warnings and errors |
| The views, the rights or the tables of the statistics are of another release: `SchemaBehind` | `status`, `doctor` | an upgrade or a way back whose `migrate` did not run or stopped in the middle | `bigbrotr migrate`, or `docker compose up -d`, which runs it; no row of the record is lost |
| `migrate` is refused: this release has other columns in tables of the statistics | `migrate` | the numbers of months that `prune` removed stand only in rows of the old tables ([data.md#statistics-file](data.md#statistics-file)); nothing was changed | the release that ran before goes on with everything; to go forward, give these numbers up there with the commands that the message names, then upgrade again |
| The release cannot use the record: `SchemaRefused` | `status`, `config env` | an upgrade that skipped what its notes say, or a build of another schema | the fix that `status` prints: the `compose.yaml` that ran before, kept as `compose.yaml.<version>`, then `bigbrotr config env` and `docker compose up -d`; nothing of the record was changed |
| collect restarts again and again | `RoleDown`; `docker compose ps`: restarting | out of memory for the relays and the rate | `bigbrotr config check` shows the need; raise `memory`, or narrow `relays` |
| An engine starts again and again, and every role loses its connections | `PostgresRestarts`, `ClickHouseRestarts`; the log of the engine (`terminated by signal 9` in that of PostgreSQL) | the engine works beyond its part of `memory`, so the kernel ends its processes | the part of that engine by hand in `[resources.memory_parts]` ([config.md#shares](config.md#shares)), or a larger `memory`; then `bigbrotr config env`, `docker compose up -d` |
| ClickHouse answers, and a role stores or reads nothing | `ClickHouseBusy`, with the users whose statements run | another program runs statements in this ClickHouse, more than the places that are free ([Places](#places)) | stop that program; `docker compose restart --no-deps clickhouse` ends every statement, and no stored row is lost |
| Rejected inserts | `InsertRejected` | free space below `disk_free_min`, or too many parts | free disk; collection resumes by itself |
| No backup target | the `setup` line of `status` and `doctor` | the default install sets none | set `BIGBROTR_BACKUP_URL` in `.env`, `bigbrotr config env`, `docker compose up -d` ([Backup](#backup)) |
| Backup late | `BackupLate` (only with a target) | a full target, wrong S3 credentials, the target disk not mounted, a backup that keeps waiting for the job lock | `bigbrotr backup run` prints the error; `bigbrotr doctor`. Target disk not mounted: `config check` and `doctor` name the folder that Docker made in its place, owned by uid 0, and ask first `is its disk mounted?`: mount the disk, then `docker compose restart --no-deps clickhouse maintain`, because a running container keeps the folder that it started with (without `--no-deps` Compose restarts every role); the `chown` is for a folder that is on the right disk |
| Backup verify failed | `BackupVerifyFailed`; a `doctor` problem | a damaged piece at the target; the chain of that partition is marked bad | `bigbrotr backup run` starts a new base for that partition now; then `bigbrotr backup verify` proves it; delete nothing |
| A role cannot write its data folder | `config check` exits 2, `doctor` has a problem `wrong folders`: a bind folder not owned by `BIGBROTR_UID` | Docker created a missing bind folder as root, or another account copied it | the `chown` command that `doctor` prints, then `bigbrotr config env` and `docker compose up -d` ([Where the data lives](#data-folder)) |
| An upgrade stops at `migrate` | `migrate` exit 1: roles still hold the schema lock after 300 s | maintain was cancelling a long backup or verify step; no role runs until `migrate` has passed | `docker compose up -d` again a few minutes later ([Upgrade](#upgrade)) |
| An upgrade stops at `migrate`: a rebuild or a prune that a person started writes the statistics | `migrate` exit 2; `docker compose --profile cli top cli` shows the command; the roles are `Created` | the release makes tables of the statistics new; nothing was changed, and no role runs until `migrate` has passed | let the command end, or end it with Ctrl-C, then `docker compose up -d` ([more](#by-hand)) |
| Clock offset | `ClockOffset` | no NTP on the host | install chrony or systemd-timesyncd; the census signs again after one or two rounds with the right clock, and announces each relay after its next check |
| Generated files stale, or the configuration not applied | `status`, `config check`, a warning of `doctor` | `bigbrotr.toml`, `.env`, the list of files in `secrets/`, `ch_admin` or, from v0.4, `identity_key` changed after the last `config env`; or `config env` ran and `docker compose up -d` did not | `bigbrotr config env`, then `docker compose up -d` ([config.md#reload](config.md#reload)) |
| A role does not start: `bind source path does not exist` | `docker compose up -d` or `docker compose restart` | a file of `deploy/roles/`, or the folder `deploy/config/`, was deleted by hand while a container named it; or a new release needs a secret file that is not there yet (`secrets/ch_reader_public`, `secrets/serve_cookie_key`); or `COMPOSE_PROFILES` got `proxy` and `config env` did not run after it (`deploy/caddy/Caddyfile`) | `bigbrotr config env`, then `docker compose up -d` |
| `compose file "deploy/compose.yaml" … is invalid: … no such file or directory` | every `docker compose` command and `./bigbrotr` exit 1 | `deploy/` was deleted, and `COMPOSE_FILE` in `.env` names its file | `COMPOSE_FILE=compose.yaml ./bigbrotr config env`, which writes `deploy/` again, then `docker compose up -d` (measured with Compose v5.8.1: the value of the shell wins over the line of `.env`) |
| `required variable BIGBROTR_MEM_… is missing a value: run bigbrotr config env` | every `docker compose` command and `./bigbrotr` exit 1, `./bigbrotr config env` too | the block of `config env` in `.env` was deleted or cut, and Compose reads the memory limits from it | in the install folder: delete what is left of the block, with its marks, then `docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr -e BIGBROTR_SECRETS_DIR=/run/bigbrotr/secrets ghcr.io/bigbrotr/bigbrotr:0.5.0 -c bigbrotr.toml config env` (with your version), which needs no Compose and writes the block again, then `docker compose up -d` (test: `generated::a_lost_block_comes_back`) |
| `not applied` stays after both commands | `status`, `config check` | a file of `deploy/roles/` was changed by hand and its role started on it: `config env` wrote the file again, and the name did not change, so Compose made no container again | `docker compose restart <role>`: the role reads its file again ([config.md#reload](config.md#reload)) |
| A relay gives no events | `bigbrotr relay show <url>` | AUTH required, waiting (rate limit) or refuses this installation (class `refused`), unreachable from this installation (`down`) | the session outcome and the census state say which ([census.md#refused](census.md#refused)) |
| Search off by itself | `TextIndexStopped`; `status`: "text index stopped: not enough memory" | an insert, a merge or the build of the index did not fit into the memory of ClickHouse ([config.md#search-guard](config.md#search-guard)) | set `[search] enabled = false`, then `bigbrotr config env && docker compose up -d`; for search, raise `memory` to the row of [config.md#search-cost](config.md#search-cost), set `enabled = true` and run the same again |
| Search by id: "index incomplete" | `DerivedLag` | locators rebuilding after a restore or a power loss | wait for maintain; the answer is not "not found" by design |
| `doctor` exits 3 | the invariants or detached parts; `RecordPartBroken` for a broken record part | a broken invariant: bug, corruption or a lying disk | delete nothing; `bigbrotr reconcile`, then `bigbrotr scrub`; open an issue with the file of `doctor --report` |

Release: v0.3

<a id="handover"></a>
## Taking over an installation

A second person finds the install folder and nothing else. The folder explains itself:

1. Read `README` (written by `init`): what the folder is, the table of its files, the docs URL of this version.
2. `bigbrotr status`: the verdict line, what each role does, the alerts with their fix.
3. `bigbrotr doctor`: the full check, including where the data lives (`BIGBROTR_DATA`), the backup target and its last proof, and whether the two alert targets are on (`secrets/notify_url`, `secrets/heartbeat_url`; the URLs are never printed, so ask the previous operator, or the receiver's account, where they point).
4. `bigbrotr key show`: which keys this installation has on the network, which roles use them, and where their off-host copies must be.
5. `bigbrotr config check`: what `bigbrotr.toml` collects, each value as written or default.

Everything needed to run the installation is in the folder, the backup target and the off-host copy of the keys. Nothing lives in a shell alias or in the previous operator's head.

A second person with another Unix account cannot read `secrets/` or edit the files, because they belong to `BIGBROTR_UID`. Make them theirs once, with the stack stopped: `docker compose down`, `sudo chown -R <uid>:<gid> .` and the same for the data folder when `BIGBROTR_DATA` is outside the install folder, set `BIGBROTR_UID` and `BIGBROTR_GID` in `.env`, then `bigbrotr config env` and `docker compose up -d`.

Release: v0.3

<a id="remove"></a>
## Remove an installation

Everything of an installation on the host is in two folders, and nothing of it is under `/var/lib/docker` but the images:

1. `docker compose down --rmi all` in the install folder: the containers, the networks and the image names of this installation go. The name of an engine image goes also when another project of the host uses it: a container that runs keeps its image, and the next start of that project downloads the image again when no other name holds it.
2. `docker rmi` with the image that ran `init`: the services run another one, so Compose does not know it.
3. Delete the install folder, and the data folder when `BIGBROTR_DATA` is outside it. The files belong to the operator, so `sudo` is needed only for a data folder in a folder of root, such as a mount point.

What stays outside the host: the backups at the backup target, until the operator deletes them there; the off-host copy of the keys; the checks at the receivers of `notify_url` and `heartbeat_url` (a dead-man service alarms when the requests stop: remove the check there first). The events that an installation published stay on the relays that took them; no command of BigBrotr removes them.

To start again with other answers: the same steps, then `init` in an empty folder; `init` never overwrites a file ([cli.md#init](cli.md#init)).

Release: v0.3

<a id="exit-tests"></a>
## Exit tests

The operator paths of this file are proven by rows of the exit tables: fast checks at the stage that builds a path ([../EXIT.md#v0.3](../EXIT.md#v0.3), [v0.4](../EXIT.md#v0.4), [v0.6](../EXIT.md#v0.6)), and the long proofs at the last stage ([../EXIT.md#v1.0](../EXIT.md#v1.0)). [../EXIT.md](../EXIT.md) holds every row and every pass value; this table only says which table proves which path, and keeps no second copy.

| Path | Fast check | Long proof | What it proves |
|---|---|---|---|
| Install on a clean host as a non-root user | [v0.3](../EXIT.md#v0.3), row "Install on a clean host" | — | `init --yes` and `docker compose up -d` as the operator's uid; every role reads its secret files; the data folder belongs to the operator; what v0.3 keeps is readable through `event` and `sql` |
| Backup, verify, restore on an empty host with new engine passwords | [v0.3](../EXIT.md#v0.3), on a small data set | [v1.0](../EXIT.md#v1.0), the restore drill at size | the steps of [Restore](#restore), the removal of events without a restored sighting, `doctor` exit 0 |
| Retention keeps bases | [v0.3](../EXIT.md#v0.3), row "Retention keeps bases" | — | `backup_expiry_keeps_bases`, with a dropped partition ([Backup](#backup)) |
| Alerts leave the host | [v0.3](../EXIT.md#v0.3), row "Alerts leave the host" | — | `notify_url` and `heartbeat_url` from a running stack ([Monitoring](#monitoring)) |
| Estimate check | — | [v1.0](../EXIT.md#v1.0), in the 7-day run | the bytes per event that `init` printed ([Sizing](#sizing)) |
| Smallest supported memory | [v0.3](../EXIT.md#v0.3), row "Smallest memory" | [v1.0](../EXIT.md#v1.0), the 72 h run at the smallest memory | the `"3GB"` floor of [Sizing](#sizing) |
| Export round trip | [v0.4](../EXIT.md#v0.4), row "Export round trip" | [v1.0](../EXIT.md#v1.0), the full-density month through export and import | `export` of a cut, then `import` into an empty installation: the same rows and `bb.*` counts |
| Going public behind the proxy | [v0.6](../EXIT.md#v0.6), row "Going public behind the proxy" | — | the steps of [Going public](#public) |
| Engine tests on the target disk class | — | [v1.0](../EXIT.md#v1.0) row 8, the owner's run on the target disks | the scope is stated once, in that row; its disk probe scripts are files of `tests/acceptance/` |
| Security and containers | [v0.3](../EXIT.md#v0.3), row "Security exit tests" | [v1.0](../EXIT.md#v1.0), the security review of the whole | `secrets_readable_under_compose`, the container settings check ([security.md#exit-tests](security.md#exit-tests)) |
| Upgrade, rollback, upgrade during a backup | [v0.3](../EXIT.md#v0.3), row "Upgrade and rollback" and the gate; rows 1 and 2 of [v0.10](../EXIT.md#v0.10) | [v1.0](../EXIT.md#v1.0), the upgrade and rollback with data kept, and the upgrade during a backup at size | [Upgrade](#upgrade) and the rollback steps of [Restore](#restore) |

The tests named in this file that the gate runs: `backup_expiry_keeps_bases`, `backup_after_killed_piece`, `backup_lock_single_writer` ([Backup](#backup)), `upgrade_during_backup` ([Upgrade](#upgrade)).

Release: v0.3, v0.4 and v0.6 (the fast checks), v1.0 (the long proofs)

Open: a restore time objective is written after the restore test on the target disks (v1.0).

The study "Parquet types" measured every type of `events` and `sightings` on one test corpus month: each round-trips through Parquet with equal per-column digests ([../../DECISIONS.md](../../DECISIONS.md)). Open: the full-density round trip, a row of [../EXIT.md#v1.0](../EXIT.md#v1.0) (row 6).

<a id="more-than-one-host"></a>
## More than one host

One host is the product. Each role needs only two addresses, `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, so the code does not stand in the way of a second host; the support does not exist until its trigger.

| Layout | Status |
|---|---|
| serve or the engines on a second host | a later row ([ROADMAP.md](../../ROADMAP.md)): one host is measured too small for serve beside collect. An engine there can be on a public address that changes, so each role then resolves the engine hosts of the dial guard again while it runs, not once per start ([collect.md#dial-guard](collect.md#dial-guard)) |
| two collect roles on one database | not supported: a stated limit. The dedupe map and the flow control live in the RAM of one process. |
| two census or two maintain roles on one database | not supported: a stated limit (double probes, double jobs); a second census exits on its advisory lock ([census.md#life-cycle](census.md#life-cycle)) |
| a cluster of ClickHouse nodes | not on the plan |
| more observation points | many independent installations |

Release: later

<a id="reserved"></a>
## Reserved rows

These are configuration and documentation, not code. Each comes back when its trigger happens.

| Row | What it would be | Trigger |
|---|---|---|
| Roles under systemd with external engines | the static binary as the four roles, with a systemd template, the grants SQL and the ClickHouse config printed for the user's engines; the dial guard resolves the engine hosts again while a role runs, as for a second host ([#more-than-one-host](#more-than-one-host)) | a user cannot run Compose |
| Read replica | a ClickHouse replica that serve reads from | reads of a real installation slow the writer despite the reader limits |
| Object storage disk | a ClickHouse S3 disk for old partitions | a real installation outgrows its local disks |
| Helm chart, Kubernetes | a chart for the same services | a user runs Kubernetes and asks |
| Homebrew, apt, Nix packages | packages of the static binary | a package maintainer offers to keep one |

Release: later

<a id="hardening"></a>
## Container hardening

- BigBrotr containers run as the operator's uid and gid (`BIGBROTR_UID`, `BIGBROTR_GID`), never as root, with a read-only root file system, a small `/tmp` tmpfs, all capabilities dropped, and `no-new-privileges`.
- The engines run as the same uid on their bind-mounted data folders, with `no-new-privileges`. PostgreSQL publishes no port; ClickHouse publishes only its HTTP port, on `127.0.0.1`, and every user that can log in through it needs a password: the one user without a password, `canon_loader`, is accepted only from inside the ClickHouse container ([compose.yaml](#compose-yaml)).
- Every image is pinned by digest in the release `compose.yaml`. Each service that stays up has a memory limit, and each service gets only its own secrets.
- The `proxy` service keeps only `NET_BIND_SERVICE`; it is on the `edge` network only, so it reaches serve and nothing else.
- Relay sockets never reach private, loopback or reserved addresses, so a relay URL cannot reach the engines (dial guard, [security.md#dial-guard](security.md#dial-guard)).

A CI test starts the release `compose.yaml` as a non-root host user and checks these settings on the running containers ([security.md#containers](security.md#containers)).

Release: v0.3

<a id="signed-releases"></a>
## Signed releases

Each release attaches the image digest (`image-digest.txt`), the static binary of each machine, `compose.yaml` (with every image digest), `install.sh` ([the short line](#one-line)) and `SHA256SUMS`, which names every other file of the workflow; `bigbrotr upgrade` checks `compose.yaml` against `SHA256SUMS`. Each push run of hosted CI keeps the same two files for its image `dev-<sha>` as run artefacts: the candidate build that `upgrade --from <dir>` takes before a tag ([cli.md#upgrade](cli.md#upgrade)). From v0.7 each release also attaches an SBOM (SPDX JSON) for the image and for each binary, and every artefact and the image carry a build provenance attestation signed by the release workflow (GitHub artifact attestations, Sigstore), so a user can check origin, not only integrity. It needs GitHub CLI 2.68.0 or newer from <https://cli.github.com> (the package of Debian 13, 2.46.0, has no `attestation`) and one `gh auth login` with any account of GitHub: without it `gh` checks nothing and ends with 4. The image before `init`, then the file that `init` wrote, in its folder; the name of the tag refuses the signed files of another version:

```
$ gh attestation verify oci://ghcr.io/bigbrotr/bigbrotr:0.7.0 --repo BigBrotr/bigbrotr --source-ref refs/tags/v0.7.0
$ gh attestation verify compose.yaml --repo BigBrotr/bigbrotr --source-ref refs/tags/v0.7.0
```

Each ends with 0 and prints `Verification succeeded!`, with `.github/workflows/release.yml` as the signer workflow. `compose.yaml` pins every image by its digest, so nothing else is to check. Any other file of the release is checked in the same way. An error means that the bytes are not those of that release: do not start them.

- **The SBOM.** `bigbrotr-<version>-<target>.spdx.json` for each binary and `bigbrotr-<version>-image.spdx.json` for the images, SPDX 2.3, written by `release-sbom` from the `Cargo.lock` of the commit. Each names its subject by its SHA-256 (the binary; for the images, the digest of the image of the tag, that of the runtime image, and the binaries in them) and lists every crate of `Cargo.lock` with its version, its checksum and what it depends on. A binary holds fewer crates: the lock also has those of the tests and of other systems, so a scanner that reads the SBOM can name a crate that no BigBrotr binary holds. What is in a binary and in no lock, the Rust standard library and the musl C library, comes from the image of the toolchain, which the SBOM names by its digest in the `Dockerfile`. The fonts of the web pages are not listed, and the document says so.
- **The signature.** `release.yml` signs the SHA-256 of each file, `SHA256SUMS` and the SBOMs too, and the digests of the image of the tag and of the runtime image. It says which workflow made the bytes, from which commit. `SHA256SUMS` alone finds a broken download; who can change a file of the release can also write a new sum.
- **The check.** The last job of `release.yml` reads the files from the draft release, as a user gets them, and runs `release-verify`: every file is there and fits `SHA256SUMS`, each SBOM lists each crate of the lock and names the toolchain, the binaries and the images by their sums, and each file and image has a signature of `release.yml` for that commit. A red job means: do not publish the draft; the images have their names in the registry by then, but no release names them. Test: `builds::release_verify_names_each_fault`.
- **Before a tag.** `gh workflow run release.yml --ref dev -f dry_run=true` makes and checks every file and publishes nothing; `-f draft=true` runs the whole chain, the signatures too, under the name `draft-<12 digits of the commit>`, which no tag has. Those images are public and the log of the signatures keeps its entries, so it is for a change of the chain, not for each release.

`cargo audit` and the dependency rules are in [code.md](code.md).

Release: v0.3 (`SHA256SUMS`), v0.7 (attestations and SBOM)

<a id="staging"></a>
## Staging instance

The project runs a staging instance on the development VM, under `/data/staging`, from the first stage; its install folder (its `compose.yaml`, `.env`, `bigbrotr.toml` and `secrets/`) is `/data/staging/current`, and so for `/data/staging-2` and `/data/staging-3` at v1.0. Each install folder's `.env` sets `COMPOSE_PROJECT_NAME` (`bigbrotr-staging`, `bigbrotr-staging-2`, `bigbrotr-staging-3`), because the folder name `current` would name the project. It is test equipment, not a service: nothing on it is public and it holds no production credentials. Its data lives on `/data`, the redundant pool of the VM (two mirrors), and is still never the only copy of anything: `deploy/staging/install --fresh` drops it. Development may use `/data` for Docker data and test engines, and the production install moves to its own VM later (the owner, 2026-12-19; `DECISIONS.md`, the row of the scale test).

**The soak.** Staging runs the newest green build of `dev` all the time, with the Compose install as a user does it, on the widest relay set the stage supports. Three keys of its `bigbrotr.toml` differ: `memory` is the staging size of the stage ("Size per stage" below), not the need that `init` writes; `bandwidth` is `"20MB/s"`, not the default, so that the soak finds the limit that comes after it; and `cores` is 4, the cores that staging has ("Cores" below), because `"auto"` counts those of the host. A new build replaces the old one and keeps the data; when the tables changed, the install stops, and `--fresh` starts on empty engines. A watcher (the sweeper, in its maintenance pass) reads its `status`, `doctor`, alerts and oracle results and opens one issue per defect (label `correctness`), so slow defects (memory growth, refusals, drift) are found while the code is young. The soak gates nothing: no stage waits for it. On it run:

- a fresh install from the build's `compose.yaml` and image; from v0.3 the documented upgrade and the rollback on its own data when the schema allows it;
- from v0.1: the 65-minute collect check (`tests/acceptance/v0.1-collect.sh`). It runs on this stack, not on the development stack in the worktree that `tools/gate` starts, so the gate never stops it;
- from v0.3: the daily backup and backup verify, and the restore on an empty host;
- the first seed list: one validation pass of at least 6 h (start value) on staging, a build step that decides only the content of the list ([census.md#seeds-first](census.md#seeds-first)); the tool `gates/seeds/` reads the staging registry and writes the seed list, and refreshes `config/cdn-ranges.txt` from the providers' published lists. v0.3 row 7 checks the header of the shipped list; the refresh over 48 hours of staging record and the validation over the 7 days of the 7-day run are row 10 of the v1.0 exit;
- the long runs of [../EXIT.md#v1.0](../EXIT.md#v1.0) (72 h, 7 days, 72 h at the smallest memory, and multi-month in v1.0 when it takes a staging slot), in the harden phase: each as soon as the code it measures is in `dev` and again when its paths change ([../EXIT.md#early-proofs](../EXIT.md#early-proofs)); in the build phase no long run starts, and the soak keeps the stack. No new build replaces a run, or the record of the 7-day run before the runs that read it end, but the judgement of a stage table with a row on staging, which goes first and stops that run ([../../DECISIONS.md](../../DECISIONS.md#product-and-releases), "Staging runs start as early as the code allows", "Build first, harden after"). Each long-run script takes the run start: its `start` mode writes `RUN_START` when the run starts, and its check counts only what was written since then, through its own SQL, so the volumes of an earlier run count for nothing ([../EXIT.md](../EXIT.md), "Runs"). The engine tests on the target disks are the owner's step at v1.0.

**Size per stage.** Staging runs the widest relay set of its stage, so its memory grows with the stage. No stage has a fixed size: the staging `memory` is the need that `bigbrotr config check` computes for that relay set (`need_bytes`) × 1.25, rounded up to a whole GB (the host-budget row of [DECISIONS.md](../../DECISIONS.md#code-and-process)).

| Stage | Relay set | Computed need | Staging `memory` |
|---|---|---|---|
| v0.1 | the 20 tracer relays, live only | 2.87 GB (`config check --json`, the computed need of [config.md#shares](config.md#shares)): what the services need holds the 40 sockets too | `"4GB"` |
| v0.2 | 200 relays with history | 3.42 GB (the same way, 400 sockets) | `"5GB"` |
| v0.3 and later | every relay of the registry: the default installation, not a smaller one | about 6.2 GB ([Sizing](#sizing)) | about `"8GB"` |

Who computes the size, and when: at v0.1 and v0.2 the relay set was a list, and its size was committed with it. From v0.3 the relay set is the registry, which changes, so `deploy/staging/install` computes `⌈1.25 × .collect.need_bytes / 10⁹⌉` GB with `config check --json` at each install, on the file that `init --yes` wrote, and writes it in place of the value of `init`.

**The install and the drill.** `deploy/staging/install [SHA]` makes the installation folder of a build with the steps of a user, from the image `dev-<sha>`; an image with no Compose file in it, or no image, is refused while the old build runs on. What differs from a user's install is in `deploy/staging/compose.override.yaml` (the cores, the port of ClickHouse, the seed list as a file), in the lines of `.env` for the project name, the port of `serve` (27070) and the `edge` network, and in the three keys above. The engine data and the secrets go from build to build, because the engines keep the passwords that they started with. When the new build does not start on that data, for example because `migrate` says that another build made the database ([Upgrade and migrations](#upgrade)), `install` prints its words, starts the old build again and deletes nothing: only `--fresh` starts on empty engines. The backups go to a folder on another file system than the data, as each installation needs ([Backup](#backup)): `install` refuses a folder beside the data. `deploy/staging/restore-drill` restores the newest backup by the steps of [Restore](#restore) into a second project on empty engines, ends with the exit code of `doctor` there, and removes that project. Tests: `install::install_runs_each_build_as_a_user_does`, `install::install_failure_keeps_the_old_stack`.

The margin covers the part of the need that moves while the soak runs: the relays of the registry. It is test room, not a product limit: it is never raised after a failure, and a check that runs out of memory on staging at its share is a product defect ([config.md#shares](config.md#shares)). The tight case has its own rows: the smallest supported memory, `"3GB"`, in the small-memory load test of v0.3 and the 72 h run of v1.0.

The project's host budget reads the size from the staging `bigbrotr.toml` (`memory`) in `/data/staging/current`: `tools/profile --check` takes it as the staging share and lowers the number of parallel gate slots (`host_slots`) so that the gates, the engines of the gates and staging fit in the host together (for example 2 gate slots while staging holds 16 GB).

**Disk.** Staging is on `/data` (6 TB, two mirrors), with the Docker data and the test engines. Builds, sources and scratch are on `/work` (6 TB, no redundancy). The multi-month run of v1.0 needs about 4.2 TB, up to 4.8 TB at its peak (estimate from the bytes per row of the full-density month, #523: 597 GB per merged month of 10 G sightings at 9.69 sightings per event with every kind `full`); a 7-day run at the planning rate needs about 35 GB. So the multi-month run runs alone among the large data sets on `/work`: before it starts, its script checks that `/work` has 5 TB free (start value) and refuses to start otherwise.

**Cores.** During the build, staging runs on cores 24-27 (cores 0-23 hold the gates and the agents' builds; in the harden phase 0-15 hold them, and 16-23 `tools/longrun`), and one staging stack is up at a time: a run on a stack of its own stops the staging stack for its time, runs on its cores with at most its memory, and starts it again at its end ([../EXIT.md](../EXIT.md), Runs), so the host budget above counts one stack. In v1.0 no gate needs the cores, so up to three staging stacks run at once, each its own Compose project, on cores 0-7, 8-15 and 16-27, the memory of each from its own `bigbrotr.toml` ([../EXIT.md](../EXIT.md), Runs).

Release: v0.1 (the instance, the soak and the collect check), v0.3 (install, backup, verify, restore, upgrade on staging), v1.0 (the long runs, up to three stacks)
