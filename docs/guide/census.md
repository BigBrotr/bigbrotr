# How relays are found and checked

One role, the `census`, keeps the list of the relays, tests each one, and says which are up. It runs beside the collection and
needs nothing from you:

<!-- test: run:install -->
```sh
./bigbrotr status census
```

## How it finds relays

- the list that comes with the program, and the relays that you add
- the addresses of relays in the events that it stores: relay lists (kind 10002), old contact lists (kind 3), and the tags of all
  other kinds
- what other monitors publish (NIP-66), where it is in these events
- lists of relays on the web, when you name them in `directories` under `[census]`

With `relays = "discovered"` a new address is tested, and one that passes is collected from. With a list of URLs only that list is
tested and collected from: a new address waits, and nothing asks it, until you change to `"discovered"`. `./bigbrotr relay discover`
reads the stored events for new addresses now.

**Two addresses of one relay.** `wss://relay.example.com` and `wss://relay.example.com/nostr` are often one relay. The census
compares what both answer, and counts them as one when it is the same. When it is wrong, say so with `./bigbrotr relay alias`:
`--of` names the relay that an address belongs to, and `--none` makes it a relay of its own.

## What it checks

For a relay that is up:

| Check | How often | What you learn |
|---|---|---|
| open and read | every 30 minutes; every 2 hours while live events come | whether it answers, and how fast |
| the document of the relay (NIP-11) | every 6 hours | its software, its limits, what it asks for |
| certificate, addresses, HTTP headers | every 6 hours | when the certificate ends, whether it has IPv6 |
| country and network | for each new address, with the databases that you give | where the address is; for a content network (CDN) it is the edge, not the relay |
| write, stored, retained | once a day, when you turn it on | whether it takes an event of a stranger and keeps it |

A relay that is down is asked less often, and one that has been silent for long once a day. A host with very many relays gets fewer
checks of each. `./bigbrotr relay show` with a URL has the newest results, and with `--checks` the earlier ones too.

**up and down.** A relay is `down` after three rounds in a row with no answer: one failure is common, and says nothing. When many
relays fail at the same moment, the fault is on your side, and the census judges none of them. A relay that refuses you is not
down: the word is "waiting (rate limit)", and after 7 days "refuses this installation".

## The test that writes { #write-probe }

Only a write shows whether a relay keeps an event. It is off, because it sends something to others: one small event a day (kind
30078) to each relay that is up, in the place of the one before, and once a week to a relay that always refuses it. The event has
an end date where the relay knows end dates (NIP-40). It has a key of its own, so that it never carries the name of the
installation:

<!-- test: run:install -->
```sh
./bigbrotr key new probe
install -m 600 secrets/probe_key /mnt/stick/
```

The second line keeps [a copy off this host](backup.md#what-a-backup-holds), here on a USB stick: no backup has the key. Then set
`write_probe = true` under `[census]` in `bigbrotr.toml`, and apply as every change:

<!-- test: run:install -->
```sh
sed -i 's|^# write_probe = .*|write_probe = true|' bigbrotr.toml
./bigbrotr config check
./bigbrotr config env && docker compose up -d
```

An `OK` of a relay is no proof. The test reads the event back at once, and again a day later.

## Say who you are { #identity }

A relay operator who sees you in a log can only ask, slow you down or block you. An address makes the first one possible. Under
`[identity]` in `bigbrotr.toml`:

```toml
name = "Example Observatory"
contact = "mailto:relays@example.org"
```

`contact` goes into the `User-Agent` of every request to a relay. Without it relays see `bigbrotr`, its version and the page
[for relay operators](https://bigbrotr.com/operators).

## Publish what you measure (NIP-66) { #publish }

Clients and other monitors read these events to choose relays. Under `[census.publish]`:

```toml
enabled = true
relays = ["wss://relay.example.org"]
```

`./bigbrotr config check` then has a part `publication`: about how many events a day go out, to which relays, and signed with which
key. From then on there is one event an hour for each relay that is up. There is none for a relay that is down, that refuses you,
or whose host has so many relays that each one is checked too rarely. What the events say, and what they do not:
[NIP-66 at BigBrotr](https://bigbrotr.com/nip66/). With `extended = true` they also have
[the tags of `bigbrotr-1`](https://bigbrotr.com/nip66/bigbrotr-1/).

Ask the operator of a relay before you send hundreds of events an hour to it. With `relays` empty the events are only on
[your own relay](outbound.md#what-it-serves). They are signed with the identity key, or with the key of `key_file` when you set
one: `./bigbrotr key show` prints its `npub`.
