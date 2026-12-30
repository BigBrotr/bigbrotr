#!/usr/bin/env python3
"""Draw the charts of the BigBrotr specimen as SVG, the way the server will draw them.

USAGE (run from anywhere; paths are relative to this file)

    python3 tools/charts.py            inject every chart into every page that asks for it
    python3 tools/charts.py --check    exit 1 if a page would change, names an unknown chart, repeats an id, or if
                                       a text of a chart leaves its figure, meets another text or a lens, or has a
                                       line through it or at its edge (a grid line, a track, the event line; a text
                                       with a halo or on a plate stands on its own ground), at the smallest or the
                                       largest box of its form
    python3 tools/charts.py --palette  print the measured data palette (tokens.css), exit 1 if a floor fails
    python3 tools/charts.py --list     print the chart NAMEs

Pages: every *.html in design/study/ and design/study/product/.

HOW A PAGE ASKS FOR A CHART

    <!-- chart:arrival-event --><!-- /chart:arrival-event -->

Everything between the two markers is replaced. Each NAME has three forms:

    NAME           both forms; the page shows the wide one, and the narrow one when the chart's
                   own box is under 720 px wide (a CSS container query; no script)
    NAME-wide      the wide form only (fluid from 720 px to any width)
    NAME-narrow    the narrow form only (made for a phone; it holds from a box of 236 px to 719 px)

What the chunk holds: <figure class="chart"> with the SVG (classes only: no colour, no font
name; only tick labels and direct labels are SVG text, every sentence is HTML that wraps), a key
when the marks need one, the numbers as a table in <details>, and its own source
line <p class="src"> with the bb.* view, "as of" and a mockup tag. Do not add another source
line for the same figure. The page must load system/charts.css (after base.css).

The chart sits on --bg. On a --surface ground, put class "on-surface" on any ancestor so the
halo behind labels matches the ground.

NAMES (see --list): arrival-event, health-relay, rate-24h, rate-24h-method, ins-days,
coverage-relays, relays-per-event, rtt-relays, overlap-top, rounds-0527, rounds-0520,
spark-relays, meter-coverage, state-empty, state-unrecorded, state-error, and the drawn
mistakes and palette exhibits of data.html.

ADD A CHART: add an entry to CHARTS in tools/chart_data.py (copy one of the same "form"),
then put its markers in a page and run this script. Standard library only, Python 3.11+.
"""
import html
import math
import re
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import chart_data as D  # noqa: E402
import signs  # noqa: E402
import fmt  # noqa: E402

PASS = signs.use("mark-ok", "ok") + " pass"     # the colour is on the mark, the word is in ink
FAIL = signs.use("mark-err", "err") + " fail"


def labelled(table):
    """A table.spec stacks on a phone: each body cell after the first says its column in data-label, as
    build.py writes it for the hand-written tables, so the page is the same after either tool runs."""
    heads = [re.sub(r"<[^>]+>", "", h).strip() for h in re.findall(r"<th[^>]*>(.*?)</th>", table, re.S)]
    def row(r):
        cells = re.split(r"(<td[^>]*>)", r.group(0))
        n = 0
        for k in range(1, len(cells), 2):
            n += 1
            if 1 < n <= len(heads) and heads[n - 1]:
                cells[k] = cells[k][:-1] + f' data-label="{heads[n - 1]}">'
        return "".join(cells)
    head, sep, rest = table.partition("<tbody>")
    return head + sep + re.sub(r"<tr[^>]*>.*?</tr>", row, rest, flags=re.S)

TOOLS = Path(__file__).resolve().parent
STUDY = TOOLS.parent
TOKENS = STUDY / "system" / "tokens.css"
UTC = timezone.utc

# =====================================================================================
# colour measurement (the same model and floors as the data-viz validator)
# =====================================================================================
MACHADO = {
    "protan": [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]],
    "deutan": [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.011820, 0.042940, 0.968881]],
    "tritan": [[1.255528, -0.076749, -0.178779], [-0.078411, 0.930809, 0.147602], [0.004733, 0.691367, 0.303900]],
}
VISIONS = ["normal", "protan", "deutan", "tritan"]
VISION_NAME = {"normal": "Normal vision", "protan": "Protanopia", "deutan": "Deuteranopia", "tritan": "Tritanopia"}
FLOOR = {"normal": 15.0, "protan": 8.0, "deutan": 8.0, "tritan": 8.0}   # OKLab ΔE ×100
FLOOR_SHAPED = 6.0      # CVD floor when the marks also differ by shape (methods)
FLOOR_RAMP = 8.0        # a ramp step and a categorical colour never share a chart, but must not look the same
ACCENT_HUE = 25.0       # one violet: a categorical colour keeps this many degrees of hue from the accent
BAND = {"light": (0.43, 0.78), "dark": (0.48, 0.70)}
CHROMA = 0.10
MARK = 3.0
CAT = ["d1", "d2", "d3", "d4", "d5", "d6", "d-other"]
MEANING = {"d1": "live", "d2": "req", "d3": "neg", "d4": "import", "d5": "clearnet", "d6": "tor", "d-other": "every other value"}
DIMENSION = {"d1": "method", "d2": "method", "d3": "method", "d4": "method", "d5": "network", "d6": "network", "d-other": "the rest"}
GROUPS = [("methods", ["d1", "d2", "d3", "d4"], True), ("networks", ["d5", "d6", "d-other"], False)]
RAMP = ["q1", "q2", "q3", "q4", "q5"]
STATES = ["ok", "warn", "err", "accent"]


def _s2l(c):
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def _lin(h):
    h = h.strip().lstrip("#")
    return tuple(_s2l(int(h[i:i + 2], 16) / 255) for i in (0, 2, 4))


def luminance(h):
    r, g, b = _lin(h)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    x, y = sorted((luminance(a), luminance(b)), reverse=True)
    return (x + 0.05) / (y + 0.05)


def _oklab(r, g, b):
    l_ = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b) ** (1 / 3)
    m_ = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b) ** (1 / 3)
    s_ = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b) ** (1 / 3)
    return (0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
            1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
            0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_)


def _sim(h, kind):
    r, g, b = _lin(h)
    if kind == "normal":
        return r, g, b
    m = MACHADO[kind]
    return tuple(max(0.0, min(1.0, m[i][0] * r + m[i][1] * g + m[i][2] * b)) for i in range(3))


def delta_e(a, b, kind="normal"):
    return 100 * math.dist(_oklab(*_sim(a, kind)), _oklab(*_sim(b, kind)))


def oklch(h):
    lab = _oklab(*_lin(h))
    return lab[0], math.hypot(lab[1], lab[2]), math.degrees(math.atan2(lab[2], lab[1])) % 360


def _block(css, start):
    i = css.index(start)
    j = css.index("{", i)
    depth, k = 0, j
    while True:
        depth += {"{": 1, "}": -1}.get(css[k], 0)
        if depth == 0:
            return css[j + 1:k]
        k += 1


def _decls(body):
    body = re.sub(r"/\*.*?\*/", "", body, flags=re.S)
    return dict((k, v.strip()) for k, v in re.findall(r"--([a-z0-9-]+)\s*:\s*([^;]+);", body))


def themes():
    css = TOKENS.read_text()
    light = _decls(_block(css, ':root, [data-theme="light"] {'))
    media = _decls(_block(css, ':root:not([data-theme="light"]) {'))
    forced = _decls(_block(css, '\n[data-theme="dark"] {'))
    return {"light": light, "dark": {**light, **forced}}, media == forced


def measure():
    """Every figure of the data palette, per theme. Used by --palette and by the page."""
    out = {}
    th, same = themes()
    for name, t in th.items():
        cols = {k: t[k] for k in CAT}
        rows = []
        for k in CAT:
            L, C, H = oklch(cols[k])
            near = min(((delta_e(cols[k], t[s]), s) for s in STATES))
            ha = oklch(t["accent"])[2]
            rows.append({"token": k, "hex": cols[k], "L": L, "C": C, "H": H, "bg": contrast(cols[k], t["bg"]),
                         "accent_hue": min(abs(H - ha), 360 - abs(H - ha)),
                         "surface": contrast(cols[k], t["surface"]), "state": near,
                         "band": BAND[name][0] <= L <= BAND[name][1] or k == "d-other",
                         "chroma": C >= CHROMA or k == "d-other"})
        mats = {v: [[delta_e(cols[a], cols[b], v) if a != b else None for b in CAT] for a in CAT] for v in VISIONS}

        def worst(pairs, vis):
            return min((mats[vis][CAT.index(a)][CAT.index(b)], a, b) for a, b in pairs)
        adj = [(CAT[i], CAT[i + 1]) for i in range(len(CAT) - 1)]
        allp = [(CAT[i], CAT[j]) for i in range(len(CAT)) for j in range(i + 1, len(CAT))]
        checks = []
        for v in VISIONS:
            w = worst(adj, v)
            checks.append(("adjacent slots", v, w, FLOOR[v]))
        for g, members, shaped in GROUPS:
            pairs = [(members[i], members[j]) for i in range(len(members)) for j in range(i + 1, len(members))]
            for v in VISIONS:
                fl = FLOOR[v] if v == "normal" or not shaped else FLOOR_SHAPED
                checks.append((f"all pairs of the {g}", v, worst(pairs, v), fl))
        for v in VISIONS:
            checks.append(("all 21 pairs (reported)", v, worst(allp, v), None))
        checks.append(("ramp steps vs categorical colours", "normal",
                       min((delta_e(t[q], cols[k]), q, k) for q in RAMP for k in CAT), FLOOR_RAMP))
        ramp = [{"token": q, "hex": t[q], "L": oklch(t[q])[0], "H": oklch(t[q])[2],
                 "surface": contrast(t[q], t["surface"]), "bg": contrast(t[q], t["bg"])} for q in RAMP]
        for r in ramp:
            r["text_token"] = f"{r['token']}-ink"
            r["text"] = contrast(t[r["text_token"]], r["hex"])
        out[name] = {"rows": rows, "mats": mats, "checks": checks, "ramp": ramp, "theme": t}
    out["_same_dark"] = same
    return out


def palette_failures(m):
    fails = []
    if not m["_same_dark"]:
        fails.append("tokens.css: the two dark blocks differ")
    for name in ("light", "dark"):
        for r in m[name]["rows"]:
            if min(r["bg"], r["surface"]) < MARK:
                fails.append(f"{name} --{r['token']}: contrast {min(r['bg'], r['surface']):.2f} < 3")
            if not r["band"]:
                fails.append(f"{name} --{r['token']}: L {r['L']:.3f} outside {BAND[name]}")
            if not r["chroma"]:
                fails.append(f"{name} --{r['token']}: C {r['C']:.3f} < {CHROMA}")
            if r["C"] >= 0.05 and r["accent_hue"] < ACCENT_HUE:
                fails.append(f"{name} --{r['token']}: hue {r['accent_hue']:.0f}° from the accent < {ACCENT_HUE:g}°")
            if r["token"] != "d-other" and r["state"][0] < FLOOR["normal"]:
                fails.append(f"{name} --{r['token']}: ΔE {r['state'][0]:.1f} to --{r['state'][1]} < 15")
        for what, v, (d, a, b), fl in m[name]["checks"]:
            if fl is not None and d < fl:
                fails.append(f"{name} {what} {v}: {a}–{b} ΔE {d:.1f} < {fl:g}")
        ramp = m[name]["ramp"]
        Ls = [r["L"] for r in ramp]
        mono = all(Ls[i] > Ls[i + 1] for i in range(4)) if name == "light" else all(Ls[i] < Ls[i + 1] for i in range(4))
        if not mono:
            fails.append(f"{name} ramp: lightness is not monotone")
        if min(abs(Ls[i] - Ls[i + 1]) for i in range(4)) < 0.06:
            fails.append(f"{name} ramp: two steps closer than ΔL 0.06")
        end = ramp[0]
        if end["surface"] < 2.0:
            fails.append(f"{name} ramp: --q1 at {end['surface']:.2f}:1 on --surface, under 2:1")
        for r in ramp:
            if r["text"] < 4.5:
                fails.append(f"{name} ramp: text on --{r['token']} at {r['text']:.2f}:1 < 4.5")
    return fails


def print_palette():
    m = measure()
    for name in ("light", "dark"):
        t = m[name]
        print(f"\n{name} theme  (bg {t['theme']['bg']}, surface {t['theme']['surface']})")
        print(f"  {'token':8} {'hex':8} {'meaning':18} {'L':>5} {'C':>5} {'H':>4} {'bg':>5} {'surf':>5}  nearest state")
        for r in t["rows"]:
            print(f"  --{r['token']:6} {r['hex']:8} {MEANING[r['token']]:18} {r['L']:5.3f} {r['C']:5.3f} {r['H']:4.0f} "
                  f"{r['bg']:5.2f} {r['surface']:5.2f}  ΔE {r['state'][0]:4.1f} to --{r['state'][1]}  hue {r['accent_hue']:3.0f}° from accent")
        print("  separation (OKLab ΔE ×100):")
        for what, v, (d, a, b), fl in t["checks"]:
            flag = "" if fl is None else ("pass" if d >= fl else "FAIL")
            fls = "" if fl is None else f"floor {fl:g}"
            print(f"    {what:26} {v:7} worst {a}–{b:8} {d:5.1f}  {fls:9} {flag}")
        print("  ramp:")
        for r in t["ramp"]:
            print(f"    --{r['token']} {r['hex']}  L {r['L']:.3f}  on surface {r['surface']:.2f}  on bg {r['bg']:.2f}  "
                  f"text --{r['text_token']} {r['text']:.2f}")
    fails = palette_failures(m)
    print("\n" + ("passes these measured floors" if not fails else "FAIL\n  " + "\n  ".join(fails)))
    return 1 if fails else 0


# =====================================================================================
# formats: one way to write a quantity, a time and a relay (tools/fmt.py)
# =====================================================================================
WIDE_MIN = 720          # the wide form shows from this box width on (charts.css, the container query)
NARROW_MIN = 236        # the smallest box of a narrow form: a column of the specimen at 320 px
WIDE_MAX, NARROW_MAX = 1400, WIDE_MIN - 1


def esc(s):
    return html.escape(str(s), quote=True)


def n(v):
    return fmt.count(v)


def stamp_ms(ts):
    """A stored instant to the millisecond: the form of fmt.stamp with the milliseconds."""
    return fmt.stamp(ts).replace(" UTC", f".{ts.microsecond // 1000:03d} UTC")


def short_relay(url):
    """One cut for every chart and every box: fmt.relay_short at its own length (the narrow forms hold it at 236 px)."""
    return html.unescape(fmt.relay_short(url))


def offset_parts(s):
    """An offset as (number, unit) pairs: +0.612 s, +1 min 36 s. None for the first sighting."""
    if s == 0:
        return None
    if s < 60:
        return [(f"+{s:.3f}", "s")]
    m, sec = divmod(round(s), 60)
    if m < 60:
        return [(f"+{m}", "min")] + ([(str(sec), "s")] if sec else [])
    h, m = divmod(m, 60)
    if h >= 24:
        return [(f"+{h // 24}", "d"), (str(h % 24), "h")]
    return [(f"+{h}", "h"), (str(m), "min")]


def offset_text(s):
    p = offset_parts(s)
    return "first" if p is None else " ".join(f"{a} {b}" for a, b in p)


def delay_parts(s):
    """A delay after created_at as (number, unit) pairs: under 2 s it is "< 2 s", because created_at has whole
    seconds and client clocks differ by seconds (api.md#conventions); then 3.1 s, 2 min 10 s, 9 h 12 min."""
    if s < 2:
        return [("< 2", "s")]
    if s < 60:
        return [(f"{s:.1f}", "s")]
    return [(a.lstrip("+"), b) for a, b in offset_parts(s)]


def delay_text(s):
    return " ".join(f"{a} {b}" for a, b in delay_parts(s))


def delay_svg(s):
    return "".join(qsvg(a, b, "val", lead=(k > 0)) for k, (a, b) in enumerate(delay_parts(s)))


def offset_html(s):
    p = offset_parts(s)
    if p is None:
        return '<span class="unk">first</span>'
    inner = " ".join(f'{a}<span class="unit"> {b}</span>' for a, b in p)
    return f'<span class="q">{inner}</span>'


def offset_svg(s):
    p = offset_parts(s)
    if p is None:
        return span("first", "word ink")
    return "".join(qsvg(a, b, "val", lead=(k > 0)) for k, (a, b) in enumerate(p))


def qsvg(v, unit, vcls="val", lead=False):
    """A quantity in a chart: the digits in mono, the unit in the text face (the same as fmt.quantity)."""
    sp = " " if lead else ""
    return (T("tspan", esc(sp + v), cls=vcls) if vcls else esc(sp + v)) + T("tspan", esc(" " + unit), cls="u")


def pc(f):
    return f"{f * 100:.4f}".rstrip("0").rstrip(".") + "%"


def num(f):
    return f"{f:.2f}".rstrip("0").rstrip(".")


def nice_max(v, ticks=4):
    """The lowest round top >= v with between ticks - 1 and ticks + 1 steps; a tie goes to the count nearest `ticks`."""
    best = None
    for e in range(int(math.floor(math.log10(v))) - 2, int(math.floor(math.log10(v))) + 2):
        for m in (1, 2, 2.5, 4, 5):
            step = m * 10 ** e
            k = math.ceil(v / step - 1e-9)
            if max(2, ticks - 1) <= k <= ticks + 1:
                cand = (round(k * step, 9), abs(k - ticks), step)
                if best is None or cand[:2] < best[:2]:
                    best = cand
    return best[0], best[2]


# The advance of each character of the text face at 400, in thousandths of an em (AtkinsonHyperlegibleNext.woff2).
# The mono face is 0.5 em for every character, rounded up to a whole pixel (measured in Chromium). The drawing uses these widths for plates and gaps, and --check
# uses them to find a text that leaves its figure or meets another one.
_ATK_CHARS = (" !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
              "·–—…’× ")
_ATK_W = [280, 286, 301, 651, 592, 919, 731, 160, 299, 299, 485, 606, 210, 362, 210, 387, 648, 407, 548, 576, 614, 588,
          598, 510, 615, 595, 210, 210, 553, 628, 553, 480, 778, 626, 613, 645, 669, 569, 552, 694, 694, 392, 512, 631,
          541, 824, 693, 714, 592, 724, 614, 592, 558, 690, 593, 856, 623, 575, 607, 317, 387, 344, 552, 372, 243, 525,
          566, 485, 564, 538, 314, 558, 550, 252, 245, 492, 262, 845, 550, 548, 566, 574, 349, 471, 326, 540, 461, 684,
          481, 449, 460, 344, 237, 344, 555, 240, 504, 824, 670, 236, 532, 280]
ATK = dict(zip(_ATK_CHARS, _ATK_W))


def tw(s, size=12, face="text"):
    """The width of a text in px."""
    if face == "mono":                  # 0.5 em, and the browser draws each advance on a whole pixel: 13 px gives 7
        return len(s) * math.ceil(size * 0.5 - 1e-9)
    return sum(ATK.get(c, 600) for c in s) * size / 1000


# =====================================================================================
# words with values in them: `name` is code, and every number, date and time is mono
# =====================================================================================
TOKEN = re.compile(r"`([^`]+)`"
                   r"|(\d{4}-\d{2}-\d{2}(?:[ T]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?Z?)?"
                   r"|(?<![\w.:-])\d{2}-\d{2}(?![\w-])"
                   r"|(?<![\w.:])\d{1,2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?![\w:])"
                   r"|(?<![\w.,])[+−-]?\d[\d,]*(?:\.\d+)?(?![\w]))")


# A value of a closed list that is no English word is code wherever it stands, marked or not.
LIST_WORD = re.compile(r"(?<![\w-])(not_asked|not_provable|restricted_kind|req|neg)(?![\w-])")


def rich_parts(s):
    """(text, kind) pieces: kind is "t" for words, "v" for a value, "c" for code."""
    s = "`".join(LIST_WORD.sub(r"`\1`", part) if n % 2 == 0 else part for n, part in enumerate(s.split("`")))
    out, i = [], 0
    for m in TOKEN.finditer(s):
        if m.start() > i:
            out.append((s[i:m.start()], "t"))
        out.append((m.group(1), "c") if m.group(1) is not None else (m.group(2), "v"))
        i = m.end()
    if i < len(s):
        out.append((s[i:], "t"))
    return out


def rich_html(s):
    """Words with values marked. A time never breaks inside: a date with its time, and the " UTC" after it, are
    one piece (a source line breaks after the date on purpose: asof_html, not this). A dot between two things ends
    a line and never starts one: a no-break space stands in front of it."""
    out, prev_time = [], False
    for t, k in rich_parts(s):
        if k == "t":
            w = esc(t)
            if prev_time and w.startswith(" UTC"):
                w = "&nbsp;UTC" + w[4:]
            out.append(w.replace(" \u00b7", "&nbsp;\u00b7"))
        elif k == "c":
            out.append(f"<code>{esc(t)}</code>")
        else:
            out.append(f'<span class="d nowrap">{esc(t)}</span>' if (" " in t or "-" in t[1:]) else f'<span class="d">{esc(t)}</span>')
        prev_time = k == "v" and ":" in t
    return "".join(out)


def rich_svg(s):
    return "".join(esc(t) if k == "t" else T("tspan", esc(t), cls="v") for t, k in rich_parts(s))


def rich_w(s, size=12):
    return sum(tw(t, size, "text" if k == "t" else "mono") for t, k in rich_parts(s))


def wrap_rich(s, width, size=12):
    """Split words into lines no wider than `width` px."""
    out, cur = [], ""
    for w in s.split(" "):
        cand = f"{cur} {w}" if cur else w
        if cur and rich_w(cand.replace("`", ""), size) > width:
            out.append(cur)
            cur = w
        else:
            cur = cand
    out.append(cur)
    # a backtick pair must not be split over two lines
    fixed, carry = [], ""
    for line in out:
        line = carry + line
        carry = ""
        if line.count("`") % 2:
            k = line.rindex("`")
            line, carry = line[:k], line[k:] + " "
        fixed.append(line.rstrip())
    return [x for x in fixed if x]


# =====================================================================================
# SVG helpers. Positions along x are fractions of the plot (0..1), written as percent;
# the plot box is the SVG content box, its padding holds the labels (overflow is visible).
# =====================================================================================
def attrs(**kw):
    out = []
    for k, v in kw.items():
        if v is None or v is False:
            continue
        k = {"cls": "class", "href": "href"}.get(k, k.rstrip("_").replace("_", "-"))
        out.append(f'{k}="{esc(v)}"')
    return " ".join(out)


def T(name, inner="", **kw):
    a = attrs(**kw)
    return f"<{name}{' ' + a if a else ''}>{inner}</{name}>" if inner != "" or name in ("text", "g", "svg", "tspan", "title", "pattern", "defs", "a") \
        else f"<{name}{' ' + a if a else ''}/>"


def title(s):
    return T("title", esc(s))


def txt(x, y, s, cls, anchor=None, dx=None, raw=False):
    return T("text", s if raw else esc(s), x=x, y=num(y), cls=cls, text_anchor=anchor, dx=dx)


def span(s, cls):
    return T("tspan", esc(s), cls=cls)


def hline(y, x0="0", x1="100%", cls="grid"):
    return T("line", x1=x0, x2=x1, y1=num(y), y2=num(y), cls=cls)


def vline(x, y0, y1, cls="grid"):
    return T("line", x1=x, x2=x, y1=num(y0), y2=num(y1), cls=cls)


def note_lines(x, y, text, width, cls="note", step=16):
    """A note in lines no wider than `width` px; returns (svg, number of lines)."""
    ls = wrap_rich(text, width)
    return "".join(T("text", rich_svg(l), x=x, y=num(y + i * step), cls=cls) for i, l in enumerate(ls)), len(ls)


BOX = [720]      # the width in px of the plot at the smallest box of the form that is being drawn (plot())
PAD_STEP = 4     # the padding of a chart is a class (charts.css: .pl-N, .pr-N), in steps of 4 px
PAD_MAX = (320, 240)     # the widest padding with a class in charts.css: left, right


def up4(v):
    """A padding on the 4 px grid of the system: the next step at or over v."""
    return int(math.ceil(v / PAD_STEP - 1e-9)) * PAD_STEP


def plot(narrow, pl=0, pr=0):
    """Name the plot of the form that is being drawn: its width at the smallest box of the form. geo() works out
    every rule of a mark for this width."""
    BOX[0] = (NARROW_MIN if narrow else WIDE_MIN) - pl - pr
    return BOX[0]


