# Try it small

20 relays and the last 7 days: events come within a minute, and the machine is the smallest one of
[What it needs](requirements.md), with 3 GB of memory free. The newest profile, contact list and relay list of each author
come too, however old they are. The cost (estimates): about 39 to 54 GB of disk for this history, then about 54 to 74 GB a
month; and at most 1.4 TB of traffic for this history, then about 0.45 TB a month. It is a whole installation: when you like
it, you let it grow, and nothing starts again.

## Start

Docker has to be 27 or newer:

<!-- test: run:try -->
```sh
docker version --format '{{.Server.Version}}'
```

An empty folder, one command that writes the installation, one that starts it:

<!-- test: run:try -->
```sh
mkdir bigbrotr && cd bigbrotr && \
docker run --rm --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --yes --relays seeds:20 --since 7d
docker compose up -d
```

The first start downloads the two databases, about 0.5 GB, which take 2 GB on the disk. Then look:

<!-- test: run:try -->
```sh
./bigbrotr status
```

The first line is the answer: `ok` with `first start`. The lines below say how many relays answer, how many events are
stored, and how far history is. Right after the start, for up to two minutes, it says `starting` and has no numbers:
look again after a minute. [First answers](answers.md) has the commands to try next. When a step ends with an error:
[When something goes wrong](problems.md).

## Let it grow

Open `bigbrotr.toml`. The list `relays` has the 20 relays. For the whole network and all history, put these two lines
in the place of `relays` and `since`:

```toml
relays = "discovered"
since = "all"
```

`config check` says what the change costs, before anything happens. The second line applies it:

<!-- test: run:try -->
```sh
./bigbrotr config check
./bigbrotr config env && docker compose up -d
```

What was collected stays. For more memory, change the line `memory` under `[resources]`: `config check` names the
need.

## Leave

Everything is in this folder and in Docker. This stops it and removes both:

<!-- test: run:try -->
```sh
docker compose down
cd .. && rm -r bigbrotr
```

[Remove an installation](remove.md) has the rest: the images, and what stays outside the host.
