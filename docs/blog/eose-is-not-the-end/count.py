#!/usr/bin/env python3
"""The main numbers of the post, from results.csv. usage: python3 count.py results.csv

One row for each relay, in no order. Empty: not asked, or no answer. A software, a `max_limit` or a `default_limit` that
fewer than five relays have is `other`, so that no row names a relay.
  first_*           the question with no `limit`: how it ended, the events, how many minutes it went back
  older_new         ids that only the question for older events gave
  limit5000_*       the question with "limit": 5000: its events, and the ids that the first answer did not have
  notes_events      notes (kind 1, at most 20), asked when the first question gave nothing
  hint              the third element of EOSE (NIP-67), from a question of its own: kind 1, "limit": 5
  walk_*            the day read page by page, at most 30 pages, for the relays with older_new above 0"""
import csv, statistics, sys

rows = list(csv.DictReader(open(sys.argv[1])))
n = lambda r, k: int(r[k] or 0) if (r[k] or "0").isdigit() else 0
ended = [r for r in rows if r["first_end"] == "EOSE"]
sent = [r for r in ended if n(r, "first_events")]
judged = [r for r in sent if r["older_new"] not in ("", "refused")]
older = [r for r in judged if n(r, "older_new") > 0]
# One or two new ids are old events that came during the test, not a cut.
cut = [r for r in judged if n(r, "older_new") > 2 or n(r, "limit5000_new") > 2]
whole = [r for r in older if r["walk_end"] == "whole" and n(r, "walk_events") > n(r, "first_events")]
longer = [r for r in older if r["walk_end"] != "whole"]
total = lambda some, k: sum(n(r, k) for r in some)
print("relays", len(rows), "· refused", sum(r["first_end"].startswith("CLOSED") for r in rows), "· no event", len(ended) - len(sent),
      "· second question refused", len(sent) - len(judged), "· no usable answer", sum(not r["first_end"].startswith(("EOSE", "CLOSED")) for r in rows))
print("checked", len(judged), "· cut", len(cut), "· found by the second question", len(older), "· cut with the hint `more`", sum(r["hint"] == "more" for r in cut))
print("100 events or more", sum(n(r, "first_events") >= 100 for r in judged), "· of them cut", sum(n(r, "first_events") >= 100 for r in cut))
print("read whole", len(whole), "· first answers", total(whole, "first_events"), "of", total(whole, "walk_events"),
      "· median share %.2f" % statistics.median(n(r, "first_events") / n(r, "walk_events") for r in whole))
print("longer than 30 pages", len(longer), "· first answers", total(longer, "first_events"), "of more than", total(longer, "walk_events"))
print("the same number with limit 5000", sum(abs(n(r, "limit5000_events") - n(r, "first_events")) <= 2 for r in older), "of", len(older))
print("refused, but sent notes", sum(n(r, "notes_events") > 0 for r in rows if r["first_end"].startswith("CLOSED")))
print("hint sent by", sum(r["hint"] != "" for r in rows))
