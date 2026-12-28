# NIP-85: user assertions

BigBrotr computes a personalized PageRank from the seed keys that the user declares, and measured counts for each key ([statistics.md#rank](statistics.md#rank), [statistics.md#author-counts](statistics.md#author-counts)). This file fixes how an installation publishes them as NIP-85 user assertions. The publication is off by default. When it is on, the daily run signs the assertions of the floor set whose content changed and keeps them as own events, with their exact bytes ([nip66.md#own-events](nip66.md#own-events)). They leave by the two ways of every own event: pushed to the relays that the operator lists, and served by the installation's relay interface to a `REQ` by the service key (P12, [product.md](product.md#outbound)).

The assertions say two kinds of things, and the service key's kind 0 says which is which: measured counts of this record (`followers`, `first_created_at`, `post_cnt`, `reply_cnt`, `reactions_cnt`, `reports_cnt_recd`, `reports_cnt_sent`), and one opinion, `rank`, the point of view of the seeds. The words "global", "trust", "reputation" and "spam score" are not used for any of them.

<a id="today"></a>
## Today's NIP-85

From NIP-85 as read on 2026-12-10 (`nostr-protocol/nips`, file `85.md`, last change in commit `999f9bf`, 2026-06-13; status `draft` `optional`):

- Trusted assertions are addressable events whose `d` tag names the subject: kind 30382 for a user (`d` = the pubkey), 30383 for an event, 30384 for an addressable event, 30385 for a NIP-73 identifier.
- Kind 30382 declares the result tags `rank` (an integer normalised to 0 to 100), `followers`, `first_created_at`, `post_cnt`, `reply_cnt`, `reactions_cnt`, `zap_amt_recd`, `zap_amt_sent`, `zap_cnt_recd`, `zap_cnt_sent`, `zap_avg_amt_day_recd`, `zap_avg_amt_day_sent`, `reports_cnt_recd`, `reports_cnt_sent`, `t`, `active_hours_start`, `active_hours_end`.
- "Service providers MUST use different service keys for distinct algorithms, including a key per user when the algorithm is personalized to that user's point of view or settings."
- Kind 10040 is the user's list of preferred providers: per `kind:tag`, the service key and a relay hint. The user publishes it, not the provider.
- Providers SHOULD update an assertion as fast as new information arrives, but only when its content changes. Providers MAY limit access, for example with paid relays.
- `p`, `e` and `a` tags equal to the `d` tag MAY carry a relay hint to the subject's home relay.
- Providers SHOULD sign a kind 0 for each service key that says who controls the key and what the current version of the algorithm is.
- The text does not say: what a missing assertion means, which subjects to cover, how to ask for one subject, how `rank` is scaled beyond "0 to 100", what each count includes (which kinds are a post; reactions received or sent), or anything about expiration.

Release: none (reference).

<a id="enable"></a>
## Turning publication on

```toml
[rank]
seeds = ["npub1…"]                 # required: no seeds, no rank

[rank.publish]
enabled = true                     # sign and keep the NIP-85 assertions of each run
relays = []                        # push them to these relays; empty: served only, by the relay interface
```

- **The secret.** `nip85_key` (`BIGBROTR_NIP85_KEY_FILE`, a file in `secrets/` under the rules of the other secrets, [security.md#secrets](security.md#secrets)) is 32 random bytes. It never signs: every service key is derived from it ([The service key](#service-key)). `bigbrotr key new nip85` makes it; nothing makes it by default. `enabled = true` without the file is an error (exit 2) that prints that command. Only maintain reads it.
- **The setting.** Nothing is signed without `enabled = true`, so the file alone never starts the publication. `enabled = true` without `[rank] seeds` is an error (exit 2). `relays` may be empty only when `"relay"` is in `[serve] surfaces`: else no event would reach a reader, and that is an error (exit 2).
- **Relays not your own.** `config check` warns for each listed relay that is not the operator's own (its NIP-11 `pubkey`, as the census last read it, is neither the identity key nor the key of `[identity] contact`), with the size of the floor set of the last run: the first push sends all of it.
- **The key of the view.** The service key follows from the secret, the algorithm version and the hash of the seed list. A change of seeds gives a new service key with no new secret. `config check` says so, because every reader that named the old key in its kind 10040 must change it.
- `config check` states where the events go:

```
$ bigbrotr config check
ranking
  effect    maintain signs NIP-85 assertions of the floor set after each run:
            yes
  secret    nip85_key (BIGBROTR_NIP85_KEY_FILE) · mode 0600
  seeds     1 key · sha256 1093…6d96 · algorithm 1
  service   npub1yp8md5mpm0nx3vsq6ca9pql567u8l9fzr5x8skjmvwtdv6wtqmwq8zh6vq
            (new: the seeds differ from run 412)
  served    the relay interface answers REQ by the service key (access private:
            a token, or NIP-42 with a key of the tokens file and [serve] url)
  pushed    none ([rank.publish] relays is empty)
  floor     81,855 keys above the uniform score in run 412
```

Without `"relay"` in `[serve] surfaces`, `served` says `no`. `service` is new when the last run with publication on had another service key, or when no run had one; `floor` is the one of the last run that converged, or `not known`. Without the engines a note says that the runs are not read.

With a relay that is not the operator's own:

```
  pushed    1 relay: wss://relay.example.org
            first push 81,855 events, about 49 MB (estimate)
            then the daily change set
warning: bigbrotr.toml:31:10: [rank.publish] relays[0] =
  "wss://relay.example.org" is not your own relay (its NIP-11 pubkey is not the
  identity key or [identity] contact): the floor set of run 412 is 81,855
  events; ask its operator first
```

Release: v0.10.

<a id="service-key"></a>
## The service key

One service key stands for one view: one algorithm version and one seed list. It is derived, never stored:

```
salt      = "bigbrotr/nip85/1"                    (16 bytes, ASCII)
ikm       = the 32 bytes of nip85_key
info      = view (1 byte) || version (2 bytes, big-endian) || value (32 bytes) || counter (1 byte)
            view    = 0x01: a view by a seed list; value = seeds_hash
            version = the algorithm version of the run (rank_runs.algorithm; 1 now)
            counter = 0x00, then 0x01, … until the result is a valid secret key
secret    = HKDF-SHA256(salt, ikm, info, 32 bytes)   (RFC 5869: extract with the salt, then one expand block)
service   = the BIP-340 x-only public key of secret
seeds_hash = SHA-256 of the seed keys, each 32 bytes, sorted in byte order, duplicates removed (rank_runs.seeds_hash)
```

A result is a valid secret key when it is not zero and below the order of secp256k1; the next counter byte is tried otherwise (the chance of a second try is about 3.7 × 10⁻³⁹ per derivation). HKDF is written on `sha2` with HMAC-SHA256 in the code of `core::sign`: no new dependency. The view byte keeps a later view type (a per-user view, [statistics.md#later](statistics.md#later)) from ever giving the key of a seed list.

Test vectors (`nip85::derivation_vectors`, computed with a Rust implementation of the rule above, checked against RFC 5869 test case 1):

| `nip85_key` | Seeds (hex) | `seeds_hash` | Version | Service key |
|---|---|---|---|---|
| `00…01` (31 zero bytes, then `01`) | `3bf0c63f…aefa459d` | `1093b285866046e42dc0893228ccffb4ab8f5162148ca3c20f34eff99bdb6d96` | 1 | `204fb6d361dbe668b200d63a5083f4d7b87f95221d0c785a5b6396d669cb06dc` |
| the same | the same | the same | 2 | `82f3ddbcd07eaa378a0285c3cd8ae901ca8c22c056d8cdd4ab6ef74a5d09d642` |
| the same | `3bf0c63f…aefa459d`, `82341f88…fbfbe6a2` | `d15fb12ca128dadeef556b7b9781762af9e45f167b577cbe56e6bd03dea9e536` | 1 | `e9b568f65de3a3e34f688b6d5b349afd51b55dd69f29ef59fe7bc9f232a4ee6e` |
| `7f4c11e9a0b5d2c3e4f5061728394a5b6c7d8e9fa0b1c2d3e4f5061728394a5b` | `3bf0c63f…aefa459d`, `82341f88…fbfbe6a2` | `d15fb12c…dea9e536` | 1 | `f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004` |

The full seeds are `3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d` and `82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2`. The `info` of the first row is `0100011093b285866046e42dc0893228ccffb4ab8f5162148ca3c20f34eff99bdb6d9600`; every row takes counter `0x00`. The vector file `crates/core/tests/data/nip85-derivation.json` holds the four rows with the secrets.

What changes the service key: a new `nip85_key`, other seeds, a new algorithm version. Nothing else: a new run with the same seeds keeps the key, so a reader's kind 10040 stays valid across runs. `rank_runs.service_key` keeps the key of each run while publication is on ([statistics.md#rank](statistics.md#rank)).

Release: v0.10.

<a id="signing"></a>
## The assertions of a run

After each converged run with `[rank.publish] enabled = true`, maintain makes the own events of the view (service key S, [The service key](#service-key)), in one PostgreSQL transaction, 1,000 keys at a time:

1. For each key of the floor set of the run ([The floor](#floor)), it builds the tags of [What an assertion holds](#events) from the `rank` row of the key. When an own event of S at the address `30382:<S>:<key>` holds exactly these tags, nothing happens. Else it signs a new kind 30382: `pubkey` S, `created_at` = the date of the signing (below), the tags, `content` `""`, a BIP-340 signature by `core::sign`. The new event replaces the stored one.
2. For each key whose assertion is stored but that is not in the floor set of the run, it signs a kind 5 (NIP-09) by S with the tags `["a","30382:<S>:<key>"]` and `["k","30382"]`. The deletion takes the place of the assertion among the own events; a later assertion of the same key takes it back, with a later `created_at` than the deletion, so relays that applied the deletion accept it.
3. It signs the kind 0 of S ([The service key's kind 0](#kind-0)): each run, because it names the cut.
4. It writes the number of the run as signed, in the job row `nip85`. So a stop or a kill between the run and its events, or among them, leaves no half of them: the next check of maintain signs the run whole.

Nothing is signed when it is read. An own event keeps its bytes until a newer event of its address replaces it, so the event served and the event pushed are one event, with one id.

**When.** The signing is a job of maintain of its own, right after the ranking ([code.md#maintain-jobs](code.md#maintain-jobs)). It is due while the newest converged run that has its keys has the service key of the view and is newer than the last signed one: while the keys of the newest run are gone ([statistics.md#rank](statistics.md#rank)), the run before it is in force and is not signed again. A run that did not converge signs nothing: the assertions of the run before stay. It signs nothing while the clock of the host is off by more than the bound of [nip66.md#enable](nip66.md#enable), as the census last measured it, and nothing with a date after the clock: the run waits. With the publication off nothing is signed and the key file is not opened; what was signed before stays in the table and goes to nobody, and the kind 0 on the relays says of which cut it is. Turned on again, the ranking runs once more under the service key, and only the differences are signed.

**The date** of a signing by S is T of its run (the first second of the day after `rank_runs.as_of`, [statistics.md#rank](statistics.md#rank)), or one second after the last date that S signed, when that is later: so each event is later than any that a relay can hold of S. The job row `nip85` keeps the last date of each service key.

**The end of a view.** A new view (other seeds, a new algorithm version, a new `nip85_key`) has another service key: its first run signs the whole floor set and removes the own events of the earlier view from the table. In the same transaction maintain signs the end of the old view with the old service key, which it derives from the algorithm and the seeds of `rank_runs`: one kind 62 (NIP-62, a request to vanish) with the `relay` tag `ALL_RELAYS`, at the date of a signing by the old key, and one second later a last kind 0, whose `name` ends with "(ended)" and whose `about` starts with "This view ended at <cut>. This installation now publishes as <npub of the new service key>." Both are own events of the old key (in the table the address of the kind 62 is `62:`). Both are pushed to every listed relay, by the delivery rules, and served. Each of the two rows goes when every listed relay took it, or after 7 days (start value); with no listed relay there is no kind 62 and the last kind 0 stays 7 days.

- Why it is said: a reader that names the old key in its kind 10040 otherwise gets old ranks for ever with no sign of the end. The kind 62 asks a relay to drop the whole old set, where one kind 5 per assertion would be 81,855 events; the last kind 0 is dated after it, so it stays.
- Why the kind 62 is for every relay and names none: the view is over on all of them, also on a relay that took the events from another one. And the event is public: a listed URL can hold a secret path, which no event of the installation says ([nip66.md#own-events](nip66.md#own-events)).
- A view that returns at the `as_of` at which it ended has its events at T + 2, after its own end, by the rule of the date: a relay with NIP-62 refuses every event of the key up to the date of the kind 62. A relay that does not know NIP-62 keeps the old events, and the last kind 0 still says that the view ended.
- After a new `nip85_key` nobody can sign for the old key: its rows go, and no relay hears of the end. So to leave a view, change the seeds first and the secret after its end went out.

**After a restore** the relays can hold events of S that the backup does not know, because the first host signed on after it. `restore` keeps the NIP-85 events of the backup and writes its time into the job row `nip85`. When the publication is on again, the next signing dates its events after that time and counts every stored event from before it as changed: it signs the whole floor set again, and the deletion of each stored key that is not in it. Until that signing the relay interface serves the events of the backup, also where the record has a later version of one that came back from a relay ([served](#serve)). One case stays: a key that came into the floor set after the backup and has left it since keeps its assertion on the relays until the view ends.

**Cost** (Rust, `secp256k1` 0.31 and `sha2`, one thread of the development VM, measured): building, hashing and signing one assertion with all nine tags takes 17.3 µs, and the event is 604 B; verification by a reader 22.8 µs. The first run of a view signs the whole floor set: on the test corpus with 10 seeds 81,855 events, about 1.4 s of one core and about 49 MB in PostgreSQL (estimate: the measured floor × 17.3 µs and × 604 B). The daily change set is not measured; the staging instance reports it in the v0.10 exit ([../EXIT.md#v0.10](../EXIT.md#v0.10)).

Release: v0.10.

<a id="serve"></a>
## Served and pushed

Both ways are those of every own event ([nip66.md#own-events](nip66.md#own-events)). maintain signs, and the deliverer of the census sends: it reads the events of the publication from the table and never holds the service key.

**Served** (the relay interface of v0.9, [api.md#archive-relay](api.md#archive-relay)), only while the publication is on and `"relay"` is in `[serve] surfaces`. A filter whose `authors` names S reads the own events of S, under the access rules and limits of the archive relay. What is served is what the table holds and nothing else, also when the record has copies of these events that came back from a relay, or other versions of them: the service key signs only here, and the table has the one version of each address that stands. So the kind 62 and the last kind 0 of a view that ended are served too ([The end of a view](#signing)).

| Filter | Answer |
|---|---|
| `{"kinds":[30382],"authors":[S],"#d":[k1,…]}` | the stored assertion of each `kᵢ` that has one, at most 500 values (the relay's `max_limit`) |
| `{"kinds":[30382],"authors":[S]}` (no `#d`) | the whole stored floor set in one answer, newest `created_at` first, then the lower id; with a `limit` the first `limit` events, at most 500 |
| the same with `since` | the assertions that were signed since then: what changed |
| `{"kinds":[5],"authors":[S]}` | the stored deletions, all of them with no `limit` |
| `{"kinds":[0],"authors":[S]}` | the kind 0 of S |

Why the floor set is one answer: many assertions share one `created_at` (the first run of a view gives it to all of them), so a client cannot page them with `until`, and a cap of 500 would hide the rest. So only a filter with no `limit`, whose `authors` are service keys alone and whose `kinds` hold 30382 or 5 (or that has none), has no cap; with `#d`, with `ids` or with another author beside S the limits of the relay hold. The set is bounded by the run (81,855 events on the test corpus, measured), and serve reads it page after page: 500 events or 1 MiB, the next page when the client has taken the last one.

**The places.** An answer with the whole set holds one of 2 places per instance (start value). One client address has one of them at most. Who finds none waits in one line, up to 10 s (start value), then gets `CLOSED` with `"rate-limited: floor set busy"` and the wait. A place that comes free goes to the first in line, but the address that has just had it goes behind the others. A client that has not taken a page of the set in 30 s, or the whole set in 300 s (start values), gives its place back: the subscription ends with `CLOSED` `"error: slow consumer"`, and the connection stays. 300 s for 49 MB is 1.3 Mbit/s; a slower reader takes the set with NIP-77 and `ids`, 500 at a time. The other rows of the table need no place, and no more does a `COUNT` or a `NEG-OPEN` of the whole set: PostgreSQL counts the rows, and a session holds 40 B for each, in the memory of the sessions. An open subscription holds the date of the newest event that it got and no ids: a copy of an event of the set that arrives later has that date or an earlier one and is not sent again.

A key with no stored assertion (below the floor, or not in the graph) gets no event: no `EVENT`, then `EOSE`; the kind 0 says what absence means. The NIP-11 document lists NIP-85 in `supported_nips` while own events of a service key are stored.

**Pushed** to `[rank.publish] relays`, only when the list is not empty: each new own event of S goes to each listed relay by the delivery rules of own events (exact bytes, retries, pacing, the dial guard, and the bound of a relay that refuses them all). A census that starts brings the waiting sends to the list of the file: a relay that is new in it gets every stored assertion, and one that is gone from it gets nothing more. A first push of the test corpus floor set is 81,855 events, about 49 MB, about 2.3 h per relay at the pacing of 10 events per second (estimates).

`COUNT` and `NEG-OPEN` with a filter whose `authors` names S answer over the same own events ([api.md#archive-relay](api.md#archive-relay)), so a reader syncs the daily change of a view with NIP-77 and does not read the floor set again.

No `expiration` tag on either way: a key that leaves the floor set gets its deletion, and a served answer always holds the stored set.

Release: v0.10.

<a id="events"></a>
## What an assertion holds

A kind 30382 of this installation holds these tags, in this order; values are decimal strings with no sign and no leading zero. Each count is exact, named for what it counts, and never a verdict. A tag whose value is not known is left out: `first_created_at` of a key with no stored event, and each count that this installation cannot make, by the rule of [statistics.md#not-known](statistics.md#not-known): the periods, the refetches and the tables are those of the start of the run, and the levels of today those of the file at its signing; the kind 0 names these counts and why. A count of 0 is written: it says that none is stored.

| Tag | Value | From | Caveat (also in the kind 0) |
|---|---|---|---|
| `d` | the subject pubkey, 64 lowercase hex | — | — |
| `rank` | the scaled rank of the run, 0 to 100 ([statistics.md#rank](statistics.md#rank)): 0 at or below the uniform score 1/n, 100 at the largest score of the run, linear in the logarithm between | `rank.rank` of the run | an opinion: personalized PageRank from the seeds of the kind 0, over the kind 3 lists stored at the cut |
| `followers` | the number of distinct authors whose kind 3 at the cut lists the subject: in-edges of the run's graph | `rank.followers` (`list_span` at the cut) | only lists this installation stored; lists of bots and follow-all lists count; self-follows do not |
| `first_created_at` | the smallest `created_at` of the subject's stored events, the restricted kinds and those that one-time keys sign ([statistics.md#author-kind](statistics.md#author-kind)) left out | `rank.first_ca` (`author_counts`, `ins ≤ as_of`) | self-declared by the author and can be set back; only stored events |
| `post_cnt` | stored kind 1 events of the subject that are no reply: no `e` tag, or only `e` tags with the marker `mention` | `rank.posts` | only stored events; with an event of kind 1 stored at `meta` neither has a tag |
| `reply_cnt` | stored kind 1 events of the subject with an `e` tag whose NIP-10 marker is not `mention` (marked and positional replies) | `rank.replies` | as `post_cnt` |
| `reactions_cnt` | reactions received: stored kind 7 events of other authors whose last `p` tag is the subject (NIP-25) | `rank.reactions_recd` | received, not sent: the NIP does not say which, and the kind 0 says this one; reactions of bots count |
| `reports_cnt_recd` | stored kind 1984 events of other authors with a `p` tag that names the subject (NIP-56) | `rank.reports_recd` | a report is a claim of its author, not a finding |
| `reports_cnt_sent` | stored kind 1984 events of the subject | `rank.reports_sent` | as above |

No other tag. No zap tag: receipt amounts are unverified ([statistics.md#zap-month](statistics.md#zap-month)). No `p` relay hint: the reader's kind 10040 names the relay.

Example, signed with the fourth derivation vector as the service key (counts invented for the example):

```json
{"id":"6bb08f90ad84cc65e4145737e549a830a2cd92aeb4ee08e928f3412ac132b915","pubkey":"f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004","created_at":1796860800,"kind":30382,"tags":[["d","3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d"],["rank","23"],["followers","86415"],["first_created_at","1600012345"],["post_cnt","2345"],["reply_cnt","345"],["reactions_cnt","12345"],["reports_cnt_recd","4"],["reports_cnt_sent","0"]],"content":"","sig":"2e3dedbbe08a435de68f7f1f24b5deddb544043d57b346fd6a6947143d3e86be948c40c1f6cd2499b2a41af27c8059e1268d0672e384dd798ecf368393412abb"}
```

The test `nip85::event_vector` builds the tags of this example, checks the id, and checks that the signature verifies.

Release: v0.10.

<a id="floor"></a>
## The floor

The floor set of a run is every key whose score is above the uniform score 1/n, where n is the number of nodes of the run (start value). Measured on the test corpus with 10 seeds: 81,855 of 6,728,225 nodes (`rank_runs.floor`). Only these keys have an assertion; the kind 0 states the floor and its meaning: "absent means below this floor from these seeds, or not in the stored graph". A top-N set is not published: a client that treats absent keys as strangers would mark the rest of the network as unknown. The rank of any key of the graph, above the floor or not, is on the author document and page ([api.md#res-author](api.md#res-author)).

Release: v0.10.

<a id="kind-0"></a>
## The service key's kind 0

Signed after each run with the assertions. Its `content` is this JSON object, with the values of the run (an example for run 412, the run of the 10 test seeds of [statistics.md#rank-seeds](statistics.md#rank-seeds) on the test corpus graph):

```json
{
  "name": "BigBrotr rank · seeds be68fc87",
  "about": "NIP-85 assertions published by one BigBrotr installation. Controlled by npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6 (the installation's identity key; [identity] name: Example Observatory). Algorithm 1: personalized PageRank, alpha 0.85, over the kind 3 follow lists that this installation stored, from 10 seed keys (seeds sha256 be68fc87747462f452c6b8c0d94caf27a6e33a82d066567260b570d929b7fa61: npub1qtvl2em0llpnnllffhat8zltugwwz97x79gfmxfz4qk52n6zpk3qq87dze, npub1xapjgsushef5wwn78vac6pxuaqlke9g5hqdfjlanky3uquh0nauqx0cnde, npub105j88a8ty4fx97tl30zukscejagr7tkn6zcn8vd4u3fzn73mqrlsyc7m0f, npub1nxy56ame2gfnfj6fjylzxwq7r94phvgwt037mmvwr60qsqlaseksswlnxl, npub14f26g7dddy6dpltc70da3pg4e5w2p4apzzqjuugnsr2ema6e3y6s2xv7lu, npub1cmmswlckn82se7f2jeftl6ll4szlc6zzh8hrjyyfm9vm3t2afr7svqlr6f, npub16a7m863zhkzpd5ezzkz08rlr900eateap5dwamynssysdv6hhhqsctuk9g, npub1m4ym5v0vuse8k6mx7pf2flw0ryaz779cafc2dh5a9lulrdw0yacsf8sglv, npub1mhcr4j594hsrnen594d7700n2t03n8gdx83zhxzculk6sh9nhwlq7uc226, npub1ml8k4eq3rsdm98vvm9kls7f6ahknfau8vj6s38dr9c8nahm6nchsz2nu2l). Cut: kind 3 versions with created_at before 2026-12-10T00:00:00Z and stored by insert day 2026-12-09. Graph: 6728225 nodes, 6420574 with a stored list, 527115 with no out-edge (their mass returns to the seeds), 50676898 edges. rank: 0 at or below 1/n, 100 at the largest score of the run, floor(100 × ln(n × score) / ln(n × largest score)) between. Floor: the 81855 keys above 1/n have an assertion; absent means below this floor from these seeds, or not in the stored graph. Tags: rank is an opinion from these seeds; followers = authors whose stored kind 3 at the cut lists the key; first_created_at = smallest created_at of stored events, kinds 4, 78, 1059, 30078 and those of one-time keys left out (self-declared); post_cnt = stored kind 1 with no e tag but those marked mention; reply_cnt = the other stored kind 1; reactions_cnt = stored kind 7 of others received (last p tag); reports_cnt_recd and reports_cnt_sent = stored kind 1984 of others naming the key, and those by it. A count that this installation cannot make has no tag. Counts are of this record only, at the cut. Not a measure of trust or reputation.",
  "picture": "https://bigbrotr.com/brand/mark.png",
  "website": "https://bigbrotr.com/nip85/1"
}
```

- `name` names the view by the first 8 hex characters of `seeds_hash`; `about` holds who controls the key (the identity key's npub, and `[identity] name` when set), the algorithm and its version, the seeds (a list of up to 20; a longer one is named by its number and its hash alone, here and in the tags), the cut (the sentence `Cut: kind 3 versions with created_at before <T> and stored by insert day <D>.`, `T` in ISO 8601 UTC to the second with `Z`, `D` as `YYYY-MM-DD`), the coverage of the graph, the scale, the floor and the definition of each tag (NIP-85 appendix 1).
- The event carries the facts of the run as tags too, so that a program reads them without the prose: `["algorithm","1"]`, `["seeds_hash",<hex>]`, one `["seed",<pubkey hex>]` per seed (none for a list of more than 20), `["as_of",<T in Unix seconds>]`, `["ins_day","YYYY-MM-DD"]`, `["nodes",<n>]`, `["edges",<n>]`, `["floor",<n>]` and `["controller",<identity pubkey hex>]`; and for each count that the assertions of the run do not have `["missing",<tag name>,<word>]`, with the word of [api.md#conventions](api.md#conventions), as `["missing","reactions_cnt","not_measured"]`. The `about` says the same in a sentence after the definitions: "Not counted here: reactions_cnt (events of kind 7 are stored without their tags), reports_cnt_recd and reports_cnt_sent (kind 1984 is not collected)." No `p` tag: some clients notify the keys of `p` tags. maintain has the identity key as `BIGBROTR_IDENTITY_NPUB` of `.env` and never its secret; without it the kind 0 has no `controller` tag and names no key.
- An assertion that did not change keeps its bytes and its `created_at`. The kind 0 is signed at each run, so its `created_at` and its `Cut:` sentence date every stored assertion; the page says so.
- `picture` is the project mark on the documentation site, a constant of the release (the kind 0 of NIP-85 appendix 1 has one). The page of `website` carries OpenGraph tags (title, description, image): appendix 1 has clients show them.
- `website` is the page of the documentation site for algorithm 1; the page is a constant of the release, and from v1.0 it never changes for version 1 (before v1.0 a change of the algorithm edits version 1, [README.md#no-trail](README.md#no-trail)).
- The kind 0 names the identity key and never signs with it. The separation rule of [security.md#secrets](security.md#secrets) holds: no service key equals the identity key, the probe key or the `key_file` key.

Release: v0.10.

<a id="readers"></a>
## For a user: this installation as a provider

The documentation page "Use this installation as your NIP-85 provider" holds this text:

> An installation with NIP-85 publication on gives kind 30382 assertions for the keys above its floor. To let your client use them, add the service key and a relay URL to your kind 10040, one tag per value you want. `bigbrotr key show` prints the service key. The relay URL is one of two:
>
> - **Served:** the address of the installation's own relay interface, for example `wss://observatory.example.org/relay`. Use it when your client can reach the installation.
> - **Pushed:** one of the relays of `[rank.publish] relays`, for example `wss://relay.example.org`. Use it when the installation is not reachable from the internet.
>
> Both hold the same events, with the same ids. In the example the installation serves its own events:
>
> ```json
> {"kind": 10040, "tags": [
>   ["30382:rank", "f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004", "wss://observatory.example.org/relay"],
>   ["30382:followers", "f909f24af2c3b7a286a57c3549e97a1b6076a35c8ad1af5913f21643836fa004", "wss://observatory.example.org/relay"]
> ], "content": ""}
> ```
>
> The rank is the point of view of the installation's seeds, named in the kind 0 of the service key; it is not your own point of view. A key with no assertion is below the floor that the kind 0 states. When the operator changes the seeds, the service key changes: update your kind 10040. A private installation serves only readers that it admits (NIP-42 with a pubkey of its tokens file). The installation keeps no record of who asked.

Release: v0.10.

<a id="tests"></a>
## Tests

`nip85::derivation_vectors` (the four rows of [The service key](#service-key) and RFC 5869 test case 1); `nip85::event_vector` (the example event: tags, id, a signature that verifies); `nip85::changed_only` (two runs of a fixture graph: the second signs only the keys whose tags changed or that entered the floor; the others keep their stored bytes); `nip85::leave_floor_deletes` (a key that leaves the floor gets a kind 5 with its `a` tag that replaces its assertion; when it comes back its `created_at` is later than the deletion); `nip85::served_equals_pushed` (on a replay relay, the pushed events equal the events served by `#d` and by author, byte for byte); `nip85::floor_set_complete` (the answer by author holds exactly the floor set, beyond 500 events; `COUNT` and NIP-77 have the same set); `nip85::floor_set_slots`, `nip85::a_slow_client_loses_its_place` and `one_place_for_an_address_and_others_go_first` (the places); `nip85::a_copy_of_the_set_is_not_sent_again`; `a_floor_set_is_in_no_memory` (every place taken on 82,000 assertions); `nip85::nip11_lists_85`; `nip85::no_event_below_floor` (a key below the floor, a key outside the graph, a malformed `#d` value and a key that left the floor set give `EOSE` with no event, also when the record holds a copy of its old assertion); `nip85::off_signs_nothing` (with `enabled = false` no own event of a service key is written); `nip85::key_separation` (`config check` refuses a `nip85_key` file equal to the identity, probe or `key_file` key); `nip85::seed_change_new_key` (other seeds give another service key and a `config check` line); `nip85::view_end_is_said` (after a change of seeds the own events of the old key are one kind 62 for every relay, which says no URL, and a last kind 0 dated one second later that names the new key; seeds changed and changed back at one `as_of`: a relay that keeps NIP-62 takes every assertion of the view that returned; they go when delivered or after 7 days); `nip85::after_a_restore_every_event_is_later`; `nip85::what_waits_signs_nothing` (a run of another key, a second process, a clock before the cut, a run whose rows are not whole); `nip85::a_signing_holds_its_turn` (no backup starts in the middle of a signing, and one that stops there gives the turn back); `nip85::kind0_run_tags` (the tags of the kind 0 equal the `rank_runs` row of the run); `maintain::nip85_after_converged_run_only` (a run that does not converge signs nothing; a wrong clock signs nothing; the file of the secret is not opened while the publication is off).

Release: v0.10.