def css_px(expr, W):
    """A length of a chart rect (px, %, calc, min, max, clamp) in px, for a plot W px wide."""
    e = str(expr).replace("calc(", "(")
    e = re.sub(r"(-?[\d.]+)%", lambda m: f"({m.group(1)}*{W}/100)", e)
    e = re.sub(r"(-?[\d.]+)px", r"(\1)", e)
    e = re.sub(r"round\((down|up|nearest),", r"rnd('\1',", e)
    rnd = lambda how, v, st: {"down": math.floor, "up": math.ceil, "nearest": round}[how](v / st + 1e-9 * (how == "down") - 1e-9 * (how == "up")) * st
    return float(eval(e, {"__builtins__": {}, "min": min, "max": max, "clamp": lambda a, b, c: max(a, min(b, c)), "rnd": rnd}))


def geo(x, w):
    """The place and the width of a rect as attributes, from two CSS lengths (px, %, calc, min, max, clamp).
    The product page holds no style attribute (its content security policy is style-src 'self'), and an SVG
    attribute takes a percent or px, never both and never a rule. So a rule such as max(10px, 3%) is worked out
    here for the smallest box of the form (plot()): the side that holds there is written. x: a percent, with its
    px part as a translation. width: a percent, or px; a width with both parts is its share of the smallest plot."""
    P, dl = BOX[0], 0.001
    x0, w0 = css_px(x, P), css_px(w, P)
    ax, aw = round((css_px(x, P + dl) - x0) / dl, 7), round((css_px(w, P + dl) - w0) / dl, 7)
    bx, bw = round(x0 - ax * P, 4), round(w0 - aw * P, 4)
    if aw and bw:                                   # a percent and px: the share at the smallest plot
        aw, bw = max(0.0, w0) / P, 0.0
    out = {"x": pc(ax) if ax else num(bx), "width": pc(max(0.0, aw)) if aw else num(max(0.0, bw))}
    if ax and bx:
        out["transform"] = f"translate({num(bx)} 0)"
    return out


def rect(x, w, y, h, cls, inner="", fill=None, share=False):
    """A rect from two CSS lengths: geo() makes them attributes. The class is the last attribute but the fill.
    share: the place and the width are both their share of the smallest plot, so the row grows as one piece and
    no part of it can fall under its least width in a wider box (the short spans of a coverage row)."""
    g = geo(x, w)
    if share:
        g = {"x": pc(css_px(x, BOX[0]) / BOX[0]), "width": pc(max(0.0, css_px(w, BOX[0])) / BOX[0])}
    return T("rect", inner, x=g["x"], y=num(y), width=g["width"], height=num(h), transform=g.get("transform"), cls=cls, fill=fill)


def hrect(x0, x1, y, h, cls, fill=None):
    """A rect between two x positions, each (fraction, px)."""
    (f0, p0), (f1, p1) = x0, x1
    return rect(f"calc({pc(f0)} + {num(p0)}px)", f"max(0px, calc({pc(f1 - f0)} + {num(p1 - p0)}px))", y, h, cls, "", fill)


def rule(x0, x1, y, cls):
    """A 1 px rule between two x positions, each (fraction, px), exact at every width: a line takes each end as its
    own attribute. The left end is px from the left edge of the plot, or both ends carry the same px. A right end
    with px after a percent is one more piece, a rect of that many px."""
    (f0, p0), (f1, p1) = x0, x1
    yy = num(y + .5)
    if f0 == 0:
        more = T("rect", "", x=pc(f1), y=num(y), width=num(p1), height="1", cls=cls + "-r") if p1 > 0 else ""
        if p1 < 0:
            raise ValueError("rule(): the right end cannot stop px before a percent; cover the rest with a plate")
        return T("line", x1=num(p0), x2=pc(f1), y1=yy, y2=yy, cls=cls) + more
    if p0 != p1:
        raise ValueError("rule(): two ends with a percent carry the same px")
    return T("line", x1=pc(f0), x2=pc(f1), y1=yy, y2=yy, transform=f"translate({num(p0)} 0)" if p0 else None, cls=cls)


def xat(x, dx):
    """The x of a mark at `x` (a percent or px) moved by dx px: (x attribute, transform attribute or None)."""
    if str(x).endswith("%"):
        return x, (f"translate({num(dx)} 0)" if dx else None)
    return num(float(x) + dx), None


def plated(x, y, s, cls="note", anchor=None, dx=0, pad=4):
    """Words on a solid ground: a rect in the chart ground colour, the text box and `pad` px, behind the text."""
    w = rich_w(s) + 2 * pad
    left = {"end": -w + pad, "middle": -w / 2}.get(anchor, -pad) + dx
    xx, tr = xat(x, left)
    plate = T("rect", "", x=xx, y=num(y - 12), width=num(w), height="17", transform=tr, cls="plate")
    return plate + T("text", rich_svg(s), x=x, y=num(y), cls=cls, text_anchor=anchor, dx=num(dx) if dx else None)


def ground(x, left, width, y, size=12):
    """A rect of the chart ground behind a text whose baseline is y: `left` px from x, `width` px wide. Drawn after
    the grid and before the text, so a grid line stops for the words."""
    xx, tr = xat(x, left)
    return T("rect", "", x=xx, y=num(y - size), width=num(width), height=num(size + 5), transform=tr, cls="plate")


def spread(ys, gap, lo=-1e9, hi=1e9):
    """The collision step: move label positions apart until each pair is at least `gap` px apart, inside lo..hi."""
    order = sorted(range(len(ys)), key=lambda k: ys[k])
    v = [ys[k] for k in order]
    for k in range(1, len(v)):
        v[k] = max(v[k], v[k - 1] + gap)
    if v and v[-1] > hi:
        v[-1] = hi
        for k in range(len(v) - 2, -1, -1):
            v[k] = min(v[k], v[k + 1] - gap)
    if v and v[0] < lo:
        v[0] = lo
        for k in range(1, len(v)):
            v[k] = max(v[k], v[k - 1] + gap)
    out = [0.0] * len(ys)
    for k, i in enumerate(order):
        out[i] = v[k]
    return out


def at(x, y, inner, cls=None, tip=None, dx=0):
    """Draw `inner` around the point (x, y): x is a percent, y is px, dx moves it in px. Shapes use local px."""
    if dx:
        inner = f'<g transform="translate({num(dx)} 0)">{inner}</g>'
    return T("svg", (title(tip) if tip else "") + inner, x=x, y=num(y), width="1", height="1", overflow="visible", cls=cls)


def span_rect(f0, f1, y, h, cls, inset=(0, 0), fill=None, tip=None, minw=0):
    """A rectangle from fraction f0 to f1 of the plot, with px insets on its two sides. minw: at least so many px,
    centred on its time (a short span that would vanish). An inset of a filled part of 1 px or more is exact at every
    width: the part is drawn from f0 to f1, and a rect of the chart ground covers the inset at each end (an attribute
    cannot take a percent less some px). A smaller inset, and the inset of an outline, is worked out by geo()."""
    l, r = inset
    inner = title(tip) if tip else ""
    if minw:
        mid, half = pc((f0 + f1) / 2), pc((f1 - f0) / 2)
        return rect(f"calc({mid} - max({num(minw / 2)}px, {half}))", f"max({num(minw)}px, calc(2 * {half}))", y, h, cls, inner, fill)
    filled = cls.split()[0] in ("cell-full", "hatchbox", "bar", "band", "cell-halffill", "w-ok", "w-err", "w-unk")
    if filled and (l >= 1 or r >= 1) and (f1 - f0) * BOX[0] > l + r:
        out = T("rect", inner, x=pc(f0), y=num(y), width=pc(f1 - f0), height=num(h), cls=cls, fill=fill)
        if l:
            out += T("rect", "", x=pc(f0), y=num(y), width=num(l), height=num(h), cls="plate")
        if r:
            out += T("rect", "", x=pc(f1), y=num(y), width=num(r), height=num(h), transform=f"translate({num(-r)} 0)", cls="plate")
        return out
    return rect(f"calc({pc(f0)} + {num(l)}px)", f"max(0px, calc({pc(f1 - f0)} - {num(l + r)}px))", y, h, cls, inner, fill)


def start_rect(f0, f1, y, h, cls, minw, fill=None, tip=None):
    """A short span that starts at its time and is at least minw px wide; at the end of the plot it ends there, and
    when less than minw px would be left after it before the end, it runs to the end (no sliver after it)."""
    x, w = f"min({pc(f0)}, calc(100% - {num(minw)}px))", f"max({num(minw)}px, {pc(f1 - f0)})"     # it stays in the plot
    rem = f"calc(100% - {x} - {w})"
    return rect(x, f"calc({w} + clamp(0px, calc(({num(minw)}px - {rem}) * 1000), {rem}))", y, h, cls, title(tip) if tip else "", fill, share=True)


def pattern(uid):
    """The hatch of the charts: the tile of --hatch in tokens.css (6 x 6 px, a 1 px line of --line-strong at 135
    degrees), in user space, so the lines run through every hatched shape of one chart."""
    return (f'<defs><pattern id="pat-{uid}" width="6" height="6" patternUnits="userSpaceOnUse">'
            f'<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>')


def hatch(uid):
    return f"url(#pat-{uid})"


COLUMN = 48          # the widest that a column gets, px: a few of them over a whole page are blocks


def own_width(n, wide, pad=(0, 0)):
    """The widest that a chart of n columns gets, each `wide` of its period: room for the names of two periods at least."""
    return max(math.ceil(sum(pad) + COLUMN / wide * n), 144)


def svg(inner, h, pad=(0, 0), cls="", label="", uid="", above="", below="", most=None):
    """The SVG of one form, with the words over it (above) and under it (below) as HTML, so that they wrap. The
    padding that holds the labels is two classes of charts.css (pl-N, pr-N: N px, in steps of 4). `most`: the widest
    that it gets, in px; none: as wide as its box."""
    pl, pr = pad
    if pl % PAD_STEP or pr % PAD_STEP or pl > PAD_MAX[0] or pr > PAD_MAX[1]:
        raise ValueError(f"chart {cls!r}: the padding {pad} has no class in charts.css: steps of {PAD_STEP} px up to {PAD_MAX} px (up4())")
    pads = (f" pl-{pl}" if pl else "") + (f" pr-{pr}" if pr else "")
    s = (f'<svg class="ch {cls}{pads}" width="{most or "100%"}" height="{num(h)}"' +
         f' role="{"group" if "<a " in inner else "img"}" aria-label="{esc(label)}">' + pattern(uid) + inner + "</svg>")
    return (f'<p class="chart-y">{above}</p>' if above else "") + s + (f'<p class="chart-x">{below}</p>' if below else "")


SHAPE = {    # the four methods, filled, of about one area (78.5, 81, 76.9 and 77.7 px²)
    "live": '<circle r="5" class="mk"/>',
    "req": '<rect x="-4.5" y="-4.5" width="9" height="9" class="mk"/>',
    "neg": '<path d="M0 -6.2L6.2 0 0 6.2-6.2 0Z" class="mk"/>',
    "import": '<path d="M0 -7.73L6.7 3.87H-6.7Z" class="mk"/>',
}


def lens(state, dx=0, plate=False):
    """The lens of a state (signs.STATE_FORM) as the sign of the page's sheet, 12 px, centred on (dx, 0).
    plate: a square of the chart ground under it, from 1 px before the lens to its right edge, so the lens never
    stands on a band and no sliver of band shows between the lens and what follows the band end."""
    form = signs.STATE_FORM[state]
    sq = T("rect", "", x=num(dx - 7), y="-7", width="13", height="14", cls="plate") if plate else ""
    return sq + signs.chart_use(form, dx, 0, 12, f"lens st-{state}")


def tick_anchor(f, label, plot_min, left_room=0, right_room=0):
    """The anchor of a tick label that keeps it inside its figure at the smallest box of the form."""
    half = tw(label, 12, "mono") / 2
    if f * plot_min + left_room < half:
        return "start"
    if (1 - f) * plot_min + right_room < half:
        return "end"
    return "middle"


def axis_time(ticks, y, cls="tick"):
    """ticks: (fraction, label, anchor[, sub]). A label may have a second line (after a newline)."""
    out = []
    for t in ticks:
        f, lab, anchor = t[:3]
        sub = len(t) > 3 and t[3]
        out.append(vline(pc(f), y, y + 4, "axis"))
        lines_ = lab.split("\n")
        out.append(T("text", tick_svg(lines_[0]), x=pc(f), y=num(y + 16), cls=cls + (" sub" if sub else ""), text_anchor=None if anchor == "start" else anchor))
        if len(lines_) > 1:
            out.append(txt(pc(f), y + 30, lines_[1], cls + " sub", None if anchor == "start" else anchor))
    return "".join(out)


UNIT_RE = re.compile(r"^([+\-]?[\d.,]+) (ms|s|min|h|d|%|M)$")


def tick_svg(label):
    """A tick label: the number in mono, a unit in the text face."""
    if label.startswith("< "):                 # "< 2 s": the sign, then the quantity
        return esc("< ") + tick_svg(label[2:])
    m = UNIT_RE.match(label)
    return qsvg(m.group(1), m.group(2), None) if m else esc(label)


def table(head, rows, num_cols=(), caption=None, cls="tbl dense"):
    th = "".join(f'<th{" class=\"num\"" if i in num_cols else ""}>{h}</th>' for i, h in enumerate(head))
    body = []
    for r in rows:
        if isinstance(r, dict):                 # a period with no value: the key, then one hatched cell with its words
            words = f'<span class="state unknown w">{signs.state_sign("unknown")}{r["words"]}</span>'
            body.append(f'<tr class="unrec"><td>{r["key"]}</td><td colspan="{len(head) - 1}" class="hatch">'
                        f'<span class="on-hatch">{words}</span></td></tr>')
            continue
        tds = []
        for i, c in enumerate(r):
            if isinstance(c, tuple):            # (html, class)
                tds.append(f'<td class="{c[1]}">{c[0]}</td>')
            else:
                tds.append(f'<td{" class=\"num\"" if i in num_cols else ""}>{c}</td>')
        body.append("<tr>" + "".join(tds) + "</tr>")
    cap = f"<caption>{caption}</caption>" if caption else ""
    return f'<div class="scroll-x" tabindex="0"><table class="{cls}">{cap}<thead><tr>{th}</tr></thead><tbody>{"".join(body)}</tbody></table></div>'


def state_html(state, word, value=True):
    """A lens and a word. value=True: a stored value of a closed list (mono); False: a free phrase (.w)."""
    return f'<span class="state {state}{"" if value else " w"}">{signs.state_sign(state)}{esc(word)}</span>'


def q(v, unit):
    return fmt.quantity(v, unit)


# =====================================================================================
# form 1: the arrival strip (the provenance of one event)
# =====================================================================================
TAU = 0.1        # the scale is log10(1 + t / 0.1 s): linear near 0, logarithmic from about 1 s
ENDS = [(1, "1 s"), (10, "10 s"), (60, "1 min"), (120, "2 min"), (300, "5 min"), (600, "10 min"), (1800, "30 min"),
        (3600, "1 h"), (6 * 3600, "6 h"), (86400, "1 d"), (7 * 86400, "7 d"), (30 * 86400, "30 d")]
LOG_TICKS = [(0, "0"), (0.1, "0.1 s"), (1, "1 s"), (10, "10 s"), (60, "1 min"), (600, "10 min"), (3600, "1 h"),
             (86400, "1 d"), (7 * 86400, "7 d")]
COV_STATE = {"served": "ok", "announced": "open", "absent": "none", "unknown": "unknown"}
# the timeline of the event page (web.md#event): time after created_at, ticks at 1 s, 1 min, 1 h, 1 d, live only
CREATED_TICKS = [(0, "0"), (1, "1 s"), (60, "1 min"), (3600, "1 h"), (86400, "1 d")]


def symlog(s):
    return math.log10(1 + s / TAU)


def relay_href(relay):
    """The page of a relay: /relays/wss/HOST or /relays/ws/HOST."""
    if relay.startswith("ws://"):
        return "/relays/ws/" + relay[5:]
    return "/relays/wss/" + relay.split("://")[-1]


def row_open(uid, relay, d, y, h, PL, PR, lab_y, lab, edge=False):
    """The start of one row: its id (the URL can name it: :target), the violet band of a selected row, and the
    relay name as a link with its focus ring. edge (the narrow form): the name starts at the left edge of the
    chart, as every other line of the page; the band and its bar start 8 px before it."""
    cls = "row" + (" is-sel" if d.get("sel") == relay else "") + (" kf" if d.get("focus") == relay else "")
    rid = f"{uid}-{re.sub(r'[^a-z0-9.-]', '-', relay.split('://')[-1])[:40]}"
    x0, lx = (-PL - 8, -PL) if edge else (-PL, -PL + 6)
    # the band runs from x0 px to the right edge of the box, 100 % and PR px: two rects, each with one kind of length
    band = (T("rect", "", x=num(x0), y=num(y), width="100%", height=num(h), cls="rowband")
            + T("rect", "", x="100%", y=num(y), width=num(PR - x0), height=num(h), transform=f"translate({num(x0)} 0)", cls="rowband")
            + T("rect", "", x=num(x0), y=num(y), width="2", height=num(h), cls="rowbar"))
    ring = T("rect", "", x=num(lx - 4), y=num(lab_y - 15), width=num(tw(lab, 13, 'mono') + 8), height="21", rx="2", cls="lfocus")
    link = (f'<a href="{esc(relay_href(relay))}">{ring}'
            + T("text", title(relay) + esc(lab), x=num(lx), y=num(lab_y), cls="lab") + "</a>")
    return f'<g class="{cls}" id="{esc(rid)}">' + band + link


def arrival_scale(rows, extra=0, fixed=None):
    top = max([r[3] for r in rows if r[3] is not None] + [extra, 0.0])
    if fixed:                                       # fixed ticks: the last one ends the axis
        end, end_lab = fixed[-1]
        span_ = symlog(end)
        ticks = list(fixed)
    else:
        end, end_lab = next(e for e in ENDS if e[0] >= top * 1.15)
        span_ = symlog(end)
        ticks = [(s, lab) for s, lab in LOG_TICKS if s < end and symlog(end) - symlog(s) > 0.12 * span_] + [(end, end_lab)]
    minors = []
    for dec in (0.1, 1, 10, 100, 1000, 10000, 100000):
        for k in range(2, 10):
            s = dec * k
            if s < end:
                minors.append(symlog(s) / span_)
    return (lambda s: symlog(s) / span_), ticks, minors


def method_key():
    """The key of the four method shapes, under an arrival strip."""
    out = []
    for m in ("live", "req", "neg", "import"):
        out.append(f'<span class="kp"><svg class="ch ch-key" width="14" height="14" aria-hidden="true">'
                   f'<g transform="translate(7 7.5)" class="c-{m}">{SHAPE[m]}</g></svg><code>{m}</code></span>')
    return '<p class="chart-key key-after">' + "".join(out) + "</p>"


def arrival_state(d, uid, narrow):
    """An arrival chart that cannot draw sightings: it says why, and draws nothing that could read as absence."""
    k = d["state"]
    if k == "error":
        return ('<div class="notice err ch-state">' + signs.use("mark-err", "mark err") + '<span class="sr">Error: </span><div><p><b>The engine does not answer.</b> '
                'ClickHouse at <code>http://clickhouse:8123</code> refused the connection at <span class="d">09:14:03</span> UTC.</p>'
                '<p>No sighting is drawn: an empty strip would read as "no relay had it". Ways forward: <code>bigbrotr doctor</code></p></div></div>')
    msg, words = {"index": ("Cannot say now.", "The id index is being rebuilt: 62 %. No sighting is drawn until it is complete."),
                  "empty": ("No relay collected yet.", "The first census round has not ended, so BigBrotr has not looked at any relay.")}[k]
    field = f'<div class="ch-field hatch"><div class="ch-msg"><b>{esc(msg)}</b><span>{rich_html(words)}</span></div></div>'
    axis = svg(hline(0.5, "0", "100%", "axis"), 4, (0, 0), "ch-arrival" + (" n" if narrow else ""), msg, uid,
               below="time since the first sighting, log scale")
    return field + axis


def lt2_ticks(ticks, fa, band, pmin, pl, pr):
    """D-21: every sighting under 2 s stands in the middle of one stretch; the axis names it "< 2 s" there, and the
    ticks inside it (0, 1 s) are left out: no finer place exists."""
    out = [(band / 2, "< 2 s", "middle")]
    return out + [(fa(s), lab, tick_anchor(fa(s), lab, pmin, pl, pr)) for s, lab in ticks if s >= 2]


