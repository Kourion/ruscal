#!/usr/bin/env bash
# Builds ruscal and installs it as `ruscal` on your PATH.
#
#   ./install.sh               build (release) and install to ~/.local/bin
#   ./install.sh --bin-dir D   install to D instead
#   ./install.sh --no-path     do not add the directory to PATH
#   ./install.sh --uninstall   remove the installed binary
#
# Run it again after pulling changes to rebuild and replace the binary.
set -euo pipefail

MIN_RUST="1.95"
BIN_DIR="${RUSCAL_BIN_DIR:-$HOME/.local/bin}"
EDIT_PATH=1
UNINSTALL=0
PROFILE="release"

usage() {
    sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --bin-dir)
            [ $# -ge 2 ] || { echo "install.sh: --bin-dir needs a directory" >&2; exit 2; }
            BIN_DIR="$2"
            shift 2
            ;;
        --bin-dir=*) BIN_DIR="${1#*=}"; shift ;;
        --no-path) EDIT_PATH=0; shift ;;
        --debug) PROFILE="debug"; shift ;;
        --uninstall) UNINSTALL=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "install.sh: unknown option $1 (see --help)" >&2; exit 2 ;;
    esac
done

case "$BIN_DIR" in
    "~"/*) BIN_DIR="$HOME/${BIN_DIR#"~/"}" ;;
esac
TARGET="$BIN_DIR/ruscal"

if [ "$UNINSTALL" -eq 1 ]; then
    if [ -e "$TARGET" ]; then
        rm -f "$TARGET"
        echo "removed $TARGET"
    else
        echo "nothing to remove: $TARGET does not exist"
    fi
    echo "Any PATH line install.sh added to your shell profile is left in place."
    exit 0
fi

cd "$(dirname "$0")"

# ----- prerequisites ------------------------------------------------------------

if ! command -v cargo >/dev/null 2>&1; then
    for env in "$HOME/.cargo/env"; do
        # shellcheck disable=SC1090
        [ -f "$env" ] && . "$env"
    done
fi
if ! command -v cargo >/dev/null 2>&1; then
    cat >&2 <<EOF
install.sh: cargo not found. Install Rust $MIN_RUST or newer first:
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
then open a new shell and run ./install.sh again.
EOF
    exit 1
fi

version_at_least() {
    # version_at_least HAVE WANT: HAVE >= WANT, comparing major.minor.patch
    local IFS=.
    local -a have=($1) want=($2)
    local i
    for i in 0 1 2; do
        local h="${have[$i]:-0}" w="${want[$i]:-0}"
        if ((10#$h > 10#$w)); then return 0; fi
        if ((10#$h < 10#$w)); then return 1; fi
    done
    return 0
}

RUST_VERSION="$(rustc --version 2>/dev/null | awk '{print $2}' | sed 's/-.*//')"
if [ -z "$RUST_VERSION" ] || ! version_at_least "$RUST_VERSION" "$MIN_RUST"; then
    echo "install.sh: ruscal needs Rust $MIN_RUST or newer, found ${RUST_VERSION:-none}." >&2
    echo "    rustup update stable" >&2
    exit 1
fi

# Not needed to build, only to analyse such projects. (grep without -q reads
# all its input: with pipefail, an early exit would fail the pipeline.)
if command -v rustup >/dev/null 2>&1 \
    && ! rustup component list --installed 2>/dev/null | grep '^rust-src' >/dev/null; then
    echo "note: to analyse Rust projects, also run: rustup component add rust-src"
fi
if ! ldconfig -p 2>/dev/null | grep 'libclang' >/dev/null \
    && [ -z "${LIBCLANG_PATH:-}" ] \
    && ! ls /usr/lib/llvm-*/lib/libclang*.so* >/dev/null 2>&1 \
    && ! ls /opt/homebrew/opt/llvm/lib/libclang.dylib /usr/local/opt/llvm/lib/libclang.dylib >/dev/null 2>&1; then
    echo "note: to analyse C++ projects, install libclang (sudo apt install clang libclang-dev)"
fi

# ----- build and install ----------------------------------------------------------

echo "building ruscal ($PROFILE, Rust $RUST_VERSION); the first build takes a few minutes"
if [ "$PROFILE" = "release" ]; then
    cargo build --release --locked
else
    cargo build --locked
fi

BUILT="target/$PROFILE/ruscal"
[ -f "$BUILT" ] || BUILT="$BUILT.exe"
mkdir -p "$BIN_DIR"
install -m 755 "$BUILT" "$TARGET"
echo "installed $TARGET"

# ----- PATH ---------------------------------------------------------------------

on_path() {
    case ":$PATH:" in
        *":$1:"*|*":$1/:"*) return 0 ;;
        *) return 1 ;;
    esac
}

if on_path "$BIN_DIR"; then
    echo "ruscal is ready: run 'ruscal path/to/project'"
    exit 0
fi

if [ "$EDIT_PATH" -eq 0 ]; then
    echo "$BIN_DIR is not on your PATH; add it, or run $TARGET"
    exit 0
fi

# Write $HOME as $HOME so the line keeps working if the home directory moves.
case "$BIN_DIR" in
    "$HOME"/*) SHOWN_DIR="\$HOME/${BIN_DIR#"$HOME"/}" ;;
    *) SHOWN_DIR="$BIN_DIR" ;;
esac
MARK="# added by ruscal's install.sh"

add_line() {
    # add_line FILE LINE: appends LINE (with the mark) unless FILE has it
    local file="$1" line="$2"
    if [ -f "$file" ] && grep -qF "$line" "$file"; then
        echo "$file already adds $SHOWN_DIR to PATH"
        return
    fi
    mkdir -p "$(dirname "$file")"
    printf '\n%s\n%s\n' "$MARK" "$line" >>"$file"
    echo "added $SHOWN_DIR to PATH in $file"
}

SHELL_NAME="$(basename "${SHELL:-sh}")"
case "$SHELL_NAME" in
    zsh) add_line "${ZDOTDIR:-$HOME}/.zshrc" "export PATH=\"$SHOWN_DIR:\$PATH\"" ;;
    bash) add_line "$HOME/.bashrc" "export PATH=\"$SHOWN_DIR:\$PATH\"" ;;
    fish) add_line "$HOME/.config/fish/config.fish" "fish_add_path \"$SHOWN_DIR\"" ;;
    *) add_line "$HOME/.profile" "export PATH=\"$SHOWN_DIR:\$PATH\"" ;;
esac
echo "Open a new shell (or run: export PATH=\"$BIN_DIR:\$PATH\"), then run 'ruscal path/to/project'."
