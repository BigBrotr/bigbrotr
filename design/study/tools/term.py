#!/usr/bin/env python3
"""term.py: render the terminal sessions of the specimen and inject them into the pages.

One source, three ways
----------------------
Each session is a text file in tools/sessions/NAME.txt. It holds exactly what the
`bigbrotr` command prints, with a small markup for the attributes that a terminal adds.
From that one source this script renders every way the page shows, so the ways cannot
drift apart:

  colour   the full form: colour, bold, faint and Unicode marks
  plain    the same text with no attribute (NO_COLOR, --color never, not a terminal)
  ascii    no attribute and every mark replaced by its ASCII fallback (a locale
           without UTF-8, TERM=dumb)
  light    the colour form on a light terminal (no page shows it now)
  anno     the colour form with a note beside each line (lines that end with "@@ note")
  ruler    the colour form with numbered column spans under it (directive "ruler")
  pal-ID   the colour form in a stock terminal palette (see PALETTES); allowed only
           inside a <!-- palette-data --> block, because it writes colour values inline

Markup
------
  {b}...{/}      bold: the one line or word that matters
  {dim}...{/}    faint: only marks (for example the dotted lens, empty bar cells)
  {ok}...{/}     green: only marks (full lens, check mark)
  {warn}...{/}   yellow: only marks (half lens, warning sign)
  {err}...{/}    red: only marks (ring, cross)
Tags nest; {/} closes the last open tag. A line that starts with "$ " is a command
typed at the prompt: the "$" is drawn as the prompt. A tab is a tab (tab stops of 8).

Directives, at the top of a session file only:
  %% width: N            the column limit of this session (default 80)
  %% reason: TEXT        why a session is wider than 80 columns; required above 80
  %% machine             machine output (JSON): lines are as long as the data
  %% ruler: 1=A-B 2=C-D  numbered spans under the picture; columns count from 1

Marks
-----
Every character outside ASCII must be one of SYMBOLS. Each has one meaning and one
ASCII fallback. Most fallbacks are one cell, so columns stay aligned. Two are wider:
"…" (a cut) becomes "..." and takes the two characters before it, so a cut value keeps
its width ("…" alone on a line says that lines were left out, and becomes "...");
"→" becomes "->" and takes one space from the next run of three or more
spaces that ends its cell, so the columns after it stay aligned (a column that can
hold "→" is therefore one cell wider than its widest value).

Markers in the pages
--------------------
  <!-- term:NAME:WAY -->...<!-- /term -->   the rendered <pre>
  <!-- cols:NAME:WAY -->...<!-- /cols -->   "78 of 80 columns", counted here
  <!-- gen:symbols -->...<!-- /gen -->      the table of marks, from SYMBOLS
  <!-- gen:contrast -->...<!-- /gen -->     measured contrast, from PALETTES and
                                            tokens.css (inside palette-data only)
  <!-- gen:ruler:N -->...<!-- /gen -->      a column ruler of N columns
  <!-- gen:exit|numbers|lists|forms -->     the tables that two pages share (tools/names.py)

Command line
------------
  python3 tools/term.py           inject into every *.html under design/study/
  python3 tools/term.py --check   exit 1 if a page would change, if a line of a
                                  session is longer than its limit in any way, if a
                                  session uses a mark outside SYMBOLS, colours a word,
                                  or is not shown on any page
Standard library only.
"""

import html
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import signs  # noqa: E402
import names  # noqa: E402

HERE = Path(__file__).resolve().parent
STUDY = HERE.parent
SESSIONS = HERE / "sessions"
TOKENS = STUDY / "system" / "tokens.css"

# ---------------------------------------------------------------- the marks

