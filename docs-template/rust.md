# Rust Crate Interop (`extern "rust"`)

When you want to call Rust crates or exchange managed strings, byte buffers, `Option`, and `Result` values, declare an `extern "rust"` block. Blowfish generates a thin Cargo shim crate that marshals values cleanly, allocates returned buffers with fresh Perceus headers (`bf_alloc_str` / `bf_alloc_bytes`), and wraps every Rust call in `std::panic::catch_unwind` (routing Rust panics cleanly to exit `101`).

## Create a Rust Bridge Bundle

Declare `"rust_bridge": "ffi/bridge.rs"` (and optional `"rust_crates": { ... }`) in `bundle.json`:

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

## Type Translations Across `extern "rust"`

| Blowfish type | Rust type |
| --- | --- |
| Input `Str` / Output `Str` | `&str` / `String` |
| Input `Array[u8]` / Output `Array[u8]` | `&[u8]` / `Vec<u8>` |
| `T?` | `Option<T>` |
| `[#Ok(T) \| #Err(E)]` | `Result<T, E>` |
| Scalars, `Char`, `Unit`, `repr(C)` structs, `RawPtr[T]` | Matching Rust types |

Use `from "bridge"` for `ffi.rust_bridge`, `from "std"` / `from "core"` for Rust standard functions, or `from "<crate>"` for crates pinned under `ffi.rust_crates`. Every foreign call carries the `ffi` effect in `bf audit`.