def arrival(d, uid, narrow):
    if d.get("state"):
        return arrival_state(d, uid, narrow)
    rows = d["rows"]
    unrec = d.get("unrecorded")                     # (from s, to s, words): a time with no provenance, hatched over every row
    f, ticks, minors = arrival_scale(rows, unrec[1] if unrec else 0, CREATED_TICKS if d.get("presence") else None)
    lt2 = bool(d.get("presence"))
    fa = f                          # the axis: ticks and grid at their own place
    if lt2:                         # D-21: created_at has whole seconds, so the first two seconds are one value: every
        f0 = f                      # sighting under 2 s stands in the middle of one band "< 2 s", never at a finer place,
        band = f0(2.0)              # and never where a sighting of 2.0 s stands (the band end)
        f = lambda s: f0(s) if s >= 2.0 else band / 2   # noqa: E731
    o_svg, o_text, o_parts = (delay_svg, delay_text, delay_parts) if d.get("presence") else (offset_svg, offset_text, offset_parts)
    origin = d.get("origin", "first")
    t_origin = d["first_seen"] if origin == "first" else d["created_at"]
    axis_words = (f"time since the first sighting, {stamp_ms(t_origin)}, log scale" if origin == "first"
                  else f"time after `created_at`, {t_origin:%Y-%m-%d %H:%M:%S} UTC, log scale")
    out = []
    if not narrow:
        labels = [short_relay(r[0]) if r[1] != "more" else r[0] for r in rows]
        PL = up4(int(max(tw(s, 13, "mono") for s in labels)) + 28)
        PR = 132
        plot(False, PL, PR)
        RH, TOP = 30, 6
        H = TOP + RH * len(rows) + 26
        base = TOP + RH * len(rows) + 4
        if lt2:                     # the end of "< 2 s": one grid line; the axis names the stretch before it
            out.append(vline(pc(band), TOP, base, "grid"))
        for s, lab in ticks:
            if lt2 and s < 2:           # no finer place under 2 s: no grid line inside the stretch
                continue
            out.append(vline(pc(fa(s)), TOP, base, "grid"))
        for i, (relay, cov, method, off, note) in enumerate(rows):
            yc = TOP + i * RH + RH // 2                 # the row centre, a whole pixel: a lens box starts on a pixel
            yl = yc + .5                                # a 1 px line on a pixel row
            if cov == "more":                           # the rows that are cut: one line that counts them
                out.append(T("text", esc(relay), x=num(-PL + 6), y=num(yc + 4.5), cls="word lab-more"))
                out.append(plated("0%", yc + 4.5, note, "note", None, dx=8))     # on a ground: a grid line stops for it
                continue
            out.append(row_open(uid + "w", relay, d, TOP + i * RH, RH, PL, PR, yc + 4.5, labels[i]))
            if unrec:                                   # the time with no provenance, hatched on the strip of every row
                out.append(span_rect(f(unrec[0]), f(unrec[1]), yc - 8, 16, "hatchbox", (0, 0), hatch(uid), unrec[2]))
            if cov in ("served", "announced") or (cov == "absent" and off is not None):
                x = f(off)
                when = d["first_seen"] if origin == "first" else d["created_at"]
                tip = f"{relay} · {method} · first seen {stamp_ms(when + timedelta(seconds=off))} · {o_text(off)}"
                out.append(hline(yl, "0", "100%", "track"))
                out.append(rule((0, 0), (x, 0), yc, "lead"))
                if note:                                # the lead line stops 6 px before the words and starts 6 px after them:
                    out.append(plated(pc(x), yc + 4, note, "note", "end", dx=-12, pad=6))     # their ground covers it
                out.append(at(pc(x), yl, SHAPE[method], f"c-{method}", tip))
                out.append(T("text", o_svg(off), x="100%", y=num(yc + 4.5), dx=num(PR - 46), text_anchor="end"))
                out.append(txt("100%", yc + 4.5, method, "meth", None, dx=num(PR - 38)))
            elif cov == "absent":                       # the track starts after the words: nothing runs through them
                w = rich_w(note)
                out.append(rule((0, 8 + w + 6), (1, 0), yc, "track"))
                out.append(plated("0", yc + 4, note, "note", None, dx=8))     # words on a ground: the grid stops for them
                out.append(at("100%", yc, lens("none", 24), None, f"{relay} · absent: a req session ended ok over created_at"))
                out.append(T("text", esc("absent"), x="100%", y=num(yc + 4.5), dx="34", cls="val"))
            else:                                       # the hatch starts after the words: no plate, no edge of hatch
                out.append(T("rect", "", x="0", y=num(yc - 8), width="100%", height="16", cls="hatchbox", fill=hatch(uid)))
                out.append(plated("0", yc + 4, note, "note", None, dx=8, pad=8))     # the ground ends 8 px after the words
                out.append(at("100%", yc, lens("unknown", 24), None, f"{relay} · unknown · {note.replace('`', '')}"))
                out.append(T("text", esc("unknown"), x="100%", y=num(yc + 4.5), dx="34", cls="val"))
            out.append("</g>")
        if unrec:                                       # its words on a solid ground, once, on the strip of the first row
            a, b, words = unrec
            out.append(plated(pc(f(a)), TOP + RH // 2 + 4, words, "note", None, dx=8, pad=8))   # the ground starts with the hatch
        out.append(hline(base + .5, "0", "100%", "axis"))
        for mf in minors:
            if lt2 and mf < band:
                continue
            out.append(vline(pc(mf), base + .5, base + 3.5, "axis minor"))
        pmin = WIDE_MIN - PL - PR
        out.append(axis_time(lt2_ticks(ticks, fa, band, pmin, PL, PR) if lt2 else
                             [(fa(s), lab, tick_anchor(fa(s), lab, pmin, PL, PR)) for s, lab in ticks], base + .5))
        return svg("".join(out), H, (PL, PR), "ch-arrival", "Arrival strip: when each relay first had the event", uid,
                   below=rich_html(axis_words))
    # narrow: the relay and the figures on one line, the strip under them. The plot keeps M px at both ends, so a
    # mark at 0 or at the end is whole; the names, the notes, the tracks and the figures use the whole box.
    M = 8
    plot(True, M, M)
    RH, TOP = 40, 4
    y = TOP
    tk = [(s, lab) for s, lab in ticks if lab not in ("0.1 s",)]
    WN = NARROW_MIN - 4                                 # notes wrap to the smallest box
    L, R = f"{-M}", "100%"
    body = []

    def track(yy, cls="track"):
        return rule((0, -M), (1, M), yy, cls)
    def fig_w(off, method):
        w = sum(tw(a, 12, "mono") + tw(" " + b, 12, "text") for a, b in (o_parts(off) or [])) + tw("  " + method, 12, "mono")
        return w + (tw("first", 12, "text") if not o_parts(off) else tw(" ", 12, "mono") * (len(o_parts(off)) - 1))

    # one row height for the whole chart: when one name and its figures do not fit side by side at 236 px,
    # every row puts its figures under the name, so the dots stand at one rhythm
    two = any(tw(short_relay(rl), 13, "mono") + 12 + fig_w(of, me) > NARROW_MIN
              for rl, cv, me, of, _ in rows if cv in ("served", "announced") or (cv == "absent" and of is not None))
    for i, (relay, cov, method, off, note) in enumerate(rows):
        lab = short_relay(relay)
        ys = y + 27
        if cov == "more":
            t, k = note_lines(L, y + 14, f"{relay}: {note}", WN)
            body.append(t)
            y += 16 * k + 10
            continue
        k_note = len(wrap_rich(note, WN)) if note else 0
        row_h = RH + (k_note * 16 + 6 if note else 0)
        fy = y + 13                         # the figures stand beside the name; under it when both do not fit at 236 px
        if cov in ("served", "announced") or (cov == "absent" and off is not None):
            if two:
                fy, ys, row_h = y + 31, ys + 18, row_h + 18
        body.append(row_open(uid + "n", relay, d, y, row_h, M, M, y + 13, lab, edge=True))
        if unrec:
            body.append(span_rect(f(unrec[0]), f(unrec[1]), ys - 6, 12, "hatchbox", (0, 0), hatch(uid), unrec[2]))
        if cov in ("served", "announced") or (cov == "absent" and off is not None):
            x = f(off)
            body.append(T("text", o_svg(off) + span("  " + method, "meth"), x=R, dx=str(M), y=num(fy), text_anchor="end"))
            body.append(track(ys))
            body.append(rule((0, -M), (x, 0), ys, "lead"))      # from the left edge, as the name over it
            body.append(at(pc(x), ys + .5, SHAPE[method], f"c-{method}", f"{relay} · {method} · {o_text(off)}"))
        elif cov == "absent":
            body.append(T("text", esc("absent"), x=R, dx=str(M), y=num(y + 13), text_anchor="end", cls="val"))
            body.append(at(R, y + 9, lens("none", M - tw("absent", 12, "mono") - 10)))
            body.append(track(ys))
        else:
            body.append(T("text", esc("unknown"), x=R, dx=str(M), y=num(y + 13), text_anchor="end", cls="val"))
            body.append(at(R, y + 9, lens("unknown", M - tw("unknown", 12, "mono") - 10)))
            for hx, hw in ((num(-M), num(M)), ("0", "100%"), ("100%", num(M))):      # the whole box: three rects, one kind of length each
                body.append(T("rect", "", x=hx, y=num(ys - 6), width=hw, height="12", cls="hatchbox", fill=hatch(uid)))
        if note:                       # the note sits right under its strip; more room before the next row
            t, _ = note_lines(L, ys + 21, note, WN)
            body.append(t)
        body.append("</g>")
        y += row_h
    if unrec:
        a, b, words = unrec
        t, k = note_lines(L, y + 12, "hatched, " + words, WN)
        body.append(t)
        y += 16 * k + 6
    base = y + 2
    body.append(track(base, "lead"))     # the axis, over the whole box
    if lt2:
        body.append(vline(pc(band), base + .5, base + 4.5, "axis"))
    body.append(axis_time(lt2_ticks(tk, fa, band, NARROW_MIN - 2 * M, M, M) if lt2 else
                          [(fa(s), lab, tick_anchor(fa(s), lab, NARROW_MIN - 2 * M, M, M)) for s, lab in tk], base + .5))
    return svg("".join(body), base + 22, (M, M), "ch-arrival n", "Arrival strip", uid,
               below=rich_html(axis_words.split(", ")[0] + ", log scale"))


def arrival_parts(d):
    if d.get("state"):
        return {"caption": d.get("caption", "")}
    origin = d["first_seen"] if d.get("origin", "first") == "first" else d["created_at"]
    if d.get("presence"):                         # the event page: live sightings after created_at, with presence words
        rows = [[(host_cell(relay), "wrap"), (state_html(COV_STATE[cov], cov), "w"), method,
                 f"{origin + timedelta(seconds=off):%Y-%m-%d %H:%M:%S.%f}"[:23], esc(delay_text(off))]
                for relay, cov, method, off, note in d["rows"]]
        return {"table": table(["Relay", "Presence", "Method", 'First seen <span class="unit">(UTC)</span>', "After its date"], rows, num_cols=(4,)),
                "caption": d.get("caption", ""), "key_after": ""}
    rows = []
    for relay, cov, method, off, note in d["rows"]:
        if cov == "more":
            rows.append([(esc(relay), "w"), ("–", "w"), "–", "–", "–", ("–", "w"), (rich_html(note), "w muted")])
            continue
        reason = f"<code>{esc(note.split(':')[0])}</code>" if cov == "unknown" else "–"
        rows.append([(host_cell(relay), "wrap"), (state_html(COV_STATE[cov], cov), "w"), method or "–",
                     stamp_ms(origin + timedelta(seconds=off)) if off is not None else "–",
                     offset_html(off) if off is not None else "–", (reason, "w"), (rich_html(note or ""), "w muted")])
    cap = d.get("caption") or (
        f"Event created_at {fmt.stamp(d['created_at'])}; first sighting {stamp_ms(d['first_seen'])}. The axis starts at 0, the first "
        "sighting: the scale `log10(1 + t / 0.1 s)` is defined at 0, so 0 has a place on it. The table holds every time.")
    return {"table": table(["Relay", "Presence", "Method", "First seen", "Offset", "Reason", "Note"], rows, num_cols=(4,)),
            "caption": cap, "key_after": method_key()}


# =====================================================================================
# form 4: the health of one relay (checks per day, round trip time)
# =====================================================================================
def day_form(c):
    known = c["ok"] + c["fail"]
    if c["skip"] and not known:
        return "skip"
    if known == 0:
        return "dots"
    if c["fail"] == 0:
        return "full"
    if c["ok"] == 0:
        return "ring"
    return "half"


CH = 12       # a cell of a problem and of the hatch is 12 px high
OKPAD = 2     # an ok cell is 8 px high, centred: ok is quiet, a problem stands out


def cell_tip(day, c):
    unk = c["unknown"] - c.get("noround", 0)
    if c.get("noround") and not (c["ok"] or c["fail"] or c["skip"] or unk):
        return f"{day:%Y-%m-%d} · {c['why']}"
    return (f"{day:%Y-%m-%d} · ok {c['ok']} · fail {c['fail']} · skip {c['skip']} · unknown {unk}"
            + (f" · {c['why']}" if c.get("why") else f" · reason {c['reason']}" if c["reason"] else ""))


UNK_H = 6        # the unknown rounds of a day are drawn at least 6 px high, so the hatch shows
HATCH_MIN = 10   # a hatched run is at least 10 px wide (two strokes of the 6 px tile), or it is not drawn


CELL_MIN = 6     # a part of a day cell beside a hatched run is at least 6 px wide, or the hatch takes it


def cell_row(uid, days, cells, y, plot_min, dropped=None, widened=None):
    """One check: one cell per day in its lens form, and the hatch drawn once per run of unknown time, in place.
    When a day cell at the smallest box of the form holds HATCH_MIN px (the wide form): a run inside one day is
    HATCH_MIN px wide at least, inside its day less its gaps, and a part of the cell beside it under CELL_MIN px is
    hatched too. When it does not (the narrow form), a cell is whole or it is not drawn: a run inside one day is not
    drawn (it goes into `dropped`), a run that starts or ends inside a day takes the whole day (it goes into
    `widened`), and the cell of today is whole. Both lists hold (from, to, tip) in days from the first day, so the
    words of the chart can carry them; the cell title always says the counts."""
    nd = len(days)
    BOX[0] = plot_min
    cell_px = plot_min / nd
    fits = cell_px - 2 >= HATCH_MIN
    runs = []
    for i, c in enumerate(cells):
        tip = cell_tip(days[i], c)
        if day_form(c) in ("dots", "skip"):
            runs.append([i, i + c.get("until", 24) / 24, tip])
        elif day_form(c) == "full":
            runs += [[i + a / 24, i + b / 24, tip] for a, b in c["spans"]]
    merged = []
    for a, b, tip in sorted(runs):
        if merged and a <= merged[-1][1] + 1e-9:
            merged[-1][1] = max(merged[-1][1], b)
            merged[-1][2] = merged[-1][2] if tip == merged[-1][2] else merged[-1][2].split(" · ")[0] + " … " + tip
        else:
            merged.append([a, b, tip])

    def whole(v):
        return abs(v - round(v)) < 1e-9

    def short(r):
        return (r[1] - r[0]) * cell_px < HATCH_MIN and not (whole(r[0]) and whole(r[1]))
    gone = [r for r in merged if short(r) and not fits]
    if dropped is not None:
        dropped += [tuple(r) for r in gone]
    merged = [r for r in merged if r not in gone]
    if not fits:                        # a run that starts or ends inside a day takes the whole day
        for r in merged:
            a, b = math.floor(r[0] + 1e-9), math.ceil(r[1] - 1e-9)
            if (a, b) != (r[0], r[1]):
                now_end = abs(r[1] - (nd - 1 + cells[-1].get("until", 24) / 24)) < 1e-9   # today ends at now: not a part
                if widened is not None and not (now_end and whole(r[0])):
                    widened.append((r[0], b if now_end else r[1], r[2]))
                r[0], r[1] = a, b
    covered = {i for r in merged for i in range(nd) if r[0] - 1e-9 <= i and i + 1 <= r[1] + 1e-9}
    # A short run of the wide form: a plate and the hatch over the cell of its day, HATCH_MIN px at least. The cell is
    # drawn whole under it. The box is centred on the time of the run; where less than CELL_MIN px of the cell would
    # show beside it, the box starts or ends at the edge of the cell; with both, it is the cell. Each box is px wide
    # at a percent (the time, or the edge of the cell), so a part of the cell beside it only grows in a wider box.
    boxes = []
    for r in [r for r in merged if short(r)]:
        day = math.floor(r[0] + 1e-9)
        until = cells[day].get("until", 24)
        d0, d1 = day / nd, (day + until / 24) / nd
        gl, gr = 1, (1 if until == 24 else 0)                       # the gaps of the cell
        lo, hi = d0 * plot_min + gl, d1 * plot_min - gr
        mid = (r[0] + r[1]) / 2 / nd
        w = max(HATCH_MIN, (r[1] - r[0]) / nd * plot_min)
        x = max(lo, min(mid * plot_min - w / 2, hi - w))
        left, right = x - lo < CELL_MIN, hi - x - w < CELL_MIN
        if left and right and hi - lo >= w:
            box = (d0, d1, None, (gl, gr))                          # the cell
        elif left:
            box = (d0, None, max(w, x + w - lo), gl)                # from the left edge of the cell
            if hi - lo < w:
                covered.add(day)                                    # the cell is under it: not drawn
        elif right:
            box = (d1, None, hi - x, -gr - (hi - x))                # to the right edge of the cell
        else:
            box = (mid, None, w, -w / 2)
        boxes.append((box, r[2]))
    short_runs = [r for r in merged if short(r)]

    def kept(i, a, b):
        return not any(r[0] - 1e-9 <= i + a / 24 and i + b / 24 <= r[1] + 1e-9 for r in gone + short_runs)
    out = []
    for i, c in enumerate(cells):
        f0, f1 = i / nd, (i + 1) / nd
        w = f1 - f0
        form = day_form(c)
        tip = cell_tip(days[i], c)
        until = c.get("until", 24) if fits else 24
        if form in ("dots", "skip") or i in covered:
            continue
        if form == "full":
            cur = 0.0
            for a, b in sorted(sp for sp in c["spans"] if kept(i, *sp)):
                if a > cur:
                    out.append(span_rect(f0 + w * cur / 24, f0 + w * a / 24, y + OKPAD, CH - 2 * OKPAD, "cell-full", (1 if cur == 0 else 0, 0), None, tip))
                cur = b
            if cur < until:
                out.append(span_rect(f0 + w * cur / 24, f0 + w * until / 24, y + OKPAD, CH - 2 * OKPAD, "cell-full",
                                     (1 if cur == 0 else 0, 1 if until == 24 else 0), None, tip))
        elif form == "ring":
            out.append(span_rect(f0, f1, y + .75, CH - 1.5, "cell-ring", (1.75, 1.75), None, tip))
        else:
            out.append(span_rect(f0, f1, y + .5, CH - 1, "cell-half", (1.5, 1.5), None, tip)
                       + span_rect(f0, f1, y + CH / 2, CH / 2, "cell-halffill", (1, 1), None, tip))
    for r in merged:
        a, b, tip = r
        whole_a, whole_b = whole(a), whole(b)
        f0, f1 = a / nd, b / nd
        if not short(r):
            out.append(span_rect(f0, f1, y, CH, "hatchbox", (1 if whole_a else 0, 1 if whole_b else 0), hatch(uid), tip))
    for (f0, f1, w, move), tip in boxes:
        if f1 is not None:
            out.append(T("rect", "", x=pc(f0), y=num(y), width=pc(f1 - f0), height=num(CH), cls="plate"))
            out.append(span_rect(f0, f1, y, CH, "hatchbox", move, hatch(uid), tip))
            continue
        tr = f"translate({num(move)} 0)" if move else None
        out.append(T("rect", "", x=pc(f0), y=num(y), width=num(w), height=num(CH), transform=tr, cls="plate"))
        out.append(T("rect", title(tip), x=pc(f0), y=num(y), width=num(w), height=num(CH), transform=tr, cls="hatchbox", fill=hatch(uid)))
    return "".join(out)


def widened_words(widened, days):
    """The days that a run took whole, in words: "2027-05-12 (rounds from 14:20 UTC only)"."""
    out = []
    for a, b, _ in widened:
        for v, word in ((a, "until"), (b, "from")):
            if abs(v - round(v)) > 1e-9:
                day = days[0] + timedelta(days=math.floor(v))
                at_ = day + timedelta(minutes=round((v - math.floor(v)) * 24 * 60))
                out.append(f"{day:%Y-%m-%d} (rounds {word} {at_:%H:%M} UTC only)")
    return list(dict.fromkeys(out))


def run_words(dropped, days):
    """The runs that are too short to draw, in words: "2027-05-20 02:00 to 06:00 UTC (local_network)"."""
    out = []
    for a, b, tip in dropped:
        day = days[0] + timedelta(days=math.floor(a + 1e-9))
        h0 = timedelta(hours=round((a - math.floor(a + 1e-9)) * 24 * 60) / 60)
        h1 = timedelta(hours=round((b - math.floor(a + 1e-9)) * 24 * 60) / 60)
        out.append(f"{day + h0:%Y-%m-%d %H:%M} to {day + h1:%H:%M} UTC")
    return list(dict.fromkeys(out))


def day_ticks(days, plot_min, every):
    """Weekly ticks, and the last day always, in --ink-2; a weekly tick under 40 px from the last goes."""
    nd = len(days)
    step = plot_min / nd
    ticks = []
    for i, day in enumerate(days[:-1]):
        if i % every == 0 and (nd - 1 - i) * step >= 40:
            ticks.append(((i + .5) / nd, day.strftime("%m-%d"), "middle"))
    last = days[-1].strftime("%m-%d")
    ticks.append(((nd - .5) / nd, last, tick_anchor((nd - .5) / nd, last, plot_min), True))
    return ticks


def health(d, uid, narrow):
    days, checks = d["days"], d["checks"]
    nd = len(days)
    PL = 92 if not narrow else 84
    PR = 0 if narrow else 96
    pmin = plot(narrow, PL, PR)
    RH = 19
    out = []
    y = 4
    short = {}                          # runs too short to hatch at this form: their words, and the checks they hit
    whole_days = {}                     # days a run took whole (a cell is whole or not drawn): the same
    for ci, ck in enumerate(checks):
        if ck in d["host"] and checks[ci - 1] not in d["host"]:
            y += 8
        row = d["cells"][ck]
        out.append(T("text", esc(ck), x=-PL, y=num(y + 10), cls="lab sm"))
        dropped, widened = [], []
        out.append(cell_row(uid + "a", days, row, y, pmin, dropped, widened))
        for wd in run_words(dropped, days):
            short.setdefault(wd, []).append(ck)
        for wd in widened_words(widened, days):
            whole_days.setdefault(wd, []).append(ck)
        if not narrow:
            fails = sum(c["fail"] for c in row)
            skip = all(c["skip"] or (c["ok"] + c["fail"] == 0) for c in row)
            if skip:
                reason = d.get("skip_reason", {}).get(ck, "off")
                out.append(T("text", span("skip: ", "word") + span(reason, "val"), x="100%", dx="12", y=num(y + 10)))
            else:
                out.append(T("text", span(str(fails), "val") + span(" failed", "word"), x="100%", dx="12", y=num(y + 10)))
        y += RH
    hatched = {ck for ck in checks if all(day_form(c) in ("dots", "skip") for c in d["cells"][ck])}   # a row that is all hatch
    full = lambda cks: set(cks) | hatched == set(checks)

    def say(lead, found):
        if not found:
            return ""
        parts = [wd + ("" if full(cks) else ", " + ", ".join(f"`{c}`" for c in cks)) for wd, cks in found.items()]
        every = all(full(cks) for cks in found.values())
        return lead + (", on every check" if every else "") + ": " + " and ".join(parts) + "."
    words = " ".join(w for w in (say("Not looked at, too short to hatch at this width", short),
                                 say("Hatched as a whole day", whole_days)) if w)
    words = rich_html(words) if words else ""
    cells_svg = svg("".join(out), y - 3, (PL, PR), "ch-health" + (" n" if narrow else ""), f"Checks of {d['relay']}, 30 days", uid + "a",
                    below=words)

    # the round trip time of the open check: p50 and p95 per day, a second panel on the same x
    out = []
    y0, PH = 8, 92
    vals = [v for v in d["p95"] if v is not None]
    top, step = nice_max(max(vals) * 1.02, 4)
    sy = lambda v: y0 + PH - v / top * PH
    tk = [i * step for i in range(int(round(top / step)) + 1)]
    for v in tk:
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, f"{v * 1000:,.0f}", "tick", "end"))
    i = 0
    while i < nd:                       # the days with no rounds: one hatched run, named on a ground
        if d["p50"][i] is None:
            j = i
            while j < nd and d["p50"][j] is None:
                j += 1
            out.append(span_rect(i / nd, j / nd, y0, PH, "hatchbox", (1, 1), hatch(uid + "b")))
            out.append(plated(pc(i / nd), y0 + 20, "not recorded", "note", None, dx=8))
            if not narrow:
                out.append(plated(pc(i / nd), y0 + 37, "before 05-12", "note", None, dx=8))
            i = j
        i += 1

    def path(series):
        segs, cur = [], []
        for k, v in enumerate(series):
            if v is None:
                if cur:
                    segs.append(cur)
                cur = []
            else:
                cur.append((k + .5, (top - v) * 1000))
        if cur:
            segs.append(cur)
        return " ".join("M" + " L".join(f"{x:.2f} {yv:.1f}" for x, yv in s) for s in segs)
    vb = f"0 0 {nd} {top * 1000:.0f}"
    out.append(f'<svg x="0" y="{num(y0)}" width="100%" height="{PH}" viewBox="{vb}" preserveAspectRatio="none" overflow="visible">'
               f'<path d="{path(d["p95"])}" class="line l-p95"/><path d="{path(d["p50"])}" class="line l-p50"/></svg>')
    xl = pc((nd - .5) / nd)
    y95, y50 = sy(d["p95"][-1]), sy(d["p50"][-1])
    out.append(at(xl, y95, '<circle r="3" class="dot-p95"/>'))
    out.append(at(xl, y50, '<circle r="3.5" class="dot-p50"/>'))
    peak = max(range(nd), key=lambda k: d["p95"][k] or 0)
    fpk = (peak + .5) / nd
    right = fpk > .6                    # the peak label goes to the side with room; on a phone, over the point
    if narrow:
        out.append(T("text", qsvg(f"{d['p95'][peak] * 1000:,.0f}", "ms"), x=pc(fpk), y=num(sy(d["p95"][peak]) - 8),
                     text_anchor="middle", cls="halo"))
    else:
        out.append(T("text", qsvg(f"{d['p95'][peak] * 1000:,.0f}", "ms"), x=pc(fpk), y=num(sy(d["p95"][peak]) + 4),
                     dx="-8" if right else "8", text_anchor="end" if right else None, cls="halo"))
    if not narrow:
        a, b = y95 + 4, y50 + 4
        if b - a < 14:
            a = b - 14
        out.append(T("text", span("p95 ", "word") + qsvg(f"{d['p95'][-1] * 1000:,.0f}", "ms"), x="100%", dx="12", y=num(a)))
        out.append(T("text", span("p50 ", "word") + qsvg(f"{d['p50'][-1] * 1000:,.0f}", "ms"), x="100%", dx="12", y=num(b)))
    base = y0 + PH + .5
    out.append(axis_time(day_ticks(days, pmin, 7 if not narrow else 14), base))
    above = '<code>rtt open</code> in ms, p50 and p95 per day'
    if narrow:
        p50, p95 = q(f"{d['p50'][-1] * 1000:,.0f}", "ms"), q(f"{d['p95'][-1] * 1000:,.0f}", "ms")
        above += f'; on <span class="d">06-03</span> p50 {p50}, p95 {p95}'
    rtt_svg = svg("".join(out), base + 22, (PL, PR), "ch-health ch-health-rtt" + (" n" if narrow else ""), f"Round trip time of {d['relay']}", uid + "b",
                  above=above, below=rich_html("UTC days, 2027 · 06-03 until 09:14"))
    return cells_svg + rtt_svg


