# Step 0 — Workspace setup

## What this step does

It creates the skeleton every later step builds on:

```
learning_rust/
├── Cargo.toml        # workspace manifest (no code of its own)
├── Cargo.lock        # exact dependency versions (committed: we ship binaries)
├── crates/           # one directory per crate (package)
├── docs/             # one doc per step + ARCHITECTURE.md
└── target/           # build output, shared by all crates (git-ignored)
```

## Rust concepts

### Crates, packages, workspaces

- A **crate** is one compilation unit, either a library (`lib.rs`) or a
  binary (`main.rs`). It's similar to one `.a`/`.so` or one executable in C++.
- A **package** is a directory with a `Cargo.toml`. It holds at most one
  library crate and any number of binary crates.
- A **workspace** groups packages so they share a single `Cargo.lock` and
  `target/` directory. Each step adds its crate to `members` explicitly, so
  the diff for each step shows the new member line. (A glob such as
  `"crates/*"` also works, but Cargo rejects it while no crate matches yet.)

### Shared settings

`[workspace.package]` and `[workspace.lints]` set the edition, version and
lint levels once. Each crate opts in with `edition.workspace = true` and
`[lints] workspace = true`. Two lints are worth knowing:

- `unsafe_op_in_unsafe_fn = "deny"`: even inside an `unsafe fn`, each unsafe
  operation must be wrapped in its own `unsafe { }` block. This keeps every
  unsafe operation visible, which matters in step 5a when we call C APIs.
- `missing_debug_implementations`: every public type should derive `Debug`
  so it can be printed with `{:?}`.

### Editions

`edition = "2024"` chooses the language edition. Editions let Rust make
breaking syntax changes without splitting the ecosystem, because crates on
different editions still link together. C++ is the closest comparison
(`-std=c++17` vs `-std=c++20`), with one difference: in Rust, mixing
editions across crates is officially supported and guaranteed to work.

## C++ comparison

| Concern | C++ | Rust |
|---------|-----|------|
| Build system | CMake / Meson / Bazel (choose one, configure it) | Cargo (built-in, one convention) |
| Dependencies | vcpkg / Conan / git submodules / system packages | `cargo add foo`, from crates.io |
| Lockfile | Depends on the package manager | `Cargo.lock`, always |
| Formatting | clang-format + a config file | `cargo fmt` (rustfmt) |
| Linting | clang-tidy (separate setup) | `cargo clippy` |
| Tests | GoogleTest/Catch2 + CTest wiring | `#[test]` + `cargo test` |
| Docs | Doxygen | `cargo doc` (rustdoc; examples in docs are compiled and tested) |

In C++, a large part of starting a project is choosing tools and wiring them
together. Rust has one standard toolchain for building, testing, formatting
and linting, so every Rust project is laid out and built the same way.

## Try it

```sh
cargo metadata --format-version 1 --no-deps | head -c 300   # workspace info
```
