//! Canonical hybrid memory layout computation shared across `bf-hir`, `bf-ir`, and `bf-codegen`.
//!
//! Enforces the hybrid value representation specified in `LANGUAGE.md §8.2` for the 64-bit target:
//! - Scalars, small flat records, tuples, fixed arrays, and non-recursive variants with total
//!   payload size `<=` [`UNBOXED_MAX_BYTES`] (32 bytes) are **unboxed** (passed and stored inline as
//!   stack/register values).
//! - Recursive nominal types and composites exceeding 32 bytes are **Perceus-boxed** on the heap
//!   as `[ header: i64 | pad | payload... ]`, represented inline by an 8-byte pointer handle whose
//!   `0x0` value serves as a zero-overhead null-pointer niche for nullable types (`T?`).
//!
//! # Key Abstractions
//!
//! - [`mem_layout`], [`is_boxed_type`], and [`type_has_rc`]: O(1)-per-nominal layout queries that
//!   rely on cached metadata inside [`crate::HirNominalRef`] so they never recurse infinitely on
//!   cyclic types.
//! - [`CompositeLayout`], [`VariantLayout`], and [`ArrayLayout`]: detailed offset, alignment,
//!   boxing, and heap-allocation descriptors returned by [`compute_composite_layout`],
//!   [`compute_variant_layout`], and [`compute_array_layout`].
//! - [`finalize_nominal_layouts`] and [`patch_type_refs`]: cycle detection and fixed-point layout
//!   propagation over a program's nominal type definitions (`type_defs`) and embedded references.
//! - `repr_c` nominal records bypass Perceus boxing headers when embedded inside other `repr_c`
//!   records so their layout matches the C ABI directly.
//!
//! Downstream crates mirror these exact rules (for example, `bf-ir::ir` and `bf-rt::arena` share
//! [`UNBOXED_MAX_BYTES`], [`HEAP_HEADER_BYTES`], and [`align_up`]) so compile-time HIR layout,
//! IR lowering, Cranelift codegen, and runtime allocation remain strictly consistent.

use crate::{FloatKind, HirNominalId, HirRecordField, HirType, HirTypeDef, HirTypeDefKind, RangeKind};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Maximum unboxed inline byte size for flat records, tuples, fixed arrays, and variants
/// (`LANGUAGE.md §8.2`). Aggregates whose size exceeds this threshold are Perceus-boxed on the
/// heap and represented by an 8-byte pointer handle.
pub const UNBOXED_MAX_BYTES: usize = 32;

/// Size in bytes of the Perceus reference-count object header (`header: i64`) placed at offset `0`
/// of every heap-boxed value before any alignment padding and payload data.
pub const HEAP_HEADER_BYTES: usize = 8;

/// Rounds `offset` up to the next multiple of `align`.
///
/// # Arguments
///
/// * `offset` - Starting byte offset or size.
/// * `align` - Desired alignment in bytes. Values `<= 1` are treated as unaligned (no-op); values
///   `> 1` must be powers of two.
///
/// # Returns
///
/// The smallest multiple of `align` that is greater than or equal to `offset` (or `offset` itself
/// when `align <= 1`).
#[inline]
pub const fn align_up(offset: usize, align: usize) -> usize {
    if align <= 1 {
        offset
    } else {
        // Bitmask rounding requires `align` to be a power of two.
        (offset + align - 1) & !(align - 1)
    }
}

/// Computed memory layout for a sequence of fields representing a record or tuple.
///
/// When [`Self::is_boxed`] is `false`, values live inline with size [`Self::payload_size`] and
/// alignment [`Self::payload_align`], and the heap-only fields ([`Self::payload_offset`] and
/// [`Self::alloc_size`]) are `0`. When `is_boxed` is `true`, the inline representation is an
/// 8-byte pointer handle to a `mimalloc` block laid out as `[ header: i64 | pad | payload ]`.
#[derive(Debug, Clone)]
pub struct CompositeLayout {
    /// Byte offset of each field relative to the start of the payload, matching input field order.
    pub offsets: Vec<usize>,
    /// Total aligned size of the payload in bytes (excluding any heap header).
    pub payload_size: usize,
    /// Maximum alignment requirement among all fields (at least `1`).
    pub payload_align: usize,
    /// Whether this composite is Perceus-boxed on the heap rather than stored inline.
    pub is_boxed: bool,
    /// When boxed, byte offset of payload start inside `[ header: i64 | pad | payload ]` (`0` if unboxed).
    pub payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes, rounded up to a multiple of 8 (`0` if unboxed).
    pub alloc_size: usize,
}

