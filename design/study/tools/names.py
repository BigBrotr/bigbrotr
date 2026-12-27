#!/usr/bin/env python3
"""names.py: the tables that the terminal page and the names page share, from one source.

A table that two pages show is written here once and placed by a marker, so the two pages cannot
drift apart:

  <!-- gen:exit -->...<!-- /gen -->     the exit codes
  <!-- gen:numbers -->...<!-- /gen -->  numbers, units and times
  <!-- gen:lists -->...<!-- /gen -->    each closed list and the lens form of each value (SPEC section 6)
  <!-- gen:forms -->...<!-- /gen -->    the forms of a message, with the marks and ASCII forms of term.py

The lens of a state value on the names page comes from the same mapping. In a table with
data-list="LIST", the first cell of each row is the value; in a cell with data-list="LIST", every
<code> is a value. This script writes the lens before each value, so the lens is never chosen by hand.

The tables of the names page use one of three column templates (specimen.css): the first column is
2/12 (k2), 3/12 (k3) or 4/12 (k4) of the text column. The check fails on a table of the names page
with no template.

tools/term.py places these blocks with the transcripts, so `term.py` (and the build) keeps them current.

Command line
------------
  python3 tools/names.py           write the blocks and the lenses into the pages
  python3 tools/names.py --check   exit 1 if a page would change, if a value has no lens form,
                                   or if a table of the names page has no column template
Standard library only.
"""

import html
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import signs  # noqa: E402

HERE = Path(__file__).resolve().parent
STUDY = HERE.parent
PAGES = [STUDY / "terminal.html", STUDY / "names.html"]


def esc(s):
    return html.escape(s, quote=False)


def code(s):
    """`x` in a source string becomes <code>x</code>; the rest is escaped."""
    parts = s.split("`")
    return "".join(f"<code>{esc(p)}</code>" if i % 2 else esc(p) for i, p in enumerate(parts))

# ---------------------------------------------------------------- the closed lists and their lens

# The state classes of base.css and signs.css: ok full lens in green, part half lens in yellow, open half lens
# with no colour, down ring in red, none ring with no colour, off ring faint, unknown dotted lens, faint.
# A value in "nolens" is the word alone. The lists and their words are those of docs/spec/README.md#vocabulary.
LISTS = {
    # what BigBrotr does with a relay: a word, no lens; the lens is on health
    "relay_state": ("relay `state`", {"nolens": ["active", "dormant", "alias", "blocked"]}),
    # what the last rounds say, from this installation; unknown is grey, never red
    "relay_health": ("relay `health`", {"ok": ["up"], "down": ["down"], "unknown": ["unknown"]}),
    # did relay R have event E at time T
    "presence": ("`presence`", {"ok": ["served"], "open": ["announced"], "none": ["absent"], "unknown": ["unknown"]}),
    "check_status": ("check `status`", {"ok": ["ok"], "down": ["fail"], "off": ["skip"], "unknown": ["unknown"]}),
    "session_status": ("session `status`", {"ok": ["ok"], "open": ["open"],
                                            "part": ["interrupted", "saturated", "refused", "no_credit"],
                                            "down": ["refused_auth", "refused_size", "refused_age", "violation"],
                                            # two answers do not agree: nothing is proven, and nobody broke a rule
                                            "unknown": ["inconsistent"]}),
    # a stale role: no sign of life for 3 ticks; a paused collect: the collection guard closed the live
    # subscriptions; the verdict is fail for both
    "role_state": ("role `state`", {"ok": ["running", "idle"], "off": ["stopped"], "down": ["stale", "paused"]}),
    "verdict": ("`verdict`", {"ok": ["ok"], "part": ["warn"], "down": ["fail"]}),
}


def state_of(lst, value):
    for cls, values in LISTS[lst][1].items():
        if value in values:
            return cls
    raise KeyError(f"{value!r} is not a value of the list {lst!r}")


def lens_value(cls, value):
    """A value of a closed list with its lens: the colour is on the lens, the word stays in ink."""
    if cls == "nolens":
        return f'<span class="state nolens w"><code>{esc(value)}</code></span>'
    return f'<span class="state {cls} w">{signs.state_sign(cls)}<code>{esc(value)}</code></span>'