def health_key(uid):
    """The key draws each form with the chart's own sizes: full 8 px, the others 12 px."""
    def sw(inner, defs=""):          # only the hatch swatch defines the pattern: every id in a page is unique
        return f'<svg class="ch ch-key" width="24" height="12" aria-hidden="true">{defs}{inner}</svg>'
    full = sw(f'<rect x="0" y="{OKPAD}" width="24" height="{CH - 2 * OKPAD}" class="cell-full"/>')
    half = sw('<rect x=".5" y=".5" width="23" height="11" class="cell-half"/><rect x="0" y="6" width="24" height="6" class="cell-halffill"/>')
    ring = sw('<rect x=".75" y=".75" width="22.5" height="10.5" class="cell-ring"/>')
    dots = sw(f'<rect x="0" y="0" width="24" height="12" class="hatchbox" fill="{hatch(uid)}"/>', pattern(uid))
    return (f'<p class="chart-key"><span class="kp">{full} every round ok</span><span class="kp">{half} some rounds failed</span>'
            f'<span class="kp">{ring} every round failed</span>'
            f'<span class="kp">{dots} not looked at: <code>skip</code> or <code>unknown</code>, with the reason</span></p>')


def health_parts(d, uid):
    rows = []
    for ck in d["checks"]:
        row = d["cells"][ck]
        ok = sum(c["ok"] for c in row)
        fail = sum(c["fail"] for c in row)
        skip = sum(c["skip"] for c in row)
        unk = sum(c["unknown"] - c.get("noround", 0) for c in row)
        reasons = sorted({c["reason"] for c in row if c["reason"] and c["reason"] != "not recorded"})
        rows.append([ck, n(ok), n(fail), n(skip), n(unk), (", ".join(f"<code>{r}</code>" for r in reasons) or "–", "w")])
    days = []
    for i, day in enumerate(d["days"]):
        if d["p50"][i] is None:
            days.append([day.strftime("%Y-%m-%d"), ("not recorded", "w unk"), ("not recorded", "w unk")])
        else:
            days.append([day.strftime("%Y-%m-%d"), q(f"{d['p50'][i] * 1000:,.0f}", "ms"), q(f"{d['p95'][i] * 1000:,.0f}", "ms")])
    cap = rich_html("Rounds per result, 2027-05-05 to 2027-06-03 09:14 UTC. The census did not run before 2027-05-12 14:20 UTC "
                    "and on 2027-06-03 from 02:40 to 03:25 UTC (host restart): those rounds count as unknown.")
    return {
        "key": health_key(uid),
        "table": table(["Check", "ok", "fail", "skip", "unknown", "Reasons"], rows, num_cols=(1, 2, 3, 4), caption=cap)
                 + table(["Day", "rtt open, p50", "rtt open, p95"], days, num_cols=(1, 2)),
    }


# =====================================================================================
# form 2: time series (lines; a gap is an empty place with its words, never a line to zero)
# =====================================================================================
def series(d, uid, narrow):
    t0, t1 = d["t0"], d["t1"]
    tot = (t1 - t0).total_seconds()
    fx = lambda ts: (ts - t0).total_seconds() / tot
    mid = timedelta(seconds=d.get("bucket", 300) / 2)     # an average is drawn at the middle of its bucket
    multi = len(d["series"]) > 1
    PL = 52 if not narrow else 44
    PR = (64 if multi else 0) if narrow else (124 if multi else 104)
    pmin = plot(narrow, PL, PR)
    TOP, PH = 24, 150 if not narrow else 130
    vmax = max(v for _, pts in d["series"] for _, v in pts if v is not None)
    top, step = nice_max(vmax * 1.04, 5 if not narrow else 2)
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    tk = [i * step for i in range(int(round(top / step)) + 1)]
    for v in tk:
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, f"{v:,.1f}".removesuffix(".0"), "tick", "end"))
    for g0, g1, lab in d["gaps"]:
        a, b = fx(g0), fx(g1)
        words = lab if not narrow else "not recorded"
        w = rich_w(words)
        c = (a + b) / 2
        anchor = "middle" if c * pmin >= w / 2 and (1 - c) * pmin + PR >= w / 2 else ("start" if c < .5 else "end")
        xx = pc(c) if anchor == "middle" else (pc(a) if anchor == "start" else pc(b))
        out.append(T("text", rich_svg(words), x=xx, y=num(TOP - 9), text_anchor=None if anchor == "start" else anchor, cls="note"))
        out.append(vline(pc(c), TOP - 4, TOP + PH, "lead"))     # down to the empty place
    W = H = 1000

    def path(pts, area=False):
        segs, cur = [], []
        for ts, v in pts:
            if v is None:
                if cur:
                    segs.append(cur)
                cur = []
            else:
                cur.append((fx(ts + mid) * W, (top - v) / top * H))
        if cur:
            segs.append(cur)
        segs = [s for s in segs if len(s) > 1]        # one value alone is no line: the mark at the end shows it
        if not area:
            return " ".join("M" + " L".join(f"{x:.1f} {y:.0f}" for x, y in s) for s in segs)
        return " ".join("M" + f"{s[0][0]:.1f} {H} L" + " L".join(f"{x:.1f} {y:.0f}" for x, y in s) + f" L{s[-1][0]:.1f} {H}Z" for s in segs)
    inner = []
    for name, pts in d["series"]:
        c = "ink" if name == "all" else name
        if not path(pts):
            continue
        if not multi:
            inner.append(f'<path d="{path(pts, True)}" class="area c-{c}"/>')
        inner.append(f'<path d="{path(pts)}" class="line c-{c}"/>')
    out.append(f'<svg x="0" y="{TOP}" width="100%" height="{PH}" viewBox="0 0 {W} {H}" preserveAspectRatio="none" overflow="visible">{"".join(inner)}</svg>')
    # end labels: in the right column, one per series; the collision step keeps them a text height apart
    ends = [(name, pts[-1][1], fx(pts[-1][0] + mid)) for name, pts in d["series"]]
    ly = spread([sy(v) for _, v, _ in ends], 16, TOP, TOP + PH + 6)
    for (name, v, xf), yy in zip(ends, ly):
        c = "ink" if name == "all" else name
        out.append(at(pc(xf), sy(v), '<circle r="3.5" class="mk"/>', f"c-{c}", f"{name} · {v:,} {d['unit']}"))
        if narrow and not multi:       # one series on a phone: the label above the last point
            out.append(T("text", qsvg(f"{v:,}", d["unit"]), x="100%", y=num(sy(v) - 9), text_anchor="end", cls="halo"))
        elif narrow:                   # several series on a phone: a short column, the unit is in the title
            out.append(T("text", span(name + " ", "meth") + span(f"{v:,}", "val"), x="100%", dx="8", y=num(yy + 4)))
        else:
            lab = (span(name + " ", "meth") if multi else "") + qsvg(f"{v:,}", d["unit"])
            out.append(T("text", lab, x="100%", dx="10", y=num(yy + 4)))
    # time axis
    base = TOP + PH + .5
    every = d["ticks_h"] * (2 if narrow else 1)
    ticks = []
    ts = t0.replace(minute=0, second=0, microsecond=0) + timedelta(hours=1)
    while ts <= t1:
        if ts.hour % every == 0:
            lab = ts.strftime("%H:%M") + (("\n" + ts.strftime("%m-%d")) if ts.hour == 0 else "")
            ticks.append((fx(ts), lab, tick_anchor(fx(ts), lab.split("\n")[0], pmin, PL, PR)))
        ts += timedelta(hours=1)
    out.append(axis_time(ticks, base))
    two = any("\n" in lab for _, lab, _ in ticks)
    return svg("".join(out), base + (36 if two else 22), (PL, PR), "ch-series" + (" n" if narrow else ""), d["what"], uid,
               above=esc(d.get("y", d["what"]) if not narrow else d.get("y_narrow", d.get("y", d["what"]))),
               below=rich_html(f"UTC, {t0:%Y-%m-%d %H:%M} to {t1:%Y-%m-%d %H:%M}"))


def series_parts(d):
    rows = []
    names = [nm for nm, _ in d["series"]]
    pts = {nm: dict(p) for nm, p in d["series"]}
    times = [ts for ts, _ in d["series"][0][1]]
    for i, ts in enumerate(times):
        if d.get("bucket", 300) < 3600 and ts.minute != 10 and i != len(times) - 1:
            continue
        cells = [ts.strftime("%Y-%m-%d %H:%M")]
        for nm in names:
            v = pts[nm][ts]
            cells.append(("not recorded", "w unk") if v is None else n(v))
        rows.append(cells)
    if "caption" in d:                # each row of the chart is a row of the table, the gaps too
        return {"table": table(["Time (UTC)", f'{esc(d["what"])} <span class="unit">{esc(d["unit"])}</span>'], rows, num_cols=(1,),
                               caption=rich_html(d["caption"]))}
    for g0, g1, lab in d["gaps"]:
        rows.append([f"{g0:%Y-%m-%d %H:%M} to {g1:%H:%M}".replace(" to ", '<span class="unit"> to </span>')] + [("not recorded", "w unk")] * len(names))
    head = ["Time (UTC)"] + [("all methods" if nm == "all" else nm) + ' <span class="unit">per s</span>' for nm in names]
    return {"table": table(head, rows, num_cols=tuple(range(1, len(names) + 1)),
                           caption="One 5 min average per hour, at the start of its bucket (the chart draws all 288, each at the "
                                   "middle of its bucket); the last row is the latest value; gaps at the end.")}


