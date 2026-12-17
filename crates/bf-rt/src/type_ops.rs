//! Runtime type descriptors (`TypeOps`) enabling fully generic, arbitrarily nested
//! `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `T?`, and `#Tag` variant operations (`dup`, `drop`,
//! `==`, `hash`, `to_str`) with exact Perceus RC cleanup.

use crate::bytes_rt::{BfBytes, bf_rt_bytes_eq, bf_rt_bytes_hash, bf_rt_bytes_to_str};
use crate::hash::{
    SipHash13, bf_rt_hash_combine, bf_rt_hash_f32, bf_rt_hash_f64, bf_rt_hash_u128,
    bf_rt_hash_u64, bf_rt_hash_unit,
};
use crate::map_rt::{bf_rt_map_drop, bf_rt_map_eq, bf_rt_map_hash, bf_rt_map_to_str};
use crate::mem::{
    BfBufHeader, BfHeader, RcStats, align_up, bf_alloc, bf_free, bf_rt_rc_dup,
    bf_rt_record_fbip_reuse,
};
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
    pub trace: crate::Trace,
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

/// Descriptor for a single payload element inside a variant arm (`#Tag(T1, T2, ...)`).
#[repr(C)]
pub struct VariantPayloadOps {
    pub offset: usize,
    pub ops: *const TypeOps,
}

/// Descriptor for a single arm of a runtime variant (`#Tag(T1, ...)`).
#[repr(C)]
pub struct VariantArmOps {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub payloads_ptr: *const VariantPayloadOps,
    pub payloads_len: usize,
}

/// Descriptor table for a multi-arm structural variant or nominal ADT (`extra` pointer in `TypeOps`).
#[repr(C)]
pub struct VariantOpsDesc {
    pub arms_ptr: *const VariantArmOps,
    pub arms_len: usize,
    pub tag_offset: usize,
    pub payload_offset: usize,
    pub is_boxed: bool,
    pub alloc_size: usize,
    pub type_name_ptr: *const u8,
    pub type_name_len: usize,
    pub is_opaque: bool,
}

/// Descriptor for a single field of a record or tuple.
#[repr(C)]
pub struct RecordFieldOps {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub offset: usize,
    pub ops: *const TypeOps,
}

/// Descriptor table for a structural record, nominal record, or positional tuple.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RecordOpsDesc {
    pub fields_ptr: *const RecordFieldOps,
    pub fields_len: usize,
    pub type_name_ptr: *const u8,
    pub type_name_len: usize,
    pub is_tuple: bool,
    pub is_opaque: bool,
    pub is_boxed: bool,
    pub payload_offset: usize,
    pub alloc_size: usize,
}

/// Descriptor for a fixed-size array `[T; N]` (unboxed `<= 32B` or boxed `> 32B`).
#[repr(C)]
pub struct ArrayOpsDesc {
    pub elem_ops: *const TypeOps,
    pub len: usize,
    pub stride: usize,
    pub is_boxed: bool,
    pub payload_offset: usize,
    pub alloc_size: usize,
}

/// Descriptor for a nominal newtype (`type UserId = u64` or `opaque type Secret = Str`).
#[repr(C)]
pub struct NewtypeOpsDesc {
    pub inner_ops: *const TypeOps,
    pub type_name_ptr: *const u8,
    pub type_name_len: usize,
    pub is_opaque: bool,
    pub is_boxed: bool,
    pub payload_offset: usize,
    pub alloc_size: usize,
}

unsafe impl Sync for VariantPayloadOps {}
unsafe impl Send for VariantPayloadOps {}
unsafe impl Sync for VariantArmOps {}
unsafe impl Send for VariantArmOps {}
unsafe impl Sync for VariantOpsDesc {}
unsafe impl Send for VariantOpsDesc {}
unsafe impl Sync for RecordFieldOps {}
unsafe impl Send for RecordFieldOps {}
unsafe impl Sync for RecordOpsDesc {}
unsafe impl Send for RecordOpsDesc {}
unsafe impl Sync for ArrayOpsDesc {}
unsafe impl Send for ArrayOpsDesc {}
unsafe impl Sync for NewtypeOpsDesc {}
unsafe impl Send for NewtypeOpsDesc {}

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
            trace: crate::Trace::Plain,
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
    trace: crate::Trace::Plain,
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
    trace: crate::Trace::Buffer,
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
    trace: crate::Trace::Buffer,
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
    trace: crate::Trace::Plain,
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
        trace: crate::Trace::Vector,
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
        trace: crate::Trace::Map,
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
        trace: crate::Trace::Cell,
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

