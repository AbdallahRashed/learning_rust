use std::process::ExitCode;

use tokio::net::TcpListener;

// `#[tokio::main]` expands to a normal `fn main` that builds a multi-threaded
// runtime (one worker per CPU core) and `block_on`s this async body.
#[tokio::main]
async fn main() -> ExitCode {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7879".to_owned());

    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {addr}: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("async chat server on {addr}  (Ctrl-C for graceful shutdown)");

    chat_server_tokio::serve(listener, async {
        let _ = tokio::signal::ctrl_c().await;
        println!("\nshutting down...");
    })
    .await;

    println!("all clients disconnected, bye");
    ExitCode::SUCCESS
}
