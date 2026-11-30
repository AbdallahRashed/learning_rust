//! A std-like socket API (`TcpListener` / `TcpStream`) on top of the
//! sans-IO [`Connection`].
//!
//! ```text
//!   app thread ─ accept()/read()/write() ─┐          ┌─ packet thread ─────────────┐
//!   app thread ─ accept()/read()/write() ─┤          │ loop {                      │
//!                                         ▼          │   poll(tun, next deadline)  │
//!                         Arc<Shared> {              │   recv → on_segment         │
//!                           tun: Tun,   ◄────────────┤   expired → on_timeout      │
//!                           inner: Mutex<Inner>, ◄───┤   poll_transmit → tun.send  │
//!                           changed: Condvar ────────┤   notify_all()              │
//!                         }                          │ }                           │
//!                                                    └─────────────────────────────┘
//! ```
//!
//! - One **packet thread** owns the receive side: it waits for a packet or
//!   the nearest timer deadline, feeds the state machines, and sends their
//!   output.
//! - **App threads** block in `accept`/`read`/`write` on a `Condvar` until
//!   the packet thread reports a change. Their own output (data, window
//!   updates, FIN) is sent right away from the app thread.
//! - All TCP state lives in one `Mutex<Inner>`. That's simple and correct;
//!   a faster design would lock each connection separately.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use packet_parser::{IpProtocol, Ipv4Packet, TcpSegment};

use crate::tcp::{self, Connection, Quad, State, TimerEvent};
use crate::tun::Tun;
use crate::wire::build_packet;

/// Upper bound on how long the packet thread sleeps. Timers armed by app
/// threads (e.g. after `write`) are noticed within this delay, and so is
/// shutdown. A wake-up pipe/eventfd would avoid it; this keeps things simple.
const MAX_WAIT: Duration = Duration::from_millis(50);

/// Who is responsible for a connection. It decides when it can be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Still in the handshake; no app knows about it yet.
    Handshake,
    /// Established, waiting in a listener's accept queue.
    AcceptQueue,
    /// Returned by `accept()`; a `TcpStream` refers to it.
    App,
    /// The app dropped its `TcpStream` (or listener); we finish closing alone.
    Dropped,
}

#[derive(Debug)]
struct Socket {
    tcp: Connection,
    owner: Owner,
}

#[derive(Debug, Default)]
struct Inner {
    conns: HashMap<Quad, Socket>,
    /// Listening port → established connections not yet `accept()`ed.
    listeners: HashMap<u16, VecDeque<Quad>>,
}

#[derive(Debug)]
struct Shared {
    tun: Tun,
    inner: Mutex<Inner>,
    /// Notified whenever the packet thread may have changed something:
    /// new data, freed buffer space, a new connection, a state change.
    changed: Condvar,
    shutdown: AtomicBool,
}

impl Shared {
    /// Lock the stack.
    ///
    /// Unlike the chat room in step 4a, we do **not** ignore poisoning: a
    /// panic in the middle of `on_segment` could leave a connection half
    /// updated, and continuing with corrupt TCP state is worse than
    /// stopping.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .expect("a thread panicked inside the TCP stack")
    }

    /// Release the lock, sleep until notified, re-acquire it.
    fn wait<'a>(&self, guard: MutexGuard<'a, Inner>) -> MutexGuard<'a, Inner> {
        self.changed
            .wait(guard)
            .expect("a thread panicked inside the TCP stack")
    }

    fn check_running(&self) -> io::Result<()> {
        if self.shutdown.load(Ordering::Acquire) {
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the network interface has shut down",
            ))
        } else {
            Ok(())
        }
    }

    /// Tell every blocked app thread that the stack is going away.
    ///
    /// The flag must change **while holding the mutex**. Waiters check it
    /// under the lock and then `wait()`; if we set it and notified without
    /// the lock, both could happen *between* a waiter's check and its
    /// `wait()`, and that waiter would sleep forever (a "lost wake-up").
    fn shut_down(&self) {
        {
            let _guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            self.shutdown.store(true, Ordering::Release);
        }
        self.changed.notify_all();
    }

    /// Send everything a connection wants to send right now.
    fn flush(&self, quad: Quad, tcp: &mut Connection, now: Instant) -> io::Result<()> {
        while let Some(seg) = tcp.poll_transmit(now) {
            self.tun
                .send(&build_packet(quad.local, quad.remote, &seg))?;
        }
        Ok(())
    }
}

/// Owns the TUN device and the packet thread. Create listeners with
/// [`Interface::bind`].
#[derive(Debug)]
pub struct Interface {
    shared: Arc<Shared>,
    packet_thread: Option<JoinHandle<()>>,
}

