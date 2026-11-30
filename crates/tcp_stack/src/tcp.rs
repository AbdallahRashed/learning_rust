//! The TCP state machine (RFC 9293), written **sans-IO**.
//!
//! `Connection` never reads or writes a device. The caller feeds it parsed
//! segments ([`Connection::on_segment`]) and asks it what to send
//! ([`Connection::poll_transmit`]). So the whole protocol can be unit-tested
//! with plain function calls: no root, no TUN, no timing flakiness.
//!
//! ```text
//!            ┌──────────── I/O shell (iface.rs) ───────────────────┐
//!  tun.recv ─► parse ─► conn.on_segment(&seg, now)                   │
//!            │          conn.read / conn.write / conn.close  (the app)
//!            │          conn.poll_timeout() → conn.on_timeout(now)   │
//!            │          conn.poll_transmit(now) ─► build_packet ─► tun.send
//!            └─────────────────────────────────────────────────────┘
//! ```
//!
//! Time is an *input* too: every call that may start or stop a timer takes
//! `now: Instant`, and the connection reports its next deadline via
//! [`Connection::poll_timeout`]. Tests can then simulate seconds of
//! retransmission backoff in microseconds.
//!
//! States (passive open only: we're a server):
//!
//! ```text
//!                      SYN / SYN+ACK
//!  (LISTEN) ─────────────────────────────► SYN-RECEIVED
//!                                              │ ACK of our SYN
//!                                              ▼
//!          close() / FIN            ┌──── ESTABLISHED ────┐      FIN / ACK
//!        ┌──────────────────────────┘                     └───────────────────┐
//!        ▼                                                                    ▼
//!   FIN-WAIT-1 ── FIN / ACK ──► CLOSING                                  CLOSE-WAIT
//!        │ ACK of FIN              │ ACK of FIN                               │ close() / FIN
//!        ▼                         ▼                                          ▼
//!   FIN-WAIT-2 ── FIN / ACK ──► TIME-WAIT ──(TIME_WAIT timer)──► CLOSED ◄── LAST-ACK
//!                                                                 ACK of FIN
//! ```
//!
//! LISTEN isn't a `State` variant: a listening port has no per-connection
//! state. The shell checks "is this port open?" and then calls
//! [`Connection::accept`].

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use packet_parser::{TcpFlags, TcpOption, TcpSegment};

use crate::seq::Seq;
use crate::wire::Segment;

/// The 4-tuple that identifies a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Quad {
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
}

/// MSS to assume when the peer doesn't send the option (RFC 9293).
pub const DEFAULT_MSS: u16 = 536;
/// Our MSS: 1500-byte MTU − 20 (IPv4) − 20 (TCP).
pub const OUR_MSS: u16 = 1460;
/// Receive buffer size. The window field is 16 bits and we don't negotiate
/// window scaling, so 64 KiB − 1 is the largest window we can advertise.
pub const RECV_CAPACITY: usize = u16::MAX as usize;
/// Send buffer size: data written by the app but not yet acknowledged.
pub const SEND_CAPACITY: usize = 64 * 1024;

/// Retransmission timeout before we have any RTT measurement (RFC 6298 §2.1).
pub const INITIAL_RTO: Duration = Duration::from_secs(1);
/// Lower bound for the RTO. RFC 6298 says 1 s; Linux uses 200 ms, and so do we.
pub const MIN_RTO: Duration = Duration::from_millis(200);
pub const MAX_RTO: Duration = Duration::from_secs(60);
/// Consecutive timeouts before we give up on the peer (`TimedOut`).
pub const MAX_RETRANSMISSIONS: u32 = 8;
/// How long TIME-WAIT lingers. Officially 2·MSL (Linux: 60 s); kept short
/// here so demos don't leave connections around for a minute.
pub const TIME_WAIT: Duration = Duration::from_secs(2);
/// Clock granularity term `G` from RFC 6298.
const CLOCK_GRANULARITY: Duration = Duration::from_millis(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    SynReceived,
    Established,
    /// We sent FIN, waiting for its ACK.
    FinWait1,
    /// Our FIN is acknowledged; waiting for the peer's FIN.
    FinWait2,
    /// Both sides sent FIN at the same time; waiting for the ACK of ours.
    Closing,
    /// Both FINs exchanged and acknowledged; lingering in case our last ACK
    /// was lost.
    TimeWait,
    /// Peer sent FIN; we can still send until the app calls `close()`.
    CloseWait,
    /// We sent FIN after the peer's; waiting for its ACK.
    LastAck,
    Closed,
}

/// What [`Connection::on_timeout`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerEvent {
    /// Unacknowledged data (or SYN-ACK/FIN) will be sent again.
    Retransmit { attempt: u32, next_rto: Duration },
    /// Too many retransmissions: the connection is closed with `TimedOut`.
    GaveUp,
    /// TIME-WAIT is over: the connection is closed.
    TimeWaitOver,
}

/// Send sequence space (RFC 9293 §3.3.1).
///
/// ```text
///        una          nxt              max
///   ──────┼────────────┼────────────────┼─────────
///   acked │ in flight  │ (re)send next  │ never sent
/// ```
///
/// `nxt == max` except after a timeout: go-back-N moves `nxt` back to
/// `una` and sends everything again, while `max` still remembers the
/// highest sequence number ever sent, so ACKs up to `max` stay valid.
#[derive(Debug)]
struct SendSpace {
    /// Initial send sequence number (our ISN).
    iss: Seq,
    /// Oldest unacknowledged sequence number.
    una: Seq,
    /// Next sequence number to send.
    nxt: Seq,
    /// One past the highest sequence number sent so far.
    max: Seq,
    /// Peer's advertised receive window.
    wnd: u16,
    /// Largest payload we may put in one segment.
    mss: u16,
}

