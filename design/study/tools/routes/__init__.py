"""The product pages: one module per group of routes, each with pages() -> [web.Page]. A module of a later
release sets RELEASE (for example "0.10.0"): every page it makes names that version, in the context line, the
footer and the cite; the other pages name the version of the sample.

build.py renders every page into design/study/product/<file>, fills its charts (tools/charts.py) and adds the
head and the sheet of signs. A product page that no module makes fails the check, but the document pages
(DOCS), which the documents site of docs.html shows.
"""
import importlib

import web

MODULES = ["home", "go", "status", "relays", "relay", "compare", "event", "events", "author", "kinds", "coverage", "stats",
           "summary", "places", "operator", "errors",
           # the routes of later stages: search (v0.9), the analytics pages (v0.8), reach, zaps and rank (v0.10)
           "search", "analytics", "author_v08", "graph", "rank"]
DOCS = {"api-docs.html", "api-problems.html", "docs-article.html"}


def all_pages():
    out = []
    for name in MODULES:
        try:
            mod = importlib.import_module(f"routes.{name}")
        except ModuleNotFoundError as e:
            if e.name == f"routes.{name}":
                continue
            raise
        release = getattr(mod, "RELEASE", None)
        seen = len(web.PROBLEMS)
        made = mod.pages()
        web.PROBLEMS[seen:] = [f"tools/routes/{name}.py: {x}" for x in web.PROBLEMS[seen:]]
        for p in made:
            if p.version and p.version != release:
                raise SystemExit(f"routes.{name}: {p.file} names version {p.version}, the module {release}")
            p.version = release
            out.append(p)
    files = [p.file for p in out]
    dup = sorted({f for f in files if files.count(f) > 1})
    if dup:
        raise SystemExit(f"routes: two pages write {dup}")
    return out
