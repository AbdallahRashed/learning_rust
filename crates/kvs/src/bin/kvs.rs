//! `kvs`: command-line access to a store directory.
//!
//! ```sh
//! kvs set greeting "hello"     # default directory: ./kvs-data
//! kvs get greeting
//! kvs rm greeting
//! kvs --dir /tmp/db stats
//! kvs compact
//! ```

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kvs::{KvError, KvStore};

#[derive(Parser, Debug)]
#[command(version, about = "A log-structured key-value store")]
struct Cli {
    /// Store directory
    #[arg(long, default_value = "kvs-data")]
    dir: PathBuf,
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
    /// Show size statistics
    Stats,
    /// Reclaim the space used by overwritten and removed values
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
    let db = KvStore::open(&cli.dir)?;
    match cli.command {
        Command::Set { key, value } => db.set(key, value)?,
        Command::Get { key } => match db.get(&key)? {
            Some(value) => {
                std::io::stdout().write_all(&value)?;
                println!();
            }
            None => {
                eprintln!("Key not found");
                return Ok(ExitCode::from(1));
            }
        },
        Command::Rm { key } => match db.remove(key) {
            Err(KvError::KeyNotFound) => {
                eprintln!("Key not found");
                return Ok(ExitCode::from(1));
            }
            other => other?,
        },
        Command::Stats => {
            println!("keys:        {}", db.len());
            println!("log bytes:   {}", db.log_bytes());
            println!("stale bytes: {}", db.stale_bytes());
            println!("segments:    {}", db.segment_count());
        }
        Command::Compact => {
            let before = db.log_bytes();
            db.compact()?;
            println!("{before} -> {} bytes", db.log_bytes());
        }
    }
    Ok(ExitCode::SUCCESS)
}
