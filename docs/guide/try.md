# Try it small

20 relays, from now on: events come within a minute, and the machine is the smallest one of [What it needs](requirements.md). The
newest profile, contact list and relay list of each author come too, however old they are. The cost (estimates): about 75 GB of disk
a month, and about 0.45 TB a month of traffic. It is a whole installation: when you like it, you let it grow, and nothing starts again.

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
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --yes --relays 20 --keep new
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

Open `bigbrotr.toml`. The list `relays` under `[collect]` has the 20 relays, and `events` under `[keep]` says how far back. For the
whole network and all history, change the two lines:

```toml
relays = "discovered"
events = "all"
```

`settings` says what the change takes, before anything happens. `apply` uses it:

<!-- test: run:try -->
```sh
./bigbrotr settings
./bigbrotr apply
```

What was collected stays.

## Leave

Everything is in this folder and in Docker. This stops it and removes both:

<!-- test: run:try -->
```sh
docker compose down
cd .. && rm -r bigbrotr
```

[Remove an installation](remove.md) has the rest: the images, and what stays outside the host.
