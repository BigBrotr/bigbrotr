Title: holder_month counts the events seen only on one address, in one AS, in one country, under one stated operator and on one software
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data
Depends on: v04-data-holder-month, #2256, #728

**Goal.** The monthly run of `holder_month` gains five dims from the census, so the dependence of the events of a month on one address, one network operator, one country, one operator key and one software is a row each.

**Context.** `docs/spec/statistics.md#holder-month` (the dims of v0.5, the rule of a CDN address, the rule of a relay with no value, "groups as of the run"). The address of a relay: the latest answered census `open` row of `relay_latest`; `ip_info` gives the AS, the country and the CDN provider; the stated operator and software: `docs.facts` of the latest `nip11` document.

**Design.** The job builds the attributes of each ranked relay at the start of a run, in one read of `relay_latest`, `checks`, `ip_info` and `docs`, and passes them to the slice statement as arrays of numbers, as it does for host and network (a text value is given a number per run; the rows hold the text). `holder_month.sql` gains the five dims with the fixed-size states of the first two. A relay with no value of a dim is the group `relay:<id>` there; an address in the CDN ranges is `cdn:<provider>` in `no_other_address`, `no_other_asn` and `no_other_country`. Ordinary edges: two relays on one address with two host names, a relay whose document states no `pubkey`, a software name of 300 characters (cut at 64 characters), a month run before the first census round (every relay its own group). Out of scope: the view text "groups as of", the documents.

**Acceptance**
- [ ] `holder_month::census_dims_equal_direct`: a fixture of 6 relays (two on one address, two in one AS and two countries, two that state one operator key, one on a CDN address, one with no census row); each of the five dims equals a direct query on `sightings` and the census rows
- [ ] `holder_month::cdn_is_one_group`: an event on two relays behind one CDN provider is in the row `cdn:<provider>` of the three address dims, and in no country row
- [ ] `holder_month::no_value_is_own_group`: an event on two relays with no document is in no `no_other_operator` row; an event on one of them alone is in the row `relay:<id>`
- [ ] `holder_month::groups_of_the_run`: after a relay gets a new address and the month runs again, its events count in the group of the new address
