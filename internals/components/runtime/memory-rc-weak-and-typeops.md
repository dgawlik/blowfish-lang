# Memory, Biased Perceus RC, Weak References & `TypeOps`

## Executive Brief

`bf-rt` is Blowfish's native runtime support library, shared uniformly by Cranelift JIT execution (`bf run`), standalone AOT executables (`bf-standalone`), and C/Rust-embeddable static archives (`bf-staticlib`). The core memory and runtime-type layer covered here spans seven modules:

- **[`lib.rs`](../../../crates/bf-rt/src/lib.rs)**: process bootstrap (`bf_rt_init`), fail-fast process-wide panic/trap handlers (exit code `101`), `io.exit` range enforcement (`0..=99`), stdout/stderr print hooks, and MSVC-safe 128-bit arithmetic and checked numeric conversions.
- **[`mem.rs`](../../../crates/bf-rt/src/mem.rs)**: `mimalloc` aligned allocation/deallocation, 8-byte `BfHeader` and 24-byte `BfBufHeader` layouts, the immortal `EMPTY_BUF_SENTINEL`, and global relaxed atomic `RcStats` telemetry.
- **[`weak.rs`](../../../crates/bf-rt/src/weak.rs)**: biased signed Perceus reference counting, lock-free lazy `SideTableEntry` attachment for `Weak[T]`, CAS-based shared RC updates, and resurrection-proof weak upgrades.
- **[`hash.rs`](../../../crates/bf-rt/src/hash.rs)**: per-process randomly keyed SipHash-1-3 and IEEE-754 float canonicalization (`-0.0 → +0.0`, all `NaN`s → canonical quiet NaN).
- **[`type_ops.rs`](../../../crates/bf-rt/src/type_ops.rs)**: runtime `TypeOps` vtable descriptors for generic `dup`, `drop`, `eq`, `hash`, `to_str`, boxed FBIP reuse, array CoW, closure environments, and `dyn` trait objects.
- **[`arena.rs`](../../../crates/bf-rt/src/arena.rs)**: `TypeOpsArena` compiler/runtime descriptor builder with cycle-safe placeholder allocation for recursive nominal types, `NativeDescriptors` JSON deserialization for AOT binaries, and `#[repr(C)]` inline-vs-boxed field marshaling (`bf_rt_c_field`).
- **[`testing_rt.rs`](../../../crates/bf-rt/src/testing_rt.rs)**: `std::testing` failure formatters, exact leak verification (`bf_rt_testing_check_no_leaks`), and cross-platform subprocess isolation (`bf_rt_testing_expect_exit`).

**Upstream / Downstream Boundaries:** `bf-codegen` emits direct C-ABI calls to `bf_rt_*` symbols and embeds `*const TypeOps` pointers (direct arena addresses in JIT mode; `bf_native_descriptor(idx)` lookups in AOT mode). Downstream, `bf-rt` links `libmimalloc-sys` for all heap allocations and delegates cross-thread promotion to [`transfer.rs`](../../../crates/bf-rt/src/transfer.rs) (see [Concurrency, OS, TLS & Archives](./concurrency-os-tls-and-archives.md)).

> [!IMPORTANT]
> **Critical Invariants:**
> 1. Every heap-allocated Blowfish object begins at offset `0` with `BfHeader { header: i64 }`.
> 2. Positive `header` values are strictly thread-confined; mutations on positive counts never use atomic RMWs. Negative `header` values are cross-thread shared or sidecar-backed.
> 3. `header == 0` marks an immortal `.rodata` literal or `EMPTY_BUF_SENTINEL`; `retain`/`release` are no-ops, and `bf_rt_weak_new` encodes immortal weak handles in bit 0 without allocating a sidecar.
> 4. Structural equality for composites (`variant_eq`, `record_eq`) **never** shortcuts on pointer equality (`a == b`) because fields may contain `NaN` (`NaN != NaN`).

---

## 1. Bootstrap, Traps, Exit Codes & 128-bit Numeric ABI

