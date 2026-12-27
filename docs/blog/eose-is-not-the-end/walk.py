#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=13", "httpx"]
# ///
"""Reads the whole day of each relay whose answer eose.py found cut: page by page, the next `until` being the oldest second
of the page, included. usage: uv run walk.py out.jsonl walk.jsonl     At most PAGES pages a relay."""
import asyncio, json, sys
import websockets
from eose import req, AGENT
PAGES = 30

async def one(r, gate):
    row = {"relay": r["relay"], "first": r["all"]["n"], "pages": 0, "full_second": 0, "end": "page limit"}
    seen, until = set(), r["until"]
    async with gate:
        try:
            async with websockets.connect(r["relay"], open_timeout=15, close_timeout=3, max_size=8 << 20, user_agent_header=AGENT) as ws:
                while row["pages"] < PAGES:
                    ids, a = await req(ws, "p%d" % row["pages"], {"since": r["since"], "until": until, "limit": 500})
                    row["pages"] += 1
                    if a["end"] != "EOSE": row["end"] = a["end"]; break
                    new = ids - seen; seen |= ids
                    if not ids: row["end"] = "whole"; break
                    if not new:
                        if a["oldest"] < until: row["end"] = "whole"; break
                        # Nothing new, and all of it in one second: a page can be full of that second.
                        row["full_second"] += len(ids) >= 100; until -= 1
                        if until < r["since"]: row["end"] = "whole"; break
                    else: until = a["oldest"]
                    await asyncio.sleep(0.3)
        except Exception as e: row["end"] = type(e).__name__
    row["n"] = len(seen); row["reached"] = r["until"] - until
    return row

async def main():
    R = [json.loads(l) for l in open(sys.argv[1])]
    cut = [r for r in R if r.get("older", {}).get("new", 0) > 0 and r["all"]["end"] == "EOSE"]
    gate = asyncio.Semaphore(60)
    with open(sys.argv[2], "w") as out:
        for f in asyncio.as_completed([one(r, gate) for r in cut]):
            out.write(json.dumps(await f) + "\n"); out.flush()
asyncio.run(main())
