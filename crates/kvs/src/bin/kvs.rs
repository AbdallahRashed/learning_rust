//! `kvs`: command-line access to a store, directly or through a server.
//!
//! ```sh
//! kvs set greeting "hello"     # default directory: ./kvs-data
//! kvs get greeting
//! kvs rm greeting
//! kvs --dir /tmp/db stats
//! kvs compact
//! kvs --server 127.0.0.1:4000 get greeting   # via kvs-server
//! ```

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kvs::{KvError, KvStore};

#[derive(Parser, Debug)]
#[command(version, about = "A log-structured key-value store")]
struct Cli {
    /// Store directory (when not using --server)
    #[arg(long, default_value = "kvs-data")]
    dir: PathBuf,
    /// Talk to a kvs-server at this address instead of opening --dir
    #[cfg(feature = "network")]
    #[arg(long)]
    server: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Set a key to a value
    Set { key: String, value: String },
    /// Print a key's value
    Get { key: String },
    /// Remove a key
    Rm { key: String },
    /// Show size statistics (local only)
    Stats,
    /// Reclaim the space used by overwritten and removed values (local only)
    Compact,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("kvs: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    #[cfg(feature = "network")]
    if let Some(addr) = &cli.server {
        return remote(addr, cli.command);
    }

    let db = KvStore::open(&cli.dir)?;
    let result = match cli.command {
        Command::Set { key, value } => db.set(key, value).map(|()| None),
        Command::Get { key } => db.get(key).map(Some),
        Command::Rm { key } => db.remove(key).map(|()| None),
        Command::Stats => {
            println!("keys:        {}", db.len());
            println!("log bytes:   {}", db.log_bytes());
            println!("stale bytes: {}", db.stale_bytes());
            println!("segments:    {}", db.segment_count());
            Ok(None)
        }
        Command::Compact => {
            let before = db.log_bytes();
            db.compact()?;
            println!("{before} -> {} bytes", db.log_bytes());
            Ok(None)
        }
    };
    report(result)
}

/// The same commands over the network. `main` stays synchronous; a small
/// single-threaded runtime is started only when it's needed.
#[cfg(feature = "network")]
fn remote(addr: &str, command: Command) -> anyhow::Result<ExitCode> {
    use kvs::client::KvClient;

    if matches!(command, Command::Stats | Command::Compact) {
        anyhow::bail!("this command only works on a local --dir");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let mut client = KvClient::connect(addr).await?;
        match command {
            Command::Set { key, value } => client.set(key, value).await.map(|()| None),
            Command::Get { key } => client.get(key).await.map(Some),
            Command::Rm { key } => client.remove(key).await.map(|()| None),
            Command::Stats | Command::Compact => unreachable!("rejected above"),
        }
    });
    report(result)
}

/// Print the outcome: `Some(Some(value))` for a hit, `Some(None)` for a
/// miss, `None` for commands without output. Missing keys exit with 1.
fn report(result: kvs::Result<Option<Option<Vec<u8>>>>) -> anyhow::Result<ExitCode> {
    match result {
        Ok(Some(Some(value))) => {
            let mut out = std::io::stdout().lock();
            out.write_all(&value)?;
            writeln!(out)?;
        }
        Ok(Some(None)) | Err(KvError::KeyNotFound) => {
            eprintln!("Key not found");
            return Ok(ExitCode::from(1));
        }
        Ok(None) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(ExitCode::SUCCESS)
}
