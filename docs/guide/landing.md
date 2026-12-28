<!-- summary: BigBrotr finds the relays of Nostr, keeps the public events that they serve, and records which relay had each one and when. Open source, on your own machine. -->

<div class="land hero"><div>

<p class="over">The Nostr network observatory</p>

# See what really happens on Nostr

<p class="lede">Nostr has no centre, so nobody sees all of it. BigBrotr finds the relays, keeps the public events that they serve, and records which relay had each event, and when. Then you ask it.</p>

<p class="small">For people who run relays, build clients, or study Nostr.</p>

<p class="go"><a class="btn primary" href="#try">Run your own</a><a class="btn" href="docs/dev/index.html">Read the guide</a></p>

<!-- before the first release -->
<p class="small">Free and open source. No account, and no telemetry. The first release, 0.1.0, is in preparation.</p>
<!-- from the first release on -->
<p class="small">Free and open source. No account, and no telemetry.</p>
<!-- end of both -->

</div>

<!-- example -->

</div>

<div class="land">

## What you can ask { #what }

<div class="cells"><div>

### Where is this note?

Which relays had it, which one first, which ones did not have it, and for which ones nobody knows.

</div><div>

### Can I rely on this relay?

Whether it is up, how fast it answers, what it accepts, and how much of the time your machine could reach it.

</div><div>

### How far does a note travel?

On how many relays the events of a month are, and how long after the first relay the last one gave them.

</div><div>

### Was it really deleted?

What the relays that got the author's deletion request did with the event.

</div><div>

### What do people publish?

Events by kind, by day and by month. An event that fifty relays have is counted once.

</div><div>

### Who matters to whom?

A ranking of authors that starts from the keys that you choose, not from ours.

</div></div>

</div>

<div class="land">

## How it works { #how }

One program and two databases, on one machine, with all data in one folder.

<div class="cells steps3"><div>

### Find

It starts from a list of relays, follows the addresses that people publish, and checks each relay it finds.

</div><div>

### Keep

It listens to what is new, and reads the past from the newest day backwards. It checks the signatures, and notes each relay that had the event.

</div><div>

### Ask

In a browser, on the command line, in SQL, over HTTP, or in files that other programs read.

</div></div>

<!-- picture: home | The first page of an installation: a box that takes an event, an author, a relay or a kind; the events stored, the relays that are up, and the largest kinds. -->

<p class="cap">The first page of our own test installation, 27 December 2026. More in <a href="how/index.html">How it works</a>.</p>

</div>

<div class="land">

## It says what it does not know { #honest }

An archive that finds nothing can mean two things: the event was not there, or nobody looked. BigBrotr keeps the two
apart, for each relay and each month, so you know what a number proves.

<!-- picture: coverage | The page Coverage of an installation: for each month of 2026, how many of its relays were read whole, in part, refused, or were not asked yet. -->

<p class="cap">Our own test installation on 27 December 2026, two days after its start. It reads the past from the newest day backwards; the top part of each bar is what it has not asked for yet.</p>

</div>

<div class="land">

## Run your own { #try }

<div class="two"><div>

<!-- before the first release -->
**Until the first release,** one step comes before these: [build the image from the source](docs/dev/source.html), once.

This small installation reads 20 relays and their last 7 days, on Linux with Docker. It needs 3 GB of memory and about 13 to
18 GB of disk for the 7 days (estimates). When you like it, two lines in one file open it to the whole network and all of
its history, and nothing starts again.
<!-- from the first release on -->
On Linux with Docker. The first line makes the folder `bigbrotr` and asks four questions. To try it small, answer the first
one with the best 20 relays and the third one with `7d`: it needs 3 GB of memory and about 13 to 18 GB of disk for the 7
days (estimates). When you like it, two lines in one file open it to the whole network and all of its history, and nothing
starts again.
<!-- end of both -->

- [What it needs and what it costs](docs/dev/requirements.html)
- [The installation, step by step](docs/dev/install.html)
- [How to remove it](docs/dev/try.html#leave), with two commands

</div><div>

<!-- before the first release -->
```sh
# write the installation, in an empty folder
mkdir bigbrotr && cd bigbrotr && \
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
<!-- from the first release on -->
```sh
# write the installation, in a new folder
curl -fsSL https://bigbrotr.com/install | sh

# start it
cd bigbrotr
docker compose up -d

# look
./bigbrotr status
```
<!-- end of both -->

</div></div>

</div>

<!-- with a post -->
<div class="land">

## From the blog { #blog }

What we find in the network, with the numbers and the way to check them. [All posts](blog/index.html), and [the feed](blog/atom.xml).

<!-- posts -->

</div>

<!-- end of the blog -->

<div class="land">

## The project { #project }

<div class="cells"><div>

### Source

One Rust program, under the MIT or the Apache 2.0 license. The code, the specification and the plan are
[public](https://github.com/BigBrotr/bigbrotr).

</div><div>

### You run a relay?

What BigBrotr asks of your relay, how to know it in your log, and how to slow it down or block it:
[for relay operators](operators/index.html).

</div><div>

### A question or an error?

[Open an issue](https://github.com/BigBrotr/bigbrotr/issues). On Nostr the project is `hello@bigbrotr.com`.

</div></div>

</div>
