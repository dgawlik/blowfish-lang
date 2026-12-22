//! Runtime `TypeOps` descriptor construction shared by the compiler and native runtimes.
//!
//! Translates lowered Blowfish [`IrType`]s, nominal [`IrTypeDef`] tables, and closure capture
//! layouts into immutable C-ABI [`TypeOps`] descriptor graphs used for reference counting,
//! structural equality, hashing, string formatting, and `repr_c` field marshaling.
//!
//! # Key Abstractions
//!
//! - [`mem_layout`], [`composite_field_offsets`], and [`variant_payload_layout`]: layout helpers
//!   that mirror `bf-hir::layout` and `bf-ir::ir` so runtime descriptor offsets match generated
//!   machine code exactly.
//! - [`TypeOpsArena`]: memoizing owner of heap-allocated [`TypeOps`] and auxiliary descriptor
//!   tables (`RecordOpsDesc`, `VariantOpsDesc`, `ArrayOpsDesc`, `NewtypeOpsDesc`,
//!   `ClosureEnvOpsDesc`) with stable addresses for the lifetime of a JIT session or process.
//!   Cyclic nominal types are supported by pre-allocating and caching a placeholder slot before
//!   recursing into fields or ADT arm payloads.
//! - [`Recipe`] and [`NativeDescriptors`]: process-independent metadata emitted by `bf-codegen`
//!   and rehydrated once at startup in `bf-standalone` executables and `bf-staticlib` archives.
//! - [`bf_rt_c_field`]: C-ABI bridge that copies `repr_c` fields between standalone Blowfish
//!   values and inline embedded struct/array storage.

use crate as bf_rt;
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
use std::collections::{BTreeMap, HashMap};
use std::ptr;

/// Returns `(size, align)` in bytes for `ty` by delegating to [`IrType::mem_layout`].
pub fn mem_layout(ty: &IrType) -> (usize, usize) {
    ty.mem_layout()
}

/// Computes C-style aligned layout for an ordered sequence of record fields or variant payloads.
///
/// Each element is aligned to its own alignment (clamped to at least `1`), and the total size is
/// rounded up to the maximum alignment across all elements.
///
/// # Returns
///
/// `(offsets, total_size, max_align)` where `offsets[i]` is the byte offset of `fields[i]`.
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

/// Computes `(max_payload_size, max_payload_align)` across all arms of a `Variant` or `Adt`.
///
/// Arms with no payloads contribute size `0` and alignment `1`, so an empty or all-unit enum
/// yields `(0, 1)`.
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

/// Arena owning dynamically synthesized [`TypeOps`] descriptors for all composite and nominal
/// [`IrType`]s used during a JIT session or native process.
///
/// # Invariants
///
/// - Every returned `*const TypeOps` points either to a `'static` primitive singleton or to a
///   `Box`-allocated entry stored inside one of this arena's `owned_*` vectors, keeping all
///   addresses stable even as the vectors grow.
/// - Sub-descriptor tables (`*_descs`, `*_fields`, `*_arms`, `*_payloads`) and interned UTF-8
///   names (`owned_strings`) live as long as `self`, so pointers embedded inside `TypeOps`
///   remain valid until the arena is dropped.
/// - Cyclic recursive nominal types terminate by pre-allocating a stable `Box<TypeOps>` slot in
///   `cache` via [`Self::alloc_placeholder`] before recursing into fields or ADT arm payloads.
/// - After construction finishes and descriptors are published to generated code or worker
///   threads, descriptors are treated as immutable.
#[derive(Default)]
#[allow(clippy::vec_box)] // Descriptor addresses must survive arena growth.
pub struct TypeOpsArena {
    /// Memoization table from lowered `IrType` to its canonical descriptor pointer.
    cache: HashMap<IrType, *const TypeOps>,
    /// Heap-boxed `TypeOps` nodes whose addresses remain pinned across vector reallocations.
    owned_ops: Vec<Box<TypeOps>>,
    /// Backing storage for `VariantOpsDesc` structs referenced by `TypeOps::extra`.
    owned_variant_descs: Vec<Box<VariantOpsDesc>>,
    /// Backing storage for per-variant arm metadata slices.
    owned_variant_arms: Vec<Box<[VariantArmOps]>>,
    /// Backing storage for per-arm payload field metadata slices.
    owned_variant_payloads: Vec<Box<[VariantPayloadOps]>>,
    /// Backing storage for `RecordOpsDesc` structs (records, tuples, and inline `repr_c` views).
    owned_record_descs: Vec<Box<RecordOpsDesc>>,
    /// Backing storage for record, tuple, and closure-environment field tables.
    owned_record_fields: Vec<Box<[RecordFieldOps]>>,
    /// Backing storage for fixed-size `ArrayOpsDesc` structs.
    owned_array_descs: Vec<Box<ArrayOpsDesc>>,
    /// Backing storage for nominal `NewtypeOpsDesc` structs.
    owned_newtype_descs: Vec<Box<NewtypeOpsDesc>>,
    /// Backing storage for `ClosureEnvOpsDesc` structs.
    owned_closure_env_descs: Vec<Box<ClosureEnvOpsDesc>>,
    /// Arena-owned UTF-8 byte slices backing type, field, and variant-arm names.
    owned_strings: Vec<Box<[u8]>>,
}

