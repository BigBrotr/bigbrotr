#!/usr/bin/env python3
"""Events made and signed for one acceptance run, with keys made for it (tests/acceptance/import.sh).

No BigBrotr code: Python standard library only, with the NIP-01 serialization and the BIP-340 curve of oracle.py.

  events.py make --out DIR [--leakers 4] [--followers 3]
      writes DIR/events.jsonl (one signed NIP-01 event per line) and DIR/keys.tsv (one line "<role> <pubkey hex>").
      Each leaker key signs a kind 1 note; half of them hold the string nsec1 in the content, the other half in a
      tag; each leaker key also signs its kind 0 profile. Each follower key signs a kind 3 list that tags every
      leaker key with `p`. So the set S of the reference analyses (docs/spec/api.md#reference-analyses) holds every
      leaker key and is never empty. The nsec1 strings are markers, not keys: no secret key leaves this script.
      All created_at values are within the last 10 minutes.
  events.py self-test
"""
import argparse, hashlib, json, os, secrets, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from oracle import G, N, mul, serial, tagged, valid  # noqa: E402

def pubkey(sk):
    return mul(G, sk)[0].to_bytes(32, "big")

def sign(msg, sk, aux):
    """BIP-340 signature of a 32-byte message with secret key sk (an int) and 32 bytes of aux randomness."""
    pt = mul(G, sk)
    d = sk if pt[1] % 2 == 0 else N - sk
    t = (d ^ int.from_bytes(tagged("BIP0340/aux", aux), "big")).to_bytes(32, "big")
    k0 = int.from_bytes(tagged("BIP0340/nonce", t + pt[0].to_bytes(32, "big") + msg), "big") % N
    r = mul(G, k0)
    k = k0 if r[1] % 2 == 0 else N - k0
    rx = r[0].to_bytes(32, "big")
    e = int.from_bytes(tagged("BIP0340/challenge", rx + pt[0].to_bytes(32, "big") + msg), "big") % N
    return rx + ((k + e * d) % N).to_bytes(32, "big")

def event(sk, kind, content, tags, created_at):
    e = {"pubkey": pubkey(sk).hex(), "created_at": created_at, "kind": kind, "tags": tags, "content": content}
    e["id"] = hashlib.sha256(serial(e).encode()).hexdigest()
    e["sig"] = sign(bytes.fromhex(e["id"]), sk, secrets.token_bytes(32)).hex()
    return e

def newkey():
    while True:
        sk = int.from_bytes(secrets.token_bytes(32), "big")
        if 0 < sk < N:
            return sk

def make(leakers, followers, now):
    """The events and the (role, pubkey) lines of one run."""
    out, keys = [], []
    lk = [newkey() for _ in range(leakers)]
    for i, sk in enumerate(lk):
        pk = pubkey(sk).hex()
        marker = "nsec1" + secrets.token_hex(8) + "acceptance"
        t = now - 60 * (i + 1)
        if i % 2 == 0:
            out.append(event(sk, 1, "acceptance run: a marker %s in the content" % marker, [], t))
            keys.append(("content", pk))
        else:
            out.append(event(sk, 1, "acceptance run: a marker in a tag", [["t", marker]], t))
            keys.append(("tag", pk))
        out.append(event(sk, 0, json.dumps({"name": "acceptance-%d" % i, "about": "a key made for one acceptance run"}), [], t - 1))
    for j in range(followers):
        sk = newkey()
        out.append(event(sk, 3, "", [["p", pubkey(k).hex()] for k in lk], now - 30 - j))
        keys.append(("follower", pubkey(sk).hex()))
    return out, keys

def self_test():
    # BIP-340 test vector 0 (secret key 3, aux and message zero).
    sig = sign(bytes(32), 3, bytes(32)).hex().upper()
    assert sig == ("E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA8215"
                   "25F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0"), sig
    evs, keys = make(4, 3, int(time.time()))
    assert len(evs) == 4 * 2 + 3 and all(valid(e) for e in evs)
    assert sum(r != "follower" for r, _ in keys) == 4
    assert all(any("nsec1" in json.dumps([e["content"], e["tags"]]) for e in evs if e["pubkey"] == pk and e["kind"] == 1)
               for r, pk in keys if r != "follower")
    print("events self-test ok")

def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    m = sub.add_parser("make")
    m.add_argument("--out", required=True)
    m.add_argument("--leakers", type=int, default=4)
    m.add_argument("--followers", type=int, default=3)
    sub.add_parser("self-test")
    opt = ap.parse_args()
    if opt.cmd == "self-test":
        return self_test()
    os.makedirs(opt.out, exist_ok=True)
    evs, keys = make(opt.leakers, opt.followers, int(time.time()))
    with open(os.path.join(opt.out, "events.jsonl"), "w") as f:
        f.writelines(json.dumps(e, separators=(",", ":")) + "\n" for e in evs)
    with open(os.path.join(opt.out, "keys.tsv"), "w") as f:
        f.writelines("%s %s\n" % k for k in keys)
    print("events: %d made and signed, %d keys with nsec1" % (len(evs), sum(r != "follower" for r, _ in keys)))

if __name__ == "__main__":
    main()
