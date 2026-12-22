//! Memory layout, Cranelift SSA register representation, and stack-slot
//! marshaling between Cranelift registers and `bf-rt` generic C-ABI pointers.
//!
//! This module bridges two representations of Blowfish [`IrType`] values:
//!
//! 1. **Canonical in-memory layout** (defined in `bf-hir::layout` and mirrored
//!    by `bf-rt::arena` and [`IrType::mem_layout`]): aligned structs, fixed-stride
//!    arrays, `tag: u8` + union payloads for variants, zero-byte ZSTs, `0x0`
//!    null-pointer niches for nullable references, and single-pointer handles
//!    for Perceus heap-boxed values (`[ header: i64 | payload... ]`).
//! 2. **Flattened Cranelift SSA register sequences** ([`clif_types`]): the exact
//!    list of Cranelift scalar/pointer [`Type`]s used for function parameters,
//!    return values, and SSA value bindings inside `crates/bf-codegen/src/lib.rs`
//!    and `crates/bf-codegen/src/foreign.rs`.
//!
//! # Target ABI Assumptions
//!
//! Multi-word runtime aggregates (`Dyn`, `Fn`, `Bytes`, `RcStats`,
//! `RcRawSnapshot`), `isize`/`usize`, and unboxed variant payload words assume
//! a 64-bit target where pointer-sized fields occupy 8-byte aligned slots.
//!
//! # Marshaling Helpers
//!
//! [`alloc_slot_for_type`], [`store_val_to_mem`], and [`load_val_from_mem`]
//! convert between flattened SSA value slices and canonical memory buffers when
//! crossing the `bf-rt` C ABI, lowering foreign function adapters, or spilling
//! unboxed variants and composites to stack slots.

use bf_hir::layout::align_up;
use bf_hir::{FloatKind, IntKind, RangeKind};
use bf_ir::{IrType, IrTypeDef, IrTypeDefKind};
/// Re-exported canonical layout helpers shared with `bf-rt` so codegen and the
/// runtime agree on field offsets, `(size, align)` pairs, and variant layouts.
pub use bf_rt::arena::{composite_field_offsets, mem_layout, variant_payload_layout};
use cranelift_codegen::ir::{
    InstBuilder, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, Type, Value, types,
};
use cranelift_frontend::FunctionBuilder;
use std::collections::BTreeMap;

/// Maps a concrete Blowfish integer kind to its Cranelift integer register type.
///
/// Cranelift does not distinguish signedness at the register-type level (signed
/// vs. unsigned semantics live on instructions), so matching signed/unsigned
/// widths map to the same [`Type`]. On the 64-bit target, `isize` and `usize`
/// lower to `I64`.
///
/// # Arguments
///
/// * `k` - Blowfish integer width and signedness kind.
///
/// # Returns
///
/// The corresponding Cranelift integer [`Type`] (`I8`, `I16`, `I32`, `I64`, or `I128`).
pub fn int_clif_type(k: IntKind) -> Type {
    match k {
        IntKind::I8 | IntKind::U8 => types::I8,
        IntKind::I16 | IntKind::U16 => types::I16,
        IntKind::I32 | IntKind::U32 => types::I32,
        IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => types::I64,
        IntKind::I128 | IntKind::U128 => types::I128,
    }
}

/// Returns the sorted arm map for a structural `Variant` or nominal `Adt`.
///
/// Arm discriminant tags (`tag_idx: u8`) are assigned by iteration order over
/// the returned [`BTreeMap`] (lexicographically sorted by arm name).
///
/// # Arguments
///
/// * `ty` - A structural [`IrType::Variant`] or a nominal [`IrType::Nominal`]
///   whose definition in `type_defs` is [`IrTypeDefKind::Adt`].
/// * `type_defs` - Module type definition table indexed by `NominalRef::id`.
///
/// # Returns
///
/// A reference to the arm-name-to-payload-types map defining the variant.
///
/// # Panics
///
/// Panics if `ty` is not a variant or nominal ADT, or if a nominal type ID is
/// out of bounds in `type_defs`.
pub fn variant_arms_of<'a>(
    ty: &'a IrType,
    type_defs: &'a [IrTypeDef],
) -> &'a BTreeMap<String, Vec<IrType>> {
    match ty {
        IrType::Variant(arms) => arms,
        IrType::Nominal(n) => match &type_defs[n.id.0 as usize].kind {
            IrTypeDefKind::Adt { arms } => arms,
            _ => unreachable!("expected nominal ADT, got {ty}"),
        },
        _ => unreachable!("expected Variant or nominal ADT, got {ty}"),
    }
}

