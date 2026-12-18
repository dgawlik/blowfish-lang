# Calling Rust from Blowfish

Use the generated Rust bridge when you own a Rust function working with strings, byte slices or result types. Blowfish declares the callable shape. The bridge translates values at the boundary.

## Create a bridge project

In a fresh directory create `greeting/src` and `greeting/ffi`. All paths in this manifest are relative to `greeting`.

```json greeting/bundle.json
{
  "schema_version": 1,
  "kind": "app",
  "name": "learn/greeting",
  "version": "0.1.0",
  "main": "src/main.bf",
  "ffi": { "rust_bridge": "ffi/bridge.rs" }
}
```

```rust greeting/ffi/bridge.rs
pub fn greet(name: &str) -> Result<String, String> {
    if name.is_empty() {
        return Err("name required".to_owned());
    }
    Ok(format!("Hello, {name}"))
}
```

## Declare the same contract

```blowfish greeting/src/main.bf
use std::io

extern "rust" from "bridge" {
    effect fn greet(name: Str) -> [#Ok(Str) | #Err(Str)]
}

effect fn main() {
    for name in ["Ada", ""] {
        match greet(name) {
            #Ok(text) => io.println(text)
            #Err(reason) => io.println("Cannot greet: {reason}")
        }
    }
}
```

```text output
Hello, Ada
Cannot greet: name required
```

```powershell
bf lock greeting
bf audit greeting --locked
bf run greeting --locked
bf build greeting --locked --release -o greeting.exe
```

The Rust input borrows text for the call. The output owns the returned string. Returning `Err` makes a predictable failure available to `match`. A Rust panic is a failing execution path, so reserve it for bugs and use `Result` for expected failures.

## Common translations

| Blowfish side | Rust side in a bridge |
| --- | --- |
| Input `Str` | `&str` |
| Output `Str` | `String` |
| Input `Bytes` | `&[u8]` |
| Output `Bytes` | `Vec<u8>` |
| `Int?` | `Option<i64>` |
| `[#Ok(Str) \| #Err(Str)]` | `Result<String, String>` |

`extern "rust" from "bridge"` selects the package’s bridge source. To import a supported function from a crate, declare the crate and version under `ffi.rust_crates` and use that crate name in `from`. Rerun `bf lock` and review both the package lock and the audit report. Native code can do work outside the Blowfish effect scanner’s view.

**Try it.** Make the Rust function reject whitespace-only names with `name.trim().is_empty()`. Add a corresponding input and rebuild. The Blowfish signature can stay unchanged because the same two outcomes cover the new case.
