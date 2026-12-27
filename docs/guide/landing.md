<!-- summary: Discover, monitor and archive the Nostr network, with provenance, on your own machine. -->

<div class="land hero"><div>

<p class="over">The Nostr network observatory</p>

# Which relays had that note, and when?

<p class="lede">BigBrotr finds the relays of the Nostr network, checks them, and keeps the public events that they serve, with where and when each one was seen. You run it on your own machine, and you ask it.</p>

<p class="notice"><span><b>There is no public release yet.</b> The first one will be 0.1.0. Until then you build it from its source, which is one more step.</span></p>

<p class="go"><a class="btn primary" href="#try">Try it</a><a class="btn" href="#demo">See the pages</a></p>

<p class="small">Free and open source. No account, and no telemetry.</p>

</div>

<!-- example -->

</div>

<div class="land">

## It says what it does not know { #what }

An archive that finds nothing can mean two things: the event was not there, or nobody looked. BigBrotr keeps the two
apart, for each relay and each month, so you can tell what a number proves.

<!-- picture: coverage | The page Coverage of an installation: for each month of 2026, how many of its relays were read whole, in part, refused, or were not asked yet. -->

<p class="cap">Our own test installation on 27 December 2026, two days after its start. It reads the past from the newest day backwards; the top part of each bar is what it has not asked for yet.</p>

<div class="cells"><div>

### Is this relay reliable?

Whether it is up, how fast it answers, and how much of the time your machine could reach it.
`bigbrotr relay show`, `bigbrotr stats relay-reach`

</div><div>

### How far does a note travel?

On how many relays the events of a month are found, and how long after the first the last one gave them.
`bigbrotr stats replication`, `bigbrotr stats arrival-spread`

</div><div>

### Was it really deleted?

What the relays that got a request of its author to delete an event did with that event.
`bigbrotr stats deletion-compliance`

</div><div>

### What do people publish?

Events by kind, by day and by month. An event that fifty relays have is counted once.
`bigbrotr stats events`, `bigbrotr stats authors`

</div><div>

### Who matters to whom?

A ranking that starts from the keys that you choose, not from ours.
`bigbrotr rank`

</div><div>

### Your own question

In SQL, over HTTP as JSON, or in files: Parquet and JSONL.
`bigbrotr sql`, `bigbrotr export`

</div></div>

</div>

<div class="land">

## Try it in three commands { #try }

<div class="two"><div>

**Until the first release,** one step comes before these: [build the image from the source](docs/dev/source.html), once.

This installation reads 20 relays and the last 7 days, on Linux with Docker. Here is
[what it needs and what it costs](docs/dev/requirements.html). When you like it, two lines in one file open it to the whole
network and all of its history, and nothing starts again.

Everything is in one folder and in Docker, and [two commands remove it](docs/dev/try.html#leave).

</div><div>

```sh
# write the installation, in an empty folder
mkdir bigbrotr && cd bigbrotr
docker run --rm --user "$(id -u):$(id -g)" \
  -e TZ="$(date +%z)" \
  -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 \
  init --yes --relays seeds:20 --since 7d

# start it
docker compose up -d

# look
./bigbrotr status
```

</div></div>

What `./bigbrotr status` prints on a large installation, some days later. Every value here is an example.

<!-- screen: status/status -->

</div>

<div class="land">

## The pages in a browser { #demo }

<!-- with a demo -->
The pages of a real installation, to click through without installing anything: a copy of one day, not live.

<p class="go"><a class="btn primary" href="demo/index.html">Open the demo</a></p>
<!-- with no demo -->
A demo that you can click through comes with the first release. Until then, this is how the pages begin.
<!-- end of the demo -->

<!-- picture: home | The first page of an installation: a box that takes an event, an author, a relay or a kind; the events stored, the relays that are up, and the largest kinds. -->

<p class="cap">The first page of our own test installation, 27 December 2026.</p>

</div>

<div class="land">

## Where to go next { #documents }

<div class="cells"><div>

### [Documents](docs/dev/index.html)

Install, operate, back up, restore and ask. A test runs every command that they show.

</div><div>

### [How it works](how/index.html)

One program, two databases, and what each part does. One page.

</div><div>

### [You run a relay?](operators/index.html)

What BigBrotr asks of your relay, and how to slow it down or block it.

</div></div>

</div>

<!-- with a post -->
<div class="land">

## Blog { #blog }

What we find in the network, and how BigBrotr is made. [All posts](blog/index.html), and [the feed](blog/atom.xml).

<!-- posts -->

</div>

<!-- end of the blog -->
<div class="land">

## Source { #source }

BigBrotr is one Rust program with ClickHouse and PostgreSQL, under the MIT or the Apache 2.0 license, as you choose. The
[code, the specification and the plan](https://github.com/BigBrotr/bigbrotr) are in one public repository, and so is this
site. A question or an error: [open an issue](https://github.com/BigBrotr/bigbrotr/issues). On Nostr the project is
`hello@bigbrotr.com`.

</div>
