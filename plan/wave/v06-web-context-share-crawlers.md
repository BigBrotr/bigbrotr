Title: A public page names its installation, has one URL, carries its share text and its cache headers, and tells crawlers what to index
Type: Feature
Labels: critical
Milestone: v0.6
Lane: web
Depends on: #805, #791, #801, #808, #809, #812, #814, #815

**Goal.** A reader who arrives from a link learns whose page it is; a program that previews or crawls the page gets no content of a stranger and the rule of what to index.

**Context.** `docs/spec/web.md#context` (the context line; the footer), `#pages` (one URL per thing: the `308` answers and the canonical link), `#share` (title, description and `og:` tags; none in `private` mode; no content of a stranger; a relay with `secret_path` written with `/…`), `#crawlers` (`/robots.txt` and `X-Robots-Tag` per mode, `noindex`, `/sitemap.xml`), `#speed` (the cache headers), `#accessibility`; `docs/spec/security.md#public-mode` (`/robots.txt` without a token). Look: `design/study/product/home-public.html`.

**Design.** The base template of #805 gains the context line, the head tags and the canonical link from one `web::head` module that each page fills; `/robots.txt` and `/sitemap.xml` are two handlers; one middleware sets `X-Robots-Tag` and the cache headers by route class and session. Its two routes enter `shapes.toml` (#816). Out of scope: an image per page; search (v0.9).

**Acceptance**
- [ ] `web::context_line`: an anonymous request in `public` mode gets the name of `[identity] name` (with none: "A BigBrotr installation"), "data as of" and the link to `/about`, and no configuration hash; with a session the version; with the scope `ops` (until scopes exist: every session) also the hash and the verdict.
- [ ] `web::one_url_per_thing`: `/events/note1…` and `/events/nevent1…` answer `308` to `/events/<hex>`, `/authors/<hex>` and `/authors/nprofile1…` to `/authors/<npub>`; each public page has its canonical link.
- [ ] `web::share_tags`: each public page has its title, description and `og:` tags with an absolute `og:url`; on the fixture of `hostile_content_is_inert` none of them holds a byte of the content, the name or the NIP-05 name; in `private` mode no page has an `og:` tag.
- [ ] `web::robots_and_noindex`: in `private` mode `/robots.txt` answers `Disallow: /` without a token and every response has `X-Robots-Tag: noindex, nofollow`; in `public` mode the event, event list, author and `/go` pages carry `noindex`, the relay and statistics pages do not, and `/sitemap.xml` lists the allowed routes and one relay page per collected relay, and not the relay with `secret_path` of the fixture.
- [ ] `web::cache_headers`: an anonymous public page has an `etag` and `cache-control: public, max-age=60`; the same page with a session, `/status` and `/config` have `no-store`; the stylesheet has `immutable`.
- [ ] `web::page_semantics`: every page has one `main`, a skip link as its first stop and `aria-current` on its place; content of a stranger has `lang=""` and `dir="auto"`.
