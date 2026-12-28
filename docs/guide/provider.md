# Use this installation as your NIP-85 provider

A Nostr client can show how close a key is to people that you trust, for example to sort replies or to hide spam. It does not
compute that: it reads the answers of a provider that you name. Your installation can be that provider.

The [ranking](ranking.md) has to work first: with no seeds there is nothing to publish.

## Turn it on { #enable }

**1. A key.** It signs nothing itself: the key of each list of seeds is made from it.

<!-- test: run:install -->
```sh
./bigbrotr key new nip85
install -m 600 secrets/nip85_key /mnt/stick/
```

The second line keeps [a copy off this host](backup.md#what-a-backup-holds), here on a USB stick. No backup has the key, and without
it your readers have to name a new one.

**2. The settings,** in `bigbrotr.toml`. `relays` can stay empty when your client reaches the relay of the installation itself:

```toml
[rank]
seeds = ["npub1…"]

[rank.publish]
enabled = true
relays = ["wss://relay.example.org"]
```

`./bigbrotr config check` has a part `ranking`: the key that will sign, how many events go out, and where to.

**3. Apply** it as [every change of the file](operate.md#change-what-is-collected). The events come after the next ranking, once a day.
Then only what changed is sent. The first time it is all of them, for a large record tens of thousands of events: ask the operator of the
relay before.

## Tell your client { #kind-10040 }

An installation with this publication on gives one event of kind 30382 for each key above the
[floor](ranking.md#read-a-rank). To let your client use them, add the service key and the URL of a relay to your event of kind 10040,
one tag for each value that you want. `./bigbrotr key show` prints the service key. The URL is one of two:

- **Your own relay:** the address of the installation, for example `wss://bigbrotr.example.org/relay`, when your client can
  reach it ([Open it to others](public.md#internet)).
- **Another relay:** one of `relays`, for example `wss://relay.example.org`, when it cannot.

Both have the same events. An example with the first one:

```json
{"kind": 10040, "tags": [
  ["30382:rank", "f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004", "wss://bigbrotr.example.org/relay"],
  ["30382:followers", "f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004", "wss://bigbrotr.example.org/relay"]
], "content": ""}
```

Some clients make this event for you. In the others, any program that signs an event with your key can publish it.

## What your client then knows { #limits }

- The rank is the view of the seeds of the installation. The profile of the service key names them. It is your own view only
  when the seed is you.
- A key with no event is below the floor. It is not bad, and not unknown to everybody.
- **When the seeds change, the service key changes.** The old one says so in its last profile, and names the new one: update
  your kind 10040.
- A private installation answers only a person whose `npub` stands at the end of a line of `secrets/serve_tokens`, after a login
  (NIP-42). For a login `url` under `[serve]` has to be set.
- The installation keeps no record of who asked.

What each tag says, and how the numbers are made: [the ranking, algorithm 1](https://bigbrotr.com/nip85/1/).
