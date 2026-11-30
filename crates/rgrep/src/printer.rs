//! Sinks that write matches: as text (optionally coloured) or as JSON.

use std::borrow::Cow;
use std::io::{self, Write};

use serde::Serialize;

use crate::{LineMatch, Sink};

/// ANSI escape sequences (ripgrep's default colours).
mod ansi {
    pub const PATH: &str = "\x1b[35m"; // magenta
    pub const LINE_NUMBER: &str = "\x1b[32m"; // green
    pub const MATCH: &str = "\x1b[1;31m"; // bold red
    pub const RESET: &str = "\x1b[0m";
}

/// Prints `path:line_number:line` (each prefix optional), like grep.
///
/// Generic over `W: Write`, so the same code writes to stdout in the binary
/// and to a `Vec<u8>` in tests.
#[derive(Debug)]
pub struct LinePrinter<'p, W: Write> {
    out: W,
    path: Option<&'p str>,
    line_numbers: bool,
    color: bool,
}

impl<'p, W: Write> LinePrinter<'p, W> {
    pub fn new(out: W, path: Option<&'p str>, line_numbers: bool) -> Self {
        Self {
            out,
            path,
            line_numbers,
            color: false,
        }
    }

    /// Builder-style setter: `LinePrinter::new(..).color(true)`.
    pub fn color(mut self, enabled: bool) -> Self {
        self.color = enabled;
        self
    }

    /// Write `text` wrapped in a colour, or plain.
    fn styled(&mut self, style: &str, text: &[u8]) -> io::Result<()> {
        if self.color {
            self.out.write_all(style.as_bytes())?;
            self.out.write_all(text)?;
            self.out.write_all(ansi::RESET.as_bytes())
        } else {
            self.out.write_all(text)
        }
    }
}

impl<W: Write> Sink for LinePrinter<'_, W> {
    fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool> {
        if let Some(path) = self.path {
            self.styled(ansi::PATH, path.as_bytes())?;
            self.out.write_all(b":")?;
        }
        if self.line_numbers {
            self.styled(ansi::LINE_NUMBER, m.line_number.to_string().as_bytes())?;
            self.out.write_all(b":")?;
        }

        // Interleave plain text and highlighted matches. Without colour
        // this is just the whole line. Empty matches (e.g. `a*`) have
        // nothing to highlight.
        let mut last = 0;
        for range in m.ranges.iter().filter(|r| !r.is_empty()) {
            self.out.write_all(&m.line[last..range.start])?;
            self.styled(ansi::MATCH, &m.line[range.clone()])?;
            last = range.end;
        }
        // Write the raw bytes: the line may not be valid UTF-8.
        self.out.write_all(&m.line[last..])?;
        self.out.write_all(b"\n")?;
        Ok(true)
    }
}

/// One line of `--json` output ("JSON Lines": one object per line, easy
/// to stream into `jq` or another program).
///
/// `#[serde(tag = "type")]` makes this an *internally tagged* enum: the
/// variant name becomes a `"type"` field, e.g.
/// `{"type":"match","path":"src/lib.rs",...}`.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JsonEvent<'a> {
    Match {
        path: &'a str,
        line_number: u64,
        /// `Cow`: borrowed when the line is valid UTF-8 (no copy), owned
        /// when invalid bytes had to be replaced with U+FFFD.
        text: Cow<'a, str>,
        submatches: Vec<JsonSubmatch<'a>>,
    },
    Summary {
        files_searched: u64,
        files_with_matches: u64,
        matched_lines: u64,
        elapsed_ms: u128,
    },
}

#[derive(Debug, Serialize)]
pub struct JsonSubmatch<'a> {
    pub start: usize,
    pub end: usize,
    pub text: Cow<'a, str>,
}

/// Writes each match as a [`JsonEvent::Match`] line.
#[derive(Debug)]
pub struct JsonPrinter<'p, W: Write> {
    out: W,
    path: &'p str,
}

impl<'p, W: Write> JsonPrinter<'p, W> {
    pub fn new(out: W, path: &'p str) -> Self {
        Self { out, path }
    }
}

impl<W: Write> Sink for JsonPrinter<'_, W> {
    fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool> {
        let event = JsonEvent::Match {
            path: self.path,
            line_number: m.line_number,
            text: String::from_utf8_lossy(m.line),
            submatches: m
                .ranges
                .iter()
                .map(|r| JsonSubmatch {
                    start: r.start,
                    end: r.end,
                    text: String::from_utf8_lossy(&m.line[r.clone()]),
                })
                .collect(),
        };
        write_json(&mut self.out, &event)?;
        Ok(true)
    }
}

/// Serialise `event` as one line. serde_json's error converts into
/// `io::Error` (there's a `From` impl), so `?` works.
pub fn write_json<W: Write>(out: &mut W, event: &JsonEvent<'_>) -> io::Result<()> {
    serde_json::to_writer(&mut *out, event)?;
    out.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PatternOptions, SearchOptions, build_regex, search};

    fn print(color: bool) -> String {
        let re = build_regex("b+", &PatternOptions::default()).unwrap();
        let mut out = Vec::new();
        let mut printer = LinePrinter::new(&mut out, Some("f.txt"), true).color(color);
        search(
            &mut &b"a\nabbc\n"[..],
            &re,
            &SearchOptions::default(),
            &mut printer,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn prints_grep_style() {
        assert_eq!(print(false), "f.txt:2:abbc\n");
    }

    #[test]
    fn json_lines() {
        let re = build_regex("é+", &PatternOptions::default()).unwrap();
        let mut out = Vec::new();
        let input = "x\ncafé\n".as_bytes();
        search(
            &mut &input[..],
            &re,
            &SearchOptions::default(),
            &mut JsonPrinter::new(&mut out, "f"),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"{"type":"match","path":"f","line_number":2,"text":"café","submatches":[{"start":3,"end":5,"text":"é"}]}"#
                .to_owned()
                + "\n",
            "ranges are byte offsets: 'é' is 2 bytes in UTF-8"
        );
    }

    #[test]
    fn colours_path_line_number_and_match() {
        assert_eq!(
            print(true),
            "\x1b[35mf.txt\x1b[0m:\x1b[32m2\x1b[0m:a\x1b[1;31mbb\x1b[0mc\n"
        );
    }
}
