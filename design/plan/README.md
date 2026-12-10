# BigBrotr plan

What happens next, in what order, and what is in and out of scope. Three pages: the plan, [`plan/index.html`](index.html), what the project delivers, [`plan/deliverables.html`](deliverables.html), and the design review, [`plan/review.html`](review.html). Clone the repository and open them in a browser. Every choice id opens the choice on its page.

## The plan

| Part | Content |
|---|---|
| Where we are | What is done and what is open |
| Owner decisions | Four sessions: D1 style and name, D2 schema freeze, D3 first installable release, D4 conflicts between pages |
| Corpus studies | Studies A, B1, B2, C, D on the Python corpus, the later spikes as one-line stubs, what was removed as out of scope |
| Wave 1 | The v0.1 tracer and the freeze studies, the three chains, what to check before the issues go to GitHub |
| Release train | v0.1–v0.3 committed, v0.4–v0.6 direction, v0.7–v0.11 later; weeks after T0 |
| How we build | The project rules on top of the playbook: large blocks, parallel lanes, review until good, proof on a staging instance with real data, stress at scale |
| Next actions | Who does what next |

### Where we are

![Where we are](../screens/plan-where-we-are.webp)

### Owner decisions

![Owner decisions](../screens/plan-owner-decisions.webp)

### Corpus studies

![Corpus studies](../screens/plan-corpus-studies.webp)

### Wave 1

![Wave 1](../screens/plan-wave-1.webp)

### Release train

![Release train](../screens/plan-release-train.webp)

### How we build

![How we build](../screens/plan-how-we-build.webp)

### Next actions

![Next actions](../screens/plan-next-actions.webp)

## What the project delivers

The page `plan/deliverables.html`: every output of the project, in which release it arrives, and what lives outside the binary. 11 choices, `C-OUT-1` to `C-OUT-11`, each with a ★. The owner answers by id.

| Part | Content |
|---|---|
| In short | Five points and one diagram: from the repository to the release, the installation and the reader |
| The product | What a release contains, the binary and its roles, the surfaces and when they arrive, who it is for; C-OUT-1, the release in which each part arrives |
| Inside or outside the repository | Web interface, public access, documentation site, project site, demo, design site; C-OUT-2 to C-OUT-8 |
| Repositories and issues | The repositories of the organisation, one repository, where issues live, smaller outputs; C-OUT-9 to C-OUT-11 |
| Out of scope | The six rejected items and the product feature that stays next to each |
| How to answer | An example reply and the list of the choices |

### In short

![In short](../screens/plan-deliverables-in-short.webp)

### The product

![The product](../screens/plan-deliverables-product.webp)

### Inside or outside the repository

![Inside or outside the repository](../screens/plan-deliverables-inside-outside.webp)

### Repositories and issues

![Repositories and issues](../screens/plan-deliverables-repositories.webp)

### Out of scope

![Out of scope](../screens/plan-deliverables-out-of-scope.webp)

### How to answer

![How to answer](../screens/plan-deliverables-answer.webp)

## Design review: what holds and what changes

The page `plan/review.html`: the result of the design review of 2026-12-10. Each rule has an id, `R-01` to `R-56`, a status (holds, changes, new, waits, owner) and the preview pages to rewrite. The preview pages still show the text from before the review.

| Part | Content |
|---|---|
| In short | Four numbers, the summary and the status words |
| Engines and data | R-01 to R-09: engines, backup and export, late data, repeats, provenance at scale, modules, more than one host, statistics tables, compaction and exact counts |
| What is stored | R-10 to R-18: levels per kind, provenance, signature, filters, freeing space, deleted and replaced events, times of a sighting, rules that the statistics need |
| Collection and verification | R-20 to R-27: every byte is checked, one door to the record, NIP-77, keepalive, bad relay, scale test, reasons to reject an event, reads never slow the writer |
| Relays, census and NIP-66 | R-30 to R-39: what is a relay, aliases, checks, life cycle, write probe, extended NIP-66, networks, AUTH |
| Product and operation | R-40 to R-45: configuration, admin panel, install, later rows, contradictions between pages, releases |
| Security | R-50 to R-56: parsers, dial guard, output, queries, public mode, releases and containers, threat model |
| Still open | The measurements and studies that run, and the owner's answers |

### In short

![In short](../screens/plan-review-in-short.webp)

### Engines and data

![Engines and data](../screens/plan-review-engines.webp)

### What is stored

![What is stored](../screens/plan-review-stored.webp)

### Collection and verification

![Collection and verification](../screens/plan-review-verification.webp)

### Relays, census and NIP-66

![Relays, census and NIP-66](../screens/plan-review-census.webp)

### Product and operation

![Product and operation](../screens/plan-review-product.webp)

### Security

![Security](../screens/plan-review-security.webp)

### Still open

![Still open](../screens/plan-review-open.webp)
