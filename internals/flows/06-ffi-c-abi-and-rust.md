# Flow 06: Native Interop — Direct C ABI & Automated `extern "rust"` Bridges

## Executive Brief

Blowfish provides two orthogonal, type-checked native interop pipelines selected automatically per foreign declaration and module composition:

- **Path A — Direct Cargo-Free C ABI (`extern "C"`, `pub extern "C" fn`, `repr(C)`, `ref`/`mut`/`RawPtr`):** Cranelift lowers imports and exports directly to the target platform's native C calling convention (**System V AMD64**, **Windows x64 Fastcall**, or **AAPCS64 / AppleAarch64**) inside `program.o` / JIT memory — requiring **zero generated Rust shims and zero Cargo invocations** for `bf run`, `bf build`, and `bf build --staticlib`.
- **Path B — Automated `extern "rust"` Bridge (`ffi.rust_bridge` & `ffi.rust_crates`):** Synthesizes an isolated, content-addressed Rust shim crate (`cdylib` for JIT, `staticlib` for AOT) communicating with Cranelift over a uniform pointer-slot array ABI (`__bf_import_<i>` / `__bf_export_<i>`) and routing all allocations and caught Rust panics back into the host runtime through `BfRtVtable`.

- **Crates Traversed:** `bf-bundle` $\rightarrow$ `bf-syntax` $\rightarrow$ `bf-types` $\rightarrow$ `bf-hir` $\rightarrow$ `bf-ir` $\rightarrow$ `bf-codegen` $\rightarrow$ `bf-cli` $\rightarrow$ `bf-rt` / `bf-standalone` / `bf-staticlib`.
- **Companion Component Docs:**
  - [bf-syntax](../components/frontend/bf-syntax.md)
  - [FFI, OS & Concurrency Type Checking](../components/types/ffi-os-concurrency-types.md), [HIR & Hybrid Layout](../components/types/bf-hir.md)
  - [Native C-ABI & Foreign Lowering](../components/codegen/native-c-abi-foreign.md), [Cranelift Codegen](../components/codegen/cranelift-codegen.md)
  - [Concurrency, OS, TLS & Archives (`ffi_api.rs`, `bf-staticlib`)](../components/runtime/concurrency-os-tls-and-archives.md)
  - [bf-bundle](../components/tooling/bf-bundle.md), [bf-cli](../components/tooling/bf-cli.md)

