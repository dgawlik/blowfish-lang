//! Memory layout, Cranelift register representation, cycle-safe `TypeOpsArena`, and stack-slot
//! marshaling between Cranelift SSA registers and `bf-rt` generic C-ABI pointers.

use bf_hir::layout::{HEAP_HEADER_BYTES, align_up};
use bf_hir::{FloatKind, IntKind, RangeKind};
use bf_ir::{IrType, IrTypeDef, IrTypeDefKind};
use bf_rt::{
    ArrayOpsDesc, ClosureEnvOpsDesc, NewtypeOpsDesc, OPS_BOOL, OPS_BYTES, OPS_CHAR, OPS_F32,
    OPS_F64, OPS_I8, OPS_I16, OPS_I32, OPS_I64, OPS_I128, OPS_RC_STATS, OPS_STR, OPS_U8, OPS_U16,
    OPS_U32, OPS_U64, OPS_U128, OPS_UNIT, RecordFieldOps, RecordOpsDesc, TypeOps, VariantArmOps,
    VariantOpsDesc, VariantPayloadOps, make_array_ops, make_closure_env_ops, make_fn_ops,
    make_map_ops, make_newtype_ops, make_nullable_ops, make_rawval_ops, make_record_ops,
    make_variant_ops, make_vec_ops,
};
use cranelift_codegen::ir::{
    InstBuilder, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, Type, Value, types,
};
use cranelift_frontend::FunctionBuilder;
use std::collections::{BTreeMap, HashMap};
use std::ptr;

pub fn int_clif_type(k: IntKind) -> Type {
    match k {
        IntKind::I8 | IntKind::U8 => types::I8,
        IntKind::I16 | IntKind::U16 => types::I16,
        IntKind::I32 | IntKind::U32 => types::I32,
        IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => types::I64,
        IntKind::I128 | IntKind::U128 => types::I128,
    }
}

/// Returns `(size, align)` of an `IrType` in memory (matching `bf-rt`'s `TypeOps` layout 1:1).
pub fn mem_layout(ty: &IrType) -> (usize, usize) {
    ty.mem_layout()
}

