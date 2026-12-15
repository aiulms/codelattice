#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
features=tree-sitter-cangjie,tree-sitter-c,tree-sitter-cpp,tree-sitter-objc,tree-sitter-arkts
cargo build -p gitnexus-rust-core-cli --bin codelattice --example dev_bindings --features "$features"
mkdir -p target/dev-queries
for exe in target/debug/codelattice target/debug/examples/dev_bindings; do
    name="$(basename "$exe")"
    cp "$exe" "target/dev-queries/.$name.$$"
    mv "target/dev-queries/.$name.$$" "target/dev-queries/$name"
done
