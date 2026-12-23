//! A writer of small files in the MaxMind DB format 2.0 (<https://maxmind.github.io/MaxMind-DB/>), made from its text and
//! not from the reader under test: an IPv6 tree with the IPv4 addresses below `::/96`, records of 24 bits.

use std::net::Ipv4Addr;

/// A value of the data section.
#[derive(Clone)]
pub(crate) enum Value {
    Text(&'static str),
    Double(f64),
    U16(u16),
    U32(u32),
    U64(u64),
    Map(Vec<(&'static str, Value)>),
    List(Vec<Value>),
    /// Nothing: as the value of the last prefix, its record points past the end of the data section, a damage that the
    /// reader meets only when it looks the prefix up.
    Lost,
}

impl Value {
    fn write(&self, out: &mut Vec<u8>) {
        let small = |out: &mut Vec<u8>, kind: u8, bytes: &[u8]| {
            // A size from 29 to 284 takes one byte more.
            let len = bytes.len();
            if len < 29 {
                out.push(kind << 5 | u8::try_from(len).unwrap());
            } else {
                out.extend([kind << 5 | 29, u8::try_from(len - 29).unwrap()]);
            }
            out.extend(bytes);
        };
        match self {
            Value::Lost => {}
            Value::Text(text) => small(out, 2, text.as_bytes()),
            Value::Double(n) => small(out, 3, &n.to_be_bytes()),
            Value::U16(n) => small(out, 5, &n.to_be_bytes()),
            Value::U32(n) => small(out, 6, &n.to_be_bytes()),
            // The extended types: 0 in the control byte, the type less 7 in the next one.
            Value::U64(n) => {
                out.extend([8, 2]);
                out.extend(n.to_be_bytes());
            }
            Value::List(items) => {
                out.extend([u8::try_from(items.len()).unwrap(), 4]);
                items.iter().for_each(|i| i.write(out));
            }
            Value::Map(pairs) => {
                out.push(7 << 5 | u8::try_from(pairs.len()).unwrap());
                for (key, value) in pairs {
                    Value::Text(key).write(out);
                    value.write(out);
                }
            }
        }
    }
}

/// A database file of the type `kind`, built at `build_epoch`, that says `value` of each IPv4 prefix.
pub(crate) fn file(
    kind: &'static str,
    build_epoch: u64,
    prefixes: &[(Ipv4Addr, u8, Value)],
) -> Vec<u8> {
    /// A side of a node: another node, an offset in the data section, or nothing.
    #[derive(Clone, Copy)]
    enum To {
        Node(usize),
        Data(usize),
        Nothing,
    }
    let mut data = Vec::new();
    let mut nodes = vec![[To::Nothing; 2]];
    for (ip, len, value) in prefixes {
        let at = data.len();
        value.write(&mut data);
        let bits = u128::from(u32::from(*ip));
        let depth = 96 + usize::from(*len);
        let mut node = 0;
        for level in 0..depth {
            let side = usize::from(bits >> (127 - level) & 1 == 1);
            if level + 1 == depth {
                nodes[node][side] = To::Data(at);
            } else if let To::Node(next) = nodes[node][side] {
                node = next;
            } else {
                nodes.push([To::Nothing; 2]);
                nodes[node][side] = To::Node(nodes.len() - 1);
                node = nodes.len() - 1;
            }
        }
    }
    let count = nodes.len();
    let mut out = Vec::new();
    for side in nodes.iter().flatten() {
        let record = match side {
            To::Node(node) => *node,
            To::Nothing => count,
            To::Data(at) => count + 16 + at,
        };
        out.extend(&u32::try_from(record).unwrap().to_be_bytes()[1..]);
    }
    out.extend([0; 16]);
    out.extend(data);
    out.extend(b"\xab\xcd\xefMaxMind.com");
    Value::Map(vec![
        ("binary_format_major_version", Value::U16(2)),
        ("binary_format_minor_version", Value::U16(0)),
        ("build_epoch", Value::U64(build_epoch)),
        ("database_type", Value::Text(kind)),
        ("description", Value::Map(Vec::new())),
        ("ip_version", Value::U16(6)),
        ("languages", Value::List(vec![Value::Text("en")])),
        ("node_count", Value::U32(u32::try_from(count).unwrap())),
        ("record_size", Value::U16(24)),
    ])
    .write(&mut out);
    out
}
