Title: Owner: v0.2-run.sh reports the relays whose host was paused, per family, as v0.2 writes no day counters
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** The held-out script of `docs/EXIT.md#v0.2` row 4 reports what v0.2 writes about refusals: the relays whose host was paused in the run, per family.

**Context.** Owner decision 2026-12-18 (`DECISIONS.md`, the day counters row): nothing writes `day`, `conns_day` and `refusals_day` before v0.3. The start mode copies only rows with a `day`, so the check prints nothing about refusals. At v0.2 collect writes the host pause, `refused_until`, into every row of the host. `tests/acceptance/` is the owner's. These edits do not touch the lines that #1731 changes (the minute loop of the start mode, the cold bytes check).

**Design.** In `tests/acceptance/v0.2-run.sh`:

1. Start mode: delete the statement `$PG -c "SELECT $t, r.url, s.day, s.conns_day, …" >> "$RUN_LOG/relay_status.tsv" || true` (two lines).
2. Check: replace the four lines from `if [ -s "$RUN_LOG/relay_status.tsv" ]; then` to its `fi` with

```
echo "relays whose host was paused in the run, per family (reported; the day counters come at v0.3):"
$PG -c "SELECT r.url FROM relay_status AS s JOIN relay AS r ON r.id = s.relay
  WHERE s.refused_until >= to_timestamp($start / 1000.0)" \
  | python3 "$ORACLE" software | awk 'NF > 1 { print $2 }' | sort | uniq -c
```

`NF > 1` drops the empty line that `oracle.py software` prints with no paused host.

3. Header: in the start mode text, the two lines "copies every 10 minutes the relay_status day counters to relay_status.tsv" and "and the open alerts to alerts.tsv" become one, "copies every 10 minutes the open alerts to alerts.tsv"; the two lines from "- reported, no pass value: refusals per software family" become

```
# - reported, no pass value: the relays whose host was paused in the run (refused_until at or after RUN_START), the
#   relays with refused and inconsistent sessions and the broad-filter flags, each per family. The refusal measure
#   comes at v0.3, from the checks rows; its pass value is a row of the v1.0 runs.
```

In `tests/acceptance/oracle/oracle.py`, the usage text of `refusal`: the two lines that start with `"<unix s> <url>` and with `checks rows from v0.3;` become

```
          "<unix s> <url> <day> <connection attempts> <refusals>" (the checks rows, from v0.3; the largest copy of a
          day counts), the relays with refusals above the share
```

**Acceptance**
- [ ] `tests/acceptance/v0.2-run.sh` on `dev` holds these lines and names no `relay_status.tsv`, `oracle.py` holds the new usage line, and `sh -n tests/acceptance/v0.2-run.sh` passes
