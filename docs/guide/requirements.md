# What it needs and what it costs

Read this before the first command. BigBrotr runs on one Linux host with Docker, and it keeps what it reads: the disk
and the traffic are the cost.

## The host

- Linux on x86_64 or on arm64 (aarch64), with 4 cores, 4 GB of memory and an SSD of 250 GB or more. A laptop is good enough
  to try it. On a Mac or on Windows it runs in Docker Desktop, to try it only.
- Docker Engine 27 or newer, with the Compose plugin. Some distributions have an older one (Debian 13 has 26.1): take
  the packages of [Docker itself](https://docs.docker.com/engine/install/).
- Your user can run `docker` without `sudo`. Docker gives such a user the rights of root, so take one that you trust with
  them. BigBrotr runs as that user, and every file of it is yours.
- Outgoing connections to relays, mostly on port 443. With fewer than nine relays, also with your own one alone, BigBrotr
  asks three others of the list that comes with it every 5 minutes: when none answers, the fault is your network and not
  the relay. `canary` in `[census]` of `bigbrotr.toml` names the relays to ask in their place.
- No port has to be open to the internet, but 80 and 443 when you give the [pages](operate.md#pages) a public name.
- A clock that is right (`chrony` or `systemd-timesyncd`): the first sighting of an event is a time of your host.

A hard disk is not supported: the engine writes and joins many files, and a disk with a moving head does not keep up. `init`
measures the disk before its first question, and warns about one that is too slow.

## The cost

Two sizes of an installation. Every number is an estimate; `init` prints those of your answers before it writes a file. The
disk is a range: a few authors use relays as a store of files, and nobody knows before how much of that a relay has.
The **seed list** is the list of relays that comes with BigBrotr, the best first. **Live** is what a relay sends from now
on, and **history** is what it has from before.

| | The best 20 relays of the seed list, 180 days | The whole network, all history (the default) |
|---|---|---|
| Machine | 4 cores, 4 GB of RAM, 250 GB of SSD: the smallest supported | 7 GB of memory available to BigBrotr, and an SSD for the disk row |
| Memory for BigBrotr | 3 GB | 7 GB |
| Disk, the events | about 133 to 149 GB once, then about 22 to 25 GB a month | about 610 to 673 GB once, then about 40 to 44 GB a month |
| Disk, the search in their text (`--search off`: none) | about 30 GB once, then about 5.1 GB a month | about 120 GB once, then about 7.8 GB a month |
| Traffic | about 0.23 TB a month, and at most 1.5 to 3.0 TB once for the history | about 2.2 TB a month, and at most 37 to 74 TB once for the history, over 20 to 33 days |
| The command | `init --yes --relays seeds:20 --since 180d` | `init --yes` |

The best 20 relays have about 65 % of the events of the network.

A disk of 250 GB is the smallest, not a comfortable one: the first size fills it in about one month after its history is
there, and then history stops ([The disk](disk.md)). The table below has what makes it last longer.

## How much memory

`init` proposes the smallest memory that holds your relays, with a live connection to each. More makes it faster.

| Relays | Memory | What we know of this size |
|---|---|---|
| 1 | 3 GB | it ran for 3 minutes beside test relays, and no service ran out |
| 20 | 3 GB | computed: it lies between the two sizes that ran |
| 100 | 4 GB | it ran for 3 minutes beside test relays, and no service ran out |
| 1,000 | 5 GB | computed: with more memory allowed and 740 of the relays live, the services held 2.2 GB in the first half hour |
| 2,000 | 7 GB | computed: with more memory allowed, an installation with 2,000 relays on its list and days of events held 2.9 GB |

No size has run for days at its smallest memory yet. When a service runs out, an alert names it and the key that gives it
more.

Your installation is also a relay that other programs can copy from. A program that uses NIP-77 for it first gets a list
of ids, and the open lists share the memory of the service `serve`: two lists of 1,000,000 events at one time. Smaller
lists have room beside each other when they open one after the other: 16 of 190,000, but only four of them when all 16
open at the same moment. A program that finds no room gets the answer `rate-limited:` and has to ask again later. For 16
lists of 1,000,000 at one time, write this in `bigbrotr.toml`, and raise `memory` by 1 GB, to 4 GB at least:

```toml
[resources.memory_parts]
serve = "850MB"
```

## How to pay less

| What is short | What to change | What you lose |
|---|---|---|
| Disk | `--since 180d`: a shorter history | older events |
| Disk | `--content-max 16KiB`: no large content of the kinds that people do not read | the content of those events: files and states of programs |
| Disk | `--search off`: no index of the text | the search for words |
| Disk | `--store lean`: no content; the id, the author, the time, the tags and the signature stay | the text of the events |
| Traffic | fewer relays: `--relays seeds:20` | the events and the copies that only the others have |
| Traffic | `transfer_per_month` in `bigbrotr.toml`, a cap | time: history takes longer |
| Memory | fewer relays, or less `--memory` | with less than the need, some relays are read once a day and not live |

When the disk becomes full, nothing is lost: BigBrotr stops history first, then the live reads, and says so
([The disk](disk.md)).

Next: [Try it small](try.md), or [Install](install.md).
