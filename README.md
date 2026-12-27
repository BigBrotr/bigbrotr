<p align="center"><img src="assets/logo.svg" width="128" alt="BigBrotr logo: the Nostr ostrich with a surveillance camera on its head"></p>

<h1 align="center">BigBrotr</h1>
<p align="center"><b>Nostr Network Observatory</b></p>

BigBrotr finds the relays of the Nostr network, checks them, and keeps the public events that they serve, with where and
when each one was seen. You run it on your own machine, and you ask it: in a browser, on the command line, in SQL, over
HTTP, or in files that you export.

- **Every event with its provenance:** which relays had it, first when, and which did not, with the proof.
- **Every relay with its history:** is it up, how fast is it, what does it serve. What it no longer
  serves is not built yet: #755.
- **Yours:** one folder, one host, no account. You choose what to collect and how much of the machine it takes.
- **No telemetry.** It talks to relays, to the DNS server of your host, to the backup and message addresses that you
  name, to GitHub when you upgrade, and to a certificate authority when you give its pages a public name.

> **There is no release yet.** The first one is `0.1.0`, and the image in the commands below comes with it. Until then
> [one command builds it](docs/guide/source.md) from this source. Until `1.0.0` an installation is for trying it: a later
> version may need new databases.

## What it looks like

```text
$ bigbrotr status
verdict   ok · it works; its setup has a part left
setup     heartbeat off · how: https://bigbrotr.com/docs/0.5/setup
bigbrotr 0.5.0 · up 6 d 3 h · config 5e1d07c2 applied · 2027-05-18 07:40 UTC
collect   ● running   1,642 of 1,812 relays answer · 158 do not connect now
                      9 wait · 3 refuse
                      34.7 events/s stored · live 1.9 s behind
census    ● running   last check 12 min ago
maintain  ● idle      next: backup in 2 h 10 min · verify in 2 h 40 min
stored    about 857 M events on 1,688 relays · today 1.2 M · yesterday 3.0 M
          8.30 billion sightings up to 2027-05-17
history   1,211 of 1,812 relays done · about 9 days left
disk      412 GB used · 3.19 TB free · about 6 years left
backup    s3 · last ok 3 h ago · last proven 12 d ago
alerts    none · ended in the last 24 h: none
notify    on · heartbeat off
more      bigbrotr status collect|history|relays|census|disk|backup
```

The days left of the history, on the line `history`, are not built yet: #2139.

## What it costs

Two sizes of an installation; every number is an estimate, and `init` prints those of your answers. The seed list is the
list of relays that comes with BigBrotr, the best first. The numbers are those of the list of 2026-12-25, which measured
6 hours of one night: a small sample.

| | The best 20 relays of the seed list, 180 days | The whole network, all history (the default) |
|---|---|---|
| Machine | 4 cores, 4 GB of RAM, 1 TB of SSD: room for about 5 months | the memory of the next row available to BigBrotr, and 4 TB of SSD: room for about 8 months (2 TB: less than a month) |
| Memory for BigBrotr | 3 GB | 5 GB for the relays of the seed list, 7 GB for 2,000 relays |
| Disk, the events | about 258 to 367 GB once, then about 47 to 67 GB a month | about 826 GB to 1.17 TB once, then about 152 to 215 GB a month |
| Disk, the search in their text (`--search off`: none) | about 39 GB once, then about 7.1 GB a month | about 123 GB once, then about 23 GB a month |
| Traffic | about 0.45 TB a month, and at most 10 to 11 TB once for the history, over 20 to 33 days | about 2.1 TB a month, and at most 56 to 60 TB once for the history, over 20 to 33 days |
| The command | `init --yes --relays seeds:20 --since 180d` | `init --yes` |

The smallest supported disk is an SSD of 250 GB. It has room for about 2 months of the best 20 relays with a shorter
history, no large content and no search:
`init --yes --relays seeds:20 --since 30d --content-max 16KiB --search off`.

## Install

Linux on x86_64 or arm64 with Docker 27 or newer. An empty folder, a command that asks four questions, a command that
starts it:

```sh
docker version --format '{{.Server.Version}}'
mkdir bigbrotr && cd bigbrotr
docker run --rm -it --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init
docker compose up -d
./bigbrotr status
```

Right after the start, for up to two minutes, `status` says `starting`: type it again.
`./bigbrotr open` prints the link that opens the pages in a browser. To try it small, answer the first question with the
best 20 relays and the third with `7d`.

**Remove it:** in the folder, `docker compose down --rmi all`, then delete the folder. The image that ran `init` is the last
thing on the host: `docker rmi ghcr.io/bigbrotr/bigbrotr:0.1.0`.

The [documentation](https://bigbrotr.com/docs/0.1/) goes on from here: alerts, backup, restore, upgrade, and what to do when
something is wrong. Until the domain has moved, the same pages are at https://bigbrotr.github.io/bigbrotr/docs/dev/.

**You run a relay** and see `bigbrotr` in your log? [What it asks of you, and how to slow or block
it](https://bigbrotr.com/operators).

## For contributors

One Rust binary, ClickHouse for the record, PostgreSQL for coordination, Docker Compose.

| What | Where |
|---|---|
| How everything works | [`docs/spec/`](docs/spec/) |
| What comes when | [`ROADMAP.md`](ROADMAP.md), with the proofs of each stage in [`docs/EXIT.md`](docs/EXIT.md) |
| Why it is so | [`DECISIONS.md`](DECISIONS.md), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| How it looks | [`design/`](design/README.md) |
| Rules, set-up and commands | [`AGENTS.md`](AGENTS.md) |

`tools/gate fast` checks the format and the lints, and `cargo test --workspace --locked` runs the tests on the engines of
`compose.yaml`. The toolchain is pinned in `rust-toolchain.toml`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you state otherwise, any contribution you submit for inclusion in this work, as defined in the Apache-2.0
license, is licensed as above, with no additional terms or conditions.
