//! Which addresses are found in a text, whatever is joined to them: a table worked by hand.

#![allow(clippy::unwrap_used)]

use std::net::IpAddr;

use bigbrotr_core::said::{addresses, without_addresses};

#[test]
fn an_address_is_found_wherever_it_stands() {
    for (text, without, found) in [
        ("x(1.2.3.4", "x(<address>", vec!["1.2.3.4"]),
        ("node1.2.3.4:443/a", "node<address>/a", vec!["1.2.3.4"]),
        ("1.2.3.4.5", "<address>.5", vec!["1.2.3.4"]),
        (
            "01.2.3.4,5.6.7.8",
            "0<address>,<address>",
            vec!["1.2.3.4", "5.6.7.8"],
        ),
        ("node2001:db8::7.", "node<address>.", vec!["2001:db8::7"]),
        ("[2001:DB8::7]:443", "[<address>]:443", vec!["2001:db8::7"]),
        (
            "2001:db8:1:2:3:4:5:6:443",
            "<address>:443",
            vec!["2001:db8:1:2:3:4:5:6"],
        ),
        // What is joined can be read as its beginning: then its end is left, and no address.
        (
            "face:2001:db8:1:2:3:4:5:6",
            "<address>:6",
            vec!["face:2001:db8:1:2:3:4:5"],
        ),
        (
            "::ffff:1.2.3.4 ::ffff:102:304",
            "<address> <address>",
            vec!["1.2.3.4", "1.2.3.4"],
        ),
        (
            "node1.2.3.4567 2001:db8::1face 2001:db8::1node",
            "node<address>67 <address>e <address>node",
            vec!["1.2.3.45", "2001:db8::1fac", "2001:db8::1"],
        ),
        ("fe80::1%eth0", "<address>%eth0", vec!["fe80::1"]),
        (
            "std::net 1.2.3 12:30:45 256.1.2 a.b.c.d é::",
            "std::net 1.2.3 12:30:45 256.1.2 a.b.c.d é::",
            vec![],
        ),
        // No rule finds each form that an address can be written in.
        ("1-2-3-4", "1-2-3-4", vec![]),
        ("", "", vec![]),
    ] {
        assert_eq!(without_addresses(text), without, "{text}");
        let found: Vec<IpAddr> = found.iter().map(|ip| ip.parse().unwrap()).collect();
        assert_eq!(addresses(text), found, "{text}");
        assert!(addresses(without).is_empty(), "{without}");
    }
}
