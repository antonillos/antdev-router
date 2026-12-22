#!/bin/sh
set -eu

if [ "${1:-}" = "--no-mcp" ]; then
    shift
    install_mcp=no
else
    install_mcp=yes
fi

if ! command -v cargo >/dev/null 2>&1; then
    printf '%s\n' 'Cargo is required. Install stable Rust from https://rustup.rs/ and retry.' >&2
    exit 1
fi

checkout_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
if [ "$install_mcp" = no ]; then
    exec cargo install --locked --path "$checkout_dir" "$@"
fi

install_root=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-"$HOME/.cargo"}}
read_root=no
for argument do
    if [ "$read_root" = yes ]; then
        install_root=$argument
        read_root=no
        continue
    fi
    case "$argument" in
        --root) read_root=yes ;;
        --root=*) install_root=${argument#--root=} ;;
        --help|-h|--list) exec cargo install --locked --path "$checkout_dir" "$@" ;;
    esac
done
if [ "$read_root" = yes ] || [ -z "$install_root" ]; then
    printf '%s\n' 'A nonempty path is required for --root.' >&2
    exit 1
fi

# Pin the default via Cargo's environment so registration uses the same root.
CARGO_INSTALL_ROOT="$install_root" cargo install --locked --path "$checkout_dir" "$@"
binary=$(CDPATH= cd -- "$install_root/bin" && pwd -P)/antdev-router
if [ ! -x "$binary" ]; then
    printf 'Installed executable not found: %s\n' "$binary" >&2
    exit 1
fi

status=0
if command -v opencode >/dev/null 2>&1; then
    opencode mcp add antdev-router --global -- "$binary" mcp || status=1
else
    printf '%s\n' 'OpenCode CLI not found. Skipping OpenCode MCP registration.'
fi

if command -v codex >/dev/null 2>&1; then
    codex mcp add antdev-router -- "$binary" mcp || status=1
else
    printf '%s\n' 'Codex CLI not found. Skipping Codex MCP registration.'
fi

exit "$status"
