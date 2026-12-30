#!/usr/bin/env python3
"""The fingerprint of a file of tables, by the rule of docs/spec/data.md#fingerprint alone.

No BigBrotr code: written from the table of the specification, one alternative for each of its rows, in their order.

  fingerprint.py < FILE     the fingerprint, lower-case hex
  fingerprint.py self-test  the example of the specification, read from docs/spec/data.md
"""
import hashlib, os, re, sys

QUOTED = rb"""'(?:\\.|''|[^'\\])*(?:'|\\?\Z)|"(?:\\.|""|[^"\\])*(?:"|\\?\Z)|`(?:\\.|``|[^`\\])*(?:`|\\?\Z)"""
ROW = re.compile(rb"[ \t\r\n\f]+"
                 rb"|--[^\n]*"
                 rb"|/\*.*?(?:\*/|\Z)"
                 rb"|COMMENT[ \t\r\n\f]+'(?:\\.|''|[^'\\])*(?:'|\\?\Z)"
                 rb"|(?P<token>" + QUOTED + rb"|[A-Za-z0-9_]+|.)", re.S)

def line(sql):
    return b" ".join(m["token"] for m in ROW.finditer(sql) if m["token"] is not None)

def of(sql):
    return hashlib.sha256(line(sql)).hexdigest()

def self_test():
    spec = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../docs/spec/data.md")
    with open(spec, "rb") as f:
        text = f.read().split(b'<a id="fingerprint"></a>', 1)[1]
    example, text = text.split(b"```sql\n", 1)[1].split(b"```\n", 1)
    tokens, text = text.split(b"Its tokens in one line are ``", 1)[1].split(b"``", 1)
    want = text.split(b"its fingerprint is `", 1)[1].split(b"`", 1)[0].decode()
    assert line(example) == tokens, line(example)
    assert of(example) == want, of(example)
    print("fingerprint self-test ok")

if __name__ == "__main__":
    if sys.argv[1:] == ["self-test"]:
        self_test()
    elif sys.argv[1:]:
        sys.exit(__doc__)
    else:
        print(of(sys.stdin.buffer.read()))
