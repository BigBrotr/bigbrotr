# What this installation sends and serves

Everything that leaves your host, and everything that others can read on it, with the setting that turns it on. Nothing else
leaves but DNS questions: for these hosts, and for the name of a part that is stopped, as `postgres`. There is no telemetry: this
project never hears of your installation.

For your own file `./bigbrotr config check` says under `exposed` what others can read, and what is published.

## What it sends

| What | To whom | Signed by | Turned on by | At the start |
|---|---|---|---|---|
| Reads: requests for events, for the document of a relay, for a list of relays | the relays, and the lists of relays that you name | nobody; the `User-Agent` is `bigbrotr`, with `contact` of `[identity]` when you set one | it is what BigBrotr does | on |
| A look at whether the network of this host works | when you collect from fewer than 9 relays: also some of the list that comes with the program | nobody | the census does it, every 5 minutes | on |
| The same reads over Tor | relays with an `.onion` address, through the Tor network | nobody | `"tor"` in `networks` under `[collect]` | off |
| A login (NIP-42) | a relay that asks for one | the identity key; for the test event below its own key | `auth = "on"` under `[collect]`; the test event logs in by itself | off |
| A test event, once a day, to see whether a relay stores it | each relay that is tested; the profile of its key, only to the relays of `[census.publish]` | the probe key | `write_probe = true` under `[census]` | off |
| What it measured of each relay (NIP-66), with the profile and the relay list of the key | the relays of `relays` under `[census.publish]` | the identity key, or the file of `key_file` | `enabled = true` under `[census.publish]` | off |
| The ranking of keys (NIP-85), with the profile of the key | the relays of `relays` under `[rank.publish]` | a key of its own for each list of seeds | `enabled = true` under `[rank.publish]`, with `[rank] seeds` | off |
| Messages when something is wrong, and the sign of life | the URLs that you wrote | nobody | the files `secrets/notify_url` and `secrets/heartbeat_url` | off |
| The backup | your folder or object store | nobody | `BIGBROTR_BACKUP_URL` in `.env` | off |
| The question for a new version, and its files | GitHub | nobody | `./bigbrotr upgrade`, when you type it | on request |
| The request for a certificate, with your public name | Let's Encrypt, or another authority of its kind | nobody | the profile `proxy`: [Open it to others](public.md#internet) | off |

Docker gets the images of a version by itself, from where they are published.

## What it serves

| What | To whom | Turned on by | At the start |
|---|---|---|---|
| The command line | a user of the host who can use Docker | | on |
| SQL, to read | a program on the host with the password of `reader` | | on |
| A folder of data (Parquet, JSONL), signed with the identity key | whoever you give it to | `./bigbrotr export` | on request |
| The HTTP API | somebody with a token; everybody with `access = "public"` under `[serve]` | `"api"` in `surfaces` | on, with a token |
| The pages | the same | `"web"` in `surfaces` | on, with a token |
| The relay: the events that are stored whole, and what the installation itself published | the same, and a person who logs in with a key that stands in `secrets/serve_tokens` | `"relay"` in `surfaces` | on, with a token |

All of them only read. No setting lets a stranger write into the record. With `access = "public"` a stranger still gets no private
message or application data of others, and nothing of the status and the configuration.

## Who can tell that it is you

The `identity` key is the one name of the installation. A login uses it, and so do its NIP-66 events when no `key_file` is set, so
who sees one can link the other. The probe key and the key of the ranking are others, but the profile of the ranking names the
identity key. `./bigbrotr key show` prints them. A relay always sees the address of your host, but over Tor.

What was published stays on the relays: [Remove an installation](remove.md#published) says how to ask for it back.
