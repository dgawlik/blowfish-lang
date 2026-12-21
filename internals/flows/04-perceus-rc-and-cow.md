# Flow 04: Perceus Reference Counting, FBIP Reuse, `Weak` & Copy-on-Write (Stages 4–5 & Runtime)

## Executive Brief

This document traces the complete lifecycle of a Blowfish heap value from concrete Stage 3 HIR (`bf_hir::HirProgram`) through **Stage 4** (`bf-ir` SSA lowering, inter-procedural borrow inference, exact Perceus RC insertion, FBIP reuse optimization, and IR verification), **Stage 5** (`bf-codegen` Cranelift CLIF lowering and inline biased-RC fast paths), and **Runtime** (`bf-rt` `mimalloc` allocations, biased `header: i64` transitions, lazy `SideTableEntry` weak references, observer-preserving `RawVal` writes, Copy-on-Write collections, cross-thread `bf_rt_mark_shared`, and `testing.rc_stats` verification).

- **Inputs:** Layout-finalized `bf_hir::HirProgram` + `LowerOptions { checked_overflow }`.
- **Outputs:** Verified `PostFbip` `bf_ir::IrModule` → native JIT/AOT machine code calling `libbf_rt` with zero garbage collector and zero runtime leaks (enforced by both `bf_ir::verify_module` statically and `testing.assert_no_leaks` dynamically).
- **Companion Component Docs:**
  - [Perceus IR Representation, Pipeline & Verifier](../components/perceus-ir/ir-representation-and-verifier.md)
  - [HIR-to-Perceus-IR Lowering](../components/perceus-ir/hir-to-ir-lowering.md)
  - [Borrow Inference, Perceus RC Insertion & FBIP Reuse Passes](../components/perceus-ir/borrow-rc-fbip-passes.md)
  - [Cranelift Codegen](../components/codegen/cranelift-codegen.md)
  - [Value Layout & Runtime C-ABI](../components/codegen/layout-and-rt-abi.md)
  - [Memory, Biased Perceus RC, Weak References & `TypeOps`](../components/runtime/memory-rc-weak-and-typeops.md)
  - [Runtime Collections, Buffers & `RawVal`](../components/runtime/collections-and-buffers.md)
  - [Concurrency, Cross-Thread Transfer, OS, TLS & Archives](../components/runtime/concurrency-os-tls-and-archives.md)