# (mark, ASCII fallback, meaning, colour). "!" is ASCII; it is listed because it is a mark.
SYMBOLS = [
    ("●", "*", "Full lens: served, up, ok, running.", "green"),
    ("◐", "~", "Half lens: partly: up with failed checks, warn, interrupted; announced, an open session.",
     "yellow; none for announced and an open session"),
    ("○", "o", "Ring: looked and found nothing, or failed. Down, fail, refused_auth; absent, not found.",
     "red for down, fail and the refusals of a session; none for absent and not found; faint for skip and stopped"),
    ("◌", "?", "Dotted lens: cannot say. Unknown, with its reason.", "faint"),
    ("✓", "+", "Done; a check passed.", "green"),
    ("!", "!", "Warning: it goes on, but there is something to know.", "yellow"),
    ("✗", "x", "Error or refusal; a check found a problem.", "red"),
    ("…", "...", "Cut here: the value goes on. Never inside an id, only at its end. Alone on a line: lines left out.", "none; faint alone on a line"),
    ("·", "|", "Separates facts on one line.", "faint"),
    ("→", "->", "From, to: a range, a change, a merge.", "none"),
    ("—", "-", "No value: not measured, or not applicable.", "none"),
    ("█", "#", "A filled cell of a progress bar.", "none; faint when the phase is done"),
    ("▁", ".", "An empty cell of a progress bar. Never the hatch: the hatch means did not look.", "faint"),
]
FALLBACK = {m: a for m, a, _, _ in SYMBOLS}
MARKS = set(FALLBACK)

TAGS = {"b": ("<b>", "</b>"), "dim": ('<span class="dim">', "</span>"),
        "ok": ('<span class="ok">', "</span>"), "warn": ('<span class="warn">', "</span>"),
        "err": ('<span class="err">', "</span>")}
COLOUR_TAGS = {"dim", "ok", "warn", "err"}   # these may hold marks and spaces only
TOKEN = re.compile(r"\{(/|b|dim|ok|warn|err)\}")

# ---------------------------------------------------------------- stock palettes
# Data, not design: the default colours of widespread terminals, as their makers ship them.
# fg, bg, then ANSI slots 0..15. Faint is modelled as an even mix of the text colour and the
# background, which is how xterm and VTE draw SGR 2; other terminals differ a little.
PALETTES = [
    ("xterm", "xterm, its own default (black on white)", "light", "#000000", "#ffffff",
     ["#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5",
      "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff"]),
    ("basic", "macOS Terminal, Basic", "light", "#000000", "#ffffff",
     ["#000000", "#990000", "#00a600", "#999900", "#0000b2", "#b200b2", "#00a6b2", "#bfbfbf",
      "#666666", "#e50000", "#00d900", "#e5e500", "#0000ff", "#e500e5", "#00e5e5", "#e5e5e5"]),
    ("solarized-light", "Solarized Light", "light", "#657b83", "#fdf6e3",
     ["#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
      "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3"]),
    ("gnome", "GNOME Terminal (VTE), GNOME dark", "dark", "#d0cfcc", "#171421",
     ["#171421", "#c01c28", "#26a269", "#a2734c", "#12488b", "#a347ba", "#2aa1b3", "#d0cfcc",
      "#5e5c64", "#f66151", "#33d17a", "#e9ad0c", "#2a7bde", "#c061cb", "#33c7de", "#ffffff"]),
    ("campbell", "Windows Terminal, Campbell", "dark", "#cccccc", "#0c0c0c",
     ["#0c0c0c", "#c50f1f", "#13a10e", "#c19c00", "#0037da", "#881798", "#3a96dd", "#cccccc",
      "#767676", "#e74856", "#16c60c", "#f9f1a5", "#3b78ff", "#b4009e", "#61d6d6", "#f2f2f2"]),
    ("solarized-dark", "Solarized Dark", "dark", "#839496", "#002b36",
     ["#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
      "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3"]),
]
PAL = {p[0]: p for p in PALETTES}
TEXT_MIN, GLYPH_MIN = 4.5, 3.0   # WCAG 2.2: text 1.4.3; a single mark is a graphic, 1.4.11


def _lin(c):
    c /= 255
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def luminance(hex_):
    r, g, b = (int(hex_[i:i + 2], 16) for i in (1, 3, 5))
    return 0.2126 * _lin(r) + 0.7152 * _lin(g) + 0.0722 * _lin(b)


