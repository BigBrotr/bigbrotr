"""The pages of the site that belong to no version: the landing page, how it works, the operators page, the page on
privacy, the pages that signed events name, the blog from its first post on, and the page for a wrong address; and what a
program reads of the whole site (docs/spec/product.md#site).

docs/guide/build builds them from the tree of the head. Standard library only.
"""

import datetime
import html
import json
import re
import shutil
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urljoin, urlsplit

import guide

POST = re.compile(r"(\d{4}-\d\d-\d\d)-([a-z0-9]+(?:-[a-z0-9]+)*)\.md")
TITLE = re.compile(r"^# (.+)$", re.M)
SUMMARY = re.compile(r"^<!-- summary: (.+?) -->$", re.M | re.S)
PART = re.compile(r"^<!-- (example|picture|posts)(?:: (.+?))? -->$", re.M)
RELEASE = re.compile(r"<!-- before the first release -->\n(.*?)<!-- from the first release on -->\n(.*?)<!-- end of both -->\n", re.S)
BLOG = re.compile(r"<!-- with a post -->\n(.*?)<!-- end of the blog -->\n", re.S)
CANONICAL = '<link rel="canonical" href="%s">'
# The list of a landing page has this many posts.
NEWEST = 3


def fail(text):
    raise SystemExit("build: " + text)


def head_of(name, text):
    """The title and the summary of a page: its `# ` line and its comment `summary`. The summary is what a list, the feed
    and a shared link show."""
    title, summary = TITLE.search(guide.prose(text)), SUMMARY.search(text)
    if not title or not summary:
        fail("%s has no line `# title` or no `<!-- summary: … -->`" % name)
    # A list and a feed show plain text: no place of the heading, and no mark of code.
    return guide.squash(re.sub(r"\s*\{ #.*\}$|`", "", title.group(1))), guide.squash(summary.group(1))


class Post:
    """One file docs/blog/YYYY-MM-DD-name.md: the post at /blog/name/, and beside it the files of docs/blog/name/: its
    pictures, scripts and results, copied as they are."""

    def __init__(self, file):
        m = POST.fullmatch(file.name)
        if not m:
            fail("docs/blog/%s: the name of a post is YYYY-MM-DD-name.md, with a name of a-z, 0-9 and -" % file.name)
        self.day, self.name = m.groups()
        try:
            datetime.date.fromisoformat(self.day)
        except ValueError:
            fail("docs/blog/%s: %s is no day" % (file.name, self.day))
        self.text = file.read_text(encoding="utf-8")
        self.title, self.summary = head_of("docs/blog/" + file.name, self.text)
        for m in guide.UNSAFE.finditer(guide.prose(self.text)):
            fail("docs/blog/%s: unsafe markup %r: the site has no script, style or form of a page" % (file.name, m.group(0)))
        if not self.text.startswith("# "):
            fail("docs/blog/%s: the first line of a post is its title, `# title`" % file.name)
        self.files = file.parent / self.name
        for f in sorted(self.files.rglob("*")):
            if f.suffix.lower() in (".md", ".html", ".htm"):
                fail("docs/blog/%s/%s: a file beside a post is no page" % (self.name, f.relative_to(self.files).as_posix()))

    def page(self):
        end = self.text.index("\n") + 1
        return self.text[:end] + '\n<p class="when"><time>%s</time></p>\n' % self.day + self.text[end:]


def posts(root):
    """Every post, the newest first."""
    out = [Post(file) for file in sorted((root / "docs/blog").glob("*.md"), reverse=True)]
    names = [p.name for p in out]
    for name in names:
        if names.count(name) > 1:
            fail("docs/blog: two posts have the name %s, which is one address" % name)
    return out


def post_list(found, up):
    """A list of posts as HTML; up: the path from the page to /blog/."""
    return "\n".join(['<ol class="posts">', *(
        '<li><time>%s</time><a href="%s%s/index.html">%s</a><p>%s</p></li>' % (
            p.day, up, p.name, html.escape(p.title), html.escape(p.summary)) for p in found), "</ol>"])


