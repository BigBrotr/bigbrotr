# Subject 6, the doors: HTTP, relay, access, turns, SQL

Part of `subject-6.md`; the numbers of the chapters go on from there.

## 3.7 HTTP

| Address | Gives |
|---|---|
| `GET /v1/meta`, `/v1/resolve?q=` | this installation; what an identifier is |
| `GET /v1/events`, `POST /v1/events` (a filter as JSON), `/v1/events/count` | lists, counts |
| `/v1/events/{id}`, `/v1/events/{id}/relays` | one event |
| `/v1/authors/{key}`, `/v1/authors/{key}/outbox` | one author |
| `/v1/relays`, `/v1/relays/{relay}`, `.../sessions`, `.../checks`, `.../documents` | relays; `{relay}` is the encoded address, one form only |
| `/v1/coverage`, `/v1/rank`, `/v1/stats`, `/v1/stats/{question}` | |
| `/v1/status`, `/metrics` | right `operate` |
| `/openapi.json` | made from the same values |

Filter: NIP-01 with `relay`, `sort`, `versions`, `limit`, `cursor` as our fields; one parser for body, command and URL. Times: seconds, a day, a month, an instant, a span, `now`. Ids: hex, `note`, `nevent`, `naddr`, `npub`, `nprofile`. A wrong name gets the nearest one. A pasted secret key is refused, written nowhere and never repeated.
Errors are a `Fault` as `application/problem+json`, six types: **wrong question** (400, all wrong fields in `errors[]`), **no right** (401, 403), **not found** (404, with the way on), **too much** (422; its text says "too much" or "too slow", and what narrows it), **not now** (429 or 503 with a time: no place, index incomplete, or which engine is silent), **our fault** (500, with the request id).
Each answer: request id, zstd or gzip, safety headers, open to other pages without a token. A tag only for files of the build and for statistics (question, day, rule).
JSON schemas are committed at 1.0.0 and not before. Until then every form may change.

## 3.8 The relay

NIP-01, 11, 42, 45, 50, 67, 77. At most 20 subscriptions, 10 filters each, 500 events a filter. Of an address only the newest version. A session is a list of subscriptions and one read at a time. EOSE says by NIP-67 whether more is there.
NIP-77: sessions of up to 1 M records of 40 B. With 256 MiB two at once, one more for each further 128 MiB, at most 8; one for each connection. More records: the refusal of NIP-77, and the client cuts the time.
Own signed events come later, with subjects 4 and 9: a filter with only our keys is answered from them, any other from the record.
Search: rules for each script stay (`search/analyzer/v1.rs`). It is off by default under 8 GB of memory. Its table and index: `store/search.rs`, T9.

## 3.9 Who may read

| Who | How | May |
|---|---|---|
| visitor | nothing | public installation: read all but hidden kinds |
| reader | token `read` | also in a private installation |
| operator | token `operate` | also status, metrics, secret paths of relays |
| a key | NIP-42 on the relay | hidden events that it signed or that name it. A token may name one key: then this key alone opens the relay of a private installation |

`access = "private" | "public"`, private by default. One type `Reader` (`core/reader.rs`) is made at the door and is an argument of every read; no function reads a header later. It chooses the engine user: `reader_public` cannot see rows of hidden kinds (row policy), so a forgotten test in our code shows nothing. Tokens stand in one file: name, right, SHA-256 of the token, a key if any. It is read again within 10 s. Comparison in constant time; At most 10 wrong tries a minute for a site. `init` makes the first token.
Hidden kinds: 4, 78, 1059, 30078, the mark `restricted` of `config/kinds.tsv`, one list. An answer that would name one says the same as for an id that nobody knows. By default 4 and 1059 are stored without content, so NIP-42 gives only the others whole. The guide says so.

## 3.10 Fair turns

`Room` of `core/room.rs` gets one rule more, for places in the engine, seats of the relay and bytes: a site (one IPv4, or one /48) gets its first place while one is free, and more only while it then holds at most as many as stay free. Half of the bytes are a fixed piece for each seat. No quota for a minute. 256 seats, 8 for a site; places 2 to 8 by the number of cores. The place of a client that went away is free at once, because its statement ends.
Behind a proxy the address comes from the header only when the proxy is named in the settings.

## 3.11 SQL and the bulk doors

Views of the record: `event`, `event_by_id`, `events_of`, `tagged`, `event_found`, `sighting`, `relay`, `session`, `transition`, `retention`, `horizon`, `spot_check`, `relay_health(days)`, `presence_of`, `coverage`, `current_event(kind)`, `follows`, `mutes`, `write_relays`, `restricted_served`. Those of the counts are made from their list (subject 5). Out go: `feed`, `kind_list`, `gone_month`, `id_checks`, `derived_state`, `author_day`, the views of tables that go, and the doubles of `current`.
`bigbrotr sql` starts the client of ClickHouse with the reader user and passes its formats through. It keeps: password from a file, a result file that appears whole, no control characters on a terminal. The reference of the views is written by a script at build time. The reference analyses run on ClickHouse; those that make sense on an exported folder get SQL for DuckDB. MCP: the settings of the official server, in the guide.

