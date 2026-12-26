#!/bin/sh
# Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --release --all-targets -- --include-ignored
scripts/release-linux.sh
host="$(rustc -vV | sed -n 's/^host: //p')"
binary="${CARGO_TARGET_DIR:-target}/$host/release/exec-forge"
python3 -I -B scripts/bench.py "$binary" --files 100
