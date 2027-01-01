# The tags of `bigbrotr-1`

<!-- summary: The tags that an installation of BigBrotr adds to its NIP-66 events: the certificate, the addresses and the network of a relay, how many events it has, and how long it was online. -->

An installation of BigBrotr that publishes what it sees adds the tags of this page to each event of kind 30166. The kind 10166
of the same author says so, with the name of the format and this address:

```json
["extension", "bigbrotr-1", "https://bigbrotr.com/nip66/bigbrotr-1"]
```

A tag with a check is there only when that check ended with `ok` (the `c` tag of [NIP-66 at BigBrotr](../index.html)). The last
three are no check: only who keeps the events and looks all the time can say them.

| Tag | Value | Check | Example |
|---|---|---|---|
| `W` | one entry of the `attributes` of the NIP-11 document per tag | `nip11` | `["W","Search"]` |
| `ssl-expires` | the end of the certificate, in Unix seconds | `ssl` | `["ssl-expires","1801180799"]` |
| `ssl-issuer` | the organisation that issued it, at most 128 characters | `ssl` | `["ssl-issuer","Let's Encrypt"]` |
| `ssl-protocol` | the version of TLS | `ssl` | `["ssl-protocol","TLSv1.3"]` |
| `ssl-fingerprint` | the SHA-256 of the certificate (DER), in lower-case hex | `ssl` | `["ssl-fingerprint","970c…7771"]` |
| `dns-a` | an IPv4 address of the host, at most 4 tags | `dns` | `["dns-a","203.0.113.45"]` |
| `dns-aaaa` | an IPv6 address of the host, at most 4 tags | `dns` | `["dns-aaaa","2001:db8::45"]` |
| `dns-cname` | the name that the host leads to, at most 128 characters | `dns` | `["dns-cname","relay.example.net"]` |
| `net-prefix` | the announced prefix of that address, as CIDR | `net` | `["net-prefix","203.0.113.0/24"]` |
| `net-asn-org` | the organisation of its network (AS) | `net` | `["net-asn-org","Hetzner Online GmbH"]` |
| `L`, `l` with `IANA-asn` | the number of that network, with no `AS` before it | `net` | `["L","IANA-asn"]`, `["l","24940","IANA-asn"]` |
| `L`, `l` with `ISO-3166-1` | the country of the address, two letters; none for an address of a CDN | `geo` | `["L","ISO-3166-1"]`, `["l","DE","ISO-3166-1"]` |
| `net-cdn` | the content delivery network of the address: then the network and the prefix are those of its edge, not of the relay | `net` | `["net-cdn","cloudflare"]` |
| `http-server` | the `Server` header of the answer with the document, at most 128 characters | `http` | `["http-server","nginx/1.26.2"]` |
| `events-found` | the different events that this installation found at the relay; `all` or `some`, the kinds that it asks for; and the oldest `created_at` that it asks for, `0` for all | | `["events-found","1204331","all","0"]` |
| `known-since` | since when this installation knows the relay, in Unix seconds | | `["known-since","1767225600"]` |
| `online-30-days` | of the time that somebody looked, how much the relay was online; and how much of the last 30 days that was | | `["online-30-days","0.998","0.970"]` |

A number of `events-found` is a fact of two: of the relay, and of what the installation asked for. A small one found 12 where a
large one found 12 million, and both are right. So compare the numbers of one author, and not those of two.

The two labels take their names from the registries that own the values: `IANA-asn` and `ISO-3166-1`.

## Rules for a reader

1. The tags of NIP-66 and the `c` tags are enough to know whether a relay answers, how fast, what it asks for and where it is.
   Nobody needs the tags of this page for that.
2. Read a tag of this page only when the kind 10166 of the author names `bigbrotr-1`. Another monitor can use the same name for
   something else: do not guess.
3. You may open the address in the `extension` tag, and show it to a person.
4. A tag that is not there says nothing. Only a `c` tag says how a check ended.

From BigBrotr 1.0 on, this format never changes: a change gets the next name, `bigbrotr-2`, and a page of its own.
