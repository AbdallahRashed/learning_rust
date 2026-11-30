//! The parser: tokens → AST, by **recursive descent**.
//!
//! Each grammar rule is one method, and lower-precedence rules call
//! higher-precedence ones:
//!
//! ```text
//! expression → assignment → or → and → equality → comparison → term → factor → unary → call → primary
//! ```
//!
//! So `1 + 2 * 3` parses as `(+ 1 (* 2 3))`: `term` asks `factor` for its
//! operands, and `factor` grabs `2 * 3` first.
//!
//! **Error recovery:** a syntax error inside a statement is recorded, then
//! the parser *synchronizes*: it skips tokens up to the next statement
//! boundary and continues. One run reports several independent errors
//! instead of stopping at the first, without a cascade of follow-up errors.

use std::rc::Rc;

use crate::ast::{
    BinaryOp, Expr, ExprKind, FunctionDecl, Ident, Literal, LogicalOp, Stmt, UnaryOp,
};
use crate::diagnostic::Diagnostic;
use crate::lexer::{Token, TokenKind, tokenize};

/// Lox's limit (the bytecode VM stores argument counts in one byte).
const MAX_ARGS: usize = 255;

/// Parse a whole program. Returns every lexical and syntax error, sorted
/// by position.
pub fn parse(source: &str) -> Result<Vec<Stmt>, Vec<Diagnostic>> {
    let (tokens, lex_errors) = tokenize(source);
    let mut parser = Parser {
        tokens,
        pos: 0,
        errors: lex_errors,
        function_depth: 0,
    };
    let program = parser.program();
    if parser.errors.is_empty() {
        Ok(program)
    } else {
        parser.errors.sort_by_key(|e| e.span.start);
        Err(parser.errors)
    }
}

/// Inside the parser, `?` propagates a syntax error up to `declaration()`,
/// which records it and synchronizes.
type PResult<T> = Result<T, Diagnostic>;

struct Parser<'src> {
    tokens: Vec<Token<'src>>,
    pos: usize,
    errors: Vec<Diagnostic>,
    /// > 0 while parsing a function body (for "return at top level").
    function_depth: usize,
}

impl<'src> Parser<'src> {
    // ───────────────────────── token helpers ─────────────────────────

