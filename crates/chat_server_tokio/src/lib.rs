//! The step 4a chat server rewritten with `async`/`await` on tokio.
//!
//! The protocol is the same (name first, `/who`, `/quit`), but:
//!
//! - **one lightweight task per client** instead of two OS threads,
//! - a **bounded** `broadcast` channel instead of one unbounded `mpsc` queue
//!   per client (a slow client loses old messages instead of growing memory),
//! - **framing** with `LinesCodec` (TCP is a byte stream, so splitting it
//!   into messages is the application's job),
//! - **graceful shutdown**: on Ctrl-C every client gets a goodbye and
//!   `serve` waits for all tasks to finish.
//!
//! ```text
//!   accept loop ──spawn──► client task ─┐   select! {
//!        │                 client task ─┤     line from socket   → broadcast / command
//!        │                 client task ─┘     msg from broadcast → write to socket
//!        ▼                                    cancel token       → say goodbye, exit }
//!   shutdown future ──► CancellationToken::cancel() ──► TaskTracker::wait()
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::BytesMut;
use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::codec::{Decoder, Encoder, Framed, LinesCodec, LinesCodecError};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub type ClientId = u64;

const MAX_LINE: usize = 4096;
/// How many messages the broadcast channel keeps for slow readers.
const BACKLOG: usize = 128;

/// A chat message on the broadcast channel.
#[derive(Debug, Clone)]
struct Msg {
    /// Who caused it. That client doesn't receive its own message.
    from: ClientId,
    text: Arc<str>,
}

/// One decoded input line.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    Text(String),
    TooLong,
}

/// `LinesCodec` with one change: an overlong line becomes an *item*
/// (`Line::TooLong`) instead of an *error*.
///
/// That matters because `Framed` ends the stream after any decode error.
/// With plain `LinesCodec`, one long line would disconnect the client.
/// `LinesCodec` already skips the rest of the long line by itself, so
/// reading can continue afterwards.
///
/// The wrapper implements the `Decoder` and `Encoder` traits by delegating
/// to the inner codec (composition over inheritance).
#[derive(Debug)]
struct ChatCodec(LinesCodec);

impl ChatCodec {
    fn new() -> Self {
        Self(LinesCodec::new_with_max_length(MAX_LINE))
    }

    fn map(
        result: Result<Option<String>, LinesCodecError>,
    ) -> Result<Option<Line>, LinesCodecError> {
        match result {
            Ok(line) => Ok(line.map(Line::Text)),
            Err(LinesCodecError::MaxLineLengthExceeded) => Ok(Some(Line::TooLong)),
            Err(e) => Err(e),
        }
    }
}

impl Decoder for ChatCodec {
    type Item = Line;
    type Error = LinesCodecError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Line>, Self::Error> {
        Self::map(self.0.decode(src))
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Line>, Self::Error> {
        Self::map(self.0.decode_eof(src))
    }
}

impl<T: AsRef<str>> Encoder<T> for ChatCodec {
    type Error = LinesCodecError;

