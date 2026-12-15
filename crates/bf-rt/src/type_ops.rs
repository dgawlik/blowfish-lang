//! Runtime type descriptors (`TypeOps`) enabling fully generic, arbitrarily nested
//! `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `T?`, and `#Tag` variant operations (`dup`, `drop`,
//! `==`, `hash`, `to_str`) with exact Perceus RC cleanup.

use crate::bytes_rt::{BfBytes, bf_rt_bytes_eq, bf_rt_bytes_hash, bf_rt_bytes_to_str};
use crate::hash::{
    SipHash13, bf_rt_hash_combine, bf_rt_hash_f32, bf_rt_hash_f64, bf_rt_hash_u128,
    bf_rt_hash_u64, bf_rt_hash_unit,
};
use crate::map_rt::{bf_rt_map_drop, bf_rt_map_eq, bf_rt_map_hash, bf_rt_map_to_str};
use crate::mem::{BfBufHeader, BfHeader, RcStats, align_up, bf_rt_rc_dup};
use crate::rawval_rt::{bf_rt_rawval_drop, bf_rt_rawval_eq, bf_rt_rawval_hash, bf_rt_rawval_to_str};
use crate::str_rt::{
    alloc_str_from_rust, bf_rt_bool_to_str, bf_rt_char_to_str, bf_rt_f32_to_str, bf_rt_f64_to_str,
    bf_rt_i64_to_str, bf_rt_i128_to_str, bf_rt_null_to_str, bf_rt_str_drop, bf_rt_str_dup,
    bf_rt_str_eq, bf_rt_str_hash, bf_rt_u64_to_str, bf_rt_u128_to_str, bf_rt_unit_to_str,
    str_as_rust,
};
use crate::vec_rt::{bf_rt_vec_drop, bf_rt_vec_eq, bf_rt_vec_hash, bf_rt_vec_to_str};
use std::ptr;

#[repr(C)]
pub struct TypeOps {
    pub size: usize,
    pub align: usize,
    pub dup_fn: Option<unsafe extern "C" fn(*const u8, *const TypeOps)>,
    pub drop_fn: Option<unsafe extern "C" fn(*mut u8, *const TypeOps)>,
    pub eq_fn: unsafe extern "C" fn(*const u8, *const u8, *const TypeOps) -> u8,
    pub hash_fn: unsafe extern "C" fn(*const u8, *const TypeOps) -> u64,
    pub to_str_fn: unsafe extern "C" fn(*const u8, *const TypeOps) -> *mut BfBufHeader,
    pub inner_a: *const TypeOps,
    pub inner_b: *const TypeOps,
    pub extra: usize,
}

unsafe impl Sync for TypeOps {}
unsafe impl Send for TypeOps {}

/// Descriptor for a single arm of a runtime variant (`#Tag(T1, ...)`).
#[repr(C)]
pub struct VariantArmOps {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub payload_ops: *const TypeOps, // null when unit/no-payload arm
}

/// Descriptor table for a multi-arm variant type (`extra` pointer in `TypeOps`).
#[repr(C)]
pub struct VariantOpsDesc {
    pub arms_ptr: *const VariantArmOps,
    pub arms_len: usize,
    pub payload_offset: usize,
}

unsafe impl Sync for VariantArmOps {}
unsafe impl Send for VariantArmOps {}
unsafe impl Sync for VariantOpsDesc {}
unsafe impl Send for VariantOpsDesc {}

impl TypeOps {
    #[inline]
    pub unsafe fn dup_elem(&self, elem_ptr: *const u8) {
        if let Some(f) = self.dup_fn {
            unsafe { f(elem_ptr, self as *const TypeOps) };
        }
    }

    #[inline]
    pub unsafe fn drop_elem(&self, elem_ptr: *mut u8) {
        if let Some(f) = self.drop_fn {
            unsafe { f(elem_ptr, self as *const TypeOps) };
        }
    }

    #[inline]
    pub unsafe fn eq_elem(&self, a: *const u8, b: *const u8) -> bool {
        unsafe { (self.eq_fn)(a, b, self as *const TypeOps) != 0 }
    }

