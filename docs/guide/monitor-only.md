# Check relays, store nothing

An installation can check relays and store no event. It answers which relays are up, how fast they are, what software they run and
what they ask for, and it can [publish that](census.md#publish) for clients that choose relays. It is the smallest installation:
3 GB of memory, and a disk that grows by checks alone.

## Start

An empty folder, and one word more than in [Install](install.md): `--store nothing`.

<!-- test: run:monitor -->
```sh
mkdir bigbrotr && cd bigbrotr && \
docker run --rm --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --yes --store nothing
docker compose up -d
```

The role `collect` does not run, so it has no container. The role `census` checks every relay that it knows, and finds new ones as
in every installation: [How relays are found and checked](census.md). To check a few relays only, name them:
`init --yes --store nothing --relay wss://relay.example.com --relay wss://relay.example.org`.

## Look

<!-- test: run:monitor -->
```sh
./bigbrotr status census
./bigbrotr relay list
```

The first checks take some minutes for a few relays, and some hours for the whole network. Until then the health of a relay is
`unknown`. `./bigbrotr relay show` with a URL has the checks of one relay, and `./bigbrotr stats relay-reach` in which part of the
last 30 days this host reached each one.

[The pages](pages.md) begin with the relays that are up. Where another installation has events, they say `not collected`: that is
no zero.

## Store events later

Change two lines of `bigbrotr.toml`, the level of the kinds and that of the encrypted ones. They are there already, with
`"skip"`:

```toml
[collect]
default = "full"

[collect.kinds]
encrypted = "lean"
```

`./bigbrotr config check` says what it costs in memory, disk and traffic before anything happens. Then
`./bigbrotr config env && docker compose up -d` starts the collector. The relays and their checks stay.
