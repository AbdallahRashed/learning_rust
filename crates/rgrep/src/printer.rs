//! Sinks that write matches as text.

use std::io::{self, Write};

use crate::{LineMatch, Sink};

/// Prints `path:line_number:line` (each prefix optional), like grep.
///
/// Generic over `W: Write`, so the same code writes to stdout in the binary
/// and to a `Vec<u8>` in tests.
#[derive(Debug)]
pub struct LinePrinter<'p, W: Write> {
    out: W,
    path: Option<&'p str>,
    line_numbers: bool,
}

impl<'p, W: Write> LinePrinter<'p, W> {
    pub fn new(out: W, path: Option<&'p str>, line_numbers: bool) -> Self {
        Self {
            out,
            path,
            line_numbers,
        }
    }
}

impl<W: Write> Sink for LinePrinter<'_, W> {
    fn matched(&mut self, m: &LineMatch<'_>) -> io::Result<bool> {
        if let Some(path) = self.path {
            write!(self.out, "{path}:")?;
        }
        if self.line_numbers {
            write!(self.out, "{}:", m.line_number)?;
        }
        // Write the raw bytes: the line may not be valid UTF-8.
        self.out.write_all(m.line)?;
        self.out.write_all(b"\n")?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PatternOptions, SearchOptions, build_regex, search};

    #[test]
    fn prints_grep_style() {
        let re = build_regex("b", &PatternOptions::default()).unwrap();
        let mut out = Vec::new();
        let mut printer = LinePrinter::new(&mut out, Some("f.txt"), true);
        search(
            &mut &b"a\nb\nab\n"[..],
            &re,
            &SearchOptions::default(),
            &mut printer,
        )
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "f.txt:2:b\nf.txt:3:ab\n");
    }
}
