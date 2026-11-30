//! A userspace TCP/IPv4 stack.
//!
//! The kernel hands us raw IP packets through a TUN device ([`tun`]); we
//! parse them with `packet_parser` and run our own TCP on top.

pub mod tun;
