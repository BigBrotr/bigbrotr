# BigBrotr

Nostr Network Observatory: open-source software in Rust that anyone can host. It finds relays, monitors them, collects their public events with provenance (which relay had which event, first seen when), and serves the data: CLI, read-only SQL, exports, HTTP API.

**Phase: design review.** No product code yet. The specification is the site in `design/`, published at https://bigbrotr.github.io/bigbrotr/. When the owner approves wave 1, the playbook kit is installed (`design/plan/index.html`, "Next actions") and this file is replaced by the kit's `AGENTS.md`.

## Where things are

| Path | Content |
|---|---|
| `design/style/` | Design system "Viewfinder": brand, colour, type, components, charts, terminal, web, docs |
| `design/preview/` | Product preview, 15 pages; every choice has an anchor `#C-<PAGE>-<n>` and a ★ recommendation |
| `design/plan/index.html` | The plan of record until T0: decision sessions, corpus studies, wave 1, release train |
| `design/brand/`, `design/system/` | Logo sources and generated SVGs; tokens, components, fonts, build and screenshot scripts |

## Commands (from `design/`)

| Task | Command |
|---|---|
| Build stylesheets and `tokens.json`, then check | `python3 system/build.py` |
| Check only (contrast, colour literals, stale files) | `python3 system/build.py --check` |
| Logo SVGs | `uv run --with fonttools brand/tools/build.py` |
| Screenshots for the READMEs | `uv run --with playwright --with pillow python3 system/screens.py screens` |
| Serve the site to the owner | `python3 -m http.server 8000 --bind 127.0.0.1`; the owner runs `ssh -N -L 8000:127.0.0.1:8000 bigbrotr-dev` |

## Rules

- Work on a branch, open a PR, merge when the checks pass. `main` holds only the final, current state.
- All repository text is Simple Technical English: short sentences, common words, one term per concept (`design/preview/product.html`, vocabulary).
- An owner decision is written on its choice (★ moves, status "decided" and date) and on every page that depends on it, in one PR. The plan page stays consistent with the preview.
- Every colour comes from `design/system/tokens.css`; never edit generated files (`brand/svg/*`, `screens/*`, `system/tokens.json`, `*/assets/site.css`, `*/assets/style.css`).
- After a visible change: `python3 system/build.py --check`, regenerate `screens/`, check pages at 390 and 1400 px in light and dark.
- Mark every number as measured, estimate or mockup.
- Out of scope: a public data service, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, crawler identity policy, the owner's personal infrastructure.

## Project facts an agent cannot read from the code

- Development VM `bigbrotr-dev`: sources in `/work/src`, scratch in `/work/scratch`. `/data` is reserved for production: never use it.
- Python corpus, read-only and the only copy: `/work/archive/bigbrotr-python-2026` (167,425,709 events, 3,864,316,584 sightings, 111 GB Parquet; README and MANIFEST inside).
- The earlier studies and the pre-design draft (32 issues, repository seed) are in the history of the archived `BigBrotr/bigbrotr-lab`, commit `9f82548`.
- Method: the project playbook, https://github.com/VincenzoImp/project-playbook (on the VM in `/work/src/project-playbook`).
