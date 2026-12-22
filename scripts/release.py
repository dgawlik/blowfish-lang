"""Build and package Cargo-free standalone Blowfish (BF) toolchains.

This release script produces self-contained distribution archives and matching
per-platform VS Code extension (``.vsix``) packages for all supported desktop
targets, along with a ``SHA256SUMS`` manifest under
``target/distributions/bf-<version>-standalone/``.

See ``scripts/RELEASE.md`` for host prerequisites, pinned toolchain downloads,
and manual validation steps.

Key behavior and constants:
    - ``VERSION`` and ``EXTENSION`` are read eagerly at import time from
      ``Cargo.toml`` and ``vscode/package.json``.
    - ``TARGETS`` maps distribution platform identifiers (e.g., ``linux-x64``)
      to their corresponding Rust target triples.
    - Each archive embeds precompiled runtime libraries, a platform linker
      (``zig`` on Linux/macOS, ``rust-lld.exe`` on Windows), required CRT or
      system stub libraries, and third-party licenses so users can run ``bf``,
      ``bf-analyzer``, native builds, ``--staticlib``, and ``extern "C"``
      programs without Rust, Cargo, or an external C compiler.
    - On Windows hosts, macOS ``bf`` linking delegates to
      ``scripts/darwin/link.py`` to avoid a Zig ``cc`` crash on the large
      compiler link, while Windows targets split between ``gnullvm``
      (``bf-standalone``) and MSVC (``bf-staticlib``, ``bf``, ``bf-analyzer``).

CLI modes:
    - Default: Build the VS Code host bundle, compile every target in
      ``TARGETS``, package archives and ``.vsix`` files, and refresh
      ``SHA256SUMS``.
    - ``--package-only``: Reuse existing target release artifacts and run only
      the VS Code build and packaging steps.
    - ``--macos-only``: Build and package only ``darwin-*`` targets while
      preserving existing Linux/Windows artifacts in ``SHA256SUMS``.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import sys
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile

# Repository paths and versions resolved eagerly from workspace manifests.
ROOT = Path(__file__).resolve().parents[1]
VSCODE = ROOT / "vscode"
CARGO = (ROOT / "Cargo.toml").read_text()
VERSION = tomllib.loads(CARGO)["workspace"]["package"]["version"]
EXTENSION = json.loads((VSCODE / "package.json").read_text())["version"]

# Supported release platform identifiers mapped to Rust target triples.
TARGETS = {
    "linux-x64": "x86_64-unknown-linux-musl",
    "win32-x64": "x86_64-pc-windows-msvc",
    "win32-arm64": "aarch64-pc-windows-msvc",
    "darwin-arm64": "aarch64-apple-darwin",
    "darwin-x64": "x86_64-apple-darwin",
}
OUTPUT = ROOT / "target" / "distributions" / f"bf-{VERSION}-standalone"


def run(*args, cwd=ROOT, **kwargs):
    """Run an external command and raise on a non-zero exit status.

    Args:
        *args: Executable name and command-line arguments passed to
            ``subprocess.run``.
        cwd: Working directory for the subprocess. Defaults to ``ROOT``.
        **kwargs: Additional keyword arguments forwarded to ``subprocess.run``
            (such as ``env``).

    Raises:
        subprocess.CalledProcessError: If the command exits with a non-zero
            status code.
        OSError: If the executable cannot be found or spawned.
    """
    subprocess.run(args, cwd=cwd, check=True, **kwargs)


def extension(stage, platform, analyzer, out):
    """Package a target-specific VS Code extension ``.vsix`` archive.

    Stages only the prebuilt ``analyzer`` binary and compiled extension assets
    into a temporary directory, strips ``scripts`` from ``package.json`` so
    ``vsce`` cannot trigger its host-building prepublish hook during
    cross-packaging, and invokes ``vsce package``.

    For Unix targets, the resulting ``.vsix`` zip is rewritten so the bundled
    analyzer carries ``0o755`` permissions even when packaged on Windows.

    Args:
        stage: Temporary staging directory path (``pathlib.Path``) where the
            per-platform folder and intermediate ``.vsix`` are created.
        platform: VS Code target identifier (for example, ``"linux-x64"`` or
            ``"win32-x64"``).
        analyzer: Path (``pathlib.Path``) to the compiled ``bf-analyzer``
            executable matching ``platform``.
        out: Destination ``pathlib.Path`` for the final ``.vsix`` archive.

    Raises:
        AssertionError: If the analyzer bytes inside the intermediate ``.vsix``
            do not match ``analyzer`` byte-for-byte.
        subprocess.CalledProcessError: If invoking ``vsce`` fails.
        OSError: If reading, copying, or writing staged files fails.
        zipfile.BadZipFile: If the intermediate ``.vsix`` archive is corrupt.
    """
    # Stage only the target's binary. vsce's normal prepublish hook builds a
    # host executable and must not overwrite it when cross-packaging.
    root = stage / platform
    (root / "dist").mkdir(parents=True)
    package = json.loads((VSCODE / "package.json").read_text())
    package.pop("scripts")
    (root / "package.json").write_text(json.dumps(package, indent=2))
    for name in ("README.md", ".vscodeignore", "language-configuration.json",
                 "dist/extension.js", "dist/server.js", "dist/THIRD_PARTY_NOTICES.txt"):
        shutil.copyfile(VSCODE / name, root / name)
    for folder in ("stdlib", "syntaxes"):
        shutil.copytree(VSCODE / folder, root / folder)
    shutil.copyfile(analyzer, root / "dist" / analyzer.name)
    raw = stage / f"{platform}.vsix"
    run("node", VSCODE / "node_modules/@vscode/vsce/vsce", "package",
        "--allow-missing-repository", "--skip-license", "--no-dependencies",
        "--target", platform, "--out", raw, cwd=root)
    # A Windows zip writer does not propagate Unix execute permissions, so
    # rewrite the entry metadata explicitly for POSIX targets.
    with zipfile.ZipFile(raw) as before, zipfile.ZipFile(out, "w") as after:
        binary = "extension/dist/" + analyzer.name
        assert before.read(binary) == analyzer.read_bytes()
        for item in before.infolist():
            if item.filename == binary and not platform.startswith("win32"):
                # Unix creator system (3) with regular-file 0755 mode bits.
                item.create_system = 3
                item.external_attr = (stat.S_IFREG | 0o755) << 16
            after.writestr(item, before.read(item))


def check_machine(path, platform):
    """Verify that an executable's binary header matches ``platform``.

    Inspects the initial bytes of ``path`` to confirm both container format and
    CPU architecture:
      - ``linux-x64``: ELF64 little-endian with x86-64 machine type (``0x3e``).
      - ``darwin-arm64`` / ``darwin-x64``: 64-bit thin Mach-O ``MH_EXECUTE``
        (file type ``2``) with matching CPU type (``ARM64`` or ``X86_64``).
      - ``win32-x64`` / ``win32-arm64``: MZ/PE executable header with AMD64
        (``0x8664``) or ARM64 (``0xaa64``) machine field.

    Args:
        path: Path (``pathlib.Path``) to the executable to inspect.
        platform: Release platform identifier from ``TARGETS``.

    Raises:
        ValueError: If the binary format or architecture does not match
            ``platform``.
        OSError: If ``path`` cannot be opened or read.
    """
    with path.open("rb") as f:
        header = f.read(64)
        if platform == "linux-x64":
            # ELF magic + ELFCLASS64 (02) + ELFDATA2LSB (01); e_machine at offset 18.
            valid = header[:6] == b"\x7fELF\x02\x01" and header[18:20] == b"\x3e\x00"
        elif platform.startswith("darwin"):
            # Little-endian MH_MAGIC_64 (0xfeedfacf), cputype at 4, filetype MH_EXECUTE (2) at 12.
            cpu = 0x0100000C if platform == "darwin-arm64" else 0x01000007
            valid = (header[:4] == bytes.fromhex("cffaedfe")
                     and int.from_bytes(header[4:8], "little") == cpu
                     and int.from_bytes(header[12:16], "little") == 2)
        else:
            # Follow PE header pointer (e_lfanew) at offset 60 to verify signature and COFF machine.
            f.seek(int.from_bytes(header[60:64], "little"))
            machine = b"\x64\x86" if platform == "win32-x64" else b"\x64\xaa"
            valid = header[:2] == b"MZ" and f.read(6) == b"PE\0\0" + machine
        if not valid:
            raise ValueError(f"{path} does not match {platform}")


def darwin_linker(platform, dest, tools, zig):
    """Extract the pinned Zig linker and Darwin ``libSystem`` stub files.

    Verifies the SHA-256 digest of the downloaded ``ziglang`` 0.14.1 macOS
    wheel matching ``platform``, extracts ``ziglang/zig`` and its license into
    ``dest`` (expecting ``dest/licenses`` to already exist), validates the
    binary's Mach-O architecture, and copies the Darwin ``libSystem`` stubs from
    the local Zig installation.

    Args:
        platform: Darwin target key (``"darwin-arm64"`` or ``"darwin-x64"``).
        dest: Target ``runtime/`` directory path (``pathlib.Path``).
        tools: Directory containing downloaded standalone tool artifacts
            (expected layout: ``<tools>/mac/ziglang-0.14.1-...-<arch>.whl``).
        zig: Root directory of the local ``ziglang`` package providing
            ``lib/libc/darwin``.

    Raises:
        KeyError: If ``platform`` is not a supported Darwin platform.
        ValueError: If the wheel SHA-256 digest does not match the pinned hash
            or if the extracted ``zig`` binary fails ``check_machine``.
        OSError: If reading the wheel or writing extracted files fails.
        zipfile.BadZipFile: If the wheel file is not a valid zip archive.
    """
    # The wheel is a convenient carrier for Zig. Only the executable, license
    # and Darwin libSystem stub are needed on the user's machine.
    arch, digest = {
        "darwin-arm64": ("arm64", "eae7d46746b8e80a4d1a8369b09f7a6aace973ee39207b1b63cfb6bb086e84dc"),
        "darwin-x64": ("x86_64", "7b880229c41e822c0388318de89dffe034a146ce44a7342b7e74b167329a67b9"),
    }[platform]
    wheel = tools / "mac" / f"ziglang-0.14.1-py3-none-macosx_12_0_{arch}.whl"
    if hashlib.sha256(wheel.read_bytes()).hexdigest() != digest:
        raise ValueError(f"Unexpected digest for {wheel}")
    with zipfile.ZipFile(wheel) as z:
        with z.open("ziglang/zig") as src, (dest / "zig").open("wb") as out:
            shutil.copyfileobj(src, out)
        (dest / "licenses/Zig.txt").write_bytes(z.read("ziglang/LICENSE"))
    check_machine(dest / "zig", platform)
    shutil.copytree(zig / "lib/libc/darwin", dest / "lib/libc/darwin")


def standalone_runtime(platform, triple, dest):
    """Populate a Cargo-free ``runtime/`` directory for a single target.

    Copies only precompiled runtime archives, a bundled linker, platform CRT /
    system stub libraries, and required third-party licenses so ``bf build``
    works offline without Rust, Cargo, or an external C toolchain:
      - All targets: Rust license texts and ``libbf_standalone.a``.
      - Darwin: ``libbf_staticlib.a`` plus pinned Zig binary and Darwin
        ``libSystem`` stubs via ``darwin_linker``.
      - Linux (musl): ``libbf_staticlib.a``, static Zig binary (providing
        ``ld.lld`` and ``ar``), musl/Zig licenses, and Rust's self-contained
        musl CRT objects and ``libc.a``/``libunwind.a``.
      - Windows: MSVC ``bf_staticlib.lib``, target-matched ``rust-lld.exe``
        (falling back to the isolated ``rust-x64`` toolchain when absent from
        the host sysroot), LLVM-MinGW CRT objects, ``libbuiltins.a``, Windows
        import libraries, and LLVM/MinGW licenses.

    Args:
        platform: Release platform identifier from ``TARGETS``.
        triple: Rust target triple corresponding to ``platform``.
        dest: Non-existent destination path (``pathlib.Path``) to create as
            the distribution's ``runtime/`` directory.

    Raises:
        FileExistsError: If ``dest`` already exists.
        subprocess.CalledProcessError: If ``rustc --print sysroot`` fails.
        ValueError: If a bundled linker fails architecture verification or a
            Darwin wheel checksum mismatches.
        OSError: If any required runtime, linker, CRT, or license file cannot
            be copied.
    """
    dest.mkdir()
    tools = ROOT / "target/standalone"
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    licenses = dest / "licenses"
    licenses.mkdir()
    for license in ("Apache-2.0", "MIT", "LLVM-exception"):
        shutil.copy(sysroot / "share/doc/rust/licenses" / (license + ".txt"), licenses)
    linux = platform == "linux-x64"
    # On Windows, bf-standalone is built against gnullvm so it links cleanly
    # against the bundled LLVM-MinGW CRT objects and import libraries.
    runtime_triple = triple.replace("msvc", "gnullvm")
    shutil.copy(ROOT / "target" / runtime_triple / "release/libbf_standalone.a", dest)
    zig = ROOT / "target/release-tools/ziglang"
    if platform.startswith("darwin"):
        shutil.copy(ROOT / "target" / triple / "release/libbf_staticlib.a", dest)
        darwin_linker(platform, dest, tools, zig)
    elif linux:
        shutil.copy(ROOT / "target" / triple / "release/libbf_staticlib.a", dest)
        # Zig's ld.lld and ar subcommands are contained in the static x86-64 binary.
        shutil.copy(tools / "ziglang/zig", dest)
        check_machine(dest / "zig", platform)
        shutil.copy(tools / "ziglang/LICENSE", licenses / "Zig.txt")
        shutil.copy(zig / "lib/libc/musl/COPYRIGHT", licenses / "musl.txt")
        crt = sysroot / "lib/rustlib" / triple / "lib/self-contained"
        for name in ("rcrt1.o", "crti.o", "crtbeginS.o", "libunwind.a",
                     "libc.a", "crtendS.o", "crtn.o"):
            shutil.copy(crt / name, dest)
    else:
        shutil.copy(ROOT / "target" / triple / "release/bf_staticlib.lib", dest)
        arch = triple.split("-")[0]
        linker = sysroot / "lib/rustlib" / triple / "bin/rust-lld.exe"
        # Non-host Windows targets (e.g., x64 when building on ARM64) supply
        # rust-lld.exe from an isolated rustup home under target/release-tools.
        if not linker.is_file():
            linker = (ROOT / "target/release-tools/rust-x64/toolchains" /
                      ("stable-" + triple) / "lib/rustlib" / triple / "bin/rust-lld.exe")
        check_machine(linker, platform)
        shutil.copy(linker, dest)
        mingw = tools / "llvm-mingw-20261215-ucrt-aarch64"
        crt = mingw / (arch + "-w64-mingw32/lib")
        shutil.copy(mingw / "LICENSE.TXT", licenses / "LLVM.txt")
        shutil.copy(zig / "lib/libc/mingw/COPYING", licenses / "MinGW.txt")
        shutil.copy(mingw / "lib/clang/23/lib/windows" / f"libclang_rt.builtins-{arch}.a",
                    dest / "libbuiltins.a")
        for name in ("crt2.o", "crtbegin.o", "crtend.o"):
            shutil.copy(crt / name, dest)
        for lib in ("mingw32", "unwind", "moldname", "mingwex", "msvcrt", "advapi32",
                    "shell32", "user32", "kernel32", "ntdll", "ws2_32", "bcrypt",
                    "bcryptprimitives", "userenv", "synchronization"):
            shutil.copy(crt / f"lib{lib}.a", dest)


def package(stage, platform, bindir, files):
    """Assemble and compress a standalone distribution for one platform.

    Creates ``<stage>/bf-<VERSION>-<platform>-standalone/`` containing the
    prebuilt ``runtime/``, architecture-verified ``bf`` and ``bf-analyzer``
    executables, the matching VS Code ``.vsix`` package, the ``hello.bf``
    example, and a generated ``README.txt``. Compresses the folder as
    ``.tar.gz`` on Unix (explicitly setting ``0o755`` permissions on
    directories and executables) or ``.zip`` on Windows, and appends both the
    standalone ``.vsix`` and the archive path to ``files``.

    Args:
        stage: Temporary staging directory (``pathlib.Path``).
        platform: Release platform identifier from ``TARGETS``.
        bindir: Directory (``pathlib.Path``) holding the compiled ``bf`` and
            ``bf-analyzer`` executables for ``platform``.
        files: Mutable list to which the produced ``.vsix`` and distribution
            archive paths are appended.

    Raises:
        ValueError: If an executable or linker fails architecture validation
            or checksum verification.
        subprocess.CalledProcessError: If building the ``.vsix`` fails.
        AssertionError: If the packaged ``.vsix`` analyzer binary mismatches.
        OSError: If copying files or creating the output archive fails.
    """
    unix = not platform.startswith("win32")
    suffix = "" if unix else ".exe"
    name = f"bf-{VERSION}-{platform}-standalone"
    folder = stage / name
    folder.mkdir()
    standalone_runtime(platform, TARGETS[platform], folder / "runtime")
    for tool in ("bf", "bf-analyzer"):
        binary = bindir / (tool + suffix)
        check_machine(binary, platform)
        shutil.copyfile(binary, folder / binary.name)
    vsix = stage / f"blowfish-{EXTENSION}-{platform}.vsix"
    extension(stage, platform, folder / ("bf-analyzer" + suffix), vsix)
    files.append(vsix)
    shutil.copyfile(vsix, folder / vsix.name)
    shutil.copyfile(ROOT / "docs/examples/index/hello.bf", folder / "hello.bf")
    prefix = "./" if unix else ".\\"
    system = ("Requires macOS 13 or later. Apple has not notarized this build.\n"
              if platform.startswith("darwin") else "")
    (folder / "README.txt").write_text(f"""Blowfish {VERSION} for {platform} (Cargo-free standalone)
