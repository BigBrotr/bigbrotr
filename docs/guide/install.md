# Install

An empty folder, one command that asks four questions, one command that starts it. Read
[What it needs and what it costs](requirements.md) first: the default is the whole network.

## 1. Check Docker

<!-- test: run:install -->
```sh
docker version --format '{{.Server.Version}}'
```

It has to say 27 or more. An older one stops later, at the start, with an error of the network.

## 2. Write the installation

<!-- test: run:install -->
```sh
mkdir bigbrotr && cd bigbrotr
docker run --rm -it --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init
```

`init` first measures the disk, the processor and the memory of this host, for 2 to 10 seconds, with one small file that it
removes. It says how many relays this host carries, and warns about a disk that is too slow.

Then it asks which relays, what to store, how far back, and how much memory. Enter keeps the default. After each answer it
says what the answer costs in disk, traffic and memory, and it writes no file of the installation before the last one.

- To answer with flags in place of questions: `init --yes`, and for example `--relays seeds:100 --since 180d`. The end of
  the session prints the line for your answers.
- To put the data on another disk: `--data /mnt/big/bigbrotr-data`, and `-v /mnt/big:/mnt/big` before `-w`, so that `init`
  can measure it.
- `init` never writes over a file. In a folder that has an installation it stops and names the files of it.
- On a host where you are root, no service runs as root: `init` gives the files to the user 65532, and the first line
  that it prints under `next:` is a `chown` of the folder. Type it before the next step. What you make by hand later has
  to be of that user too: [Set up](setup.md#root) says how.

**Keep a copy of `secrets/identity_key` off this host.** It is the name of your installation on the network, and no backup
holds it.

## 3. Start it

<!-- test: run:install -->
```sh
docker compose up -d
```

## 4. See that it works

<!-- test: run:install -->
```sh
./bigbrotr status
```

Right after the start, for up to two minutes, it says `starting`: type it again. The first line is the verdict.
`ok · first start` is right for the first hour. Any other verdict has its reason, and under it the command that repairs
it. When a step before this one ends with an error: [When something goes wrong](problems.md).

The commands of this guide start with `./bigbrotr`, in this folder. To type `bigbrotr` in any folder, make a link:
`sudo ln -s "$PWD/bigbrotr" /usr/local/bin/bigbrotr`.

## The folder

A file is generated or yours, never both.

| File | What it is | Edit it |
|---|---|---|
| `bigbrotr.toml` | what is collected and stored; no command writes it again | yes |
| `.env` | facts of this machine: the data folder, the user, the ports, the backup target | your lines; never the marked block |
| `secrets/` | the passwords of the databases, the keys and the tokens of the pages, one file each | only to add a file ([Set up](setup.md)) |
| `compose.yaml` | the services of this release | never |
| `deploy/`, `bigbrotr` | written by `config env`; `bigbrotr` is the command of this installation | never |
| `data/` | the two databases | never |
| `local/` | your own alert rules for Prometheus (`local/observe/rules/`) and lines for Caddy (`local/caddy/`); no command writes here | yes |
| `compose.override.yaml` | your own changes of a service, when you make them | yes |
| `README` | what this folder is, for the next person | no |

**Where the release comes from.** Each image and each file of a release has the signature of the workflow that made it. To
check it you need the [GitHub CLI](https://cli.github.com) 2.68 or newer, logged in with `gh auth login`. Then
`gh attestation verify oci://ghcr.io/bigbrotr/bigbrotr:0.1.0 --repo BigBrotr/bigbrotr --source-ref refs/tags/v0.1.0` has to
say `Verification succeeded!`. That image brings `compose.yaml`, which names every other image by its digest, so there is
nothing else to check. An error means: do not start it.

**Two installations on one host** need two names, other ports and another network. Give the second folder another name
than the first: Docker knows an installation by it, and `./bigbrotr` refuses a folder with the name of another one.
Before the first start, change three lines of its `.env`, for example to `BIGBROTR_SQL_PORT=8124`,
`BIGBROTR_HTTP_PORT=7071` and `BIGBROTR_EDGE_SUBNET=172.31.254.0/28`, then `./bigbrotr config env`. Only one of the two
can have the profile `proxy`.

Next: [First answers](answers.md), then [Set up backup and alerts](setup.md). An installation with no backup target and no
alerts works, and nobody hears it when it stops.
