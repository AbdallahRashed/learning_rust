//! The async TCP server.
//!
//! ```text
//!  accept loop ──spawn──► connection task ──spawn_blocking──► KvStore (file I/O)
//!      │                    (one per client)    (tokio's blocking thread pool)
//!      │ shutdown future resolves
//!      ▼
//!  stop accepting ─► watch::send(true) ─► idle connections close; busy
//!                                         ones finish their current request
//!                 ─► JoinSet: wait for every connection task
//! ```

use std::future::Future;
use std::io;
use std::time::Duration;

use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::protocol::{Request, Response, read_frame, write_frame};
use crate::{KvError, KvStore};

/// Serve `db` on `listener` until `shutdown` completes, then wait for all
/// connections to finish.
pub async fn serve(
    listener: TcpListener,
    db: KvStore,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut shutdown = std::pin::pin!(shutdown);

    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => {
                    connections.spawn(connection(stream, db.clone(), stop_rx.clone()));
                }
                Err(e) => {
                    // Typically EMFILE (out of file descriptors). Retrying
                    // immediately would spin at 100% CPU, so back off.
                    eprintln!("kvs-server: accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            // Reap finished connections, so the JoinSet doesn't grow forever.
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            () = &mut shutdown => break,
        }
    }

    drop(listener); // stop accepting: new clients get "connection refused"
    stop_tx.send_replace(true);
    while connections.join_next().await.is_some() {}
    Ok(())
}

async fn connection(stream: TcpStream, db: KvStore, stop: watch::Receiver<bool>) {
    let peer = stream.peer_addr().ok();
    if let Err(e) = serve_connection(stream, db, stop).await {
        eprintln!("kvs-server: client {peer:?}: {e}");
    }
}

async fn serve_connection(
    mut stream: TcpStream,
    db: KvStore,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    stream.set_nodelay(true)?; // small request/response messages: no Nagle delay
    let (reader, mut writer) = stream.split();
    let mut reader = BufReader::new(reader);
    loop {
        // Wait for the next request **or** shutdown. Dropping a half-read
        // frame on shutdown is fine (`read_frame` isn't cancel-safe),
        // because the connection closes right after.
        let payload = tokio::select! {
            frame = read_frame(&mut reader) => match frame? {
                Some(payload) => payload,
                None => return Ok(()), // client hung up
            },
            _ = stop.wait_for(|&stop| stop) => return Ok(()),
        };

        let request = match Request::decode(&payload) {
            Ok(request) => request,
            Err(e) => {
                // We can't trust where the next frame starts: reply, close.
                let reply = Response::Error(format!("bad request: {e}"));
                return write_frame(&mut writer, &reply.encode()).await;
            }
        };
        // KvStore does blocking file I/O. Running it here would stall this
        // runtime thread and every other connection scheduled on it.
        // `spawn_blocking` needs a 'static closure, so it gets its own
        // clone of the handle (one Arc increment).
        let db = db.clone();
        let response = tokio::task::spawn_blocking(move || execute(&db, request))
            .await
            .unwrap_or_else(|panic| Response::Error(format!("internal error: {panic}")));
        write_frame(&mut writer, &response.encode()).await?;
    }
}

/// Run one request against the engine (synchronous).
pub fn execute(db: &KvStore, request: Request) -> Response {
    let result = match request {
        Request::Get { key } => db
            .get(key)
            .map(|v| v.map_or(Response::None, Response::Value)),
        Request::Set { key, value } => db.set(key, value).map(|()| Response::Ok),
        Request::Remove { key } => match db.remove(key) {
            Err(KvError::KeyNotFound) => Ok(Response::NotFound),
            other => other.map(|()| Response::Ok),
        },
    };
    result.unwrap_or_else(|e| Response::Error(e.to_string()))
}
