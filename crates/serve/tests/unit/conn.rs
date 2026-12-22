//! The limit of connections, in process: the module `tests` of `crates/serve/src/http/conn.rs`.

use tokio::time::timeout;

use super::*;

// Property: with every slot taken a new connection waits, and the end of one lets it in. Source of truth: "at most
// 1,024 open connections per serve" (docs/spec/security.md#hostile-reader), here with two slots; the paused clock
// moves an hour on only when nothing else can go on.
#[tokio::test(start_paused = true)]
async fn a_full_house_waits() {
    const HOUR: Duration = Duration::from_secs(3600);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = TcpListener::local_addr(&listener).unwrap();
    let mut door = Door {
        listener,
        slots: Arc::new(Semaphore::new(2)),
    };
    let mut clients = Vec::new();
    for _ in 0..3 {
        clients.push(TcpStream::connect(addr).await.unwrap());
    }
    let first = door.accept().await;
    let _second = door.accept().await;
    assert!(timeout(HOUR, door.accept()).await.is_err());
    drop(first);
    assert!(timeout(HOUR, door.accept()).await.is_ok());
}
