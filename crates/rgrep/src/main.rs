//! `rgrep PATTERN [PATH...]`: print lines matching a regex.
//!
//! Directories are searched recursively, skipping hidden files and anything
//! matched by `.gitignore`/`.ignore`. Binary files are skipped. Files are
//! searched in parallel, but output appears in the same order as a
//! sequential search.
//!
//! Exit codes follow grep: 0 = something matched, 1 = nothing matched,
//! 2 = an error occurred (bad pattern, unreadable file, ...).

use std::io::{self, BufWriter, IsTerminal, Write};
use std::iter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Context;
use clap::{Parser, ValueEnum};
use rayon::prelude::*;
use rgrep::printer::{JsonEvent, write_json};
use rgrep::searcher::{Mode, Outcome, OutputOptions, SearchError, Searcher, Target};
use rgrep::{PatternOptions, SearchOptions, build_regex};

/// How many files are searched in parallel before their output is printed.
/// Bigger = more parallelism, but more output held in memory.
const BATCH: usize = 256;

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
    #[arg(short, long, conflicts_with_all = ["files_with_matches", "quiet", "json"])]
    count: bool,

    /// Print only the names of files with matches
    #[arg(short = 'l', long, conflicts_with_all = ["quiet", "json"])]
    files_with_matches: bool,

    /// Print nothing; exit 0 on the first match
    #[arg(short, long, conflicts_with = "json")]
    quiet: bool,

    /// Print matches as JSON Lines, followed by a summary object
    #[arg(long)]
    json: bool,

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

    /// Number of search threads (default: one per CPU)
    #[arg(short = 'j', long, value_name = "N")]
    threads: Option<usize>,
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

/// Totals for the whole run: exit code and the `--json` summary.
#[derive(Debug, Default)]
struct Summary {
    files_searched: u64,
    files_with_matches: u64,
    matched_lines: u64,
    had_errors: bool,
}

fn main() -> ExitCode {
    // On a usage error clap prints a message and exits with code 2, which
    // is what grep does too.
    let args = Args::parse();
    match run(&args) {
        Ok(s) if s.had_errors && !(args.quiet && s.matched_lines > 0) => ExitCode::from(2),
        Ok(s) if s.matched_lines > 0 => ExitCode::SUCCESS,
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
    let started = Instant::now();
    if let Some(n) = args.threads {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build_global()
            .context("configuring the thread pool")?;
    }

    let pattern_opts = PatternOptions {
        ignore_case: args.ignore_case,
        fixed_strings: args.fixed_strings,
        word: args.word_regexp,
    };
    // `with_context` attaches a message to the error, without losing the
    // original error (it stays in the chain as the "source").
    let re = build_regex(&args.pattern, &pattern_opts)
        .with_context(|| format!("invalid pattern {:?}", args.pattern))?;

    let paths = if !args.paths.is_empty() {
        args.paths.clone()
    } else if io::stdin().is_terminal() {
        vec![PathBuf::from(".")] // `rgrep foo` in a shell: search here
    } else {
        vec![PathBuf::from("-")] // `cat x | rgrep foo`: search the pipe
    };

    let searcher = Searcher {
        re,
        search: SearchOptions {
            invert: args.invert_match,
            max_count: args.max_count,
        },
        output: OutputOptions {
            mode: mode(args),
            line_numbers: args.line_number,
            color: match args.color {
                ColorChoice::Always => true,
                ColorChoice::Never => false,
                // The convention from https://no-color.org: any value disables colour.
                ColorChoice::Auto => {
                    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
                }
            },
            show_names: args.with_filename || paths.len() > 1 || paths.iter().any(|p| p.is_dir()),
            text: args.text,
        },
    };

    // Lock stdout once and buffer it. `println!` would lock and flush on
    // every call, which is slow for millions of lines.
    let mut out = BufWriter::new(io::stdout().lock());
    let mut summary = Summary::default();
    let mut batch = Vec::with_capacity(BATCH);

    for target in targets(&paths, args) {
        match target {
            Ok(target) => batch.push(target),
            Err(err) => {
                eprintln!("rgrep: {err}");
                summary.had_errors = true;
            }
        }
        if batch.len() == BATCH {
            search_batch(&searcher, &mut batch, &mut out, &mut summary)?;
            if args.quiet && summary.matched_lines > 0 {
                break;
            }
        }
    }
    search_batch(&searcher, &mut batch, &mut out, &mut summary)?;

    if args.json {
        let event = JsonEvent::Summary {
            files_searched: summary.files_searched,
            files_with_matches: summary.files_with_matches,
            matched_lines: summary.matched_lines,
            elapsed_ms: started.elapsed().as_millis(),
        };
        write_json(&mut out, &event)?;
    }
    out.flush()?;
    Ok(summary)
}

fn mode(args: &Args) -> Mode {
    if args.quiet {
        Mode::Quiet
    } else if args.files_with_matches {
        Mode::FilesWithMatches
    } else if args.count {
        Mode::Count
    } else if args.json {
        Mode::Json
    } else {
        Mode::Lines
    }
}

/// Search a batch of targets in parallel, then print their output in
/// order.
///
/// Each file writes into its own `Vec<u8>`, so threads never share an
/// output buffer. `par_iter().map().collect()` keeps the input order, so
/// the output is identical to a sequential run, only faster.
fn search_batch(
    searcher: &Searcher,
    batch: &mut Vec<Target>,
    out: &mut impl Write,
    summary: &mut Summary,
) -> io::Result<()> {
    let results: Vec<(Vec<u8>, Result<Outcome, SearchError>)> = batch
        .par_iter()
        .map(|target| {
            let mut buf = Vec::new();
            let outcome = searcher.search_target(target, &mut buf);
            (buf, outcome)
        })
        .collect();

    for ((buf, outcome), target) in results.into_iter().zip(batch.drain(..)) {
        out.write_all(&buf)?;
        match outcome {
            Ok(Outcome::Searched(n)) => {
                summary.files_searched += 1;
                summary.files_with_matches += u64::from(n > 0);
                summary.matched_lines += n;
            }
            // Walking a tree: skip binaries silently. Named explicitly: say why.
            Ok(Outcome::SkippedBinary { explicit }) => {
                if explicit {
                    let name = target.display_name();
                    eprintln!("rgrep: {name}: binary file, skipped (use -a to search it)");
                }
            }
            Err(err) => {
                eprintln!("rgrep: {err}");
                summary.had_errors = true;
            }
        }
    }
    Ok(())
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
