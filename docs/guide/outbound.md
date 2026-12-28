# What this installation sends and serves

Everything that leaves your host, and everything that others can read on it, with the setting that turns it on. Nothing else
leaves but the DNS questions for these hosts. There is no telemetry: this project never hears of your installation.

`./bigbrotr config check` says the same for your own file, in the part `exposed`.

## What it sends

| What | To whom | Signed by | Turned on by | At the start |
|---|---|---|---|---|
| Reads: requests for events, for the document of a relay, for a list of relays | the relays, and the lists of relays that you name | nobody; the `User-Agent` is `bigbrotr`, with `contact` of `[identity]` when you set one | it is what BigBrotr does | on |
| A login (NIP-42) | a relay that asks for one | the identity key | `auth = "on"` under `[collect]` | off |
| A test event, once a day, to see whether a relay stores it | each relay that is tested; the profile of its key, only to the relays of `[census.publish]` | the probe key | `write_probe = true` under `[census]` | off |
| What it measured of each relay (NIP-66), with the profile and the relay list of the key | the relays of `relays` under `[census.publish]` | the identity key, or the file of `key_file` | `enabled = true` under `[census.publish]` | off |
| The ranking of keys (NIP-85), with the profile of the key | the relays of `relays` under `[rank.publish]` | a key of its own for each list of seeds | `enabled = true` under `[rank.publish]`, with `[rank] seeds` | off |
| Messages when something is wrong, and the sign of life | the URLs that you wrote | nobody | the files `secrets/notify_url` and `secrets/heartbeat_url` | off |
| The backup | your folder or object store | nobody | `BIGBROTR_BACKUP_URL` in `.env` | off |
| The question for a new version | GitHub | nobody | `./bigbrotr upgrade`, when you type it | on request |

## What it serves

| What | To whom | Turned on by | At the start |
|---|---|---|---|
| The command line | a user of the host who can use Docker | | on |
| SQL, to read | a program on the host with the password of `reader` | | on |
| A folder of data (Parquet, JSONL), signed with the identity key | whoever you give it to | `./bigbrotr export` | on request |
| The HTTP API | somebody with a token; everybody with `access = "public"` under `[serve]` | `"api"` in `surfaces` | on, with a token |
| The pages | the same | `"web"` in `surfaces` | on, with a token |
| The relay: the stored events, and what the installation itself published | the same, and a person who logs in with their own key | `"relay"` in `surfaces` | on, with a token |

All of them only read. No setting lets a stranger write into the record.

## Who can tell that it is you

The `identity` key is the one name of the installation: a login and its NIP-66 events use it, so who sees one can link the other.
The probe key and the key of the ranking are others, and the profile of the ranking names the identity key. `./bigbrotr key show`
prints them. A relay always sees the address of your host.

What was published stays on the relays: [Remove an installation](remove.md#published) says how to ask for it back.
