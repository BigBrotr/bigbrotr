Title: The alert post has one line for a chat in text and content, and notify test proves both targets on the day they are set
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #622

**Goal.** A Slack, Mattermost or Discord webhook shows an alert of BigBrotr with no glue, and the operator learns that a target works when they set it.

**Context.** `docs/spec/deploy.md#monitoring` (the body with `text` and `content`, `type` `test`, the `notify test` lines), `docs/spec/flow.md#alerts` ("Where alerts go"), `docs/spec/cli.md#short-commands` (`notify test`, its exit codes). #622 posts `bigbrotr.notify/1` with no key that a chat receiver shows: an incoming webhook of Slack or Mattermost reads `text`, a Discord webhook reads `content`, and ntfy prints the whole body unless its URL names a field. After writing `secrets/notify_url`, the first sign that the URL is wrong is the first real alert.

**Design.** The body type of #622 gains `text` and `content`, the same one line: `[<instance>] <severity> · <alert>: <value> · fix: <first fix> · <doc>`; a `resolved` post says `resolved` in place of the severity. `bigbrotr notify test` reads both secret files under the file rules: those of `BIGBROTR_NOTIFY_URL_FILE` and `BIGBROTR_HEARTBEAT_URL_FILE` as maintain does, and with no variable `$BIGBROTR_SECRETS_DIR/notify_url` and `heartbeat_url`, as the `cli` service runs it. It sends one post with `"type": "test"` and the alert name `Test`, and one heartbeat request, and prints one line per target with the HTTP status and the time, never a URL; `--json` prints `bigbrotr.notify.test/1`. It writes nothing into `alert_state`. Exit 0 when each target that is on answered 2xx, 1 when one did not, 2 when none is on. The committed schema `notify-1.json` gains the two keys and the value `test`. Out of scope: a receiver per service, templates.

**Acceptance**
- [ ] `alerts::notify_text_for_chat`: `text` and `content` of a `firing` and a `resolved` post of `BackupLate` are the line of the spec, equal to each other, with no relay byte
- [ ] `notify::test_reaches_both_targets` (local receivers; once by the two variables, once by `BIGBROTR_SECRETS_DIR` alone): the receiver of `notify_url` gets one post of type `test`, the heartbeat receiver one GET; the text is one line per target with `200`; exit 0
- [ ] `notify::test_names_a_dead_target`: a receiver that answers 404 gives exit 1 and a line with `404`; no line holds a byte of either URL
- [ ] `notify::test_with_no_target`: both files missing gives exit 2 and names the two files
- [ ] `notify::test_writes_no_alert_state`: `alert_state` has the same rows before and after `notify test`
