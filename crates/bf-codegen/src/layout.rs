//! Memory layout, Cranelift register representation, `TypeOpsArena`, and stack-slot
//! marshaling between Cranelift SSA registers and `bf-rt` generic C-ABI pointers.

use bf_hir::{FloatKind, IntKind, RangeKind};
use bf_ir::IrType;
use bf_rt::{
    OPS_BOOL, OPS_BYTES, OPS_CHAR, OPS_F32, OPS_F64, OPS_I8, OPS_I16, OPS_I32, OPS_I64, OPS_I128,
    OPS_RC_STATS, OPS_STR, OPS_U8, OPS_U16, OPS_U32, OPS_U64, OPS_U128, OPS_UNIT, TypeOps,
    VariantArmOps, VariantOpsDesc, align_up, make_map_ops, make_nullable_ops, make_rawval_ops,
    make_variant_ops, make_vec_ops,
};
use cranelift_codegen::ir::{
    InstBuilder, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, Type, Value, types,
};
use cranelift_frontend::FunctionBuilder;
use std::collections::HashMap;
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
    match ty {
        IrType::Int(k) => {
            let sz = (k.bit_width() / 8) as usize;
            (sz, sz)
        }
        IrType::Float(FloatKind::F32) => (4, 4),
        IrType::Float(FloatKind::F64) => (8, 8),
        IrType::Bool => (1, 1),
        IrType::Char => (4, 4),
        IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_) => (8, 8),
        IrType::Bytes => (24, 8),
        IrType::RcStats => (48, 8),
        IrType::RcRawSnapshot => (56, 8),
        IrType::Unit | IrType::Never => (0, 1),
        IrType::Nullable(inner) => {
            let (isz, ialign) = mem_layout(inner);
            if inner.uses_null_niche() {
                (isz, ialign)
            } else {
                let val_off = align_up(1, ialign);
                let sz = align_up(val_off + isz, ialign);
                (sz, ialign.max(1))
            }
        }
        IrType::Range(kind, elem) => {
            let (esz, ealign) = elem.as_deref().map(mem_layout).unwrap_or((0, 1));
            match kind {
                RangeKind::Full => (0, 1),
                RangeKind::From | RangeKind::To | RangeKind::ToInclusive => (esz, ealign),
                RangeKind::HalfOpen | RangeKind::Inclusive => (esz * 2, ealign),
            }
        }
        IrType::CheckedOverflow(inner) => {
            let (isz, ialign) = mem_layout(inner);
            let off = align_up(1, ialign);
            (align_up(off + isz, ialign), ialign.max(1))
        }
        IrType::Variant(arms) => {
            let (p_sz, p_align) = variant_payload_layout(arms);
            let align = p_align.max(8);
            let payload_off = align_up(1, align);
            let total = align_up(payload_off + p_sz, align);
            (total, align)
        }
    }
}

/// Computes `(max_payload_size, max_payload_align)` across all arms of a `Variant`.
pub fn variant_payload_layout(
    arms: &std::collections::BTreeMap<String, Option<IrType>>,
) -> (usize, usize) {
    let mut max_sz = 0usize;
    let mut max_align = 1usize;
    for payload in arms.values().flatten() {
        let (sz, al) = mem_layout(payload);
        max_sz = max_sz.max(sz);
        max_align = max_align.max(al);
    }
    (max_sz, max_align)
}

/// Number of `I64` payload register words carried by a `Variant` in Cranelift SSA.
pub fn variant_payload_qwords(
    arms: &std::collections::BTreeMap<String, Option<IrType>>,
) -> usize {
    let (max_sz, _) = variant_payload_layout(arms);
    max_sz.div_ceil(8)
}

