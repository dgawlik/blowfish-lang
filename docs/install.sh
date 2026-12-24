#!/usr/bin/env bash
#
# Blowfish standalone toolchain installer for Linux and macOS.
#
# Downloads a release tarball from GitHub Releases, verifies its SHA-256
# checksum against the published SHA256SUMS manifest, installs the self-
# contained bundle (bf, bf-analyzer, runtime/, and optional VS Code .vsix),
# and optionally adds the install directory to the user's shell PATH.
#
# Usage:
#   curl -fsSL https://dgawlik.github.io/blowfish-lang/install.sh | bash
#
# Environment variables:
#   BF_VERSION         Release version to install (default: 0.4.0; optional leading 'v').
#   BF_INSTALL_DIR     Destination directory (default: "$HOME/.blowfish").
#   BF_NO_MODIFY_PATH  Set to "1" to skip editing shell startup files.
#
# Requirements:
#   curl or wget, sha256sum or shasum, tar, awk, mktemp.
#   Windows users should run install.ps1 via PowerShell instead.

# Fail fast on command errors, unset variables, or failures inside pipelines.
set -euo pipefail

# Runs the complete installation workflow.
#
# Wrapping the entire script in main() ensures that when piped directly from
# curl/wget into bash, execution only begins after the full script is parsed,
# preventing partial-download hazards.
#
# Environment inputs:
#   BF_VERSION, BF_INSTALL_DIR, BF_NO_MODIFY_PATH, SHELL, TMPDIR,
#   XDG_CONFIG_HOME, HOME, PATH.
#
# Side effects:
#   - Downloads release artifacts into a temporary directory (removed on exit).
#   - Replaces BF_INSTALL_DIR with the extracted standalone toolchain.
#   - Appends a PATH entry to the detected shell profile unless disabled.
#   - Prints installation status, Gatekeeper guidance (macOS), and VS Code
#     extension instructions to stdout/stderr.
#
# Exits non-zero on unsupported platforms, missing tools, checksum mismatches,
# or unexpected archive layouts.
main() {
    local version="${BF_VERSION:-0.4.0}"
    # Accept both "0.4.0" and "v0.4.0" since release URLs prepend 'v'.
    version="${version#v}"
    local repo="dgawlik/blowfish-lang"
    local base_url="https://github.com/${repo}/releases/download/v${version}"

    local os arch platform
    os="$(uname -s)"
    arch="$(uname -m)"

    # Map uname OS/architecture aliases to release archive target triples.
    case "${os}:${arch}" in
        Linux:x86_64|Linux:amd64)
            platform="linux-x64"
            ;;
        Darwin:arm64|Darwin:aarch64)
            platform="darwin-arm64"
            ;;
        Darwin:x86_64|Darwin:amd64)
            platform="darwin-x64"
            ;;
        MINGW*:*|MSYS*:*|CYGWIN*:*)
            # Redirect POSIX compatibility layers on Windows to the native installer.
            echo "error: Windows detected. Run the PowerShell installer instead:" >&2
            echo "  irm https://dgawlik.github.io/blowfish-lang/install.ps1 | iex" >&2
            exit 1
            ;;
        *)
            echo "error: unsupported platform '${os} ${arch}'. Blowfish provides linux-x64, darwin-arm64, darwin-x64, win32-x64, and win32-arm64." >&2
            exit 1
            ;;
    esac

    local archive_name="bf-${version}-${platform}-standalone.tar.gz"
    local archive_url="${base_url}/${archive_name}"
    local sums_url="${base_url}/SHA256SUMS"
    local install_dir="${BF_INSTALL_DIR:-$HOME/.blowfish}"

    local downloader=""
    if command -v curl >/dev/null 2>&1; then
        downloader="curl"
    elif command -v wget >/dev/null 2>&1; then
        downloader="wget"
    else
        echo "error: curl or wget is required to download Blowfish." >&2
        exit 1
    fi

    # Downloads a remote file to a local path using the selected HTTP client.
    #
    # Arguments:
    #   $1  Source URL to fetch.
    #   $2  Destination file path to write.
    #
    # Follows redirects and fails silently on HTTP errors (curl -fsSL) or
    # suppresses progress output (wget -qO), aborting main() under set -e.
    download() {
        local url="$1"
        local dest="$2"
        if [ "$downloader" = "curl" ]; then
            curl -fsSL "$url" -o "$dest"
        else
            wget -qO "$dest" "$url"
        fi
    }

    local tmp_dir
    tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/bf-install.XXXXXX")"
    # Always remove the staging directory on exit, including error exits.
    trap 'rm -rf "$tmp_dir"' EXIT

    echo "Installing Blowfish ${version} (${platform})..."
    echo "  Downloading ${archive_name}..."
    download "$sums_url" "${tmp_dir}/SHA256SUMS"
    download "$archive_url" "${tmp_dir}/${archive_name}"

    # Match both text-mode ("<hash>  <file>") and binary-mode ("<hash> *<file>")
    # SHA256SUMS entries, normalizing the hex digest to lowercase for comparison.
    local expected_hash actual_hash
    expected_hash="$(awk -v name="$archive_name" '$2 == name || $2 == "*" name { print tolower($1); exit }' "${tmp_dir}/SHA256SUMS")"
    if [ -z "$expected_hash" ]; then
        echo "error: could not find checksum for '${archive_name}' in SHA256SUMS." >&2
        exit 1
    fi

    if command -v sha256sum >/dev/null 2>&1; then
        actual_hash="$(sha256sum "${tmp_dir}/${archive_name}" | awk '{ print tolower($1) }')"
    elif command -v shasum >/dev/null 2>&1; then
        actual_hash="$(shasum -a 256 "${tmp_dir}/${archive_name}" | awk '{ print tolower($1) }')"
    else
        echo "error: sha256sum or shasum is required to verify the download." >&2
        exit 1
    fi

    if [ "$actual_hash" != "$expected_hash" ]; then
        echo "error: SHA-256 mismatch for ${archive_name} (expected ${expected_hash}, got ${actual_hash})." >&2
        exit 1
    fi
    echo "  Verified SHA-256 checksum."

    mkdir -p "${tmp_dir}/extracted"
    tar -xzf "${tmp_dir}/${archive_name}" -C "${tmp_dir}/extracted"

    local source_dir="${tmp_dir}/extracted/bf-${version}-${platform}-standalone"
    if [ ! -f "${source_dir}/bf" ]; then
        echo "error: archive layout unexpected: bf not found in ${source_dir}." >&2
        exit 1
    fi

    # Ensure executables retain +x bits even if archive metadata stripped them.
    chmod +x "${source_dir}/bf" "${source_dir}/bf-analyzer"
    if [ -f "${source_dir}/runtime/zig" ]; then
        chmod +x "${source_dir}/runtime/zig"
    fi

    # Replace existing installation cleanly so runtime/ always stays matched to bf.
    mkdir -p "$(dirname "$install_dir")"
    rm -rf "$install_dir"
    mv "$source_dir" "$install_dir"

    # Persist install_dir on PATH for the user's default login/interactive shell.
    # Uses literal substring matching (grep -Fq) to stay idempotent on re-runs.
    if [ "${BF_NO_MODIFY_PATH:-0}" != "1" ]; then
        local export_line="export PATH=\"${install_dir}:\$PATH\""
        local shell_name profile=""
        shell_name="$(basename "${SHELL:-sh}")"
        case "$shell_name" in
            zsh)  profile="$HOME/.zshrc" ;;
            bash)
                # macOS terminal apps start login shells (.bash_profile), while Linux
                # desktop terminals typically start non-login interactive shells (.bashrc).
                if [ "$os" = "Darwin" ]; then
                    profile="$HOME/.bash_profile"
                else
                    profile="$HOME/.bashrc"
                fi
                ;;
            fish)
                local fish_conf="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
                mkdir -p "$(dirname "$fish_conf")"
                if [ ! -f "$fish_conf" ] || ! grep -Fq "$install_dir" "$fish_conf"; then
                    printf '\n# Blowfish toolchain\nfish_add_path "%s"\n' "$install_dir" >> "$fish_conf"
                    echo "  Added ${install_dir} to ${fish_conf}."
                fi
                profile=""
                ;;
            *)    profile="$HOME/.profile" ;;
        esac

        if [ -n "$profile" ]; then
            touch "$profile"
            if ! grep -Fq "$install_dir" "$profile"; then
                printf '\n# Blowfish toolchain\n%s\n' "$export_line" >> "$profile"
                echo "  Added ${install_dir} to ${profile}."
            fi
        fi
    fi

    # Smoke-test the installed binary; failure on macOS commonly indicates Gatekeeper quarantine.
    local installed_version=""
    if installed_version="$("${install_dir}/bf" --version 2>/dev/null)"; then
        echo ""
        echo "Installed ${installed_version} to ${install_dir}"
    else
        echo ""
        echo "Installed Blowfish ${version} to ${install_dir}"
        if [ "$os" = "Darwin" ]; then
            echo "macOS note: if Gatekeeper blocks launch, run:"
            echo "  xattr -dr com.apple.quarantine \"${install_dir}\""
        fi
    fi

    # Wrap PATH in colons so exact directory boundaries are matched (avoiding prefix false positives).
    case ":${PATH}:" in
        *":${install_dir}:"*) ;;
        *)
            echo "Restart your shell or run:"
            echo "  export PATH=\"${install_dir}:\$PATH\""
            ;;
    esac

    # Guard against SIGPIPE / non-zero exit under pipefail when no .vsix is bundled.
    local vsix
    vsix="$(find "$install_dir" -maxdepth 1 -name '*.vsix' | head -n 1 || true)"
    if [ -n "$vsix" ]; then
        echo "Optional VS Code extension: code --install-extension \"${vsix}\""
    fi
}

main "$@"
