"""Build the standalone BF toolchains. See scripts/RELEASE.md for prerequisites."""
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

ROOT = Path(__file__).resolve().parents[1]
VSCODE = ROOT / "vscode"
CARGO = (ROOT / "Cargo.toml").read_text()
VERSION = tomllib.loads(CARGO)["workspace"]["package"]["version"]
EXTENSION = json.loads((VSCODE / "package.json").read_text())["version"]
TARGETS = {
    "linux-x64": "x86_64-unknown-linux-musl",
    "win32-x64": "x86_64-pc-windows-msvc",
    "win32-arm64": "aarch64-pc-windows-msvc",
    "darwin-arm64": "aarch64-apple-darwin",
    "darwin-x64": "x86_64-apple-darwin",
}
OUTPUT = ROOT / "target" / "distributions" / f"bf-{VERSION}-standalone"


def run(*args, cwd=ROOT, **kwargs):
    subprocess.run(args, cwd=cwd, check=True, **kwargs)


def runtime(dest):
    # Generate precisely the dependency graph used by native.rs. The generated
    # program runs Cargo offline in a temporary directory on the user's machine.
    crates = ["bf-diagnostics", "bf-hir", "bf-ir", "bf-rt"]
    for name in crates:
        src = ROOT / "crates" / name
        target = dest / "crates" / name
        shutil.copytree(src / "src", target / "src")
        shutil.copyfile(src / "Cargo.toml", target / "Cargo.toml")
    manifest = """[package]
name = "bf_program"
version = "0.0.0"
edition = "2024"
[lib]
path = "program.rs"
[dependencies]
bf-rt.workspace = true
[build-dependencies]
cc = "1"
[workspace]
resolver = "3"
members = ["crates/*"]
"""
    manifest += "[workspace.package]" + CARGO.split("[workspace.package]", 1)[1]
    (dest / "Cargo.toml").write_text(manifest, encoding="utf-8")
    (dest / "program.rs").touch()
    shutil.copyfile(ROOT / "Cargo.lock", dest / "Cargo.lock")
    run("cargo", "tree", "--offline", cwd=dest, stdout=subprocess.DEVNULL)
    run("cargo", "vendor", "--locked", "--quiet", "vendor", cwd=dest,
        stdout=subprocess.DEVNULL)


def extension(stage, platform, analyzer, out):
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
    # A Windows zip writer does not propagate Unix execute permissions.
    with zipfile.ZipFile(raw) as before, zipfile.ZipFile(out, "w") as after:
        binary = "extension/dist/" + analyzer.name
        assert before.read(binary) == analyzer.read_bytes()
        for item in before.infolist():
            if item.filename == binary and not platform.startswith("win32"):
                item.create_system = 3
                item.external_attr = (stat.S_IFREG | 0o755) << 16
            after.writestr(item, before.read(item))


def check_machine(path, platform):
    with path.open("rb") as f:
        header = f.read(64)
        if platform == "linux-x64":
            valid = header[:6] == b"\x7fELF\x02\x01" and header[18:20] == b"\x3e\x00"
        elif platform.startswith("darwin"):
            cpu = 0x0100000C if platform == "darwin-arm64" else 0x01000007
            valid = (header[:4] == bytes.fromhex("cffaedfe")
                     and int.from_bytes(header[4:8], "little") == cpu
                     and int.from_bytes(header[12:16], "little") == 2)
        else:
            f.seek(int.from_bytes(header[60:64], "little"))
            machine = b"\x64\x86" if platform == "win32-x64" else b"\x64\xaa"
            valid = header[:2] == b"MZ" and f.read(6) == b"PE\0\0" + machine
        if not valid:
            raise ValueError(f"{path} does not match {platform}")


