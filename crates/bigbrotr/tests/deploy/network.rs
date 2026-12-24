//! The network of the release compose.yaml (docs/spec/deploy.md#network): IPv6 and the MTU, as the containers of a running
//! stack see them, and the two lines of `.env` that change them. No address of the internet is dialled.

use std::io::Write as _;
use std::net::{Ipv6Addr, TcpListener};

use serde_json::Value;

use super::stack::{Release, docker, text};

/// The two lines of `.env`.
const KEYS: [&str; 2] = ["BIGBROTR_IPV6", "BIGBROTR_MTU"];

fn stack() -> Release {
    Release::new(&["--relay", "wss://relay.example.com"], &[])
}

/// ClickHouse and collect run on the network of the `.env` of now. `migrate` comes first: it makes the users of the
/// engines, and collect ends when an engine refuses its login (docs/spec/cli.md#errors).
fn up(release: &Release) {
    text(&release.compose(&["up", "-d", "collect"]), "up");
}

/// The addresses of `collect` on its network, as `/proc/net/if_inet6` has them: 32 hex digits, the scope 00 for a
/// global address.
fn addresses(release: &Release) -> Vec<Ipv6Addr> {
    let lines = release.beside(
        "collect",
        "[ ! -e /proc/net/if_inet6 ] || cat /proc/net/if_inet6",
    );
    lines
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|l| l[5] == "eth0" && l[3] == "00")
        .map(|l| Ipv6Addr::from(u128::from_str_radix(l[0], 16).unwrap()))
        .collect()
}

/// Property: `collect` of a new installation has an address of the IPv6 subnet of its network and a default route
/// through the gateway, and a TCP connection to that gateway carries bytes from the host; for a host with no IPv6,
/// `BIGBROTR_IPV6=false` gives a network with no IPv6 address. Sources of truth: `docker network inspect`, the kernel
/// tables of the network namespace of `collect`, a listener of the test on the host.
#[test]
fn release_network_ipv6() {
    let release = stack();
    release.wait_for(&["collect"]);
    let network: Value = serde_json::from_str(&docker(&[
        "network",
        "inspect",
        &format!("{}_default", release.project),
    ]))
    .unwrap();
    let six = network[0]["IPAM"]["Config"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["Subnet"].as_str().unwrap().contains(':'))
        .expect("an IPv6 subnet");
    let (subnet, bits) = six["Subnet"].as_str().unwrap().split_once('/').unwrap();
    assert_eq!(bits, "64");
    let subnet: Ipv6Addr = subnet.parse().unwrap();
    let gateway: Ipv6Addr = six["Gateway"].as_str().unwrap().parse().unwrap();
    let [address] = addresses(&release)[..] else {
        panic!("{:?}", addresses(&release))
    };
    assert_eq!(address.segments()[..4], subnet.segments()[..4], "{address}");

    // `/proc/net/ipv6_route`: destination, its bits, source, its bits, next hop, …, interface.
    let routes = release.beside("collect", "cat /proc/net/ipv6_route");
    let via = format!("{:032x}", u128::from(gateway));
    let default = routes.lines().any(|l| {
        let of: Vec<&str> = l.split_whitespace().collect();
        of[0] == "0".repeat(32) && of[1] == "00" && of[4] == via && of[9] == "eth0"
    });
    assert!(default, "no default route through {gateway}: {routes}");

    let listener = TcpListener::bind((gateway, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = std::thread::spawn(move || {
        let (mut client, from) = listener.accept().unwrap();
        client.write_all(b"over IPv6").unwrap();
        from.ip()
    });
    let read = format!("timeout 20 cat < /dev/tcp/{gateway}/{port}");
    assert_eq!(release.beside("collect", &read), "over IPv6");
    assert_eq!(answer.join().unwrap(), address);

    // Ready again, so collect finds the engines by their names on the new network.
    release.write_env(&KEYS, "BIGBROTR_IPV6=false\n");
    release.wait_for(&["collect"]);
    assert_eq!(addresses(&release), Vec::<Ipv6Addr>::new());
}

/// Property: the interfaces of collect and of ClickHouse have the MTU 1280 with no line `BIGBROTR_MTU` and with an empty
/// one, and the MTU of the line when it has a value. Source of truth: the kernel, in the namespace of each container.
#[test]
fn release_network_mtu() {
    let release = stack();
    for (line, mtu) in [
        ("", "1280\n"),
        ("BIGBROTR_MTU=\n", "1280\n"),
        ("BIGBROTR_MTU=1500\n", "1500\n"),
    ] {
        release.write_env(&KEYS, line);
        up(&release);
        for service in ["collect", "clickhouse"] {
            let has = release.beside(service, "cat /sys/class/net/eth0/mtu");
            assert_eq!(has, mtu, "{service} with {line:?}");
        }
    }
}

/// Property: a value that is no answer is refused with the words that docs/spec/deploy.md#network gives, and starts
/// nothing; an MTU under 1280 starts once IPv6 is off. Source of truth: the exit code and the text of Docker.
#[test]
fn release_network_refusals() {
    let release = stack();
    for (lines, command, said) in [
        ("BIGBROTR_IPV6=0\n", &["config"][..], "enable_ipv6"),
        (
            "BIGBROTR_MTU=abc\n",
            &["up", "-d", "collect"],
            "failed to parse com.docker.network.driver.mtu",
        ),
        (
            "BIGBROTR_MTU=1200\n",
            &["up", "-d", "collect"],
            "Cannot read IPv6 setup",
        ),
    ] {
        release.write_env(&KEYS, lines);
        let out = release.compose(command);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{lines}");
        assert!(error.contains(said), "{lines}: {error}");
        let running = release.compose(&["ps", "--quiet"]);
        assert!(running.stdout.is_empty(), "{lines}: a container runs");
    }
    release.write_env(&KEYS, "BIGBROTR_MTU=1200\nBIGBROTR_IPV6=false\n");
    up(&release);
    let has = release.beside("collect", "cat /sys/class/net/eth0/mtu");
    assert_eq!(has, "1200\n");
}
