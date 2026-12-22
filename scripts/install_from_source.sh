#!/usr/bin/env bash
# install_from_source.sh — Build, stage, and install the Blowfish toolchain from
# a local source checkout.
#
# Responsibilities:
#   1. Compile the release binaries for `bf-cli` (`bf`, the CLI compiler, bundle,
#      audit, and test driver) and `bf-analyzer` (the persistent source-only
#      editor analysis worker) using the checked-in `Cargo.lock`.
#   2. Stage the binaries and optional sample file (`hello.bf`) into a temporary
#      directory, then replace the target install directory.
#   3. Optionally append the install directory to the user's shell startup file
#      so `bf` and `bf-analyzer` are discoverable on `PATH`.
#   4. Smoke-test the installed `bf` binary via `--version` and print next steps.
#
# Usage:
#   ./scripts/install_from_source.sh [--install-dir DIR] [--no-path] [-h|--help]
#
# Options:
#   --install-dir DIR   Override the destination directory (replaces DIR wholly;
#                       do not point this at a shared directory like /usr/local/bin).
#   --no-path           Skip updating shell profile files for PATH.
#   -h, --help          Print usage information and exit 0.
#
# Environment variables:
#   BF_INSTALL_DIR      Default install directory when --install-dir is omitted
#                       (default: $HOME/.blowfish).
#   BF_NO_MODIFY_PATH   When set to "1", suppresses shell profile edits (same
#                       effect as --no-path).
#   TMPDIR              Base directory for the temporary staging folder
#                       (default: /tmp).
#   SHELL               Determines which shell startup file to update.
#   XDG_CONFIG_HOME     Base directory for fish configuration when SHELL is fish
#                       (default: $HOME/.config).
#
# Exit codes:
#   0   Success (or --help displayed).
#   1   Expected release binaries were missing or non-executable after build.
#   2   Unknown CLI option passed.
#   >0  Propagated failure from Cargo, filesystem operations, or `bf --version`
#       under `set -euo pipefail`.
#
# Fail fast on command errors, unset variables, and failing pipeline stages.
set -euo pipefail

# ------------------------------------------------------------------------------
# Configuration defaults and repository root resolution
# ------------------------------------------------------------------------------
# Resolve the repository root relative to this script's location so the script
# works regardless of the caller's current working directory.
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${BF_INSTALL_DIR:-$HOME/.blowfish}"
MODIFY_PATH=1

# ------------------------------------------------------------------------------
# CLI argument parsing
# ------------------------------------------------------------------------------
# Supports both `--install-dir DIR` and `--install-dir=DIR`. Rejects unknown
# flags with exit code 2 rather than silently ignoring them.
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

# ------------------------------------------------------------------------------
# Release build and output verification
# ------------------------------------------------------------------------------
# Run Cargo in a subshell to avoid mutating this script's working directory.
# `--locked` guarantees reproducible builds against the repository Cargo.lock.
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

# ------------------------------------------------------------------------------
# Staging and installation
# ------------------------------------------------------------------------------
# Assemble the full distribution in a fresh temporary directory first so build
# or copy failures never leave a half-populated install directory. The EXIT trap
# removes leftover staging files on early failure (no-op once moved).
TMP_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/bf-src-dist.XXXXXX")"
trap 'rm -rf "$TMP_STAGE"' EXIT

cp "$BF_BIN" "${TMP_STAGE}/bf"
cp "$ANALYZER_BIN" "${TMP_STAGE}/bf-analyzer"
chmod +x "${TMP_STAGE}/bf" "${TMP_STAGE}/bf-analyzer"
if [ -f "${REPO_ROOT}/docs/examples/index/hello.bf" ]; then
    cp "${REPO_ROOT}/docs/examples/index/hello.bf" "${TMP_STAGE}/hello.bf"
fi

# Ensure the parent directory exists, then replace any previous installation.
# Note: `rm -rf` runs before `mv` so `mv` renames onto the target path rather
# than nesting TMP_STAGE inside an existing INSTALL_DIR. Consequently this swap
# is not strictly atomic, and any pre-existing contents in INSTALL_DIR are lost.
# If TMPDIR and INSTALL_DIR live on different filesystems, `mv` falls back to
# copy-and-remove automatically.
mkdir -p "$(dirname "$INSTALL_DIR")"
rm -rf "$INSTALL_DIR"
mv "$TMP_STAGE" "$INSTALL_DIR"

# ------------------------------------------------------------------------------
# Shell PATH configuration
# ------------------------------------------------------------------------------
# Skipped when disabled via either `--no-path` or `BF_NO_MODIFY_PATH=1`.
if [ "$MODIFY_PATH" -eq 1 ] && [ "${BF_NO_MODIFY_PATH:-0}" != "1" ]; then
    OS="$(uname -s)"
    SHELL_NAME="$(basename "${SHELL:-sh}")"
    EXPORT_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
    PROFILE=""
    case "$SHELL_NAME" in
        zsh)  PROFILE="$HOME/.zshrc" ;;
        bash)
            # On macOS terminal emulators start login shells (reading
            # .bash_profile), whereas Linux desktops typically open interactive
            # non-login shells (reading .bashrc).
            if [ "$OS" = "Darwin" ]; then
                PROFILE="$HOME/.bash_profile"
            else
                PROFILE="$HOME/.bashrc"
            fi
            ;;
        fish)
            # fish uses `fish_add_path` rather than POSIX `export PATH=...` and
            # stores config under XDG_CONFIG_HOME.
            FISH_CONF="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
            mkdir -p "$(dirname "$FISH_CONF")"
            # Use fixed-string matching (`-F`) so special characters in paths
            # are not treated as regex syntax.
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

# ------------------------------------------------------------------------------
# Post-install verification and summary
# ------------------------------------------------------------------------------
# Execute the installed binary to confirm it runs cleanly in its final location
# before printing paths and any remaining manual PATH instructions.
INSTALLED_VERSION="$("${INSTALL_DIR}/bf" --version)"
echo ""
echo "Built and installed ${INSTALLED_VERSION} from source to ${INSTALL_DIR}"
echo "  bf          -> ${INSTALL_DIR}/bf"
echo "  bf-analyzer -> ${INSTALL_DIR}/bf-analyzer"
# Wrap PATH in colons so substring matching checks whole directory entries.
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo "Restart your shell or run:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
