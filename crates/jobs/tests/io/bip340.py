import hashlib, sys
p = 2**256 - 2**32 - 977
n = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
     0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)
def add(a, b):
    if a is None: return b
    if b is None: return a
    if a[0] == b[0] and a[1] != b[1]: return None
    if a == b: k = 3 * a[0] * a[0] * pow(2 * a[1], p - 2, p) % p
    else: k = (b[1] - a[1]) * pow(b[0] - a[0], p - 2, p) % p
    x = (k * k - a[0] - b[0]) % p
    return (x, (k * (a[0] - x) - a[1]) % p)
def mul(a, k):
    r = None
    while k:
        if k & 1: r = add(r, a)
        a, k = add(a, a), k >> 1
    return r
def tagged(tag, m):
    t = hashlib.sha256(tag).digest()
    return hashlib.sha256(t + t + m).digest()
pk, sig = (bytes.fromhex(x) for x in sys.argv[1:3])
m = hashlib.sha256(open(sys.argv[3], "rb").read()).digest()
x, r, s = (int.from_bytes(b, "big") for b in (pk, sig[:32], sig[32:]))
y = pow((pow(x, 3, p) + 7) % p, (p + 1) // 4, p)
assert len(sig) == 64 and x < p and r < p and s < n and y * y % p == (pow(x, 3, p) + 7) % p
P = (x, y if y % 2 == 0 else p - y)
e = int.from_bytes(tagged(b"BIP0340/challenge", sig[:32] + pk + m), "big") % n
R = add(mul(G, s), mul(P, n - e))
print("true" if R is not None and R[1] % 2 == 0 and R[0] == r else "false")