/// Computed memory layout for a structural variant or nominal ADT (`tag: u8` + union of arm payloads).
///
/// Arm entries in [`Self::arm_layouts`] follow the deterministic lexicographical tag order of
/// the input `BTreeMap`. Unboxed variants align the payload to at least 8 bytes so the layout maps
/// directly to Cranelift `[I8, I64 * qwords]`. Boxed variants prepend the 8-byte Perceus header
/// before the tag byte.
#[derive(Debug, Clone)]
pub struct VariantLayout {
    /// Per-arm `(field_offsets, arm_size, arm_align)` tuples in sorted tag order.
    pub arm_layouts: Vec<(Vec<usize>, usize, usize)>,
    /// Maximum aligned payload size across all arms.
    pub max_payload_size: usize,
    /// Maximum alignment requirement across all arm payload fields (at least `1`).
    pub max_payload_align: usize,
    /// Byte offset of the arm payload relative to the start of the `tag: u8` byte
    /// (`align_up(1, unboxed_align)`).
    pub tag_payload_offset: usize,
    /// Total inline size of the unboxed representation (`tag + pad + max_payload`, aligned).
    pub unboxed_size: usize,
    /// Alignment of the unboxed representation (`max_payload_align.max(8)`).
    pub unboxed_align: usize,
    /// Whether this variant is Perceus-boxed on the heap rather than stored inline.
    pub is_boxed: bool,
    /// When boxed, byte offset of `tag: u8` inside `[ header: i64 | tag | pad | payload ]` (always `8`; `0` if unboxed).
    pub boxed_tag_offset: usize,
    /// When boxed, byte offset of the arm payload inside the heap allocation (`align_up(9, max_payload_align.max(8))`; `0` if unboxed).
    pub boxed_payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes, rounded up to a multiple of 8 (`0` if unboxed).
    pub alloc_size: usize,
}

/// Computed memory layout for a fixed-size array `[T; N]`.
///
/// Arrays whose total strided size is `<=` [`UNBOXED_MAX_BYTES`] are stored inline; larger arrays
/// are Perceus-boxed on the heap with elements stored contiguously starting at [`Self::payload_offset`].
#[derive(Debug, Clone)]
pub struct ArrayLayout {
    /// Size in bytes of a single element `T`.
    pub elem_size: usize,
    /// Alignment in bytes of a single element `T` (at least `1`).
    pub elem_align: usize,
    /// Byte distance between consecutive elements (`align_up(elem_size, elem_align)`).
    pub stride: usize,
    /// Number of elements `N` in the array.
    pub len: usize,
    /// Total byte size of the contiguous element buffer (`stride * len`).
    pub payload_size: usize,
    /// Whether this array is Perceus-boxed on the heap rather than stored inline.
    pub is_boxed: bool,
    /// When boxed (`> 32` B), byte offset of `data[0]` inside `[ header: i64 | pad | data: T[N] ]` (`0` if unboxed).
    pub payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes, rounded up to a multiple of 8 (`0` if unboxed).
    pub alloc_size: usize,
}

/// Computes the memory layout and boxing classification for a fixed-size array `[T; N]`.
///
/// Arrays with `stride * len <= UNBOXED_MAX_BYTES` remain stack-inline; larger arrays are placed
/// behind a Perceus reference-counted heap allocation with an 8-byte-aligned total allocation size.
///
/// # Arguments
///
/// * `elem` - Concrete element type `T`.
/// * `len` - Fixed compile-time element count `N`.
///
/// # Returns
///
/// An [`ArrayLayout`] describing element stride, total payload size, boxing flag, and (when boxed)
/// heap header padding and `mimalloc` allocation size.
pub fn compute_array_layout(elem: &HirType, len: usize) -> ArrayLayout {
    let (elem_size, elem_align) = mem_layout(elem);
    let elem_align = elem_align.max(1);
    let stride = align_up(elem_size, elem_align);
    let payload_size = stride * len;
    let is_boxed = payload_size > UNBOXED_MAX_BYTES;
    if is_boxed {
        // Align `data[0]` after the 8-byte header in case elements require >8-byte alignment (e.g. `i128`).
        let payload_offset = align_up(HEAP_HEADER_BYTES, elem_align);
        let alloc_size = align_up(payload_offset + payload_size, 8);
        ArrayLayout {
            elem_size,
            elem_align,
            stride,
            len,
            payload_size,
            is_boxed: true,
            payload_offset,
            alloc_size,
        }
    } else {
        ArrayLayout {
            elem_size,
            elem_align,
            stride,
            len,
            payload_size,
            is_boxed: false,
            payload_offset: 0,
            alloc_size: 0,
        }
    }
}

