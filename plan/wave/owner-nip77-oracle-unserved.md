Title: Owner: the NIP-77 oracle of v0.2 row 6 does not count as missing an id that the session counted unserved
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** `tests/acceptance/v0.2-nip77.sh` judges `docs/EXIT.md#v0.2` row 6 as it now reads.

**Context.** Owner decision of 2026-12-15 (`docs/spec/collect.md#nip77`): an `ok` `neg` session can hold unserved ids, with no sighting. After a transient failure the walk returns such an id and a correct build fails row 6. `tests/acceptance` is `PROTECTED`.

**Design.** Apply to `tests/acceptance/oracle/oracle.py`, `check_windows`:

```diff
@@ -497,9 +497,11 @@
-        rows = sql("SELECT r.nurl, toString(s.id), toString(s.t_from), toString(s.t_to), toString(toUnixTimestamp64Milli(s.started)) "
+        rows = sql("SELECT r.nurl, toString(s.id), toString(s.t_from), toString(s.t_to), toString(toUnixTimestamp64Milli(s.started)), "
+                   "arrayStringConcat(arrayMap(x -> lower(hex(x)), s.unserved), ',') "
                    "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay "
-                   "WHERE toString(s.method) = %s AND toString(s.status) = 'ok' AND s.t_to > s.t_from AND s.t_from < %d %s %s "
+                   "WHERE toString(s.method) = %s AND toString(s.status) = 'ok' AND s.t_to > s.t_from AND s.t_from < %d %s %s %s "
                    "ORDER BY %s LIMIT 1 BY r.nurl" % (DB, RELAYS, quote(opt.method), day,
-                   "AND s.ended >= now64(3) - INTERVAL %d SECOND" % opt.fresh if fresh else "", since, "s.ended DESC" if fresh else "rand()"))
-        for url, sid, t_from, t_to, started in rows:
+                   "AND s.ended >= now64(3) - INTERVAL %d SECOND" % opt.fresh if fresh else "", since,
+                   "AND s.missing <= length(s.unserved)" if opt.method == "neg" else "", "s.ended DESC" if fresh else "rand()"))
+        for url, sid, t_from, t_to, started, unserved in rows:
@@ -519 +521,2 @@
-            missing, extra = set(got) - set(first), set(first) - set(got)
+            counted = (set(got) - set(first)) & set(filter(None, unserved.split(",")))  # collect.md#nip77
+            missing, extra = set(got) - set(first) - counted, set(first) - set(got)
@@ -526,2 +529,2 @@
-            print("%s %s session %s window %d..%d: walk %d, record %d, missing %d, extra %d%s" % (
-                "FAIL " if wrong else "ok   ", url, sid, win[0], win[1], len(got), len(first), len(missing), len(extra),
+            print("%s %s session %s window %d..%d: walk %d, record %d, missing %d, unserved %d, extra %d%s" % (
+                "FAIL " if wrong else "ok   ", url, sid, win[0], win[1], len(got), len(first), len(missing), len(counted), len(extra),
```

In `v0.2-nip77.sh`, the comment `... in the record of that relay: 0 missing;` becomes `... in the record of that relay or in the session's unserved: 0 missing (no session with missing above 100);`.

**Acceptance**
- [ ] `python3 tests/acceptance/oracle/oracle.py self-test` passes, and `tests/acceptance/v0.2-nip77.sh` on the v0.2 run prints `unserved N` on each checked relay line
