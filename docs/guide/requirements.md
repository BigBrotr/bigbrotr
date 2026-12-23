# What it needs and what it costs

Read this before the first command. BigBrotr runs on one Linux host with Docker, and it keeps what it reads: the disk
and the traffic are the cost.

## The host

- Linux on x86_64, with 4 cores, 8 GB of memory and an SSD of 250 GB or more. A laptop is good enough to try it.
- Docker Engine 27 or newer, with the Compose plugin. Some distributions have an older one (Debian 13 has 26.1): take
  the packages of [Docker itself](https://docs.docker.com/engine/install/).
- Your user can run `docker` without `sudo`. Docker gives such a user the rights of root, so take one that you trust with
  them. BigBrotr runs as that user, and every file of it is yours.
- Outgoing connections to relays, mostly on port 443. No port has to be open to the internet.
- A clock that is right (`chrony` or `systemd-timesyncd`): the first sighting of an event is a time of your host.

A hard disk is not supported: the engine writes and joins many files, and a disk with a moving head does not keep up.

## The cost

Two sizes of an installation. Every number is an estimate; `init` prints those of your answers before it writes a file.
The **seed list** is the list of relays that comes with BigBrotr, the best first. **Live** is what a relay sends from now
on, and **history** is what it has from before.

| | The best 20 relays of the seed list, 180 days | The whole network, all history (the default) |
|---|---|---|
| Machine | 4 cores, 8 GB of RAM, 250 GB of SSD: the smallest supported | 11 GB of memory available to BigBrotr, and an SSD for the disk row |
| Memory for BigBrotr | 6 GB | 11 GB |
| Disk | about 149 GB once, then about 25 GB a month | about 673 GB once, then about 44 GB a month |
| Traffic | about 0.23 TB a month | about 2.2 TB a month, and at most 37 to 74 TB once for the history, over 20 to 33 days |
| The command | `init --yes --relays seeds:20 --since 180d` | `init --yes` |

The best 20 relays have about 65 % of the events of the network.

## How to pay less

| What is short | What to change | What you lose |
|---|---|---|
| Disk | `--since 180d`: a shorter history | older events |
| Disk | `--store lean`: no content; the id, the author, the time, the tags and the signature stay | the text of the events |
| Traffic | fewer relays: `--relays seeds:20` | the events and the copies that only the others have |
| Traffic | `transfer_per_month` in `bigbrotr.toml`, a cap | time: history takes longer |
| Memory | fewer relays, or less `--memory` | with less than the need, some relays are read once a day and not live |

When the disk becomes full, nothing is lost: BigBrotr stops history first, then the live reads, and says so
([The disk](disk.md)).

Next: [Try it small](try.md), or [Install](install.md).