HEADS = [("ok", "full, green"), ("part", "half, yellow"), ("open", "half, no colour"), ("down", "ring, red"),
         ("none", "ring, no colour"), ("unknown", "dotted, faint")]


def gen_lists():
    head = "".join(f'<th><span class="state {cls}">{signs.state_sign(cls)}</span>{esc(words)}</th>'
                   for cls, words in HEADS)
    rows = []
    for key, (name, states) in LISTS.items():
        cells = []
        for cls, words in HEADS:
            values = states.get(cls, [])
            if not values:
                cells.append(f'<td class="na" data-label="{esc(words)}">–</td>')
                continue
            body = ", ".join(f"<code>{esc(v)}</code>" for v in values)
            cells.append(f'<td data-label="{esc(words)}">{body}</td>')
        other = []
        if states.get("off"):
            other.append(", ".join(f"<code>{esc(v)}</code>" for v in states["off"]) + ": faint ring")
        if states.get("nolens"):
            other.append(", ".join(f"<code>{esc(v)}</code>" for v in states["nolens"]) + ": the word alone")
        rows.append(f"<tr><td>{code(name)}</td>{''.join(cells)}<td data-label=\"Other\">{'. '.join(other)}</td></tr>")
    rows.append('<tr><td>a lookup</td><td class="na" data-label="full, green">–</td>'
                '<td class="na" data-label="half, yellow">–</td><td class="na" data-label="half, no colour">–</td>'
                '<td class="na" data-label="ring, red">–</td>'
                '<td data-label="ring, no colour">Not found (exit 4)</td>'
                '<td data-label="dotted, faint">Cannot say now (exit 1)</td><td data-label="Other"></td></tr>')
    return ('<div class="scroll-x"><table class="spec lists"><thead><tr><th>List</th>' + head
            + "<th>Other</th></tr></thead><tbody>" + "".join(rows) + "</tbody></table></div>")


LIST_TABLE_RE = re.compile(r'(<table\b[^>]*\bdata-list="([\w]+)"[^>]*>)(.*?)(</table>)', re.S)
LIST_CELL_RE = re.compile(r'(<td\b[^>]*\bdata-list="([\w]+)"[^>]*>)(.*?)(</td>)', re.S)
VALUE_RE = re.compile(r'(?:<span class="state [\w ]+">(?:<svg class="sign[^"]*".*?</svg>)?)?<code>([\w]+)</code>(?:</span>)?', re.S)


def lens_cells(text, errors, fname):
    def value(m, lst):
        try:
            return lens_value(state_of(lst, m.group(1)), m.group(1))
        except KeyError as e:
            errors.append(f"{fname}: {e.args[0]}")
            return m.group(0)

    def table(m):
        lst = m.group(2)
        if lst not in LISTS:
            errors.append(f"{fname}: no closed list {lst!r}")
            return m.group(0)

        def first(r):
            return r.group(1) + VALUE_RE.sub(lambda v: value(v, lst), r.group(2), count=1) + r.group(3)
        head, sep, body = m.group(3).partition("<tbody>")
        body = re.sub(r"(<tr[^>]*>\s*<td[^>]*>)(.*?)(</td>)", first, body, flags=re.S)
        return m.group(1) + head + sep + body + m.group(4)

    def cell(m):
        lst = m.group(2)
        if lst not in LISTS:
            errors.append(f"{fname}: no closed list {lst!r}")
            return m.group(0)
        return m.group(1) + VALUE_RE.sub(lambda v: value(v, lst), m.group(3)) + m.group(4)

    text = LIST_TABLE_RE.sub(table, text)
    return LIST_CELL_RE.sub(cell, text)

# ---------------------------------------------------------------- exit codes

EXIT = [
    ("0", "Done, possibly with warnings.",
     "`doctor` with a warning; `status` with active warnings; a role stopped with SIGTERM after its last epoch."),
    ("1", "An environment error during the run: a retry later can succeed.",
     "ClickHouse or PostgreSQL unreachable; not enough disk for an import; the id index being rebuilt (Cannot say "
     "now); `migrate` waited 300 s for the schema lock."),
    ("2", "Usage or configuration: a retry without a change fails again.",
     "An unknown option; an invalid `bigbrotr.toml`; `--confirm` missing outside a terminal; `init` without a "
     "terminal and without `--yes`; `query` over budget (`query-too-broad`); `prune` while the file still collects "
     "the data."),
    ("3", "The check completed and found a problem.",
     "`doctor` with an invariant above 0; `scrub` with wrong rows; `backup verify` with different counts; `relay "
     "add` or `import` with rejected rows; `config check --strict` with a warning."),
    ("4", "Not found, and the answer is complete.",
     "`event`, `author`, `relay show`, `relay alias` or `restore` with an id or URL that does not exist."),
    ("130", "Interrupted (Ctrl-C).", "The command says what it already wrote."),
]