    fn encode(&mut self, line: T, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.0.encode(line, dst)
    }
}

#[derive(Debug, Clone)]
struct Room {
    // A *std* Mutex inside async code is fine as long as the guard is never
    // held across an `.await`. Every use here is a short insert/remove/read.
    names: Arc<Mutex<HashMap<ClientId, String>>>,
    tx: broadcast::Sender<Msg>,
}

impl Room {
    fn new() -> Self {
        Self {
            names: Arc::default(),
            tx: broadcast::channel(BACKLOG).0,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<ClientId, String>> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn say(&self, from: ClientId, text: String) {
        // `send` fails only when there are no receivers. Nobody to tell.
        let _ = self.tx.send(Msg {
            from,
            text: text.into(),
        });
    }

    /// Subscribe *before* announcing, so the new member can't miss messages
    /// sent right after the join.
    fn join(&self, id: ClientId, name: String) -> (Membership, broadcast::Receiver<Msg>) {
        let rx = self.tx.subscribe();
        self.lock().insert(id, name.clone());
        self.say(id, format!("* {name} joined"));
        let membership = Membership {
            room: self.clone(),
            id,
            name,
        };
        (membership, rx)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.lock().values().cloned().collect();
        names.sort();
        names
    }
}

/// Same RAII idea as step 4a. `Drop` is synchronous, which works here
/// because leaving needs no `.await`.
#[derive(Debug)]
struct Membership {
    room: Room,
    id: ClientId,
    name: String,
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.room.lock().remove(&self.id);
        self.room.say(self.id, format!("* {} left", self.name));
    }
}

/// Accept clients until `shutdown` completes, then stop every client and
/// wait for them.
///
/// Taking the shutdown signal as a generic `Future` (instead of hard-coding
/// Ctrl-C) lets tests trigger it with a oneshot channel.
pub async fn serve(listener: TcpListener, shutdown: impl Future<Output = ()>) {
    let room = Room::new();
    let cancel = CancellationToken::new();
    let tasks = TaskTracker::new();
    let mut shutdown = std::pin::pin!(shutdown);

    for id in 0.. {
        tokio::select! {
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok((stream, _peer)) => stream,
                    Err(e) => {
                        eprintln!("accept failed: {e}");
                        continue;
                    }
                };
                let (room, cancel) = (room.clone(), cancel.clone());
                tasks.spawn(async move {
                    if let Err(e) = handle_client(stream, room, id, cancel).await {
                        eprintln!("client {id}: {e}");
                    }
                });
            }
            () = shutdown.as_mut() => break,
        }
    }

    cancel.cancel();
    tasks.close();
    tasks.wait().await;
}

async fn handle_client(
    stream: TcpStream,
    room: Room,
    id: ClientId,
    cancel: CancellationToken,
) -> Result<(), LinesCodecError> {
    // `Framed` turns a byte stream into a Stream of lines (reading) and a
    // Sink of lines (writing). It handles partial reads, lines split across
    // TCP segments, and the max line length.
    let mut lines = Framed::new(stream, ChatCodec::new());
    lines.send("Welcome! What's your name?").await?;

    let name = tokio::select! {
        line = lines.next() => match line {
            Some(Ok(Line::Text(name))) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => return Ok(()),
        },
        () = cancel.cancelled() => return Ok(()),
    };

    let (membership, mut rx) = room.join(id, name);
    lines
        .send(format!(
            "Hi {}! /who lists users, /quit leaves.",
            membership.name
        ))
        .await?;

    // Both directions in one task. Every future used in a `select!` loop
    // must be *cancel-safe*: if another branch wins, dropping it must not
    // lose data. `Framed::next`, `broadcast::Receiver::recv` and
    // `cancelled()` all are. A plain `read_line` is not: a half-read line
    // would be lost.
    loop {
        tokio::select! {
            line = lines.next() => match line {
                None => break, // client closed the connection
                Some(Err(e)) => return Err(e),
                Some(Ok(Line::TooLong)) => lines.send("(line too long, ignored)").await?,
                Some(Ok(Line::Text(line))) => match line.trim() {
                    "" => {}
                    "/quit" => break,
                    "/who" => lines.send(format!("online: {}", room.names().join(", "))).await?,
                    text => room.say(id, format!("[{}] {text}", membership.name)),
                },
            },
            msg = rx.recv() => match msg {
                Ok(msg) if msg.from != id => lines.send(&*msg.text).await?,
                Ok(_) => {}
                // We fell more than BACKLOG messages behind. Memory stays
                // bounded; this client just skips ahead.
                Err(RecvError::Lagged(n)) => lines.send(format!("(missed {n} messages)")).await?,
                Err(RecvError::Closed) => break,
            },
            () = cancel.cancelled() => {
                lines.send("* server shutting down").await?;
                break;
            }
        }
    }

    lines.send("Bye!").await?;
    drop(membership);
    Ok(())
}
