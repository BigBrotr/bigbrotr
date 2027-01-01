use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

fn credentials() -> Result<String, Error> {
    Ok("key-id secret-x\n".to_owned())
}

// Property: the text of an address is one per place: the folder, or the bucket, the prefix, the endpoint and the region,
// with their defaults written out and the order and the case of the line gone; what a person reads has no query. Source of
// truth: the forms of BIGBROTR_BACKUP_URL, by hand.
#[test]
fn an_address_has_one_text_for_each_place() {
    let text = |url: &str| Address::parse(url).unwrap().to_string();
    assert_eq!(text("file:///mnt/usb/backups"), "file:///mnt/usb/backups");
    let aws = "s3://bucket?endpoint=https://s3.us-east-1.amazonaws.com/&region=us-east-1";
    for url in [
        "s3://bucket",
        "s3://bucket/",
        "s3://bucket?region=us-east-1",
    ] {
        assert_eq!(text(url), aws);
    }
    for url in [
        "s3://bucket/a/b?endpoint=http://h.example:80&region=x",
        "s3://bucket/a/b/?region=x&endpoint=HTTP://H.example",
    ] {
        let here = "s3://bucket/a/b?endpoint=http://h.example/&region=x";
        assert_eq!(text(url), here);
        let target = Target::parse(url, credentials).unwrap();
        assert_eq!(target.shown(), "s3://bucket/a/b");
    }
}

// Property: a wrong address or credential is refused, and no message has the secret. Source of truth: the rules of
// `Target::parse`, case by case.
#[test]
fn a_wrong_target_is_refused() {
    for url in [
        "/mnt/usb",
        "file://relative",
        "s3://ab/x",
        "s3://Bucket/x",
        "s3://bucket/../x",
        "s3://bucket/x?endpoint=ftp://h",
        "s3://bucket/x?endpoint=http://u:p@h",
        "s3://bucket/x?endpoint=http://h/path",
        "s3://bucket/x?other=1",
    ] {
        let e = Target::parse(url, credentials).err().unwrap();
        assert_eq!(e.exit_code(), 2, "{url}");
    }
    for text in ["", "SECRET1", "k SECRET1 x", "k SECRET1\nk SECRET2\n"] {
        let refused = Target::parse("s3://bucket/x", || Ok(text.to_owned()));
        let e = refused.err().unwrap();
        assert_eq!(e.exit_code(), 2, "{text:?}");
        assert!(!e.to_string().contains("SECRET"), "{e}");
    }
}

/// A store on this machine that gives `answers` one after the other, each on a connection of its own: a status with a
/// body, and how much of the body it sends before it goes away.
async fn store(answers: Vec<(&'static str, Vec<u8>, usize)>) -> Target {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "s3://bucket/p?endpoint=http://{}",
        server.local_addr().unwrap()
    );
    tokio::spawn(async move {
        for (status, body, sent) in answers {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let length = body.len();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&body[..sent]).await.unwrap();
        }
    });
    Target::parse(&url, credentials).unwrap()
}

// Property: a store that answered once is asked again after a 503 and after a connection that broke inside the file, and the
// file is then whole; a file that it has not is no error. One that never answered is asked once, so a wrong address shows at
// the first request. Source of truth: the answers of the server of the test.
#[tokio::test]
async fn a_store_that_breaks_off_is_asked_again() {
    let file: Vec<u8> = (0..100_000_u32).flat_map(u32::to_le_bytes).collect();
    let (ok, busy, none) = ("200 OK", "503 Slow Down", "404 Not Found");
    let target = store(vec![
        (none, Vec::new(), 0),
        (busy, b"later".to_vec(), 5),
        (ok, file.clone(), 150_000),
        (ok, file.clone(), file.len()),
    ])
    .await;
    assert_eq!(target.get("x").await.unwrap(), None);
    assert_eq!(target.get("x").await.unwrap(), Some(Bytes::from(file)));

    let target = store(vec![(busy, Vec::new(), 0), (ok, Vec::new(), 0)]).await;
    let e = target.get("x").await.unwrap_err().to_string();
    assert!(
        e.contains("s3://bucket/p: read x: the target answered HTTP 503"),
        "{e}"
    );
}

// Property: a store that takes each request and never answers ends the work after ten minutes and the request in hand.
// Source of truth: the paused clock.
#[tokio::test(start_paused = true)]
async fn a_silent_store_ends_the_work() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "s3://bucket/p?endpoint=http://{}",
        server.local_addr().unwrap()
    );
    let target = Target::parse(&url, credentials).unwrap();
    let Place::Store(store) = &target.place else {
        unreachable!()
    };
    store.has_answered.store(true, Ordering::Relaxed);
    let began = Instant::now();
    let e = target.get("x").await.unwrap_err().to_string();
    assert!(e.contains("read x: no answer in 300 s"), "{e}");
    let min = began.elapsed().as_secs() / 60;
    assert!((10..=15).contains(&min), "{min} min");
    drop(server);
}

// Property: a folder gives back what was put into it, lists it at each depth, and is empty after it was removed; a file that
// its disk cannot read is not there, and one that this user may not read is an error. Source of truth: the files written
// here, and `/proc/self/mem`, whose first byte no process has, so the kernel answers EIO.
#[tokio::test]
async fn a_folder_gives_back_what_it_got() {
    let root = std::env::temp_dir().join(format!("bigbrotr-place-{}", std::process::id()));
    let target = Target::folder(root.clone());
    assert!(target.names("").await.is_ok_and(|n| n.is_empty()));
    for (path, bytes) in [("a/b/1", "one"), ("a/2", "two")] {
        target.put(path, Bytes::from(bytes)).await.unwrap();
    }
    assert_eq!(target.names("a").await.unwrap(), ["2", "b"]);
    let files = target.files("a").await.unwrap();
    assert_eq!(
        files.into_iter().collect::<Vec<_>>(),
        [("a/2".to_owned(), 3), ("a/b/1".to_owned(), 3)]
    );
    let one = target.get("a/b/1").await.unwrap();
    assert_eq!(one, Some(Bytes::from("one")));
    target.delete("a/b/1").await.unwrap();
    target.remove("a").await.unwrap();
    target.remove("a").await.unwrap();
    assert!(target.files("").await.unwrap().is_empty());
    tokio::fs::remove_dir(&root).await.unwrap();

    let proc = Target::folder(PathBuf::from("/proc/self"));
    assert_eq!(proc.get("mem").await.unwrap(), None);
    assert!(
        Target::folder(PathBuf::from("/root"))
            .get("x")
            .await
            .is_err()
    );
}
