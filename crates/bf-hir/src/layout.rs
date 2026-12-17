//! Canonical hybrid memory layout computation shared across `bf-hir`, `bf-ir`, and `bf-codegen`.
//!
//! Enforces `LANGUAGE.md §8.2`:
//! - Scalars, small flat records, tuples, fixed arrays, and non-recursive variants with total
//!   payload size `<= 32` bytes are **unboxed** (stack/register values).
//! - Recursive nominal types and composites exceeding `32` bytes are **Perceus-boxed** on the
//!   heap (`[ header: i64 | payload... ]`, 8-byte pointer handle, `0x0` null-pointer niche).

use crate::{FloatKind, HirNominalId, HirRecordField, HirType, HirTypeDef, HirTypeDefKind, RangeKind};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Maximum unboxed inline byte size for flat records, tuples, arrays, and variants (`LANGUAGE.md §8.2`).
pub const UNBOXED_MAX_BYTES: usize = 32;

/// Perceus heap object header size (`header: i64`).
pub const HEAP_HEADER_BYTES: usize = 8;

#[inline]
pub const fn align_up(offset: usize, align: usize) -> usize {
    if align <= 1 {
        offset
    } else {
        (offset + align - 1) & !(align - 1)
    }
}

/// Computed layout for a sequence of fields (record or tuple).
#[derive(Debug, Clone)]
pub struct CompositeLayout {
    pub offsets: Vec<usize>,
    pub payload_size: usize,
    pub payload_align: usize,
    pub is_boxed: bool,
    /// When boxed, byte offset of payload start inside `[ header: i64 | pad | payload ]`.
    pub payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes.
    pub alloc_size: usize,
}

/// Computed layout for a variant / ADT (`tag: u8` + union of arm payloads).
#[derive(Debug, Clone)]
pub struct VariantLayout {
    /// Per-arm `(field_offsets, arm_size, arm_align)` in sorted tag order.
    pub arm_layouts: Vec<(Vec<usize>, usize, usize)>,
    pub max_payload_size: usize,
    pub max_payload_align: usize,
    /// Byte offset of payload from the start of the tag byte (`align_up(1, align)`).
    pub tag_payload_offset: usize,
    /// Unboxed size (`tag + pad + max_payload`, aligned).
    pub unboxed_size: usize,
    pub unboxed_align: usize,
    pub is_boxed: bool,
    /// When boxed, byte offset of `tag` inside `[ header: i64 | tag | pad | payload ]` (always 8).
    pub boxed_tag_offset: usize,
    /// When boxed, byte offset of payload inside heap allocation (`align_up(9, payload_align)`).
    pub boxed_payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes.
    pub alloc_size: usize,
}

/// Computed layout for a fixed-size array `[T; N]`.
#[derive(Debug, Clone)]
pub struct ArrayLayout {
    pub elem_size: usize,
    pub elem_align: usize,
    pub stride: usize,
    pub len: usize,
    pub payload_size: usize,
    pub is_boxed: bool,
    /// When boxed (`> 32`B), byte offset of `data[0]` inside `[ header: i64 | pad | data: T[N] ]`.
    pub payload_offset: usize,
    /// When boxed, total `mimalloc` allocation size in bytes.
    pub alloc_size: usize,
}

/// Computes layout for `[T; N]` (`<= 32`B stack-inline vs `> 32`B Perceus RC heap).
pub fn compute_array_layout(elem: &HirType, len: usize) -> ArrayLayout {
    let (elem_size, elem_align) = mem_layout(elem);
    let elem_align = elem_align.max(1);
    let stride = align_up(elem_size, elem_align);
    let payload_size = stride * len;
    let is_boxed = payload_size > UNBOXED_MAX_BYTES;
    if is_boxed {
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

/// Returns `(size, align)` of any concrete `HirType` in memory.
/// Because `HirType::Nominal` caches its computed `(size, align)`, this never recurses infinitely.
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
pub fn compute_composite_layout(fields: &[HirType], force_boxed: bool) -> CompositeLayout {
    composite(fields.iter().map(mem_layout), force_boxed)
}

// A C field never contains the RC header or indirection of a standalone value.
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

/// Returns true if a concrete `HirType` is Perceus-boxed (`[ header: i64 | payload ]`).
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

/// Returns true if a concrete `HirType` owns or transitively contains Perceus RC allocations.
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

/// Detects cyclic nominal types (ignoring heap-indirected edges like `Vec`/`Map`/`RawVal`)
/// and populates concrete layouts (`is_recursive`, `is_boxed`, `has_rc`, `uses_null_niche`,
/// `size`, `align`, `alloc_size`, `payload_offset`, field offsets) for all `HirTypeDef`s
/// in fixed-point order, then patches every `HirNominalRef` inside `type_defs`.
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

    let c_defs = if type_defs.iter().any(|d| d.repr_c) {
        type_defs.to_vec()
    } else {
        vec![]
    };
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
        // `Vec`, `Map`, `RawVal` already break inline-size cycles with an explicit heap pointer.
        _ => {}
    }
}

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

/// Convenience helper: converts a structural record's sorted fields into `(name, ty, offset)` tuples.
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
