//! Searching one *target* (a file or stdin) end to end: open it, skip
//! binaries, run [`search`](crate::search) with the right sink, and write
//! the output to any `Write`.
//!
//! [`Searcher`] holds only shared, read-only data (`Regex` and options), so
//! it is `Sync`: many threads can call [`Searcher::search_target`] at once,
//! each writing into its own buffer.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

use regex::bytes::Regex;

use crate::printer::{JsonPrinter, LinePrinter};
use crate::{LineMatch, SearchOptions, looks_binary, search};

/// Something to search.
#[derive(Debug, Clone)]
pub enum Target {
    Stdin,
    File {
        path: PathBuf,
        /// Named on the command line (vs found by walking a directory).
        explicit: bool,
    },
}

impl Target {
    /// The name shown to the user. `./src/main.rs` → `src/main.rs`.
    pub fn display_name(&self) -> String {
        match self {
            Target::Stdin => "(standard input)".to_owned(),
            Target::File { path, .. } => {
                path.strip_prefix(".").unwrap_or(path).display().to_string()
            }
        }
    }
}

/// What to print per file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Lines,
    Count,
    FilesWithMatches,
    Quiet,
    Json,
}

#[derive(Debug, Clone, Copy)]
pub struct OutputOptions {
    pub mode: Mode,
    pub line_numbers: bool,
    pub color: bool,
    /// Prefix lines/counts with the file name.
    pub show_names: bool,
    /// Search binary files too (`-a`).
    pub text: bool,
}

/// What happened to one target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Searched; this many lines matched.
    Searched(u64),
    /// Not searched: looks binary. `explicit` = the user named this file,
    /// so it deserves a message.
    SkippedBinary { explicit: bool },
}

/// Errors from searching one target.
///
/// `thiserror` derives `Display` from the `#[error]` strings and
/// `std::error::Error::source()` from the `#[source]` fields. That's the
/// boilerplate step 3's `ParseError` wrote by hand.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{path}: {source}")]
    Open {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("{path}: error while searching: {source}")]
    Read {
        path: String,
        #[source]
        source: io::Error,
    },
}

/// Everything needed to search a target. Built once, shared by reference
/// across threads.
#[derive(Debug)]
pub struct Searcher {
    pub re: Regex,
    pub search: SearchOptions,
    pub output: OutputOptions,
}

impl Searcher {
    /// Search one target and write its output to `out`.
    pub fn search_target<W: Write>(
        &self,
        target: &Target,
        out: &mut W,
    ) -> Result<Outcome, SearchError> {
        let name = target.display_name();
        let mut reader = open(target).map_err(|source| SearchError::Open {
            path: name.clone(),
            source,
        })?;
        let read_err = |source| SearchError::Read {
            path: name.clone(),
            source,
        };

        if !self.output.text && looks_binary(&mut *reader).map_err(read_err)? {
            let explicit = matches!(target, Target::Stdin | Target::File { explicit: true, .. });
            return Ok(Outcome::SkippedBinary { explicit });
        }
        let count = self
            .search_reader(&mut *reader, &name, out)
            .map_err(read_err)?;
        Ok(Outcome::Searched(count))
    }

    fn search_reader<W: Write>(
        &self,
        reader: &mut dyn BufRead,
        name: &str,
        out: &mut W,
    ) -> io::Result<u64> {
        let (re, opts, o) = (&self.re, &self.search, &self.output);
        let prefix = o.show_names.then_some(name);
        match o.mode {
            Mode::Lines => {
                let mut printer = LinePrinter::new(out, prefix, o.line_numbers).color(o.color);
                search(reader, re, opts, &mut printer)
            }
            Mode::Json => search(reader, re, opts, &mut JsonPrinter::new(out, name)),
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
                if o.mode == Mode::FilesWithMatches && count > 0 {
                    writeln!(out, "{name}")?;
                }
                Ok(count)
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::Path;

    use super::*;
    use crate::{PatternOptions, build_regex};

    /// Compile-time check: `Searcher` can be shared across threads. If a
    /// field ever stops being `Sync` (e.g. an `Rc` or `RefCell`), this
    /// test stops compiling, before rayon would complain.
    #[test]
    fn searcher_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Searcher>();
    }

    #[test]
    fn missing_file_error_has_path_and_source() {
        let searcher = Searcher {
            re: build_regex("x", &PatternOptions::default()).unwrap(),
            search: SearchOptions::default(),
            output: OutputOptions {
                mode: Mode::Lines,
                line_numbers: false,
                color: false,
                show_names: false,
                text: false,
            },
        };
        let target = Target::File {
            path: Path::new("./definitely/missing.txt").to_owned(),
            explicit: true,
        };
        let err = searcher
            .search_target(&target, &mut Vec::new())
            .unwrap_err();
        assert!(err.to_string().starts_with("definitely/missing.txt: "));
        let source = err.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(source.kind(), io::ErrorKind::NotFound);
    }
}
