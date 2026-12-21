# `bf-cli` — Compiler Driver, Isolated Test Runner, Native Linker & FFI Bridge

## Executive Brief

`bf-cli` ([crates/bf-cli/src/](../../../crates/bf-cli/src/)) is the `bf` executable that drives every user-facing workflow in Blowfish: running JIT programs (`bf run`), compiling standalone native executables and static libraries (`bf build`), executing isolated test suites (`bf test`), inspecting compiler stages (`bf dump`), and managing source bundles (`bf lock`, `bf pack`, `bf audit`).

- **Inputs:** A `.bf` source file, a bundle directory (`bundle.json`), or a `.bfz`/`.zip` archive, plus CLI flags and optional prebuilt `runtime/` artifacts shipped beside the `bf` binary.
- **Outputs:** JIT execution exit codes, standalone native binaries or `.a`/`.lib` staticlibs, stage dumps (`ast`/`hir`/`perceus`/`clif`/`asm`/`obj`), JSON or human test reports, and lockfiles/audit reports.
- **Upstream / Downstream Boundaries:** Coordinates `bf-bundle` (resolution/staging/cache), `bf-diagnostics`, `bf-syntax`, `bf-stdlib`, `bf-types`, `bf-hir`, `bf-ir`, `bf-codegen`, and `bf-rt`.

