# BigBrotr for relay operators

<!-- summary: What BigBrotr is, what it asks of your relay, and how to slow it down or block it. -->

You run a relay, and `bigbrotr` is in your log. This page says what it is, what it asks of you, and how to slow or stop it.

## What it is

BigBrotr is open-source software that a person installs to observe Nostr relays and to keep the public events that they
serve. Each installation belongs to the person who runs it. This project runs one, for tests, from the newest build. The
project holds none of the data of the others and cannot reach them: there is no telemetry.

## How to recognise it

Every WebSocket upgrade and every HTTP request has this `User-Agent`:

```text
bigbrotr/<version> (+https://bigbrotr.com/operators)
bigbrotr/<version> (+https://bigbrotr.com/operators; mailto:relays@example.org)
```

The second form has the contact of the person who runs it, when they set one. A build that is not a release has a `+` and
seven digits after the version; the installation of the project is one of those. There is no list of addresses. Anyone can
send this header, so it proves nothing. An installation that logs in (AUTH) uses one key, always the same: its
identity key, which also signs what it publishes about relays (NIP-66), unless its user named another one for that. The test that
writes (below) has a key of its own.

## What it asks

| Request | What it is for | How often |
|---|---|---|
| `REQ {"kinds":[…],"limit":0}` | new events as they come | one subscription that stays open |
| `REQ {"kinds":[…],"since":…,"until":…,"limit":…}` | what it missed after a break | once after each break |
| `REQ {"since":…,"until":…,"limit":…}` | history, one page after the other | one page at a time, until history is done; then once a day the last 2 days, when it has no live subscription |
| `COUNT` and `NEG-OPEN` with `since` and `until` | history on a relay with NIP-77: only the ids that are missing | in place of the pages; then once an hour for the time since the last one, and once a day for the last 2 days (every hour while its live subscription does not run without a break) |
| `REQ {"ids":[…],"limit":…}` | the events that it lacks, and small samples that check an answer | at most 500 ids in one request |
| `REQ {"kinds":[0,1,3,10002],"limit":1}` on a new connection | whether the relay works | every 30 minutes, or every 2 hours while its live subscription delivers |
| HTTP `GET` with `Accept: application/nostr+json` | the document of the relay (NIP-11) | every 6 hours |
| a connection to a path that does not exist, `/bb-` and 16 characters; then `REQ {"kinds":[0,1,3,10002],"until":…,"limit":50}` there and on your relay | whether another path of the same host is another relay or only another name | about every 30 days, and when it finds a new path |

It publishes nothing. Two things are there for the person who installs to turn on: a test that writes one small event (kind
30078) once a day, in place of the last one and with an end date when your relay knows NIP-40, and reads it back; and the
publication of [its measurements](../nip66/index.html) (NIP-66) on the relays that they name.

## How much

For one installation, all of these together:

| Limit | One relay | All relays of one host |
|---|---|---|
| New connections | 12, and one more each 5 minutes | 60, and one more each minute |
| Questions at once | 2 to read it, 2 to check it | the same, for all of them together |
| Open sockets | 1 for live, 1 for history, and a check now and then | the same for each relay |

The person who runs it can name the hosts that are their own: there only the limits of one relay hold.

A question more goes out only after an answer. When your relay says that it is too much, BigBrotr waits, longer each time.
It asks for the text of an event once. What it has read it looks at again later, more and more seldom.

## How to slow it

Answer with one of these, and add how long to wait if you like:

- HTTP 429, or HTTP 503 with a `Retry-After` header, on the upgrade
- `CLOSED` with `rate-limited:` and the milliseconds to wait, as NIP-01 has it

BigBrotr then asks nothing new of the whole host, for the time that you gave or at least 60 seconds. Each further refusal
doubles the pause, up to 6 hours. After it the questions go one at a time, 3 seconds apart, and twice as far apart after each
further refusal, up to an hour; the distance is half after each 10 minutes without one. It never reads this as "down". An open
subscription stays open until you close it.

It reads the usual words of a `NOTICE` (`rate`, `limit`, `slow`) in the same way, and the maximum of a `NEG-ERR blocked`. It
asks for 500 events in one question, or for the `max_limit` of your NIP-11 document when that is less; only an installation that does not keep the events of the kinds 10002 and 30166 asks for the
last 500 of those too, of 20 relays at most and whatever that document says.

## How to block it

- **Every installation:** HTTP 403 on the upgrade for the `User-Agent` token `bigbrotr`, or `CLOSED` with `blocked:` as the
  answer to its subscription.
- **One installation:** its address. Better with an HTTP 403 than with a firewall that drops the packets: a dropped packet
  looks like a relay that is down, and BigBrotr tries again.

After 7 days of refusals only, your relay is shown as "refuses this installation", never as unreachable. When each of
them was a plain no (HTTP 401, 402, 403 or 451, or `blocked:`), BigBrotr then opens one connection a day, to see whether
the block has ended. After 30 days it leaves your relay out of its reads and keeps that one connection.

There is no file to opt out. BigBrotr reads no `robots.txt`, and no NIP has such a rule.

## What it does with what it reads

It stores the public events and that your relay had them. Of private messages and other encrypted kinds it keeps no
content, unless its user chose to. Its user can search the events, export them and serve them to others. A request about
data goes to the person who runs the installation: the project has only the data of its own one.

## How it shows your relay

| Words | Meaning |
|---|---|
| waiting (rate limit) | your relay asked for a pause |
| refuses this installation | your relay has refused it for 7 days; it says nothing about others |
| down, unreachable from this installation | no answer from there; others may reach you |
| `violation` | your relay sent false data: ids or signatures that are wrong, or a list of NIP-77 with many ids that it then does not serve |
| `inconsistent` | two answers do not agree: this window is not proven. For example your relay served by id an event that it had left out of its list |

If one of these is wrong, [tell the project](https://github.com/BigBrotr/bigbrotr/issues), with the name of the relay and
the hour.

## Contact

- The person who runs an installation: the contact in its `User-Agent`, when there is one.
- The software, or the installation of the project, misbehaves: open an
  [issue](https://github.com/BigBrotr/bigbrotr/issues) with the `User-Agent` and the hour.
- Your relay is in the list that new installations start with, and you want it out: ask in an issue.

## What it never does

It never pays, mines proof of work, publishes without its user's setting, changes its key for each session, or hides its
`User-Agent`.

## Changes of this behaviour

- 2026-12-24: the first version of this page.
