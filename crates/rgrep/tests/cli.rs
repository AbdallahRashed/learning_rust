//! Integration tests: run the compiled `rgrep` binary like a user would.
//!
//! `assert_cmd` finds the binary that Cargo built for this test run,
//! `predicates` describes expected output, and `tempfile` gives each test
//! its own directory, deleted automatically (RAII) when the test ends.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;
use tempfile::TempDir;

fn rgrep() -> Command {
    Command::cargo_bin("rgrep").unwrap()
}

/// A small project tree:
///
/// ```text
/// src/main.rs      fn main() { println!("hello"); }
/// src/lib.rs       pub fn hello() {}
/// notes.txt        Hello world / goodbye
/// target/out.txt   hello from build output   (ignored by .gitignore)
/// .secret          hello hidden              (hidden)
/// data.bin         hello\0binary             (binary)
/// ```
fn project() -> TempDir {
    let dir = TempDir::new().unwrap();
    let write = |rel: &str, content: &[u8]| {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write("src/main.rs", b"fn main() { println!(\"hello\"); }\n");
    write("src/lib.rs", b"pub fn hello() {}\n");
    write("notes.txt", b"Hello world\ngoodbye\n");
    write("target/out.txt", b"hello from build output\n");
    write(".gitignore", b"target/\n");
    write(".secret", b"hello hidden\n");
    write("data.bin", b"hello\0binary\n");
    dir
}

/// Output lines, sorted (directory walk order isn't guaranteed).
fn sorted_lines(out: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(out)
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

fn run_in(dir: &Path, args: &[&str]) -> Vec<String> {
    let out = rgrep().current_dir(dir).args(args).output().unwrap();
    sorted_lines(&out.stdout)
}

#[test]
fn exit_codes_follow_grep() {
    let dir = project();
    rgrep()
        .current_dir(dir.path())
        .args(["goodbye", "notes.txt"])
        .assert()
        .code(0);
    rgrep()
        .current_dir(dir.path())
        .args(["nope", "notes.txt"])
        .assert()
        .code(1);
    rgrep()
        .current_dir(dir.path())
        .args(["(", "notes.txt"])
        .assert()
        .code(2)
        .stderr(contains("invalid pattern"));
    rgrep()
        .current_dir(dir.path())
        .args(["goodbye", "missing.txt", "notes.txt"])
        .assert()
        .code(2)
        .stdout("notes.txt:goodbye\n")
        .stderr(contains("missing.txt"));
}

#[test]
fn recursive_search_respects_gitignore_hidden_and_binary() {
    let dir = project();
    assert_eq!(
        run_in(dir.path(), &["hello", "."]),
        [
            "src/lib.rs:pub fn hello() {}",
            "src/main.rs:fn main() { println!(\"hello\"); }",
        ]
    );
}

#[test]
fn flags_widen_the_search() {
    let dir = project();
    let all = run_in(
        dir.path(),
        &["-l", "--hidden", "--no-ignore", "-a", "-i", "hello", "."],
    );
    assert_eq!(
        all,
        [
            ".secret",
            "data.bin",
            "notes.txt",
            "src/lib.rs",
            "src/main.rs",
            "target/out.txt"
        ]
    );
}

#[test]
fn explicit_binary_file_is_reported() {
    let dir = project();
    rgrep()
        .current_dir(dir.path())
        .args(["hello", "data.bin"])
        .assert()
        .code(1)
        .stderr(contains("binary file, skipped"));
}

#[test]
fn stdin_count_and_line_numbers() {
    rgrep()
        .args(["-c", "a"])
        .write_stdin("a\nb\na\n")
        .assert()
        .success()
        .stdout("2\n");
    rgrep()
        .args(["-n", "b"])
        .write_stdin("a\nb\n")
        .assert()
        .success()
        .stdout("2:b\n");
}

#[test]
fn colour_is_opt_in_when_not_a_terminal() {
    let dir = project();
    // Tests capture stdout (not a terminal), so `auto` means no colour.
    rgrep()
        .current_dir(dir.path())
        .args(["goodbye", "notes.txt"])
        .assert()
        .stdout("goodbye\n");
    rgrep()
        .current_dir(dir.path())
        .args(["--color=always", "good", "notes.txt"])
        .assert()
        .stdout("\x1b[1;31mgood\x1b[0mbye\n");
}

#[test]
fn conflicting_flags_are_a_usage_error() {
    rgrep()
        .args(["-c", "-q", "x"])
        .assert()
        .code(2)
        .stderr(contains("cannot be used with").and(contains("--quiet")));
}
