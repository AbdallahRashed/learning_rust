//! End-to-end: the server and client in-process, then the real binaries.
#![cfg(feature = "network")]

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::time::Duration;

use kvs::client::KvClient;
use kvs::protocol::{Response, read_frame, write_frame};
use kvs::{KvError, KvStore};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Start a server on a free port; send on the returned channel to stop it.
async fn start(
    dir: &TempDir,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<std::io::Result<()>>,
) {
    let db = KvStore::open(dir.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(kvs::server::serve(listener, db, async {
        let _ = stopped.await;
    }));
    (addr, stop, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_clients_in_parallel_then_data_survives_shutdown() {
    let dir = TempDir::new().unwrap();
    let (addr, stop, server) = start(&dir).await;

    let clients: Vec<_> = (0..16)
        .map(|c| {
            tokio::spawn(async move {
                let mut client = KvClient::connect(addr).await.unwrap();
                for i in 0..100 {
                    client
                        .set(format!("c{c}-k{i}"), format!("v{i}"))
                        .await
                        .unwrap();
                }
                for i in (0..100).step_by(2) {
                    client.remove(format!("c{c}-k{i}")).await.unwrap();
                }
                assert_eq!(
                    client.get(format!("c{c}-k1")).await.unwrap(),
                    Some(b"v1".to_vec())
                );
                assert_eq!(client.get(format!("c{c}-k2")).await.unwrap(), None);
                let err = client.remove(format!("c{c}-k2")).await.unwrap_err();
                assert!(matches!(err, KvError::KeyNotFound), "{err}");
            })
        })
        .collect();
    for c in clients {
        c.await.unwrap();
    }

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    // Every handle to the store is gone: the server shut down cleanly.
    let db = KvStore::open(dir.path()).unwrap();
    assert_eq!(db.len(), 16 * 50);
    assert_eq!(db.get("c15-k99").unwrap(), Some(b"v99".to_vec()));
}

#[tokio::test]
async fn a_bad_client_only_breaks_its_own_connection() {
    let dir = TempDir::new().unwrap();
    let (addr, stop, server) = start(&dir).await;
    let mut good = KvClient::connect(addr).await.unwrap();
    good.set("k", "v").await.unwrap();

    // Unknown message type: an error reply, then the server hangs up.
    let mut bad = TcpStream::connect(addr).await.unwrap();
    write_frame(&mut bad, &[42]).await.unwrap();
    let reply = read_frame(&mut bad).await.unwrap().unwrap();
    assert_eq!(
        Response::decode(&reply).unwrap(),
        Response::Error("bad request: unknown message type 42".into())
    );
    assert_eq!(read_frame(&mut bad).await.unwrap(), None, "closed");

    // A 4 GiB length prefix: dropped without the server allocating it.
    let mut huge = TcpStream::connect(addr).await.unwrap();
    huge.write_all(&u32::MAX.to_le_bytes()).await.unwrap();
    assert!(matches!(read_frame(&mut huge).await, Ok(None) | Err(_)));

    assert_eq!(
        good.get("k").await.unwrap(),
        Some(b"v".to_vec()),
        "unaffected"
    );
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_does_not_wait_for_idle_clients() {
    let dir = TempDir::new().unwrap();
    let (addr, stop, server) = start(&dir).await;
    let mut idle = KvClient::connect(addr).await.unwrap();
    idle.set("k", "v").await.unwrap(); // connected, now just sitting there

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve() hung waiting for an idle connection")
        .unwrap()
        .unwrap();
    assert!(
        idle.get("k").await.is_err(),
        "the server closed the idle connection"
    );
}

/// The real binaries: `kvs-server` in the background, `kvs --server` as
/// the client, Ctrl-C (SIGINT) to stop, then a local `kvs --dir` read.
#[test]
fn binaries_end_to_end() {
    let dir = TempDir::new().unwrap();
    let dir_arg = dir.path().to_str().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_kvs-server"))
        .args(["--dir", dir_arg, "--addr", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line.trim().rsplit(' ').next().unwrap().to_owned();

    let kvs = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_kvs"))
            .args(args)
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    assert_eq!(
        kvs(&["--server", &addr, "set", "lang", "rust"]),
        (Some(0), String::new())
    );
    assert_eq!(
        kvs(&["--server", &addr, "get", "lang"]),
        (Some(0), "rust\n".into())
    );
    assert_eq!(kvs(&["--server", &addr, "rm", "missing"]).0, Some(1));
    assert_eq!(
        kvs(&["--server", &addr, "stats"]).0,
        Some(1),
        "local-only command"
    );

    let pid = server.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    assert!(server.wait().unwrap().success(), "clean exit on Ctrl-C");
    assert_eq!(
        kvs(&["--dir", dir_arg, "get", "lang"]),
        (Some(0), "rust\n".into())
    );
}
