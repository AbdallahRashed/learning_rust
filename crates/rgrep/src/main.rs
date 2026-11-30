//! `rgrep PATTERN [PATH...]`: print lines matching a regex.
//!
//! Exit codes follow grep: 0 = something matched, 1 = nothing matched,
//! 2 = an error occurred (bad pattern, unreadable file, ...).

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use regex::bytes::Regex;
use rgrep::printer::LinePrinter;
use rgrep::{LineMatch, PatternOptions, SearchOptions, build_regex, search};

/// Search for a regular expression in files.
///
/// `#[derive(Parser)]` generates the argument parser, `--help` and
/// `--version` from this struct. Doc comments become help text.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Regular expression to search for
    pattern: String,

    /// Files to search ("-" means stdin; no paths means stdin)
    paths: Vec<PathBuf>,

    /// Case-insensitive search
    #[arg(short, long)]
    ignore_case: bool,

    /// Treat PATTERN as a literal string, not a regex
    #[arg(short = 'F', long)]
    fixed_strings: bool,

    /// Match only whole words
    #[arg(short, long)]
    word_regexp: bool,

    /// Select non-matching lines
    #[arg(short = 'v', long)]
    invert_match: bool,

    /// Prefix each line with its line number
    #[arg(short = 'n', long)]
    line_number: bool,

    /// Always prefix lines with the file name (default: only with 2+ files)
    #[arg(short = 'H', long)]
    with_filename: bool,

    /// Stop after NUM matching lines per file
    #[arg(short = 'm', long, value_name = "NUM")]
    max_count: Option<u64>,

    /// Print only a count of matching lines per file
    #[arg(short, long, conflicts_with_all = ["files_with_matches", "quiet"])]
    count: bool,

    /// Print only the names of files with matches
    #[arg(short = 'l', long, conflicts_with = "quiet")]
    files_with_matches: bool,

    /// Print nothing; exit 0 on the first match
    #[arg(short, long)]
    quiet: bool,
}

/// What to print for each file. An enum instead of three booleans makes
/// impossible combinations (count *and* quiet) unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Lines,
    Count,
    FilesWithMatches,
    Quiet,
}

/// Result of the whole run, turned into an exit code at the end.
#[derive(Debug, Default)]
struct Summary {
    matched: bool,
    had_errors: bool,
}

fn main() -> ExitCode {
    // On a usage error clap prints a message and exits with code 2, which
    // is what grep does too.
    let args = Args::parse();
    match run(&args) {
        Ok(summary) if summary.had_errors && !(args.quiet && summary.matched) => ExitCode::from(2),
        Ok(summary) if summary.matched => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(err) if is_broken_pipe(&err) => ExitCode::SUCCESS,
        Err(err) => {
            // `{:#}` prints the whole context chain on one line:
            // "invalid pattern "(": regex parse error: ..."
            eprintln!("rgrep: {err:#}");
            ExitCode::from(2)
        }
    }
}

/// `rgrep foo | head -1`: `head` exits, our next write fails with EPIPE.
/// C/C++ programs are usually killed by SIGPIPE here; Rust ignores
/// SIGPIPE, so we get an `io::Error` instead and exit quietly.
fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
}

fn run(args: &Args) -> anyhow::Result<Summary> {
    let pattern_opts = PatternOptions {
        ignore_case: args.ignore_case,
        fixed_strings: args.fixed_strings,
        word: args.word_regexp,
    };
    // `with_context` attaches a message to the error, without losing the
    // original error (it stays in the chain as the "source").
    let re = build_regex(&args.pattern, &pattern_opts)
        .with_context(|| format!("invalid pattern {:?}", args.pattern))?;

    let search_opts = SearchOptions {
        invert: args.invert_match,
        max_count: args.max_count,
    };
    let mode = if args.quiet {
        Mode::Quiet
    } else if args.files_with_matches {
        Mode::FilesWithMatches
    } else if args.count {
        Mode::Count
    } else {
        Mode::Lines
    };

    let stdin_only = [PathBuf::from("-")];
    let paths: &[PathBuf] = if args.paths.is_empty() {
        &stdin_only
    } else {
        &args.paths
    };
    let show_names = args.with_filename || paths.len() > 1;

    // Lock stdout once and buffer it. `println!` would lock and flush on
    // every call, which is slow for millions of lines.
    let mut out = BufWriter::new(io::stdout().lock());
    let mut summary = Summary::default();

    for path in paths {
        let name = display_name(path);
        let result = open(path).and_then(|mut reader| {
            let input = Input {
                name: &name,
                prefix_name: show_names,
            };
            search_one(
                &mut *reader,
                &input,
                &re,
                &search_opts,
                mode,
                args.line_number,
                &mut out,
            )
        });
        match result {
            Ok(count) => summary.matched |= count > 0,
            // Writing to stdout failed: stop, nothing more can be printed.
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Err(err.into()),
            // A bad file is reported, and the search goes on.
            Err(err) => {
                eprintln!("rgrep: {name}: {err}");
                summary.had_errors = true;
            }
        }
        if mode == Mode::Quiet && summary.matched {
            break;
        }
    }
    out.flush()?;
    Ok(summary)
}

fn display_name(path: &Path) -> String {
    if path == Path::new("-") {
        "(standard input)".to_owned()
    } else {
        path.display().to_string()
    }
}

/// A file or stdin, behind one type. `Box<dyn BufRead>` is a trait object:
/// the concrete type is chosen at runtime, and calls go through a vtable,
/// like a C++ virtual function.
fn open(path: &Path) -> io::Result<Box<dyn BufRead>> {
    if path == Path::new("-") {
        Ok(Box::new(io::stdin().lock()))
    } else {
        Ok(Box::new(BufReader::new(File::open(path)?)))
    }
}

/// The file being searched, as shown to the user.
#[derive(Debug)]
struct Input<'a> {
    name: &'a str,
    /// Prefix lines and counts with the name (several files, or `-H`).
    prefix_name: bool,
}

fn search_one(
    reader: &mut dyn BufRead,
    input: &Input<'_>,
    re: &Regex,
    opts: &SearchOptions,
    mode: Mode,
    line_numbers: bool,
    out: &mut impl Write,
) -> io::Result<u64> {
    let name = input.prefix_name.then_some(input.name);
    match mode {
        Mode::Lines => search(
            reader,
            re,
            opts,
            &mut LinePrinter::new(out, name, line_numbers),
        ),
        Mode::Count => {
            // Closures are sinks too (blanket impl in lib.rs).
            let count = search(reader, re, opts, &mut |_: &LineMatch| Ok(true))?;
            match name {
                Some(name) => writeln!(out, "{name}:{count}")?,
                None => writeln!(out, "{count}")?,
            }
            Ok(count)
        }
        Mode::FilesWithMatches | Mode::Quiet => {
            // One match is enough: return `false` to stop reading the file.
            let count = search(reader, re, opts, &mut |_: &LineMatch| Ok(false))?;
            if mode == Mode::FilesWithMatches && count > 0 {
                writeln!(out, "{}", input.name)?;
            }
            Ok(count)
        }
    }
}
