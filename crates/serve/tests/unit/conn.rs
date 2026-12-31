//! The places of the connections, in process: the module `tests` of `crates/serve/src/http/conn.rs`. Its clock is paused:
//! it moves on only when nothing else can go on.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

use super::*;

const HOUR: Duration = Duration::from_secs(3600);

/// A door with this many places, and its address.
async fn door(most: usize) -> (Door, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = TcpListener::local_addr(&listener).unwrap();
    let door = Door {
        most,
        ..Door::new(listener)
    };
    (door, addr)
}

// Property: while serve works for every connection a new one waits, and none ends for it; the first that has its answer
// gives its place. Source of truth: docs/spec/security.md#hostile-reader.
#[tokio::test(start_paused = true)]
async fn a_full_house_at_work_waits() {
    let (mut door, addr) = door(2).await;
    let mut clients = Vec::new();
    for _ in 0..3 {
        clients.push(TcpStream::connect(addr).await.unwrap());
    }
    let (mut first, _) = door.accept().await;
    let (mut second, _) = door.accept().await;
    let (_of_first, of_second) = (first.place.work(), second.place.work());
    let mut next = Box::pin(door.accept());
    assert!(timeout(HOUR, &mut next).await.is_err());

    drop(of_second);
    let ended = async move { second.read_u8().await.unwrap_err().kind() };
    let (_third, ended) = tokio::join!(timeout(HOUR, next), ended);
    assert_eq!(ended, io::ErrorKind::ConnectionAborted);
    first.write_all(b"whole").await.unwrap();
    let mut answer = [0; 5];
    clients[0].read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"whole");
}

// Property: with every place taken a new connection gets, at once, the place of the one that waits the longest for its
// client. The bytes of a head that is not whole count for nothing, and a byte that the client took of its answer does.
// Source of truth: docs/spec/security.md#hostile-reader, and the times written here.
#[tokio::test(start_paused = true)]
async fn the_longest_wait_gives_its_place() {
    let second = Duration::from_secs(1);
    let (mut door, addr) = door(3).await;
    let mut clients = Vec::new();
    let mut open = Vec::new();
    for _ in 0..3 {
        clients.push(TcpStream::connect(addr).await.unwrap());
        open.push(door.accept().await.0);
        sleep(second).await;
    }
    let _at_work = open[0].place.work();
    open[1].write_all(b"a").await.unwrap();
    clients[2].write_all(b"GET / HT").await.unwrap();
    assert_eq!(open[2].read(&mut [0; 8]).await.unwrap(), 8);
    sleep(second).await;

    // the head that is not whole, then the answer
    for longest in [2, 1] {
        let from = Instant::now();
        clients.push(TcpStream::connect(addr).await.unwrap());
        let mut conn = open.remove(longest);
        let ended = async move { conn.read_u8().await.unwrap_err().kind() };
        let (next, ended) = tokio::join!(door.accept(), ended);
        assert_eq!(ended, io::ErrorKind::ConnectionAborted, "{longest}");
        assert_eq!(from.elapsed(), Duration::ZERO, "{longest}");
        open.push(next.0);
        sleep(second).await;
    }
}

// Property: a place whose connection ends in the middle of a look is free at that look or at the next one, whatever the look
// had seen of it, so the door never asks a connection that is gone. Source of truth: two places, of which one ends; the
// look stands at the other one, whose lock is held, for some of the rounds.
#[tokio::test]
async fn an_end_during_a_look_is_seen() {
    let (mut door, _) = door(2).await;
    for round in 0..2_000 {
        let [ends, stays] = [0, 1].map(|_| Place::new(Arc::clone(&door.moved)));
        door.places = vec![Arc::clone(&ends), Arc::clone(&stays)];
        let held = stays.now();
        let found = std::thread::scope(|threads| {
            let look = threads.spawn(|| door.has_place());
            let end = threads.spawn(|| ends.leave());
            std::thread::yield_now();
            drop(held);
            end.join().unwrap();
            look.join().unwrap()
        });
        assert!(found || door.has_place(), "round {round}");
    }
}
