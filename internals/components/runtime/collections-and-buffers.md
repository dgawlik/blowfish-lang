# Runtime Collections, Buffers & `RawVal`

## Executive Brief

Blowfish's built-in dynamic data structures—`Bytes`, `Str`, `Vec[T]`, `Map[K, V]`, and `RawVal[T]`—share a single Perceus Copy-on-Write (CoW) and Functional-But-In-Place (FBIP) runtime architecture built on `mimalloc` and the 8-byte biased `header: i64` (see [Memory, RC, Weak & TypeOps](./memory-rc-weak-and-typeops.md)).

- **[`bytes_rt.rs`](../../../crates/bf-rt/src/bytes_rt.rs)**: 24-byte zero-copy sliceable `BfBytes` view with strict full-slice uniqueness CoW, compaction, and big/little-endian binary readers/writers.
- **[`str_rt.rs`](../../../crates/bf-rt/src/str_rt.rs)**: immutable UTF-8 `Str` backed by `BfBufHeader` (or `.rodata` literals) with byte-length FFI layout, Unicode scalar indexing/slicing, $O(1)$ cursor decoding, whole-string Unicode casing, and universal `to_str` formatters.
- **[`vec_rt.rs`](../../../crates/bf-rt/src/vec_rt.rs)**: Perceus CoW `Vec[T]` with 1.5x geometric growth, move-without-dup reallocation, and `take`/`restore` open-slot nested mutation hooks.
- **[`map_rt.rs`](../../../crates/bf-rt/src/map_rt.rs)**: single-allocation Structure-of-Arrays (SoA) open-addressing linear-probing `Map[K, V]` with backward-shift deletion (zero tombstones), 70% max load factor, order-independent structural hashing, and deterministic sorted `to_str`.
- **[`rawval_rt.rs`](../../../crates/bf-rt/src/rawval_rt.rs)**: single-value heap box `RawVal[T]` supporting both strict FBIP reuse (`header == 1`) and observed single-thread in-place writes (`strong_rc == +1` via `observer_unique`).

> [!IMPORTANT]
> **Unified Zero-Copy Buffer Invariant:** `Str`, `Bytes` backing buffers, and `Vec[T]` (for any `align(T) <= 8`, including `Vec[u8]`) all share the exact 24-byte `BfBufHeader` prefix `[header: i64 | cap: usize | len: usize]` followed immediately at byte 24 by element data. Consequently, `Bytes.from(s: Str)` and `Bytes.from(v: Vec[u8])` (`bf_rt_bytes_from_buf_owned`) are $O(1)$ zero-copy ownership transfers.

---

## 1. Shared Flexible Buffer Layout & `EMPTY_BUF_SENTINEL`

