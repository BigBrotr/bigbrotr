# First answers

What to ask an installation that has just started. Each command reads and changes nothing. It prints what the page with the same
word shows: first the answer, then the names of its parts, as `--checks`, and each part is there alone too. `--help` has the
filters of a command, with examples.

## In a browser

<!-- test: run:install -->
```sh
./bigbrotr login-link
```

It prints the link that opens the pages on this host, and the `ssh` line for a browser on another machine. The link holds a
secret: give it to nobody. Right after the start it can say `serve does not run`: type it again after some seconds. The rest
of this page is the command line; [Open it to others](public.md) says how others get to read.

## What is here?

<!-- test: run:install -->
```sh
./bigbrotr overview
```

The relays and how they answer, the events, and on how many relays one event is. The first counts come some minutes after the
start. Until the first day is over they are made again and again, and from then on each night. What is not counted yet says
"no data", and never 0.

`./bigbrotr guide` explains the words of every answer, and how each number is made.

## Which relays are there, and are they up?

<!-- test: run:install -->
```sh
./bigbrotr relays
```

One line per relay: how it answers now, how it answered in 90 days, and how many events it has here. It is what this host sees.
`--now online` or `--network tor` keeps a part of the list. `--not-checked` has the addresses that are not proved to be a relay,
and why.

## What do I have of one relay?

Take a relay of your own list in the place of this one:

<!-- test: run:install -->
```sh
./bigbrotr relay seed1.example.net
```

Whether it answers and how fast, how much it gave, and how much of that is on no other relay. `--checks` has each check,
`--read-back` how much of its past is read, and `--what-we-ask` what this installation asks of it.

## Where is this event?

`./bigbrotr event note1…` takes an event as a client shows it: `note1…`, `nevent1…`, `naddr1…` or the hex id; or the short
id that a list prints. It prints the event and the relays that have it, with the time at which each one had it first. Of the other
relays it says one of two things, and the difference matters: `not found` when a complete answer of the relay did not have it,
`not checked` when nobody knows ([Has a relay this event?](presence.md)).

## Which events, and how many?

<!-- test: run:install -->
```sh
./bigbrotr events --kind 1
./bigbrotr events --since 7d --by day
```

The newest notes, then the events of each of the last 7 days. `--author npub1…`, `--tag t=nostr` and `--relay nos.lol` keep a part,
and `--follow` goes on with what comes from now on. `./bigbrotr search` with an id, a name or words says what they can mean.

## Numbers over time

<!-- test: run:install -->
```sh
./bigbrotr statistics
./bigbrotr statistic events
```

One number of each statistic, by month; then one statistic with its parts. [How it is counted](methods.md) says what each one
means, and [How to cite](cite.md) how to write one down.

## Anything else

The read-only user of ClickHouse answers any question in SQL:

<!-- test: run:install -->
```sh
./bigbrotr sql "SELECT kind, count() AS events FROM bb.events GROUP BY kind ORDER BY events DESC LIMIT 10"
```

[Questions and views](sql-questions.md) names the view for each question, [SQL recipes](sql-recipes.md) has some
whole queries, and `./bigbrotr export` writes the events as lines, or tables as Parquet. An AI agent can ask too:
[Ask with an AI agent](mcp.md).

For a program, each command prints one JSON document with `--json`, and a list as a file with `--csv`. The same document is at
`http://127.0.0.1:7070/v1`, to a program that has a token: [Ask over HTTP](http.md).
