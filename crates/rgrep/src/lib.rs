//! The core of `rgrep`: build a regex, search a byte stream line by line,
//! and report matching lines to a [`Sink`].
//!
//! ```
//! use rgrep::{LineMatch, PatternOptions, SearchOptions, build_regex, search};
//!
//! let re = build_regex("err(or)?", &PatternOptions { ignore_case: true, ..Default::default() })?;
//! let input = b"ok\nERROR: disk full\nok\n";
//! let mut found = Vec::new();
//! // Any closure `FnMut(&LineMatch) -> io::Result<bool>` is a Sink.
//! let count = search(&mut &input[..], &re, &SearchOptions::default(), &mut |m: &LineMatch| {
//!     found.push(m.line_number);
//!     Ok(true) // keep searching
//! })?;
//! assert_eq!((count, found), (1, vec![2]));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod printer;
pub mod searcher;

use std::io::{self, BufRead};
use std::ops::Range;

use regex::bytes::{Regex, RegexBuilder};

/// How to turn the user's pattern into a regex.
#[derive(Debug, Clone, Default)]
pub struct PatternOptions {
    pub ignore_case: bool,
    /// Treat the pattern as a literal string, not a regex (`-F`).
    pub fixed_strings: bool,
    /// Only match whole words (`-w`).
    pub word: bool,
}

/// Compile the pattern. Uses `regex::bytes` so we can search files that
/// aren't valid UTF-8 (logs, binaries, Latin-1 text) without failing.
pub fn build_regex(pattern: &str, opts: &PatternOptions) -> Result<Regex, regex::Error> {
    let mut pattern = if opts.fixed_strings {
        regex::escape(pattern)
    } else {
        pattern.to_owned()
    };
    if opts.word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(opts.ignore_case)
        .build()
}

/// How to search.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    /// Report lines that do *not* match (`-v`).
    pub invert: bool,
    /// Stop after this many matching lines (`-m`).
    pub max_count: Option<u64>,
}

/// One matching line, borrowed from the search buffer.
///
/// The `'a` lifetime means a `LineMatch` can't be kept after the sink
/// call returns: the buffer is reused for the next line. To keep it, copy
/// it (`m.line.to_vec()`).
#[derive(Debug, Clone, Copy)]
pub struct LineMatch<'a> {
    /// 1-based.
    pub line_number: u64,
    /// The line without its `\n` / `\r\n`.
    pub line: &'a [u8],
    /// Byte ranges of each match inside `line` (empty for `-v`).
    pub ranges: &'a [Range<usize>],
}

/// Receives matching lines. Return `Ok(false)` to stop the search early
/// (e.g. `-l` only needs the first match).
///
/// A trait, so one `search` function can print lines, count, collect,
/// or emit JSON, depending on which sink it's given.
pub trait Sink {
    fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool>;
}

/// Blanket impl: every suitable closure is a `Sink`. Callers can pass
/// `&mut |m: &LineMatch| { ...; Ok(true) }` without defining a type.
impl<F> Sink for F
where
    F: FnMut(&LineMatch<'_>) -> io::Result<bool>,
{
    fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool> {
        self(m)
    }
}

/// Does the start of the stream look like a binary file?
///
/// Uses `fill_buf()` to *peek* at the buffered bytes (8 KiB for a default
/// `BufReader`) without consuming them, so the search can start from the
/// beginning afterwards. A NUL byte almost never appears in text, which is
/// the same heuristic grep and ripgrep use.
pub fn looks_binary<R: BufRead + ?Sized>(reader: &mut R) -> io::Result<bool> {
    Ok(reader.fill_buf()?.contains(&0))
}

/// Search `reader` line by line and return the number of matching lines.
///
/// `?Sized` lets callers pass trait objects (`&mut dyn BufRead`) as well
/// as concrete types. Generic parameters are `Sized` by default.
pub fn search<R, S>(
    reader: &mut R,
    re: &Regex,
    opts: &SearchOptions,
    sink: &mut S,
) -> io::Result<u64>
where
    R: BufRead + ?Sized,
    S: Sink + ?Sized,
{
    // Both buffers are reused across lines: one allocation per search,
    // not per line.
    let mut buf = Vec::new();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut line_number = 0;
    let mut count = 0;

    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break; // EOF
        }
        line_number += 1;
        let line = strip_line_ending(&buf);

        ranges.clear();
        ranges.extend(re.find_iter(line).map(|m| m.range()));
        let is_match = ranges.is_empty() == opts.invert;
        if !is_match {
            continue;
        }
        if opts.invert {
            ranges.clear();
        }

        count += 1;
        let keep_going = sink.matched(&LineMatch {
            line_number,
            line,
            ranges: &ranges,
        })?;
        if !keep_going || opts.max_count.is_some_and(|max| count >= max) {
            break;
        }
    }
    Ok(count)
}