> [!IMPORTANT]
> **Five Foundational Invariants Governing Every Heap Object:**
> 1. **Uniform 8-byte `BfHeader` prefix:** Every heap object and immortal `.rodata` buffer begins at offset `0` with `header: i64` (`0` = immortal, `> 0` = thread-local non-atomic RC, `< 0` even = shared atomic RC `-header / 2`, `< 0` odd = `SideTableEntry* | (i64::MIN | 1)`).
> 2. **Single-source ownership contract:** `IrInst::operand_uses` ([`ir.rs#L1217-L1479`](../../crates/bf-ir/src/ir.rs#L1217-L1479)) is queried identically by `borrow.rs`, `rc.rs`, and `verify.rs`, guaranteeing zero drift between borrow inference, RC insertion, and abstract RC verification.
> 3. **Exact CFG join balance & linear tokens:** `rc.rs` splits critical `br_if` edges so `verify_rc_and_tokens` enforces *exact* `owned`-map equality at every CFG merge; every `ReuseToken(T)` produced by `DropReuse` must be consumed **exactly once** within the **same basic block** by an `AllocReuse*` of matching type `T`.
> 4. **Strict FBIP vs observer-preserving `RawVal` reuse:** General FBIP (`DropReuse { observer_write: false }`) requires `header == 1` (un-observed local unique) and resets `header = 1` in `bf_rt_box_alloc_reuse`. Explicit `RawVal.write` (`observer_write: true`) checks `weak::observer_unique` (`header == 1` OR local sidecar with `strong_rc == +1`) via `bf_rt_rawval_write_prepare` and **must NOT overwrite `header`** in `bf_rt_rawval_alloc_reuse` so existing thread-local `Weak[RawVal[T]]` handles remain attached.
> 5. **CAS-only shared inline updates:** Shared inline headers (`-2, -4, ...`) NEVER use unconditional `fetch_add` because a concurrent `bf_rt_weak_new` can CAS a `SideTableEntry` pointer into `header`; `shared_change` uses a CAS loop that detects bit 0 and retries against `side(h).strong_rc`.

---

## 1. End-to-End Compiler & Runtime Lifecycle Diagrams

### 1.1 Compiler-to-Runtime Pipeline (Stages 4–5 → `bf-rt`)

```mermaid
flowchart TD
    HIR["Stage 3 HirProgram (32B hybrid layout finalized)"] --> LOW["Stage 4.0: lower::lower_program_pre_rc()\nRecordUpdate FBIP ordering, split_place/VecTake/VecRestore,\nForCollection CoW snapshot, RawValWrite kept intact"]
    LOW --> BOR["Stage 4.1: borrow::infer_borrows()\nTwo-point lattice Borrowed < Owned fixpoint\nClosure ABI pinning + Reinking reuse-owned heuristic"]
    BOR --> RC["Stage 4.2: rc::insert_rc()\nsplit_br_if_edges, backward RC liveness,\nexact last-use moves, pre-Dup / post-Drop / edge Drops,\nMarkShared ordering, WeakDup / WeakDrop specialization"]
    RC --> FBIP["Stage 4.3: fbip::optimize_fbip()\nPhase A: RawValWrite -> DropReuse(observer_write=true) + AllocReuse\nPhase B: LIFO intra-block Drop + Alloc* fusion across barrier-free spans"]
    FBIP --> VER["Stage 4.4: verify::verify_module()\nCHK dominators, E_ALIASED_HANDLE,\nexact CFG RC balance & intra-block linear ReuseToken check"]
    VER --> CG["Stage 5: bf_codegen::compile_module()\nInline biased RC fast path (hdr - 1 <u i64::MAX - 1),\ninline Vec/Bytes checked_access, Descriptors (JIT ptr / AOT lookup)"]
    CG --> RT["Runtime libbf_rt (mimalloc + TypeOps)\nbf_rt_rc_dup / bf_rt_side_dup / bf_rt_side_drop,\nSideTableEntry, bf_rt_box_alloc_reuse / bf_rt_rawval_write_prepare,\nVec/Bytes/Map CoW, bf_rt_mark_shared, testing.rc_stats"]
```

### 1.2 Runtime `header: i64` & `SideTableEntry` State Machine

```mermaid
stateDiagram-v2
    [*] --> Immortal: ".rodata literal / EMPTY_BUF_SENTINEL (header = 0)"
    [*] --> LocalInline: "bf_alloc / bf_rt_alloc_box (header = +1)"

    LocalInline --> LocalInline: "Inline fast-path dup (+1) / release (-1, h > 1)"
    LocalInline --> LocalInline: "FBIP DropReuse + AllocReuse (h == 1 -> STAT_FBIP_REUSES += 1)"
    LocalInline --> Freed: "release (h == 1) -> destroy() + bf_free"
    LocalInline --> SharedInline: "bf_rt_mark_shared (header = -2 * h)"
    LocalInline --> LocalSidecar: "bf_rt_weak_new (header = entry | TAG, strong=+h, weak=+2)"

    SharedInline --> SharedInline: "shared_change CAS (-2 retain / +2 release)"
    SharedInline --> Freed: "shared_change CAS (-2 -> 0) -> destroy() + bf_free"
    SharedInline --> SharedSidecar: "bf_rt_weak_new CAS (header = entry | TAG, strong=h/2, weak=-2)"

    LocalSidecar --> LocalSidecar: "local non-atomic strong/weak inc/dec"
    LocalSidecar --> LocalSidecar: "RawVal.write observer_unique (strong_rc == +1 -> in-place reuse!)"
    LocalSidecar --> SharedSidecar: "bf_rt_mark_shared (negate strong_rc & weak_rc, Release)"
    LocalSidecar --> DeadSidecar: "strong_rc 1 -> 0: obj_ptr=null, destroy(), bf_rt_weak_drop(implicit)"

    SharedSidecar --> SharedSidecar: "atomic CAS inc / fetch_add(+1) dec"
    SharedSidecar --> DeadSidecar: "strong_rc -1 -> 0: obj_ptr=null, destroy(), bf_rt_weak_drop(implicit)"

    DeadSidecar --> DeadSidecar: "bf_rt_weak_upgrade sees strong_rc == 0 -> null (no resurrection)"
    DeadSidecar --> Freed: "last bf_rt_weak_drop hits weak_rc == 0 -> free_entry()"
```

---

## 2. Stage 4: Lowering, Borrow Inference, Perceus RC, FBIP & Verification (`bf-ir`)

### 2.1 FBIP-Friendly & Zero-Clone CoW Lowering (`lower.rs`)

Source: [`lower.rs`](../../crates/bf-ir/src/lower.rs)

1. **`RecordUpdate` & `rebuild_field_path` FBIP ordering** ([`lower.rs#L1486-L1515`](../../crates/bf-ir/src/lower.rs#L1486-L1515), [`lower.rs#L2747-L2883`](../../crates/bf-ir/src/lower.rs#L2747-L2883)):
   - Evaluates `base`, then evaluates **all** updated field expressions (which may call functions or hit FBIP barriers) *before* emitting `RecordField` reads for unmodified sibling fields.
   - Those `RecordField` loads land immediately before `AllocBoxedRecord`, making `base`'s final borrow directly adjacent to the new allocation so `rc.rs` places `Drop(base)` right before `AllocBoxedRecord` and `fbip.rs` fuses them with zero barriers in between.
2. **Zero-clone nested `Place` mutation (`projections` → `split_place` → `restore_place`)** ([`lower.rs#L2591-L2743`](../../crates/bf-ir/src/lower.rs#L2591-L2743)):
   - To mutate `matrix[i].push(x)` or `f(mut a.b[i].c)` without `IndexRead` bumping the inner element's RC to `2` (which would force a CoW clone), `lower.rs`:
     1. Evaluates **all** index expressions and sibling arguments left-to-right *first* so no early return or panic can fire while a `Vec` slot is temporarily uninitialized.
     2. Calls `split_place`: for `Vec[T]`, emits `MutMethod(VecTake)` (moving element `i` out while preserving `header == 1`!); for records/tuples, reads sibling fields.
     3. Mutates the extracted leaf in place.
     4. Calls `restore_place` in reverse order, emitting `MutMethod(VecRestore)` to close the open `Vec` slot before the root can be observed or dropped.
3. **CoW snapshot collection loops (`lower_for_collection_snapshot`)** ([`lower.rs#L1039-L1185`](../../crates/bf-ir/src/lower.rs#L1039-L1185)):
   - Evaluates `snap_v = lower_expr(iter)` once before the loop header and indexes `snap_v` on every iteration. If the loop body mutates the original local binding, `snap_v` keeps a live reference (`header >= 2`), triggering automatic Copy-on-Write on the mutated binding while iteration continues over the immutable snapshot.
4. **Deferred `RawVal.write`:** `RawVal.alloc(v)` lowers to first-class `IrInst::AllocBox`, whereas `RawVal.write` remains `MutMethod(RawValWrite)` through `borrow.rs` and `rc.rs` so `fbip.rs` can expand it with `observer_write: true`.

### 2.2 Pass 1: Inter-Procedural Borrow Inference (`borrow.rs`)

Source: [`borrow::infer_borrows`](../../crates/bf-ir/src/borrow.rs#L14-L131)

- **Initialization:**
  - Closures & `FnValue` adapters (`f.is_closure`) pin `%env: ClosureEnv` to `Borrowed` and every RC parameter to `Owned` (fixed indirect-call ABI).
  - Mutable RC parameters (`p.is_mut`) stay `Owned` (consumed and returned via `mut_outs`).
  - **Reinking et al. reuse-owned heuristic:** Scans `f.blocks` for `AllocBox(e)`, `AllocBoxedRecord(t)`, and `AllocBoxedVariant(t)`. Any RC parameter whose exact `IrType` appears in `alloc_boxed_tys` starts as **`Owned`** so `rc.rs` emits `Drop(param)` and `fbip.rs` can recycle its heap cell.
  - All remaining RC parameters start optimistically as `Borrowed`.
- **Monotone Fixpoint (`Borrowed < Owned`):** Iterates over all functions until quiescent, promoting any `Borrowed` parameter used as an `Owned` operand in `inst.operand_uses(module)` (including direct `Call`s to callees whose corresponding parameter is `Owned`), returned in `Return(val, mut_outs)`, or passed into any `Jump`/`BrIf` block-parameter edge.

### 2.3 Pass 2: Exact Perceus RC Insertion (`rc.rs`)

Source: [`rc::insert_rc`](../../crates/bf-ir/src/rc.rs#L16-L29), [`insert_rc_in_function`](../../crates/bf-ir/src/rc.rs#L48-L355), [`split_br_if_edges`](../../crates/bf-ir/src/rc.rs#L372-L448)

1. **Scalar fast path:** Skips functions with zero RC values (`fn_has_any_rc_value`).
2. **Critical & RC-arg `br_if` edge splitting (`split_br_if_edges`):** Splits any `BrIf` arm whose target has `in_degree > 1` or whose edge args contain any RC value into a trampoline block `{ params: [], terminator: Jump(target, args) }`. Every `BrIf` successor now has a unique predecessor and `BrIf` itself carries zero RC args.
3. **Backward RC liveness fixpoint:** Computes exact `live_in[bb]`, `live_out[bb]`, and per-instruction `live_after_inst[i]`.
4. **Exact forward insertion:**
   - **Branch-entry edge drops:** For any block `b > 0` with `preds[b].len() == 1`, drops `live_out[pred] - live_in[b] - borrowed_params` in ascending `ValueId` order.
   - **Unused owned params:** Drops owned block/function params absent from `live_after_entry`.
   - **Per-instruction pre-`Dup`, `MarkShared`, and post-`Drop`:**
     - For each `Owned` RC operand `u`: if `u` is a `Borrowed` param, used later in the same instruction, in `live_after`, or already `consumed`, emits `Dup(u)`; otherwise marks `u` in `consumed` (zero-overhead last-use move!).
     - For transferring `CtorCall(Concurrent(_))` (last arg `Owned`): emits **`MarkShared(v, ty)`** immediately *after* any pre-`Dup` of a still-live sender alias and immediately *before* the transferring call.
     - After the instruction, drops any non-borrowed, non-consumed RC operand not in `live_after`, plus any unused RC definition.
   - **Terminator `Jump` / `Return`:** Handles duplicate/still-live edge arguments via `Dup` and drops `live_at_term - target_live_in - consumed - borrowed_params`.
   - **Weak specialization:** Rewrites `Dup`/`Drop` on `Weak(T)` or `Nullable(Weak(T))` to `WeakDup`/`WeakDrop`.

### 2.4 Pass 3: FBIP Reuse Optimization (`fbip.rs`) & Verification (`verify.rs`)

Source: [`fbip::optimize_fbip`](../../crates/bf-ir/src/fbip.rs#L17-L166), [`verify::verify_module`](../../crates/bf-ir/src/verify.rs#L36-L922)

- **Phase A (`RawValWrite` expansion):** Rewrites every `(dst, new_recv) = mut_method @RawValWrite(recv, val)` into:
  ```text
  %tok      = drop_reuse_write %recv, rawval<T>   ; observer_write = true
  %new_recv = alloc_reuse %tok, rawval<T>(%val)
  %dst      = const.unit
  ```
- **Phase B (LIFO intra-block `Drop` + `Alloc*` pairing):** Scans each basic block maintaining `pending_drops: Vec<(idx, IrType)>` for `RawVal` and boxed `Record`/`Variant`/`Nominal` drops. On `AllocBox` / `AllocBoxedRecord` / `AllocBoxedVariant`, matches the most recent (`rposition`) identical type in `pending_drops` and rewrites both instructions to `DropReuse { observer_write: false }` + `AllocReuse*`. Clears `pending_drops` on all **12 barrier kinds** (`Call`, `CallIndirect`, `CallIntrinsic`, `MarkShared`, `ReplyNew`, `CtorCall(Concurrent(_))`, `WeakNew`, `WeakUpgrade`, `DropReuse`, `RcRawSnapshot`, `RcStatsDiff`, `TestingExpectExit`) so no live reuse token spans across panics, calls, weak attachments, or RC stat snapshots.
- **Verification (`verify::verify_module`):** Runs Cooper–Harvey–Kennedy dominance checking, verifies `MarkShared` exclusive-handle alias freedom (`E_ALIASED_HANDLE` by scanning `bb.insts[i_idx + 2..]`), and executes `verify_rc_and_tokens` — a forward worklist abstract interpreter enforcing exact `owned: BTreeMap<ValueId, i32>` equality across every CFG join, zero leaks at `Return`, and strictly intra-block linear consumption of every `ReuseToken`.

---

## 3. Stage 5: Cranelift Inline Fast Paths vs. Runtime Slow Paths (`bf-codegen`)

Source: [`bf-codegen/src/lib.rs`](../../crates/bf-codegen/src/lib.rs#L1830-L2698), [`bf-codegen/src/layout.rs`](../../crates/bf-codegen/src/layout.rs#L52-L586)

### 3.1 Inline Biased `Dup` Fast Path (`emit_rc_dup_ptr`)

[`emit_rc_dup_ptr`](../../crates/bf-codegen/src/lib.rs#L1830-L1859) avoids C-ABI call overhead on the hot single-threaded case using a single unsigned range test:

```python
# Source: crates/bf-codegen/src/lib.rs#L1830-L1859 — emit_rc_dup_ptr(ptr)
if ptr != 0:                                  # Null-niche guard (T? 0x0 -> no-op)
    hdr = atomic_load.i64(ptr)                # Plain aligned load on x86-64; safe on .rodata
    biased = hdr.wrapping_sub(1)              # 0 -> u64::MAX; negative -> >= 2^63; i64::MAX -> i64::MAX - 1
    if biased <_u (i64::MAX - 1):             # TRUE iff 1 <= hdr < i64::MAX (thread-local biased!)
        store.i64(hdr + 1, ptr)               # Non-atomic store! Zero lock/CAS overhead!
    elif hdr != 0:                            # Filter out immortal .rodata (hdr == 0)
        call bf_rt_rc_dup(ptr)                # Slow path: shared atomic (-2k), sidecar, or saturated
```

### 3.2 Complete Instruction-to-Runtime Dispatch Matrix

| Stage 4 IR Instruction | Cranelift Inline Fast Path | Runtime C-ABI Slow Path / Hook | Source |
| :--- | :--- | :--- | :--- |
| `IsUnique(ptr)` | `ptr != 0 ? (atomic_load.i64(ptr) == 1) : 0` | None (shared/sidecar/immortal/aliased all return `0`) | [`lib.rs#L2325-L2346`](../../crates/bf-codegen/src/lib.rs#L2325-L2346) |
| `Dup(val)` (`emit_dup_value`) | `emit_rc_dup_ptr` on boxed / `Str` / `Bytes[0]` / `Vec` / `Map` / `RawVal` / `Fn[1]` / niche `Nullable` | `bf_rt_rc_dup(ptr)` or stack-slot `bf_rt_ops_dup(addr, ops)` for unboxed RC composites | [`lib.rs#L5511-L5546`](../../crates/bf-codegen/src/lib.rs#L5511-L5546) |
| `Drop(val)` (`emit_drop_value`) | `VariantPayload` peephole: consumes immediately following `Drop(unboxed_1field_variant)` for zero-cost move | `bf_rt_box_drop`, `bf_rt_str_drop`, `bf_rt_vec_drop`, `bf_rt_map_drop`, `bf_rt_rawval_drop`, `bf_rt_closure_drop`, or `bf_rt_ops_drop` | [`lib.rs#L2612-L2643`](../../crates/bf-codegen/src/lib.rs#L2612-L2643), [`L5549-L5600`](../../crates/bf-codegen/src/lib.rs#L5549-L5600) |
| `DropReuse` (`observer_write=true`) | — | `bf_rt_rawval_write_prepare(ptr, e_ops) -> tok` | [`lib.rs#L2347-L2395`](../../crates/bf-codegen/src/lib.rs#L2347-L2395) |
| `DropReuse` (`observer_write=false`) | — | `bf_rt_rawval_drop_reuse` / `bf_rt_boxed_record_drop_reuse` / `bf_rt_boxed_variant_drop_reuse` | [`lib.rs#L2347-L2395`](../../crates/bf-codegen/src/lib.rs#L2347-L2395) |
| `AllocReuse` (`RawVal`) | — | `bf_rt_rawval_alloc_reuse(tok, slot, e_ops)` (preserves `header`!) | [`lib.rs#L2396-L2419`](../../crates/bf-codegen/src/lib.rs#L2396-L2419) |
| `AllocReuseRecord` / `AllocReuseVariant` | Stores fields / `tag_idx` inline after call | `bf_rt_box_alloc_reuse(tok, alloc_sz, align)` (resets `header = 1`) | [`lib.rs#L2516-L2698`](../../crates/bf-codegen/src/lib.rs#L2516-L2698) |
| `WeakNew` / `WeakUpgrade` / `WeakDup` / `WeakDrop` | On `WeakUpgrade` of `Bytes`/`Dyn`/`Fn`, zeros `words[1..]` via `select(live, w, 0)` | `bf_rt_weak_new`, `bf_rt_weak_upgrade`, `bf_rt_weak_is_alive`, `bf_rt_weak_dup`, `bf_rt_weak_drop` | [`lib.rs#L2272-L2307`](../../crates/bf-codegen/src/lib.rs#L2272-L2307) |
| `Vec` `IndexWrite` (direct non-RC elem) | `idx <_u len && atomic_load.i64(buf) == 1` → in-place store at `vec_slot` | Cold block: `bf_rt_vec_set` (CoW clone or OOB trap) | [`lib.rs#L4537-L4730`](../../crates/bf-codegen/src/lib.rs#L4537-L4730) |
| `BytesSlice` | Fully inline bounds check + `emit_rc_dup_ptr(buf)` | None (zero runtime call!) | [`lib.rs#L3796-L3879`](../../crates/bf-codegen/src/lib.rs#L3796-L3879) |
| `MarkShared` | Stack spill | `bf_rt_mark_shared(addr, ops)` | [`lib.rs#L2250-L2257`](../../crates/bf-codegen/src/lib.rs#L2250-L2257) |

---

## 4. Runtime (`bf-rt`): Biased RC, Sidecars, CoW Collections & Telemetry

### 4.1 Slow-Path RC & Sidecar Machinery (`weak.rs`, `mem.rs`)

- **`bf_rt_rc_dup`** ([`mem.rs#L202-L207`](../../crates/bf-rt/src/mem.rs#L202-L207)) and **`bf_rt_side_dup`** ([`weak.rs#L133-L135`](../../crates/bf-rt/src/weak.rs#L133-L135)) delegate to [`weak::retain`](../../crates/bf-rt/src/weak.rs#L63-L75): `h > 0` does checked non-atomic `h + 1`; `h < 0` calls cold [`shared_change(obj, h, false)`](../../crates/bf-rt/src/weak.rs#L79-L102).
- **`bf_rt_side_drop`** ([`weak.rs#L140-L150`](../../crates/bf-rt/src/weak.rs#L140-L150)) and type-specific drop hooks (`bf_rt_box_drop`, `bf_rt_str_drop`, `bf_rt_vec_drop`, `bf_rt_map_drop`, `bf_rt_rawval_drop`) delegate to [`weak::release`](../../crates/bf-rt/src/weak.rs#L107-L129):
  - When `h > 0`: decrements non-atomically; runs `destroy()` if `h == 1`.
  - When `h < 0`: `shared_change(obj, h, true)` atomically steps inline `-2k → -2(k-1)` via CAS (or decrements `side(h).strong_rc`). If the winning final release sees a tagged `final_h`, it stores `entry.obj_ptr = null (Release)` **before** `destroy()`, runs `destroy()`, and calls `bf_rt_weak_drop(entry)` **after** `destroy()` (consuming the object's implicit weak reference safely even if the object held a `Weak` to itself).
- **Lazy `SideTableEntry` attachment (`bf_rt_weak_new`, [`weak.rs#L154-L190`](../../crates/bf-rt/src/weak.rs#L154-L190)):**
  - `h == 0` (immortal `.rodata`) returns `obj as usize | 1` with **zero allocation**.
  - Existing sidecar (`h < 0 && (h & 1) != 0`) increments `weak_rc` via `bf_rt_weak_dup` and returns `side(h)`.
  - First weak on a live object allocates a 24-byte `SideTableEntry { obj_ptr: obj, strong_rc: h (or h/2), weak_rc: +2 (or -2) }`, increments `STAT_SIDECARS_ALLOC`, and installs `entry | TAG` (plain store if `h > 0`; `AcqRel` CAS if `h < 0`, freeing the speculative entry via `free_entry` on lost race).
- **Resurrection-proof `bf_rt_weak_upgrade` ([`weak.rs#L225-L236`](../../crates/bf-rt/src/weak.rs#L225-L236)):** Calls `increment(&entry.strong_rc, upgrade=true)` (`Acquire` on CAS) *before* reading `entry.obj_ptr.load(Acquire)`. Once `strong_rc` hits `0`, `increment` returns `false`, making resurrection impossible even while `destroy()` is running.

### 4.2 CoW Collection & Box Reuse Contracts

| Runtime Type | In-Place Uniqueness Rule | Shared / CoW Fallback | Source |
| :--- | :--- | :--- | :--- |
| **Boxed `Record` / `Variant` / `Adt`** | `bf_rt_boxed_*_drop_reuse`: `header == 1` → drops child fields, returns `ptr` as `ReuseToken`; `bf_rt_box_alloc_reuse` increments `STAT_FBIP_REUSES` and resets `header = 1` | Drops normally and returns `null`; `bf_rt_box_alloc_reuse` calls `bf_alloc` (`header = 1`) | [`type_ops.rs#L1227-L1315`](../../crates/bf-rt/src/type_ops.rs#L1227-L1315) |
| **`RawVal[T]` (explicit `.write`)** | `bf_rt_rawval_write_prepare`: `weak::observer_unique(cell)` (`header == 1` **OR** local sidecar with `strong_rc == +1`) → drops old `T`, returns `cell`; `bf_rt_rawval_alloc_reuse` increments `STAT_FBIP_REUSES` and **leaves `header` untouched** | Drops normally and returns `null`; `bf_rt_rawval_alloc_reuse` allocates a fresh `header = 1` cell (detaching from shared/cross-thread observers) | [`rawval_rt.rs#L41-L94`](../../crates/bf-rt/src/rawval_rt.rs#L41-L94), [`weak.rs#L251-L254`](../../crates/bf-rt/src/weak.rs#L251-L254) |
| **`Vec[T]`** | `ensure_unique_vec`: `header == 1` → in-place if `min_cap <= cap`, else 1.5x growth bitwise-moving elements with **zero `dup`/`drop`**. `bf_rt_vec_take`/`restore` preserve `header == 1` for nested mutation | Allocates new buffer, copies bytes, calls `ops.dup_elem` on every slot, drops old buffer | [`vec_rt.rs#L96-L150`](../../crates/bf-rt/src/vec_rt.rs#L96-L150), [`L425-L461`](../../crates/bf-rt/src/vec_rt.rs#L425-L461) |
| **`Bytes`** | `ensure_unique_for_write`: **3-part check** `header(buf) == 1 && offset == 0 && len == buf.len`; self-append `dup`s `other.buf` before growth to avoid UAF | CoW-clones **only** `[offset .. offset + len]` into a fresh `header = 1, offset = 0` buffer and drops old `buf` | [`bytes_rt.rs#L125-L190`](../../crates/bf-rt/src/bytes_rt.rs#L125-L190), [`L302-L322`](../../crates/bf-rt/src/bytes_rt.rs#L302-L322) |
| **`Map[K, V]`** | `ensure_unique_map`: `header == 1` with 70% load factor (`min * 10 <= cap * 7`), unique rehash moves `(K, V)` with zero `dup`/`drop`; `remove` checks `find_slot` before CoW and uses **backward-shift deletion** (zero tombstones) | Allocates fresh SoA table, `dup`s every occupied `(K, V)`, drops old map | [`map_rt.rs#L203-L343`](../../crates/bf-rt/src/map_rt.rs#L203-L343) |

### 4.3 `testing.rc_stats` & Leak Verification

Source: [`mem.rs#L120-L184`](../../crates/bf-rt/src/mem.rs#L120-L184), [`testing_rt.rs#L58-L73`](../../crates/bf-rt/src/testing_rt.rs#L58-L73)

Every `bf_alloc`, `bf_free`, `bf_rt_*_alloc_reuse` (when `tok != null`), `bf_rt_weak_new` sidecar allocation, and `free_entry` updates 7 relaxed global `AtomicUsize` counters. `lower.rs` brackets `testing.rc_stats { body }` with `RcRawSnapshot` before/after `body` and feeds both into `bf_rt_rc_stats_diff` producing the 48-byte `RcStats { allocs, frees, live_bytes, fbip_reuses, sidecars_alloc, sidecars_freed }`. `bf_rt_testing_check_no_leaks` passes iff `allocs == frees && sidecars_alloc == sidecars_freed && live_bytes == 0`.

---

## 5. Concrete End-to-End Traces (Typed Pseudo-Python & Sequence Diagram)

### Scenario A: 40-Byte `BoxedRecord` Update (`RecordUpdate` → FBIP Reuse vs CoW Fallback)

```python
# Blowfish source (40B > UNBOXED_MAX_BYTES=32 -> Perceus-boxed, alloc_size=48B):
#   type Metrics = { a: i64, b: i64, c: i64, d: i64, e: i64 }
#   fn set_a(m: Metrics, v: i64) -> Metrics { { ..m, a: v } }
#
# ── Stage 4.0 (PreRc — crates/bf-ir/src/lower.rs#L1486-L1515) ─────────────────
#   bb0(%m: Metrics, %v: i64):          # all RC params initially Owned
#     %b = record_field.i64 %m[1]       # unmodified sibling fields loaded AFTER %v
#     %c = record_field.i64 %m[2]
#     %d = record_field.i64 %m[3]
#     %e = record_field.i64 %m[4]
#     %out = alloc_boxed_record Metrics(%v, %b, %c, %d, %e)
#     return %out
#
# ── Stage 4.1 (PostBorrow — crates/bf-ir/src/borrow.rs#L27-L44) ───────────────
#   alloc_boxed_tys = { Metrics }
#   %m.ty == Metrics in alloc_boxed_tys  ==>  %m stays OWNED (reuse-owned heuristic!)
#
# ── Stage 4.2 (PostRc — crates/bf-ir/src/rc.rs#L145-L215) ─────────────────────
#   %e = record_field.i64 %m[4] is the LAST USE of owned %m (borrowed by record_field).
#   rc.rs inserts `drop %m, Metrics` immediately after %e and right before alloc_boxed_record!
#
# ── Stage 4.3 (PostFbip — crates/bf-ir/src/fbip.rs#L61-L164) ──────────────────
#   No barrier between `drop %m, Metrics` and `alloc_boxed_record Metrics`:
#     %tok = drop_reuse %m, Metrics              # observer_write = false
#     %out = alloc_reuse_record %tok, Metrics(%v, %b, %c, %d, %e)
#     return %out
#
# ── Stage 5 & Runtime Execution (crates/bf-rt/src/type_ops.rs#L1227-L1285) ────
def runtime_set_a(m_ptr: Ptr[BfHeader], v: i64, ops: TypeOps) -> Ptr[BfHeader]:
    b, c, d, e = load_i64(m_ptr + 16), load_i64(m_ptr + 24), load_i64(m_ptr + 32), load_i64(m_ptr + 40)

    # 1. bf_rt_boxed_record_drop_reuse(m_ptr, ops):
    if header_load(m_ptr) == 1:                  # CASE 1: Uniquely owned (caller moved m)
        drop_rc_fields_if_any(m_ptr, ops)        # (no-op for i64 fields)
        tok = m_ptr                              # Recycle the 48B mimalloc cell!
    else:                                        # CASE 2: Shared (header == 2 or < 0)
        bf_rt_box_drop(m_ptr, ops)               # Decrements RC (2 -> 1); leaves alias intact
        tok = NULL

    # 2. bf_rt_box_alloc_reuse(tok, alloc_size=48, align=8):
    if tok != NULL:
        STAT_FBIP_REUSES += 1                    # 0 mimalloc allocs, 0 frees!
        store_i64(tok, 1)                        # Reset header = 1
        out_ptr = tok
    else:
        out_ptr = bf_alloc(48, 8)                # CoW fallback: fresh 48B cell, header = 1
        store_i64(out_ptr, 1)

    store_fields(out_ptr + 8, [v, b, c, d, e])
    return out_ptr
```

### Scenario B: `RawVal[Str]` + `Weak.new` + Observer-Preserving `.write` + `upgrade` + `testing.rc_stats`

```mermaid
sequenceDiagram
    participant Code as "Compiled JIT / AOT Code"
    participant Weak as "bf-rt::weak"
    participant Raw as "bf-rt::rawval_rt"
    participant Mem as "bf-rt::mem (RcStats)"

    Code->>Mem: "bf_rt_rc_raw_snapshot(&before)"
    Code->>Raw: "cell = bf_rt_rawval_alloc(&'v1', &OPS_STR)"
    Raw->>Mem: "bf_alloc(16, 8) -> cell { header=+1, val='v1' } [allocs=1]"

    Code->>Weak: "w = bf_rt_weak_new(cell)"
    Weak->>Mem: "bf_alloc(24, 8) -> entry { obj=cell, strong=+1, weak=+2 } [allocs=2, sidecars_alloc=1]"
    Weak-->>Code: "cell.header = entry | TAG; return w = entry"

    Note over Code,Raw: "cell.write('v2') lowered via fbip.rs Phase A (observer_write = true)"
    Code->>Raw: "tok = bf_rt_rawval_write_prepare(cell, &OPS_STR)"
    Raw->>Weak: "observer_unique(cell): h=entry|TAG, entry.strong_rc==+1 -> TRUE!"
    Raw->>Raw: "OPS_STR.drop('v1') [rodata header=0 -> no-op]"
    Raw-->>Code: "return tok = cell (cell.header STILL == entry | TAG!)"
    Code->>Raw: "cell = bf_rt_rawval_alloc_reuse(tok, &'v2', &OPS_STR)"
    Raw->>Mem: "STAT_FBIP_REUSES += 1 [fbip_reuses=1]"
    Raw-->>Code: "memcpy(cell+8, 'v2'); header UNTOUCHED; return cell"

    Code->>Weak: "up = bf_rt_weak_upgrade(w)"
    Weak-->>Code: "entry.strong_rc: +1 -> +2; return up = cell (reads 'v2'!)"
    Code->>Raw: "bf_rt_rawval_drop(up) -> entry.strong_rc: +2 -> +1"
    Code->>Raw: "bf_rt_rawval_drop(cell) -> entry.strong_rc: +1 -> 0"
    Raw->>Weak: "release(): entry.obj_ptr = NULL (Release)"
    Raw->>Mem: "destroy(): drop('v2') + bf_free(cell, 16) [frees=1]"
    Raw->>Weak: "bf_rt_weak_drop(entry) [implicit weak: weak_rc +2 -> +1]"

    Code->>Weak: "dead = bf_rt_weak_upgrade(w) -> sees strong_rc == 0 -> returns NULL!"
    Code->>Weak: "bf_rt_weak_drop(w) [user weak: weak_rc +1 -> 0]"
    Weak->>Mem: "free_entry(entry) [frees=2, sidecars_freed=1]"

    Code->>Mem: "bf_rt_rc_raw_snapshot(&after) -> bf_rt_rc_stats_diff"
    Note over Mem: "RcStats { allocs: 2, frees: 2, live_bytes: 0, fbip_reuses: 1, sidecars_alloc: 1, sidecars_freed: 1 }"
```

```python
# Source trace spanning:
#   crates/bf-ir/src/fbip.rs#L24-L60
#   crates/bf-codegen/src/lib.rs#L2272-L2419
#   crates/bf-rt/src/rawval_rt.rs#L41-L94
#   crates/bf-rt/src/weak.rs#L107-L254
#   crates/bf-rt/src/testing_rt.rs#L58-L73

def trace_observed_rawval_lifecycle():
    before = bf_rt_rc_raw_snapshot()

    # 1. AllocBox -> bf_rt_rawval_alloc: 16B cell { header=+1, val="v1" }
    cell = bf_rt_rawval_alloc(rodata_str("v1"), OPS_STR)         # allocs +1

    # 2. WeakNew -> bf_rt_weak_new: attaches 24B SideTableEntry lazily
    #    cell.header becomes (entry | TAG), entry = { obj_ptr=cell, strong_rc=+1, weak_rc=+2 }
    w = bf_rt_weak_new(cell)                                     # allocs +1, sidecars_alloc +1

    # 3. RawVal.write("v2") -> fbip.rs Phase A emitted DropReuse(observer_write=True) + AllocReuse
    #    bf_rt_rawval_write_prepare checks observer_unique(cell):
    #      header(cell) is negative odd AND side(h).strong_rc == +1 -> True!
    tok = bf_rt_rawval_write_prepare(cell, OPS_STR)              # tok == cell; sidecar stays attached!
    cell = bf_rt_rawval_alloc_reuse(tok, rodata_str("v2"), OPS_STR)  # fbip_reuses +1; header untouched!

    # 4. WeakUpgrade -> bf_rt_weak_upgrade(w):
    #    strong_rc +1 -> +2, returns cell; reading *cell observes "v2" (not stale "v1"!)
    up = bf_rt_weak_upgrade(w)
    assert bf_rt_rawval_read(up, OPS_STR) == "v2"

    # 5. Last-use drops inserted by rc.rs:
    bf_rt_rawval_drop(up, OPS_STR)                               # strong_rc +2 -> +1
    bf_rt_rawval_drop(cell, OPS_STR)                             # strong_rc +1 -> 0:
    #    -> entry.obj_ptr = NULL (Release)
    #    -> destroy(): drop("v2") + bf_free(cell, 16)            # frees +1
    #    -> bf_rt_weak_drop(entry): implicit weak (+2 -> +1)

    # 6. Upgrade after death sees strong_rc == 0 -> NULL (resurrection impossible)
    assert bf_rt_weak_upgrade(w) == NULL

    # 7. WeakDrop inserted by rc.rs (specialized from Drop on Weak[RawVal[Str]])
    bf_rt_weak_drop(w)                                           # weak_rc +1 -> 0 -> frees +1, sidecars_freed +1

    after = bf_rt_rc_raw_snapshot()
    stats = bf_rt_rc_stats_diff(before, after)
    assert bf_rt_testing_check_no_leaks(stats) == 1              # allocs==frees==2, sidecars==1, live_bytes==0
```

---

## 6. Cross-Crate Indented Call-Stacks

### 6.1 Stage 4 Compilation & Verification + Stage 5 Codegen

- `bf_ir::lower_program(hir: &HirProgram, opts: LowerOptions) -> IrModule` — [bf-ir/src/lib.rs](../../crates/bf-ir/src/lib.rs#L18-L20)
  - `bf_ir::lower_program_to_pass(hir, opts, PerceusPass::PostFbip)` — [bf-ir/src/lib.rs](../../crates/bf-ir/src/lib.rs#L24-L41)
    - `lower::lower_program_pre_rc(hir, opts) -> IrModule (PreRc)` — [lower.rs](../../crates/bf-ir/src/lower.rs#L29-L101)
      - `RecordUpdate` / `rebuild_field_path` *(FBIP-friendly sibling load ordering)* — [lower.rs](../../crates/bf-ir/src/lower.rs#L1486-L1515), [lower.rs](../../crates/bf-ir/src/lower.rs#L2747-L2883)
      - `projections` → `split_place` (`VecTake`) → `restore_place` (`VecRestore`) — [lower.rs](../../crates/bf-ir/src/lower.rs#L2591-L2743)
      - `lower_for_collection_snapshot` *(immutable CoW loop snapshot)* — [lower.rs](../../crates/bf-ir/src/lower.rs#L1039-L1185)
      - `prune_and_renumber_blocks` *(contiguous `BlockId` cleanup)* — [lower.rs](../../crates/bf-ir/src/lower.rs#L5630-L5674)
    - `borrow::infer_borrows(&mut module)` *(`PreRc → PostBorrow`: `Borrowed < Owned` fixpoint + reuse-owned heuristic)* — [borrow.rs](../../crates/bf-ir/src/borrow.rs#L14-L131)
    - `rc::insert_rc(&mut module)` *(`PostBorrow → PostRc`)* — [rc.rs](../../crates/bf-ir/src/rc.rs#L16-L29)
      - `insert_rc_in_function` *(backward RC liveness → pre-`Dup`, `MarkShared`, post-`Drop`, `WeakDup`/`WeakDrop`)* — [rc.rs](../../crates/bf-ir/src/rc.rs#L48-L355)
        - `split_br_if_edges` *(critical & RC-arg edge trampolines)* — [rc.rs](../../crates/bf-ir/src/rc.rs#L372-L448)
    - `fbip::optimize_fbip(&mut module)` *(`PostRc → PostFbip`)* — [fbip.rs](../../crates/bf-ir/src/fbip.rs#L17-L166)
      - Phase A: `RawValWrite` → `DropReuse { observer_write: true }` + `AllocReuse` — [fbip.rs](../../crates/bf-ir/src/fbip.rs#L24-L60)
      - Phase B: LIFO `Drop` + `Alloc*` fusion across 12 barrier kinds — [fbip.rs](../../crates/bf-ir/src/fbip.rs#L61-L164)
- `bf_codegen::compile_module(ir: &IrModule, isa, module, ...)` — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L1200-L1553)
  - `host_isa` → `bf_ir::verify::verify_module(ir)` — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L931-L985), [verify.rs](../../crates/bf-ir/src/verify.rs#L36-L38)
    - `verify_function_at_pass` → `compute_dominators` + `verify_rc_and_tokens` *(exact CFG join RC equality & linear intra-block tokens)* — [verify.rs](../../crates/bf-ir/src/verify.rs#L62-L1007)
  - `lower_ir_function` *(Stage 4 SSA → Cranelift CLIF)* — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L2019)
    - `emit_dup_value` → `emit_rc_dup_ptr` *(`hdr - 1 <_u i64::MAX - 1` inline non-atomic fast path)* — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L1830-L1859), [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L5511-L5546)
    - `emit_drop_value` → `bf_rt_box_drop` / `bf_rt_*_drop` / `bf_rt_ops_drop` — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L5549-L5600)
    - `DropReuse` / `AllocReuse*` → `bf_rt_rawval_write_prepare` / `bf_rt_boxed_*_drop_reuse` / `bf_rt_box_alloc_reuse` — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L2347-L2698)
    - `WeakNew` / `WeakUpgrade` / `WeakDup` / `WeakDrop` — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L2272-L2307)
    - `Vec` / `Bytes` `checked_access` *(`idx <_u len && hdr == 1` inline fast path vs `bf_rt_vec_set`)* — [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L1974-L2017), [bf-codegen/src/lib.rs](../../crates/bf-codegen/src/lib.rs#L4537-L4730)

### 6.2 Runtime RC, Sidecar, FBIP, CoW & Publication (`bf-rt`)

- **Slow-path retain on shared / sidecar object:**
  - `bf_rt::mem::bf_rt_rc_dup(ptr)` / `bf_rt::weak::bf_rt_side_dup(ptr)` — [mem.rs](../../crates/bf-rt/src/mem.rs#L202-L207), [weak.rs](../../crates/bf-rt/src/weak.rs#L133-L135)
    - `bf_rt::weak::retain(ptr)` — [weak.rs](../../crates/bf-rt/src/weak.rs#L63-L75)
      - `bf_rt::weak::shared_change(ptr, h, releasing=false)` *(CAS `-2` or sidecar `strong_rc`)* — [weak.rs](../../crates/bf-rt/src/weak.rs#L79-L102)
- **Slow-path release & sidecar teardown:**
  - `bf_rt::type_ops::bf_rt_box_drop(ptr, ops)` / `bf_rt::weak::bf_rt_side_drop(ptr, cb)` — [type_ops.rs](../../crates/bf-rt/src/type_ops.rs#L1227-L1242), [weak.rs](../../crates/bf-rt/src/weak.rs#L140-L150)
    - `bf_rt::weak::release(ptr, destroy)` — [weak.rs](../../crates/bf-rt/src/weak.rs#L107-L129)
      - `shared_change(ptr, h, releasing=true)` *(CAS `+2` or `decrement(strong_rc)`)* — [weak.rs](../../crates/bf-rt/src/weak.rs#L79-L102)
      - *(if sidecar won)* `entry.obj_ptr.store(null, Release)` → `destroy()` (`bf_free`) → `bf_rt_weak_drop(entry)` → `free_entry` — [weak.rs](../../crates/bf-rt/src/weak.rs#L125-L128), [weak.rs](../../crates/bf-rt/src/weak.rs#L211-L220), [mem.rs](../../crates/bf-rt/src/mem.rs#L96-L105)
- **Nested `Vec` CoW mutation (`matrix[i].push(x)`):**
  - `bf_rt::vec_rt::bf_rt_vec_take(v, i, &slot, elem_ops)` → `ensure_unique_vec` — [vec_rt.rs](../../crates/bf-rt/src/vec_rt.rs#L425-L443), [vec_rt.rs](../../crates/bf-rt/src/vec_rt.rs#L96-L150)
  - `bf_rt::vec_rt::bf_rt_vec_push(slot, &x, inner_ops)` → `ensure_unique_vec` *(1.5x bitwise move with zero `dup`)* — [vec_rt.rs](../../crates/bf-rt/src/vec_rt.rs#L154-L173)
  - `bf_rt::vec_rt::bf_rt_vec_restore(v, i, &slot, elem_ops)` — [vec_rt.rs](../../crates/bf-rt/src/vec_rt.rs#L449-L461)
- **Cross-thread publication (`MarkShared`) & leak telemetry (`testing.rc_stats`):**
  - `bf_rt::transfer::bf_rt_mark_shared(slot, ops)` *(Phase 1 `visit`: unique `h==1` fast path, sidecar negation with `parent=usize::MAX`; Phase 2 `finish`: `AliasedHandleError` check & `-2*h` promotion)* — [transfer.rs](../../crates/bf-rt/src/transfer.rs#L27-L273)
  - `bf_rt_rc_raw_snapshot` → `bf_rt_rc_stats_diff` → `bf_rt_testing_check_no_leaks` — [mem.rs](../../crates/bf-rt/src/mem.rs#L120-L184), [testing_rt.rs](../../crates/bf-rt/src/testing_rt.rs#L58-L73)