impl Interface {
    /// Attach to TUN device `tun_name` and start the packet thread.
    pub fn new(tun_name: &str) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            tun: Tun::open(tun_name)?,
            inner: Mutex::default(),
            changed: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let packet_thread = thread::Builder::new().name("tcp-packets".into()).spawn({
            let shared = Arc::clone(&shared);
            move || {
                if let Err(e) = packet_loop(&shared) {
                    eprintln!("tcp stack: packet thread failed: {e}");
                }
                // Wake every blocked app thread so it sees the shutdown.
                shared.shut_down();
            }
        })?;
        Ok(Self {
            shared,
            packet_thread: Some(packet_thread),
        })
    }

    /// Start accepting connections on `port`.
    pub fn bind(&self, port: u16) -> io::Result<TcpListener> {
        let mut inner = self.shared.lock();
        match inner.listeners.entry(port) {
            Entry::Occupied(_) => Err(io::ErrorKind::AddrInUse.into()),
            Entry::Vacant(slot) => {
                slot.insert(VecDeque::new());
                Ok(TcpListener {
                    shared: Arc::clone(&self.shared),
                    port,
                })
            }
        }
    }
}

impl Drop for Interface {
    fn drop(&mut self) {
        self.shared.shut_down();
        if let Some(handle) = self.packet_thread.take() {
            let _ = handle.join();
        }
    }
}

fn packet_loop(shared: &Shared) -> io::Result<()> {
    let mut buf = [0u8; 1500];
    while !shared.shutdown.load(Ordering::Acquire) {
        let timeout = {
            let inner = shared.lock();
            let next = inner
                .conns
                .values()
                .filter_map(|s| s.tcp.poll_timeout())
                .min();
            next.map_or(MAX_WAIT, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(MAX_WAIT)
            })
        }; // lock released here, before we sleep in poll()

        let readable = shared.tun.wait_readable(timeout)?;

        let mut inner = shared.lock();
        let now = Instant::now();
        if readable {
            let n = shared.tun.recv(&mut buf)?;
            handle_packet(shared, &mut inner, &buf[..n], now)?;
        }
        for (quad, sock) in &mut inner.conns {
            if sock
                .tcp
                .poll_timeout()
                .is_some_and(|deadline| deadline <= now)
            {
                match sock.tcp.on_timeout(now) {
                    Some(TimerEvent::Retransmit { attempt, next_rto }) => {
                        eprintln!(
                            "{}: retransmit #{attempt}, next RTO {next_rto:?}",
                            quad.remote
                        );
                    }
                    Some(TimerEvent::GaveUp) => {
                        eprintln!("{}: peer unreachable, giving up", quad.remote);
                    }
                    Some(TimerEvent::TimeWaitOver) | None => {}
                }
                shared.flush(*quad, &mut sock.tcp, now)?;
            }
        }
        // Forget connections nobody will ever look at again.
        inner.conns.retain(|_, s| {
            !(s.tcp.state() == State::Closed
                && matches!(s.owner, Owner::Handshake | Owner::Dropped))
        });
        drop(inner);
        shared.changed.notify_all();
    }
    Ok(())
}

fn handle_packet(
    shared: &Shared,
    inner: &mut Inner,
    packet: &[u8],
    now: Instant,
) -> io::Result<()> {
    let Ok(ip) = Ipv4Packet::parse(packet) else {
        return Ok(());
    };
    if ip.protocol() != IpProtocol::Tcp {
        return Ok(());
    }
    let Ok(seg) = TcpSegment::parse(ip.payload()) else {
        return Ok(());
    };
    if !seg.checksum_ok(ip.source(), ip.destination()) {
        return Ok(());
    }
    let quad = Quad {
        local: SocketAddrV4::new(ip.destination(), seg.destination_port()),
        remote: SocketAddrV4::new(ip.source(), seg.source_port()),
    };

    // Destructure to borrow two fields mutably at the same time. Through
    // `inner.conns` and `inner.listeners` directly, the borrow checker
    // would see two mutable borrows of `inner`.
    let Inner { conns, listeners } = inner;
    match conns.entry(quad) {
        Entry::Occupied(entry) => {
            let sock = entry.into_mut();
            let was_handshaking = sock.tcp.state() == State::SynReceived;
            sock.tcp.on_segment(&seg, now);
            let now_open = !matches!(sock.tcp.state(), State::SynReceived | State::Closed);

            if was_handshaking && now_open && sock.owner == Owner::Handshake {
                match listeners.get_mut(&quad.local.port()) {
                    Some(queue) => {
                        queue.push_back(quad);
                        sock.owner = Owner::AcceptQueue;
                    }
                    None => {
                        // The listener was closed during the handshake.
                        sock.owner = Owner::Dropped;
                        sock.tcp.close();
                    }
                }
            }
            if sock.owner == Owner::Dropped {
                discard_incoming(&mut sock.tcp);
            }
            shared.flush(quad, &mut sock.tcp, now)
        }
        Entry::Vacant(entry) => {
            if listeners.contains_key(&quad.local.port())
                && let Some(tcp) = Connection::accept(&seg, tcp::generate_isn())
            {
                let sock = entry.insert(Socket {
                    tcp,
                    owner: Owner::Handshake,
                });
                shared.flush(quad, &mut sock.tcp, now)
            } else if let Some(rst) = tcp::reset_for(&seg) {
                shared
                    .tun
                    .send(&build_packet(quad.local, quad.remote, &rst))
            } else {
                Ok(())
            }
        }
    }
}

