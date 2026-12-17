Title: Owner: the v0.2 run script judges no InsertRejected from system.query_log, as no rule fills the alerts of status before v0.3
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** `tests/acceptance/v0.2-run.sh` judges "no `InsertRejected`" of `docs/EXIT.md#v0.2` row 4 on a source that v0.2 fills.

**Context.** The script reads `.alerts` of `status --json`, which no rule fills before v0.3 (#556), so the check always passes; from PR #1543 `alerts` is `null` until read. `InsertRejected` is "any rejected insert" (`docs/spec/flow.md#alerts`): the `system.query_log` part of `lib.sh` `no_insert_rejected`. On staging, user `bigbrotr`: the flush exits 0; the query gives `0 7215` for one hour.

**Design.** Apply:

```diff
@@ -11 +11,2 @@
-#                                           and the open alerts to alerts.tsv
+#                                           and, at a sample with history credit 0, the `status --why credit` text to
+#                                           credit.txt
@@ -21 +22,4 @@
-# - no InsertRejected; each HistoryCreditZero is printed with the `status --why credit` text taken with it;
+# - no InsertRejected (any rejected insert, docs/spec/flow.md#alerts): no INSERT with an exception in system.query_log
+#   since RUN_START, the v0.2 part of lib.sh no_insert_rejected (no rule fills the alerts of status/1 before v0.3);
+#   each sample with history credit 0 (HistoryCreditZero: credit 0 for 30 min) is printed with the `status --why
+#   credit` text taken with it;
@@ -49,2 +53 @@
-    $BB status --json | jq -r --arg t "$t" '.alerts[]? | "\($t) \(.name)"' >> "$RUN_LOG/alerts.tsv" || true
-    if $BB status --json | jq -e '.alerts[]? | select(.name == "HistoryCreditZero")' > /dev/null 2>&1; then
+    if $BB status --json | jq -e '.roles.collect.governor.credit_ratio == 0' > /dev/null 2>&1; then
@@ -82 +85,9 @@
-! grep -q ' InsertRejected$' "$RUN_LOG/alerts.tsv" 2> /dev/null || fail "InsertRejected fired"
+$CH --query "SYSTEM FLUSH LOGS" < /dev/null > /dev/null || fail "SYSTEM FLUSH LOGS failed"
+ins=$($CH --query "SELECT countIf(type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing')), countIf(type = 'QueryFinish')
+  FROM system.query_log WHERE query_kind = 'Insert' AND event_time_microseconds >= fromUnixTimestamp64Milli(toInt64($start))" < /dev/null) \
+  || fail "system.query_log cannot be read"
+read -r rejected finished <<EOF
+$ins
+EOF
+[ "${finished:-0}" -gt 0 ] || fail "system.query_log holds no finished INSERT since RUN_START: query logging is off, so rejected inserts cannot be counted"
+[ "$rejected" = 0 ] || fail "InsertRejected: $rejected inserts were rejected since RUN_START (system.query_log)"
@@ -84 +95 @@
-  echo "HistoryCreditZero fired; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
+  echo "history credit 0 in a sample; name the cause of each in the Close comment:"; cat "$RUN_LOG/credit.txt"
```

**Acceptance**
- [ ] `tests/acceptance/v0.2-run.sh` on `dev` carries the change above, and `sh -n tests/acceptance/v0.2-run.sh` exits 0