/// Returns the inline `(size, align)` pair in bytes for any concrete [`HirType`] on the 64-bit target.
///
/// Boxed aggregates and heap-backed handles report the size and alignment of their pointer handle
/// (`(8, 8)`), fat pointers (`Dyn`, `Fn`) report `(16, 8)`, and zero-sized types (`Unit`, `Never`,
/// `RangeKind::Full`) report `(0, 1)`. Nullable types whose inner type supports the `0x0` null
/// niche keep the inner layout unchanged; otherwise they prepend a 1-byte presence tag.
///
/// Because [`HirType::Nominal`] stores its precomputed `(size, align)` inline in
/// [`crate::HirNominalRef`], this function never traverses `type_defs` and cannot recurse infinitely
/// on cyclic nominal types.
///
/// # Arguments
///
/// * `ty` - Concrete HIR type to measure.
///
/// # Returns
///
/// A `(size, align)` tuple representing the type's inline byte size and alignment requirement.
pub fn mem_layout(ty: &HirType) -> (usize, usize) {
    match ty {
        HirType::Int(k) => {
            let sz = (k.bit_width() / 8) as usize;
            (sz, sz)
        }
        HirType::Float(FloatKind::F32) => (4, 4),
        HirType::Float(FloatKind::F64) => (8, 8),
        HirType::Bool => (1, 1),
        HirType::RawPtr(_) => (8, 8),
        HirType::Char => (4, 4),
        HirType::Handle(..) => (8, 8),
        HirType::Weak(target) => mem_layout(target),
        HirType::Str | HirType::Vec(_) | HirType::Map(_, _) | HirType::RawVal(_) => (8, 8),
        HirType::Dyn(_) | HirType::Fn { .. } => (16, 8),
        HirType::Bytes => (24, 8),
        HirType::RcStats => (48, 8),
        HirType::Unit | HirType::Never => (0, 1),
        HirType::Nominal(n) => (n.size as usize, n.align as usize),
        HirType::Nullable(inner) => {
            let (isz, ialign) = mem_layout(inner);
            if inner.uses_null_niche() {
                (isz, ialign)
            } else {
                // Tag byte at offset 0 followed by the aligned inner value.
                let val_off = align_up(1, ialign);
                let sz = align_up(val_off + isz, ialign);
                (sz, ialign.max(1))
            }
        }
        HirType::Range(kind, elem) => {
            let (esz, ealign) = elem.as_deref().map(mem_layout).unwrap_or((0, 1));
            match kind {
                RangeKind::Full => (0, 1),
                RangeKind::From | RangeKind::To | RangeKind::ToInclusive => (esz, ealign),
                RangeKind::HalfOpen | RangeKind::Inclusive => (esz * 2, ealign),
            }
        }
        HirType::CheckedOverflow(inner) => {
            let (isz, ialign) = mem_layout(inner);
            let off = align_up(1, ialign);
            (align_up(off + isz, ialign), ialign.max(1))
        }
        HirType::Record(fields) => {
            // `BTreeMap::values()` iterates in deterministic lexicographical field-name order.
            let tys: Vec<HirType> = fields.values().cloned().collect();
            let layout = compute_composite_layout(&tys, false);
            if layout.is_boxed {
                (8, 8)
            } else {
                (layout.payload_size, layout.payload_align)
            }
        }
        HirType::Tuple(elems) => {
            let layout = compute_composite_layout(elems, false);
            if layout.is_boxed {
                (8, 8)
            } else {
                (layout.payload_size, layout.payload_align)
            }
        }
        HirType::Array(elem, len) => {
            let (esz, ealign) = mem_layout(elem);
            let stride = align_up(esz, ealign);
            let total = stride * (*len);
            if total > UNBOXED_MAX_BYTES {
                (8, 8)
            } else {
                (total, ealign.max(1))
            }
        }
        HirType::Variant(arms) => {
            let vl = compute_variant_layout(arms, false);
            if vl.is_boxed {
                (8, 8)
            } else {
                (vl.unboxed_size, vl.unboxed_align)
            }
        }
    }
}

