//! Source positions and error messages, shared by every stage
//! (lexer, parser, interpreter, compiler, VM).

use std::fmt::Write;

/// A byte range in the source code: `start..end`.
///
/// Byte offsets (not line/column) are cheap to store and compare. Line
/// and column are computed only when an error is actually shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// The smallest span covering both, e.g. from `a` to `b` in `a + b`.
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

/// An error with a location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub message: String,
    pub span: Span,
}

impl Diagnostic {
    /// `impl Into<String>` accepts both `&str` and `String`.
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }

    /// Render the error the way rustc does:
    ///
    /// ```text
    /// error: Unterminated string.
    ///  --> hello.lox:2:7
    ///   |
    /// 2 | print "hello;
    ///   |       ^^^^^^^
    /// ```
    pub fn render(&self, source: &str, file: &str) -> String {
        let (line_no, col) = line_col(source, self.span.start);
        let line_start = source[..self.span.start.min(source.len())]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        let line_end = source[line_start..]
            .find('\n')
            .map_or(source.len(), |i| line_start + i);
        let line = &source[line_start..line_end];

        // Underline the span, clipped to this line, at least one caret.
        let span_end = self.span.end.clamp(self.span.start, line_end);
        let carets = source[self.span.start.min(line_end)..span_end]
            .chars()
            .count()
            .max(1);

        let gutter = " ".repeat(line_no.to_string().len());
        let mut out = String::new();
        // `write!` into a String can't fail; `fmt::Write` is the trait for that.
        let _ = writeln!(out, "error: {}", self.message);
        let _ = writeln!(out, "{gutter}--> {file}:{line_no}:{col}");
        let _ = writeln!(out, "{gutter} |");
        let _ = writeln!(out, "{line_no} | {line}");
        let _ = writeln!(
            out,
            "{gutter} | {}{}",
            " ".repeat(col - 1),
            "^".repeat(carets)
        );
        out
    }
}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_col(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = before[line_start..].chars().count() + 1;
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_and_column() {
        let src = "a\nbcd\né x";
        assert_eq!(line_col(src, 0), (1, 1));
        assert_eq!(line_col(src, 4), (2, 3));
        assert_eq!(
            line_col(src, 9),
            (3, 3),
            "columns count characters: 'x' is character 3 but byte 4 of its line"
        );
    }

    #[test]
    fn renders_like_rustc() {
        let src = "var x = 1;\nprint \"hello;\n";
        let d = Diagnostic::new("Unterminated string.", Span::new(17, 25));
        assert_eq!(
            d.render(src, "hello.lox"),
            "error: Unterminated string.\n --> hello.lox:2:7\n  |\n2 | print \"hello;\n  |       ^^^^^^^\n"
        );
    }
}
