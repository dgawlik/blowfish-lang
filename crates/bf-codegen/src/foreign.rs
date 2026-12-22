//! Foreign function ABI lowering for Blowfish imports and exports.
//!
//! This module translates stage 4 foreign function declarations (`IrFunction` with
//! `foreign.is_some()`) into Cranelift CLIF wrapper functions using one of two ABIs:
//!
//! - **Direct native C ABI** (`extern "C"` imports and `pub extern "C" fn` exports
//!   in modules without Rust imports): lowers directly to the target platform's C
//!   calling convention (`SystemV`, `WindowsFastcall`, or `AAPCS64` / `AppleAarch64`)
//!   inside Cranelift with zero Rust/Cargo shims. Handles composite layout, ABI
//!   register/stack classification, runtime invariant validation (`Bool` normalization
//!   and non-null `RawPtr` traps), copy-on-write safety for `mut` parameters, and
//!   Perceus reference-counting ownership across the boundary.
//! - **Slot-array adapter ABI** (`extern "rust"` imports, and exports in modules
//!   that also invoke Rust bridges): calls or exposes private `__bf_import_{idx}` /
//!   `__bf_export_{idx}` symbols exchanging a flat array of pointers to Blowfish
//!   memory slots, paired with the bridge code compiled by `bf-cli::bridge`.
use super::*;
use bf_hir::layout::align_up;
use cranelift_codegen::ir::{AbiParam, ArgumentPurpose, InstBuilder, types};

/// Returns the ordered sequence of types placed in the slot-array adapter ABI:
/// all parameters, followed by the return type, followed by each `mut` parameter
/// type for write-back.
fn slot_types(f: &IrFunction) -> Vec<&IrType> {
    f.params
        .iter()
        .map(|p| &p.ty)
        .chain([&f.ret_ty])
        .chain(f.mut_param_indices.iter().map(|i| &f.params[*i].ty))
        .collect()
}

/// Emits a Perceus `ops_drop` call for the value stored at `addr` if `t` is
/// reference-counted. No-ops for non-RC types.
fn release(
    fb: &mut FunctionBuilder,
    desc: &mut Descriptors,
    defs: &[IrTypeDef],
    drop: FuncRef,
    t: &IrType,
    addr: Value,
) {
    if t.is_rc() {
        let ops = desc.value(fb, t, defs);
        fb.ins().call(drop, &[addr, ops]);
    }
}

/// Reports whether `ir` contains any `extern "rust"` import (identified by
/// `ForeignSig::source` being `Some`).
///
/// When true, exports in the same module use the slot-array adapter ABI instead
/// of direct native C lowering so the Rust bridge can coordinate cleanup.
pub fn has_rust_imports(ir: &IrModule) -> bool {
    ir.functions
        .iter()
        .any(|f| f.foreign.as_ref().is_some_and(|ext| ext.source.is_some()))
}

// -----------------------------------------------------------------------------
// Native C ABI Layout & Platform Classification
// -----------------------------------------------------------------------------

/// Computes the C ABI `(size, align)` in bytes for an FFI-compatible `IrType`.
///
/// Arrays and nominal records follow standard C sequential alignment and trailing
/// padding rules.
///
/// # Panics
///
/// Panics via `unreachable!` if given a non-record nominal or a type unsupported
/// by the native C ABI.
fn c_layout(t: &IrType, defs: &[IrTypeDef]) -> (usize, usize) {
    match t {
        IrType::Unit => (0, 1),
        IrType::Int(k) => match k {
            bf_hir::IntKind::I8 | bf_hir::IntKind::U8 => (1, 1),
            bf_hir::IntKind::I16 | bf_hir::IntKind::U16 => (2, 2),
            bf_hir::IntKind::I32 | bf_hir::IntKind::U32 => (4, 4),
            bf_hir::IntKind::I64
            | bf_hir::IntKind::U64
            | bf_hir::IntKind::Isize
            | bf_hir::IntKind::Usize => (8, 8),
            bf_hir::IntKind::I128 | bf_hir::IntKind::U128 => (16, 16),
        },
        IrType::Float(bf_hir::FloatKind::F32) => (4, 4),
        IrType::Float(bf_hir::FloatKind::F64) => (8, 8),
        IrType::Bool => (1, 1),
        IrType::RawPtr(_) | IrType::Nullable(_) => (8, 8),
        IrType::Array(elem, n) => {
            let (es, ea) = c_layout(elem, defs);
            (align_up(es, ea) * n, ea)
        }
        IrType::Nominal(n) => {
            let IrTypeDefKind::Record { fields } = &defs[n.id.0 as usize].kind else {
                unreachable!("non-record nominal in C ABI: {t}");
            };
            let mut off = 0usize;
            let mut max_a = 1usize;
            for f in fields {
                let (fs, fa) = c_layout(&f.ty, defs);
                off = align_up(off, fa);
                off += fs;
                max_a = max_a.max(fa);
            }
            (align_up(off, max_a), max_a)
        }
        _ => unreachable!("unsupported C ABI type: {t}"),
    }
}

/// Computes `(byte_offset, field_type)` for each field of a C-ABI nominal record,
/// aligned according to [`c_layout`].
///
/// # Panics
///
/// Panics via `unreachable!` if `t` is not an `IrType::Nominal` backed by an
/// `IrTypeDefKind::Record`.
fn c_record_offsets(t: &IrType, defs: &[IrTypeDef]) -> Vec<(usize, IrType)> {
    let IrType::Nominal(n) = t else {
        unreachable!();
    };
    let IrTypeDefKind::Record { fields } = &defs[n.id.0 as usize].kind else {
        unreachable!();
    };
    let mut off = 0usize;
    let mut out = Vec::with_capacity(fields.len());
    for f in fields {
        let (fs, fa) = c_layout(&f.ty, defs);
        off = align_up(off, fa);
        out.push((off, f.ty.clone()));
        off += fs;
    }
    out
}

/// Returns `true` when Blowfish's payload memory matches the C layout byte-for-byte.
///
/// Flat types can be bulk-copied during marshaling and, when passed as read-only
/// `ref` arguments, can expose their payload pointer directly with zero copy.
fn is_c_flat(t: &IrType, defs: &[IrTypeDef]) -> bool {
    match t {
        IrType::Nominal(n) => defs[n.id.0 as usize].repr_c,
        IrType::Array(elem, _) => !elem.is_boxed() && is_c_flat(elem, defs),
        _ => true,
    }
}

