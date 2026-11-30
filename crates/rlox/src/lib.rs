//! `rlox`: an implementation of (most of) the Lox language from Robert
//! Nystrom's *Crafting Interpreters*, built in stages:
//!
//! ```text
//! source ─► lexer ─► tokens
//! ```
//!
//! Every stage reports errors as [`diagnostic::Diagnostic`]s with a source
//! span, rendered like rustc's errors.

pub mod diagnostic;
pub mod lexer;