/// # Safety
/// The inner descriptor must be valid and outlive every use of the resulting operations.
pub unsafe fn make_nullable_ops(inner_ops: *const TypeOps, uses_niche: bool) -> TypeOps {
    let inner = unsafe { &*inner_ops };
    let (size, align) = if uses_niche {
        (inner.size, inner.align)
    } else {
        let val_off = align_up(1, inner.align);
        let sz = align_up(val_off + inner.size, inner.align);
        (sz, inner.align.max(1))
    };
    TypeOps {
        trace: crate::Trace::Nullable,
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

// -----------------------------------------------------------------------------
// Variant / Nominal ADT TypeOps (unboxed `<= 32B` and Perceus-boxed `> 32B` / recursive)
// -----------------------------------------------------------------------------

#[inline]
unsafe fn variant_base_ptr(slot: *const u8, desc: &VariantOpsDesc) -> *const u8 {
    if desc.is_boxed {
        unsafe { *(slot as *const *const u8) }
    } else {
        slot
    }
}

unsafe fn variant_drop_arm_payloads(base: *mut u8, desc: &VariantOpsDesc) {
    let tag = unsafe { *base.add(desc.tag_offset) } as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        let payload_base = unsafe { base.add(desc.payload_offset) };
        for i in 0..arm.payloads_len {
            let pf = unsafe { &*arm.payloads_ptr.add(i) };
            let pops = unsafe { &*pf.ops };
            unsafe { pops.drop_elem(payload_base.add(pf.offset)) };
        }
    }
}

unsafe extern "C" fn variant_dup(p: *const u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut BfHeader) };
        unsafe { bf_rt_rc_dup(obj) };
        return;
    }
    let tag = unsafe { *p.add(desc.tag_offset) } as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        let payload_base = unsafe { p.add(desc.payload_offset) };
        for i in 0..arm.payloads_len {
            let pf = unsafe { &*arm.payloads_ptr.add(i) };
            let pops = unsafe { &*pf.ops };
            unsafe { pops.dup_elem(payload_base.add(pf.offset)) };
        }
    }
}

unsafe extern "C" fn variant_drop(p: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut u8) };
        if obj.is_null() {
            return;
        }
        unsafe {
            crate::weak::release(obj.cast(), || {
                variant_drop_arm_payloads(obj, desc);
                bf_free(obj, desc.alloc_size);
            });
        }
        return;
    }
    unsafe { variant_drop_arm_payloads(p, desc) };
}

unsafe extern "C" fn variant_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let ba = unsafe { variant_base_ptr(a, desc) };
    let bb = unsafe { variant_base_ptr(b, desc) };
    // Never shortcut `ba == bb` because payloads may contain floats (`NaN != NaN`).
    let ta = unsafe { *ba.add(desc.tag_offset) };
    let tb = unsafe { *bb.add(desc.tag_offset) };
    if ta != tb {
        return 0;
    }
    let tag = ta as usize;
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        let pa = unsafe { ba.add(desc.payload_offset) };
        let pb = unsafe { bb.add(desc.payload_offset) };
        for i in 0..arm.payloads_len {
            let pf = unsafe { &*arm.payloads_ptr.add(i) };
            let pops = unsafe { &*pf.ops };
            if !unsafe { pops.eq_elem(pa.add(pf.offset), pb.add(pf.offset)) } {
                return 0;
            }
        }
    }
    1
}

unsafe extern "C" fn variant_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    let ba = unsafe { variant_base_ptr(a, desc) };
    let tag = unsafe { *ba.add(desc.tag_offset) } as usize;
    let mut h = SipHash13::new();
    if tag < desc.arms_len {
        let arm = unsafe { &*desc.arms_ptr.add(tag) };
        let name = unsafe { std::slice::from_raw_parts(arm.name_ptr, arm.name_len) };
        h.write(name);
        let pa = unsafe { ba.add(desc.payload_offset) };
        for i in 0..arm.payloads_len {
            let pf = unsafe { &*arm.payloads_ptr.add(i) };
            let pops = unsafe { &*pf.ops };
            let ph = unsafe { pops.hash_elem(pa.add(pf.offset)) };
            h.write_u64(ph);
        }
    }
    h.finish()
}