/// Receive sequence space.
#[derive(Debug)]
struct RecvSpace {
    /// Initial receive sequence number (the peer's ISN).
    irs: Seq,
    /// Next sequence number we expect. This is what we ACK.
    nxt: Seq,
}

/// Smoothed round-trip time and the retransmission timeout derived from it
/// (RFC 6298).
#[derive(Debug)]
struct RttEstimator {
    srtt: Option<Duration>,
    rttvar: Duration,
    rto: Duration,
}

impl RttEstimator {
    fn new() -> Self {
        Self {
            srtt: None,
            rttvar: Duration::ZERO,
            rto: INITIAL_RTO,
        }
    }

    fn sample(&mut self, rtt: Duration) {
        let srtt = match self.srtt {
            None => {
                self.rttvar = rtt / 2;
                rtt
            }
            Some(srtt) => {
                // rttvar = 3/4·rttvar + 1/4·|srtt − rtt|;  srtt = 7/8·srtt + 1/8·rtt
                self.rttvar = (self.rttvar * 3 + srtt.abs_diff(rtt)) / 4;
                (srtt * 7 + rtt) / 8
            }
        };
        self.srtt = Some(srtt);
        self.rto = (srtt + (self.rttvar * 4).max(CLOCK_GRANULARITY)).clamp(MIN_RTO, MAX_RTO);
    }

    /// Exponential backoff after a timeout (RFC 6298 §5.5).
    fn backoff(&mut self) {
        self.rto = (self.rto * 2).min(MAX_RTO);
    }
}

#[derive(Debug)]
pub struct Connection {
    state: State,
    snd: SendSpace,
    rcv: RecvSpace,
    /// Received in order, not yet read by the app.
    incoming: VecDeque<u8>,
    /// Written by the app, not yet acknowledged by the peer.
    /// Invariant once established: `outgoing[0]` has sequence `snd.una`.
    outgoing: VecDeque<u8>,
    /// The app called `close()`: send FIN once `outgoing` is sent.
    fin_requested: bool,
    /// The peer sent FIN: `read` returns EOF once `incoming` is empty.
    peer_fin: bool,
    /// Why the connection died, if it did abnormally (`ConnectionReset`
    /// after a RST, `TimedOut` after too many retransmissions).
    error: Option<io::ErrorKind>,
    /// We owe the peer an ACK (new data, a FIN, or a duplicate to answer).
    needs_ack: bool,
    /// A reset we owe the peer (e.g. for a bogus ACK during the handshake).
    pending_rst: Option<Segment>,
    rtt: RttEstimator,
    /// One segment being timed for an RTT sample: (its end seq, send time).
    rtt_probe: Option<(Seq, Instant)>,
    /// The retransmission deadline, or the end of TIME-WAIT.
    timer: Option<Instant>,
    /// Consecutive timeouts without progress.
    retries: u32,
}

impl Connection {
    /// Passive open: a SYN arrived for a listening port.
    ///
    /// Returns `None` if `syn` isn't a plain SYN. `iss` is our initial
    /// sequence number, passed in so tests are deterministic (production
    /// code uses [`generate_isn`]).
    pub fn accept(syn: &TcpSegment<'_>, iss: Seq) -> Option<Self> {
        let flags = syn.flags();
        if !flags.syn() || flags.ack() || flags.rst() {
            return None;
        }

        // Step 3's options iterator, used for real.
        let peer_mss = syn
            .options()
            .filter_map(Result::ok)
            .find_map(|opt| match opt {
                TcpOption::MaxSegmentSize(mss) => Some(mss),
                _ => None,
            })
            .unwrap_or(DEFAULT_MSS);

        let irs = Seq(syn.sequence_number());
        Some(Self {
            state: State::SynReceived,
            snd: SendSpace {
                iss,
                una: iss,
                nxt: iss, // SYN-ACK not sent yet: poll_transmit sends it
                max: iss,
                wnd: syn.window(),
                mss: peer_mss.min(OUR_MSS),
            },
            rcv: RecvSpace {
                irs,
                nxt: irs + 1, // the SYN uses one sequence number
            },
            incoming: VecDeque::new(),
            outgoing: VecDeque::new(),
            fin_requested: false,
            peer_fin: false,
            error: None,
            needs_ack: false,
            pending_rst: None,
            rtt: RttEstimator::new(),
            rtt_probe: None,
            timer: None,
            retries: 0,
        })
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The largest payload we'll put in one segment: min(peer's MSS, ours).
    pub fn mss(&self) -> u16 {
        self.snd.mss
    }

    /// The current retransmission timeout.
    pub fn rto(&self) -> Duration {
        self.rtt.rto
    }

    // ───────────────────────── application side ─────────────────────────

    /// Copy received data into `buf`, with the semantics of a non-blocking
    /// socket:
    ///
    /// - `Ok(n > 0)`: n bytes read
    /// - `Ok(0)`: end of stream (the peer sent FIN and everything was read)
    /// - `Err(WouldBlock)`: nothing to read yet
    /// - `Err(ConnectionReset | TimedOut)`: the connection died
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(kind) = self.error {
            return Err(kind.into());
        }
        if self.incoming.is_empty() {
            return if self.peer_fin || self.state == State::Closed {
                Ok(0)
            } else {
                Err(io::ErrorKind::WouldBlock.into())
            };
        }