// SAFETY: Every raw pointer held by `TypeOpsArena` targets either a `'static` immutable runtime
// singleton or a heap allocation exclusively owned by this arena. Once constructed, descriptors
// are only read across threads (for example via `WorkerLease` / `NativeDescriptors`).
unsafe impl Send for TypeOpsArena {}
unsafe impl Sync for TypeOpsArena {}

impl TypeOpsArena {
    /// Builds an unboxed inline descriptor for a field embedded inside a `repr_c` record.
    ///
    /// Inline descriptors reuse the ordinary record's field table while clearing boxing flags and
    /// header offsets so runtime traversal never dereferences or frees a nested heap box. Fixed
    /// arrays are rebuilt with the element's inline stride so indexing matches the flat C layout.
    fn inline_ops(&mut self, t: &IrType, defs: &[IrTypeDef]) -> *const TypeOps {
        unsafe {
            if let IrType::Array(v, len) = t {
                let elem_ops = self.inline_ops(v, defs);
                let stride = (*elem_ops).size;
                let desc = Box::new(ArrayOpsDesc {
                    elem_ops,
                    len: *len,
                    stride,
                    is_boxed: false,
                    payload_offset: 0,
                    alloc_size: 0,
                });
                let p = &*desc as *const _;
                self.owned_array_descs.push(desc);
                return self.alloc_ops(make_array_ops(stride * len, (*elem_ops).align, false, p));
            }
            let base = self.get_or_build(t, defs);
            if matches!(t, IrType::Nominal(_)) && t.is_boxed() {
                let d = &*((*base).extra as *const RecordOpsDesc);
                let fs = std::slice::from_raw_parts(d.fields_ptr, d.fields_len);
                let align = fs.iter().map(|f| (*f.ops).align).max().unwrap_or(1);
                let size = align_up(
                    fs.iter()
                        .map(|f| f.offset + (*f.ops).size)
                        .max()
                        .unwrap_or(0),
                    align,
                );
                let desc = Box::new(RecordOpsDesc {
                    is_boxed: false,
                    payload_offset: 0,
                    alloc_size: 0,
                    ..*d
                });
                let p = &*desc as *const _;
                self.owned_record_descs.push(desc);
                return self.alloc_ops(make_record_ops(size, align, false, p));
            }
            base
        }
    }

    /// Copies `s` into an arena-owned UTF-8 byte slice and returns its raw `(ptr, len)` pair.
    ///
    /// Empty strings return `(ptr::null(), 0)` without allocating.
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

