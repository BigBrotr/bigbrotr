#!/usr/bin/env python3
"""The fingerprint of a file of tables, with no BigBrotr code: the SHA-256 of its tokens with one blank between two of them.

A token is a word (A-Z, a-z, 0-9, _), a text in quotes of one of the three kinds with its quotes, or any other byte. No
token: white space, a comment in both forms, and the word COMMENT with the text in ' behind it. In a text a backslash takes the
next byte with it, and two quotes side by side do not end it. ROW has one alternative for each.

  fingerprint.py < FILE     the fingerprint, lower-case hex
  fingerprint.py self-test  an example with each form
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

EXAMPLE = rb"""-- online: it's a comment; no text begins here
CREATE TABLE a (          -- the first one
  b String DEFAULT '-- it''s \' kept',
  `c  d` UInt8 COMMENT 'This is not; ''neither'' this.',  /* nor
                                                             this */
  e UInt8
);
"""

def self_test():
    want = rb"CREATE TABLE a ( b String DEFAULT '-- it''s \' kept' , `c  d` UInt8 , e UInt8 ) ;"
    assert line(EXAMPLE) == want, line(EXAMPLE)
    assert of(EXAMPLE) == hashlib.sha256(want).hexdigest(), of(EXAMPLE)
    print("fingerprint self-test ok")

if __name__ == "__main__":
    if sys.argv[1:] == ["self-test"]:
        self_test()
    elif sys.argv[1:]:
        sys.exit(__doc__)
    else:
        print(of(sys.stdin.buffer.read()))
