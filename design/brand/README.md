# BigBrotr brand

The logo is the owner's drawing: the Nostr ostrich with a surveillance camera on its head
(`study/system/mark/source/original-790.png`). It is redrawn as geometry on a grid of 96 units by
`study/tools/mark.py`, which writes every file of the mark into `study/system/mark/`. The
foundations page of the specimen shows the construction, the sizes and the wrong uses.

This folder holds a copy of those files for use outside the site. Never edit a file here by hand:
change the numbers in `study/tools/mark.py`, then run, from the `design/` folder:

```sh
uv run --with fonttools --with skia-pathops --with uharfbuzz study/tools/mark.py
uv run --with cairosvg --with pillow --with playwright study/tools/mark_px.py --share
python3 brand/tools/build.py            # copies the files; --check fails when a copy is stale
```

## Files

| File | Use |
|---|---|
| `svg/mark.svg` | **The logo.** The drawing on its violet tile. README, site, social, app icon. 48 px and larger |
| `svg/mark-white.svg`, `svg/mark-night.svg` | The same on a white tile (on violet, on photos, in print) and on a night tile (where violet is too loud) |
| `svg/glyph.svg` | The drawing alone in `currentColor`, no tile: inline in text and interfaces |
| `svg/small.svg`, `-white`, `-night` | **The small cut** for 20 to 47 px: the head and the whole camera, enlarged |
| `svg/small-16.svg`, `-white`, `-night`; `svg/favicon.svg` | **The 16 px cut** for 16 to 19 px, and the favicon |
| `svg/wordmark.svg` | The name in Atkinson Hyperlegible Next 700, tracking −0.02 em, outlined, `currentColor` |
| `svg/lockup.svg`, `svg/lockup-dark.svg` | Mark and name side by side, for light and dark grounds |
| `svg/lockup-stacked.svg`, `svg/lockup-stacked-dark.svg` | Mark above the name, for square places |
| `png/mark.png` | The logo as a picture, 512 × 512, for a place that takes no SVG. The site has it at `/brand/mark.png`: the profile of a ranking that an installation publishes names that address |
| `png/social-card.png` | The share image, 1200 × 630 (`og:image`, the social preview of the repository) |

## Values

| Token | Value | Origin |
|---|---|---|
| violet | `#5B2391` | The owner's tile is `#65227D` (median); the redraw takes a deeper, bluer violet that is also the accent of the interface |
| white | `#F7F5FB` | The drawing |
| night | `#0F0D15` | The night tile and the dark ground |
| tile radius | 2.4 of 96 (2.5 %) | Measured on the original |

The name is written **BigBrotr**: two capitals, as on the original banner. The same word in running
text; `bigbrotr` only for the command, the crate and the file.

## Licence

The logo and the name are the project's marks; the files are MIT-licensed with the rest of the
repository.
