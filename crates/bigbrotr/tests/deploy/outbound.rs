//! What the roles send off their containers and write into their logs. The relays are replay relays with markers in every
//! text that a relay sends; a capture beside each role, in its network, records each TCP connection that it opens, each DNS
//! question and each other UDP packet that leaves it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};
use bigbrotr_replay::{At, Config, Handle, Paths, Rate, Server};
use bigbrotr_store::testkit::fresh_name;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{BASE, BIN, EXEC, Stack, host_gateway, text, until};

/// The capture: a packet socket for every protocol. It says that it listens in a file, on which the entry point of the
/// role waits, so the first packet of the role is recorded; then one line per TCP SYN and UDP packet that leaves
/// through an interface other than the loopback one: `tcp 172.17.0.1 8123`, and a packet to port 53 with its question:
/// `dns 172.17.0.1 AAAA relay.example.com`. In Perl, which the PostgreSQL image has.
const CAPTURE: &str = r#"use strict; use Socket qw(:DEFAULT inet_ntop);
$| = 1;
socket(my $s, 17, 2, 0x0300) or die "socket: $!";            # AF_PACKET, no link header, ETH_P_ALL
open(my $ready, '>', "/capture/$ARGV[0]") or die "ready: $!"; close $ready;
while (defined(my $from = recv($s, my $p, 65535, 0))) {
  my (undef, undef, undef, $link, $type) = unpack('S n i S C', $from);
  next if $type != 4 || $link == 772 || length($p) < 20;     # PACKET_OUTGOING; ARPHRD_LOOPBACK
  my $version = ord($p) >> 4;
  my ($proto, $to, $rest) = $version == 4
    ? (ord(substr($p, 9, 1)), inet_ntoa(substr($p, 16, 4)), substr($p, 4 * (ord($p) & 15)))
    : $version == 6 ? (ord(substr($p, 6, 1)), inet_ntop(AF_INET6, substr($p, 24, 16)), substr($p, 40)) : next;
  my $port = length($rest) >= 4 ? unpack('n', substr($rest, 2, 2)) : 0;
  print "tcp $to $port\n" if $proto == 6 && length($rest) >= 14 && (ord(substr($rest, 13, 1)) & 0x12) == 2;
  next if $proto != 17;
  if ($port != 53) { print "udp $to $port\n"; next }
  my $count = unpack('x12n', $rest . "\0" x 300);            # QDCOUNT: a line that no place allows but for one question
  if ($count != 1) { print "dns $to $count questions\n"; next }
  my ($at, @name) = 20;                                      # after the UDP header and the DNS header
  while ($at < length($rest) and my $n = ord(substr($rest, $at, 1))) { push @name, substr($rest, $at + 1, $n); $at += 1 + $n }
  my ($name, $kind) = (join('.', @name), unpack('x' . ($at + 1) . 'n', $rest . "\0" x 300));
  $name =~ s/[^!-~]/?/g;
  print "dns $to ", {1 => 'A', 2 => 'NS', 5 => 'CNAME', 12 => 'PTR', 28 => 'AAAA'}->{$kind} // $kind, " $name\n";
}
"#;

const ROLES: [&str; 4] = ["collect", "census", "maintain", "serve"];

/// A folder that goes with the test.
struct Removed(std::path::PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A line of a capture that is allowed, with its class.
#[derive(Clone, Debug)]
struct Place {
    class: &'static str,
    line: String,
}

/// The classes that the lines of a capture reached, or each line that no place of `allowed` explains.
fn reached(capture: &str, allowed: &[Place]) -> Result<BTreeSet<&'static str>, Vec<String>> {
    let (mut classes, mut strangers) = (BTreeSet::new(), Vec::new());
    for line in capture.lines() {
        match allowed.iter().find(|p| p.line == line) {
            Some(place) => drop(classes.insert(place.class)),
            None => strangers.push(line.to_owned()),
        }
    }
    if strangers.is_empty() {
        Ok(classes)
    } else {
        Err(strangers)
    }
}