Source: [`crates/bf-rt/src/lib.rs`](../../../crates/bf-rt/src/lib.rs#L44-L493)

### Initialization & Panic / Exit Contract

- **`bf_rt_init`** ([`lib.rs:56-60`](../../../crates/bf-rt/src/lib.rs#L56-L60)): guarded by `std::sync::Once`; initializes the per-process 128-bit SipHash-1-3 key via `hash::init_hash_seed()`.
- **Fail-fast panic** (`bf_rt_panic` / `panic_str`, [`lib.rs:67-85`](../../../crates/bf-rt/src/lib.rs#L67-L85)): Blowfish uses fail-fast process termination instead of stack unwinding. Panics write `panic: <msg>` to `stderr`, flush both `stderr` and `stdout`, and call `std::process::exit(101)`.
- **Reserved exit codes** (`bf_rt_io_exit`, [`lib.rs:106-113`](../../../crates/bf-rt/src/lib.rs#L106-L113)): user-initiated exits via `io.exit(code)` are restricted to `0..=99`. Any code outside `0..=99` traps via `bf_rt_trap_invalid_exit` with exit code `101`, keeping `101` unambiguous for runtime traps (`bf_rt_trap_overflow`, `bf_rt_trap_div_zero`, OOB, `DeadlockError`, `AliasedHandleError`).

### MSVC-Safe 128-bit Arithmetic & Checked Downcasts

Because MSVC x86-64/ARM64 C ABI does not standardize 128-bit integer registers identically to SysV, all 128-bit helpers pass inputs as `(lo: u64, hi: u64)` pairs and return 128-bit results via `(out_lo: *mut u64, out_hi: *mut u64)` out-pointers:

- **`bf_rt_int128_binop`** ([`lib.rs:208-314`](../../../crates/bf-rt/src/lib.rs#L208-L314)): dispatches `op ∈ {0: add, 1: sub, 2: mul, 3: div, 4: rem}` with `signed` and `checked` flags. Signed `div`/`rem` explicitly trap `bf_rt_trap_div_zero` on `b == 0` and `bf_rt_trap_overflow` on `i128::MIN / -1` or `i128::MIN % -1` (even when `checked == 0`, preventing hardware/UB traps).
- **`bf_rt_try_f64_to_int`** ([`lib.rs:322-388`](../../../crates/bf-rt/src/lib.rs#L322-L388)): checked downcast from `f64` (and widened `f32`) to 8/16/32/64/128-bit signed or unsigned integers. Rejects non-finite values immediately, truncates via `val.trunc()`, and tests `trunc >= lower && trunc < upper_excl` using exact powers of two in `f64` (`-2^63..2^63`, `0..2^64`, `-2^127..2^127`, `0..2^128`) so IEEE-754 rounding at `2^63 - 1` cannot falsely admit out-of-range floats.
- **`bf_rt_try_int_to_int`** ([`lib.rs:441-493`](../../../crates/bf-rt/src/lib.rs#L441-L493)): handles all four `(src_signed, dst_signed)` range checks on sign/zero-extended 128-bit inputs, returning `1` (`#Ok`) or `0` (`#Overflow`).

---

## 2. `mimalloc` Allocator & `RcStats` Telemetry

Source: [`crates/bf-rt/src/mem.rs`](../../../crates/bf-rt/src/mem.rs#L1-L238)

### Allocation & Telemetry Invariants

Every heap allocation in the runtime goes through `try_alloc` / `bf_alloc` and `bf_free` ([`mem.rs:73-105`](../../../crates/bf-rt/src/mem.rs#L73-L105)):

- **Minimum size & alignment clamping:** `eff_size = size.max(8)` and `eff_align = align.max(8)`. Allocations call `libmimalloc_sys::mi_malloc_aligned(eff_size, eff_align)`; frees call `libmimalloc_sys::mi_free(ptr)`.
- **Fallible vs aborting allocation:** `try_alloc` returns `Option<*mut u8>` so OS I/O helpers (e.g., `read_buffer` in `os.rs`) can surface oversized caller-requested read buffers as `#IoError` rather than crashing. `bf_alloc` unwraps `try_alloc` and traps with `"out of memory in mimalloc allocation"`.
- **Monotonic relaxed counters:** Seven global `AtomicUsize` counters (`STAT_ALLOCS`, `STAT_FREES`, `STAT_ALLOC_BYTES`, `STAT_FREED_BYTES`, `STAT_FBIP_REUSES`, `STAT_SIDECARS_ALLOC`, `STAT_SIDECARS_FREED`) are updated with `Ordering::Relaxed`.
- **Delta snapshots:** `bf_rt_rc_raw_snapshot` captures `RcRawSnapshot` before and after a scoped block (`testing.rc_stats` / `testing.assert_no_leaks`), and `bf_rt_rc_stats_diff` computes saturating deltas into the 48-byte `RcStats` struct (`live_bytes = alloc_bytes_delta.saturating_sub(freed_bytes_delta)`).
- **Boxed-object allocation hooks:** `bf_rt_alloc_box(size, align)` allocates via `bf_alloc` and initializes `*(ptr as *mut i64) = 1`; `bf_rt_free_box(ptr, size)` delegates directly to `bf_free` after fields have been dropped.

### Core Object Headers & Immortal Empty Sentinel

```python
# Source: crates/bf-rt/src/mem.rs#L11-L40
@dataclass
class BfHeader:          # 8 bytes, offset 0 of every heap object
    header: i64          # Biased Perceus RC tag (see Section 3)

@dataclass
class BfBufHeader:       # 24 bytes, shared by Str, Bytes backing buf, Vec[T], Map[K, V]
    header: i64          # offset 0..8
    cap: usize           # offset 8..16  (bytes for Str/Bytes, slots for Vec/Map)
    len: usize           # offset 16..24 (init_len for Bytes, byte len for Str, count for Vec/Map)

# Static align(16) rodata object: header=0, cap=0, len=0
# Non-null address keeps T? 0x0 null-pointer niche distinct from empty collections/strings.
EMPTY_BUF_SENTINEL = BfBufHeader(header=0, cap=0, len=0)
```

---

## 3. Biased Signed Perceus RC & Lazy `SideTableEntry` Weak References

Source: [`crates/bf-rt/src/weak.rs`](../../../crates/bf-rt/src/weak.rs#L1-L254), [`crates/bf-rt/src/mem.rs`](../../../crates/bf-rt/src/mem.rs#L202-L221)

### `header: i64` Bit-Layout & Encoding Table

Every Blowfish object stores a single 8-byte signed integer `header: i64` at offset `0`. Its sign bit (bit 63) and least-significant bit (bit 0) partition all objects into four mutually exclusive states:

| `header: i64` Value / Pattern | Bit 63 (Sign) | Bit 0 | State | Meaning & Operations |
| :--- | :---: | :---: | :--- | :--- |
| `0` | `0` | `0` | **Immortal (`.rodata`)** | Static literal or `EMPTY_BUF_SENTINEL`. `retain`/`release` are no-ops. Never unique (`header == 1` is false). `bf_rt_weak_new` returns `obj_ptr \| 1` (zero allocation). |
| `> 0` (`1, 2, 3, ...`) | `0` | `0/1` | **Local Inline RC** | Thread-confined non-atomic strong count. `header == 1` means uniquely owned (eligible for in-place CoW and FBIP `drop_reuse`). Fast path uses plain integer `+1`/`-1` with overflow check. |
| `< 0`, even (`-2, -4, -6, ...`) | `1` | `0` | **Shared Inline Atomic RC** | Cross-thread shared-immutable object with strong count `= -header / 2`. Stepped by `-2` (retain) / `+2` (release) via **CAS loop** (never `fetch_add`). Last release transitions `-2 → 0`. |
| `< 0`, odd (`ptr \| TAG`) | `1` | `1` | **Sidecar-Backed (`SideTableEntry`)** | `TAG = i64::MIN \| 1` (bits 63 and 0 set). Sidecar pointer recovered via `side(h) = h & !TAG`. Valid because `SideTableEntry` is 8-byte aligned (bit 0 = 0) and canonical user-space pointers have bit 63 = 0. |

### `SideTableEntry` Layout & Weak Handle Encoding

`SideTableEntry` ([`weak.rs:8-15`](../../../crates/bf-rt/src/weak.rs#L8-L15)) is lazily heap-allocated on the first `Weak.new(obj)` for a non-immortal object and verified at compile time to be exactly 24 bytes:

| Byte Offset | Field | Type | Biased Semantics |
| :--- | :--- | :--- | :--- |
| `0..8` | `obj_ptr` | `AtomicPtr<BfHeader>` | Points to the target object while alive; stored as `null` (`Release`) by the final strong release *before* running the destructor. |
| `8..16` | `strong_rc` | `AtomicI64` | Mirrors the biased convention: `> 0` is thread-local non-atomic strong count; `< 0` is cross-thread atomic strong count (magnitude `-strong_rc`); `0` means dead (blocks all future upgrades). |
| `16..24` | `weak_rc` | `AtomicI64` | Same sign bias as `strong_rc`. Initialized to `+2` (if local) or `-2` (if shared): `1` for the live object's **implicit weak reference** + `1` for the first `Weak[T]` handle. |

A runtime `Weak[T]` handle's first word (`w: usize`) uses the low bit as a tag:
- `w == 0`: null weak handle (used by `Weak[T]?` `0x0` null niche).
- `(w & 1) == 1`: immortal weak handle; `(w & !1)` is the direct `*mut BfHeader` pointer in `.rodata` (always alive; `dup`/`drop` are no-ops; `upgrade` returns `(w & !1)` directly).
- `w != 0 && (w & 1) == 0`: `*mut SideTableEntry`.

### Header & Sidecar State Machine

```mermaid
stateDiagram-v2
    [*] --> Immortal : "rodata literal / EMPTY_BUF_SENTINEL (header = 0)"
    [*] --> LocalInline : "bf_alloc / bf_rt_alloc_box (header = +1)"

    LocalInline --> LocalInline : "retain (+1) / release (-1, h > 1)"
    LocalInline --> Freed : "release (h == 1) -> destroy()"
    LocalInline --> SharedInline : "bf_rt_mark_shared (header = -2 * h)"
    LocalInline --> LocalSidecar : "bf_rt_weak_new (header = entry | TAG, strong=+h, weak=+2)"

    SharedInline --> SharedInline : "shared_change CAS (-2 retain / +2 release)"
    SharedInline --> Freed : "shared_change CAS (-2 -> 0) -> destroy()"
    SharedInline --> SharedSidecar : "bf_rt_weak_new CAS (header = entry | TAG, strong=h/2, weak=-2)"

    LocalSidecar --> LocalSidecar : "local non-atomic strong/weak inc/dec"
    LocalSidecar --> SharedSidecar : "bf_rt_mark_shared (negate strong_rc & weak_rc, Release)"
    LocalSidecar --> DeadSidecar : "strong_rc 1 -> 0: obj_ptr=null, destroy(), weak_drop(implicit)"

    SharedSidecar --> SharedSidecar : "atomic CAS inc / fetch_add(+1) dec"
    SharedSidecar --> DeadSidecar : "strong_rc -1 -> 0: obj_ptr=null, destroy(), weak_drop(implicit)"

    DeadSidecar --> DeadSidecar : "weak_upgrade sees strong_rc == 0 -> null"
    DeadSidecar --> Freed : "last weak_drop hits weak_rc == 0 -> free_entry()"
```

### Core RC & Weak Algorithms (Typed Pseudo-Python)

> [!WARNING]
> **Why `shared_change` uses CAS instead of `fetch_add`:** On a shared inline object (`header = -2 * n`), another thread can concurrently call `bf_rt_weak_new` and CAS `header` to `entry | TAG`. If `retain`/`release` executed an unconditional `fetch_add(-2/+2)`, it would corrupt the newly installed `SideTableEntry` pointer! The CAS loop in `shared_change` detects the installation and retries against `(*side(h)).strong_rc`.

```python
# Source: crates/bf-rt/src/weak.rs#L24-L254
TAG: i64 = i64.MIN | 1

def header_load(obj: Ptr[BfHeader]) -> i64:
    # Acquire load (plain aligned load on x86-64; safe even on read-only .rodata)
    return atomic_load_acquire(obj.header)

def increment(count: AtomicI64, upgrade: bool) -> bool:
    n = count.load(Relaxed)
    while True:
        if n == 0:
            return False                  # Dead: prevents resurrection during/after drop
        if n > 0:
            # Thread-confined positive count: plain checked non-atomic +1
            non_atomic_store(count, checked_add(n, 1, "RC overflow"))
            return True
        # Shared negative count: CAS toward -inf; Acquire on upgrade pairs with Release
        nxt = checked_sub(n, 1, "RC overflow")
        ok, actual = count.compare_exchange_weak(
            n, nxt, success=(Acquire if upgrade else Relaxed), failure=Relaxed
        )
        if ok:
            return True
        n = actual

def decrement(count: AtomicI64) -> bool:
    n = count.load(Relaxed)
    if n > 0:
        non_atomic_store(count, n - 1)
        return n == 1
    else:
        return count.fetch_add(1, AcqRel) == -1   # -1 -> 0 wins destruction

def shared_change(obj: Ptr[BfHeader], h: i64, releasing: bool) -> bool:
    while True:
        if (h & 1) != 0:                          # Sidecar installed concurrently or earlier
            entry = cast_ptr(SideTableEntry, h & ~TAG)
            if releasing:
                return decrement(entry.strong_rc)
            increment(entry.strong_rc, upgrade=False)
            return False
        nxt = checked_add(h, +2 if releasing else -2, "RC overflow")
        ok, actual = obj.header.compare_exchange_weak(
            h, nxt, success=(AcqRel if releasing else Relaxed), failure=Acquire
        )
        if ok:
            return nxt == 0                       # True only if -2 -> 0
        h = actual

def release(obj: Ptr[BfHeader], destroy: Callable[[], None]) -> None:
    h = header_load(obj)
    if h > 0:
        obj.header = h - 1
        if h == 1:
            destroy()
    elif h < 0 and shared_change(obj, h, releasing=True):
        # Re-read header: if a concurrent weak_new installed a sidecar, final_h is tagged;
        # if last inline shared release won directly, final_h == 0.
        final_h = header_load(obj)
        if final_h == 0:
            destroy()
            return
        entry = cast_ptr(SideTableEntry, final_h & ~TAG)
        entry.obj_ptr.store(NULL, Release)        # Clear pointer before running destructor
        destroy()
        # Drop the object's implicit weak reference AFTER destroy() in case the
        # object's fields held a Weak reference back to itself.
        bf_rt_weak_drop(int(entry))

def bf_rt_weak_new(obj: Ptr[BfHeader]) -> usize:
    if obj == NULL:
        return 0
    h = header_load(obj)
    while True:
        if h == 0:
            return int(obj) | 1                   # Immortal: encode in bit 0, no sidecar
        if h < 0 and (h & 1) != 0:
            handle = int(h & ~TAG)
            bf_rt_weak_dup(handle)
            return handle
        entry = bf_alloc(24, 8)
        STAT_SIDECARS_ALLOC.fetch_add(1, Relaxed)
        entry.init(
            obj_ptr=obj,
            strong_rc=(h if h > 0 else h // 2),
            weak_rc=(+2 if h > 0 else -2),        # 1 implicit object weak + 1 returned handle
        )
        tagged = int(entry) | TAG
        if h > 0:
            obj.header = tagged                   # Thread-local: plain store
            return int(entry)
        ok, actual = obj.header.compare_exchange(h, tagged, AcqRel, Acquire)
        if ok:
            return int(entry)
        free_entry(entry)                         # Lost CAS race: free speculative sidecar
        h = actual

def bf_rt_weak_upgrade(w: usize) -> Ptr[BfHeader]:
    if (w & 1) != 0:
        return cast_ptr(BfHeader, w & ~1)         # Immortal target
    if w != 0:
        entry = cast_ptr(SideTableEntry, w)
        # Acquire strong_rc BEFORE loading obj_ptr so strong_rc == 0 blocks resurrection
        if increment(entry.strong_rc, upgrade=True):
            return entry.obj_ptr.load(Acquire)
    return NULL

def observer_unique(obj: Ptr[BfHeader]) -> bool:
    # Used exclusively by RawVal explicit writes (bf_rt_rawval_write_prepare):
    # true if local inline unique OR local sidecar-backed with strong_rc == +1.
    h = header_load(obj)
    return h == 1 or (h < 0 and (h & 1) != 0 and side(h).strong_rc.load(Relaxed) == 1)
```

---

## 4. SipHash-1-3 & Float Canonicalization

Source: [`crates/bf-rt/src/hash.rs`](../../../crates/bf-rt/src/hash.rs#L1-L231)

- **Per-process random seed (`init_hash_seed`, [`hash.rs:15-27`](../../../crates/bf-rt/src/hash.rs#L15-L27)):** On startup (`bf_rt_init`), two independent `std::collections::hash_map::RandomState` instances hash two mixing constants (`0x9e37_79b9_7f4a_7c15` and `0xbf58_476d_1ce4_e5b9`) to populate `HASH_KEY0` and `HASH_KEY1`. Every `SipHash13::new()` ensures `bf_rt_init()` has run.
- **Streaming SipHash-1-3 (`SipHash13`, [`hash.rs:38-152`](../../../crates/bf-rt/src/hash.rs#L38-L152)):** Standard Aumasson & Bernstein SipHash with `c = 1` compression round per 8-byte little-endian block and `d = 3` finalization rounds (`v2 ^= 0xff`, then 3 `sipround()`s, output `v0 ^ v1 ^ v2 ^ v3`). Initial state uses the four ASCII constants `"somepseu"`, `"dorandom"`, `"lygenera"`, `"tedbytes"`.
- **Float Canonicalization (`canonical_f32_bits` / `canonical_f64_bits`, [`hash.rs:167-189`](../../../crates/bf-rt/src/hash.rs#L167-L189)):** Preserves the invariant `a == b => hash(a) == hash(b)`:
  - Both `-0.0` and `+0.0` map to `+0.0.to_bits()` (`0x0000_0000` / `0x0000_0000_0000_0000`).
  - All `NaN` bit patterns (signaling/quiet, any sign/payload) map to a single canonical quiet NaN (`0x7fc0_0000` for `f32`, `0x7ff8_0000_0000_0000` for `f64`).
- **C-ABI entry points:** `bf_rt_hash_u64`, `bf_rt_hash_u128(lo, hi)`, `bf_rt_hash_f32`, `bf_rt_hash_f64`, `bf_rt_hash_unit`, and `bf_rt_hash_combine(h1, h2)` (hashes the 16-byte LE concatenation of `h1` and `h2`).

---

## 5. `TypeOps` Vtable & `TypeOpsArena`

Source: [`crates/bf-rt/src/type_ops.rs`](../../../crates/bf-rt/src/type_ops.rs#L1-L1637), [`crates/bf-rt/src/arena.rs`](../../../crates/bf-rt/src/arena.rs#L1-L758)

### `TypeOps` Descriptor Layout

`TypeOps` ([`type_ops.rs:24-36`](../../../crates/bf-rt/src/type_ops.rs#L24-L36)) is a uniform `#[repr(C)]` runtime vtable enabling fully generic `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `T?`, variants/ADTs, records/tuples, arrays, closures, `dyn` objects, and cross-thread `bf_rt_mark_shared` graph traversal:

```python
# Source: crates/bf-rt/src/type_ops.rs#L24-L116
@dataclass
class TypeOps:
    trace: Trace                  # Discriminant used by transfer.rs (bf_rt_mark_shared) & arena.rs
    size: usize                   # Value slot size in bytes (8 for boxed pointers, <=32 inline)
    align: usize                  # Value slot alignment (>= 1)
    dup_fn: Optional[Fn[(Ptr[u8], Ptr[TypeOps]) -> None]]    # None for non-RC/Plain types
    drop_fn: Optional[Fn[(Ptr[u8], Ptr[TypeOps]) -> None]]   # None for non-RC/Plain types
    eq_fn: Fn[(Ptr[u8], Ptr[u8], Ptr[TypeOps]) -> u8]
    hash_fn: Fn[(Ptr[u8], Ptr[TypeOps]) -> u64]
    to_str_fn: Fn[(Ptr[u8], Ptr[TypeOps]) -> Ptr[BfBufHeader]]
    inner_a: Ptr[TypeOps]         # Elem/Key/Inner/Target TypeOps (Vec, Map K, RawVal, Nullable, Weak, Range)
    inner_b: Ptr[TypeOps]         # Value TypeOps (Map V)
    extra: usize                  # Pointer to *OpsDesc OR bitflags (Nullable niche=1, Range flags)
```

Static descriptors exist in `.rodata` for all primitives (`OPS_I8..OPS_U128`, `OPS_F32`, `OPS_F64`, `OPS_BOOL`, `OPS_CHAR`, `OPS_UNIT`, `OPS_STR`, `OPS_BYTES`, `OPS_RC_STATS`). Composite descriptors attach type-specific `#[repr(C)]` metadata via `extra`:

| Type Kind | `extra` Meaning | Key Layout & Behavioral Details |
| :--- | :--- | :--- |
| **`Nullable` (`T?`)** | `1` = null niche, `0` = tagged | Niche (`extra == 1`): `size = inner.size`, null iff first `usize == 0`. Tagged (`extra == 0`): `{ tag: u8, pad, val: T }`, null iff `tag == 0`. `hash(null) = bf_rt_hash_u64(0xDEAD_0000)`; `hash(some) = bf_rt_hash_combine(1, inner_hash)`. |
| **`Variant` / Nominal `Adt`** | `*const VariantOpsDesc` | Supports unboxed (`<= 32B`, `tag_offset = 0`) and Perceus-boxed (`> 32B` or recursive, `tag_offset = 8`). `eq` checks tag + arm payloads with **no pointer-equality shortcut** (for `NaN`). `hash` feeds arm name bytes + each payload's hash. `opaque` nominal ADTs render as `<mod::Name>`. |
| **`Record` / `Tuple`** | `*const RecordOpsDesc` | Unboxed or Perceus-boxed (`payload_offset`, `alloc_size`). `eq` compares every field with **no pointer-equality shortcut**. Single-element tuples render with trailing comma `(x,)`. |
| **`Array` (`[T; N]`)** | `*const ArrayOpsDesc` | Stores `elem_ops`, `len`, `stride = align_up(elem_sz, elem_align)`, `is_boxed`, `payload_offset`, `alloc_size`. `hash` mixes `len` then each element hash. |
| **`Newtype`** | `*const NewtypeOpsDesc` | Transparently forwards `eq`/`hash` to `inner_ops`; formats as `Name(inner)` or `<mod::Name>` when `is_opaque`. |
| **`Range`** | Bitflags `0b[inclusive][has_end][has_start]` | Built in `arena.rs` ([`arena.rs:550-645`](../../../crates/bf-rt/src/arena.rs#L550-L645)). `Full` range (`..`) maps to `OPS_UNIT`. |
| **`Fn` (Closure)** | `0` | 16 bytes: `{ fn_ptr: usize @ +0, env_ptr: *mut BfClosureEnvHeader @ +8 }`. `env_ptr` points to 24-byte `BfClosureEnvHeader { header, env_ops, name_str }` (null for captureless; `header == 0` in `.rodata` for named functions). `eq`/`hash` compare `(fn_ptr, env_ptr)`. |
| **`Dyn` (Trait Object)** | `0` | 16 bytes: **managed `env_ptr` at offset `+0`** (enabling `0x0` null niche for `(dyn I)?`) and vtable pointer at `+8` ([`type_ops.rs:1577-1595`](../../../crates/bf-rt/src/type_ops.rs#L1577-L1595)). |
| **`Weak[T]`** | `0` | Handle at offset `+0`; `size = target.mem_layout().0`. `eq`/`hash` compare **3 words** iff `size == 24` (`Weak[Bytes]`, preserving `(buf, offset, len)` slice identity), else **1 word** (handle only; ignores non-owning vtable word on `Weak[dyn]`, [`type_ops.rs:1533-1574`](../../../crates/bf-rt/src/type_ops.rs#L1533-L1574)). |

### Boxed FBIP Reuse & Array CoW Hooks

[`type_ops.rs:1227-1409`](../../../crates/bf-rt/src/type_ops.rs#L1227-L1409) exposes runtime hooks called directly by Cranelift-lowered Perceus IR:

- **`bf_rt_box_alloc_reuse(token, size, align)`**: if `token != null`, increments `STAT_FBIP_REUSES`, resets `*(token as *mut i64) = 1`, and returns `token` with zero `mimalloc` allocation; otherwise calls `bf_alloc` and sets `header = 1`.
- **`bf_rt_boxed_record_drop_reuse` / `bf_rt_boxed_variant_drop_reuse`**: if `header(ptr) == 1`, drops child fields / active arm payloads and returns `ptr` as a live reuse token; otherwise delegates to normal `record_drop`/`variant_drop` and returns `null`.
- **`bf_rt_boxed_array_cow_write(arr_ptr, idx, val, ops)`**: traps via `bf_rt_array_oob_trap` if `idx >= len`. If `header == 1`, drops old slot and copies `val` in-place; if shared, allocates a fresh `header = 1` box, copies all elements, `dup`s every slot `i != idx`, moves `val` into `idx`, and drops `arr_ptr`.
- **`bf_rt_boxed_array_repeat(elem_ptr, ops)`**: evaluates `[val; N]` once—moves `elem_ptr` into slot `0`, then copies and `dup_elem`s slots `1..N`.
- **`bf_rt_boxed_array_slice(src_slot, start, src_ops, dst_ops)`**: copies `dst.len` elements starting at `start` from either a boxed or unboxed source array into a new boxed array and `dup_elem`s each copied element.

### `TypeOpsArena`: Recursive Tie-the-Knot, `#[repr(C)]` Marshaling & `NativeDescriptors`

Source: [`crates/bf-rt/src/arena.rs`](../../../crates/bf-rt/src/arena.rs#L48-L758)

`TypeOpsArena` owns all dynamically synthesized `TypeOps` and sub-descriptors inside `Vec<Box<...>>` containers so heap addresses remain permanently stable across arena growth.

#### 1. Cyclic Recursive Nominal Types (`alloc_placeholder`)

```python
# Source: crates/bf-rt/src/arena.rs#L127-L148, L461-L549
def get_or_build_nominal(arena: TypeOpsArena, ty: IrType, type_defs: list[IrTypeDef]) -> Ptr[TypeOps]:
    if ty in arena.cache:
        return arena.cache[ty]
    defn = type_defs[ty.id]
    # Step 1: Allocate stable Box<TypeOps> with exact size/align and placeholder
    # non-None dup_fn/drop_fn (when defn.has_rc) BEFORE recursing into fields/arms.
    # This ensures self-referential wrappers like `Node?` inside `type Node = { next: Node? }`
    # compute the exact niche/tagged size and RC flags on the placeholder!
    slot = arena.alloc_placeholder(ty, defn)
    arena.cache[ty] = slot

    # Step 2: Recurse into fields / ADT arms / newtype inner (cyclic lookups hit cache[ty])
    final_ops = build_nominal_ops(arena, defn, type_defs)

    # Step 3: Overwrite placeholder in-place at the same stable address
    *slot = final_ops
    return slot
```

#### 2. `#[repr(C)]` Inline Embedding & `bf_rt_c_field` Transfer

Ordinary Blowfish records/arrays larger than 32 bytes are Perceus-boxed (`8B` pointer), whereas `#[repr(C)]` structs embed child structs and arrays flat inline. `TypeOpsArena::inline_ops` ([`arena.rs:73-112`](../../../crates/bf-rt/src/arena.rs#L73-L112)) synthesizes flat unboxed `RecordOpsDesc`/`ArrayOpsDesc` descriptors (`is_boxed = false`) for fields of `repr_c` nominal records. At runtime, `bf_rt_c_field(obj, ops, index, slot, child, write)` ([`arena.rs:690-758`](../../../crates/bf-rt/src/arena.rs#L690-L758)) recursively bridges standalone boxed values and inline C storage:
- **Read (`write == 0`):** allocates a fresh `header = 1` box (`bf_rt_alloc_box(size, 16)`) for each boxed level and copies flat bytes (or recurses across arrays of boxed structs).
- **Write (`write != 0`):** copies payload bytes from the standalone boxed/inline `slot` into inline C storage, then drops the consumed owned value via `(*child).drop_elem(slot)`.

#### 3. AOT Descriptor Reconstruction (`NativeDescriptors`)

Native AOT binaries cannot embed host JIT heap pointers. Instead, `bf-codegen` serializes `(Vec<IrTypeDef>, Vec<Recipe>)` as JSON into a read-only symbol `bf_program_metadata`, where `Recipe` is `Value(IrType) | Environment(Vec<IrType>) | Lease` ([`arena.rs:649-680`](../../../crates/bf-rt/src/arena.rs#L649-L680)). At first descriptor lookup, `NativeDescriptors::load` reconstructs the immutable `TypeOpsArena` once, stores it inside an `Arc<WorkerLease>`, and returns stable table indices—ensuring detached worker threads keep `TypeOps` pointers valid for their entire lifetime.

---

## 6. `std::testing` Runtime & Subprocess Isolation

Source: [`crates/bf-rt/src/testing_rt.rs`](../../../crates/bf-rt/src/testing_rt.rs#L1-L124)

- **`bf_rt_testing_check_no_leaks(stats, out_fail_msg)`** ([`testing_rt.rs:58-73`](../../../crates/bf-rt/src/testing_rt.rs#L58-L73)): verifies all three invariants simultaneously: `allocs == frees && sidecars_alloc == sidecars_freed && live_bytes == 0`. Returns `1` on pass, or `0` after allocating a formatted diagnostic `Str` into `*out_fail_msg`.
- **`bf_rt_testing_expect_exit(expected_code, thunk_id, out_fail_msg)`** ([`testing_rt.rs:78-124`](../../../crates/bf-rt/src/testing_rt.rs#L78-L124)): avoids POSIX `fork()` so panic/exit tests work identically on Windows, macOS, and Linux. Reads `BF_CURRENT_SOURCE_FILE` and `BF_EXE_PATH` (falling back to `std::env::current_exe()`), spawns `bf __run-thunk <src_file> <thunk_id>`, and compares the child's exit code against `expected_code`.
- **`bf_rt_testing_assert_eq_fail_msg` / `bf_rt_testing_assert_ne_fail_msg`** ([`testing_rt.rs:13-53`](../../../crates/bf-rt/src/testing_rt.rs#L13-L53)): format assertion diagnostics using universal `(*ops).to_str_elem` and drop the temporary `Str` values immediately so failing tests do not pollute leak counters.

---

## 7. Representative Call-Stacks

### Weak Upgrade Racing with Final Strong Release

```text
Thread A (last strong owner)                       Thread B (Weak[T] holder)
├─ bf_rt::type_ops::bf_rt_box_drop                 ├─ bf_rt::weak::bf_rt_weak_upgrade(w)
│  └─ record_drop                                  │  ├─ increment(&entry.strong_rc, upgrade=true)
│     └─ bf_rt::weak::release(obj, destroy)        │  │  ├─ CAS -1 -> -2 (Acquire)  [if B wins: alive]
│        ├─ shared_change(obj, h, releasing=true)  │  │  └─ sees n == 0 -> false    [if A won: returns null]
│        │  └─ decrement(&entry.strong_rc)         │  └─ (only if inc succeeded) entry.obj_ptr.load(Acquire)
│        │     └─ fetch_add(1, AcqRel) == -1       │
│        ├─ header(obj) -> tagged entry            │
│        ├─ entry.obj_ptr.store(null, Release)     │
│        ├─ destroy(): drop fields + bf_free(obj)  │
│        └─ bf_rt_weak_drop(entry)                 │
│           └─ decrement(&entry.weak_rc)           │
│              └─ if 0: free_entry(entry)          │
```

### AOT First Descriptor Lookup & Recursive `TypeOps` Resolution

```text
Compiled Blowfish function
└─ bf_standalone::bf_native_descriptor(idx)            [bf-standalone/src/lib.rs#L17-L30]
   └─ OnceLock::get_or_init
      └─ bf_rt::arena::NativeDescriptors::load(json)   [bf-rt/src/arena.rs#L659-L678]
         ├─ serde_json::from_slice -> (defs, recipes)
         ├─ for recipe in recipes:
         │  ├─ Recipe::Value(IrType::Nominal(Node))
         │  │  └─ TypeOpsArena::get_or_build           [bf-rt/src/arena.rs#L251-L580]
         │  │     ├─ alloc_placeholder (caches Node)   [bf-rt/src/arena.rs#L127-L148]
         │  │     ├─ get_or_build(Nullable(Node))      [bf-rt/src/arena.rs#L300-L304]
         │  │     │  └─ cache hit on Node placeholder
         │  │     │  └─ make_nullable_ops(slot, true)  [bf-rt/src/type_ops.rs#L620-L648]
         │  │     └─ *slot = make_record_ops(...)
         │  ├─ Recipe::Environment(captures) -> build_closure_env_ops
         │  └─ Recipe::Lease -> Arc::as_ptr(&lease)
         └─ lease.set(Box::new(arena))                 (pins TypeOpsArena for detached workers)
```
