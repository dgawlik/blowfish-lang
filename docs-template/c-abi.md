# Direct C ABI (`extern "C"` and `--staticlib`)

Blowfish lowers `extern "C"` imports and `pub extern "C" fn` exports **directly in Cranelift** to the target platform's native C calling convention (System V AMD64, Windows x64, and AAPCS64). In standalone releases, both exporting `--staticlib` archives and importing `ffi.c_libs` libraries work **100% Cargo-free**.

## Type Mapping and Parameter Modes

| Blowfish type | C type | Rust type | Notes |
| --- | --- | --- | --- |
| `Int` / `i64`, `i8..i128`, `u8..u128`, `isize`, `usize` | `int64_t` … `size_t` | `i64` … `usize` | Exact fixed width |
| `f32` / `f64` | `float` / `double` | `f32` / `f64` | IEEE-754 |
| `Bool` | `uint8_t` / `bool` | `u8` / `bool` | 1 byte; non-zero normalizes to `true` |
| `Unit` (return only) | `void` | `()` | Return type only |
| `RawPtr[T]` / `RawPtr[T]?` | `T *` | `*mut c_void` | Non-null traps (exit `101`) on `NULL`; `?` maps `NULL` to `null` |
| `repr(C) type S = { ... }` | `struct S { ... };` | `#[repr(C)] struct S` | Concrete, non-empty, non-recursive, non-optional C-compatible fields only |
| `[T; N]` (`N > 0`, inside `repr(C)`) | `T[N]` | `[T; N]` | Inline C layout even when `> 32` bytes |

- `p: T` passes by value per platform C ABI; `ref p: T` passes `const T *` zero-copy; `mut p: T` passes `T *` with CoW isolation for aliases.
- Reference-counted types (`Str`, `Array[T]`, `Vec`, `Map`, `Buffer`, `Weak`, closures) cannot cross `extern "C"` directly — use [Rust crate interop](rust.md) for managed buffers.

## Exporting a Static Library (`bf build --staticlib`)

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

```rust host.rs
#[repr(C)]
struct Point { x: f64, y: f64 }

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
    unsafe {
        bf_rt_init();
        translate(&mut p, 3.0, 0.0);
        assert_eq!(read_x(&p), 5.0);
    }
    println!("x = {}", p.x);
}
```

```powershell
# Build static library (Cargo-free in standalone releases)
bf build geometry.bf --staticlib -o geometry.lib

# Link from Rust (Windows)
rustc --edition 2024 host.rs -L native=. -o host.exe
.\host.exe

# Link from C (Windows MSVC Developer Prompt)
cl /MD host.c geometry.lib advapi32.lib ws2_32.lib bcrypt.lib userenv.lib ntdll.lib synchronization.lib /Fe:host_c.exe
.\host_c.exe
```

## Importing a C Library (`extern "C"` and `ffi.c_libs`)

All imported foreign functions carry effect `ffi` and cannot be generic or `pub` inside the `extern` block.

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

effect fn main() {
    let p = Point { x: 2.0, y: 1.0 }
    io.println(read_x(p) == 2.0)
}
```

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

```powershell
clang -c provider.c -o provider.obj
llvm-ar rcs reader/ffi/provider.lib provider.obj
bf lock reader
bf build reader --locked -o reader.exe
.\reader.exe
```

> **Linux note:** Standalone Linux `bf` binaries are statically linked with musl and cannot `dlopen` foreign shared libraries during `bf run`; use `bf build` for C ABI projects on Linux.

## Opaque C Handles (`std::ffi::RawPtr[T]`)

Wrap opaque C pointers in `RawPtr[T]` or nullable `RawPtr[T]?` (`NULL` maps cleanly to `null`; narrow with `if db != null` before passing to non-null C calls):

```blowfish handle_example.bf
use std::ffi::RawPtr

opaque type DbHandle = Unit

extern "C" {
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
    effect fn db_ping(db: RawPtr[DbHandle]) -> Bool
    effect fn db_close(db: RawPtr[DbHandle])
}
```
