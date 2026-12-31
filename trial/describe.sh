#!/bin/bash
# describe.sh: on the small engine, that each select gives the names and types of its list, and each order is of its columns.
# It makes a database bb with the views of the two old tables, empty, and takes them away again.
S=/work/scratch/3102/s.sh; O=/work/scratch/3102/form2/out
$S "CREATE DATABASE IF NOT EXISTS bb"
$S "CREATE OR REPLACE VIEW bb.arrival_spread AS SELECT day, month, kind, relays_from, under_ms, events FROM bigbrotr.arrival_spread"
C="month Date, relay String, kind UInt16, expected UInt64, refused_or_never Nullable(UInt64), removed Nullable(UInt64), audited UInt64, missing_share Nullable(Float64)"
$S "CREATE TABLE IF NOT EXISTS bb.selective_absence ($C) ENGINE = Memory"
$S "CREATE TABLE IF NOT EXISTS bb.selective_absence_author ($C, author String, days UInt16) ENGINE = Memory"
P="param_to=2026-12-20&param_since=2026-01-01&param_until=2026-12-01&param_kinds=%5B%5D&param_relay=&param_author_share=0.9&param_relay_share=0.1&join_use_nulls=0"
for q in arrival-spread selective-absence selective-absence-authors; do
  $S "DESCRIBE TABLE ($(cat $O/$q.sql)) FORMAT TSV" "$P" | cut -f1,2 > $O/$q.given
  if diff $O/$q.promised $O/$q.given; then echo "$q: the select gives its list"; else echo "$q: NOT the list"; fi
  while read -r by; do $S "SELECT count() FROM (SELECT * FROM ($(cat $O/$q.sql)) ORDER BY $by LIMIT 5)" "$P" | sed "s/^/  order by $by: rows /"; done < $O/$q.by
done
$S "DROP DATABASE bb SYNC"
