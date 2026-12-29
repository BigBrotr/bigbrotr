# Install

One line that checks this host, makes a folder and asks four questions, then one command that starts it. Read
[What it needs and what it costs](requirements.md) first: the default is the whole network.

## 1. Write the installation

<!-- test: run:install -->
```sh
curl -fsSL https://bigbrotr.com/install | sh
```

**There is no release yet,** and until the first one this address has no file. [Build the image from the
source](source.md), and type `sh source/deploy/install.sh` in the place of this line: it is the same file.

The line makes the folder `bigbrotr` and runs `init` in it. Before that it looks at this host: Linux, Docker 27 or newer, the
Compose plugin 2.29.4 or newer, and whether you may use Docker. What does not fit is one sentence with the way to repair it,
and nothing is written. It installs no Docker, asks for no `sudo`, and starts nothing.

`init` first measures the disk, the processor and the memory of this host, for 2 to 10 seconds, with one small file that it
removes. It says how many relays this host carries, and warns about a disk that is too slow.

Then it asks which relays, what to store, how far back, and how much memory. Enter keeps the default. After each answer it
says what the answer costs in disk, traffic and memory, and it writes no file of the installation before the last one.

- To answer with flags in place of questions, put them after `sh -s --`, as in
  `curl -fsSL https://bigbrotr.com/install | sh -s -- --yes --relays seeds:100 --since 180d`. The end of the session prints
  the flags for your answers. Where there is no terminal, as in a script, flags are the only way.
- Another folder than `bigbrotr` goes before the flags: `sh -s -- my-folder`. One that is there has to be empty.
- When `bigbrotr` is there already and holds an installation, the line changes nothing in it: go on with
  [step 2](#2-start-it) in that folder, or take a newer release with [Upgrade](upgrade.md). When it holds something else, take
  another name.
- Another release: `curl -fsSL https://bigbrotr.com/install | BIGBROTR_VERSION=0.1.0 sh`.
- To put the data on another disk, type [the same by hand](#by-hand), which can give that disk to `init`.
- On a host where you are root, no service runs as root: `init` gives the files to the user 65532, and the first line
  that it prints under `next:` after the `cd` is a `chown` of the folder. Type both, in this order, before the next step. What
  you make by hand later has to be of that user too: [Set up](setup.md#root) says how.

**Keep a copy of `secrets/identity_key` off this host.** It is the name of your installation on the network, and no backup
holds it.

### The same by hand { #by-hand }

The line above does this, and gives the same files:

<!-- test: run:hand -->
```sh
docker version --format '{{.Server.Version}}'
mkdir bigbrotr && cd bigbrotr && \
docker run --rm -it --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init
```

The first command has to say 27 or more. An older Docker stops later, at the start, with an error of the network.

When `mkdir` says that `bigbrotr` is there already, nothing was made: take another name, in both places. After an `init`
that ended with an error you are in the new folder already, and only the lines from `docker run` on are to be typed again.

For the data on another disk, add `--data /mnt/big/bigbrotr-data` at the end, and `-v /mnt/big:/mnt/big` before `-w`, so
that `init` can measure it.

### Who made it { #signature }

The short line runs what `bigbrotr.com` gives, so it trusts the site and the way to it. The text is short: a browser shows it
at `bigbrotr.com/install.txt`. Each file and each image of a release also has the signature of the workflow that made it
from the source, so you can check them before anything runs. For that you need the [GitHub CLI](https://cli.github.com) 2.68
or newer, logged in with `gh auth login`. Each of the two checks has to say `Verification succeeded!`:

- The short line: save it with `curl -fsSL https://bigbrotr.com/install -o install.sh`, then
  `gh attestation verify install.sh --repo BigBrotr/bigbrotr --source-ref refs/tags/v0.1.0`, then `sh install.sh`.
  `curl` follows the site when it sends you to another address, also to one without TLS: with `--proto '=https'` after
  `curl` it refuses that.
- The image, which the short line and the long one run:
  `gh attestation verify oci://ghcr.io/bigbrotr/bigbrotr:0.1.0 --repo BigBrotr/bigbrotr --source-ref refs/tags/v0.1.0`. It
  brings `compose.yaml`, which names every other image by its digest, so there is nothing else to check.

An error means: do not run it.

## 2. Start it

<!-- test: run:install -->
```sh
cd bigbrotr
docker compose up -d
```

Leave out the first line when you are in the folder already.

## 3. See that it works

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

**Two installations on one host** need two names, other ports and another network. Give the second folder another name
than the first: Docker knows an installation by it, and `./bigbrotr` refuses a folder with the name of another one.
Before the first start, change three lines of its `.env`, for example to `BIGBROTR_SQL_PORT=8124`,
`BIGBROTR_HTTP_PORT=7071` and `BIGBROTR_EDGE_SUBNET=172.31.254.0/28`, then `./bigbrotr config env`. Only one of the two
can have the profile `proxy`.

Next: [First answers](answers.md), then [Set up backup and alerts](setup.md). An installation with no backup target and no
alerts works, and nobody hears it when it stops.