    #[inline]
    pub unsafe fn hash_elem(&self, a: *const u8) -> u64 {
        unsafe { (self.hash_fn)(a, self as *const TypeOps) }
    }

    #[inline]
    pub unsafe fn to_str_elem(&self, a: *const u8) -> *mut BfBufHeader {
        unsafe { (self.to_str_fn)(a, self as *const TypeOps) }
    }
}

// -----------------------------------------------------------------------------
// Static primitive TypeOps descriptors
// -----------------------------------------------------------------------------

macro_rules! def_int_ops {
    ($static_name:ident, $ty:ty, $to_str_expr:expr, $hash_expr:expr) => {
        unsafe extern "C" fn eq_impl(a: *const u8, b: *const u8, _: *const TypeOps) -> u8 {
            let va = unsafe { *(a as *const $ty) };
            let vb = unsafe { *(b as *const $ty) };
            if va == vb { 1 } else { 0 }
        }
        unsafe extern "C" fn hash_impl(a: *const u8, _: *const TypeOps) -> u64 {
            let v = unsafe { *(a as *const $ty) };
            ($hash_expr)(v)
        }
        unsafe extern "C" fn to_str_impl(a: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
            let v = unsafe { *(a as *const $ty) };
            ($to_str_expr)(v)
        }
        pub static $static_name: TypeOps = TypeOps {
            size: std::mem::size_of::<$ty>(),
            align: std::mem::align_of::<$ty>(),
            dup_fn: None,
            drop_fn: None,
            eq_fn: eq_impl,
            hash_fn: hash_impl,
            to_str_fn: to_str_impl,
            inner_a: ptr::null(),
            inner_b: ptr::null(),
            extra: 0,
        };
    };
}

mod prim_i8 {
    use super::*;
    def_int_ops!(OPS, i8, |v: i8| bf_rt_i64_to_str(v as i64), |v: i8| bf_rt_hash_u64(v as u8 as u64));
}
mod prim_i16 {
    use super::*;
    def_int_ops!(OPS, i16, |v: i16| bf_rt_i64_to_str(v as i64), |v: i16| bf_rt_hash_u64(v as u16 as u64));
}
mod prim_i32 {
    use super::*;
    def_int_ops!(OPS, i32, |v: i32| bf_rt_i64_to_str(v as i64), |v: i32| bf_rt_hash_u64(v as u32 as u64));
}
mod prim_i64 {
    use super::*;
    def_int_ops!(OPS, i64, |v: i64| bf_rt_i64_to_str(v), |v: i64| bf_rt_hash_u64(v as u64));
}
mod prim_i128 {
    use super::*;
    def_int_ops!(
        OPS,
        i128,
        |v: i128| {
            let u = v as u128;
            bf_rt_i128_to_str(u as u64, (u >> 64) as u64)
        },
        |v: i128| {
            let u = v as u128;
            bf_rt_hash_u128(u as u64, (u >> 64) as u64)
        }
    );
}
mod prim_u8 {
    use super::*;
    def_int_ops!(OPS, u8, |v: u8| bf_rt_u64_to_str(v as u64), |v: u8| bf_rt_hash_u64(v as u64));
}
mod prim_u16 {
    use super::*;
    def_int_ops!(OPS, u16, |v: u16| bf_rt_u64_to_str(v as u64), |v: u16| bf_rt_hash_u64(v as u64));
}
mod prim_u32 {
    use super::*;
    def_int_ops!(OPS, u32, |v: u32| bf_rt_u64_to_str(v as u64), |v: u32| bf_rt_hash_u64(v as u64));
}
mod prim_u64 {
    use super::*;
    def_int_ops!(OPS, u64, |v: u64| bf_rt_u64_to_str(v), |v: u64| bf_rt_hash_u64(v));
}
mod prim_u128 {
    use super::*;
    def_int_ops!(
        OPS,
        u128,
        |v: u128| bf_rt_u128_to_str(v as u64, (v >> 64) as u64),
        |v: u128| bf_rt_hash_u128(v as u64, (v >> 64) as u64)
    );
}
mod prim_f32 {
    use super::*;
    def_int_ops!(OPS, f32, |v: f32| bf_rt_f32_to_str(v), |v: f32| bf_rt_hash_f32(v));
}
mod prim_f64 {
    use super::*;
    def_int_ops!(OPS, f64, |v: f64| bf_rt_f64_to_str(v), |v: f64| bf_rt_hash_f64(v));
}
mod prim_bool {
    use super::*;
    def_int_ops!(OPS, u8, |v: u8| bf_rt_bool_to_str(v), |v: u8| bf_rt_hash_u64(if v != 0 { 1 } else { 0 }));
}
mod prim_char {
    use super::*;
    def_int_ops!(OPS, u32, |v: u32| bf_rt_char_to_str(v), |v: u32| bf_rt_hash_u64(v as u64));
}

