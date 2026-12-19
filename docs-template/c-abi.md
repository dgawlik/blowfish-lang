# The C ABI

An application binary interface (ABI) is the agreement about how two pieces of compiled code pass arguments and results. Blowfish lowers `extern "C"` imports and `pub extern "C" fn` exports directly to the target platform's native C calling convention (System V AMD64, Windows x64, and AAPCS64 on ARM64).

In standalone releases (`v0.2.0`+), both **exporting a static library (`bf build --staticlib`)** and **importing C libraries (`extern "C"` + `ffi.c_libs`)** work **Cargo-free**—no Rust toolchain or Cargo installation is required.

## Type mapping

Use the C ABI for fixed-layout scalars, pointers, and `repr(C)` records. Reference-counted Blowfish types (`Str`, `Bytes`, `Vec`, `Map`, closures, open variants) cannot cross `extern "C"` directly; use the [Rust bridge](rust.md) or pass raw pointers and lengths instead.

| Blowfish type | C type (`stdint.h` / `stdbool.h`) | Rust type | Notes |
| --- | --- | --- | --- |
| `Int` / `i64` | `int64_t` | `i64` | 64-bit signed integer |
| `i8`, `i16`, `i32`, `i128` | `int8_t`, `int16_t`, `int32_t`, `__int128` | `i8`, `i16`, `i32`, `i128` | Exact fixed width |
| `u8`, `u16`, `u32`, `u64`, `u128` | `uint8_t`, `uint16_t`, `uint32_t`, `uint64_t`, `unsigned __int128` | `u8`, `u16`, `u32`, `u64`, `u128` | Exact fixed width |
| `isize` / `usize` | `intptr_t` / `uintptr_t` / `size_t` | `isize` / `usize` | Pointer-sized integer |
| `f32` / `f64` | `float` / `double` | `f32` / `f64` | IEEE-754 |
| `Bool` | `uint8_t` / `bool` | `u8` / `bool` | 1 byte; non-zero inputs normalize to `1` (`true`) |
| `Unit` (return only) | `void` | `()` | Allowed only as the return type |
| `RawPtr[T]` | `T *` (non-null) | `*mut c_void` | Traps with exit `101` if a foreign call returns `NULL` |
| `RawPtr[T]?` | `T *` (nullable) | `*mut c_void` | `NULL` maps to `null` |
| `repr(C) type S = { ... }` | `struct S { ... };` | `#[repr(C)] struct S` | Concrete, non-recursive, C-compatible fields only |
| `[T; N]` (fixed array, `N > 0`) | `T[N]` (inside `repr(C)` struct) | `[T; N]` | Inline C layout inside `repr(C)` records even when `> 32` bytes |

### Parameter modes

| Blowfish parameter | C signature | Semantics |
| --- | --- | --- |
| `p: T` | `T p` | Passed by value using the platform C ABI (registers, HFA, or hidden stack/pointer copy) |
| `ref p: T` | `const T *p` | Read-only pointer; zero-copy for flat `repr(C)` values |
| `mut p: T` | `T *p` | Writable pointer; Blowfish preserves copy-on-write isolation for any aliased values |

## Export a library (`bf build --staticlib`)

Save the following files together in a fresh directory. `repr(C)` guarantees C-compatible field order and alignment, and `pub extern "C" fn` exports the exact C symbol name.

```blowfish geometry.bf
repr(C) type Point = { x: f64, y: f64 }

pub extern "C" fn midpoint(a: Point, b: Point) -> Point {
    Point { x: (a.x + b.x) / 2.0, y: (a.y + b.y) / 2.0 }
}

pub extern "C" fn translate(mut p: Point, dx: f64, dy: f64) {
    p.x = p.x + dx
    p.y = p.y + dy
}

pub extern "C" fn read_x(ref p: Point) -> f64 {
    p.x
}
```

Write the matching C header describing the exported structs and functions. `bf_rt_init()` initializes the Blowfish runtime (allocator and hash seed) and is idempotent; exported functions also call it automatically.

