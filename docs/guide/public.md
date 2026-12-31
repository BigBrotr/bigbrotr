# Open it to others

An installation answers on its own host only, and only to somebody with a token. There are three ways to let others in. Take the
first one that is enough.

| You want | Do this |
|---|---|
| to read it yourself from another computer | [a tunnel over SSH](#ssh) |
| to let some people or programs read | [a token for each](#token), and [a name with HTTPS](#internet) |
| to let everybody read | [a name with HTTPS](#internet), and `access = "public"` |

## From your own computer { #ssh }

Type this on your computer, with the name of the host, and leave it open:

```text
ssh -L 7070:127.0.0.1:7070 my-host
```

Then open the link that `./bigbrotr open` prints on the host. Nothing is on the internet, and nothing of the installation
changed.

## A token for each reader { #token }

`./bigbrotr token new alice` prints a secret, and `./bigbrotr open --token alice` prints it again, in a link. Alice opens the
pages, types it at `/login`, and stays logged in for 12 hours. A program sends it as [a header](http.md#the-first-request). It
reads everything but the status and the configuration of the host, and the secret part in the address of a paid relay: only a
token made with `--ops` opens these. `./bigbrotr token remove alice` ends it, and its open sessions, within 10 seconds.
`./bigbrotr token list` names them all.

A token goes over the network, so it needs HTTPS: the next part.

## On the internet { #internet }

You need a name that points to this host, and the ports 80 and 443 open. A small web server, Caddy, comes with the installation
and gets the certificate by itself.

**1. Name it.** Take your own name in the place of `bigbrotr.example.org`:

<!-- test: run:install -->
```sh
sed -i 's|^# BIGBROTR_DOMAIN=.*|BIGBROTR_DOMAIN=bigbrotr.example.org|; s|^COMPOSE_PROFILES=.*|COMPOSE_PROFILES=proxy|' .env
```

This replaces the whole line `COMPOSE_PROFILES`. When you have the [graphs](operate.md#graphs) on, write `proxy,observe` there.

**2. Choose who reads.** With no change, only people with a token. To let everybody read, set two keys under `[serve]` in
`bigbrotr.toml`. `url` is the address for Nostr clients, with your own name in it:

<!-- test: run:install -->
```sh
sed -i 's|^#* *access = .*|access = "public"|; s|^# url = .*|url = "wss://bigbrotr.example.org/relay"|' bigbrotr.toml
./bigbrotr config check
```

The part `exposed` of the check says what a stranger gets then: the events as they are stored, also those that their author
deleted later. A stranger never gets the status, the configuration or SQL, and none of the private messages and application data
of others (kinds 4, 78, 1059 and 30078). Read it before you go on.

`./bigbrotr prune --marked --to lean` takes the content of the deleted events out of the record. That is for good. An event that
its author deletes later stays whole until you run it again.

**3. Start it:**

<!-- test: run:install -->
```sh
./bigbrotr config env && docker compose up -d
```

When the data is on another disk, `config env` prints a `sudo install` line for the folder of Caddy: type it, then
`docker compose up -d`.

**4. Look from another network.** The first answer is `200`, or `401` when only people with a token read. The second one is always
`401`, because the status is for you alone:

<!-- test: run:install -->
```sh
curl -sI https://bigbrotr.example.org/
curl -s https://bigbrotr.example.org/v1/status  # 401
```

**A Nostr client** can read the events too, at `wss://bigbrotr.example.org/relay`. A person who logs in there with their own key
also gets the private messages and the application data that they sent or received, where the installation stores them whole. By
default it stores private messages without their content, so there are none to get.

**For yourself** nothing changes: `./bigbrotr open` and the tunnel work as before.

## Limits for strangers

Each visitor gets 4 requests at once and 200 million rows a minute, and cannot stop the collection. A visitor is an IPv4 address, or
a whole IPv6 network of the size `/48`. A search or a count that is too large gets an error that says what to ask instead.

Visitors take turns. Somebody with very many networks can still fill all places for visitors, so that the others
wait or get `503`: only what stands in front of BigBrotr, your proxy or your provider, can stop that. A request with your token has
places of its own.

## Behind a proxy that you have { #own-proxy }

You run nginx, Traefik or Caddy already? Then leave the profile `proxy` off, and send your name, with HTTPS, to
`http://127.0.0.1:7070`. The proxy has to do four things:

- keep in `Host` the name that the visitor asked for
- send the address of the visitor in `X-Forwarded-For`
- send `X-Forwarded-Proto: https`: without it the cookie of a login is not marked `Secure`, and a browser sends it over plain HTTP
  too
- let WebSockets through for `/relay`

Caddy and Traefik do all this by themselves. nginx does none of it until you write it.

Then name the proxy. Without this, what it says in the two `X-Forwarded` headers counts for nothing: the cookie is not `Secure`, and
**all visitors count as one address**, so when more than four ask at once, the others get `429`. A proxy on this host arrives
inside the installation with one of two addresses that Docker chose:

<!-- test: run:install -->
```sh
docker inspect -f '{{range .NetworkSettings.Networks}}{{println .Gateway}}{{end}}' "$(docker compose ps -q serve)"
```

Write both into `bigbrotr.toml`, under `[serve]`, with the numbers that you got, and apply as in step 3:

```toml
trusted_proxies = ["172.19.0.1", "172.31.255.1"]
```

After a `docker compose down` Docker can choose others: look again. Name nothing else here: whoever is on this list can say to be
any visitor.

## Take it back

Close both: the reading without a token, and the name. Caddy goes on until you remove it, also when `.env` no longer names it:

<!-- test: run:install -->
```sh
sed -i 's|^access = .*|access = "private"|' bigbrotr.toml
docker compose rm -sf proxy
sed -i 's|^COMPOSE_PROFILES=.*|COMPOSE_PROFILES=|' .env
./bigbrotr config env && docker compose up -d
```

With the graphs on, write `COMPOSE_PROFILES=observe` in place of the empty line. A visitor may have a copy of what they read.