> [!IMPORTANT]
> **Selection Boundary Between Path A and Path B:**
> - **Imports (`foreign::import`, [foreign.rs](../../crates/bf-codegen/src/foreign.rs#L1041-L1057)):** Dispatches to direct native C (`c_import`) whenever `ext.source.is_none()` (`extern "C"`), and to the slot-array adapter (`__bf_import_<i>`) whenever `ext.source.is_some()` (`extern "rust" from "..."`).
> - **Exports (`foreign::export`, [foreign.rs](../../crates/bf-codegen/src/foreign.rs#L1118-L1129)):** Dispatches to direct native C (`c_export`) whenever `!has_rust_imports(ir)`, and falls back to two-phase slot-array `__bf_export_<i>` (wrapped by `abi::Emitter::export` in the Cargo host crate) only when the module also links `extern "rust"` bridges.

---

## High-Level Dispatch Architecture

```mermaid
flowchart TD
    SRC["Blowfish Source + bundle.json"] --> PARSE["bf-syntax::parse_extern()\nAuto-attaches EffectSpec to imports"]
    PARSE --> TCHK["bf-types::ffi\nvalidate_repr() & validate_foreign()\nabi_type(ty, rust=bool, seen)"]
    TCHK --> HIR["bf-hir::layout\ninline_layout() for flat repr(C)\n+ finalize_program_layouts()"]
    HIR --> IR["bf-ir (Perceus IR)\nOwned/Borrowed modes preserved"]
    IR --> SPLIT{"ext.source.is_none() &\n!has_rust_imports(ir)?"}

    SPLIT -->|"Path A: Direct C ABI"| C_CG["bf-codegen::foreign\nc_import() / c_export()\nabi_family + classify_c_type"]
    C_CG -->|"JIT"| C_JIT["bf-cli::bridge::jit\ndylib/syslib or native::link_c_jit_dylib"]
    C_CG -->|"AOT exe"| C_EXE["bf-cli::native::link_standalone\nrust-lld / zig + libbf_standalone.a"]
    C_CG -->|"AOT --staticlib"| C_LIB["bf-cli::native::archive_staticlib\nrust-lld /lib or zig ar + bf_staticlib"]

    SPLIT -->|"Path B: extern rust Bridge"| R_CG["bf-codegen::foreign\n__bf_import_i / __bf_export_i\nSlot-Array ABI"]
    R_CG --> R_EMIT["bf-cli::bridge::compile + abi::Emitter\nbridge_prelude.txt + BfRtVtable + catch_unwind"]
    R_EMIT -->|"JIT"| R_JIT["Cargo cdylib -> libloading\n__bf_ffi_init(&bf_rt::FFI_API)"]
    R_EMIT -->|"AOT"| R_AOT["Cargo staticlib + bridge::native_source\ninit_bridges() -> __bf_ffi_init_<hash>"]
```

---

## Path A: Direct Cargo-Free C ABI (`extern "C"` & `pub extern "C" fn`)

### Concrete Example (Path A)

```blowfish
repr(C)
pub type Frame = {
    flags: u32,
    ok: Bool,
    payload: [u8; 40],   // > 32B: Perceus-boxed in Blowfish, flat 40B inline in C!
}

extern "C" {
    fn c_transform(ref cfg: Frame, mut out: Frame, ctx: RawPtr[u8]) -> Frame
}

pub extern "C" fn bf_score(ref f: Frame, mut out: Frame) -> i64 {
    out = c_transform(f, out, ctx_ptr)
    if out.ok { 1 } else { 0 }
}
```

### Stage-by-Stage Trace (Path A)

#### 1. Parsing (`bf-syntax`)
`Parser::parse_extern` ([parser.rs](../../crates/bf-syntax/src/parser.rs#L195-L260)) validates `("C", export, source=None)`:
- `extern "C" { ... }` parses signature-only imports (`E_FFI_BODY` if a body is present), records 0-based `ref` parameter indices in `FnDecl.refs`, and **automatically attaches `EffectSpec { explicit_tags: None }`** so every FFI call is effectful even if the author omitted `effect`.
- `pub extern "C" fn ...` parses an exported function with a body (`Foreign { abi: "C", source: None, export: true }`).
- `repr(C)` ([parser.rs](../../crates/bf-syntax/src/parser.rs#L268-L281)) sets `TypeDecl.repr_c = true` (`pub` allowed before or after `repr(C)`).

#### 2. Signature & Layout Eligibility (`bf-types/src/ffi.rs`)
- `validate_repr` ([ffi.rs](../../crates/bf-types/src/ffi.rs#L67-L84)) forbids generic `type_params` on `repr(C)` types and runs `abi_type(ty, rust=false, seen)` ([ffi.rs](../../crates/bf-types/src/ffi.rs#L31-L66)):
  - Accepts `Int`, `Float`, `Bool`, `RawPtr`, `Nullable(RawPtr(_))`, fixed `Array(elem, n > 0)` of C-ABI elements, and non-recursive non-empty `repr(C)` records with no optional fields (backtracking `seen` so DAG reuse of a `repr(C)` struct across multiple fields is allowed).
  - Rejects `Str`, `Bytes`, `Char`, `Vec`, `Map`, closures, `dyn`, variants, and non-pointer `Nullable(T)` with `E_REPR_C` / `E_FFI_TYPE`.
- `validate_foreign` ([ffi.rs](../../crates/bf-types/src/ffi.rs#L85-L121)) rejects generic params, unannotated params, simultaneous `ref` + `mut`, and non-extern `ref` params (`E_FFI_REF`), while permitting `Unit` exclusively as a return type.

#### 3. Flat Inline C Layout vs. Perceus Boxing (`bf-hir/src/layout.rs`, `bf-rt/src/arena.rs`)
Because `Frame` is 48 bytes (`> UNBOXED_MAX_BYTES = 32`), standalone `Frame` values in Blowfish live on the heap behind an 8-byte pointer `[ header: i64 | 48B C payload ]`. However, **inside** `Frame`, `payload: [u8; 40]` must NOT be stored as an 8-byte pointer to a separate array box — C expects 40 contiguous bytes inline!
- `inline_layout` ([layout.rs](../../crates/bf-hir/src/layout.rs#L191-L212)) computes flat sizes/alignments for nested `Array` and `repr(C)` `Record` fields without applying the 32B boxing threshold.
- At runtime, whenever Blowfish code reads or writes a `> 32B` field (like `f.payload`) on a `repr(C)` struct, `bf-codegen` routes through `bf_rt_c_field` ([arena.rs](../../crates/bf-rt/src/arena.rs#L690-L758)), which copies inline C bytes into a fresh `header = 1` Perceus box on read (`write = 0`) and copies back + drops the standalone box on write (`write = 1`).

#### 4. Target ABI Classification & Native Thunks (`bf-codegen/src/foreign.rs`)

`abi_family` ([foreign.rs](../../crates/bf-codegen/src/foreign.rs#L132-L141)) inspects the Cranelift `TargetIsa` (`WindowsFastcall` -> `WinX64`, `aarch64` -> `Aarch64`, else `SysVX64`), and `classify_c_type` ([foreign.rs](../../crates/bf-codegen/src/foreign.rs#L215-L306)) maps every C type to a `CPass` (`Void | Scalar | Regs | Indirect | StructArg`):

| Platform (`AbiFamily`) | Struct / Array Classification Rules (`classify_c_type`) |
|---|---|
| **`WinX64`** | Size in `{1, 2, 4, 8}` -> `CPass::Regs` (1 integer reg `I8`/`I16`/`I32`/`I64`); any other size (`3, 5, 6, 7, > 8`) -> `CPass::Indirect` (pointer param or `ArgumentPurpose::StructReturn`). |
| **`Aarch64`** | First checks `hfa_info` ([foreign.rs](../../crates/bf-codegen/src/foreign.rs#L177-L213)): `1..=4` identical `f32`/`f64` leaves with zero padding -> `CPass::Regs(k x F32/F64)`. Else `size <= 16` -> `1..=2 x I64`; `size > 16` -> `CPass::Indirect`. |
| **`SysVX64`** | `size > 16` -> `CPass::Indirect` (`StructReturn`) for return, `CPass::StructArg(align_up(sz, 8))` (`ArgumentPurpose::StructArgument`) for params. `size <= 16` -> scans up to 2 eightbytes via `collect_c_leaves`; any integer/pointer leaf forces `I64` over SSE (`F32`/`F64`). |

```python
# crates/bf-codegen/src/foreign.rs#L422-L1035 — Direct C ABI marshaling invariants
def c_import_runtime_steps(params_ssa):
    # 1. Spill Blowfish Fast params into local stack slots (bf_param_slots)
    # 2. If return is CPass::Indirect, allocate zeroed `sret_buf` as C arg 0 (StructReturn)
    # 3. Marshal each parameter:
    #    - `mut` param  -> ALWAYS copy into fresh aligned C stack buffer (`emit_bf_to_c`,
    #                      stripping 8B Perceus header + pad on boxed >32B values) so C
    #                      can NEVER mutate aliased Blowfish CoW memory in place!
    #    - `ref` param  -> if `is_c_flat(ty)`: ZERO-COPY pointer (`box_ptr + payload_off`
    #                      or `bf_slot`); else copy into fresh C stack buffer
    #    - by-value     -> Scalar / load_c_chunks(Regs) / Indirect ptr / StructArg ptr
    # 4. Call external native C symbol `ext.symbol(c_args...)`
    # 5. Unmarshal return & every `mut` C buffer via `emit_c_to_bf`:
    #    - If boxed (>32B): allocate fresh Perceus box (`bf_rt_alloc_box`, header = +1)
    #    - Copy C bytes into payload and run `emit_validate_c_mem`:
    #        * Bool      -> normalize byte in-place to `b != 0` (0 or 1)
    #        * RawPtr(_) -> `emit_trap_if_null_ptr`: if p == 0 -> `bf_rt_trap_overflow()` + trap(1)
    #        * Nullable  -> skipped (0x0 is valid null)
    # 6. Drop `ParamMode::Owned` input slots (`bf_rt_ops_drop`) since C callee cannot drop them
    # 7. Return Blowfish multi-value `[primary_ret..., mut_outs...]`

def c_export_runtime_steps(c_args):
    # 1. Unconditionally call `bf_rt_init()` so C hosts linking `--staticlib` never need manual init!
    # 2. Unmarshal each C param via `emit_c_to_bf` (validating Bool/RawPtr, boxing >32B, saving mut_ptrs)
    # 3. Call internal `CallConv::Fast` Blowfish body -> `[ret..., mut_outs...]`
    # 4. Drop `ParamMode::Borrowed` input slots (body already consumed `Owned` params)
    # 5. For each `mut` write-back: `emit_bf_to_c` into caller's `mut_ptr`, then drop temp Blowfish box
    # 6. Marshal primary return to C registers or `sret_ptr`, then drop temp return box
```

```mermaid
sequenceDiagram
    participant C_Host as "C Host (Native C ABI)"
    participant Exp as "bf_score (c_export)"
    participant Body as "bf_fn_bf_score (Fast)"
    participant Imp as "c_transform (c_import)"
    participant CLib as "External C Lib (c_transform)"

    C_Host->>Exp: "Native C args (f_ptr, out_ptr)"
    Exp->>Exp: "call bf_rt_init()"
    Note over Exp: "emit_c_to_bf(f_ptr) & emit_c_to_bf(out_ptr)<br/>allocates Perceus boxes + emit_validate_c_mem"
    Exp->>Body: "call Fast(f_box, out_box)"
    Body->>Imp: "call Fast(f_box, out_box, ctx_ptr)"
    Note over Imp: "ref f (is_c_flat): ZERO-COPY f_box + payload_off<br/>mut out: CoW-safe copy to fresh c_out_buf"
    Imp->>CLib: "call C c_transform(&sret, f_payload, c_out_buf, ctx_ptr)"
    CLib-->>Imp: "writes sret & c_out_buf"
    Note over Imp: "emit_c_to_bf(sret) + emit_c_to_bf(c_out_buf)<br/>re-boxes >32B, normalizes Bool, traps NULL RawPtr<br/>drops Owned inputs"
    Imp-->>Body: "[ret_box, updated_out_box]"
    Body-->>Exp: "[score: i64, updated_out_box]"
    Note over Exp: "drop Borrowed input boxes<br/>emit_bf_to_c(updated_out_box -> out_ptr) + drop"
    Exp-->>C_Host: "return score (i64)"
```

#### 5. Cargo-Free Native Linking & JIT Dylib Synthesis (`bf-cli/src/native.rs`, `bridge.rs`)

- **JIT (`bf run` / `bf test` — `bridge::jit`, [bridge.rs](../../crates/bf-cli/src/bridge.rs#L407-L497)):**
  1. `resolve_c_libs` ([bridge.rs](../../crates/bf-cli/src/bridge.rs#L59-L114)) classifies `ffi.c_libs` into local files (`source/<name>`) vs system libraries (`[A-Za-z0-9_.-]+`).
  2. Searches dynamic local libraries (`.dll`/`.so`/`.dylib`) and system libraries via `try_open_system_lib` ([bridge.rs](../../crates/bf-cli/src/bridge.rs#L385-L405)).
  3. If unresolved C symbols remain and static archives (`.a`/`.lib`) exist, invokes **`native::link_c_jit_dylib`** ([native.rs](../../crates/bf-cli/src/native.rs#L224-L344)):
     - **Windows:** Generates an `EXPORTS` `.def` file and links a temporary DLL via `rust-lld.exe -flavor link /dll /noentry /alternatename:_fltused=__ImageBase /machine:<x64|arm64> /def:...`.
     - **macOS:** Invokes `zig build-lib -dynamic` with `-Wl,-exported_symbol,_<sym>` per needed symbol.
     - **Linux (static musl):** Explicitly errors (`"static Linux JIT cannot dlopen foreign shared objects; use bf build instead"`).
     - Falls back to `compile_c_static_for_jit_cargo` ([bridge.rs](../../crates/bf-cli/src/bridge.rs#L310-L383)) only in dev checkouts lacking bundled `runtime/`.
- **AOT Standalone Executable (`bf build` — `native::link_standalone`, [native.rs](../../crates/bf-cli/src/native.rs#L22-L138)):** Links `program.o` + local C archives + `libbf_standalone.a` + system libs completely Cargo-free using `rust-lld.exe -flavor gnu` (Windows MinGW CRT), `zig ld.lld -static -pie` (Linux static musl), or `zig build-exe -O ReleaseFast -lc` (macOS).
- **AOT Static Library (`bf build --staticlib` — `native::archive_staticlib`, [native.rs](../../crates/bf-cli/src/native.rs#L140-L222)):** Merges `program.o` + `bf_staticlib` (`libbf_staticlib.a` / `bf_staticlib.lib`) + local C archives via `rust-lld.exe -flavor link /lib` (Windows) or `zig ar rcs` / MRI script (`CREATE`/`ADDLIB`/`ADDMOD`/`SAVE`/`END` piped to `zig ar -M`) on Linux/macOS.

---

## Path B: Automated `extern "rust"` Bridge (`ffi.rust_bridge` & `ffi.rust_crates`)

### Concrete Example (Path B)

**`bundle.json`:**
```json
{
  "schema_version": 1,
  "name": "acme/codec",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "ffi": {
    "rust_bridge": "ffi/bridge.rs",
    "rust_crates": { "crc32fast": "1.4" }
  }
}
```

**`src/main.bf`:**
```blowfish
extern "rust" from "bridge" {
    fn digest_hex(data: Bytes, mut count: u64) -> [#Ok(Str) | #Err(Str)]
}
```

**`ffi/bridge.rs`:**
```rust
pub fn digest_hex(data: &[u8], count: &mut u64) -> Result<String, String> {
    *count += data.len() as u64;
    Ok(format!("{:08x}", crc32fast::hash(data)))
}
```

### Stage-by-Stage Trace (Path B)

#### 1. Bundle Validation, Lockfile Pinning & Isolated Staging (`bf-bundle`)
- `Manifest::parse` ([lib.rs](../../crates/bf-bundle/src/lib.rs#L108-L189)) validates `ffi.rust_bridge` (safe `.rs` path present in bundle) and `ffi.rust_crates` (valid crate names + SemVer reqs).
- `bf lock` runs `Graph::pin_cargo` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L44-L61)) against a **data-only dummy crate** (`empty src/lib.rs`) to generate and SHA-256 pin `Cargo.lock` inside `bundle.lock["ffi_lock"]` without running any bundle code.
- `Graph::stage` ([stage.rs](../../crates/bf-bundle/src/stage.rs#L12-L178)) materializes per-package sandboxes under `<temp>/bindings/bf_bundle_<i>/{bundle.json, Cargo.toml, Cargo.lock, source/...}` so each package compiles against its own isolated `ffi.rust_crates` and `ffi.rust_bridge`.

#### 2. Extended Type Eligibility (`bf-types/src/ffi.rs`)
With `rust = true`, `abi_type` ([ffi.rs](../../crates/bf-types/src/ffi.rs#L31-L66)) widens the permitted FFI types beyond C:
- `Str` (`&str` / `String`), `Bytes` (`&[u8]` / `Vec<u8>`), `Char`, `Unit`
- Arbitrary `Nullable(V)` (`Option<V>`)
- Closed 2-arm `Variant { Ok(T), Err(E) }` (`Result<T, E>`), marshaled via `BfResult<T, E>` where canonical sorted arm tags assign `Err = 0`, `Ok = 1` ([ffi_api.rs](../../crates/bf-rt/src/ffi_api.rs#L27-L45)).

#### 3. Slot-Array Adapter Codegen (`bf-codegen/src/foreign.rs`)
Because Rust bridge types include fat slices (`Bytes`), heap-allocated strings (`Str`), arbitrary `Option<T>`, and `Result<T, E>`, `bf-codegen` avoids duplicating Rust ABI rules in Cranelift and instead emits a uniform **slot-array protocol**:

```text
slots: *mut *mut u8   (array of aligned Blowfish value pointers)
  slots[0 .. N-1]     -> input parameters (exact Blowfish mem_layout)
  slots[N]            -> primary return slot
  slots[N+1 .. N+M]   -> updated `mut` parameter write-back slots (in parameter order)
```

- **`foreign::import` ([foreign.rs](../../crates/bf-codegen/src/foreign.rs#L1041-L1116)):** Allocates `slots` + one zeroed aligned buffer per slot (`slot_types`), stores Fast SSA params into `slots[0..N]`, calls `extern "C" fn __bf_import_<i>(slots)`, drops `ParamMode::Owned` input slots via `bf_rt_ops_drop`, and loads `[slots[N], slots[N+1..]]` as multi-value Fast returns.
- **`foreign::export` ([foreign.rs](../../crates/bf-codegen/src/foreign.rs#L1118-L1205)):** Used when `has_rust_imports(ir)` is true. Emits two-phase `extern "C" fn __bf_export_<i>(slots, cleanup)`:
  - `cleanup == 0`: loads params from `slots[0..N]`, calls Fast body, stores return + `mut_outs` into `slots[N..]`, drops `ParamMode::Borrowed` input slots.
  - `cleanup != 0`: drops owned Blowfish return & `mut_out` boxes in `slots[N..]` *after* the Rust export shim has copied them into C values.

#### 4. Automated Shim Synthesis & `BfRtVtable` (`bf-cli/src/bridge.rs`, `abi.rs`, `bridge_prelude.txt`)

`bridge::compile` ([bridge.rs](../../crates/bf-cli/src/bridge.rs#L135-L308)) and `abi::Emitter` ([abi.rs](../../crates/bf-cli/src/abi.rs#L17-L341)) synthesize a cached Cargo crate (`crate-type = ["cdylib"]` for JIT; `["staticlib"]` for AOT):

```python
# crates/bf-cli/src/bridge.rs#L135-L308 + abi.rs#L233-L298 — Bridge crate generation
def generate_bridge_crate(pkg_dir: Path, ir: IrModule, fn_indices: list[int], aot: bool):
    # 1. Include verbatim `bf_rt::ffi_api` (BfRtVtable, BfStr, BfBytes, BfResult)
    #    and `bridge_prelude.txt` (read, put, object, text, bytes, write_text, write_bytes, guard)
    # 2. Bind host runtime vtable so bridge allocations use host's mimalloc heap (Windows DLL safe!):
    #      static API: OnceLock<BfRtVtable> = OnceLock::new();
    #      #[unsafe(no_mangle)]
    #      pub unsafe extern "C" fn __bf_ffi_init[_<hash>](v: *const BfRtVtable) {
    #          let _ = API.set(*v);
    #      }
    # 3. Mount user bridge module if ffi.rust_bridge is configured:
    #      #[path = "source/ffi/bridge.rs"] pub mod bf_bridge_<hash>;
    # 4. For each imported function `i`, `abi::Emitter::import(i, hash)` emits:
    #      #[unsafe(no_mangle)]
    #      pub unsafe extern "C" fn __bf_import_<i>(slots: *mut *mut u8) {
    #          guard(|| {                           // std::panic::catch_unwind -> (rt().panic)(ptr, len)
    #              let p0: &[u8] = bytes(*slots.add(0));     // b = read(p); slice at b+24+off..+len
    #              let mut p1: u64 = read::<u64>(*slots.add(1));
    #              let out = bf_bridge_<hash>::digest_hex(p0, &mut p1);
    #              // Encode Result<String, String> into slots[2] (tag 1=Ok, 0=Err; alloc_str via BfRtVtable)
    #              encode_result(*slots.add(2), out);
    #              // Encode updated `mut` param p1 into slots[3]
    #              put::<u64>(*slots.add(3), p1);
    #          });
    #      }
```

> [!WARNING]
> **Preventing Unwind UB & Cross-DLL Heap Corruption:**
> - `guard(f)` ([bridge_prelude.txt](../../crates/bf-cli/src/bridge_prelude.txt#L28-L34)) wraps every bridge call in `std::panic::catch_unwind(AssertUnwindSafe(f))`, converting any Rust panic payload into `(rt().panic)(ptr, len)` (fail-fast exit `101`) so a Rust unwind never crosses an `extern "C"` boundary.
> - `write_text` / `write_bytes` / `object` allocate exclusively through `(rt().alloc_str)`, `(rt().alloc_bytes)`, and `(rt().alloc_box)` inside `BfRtVtable` ([ffi_api.rs](../../crates/bf-rt/src/ffi_api.rs#L3-L10)), ensuring every Blowfish object returned from a `cdylib` is allocated by and freed into the host runtime's `mimalloc` heap.

#### 5. JIT `cdylib` vs. AOT Cargo Build Execution

```mermaid
sequenceDiagram
    participant CLI as "bf-cli (bridge.rs / native.rs)"
    participant Cache as "bf-bundle::cache (kind='ffi')"
    participant Cargo as "native::cargo (warm target-dir + build.lock)"
    participant RT as "Host bf-rt (FFI_API)"
    participant Code as "Cranelift Code (__bf_import_i)"

    CLI->>Cache: "Hash (BF_COMPILER_ID, rustc -vV, Cargo.toml/lock, source/, lib.rs)"
    alt Cache Hit (pinned Cargo.lock or offline)
        Cache-->>CLI: "Cached cdylib (JIT) or staticlib (AOT)"
    else Cache Miss
        CLI->>Cargo: "Build bridge crate (BF_GENERATED_ROOT busts fingerprint)"
        Cargo-->>CLI: "Artifact bytes -> publish to cache"
    end

    alt JIT Mode (bf run / bf test)
        CLI->>CLI: "libloading::Library::new(cdylib)"
        CLI->>RT: "cdylib::__bf_ffi_init(&bf_rt::FFI_API)"
        CLI->>Code: "Register __bf_import_i ptrs; pin Library in WorkerLease"
        Code->>RT: "__bf_import_i(slots) -> bridge -> rt().alloc_str()"
    else AOT Mode (bf build)
        CLI->>CLI: "bridge::native_source() -> copy lib__bf_ffi_init_<hash>.a"
        CLI->>Cargo: "Build synthetic host crate (program.o + bf-rt + bridges)"
        Note over RT: "At exe startup: bf_rt_init() -> init_bridges()<br/>-> __bf_ffi_init_<hash>(&bf_rt::FFI_API) -> bf_main_trampoline()"
    end
```

---

## Path A vs. Path B Summary Comparison

| Dimension | Path A: Direct C ABI (`extern "C"`) | Path B: Automated Rust Bridge (`extern "rust"`) |
|---|---|---|
| **Allowed Types** | Scalars, `Bool`, `RawPtr`, `Nullable(RawPtr)`, non-empty `[T; N]`, flat `repr(C)` records (`Unit` ret only) | All C types **plus** `Str`, `Bytes`, `Char`, `Unit`, any `Nullable(T)`, and closed `[#Ok(T) \| #Err(E)]` |
| **Calling Convention** | Native platform C ABI (System V AMD64 / WinX64 / AAPCS64 HFA) emitted directly by Cranelift | Uniform pointer-array ABI (`slots: *mut *mut u8`) between Cranelift and generated Rust shims |
| **Memory & Panic Safety** | CoW-safe `mut` stack copy, zero-copy flat `ref`, `emit_validate_c_mem` (`Bool` norm + `NULL` `RawPtr` trap) | `BfRtVtable` host allocator (`alloc_str`/`alloc_bytes`/`alloc_box`), `catch_unwind` -> `rt().panic` |
| **Exports (`--staticlib`)** | Direct `c_export` in `program.o` with automatic `bf_rt_init()` at entry | Two-phase `__bf_export_<i>(slots, cleanup)` wrapped by `abi::Emitter::export` in Cargo crate |
| **Toolchain / Cargo** | **100% Cargo-free** (`rust-lld.exe` / `zig` + prebuilt `bf-standalone` / `bf-staticlib`) | Invokes `native::cargo` (serialized via `build.lock`, warm `--target-dir`, cached under `ffi`) |

---

## Cross-Crate Call-Stacks

### Call-Stack A: Direct Cargo-Free `extern "C"` & `--staticlib` (`bf build --staticlib`)

```text
bf_cli::native::build(args)                                     [../../crates/bf-cli/src/native.rs#L372-L547]
 ├─ bf_cli::compile_file                                        [../../crates/bf-cli/src/main.rs#L227-L302]
 │   ├─ bf_syntax::Parser::parse_extern (auto EffectSpec)       [../../crates/bf-syntax/src/parser.rs#L195-L260]
 │   ├─ bf_types::ffi::validate_repr / validate_foreign         [../../crates/bf-types/src/ffi.rs#L67-L121]
 │   │   └─ bf_types::ffi::abi_type(ty, rust=false, seen)       [../../crates/bf-types/src/ffi.rs#L31-L66]
 │   └─ bf_hir::layout::finalize_nominal_layouts                [../../crates/bf-hir/src/layout.rs#L354-L490]
 │       └─ inline_layout (flat repr(C) arrays/records)         [../../crates/bf-hir/src/layout.rs#L191-L212]
 ├─ bf_cli::native::object -> bf_codegen::compile_object        [../../crates/bf-cli/src/native.rs#L346-L370]
 │   ├─ foreign::import -> foreign::c_import                    [../../crates/bf-codegen/src/foreign.rs#L587-L812]
 │   │   ├─ abi_family + classify_c_type + build_c_signature    [../../crates/bf-codegen/src/foreign.rs#L132-L355]
 │   │   ├─ emit_bf_to_c (header strip, CoW mut copy / ref ptr) [../../crates/bf-codegen/src/foreign.rs#L464-L499]
 │   │   └─ emit_c_to_bf -> emit_validate_c_mem (Bool / NULL)   [../../crates/bf-codegen/src/foreign.rs#L422-L540]
 │   └─ foreign::export -> foreign::c_export (emits bf_rt_init) [../../crates/bf-codegen/src/foreign.rs#L814-L1035]
 ├─ bf_cli::bridge::resolve_c_libs                              [../../crates/bf-cli/src/bridge.rs#L59-L114]
 └─ bf_cli::native::archive_staticlib (or link_standalone)      [../../crates/bf-cli/src/native.rs#L140-L222]
     └─ rust-lld.exe /lib  OR  zig ar rcs / -M (Cargo-free!)
```

### Call-Stack B: Automated `extern "rust"` Bridge (`bf run` JIT vs. `bf build` AOT)

```text
# JIT path (`bf run`)
bf_cli::cmd_run -> bf_cli::bridge::jit                          [../../crates/bf-cli/src/bridge.rs#L407-L497]
 ├─ bridge::groups_filtered(path, ir, rust_only=true)           [../../crates/bf-cli/src/bridge.rs#L43-L57]
 ├─ bridge::compile(pkg_dir, ir, indices, aot=false, release)   [../../crates/bf-cli/src/bridge.rs#L135-L308]
 │   ├─ abi::Emitter::import(idx, hash) (bridge_prelude + guard)[../../crates/bf-cli/src/abi.rs#L233-L298]
 │   ├─ bf_bundle::cache::Key::entry("ffi") -> read / publish   [../../crates/bf-bundle/src/cache.rs#L17-L68]
 │   └─ native::cargo(temp_dir, false, cdylib, offline)         [../../crates/bf-cli/src/native.rs#L549-L579]
 ├─ libloading::Library::new(cdylib) -> __bf_ffi_init(&FFI_API) [../../crates/bf-cli/src/bridge.rs#L417-L426]
 └─ bf_codegen::compile_with_assembly(ir, symbols, guard, asm)  [../../crates/bf-codegen/src/lib.rs#L1126-L1177]
     └─ foreign::import -> __bf_import_<i>(slots)               [../../crates/bf-codegen/src/foreign.rs#L1041-L1116]

# AOT path (`bf build` when has_rust_imports(ir) == true)
bf_cli::native::build                                           [../../crates/bf-cli/src/native.rs#L455-L547]
 ├─ native::object -> foreign::import / foreign::export (slots) [../../crates/bf-codegen/src/foreign.rs#L1041-L1205]
 ├─ bridge::native_source(source, ir, out, release)             [../../crates/bf-cli/src/bridge.rs#L499-L571]
 │   ├─ abi::Emitter::export(i) (two-phase __bf_export_<i>)     [../../crates/bf-cli/src/abi.rs#L299-L341]
 │   └─ bridge::compile(..., aot=true) -> lib__bf_ffi_init_<h>.a[../../crates/bf-cli/src/bridge.rs#L135-L308]
 └─ native::cargo(synthetic_host_crate, release, bin, offline)  [../../crates/bf-cli/src/native.rs#L549-L579]
     └─ runtime startup: bf_rt_init() -> init_bridges() -> bf_main_trampoline()
```
