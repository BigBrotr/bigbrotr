Title: Owner: the old site redirects /docs/<version>/ to the built documentation, so every link that the binary prints opens
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: #653

**Goal.** A person who follows `https://bigbrotr.com/docs/0.1/setup` from a line of `status` lands on the page, before the domain points at the Pages site.

**Context.** `docs/spec/product.md#project-choices` ("Project site and domains", "The documentation site URL": one address, `https://bigbrotr.com/docs/<version>/…`), `docs/spec/cli.md#rules` (a text for people names a page of the documentation site by its full URL), `ROADMAP.md#owner-steps`. The binary prints such a URL in each alert, in the `setup` line and in several refusals. Until the owner step of v1.0 points `bigbrotr.com` at the Pages site, the built pages are at the GitHub Pages address of the repository, and `bigbrotr.com` is the old site; it already redirects `/operators` (the owner, 2026-12-22).

**Design.** On the old site, one rule: until the tag `0.10.0`, `/docs/<version>/<path>` redirects (302) to `https://bigbrotr.github.io/bigbrotr/docs/dev/<path>`, because every build that runs is a build of `dev`: it prints the version 0.1, and the site has pages of a version only for a tag. From that tag on, it redirects to the same path of the built documentation. The owner adds it when #653 has published the first documentation site. The test of #2434 checks that each page exists; this step makes the address of the binary reach it.

**Acceptance**
- [ ] `curl -sIL https://bigbrotr.com/docs/0.1/alerts` ends with status 200 at `https://bigbrotr.github.io/bigbrotr/docs/dev/alerts`, and `curl -sI https://bigbrotr.com/operators` still answers as before
