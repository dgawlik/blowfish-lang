# Standalone Blowfish distributions (Cargo-free)

Run `python scripts/release.py` from the repository root. Output goes to
`target/distributions/bf-<version>-standalone/`. The script reads versions from
the Cargo workspace and VS Code manifest and prepares local files only.

## Using the archives

Extract the entire archive and keep `runtime/` beside `bf`. The compiler,
analyzer, tests, ordinary native builds, **`--staticlib` C ABI exports**, and
**`extern "C"` (`ffi.c_libs`) programs** are **completely Cargo-free** and need
no Rust or Cargo installation. No Rust source files or vendored Cargo crates
are shipped inside the standalone archives.

The bundled linker (`rust-lld.exe` on Windows, `zig` on Linux and macOS)
combines Cranelift's native object, embedded type descriptors, and the
precompiled runtime (`libbf_standalone.a` for executables, `bf_staticlib.lib` /
`libbf_staticlib.a` for `--staticlib`). Copy the resulting executable alone to
a compatible machine. Programs that read data files still need their data.

The macOS archives support Apple Silicon (`darwin-arm64`) and Intel
(`darwin-x64`). The compiler and analyzer target macOS 11. The bundled
linker requires macOS 13, so use 13 or later for the full distribution.
The archives are not Developer ID signed or notarized. Apple Silicon
executables carry ad hoc signatures. Native builds use the bundled Zig
Mach-O linker/archiver and libSystem stub. No Xcode installation is needed for
ordinary programs or C ABI builds.

Windows uses the OS interfaces available on Windows 10 and later. The Linux
executables are statically linked with musl. The extension requires VS Code
and includes a matching analyzer. Each archive also contains a standalone
copy of the analyzer for clients of its JSON-lines protocol.

Source-level `extern "rust"` bridges (`ffi.rust_bridge` / `ffi.rust_crates`)
require building from a Rust workspace with Cargo. For Cargo-free FFI in the
standalone release, use the [C ABI](../docs-template/c-abi.md) (`extern "C"`
and `bf build --staticlib`). The Linux static compiler cannot load a foreign
shared object into its JIT (`bf run`); use `bf build` for C ABI projects on
Linux.

## Building the release on Windows ARM64

These tools are for release maintainers. Use Python 3.11+, Rust 1.100.1,
Node.js 22+, npm and MSVC with ARM64 and x64 tools and Windows SDK.
Use Cargo's default target directory. Install the build inputs as follows.

1. Install the Rust targets and dependencies.

For Windows ARM64 MSVC source builds, put Clang on PATH and use a Visual
Studio developer shell with the Windows SDK and UCRT headers available in
`INCLUDE`. The TLS provider compiles native code. These tools are only
needed when building from source. Run `python scripts/test_https.py target/release/bf.exe`
to check TLS interoperability offline after building the compiler.

```powershell
rustup target add aarch64-apple-darwin x86_64-apple-darwin
rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-gnullvm x86_64-pc-windows-gnullvm x86_64-unknown-linux-musl
npm ci --prefix vscode
cargo fetch --locked
python -m pip install --target target/release-tools ziglang==0.14.1 cargo-zigbuild==0.25.0
$env:Path = "$(Resolve-Path target/release-tools/bin);$(Resolve-Path target/release-tools/ziglang);$env:Path"
```

2. Supply the x64 build of rust-lld as well as the host copy. Run the
following in a separate PowerShell session to keep its Rust home isolated.

```powershell
$env:RUSTUP_HOME = "$PWD/target/release-tools/rust-x64"
rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal --no-self-update --force-non-host
```

3. Unpack [LLVM-MinGW for ARM64](https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/llvm-mingw-20261215-ucrt-aarch64.zip)
under `target/standalone/`. The expected SHA-256 is
`229e7ee3a76c1a8a1814691508bbd1671976262f7b63b9c260aeac3bad047bc6`.
The packager uses its per-architecture CRT and import libraries with the
Rust toolchain's Windows linker.

4. Obtain the Linux x64 Zig binary and license for the embedded LLD/ar driver.
Verify the wheel SHA-256 against
`6eb9d4d759b292c83810dbee2e9e8e3fbfbf01d864e6e9811bae711fd74e1c2f`
before extracting it.

```powershell
python -m pip download --only-binary=:all: --platform manylinux_2_12_x86_64 --no-deps ziglang==0.14.1 --dest target/standalone
Get-FileHash target/standalone/ziglang-0.14.1-*.whl
python -c "import zipfile,pathlib; z=zipfile.ZipFile(next(pathlib.Path('target/standalone').glob('ziglang-0.14.1-*.whl'))); z.extract('ziglang/zig','target/standalone'); z.extract('ziglang/LICENSE','target/standalone')"
```

5. Download both pinned Darwin wheels. The packager verifies the SHA-256
values in `darwin_linker` before extracting the linker and license. Use the
Windows Zig version above for the matching libSystem stub. The small
headers under `scripts/darwin/include/` supply the CommonCrypto declarations
that mimalloc needs when cross-compiling without Xcode. The system library
provides the implementation.

```powershell
foreach ($cpu in 'arm64', 'x86_64') {
    python -m pip download --only-binary=:all: --platform "macosx_12_0_$cpu" --no-deps ziglang==0.14.1 --dest target/standalone/mac
}
python scripts/release.py
```

Use `python scripts/release.py --macos-only` to add both Darwin targets
without rebuilding Windows or Linux. This refreshes SHA256SUMS for all
archives and VSIX files already present in the release directory.

Use `--package-only` with existing, up-to-date target builds. The host extension
build still runs. Each architecture gets its own VSIX with the matching
analyzer and platform identifier. The packager sets Linux and macOS execute permissions.

## Validation

- Run `cargo test --workspace --locked` and `npm test --prefix vscode`.
- Check SHA256SUMS, extract each archive, then run
  `python scripts/test_release.py <extracted-directory>` on its target platform.
  This tests compiler, analyzer, ordinary builds, and Cargo-free C ABI
  (`--staticlib` and `extern "C"`) with an empty PATH and isolated caches.
- Run `node test/run-host.cjs` from `vscode/` with BLOWFISH_TEST_EXTENSION set to
  the absolute path of the extracted VSIX's extension directory.
