//! The abstract syntax tree: what the parser produces and both back ends
//! (tree-walker and bytecode compiler) consume.
//!
//! Recursive types need indirection: an `Expr` can't contain an `Expr`
//! directly (it would have infinite size), so children are `Box<Expr>`
//! (one owned heap child) or `Vec<Expr>` (many).

use std::fmt;
use std::rc::Rc;

use crate::diagnostic::Span;

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Nil,
    Bool(bool),
    Number(f64),
    /// `Rc<str>`: a shared, immutable string. Cloning bumps a reference
    /// count instead of copying the text.
    Str(Rc<str>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Negate,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

/// `and`/`or` are separate from `BinaryOp` because they short-circuit: the
/// right operand may never be evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
}

/// A name in the source, with where it appears.
#[derive(Debug, Clone, PartialEq)]
pub struct Ident {
    pub name: Rc<str>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    /// The whole expression, used to underline runtime errors.
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Literal(Literal),
    Variable(Ident),
    Assign {
        target: Ident,
        value: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    Grouping(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Expression(Expr),
    Print(Expr),
    Var {
        name: Ident,
        init: Option<Expr>,
    },
    Block(Vec<Stmt>),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    /// `Rc`: the tree-walker's closures share the declaration instead of
    /// copying the whole body each time a closure is created.
    Function(Rc<FunctionDecl>),
    Return {
        value: Option<Expr>,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDecl {
    pub name: Ident,
    pub params: Vec<Ident>,
    pub body: Vec<Stmt>,
}

/// Lox number formatting: integers print without a fractional part
/// (`3`, not `3.0`), everything else uses Rust's shortest representation.
pub fn format_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        n.to_string()
    }
}

// ───────────── S-expression printer (`rlox ast`, parser tests) ─────────────

impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Literal::Nil => f.write_str("nil"),
            Literal::Bool(b) => write!(f, "{b}"),
            Literal::Number(n) => f.write_str(&format_number(*n)),
            Literal::Str(s) => write!(f, "{s:?}"),
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ExprKind::Literal(lit) => write!(f, "{lit}"),
            ExprKind::Variable(id) => f.write_str(&id.name),
            ExprKind::Assign { target, value } => write!(f, "(= {} {value})", target.name),
            ExprKind::Unary { op, operand } => {
                let op = match op {
                    UnaryOp::Negate => "-",
                    UnaryOp::Not => "!",
                };
                write!(f, "({op} {operand})")
            }
            ExprKind::Binary { op, left, right } => {
                let op = match op {
                    BinaryOp::Add => "+",
                    BinaryOp::Subtract => "-",
                    BinaryOp::Multiply => "*",
                    BinaryOp::Divide => "/",
                    BinaryOp::Equal => "==",
                    BinaryOp::NotEqual => "!=",
                    BinaryOp::Less => "<",
                    BinaryOp::LessEqual => "<=",
                    BinaryOp::Greater => ">",
                    BinaryOp::GreaterEqual => ">=",
                };
                write!(f, "({op} {left} {right})")
            }
            ExprKind::Logical { op, left, right } => {
                let op = match op {
                    LogicalOp::And => "and",
                    LogicalOp::Or => "or",
                };
                write!(f, "({op} {left} {right})")
            }
            ExprKind::Call { callee, args } => {
                write!(f, "(call {callee}")?;
                for arg in args {
                    write!(f, " {arg}")?;
                }
                f.write_str(")")
            }
            ExprKind::Grouping(inner) => write!(f, "(group {inner})"),
        }
    }
}

impl fmt::Display for Stmt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stmt::Expression(e) => write!(f, "{e}"),
            Stmt::Print(e) => write!(f, "(print {e})"),
            Stmt::Var { name, init: None } => write!(f, "(var {})", name.name),
            Stmt::Var {
                name,
                init: Some(e),
            } => write!(f, "(var {} {e})", name.name),
            Stmt::Block(stmts) => {
                f.write_str("(block")?;
                for s in stmts {
                    write!(f, " {s}")?;
                }
                f.write_str(")")
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                write!(f, "(if {cond} {then_branch}")?;
                if let Some(e) = else_branch {
                    write!(f, " {e}")?;
                }
                f.write_str(")")
            }
            Stmt::While { cond, body } => write!(f, "(while {cond} {body})"),
            Stmt::Function(decl) => {
                let params: Vec<&str> = decl.params.iter().map(|p| &*p.name).collect();
                write!(f, "(fun {} ({})", decl.name.name, params.join(" "))?;
                for s in &decl.body {
                    write!(f, " {s}")?;
                }
                f.write_str(")")
            }
            Stmt::Return { value: None, .. } => f.write_str("(return)"),
            Stmt::Return { value: Some(e), .. } => write!(f, "(return {e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_lox() {
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(-0.5), "-0.5");
        assert_eq!(format_number(1e20), "100000000000000000000");
        assert_eq!(format_number(f64::INFINITY), "inf");
    }
}