    fn peek(&self) -> Token<'src> {
        self.tokens[self.pos]
    }

    fn previous(&self) -> Token<'src> {
        self.tokens[self.pos - 1]
    }

    fn at_end(&self) -> bool {
        self.peek().kind == TokenKind::Eof
    }

    fn advance(&mut self) -> Token<'src> {
        if !self.at_end() {
            self.pos += 1;
        }
        self.previous()
    }

    fn check(&self, kind: TokenKind) -> bool {
        self.peek().kind == kind
    }

    /// Consume the next token if it is one of `kinds`.
    fn eat(&mut self, kinds: &[TokenKind]) -> Option<Token<'src>> {
        if kinds.contains(&self.peek().kind) {
            Some(self.advance())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: TokenKind, message: &str) -> PResult<Token<'src>> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(self.error_at_current(message))
        }
    }

    fn error_at_current(&self, message: &str) -> Diagnostic {
        let token = self.peek();
        let at = if token.kind == TokenKind::Eof {
            "end".to_owned()
        } else {
            format!("'{}'", token.lexeme)
        };
        Diagnostic::new(format!("{message} (found {at})"), token.span)
    }

    fn ident(token: Token<'_>) -> Ident {
        Ident {
            name: token.lexeme.into(),
            span: token.span,
        }
    }

    /// Skip to the start of the next statement after an error.
    fn synchronize(&mut self) {
        use TokenKind::*;
        while !self.at_end() {
            if self.advance().kind == Semicolon {
                return;
            }
            if matches!(
                self.peek().kind,
                Class | Fun | Var | For | If | While | Print | Return
            ) {
                return;
            }
        }
    }

    // ───────────────────────── declarations ─────────────────────────

    fn program(&mut self) -> Vec<Stmt> {
        let mut stmts = Vec::new();
        while !self.at_end() {
            if let Some(stmt) = self.declaration() {
                stmts.push(stmt);
            }
        }
        stmts
    }

    /// The error-recovery boundary: errors below are recorded here.
    fn declaration(&mut self) -> Option<Stmt> {
        let result = if self.eat(&[TokenKind::Var]).is_some() {
            self.var_declaration()
        } else if self.eat(&[TokenKind::Fun]).is_some() {
            self.function().map(|f| Stmt::Function(Rc::new(f)))
        } else if self.check(TokenKind::Class) {
            Err(Diagnostic::new(
                "Classes are not supported by rlox (see the exercises).",
                self.advance().span,
            ))
        } else {
            self.statement()
        };
        match result {
            Ok(stmt) => Some(stmt),
            Err(err) => {
                self.errors.push(err);
                self.synchronize();
                None
            }
        }
    }

    fn var_declaration(&mut self) -> PResult<Stmt> {
        let name = Self::ident(self.expect(TokenKind::Identifier, "Expect variable name.")?);
        let init = if self.eat(&[TokenKind::Equal]).is_some() {
            Some(self.expression()?)
        } else {
            None
        };
        self.expect(
            TokenKind::Semicolon,
            "Expect ';' after variable declaration.",
        )?;
        Ok(Stmt::Var { name, init })
    }

    fn function(&mut self) -> PResult<FunctionDecl> {
        let name = Self::ident(self.expect(TokenKind::Identifier, "Expect function name.")?);
        self.expect(TokenKind::LeftParen, "Expect '(' after function name.")?;
        let mut params = Vec::new();
        if !self.check(TokenKind::RightParen) {
            loop {
                let param = self.expect(TokenKind::Identifier, "Expect parameter name.")?;
                if params.len() == MAX_ARGS {
                    self.errors.push(Diagnostic::new(
                        "Can't have more than 255 parameters.",
                        param.span,
                    ));
                }
                params.push(Self::ident(param));
                if self.eat(&[TokenKind::Comma]).is_none() {
                    break;
                }
            }
        }
        self.expect(TokenKind::RightParen, "Expect ')' after parameters.")?;
        self.expect(TokenKind::LeftBrace, "Expect '{' before function body.")?;

        self.function_depth += 1;
        let body = self.block();
        self.function_depth -= 1;
        Ok(FunctionDecl {
            name,
            params,
            body: body?,
        })
    }

    // ───────────────────────── statements ─────────────────────────

    fn statement(&mut self) -> PResult<Stmt> {
        use TokenKind::*;
        let Some(keyword) = self.eat(&[Print, LeftBrace, If, While, For, Return]) else {
            let expr = self.expression()?;
            self.expect(Semicolon, "Expect ';' after expression.")?;
            return Ok(Stmt::Expression(expr));
        };
        match keyword.kind {
            Print => {
                let value = self.expression()?;
                self.expect(Semicolon, "Expect ';' after value.")?;
                Ok(Stmt::Print(value))
            }
            LeftBrace => Ok(Stmt::Block(self.block()?)),
            If => self.if_statement(),
            While => {
                self.expect(LeftParen, "Expect '(' after 'while'.")?;
                let cond = self.expression()?;
                self.expect(RightParen, "Expect ')' after condition.")?;
                let body = Box::new(self.statement()?);
                Ok(Stmt::While { cond, body })
            }
            For => self.for_statement(),
            Return => self.return_statement(keyword),
            _ => unreachable!("eat() only returns the kinds listed above"),
        }
    }

    /// The statements of a block; the `{` was already consumed.
    fn block(&mut self) -> PResult<Vec<Stmt>> {
        let mut stmts = Vec::new();
        while !self.check(TokenKind::RightBrace) && !self.at_end() {
            if let Some(stmt) = self.declaration() {
                stmts.push(stmt);
            }
        }
        self.expect(TokenKind::RightBrace, "Expect '}' after block.")?;
        Ok(stmts)
    }

    fn if_statement(&mut self) -> PResult<Stmt> {
        self.expect(TokenKind::LeftParen, "Expect '(' after 'if'.")?;
        let cond = self.expression()?;
        self.expect(TokenKind::RightParen, "Expect ')' after if condition.")?;
        let then_branch = Box::new(self.statement()?);
        // `else` binds to the nearest `if` (the "dangling else" rule).
        let else_branch = match self.eat(&[TokenKind::Else]) {
            Some(_) => Some(Box::new(self.statement()?)),
            None => None,
        };
        Ok(Stmt::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    /// `for` is *syntactic sugar*: it is rewritten ("desugared") into a
    /// `while` loop, so the back ends never see a `for`:
    ///
    /// ```text
    /// for (init; cond; incr) body   ⇒   { init; while (cond) { body; incr; } }
    /// ```
    fn for_statement(&mut self) -> PResult<Stmt> {
        use TokenKind::*;
        let for_span = self.previous().span;
        self.expect(LeftParen, "Expect '(' after 'for'.")?;

        let init = if self.eat(&[Semicolon]).is_some() {
            None
        } else if self.eat(&[Var]).is_some() {
            Some(self.var_declaration()?)
        } else {
            let expr = self.expression()?;
            self.expect(Semicolon, "Expect ';' after loop initializer.")?;
            Some(Stmt::Expression(expr))
        };

        let cond = if self.check(Semicolon) {
            Expr {
                kind: ExprKind::Literal(Literal::Bool(true)),
                span: for_span,
            }
        } else {
            self.expression()?
        };
        self.expect(Semicolon, "Expect ';' after loop condition.")?;

        let incr = if self.check(RightParen) {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(RightParen, "Expect ')' after for clauses.")?;

        let mut body = self.statement()?;
        if let Some(incr) = incr {
            body = Stmt::Block(vec![body, Stmt::Expression(incr)]);
        }
        let mut desugared = Stmt::While {
            cond,
            body: Box::new(body),
        };
        if let Some(init) = init {
            desugared = Stmt::Block(vec![init, desugared]);
        }
        Ok(desugared)
    }

    fn return_statement(&mut self, keyword: Token<'_>) -> PResult<Stmt> {
        if self.function_depth == 0 {
            // Record, but keep parsing: the rest of the statement is fine.
            self.errors.push(Diagnostic::new(
                "Can't return from top-level code.",
                keyword.span,
            ));
        }
        let value = if self.check(TokenKind::Semicolon) {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(TokenKind::Semicolon, "Expect ';' after return value.")?;
        Ok(Stmt::Return {
            value,
            span: keyword.span,
        })
    }

    // ───────────────────────── expressions ─────────────────────────

    fn expression(&mut self) -> PResult<Expr> {
        self.assignment()
    }

    /// Assignment is right-associative (`a = b = 1` is `a = (b = 1)`), and
    /// we only learn it *is* an assignment when we reach the `=`. So: parse
    /// the left side as an ordinary expression, then check that it's a
    /// valid target.
    fn assignment(&mut self) -> PResult<Expr> {
        let expr = self.or()?;
        let Some(equals) = self.eat(&[TokenKind::Equal]) else {
            return Ok(expr);
        };
        let value = self.assignment()?;
        match expr.kind {
            ExprKind::Variable(target) => Ok(Expr {
                span: target.span.to(value.span),
                kind: ExprKind::Assign {
                    target,
                    value: Box::new(value),
                },
            }),
            _ => {
                // Not fatal for parsing: report it and continue.
                self.errors.push(Diagnostic::new(
                    "Invalid assignment target.",
                    expr.span.to(equals.span),
                ));
                Ok(expr)
            }
        }
    }

    fn or(&mut self) -> PResult<Expr> {
        let mut expr = self.and()?;
        while self.eat(&[TokenKind::Or]).is_some() {
            let right = self.and()?;
            expr = logical(LogicalOp::Or, expr, right);
        }
        Ok(expr)
    }

    fn and(&mut self) -> PResult<Expr> {
        let mut expr = self.equality()?;
        while self.eat(&[TokenKind::And]).is_some() {
            let right = self.equality()?;
            expr = logical(LogicalOp::And, expr, right);
        }
        Ok(expr)
    }

    /// One method handles every left-associative binary precedence level:
    /// `next` parses the operands (a higher level), `ops` maps tokens to
    /// operators at *this* level.
    fn binary_level(
        &mut self,
        next: fn(&mut Self) -> PResult<Expr>,
        ops: &[(TokenKind, BinaryOp)],
    ) -> PResult<Expr> {
        let mut expr = next(self)?;
        loop {
            let kind = self.peek().kind;
            let Some(&(_, op)) = ops.iter().find(|(k, _)| *k == kind) else {
                return Ok(expr);
            };
            self.advance();
            let right = next(self)?;
            expr = Expr {
                span: expr.span.to(right.span),
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
            };
        }
    }

    fn equality(&mut self) -> PResult<Expr> {
        use TokenKind::*;
        self.binary_level(
            Self::comparison,
            &[
                (BangEqual, BinaryOp::NotEqual),
                (EqualEqual, BinaryOp::Equal),
            ],
        )
    }

    fn comparison(&mut self) -> PResult<Expr> {
        use TokenKind::*;
        self.binary_level(
            Self::term,
            &[
                (Greater, BinaryOp::Greater),
                (GreaterEqual, BinaryOp::GreaterEqual),
                (Less, BinaryOp::Less),
                (LessEqual, BinaryOp::LessEqual),
            ],
        )
    }

    fn term(&mut self) -> PResult<Expr> {
        use TokenKind::*;
        self.binary_level(
            Self::factor,
            &[(Minus, BinaryOp::Subtract), (Plus, BinaryOp::Add)],
        )
    }

    fn factor(&mut self) -> PResult<Expr> {
        use TokenKind::*;
        self.binary_level(
            Self::unary,
            &[(Slash, BinaryOp::Divide), (Star, BinaryOp::Multiply)],
        )
    }

    fn unary(&mut self) -> PResult<Expr> {
        let Some(op_token) = self.eat(&[TokenKind::Bang, TokenKind::Minus]) else {
            return self.call();
        };
        let op = if op_token.kind == TokenKind::Bang {
            UnaryOp::Not
        } else {
            UnaryOp::Negate
        };
        let operand = self.unary()?;
        Ok(Expr {
            span: op_token.span.to(operand.span),
            kind: ExprKind::Unary {
                op,
                operand: Box::new(operand),
            },
        })
    }

    fn call(&mut self) -> PResult<Expr> {
        let mut expr = self.primary()?;
        while self.eat(&[TokenKind::LeftParen]).is_some() {
            let mut args = Vec::new();
            if !self.check(TokenKind::RightParen) {
                loop {
                    let arg = self.expression()?;
                    if args.len() == MAX_ARGS {
                        self.errors.push(Diagnostic::new(
                            "Can't have more than 255 arguments.",
                            arg.span,
                        ));
                    }
                    args.push(arg);
                    if self.eat(&[TokenKind::Comma]).is_none() {
                        break;
                    }
                }
            }
            let paren = self.expect(TokenKind::RightParen, "Expect ')' after arguments.")?;
            expr = Expr {
                span: expr.span.to(paren.span),
                kind: ExprKind::Call {
                    callee: Box::new(expr),
                    args,
                },
            };
        }
        Ok(expr)
    }

    fn primary(&mut self) -> PResult<Expr> {
        use TokenKind::*;
        let token = self.peek();
        let kind = match token.kind {
            False => ExprKind::Literal(Literal::Bool(false)),
            True => ExprKind::Literal(Literal::Bool(true)),
            Nil => ExprKind::Literal(Literal::Nil),
            // The lexer guarantees the lexeme is digits with an optional
            // fraction, which always parses as f64.
            Number => ExprKind::Literal(Literal::Number(
                token.lexeme.parse().expect("lexer validated"),
            )),
            String => {
                let text = &token.lexeme[1..token.lexeme.len() - 1]; // strip quotes
                ExprKind::Literal(Literal::Str(text.into()))
            }
            Identifier => ExprKind::Variable(Self::ident(token)),
            LeftParen => {
                self.advance();
                let inner = self.expression()?;
                let close = self.expect(RightParen, "Expect ')' after expression.")?;
                return Ok(Expr {
                    kind: ExprKind::Grouping(Box::new(inner)),
                    span: token.span.to(close.span),
                });
            }
            This | Super => {
                return Err(Diagnostic::new(
                    "Classes are not supported by rlox (see the exercises).",
                    token.span,
                ));
            }
            _ => return Err(self.error_at_current("Expect expression.")),
        };
        self.advance();
        Ok(Expr {
            kind,
            span: token.span,
        })
    }
}

fn logical(op: LogicalOp, left: Expr, right: Expr) -> Expr {
    Expr {
        span: left.span.to(right.span),
        kind: ExprKind::Logical {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse and print each statement as an S-expression.
    fn sexp(src: &str) -> Vec<String> {
        parse(src)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn errors(src: &str) -> Vec<String> {
        parse(src)
            .unwrap_err()
            .into_iter()
            .map(|d| d.message)
            .collect()
    }

    #[test]
    fn precedence_and_associativity() {
        assert_eq!(
            sexp("1 + 2 * 3 - 4 / -5;"),
            ["(- (+ 1 (* 2 3)) (/ 4 (- 5)))"]
        );
        assert_eq!(
            sexp("a or b and !c == d < e;"),
            ["(or a (and b (== (! c) (< d e))))"]
        );
        assert_eq!(
            sexp("a = b = 3;"),
            ["(= a (= b 3))"],
            "assignment is right-associative"
        );
        assert_eq!(sexp("(1 + 2) * 3;"), ["(* (group (+ 1 2)) 3)"]);
        assert_eq!(
            sexp("f(1)(2, \"x\")();"),
            ["(call (call (call f 1) 2 \"x\"))"]
        );
    }

    #[test]
    fn statements() {
        assert_eq!(
            sexp("var x = 1; { print x; } if (x) print 1; else print 2; while (false) x = 2;"),
            [
                "(var x 1)",
                "(block (print x))",
                "(if x (print 1) (print 2))",
                "(while false (= x 2))",
            ]
        );
        assert_eq!(
            sexp("fun add(a, b) { return a + b; } fun f() { return; }"),
            ["(fun add (a b) (return (+ a b)))", "(fun f () (return))"]
        );
    }

    #[test]
    fn for_is_desugared_into_while() {
        assert_eq!(
            sexp("for (var i = 0; i < 3; i = i + 1) print i;"),
            ["(block (var i 0) (while (< i 3) (block (print i) (= i (+ i 1)))))"]
        );
        assert_eq!(sexp("for (;;) print 1;"), ["(while true (print 1))"]);
    }

    #[test]
    fn spans_cover_whole_expressions() {
        let src = "print 1 + foo(2);";
        let Stmt::Print(e) = &parse(src).unwrap()[0] else {
            panic!()
        };
        assert_eq!(&src[e.span.start..e.span.end], "1 + foo(2)");
    }

    #[test]
    fn recovers_and_reports_several_errors() {
        // Two broken statements, one good one in between: exactly two
        // errors, no cascade.
        assert_eq!(
            errors("var = 1;\nprint 2;\nprint (3;"),
            [
                "Expect variable name. (found '=')",
                "Expect ')' after expression. (found ';')"
            ]
        );
    }

    #[test]
    fn semantic_errors_found_while_parsing() {
        assert_eq!(errors("1 + 2 = 3;"), ["Invalid assignment target."]);
        assert_eq!(errors("return 1;"), ["Can't return from top-level code."]);
        assert_eq!(
            errors("class A {}"),
            ["Classes are not supported by rlox (see the exercises)."]
        );
        assert_eq!(errors("print"), ["Expect expression. (found end)"]);
    }

    #[test]
    fn lexer_and_parser_errors_are_merged_in_order() {
        assert_eq!(
            errors("print @;"),
            [
                "Unexpected character '@'.",
                "Expect expression. (found ';')"
            ]
        );
    }
}
