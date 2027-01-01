# Install

One line that checks this host, makes a folder, asks two questions and starts it. Read
[What it needs and what it costs](requirements.md) first: the default is the whole network.

## Install and start

<!-- test: run:install -->
```sh
curl -fsSL https://bigbrotr.com/install | sh
```

**There is no release yet,** and until the first one this address has no file. [Build the image from the
source](source.md), and type `sh source/deploy/install.sh` in the place of this line: it is the same file.

The line looks at this host first: Linux, Docker 27 or newer, the Compose plugin 2.29.4 or newer, and whether you may use
Docker. What does not fit is one sentence with the way to repair it, and nothing is written. It installs no Docker and asks for
no `sudo`. Then it makes the folder `bigbrotr`, and asks:

1. **Which relays?** All, the 100 that carry the most, or your own.
2. **How much of Nostr is kept?** All, as much as fits on this disk, the last months, or what comes from now on.

Each answer stands with what it takes of your disk. Enter takes the one that fits this computer. Everything else has a default
that fits it too: how much memory each service gets, how many cores, how much of the disk stays free. At the end it shows what it
made, asks whether to start it, and prints the link that opens the pages.

Nothing of it is open to others, and nothing is published or sent out, until you turn that on.

- To answer with flags in place of the questions, put them after `sh -s --`, as in
  `curl -fsSL https://bigbrotr.com/install | sh -s -- --yes --relays 100 --keep 6mo`. `--yes` also starts it; `--no-start` does
  not. Where there is no terminal, as in a script, flags are the only way. `--set` takes any setting, as `--set serve.port=7071`.
- Another folder than `bigbrotr` goes before the flags: `sh -s -- my-folder`. One that is there has to be empty.
- The data on another disk: `--data /mnt/big/bigbrotr-data`, a folder that is there and yours.
- Another release: `curl -fsSL https://bigbrotr.com/install | BIGBROTR_VERSION=0.1.0 sh`.
- When `bigbrotr` has an installation already, the line changes nothing in it: go on in that folder, or take a newer release with
  [Upgrade](upgrade.md).
- On a host where you are root, no service runs as root: the files belong to the user 65532.
  What you make by hand later has to be of that user too: [Set up](setup.md#root) says how.

**Keep a copy of `secrets/identity_key` off this host.** It is the name of your installation on the network, and no backup
holds it.

## See that it works

<!-- test: run:install -->
```sh
cd bigbrotr
./bigbrotr status
```

Right after the start, for up to two minutes, it says `starting`: type it again. The first line is the verdict.
`ok · first start` is right for the first hour. Any other verdict has its reason, and under it the command that repairs
it. When a step before this one ends with an error: [When something goes wrong](problems.md).

`./bigbrotr login-link` prints the link of the pages again. The commands of this guide start with `./bigbrotr`, in this folder. To
type `bigbrotr` in any folder, make a link: `sudo ln -s "$PWD/bigbrotr" /usr/local/bin/bigbrotr`.

## The folder

A file is made or yours, never both.

| File | What it is | Edit it |
|---|---|---|
| `bigbrotr.toml` | every setting, with what it does | yes, then `./bigbrotr apply` |
| `secrets/` | the passwords of the databases, the keys and the tokens of the pages, one file each, for you alone | only to add a file ([Set up](setup.md)) |
| `compose.override.yaml` | your own changes of a service, when you make them | yes |
| `local/` | your own alert rules for Prometheus (`local/prometheus/`) and lines for Caddy (`local/caddy/`) | yes |
| `data/` | the two databases | never |
| `compose.yaml`, `deploy/`, `bigbrotr`, `README.md` | made by `apply` from `bigbrotr.toml`; `bigbrotr` is the command of this installation | never |

`apply` stops when somebody changed `compose.yaml`, and never writes into what is yours.

**Two installations on one host** need two folders with other names, other ports and another network. The first answer of the
second one names them:

```text
sh -s -- bigbrotr-2 --set serve.port=7071 --set machine.sql_port=8124 --set machine.edge_subnet=172.31.254.0/28
```

## The same by hand { #by-hand }

The line does this, and gives the same files:

<!-- test: run:hand -->
```sh
docker version --format '{{.Server.Version}}'
mkdir bigbrotr && cd bigbrotr && \
docker run --rm -it --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init
docker compose up -d
./bigbrotr login-link
```

The first command has to say 27 or more. An older Docker stops later, at the start, with an error of the network.

When `mkdir` says that `bigbrotr` is there already, nothing was made: take another name, in both places. After an `init`
that ended with an error you are in the new folder already, and only the lines from `docker run` on are to be typed again.

For the data on another disk, add `--data /mnt/big/bigbrotr-data` at the end, and
`-v /mnt/big/bigbrotr-data:/mnt/big/bigbrotr-data` before `-w`. On a host where you are root, type the `chown` line that `init`
prints before you start it.

## Who made it { #signature }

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
  names every other image by its digest, so there is nothing else to check.

An error means: do not run it.

Next: [First answers](answers.md), then [Set up backup and alerts](setup.md). An installation with no backup target and no
alerts works, and nobody hears it when it stops.