        let window_before = self.recv_window();
        let n = buf.len().min(self.incoming.len());
        for (dst, src) in buf.iter_mut().zip(self.incoming.drain(..n)) {
            *dst = src;
        }
        // If the window had nearly closed, tell the peer it has reopened.
        // Otherwise the peer might wait until it next sends something.
        if window_before < usize::from(self.snd.mss)
            && self.recv_window() >= usize::from(self.snd.mss)
        {
            self.needs_ack = true;
        }
        Ok(n)
    }

    /// Queue data for sending. Returns how many bytes were accepted
    /// (`Ok(0)` if the send buffer is full), or `BrokenPipe` after `close()`.
    pub fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(kind) = self.error {
            return Err(kind.into());
        }
        let open = matches!(
            self.state,
            State::SynReceived | State::Established | State::CloseWait
        );
        if self.fin_requested || !open {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let n = data.len().min(self.send_space());
        self.outgoing.extend(&data[..n]);
        Ok(n)
    }

    /// Free space in the send buffer.
    pub fn send_space(&self) -> usize {
        SEND_CAPACITY - self.outgoing.len()
    }

    /// Bytes waiting to be read.
    pub fn readable(&self) -> usize {
        self.incoming.len()
    }

    /// Stop sending: a FIN goes out after all queued data. Reading still
    /// works until the peer closes too (a "half-close", like `shutdown(SHUT_WR)`).
    pub fn close(&mut self) {
        if matches!(
            self.state,
            State::SynReceived | State::Established | State::CloseWait
        ) {
            self.fin_requested = true;
        }
    }

    // ───────────────────────── network side ─────────────────────────

    /// Process one incoming segment for this connection, received at `now`.
    pub fn on_segment(&mut self, seg: &TcpSegment<'_>, now: Instant) {
        let flags = seg.flags();
        if flags.rst() {
            // RFC 5961 §3: accept a reset only if its sequence number is
            // exactly the next one we expect. An off-path attacker would
            // have to guess all 32 bits.
            if Seq(seg.sequence_number()) == self.rcv.nxt {
                self.set_state(State::Closed, now);
                self.error = Some(io::ErrorKind::ConnectionReset);
            }
            return;
        }

        match self.state {
            State::Closed => return,
            State::SynReceived => {
                self.on_segment_syn_received(seg, now);
                if self.state != State::Established {
                    return;
                }
                // The handshake's final ACK may already carry data: fall
                // through and process it like any established segment.
            }
            _ => {}
        }

        let seq = Seq(seg.sequence_number());
        let payload = seg.payload();
        let seg_len = payload.len() as u32 + u32::from(flags.fin());

        // 1. Is any of this segment inside our receive window?
        if !self.acceptable(seq, seg_len) {
            // Old duplicate or far outside the window: re-ACK so the peer
            // learns where we are, then drop it.
            self.needs_ack = true;
            return;
        }

        // 2. The ACK field: what of *our* data has the peer received?
        if !flags.ack() {
            return; // every synchronized segment must carry ACK
        }
        self.on_ack(Seq(seg.acknowledgment_number()), seg.window(), now);

        // 3. Payload. We only accept data that starts at (or before)
        // rcv.nxt. Out-of-order segments are dropped and we re-ACK; the
        // peer will retransmit. (Real stacks keep them for later.)
        if seq.after(self.rcv.nxt) {
            self.needs_ack = true;
            return;
        }
        let already_have = (self.rcv.nxt - seq) as usize;
        let mut fin_reachable = true;
        if payload.len() > already_have {
            // Trim the part we already have (overlapping retransmission),
            // and anything beyond our buffer space.
            let new = &payload[already_have..];
            let take = new.len().min(self.recv_window());
            self.incoming.extend(&new[..take]);
            self.rcv.nxt += take as u32;
            self.needs_ack = true;
            fin_reachable = take == new.len();
        }

        // 4. FIN: only once every byte before it has been received.
        if flags.fin() && fin_reachable && !self.peer_fin {
            self.rcv.nxt += 1;
            self.peer_fin = true;
            self.needs_ack = true;
            let next = match self.state {
                State::Established => State::CloseWait,
                State::FinWait1 => State::Closing, // simultaneous close
                State::FinWait2 => State::TimeWait,
                other => other,
            };
            self.set_state(next, now);
        }
    }

    fn on_segment_syn_received(&mut self, seg: &TcpSegment<'_>, now: Instant) {
        let flags = seg.flags();
        if flags.syn() && !flags.ack() {
            // The peer retransmitted its SYN, so our SYN-ACK was probably
            // lost. Rewind so poll_transmit sends it again.
            if Seq(seg.sequence_number()) == self.rcv.irs {
                self.snd.nxt = self.snd.iss;
                self.rtt_probe = None; // Karn: no RTT sample from a resend
            }
            return;
        }
        if !flags.ack() {
            return;
        }

        let ack = Seq(seg.acknowledgment_number());
        if self.snd.max == self.snd.iss + 1 && ack == self.snd.max {
            // The peer acknowledged our SYN. Handshake complete.
            self.snd.una = ack;
            self.snd.nxt = ack;
            self.snd.wnd = seg.window();
            self.ack_advanced(ack, now);
            self.set_state(State::Established, now);
        } else {
            // RFC 9293 §3.10.7.4: an unacceptable ACK in SYN-RECEIVED is
            // answered with <SEQ=SEG.ACK><CTL=RST>.
            self.pending_rst = Some(Segment {
                seq: ack,
                ack: Seq(0),
                flags: TcpFlags::RST,
                window: 0,
                mss: None,
                payload: Vec::new(),
            });
        }
    }

    /// RFC 9293 §3.10.7.4 segment acceptability test.
    fn acceptable(&self, seq: Seq, seg_len: u32) -> bool {
        let wnd = self.recv_window() as u32;
        let nxt = self.rcv.nxt;
        match (seg_len, wnd) {
            (0, 0) => seq == nxt,
            (0, _) => seq.in_window(nxt, wnd),
            (_, 0) => false,
            // Either the first or the last byte must be in the window.
            (_, _) => seq.in_window(nxt, wnd) || (seq + (seg_len - 1)).in_window(nxt, wnd),
        }
    }

    /// Process the ACK number and window of an acceptable segment.
    fn on_ack(&mut self, ack: Seq, window: u16, now: Instant) {
        if ack.after(self.snd.max) {
            // Acknowledges something we never sent.
            self.needs_ack = true;
            return;
        }
        if self.snd.nxt.before(ack) {
            // After a go-back-N rewind, the peer may already have the
            // segments we were about to resend. Skip ahead.
            self.snd.nxt = ack;
        }
        if self.snd.una.before(ack) {
            let fin_acked =
                self.fin_sent() && (ack - self.snd.una) as usize == self.outgoing.len() + 1;
            let data_acked = ((ack - self.snd.una) as usize).min(self.outgoing.len());
            self.outgoing.drain(..data_acked);
            self.snd.una = ack;
            self.ack_advanced(ack, now);

            if fin_acked {
                let next = match self.state {
                    State::FinWait1 => State::FinWait2,
                    State::Closing => State::TimeWait,
                    State::LastAck => State::Closed,
                    other => other,
                };
                self.set_state(next, now);
            }
        }
        // Simplification: RFC 9293 only takes the window from segments that
        // are newer than the last update (SND.WL1/WL2).
        self.snd.wnd = window;
    }

    /// Bookkeeping when `snd.una` moves forward: RTT sample, timer restart.
    fn ack_advanced(&mut self, ack: Seq, now: Instant) {
        self.retries = 0;
        if let Some((end, sent_at)) = self.rtt_probe
            && end.before_or_eq(ack)
        {
            self.rtt.sample(now.saturating_duration_since(sent_at));
            self.rtt_probe = None;
        }
        // RFC 6298 §5.2/5.3: stop the timer when everything is acknowledged,
        // otherwise restart it for the remaining data.
        self.timer = (self.snd.una != self.snd.max).then(|| now + self.rtt.rto);
    }

    /// All state changes go through here, so timers that depend on the
    /// state are set in one place.
    fn set_state(&mut self, next: State, now: Instant) {
        if next == self.state {
            return;
        }
        self.state = next;
        match next {
            State::TimeWait => self.timer = Some(now + TIME_WAIT),
            State::Closed => self.timer = None,
            _ => {}
        }
    }

    /// Our FIN has been sent (at least once). Its sequence number is
    /// `snd.una + outgoing.len()`.
    fn fin_sent(&self) -> bool {
        matches!(
            self.state,
            State::FinWait1 | State::Closing | State::LastAck
        )
    }

    fn recv_window(&self) -> usize {
        RECV_CAPACITY - self.incoming.len()
    }

    // ───────────────────────── timers ─────────────────────────

    /// When `on_timeout` should be called next, if ever.
    pub fn poll_timeout(&self) -> Option<Instant> {
        self.timer
    }

    /// Handle an expired timer: retransmit, give up, or end TIME-WAIT.
    /// Returns what happened, for logging.
    pub fn on_timeout(&mut self, now: Instant) -> Option<TimerEvent> {
        match self.timer {
            Some(deadline) if deadline <= now => self.timer = None,
            _ => return None,
        }
        if self.state == State::TimeWait {
            self.set_state(State::Closed, now);
            return Some(TimerEvent::TimeWaitOver);
        }
        if self.snd.una == self.snd.max {
            return None; // nothing outstanding
        }
        if self.retries >= MAX_RETRANSMISSIONS {
            self.set_state(State::Closed, now);
            self.error = Some(io::ErrorKind::TimedOut);
            return Some(TimerEvent::GaveUp);
        }
        self.retries += 1;
        self.rtt.backoff();
        self.rtt_probe = None; // Karn's algorithm: never time a resent segment
        // Go-back-N: resend everything from the oldest unacknowledged byte.
        // `poll_transmit` regenerates the segments (SYN-ACK, data, FIN)
        // from the buffers; nothing else needs to be remembered.
        self.snd.nxt = self.snd.una;
        Some(TimerEvent::Retransmit {
            attempt: self.retries,
            next_rto: self.rtt.rto,
        })
    }

    // ───────────────────────── transmit ─────────────────────────

    /// The next segment to send at `now`, if any. Call repeatedly until
    /// `None`.
    ///
    /// What to send is computed from the connection state rather than
    /// queued as events. Retransmission (after `on_timeout`, or a lost
    /// SYN-ACK) works by rewinding `snd.nxt` and letting this regenerate
    /// the segments.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Segment> {
        let seg = self.next_segment()?;
        if seg.seq_len() > 0 {
            let end = seg.seq + seg.seq_len();
            if self.snd.max.before(end) {
                // New data: time it if nothing else is being timed.
                if self.rtt_probe.is_none() && self.retries == 0 {
                    self.rtt_probe = Some((end, now));
                }
                self.snd.max = end;
            }
            if self.timer.is_none() {
                self.timer = Some(now + self.rtt.rto);
            }
        }
        Some(seg)
    }

    fn next_segment(&mut self) -> Option<Segment> {
        if let Some(rst) = self.pending_rst.take() {
            return Some(rst);
        }
        match self.state {
            State::SynReceived if self.snd.nxt == self.snd.iss => {
                self.snd.nxt = self.snd.iss + 1;
                let mut syn_ack = self.segment(TcpFlags::SYN | TcpFlags::ACK, self.snd.iss);
                syn_ack.mss = Some(OUR_MSS);
                return Some(syn_ack);
            }
            State::Established
            | State::CloseWait
            | State::FinWait1
            | State::Closing
            | State::LastAck => {
                if let Some(seg) = self.transmit_data_or_fin() {
                    return Some(seg);
                }
            }
            _ => {}
        }
        if self.needs_ack {
            self.needs_ack = false;
            return Some(self.segment(TcpFlags::ACK, self.snd.nxt));
        }
        None
    }

    fn transmit_data_or_fin(&mut self) -> Option<Segment> {
        let in_flight = self.snd.nxt - self.snd.una;
        let sent = (in_flight as usize).min(self.outgoing.len());
        let unsent = self.outgoing.len() - sent;
        let window_room = u32::from(self.snd.wnd).saturating_sub(in_flight) as usize;

        let n = unsent.min(window_room).min(usize::from(self.snd.mss));
        if n > 0 {
            let payload: Vec<u8> = self.outgoing.range(sent..sent + n).copied().collect();
            // PSH: "this is all I have for now, deliver it to the app".
            let mut flags = TcpFlags::ACK;
            if sent + n == self.outgoing.len() {
                flags = flags | TcpFlags::PSH;
            }
            let mut seg = self.segment(flags, self.snd.nxt);
            seg.payload = payload;
            self.snd.nxt += n as u32;
            self.needs_ack = false; // every segment carries the ACK
            return Some(seg);
        }

        // FIN goes out once all data is sent and the FIN itself isn't
        // already counted in `snd.nxt`. After a rewind this resends it.
        if self.fin_requested && in_flight as usize == self.outgoing.len() {
            let seg = self.segment(TcpFlags::FIN | TcpFlags::ACK, self.snd.nxt);
            self.snd.nxt += 1; // FIN uses a sequence number
            self.needs_ack = false;
            self.state = match self.state {
                State::Established => State::FinWait1,
                State::CloseWait => State::LastAck,
                other => other,
            };
            return Some(seg);
        }
        None
    }

    fn segment(&self, flags: TcpFlags, seq: Seq) -> Segment {
        Segment {
            seq,
            ack: self.rcv.nxt,
            flags,
            window: self.recv_window() as u16,
            mss: None,
            payload: Vec::new(),
        }
    }
}

