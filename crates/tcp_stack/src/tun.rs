//! A Linux TUN device: a virtual network interface whose "wire" is a file
//! descriptor in our process.
//!
//! ```text
//!   kernel routes 10.0.0.0/24 ──► tun0 ──read()──► us (one IPv4 packet per read)
//!   kernel delivers to sockets ◄── tun0 ◄─write()── us (one IPv4 packet per write)
//! ```
//!
//! This is the only place in the stack with `unsafe` code: one `ioctl` call
//! to the C API. Everything else uses the safe [`Tun`] wrapper.

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

/// An open TUN interface. Dropping it closes the file descriptor, and the
/// kernel removes the interface if it isn't persistent.
#[derive(Debug)]
pub struct Tun {
    // `File` owns the fd and closes it in its `Drop`, so we don't need our
    // own `Drop` impl: RAII comes from composing types that already have it.
    file: File,
    name: String,
}

impl Tun {
    /// Create (or attach to an existing) TUN interface called `name`.
    ///
    /// Needs `CAP_NET_ADMIN`, unless the interface already exists and is
    /// owned by the current user (`ip tuntap add ... user $USER`).
    pub fn open(name: &str) -> io::Result<Self> {
        if name.len() >= libc::IFNAMSIZ || name.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interface name must be < 16 bytes and contain no NUL",
            ));
        }

        // Opening the clone device is ordinary, safe file I/O.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/net/tun")?;

        // SAFETY: `ifreq` is a plain C struct (integers, arrays, a union of
        // the same), so all-zero bytes are a valid value.
        let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
        for (dst, src) in req.ifr_name.iter_mut().zip(name.bytes()) {
            *dst = src as libc::c_char;
        }
        // IFF_TUN: layer-3 packets (no Ethernet header).
        // IFF_NO_PI: no 4-byte "packet info" prefix, each read is exactly
        // one IP packet.
        req.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;

        // SAFETY: the fd is open and owned by `file` for the whole call;
        // `req` is a valid, initialised `ifreq` that outlives the call, and
        // TUNSETIFF reads/writes exactly one `ifreq` through the pointer.
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), libc::TUNSETIFF, &mut req) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }

        // The kernel writes the final name back (relevant for patterns
        // like "tun%d").
        // SAFETY: the kernel guarantees `ifr_name` is NUL-terminated, and
        // `c_char` has the same layout as `u8`.
        let name = unsafe { CStr::from_ptr(req.ifr_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        Ok(Self { file, name })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Block until the kernel sends a packet, and copy it into `buf`.
    ///
    /// Takes `&self`: `&File` implements `Read`/`Write`, and the kernel
    /// handles concurrent reads and writes on one fd, so several threads
    /// can share one `Tun`.
    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.file).read(buf)
    }

    /// Hand one complete IP packet to the kernel.
    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        let n = (&self.file).write(packet)?;
        if n != packet.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!("short write to tun: {n} of {} bytes", packet.len()),
            ));
        }
        Ok(())
    }
}
