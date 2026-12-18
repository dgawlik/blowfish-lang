# Blowfish programmer’s manual

Start with a temperature reading. By the end of this guide, you’ll be able to parse readings, summarize them on worker threads, publish a library and inspect what a program can do before you run it.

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

You need the Blowfish repository, a Rust toolchain with Cargo that supports this workspace, and a native linker. On Windows, install the Visual Studio C++ build tools and Windows SDK for your architecture. Start PowerShell at the repository root.

```powershell
cargo build --release --locked -p bf-cli
$env:Path = "$(Resolve-Path .\target\release);$env:Path"
bf --help
```

Change into the directory containing `hello.bf`. The PATH change lasts for this terminal session. On Linux or macOS you can instead put the repository’s `target/release` directory on your shell’s PATH.

```powershell
bf run hello.bf
bf build hello.bf --release -o hello.exe
.\hello.exe
```

`run` compiles and executes the program immediately. `build` makes a native executable you can run again. If PowerShell cannot find `bf`, run `Get-Command bf` and check the PATH in that terminal. If the compiler mentions a file and a line, fix the first reported problem before tackling the rest.

## Choose a path

- **New to Blowfish?** Read [values and numbers](numbers.md) through [collections](collections.md) in order. Change one example at a time and predict the result.
- **Designing a library?** Start with [records and rows](records.md), then read [interfaces](interfaces.md), [modules](modules.md) and [documentation metadata](metadata.md).
- **Working on a service?** Study [effects and errors](errors.md), [threads](threads.md), [testing](testing.md) and [capability reports](audit.md).
- **Connecting native code?** Compare the [C ABI](c-abi.md) with the [Rust bridge](rust.md). Use the [performance chapter](performance.md) to check where time goes.

## Try it

Run `describe("Lima", 21)` instead. Next, remove `effect` from `main` and read the diagnostic. Restore it before continuing. You have just seen the compiler check a property that a return type alone cannot describe.
