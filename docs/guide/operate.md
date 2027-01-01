# Operate

An installation needs no daily work. With the [messages](setup.md#notify) on, you come here when one arrives, or when you
want to change something.

## Three looks

| Command | It answers | Time |
|---|---|---|
| `./bigbrotr status` | Now: does each role work, and is something wrong? | under a second |
| `./bigbrotr doctor` | The record: is it whole, and is it backed up? | seconds |
| `./bigbrotr settings` | The settings: are they right, and what do they take here? | a second |

<!-- test: run:install -->
```sh
./bigbrotr status
./bigbrotr doctor
./bigbrotr settings
```

Each first line is the answer. When something is wrong, the command to type stands under it: one after `fix:` changes
something, one after `more:` only looks. `status` has parts for more: `./bigbrotr status collect`, `history`, `relays`,
`census` and `disk`. `-v` shows the numbers behind an answer.

For a script or a monitor of your own, `./bigbrotr health` ends with 0 while the verdict is `ok` or `warn`, and else with 1
and the reason: also right after a start, when it is `starting`. `./bigbrotr status --json` has the verdict in
`verdict.state`: `ok`, `warn`, `fail`, `starting` or `unknown`.

Four roles do the work: `collect` reads the relays, `census` checks them, `maintain` has the backup, the alerts and the
repairs, and `serve` has the pages and the API. If one ends, Docker starts it again, and the others go on.

## Change what is collected

Edit `bigbrotr.toml`. Each setting stands there with what it does; one at its default has a `#` in front: to set it, take the `#`
away and change the value. Then always the same line:

<!-- test: run:install -->
```sh
./bigbrotr apply
```

It checks the whole file first. A wrong value is named with its line and with what is right, nothing is written, and everything runs
on. Else it shows what changed, and starts again only the services that read it: all of them when a database is one, as after another
`memory`. Collection then has a gap of some seconds, and history fills it. The same line takes a new file in `secrets/`.

`./bigbrotr settings` changes nothing: it shows what the file becomes on this machine, also before `apply`.
`./bigbrotr settings keep` explains a table, `./bigbrotr settings keep.events` one setting with what it takes, and
`./bigbrotr settings --all` every one, also those that few people need. [The reference](reference/settings.md) has the same.

`apply` stops where you would be surprised: when another `data` or `project` would start BigBrotr with an empty record, and when
somebody edited `compose.yaml`. It never removes an event. As installed, BigBrotr keeps all; when you ask for less in `[keep]`,
all goes on as before until you have seen with `./bigbrotr keep` what would go, and say yes.

## Relays

`relays = "discovered"` finds new relays by itself. By hand:

- `./bigbrotr relay add wss://nos.lol` checks a relay now and adds it.
- `./bigbrotr relay block nos.lol` stops all reads and checks of a relay, after you type its name. What it gave stays.
  `--dry-run` says what the block ends, and `./bigbrotr relay unblock nos.lol` ends the block.
- A list of URLs in `relays` collects from those relays and from no other. `relay add` then prints the line for the list.

## The pages { #pages }

`serve` answers on this host only, at `http://127.0.0.1:7070`, and only to a token. `./bigbrotr login-link` prints the link with
yours. When nothing answers there, it prints no link, ends with 1 and names the command that starts `serve`.

To let another person, a program or everybody read: [Open it to others](public.md).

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

Relays that refuse, close or answer nonsense are no errors. They are results, and `./bigbrotr relay` with the URL has them.

## Graphs

[Metrics](reference/metrics.md) of every role are there for Prometheus. `prometheus = true` under `[alerts]` in `bigbrotr.toml`
starts one beside the installation, with the alert rules in it. It opens no port: to see its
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