pub static OPS_I8: &TypeOps = &prim_i8::OPS;
pub static OPS_I16: &TypeOps = &prim_i16::OPS;
pub static OPS_I32: &TypeOps = &prim_i32::OPS;
pub static OPS_I64: &TypeOps = &prim_i64::OPS;
pub static OPS_I128: &TypeOps = &prim_i128::OPS;
pub static OPS_U8: &TypeOps = &prim_u8::OPS;
pub static OPS_U16: &TypeOps = &prim_u16::OPS;
pub static OPS_U32: &TypeOps = &prim_u32::OPS;
pub static OPS_U64: &TypeOps = &prim_u64::OPS;
pub static OPS_U128: &TypeOps = &prim_u128::OPS;
pub static OPS_F32: &TypeOps = &prim_f32::OPS;
pub static OPS_F64: &TypeOps = &prim_f64::OPS;
pub static OPS_BOOL: &TypeOps = &prim_bool::OPS;
pub static OPS_CHAR: &TypeOps = &prim_char::OPS;

unsafe extern "C" fn unit_eq(_: *const u8, _: *const u8, _: *const TypeOps) -> u8 {
    1
}
unsafe extern "C" fn unit_hash(_: *const u8, _: *const TypeOps) -> u64 {
    bf_rt_hash_unit()
}
unsafe extern "C" fn unit_to_str(_: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    bf_rt_unit_to_str()
}

pub static OPS_UNIT: TypeOps = TypeOps {
    size: 0,
    align: 1,
    dup_fn: None,
    drop_fn: None,
    eq_fn: unit_eq,
    hash_fn: unit_hash,
    to_str_fn: unit_to_str,
    inner_a: ptr::null(),
    inner_b: ptr::null(),
    extra: 0,
};

// `Str` TypeOps (`*mut BfBufHeader`)
unsafe extern "C" fn str_elem_dup(p: *const u8, _: *const TypeOps) {
    let s = unsafe { *(p as *const *mut BfBufHeader) };
    unsafe { bf_rt_str_dup(s) };
}
unsafe extern "C" fn str_elem_drop(p: *mut u8, _: *const TypeOps) {
    let s = unsafe { *(p as *const *mut BfBufHeader) };
    unsafe { bf_rt_str_drop(s) };
}
unsafe extern "C" fn str_elem_eq(a: *const u8, b: *const u8, _: *const TypeOps) -> u8 {
    let sa = unsafe { *(a as *const *const BfBufHeader) };
    let sb = unsafe { *(b as *const *const BfBufHeader) };
    unsafe { bf_rt_str_eq(sa, sb) }
}
unsafe extern "C" fn str_elem_hash(a: *const u8, _: *const TypeOps) -> u64 {
    let s = unsafe { *(a as *const *const BfBufHeader) };
    unsafe { bf_rt_str_hash(s) }
}
unsafe extern "C" fn str_elem_to_str(a: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    let s = unsafe { *(a as *const *mut BfBufHeader) };
    unsafe { bf_rt_str_dup(s) };
    s
}