> [!IMPORTANT]
> **16 MB Compiler Stack & Cargo-Free Native Linking:**
> 1. `main()` ([main.rs](../../../crates/bf-cli/src/main.rs#L32-L40)) immediately spawns `run_cli` on a thread with a **16 MiB stack** so deep recursive parsing/typechecking never overflows Windows' 1 MiB default main stack.
> 2. Pure Blowfish, `--staticlib`, and `extern "C"` (`ffi.c_libs`) builds link **completely Cargo-free** using bundled `rust-lld.exe` (Windows) or `zig` (Linux/macOS) and prebuilt runtime archives (`libbf_standalone.a` / `bf_staticlib.lib` / `libbf_staticlib.a`). Cargo is invoked only for `extern "rust"` bridges or workspace dev checkouts lacking a staged `runtime/` directory.

---

## 1. Command Dispatch & Bundle Preparation (`main.rs`, `bundles.rs`)

### Global Preprocessing & Subcommand Table

Before matching subcommands, `run_cli` ([main.rs](../../../crates/bf-cli/src/main.rs#L42-L85)) strips `--strip-docs` anywhere before `--` and sets `BF_STRIP_DOCS=1` in the process environment so spawned compiler passes and isolated test/thunk workers inherit it. `parse_source` ([main.rs](../../../crates/bf-cli/src/main.rs#L218-L225)) drops `DocComment` and `ModuleDoc` tokens when `BF_STRIP_DOCS` is set.

| Subcommand | Entry Function | Purpose |
| :--- | :--- | :--- |
| `audit`, `lock`, `pack` | `bundles::dispatch` ([bundles.rs](../../../crates/bf-cli/src/bundles.rs#L11-L81)) | Capability audit (+ `--check` diff), lockfile + Cargo pin generation, `.bfz` packing |
| `build` | `native::build` ([native.rs](../../../crates/bf-cli/src/native.rs#L376-L547)) | AOT executable or `--staticlib` archive (`--release`, `--emit`, `--locked`) |
| `run` | `cmd_run` ([main.rs](../../../crates/bf-cli/src/main.rs#L304-L409)) | JIT compile + execute `main`, forwarding args after `--` to `bf_rt::set_args` |
| `dump` | `cmd_dump` ([main.rs](../../../crates/bf-cli/src/main.rs#L411-L654)) | Print/JSON-export `ast`, `hir`, `perceus` (`--pass`), `clif` (`--pass`), or `asm` (`--fn <glob>`) |
| `test` | `cmd_test` ([main.rs](../../../crates/bf-cli/src/main.rs#L802-L1060)) | Discover `*_test.bf`, run each test in an isolated `__run-test` subprocess (`--check-leaks`, `--json`) |
| `__run-test` | `cmd_internal_run_test` ([main.rs](../../../crates/bf-cli/src/main.rs#L1063-L1101)) | Internal worker executed by `bf test` to run one test function and emit `TestRunResult` JSON |
| `__run-thunk` | `cmd_internal_run_thunk` ([main.rs](../../../crates/bf-cli/src/main.rs#L1104-L1135)) | Internal worker executed by `bf_rt_testing_expect_exit` to run a crash/exit thunk in isolation |

### Bundle Auto-Detection (`bundles::prepare_inner`)

`bundles::prepare_inner` ([bundles.rs](../../../crates/bf-cli/src/bundles.rs#L88-L118)) bridges raw `.bf` files and source bundles transparently:
- If the input has a `bundle.json` (or ends in `.bfz`/`.zip`), it resolves the `Graph`, enforces `kind == "app"` unless `tests || library` (`bf test`, `bf build --staticlib`, or `bf dump`), saves `bundle.lock` when unlocked and directory-backed, and returns `Some(graph.stage(tests)?)`.
- Otherwise, returns `Ok(None)` (or errors if `--locked` was passed without a bundle), letting the caller compile the single `.bf` path directly.

---

## 2. File=Module Loader & Compilation Pipeline (`main.rs`)

### Module Root & Recursive `use` Resolution

Blowfish follows a **File = Module** layout (`a::b` maps to `<mod_root>/a/b.bf`):

1. **Root detection (`determine_module_root_and_name`, [main.rs](../../../crates/bf-cli/src/main.rs#L109-L139)):** Walks ancestors of `entry_path` looking for a directory named `src`. If found, `mod_root = <src>` and `mod_name` is the `::`-joined relative path without `.bf`. Otherwise, `mod_root = entry_path.parent()` and `mod_name = file_stem`.
2. **Candidate path resolution (`resolve_use_module_files`, [main.rs](../../../crates/bf-cli/src/main.rs#L143-L185)):**
   - Ignores `use std...` (loaded later by `bf-stdlib`).
   - For grouped imports (`use a::b::{C, d}`), loads `a/b.bf` if it exists **and** checks each group item for a submodule `a/b/<item>.bf`.
   - For non-grouped imports (`use a::b::Item`), checks the full path `a/b/Item.bf` first, then walks progressively shorter prefixes (`a/b.bf`, `a.bf`) until the first existing `.bf` file is found.
3. **Topological load order (`load_local_modules_recursive`, [main.rs](../../../crates/bf-cli/src/main.rs#L187-L216)):** Depth-first post-order traversal with a `visited` set so dependencies always precede dependents in `loaded`.

### Unified Frontend → IR Entry (`compile_file_at_pass`)

`compile_file_at_pass` — [main.rs](../../../crates/bf-cli/src/main.rs#L227-L295):

```python
def compile_file_at_pass(path: Path, checked_overflow: bool, pass_: PerceusPass) -> tuple[SourceDb, DiagnosticBag, CompiledPipeline]:
    db, diags = SourceDb(), DiagnosticBag()
    root_id = db.add_bytes(path, read_file(path))
    ast = parse_source(db, root_id, diags)                      # strips docs if BF_STRIP_DOCS=1
    if diags.has_errors(): raise Error(diags.render_all(db))

    mod_root, root_mod_name = determine_module_root_and_name(path)
    dep_modules = load_local_modules_recursive(mod_root, ast, db, diags, visited={root_mod_name})
    std_modules = bf_stdlib.load_std_modules([*dep_modules, ast], db, diags)

    if not std_modules and not dep_modules:
        hir = bf_types.check_program(ast, diags)
    else:
        # Ordering invariant: std modules -> local deps (post-order) -> root module
        inputs = [*std_modules, *dep_modules, (root_mod_name, ast)]
        hir = bf_types.check_modules(inputs, diags)
    if diags.has_errors(): raise Error(diags.render_all(db))

    ir = bf_ir.lower_program_to_pass(hir, LowerOptions(checked_overflow), pass_)
    bf_ir.verify_module_at_pass(ir, pass_)                      # hard failure on IR invariant violation
    return db, diags, CompiledPipeline(ast, hir, ir)
```

For `bf dump asm`, note that `cmd_dump` ([main.rs](../../../crates/bf-cli/src/main.rs#L589-L593)) compiles via `native::object(&db, &compiled.ir, true, checked_overflow)` (release AOT codegen) to obtain host machine disassembly, whereas `bf dump clif` uses `bf_codegen::inspect_clif(&compiled.ir)`. Synthetic `__bf_expect_exit_thunk_*` functions are hidden from `dump` output unless matched explicitly via `--fn <glob>` (`glob_match`, [main.rs](../../../crates/bf-cli/src/main.rs#L1216-L1242), iterative `*`/`?` two-pointer matcher).

---

## 3. Isolated Subprocess Test Runner (`main.rs`)

Because tests may panic, invoke `std::io::exit`, trigger fatal runtime traps, or inspect exact Perceus heap allocation counters (`--check-leaks`), `bf test` never runs multiple tests in the same process.

```mermaid
sequenceDiagram
    participant Parent as "bf test (Parent Process)"
    participant Stage as "TempDir Stage (if bundle)"
    participant Worker as "bf __run-test (Child Process)"
    participant Thunk as "bf __run-thunk (Grandchild, if expect_exit)"

    Parent->>Stage: "bundles::prepare(root, tests=true, locked)"
    Parent->>Parent: "discover_test_files(*_test.bf) & compile_file() once per file"
    loop Each matching f.is_test && f.params.is_empty()
        Parent->>Worker: "spawn: bf __run-test <file> <fn_name> --result-file <tmp.json>"
        Worker->>Worker: "set_runtime_env(BF_CURRENT_SOURCE_FILE, BF_EXE_PATH)"
        Worker->>Worker: "compile_file() -> bridge::jit() -> jit.run_test(fn_name)"
        opt Test calls testing.expect_exit
            Worker->>Thunk: "bf-rt spawns: bf __run-thunk <file> <thunk_id>"
            Thunk-->>Worker: "exit code (e.g. non-zero trap/exit)"
        end
        Worker->>Parent: "write TestRunResult JSON to <tmp.json> & exit"
        Parent->>Parent: "parse result JSON, enforce --check-leaks, delete <tmp.json>"
    end
    Parent->>Parent: "print summary or TestSuiteReport JSON"
```

### Key Test Runner Invariants ([main.rs](../../../crates/bf-cli/src/main.rs#L802-L1135))

- **Environment handoff (`set_runtime_env`, [main.rs](../../../crates/bf-cli/src/main.rs#L97-L106)):** Sets `BF_CURRENT_SOURCE_FILE` (canonicalized path) and `BF_EXE_PATH` (`current_exe()`) before invoking JIT code so `bf_rt_testing_expect_exit` knows which `bf` binary and source file to spawn for `__run-thunk`.
- **Leak detection (`--check-leaks`, [main.rs](../../../crates/bf-cli/src/main.rs#L951-L968)):** A passing test fails if `rc_stats.allocs != rc_stats.frees || rc_stats.sidecars_alloc != rc_stats.sidecars_freed || rc_stats.live_bytes != 0`.
- **Crash handling ([main.rs](../../../crates/bf-cli/src/main.rs#L990-L1012)):** If the worker terminates abnormally without writing `--result-file`, the parent synthesizes a failed `TestCaseReport` with the process exit code and captured `stderr`.
- **Bundle label mapping ([main.rs](../../../crates/bf-cli/src/main.rs#L868-L876)):** When running staged bundle tests from a `TempDir`, display paths are rewritten back to `<manifest.test_dir>/<relative_path>` using `/` separators.

---

## 4. Cargo-Free Native Linker Driver & Cargo Fallback (`native.rs`)

### Object Compilation Cache (`native::object`)

`native::object` ([native.rs](../../../crates/bf-cli/src/native.rs#L353-L374)) caches Cranelift AOT `NativeObject` outputs (`object` bytes, `metadata.json`, `ClifDump`) in `bf_bundle::cache` under kind `"objects"`. The cache key hashes `bf_codegen::object_target(ir, release)`, `[release, checked, BF_STRIP_DOCS]`, every source string in `SourceDb`, and the serialized `IrModule` JSON.

### Build Path Dispatch (`native::build`)

```mermaid
flowchart TD
    B["native::build(args)"] --> COMP["compile_file() -> native::object() -> program.o"]
    COMP --> CHECK1{"!library && !has_rust &&\nruntime/libbf_standalone.a?"}
    CHECK1 -->|"Yes"| STAND["link_standalone (Cargo-free)"]
    CHECK1 -->|"No"| CHECK2{"library && !has_rust &&\nruntime/(lib)bf_staticlib.(a|lib)?"}
    CHECK2 -->|"Yes"| ARCH["archive_staticlib (Cargo-free)"]
    CHECK2 -->|"No"| CARGO["Cargo fallback: synthetic crate + cc::Build + bf-rt"]

    STAND -->|"Windows"| WLD["rust-lld.exe -flavor gnu + MinGW CRT + Win32 libs"]
    STAND -->|"Linux"| LLD["zig ld.lld -static -pie + musl CRT + libunwind.a + libc.a"]
    STAND -->|"macOS"| MLD["zig build-exe -O ReleaseFast -lc"]

    ARCH -->|"Windows"| WAR["rust-lld.exe -flavor link /lib"]
    ARCH -->|"Linux / macOS"| ZAR["zig ar rcs (or zig ar -M MRI script with local C libs)"]
```

### Platform Linker Matrix (`link_standalone` & `archive_staticlib`)

| Target | Standalone Executable (`link_standalone`, [native.rs](../../../crates/bf-cli/src/native.rs#L23-L128)) | Static Library (`archive_staticlib`, [native.rs](../../../crates/bf-cli/src/native.rs#L132-L214)) |
| :--- | :--- | :--- |
| **Windows (`x86_64` / `aarch64`)** | `rust-lld.exe -flavor gnu -m <i386pep\|arm64pe> -Bstatic --no-insert-timestamp crt2.o crtbegin.o --gc-sections -s program.o <local_c_libs> libbf_standalone.a -L <runtime> -l<sys> -lmingw32 -lbuiltins -lunwind -lmoldname -lmingwex -lmsvcrt -ladvapi32 -lshell32 -luser32 -lkernel32 -lntdll -lws2_32 -lbcrypt -lbcryptprimitives -luserenv -lsynchronization crtend.o` | `rust-lld.exe -flavor link /lib /out:out.lib program.o bf_staticlib.lib <local_c_libs>` |
| **Linux (static musl PIE)** | `zig ld.lld -static -pie --no-dynamic-linker -z noexecstack rcrt1.o crti.o crtbeginS.o --gc-sections -s program.o <local_c_libs> libbf_standalone.a -l<sys> libunwind.a libc.a crtendS.o crtn.o` | No local C libs: copy `libbf_staticlib.a` -> `out.a` + `zig ar --format=gnu rcs out.a program.o`. With local C libs: pipe MRI script (`CREATE`/`ADDLIB`/`ADDMOD`/`SAVE`/`END`) to `zig ar --format=gnu -M`. |
| **macOS (`x86_64` / `aarch64`)** | `zig build-exe -O ReleaseFast -target <arch>-macos.11.0 -lc -fno-compiler-rt -fno-ubsan-rt --zig-lib-dir <runtime/lib> -femit-bin=app program.o <local_c_libs> libbf_standalone.a -l<sys>` | Same as Linux with `--format=darwin`. |

### Cargo Fallback & Warm Target Locking (`native::build` & `native::cargo`)

When `has_rust_imports(&ir)` is true or the prebuilt `runtime/` archives are absent ([native.rs](../../../crates/bf-cli/src/native.rs#L455-L547)):
1. Locates `bf-rt`: prefers vendored `runtime/crates/bf-rt` + `runtime/Cargo.lock` + `.cargo/config.toml` pointing to `runtime/vendor`, otherwise falls back to the dev workspace `crates/bf-rt`. If neither exists (Cargo-free release trying to compile `extern "rust"`), returns a clear error.
2. Generates a temporary Cargo crate with `build.rs` (`cc::Build::new().object("program.o").compile("bf_native_code")`), `metadata.json`, and `program.rs`:
   - Exports `#[unsafe(no_mangle)] pub extern "C" fn bf_native_descriptor(index: usize) -> usize`, lazily initializing `bf_rt::arena::NativeDescriptors::load(include_bytes!("metadata.json"))` via `OnceLock`.
   - Embeds FFI bridge glue from `bridge::native_source` and (for executables) a `main()` calling `bf_rt_init(); init_bridges(); set_args(...); std::process::exit(bf_main_trampoline())`.
3. Invokes `native::cargo` ([native.rs](../../../crates/bf-cli/src/native.rs#L551-L579)):
   - Reuses a shared `--target-dir` (`BF_CACHE_DIR` or `<temp>/blowfish-native`) across invocations to keep dependencies warm.
   - Serializes concurrent Cargo builds via an OS file lock on `<cache>/build.lock` (`lock.lock()`).
   - Passes `BF_GENERATED_ROOT=<temp_dir>` (referenced as `const _: &str = env!("BF_GENERATED_ROOT")` inside generated `lib.rs`/`program.rs`/`build.rs`) so Cargo invalidates its fingerprint whenever a fresh `TempDir` is generated!

### Cargo-Free JIT Linking of Static C Archives (`native::link_c_jit_dylib`)

`native::link_c_jit_dylib` ([native.rs](../../../crates/bf-cli/src/native.rs#L218-L351)) links static C archives (`.a`/`.lib`) into a temporary shared library for `bf run`/`bf test`:
- **Windows:** Generates an `EXPORTS` `.def` file for the requested C symbols and invokes `rust-lld.exe -flavor link /dll /noentry /alternatename:_fltused=__ImageBase /machine:<x64|arm64> /def:...` against the archives and bundled MinGW/Win32 import archives.
- **macOS:** Invokes `zig build-lib -dynamic` passing `-Wl,-exported_symbol,_<sym>` for each requested symbol.
- **Linux (static musl):** Explicitly errors (`"static Linux JIT cannot dlopen foreign shared objects; use bf build instead"`) because a statically linked musl `bf` binary cannot `dlopen` dynamic objects.

---

## 5. Foreign Symbol Loading & Rust Bridge Compilation (`bridge.rs`)

### Package Grouping & C Library Discovery

`bindings_root` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L32-L38)) locates `<stage>/bindings` from the staged source path, and `package_dir_for_module` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L21-L30)) maps each IR function's `bf_bundle_<i>` module prefix (or root) to its isolated `bindings/bf_bundle_<i>` directory.

- `groups_filtered` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L40-L52)) partitions non-export foreign functions by package directory, separating `extern "rust"` (`ext.source.is_some()`) from `extern "C"` (`ext.source.is_none()`).
- `resolve_c_libs` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L56-L108)) collects `ffi.c_libs` from every participating package's `bundle.json`, classifying existing files under `source/<name>` as local archives/shared libs and `[A-Za-z0-9_.-]+` names as system libraries.

### Rust Bridge Shim Crate Synthesis (`bridge::compile`)

`bridge::compile` — [bridge.rs](../../../crates/bf-cli/src/bridge.rs#L128-L273):

```python
def compile_rust_bridge(package_dir: Path, ir: IrModule, fn_indices: list[int], aot: bool, release: bool) -> Product:
    # 1. Seed cache key with compiler ID, mode, Cargo.toml, Cargo.lock, `rustc -vV`,
    #    and toolchain env vars (RUSTFLAGS, CARGO_ENCODED_RUSTFLAGS, CARGO_BUILD_TARGET, RUSTUP_TOOLCHAIN, RUSTC)
    key = cache.Key()
    add_build_inputs(key, release, aot, manifest, cargo_lock, rustc_version, env_vars)

    # 2. Emit build.rs for package c_libs (hashing local archive bytes into cache key)
    # 3. Recursively copy package/source/ -> temp/source/ in sorted order, hashing every path & file into key
    #    If ffi.rust_bridge is set, emit: `#[path="source/<bridge>"] pub mod bf_bridge_<hash>;`
    # 4. Emit vtable initializer:
    #    `#[unsafe(no_mangle)] pub unsafe extern "C" fn <init>(v: *const BfRtVtable) { let _ = API.set(*v); }`
    #    where init = "__bf_ffi_init_<hash>" (AOT staticlib) or "__bf_ffi_init" (JIT cdylib)
    # 5. Validate each imported fn's source ("bridge" requires ffi.rust_bridge; crates must be in ffi.rust_crates | std | core)
    #    and emit `__bf_import_<i>` via `abi::Emitter::import`
    # 6. Write Cargo.toml (crate-type = ['staticlib'] if aot else ['cdylib']) & lib.rs; hash both into key

    offline = rust_crates_is_empty(meta)
    pinned = offline or cargo_lock_exists(temp_dir)
    cache_entry = key.entry("ffi")
    if pinned and (cached_bytes := cache_entry.read()) is not None:
        write_file(temp_dir / artifact_name, cached_bytes)
        return Product(path=temp_dir / artifact_name, ...)
    artifact_path = native.cargo(temp_dir, release, artifact_name, offline)
    if pinned:
        cache_entry.publish(read_file(artifact_path))
    return Product(path=artifact_path, ...)
```

### JIT Symbol Resolution & Guard Lifetime (`bridge::jit`)

`bridge::jit` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L359-L448)) resolves every foreign symbol before calling `bf_codegen::compile_with_assembly`:

1. **`extern "rust"` packages:** Compiles each package's `cdylib`, loads it via `libloading::Library::new`, immediately calls `__bf_ffi_init(&bf_rt::FFI_API)` to wire up the host runtime vtable, and resolves each `__bf_import_<i>` symbol pointer.
2. **`extern "C"` symbols:**
   - Partitions local C files into dynamic (`.dll`, `.so`, `.dylib`, `.so.*`) vs static archives.
   - Searches loaded dynamic local files and system libraries (`try_open_system_lib`, [bridge.rs](../../../crates/bf-cli/src/bridge.rs#L339-L357), probing platform prefixes/suffixes like `lib<name>.so`, `lib<name>.so.6`, `lib<name>.dylib`, `<name>.dll`).
   - For any remaining unresolved symbols when static archives exist, tries `native::link_c_jit_dylib` (Cargo-free) first, falling back only in dev builds to `compile_c_static_for_jit_cargo` ([bridge.rs](../../../crates/bf-cli/src/bridge.rs#L277-L337)), which compiles a minimal Cargo `cdylib` with a `__bf_cjit_keep` XOR anchor and Windows `/DEF:exports.def` so symbols are exported and not dead-stripped.
3. **Lifetime guard:** Boxes `(rust_libs, c_libs_guard)` (holding every `libloading::Library` and `TempDir`) into `Box<dyn Send + Sync>` and transfers ownership to `CompiledJit` so dynamic libraries stay mapped for the entire JIT lifetime.

---

## 6. Slot-Buffer ABI Marshaling (`abi.rs`, `bridge_prelude.txt`, `ffi_api.rs`)

### Runtime Vtable & Crossing Boundary

To prevent cross-DLL heap mismatches (especially on Windows where each DLL may have its own allocator), all heap allocations and panics inside generated Rust bridges delegate back to the host Blowfish runtime through `BfRtVtable` ([ffi_api.rs](../../../crates/bf-rt/src/ffi_api.rs#L3-L10), included verbatim into every bridge crate):

```python
@dataclass  # #[repr(C)]
class BfRtVtable:
    alloc_str: FnPtr[[ptr_u8, usize], ptr_u8]    # allocates Blowfish Str box
    alloc_bytes: FnPtr[[ptr_u8, usize], ptr_u8]  # allocates Blowfish Bytes buffer
    alloc_box: FnPtr[[usize, usize], ptr_u8]     # allocates 16-byte aligned Perceus box (rc=1 header at [0..8])
    panic: FnPtr[[ptr_u8, usize], NoReturn]      # routes caught Rust panics into Blowfish runtime panic
```

`bridge_prelude.txt` ([bridge_prelude.txt](../../../crates/bf-cli/src/bridge_prelude.txt#L1-L34)) provides the low-level slot helpers:
- `read<T>` / `put<T>`: unaligned pointer load/store.
- `object(dst, size)`: calls `(rt().alloc_box)(size, 16)`, zeroes bytes `[8..size)` (preserving the 8-byte Perceus RC header), stores the box pointer into `dst`, and returns the box base.
- `text(p)` → `&str`: loads box pointer `b = read(p)`, reads `len` at `b + 16` and UTF-8 slice at `b + 24`.
- `bytes(p)` → `&[u8]`: loads box pointer `b = read(p)`, reads slice `offset` at `p + 8` and `len` at `p + 16`, returns slice at `b + 24 + offset`.
- `write_text` / `write_bytes`: allocates via `rt().alloc_str` / `rt().alloc_bytes` and writes the Blowfish fat representation (`[ptr]` for `Str`, `[ptr, offset=0, len]` for `Bytes`).
- `guard(f)`: wraps the bridge call in `std::panic::catch_unwind(AssertUnwindSafe(f))`, downcasting `String` or `&str` panic payloads and forwarding them to `(rt().panic)(ptr, len)` so Rust unwinding never crosses an `extern "C"` boundary!

### Private Slot-Array Convention (`abi::Emitter`)

The private edge between Cranelift-compiled Blowfish code and `abi.rs` adapters is an array of aligned slot pointers `slots: *mut *mut u8`:

```text
slots[0 .. N-1]           -> input parameter slots (aligned Blowfish layout)
slots[N]                  -> return value output slot
slots[N+1 .. N+M]         -> updated value output slots for each `mut` parameter (in order)
```

```mermaid
flowchart LR
    BF["Cranelift Blowfish Caller"] -->|"__bf_import_i(slots: *mut *mut u8)"| SHIM["Generated Rust Shim (abi.rs)"]
    SHIM -->|"guard(catch_unwind) + decode slots[0..N]"| TARGET["Rust Crate / Bridge / C Function"]
    TARGET -->|"return value + &mut updates"| SHIM
    SHIM -->|"encode return -> slots[N], mut -> slots[N+1..]"| BF
    SHIM -.->|"alloc_str / alloc_bytes / alloc_box / panic"| RT["Host BfRtVtable (bf-rt)"]
```

### Type Encoding & Decoding Rules ([abi.rs](../../../crates/bf-cli/src/abi.rs#L22-L298))

- **C-layout records (`Emitter::ty`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L22-L50)):** Deduplicates nominal record types in `self.records`, emitting `#[repr(C)] #[derive(Clone, Copy)] pub struct BfRecord<i> { ... }`.
- **Zero-copy C pass-through (`flat`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L52-L58)):** For non-Rust `extern "C"` by-ref parameters whose type is `repr_c` (or an unboxed array of flat types), passes the payload pointer directly (`payload.cast()`) with zero copying.
- **Boxed vs inline payloads (`payload` / `encode`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L59-L176)):** Uses `t.is_boxed()` and `t.boxed_alloc_metrics(&ir.type_defs)` (`(payload_offset, total_size)`) — matching Cranelift's exact layout.
- **`Nullable(T)` (`Option<T>` in Rust):**
  - If `inner.uses_null_niche()`: presence is `read::<usize>(p) != 0` at offset `0`; `Some` writes payload at offset `0`.
  - Otherwise: tag byte `u8` at offset `0`, payload at offset `inner.mem_layout().1` (alignment).
- **`Variant` (`Result<T, E>` via `BfResult`):** Canonical sorted arm order sets `Err = 0`, `Ok = 1` ([ffi_api.rs](../../../crates/bf-rt/src/ffi_api.rs#L27-L45)). Tag offset is `8` when boxed (right after the 8-byte RC header) or `0` when inline; payload offset is `boxed_alloc_metrics.0` when boxed or `align_up(1, align.max(8))` when inline (`variant`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L112-L118)).
- **Normalization & Null Safety (`normalize`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L177-L202)):** When encoding C return values / structs back into Blowfish, recursively normalizes every `Bool` (`u8::from(v != 0)`) and asserts every `RawPtr` is non-null (`assert!(!x.is_null())`).
- **Two-Phase `extern "C"` Export Wrapper (`Emitter::export`, [abi.rs](../../../crates/bf-cli/src/abi.rs#L299-L341)):** Used only when `has_rust` triggers the Cargo fallback (otherwise `bf-codegen::foreign` exports directly into `program.o`). Allocates 16-byte-aligned `[0u128; words]` stack buffers for all slots, encodes inputs, calls `__bf_export_<i>(slots, release=0)` to execute Blowfish code, decodes `mut` outputs and return value into C values, then calls `__bf_export_<i>(slots, release=1)` to release Blowfish RC references held in the slot buffers.

---

## Key Call-Stacks

### Call-Stack 1: `bf build` (Cargo-Free Standalone Executable)

```text
bf_cli::main -> 16 MiB thread -> run_cli                       [crates/bf-cli/src/main.rs#L32-L85]
  └─ native::build(args)                                       [crates/bf-cli/src/native.rs#L376-L547]
       ├─ bundles::prepare_build(path, locked, library)        [crates/bf-cli/src/bundles.rs#L85-L118]
       │    └─ Graph::resolve -> Graph::stage(false)           [crates/bf-bundle/src/stage.rs#L12-L178]
       ├─ compile_file(source, checked_overflow)               [crates/bf-cli/src/main.rs#L227-L302]
       │    ├─ parse_source + load_local_modules_recursive     [crates/bf-cli/src/main.rs#L187-L225]
       │    ├─ bf_stdlib::load_std_modules
       │    ├─ bf_types::check_program / check_modules
       │    └─ bf_ir::lower_program_to_pass + verify_module_at_pass
       ├─ native::object(&db, &ir, release, checked)           [crates/bf-cli/src/native.rs#L353-L374]
       │    ├─ cache::Key::entry("objects") -> read / publish
       │    └─ bf_codegen::compile_object(&ir, release)
       ├─ bridge::resolve_c_libs(source, &ir)                  [crates/bf-cli/src/bridge.rs#L56-L108]
       └─ native::link_standalone(&runtime, dir, &out, ...)    [crates/bf-cli/src/native.rs#L23-L128]
            └─ Command("rust-lld.exe" | "zig") -> copy exe to out
```

### Call-Stack 2: `bf run` with `extern "rust"` & `extern "C"`

```text
bf_cli::cmd_run(args)                                          [crates/bf-cli/src/main.rs#L304-L409]
  ├─ bundles::prepare(path, false, locked)                     [crates/bf-cli/src/bundles.rs#L82-L84]
  ├─ bf_rt::set_args(trailing_args) + set_runtime_env(entry)   [crates/bf-cli/src/main.rs#L97-L106]
  ├─ compile_file(&file_path, checked_overflow)                [crates/bf-cli/src/main.rs#L297-L302]
  ├─ bridge::jit(&file_path, &ir, emit_asm)                    [crates/bf-cli/src/bridge.rs#L359-L448]
  │    ├─ (extern "rust") bridge::compile(dir, ir, indices, aot=false) [crates/bf-cli/src/bridge.rs#L128-L273]
  │    │    ├─ abi::Emitter::import(idx, hash)                 [crates/bf-cli/src/abi.rs#L224-L298]
  │    │    ├─ cache::Key::entry("ffi") -> read / publish
  │    │    └─ native::cargo(dir, false, cdylib, offline)      [crates/bf-cli/src/native.rs#L551-L579]
  │    ├─ libloading::Library::new(cdylib) -> __bf_ffi_init(&bf_rt::FFI_API)
  │    ├─ (extern "C") dynamic libs / system libs -> fallback native::link_c_jit_dylib [crates/bf-cli/src/native.rs#L218-L351]
  │    └─ bf_codegen::compile_with_assembly(&ir, &symbols, guard, emit_asm)
  └─ jit.run_main()                                            [crates/bf-cli/src/main.rs#L402-L408]
```
