//! End-to-end tests over real sockets, written as async tests.

use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::codec::{Framed, LinesCodec};

struct Client(Framed<TcpStream, LinesCodec>);

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        Self(Framed::new(
            TcpStream::connect(addr).await.unwrap(),
            LinesCodec::new(),
        ))
    }

    async fn send(&mut self, line: &str) {
        self.0.send(line).await.unwrap();
    }

    /// Next line, or `None` on EOF. Panics after 5 s instead of hanging.
    async fn recv(&mut self) -> Option<String> {
        timeout(Duration::from_secs(5), self.0.next())
            .await
            .expect("timed out waiting for a line")
            .map(Result::unwrap)
    }

    async fn login(addr: SocketAddr, name: &str) -> Self {
        let mut c = Self::connect(addr).await;
        assert_eq!(c.recv().await.unwrap(), "Welcome! What's your name?");
        c.send(name).await;
        assert!(c.recv().await.unwrap().starts_with(&format!("Hi {name}!")));
        c
    }
}

/// Start a server and return its address, a shutdown trigger and its task.
async fn start() -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let server = tokio::spawn(chat_server_tokio::serve(listener, async {
        let _ = stop_rx.await;
    }));
    (addr, stop_tx, server)
}

#[tokio::test]
async fn two_clients_chat() {
    let (addr, _stop, _server) = start().await;

    let mut alice = Client::login(addr, "alice").await;
    let mut bob = Client::login(addr, "bob").await;
    assert_eq!(alice.recv().await.unwrap(), "* bob joined");

    alice.send("hello bob").await;
    assert_eq!(bob.recv().await.unwrap(), "[alice] hello bob");

    bob.send("/who").await;
    assert_eq!(bob.recv().await.unwrap(), "online: alice, bob");

    bob.send("/quit").await;
    assert_eq!(bob.recv().await.unwrap(), "Bye!");
    assert_eq!(bob.recv().await, None, "server should close the connection");
    assert_eq!(alice.recv().await.unwrap(), "* bob left");
}

#[tokio::test]
async fn overlong_line_is_rejected_without_disconnecting() {
    let (addr, _stop, _server) = start().await;
    let mut alice = Client::login(addr, "alice").await;

    alice.send(&"x".repeat(10_000)).await;
    assert_eq!(alice.recv().await.unwrap(), "(line too long, ignored)");

    alice.send("/who").await;
    assert_eq!(alice.recv().await.unwrap(), "online: alice");
}

#[tokio::test]
async fn graceful_shutdown_says_goodbye_and_waits_for_clients() {
    let (addr, stop, server) = start().await;
    let mut alice = Client::login(addr, "alice").await;

    stop.send(()).unwrap();
    assert_eq!(alice.recv().await.unwrap(), "* server shutting down");
    assert_eq!(alice.recv().await.unwrap(), "Bye!");
    assert_eq!(alice.recv().await, None);

    // `serve` returns only after every client task has finished.
    timeout(Duration::from_secs(5), server)
        .await
        .expect("server did not stop")
        .unwrap();
}