/// The lines of `log`, by number, that hold a marker: as it is, JSON-escaped, or hex-encoded in either case.
fn marked(log: &str, markers: &[String]) -> Vec<usize> {
    let forms: Vec<String> = markers
        .iter()
        .flat_map(|m| {
            let json = serde_json::to_string(m).unwrap();
            let hex: String = m.bytes().map(|b| format!("{b:02x}")).collect();
            let upper = hex.to_uppercase();
            [m.clone(), json[1..json.len() - 1].to_owned(), hex, upper]
        })
        .collect();
    let lines = (1..).zip(log.lines());
    lines
        .filter(|(_, line)| forms.iter().any(|form| line.contains(form)))
        .map(|(n, _)| n)
        .collect()
}

/// An HTTP server on `ip` that answers 200 to each request; its port, and the requests, each as it came.
async fn receiver(ip: IpAddr) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&got);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let sink = Arc::clone(&sink);
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !whole(&request) {
                    let mut part = [0; 4096];
                    match socket.read(&mut part).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                        _ => return,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                sink.lock().unwrap().push(request);
                let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = socket.write_all(answer).await;
            });
        }
    });
    (port, got)
}

/// The request has its head and the body of its `content-length`.
fn whole(request: &[u8]) -> bool {
    let request = String::from_utf8_lossy(request);
    let Some((head, body)) = request.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head.lines().find_map(|l| {
        let l = l.to_ascii_lowercase();
        l.strip_prefix("content-length:")?.trim().parse().ok()
    });
    body.len() >= length.unwrap_or(0)
}

fn port_of(url: &str) -> u16 {
    url.split([':', '/']).nth(4).unwrap().parse().unwrap()
}

/// `n` events of the `n` seconds before the last hour. Not newer: history asks a relay for its list only up to 10 minutes
/// before the clock, and its next visit is an hour later.
fn recent(n: usize) -> Vec<Event> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let hour_ago = now.unwrap().as_secs() - 3_600;
    synthetic_at(n, hour_ago - u64::try_from(n).unwrap())
}

/// Replay relays, each with a listener on `gateway` that the containers reach, and their URLs.
async fn relays(
    gateway: IpAddr,
    relays: usize,
    corpus: Vec<Event>,
    paths: Vec<Paths>,
) -> (Handle, Vec<String>) {
    let config = Config {
        corpus,
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_with_paths(config, paths).await.unwrap();
    let mut urls = Vec::new();
    for relay in 0..relays {
        let listener = tokio::net::TcpListener::bind((gateway, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = net.addr(relay);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    if let Ok(mut relay) = tokio::net::TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut relay).await;
                    }
                });
            }
        });
        let url = net.url(relay);
        let path = url.splitn(4, '/').nth(3).unwrap_or_default();
        urls.push(format!("ws://r{relay}.replay.test:{port}/{path}"));
    }
    (net, urls)
}

