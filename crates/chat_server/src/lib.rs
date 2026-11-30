//! A line-based chat server: one OS thread per connection, plus one writer
//! thread per connection.
//!
//! ```text
//!                    ┌──────────────────── Room ─────────────────────┐
//!                    │ Arc<Mutex<HashMap<ClientId, Member{name, tx}>>>│
//!                    └──────▲──────────────────────────┬─────────────┘
//!         broadcast(): lock │, send Arc<str> to each tx│
//!                           │                          ▼
//!  client A ──► reader thread A                writer thread B ──► client B
//!  (socket)     reads lines, calls room        rx.recv() → write_all
//! ```
//!
//! Protocol (try it with `nc 127.0.0.1 7878`):
//! - the first line you send is your name
//! - any other line is broadcast as `[name] text`
//! - `/who` lists everyone in the room, `/quit` leaves

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

pub type ClientId = u64;

/// The longest line we accept. Without a limit, a client that never sends
/// a newline could make us buffer unbounded memory.
const MAX_LINE: u64 = 4096;

#[derive(Debug)]
struct Member {
    name: String,
    // `Arc<str>`: a message is allocated once and shared by every receiver,
    // which is cheaper than cloning a `String` for each member.
    tx: Sender<Arc<str>>,
}

/// The shared chat room.
///
/// `Clone` copies the `Arc` (bumping a reference count), not the map, so
/// every thread works on the same room.
#[derive(Debug, Clone, Default)]
pub struct Room {
    members: Arc<Mutex<HashMap<ClientId, Member>>>,
}

impl Room {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lock the member map.
    ///
    /// If a thread panicked while holding the lock, the mutex is
    /// "poisoned". The map is still consistent here (every update is a
    /// single insert/remove), so we keep going instead of propagating the
    /// panic to every other client.
    fn lock(&self) -> MutexGuard<'_, HashMap<ClientId, Member>> {
        self.members.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add a member and return a guard that removes them when dropped.
    ///
    /// Insert first, then announce. Anyone who sees "joined" can rely on the
    /// new member already receiving broadcasts.
    fn join(&self, id: ClientId, name: String, tx: Sender<Arc<str>>) -> Membership {
        self.lock().insert(
            id,
            Member {
                name: name.clone(),
                tx,
            },
        );
        self.broadcast(Some(id), &format!("* {name} joined"));
        Membership {
            room: self.clone(),
            id,
            name,
        }
    }

    /// Send `msg` to every member except `from`.
    ///
    /// We hold the lock while sending. That's fine because `Sender::send` on
    /// an unbounded channel never blocks. If it could block, holding a
    /// mutex here would risk a deadlock.
    fn broadcast(&self, from: Option<ClientId>, msg: &str) {
        let msg: Arc<str> = Arc::from(format!("{msg}\n"));
        for (id, member) in self.lock().iter() {
            if Some(*id) != from {
                // Err means that member's writer thread has exited. Their
                // reader thread will remove them soon, so ignore it.
                let _ = member.tx.send(Arc::clone(&msg));
            }
        }
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.lock().values().map(|m| m.name.clone()).collect();
        names.sort();
        names
    }
}

/// RAII guard: while it exists, the client is in the room.
///
/// `Drop` runs on every exit path (normal return, `?` error, or panic
/// unwinding), so a client can't stay in the room after its thread ends.
/// It's the same idea as a C++ destructor.
#[derive(Debug)]
struct Membership {
    room: Room,
    id: ClientId,
    name: String,
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.room.lock().remove(&self.id);
        self.room.broadcast(None, &format!("* {} left", self.name));
    }
}

/// Accept connections forever, one thread per client.
pub fn serve(listener: TcpListener) -> io::Result<()> {
    let room = Room::new();
    for (id, stream) in (0..).zip(listener.incoming()) {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let room = room.clone();
        // `move` gives the closure ownership of `stream` and `room`. The
        // compiler requires that because the thread may outlive this loop
        // iteration, and it checks that both types are `Send`.
        thread::spawn(move || {
            let peer = stream.peer_addr().ok();
            if let Err(e) = handle_client(stream, &room, id) {
                eprintln!("client {id} ({peer:?}): {e}");
            }
        });
    }
    Ok(())
}

fn handle_client(stream: TcpStream, room: &Room, id: ClientId) -> io::Result<()> {
    // One socket, two handles: the reader thread (this one) reads, and a
    // dedicated writer thread writes. `try_clone` dup()s the file descriptor.
    let (tx, rx) = mpsc::channel::<Arc<str>>();
    let writer = {
        let stream = stream.try_clone()?;
        thread::spawn(move || write_loop(stream, rx))
    };

    let mut lines = BufReader::new(stream);
    let _ = tx.send("Welcome! What's your name?\n".into());

    let name = match read_line(&mut lines)? {
        Some(name) if !name.is_empty() => name,
        _ => return finish(tx, writer),
    };
    let membership = room.join(id, name, tx.clone());
    let _ = tx.send(format!("Hi {}! /who lists users, /quit leaves.\n", membership.name).into());

    while let Some(line) = read_line(&mut lines)? {
        match line.as_str() {
            "" => {}
            "/quit" => break,
            "/who" => {
                let _ = tx.send(format!("online: {}\n", room.names().join(", ")).into());
            }
            text => room.broadcast(Some(id), &format!("[{}] {text}", membership.name)),
        }
    }

    let _ = tx.send("Bye!\n".into());
    drop(membership); // leave the room (drops the room's copy of `tx`)
    finish(tx, writer)
}

/// Drop our last `Sender` so the writer's `recv()` returns `Err` after it
/// has flushed every queued message, then wait for it to exit.
fn finish(tx: Sender<Arc<str>>, writer: thread::JoinHandle<io::Result<()>>) -> io::Result<()> {
    drop(tx);
    writer
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("writer thread panicked")))
}

/// Read one line, trimmed. `Ok(None)` means the client closed the connection.
fn read_line(reader: &mut BufReader<TcpStream>) -> io::Result<Option<String>> {
    let mut buf = String::new();
    // `by_ref().take(n)` limits this read without consuming the reader.
    let n = reader.by_ref().take(MAX_LINE).read_line(&mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(buf.trim().to_owned()))
}

fn write_loop(mut stream: TcpStream, rx: Receiver<Arc<str>>) -> io::Result<()> {
    // `for msg in rx` keeps going until every `Sender` is dropped.
    for msg in rx {
        stream.write_all(msg.as_bytes())?;
    }
    // Send FIN to the client. Ignore errors: the peer may already be gone.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(())
}