/// Returns `true` if a value crossing from C into Blowfish contains any `Bool`
/// (requiring normalization to `0`/`1`) or non-nullable `RawPtr` (requiring a
/// null-pointer trap).
fn needs_c_validation(t: &IrType, defs: &[IrTypeDef]) -> bool {
    match t {
        IrType::Bool | IrType::RawPtr(_) => true,
        IrType::Nullable(_) => false,
        IrType::Array(elem, _) => needs_c_validation(elem, defs),
        IrType::Nominal(n) => {
            let IrTypeDefKind::Record { fields } = &defs[n.id.0 as usize].kind else {
                return false;
            };
            fields.iter().any(|f| needs_c_validation(&f.ty, defs))
        }
        _ => false,
    }
}

/// Target C calling-convention family governing aggregate classification.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AbiFamily {
    /// Windows x86-64 (`WindowsFastcall`): 1/2/4/8-byte aggregates in an integer
    /// register; all other sizes passed indirectly via hidden pointer.
    WinX64,
    /// System V AMD64: aggregates up to 16 bytes classified per eightbyte into
    /// integer/SSE registers; larger arguments use `StructArgument`, larger
    /// returns use `StructReturn`.
    SysVX64,
    /// AArch64 (AAPCS64 / AppleAarch64): HFAs up to 4 elements pass in FP
    /// registers, other aggregates up to 16 bytes pass in up to two `i64`
    /// registers, and larger aggregates pass indirectly.
    Aarch64,
}

/// Maps a Cranelift `TargetIsa` to its corresponding [`AbiFamily`].
fn abi_family(isa: &dyn TargetIsa) -> AbiFamily {
    if isa.name() == "aarch64" {
        AbiFamily::Aarch64
    } else if isa.default_call_conv() == CallConv::WindowsFastcall {
        AbiFamily::WinX64
    } else {
        AbiFamily::SysVX64
    }
}

/// Recursively collects leaf `(byte_offset, byte_size, is_float, clif_type)`
/// tuples for composite C ABI classification. Zero-sized `Unit` fields are skipped.
///
/// # Panics
///
/// Panics via `unreachable!` on types unsupported by the native C ABI.
fn collect_c_leaves(
    t: &IrType,
    base: usize,
    defs: &[IrTypeDef],
    ptr: Type,
    out: &mut Vec<(usize, usize, bool, Type)>,
) {
    match t {
        IrType::Unit => {}
        IrType::Int(k) => {
            let (sz, _) = c_layout(t, defs);
            out.push((base, sz, false, int_clif_type(*k)));
        }
        IrType::Float(bf_hir::FloatKind::F32) => out.push((base, 4, true, types::F32)),
        IrType::Float(bf_hir::FloatKind::F64) => out.push((base, 8, true, types::F64)),
        IrType::Bool => out.push((base, 1, false, types::I8)),
        IrType::RawPtr(_) | IrType::Nullable(_) => out.push((base, 8, false, ptr)),
        IrType::Array(elem, n) => {
            let (es, ea) = c_layout(elem, defs);
            let stride = align_up(es, ea);
            for j in 0..*n {
                collect_c_leaves(elem, base + j * stride, defs, ptr, out);
            }
        }
        IrType::Nominal(_) => {
            for (foff, fty) in c_record_offsets(t, defs) {
                collect_c_leaves(&fty, base + foff, defs, ptr, out);
            }
        }
        _ => unreachable!("unsupported C ABI leaf: {t}"),
    }
}

/// Checks whether `t` is an AArch64 Homogeneous Floating-point Aggregate (1..=4
/// identical `f32`/`f64` leaf fields with no internal or trailing padding).
///
/// Returns `Some((float_clif_type, element_count))` when `t` qualifies as an HFA.
fn hfa_info(t: &IrType, defs: &[IrTypeDef], ptr: Type) -> Option<(Type, usize)> {
    let (size, _) = c_layout(t, defs);
    let mut leaves = Vec::new();
    collect_c_leaves(t, 0, defs, ptr, &mut leaves);
    if leaves.is_empty() || leaves.len() > 4 {
        return None;
    }
    let first = leaves[0].3;
    if first != types::F32 && first != types::F64 {
        return None;
    }
    let elem_sz = if first == types::F32 { 4 } else { 8 };
    if size != leaves.len() * elem_sz {
        return None;
    }
    if leaves
        .iter()
        .enumerate()
        .all(|(i, &(off, sz, is_f, ty))| is_f && ty == first && sz == elem_sz && off == i * elem_sz)
    {
        Some((first, leaves.len()))
    } else {
        None
    }
}

/// Describes how a single C ABI parameter or return value is lowered across the
/// native call boundary.
#[derive(Clone, Debug)]
enum CPass {
    /// Zero-sized `Unit`; occupies no ABI parameter or return register.
    Void,
    /// Passed or returned directly in a single scalar Cranelift register.
    Scalar(Type),
    /// `(byte_offset, byte_len, clif_reg_type)` chunks loaded from or stored to a C buffer.
    Regs(Vec<(usize, usize, Type)>),
    /// Passed by hidden pointer to caller's aligned stack copy (or returned via `StructReturn`).
    Indirect {
        /// Byte size of the C aggregate buffer.
        size: usize,
        /// Required byte alignment of the C aggregate buffer.
        align: usize,
    },
    /// Passed on the stack via `ArgumentPurpose::StructArgument(aligned_size)` (SysV x86_64 >16B).
    StructArg {
        /// Byte size rounded up to a multiple of 8 for the SysV stack slot.
        size: usize,
        /// Required byte alignment (at least 8).
        align: usize,
    },
}

