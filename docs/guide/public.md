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

Then open the link that `./bigbrotr login-link` prints on the host. Nothing is on the internet, and nothing of the installation
changed.

## A token for each reader { #token }

`./bigbrotr token new alice` prints a secret, and `./bigbrotr login-link --token alice` prints it again, in a link. Alice opens the
pages, types it at `/login`, and stays logged in for 12 hours. A program sends it as [a header](http.md#the-first-request). It
reads everything but the status and the configuration of the host, and the secret part in the address of a paid relay: only a
token made with `--ops` opens these. `./bigbrotr token remove alice` ends it, and its open sessions, within 10 seconds.
`./bigbrotr token` names them all.

A token goes over the network, so it needs HTTPS: the next part.

## On the internet { #internet }

You need a name that points to this host, and the ports 80 and 443 open. A small web server, Caddy, comes with the installation
and gets the certificate by itself.

In `bigbrotr.toml`, under `[serve]`, take the `#` away from three lines and write your own name in the place of
`bigbrotr.example.org`:

<!-- test: run:install -->
```sh
sed -i 's|^# url = .*|url = "https://bigbrotr.example.org"|; s|^# https = .*|https = true|' bigbrotr.toml
sed -i 's|^# access = .*|access = "public"|' bigbrotr.toml
./bigbrotr settings
```

Leave the second line out to let only people with a token read. The line `who reads` of `settings` says what you chose. With
`access = "public"` a stranger gets the events as they are stored, also those that their author deleted later, and the private
messages, as far as the installation stores them: without their text by default, but with who wrote to whom, and when. A stranger
never gets the status, the configuration or SQL. Read it before you go on.

Then start it:

<!-- test: run:install -->
```sh
./bigbrotr apply
```

Look from another network. The first answer is `200`, or `401` when only people with a token read. The second one is always
`401`, because the status is for you alone:

<!-- test: run:install -->
```sh
curl -sI https://bigbrotr.example.org/
curl -s https://bigbrotr.example.org/v1/status  # 401
```

**A Nostr client** can read the events too, at `wss://bigbrotr.example.org/relay`: those that the installation stores whole.

**For yourself** nothing changes: `./bigbrotr login-link` and the tunnel work as before.

## Somebody asks you to take something out { #take-out }

`./bigbrotr remove npub1…` says how many events of that pubkey are here, and asks. After your yes they go, and no event of it is
stored again. `note1…` in its place takes one event out. `./bigbrotr removed` lists all that you took out and how far it is, and
`./bigbrotr removed --allow 3` lets what number 3 took out come in again. [The backup](backup.md) has it for some time.

## Limits for strangers

Each visitor gets 4 requests at once and 200 million rows a minute, and cannot stop the collection. A visitor is an IPv4 address, or
a whole IPv6 network of the size `/48`. A search or a count that is too large gets an error that says what to ask instead.

Visitors take turns. Somebody with very many networks can still fill all places for visitors, so that the others
wait or get `503`: only what stands in front of BigBrotr, your proxy or your provider, can stop that. A request with your token has
places of its own.

## Behind a proxy that you have { #own-proxy }

You run nginx, Traefik or Caddy already? Then set `url` and leave `https = false`, and send your name, with HTTPS, to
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

Write both into `bigbrotr.toml`, under `[serve]`, with the numbers that you got, then `./bigbrotr apply`:

```toml
trusted_proxies = ["172.19.0.1", "172.31.255.1"]
```

After a `docker compose down` Docker can choose others: look again. Name nothing else here: whoever is on this list can say to be
any visitor.

## Take it back

Close both, the reading without a token and the name. `apply` ends Caddy too:

<!-- test: run:install -->
```sh
sed -i 's|^access = .*|# access = "private"|; s|^url = .*|# url = ""|; s|^https = .*|# https = false|' bigbrotr.toml
./bigbrotr apply
```

A visitor may have a copy of what they read.