pub static OPS_STR: TypeOps = TypeOps {
    size: std::mem::size_of::<*mut BfBufHeader>(),
    align: std::mem::align_of::<*mut BfBufHeader>(),
    dup_fn: Some(str_elem_dup),
    drop_fn: Some(str_elem_drop),
    eq_fn: str_elem_eq,
    hash_fn: str_elem_hash,
    to_str_fn: str_elem_to_str,
    inner_a: ptr::null(),
    inner_b: ptr::null(),
    extra: 0,
};

// `Bytes` TypeOps (`BfBytes`, 24 bytes)
unsafe extern "C" fn bytes_elem_dup(p: *const u8, _: *const TypeOps) {
    let b = unsafe { &*(p as *const BfBytes) };
    unsafe { bf_rt_str_dup(b.buf) };
}
unsafe extern "C" fn bytes_elem_drop(p: *mut u8, _: *const TypeOps) {
    let b = unsafe { &*(p as *const BfBytes) };
    unsafe { bf_rt_str_drop(b.buf) };
}
unsafe extern "C" fn bytes_elem_eq(a: *const u8, b: *const u8, _: *const TypeOps) -> u8 {
    unsafe { bf_rt_bytes_eq(a as *const BfBytes, b as *const BfBytes) }
}
unsafe extern "C" fn bytes_elem_hash(a: *const u8, _: *const TypeOps) -> u64 {
    unsafe { bf_rt_bytes_hash(a as *const BfBytes) }
}
unsafe extern "C" fn bytes_elem_to_str(a: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    unsafe { bf_rt_bytes_to_str(a as *const BfBytes) }
}

pub static OPS_BYTES: TypeOps = TypeOps {
    size: std::mem::size_of::<BfBytes>(),
    align: std::mem::align_of::<BfBytes>(),
    dup_fn: Some(bytes_elem_dup),
    drop_fn: Some(bytes_elem_drop),
    eq_fn: bytes_elem_eq,
    hash_fn: bytes_elem_hash,
    to_str_fn: bytes_elem_to_str,
    inner_a: ptr::null(),
    inner_b: ptr::null(),
    extra: 0,
};

// `RcStats` TypeOps (48 bytes)
unsafe extern "C" fn rc_stats_eq(a: *const u8, b: *const u8, _: *const TypeOps) -> u8 {
    let sa = unsafe { *(a as *const RcStats) };
    let sb = unsafe { *(b as *const RcStats) };
    if sa == sb { 1 } else { 0 }
}
unsafe extern "C" fn rc_stats_hash(a: *const u8, _: *const TypeOps) -> u64 {
    let s = unsafe { *(a as *const RcStats) };
    let mut h = SipHash13::new();
    h.write_u64(s.allocs as u64);
    h.write_u64(s.frees as u64);
    h.write_u64(s.live_bytes as u64);
    h.write_u64(s.fbip_reuses as u64);
    h.write_u64(s.sidecars_alloc as u64);
    h.write_u64(s.sidecars_freed as u64);
    h.finish()
}
unsafe extern "C" fn rc_stats_to_str(a: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    let s = unsafe { *(a as *const RcStats) };
    alloc_str_from_rust(&format!(
        "{{ allocs: {}, frees: {}, live_bytes: {}, fbip_reuses: {}, sidecars_alloc: {}, sidecars_freed: {} }}",
        s.allocs, s.frees, s.live_bytes, s.fbip_reuses, s.sidecars_alloc, s.sidecars_freed
    ))
}

pub static OPS_RC_STATS: TypeOps = TypeOps {
    size: std::mem::size_of::<RcStats>(),
    align: std::mem::align_of::<RcStats>(),
    dup_fn: None,
    drop_fn: None,
    eq_fn: rc_stats_eq,
    hash_fn: rc_stats_hash,
    to_str_fn: rc_stats_to_str,
    inner_a: ptr::null(),
    inner_b: ptr::null(),
    extra: 0,
};

// -----------------------------------------------------------------------------
// Generic container / composite TypeOps constructors (Vec, Map, RawVal, Nullable, Variant, Range)
// -----------------------------------------------------------------------------

