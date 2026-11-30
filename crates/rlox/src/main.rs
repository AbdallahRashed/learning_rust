//! The `rlox` command line.
//!
//! ```sh
//! rlox tokens FILE     # show the token stream
//! rlox ast FILE        # show the syntax tree as S-expressions
//! rlox run FILE        # run a script (--engine tree|vm)
//! rlox disasm FILE     # show the compiled bytecode
//! rlox                 # interactive REPL (or: rlox repl --engine vm)
//! ```

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use rlox::diagnostic::{Diagnostic, line_col};
use rlox::lexer::tokenize;
use rlox::parser::parse;
use rlox::{Engine, RunError, tree, vm, with_big_stack};

/// Exit codes from the BSD `sysexits.h` convention, as clox uses them.
const EXIT_DATA_ERROR: u8 = 65; // the script has a syntax error
const EXIT_SOFTWARE: u8 = 70; // the script failed at runtime

#[derive(Parser, Debug)]
#[command(version, about = "A Lox interpreter")]
struct Cli {
    /// Subcommands: `#[derive(Subcommand)]` on an enum, one variant each.
    /// No subcommand starts the REPL.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print the tokens of a script, one per line
    Tokens { file: PathBuf },
    /// Print the syntax tree of a script as S-expressions
    Ast { file: PathBuf },
    /// Run a script
    Run {
        file: PathBuf,
        /// Which back end executes the program
        #[arg(long, value_enum, default_value_t = EngineArg::Tree)]
        engine: EngineArg,
    },
    /// Compile a script and print its bytecode
    Disasm { file: PathBuf },
    /// Start an interactive session
    Repl {
        #[arg(long, value_enum, default_value_t = EngineArg::Tree)]
        engine: EngineArg,
    },
}

/// The CLI's view of `rlox::Engine`. Kept separate so the library doesn't
/// depend on clap.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum EngineArg {
    /// Tree-walking interpreter
    Tree,
    /// Bytecode compiler + virtual machine
    Vm,
}

impl From<EngineArg> for Engine {
    fn from(arg: EngineArg) -> Self {
        match arg {
            EngineArg::Tree => Engine::Tree,
            EngineArg::Vm => Engine::Vm,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(command) => run(command),
        None => run(Command::Repl {
            engine: EngineArg::Tree,
        }),
    };
    match result {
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
            Ok(report(&errors, &source, &name, EXIT_DATA_ERROR))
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
                Err(errors) => Ok(report(&errors, &source, &name, EXIT_DATA_ERROR)),
            }
        }
        Command::Run { file, engine } => {
            let (name, source) = read(&file)?;
            let engine = Engine::from(engine);
            // The closure must be 'static to run on another thread, so it
            // takes ownership of `source` and gives it back with the result.
            let (source, result) = with_big_stack(move || {
                let result = rlox::run(&source, engine, &mut io::stdout().lock());
                (source, result)
            });
            Ok(match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(RunError::Compile(errors)) => report(&errors, &source, &name, EXIT_DATA_ERROR),
                Err(RunError::Runtime(error)) => report(&[error], &source, &name, EXIT_SOFTWARE),
            })
        }
        Command::Disasm { file } => {
            let (name, source) = read(&file)?;
            let compiled = parse(&source).and_then(|program| vm::compile(&program));
            match compiled {
                Ok(chunk) => {
                    print!("{}", chunk.disassemble(&name, &source));
                    Ok(ExitCode::SUCCESS)
                }
                Err(errors) => Ok(report(&errors, &source, &name, EXIT_DATA_ERROR)),
            }
        }
        Command::Repl { engine } => {
            with_big_stack(move || repl(engine.into()))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// One persistent engine for the REPL: globals survive between lines.
enum Session {
    Tree(tree::Interpreter<io::Stdout>),
    Vm(vm::Vm<io::Stdout>),
}

impl Session {
    fn eval(&mut self, program: &[rlox::ast::Stmt]) -> Result<(), Vec<Diagnostic>> {
        match self {
            Session::Tree(interpreter) => interpreter.interpret(program).map_err(|e| vec![e]),
            Session::Vm(machine) => {
                let chunk = vm::compile(program)?;
                machine.run(&chunk).map_err(|e| vec![e])
            }
        }
    }
}

/// Read-eval-print loop. The engine lives across lines, so variables
/// (and, with the tree engine, functions) defined on one line are usable
/// on the next.
fn repl(engine: Engine) -> anyhow::Result<()> {
    let mut session = match engine {
        Engine::Tree => Session::Tree(tree::Interpreter::new(io::stdout())),
        Engine::Vm => Session::Vm(vm::Vm::new(io::stdout())),
    };
    let stdin = io::stdin();
    let mut line = String::new();
    loop {
        print!("> ");
        io::stdout().flush()?;
        line.clear();
        if stdin.lock().read_line(&mut line)? == 0 {
            println!();
            return Ok(());
        }
        if let Err(errors) = parse(&line).and_then(|program| session.eval(&program)) {
            for error in errors {
                eprint!("{}", error.render(&line, "<repl>"));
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
fn report(errors: &[Diagnostic], source: &str, name: &str, code: u8) -> ExitCode {
    for err in errors {
        eprint!("{}", err.render(source, name));
    }
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code)
    }
}
