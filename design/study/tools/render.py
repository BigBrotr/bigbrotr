"""The rendered checks of the specimen: what can only be seen in a browser.

build.py --check runs them. Each check exists because a defect of its class was found by eye:

    scroll     no page scrolls sideways at any width from 320 to 1440 px (steps of 20 px and each
               breakpoint, one pixel under and over), in the light and in the dark scheme
    boxes      a box that scrolls sideways is a .scroll-x, a pre.code or a pre.term (or a row of links),
               and it shows the words "scrolls sideways"
    measure    a text of more than one line (p, li, dd, a caption, a footer line, in the text face) has at most 75
               characters in a line; in a table only the words of a words cell (.tbl td.w > .say) are measured,
               because they wrap and keep the measure (X-02); every other cell is not running text
    sizes      every font size is a step of the scale (inline code: 0.94 em), nothing is under 12 px
               (SVG text after its scale), every line height is a whole number of pixels and not under the size
    dots       no line starts with the dot that parts two things (" · "): the dot ends a line, so the page
               writes a no-break space in front of it; tested at 320 px also
    open       with every disclosure open no page scrolls sideways (the same widths as dots)
    stays      beside a first column that stays while its table scrolls, every other column can be seen whole
    fonts      every character of every page, with the words of ::before, ::after and data-label, is in a
               font file that the page ships for its face

An element can leave one check with data-check-skip="NAME ..." (sizes, record, colour, contrast, signs, measure,
fonts, boxes, dots). It is for a deliberate picture of something else (a wrong example, a stock terminal theme) and for
content from strangers; build.py counts these marks and prints the number.
    record     a date, a time or a grouped number is in the mono face; a unit is in the text face;
               no word has a state colour
    signs      every sign is drawn on whole pixels (1 unit of the drawing is 1, 2, 3 ... px); every state has
               the lens form of its class
    contrast   every text is 4.5:1 or more on its real ground and every sign 3:1 or more, in both schemes
    print      on paper with no grounds, and with forced colours, every sign can be seen
    policy     every product page, served over HTTP with the Content-Security-Policy header of the product
               (security.md#output), loads with no violation of the policy, its fonts load, and every mark of
               its charts has a width above zero: a page holds no style attribute and no script in its text

Run alone, from design/: uv run --with playwright --with fonttools --with brotli --with pillow study/tools/render.py [study/data.html ...]
All pages take about 5 s.
"""
import asyncio
import io
import os
import re
import sys
import time
from pathlib import Path

STUDY = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from signs import STATE_FORM as FORMS  # noqa: E402
SYSTEM = STUDY / "system"
SCALE = [12, 13, 14, 16, 21, 30, 44]
MEASURE = 75
BREAKS = [560, 640, 700, 720, 800, 860, 900, 960, 1160]
WIDTHS = sorted(set(list(range(320, 1441, 20)) + [b + d for b in BREAKS for d in (-1, 0, 1)] + [390, 768, 1024]))
DARK_WIDTHS = [320, 390, 768, 1024, 1440]
CENSUS_WIDTHS = [1440, 1024, 768, 390]
UNITS = r"(?:ms|s|min|h|d|B|kB|MB|GB|TB|%|px|em)"

