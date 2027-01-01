# First answers

What to ask an installation that has just started. Each command reads and changes nothing.

## In a browser

<!-- test: run:install -->
```sh
./bigbrotr login-link
```

It prints the link that opens the pages on this host, and the `ssh` line for a browser on another machine. The link holds a
secret: give it to nobody. Right after the start it can say `serve does not run`: type it again after some seconds. The rest
of this page is the command line; [Open it to others](public.md) says how others get to read.

## Which relays are there, and are they up?

<!-- test: run:install -->
```sh
./bigbrotr relay list
```

One line per relay: its state, its health, and how long a connection takes; in a wide terminal also in which part of the
last 30 days this host could reach it. The health is `up`, `down` or `unknown`, as this host sees it; `unknown` is a relay
that no check has decided yet. The end of the list has the counts, and names the flags for the relays that wait to be
checked and for the second addresses of a relay. `--health down` or `--network tor` keeps a part of the list.

## What do I have of one relay?

Take a URL that your `relay list` prints, in the place of this one:

<!-- test: run:install -->
```sh
./bigbrotr relay show wss://seed1.example.net
```

The first line says whether the relay is up and whether it is read. Below it: how much it gave, how much of its history is
covered, the last checks, and on the line `asked` what this installation asked of it today. A read that still runs counts
with what it brought up to some seconds ago; one that has just begun can say `1 session is open, not counted yet`.
`--readings` lists each reading of the relay, `--checks` each check.

## Where is this event?

`./bigbrotr event note1…` takes an event as a client shows it: `note1…`, `nevent1…`, `naddr1…` or the hex id; or the short
id that a list prints. It prints the event and on how many relays it was seen, first when. Of the other relays it says one of
two things, and the difference matters: `absent` when a read of that relay covered the time of the event and did not find it,
`unknown` when nothing proves it ([Has a relay this event?](presence.md)).

In the first minutes the answer can be `cannot answer now: the id index is being rebuilt`. The same command works a little
later.

## Anything else

`./bigbrotr stats` lists the statistics, each with its newest number, and `./bigbrotr stats events` asks one of them: the
last 30 days, or the last 12 months of a question by month. `--since all` gives everything, `-v` says what a number counts,
and `--cite` how to cite it. The first numbers come when a whole day has ended; until then each command says the hour.

The read-only user of ClickHouse answers any question in SQL:

<!-- test: run:install -->
```sh
./bigbrotr sql "SELECT kind, count() AS events FROM bb.events GROUP BY kind ORDER BY events DESC LIMIT 10"
```

[Questions and views](sql-questions.md) names the view for each question, [SQL recipes](sql-recipes.md) has some
whole queries, and `./bigbrotr export` writes the events as lines, or tables as Parquet. An AI agent can ask too:
[Ask with an AI agent](mcp.md).

For a program, each command prints one JSON document with `--json` ([JSON documents](reference/schemas.md)). What
the pages show, the HTTP API gives as JSON at `http://127.0.0.1:7070/v1`, to a program that has a token: [Ask over HTTP](http.md).