fn strip_line_ending(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(
        pattern: &str,
        input: &str,
        popts: PatternOptions,
        sopts: SearchOptions,
    ) -> Vec<(u64, String)> {
        let re = build_regex(pattern, &popts).unwrap();
        let mut out = Vec::new();
        search(&mut input.as_bytes(), &re, &sopts, &mut |m: &LineMatch| {
            out.push((m.line_number, String::from_utf8_lossy(m.line).into_owned()));
            Ok(true)
        })
        .unwrap();
        out
    }

    #[test]
    fn finds_matching_lines_with_numbers_and_ranges() {
        let re = build_regex("o", &PatternOptions::default()).unwrap();
        let mut seen = Vec::new();
        let n = search(
            &mut &b"foo\nbar\nboo\r\n"[..],
            &re,
            &SearchOptions::default(),
            &mut |m: &LineMatch| {
                seen.push((m.line_number, m.line.to_vec(), m.ranges.to_vec()));
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(seen[0], (1, b"foo".to_vec(), vec![1..2, 2..3]));
        assert_eq!(
            seen[1],
            (3, b"boo".to_vec(), vec![1..2, 2..3]),
            "CRLF stripped"
        );
    }

    #[test]
    fn pattern_options() {
        let text = "Error\nterror\nerror.log\na+b\n";
        let ci = PatternOptions {
            ignore_case: true,
            ..Default::default()
        };
        assert_eq!(lines("error", text, ci, SearchOptions::default()).len(), 3);

        let word = PatternOptions {
            word: true,
            ..Default::default()
        };
        let found: Vec<u64> = lines("error", text, word, SearchOptions::default())
            .iter()
            .map(|l| l.0)
            .collect();
        assert_eq!(found, [3], "`terror` is not the word `error`");

        let fixed = PatternOptions {
            fixed_strings: true,
            ..Default::default()
        };
        assert_eq!(
            lines("a+b", text, fixed, SearchOptions::default()),
            [(4, "a+b".into())]
        );
    }

    #[test]
    fn invert_and_max_count() {
        let text = "a\nb\na\nc\n";
        let inv = SearchOptions {
            invert: true,
            ..Default::default()
        };
        assert_eq!(
            lines("a", text, PatternOptions::default(), inv),
            [(2, "b".into()), (4, "c".into())]
        );

        let max = SearchOptions {
            max_count: Some(1),
            ..Default::default()
        };
        assert_eq!(
            lines("a", text, PatternOptions::default(), max),
            [(1, "a".into())]
        );
    }

    #[test]
    fn sink_can_stop_early() {
        let re = build_regex("x", &PatternOptions::default()).unwrap();
        let mut calls = 0;
        let n = search(
            &mut &b"x\nx\nx\n"[..],
            &re,
            &SearchOptions::default(),
            &mut |_: &LineMatch| {
                calls += 1;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!((n, calls), (1, 1));
    }

    #[test]
    fn searches_invalid_utf8() {
        let re = build_regex("caf", &PatternOptions::default()).unwrap();
        let latin1 = b"caf\xe9\n"; // "café" in Latin-1: not valid UTF-8
        let n = search(
            &mut &latin1[..],
            &re,
            &SearchOptions::default(),
            &mut |_: &LineMatch| Ok(true),
        )
        .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn binary_detection_peeks_without_consuming() {
        let mut text = &b"plain text\n"[..];
        assert!(!looks_binary(&mut text).unwrap());
        assert_eq!(text.len(), 11, "nothing consumed");
        assert!(looks_binary(&mut &b"\x7fELF\x00\x01"[..]).unwrap());
    }

    #[test]
    fn bad_regex_is_an_error() {
        assert!(build_regex("(unclosed", &PatternOptions::default()).is_err());
    }
}
