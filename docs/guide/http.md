# Ask over HTTP

Everything that the pages show, a program gets as JSON. The address of the data is that of the page with `/v1` in front: the page of
a relay is `/relay/nos.lol`, and its data is at `http://127.0.0.1:7070/v1/relay/nos.lol`. The API only reads: no request changes
anything.

## The first request

Make a token with a name for your program, and send it with each request:

<!-- test: run:install -->
```sh
TOKEN=$(./bigbrotr token new script -q)
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/installation
```

It says what this installation looks at, and how much of it was read. A new token works within 10 seconds. `echo "$TOKEN"` shows it,
and `./bigbrotr login-link --token script` prints it again, in a link. `./bigbrotr token remove script` ends it. While `curl` runs, the
other users of this host can read the token in the list of processes (`ps`): there, let a program send the header.

Without a token the answer is an error, unless the installation is [open to everybody](public.md):

<!-- test: run:install -->
```sh
curl -s http://127.0.0.1:7070/v1/installation  # 401
```

## One example of each thing

**Relays.** The list, and one relay. Put one of your own list in the place of `seed1.example.net`:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/relays?now=online&limit=2"
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/relay/seed1.example.net
```

**What is this?** An id, a `note1…`, an `npub1…`, a relay, a kind, a name or words:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/search?q=seed1.example.net"
```

**Events.** The newest notes, with a filter in the address, or with a filter of NIP-01 in the body:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?kind=1&limit=2"
curl -s -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"kinds": [1], "limit": 2}' http://127.0.0.1:7070/v1/events
```

With `with=relays` each event has its relays. `/v1/event/` with an id has all of one event, and `/v1/pubkey/` with a key all of one
pubkey.

**How many?** `by` counts the events in the place of the list, by `day`, `month` or `kind`:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?kind=1&since=7d&by=day"
```

**A statistic.** The list has one number of each, and each one has an address with its word ([How it is counted](methods.md)):

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/statistics
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/statistic/events
```

[HTTP API](reference/api.md) has every address, what it takes, and one whole answer of each. The installation has the same as
data at `/openapi.json`.

## Read an answer

- **`null` is "no data", and `0` is a count.**
- Ignore a key that you do not know: a later version can have more.
- A time that this installation measured ends in `_ms` and is in milliseconds since 1970. Every other time is in seconds, as
  `created_at` and `as_of`, the time of the answer.
- `counted_to` is the last day that is in the numbers, and `as_of=2026-12-31` asks for those of another day.
- **A list is a page.** Send its `next` back as `after`, with the same question. The end is `next: null`, and nothing else is: a
  page can be short, or empty, and still have a `next`.
- `list=` with the name of a list gives that list alone, and with `format=csv` its rows as a file: `/v1/kinds?list=kinds&format=csv`.

## Follow what is new

Do not ask with `since` of your last event: reading back brings old events every day, and you would miss them. Ask in the order of
their arrival, and keep `next`:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?order=arrival&limit=100"
```

The first answer is empty and has a `next`. Send it as `after`, then the `next` of that answer, and so on: they bring every event
that was stored since. An event can come a second time, when more of it was stored later, so look at the id. When an answer is
empty you have everything that is stored now: wait some seconds and ask again. The way back is 35 days long, or as `arrivals` in
`bigbrotr.toml` says. For more, take a folder of `./bigbrotr export` first.

**Only the new ones?** Add `since=48h`. It leaves out what its author dated before that, also when somebody sends it late. In the
first weeks so many old events come that a program which asks for all of them falls behind.

In a terminal `./bigbrotr events --follow --json` does all this, one event on a line.

## When it says no

An error is JSON too, with the status of HTTP and a `type` that never changes its name. A wrong question says what is wrong with
it:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?limit=9999"  # 400
```

The `type` is an address of your installation: `/guide#invalid-filter` is the row that says what it means and what to do, and that
page has them all. A program needs two rules: on a 4xx it changes its question, and on a 429 or a 503 it waits for `retry_after_s`.

**A quota counts rows that are read,** not requests. A new token has none. `./bigbrotr token new site --rows-per-minute 200M` makes
one with a quota, for a program that is not yours, and the header `ratelimit` of its answers says what is left.