CENSUS = r"""
(opts) => {
  const out = {sizes: [], lines: [], record: [], colour: [], contrast: [], signs: [], chars: {}, boxes: [], measure: [], svgsmall: []};
  const root = getComputedStyle(document.documentElement);
  const state = ['--ok', '--warn', '--err'].map(n => root.getPropertyValue(n).trim().toLowerCase());
  const hex = c => { const m = c.match(/[\d.]+/g).map(Number); return m; };
  const toHex = c => { const m = hex(c); return '#' + m.slice(0, 3).map(v => Math.round(v).toString(16).padStart(2, '0')).join(''); };
  const lum = m => { const f = v => { v /= 255; return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); }; return 0.2126 * f(m[0]) + 0.7152 * f(m[1]) + 0.0722 * f(m[2]); };
  const ratio = (a, b) => { const x = lum(a), y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
  const over = (top, under) => { const a = top.length > 3 ? top[3] : 1; return [0, 1, 2].map(i => top[i] * a + under[i] * (1 - a)); };
  const ground = el => {   // the colour behind an element: the first ancestors with a ground, blended
    const stack = [];
    for (let e = el; e; e = e.parentElement) {
      const cs = getComputedStyle(e);
      const c = hex(cs.backgroundColor);
      if (cs.backgroundImage !== 'none' && !cs.backgroundImage.includes('data:image/svg')) return null;   // a picture: not judged
      if (c.length < 4 || c[3] > 0) { stack.push(c); if (c.length < 4 || c[3] === 1) break; }
    }
    let g = [255, 255, 255];
    for (let i = stack.length - 1; i >= 0; i--) g = over(stack[i], g);
    return g;
  };
  const where = el => { let s = el.tagName.toLowerCase(); if (el.id) s += '#' + el.id; if (el.className && typeof el.className === 'string') s += '.' + el.className.trim().split(/\s+/).join('.');
    const p = el.parentElement; return (p && p !== document.body ? (p.tagName.toLowerCase() + (p.className && typeof p.className === 'string' ? '.' + p.className.trim().split(/\s+/)[0] : '') + ' > ') : '') + s; };
  const skip = (el, what) => !!el.closest('[data-check-skip~="' + what + '"]');
  const folded = el => { const d = el.closest('details:not([open])'); return !!d && !el.closest('summary'); };
  const hidden = el => { const r = el.getBoundingClientRect(); return r.width === 0 && r.height === 0; };
  const face = cs => cs.fontFamily.includes('Iosevka') && cs.fontFamily.trim().indexOf('"Iosevka') < 3 ? 'mono' : (cs.fontFamily.includes('Atkinson') ? 'text' : 'other:' + cs.fontFamily.slice(0, 40));
  const add = (f, s) => { if (!out.chars[f]) out.chars[f] = {}; for (const ch of s) out.chars[f][ch] = 1; };
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const seen = new Set();
  const dateRe = /\b\d{4}-\d{2}-\d{2}\b|\b\d{1,2}:\d{2}(:\d{2})?\b|\b\d{1,3}(,\d{3})+\b/;
  const unitRe = new RegExp('\\d(?:\\s|\\u00a0)(' + opts.units + ')(?![\\w%])');
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const t = n.nodeValue; if (!t.trim()) continue;
    const el = n.parentElement; if (!el || ['SCRIPT', 'STYLE', 'TITLE'].includes(el.tagName)) continue;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden' || hidden(el) || folded(el)) continue;
    if (el.classList.contains('sr')) continue;
    const inSvg = !!el.closest('svg');
    const f = face(cs); if (!skip(el, 'fonts')) add(f, t);   // content from strangers may be in a script that no shipped font holds
    const size = parseFloat(cs.fontSize);
    if (inSvg) {
      const svg = el.closest('svg'); const m = el.getScreenCTM ? el.getScreenCTM() : null; const k = m ? Math.hypot(m.a, m.b) : 1;
      if (size * k < 11.95 && !skip(el, 'sizes')) out.svgsmall.push([where(svg), t.trim().slice(0, 30), +(size * k).toFixed(2)]);
    } else if (!seen.has(el)) {
      seen.add(el);
      if (!skip(el, 'sizes')) {
        const parent = el.parentElement ? parseFloat(getComputedStyle(el.parentElement).fontSize) : size;
        const isCode = f === 'mono' && Math.abs(size - Math.max(12, 0.94 * parent)) < 0.02;
        if (!opts.scale.includes(size) && !isCode) out.sizes.push([where(el), t.trim().slice(0, 30), size]);
        const lh = cs.lineHeight;
        if (lh === 'normal' || Math.abs(parseFloat(lh) - Math.round(parseFloat(lh))) > 0.01 || parseFloat(lh) < size) out.lines.push([where(el), t.trim().slice(0, 30), lh + ' at ' + size + 'px']);
      }
    }
    if (inSvg) continue;
    const pre = el.closest('pre, code, kbd, samp');
    if (!skip(el, 'record') && !pre && !el.closest('.content')) {
      if (f !== 'mono' && dateRe.test(t)) out.record.push([where(el), 'a stored value in the text face: ' + t.trim().slice(0, 50)]);
      if (f === 'mono' && unitRe.test(t)) out.record.push([where(el), 'a unit in the mono face: ' + t.trim().slice(0, 50)]);
    }
    if (!skip(el, 'colour') && !el.closest('pre.term') && /[A-Za-z]{2}/.test(t) && state.includes(toHex(cs.color).toLowerCase()))
      out.colour.push([where(el), t.trim().slice(0, 40)]);
    if (!skip(el, 'contrast')) {
      const g = ground(el);
      if (g) { const c = over(hex(cs.color), g); const r = ratio(c, g); const op = parseFloat(cs.opacity);
        if (op > 0 && (r < 4.5 || op < 1)) out.contrast.push([where(el), t.trim().slice(0, 30), +r.toFixed(2), toHex(cs.color), toHex('rgb(' + g.join(',') + ')'), op]); }
    }
  }
  // the words of pseudo-elements and of data-label
  for (const el of document.body.querySelectorAll('*')) {
    for (const ps of ['::before', '::after']) {
      const cs = getComputedStyle(el, ps); const c = cs.content;
      if (!c || c === 'none' || c === 'normal' || cs.display === 'none') continue;
      const m = c.match(/"((?:[^"\\]|\\.)*)"/g); if (!m) continue;
      add(face(cs), m.map(s => s.slice(1, -1)).join(''));
      if (c.includes('attr(') || /counter/.test(c)) continue;
    }
    if (el.dataset && el.dataset.label) add(face(getComputedStyle(el, '::before')), el.dataset.label);
    if (el.dataset && el.dataset.k) add(face(getComputedStyle(el, '::before')), el.dataset.k);
  }
  // signs: whole pixels, the form of the state, the contrast
  const forms = opts.forms;
  for (const s of document.querySelectorAll('svg.sign')) {
    const r = s.getBoundingClientRect(); if (r.width === 0) continue;
    const cs = getComputedStyle(s);
    const whole = v => Math.abs(v - Math.round(v)) < 0.02;
    // The browser draws an inline SVG from a whole pixel (measured: an offset of 0.25 or 0.67 px gives the same pixels),
    // so the size decides: a whole number of pixels for each unit of the 12-unit drawing.
    if (!skip(s, 'signs') && (!whole(r.width / 12) || !whole(r.height / 12) || r.width !== r.height)) out.signs.push([where(s), 'not on whole pixels: ' + r.width.toFixed(2) + ' x ' + r.height.toFixed(2)]);
    const use = s.querySelector('use'); const ref = use ? (use.getAttribute('href') || '') : '';
    if (!use || !document.querySelector(ref || '#none')) out.signs.push([where(s), 'names no symbol: ' + ref]);
    const st = s.closest('.state');
    if (st && ref.startsWith('#s-lens-')) { const cls = Object.keys(forms).find(k => st.classList.contains(k)); const want = cls ? forms[cls] : 'lens-full';
      if (ref !== '#s-' + want) out.signs.push([where(st), 'state ' + (cls || 'bare') + ' with ' + ref]); }
    if (!skip(s, 'contrast')) { const g = ground(s); if (g) { const r2 = ratio(over(hex(cs.color), g), g); if (r2 < 3) out.signs.push([where(s), 'contrast ' + r2.toFixed(2) + ' ' + toHex(cs.color)]); } }
  }
  // boxes that scroll sideways
  for (const el of document.body.querySelectorAll('*')) {
    if (el.scrollWidth <= el.clientWidth + 1 || folded(el) || skip(el, 'boxes')) continue;
    const cs = getComputedStyle(el);
    if (!['auto', 'scroll'].includes(cs.overflowX)) continue;
    if (el.matches('.bar nav, .tabs, .secnav ol, [data-scroll-row]')) continue;   // a row of links scrolls with no words
    const ok = el.matches('.scroll-x, pre.code, pre.term');
    const b = getComputedStyle(el, '::before');
    const says = ok && b.content.includes('scrolls sideways') && parseFloat(b.height) >= 12;
    if (!says) out.boxes.push([where(el), el.scrollWidth + ' in ' + el.clientWidth + (ok ? ', no words' : ', not a scroll box')]);
  }
  // the measure: the characters of the longest line of running text
  const em = v => v;
  for (const el of document.querySelectorAll('p, li, dd, figcaption, .foot > span, footer span, .tbl td.w > .say')) {
    if (el.closest('pre, svg, nav, [data-check-skip~="measure"]')) continue;
    if (el.closest('table') && !el.matches('.tbl td.w > .say')) continue;    // a cell of a table is not running text, but its words (X-02) are
    const cs = getComputedStyle(el);
    if (face(cs) !== 'text' || cs.display === 'none') continue;
    const size = parseFloat(cs.fontSize);
    if (el.clientWidth < 33 * size) continue;    // 33 em hold at most 75 characters of this face
    const range = document.createRange(); let best = 0, bestText = '';
    const tw = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    let lineTop = null, count = 0, text = '', rows = 1;
    const flush = () => { if (count > best) { best = count; bestText = text; } };
    for (let tn = tw.nextNode(); tn; tn = tw.nextNode()) {
      const pe = tn.parentElement; if (!pe || getComputedStyle(pe).display === 'none') continue;
      // a code block inside the text is not running text: it ends the line and is not counted
      if (pe.closest('pre')) { flush(); count = 0; text = ''; lineTop = null; continue; }
      const v = tn.nodeValue;
      for (let i = 0; i < v.length; i++) {
        range.setStart(tn, i); range.setEnd(tn, i + 1);
        const rr = range.getClientRects(); if (!rr.length) continue;
        const top = Math.round(rr[0].top / 4);
        if (lineTop !== null && Math.abs(top - lineTop) > 2) { flush(); count = 0; text = ''; rows++; }
        lineTop = top; count++; text += v[i];
      }
    }
    flush();
    if (rows > 1 && best > opts.measure) out.measure.push([where(el), best, bestText.trim().slice(0, 60)]);
  }
  return out;
}
"""