def contrast(a, b):
    la, lb = sorted((luminance(a), luminance(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def mix(a, b, t=0.5):
    ca = [int(a[i:i + 2], 16) for i in (1, 3, 5)]
    cb = [int(b[i:i + 2], 16) for i in (1, 3, 5)]
    return "#" + "".join(f"{round(x * (1 - t) + y * t):02x}" for x, y in zip(ca, cb))


def page_palettes():
    """The page's own terminal picture, read from tokens.css. --term-bg is one ground in both schemes, so the
    picture has one set of measured colours."""
    text = TOKENS.read_text(encoding="utf-8")
    light = re.search(r':root, \[data-theme="light"\] \{(.*?)\n\}', text, re.S).group(1)

    def val(block, name):
        return re.search(rf"--{name}:\s*(#[0-9A-Fa-f]{{6}})", block).group(1).lower()
    return [("page", "This page, the terminal picture", "both schemes",
             val(light, "term-ink"), val(light, "term-bg"), val(light, "term-dim"),
             val(light, "term-ok"), val(light, "term-warn"), val(light, "term-err"))]


def roles(pid):
    """fg, bg, faint, green, yellow, red, blue, cyan for one palette id."""
    for p in page_palettes():
        if p[0] == pid:
            _, _, _, fg, bg, dim, ok, warn, err = p
            return dict(fg=fg, bg=bg, dim=dim, ok=ok, warn=warn, err=err, blue=None, cyan=None)
    _, _, _, fg, bg, s = PAL[pid]
    return dict(fg=fg, bg=bg, dim=mix(fg, bg), ok=s[2], warn=s[3], err=s[1], blue=s[4], cyan=s[6])

# ---------------------------------------------------------------- sessions


class SessionError(Exception):
    pass


class Session:
    def __init__(self, path):
        self.name = path.stem
        self.width = 80
        self.reason = ""
        self.machine = False
        self.ruler = []
        raw = path.read_text(encoding="utf-8").rstrip("\n").split("\n")
        while raw and raw[0].startswith("%% "):
            key, _, value = raw.pop(0)[3:].partition(":")
            key, value = key.strip(), value.strip()
            if key == "width":
                self.width = int(value)
            elif key == "reason":
                self.reason = value
            elif key == "machine":
                self.machine = True
            elif key == "ruler":
                for part in value.split():
                    label, _, span = part.partition("=")
                    a, _, b = span.partition("-")
                    self.ruler.append((label, int(a), int(b)))
            else:
                raise SessionError(f"{path.name}: unknown directive {key!r}")
        self.notes = []
        self.lines = []          # each line: list of (text, frozenset of tags)
        for n, line in enumerate(raw, 1):
            note = ""
            if " @@ " in line or line.endswith(" @@"):
                line, _, note = line.partition(" @@")
                line, note = line.rstrip(), note.strip()
            self.notes.append(note)
            self.lines.append(self._parse(line, n, path.name))

    @staticmethod
    def _parse(line, n, fname):
        segs, stack, pos = [], [], 0
        for m in TOKEN.finditer(line):
            if m.start() > pos:
                segs.append((line[pos:m.start()], tuple(stack)))
            tag = m.group(1)
            if tag == "/":
                if not stack:
                    raise SessionError(f"{fname}:{n}: {{/}} without an open tag")
                stack.pop()
            else:
                stack.append(tag)
            pos = m.end()
        if pos < len(line):
            segs.append((line[pos:], tuple(stack)))
        if stack:
            raise SessionError(f"{fname}:{n}: tag {{{stack[-1]}}} is not closed on its line")
        for text, tags in segs:
            if "{" in text and re.search(r"\{[a-z/]+\}", text):
                raise SessionError(f"{fname}:{n}: unknown tag in {text!r}")
        return segs

    # -- text forms
    def plain_lines(self):
        return ["".join(t for t, _ in segs) for segs in self.lines]

    def ascii_lines(self):
        return [to_ascii(line) for line in self.plain_lines()]

    def problems(self):
        out = []
        for n, segs in enumerate(self.lines, 1):
            for text, tags in segs:
                for ch in text:
                    if ord(ch) > 127 and ch not in MARKS:
                        out.append(f"{self.name}:{n}: {ch!r} (U+{ord(ch):04X}) is not a declared mark")
                if COLOUR_TAGS & set(tags):
                    words = [ch for ch in text if ch not in MARKS and ch not in " $"]
                    if words:
                        out.append(f"{self.name}:{n}: colour on words {text!r}: colour goes on marks only")
        if self.width > 80 and not self.reason:
            out.append(f"{self.name}: {self.width} columns with no '%% reason:': a session fits 80 columns")
        if not self.machine:
            for way, lines in (("colour", self.plain_lines()), ("ascii", self.ascii_lines())):
                for n, line in enumerate(lines, 1):
                    w = cols(line)
                    if w > self.width:
                        out.append(f"{self.name}:{n}: {w} columns in the {way} way, limit {self.width}")
        for n, line in enumerate(self.ascii_lines(), 1):
            if any(ord(ch) > 127 for ch in line):
                out.append(f"{self.name}:{n}: the ascii way is not pure ASCII")
        return out

    def longest(self, way):
        lines = self.ascii_lines() if way == "ascii" else self.plain_lines()
        return max((cols(x) for x in lines), default=0)


def cols(line):
    return len(line.expandtabs(8))


def to_ascii(line):
    out = ""
    i = 0
    while i < len(line):
        ch = line[i]
        if ch == "…" and not out.strip():
            out += "..."          # alone on a line: lines were left out; there is nothing to keep the width of
        elif ch == "…":
            if len(out) < 2 or " " in out[-2:]:
                raise SessionError(f"a cut needs two characters before it: {line!r}")
            out = out[:-2] + "..."
        elif ch == "→":
            out += "->"
            rest = line[i + 1:]
            m = re.search(r" {2,}", rest)
            if m and len(m.group(0)) >= 3:
                # the gap that ends this cell has room: take one space from it, so the
                # columns after it stay put; a cell at full width makes the line grow
                line = line[:i + 1] + rest[:m.start()] + rest[m.start() + 1:]
        else:
            out += FALLBACK.get(ch, ch)
        i += 1
    return out

# ---------------------------------------------------------------- HTML


def esc(s):
    return html.escape(s, quote=False)


def colour_html(session):
    rows = []
    prev_cont = False
    for segs in session.lines:
        text = "".join(t for t, _ in segs)
        body = ""
        for t, tags in segs:
            piece = esc(t)
            for tag in reversed(tags):
                o, c = TAGS[tag]
                piece = o + piece + c
            body += piece
        if text.startswith("$ ") and not prev_cont:
            body = '<span class="p">$</span>' + body[1:]
        prev_cont = text.startswith("$ ") and text.endswith("\\") or (prev_cont and text.endswith("\\"))
        rows.append(body)
    return "\n".join(rows)


def fit_class(session):
    """A class for the longest line of an 80-column picture, so the page can say when the
    picture stops fitting a narrow screen: l80 (78 to 80 columns), l77, l73, l69 (or less)."""
    if session.machine or session.width != 80:
        return ""
    n = max(session.longest("colour"), session.longest("ascii"))
    for limit in (69, 73, 77):
        if n <= limit:
            return f" l{limit}"
    return " l80"


def pre(cls, body, session, style=""):
    st = f' style="{style}"' if style else ""
    return (f'<pre class="{cls} cols-{session.width if not session.machine else "machine"}'
            f'{fit_class(session)}" tabindex="0"{st}>{body}</pre>')   # it may scroll sideways: the keyboard can scroll it


def render(session, way):
    if way == "colour":
        return pre("term", colour_html(session), session)
    if way == "plain":
        return pre("term", esc("\n".join(session.plain_lines())), session)
    if way == "ascii":
        return pre("term", esc("\n".join(session.ascii_lines())), session)
    if way == "light":
        return pre("term light", colour_html(session), session)
    if way == "anno":
        # wide: the notes stand beside their lines and the box scrolls as a whole; narrow (under 700 px): the
        # notes are a list under the picture, each after the start of its line
        notes = "\n".join(esc(n) for n in session.notes)
        key = []
        for line, note in zip(session.plain_lines(), session.notes):
            if not note:
                continue
            start = line.strip()
            start = (start[:26] + "…") if len(start) > 27 else start
            quoted = f"<code>{esc(start)}</code>" if start else '<span class="muted">an empty line</span>'
            key.append(f"<li>{quoted} {esc(note)}</li>")
        return (f'<div class="anat scroll-x">{pre("term", colour_html(session), session)}'
                f'<pre class="anat-notes" aria-label="What each line is">{notes}</pre></div>'
                f'<ul class="anat-key" aria-label="What each line is">{"".join(key)}</ul>')
    if way == "ruler":
        # the span keeps the font of the picture, so 1ch is one cell of the line above;
        # only the label inside it is set smaller
        spans = "".join(f'<span style="--a:{a - 1};--w:{b - a + 1}"><i>{esc(label)}</i></span>'
                        for label, a, b in session.ruler)
        return (f'<div class="ruled scroll-x">{pre("term", colour_html(session), session)}'
                f'<div class="ruler cols-{session.width}" aria-hidden="true">{spans}</div></div>')
    if way.startswith("pal-"):
        r = roles(way[4:])
        style = (f"--term-bg:{r['bg']};--term-ink:{r['fg']};--term-dim:{r['dim']};"
                 f"--term-ok:{r['ok']};--term-warn:{r['warn']};--term-err:{r['err']};--term-line:{r['bg']}")
        # a stock theme is a picture of colours that BigBrotr does not choose: the page measures them in 5.1
        return pre("term pal", colour_html(session), session, style).replace("<pre ", '<pre data-check-skip="contrast" ', 1)
    raise SessionError(f"unknown way {way!r}")


def cols_label(session, way):
    if session.machine:
        return f"{session.longest(way)} columns&nbsp;· machine output is not cut"
    return f"{session.longest(way)} of {session.width} columns"

# ---------------------------------------------------------------- generated blocks


def gen_symbols():
    import unicodedata
    rows = []
    for m, a, meaning, colour in SYMBOLS:
        ea = unicodedata.east_asian_width(m)
        wide = "1&nbsp;· ambiguous" if ea == "A" else "1"
        # data-label names a cell when the table is read as a list on a narrow screen
        rows.append(f"<tr><td class=\"mk\"><span class=\"glyph\">{esc(m)}</span></td>"
                    f"<td data-label=\"ASCII\"><code>{esc(a)}</code></td>"
                    f"<td data-label=\"Meaning\">{esc(meaning)}</td><td data-label=\"Colour\">{esc(colour)}</td>"
                    f"<td data-label=\"Code point\"><code>U+{ord(m):04X}</code></td>"
                    f"<td data-label=\"Cells\">{wide}</td></tr>")
    return ('<table class="spec symbols"><thead><tr><th>Mark</th><th>ASCII</th><th>Meaning</th>'
            '<th>Colour</th><th>Code point</th><th>Cells</th></tr></thead><tbody>'
            + "".join(rows) + "</tbody></table>")


def gen_contrast():
    cols_ = [("fg", "Text", TEXT_MIN, "Aa 12"), ("dim", "Faint", GLYPH_MIN, "◌ · ▁"),
             ("ok", "Green 32", GLYPH_MIN, "● ✓"), ("warn", "Yellow 33", GLYPH_MIN, "◐ !"),
             ("err", "Red 31", GLYPH_MIN, "○ ✗"), ("blue", "Blue 34", TEXT_MIN, "Aa 12"),
             ("cyan", "Cyan 36", TEXT_MIN, "Aa 12")]
    head = "".join(f'<th>{esc(n)}<br><span class="need">needs {t:g}:1</span></th>' for _, n, t, _ in cols_)
    body = []
    ids = [p[0] for p in PALETTES] + [p[0] for p in page_palettes()]
    names = {p[0]: (p[1], p[2]) for p in PALETTES}
    names.update({p[0]: (p[1], p[2]) for p in page_palettes()})
    for pid in ids:
        r = roles(pid)
        # a stock theme is a picture of another product's colours: its swatches are data, so they are not judged
        # by the contrast check of the page; the measured ratio stands beside them
        skip = "" if pid == "page" else ' data-check-skip="contrast"'
        cells = []
        for key, _, need, sample in cols_:
            colour = r[key]
            if colour is None:
                cells.append('<td class="na"><span class="swatch blank" aria-hidden="true"></span>'
                             '<span class="ratio">–</span></td>')
                continue
            ratio = contrast(colour, r["bg"])
            ok = ratio >= need
            mark = (f'<span class="pass">{signs.use("mark-ok", "ok")}<span class="sr">pass</span></span>' if ok
                    else f'<span class="fail">{signs.use("mark-err", "err")}<span class="sr">fail</span></span>')
            cells.append(f'<td><span class="swatch glyph" style="background:{r["bg"]};color:{colour}"{skip}>'
                         f'{esc(sample)}</span><span class="ratio">{ratio:.1f}:1</span> {mark}</td>')
        name, kind = names[pid]
        body.append(f'<tr><th scope="row">{esc(name)}<br><span class="need">{kind}&nbsp;· '
                    f'<code>{r["bg"]}</code></span></th>{"".join(cells)}</tr>')
    return ('<div class="scroll-x"><table class="spec contrast compare"><thead><tr><th>Terminal</th>'
            + head + "</tr></thead><tbody>" + "".join(body) + "</tbody></table></div>")


def gen_ruler(n):
    top = "".join(f"{c:>10}" for c in range(10, n + 1, 10))
    ticks = "".join("|" if c % 10 == 0 else (":" if c % 5 == 0 else "·") for c in range(1, n + 1))
    return f'<pre class="colruler cols-{n}" aria-hidden="true">{top}\n{ticks}</pre>'


def generate(key):
    if key == "symbols":
        return gen_symbols()
    if key == "contrast":
        return gen_contrast()
    if key.startswith("ruler:"):
        return gen_ruler(int(key.split(":")[1]))
    if key in names.GENERATORS:
        return names.generate(key)
    raise SessionError(f"unknown generated block {key!r}")

# ---------------------------------------------------------------- injection


TERM_RE = re.compile(r"(<!-- term:([\w-]+):([\w-]+) -->)(.*?)(<!-- /term -->)", re.S)
COLS_RE = re.compile(r"(<!-- cols:([\w-]+):([\w-]+) -->)(.*?)(<!-- /cols -->)", re.S)
GEN_RE = re.compile(r"(<!-- gen:([\w:-]+) -->)(.*?)(<!-- /gen -->)", re.S)
PALBLOCK_RE = re.compile(r"<!-- palette-data -->.*?<!-- /palette-data -->", re.S)


def inject(text, sessions, used, errors, fname):
    blocks = []

    def inside(pos):
        return any(a <= pos < b for a, b in blocks)

    def term(m):
        name, way = m.group(2), m.group(3)
        if name not in sessions:
            errors.append(f"{fname}: no session {name!r}")
            return m.group(0)
        if way.startswith("pal-") and not inside(m.start()):
            errors.append(f"{fname}: {name}:{way} writes colour values and must be inside palette-data")
        used.add(name)
        return m.group(1) + render(sessions[name], way) + m.group(5)

    def colsub(m):
        name, way = m.group(2), m.group(3)
        if name not in sessions:
            errors.append(f"{fname}: no session {name!r}")
            return m.group(0)
        return m.group(1) + cols_label(sessions[name], way) + m.group(5)

    def gensub(m):
        if m.group(2) == "contrast" and not inside(m.start()):
            errors.append(f"{fname}: gen:contrast writes colour values and must be inside palette-data")
        return m.group(1) + generate(m.group(2)) + m.group(4)

    # each pass changes lengths, so the palette blocks are found again before each pass
    for pattern, fn in ((TERM_RE, term), (COLS_RE, colsub), (GEN_RE, gensub)):
        blocks[:] = [(m.start(), m.end()) for m in PALBLOCK_RE.finditer(text)]
        text = pattern.sub(fn, text)
    # the lens of each state value of the names page (tools/names.py)
    return names.lens_cells(text, errors, fname)


def main(argv):
    check = "--check" in argv
    errors = []
    sessions = {}
    for path in sorted(SESSIONS.glob("*.txt")):
        try:
            s = Session(path)
            sessions[s.name] = s
            errors += s.problems()
        except SessionError as e:
            errors.append(str(e))
    used, changed = set(), []
    for page in sorted(STUDY.rglob("*.html")):
        old = page.read_text(encoding="utf-8")
        try:
            new = inject(old, sessions, used, errors, page.name)
        except SessionError as e:
            errors.append(f"{page.name}: {e}")
            continue
        if page.name == "names.html":
            errors += names.templates(new, page.name)
        if new != old:
            changed.append(page)
            if not check:
                page.write_text(new, encoding="utf-8")
    for name in sorted(set(sessions) - used):
        errors.append(f"session {name!r} is not shown on any page")
    for e in errors:
        print(f"term.py: {e}", file=sys.stderr)
    if check:
        for page in changed:
            print(f"term.py: {page.relative_to(STUDY)} is out of date: run python3 tools/term.py",
                  file=sys.stderr)
        return 1 if errors or changed else 0
    for page in changed:
        print(f"term.py: wrote {page.relative_to(STUDY)}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