/// Nobody will read this data any more. Drop it so the window stays open
/// and the peer can finish sending and close.
fn discard_incoming(tcp: &mut Connection) {
    let mut sink = [0u8; 4096];
    while let Ok(n) = tcp.read(&mut sink)
        && n > 0
    {}
}

/// Accepts connections on one port. Dropping it stops listening.
#[derive(Debug)]
pub struct TcpListener {
    shared: Arc<Shared>,
    port: u16,
}

impl TcpListener {
    /// Block until a connection has completed the handshake.
    pub fn accept(&self) -> io::Result<TcpStream> {
        let mut inner = self.shared.lock();
        loop {
            self.shared.check_running()?;
            let Inner { conns, listeners } = &mut *inner;
            if let Some(quad) = listeners.get_mut(&self.port).and_then(VecDeque::pop_front) {
                if let Some(sock) = conns.get_mut(&quad) {
                    sock.owner = Owner::App;
                }
                return Ok(TcpStream {
                    shared: Arc::clone(&self.shared),
                    quad,
                });
            }
            inner = self.shared.wait(inner);
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for TcpListener {
    fn drop(&mut self) {
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Inner { conns, listeners } = &mut *inner;
        // Connections that were never accepted: close them gracefully.
        for quad in listeners.remove(&self.port).unwrap_or_default() {
            if let Some(sock) = conns.get_mut(&quad) {
                sock.owner = Owner::Dropped;
                sock.tcp.close();
                let _ = self.shared.flush(quad, &mut sock.tcp, Instant::now());
            }
        }
    }
}

/// One TCP connection, with the same blocking semantics as
/// `std::net::TcpStream`.
///
/// `Read` and `Write` are implemented for `&TcpStream` (as in std), so a
/// shared reference can read and write at the same time, e.g.
/// `io::copy(&mut &stream, &mut &stream)` for an echo server.
/// Dropping the stream closes the connection (FIN).
#[derive(Debug)]
pub struct TcpStream {
    shared: Arc<Shared>,
    quad: Quad,
}

impl TcpStream {
    pub fn peer_addr(&self) -> SocketAddrV4 {
        self.quad.remote
    }

    pub fn local_addr(&self) -> SocketAddrV4 {
        self.quad.local
    }

    /// Send FIN after the queued data; reading continues to work.
    pub fn shutdown_write(&self) -> io::Result<()> {
        self.blocking(|tcp| {
            tcp.close();
            Ok(())
        })
    }

    /// Run `op` on the connection, sleeping on the condvar for as long as
    /// it returns `WouldBlock`. This turns the non-blocking `Connection`
    /// API into blocking calls.
    fn blocking<R>(&self, mut op: impl FnMut(&mut Connection) -> io::Result<R>) -> io::Result<R> {
        let mut inner = self.shared.lock();
        loop {
            self.shared.check_running()?;
            let sock = inner
                .conns
                .get_mut(&self.quad)
                .ok_or(io::ErrorKind::NotConnected)?;
            match op(&mut sock.tcp) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => {
                    // Send what the operation produced (data, window
                    // update, FIN) right away, from this thread.
                    self.shared
                        .flush(self.quad, &mut sock.tcp, Instant::now())?;
                    return result;
                }
            }
            inner = self.shared.wait(inner);
        }
    }
}

impl Read for &TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.blocking(|tcp| tcp.read(buf))
    }
}

impl Write for &TcpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.blocking(|tcp| match tcp.write(buf) {
            Ok(0) => Err(io::ErrorKind::WouldBlock.into()), // send buffer full
            other => other,
        })
    }

    /// Like `std::net::TcpStream::flush`: a no-op, because `write` already
    /// handed the data to the TCP stack.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for TcpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        // Never panic in Drop: if the lock is poisoned, still clean up.
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(sock) = inner.conns.get_mut(&self.quad) {
            sock.owner = Owner::Dropped;
            sock.tcp.close();
            discard_incoming(&mut sock.tcp);
            let _ = self.shared.flush(self.quad, &mut sock.tcp, Instant::now());
        }
    }
}
