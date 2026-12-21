# Blowfish programmer’s manual

Start with a temperature reading. By the end of this guide, you’ll be able to parse readings, summarize them on worker threads, publish a library and inspect what a program can do before you run it.

## Install Blowfish

Install the Cargo-free standalone Blowfish 0.4.0 toolchain (`bf`, `bf-analyzer`, bundled runtime and linker, and the matching VS Code extension) in one command. Each script detects your platform (`win32-x64`, `win32-arm64`, `linux-x64`, `darwin-arm64`, `darwin-x64`), verifies the archive against the release `SHA256SUMS`, and adds `bf` to your `PATH`.

**Windows (PowerShell)**

```powershell
irm https://dgawlik.github.io/blowfish-lang/install.ps1 | iex
```

**Linux & macOS (Bash)**

```bash
curl -fsSL https://dgawlik.github.io/blowfish-lang/install.sh | bash
```

Prefer to inspect or download the installer first? Grab [install.ps1](install.ps1) or [install.sh](install.sh) directly, or download an archive manually from the [GitHub releases](https://github.com/dgawlik/blowfish-lang/releases/tag/v0.4.0).

Verify the installation:

```powershell
bf --version
```

## Your first program

Save the following as `hello.bf` in an empty directory. Each code sample with a filename is a complete file. Later chapters put several files in the same project.

```blowfish hello.bf
use std::io

fn describe(city: Str, degrees: Int) -> Str {
    "{city} reports {degrees} degrees"
}

effect fn main() {
    io.println(describe("Oslo", 7))
}
```

```text output
Oslo reports 7 degrees
```

`main` is the entry point. `describe` calculates a string. Its last expression supplies the return value. `main` prints the string, so it declares an `effect`. Keeping the calculation separate makes it easy to test without capturing terminal output.

## Build and run

Change into the directory containing `hello.bf`. No Rust toolchain, Cargo, or external C compiler is needed—ordinary executables, `--staticlib` exports, and `extern "C"` libraries build offline with the bundled runtime and linker.

```powershell
bf run hello.bf
bf build hello.bf --release -o hello.exe
.\hello.exe
```

On Linux or macOS, omit `.exe` and run `./hello`.

`run` compiles and executes the program immediately. `build` produces a standalone native executable you can run anywhere on the same platform. If your shell cannot find `bf`, restart the terminal (or on PowerShell run `Get-Command bf`) and confirm the install directory is on your `PATH`. If the compiler mentions a file and a line, fix the first reported problem before tackling the rest.

*(Building from the repository source instead? Run `cargo build --release --locked -p bf-cli` and add `target/release` to your `PATH`.)*

## Choose a path

- **New to Blowfish?** Read [values and numbers](numbers.md) through [collections](collections.md) in order. Change one example at a time and predict the result.
- **Designing a library?** Start with [records and rows](records.md), then read [interfaces](interfaces.md), [modules](modules.md) and [documentation metadata](metadata.md).
- **Working on a service?** Study [effects and errors](errors.md), [using codecs](codecs.md), [threads](threads.md), [HTTP](http.md), [testing](testing.md) and [capability reports](audit.md).
- **Connecting native code?** Compare the [C ABI](c-abi.md) with the [Rust bridge](rust.md). Use the [performance chapter](performance.md) to check where time goes.

## Try it

Run `describe("Lima", 21)` instead. Next, remove `effect` from `main` and read the diagnostic. Restore it before continuing. You have just seen the compiler check a property that a return type alone cannot describe.
