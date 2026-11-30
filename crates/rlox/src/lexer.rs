//! The lexer (scanner): source text → tokens.
//!
//! ```text
//! "var answer = 6 * 7;"
//!   → Var  Identifier("answer")  Equal  Number("6")  Star  Number("7")  Semicolon  Eof
//! ```
//!
//! Tokens **borrow** their text from the source (`&'src str`): lexing
//! allocates nothing per token. The lifetime `'src` ties every token to
//! the source string, so the compiler rejects any token that outlives it.

use crate::diagnostic::{Diagnostic, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // Single-character tokens.
    LeftParen,
    RightParen,
    LeftBrace,
    RightBrace,
    Comma,
    Dot,
    Minus,
    Plus,
    Semicolon,
    Slash,
    Star,
    // One or two character tokens.
    Bang,
    BangEqual,
    Equal,
    EqualEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    // Literals.
    Identifier,
    String,
    Number,
    // Keywords.
    And,
    Class,
    Else,
    False,
    For,
    Fun,
    If,
    Nil,
    Or,
    Print,
    Return,
    Super,
    This,
    True,
    Var,
    While,
    Eof,
}

/// One token: its kind, the exact source text, and where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'src> {
    pub kind: TokenKind,
    /// The source text, e.g. `"hello"` (with quotes) or `3.14`.
    pub lexeme: &'src str,
    pub span: Span,
}

/// Iterates over the tokens of `source`, ending with one `Eof` token.
///
/// Errors (an unexpected character, an unterminated string) are yielded as
/// `Err` items and lexing continues afterwards, so one run reports every
/// lexical error instead of only the first.
#[derive(Debug, Clone)]
pub struct Lexer<'src> {
    src: &'src str,
    pos: usize,
    finished: bool,
}

impl<'src> Lexer<'src> {
    pub fn new(src: &'src str) -> Self {
        Self {
            src,
            pos: 0,
            finished: false,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos + 1).copied()
    }

    /// Consume the next byte if it is `expected`.
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_whitespace_and_comments(&mut self) {
        while let Some(c) = self.peek() {
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'/' if self.peek_next() == Some(b'/') => {
                    // A comment runs to the end of the line.
                    while self.peek().is_some_and(|c| c != b'\n') {
                        self.pos += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn token(&self, kind: TokenKind, start: usize) -> Token<'src> {
        Token {
            kind,
            lexeme: &self.src[start..self.pos],
            span: Span::new(start, self.pos),
        }
    }

    fn string(&mut self, start: usize) -> Result<Token<'src>, Diagnostic> {
        // Strings may span lines; there are no escape sequences in Lox.
        while self.peek().is_some_and(|c| c != b'"') {
            self.pos += 1;
        }
        if self.peek().is_none() {
            return Err(Diagnostic::new(
                "Unterminated string.",
                Span::new(start, self.pos),
            ));
        }
        self.pos += 1; // closing quote
        Ok(self.token(TokenKind::String, start))
    }

    fn number(&mut self, start: usize) -> Token<'src> {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        // A fractional part needs a digit after the dot: `1.` is `1` then `.`.
        if self.peek() == Some(b'.') && self.peek_next().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        self.token(TokenKind::Number, start)
    }

    fn identifier(&mut self, start: usize) -> Token<'src> {
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            self.pos += 1;
        }
        let kind = keyword(&self.src[start..self.pos]).unwrap_or(TokenKind::Identifier);
        self.token(kind, start)
    }
}

/// Keywords are matched after reading a whole identifier, so `orchid` is an
/// identifier, not `or` + `chid`.
fn keyword(text: &str) -> Option<TokenKind> {
    use TokenKind::*;
    Some(match text {
        "and" => And,
        "class" => Class,
        "else" => Else,
        "false" => False,
        "for" => For,
        "fun" => Fun,
        "if" => If,
        "nil" => Nil,
        "or" => Or,
        "print" => Print,
        "return" => Return,
        "super" => Super,
        "this" => This,
        "true" => True,
        "var" => Var,
        "while" => While,
        _ => return None,
    })
}

impl<'src> Iterator for Lexer<'src> {
    type Item = Result<Token<'src>, Diagnostic>;

