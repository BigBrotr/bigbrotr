# NIP-85: the assertions of the ranking

BigBrotr computes a personalized PageRank from the seed keys the user declares ([statistics.md#rank](statistics.md#rank)) and stores every run first. Publication is a second, optional step: when the user turns it on, the census publishes NIP-85 user assertions for the top keys of the latest converged run, signed by a service key of their own. Nothing is published without the key and the explicit setting (P12, [product.md](product.md)).

<a id="today"></a>
## Today's NIP-85

From NIP-85 as read on 2026-12-10 (`nostr-protocol/nips`, file `85.md`, last change in commit `999f9bf`, 2026-06-13; status `draft` `optional`):

- Trusted assertions are addressable events whose `d` tag names the subject: kind 30382 for a user (`d` = the pubkey), 30383 for an event, 30384 for an addressable event, 30385 for a NIP-73 identifier.
- Kind 30382 declares the result tags `rank` (an integer normalised to 0 to 100), `followers`, `first_created_at`, `post_cnt`, `reply_cnt`, `reactions_cnt`, `zap_amt_recd`, `zap_amt_sent`, `zap_cnt_recd`, `zap_cnt_sent`, `zap_avg_amt_day_recd`, `zap_avg_amt_day_sent`, `reports_cnt_recd`, `reports_cnt_sent`, `t`, `active_hours_start`, `active_hours_end`.
- "Service providers MUST use different service keys for distinct algorithms, including a key per user when the algorithm is personalized to that user's point of view or settings."
- Kind 10040 is the user's list of preferred providers: per `kind:tag`, the service key and a relay hint. The user publishes it, not the provider.
- Providers SHOULD update an assertion as fast as new information arrives, but only when its content changes.
- `p`, `e` and `a` tags equal to the `d` tag MAY carry a relay hint to the subject's home relay.
- Providers SHOULD sign a kind 0 for each service key that says who controls the key and what the current version of the algorithm is.
- The text says nothing about expiration.

Release: none (reference).

Decides: —

<a id="enable"></a>
## Turning publication on

```toml
[rank]
seeds = ["npub1…", "npub1…"]     # required: no seeds, no ranking

[census.nip85]
enabled = true
top = 1000                       # the K keys of the newest converged run with the highest score
```

- **The key.** Assertions are signed by `nip85_key` (`BIGBROTR_NIP85_KEY_FILE`, a file in `secrets/` under the rules of the other secrets, [security.md#secrets](security.md#secrets)), never by `identity_key` or the probe key. `bigbrotr key new nip85` makes it; nothing makes it by default. `enabled = true` without the key file is an error (exit 2) that prints that command. The separation rule holds: `nip85_key`, `identity_key`, `probe_key` and the key of `[census.publish] key_file` are four different keys, and `config check` refuses two equal ones.
- **One key is one algorithm.** NIP-85 asks for a key per algorithm and per point of view. Here the algorithm is "personalized PageRank over kind 3 follows with this seed list": when `[rank] seeds` differs from the seeds of the last published run, `config check` warns "the published view changes meaning: the seeds changed since run N; make a new service key with `bigbrotr key new nip85`". The warning does not block, so the user decides. `rank_runs.service_key` keeps the key that signed each run ([statistics.md#rank](statistics.md#rank)).
- **The setting.** Nothing is published without `enabled = true`, so a key file alone never starts publishing. Assertions go to `[census.publish] relays`; `enabled = true` with that list empty is an error (exit 2). The NIP-66 setting `[census.publish] enabled` is independent: either can be on alone.
- Events go only through the dial guard, never over a connection with an unverified certificate, and through the outbox of [nip66.md#outbox](nip66.md#outbox): exact signed bytes, the same retries, one deliverer.
- `config check` shows what will go out:

```
$ bigbrotr config check
  changed  [census.nip85] enabled = false → true
  effect   census publishes NIP-85 user assertions: yes
  key      nip85_key (BIGBROTR_NIP85_KEY_FILE) · npub1x8q4…7kd2
  seeds    3 keys · sha256 5c1e…90ab · same as published run 412
  relays   wss://relay.damus.io, wss://nos.lol (2)
  30382    top 1000 of the newest converged run, daily, only when a rank changes
  kind 0   the service key describes the algorithm and its seeds
```

Release: v0.10.

Decides: —

<a id="events"></a>
## What is published

| Event | Content | When |
|---|---|---|
| Kind 30382, one per key of the top K | `["d", <pubkey hex>]`, `["rank", <percentile>]` (the integer percentile of the run, 0 to 100), `["expiration", <created_at + 259200>]`; `content` empty | after each converged run: for a key whose `rank` value changed, or whose published assertion expires within 24 h |
| Kind 0 of `nip85_key` | `name`: "BigBrotr rank" and the `[identity] name` when set; `about`: "Personalized PageRank (alpha 0.85) over kind 3 follows, from the point of view of <n> seed keys (sha256 <hash>), computed by BigBrotr <version> on the record of one installation; not a measure of trust" | when publication starts, and when the seeds or the algorithm version change |

Rules:

- Only `rank` is published. The other tags of kind 30382 are counts of this record (`followers`), or numbers that BigBrotr does not verify (`zap_amt_recd` from receipts, [statistics.md#zap-month](statistics.md#zap-month)); none is published.
- No assertion without a converged run: a run that did not converge publishes nothing, and the last published events stay until they expire.
- A key that leaves the top K gets no new event; its last assertion expires after 3 days. Expiration is not in NIP-85; it is the rule of [nip66.md#expiration](nip66.md#expiration) (3 × the publishing interval of 1 day), so an assertion that is no longer computed, or whose provider stopped, disappears from relays that support NIP-40. No NIP-09 deletion is sent.
- A stated deviation: NIP-85 says to update only when the contents change; an unchanged rank is signed again once its assertion is within 24 h of its expiration, at most every 2 days per key. Without it a stopped installation would leave its last ranks on relays for ever, and a reader could not tell them from current ones.
- No `p` tag with a relay hint and no kind 10002 of the service key: the user's kind 10040 names the relay where the assertions are, and the NIP makes both optional.
- At most K + 1 events per day (estimate: K = 1,000 start value), against millions for every ranked key: P12 exists to keep the network's data undiluted.

Tests: `nip85::assertions_verify` (every published event verifies and has exactly the tags above), `nip85::only_changed_ranks` (a second run with the same ranks publishes nothing until the 24 h renewal), `nip85::no_run_no_publish`, `nip85::key_separation` (`config check` refuses `nip85_key` equal to the identity key), `nip85::seed_change_warns`.

Release: v0.10.

Decides: —
