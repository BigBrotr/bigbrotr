<a id="web"></a>
# Web interface

The pages that the `serve` role gives on the port of the HTTP API. A page answers the same question as its data behind `/v1` and its command in a terminal, from one answer ([api.md](api.md)). What a page looks like stands in the code of `crates/pages`, which writes a page as HTML and as text.

<a id="technology"></a><a id="no-script"></a>
## Technology

| Topic | Rule |
|---|---|
| Where | In the binary, in the role `serve`: the same port, version and access as the API |
| From a question to a page | `query` fills an answer, `pages` makes a page of it, `serve` gives it at its address. `pages` has no SQL and no clock; `serve` has no SQL and no words of its own |
| HTML | One printer, one function for each part of a page. It escapes each text; no text of a stranger is markup |
| Script | None. Whatever a page does is a link, a form or the style |
| Files | One style, its fonts and the mark, in the binary. Their address holds a hash of them, and a browser keeps them for a year. Nothing comes from another host |
| The same on a phone | One HTML. The style sets the narrow form |

<a id="data-source"></a>A page reads what its data behind `/v1` read, through the same function of `query`.

<a id="access"></a>
## Access

- No page changes the installation. The one thing that a form keeps is the session of `/login`, which `/logout` ends. Changes go through the command line ([cli.md](cli.md)).
- In `private` mode (the default) every page needs a token. Only `/login`, `/robots.txt` and the files of a page answer without one. In `public` mode everybody reads the public pages ([api.md#access](api.md#access)).
- `bigbrotr open` prints a link `http://127.0.0.1:7070/login?token=…`. It opens a session and lands on `/`, with the token gone from the address. The form of `/login` takes a token too.
- An address that nothing answers, and a question with a mistake, have a page that says so in one sentence.

<a id="pages"></a>
## The places

Each place has one word. From it come its address, the address of its data behind `/v1` and its command: `/event/ID`, `/v1/event/ID`, `bigbrotr event ID`. The list of them, with what each link is made of, is `Place` of `crates/pages/src/to.rs`.

| Place | Address |
|---|---|
| <a id="home"></a><a id="first-day"></a>Overview | `/` |
| <a id="events"></a><a id="newest"></a>Events | `/events` |
| <a id="event"></a>An event; all its relays | `/event/ID`, `/event/ID/relays` |
| Pubkeys; one pubkey | `/pubkeys`, `/pubkey/KEY` |
| <a id="relay"></a>Relays; one relay | `/relays`, `/relay/wss/HOST` |
| Comparison, groups and changes of relays | `/compare`, `/groups-of-relays`, `/changes` |
| Kinds; one kind | `/kinds`, `/kind/N` |
| Tags; one name; one value | `/tags`, `/tag/NAME`, `/tag/NAME/VALUE` |
| <a id="stats"></a><a id="stats-index"></a>Statistics; one statistic | `/statistics`, `/statistic/NAME` |
| <a id="status"></a><a id="about"></a>This installation | `/installation` |
| Search | `/search` |
| Guide; data | `/guide`, `/data` |

A place that does not read the record yet opens and says so.

While ClickHouse does not answer, `/installation` stays: it says so, shows all that PostgreSQL knows, and leaves out what ClickHouse alone has.

<a id="states"></a>
## When something is not known

A number that is not known is never a zero and never left out. Its place says "no data". A list with nothing in it says that there is none.

<a id="share"></a>
## What a page gives to share

Each page has a title and one line about its thing, which another site shows beside a link (`og:title`, `og:description`).

<a id="crawlers"></a>
## Crawlers

| Mode | `/robots.txt` | Pages |
|---|---|---|
| `private` | `Disallow: /`, answered without a token | `X-Robots-Tag: noindex, nofollow` on every answer |
| `public` | closes `/event`, `/events`, `/pubkey`, `/pubkeys`, `/search`, `/v1/` and every address with a question (`/*?`); all else is open | the closed pages say `noindex` |

The pages of events and keys are closed because a crawler would use up what visitors can ask, a search engine keeps its copy after the author asked to delete the event, and the page of a key is no profile that its holder made. `/sitemap.xml`, in `public` mode alone, has the open places and one page for each collected relay without a secret path.

<a id="speed"></a>
## Speed and caching

| What | Rule |
|---|---|
| Time on the server | most pages under 0.2 s, none over 0.5 s |
| Rows of a list | 50; `limit` asks for up to 500 |
| A public page, asked without a token | `Cache-Control: public, max-age=60` and an `ETag` |
| A page for a token, and an error | `no-store` |
| The files of a page | `public, max-age=31536000, immutable` |

<a id="accessibility"></a>
## Accessibility

The target is WCAG 2.2 AA. Every state has a sign and a word, not only a colour. Every drawing has its numbers as text. The pages are whole without a pointer.

<a id="page-checkers"></a>Two checkers judge the pages of a running installation, in `tests/acceptance/pages.sh` ([../EXIT.md#release](../EXIT.md#release)): the Nu HTML Checker must report no error, and `axe-core` no violation of the rules A and AA.