    fn next(&mut self) -> Option<Self::Item> {
        use TokenKind::*;

        self.skip_whitespace_and_comments();
        let start = self.pos;
        let Some(c) = self.peek() else {
            if self.finished {
                return None;
            }
            self.finished = true;
            return Some(Ok(self.token(Eof, start)));
        };
        self.pos += 1;

        let kind = match c {
            b'(' => LeftParen,
            b')' => RightParen,
            b'{' => LeftBrace,
            b'}' => RightBrace,
            b',' => Comma,
            b'.' => Dot,
            b'-' => Minus,
            b'+' => Plus,
            b';' => Semicolon,
            b'/' => Slash,
            b'*' => Star,
            b'!' => {
                if self.eat(b'=') {
                    BangEqual
                } else {
                    Bang
                }
            }
            b'=' => {
                if self.eat(b'=') {
                    EqualEqual
                } else {
                    Equal
                }
            }
            b'>' => {
                if self.eat(b'=') {
                    GreaterEqual
                } else {
                    Greater
                }
            }
            b'<' => {
                if self.eat(b'=') {
                    LessEqual
                } else {
                    Less
                }
            }
            b'"' => return Some(self.string(start)),
            b'0'..=b'9' => return Some(Ok(self.number(start))),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => return Some(Ok(self.identifier(start))),
            _ => {
                // Report the whole character, not just its first byte:
                // `é` is 2 bytes in UTF-8.
                let ch = self.src[start..].chars().next().expect("not at end");
                self.pos = start + ch.len_utf8();
                return Some(Err(Diagnostic::new(
                    format!("Unexpected character '{ch}'."),
                    Span::new(start, self.pos),
                )));
            }
        };
        Some(Ok(self.token(kind, start)))
    }
}

/// Lex everything: all tokens (ending in `Eof`) plus all errors.
pub fn tokenize(src: &str) -> (Vec<Token<'_>>, Vec<Diagnostic>) {
    let mut tokens = Vec::new();
    let mut errors = Vec::new();
    for item in Lexer::new(src) {
        match item {
            Ok(token) => tokens.push(token),
            Err(err) => errors.push(err),
        }
    }
    (tokens, errors)
}

#[cfg(test)]
mod tests {
    use super::TokenKind::*;
    use super::*;

    fn kinds(src: &str) -> Vec<TokenKind> {
        let (tokens, errors) = tokenize(src);
        assert!(errors.is_empty(), "{errors:?}");
        tokens.iter().map(|t| t.kind).collect()
    }

    #[test]
    fn punctuation_and_operators() {
        assert_eq!(
            kinds("(){},.-+;/* ! != = == > >= < <="),
            [
                LeftParen,
                RightParen,
                LeftBrace,
                RightBrace,
                Comma,
                Dot,
                Minus,
                Plus,
                Semicolon,
                Slash,
                Star,
                Bang,
                BangEqual,
                Equal,
                EqualEqual,
                Greater,
                GreaterEqual,
                Less,
                LessEqual,
                Eof
            ]
        );
    }

    #[test]
    fn keywords_need_whole_words() {
        assert_eq!(
            kinds("or orchid var vary _x9"),
            [Or, Identifier, Var, Identifier, Identifier, Eof]
        );
    }

    #[test]
    fn numbers_strings_and_comments() {
        let (tokens, _) = tokenize("12 3.5 4. \"multi\nline\" // comment\nnil");
        let lexemes: Vec<_> = tokens.iter().map(|t| (t.kind, t.lexeme)).collect();
        assert_eq!(
            lexemes,
            [
                (Number, "12"),
                (Number, "3.5"),
                (Number, "4"),
                (Dot, "."),
                (String, "\"multi\nline\""),
                (Nil, "nil"),
                (Eof, ""),
            ]
        );
    }

    #[test]
    fn spans_are_byte_ranges() {
        let (tokens, _) = tokenize("var x;");
        assert_eq!(tokens[1].span, Span::new(4, 5));
        assert_eq!(tokens[3].span, Span::new(6, 6), "Eof is empty, at the end");
    }

    #[test]
    fn errors_are_reported_and_lexing_continues() {
        let (tokens, errors) = tokenize("1 @ é 2 \"open");
        let kinds: Vec<_> = tokens.iter().map(|t| t.kind).collect();
        assert_eq!(kinds, [Number, Number, Eof]);
        let messages: Vec<_> = errors
            .iter()
            .map(|e| (e.message.as_str(), e.span))
            .collect();
        assert_eq!(
            messages,
            [
                ("Unexpected character '@'.", Span::new(2, 3)),
                ("Unexpected character 'é'.", Span::new(4, 6)),
                ("Unterminated string.", Span::new(9, 14)),
            ]
        );
    }
}
