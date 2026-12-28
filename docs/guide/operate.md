# Operate

An installation needs no daily work. With the [messages](setup.md#notify) on, you come here when one arrives, or when you
want to change something.

## Three looks

| Command | It answers | Time |
|---|---|---|
| `./bigbrotr status` | Now: does each role work, and is something wrong? | under a second |
| `./bigbrotr doctor` | The record: is it whole, and is it backed up? | seconds |
| `./bigbrotr config check` | The file: is it right, and what does each value cost? | a second |

<!-- test: run:install -->
```sh
./bigbrotr status
./bigbrotr doctor
./bigbrotr config check
```

Each first line is the answer. When something is wrong, the command to type stands under it: one after `fix:` changes
something, one after `more:` only looks. `status` has parts for more: `./bigbrotr status collect`, `history`, `relays`,
`census`, `disk` and `backup`. `-v` shows the numbers behind an answer.

For a script or a monitor of your own, `./bigbrotr health` ends with 0 while the verdict is `ok` or `warn`, and else with 1
and the reason: also right after a start, when it is `starting`. `./bigbrotr status --json` has the verdict in
`verdict.state`: `ok`, `warn`, `fail`, `starting` or `unknown`.

Four roles do the work: `collect` reads the relays, `census` checks them, `maintain` has the backup, the alerts and the
repairs, and `serve` has the pages and the API. If one ends, Docker starts it again, and the others go on.

## Change what is collected

Edit `bigbrotr.toml`. Each line that starts with `#` shows a default and says what the key does: to set the key, take
the `#` away and change the value. [Configuration keys](reference/configuration.md) lists them all. Then always the same
two lines:

<!-- test: run:install -->
```sh
./bigbrotr config check
./bigbrotr config env && docker compose up -d
```

`config check` changes nothing. The second line restarts only the roles whose keys changed, and all of them when a
database starts again too, as after another `memory`. Collection has a gap of some seconds, and history fills it.

The same second line applies a change of `.env` or a new file in `secrets/`.

## Relays

`relays = "discovered"` finds new relays by itself. By hand:

- `./bigbrotr relay add wss://nos.lol` checks a relay now and adds it.
- `./bigbrotr relay block nos.lol` stops all reads and checks of a relay, after you type its name. What it gave stays.
  `--dry-run` says what the block ends, and `./bigbrotr relay unblock nos.lol` ends the block.
- A list of URLs in `relays` collects from those relays and from no other. `relay add` then prints the line for the list.

## The pages { #pages }

`serve` answers on this host only, at `http://127.0.0.1:7070`, and only to a token. `./bigbrotr open` prints the link with
yours. When nothing answers there, it prints no link, ends with 1 and names the command that starts `serve`.

`./bigbrotr token new alice` makes a token for another person or a program: it reads everything but the status and the
configuration. `./bigbrotr token remove alice` ends one. Both are in force within 10 seconds, with no other command.
`./bigbrotr token list` names them all.

**On the internet, with HTTPS.** You need a name that points to this host, and the ports 80 and 443 open. In `.env`:

```text
BIGBROTR_DOMAIN=bigbrotr.example.org
COMPOSE_PROFILES=proxy
```

Then apply: Caddy gets the certificate by itself. When the data is on another disk, `config env` cannot make the folder of
Caddy there: type the `sudo install` line that it prints, then `docker compose up -d`.

Readers still need a token. To let everybody read without one, set `access = "public"` under `[serve]` in `bigbrotr.toml`;
`./bigbrotr config check` says under `exposed` what a stranger then gets.

## Stop and start

<!-- test: run:install -->
```sh
docker compose stop
docker compose up -d
```

A stop loses nothing: what the relays got meanwhile, history reads later. Those events have the time of that read as
their first sighting. After a power loss there is nothing to do: every role checks its own work at the start. A look at
`./bigbrotr doctor` proves it.

One case needs you. A `docker compose up -d` that ends too early (Ctrl-C, a closed terminal, the power) can leave every
part stopped but the databases, also after a restart of the host. `./bigbrotr` then says that they do not run. Type
`docker compose up -d` again, and once more if `./bigbrotr` still says so.

## Logs

<!-- test: run:install -->
```sh
docker compose logs --tail 20 collect
```

Relays that refuse, close or answer nonsense are no errors. They are results, and `./bigbrotr relay show` has them.

## Graphs

[Metrics](reference/metrics.md) of every role are there for Prometheus. The line `COMPOSE_PROFILES=observe` in `.env`
(`proxy,observe` for both) starts one beside the installation, with the alert rules in it. It opens no port: to see its
pages at `http://127.0.0.1:9090`, write this into the file `compose.override.yaml` of the install folder, then apply:

```yaml
services:
  prometheus: {ports: ["127.0.0.1:9090:9090"]}
```

A Prometheus that you have reads the roles through ports that you open in the same file:

```yaml
services:
  collect: {ports: ["127.0.0.1:9464:9464"]}
  census: {ports: ["127.0.0.1:9465:9465"]}
  serve: {ports: ["127.0.0.1:9466:9466"]}
  maintain: {ports: ["127.0.0.1:9467:9467"]}
```

`bb_jobs_alerts_firing` has each alert, so no rules file is needed there.