DOTS = r"""
() => {
  // a line that starts with a dot between two things. A dot that is the whole text of its element is a sign, not
  // a separator.
  const out = [];
  const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let n = w.nextNode(); n; n = w.nextNode()) {
    const t = n.nodeValue; if (!t.includes('\u00b7')) continue;
    const el = n.parentElement;
    if (!el || el.closest('pre, svg, script, style, [data-check-skip~="dots"]') || el.textContent.trim() === '\u00b7') continue;
    const cs = getComputedStyle(el); if (cs.display === 'none' || cs.visibility === 'hidden') continue;
    let blk = el; while (blk.parentElement && getComputedStyle(blk).display.startsWith('inline')) blk = blk.parentElement;
    const all = document.createRange(); all.selectNodeContents(blk); const rects = [...all.getClientRects()].filter(q => q.width > 0.5);
    for (let i = 0; i < t.length; i++) {
      if (t[i] !== '\u00b7') continue;
      const r = document.createRange(); r.setStart(n, i); r.setEnd(n, i + 1);
      const d = r.getBoundingClientRect(); if (!d.width) continue;
      const before = rects.some(q => q.bottom > d.top + 2 && q.top < d.bottom - 2 && q.left < d.left - 0.5);
      const first = rects.every(q => q.top >= d.top - 2);    // the first line of its block: the text itself starts with the dot
      if (!before && !first) out.push((blk.id ? '#' + blk.id : blk.tagName.toLowerCase() + (typeof blk.className === 'string' && blk.className ? '.' + blk.className.trim().split(/\s+/).join('.') : '')) + ' "' + t.slice(i, i + 22).trim() + '"');
    }
  }
  return out;
}
"""