/// Computes field offsets and boxed-vs-unboxed classification for a record or tuple.
///
/// # Arguments
///
/// * `fields` - Ordered slice of concrete field types. For structural records, callers must supply
///   fields in sorted key order to match [`record_field_layouts`] and [`mem_layout`].
/// * `force_boxed` - When `true`, forces heap boxing regardless of payload size (used for
///   recursive nominal types).
///
/// # Returns
///
/// A [`CompositeLayout`] containing per-field byte offsets, payload metrics, and optional heap
/// allocation sizing.
pub fn compute_composite_layout(fields: &[HirType], force_boxed: bool) -> CompositeLayout {
    composite(fields.iter().map(mem_layout), force_boxed)
}

/// Computes raw inline C-ABI `(size, align)` for a field inside a `repr_c` record.
///
/// Unlike [`mem_layout`], a C struct field never embeds a Perceus RC header or boxing indirection
/// for nested non-recursive `repr_c` nominal records or fixed-size arrays of them.
fn inline_layout(ty: &HirType, defs: &[HirTypeDef]) -> (usize, usize) {
    match ty {
        HirType::Array(v, n) => {
            let (size, align) = inline_layout(v, defs);
            (size * *n, align)
        }
        HirType::Nominal(n) => {
            let def = &defs[n.id.0 as usize];
            if def.repr_c
                && !def.is_recursive
                && let HirTypeDefKind::Record { fields } = &def.kind
            {
                let cl = composite(fields.iter().map(|f| inline_layout(&f.ty, defs)), false);
                return (cl.payload_size, cl.payload_align);
            }
            mem_layout(ty)
        }
        _ => mem_layout(ty),
    }
}

/// Shared C-style field packing routine backing [`compute_composite_layout`] and `repr_c` layout.
///
/// Aligns each field sequentially, tail-pads the payload to `max_align`, and wraps it with
/// [`HEAP_HEADER_BYTES`] (rounded to an 8-byte total allocation size) when `force_boxed` is set or
/// `payload_size > UNBOXED_MAX_BYTES`.
fn composite(
    fields: impl ExactSizeIterator<Item = (usize, usize)>,
    force_boxed: bool,
) -> CompositeLayout {
    let mut offsets = Vec::with_capacity(fields.len());
    let mut cur = 0usize;
    let mut max_align = 1usize;
    for (sz, al) in fields {
        let al = al.max(1);
        cur = align_up(cur, al);
        offsets.push(cur);
        cur += sz;
        max_align = max_align.max(al);
    }
    let payload_size = align_up(cur, max_align);
    let is_boxed = force_boxed || payload_size > UNBOXED_MAX_BYTES;
    if is_boxed {
        let payload_offset = align_up(HEAP_HEADER_BYTES, max_align);
        let alloc_size = align_up(payload_offset + payload_size, 8);
        CompositeLayout {
            offsets,
            payload_size,
            payload_align: max_align,
            is_boxed: true,
            payload_offset,
            alloc_size,
        }
    } else {
        CompositeLayout {
            offsets,
            payload_size,
            payload_align: max_align,
            is_boxed: false,
            payload_offset: 0,
            alloc_size: 0,
        }
    }
}

