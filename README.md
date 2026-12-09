<p align="center"><img src="brand/svg/lockup.svg" width="420" alt="BigBrotr"></p>

<p align="center"><b>Brand, design system and product preview of BigBrotr, the Nostr Network Observatory.</b></p>

This repository shows what BigBrotr is and how it looks, before the code. The product is in [BigBrotr/bigbrotr](https://github.com/BigBrotr/bigbrotr). The work plan is in BigBrotr/bigbrotr-lab (`plan/PLAN.md`).

![Viewfinder, the BigBrotr design system](https://github.com/BigBrotr/design/blob/screens/style-index-cover-light.webp?raw=true)

## The two parts

| Part | What it settles | Start here |
|---|---|---|
| **Design system "Viewfinder"** | The logo and its variants, color with measured contrast, type, components, chart colors, terminal output, web screens, docs and the share image | [`style/README.md`](style/README.md) |
| **Product preview** | What BigBrotr does, how it works inside, how to configure, use, install and build it. About 230 choices, each with options and a ★ recommendation | [`preview/README.md`](preview/README.md) |

The READMEs show every page as images, so you can read everything on GitHub. To browse the pages themselves, clone the repository and open `index.html` in a browser. The pages work offline; the fonts are in the repository.

| Design system | Product preview |
|---|---|
| ![](https://github.com/BigBrotr/design/blob/screens/style-index-everything-at-a-glance.webp?raw=true) | ![](https://github.com/BigBrotr/design/blob/screens/preview-index.webp?raw=true) |

## Folders

| Folder | Content |
|---|---|
| `brand/` | The logo, traced from the original drawing, and every variant. The wordmark, the source fonts and the share image. See [`brand/README.md`](brand/README.md). |
| `system/` | Viewfinder as code: tokens, components, self-hosted fonts, and the scripts that build, check and photograph the pages. See [`system/README.md`](system/README.md). |
| `style/` | The design system as 7 pages. |
| `preview/` | The product preview as 15 pages. |

## Build and check

```sh
uv run --with fonttools brand/tools/build.py                        # logo, wordmark and lockup SVGs
python3 system/build.py                                             # stylesheets and tokens.json, then the checks
python3 system/build.py --check                                     # checks only: contrast, no color literals, files up to date
uv run --with playwright --with pillow python3 system/screens.py OUT   # screenshots for the READMEs
system/publish-screens.sh OUT                                       # replace the screens branch with them
```

Never edit generated files by hand: `brand/svg/*`, `system/tokens.json`, `preview/assets/site.css` and `style/assets/style.css`.

## Status

The design system is a proposal. The owner still has to confirm three style choices (`C-STY-1` to `C-STY-3`) and the product choices of the decision sessions in `plan/PLAN.md`. Everything on the pages is a mockup with invented data unless it is marked as measured.