STAYS = r"""
() => {
  const out = [];
  for (const box of document.querySelectorAll('.scroll-x')) {
    const t = box.querySelector(':scope > table'); if (!t || box.scrollWidth <= box.clientWidth + 1 || box.closest('details:not([open])')) continue;
    const row = [...t.rows].find(r => [...r.cells].every(c => c.colSpan === 1)); if (!row) continue;
    const first = row.cells[0]; if (getComputedStyle(first).position !== 'sticky') continue;
    const cs = getComputedStyle(box);
    const room = box.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight) - first.getBoundingClientRect().width;
    for (const c of [...row.cells].slice(1)) {
      // the words of the column, without the padding of the cell
      const w = Math.max(...[...t.rows].map(r => { const k = r.cells[c.cellIndex]; if (!k || k.colSpan !== 1) return 0; const q = document.createRange(); q.selectNodeContents(k); return q.getBoundingClientRect().width; }));
      if (w > room + 0.5) out.push('table "' + (row.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 30) + '": column ' + (c.cellIndex + 1) + ' is ' + Math.round(w) + ' px, the room beside the first column is ' + Math.round(room) + ' px');
    }
  }
  return out;
}
"""

SCROLL = r"""
() => {
  const w = innerWidth, sw = document.documentElement.scrollWidth;
  if (sw <= w) return null;
  let worst = null, right = w;
  for (const el of document.body.querySelectorAll('*')) {
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.right <= right + 0.5) continue;
    let clipped = false;
    for (let p = el.parentElement; p && p !== document.body; p = p.parentElement) { const o = getComputedStyle(p).overflowX; if (o !== 'visible') { clipped = true; break; } }
    if (clipped) continue;
    right = r.right; worst = el.tagName.toLowerCase() + (el.className && typeof el.className === 'string' ? '.' + el.className.trim().split(/\s+/).join('.') : '');
  }
  return [sw, worst];
}
"""

