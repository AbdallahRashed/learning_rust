//! The `rlox` command line.
//!
//! ```sh
//! rlox tokens FILE     # show the token stream
//! rlox ast FILE        # show the syntax tree as S-expressions
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use rlox::diagnostic::{Diagnostic, line_col};
use rlox::lexer::tokenize;
use rlox::parser::parse;

/// Exit codes from the BSD `sysexits.h` convention, as clox uses them.
const EXIT_DATA_ERROR: u8 = 65; // the script has a syntax error

#[derive(Parser, Debug)]
#[command(version, about = "A Lox interpreter")]
struct Cli {
    /// Subcommands: `#[derive(Subcommand)]` on an enum, one variant each.
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print the tokens of a script, one per line
    Tokens { file: PathBuf },
    /// Print the syntax tree of a script as S-expressions
    Ast { file: PathBuf },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("rlox: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Tokens { file } => {
            let (name, source) = read(&file)?;
            let (tokens, errors) = tokenize(&source);
            for token in &tokens {
                let (line, col) = line_col(&source, token.span.start);
                println!(
                    "{line:>4}:{col:<3} {:<12} {}",
                    format!("{:?}", token.kind),
                    token.lexeme
                );
            }
            Ok(report(&errors, &source, &name))
        }
        Command::Ast { file } => {
            let (name, source) = read(&file)?;
            match parse(&source) {
                Ok(program) => {
                    for stmt in &program {
                        println!("{stmt}");
                    }
                    Ok(ExitCode::SUCCESS)
                }
                Err(errors) => Ok(report(&errors, &source, &name)),
            }
        }
    }
}

fn read(file: &PathBuf) -> anyhow::Result<(String, String)> {
    let source =
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    Ok((file.display().to_string(), source))
}

/// Print diagnostics; choose the exit code.
fn report(errors: &[Diagnostic], source: &str, name: &str) -> ExitCode {
    for err in errors {
        eprint!("{}", err.render(source, name));
    }
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_DATA_ERROR)
    }
}