/// Classifies an `IrType` into its native [`CPass`] mechanism for the given
/// `AbiFamily` and direction (`is_return`).
///
/// # Panics
///
/// Panics via `unreachable!` on types unsupported by the native C ABI.
fn classify_c_type(
    t: &IrType,
    is_return: bool,
    family: AbiFamily,
    defs: &[IrTypeDef],
    ptr: Type,
) -> CPass {
    match t {
        IrType::Unit => CPass::Void,
        IrType::Int(k) => CPass::Scalar(int_clif_type(*k)),
        IrType::Float(bf_hir::FloatKind::F32) => CPass::Scalar(types::F32),
        IrType::Float(bf_hir::FloatKind::F64) => CPass::Scalar(types::F64),
        IrType::Bool => CPass::Scalar(types::I8),
        IrType::RawPtr(_) | IrType::Nullable(_) => CPass::Scalar(ptr),
        IrType::Nominal(_) | IrType::Array(_, _) => {
            let (size, align) = c_layout(t, defs);
            match family {
                AbiFamily::WinX64 => match size {
                    1 => CPass::Regs(vec![(0, 1, types::I8)]),
                    2 => CPass::Regs(vec![(0, 2, types::I16)]),
                    4 => CPass::Regs(vec![(0, 4, types::I32)]),
                    8 => CPass::Regs(vec![(0, 8, types::I64)]),
                    _ => CPass::Indirect { size, align },
                },
                AbiFamily::Aarch64 => {
                    if let Some((fty, count)) = hfa_info(t, defs, ptr) {
                        let es = if fty == types::F32 { 4 } else { 8 };
                        return CPass::Regs((0..count).map(|k| (k * es, es, fty)).collect());
                    }
                    if size <= 16 {
                        let mut chunks = vec![(0, size.min(8), types::I64)];
                        if size > 8 {
                            chunks.push((8, size - 8, types::I64));
                        }
                        CPass::Regs(chunks)
                    } else {
                        CPass::Indirect { size, align }
                    }
                }
                AbiFamily::SysVX64 => {
                    if size > 16 {
                        if is_return {
                            CPass::Indirect { size, align }
                        } else {
                            CPass::StructArg {
                                size: align_up(size, 8),
                                align: align.max(8),
                            }
                        }
                    } else {
                        // SysV AMD64 eightbyte merger: any integer leaf sharing an
                        // 8-byte slot dominates and forces the whole eightbyte to INTEGER.
                        let mut leaves = Vec::new();
                        collect_c_leaves(t, 0, defs, ptr, &mut leaves);
                        let num_eb = size.div_ceil(8).max(1);
                        let mut is_int = [false; 2];
                        let mut is_sse = [false; 2];
                        for &(off, sz, is_f, _) in &leaves {
                            let start_eb = off / 8;
                            let end_eb = (off + sz.saturating_sub(1)) / 8;
                            for eb in start_eb..=end_eb.min(1) {
                                if is_f {
                                    is_sse[eb] = true;
                                } else {
                                    is_int[eb] = true;
                                }
                            }
                        }
                        let mut chunks = Vec::with_capacity(num_eb);
                        for eb in 0..num_eb {
                            let off = eb * 8;
                            let len = (size - off).min(8);
                            let rty = if !is_int[eb] && is_sse[eb] {
                                if len <= 4 { types::F32 } else { types::F64 }
                            } else {
                                types::I64
                            };
                            chunks.push((off, len, rty));
                        }
                        CPass::Regs(chunks)
                    }
                }
            }
        }
        _ => unreachable!("unsupported C ABI type: {t}"),
    }
}

/// Complete lowered native C signature and marshaling plan for a foreign function.
struct CSigPlan {
    /// Cranelift signature using the target ISA's default C calling convention.
    sig: Signature,
    /// Return-value passing strategy; `CPass::Indirect` prepends a `StructReturn` parameter.
    ret: CPass,
    /// Per Blowfish parameter: `(is_ptr_mode, CPass)` where `is_ptr_mode` is true for `ref`/`mut`.
    params: Vec<(bool, CPass)>,
}

/// Builds a [`CSigPlan`] for `func` targeting `isa`.
///
/// Indirect return values insert a leading `ArgumentPurpose::StructReturn` pointer
/// parameter, and Blowfish `mut` or `ref` parameters are lowered as raw pointers
/// instead of by-value C arguments.
fn build_c_signature(
    func: &IrFunction,
    defs: &[IrTypeDef],
    isa: &dyn TargetIsa,
    ptr: Type,
) -> CSigPlan {
    let ext = func.foreign.as_ref().unwrap();
    let family = abi_family(isa);
    let mut sig = Signature::new(isa.default_call_conv());

    let ret = classify_c_type(&func.ret_ty, true, family, defs, ptr);
    match &ret {
        CPass::Void => {}
        CPass::Scalar(ty) => sig.returns.push(AbiParam::new(*ty)),
        CPass::Regs(chunks) => {
            for &(_, _, ty) in chunks {
                sig.returns.push(AbiParam::new(ty));
            }
        }
        CPass::Indirect { .. } => {
            sig.params
                .push(AbiParam::special(ptr, ArgumentPurpose::StructReturn));
        }
        CPass::StructArg { .. } => unreachable!(),
    }

    let mut params = Vec::with_capacity(func.params.len());
    for (i, p) in func.params.iter().enumerate() {
        let is_ptr_mode = p.is_mut || ext.refs.contains(&i);
        if is_ptr_mode {
            sig.params.push(AbiParam::new(ptr));
            params.push((true, CPass::Scalar(ptr)));
        } else {
            let pass = classify_c_type(&p.ty, false, family, defs, ptr);
            match &pass {
                CPass::Void => {}
                CPass::Scalar(ty) => sig.params.push(AbiParam::new(*ty)),
                CPass::Regs(chunks) => {
                    for &(_, _, ty) in chunks {
                        sig.params.push(AbiParam::new(ty));
                    }
                }
                CPass::Indirect { .. } => sig.params.push(AbiParam::new(ptr)),
                CPass::StructArg { size, .. } => {
                    sig.params
                        .push(AbiParam::special(ptr, ArgumentPurpose::StructArgument(*size as u32)));
                }
            }
            params.push((false, pass));
        }
    }

    CSigPlan { sig, ret, params }
}

// -----------------------------------------------------------------------------
// Memory Copy, Validation & Marshaling Helpers
// -----------------------------------------------------------------------------

/// Copies `len` bytes from `src` to `dst`.
///
/// Uses inline descending-width loads/stores (8, 4, 2, 1 bytes) for copies up to
/// 128 bytes and falls back to `memcpy` for larger buffers.
fn emit_copy_bytes(
    fb: &mut FunctionBuilder,
    dst: Value,
    src: Value,
    len: usize,
    ptr: Type,
    config: TargetFrontendConfig,
) {
    if len == 0 {
        return;
    }
    if len <= 128 {
        let mut off = 0usize;
        while off + 8 <= len {
            let v = fb.ins().load(types::I64, MemFlagsData::new(), src, off as i32);
            fb.ins().store(MemFlagsData::new(), v, dst, off as i32);
            off += 8;
        }
        if off + 4 <= len {
            let v = fb.ins().load(types::I32, MemFlagsData::new(), src, off as i32);
            fb.ins().store(MemFlagsData::new(), v, dst, off as i32);
            off += 4;
        }
        if off + 2 <= len {
            let v = fb.ins().load(types::I16, MemFlagsData::new(), src, off as i32);
            fb.ins().store(MemFlagsData::new(), v, dst, off as i32);
            off += 2;
        }
        if off < len {
            let v = fb.ins().load(types::I8, MemFlagsData::new(), src, off as i32);
            fb.ins().store(MemFlagsData::new(), v, dst, off as i32);
        }
    } else {
        let n = fb.ins().iconst(ptr, len as i64);
        fb.call_memcpy(config, dst, src, n);
    }
}