/// Computes arm payload layouts and boxed-vs-unboxed classification for a variant or nominal ADT.
///
/// Each arm's payload fields are packed using standard aligned offsets starting at byte `0` of the
/// union payload area. Unboxed variants pad the tag-to-payload gap to at least 8 bytes so they map
/// directly to Cranelift `[I8, I64 * qwords]`; variants whose unboxed size exceeds
/// [`UNBOXED_MAX_BYTES`] (or with `force_boxed == true`) are heap-boxed as
/// `[ header: i64 | tag: u8 | pad | payload ]`.
///
/// # Arguments
///
/// * `arms` - Mapping from tag name to payload field types, iterated in sorted key order.
/// * `force_boxed` - When `true`, forces heap boxing regardless of size (used for recursive ADTs).
///
/// # Returns
///
/// A [`VariantLayout`] describing per-arm offsets, discriminant placement, boxing status, and
/// heap allocation sizing.
pub fn compute_variant_layout(
    arms: &BTreeMap<String, Vec<HirType>>,
    force_boxed: bool,
) -> VariantLayout {
    let mut arm_layouts = Vec::with_capacity(arms.len());
    let mut max_payload_size = 0usize;
    let mut max_payload_align = 1usize;

    for payloads in arms.values() {
        let mut offsets = Vec::with_capacity(payloads.len());
        let mut cur = 0usize;
        let mut arm_align = 1usize;
        for p in payloads {
            let (sz, al) = mem_layout(p);
            let al = al.max(1);
            cur = align_up(cur, al);
            offsets.push(cur);
            cur += sz;
            arm_align = arm_align.max(al);
        }
        let arm_size = align_up(cur, arm_align);
        max_payload_size = max_payload_size.max(arm_size);
        max_payload_align = max_payload_align.max(arm_align);
        arm_layouts.push((offsets, arm_size, arm_align));
    }

    // Match Sprint 2 unboxed variant alignment (`p_align.max(8)` so payload starts at offset 8
    // and maps 1:1 to Cranelift `[I8, I64 * qwords]`).
    let unboxed_align = max_payload_align.max(8);
    let tag_payload_offset = align_up(1, unboxed_align);
    let unboxed_size = align_up(tag_payload_offset + max_payload_size, unboxed_align);
    let is_boxed = force_boxed || unboxed_size > UNBOXED_MAX_BYTES;

    if is_boxed {
        let boxed_tag_offset = HEAP_HEADER_BYTES;
        let boxed_payload_offset = align_up(boxed_tag_offset + 1, max_payload_align.max(8));
        let alloc_size = align_up(boxed_payload_offset + max_payload_size, 8);
        VariantLayout {
            arm_layouts,
            max_payload_size,
            max_payload_align,
            tag_payload_offset,
            unboxed_size,
            unboxed_align,
            is_boxed: true,
            boxed_tag_offset,
            boxed_payload_offset,
            alloc_size,
        }
    } else {
        VariantLayout {
            arm_layouts,
            max_payload_size,
            max_payload_align,
            tag_payload_offset,
            unboxed_size,
            unboxed_align,
            is_boxed: false,
            boxed_tag_offset: 0,
            boxed_payload_offset: 0,
            alloc_size: 0,
        }
    }
}

/// Returns `true` if a concrete [`HirType`] is stored as a Perceus-boxed heap object
/// (`[ header: i64 | payload ]`) rather than inline on the stack/in registers.
///
/// Only nominal types (via their cached flag) and composite structural types (`Record`, `Tuple`,
/// `Array`, `Variant`) can be boxed by this module; primitives and built-in runtime handles return
/// `false`.
///
/// # Arguments
///
/// * `ty` - Concrete HIR type to classify.
///
/// # Returns
///
/// `true` when values of type `ty` use a Perceus-boxed composite heap allocation.
pub fn is_boxed_type(ty: &HirType) -> bool {
    match ty {
        HirType::Nominal(n) => n.is_boxed,
        HirType::Record(fields) => {
            let tys: Vec<HirType> = fields.values().cloned().collect();
            compute_composite_layout(&tys, false).is_boxed
        }
        HirType::Tuple(elems) => compute_composite_layout(elems, false).is_boxed,
        HirType::Array(elem, len) => {
            let (esz, ealign) = mem_layout(elem);
            align_up(esz, ealign) * (*len) > UNBOXED_MAX_BYTES
        }
        HirType::Variant(arms) => compute_variant_layout(arms, false).is_boxed,
        _ => false,
    }
}

