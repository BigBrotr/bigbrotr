# BigBrotr for relay operators

BigBrotr is software that a person installs to observe Nostr relays and keep the public events they serve. Each
installation is run by its own user; this project runs none. You see an installation by its `User-Agent` on every
WebSocket upgrade and every HTTP request:

```text
bigbrotr/<version> (+https://bigbrotr.com/operators)
```

## What one installation asks of a relay

- One live subscription.
- One history subscription with one page in flight (paged `REQ` or NIP-77).
- One check every 30 minutes on a fresh connection: open, then read, with the filter
  `{"kinds":[0,1,3,10002],"limit":1}`.

At most 12 new connections to one relay an hour, and 60 to all relays of one host an hour (start values).

## How to slow it

Answer HTTP 429, HTTP 503 with a `Retry-After` header, or `CLOSED` with `rate-limited:`. BigBrotr pauses the whole
host, doubles the pause up to 6 hours, and never reads this as "down".

## How to block it

Answer HTTP 403 on the upgrade for the `User-Agent` token `bigbrotr`, or block its IP address. A relay that refuses
for 7 days is shown as "refuses this installation", never as unreachable. After 7 days of HTTP 401, 402, 403 or 451
only, the installation opens one connection a day, to see whether the block has ended.

## What BigBrotr never does

It never pays, mines proof of work, publishes without its user's setting, changes its key per session, or hides its
`User-Agent`. The project cannot reach installations: there is no telemetry.
