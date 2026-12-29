#!/usr/bin/env python3
"""The main numbers of the post, from results.csv. usage: python3 count.py results.csv

One row for each relay, in no order. Empty: not said, or not asked.
  found             when it joined the list of our installation: in its `first hour`, or `later`, in the 15 hours after
  answer            to the note: taken, refused, no answer, no connection (after a login, the second answer)
  prefix            of a refusal; a prefix that fewer than five relays sent is `other prefix`
  reason            of a refusal, sorted by words in its text: a rough count
  duplicate         taken, but the relay had the note already: another relay had carried it there
  login_*           the relay asked for AUTH (NIP-42) before it took the note, and took the login of the new key
  restricted_writes, payment_required   from the information document (NIP-11)
  read_back         the relay served the note on a second connection with no login
  deletion_ok, after_deletion           its OK to the deletion request, and the note 2 seconds later"""
import collections, csv, math, sys

FOUND = {"first hour": 802, "later": 514}     # the hosts of each group that the 400 stand for
rows = list(csv.DictReader(open(sys.argv[1])))
count = lambda some, key: dict(collections.Counter(r[key] or "not said" for r in some).most_common())
taken = [r for r in rows if r["answer"] == "taken"]
print("answers", count(rows, "answer"))
share, var = 0, 0
for group, hosts in FOUND.items():
    g = [r for r in rows if r["found"] == group]
    p, weight = sum(r["answer"] == "taken" for r in g) / len(g), hosts / sum(FOUND.values())
    share, var = share + weight * p, var + weight ** 2 * p * (1 - p) / len(g)
    print(f"found in the {group}: {sum(r['answer'] == 'taken' for r in g)} of {len(g)} = {p:.1%}")
print(f"both by their weight: {share:.1%}, 95 % within {1.96 * math.sqrt(var):.1%}")
print("refusals", count([r for r in rows if r["answer"] == "refused"], "prefix"))
print("why", count([r for r in rows if r["answer"] == "refused"], "reason"))
for key in ("restricted_writes", "payment_required"):
    for value in ("true", "false", ""):
        g = [r for r in rows if r[key] == value and r["answer"] != "no connection"]
        print(f"{key} {value or 'not said'}: {sum(r['answer'] == 'taken' for r in g)} of {len(g)}")
asked = [r for r in rows if r["login_asked"]]
print("login asked", len(asked), "taken", sum(r["login_taken"] == "yes" for r in asked), "then the note", sum(r["answer"] == "taken" for r in asked))
print("read back", count(taken, "read_back"), "duplicate", sum(r["duplicate"] == "yes" for r in taken))
seen = [r for r in taken if r["read_back"] == "yes" and r["deletion_ok"] == "yes"]
print("deletion ok", count(taken, "deletion_ok"), "after it, where the note had been read", count(seen, "after_deletion"))
