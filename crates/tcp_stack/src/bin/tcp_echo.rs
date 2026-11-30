//! `tcp_echo`: an echo server on 10.0.0.2, written against **our** socket
//! API.
//!
//! ```sh
//! crates/tcp_stack/scripts/netns.sh bash
//! target/debug/tcp_echo 9000 &
//! nc 10.0.0.2 9000        # type lines, they come back
//! nc -v 10.0.0.2 9001     # "Connection refused" (our RST)
//! ```
//!
//! Compare with the step 4a chat server: same shape (accept loop, one
//! thread per client, `Read`/`Write`), but every byte goes through the TCP
//! stack in this crate instead of the kernel's.

use std::io;
use std::thread;

use tcp_stack::iface::Interface;

fn main() -> io::Result<()> {
    let port: u16 = match std::env::args().nth(1) {
        Some(p) => p.parse().map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("bad port {p:?}: {e}"))
        })?,
        None => 9000,
    };

    let iface = Interface::new("tun0")?;
    let listener = iface.bind(port)?;
    eprintln!("echo server on 10.0.0.2:{port}");

    loop {
        let stream = listener.accept()?;
        thread::spawn(move || {
            let peer = stream.peer_addr();
            println!("{peer}: connected");
            // `&TcpStream` is both `Read` and `Write`, so one stream can be
            // both ends of `io::copy`. It returns when the client sends FIN.
            match io::copy(&mut &stream, &mut &stream) {
                Ok(n) => println!("{peer}: echoed {n} bytes, closing"),
                Err(e) => println!("{peer}: error: {e}"),
            }
            // `stream` is dropped here → our FIN.
        });
    }
}