/// Emits a null-pointer guard that calls `trap_ref` and aborts with user trap
/// code `1` if `val == 0`, preserving Blowfish's non-null `RawPtr` invariant.
fn emit_trap_if_null_ptr(
    fb: &mut FunctionBuilder,
    val: Value,
    trap_ref: FuncRef,
) {
    let is_null = fb.ins().icmp_imm_s(IntCC::Equal, val, 0);
    let fail_bb = fb.create_block();
    let ok_bb = fb.create_block();
    fb.ins().brif(is_null, fail_bb, &[], ok_bb, &[]);
    fb.switch_to_block(fail_bb);
    fb.seal_block(fail_bb);
    fb.ins().call(trap_ref, &[]);
    fb.ins().trap(TrapCode::unwrap_user(1));
    fb.switch_to_block(ok_bb);
    fb.seal_block(ok_bb);
}

/// Recursively validates and normalizes C-originating memory at `addr` in place.
///
/// Normalizes any non-zero `Bool` byte to `1` and traps on null non-nullable
/// `RawPtr` values. Immediately returns if [`needs_c_validation`] is `false`.
fn emit_validate_c_mem(
    fb: &mut FunctionBuilder,
    t: &IrType,
    addr: Value,
    defs: &[IrTypeDef],
    ptr: Type,
    trap_ref: FuncRef,
) {
    if !needs_c_validation(t, defs) {
        return;
    }
    match t {
        IrType::Bool => {
            let b = fb.ins().load(types::I8, MemFlagsData::new(), addr, 0);
            let norm = fb.ins().icmp_imm_s(IntCC::NotEqual, b, 0);
            fb.ins().store(MemFlagsData::new(), norm, addr, 0);
        }
        IrType::RawPtr(_) => {
            let p = fb.ins().load(ptr, MemFlagsData::new(), addr, 0);
            emit_trap_if_null_ptr(fb, p, trap_ref);
        }
        IrType::Array(elem, n) => {
            let (es, ea) = c_layout(elem, defs);
            let stride = align_up(es, ea);
            for j in 0..*n {
                let elem_addr = fb.ins().iadd_imm_s(addr, (j * stride) as i64);
                emit_validate_c_mem(fb, elem, elem_addr, defs, ptr, trap_ref);
            }
        }
        IrType::Nominal(_) => {
            for (foff, fty) in c_record_offsets(t, defs) {
                if needs_c_validation(&fty, defs) {
                    let faddr = fb.ins().iadd_imm_s(addr, foff as i64);
                    emit_validate_c_mem(fb, &fty, faddr, defs, ptr, trap_ref);
                }
            }
        }
        _ => {}
    }
}

/// Copies a Blowfish value stored in `bf_slot` into contiguous C memory at `c_dst`.
///
/// Unwraps Perceus box headers when `t.is_boxed()`. Flat types are copied in bulk;
/// non-flat arrays recurse element-by-element to bridge differing element strides.
fn emit_bf_to_c(
    fb: &mut FunctionBuilder,
    t: &IrType,
    bf_slot: Value,
    c_dst: Value,
    defs: &[IrTypeDef],
    ptr: Type,
    config: TargetFrontendConfig,
) {
    let (c_size, _) = c_layout(t, defs);
    if c_size == 0 {
        return;
    }
    let src_base = if t.is_boxed() {
        let box_ptr = fb.ins().load(ptr, MemFlagsData::new(), bf_slot, 0);
        let (po, _) = t.boxed_alloc_metrics(defs);
        fb.ins().iadd_imm_s(box_ptr, po as i64)
    } else {
        bf_slot
    };
    if is_c_flat(t, defs) {
        emit_copy_bytes(fb, c_dst, src_base, c_size, ptr, config);
    } else if let IrType::Array(elem, n) = t {
        let (bf_es, _) = mem_layout(elem);
        let (c_es, c_ea) = c_layout(elem, defs);
        let c_stride = align_up(c_es, c_ea);
        for j in 0..*n {
            let src_i = fb.ins().iadd_imm_s(src_base, (j * bf_es) as i64);
            let dst_i = fb.ins().iadd_imm_s(c_dst, (j * c_stride) as i64);
            emit_bf_to_c(fb, elem, src_i, dst_i, defs, ptr, config);
        }
    }
}

/// Reads contiguous C memory at `c_src`, validates `Bool`/`RawPtr` invariants, and
/// stores a valid Blowfish value (allocating an 8-byte-aligned Perceus box via
/// `alloc_box` if `t.is_boxed()`) into `bf_slot`.
///
/// Flat types are copied in bulk and validated in place; non-flat arrays recurse
/// element-by-element to bridge differing element strides.
#[allow(clippy::too_many_arguments)]
fn emit_c_to_bf(
    fb: &mut FunctionBuilder,
    t: &IrType,
    c_src: Value,
    bf_slot: Value,
    defs: &[IrTypeDef],
    ptr: Type,
    alloc_box: FuncRef,
    trap_ref: FuncRef,
    config: TargetFrontendConfig,
) {
    let (c_size, _) = c_layout(t, defs);
    if c_size == 0 {
        return;
    }
    let dst_base = if t.is_boxed() {
        let (po, alloc_sz) = t.boxed_alloc_metrics(defs);
        let sz_v = fb.ins().iconst(ptr, alloc_sz as i64);
        let al_v = fb.ins().iconst(ptr, 8);
        let call = fb.ins().call(alloc_box, &[sz_v, al_v]);
        let box_ptr = fb.inst_results(call)[0];
        fb.ins().store(MemFlagsData::new(), box_ptr, bf_slot, 0);
        fb.ins().iadd_imm_s(box_ptr, po as i64)
    } else {
        bf_slot
    };
    if is_c_flat(t, defs) {
        emit_copy_bytes(fb, dst_base, c_src, c_size, ptr, config);
        emit_validate_c_mem(fb, t, dst_base, defs, ptr, trap_ref);
    } else if let IrType::Array(elem, n) = t {
        let (bf_es, _) = mem_layout(elem);
        let (c_es, c_ea) = c_layout(elem, defs);
        let c_stride = align_up(c_es, c_ea);
        for j in 0..*n {
            let src_i = fb.ins().iadd_imm_s(c_src, (j * c_stride) as i64);
            let dst_i = fb.ins().iadd_imm_s(dst_base, (j * bf_es) as i64);
            emit_c_to_bf(fb, elem, src_i, dst_i, defs, ptr, alloc_box, trap_ref, config);
        }
    }
}