unsafe extern "C" fn variant_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    if desc.is_opaque && desc.type_name_len > 0 {
        let tname = unsafe {
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                desc.type_name_ptr,
                desc.type_name_len,
            ))
        };
        return alloc_str_from_rust(tname);
    }
    let ba = unsafe { variant_base_ptr(a, desc) };
    let tag = unsafe { *ba.add(desc.tag_offset) } as usize;
    if tag >= desc.arms_len {
        return alloc_str_from_rust("#<invalid>");
    }
    let arm = unsafe { &*desc.arms_ptr.add(tag) };
    let name = unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(arm.name_ptr, arm.name_len))
    };
    let mut arm_str = format!("#{name}");
    if arm.payloads_len > 0 {
        arm_str.push('(');
        let pa = unsafe { ba.add(desc.payload_offset) };
        for i in 0..arm.payloads_len {
            if i > 0 {
                arm_str.push_str(", ");
            }
            let pf = unsafe { &*arm.payloads_ptr.add(i) };
            let pops = unsafe { &*pf.ops };
            let ps = unsafe { pops.to_str_elem(pa.add(pf.offset)) };
            arm_str.push_str(unsafe { str_as_rust(ps) });
            unsafe { bf_rt_str_drop(ps) };
        }
        arm_str.push(')');
    }
    if desc.type_name_len > 0 {
        let tname = unsafe {
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                desc.type_name_ptr,
                desc.type_name_len,
            ))
        };
        alloc_str_from_rust(&format!("{tname}({arm_str})"))
    } else {
        alloc_str_from_rust(&arm_str)
    }
}

pub fn make_variant_ops(
    size: usize,
    align: usize,
    has_rc: bool,
    desc: *const VariantOpsDesc,
) -> TypeOps {
    TypeOps {
        trace: crate::Trace::Variant,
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

// -----------------------------------------------------------------------------
// Record, Nominal Record, and Tuple TypeOps (unboxed `<= 32B` and Perceus-boxed `> 32B` / recursive)
// -----------------------------------------------------------------------------

#[inline]
unsafe fn record_payload_ptr(slot: *const u8, desc: &RecordOpsDesc) -> *const u8 {
    if desc.is_boxed {
        let obj = unsafe { *(slot as *const *const u8) };
        unsafe { obj.add(desc.payload_offset) }
    } else {
        slot
    }
}

unsafe fn record_drop_fields(payload_base: *mut u8, desc: &RecordOpsDesc) {
    for i in 0..desc.fields_len {
        let f = unsafe { &*desc.fields_ptr.add(i) };
        let fops = unsafe { &*f.ops };
        unsafe { fops.drop_elem(payload_base.add(f.offset)) };
    }
}

unsafe extern "C" fn record_dup(p: *const u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut BfHeader) };
        unsafe { bf_rt_rc_dup(obj) };
        return;
    }
    for i in 0..desc.fields_len {
        let f = unsafe { &*desc.fields_ptr.add(i) };
        let fops = unsafe { &*f.ops };
        unsafe { fops.dup_elem(p.add(f.offset)) };
    }
}

unsafe extern "C" fn record_drop(p: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut u8) };
        if obj.is_null() {
            return;
        }
        unsafe {
            crate::weak::release(obj.cast(), || {
                record_drop_fields(obj.add(desc.payload_offset), desc);
                bf_free(obj, desc.alloc_size);
            });
        }
        return;
    }
    unsafe { record_drop_fields(p, desc) };
}

unsafe extern "C" fn record_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    let pa = unsafe { record_payload_ptr(a, desc) };
    let pb = unsafe { record_payload_ptr(b, desc) };
    // Never shortcut `pa == pb` because fields may contain floats (`NaN != NaN`).
    for i in 0..desc.fields_len {
        let f = unsafe { &*desc.fields_ptr.add(i) };
        let fops = unsafe { &*f.ops };
        if !unsafe { fops.eq_elem(pa.add(f.offset), pb.add(f.offset)) } {
            return 0;
        }
    }
    1
}

unsafe extern "C" fn record_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    let pa = unsafe { record_payload_ptr(a, desc) };
    let mut h = SipHash13::new();
    for i in 0..desc.fields_len {
        let f = unsafe { &*desc.fields_ptr.add(i) };
        let fops = unsafe { &*f.ops };
        let fh = unsafe { fops.hash_elem(pa.add(f.offset)) };
        h.write_u64(fh);
    }
    h.finish()
}

