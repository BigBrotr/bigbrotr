//! ClickHouse behind a socket that loses one answer, for the tests of what goes again (docs/spec/data.md#equal-rows).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// An address for `TempDb::store_through`, and a flag: while it is set, the first answer to an `INSERT` into `table` is
/// taken from ClickHouse and not handed on, so the rows are there and the writer reads an error.
pub(crate) async fn losing_an_answer(
    db: &TempDb,
    table: &'static str,
) -> (SocketAddr, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let (to, arm) = (db.clickhouse_addr().to_owned(), Arc::clone(&armed));
    tokio::spawn(async move {
        while let Ok((mut from, _)) = listener.accept().await {
            let (to, arm) = (to.clone(), Arc::clone(&arm));
            tokio::spawn(async move {
                let mut engine = TcpStream::connect(to).await?;
                let (mut asked, mut answer) = (vec![0; 65_536], vec![0; 65_536]);
                let mut cut = false;
                loop {
                    tokio::select! {
                        n = from.read(&mut asked) => match asked.get(..n?) {
                            Some(bytes) if !bytes.is_empty() => {
                                let text = String::from_utf8_lossy(bytes);
                                if text.contains("INSERT") && text.contains(table) {
                                    cut = arm.swap(false, Ordering::SeqCst);
                                }
                                engine.write_all(bytes).await?;
                            }
                            _ => return Ok(()),
                        },
                        n = engine.read(&mut answer) => match answer.get(..n?) {
                            Some(bytes) if !bytes.is_empty() && !cut => from.write_all(bytes).await?,
                            _ => return std::io::Result::Ok(()),
                        },
                    }
                }
            });
        }
    });
    (addr, armed)
}
