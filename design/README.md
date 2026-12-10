<p align="center"><img src="brand/svg/lockup.svg" width="420" alt="BigBrotr"></p>

<p align="center"><b>Brand, design system and product preview of BigBrotr, the Nostr Network Observatory.</b></p>

This folder holds everything to review before the code: how BigBrotr looks, what it is, and how it gets built. The site is published at https://bigbrotr.github.io/bigbrotr/. Issues and code cite these pages by path, for example `design/preview/data.html#C-DATA-6`.

![Viewfinder, the BigBrotr design system](screens/style-index-cover-light.webp)

**Open now: the product design specimen (stage 1)**, for the owner to approve or correct: [`study/README.md`](study/README.md), or on the site at https://bigbrotr.github.io/bigbrotr/study/. It is one direction for the design of the product itself: the terminal, the web interface, the charts, the documents, and the names of the command line, the API, SQL, the configuration and the code. It replaces the three style directions. The design system "Viewfinder" below is provisional until the owner decides.

![The product design specimen](screens/study-index-cover-light.webp)

## The three parts

| Part | What it settles | Start here |
|---|---|---|
| **Design system "Viewfinder"** | The logo and its variants, color with measured contrast, type, components, chart colors, terminal output, web screens, docs and the share image | [`style/README.md`](style/README.md) |
| **Product preview** | What BigBrotr does, how it works inside, how to configure, use, install and build it. About 230 choices, each with options and a ★ recommendation | [`preview/README.md`](preview/README.md) |
| **Plan** | What happens next: four owner decision sessions, five corpus studies, wave 1, the release train in weeks after T0. What the project delivers: release content, surfaces, outputs outside the binary, repositories and issues. The design review: what holds and what changes | [`plan/README.md`](plan/README.md) |

The READMEs show every page as images, so you can read everything on GitHub. To browse the pages themselves, clone the repository and open `index.html` in a browser. The pages work offline; the fonts are in the repository.

| Design system | Product preview |
|---|---|
| ![](screens/style-index-everything-at-a-glance.webp) | ![](screens/preview-index.webp) |

## Folders

| Folder | Content |
|---|---|
| `brand/` | The logo, redrawn from the original drawing, and every variant. The wordmark, the source fonts and the share image. See [`brand/README.md`](brand/README.md). |
| `system/` | Viewfinder as code: tokens, components, self-hosted fonts, and the scripts that build, check and photograph the pages. See [`system/README.md`](system/README.md). |
| `screens/` | Generated screenshots of every page, used by the READMEs. |
| `style/` | The design system as 7 pages. |
| `preview/` | The product preview as 15 pages. |
| `plan/` | The plan as three pages: the plan, the deliverables and the design review. |
| `study/` | The product design specimen (stage 1): pages, its own tokens, fonts, mark and generators, and the written spec. See [`study/README.md`](study/README.md). |

## Build and check

Run from this folder (`cd design`).

```sh
uv run --with fonttools brand/tools/build.py                        # logo, wordmark and lockup SVGs, from the drawing of study/tools/mark.py
python3 system/build.py                                             # stylesheets and tokens.json, then the checks
python3 system/build.py --check                                     # checks only: contrast, no color literals, files up to date
uv run --with playwright --with pillow python3 system/screens.py screens   # screenshots for the READMEs
```

Never edit generated files by hand: `brand/svg/*`, `screens/*`, `system/tokens.json`, `preview/assets/site.css` and `style/assets/style.css`. The specimen has its own list in [`study/README.md`](study/README.md); `python3 system/build.py --check` checks it too.

## Status

The product design specimen in `study/` is a proposal that waits for the owner. The design system "Viewfinder" is provisional. The owner still has to confirm three style choices (`C-STY-1` to `C-STY-3`) and the product choices of the decision sessions in the [plan](plan/README.md). Everything on the pages is a mockup with invented data unless it is marked as measured.