/// Loads `CPass::Regs` register chunks from `c_buf` into SSA values.
///
/// When a trailing chunk is narrower than its register type, bytes are staged
/// through a zeroed 8-byte stack slot so the load never reads past `c_buf`.
fn load_c_chunks(
    fb: &mut FunctionBuilder,
    c_buf: Value,
    chunks: &[(usize, usize, Type)],
    ptr: Type,
    config: TargetFrontendConfig,
) -> Vec<Value> {
    let mut vals = Vec::with_capacity(chunks.len());
    for &(off, len, rty) in chunks {
        if len == rty.bytes() as usize {
            vals.push(fb.ins().load(rty, MemFlagsData::new(), c_buf, off as i32));
        } else {
            let (_, tmp) = alloc_zeroed_slot(fb, 8, 8, ptr);
            let src = fb.ins().iadd_imm_s(c_buf, off as i64);
            emit_copy_bytes(fb, tmp, src, len, ptr, config);
            vals.push(fb.ins().load(rty, MemFlagsData::new(), tmp, 0));
        }
    }
    vals
}

/// Stores SSA values for `CPass::Regs` register chunks into `c_buf`.
///
/// When a trailing chunk is narrower than its register type, the register is
/// staged through a temporary 8-byte stack slot so bytes past `off + len` remain
/// untouched.
fn store_c_chunks(
    fb: &mut FunctionBuilder,
    c_buf: Value,
    chunks: &[(usize, usize, Type)],
    vals: &[Value],
    ptr: Type,
    config: TargetFrontendConfig,
) {
    for (&(off, len, rty), &v) in chunks.iter().zip(vals.iter()) {
        if len == rty.bytes() as usize {
            fb.ins().store(MemFlagsData::new(), v, c_buf, off as i32);
        } else {
            let (_, tmp) = alloc_zeroed_slot(fb, 8, 8, ptr);
            fb.ins().store(MemFlagsData::new(), v, tmp, 0);
            let dst = fb.ins().iadd_imm_s(c_buf, off as i64);
            emit_copy_bytes(fb, dst, tmp, len, ptr, config);
        }
    }
}

// -----------------------------------------------------------------------------
// Direct Native `extern "C"` Import & Export
// -----------------------------------------------------------------------------

