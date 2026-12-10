#!/usr/bin/env bash
# Installs what ruscal needs, builds ruscal (release) and installs it as
# `ruscal` in ~/.local/bin, or in the directory given as the first argument
# or in $RUSCAL_BIN_DIR, and adds that directory to PATH in your shell's
# startup file when it is not there.
#
# What it needs: Rust, installed with rustup when cargo is missing; the C
# compiler cc, to build, whatever CC names; clang, whose libclang reads C++
# projects; and the OpenGL, X11, Wayland and xkbcommon libraries the window
# opens. apt, dnf or pacman installs the system packages that are missing,
# with sudo. Set RUSCAL_SKIP_PACKAGES=1 to install them yourself.
#
# Run it again after pulling changes to rebuild and replace the binary.
set -euo pipefail

BIN_DIR="${1:-${RUSCAL_BIN_DIR:-$HOME/.local/bin}}"
cd "$(dirname "$0")"

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi

# The system packages, per package manager, and how to tell one is installed.
if command -v apt-get >/dev/null 2>&1; then
    packages=(build-essential clang libgl1 libegl1 libxkbcommon-x11-0 libwayland-client0
        libwayland-egl1 libx11-6 libxcursor1 libxrandr2 libxi6)
    installed() { dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q "install ok installed"; }
    install_command=(apt-get install -y)
elif command -v dnf >/dev/null 2>&1; then
    packages=(gcc clang mesa-libGL mesa-libEGL libxkbcommon-x11 libwayland-client
        libwayland-egl libX11 libXcursor libXrandr libXi)
    installed() { rpm -q "$1" >/dev/null 2>&1; }
    install_command=(dnf install -y)
elif command -v pacman >/dev/null 2>&1; then
    packages=(gcc clang mesa libxkbcommon-x11 wayland libx11 libxcursor libxrandr libxi)
    installed() { pacman -Q "$1" >/dev/null 2>&1; }
    install_command=(pacman -S --needed --noconfirm)
else
    packages=()
fi
# rustup's installer is fetched with curl.
if ! command -v cargo >/dev/null 2>&1 && ! command -v curl >/dev/null 2>&1; then
    packages+=(curl)
fi

if [ "${RUSCAL_SKIP_PACKAGES:-0}" = 1 ]; then
    echo "skipping system packages (RUSCAL_SKIP_PACKAGES=1)"
elif [ -z "${install_command+set}" ]; then
    echo "install.sh: no apt, dnf or pacman here. Install a C compiler, clang, and the" >&2
    echo "OpenGL, X11, Wayland and xkbcommon libraries with your package manager${packages[*]:+, and curl}." >&2
else
    missing=()
    for package in "${packages[@]}"; do
        installed "$package" || missing+=("$package")
    done
    if [ "${#missing[@]}" -gt 0 ]; then
        sudo=()
        [ "$(id -u)" -eq 0 ] || sudo=(sudo)
        echo "installing system packages: ${missing[*]}"
        if [ "${install_command[0]}" = apt-get ]; then
            "${sudo[@]}" apt-get update -q || true
        fi
        if ! "${sudo[@]}" "${install_command[@]}" "${missing[@]}"; then
            echo "install.sh: could not install them; run: ${install_command[*]} ${missing[*]}" >&2
        fi
    fi
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "installing Rust with rustup (https://rustup.rs)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
        sh -s -- -y --profile minimal --component rust-src
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
elif command -v rustup >/dev/null 2>&1; then
    # rust-analyzer reads the standard library's source in Rust projects.
    rustup component add rust-src
fi

echo "building ruscal; the first build takes a few minutes"
# cc links ruscal, so cc also compiles its C parts (tree-sitter and its Python
# grammar), and c++ any C++, even when CC or CXX names another compiler:
# Intel's icx, for one, turns memcpy into calls to its own runtime
# (_intel_fast_memcpy), which cc does not link. The cc crate reads CC_<host>
# before HOST_CC and CC.
host="$(rustc -vV | sed -n 's/^host: //p')"
env "CC_$host=cc" "CXX_$host=c++" cargo build --release --locked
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
