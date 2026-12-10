"""The product pages: one module per group of routes, each with pages() -> [web.Page].

build.py renders every page into design/study/product/<file>, fills its charts (tools/charts.py) and adds the
head and the sheet of signs. A product page that no module makes fails the check, but the document pages
(DOCS), which the documents site of docs.html shows.
"""
import importlib

MODULES = ["home", "go", "status", "relays", "relay", "event", "events", "author", "coverage", "stats", "places",
           "operator", "errors",
           # the routes of later stages: search (v0.9), the analytics pages (v0.8), reach, zaps and rank (v0.10)
           "search", "analytics", "graph"]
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
        out += mod.pages()
    files = [p.file for p in out]
    dup = sorted({f for f in files if files.count(f) > 1})
    if dup:
        raise SystemExit(f"routes: two pages write {dup}")
    return out