/// Returns `true` if a concrete [`HirType`] directly owns or transitively contains Perceus
/// reference-counted heap allocations requiring retain/release tracking.
///
/// Boxed composites always return `true` because the outer box itself is RC-managed. Built-in
/// reference types (`Str`, `Bytes`, `Vec`, `Map`, `Handle`, `Weak`, `RawVal`, `Dyn`, `Fn`) also
/// return `true`, while zero-length arrays ignore the element type because no elements exist to
/// retain or drop.
///
/// # Arguments
///
/// * `ty` - Concrete HIR type to inspect.
///
/// # Returns
///
/// `true` if values of type `ty` require Perceus RC operations.
pub fn type_has_rc(ty: &HirType) -> bool {
    match ty {
        HirType::Str
        | HirType::Bytes
        | HirType::Vec(_)
        | HirType::Map(_, _)
        | HirType::Handle(..)
        | HirType::Weak(_)
        | HirType::RawVal(_)
        | HirType::Dyn(_)
        | HirType::Fn { .. } => true,
        HirType::Nominal(n) => n.has_rc,
        HirType::Nullable(inner) | HirType::CheckedOverflow(inner) => type_has_rc(inner),
        HirType::Range(_, Some(inner)) => type_has_rc(inner),
        HirType::Record(fields) => {
            is_boxed_type(ty) || fields.values().any(type_has_rc)
        }
        HirType::Tuple(elems) => is_boxed_type(ty) || elems.iter().any(type_has_rc),
        HirType::Array(elem, len) => is_boxed_type(ty) || (*len > 0 && type_has_rc(elem)),
        HirType::Variant(arms) => {
            is_boxed_type(ty) || arms.values().any(|ps| ps.iter().any(type_has_rc))
        }
        _ => false,
    }
}