/// Computes the byte offsets of each payload element inside arm `tag_idx`.
///
/// Returned offsets are relative to the start of the variant's payload region
/// (not including the leading `tag: u8` byte, alignment padding, or Perceus
/// heap header on boxed ADTs). Arm indices follow the sorted [`BTreeMap`]
/// iteration order.
///
/// # Arguments
///
/// * `arms` - Sorted variant arm map from [`variant_arms_of`].
/// * `tag_idx` - Zero-based discriminant index of the arm to inspect.
///
/// # Returns
///
/// Per-field byte offsets for the selected arm's payload tuple, or an empty
/// `Vec` if `tag_idx` does not correspond to an existing arm.
pub fn variant_arm_payload_offsets(
    arms: &BTreeMap<String, Vec<IrType>>,
    tag_idx: u8,
) -> Vec<usize> {
    if let Some((_, payloads)) = arms.iter().nth(tag_idx as usize) {
        composite_field_offsets(payloads).0
    } else {
        Vec::new()
    }
}

/// Returns the number of `I64` payload register words carried by an unboxed
/// `Variant` or nominal `Adt` in Cranelift SSA.
///
/// The word count covers the largest arm payload across `arms`, rounded up to
/// whole 8-byte words via `div_ceil(8)`. Zero-payload variants return `0`, so
/// only the `I8` discriminant tag is carried in SSA registers.
///
/// # Arguments
///
/// * `arms` - Sorted variant arm map from [`variant_arms_of`].
///
/// # Returns
///
/// Number of `types::I64` payload registers following the `types::I8` tag.
pub fn variant_payload_qwords(arms: &BTreeMap<String, Vec<IrType>>) -> usize {
    let (max_sz, _) = variant_payload_layout(arms);
    max_sz.div_ceil(8)
}