/// Lowers an `extern "C"` import directly into `ctx` using the target's native
/// C calling convention.
///
/// The generated wrapper accepts Blowfish's internal `CallConv::Fast` arguments,
/// marshals them into C ABI arguments (allocating a fresh copy for `mut` buffers
/// to preserve copy-on-write isolation and passing flat read-only `ref` payload
/// pointers directly), invokes the imported symbol, validates and unmarshals the
/// return value and `mut` write-backs into multi-value Blowfish outputs, and
/// releases `Owned` input parameters once the callee returns.
///
/// # Errors
///
/// Returns an error string if declaring the imported symbol in `module` fails.
fn c_import(
    module: &mut impl Module,
    ctx: &mut cranelift_codegen::Context,
    func: &IrFunction,
    ir: &IrModule,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
    let ext = func.foreign.as_ref().unwrap();
    let ptr = module.target_config().pointer_type();
    let config = module.isa().frontend_config();
    let defs = &ir.type_defs;
    let plan = build_c_signature(func, defs, module.isa(), ptr);

    let target = module
        .declare_function(&ext.symbol, Linkage::Import, &plan.sig)
        .map_err(|e| e.to_string())?;
    let callee = module.declare_func_in_func(target, &mut ctx.func);
    let drop_ref = module.declare_func_in_func(rt.ops_drop, &mut ctx.func);
    let alloc_box = module.declare_func_in_func(rt.alloc_box, &mut ctx.func);
    let trap_ref = module.declare_func_in_func(rt.trap_overflow, &mut ctx.func);
    desc.begin(module, &mut ctx.func);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let raw_params = fb.block_params(entry).to_vec();

    // Store all incoming Blowfish SSA params into aligned local slots.
    let mut bf_param_slots = Vec::with_capacity(func.params.len());
    let mut offset = 0usize;
    for p in &func.params {
        let (sz, al) = mem_layout(&p.ty);
        let (_, slot) = alloc_zeroed_slot(&mut fb, sz.max(1), al.max(8), ptr);
        let n = clif_types(&p.ty, defs, ptr).len();
        store_val_to_mem(
            &mut fb,
            &p.ty,
            &raw_params[offset..offset + n],
            slot,
            0,
            defs,
            ptr,
        );
        offset += n;
        bf_param_slots.push(slot);
    }

    let mut call_args = Vec::new();
    let sret_buf = match &plan.ret {
        CPass::Indirect { size, align } => {
            let (_, buf) = alloc_zeroed_slot(&mut fb, (*size).max(1), (*align).max(8), ptr);
            call_args.push(buf);
            Some(buf)
        }
        _ => None,
    };

    // Marshal every parameter into native C ABI arguments.
    let mut mut_c_bufs: Vec<(usize, Value)> = Vec::new();
    for (i, p) in func.params.iter().enumerate() {
        let (is_ptr_mode, ref pass) = plan.params[i];
        let bf_slot = bf_param_slots[i];
        let (c_sz, c_al) = c_layout(&p.ty, defs);
        if is_ptr_mode {
            if p.is_mut {
                // CoW-safe: always pass a fresh C buffer so aliased Blowfish values cannot be mutated.
                let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
                emit_bf_to_c(&mut fb, &p.ty, bf_slot, c_buf, defs, ptr, config);
                call_args.push(c_buf);
                mut_c_bufs.push((i, c_buf));
            } else if is_c_flat(&p.ty, defs) {
                // Read-only `ref` on flat C type: pass payload pointer directly with zero copy.
                let pval = if p.ty.is_boxed() {
                    let box_ptr = fb.ins().load(ptr, MemFlagsData::new(), bf_slot, 0);
                    let (po, _) = p.ty.boxed_alloc_metrics(defs);
                    fb.ins().iadd_imm_s(box_ptr, po as i64)
                } else {
                    bf_slot
                };
                call_args.push(pval);
            } else {
                let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
                emit_bf_to_c(&mut fb, &p.ty, bf_slot, c_buf, defs, ptr, config);
                call_args.push(c_buf);
            }
        } else {
            match pass {
                CPass::Void => {}
                CPass::Scalar(ty) => {
                    let v = fb.ins().load(*ty, MemFlagsData::new(), bf_slot, 0);
                    call_args.push(v);
                }
                CPass::Regs(chunks) => {
                    let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
                    emit_bf_to_c(&mut fb, &p.ty, bf_slot, c_buf, defs, ptr, config);
                    call_args.extend(load_c_chunks(&mut fb, c_buf, chunks, ptr, config));
                }
                CPass::Indirect { size, align } | CPass::StructArg { size, align } => {
                    let (_, c_buf) =
                        alloc_zeroed_slot(&mut fb, (*size).max(1), (*align).max(8), ptr);
                    emit_bf_to_c(&mut fb, &p.ty, bf_slot, c_buf, defs, ptr, config);
                    call_args.push(c_buf);
                }
            }
        }
    }

    let call = fb.ins().call(callee, &call_args);
    let call_rets = fb.inst_results(call).to_vec();

    // Marshal C return value back into Blowfish SSA return registers.
    // Even scalar returns spill through `c_buf` so `emit_c_to_bf` applies validation uniformly.
    let mut out = Vec::new();
    let (ret_bf_sz, ret_bf_al) = mem_layout(&func.ret_ty);
    let (_, ret_bf_slot) = alloc_zeroed_slot(&mut fb, ret_bf_sz.max(1), ret_bf_al.max(8), ptr);
    match &plan.ret {
        CPass::Void => {}
        CPass::Scalar(_) => {
            let (c_sz, c_al) = c_layout(&func.ret_ty, defs);
            let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
            fb.ins().store(MemFlagsData::new(), call_rets[0], c_buf, 0);
            emit_c_to_bf(
                &mut fb,
                &func.ret_ty,
                c_buf,
                ret_bf_slot,
                defs,
                ptr,
                alloc_box,
                trap_ref,
                config,
            );
            out.extend(load_val_from_mem(
                &mut fb,
                &func.ret_ty,
                ret_bf_slot,
                0,
                defs,
                ptr,
            ));
        }
        CPass::Regs(chunks) => {
            let (c_sz, c_al) = c_layout(&func.ret_ty, defs);
            let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
            store_c_chunks(&mut fb, c_buf, chunks, &call_rets, ptr, config);
            emit_c_to_bf(
                &mut fb,
                &func.ret_ty,
                c_buf,
                ret_bf_slot,
                defs,
                ptr,
                alloc_box,
                trap_ref,
                config,
            );
            out.extend(load_val_from_mem(
                &mut fb,
                &func.ret_ty,
                ret_bf_slot,
                0,
                defs,
                ptr,
            ));
        }
        CPass::Indirect { .. } => {
            emit_c_to_bf(
                &mut fb,
                &func.ret_ty,
                sret_buf.unwrap(),
                ret_bf_slot,
                defs,
                ptr,
                alloc_box,
                trap_ref,
                config,
            );
            out.extend(load_val_from_mem(
                &mut fb,
                &func.ret_ty,
                ret_bf_slot,
                0,
                defs,
                ptr,
            ));
        }
        CPass::StructArg { .. } => unreachable!(),
    }

    // Marshal updated `mut` buffers into Blowfish multi-value write-back outputs.
    for &idx in &func.mut_param_indices {
        let p = &func.params[idx];
        let c_buf = mut_c_bufs
            .iter()
            .find_map(|&(j, b)| (j == idx).then_some(b))
            .unwrap();
        let (sz, al) = mem_layout(&p.ty);
        let (_, upd_slot) = alloc_zeroed_slot(&mut fb, sz.max(1), al.max(8), ptr);
        emit_c_to_bf(
            &mut fb,
            &p.ty,
            c_buf,
            upd_slot,
            defs,
            ptr,
            alloc_box,
            trap_ref,
            config,
        );
        out.extend(load_val_from_mem(&mut fb, &p.ty, upd_slot, 0, defs, ptr));
    }

    // Drop owned input params after C call finishes reading them.
    for (i, p) in func.params.iter().enumerate() {
        if p.mode == bf_ir::ParamMode::Owned {
            release(&mut fb, desc, defs, drop_ref, &p.ty, bf_param_slots[i]);
        }
    }

    fb.ins().return_(&out);
    fb.finalize(config);
    Ok(())
}

