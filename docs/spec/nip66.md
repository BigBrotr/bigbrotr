# What this installation says about relays (NIP-66)

An installation can tell others what it sees of the relays: one signed event for each relay that answers, in the form of [NIP-66](https://github.com/nostr-protocol/nips/blob/master/66.md), and three that say who speaks. It is off until the user turns it on. Relays are found and checked also when it is off: no check reads the setting, waits for a send or changes its order for it. What others publish about relays changes nothing here either.

The rules are pure functions in `core/src/nip66.rs`. `collect/publish.rs` reads, signs and keeps; `collect/publish/send.rs` sends.

```mermaid
flowchart LR
  C[checks and facts of the relays] --> W{who has an event, and is it its minute?}
  W --> T[tags] --> N{holds it what never goes out?}
  N -->|no| S[sign] --> O[(own_events)]
  K[ranking] --> O
  O -->|what is due, each 10 s| L[one line for each relay that the user named]
  O --> R[our own relay]
```

<a id="enable"></a>
## The setting

| Setting | Default | What it does |
|---|---|---|
| `publish` | `false` | all facts go out, or nothing does; there is no form between |
| `publish_to` | `[]` | the relays that get the events. With none the events are in our own relay alone: nothing goes to a relay that the user did not name |
| `place` | `"auto"` | where this installation looks from: the place of the address that it goes out with, by `geo_database`; a geohash of 2 letters; or `""`, which says nothing |
| `key_file` | none | a key of its own for these events; without it the key of the installation signs |

In `bigbrotr.toml` they are still `enabled`, `relays`, `vantage` and `key_file` of `[census.publish]` ([config.md](config.md)). Behind a router the address of the host is one of the home, so `"auto"` finds no place: then none goes out, the log says so once at the start, and nobody outside is asked. After a change of the key the events of the one before are removed: they speak for somebody who is no more. A restored copy publishes nothing until its user says so.

Nothing is signed while the clock of the host is wrong by more than 60 s, and nothing while collect stands still: an event says that a relay answered, and nobody asked.

<a id="rules"></a>
## Who has an event, and when

An event says that the relay answered at its `created_at`, which is the time of the **last answer**, and never that of the signature. So a relay that does not answer has no event, the last one runs out, and no event here ever says "down". A refusal gives none: it is about us, not about the relay.

A relay has an event when all of these hold:

- it is **online**, or it answers and wants a login. The rule names these two and no state that it leaves out, so a new state can never publish by mistake;
- that still holds now (`until` of the check is not over);
- it is known to be a relay of its own (`counts_as = 'relay'`). Of an address that may be the second one of another relay nothing is said, and of one that was never compared neither;
- it is among those that are read: whoever invents ten thousand relays makes no events here;
- no person excluded it, its address holds no secret path, and it is on no host of `own_hosts`;
- the next look comes before the event is over, or live hears it. Else it would look gone each time before it is looked at again.

Each relay has **one event an hour**, at a minute of its own, so that two thousand are no burst. One that has none yet, or that missed its minute, waits for none. An answer is told once. An event is over after 3 hours, three times the `frequency` that we state, and then it leaves `own_events`. It carries no `expiration` tag: two of three known relays that collect such events drop one that does.

<a id="tags"></a>
## The event of a relay: kind 30166

| Tag | What it says | From |
|---|---|---|
| `d`, `n` | the address, a root with its `/`, and the network | the relay |
| `rtt-open`, `rtt-read` | medians of the checks of 24 h, in ms: TCP, TLS and the upgrade; from the question to the first answer | `relay_checks`, those opened for a check |
| `R` | `auth`, `payment`, `writes`, `pow`, with `!` before what it does not ask for. How it answered wins over what its document says | the state, the document |
| `N`, `s`, `t`, `l` (`ISO-639-1`) | the NIPs, the software, the topics and the languages that it states | the document |
| `g` | the place, as exact as the file is and 4 letters at most, then each larger one around it; none behind a CDN | the country |
| `c` | `["c", check, "ok", time]` or `["c", check, "fail", time, reason]` for `open`, `read`, `nip11`, `http`, `ssl`, `dns`, `net`, `geo` | each with its own time |
| content | the document without its `pubkey`, when it is JSON and up to 16 KiB | the document |
| our own tags | [below](#own-tags) | |

What a check saw is told for 8 hours, and a fact that is asked once a day for 25. A relay that live hears while its new connections fail has no `c` `open` at all, and never `fail`: readers take that as "down". There is no `T`, which only an issue proposes; no `k`, as the kinds that we saw are not those that a relay accepts; and no `p`, which would call the person behind the relay.

A text goes out whole or not at all, up to 128 characters; of a list, 64 entries.

<a id="own-tags"></a>
### Our own tags

They always go out, so the 10166 always names them: `["extension", "bigbrotr-1", <page>]`. The page is [nip66/bigbrotr-1](../guide/nip66-bigbrotr-1.md): the certificate, the addresses, the network, the country, the `Server`, the attributes, and three that only who keeps the events and looks all the time can say.

- `["events-found", count, "all" or "some", since]`: the different events that we found there, and what we asked for: all kinds or some, and from which `created_at` on (0: all). A small installation found 12 where a large one found 12 million, and both are right. How many are no longer found is on the page of the relay and in no event: signed, it reads as an accusation.
- `["known-since", time]`: since when we know the relay.
- `["online-30-days", share, looked]`: of the time that somebody looked, how much it was online; and how much of 30 days that was.

<a id="size"></a>
### A relay with low limits

Each relay of `publish_to` is asked once a day for its document. When its `max_event_tags` or `max_message_length` is too small, the event gets smaller for all, in one order: our own tags, the larger places, all but 20 NIPs, the document, the other NIPs, the topics, the languages, the software, the place. What stays in any case is the relay, its times, its state and the checks. A relay that does not take even that gets none, and takes nothing from the others.

<a id="never"></a>
## What never goes out

One list, `nip66::NEVER`, against which every event is held before it is signed, whatever made it. The code writes none of these; the list is for the day on which somebody changes it. Each line has its test.

1. What a relay wrote in an answer: a `CLOSED`, a `NOTICE`, the body of an error. It can hold an address or a name.
2. A latitude or a longitude, or a place of more than 4 letters.
3. The key of the person behind a relay.
4. An address of this installation, as far as the host knows it.
5. An address with a secret path. `own_events` refuses such an event once more.
6. A host of `own_hosts`.

For who turns it on: a relay sees the address of this host and can write it into its own document; the document goes out as the relay gave it. Behind a router the host does not know that address, and line 4 cannot find it.

<a id="monitor"></a>
## Who speaks: kinds 10166, 0 and 10002

They are signed when publishing starts and when one of them says something else than before.

- **10166:** `frequency` 3600; `c` and `timeout` for each check that runs here, `net` and `geo` only with their files; `g`, the place that we look from, without which a time in ms says nothing; `method`, the page that explains how we look; `extension`.
- **0:** the `name` and `nip05` that the user gave, none when they gave none; what this key is, with the version, the page for operators and the `contact`; `website`, the page of the method.
- **10002:** the relays of `publish_to` and our own relay, each as `write`. With none of them there is no such event.

<a id="own-events"></a>
## The events that we sign, and how they are sent

`own_events` has every event that this installation signed, about relays and of the ranking ([nip85.md](nip85.md)), with its exact bytes: one for each key and address, the newest. Our own relay serves them from there; they are no rows of `events`, and a copy that we later find at a relay is one as any other. `own_event_send` has a row for each relay that an event goes to. Collect holds the one sender; maintain signs the ranking and sends nothing.

Each relay that the user named has one line: one connection that stays open, ten events a second at most, the newest first, those about relays before those of the ranking. What is due is read from the table alone, so a start goes on where the last run stopped, with the same bytes.

| A relay | Then |
|---|---|
| takes an event, or has it already | it is done |
| does not take it | the same bytes again after 1, 4, 25 and then each 30 minutes, an event about a relay until it is over |
| gives no connection or no answer, or asks for less | it rests by the same steps before it gets more of anything |
| takes nothing of a whole batch | it gets one event of that publication alone after each rest, until it takes one: a first ranking has 80,000 events |
| is no longer in the settings | nothing more is sent to it |
| is new in the settings | it gets who speaks and every event of the ranking, and of the relays what comes from then on |

No login is answered on these connections, and no certificate is taken that does not verify.

<a id="facts"></a>
## What is asked once a day

One GET of the document of a relay, which also shows its `Server` and its certificate, and one question to the name server, whose answer gives the addresses, the network and the country. `relay_fact` has what stands, with the time at which it was last seen so; `relay_facts` has a row for each value that was another one. The words of each are in `core/src/relay_fact.rs`. What could not be seen has no row, so the one before stays and grows old. The transaction that acknowledges an epoch writes `relay_fact`, so a value stands there only when its row in `relay_facts` is safe.

- `relay_fact` has a document whole up to 256 KiB, and beside it each field that cannot be read, with the reason. Of a value over 16 KiB `relay_facts` keeps the time and the size alone: `{"too_long": 217088}`. Another time in `created_at_lower_limit` or `created_at_upper_limit` is no other document: some relays write the time of now there.
- A certificate that does not verify costs a second connection, which alone shows why.
- Behind a CDN the network is that of the CDN, and there is no country. Of a host of `own_hosts` there is no address, network or country, and of its certificate no name and no issuer: both can name the host.

<a id="readers"></a>
## What a reader can misread

- **No event is no "down".** A reader knows that only by our `frequency`, and while we still publish about others. When only our Tor is broken, each Tor relay looks gone; no tag says that.
- **`N`** is what the document states, and no proof that it works.
- **One reader** (`quartz`) counts a relay as dead when no monitor gave an `rtt-open` in 24 h. That is why a relay that live hears still gets a new connection each 2 hours.
- **Two installations with one key** overwrite the events of each other. Nothing here sees that.