/// Maps an [`IrType`] to its flattened sequence of Cranelift SSA register types.
///
/// This defines the canonical register signature used across SSA value maps,
/// calls, returns, and the [`store_val_to_mem`] / [`load_val_from_mem`]
/// marshaling functions:
///
/// - **Boxed composites & recursive nominals** (`ty.is_boxed()`): `[ptr_ty]`.
/// - **Zero-sized types** (`Unit`, `Never`, `RangeKind::Full`): empty `Vec`.
/// - **Scalars & single-word handles**: one register (`Int`, `Float`, `Bool` as
///   `I8`, `Char` as `I32`, and pointer-sized handles/tokens as `ptr_ty`).
/// - **Multi-word runtime structs**: `Dyn`/`Fn` (`2 * ptr_ty`), `Bytes`
///   (`3 * ptr_ty`), `RcStats` (`6 * ptr_ty`), `RcRawSnapshot` (`7 * ptr_ty`).
/// - **Null-niche optionals** (`Nullable(inner)` where `inner.uses_null_niche()`):
///   reuse `inner`'s register layout without a discriminant byte; otherwise
///   prepend an `I8` presence tag.
/// - **`CheckedOverflow(inner)`**: prepend an `I8` overflow flag to `inner`.
/// - **`Weak(target)`**: shares the exact register layout of `target`.
/// - **`Range(kind, elem)`**: empty for `Full`, one copy of `elem` for
///   single-ended ranges, two copies for bounded ranges (`HalfOpen`/`Inclusive`).
/// - **Unboxed `Variant` / nominal `Adt`**: `[I8, I64; variant_payload_qwords]`.
/// - **Unboxed `Record`, `Tuple`, `Array`, and nominal `Record` / `Newtype`**:
///   recursively concatenated field/element registers (`Record` in `BTreeMap`
///   key order).
///
/// # Arguments
///
/// * `ty` - The IR type to lower to SSA register types.
/// * `type_defs` - Module type definition table for resolving nominal types.
/// * `ptr_ty` - Target pointer register type (typically `I64`).
///
/// # Returns
///
/// Ordered Cranelift register [`Type`]s representing one value of `ty`.
///
/// # Panics
///
/// Panics if `ty` references a nominal type ID that is out of bounds in `type_defs`.
pub fn clif_types(ty: &IrType, type_defs: &[IrTypeDef], ptr_ty: Type) -> Vec<Type> {
    // Check boxing before matching variants: heap-boxed composites (> 32 B) and
    // recursive nominal types are always passed as a single object pointer.
    if ty.is_boxed() {
        return vec![ptr_ty];
    }
    match ty {
        IrType::Int(k) => vec![int_clif_type(*k)],
        IrType::Float(FloatKind::F32) => vec![types::F32],
        IrType::Float(FloatKind::F64) => vec![types::F64],
        IrType::Bool => vec![types::I8],
        IrType::Char => vec![types::I32],
        IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::Handle(..)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_)
        | IrType::RawPtr(_)
        | IrType::ClosureEnv => vec![ptr_ty],
        IrType::Dyn(_) | IrType::Fn { .. } => vec![ptr_ty, ptr_ty],
        IrType::Weak(target) => clif_types(target, type_defs, ptr_ty),
        IrType::Bytes => vec![ptr_ty, ptr_ty, ptr_ty],
        IrType::RcStats => vec![ptr_ty; 6],
        IrType::RcRawSnapshot => vec![ptr_ty; 7],
        IrType::Unit | IrType::Never => Vec::new(),
        IrType::Nullable(inner) => {
            if inner.uses_null_niche() {
                clif_types(inner, type_defs, ptr_ty)
            } else {
                let mut v = vec![types::I8];
                v.extend(clif_types(inner, type_defs, ptr_ty));
                v
            }
        }
        IrType::Range(kind, elem) => {
            let inner = elem
                .as_deref()
                .map(|e| clif_types(e, type_defs, ptr_ty))
                .unwrap_or_default();
            match kind {
                RangeKind::Full => Vec::new(),
                RangeKind::From | RangeKind::To | RangeKind::ToInclusive => inner,
                RangeKind::HalfOpen | RangeKind::Inclusive => {
                    let mut v = inner.clone();
                    v.extend(inner);
                    v
                }
            }
        }
        IrType::CheckedOverflow(inner) => {
            let mut v = vec![types::I8];
            v.extend(clif_types(inner, type_defs, ptr_ty));
            v
        }
        IrType::Variant(arms) => {
            // Cranelift SSA has no untagged union type, so unboxed variants carry
            // raw payload bytes as uniform I64 qwords behind the I8 tag.
            let qwords = variant_payload_qwords(arms);
            let mut v = Vec::with_capacity(1 + qwords);
            v.push(types::I8);
            for _ in 0..qwords {
                v.push(types::I64);
            }
            v
        }
        IrType::Record(fields) => fields
            .values()
            .flat_map(|ft| clif_types(ft, type_defs, ptr_ty))
            .collect(),
        IrType::Tuple(elems) => elems
            .iter()
            .flat_map(|et| clif_types(et, type_defs, ptr_ty))
            .collect(),
        IrType::Array(elem, len) => {
            let one = clif_types(elem, type_defs, ptr_ty);
            let mut v = Vec::with_capacity(one.len() * (*len));
            for _ in 0..*len {
                v.extend_from_slice(&one);
            }
            v
        }
        IrType::Nominal(n) => {
            let def = &type_defs[n.id.0 as usize];
            match &def.kind {
                IrTypeDefKind::Record { fields } => fields
                    .iter()
                    .flat_map(|f| clif_types(&f.ty, type_defs, ptr_ty))
                    .collect(),
                IrTypeDefKind::Adt { arms } => {
                    let qwords = variant_payload_qwords(arms);
                    let mut v = Vec::with_capacity(1 + qwords);
                    v.push(types::I8);
                    for _ in 0..qwords {
                        v.push(types::I64);
                    }
                    v
                }
                IrTypeDefKind::Newtype { inner } => clif_types(inner, type_defs, ptr_ty),
            }
        }
    }
}

/// Allocates an explicit, properly aligned Cranelift stack slot capable of
/// holding a value of type `ty` in its canonical memory layout.
///
/// Both byte size and alignment are floored to at least 8 bytes so that ZSTs
/// (`Unit`, `Never`) and sub-word scalars still yield valid, 8-byte-aligned
/// addresses suitable for `bf-rt` C-ABI pointers and qword accesses.
///
/// # Arguments
///
/// * `fb` - Active Cranelift [`FunctionBuilder`] owning the stack frame.
/// * `ty` - The IR type whose canonical memory layout sizes the slot.
///
/// # Returns
///
/// The newly created [`StackSlot`] handle (`StackSlotKind::ExplicitSlot`).
pub fn alloc_slot_for_type(fb: &mut FunctionBuilder, ty: &IrType) -> StackSlot {
    let (sz, align) = mem_layout(ty);
    let eff_sz = sz.max(8) as u32;
    // Cranelift encodes stack-slot alignment as log2(bytes); mem_layout alignments
    // are always powers of two, and flooring at 8 guarantees shift >= 3.
    let align_shift = align.max(8).trailing_zeros() as u8;
    fb.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        eff_sz,
        align_shift,
    ))
}

