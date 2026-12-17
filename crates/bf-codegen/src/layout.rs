//! Memory layout, Cranelift register representation, and stack-slot
//! marshaling between Cranelift SSA registers and `bf-rt` generic C-ABI pointers.

use bf_hir::layout::align_up;
use bf_hir::{FloatKind, IntKind, RangeKind};
use bf_ir::{IrType, IrTypeDef, IrTypeDefKind};
pub use bf_rt::arena::{composite_field_offsets, mem_layout, variant_payload_layout};
use cranelift_codegen::ir::{
    InstBuilder, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, Type, Value, types,
};
use cranelift_frontend::FunctionBuilder;
use std::collections::BTreeMap;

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

/// Number of `I64` payload register words carried by an unboxed `Variant` / `Adt` in Cranelift SSA.
pub fn variant_payload_qwords(arms: &BTreeMap<String, Vec<IrType>>) -> usize {
    let (max_sz, _) = variant_payload_layout(arms);
    max_sz.div_ceil(8)
}

/// Maps an `IrType` to its sequence of Cranelift SSA register types.
pub fn clif_types(ty: &IrType, type_defs: &[IrTypeDef], ptr_ty: Type) -> Vec<Type> {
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

/// Allocates a properly aligned stack slot for an `IrType`.
pub fn alloc_slot_for_type(fb: &mut FunctionBuilder, ty: &IrType) -> StackSlot {
    let (sz, align) = mem_layout(ty);
    let eff_sz = sz.max(8) as u32;
    let align_shift = align.max(8).trailing_zeros() as u8;
    fb.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        eff_sz,
        align_shift,
    ))
}

/// Stores Cranelift SSA registers for `ty` into `base_ptr + offset`.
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
            let (_, p_align) = variant_payload_layout(arms);
            let payload_off = align_up(1, p_align.max(8)) as i32;
            fb.ins().store(flags, vals[0], base_ptr, offset);
            for (i, &w) in vals[1..].iter().enumerate() {
                fb.ins()
                    .store(flags, w, base_ptr, offset + payload_off + (i as i32) * 8);
            }
        }
        IrType::Record(fields) => {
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

/// Loads Cranelift SSA registers for `ty` from `base_ptr + offset`.
pub fn load_val_from_mem(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    base_ptr: Value,
    offset: i32,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
) -> Vec<Value> {
    let flags = MemFlagsData::new();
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
