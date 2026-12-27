# How it works

<!-- summary: What BigBrotr is made of: one program in four roles, two databases, and the rule that makes its numbers mean something. -->

BigBrotr is one program that runs in four roles, and two databases, on one machine. Docker Compose starts them.

| Role | What it does |
|---|---|
| `collect` | holds a connection to each relay, takes the new events as they come, and reads the past from the newest day backwards |
| `census` | checks the relays: are they up, how fast do they answer, what do they say about themselves; and it finds new ones |
| `serve` | gives the pages, the HTTP API, and the archive to other Nostr programs; it reads and never changes the record |
| `maintain` | counts each day when it has closed, makes the backups and checks them, and sends you a message when something is wrong |

**ClickHouse holds the record:** each event once, and beside it one row for each relay that gave it, with the first time and
the way it came. **PostgreSQL holds the work in progress:** the list of relays, and how far each one has been read.

## What an event goes through

1. A relay gives an event. Its id and its signature are checked on the bytes that came; a wrong one is not kept.
2. The event is written, then where it was seen, then what the relay was asked. In this order nothing in the record names an
   event that is not there, also after a crash.
3. When a day has closed, the statistics of that day are counted from the record. They can always be counted again.

## Why it can say "not there"

For each relay BigBrotr writes down which span of time it asked for, and how the answer ended. An event that is missing in a
span that was read to its end is **absent**. In any other case the answer is **unknown**, and says why: not asked yet, refused,
or not provable. No page and no command prints a zero where the truth is that nobody looked.

## More

- [The architecture](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/ARCHITECTURE.md): the data model and what holds it
  together.
- [The specification](https://github.com/BigBrotr/bigbrotr/tree/dev/docs/spec): every part, with its reasons.
- [What it asks of a relay](../operators/index.html), and [what it needs of your machine](../docs/dev/requirements.html).
