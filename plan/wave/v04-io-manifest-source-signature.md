Title: The export manifest names its source and its coverage and is signed by the identity key, and an import keeps the source
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #691, #712, #2005

**Goal.** A stranger sees which installation made an export folder and whether the folder can answer "not seen"; an import says whose evidence it holds.

**Context.** `docs/spec/data.md#export` (the keys `source` and `coverage`, the rule of `MANIFEST.sig`), `docs/spec/data.md#import` ("The source"). #691 fixes the manifest schema and the golden folder, #712 writes the folder, #2005 imports it; `imports.source` expects `export:<instance>` and the manifest had no instance. Found by the review of the network side (2026-12-22, P22 to P24).

**Design.** `export` writes `source` (`instance`: `[identity] name`, else `BIGBROTR_INSTANCE`; `npub` from the identity key file; `vantage` from the newest `rounds` row, `null` when empty; `networks`) and `coverage` (the `sessions` rows of the folder by status, `ok` and the others together; the first and last `created_at` month that an `ok` session covers; `null` months when none). When the identity key file exists it writes `MANIFEST.sig` after the manifest: one line of hex, the BIP-340 signature by `core::sign` of the SHA-256 of the manifest bytes. `import export` verifies it against `source.npub`, writes `export:<instance>` to `imports.source`, and puts `source` and `signed` in `bigbrotr.import/1`. The manifest schema and the golden folder of #691 gain the keys. Hostile, race and restricted cases: a signature that does not verify, or an `npub` that is no key, refuses the folder with exit 2 before any row; a folder with no `MANIFEST.sig` imports with `signed` false; an instance name is shown as inert text. Out of scope: a comparison of two folders (a later row).

**Acceptance**
- [ ] `export::manifest_names_source`: on a fixture record the manifest holds `source` and `coverage` equal to the test's own SQL over `sessions`; two exports of one cut are byte-identical, `MANIFEST.sig` included
- [ ] `export::manifest_signature_verifies`: the signature verifies against `source.npub` with the test's own BIP-340 check; with no identity key file there is no `MANIFEST.sig` and the manifest has `npub` `null`
- [ ] `import::keeps_source`: after `import export` the `imports` row has `export:<instance>`, and the report holds the `source` object and `signed` true; the same folder without `MANIFEST.sig` gives `signed` false
- [ ] `import::bad_signature_refused`: one changed byte of `MANIFEST.json` gives exit 2 and no `imports` row