PAPER = r"""
() => {
  // Paper as a browser prints it by default: no ground and no shadow, except where the page asks for the exact
  // colours (print-color-adjust: exact).
  for (const el of document.querySelectorAll('body, body *')) {
    if (getComputedStyle(el).printColorAdjust === 'exact') continue;
    el.style.setProperty('background', 'none', 'important'); el.style.setProperty('box-shadow', 'none', 'important');
    el.style.setProperty('-webkit-mask', 'none', 'important');
  }
  // one sign of each drawing and colour
  const seen = new Set(), out = [];
  [...document.querySelectorAll('svg.sign')].forEach((s, i) => {
    const r = s.getBoundingClientRect(); if (r.width === 0 || s.closest('details:not([open])')) return;
    const key = (s.querySelector('use') || {getAttribute() { return ''; }}).getAttribute('href') + getComputedStyle(s).color;
    if (seen.has(key)) return;
    seen.add(key); s.setAttribute('data-paper', out.length); out.push(key);
  });
  return out;
}
"""

FORCED = r"""
() => [...document.querySelectorAll('svg.sign')].filter(s => {
  const cs = getComputedStyle(s), f = cs.fill;
  return f === 'none' || /^rgba\(.*, 0\)$/.test(f) || cs.visibility === 'hidden' || cs.opacity === '0';
}).length
"""


def pages(names=None):
    found = [STUDY.parent / "index.html"] + sorted(STUDY.glob("*.html")) + sorted((STUDY / "product").glob("*.html"))
    if names:
        found = [p for p in found if os.path.relpath(p, STUDY.parent) in names or os.path.relpath(p, STUDY) in names]
    return found


def cmaps():
    from fontTools.ttLib import TTFont
    fonts = SYSTEM / "fonts"
    sets = {"text": set(), "mono": set()}
    for f in sorted(fonts.glob("*.woff2")):
        cm = set(TTFont(f).getBestCmap())
        if f.name.startswith("Atkinson") and "Italic" not in f.name or f.name == "BigBrotrSigns.woff2":
            sets["text"] |= cm
        if f.name.startswith("IosevkaFixed") or f.name == "BigBrotrSignsMono.woff2":
            sets["mono"] |= cm
    return sets


# The header that `serve` sends with every HTML page (docs/spec/security.md#output, with font-src and connect-src).
POLICY = ("default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; "
          "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'")
# Every violation of the policy that the page reports, kept for the check. Playwright adds this script from outside
# the page, so the policy does not block it.
WATCH = ("window.__policy = []; document.addEventListener('securitypolicyviolation', e => "
         "window.__policy.push(e.violatedDirective + ' blocks ' + (e.blockedURI || 'text in the page') + "
         "(e.sourceFile ? '' : ' (' + (e.sample || 'no sample') + ')')));")
UNDER_POLICY = r"""
() => {
  const faces = [...document.fonts];
  const marks = [...document.querySelectorAll('svg.ch rect, svg.ch line, svg.ch circle, svg.ch path')].filter(m =>
    !m.closest('defs') && !m.matches('.plate, .rowband, .rowbar, .lfocus') && getComputedStyle(m).visibility !== 'hidden'
    && m.closest('svg.ch').getBoundingClientRect().width > 0);      // the form that the box does not show has no box
  const flat = marks.filter(m => { const r = m.getBoundingClientRect();
    if (m.tagName === 'line') return r.width === 0 && r.height === 0;
    return r.width === 0 && !['0', '0%'].includes(m.getAttribute('width') || ''); });
  return {violations: window.__policy || [], loaded: faces.filter(f => f.status === 'loaded').length,
          failed: faces.filter(f => f.status === 'error').map(f => f.family + ' ' + f.weight),
          marks: marks.length, flat: flat.slice(0, 4).map(m => m.outerHTML.slice(0, 90)), flatCount: flat.length,
          styles: document.querySelectorAll('[style]').length};
}
"""