```c geometry.h
#ifndef GEOMETRY_H
#define GEOMETRY_H

typedef struct {
    double x;
    double y;
} Point;

void bf_rt_init(void);
Point midpoint(Point a, Point b);
void translate(Point *p, double dx, double dy);
double read_x(const Point *p);

#endif
```

Build the static library with `bf build --staticlib` (Cargo-free in standalone releases):

```powershell
# Windows
bf build geometry.bf --staticlib -o geometry.lib

# Linux / macOS
bf build geometry.bf --staticlib -o libgeometry.a
```

## Call it from a C host

A C program includes `geometry.h` and links the static archive produced by `bf build --staticlib`:

```c host.c
#include <stdio.h>
#include "geometry.h"

int main(void) {
    bf_rt_init();

    Point p = { 2.0, 1.0 };
    Point old = p;
    translate(&p, 3.0, 0.0);
    Point mid = midpoint(old, p);

    printf("x = %.0f, mid = %.1f\n", read_x(&p), mid.x);
    return 0;
}
```

Compile and link the C host against the static library:

```powershell
# Windows (Visual Studio Developer Prompt / MSVC)
cl /MD host.c geometry.lib advapi32.lib ws2_32.lib bcrypt.lib userenv.lib ntdll.lib synchronization.lib /Fe:host_c.exe
.\host_c.exe

# Windows (Clang targeting MSVC, inside a VS Developer Prompt)
clang host.c geometry.lib -ladvapi32 -lws2_32 -lbcrypt -luserenv -lntdll -lsynchronization -lkernel32 -o host_c.exe
.\host_c.exe

# Linux
cc host.c libgeometry.a -lpthread -ldl -lm -o host_c
./host_c

# macOS
cc host.c libgeometry.a -o host_c
./host_c
```

The C host prints `x = 5, mid = 3.5`.

## Call it from a Rust host

Rust can call the same C ABI archive with zero Blowfish-specific crates:

```rust host.rs
#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

#[cfg(windows)]
#[link(name = "advapi32")]
#[link(name = "bcrypt")]
unsafe extern "C" {}

#[link(name = "geometry", kind = "static")]
unsafe extern "C" {
    fn bf_rt_init();
    fn translate(p: *mut Point, dx: f64, dy: f64);
    fn read_x(p: *const Point) -> f64;
}

fn main() {
    let mut p = Point { x: 2.0, y: 1.0 };
    // Both calls use a live, aligned Point and retain no pointer.
    unsafe {
        bf_rt_init();
        translate(&mut p, 3.0, 0.0);
        assert_eq!(read_x(&p), 5.0);
    }
    println!("x = {}", p.x);
}
```

```powershell
bf build geometry.bf --staticlib -o geometry.lib
rustc --edition 2024 host.rs -L native=. -o host.exe
.\host.exe
```

The host prints `x = 5`. On Unix-like targets use `libgeometry.a` and adjust the executable name. The Rust `unsafe` block places responsibility for ABI agreement, pointer validity, and aliasing on the caller.

## Import a C library (`extern "C"` and `ffi.c_libs`)

For the opposite direction, declare foreign symbols inside an `extern "C"` block. All imported foreign functions must be declared `effect fn` because the compiler cannot prove purity across a native boundary.

Create `reader/src` and `reader/ffi` alongside `geometry.h`. A small C provider implements `read_x`:

```c provider.c
#include "geometry.h"

double read_x(const Point *p) {
    return p->x;
}
```

```blowfish reader/src/main.bf
use std::io
repr(C) type Point = { x: f64, y: f64 }

extern "C" {
    effect fn read_x(ref p: Point) -> f64
}

effect fn sample() -> f64 {
    let point = Point { x: 2.0, y: 1.0 }
    read_x(point)
}

effect fn main() {
    io.println(sample() == 2.0)
}
```

The call passes `point` directly because the declaration specifies `ref`. Declare the compiled archive (or a dynamic/system library) in `bundle.json` under `ffi.c_libs`:

```json reader/bundle.json
{
  "schema_version": 1,
  "kind": "app",
  "name": "learn/reader",
  "version": "0.1.0",
  "main": "src/main.bf",
  "ffi": { "c_libs": ["ffi/provider.lib"] }
}
```

Compile `provider.c` into a static archive, lock, and build (Cargo-free in standalone releases):

```powershell
# Windows
clang -c provider.c -o provider.obj
llvm-ar rcs reader/ffi/provider.lib provider.obj
bf lock reader
bf build reader --locked -o reader.exe
.\reader.exe

# Linux / macOS (change bundle.json to "ffi/libprovider.a")
cc -c provider.c -o provider.o
ar rcs reader/ffi/libprovider.a provider.o
bf lock reader
bf build reader --locked -o reader
./reader
```

The program prints `true`.

### Static vs dynamic libraries and `bf run`

`ffi.c_libs` accepts:
- **Bundle-relative static archives** (`"ffi/provider.lib"` on Windows, `"ffi/libprovider.a"` on Linux/macOS): linked directly into the executable by `bf build` using the bundled linker (no Cargo required). On Windows and macOS, `bf run` also links static archives into a temporary shared library for JIT execution.
- **Bundle-relative shared libraries** (`"ffi/provider.dll"`, `"ffi/libprovider.dylib"`, `"ffi/libprovider.so"`): loaded directly via `dlopen`/`LoadLibrary` during `bf run` (Windows/macOS) and linked during `bf build`. Keep shared libraries next to the final executable or on the system loader path.
- **System library names** (e.g. `"kernel32"`, `"m"`, `"z"`): passed to the linker as `-l<name>` and searched dynamically during `bf run`.
- **Linux note:** Standalone Linux `bf` binaries are statically linked with musl and cannot `dlopen` foreign shared libraries during `bf run`. Use `bf build` for C ABI projects on Linux.

## Opaque handles with `RawPtr[T]`

When a C API returns an opaque handle (`struct DbHandle *`), wrap a marker type in `std::ffi::RawPtr[T]` or nullable `RawPtr[T]?`:

```blowfish handle_example.bf
use std::ffi::RawPtr

opaque type DbHandle = Unit

extern "C" {
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
    effect fn db_ping(db: RawPtr[DbHandle]) -> Bool
    effect fn db_close(db: RawPtr[DbHandle])
}
```

- `RawPtr[DbHandle]?` accepts `NULL` cleanly and maps it to Blowfish `null`. Narrow it with `if db != null { ... }` before passing it to functions expecting non-null `RawPtr[DbHandle]`.
- Returning `NULL` for a non-nullable `RawPtr[T]` traps immediately with exit code `101`.
- `RawPtr[T]` is not reference-counted; always follow the C library's close/free protocol.

## Boundary checklist

- **Match layout and target architecture:** Verify symbol names, integer widths, field order, alignment, and CPU architecture (`x86_64` vs `aarch64`) on both sides.
- **No RC fields in `repr(C)`:** Keep `Str`, `Bytes`, `Vec`, `Map`, `Weak`, and closures out of `repr(C)` records. Use the [Rust bridge](rust.md) when you need managed strings, byte buffers, or `Result` translation.
- **No unwinding across C frames:** Never let C++ exceptions or Rust panics unwind across an `extern "C"` boundary.
- **Pointer validity and aliasing:** Keep pointers passed to `ref` and `mut` live and properly aligned for the entire duration of the call, and do not retain borrowed pointers past return unless documented by the library.
- **Initialize the runtime:** Call `bf_rt_init()` once at startup in hosts linking `--staticlib` (safe to call multiple times).
- **Platform link libraries for `--staticlib` hosts:** On Windows, link `advapi32` and `bcrypt` (plus `ws2_32`, `userenv`, `ntdll`, and `synchronization` when linking with a C compiler directly); on Linux, link `-lpthread -ldl -lm`.
