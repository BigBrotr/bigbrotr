Title: The export manifest names its source and is signed by the identity key, and an import keeps the source
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io, core, app
Depends on: #691, #712, #2005

**Goal.** A stranger sees which installation made an export folder and can check it; an import says whose evidence it holds.

**Context.** `docs/spec/data.md#export` (the key `source`, the rule of `MANIFEST.sig`), `docs/spec/data.md#import` ("The source"). #691 fixes the manifest schema and the golden folder, #712 writes the folder, #2005 imports it; `imports.source` expects the name of the source, which the manifest lacked. The plan of the reader side adds more keys of `source`; this issue builds `name`, `npub` and the signature. Found by the review of the network side (2026-12-22, P22 to P24).

**Design.** `export` writes `source`: `name` (`[identity] name`, else `BIGBROTR_INSTANCE`) and `npub` (from the identity key file; `null` with no file). With the file it writes `MANIFEST.sig` after the manifest: one line of hex, the BIP-340 signature of the SHA-256 of the manifest bytes, by `core::sign` with 32 zero bytes as auxiliary data, so one manifest has one signature. `import export` verifies it against `source.npub`, writes `export:<name>` to `imports.source`, and puts `source` and `signed` in `bigbrotr.import/1`. The manifest schema and the golden folder of #691 gain `source`. `key show` (`crates/bigbrotr/src/key.rs`) names the export among the uses of the identity key: the assertion "used from v0.5" of `crates/bigbrotr/tests/key.rs` changes with it, and so do the three lines of `docs/spec/cli.md` that print it (the row of `key` in `#commands`, the example and the Release line of `#key`; a `Spec change:` line). Hostile, race and restricted cases: a signature that does not verify, or an `npub` that is no key, refuses the folder (exit 2) before any row; a folder with no `MANIFEST.sig` imports with `signed` false; the name of a source is shown as inert text. Out of scope: comparing two folders (a later row).

**Acceptance**
- [ ] `export::manifest_names_source` (a fixed test clock): the manifest holds `source` with the name and the npub of the installation; two exports of one cut at the same clock time give the same bytes of `MANIFEST.json` and of `MANIFEST.sig`
- [ ] `export::manifest_signature_verifies`: the signature verifies against `source.npub` with the test's own BIP-340 check; with no identity key file there is no `MANIFEST.sig` and `npub` is `null`
- [ ] `import::keeps_source`: after `import export` the `imports` row has `export:<name>`, and the report holds the `source` object and `signed` true; the same folder without `MANIFEST.sig` gives `signed` false
- [ ] `import::bad_signature_refused`: one changed byte of `MANIFEST.json` gives exit 2 and no `imports` row
