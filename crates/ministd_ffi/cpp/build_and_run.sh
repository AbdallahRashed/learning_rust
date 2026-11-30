#!/usr/bin/env bash
# Build the Rust shared library, compile the C++ program against it with
# AddressSanitizer + UndefinedBehaviorSanitizer, and run it.
#
#   crates/ministd_ffi/cpp/build_and_run.sh
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
lib_dir="$root/target/release"

cargo build --quiet --release --manifest-path "$root/Cargo.toml" -p ministd_ffi

out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
# -fsanitize: check the C++ side (and every malloc/free, including Rust's,
# which go through the same intercepted allocator) for memory errors.
# -Wl,-rpath: find libministd_ffi.so at run time without LD_LIBRARY_PATH.
g++ -std=c++20 -O1 -g -Wall -Wextra -Werror -fsanitize=address,undefined \
    -I "$here/../include" "$here/main.cpp" \
    -L "$lib_dir" -lministd_ffi -Wl,-rpath,"$lib_dir" \
    -o "$out/ministd_demo"

"$out/ministd_demo"