unsafe extern "C" fn record_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    if desc.is_opaque && desc.type_name_len > 0 {
        let tname = unsafe {
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                desc.type_name_ptr,
                desc.type_name_len,
            ))
        };
        return alloc_str_from_rust(tname);
    }
    let pa = unsafe { record_payload_ptr(a, desc) };
    let mut out = String::new();
    if desc.is_tuple {
        out.push('(');
        for i in 0..desc.fields_len {
            if i > 0 {
                out.push_str(", ");
            }
            let f = unsafe { &*desc.fields_ptr.add(i) };
            let fops = unsafe { &*f.ops };
            let fs = unsafe { fops.to_str_elem(pa.add(f.offset)) };
            out.push_str(unsafe { str_as_rust(fs) });
            unsafe { bf_rt_str_drop(fs) };
        }
        if desc.fields_len == 1 {
            out.push(',');
        }
        out.push(')');
    } else {
        if desc.type_name_len > 0 {
            let tname = unsafe {
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                    desc.type_name_ptr,
                    desc.type_name_len,
                ))
            };
            out.push_str(tname);
            out.push(' ');
        }
        if desc.fields_len == 0 {
            out.push_str("{}");
        } else {
            out.push_str("{ ");
            for i in 0..desc.fields_len {
                if i > 0 {
                    out.push_str(", ");
                }
                let f = unsafe { &*desc.fields_ptr.add(i) };
                let fname = unsafe {
                    std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                        f.name_ptr, f.name_len,
                    ))
                };
                let fops = unsafe { &*f.ops };
                let fs = unsafe { fops.to_str_elem(pa.add(f.offset)) };
                out.push_str(fname);
                out.push_str(": ");
                out.push_str(unsafe { str_as_rust(fs) });
                unsafe { bf_rt_str_drop(fs) };
            }
            out.push_str(" }");
        }
    }
    alloc_str_from_rust(&out)
}

pub fn make_record_ops(
    size: usize,
    align: usize,
    has_rc: bool,
    desc: *const RecordOpsDesc,
) -> TypeOps {
    TypeOps {
        trace: crate::Trace::Record,
        size,
        align,
        dup_fn: if has_rc { Some(record_dup) } else { None },
        drop_fn: if has_rc { Some(record_drop) } else { None },
        eq_fn: record_eq,
        hash_fn: record_hash,
        to_str_fn: record_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: desc as usize,
    }
}

// -----------------------------------------------------------------------------
// Fixed-Size Array `[T; N]` TypeOps (unboxed `<= 32B` and Perceus-boxed `> 32B`)
// -----------------------------------------------------------------------------

#[inline]
unsafe fn array_payload_ptr(slot: *const u8, desc: &ArrayOpsDesc) -> *const u8 {
    if desc.is_boxed {
        let obj = unsafe { *(slot as *const *const u8) };
        unsafe { obj.add(desc.payload_offset) }
    } else {
        slot
    }
}

unsafe extern "C" fn array_dup(p: *const u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut BfHeader) };
        unsafe { bf_rt_rc_dup(obj) };
        return;
    }
    let eops = unsafe { &*desc.elem_ops };
    if eops.dup_fn.is_some() {
        for i in 0..desc.len {
            unsafe { eops.dup_elem(p.add(i * desc.stride)) };
        }
    }
}

unsafe extern "C" fn array_drop(p: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    let eops = unsafe { &*desc.elem_ops };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut u8) };
        if obj.is_null() {
            return;
        }
        unsafe {
            crate::weak::release(obj.cast(), || {
                if eops.drop_fn.is_some() {
                    let base = obj.add(desc.payload_offset);
                    for i in 0..desc.len {
                        eops.drop_elem(base.add(i * desc.stride));
                    }
                }
                bf_free(obj, desc.alloc_size);
            });
        }
        return;
    }
    if eops.drop_fn.is_some() {
        for i in 0..desc.len {
            unsafe { eops.drop_elem(p.add(i * desc.stride)) };
        }
    }
}

unsafe extern "C" fn array_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    let pa = unsafe { array_payload_ptr(a, desc) };
    let pb = unsafe { array_payload_ptr(b, desc) };
    let eops = unsafe { &*desc.elem_ops };
    for i in 0..desc.len {
        if !unsafe { eops.eq_elem(pa.add(i * desc.stride), pb.add(i * desc.stride)) } {
            return 0;
        }
    }
    1
}

unsafe extern "C" fn array_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    let pa = unsafe { array_payload_ptr(a, desc) };
    let eops = unsafe { &*desc.elem_ops };
    let mut h = SipHash13::new();
    h.write_u64(desc.len as u64);
    for i in 0..desc.len {
        h.write_u64(unsafe { eops.hash_elem(pa.add(i * desc.stride)) });
    }
    h.finish()
}

unsafe extern "C" fn array_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    let pa = unsafe { array_payload_ptr(a, desc) };
    let eops = unsafe { &*desc.elem_ops };
    let mut out = String::from("[");
    for i in 0..desc.len {
        if i > 0 {
            out.push_str(", ");
        }
        let es = unsafe { eops.to_str_elem(pa.add(i * desc.stride)) };
        out.push_str(unsafe { str_as_rust(es) });
        unsafe { bf_rt_str_drop(es) };
    }
    out.push(']');
    alloc_str_from_rust(&out)
}

pub fn make_array_ops(
    size: usize,
    align: usize,
    has_rc: bool,
    desc: *const ArrayOpsDesc,
) -> TypeOps {
    TypeOps {
        trace: crate::Trace::Array,
        size,
        align,
        dup_fn: if has_rc { Some(array_dup) } else { None },
        drop_fn: if has_rc { Some(array_drop) } else { None },
        eq_fn: array_eq,
        hash_fn: array_hash,
        to_str_fn: array_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: desc as usize,
    }
}

