# Subject 5, the proof: each column of the record and what comes from it

Part of `subject-5.md`. It shows that no table of the record was forgotten. Tables: `0001_record.sql` at b09c0d1881. What subjects 1 and 4 drop from it (write checks, the level `meta`) is left out here.
**Shown**: a question of `subject-5-questions.md` or a page of one thing. **SQL**: a person gets it with `bigbrotr sql`; the guide has an example where one is named. **No**: not worth it, with the reason.

## Events

| Column | What can be known | Verdict |
|---|---|---|
| kind | what is published | shown: `events` |
| pubkey | who writes, how many, new and lost keys | shown: `authors`, `newcomers`, `few`, `/rank` |
| created_at | days, months, hours; dates in the future or far back | shown: `events`, `hours`; wrong dates apart in `arrival` |
| id, sig | the event is what its key signed | shown: event page; wrong ones per relay in `refusals` |
| tags: `t` | topics | shown: `hashtags` |
| tags: `e`, `a`, `q` | what is answered, quoted | shown: `cited`, `posts` |
| tags: `p` | follows, mentions, mutes | shown: `/rank`, author page. Mentions of a key: event list with `#p` |
| tags: `client`, `proxy`, `imeta` | apps, bridges, hosts of pictures | shown: `apps`, `hosts` |
| tags: `r`, relay entries of kind 10002 | relays that authors name | shown: `named` |
| tags: `expiration` | how many events ask to end | shown in `gone` as a cause; the share of all: SQL |
| tags: `content-warning`, `-` (protected), `nonce` | warnings, protected events, proof of work | candidate "tags of a kind"; else SQL |
| tags: `bolt11`, `description` | amounts of zaps | shown: `zaps` |
| tags: reason of kind 1984 | why something is reported | shown: `reports` |
| content of kind 0 | names, NIP-05 domain, address for zaps | names: shown everywhere; domains: candidate |
| content of kind 7 | signs of reactions | candidate |
| content of notes: language or script | which languages are used | no: a script is not a language, and short notes are guessed wrongly. SQL example by script |
| content of notes: the same text many times | spam | no: it needs a table of all texts (10 billion hashes), and "spam" is a judgement. SQL for one month |
| content that looks like a secret key | leaks | SQL only: a public number invites a search |
| content of kinds 4, 1059 | nothing, it is encrypted | no. That such events exist for a person is told to nobody without a right |
| content_len | size | shown: `sizes` |
| level | what this site keeps of a kind | shown: `/kinds`, status |
| ins | when it came here | shown: `/about` ("stored on the last ten days"), status |

## Sightings

| Column | What can be known | Verdict |
|---|---|---|
| relay | on how many relays, which ones, what a relay has | shown: `copies`, `needed`, `overlap`, `sizes-of-relays`, relay page |
| first_seen | how an event travels, who has it first | shown: `arrival`, `first`, event page |
| method | announced alone, or given | shown: event page (four words), `checks` |
| method with sign-in | what a relay gives only after sign-in | shown: `open-inboxes`; the rest on the relay page |
| src | came from an import | shown: event page. No question: it says something about this site |
| ins | day of arrival | as for events |

## Sessions, retention, transitions, samples

| Column | What can be known | Verdict |
|---|---|---|
| t_from, t_to, status | what was read of a relay | shown: `/coverage`, base of each number |
| found | how much of a relay we did not have | SQL. As a question it says how old this site is |
| listed_not_served | does a relay give what it lists | shown: `checks` |
| bytes, messages, pages, started, ended | what we cost a relay, how fast it gives history | relay page, one line: "we took 3.1 GB in 30 days" |
| rejected | wrong signatures and ids, by reason | shown: `refusals` |
| status refused, limited, needs sign-in | who refuses us | shown: `refusals` |
| compared, missing_known | does a relay give the same twice | shown: `checks`, on the relay page |
| retention t_min | how far back a relay goes | shown: `keeps` |
| transitions gone, back | what disappears, what comes again | shown: `gone`, event page |
| samples claim, outcome | does a relay give what it lists | shown: `checks` |

## Census

| Column | What can be known | Verdict |
|---|---|---|
| relays url, network, host | how many relays, on which networks | shown: `relays` |
| discovered_at, discovered_source | where addresses come from | SQL. It says how we look, not how the network is |
| alias map | addresses that are one relay | shown: one sentence in `relays`, relay page |
| relay_state_log | came, went, up, down | shown: `changes`, `reach` |
| rounds trusted, why | when our own line failed | base of `relays` and `reach`; status |
| checks open, read, ms | speed | shown: `reach` |
| checks dns, tcp, tls, upgrade ms | where the time goes | relay page |
| checks family, ip, cdn | IPv6, behind a CDN | fact of `relays` |
| checks reason, http_status, retry_after | why a relay does not answer | relay page; ranked in `refusals` |
| checks server, via | web server in front | SQL |
| certs | who signs certificates, which end soon | relay page: "ends in 9 days". Issuers: fact of `relays` |
| docs facts: software, version, limits, NIPs, payment, sign-in, contact, retention | what relays say of themselves | facts of `relays`; the texts on the relay page as text of a stranger |
| docs conformance | what in the document is wrong | relay page |
| ip_info country, asn, as_org | where, at which company | facts of `relays`; `copies` by country and network |
| ip_info lat, lon | a map | no: a point says more than the data knows |
| events of other monitors (10166, 30166) | what others measure | SQL. "Two points of view" is an example of the guide |

## Tables beside the record

| Table | Verdict |
|---|---|
| `id_index`, `tags`, `by_time`, `by_author`, `by_arrival` | ways to rows, nothing to know |
| `config_log`, `imports`, `prune_*` | what this site did: `/about` names removals and their days; status has the rest |
| `headline_log` | "first shown as" beside a number that moved |
| `rank_edges` | SQL and export: who follows whom |

## What two tables together tell

| Together | Verdict |
|---|---|
| relay list and sightings: did the relays that an author names keep the events | author page and event page. Over all: left out |
| deletion and later checks | shown: `obeyed` |
| authors and relays: in how many places does a person write | author page; over all: SQL over `author_relay`, 390 M rows in the old corpus |
| relay facts and copies | `copies` by software, country, network |
| relay facts and `gone` | no: too few audits for each fact. Look again after half a year |
| apps and authors: keys for each app | the number of keys stands in each row of `apps` |
| zaps and rank | `zaps` by receiver shows who is known |
