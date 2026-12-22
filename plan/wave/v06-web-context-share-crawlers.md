Title: A public page names its installation, carries its share text and its cache headers, and tells crawlers what to index
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #805, #791, #801

**Goal.** A reader who arrives on any page from a link learns whose page it is; a program that previews or crawls the page gets a text with no content of a stranger and the rule of what to index.

**Context.** `docs/spec/web.md#context` (the context line: for an anonymous reader in `public` mode the name of `[identity] name`, "a BigBrotr installation", "data as of", the link About; for a token holder the version, the hash, the verdict; the footer), `docs/spec/web.md#share` (title, description and the `og:` tags per page; none in `private` mode; no content of a stranger; absolute `og:url` and `og:image` from the origin of the request under the trusted-proxy rule), `docs/spec/web.md#crawlers` (`/robots.txt` and `X-Robots-Tag` per mode, `noindex` on event, event list, author, search and resolver pages, `/sitemap.xml`), `docs/spec/web.md#pages` (the canonical link), `docs/spec/web.md#speed` (the cache headers per response), `docs/spec/security.md#output`. The skeleton: #805; the access modes and the proxy rule: #791; `/v1/meta`: #801. Look: `design/study/product/home-public.html`, `index.html`; the card `design/brand/png/social-card.png`.

**Design.** The base template of #805 gains the context line, the head tags and the canonical link from one `web::head` module that each page fills with its title and description; `/robots.txt` and `/sitemap.xml` are two handlers; one middleware sets `X-Robots-Tag` and the cache headers by route class and session. Out of scope: an image per page.

**Acceptance**
- [ ] `web::context_line`: an anonymous request in `public` mode gets the name of `[identity] name` (with none: "A BigBrotr installation"), "data as of" and the link to `/about`, and no configuration hash; a request with a session gets the version, the hash and the verdict.
- [ ] `web::share_tags`: each public page of a fixture has its title, description and `og:` tags with an absolute `og:url`; on the fixture of `hostile_content_is_inert` no title, description or tag of the event and author pages holds a byte of the content, the name or the NIP-05 name; in `private` mode no page has an `og:` tag.
- [ ] `web::robots_and_noindex`: in `private` mode `/robots.txt` is `Disallow: /` and every response has `X-Robots-Tag: noindex, nofollow`; in `public` mode the event, event list, author, search and `/go` pages carry `noindex`, the relay and statistics pages do not, and `/sitemap.xml` lists the allowed routes and one relay page per collected relay.
- [ ] `web::cache_headers`: an anonymous public page has an `etag` and `cache-control: public, max-age=60`; the same page with a session, `/status` and `/config` have `no-store`; the stylesheet has `immutable`.
