#!/bin/sh
# Copyright (C) MMVIII - MMXXVI Execute Software. All rights reserved.
# Build a self-contained Linux binary. A native Rust target and the matching
# C toolchain with static system libraries must already be installed.
set -eu
cd "$(dirname "$0")/.."
target=$(rustc -vV | sed -n 's/^host: //p')
case "$target" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
    *) echo "expected a native GNU/Linux x86_64 or aarch64 toolchain" >&2; exit 1 ;;
esac
export RUSTFLAGS="-C target-feature=+crt-static"
unset CARGO_ENCODED_RUSTFLAGS
cargo build --locked --release --target "$target" --bin exec-forge "$@"
binary="${CARGO_TARGET_DIR:-target}/$target/release/exec-forge"
headers="$(readelf -d "$binary")"
if printf '%s\n' "$headers" | grep -q '(NEEDED)'; then
    echo "unexpected dynamic library dependency" >&2
    exit 1
fi
"$binary" --version
sha256sum "$binary"
