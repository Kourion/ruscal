#!/usr/bin/env bash
# Builds ruscal (release) and installs it as `ruscal` in ~/.local/bin, or in
# the directory given as the first argument or in $RUSCAL_BIN_DIR, and adds
# that directory to PATH in your shell's startup file when it is not there.
# Run it again after pulling changes to rebuild and replace the binary.
set -euo pipefail

BIN_DIR="${1:-${RUSCAL_BIN_DIR:-$HOME/.local/bin}}"
cd "$(dirname "$0")"

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi
if ! command -v cargo >/dev/null 2>&1; then
    echo "install.sh: cargo not found; install Rust first: https://rustup.rs" >&2
    exit 1
fi

echo "building ruscal; the first build takes a few minutes"
cargo build --release --locked
mkdir -p "$BIN_DIR"
install -m 755 target/release/ruscal "$BIN_DIR/ruscal"
echo "installed $BIN_DIR/ruscal"

case ":$PATH:" in
    *":$BIN_DIR:"*)
        echo "ruscal is ready: run 'ruscal path/to/project'"
        exit 0
        ;;
esac

case "$(basename "${SHELL:-sh}")" in
    zsh) profile="${ZDOTDIR:-$HOME}/.zshrc"; line="export PATH=\"$BIN_DIR:\$PATH\"" ;;
    bash) profile="$HOME/.bashrc"; line="export PATH=\"$BIN_DIR:\$PATH\"" ;;
    fish) profile="$HOME/.config/fish/config.fish"; line="fish_add_path \"$BIN_DIR\"" ;;
    *) profile="$HOME/.profile"; line="export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac
if ! grep -qsF "$line" "$profile"; then
    mkdir -p "$(dirname "$profile")"
    printf '\n# added by ruscal install.sh\n%s\n' "$line" >>"$profile"
    echo "added $BIN_DIR to PATH in $profile"
fi
echo "Open a new shell (or run: export PATH=\"$BIN_DIR:\$PATH\"), then run 'ruscal path/to/project'."
