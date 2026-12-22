#!/usr/bin/env bash
#
# Blowfish standalone toolchain installer for Linux and macOS.
#
# Downloads a versioned standalone release archive from GitHub Releases,
# verifies its SHA-256 digest against the release's SHA256SUMS manifest,
# extracts it into the target directory, and optionally adds that directory
# to the user's shell PATH configuration.
#
# Usage:
#   curl -fsSL https://dgawlik.github.io/blowfish-lang/install.sh | bash
#
# Supported platforms:
#   linux-x64, darwin-arm64, darwin-x64
#   (Windows users are directed to docs/install.ps1.)
#
# Environment variables:
#   BF_VERSION          Release version to install (default: 0.4.0; optional
#                       leading 'v' is stripped).
#   BF_INSTALL_DIR      Destination directory (default: $HOME/.blowfish).
#   BF_NO_MODIFY_PATH   Set to 1 to skip editing shell startup files.
#   TMPDIR              Base directory for temporary download/extraction staging
#                       (default: /tmp).
#   XDG_CONFIG_HOME     Base config directory used for fish config resolution
#                       (default: $HOME/.config).
#
# Requirements:
#   - curl or wget
#   - sha256sum or shasum
#   - tar, awk, mktemp, grep, find
#
# Exits non-zero on unsupported platforms, missing tools, download failures,
# checksum mismatches, or unexpected archive layouts.
set -euo pipefail

# Entry point for the installer.
#
# Wrapped in a function and called at the bottom of the script so that when
# piped into `bash` (e.g. `curl ... | bash`), execution only begins once the
# entire script has been downloaded.
#
# Arguments:
#   "$@"  Unused; forwarded for standard script entry-point convention.
#
# Side effects:
#   - Creates and removes a temporary working directory under $TMPDIR or /tmp.
#   - Replaces $BF_INSTALL_DIR (or $HOME/.blowfish) with the extracted release.
#   - Appends a PATH entry to the detected shell profile unless
#     BF_NO_MODIFY_PATH=1 or the directory is already referenced in that file.
#   - Prints progress, verification status, and post-install notes to stdout;
#     errors go to stderr.
main() {
    # Accept both "0.4.0" and "v0.4.0" from callers while building a uniform URL.
    local version="${BF_VERSION:-0.4.0}"
    version="${version#v}"
    local repo="dgawlik/blowfish-lang"
    local base_url="https://github.com/${repo}/releases/download/v${version}"

    local os arch platform
    os="$(uname -s)"
    arch="$(uname -m)"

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
        # POSIX-like shells on Windows should use the native Windows archive
        # and installer rather than a Unix tarball.
        MINGW*:*|MSYS*:*|CYGWIN*:*)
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

    # Downloads a URL to a local file using whichever HTTP client was detected
    # in the enclosing scope ($downloader: "curl" or "wget").
    #
    # Arguments:
    #   $1  Source URL to fetch (follows redirects, fails on HTTP errors).
    #   $2  Destination file path.
    download() {
        local url="$1"
        local dest="$2"
        if [ "$downloader" = "curl" ]; then
            curl -fsSL "$url" -o "$dest"
        else
            wget -qO "$dest" "$url"
        fi
    }

    # Always clean up staged downloads and extracted files on exit or error.
    local tmp_dir
    tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/bf-install.XXXXXX")"
    trap 'rm -rf "$tmp_dir"' EXIT

    echo "Installing Blowfish ${version} (${platform})..."
    echo "  Downloading ${archive_name}..."
    download "$sums_url" "${tmp_dir}/SHA256SUMS"
    download "$archive_url" "${tmp_dir}/${archive_name}"

    # Verify SHA-256 against the release SHA256SUMS file.
    # Match both text-mode ("hash  file") and binary-mode ("hash *file") entries
    # and lowercase digests so comparison is independent of tool formatting.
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

    # Validate the archive layout before touching any existing installation.
    local source_dir="${tmp_dir}/extracted/bf-${version}-${platform}-standalone"
    if [ ! -f "${source_dir}/bf" ]; then
        echo "error: archive layout unexpected: bf not found in ${source_dir}." >&2
        exit 1
    fi

    chmod +x "${source_dir}/bf" "${source_dir}/bf-analyzer"
    if [ -f "${source_dir}/runtime/zig" ]; then
        chmod +x "${source_dir}/runtime/zig"
    fi

    # Replace existing installation cleanly so no stale files linger and
    # runtime/ always stays beside bf.
    mkdir -p "$(dirname "$install_dir")"
    rm -rf "$install_dir"
    mv "$source_dir" "$install_dir"

    # Persist the install directory on PATH idempotently using fixed-string
    # matching so re-running the installer does not duplicate profile entries.
    if [ "${BF_NO_MODIFY_PATH:-0}" != "1" ]; then
        local export_line="export PATH=\"${install_dir}:\$PATH\""
        local shell_name profile=""
        shell_name="$(basename "${SHELL:-sh}")"
        case "$shell_name" in
            zsh)  profile="$HOME/.zshrc" ;;
            bash)
                # macOS terminal emulators start login shells (reading
                # .bash_profile), whereas Linux desktops typically start
                # non-login interactive shells (reading .bashrc).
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

    # Smoke-test the installed binary; on macOS a failure is commonly caused
    # by Gatekeeper quarantine attributes on downloaded binaries.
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

    case ":${PATH}:" in
        *":${install_dir}:"*) ;;
        *)
            echo "Restart your shell or run:"
            echo "  export PATH=\"${install_dir}:\$PATH\""
            ;;
    esac

    # Surface the optional bundled VS Code extension without failing under
    # `set -euo pipefail` when none is present in the release archive.
    local vsix
    vsix="$(find "$install_dir" -maxdepth 1 -name '*.vsix' | head -n 1 || true)"
    if [ -n "$vsix" ]; then
        echo "Optional VS Code extension: code --install-extension \"${vsix}\""
    fi
}

main "$@"