Every dynamic collection uses `BfBufHeader` ([`mem.rs:18-23`](../../../crates/bf-rt/src/mem.rs#L18-L23)) as its allocation prefix, and empty collections point to the static immortal `EMPTY_BUF_SENTINEL` (`header = 0, cap = 0, len = 0`, aligned to 16 bytes, [`mem.rs:27-41`](../../../crates/bf-rt/src/mem.rs#L27-L41)). Because `EMPTY_BUF_SENTINEL` is non-null, nullable types (`Str?`, `Bytes?`, `Vec[T]?`, `Map[K, V]?`) retain the zero-cost `0x0` null-pointer niche without colliding with empty values.

| Container | Byte `0..8` | Byte `8..16` | Byte `16..24` | Payload Layout (Byte `24..`) |
| :--- | :--- | :--- | :--- | :--- |
| **`Str`** | `header: i64` | `cap: usize` (bytes) | `len: usize` (UTF-8 bytes) | `utf8_bytes: u8[cap]` at offset `24` |
| **`Bytes` backing buf** | `header: i64` | `cap: usize` (bytes) | `init_len: usize` (bytes) | `data: u8[cap]` at offset `24` (referenced by 24B `BfBytes` view) |
| **`Vec[T]`** | `header: i64` | `cap: usize` (elems) | `len: usize` (elems) | `<pad to align(T)>`, then `data: T[cap]` at `align_up(24, align(T))` |
| **`Map[K, V]`** | `header: i64` | `cap: usize` (`0` or `2^k >= 8`) | `len: usize` (entries) | `states: u8[cap]` @ `24`, `<pad>`, `keys: K[cap]`, `<pad>`, `vals: V[cap]` |
| **`RawVal[T]`** | `header: i64` | — | — | `<pad to align(T)>`, then `value: T` at `align_up(8, align(T))` (no `cap`/`len`) |

---

## 2. `Bytes`: 24-Byte Sliceable CoW Views

Source: [`crates/bf-rt/src/bytes_rt.rs`](../../../crates/bf-rt/src/bytes_rt.rs#L1-L454)

### Value Representation & Strict In-Place Mutation Rule

```python
# Source: crates/bf-rt/src/bytes_rt.rs#L20-L26
@dataclass
class BfBytes:           # Unboxed 24-byte value handle
    buf: Ptr[BfBufHeader]  # Null == Bytes? null-pointer niche; empty == EMPTY_BUF_SENTINEL
    offset: usize          # Start byte offset into buf's data region
    len: usize             # Visible slice length in bytes
```

A `Bytes` view may be a sub-slice of a larger buffer (`offset > 0` or `len < buf.len`), or share a buffer with other views/strings (`header != 1`). Therefore, `ensure_unique_for_write(b, extra)` ([`bytes_rt.rs:125-190`](../../../crates/bf-rt/src/bytes_rt.rs#L125-L190)) enforces a **three-part uniqueness predicate**:

```text
in_place_allowed  iff  header(b.buf) == 1  AND  b.offset == 0  AND  b.len == b.buf.len (init_len)
```

```mermaid
flowchart TD
    Start["Mutation on BfBytes b (+extra bytes)"] --> Check{"header(b.buf) == 1 AND<br/>b.offset == 0 AND<br/>b.len == b.buf.len?"}
    Check -->|Yes: Unique Full-Slice| Fit{"b.len + extra <= b.buf.cap?"}
    Fit -->|Yes| InPlace["Mutate in-place (zero alloc)"]
    Fit -->|No| Grow["1.5x growth: new_cap = max(needed, max(4, cap + cap/2))<br/>bf_alloc, copy b.len bytes, bf_free old buf"]
    Check -->|No: Shared, Immortal, or Sub-slice| CoW["CoW-clone ONLY [offset .. offset + len]<br/>into fresh header=1, offset=0 buffer<br/>bf_rt_str_drop(old b.buf)"]
```

### Key Operations & Subtle Corner Cases

- **$O(1)$ zero-copy slicing (`bf_rt_bytes_slice`, [`bytes_rt.rs:194-232`](../../../crates/bf-rt/src/bytes_rt.rs#L194-L232)):** Supports all 6 Blowfish range forms via `(has_start, start, has_end, end, inclusive)`. Guarded against `usize::MAX` overflow on inclusive ranges (`end.checked_add(1)`). Validates `lo <= hi && hi <= b.len`, calls `bf_rt_str_dup(b.buf)`, and returns `{ buf: b.buf, offset: b.offset + lo, len: hi - lo }`.
- **Compaction (`bf_rt_bytes_compact`, [`bytes_rt.rs:235-250`](../../../crates/bf-rt/src/bytes_rt.rs#L235-L250)):** Detaches a small sub-slice from a large backing allocation by copying `[offset .. offset + len]` into an exact-size `header == 1, offset == 0` buffer (or `EMPTY_BUF_SENTINEL` when `len == 0`).
- **Self-append aliasing safety (`bf_rt_bytes_append`, [`bytes_rt.rs:302-322`](../../../crates/bf-rt/src/bytes_rt.rs#L302-L322)):** Calls `bf_rt_str_dup(other.buf)` *before* `ensure_unique_for_write(b, other.len)` and `bf_rt_str_drop(other.buf)` *after*. If `b.buf == other.buf`, this prevents `ensure_unique_for_write` from freeing `other.buf` during reallocation before its bytes are copied!
- **In-place `clear` & `truncate` (`bf_rt_bytes_clear` / `bf_rt_bytes_truncate`, [`bytes_rt.rs:324-361`](../../../crates/bf-rt/src/bytes_rt.rs#L324-L361)):**
  - When unique full-slice: updates `(*b.buf).len = new_len` (or `0`) in-place, preserving allocated capacity AND keeping `b.len == b.buf.len` so subsequent `push`/`append` continues in-place without triggering CoW.
  - When shared or sub-slice: truncating to `0` drops `b.buf` and resets to `EMPTY_BUF_SENTINEL`; truncating to `new_len > 0` shrinks only `b.len` (zero allocation, deferring CoW until a future write sees `b.len < init_len` or `header != 1`).
- **Endian Binary Readers & Writers ([`bytes_rt.rs:367-420`](../../../crates/bf-rt/src/bytes_rt.rs#L367-L420)):**
  - Readers (`u16/u32/u64/f32/f64`, `_be` and `_le`): overflow-checked `off.checked_add(size) <= slice.len()`, returning `1` (`#Ok`) or `0` (`#OutOfBounds`).
  - Writers (`u16/u32/u64`, `_be` and `_le`): call `ensure_unique_for_write(b, size)`, append bytes, and advance both `b.len` and `(*b.buf).len`.
- **Debug/display formatting (`bf_rt_bytes_to_str`, [`bytes_rt.rs:435-454`](../../../crates/bf-rt/src/bytes_rt.rs#L435-L454)):** Formats as `b"..."` with `\\`, `\"`, `\n`, `\r`, `\t`, printable ASCII `0x20..=0x7E`, and `\xHH` hex escapes.

---

## 3. `Str`: Immutable UTF-8 Strings & Scalar Operations

Source: [`crates/bf-rt/src/str_rt.rs`](../../../crates/bf-rt/src/str_rt.rs#L1-L417)

`Str` is an immutable Perceus-managed UTF-8 string (`*mut BfBufHeader`). String literals live in `.rodata` with `header == 0`, empty strings normalize to `EMPTY_BUF_SENTINEL`, and dynamically allocated strings (`bf_alloc_str`, [`str_rt.rs:43-59`](../../../crates/bf-rt/src/str_rt.rs#L43-L59)) allocate `24 + len` bytes with `header = 1, cap = len, len = len`.

### Byte-Layout vs Unicode-Scalar Semantics

`BfBufHeader.len` and `bf_rt_str_len` always report **byte length** (preserving FFI compatibility with `Bytes`), while Blowfish language indexing, slicing, and length queries operate on **Unicode scalar values**:

- **Char counting & boundary checks:** `bf_rt_str_char_count` counts scalars; `bf_rt_str_is_char_boundary(s, i)` ([`str_rt.rs:106-109`](../../../crates/bf-rt/src/str_rt.rs#L106-L109)) runs in $O(1)$ by checking `i == len || (i < len && (byte & 0xc0) != 0x80)` (valid UTF-8 can be split anywhere except a continuation byte `10xxxxxx`).
- **Scalar indexing (`bf_rt_str_get` / `bf_rt_str_index`, [`str_rt.rs:131-145`](../../../crates/bf-rt/src/str_rt.rs#L131-L145)):** Returns the `index`-th scalar as `u32`, using `u32::MAX` as the out-of-bounds sentinel (outside valid Unicode scalars `0..=0x10FFFF`, leaving `U+0000` unconflicted). `bf_rt_str_index` traps on `u32::MAX`.
- **Linear-time iterator decoding (`bf_rt_str_decode`, [`str_rt.rs:151-172`](../../../crates/bf-rt/src/str_rt.rs#L151-L172)):** Decodes only the single scalar starting at byte `offset` by inspecting the lead byte (`0..=127 → 1B` fast path, `0xc2..=0xdf → 2B`, `0xe0..=0xef → 3B`, `0xf0..=0xf4 → 4B`) and UTF-8 validating only that 2–4 byte slice. This avoids quadratic revalidation of the rest of the string while still trapping on tampered iterator cursors (since Blowfish iterator records are ordinary mutable values).
- **Single-pass scalar slicing (`bf_rt_str_slice`, [`str_rt.rs:182-214`](../../../crates/bf-rt/src/str_rt.rs#L182-L214)):**

```python
# Source: crates/bf-rt/src/str_rt.rs#L182-L214
def bf_rt_str_slice(s: Ptr[BfBufHeader], start: usize, end: usize,
                    has_end: u8, inclusive: u8) -> Ptr[BfBufHeader]:
    text = str_as_rust(s)
    # Single forward scan over character byte boundaries plus terminal len
    bounds = chain((i for i, _ in char_indices(text)), [len(text)])
    lo = nth(bounds, start)
    if lo is None:
        return NULL                               # Invalid bounds (distinct from non-null empty sentinel)
    if has_end == 0:
        hi = len(text)
    else:
        end_excl = checked_add(end, 1 if inclusive != 0 else 0)
        if end_excl is None or end_excl < start:
            return NULL
        delta = end_excl - start
        hi = lo if delta == 0 else nth(bounds, delta - 1)
        if hi is None:
            return NULL
    if lo == 0 and hi == len(text) and s != NULL:
        bf_rt_str_dup(s)                          # Zero-copy full-string fast path
        return s
    return alloc_str_from_rust(text[lo:hi])
```

- **Whole-string Unicode casing (`bf_rt_str_case`, [`str_rt.rs:114-122`](../../../crates/bf-rt/src/str_rt.rs#L114-L122)):** Delegates to Rust `to_uppercase()`/`to_lowercase()` so contextual mappings (e.g. Greek final sigma `ς`) and multi-scalar expansions (`ß → SS`) are handled accurately.
- **Concatenation, Validation & Parsing:**
  - `bf_rt_str_concat`: returns `dup(other)` immediately if either operand is empty; otherwise allocates `24 + a_len + b_len` with overflow checking.
  - `bf_rt_str_eq`: uses a pointer-equality shortcut (`ptr::eq(a, b)` — safe for UTF-8 strings).
  - `bf_rt_str_from_utf8`: validates a `Bytes` slice; returns `1` (`#Ok(Str)`) or `0` with `err.valid_up_to()` byte index (`#InvalidUtf8(usize)`).
  - `bf_rt_int_parse` / `bf_rt_float_parse`: `i64` decimal parse and single-rounding finite `f64` parse (rejects `NaN`/`inf`; JSON lexer enforces the stricter JSON grammar separately).

---

## 4. `Vec[T]`: Perceus CoW Dynamic Arrays

Source: [`crates/bf-rt/src/vec_rt.rs`](../../../crates/bf-rt/src/vec_rt.rs#L1-L461)

### Alignment-Aware Layout & Growth

`Vec[T]` computes its data start as `vec_data_offset(align) = align_up(24, align)` and total allocation size as `vec_data_offset(align) + cap * elem_size` ([`vec_rt.rs:16-24`](../../../crates/bf-rt/src/vec_rt.rs#L16-L24)). Allocations pass `ops.align.max(8)` to `bf_alloc`.

```python
# Source: crates/bf-rt/src/vec_rt.rs#L96-L150
def ensure_unique_vec(v: Ptr[BfBufHeader], min_cap: usize, ops: TypeOps) -> Ptr[BfBufHeader]:
    cap, length = v.cap, v.len
    if header_load(v) == 1:
        if min_cap <= cap:
            return v                              # Fast path: unique with enough capacity
        # Unique 1.5x growth (min cap 4): bitwise move elements with ZERO dup/drop!
        new_cap = max(min_cap, max(4, saturating_add(cap, cap // 2)))
        new_v = alloc_vec_buf(new_cap, ops)
        new_v.len = length
        if length > 0 and ops.size > 0:
            memcpy(vec_elem_ptr(new_v, 0), vec_elem_ptr(v, 0), length * ops.size)
        bf_free(v, vec_alloc_size(cap, ops.size, ops.align))
        return new_v

    # Shared / Immortal CoW-clone: copy bytes + dup every RC element, then drop old v
    new_cap = 0 if min_cap == 0 else max(min_cap, length, 4)
    new_v = alloc_vec_buf(new_cap, ops)
    new_v.len = length
    if length > 0 and ops.size > 0:
        memcpy(vec_elem_ptr(new_v, 0), vec_elem_ptr(v, 0), length * ops.size)
        if ops.dup_fn is not None:
            for i in range(length):
                ops.dup_elem(vec_elem_ptr(new_v, i))
    bf_rt_vec_drop(v, ops)
    return new_v
```

### Operations & In-Place Nested Mutation (`take` / `restore`)

- **`bf_rt_vec_push` / `pop` / `swap_remove` / `set`:** All mutations call `ensure_unique_vec` and return (or update `*v_inout` with) the potentially relocated `*mut BfBufHeader`. `push` moves an owned item in; `pop`/`swap_remove` move the removed element out without `dup`/`drop`; `set` drops the displaced element before moving the new one in.
- **`bf_rt_vec_clear`:** When unique (`header == 1`), drops all `0..len` elements and sets `len = 0` while keeping the buffer capacity warm. When shared, drops one reference and returns `EMPTY_BUF_SENTINEL`.
- **`bf_rt_vec_shrink_to_fit`:** Returns `EMPTY_BUF_SENTINEL` when `len == 0`; no-op when unique and `cap == len`; otherwise reallocates to exact `len` (moving without `dup` if unique; `dup`+drop if shared).
- **`bf_rt_vec_take` & `bf_rt_vec_restore` ([`vec_rt.rs:425-461`](../../../crates/bf-rt/src/vec_rt.rs#L425-L461)):** Enable zero-clone nested mutations such as `matrix[i].push(x)`:
  1. `bf_rt_vec_take(v, idx, out, ops)` bounds-checks `idx`, calls `ensure_unique_vec(v, len, ops)`, and bitwise-moves element `idx` into `out` without `dup`ping—leaving slot `idx` **temporarily uninitialized (open)**.
  2. The compiler mutates the extracted element in-place (with `header == 1` preserved!).
  3. `bf_rt_vec_restore(v, idx, item, ops)` moves the mutated element back into the open slot before `v` can be observed, shared, or dropped.
- **Equality, Hashing & Formatting:** `bf_rt_vec_eq` includes a `ptr::eq(a, b)` fast path before element-wise `ops.eq_elem`; `bf_rt_vec_hash` feeds `len` followed by each element's hash into `SipHash13`.

---

## 5. `Map[K, V]`: Single-Allocation Linear-Probing Hash Table

Source: [`crates/bf-rt/src/map_rt.rs`](../../../crates/bf-rt/src/map_rt.rs#L1-L554)

### SoA Single-Allocation Layout

`Map[K, V]` is a **single-allocation Structure-of-Arrays (SoA) open-addressing hash table with linear probing and backward-shift deletion (zero tombstones)**. Capacity `cap` is always `0` (`EMPTY_BUF_SENTINEL`) or a power of two `>= 8`, allowing fast bitmask wrapping (`idx & (cap - 1)`).

```python
# Source: crates/bf-rt/src/map_rt.rs#L16-L36
@dataclass
class MapLayout:
    states_off: usize   # Always 24 (immediately after BfBufHeader)
    keys_off: usize     # align_up(24 + cap, max(k_ops.align, 1))
    vals_off: usize     # align_up(keys_off + cap * k_ops.size, max(v_ops.align, 1))
    total_size: usize   # align_up(vals_off + cap * v_ops.size, align)
    align: usize        # max(8, k_ops.align, v_ops.align)
```

Each `states[i]` byte is binary: `0` (empty) or `1` (occupied). There is no tombstone state.

### Growth, CoW & Backward-Shift Deletion

- **70% Load-Factor Rule (`ensure_unique_map`, [`map_rt.rs:203-261`](../../../crates/bf-rt/src/map_rt.rs#L203-L261)):** Rehashes whenever `cap == 0 || min_entries * 10 > cap * 7`, starting at `new_cap = max(cap, 8)` and doubling (`new_cap *= 2`) until `min_entries * 10 <= new_cap * 7`.
  - **Unique grow (`header == 1`):** Moves occupied `(K, V)` pairs into `new_m` via `insert_unique_no_grow` with zero `dup`/`drop` and frees the old table.
  - **Shared CoW clone (`header != 1`):** `dup`s every occupied `(K, V)` into `new_m` and calls `bf_rt_map_drop` on the old table.
- **Zero-Allocation Missing-Key Remove (`bf_rt_map_remove`, [`map_rt.rs:282-343`](../../../crates/bf-rt/src/map_rt.rs#L282-L343)):** Probes `find_slot` *before* calling `ensure_unique_map`. Removing a non-existent key from a shared map returns `0` (`#Missing`) without triggering a CoW clone.
- **Backward-Shift Deletion (Zero Tombstones):**

```python
# Source: crates/bf-rt/src/map_rt.rs#L303-L340
def map_remove_backward_shift(m: Ptr[BfBufHeader], slot: usize,
                              out_val: Ptr[u8], k_ops: TypeOps, v_ops: TypeOps) -> None:
    cap = m.cap
    mask = cap - 1
    lay = map_layout(cap, k_ops, v_ops)

    k_ops.drop_elem(key_ptr(m, slot, lay))
    if v_ops.size > 0:
        memcpy(out_val, val_ptr(m, slot, lay), v_ops.size)  # Move value out
    states[slot] = 0
    m.len -= 1

    # Walk the probe cluster following `slot` and pull displaced entries backward
    hole = slot
    cur = (slot + 1) & mask
    while states[cur] != 0:
        home = k_ops.hash_elem(key_ptr(m, cur, lay)) & mask
        dist_cur = (cur - home) & mask
        dist_hole = (hole - home) & mask
        # If `hole` lies closer to `cur`'s natural home bucket than `cur` itself,
        # shifting `cur -> hole` repairs the linear-probe chain without breaking lookup.
        if dist_hole < dist_cur:
            states[hole] = 1
            states[cur] = 0
            if k_ops.size > 0:
                memcpy(key_ptr(m, hole, lay), key_ptr(m, cur, lay), k_ops.size)
            if v_ops.size > 0:
                memcpy(val_ptr(m, hole, lay), val_ptr(m, cur, lay), v_ops.size)
            hole = cur
        cur = (cur + 1) & mask
```

### Fast Paths, Order-Independent Hash & Deterministic `to_str`

- **Specialized byte-key lookup (`bf_rt_map_get_bytes_word`, [`map_rt.rs:351-366`](../../../crates/bf-rt/src/map_rt.rs#L351-L366)):** Fast path for `Map[Bytes, i64/u64]` that uses the exact same `find_slot` + `map_layout` (guaranteeing probe consistency with generic insert/remove) while skipping `TypeOps` indirection and RC `dup`.
- **Order-independent hash (`bf_rt_map_hash`, [`map_rt.rs:495-517`](../../../crates/bf-rt/src/map_rt.rs#L495-L517)):** Accumulates `acc = acc.wrapping_add(bf_rt_hash_combine(kh, vh))` across all occupied slots (commutative addition), then hashes `(len, acc)` via `SipHash13`. Two equal maps with different insertion histories or capacities always produce identical hashes.
- **Deterministic `to_str` (`bf_rt_map_to_str`, [`map_rt.rs:520-554`](../../../crates/bf-rt/src/map_rt.rs#L520-L554)):** Formats every occupied entry as `"<k>: <v>"`, sorts the resulting strings lexicographically, and joins them in `{...}` so output is deterministic despite randomized per-process SipHash keys.
- **Equality (`bf_rt_map_eq`, [`map_rt.rs:453-491`](../../../crates/bf-rt/src/map_rt.rs#L453-L491)):** Shortcuts on `ptr::eq(a, b)`, compares lengths, and probes every occupied key of `a` inside `b` via `find_slot` followed by `v_ops.eq_elem`.

---

## 6. `RawVal[T]`: Single-Value Box, FBIP Reuse & Observed In-Place Writes

Source: [`crates/bf-rt/src/rawval_rt.rs`](../../../crates/bf-rt/src/rawval_rt.rs#L1-L209)

`RawVal[T]` is a minimal heap box `[header: i64 | <pad to align(T)> | value: T]` (`val_offset = align_up(8, align(T))`, `alloc_size = align_up(val_offset + size(T), max(align(T), 8))`).

### Strict FBIP vs Observed Single-Thread In-Place Writes

`RawVal[T]` distinguishes two reuse paths—a crucial subtlety in Blowfish's weak-reference design:

| Entry Point | Uniqueness Check | Header After Reuse | Purpose |
| :--- | :--- | :--- | :--- |
| **`bf_rt_rawval_drop_reuse`** ([`rawval_rt.rs:64-75`](../../../crates/bf-rt/src/rawval_rt.rs#L64-L75)) | `header(cell) == 1` (strictly un-observed local unique) | Preserved (`1`) | General Perceus FBIP reuse. Cannot reuse a sidecar-backed cell because general FBIP may repurpose the allocation for an unrelated value. |
| **`bf_rt_rawval_write_prepare`** ([`rawval_rt.rs:84-94`](../../../crates/bf-rt/src/rawval_rt.rs#L84-L94)) | `weak::observer_unique(cell)`: `header == 1` **OR** local sidecar with `strong_rc == +1` | **Preserved** (retains tagged sidecar!) | Explicit `RawVal` mutation (`cell.write(new_val)`). Because the replacement `new_val` is already evaluated and owned before `write_prepare` runs, dropping old `T` and filling via `bf_rt_rawval_alloc_reuse` updates the cell in-place while keeping existing thread-local `Weak[RawVal[T]]` handles live and observing the new value! |

> [!CAUTION]
> **`bf_rt_rawval_alloc_reuse` MUST NOT overwrite `header`:** Unlike `bf_rt_box_alloc_reuse` (which resets `*(token as *mut i64) = 1`), `bf_rt_rawval_alloc_reuse` ([`rawval_rt.rs:41-56`](../../../crates/bf-rt/src/rawval_rt.rs#L41-L56)) intentionally leaves `header` untouched when `tok != null`. Overwriting `header` with `1` after `bf_rt_rawval_write_prepare` would sever the attached `SideTableEntry`, leaking the sidecar and corrupting live `Weak` handles.

### Other `RawVal[T]` Operations

- **`bf_rt_rawval_into_inner` ([`rawval_rt.rs:131-155`](../../../crates/bf-rt/src/rawval_rt.rs#L131-L155)):** If `header == 1`, moves `T` out with zero `dup` and immediately calls `bf_free`; otherwise copies `T`, `dup_elem`s it, and calls `bf_rt_rawval_drop` (which handles shared and sidecar-backed cells via `weak::release`).
- **`bf_rt_rawval_read` / `clone`:** `read` copies and `dup_elem`s `T` from a borrowed cell; `clone` always allocates a fresh `header = 1` cell with a `dup_elem`'d payload.

---

## 7. Representative Call-Stacks

### Observed In-Place Write on a `Weak`-Referenced `RawVal[Str]`

```text
Compiled `cell.set(new_str)` (new_str already owned on stack)
├─ bf_rt::rawval_rt::bf_rt_rawval_write_prepare(cell, &OPS_STR)  [rawval_rt.rs#L84-L94]
│  ├─ bf_rt::weak::observer_unique(cell)                         [weak.rs#L251-L254]
│  │  ├─ header(cell) -> entry | TAG (negative odd)
│  │  └─ (*side(h)).strong_rc.load(Relaxed) == +1 -> true
│  ├─ OPS_STR.drop_elem(cell + 8) -> bf_rt_str_drop(old_str)
│  └─ returns tok = cell (sidecar header untouched!)
└─ bf_rt::rawval_rt::bf_rt_rawval_alloc_reuse(tok, &new_str, &OPS_STR) [rawval_rt.rs#L41-L56]
   ├─ bf_rt_record_fbip_reuse() -> STAT_FBIP_REUSES += 1
   ├─ memcpy(tok + 8, &new_str, 8) (header still points to SideTableEntry!)
   └─ returns cell (existing Weak[RawVal[Str]] now upgrades to cell with new_str)
```

### Nested In-Place Vector Mutation (`v[i].push(x)`)

```text
Compiled nested mutation on `v: Vec[Vec[i64]]`
├─ v = bf_rt::vec_rt::bf_rt_vec_take(v, i, &tmp_inner, &OPS_VEC_I64)  [vec_rt.rs#L425-L443]
│  ├─ ensure_unique_vec(v, len, &OPS_VEC_I64)                         (CoW-clones v if shared)
│  └─ memcpy(&tmp_inner, v.data[i], 8)                                (moves inner vec; NO dup!)
├─ tmp_inner = bf_rt::vec_rt::bf_rt_vec_push(tmp_inner, &x, OPS_I64)  [vec_rt.rs#L154-L173]
│  └─ ensure_unique_vec(tmp_inner, ...)                               (header == 1 -> in-place!)
└─ v = bf_rt::vec_rt::bf_rt_vec_restore(v, i, &tmp_inner, &OPS_VEC_I64) [vec_rt.rs#L449-L461]
   └─ memcpy(v.data[i], &tmp_inner, 8)                                (closes open slot)
```
