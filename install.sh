#!/bin/sh
set -eu

if ! command -v cargo >/dev/null 2>&1; then
    printf '%s\n' 'Cargo is required. Install stable Rust from https://rustup.rs/ and retry.' >&2
    exit 1
fi

checkout_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exec cargo install --locked --path "$checkout_dir" "$@"