/// Stores a flattened slice of Cranelift SSA registers representing `ty` into
/// canonical memory at `base_ptr + offset`.
///
/// This is the exact inverse of [`load_val_from_mem`]. The register order and
/// length of `vals` must match [`clif_types`]`(ty, type_defs, ptr_ty)`.
///
/// Field, element, and variant offsets follow [`mem_layout`],
/// [`composite_field_offsets`], [`variant_payload_layout`], and precomputed
/// nominal `IrRecordField::offset` values so the stored bytes match what
/// `bf-rt` and foreign C/Rust code expect. Zero-sized types (`Unit`, `Never`,
/// `RangeKind::Full`) emit no store instructions.
///
/// # Arguments
///
/// * `fb` - Active Cranelift [`FunctionBuilder`] to emit store instructions into.
/// * `ty` - The IR type describing both `vals` and the destination memory layout.
/// * `vals` - Flattened SSA [`Value`]s ordered according to [`clif_types`].
/// * `base_ptr` - Base memory address (e.g. a stack-slot or heap pointer).
/// * `offset` - Signed byte offset from `base_ptr` where `ty` begins.
/// * `type_defs` - Module type definition table for resolving nominal types.
/// * `ptr_ty` - Target pointer register type.
///
/// # Panics
///
/// Panics if `vals` contains fewer elements than [`clif_types`] requires for
/// `ty`, or if a nominal type ID is out of bounds in `type_defs`.
pub fn store_val_to_mem(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    vals: &[Value],
    base_ptr: Value,
    offset: i32,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
) {
    let flags = MemFlagsData::new();
    // Heap-boxed values are represented inline by their object pointer only;
    // the pointed-to payload already resides in the Perceus allocation.
    if ty.is_boxed() {
        fb.ins().store(flags, vals[0], base_ptr, offset);
        return;
    }
    match ty {
        IrType::Unit | IrType::Never => {}
        IrType::Int(_)
        | IrType::Float(_)
        | IrType::Bool
        | IrType::Char
        | IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::Handle(..)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_)
        | IrType::RawPtr(_)
        | IrType::ClosureEnv => {
            fb.ins().store(flags, vals[0], base_ptr, offset);
        }
        // Multi-word runtime aggregates use fixed 8-byte pointer strides matching
        // IrType::mem_layout on the 64-bit target.
        IrType::Dyn(_) | IrType::Fn { .. } => {
            fb.ins().store(flags, vals[0], base_ptr, offset);
            fb.ins().store(flags, vals[1], base_ptr, offset + 8);
        }
        IrType::Weak(target) => {
            store_val_to_mem(fb, target, vals, base_ptr, offset, type_defs, ptr_ty)
        }
        IrType::Bytes => {
            fb.ins().store(flags, vals[0], base_ptr, offset);
            fb.ins().store(flags, vals[1], base_ptr, offset + 8);
            fb.ins().store(flags, vals[2], base_ptr, offset + 16);
        }
        IrType::RcStats | IrType::RcRawSnapshot => {
            for (i, &v) in vals.iter().enumerate() {
                fb.ins().store(flags, v, base_ptr, offset + (i as i32) * 8);
            }
        }
        IrType::Nullable(inner) => {
            if inner.uses_null_niche() {
                store_val_to_mem(fb, inner, vals, base_ptr, offset, type_defs, ptr_ty);
            } else {
                // Non-niche optionals place an I8 tag at +0 and align the inner payload.
                let (_, ialign) = mem_layout(inner);
                let val_off = align_up(1, ialign.max(1)) as i32;
                fb.ins().store(flags, vals[0], base_ptr, offset);
                store_val_to_mem(
                    fb,
                    inner,
                    &vals[1..],
                    base_ptr,
                    offset + val_off,
                    type_defs,
                    ptr_ty,
                );
            }
        }
        IrType::Range(kind, elem) => {
            if let Some(et) = elem {
                let (esz, _) = mem_layout(et);
                match kind {
                    RangeKind::Full => {}
                    RangeKind::From | RangeKind::To | RangeKind::ToInclusive => {
                        store_val_to_mem(fb, et, vals, base_ptr, offset, type_defs, ptr_ty);
                    }
                    RangeKind::HalfOpen | RangeKind::Inclusive => {
                        // Matches IrType::mem_layout, which stores the second bound at +esz.
                        let half = vals.len() / 2;
                        store_val_to_mem(
                            fb,
                            et,
                            &vals[..half],
                            base_ptr,
                            offset,
                            type_defs,
                            ptr_ty,
                        );
                        store_val_to_mem(
                            fb,
                            et,
                            &vals[half..],
                            base_ptr,
                            offset + esz as i32,
                            type_defs,
                            ptr_ty,
                        );
                    }
                }
            }
        }
        IrType::CheckedOverflow(inner) => {
            let (_, ialign) = mem_layout(inner);
            let val_off = align_up(1, ialign.max(1)) as i32;
            fb.ins().store(flags, vals[0], base_ptr, offset);
            store_val_to_mem(
                fb,
                inner,
                &vals[1..],
                base_ptr,
                offset + val_off,
                type_defs,
                ptr_ty,
            );
        }
        IrType::Variant(arms) => {
            // Align payload to at least 8 bytes to match IrType::variant_unboxed_metrics
            // so the raw I64 qword stores remain naturally aligned.
            let (_, p_align) = variant_payload_layout(arms);
            let payload_off = align_up(1, p_align.max(8)) as i32;
            fb.ins().store(flags, vals[0], base_ptr, offset);
            for (i, &w) in vals[1..].iter().enumerate() {
                fb.ins()
                    .store(flags, w, base_ptr, offset + payload_off + (i as i32) * 8);
            }
        }
        IrType::Record(fields) => {
            // BTreeMap iteration order matches both composite_field_offsets and clif_types.
            let ftys: Vec<IrType> = fields.values().cloned().collect();
            let (offsets, _, _) = composite_field_offsets(&ftys);
            let mut cursor = 0usize;
            for (ft, foff) in ftys.iter().zip(offsets) {
                let cnt = clif_types(ft, type_defs, ptr_ty).len();
                store_val_to_mem(
                    fb,
                    ft,
                    &vals[cursor..cursor + cnt],
                    base_ptr,
                    offset + foff as i32,
                    type_defs,
                    ptr_ty,
                );
                cursor += cnt;
            }
        }
        IrType::Tuple(elems) => {
            let (offsets, _, _) = composite_field_offsets(elems);
            let mut cursor = 0usize;
            for (et, eoff) in elems.iter().zip(offsets) {
                let cnt = clif_types(et, type_defs, ptr_ty).len();
                store_val_to_mem(
                    fb,
                    et,
                    &vals[cursor..cursor + cnt],
                    base_ptr,
                    offset + eoff as i32,
                    type_defs,
                    ptr_ty,
                );
                cursor += cnt;
            }
        }
        IrType::Array(elem, len) => {
            let (esz, eal) = mem_layout(elem);
            let stride = align_up(esz, eal.max(1));
            let cnt = clif_types(elem, type_defs, ptr_ty).len();
            for i in 0..*len {
                store_val_to_mem(
                    fb,
                    elem,
                    &vals[i * cnt..(i + 1) * cnt],
                    base_ptr,
                    offset + (i * stride) as i32,
                    type_defs,
                    ptr_ty,
                );
            }
        }
        IrType::Nominal(n) => {
            let def = &type_defs[n.id.0 as usize];
            match &def.kind {
                IrTypeDefKind::Record { fields } => {
                    // Use precomputed field offsets finalized during HIR/IR layout lowering.
                    let mut cursor = 0usize;
                    for f in fields {
                        let cnt = clif_types(&f.ty, type_defs, ptr_ty).len();
                        store_val_to_mem(
                            fb,
                            &f.ty,
                            &vals[cursor..cursor + cnt],
                            base_ptr,
                            offset + f.offset as i32,
                            type_defs,
                            ptr_ty,
                        );
                        cursor += cnt;
                    }
                }
                IrTypeDefKind::Adt { arms } => {
                    let (_, p_align) = variant_payload_layout(arms);
                    let payload_off = align_up(1, p_align.max(8)) as i32;
                    fb.ins().store(flags, vals[0], base_ptr, offset);
                    for (i, &w) in vals[1..].iter().enumerate() {
                        fb.ins().store(
                            flags,
                            w,
                            base_ptr,
                            offset + payload_off + (i as i32) * 8,
                        );
                    }
                }
                IrTypeDefKind::Newtype { inner } => {
                    store_val_to_mem(fb, inner, vals, base_ptr, offset, type_defs, ptr_ty);
                }
            }
        }
    }
}