unsafe extern "C" fn vec_elem_dup(p: *const u8, _: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut BfHeader) };
    unsafe { bf_rt_rc_dup(ptr) };
}
unsafe extern "C" fn vec_elem_drop(p: *mut u8, ops: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut BfBufHeader) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_vec_drop(ptr, elem_ops) };
}
unsafe extern "C" fn vec_elem_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let va = unsafe { *(a as *const *const BfBufHeader) };
    let vb = unsafe { *(b as *const *const BfBufHeader) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_vec_eq(va, vb, elem_ops) }
}
unsafe extern "C" fn vec_elem_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let v = unsafe { *(a as *const *const BfBufHeader) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_vec_hash(v, elem_ops) }
}
unsafe extern "C" fn vec_elem_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let v = unsafe { *(a as *const *const BfBufHeader) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_vec_to_str(v, elem_ops) }
}

pub fn make_vec_ops(elem_ops: *const TypeOps) -> TypeOps {
    TypeOps {
        size: std::mem::size_of::<*mut BfBufHeader>(),
        align: std::mem::align_of::<*mut BfBufHeader>(),
        dup_fn: Some(vec_elem_dup),
        drop_fn: Some(vec_elem_drop),
        eq_fn: vec_elem_eq,
        hash_fn: vec_elem_hash,
        to_str_fn: vec_elem_to_str,
        inner_a: elem_ops,
        inner_b: ptr::null(),
        extra: 0,
    }
}

unsafe extern "C" fn map_elem_dup(p: *const u8, _: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut BfHeader) };
    unsafe { bf_rt_rc_dup(ptr) };
}
unsafe extern "C" fn map_elem_drop(p: *mut u8, ops: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut BfBufHeader) };
    let (k_ops, v_ops) = unsafe { ((*ops).inner_a, (*ops).inner_b) };
    unsafe { bf_rt_map_drop(ptr, k_ops, v_ops) };
}
unsafe extern "C" fn map_elem_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let ma = unsafe { *(a as *const *const BfBufHeader) };
    let mb = unsafe { *(b as *const *const BfBufHeader) };
    let (k_ops, v_ops) = unsafe { ((*ops).inner_a, (*ops).inner_b) };
    unsafe { bf_rt_map_eq(ma, mb, k_ops, v_ops) }
}
unsafe extern "C" fn map_elem_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let m = unsafe { *(a as *const *const BfBufHeader) };
    let (k_ops, v_ops) = unsafe { ((*ops).inner_a, (*ops).inner_b) };
    unsafe { bf_rt_map_hash(m, k_ops, v_ops) }
}
unsafe extern "C" fn map_elem_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let m = unsafe { *(a as *const *const BfBufHeader) };
    let (k_ops, v_ops) = unsafe { ((*ops).inner_a, (*ops).inner_b) };
    unsafe { bf_rt_map_to_str(m, k_ops, v_ops) }
}

pub fn make_map_ops(k_ops: *const TypeOps, v_ops: *const TypeOps) -> TypeOps {
    TypeOps {
        size: std::mem::size_of::<*mut BfBufHeader>(),
        align: std::mem::align_of::<*mut BfBufHeader>(),
        dup_fn: Some(map_elem_dup),
        drop_fn: Some(map_elem_drop),
        eq_fn: map_elem_eq,
        hash_fn: map_elem_hash,
        to_str_fn: map_elem_to_str,
        inner_a: k_ops,
        inner_b: v_ops,
        extra: 0,
    }
}

unsafe extern "C" fn rawval_elem_dup(p: *const u8, _: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut BfHeader) };
    unsafe { bf_rt_rc_dup(ptr) };
}
unsafe extern "C" fn rawval_elem_drop(p: *mut u8, ops: *const TypeOps) {
    let ptr = unsafe { *(p as *const *mut u8) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_rawval_drop(ptr, elem_ops) };
}
unsafe extern "C" fn rawval_elem_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let ra = unsafe { *(a as *const *const u8) };
    let rb = unsafe { *(b as *const *const u8) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_rawval_eq(ra, rb, elem_ops) }
}
unsafe extern "C" fn rawval_elem_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let r = unsafe { *(a as *const *const u8) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_rawval_hash(r, elem_ops) }
}
unsafe extern "C" fn rawval_elem_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let r = unsafe { *(a as *const *const u8) };
    let elem_ops = unsafe { (*ops).inner_a };
    unsafe { bf_rt_rawval_to_str(r, elem_ops) }
}