// -----------------------------------------------------------------------------
// Nominal Newtype TypeOps (`type UserId = u64`, `opaque type Secret = Str`, recursive newtype)
// -----------------------------------------------------------------------------

#[inline]
unsafe fn newtype_inner_ptr(slot: *const u8, desc: &NewtypeOpsDesc) -> *const u8 {
    if desc.is_boxed {
        let obj = unsafe { *(slot as *const *const u8) };
        unsafe { obj.add(desc.payload_offset) }
    } else {
        slot
    }
}

unsafe extern "C" fn newtype_dup(p: *const u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const NewtypeOpsDesc) };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut BfHeader) };
        unsafe { bf_rt_rc_dup(obj) };
        return;
    }
    let iops = unsafe { &*desc.inner_ops };
    unsafe { iops.dup_elem(p) };
}

unsafe extern "C" fn newtype_drop(p: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const NewtypeOpsDesc) };
    let iops = unsafe { &*desc.inner_ops };
    if desc.is_boxed {
        let obj = unsafe { *(p as *const *mut u8) };
        if obj.is_null() {
            return;
        }
        unsafe {
            crate::weak::release(obj.cast(), || {
                iops.drop_elem(obj.add(desc.payload_offset));
                bf_free(obj, desc.alloc_size);
            });
        }
        return;
    }
    unsafe { iops.drop_elem(p) };
}

unsafe extern "C" fn newtype_eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
    let desc = unsafe { &*((*ops).extra as *const NewtypeOpsDesc) };
    let pa = unsafe { newtype_inner_ptr(a, desc) };
    let pb = unsafe { newtype_inner_ptr(b, desc) };
    let iops = unsafe { &*desc.inner_ops };
    if unsafe { iops.eq_elem(pa, pb) } { 1 } else { 0 }
}

unsafe extern "C" fn newtype_hash(a: *const u8, ops: *const TypeOps) -> u64 {
    let desc = unsafe { &*((*ops).extra as *const NewtypeOpsDesc) };
    let pa = unsafe { newtype_inner_ptr(a, desc) };
    let iops = unsafe { &*desc.inner_ops };
    unsafe { iops.hash_elem(pa) }
}

unsafe extern "C" fn newtype_to_str(a: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
    let desc = unsafe { &*((*ops).extra as *const NewtypeOpsDesc) };
    let tname = unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(
            desc.type_name_ptr,
            desc.type_name_len,
        ))
    };
    if desc.is_opaque {
        return alloc_str_from_rust(tname);
    }
    let pa = unsafe { newtype_inner_ptr(a, desc) };
    let iops = unsafe { &*desc.inner_ops };
    let inner_s = unsafe { iops.to_str_elem(pa) };
    let res = alloc_str_from_rust(&format!("{tname}({})", unsafe { str_as_rust(inner_s) }));
    unsafe { bf_rt_str_drop(inner_s) };
    res
}

pub fn make_newtype_ops(
    size: usize,
    align: usize,
    has_rc: bool,
    desc: *const NewtypeOpsDesc,
) -> TypeOps {
    TypeOps {
        trace: crate::Trace::Newtype,
        size,
        align,
        dup_fn: if has_rc { Some(newtype_dup) } else { None },
        drop_fn: if has_rc { Some(newtype_drop) } else { None },
        eq_fn: newtype_eq,
        hash_fn: newtype_hash,
        to_str_fn: newtype_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: desc as usize,
    }
}

// -----------------------------------------------------------------------------
// Boxed Composite / Variant Perceus Drop, FBIP Reuse, and Array CoW Runtime Hooks
// -----------------------------------------------------------------------------

/// Allocates a boxed composite/variant cell (`header = 1`), reusing `token` in-place when non-null
/// (zero `mimalloc` allocation, increments `fbip_reuses`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_box_alloc_reuse(
    token: *mut u8,
    size: usize,
    align: usize,
) -> *mut u8 {
    if !token.is_null() {
        bf_rt_record_fbip_reuse();
        unsafe { *(token as *mut i64) = 1 };
        return token;
    }
    let p = unsafe { bf_alloc(size, align) };
    unsafe { *(p as *mut i64) = 1 };
    p
}

/// Drops any Perceus-boxed composite/variant/nominal pointer (null-safe for `0x0` null niche).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_box_drop(ptr: *mut u8, ops: *const TypeOps) {
    if ptr.is_null() {
        return;
    }
    let mut slot = ptr;
    unsafe { (*ops).drop_elem(&mut slot as *mut *mut u8 as *mut u8) };
}