/// Declares, builds, verifies, and defines a native `extern "C"` export thunk
/// wrapping the compiled internal Blowfish function `body`.
///
/// The thunk lazily initializes `libbf_rt` via `rt_init`, unmarshals and validates
/// incoming C arguments, invokes `body`, releases `Borrowed` input boxes (since
/// `Owned` inputs are consumed by `body`), copies `mut` write-backs and the return
/// value into C memory/registers, drops the temporary Blowfish output boxes, and
/// runs `object_refs` (for Windows AArch64 relocation flags) plus `verify_function`.
///
/// # Errors
///
/// Returns an error string if declaring, verifying, or defining the exported
/// function in `module` fails.
fn c_export(
    module: &mut impl Module,
    func: &IrFunction,
    ir: &IrModule,
    body: FuncId,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
    let ext = func.foreign.as_ref().unwrap();
    let ptr = module.target_config().pointer_type();
    let config = module.isa().frontend_config();
    let defs = &ir.type_defs;
    let plan = build_c_signature(func, defs, module.isa(), ptr);

    let id = module
        .declare_function(&ext.symbol, Linkage::Export, &plan.sig)
        .map_err(|e| e.to_string())?;
    let mut ctx = module.make_context();
    ctx.func.signature = plan.sig.clone();

    let callee = module.declare_func_in_func(body, &mut ctx.func);
    let rt_init = module.declare_func_in_func(rt.rt_init, &mut ctx.func);
    let drop_ref = module.declare_func_in_func(rt.ops_drop, &mut ctx.func);
    let alloc_box = module.declare_func_in_func(rt.alloc_box, &mut ctx.func);
    let trap_ref = module.declare_func_in_func(rt.trap_overflow, &mut ctx.func);
    desc.begin(module, &mut ctx.func);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let c_params = fb.block_params(entry).to_vec();

    // Ensure libbf_rt is initialized even if the C host did not call `bf_rt_init()` first.
    fb.ins().call(rt_init, &[]);

    let mut cursor = 0usize;
    let sret_ptr = match &plan.ret {
        CPass::Indirect { .. } => {
            let p = c_params[cursor];
            cursor += 1;
            Some(p)
        }
        _ => None,
    };

    // Unmarshal C arguments into Blowfish slots and collect SSA args for internal body.
    let mut bf_param_slots = Vec::with_capacity(func.params.len());
    let mut mut_ptrs: Vec<(usize, Value)> = Vec::new();
    let mut body_args = Vec::new();
    for (i, p) in func.params.iter().enumerate() {
        let (is_ptr_mode, ref pass) = plan.params[i];
        let (bf_sz, bf_al) = mem_layout(&p.ty);
        let (_, bf_slot) = alloc_zeroed_slot(&mut fb, bf_sz.max(1), bf_al.max(8), ptr);
        let (c_sz, c_al) = c_layout(&p.ty, defs);

        if is_ptr_mode {
            let c_ptr = c_params[cursor];
            cursor += 1;
            if p.is_mut {
                mut_ptrs.push((i, c_ptr));
            }
            emit_c_to_bf(
                &mut fb,
                &p.ty,
                c_ptr,
                bf_slot,
                defs,
                ptr,
                alloc_box,
                trap_ref,
                config,
            );
        } else {
            match pass {
                CPass::Void => {}
                CPass::Scalar(_) => {
                    let v = c_params[cursor];
                    cursor += 1;
                    let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
                    fb.ins().store(MemFlagsData::new(), v, c_buf, 0);
                    emit_c_to_bf(
                        &mut fb,
                        &p.ty,
                        c_buf,
                        bf_slot,
                        defs,
                        ptr,
                        alloc_box,
                        trap_ref,
                        config,
                    );
                }
                CPass::Regs(chunks) => {
                    let count = chunks.len();
                    let vals = &c_params[cursor..cursor + count];
                    cursor += count;
                    let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
                    store_c_chunks(&mut fb, c_buf, chunks, vals, ptr, config);
                    emit_c_to_bf(
                        &mut fb,
                        &p.ty,
                        c_buf,
                        bf_slot,
                        defs,
                        ptr,
                        alloc_box,
                        trap_ref,
                        config,
                    );
                }
                CPass::Indirect { .. } | CPass::StructArg { .. } => {
                    let c_ptr = c_params[cursor];
                    cursor += 1;
                    emit_c_to_bf(
                        &mut fb,
                        &p.ty,
                        c_ptr,
                        bf_slot,
                        defs,
                        ptr,
                        alloc_box,
                        trap_ref,
                        config,
                    );
                }
            }
        }
        body_args.extend(load_val_from_mem(&mut fb, &p.ty, bf_slot, 0, defs, ptr));
        bf_param_slots.push(bf_slot);
    }

    let call = fb.ins().call(callee, &body_args);
    let results = fb.inst_results(call).to_vec();

    // Release borrowed input boxes (owned params were consumed by the body).
    for (i, p) in func.params.iter().enumerate() {
        if p.mode == bf_ir::ParamMode::Borrowed {
            release(&mut fb, desc, defs, drop_ref, &p.ty, bf_param_slots[i]);
        }
    }

    // Store primary return value and mut write-backs into local slots.
    let mut off = 0usize;
    let (ret_bf_sz, ret_bf_al) = mem_layout(&func.ret_ty);
    let (_, ret_bf_slot) = alloc_zeroed_slot(&mut fb, ret_bf_sz.max(1), ret_bf_al.max(8), ptr);
    let ret_n = clif_types(&func.ret_ty, defs, ptr).len();
    store_val_to_mem(
        &mut fb,
        &func.ret_ty,
        &results[off..off + ret_n],
        ret_bf_slot,
        0,
        defs,
        ptr,
    );
    off += ret_n;

    for &idx in &func.mut_param_indices {
        let p = &func.params[idx];
        let (sz, al) = mem_layout(&p.ty);
        let (_, upd_slot) = alloc_zeroed_slot(&mut fb, sz.max(1), al.max(8), ptr);
        let n = clif_types(&p.ty, defs, ptr).len();
        store_val_to_mem(
            &mut fb,
            &p.ty,
            &results[off..off + n],
            upd_slot,
            0,
            defs,
            ptr,
        );
        off += n;
        let dst_ptr = mut_ptrs
            .iter()
            .find_map(|&(j, ptr_v)| (j == idx).then_some(ptr_v))
            .unwrap();
        emit_bf_to_c(&mut fb, &p.ty, upd_slot, dst_ptr, defs, ptr, config);
        release(&mut fb, desc, defs, drop_ref, &p.ty, upd_slot);
    }

    // Marshal return value to C registers / `sret` and release its Blowfish box.
    let mut c_ret_vals = Vec::new();
    match &plan.ret {
        CPass::Void => {}
        CPass::Scalar(ty) => {
            let (c_sz, c_al) = c_layout(&func.ret_ty, defs);
            let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
            emit_bf_to_c(&mut fb, &func.ret_ty, ret_bf_slot, c_buf, defs, ptr, config);
            c_ret_vals.push(fb.ins().load(*ty, MemFlagsData::new(), c_buf, 0));
        }
        CPass::Regs(chunks) => {
            let (c_sz, c_al) = c_layout(&func.ret_ty, defs);
            let (_, c_buf) = alloc_zeroed_slot(&mut fb, c_sz.max(1), c_al.max(8), ptr);
            emit_bf_to_c(&mut fb, &func.ret_ty, ret_bf_slot, c_buf, defs, ptr, config);
            c_ret_vals.extend(load_c_chunks(&mut fb, c_buf, chunks, ptr, config));
        }
        CPass::Indirect { .. } => {
            emit_bf_to_c(
                &mut fb,
                &func.ret_ty,
                ret_bf_slot,
                sret_ptr.unwrap(),
                defs,
                ptr,
                config,
            );
        }
        CPass::StructArg { .. } => unreachable!(),
    }
    release(&mut fb, desc, defs, drop_ref, &func.ret_ty, ret_bf_slot);

    fb.ins().return_(&c_ret_vals);
    fb.finalize(config);
    object_refs(&mut ctx.func, true);
    verify_function(&ctx.func, module.isa()).map_err(|e| e.to_string())?;
    module
        .define_function(id, &mut ctx)
        .map_err(|e| e.to_string())
}