def gen_exit():
    rows = "".join(f'<tr><td class="num">{c}</td><td data-label="Meaning">{code(m)}</td>'
                   f'<td data-label="Examples">{code(e)}</td></tr>' for c, m, e in EXIT)
    return ('<table class="spec exit k2"><thead><tr><th class="num">Code</th><th>Meaning</th><th>Examples</th>'
            "</tr></thead><tbody>" + rows + "</tbody></table>")

# ---------------------------------------------------------------- numbers, units, times

NUMBERS = [
    ("Count", "`3,864,316,584`: exact, with separators, in results. Rounded only in running text, with "
              "\"about\" and a word: about 3.9 billion.",
     "integer; the name is a plural noun: `events`, `sightings`"),
    ("Size", "`3.4 TB`, `17.6 GB`: powers of ten (GB is 10^9 bytes); `GiB` (2^30) only where the file uses it",
     "integer bytes; the name ends `_bytes`"),
    ("Rate", "`510 sightings/s`, `+10.4 GB/day`, `41 requests/min`", "decimal; the name ends `_per_s`"),
    ("Share", "`31.0 %`, `100.0 %`: a space before `%`, one decimal; a share above 0 and under 0.1 % with two "
              "significant digits (`0.00026 %`, `0.030 %`), so it never reads as zero; 0 is `0 %`. A gauge read "
              "against whole limits stays whole: disk free `39 %`, a progress `42 %`.",
     "0 to 1; the name ends `_share`"),
    ("Score", "`3.10e-6`, `1.90e-2`: e-notation with three significant figures", "`Float64`; the name is `score`"),
    ("Duration", "`47 s`, `1 min 36 s`, `2 h 54 min`, `1.8 s`: as it is said, no zero padding. A time to open or to "
                 "read is always in ms: `1,940 ms`.",
     "seconds (`_s`) or whole milliseconds (`_ms`)"),
    ("Delay", "after `created_at`, for `live` sightings only: `< 2 s` under 2 s (`created_at` has whole seconds), "
              "then `+3.9 s`, `+1 min 36 s`",
     "whole milliseconds: `delay_ms`; `null` for `req`, `neg` and `import`"),
    ("Nostr time", "`2027-06-03 09:11:40 UTC`", "`created_at`, `since`, `until`: integer seconds, as signed"),
    ("BigBrotr instant", "`2027-06-03 09:14:03 UTC`; milliseconds only where BigBrotr measured them "
                         "(`first_seen`, an acknowledged epoch): `2027-06-03 09:11:40.418 UTC`. `09:11:20 UTC` "
                         "alone only in a block whose header has the date.",
     "integer milliseconds, the name ends `_ms` (`first_seen_ms`, `as_of_ms`); SQL `DateTime64(3, 'UTC')`"),
    ("Day", "`2027-06-03`", "`\"2027-06-03\"`; SQL `Date` (`ins`)"),
    ("Window", "`24 h`, `30 d`", "a suffix after the name: `events_30d`; or a field `window`: `\"7d\"`"),
    ("Event id", "64 hex characters: in full in a view, cut at the end in a list (`5c8e04b7…`)", "hex"),
    ("Author", "`npub1…`", "hex `pubkey`"),
    ("Relay", "the canonical URL with its scheme: `wss://relay.damus.io`; cut at its end only in a narrow column",
     "the full URL"),
    ("Not measured", "the word of `missing` (`not recorded`, `not collected`, `not audited`, `not measured`), "
                     "or `unknown` with its reason (`not_asked`); never `0`",
     "`null`, with its cause in `missing`; never `0`, never a missing key"),
    ("Cannot exist", "`–` (the time of a check that did not run)", "`null`"),
]


