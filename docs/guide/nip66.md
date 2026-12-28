# What a NIP-66 event of BigBrotr means

<!-- summary: How an installation of BigBrotr measures a relay, and what its kind 30166 events say and do not say. -->

An installation of BigBrotr can publish what it measures: one event of kind 30166 for each relay, signed by the key of that
installation. [NIP-66](https://github.com/nostr-protocol/nips/blob/master/66.md) names the tags, and this page says what they
mean when BigBrotr writes them. Each installation measures from one place, so ask more than one before you judge a relay.

## When there is an event

An event says one thing before all others: **this relay answered this installation at `created_at`.** That is the time of
the newest proof: a check, a request that got its answer, or the last message on a connection that was open already, also
only the answer to a ping.

A relay that does not answer gets no event that says so. Its last event gets old, and it has expired when it is older than
three times the `frequency` of the kind 10166 of its author: 3 hours, at the usual 3600 seconds. The event has no
`expiration` tag, because relays where people read these events drop one that has it.

| You see | It means |
|---|---|
| an event that has not expired | the relay answered at `created_at` |
| an event that has expired | this installation has not reached the relay since then |
| no event | nothing: no claim about the relay |
| no event of this author, for any relay, younger than twice its `frequency` | the installation itself has stopped, and says nothing about any relay |

## The outcome of each check: `c`

`["c", <check>, "ok" or "fail", <time>, <reason>, <detail>]`, one tag for each check that ran. The time is in Unix seconds,
and an empty one is `created_at`. A `fail` has its reason: a short word as `timeout`, `expired` or `auth-required`. An `ok`
has none, but `after-auth` for a `write` that the relay took only after a login. The detail is the HTTP status of the reason
`http`, or the number of bits of the reason `pow`.

| Check | What it tries |
|---|---|
| `open` | to open the WebSocket connection |
| `read` | to get one event or `EOSE` for a `REQ` with `limit:1` |
| `write`, `stored`, `retained` | to send a test event, to read it back, and to find it again a day later; only where the user turned it on |
| `nip11` | to read the document of the relay |
| `ssl` | to verify the certificate for the name of the host |
| `dns` | to find the addresses of the host |
| `net`, `geo` | to find the network and the place of the address |
| `http` | to read the headers of the answer that opened the connection |

- **No `c` tag** for a check: it did not run, or it is not reported, as an `open` that failed while the relay answered on
  another connection. It never means that the relay is down.
- **`ok` and no value tag:** the check ran, and there is no such value.
- A fault of the installation itself, as its own network, is never published.
- A result older than 8 hours is left out; one of `write`, `stored` and `retained` after 25 hours.

## The times: `rtt-open` and `rtt-read`

Each is the **median of 24 hours**: of all the checks that ended well in the 24 hours before `created_at`, in milliseconds. It
is not the last value. `rtt-open` runs from the start of the TCP connection to the end of the WebSocket upgrade, with TLS and
without DNS. `rtt-read` runs from the `REQ` to the first `EVENT` or `EOSE`. `rtt-write` is one value, from the test event to
its `OK`.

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

- [The tags of `bigbrotr-1`](bigbrotr-1/index.html): what an installation can add to each event.
- [The whole definition](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/spec/nip66.md), with its reasons and its
  measurements.
