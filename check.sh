#!/bin/sh
# Everything CI runs, in one command.
set -e
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo run --locked --example bench -- --check
cargo run --locked --example licenses -- --check
