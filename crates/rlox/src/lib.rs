//! `rlox`: an implementation of (most of) the Lox language from Robert
//! Nystrom's *Crafting Interpreters*, built in stages:
//!
//! ```text
//!                                        ┌─► tree-walking interpreter (tree)
//! source ─► lexer ─► tokens ─► parser ─► AST
//!                                        └─► compiler ─► bytecode ─► VM (vm)
//! ```
//!
//! Every stage reports errors as [`diagnostic::Diagnostic`]s with a source
//! span, rendered like rustc's errors.
//!
//! ```
//! let mut out = Vec::new();
//! rlox::run("print 6 * 7;", rlox::Engine::Tree, &mut out).unwrap();
//! assert_eq!(out, b"42\n");
//! ```

pub mod ast;
pub mod diagnostic;
pub mod lexer;
pub mod parser;
pub mod tree;
pub mod vm;

use std::io::Write;

use diagnostic::Diagnostic;

/// Which back end executes the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// Walk the AST directly (step 6c).
    Tree,
    /// Compile to bytecode and run it on a stack VM (steps 6d/6e).
    Vm,
}

impl Engine {
    /// Every engine, for tests that check they all agree.
    pub const ALL: [Engine; 2] = [Engine::Tree, Engine::Vm];
}

/// Why a program didn't run to completion.
#[derive(Debug)]
pub enum RunError {
    /// Syntax (or other compile-time) errors: nothing was executed.
    Compile(Vec<Diagnostic>),
    /// Execution started and stopped at this error.
    Runtime(Diagnostic),
}

/// Parse and run a whole program with a fresh interpreter, writing
/// `print` output to `out`.
pub fn run(source: &str, engine: Engine, out: &mut dyn Write) -> Result<(), RunError> {
    let program = parser::parse(source).map_err(RunError::Compile)?;
    match engine {
        Engine::Tree => tree::Interpreter::new(out)
            .interpret(&program)
            .map_err(RunError::Runtime),
        Engine::Vm => {
            let script = vm::compile(&program).map_err(RunError::Compile)?;
            vm::Vm::new(out).run(script).map_err(RunError::Runtime)
        }
    }
}

/// Stack size for running Lox code: deep Lox recursion means deep Rust
/// recursion in the tree-walker (several Rust frames per Lox call).
pub const STACK_SIZE: usize = 256 << 20;

/// Run `f` on a new thread with a [`STACK_SIZE`] stack and wait for it.
///
/// The main thread's stack (8 MiB) and test threads' (2 MiB) are too
/// small for `MAX_CALL_DEPTH` nested Lox calls in a debug build.
pub fn with_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(f)
        .expect("failed to spawn interpreter thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
