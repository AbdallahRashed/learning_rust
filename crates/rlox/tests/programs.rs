//! Runs every `tests/programs/*.lox` file on **every engine** and checks
//! the output against the expectations written in the file itself:
//!
//! ```lox
//! print 1 + 2;     // expect: 3
//! print 1 + nil;   // expect runtime error: Operands must be two numbers or two strings.
//! ```
//!
//! Because the same programs run on the tree-walker and (from step 6d) the
//! bytecode VM, any behaviour difference between the engines fails the
//! test. This is called *differential testing*.

use std::fs;
use std::path::{Path, PathBuf};

use rlox::{Engine, RunError, run, with_big_stack};

#[derive(Debug, PartialEq)]
struct Outcome {
    output: Vec<String>,
    runtime_error: Option<String>,
}

/// Until step 6e the VM can't compile functions. Such programs are
/// reported as skipped on the VM instead of failing.
const NOT_YET: &str = "not supported by the VM yet";

fn expected(source: &str) -> Outcome {
    let mut output = Vec::new();
    let mut runtime_error = None;
    for line in source.lines() {
        if let Some((_, text)) = line.split_once("// expect: ") {
            output.push(text.to_owned());
        } else if let Some((_, text)) = line.split_once("// expect runtime error: ") {
            runtime_error = Some(text.to_owned());
        }
    }
    Outcome {
        output,
        runtime_error,
    }
}

/// `None` = skipped (uses a feature this engine doesn't support yet).
fn actual(source: String, engine: Engine) -> Option<Outcome> {
    // Deep recursion (the stack-overflow test) needs a big stack.
    with_big_stack(move || {
        let mut out = Vec::new();
        let result = run(&source, engine, &mut out);
        let runtime_error = match result {
            Ok(()) => None,
            Err(RunError::Runtime(err)) => Some(err.message),
            Err(RunError::Compile(errs)) if errs.iter().all(|e| e.message.contains(NOT_YET)) => {
                return None;
            }
            Err(RunError::Compile(errs)) => panic!("unexpected compile errors: {errs:?}"),
        };
        let output = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        Some(Outcome {
            output,
            runtime_error,
        })
    })
}

fn programs() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lox"))
        .collect();
    files.sort();
    files
}

#[test]
fn every_program_on_every_engine() {
    let files = programs();
    assert!(files.len() >= 10, "found only {} programs", files.len());

    // Collect all failures instead of stopping at the first, so one run
    // shows everything that's wrong.
    let mut failures = Vec::new();
    let mut skipped = Vec::new();
    for file in &files {
        let name = file.file_name().unwrap().to_string_lossy();
        let source = fs::read_to_string(file).unwrap();
        let want = expected(&source);
        for engine in Engine::ALL {
            match actual(source.clone(), engine) {
                None => skipped.push(format!("{name} on {engine:?}")),
                Some(got) if got != want => failures.push(format!(
                    "{name} on {engine:?}:\n  expected {want:?}\n       got {got:?}"
                )),
                Some(_) => {}
            }
        }
    }
    if !skipped.is_empty() {
        println!(
            "skipped (feature not implemented yet): {}",
            skipped.join(", ")
        );
    }
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n"));
}
