use super::*;

/// Property: an IP literal is checked as its address, a host name as itself. Source of truth: the address
/// written in the URL; the host of an IPv6 literal keeps its brackets, which no DNS name has.
#[test]
fn tls_name_of_an_ip_literal() {
    let name = |s: &str| server_name(&url::canonical(s).unwrap());
    for (relay, ip) in [
        ("wss://[2a01:4f8::1]", "2a01:4f8::1"),
        ("wss://93.184.215.14:7777", "93.184.215.14"),
    ] {
        let ip: IpAddr = ip.parse().unwrap();
        assert_eq!(name(relay), Ok(ServerName::from(ip)), "{relay}");
    }
    assert_eq!(
        name("wss://relay.example.com"),
        Ok(ServerName::try_from("relay.example.com").unwrap())
    );
}
