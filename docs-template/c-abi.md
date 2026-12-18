# The C ABI

An application binary interface (ABI) is the agreement about how two pieces of compiled code pass arguments and results. Use the C ABI for a C-compatible boundary with a concrete layout. Rust can be a caller too.

## Export a small library

Save the following files together in a fresh directory. `repr(C)` asks for C-compatible field layout. The exported functions have concrete signatures.

```blowfish geometry.bf
repr(C) type Point = { x: f64, y: f64 }

pub extern "C" fn translate(mut p: Point, dx: f64, dy: f64) {
    p.x = p.x + dx
    p.y = p.y + dy
}

pub extern "C" fn read_x(ref p: Point) -> f64 {
    p.x
}
```

The host sees `mut p` as a writable pointer and `ref p` as a read-only pointer. Passing `p: Point` by value would require a struct argument instead. Write down both sides before linking.

```c geometry.h
typedef struct { double x, y; } Point;
void bf_rt_init(void);
void translate(Point *p, double dx, double dy);
double read_x(const Point *p);
```

## Call it from a Rust host

```rust host.rs
#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

#[cfg(windows)]
#[link(name = "advapi32")]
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

The host prints `x = 5`. On Unix-like targets use `libgeometry.a` and adjust the executable name. Initialize the runtime before calling exported code. The Rust `unsafe` block places responsibility for ABI agreement, pointer validity and aliasing on the caller.

## Import an existing C function

For the opposite direction, declare the symbol inside an `extern "C"` block. Create `reader/src` and `reader/ffi` alongside `geometry.h`. This time a small C provider implements the same `read_x` symbol. Link it into a separate application.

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

The source call passes `point` directly because the declaration specifies `ref`. Imported functions are effectful. Link the provider using the application manifest’s `ffi.c_libs` array.

```c provider.c
#include "geometry.h"

double read_x(const Point *p) {
    return p->x;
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

With Clang and LLVM’s archiver on Windows, use the same target as the Rust host. Run these commands from the directory containing `geometry.h`.

```powershell
$triple = (rustc -vV | Select-String '^host: ').Line.Substring(6)
clang "--target=$triple" -c provider.c -o provider.obj
llvm-ar rcs reader/ffi/provider.lib provider.obj
bf lock reader
bf build reader --locked -o reader.exe
.\reader.exe
```

The program prints `true`. For a Unix target, use `ffi/libprovider.a` in the manifest and archiver command.

## Boundary checklist

- Match symbol names, numeric widths, field order, alignment and target architecture. The Blowfish C boundary represents `Bool` with a byte.
- Keep reference-counted fields such as `Str` out of `repr(C)` records. Use the [Rust bridge](rust.md) for managed strings and buffers.
- For an opaque native handle, use `std::ffi::RawPtr[T]` and `RawPtr[T]?` when null is valid. The pointer carries no automatic ownership. Follow the provider’s rules for closing it.
- Keep pointers valid for every call and prevent foreign exceptions or panics from unwinding through C frames. Test both sides together after a signature change.
