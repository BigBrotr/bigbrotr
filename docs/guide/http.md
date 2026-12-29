# Ask over HTTP

Everything that the pages show, a program gets as JSON at `http://127.0.0.1:7070/v1`. The API only reads: no request changes
anything.

## The first request

Make a token with a name for your program, and send it with each request:

<!-- test: run:install -->
```sh
TOKEN=$(./bigbrotr token new script | sed -n 's/^secret  //p')
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/meta
```

A new token works within 10 seconds. `echo "$TOKEN"` shows it, and `./bigbrotr open --token script` prints it again, in a link.
`./bigbrotr token remove script` ends it. While `curl` runs, the other users of this host can read the token in the list of
processes (`ps`): there, let a program send the header.

Without a token the answer is an error, unless the installation is [open to everybody](public.md):

<!-- test: run:install -->
```sh
curl -s http://127.0.0.1:7070/v1/meta  # 401
```

`/v1/meta` says what this installation has: its version, since when it collects, and its limits.

## One example of each thing

**Relays.** The list, and one relay. The address of a relay is its URL with a `/` in the place of `://`. Put one of your own
list in the place of `seed1.example.net`:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/relays?limit=2"
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/relays/wss/seed1.example.net
```

**What is this?** Any identifier, as a client shows it: an id, a `note1…`, an `npub1…`, the URL of a relay. The answer has the
address to ask next, in `links.self`, or it is an error with the status 404: nothing of that name is here.

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/resolve?q=wss://seed1.example.net"
```

**Events.** The newest notes, with a filter in the address, or with a filter of NIP-01 in the body:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?kinds=1&limit=2"
curl -s -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"kinds": [1], "limit": 2}' http://127.0.0.1:7070/v1/events/query
```

`/v1/events/` with an id has one event with its presence on the relays, and `/v1/authors/` with a key has one author.

**How many?** The count of a filter:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events/count?kinds=1"
```

**A statistic.** Every question has an address with its name, and `/v1/stats` lists them. The first numbers come when a whole day
has ended, and those of whole months after a month. Before that the answer is an error that says when:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7070/v1/stats
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/stats/events?kinds=1"  # 200, and 503 on the first day
```

[HTTP API](reference/api.md) has every address, what it takes, and one whole answer of each. The installation has the same page
at `/docs`, with five requests to copy.

## Read an answer

The answer to a count, here of the reactions to one event:

<!-- answer: /v1/events/count -->

- `format` names the document and its version: `bigbrotr.events/1`. Ignore a key that you do not know: a later version can
  have more.
- **`null` is "not known", and `0` is a count.** Where a value is missing for a known reason, `missing` has the reason.
- A name that ends with `_ms` is in milliseconds: a time counts from 1970 (`as_of_ms`), and a duration does not (`behind_ms`). A
  `created_at` is in seconds since 1970, as Nostr has it.
- **A list is a page.** Send its `next` back as `cursor`, with the same filter. The end is `next: null`, and nothing else is: a
  page can be short, or empty, and still have a `next`.
- A statistic carries the words to [cite it](cite.md) in `cite`.

## Follow what is new

Do not ask with `since` of your last event: history brings old events every day, and you would miss them. Ask in the order of
their arrival, and keep `next`:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?sort=arrived_ms&arrived_since=now&limit=100"
```

The first answer is empty and has a `next`. Send it as `cursor`, then the `next` of that answer, and so on: they bring every event
that was stored since. An event can come a second time, when more of it was stored later, so look at the id. When `behind_ms` is
0 you have everything that is stored now: wait some seconds and ask again. The way back is 35 days long, or as `arrivals` in
`bigbrotr.toml` says. For more, take a folder of `./bigbrotr export` first.

**Only the new ones?** Add `since=48h`. It leaves out what its author dated before that, also when somebody sends it late. In the
first weeks history brings so many old events that a program which asks for all of them falls behind.

## When it says no

An error is JSON too, with the status of HTTP and a `type` that never changes its name. A wrong filter says what is wrong with
it:

<!-- test: run:install -->
```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7070/v1/events?limit=9999"  # 400
```

| Status | `type` ends with | What your program does |
|---|---|---|
| 400 | `invalid-filter` | reads `errors`: one line for each field that is wrong |
| 401 | `token-required` | sends a token |
| 403 | `token-scope` | the status and the configuration need a token made with `--ops` |
| 404 | `not-found` | it is not here, and the search for it was complete. Without a token it can also be of a kind that only a token opens |
| 422 | `query-too-broad` | asks for less: `fits` has the oldest `since` that works, when the estimate knows one |
| 429 | `rate-limited` | waits for `retry_after_s` |
| 503 | `busy`, `index-incomplete`, `statistics-unavailable` | waits for `retry_after_s` |

These are the ones that a program meets most. Each installation explains all types at `/docs/problems`.

**A quota counts rows that are read,** not requests. A new token has none. `./bigbrotr token new site --rows-per-minute 200M` makes
one with a quota, for a program that is not yours, and the header `ratelimit` of its answers says what is left.