/// Maps an `IrType` to its sequence of Cranelift SSA register types.
pub fn clif_types(ty: &IrType, ptr_ty: Type) -> Vec<Type> {
    match ty {
        IrType::Int(k) => vec![int_clif_type(*k)],
        IrType::Float(FloatKind::F32) => vec![types::F32],
        IrType::Float(FloatKind::F64) => vec![types::F64],
        IrType::Bool => vec![types::I8],
        IrType::Char => vec![types::I32],
        IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_) => vec![ptr_ty],
        IrType::Bytes => vec![ptr_ty, ptr_ty, ptr_ty],
        IrType::RcStats => vec![ptr_ty; 6],
        IrType::RcRawSnapshot => vec![ptr_ty; 7],
        IrType::Unit | IrType::Never => Vec::new(),
        IrType::Nullable(inner) => {
            if inner.uses_null_niche() {
                clif_types(inner, ptr_ty)
            } else {
                let mut v = vec![types::I8];
                v.extend(clif_types(inner, ptr_ty));
                v
            }
        }
        IrType::Range(kind, elem) => {
            let inner = elem
                .as_deref()
                .map(|e| clif_types(e, ptr_ty))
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
            v.extend(clif_types(inner, ptr_ty));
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
) {
    let flags = MemFlagsData::new();
    match ty {
        IrType::Unit | IrType::Never => {}
        IrType::Int(_)
        | IrType::Float(_)
        | IrType::Bool
        | IrType::Char
        | IrType::Str
        | IrType::Vec(_)
        | IrType::Map(_, _)
        | IrType::RawVal(_)
        | IrType::ReuseToken(_) => {
            fb.ins().store(flags, vals[0], base_ptr, offset);
        }
        IrType::Bytes => {
            fb.ins().store(flags, vals[0], base_ptr, offset);
            fb.ins().store(flags, vals[1], base_ptr, offset + 8);
            fb.ins().store(flags, vals[2], base_ptr, offset + 16);
        }
        IrType::RcStats => {
            for (i, &v) in vals.iter().enumerate() {
                fb.ins().store(flags, v, base_ptr, offset + (i as i32) * 8);
            }
        }
        IrType::RcRawSnapshot => {
            for (i, &v) in vals.iter().enumerate() {
                fb.ins().store(flags, v, base_ptr, offset + (i as i32) * 8);
            }
        }
        IrType::Nullable(inner) => {
            if inner.uses_null_niche() {
                store_val_to_mem(fb, inner, vals, base_ptr, offset);
            } else {
                let (_, ialign) = mem_layout(inner);
                let val_off = align_up(1, ialign) as i32;
                fb.ins().store(flags, vals[0], base_ptr, offset);
                store_val_to_mem(fb, inner, &vals[1..], base_ptr, offset + val_off);
            }
        }
        IrType::Range(kind, elem) => {
            if let Some(et) = elem {
                let (esz, _) = mem_layout(et);
                match kind {
                    RangeKind::Full => {}
                    RangeKind::From | RangeKind::To | RangeKind::ToInclusive => {
                        store_val_to_mem(fb, et, vals, base_ptr, offset);
                    }
                    RangeKind::HalfOpen | RangeKind::Inclusive => {
                        let half = vals.len() / 2;
                        store_val_to_mem(fb, et, &vals[..half], base_ptr, offset);
                        store_val_to_mem(fb, et, &vals[half..], base_ptr, offset + esz as i32);
                    }
                }
            }
        }
        IrType::CheckedOverflow(inner) => {
            let (_, ialign) = mem_layout(inner);
            let val_off = align_up(1, ialign) as i32;
            fb.ins().store(flags, vals[0], base_ptr, offset);
            store_val_to_mem(fb, inner, &vals[1..], base_ptr, offset + val_off);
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
    }
}

/// Loads Cranelift SSA registers for `ty` from `base_ptr + offset`.
pub fn load_val_from_mem(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    base_ptr: Value,
    offset: i32,
    ptr_ty: Type,
) -> Vec<Value> {
    let flags = MemFlagsData::new();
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
        | IrType::RawVal(_)
        | IrType::ReuseToken(_) => vec![fb.ins().load(ptr_ty, flags, base_ptr, offset)],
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
                load_val_from_mem(fb, inner, base_ptr, offset, ptr_ty)
            } else {
                let (_, ialign) = mem_layout(inner);
                let val_off = align_up(1, ialign) as i32;
                let mut v = vec![fb.ins().load(types::I8, flags, base_ptr, offset)];
                v.extend(load_val_from_mem(
                    fb,
                    inner,
                    base_ptr,
                    offset + val_off,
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
                        load_val_from_mem(fb, et, base_ptr, offset, ptr_ty)
                    }
                    RangeKind::HalfOpen | RangeKind::Inclusive => {
                        let mut v = load_val_from_mem(fb, et, base_ptr, offset, ptr_ty);
                        v.extend(load_val_from_mem(
                            fb,
                            et,
                            base_ptr,
                            offset + esz as i32,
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
            let val_off = align_up(1, ialign) as i32;
            let mut v = vec![fb.ins().load(types::I8, flags, base_ptr, offset)];
            v.extend(load_val_from_mem(
                fb,
                inner,
                base_ptr,
                offset + val_off,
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
                v.push(
                    fb.ins()
                        .load(types::I64, flags, base_ptr, offset + payload_off + (i as i32) * 8),
                );
            }
            v
        }
    }
}

/// Arena owning dynamically synthesized `TypeOps` descriptors for all composite `IrType`s used
/// during a JIT session. Owned by [`crate::CompiledJit`] so pointers stay valid without leaking.
#[derive(Default)]
pub struct TypeOpsArena {
    cache: HashMap<IrType, *const TypeOps>,
    owned_ops: Vec<Box<TypeOps>>,
    owned_variant_descs: Vec<Box<VariantOpsDesc>>,
    owned_variant_arms: Vec<Box<[VariantArmOps]>>,
    owned_strings: Vec<Box<[u8]>>,
}

unsafe impl Send for TypeOpsArena {}
unsafe impl Sync for TypeOpsArena {}

impl TypeOpsArena {
    pub fn get_or_build(&mut self, ty: &IrType) -> *const TypeOps {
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
            IrType::Int(IntKind::U64 | IntKind::Usize) => OPS_U64 as *const TypeOps,
            IrType::Int(IntKind::U128) => OPS_U128 as *const TypeOps,
            IrType::Float(FloatKind::F32) => OPS_F32 as *const TypeOps,
            IrType::Float(FloatKind::F64) => OPS_F64 as *const TypeOps,
            IrType::Bool => OPS_BOOL as *const TypeOps,
            IrType::Char => OPS_CHAR as *const TypeOps,
            IrType::Str => &OPS_STR as *const TypeOps,
            IrType::Bytes => &OPS_BYTES as *const TypeOps,
            IrType::RcStats => &OPS_RC_STATS as *const TypeOps,
            IrType::Unit | IrType::Never | IrType::Range(RangeKind::Full, _) => {
                &OPS_UNIT as *const TypeOps
            }
            IrType::Vec(elem) => {
                let inner = self.get_or_build(elem);
                self.alloc_ops(make_vec_ops(inner))
            }
            IrType::Map(k, v) => {
                let k_ops = self.get_or_build(k);
                let v_ops = self.get_or_build(v);
                self.alloc_ops(make_map_ops(k_ops, v_ops))
            }
            IrType::RawVal(elem) => {
                let inner = self.get_or_build(elem);
                self.alloc_ops(make_rawval_ops(inner))
            }
            IrType::Nullable(inner) => {
                let inner_ops = self.get_or_build(inner);
                self.alloc_ops(make_nullable_ops(inner_ops, inner.uses_null_niche()))
            }
            IrType::CheckedOverflow(inner) => {
                let mut arms = std::collections::BTreeMap::new();
                arms.insert("Ok".to_string(), Some((**inner).clone()));
                arms.insert("Overflow".to_string(), None);
                return self.get_or_build(&IrType::Variant(arms));
            }
            IrType::Variant(arms) => {
                let (sz, align) = mem_layout(ty);
                let (_, p_align) = variant_payload_layout(arms);
                let payload_offset = align_up(1, p_align.max(8));
                let mut arm_ops_vec = Vec::with_capacity(arms.len());
                for (name, payload_opt) in arms {
                    let bytes: Box<[u8]> = name.as_bytes().to_vec().into_boxed_slice();
                    let name_ptr = bytes.as_ptr();
                    let name_len = bytes.len();
                    self.owned_strings.push(bytes);
                    let payload_ops = match payload_opt {
                        Some(pty) => self.get_or_build(pty),
                        None => ptr::null(),
                    };
                    arm_ops_vec.push(VariantArmOps {
                        name_ptr,
                        name_len,
                        payload_ops,
                    });
                }
                let arms_slice: Box<[VariantArmOps]> = arm_ops_vec.into_boxed_slice();
                let arms_ptr = arms_slice.as_ptr();
                let arms_len = arms_slice.len();
                self.owned_variant_arms.push(arms_slice);
                let desc = Box::new(VariantOpsDesc {
                    arms_ptr,
                    arms_len,
                    payload_offset,
                });
                let desc_ptr = &*desc as *const VariantOpsDesc;
                self.owned_variant_descs.push(desc);
                self.alloc_ops(make_variant_ops(sz, align, ty.is_rc(), desc_ptr))
            }
            IrType::Range(kind, Some(elem)) => {
                // Build a lightweight range TypeOps using the element's ops.
                let e_ops = self.get_or_build(elem);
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
