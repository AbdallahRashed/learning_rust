//! The TCP state machine (RFC 9293), written **sans-IO**.
//!
//! `Connection` never reads or writes a device. The caller feeds it parsed
//! segments ([`Connection::on_segment`]) and asks it what to send
//! ([`Connection::poll_transmit`]). So the whole protocol can be unit-tested
//! with plain function calls: no root, no TUN, no timing flakiness.
//!
//! ```text
//!            ┌──────────── I/O shell (bin/tcp_echo.rs) ────────────┐
//!  tun.recv ─► parse ─► conn.on_segment(&seg)                        │
//!            │          conn.poll_transmit() ─► build_packet ─► tun.send
//!            └─────────────────────────────────────────────────────┘
//! ```
//!
//! This step covers the passive open (the server side of the 3-way
//! handshake):
//!
//! ```text
//!  (LISTEN)  ◄── SYN seq=x ─────────────  client
//!  SYN-RCVD  ─── SYN+ACK seq=y ack=x+1 ─►
//!  ESTAB     ◄── ACK ack=y+1 ───────────
//! ```
//!
//! LISTEN isn't a `State` variant: a listening port has no per-connection
//! state. The shell checks "is this port open?" and then calls
//! [`Connection::accept`].

use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddrV4;
use std::time::Instant;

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
/// The receive window we advertise.
const RECV_WINDOW: u16 = u16::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    SynReceived,
    Established,
    Closed,
}

