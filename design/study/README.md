# The product design specimen

One direction for the design of BigBrotr itself: how the product looks on every surface, and how it is named and shaped below the surface. It is shown at real depth for a small set of cases. The owner approved the direction. Stage 2 builds the full system in it; its first part repaired the craft of these pages and added the checks that keep a class of defect from coming back.

Browse the pages on the site: https://bigbrotr.github.io/bigbrotr/study/

The rules, the decisions with what was rejected, and the critique of the earlier material are in [`SPEC.md`](SPEC.md). Every number on the pages is a mockup unless it is marked measured.

![The cover of the specimen](screens/study-index-cover-light.webp)

## The direction

BigBrotr watches what is in plain sight and shows it plainly: it says what it saw, where, when and how, and it says just as clearly what it did not see.

1. **Mono is the record.** A stored or measured value is in the mono face; the words about it are in the text face.
2. **Unknown is not zero.** The lens has four states: seen, partly, looked and saw nothing, did not look. They are the same on the terminal, on the web and in a chart.
3. **Every figure names its source.** A block ends with the public view it reads, the time it is true for, and a link to the query.
4. **One violet.** The brand and the only accent: a link, the focus, the selected thing.
5. **Rules, not boxes.** One ink rule starts a block; hairlines inside.
6. **Text first.** The terminal is the first surface; a web page works with no script; an id is shown in full.
7. **Plain words.** What happened, why with the numbers, what to do next as commands.

![One fact on every surface](screens/study-index-one.webp)

## The pages

| Page | What it settles |
|---|---|
| [`index.html`](index.html) | The overview: the direction, the rules, one fact on every surface, the questions for the owner |
| [`foundations.html`](foundations.html) | The mark redrawn, the wordmark, colour with measured contrast, type, the lens and the marks, space and lines, the base components, tone |
| [`terminal.html`](terminal.html) | What the `bigbrotr` command prints: sessions in colour, without colour and in ASCII; an error and a refusal; output for scripts; the rules |
| [`web.html`](web.html) | The catalogue of every route of the web interface, with its files (`product/`) and the state each shows; the key pages at 390 and 1400 px, light and dark; the page rules |
| [`data.html`](data.html) | The chart forms the product needs, drawn as the server will draw them; the measured palette; what a chart never does |
| [`docs.html`](docs.html) | A page of the documents site, the API reference that the binary serves, the API as a person sees it, the README |
| [`names.html`](names.html) | The vocabulary of the specification and the grammar of the command line, the HTTP API, the SQL views, the configuration, the alerts, metrics and logs, and the Rust code |

### Identity and foundations

![The mark and its construction](screens/study-foundations-identity.webp)

![Colour with measured contrast](screens/study-foundations-colour.webp)

![Type](screens/study-foundations-type.webp)

![The lens and the marks](screens/study-foundations-lens.webp)

### Terminal

![One transcript in three ways](screens/study-terminal-three.webp)

![A refusal, an error, a warning](screens/study-terminal-messages.webp)

### Web interface

The event page with its provenance, the relay page and the operator view. Each is a real HTML document in [`product/`](product/).

| 1400 px, light | 1400 px, dark |
|---|---|
| ![](screens/study-product-event-1400-light.webp) | ![](screens/study-product-event-1400-dark.webp) |
| ![](screens/study-product-relay-1400-light.webp) | ![](screens/study-product-relay-1400-dark.webp) |
| ![](screens/study-product-status-1400-light.webp) | ![](screens/study-product-status-1400-dark.webp) |

| Event, 390 px | Relay, 390 px | Operator view, 390 px | Event, 390 px, dark |
|---|---|---|---|
| ![](screens/study-product-event-390-light.webp) | ![](screens/study-product-relay-390-light.webp) | ![](screens/study-product-status-390-light.webp) | ![](screens/study-product-event-390-dark.webp) |

A screenshot shows the top 2000 px of a page. Every other product page is on the site: `web.html` lists every route with its files and states, and `docs.html` shows the documents page and the API reference.

### Data graphics

![The chart forms](screens/study-data-forms.webp)

![The measured palette](screens/study-data-palette.webp)

### Documents and API

![The API reference](screens/study-docs-reference.webp)

### Names and interfaces

![The vocabulary](screens/study-names-vocabulary.webp)

## Build and check

Run from the `design/` folder.

```sh
python3 study/tools/build.py                          # every generated part of the pages and the one product stylesheet; then the checks
python3 study/tools/build.py --check                  # the checks only: what the Pages workflow and tools/gate run
uv run --with fonttools --with brotli --with skia-pathops study/tools/signs.py     # after a sign changes: system/signs.svg and the two sign fonts
uv run --with fonttools --with skia-pathops --with uharfbuzz study/tools/mark.py   # the mark, the wordmark, the lockups
uv run --with cairosvg --with pillow --with numpy --with playwright --with fonttools --with skia-pathops --with uharfbuzz \
    study/tools/mark_px.py --overlap --share                                       # the pixel views, the overlap with the original, the share image
python3 brand/tools/build.py                                                      # after the mark changes: the copies in brand/ (--check: are they current?)
uv run --with playwright==1.65.3 python3 study/tools/frames.py                     # after a product page changes: the height of each frame
uv run --with playwright==1.65.3 --with pillow python3 study/tools/screens.py      # the screenshots in screens/: this file and the picture on the web page
```

The checks draw every page in a browser (`tools/render.py`). `build.py` gets the browser and the libraries on its first run: with `uv` when the machine has it, else into `~/.cache/bigbrotr-design/`. The browser is Chromium; where the address space is bounded (`tools/gate full`) it is Firefox, which needs `playwright install firefox` and its system libraries once. The list of checks is at the end of [`SPEC.md`](SPEC.md).

Never edit by hand: `screens/*`, `system/bigbrotr.css`, `system/tokens.json`, `system/signs.svg`, the two sign fonts, `system/mark/*` (but `source/`, the owner's bitmap and the first trace, and `px/camera-before.png`, the camera before its front was redrawn, which `mark_px.py --before` made once), and the parts of the pages between generator markers (comments such as `<!-- term:… -->`, `<!-- chart:… -->`, `<!-- contrast:… -->`, `<!-- gen:… -->`, `<!-- signs -->`; each names or follows the tool that writes it).