/// Computes `(offsets, total_size, max_align)` for an ordered sequence of fields/payloads.
pub fn composite_field_offsets(fields: &[IrType]) -> (Vec<usize>, usize, usize) {
    let mut offsets = Vec::with_capacity(fields.len());
    let mut cur = 0usize;
    let mut max_align = 1usize;
    for f in fields {
        let (sz, al) = mem_layout(f);
        let al = al.max(1);
        cur = align_up(cur, al);
        offsets.push(cur);
        cur += sz;
        max_align = max_align.max(al);
    }
    (offsets, align_up(cur, max_align), max_align)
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

/// Computes `(max_payload_size, max_payload_align)` across all arms of a `Variant` or `Adt`.
pub fn variant_payload_layout(arms: &BTreeMap<String, Vec<IrType>>) -> (usize, usize) {
    let mut max_sz = 0usize;
    let mut max_align = 1usize;
    for payloads in arms.values() {
        let (_, arm_sz, arm_al) = composite_field_offsets(payloads);
        max_sz = max_sz.max(arm_sz);
        max_align = max_align.max(arm_al);
    }
    (max_sz, max_align)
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

/// Arena owning dynamically synthesized `TypeOps` descriptors for all composite/nominal `IrType`s
/// used during a JIT session. Supports cyclic recursive nominal types by pre-allocating a stable
/// `Box<TypeOps>` slot in `cache` before recursing into fields or ADT arm payloads.
#[derive(Default)]
pub struct TypeOpsArena {
    cache: HashMap<IrType, *const TypeOps>,
    owned_ops: Vec<Box<TypeOps>>,
    owned_variant_descs: Vec<Box<VariantOpsDesc>>,
    owned_variant_arms: Vec<Box<[VariantArmOps]>>,
    owned_variant_payloads: Vec<Box<[VariantPayloadOps]>>,
    owned_record_descs: Vec<Box<RecordOpsDesc>>,
    owned_record_fields: Vec<Box<[RecordFieldOps]>>,
    owned_array_descs: Vec<Box<ArrayOpsDesc>>,
    owned_newtype_descs: Vec<Box<NewtypeOpsDesc>>,
    owned_closure_env_descs: Vec<Box<ClosureEnvOpsDesc>>,
    owned_strings: Vec<Box<[u8]>>,
}

unsafe impl Send for TypeOpsArena {}
unsafe impl Sync for TypeOpsArena {}

impl TypeOpsArena {
    fn intern_bytes(&mut self, s: &str) -> (*const u8, usize) {
        if s.is_empty() {
            return (ptr::null(), 0);
        }
        let bytes: Box<[u8]> = s.as_bytes().to_vec().into_boxed_slice();
        let p = bytes.as_ptr();
        let len = bytes.len();
        self.owned_strings.push(bytes);
        (p, len)
    }

    fn alloc_placeholder(&mut self, ty: &IrType, def: &IrTypeDef) -> *mut TypeOps {
        // Populate exact `size`, `align`, and non-None placeholder `dup_fn`/`drop_fn` when
        // `def.has_rc` BEFORE recursing into fields/arms so wrappers like `make_nullable_ops`
        // (`Node?` inside `type Node = { next: Node? }`) compute the right layout and RC hooks!
        let mut boxed = Box::new(TypeOps {
            trace: bf_rt::Trace::Plain,
            size: def.size as usize,
            align: (def.align as usize).max(1),
            dup_fn: if def.has_rc { OPS_STR.dup_fn } else { None },
            drop_fn: if def.has_rc { OPS_STR.drop_fn } else { None },
            eq_fn: OPS_UNIT.eq_fn,
            hash_fn: OPS_UNIT.hash_fn,
            to_str_fn: OPS_UNIT.to_str_fn,
            inner_a: ptr::null(),
            inner_b: ptr::null(),
            extra: 0,
        });
        let raw_ptr: *mut TypeOps = &mut *boxed;
        self.owned_ops.push(boxed);
        self.cache.insert(ty.clone(), raw_ptr as *const TypeOps);
        raw_ptr
    }

    #[allow(clippy::too_many_arguments)]
    fn build_variant_ops_struct(
        &mut self,
        arms: &BTreeMap<String, Vec<IrType>>,
        size: usize,
        align: usize,
        has_rc: bool,
        is_boxed: bool,
        tag_offset: usize,
        payload_offset: usize,
        alloc_size: usize,
        type_name: &str,
        is_opaque: bool,
        type_defs: &[IrTypeDef],
    ) -> TypeOps {
        let mut arm_ops_vec = Vec::with_capacity(arms.len());
        for (name, payloads) in arms {
            let (name_ptr, name_len) = self.intern_bytes(name);
            let (p_offsets, _, _) = composite_field_offsets(payloads);
            let mut pf_vec = Vec::with_capacity(payloads.len());
            for (pty, poff) in payloads.iter().zip(p_offsets) {
                let pops = self.get_or_build(pty, type_defs);
                pf_vec.push(VariantPayloadOps {
                    offset: poff,
                    ops: pops,
                });
            }
            let (payloads_ptr, payloads_len) = if pf_vec.is_empty() {
                (ptr::null(), 0)
            } else {
                let slice: Box<[VariantPayloadOps]> = pf_vec.into_boxed_slice();
                let p = slice.as_ptr();
                let l = slice.len();
                self.owned_variant_payloads.push(slice);
                (p, l)
            };
            arm_ops_vec.push(VariantArmOps {
                name_ptr,
                name_len,
                payloads_ptr,
                payloads_len,
            });
        }
        let arms_slice: Box<[VariantArmOps]> = arm_ops_vec.into_boxed_slice();
        let arms_ptr = arms_slice.as_ptr();
        let arms_len = arms_slice.len();
        self.owned_variant_arms.push(arms_slice);
        let (type_name_ptr, type_name_len) = self.intern_bytes(type_name);
        let desc = Box::new(VariantOpsDesc {
            arms_ptr,
            arms_len,
            tag_offset,
            payload_offset,
            is_boxed,
            alloc_size,
            type_name_ptr,
            type_name_len,
            is_opaque,
        });
        let desc_ptr = &*desc as *const VariantOpsDesc;
        self.owned_variant_descs.push(desc);
        make_variant_ops(size, align, has_rc, desc_ptr)
    }

    /// Builds a `TypeOps` descriptor whose `drop_elem` drops all captured fields of a closure
    /// environment box and frees the env allocation (`BfClosureEnvHeader` + captures).
    pub fn build_closure_env_ops(
        &mut self,
        captures: &[IrType],
        type_defs: &[IrTypeDef],
    ) -> *const TypeOps {
        let (offsets, _, alloc_size) = bf_ir::compute_closure_env_layout(captures);
        let mut rf_vec = Vec::with_capacity(captures.len());
        for (cty, off) in captures.iter().zip(offsets.into_iter()) {
            let ops = self.get_or_build(cty, type_defs);
            rf_vec.push(RecordFieldOps {
                name_ptr: ptr::null(),
                name_len: 0,
                offset: off,
                ops,
            });
        }
        let (fields_ptr, fields_len) = if rf_vec.is_empty() {
            (ptr::null(), 0)
        } else {
            let slice = rf_vec.into_boxed_slice();
            let p = slice.as_ptr();
            let l = slice.len();
            self.owned_record_fields.push(slice);
            (p, l)
        };
        let desc = Box::new(ClosureEnvOpsDesc {
            alloc_size,
            fields_ptr,
            fields_len,
        });
        let desc_ptr = &*desc as *const ClosureEnvOpsDesc;
        self.owned_closure_env_descs.push(desc);
        self.alloc_ops(make_closure_env_ops(desc_ptr))
    }

    pub fn get_or_build(&mut self, ty: &IrType, type_defs: &[IrTypeDef]) -> *const TypeOps {
        if let Some(&ptr) = self.cache.get(ty) {
            return ptr;
        }
        let ptr: *const TypeOps = match ty {
            IrType::Int(IntKind::I8) => OPS_I8 as *const TypeOps,
            IrType::Int(IntKind::I16) => OPS_I16 as *const TypeOps,
            IrType::Int(IntKind::I32) => OPS_I32 as *const TypeOps,
            IrType::Int(IntKind::I64 | IntKind::Isize) => OPS_I64 as *const TypeOps,
            IrType::Int(IntKind::I128) => OPS_I128 as *const TypeOps,
            IrType::Int(IntKind::U8) => OPS_U8 as *const TypeOps,
            IrType::Int(IntKind::U16) => OPS_U16 as *const TypeOps,
            IrType::Int(IntKind::U32) => OPS_U32 as *const TypeOps,
            IrType::Int(IntKind::U64 | IntKind::Usize) | IrType::ClosureEnv => {
                OPS_U64 as *const TypeOps
            }
            IrType::Int(IntKind::U128) => OPS_U128 as *const TypeOps,
            IrType::Float(FloatKind::F32) => OPS_F32 as *const TypeOps,
            IrType::Float(FloatKind::F64) => OPS_F64 as *const TypeOps,
            IrType::Bool => OPS_BOOL as *const TypeOps,
            IrType::Char => OPS_CHAR as *const TypeOps,
            IrType::Str => &OPS_STR as *const TypeOps,
            IrType::Weak(target) => {
                let mut ops = bf_rt::make_weak_ops(target.mem_layout().0);
                ops.inner_a = self.get_or_build(target, type_defs);
                self.alloc_ops(ops)
            }
            IrType::Handle(kind, ..) => self.alloc_ops(bf_rt::handle_ops(match kind {
                bf_hir::HandleKind::Inbox => bf_rt::Trace::Inbox,
                bf_hir::HandleKind::Thread => bf_rt::Trace::Thread,
                bf_hir::HandleKind::Reply => bf_rt::Trace::Reply,
                _ => bf_rt::Trace::Exclusive,
            })),
            IrType::Bytes => &OPS_BYTES as *const TypeOps,
            IrType::Dyn(_) => self.alloc_ops(bf_rt::make_dyn_ops()),
            IrType::Fn { .. } => self.alloc_ops(make_fn_ops()),
            IrType::RcStats => &OPS_RC_STATS as *const TypeOps,
            IrType::Unit | IrType::Never | IrType::Range(RangeKind::Full, _) => {
                &OPS_UNIT as *const TypeOps
            }
            IrType::Vec(elem) => {
                let inner = self.get_or_build(elem, type_defs);
                self.alloc_ops(make_vec_ops(inner))
            }
            IrType::Map(k, v) => {
                let k_ops = self.get_or_build(k, type_defs);
                let v_ops = self.get_or_build(v, type_defs);
                self.alloc_ops(make_map_ops(k_ops, v_ops))
            }
            IrType::RawVal(elem) => {
                let inner = self.get_or_build(elem, type_defs);
                self.alloc_ops(make_rawval_ops(inner))
            }
            IrType::Nullable(inner) => {
                let inner_ops = self.get_or_build(inner, type_defs);
                // Both descriptors are stable allocations in this JIT's TypeOps arena.
                self.alloc_ops(unsafe { make_nullable_ops(inner_ops, inner.uses_null_niche()) })
            }
            IrType::CheckedOverflow(inner) => {
                let mut arms = BTreeMap::new();
                arms.insert("Ok".to_string(), vec![(**inner).clone()]);
                arms.insert("Overflow".to_string(), Vec::new());
                return self.get_or_build(&IrType::Variant(arms), type_defs);
            }
            IrType::Variant(arms) => {
                let (sz, align) = mem_layout(ty);
                let is_boxed = ty.is_boxed();
                let (tag_off, payload_off, alloc_sz) = if is_boxed {
                    let (po, asz) = ty.boxed_alloc_metrics(type_defs);
                    (HEAP_HEADER_BYTES, po, asz)
                } else {
                    let (_, p_align) = variant_payload_layout(arms);
                    (0, align_up(1, p_align.max(8)), 0)
                };
                let built = self.build_variant_ops_struct(
                    arms,
                    sz,
                    align,
                    ty.is_rc(),
                    is_boxed,
                    tag_off,
                    payload_off,
                    alloc_sz,
                    "",
                    false,
                    type_defs,
                );
                self.alloc_ops(built)
            }
            IrType::Record(fields) => {
                let (sz, align) = mem_layout(ty);
                let is_boxed = ty.is_boxed();
                let (payload_offset, alloc_size) = if is_boxed {
                    ty.boxed_alloc_metrics(type_defs)
                } else {
                    (0, 0)
                };
                let ftys: Vec<IrType> = fields.values().cloned().collect();
                let (offsets, _, _) = composite_field_offsets(&ftys);
                let mut rf_vec = Vec::with_capacity(fields.len());
                for ((fname, fty), foff) in fields.iter().zip(offsets) {
                    let (name_ptr, name_len) = self.intern_bytes(fname);
                    let fops = self.get_or_build(fty, type_defs);
                    rf_vec.push(RecordFieldOps {
                        name_ptr,
                        name_len,
                        offset: foff,
                        ops: fops,
                    });
                }
                let (fields_ptr, fields_len) = if rf_vec.is_empty() {
                    (ptr::null(), 0)
                } else {
                    let slice = rf_vec.into_boxed_slice();
                    let p = slice.as_ptr();
                    let l = slice.len();
                    self.owned_record_fields.push(slice);
                    (p, l)
                };
                let desc = Box::new(RecordOpsDesc {
                    fields_ptr,
                    fields_len,
                    type_name_ptr: ptr::null(),
                    type_name_len: 0,
                    is_tuple: false,
                    is_opaque: false,
                    is_boxed,
                    payload_offset,
                    alloc_size,
                });
                let desc_ptr = &*desc as *const RecordOpsDesc;
                self.owned_record_descs.push(desc);
                self.alloc_ops(make_record_ops(sz, align, ty.is_rc(), desc_ptr))
            }
            IrType::Tuple(elems) => {
                let (sz, align) = mem_layout(ty);
                let is_boxed = ty.is_boxed();
                let (payload_offset, alloc_size) = if is_boxed {
                    ty.boxed_alloc_metrics(type_defs)
                } else {
                    (0, 0)
                };
                let (offsets, _, _) = composite_field_offsets(elems);
                let mut rf_vec = Vec::with_capacity(elems.len());
                for (ety, eoff) in elems.iter().zip(offsets) {
                    let eops = self.get_or_build(ety, type_defs);
                    rf_vec.push(RecordFieldOps {
                        name_ptr: ptr::null(),
                        name_len: 0,
                        offset: eoff,
                        ops: eops,
                    });
                }
                let (fields_ptr, fields_len) = if rf_vec.is_empty() {
                    (ptr::null(), 0)
                } else {
                    let slice = rf_vec.into_boxed_slice();
                    let p = slice.as_ptr();
                    let l = slice.len();
                    self.owned_record_fields.push(slice);
                    (p, l)
                };
                let desc = Box::new(RecordOpsDesc {
                    fields_ptr,
                    fields_len,
                    type_name_ptr: ptr::null(),
                    type_name_len: 0,
                    is_tuple: true,
                    is_opaque: false,
                    is_boxed,
                    payload_offset,
                    alloc_size,
                });
                let desc_ptr = &*desc as *const RecordOpsDesc;
                self.owned_record_descs.push(desc);
                self.alloc_ops(make_record_ops(sz, align, ty.is_rc(), desc_ptr))
            }
            IrType::Array(elem, len) => {
                let (sz, align) = mem_layout(ty);
                let is_boxed = ty.is_boxed();
                let (esz, eal) = mem_layout(elem);
                let stride = align_up(esz, eal.max(1));
                let (payload_offset, alloc_size) = if is_boxed {
                    ty.boxed_alloc_metrics(type_defs)
                } else {
                    (0, 0)
                };
                let elem_ops = self.get_or_build(elem, type_defs);
                let desc = Box::new(ArrayOpsDesc {
                    elem_ops,
                    len: *len,
                    stride,
                    is_boxed,
                    payload_offset,
                    alloc_size,
                });
                let desc_ptr = &*desc as *const ArrayOpsDesc;
                self.owned_array_descs.push(desc);
                self.alloc_ops(make_array_ops(sz, align, ty.is_rc(), desc_ptr))
            }
            IrType::Nominal(n) => {
                // Pre-allocate and cache the stable `Box<TypeOps>` slot BEFORE recursing into
                // fields/arms so cyclic recursive types (`List`, `Tree`, `Node`) terminate cleanly!
                let def = &type_defs[n.id.0 as usize];
                let slot_ptr = self.alloc_placeholder(ty, def);
                let display_name = if def.is_opaque {
                    format!("<{}::{}>", def.module, def.name)
                } else {
                    def.name.clone()
                };
                let final_ops = match &def.kind {
                    IrTypeDefKind::Record { fields } => {
                        let mut rf_vec = Vec::with_capacity(fields.len());
                        for f in fields {
                            let (name_ptr, name_len) = self.intern_bytes(&f.name);
                            let fops = self.get_or_build(&f.ty, type_defs);
                            rf_vec.push(RecordFieldOps {
                                name_ptr,
                                name_len,
                                offset: f.offset as usize,
                                ops: fops,
                            });
                        }
                        let (fields_ptr, fields_len) = if rf_vec.is_empty() {
                            (ptr::null(), 0)
                        } else {
                            let slice = rf_vec.into_boxed_slice();
                            let p = slice.as_ptr();
                            let l = slice.len();
                            self.owned_record_fields.push(slice);
                            (p, l)
                        };
                        let (type_name_ptr, type_name_len) = self.intern_bytes(&display_name);
                        let desc = Box::new(RecordOpsDesc {
                            fields_ptr,
                            fields_len,
                            type_name_ptr,
                            type_name_len,
                            is_tuple: false,
                            is_opaque: def.is_opaque,
                            is_boxed: def.is_boxed,
                            payload_offset: def.payload_offset as usize,
                            alloc_size: def.alloc_size as usize,
                        });
                        let desc_ptr = &*desc as *const RecordOpsDesc;
                        self.owned_record_descs.push(desc);
                        make_record_ops(
                            def.size as usize,
                            def.align as usize,
                            def.has_rc,
                            desc_ptr,
                        )
                    }
                    IrTypeDefKind::Adt { arms } => {
                        let tag_offset = if def.is_boxed { HEAP_HEADER_BYTES } else { 0 };
                        self.build_variant_ops_struct(
                            arms,
                            def.size as usize,
                            def.align as usize,
                            def.has_rc,
                            def.is_boxed,
                            tag_offset,
                            def.payload_offset as usize,
                            def.alloc_size as usize,
                            &display_name,
                            def.is_opaque,
                            type_defs,
                        )
                    }
                    IrTypeDefKind::Newtype { inner } => {
                        let inner_ops = self.get_or_build(inner, type_defs);
                        let (type_name_ptr, type_name_len) = self.intern_bytes(&display_name);
                        let desc = Box::new(NewtypeOpsDesc {
                            inner_ops,
                            type_name_ptr,
                            type_name_len,
                            is_opaque: def.is_opaque,
                            is_boxed: def.is_boxed,
                            payload_offset: def.payload_offset as usize,
                            alloc_size: def.alloc_size as usize,
                        });
                        let desc_ptr = &*desc as *const NewtypeOpsDesc;
                        self.owned_newtype_descs.push(desc);
                        make_newtype_ops(
                            def.size as usize,
                            def.align as usize,
                            def.has_rc,
                            desc_ptr,
                        )
                    }
                };
                unsafe { *slot_ptr = final_ops };
                return slot_ptr as *const TypeOps;
            }
            IrType::Range(kind, Some(elem)) => {
                let e_ops = self.get_or_build(elem, type_defs);
                let (sz, align) = mem_layout(ty);
                let has_start = matches!(
                    kind,
                    RangeKind::HalfOpen | RangeKind::Inclusive | RangeKind::From
                );
                let has_end = matches!(
                    kind,
                    RangeKind::HalfOpen
                        | RangeKind::Inclusive
                        | RangeKind::To
                        | RangeKind::ToInclusive
                );
                let inclusive = matches!(kind, RangeKind::Inclusive | RangeKind::ToInclusive);
                let flags = ((has_start as usize) << 0)
                    | ((has_end as usize) << 1)
                    | ((inclusive as usize) << 2);
                self.alloc_ops(TypeOps {
                    trace: bf_rt::Trace::Plain,
                    size: sz,
                    align,
                    dup_fn: None,
                    drop_fn: None,
                    eq_fn: range_eq,
                    hash_fn: range_hash,
                    to_str_fn: range_to_str,
                    inner_a: e_ops,
                    inner_b: ptr::null(),
                    extra: flags,
                })
            }
            IrType::Range(_, None) | IrType::RcRawSnapshot | IrType::ReuseToken(_) => {
                &OPS_UNIT as *const TypeOps
            }
        };
        self.cache.insert(ty.clone(), ptr);
        ptr
    }

    fn alloc_ops(&mut self, ops: TypeOps) -> *const TypeOps {
        let boxed = Box::new(ops);
        let ptr = &*boxed as *const TypeOps;
        self.owned_ops.push(boxed);
        ptr
    }
}

unsafe extern "C" fn range_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let o = unsafe { &*ops };
    let inner = unsafe { &*o.inner_a };
    let two_endpoints = (o.extra & 3) == 3;
    if !unsafe { inner.eq_elem(a, b) } {
        return 0;
    }
    if two_endpoints {
        let eq2 = unsafe { inner.eq_elem(a.add(inner.size), b.add(inner.size)) };
        return if eq2 { 1 } else { 0 };
    }
    1
}

unsafe extern "C" fn range_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let o = unsafe { &*ops };
    let inner = unsafe { &*o.inner_a };
    let mut h = bf_rt::SipHash13::new();
    h.write_u64(o.extra as u64);
    h.write_u64(unsafe { inner.hash_elem(a) });
    if (o.extra & 3) == 3 {
        h.write_u64(unsafe { inner.hash_elem(a.add(inner.size)) });
    }
    h.finish()
}

unsafe extern "C" fn range_to_str(a: *const u8, ops: *const TypeOps) -> *mut bf_rt::BfBufHeader {
    let o = unsafe { &*ops };
    let inner = unsafe { &*o.inner_a };
    let has_start = (o.extra & 1) != 0;
    let has_end = (o.extra & 2) != 0;
    let inclusive = (o.extra & 4) != 0;
    let sep = if inclusive { "..=" } else { ".." };
    let s1 = if has_start {
        let s = unsafe { inner.to_str_elem(a) };
        let r = unsafe { bf_rt::str_as_rust(s) }.to_string();
        unsafe { bf_rt::bf_rt_str_drop(s) };
        r
    } else {
        String::new()
    };
    let s2 = if has_end {
        let off = if has_start { inner.size } else { 0 };
        let s = unsafe { inner.to_str_elem(a.add(off)) };
        let r = unsafe { bf_rt::str_as_rust(s) }.to_string();
        unsafe { bf_rt::bf_rt_str_drop(s) };
        r
    } else {
        String::new()
    };
    bf_rt::alloc_str_from_rust(&format!("{s1}{sep}{s2}"))
}
