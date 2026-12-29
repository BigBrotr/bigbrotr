#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=13", "httpx", "coincurve>=20"]
# ///
"""Who takes a note from a key that nobody has seen before?

usage: uv run write.py relays.txt out.jsonl     (relays.txt: one wss:// address a line)

One key, made now and never written down. One note (kind 1), the same for every relay. For each relay:
  write    EVENT, wait for OK. If the relay asks for AUTH (NIP-42), log in with the new key and send once more
  read     on a second connection, with no login, ask for the note by its id: 2 s after the OK, and again 10 s later
At the end, one deletion request (kind 5) goes to each relay that did not clearly refuse the note."""
import asyncio, hashlib, json, sys, time
import httpx, websockets
from coincurve import PrivateKey

AT_ONCE, WAIT, AGENT = 60, 15, "write-test/1"
KEY = PrivateKey()
PUB = KEY.public_key_xonly.format().hex()

def sign(kind, tags, content):
    at = int(time.time())
    raw = json.dumps([0, PUB, at, kind, tags, content], separators=(",", ":"), ensure_ascii=False).encode()
    i = hashlib.sha256(raw).digest()
    return {"id": i.hex(), "pubkey": PUB, "created_at": at, "kind": kind, "tags": tags, "content": content,
            "sig": KEY.sign_schnorr(i).hex()}

def connect(url):
    return websockets.connect(url, open_timeout=15, close_timeout=3, max_size=4 << 20, user_agent_header=AGENT)

class Talk:
    """One connection. Keeps the last AUTH challenge, which a relay may send at any time."""
    def __init__(self, ws): self.ws, self.challenge = ws, None
    async def until(self, want):
        end = time.time() + WAIT
        while (left := end - time.time()) > 0:
            try: m = json.loads(await asyncio.wait_for(self.ws.recv(), left))
            except asyncio.TimeoutError: return None
            except ValueError: continue
            if not isinstance(m, list) or len(m) < 2: continue
            if m[0] == "AUTH": self.challenge = m[1]
            if want(m): return m
        return None
    async def send(self, ev, verb="EVENT"):
        t = time.time(); await self.ws.send(json.dumps([verb, ev]))
        m = await self.until(lambda m: m[0] == "OK" and m[1] == ev["id"])
        if m is None: return {"ok": None, "text": "no answer"}
        return {"ok": len(m) > 2 and m[2] is True, "text": str(m[3] if len(m) > 3 else "")[:200], "ms": round((time.time() - t) * 1000)}
    async def login(self, url):
        if self.challenge is None: await self.until(lambda m: m[0] == "AUTH")
        if self.challenge is None: return {"ok": None, "text": "no challenge"}
        return await self.send(sign(22242, [["relay", url], ["challenge", str(self.challenge)]], ""), "AUTH")

def why(e):
    code = getattr(getattr(e, "response", None), "status_code", None)
    return type(e).__name__ + (f" {code}" if code else "")

async def write(url, ev, row, name="write"):
    async with connect(url) as ws:
        t = Talk(ws); row[name] = await t.send(ev)
        if row[name]["ok"] is False and row[name]["text"].startswith("auth-required"):
            row["auth"] = await t.login(url)
            if row["auth"]["ok"]: row[name + "_after_auth"] = await t.send(ev)

async def read(url, ev):
    async with connect(url) as ws:
        await ws.send(json.dumps(["REQ", "r", {"ids": [ev["id"]]}]))
        m = await Talk(ws).until(lambda m: m[0] in ("EVENT", "EOSE", "CLOSED") and m[1] == "r")
        if m is None: return "no answer"
        if m[0] == "EVENT": return "served" if len(m) > 2 and isinstance(m[2], dict) and m[2].get("id") == ev["id"] else "another event"
        return m[0] + (" " + str(m[2])[:120] if m[0] == "CLOSED" and len(m) > 2 else "")

async def one(url, ev, gate, http):
    row = {"relay": url}
    async with gate:
        try:
            d = (await http.get(url.replace("wss://", "https://").replace("ws://", "http://"), headers={"Accept": "application/nostr+json"})).json()
            lim = d.get("limitation") or {}
            row["nip11"] = {"software": str(d.get("software"))[:90], **{k: lim.get(k) for k in ("auth_required", "payment_required", "restricted_writes", "min_pow_difficulty")}}
        except Exception: row["nip11"] = None
        try: await write(url, ev, row)
        except Exception as e: row["error"] = why(e)
        if (row.get("write_after_auth") or row.get("write") or {}).get("ok"):
            for wait in (2, 10):
                await asyncio.sleep(wait)
                try: row["read"] = await read(url, ev)
                except Exception as e: row["read"] = "error " + why(e)
                if row["read"] == "served": break
    return row

async def undo(url, gone, ev, gate):
    row = {}
    async with gate:
        try: await write(url, gone, row, "delete")
        except Exception as e: return {"error": why(e)}
        if (row.get("delete_after_auth") or row["delete"])["ok"]:
            await asyncio.sleep(2)
            try: row["read"] = await read(url, ev)
            except Exception as e: row["read"] = "error " + why(e)
    return row

async def main():
    urls = [l.strip() for l in open(sys.argv[1]) if l.strip()]
    ev = sign(1, [], "A test: which relays take a note from a new key? This note says nothing else. Its author asks for its deletion in a few minutes.")
    gate, rows = asyncio.Semaphore(AT_ONCE), []
    async with httpx.AsyncClient(timeout=10, follow_redirects=True, headers={"User-Agent": AGENT}) as http:
        try:
            for f in asyncio.as_completed([one(u, ev, gate, http) for u in urls]): rows.append(await f)
        finally:   # whatever happened, ask for the deletion where the note may be
            gone = sign(5, [["e", ev["id"]], ["k", "1"]], "end of the test")
            sent = [r["relay"] for r in rows if (r.get("write_after_auth") or r.get("write") or {}).get("ok") is not False] if len(rows) == len(urls) else urls
            back = dict(zip(sent, await asyncio.gather(*(undo(u, gone, ev, gate) for u in sent))))
            with open(sys.argv[2], "w") as out:
                for r in rows: out.write(json.dumps(r | {"undo": back.get(r["relay"])}) + "\n")
    print(f"note {ev['id']}: asked {len(urls)}, taken by {sum(bool((r.get('write_after_auth') or r.get('write') or {}).get('ok')) for r in rows)}")

if __name__ == "__main__":
    asyncio.run(main())
