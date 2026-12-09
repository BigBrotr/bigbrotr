# Viewfinder: the BigBrotr design system

A surveillance monitor that keeps a careful log.

- Paper to read on, night to watch on.
- The logo's violet for covers and as the only accent.
- An amber recording light for what is live now.
- Every number and timestamp in monospace.
- Viewfinder corners frame the one thing that matters on a screen.

The pages in `style/` show all of it. This file is the reference.

## Files

| File | Role |
|---|---|
| `tokens.css` | All values: brand, light and dark themes, states, data palettes, terminal, type, space, shape, motion. |
| `components.css` | Shell, type, viewfinder, code, terminal, tables, cards, pills, choices, figures, screens, controls. It uses token colors only. |
| `compat.css` | Maps the older names used by `preview/` to the tokens. |
| `fonts/` | The three font families as WOFF2, with their licences. The pages load them from here and work offline. |
| `tokens.json` | Generated: every token per theme and the measured contrast of each text color. |
| `build.py` | Writes `tokens.json`, `preview/assets/site.css` and `style/assets/style.css`, then runs the checks. |
| `screens.py`, `publish-screens.sh` | Render the screenshots that the READMEs show and put them on the `screens` branch. |

Commands, from the repository root:

```sh
python3 system/build.py            # write the generated files, then check
python3 system/build.py --check    # check only; exit 1 on a failure or a stale file
```

The checks:

- `components.css` and `compat.css` contain no color literal;
- every text token reaches 4.5:1 on paper and on surface, in both themes;
- the generated files match the sources.

## Themes

- Light values are on `:root`.
- Dark values apply with `prefers-color-scheme: dark`.
- `data-theme="light"` or `data-theme="dark"` forces a theme on the page or on any element (a mock screen, an embedded widget).

## Colour

Brand colours:

| Token | Value | Use |
|---|---|---|
| `--bb-violet` | `#5B2391` | Logo tile, covers, primary buttons, top bar. |
| `--bb-cream` | `#F7F3EC` | Logo drawing; text on violet (9.07:1). |
| `--bb-night` | `#140D1F` | Dark ground. |
| `--bb-rec` | `#F2A93B` | Recording light. Fills and dots only, never text on paper. |

Text tokens, WCAG 2.x contrast. Light is measured on paper `#F8F5EF`, dark on paper `#140D1F`.

| Token | Light | Ratio | Dark | Ratio |
|---|---|---|---|---|
| `--ink` | `#1A1424` | 16.50 | `#F2EDF7` | 16.47 |
| `--ink-2` | `#463D52` | 9.42 | `#CFC6DA` | 11.51 |
| `--muted` | `#6B6276` | 5.31 | `#A094AE` | 6.63 |
| `--accent` | `#5B2391` | 9.22 | `#B994F5` | 7.78 |
| `--live-ink` | `#177A52` | 4.90 | `#4FD1A0` | 9.90 |
| `--rec-ink` | `#9A5800` | 5.12 | `#F2A93B` | 9.50 |
| `--alert-ink` | `#B62E43` | 5.58 | `#FF7A8B` | 7.60 |
| `--info-ink` | `#2A62A8` | 5.66 | `#7EB4F2` | 8.76 |

Each state has three tokens:

- `-ink` for text;
- the plain name for fills;
- `-soft` for backgrounds.

A state is never shown by colour alone. It always has a word or a symbol: ● live, ▲ attention, ✕ error, ○ stopped, ✓ done.

### Data palettes

- **Categorical, `--d1` to `--d6`.** Use them in this fixed order and never cycle them. A seventh series goes into `--d-other`. Network colours are fixed: clearnet d1, tor d2, i2p d3, loki d4.
- **Sequential, `--s1` to `--s6`.** One hue, from least to most. The dark theme has its own steps; they are not inverted from the light ones.

Both themes were validated with the dataviz palette checker:

| Check | Requirement | Result |
|---|---|---|
| OKLCH lightness | inside the band | pass |
| Chroma | ≥ 0.10 | pass |
| Adjacent pairs under protan, deutan and tritan simulation | ΔE ≥ 8 | worst 11.8 light, 9.1 dark |
| Normal vision | ΔE ≥ 15 | pass |
| Contrast on paper and surface | ≥ 3:1 | pass |
| Sequential ramps | monotone, ends ≥ 2:1 | pass |

## Type

All three families use the SIL Open Font License. The font files are in `brand/fonts/`.

| Role | Family | Weights |
|---|---|---|
| Display, headings | Bricolage Grotesque | 650, 750 |
| Text | Instrument Sans | 400–600 |
| Numbers, times, ids, code, labels | Martian Mono | 400, 500 |

Size scale in px: 12, 14, 16, 19, 24, 32, 44, 60. Body text has a line height of 1.6.

Labels and stamps are uppercase Martian Mono at 11 px with +0.08em letter spacing.

## Shape, space, motion

- **Space.** A 4 px scale: 4, 8, 12, 16, 24, 32, 48, 64, 96.
- **Radius.** 4, 8 and 14.
- **Lines.** 1 px lines instead of heavy boxes.
- **Shadows.** Only on mock screens and overlays.
- **Motion.** 160 ms with one curve. The recording dot blinks only when reduced motion is not requested.

## The viewfinder and the log

- Use **one viewfinder per screen**, around the main number, the product image or the answer.
- Put the **stamp** in the top corner: source and time, uppercase mono, UTC with a `Z`.
- Put the **recording dot** next to the stamp only when the data is live.
- **Corners** use `--line-strong` at rest and `--accent` when the element is selected.

## Terminal

- Use only the 16 ANSI colours, so the user's terminal theme decides the exact shades.
- Colour turns off when output is not a TTY, when `NO_COLOR` is set, or with `--color never`.
- Each symbol has one meaning: ● live, ▲ attention, ✕ error, ○ stopped, ✓ done.
- Every error says what failed, why, and what to change.
- No emoji, no ASCII art, no start banner.