// -----------------------------------------------------------------------------
// Slot-Array Adapter ABI (for `extern "rust"` Bridges)
// -----------------------------------------------------------------------------

/// Lowers a foreign import function body into `ctx`.
///
/// Dispatches `extern "C"` imports (`foreign.source.is_none()`) directly to
/// [`c_import`]. For `extern "rust"` imports, emits a wrapper that packs
/// Blowfish parameters and output slots into a pointer array, invokes the
/// imported `__bf_import_{idx}` bridge symbol, releases `Owned` input parameters,
/// and returns the populated return and `mut` write-back values.
///
/// # Errors
///
/// Returns an error string if declaring the target import symbol fails.
pub(super) fn import(
    module: &mut impl Module,
    ctx: &mut cranelift_codegen::Context,
    func: &IrFunction,
    ir: &IrModule,
    idx: usize,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
    if func
        .foreign
        .as_ref()
        .is_some_and(|ext| ext.source.is_none())
    {
        return c_import(module, ctx, func, ir, rt, desc);
    }

    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr));
    let target = module
        .declare_function(&format!("__bf_import_{idx}"), Linkage::Import, &sig)
        .map_err(|e| e.to_string())?;
    let callee = module.declare_func_in_func(target, &mut ctx.func);
    let drop = module.declare_func_in_func(rt.ops_drop, &mut ctx.func);
    desc.begin(module, &mut ctx.func);
    let mut context = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut context);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let params = fb.block_params(entry).to_vec();
    let mut offset = 0;
    let types = slot_types(func);
    let defs = &ir.type_defs;
    let (_, slots) = alloc_zeroed_slot(&mut fb, types.len() * 8, 8, ptr);
    let mut addresses = Vec::new();
    for (i, t) in types.iter().enumerate() {
        let (size, align) = mem_layout(t);
        let (_, addr) = alloc_zeroed_slot(&mut fb, size, align, ptr);
        if i < func.params.len() {
            let n = clif_types(t, defs, ptr).len();
            store_val_to_mem(&mut fb, t, &params[offset..offset + n], addr, 0, defs, ptr);
            offset += n;
        }
        fb.ins()
            .store(MemFlagsData::new(), addr, slots, (8 * i) as i32);
        addresses.push(addr);
    }
    fb.ins().call(callee, &[slots]);
    for (i, p) in func.params.iter().enumerate() {
        if p.mode == bf_ir::ParamMode::Owned {
            release(&mut fb, desc, defs, drop, &p.ty, addresses[i])
        }
    }
    let mut out = Vec::new();
    for i in func.params.len()..types.len() {
        out.extend(load_val_from_mem(
            &mut fb,
            types[i],
            addresses[i],
            0,
            defs,
            ptr,
        ))
    }
    fb.ins().return_(&out);
    fb.finalize(module.isa().frontend_config());
    Ok(())
}

/// Declares, builds, verifies, and defines a foreign export wrapper for `body`.
///
/// When the module has no Rust imports ([`has_rust_imports`] is `false`),
/// dispatches directly to [`c_export`]. Otherwise exports a two-phase
/// `__bf_export_{idx}(slots, cleanup)` adapter for the Rust bridge:
///
/// - When `cleanup == 0`, loads arguments from `slots`, invokes `body`, stores
///   the return and `mut` write-back values into the trailing slots, and releases
///   `Borrowed` input parameters.
/// - When `cleanup != 0`, releases the owned output boxes in the trailing slots
///   after the host bridge has finished copying them out.
///
/// # Errors
///
/// Returns an error string if declaring, verifying, or defining the exported
/// adapter function fails.
pub(super) fn export(
    module: &mut impl Module,
    func: &IrFunction,
    ir: &IrModule,
    idx: usize,
    body: FuncId,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
    if !has_rust_imports(ir) {
        return c_export(module, func, ir, body, rt, desc);
    }

    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    sig.params.extend([AbiParam::new(ptr); 2]);
    let id = module
        .declare_function(&format!("__bf_export_{idx}"), Linkage::Export, &sig)
        .map_err(|e| e.to_string())?;
    let mut ctx = module.make_context();
    ctx.func.signature = sig;
    let callee = module.declare_func_in_func(body, &mut ctx.func);
    let drop = module.declare_func_in_func(rt.ops_drop, &mut ctx.func);
    desc.begin(module, &mut ctx.func);
    let mut context = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut context);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let slots = fb.block_params(entry)[0];
    let cleanup = fb.block_params(entry)[1];
    let types = slot_types(func);
    let defs = &ir.type_defs;
    let addresses: Vec<_> = (0..types.len())
        .map(|i| {
            fb.ins()
                .load(ptr, MemFlagsData::new(), slots, (8 * i) as i32)
        })
        .collect();
    // Once the host has copied the C return, release owned Blowfish boxes.
    let free = fb.create_block();
    let run = fb.create_block();
    fb.ins().brif(cleanup, free, &[], run, &[]);
    fb.switch_to_block(free);
    fb.seal_block(free);
    for i in func.params.len()..types.len() {
        release(&mut fb, desc, defs, drop, types[i], addresses[i]);
    }
    fb.ins().return_(&[]);
    fb.switch_to_block(run);
    fb.seal_block(run);
    let mut args = Vec::new();
    for (i, p) in func.params.iter().enumerate() {
        args.extend(load_val_from_mem(
            &mut fb,
            &p.ty,
            addresses[i],
            0,
            defs,
            ptr,
        ))
    }
    let call = fb.ins().call(callee, &args);
    let values = fb.inst_results(call).to_vec();
    let mut offset = 0;
    for i in func.params.len()..types.len() {
        let t = types[i];
        let n = clif_types(t, defs, ptr).len();
        store_val_to_mem(
            &mut fb,
            t,
            &values[offset..offset + n],
            addresses[i],
            0,
            defs,
            ptr,
        );
        offset += n;
    }
    for (i, p) in func.params.iter().enumerate() {
        if p.mode == bf_ir::ParamMode::Borrowed {
            release(&mut fb, desc, defs, drop, &p.ty, addresses[i])
        }
    }
    fb.ins().return_(&[]);
    fb.finalize(module.isa().frontend_config());
    object_refs(&mut ctx.func, true);
    verify_function(&ctx.func, module.isa()).map_err(|e| e.to_string())?;
    module
        .define_function(id, &mut ctx)
        .map_err(|e| e.to_string())
}
