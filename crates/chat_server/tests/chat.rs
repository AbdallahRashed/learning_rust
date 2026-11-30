//! End-to-end test over real sockets: start the server on an ephemeral port
//! and drive it with two clients.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Client {
    fn connect(addr: std::net::SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).unwrap();
        // Fail the test instead of hanging forever if a message never arrives.
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        Self {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.writer, "{line}").unwrap();
    }

    fn recv(&mut self) -> String {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        line.trim_end().to_owned()
    }
}

#[test]
fn two_clients_chat() {
    // Port 0: the OS picks a free port, so tests can run in parallel.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || chat_server::serve(listener));

    let mut alice = Client::connect(addr);
    assert_eq!(alice.recv(), "Welcome! What's your name?");
    alice.send("alice");
    assert!(alice.recv().starts_with("Hi alice!"));

    let mut bob = Client::connect(addr);
    assert_eq!(bob.recv(), "Welcome! What's your name?");
    bob.send("bob");
    assert!(bob.recv().starts_with("Hi bob!"));
    assert_eq!(alice.recv(), "* bob joined");

    alice.send("hello bob");
    assert_eq!(bob.recv(), "[alice] hello bob");

    bob.send("/who");
    assert_eq!(bob.recv(), "online: alice, bob");

    bob.send("/quit");
    assert_eq!(bob.recv(), "Bye!");
    assert_eq!(bob.recv(), "", "server should close the connection");
    assert_eq!(alice.recv(), "* bob left");
}