def serve_with_policy():
    """Serve design/ on a free local port; a product page gets the header of the product. Returns (server, origin)."""
    import functools
    import http.server
    import threading

    class Handler(http.server.SimpleHTTPRequestHandler):
        def end_headers(self):
            if "/study/product/" in self.path and self.path.split("?")[0].endswith(".html"):
                self.send_header("Content-Security-Policy", POLICY)
            super().end_headers()

        def log_message(self, *a):
            pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=str(STUDY.parent)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"


async def policy_page(browser, origin, path):
    """One product page under the policy: no violation, the fonts load, every chart mark has a width. A load that the
    network of the host broke (measured on the development host: net::ERR_NETWORK_CHANGED when an interface of the
    machine changes during the request) is tried again, three times in all; the policy is judged on a whole load."""
    rel = os.path.relpath(path, STUDY.parent)
    for last in (False, False, True):
        ctx = await browser.new_context(viewport={"width": 1024, "height": 900}, device_scale_factor=1, reduced_motion="reduce")
        try:
            await ctx.add_init_script(HOLD + WATCH)
            page = await ctx.new_page()
            try:
                answer = await page.goto(f"{origin}/{rel}")
            except Exception as e:
                if "net::ERR_" in str(e) and not last:
                    continue
                raise
            if (answer.headers.get("content-security-policy") or "") != POLICY:
                return [f"{rel}: the page was served without the policy header: the check did not run"]
            await page.evaluate("document.fonts.ready")
            # The faces that a page uses start to load at its first layout: on a loaded host they are not there yet when
            # fonts.ready answers. Asked from here, not with wait_for_function: its second poll is an eval in the page,
            # which the policy blocks and WATCH then reports as a violation of the page.
            end = time.monotonic() + 8
            r = await page.evaluate(UNDER_POLICY)
            while r["loaded"] < 2 and not r["failed"] and time.monotonic() < end:
                await asyncio.sleep(0.1)
                r = await page.evaluate(UNDER_POLICY)
        finally:
            await ctx.close()
        if not (r["failed"] and not r["violations"]) or last:      # a font that failed with no violation: the network
            break
    fails = []
    if r["violations"]:
        fails.append(f"{rel}: under the content security policy ({len(r['violations'])}): " + "; ".join(sorted(set(r["violations"]))[:4]))
    if r["styles"]:
        fails.append(f"{rel}: {r['styles']} elements hold a style attribute: the policy (style-src 'self') drops each one")
    if r["failed"] or r["loaded"] < 2:
        fails.append(f"{rel}: under the content security policy the fonts do not load: {r['loaded']} loaded, failed {r['failed'][:4]}")
    if r["flatCount"]:
        fails.append(f"{rel}: under the content security policy {r['flatCount']} of {r['marks']} chart marks have no width: " + "; ".join(r["flat"]))
    return fails


# The checks judge a page as it loads. A page script that changes the page later must not change it under the checks:
# status.js replaces <main> 10 s after the load. Firefox (the engine of the bounded full gate) lets a file: page fetch
# its own address, Chromium does not; so on a loaded host, where one page takes more than 10 s, Firefox replaced the
# signs between their mark and their screenshot ("Element is not attached to the DOM"), and the papered signs and the
# open disclosures with them. With no timers the refresh never starts; a script that runs at the load still runs.
HOLD = "window.setTimeout = window.setInterval = () => 0;"

def first_line(e):
    return f"{type(e).__name__}: {str(e).splitlines()[0] if str(e) else ''}"


async def check_page(browser, path, faces):
    ctx = await browser.new_context(viewport={"width": 1440, "height": 900}, device_scale_factor=1, reduced_motion="reduce")
    try:
        await ctx.add_init_script(HOLD)
        return await check_in(await ctx.new_page(), path, faces)
    finally:
        await ctx.close()