VS Code extension {EXTENSION}
{system}
Extract this entire directory and keep runtime/ beside bf.
Run from the extracted directory or add it to PATH.

    {prefix}bf --version
    {prefix}bf run hello.bf
    code --install-extension {vsix.name}

Expected output from hello.bf is Oslo reports 7 degrees.
The extension bundles its own analyzer. The separate bf-analyzer executable
is its JSON-lines compiler worker, not a standalone LSP server.

This standalone toolchain is Cargo-free: ordinary Blowfish executables,
`--staticlib` C ABI libraries, and `extern "C"` (`ffi.c_libs`) programs
build and link offline using the bundled precompiled runtime and linker
(no Rust, Cargo, or external C compiler required by `bf`).

    {prefix}bf build hello.bf -o hello{suffix}
    {prefix}hello{suffix}

Static Linux builds cannot dynamically load foreign shared objects with `bf run`;
use `bf build` for C ABI projects on Linux. Source-level `extern "rust"` bridges
require building from a Rust workspace with Cargo.
""", encoding="utf-8")
    archive = stage / (name + (".tar.gz" if unix else ".zip"))
    if unix:
        # Normalize tar permissions explicitly so Unix archives stay executable
        # when built on a Windows host that lacks POSIX mode bits.
        def mode(info):
            info.mode = 0o755 if info.isdir() or info.name in (name + "/bf", name + "/bf-analyzer", name + "/runtime/zig") else 0o644
            return info
        with tarfile.open(archive, "w:gz", compresslevel=5) as tar:
            tar.add(folder, arcname=name, filter=mode)
    else:
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
            for path in sorted(folder.rglob("*")):
                if path.is_file():
                    relative = path.relative_to(folder)
                    z.write(path, name + "/" + relative.as_posix())
    files.append(archive)


def main():
    """Parse CLI options, build selected targets, package outputs, and write checksums.

    Always rebuilds the VS Code extension host bundle via ``npm run build``,
    then iterates through ``TARGETS`` (filtered to Darwin targets when
    ``--macos-only`` is passed). Unless ``--package-only`` is specified, each
    target's crates are compiled with the appropriate cross-toolchain and link
    configuration before packaging inside a temporary directory under
    ``target/``. Finally, writes ``SHA256SUMS`` (merging existing archives in
    ``OUTPUT`` when ``--macos-only`` is active) and moves all staged artifacts
    into ``OUTPUT``, printing ``OUTPUT`` on completion.

    CLI flags:
        --package-only: Skip Cargo builds and package existing release outputs.
        --macos-only: Build/package only ``darwin-*`` targets without replacing
            existing Linux or Windows artifacts.

    Raises:
        subprocess.CalledProcessError: If npm, Cargo, or ``vsce`` fails.
        ValueError: If any packaged executable or pinned wheel fails validation.
        OSError: If staging, checksumming, or moving output files fails.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package-only", action="store_true",
                        help="Use existing Cargo release builds for all targets")
    parser.add_argument("--macos-only", action="store_true",
                        help="Add both macOS packages without replacing Linux or Windows")
    args = parser.parse_args()
    run("npm.cmd" if os.name == "nt" else "npm", "run", "build", cwd=VSCODE)
    OUTPUT.mkdir(parents=True, exist_ok=True)
    files = []
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
        stage = Path(tmp)
        for platform, triple in TARGETS.items():
            if args.macos_only and not platform.startswith("darwin"):
                continue
            if not args.package_only:
                env = os.environ.copy()
                common = ["--locked", "--release", "--target", triple]
                if platform.startswith("darwin") or platform == "linux-x64":
                    if platform.startswith("darwin"):
                        env["MACOSX_DEPLOYMENT_TARGET"] = "11.0"
                        env["CFLAGS_" + triple.replace("-", "_")] = f"-I{ROOT / 'scripts/darwin/include'}"
                    if platform.startswith("darwin") and os.name == "nt":
                        # Zig cc crashes on the large compiler link on Windows ARM64.
                        # Keep its cross C toolchain for crates, then delegate the bf
                        # link through scripts/darwin/link.py to rust-lld with Zig stubs.
                        run("cargo", "zigbuild", *common, "-p", "bf-standalone",
                            "-p", "bf-staticlib", "-p", "bf-analyzer", env=env)
                        wrapper = stage / "darwin-link.cmd"
                        wrapper.write_text(
                            f'@"{sys.executable}" "{ROOT / "scripts/darwin/link.py"}" %*\n',
                            encoding="utf-8")
                        stubs = ROOT / "target/release-tools/ziglang/lib/libc/darwin"
                        run("cargo-zigbuild", "rustc", *common, "-p", "bf-cli", "--bin", "bf",
                            "--", f"-Clinker={wrapper}", f"-Lnative={stubs}", env=env)
                    else:
                        run("cargo", "zigbuild", *common, "-p", "bf-standalone",
                            "-p", "bf-staticlib", "-p", "bf-cli", "-p", "bf-analyzer", env=env)
                else:
                    # Windows splits its build across ABIs: bf-standalone uses
                    # gnullvm via LLVM-MinGW to match the bundled runtime CRT,
                    # bf-staticlib stays on dynamic MSVC CRT for host linking,
                    # and the CLI/analyzer link the MSVC CRT statically.
                    arch = triple.split("-")[0]
                    target = triple.replace("msvc", "gnullvm")
                    tools = ROOT / "target/standalone/llvm-mingw-20261215-ucrt-aarch64/bin"
                    env["CC_" + target.replace("-", "_")] = str(tools / f"{arch}-w64-mingw32-clang.exe")
                    env["AR_" + target.replace("-", "_")] = str(tools / "llvm-ar.exe")
                    run("cargo", "build", "--locked", "--release", "--target", target,
                        "-p", "bf-standalone", env=env)
                    # Build bf-staticlib with default MSVC CRT so MSVC rustc/clang/cl hosts link cleanly.
                    run("cargo", "build", *common, "-p", "bf-staticlib", env=env)
                    key = "CARGO_TARGET_" + triple.upper().replace("-", "_") + "_RUSTFLAGS"
                    env[key] = "-C target-feature=+crt-static"
                    run("cargo", "build", *common, "-p", "bf-cli", "-p", "bf-analyzer", env=env)
            package(stage, platform, ROOT / "target" / triple / "release", files)
        checksums = stage / "SHA256SUMS"
        artifacts = {f.name: f for f in files}
        if args.macos_only:
            # Retain checksum entries for previously built non-macOS artifacts.
            for f in OUTPUT.iterdir():
                if f.name.endswith((".vsix", ".tar.gz", ".zip")):
                    artifacts.setdefault(f.name, f)
        checksums.write_text("".join(
            f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f.name}\n" for f in sorted(artifacts.values())
        ), encoding="ascii", newline="\n")
        # Move staged artifacts into OUTPUT only after packaging and hashing succeed.
        for f in [*files, checksums]:
            f.replace(OUTPUT / f.name)
    print(OUTPUT)


if __name__ == "__main__":
    main()