/// Detects cyclic nominal types and computes finalized layouts for every [`HirTypeDef`] in place.
///
/// Runs in three phases:
/// 1. **Inline dependency graph**: records direct inline edges between nominal types while
///    ignoring heap-indirected containers (`Vec`, `Map`, `RawVal`, etc.) that already break
///    value-size cycles.
/// 2. **Cycle detection**: runs DFS from each type; any type reachable from itself in at least one
///    inline step is marked `is_recursive`, `is_boxed`, `has_rc`, and `uses_null_niche`, with
///    handle layout `(8, 8)`.
/// 3. **Fixed-point propagation**: iteratively recomputes `size`, `align`, `is_boxed`, `has_rc`,
///    `uses_null_niche`, `payload_offset`, `alloc_size`, and record field offsets (using
///    [`inline_layout`] for `repr_c` records) while patching embedded [`crate::HirNominalRef`]s
///    until convergence, followed by a final patch pass across `type_defs`.
///
/// Callers (such as `bf_hir::finalize_program_layouts`) must still invoke [`patch_type_refs`] on
/// types stored outside `type_defs` (function signatures, expressions, patterns, and rodata).
///
/// # Arguments
///
/// * `type_defs` - Mutable slice of all nominal type definitions indexed by `HirNominalId.0`.
pub fn finalize_nominal_layouts(type_defs: &mut [HirTypeDef]) {
    let n = type_defs.len();
    if n == 0 {
        return;
    }

    // 1. Build direct inline-containment adjacency graph between nominal types.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, def) in type_defs.iter().enumerate() {
        let mut deps = HashSet::new();
        match &def.kind {
            HirTypeDefKind::Record { fields } => {
                for f in fields {
                    collect_direct_nominal_deps(&f.ty, &mut deps);
                }
            }
            HirTypeDefKind::Adt { arms } => {
                for ps in arms.values() {
                    for p in ps {
                        collect_direct_nominal_deps(p, &mut deps);
                    }
                }
            }
            HirTypeDefKind::Newtype { inner } => {
                collect_direct_nominal_deps(inner, &mut deps);
            }
        }
        adj[idx] = deps.into_iter().collect();
    }

    // 2. Mark every nominal type that can reach itself in >= 1 inline step as `is_recursive`.
    for start in 0..n {
        let mut visited = vec![false; n];
        let mut stack = adj[start].clone();
        while let Some(curr) = stack.pop() {
            if curr == start {
                type_defs[start].is_recursive = true;
                break;
            }
            if !visited[curr] {
                visited[curr] = true;
                stack.extend_from_slice(&adj[curr]);
            }
        }
        if type_defs[start].is_recursive {
            type_defs[start].is_boxed = true;
            type_defs[start].has_rc = true;
            type_defs[start].uses_null_niche = true;
            type_defs[start].size = 8;
            type_defs[start].align = 8;
        }
    }

    // 3. Fixed-point propagation of `(size, align, is_boxed, has_rc, uses_null_niche)` across
    //    `type_defs` and patching embedded `HirNominalRef`s until convergence.
    let mut refs_map: HashMap<HirNominalId, crate::HirNominalRef> = HashMap::new();
    for def in type_defs.iter() {
        refs_map.insert(def.id, def.as_ref());
    }

    // Snapshot definitions only when at least one `repr_c` type exists so `inline_layout` can
    // inspect nested C record fields without conflicting with the mutable borrow below.
    let c_defs = if type_defs.iter().any(|d| d.repr_c) {
        type_defs.to_vec()
    } else {
        vec![]
    };
    // Bounded at `n + 4` iterations: acyclic propagation converges in at most `n` passes, with
    // headroom for coupled boxing/RC/niche updates before stopping early on `!changed`.
    for _iter in 0..(n + 4) {
        let mut changed = false;
        for def in type_defs.iter_mut() {
            patch_typedef_refs(def, &refs_map);
            let old = def.as_ref();
            let force_boxed = def.is_recursive;
            match &mut def.kind {
                HirTypeDefKind::Record { fields } => {
                    let tys: Vec<HirType> = fields.iter().map(|f| f.ty.clone()).collect();
                    let cl = if def.repr_c {
                        composite(tys.iter().map(|t| inline_layout(t, &c_defs)), force_boxed)
                    } else {
                        compute_composite_layout(&tys, force_boxed)
                    };
                    for (f, off) in fields.iter_mut().zip(cl.offsets.iter()) {
                        f.offset = *off as u32;
                    }
                    def.is_boxed = cl.is_boxed;
                    def.has_rc = cl.is_boxed || tys.iter().any(type_has_rc);
                    def.uses_null_niche = cl.is_boxed;
                    if cl.is_boxed {
                        def.size = 8;
                        def.align = 8;
                        def.payload_offset = cl.payload_offset as u32;
                        def.alloc_size = cl.alloc_size as u32;
                    } else {
                        def.size = cl.payload_size as u32;
                        def.align = cl.payload_align as u32;
                        def.payload_offset = 0;
                        def.alloc_size = 0;
                    }
                }
                HirTypeDefKind::Adt { arms } => {
                    let vl = compute_variant_layout(arms, force_boxed);
                    def.is_boxed = vl.is_boxed;
                    def.has_rc =
                        vl.is_boxed || arms.values().any(|ps| ps.iter().any(type_has_rc));
                    def.uses_null_niche = vl.is_boxed;
                    if vl.is_boxed {
                        def.size = 8;
                        def.align = 8;
                        def.payload_offset = vl.boxed_payload_offset as u32;
                        def.alloc_size = vl.alloc_size as u32;
                    } else {
                        def.size = vl.unboxed_size as u32;
                        def.align = vl.unboxed_align as u32;
                        def.payload_offset = vl.tag_payload_offset as u32;
                        def.alloc_size = 0;
                    }
                }
                HirTypeDefKind::Newtype { inner } => {
                    let (isz, ial) = mem_layout(inner);
                    let inner_rc = type_has_rc(inner);
                    if force_boxed {
                        let po = align_up(HEAP_HEADER_BYTES, ial.max(1));
                        let alloc = align_up(po + isz, 8);
                        def.is_boxed = true;
                        def.has_rc = true;
                        def.uses_null_niche = true;
                        def.size = 8;
                        def.align = 8;
                        def.payload_offset = po as u32;
                        def.alloc_size = alloc as u32;
                    } else {
                        def.is_boxed = false;
                        def.has_rc = inner_rc;
                        def.uses_null_niche = inner.uses_null_niche();
                        def.size = isz as u32;
                        def.align = ial as u32;
                        def.payload_offset = 0;
                        def.alloc_size = 0;
                    }
                }
            }
            let new = def.as_ref();
            if new != old {
                refs_map.insert(def.id, new);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Final patch pass so all embedded `HirNominalRef`s inside `type_defs` have exact converged values.
    for def in type_defs.iter_mut() {
        patch_typedef_refs(def, &refs_map);
    }
}

/// Collects indices of nominal types reachable by direct inline containment inside `ty`.
///
/// Only traverses value-embedding containers (`Nullable`, `CheckedOverflow`, `Array`, `Range`,
/// `Record`, `Tuple`, `Variant`). Pointer-indirected types (`Vec`, `Map`, `RawVal`, `Weak`,
/// `Handle`, `Fn`, `Dyn`) already break inline-size cycles and are intentionally skipped.
fn collect_direct_nominal_deps(ty: &HirType, out: &mut HashSet<usize>) {
    match ty {
        HirType::Nominal(n) => {
            out.insert(n.id.0 as usize);
        }
        HirType::Nullable(inner)
        | HirType::CheckedOverflow(inner)
        | HirType::Array(inner, _) => collect_direct_nominal_deps(inner, out),
        HirType::Range(_, Some(inner)) => collect_direct_nominal_deps(inner, out),
        HirType::Record(fields) => {
            for f in fields.values() {
                collect_direct_nominal_deps(f, out);
            }
        }
        HirType::Tuple(elems) => {
            for e in elems {
                collect_direct_nominal_deps(e, out);
            }
        }
        HirType::Variant(arms) => {
            for ps in arms.values() {
                for p in ps {
                    collect_direct_nominal_deps(p, out);
                }
            }
        }
        // `Vec`, `Map`, `RawVal`, etc. already break inline-size cycles with an explicit heap pointer.
        _ => {}
    }
}

/// Recursively refreshes every embedded [`crate::HirNominalRef`] inside `ty` from `refs_map`.
///
/// Traverses all compound type constructors—including pointer-indirected containers and function
/// signatures—so cached `(size, align, is_boxed, has_rc, uses_null_niche)` flags stay synchronized
/// with the finalized `type_defs` table.
///
/// # Arguments
///
/// * `ty` - Type tree to update in place.
/// * `refs_map` - Map from [`HirNominalId`] to its finalized [`crate::HirNominalRef`].
pub fn patch_type_refs(ty: &mut HirType, refs_map: &HashMap<HirNominalId, crate::HirNominalRef>) {
    match ty {
        HirType::Nominal(n) => {
            if let Some(updated) = refs_map.get(&n.id) {
                *n = *updated;
            }
        }
        HirType::Vec(e)
        | HirType::Weak(e)
        | HirType::RawVal(e)
        | HirType::Nullable(e)
        | HirType::CheckedOverflow(e)
        | HirType::Array(e, _) => patch_type_refs(e, refs_map),
        HirType::Handle(_, k, v) | HirType::Map(k, v) => {
            patch_type_refs(k, refs_map);
            patch_type_refs(v, refs_map);
        }
        HirType::Range(_, Some(e)) => patch_type_refs(e, refs_map),
        HirType::Record(fields) => {
            for v in fields.values_mut() {
                patch_type_refs(v, refs_map);
            }
        }
        HirType::Tuple(elems) => {
            for e in elems {
                patch_type_refs(e, refs_map);
            }
        }
        HirType::Variant(arms) => {
            for ps in arms.values_mut() {
                for p in ps {
                    patch_type_refs(p, refs_map);
                }
            }
        }
        HirType::Fn { params, ret } => {
            for p in params {
                patch_type_refs(p, refs_map);
            }
            patch_type_refs(ret, refs_map);
        }
        _ => {}
    }
}

/// Applies [`patch_type_refs`] to every field, arm payload, or inner type owned by `def`.
fn patch_typedef_refs(
    def: &mut HirTypeDef,
    refs_map: &HashMap<HirNominalId, crate::HirNominalRef>,
) {
    match &mut def.kind {
        HirTypeDefKind::Record { fields } => {
            for f in fields {
                patch_type_refs(&mut f.ty, refs_map);
            }
        }
        HirTypeDefKind::Adt { arms } => {
            for ps in arms.values_mut() {
                for p in ps {
                    patch_type_refs(p, refs_map);
                }
            }
        }
        HirTypeDefKind::Newtype { inner } => {
            patch_type_refs(inner, refs_map);
        }
    }
}

/// Converts a structural record's sorted fields into offset-annotated [`HirRecordField`] entries
/// alongside the record's overall [`CompositeLayout`].
///
/// Field ordering follows `BTreeMap`'s deterministic lexicographical key order so offsets match
/// [`mem_layout`] and [`is_boxed_type`] for the same record.
///
/// # Arguments
///
/// * `fields` - Structural record fields keyed by field name.
///
/// # Returns
///
/// A tuple `(record_fields, layout)` where each [`HirRecordField`] carries its byte offset within
/// the payload.
pub fn record_field_layouts(fields: &BTreeMap<String, HirType>) -> (Vec<HirRecordField>, CompositeLayout) {
    let tys: Vec<HirType> = fields.values().cloned().collect();
    let cl = compute_composite_layout(&tys, false);
    let items = fields
        .iter()
        .zip(cl.offsets.iter())
        .map(|((name, ty), &off)| HirRecordField {
            name: name.clone(),
            ty: ty.clone(),
            offset: off as u32,
        })
        .collect();
    (items, cl)
}