async def check_in(page, path, faces):
    from PIL import Image
    rel = os.path.relpath(path, STUDY.parent)
    fails = []
    await page.goto(path.as_uri())
    await page.evaluate("document.fonts.ready")
    # scroll: every width in the light scheme, the standard widths in the dark scheme
    for scheme, widths in (("light", WIDTHS), ("dark", DARK_WIDTHS)):
        await page.emulate_media(color_scheme=scheme)
        bad = []
        for w in widths:
            await page.set_viewport_size({"width": w, "height": 900})
            hit = await page.evaluate(SCROLL)
            if hit:
                bad.append((w, hit[0], hit[1]))
        if bad:
            spans = ", ".join(f"{w} ({sw}, {el})" for w, sw, el in bad[:6])
            fails.append(f"{rel}: scrolls sideways, {scheme}, at {len(bad)} widths: {spans}")
    # the census of every text node, at two widths and in both schemes
    for scheme in ("light", "dark"):
        await page.emulate_media(color_scheme=scheme)
        for w in CENSUS_WIDTHS:
            await page.set_viewport_size({"width": w, "height": 900})
            await page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")   # the scroll sign follows the layout by one frame
            c = await page.evaluate(CENSUS, {"scale": SCALE, "measure": MEASURE, "units": UNITS, "forms": FORMS})
            tag = f"{rel} at {w}, {scheme}"
            groups = [("boxes", "a box scrolls sideways"), ("contrast", "contrast under 4.5:1, or a faded text"), ("signs", "a sign")]
            if scheme == "light":
                groups += [("sizes", "a font size off the scale"), ("lines", "a line height that is not whole pixels"), ("svgsmall", "SVG text under 12 px"),
                           ("record", "mono is the record"), ("colour", "a word in a state colour"), ("measure", f"a line over {MEASURE} characters")]
            for key, what in groups:
                if c[key]:
                    rows = "; ".join(" · ".join(str(v) for v in r) for r in c[key][:5])
                    fails.append(f"{tag}: {what} ({len(c[key])}): {rows}")
            if scheme == "light":
                for face, chars in c["chars"].items():
                    if face.startswith("other"):
                        fails.append(f"{tag}: text in a face that is not shipped ({face}): {''.join(sorted(chars))[:40]}")
                        continue
                    miss = sorted(ch for ch in chars if ord(ch) not in faces[face] and ch not in "\n\t\r  ")
                    if miss:
                        fails.append(f"{tag}: characters that the {face} face does not hold: " + " ".join(f"{ch} U+{ord(ch):04X}" for ch in miss[:16]))
    # a line must not start with a separating dot
    await page.emulate_media(color_scheme="light")
    for w in CENSUS_WIDTHS + [1280, 320]:
        await page.set_viewport_size({"width": w, "height": 900})
        dots = await page.evaluate(DOTS)
        if dots:
            fails.append(f"{rel} at {w}: a line starts with a dot ({len(dots)}): " + "; ".join(dots[:5]))
        # every disclosure open: the page still does not scroll sideways, and a column that stays leaves room
        shut = await page.evaluate("() => { const s = [...document.querySelectorAll('details:not([open])')]; s.forEach((d, i) => { d.open = true; d.setAttribute('data-was-shut', ''); }); return s.length; }")
        hit = await page.evaluate(SCROLL)
        if hit:
            fails.append(f"{rel} at {w}: scrolls sideways with every disclosure open ({hit[0]}, {hit[1]})")
        stays = await page.evaluate(STAYS)
        if stays:
            fails.append(f"{rel} at {w}: a column cannot be seen whole beside the column that stays ({len(stays)}): " + "; ".join(stays[:4]))
        if shut:
            await page.evaluate("() => document.querySelectorAll('details[data-was-shut]').forEach(d => { d.open = false; d.removeAttribute('data-was-shut'); })")
    # paper and forced colours: the signs must be there
    await page.emulate_media(color_scheme="light", media="print")
    await page.set_viewport_size({"width": 1024, "height": 900})
    kinds = await page.evaluate(PAPER)
    gone = []
    for i, key in enumerate(kinds):
        png = await page.locator(f'svg.sign[data-paper="{i}"]').screenshot()
        shot = Image.open(io.BytesIO(png)).convert("L")
        if sum(1 for v in shot.tobytes() if v < 190) < 6:      # under 6 dark pixels: the sign is not there
            gone.append(key)
    if gone:
        fails.append(f"{rel}: on paper with no grounds these signs cannot be seen: " + ", ".join(gone))
    await page.emulate_media(media="screen", forced_colors="active")
    lost = await page.evaluate(FORCED)
    if lost:
        fails.append(f"{rel}: with forced colours {lost} signs have no fill")
    return fails