/// Properties: `no_other_outbound`: in a run where census validates relays, collect collects them, maintain makes a
/// backup and sends an alert and a heartbeat, each destination of a role is an engine, a relay, the backup
/// target or an alert URL, each DNS question is the one of a dial for the host of a relay, or in collect one
/// of its `dns` check, and each role reached each class that it has. `logs_hold_no_relay_bytes`: no line of the logs
/// of that run holds a marker of the relays, which are in event content and tags, URL paths, `NOTICE` and `CLOSED`.
/// Each check finds what is added to the output of this run: one more destination, one line with a marker. Sources of
/// truth: the packets that leave the network of each role, the list of places below, and the markers made here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_other_outbound() {
    const EVENTS: usize = 50;
    let marker = |what: &str| format!("{what}{}", &fresh_name()[13..]);
    let [path, content, tag, notice, closed] =
        ["path", "content", "tag", "notice", "closed"].map(marker);
    let corpus: Vec<Event> = recent(EVENTS)
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let tags = vec![vec!["t".to_owned(), tag.clone()]];
            let said = format!("{content}\"\u{1b}[31m{i}");
            signed(&keys()[0], e.created_at, Kind(1), tags, said)
        })
        .collect();
    let paths = (0..2)
        .map(|i| vec![(At::Exact(format!("/{path}{i}")), i)])
        .collect();
    let gateway = host_gateway();
    let (net, urls) = relays(gateway, 2, corpus, paths).await;
    assert!(urls.iter().all(|u| u.contains(&path)), "{urls:?}");
    let (notify, posts) = receiver(gateway).await;
    let (heartbeat, beats) = receiver(gateway).await;

    // The roles wait for the capture beside them, and the census finds the relays in the seed list. A question that the
    // DNS server of Docker does not answer itself goes on to the DNS server of the host: from the network of the role,
    // or from the host when that server is on its loopback interface (systemd-resolved), where no capture sees it. So
    // the roles have a DNS server here that is the same on every host, and nothing answers there.
    let at = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let _removed = Removed(at.clone());
    fs::create_dir_all(at.join("capture")).unwrap();
    fs::write(at.join("capture.pl"), CAPTURE).unwrap();
    let folder = format!("{}:/capture", at.join("capture").display());
    let mut services = json!({});
    for role in ROLES {
        let wait = format!("until [ -e /capture/{role} ]; do sleep 0.1; done; exec {BIN} \"$$@\"");
        services[role] = json!({
            "entrypoint": ["sh", "-c", wait, "sh"], "volumes": [format!("{folder}:ro")],
            "dns": [gateway],
        });
        services[format!("capture-{role}")] = json!({
            "image": BASE, "init": true, "network_mode": format!("service:{role}"), "cap_add": ["NET_RAW"],
            "entrypoint": ["perl", "/capture.pl", role],
            "volumes": [folder, format!("{}:/capture.pl:ro", at.join("capture.pl").display())],
        });
    }
    let hosts: Vec<String> = (0..2)
        .map(|i| format!("r{i}.replay.test:host-gateway"))
        .collect();
    // A role that is late is a message with "all" alone.
    let flags = [
        "--relays",
        "discovered",
        "--keep",
        "3mo",
        "--set",
        "alerts.notify=all",
    ];
    let stack = Stack::new(&flags, &urls, &hosts, &json!({ "services": services }));
    stack.secret("notify_url", &format!("http://{gateway}:{notify}/notify"));
    stack.secret(
        "heartbeat_url",
        &format!("http://{gateway}:{heartbeat}/beat"),
    );
    stack.up();

    let log = |service: &str| stack.log(service);
    // The census has asked each relay once: then its status row gets old while its process
    // lives, which is the alert RoleLate.
    until("the census asked each relay", || {
        let capture = log("capture-census");
        urls.iter()
            .all(|u| capture.contains(&format!(" {}\n", port_of(u))))
    });
    let ended = "a validation pass ended";
    until("the census read the answers", || {
        log("census").contains(ended)
    });
    text(&stack.compose(&["pause", "census"]), "pause");
    let count = |sql: &str| stack.admin(sql).trim().parse::<usize>().unwrap();
    until("collect has the events of the relays", || {
        for relay in 0..2 {
            net.notice(relay, &notice);
        }
        count("SELECT uniqExact(id) FROM bigbrotr.events") == EVENTS
    });
    // Again and again: the one that comes before the relay has a subscription ends none.
    until("a reading of each relay ended by CLOSED", || {
        for relay in 0..2 {
            net.closed(relay, &format!("error: {closed}"));
        }
        count("SELECT uniqExact(relay_url_id) FROM bigbrotr.readings FINAL WHERE reason = 'error'")
            == 2
    });
    until("an alert and a heartbeat left", || {
        let alert = posts.lock().unwrap().iter().any(|p| p.contains("RoleLate"));
        alert && !beats.lock().unwrap().is_empty()
    });
    // The same that maintain does at night, from its network.
    let now = [&EXEC[..], &["maintain", BIN, "backup", "now"]].concat();
    text(&stack.compose(&now), "backup now");

    let place = |class: &'static str, ip: IpAddr, port: u16| {
        let line = format!("tcp {ip} {port}");
        Place { class, line }
    };
    let mut allowed = vec![
        place("notify", gateway, notify),
        place("heartbeat", gateway, heartbeat),
    ];
    for (class, service, port) in [
        ("clickhouse", "clickhouse", 8123),
        ("postgres", "postgres", 5432),
        ("backup", "s3", 18333),
    ] {
        allowed.extend(
            stack
                .addresses(service)
                .iter()
                .map(|ip| place(class, *ip, port)),
        );
    }
    // `/etc/hosts` of the containers has the A record of each relay, so the lookup of a dial asks for the other one.
    for url in &urls {
        allowed.push(place("relay", gateway, port_of(url)));
        let host = url.split([':', '/']).nth(3).unwrap();
        let line = format!("dns {gateway} AAAA {host}");
        allowed.push(Place { class: "dns", line });
    }
    // The `dns` check of collect for the names and the address of the relays.
    let IpAddr::V4(v4) = gateway else {
        panic!("{gateway} is no IPv4 address")
    };
    let [a, b, c, d] = v4.octets();
    let mut check = vec![format!("PTR {d}.{c}.{b}.{a}.in-addr.arpa")];
    for host in ["r0.replay.test", "r1.replay.test"] {
        check.extend(["CNAME", "NS"].map(|kind| format!("{kind} {host}")));
    }
    let check = check.iter().map(|question| Place {
        class: "dns",
        line: format!("dns {gateway} {question}"),
    });
    let roles = [
        ("collect", &["clickhouse", "dns", "postgres", "relay"][..]),
        ("census", &["clickhouse", "dns", "postgres", "relay"]),
        (
            "maintain",
            &["backup", "clickhouse", "heartbeat", "notify", "postgres"],
        ),
        ("serve", &["clickhouse", "postgres"]),
    ];
    let captures = ROLES.map(|role| (role, log(&format!("capture-{role}"))));
    let captures = BTreeMap::from(captures);
    let questions = |c: &str| -> BTreeSet<String> {
        let dns = c.lines().filter(|l| l.starts_with("dns "));
        dns.map(str::to_owned).collect()
    };
    let asked: BTreeMap<&str, BTreeSet<String>> =
        captures.iter().map(|(r, c)| (*r, questions(c))).collect();
    let markers = [path, content, tag, notice, closed];
    for (role, classes) in roles {
        let mut own: Vec<Place> = allowed
            .iter()
            .filter(|p| classes.contains(&p.class))
            .cloned()
            .collect();
        if role == "collect" {
            own.extend(check.clone());
        }
        for Place { line, .. } in check.clone() {
            assert_eq!(reached(&line, &own).is_ok(), role == "collect", "{role}");
        }
        let capture = &captures[role];
        let want = classes.iter().copied().collect();
        let got = reached(capture, &own);
        assert_eq!(got, Ok(want), "{role}; the questions of each: {asked:?}");
        for stranger in [
            "tcp 192.0.2.7 443",
            "udp 192.0.2.7 443",
            "dns 192.0.2.7 AAAA r0.replay.test",
            &format!("dns {gateway} AAAA r2.replay.test"),
            &format!("dns {gateway} TXT r0.replay.test"),
            &format!("dns {gateway} NS r2.replay.test"),
            &format!("dns {gateway} PTR 7.2.0.192.in-addr.arpa"),
            &format!("dns {gateway} 2 questions"),
            &format!("tcp {gateway} 1"),
        ] {
            let more = format!("{capture}{stranger}\n");
            assert_eq!(
                reached(&more, &own),
                Err(vec![stranger.to_owned()]),
                "{role}"
            );
        }

        let said = log(role);
        let lines = said.lines().count();
        assert!(lines > 0, "{role} has no log");
        assert_eq!(marked(&said, &markers), Vec::<usize>::new(), "{role}");
        for marker in &markers {
            let more = format!("{said}\n{}", json!({"msg": format!("a \"{marker}\" b")}));
            assert_eq!(marked(&more, &markers).len(), 1, "{role}");
        }
    }
}
