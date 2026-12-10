<p align="center"><img src="study/system/mark/lockup.svg" height="56" alt="BigBrotr"></p>

<p align="center"><b>The design of BigBrotr, the Nostr network observatory.</b></p>

This folder holds how BigBrotr looks and how it is named. It is published at https://bigbrotr.github.io/bigbrotr/ on every merge to `main`.

What the product does is in the specification, [`docs/spec/`](../docs/spec/). The plan is [`ROADMAP.md`](../ROADMAP.md). The decisions are in [`DECISIONS.md`](../DECISIONS.md).

## State

- **Stage 1, the product design specimen:** approved. It shows one direction, "Plain Sight", at real depth for a small set of cases. See [`study/README.md`](study/README.md).
- **Stage 2, the full system:** next. It builds every page and part that the product needs in this direction, and the site is then rebuilt in it.

![The cover of the specimen](study/screens/study-index-cover-light.webp)

## Layout

| Path | Content |
|---|---|
| `index.html` | The root page of the site. It links the specimen, the specification and the plan. |
| `study/` | The specimen: its pages, the product pages in `product/`, its system (tokens, stylesheets, fonts, mark) in `system/`, its generators in `tools/`, its screenshots in `screens/`, and its written spec `SPEC.md`. See [`study/README.md`](study/README.md). |
| `brand/` | The logo files for use outside the site: SVG variants, the share image and the wordmark fonts. They are built from the mark of `study/`. See [`brand/README.md`](brand/README.md). |

The pages need no script and work offline: the fonts are in the repository. To browse them, open `index.html` in a browser.

## Check

Run from this folder (`cd design`):

```sh
python3 study/tools/build.py --check
```

The Pages workflow and `tools/gate` run the same check. The build commands are in [`study/README.md`](study/README.md) and [`brand/README.md`](brand/README.md).
