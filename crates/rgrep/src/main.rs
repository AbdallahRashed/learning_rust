//! `rgrep PATTERN [PATH...]`: print lines matching a regex.
//!
//! Directories are searched recursively, skipping hidden files and anything
//! matched by `.gitignore`/`.ignore`. Binary files are skipped.
//!
//! Exit codes follow grep: 0 = something matched, 1 = nothing matched,
//! 2 = an error occurred (bad pattern, unreadable file, ...).

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, IsTerminal, Write};
use std::iter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, ValueEnum};
use regex::bytes::Regex;
use rgrep::printer::LinePrinter;
use rgrep::{LineMatch, PatternOptions, SearchOptions, build_regex, looks_binary, search};

/// Search for a regular expression in files and directories.
///
/// `#[derive(Parser)]` generates the argument parser, `--help` and
/// `--version` from this struct. Doc comments become help text.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Regular expression to search for
    pattern: String,

    /// Files or directories to search ("-" = stdin). Default: the current
    /// directory, or stdin when input is piped in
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

    /// Always prefix lines with the file name (default: when searching
    /// several files or a directory)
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

    /// When to colour the output
    #[arg(long, value_enum, value_name = "WHEN", default_value_t = ColorChoice::Auto)]
    color: ColorChoice,

    /// Search hidden files and directories (names starting with '.')
    #[arg(long)]
    hidden: bool,

    /// Don't respect .gitignore / .ignore files
    #[arg(long)]
    no_ignore: bool,

    /// Search binary files as if they were text
    #[arg(short = 'a', long)]
    text: bool,
}

/// `#[derive(ValueEnum)]` lets clap parse `--color always` into this enum
/// and list the choices in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ColorChoice {
    /// Colour when writing to a terminal and NO_COLOR is not set
    Auto,
    Always,
    Never,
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

/// Something to search.
#[derive(Debug)]
enum Target {
    Stdin,
    File {
        path: PathBuf,
        /// Named on the command line (vs found by walking a directory).
        explicit: bool,
    },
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
    let color = match args.color {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        // The convention from https://no-color.org: any value disables colour.
        ColorChoice::Auto => io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };

    let paths = if !args.paths.is_empty() {
        args.paths.clone()
    } else if io::stdin().is_terminal() {
        vec![PathBuf::from(".")] // `rgrep foo` in a shell: search here
    } else {
        vec![PathBuf::from("-")] // `cat x | rgrep foo`: search the pipe
    };
    let show_names = args.with_filename || paths.len() > 1 || paths.iter().any(|p| p.is_dir());

    // Lock stdout once and buffer it. `println!` would lock and flush on
    // every call, which is slow for millions of lines.
    let mut out = BufWriter::new(io::stdout().lock());
    let mut summary = Summary::default();

    for target in targets(&paths, args) {
        let target = match target {
            Ok(target) => target,
            Err(err) => {
                eprintln!("rgrep: {err}");
                summary.had_errors = true;
                continue;
            }
        };
        let (name, explicit) = match &target {
            Target::Stdin => ("(standard input)".to_owned(), true),
            Target::File { path, explicit } => (display_name(path), *explicit),
        };

        let result = open(&target).and_then(|mut reader| {
            if !args.text && looks_binary(&mut *reader)? {
                // Walking a tree: skip silently. Named explicitly: say why.
                if explicit {
                    eprintln!("rgrep: {name}: binary file, skipped (use -a to search it)");
                }
                return Ok(0);
            }
            let prefix = show_names.then_some(name.as_str());
            search_one(
                &mut *reader,
                &name,
                prefix,
                &re,
                &search_opts,
                mode,
                args.line_number,
                color,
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

/// Expand the command-line paths into the files to search, lazily: the
/// first results print while the walk is still going.
///
/// Each path turns into a different kind of iterator (one item, or a whole
/// directory walk), so they are boxed as `Box<dyn Iterator>` to give
/// `flat_map` a single type. `impl Iterator` in the return type hides the
/// resulting (unnameable) type from callers.
fn targets<'a>(
    paths: &'a [PathBuf],
    args: &'a Args,
) -> impl Iterator<Item = anyhow::Result<Target>> + 'a {
    paths.iter().flat_map(
        move |path| -> Box<dyn Iterator<Item = anyhow::Result<Target>>> {
            if path == Path::new("-") {
                Box::new(iter::once(Ok(Target::Stdin)))
            } else if path.is_dir() {
                let walker = ignore::WalkBuilder::new(path)
                    .hidden(!args.hidden)
                    .ignore(!args.no_ignore)
                    .git_ignore(!args.no_ignore)
                    .git_global(!args.no_ignore)
                    .git_exclude(!args.no_ignore)
                    .parents(!args.no_ignore)
                    // Apply .gitignore even outside a git repository.
                    .require_git(false)
                    .build();
                Box::new(walker.filter_map(|entry| match entry {
                    Ok(entry) if entry.file_type().is_some_and(|t| t.is_file()) => {
                        Some(Ok(Target::File {
                            path: entry.into_path(),
                            explicit: false,
                        }))
                    }
                    Ok(_) => None, // directories, symlinks to directories, ...
                    Err(err) => Some(Err(err.into())),
                }))
            } else {
                Box::new(iter::once(Ok(Target::File {
                    path: path.clone(),
                    explicit: true,
                })))
            }
        },
    )
}

/// `./src/main.rs` → `src/main.rs`, like ripgrep.
fn display_name(path: &Path) -> String {
    path.strip_prefix(".").unwrap_or(path).display().to_string()
}

/// A file or stdin, behind one type. `Box<dyn BufRead>` is a trait object:
/// the concrete type is chosen at runtime, and calls go through a vtable,
/// like a C++ virtual function.
fn open(target: &Target) -> io::Result<Box<dyn BufRead>> {
    match target {
        Target::Stdin => Ok(Box::new(io::stdin().lock())),
        Target::File { path, .. } => Ok(Box::new(BufReader::new(File::open(path)?))),
    }
}

#[allow(clippy::too_many_arguments)] // step 2c groups these into a struct
fn search_one(
    reader: &mut dyn BufRead,
    name: &str,
    prefix: Option<&str>,
    re: &Regex,
    opts: &SearchOptions,
    mode: Mode,
    line_numbers: bool,
    color: bool,
    out: &mut impl Write,
) -> io::Result<u64> {
    match mode {
        Mode::Lines => {
            let mut printer = LinePrinter::new(out, prefix, line_numbers).color(color);
            search(reader, re, opts, &mut printer)
        }
        Mode::Count => {
            // Closures are sinks too (blanket impl in lib.rs).
            let count = search(reader, re, opts, &mut |_: &LineMatch| Ok(true))?;
            match prefix {
                Some(name) => writeln!(out, "{name}:{count}")?,
                None => writeln!(out, "{count}")?,
            }
            Ok(count)
        }
        Mode::FilesWithMatches | Mode::Quiet => {
            // One match is enough: return `false` to stop reading the file.
            let count = search(reader, re, opts, &mut |_: &LineMatch| Ok(false))?;
            if mode == Mode::FilesWithMatches && count > 0 {
                writeln!(out, "{name}")?;
            }
            Ok(count)
        }
    }
}