async def launch(p):
    """The browser build that the pinned package names, so every machine draws the same pixels. It is fetched
    once when it is not there, and its system libraries when the machine lets this program install them. Only
    when that fails: the Chrome of the machine.

    Chromium does not start where the address space of a process is bounded (measured: it needs more than 80 GB
    of address space for its JavaScript engine; `ulimit -v 16000000` in tools/gate full). There the Firefox of
    the same pinned package draws the pages: the same checks, another engine. The note of the run names it."""
    import resource
    import shutil
    import subprocess
    play = [sys.executable, "-m", "playwright"]
    bounded = resource.getrlimit(resource.RLIMIT_AS)[0] != resource.RLIM_INFINITY
    if not bounded:
        root = os.geteuid() == 0 or (shutil.which("sudo") and subprocess.run(["sudo", "-n", "true"], capture_output=True).returncode == 0)
        steps = [None, play + ["install", "chromium"]] + ([play + ["install-deps", "chromium"]] if root else [])
        for step in steps:
            if step and subprocess.run(step, stdout=sys.stderr).returncode != 0:
                continue
            try:
                return await p.chromium.launch(), "Chromium"
            except Exception:
                pass
        return await p.chromium.launch(channel="chrome"), "Chrome"
    try:
        return await p.chromium.launch(), "Chromium"
    except Exception:
        pass
    for step in (None, play + ["install", "firefox"]):
        if step and subprocess.run(step, stdout=sys.stderr).returncode != 0:
            continue
        try:
            return await p.firefox.launch(), "Firefox (the address space is bounded: Chromium cannot start)"
        except Exception:
            pass
    return await p.firefox.launch(), "Firefox"


class NoBrowser(Exception):
    """The driver of Playwright or every browser did not start: the only error that is "no browser"."""


async def run(names=None, jobs=4):
    from playwright.async_api import async_playwright
    faces = cmaps()
    try:
        p = await async_playwright().start()
    except Exception as e:
        raise NoBrowser(first_line(e)) from e
    try:
        try:
            browser, engine = await launch(p)
        except Exception as e:
            raise NoBrowser(first_line(e)) from e
        todo = pages(names)
        gate = asyncio.Semaphore(jobs)

        async def one(path):
            async with gate:
                try:
                    return await check_page(browser, path, faces)
                except Exception as e:      # the page and its real error, never "no browser"
                    return [f"{os.path.relpath(path, STUDY.parent)}: {first_line(e)}"]
        results = await asyncio.gather(*(one(path) for path in todo))
        product = [path for path in todo if path.parent.name == "product"]
        if product:                     # the product pages again, over HTTP, with the header of the product
            server, origin = serve_with_policy()

            async def under(path):
                async with gate:
                    try:
                        return await policy_page(browser, origin, path)
                    except Exception as e:
                        return [f"{os.path.relpath(path, STUDY.parent)}: under the content security policy: {first_line(e)}"]
            try:
                results += await asyncio.gather(*(under(path) for path in product))
            finally:
                server.shutdown()
        version = browser.version
        await browser.close()
    finally:
        await p.stop()
    fails = [f for r in results for f in r]
    return fails, (f"rendered checks: {len(todo)} pages, {len(WIDTHS)} widths, 2 schemes, {len(product)} product pages under the "
                   f"content security policy, {engine} {version}")


def main(argv):
    try:
        fails, note = asyncio.run(run([a for a in argv if not a.startswith("--")] or None))
    except NoBrowser as e:
        # No browser is a failed check, with the reason in one line. Measured: a bare ubuntu:24.04 container has
        # no libatomic.so.1, so the driver of Playwright does not start there (apt-get install libatomic1).
        print(f"rendered checks: no browser: {e}\n"
              "  The checks need Chromium of the pinned Playwright, or Chrome. On a minimal system the driver of\n"
              "  Playwright needs libatomic1, and Chromium needs: python3 -m playwright install-deps chromium")
        return 1
    print(note)
    if fails:
        print("FAIL\n  " + "\n  ".join(fails))
        return 1
    print("rendered checks: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