/// FBIP `drop_reuse` for a boxed record or nominal record: drops children and returns `ptr` as a
/// reuse token if `header == 1`, else decrements `header` and returns null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_boxed_record_drop_reuse(
    ptr: *mut u8,
    ops: *const TypeOps,
) -> *mut u8 {
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let desc = unsafe { &*((*ops).extra as *const RecordOpsDesc) };
    if unsafe { crate::weak::header(ptr.cast()) } == 1 {
        unsafe { record_drop_fields(ptr.add(desc.payload_offset), desc) };
        ptr
    } else {
        let mut obj = ptr;
        unsafe { record_drop((&raw mut obj).cast(), ops) };
        ptr::null_mut()
    }
}

/// FBIP `drop_reuse` for a boxed variant or nominal ADT: drops active arm payloads and returns
/// `ptr` as a reuse token if `header == 1`, else decrements `header` and returns null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_boxed_variant_drop_reuse(
    ptr: *mut u8,
    ops: *const TypeOps,
) -> *mut u8 {
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let desc = unsafe { &*((*ops).extra as *const VariantOpsDesc) };
    if unsafe { crate::weak::header(ptr.cast()) } == 1 {
        unsafe { variant_drop_arm_payloads(ptr, desc) };
        ptr
    } else {
        let mut obj = ptr;
        unsafe { variant_drop((&raw mut obj).cast(), ops) };
        ptr::null_mut()
    }
}

/// Out-of-bounds trap for fixed-size array indexing (`arr[i]` / `arr[i] = v`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_array_oob_trap(idx: usize, len: usize) -> ! {
    crate::panic_str(&format!(
        "array index out of bounds: index {idx} >= length {len}"
    ))
}

/// CoW element write `arr[idx] = val` on a Perceus-boxed fixed-size array `[T; N]` (`> 32B`).
/// Takes ownership of `arr_ptr` and `val` (moves `*val` into slot); panics on OOB.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_boxed_array_cow_write(
    arr_ptr: *mut u8,
    idx: usize,
    val: *const u8,
    ops: *const TypeOps,
) -> *mut u8 {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    if idx >= desc.len {
        bf_rt_array_oob_trap(idx, desc.len);
    }
    let eops = unsafe { &*desc.elem_ops };
    let hdr = unsafe { crate::weak::header(arr_ptr.cast()) };
    if hdr == 1 {
        let slot = unsafe { arr_ptr.add(desc.payload_offset + idx * desc.stride) };
        unsafe {
            eops.drop_elem(slot);
            if eops.size > 0 {
                ptr::copy_nonoverlapping(val, slot, eops.size);
            }
        }
        arr_ptr
    } else {
        let new_ptr = unsafe { bf_alloc(desc.alloc_size, eops.align.max(8)) };
        unsafe {
            *(new_ptr as *mut i64) = 1;
            let src_base = arr_ptr.add(desc.payload_offset);
            let dst_base = new_ptr.add(desc.payload_offset);
            if desc.len > 0 && desc.stride > 0 {
                ptr::copy_nonoverlapping(src_base, dst_base, desc.len * desc.stride);
            }
            for i in 0..desc.len {
                if i == idx {
                    if eops.size > 0 {
                        ptr::copy_nonoverlapping(val, dst_base.add(i * desc.stride), eops.size);
                    }
                } else {
                    eops.dup_elem(dst_base.add(i * desc.stride));
                }
            }
            bf_rt_box_drop(arr_ptr, ops);
        }
        new_ptr
    }
}

/// Allocates a Perceus-boxed fixed-size array `[val; N]` (`> 32B`), evaluating `elem` once:
/// moves `*elem_ptr` into slot 0 and copies + `dup`s slots `1..len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_boxed_array_repeat(
    elem_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut u8 {
    let desc = unsafe { &*((*ops).extra as *const ArrayOpsDesc) };
    let eops = unsafe { &*desc.elem_ops };
    let new_ptr = unsafe { bf_alloc(desc.alloc_size, eops.align.max(8)) };
    unsafe {
        *(new_ptr as *mut i64) = 1;
        let dst_base = new_ptr.add(desc.payload_offset);
        if desc.len > 0 && eops.size > 0 {
            ptr::copy_nonoverlapping(elem_ptr, dst_base, eops.size);
            for i in 1..desc.len {
                let slot = dst_base.add(i * desc.stride);
                ptr::copy_nonoverlapping(elem_ptr, slot, eops.size);
                eops.dup_elem(slot);
            }
        }
    }
    new_ptr
}