/// The reply to a segment that matches no connection and no listening port
/// (RFC 9293 §3.10.7.1, "CLOSED" state). This makes `connect()` to a closed
/// port fail fast with "Connection refused" instead of timing out.
pub fn reset_for(seg: &TcpSegment<'_>) -> Option<Segment> {
    let flags = seg.flags();
    if flags.rst() {
        return None; // never answer a reset with a reset
    }
    let rst = if flags.ack() {
        Segment {
            seq: Seq(seg.acknowledgment_number()),
            ack: Seq(0),
            flags: TcpFlags::RST,
            window: 0,
            mss: None,
            payload: Vec::new(),
        }
    } else {
        let len = seg.payload().len() as u32 + u32::from(flags.syn()) + u32::from(flags.fin());
        Segment {
            seq: Seq(0),
            ack: Seq(seg.sequence_number()) + len,
            flags: TcpFlags::RST | TcpFlags::ACK,
            window: 0,
            mss: None,
            payload: Vec::new(),
        }
    };
    Some(rst)
}

/// A hard-to-guess initial sequence number.
///
/// RFC 6528 recommends `timer + hash(4-tuple, secret)`. We hash the current
/// time with std's randomly keyed SipHash, which needs no extra crate and
/// is unpredictable enough for a learning stack.
pub fn generate_isn() -> Seq {
    Seq(RandomState::new().hash_one(Instant::now()) as u32)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::Ipv4Addr;
    use std::sync::LazyLock;

    use packet_parser::Ipv4Packet;

    use super::*;
    use crate::wire::build_packet;

    pub const LOCAL: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 9000);
    pub const REMOTE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 40000);
    pub const ISS: Seq = Seq(5000);
    pub const IRS: Seq = Seq(u32::MAX - 1); // the peer's ISN wraps right away
    const ACK: TcpFlags = TcpFlags::ACK;

    /// A fixed "start of time" for the tests. `LazyLock` initialises a
    /// static on first use; `Instant` has no const constructor.
    static T0: LazyLock<Instant> = LazyLock::new(Instant::now);

    pub fn now() -> Instant {
        *T0
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    const FIN_ACK: TcpFlags = TcpFlags(TcpFlags::FIN.0 | TcpFlags::ACK.0);

    /// Bytes of a segment the *peer* sends to us, with a given window.
    pub fn peer_win(seq: Seq, ack: Seq, flags: TcpFlags, payload: &[u8], window: u16) -> Vec<u8> {
        let seg = Segment {
            seq,
            ack,
            flags,
            window,
            mss: flags.syn().then_some(1400),
            payload: payload.to_vec(),
        };
        build_packet(REMOTE, LOCAL, &seg)
    }

    /// Bytes of a segment the *peer* sends to us.
    pub fn peer(seq: Seq, ack: Seq, flags: TcpFlags, payload: &[u8]) -> Vec<u8> {
        peer_win(seq, ack, flags, payload, 64240)
    }

    /// Parse bytes produced by [`peer`]. The returned view borrows `bytes`.
    pub fn tcp(bytes: &[u8]) -> TcpSegment<'_> {
        TcpSegment::parse(Ipv4Packet::parse(bytes).unwrap().payload()).unwrap()
    }

    pub fn drain(conn: &mut Connection) -> Vec<Segment> {
        drain_at(conn, now())
    }

    pub fn drain_at(conn: &mut Connection, t: Instant) -> Vec<Segment> {
        std::iter::from_fn(|| conn.poll_transmit(t)).collect()
    }

    /// A connection that has completed the handshake.
    pub fn established() -> Connection {
        let mut conn =
            Connection::accept(&tcp(&peer(IRS, Seq(0), TcpFlags::SYN, b"")), ISS).unwrap();
        drain(&mut conn);
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"")), now());
        assert_eq!(conn.state(), State::Established);
        conn
    }

    fn read_all(conn: &mut Connection) -> Vec<u8> {
        let mut buf = vec![0; 100_000];
        let n = conn.read(&mut buf).unwrap();
        buf.truncate(n);
        buf
    }

    // ── handshake (step 5b) ──

    #[test]
    fn three_way_handshake() {
        let syn = peer(IRS, Seq(0), TcpFlags::SYN, b"");
        let mut conn = Connection::accept(&tcp(&syn), ISS).unwrap();
        assert_eq!(conn.state(), State::SynReceived);
        assert_eq!(conn.snd.mss, 1400, "peer's MSS option is honoured");

        let out = drain(&mut conn);
        assert_eq!(out.len(), 1);
        let syn_ack = &out[0];
        assert_eq!(syn_ack.flags, TcpFlags::SYN | TcpFlags::ACK);
        assert_eq!(syn_ack.seq, ISS);
        assert_eq!(syn_ack.ack, IRS + 1);
        assert_eq!(syn_ack.ack, Seq(u32::MAX), "IRS + 1, no wrap yet");
        assert_eq!(syn_ack.mss, Some(OUR_MSS));

        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"")), now());
        assert_eq!(conn.state(), State::Established);
        assert!(
            drain(&mut conn).is_empty(),
            "nothing to send after the final ACK"
        );
    }

    #[test]
    fn accept_only_takes_plain_syns() {
        for flags in [ACK, TcpFlags::SYN | ACK, TcpFlags::SYN | TcpFlags::RST] {
            assert!(Connection::accept(&tcp(&peer(IRS, Seq(0), flags, b"")), ISS).is_none());
        }
    }

    #[test]
    fn retransmitted_syn_gets_syn_ack_again() {
        let syn = peer(IRS, Seq(0), TcpFlags::SYN, b"");
        let mut conn = Connection::accept(&tcp(&syn), ISS).unwrap();
        let first = drain(&mut conn);

        conn.on_segment(&tcp(&syn), now()); // our SYN-ACK was "lost"
        assert_eq!(drain(&mut conn), first);
        assert_eq!(conn.state(), State::SynReceived);
    }

    #[test]
    fn bad_ack_during_handshake_is_reset() {
        let mut conn =
            Connection::accept(&tcp(&peer(IRS, Seq(0), TcpFlags::SYN, b"")), ISS).unwrap();
        drain(&mut conn);
        conn.on_segment(&tcp(&peer(IRS + 1, Seq(1234), ACK, b"")), now());

        let out = drain(&mut conn);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].flags, out[0].seq), (TcpFlags::RST, Seq(1234)));
        assert_eq!(conn.state(), State::SynReceived);
    }

    #[test]
    fn rst_must_match_rcv_nxt_exactly() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 2, Seq(0), TcpFlags::RST, b"")), now());
        assert_eq!(conn.state(), State::Established, "off-by-one RST ignored");
        conn.on_segment(&tcp(&peer(IRS + 1, Seq(0), TcpFlags::RST, b"")), now());
        assert_eq!(conn.state(), State::Closed);
        let err = conn.read(&mut [0; 8]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
    }

    #[test]
    fn closed_port_replies() {
        // SYN to a closed port → RST+ACK acknowledging the SYN
        let rst = reset_for(&tcp(&peer(Seq(100), Seq(0), TcpFlags::SYN, b""))).unwrap();
        assert_eq!(rst.flags, TcpFlags::RST | ACK);
        assert_eq!((rst.seq, rst.ack), (Seq(0), Seq(101)));

        // stray ACK → RST with seq = their ack
        let rst = reset_for(&tcp(&peer(Seq(100), Seq(777), ACK, b"hi"))).unwrap();
        assert_eq!((rst.flags, rst.seq), (TcpFlags::RST, Seq(777)));

        // never reply to a RST
        assert!(reset_for(&tcp(&peer(Seq(100), Seq(0), TcpFlags::RST, b""))).is_none());
    }

    // ── receiving data (step 5c) ──

    #[test]
    fn receives_data_across_the_wrap_point_and_acks_it() {
        let mut conn = established();
        assert_eq!(
            conn.read(&mut [0; 8]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        // IRS + 1 = u32::MAX, so "hello" occupies MAX, 0, 1, 2, 3.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"hello")), now());
        let out = drain(&mut conn);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ack, Seq(4), "ack wrapped past zero");
        assert_eq!(out[0].window as usize, RECV_CAPACITY - 5);

        assert_eq!(read_all(&mut conn), b"hello");
    }

    #[test]
    fn duplicates_and_gaps_are_acked_but_not_delivered() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"abc")), now());
        drain(&mut conn);

        // exact duplicate
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"abc")), now());
        // segment after a gap (bytes IRS+4..IRS+6 are missing)
        conn.on_segment(&tcp(&peer(IRS + 7, ISS + 1, ACK, b"xyz")), now());

        let out = drain(&mut conn);
        assert_eq!(out.len(), 1, "one ACK answers both");
        assert_eq!(out[0].ack, IRS + 4, "still expecting byte IRS+4");
        assert_eq!(read_all(&mut conn), b"abc");
    }

    #[test]
    fn overlapping_retransmission_is_trimmed() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, ACK, b"abc")), now());
        conn.on_segment(&tcp(&peer(IRS + 2, ISS + 1, ACK, b"bcdef")), now());
        assert_eq!(read_all(&mut conn), b"abcdef");
    }

    // ── sending data (step 5c) ──

    #[test]
    fn sends_mss_sized_segments_and_drains_on_ack() {
        let mut conn = established(); // peer MSS 1400
        let data: Vec<u8> = (0..4000u32).map(|i| i as u8).collect();
        assert_eq!(conn.write(&data).unwrap(), 4000);

        let out = drain(&mut conn);
        let sizes: Vec<usize> = out.iter().map(|s| s.payload.len()).collect();
        assert_eq!(sizes, [1400, 1400, 1200]);
        assert_eq!(out[0].seq, ISS + 1);
        assert_eq!(out[2].seq, ISS + 2801);
        assert!(!out[0].flags.psh() && out[2].flags.psh(), "PSH on the last");
        let sent: Vec<u8> = out.iter().flat_map(|s| s.payload.clone()).collect();
        assert_eq!(sent, data);

        // The peer acknowledges the first two segments.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 2801, ACK, b"")), now());
        assert_eq!(conn.outgoing.len(), 1200);
        assert_eq!(conn.snd.una, ISS + 2801);
        assert!(drain(&mut conn).is_empty(), "nothing new to send");
    }

    #[test]
    fn never_sends_more_than_the_peer_window() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer_win(IRS + 1, ISS + 1, ACK, b"", 1000)), now());
        conn.write(&[7; 3000]).unwrap();
        let out = drain(&mut conn);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].payload.len(), 1000);

        // Window opens after the peer reads: the rest flows.
        conn.on_segment(&tcp(&peer_win(IRS + 1, ISS + 1001, ACK, b"", 5000)), now());
        let sizes: Vec<usize> = drain(&mut conn).iter().map(|s| s.payload.len()).collect();
        assert_eq!(sizes, [1400, 600]);
    }

    #[test]
    fn send_buffer_is_bounded() {
        let mut conn = established();
        assert_eq!(
            conn.write(&vec![0; SEND_CAPACITY + 10]).unwrap(),
            SEND_CAPACITY
        );
        assert_eq!(conn.write(b"more").unwrap(), 0, "full: caller must wait");
    }

    // ── closing (step 5c) ──

    #[test]
    fn passive_close_peer_first() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, FIN_ACK, b"bye")), now());
        assert_eq!(conn.state(), State::CloseWait);
        let out = drain(&mut conn);
        assert_eq!(out[0].ack, IRS + 5, "3 bytes + FIN acknowledged");

        assert_eq!(read_all(&mut conn), b"bye");
        assert_eq!(conn.read(&mut [0; 8]).unwrap(), 0, "EOF after the data");

        conn.write(b"ok").unwrap(); // half-closed: we can still send
        conn.close();
        let out = drain(&mut conn);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].payload, b"ok");
        assert_eq!((out[1].flags, out[1].seq), (FIN_ACK, ISS + 3));
        assert_eq!(conn.state(), State::LastAck);
        assert_eq!(
            conn.write(b"x").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );

        conn.on_segment(&tcp(&peer(IRS + 5, ISS + 4, ACK, b"")), now());
        assert_eq!(conn.state(), State::Closed);
    }

    #[test]
    fn active_close_we_go_first() {
        let mut conn = established();
        conn.write(b"data").unwrap();
        conn.close();
        let out = drain(&mut conn);
        assert_eq!(out.len(), 2, "data, then FIN");
        assert_eq!((out[1].flags, out[1].seq), (FIN_ACK, ISS + 5));
        assert_eq!(conn.state(), State::FinWait1);

        // ACK of data only: still waiting for the FIN's ACK.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 5, ACK, b"")), now());
        assert_eq!(conn.state(), State::FinWait1);
        // ACK of FIN.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 6, ACK, b"")), now());
        assert_eq!(conn.state(), State::FinWait2);
        // Peer's FIN.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 6, FIN_ACK, b"")), now());
        assert_eq!(conn.state(), State::TimeWait);
        let out = drain(&mut conn);
        assert_eq!((out[0].flags, out[0].ack), (ACK, IRS + 2));
    }

    #[test]
    fn simultaneous_close() {
        let mut conn = established();
        conn.close();
        drain(&mut conn);
        assert_eq!(conn.state(), State::FinWait1);

        // Their FIN crosses ours: it does not acknowledge our FIN yet.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, FIN_ACK, b"")), now());
        assert_eq!(conn.state(), State::Closing);
        conn.on_segment(&tcp(&peer(IRS + 2, ISS + 2, ACK, b"")), now());
        assert_eq!(conn.state(), State::TimeWait);
    }

    #[test]
    fn retransmitted_fin_is_re_acked() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, FIN_ACK, b"")), now());
        drain(&mut conn);
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, FIN_ACK, b"")), now()); // our ACK was lost
        let out = drain(&mut conn);
        assert_eq!((out.len(), out[0].ack), (1, IRS + 2));
        assert_eq!(conn.state(), State::CloseWait);
    }

    // ── timers and retransmission (step 5d) ──

    #[test]
    fn rtt_estimator_follows_rfc6298() {
        let mut rtt = RttEstimator::new();
        assert_eq!(rtt.rto, INITIAL_RTO);
        rtt.sample(ms(100)); // first sample: srtt = R, rttvar = R/2
        assert_eq!(rtt.rto, ms(100) + ms(50) * 4);
        rtt.sample(ms(200)); // rttvar = (3·50 + 100)/4, srtt = (7·100 + 200)/8
        assert_eq!(rtt.rto, Duration::from_micros(112_500 + 4 * 62_500));
        rtt.backoff();
        assert_eq!(rtt.rto, Duration::from_micros(2 * 362_500));
        rtt.sample(Duration::ZERO);
        assert!(rtt.rto >= MIN_RTO, "clamped to the minimum");
    }

    #[test]
    fn lost_segments_are_resent_after_the_rto() {
        let mut conn = established();
        let t0 = now();
        conn.write(&[1; 3000]).unwrap();
        let first = drain_at(&mut conn, t0);
        assert_eq!(first.len(), 3);
        assert_eq!(conn.poll_timeout(), Some(t0 + conn.rto()));

        // Only the first segment arrives; its ACK restarts the timer.
        let t1 = t0 + ms(10);
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1401, ACK, b"")), t1);
        let deadline = t1 + conn.rto();
        assert_eq!(conn.poll_timeout(), Some(deadline));

        conn.on_timeout(deadline - ms(1));
        assert!(drain_at(&mut conn, deadline).is_empty(), "too early");

        let rto_before = conn.rto();
        conn.on_timeout(deadline);
        let resent = drain_at(&mut conn, deadline);
        assert_eq!(
            resent,
            first[1..],
            "the two unacknowledged segments, byte for byte"
        );
        assert_eq!(conn.rto(), rto_before * 2, "exponential backoff");
        assert_eq!(conn.poll_timeout(), Some(deadline + conn.rto()));

        // Everything acknowledged: the timer stops.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 3001, ACK, b"")), deadline + ms(5));
        assert_eq!(conn.poll_timeout(), None);
    }

    #[test]
    fn ack_of_pre_timeout_data_skips_the_resend() {
        let mut conn = established();
        conn.write(&[1; 3000]).unwrap();
        drain(&mut conn);
        let t = conn.poll_timeout().unwrap();
        conn.on_timeout(t); // rewinds snd.nxt to snd.una

        // The original segments did arrive; only the ACK was slow.
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 3001, ACK, b"")), t);
        assert!(drain_at(&mut conn, t).is_empty(), "nothing left to resend");
        assert_eq!(conn.poll_timeout(), None);
    }

    #[test]
    fn syn_ack_is_retried_with_backoff_then_gives_up() {
        let syn = peer(IRS, Seq(0), TcpFlags::SYN, b"");
        let mut conn = Connection::accept(&tcp(&syn), ISS).unwrap();
        let mut t = now();
        let syn_ack = drain_at(&mut conn, t);

        let mut gaps = Vec::new();
        for attempt in 1..=MAX_RETRANSMISSIONS {
            let next = conn.poll_timeout().unwrap();
            gaps.push((next - t).as_secs());
            t = next;
            assert!(matches!(
                conn.on_timeout(t),
                Some(TimerEvent::Retransmit { attempt: a, .. }) if a == attempt
            ));
            assert_eq!(drain_at(&mut conn, t), syn_ack);
        }
        assert_eq!(
            gaps,
            [1, 2, 4, 8, 16, 32, 60, 60],
            "doubling, capped at MAX_RTO"
        );

        let last = conn.poll_timeout().unwrap();
        assert_eq!(conn.on_timeout(last), Some(TimerEvent::GaveUp));
        assert_eq!(conn.state(), State::Closed);
        assert_eq!(
            conn.read(&mut [0; 4]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn lost_fin_is_resent() {
        let mut conn = established();
        conn.close();
        let fin = drain(&mut conn);
        conn.on_timeout(conn.poll_timeout().unwrap());
        assert_eq!(drain(&mut conn), fin);
        assert_eq!(conn.state(), State::FinWait1);
    }

    #[test]
    fn time_wait_ends_after_its_timer() {
        let mut conn = established();
        conn.close();
        drain(&mut conn);
        let t = now() + ms(50);
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 2, FIN_ACK, b"")), t);
        assert_eq!(conn.state(), State::TimeWait);
        assert_eq!(conn.poll_timeout(), Some(t + TIME_WAIT));

        assert_eq!(
            conn.on_timeout(t + TIME_WAIT),
            Some(TimerEvent::TimeWaitOver)
        );
        assert_eq!(conn.state(), State::Closed);
        assert_eq!(
            conn.read(&mut [0; 4]).unwrap(),
            0,
            "clean close is EOF, not an error"
        );
    }
}
