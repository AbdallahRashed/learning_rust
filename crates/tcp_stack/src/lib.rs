//! A userspace TCP/IPv4 stack.
//!
//! The kernel hands us raw IP packets through a TUN device ([`tun`]); we
//! parse them with `packet_parser` and run our own TCP on top.
//!
//! - [`tun`]: the device (the only `unsafe` code)
//! - [`seq`]: wrap-around sequence-number arithmetic
//! - [`wire`]: turn outgoing [`wire::Segment`]s into IPv4+TCP bytes
//! - [`tcp`]: the sans-IO state machine
//! - [`iface`]: `Interface` / `TcpListener` / `TcpStream`, a blocking
//!   socket API with a packet thread
//!
//! ```no_run
//! use std::io::{Read, Write};
//! use tcp_stack::iface::Interface;
//!
//! let iface = Interface::new("tun0")?;
//! let listener = iface.bind(9000)?;
//! let mut stream = listener.accept()?;
//! let mut buf = [0; 1024];
//! let n = stream.read(&mut buf)?;
//! stream.write_all(&buf[..n])?;
//! # Ok::<(), std::io::Error>(())
//! ```

pub mod iface;
pub mod seq;
pub mod tcp;
pub mod tun;
pub mod wire;