def darwin_linker(platform, dest, tools, zig):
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
    """Ship the target linker, static startup archive and its system libraries."""
    dest.mkdir()
    tools = ROOT / "target/standalone"
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    licenses = dest / "licenses"
    licenses.mkdir()
    for license in ("Apache-2.0", "MIT", "LLVM-exception"):
        shutil.copy(sysroot / "share/doc/rust/licenses" / (license + ".txt"), licenses)
    linux = platform == "linux-x64"
    runtime_triple = triple.replace("msvc", "gnullvm")
    shutil.copy(ROOT / "target" / runtime_triple / "release/libbf_standalone.a", dest)
    zig = ROOT / "target/release-tools/ziglang"
    if platform.startswith("darwin"):
        darwin_linker(platform, dest, tools, zig)
    elif linux:
        # Zig's ld.lld subcommand is contained in the static x86-64 binary.
        shutil.copy(tools / "ziglang/zig", dest)
        check_machine(dest / "zig", platform)
        shutil.copy(tools / "ziglang/LICENSE", licenses / "Zig.txt")
        shutil.copy(zig / "lib/libc/musl/COPYRIGHT", licenses / "musl.txt")
        crt = sysroot / "lib/rustlib" / triple / "lib/self-contained"
        for name in ("rcrt1.o", "crti.o", "crtbeginS.o", "libunwind.a",
                     "libc.a", "crtendS.o", "crtn.o"):
            shutil.copy(crt / name, dest)
    else:
        arch = triple.split("-")[0]
        linker = sysroot / "lib/rustlib" / triple / "bin/rust-lld.exe"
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
    (folder / "README.txt").write_text(f"""Blowfish {VERSION} for {platform}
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

Ordinary Blowfish programs build and run offline. The compiler uses a
precompiled runtime and the included linker. The resulting executable can
run independently of this folder on the same platform and CPU family.
The extension requires VS Code. Foreign bindings and --staticlib use the
Cargo-based backend and require the matching development toolchains.
Static Linux builds cannot dynamically load foreign plugins with bf run.
Use bf build with the appropriate host tools for foreign projects.

    {prefix}bf build hello.bf -o hello{suffix}
    {prefix}hello{suffix}
""", encoding="utf-8")
    archive = stage / (name + (".tar.gz" if unix else ".zip"))
    if unix:
        def mode(info):
            info.mode = 0o755 if info.isdir() or info.name in (name+"/bf",name+"/bf-analyzer",name+"/runtime/zig") else 0o644
            return info
        with tarfile.open(archive, "w:gz", compresslevel=5) as tar:
            tar.add(folder, arcname=name, filter=mode)
            tar.add(stage / "runtime", arcname=name + "/runtime", filter=mode)
    else:
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
            for src in (folder, stage / "runtime"):
                for path in sorted(src.rglob("*")):
                    if path.is_file():
                        relative = path.relative_to(src)
                        if src != folder:
                            relative = Path("runtime") / relative
                        z.write(path, name + "/" + relative.as_posix())
    files.append(archive)


def main():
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
        runtime(stage / "runtime")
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
                        # Keep its cross C toolchain but delegate that link to rust-lld.
                        run("cargo", "zigbuild", *common, "-p", "bf-standalone",
                            "-p", "bf-analyzer", env=env)
                        wrapper = stage / "darwin-link.cmd"
                        wrapper.write_text(
                            f'@"{sys.executable}" "{ROOT / "scripts/darwin/link.py"}" %*\n',
                            encoding="utf-8")
                        stubs = ROOT / "target/release-tools/ziglang/lib/libc/darwin"
                        run("cargo-zigbuild", "rustc", *common, "-p", "bf-cli", "--bin", "bf",
                            "--", f"-Clinker={wrapper}", f"-Lnative={stubs}", env=env)
                    else:
                        run("cargo", "zigbuild", *common, "-p", "bf-standalone",
                            "-p", "bf-cli", "-p", "bf-analyzer", env=env)
                else:
                    arch = triple.split("-")[0]
                    target = triple.replace("msvc", "gnullvm")
                    tools = ROOT / "target/standalone/llvm-mingw-20261215-ucrt-aarch64/bin"
                    env["CC_" + target.replace("-", "_")] = str(tools / f"{arch}-w64-mingw32-clang.exe")
                    env["AR_" + target.replace("-", "_")] = str(tools / "llvm-ar.exe")
                    run("cargo", "build", "--locked", "--release", "--target", target,
                        "-p", "bf-standalone", env=env)
                    key = "CARGO_TARGET_" + triple.upper().replace("-", "_") + "_RUSTFLAGS"
                    env[key] = "-C target-feature=+crt-static"
                    run("cargo", "build", *common, "-p", "bf-cli", "-p", "bf-analyzer", env=env)
            package(stage, platform, ROOT / "target" / triple / "release", files)
        checksums = stage / "SHA256SUMS"
        artifacts = {f.name: f for f in files}
        if args.macos_only:
            for f in OUTPUT.iterdir():
                if f.name.endswith((".vsix", ".tar.gz", ".zip")):
                    artifacts.setdefault(f.name, f)
        checksums.write_text("".join(
            f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f.name}\n" for f in sorted(artifacts.values())
        ), encoding="ascii", newline="\n")
        for f in [*files, checksums]:
            f.replace(OUTPUT / f.name)
    print(OUTPUT)


if __name__ == "__main__":
    main()