/// Loads a value of type `ty` from canonical memory at `base_ptr + offset` into
/// its flattened Cranelift SSA register sequence.
///
/// This is the exact inverse of [`store_val_to_mem`]. The returned `Vec<Value>`
/// matches the register types and order produced by
/// [`clif_types`]`(ty, type_defs, ptr_ty)`. Zero-sized types (`Unit`, `Never`,
/// `RangeKind::Full`) emit no loads and return an empty `Vec`.
///
/// # Arguments
///
/// * `fb` - Active Cranelift [`FunctionBuilder`] to emit load instructions into.
/// * `ty` - The IR type describing the memory layout and resulting SSA types.
/// * `base_ptr` - Base memory address (e.g. a stack-slot or heap pointer).
/// * `offset` - Signed byte offset from `base_ptr` where `ty` begins.
/// * `type_defs` - Module type definition table for resolving nominal types.
/// * `ptr_ty` - Target pointer register type.
///
/// # Returns
///
/// Flattened SSA [`Value`]s loaded from memory in [`clif_types`] order.
///
/// # Panics
///
/// Panics if a nominal type ID is out of bounds in `type_defs`.
pub fn load_val_from_mem(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    base_ptr: Value,
    offset: i32,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
) -> Vec<Value> {
    let flags = MemFlagsData::new();
    // Heap-boxed values only load their object pointer; payload fields are read
    // separately through heap-pointer dereferences.
    if ty.is_boxed() {
        return vec![fb.ins().load(ptr_ty, flags, base_ptr, offset)];
    }
    match ty {
        IrType::Unit | IrType::Never => Vec::new(),
        IrType::Int(k) => vec![fb.ins().load(int_clif_type(*k), flags, base_ptr, offset)],
        IrType::Float(FloatKind::F32) => vec![fb.ins().load(types::F32, flags, base_ptr, offset)],
        IrType::Float(FloatKind::F64) => vec![fb.ins().load(types::F64, flags, base_ptr, offset)],
        IrType::Bool => vec![fb.ins().load(types::I8, flags, base_ptr, offset)],
        IrType::Char => vec![fb.ins().load(types::I32, flags, base_ptr, offset)],
        IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::Handle(..)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_)
        | IrType::RawPtr(_)
        | IrType::ClosureEnv => vec![fb.ins().load(ptr_ty, flags, base_ptr, offset)],
        IrType::Dyn(_) | IrType::Fn { .. } => vec![
            fb.ins().load(ptr_ty, flags, base_ptr, offset),
            fb.ins().load(ptr_ty, flags, base_ptr, offset + 8),
        ],
        IrType::Weak(target) => load_val_from_mem(fb, target, base_ptr, offset, type_defs, ptr_ty),
        IrType::Bytes => vec![
            fb.ins().load(ptr_ty, flags, base_ptr, offset),
            fb.ins().load(ptr_ty, flags, base_ptr, offset + 8),
            fb.ins().load(ptr_ty, flags, base_ptr, offset + 16),
        ],
        IrType::RcStats => (0..6)
            .map(|i| fb.ins().load(ptr_ty, flags, base_ptr, offset + i * 8))
            .collect(),
        IrType::RcRawSnapshot => (0..7)
            .map(|i| fb.ins().load(ptr_ty, flags, base_ptr, offset + i * 8))
            .collect(),
        IrType::Nullable(inner) => {
            if inner.uses_null_niche() {
                load_val_from_mem(fb, inner, base_ptr, offset, type_defs, ptr_ty)
            } else {
                let (_, ialign) = mem_layout(inner);
                let val_off = align_up(1, ialign.max(1)) as i32;
                let mut v = vec![fb.ins().load(types::I8, flags, base_ptr, offset)];
                v.extend(load_val_from_mem(
                    fb,
                    inner,
                    base_ptr,
                    offset + val_off,
                    type_defs,
                    ptr_ty,
                ));
                v
            }
        }
        IrType::Range(kind, elem) => {
            if let Some(et) = elem {
                let (esz, _) = mem_layout(et);
                match kind {
                    RangeKind::Full => Vec::new(),
                    RangeKind::From | RangeKind::To | RangeKind::ToInclusive => {
                        load_val_from_mem(fb, et, base_ptr, offset, type_defs, ptr_ty)
                    }
                    RangeKind::HalfOpen | RangeKind::Inclusive => {
                        let mut v =
                            load_val_from_mem(fb, et, base_ptr, offset, type_defs, ptr_ty);
                        v.extend(load_val_from_mem(
                            fb,
                            et,
                            base_ptr,
                            offset + esz as i32,
                            type_defs,
                            ptr_ty,
                        ));
                        v
                    }
                }
            } else {
                Vec::new()
            }
        }
        IrType::CheckedOverflow(inner) => {
            let (_, ialign) = mem_layout(inner);
            let val_off = align_up(1, ialign.max(1)) as i32;
            let mut v = vec![fb.ins().load(types::I8, flags, base_ptr, offset)];
            v.extend(load_val_from_mem(
                fb,
                inner,
                base_ptr,
                offset + val_off,
                type_defs,
                ptr_ty,
            ));
            v
        }
        IrType::Variant(arms) => {
            // Mirrors store_val_to_mem and IrType::variant_unboxed_metrics alignment.
            let (_, p_align) = variant_payload_layout(arms);
            let payload_off = align_up(1, p_align.max(8)) as i32;
            let qwords = variant_payload_qwords(arms);
            let mut v = Vec::with_capacity(1 + qwords);
            v.push(fb.ins().load(types::I8, flags, base_ptr, offset));
            for i in 0..qwords {
                v.push(fb.ins().load(
                    types::I64,
                    flags,
                    base_ptr,
                    offset + payload_off + (i as i32) * 8,
                ));
            }
            v
        }
        IrType::Record(fields) => {
            let ftys: Vec<IrType> = fields.values().cloned().collect();
            let (offsets, _, _) = composite_field_offsets(&ftys);
            let mut v = Vec::new();
            for (ft, foff) in ftys.iter().zip(offsets) {
                v.extend(load_val_from_mem(
                    fb,
                    ft,
                    base_ptr,
                    offset + foff as i32,
                    type_defs,
                    ptr_ty,
                ));
            }
            v
        }
        IrType::Tuple(elems) => {
            let (offsets, _, _) = composite_field_offsets(elems);
            let mut v = Vec::new();
            for (et, eoff) in elems.iter().zip(offsets) {
                v.extend(load_val_from_mem(
                    fb,
                    et,
                    base_ptr,
                    offset + eoff as i32,
                    type_defs,
                    ptr_ty,
                ));
            }
            v
        }
        IrType::Array(elem, len) => {
            let (esz, eal) = mem_layout(elem);
            let stride = align_up(esz, eal.max(1));
            let mut v = Vec::new();
            for i in 0..*len {
                v.extend(load_val_from_mem(
                    fb,
                    elem,
                    base_ptr,
                    offset + (i * stride) as i32,
                    type_defs,
                    ptr_ty,
                ));
            }
            v
        }
        IrType::Nominal(n) => {
            let def = &type_defs[n.id.0 as usize];
            match &def.kind {
                IrTypeDefKind::Record { fields } => {
                    let mut v = Vec::new();
                    for f in fields {
                        v.extend(load_val_from_mem(
                            fb,
                            &f.ty,
                            base_ptr,
                            offset + f.offset as i32,
                            type_defs,
                            ptr_ty,
                        ));
                    }
                    v
                }
                IrTypeDefKind::Adt { arms } => {
                    let (_, p_align) = variant_payload_layout(arms);
                    let payload_off = align_up(1, p_align.max(8)) as i32;
                    let qwords = variant_payload_qwords(arms);
                    let mut v = Vec::with_capacity(1 + qwords);
                    v.push(fb.ins().load(types::I8, flags, base_ptr, offset));
                    for i in 0..qwords {
                        v.push(fb.ins().load(
                            types::I64,
                            flags,
                            base_ptr,
                            offset + payload_off + (i as i32) * 8,
                        ));
                    }
                    v
                }
                IrTypeDefKind::Newtype { inner } => {
                    load_val_from_mem(fb, inner, base_ptr, offset, type_defs, ptr_ty)
                }
            }
        }
    }
}
