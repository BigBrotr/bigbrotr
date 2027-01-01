# What it needs and what it costs

Read this before the first command. BigBrotr runs on one Linux host with Docker, and it keeps what it reads: the disk
and the traffic are the cost.

## The host

- Linux on x86_64 or on arm64 (aarch64), with 4 cores, 4 GB of memory and an SSD of 250 GB or more. A laptop is good enough
  to try it. On a Mac or on Windows it runs in Docker Desktop, to try it only.
- Docker Engine 27 or newer, with the Compose plugin 2.29.4 or newer. Some distributions have an older one (Debian 13
  has Docker 26.1), or one that SELinux keeps out of your folders: take the packages of
  [Docker itself](https://docs.docker.com/engine/install/).
- Your user can run `docker` without `sudo`. Docker gives such a user the rights of root, so take one that you trust with
  them. BigBrotr runs as that user, and every file of it is yours.
- Outgoing connections to relays, mostly on port 443. With fewer than nine relays, also with your own one alone, BigBrotr
  asks three others of the list that comes with it every 5 minutes: when none answers, the fault is your network and not
  the relay. `canary` in `[census]` of `bigbrotr.toml` names the relays to ask in their place.
- No port has to be open to the internet, but 80 and 443 when you give the pages [a public name](public.md#internet).
- A clock that is right (`chrony` or `systemd-timesyncd`): the first sighting of an event is a time of your host.

A hard disk is not supported: the engine writes and joins many files, and a disk with a moving head does not keep up. After the
start, `./bigbrotr doctor --probe` measures yours.

## The cost

Two sizes of an installation. Every number is an estimate from the seed list of 2026-12-25; `init` prints those of your
answers before it writes a file. That list measured 6 hours of one night, 8.5 million new events a day: a small sample. The
disk is a range: a few authors use relays as a store of files, and nobody knows before how much of that a relay has.
The **seed list** is the list of relays that comes with BigBrotr, the best first. **Live** is what a relay sends from now
on, and **history** is what it has from before.

| | The best 20 relays of the seed list, 180 days | The whole network, all history (the default) |
|---|---|---|
| Machine | 4 cores, 4 GB of RAM, 1 TB of SSD: room for about 5 months | the memory of the next row available to BigBrotr, and 4 TB of SSD: room for about 8 months (2 TB: less than a month) |
| Memory for BigBrotr | at least 3 GB | at least 5 GB for the relays of the seed list, 7 GB for 2,000 relays |
| Disk, the events | about 258 to 367 GB once, then about 47 to 67 GB a month | about 826 GB to 1.17 TB once, then about 152 to 215 GB a month |
| Disk, the search in their text (none with `kinds = "none"` under `[search]`) | about 39 GB once, then about 7.1 GB a month | about 123 GB once, then about 23 GB a month |
| Traffic | about 0.45 TB a month, and at most 10 to 11 TB once for the history, over 20 to 33 days | about 2.1 TB a month, and at most 56 to 60 TB once for the history, over 20 to 33 days |
| The command | `init --yes --relays 20 --keep 6mo` | `init --yes` |

The best 20 relays have about 32 % of the events of the network, by the same measure.

The room of a disk ends when it reaches the free space that BigBrotr keeps: then history stops, and live goes on
([The disk](disk.md)). The months are those of a new disk with ext4, of which 93 % is free; `init` counts from the free
space of yours.

A disk of 250 GB is the smallest, not a comfortable one: it does not hold the first size. It has room for about 3 months of
the best 20 relays from now on, with no large content and no search, about 47 GB a month:
`init --yes --relays 20 --keep new --set keep.text_max=16KiB --set search.kinds=none`. The last table below has what each of these
answers leaves out.

## How much memory

BigBrotr takes half of the memory of the host, or more when the relays need it, and at most three quarters. `memory` under
`[machine]` sets another size. This is the smallest that holds a live connection to each relay; more makes it faster:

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
[machine]
memory_parts = { serve = "850MB" }
```

## How to pay less

| What is short | What to change | What you lose |
|---|---|---|
| Disk | `--keep 6mo`: a shorter record | older events, but not the newest profile, contact list and relay list of an author |
| Disk | `text_max = "16KiB"` under `[keep]`: no large content of the kinds that people do not read | the content of those events: files and states of programs |
| Disk | `kinds = "none"` under `[search]`: no index of the text | the search for words |
| Disk | `kinds = { others = "without text" }` under `[keep]`: the id, the author, the time, the tags and the signature stay | the text of the events |
| Traffic | fewer relays: `--relays 20` | the events and the copies that only the others have |
| Traffic | `transfer_per_month` in `bigbrotr.toml`, a cap of the month | time: history takes longer, and below the live traffic fewer relays are live, the others are read each hour or each day |
| Memory | fewer relays, or less `memory` | with less than the need, some relays are read each hour or each day and not live |

When the disk becomes full, nothing is lost: BigBrotr stops history first, then the live reads, and says so
([The disk](disk.md)).

Next: [Try it small](try.md), or [Install](install.md).