    /// Allocates and caches a placeholder `TypeOps` slot for a nominal type before recursing into
    /// its fields or variant arms.
    ///
    /// Populating exact `size`, `align`, and non-`None` placeholder `dup_fn`/`drop_fn` hooks when
    /// `def.has_rc` is true is required up front so wrapper builders like `make_nullable_ops`
    /// (for example `Node?` inside `type Node = { next: Node? }`) compute accurate sizes and
    /// preserve reference-counting hooks before the final descriptor overwrites the slot.
    fn alloc_placeholder(&mut self, ty: &IrType, def: &IrTypeDef) -> *mut TypeOps {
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

    /// Constructs the [`TypeOps`] value and arena-owned [`VariantOpsDesc`] tables for a
    /// structural variant or nominal ADT.
    ///
    /// Arm iteration order follows `BTreeMap` ordering so discriminants match the compiler's
    /// canonical tag assignment.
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

    /// Builds a [`TypeOps`] descriptor whose `drop_elem` drops all captured fields of a closure
    /// environment box and frees the env allocation (`BfClosureEnvHeader` + captures).
    ///
    /// Unlike [`Self::get_or_build`], closure environment descriptors are not keyed in `cache`
    /// because callers deduplicate them by [`Recipe::Environment`].
    ///
    /// # Arguments
    ///
    /// * `captures` - Ordered types of values captured by the closure.
    /// * `type_defs` - Nominal type definitions referenced by any captured type.
    ///
    /// # Returns
    ///
    /// Arena-owned descriptor pointer valid for the lifetime of `self`.
    pub fn build_closure_env_ops(
        &mut self,
        captures: &[IrType],
        type_defs: &[IrTypeDef],
    ) -> *const TypeOps {
        let (offsets, _, alloc_size) = bf_ir::compute_closure_env_layout(captures);
        let mut rf_vec = Vec::with_capacity(captures.len());
        for (cty, off) in captures.iter().zip(offsets) {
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

    /// Returns the canonical, arena-owned [`TypeOps`] pointer for `ty`, building and caching it
    /// on first request.
    ///
    /// Primitives reuse `'static` runtime singletons; structural types are memoized by `ty`;
    /// `CheckedOverflow` lowers to a two-arm `Ok`/`Overflow` structural variant; and recursive
    /// `Nominal` types resolve cycles by overwriting a pre-cached placeholder slot in place.
    ///
    /// # Arguments
    ///
    /// * `ty` - Lowered IR type requiring a runtime descriptor.
    /// * `type_defs` - Program's nominal type definitions indexed by `IrNominalRef::id`.
    ///
    /// # Returns
    ///
    /// Stable pointer to a [`TypeOps`] descriptor valid for the lifetime of `self`.
    ///
    /// # Panics
    ///
    /// Panics if a `Nominal` type references an out-of-bounds index in `type_defs`.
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
            IrType::RawPtr(_) => OPS_U64 as *const TypeOps,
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
                // SAFETY: `inner_ops` is either a `'static` singleton or an arena-owned slot that
                // outlives this descriptor; for cyclic nominals it already holds exact size/align
                // and placeholder RC hooks.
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
                // Pre-allocate and cache the stable `Box<TypeOps>` slot before recursing into
                // fields or arms so cyclic recursive types (`List`, `Tree`, `Node`) terminate.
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
                            // `repr_c` structs embed nested records and arrays directly instead of
                            // storing Perceus box pointers.
                            let fops = if def.repr_c {
                                self.inline_ops(&f.ty, type_defs)
                            } else {
                                self.get_or_build(&f.ty, type_defs)
                            };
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
                        make_record_ops(def.size as usize, def.align as usize, def.has_rc, desc_ptr)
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
                // SAFETY: `slot_ptr` points to the heap-boxed `TypeOps` already registered in
                // `self.owned_ops` and `self.cache`; overwriting it patches the placeholder for
                // every recursive back-edge that captured this address.
                unsafe { *slot_ptr = final_ops };
                return slot_ptr as *const TypeOps;
            }
            IrType::Range(kind, Some(elem)) => {
                let e_ops = self.get_or_build(elem, type_defs);
                let (sz, align) = mem_layout(ty);
                // Pack range shape into `TypeOps::extra`:
                // bit 0 = has_start, bit 1 = has_end, bit 2 = inclusive.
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
                let flags = (has_start as usize)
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

    /// Moves `ops` into a heap `Box` owned by `self` and returns its stable raw pointer.
    fn alloc_ops(&mut self, ops: TypeOps) -> *const TypeOps {
        let boxed = Box::new(ops);
        let ptr = &*boxed as *const TypeOps;
        self.owned_ops.push(boxed);
        ptr
    }
}

/// Equality callback for non-empty `Range` values described by `TypeOps`.
///
/// Compares the first stored endpoint (start or end) and, when both endpoint flags (`extra & 3`)
/// are set, the second endpoint located at byte offset `inner.size`.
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

/// Hash callback for non-empty `Range` values described by `TypeOps`.
///
/// Mixes the packed range-kind flags (`o.extra`) before the endpoint hashes so ranges sharing
/// endpoints with different kinds (for example `1..5` vs `1..=5`) hash distinctly.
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

/// Formatting callback for non-empty `Range` values, producing `"<start>..<end>"` or
/// `"<start>..=<end>"` with omitted bounds rendered as empty strings.
///
/// Temporary endpoint strings returned by `inner.to_str_elem` are dropped after copying into Rust
/// `String`s.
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

/// Serializable instruction describing a single entry in a native descriptor table.
///
/// Native objects reference descriptors by process-independent integer indices; at process startup
/// [`NativeDescriptors::load`] replays each `Recipe` to materialize runtime pointers.
#[derive(serde::Serialize, serde::Deserialize, Hash, Eq, PartialEq, Clone)]
pub enum Recipe {
    /// Materializes a [`TypeOps`] descriptor for a value type via [`TypeOpsArena::get_or_build`].
    Value(IrType),
    /// Materializes a closure-environment descriptor via [`TypeOpsArena::build_closure_env_ops`].
    Environment(Vec<IrType>),
    /// Resolves to the process-wide [`bf_rt::WorkerLease`] pointer keeping the arena alive.
    Lease,
}

/// Process-lifetime table of reconstructed descriptor and lease pointers loaded from serialized
/// native program metadata (`bf_program_metadata`).
pub struct NativeDescriptors {
    /// Shared lease keeping the backing [`TypeOpsArena`] alive for all worker threads.
    _lease: std::sync::Arc<bf_rt::WorkerLease>,
    /// Resolved raw pointer addresses (`*const TypeOps` or `*const WorkerLease`) indexed by recipe ID.
    pointers: Vec<usize>,
}

impl NativeDescriptors {
    /// Deserializes `(Vec<IrTypeDef>, Vec<Recipe>)` JSON metadata and reconstructs the immutable
    /// descriptor graph in a fresh [`TypeOpsArena`].
    ///
    /// # Arguments
    ///
    /// * `bytes` - UTF-8 JSON payload matching the tuple produced by `bf-codegen`.
    ///
    /// # Returns
    ///
    /// A table holding resolved pointers for every recipe and retaining the owning arena via
    /// [`bf_rt::WorkerLease`].
    ///
    /// # Panics
    ///
    /// Panics if `bytes` cannot be deserialized as `(Vec<IrTypeDef>, Vec<Recipe>)`.
    pub fn load(bytes: &[u8]) -> Self {
        let (defs, recipes): (Vec<IrTypeDef>, Vec<Recipe>) =
            serde_json::from_slice(bytes).expect("native metadata");
        let mut arena = TypeOpsArena::default();
        let lease = std::sync::Arc::new(bf_rt::WorkerLease::new());
        let pointers = recipes
            .iter()
            .map(|r| match r {
                Recipe::Value(t) => arena.get_or_build(t, &defs) as usize,
                Recipe::Environment(ts) => arena.build_closure_env_ops(ts, &defs) as usize,
                Recipe::Lease => std::sync::Arc::as_ptr(&lease) as usize,
            })
            .collect();
        // Publish the completed arena into the fresh lease so workers share its lifetime.
        assert!(lease.set(Box::new(arena)).is_ok());
        Self {
            _lease: lease,
            pointers,
        }
    }

    /// Returns the raw pointer address materialized for recipe index `i`.
    ///
    /// # Panics
    ///
    /// Panics if `i` is out of bounds for this descriptor table.
    pub fn get(&self, i: usize) -> usize {
        self.pointers[i]
    }
}

/// Copies a `repr_c` record field across the standalone (possibly boxed) and embedded (flat
/// inline) representation boundary.
///
/// # Arguments
///
/// * `obj` - Pointer to the enclosing `repr_c` record object (header included when boxed).
/// * `ops` - Descriptor for the enclosing `repr_c` record.
/// * `index` - Zero-based field index inside `ops`'s `RecordOpsDesc`.
/// * `slot` - Source storage when `write != 0`, or destination storage when `write == 0`, for the
///   field's standalone Blowfish representation described by `child`.
/// * `child` - Standalone [`TypeOps`] descriptor for the field type.
/// * `write` - Non-zero to write from `slot` into `obj` (consuming `slot`), or `0` to read from
///   `obj` into freshly initialized storage at `slot`.
///
/// # Safety
///
/// `obj` must hold the record described by `ops` and `index` must select a field of standalone
/// type `child`. A write consumes one owned value in `slot` and drops it after copying. A read
/// initializes fresh, disjoint storage at `slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_c_field(
    obj: *mut u8,
    ops: *const TypeOps,
    index: usize,
    slot: *mut u8,
    child: *const TypeOps,
    write: usize,
) {
    unsafe {
        let d = &*((*ops).extra as *const RecordOpsDesc);
        let field = &*d.fields_ptr.add(index);
        transfer(
            obj.add(d.payload_offset + field.offset),
            &*field.ops,
            slot,
            &*child,
            write != 0,
        );
        if write != 0 {
            (*child).drop_elem(slot)
        }
    }
}

/// Recursively copies bytes between an `inline` embedded C-layout location and a standalone
/// Blowfish `slot`.
///
/// Boxed standalone records and arrays store a heap pointer in `slot`; reads allocate a fresh
/// box via [`crate::bf_rt_alloc_box`] before writing into its payload, while writes read out of
/// the existing box's payload. Arrays whose elements carry destructors are traversed
/// element-by-element so nested boxed composites convert between standalone and inline strides.
unsafe fn transfer(inline: *mut u8, flat: &TypeOps, slot: *mut u8, normal: &TypeOps, write: bool) {
    unsafe {
        let (offset, size) = match normal.trace {
            crate::Trace::Record => {
                let d = &*(normal.extra as *const RecordOpsDesc);
                (d.payload_offset, d.alloc_size)
            }
            crate::Trace::Array => {
                let d = &*(normal.extra as *const ArrayOpsDesc);
                (d.payload_offset, d.alloc_size)
            }
            _ => (0, 0),
        };
        let data = if size == 0 {
            slot
        } else {
            let p = slot.cast::<*mut u8>();
            if !write {
                p.write(crate::bf_rt_alloc_box(size, 16))
            }
            p.read().add(offset)
        };
        if matches!(normal.trace, crate::Trace::Array) {
            let a = &*(normal.extra as *const ArrayOpsDesc);
            let b = &*(flat.extra as *const ArrayOpsDesc);
            // Elements with a drop hook may themselves be boxed composites needing per-element
            // conversion between `a.stride` (standalone) and `b.stride` (inline).
            if (*a.elem_ops).drop_fn.is_some() {
                for j in 0..a.len {
                    transfer(
                        inline.add(j * b.stride),
                        &*b.elem_ops,
                        data.add(j * a.stride),
                        &*a.elem_ops,
                        write,
                    )
                }
                return;
            }
        }
        if write {
            ptr::copy_nonoverlapping(data, inline, flat.size)
        } else {
            ptr::copy_nonoverlapping(inline, data, flat.size)
        }
    }
}