/// Slices `dst_desc.len` elements starting at `start` from `src_slot` (boxed or unboxed array)
/// into a freshly allocated Perceus-boxed array `[T; dst_len]` (`> 32B`), `dup`ing each element.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_boxed_array_slice(
    src_slot: *const u8,
    start: usize,
    src_ops: *const TypeOps,
    dst_ops: *const TypeOps,
) -> *mut u8 {
    let sdesc = unsafe { &*((*src_ops).extra as *const ArrayOpsDesc) };
    let ddesc = unsafe { &*((*dst_ops).extra as *const ArrayOpsDesc) };
    let eops = unsafe { &*ddesc.elem_ops };
    let src_base = unsafe { array_payload_ptr(src_slot, sdesc) };
    let new_ptr = unsafe { bf_alloc(ddesc.alloc_size, eops.align.max(8)) };
    unsafe {
        *(new_ptr as *mut i64) = 1;
        let dst_base = new_ptr.add(ddesc.payload_offset);
        if ddesc.len > 0 && ddesc.stride > 0 {
            ptr::copy_nonoverlapping(
                src_base.add(start * sdesc.stride),
                dst_base,
                ddesc.len * ddesc.stride,
            );
            if eops.dup_fn.is_some() {
                for i in 0..ddesc.len {
                    eops.dup_elem(dst_base.add(i * ddesc.stride));
                }
            }
        }
    }
    new_ptr
}

// -----------------------------------------------------------------------------
// First-Class Functions & Closure Environments (`{ fn_ptr, env_ptr }`)
// -----------------------------------------------------------------------------

/// Header at offset 0..24 of every Perceus heap-allocated closure environment or immortal
/// `.rodata` named-function metadata descriptor (`header == 0`).
#[repr(C)]
pub struct BfClosureEnvHeader {
    pub header: i64,
    /// `TypeOps` whose `drop_fn` drops captured fields and frees the env box (null when immortal).
    pub env_ops: *const TypeOps,
    /// Immortal `BfStr` pointer for named function values (`"<fn name>"`), or null for `"<closure>"`.
    pub name_str: *mut BfBufHeader,
}

/// Layout descriptor for a capturing closure's environment fields (offsets are relative to env base).
#[repr(C)]
pub struct ClosureEnvOpsDesc {
    pub alloc_size: usize,
    pub fields_ptr: *const RecordFieldOps,
    pub fields_len: usize,
}

unsafe extern "C" fn closure_env_drop_fields_and_free(env_ptr: *mut u8, ops: *const TypeOps) {
    let desc = unsafe { &*((*ops).extra as *const ClosureEnvOpsDesc) };
    let fields = unsafe { std::slice::from_raw_parts(desc.fields_ptr, desc.fields_len) };
    for f in fields {
        let fops = unsafe { &*f.ops };
        unsafe { fops.drop_elem(env_ptr.add(f.offset)) };
    }
    unsafe { bf_free(env_ptr, desc.alloc_size) };
}

unsafe extern "C" fn closure_env_dummy_eq(_: *const u8, _: *const u8, _: *const TypeOps) -> u8 {
    0
}
unsafe extern "C" fn closure_env_dummy_hash(_: *const u8, _: *const TypeOps) -> u64 {
    0
}
unsafe extern "C" fn closure_env_dummy_to_str(_: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    alloc_str_from_rust("<closure>")
}

pub fn make_closure_env_ops(desc: *const ClosureEnvOpsDesc) -> TypeOps {
    TypeOps {
        trace: crate::Trace::Plain,
        size: std::mem::size_of::<*mut u8>(),
        align: std::mem::align_of::<*mut u8>(),
        dup_fn: None,
        drop_fn: Some(closure_env_drop_fields_and_free),
        eq_fn: closure_env_dummy_eq,
        hash_fn: closure_env_dummy_hash,
        to_str_fn: closure_env_dummy_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: desc as usize,
    }
}

/// Drops a closure / function-value `env_ptr` (null-safe for captureless closures and
/// immortal-safe for `header == 0` named-function `.rodata` descriptors).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_closure_drop(env_ptr: *mut u8) {
    if env_ptr.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(env_ptr.cast(), || {
            let env_hdr = &*(env_ptr as *const BfClosureEnvHeader);
            if !env_hdr.env_ops.is_null() {
                (*env_hdr.env_ops).drop_elem(env_ptr);
            }
        });
    }
}

/// Formats a first-class function or closure value (`"<fn name>"` or `"<closure>"`, `LANGUAGE.md §3.1`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_fn_to_str(env_ptr: *const u8) -> *mut BfBufHeader {
    if env_ptr.is_null() {
        return alloc_str_from_rust("<closure>");
    }
    let env_hdr = unsafe { &*(env_ptr as *const BfClosureEnvHeader) };
    if env_hdr.name_str.is_null() {
        alloc_str_from_rust("<closure>")
    } else {
        let name = unsafe { str_as_rust(env_hdr.name_str) };
        alloc_str_from_rust(&format!("<fn {name}>"))
    }
}