def feed(found, url):
    """The Atom feed of the posts. The id of an entry is its address at the domain of the project, so that a build for
    another address gives a reader no post again."""
    e = html.escape
    out = ['<?xml version="1.0" encoding="utf-8"?>', '<feed xmlns="http://www.w3.org/2005/Atom">',
           "<title>BigBrotr blog</title>", "<id>%sblog/</id>" % guide.URL, '<link href="%sblog/"/>' % url,
           '<link rel="self" href="%sblog/atom.xml"/>' % url, "<author><name>BigBrotr</name></author>",
           "<updated>%sT00:00:00Z</updated>" % found[0].day]
    for p in found:
        at = "%sT00:00:00Z" % p.day
        out += ["<entry>", "<title>%s</title>" % e(p.title), "<id>%sblog/%s/</id>" % (guide.URL, p.name),
                '<link href="%sblog/%s/"/>' % (url, p.name), "<published>%s</published>" % at, "<updated>%s</updated>" % at,
                "<summary>%s</summary>" % e(p.summary), "</entry>"]
    return "\n".join(out + ["</feed>", ""])


def when(ms):
    """A time of a document as the product prints it."""
    return datetime.datetime.fromtimestamp(ms // 1000, datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


def example(guide_dir):
    """The example of the landing page, from docs/guide/example/<event id>.json: the document that `bigbrotr event <id>
    --relays --json` printed on an installation, so no number of it is typed."""
    files = sorted((guide_dir / "example").glob("*.json"))
    if len(files) != 1:
        fail("docs/guide/example holds %d documents, not one" % len(files))
    doc = json.loads(files[0].read_text(encoding="utf-8"))
    if doc.get("format") != "bigbrotr.event_relays/1" or doc.get("next"):
        fail("%s is no whole document bigbrotr.event_relays/1" % files[0].name)
    count = doc["presence"]
    rows = sorted((r["first_seen_ms"], r["relay"]) for r in doc["items"] if r["presence"] == "served")
    if len(rows) != count["served"] or len(rows) < 2:
        fail("%s names %d relays that served the event, and counts %d" % (files[0].name, len(rows), count["served"]))
    first, last = rows[0][0], rows[-1][0]
    out = ['<figure class="example">',
           "<figcaption>One note, %d relays, %.1f seconds</figcaption>" % (len(rows), (last - first) / 1000),
           "<p>When each relay gave the same note to one installation, %s. The clock is that of the installation.</p>" % when(first),
           '<table><thead><tr><th scope="col">Relay</th><th></th><th scope="col">After the first</th></tr></thead><tbody>']
    for at, relay in rows:
        # An attribute of the drawing, not a style: the policy of the page lets no style in.
        out.append('<tr><th scope="row">%s</th><td><svg aria-hidden="true"><circle cx="%.1f%%" cy="50%%" r="5"/></svg></td>'
                   "<td>%s</td></tr>" % (html.escape(relay.split("://", 1)[1]), 100 * (at - first) / (last - first),
                                         "first" if at == first else "+%.2f s" % ((at - first) / 1000)))
    out.append("</tbody></table>")
    out.append("<dl>")
    for n, says in ((count["served"], "relays gave it"), (count["absent"], "were asked for that time, and did not have it"),
                    (count["unknown"], "nobody knows: not asked for that time, or they refused")):
        out.append("<div><dt>%s</dt><dd>%s</dd></div>" % (format(n, ","), says))
    out += ["</dl>", "<p>What <code>bigbrotr event %s <span>--relays</span></code> answered on %s.</p>" % (files[0].stem, when(doc["at_ms"])),
            "</figure>"]
    return "\n".join(out)


def webp_size(path):
    """The width and the height of a lossy WebP file, so that the page keeps its place while the picture loads."""
    head = path.read_bytes()[:30]
    if head[8:16] != b"WEBPVP8 ":
        fail("%s is no lossy WebP file" % path)
    return tuple(int.from_bytes(head[at:at + 2], "little") & 0x3FFF for at in (26, 28))


def picture(guide_dir, said):
    """<!-- picture: name | what it shows -->: the four files docs/guide/pictures/<name>-{wide,phone}-{light,dark}.webp."""
    name, _, alt = (part.strip() for part in said.partition("|"))
    if not alt:
        fail("the picture %s says in no words what it shows" % name)

    def file(size, scheme):
        path = "pictures/%s-%s-%s.webp" % (name, size, scheme)
        if not (guide_dir / path).is_file():
            fail("docs/guide/%s is not there" % path)
        return path, 'width="%d" height="%d"' % webp_size(guide_dir / path)

    out = ['<picture class="shot">']
    for size, scheme, media in (("phone", "dark", "(max-width: 560px) and (prefers-color-scheme: dark)"),
                                ("phone", "light", "(max-width: 560px)"), ("wide", "dark", "(prefers-color-scheme: dark)")):
        out.append('<source media="%s" srcset="%s" %s>' % (media, *file(size, scheme)))
    out.append('<img src="%s" %s alt="%s"></picture>' % (*file("wide", "light"), html.escape(alt, quote=True)))
    return "\n".join(out)


def landing(guide_dir, text, found, released):
    """docs/guide/landing.md with its parts in their places. A part comes from a file that something else holds true:
    the example, a picture, the posts. released: /install is there."""
    text = RELEASE.sub(lambda m: m.group(2 if released else 1), text)
    text = BLOG.sub(lambda m: m.group(1) if found else "", text)

    def part(m):
        what, said = m.groups()
        if what == "example":
            return example(guide_dir)
        if what == "picture":
            return picture(guide_dir, said or "")
        return post_list(found[:NEWEST], "blog/")

    return PART.sub(part, text)


def versions_page(versions, version):
    """/docs/: the documents of each version. The builds of dev come with the version that they will be."""
    out = ["# Documents", "", "Each version of BigBrotr has its own documents. `bigbrotr --version` prints the version that you run.", ""]
    out += ["- [Version %s](%s/index.html)" % (v, v) for v in versions]
    out.append("- [Version %s, in development](dev/index.html)%s" % (
        version, "" if versions else ": there is no release yet"))
    return "\n".join(out) + "\n"


def build(root, out, commit, work, mdbook_bin, url, versions, released):
    """These pages into out. url: the address of the site; versions: the tags with documents, the newest first; released: a
    release is public."""
    guide_dir, src = root / "docs/guide", work / "src"
    found = posts(root)
    version = guide.workspace_version(root)
    pages = {}  # path of the page in the site -> (title, summary, Markdown, more for its head)
    for name, dst in guide.SITE_PAGES.items():
        text = (guide_dir / name).read_text(encoding="utf-8")
        title, summary = head_of("docs/guide/" + name, text)
        if name == "landing.md":
            title, text = "BigBrotr, the Nostr network observatory", landing(guide_dir, text, found, released)
        pages[dst] = (title, summary, text, "")
    if found:
        says = "What we find in the Nostr network, and how BigBrotr is made."
        pages["blog/index.md"] = ("Blog", says, "# Blog\n\n%s To follow it: [the feed](atom.xml).\n\n%s" % (
            says, post_list(found, "")), "")
    for p in found:
        pages["blog/%s/index.md" % p.name] = (p.title, p.summary, p.page(), "")
    pages["docs/index.md"] = ("Documents", "The documents of each version of BigBrotr.", versions_page(versions, version), "")
    documents = "docs/index.html" if versions else "docs/dev/index.html"
    pages["lost.md"] = ("No page here", "This address has no page.", (
        "# There is no page here\n\nThe address is wrong, or the page has gone.\n\n- [The first page](index.html)\n"
        "- [Documents](%s)\n" % documents) + ("- [Blog](blog/index.html)\n" if found else ""),
        '<meta name="robots" content="noindex">')
    for path, (_, _, text, _) in pages.items():
        (src / path).parent.mkdir(parents=True, exist_ok=True)
        (src / path).write_text(text, encoding="utf-8")
    (src / "SUMMARY.md").write_text("# Summary\n\n" + "".join("- [Page](%s)\n" % path for path in pages), encoding="utf-8")
    shutil.copytree(guide_dir / "pictures", src / "pictures")
    for p in found:
        if p.files.is_dir():
            shutil.copytree(p.files, src / "blog" / p.name, dirs_exist_ok=True)
    guide.assets(src / "assets", root)
    shutil.copy2(root / "design/brand/png/social-card.png", src / "assets/share.png")
    guide.theme(guide_dir, work / "theme", "", documents, "the Nostr network observatory", commit)
    guide.mdbook(src, out, "BigBrotr", mdbook_bin)
    for path, (title, summary, _, more) in pages.items():
        finish(out / (path[:-3] + ".html"), url, path[:-3] + ".html", title, summary, more, bool(found))
    for name, dst in guide.SITE_PAGES.items():
        if name != "landing.md":  # its parts are drawings: /llms.txt has its words
            (out / dst).write_text(guide.plain((guide_dir / name).read_text(encoding="utf-8")), encoding="utf-8")
    # GitHub Pages answers a wrong address with this file, at that address: whole links hold for every folder.
    lost = (out / "lost.html").read_text(encoding="utf-8")
    (out / "404.html").write_text(re.sub(r'\b(href|src)="(?!https:|#)', r'\1="' + url, lost), encoding="utf-8")
    (out / "lost.html").unlink()
    if found:
        (out / "blog/atom.xml").write_text(feed(found, url), encoding="utf-8")
    # The picture of the profile of a ranking, a constant of the binary (docs/spec/nip85.md#kind-0).
    (out / "brand").mkdir()
    shutil.copy2(root / "design/brand/png/mark.png", out / "brand/mark.png")
    # What the root of the site holds beside pages: the Nostr identity of the project and its pictures.
    shutil.copytree(guide_dir / "root", out, dirs_exist_ok=True)
    (out / ".well-known/security.txt").write_text(security_txt(url, datetime.datetime.now(datetime.timezone.utc)), encoding="utf-8")


def address(url, path):
    """The one address of a page, which every text of the project names: no name of a file, only the folder or the name
    of the page."""
    return url + re.sub(r"(^|/)index\.html$|\.html$", r"\1", path)


def security_txt(url, now):
    """/.well-known/security.txt (RFC 9116). It ends on the first day of a month, ten to eleven months after the build: the
    RFC asks for less than a year."""
    month = now.year * 12 + now.month - 1 + 11
    return "".join("%s: %s\n" % field for field in (
        ("Contact", guide.SECURITY), ("Expires", "%d-%02d-01T00:00:00Z" % (month // 12, month % 12 + 1)),
        ("Preferred-Languages", "en"), ("Canonical", url + ".well-known/security.txt")))


def finish(file, url, path, title, summary, more, blog):
    """The title of a page and what a search, a shared link and a feed reader take from its head; more: what the page says
    in the place of its own address, when a search leaves it out; blog: the site has a feed."""
    e = lambda text: html.escape(text, quote=True)
    own = address(url, path)
    whole = title if title.startswith("BigBrotr") else title + " · BigBrotr"
    head = ["<title>%s</title>" % e(whole), '<meta name="description" content="%s">' % e(summary),
            more or CANONICAL % e(own),
            *(['<link rel="alternate" type="application/atom+xml" title="BigBrotr blog" href="%sblog/atom.xml">' % e(url)]
              if blog else []),
            *('<meta property="og:%s" content="%s">' % (k, e(v)) for k, v in (
                ("site_name", "BigBrotr"), ("type", "website"), ("title", title), ("description", summary), ("url", own),
                ("image", url + "assets/share.png")) if not (more and k == "url"))]
    text, n = re.subn(r"<title>.*?</title>", lambda _: "\n".join(head), file.read_text(encoding="utf-8"), count=1, flags=re.S)
    if n != 1:
        fail("%s has no title" % path)
    file.write_text(text, encoding="utf-8")


def opening(text):
    """The first sentence of a page in plain Markdown, with no link."""
    first = next(p for p in text.split("\n\n") if p.strip() and not p.startswith("#"))
    words = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", guide.squash(first))
    return re.match(r".*?[.!?](?= |$)|.*", words).group(0).removesuffix(":")


def for_machines(root, site, url, kept):
    """What a search engine and a program read of the whole site: each page of the documents names one copy as its address,
    that of the first version of `kept` that has the page, else its own; /sitemap.xml has the pages that are their own,
    /robots.txt names it, and /llms.txt says what the product is and has a line for each page of the guide, as Markdown."""
    docs = site / "docs"
    canonical = lambda path: CANONICAL % html.escape(address(url, path), quote=True)
    for book in (f for f in docs.iterdir() if f.is_dir()):
        for file in book.rglob("*.html"):
            page = file.relative_to(book).as_posix()
            if page.startswith("assets/"):  # the licence of a font
                continue
            one = next(version for version in (*kept, book.name) if (docs / version / page).is_file())
            text = file.read_text(encoding="utf-8").replace("</title>", "</title>\n" + canonical("docs/%s/%s" % (one, page)), 1)
            file.write_text(text, encoding="utf-8")
    paths = sorted(file.relative_to(site).as_posix() for file in site.rglob("*.html"))
    own = [address(url, path) for path in paths if canonical(path) in (site / path).read_text(encoding="utf-8")]
    (site / "sitemap.xml").write_text("\n".join([
        '<?xml version="1.0" encoding="utf-8"?>', '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">',
        *("<url><loc>%s</loc></url>" % html.escape(page) for page in own), "</urlset>", ""]), encoding="utf-8")
    (site / "robots.txt").write_text("User-agent: *\nAllow: /\n\nSitemap: %ssitemap.xml\n" % url, encoding="utf-8")
    line = lambda title, path, says: "- [%s](%s%s): %s" % (title, url, path, says)
    about = {dst: head_of("docs/guide/" + name, (root / "docs/guide" / name).read_text(encoding="utf-8"))
             for name, dst in guide.SITE_PAGES.items()}
    out = ["# BigBrotr", "", "> " + about.pop("index.md")[1], "",
           "Each page below is plain Markdown. Its address with no `.md` is the page for a browser.", "",
           "## What it is", "", *(line(title, dst, says) for dst, (title, says) in about.items())]
    book = docs / kept[0]
    for group, pages in guide.chapters((book / "SUMMARY.md").read_text(encoding="utf-8")):
        out += ["", "## " + (group or "Documents of version " + book.name), "", *(
            line(title, "docs/%s/%s" % (book.name, path), opening((book / path).read_text(encoding="utf-8")))
            for title, path in pages)]
    (site / "llms.txt").write_text("\n".join([*out, ""]), encoding="utf-8")


# ---------- the links ----------


class Links(HTMLParser):
    """The addresses that a page names, and the places that it has."""

    def __init__(self, text):
        super().__init__(convert_charrefs=True)
        self.links, self.places = set(), set()
        self.feed(text)

    def handle_starttag(self, tag, attrs):
        for name, value in attrs:
            if name == "id":
                self.places.add(value)
            elif name in ("href", "src", "srcset") and value:
                self.links.add(value.split()[0])


def markdown(file):
    """The same of a page in Markdown. It has the places of its page for a browser, which mdBook made of the same text."""
    text = guide.INLINE.sub("", guide.prose(file.read_text(encoding="utf-8")))
    page = file.with_suffix(".html")
    found = Links(page.read_text(encoding="utf-8") if page.is_file() else "")
    found.links = Links(text).links | set(re.findall(r"\]\(([^)\s]+)\)", text))
    return found


def dead_links(site, url):
    """Every link of a page of the site to a page, a file or a place that the site does not have, as "page: link". A
    link to the domain of the project is one to this site."""
    pages = {file: Links(file.read_text(encoding="utf-8")) for file in site.rglob("*.html")}
    for file in [*site.rglob("*.md"), site / "llms.txt"]:
        if "assets" not in file.relative_to(site).parts:
            pages[file] = markdown(file)
    out = []
    for file, page in sorted(pages.items()):
        rel = file.relative_to(site).as_posix()
        for link in sorted(page.links):
            full = urljoin(url + rel, link)
            base = next((b for b in (url, guide.URL) if full.startswith(b)), None)
            if base is None:
                if urlsplit(full).netloc == urlsplit(url).netloc:
                    out.append("%s: %s" % (rel, link))
                continue
            path, _, place = full[len(base):].partition("#")
            path = unquote(path.partition("?")[0])
            # As GitHub Pages answers: the file, the index of the folder, the file with .html.
            target = next((f for f in (site / path, site / path / "index.html", site / (path + ".html")) if f.is_file()), None)
            if target is None or (place and target in pages and unquote(place) not in pages[target].places):
                out.append("%s: %s" % (rel, link))
    return out
