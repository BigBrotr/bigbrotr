# BigBrotr brand

The logo is the original drawing: the Nostr ostrich with a surveillance camera on its head. Every
file in `svg/` is generated from one source, the vector trace of the original
(`source/original-logo-790.png` -> `source/trace-paths.txt`), by `tools/build.py`. Never edit a
file in `svg/` by hand: change the source or the script and run it again.

```sh
cd design && uv run --with fonttools brand/tools/build.py
```

## Files

| File | Use |
|---|---|
| `svg/mark.svg` | **The logo.** Violet tile, warm-white drawing. README, site, social, app icon |
| `svg/mark-cream.svg` | Warm-white tile, violet drawing: on violet or photographic grounds |
| `svg/mark-night.svg` | Night tile, warm-white drawing: dark interfaces |
| `svg/glyph.svg` | The drawing alone in `currentColor`, no tile: inline in text and UI |
| `svg/glyph-ink.svg`, `svg/glyph-white.svg` | The drawing alone in one colour: print, embossing, photos |
| `svg/camera.svg` (`favicon.svg`) | **The small cut** for 32 px and below: the original camera, enlarged on the tile |
| `svg/camera-cream.svg`, `svg/camera-night.svg` | The small cut on the other grounds |
| `svg/wordmark.svg`, `-cream`, `-violet` | The name, Bricolage Grotesque 750, outlined |
| `svg/lockup.svg`, `svg/lockup-cream.svg` | Logo and name side by side, for light and dark grounds |
| `png/social-card.png` | 1200 × 630 share image (`og:image`, GitHub social preview), rendered from `social/card.html` |

## Values

| Token | Value | Origin |
|---|---|---|
| violet | `#5B2391` | Sampled from the original tile (`#64207E`), cleaned to a deeper, purer violet |
| cream | `#F7F3EC` | The original drawing's warm white |
| night | `#140D1F` | Dark ground, violet-tinted |
| tile radius | 80 / 3160 (2.5 %) | Measured on the original's alpha channel |

The name is written **BigBrotr**: two capitals, as on the original banner. The same word in running
text; `bigbrotr` only for the command, the crate and package names.

## Licence

The logo and the name are the project's marks; the files are MIT-licensed with the rest of the
repository. The fonts in `fonts/` (TTF, used to outline the wordmark) and in `../system/fonts/` (WOFF2, used by the pages) are under the SIL Open Font License 1.1. The licence files are beside them.