pub fn make_rawval_ops(elem_ops: *const TypeOps) -> TypeOps {
    TypeOps {
        size: std::mem::size_of::<*mut u8>(),
        align: std::mem::align_of::<*mut u8>(),
        dup_fn: Some(rawval_elem_dup),
        drop_fn: Some(rawval_elem_drop),
        eq_fn: rawval_elem_eq,
        hash_fn: rawval_elem_hash,
        to_str_fn: rawval_elem_to_str,
        inner_a: elem_ops,
        inner_b: ptr::null(),
        extra: 0,
    }
}

// Nullable `T?`:
// - `extra == 1`: 0x0 null-pointer niche (first 8 bytes are pointer; null iff == 0).
// - `extra == 0`: tagged `{ tag: u8, pad, val: T }` where tag == 0 is null, tag == 1 is some.
unsafe fn nullable_is_null(p: *const u8, ops: *const TypeOps) -> bool {
    let o = unsafe { &*ops };
    if o.extra == 1 {
        unsafe { (*(p as *const usize)) == 0 }
    } else {
        unsafe { *p == 0 }
    }
}
unsafe fn nullable_val_ptr(p: *const u8, ops: *const TypeOps) -> *const u8 {
    let o = unsafe { &*ops };
    if o.extra == 1 {
        p
    } else {
        let inner = unsafe { &*o.inner_a };
        unsafe { p.add(align_up(1, inner.align)) }
    }
}

unsafe extern "C" fn nullable_dup(p: *const u8, ops: *const TypeOps) {
    if unsafe { nullable_is_null(p, ops) } {
        return;
    }
    let inner = unsafe { &*(*ops).inner_a };
    unsafe { inner.dup_elem(nullable_val_ptr(p, ops)) };
}
unsafe extern "C" fn nullable_drop(p: *mut u8, ops: *const TypeOps) {
    if unsafe { nullable_is_null(p, ops) } {
        return;
    }
    let inner = unsafe { &*(*ops).inner_a };
    unsafe { inner.drop_elem(nullable_val_ptr(p, ops) as *mut u8) };
}
unsafe extern "C" fn nullable_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let na = unsafe { nullable_is_null(a, ops) };
    let nb = unsafe { nullable_is_null(b, ops) };
    if na && nb {
        return 1;
    }
    if na != nb {
        return 0;
    }
    let inner = unsafe { &*(*ops).inner_a };
    let va = unsafe { nullable_val_ptr(a, ops) };
    let vb = unsafe { nullable_val_ptr(b, ops) };
    if unsafe { inner.eq_elem(va, vb) } { 1 } else { 0 }
}
unsafe extern "C" fn nullable_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    if unsafe { nullable_is_null(a, ops) } {
        return bf_rt_hash_u64(0xDEAD_0000);
    }
    let inner = unsafe { &*(*ops).inner_a };
    let h = unsafe { inner.hash_elem(nullable_val_ptr(a, ops)) };
    bf_rt_hash_combine(1, h)
}
unsafe extern "C" fn nullable_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    if unsafe { nullable_is_null(a, ops) } {
        return bf_rt_null_to_str();
    }
    let inner = unsafe { &*(*ops).inner_a };
    unsafe { inner.to_str_elem(nullable_val_ptr(a, ops)) }
}