def gen_numbers():
    rows = "".join(f'<tr><td>{esc(w)}</td><td data-label="For people">{code(p)}</td>'
                   f'<td data-label="In JSON and SQL">{code(j)}</td></tr>' for w, p, j in NUMBERS)
    return ('<table class="spec fit numbers k2"><thead><tr><th>What</th><th>For people</th><th>In JSON and SQL</th>'
            "</tr></thead><tbody>" + rows + "</tbody></table>")

# ---------------------------------------------------------------- the forms of a message


def gen_forms():
    import term
    ascii_ = {m: a for m, a, _, _ in term.SYMBOLS}
    forms = [("result line", "✓", "what was made or changed, its size, its time, then `next:` with the command "
                                  "that most users run next; exit 0"),
             ("warning", "!", "what to know, why, and the command that removes the warning; the command goes on; "
                              "exit 0"),
             ("error", "✗", "what failed, why with the numbers, `Ways forward:`, the state left behind; exit 1, 2 "
                            "or 3"),
             ("refusal", "✗", "what BigBrotr will not start, the arithmetic that decided it, `Ways forward:`, the "
                              "state left behind; exit 2, or 1 when a retry can succeed (no space)"),
             ("not found", "○", "the parts of an error; printed only when the indexes are complete; exit 4"),
             ("cannot say now", "◌", "the parts of an error; while an index is rebuilt; exit 1")]
    rows = "".join(f'<tr><td>{esc(f)}</td><td data-label="Starts with"><code>{esc(m)}</code> (ASCII '
                   f'<code>{esc(ascii_[m])}</code>)</td><td data-label="Holds">{code(h)}</td></tr>'
                   for f, m, h in forms)
    return ('<table class="forms k2 v2"><thead><tr><th>Form</th><th>Starts with</th><th>Holds</th></tr></thead>'
            "<tbody>" + rows + "</tbody></table>")


def gen_lensrows():
    """Every value of every list in a row of its own, with its lens: the specimen of the lens in both themes."""
    order = ["ok", "part", "open", "down", "none", "off", "unknown", "nolens"]
    rows = []
    for key, (name, states) in LISTS.items():
        vals = "".join(lens_value(cls, v).replace(" w\"", "\"") for cls in order for v in states.get(cls, []))
        rows.append(f"<dt>{esc(name.replace('`', ''))}</dt><dd><span class=\"comp-row\">{vals}</span></dd>")
    return '<dl class="mx">' + "".join(rows) + "</dl>"


GENERATORS = {"exit": gen_exit, "numbers": gen_numbers, "lists": gen_lists, "forms": gen_forms, "lensrows": gen_lensrows}
GEN_RE = re.compile(r"(<!-- gen:(" + "|".join(GENERATORS) + r") -->)(.*?)(<!-- /gen -->)", re.S)


def generate(key):
    return GENERATORS[key]()


def apply(text, errors, fname):
    text = GEN_RE.sub(lambda m: m.group(1) + generate(m.group(2)) + m.group(4), text)
    return lens_cells(text, errors, fname)

# ---------------------------------------------------------------- the column templates of the names page


def templates(text, fname):
    problems = []
    doc = text[text.find('<div class="doc">'):]
    for m in re.finditer(r"<table\b([^>]*)>", doc):
        cls = re.search(r'class="([^"]*)"', m.group(1))
        names = cls.group(1).split() if cls else []
        if sum(n in ("k2", "k3", "k4") for n in names) != 1:
            line = text[:text.find('<div class="doc">') + m.start()].count("\n") + 1
            problems.append(f"{fname}: line {line}: a table with no column template (k2, k3 or k4)")
    return problems


def check_all(write):
    errors, changed = [], []
    for page in PAGES:
        old = page.read_text(encoding="utf-8")
        new = apply(old, errors, page.name)
        if page.name == "names.html":
            errors += templates(new, page.name)
        if new != old:
            changed.append(page)
            if write:
                page.write_text(new, encoding="utf-8")
    return errors, changed


def main(argv):
    check = "--check" in argv
    errors, changed = check_all(write=not check)
    for e in errors:
        print(f"names.py: {e}", file=sys.stderr)
    for page in changed:
        print(f"names.py: {page.relative_to(STUDY)} " + ("is out of date: run python3 tools/names.py" if check
                                                          else "written"), file=sys.stderr)
    return 1 if errors or (check and changed) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
