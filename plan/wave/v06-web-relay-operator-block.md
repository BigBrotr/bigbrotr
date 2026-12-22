Title: The relay page tells the operator of the relay what this installation asks of it and how to limit it
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #810, #801

**Goal.** The operator of a relay who opens the page of their relay reads how this installation reads it, what it did there in 24 h, and where to limit or block it.

**Context.** `docs/spec/web.md#relay`, "For the operator of this relay": the block of the Summary tab with the `User-Agent` of this version, the line of the last 24 h (live and history sockets from `live`, the checks from `latency.checks`, the events received from `received.last_24h`; for an anonymous reader the line ends after the checks, `docs/spec/web.md#withheld`), the link to the operators page, and the contact of `[identity] contact`, not printed when none is set; with a refusal in force the block opens with the refusal line and "The pause is respected: no request until T." `docs/spec/config.md#identity` (the `User-Agent` and the operators page URL, one constant). `docs/spec/web.md#words` ("events received"; "the operator of this relay"). `received.last_24h` (`copies.d1` in `docs/spec/api.md` of today) and `latency.checks` are names of the API plan (#2291, `docs/spec/web.md#words`); a part whose field does not exist is not drawn. The relay page and its Summary: #810; `/v1/meta`: #801. Look: `design/study/product/relay.html`, `relay-refused.html`.

**Design.** One partial of the Summary tab. It reads fields of the two documents that the Summary reads already and of `/v1/meta`; it adds no read of ClickHouse. Out of scope: the operators page of the documentation site.

**Acceptance**
- [ ] `web::relay_operator_block`: for a collected relay the block holds the `User-Agent` of the running version, the sockets of `live`, `latency.checks` and, with a session, `last_24h` of `received`, each equal to its field, and the link to the operators page URL of the binary; an anonymous view has no events received.
- [ ] `web::relay_operator_contact`: with `[identity] contact` set the block prints it; with none the block has no contact line.
- [ ] `web::relay_operator_refused`: for a relay with a refusal in force the block starts with the refusal line of the page head and the sentence of the pause with its time.
