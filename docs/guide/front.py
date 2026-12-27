"""The pages of the site that belong to no version: the landing page, how it works, the operators page, the blog, the
addresses of the earlier site and the page for a wrong address (docs/spec/product.md#smaller-outputs).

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

# The address of the site that every text of the project names. GitHub Pages serves the site there after #784.
HOME = "https://bigbrotr.com/"
SOURCE = "https://github.com/BigBrotr/website/blob/main/src/content/docs/"
POST = re.compile(r"(\d{4}-\d\d-\d\d)-([a-z0-9]+(?:-[a-z0-9]+)*)\.md")
TITLE = re.compile(r"^# (.+)$", re.M)
SUMMARY = re.compile(r"^<!-- summary: (.+?) -->$", re.M | re.S)
PART = re.compile(r"^<!-- (example|picture|screen|posts)(?:: (.+?))? -->$", re.M)
DEMO = re.compile(r"<!-- with a demo -->\n(.*?)<!-- with no demo -->\n(.*?)<!-- end of the demo -->\n", re.S)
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
    """One file docs/blog/YYYY-MM-DD-name.md: the post at /blog/name/, with the pictures of docs/blog/name/."""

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
        self.pictures = file.parent / self.name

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
    """The Atom feed of the posts. The id of an entry is its address at the domain of the project, which the feed of the
    earlier site gave too: a reader of that one gets no post twice, and none again when the site moves."""
    e = html.escape
    out = ['<?xml version="1.0" encoding="utf-8"?>', '<feed xmlns="http://www.w3.org/2005/Atom">',
           "<title>BigBrotr blog</title>", "<id>%sblog/</id>" % HOME, '<link href="%sblog/"/>' % url,
           '<link rel="self" href="%sblog/atom.xml"/>' % url, "<author><name>BigBrotr</name></author>",
           "<updated>%sT00:00:00Z</updated>" % (found[0].day if found else "1970-01-01")]
    for p in found:
        at = "%sT00:00:00Z" % p.day
        out += ["<entry>", "<title>%s</title>" % e(p.title), "<id>%sblog/%s/</id>" % (HOME, p.name),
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
    out += ["</dl>", "<p>What <code>bigbrotr event %s --relays</code> answered on %s.</p>" % (files[0].stem, when(doc["at_ms"])),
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


def landing(root, text, found, demo):
    """docs/guide/landing.md with its parts in their places. A part comes from a file that something else holds true:
    the example, a picture, a reference screen of the terminal (its own test), the posts."""
    guide_dir = root / "docs/guide"
    text = DEMO.sub(lambda m: m.group(1 if demo else 2), text)

    def part(m):
        what, said = m.groups()
        if what == "example":
            return example(guide_dir)
        if what == "picture":
            return picture(guide_dir, said or "")
        if what == "posts":
            return post_list(found[:NEWEST], "blog/")
        screen = root / "crates/bigbrotr/screens" / (said + ".txt")
        return '<pre class="term">%s</pre>' % html.escape(screen.read_text(encoding="utf-8").rstrip("\n"))

    return PART.sub(part, text)


def old_page(address):
    """(title, page, more for its head) of an address of the earlier site that no page of this one has."""
    if address.startswith("blog/"):
        return ("Blog", "# Blog\n\nThis list of the earlier site is part of [the blog](@/blog/index.html) now.\n",
                '<meta http-equiv="refresh" content="0; url=%s">')
    return ("A page of the earlier version", (
        "# A page of the earlier version\n\n"
        "`/%s` was a page about the earlier version of BigBrotr, a program in Python that is not developed any more. Its\n"
        "commands and its settings do not fit the BigBrotr of today.\n\n"
        "- [The documents of today](@/docs/dev/index.html)\n"
        "- [The old text](%s%s.md), in the archive of the earlier site\n") % (address, SOURCE, address.rstrip("/")), "")


def old_addresses(root):
    lines = (root / "docs/guide/old-addresses.txt").read_text(encoding="utf-8").split("\n")
    return [line for line in lines if line and not line.startswith("#")]


def versions_page(versions, version):
    """/docs/: the documents of each version. The builds of dev come with the version that they will be."""
    out = ["# Documents", "", "Each version of BigBrotr has its own documents. `bigbrotr --version` prints the version that you run.", ""]
    out += ["- [Version %s](%s/index.html)" % (v, v) for v in versions]
    out.append("- [Version %s, in development](dev/index.html)%s" % (
        version, "" if versions else ": there is no release yet"))
    return "\n".join(out) + "\n"


def build(root, out, commit, work, mdbook_bin, url, demo, versions):
    """These pages into out. url: the address of the site; demo: it has /demo/; versions: the releases with documents,
    the newest first."""
    guide_dir, src = root / "docs/guide", work / "src"
    found = posts(root)
    version = guide.workspace_version(root)
    pages = {}  # path of the page in the site -> (title, summary, Markdown, more for its head)
    for name, dst in guide.SITE_PAGES.items():
        text = (guide_dir / name).read_text(encoding="utf-8")
        title, summary = head_of("docs/guide/" + name, text)
        if name == "landing.md":
            title, text = "BigBrotr, the Nostr network observatory", landing(root, text, found, demo)
        pages[dst] = (title, summary, text, "")
    text = "# Blog\n\nWhat we find in the Nostr network, and how BigBrotr is made. To follow it: [the feed](atom.xml).\n\n"
    pages["blog/index.md"] = ("Blog", "What we find in the Nostr network, and how BigBrotr is made.", text + post_list(found, ""), "")
    for p in found:
        pages["blog/%s/index.md" % p.name] = (p.title, p.summary, p.page(), "")
    pages["docs/index.md"] = ("Documents", "The documents of each version of BigBrotr.", versions_page(versions, version), "")
    for address in old_addresses(root):
        title, text, more = old_page(address)
        up = "../" * address.count("/")
        if address + "index.md" in pages:
            fail("docs/guide/old-addresses.txt: %s has a page already" % address)
        pages[address + "index.md"] = (title, title, text.replace("(@/", "(" + up), '<meta name="robots" content="noindex">' + (
            more and "\n" + more % (up + "blog/index.html")))
    pages["lost.md"] = ("No page here", "This address has no page.", (
        "# There is no page here\n\nThe address is wrong, or the page has gone.\n\n- [The first page](index.html)\n"
        "- [Documents](docs/dev/index.html)\n- [Blog](blog/index.html)\n"), '<meta name="robots" content="noindex">')
    for path, (_, _, text, _) in pages.items():
        (src / path).parent.mkdir(parents=True, exist_ok=True)
        (src / path).write_text(text, encoding="utf-8")
    (src / "SUMMARY.md").write_text("# Summary\n\n" + "".join("- [Page](%s)\n" % path for path in pages), encoding="utf-8")
    shutil.copytree(guide_dir / "pictures", src / "pictures")
    for p in found:
        if p.pictures.is_dir():
            shutil.copytree(p.pictures, src / "blog" / p.name, dirs_exist_ok=True)
    guide.assets(src / "assets", root)
    shutil.copy2(root / "design/brand/png/social-card.png", src / "assets/share.png")
    guide.theme(guide_dir, work / "theme", "", "the Nostr network observatory", commit)
    guide.mdbook(src, out, "BigBrotr", mdbook_bin)
    for path, (title, summary, _, more) in pages.items():
        finish(out / (path[:-3] + ".html"), url, path[:-3] + ".html", title, summary, more)
    # GitHub Pages answers a wrong address with this file, at that address: whole links hold for every folder.
    lost = (out / "lost.html").read_text(encoding="utf-8")
    (out / "404.html").write_text(re.sub(r'\b(href|src)="(?!https:|#)', r'\1="' + url, lost), encoding="utf-8")
    (out / "lost.html").unlink()
    for name in ("atom.xml", "rss.xml"):  # the second is the address of the feed of the earlier site
        (out / "blog" / name).write_text(feed(found, url), encoding="utf-8")
    # What the root of the site holds beside pages: the Nostr identity of the project, and the pictures that its profile
    # and old links name.
    shutil.copytree(guide_dir / "root", out, dirs_exist_ok=True)


def finish(file, url, path, title, summary, more):
    """The title of a page and what a search, a shared link and a feed reader take from its head; more: what the page says
    in the place of its own address, when a search leaves it out."""
    e = lambda text: html.escape(text, quote=True)
    address = url + re.sub(r"(^|/)index\.html$", r"\1", path)
    whole = title if title.startswith("BigBrotr") else title + " · BigBrotr"
    head = ["<title>%s</title>" % e(whole), '<meta name="description" content="%s">' % e(summary),
            more or '<link rel="canonical" href="%s">' % e(address),
            '<link rel="alternate" type="application/atom+xml" title="BigBrotr blog" href="%sblog/atom.xml">' % e(url),
            *('<meta property="og:%s" content="%s">' % (k, e(v)) for k, v in (
                ("site_name", "BigBrotr"), ("type", "website"), ("title", title), ("description", summary), ("url", address),
                ("image", url + "assets/share.png")))]
    text, n = re.subn(r"<title>.*?</title>", lambda _: "\n".join(head), file.read_text(encoding="utf-8"), count=1, flags=re.S)
    if n != 1:
        fail("%s has no title" % path)
    file.write_text(text, encoding="utf-8")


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


def dead_links(site, url):
    """Every link of a page of the site to a page, a file or a place that the site does not have, as "page: link". A
    link to the domain of the project is one to this site. The demo and the design are built and checked elsewhere."""
    pages = {}
    for file in site.rglob("*.html"):
        if file.relative_to(site).parts[0] not in ("demo", "design"):
            pages[file] = Links(file.read_text(encoding="utf-8"))
    out = []
    for file, page in sorted(pages.items()):
        rel = file.relative_to(site).as_posix()
        for link in sorted(page.links):
            full = urljoin(url + rel, link)
            base = next((b for b in (url, HOME) if full.startswith(b)), None)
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