/// Send sequence space (RFC 9293 §3.3.1).
///
/// ```text
///        una          nxt
///   ──────┼────────────┼──────────────
///   acked │ in flight  │ not yet sent
/// ```
#[derive(Debug)]
struct SendSpace {
    /// Initial send sequence number (our ISN).
    iss: Seq,
    /// Oldest unacknowledged sequence number.
    una: Seq,
    /// Next sequence number to send.
    nxt: Seq,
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

#[derive(Debug)]
pub struct Connection {
    state: State,
    snd: SendSpace,
    rcv: RecvSpace,
    /// A reset we owe the peer (e.g. for a bogus ACK during the handshake).
    pending_rst: Option<Segment>,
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
                wnd: syn.window(),
                mss: peer_mss.min(OUR_MSS),
            },
            rcv: RecvSpace {
                irs,
                nxt: irs + 1, // the SYN uses one sequence number
            },
            pending_rst: None,
        })
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The largest payload we'll put in one segment: min(peer's MSS, ours).
    pub fn mss(&self) -> u16 {
        self.snd.mss
    }

    /// Process one incoming segment for this connection.
    pub fn on_segment(&mut self, seg: &TcpSegment<'_>) {
        let flags = seg.flags();
        if flags.rst() {
            // RFC 5961 §3: accept a reset only if its sequence number is
            // exactly the next one we expect. An off-path attacker would
            // have to guess all 32 bits.
            if Seq(seg.sequence_number()) == self.rcv.nxt {
                self.state = State::Closed;
            }
            return;
        }

        match self.state {
            State::SynReceived => self.on_segment_syn_received(seg),
            State::Established => {
                // Data and FIN handling arrive in step 5c.
            }
            State::Closed => {}
        }
    }

    fn on_segment_syn_received(&mut self, seg: &TcpSegment<'_>) {
        let flags = seg.flags();
        if flags.syn() && !flags.ack() {
            // The peer retransmitted its SYN, so our SYN-ACK was probably
            // lost. Rewind so poll_transmit sends it again.
            if Seq(seg.sequence_number()) == self.rcv.irs {
                self.snd.nxt = self.snd.iss;
            }
            return;
        }
        if !flags.ack() {
            return;
        }

        let ack = Seq(seg.acknowledgment_number());
        if self.snd.nxt == self.snd.iss + 1 && ack == self.snd.nxt {
            // The peer acknowledged our SYN. Handshake complete.
            self.snd.una = ack;
            self.snd.wnd = seg.window();
            self.state = State::Established;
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

    /// The next segment to send, if any. Call repeatedly until `None`.
    ///
    /// What to send is computed from the connection state rather than
    /// queued as events. A lost SYN-ACK is resent just by rewinding
    /// `snd.nxt` (see `on_segment_syn_received`).
    pub fn poll_transmit(&mut self) -> Option<Segment> {
        if let Some(rst) = self.pending_rst.take() {
            return Some(rst);
        }
        if self.state == State::SynReceived && self.snd.nxt == self.snd.iss {
            self.snd.nxt = self.snd.iss + 1;
            let mut syn_ack = self.segment(TcpFlags::SYN | TcpFlags::ACK, self.snd.iss);
            syn_ack.mss = Some(OUR_MSS);
            return Some(syn_ack);
        }
        None
    }

    fn segment(&self, flags: TcpFlags, seq: Seq) -> Segment {
        Segment {
            seq,
            ack: self.rcv.nxt,
            flags,
            window: RECV_WINDOW,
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

    use packet_parser::Ipv4Packet;

    use super::*;
    use crate::wire::build_packet;

    pub const LOCAL: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 9000);
    pub const REMOTE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 40000);
    pub const ISS: Seq = Seq(5000);
    pub const IRS: Seq = Seq(u32::MAX - 1); // the peer's ISN wraps right away

    /// Bytes of a segment the *peer* sends to us.
    pub fn peer(seq: Seq, ack: Seq, flags: TcpFlags, payload: &[u8]) -> Vec<u8> {
        let seg = Segment {
            seq,
            ack,
            flags,
            window: 64240,
            mss: flags.syn().then_some(1400),
            payload: payload.to_vec(),
        };
        build_packet(REMOTE, LOCAL, &seg)
    }

    /// Parse bytes produced by [`peer`]. The returned view borrows `bytes`.
    pub fn tcp(bytes: &[u8]) -> TcpSegment<'_> {
        TcpSegment::parse(Ipv4Packet::parse(bytes).unwrap().payload()).unwrap()
    }

    pub fn drain(conn: &mut Connection) -> Vec<Segment> {
        std::iter::from_fn(|| conn.poll_transmit()).collect()
    }

    /// A connection that has completed the handshake.
    pub fn established() -> Connection {
        let mut conn =
            Connection::accept(&tcp(&peer(IRS, Seq(0), TcpFlags::SYN, b"")), ISS).unwrap();
        drain(&mut conn);
        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, TcpFlags::ACK, b"")));
        assert_eq!(conn.state(), State::Established);
        conn
    }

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

        conn.on_segment(&tcp(&peer(IRS + 1, ISS + 1, TcpFlags::ACK, b"")));
        assert_eq!(conn.state(), State::Established);
        assert!(
            drain(&mut conn).is_empty(),
            "nothing to send after the final ACK"
        );
    }

    #[test]
    fn accept_only_takes_plain_syns() {
        for flags in [
            TcpFlags::ACK,
            TcpFlags::SYN | TcpFlags::ACK,
            TcpFlags::SYN | TcpFlags::RST,
        ] {
            assert!(Connection::accept(&tcp(&peer(IRS, Seq(0), flags, b"")), ISS).is_none());
        }
    }

    #[test]
    fn retransmitted_syn_gets_syn_ack_again() {
        let syn = peer(IRS, Seq(0), TcpFlags::SYN, b"");
        let mut conn = Connection::accept(&tcp(&syn), ISS).unwrap();
        let first = drain(&mut conn);

        conn.on_segment(&tcp(&syn)); // our SYN-ACK was "lost"
        assert_eq!(drain(&mut conn), first);
        assert_eq!(conn.state(), State::SynReceived);
    }

    #[test]
    fn bad_ack_during_handshake_is_reset() {
        let mut conn =
            Connection::accept(&tcp(&peer(IRS, Seq(0), TcpFlags::SYN, b"")), ISS).unwrap();
        drain(&mut conn);
        conn.on_segment(&tcp(&peer(IRS + 1, Seq(1234), TcpFlags::ACK, b"")));

        let out = drain(&mut conn);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].flags, out[0].seq), (TcpFlags::RST, Seq(1234)));
        assert_eq!(conn.state(), State::SynReceived);
    }

    #[test]
    fn rst_must_match_rcv_nxt_exactly() {
        let mut conn = established();
        conn.on_segment(&tcp(&peer(IRS + 2, Seq(0), TcpFlags::RST, b"")));
        assert_eq!(conn.state(), State::Established, "off-by-one RST ignored");
        conn.on_segment(&tcp(&peer(IRS + 1, Seq(0), TcpFlags::RST, b"")));
        assert_eq!(conn.state(), State::Closed);
    }

    #[test]
    fn closed_port_replies() {
        // SYN to a closed port → RST+ACK acknowledging the SYN
        let rst = reset_for(&tcp(&peer(Seq(100), Seq(0), TcpFlags::SYN, b""))).unwrap();
        assert_eq!(rst.flags, TcpFlags::RST | TcpFlags::ACK);
        assert_eq!((rst.seq, rst.ack), (Seq(0), Seq(101)));

        // stray ACK → RST with seq = their ack
        let rst = reset_for(&tcp(&peer(Seq(100), Seq(777), TcpFlags::ACK, b"hi"))).unwrap();
        assert_eq!((rst.flags, rst.seq), (TcpFlags::RST, Seq(777)));

        // never reply to a RST
        assert!(reset_for(&tcp(&peer(Seq(100), Seq(0), TcpFlags::RST, b""))).is_none());
    }
}
