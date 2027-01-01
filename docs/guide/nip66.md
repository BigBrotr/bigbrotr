# What a NIP-66 event of BigBrotr means

<!-- summary: How an installation of BigBrotr measures a relay, and what its kind 30166 events say and do not say. -->

An installation of BigBrotr can tell others what it sees: one event of kind 30166 for each relay that answers, signed by the key
of that installation. [NIP-66](https://github.com/nostr-protocol/nips/blob/master/66.md) names the tags, and this page says
what they mean when BigBrotr writes them. Each installation looks from one place, so ask more than one before you judge a
relay.

## When there is an event

An event says one thing before all others: **this relay answered this installation at `created_at`.** That is the time of its
last answer: to a check, to a question, or the last message on a connection that was open already.

A relay that does not answer gets no event that says so. Its last event gets old, and it is over when it is older than three
times the `frequency` of the kind 10166 of its author: 3 hours. The event has no `expiration` tag, because relays where people
read these events drop one that has it.

| You see | It means |
|---|---|
| an event that is not over | the relay answered at `created_at` |
| an event that is over | this installation has not heard the relay since then, or cannot say any more that it is a relay of its own |
| no event | nothing: no claim about the relay |
| no event of this author, for any relay, younger than twice its `frequency` | the installation itself has stopped, and says nothing about any relay |

Of an address that may be a second one of another relay there is no event until it is known. Also a relay in a network of the
user has none, and one whose address holds a secret.

## The outcome of each check: `c`

`["c", <check>, "ok" or "fail", <time>, <reason>]`, one tag for each check. The time is in Unix seconds. A `fail` has its
reason in a short word, as `expired` or `auth-required`.

| Check | What it tries |
|---|---|
| `open` | to open the WebSocket connection |
| `read` | to get one event or `EOSE` for a question |
| `nip11` | to read the document of the relay |
| `http` | to read the headers of that answer |
| `ssl` | to verify the certificate for the name of the host |
| `dns` | to find the addresses of the host |
| `net`, `geo` | to find the network and the place of the address |

- **No `c` tag** for a check: it did not run, or it is not told, as an `open` that failed while the relay answered on another
  connection. It never means that the relay is down.
- **`ok` and no value tag:** the check ran, and there is no such value.
- A fault of the installation itself, as its own network, is never published.
- `open` and `read` are told for 8 hours. The others run once a day, and are told for 25.

## The times: `rtt-open` and `rtt-read`

Each is the **median of 24 hours**: of all the checks that ended well in the 24 hours before `created_at`, in milliseconds. It
is not the last value. `rtt-open` runs from the start of the TCP connection to the end of the WebSocket upgrade, with TLS and
without DNS. `rtt-read` runs from the `REQ` to the first `EVENT` or `EOSE`.

A time is a fact of the place that measured it: the `g` of the kind 10166, a cell of about 1,250 × 625 km around the
installation.

## The place of a relay: `g`

The first `g` is the most exact one, and the shorter ones after it are there for a search with `#g`. It is never more exact
than the database of addresses: four characters at most, about 39 × 20 km.

A relay behind a content delivery network (CDN) has **no `g`**: its address is the edge of that network, and nobody can see
from there where the relay is.

## What a refusal hides

A relay can refuse this installation: too many connections, a blocked address, a `CLOSED` with `blocked:`. That says what the
relay does to this monitor, not how the relay is. So it is never published as a failure: there is no event from that check,
and the last one expires. From these events alone, a relay that refuses the installation looks like one that is down.

`auth-required` is an answer and no refusal: the relay works, and wants a login. It is there as the reason of a `fail` of
`read`.

## More

- [The tags of `bigbrotr-1`](bigbrotr-1/index.html): what an installation adds to each event.
- [The whole definition](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/spec/nip66.md), with its reasons and
  with what never goes out.
