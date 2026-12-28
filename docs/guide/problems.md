# When something goes wrong

Start with `./bigbrotr status`. Its first line names what is wrong, and the next ones say what to type: after `fix:` a
command that repairs it, after `more:` one that shows more. Every [alert](alerts.md) has its own entry with the same commands. An error of a command ends with its ways forward; with
`--json`, its `type` is a stable name for a program.

Do not delete data to repair something. No step on this page needs it.

## It does not start

| What you see | Why | What to do |
|---|---|---|
| `could not find an available, non-overlapping IPv6 address pool` | Docker is older than 27 | Docker 27 or newer, from the packages of [Docker itself](https://docs.docker.com/engine/install/) |
| `Cannot read IPv6 setup for bridge` | the kernel has no IPv6, or `BIGBROTR_MTU` is below 1280 | in `.env`: `BIGBROTR_IPV6=false`, or a larger `BIGBROTR_MTU`; then apply |
| `port is already allocated`, or `address already in use` | another program, or a second installation, has the port 8123 or 7070 of this host | give this installation another one: `BIGBROTR_SQL_PORT` (8123) or `BIGBROTR_HTTP_PORT` (7070) in `.env`, then apply. The ports 80 and 443 of the profile `proxy` have no other: end the other program |
| `Pool overlaps with other one on this address space` | another network of this host, or a second installation, has the addresses | a free range in `BIGBROTR_EDGE_SUBNET` of `.env`, for example `172.31.254.0/28`, then apply |
| `bind source path does not exist` | a file of `deploy/` was deleted, a new version needs a secret file, or the profile `proxy` is new | apply: `config env` writes what is missing. When the path of the error is in a data folder on another disk, first type the `sudo install` line that `config env` prints |
| `compose file "deploy/compose.yaml" … is invalid` | the folder `deploy/` was deleted | `COMPOSE_FILE=compose.yaml ./bigbrotr config env`, then `docker compose up -d` |
| `required variable BIGBROTR_MEM_… is missing a value` | the marked block of `.env` was deleted or cut | [Write the block again](#env-block) |
| a folder that is not owned by your user | Docker made it as root, because a disk was not mounted or a folder was missing | is the disk mounted? Mount it and start again. If the folder is the right one, run the `chown` command that is printed, then apply |
| `another build made this database`, or `this release cannot use the record of this installation` | the data is of another version | the way back that is printed; nothing of the data was changed. Then [Upgrade](upgrade.md) |

To **apply** is always the same line, `./bigbrotr config env && docker compose up -d`, and it is safe at any time.

## It runs, but not well

| What you see | Why | What to do |
|---|---|---|
| `generated files stale`, or `not applied` | `bigbrotr.toml`, `.env` or a secret file changed after the last start | apply |
| `not applied` stays after that | a file in `deploy/` was edited by hand | `docker compose restart` with the name of the role |
| `cannot reach ClickHouse`, or `cannot reach PostgreSQL` | the database was stopped, or it cannot start | the commands under the error, in their order: the first starts it when it does not run, the last has the reason when it does not start |
| `bigbrotr.toml has an error, and the roles run on without the edit` | a mistake in your last edit; nothing has stopped | `./bigbrotr config check` names the line; then apply |
| `collect, census, maintain and serve do not run` | `docker compose up -d` ended too early: Ctrl-C, a closed terminal, a power loss | `docker compose up -d` again, and once more if it still says so; nothing is lost |
| a role restarts again and again | mostly too little memory for the relays | `./bigbrotr config check` names the need; raise `memory`, or take fewer relays |
| live is more than 5 seconds behind | a slow disk, or one that other programs use | `./bigbrotr doctor --probe` measures it and says which. A disk that is too slow: move the data to an SSD, [The disk](disk.md#move) |
| the line `network` says `takes no new connection now`, or `takes no new connection over IPv4 now` | the line of this host is down, or its provider lets no more new connections through for a while | nothing: what is open goes on, and BigBrotr opens the rest by itself, fewer a second than before. The day after it goes at full speed again. If other programs of this host do open connections, the relays that BigBrotr asks to prove its network are down: `./bigbrotr status census -v` names them in the line `canary`, and `canary` in `[census]` of `bigbrotr.toml` sets others |
| the line `network` says `takes no new connection beside 320 open ones` | your network holds no more connections at one time | in `bigbrotr.toml`, table `[resources]`: `connections` with the number that `status` prints, then apply. More relays at one time need another network |
| history is slower than you want | one limit holds it: your `bandwidth`, the relays, the memory or the disk | `./bigbrotr status history` names it, with the setting that makes history faster, or says that none does |
| history stands still for hours | the database is busy with its own work, or the disk is almost full | `./bigbrotr status history` says which; the first ends by itself |
| the disk is almost full, or live is paused | the data grew | [The disk](disk.md) |
| `./bigbrotr open` says `serve does not run` | it has just started, or it ended | type it again after some seconds; else `docker compose up -d --no-recreate serve`, and `docker compose logs serve` has the reason |
| most visitors of the pages get `429` | your own proxy is not named in `trusted_proxies`, so all of them count as one address | [Behind a proxy that you have](public.md#own-proxy) |
| the backup is late | the target is full, not mounted, or refuses the key | `./bigbrotr backup run` prints the error. After you mount a disk again: `docker compose restart --no-deps clickhouse maintain` |
| the backup target holds the backups of another installation | this one was restored, or two share one target | the other one is gone: `./bigbrotr backup run --take-over`. It still runs: [a target of its own](setup.md#backup) |
| a proof of a backup failed | a file at the target is damaged | `./bigbrotr backup run`, then `./bigbrotr backup verify` |
| the text index stopped: not enough memory | the search did not fit into the memory of the database; collection goes on | in `bigbrotr.toml`, table `[search]`: `enabled = false`, then apply. To have it back: set `true`, with a larger `memory` (`"10GB"` or more) or fewer `kinds`, then apply |
| the clock is off | the host has no time service | install `chrony` |

## A relay gives nothing

`./bigbrotr relay show` with its URL says which of these it is:

| It says | Why | What to do |
|---|---|---|
| waiting (rate limit) | the relay asked for a pause | nothing: BigBrotr asks again later, and less often |
| asks for a login | the relay gives events only after a login (NIP-42) | in `bigbrotr.toml`, table `[collect]`: `auth = "on"`, then apply: BigBrotr logs in with the key of `./bigbrotr key show`. Some relays then give their events, others only when their operator admits the key |
| `tor: proxy not reachable` | the Tor service of this installation does not run | `docker compose up -d`: the relays come back within a minute |
| refuses this installation | the relay blocks it, or wants a payment | nothing, or talk to its operator; [what they see](https://bigbrotr.com/operators) |
| is down | no connection from this host for some checks | nothing: it is checked again. If other hosts reach it, look at the next line |
| `timeout` at every try, and others reach it | `BIGBROTR_MTU` in `.env` is larger than your path to the internet carries | delete that line, then apply |
| only an IPv6 address | this host has no IPv6 | nothing, until the host has it |

## An answer looks wrong

| What you see | Why | What to do |
|---|---|---|
| `cannot answer now: the id index is being rebuilt`, or "index incomplete" | a lookup table is being built: a new installation, a restore, a power loss | wait; `./bigbrotr doctor` names the table |
| `not recorded` | `provenance = "off"` was set at that time | nothing brings it back |
| `unknown` for a relay | nothing proves what the relay had | [Has a relay this event?](presence.md) |
| `doctor` finds a problem | a fault of the program, of the memory or of a disk | the commands that it prints, in their order. If the problem comes back, [report it](#report) |

## Write the block of .env again { #env-block }

Compose starts nothing without the memory limits of the marked block, not even `./bigbrotr`. So this command runs without
Compose. First delete what is left of the block, with its two marks. Then:

<!-- test: run:install -->
```sh
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  -e BIGBROTR_SECRETS_DIR=/run/bigbrotr/secrets ghcr.io/bigbrotr/bigbrotr:0.1.0 -c bigbrotr.toml config env
docker compose up -d
```

## Report a problem { #report }

<!-- test: run:install -->
```sh
./bigbrotr doctor --report > report.json
```

The file has the state of the installation with no secret, no key and no address of yours in it. Read it, then open an
[issue](https://github.com/BigBrotr/bigbrotr/issues) and attach it. The project cannot see your installation in any other
way.

The command also names one for the logs. The logs hold the URLs of the relays that you collect: attach them when a role ends
by itself, or when you are asked.
