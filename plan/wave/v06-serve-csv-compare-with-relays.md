Title: Over HTTP a statistic comes as a CSV file that names its source and its cut, with compare= and with=relays
Type: Feature
Milestone: v0.6
Lane: serve
Depends on: #787, #788, v04-serve-with-relays-csv-compare

**Goal.** A file that a researcher saves from a public installation keeps where it came from in its name and says when it is not whole, and the three reads of the CLI are the same over HTTP.

**Context.** `docs/spec/api.md#res-stats` ("As a file, and against another period": the one CSV rule, the `link` header, the file name and the grammar of `<source>`), `#res-events` (`with=relays`, the key `with` of the body), `#res-relays` (`format=csv`). The writer and the core: #v04-serve-with-relays-csv-compare. The name of the installation: `config::source()` (#2394).

**Design.** `format=csv` on every statistics route that returns items and on the relay list: `text/csv; charset=utf-8`, the rows of the writer that the CLI uses, and `content-disposition: attachment; filename="bigbrotr-<source>-<question>-<filter>-as-of-<as_of>.csv"`. A page with a `next` has the header `link: <…>; rel="next"` with the same filter and the cursor. `<source>` is `[identity] name` in lower case with each run of characters outside `a-z0-9` written as one `-`, at most 32 characters, or the 8 characters after `npub1` when no name is set: no name can break the header. `compare=` and `with=relays` are parameters of their routes, and `"with": ["relays"]` a key of the body of `POST /v1/events/query`. A CSV answer has the cache rules of its JSON twin. Ordinary cases: a name with a quote, a slash and a line break; no name and no key (`bigbrotr-unnamed-…`); a question at a cut and one that keeps only its last state (the `as_of` of the answer in both). Out of scope: CSV of an event list.

**Acceptance**
- [ ] `http::csv_equals_cli`: for each v0.4 question and the relay list, the body of `format=csv` equals the output of `--format csv` for the same filter; a walk by the `link` header gives every row once, and the last page has no such header
- [ ] `http::csv_file_name_is_safe`: with `[identity] name` set to `Obs "1"/x` and a line break, the header is one line whose file name is `bigbrotr-obs-1-x-…-as-of-<as_of>.csv`; with no name it holds the 8 characters of the `npub`
- [ ] `http::with_and_compare`: `with=relays` on `GET /v1/events`, the key `with` in the body of the POST, and `compare=previous` on `/v1/stats/events` equal the documents of the CLI; `limit=101` with `with=relays` is `400 invalid-filter`