# =====================================================================================
# columns: events per insert day
# =====================================================================================
def columns(d, uid, narrow):
    """Columns per day. The data names its own words: "what" (the label), "above" (the unit of the values),
    "below" (the time axis); a day that is only a part ("partial_first", "partial_last") is outlined, and a day that
    is not complete yet ("open_last") is outlined with its words. A day with no value (None) is not counted yet: the
    days of one run are an empty place with the words of "missing", in it or under the axis, never a zero."""
    days, vals = d["days"], d["values"]
    known = [v for v in vals if v is not None]
    nd = len(days)
    PL = 44 if not narrow else 40
    PR = 0 if narrow else (136 if None in vals else 112)      # the last value names its day when a run is missing
    pmin = plot(narrow, PL, PR)
    TOP, PH = 24 if narrow or None in vals else 12, d.get("height", 150) if not narrow else 120
    top, step = nice_max(max(known) * 1.04, 3)
    scale, unit = (1e6, "M") if top >= 1e6 else ((1e3, "k") if top >= 3e3 else (1, ""))
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        lab = "0" if v == 0 else (qsvg(f"{v / scale:,.1f}".removesuffix(".0"), unit, None) if unit else f"{v:,.0f}")
        out.append(T("text", lab, x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    first_part, last_part = d.get("partial_first"), d.get("partial_last")
    empty = ""
    gap = [i for i, v in enumerate(vals) if v is None]
    if gap:                                          # one run at the end: the days the job has not counted yet
        a, b = gap[0] / nd, (gap[-1] + 1) / nd
        words = d.get("missing", "not counted yet")
        if (b - a) * pmin >= rich_w(words) + 18:
            out.append(T("text", rich_svg(words), x=pc((a + b) / 2), y=num(TOP + PH / 2 + 4), text_anchor="middle", cls="note halo"))
        else:
            empty = f"no number: {days[gap[0]]:%m-%d} to {days[gap[-1]]:%m-%d} ({words})"
    for i, (day, v) in enumerate(zip(days, vals)):
        if v is None:
            continue
        partial = (i == 0 and first_part) or (i == nd - 1 and last_part)
        c = (i + .5) / nd
        bx, bw = pc(c - .31 / nd), pc(.62 / nd)          # a bar is 62 % of its step
        tip = f"{day:%Y-%m-%d} · {v:,} {d.get('tip', 'events')}" + (f" · {first_part}" if i == 0 and first_part else (f" · {last_part}" if i == nd - 1 and last_part else ""))
        h_ = v / top * PH
        if partial:
            out.append(T("rect", title(tip), x=bx, y=num(sy(v) + .5), width=bw, height=num(h_ - .5), cls="bar-part"))
        else:
            out.append(T("rect", title(tip), x=bx, y=num(sy(v)), width=bw, height=num(h_), cls="bar"))
    li = max(i for i, v in enumerate(vals) if v is not None)
    last = vals[li]
    lab = span(f"{last:,}", "val") + (span(" so far", "word") if last_part else "") + (span(" on ", "word") + span(f"{days[li]:%m-%d}", "val") if gap else "")
    if narrow:
        out.append(T("text", lab, x="100%", dx="-1", y=num(TOP - 8), text_anchor="end"))
    elif gap:                   # empty days after the last value: the label ends over its own bar, never beside their place
        out.append(T("text", lab, x=pc((li + .5) / nd), dx="4", y=num(TOP - 8), text_anchor="end"))
    else:
        out.append(T("text", lab, x="100%", dx="10", y=num(sy(last) + 4)))
        if last_part:
            out.append(T("text", rich_svg(last_part), x="100%", dx="10", y=num(sy(last) + 20), cls="note"))
    base = TOP + PH + .5
    out.append(axis_time(day_ticks(days, pmin, 7 if not narrow else 14), base))
    return svg("".join(out), base + 22, (PL, PR), "ch-cols" + (" n" if narrow else ""), d.get("what", "Events per insert day"), uid,
               above=d.get("above", "millions of events (M)"),
               below=rich_html(" · ".join([d.get("below", "insert day (UTC), 2027 · outlined: a part of a day; the last day is the one so far")] + [empty] * bool(empty))),
               most=own_width(nd, .62, (PL, PR)))


def columns_parts(d):
    rows = []
    for i, (day, v) in enumerate(zip(d["days"], d["values"])):
        note = d.get("partial_first", "") if i == 0 else (d.get("partial_last", "") if i == len(d["days"]) - 1 else "")
        if v is None:
            rows.append({"key": day.strftime("%Y-%m-%d"), "words": rich_html(d.get("missing", "not counted yet"))})
            continue
        rows.append([day.strftime("%Y-%m-%d"), n(v), (rich_html(note or ""), "w muted")])
    return {"table": table([d.get("col_day", "Insert day"), d.get("col_value", "Events"), "Note"], rows, num_cols=(1,))}


# =====================================================================================
# form 3: coverage bands (where "absent" can be claimed)
# =====================================================================================
# the session status of data.md#sessions and its lens: half for a partial cover, ring for no cover, dotted for a window
# that is not proven
OUTCOME_STATE = {"ok": None, "open": "open", "interrupted": "part", "saturated": "part", "refused": "part", "no_credit": "part",
                 "refused_auth": "down", "refused_size": "down", "refused_age": "down", "violation": "down", "inconsistent": "unknown"}
COVERS = {"ok", "open", "interrupted", "saturated", "refused", "no_credit"}     # a band with these statuses covered its time
MIN_GAP, MIN_BAND, LENS_ROOM = 10, 6, 14


def seg_parts(seg):
    """(method, from, to, outcome, words): words name the band ("live", "neg window", "req windows")."""
    meth, a, b, outcome = seg[:4]
    words = seg[4] if len(seg) > 4 else ("live" if meth == "live" else f"{meth} window")
    return meth, a, b, outcome, words


def covering(seg):
    meth, a, b, outcome, _ = seg_parts(seg)
    return outcome in COVERS and not (meth != "live" and outcome == "open")   # a history session still running proves nothing yet


def union_gaps(segs, t0, t1):
    """The times no session covered, between t0 and t1: [(from, to)]."""
    spans = sorted((seg_parts(s)[1], seg_parts(s)[2]) for s in segs if covering(s))
    gaps, cur = [], t0
    for a, b in spans:
        if a > cur:
            gaps.append((cur, a))
        cur = max(cur, b)
    if cur < t1:
        gaps.append((cur, t1))
    return gaps


def cov_ticks(t0, t1, narrow):
    tot = (t1 - t0).total_seconds()
    out = []
    if tot <= 36 * 3600:
        step = 3 if not narrow or tot <= 12 * 3600 else 6
        ts = t0.replace(minute=0, second=0, microsecond=0) + timedelta(hours=1)
        while ts <= t1:
            if ts.hour % step == 0:
                out.append((ts, ts.strftime("%H:%M")))
            ts += timedelta(hours=1)
    else:
        ts = t0.replace(hour=0, minute=0, second=0, microsecond=0) + timedelta(days=1)
        k = 0
        while ts <= t1:
            if not narrow or k % 2 == 0:
                out.append((ts, ts.strftime("%m-%d")))
            ts += timedelta(days=1)
            k += 1
    return out


def coverage_answer(relay, segs, ev, seen_relays):
    """served: the relay had the event. absent: a req or neg window that ended ok covers created_at. A live session
    proves arrival, not absence. Anything else: unknown (not_asked)."""
    if relay in seen_relays:
        return "served", None
    proof = next((seg_parts(s) for s in segs if seg_parts(s)[1] <= ev <= seg_parts(s)[2] and seg_parts(s)[3] == "ok"
                  and s[0] in ("req", "neg")), None)
    return ("absent", proof) if proof else ("unknown", None)


def coverage(d, uid, narrow):
    t0, t1, ev = d["t0"], d["t1"], d.get("event")
    tot = (t1 - t0).total_seconds()
    fx = lambda ts: (ts - t0).total_seconds() / tot
    rows = d["rows"]
    seen_relays = set(d.get("seen", [r[0] for r in D.ARRIVAL_EVENT["rows"] if r[1] in ("served", "announced")]))
    out = []
    if not narrow:
        labels = [short_relay(r[0]) for r in rows]
        PL = up4(int(max(tw(s, 13, "mono") for s in labels)) + 20)
        PR = 104 if ev else 16
        RH, TOP, BH = 30, 22, 10
    else:
        labels = [short_relay(r[0]) for r in rows]
        PL, PR, RH, TOP, BH = 0, 0, 40, 28, 10
    pmin = plot(narrow, PL, PR)
    px = lambda f: f * pmin                      # positions at the smallest box: what can collide there
    y = TOP
    for (relay, segs), lab in zip(rows, labels):
        yb = y + (RH - BH) / 2 if not narrow else y + 20
        yc = int(yb + BH / 2)
        if narrow:                                       # the grid runs through the rows: it stops for the name
            out.append(ground("0", -4, tw(lab, 13, "mono") + 8, y + 12, 13))
        out.append(T("text", title(relay) + esc(lab), x="0" if narrow else -PL, y=num(y + 12 if narrow else yb + 9), cls="lab"))
        short, late = [], []                             # short spans, drawn wider than they are; thin bands, drawn last
        for a, b in union_gaps(segs, t0, t1):
            tip = f"{relay} · no session · {fmt.stamp(a)} to {fmt.stamp(b)}"
            inner = a > t0 and b < t1
            if inner and px(fx(b) - fx(a)) < MIN_GAP:
                short.append((fx(a), fx(b), tip, "gap"))
            else:
                out.append(span_rect(fx(a), fx(b), yb, BH, "hatchbox", (0, 0), hatch(uid), tip))
        marks, prev = [], None
        # live bands first, history windows on top: a window is a span of created_at, not the time the session ran
        for seg in sorted(segs, key=lambda s: (s[0] != "live", s[1])):
            meth, a, b, outcome, words = seg_parts(seg)
            fa, fb = fx(max(a, t0)), fx(min(b, t1))
            kind = "open time" if meth == "live" else ("windows" if words.endswith("windows") else "window")
            tip = f"{relay} · {meth} · {kind} {fmt.stamp(a)} to {fmt.stamp(b)} · {outcome}"
            thin = px(fb - fa) < MIN_BAND           # a band under 6 px starts at its time and is 6 px wide
            if covering(seg):
                (late if thin else out).append(start_rect(fa, fb, yb, BH, f"band c-{meth}", MIN_BAND, None, tip) if thin else
                           span_rect(fa, fb, yb, BH, f"band c-{meth}", (0, 0), None, tip))
            else:                                   # refused or still running: it covers nothing, so the hatch stays
                (late if thin else out).append(start_rect(fa, fb, yb + .75, BH - 1.5, f"band-out c-{meth}", MIN_BAND, None, tip) if thin else
                           span_rect(fa, fb, yb + .75, BH - 1.5, f"band-out c-{meth}", (.75, .75), None, tip))
            if thin:
                short.append((fa, fa + MIN_BAND / pmin, tip, "band"))
            if words != prev and px(fb - fa) > 0.12 * pmin and not narrow:
                out.append(txt(pc(fa), yb - 6, words, "meth sm halo-thin", None, dx=2))
            prev = words
            st = OUTCOME_STATE.get(outcome)
            if st and not (meth == "live" and outcome == "open"):     # inside the band end; a live session open now is the normal case
                marks.append((fb, st, f"{relay} · session {outcome} · {fmt.stamp(b)}"))
        # a short gap starts at its time and is drawn MIN_GAP px wide over the bands (at the end of the plot it ends
        # there); a thin band is drawn over the gaps, so it is never hidden. Each is named under the chart.
        room = lambda f, w: (min(px(f), pmin - w), min(px(f), pmin - w) + w)    # the px it takes at the smallest box
        taken = []
        # A short gap is MIN_GAP px wide from its time, as far as the room up to the next short thing (a thin band, or
        # the next gap as drawn) or the end of the plot allows: with room for the gap and MIN_BAND px of band after
        # it, it stands at its time; with less, it runs up to that next thing (no sliver of band); with less than
        # MIN_GAP px, it ends there. Worked from right to left, so each gap knows where the next one starts.
        nxt, nxt_px, drawn = "100%", pmin, {}
        for k in sorted(range(len(short)), key=lambda k: short[k][0], reverse=True):
            f0, f1, tip, kind = short[k]
            if kind != "gap":
                taken.append(room(f0, MIN_BAND))
                nxt, nxt_px = f"min({pc(f0)}, calc(100% - {MIN_BAND}px))", min(px(f0), pmin - MIN_BAND)
                continue
            x = f"min({pc(f0)}, calc(100% - {MIN_GAP}px))"
            rm = f"calc({nxt} - {x})"
            keep = f"clamp(0px, calc(({rm} - {MIN_GAP + MIN_BAND}px) * 1000), calc({rm} - {MIN_GAP}px))"
            back = f"clamp(0px, calc(({MIN_GAP}px - {rm}) * 1000), calc({MIN_GAP}px - {rm}))"
            sx, sw = f"calc({x} - {back})", f"calc({rm} - {keep} + {back})"
            drawn[k] = rect(sx, sw, yb, BH, "plate", share=True) + rect(sx, sw, yb, BH, "hatchbox", title(tip), hatch(uid), share=True)
            a_ = min(px(f0), pmin - MIN_GAP)                 # the same at the smallest box, for the lenses
            r_ = nxt_px - a_
            box_ = (a_, a_ + MIN_GAP) if r_ >= MIN_GAP + MIN_BAND else ((a_, nxt_px) if r_ >= MIN_GAP else (nxt_px - MIN_GAP, nxt_px))
            taken.append(box_)
            nxt, nxt_px = f"calc({x} - {back})", box_[0]
        out += [drawn[k] for k in sorted(drawn)]
        out += late
        # a lens needs 14 px of its own at the smallest box: it gives way to a short span, and of two lenses too
        # close the one nearer to the event stays; the outcome of the others is in the title and the table
        keep = []
        ref = fx(ev) if ev else 1.0
        for fb, st, tip in sorted(marks, key=lambda m: abs(m[0] - ref)):
            box = (px(fb) - 12, px(fb))
            if any(box[0] < s1 - 0.01 and s0 + 0.01 < box[1] for s0, s1 in taken):
                continue
            if any(abs(px(fb) - px(k[0])) < LENS_ROOM for k in keep):
                continue
            keep.append((fb, st, tip))
        for fb, st, tip in keep:
            out.append(at(pc(fb), yc, lens(st, -6, plate=True), None, tip))
        if ev:
            cov, proof = coverage_answer(relay, segs, ev, seen_relays)
            if proof and not narrow:   # name the window that proves it: it is too short to see here
                out.append(T("text", rich_svg(f"{proof[0]} window `{proof[1]:%H:%M}` to `{proof[2]:%H:%M}`, ended `ok`"),
                             x=pc(fx(ev)), y=num(yb - 6), dx="-12", text_anchor="end", cls="note halo-thin"))
            if narrow:
                xe = pc(fx(ev))         # the words end 8 px before the event line: it never cuts a letter
                wc = tw(cov, 12, "mono")
                out.append(ground(xe, -8 - wc - 20, wc + 24, y + 12))      # the lens and the word, on the ground
                out.append(T("text", esc(cov), x=xe, dx="-8", y=num(y + 12), text_anchor="end", cls="val"))
                out.append(at(xe, y + 8, lens(COV_STATE[cov], -8 - tw(cov, 12, "mono") - 10)))
            else:
                out.append(at("100%", yc, lens(COV_STATE[cov], 16)))
                out.append(T("text", esc(cov), x="100%", dx="26", y=num(yb + 9), cls="val"))
        y += RH
    if ev:
        e = fx(ev)
        out.append(vline(pc(e), TOP - 6, y, "sel"))
        out.append(txt(pc(e), TOP - 10, "this event", "note sel-t", "end", dx=-4))
    base = y + 4.5
    ticks = []
    for ts, lab in cov_ticks(t0, t1, narrow):
        ticks.append((fx(ts), lab, tick_anchor(fx(ts), lab, pmin, PL, PR)))
        out.insert(0, vline(pc(fx(ts)), TOP - 2, base, "grid"))
    out.append(hline(base, "0", "100%", "axis"))
    out.append(axis_time(ticks, base))
    if ev and not narrow:
        out.append(T("text", span("at ", "word") + span(f"{ev:%H:%M:%S}", "v") + span(" UTC", "word"), x="100%", dx="10", y=num(TOP - 10), cls="axt"))
    keyp = ""
    if narrow:
        keyp = ('<p class="chart-key">' + "".join(
            f'<span class="kp"><svg class="ch ch-key" width="16" height="10" aria-hidden="true"><rect width="16" height="10" class="band c-{m}"/></svg><code>{m}</code></span>'
            for m in ("live", "req", "neg")) + "</p>")
    words = (f"created_at, UTC, {t0:%Y} · a live band is the time a live session was open · a req or neg band is the created_at window "
             "that history sessions asked for (each ran for seconds or minutes) · hatched: no session covered it" if not narrow else
             f"created_at, UTC, {t0:%Y} · live: open time · req, neg: window asked for · hatched: no session")
    return keyp + svg("".join(out), base + 22, (PL, PR), "ch-cov" + (" n" if narrow else ""), "Coverage of relays by session", uid,
                      below=rich_html(words))


def short_gaps(d):
    """The inner gaps under MIN_GAP px at the smallest box of the wide form, each named once: [(from, to, [relays])]."""
    found = {}
    labels = [short_relay(r[0]) for r in d["rows"]]
    pmin = WIDE_MIN - up4(int(max(tw(s, 13, "mono") for s in labels)) + 20) - (104 if d.get("event") else 16)
    tot = d["t1"] - d["t0"]
    for relay, segs in d["rows"]:
        for a, b in union_gaps(segs, d["t0"], d["t1"]):
            if a > d["t0"] and b < d["t1"] and (b - a) / tot * pmin < MIN_GAP:
                found.setdefault((a, b), []).append(relay)
    return [(a, b, r) for (a, b), r in sorted(found.items())]


def coverage_parts(d):
    rows = []
    for relay, segs in d["rows"]:
        for seg in segs:
            meth, a, b, outcome, words = seg_parts(seg)
            kind = "open time" if meth == "live" else ("windows" if words.endswith("windows") else "window")
            st = OUTCOME_STATE.get(outcome)
            rows.append([(host_cell(relay), "wrap"), meth, (kind, "w"), fmt.stamp(a), fmt.stamp(b),
                         (state_html(st, outcome) if st else state_html("ok", outcome), "w")])
    named = []
    for a, b, relays in short_gaps(d):
        # a relay whose sessions all ended before the gap has no session there either
        every = len(relays) == sum(1 for _, sg in d["rows"] if max(seg_parts(x)[2] for x in sg) >= a)
        who = "all relays" if every and len(d["rows"]) > 1 else ", ".join(short_relay(r) for r in relays)
        why = " (host restart)" if every and len(d["rows"]) > 1 else ""
        named.append(f"{a:%m-%d %H:%M} to {b:%H:%M} UTC, {who}{why}")
    cap = d.get("caption", "")
    if named:
        cap = (cap + " " if cap else "") + (f"Gaps that would be under {MIN_GAP} px are drawn {MIN_GAP} px wide or more, so they show at "
                                            "this scale: " + "; ".join(named) + ".")
    return {"caption": cap, "table": table(["Relay", "Method", "Band", "From", "To", "Status"], rows,
                           caption=rich_html(f"Sessions from {fmt.stamp(d['t0'])} to {fmt.stamp(d['t1'])}, by created_at. A live band is the time the live session "
                                             "was open; it proves arrival, not absence. A req or neg band is the created_at window that history "
                                             "sessions asked for. `absent` needs such a window that ended `ok` over created_at; a time with no "
                                             "such session is `unknown` (`not_asked`)."))}


# =====================================================================================
# form 5: distributions
# =====================================================================================
def apportion(total, shares):
    """Whole counts from shares that add up to total exactly (largest remainder)."""
    raw = [total * s for s in shares]
    out = [math.floor(r) for r in raw]
    for k in sorted(range(len(raw)), key=lambda k: raw[k] - out[k], reverse=True)[:total - sum(out)]:
        out[k] += 1
    return out


def hist(d, uid, narrow):
    bins, share = d["bins"], d["share"]
    nb = len(bins)
    PL, PR = (44, 8) if not narrow else (36, 0)
    pmin = plot(narrow, PL, PR)
    TOP, PH = 16, 150 if not narrow else 120
    top, step = nice_max(max(share) * 100 * 1.08, 4 if not narrow else 2)
    sy = lambda v: TOP + PH - v * 100 / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(TOP + PH - v / top * PH) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        lab = f"{v:g}"
        out.append(T("text", qsvg(lab, "%", None) if i == int(round(top / step)) else esc(lab), x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    # a bin label that is wider than its bin at the smallest box goes on a second row
    stagger = any(tw(b, 12, "mono") > pmin / nb - 4 for b in bins)
    counts = apportion(d["total"], share)
    for i, (b, s) in enumerate(zip(bins, share)):
        c = (i + .5) / nb
        half = "min(calc(%s - 2px), 12px)" % pc(.5 / nb)
        out.append(rect(f"calc({pc(c)} - {half})", f"calc(2 * {half})", sy(s), TOP + PH - sy(s), "bar",
                        title(f"{b} relays · {counts[i]:,} events · {s * 100:.1f} %")))
        out.append(txt(pc(c), sy(s) - 5, f"{s * 100:.1f}", "val halo", "middle"))      # a share has one decimal; a grid line stops at it
        row2 = stagger and i % 2
        if row2:
            out.append(vline(pc(c), TOP + PH, TOP + PH + 18, "axis minor"))
        out.append(txt(pc(c), TOP + PH + (32 if row2 else 16), b, "tick", "middle"))
    base = TOP + PH
    return svg("".join(out), base + (38 if stagger else 22), (PL, PR), "ch-hist" + (" n" if narrow else ""), "Events by number of relays", uid,
               above="share of events, in %", below="relays that hold the event (bins double in width)")


def hist_parts(d):
    rows, cum = [], 0
    counts = apportion(d["total"], d["share"])
    assert sum(counts) == d["total"]
    for b, s, c in zip(d["bins"], d["share"], counts):
        cum += s
        rows.append([b, n(c), f"{s * 100:.1f}", f"{cum * 100:.1f}"])
    return {"table": table(["Relays", "Events", "Share, %", "Cumulative, %"], rows, num_cols=(1, 2, 3),
                           caption=rich_html(f"{n(d['total'])} events stored, insert days 2027-05-12 to 2027-06-03. Median {d['median']}, mean {d['mean']}. Aliases merged."))}


def pct(vals, p):
    k = (len(vals) - 1) * p
    lo = math.floor(k)
    hi = min(lo + 1, len(vals) - 1)
    return vals[lo] + (vals[hi] - vals[lo]) * (k - lo)


RTT_LO, RTT_HI, RTT_PER = -2, 1, 4       # 10 ms to 10 s, 4 bins a decade, in both forms


def rtt_bins(vals):
    nbin = (RTT_HI - RTT_LO) * RTT_PER
    cnt = [0] * nbin
    for v in vals:
        k = int((math.log10(v) - RTT_LO) * RTT_PER)
        cnt[min(max(k, 0), nbin - 1)] += 1
    return cnt


def rtt_edge(k):
    return 10 ** (RTT_LO + k / RTT_PER) * 1000


def rtt(d, uid, narrow):
    lo, hi, per = RTT_LO, RTT_HI, RTT_PER
    nbin = (hi - lo) * per
    fx = lambda s: (math.log10(s) - lo) / (hi - lo)
    PL, PR = (84, 8) if not narrow else (36, 0)
    plot(narrow, PL, PR)
    PH = 64
    LR = 13                        # one row of percentile labels: p50 lowest, p95 over it, p99 at the top
    GAPY = 44 + 2 * LR if not narrow else 56 + 2 * LR
    out = []
    y = 20 + 2 * LR if not narrow else 36 + 2 * LR
    shares = {net: [c / len(d[net]) for c in rtt_bins(d[net])] for net in ("clearnet", "tor")}
    top, step = nice_max(max(max(s) for s in shares.values()) * 100, 2)
    for net in ("clearnet", "tor"):
        vals = d[net]
        sh = shares[net]
        if narrow:
            out.append(T("text", span(net, "val") + span(f"  {len(vals):,}", "v") + span(" relays", "word"), x=num(-PL), y=num(y - 22 - 2 * LR)))
        else:
            out.append(T("text", esc(net), x=-PL, y=num(y + 28), cls="lab"))
            out.append(T("text", span(f"{len(vals):,}", "val") + span(" relays", "word"), x=-PL, y=num(y + 44), cls="sm"))
        for v in (0, top):         # the scale of each panel: its labels in the left column, beside its lines
            yy = math.floor(y + PH - v / top * PH) + .5
            out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
            out.append(T("text", qsvg(f"{v:g}", "%", None) if v else "0", x=num(-6), y=num(yy + 4), cls="tick", text_anchor="end"))
        for k, s in enumerate(sh):
            if not s:
                continue
            f0, f1 = k / nbin, (k + 1) / nbin
            hh = s * 100 / top * PH
            out.append(span_rect(f0, f1, y + PH - hh, hh, f"bar c-{net}", (1, 1), None,
                                 f"{net} · {rtt_edge(k):,.0f} to {rtt_edge(k + 1):,.0f} ms · {s * 100:.1f} % of relays"))
        # percentile labels stacked in rows, each beside the top of its own hairline and to its left: a label
        # can only cross the hairlines of lower percentiles, and those stop in the rows under it, so none collide
        for j, (p, lab) in enumerate(((.5, "p50"), (.95, "p95"), (.99, "p99"))):
            v = pct(vals, p)
            x = pc(fx(v))
            yl = y - 6 - j * LR
            out.append(vline(x, yl - 9, y + PH, "pct"))
            left = fx(v) < 0.3
            out.append(T("text", span(lab + " ", "word") + qsvg(f"{v * 1000:,.0f}", "ms"), x=x, y=num(yl),
                         dx="4" if left else "-4", text_anchor=None if left else "end", cls="halo"))
        y += PH + GAPY
    base = y - GAPY + .5
    ticks = [(fx(10 ** e), lab if not narrow else lab[:-3], "middle")      # on a phone the unit is in the axis title
             for e, lab in ((-2, "10 ms"), (-1, "100 ms"), (0, "1,000 ms"), (1, "10,000 ms"))]
    ticks[0] = (ticks[0][0], ticks[0][1], "start")
    ticks[-1] = (ticks[-1][0], ticks[-1][1], "end")
    for e in range(lo, hi):
        for k in range(2, 10):
            out.append(vline(pc(fx(k * 10 ** e)), base, base + 3, "axis minor"))
    out.append(axis_time(ticks, base))
    words = ("median rtt open per relay, last 24 h, log scale" if not narrow else
             "median rtt open per relay in ms, last 24 h, log scale") + " · bars: share of the relays of the network, 4 bins a decade"
    return svg("".join(out), base + 22, (PL, PR), "ch-rtt" + (" n" if narrow else ""), "Round trip time across relays", uid,
               below=esc(words).replace(" \u00b7", "&nbsp;\u00b7"))


def rtt_parts(d):
    rows = []
    for net in ("clearnet", "tor"):
        v = d[net]
        rows.append([net, n(len(v))] + [q(f"{pct(v, p) * 1000:,.0f}", "ms") for p in (.5, .95, .99)] + [q(f"{v[-1] * 1000:,.0f}", "ms")])
    bins = []
    cnt = {net: rtt_bins(d[net]) for net in ("clearnet", "tor")}
    nbin = len(cnt["clearnet"])
    for k in range(nbin):
        rng = (f'{rtt_edge(k):,.0f}<span class="unit"> to </span>{rtt_edge(k + 1):,.0f}<span class="unit"> ms</span>')
        cells = [rng]
        for net in ("clearnet", "tor"):
            c = cnt[net][k]
            cells += [n(c), q(f"{c / len(d[net]) * 100:.1f}", "%")]
        bins.append(cells)
    return {"table": table(["Network", "Relays", "p50", "p95", "p99", "max"], rows, num_cols=(1, 2, 3, 4, 5),
                           caption="Active relays with at least one ok open check in the last 24 h.")
                     + table(["Median rtt", "clearnet, relays", "clearnet, share", "tor, relays", "tor, share"], bins, num_cols=(1, 2, 3, 4),
                             caption="The bars: 4 bins a decade, the same in the wide and the narrow form. The first bin holds "
                                     "every relay under 18 ms, the last every relay over 5,623 ms.".replace("18", '<span class="d">18</span>').replace("5,623", '<span class="d">5,623</span>'))}


# =====================================================================================
# form 6: overlap of the top relays (an HTML table with the ramp)
# =====================================================================================
MX = 21           # a cell of the matrix with its gap, px
MX_LAB = 184      # the names of the relays at its left
MX_EV = 88        # their events at its right


def ramp_key(words):
    scale = "".join(f'<span class="q q{i}">{lo} to {lo + 19.9 if lo < 80 else 100:g}</span>' for i, lo in zip(range(1, 6), range(0, 100, 20)))
    return f'<p class="chart-key ramp-key"><span>{words}</span> {scale}</p>'


def overlap_dense(d):
    """The matrix of more relays than a table with a number in each cell can hold: one square per pair in five steps
    of the ramp, one path per row and step, so 870 pairs are 150 marks. It has one size: a narrow box scrolls it."""
    rel, top = d["relays"], 20
    N = len(rel)
    side = MX * N
    out = []
    for c in range(N):
        out.append(txt(num(MX_LAB + MX * (c + .5)), top - 7, f"{c + 1}", "tick", "middle"))
    for r, name in enumerate(rel):
        y = top + MX * r
        out.append(T("text", span(f"{r + 1} ", "tick") + esc(name), x=num(MX_LAB - 8), y=num(y + 14), cls="lab sm", text_anchor="end"))
        steps = {}
        for c, s in enumerate(d["share"][r]):
            if s is not None:
                steps.setdefault(min(int(s * 5), 4) + 1, []).append(c)
        for k, cols in sorted(steps.items()):
            path = "".join(f"M{MX_LAB + MX * c} {y}h{MX - 2}v{MX - 2}h-{MX - 2}z" for c in cols)
            out.append(f'<path d="{path}" class="q{k}"/>')
        out.append(txt(num(MX_LAB + side + MX_EV - 2), y + 14, n(d["sightings"][r]), "val sm", "end"))
    out.append(txt(num(MX_LAB + side + MX_EV - 2), top - 7, "events", "tick", "end"))
    W_, H_ = MX_LAB + side + MX_EV, top + side
    return (f'<div class="scroll-x" tabindex="0"><svg class="ch ch-mx" width="{W_}" height="{H_}" role="img" '
            f'aria-label="Of the events of each of {N} relays, the share also seen on each of the others">{"".join(out)}</svg></div>'
            + ramp_key(f'Of the events of the relay at the left, the share, in %, also seen on the relay of the column, {rich_html(d["window"])}:'))


def overlap_html(d):
    rel = d["relays"]
    if len(rel) > 12:
        return overlap_dense(d)
    head = "".join(f'<th class="num" scope="col"><span class="d">{i + 1}</span></th>' for i in range(len(rel)))
    body = []
    for r, name in enumerate(rel):
        cells = []
        for c in range(len(rel)):
            s = d["share"][r][c]
            if s is None:
                cells.append('<td class="diag"><span class="muted">–</span></td>')
                continue
            qn = min(int(s * 5), 4) + 1
            cells.append(f'<td class="q q{qn}" title="{esc(name)}: {s * 100:.1f} % of its events are also on {esc(rel[c])}">{s * 100:.1f}</td>')
        body.append(f'<tr><th scope="row"><span class="d muted">{r + 1}</span> <span class="d">{esc(name)}</span></th>{"".join(cells)}'
                    f'<td class="num ev">{n(d["sightings"][r])}</td></tr>')
    return (f'<div class="scroll-x" tabindex="0"><table class="ch-matrix"><thead><tr><th>Of the events of this relay …</th>{head}'
            f'<th class="num ev">Events, {rich_html(d["window"])}</th></tr></thead><tbody>{"".join(body)}</tbody></table></div>'
            + ramp_key(f'… the share, in %, also seen on relay <span class="d">1</span> to <span class="d">{len(rel)}</span>, {rich_html(d["window"])}:'))


# =====================================================================================
# small forms
# =====================================================================================
def meter_html(d, uid):
    """The one meter of base.css: ok solid, none an outline, unknown the hatch; a part that is not zero is 6 px or more
    (the hatch 10 px), and the parts fill the meter exactly."""
    seen, ann, ns, unk = d["served"], d.get("announced", 0), d["absent"], d["unknown"]
    tot = seen + ann + ns + unk
    why = ", ".join(f"{k} {n(v)}" for k, v in d.get("reasons", {}).items())
    parts = [("ok", seen, f"served {seen:,}"), ("open", ann, f"announced {ann:,}"), ("none", ns, f"absent {ns:,}"),
             ("unknown", unk, f"unknown {unk:,}" + (f" · {why}" if why else ""))]
    bar = "".join(f'<i class="{c} {fmt.share_cls(v, tot)}" title="{esc(t)}"></i>' for c, v, t in parts if v)
    s = f'<div class="meter" role="img" aria-label="Presence over {tot:,} collected relays">{bar}</div>'

    def item(state, word, v):
        return (f'<span class="kp">{state_html(state, word)} <span class="d">{n(v)}</span> '
                f'<span class="unit">(</span>{q(f"{v / tot * 100:.1f}", "%")}<span class="unit">)</span></span>')
    reasons = "".join(f'<span class="kp"><code>{esc(k)}</code> <span class="d">{n(v)}</span></span>' for k, v in d.get("reasons", {}).items())
    legend = (f'<p class="chart-key meter-key">{item("ok", "served", seen)}'
              + (item("open", "announced", ann) if ann else "") + f'{item("none", "absent", ns)}'
              f'{item("unknown", "unknown", unk)}</p>'
              + (f'<p class="chart-key meter-key"><span class="unit">unknown, by reason:</span> {reasons}</p>' if reasons else ""))
    return s + legend


def spark(vals, uid):
    W, H = 112, 22
    nv = len(vals)
    known = [v for v in vals if v is not None]
    top = max(known) * 1.1
    xs = lambda i: 2 + i * (W - 6) / (nv - 1)
    ys = lambda v: H - 2 - v / top * (H - 5)
    out = [f'<line x1="0" x2="{W}" y1="{H - 1.5}" y2="{H - 1.5}" class="axis"/>']
    segs, cur = [], []
    for i, v in enumerate(vals):
        if v is None:
            if cur:
                segs.append(cur)
            cur = []
        else:
            cur.append((xs(i), ys(v)))
    if cur:
        segs.append(cur)
    for s in segs:
        out.append('<path d="M' + " L".join(f"{x:.1f} {y:.1f}" for x, y in s) + '" class="line c-ink"/>')
    last = next((k for k in range(nv - 1, -1, -1) if vals[k] is not None))
    if last == nv - 1:
        out.append(f'<circle cx="{xs(last):.1f}" cy="{ys(vals[last]):.1f}" r="2.5" class="mk c-ink"/>')
    return f'<svg class="ch ch-spark" width="{W}" height="{H}" viewBox="0 0 {W} {H}" aria-hidden="true">{pattern(uid)}{"".join(out)}</svg>'


def small(d, uid):
    """The periods of one number as small columns, under the number itself: no axis, no words, one value under a pointer.
    A period with no value is an empty place."""
    vals, H = d["values"], 40
    nv, top = len(vals), max(v for v in vals if v is not None)
    out = [pattern(uid)]
    for i, (label, v) in enumerate(zip(d["labels"], vals)):
        x, w = pc((i + .1) / nv), pc(.8 / nv)
        if v is not None:
            h = max(v / top * H, 1)
            out.append(T("rect", title(f"{label} · {v:,}"), x=x, y=num(H - h), width=w, height=num(h), cls="bar"))
    out.append(hline(H + .5, "0", "100%", "axis"))
    return (f'<svg class="ch ch-mult" width="100%" height="{H + 1}" role="img" aria-label="{esc(d["what"])}">' + "".join(out) + "</svg>")


def small_table(d):
    rows = [[label, (d["none"], "w unk") if v is None else n(v)] for label, v in zip(d["labels"], d["values"])]
    return table([d.get("col_label", "Month"), esc(d["what"])], rows, num_cols=(1,))


def sparks_html(rows, uid):
    """The relays list with a sparkline, in the list form of the product (table.rows: a list under 640 px).
    Sorted by sightings_24h; a relay with no session in the window sorts last and reads "no session", never 0."""
    body = []
    rows = sorted(rows, key=lambda r: (r[4] is None, -(r[4] or 0)))
    for k, (relay, state, method, vals, last) in enumerate(rows):
        st = {"active": "ok", "down": "down"}[state]
        lastc = ('<td class="num" data-k="24 h"><span class="unk">no session</span></td>' if last is None
                 else f'<td class="num" data-k="24 h">{n(last)}</td>')
        body.append(f'<tr><td class="lead">{fmt.relay(relay)}</td><td class="state {st} r">{signs.state_sign(st)}{esc(state)}</td>'
                    f'<td data-k="history">{esc(method)}</td>'
                    f'<td class="spark" data-k="per day, 14 days">{spark(vals, f"{uid}-{k}")}</td>{lastc}</tr>')
    return ('<table class="tbl rows list ch-sparks"><thead><tr><th>Relay</th><th>State</th><th>History</th>'
            '<th>Sightings per day, <span class="d">05-20</span> to <span class="d">06-02</span></th><th class="num">24 h</th></tr></thead><tbody>'
            + "".join(body) + "</tbody></table>")


def state_fig(d, uid):
    k = d["kind"]
    if k == "error":
        return ('<div class="notice err ch-state">' + signs.use("mark-err", "mark err") + '<span class="sr">Error: </span><div><p><b>The engine does not answer.</b> '
                'ClickHouse at <code>http://clickhouse:8123</code> refused the connection at <span class="d">09:14:03</span> UTC.</p>'
                '<p>Nothing is drawn: an empty chart would read as zero. Ways forward: <code>bigbrotr doctor</code></p></div></div>')
    H = 26
    out = [hline(4.5, "0", "100%", "axis"), txt("-8", 8.5, "0", "tick", "end")]
    for i, lab in enumerate(("06-01", "06-02", "06-03")):
        out.append(T("text", esc(lab), x=pc(i / 2), y="21", cls="tick", text_anchor=None if i == 0 else ("end" if i == 2 else "middle")))
    if k == "empty":
        out.append('<svg x="0" y="2" width="100%" height="4" viewBox="0 0 10 4" preserveAspectRatio="none" overflow="visible"><path d="M0 2 L10 2" class="line c-ink"/></svg>')
        out.append(at("100%", 4, '<circle r="3.5" class="mk"/>', "c-ink"))
        field = ('<div class="ch-field in"><div class="ch-msg"><b>No sightings in this period.</b>'
                 '<span>Sessions covered all of it: this is a measured <span class="d">0</span>.</span></div></div>')
    else:
        field = ('<div class="ch-field hatch in"><div class="ch-msg"><b>Not recorded.</b>'
                 f'<span>{rich_html("No session covers 2027-06-01 08:20 UTC to now.")}</span></div></div>')
    return field + svg("".join(out), H, (28, 0), "ch-state", "Chart state", uid)


def rounds(d, uid, narrow):
    checks = d["checks"]
    nr = len(d["cells"][checks[0]])
    PL = 52
    pmin = plot(narrow, PL)
    RH = 18
    out = []
    y = 4
    for ck in checks:
        out.append(T("text", esc(ck), x=-PL, y=num(y + 10), cls="lab sm"))
        hourly = ck in ("nip11", "dns", "tls")
        run = None                       # a run of unknown rounds: one hatched rect, from its first round to the end of its last
        cells = d["cells"][ck]
        late = []                        # the hatch of a row is drawn over its cells: no cell covers a part of it
        for i, res in enumerate(cells + [None]):
            span_ = 12 if hourly else 1
            if res == "unknown":
                if run is None:
                    run = [i, i + span_]
                else:
                    run[1] = i + span_
                continue
            if res is not None or i == len(cells):
                if run is not None:
                    a = d["day"] + timedelta(minutes=d["h0"] * 60 + run[0] * d["step"])
                    b = d["day"] + timedelta(minutes=d["h0"] * 60 + run[1] * d["step"])
                    tip = f"{ck} · {a:%H:%M} to {b:%H:%M} UTC · unknown · local_network"
                    late.append(span_rect(run[0] / nr, run[1] / nr, y, CH, "hatchbox", (.5, .5), hatch(uid), tip))
                    run = None
            if res is None or i == len(cells):
                continue
            f0 = i / nr
            f1 = f0 + 1 / nr
            tm = d["day"] + timedelta(minutes=d["h0"] * 60 + i * d["step"])
            tip = f"{ck} · {tm:%Y-%m-%d %H:%M} UTC · {res}" + {"fail": " · timeout", "skip": " · not_reached"}.get(res, "")
            if res == "ok":
                out.append(span_rect(f0, f1, y + OKPAD, CH - 2 * OKPAD, "cell-full", (.5, .5), None, tip))
            elif res == "fail":
                out.append(span_rect(f0, f1, y + .75, CH - 1.5, "cell-ring", (1.25, 1.25), None, tip))
            else:                        # skip: not looked at; a run of skip rounds is one hatched block, at least 10 px
                if i > 0 and cells[i - 1] == "skip":
                    continue
                j = i
                while j + 1 < len(cells) and cells[j + 1] == "skip":
                    j += 1
                if j > i:
                    t1 = d["day"] + timedelta(minutes=d["h0"] * 60 + j * d["step"])
                    tip = f"{ck} · {tm:%Y-%m-%d %H:%M} to {t1:%H:%M} UTC · skip · not_reached"
                f1 = (j + 1) / nr
                # HATCH_MIN px at least, centred, and out to whole rounds: a round beside it is whole or under it
                mid, half, stp = pc((f0 + f1) / 2), f"max({HATCH_MIN / 2 + .5}px, {pc((f1 - f0) / 2)})", pc(1 / nr)
                a_, b_ = f"round(down, calc({mid} - {half}), {stp})", f"round(up, calc({mid} + {half}), {stp})"
                sx, sw = f"calc({a_} + .5px)", f"calc({b_} - {a_} - 1px)"
                late.append(rect(sx, sw, y, CH, "plate"))
                late.append(rect(sx, sw, y, CH, "hatchbox", title(tip), hatch(uid)))
        out += late
        y += RH
    base = y + 2.5
    out.append(hline(base, "0", "100%", "axis"))
    ticks = []
    for h in range(d["h0"], d["h1"] + 1):
        f = (h - d["h0"]) / (d["h1"] - d["h0"])
        if narrow and h % 2:
            continue
        lab = f"{h:02d}:00"
        ticks.append((f, lab, tick_anchor(f, lab, pmin, PL, 0)))
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (PL, 0), "ch-rounds", "Rounds of the census", uid,
               below=rich_html(f"{d['day']:%Y-%m-%d}, UTC · one cell per round (5 min); nip11, dns and tls run once an hour"))


# --------------------------------------------------------------------- the drawn mistakes
def mini_gap(d, uid, narrow):
    pts = d["pts"]
    nv = len(pts)
    plot(True, 32)
    TOP, PH = 12, 80
    top = 240
    out = [hline(TOP + PH + .5, "0", "100%", "axis"), txt("-6", TOP + PH + 4, "0", "tick", "end"), txt("-6", TOP + 4, "240", "tick", "end")]
    out.append(hline(TOP + .5, "0", "100%", "grid"))
    if d["wrong"]:
        p = "M" + " L".join(f"{i * 10:.0f} {top - (v or 0):.0f}" for i, v in pts)
    else:
        segs, cur = [], []
        for i, v in pts:
            if v is None:
                segs.append(cur) if cur else None
                cur = []
            else:
                cur.append((i * 10, top - v))
        segs.append(cur)
        p = " ".join("M" + " L".join(f"{x:.0f} {y:.0f}" for x, y in s) for s in segs if s)
        a, b = 20 / (nv - 1), 28 / (nv - 1)
        out.append(plated(pc((a + b) / 2), TOP + 30, "not recorded", "note", "middle"))
    out.append(f'<svg x="0" y="{TOP}" width="100%" height="{PH}" viewBox="0 0 {(nv - 1) * 10} {top}" preserveAspectRatio="none" overflow="visible"><path d="{p}" class="line c-ink"/></svg>')
    if d["wrong"]:              # on a ground, at the middle of the flat part: the line does not run through the words
        out.append(plated(pc(24 / (nv - 1)), TOP + PH - 8, "reads as a measured 0", "note", "middle"))
    return svg("".join(out), TOP + PH + 8, (32, 0), "ch-mini", "Gap", uid)


def mini_arrival(d, uid, narrow):
    rows = [r for r in d["ev"]["rows"] if r[1] in ("served", "announced")]
    if d["wrong"]:
        f = lambda s: s / 120
        ticks = [(0, "0", "start"), (.25, "30 s", "middle"), (.5, "60 s", "middle"), (.75, "90 s", "middle"), (1, "120 s", "end")]
    else:
        f, tk, _ = arrival_scale(d["ev"]["rows"])
        ticks = [(f(s), lab, "start" if s == 0 else ("end" if lab == "2 min" else "middle")) for s, lab in tk if lab not in ("0.1 s", "1 min")]
    out = []
    plot(True, 8, 8)
    RH = 14
    for i, (relay, cov, method, off, note) in enumerate(rows):
        yl = 6 + i * RH + .5
        out.append(hline(yl, "0", "100%", "track"))
        out.append(at(pc(f(off)), yl, SHAPE[method].replace('r="5"', 'r="4"'), f"c-{method}", f"{relay} · {offset_text(off)}"))
    base = 6 + len(rows) * RH + .5
    out.append(hline(base, "0", "100%", "axis"))
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (8, 8), "ch-mini", "Arrival, scale", uid)


def mini_cells(d, uid, narrow):
    h = d["health"]
    out = []
    plot(True, 84)
    y = 2
    days = h["days"][10:28]
    for ck in ("open", "read", "write_stored"):
        out.append(T("text", esc(ck), x="-84", y=num(y + 10), cls="lab sm"))
        cells = h["cells"][ck][10:28]
        if d["wrong"]:
            for i, c in enumerate(cells):
                cls = {"full": "w-ok", "half": "w-err", "ring": "w-err", "dots": "w-unk", "skip": "w-unk"}[day_form(c)]
                out.append(span_rect(i / 18, (i + 1) / 18, y, CH, cls, (1, 1)))
        else:
            out.append(cell_row(uid, days, cells, y, NARROW_MIN - 84))
        y += 18
    return svg("".join(out), y, (84, 0), "ch-mini", "Day cells", uid)


# =====================================================================================
# palette exhibits (they hold measured values: wrapped as palette-data)
# =====================================================================================
def palette_swatches(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        cells = []
        for r in t["rows"]:
            k = r["token"]
            cells.append(f'<div class="pal-sw"><i class="chip" style="background:var(--{k})"></i>'
                         f'<div class="name"><code>--{k}</code> <span class="d">{esc(MEANING[k])}</span></div>'
                         f'<div class="val">{r["hex"]}</div><div class="vals"><span class="unit">on bg</span><span>{r["bg"]:.2f}</span>'
                         f'<span class="unit">on surface</span><span>{r["surface"]:.2f}</span></div></div>')
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>categorical, in slot order</span></div>'
                   f'<div class="pal-grid">{"".join(cells)}</div></div>')
    # the honest margin: the lowest contrast of a mark on a ground, measured
    low = min((min((r["bg"], "the page ground, <code>--bg</code>"), (r["surface"], "the surface, <code>--surface</code>")), name, r["token"])
              for name in ("light", "dark") for r in m[name]["rows"])
    (cr, ground), theme, token = low
    margin = cr - MARK
    say = ("it passes the 3:1 floor with no margin" if margin < 0.05 else f"it passes the 3:1 floor by {margin:.2f}")
    note = (f'<p class="cap pal-margin">The lowest contrast of a mark is <code>--{token}</code> on {ground} in {theme}: '
            f'{cr:.2f}:1 ({cr:.4f} before rounding). {say[0].upper() + say[1:]}.</p>')
    return '<div class="pair">' + "".join(out) + "</div>" + note


def palette_measured(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        rows = []
        for r in t["rows"]:
            ok = (min(r["bg"], r["surface"]) >= MARK and r["band"] and r["chroma"] and (r["token"] == "d-other" or r["state"][0] >= 15)
                  and (r["C"] < 0.05 or r["accent_hue"] >= ACCENT_HUE))
            rows.append(f'<tr><td><i class="chip" style="background:var(--{r["token"]})"></i><code>--{r["token"]}</code></td><td>{esc(DIMENSION[r["token"]])}: <span class="d">{esc(MEANING[r["token"]])}</span></td>'
                        f'<td class="d">{r["hex"]}</td><td class="num">{r["L"]:.3f}</td><td class="num">{r["C"]:.3f}</td><td class="num">{r["H"]:.0f}</td>'
                        f'<td class="num">{r["bg"]:.2f}</td><td class="num">{r["surface"]:.2f}</td>'
                        f'<td class="num">{r["state"][0]:.1f} <span class="unit">to --{r["state"][1]}</span></td>'
                        f'<td class="num">{r["accent_hue"]:.0f}°</td>'
                        f'<td class="{"pass" if ok else "fail"}">{PASS if ok else FAIL}</td></tr>')
        checks = []
        for what, v, (d, a, b), fl in t["checks"]:
            res = "" if fl is None else (f'<td class="pass">{PASS}</td>' if d >= fl else f'<td class="fail">{FAIL}</td>')
            if fl is None:
                res = '<td class="muted">reported</td>'
            checks.append(f'<tr><td>{what}</td><td>{VISION_NAME[v]}</td><td><code>--{a}</code>&nbsp;· <code>--{b}</code></td>'
                          f'<td class="num">{d:.1f}</td><td class="num">{"" if fl is None else f"{fl:g}"}</td>{res}</tr>')
        t1 = labelled(f'<table class="spec pal-tbl"><thead><tr><th>Token</th><th>Meaning</th><th>Value</th>'
                      f'<th class="num">L</th><th class="num">C</th><th class="num">H</th><th class="num">on bg</th><th class="num">on surface</th>'
                      f'<th class="num">distance to nearest state</th><th class="num">hue from accent</th><th>Result</th></tr></thead><tbody>{"".join(rows)}</tbody></table>')
        t2 = labelled(f'<table class="spec pal-tbl"><thead><tr><th>Pairs</th><th>Vision</th><th>Worst pair</th><th class="num">Distance</th>'
                      f'<th class="num">Floor</th><th>Result</th></tr></thead><tbody>{"".join(checks)}</tbody></table>')
        out.append(f'<div class="stage pal-theme" data-theme="{name}"><div class="label"><span>{name}: each colour, then the worst pairs</span><span>computed from tokens.css</span></div>'
                   f'<div class="scroll-x" tabindex="0">{t1}</div><div class="scroll-x" tabindex="0">{t2}</div></div>')
        # the full matrices
        mats = []
        for v in VISIONS:
            fl = FLOOR[v]
            head = "".join(f'<th><i class="chip sm {"sim-" + v if v != "normal" else ""}" style="background:var(--{k})"></i></th>' for k in CAT)
            body = []
            for i, a in enumerate(CAT):
                cells = []
                for j, b in enumerate(CAT):
                    dv = t["mats"][v][i][j]
                    if dv is None:
                        cells.append('<td class="diag"></td>')
                    else:
                        cells.append(f'<td class="{"low" if dv < fl else ""}">{dv:.0f}</td>')
                body.append(f'<tr><th><i class="chip sm {"sim-" + v if v != "normal" else ""}" style="background:var(--{a})"></i></th>{"".join(cells)}</tr>')
            nlow = sum(1 for i in range(7) for j in range(i + 1, 7) if t["mats"][v][i][j] < fl)
            mats.append(f'<div class="pal-mat"><p><b>{VISION_NAME[v]}</b> <span class="muted">floor {fl:g}</span></p>'
                        f'<table><thead><tr><th></th>{head}</tr></thead><tbody>{"".join(body)}</tbody></table>'
                        f'<p class="muted">{nlow} of 21 pairs under the floor</p></div>')
        out.append(f'<div class="stage pal-mats" data-theme="{name}"><div class="label"><span>{name}: every pair, <span class="unit">OKLab ΔE ×100</span></span><span>under the floor: marked</span></div><div class="pal-mat-row">{"".join(mats)}</div></div>')
    return "".join(out)


def palette_sim(m):
    filters = ""
    for v in ("protan", "deutan", "tritan"):
        mat = MACHADO[v]
        vals = " ".join(f"{x:.6f}" for row in mat for x in (row + [0, 0])) + " 0 0 0 1 0"
        vals = " ".join(f"{x:.6f}" for row in mat for x in (*row, 0, 0)) + " 0 0 0 1 0"
        filters += f'<filter id="sim-{v}" color-interpolation-filters="linearRGB"><feColorMatrix type="matrix" values="{vals}"/></filter>'
    defs = f'<svg class="sr" width="0" height="0" aria-hidden="true">{filters}</svg>'
    out = [defs]
    for name in ("light", "dark"):
        rows = []
        for v in VISIONS:
            chips = "".join(f'<i class="strip {"sim-" + v if v != "normal" else ""}" style="background:var(--{k})"></i>' for k in CAT)
            rows.append(f'<div class="pal-sim"><span>{VISION_NAME[v]}</span><div>{chips}</div></div>')
        ramp = "".join(f'<i class="strip" style="background:var(--{q})"></i>' for q in RAMP)
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>d1 … d6, d-other</span></div>{"".join(rows)}</div>')
    return '<div class="pair">' + "".join(out[1:]) + "</div>" + out[0]


def palette_ramp(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        cells = []
        prev = None
        for r in t["ramp"]:      # one figure per line, so the captions of two steps never run together
            dl = "–" if prev is None else f'{abs(r["L"] - prev):.3f}'
            prev = r["L"]
            cells.append(f'<div class="pal-q"><div class="q {r["token"]}">{r["text"]:.1f}<span class="unit">:1</span></div>'
                         f'<div class="name"><code>--{r["token"]}</code></div><div class="val">{r["hex"]}</div>'
                         f'<div class="vals"><span class="unit">L</span><span>{r["L"]:.3f}</span><span class="unit">ΔL</span><span>{dl}</span>'
                         f'<span class="unit">surface</span><span>{r["surface"]:.2f}</span><span class="unit">bg</span><span>{r["bg"]:.2f}</span></div></div>')
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>sequential, one hue; the figure in each step is its text contrast</span></div>'
                   f'<div class="pal-ramp">{"".join(cells)}</div></div>')
    return '<div class="pair">' + "".join(out) + "</div>"



# =====================================================================================
# forms of the event, events and author pages
# =====================================================================================
MONTH_SHORT = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split()


def months(d, uid, narrow):
    """Columns per month (the activity of an author, a statistics question). Up to 14 months have a tick each, more of
    them one at each January; the last month always has one. "low": the months with low coverage, hatched with their
    height; a month with no value (None) is an empty place with the words of "missing", in it or under the axis."""
    ms, vals, low = d["months"], d["values"], d.get("low", ())
    nm = len(ms)
    PL = 44 if not narrow else 40
    PR = 0 if narrow else (112 if d.get("partial_last") and nm <= 14 else 96)
    pmin = plot(narrow, PL, PR)
    TOP, PH = (24, 110) if narrow else (24 if None in vals else 12, d.get("height", 120))
    top, step = nice_max(max(v for v in vals if v is not None) * 1.04, 3)
    scale, unit = (1e6, "M") if top >= 3e6 else ((1e3, "k") if top >= 3e4 else (1, ""))
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(sy(v)) + .5
        lab = qsvg(f"{v / scale:,.1f}".removesuffix(".0"), unit, None) if v and unit else f"{v:,.0f}"
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(T("text", lab, x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    empty = ""
    gap = [i for i, v in enumerate(vals) if v is None]
    if gap:
        words = d.get("missing", "not recorded")
        a, b = gap[0] / nm, (gap[-1] + 1) / nm
        if (b - a) * pmin >= rich_w(words) + 18:
            out.append(T("text", rich_svg(words), x=pc((a + b) / 2), y=num(TOP + PH / 2 + 4), text_anchor="middle", cls="note halo"))
        else:
            empty = f"no number: {ms[gap[0]]} to {ms[gap[-1]]} ({words})"
    for i, (m, v) in enumerate(zip(ms, vals)):
        c = (i + .5) / nm
        wide = .74 if low else .62                        # a hatched column holds two strokes at the smallest box
        bx, bw = pc(c - wide / 2 / nm), pc(wide / nm)
        part = i == nm - 1 and d.get("partial_last")      # the month so far: outlined, with its words
        if v:
            words = part or ("low coverage" if m in low else "")
            tip = f"{m} · {v:,} {d.get('tip', 'events')}" + (f" · {words}" if words else "")
            shape = dict(cls="hatchbox", fill=hatch(uid)) if m in low else dict(cls="bar-part" if part else "bar")
            out.append(T("rect", title(tip), x=bx, y=num(sy(v) + (.5 if part else 0)), width=bw,
                         height=num(v / top * PH - (.5 if part else 0)), **shape))
    last = vals[-1]
    lab = span(f"{last:,}", "val") + (span(" so far", "word") if d.get("partial_last") else "")
    if narrow:
        out.append(T("text", lab, x="100%", dx="-1", y=num(TOP - 8), text_anchor="end"))
    else:
        out.append(T("text", lab, x="100%", dx="10", y=num(sy(last) + 4)))
    base = TOP + PH + .5
    ticks = []
    if nm <= 14:                                          # a name for each month, the year with the first and each January
        each = 1 if not narrow else 3
        for i, m in enumerate(ms):
            name, f = MONTH_SHORT[int(m[5:]) - 1], (i + .5) / nm
            year = f"\n{m[:4]}" if (i == 0 or m.endswith("-01")) and not narrow else ""
            if (nm - 1 - i) % each == 0:
                ticks.append((f, name + year, tick_anchor(f, name, pmin, PL, PR), i == nm - 1))
    else:
        for i, m in enumerate(ms[:-1]):
            if m.endswith("-01") and (nm - 1 - i) * pmin / nm >= 56:
                ticks.append(((i + .5) / nm, m[:4], "middle"))
        # wide: the right gutter holds the last label, so the tick stands under its own bar
        ticks.append(((nm - .5) / nm, ms[-1], "middle" if not narrow else tick_anchor((nm - .5) / nm, ms[-1], pmin), True))
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + (36 if any("\n" in t[1] for t in ticks) else 22), (PL, PR), "ch-cols" + (" n" if narrow else ""), d.get("what", "Events per month"), uid,
               above=d.get("above", "events"), below=rich_html(" · ".join([d.get("below", "created_at month (UTC)")] + [empty] * bool(empty))))


def months_parts(d):
    rows = []
    more = d.get("more", [])
    for i, (m, v) in enumerate(zip(d["months"], d["values"])):
        if v is None:
            rows.append({"key": m, "words": rich_html(d.get("missing", "not recorded"))})
            continue
        note = d.get("partial_last", "") if i == len(d["months"]) - 1 else "low coverage" if m in d.get("low", ()) else ""
        rows.append([m, n(v), *(n(values[i]) for _, values in more), (rich_html(note or ""), "w muted")])
    heads = [d.get("col_month", "Month"), d.get("col_value", "Events"), *(name for name, _ in more), "Note"]
    return {"table": table(heads, rows, num_cols=tuple(range(1, 2 + len(more))))}


# =====================================================================================
# forms of the relays, relay, coverage and map pages
# =====================================================================================
OUTCOMES = [("answered", "seg-ans"), ("limited", "seg-lim"), ("refused", "seg-ref"), ("failed", "seg-fail")]
SEG_MIN = 2     # a part of a day that is not zero is at least 2 px high


def relay_health(d, uid, narrow):
    """The health of one relay over 30 days (web.md#relay): the census rounds of each day by outcome (answered,
    limited, refused, failed), then the daily medians of the open and read checks. The unknown rounds of a day are the
    hatch; a day with no round (the census did not look) is an empty place, and the words stand in it or under the axis.
    gap_words names a run of days with rounds and no open time."""
    days, rounds = d["days"], d["rounds"]
    nd = len(days)
    PL, PR = (44, 112) if not narrow else (40, 0)
    pmin = plot(narrow, PL, PR)
    SH, TOP = 40, 4
    out, stopped = [], []
    for i, r in enumerate(rounds):
        f0, f1 = i / nd, (i + 1) / nd
        x, w = pc((f0 + f1) / 2 - .31 / nd), pc(.62 / nd)
        c0, c1 = f0 + .19 / nd, f1 - .19 / nd          # the column: .62 of the day, at least HATCH_MIN px when hatched
        if r is None:
            stopped.append(f"{days[i]:%m-%d}")
            continue
        total = sum(r.values())
        tip = f"{days[i]:%Y-%m-%d} · " + " · ".join(f"{k} {r[k]}" for k in ("answered", "limited", "refused", "failed", "unknown"))
        parts = [(k, c, r[k]) for k, c in OUTCOMES + [("unknown", "hatchbox")] if r[k]]
        hs = [max(UNK_H if k == "unknown" else SEG_MIN, v / total * SH) if k != "answered" else v / total * SH for k, c, v in parts]
        extra = sum(hs) - SH                         # the small parts took their 2 px from the answered part
        if extra > 0 and parts[0][0] == "answered":
            hs[0] -= extra
        y = TOP + SH
        for (k, c, v), h in zip(parts, hs):
            y -= h
            if k == "unknown":
                out.append(span_rect(c0, c1, y, h, "plate", (0, 0), None, None, minw=HATCH_MIN))
                out.append(span_rect(c0, c1, y, h, "hatchbox", (0, 0), hatch(uid + "a"), tip, minw=HATCH_MIN))
            else:
                out.append(T("rect", title(tip), x=x, y=num(y), width=w, height=num(h), cls=c))
    base = TOP + SH + .5
    below = d["below"] + (f" · no round on {', '.join(stopped)} ({d['stopped']})" if stopped else "")
    out.append(hline(base, "0", "100%", "axis"))
    if not narrow:
        out.append(T("text", "rounds", x=num(-PL), y=num(TOP + SH / 2 + 4), cls="lab sm"))
        last = rounds[-1]
        out.append(T("text", span(f"{last['answered']}", "val") + span(f" of {sum(last.values())}", "word"), x="100%", dx="12", y=num(TOP + 12)))
        out.append(T("text", span("answered", "word"), x="100%", dx="12", y=num(TOP + 28)))
    if not any(v is not None for s in ("open", "read") for v in d[s]):       # no time in the window: the strip has the axis
        out.append(axis_time(day_ticks(days, pmin, 7 if not narrow else 14), base))
        return svg("".join(out), base + 22, (PL, PR), "ch-rh" + (" n" if narrow else ""), f"Census rounds of {d['relay']} per day", uid + "a",
                   above="census rounds per day, by outcome" if narrow else "", below=rich_html(below))
    strip = svg("".join(out), base + 4, (PL, PR), "ch-rh" + (" n" if narrow else ""), f"Census rounds of {d['relay']} per day", uid + "a",
                above="census rounds per day, by outcome" if narrow else "")

    out = []
    y0, PH = 8, 84
    vals = [v for s in ("open", "read") for v in d[s] if v is not None]
    top, step = nice_max(max(vals) * 1.05, 3)
    sy = lambda v: y0 + PH - v / top * PH
    for k in range(int(round(top / step)) + 1):
        v = k * step
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, f"{v:,.0f}", "tick", "end"))
    i = 0
    while i < nd:
        if d["open"][i] is None:
            j = i
            while j < nd and d["open"][j] is None:
                j += 1
            words = d["stopped"] if rounds[i] is None or not d.get("gap_words") else d["gap_words"]
            tw = len(words) * 6.4 + 12               # the words of a long run, on a plate in its middle (wide form)
            if not narrow and (j - i) / nd * pmin >= tw:   # a run with room carries its words
                mid = pc((i + j) / 2 / nd)
                out.append(T("rect", "", x=mid, y=num(y0 + PH / 2 - 10), width=num(tw), height="20",
                             transform=f"translate({num(-tw / 2)} 0)", cls="plate"))
                out.append(T("text", span(words, "word"), x=mid, y=num(y0 + PH / 2 + 4), cls="lab sm", text_anchor="middle"))
            i = j
        i += 1

    def path(series):
        segs, cur = [], []
        for k, v in enumerate(series):
            if v is None:
                if cur:
                    segs.append(cur)
                cur = []
            else:
                cur.append((k + .5, top - v))
        if cur:
            segs.append(cur)
        return " ".join("M" + " L".join(f"{x:.2f} {yv:.1f}" for x, yv in s) for s in segs)
    out.append(f'<svg x="0" y="{num(y0)}" width="100%" height="{PH}" viewBox="0 0 {nd} {top:.0f}" preserveAspectRatio="none" overflow="visible">'
               f'<path d="{path(d["read"])}" class="line l-read"/><path d="{path(d["open"])}" class="line l-open"/></svg>')
    xl = pc((nd - .5) / nd)
    have_last = d["open"][-1] is not None
    if have_last:
        yo, yr = sy(d["open"][-1]), sy(d["read"][-1])
        out.append(at(xl, yr, '<circle r="3" class="dot-read"/>'))
        out.append(at(xl, yo, '<circle r="3.5" class="dot-open"/>'))
    if not narrow and have_last:
        # each label at the y of its last point, in the order of the points; two that would meet move apart evenly
        labs = sorted([(yr + 4, "read ", d["read"][-1]), (yo + 4, "open ", d["open"][-1])])
        (ya, *ra), (yb, *rb) = labs
        if yb - ya < 14:
            m = (ya + yb) / 2
            ya, yb = m - 7, m + 7
        for yy, (word, v) in ((ya, ra), (yb, rb)):
            out.append(T("text", span(word, "word") + qsvg(f"{v:,}", "ms"), x="100%", dx="12", y=num(yy)))
    base = y0 + PH + .5
    out.append(axis_time(day_ticks(days, pmin, 7 if not narrow else 14), base))
    above = "<code>open</code> and <code>read</code>, median per day, in ms"
    if narrow and have_last:
        above += f'; on <span class="d">{days[-1]:%m-%d}</span> open {q(f"{d['open'][-1]:,}", "ms")}, read {q(f"{d['read'][-1]:,}", "ms")}'
    rtt_svg = svg("".join(out), base + 22, (PL, PR), "ch-rh" + (" n" if narrow else ""), f"Open and read times of {d['relay']}", uid + "b",
                  above=above, below=rich_html(below))
    return strip + rtt_svg


def relay_health_parts(d, uid):
    def sw(cls):
        if cls == "hatch":
            return (f'<svg class="ch ch-key" width="12" height="12" aria-hidden="true">{pattern(uid + "k")}'
                    f'<rect width="12" height="12" class="hatchbox" fill="{hatch(uid + "k")}"/></svg>')
        return f'<svg class="ch ch-key" width="12" height="12" aria-hidden="true"><rect width="12" height="12" class="{cls}"/></svg>'

    def ln(cls):
        return f'<svg class="ch ch-key" width="20" height="12" aria-hidden="true"><path d="M0 6H20" class="line {cls}"/></svg>'
    key = ('<p class="chart-key">' + "".join(f'<span class="kp">{sw(c)}{k}</span>' for k, c in OUTCOMES)
           + f'<span class="kp">{sw("hatch")}unknown</span>'
           + (f'<span class="kp">{ln("l-open")}<code>open</code></span><span class="kp">{ln("l-read")}<code>read</code></span>'
              if any(v is not None for v in d["open"]) else "") + "</p>")
    rows = []
    for day, r, o, rd in zip(d["days"], d["rounds"], d["open"], d["read"]):
        if r is None:
            rows.append({"key": day.strftime("%Y-%m-%d"), "words": esc(d["stopped"])})     # unknown, never a dash
            continue
        rows.append([day.strftime("%Y-%m-%d"), n(sum(r.values())), n(r["answered"]), n(r["limited"]), n(r["refused"]), n(r["failed"]),
                     n(r["unknown"]), q(f"{o:,}", "ms") if o is not None else ("–", "num"),
                     q(f"{rd:,}", "ms") if rd is not None else ("–", "num")])
    return {"key": key,
            "table": table(["Day", "Rounds", "Answered", "Limited", "Refused", "Failed", "Unknown", "Open, p50", "Read, p50"], rows,
                           num_cols=(1, 2, 3, 4, 5, 6, 7, 8), caption=rich_html(d["caption"]))}


def country_bars(d, uid, narrow):
    """Relays by country (web.md#map): one bar per country, the relays and their distinct addresses beside it."""
    rows = d["rows"]
    top = max(r[2] for r in rows)
    out = []
    if not narrow:
        PL = up4(int(max(tw(f"{c} {nm}", 13, "text") for c, nm, *_ in rows)) + 16)
        PR = 176
        plot(False, PL, PR)
        RH, y = 24, 4
        for code_, nm, relays, addrs in rows:
            yc = y + RH / 2
            out.append(T("text", span(code_, "v") + span(" " + nm, "word ink"), x=num(-PL), y=num(yc + 4), cls="lab"))
            out.append(span_rect(0, relays / top, yc - 6, 12, "bar", (0, 0), None, f"{code_} {nm} · {relays:,} relays on {addrs:,} addresses"))
            out.append(T("text", span(f"{relays:,}", "val") + span(" on ", "word") + span(f"{addrs:,}", "val") + span(" addresses", "word"),
                         x="100%", dx="12", y=num(yc + 4)))
            y += RH
        return svg("".join(out), y + 4, (PL, PR), "ch-geo", d["what"], uid, below=rich_html(d["below"]))
    RH, y = 36, 0
    plot(True)
    for code_, nm, relays, addrs in rows:
        out.append(T("text", span(code_, "v") + span(" " + nm, "word ink"), x="0", y=num(y + 14), cls="lab"))
        out.append(T("text", span(f"{relays:,}", "val"), x="100%", y=num(y + 14), text_anchor="end"))
        out.append(span_rect(0, relays / top, y + 20, 8, "bar", (0, 0), None, f"{code_} {nm} · {relays:,} relays on {addrs:,} addresses"))
        y += RH
    return svg("".join(out), y, (0, 0), "ch-geo n", d["what"], uid, above="relays; the addresses are in the numbers below",
               below=rich_html(d["below"]))


def country_bars_parts(d, uid):
    """The numbers: each country of the chart, the other countries, and the addresses with no answer."""
    rows = [[f'<span class="d">{esc(c)}</span>', esc(nm), n(r), n(ad)] for c, nm, r, ad in d["rows"]]
    oc, orl, oad = d["other"]
    rows.append([(f"{n(oc)} more", "muted"), "countries", n(orl), n(oad)])
    rows.append([(state_html("unknown", "none", value=False), "nowrap"), "not in the geo database",
                 n(d["no_geo"][0]), n(d["no_geo"][1])])
    return {"caption": d["caption"],
            "table": table(["Country", "Name", "Relays", "Addresses"], rows, num_cols=(2, 3))}



# =====================================================================================
# forms of the statistics pages
# =====================================================================================
def hbars(d, uid, narrow):
    """Bars per period or per bin, one row each: the name on the left, the bar from zero, the exact count at its
    end. A row may be marked: "low" (low coverage: hatched to its value, with the words), "open" (the
    period so far: the outline only), "nr" (not recorded: a short hatched stub with the words, never a zero and never a length)."""
    rows = d["rows"]                       # (label, value or None, mark, note)

    def worded(s):                         # a label with words: the text face, its numbers in mono
        return re.search(r"[a-z<]", s.replace("`", "")) is not None

    def lw(s):
        return rich_w(s) if worded(s) else tw(s, 13, "mono")
    labw = max(lw(r[0]) for r in rows)
    PL = up4(int(labw) + 14)

    def vtext(r):
        return "not recorded" if r[2] == "nr" else f"{r[1]:,}"

    def vw(r):
        return tw(vtext(r), 12, "text" if r[2] == "nr" else "mono")
    valw = max(vw(r) for r in rows)
    notes = [r[3] for r in rows if r[3] and r[2] != "nr"]
    notew = max((rich_w(x) for x in notes), default=0)
    PR = up4(int(valw) + 10 if narrow else int(valw + (notew + 12 if notew else 0)) + 10)
    plot(narrow, PL, PR)
    top = max(r[1] for r in rows if r[1] is not None)
    RH, BH, TOP = 24, 14, 2
    out, y = [], TOP
    for label, v, mark, note in rows:
        yb = y + (RH - BH) / 2
        yt = y + RH / 2 + 4.5
        tip = f"{label} · " + ("not recorded" if mark == "nr" else f"{v:,} {d.get('tip', 'events')}") + (f" · {note}" if note else "")
        below = narrow and note and mark != "nr"
        out.append(vline("0", y, yb + BH + 3 if below else y + RH, "axis"))   # the zero line stops before a note under a bar
        out.append(T("text", title(tip.replace("`", "")) + (rich_svg(label) if worded(label) else esc(label)), x=num(-PL), y=num(yt),
                     cls="word ink" if worded(label) else "lab"))
        if mark == "nr":
            # a short stub, never a length on the scale: a hatch is no value (SPEC §6)
            out.append(hrect((0, 0), (0, 28), yb, BH, "hatchbox", hatch(uid)))
            out.append(T("text", esc("not recorded"), x="0", dx="36", y=num(yt), cls="note"))
        else:
            f = v / top
            if mark == "low":                  # web.md#stats: a month with low coverage is drawn hatched, with its words
                out.append(hrect((0, 0), (f, 0), yb, BH, "hatchbox", hatch(uid)))
            elif mark == "open":
                out.append(hrect((0, .5), (f, -.5), yb + .5, BH - 1, "bar-part"))
            else:
                out.append(hrect((0, 0), (f, 0), yb, BH, "bar"))
            out.append(T("text", esc(f"{v:,}"), x="100%", dx="8", y=num(yt), cls="val"))
            if note and not narrow:
                out.append(T("text", rich_svg(note), x="100%", dx=num(8 + vw((label, v, mark)) + 12), y=num(yt), cls="note"))
            elif note:
                y += 18
                out.append(T("text", rich_svg(note), x="0", y=num(y + RH / 2 + 4.5), cls="note"))
        y += RH
    return svg("".join(out), y + 2, (PL, PR), "ch-hbars" + (" n" if narrow else ""), d["what"], uid,
               above=rich_html(d.get("above", "")), below=rich_html(d.get("below", "")))


def hbars_parts(d):
    """The numbers of the chart; "more" adds columns that the chart does not draw: [(head, [value per row])]."""
    more = d.get("more", [])
    rows = []
    for i, (label, v, mark, note) in enumerate(d["rows"]):
        if mark == "nr":                       # not recorded: a hatched row with its words, never a dash
            rows.append({"key": rich_html(label), "words": "not recorded"})
            continue
        rows.append([rich_html(label), n(v), *[n(vals[i]) for _, vals in more], (rich_html(note or ""), "w muted")])
    return {"table": table([d.get("col_label", "Period"), d.get("col_value", "Events"), *[h for h, _ in more], "Note"], rows,
                           num_cols=tuple(range(1, 2 + len(more))),
                           caption=rich_html(d["caption"]) if d.get("caption") else None)}


# =====================================================================================
# forms of the pages of later stages (v0.8, v0.9, v0.10)
# =====================================================================================
# -- v0.8


# -- v0.10


# =====================================================================================
# forms of the reader's pages: the cumulative curve, stacked columns, small multiples
# =====================================================================================
def cumulative(d, uid, narrow):
    """A cumulative curve as a step line: how many relays, in order of size, hold how much of the events. x is the
    rank of the relay on a log scale (the words say "log scale"); y is the share of the events, linear from 0 to 100 %.
    A step and no slope: between two ranks nothing was measured. The marks (50 %, 90 %, 99 %) have their labels."""
    pts, total = d["points"], d["n"]              # (rank, cumulative share 0..1), rank 1..n
    lx = lambda r: math.log10(r) / math.log10(total)
    PL, PR = (44, 16) if not narrow else (40, 8)
    pmin = plot(narrow, PL, PR)
    TOP, PH = 28, 160 if not narrow else 132      # room over the plot for the words of the highest mark
    sy = lambda v: TOP + PH - v * PH
    out = []
    for v in (0, .25, .5, .75, 1):
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(T("text", "0" if v == 0 else qsvg(f"{v * 100:.0f}", "%", None), x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    W = 1000
    path = f"M0 {100 - pts[0][1] * 100:.2f}"
    for (r0, s0), (r1, s1) in zip(pts, pts[1:]):
        path += f" H{lx(r1) * W:.1f} V{100 - s1 * 100:.2f}"
    path += f" H{W}"
    out.append(f'<svg x="0" y="{TOP}" width="100%" height="{PH}" viewBox="0 0 {W} 100" preserveAspectRatio="none" overflow="visible">'
               f'<path d="{path}" class="line c-ink"/></svg>')
    for share, rank in d["marks"]:
        f = lx(rank)
        tip = f"{rank:,} relays · {share * 100:.0f} % of the events"
        out.append(vline(pc(f), sy(share), TOP + PH, "lead"))
        out.append(at(pc(f), sy(share), '<circle r="3.5" class="mk"/>', "c-ink", tip))
        lab = span(f"{rank:,}", "val") + span(" relays · " if not narrow else " · ", "word") + span(f"{share * 100:.0f}", "val") + span(" %", "u")
        if f > .6:          # near the right edge: the words stand over the line, at the left of the mark
            out.append(T("text", lab, x=pc(f), dx="-8", y=num(sy(share) - 8), cls="halo", text_anchor="end"))
        else:               # under the line, at the right of the mark: the line is higher there
            out.append(T("text", lab, x=pc(f), dx="8", y=num(sy(share) + 16), cls="halo"))
    base = TOP + PH + .5
    ticks = [(lx(r), f"{r:,}", tick_anchor(lx(r), f"{r:,}", pmin, PL, PR)) for r in (1, 10, 100, 1000)
             if r <= total and (1 - lx(r)) * pmin > tw(f"{r:,}", 12, "mono") / 2 + tw(f"{total:,}", 12, "mono") + 8]
    ticks.append((1, f"{total:,}", "end"))
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (PL, PR), "ch-cum" + (" n" if narrow else ""), d["what"], uid,
               above=rich_html(d.get("above", "share of the events seen (%)")),
               below=rich_html(d.get("below", "relays, in the order of their events; log scale")))


def cumulative_parts(d):
    marks = {rank: share for share, rank in d["marks"]}
    rows = []
    for rank, share in d["points"]:
        if rank <= 5 or rank in marks or rank == d["n"]:
            note = f"{marks[rank] * 100:.0f} % mark" if rank in marks else ""
            rows.append([n(rank), q(f"{share * 100:.1f}", "%"), (note, "w muted")])
    return {"table": table(["Relays", "Share, cumulative", "Note"], rows, num_cols=(0, 1),
                           caption=rich_html(d["caption"]) if d.get("caption") else None)}


def stacked(d, uid, narrow):
    """Stacked columns per month: the parts make a whole (the causes of the events gone). Counts start at zero. Each
    part has its colour and, at the last column, its name and its value: a colour never works alone. On a narrow box
    the names are the key over the chart."""
    months, parts = d["months"], d["parts"]           # parts: (name, [value per month])
    nm = len(months)
    totals = [sum(p[1][i] for p in parts) for i in range(nm)]
    PL = 44 if not narrow else 40
    labw = max(tw(f"{p[0]} {p[1][-1]:,}", 12, "text") for p in parts)
    PR = 0 if narrow else up4(int(labw) + 18)
    pmin = plot(narrow, PL, PR)
    TOP, PH = 12, 168 if not narrow else 132
    top, step = nice_max(max(totals) * 1.04, 3)
    scale, unit = (1e6, "M") if top >= 1e6 else ((1e3, "k") if top >= 3e3 else (1, ""))
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        lab = "0" if v == 0 else (qsvg(f"{v / scale:,.1f}".removesuffix(".0"), unit, None) if unit else f"{v:,.0f}")
        out.append(T("text", lab, x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    mids = []
    for i, m in enumerate(months):
        c = (i + .5) / nm
        bx, bw = pc(c - .31 / nm), pc(.62 / nm)
        acc = 0
        for k, (name, vals) in enumerate(parts):
            v = vals[i]
            y1, y0 = sy(acc + v), sy(acc)
            if v:
                tip = f"{m} · {name} {v:,} of {totals[i]:,}"
                look = stack_looks(d)[k]
                out.append(T("rect", title(tip), x=bx, y=num(y1 + (.5 if k else 0)), width=bw, height=num(max(y0 - y1 - (.5 if k else 0), .5)),
                             cls=look, fill=hatch(uid) if look == "hatchbox" else None))
            if i == nm - 1:
                mids.append((y0 + y1) / 2)
            acc += v
    if not narrow:
        ly = spread(mids, 15, TOP + 4, TOP + PH)
        for (name, vals), yy in zip(parts, ly):
            out.append(T("text", span(name + " ", "word ink") + span(f"{vals[-1]:,}", "val"), x="100%", dx="12", y=num(yy + 4)))
    base = TOP + PH + .5
    every = 3 if not narrow else 6
    ticks = [((i + .5) / nm, m, tick_anchor((i + .5) / nm, m, pmin, PL, PR)) for i, m in enumerate(months) if (nm - 1 - i) % every == 0]
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (PL, PR), "ch-stack" + (" n" if narrow else ""), d["what"], uid,
               above=rich_html(d.get("above", "events")), below=rich_html(d.get("below", "month (UTC)")),
               most=own_width(nm, .62, (PL, PR)))


def stack_looks(d):
    """The class of each part: the data colours in their order, or the looks that the page has for the same words (d["looks"])."""
    return d.get("looks") or [f"band cp-{k + 1}" for k in range(len(d["parts"]))]


def stacked_parts(d, uid):
    months, parts = d["months"], d["parts"]

    def sw(k, look):
        if look == "hatchbox":
            box = f'{pattern(f"{uid}k{k}")}<rect width="12" height="12" class="hatchbox" fill="{hatch(f"{uid}k{k}")}"/>'
        elif look == "cell-ring":
            box = '<rect x=".75" y=".75" width="10.5" height="10.5" class="cell-ring"/>'
        else:
            box = f'<rect width="12" height="12" class="{look}"/>'
        return f'<svg class="ch ch-key" width="12" height="12" aria-hidden="true">{box}</svg>'
    key = '<p class="chart-key">' + "".join(
        f'<span class="kp">{sw(k, look)}{esc(name)}</span>'
        for k, (look, (name, _)) in enumerate(zip(stack_looks(d), parts))) + "</p>"
    rows = [[m] + [n(vals[i]) for _, vals in parts] + [n(sum(vals[i] for _, vals in parts))] for i, m in enumerate(months)]
    return {"key": key,
            "table": d.get("table") or table([d.get("col_label", "Month")] + [esc(name) for name, _ in parts] + [d.get("col_total", "All")], rows,
                           num_cols=tuple(range(1, len(parts) + 2)),
                           caption=rich_html(d["caption"]) if d.get("caption") else None)}


def doubling(d, uid, narrow):
    """Columns on buckets that double (web.md#charts, delay): x is log time, so each column is twice as long as the one
    before it, and y is linear from zero. The parts of a column are the classes of the document, each with its colour
    and its name in the key. The buckets of the median and of the 95th percentile are named. The first column, apart,
    is what arrived before `created_at`: it has no place on the axis."""
    bks, names = d["buckets"], d["classes"]        # (from_s or None, to_s, [value per class])
    last = math.log2(bks[-1][1])
    APART = 1.6                                    # the slots of the first column and the gap after it
    N = APART + 1 + last                           # the bucket under 1 s has one slot, then one per power of two
    fx = lambda t: (APART + (0 if t == 0 else 1 + math.log2(t))) / N
    PL, PR = (44, 8) if not narrow else (40, 0)
    pmin = plot(narrow, PL, PR)
    TOP, PH = 12, 188 if not narrow else 148
    totals = [sum(v) for _, _, v in bks]
    top, step = nice_max(max(totals) * 1.04, 3)
    scale, unit = (1e6, "M") if top >= 1e6 else ((1e3, "k") if top >= 3e3 else (1, ""))
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        lab = "0" if v == 0 else (qsvg(f"{v / scale:,.1f}".removesuffix(".0"), unit, None) if unit else f"{v:,.0f}")
        out.append(T("text", lab, x=num(-8), y=num(yy + 4), cls="tick", text_anchor="end"))
    marks = []
    for (lo, hi, vals), total in zip(bks, totals):
        f0, f1 = (0, 1 / N) if lo is None else (fx(lo), fx(hi))
        gap = .1 / N
        label, y = d["label"](lo, hi), TOP + PH
        for k, v in enumerate(vals):
            if not v:
                continue
            h = max(v / top * PH, SEG_MIN)         # a part that is not zero shows
            y -= h
            tip = f"{label} · {v:,} {d.get('tip', 'events')}" + (f" · {names[k]}" if len([x for x in vals if x]) > 1 or k else "")
            out.append(T("rect", title(tip.replace("`", "")), x=pc(f0 + gap), y=num(y), width=pc(f1 - f0 - 2 * gap), height=num(h), cls=f"band dc-{k + 1}"))
        for at_, words in d["marks"]:
            if at_ == (lo, hi):
                marks.append((f0, f1, y, words))
    for f0, f1, y, words in marks:
        c = (f0 + f1) / 2
        if TOP + PH - y > PH / 2:                  # a tall column has its words at its right side
            out.append(plated(pc(f1), TOP + 16, words, "note", dx=10))
        else:
            y1 = TOP + PH - 56
            out.append(vline(pc(c), y1 + 6, y - 2, "axis"))
            out.append(plated(pc(c), y1, words, "note", "middle" if not narrow else None))
    base = TOP + PH + .5
    ticks = [(fx(t), lab, tick_anchor(fx(t), lab, pmin, PL, PR)) for t, lab in ((1, "1 s"), (60, "1 min"), (3600, "1 h"), (86400, "1 d"))]
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (PL, PR), "ch-dbl" + (" n" if narrow else ""), d["what"], uid,
               above=rich_html(d.get("above", "")), below=rich_html(d.get("below", "")))


def doubling_parts(d, uid):
    names = d["classes"]
    key = '<p class="chart-key">' + "".join(
        f'<span class="kp"><svg class="ch ch-key" width="12" height="12" aria-hidden="true"><rect width="12" height="12" class="band dc-{k + 1}"/></svg>'
        f"{rich_html(name)}</span>" for k, name in enumerate(names)) + "</p>"
    notes = dict(d["marks"])
    rows = [[rich_html(d["label"](lo, hi)), *[n(v) for v in vals], n(sum(vals)), (rich_html(notes.get((lo, hi), "")), "w muted")]
            for lo, hi, vals in d["buckets"]]
    return {"key": key,
            "table": table([d["col_label"], *[rich_html(x) for x in names], "All", "Note"], rows, num_cols=tuple(range(1, len(names) + 2)),
                           caption=rich_html(d["caption"]) if d.get("caption") else None)}


def multiples_html(d, uid):
    """Small multiples: one small column chart per series on one x axis. Each has its own y from 0, and its largest
    value is written beside its name: a stack would show only the trend of its lowest part. A month that the document
    flags (low coverage) is a hatched column with its height: a value, with less of the network under it."""
    months, low = d["months"], set(d.get("low", ()))
    nm = len(months)
    cells = []
    for k, (name, vals) in enumerate(d["series"]):
        top = max(vals)
        H = 48
        bars = []
        for i, v in enumerate(vals):
            c = (i + .5) / nm
            x, w = pc(c - .36 / nm), pc(.72 / nm)
            h = max(v / top * (H - 2), 1)
            tip = title(f"{months[i]} · {v:,} {d.get('tip', 'events')}" + (" · low coverage" if i in low else ""))
            if i in low:
                bars.append(T("rect", tip, x=x, y=num(H - h), width=w, height=num(h), cls="hatchbox lowbar", fill=hatch(f"{uid}m{k}")))
            else:
                bars.append(T("rect", tip, x=x, y=num(H - h), width=w, height=num(h), cls="bar"))
        bars.append(hline(H + .5, "0", "100%", "axis"))
        for end, at, anchor in ((months[0], 0, None), (months[-1], "100%", "end")):
            bars.append(T("text", esc(str(end)), x=at, y=num(H + 15), text_anchor=anchor, cls="word"))
        fig = (f'<svg class="ch ch-mult" width="{own_width(nm, .72)}" height="{H + 20}" role="img" aria-label="{esc(name)}: {esc(d["what"])}">'
               + pattern(f"{uid}m{k}") + "".join(bars) + "</svg>")
        peak = months[vals.index(top)]
        cells.append(f'<div class="mult"><p class="mult-h"><b>{esc(name)}</b> <span class="d">{vals[-1]:,}</span></p>'
                     f'<p class="mult-x"><span>largest <span class="d">{top:,}</span> in <span class="d">{peak}</span></span></p>{fig}</div>')
    head = [d.get("col_label", "Month")] + [esc(name) for name, _ in d["series"]] + ["Note"]
    rows = [[m] + [n(vals[i]) for _, vals in d["series"]] + [("low coverage" if i in low else "", "w muted")] for i, m in enumerate(months)]
    tbl = table(head, rows, num_cols=tuple(range(1, len(d["series"]) + 1)))
    words = (f'<p class="chart-y">{rich_html(d.get("above", ""))}</p>' if d.get("above") else "")
    return (words + f'<div class="ch-mults">{"".join(cells)}</div>'
            + (f'<p class="chart-cap">{rich_html(d["caption"])}</p>' if d.get("caption") else "")
            + f'<details class="chart-nums"><summary>The numbers</summary>{tbl}</details>')


# =====================================================================================
# the figure: forms, key, numbers, source line
# =====================================================================================
FORMS = {
    "arrival": (arrival, lambda d, uid: arrival_parts(d)),
    "health": (health, health_parts),
    "series": (series, lambda d, uid: series_parts(d)),
    "columns": (columns, lambda d, uid: columns_parts(d)),
    "coverage": (coverage, lambda d, uid: coverage_parts(d)),
    "hist": (hist, lambda d, uid: hist_parts(d)),
    "rtt": (rtt, lambda d, uid: rtt_parts(d)),
    "rounds": (rounds, lambda d, uid: {}),
    "mini-gap": (mini_gap, None),
    "mini-arrival": (mini_arrival, None),
    "mini-cells": (mini_cells, None),
    # forms of the event, events and author pages
    "months": (months, lambda d, uid: months_parts(d)),

    # forms of the relays, relay, coverage and map pages
    "relay-health": (relay_health, relay_health_parts),
    "country-bars": (country_bars, country_bars_parts),

    # forms of the statistics pages
    "hbars": (hbars, lambda d, uid: hbars_parts(d)),
    "cumulative": (cumulative, lambda d, uid: cumulative_parts(d)),
    "stacked": (stacked, stacked_parts),
    "doubling": (doubling, doubling_parts),

    # forms of v0.8

    # forms of v0.10

}
WHOLE = {   # forms that are one piece of HTML in every width
    "overlap": lambda d, uid: overlap_html(d),
    "meter": meter_html,
    "sparks": sparks_html,
    "state": state_fig,
    "multiples": multiples_html,
}
PALETTE = {"palette-swatches": palette_swatches, "palette-measured": palette_measured,
           "palette-sim": palette_sim, "palette-ramp": palette_ramp}


def asof_html(ts):
    """"as of" in its one form, the one of the source line of a block (web.asof): 2026-11-28 14:03 UTC."""
    return f'as of <span class="nowrap">{ts:%Y-%m-%d}</span> {ts:%H:%M}&nbsp;UTC'


def host_cell(relay):
    """A relay address in a narrow table cell: a line may end after each dot of the host, before it ends inside a word."""
    return fmt.relay(relay).replace(".", ".<wbr>")


def src_line(entry, name=""):
    """The source line: the views, "as of", the JSON link and the SQL, as the blocks of the web pages; then the mockup tag."""
    views = "".join(f"<span>{esc(v)}</span>" for v in entry.get("src", []))
    if entry.get("src_words"):                    # a source with no view: named in words, as on the blocks
        views += f'<span class="w">{entry["src_words"]}</span>'
    asof = entry.get("asof", D.ASOF)
    if (entry.get("form") == "state" and entry["data"]["kind"] == "error") or (isinstance(entry.get("data"), dict) and entry["data"].get("state") == "error"):
        asof_s = "<span>as of: no answer</span>"
    else:
        asof_s = f"<span>{entry['asof_words'] if entry.get('asof_words') else asof_html(asof)}</span>"
        if entry.get("stale"):                    # the store does not answer: the last value read, with its time
            asof_s = asof_s.replace("as of", "last known, as of", 1)
    api = D.API.get(name) or D.API.get(entry.get("api", "")) or D.API.get(entry.get("form", ""))
    if api:
        href, sql = api
        if sql and "{day}" in sql:
            sql = sql.replace("{day}", f"{entry['data']['day']:%Y-%m-%d}")
        # href None: the API has no resource with these figures yet, so the chart has no JSON link
        # a store that does not answer: the twin answers 503, so no link
        json = '<span class="muted">JSON</span>' if entry.get("stale") else f'<a href="{esc(href)}">JSON</a>'
        link = ('<span class="twins">' + (json if href else '<span class="w">no JSON</span>')
                + (f"<details><summary>SQL</summary><pre>{esc(sql)}</pre></details>" if sql else '<span class="w">no SQL</span>')
                + "</span>")
    else:
        link = '<a href="#">JSON</a>'
    return f'<div class="src">{views}{asof_s}{link}{MOCK_TAG}</div>'


def split_name(name):
    for suf in ("-wide", "-narrow"):
        if name.endswith(suf) and name[: -len(suf)] in D.CHARTS:
            return name[: -len(suf)], suf[1:]
    return name, "both"


def figure(name, counter, folds=None):
    """The figure of a chart, with its numbers and its source under it; with `folds`, a pair of lists, both go there."""
    base, variant = split_name(name)
    if base not in D.CHARTS:
        return None
    entry = D.CHARTS[base]
    form = entry["form"]
    uid = f"{counter}"
    if form.startswith("palette-"):
        body = PALETTE[form](measure())
        return f'<!-- palette-data -->\n<div class="chart-pal" data-chart="{name}">{body}</div>\n<!-- /palette-data -->'
    if form == "small":            # a bare SVG for one tile: the tile holds the value
        if folds is not None:
            folds[0].append(f'<div class="chart-nums"><h3>{esc(entry["data"]["what"])}</h3>{small_table(entry["data"])}</div>')
        return small(entry["data"], uid)
    if form == "spark":            # a bare SVG for one table cell: the table holds the value and the source
        return spark(entry["data"], f"sp{counter}")
    if form in WHOLE:
        body = WHOLE[form](entry["data"], uid)
        return f'<figure class="chart" data-chart="{name}">{apart(body, src_line(entry, base), entry, folds)}</figure>'
    draw, parts_fn = FORMS[form]
    parts = parts_fn(entry["data"], uid) if parts_fn else {}
    pieces = []
    if variant in ("both", "wide"):
        pieces.append((f"{uid}w", False, "chart-w" if variant == "both" else "chart-only"))
    if variant in ("both", "narrow"):
        pieces.append((f"{uid}n", True, "chart-n" if variant == "both" else "chart-only"))
    svgs = "".join(f'<div class="{cls}">{draw(entry["data"], pid, nar)}</div>' for pid, nar, cls in pieces)
    key = parts.get("key", "")
    cap = f'<p class="chart-cap">{rich_html(parts["caption"])}</p>' if parts.get("caption") else ""
    tbl = (f'<details class="chart-nums"><summary>The numbers</summary>{parts["table"]}</details>' if parts.get("table") else "")
    # "src_line": False: charts of one group whose document, JSON and SQL are already the source line of a block
    src = src_line(entry, base) if parts_fn and entry.get("src_line", True) else ""
    body = f'{key}{svgs}{parts.get("key_after", "")}{cap}{tbl}'
    return f'<figure class="chart" data-chart="{name}">{apart(body, src, entry, folds)}</figure>'


TABLE_RE = re.compile(r'<details class="chart-nums"><summary>The numbers</summary>(.*?)</details>', re.S)


def apart(body, src, entry, folds):
    """`body` with its source line; with `folds`, its tables and the line go there, and each table gets its name."""
    if folds is None:
        return body + src
    numbers, sources = folds
    data = entry["data"]
    what = data.get("what") or data.get("title") if isinstance(data, dict) else None
    numbers += [f'<div class="chart-nums"><h3>{rich_html(what or "The values of the chart")}</h3>{t}</div>' for t in TABLE_RE.findall(body)]
    if src and src not in sources:
        sources.append(src)
    return TABLE_RE.sub("", body)


MARK_RE = re.compile(r"(<!-- chart:([a-z0-9-]+) -->)(.*?)(<!-- /chart:\2 -->)", re.S)


MOCK_TAG = '<span class="tag mock">mockup</span>'


def render_page(text, product=False):
    """A product page says once, in its footer, that its numbers are a mockup: its charts carry no tag, and their numbers
    and sources stand in the folds at its end (tools/web.py). A specimen page mixes measured and designed numbers: each
    chart says which it is, with its numbers and its source under it."""
    unknown = []
    folds = ([], []) if product else None
    counter = [0]

    def rep(mo):
        counter[0] += 1
        body = figure(mo.group(2), counter[0], folds)
        if body is None:
            unknown.append(mo.group(2))
            return mo.group(0)
        if product:                 # on a product page a link to a route that the specimen draws opens its file
            import sample
            body = re.sub(r'href="(/relays/[^"]+)"', lambda m: f'href="{sample.DRAWN.get(m.group(1), m.group(1))}"',
                          body.replace(MOCK_TAG, ""))
        return mo.group(1) + "\n" + body + "\n" + mo.group(4)
    text = MARK_RE.sub(rep, text)
    if product:
        numbers, sources = folds
        tables = f'<details id="numbers"><summary><h2>The numbers</h2></summary>{"".join(numbers)}</details>' if numbers else ""
        text = filled(text, "numbers", tables)
        text = filled(text, "sources", "".join(sources).replace(MOCK_TAG, ""))
    return text, unknown


def filled(text, place, inner):
    """`text` with `inner` in the place of a product page that has this name."""
    return re.sub(rf"(<!-- {place} -->).*?(<!-- /{place} -->)", lambda m: m.group(1) + inner + m.group(2), text, flags=re.S)


ID_RE = re.compile(r'\sid="([^"]+)"')


def duplicate_ids(text):
    """Every id in a page is unique: the ids inside the chart blocks, against each other and the rest of the page."""
    inside = [i for mo in MARK_RE.finditer(text) for i in ID_RE.findall(mo.group(3))]
    outside = ID_RE.findall(MARK_RE.sub("", text))
    seen, dup = set(outside), []
    for i in inside:
        if i in seen:
            dup.append(i)
        seen.add(i)
    return sorted(set(dup))


# =====================================================================================
# the text boxes of every chart, at the smallest and the largest box of its form
# =====================================================================================
TEXT_FACE = {"word", "note", "axt", "msg", "u"}
MONO_FACE = {"v", "val", "tick", "lab", "meth", "lab-more"}
SVG_RE = re.compile(r'<svg class="ch ([^"]*)" width="(?:100%|\d+)" height="([\d.]+)"[^>]*>(.*?)</svg>(?=<p|</div>|<svg class="ch |$)', re.S)
PAD_RE = {side: re.compile(rf"(?:^| )p{side}-(\d+)(?= |$)") for side in "lr"}
MOVE_RE = re.compile(r"translate\(([-\d.]+) 0\)")


def chart_svgs(text):
    """(classes, height, padding right, padding left, inner) of every chart SVG of a text; the padding is in the
    classes pl-N and pr-N."""
    out = []
    for cls, h, inner in SVG_RE.findall(text):
        pad = {side: (float(m.group(1)) if (m := PAD_RE[side].search(cls)) else 0.0) for side in "lr"}
        out.append((cls, h, pad["r"], pad["l"], inner))
    return out


def _moved(a):
    """The px that the transform of an element moves it along x."""
    m = MOVE_RE.search(_attr(a, "transform") or "")
    return float(m.group(1)) if m else 0.0
TEXT_RE = re.compile(r"<text ([^>]*)>(.*?)</text>", re.S)
TSPAN_RE = re.compile(r'<tspan(?: class="([^"]*)")?>(.*?)</tspan>|([^<]+)', re.S)
LENS_RE = re.compile(r'<svg x="([^"]+)" y="([^"]+)" width="1" height="1" overflow="visible"[^>]*>(?:<title>.*?</title>)?'
                     r'(?:<(?:circle|rect)[^>]*class="plate"/>)?<use href="#s-lens-[a-z]+" x="([^"]+)" y="([^"]+)" width="12"')


def _attr(a, k):
    m = re.search(rf'\b{k}="([^"]*)"', a)
    return m.group(1) if m else None


def _face(cls, face):
    cs = set((cls or "").split())
    return "text" if cs & TEXT_FACE else ("mono" if cs & MONO_FACE else face)


def _size(cls, size):
    cs = set((cls or "").split())
    return 12 if "sm" in cs else (13 if cs & {"lab", "lab-more"} else size)


def _x(v, W):
    v = (v or "0").strip()
    return float(v[:-1]) / 100 * W if v.endswith("%") else float(v)


GROUND_TEXT = {"halo", "halo-thin"}     # a text with a halo stands on its own ground: a line stops at its letters
PLATE_END = re.compile(r'class="plate"/>$')


def text_boxes(svg_inner, W, ground=False):
    """(left, top, right, bottom, words) of every text of one SVG whose plot is W px wide. ground: add a sixth
    field, True when the text stands on a ground of its own (a halo, or a plate drawn just before it)."""
    boxes = []
    for mo in TEXT_RE.finditer(svg_inner):
        a, inner = mo.group(1), mo.group(2)
        on_ground = bool(set((_attr(a, "class") or "").split()) & GROUND_TEXT) or bool(PLATE_END.search(svg_inner[:mo.start()]))
        inner = re.sub(r"<title>.*?</title>", "", inner)
        cls = _attr(a, "class")
        face, size = _face(cls, "mono"), _size(cls, 12)
        w, words = 0.0, ""
        for m in TSPAN_RE.finditer(inner):
            if m.group(0).startswith("<tspan"):
                s, f = html.unescape(m.group(2)), _face(m.group(1), face)
            else:
                s, f = html.unescape(m.group(3)), face
            w += tw(s, size, f)
            words += s
        x = _x(_attr(a, "x"), W) + float(_attr(a, "dx") or 0)
        y = float(_attr(a, "y") or 0)
        anchor = _attr(a, "text-anchor") or "start"
        left = x - {"start": 0, "middle": w / 2, "end": w}[anchor]
        boxes.append((left, y - size * 0.75, left + w, y + size * 0.2, words.strip()) + ((on_ground,) if ground else ()))
    for sx, sy, ux, uy in LENS_RE.findall(svg_inner):
        x, y = _x(sx, W) + float(ux), float(sy) + float(uy)
        boxes.append((x, y, x + 12, y + 12, "(lens)") + ((True,) if ground else ()))
    return boxes


LINE_RE = re.compile(r"<line ([^>]*)/>")
RULE_RE = re.compile(r'<rect ([^>]*class="(?:lead-r|track-r)")/>')
NESTED_RE = re.compile(r"<svg\b.*?</svg>|<defs>.*?</defs>", re.S)


def line_boxes(svg_inner, W):
    """(x0, x1, y0, y1, class) of every line of one SVG whose plot is W px wide: the lines of the plot (grid, axis,
    track, the event line) and the 1 px rects that draw a lead or a track. Marks inside nested SVGs are not lines."""
    top = NESTED_RE.sub("", svg_inner)
    out = []
    for a in LINE_RE.findall(top):
        x0, x1 = sorted((_x(_attr(a, "x1"), W) + _moved(a), _x(_attr(a, "x2"), W) + _moved(a)))
        y0, y1 = sorted((float(_attr(a, "y1")), float(_attr(a, "y2"))))
        out.append((x0, x1, y0, y1, _attr(a, "class") or ""))
    for a in RULE_RE.findall(top):
        x0 = _x(_attr(a, "x"), W) + _moved(a)
        y = float(_attr(a, "y"))
        out.append((x0, x0 + _x(_attr(a, "width"), W), y, y + float(_attr(a, "height")), _attr(a, "class")))
    return out


CLEAR = 2       # a line keeps this many px from the box of a word, at least: it never runs through it or cuts a letter


def line_problems(name, inner, W, box):
    """A line that runs through a text, or cuts it, unless the text stands on its own ground (a halo or a plate)."""
    out = []
    for l, t, r, b, s, on_ground in text_boxes(inner, W, ground=True):
        if on_ground or s == "(lens)":
            continue
        for x0, x1, y0, y1, cls in line_boxes(inner, W):
            vertical = x1 - x0 < 1.5
            if vertical and l - CLEAR < x0 < r + CLEAR and y0 < b and y1 > t:
                what = "cuts" if min(abs(x0 - l), abs(x0 - r)) < CLEAR + 2 else "runs through"
                out.append(f"{name} at {box} px: a line ({cls}) {what} '{s[:40]}'")
            elif not vertical and t < y0 < b + 1 and x0 < r + CLEAR and x1 > l - CLEAR:
                out.append(f"{name} at {box} px: a line ({cls}) runs through '{s[:40]}'")
    return out


RECT_RE = re.compile(r"<rect ([^>]*?)/?>")
AT_RE = re.compile(r'<svg x="([^"]+)" y="([^"]+)" width="1" height="1" overflow="visible"[^>]*>(.*?)</svg>', re.S)
PART_CLS = ("band", "band-out", "cell-full", "hatchbox", "plate")
STEP = 0.25


def row_rects(svg_inner, W):
    """(x0, x1, centre y, class) of the rects that draw the parts of a row, in the order they are painted: bands,
    cells, hatch and the plates of the chart ground over them (also the plate under a lens)."""
    out = []

    def add(a, dx=0.0, dy=0.0):
        cls = _attr(a, "class") or ""
        if cls.split()[0] not in PART_CLS if cls else True:
            return
        x = _x(_attr(a, "x"), W) + _moved(a)
        w = _x(_attr(a, "width"), W)
        y, h = float(_attr(a, "y") or 0), float(_attr(a, "height") or 0)
        if w > 0:
            out.append((x + dx, x + dx + w, y + dy + h / 2, cls))
    pos = 0
    for m in AT_RE.finditer(svg_inner):          # rects inside a mark wrapper (the plate of a lens), in place
        for a in RECT_RE.findall(re.sub(r"<(svg|defs)\b.*?</\1>", "", svg_inner[pos:m.start()], flags=re.S)):
            add(a)
        for a in RECT_RE.findall(m.group(3)):
            add(a, _x(m.group(1), W), float(m.group(2)))
        pos = m.end()
    for a in RECT_RE.findall(re.sub(r"<(svg|defs)\b.*?</\1>", "", svg_inner[pos:], flags=re.S)):
        add(a)
    return out


def part_problems(name, inner, W, box):
    """A drawn part of a row narrower than its minimum, as painted (later rects cover earlier ones; a plate is the
    ground): a band part under MIN_BAND px, a hatched part under HATCH_MIN px, a cell part narrower than a whole cell
    of its row (or than 6 px, where a whole cell is wider)."""
    rows, out = {}, []
    for r in row_rects(inner, W):
        key = next((k for k in rows if abs(k - r[2]) <= 1.5), r[2])
        rows.setdefault(key, []).append(r)
    for cy, rs in rows.items():
        lo, hi = min(r[0] for r in rs), max(r[1] for r in rs)
        n_ = int((hi - lo) / STEP) + 1
        paint = [None] * n_
        for x0, x1, _, cls in rs:
            if cls.startswith("band-out"):          # an outline: the hatch under it shows; its own width is checked
                if x1 - x0 < MIN_BAND - 0.5:
                    out.append(f"{name} at {box} px: a part of a row ({cls}) is {x1 - x0:.1f} px wide at x {x0:.0f}, under {MIN_BAND}")
                continue
            for k in range(max(0, int(round((x0 - lo) / STEP))), min(n_, int(round((x1 - lo) / STEP)))):
                paint[k] = cls
        runs, k = [], 0
        while k < n_:
            j = k
            while j < n_ and paint[j] == paint[k]:
                j += 1
            if paint[k] and paint[k] != "plate":
                runs.append(((j - k) * STEP, paint[k], lo + k * STEP))
            k = j
        cells = sorted(w for w, c, _ in runs if c.startswith("cell-full"))
        whole = cells[len(cells) // 2] if cells else 0
        for w, cls, x in runs:
            kind = cls.split()[0]
            least = {"band": MIN_BAND, "band-out": MIN_BAND, "hatchbox": HATCH_MIN, "cell-full": min(whole, 6)}[kind]
            if w < least - 0.5:
                out.append(f"{name} at {box} px: a part of a row ({cls}) is {w:.1f} px wide at x {x:.0f}, under {least:.1f}")
    return out


def layout_problems(name, html_text, box):
    """The texts of one form at a box width: a text that leaves its figure, and two that meet."""
    out = []
    for cls, h, pr, pl, inner in chart_svgs(html_text):
        if "ch-key" in cls or "ch-spark" in cls:
            continue
        h = float(h)
        W = box - pl - pr
        bs = text_boxes(inner, W)
        for l, t, r, b, s in bs:
            if l < -pl - 0.5 or r > W + pr + 0.5:
                out.append(f"{name} at {box} px: '{s[:40]}' leaves the figure by {max(-pl - l, r - W - pr):.1f} px")
            if t < -2 or b > h + 2:
                out.append(f"{name} at {box} px: '{s[:40]}' leaves the figure at the top or the bottom")
        for i in range(len(bs)):
            for j in range(i + 1, len(bs)):
                a, c = bs[i], bs[j]
                ox = min(a[2], c[2]) - max(a[0], c[0])
                oy = min(a[3], c[3]) - max(a[1], c[1])
                if ox > 1 and oy > 2:
                    out.append(f"{name} at {box} px: '{a[4][:30]}' meets '{c[4][:30]}' ({ox:.1f} px)")
        out += line_problems(name, inner, W, box)
        out += part_problems(name, inner, W, box)
    return out


SWEEP = 8       # the parts of a row are also checked at every SWEEP px between the two boxes: a sliver shows at some widths


def check_layout():
    """Every form of every chart at the smallest and the largest box of its form; the parts of the rows also at every
    SWEEP px between them."""
    out = []
    for name, entry in D.CHARTS.items():
        form = entry["form"]
        if form not in FORMS:
            continue
        draw = FORMS[form][0]
        for narrow, boxes in ((False, (WIDE_MIN, WIDE_MAX)), (True, (NARROW_MIN, NARROW_MAX))):
            body = draw(entry["data"], "chk", narrow)
            label = f"{name}{'-narrow' if narrow else ''}"
            for box in boxes:
                out += layout_problems(label, body, box)
            svgs = [(pl + pr, inner) for cls, h, pr, pl, inner in chart_svgs(body)
                    if "ch-key" not in cls and "ch-spark" not in cls and ("hatch" in inner or "band" in inner or "cell-full" in inner)]
            for box in range(boxes[0] + SWEEP, boxes[1], SWEEP):
                for pad, inner in svgs:
                    out += part_problems(label, inner, box - pad, box)
    return sorted(set(out))


def pages():
    return sorted(STUDY.glob("*.html")) + sorted((STUDY / "product").glob("*.html"))


def main(argv):
    if "--palette" in argv:
        return print_palette()
    if "--list" in argv:
        for k, v in D.CHARTS.items():
            print(f"{k:20} {v['form']}")
        return 0
    check = "--check" in argv
    stale, bad = [], []
    for p in pages():
        old = p.read_text()
        new, unknown = render_page(old, product=p.parent.name == "product")
        bad += [f"{p.relative_to(STUDY)}: unknown chart '{u_}'" for u_ in unknown]
        bad += [f"{p.relative_to(STUDY)}: id '{i}' is not unique" for i in duplicate_ids(new)]
        if new != old:
            if check:
                stale.append(str(p.relative_to(STUDY)))
            else:
                p.write_text(new)
                print("charts: wrote", p.relative_to(STUDY))
    bad += check_layout()
    for b in bad:
        print("charts:", b)
    if check and stale:
        print("charts: pages out of date, run python3 study/tools/charts.py: " + ", ".join(stale))
    return 1 if (bad or (check and stale)) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
