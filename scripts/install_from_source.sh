#!/usr/bin/env bash
# Build the Blowfish distribution (`bf` and `bf-analyzer`) from local sources,
# stage it into an install directory, and add it to your shell PATH.
#
# Usage:
#   ./scripts/install_from_source.sh [--install-dir DIR] [--no-path]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${BF_INSTALL_DIR:-$HOME/.blowfish}"
MODIFY_PATH=1

while [ "$#" -gt 0 ]; do
    case "$1" in
        --install-dir)
            shift
            INSTALL_DIR="${1:?missing path for --install-dir}"
            ;;
        --install-dir=*)
            INSTALL_DIR="${1#--install-dir=}"
            ;;
        --no-path)
            MODIFY_PATH=0
            ;;
        -h|--help)
            echo "Usage: $0 [--install-dir DIR] [--no-path]"
            echo "Builds bf and bf-analyzer in release mode, installs them to DIR (default: \$HOME/.blowfish), and adds DIR to PATH."
            exit 0
            ;;
        *)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
    esac
    shift
done

echo "Building Blowfish distribution from source..."
(
    cd "$REPO_ROOT"
    cargo build --release --locked -p bf-cli -p bf-analyzer
)

RELEASE_DIR="${REPO_ROOT}/target/release"
BF_BIN="${RELEASE_DIR}/bf"
ANALYZER_BIN="${RELEASE_DIR}/bf-analyzer"
if [ ! -x "$BF_BIN" ] || [ ! -x "$ANALYZER_BIN" ]; then
    echo "error: expected built binaries in ${RELEASE_DIR}" >&2
    exit 1
fi

TMP_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/bf-src-dist.XXXXXX")"
trap 'rm -rf "$TMP_STAGE"' EXIT

cp "$BF_BIN" "${TMP_STAGE}/bf"
cp "$ANALYZER_BIN" "${TMP_STAGE}/bf-analyzer"
chmod +x "${TMP_STAGE}/bf" "${TMP_STAGE}/bf-analyzer"
if [ -f "${REPO_ROOT}/docs/examples/index/hello.bf" ]; then
    cp "${REPO_ROOT}/docs/examples/index/hello.bf" "${TMP_STAGE}/hello.bf"
fi

mkdir -p "$(dirname "$INSTALL_DIR")"
rm -rf "$INSTALL_DIR"
mv "$TMP_STAGE" "$INSTALL_DIR"

if [ "$MODIFY_PATH" -eq 1 ] && [ "${BF_NO_MODIFY_PATH:-0}" != "1" ]; then
    OS="$(uname -s)"
    SHELL_NAME="$(basename "${SHELL:-sh}")"
    EXPORT_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
    PROFILE=""
    case "$SHELL_NAME" in
        zsh)  PROFILE="$HOME/.zshrc" ;;
        bash)
            if [ "$OS" = "Darwin" ]; then
                PROFILE="$HOME/.bash_profile"
            else
                PROFILE="$HOME/.bashrc"
            fi
            ;;
        fish)
            FISH_CONF="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
            mkdir -p "$(dirname "$FISH_CONF")"
            if [ ! -f "$FISH_CONF" ] || ! grep -Fq "$INSTALL_DIR" "$FISH_CONF"; then
                printf '\n# Blowfish toolchain\nfish_add_path "%s"\n' "$INSTALL_DIR" >> "$FISH_CONF"
                echo "  Added ${INSTALL_DIR} to ${FISH_CONF}."
            fi
            ;;
        *)    PROFILE="$HOME/.profile" ;;
    esac

    if [ -n "$PROFILE" ]; then
        touch "$PROFILE"
        if ! grep -Fq "$INSTALL_DIR" "$PROFILE"; then
            printf '\n# Blowfish toolchain\n%s\n' "$EXPORT_LINE" >> "$PROFILE"
            echo "  Added ${INSTALL_DIR} to ${PROFILE}."
        else
            echo "  ${INSTALL_DIR} is already in ${PROFILE}."
        fi
    fi
fi

INSTALLED_VERSION="$("${INSTALL_DIR}/bf" --version)"
echo ""
echo "Built and installed ${INSTALLED_VERSION} from source to ${INSTALL_DIR}"
echo "  bf          -> ${INSTALL_DIR}/bf"
echo "  bf-analyzer -> ${INSTALL_DIR}/bf-analyzer"
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo "Restart your shell or run:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
