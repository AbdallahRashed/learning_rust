//! `kvs-server`: serve a store over TCP until Ctrl-C.
//!
//! ```sh
//! kvs-server --dir kvs-data --addr 127.0.0.1:4000
//! kvs --server 127.0.0.1:4000 set k v
//! ```

use std::path::PathBuf;

use clap::Parser;
use kvs::KvStore;
use tokio::net::TcpListener;

#[derive(Parser, Debug)]
#[command(version, about = "Serve a kvs store over TCP")]
struct Args {
    /// Store directory
    #[arg(long, default_value = "kvs-data")]
    dir: PathBuf,
    /// Address to listen on (port 0 picks a free port)
    #[arg(long, default_value = "127.0.0.1:4000")]
    addr: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    // Blocking I/O inside async code, but only once at startup, before
    // anything else is running. That's acceptable.
    let db = KvStore::open(&args.dir)?;
    let listener = TcpListener::bind(&args.addr).await?;
    // Tests read this line to learn the port.
    println!("kvs-server listening on {}", listener.local_addr()?);

    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    kvs::server::serve(listener, db, ctrl_c).await?;
    eprintln!("kvs-server: shut down cleanly");
    Ok(())
}
