//! A userspace TCP/IPv4 stack.
//!
//! The kernel hands us raw IP packets through a TUN device ([`tun`]); we
//! parse them with `packet_parser` and run our own TCP on top.
//!
//! - [`tun`]: the device (the only `unsafe` code)
//! - [`seq`]: wrap-around sequence-number arithmetic
//! - [`wire`]: turn outgoing [`wire::Segment`]s into IPv4+TCP bytes
//! - [`tcp`]: the sans-IO state machine

pub mod seq;
pub mod tcp;
pub mod tun;
pub mod wire;