pub fn make_nullable_ops(inner_ops: *const TypeOps, uses_niche: bool) -> TypeOps {
    let inner = unsafe { &*inner_ops };
    let (size, align) = if uses_niche {
        (inner.size, inner.align)
    } else {
        let val_off = align_up(1, inner.align);
        let sz = align_up(val_off + inner.size, inner.align);
        (sz, inner.align.max(1))
    };
    TypeOps {
        size,
        align,
        dup_fn: if inner.dup_fn.is_some() {
            Some(nullable_dup)
        } else {
            None
        },
        drop_fn: if inner.drop_fn.is_some() {
            Some(nullable_drop)
        } else {
            None
        },
        eq_fn: nullable_eq,
        hash_fn: nullable_hash,
        to_str_fn: nullable_to_str,
        inner_a: inner_ops,
        inner_b: ptr::null(),
        extra: if uses_niche { 1 } else { 0 },
    }
}

// Variant TypeOps (`{ tag: u8, pad, payload... }`)
unsafe extern "C" fn variant_dup(p: *const u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let tag = unsafe { *p } as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        if !arm.payload_ops.is_null() {
            let pops = unsafe { &*arm.payload_ops };
            unsafe { pops.dup_elem(p.add(desc.payload_offset)) };
        }
    }
}
unsafe extern "C" fn variant_drop(p: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let tag = unsafe { *p } as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        if !arm.payload_ops.is_null() {
            let pops = unsafe { &*arm.payload_ops };
            unsafe { pops.drop_elem(p.add(desc.payload_offset)) };
        }
    }
}
unsafe extern "C" fn variant_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let ta = unsafe { *a };
    let tb = unsafe { *b };
    if ta != tb {
        return 0;
    }
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let tag = ta as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        if !arm.payload_ops.is_null() {
            let pops = unsafe { &*arm.payload_ops };
            let eq = unsafe {
                pops.eq_elem(a.add(desc.payload_offset), b.add(desc.payload_offset))
            };
            return if eq { 1 } else { 0 };
        }
    }
    1
}
unsafe extern "C" fn variant_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let tag = unsafe { *a } as usize;
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let mut h = SipHash13::new();
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        let name = unsafe { std::slice::from_raw_parts(arm.name_ptr, arm.name_len) };
        h.write(name);
        if !arm.payload_ops.is_null() {
            let pops = unsafe { &*arm.payload_ops };
            let ph = unsafe { pops.hash_elem(a.add(desc.payload_offset)) };
            h.write_u64(ph);
        }
    }
    h.finish()
}
unsafe extern "C" fn variant_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let tag = unsafe { *a } as usize;
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    if tag >= desc.arms_len {
        return alloc_str_from_rust("#<invalid>");
    }
    let arm = unsafe { &*desc.arms_ptr.add(tag) };
    let name = unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(arm.name_ptr, arm.name_len))
    };
    if arm.payload_ops.is_null() {
        alloc_str_from_rust(&format!("#{name}"))
    } else {
        let pops = unsafe { &*arm.payload_ops };
        let inner_s = unsafe { pops.to_str_elem(a.add(desc.payload_offset)) };
        let res = alloc_str_from_rust(&format!("#{name}({})", unsafe { str_as_rust(inner_s) }));
        unsafe { bf_rt_str_drop(inner_s) };
        res
    }
}

pub fn make_variant_ops(
    size: usize,
    align: usize,
    has_rc: bool,
    desc: *const VariantOpsDesc,
) -> TypeOps {
    TypeOps {
        size,
        align,
        dup_fn: if has_rc { Some(variant_dup) } else { None },
        drop_fn: if has_rc { Some(variant_drop) } else { None },
        eq_fn: variant_eq,
        hash_fn: variant_hash,
        to_str_fn: variant_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: desc as usize,
    }
}

// Generic C-ABI dispatch entry points used by `bf-codegen` for `eq`, `hash`, `to_str`, `dup`, `drop`.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_ops_dup(val: *const u8, ops: *const TypeOps) {
    unsafe { (*ops).dup_elem(val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_ops_drop(val: *mut u8, ops: *const TypeOps) {
    unsafe { (*ops).drop_elem(val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_ops_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    if unsafe { (*ops).eq_elem(a, b) } { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_ops_hash(val: *const u8, ops: *const TypeOps) -> u64 {
    unsafe { (*ops).hash_elem(val) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_ops_to_str(val: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    unsafe { (*ops).to_str_elem(val) }
}
