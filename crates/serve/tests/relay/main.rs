//! The archive relay over a real WebSocket and the engines of compose.yaml (docs/spec/api.md#archive-relay): what a
//! `REQ` gives (`req`), the limits and the document (`limits`), the proof of a key (`auth`), the events
//! of the installation (`own`, `nip85`), those of a party (`party`), what arrives (`tail`) and NIP-77 (`sync`).

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
#[allow(dead_code)]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;

mod auth;
mod conformance;
mod limits;
mod nip85;
mod own;
mod party;
mod req;
mod sync;
mod tail;
mod versions;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_serve::http::{self, App, Trust};
use bigbrotr_serve::settings::Surface;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue, Response};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{WebSocketStream, client_async};

/// The longest wait for a message that has to come: the engines are shared, and this ends a test that hangs.
const COMES: Duration = Duration::from_secs(120);

/// The peers of a test are proxies, so `x-forwarded-for` names the address of each client.
fn trust() -> Trust {
    Trust {
        edge: None,
        proxies: vec!["127.0.0.1".parse().unwrap()],
    }
}

/// Serves the relay alone until the runtime of the test ends.
async fn start(app: Arc<App>) -> SocketAddr {
    serve(app, &[Surface::Relay]).await
}

async fn serve(app: Arc<App>, surfaces: &[Surface]) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = bigbrotr_serve::router(app, surfaces);
    tokio::spawn(http::serve(listener, router, std::future::pending()));
    addr
}

/// A Nostr client on one connection.
struct Client {
    socket: WebSocketStream<TcpStream>,
    /// The first message of the relay on it (NIP-42).
    challenge: String,
}

impl Client {
    async fn open(addr: SocketAddr) -> Client {
        Client::with(addr, &[]).await.unwrap()
    }

    /// The answer of the upgrade when it opens no WebSocket.
    async fn with(
        addr: SocketAddr,
        headers: &[(&'static str, &str)],
    ) -> Result<Client, Box<Response<Option<Vec<u8>>>>> {
        let stream = TcpStream::connect(addr).await.unwrap();
        Client::over(stream, addr, headers).await
    }

    async fn over(
        stream: TcpStream,
        addr: SocketAddr,
        headers: &[(&'static str, &str)],
    ) -> Result<Client, Box<Response<Option<Vec<u8>>>>> {
        let mut request = format!("ws://{addr}/relay").into_client_request().unwrap();
        for (name, value) in headers {
            let value = HeaderValue::from_str(value).unwrap();
            let name = HeaderName::from_static(name);
            request.headers_mut().insert(name, value);
        }
        match client_async(request, stream).await {
            Ok((socket, _)) => {
                let mut client = Client {
                    socket,
                    challenge: String::new(),
                };
                let hello = client.next().await;
                assert_eq!(hello[0], "AUTH", "{hello}");
                hello[1].as_str().unwrap().clone_into(&mut client.challenge);
                Ok(client)
            }
            Err(Error::Http(response)) => Err(response),
            Err(e) => panic!("{e}"),
        }
    }

    async fn send(&mut self, message: &Value) {
        self.say(&message.to_string()).await;
    }

    async fn say(&mut self, text: &str) {
        self.socket.send(Message::text(text)).await.unwrap();
    }

    /// The next message, `None` when the relay has closed the connection.
    async fn heard(&mut self) -> Option<Value> {
        let text = self.text().await?;
        Some(serde_json::from_str(&text).unwrap())
    }

    async fn text(&mut self) -> Option<String> {
        loop {
            let message = tokio::time::timeout(COMES, self.socket.next()).await;
            match message.unwrap_or_else(|_| panic!("no message came")) {
                Some(Ok(Message::Text(text))) => return Some(text.to_string()),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(other)) => panic!("{other:?}"),
            }
        }
    }

    async fn next(&mut self) -> Value {
        let message = self.heard().await;
        message.unwrap_or_else(|| panic!("the relay closed the connection"))
    }

    /// The ids of the events of `sub` up to its next other message, and that message.
    async fn events(&mut self, sub: &str) -> (Vec<String>, Value) {
        let mut ids = Vec::new();
        loop {
            let message = self.next().await;
            if message[0] != "EVENT" {
                return (ids, message);
            }
            assert_eq!(message[1], sub, "{message}");
            ids.push(message[2]["id"].as_str().unwrap().to_owned());
        }
    }

    /// The answer of a `REQ` with `filters`.
    async fn req(&mut self, filters: &[Value]) -> (Vec<String>, Value) {
        self.ask("REQ", filters).await;
        let answer = self.events("s").await;
        self.send(&json!(["CLOSE", "s"])).await;
        answer
    }

    async fn ask(&mut self, verb: &str, filters: &[Value]) {
        let message = [&[json!(verb), json!("s")], filters].concat();
        self.send(&Value::from(message)).await;
    }

    /// The answer of a `COUNT` with `filters`.
    async fn count(&mut self, filters: &[Value]) -> Value {
        self.ask("COUNT", filters).await;
        self.next().await
    }
}