unsafe extern "C" fn fn_val_dup(p: *const u8, _: *const TypeOps) {
    let env = unsafe { *(p.add(8) as *const *mut BfHeader) };
    unsafe { bf_rt_rc_dup(env) };
}

unsafe extern "C" fn fn_val_drop(p: *mut u8, _: *const TypeOps) {
    let env = unsafe { *(p.add(8) as *const *mut u8) };
    unsafe { bf_rt_closure_drop(env) };
}

unsafe extern "C" fn fn_val_eq(a: *const u8, b: *const u8, _: *const TypeOps) -> u8 {
    let fa = unsafe { *(a as *const usize) };
    let ea = unsafe { *(a.add(8) as *const usize) };
    let fb = unsafe { *(b as *const usize) };
    let eb = unsafe { *(b.add(8) as *const usize) };
    if fa == fb && ea == eb { 1 } else { 0 }
}

unsafe extern "C" fn fn_val_hash(a: *const u8, _: *const TypeOps) -> u64 {
    let fa = unsafe { *(a as *const u64) };
    let ea = unsafe { *(a.add(8) as *const u64) };
    let mut h = SipHash13::new();
    h.write_u64(fa);
    h.write_u64(ea);
    h.finish()
}

unsafe extern "C" fn fn_val_to_str(a: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
    let env = unsafe { *(a.add(8) as *const *const u8) };
    unsafe { bf_rt_fn_to_str(env) }
}

/// Weak values carry the target's extra words without owning them.
/// Only byte views add identity components. A vtable is dispatch data.
pub fn make_weak_ops(size: usize) -> TypeOps {
    use crate::weak::*;
    unsafe extern "C" fn dup(p: *const u8, _: *const TypeOps) {
        unsafe { bf_rt_weak_dup(*p.cast::<usize>()) }
    }
    unsafe extern "C" fn drop_value(p: *mut u8, _: *const TypeOps) {
        unsafe { bf_rt_weak_drop(*p.cast::<usize>()) }
    }
    unsafe extern "C" fn display(p: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
        let alive = unsafe { bf_rt_weak_is_alive(*p.cast::<usize>()) };
        alloc_str_from_rust(if alive != 0 {
            "<Weak: alive>"
        } else {
            "<Weak: dead>"
        })
    }
    unsafe extern "C" fn eq(a: *const u8, b: *const u8, ops: *const TypeOps) -> u8 {
        let words = if unsafe { (*ops).size } == 24 { 3 } else { 1 };
        u8::from((0..words).all(|i| unsafe { *a.cast::<u64>().add(i) == *b.cast::<u64>().add(i) }))
    }
    unsafe extern "C" fn hash(p: *const u8, ops: *const TypeOps) -> u64 {
        let words = if unsafe { (*ops).size } == 24 { 3 } else { 1 };
        let mut h = SipHash13::new();
        for i in 0..words {
            h.write_u64(unsafe { *p.cast::<u64>().add(i) });
        }
        h.finish()
    }
    TypeOps {
        trace: crate::Trace::Weak,
        size,
        align: 8,
        dup_fn: Some(dup),
        drop_fn: Some(drop_value),
        eq_fn: eq,
        hash_fn: hash,
        to_str_fn: display,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: 0,
    }
}

/// Dynamic values store the managed environment first (the null niche).
pub fn make_dyn_ops() -> TypeOps {
    unsafe extern "C" fn dup(p: *const u8, _: *const TypeOps) {
        unsafe { bf_rt_rc_dup(*(p as *const *mut BfHeader)) }
    }
    unsafe extern "C" fn drop_value(p: *mut u8, _: *const TypeOps) {
        unsafe { bf_rt_closure_drop(*(p as *const *mut u8)) }
    }
    unsafe extern "C" fn display(p: *const u8, _: *const TypeOps) -> *mut BfBufHeader {
        unsafe { bf_rt_fn_to_str(*(p as *const *const u8)) }
    }
    TypeOps {
        trace: crate::Trace::Dynamic,
        dup_fn: Some(dup),
        drop_fn: Some(drop_value),
        to_str_fn: display,
        ..make_fn_ops()
    }
}

pub fn make_fn_ops() -> TypeOps {
    TypeOps {
        trace: crate::Trace::Function,
        size: 16,
        align: 8,
        dup_fn: Some(fn_val_dup),
        drop_fn: Some(fn_val_drop),
        eq_fn: fn_val_eq,
        hash_fn: fn_val_hash,
        to_str_fn: fn_val_to_str,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: 0,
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
