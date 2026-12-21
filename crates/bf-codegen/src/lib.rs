//! Stage 5 Cranelift JIT Backend, CLIF IR Verification, and Pre/Post-Opt CLIF Dumper.
//!
//! - Compiles verified Stage 4 Perceus SSA IR directly to Cranelift CLIF.
//! - Internal Blowfish functions use Cranelift's `CallConv::Fast` (multi-value returns for in-out `mut`).
//! - External `libbf_rt` hooks, `bf_main_trampoline`, `test_*`, and `expect_exit` thunks use the host C ABI.
//! - Runs `cranelift_codegen::verify_function` on every compiled function.
//! - Captures both `pre-opt` and `post-opt` CLIF text and instruction counts for `bf dump clif`.

mod foreign;
mod layout;
use bf_rt::arena::{Recipe, TypeOpsArena};
mod rt_abi;

use bf_hir::layout::{HEAP_HEADER_BYTES, align_up};
use bf_hir::{ConcOp, CtorOp, FloatKind, IntKind, Intrinsic, MutMethodOp, RangeKind, ReadMethodOp};
use bf_ir::{
    BlockId, BytesId, IrBinOp, IrCmpOp, IrFunction, IrInst, IrModule, IrTerminator, IrType,
    IrTypeDef, IrTypeDefKind, IrUnaryOp, StringId, ValueId,
};
use bf_rt::{BfBufHeader, RcRawSnapshot, RcStats};
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, Signature, StackSlot, StackSlotData,
    StackSlotKind, TrapCode, Type, Value, types,
};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::verify_function;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use layout::{
    alloc_slot_for_type, clif_types, composite_field_offsets, int_clif_type, load_val_from_mem,
    mem_layout, store_val_to_mem, variant_arm_payload_offsets, variant_arms_of,
    variant_payload_layout, variant_payload_qwords,
};
use rt_abi::{RuntimeFuncs, declare_runtime_funcs, register_runtime_symbols};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ptr;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClifFnDump {
    pub asm: String,
    pub code_size: usize,
    pub name: String,
    pub pre_opt: String,
    pub post_opt: String,
    pub pre_opt_inst_count: usize,
    pub post_opt_inst_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClifDump {
    pub functions: Vec<ClifFnDump>,
}

/// Serializable Perceus RC telemetry summary for `bf test --json` and `--check-leaks`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct RcStatsReport {
    pub allocs: usize,
    pub frees: usize,
    pub live_bytes: usize,
    pub fbip_reuses: usize,
    pub sidecars_alloc: usize,
    pub sidecars_freed: usize,
}

impl From<RcStats> for RcStatsReport {
    fn from(s: RcStats) -> Self {
        Self {
            allocs: s.allocs,
            frees: s.frees,
            live_bytes: s.live_bytes,
            fbip_reuses: s.fbip_reuses,
            sidecars_alloc: s.sidecars_alloc,
            sidecars_freed: s.sidecars_freed,
        }
    }
}

/// Result of executing a single Blowfish `test_*` function through [`CompiledJit::run_test`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRunResult {
    pub passed: bool,
    pub message: Option<String>,
    pub rc_stats: RcStatsReport,
}

/// Compiled in-memory Cranelift JIT artifact ready to execute `main`, `test_*`, or thunks.
pub struct CompiledJit {
    _module: JITModule,
    _lease: std::sync::Arc<bf_rt::WorkerLease>,
    main_ptr: Option<*const u8>,
    test_order: Vec<String>,
    test_ptrs: HashMap<String, *const u8>,
    thunk_ptrs: Vec<*const u8>,
    pub clif: ClifDump,
}

impl CompiledJit {
    /// Executes the compiled Blowfish `main` entry point, returning its exit code (`0..=99`).
    /// Traps/panics inside the program terminate the process with exit code `101`.
    pub fn run_main(&self) -> Result<i32, String> {
        let Some(ptr) = self.main_ptr else {
            return Err("program has no `main` function to run".to_string());
        };
        bf_rt::bf_rt_init();
        let func: extern "C" fn() -> i32 = unsafe { std::mem::transmute(ptr) };
        Ok(func())
    }

    /// Returns all discovered zero-argument `test_*` function names in declaration order.
    pub fn test_names(&self) -> &[String] {
        &self.test_order
    }

    /// Executes a single `test_*` function, capturing its pass/fail message and Perceus RC stats.
    pub fn run_test(&self, name: &str) -> Result<TestRunResult, String> {
        let Some(&ptr) = self.test_ptrs.get(name) else {
            return Err(format!("test function `{name}` not found"));
        };
        bf_rt::bf_rt_init();

        let mut before = RcRawSnapshot::default();
        unsafe { bf_rt::bf_rt_rc_raw_snapshot(&mut before) };

        let mut out_msg: *mut BfBufHeader = ptr::null_mut();
        let func: unsafe extern "C" fn(*mut *mut BfBufHeader) -> u8 =
            unsafe { std::mem::transmute(ptr) };
        let passed = unsafe { func(&mut out_msg) } != 0;

        let message = if !out_msg.is_null() {
            let s = unsafe { bf_rt::str_as_rust(out_msg) }.to_string();
            unsafe { bf_rt::bf_rt_str_drop(out_msg) };
            Some(s)
        } else {
            None
        };

        let mut after = RcRawSnapshot::default();
        unsafe { bf_rt::bf_rt_rc_raw_snapshot(&mut after) };
        let mut rc_stats = RcStats::default();
        unsafe { bf_rt::bf_rt_rc_stats_diff(&before, &after, &mut rc_stats) };

        Ok(TestRunResult {
            passed,
            message,
            rc_stats: rc_stats.into(),
        })
    }

    /// Executes a lifted `testing.expect_exit` thunk by index.
    pub fn run_thunk(&self, thunk_id: usize) -> Result<i32, String> {
        let Some(&ptr) = self.thunk_ptrs.get(thunk_id) else {
            return Err(format!("expect_exit thunk `{thunk_id}` not found"));
        };
        bf_rt::bf_rt_init();
        let func: extern "C" fn() -> i32 = unsafe { std::mem::transmute(ptr) };
        Ok(func())
    }
}

/// Encodes an immortal `.rodata` `BfBufHeader` (`header = 0, cap = len, len = len, bytes...`).
fn build_rodata_buf(bytes: &[u8]) -> Box<[u8]> {
    let mut raw = Vec::with_capacity(24 + bytes.len());
    raw.extend_from_slice(&0i64.to_le_bytes());
    raw.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    raw.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    raw.extend_from_slice(bytes);
    raw.into_boxed_slice()
}

fn define_rodata_buf(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    bytes: &[u8],
) -> Result<DataId, String> {
    let data_id = module
        .declare_anonymous_data(false, false)
        .map_err(|e| format!("failed to declare rodata buffer: {e}"))?;
    data_desc.clear();
    data_desc.set_align(8);
    data_desc.define(build_rodata_buf(bytes));
    module
        .define_data(data_id, data_desc)
        .map_err(|e| format!("failed to define rodata buffer: {e}"))?;
    Ok(data_id)
}

/// Defines a 24-byte immortal `.rodata` `BfClosureEnvHeader { header: 0, env_ops: 0, name_str }`
/// for a first-class named function value (`to_str` -> `"<fn name>"`).
fn define_fn_name_meta(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    name_str_data: DataId,
) -> Result<DataId, String> {
    let data_id = module
        .declare_anonymous_data(false, false)
        .map_err(|e| format!("failed to declare fn meta: {e}"))?;
    data_desc.clear();
    data_desc.set_align(8);
    data_desc.define(vec![0u8; 24].into_boxed_slice());
    let gv = module.declare_data_in_data(name_str_data, data_desc);
    data_desc.write_data_addr(16, gv, 0);
    module
        .define_data(data_id, data_desc)
        .map_err(|e| format!("failed to define fn meta: {e}"))?;
    Ok(data_id)
}

/// Emitted `.rodata` representation of a compile-time `const` entry.
#[derive(Debug, Clone, Copy)]
enum RodataConstRepr {
    /// Boxed heap object (`[header=0 | payload]`) or `Str` (`BfBufHeader`); value is the symbol pointer itself.
    DirectPtr(DataId),
    /// `Bytes` literal (`BfBufHeader`, `offset = 0`, `len`).
    Bytes { data_id: DataId, len: usize },
    /// Unboxed value stored as raw aligned bytes in `.rodata` (loaded via `load_val_from_mem`).
    UnboxedBytes(DataId),
    /// Zero-sized value (`Unit`, `[T; 0]`, empty record/tuple).
    ZeroSized,
}

fn define_rodata_blob(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    bytes: Vec<u8>,
    align: usize,
    relocs: &[(usize, DataId)],
) -> Result<DataId, String> {
    let data_id = module
        .declare_anonymous_data(false, false)
        .map_err(|e| format!("failed to declare rodata const: {e}"))?;
    data_desc.clear();
    data_desc.set_align(align.max(8) as u64);
    data_desc.define(bytes.into_boxed_slice());
    for &(off, child_id) in relocs {
        let gv = module.declare_data_in_data(child_id, data_desc);
        data_desc.write_data_addr(off as u32, gv, 0);
    }
    module
        .define_data(data_id, data_desc)
        .map_err(|e| format!("failed to define rodata const: {e}"))?;
    Ok(data_id)
}

fn define_rodata_const_entry(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    ty: &IrType,
    val: &bf_hir::HirConstVal,
    type_defs: &[IrTypeDef],
) -> Result<RodataConstRepr, String> {
    if !ty.has_runtime_repr() {
        return Ok(RodataConstRepr::ZeroSized);
    }
    if matches!(ty, IrType::Str) {
        if let bf_hir::HirConstVal::Str(s) = val {
            let id = define_rodata_buf(module, data_desc, s.as_bytes())?;
            return Ok(RodataConstRepr::DirectPtr(id));
        }
    }
    if matches!(ty, IrType::Bytes) {
        if let bf_hir::HirConstVal::Bytes(b) = val {
            let id = define_rodata_buf(module, data_desc, b)?;
            return Ok(RodataConstRepr::Bytes {
                data_id: id,
                len: b.len(),
            });
        }
    }
    if ty.is_boxed() {
        let id = define_boxed_rodata_const(module, data_desc, ty, val, type_defs)?;
        return Ok(RodataConstRepr::DirectPtr(id));
    }
    let (sz, align) = mem_layout(ty);
    if sz == 0 {
        return Ok(RodataConstRepr::ZeroSized);
    }
    let mut buf = vec![0u8; sz];
    let mut relocs = Vec::new();
    encode_const_inline(module, data_desc, ty, val, &mut buf, 0, &mut relocs, type_defs)?;
    let id = define_rodata_blob(module, data_desc, buf, align, &relocs)?;
    Ok(RodataConstRepr::UnboxedBytes(id))
}

/// Emits a boxed immortal `.rodata` object (`[header: 0i64 | pad | payload]`) and returns its `DataId`.
fn define_boxed_rodata_const(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    ty: &IrType,
    val: &bf_hir::HirConstVal,
    type_defs: &[IrTypeDef],
) -> Result<DataId, String> {
    let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
    let mut buf = vec![0u8; alloc_sz];
    // Bytes 0..8 are already 0i64 (immortal `.rodata` sentinel).
    let mut relocs = Vec::new();
    let mut obj_align = 8usize;

    match ty {
        IrType::Array(elem_ty, len) => {
            let (esz, eal) = mem_layout(elem_ty);
            let stride = align_up(esz, eal.max(1));
            obj_align = eal.max(8);
            match val {
                bf_hir::HirConstVal::Array(elems) => {
                    for (i, ev) in elems.iter().take(*len).enumerate() {
                        encode_const_inline(
                            module,
                            data_desc,
                            elem_ty,
                            ev,
                            &mut buf,
                            payload_off + i * stride,
                            &mut relocs,
                            type_defs,
                        )?;
                    }
                }
                bf_hir::HirConstVal::ArrayRepeat { elem, count } => {
                    let n = (*count).min(*len);
                    if n > 0 && esz > 0 {
                        let mut one = vec![0u8; esz];
                        let mut one_relocs = Vec::new();
                        encode_const_inline(
                            module,
                            data_desc,
                            elem_ty,
                            elem,
                            &mut one,
                            0,
                            &mut one_relocs,
                            type_defs,
                        )?;
                        for i in 0..n {
                            let base = payload_off + i * stride;
                            buf[base..base + esz].copy_from_slice(&one);
                            for &(roff, cid) in &one_relocs {
                                relocs.push((base + roff, cid));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        IrType::Record(fields) => {
            let ftys: Vec<IrType> = fields.values().cloned().collect();
            let (offs, _, pal) = composite_field_offsets(&ftys);
            obj_align = pal.max(8);
            if let bf_hir::HirConstVal::Record(vals) = val {
                for (i, ((_, fty), &foff)) in fields.iter().zip(offs.iter()).enumerate() {
                    if let Some((_, fv)) = vals.get(i) {
                        encode_const_inline(
                            module,
                            data_desc,
                            fty,
                            fv,
                            &mut buf,
                            payload_off + foff,
                            &mut relocs,
                            type_defs,
                        )?;
                    }
                }
            }
        }
        IrType::Tuple(elems) => {
            let (offs, _, pal) = composite_field_offsets(elems);
            obj_align = pal.max(8);
            if let bf_hir::HirConstVal::Tuple(vals) = val {
                for ((ety, &eoff), ev) in elems.iter().zip(offs.iter()).zip(vals.iter()) {
                    encode_const_inline(
                        module,
                        data_desc,
                        ety,
                        ev,
                        &mut buf,
                        payload_off + eoff,
                        &mut relocs,
                        type_defs,
                    )?;
                }
            }
        }
        IrType::Variant(arms) => {
            let (_, pal) = variant_payload_layout(arms);
            obj_align = pal.max(8);
            if let bf_hir::HirConstVal::Variant { tag, payloads } = val {
                if let Some(tag_idx) = ty.variant_tag_index(tag) {
                    buf[HEAP_HEADER_BYTES] = tag_idx;
                    let arm_tys = &arms[tag];
                    let (offs, _, _) = composite_field_offsets(arm_tys);
                    for ((pty, &poff), pv) in arm_tys.iter().zip(offs.iter()).zip(payloads.iter()) {
                        encode_const_inline(
                            module,
                            data_desc,
                            pty,
                            pv,
                            &mut buf,
                            payload_off + poff,
                            &mut relocs,
                            type_defs,
                        )?;
                    }
                }
            }
        }
        IrType::Nominal(n) => {
            let def = &type_defs[n.id.0 as usize];
            match &def.kind {
                IrTypeDefKind::Record { fields } => {
                    if def.repr_c {
                        obj_align = 16;
                    }
                    for f in fields {
                        obj_align = obj_align.max(mem_layout(&f.ty).1);
                    }
                    if let bf_hir::HirConstVal::Record(vals) = val {
                        for (f, (_, fv)) in fields.iter().zip(vals.iter()) {
                            if def.repr_c {
                                encode_c_field(
                                    module,
                                    data_desc,
                                    &f.ty,
                                    fv,
                                    &mut buf,
                                    payload_off + f.offset as usize,
                                    &mut relocs,
                                    type_defs,
                                )?;
                                continue;
                            }
                            encode_const_inline(
                                module,
                                data_desc,
                                &f.ty,
                                fv,
                                &mut buf,
                                payload_off + f.offset as usize,
                                &mut relocs,
                                type_defs,
                            )?;
                        }
                    }
                }
                IrTypeDefKind::Adt { arms } => {
                    let (_, pal) = variant_payload_layout(arms);
                    obj_align = pal.max(8);
                    let inner_v = match val {
                        bf_hir::HirConstVal::WrapNominal(inner) => inner.as_ref(),
                        other => other,
                    };
                    if let bf_hir::HirConstVal::Variant { tag, payloads } = inner_v {
                        if let Some(tag_idx) = ty.variant_or_adt_tag_index(tag, type_defs) {
                            buf[HEAP_HEADER_BYTES] = tag_idx;
                            let arm_tys = &arms[tag];
                            let (offs, _, _) = composite_field_offsets(arm_tys);
                            for ((pty, &poff), pv) in
                                arm_tys.iter().zip(offs.iter()).zip(payloads.iter())
                            {
                                encode_const_inline(
                                    module,
                                    data_desc,
                                    pty,
                                    pv,
                                    &mut buf,
                                    payload_off + poff,
                                    &mut relocs,
                                    type_defs,
                                )?;
                            }
                        }
                    }
                }
                IrTypeDefKind::Newtype { inner } => {
                    obj_align = mem_layout(inner).1.max(8);
                    let inner_v = match val {
                        bf_hir::HirConstVal::WrapNominal(iv) => iv.as_ref(),
                        other => other,
                    };
                    encode_const_inline(
                        module,
                        data_desc,
                        inner,
                        inner_v,
                        &mut buf,
                        payload_off,
                        &mut relocs,
                        type_defs,
                    )?;
                }
            }
        }
        _ => {}
    }

    define_rodata_blob(module, data_desc, buf, obj_align, &relocs)
}

fn is_c_record(t: &IrType, defs: &[IrTypeDef]) -> bool {
    matches!(t,IrType::Nominal(n) if defs[n.id.0 as usize].repr_c)
}

fn record_offsets(t: &IrType, fields: &[IrType], defs: &[IrTypeDef]) -> (Vec<usize>, usize, usize) {
    if let IrType::Nominal(n) = t
        && let def = &defs[n.id.0 as usize]
        && def.repr_c
        && let IrTypeDefKind::Record { fields } = &def.kind
    {
        return (
            fields.iter().map(|f| f.offset as usize).collect(),
            def.alloc_size as usize,
            16,
        );
    }
    composite_field_offsets(fields)
}

// C constants must not contain relocations to standalone array boxes.
#[allow(clippy::too_many_arguments)]
fn encode_c_field(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    ty: &IrType,
    val: &bf_hir::HirConstVal,
    buf: &mut [u8],
    off: usize,
    relocs: &mut Vec<(usize, DataId)>,
    defs: &[IrTypeDef],
) -> Result<(), String> {
    use bf_hir::HirConstVal as V;
    fn layout(t: &IrType, defs: &[IrTypeDef]) -> (usize, usize) {
        match t {
            IrType::Array(v, len) => {
                let (size, align) = layout(v, defs);
                (size * len, align)
            }
            IrType::Nominal(n) => {
                let IrTypeDefKind::Record { fields } = &defs[n.id.0 as usize].kind else {
                    unreachable!()
                };
                let mut align = 1;
                let mut size = 0;
                for f in fields {
                    let (s, a) = layout(&f.ty, defs);
                    align = align.max(a);
                    size = f.offset as usize + s
                }
                (align_up(size, align), align)
            }
            _ => mem_layout(t),
        }
    }
    match (ty, val) {
        (IrType::Array(t, len), v) => {
            let stride = layout(t, defs).0;
            for i in 0..*len {
                let elem = match v {
                    V::Array(e) => &e[i],
                    V::ArrayRepeat { elem, .. } => elem.as_ref(),
                    _ => return Err("invalid C array constant".into()),
                };
                encode_c_field(
                    module,
                    data_desc,
                    t,
                    elem,
                    buf,
                    off + i * stride,
                    relocs,
                    defs,
                )?
            }
        }
        (IrType::Nominal(n), V::Record(vals)) => {
            let IrTypeDefKind::Record { fields } = &defs[n.id.0 as usize].kind else {
                unreachable!()
            };
            for (f, (_, v)) in fields.iter().zip(vals) {
                encode_c_field(
                    module,
                    data_desc,
                    &f.ty,
                    v,
                    buf,
                    off + f.offset as usize,
                    relocs,
                    defs,
                )?
            }
        }
        _ => encode_const_inline(module, data_desc, ty, val, buf, off, relocs, defs)?,
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_const_inline(
    module: &mut impl Module,
    data_desc: &mut DataDescription,
    ty: &IrType,
    val: &bf_hir::HirConstVal,
    buf: &mut [u8],
    off: usize,
    relocs: &mut Vec<(usize, DataId)>,
    type_defs: &[IrTypeDef],
) -> Result<(), String> {
    if !ty.has_runtime_repr() {
        return Ok(());
    }
    if ty.is_boxed() {
        let child_id = define_boxed_rodata_const(module, data_desc, ty, val, type_defs)?;
        relocs.push((off, child_id));
        return Ok(());
    }
    match ty {
        IrType::Int(k) => {
            let raw: u128 = match val {
                bf_hir::HirConstVal::Int(v) => *v as u128,
                bf_hir::HirConstVal::Uint(v) => *v,
                _ => 0,
            };
            let bytes = raw.to_le_bytes();
            let sz = (k.bit_width() / 8) as usize;
            buf[off..off + sz].copy_from_slice(&bytes[..sz]);
        }
        IrType::Float(FloatKind::F32) => {
            let v = match val {
                bf_hir::HirConstVal::Float(f) => *f as f32,
                _ => 0.0,
            };
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        IrType::Float(FloatKind::F64) => {
            let v = match val {
                bf_hir::HirConstVal::Float(f) => *f,
                _ => 0.0,
            };
            buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
        }
        IrType::Bool => {
            let b = matches!(val, bf_hir::HirConstVal::Bool(true));
            buf[off] = if b { 1 } else { 0 };
        }
        IrType::Char => {
            let c = match val {
                bf_hir::HirConstVal::Char(ch) => *ch as u32,
                _ => 0,
            };
            buf[off..off + 4].copy_from_slice(&c.to_le_bytes());
        }
        IrType::Str => {
            if let bf_hir::HirConstVal::Str(s) = val {
                let child = define_rodata_buf(module, data_desc, s.as_bytes())?;
                relocs.push((off, child));
            }
        }
        IrType::Bytes => {
            if let bf_hir::HirConstVal::Bytes(b) = val {
                let child = define_rodata_buf(module, data_desc, b)?;
                relocs.push((off, child));
                buf[off + 8..off + 16].copy_from_slice(&0u64.to_le_bytes());
                buf[off + 16..off + 24].copy_from_slice(&(b.len() as u64).to_le_bytes());
            }
        }
        IrType::Nullable(inner) => match val {
            bf_hir::HirConstVal::Null => {
                // Zero-initialized bytes represent `null` for both niche and tagged nullables.
            }
            bf_hir::HirConstVal::Some(iv) => {
                if inner.uses_null_niche() {
                    encode_const_inline(module, data_desc, inner, iv, buf, off, relocs, type_defs)?;
                } else {
                    let (_, ial) = mem_layout(inner);
                    let val_off = align_up(1, ial.max(1));
                    buf[off] = 1;
                    encode_const_inline(
                        module,
                        data_desc,
                        inner,
                        iv,
                        buf,
                        off + val_off,
                        relocs,
                        type_defs,
                    )?;
                }
            }
            other => {
                // Unwrapped value widened directly to `T?`.
                if inner.uses_null_niche() {
                    encode_const_inline(
                        module, data_desc, inner, other, buf, off, relocs, type_defs,
                    )?;
                } else {
                    let (_, ial) = mem_layout(inner);
                    let val_off = align_up(1, ial.max(1));
                    buf[off] = 1;
                    encode_const_inline(
                        module,
                        data_desc,
                        inner,
                        other,
                        buf,
                        off + val_off,
                        relocs,
                        type_defs,
                    )?;
                }
            }
        },
        IrType::Array(elem_ty, len) => {
            let (esz, eal) = mem_layout(elem_ty);
            let stride = align_up(esz, eal.max(1));
            match val {
                bf_hir::HirConstVal::Array(elems) => {
                    for (i, ev) in elems.iter().take(*len).enumerate() {
                        encode_const_inline(
                            module,
                            data_desc,
                            elem_ty,
                            ev,
                            buf,
                            off + i * stride,
                            relocs,
                            type_defs,
                        )?;
                    }
                }
                bf_hir::HirConstVal::ArrayRepeat { elem, count } => {
                    let n = (*count).min(*len);
                    if n > 0 && esz > 0 {
                        let mut one = vec![0u8; esz];
                        let mut one_relocs = Vec::new();
                        encode_const_inline(
                            module,
                            data_desc,
                            elem_ty,
                            elem,
                            &mut one,
                            0,
                            &mut one_relocs,
                            type_defs,
                        )?;
                        for i in 0..n {
                            let base = off + i * stride;
                            buf[base..base + esz].copy_from_slice(&one);
                            for &(roff, cid) in &one_relocs {
                                relocs.push((base + roff, cid));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        IrType::Record(fields) => {
            let ftys: Vec<IrType> = fields.values().cloned().collect();
            let (offs, _, _) = composite_field_offsets(&ftys);
            if let bf_hir::HirConstVal::Record(vals) = val {
                for (i, ((_, fty), &foff)) in fields.iter().zip(offs.iter()).enumerate() {
                    if let Some((_, fv)) = vals.get(i) {
                        encode_const_inline(
                            module,
                            data_desc,
                            fty,
                            fv,
                            buf,
                            off + foff,
                            relocs,
                            type_defs,
                        )?;
                    }
                }
            }
        }
        IrType::Tuple(elems) => {
            let (offs, _, _) = composite_field_offsets(elems);
            if let bf_hir::HirConstVal::Tuple(vals) = val {
                for ((ety, &eoff), ev) in elems.iter().zip(offs.iter()).zip(vals.iter()) {
                    encode_const_inline(
                        module,
                        data_desc,
                        ety,
                        ev,
                        buf,
                        off + eoff,
                        relocs,
                        type_defs,
                    )?;
                }
            }
        }
        IrType::Variant(arms) => {
            let (_, pal) = variant_payload_layout(arms);
            let p_off = align_up(1, pal.max(8));
            if let bf_hir::HirConstVal::Variant { tag, payloads } = val {
                if let Some(tag_idx) = ty.variant_tag_index(tag) {
                    buf[off] = tag_idx;
                    let arm_tys = &arms[tag];
                    let (offs, _, _) = composite_field_offsets(arm_tys);
                    for ((pty, &poff), pv) in arm_tys.iter().zip(offs.iter()).zip(payloads.iter()) {
                        encode_const_inline(
                            module,
                            data_desc,
                            pty,
                            pv,
                            buf,
                            off + p_off + poff,
                            relocs,
                            type_defs,
                        )?;
                    }
                }
            }
        }
        IrType::Nominal(n) => {
            let def = &type_defs[n.id.0 as usize];
            match &def.kind {
                IrTypeDefKind::Record { fields } => {
                    if let bf_hir::HirConstVal::Record(vals) = val {
                        for (f, (_, fv)) in fields.iter().zip(vals.iter()) {
                            encode_const_inline(
                                module,
                                data_desc,
                                &f.ty,
                                fv,
                                buf,
                                off + f.offset as usize,
                                relocs,
                                type_defs,
                            )?;
                        }
                    }
                }
                IrTypeDefKind::Adt { arms } => {
                    let (_, pal) = variant_payload_layout(arms);
                    let p_off = align_up(1, pal.max(8));
                    let inner_v = match val {
                        bf_hir::HirConstVal::WrapNominal(iv) => iv.as_ref(),
                        other => other,
                    };
                    if let bf_hir::HirConstVal::Variant { tag, payloads } = inner_v {
                        if let Some(tag_idx) = ty.variant_or_adt_tag_index(tag, type_defs) {
                            buf[off] = tag_idx;
                            let arm_tys = &arms[tag];
                            let (offs, _, _) = composite_field_offsets(arm_tys);
                            for ((pty, &poff), pv) in
                                arm_tys.iter().zip(offs.iter()).zip(payloads.iter())
                            {
                                encode_const_inline(
                                    module,
                                    data_desc,
                                    pty,
                                    pv,
                                    buf,
                                    off + p_off + poff,
                                    relocs,
                                    type_defs,
                                )?;
                            }
                        }
                    }
                }
                IrTypeDefKind::Newtype { inner } => {
                    let inner_v = match val {
                        bf_hir::HirConstVal::WrapNominal(iv) => iv.as_ref(),
                        other => other,
                    };
                    encode_const_inline(
                        module, data_desc, inner, inner_v, buf, off, relocs, type_defs,
                    )?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn sanitize_symbol(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn host_isa(ir: &IrModule, aot: bool, release: bool) -> Result<Arc<dyn TargetIsa>, String> {
    // Verify Stage 4 Perceus IR before touching Cranelift.
    if let Err(errs) = bf_ir::verify_module(ir) {
        let msg = errs
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Err(msg);
    }

    let mut flag_builder = settings::builder();
    // Unrolled field visitors can create frames spanning multiple pages.
    // Probe each page in order so Windows can grow the stack across its guard
    // page. Inline probes also work in standalone binaries without a helper.
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        flag_builder
            .set("enable_probestack", "true")
            .and_then(|_| flag_builder.set("probestack_strategy", "inline"))
            .map_err(|e| format!("failed to configure inline stack probes: {e}"))?;
    }
    // Internal calls return flattened composites and mut write-backs. These
    // can exceed the ISA's return registers (even a Bytes view on x64).
    // Let Cranelift pass a hidden return area on both sides of those calls.
    flag_builder
        .set("enable_multi_ret_implicit_sret", "true")
        .map_err(|e| format!("failed to configure multi-value returns: {e}"))?;
    flag_builder
        .set("enable_llvm_abi_extensions", "true")
        .map_err(|e| format!("failed to configure LLVM ABI extensions: {e}"))?;
    flag_builder
        .set("opt_level", if release { "speed" } else { "none" })
        .map_err(|e| format!("failed to set Cranelift opt_level: {e}"))?;
    flag_builder
        .set("use_colocated_libcalls", "false")
        .map_err(|e| format!("failed to configure Cranelift flags: {e}"))?;
    flag_builder
        .set(
            "is_pic",
            if aot && !cfg!(windows) {
                "true"
            } else {
                "false"
            },
        )
        .map_err(|e| format!("failed to configure Cranelift is_pic: {e}"))?;

    let isa_builder =
        cranelift_native::builder().map_err(|e| format!("host ISA unavailable: {e}"))?;
    let isa: Arc<dyn TargetIsa> = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| format!("failed to build host ISA: {e}"))?;

    Ok(isa)
}
#[derive(Default)]
struct Descriptors {
    arena: TypeOpsArena,
    lookup: Option<FuncId>,
    current: Option<FuncRef>,
    indices: HashMap<Recipe, usize>,
    recipes: Vec<Recipe>,
}
impl Descriptors {
    fn begin(&mut self, module: &mut impl Module, func: &mut cranelift_codegen::ir::Function) {
        self.current = self.lookup.map(|id| module.declare_func_in_func(id, func));
    }
    fn value(&mut self, fb: &mut FunctionBuilder, t: &IrType, defs: &[IrTypeDef]) -> Value {
        self.emit(fb, Recipe::Value(t.clone()), defs, std::ptr::null())
    }
    fn emit(
        &mut self,
        fb: &mut FunctionBuilder,
        r: Recipe,
        defs: &[IrTypeDef],
        lease: *const bf_rt::WorkerLease,
    ) -> Value {
        if let Some(f) = self.current {
            let i = *self.indices.entry(r.clone()).or_insert_with(|| {
                self.recipes.push(r);
                self.recipes.len() - 1
            });
            let idx = fb.ins().iconst(types::I64, i as i64);
            let c = fb.ins().call(f, &[idx]);
            fb.inst_results(c)[0]
        } else {
            let ptr = match r {
                Recipe::Value(t) => self.arena.get_or_build(&t, defs) as usize,
                Recipe::Environment(ts) => self.arena.build_closure_env_ops(&ts, defs) as usize,
                Recipe::Lease => lease as usize,
            };
            fb.ins().iconst(types::I64, ptr as i64)
        }
    }
}
#[derive(Serialize, Deserialize)]
pub struct NativeObject {
    pub object: Vec<u8>,
    pub metadata: Vec<u8>,
    pub clif: ClifDump,
}
/// Include host CPU features as well as the target triple. Verification
/// runs even on a hit so cache reuse cannot suppress IR diagnostics.
pub fn object_target(ir: &IrModule, release: bool) -> Result<String, String> {
    let isa = host_isa(ir, true, release)?;
    Ok(format!(
        "{} {:?} {}",
        isa.triple(),
        isa.isa_flags()
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>(),
        isa.flags()
    ))
}
pub fn compile_object(ir: &IrModule, release: bool) -> Result<NativeObject, String> {
    let isa = host_isa(ir, true, release)?;
    let builder = cranelift_object::ObjectBuilder::new(
        isa.clone(),
        "blowfish",
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| e.to_string())?;
    let compiled = compile_module(
        ir,
        isa,
        cranelift_object::ObjectModule::new(builder),
        true,
        true,
        Box::new(()),
    )?;
    let metadata = serde_json::to_vec(&(&ir.type_defs, &compiled.recipes))
        .map_err(|e| e.to_string())?;
    let mut module = compiled.module;
    let has_exports = ir
        .functions
        .iter()
        .any(|f| f.foreign.as_ref().is_some_and(|e| e.export));
    if ir.main_fn.is_some() || has_exports {
        // The prebuilt runtime reads this table directly, so ordinary builds
        // and Cargo-free `--staticlib` exports need no generated Rust wrapper.
        let id = module
            .declare_data("bf_program_metadata", Linkage::Export, false, false)
            .map_err(|e| e.to_string())?;
        let mut bytes = (metadata.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(&metadata);
        let mut data = DataDescription::new();
        data.set_align(8);
        data.define(bytes.into_boxed_slice());
        module.define_data(id, &data).map_err(|e| e.to_string())?;
    }
    let object = module.finish().emit().map_err(|e| e.to_string())?;
    Ok(NativeObject {
        object,
        metadata,
        clif: ClifDump {
            functions: compiled.clif_dumps,
        },
    })
}
/// Preserve the JIT's IR (including local call linkage) for snapshots.
/// Stop before relocation so inspection never needs to build or load FFI.
pub fn inspect_clif(ir: &IrModule) -> Result<ClifDump, String> {
    let isa = host_isa(ir, false, true)?;
    let builder = JITBuilder::with_isa(isa.clone(), cranelift_module::default_libcall_names());
    let module = JITModule::new(builder);
    let built = compile_module(ir, isa, module, false, false, Box::new(()))?;
    Ok(ClifDump {
        functions: built.clif_dumps,
    })
}

pub fn compile_jit(ir: &IrModule) -> Result<CompiledJit, String> {
    unsafe { compile_with_symbols(ir, &[], Box::new(())) }
}
/// # Safety
/// Symbols must implement the slot ABI of the corresponding imports and
/// remain live through destruction of detached worker threads.
pub unsafe fn compile_with_symbols(
    ir: &IrModule,
    symbols: &[(String, *const u8)],
    guard: Box<dyn Send + Sync>,
) -> Result<CompiledJit, String> {
    unsafe { compile_with_assembly(ir, symbols, guard, false) }
}

/// Compile the JIT module, optionally retaining a native listing for --emit.
///
/// # Safety
/// The symbol and lifetime requirements are identical to [`compile_with_symbols`].
pub unsafe fn compile_with_assembly(
    ir: &IrModule,
    symbols: &[(String, *const u8)],
    guard: Box<dyn Send + Sync>,
    assembly: bool,
) -> Result<CompiledJit, String> {
    for (i, f) in ir.functions.iter().enumerate() {
        if let Some(ext) = &f.foreign
            && !ext.export
        {
            let expected = if ext.source.is_some() {
                format!("__bf_import_{i}")
            } else {
                ext.symbol.clone()
            };
            if !symbols.iter().any(|(key, _)| key == &expected) {
                return Err(format!("unresolved foreign import {}", f.name));
            }
        }
    }
    let isa = host_isa(ir, false, true)?;
    let mut jit_builder =
        JITBuilder::with_isa(isa.clone(), cranelift_module::default_libcall_names());
    register_runtime_symbols(&mut jit_builder);
    for (n, p) in symbols {
        jit_builder.symbol(n, *p);
    }

    let module = JITModule::new(jit_builder);
    let Built {
        mut module,
        trampoline_id,
        test_order,
        test_func_ids,
        thunk_func_ids,
        lease,
        clif_dumps,
        ..
    } = compile_module(ir, isa, module, false, assembly, guard)?;
    module
        .finalize_definitions()
        .map_err(|e| format!("JIT finalize_definitions failed: {e}"))?;

    let main_ptr = trampoline_id.map(|id| module.get_finalized_function(id));
    let mut test_ptrs = HashMap::with_capacity(test_func_ids.len());
    for (name, id) in test_func_ids {
        test_ptrs.insert(name, module.get_finalized_function(id));
    }
    let thunk_ptrs = thunk_func_ids
        .into_iter()
        .map(|id| module.get_finalized_function(id))
        .collect();

    Ok(CompiledJit {
        _module: module,
        _lease: lease,
        main_ptr,
        test_order,
        test_ptrs,
        thunk_ptrs,
        clif: ClifDump {
            functions: clif_dumps,
        },
    })
}

struct Built<M> {
    module: M,
    trampoline_id: Option<FuncId>,
    test_order: Vec<String>,
    test_func_ids: Vec<(String, FuncId)>,
    thunk_func_ids: Vec<FuncId>,
    lease: Arc<bf_rt::WorkerLease>,
    clif_dumps: Vec<ClifFnDump>,
    recipes: Vec<Recipe>,
}
// Cranelift 0.138 cannot encode near page relocations in ARM64 COFF.
// Request far references so that the Windows loader rebases full addresses.
fn object_refs(f: &mut cranelift_codegen::ir::Function, native: bool) {
    if native && cfg!(all(windows, target_arch = "aarch64")) {
        for g in f.global_values.values_mut() {
            if let cranelift_codegen::ir::GlobalValueData::Symbol { colocated, .. } = g {
                *colocated = false;
            }
        }
        for f in f.dfg.ext_funcs.values_mut() {
            f.colocated = false;
        }
    }
}

fn compile_module<M: Module>(
    ir: &IrModule,
    isa: Arc<dyn TargetIsa>,
    mut module: M,
    native: bool,
    assembly: bool,
    guard: Box<dyn Send + Sync>,
) -> Result<Built<M>, String> {
    let disassembler = if assembly {
        Some(isa.to_capstone().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let ptr_ty = module.target_config().pointer_type();
    let c_conv = isa.default_call_conv();

    let (rt, fn_ids) = declare_runtime_funcs(&mut module, ptr_ty, c_conv, |m| {
        let mut ids: Vec<FuncId> = Vec::with_capacity(ir.functions.len());
        for (idx, f) in ir.functions.iter().enumerate() {
            let sig = build_fn_signature(f, &ir.type_defs, ptr_ty, CallConv::Fast);
            let sym = format!("bf_fn_{idx}_{}", sanitize_symbol(&f.name));
            let id = m
                .declare_function(&sym, Linkage::Local, &sig)
                .map_err(|e| format!("failed to declare function `{}`: {e}", f.name))?;
            ids.push(id);
        }
        Ok(ids)
    })?;
    let mut type_ops = Descriptors::default();
    if native {
        let mut sig = Signature::new(c_conv);
        sig.params.push(AbiParam::new(ptr_ty));
        sig.returns.push(AbiParam::new(ptr_ty));
        type_ops.lookup = Some(
            module
                .declare_function("bf_native_descriptor", Linkage::Import, &sig)
                .map_err(|e| e.to_string())?,
        );
    }
    let lease = std::sync::Arc::new(bf_rt::WorkerLease::new());

    // Emit 8-byte-aligned immortal `.rodata` `BfBufHeader` blobs for `Str` & `Bytes` literals.
    let mut data_desc = DataDescription::new();
    let mut string_data_ids: Vec<(DataId, usize)> = Vec::with_capacity(ir.string_table.len());
    for s in &ir.string_table {
        let id = define_rodata_buf(&mut module, &mut data_desc, s.as_bytes())?;
        string_data_ids.push((id, s.len()));
    }
    let mut bytes_data_ids: Vec<(DataId, usize)> = Vec::with_capacity(ir.bytes_table.len());
    for b in &ir.bytes_table {
        let id = define_rodata_buf(&mut module, &mut data_desc, b)?;
        bytes_data_ids.push((id, b.len()));
    }
    let default_assert_fail_data =
        define_rodata_buf(&mut module, &mut data_desc, b"assertion failed")?;

    // Emit immortal `.rodata` blobs (`header == 0`) for top-level `const` items.
    let mut const_data_reprs: Vec<RodataConstRepr> = Vec::with_capacity(ir.const_table.len());
    for c in &ir.const_table {
        let repr =
            define_rodata_const_entry(&mut module, &mut data_desc, &c.ty, &c.val, &ir.type_defs)?;
        const_data_reprs.push(repr);
    }

    // One read-only table per concrete descriptor and adapter sequence.
    // The JIT relocates both data and code references before execution.
    let mut vtables = HashMap::new();
    for inst in ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
    {
        if let IrInst::MakeClosure {
            vtable: Some(key), ..
        } = inst
            && !vtables.contains_key(key)
        {
            let RodataConstRepr::DirectPtr(meta) = const_data_reprs[key.0] else {
                return Err("invalid dynamic descriptor".into());
            };
            let id = module
                .declare_anonymous_data(false, false)
                .map_err(|e| e.to_string())?;
            data_desc.clear();
            data_desc.set_align(8);
            data_desc.define(vec![0u8; (key.1.len() + 1) * 8].into_boxed_slice());
            let gv = module.declare_data_in_data(meta, &mut data_desc);
            data_desc.write_data_addr(0, gv, 0);
            for (i, &idx) in key.1.iter().enumerate() {
                let func = module.declare_func_in_data(fn_ids[idx], &mut data_desc);
                data_desc.write_function_addr(((i + 1) * 8) as u32, func);
            }
            module
                .define_data(id, &data_desc)
                .map_err(|e| e.to_string())?;
            vtables.insert(key.clone(), id);
        }
    }

    // Emit immortal 24-byte `BfClosureEnvHeader` descriptors for first-class named functions.
    let mut fn_name_meta_ids: HashMap<StringId, DataId> = HashMap::new();
    for f in &ir.functions {
        for bb in &f.blocks {
            for inst in &bb.insts {
                if let IrInst::FnValue { name_str_id, .. } = inst
                    && !fn_name_meta_ids.contains_key(name_str_id)
                {
                    let (str_data_id, _) = string_data_ids[name_str_id.0 as usize];
                    let meta_id = define_fn_name_meta(&mut module, &mut data_desc, str_data_id)?;
                    fn_name_meta_ids.insert(*name_str_id, meta_id);
                }
            }
        }
    }

    // Bridge the host OS entry ABI to each distinct monomorphized closure
    // signature. Return values are written into an aligned runtime packet.
    let mut adapters = HashMap::new();
    for inst in ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
    {
        let IrInst::CtorCall {
            op: CtorOp::Concurrent(ConcOp::Spawn { .. }),
            arg_tys,
            ..
        } = inst
        else {
            continue;
        };
        let ty = arg_tys.last().unwrap();
        if adapters.contains_key(ty) {
            continue;
        }
        let IrType::Fn { params, ret } = ty else {
            return Err("invalid worker closure".into());
        };
        let mut sig = Signature::new(c_conv);
        sig.params.extend([AbiParam::new(ptr_ty); 4]);
        let id = module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;
        let mut context = module.make_context();
        context.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut context.func, &mut builder_ctx);
        let b = fb.create_block();
        fb.append_block_params_for_function_params(b);
        fb.switch_to_block(b);
        fb.seal_block(b);
        let values = fb.block_params(b).to_vec();
        let mut fast = Signature::new(CallConv::Fast);
        fast.params
            .extend(vec![AbiParam::new(ptr_ty); 1 + params.len()]);
        fast.returns.extend(
            clif_types(ret, &ir.type_defs, ptr_ty)
                .into_iter()
                .map(AbiParam::new),
        );
        let fast = fb.import_signature(fast);
        let call = fb
            .ins()
            .call_indirect(fast, values[0], &values[1..2 + params.len()]);
        let results = fb.inst_results(call).to_vec();
        store_val_to_mem(&mut fb, ret, &results, values[3], 0, &ir.type_defs, ptr_ty);
        fb.ins().return_(&[]);
        fb.finalize(isa.frontend_config());
        verify_function(&context.func, &*isa)
            .map_err(|e| format!("worker adapter verification: {e}"))?;
        module
            .define_function(id, &mut context)
            .map_err(|e| e.to_string())?;
        adapters.insert(ty.clone(), id);
    }

    // Compile each user function, running `verify_function` and capturing pre-opt & post-opt CLIF.
    let mut clif_dumps = Vec::with_capacity(ir.functions.len());
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut ctx = module.make_context();

    for (idx, f) in ir.functions.iter().enumerate() {
        ctx.clear();
        ctx.func.signature = build_fn_signature(f, &ir.type_defs, ptr_ty, CallConv::Fast);
        if f.foreign.as_ref().is_some_and(|ext| !ext.export) {
            foreign::import(&mut module, &mut ctx, f, ir, idx, rt, &mut type_ops)?;
        } else {
            lower_ir_function(
                f,
                &ir.type_defs,
                &mut ctx.func,
                &mut fb_ctx,
                &mut module,
                &fn_ids,
                &adapters,
                std::sync::Arc::as_ptr(&lease),
                &string_data_ids,
                &bytes_data_ids,
                &const_data_reprs,
                &vtables,
                &fn_name_meta_ids,
                default_assert_fail_data,
                rt,
                &mut type_ops,
                ptr_ty,
                isa.frontend_config(),
            )?;
        }
        if native && f.foreign.as_ref().is_some_and(|ext| ext.export) {
            foreign::export(&mut module, f, ir, idx, fn_ids[idx], rt, &mut type_ops)?;
        }
        object_refs(&mut ctx.func, native);
        verify_function(&ctx.func, &*isa)
            .map_err(|e| format!("Cranelift verify_function failed for `{}`:\n{e}", f.name))?;

        let pre_opt = ctx.func.display().to_string();
        let pre_opt_inst_count = count_clif_insts(&ctx.func);

        ctx.optimize(&*isa, &mut ControlPlane::default())
            .map_err(|e| format!("Cranelift optimize failed for `{}`: {e}", f.name))?;

        let post_opt = ctx.func.display().to_string();
        let post_opt_inst_count = count_clif_insts(&ctx.func);

        ctx.set_disasm(assembly);
        module
            .define_function(fn_ids[idx], &mut ctx)
            .map_err(|e| format!("Cranelift define_function failed for `{}`: {e}", f.name))?;

        // Decode the final instruction buffer, retaining its relocation and
        // trap annotations. No linking or foreign library loading is needed.
        let (asm, code_size) = if let Some(cs) = &disassembler {
            let code = ctx
                .compiled_code()
                .ok_or("missing Cranelift machine code")?;
            (
                code.disassemble(Some(&ctx.func.params), cs)
                    .map_err(|e| e.to_string())?,
                code.code_buffer().len(),
            )
        } else {
            (String::new(), 0)
        };
        clif_dumps.push(ClifFnDump {
            asm,
            code_size,
            name: f.name.clone(),
            pre_opt,
            post_opt,
            pre_opt_inst_count,
            post_opt_inst_count,
        });
    }

    // Emit C-ABI entry trampoline for `main` (if present).
    let trampoline_id = if let Some(main_idx) = ir.main_fn {
        let main_fn = &ir.functions[main_idx];
        let mut sig = Signature::new(c_conv);
        sig.returns.push(AbiParam::new(types::I32));
        let id = module
            .declare_function("bf_main_trampoline", Linkage::Export, &sig)
            .map_err(|e| format!("failed to declare main trampoline: {e}"))?;

        ctx.clear();
        ctx.func.signature = sig;
        build_main_trampoline(
            &mut ctx.func,
            &mut fb_ctx,
            &mut module,
            fn_ids[main_idx],
            main_fn.params.first().map(|p| p.mode),
            &main_fn.ret_ty,
            &ir.type_defs,
            rt,
            &mut type_ops,
            ptr_ty,
            isa.frontend_config(),
        );
        object_refs(&mut ctx.func, native);
        verify_function(&ctx.func, &*isa)
            .map_err(|e| format!("Cranelift verify_function failed for main trampoline:\n{e}"))?;
        module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("failed to define main trampoline: {e}"))?;
        Some(id)
    } else {
        None
    };

    // Emit C-ABI trampolines for all zero-argument root `test_*` functions.
    let mut test_order = Vec::new();
    let mut test_func_ids: Vec<(String, FuncId)> = Vec::new();
    for (idx, f) in ir.functions.iter().enumerate() {
        if f.is_test && f.params.is_empty() {
            let mut sig = Signature::new(c_conv);
            sig.params.push(AbiParam::new(ptr_ty)); // out_msg: *mut *mut BfBufHeader
            sig.returns.push(AbiParam::new(types::I8)); // 1 = pass, 0 = fail
            let id = module
                .declare_function(
                    &format!("bf_test_trampoline_{idx}_{}", sanitize_symbol(&f.name)),
                    Linkage::Export,
                    &sig,
                )
                .map_err(|e| format!("failed to declare test trampoline `{}`: {e}", f.name))?;

            ctx.clear();
            ctx.func.signature = sig;
            build_test_trampoline(
                &mut ctx.func,
                &mut fb_ctx,
                &mut module,
                fn_ids[idx],
                &f.ret_ty,
                &ir.type_defs,
                rt,
                &mut type_ops,
                ptr_ty,
                isa.frontend_config(),
            );
            object_refs(&mut ctx.func, native);
            verify_function(&ctx.func, &*isa).map_err(|e| {
                format!(
                    "Cranelift verify_function failed for test trampoline `{}`:\n{e}",
                    f.name
                )
            })?;
            module
                .define_function(id, &mut ctx)
                .map_err(|e| format!("failed to define test trampoline `{}`: {e}", f.name))?;

            test_order.push(f.name.clone());
            test_func_ids.push((f.name.clone(), id));
        }
    }

    // Emit C-ABI trampolines for lifted `testing.expect_exit` thunks.
    let mut thunk_func_ids: Vec<FuncId> = Vec::with_capacity(ir.expect_exit_thunks.len());
    for (tid, &fn_idx) in ir.expect_exit_thunks.iter().enumerate() {
        let thunk_fn = &ir.functions[fn_idx];
        let mut sig = Signature::new(c_conv);
        sig.returns.push(AbiParam::new(types::I32));
        let id = module
            .declare_function(&format!("bf_thunk_trampoline_{tid}"), Linkage::Export, &sig)
            .map_err(|e| format!("failed to declare thunk trampoline {tid}: {e}"))?;

        ctx.clear();
        ctx.func.signature = sig;
        build_thunk_trampoline(
            &mut ctx.func,
            &mut fb_ctx,
            &mut module,
            fn_ids[fn_idx],
            &thunk_fn.ret_ty,
            &ir.type_defs,
            rt,
            &mut type_ops,
            ptr_ty,
            isa.frontend_config(),
        );
        object_refs(&mut ctx.func, native);
        verify_function(&ctx.func, &*isa)
            .map_err(|e| format!("Cranelift verify_function failed for thunk {tid}:\n{e}"))?;
        module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("failed to define thunk trampoline {tid}: {e}"))?;
        thunk_func_ids.push(id);
    }

    assert!(lease.set(Box::new((type_ops.arena, guard))).is_ok());
    Ok(Built {
        module,
        trampoline_id,
        test_order,
        test_func_ids,
        thunk_func_ids,
        lease,
        clif_dumps,
        recipes: type_ops.recipes,
    })
}
fn build_fn_signature(
    f: &IrFunction,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
    conv: CallConv,
) -> Signature {
    let mut sig = Signature::new(conv);
    for p in &f.params {
        for t in clif_types(&p.ty, type_defs, ptr_ty) {
            sig.params.push(AbiParam::new(t));
        }
    }
    for t in clif_types(&f.ret_ty, type_defs, ptr_ty) {
        sig.returns.push(AbiParam::new(t));
    }
    for &idx in &f.mut_param_indices {
        for t in clif_types(&f.params[idx].ty, type_defs, ptr_ty) {
            sig.returns.push(AbiParam::new(t));
        }
    }
    sig
}

fn count_clif_insts(func: &cranelift_codegen::ir::Function) -> usize {
    let mut count = 0;
    for block in func.layout.blocks() {
        count += func.layout.block_insts(block).count();
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn build_main_trampoline(
    func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut impl Module,
    main_id: FuncId,
    args_mode: Option<bf_ir::ParamMode>,
    main_ret_ty: &IrType,
    type_defs: &[IrTypeDef],
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
    frontend_config: TargetFrontendConfig,
) {
    type_ops.begin(module, func);
    let main_ref = module.declare_func_in_func(main_id, func);
    let invalid_exit_ref = module.declare_func_in_func(rt.trap_invalid_exit, func);
    let ops_to_str_ref = module.declare_func_in_func(rt.ops_to_str, func);
    let ops_drop_ref = module.declare_func_in_func(rt.ops_drop, func);
    let print_bf_str_ref = module.declare_func_in_func(rt.print_bf_str, func);
    let str_drop_ref = module.declare_func_in_func(rt.str_drop, func);

    let mut fb = FunctionBuilder::new(func, fb_ctx);
    let entry = fb.create_block();
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let args = if args_mode.is_some() {
        let f = module.declare_func_in_func(rt.args, fb.func);
        let c = fb.ins().call(f, &[]);
        fb.inst_results(c).to_vec()
    } else {
        Vec::new()
    };
    let call = fb.ins().call(main_ref, &args);
    let res = fb.inst_results(call).to_vec();
    if matches!(args_mode, Some(bf_ir::ParamMode::Borrowed)) {
        let f = module.declare_func_in_func(rt.vec_drop, fb.func);
        let ops = type_ops.value(&mut fb, &IrType::Str, type_defs);
        fb.ins().call(f, &[args[0], ops]);
    }
    match main_ret_ty {
        IrType::Unit => {
            let zero = fb.ins().iconst(types::I32, 0);
            fb.ins().return_(&[zero]);
        }
        IrType::Int(IntKind::I32) => {
            let raw = res[0];
            let code64 = fb.ins().sextend(types::I64, raw);
            emit_exit_code_range_check(&mut fb, code64, invalid_exit_ref);
            fb.ins().return_(&[raw]);
        }
        IrType::Int(IntKind::I64) => {
            let code64 = res[0];
            emit_exit_code_range_check(&mut fb, code64, invalid_exit_ref);
            let code32 = fb.ins().ireduce(types::I32, code64);
            fb.ins().return_(&[code32]);
        }
        IrType::Variant(_) => {
            let slot = alloc_slot_for_type(&mut fb, main_ret_ty);
            let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
            store_val_to_mem(&mut fb, main_ret_ty, &res, slot_ptr, 0, type_defs, ptr_ty);
            let ops_ptr = type_ops.value(&mut fb, main_ret_ty, type_defs);
            let tag_v = if main_ret_ty.is_boxed() {
                fb.ins()
                    .load(types::I8, MemFlagsData::new(), res[0], HEAP_HEADER_BYTES as i32)
            } else {
                res[0]
            };

            let ok_bb = fb.create_block();
            let err_bb = fb.create_block();
            if let Some(ok_idx) = main_ret_ty.variant_tag_index("Ok") {
                let is_ok = fb.ins().icmp_imm_s(IntCC::Equal, tag_v, ok_idx as i64);
                fb.ins().brif(is_ok, ok_bb, &[], err_bb, &[]);
            } else {
                fb.ins().jump(err_bb, &[]);
            }

            fb.switch_to_block(ok_bb);
            fb.seal_block(ok_bb);
            if main_ret_ty.is_rc() {
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let zero = fb.ins().iconst(types::I32, 0);
            fb.ins().return_(&[zero]);

            fb.switch_to_block(err_bb);
            fb.seal_block(err_bb);
            let msg_call = fb.ins().call(ops_to_str_ref, &[slot_ptr, ops_ptr]);
            let msg = fb.inst_results(msg_call)[0];
            let is_err = fb.ins().iconst(types::I8, 1);
            fb.ins().call(print_bf_str_ref, &[is_err, msg]);
            fb.ins().call(str_drop_ref, &[msg]);
            if main_ret_ty.is_rc() {
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let one = fb.ins().iconst(types::I32, 1);
            fb.ins().return_(&[one]);
        }
        _ => {
            if main_ret_ty.is_rc() {
                let slot = alloc_slot_for_type(&mut fb, main_ret_ty);
                let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
                store_val_to_mem(&mut fb, main_ret_ty, &res, slot_ptr, 0, type_defs, ptr_ty);
                let ops_ptr = type_ops.value(&mut fb, main_ret_ty, type_defs);
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let zero = fb.ins().iconst(types::I32, 0);
            fb.ins().return_(&[zero]);
        }
    }
    fb.finalize(frontend_config);
}

/// Builds a C-ABI trampoline `extern "C" fn(out_msg: *mut *mut BfBufHeader) -> u8` for a `test_*` fn.
/// Drops any returned heap value before returning so `--check-leaks` sees zero harness leaks.
#[allow(clippy::too_many_arguments)]
fn build_test_trampoline(
    func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut impl Module,
    test_id: FuncId,
    ret_ty: &IrType,
    type_defs: &[IrTypeDef],
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
    frontend_config: TargetFrontendConfig,
) {
    type_ops.begin(module, func);
    let test_ref = module.declare_func_in_func(test_id, func);
    let dup_ref = module.declare_func_in_func(rt.rc_dup, func);
    let ops_to_str_ref = module.declare_func_in_func(rt.ops_to_str, func);
    let ops_drop_ref = module.declare_func_in_func(rt.ops_drop, func);

    let mut fb = FunctionBuilder::new(func, fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let out_msg_ptr = fb.block_params(entry)[0];
    let null_ptr = fb.ins().iconst(ptr_ty, 0);
    fb.ins().store(MemFlagsData::new(), null_ptr, out_msg_ptr, 0);

    let call = fb.ins().call(test_ref, &[]);
    let res = fb.inst_results(call).to_vec();

    match ret_ty {
        IrType::Variant(arms) => {
            let slot = alloc_slot_for_type(&mut fb, ret_ty);
            let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
            store_val_to_mem(&mut fb, ret_ty, &res, slot_ptr, 0, type_defs, ptr_ty);
            let ops_ptr = type_ops.value(&mut fb, ret_ty, type_defs);
            let tag_v = if ret_ty.is_boxed() {
                fb.ins()
                    .load(types::I8, MemFlagsData::new(), res[0], HEAP_HEADER_BYTES as i32)
            } else {
                res[0]
            };

            let ok_bb = fb.create_block();
            let err_bb = fb.create_block();
            if let Some(ok_idx) = ret_ty.variant_tag_index("Ok") {
                let is_ok = fb.ins().icmp_imm_s(IntCC::Equal, tag_v, ok_idx as i64);
                fb.ins().brif(is_ok, ok_bb, &[], err_bb, &[]);
            } else {
                fb.ins().jump(err_bb, &[]);
            }

            fb.switch_to_block(ok_bb);
            fb.seal_block(ok_bb);
            if ret_ty.is_rc() {
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let pass_v = fb.ins().iconst(types::I8, 1);
            fb.ins().return_(&[pass_v]);

            fb.switch_to_block(err_bb);
            fb.seal_block(err_bb);

            let fail_has_str = matches!(
                arms.get("Fail").map(|v| v.as_slice()),
                Some([IrType::Str])
            );
            if fail_has_str {
                let fail_idx = ret_ty.variant_tag_index("Fail").unwrap();
                let is_fail = fb.ins().icmp_imm_s(IntCC::Equal, tag_v, fail_idx as i64);
                let fail_str_bb = fb.create_block();
                let other_err_bb = fb.create_block();
                let done_err_bb = fb.create_block();
                let msg_param = fb.append_block_param(done_err_bb, ptr_ty);
                fb.ins()
                    .brif(is_fail, fail_str_bb, &[], other_err_bb, &[]);

                fb.switch_to_block(fail_str_bb);
                fb.seal_block(fail_str_bb);
                let s_val = if ret_ty.is_boxed() {
                    let (po, _) = ret_ty.boxed_alloc_metrics(type_defs);
                    fb.ins()
                        .load(ptr_ty, MemFlagsData::new(), res[0], po as i32)
                } else {
                    res[1]
                };
                emit_rc_dup_ptr(&mut fb, s_val, dup_ref);
                fb.ins().jump(done_err_bb, &[s_val.into()]);

                fb.switch_to_block(other_err_bb);
                fb.seal_block(other_err_bb);
                let fmt_call = fb.ins().call(ops_to_str_ref, &[slot_ptr, ops_ptr]);
                let fmt_s = fb.inst_results(fmt_call)[0];
                fb.ins().jump(done_err_bb, &[fmt_s.into()]);

                fb.switch_to_block(done_err_bb);
                fb.seal_block(done_err_bb);
                fb.ins().store(MemFlagsData::new(), msg_param, out_msg_ptr, 0);
            } else {
                let fmt_call = fb.ins().call(ops_to_str_ref, &[slot_ptr, ops_ptr]);
                let fmt_s = fb.inst_results(fmt_call)[0];
                fb.ins().store(MemFlagsData::new(), fmt_s, out_msg_ptr, 0);
            }

            if ret_ty.is_rc() {
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let fail_v = fb.ins().iconst(types::I8, 0);
            fb.ins().return_(&[fail_v]);
        }
        _ => {
            if ret_ty.is_rc() {
                let slot = alloc_slot_for_type(&mut fb, ret_ty);
                let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
                store_val_to_mem(&mut fb, ret_ty, &res, slot_ptr, 0, type_defs, ptr_ty);
                let ops_ptr = type_ops.value(&mut fb, ret_ty, type_defs);
                fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
            }
            let pass_v = fb.ins().iconst(types::I8, 1);
            fb.ins().return_(&[pass_v]);
        }
    }

    fb.seal_all_blocks();
    fb.finalize(frontend_config);
}

#[allow(clippy::too_many_arguments)]
fn build_thunk_trampoline(
    func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut impl Module,
    thunk_id: FuncId,
    ret_ty: &IrType,
    type_defs: &[IrTypeDef],
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
    frontend_config: TargetFrontendConfig,
) {
    type_ops.begin(module, func);
    let thunk_ref = module.declare_func_in_func(thunk_id, func);
    let ops_drop_ref = module.declare_func_in_func(rt.ops_drop, func);

    let mut fb = FunctionBuilder::new(func, fb_ctx);
    let entry = fb.create_block();
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let call = fb.ins().call(thunk_ref, &[]);
    let res = fb.inst_results(call).to_vec();
    if ret_ty.is_rc() {
        let slot = alloc_slot_for_type(&mut fb, ret_ty);
        let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
        store_val_to_mem(&mut fb, ret_ty, &res, slot_ptr, 0, type_defs, ptr_ty);
        let ops_ptr = type_ops.value(&mut fb, ret_ty, type_defs);
        fb.ins().call(ops_drop_ref, &[slot_ptr, ops_ptr]);
    }
    let zero = fb.ins().iconst(types::I32, 0);
    fb.ins().return_(&[zero]);
    fb.finalize(frontend_config);
}

/// Verifies `0 <= code <= 99` on `main` return, trapping via `bf_rt_trap_invalid_exit` otherwise.
fn emit_exit_code_range_check(
    fb: &mut FunctionBuilder,
    code64: Value,
    invalid_exit_ref: FuncRef,
) {
    let lo_ok = fb.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, code64, 0);
    let hi_ok = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, code64, 99);
    let ok = fb.ins().band(lo_ok, hi_ok);
    let ok_bb = fb.create_block();
    let bad_bb = fb.create_block();
    fb.ins().brif(ok, ok_bb, &[], bad_bb, &[]);

    fb.switch_to_block(bad_bb);
    fb.seal_block(bad_bb);
    fb.ins().call(invalid_exit_ref, &[code64]);
    fb.ins().trap(TrapCode::unwrap_user(1));

    fb.switch_to_block(ok_bb);
    fb.seal_block(ok_bb);
}

/// Increment local counts inline. Send shared, sidecar and saturated
/// counts through the runtime, which handles synchronization and overflow.
fn emit_rc_dup_ptr(fb: &mut FunctionBuilder, ptr: Value, slow: FuncRef) {
    let non_null = fb.ins().icmp_imm_s(IntCC::NotEqual, ptr, 0);
    let check_bb = fb.create_block();
    let inc_bb = fb.create_block();
    let done_bb = fb.create_block();
    fb.ins().brif(non_null, check_bb, &[], done_bb, &[]);

    fb.switch_to_block(check_bb);
    let hdr = fb.ins().atomic_load(types::I64, MemFlagsData::new(), ptr);
    let biased = fb.ins().iadd_imm_s(hdr, -1);
    let is_local = fb
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThan, biased, i64::MAX - 1);
    let nonlocal = fb.create_block();
    fb.ins().brif(is_local, inc_bb, &[], nonlocal, &[]);

    fb.switch_to_block(nonlocal);
    let managed = fb.ins().icmp_imm_s(IntCC::NotEqual, hdr, 0);
    let slow_bb = fb.create_block();
    fb.ins().brif(managed, slow_bb, &[], done_bb, &[]);
    fb.switch_to_block(slow_bb);
    fb.ins().call(slow, &[ptr]);
    fb.ins().jump(done_bb, &[]);

    fb.switch_to_block(inc_bb);
    let inc = fb.ins().iadd_imm_s(hdr, 1);
    fb.ins().store(MemFlagsData::new(), inc, ptr, 0);
    fb.ins().jump(done_bb, &[]);

    fb.switch_to_block(done_bb);
}

/// Allocates a zero-initialized stack slot of `size` bytes (rounded up to multiple of 8, min 8).
fn alloc_zeroed_slot(fb: &mut FunctionBuilder, size: usize, align: usize, ptr_ty: Type) -> (StackSlot, Value) {
    let eff_sz = size.max(8).div_ceil(8) * 8;
    let align_shift = align.max(8).trailing_zeros() as u8;
    let slot = fb.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        eff_sz as u32,
        align_shift,
    ));
    let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    for off in (0..eff_sz).step_by(8) {
        fb.ins().store(MemFlagsData::new(), zero, addr, off as i32);
    }
    (slot, addr)
}

fn zero_clif_vals(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
) -> Vec<Value> {
    clif_types(ty, type_defs, ptr_ty)
        .into_iter()
        .map(|ct| match ct {
            types::F32 => fb.ins().f32const(0.0),
            types::F64 => fb.ins().f64const(0.0),
            types::I128 => {
                let z = fb.ins().iconst(types::I64, 0);
                fb.ins().iconcat(z, z)
            }
            other => fb.ins().iconst(other, 0),
        })
        .collect()
}

/// Packs the result of a `bf_rt_*_get` call (which wrote `elem_ty` into zero-initialized `out_ptr`
/// iff `hit != 0`) into `ret_ty` (flat idempotent `Nullable`).
fn pack_nullable_get_result(
    fb: &mut FunctionBuilder,
    hit: Value,
    elem_ty: &IrType,
    ret_ty: &IrType,
    out_ptr: Value,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
) -> Vec<Value> {
    if matches!(elem_ty, IrType::Nullable(_)) || elem_ty.uses_null_niche() {
        // `out_ptr` was zero-initialized (= null) and overwritten with the stored element on hit.
        load_val_from_mem(fb, ret_ty, out_ptr, 0, type_defs, ptr_ty)
    } else {
        let mut v = vec![hit];
        v.extend(load_val_from_mem(fb, elem_ty, out_ptr, 0, type_defs, ptr_ty));
        v
    }
}

/// Builds a 2-arm `[#Ok(T) | #ErrTag]` variant (unboxed `<= 32B` or Perceus-boxed `> 32B`)
/// where `out_ptr` holds the zero-initialized payload buffer (`qwords * 8` bytes) written iff `hit != 0`.
#[allow(clippy::too_many_arguments)]
fn pack_ok_unit_err_variant(
    fb: &mut FunctionBuilder,
    hit: Value,
    ret_ty: &IrType,
    err_tag: &str,
    out_ptr: Value,
    type_defs: &[IrTypeDef],
    ptr_ty: Type,
    alloc_box_ref: Option<FuncRef>,
) -> Vec<Value> {
    let IrType::Variant(arms) = ret_ty else {
        unreachable!("expected Variant return type, got {ret_ty}");
    };
    let ok_idx = ret_ty.variant_tag_index("Ok").unwrap();
    let err_idx = ret_ty.variant_tag_index(err_tag).unwrap();
    let ok_c = fb.ins().iconst(types::I8, ok_idx as i64);
    let err_c = fb.ins().iconst(types::I8, err_idx as i64);
    let tag = fb.ins().select(hit, ok_c, err_c);
    let qwords = variant_payload_qwords(arms);
    if ret_ty.is_boxed() {
        let (payload_off, alloc_sz) = ret_ty.boxed_alloc_metrics(type_defs);
        let (_, p_align) = variant_payload_layout(arms);
        let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
        let al_v = fb.ins().iconst(ptr_ty, p_align.max(8) as i64);
        let call = fb.ins().call(alloc_box_ref.unwrap(), &[sz_v, al_v]);
        let obj_ptr = fb.inst_results(call)[0];
        fb.ins()
            .store(MemFlagsData::new(), tag, obj_ptr, HEAP_HEADER_BYTES as i32);
        for i in 0..qwords {
            let w = fb
                .ins()
                .load(types::I64, MemFlagsData::new(), out_ptr, (i as i32) * 8);
            fb.ins().store(
                MemFlagsData::new(),
                w,
                obj_ptr,
                (payload_off + i * 8) as i32,
            );
        }
        return vec![obj_ptr];
    }
    let mut out = Vec::with_capacity(1 + qwords);
    out.push(tag);
    for i in 0..qwords {
        out.push(fb.ins().load(types::I64, MemFlagsData::new(), out_ptr, (i as i32) * 8));
    }
    out
}

// The fast path must neither duplicate nor destroy owned fields. Restrict it
// to inline values whose complete layout is known to the backend.
fn direct_vec_element(ty: &IrType) -> bool {
    !ty.is_rc()
        && !ty.is_boxed()
        && matches!(
            ty,
            IrType::Int(_)
                | IrType::Float(_)
                | IrType::Char
                | IrType::Bool
                | IrType::Record(_)
                | IrType::Tuple(_)
                | IrType::Nominal(_)
        )
        && mem_layout(ty).0 != 0
}

// Enter the in-bounds block and return the cold block for the existing
// runtime diagnostic or CoW path. Never speculate a payload load.
fn checked_access(
    fb: &mut FunctionBuilder,
    idx: Value,
    len: Value,
    unique: Option<Value>,
) -> Block {
    let fast = fb.create_block();
    let slow = fb.create_block();
    fb.set_cold_block(slow);
    let valid = fb.ins().icmp(IntCC::UnsignedLessThan, idx, len);
    let ok = match unique {
        Some(one) => fb.ins().band(valid, one),
        None => valid,
    };
    fb.ins().brif(ok, fast, &[], slow, &[]);
    fb.switch_to_block(fast);
    slow
}

fn vec_slot(fb: &mut FunctionBuilder, base: Value, idx: Value, ty: &IrType) -> Value {
    let (size, align) = mem_layout(ty);
    let data = align_up(size_of::<BfBufHeader>(), align);
    let offset = fb.ins().imul_imm_s(idx, size as i64);
    let addr = fb.ins().iadd(base, offset);
    fb.ins().iadd_imm_s(addr, data as i64)
}

#[allow(clippy::too_many_arguments)]
fn lower_ir_function(
    f: &IrFunction,
    type_defs: &[IrTypeDef],
    clif_func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut impl Module,
    fn_ids: &[FuncId],
    adapters: &HashMap<IrType, FuncId>,
    lease: *const bf_rt::WorkerLease,
    string_data_ids: &[(DataId, usize)],
    bytes_data_ids: &[(DataId, usize)],
    const_data_reprs: &[RodataConstRepr],
    vtables: &HashMap<(usize, Vec<usize>), DataId>,
    fn_name_meta_ids: &HashMap<StringId, DataId>,
    default_assert_fail_data: DataId,
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
    frontend_config: TargetFrontendConfig,
) -> Result<(), String> {
    type_ops.begin(module, clif_func);
    let mut fn_refs: HashMap<usize, FuncRef> = HashMap::new();
    let mut rt_refs: HashMap<FuncId, FuncRef> = HashMap::new();
    let mut str_gvs: HashMap<StringId, cranelift_codegen::ir::GlobalValue> = HashMap::new();
    let mut bytes_gvs: HashMap<BytesId, cranelift_codegen::ir::GlobalValue> = HashMap::new();
    let mut const_gvs: HashMap<usize, cranelift_codegen::ir::GlobalValue> = HashMap::new();
    let mut fn_meta_gvs: HashMap<StringId, cranelift_codegen::ir::GlobalValue> = HashMap::new();
    let mut assert_fail_gv: Option<cranelift_codegen::ir::GlobalValue> = None;

    let mut fb = FunctionBuilder::new(clif_func, fb_ctx);

    macro_rules! get_rt {
        ($id:expr) => {{
            let id = $id;
            *rt_refs
                .entry(id)
                .or_insert_with(|| module.declare_func_in_func(id, fb.func))
        }};
    }

    macro_rules! ops_const {
        ($ty:expr) => {{ type_ops.value(&mut fb, $ty, type_defs) }};
    }

    // Create all Cranelift blocks upfront with matching typed block parameters.
    let mut block_map: HashMap<BlockId, Block> = HashMap::new();
    let mut vals: HashMap<ValueId, Vec<Value>> = HashMap::new();

    for (idx, bb) in f.blocks.iter().enumerate() {
        let cb = fb.create_block();
        if idx == 0 {
            fb.append_block_params_for_function_params(cb);
            let mut cursor = 0usize;
            let raw_params: Vec<Value> = fb.block_params(cb).to_vec();
            for (val_id, ty) in &bb.params {
                let count = clif_types(ty, type_defs, ptr_ty).len();
                vals.insert(*val_id, raw_params[cursor..cursor + count].to_vec());
                cursor += count;
            }
        } else {
            for (val_id, ty) in &bb.params {
                let mut pvals = Vec::new();
                for ct in clif_types(ty, type_defs, ptr_ty) {
                    pvals.push(fb.append_block_param(cb, ct));
                }
                vals.insert(*val_id, pvals);
            }
        }
        block_map.insert(bb.id, cb);
    }

    for bb in &f.blocks {
        let cb = block_map[&bb.id];
        fb.switch_to_block(cb);

        let mut insts = bb.insts.iter().peekable();
        while let Some(inst) = insts.next() {
            match inst {
                IrInst::ConstInt { dst, ty, val } => {
                    let IrType::Int(k) = ty else { unreachable!() };
                    vals.insert(*dst, vec![emit_int_const(&mut fb, *k, *val as u128)]);
                }
                IrInst::ConstUint { dst, ty, val } => {
                    let IrType::Int(k) = ty else { unreachable!() };
                    vals.insert(*dst, vec![emit_int_const(&mut fb, *k, *val)]);
                }
                IrInst::ConstFloat { dst, ty, val } => {
                    let v = match ty {
                        IrType::Float(FloatKind::F32) => fb.ins().f32const(*val as f32),
                        IrType::Float(FloatKind::F64) => fb.ins().f64const(*val),
                        _ => unreachable!(),
                    };
                    vals.insert(*dst, vec![v]);
                }
                IrInst::ConstBool { dst, val } => {
                    vals.insert(*dst, vec![fb.ins().iconst(types::I8, if *val { 1 } else { 0 })]);
                }
                IrInst::ConstChar { dst, val } => {
                    vals.insert(*dst, vec![fb.ins().iconst(types::I32, *val as u32 as i64)]);
                }
                IrInst::ConstStr { dst, str_id } => {
                    let (data_id, _) = string_data_ids[str_id.0 as usize];
                    let gv = *str_gvs
                        .entry(*str_id)
                        .or_insert_with(|| module.declare_data_in_func(data_id, fb.func));
                    let ptr = fb.ins().symbol_value(ptr_ty, gv);
                    vals.insert(*dst, vec![ptr]);
                }
                IrInst::ConstBytes { dst, bytes_id } => {
                    let (data_id, len) = bytes_data_ids[bytes_id.0 as usize];
                    let gv = *bytes_gvs
                        .entry(*bytes_id)
                        .or_insert_with(|| module.declare_data_in_func(data_id, fb.func));
                    let buf_ptr = fb.ins().symbol_value(ptr_ty, gv);
                    let off = fb.ins().iconst(ptr_ty, 0);
                    let len_v = fb.ins().iconst(ptr_ty, len as i64);
                    vals.insert(*dst, vec![buf_ptr, off, len_v]);
                }
                IrInst::ConstData { dst, const_id, ty } => {
                    let res = match const_data_reprs[*const_id] {
                        RodataConstRepr::ZeroSized => Vec::new(),
                        RodataConstRepr::DirectPtr(data_id) => {
                            let gv = *const_gvs
                                .entry(*const_id)
                                .or_insert_with(|| module.declare_data_in_func(data_id, fb.func));
                            vec![fb.ins().symbol_value(ptr_ty, gv)]
                        }
                        RodataConstRepr::Bytes { data_id, len } => {
                            let gv = *const_gvs
                                .entry(*const_id)
                                .or_insert_with(|| module.declare_data_in_func(data_id, fb.func));
                            let buf_ptr = fb.ins().symbol_value(ptr_ty, gv);
                            let off = fb.ins().iconst(ptr_ty, 0);
                            let len_v = fb.ins().iconst(ptr_ty, len as i64);
                            vec![buf_ptr, off, len_v]
                        }
                        RodataConstRepr::UnboxedBytes(data_id) => {
                            let gv = *const_gvs
                                .entry(*const_id)
                                .or_insert_with(|| module.declare_data_in_func(data_id, fb.func));
                            let ptr = fb.ins().symbol_value(ptr_ty, gv);
                            load_val_from_mem(&mut fb, ty, ptr, 0, type_defs, ptr_ty)
                        }
                    };
                    vals.insert(*dst, res);
                }
                IrInst::ConstNull { dst, inner_ty } => {
                    let full_ty = IrType::Nullable(Box::new(inner_ty.clone()));
                    let zeros = zero_clif_vals(&mut fb, &full_ty, type_defs, ptr_ty);
                    vals.insert(*dst, zeros);
                }
                IrInst::ConstUnit { dst } => {
                    vals.insert(*dst, Vec::new());
                }

                // -------------------------------------------------------------
                // Perceus RC & FBIP Instructions
                // -------------------------------------------------------------
                IrInst::MarkShared { val, ty } => {
                    let slot = alloc_slot_for_type(&mut fb, ty);
                    let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                    store_val_to_mem(&mut fb, ty, &vals[val], addr, 0, type_defs, ptr_ty);
                    let ops = ops_const!(ty);
                    let f = get_rt!(rt.mark_shared);
                    fb.ins().call(f, &[addr, ops]);
                }
                IrInst::ReplyNew {
                    dst,
                    worker,
                    waiter,
                    ..
                } => {
                    let (_, slot) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                    let f = get_rt!(rt.reply_new);
                    let call = fb.ins().call(f, &[vals[worker][0], slot]);
                    vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    vals.insert(
                        *waiter,
                        vec![fb.ins().load(ptr_ty, MemFlagsData::new(), slot, 0)],
                    );
                }
                IrInst::WeakNew { dst, val, .. } | IrInst::WeakUpgrade { dst, val, .. } => {
                    let upgrade = matches!(inst, IrInst::WeakUpgrade { .. });
                    let f = get_rt!(if upgrade {
                        rt.weak_upgrade
                    } else {
                        rt.weak_new
                    });
                    let mut words = vals[val].clone();
                    let call = fb.ins().call(f, &[words[0]]);
                    words[0] = fb.inst_results(call)[0];
                    // Canonical null must not carry stale slice or vtable words.
                    if upgrade && words.len() > 1 {
                        let live = fb.ins().icmp_imm_s(IntCC::NotEqual, words[0], 0);
                        let zero = fb.ins().iconst(ptr_ty, 0);
                        for word in &mut words[1..] {
                            *word = fb.ins().select(live, *word, zero);
                        }
                    }
                    vals.insert(*dst, words);
                }
                IrInst::WeakIsAlive { dst, val } => {
                    let f = get_rt!(rt.weak_is_alive);
                    let call = fb.ins().call(f, &[vals[val][0]]);
                    vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                }
                IrInst::WeakDup { val, .. } | IrInst::WeakDrop { val, .. } => {
                    let f = get_rt!(if matches!(inst, IrInst::WeakDup { .. }) {
                        rt.weak_dup
                    } else {
                        rt.weak_drop
                    });
                    fb.ins().call(f, &[vals[val][0]]);
                }
                IrInst::Dup { val, ty } => {
                    emit_dup_value(
                        &mut fb,
                        ty,
                        &vals[val],
                        type_defs,
                        &mut |fb_inner, id| {
                            *rt_refs
                                .entry(id)
                                .or_insert_with(|| module.declare_func_in_func(id, fb_inner.func))
                        },
                        rt,
                        type_ops,
                        ptr_ty,
                    );
                }
                IrInst::Drop { val, ty } => {
                    emit_drop_value(
                        &mut fb,
                        ty,
                        &vals[val],
                        type_defs,
                        &mut |fb_inner, id| {
                            *rt_refs
                                .entry(id)
                                .or_insert_with(|| module.declare_func_in_func(id, fb_inner.func))
                        },
                        rt,
                        type_ops,
                        ptr_ty,
                    );
                }
                IrInst::IsUnique { dst, val, .. } => {
                    let ptr = vals[val][0];
                    let non_null = fb.ins().icmp_imm_s(IntCC::NotEqual, ptr, 0);
                    let check_bb = fb.create_block();
                    let null_bb = fb.create_block();
                    let done_bb = fb.create_block();
                    let res_p = fb.append_block_param(done_bb, types::I8);
                    fb.ins().brif(non_null, check_bb, &[], null_bb, &[]);

                    fb.switch_to_block(check_bb);
                    let hdr = fb.ins().atomic_load(types::I64, MemFlagsData::new(), ptr);
                    let is_one = fb.ins().icmp_imm_s(IntCC::Equal, hdr, 1);
                    fb.ins().jump(done_bb, &[is_one.into()]);

                    fb.switch_to_block(null_bb);
                    let z = fb.ins().iconst(types::I8, 0);
                    fb.ins().jump(done_bb, &[z.into()]);

                    fb.switch_to_block(done_bb);
                    vals.insert(*dst, vec![res_p]);
                }
                IrInst::DropReuse {
                    dst,
                    val,
                    ty,
                    observer_write,
                } => {
                    let tok = match ty {
                        IrType::RawVal(elem_ty) => {
                            let fref = get_rt!(if *observer_write {
                                rt.rawval_write_prepare
                            } else {
                                rt.rawval_drop_reuse
                            });
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[vals[val][0], e_ops]);
                            fb.inst_results(call)[0]
                        }
                        IrType::Record(_) => {
                            let fref = get_rt!(rt.boxed_record_drop_reuse);
                            let ops_p = ops_const!(ty);
                            let call = fb.ins().call(fref, &[vals[val][0], ops_p]);
                            fb.inst_results(call)[0]
                        }
                        IrType::Variant(_) => {
                            let fref = get_rt!(rt.boxed_variant_drop_reuse);
                            let ops_p = ops_const!(ty);
                            let call = fb.ins().call(fref, &[vals[val][0], ops_p]);
                            fb.inst_results(call)[0]
                        }
                        IrType::Nominal(n) => {
                            let fref = match &type_defs[n.id.0 as usize].kind {
                                IrTypeDefKind::Record { .. } => get_rt!(rt.boxed_record_drop_reuse),
                                IrTypeDefKind::Adt { .. } => get_rt!(rt.boxed_variant_drop_reuse),
                                _ => unreachable!("drop_reuse on non-record/adt nominal {ty}"),
                            };
                            let ops_p = ops_const!(ty);
                            let call = fb.ins().call(fref, &[vals[val][0], ops_p]);
                            fb.inst_results(call)[0]
                        }
                        _ => unreachable!("drop_reuse on unsupported type {ty}"),
                    };
                    vals.insert(*dst, vec![tok]);
                }
                IrInst::AllocBox { dst, elem_ty, val } => {
                    let slot = alloc_slot_for_type(&mut fb, elem_ty);
                    let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
                    store_val_to_mem(&mut fb, elem_ty, &vals[val], slot_ptr, 0, type_defs, ptr_ty);
                    let fref = get_rt!(rt.rawval_alloc);
                    let e_ops = ops_const!(elem_ty);
                    let call = fb.ins().call(fref, &[slot_ptr, e_ops]);
                    vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                }
                IrInst::AllocReuse {
                    dst,
                    token,
                    elem_ty,
                    val,
                } => {
                    let slot = alloc_slot_for_type(&mut fb, elem_ty);
                    let slot_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
                    store_val_to_mem(&mut fb, elem_ty, &vals[val], slot_ptr, 0, type_defs, ptr_ty);
                    let fref = get_rt!(rt.rawval_alloc_reuse);
                    let e_ops = ops_const!(elem_ty);
                    let call = fb.ins().call(fref, &[vals[token][0], slot_ptr, e_ops]);
                    vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                }

                // -------------------------------------------------------------
                // Nullable, Range, Variants, Records, Tuples, Arrays, Nominals
                // -------------------------------------------------------------
                IrInst::MakeSome { dst, inner_ty, val } => {
                    if inner_ty.uses_null_niche() {
                        vals.insert(*dst, vals[val].clone());
                    } else {
                        let one = fb.ins().iconst(types::I8, 1);
                        let mut v = vec![one];
                        v.extend_from_slice(&vals[val]);
                        vals.insert(*dst, v);
                    }
                }
                IrInst::NullableIsSome { dst, inner_ty, val } => {
                    let res = if inner_ty.uses_null_niche() {
                        fb.ins().icmp_imm_s(IntCC::NotEqual, vals[val][0], 0)
                    } else {
                        vals[val][0]
                    };
                    vals.insert(*dst, vec![res]);
                }
                IrInst::NullableUnwrap { dst, inner_ty, val } => {
                    let inner_vals = if inner_ty.uses_null_niche() {
                        vals[val].clone()
                    } else {
                        vals[val][1..].to_vec()
                    };
                    if inner_ty.is_rc() {
                        emit_dup_value(
                            &mut fb,
                            inner_ty,
                            &inner_vals,
                            type_defs,
                            &mut |fb_inner, id| {
                                *rt_refs.entry(id).or_insert_with(|| {
                                    module.declare_func_in_func(id, fb_inner.func)
                                })
                            },
                            rt,
                            type_ops,
                            ptr_ty,
                        );
                    }
                    vals.insert(*dst, inner_vals);
                }
                IrInst::MakeRange {
                    dst, start, end, ..
                } => {
                    let mut v = Vec::new();
                    if let Some(s) = start {
                        v.extend_from_slice(&vals[s]);
                    }
                    if let Some(e) = end {
                        v.extend_from_slice(&vals[e]);
                    }
                    vals.insert(*dst, v);
                }
                IrInst::RangeStart { dst, range, .. } => {
                    vals.insert(*dst, vec![vals[range][0]]);
                }
                IrInst::RangeEnd {
                    dst, kind, range, ..
                } => {
                    let r = &vals[range];
                    let v = match kind {
                        RangeKind::HalfOpen | RangeKind::Inclusive => r[1],
                        RangeKind::To | RangeKind::ToInclusive => r[0],
                        _ => unreachable!("RangeEnd on range without end"),
                    };
                    vals.insert(*dst, vec![v]);
                }
                IrInst::MakeVariant {
                    dst,
                    ty,
                    tag_idx,
                    payloads,
                } => {
                    let arms = variant_arms_of(ty, type_defs);
                    let qwords = variant_payload_qwords(arms);
                    let tag = fb.ins().iconst(types::I8, *tag_idx as i64);
                    let mut out = Vec::with_capacity(1 + qwords);
                    out.push(tag);
                    if qwords > 0 {
                        let (_, p_align) = variant_payload_layout(arms);
                        let (_slot, addr) =
                            alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                        let p_offs = variant_arm_payload_offsets(arms, *tag_idx);
                        for ((pv, pty), poff) in payloads.iter().zip(p_offs) {
                            store_val_to_mem(
                                &mut fb,
                                pty,
                                &vals[pv],
                                addr,
                                poff as i32,
                                type_defs,
                                ptr_ty,
                            );
                        }
                        for i in 0..qwords {
                            out.push(fb.ins().load(
                                types::I64,
                                MemFlagsData::new(),
                                addr,
                                (i as i32) * 8,
                            ));
                        }
                    }
                    vals.insert(*dst, out);
                }
                IrInst::AllocBoxedVariant {
                    dst,
                    ty,
                    tag_idx,
                    payloads,
                } => {
                    let arms = variant_arms_of(ty, type_defs);
                    let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
                    let (_, p_align) = variant_payload_layout(arms);
                    let fref = get_rt!(rt.alloc_box);
                    let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
                    let al_v = fb.ins().iconst(ptr_ty, p_align.max(8) as i64);
                    let call = fb.ins().call(fref, &[sz_v, al_v]);
                    let obj_ptr = fb.inst_results(call)[0];
                    let tag = fb.ins().iconst(types::I8, *tag_idx as i64);
                    fb.ins()
                        .store(MemFlagsData::new(), tag, obj_ptr, HEAP_HEADER_BYTES as i32);
                    let p_offs = variant_arm_payload_offsets(arms, *tag_idx);
                    for ((pv, pty), poff) in payloads.iter().zip(p_offs) {
                        store_val_to_mem(
                            &mut fb,
                            pty,
                            &vals[pv],
                            obj_ptr,
                            (payload_off + poff) as i32,
                            type_defs,
                            ptr_ty,
                        );
                    }
                    vals.insert(*dst, vec![obj_ptr]);
                }
                IrInst::AllocReuseVariant {
                    dst,
                    token,
                    ty,
                    tag_idx,
                    payloads,
                } => {
                    let arms = variant_arms_of(ty, type_defs);
                    let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
                    let (_, p_align) = variant_payload_layout(arms);
                    let fref = get_rt!(rt.box_alloc_reuse);
                    let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
                    let al_v = fb.ins().iconst(ptr_ty, p_align.max(8) as i64);
                    let call = fb.ins().call(fref, &[vals[token][0], sz_v, al_v]);
                    let obj_ptr = fb.inst_results(call)[0];
                    let tag = fb.ins().iconst(types::I8, *tag_idx as i64);
                    fb.ins()
                        .store(MemFlagsData::new(), tag, obj_ptr, HEAP_HEADER_BYTES as i32);
                    let p_offs = variant_arm_payload_offsets(arms, *tag_idx);
                    for ((pv, pty), poff) in payloads.iter().zip(p_offs) {
                        store_val_to_mem(
                            &mut fb,
                            pty,
                            &vals[pv],
                            obj_ptr,
                            (payload_off + poff) as i32,
                            type_defs,
                            ptr_ty,
                        );
                    }
                    vals.insert(*dst, vec![obj_ptr]);
                }
                IrInst::VariantTag { dst, ty, val } => {
                    let tag = if ty.is_boxed() {
                        fb.ins().load(
                            types::I8,
                            MemFlagsData::new(),
                            vals[val][0],
                            HEAP_HEADER_BYTES as i32,
                        )
                    } else {
                        vals[val][0]
                    };
                    vals.insert(*dst, vec![tag]);
                }
                IrInst::VariantPayload {
                    dst,
                    variant_ty,
                    tag_idx,
                    payload_idx,
                    payload_ty,
                    val,
                } => {
                    if !payload_ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else {
                        let arms = variant_arms_of(variant_ty, type_defs);
                        let p_offs = variant_arm_payload_offsets(arms, *tag_idx);
                        let poff = p_offs.get(*payload_idx).copied().unwrap_or(0);
                        let loaded = if variant_ty.is_boxed() {
                            let (payload_off, _) = variant_ty.boxed_alloc_metrics(type_defs);
                            let obj_ptr = vals[val][0];
                            load_val_from_mem(
                                &mut fb,
                                payload_ty,
                                obj_ptr,
                                (payload_off + poff) as i32,
                                type_defs,
                                ptr_ty,
                            )
                        } else {
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_slot, addr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let v_regs = &vals[val];
                            for (i, &w) in v_regs[1..].iter().enumerate() {
                                fb.ins().store(MemFlagsData::new(), w, addr, (i as i32) * 8);
                            }
                            load_val_from_mem(
                                &mut fb,
                                payload_ty,
                                addr,
                                poff as i32,
                                type_defs,
                                ptr_ty,
                            )
                        };
                        // A matched inline arm with a single field owns exactly
                        // that field. Transfer its ownership if the very next
                        // instruction destroys the wrapper. Boxed arms can be
                        // shared and multi-field arms still need sibling drops.
                        let take = payload_ty.is_rc()
                            && !variant_ty.is_boxed()
                            && arms
                                .values()
                                .nth(*tag_idx as usize)
                                .is_some_and(|fields| fields.len() == 1)
                            && matches!(insts.peek(), Some(IrInst::Drop { val: v, ty })
                                if v == val && ty == variant_ty);
                        if take {
                            insts.next();
                        } else if payload_ty.is_rc() {
                            emit_dup_value(
                                &mut fb,
                                payload_ty,
                                &loaded,
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, loaded);
                    }
                }
                IrInst::MakeRecord { dst, fields, .. } => {
                    let mut out = Vec::new();
                    for (fv, _) in fields {
                        out.extend_from_slice(&vals[fv]);
                    }
                    vals.insert(*dst, out);
                }
                IrInst::AllocBoxedRecord { dst, ty, fields }
                | IrInst::AllocReuseRecord { dst, ty, fields, .. } => {
                    let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
                    let ftys: Vec<IrType> = fields.iter().map(|(_, ft)| ft.clone()).collect();
                    let (foffs, _, falign) = record_offsets(ty, &ftys, type_defs);
                    let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
                    let al_v = fb.ins().iconst(ptr_ty, falign.max(8) as i64);
                    let call = if let IrInst::AllocReuseRecord { token, .. } = inst {
                        let fref = get_rt!(rt.box_alloc_reuse);
                        fb.ins().call(fref, &[vals[token][0], sz_v, al_v])
                    } else {
                        let fref = get_rt!(rt.alloc_box);
                        fb.ins().call(fref, &[sz_v, al_v])
                    };
                    let obj_ptr = fb.inst_results(call)[0];
                    for (index, ((fv, fty), foff)) in fields.iter().zip(foffs).enumerate() {
                        if fty.is_rc() && is_c_record(ty, type_defs) {
                            let (size, align) = fty.mem_layout();
                            let (_, addr) = alloc_zeroed_slot(&mut fb, size, align, ptr_ty);
                            store_val_to_mem(&mut fb, fty, &vals[fv], addr, 0, type_defs, ptr_ty);
                            let op = ops_const!(ty);
                            let child = ops_const!(fty);
                            let idx = fb.ins().iconst(ptr_ty, index as i64);
                            let write = fb.ins().iconst(ptr_ty, 1);
                            let func = get_rt!(rt.c_field);
                            fb.ins().call(func, &[obj_ptr, op, idx, addr, child, write]);
                            continue;
                        }
                        store_val_to_mem(
                            &mut fb,
                            fty,
                            &vals[fv],
                            obj_ptr,
                            (payload_off + foff) as i32,
                            type_defs,
                            ptr_ty,
                        );
                    }
                    vals.insert(*dst, vec![obj_ptr]);
                }
                IrInst::RecordField {
                    dst,
                    val,
                    container_ty,
                    field_idx,
                    field_ty,
                } => {
                    if !field_ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else if field_ty.is_rc() && is_c_record(container_ty, type_defs) {
                        let (size, align) = field_ty.mem_layout();
                        let (_, addr) = alloc_zeroed_slot(&mut fb, size, align, ptr_ty);
                        let op = ops_const!(container_ty);
                        let child = ops_const!(field_ty);
                        let idx = fb.ins().iconst(ptr_ty, *field_idx as i64);
                        let write = fb.ins().iconst(ptr_ty, 0);
                        let func = get_rt!(rt.c_field);
                        fb.ins()
                            .call(func, &[vals[val][0], op, idx, addr, child, write]);
                        let data = load_val_from_mem(&mut fb, field_ty, addr, 0, type_defs, ptr_ty);
                        vals.insert(*dst, data);
                    } else {
                        let ftys: Vec<IrType> = match container_ty {
                            IrType::Record(fs) => fs.values().cloned().collect(),
                            IrType::Nominal(n) => match &type_defs[n.id.0 as usize].kind {
                                IrTypeDefKind::Record { fields } => {
                                    fields.iter().map(|f| f.ty.clone()).collect()
                                }
                                _ => Vec::new(),
                            },
                            _ => Vec::new(),
                        };
                        let loaded = if container_ty.is_boxed() {
                            let (payload_off, _) = container_ty.boxed_alloc_metrics(type_defs);
                            let (foffs, _, _) = record_offsets(container_ty, &ftys, type_defs);
                            let foff = foffs[*field_idx];
                            load_val_from_mem(
                                &mut fb,
                                field_ty,
                                vals[val][0],
                                (payload_off + foff) as i32,
                                type_defs,
                                ptr_ty,
                            )
                        } else {
                            let start: usize = ftys[..*field_idx]
                                .iter()
                                .map(|ft| clif_types(ft, type_defs, ptr_ty).len())
                                .sum();
                            let cnt = clif_types(field_ty, type_defs, ptr_ty).len();
                            vals[val][start..start + cnt].to_vec()
                        };
                        if field_ty.is_rc() {
                            emit_dup_value(
                                &mut fb,
                                field_ty,
                                &loaded,
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, loaded);
                    }
                }
                IrInst::MakeTuple { dst, ty, elems } => {
                    if ty.is_boxed() {
                        let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
                        let etys: Vec<IrType> = elems.iter().map(|(_, et)| et.clone()).collect();
                        let (eoffs, _, ealign) = composite_field_offsets(&etys);
                        let fref = get_rt!(rt.alloc_box);
                        let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
                        let al_v = fb.ins().iconst(ptr_ty, ealign.max(8) as i64);
                        let call = fb.ins().call(fref, &[sz_v, al_v]);
                        let obj_ptr = fb.inst_results(call)[0];
                        for ((ev, ety), eoff) in elems.iter().zip(eoffs) {
                            store_val_to_mem(
                                &mut fb,
                                ety,
                                &vals[ev],
                                obj_ptr,
                                (payload_off + eoff) as i32,
                                type_defs,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, vec![obj_ptr]);
                    } else {
                        let mut out = Vec::new();
                        for (ev, _) in elems {
                            out.extend_from_slice(&vals[ev]);
                        }
                        vals.insert(*dst, out);
                    }
                }
                IrInst::TupleField {
                    dst,
                    val,
                    container_ty,
                    index,
                    elem_ty,
                } => {
                    if !elem_ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else {
                        let IrType::Tuple(etys) = container_ty else {
                            unreachable!("TupleField on non-tuple {container_ty}");
                        };
                        let loaded = if container_ty.is_boxed() {
                            let (payload_off, _) = container_ty.boxed_alloc_metrics(type_defs);
                            let (eoffs, _, _) = composite_field_offsets(etys);
                            load_val_from_mem(
                                &mut fb,
                                elem_ty,
                                vals[val][0],
                                (payload_off + eoffs[*index]) as i32,
                                type_defs,
                                ptr_ty,
                            )
                        } else {
                            let start: usize = etys[..*index]
                                .iter()
                                .map(|et| clif_types(et, type_defs, ptr_ty).len())
                                .sum();
                            let cnt = clif_types(elem_ty, type_defs, ptr_ty).len();
                            vals[val][start..start + cnt].to_vec()
                        };
                        if elem_ty.is_rc() {
                            emit_dup_value(
                                &mut fb,
                                elem_ty,
                                &loaded,
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, loaded);
                    }
                }
                IrInst::MakeArray {
                    dst,
                    ty,
                    elem_ty,
                    elems,
                } => {
                    if ty.is_boxed() {
                        let (payload_off, alloc_sz) = ty.boxed_alloc_metrics(type_defs);
                        let (esz, eal) = mem_layout(elem_ty);
                        let stride = align_up(esz, eal.max(1));
                        let fref = get_rt!(rt.alloc_box);
                        let sz_v = fb.ins().iconst(ptr_ty, alloc_sz as i64);
                        let al_v = fb.ins().iconst(ptr_ty, eal.max(8) as i64);
                        let call = fb.ins().call(fref, &[sz_v, al_v]);
                        let obj_ptr = fb.inst_results(call)[0];
                        for (i, ev) in elems.iter().enumerate() {
                            store_val_to_mem(
                                &mut fb,
                                elem_ty,
                                &vals[ev],
                                obj_ptr,
                                (payload_off + i * stride) as i32,
                                type_defs,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, vec![obj_ptr]);
                    } else {
                        let mut out = Vec::new();
                        for ev in elems {
                            out.extend_from_slice(&vals[ev]);
                        }
                        vals.insert(*dst, out);
                    }
                }
                IrInst::MakeArrayRepeat {
                    dst,
                    ty,
                    elem_ty,
                    elem,
                    count,
                } => {
                    if *count == 0 {
                        if elem_ty.is_rc() {
                            emit_drop_value(
                                &mut fb,
                                elem_ty,
                                &vals[elem],
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, Vec::new());
                    } else if ty.is_boxed() {
                        let e_slot = alloc_slot_for_type(&mut fb, elem_ty);
                        let e_ptr = fb.ins().stack_addr(ptr_ty, e_slot, 0);
                        store_val_to_mem(
                            &mut fb,
                            elem_ty,
                            &vals[elem],
                            e_ptr,
                            0,
                            type_defs,
                            ptr_ty,
                        );
                        let a_ops = ops_const!(ty);
                        let fref = get_rt!(rt.boxed_array_repeat);
                        let call = fb.ins().call(fref, &[e_ptr, a_ops]);
                        vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    } else {
                        let one = vals[elem].clone();
                        for _ in 1..*count {
                            if elem_ty.is_rc() {
                                emit_dup_value(
                                    &mut fb,
                                    elem_ty,
                                    &one,
                                    type_defs,
                                    &mut |fb_inner, id| {
                                        *rt_refs.entry(id).or_insert_with(|| {
                                            module.declare_func_in_func(id, fb_inner.func)
                                        })
                                    },
                                    rt,
                                    type_ops,
                                    ptr_ty,
                                );
                            }
                        }
                        let mut out = Vec::with_capacity(one.len() * (*count));
                        for _ in 0..*count {
                            out.extend_from_slice(&one);
                        }
                        vals.insert(*dst, out);
                    }
                }
                IrInst::ArraySlice {
                    dst,
                    val,
                    src_ty,
                    start,
                    dst_ty,
                } => {
                    let IrType::Array(elem_ty, dst_len) = dst_ty else {
                        unreachable!("ArraySlice dst must be Array");
                    };
                    if *dst_len == 0 || !dst_ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else if dst_ty.is_boxed() {
                        let s_slot = alloc_slot_for_type(&mut fb, src_ty);
                        let s_ptr = fb.ins().stack_addr(ptr_ty, s_slot, 0);
                        store_val_to_mem(&mut fb, src_ty, &vals[val], s_ptr, 0, type_defs, ptr_ty);
                        let start_v = fb.ins().iconst(ptr_ty, *start as i64);
                        let s_ops = ops_const!(src_ty);
                        let d_ops = ops_const!(dst_ty);
                        let fref = get_rt!(rt.boxed_array_slice);
                        let call = fb.ins().call(fref, &[s_ptr, start_v, s_ops, d_ops]);
                        vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    } else {
                        let mut out = Vec::new();
                        let (esz, eal) = mem_layout(elem_ty);
                        let stride = align_up(esz, eal.max(1));
                        let payload_off = if src_ty.is_boxed() {
                            src_ty.boxed_alloc_metrics(type_defs).0
                        } else {
                            0
                        };
                        let cnt = clif_types(elem_ty, type_defs, ptr_ty).len();
                        for i in 0..*dst_len {
                            let idx = *start + i;
                            let ev = if src_ty.is_boxed() {
                                load_val_from_mem(
                                    &mut fb,
                                    elem_ty,
                                    vals[val][0],
                                    (payload_off + idx * stride) as i32,
                                    type_defs,
                                    ptr_ty,
                                )
                            } else {
                                vals[val][idx * cnt..(idx + 1) * cnt].to_vec()
                            };
                            if elem_ty.is_rc() {
                                emit_dup_value(
                                    &mut fb,
                                    elem_ty,
                                    &ev,
                                    type_defs,
                                    &mut |fb_inner, id| {
                                        *rt_refs.entry(id).or_insert_with(|| {
                                            module.declare_func_in_func(id, fb_inner.func)
                                        })
                                    },
                                    rt,
                                    type_ops,
                                    ptr_ty,
                                );
                            }
                            out.extend(ev);
                        }
                        vals.insert(*dst, out);
                    }
                }
                IrInst::MakeClosure {
                    dst,
                    vtable,
                    fn_idx,
                    captures,
                    ..
                } => {
                    let fref = *fn_refs.entry(*fn_idx).or_insert_with(|| {
                        module.declare_func_in_func(fn_ids[*fn_idx], fb.func)
                    });
                    let fn_ptr = fb.ins().func_addr(ptr_ty, fref);
                    if captures.is_empty() {
                        let env_ptr = fb.ins().iconst(ptr_ty, 0);
                        vals.insert(*dst, vec![fn_ptr, env_ptr]);
                    } else {
                        let cap_tys: Vec<IrType> =
                            captures.iter().map(|(_, t)| t.clone()).collect();
                        let (offsets, max_align, alloc_size) =
                            bf_ir::compute_closure_env_layout(&cap_tys);
                        let alloc_ref = get_rt!(rt.alloc_box);
                        let sz_v = fb.ins().iconst(ptr_ty, alloc_size as i64);
                        let al_v = fb.ins().iconst(ptr_ty, max_align.max(8) as i64);
                        let call = fb.ins().call(alloc_ref, &[sz_v, al_v]);
                        let env_ptr = fb.inst_results(call)[0];
                        let ops_v =
                            type_ops.emit(&mut fb, Recipe::Environment(cap_tys), type_defs, lease);
                        let null_v = fb.ins().iconst(ptr_ty, 0);
                        fb.ins().store(MemFlagsData::new(), ops_v, env_ptr, 8);
                        fb.ins().store(MemFlagsData::new(), null_v, env_ptr, 16);
                        for ((cv, cty), off) in captures.iter().zip(offsets.into_iter()) {
                            store_val_to_mem(
                                &mut fb,
                                cty,
                                &vals[cv],
                                env_ptr,
                                off as i32,
                                type_defs,
                                ptr_ty,
                            );
                        }
                        if let Some(key) = vtable {
                            let gv = module.declare_data_in_func(vtables[key], fb.func);
                            let table = fb.ins().symbol_value(ptr_ty, gv);
                            vals.insert(*dst, vec![env_ptr, table]);
                        } else {
                            vals.insert(*dst, vec![fn_ptr, env_ptr]);
                        }
                    }
                }
                IrInst::FnValue {
                    dst,
                    fn_idx,
                    name_str_id,
                    ..
                } => {
                    let fref = *fn_refs.entry(*fn_idx).or_insert_with(|| {
                        module.declare_func_in_func(fn_ids[*fn_idx], fb.func)
                    });
                    let fn_ptr = fb.ins().func_addr(ptr_ty, fref);
                    let meta_data_id = fn_name_meta_ids[name_str_id];
                    let meta_gv = *fn_meta_gvs
                        .entry(*name_str_id)
                        .or_insert_with(|| module.declare_data_in_func(meta_data_id, fb.func));
                    let env_ptr = fb.ins().symbol_value(ptr_ty, meta_gv);
                    vals.insert(*dst, vec![fn_ptr, env_ptr]);
                }
                IrInst::LoadCapture {
                    dst,
                    env,
                    offset,
                    ty,
                    ..
                } => {
                    if !ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else {
                        let loaded = load_val_from_mem(
                            &mut fb,
                            ty,
                            vals[env][0],
                            *offset as i32,
                            type_defs,
                            ptr_ty,
                        );
                        if ty.is_rc() {
                            emit_dup_value(
                                &mut fb,
                                ty,
                                &loaded,
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, loaded);
                    }
                }
                IrInst::CallIndirect {
                    dst,
                    slot,
                    mut_out,
                    callee,
                    args,
                    arg_tys,
                    ret_ty,
                    ..
                } => {
                    let mut sig = Signature::new(CallConv::Fast);
                    sig.params.push(AbiParam::new(ptr_ty)); // hidden env_ptr
                    for aty in arg_tys {
                        for ct in clif_types(aty, type_defs, ptr_ty) {
                            sig.params.push(AbiParam::new(ct));
                        }
                    }
                    for ct in clif_types(ret_ty, type_defs, ptr_ty) {
                        sig.returns.push(AbiParam::new(ct));
                    }
                    let ret_len = sig.returns.len();
                    if let Some((_, t)) = mut_out {
                        for ct in clif_types(t, type_defs, ptr_ty) {
                            sig.returns.push(AbiParam::new(ct));
                        }
                    }
                    let sig_ref = fb.import_signature(sig);
                    let (fn_ptr, env_ptr) = if let Some(index) = slot {
                        let addr = fb.ins().load(
                            ptr_ty,
                            MemFlagsData::new(),
                            vals[callee][1],
                            (*index * 8) as i32,
                        );
                        if *index == 0 {
                            vals.insert(*dst, vec![addr]);
                            continue;
                        }
                        (addr, vals[callee][0])
                    } else {
                        (vals[callee][0], vals[callee][1])
                    };
                    let mut call_args = vec![env_ptr];
                    for a in args {
                        call_args.extend_from_slice(&vals[a]);
                    }
                    let call = fb.ins().call_indirect(sig_ref, fn_ptr, &call_args);
                    let results = fb.inst_results(call);
                    if let Some((id, _)) = mut_out {
                        vals.insert(*id, results[ret_len..].to_vec());
                    }
                    vals.insert(*dst, results[..ret_len].to_vec());
                }
                IrInst::ArrayElem {
                    dst,
                    val,
                    arr_ty,
                    index,
                    elem_ty,
                } => {
                    if !elem_ty.has_runtime_repr() {
                        vals.insert(*dst, Vec::new());
                    } else {
                        let loaded = if arr_ty.is_boxed() {
                            let (payload_off, _) = arr_ty.boxed_alloc_metrics(type_defs);
                            let (esz, eal) = mem_layout(elem_ty);
                            let stride = align_up(esz, eal.max(1));
                            load_val_from_mem(
                                &mut fb,
                                elem_ty,
                                vals[val][0],
                                (payload_off + (*index) * stride) as i32,
                                type_defs,
                                ptr_ty,
                            )
                        } else {
                            let cnt = clif_types(elem_ty, type_defs, ptr_ty).len();
                            vals[val][(*index) * cnt..(*index + 1) * cnt].to_vec()
                        };
                        if elem_ty.is_rc() {
                            emit_dup_value(
                                &mut fb,
                                elem_ty,
                                &loaded,
                                type_defs,
                                &mut |fb_inner, id| {
                                    *rt_refs.entry(id).or_insert_with(|| {
                                        module.declare_func_in_func(id, fb_inner.func)
                                    })
                                },
                                rt,
                                type_ops,
                                ptr_ty,
                            );
                        }
                        vals.insert(*dst, loaded);
                    }
                }
                IrInst::WrapNominal {
                    dst,
                    from_ty,
                    to_ty,
                    val,
                } => {
                    if from_ty.is_boxed() == to_ty.is_boxed() {
                        vals.insert(*dst, vals[val].clone());
                    } else {
                        // Boxing an unboxed inner value into a recursive/boxed nominal ADT or newtype.
                        let IrType::Nominal(n) = to_ty else {
                            unreachable!("WrapNominal target must be Nominal");
                        };
                        let def = &type_defs[n.id.0 as usize];
                        let fref = get_rt!(rt.alloc_box);
                        let sz_v = fb.ins().iconst(ptr_ty, def.alloc_size as i64);
                        let al_v = fb.ins().iconst(ptr_ty, (def.align as usize).max(8) as i64);
                        let call = fb.ins().call(fref, &[sz_v, al_v]);
                        let obj_ptr = fb.inst_results(call)[0];
                        match &def.kind {
                            IrTypeDefKind::Adt { .. } => {
                                let v_regs = &vals[val];
                                fb.ins().store(
                                    MemFlagsData::new(),
                                    v_regs[0],
                                    obj_ptr,
                                    HEAP_HEADER_BYTES as i32,
                                );
                                for (i, &w) in v_regs[1..].iter().enumerate() {
                                    fb.ins().store(
                                        MemFlagsData::new(),
                                        w,
                                        obj_ptr,
                                        (def.payload_offset as usize + i * 8) as i32,
                                    );
                                }
                            }
                            IrTypeDefKind::Newtype { .. } => {
                                store_val_to_mem(
                                    &mut fb,
                                    from_ty,
                                    &vals[val],
                                    obj_ptr,
                                    def.payload_offset as i32,
                                    type_defs,
                                    ptr_ty,
                                );
                            }
                            _ => unreachable!(),
                        }
                        vals.insert(*dst, vec![obj_ptr]);
                    }
                }
                IrInst::UnwrapNominal {
                    dst,
                    from_ty,
                    to_ty,
                    val,
                } => {
                    let out = if from_ty.is_boxed() == to_ty.is_boxed() {
                        vals[val].clone()
                    } else {
                        let IrType::Nominal(n) = from_ty else {
                            unreachable!("UnwrapNominal source must be Nominal");
                        };
                        let def = &type_defs[n.id.0 as usize];
                        let obj_ptr = vals[val][0];
                        match &def.kind {
                            IrTypeDefKind::Adt { arms } => {
                                let qwords = variant_payload_qwords(arms);
                                let mut v = Vec::with_capacity(1 + qwords);
                                v.push(fb.ins().load(
                                    types::I8,
                                    MemFlagsData::new(),
                                    obj_ptr,
                                    HEAP_HEADER_BYTES as i32,
                                ));
                                for i in 0..qwords {
                                    v.push(fb.ins().load(
                                        types::I64,
                                        MemFlagsData::new(),
                                        obj_ptr,
                                        (def.payload_offset as usize + i * 8) as i32,
                                    ));
                                }
                                v
                            }
                            IrTypeDefKind::Newtype { .. } => load_val_from_mem(
                                &mut fb,
                                to_ty,
                                obj_ptr,
                                def.payload_offset as i32,
                                type_defs,
                                ptr_ty,
                            ),
                            _ => unreachable!(),
                        }
                    };
                    if to_ty.is_rc() {
                        emit_dup_value(
                            &mut fb,
                            to_ty,
                            &out,
                            type_defs,
                            &mut |fb_inner, id| {
                                *rt_refs.entry(id).or_insert_with(|| {
                                    module.declare_func_in_func(id, fb_inner.func)
                                })
                            },
                            rt,
                            type_ops,
                            ptr_ty,
                        );
                    }
                    vals.insert(*dst, out);
                }

                // -------------------------------------------------------------
                // Strings, Universal `to_str`, `hash`, `RcStats` fields
                // -------------------------------------------------------------
                IrInst::StrConcat { dst, lhs, rhs } => {
                    let fref = get_rt!(rt.str_concat);
                    let call = fb.ins().call(fref, &[vals[lhs][0], vals[rhs][0]]);
                    vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                }
                IrInst::ToStr { dst, val, ty } => {
                    if matches!(ty, IrType::Str) {
                        let s = vals[val][0];
                        let dup_ref = get_rt!(rt.rc_dup);
                        emit_rc_dup_ptr(&mut fb, s, dup_ref);
                        vals.insert(*dst, vec![s]);
                    } else {
                        let slot = alloc_slot_for_type(&mut fb, ty);
                        let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                        store_val_to_mem(&mut fb, ty, &vals[val], addr, 0, type_defs, ptr_ty);
                        let fref = get_rt!(rt.ops_to_str);
                        let ops_p = ops_const!(ty);
                        let call = fb.ins().call(fref, &[addr, ops_p]);
                        vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    }
                }
                IrInst::Hash { dst, val, ty } => {
                    if matches!(ty, IrType::Str) {
                        let fref = get_rt!(rt.str_hash);
                        let call = fb.ins().call(fref, &[vals[val][0]]);
                        vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    } else {
                        let slot = alloc_slot_for_type(&mut fb, ty);
                        let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                        store_val_to_mem(&mut fb, ty, &vals[val], addr, 0, type_defs, ptr_ty);
                        let fref = get_rt!(rt.ops_hash);
                        let ops_p = ops_const!(ty);
                        let call = fb.ins().call(fref, &[addr, ops_p]);
                        vals.insert(*dst, vec![fb.inst_results(call)[0]]);
                    }
                }
                IrInst::StructField {
                    dst,
                    val,
                    field_idx,
                    ..
                } => {
                    vals.insert(*dst, vec![vals[val][*field_idx as usize]]);
                }

                // -------------------------------------------------------------
                // Built-in Constructors (`CtorCall`)
                // -------------------------------------------------------------
                IrInst::CtorCall {
                    dst,
                    op,
                    args,
                    arg_tys,
                    ret_ty,
                } => {
                    let res = match op {
                        CtorOp::Os(operation) => {
                            // Borrow arguments in their native layouts. The runtime
                            // initializes one owned result using the concrete row.
                            let (size, align) = mem_layout(ret_ty);
                            let (_, out) = alloc_zeroed_slot(&mut fb, size.max(1), align, ptr_ty);
                            let zero = fb.ins().iconst(ptr_ty, 0);
                            let mut inputs = [zero; 3];
                            for (i, (a, t)) in args.iter().zip(arg_tys).enumerate() {
                                let slot = alloc_slot_for_type(&mut fb, t);
                                let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                                store_val_to_mem(&mut fb, t, &vals[a], addr, 0, type_defs, ptr_ty);
                                inputs[i] = addr;
                            }
                            let code = fb.ins().iconst(ptr_ty, *operation as i64);
                            let ops = ops_const!(ret_ty);
                            let f = get_rt!(rt.os_call);
                            fb.ins()
                                .call(f, &[code, inputs[0], inputs[1], inputs[2], out, ops]);
                            load_val_from_mem(&mut fb, ret_ty, out, 0, type_defs, ptr_ty)
                        }
                        CtorOp::Concurrent(operation) => {
                            let (size, align) = mem_layout(ret_ty);
                            let (_, out) = alloc_zeroed_slot(&mut fb, size, align, ptr_ty);
                            let zero = fb.ins().iconst(ptr_ty, 0);
                            let out_ops = ops_const!(ret_ty);
                            if let ConcOp::Spawn { mailbox, fallible } = operation {
                                let ty = arg_tys.last().unwrap();
                                let IrType::Fn { ret, .. } = ty else {
                                    unreachable!()
                                };
                                let worker = &vals[args.last().unwrap()];
                                let adapter = module.declare_func_in_func(adapters[ty], fb.func);
                                let entry = fb.ins().func_addr(ptr_ty, adapter);
                                let cap = if !mailbox {
                                    zero
                                } else if args.len() == 1 {
                                    fb.ins().iconst(ptr_ty, 64)
                                } else {
                                    vals[&args[0]][0]
                                };
                                let ret_ops = ops_const!(ret);
                                let failure = if *fallible { out_ops } else { zero };
                                let f = get_rt!(rt.conc_spawn);
                                let arena = type_ops.emit(&mut fb, Recipe::Lease, type_defs, lease);
                                let has_mailbox = fb.ins().iconst(types::I64, i64::from(*mailbox));
                                fb.ins().call(
                                    f,
                                    &[
                                        entry,
                                        worker[0],
                                        worker[1],
                                        cap,
                                        ret_ops,
                                        out,
                                        failure,
                                        arena,
                                        has_mailbox,
                                    ],
                                );
                            } else {
                                use bf_rt::MailOp;
                                let op = match operation {
                                    ConcOp::Send => MailOp::Send,
                                    ConcOp::TrySend => MailOp::TrySend,
                                    ConcOp::Ask => MailOp::Ask,
                                    ConcOp::AskTimeout => MailOp::AskTimeout,
                                    ConcOp::Close => MailOp::Close,
                                    ConcOp::Join => MailOp::Join,
                                    ConcOp::TryJoin => MailOp::TryJoin,
                                    ConcOp::Recv => MailOp::Recv,
                                    ConcOp::TryRecv => MailOp::TryRecv,
                                    ConcOp::RecvTimeout => MailOp::RecvTimeout,
                                    ConcOp::Reply => MailOp::Reply,
                                    ConcOp::Spawn { .. } => unreachable!(),
                                };
                                let ms = if matches!(op, MailOp::AskTimeout | MailOp::RecvTimeout) {
                                    vals[&args[1]][0]
                                } else {
                                    zero
                                };
                                let waiter = if matches!(op, MailOp::Ask | MailOp::AskTimeout) {
                                    vals[&args[args.len() - 2]][0]
                                } else {
                                    zero
                                };
                                let (input, input_ops) = if matches!(
                                    op,
                                    MailOp::Send
                                        | MailOp::TrySend
                                        | MailOp::Ask
                                        | MailOp::AskTimeout
                                        | MailOp::Reply
                                ) {
                                    let ty = arg_tys.last().unwrap();
                                    let slot = alloc_slot_for_type(&mut fb, ty);
                                    let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                                    store_val_to_mem(
                                        &mut fb,
                                        ty,
                                        &vals[args.last().unwrap()],
                                        addr,
                                        0,
                                        type_defs,
                                        ptr_ty,
                                    );
                                    (addr, ops_const!(ty))
                                } else {
                                    (zero, zero)
                                };
                                let id = fb.ins().iconst(types::I64, op as i64);
                                let f = get_rt!(rt.conc_call);
                                fb.ins().call(
                                    f,
                                    &[
                                        id,
                                        vals[&args[0]][0],
                                        input,
                                        input_ops,
                                        ms,
                                        waiter,
                                        out,
                                        out_ops,
                                    ],
                                );
                            }
                            load_val_from_mem(&mut fb, ret_ty, out, 0, type_defs, ptr_ty)
                        }
                        CtorOp::BytesNew => {
                            let slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            let fref = get_rt!(rt.bytes_new);
                            fb.ins().call(fref, &[addr]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, addr, 0, type_defs, ptr_ty)
                        }
                        CtorOp::BytesWithCapacity => {
                            let slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            let fref = get_rt!(rt.bytes_with_capacity);
                            fb.ins().call(fref, &[vals[&args[0]][0], addr]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, addr, 0, type_defs, ptr_ty)
                        }
                        CtorOp::BytesFromStr | CtorOp::BytesFromVecU8 => {
                            let slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            let fref = get_rt!(rt.bytes_from_buf_owned);
                            fb.ins().call(fref, &[vals[&args[0]][0], addr]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, addr, 0, type_defs, ptr_ty)
                        }
                        CtorOp::BytesFromArrayU8 => {
                            let IrType::Array(_, len) = &arg_tys[0] else {
                                unreachable!("Bytes.from([u8; N]) expects array arg");
                            };
                            let data_ptr = if arg_tys[0].is_boxed() {
                                let (po, _) = arg_tys[0].boxed_alloc_metrics(type_defs);
                                fb.ins().iadd_imm_u(vals[&args[0]][0], po as i64)
                            } else if *len == 0 {
                                fb.ins().iconst(ptr_ty, 0)
                            } else {
                                let a_slot = alloc_slot_for_type(&mut fb, &arg_tys[0]);
                                let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                                store_val_to_mem(
                                    &mut fb,
                                    &arg_tys[0],
                                    &vals[&args[0]],
                                    a_ptr,
                                    0,
                                    type_defs,
                                    ptr_ty,
                                );
                                a_ptr
                            };
                            let len_v = fb.ins().iconst(ptr_ty, *len as i64);
                            let out_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.bytes_from_raw);
                            fb.ins().call(fref, &[data_ptr, len_v, out_ptr]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, out_ptr, 0, type_defs, ptr_ty)
                        }
                        CtorOp::StrFromUtf8 => {
                            let b = &vals[&args[0]];
                            let (_s1, out_str) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                            let (_s2, out_err) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                            let fref = get_rt!(rt.str_from_utf8);
                            let call = fb
                                .ins()
                                .call(fref, &[b[0], b[1], b[2], out_str, out_err]);
                            let ok = fb.inst_results(call)[0];
                            let ok_idx = ret_ty.variant_tag_index("Ok").unwrap();
                            let err_idx = ret_ty.variant_tag_index("InvalidUtf8").unwrap();
                            let ok_c = fb.ins().iconst(types::I8, ok_idx as i64);
                            let err_c = fb.ins().iconst(types::I8, err_idx as i64);
                            let tag = fb.ins().select(ok, ok_c, err_c);
                            let str_v = fb.ins().load(types::I64, MemFlagsData::new(), out_str, 0);
                            let err_v = fb.ins().load(types::I64, MemFlagsData::new(), out_err, 0);
                            let payload = fb.ins().select(ok, str_v, err_v);
                            vec![tag, payload]
                        }
                        CtorOp::IntParse | CtorOp::FloatParse => {
                            let s = vals[&args[0]][0];
                            let (_s1, out_val) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                            // Both success payloads occupy one 64-bit variant slot.
                            let (fref, error) = if matches!(op, CtorOp::FloatParse) {
                                let parse = rt_abi::declare_float_parse(module)?;
                                (get_rt!(parse), "InvalidFloat")
                            } else {
                                (get_rt!(rt.int_parse), "InvalidInt")
                            };
                            let call = fb.ins().call(fref, &[s, out_val]);
                            let ok = fb.inst_results(call)[0];
                            let ok_idx = ret_ty.variant_tag_index("Ok").unwrap();
                            let err_idx = ret_ty.variant_tag_index(error).unwrap();

                            let ok_bb = fb.create_block();
                            let err_bb = fb.create_block();
                            let merge_bb = fb.create_block();
                            let tag_p = fb.append_block_param(merge_bb, types::I8);
                            let pay_p = fb.append_block_param(merge_bb, types::I64);
                            fb.ins().brif(ok, ok_bb, &[], err_bb, &[]);

                            fb.switch_to_block(ok_bb);
                            let t_ok = fb.ins().iconst(types::I8, ok_idx as i64);
                            let iv = fb.ins().load(types::I64, MemFlagsData::new(), out_val, 0);
                            fb.ins().jump(merge_bb, &[t_ok.into(), iv.into()]);

                            fb.switch_to_block(err_bb);
                            let t_err = fb.ins().iconst(types::I8, err_idx as i64);
                            let dup_ref = get_rt!(rt.rc_dup);
                            emit_rc_dup_ptr(&mut fb, s, dup_ref);
                            fb.ins().jump(merge_bb, &[t_err.into(), s.into()]);

                            fb.switch_to_block(merge_bb);
                            vec![tag_p, pay_p]
                        }
                        CtorOp::VecNew => {
                            let fref = get_rt!(rt.vec_new);
                            let call = fb.ins().call(fref, &[]);
                            vec![fb.inst_results(call)[0]]
                        }
                        CtorOp::VecWithCapacity => {
                            let IrType::Vec(elem_ty) = ret_ty else {
                                unreachable!()
                            };
                            let fref = get_rt!(rt.vec_with_capacity);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[vals[&args[0]][0], e_ops]);
                            vec![fb.inst_results(call)[0]]
                        }
                        CtorOp::MapNew => {
                            let fref = get_rt!(rt.map_new);
                            let call = fb.ins().call(fref, &[]);
                            vec![fb.inst_results(call)[0]]
                        }
                        CtorOp::WeakNew => unreachable!("weak_new lowered separately"),
                        CtorOp::RawValAlloc => {
                            let IrType::RawVal(elem_ty) = ret_ty else {
                                unreachable!()
                            };
                            let slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            store_val_to_mem(&mut fb, elem_ty, &vals[&args[0]], addr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.rawval_alloc);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[addr, e_ops]);
                            vec![fb.inst_results(call)[0]]
                        }
                    };
                    vals.insert(*dst, res);
                }

                // -------------------------------------------------------------
                // Built-in Read Methods (`ReadMethod`)
                // -------------------------------------------------------------
                IrInst::ReadMethod {
                    dst,
                    op,
                    receiver,
                    recv_ty,
                    args,
                    arg_tys,
                    ret_ty,
                } => {
                    let recv = &vals[receiver];
                    let res = match op {
                        ReadMethodOp::StrLen
                        | ReadMethodOp::StrByteLen
                        | ReadMethodOp::CharUtf8Len => {
                            let func = match op {
                                ReadMethodOp::StrLen => rt.str_char_count,
                                ReadMethodOp::StrByteLen => rt.str_len,
                                _ => rt.char_utf8_len,
                            };
                            let fref = get_rt!(func);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::StrIsCharBoundary => {
                            let fref = get_rt!(rt.str_is_char_boundary);
                            let call = fb.ins().call(fref, &[recv[0], vals[&args[0]][0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::CharIsWhitespace => {
                            let fref = get_rt!(rt.char_is_whitespace);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::StrLowercase | ReadMethodOp::StrUppercase => {
                            let upper = matches!(op, ReadMethodOp::StrUppercase);
                            let flag = fb.ins().iconst(types::I8, upper as i64);
                            let fref = get_rt!(rt.str_case);
                            let call = fb.ins().call(fref, &[recv[0], flag]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::StrIndex | ReadMethodOp::StrGet | ReadMethodOp::StrDecode => {
                            let func = match op {
                                ReadMethodOp::StrIndex => rt.str_index,
                                ReadMethodOp::StrGet => rt.str_get,
                                _ => rt.str_decode,
                            };
                            let fref = get_rt!(func);
                            let call = fb.ins().call(fref, &[recv[0], vals[&args[0]][0]]);
                            let ch = fb.inst_results(call)[0];
                            if matches!(op, ReadMethodOp::StrGet) {
                                let hit = fb.ins().icmp_imm_s(IntCC::NotEqual, ch, -1);
                                let zero = fb.ins().iconst(types::I32, 0);
                                vec![hit, fb.ins().select(hit, ch, zero)]
                            } else {
                                vec![ch]
                            }
                        }
                        ReadMethodOp::StrIsEmpty => {
                            let fref = get_rt!(rt.str_len);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            let len = fb.inst_results(call)[0];
                            vec![fb.ins().icmp_imm_s(IntCC::Equal, len, 0)]
                        }
                        ReadMethodOp::BytesLen => vec![recv[2]],
                        ReadMethodOp::BytesIsEmpty => {
                            vec![fb.ins().icmp_imm_s(IntCC::Equal, recv[2], 0)]
                        }
                        ReadMethodOp::BytesGet => {
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, recv, b_ptr, 0, type_defs, ptr_ty);
                            let (_o, out_ptr) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                            let fref = get_rt!(rt.bytes_get);
                            let call = fb.ins().call(fref, &[b_ptr, vals[&args[0]][0], out_ptr]);
                            let hit = fb.inst_results(call)[0];
                            let byte = fb.ins().load(types::I8, MemFlagsData::new(), out_ptr, 0);
                            vec![hit, byte]
                        }
                        ReadMethodOp::BytesSlice | ReadMethodOp::StrSlice => {
                            let IrType::Range(kind, elem_opt) = &arg_tys[0] else {
                                unreachable!("slice expects Range");
                            };
                            let r_vals = &vals[&args[0]];
                            let z_p = fb.ins().iconst(ptr_ty, 0);
                            let mut to_usize = |v: Value| -> Value {
                                if let Some(IrType::Int(k)) = elem_opt.as_deref()
                                    && k.bit_width() < 64
                                {
                                    fb.ins().uextend(ptr_ty, v)
                                } else {
                                    v
                                }
                            };
                            // Unbounded string slices use the runtime's final byte boundary,
                            // avoiding a separate pass to count the characters.
                            let default_end = if matches!(op, ReadMethodOp::StrSlice) {
                                z_p
                            } else {
                                recv[2]
                            };
                            let (lo, end) = match kind {
                                RangeKind::Full => (z_p, default_end),
                                RangeKind::From => (to_usize(r_vals[0]), default_end),
                                RangeKind::To | RangeKind::ToInclusive => {
                                    (z_p, to_usize(r_vals[0]))
                                }
                                RangeKind::HalfOpen | RangeKind::Inclusive => {
                                    (to_usize(r_vals[0]), to_usize(r_vals[1]))
                                }
                            };
                            // Validate inclusive ends before incrementing: usize::MAX
                            // must never wrap into a successful empty slice.
                            let inclusive =
                                matches!(kind, RangeKind::ToInclusive | RangeKind::Inclusive);
                            if matches!(op, ReadMethodOp::StrSlice) {
                                let bounded = !matches!(kind, RangeKind::From | RangeKind::Full);
                                let bounded = fb.ins().iconst(types::I8, bounded as i64);
                                let inc = fb.ins().iconst(types::I8, inclusive as i64);
                                let fref = get_rt!(rt.str_slice);
                                let call = fb.ins().call(fref, &[recv[0], lo, end, bounded, inc]);
                                let text = fb.inst_results(call)[0];
                                let ok = fb.ins().icmp(IntCC::NotEqual, text, z_p);
                                let yes = fb.ins().iconst(
                                    types::I8,
                                    ret_ty.variant_tag_index("Ok").unwrap() as i64,
                                );
                                let no = fb.ins().iconst(
                                    types::I8,
                                    ret_ty.variant_tag_index("OutOfBounds").unwrap() as i64,
                                );
                                vec![fb.ins().select(ok, yes, no), text]
                            } else {
                                let cmp = if inclusive {
                                    IntCC::UnsignedLessThan
                                } else {
                                    IntCC::UnsignedLessThanOrEqual
                                };
                                let fits = fb.ins().icmp(cmp, end, recv[2]);
                                let hi = if inclusive {
                                    fb.ins().iadd_imm_s(end, 1)
                                } else {
                                    end
                                };
                                let ordered = fb.ins().icmp(IntCC::UnsignedLessThanOrEqual, lo, hi);
                                let ok = fb.ins().band(fits, ordered);
                                // The inline result is tag + three words. Keep the error
                                // payload zeroed and retain the buffer only on success.
                                debug_assert!(!ret_ty.is_boxed());
                                let yes = fb.ins().iconst(
                                    types::I8,
                                    ret_ty.variant_tag_index("Ok").unwrap() as i64,
                                );
                                let no = fb.ins().iconst(
                                    types::I8,
                                    ret_ty.variant_tag_index("OutOfBounds").unwrap() as i64,
                                );
                                let tag = fb.ins().select(ok, yes, no);
                                let offset = fb.ins().iadd(recv[1], lo);
                                let len = fb.ins().isub(hi, lo);
                                let buf = fb.ins().select(ok, recv[0], z_p);
                                let offset = fb.ins().select(ok, offset, z_p);
                                let len = fb.ins().select(ok, len, z_p);
                                let dup = get_rt!(rt.rc_dup);
                                emit_rc_dup_ptr(&mut fb, buf, dup);
                                vec![tag, buf, offset, len]
                            }
                        }
                        ReadMethodOp::BytesTryToArray => {
                            let IrType::Variant(arms) = ret_ty else { unreachable!() };
                            let array = &arms["Ok"][0];
                            let IrType::Array(_, len) = array else { unreachable!() };
                            let (size, align) = mem_layout(array);
                            // The result carries either inline bytes or a single owned box
                            // pointer. Zero padding and the inactive payload on failure.
                            let (_, out) = alloc_zeroed_slot(&mut fb, size, align, ptr_ty);
                            let hit = fb.ins().icmp_imm_s(IntCC::Equal, recv[2], *len as i64);
                            let copy = fb.create_block();
                            let done = fb.create_block();
                            fb.ins().brif(hit, copy, &[], done, &[]);
                            fb.switch_to_block(copy);
                            let dest = if array.is_boxed() {
                                let (offset, bytes) = array.boxed_alloc_metrics(type_defs);
                                let alloc = get_rt!(rt.alloc_box);
                                let size = fb.ins().iconst(ptr_ty, bytes as i64);
                                let align = fb.ins().iconst(ptr_ty, 8);
                                let call = fb.ins().call(alloc, &[size, align]);
                                let object = fb.inst_results(call)[0];
                                fb.ins().store(MemFlagsData::new(), object, out, 0);
                                fb.ins().iadd_imm_u(object, offset as i64)
                            } else {
                                out
                            };
                            // Slices may start at any byte, even in a shared buffer.
                            let base = fb.ins().iadd(recv[0], recv[1]);
                            let src = fb.ins().iadd_imm_u(base, size_of::<BfBufHeader>() as i64);
                            fb.emit_small_memory_copy(
                                frontend_config, dest, src, *len as u64, 8, 1, true, MemFlagsData::new(),
                            );
                            fb.ins().jump(done, &[]);
                            fb.switch_to_block(done);
                            let alloc = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            pack_ok_unit_err_variant(
                                &mut fb, hit, ret_ty, "LengthMismatch", out, type_defs, ptr_ty, alloc,
                            )
                        }
                        ReadMethodOp::BytesCompact => {
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, recv, b_ptr, 0, type_defs, ptr_ty);
                            let out_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.bytes_compact);
                            fb.ins().call(fref, &[b_ptr, out_ptr]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, out_ptr, 0, type_defs, ptr_ty)
                        }
                        ReadMethodOp::BytesReadU16Be
                        | ReadMethodOp::BytesReadU16Le
                        | ReadMethodOp::BytesReadU32Be
                        | ReadMethodOp::BytesReadU32Le
                        | ReadMethodOp::BytesReadU64Be
                        | ReadMethodOp::BytesReadU64Le
                        | ReadMethodOp::BytesReadF32Be
                        | ReadMethodOp::BytesReadF32Le
                        | ReadMethodOp::BytesReadF64Be
                        | ReadMethodOp::BytesReadF64Le => {
                            let fid = match op {
                                ReadMethodOp::BytesReadU16Be => rt.bytes_read_u16_be,
                                ReadMethodOp::BytesReadU16Le => rt.bytes_read_u16_le,
                                ReadMethodOp::BytesReadU32Be => rt.bytes_read_u32_be,
                                ReadMethodOp::BytesReadU32Le => rt.bytes_read_u32_le,
                                ReadMethodOp::BytesReadU64Be => rt.bytes_read_u64_be,
                                ReadMethodOp::BytesReadU64Le => rt.bytes_read_u64_le,
                                ReadMethodOp::BytesReadF32Be => rt.bytes_read_f32_be,
                                ReadMethodOp::BytesReadF32Le => rt.bytes_read_f32_le,
                                ReadMethodOp::BytesReadF64Be => rt.bytes_read_f64_be,
                                ReadMethodOp::BytesReadF64Le => rt.bytes_read_f64_le,
                                _ => unreachable!(),
                            };
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, recv, b_ptr, 0, type_defs, ptr_ty);
                            let (_o, out_ptr) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                            let fref = get_rt!(fid);
                            let call = fb.ins().call(fref, &[b_ptr, vals[&args[0]][0], out_ptr]);
                            let ok = fb.inst_results(call)[0];
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            pack_ok_unit_err_variant(&mut fb, ok, ret_ty, "OutOfBounds", out_ptr, type_defs, ptr_ty, ab)
                        }
                        ReadMethodOp::VecLen => {
                            let fref = get_rt!(rt.vec_len);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::VecCap => {
                            let fref = get_rt!(rt.vec_cap);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::VecIsEmpty => {
                            let fref = get_rt!(rt.vec_len);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            let len = fb.inst_results(call)[0];
                            vec![fb.ins().icmp_imm_s(IntCC::Equal, len, 0)]
                        }
                        ReadMethodOp::VecGet => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let (esz, eal) = mem_layout(elem_ty);
                            let (_o, out_ptr) = alloc_zeroed_slot(&mut fb, esz, eal, ptr_ty);
                            let fref = get_rt!(rt.vec_get);
                            let e_ops = ops_const!(elem_ty);
                            let call =
                                fb.ins().call(fref, &[recv[0], vals[&args[0]][0], out_ptr, e_ops]);
                            let hit = fb.inst_results(call)[0];
                            pack_nullable_get_result(&mut fb, hit, elem_ty, ret_ty, out_ptr, type_defs, ptr_ty)
                        }
                        ReadMethodOp::VecTryGet => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let IrType::Variant(arms) = ret_ty else {
                                unreachable!()
                            };
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_o, out_ptr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let fref = get_rt!(rt.vec_get);
                            let e_ops = ops_const!(elem_ty);
                            let call =
                                fb.ins().call(fref, &[recv[0], vals[&args[0]][0], out_ptr, e_ops]);
                            let hit = fb.inst_results(call)[0];
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            pack_ok_unit_err_variant(&mut fb, hit, ret_ty, "OutOfBounds", out_ptr, type_defs, ptr_ty, ab)
                        }
                        ReadMethodOp::MapLen => {
                            let fref = get_rt!(rt.map_len);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::MapIsEmpty => {
                            let fref = get_rt!(rt.map_len);
                            let call = fb.ins().call(fref, &[recv[0]]);
                            let len = fb.inst_results(call)[0];
                            vec![fb.ins().icmp_imm_s(IntCC::Equal, len, 0)]
                        }
                        ReadMethodOp::MapContainsKey => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(&mut fb, k_ty, &vals[&args[0]], k_ptr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.map_contains_key);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call = fb.ins().call(fref, &[recv[0], k_ptr, k_ops, v_ops]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::MapGet => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(&mut fb, k_ty, &vals[&args[0]], k_ptr, 0, type_defs, ptr_ty);
                            let (vsz, val) = mem_layout(v_ty);
                            let (_o, out_ptr) = alloc_zeroed_slot(&mut fb, vsz, val, ptr_ty);
                            let call = if matches!(**k_ty, IrType::Bytes)
                                && matches!(
                                    **v_ty,
                                    IrType::Int(
                                        IntKind::I64
                                            | IntKind::U64
                                            | IntKind::Usize
                                            | IntKind::Isize
                                    )
                                ) {
                                let fref = get_rt!(rt.map_get_bytes_word);
                                fb.ins().call(fref, &[recv[0], k_ptr, out_ptr])
                            } else {
                                let fref = get_rt!(rt.map_get);
                                let k_ops = ops_const!(k_ty);
                                let v_ops = ops_const!(v_ty);
                                fb.ins()
                                    .call(fref, &[recv[0], k_ptr, out_ptr, k_ops, v_ops])
                            };
                            let hit = fb.inst_results(call)[0];
                            pack_nullable_get_result(&mut fb, hit, v_ty, ret_ty, out_ptr, type_defs, ptr_ty)
                        }
                        ReadMethodOp::MapTryGet => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let IrType::Variant(arms) = ret_ty else {
                                unreachable!()
                            };
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(&mut fb, k_ty, &vals[&args[0]], k_ptr, 0, type_defs, ptr_ty);
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_o, out_ptr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let fref = get_rt!(rt.map_get);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call =
                                fb.ins().call(fref, &[recv[0], k_ptr, out_ptr, k_ops, v_ops]);
                            let hit = fb.inst_results(call)[0];
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            pack_ok_unit_err_variant(
                                &mut fb, hit, ret_ty, "Missing", out_ptr, type_defs, ptr_ty, ab,
                            )
                        }
                        ReadMethodOp::WeakIsAlive | ReadMethodOp::WeakUpgrade => {
                            unreachable!("weak operations lowered separately")
                        }
                        ReadMethodOp::RawValRead => {
                            let IrType::RawVal(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let out_slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.rawval_read);
                            let e_ops = ops_const!(elem_ty);
                            fb.ins().call(fref, &[recv[0], out_ptr, e_ops]);
                            load_val_from_mem(&mut fb, elem_ty, out_ptr, 0, type_defs, ptr_ty)
                        }
                        ReadMethodOp::RawValIntoInner => {
                            let IrType::RawVal(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let out_slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.rawval_into_inner);
                            let e_ops = ops_const!(elem_ty);
                            fb.ins().call(fref, &[recv[0], out_ptr, e_ops]);
                            load_val_from_mem(&mut fb, elem_ty, out_ptr, 0, type_defs, ptr_ty)
                        }
                        ReadMethodOp::RawValClone => {
                            let IrType::RawVal(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let fref = get_rt!(rt.rawval_clone);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[recv[0], e_ops]);
                            vec![fb.inst_results(call)[0]]
                        }
                        ReadMethodOp::ArrayIsEmpty => {
                            let IrType::Array(_, n) = recv_ty else {
                                unreachable!()
                            };
                            vec![fb.ins().iconst(types::I8, if *n == 0 { 1 } else { 0 })]
                        }
                        ReadMethodOp::ArrayGet | ReadMethodOp::ArrayTryGet => {
                            let IrType::Array(elem_ty, n) = recv_ty else {
                                unreachable!()
                            };
                            let idx_v = vals[&args[0]][0];
                            let len_v = fb.ins().iconst(ptr_ty, *n as i64);
                            let in_bounds =
                                fb.ins().icmp(IntCC::UnsignedLessThan, idx_v, len_v);
                            let (esz, eal) = mem_layout(elem_ty);
                            let stride = align_up(esz, eal.max(1));
                            let (_o, out_ptr) = alloc_zeroed_slot(&mut fb, esz, eal, ptr_ty);

                            let hit_bb = fb.create_block();
                            let miss_bb = fb.create_block();
                            let done_bb = fb.create_block();
                            fb.ins().brif(in_bounds, hit_bb, &[], miss_bb, &[]);

                            fb.switch_to_block(hit_bb);
                            if elem_ty.has_runtime_repr() && *n > 0 {
                                let base_ptr = if recv_ty.is_boxed() {
                                    let (po, _) = recv_ty.boxed_alloc_metrics(type_defs);
                                    fb.ins().iadd_imm_u(recv[0], po as i64)
                                } else {
                                    let a_slot = alloc_slot_for_type(&mut fb, recv_ty);
                                    let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                                    store_val_to_mem(
                                        &mut fb, recv_ty, recv, a_ptr, 0, type_defs, ptr_ty,
                                    );
                                    a_ptr
                                };
                                let stride_v = fb.ins().iconst(ptr_ty, stride as i64);
                                let byte_off = fb.ins().imul(idx_v, stride_v);
                                let elem_addr = fb.ins().iadd(base_ptr, byte_off);
                                let loaded = load_val_from_mem(
                                    &mut fb, elem_ty, elem_addr, 0, type_defs, ptr_ty,
                                );
                                if elem_ty.is_rc() {
                                    emit_dup_value(
                                        &mut fb,
                                        elem_ty,
                                        &loaded,
                                        type_defs,
                                        &mut |fb_inner, id| {
                                            *rt_refs.entry(id).or_insert_with(|| {
                                                module.declare_func_in_func(id, fb_inner.func)
                                            })
                                        },
                                        rt,
                                        type_ops,
                                        ptr_ty,
                                    );
                                }
                                store_val_to_mem(
                                    &mut fb, elem_ty, &loaded, out_ptr, 0, type_defs, ptr_ty,
                                );
                            }
                            fb.ins().jump(done_bb, &[]);

                            fb.switch_to_block(miss_bb);
                            fb.ins().jump(done_bb, &[]);

                            fb.switch_to_block(done_bb);
                            if *op == ReadMethodOp::ArrayGet {
                                pack_nullable_get_result(
                                    &mut fb, in_bounds, elem_ty, ret_ty, out_ptr, type_defs, ptr_ty,
                                )
                            } else {
                                let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                                pack_ok_unit_err_variant(
                                    &mut fb,
                                    in_bounds,
                                    ret_ty,
                                    "OutOfBounds",
                                    out_ptr,
                                    type_defs,
                                    ptr_ty,
                                    ab,
                                )
                            }
                        }
                    };
                    vals.insert(*dst, res);
                }

                // -------------------------------------------------------------
                // Built-in In-Out `mut self` Methods (`MutMethod`)
                // -------------------------------------------------------------
                IrInst::MutMethod {
                    dst,
                    new_recv,
                    op,
                    receiver,
                    recv_ty,
                    args,
                    ret_ty,
                    ..
                } => {
                    let recv = &vals[receiver];
                    let (dst_vals, updated_recv) = match op {
                        MutMethodOp::BytesPush
                        | MutMethodOp::BytesAppend
                        | MutMethodOp::BytesClear
                        | MutMethodOp::BytesTruncate
                        | MutMethodOp::BytesWriteU16Be
                        | MutMethodOp::BytesWriteU16Le
                        | MutMethodOp::BytesWriteU32Be
                        | MutMethodOp::BytesWriteU32Le
                        | MutMethodOp::BytesWriteU64Be
                        | MutMethodOp::BytesWriteU64Le => {
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, recv, b_ptr, 0, type_defs, ptr_ty);
                            match op {
                                MutMethodOp::BytesPush => {
                                    let fref = get_rt!(rt.bytes_push);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesAppend => {
                                    let o_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                                    let o_ptr = fb.ins().stack_addr(ptr_ty, o_slot, 0);
                                    store_val_to_mem(&mut fb, &IrType::Bytes, &vals[&args[0]], o_ptr, 0, type_defs, ptr_ty);
                                    let fref = get_rt!(rt.bytes_append);
                                    fb.ins().call(fref, &[b_ptr, o_ptr]);
                                }
                                MutMethodOp::BytesClear => {
                                    let fref = get_rt!(rt.bytes_clear);
                                    fb.ins().call(fref, &[b_ptr]);
                                }
                                MutMethodOp::BytesTruncate => {
                                    let fref = get_rt!(rt.bytes_truncate);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU16Be => {
                                    let fref = get_rt!(rt.bytes_write_u16_be);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU16Le => {
                                    let fref = get_rt!(rt.bytes_write_u16_le);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU32Be => {
                                    let fref = get_rt!(rt.bytes_write_u32_be);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU32Le => {
                                    let fref = get_rt!(rt.bytes_write_u32_le);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU64Be => {
                                    let fref = get_rt!(rt.bytes_write_u64_be);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                MutMethodOp::BytesWriteU64Le => {
                                    let fref = get_rt!(rt.bytes_write_u64_le);
                                    fb.ins().call(fref, &[b_ptr, vals[&args[0]][0]]);
                                }
                                _ => unreachable!(),
                            }
                            let loaded = load_val_from_mem(&mut fb, &IrType::Bytes, b_ptr, 0, type_defs, ptr_ty);
                            (Vec::new(), loaded)
                        }
                        MutMethodOp::VecPush => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let item_slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let item_ptr = fb.ins().stack_addr(ptr_ty, item_slot, 0);
                            store_val_to_mem(&mut fb, elem_ty, &vals[&args[0]], item_ptr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.vec_push);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[recv[0], item_ptr, e_ops]);
                            (Vec::new(), vec![fb.inst_results(call)[0]])
                        }
                        MutMethodOp::VecTake | MutMethodOp::VecRestore => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            let take = *op == MutMethodOp::VecTake;
                            if !take {
                                store_val_to_mem(
                                    &mut fb,
                                    elem_ty,
                                    &vals[&args[1]],
                                    addr,
                                    0,
                                    type_defs,
                                    ptr_ty,
                                );
                            }
                            let fref = if take {
                                get_rt!(rt.vec_take)
                            } else {
                                get_rt!(rt.vec_restore)
                            };
                            let ops = ops_const!(elem_ty);
                            let call = fb
                                .ins()
                                .call(fref, &[recv[0], vals[&args[0]][0], addr, ops]);
                            let updated = fb.inst_results(call)[0];
                            let result = if take {
                                load_val_from_mem(&mut fb, elem_ty, addr, 0, type_defs, ptr_ty)
                            } else {
                                vec![]
                            };
                            (result, vec![updated])
                        }
                        MutMethodOp::VecPop => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let IrType::Variant(arms) = ret_ty else {
                                unreachable!()
                            };
                            let v_slot = fb.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                8,
                                3,
                            ));
                            let v_ptr = fb.ins().stack_addr(ptr_ty, v_slot, 0);
                            fb.ins().store(MemFlagsData::new(), recv[0], v_ptr, 0);
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_o, out_ptr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let fref = get_rt!(rt.vec_pop);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[v_ptr, out_ptr, e_ops]);
                            let hit = fb.inst_results(call)[0];
                            let upd = fb.ins().load(ptr_ty, MemFlagsData::new(), v_ptr, 0);
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            let var = pack_ok_unit_err_variant(&mut fb, hit, ret_ty, "Empty", out_ptr, type_defs, ptr_ty, ab);
                            (var, vec![upd])
                        }
                        MutMethodOp::VecSwapRemove => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let IrType::Variant(arms) = ret_ty else {
                                unreachable!()
                            };
                            let v_slot = fb.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                8,
                                3,
                            ));
                            let v_ptr = fb.ins().stack_addr(ptr_ty, v_slot, 0);
                            fb.ins().store(MemFlagsData::new(), recv[0], v_ptr, 0);
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_o, out_ptr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let fref = get_rt!(rt.vec_swap_remove);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb
                                .ins()
                                .call(fref, &[v_ptr, vals[&args[0]][0], out_ptr, e_ops]);
                            let hit = fb.inst_results(call)[0];
                            let upd = fb.ins().load(ptr_ty, MemFlagsData::new(), v_ptr, 0);
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            let var = pack_ok_unit_err_variant(
                                &mut fb,
                                hit,
                                ret_ty,
                                "OutOfBounds",
                                out_ptr,
                                type_defs,
                                ptr_ty,
                                ab,
                            );
                            (var, vec![upd])
                        }
                        MutMethodOp::VecClear => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let fref = get_rt!(rt.vec_clear);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[recv[0], e_ops]);
                            (Vec::new(), vec![fb.inst_results(call)[0]])
                        }
                        MutMethodOp::VecShrinkToFit => {
                            let IrType::Vec(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let fref = get_rt!(rt.vec_shrink_to_fit);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb.ins().call(fref, &[recv[0], e_ops]);
                            (Vec::new(), vec![fb.inst_results(call)[0]])
                        }
                        MutMethodOp::MapInsert => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(&mut fb, k_ty, &vals[&args[0]], k_ptr, 0, type_defs, ptr_ty);
                            let v_slot = alloc_slot_for_type(&mut fb, v_ty);
                            let v_ptr = fb.ins().stack_addr(ptr_ty, v_slot, 0);
                            store_val_to_mem(&mut fb, v_ty, &vals[&args[1]], v_ptr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.map_insert);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call = fb.ins().call(fref, &[recv[0], k_ptr, v_ptr, k_ops, v_ops]);
                            (Vec::new(), vec![fb.inst_results(call)[0]])
                        }
                        MutMethodOp::MapRemove => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let IrType::Variant(arms) = ret_ty else {
                                unreachable!()
                            };
                            let m_slot = fb.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                8,
                                3,
                            ));
                            let m_ptr = fb.ins().stack_addr(ptr_ty, m_slot, 0);
                            fb.ins().store(MemFlagsData::new(), recv[0], m_ptr, 0);
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(&mut fb, k_ty, &vals[&args[0]], k_ptr, 0, type_defs, ptr_ty);
                            let qwords = variant_payload_qwords(arms);
                            let (_, p_align) = variant_payload_layout(arms);
                            let (_o, out_ptr) =
                                alloc_zeroed_slot(&mut fb, qwords * 8, p_align.max(8), ptr_ty);
                            let fref = get_rt!(rt.map_remove);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call =
                                fb.ins().call(fref, &[m_ptr, k_ptr, out_ptr, k_ops, v_ops]);
                            let hit = fb.inst_results(call)[0];
                            let upd = fb.ins().load(ptr_ty, MemFlagsData::new(), m_ptr, 0);
                            let ab = ret_ty.is_boxed().then(|| get_rt!(rt.alloc_box));
                            let var =
                                pack_ok_unit_err_variant(&mut fb, hit, ret_ty, "Missing", out_ptr, type_defs, ptr_ty, ab);
                            (var, vec![upd])
                        }
                        MutMethodOp::MapClear => {
                            let IrType::Map(k_ty, v_ty) = recv_ty else {
                                unreachable!()
                            };
                            let fref = get_rt!(rt.map_clear);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call = fb.ins().call(fref, &[recv[0], k_ops, v_ops]);
                            (Vec::new(), vec![fb.inst_results(call)[0]])
                        }
                        MutMethodOp::RawValWrite => {
                            // Normally lowered to explicit reuse by FBIP in `bf-ir`; fallback here.
                            let IrType::RawVal(elem_ty) = recv_ty else {
                                unreachable!()
                            };
                            let drop_f = get_rt!(rt.rawval_write_prepare);
                            let alloc_f = get_rt!(rt.rawval_alloc_reuse);
                            let e_ops = ops_const!(elem_ty);
                            let tok_c = fb.ins().call(drop_f, &[recv[0], e_ops]);
                            let tok = fb.inst_results(tok_c)[0];
                            let slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                            store_val_to_mem(&mut fb, elem_ty, &vals[&args[0]], addr, 0, type_defs, ptr_ty);
                            let new_c = fb.ins().call(alloc_f, &[tok, addr, e_ops]);
                            (Vec::new(), vec![fb.inst_results(new_c)[0]])
                        }
                    };
                    vals.insert(*dst, dst_vals);
                    vals.insert(*new_recv, updated_recv);
                }

                // -------------------------------------------------------------
                // Indexing (`IndexRead` / `IndexWrite`)
                // -------------------------------------------------------------
                IrInst::IndexRead {
                    dst,
                    receiver,
                    recv_ty,
                    index,
                    elem_ty,
                    ..
                } => {
                    let recv = &vals[receiver];
                    let res = match recv_ty {
                        IrType::Bytes => {
                            // Bytes is already (buffer, offset, length) in SSA.
                            let idx = vals[index][0];
                            let slow = checked_access(&mut fb, idx, recv[2], None);
                            let base = fb.ins().iadd(recv[0], recv[1]);
                            let addr = fb.ins().iadd(base, idx);
                            let byte = fb.ins().load(
                                types::I8,
                                MemFlagsData::new(),
                                addr,
                                size_of::<BfBufHeader>() as i32,
                            );
                            let done = fb.create_block();
                            fb.ins().jump(done, &[]);
                            fb.switch_to_block(slow);
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                &IrType::Bytes,
                                recv,
                                b_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let fref = get_rt!(rt.bytes_index);
                            fb.ins().call(fref, &[b_ptr, idx]);
                            fb.ins().trap(TrapCode::unwrap_user(1));
                            fb.switch_to_block(done);
                            vec![byte]
                        }
                        IrType::Vec(_) if direct_vec_element(elem_ty) => {
                            let idx = vals[index][0];
                            let len = fb.ins().load(
                                ptr_ty,
                                MemFlagsData::new(),
                                recv[0],
                                std::mem::offset_of!(BfBufHeader, len) as i32,
                            );
                            let slow = checked_access(&mut fb, idx, len, None);
                            let addr = vec_slot(&mut fb, recv[0], idx, elem_ty);
                            let item =
                                load_val_from_mem(&mut fb, elem_ty, addr, 0, type_defs, ptr_ty);
                            let done = fb.create_block();
                            fb.ins().jump(done, &[]);
                            fb.switch_to_block(slow);
                            let slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let out = fb.ins().stack_addr(ptr_ty, slot, 0);
                            let fref = get_rt!(rt.vec_index);
                            let ops = ops_const!(elem_ty);
                            fb.ins().call(fref, &[recv[0], idx, out, ops]);
                            fb.ins().trap(TrapCode::unwrap_user(1));
                            fb.switch_to_block(done);
                            item
                        }
                        IrType::Vec(_) => {
                            let out_slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.vec_index);
                            let e_ops = ops_const!(elem_ty);
                            fb.ins()
                                .call(fref, &[recv[0], vals[index][0], out_ptr, e_ops]);
                            load_val_from_mem(&mut fb, elem_ty, out_ptr, 0, type_defs, ptr_ty)
                        }
                        IrType::Map(k_ty, v_ty) => {
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                k_ty,
                                &vals[index],
                                k_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let out_slot = alloc_slot_for_type(&mut fb, v_ty);
                            let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                            let fref = get_rt!(rt.map_index);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            fb.ins()
                                .call(fref, &[recv[0], k_ptr, out_ptr, k_ops, v_ops]);
                            load_val_from_mem(&mut fb, v_ty, out_ptr, 0, type_defs, ptr_ty)
                        }
                        IrType::Array(arr_elem, len) => {
                            let idx_v = vals[index][0];
                            let len_v = fb.ins().iconst(ptr_ty, *len as i64);
                            let oob = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, idx_v, len_v);
                            let trap_bb = fb.create_block();
                            let ok_bb = fb.create_block();
                            fb.ins().brif(oob, trap_bb, &[], ok_bb, &[]);

                            fb.switch_to_block(trap_bb);
                            let oob_ref = get_rt!(rt.array_oob_trap);
                            fb.ins().call(oob_ref, &[idx_v, len_v]);
                            fb.ins().trap(TrapCode::unwrap_user(1));

                            fb.switch_to_block(ok_bb);
                            if !arr_elem.has_runtime_repr() {
                                Vec::new()
                            } else {
                                let (esz, eal) = mem_layout(arr_elem);
                                let stride = align_up(esz, eal.max(1));
                                let byte_off = fb.ins().imul_imm_s(idx_v, stride as i64);
                                let base_ptr = if recv_ty.is_boxed() {
                                    let (po, _) = recv_ty.boxed_alloc_metrics(type_defs);
                                    fb.ins().iadd_imm_s(recv[0], po as i64)
                                } else {
                                    let slot = alloc_slot_for_type(&mut fb, recv_ty);
                                    let sp = fb.ins().stack_addr(ptr_ty, slot, 0);
                                    store_val_to_mem(
                                        &mut fb, recv_ty, recv, sp, 0, type_defs, ptr_ty,
                                    );
                                    sp
                                };
                                let elem_ptr = fb.ins().iadd(base_ptr, byte_off);
                                let loaded = load_val_from_mem(
                                    &mut fb, arr_elem, elem_ptr, 0, type_defs, ptr_ty,
                                );
                                if arr_elem.is_rc() {
                                    emit_dup_value(
                                        &mut fb,
                                        arr_elem,
                                        &loaded,
                                        type_defs,
                                        &mut |fb_inner, id| {
                                            *rt_refs.entry(id).or_insert_with(|| {
                                                module.declare_func_in_func(id, fb_inner.func)
                                            })
                                        },
                                        rt,
                                        type_ops,
                                        ptr_ty,
                                    );
                                }
                                loaded
                            }
                        }
                        _ => unreachable!("IndexRead on non-indexable type {recv_ty}"),
                    };
                    vals.insert(*dst, res);
                }
                IrInst::IndexWrite {
                    new_recv,
                    receiver,
                    recv_ty,
                    index,
                    val,
                    ..
                } => {
                    let recv = &vals[receiver];
                    let upd = match recv_ty {
                        IrType::Bytes => {
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                &IrType::Bytes,
                                recv,
                                b_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let fref = get_rt!(rt.bytes_set);
                            fb.ins()
                                .call(fref, &[b_ptr, vals[index][0], vals[val][0]]);
                            load_val_from_mem(&mut fb, &IrType::Bytes, b_ptr, 0, type_defs, ptr_ty)
                        }
                        IrType::Vec(elem_ty) => {
                            let done = if direct_vec_element(elem_ty) {
                                let idx = vals[index][0];
                                let len = fb.ins().load(
                                    ptr_ty,
                                    MemFlagsData::new(),
                                    recv[0],
                                    std::mem::offset_of!(BfBufHeader, len) as i32,
                                );
                                // Shared and sidecar headers require the runtime CoW path.
                                let hdr =
                                    fb.ins()
                                        .atomic_load(types::I64, MemFlagsData::new(), recv[0]);
                                let one = fb.ins().icmp_imm_s(IntCC::Equal, hdr, 1);
                                let slow = checked_access(&mut fb, idx, len, Some(one));
                                let addr = vec_slot(&mut fb, recv[0], idx, elem_ty);
                                store_val_to_mem(
                                    &mut fb, elem_ty, &vals[val], addr, 0, type_defs, ptr_ty,
                                );
                                let done = fb.create_block();
                                fb.append_block_param(done, ptr_ty);
                                fb.ins().jump(done, &[recv[0].into()]);
                                fb.switch_to_block(slow);
                                Some(done)
                            } else {
                                None
                            };
                            let item_slot = alloc_slot_for_type(&mut fb, elem_ty);
                            let item_ptr = fb.ins().stack_addr(ptr_ty, item_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                elem_ty,
                                &vals[val],
                                item_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let fref = get_rt!(rt.vec_set);
                            let e_ops = ops_const!(elem_ty);
                            let call = fb
                                .ins()
                                .call(fref, &[recv[0], vals[index][0], item_ptr, e_ops]);
                            let updated = fb.inst_results(call)[0];
                            if let Some(done) = done {
                                fb.ins().jump(done, &[updated.into()]);
                                fb.switch_to_block(done);
                                fb.block_params(done).to_vec()
                            } else {
                                vec![updated]
                            }
                        }
                        IrType::Map(k_ty, v_ty) => {
                            let k_slot = alloc_slot_for_type(&mut fb, k_ty);
                            let k_ptr = fb.ins().stack_addr(ptr_ty, k_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                k_ty,
                                &vals[index],
                                k_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let v_slot = alloc_slot_for_type(&mut fb, v_ty);
                            let v_ptr = fb.ins().stack_addr(ptr_ty, v_slot, 0);
                            store_val_to_mem(
                                &mut fb,
                                v_ty,
                                &vals[val],
                                v_ptr,
                                0,
                                type_defs,
                                ptr_ty,
                            );
                            let fref = get_rt!(rt.map_insert);
                            let k_ops = ops_const!(k_ty);
                            let v_ops = ops_const!(v_ty);
                            let call =
                                fb.ins().call(fref, &[recv[0], k_ptr, v_ptr, k_ops, v_ops]);
                            vec![fb.inst_results(call)[0]]
                        }
                        IrType::Array(elem_ty, len) => {
                            let idx_v = vals[index][0];
                            if recv_ty.is_boxed() {
                                let v_slot = alloc_slot_for_type(&mut fb, elem_ty);
                                let v_ptr = fb.ins().stack_addr(ptr_ty, v_slot, 0);
                                store_val_to_mem(
                                    &mut fb,
                                    elem_ty,
                                    &vals[val],
                                    v_ptr,
                                    0,
                                    type_defs,
                                    ptr_ty,
                                );
                                let fref = get_rt!(rt.boxed_array_cow_write);
                                let a_ops = ops_const!(recv_ty);
                                let call =
                                    fb.ins().call(fref, &[recv[0], idx_v, v_ptr, a_ops]);
                                vec![fb.inst_results(call)[0]]
                            } else {
                                let len_v = fb.ins().iconst(ptr_ty, *len as i64);
                                let oob =
                                    fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, idx_v, len_v);
                                let trap_bb = fb.create_block();
                                let ok_bb = fb.create_block();
                                fb.ins().brif(oob, trap_bb, &[], ok_bb, &[]);

                                fb.switch_to_block(trap_bb);
                                let oob_ref = get_rt!(rt.array_oob_trap);
                                fb.ins().call(oob_ref, &[idx_v, len_v]);
                                fb.ins().trap(TrapCode::unwrap_user(1));

                                fb.switch_to_block(ok_bb);
                                if !elem_ty.has_runtime_repr() {
                                    Vec::new()
                                } else {
                                    let (esz, eal) = mem_layout(elem_ty);
                                    let stride = align_up(esz, eal.max(1));
                                    let slot = alloc_slot_for_type(&mut fb, recv_ty);
                                    let sp = fb.ins().stack_addr(ptr_ty, slot, 0);
                                    store_val_to_mem(
                                        &mut fb, recv_ty, recv, sp, 0, type_defs, ptr_ty,
                                    );
                                    let byte_off = fb.ins().imul_imm_s(idx_v, stride as i64);
                                    let elem_ptr = fb.ins().iadd(sp, byte_off);
                                    if elem_ty.is_rc() {
                                        let drop_f = get_rt!(rt.ops_drop);
                                        let e_ops = ops_const!(elem_ty);
                                        fb.ins().call(drop_f, &[elem_ptr, e_ops]);
                                    }
                                    store_val_to_mem(
                                        &mut fb,
                                        elem_ty,
                                        &vals[val],
                                        elem_ptr,
                                        0,
                                        type_defs,
                                        ptr_ty,
                                    );
                                    load_val_from_mem(&mut fb, recv_ty, sp, 0, type_defs, ptr_ty)
                                }
                            }
                        }
                        _ => unreachable!("IndexWrite on non-indexable type {recv_ty}"),
                    };
                    vals.insert(*new_recv, upd);
                }

                // -------------------------------------------------------------
                // `std::testing` & RC Telemetry
                // -------------------------------------------------------------
                IrInst::TestingAssert { dst, cond, msg } => {
                    // Testing result variant is `[#Fail(Str) | #Ok(Unit)]` -> Fail = 0, Ok = 1.
                    let pass_bb = fb.create_block();
                    let fail_bb = fb.create_block();
                    let merge_bb = fb.create_block();
                    let tag_p = fb.append_block_param(merge_bb, types::I8);
                    let pay_p = fb.append_block_param(merge_bb, types::I64);
                    fb.ins().brif(vals[cond][0], pass_bb, &[], fail_bb, &[]);

                    fb.switch_to_block(pass_bb);
                    let ok_t = fb.ins().iconst(types::I8, 1);
                    let z = fb.ins().iconst(types::I64, 0);
                    fb.ins().jump(merge_bb, &[ok_t.into(), z.into()]);

                    fb.switch_to_block(fail_bb);
                    let fail_t = fb.ins().iconst(types::I8, 0);
                    let msg_v = if let Some(m) = msg {
                        let s = vals[m][0];
                        let dup_ref = get_rt!(rt.rc_dup);
                        emit_rc_dup_ptr(&mut fb, s, dup_ref);
                        s
                    } else {
                        let gv = *assert_fail_gv.get_or_insert_with(|| {
                            module.declare_data_in_func(default_assert_fail_data, fb.func)
                        });
                        fb.ins().symbol_value(ptr_ty, gv)
                    };
                    fb.ins().jump(merge_bb, &[fail_t.into(), msg_v.into()]);

                    fb.switch_to_block(merge_bb);
                    vals.insert(*dst, vec![tag_p, pay_p]);
                }
                IrInst::TestingAssertEq {
                    dst,
                    actual,
                    expected,
                    op_ty,
                    negate,
                } => {
                    let a_slot = alloc_slot_for_type(&mut fb, op_ty);
                    let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                    store_val_to_mem(&mut fb, op_ty, &vals[actual], a_ptr, 0, type_defs, ptr_ty);
                    let b_slot = alloc_slot_for_type(&mut fb, op_ty);
                    let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                    store_val_to_mem(&mut fb, op_ty, &vals[expected], b_ptr, 0, type_defs, ptr_ty);
                    let ops_p = ops_const!(op_ty);
                    let eq_f = get_rt!(rt.ops_eq);
                    let eq_c = fb.ins().call(eq_f, &[a_ptr, b_ptr, ops_p]);
                    let eq = fb.inst_results(eq_c)[0];
                    let passed = if *negate {
                        let one = fb.ins().iconst(types::I8, 1);
                        fb.ins().bxor(eq, one)
                    } else {
                        eq
                    };

                    let pass_bb = fb.create_block();
                    let fail_bb = fb.create_block();
                    let merge_bb = fb.create_block();
                    let tag_p = fb.append_block_param(merge_bb, types::I8);
                    let pay_p = fb.append_block_param(merge_bb, types::I64);
                    fb.ins().brif(passed, pass_bb, &[], fail_bb, &[]);

                    fb.switch_to_block(pass_bb);
                    let ok_t = fb.ins().iconst(types::I8, 1);
                    let z = fb.ins().iconst(types::I64, 0);
                    fb.ins().jump(merge_bb, &[ok_t.into(), z.into()]);

                    fb.switch_to_block(fail_bb);
                    let fail_t = fb.ins().iconst(types::I8, 0);
                    let msg_f = if *negate {
                        get_rt!(rt.testing_assert_ne_fail_msg)
                    } else {
                        get_rt!(rt.testing_assert_eq_fail_msg)
                    };
                    let msg_c = fb.ins().call(msg_f, &[a_ptr, b_ptr, ops_p]);
                    let msg_v = fb.inst_results(msg_c)[0];
                    fb.ins().jump(merge_bb, &[fail_t.into(), msg_v.into()]);

                    fb.switch_to_block(merge_bb);
                    vals.insert(*dst, vec![tag_p, pay_p]);
                }
                IrInst::TestingFail { dst, msg } => {
                    let fail_t = fb.ins().iconst(types::I8, 0);
                    vals.insert(*dst, vec![fail_t, vals[msg][0]]);
                }
                IrInst::TestingExpectExit {
                    dst,
                    expected_code,
                    thunk_id,
                } => {
                    let (_o, out_msg) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                    let tid = fb.ins().iconst(types::I32, *thunk_id as i64);
                    let fref = get_rt!(rt.testing_expect_exit);
                    let call = fb
                        .ins()
                        .call(fref, &[vals[expected_code][0], tid, out_msg]);
                    let ok = fb.inst_results(call)[0];
                    let msg = fb.ins().load(types::I64, MemFlagsData::new(), out_msg, 0);
                    // `ok == 1` -> tag 1 (#Ok), `ok == 0` -> tag 0 (#Fail).
                    vals.insert(*dst, vec![ok, msg]);
                }
                IrInst::RcRawSnapshot { dst } => {
                    let slot = alloc_slot_for_type(&mut fb, &IrType::RcRawSnapshot);
                    let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                    let fref = get_rt!(rt.rc_raw_snapshot);
                    fb.ins().call(fref, &[addr]);
                    let loaded = load_val_from_mem(&mut fb, &IrType::RcRawSnapshot, addr, 0, type_defs, ptr_ty);
                    vals.insert(*dst, loaded);
                }
                IrInst::RcStatsDiff { dst, before, after } => {
                    let b_slot = alloc_slot_for_type(&mut fb, &IrType::RcRawSnapshot);
                    let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                    store_val_to_mem(&mut fb, &IrType::RcRawSnapshot, &vals[before], b_ptr, 0, type_defs, ptr_ty);
                    let a_slot = alloc_slot_for_type(&mut fb, &IrType::RcRawSnapshot);
                    let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                    store_val_to_mem(&mut fb, &IrType::RcRawSnapshot, &vals[after], a_ptr, 0, type_defs, ptr_ty);
                    let out_slot = alloc_slot_for_type(&mut fb, &IrType::RcStats);
                    let out_ptr = fb.ins().stack_addr(ptr_ty, out_slot, 0);
                    let fref = get_rt!(rt.rc_stats_diff);
                    fb.ins().call(fref, &[b_ptr, a_ptr, out_ptr]);
                    let loaded = load_val_from_mem(&mut fb, &IrType::RcStats, out_ptr, 0, type_defs, ptr_ty);
                    vals.insert(*dst, loaded);
                }
                IrInst::TestingCheckNoLeaks { dst, stats } => {
                    let s_slot = alloc_slot_for_type(&mut fb, &IrType::RcStats);
                    let s_ptr = fb.ins().stack_addr(ptr_ty, s_slot, 0);
                    store_val_to_mem(&mut fb, &IrType::RcStats, &vals[stats], s_ptr, 0, type_defs, ptr_ty);
                    let (_o, out_msg) = alloc_zeroed_slot(&mut fb, 8, 8, ptr_ty);
                    let fref = get_rt!(rt.testing_check_no_leaks);
                    let call = fb.ins().call(fref, &[s_ptr, out_msg]);
                    let ok = fb.inst_results(call)[0];
                    let msg = fb.ins().load(types::I64, MemFlagsData::new(), out_msg, 0);
                    vals.insert(*dst, vec![ok, msg]);
                }

                // -------------------------------------------------------------
                // Arithmetic, Comparisons, Casts, Calls & Intrinsics
                // -------------------------------------------------------------
                IrInst::Unary {
                    dst,
                    op,
                    ty,
                    operand,
                    checked,
                } => {
                    let v = vals[operand][0];
                    let res = match op {
                        IrUnaryOp::Not => {
                            let one = fb.ins().iconst(types::I8, 1);
                            fb.ins().bxor(v, one)
                        }
                        IrUnaryOp::Neg => match ty {
                            IrType::Float(_) => fb.ins().fneg(v),
                            IrType::Int(IntKind::I128) => {
                                let (lo, hi) = fb.ins().isplit(v);
                                let zero = fb.ins().iconst(types::I64, 0);
                                let fref = get_rt!(rt.int128_binop);
                                emit_i128_binop_call(
                                    &mut fb, fref, 1, 1, *checked, zero, zero, lo, hi, ptr_ty,
                                )
                            }
                            IrType::Int(k) => {
                                if *checked {
                                    let min_val = emit_int_const(&mut fb, *k, k.min_signed() as u128);
                                    let is_min = fb.ins().icmp(IntCC::Equal, v, min_val);
                                    let ov_ref = get_rt!(rt.trap_overflow);
                                    emit_trap_if(&mut fb, is_min, ov_ref);
                                }
                                fb.ins().ineg(v)
                            }
                            _ => unreachable!(),
                        },
                    };
                    vals.insert(*dst, vec![res]);
                }
                IrInst::Binary {
                    dst,
                    op,
                    ty,
                    lhs,
                    rhs,
                    checked,
                } => {
                    let a = vals[lhs][0];
                    let b = vals[rhs][0];
                    let res = match ty {
                        IrType::Float(_) => match op {
                            IrBinOp::Add => fb.ins().fadd(a, b),
                            IrBinOp::Sub => fb.ins().fsub(a, b),
                            IrBinOp::Mul => fb.ins().fmul(a, b),
                            IrBinOp::Div => fb.ins().fdiv(a, b),
                            IrBinOp::Rem => {
                                let q = fb.ins().fdiv(a, b);
                                let t = fb.ins().trunc(q);
                                let prod = fb.ins().fmul(t, b);
                                fb.ins().fsub(a, prod)
                            }
                        },
                        IrType::Int(k @ (IntKind::I128 | IntKind::U128)) => {
                            let (a_lo, a_hi) = fb.ins().isplit(a);
                            let (b_lo, b_hi) = fb.ins().isplit(b);
                            let op_code = match op {
                                IrBinOp::Add => 0,
                                IrBinOp::Sub => 1,
                                IrBinOp::Mul => 2,
                                IrBinOp::Div => 3,
                                IrBinOp::Rem => 4,
                            };
                            let fref = get_rt!(rt.int128_binop);
                            emit_i128_binop_call(
                                &mut fb,
                                fref,
                                op_code,
                                if k.is_signed() { 1 } else { 0 },
                                *checked,
                                a_lo,
                                a_hi,
                                b_lo,
                                b_hi,
                                ptr_ty,
                            )
                        }
                        IrType::Int(k) => {
                            let trap_ov = if *checked
                                || (matches!(op, IrBinOp::Div | IrBinOp::Rem) && k.is_signed())
                            {
                                Some(get_rt!(rt.trap_overflow))
                            } else {
                                None
                            };
                            let trap_div = if matches!(op, IrBinOp::Div | IrBinOp::Rem) {
                                Some(get_rt!(rt.trap_div_zero))
                            } else {
                                None
                            };
                            emit_int_binop(&mut fb, *k, *op, a, b, *checked, trap_ov, trap_div)
                        }
                        _ => unreachable!(),
                    };
                    vals.insert(*dst, vec![res]);
                }
                IrInst::Cmp {
                    dst,
                    op,
                    ty,
                    lhs,
                    rhs,
                } => {
                    let res = match ty {
                        IrType::Float(_) => {
                            let cc = match op {
                                IrCmpOp::Eq => FloatCC::Equal,
                                IrCmpOp::Ne => FloatCC::NotEqual,
                                IrCmpOp::Lt => FloatCC::LessThan,
                                IrCmpOp::Le => FloatCC::LessThanOrEqual,
                                IrCmpOp::Gt => FloatCC::GreaterThan,
                                IrCmpOp::Ge => FloatCC::GreaterThanOrEqual,
                            };
                            fb.ins().fcmp(cc, vals[lhs][0], vals[rhs][0])
                        }
                        IrType::Int(k) => {
                            let cc = match (op, k.is_signed()) {
                                (IrCmpOp::Eq, _) => IntCC::Equal,
                                (IrCmpOp::Ne, _) => IntCC::NotEqual,
                                (IrCmpOp::Lt, true) => IntCC::SignedLessThan,
                                (IrCmpOp::Le, true) => IntCC::SignedLessThanOrEqual,
                                (IrCmpOp::Gt, true) => IntCC::SignedGreaterThan,
                                (IrCmpOp::Ge, true) => IntCC::SignedGreaterThanOrEqual,
                                (IrCmpOp::Lt, false) => IntCC::UnsignedLessThan,
                                (IrCmpOp::Le, false) => IntCC::UnsignedLessThanOrEqual,
                                (IrCmpOp::Gt, false) => IntCC::UnsignedGreaterThan,
                                (IrCmpOp::Ge, false) => IntCC::UnsignedGreaterThanOrEqual,
                            };
                            fb.ins().icmp(cc, vals[lhs][0], vals[rhs][0])
                        }
                        IrType::Bool | IrType::Char => {
                            let cc = match op {
                                IrCmpOp::Eq => IntCC::Equal,
                                IrCmpOp::Ne => IntCC::NotEqual,
                                IrCmpOp::Lt => IntCC::UnsignedLessThan,
                                IrCmpOp::Le => IntCC::UnsignedLessThanOrEqual,
                                IrCmpOp::Gt => IntCC::UnsignedGreaterThan,
                                IrCmpOp::Ge => IntCC::UnsignedGreaterThanOrEqual,
                            };
                            fb.ins().icmp(cc, vals[lhs][0], vals[rhs][0])
                        }
                        IrType::Str => match op {
                            IrCmpOp::Eq => {
                                let fref = get_rt!(rt.str_eq);
                                let c = fb.ins().call(fref, &[vals[lhs][0], vals[rhs][0]]);
                                fb.inst_results(c)[0]
                            }
                            IrCmpOp::Ne => {
                                let fref = get_rt!(rt.str_eq);
                                let c = fb.ins().call(fref, &[vals[lhs][0], vals[rhs][0]]);
                                let eq = fb.inst_results(c)[0];
                                let one = fb.ins().iconst(types::I8, 1);
                                fb.ins().bxor(eq, one)
                            }
                            _ => {
                                let fref = get_rt!(rt.str_cmp);
                                let c = fb.ins().call(fref, &[vals[lhs][0], vals[rhs][0]]);
                                let ord = fb.inst_results(c)[0];
                                let cc = match op {
                                    IrCmpOp::Lt => IntCC::SignedLessThan,
                                    IrCmpOp::Le => IntCC::SignedLessThanOrEqual,
                                    IrCmpOp::Gt => IntCC::SignedGreaterThan,
                                    IrCmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
                                    _ => unreachable!(),
                                };
                                fb.ins().icmp_imm_s(cc, ord, 0)
                            }
                        },
                        IrType::Unit => {
                            let v = matches!(op, IrCmpOp::Eq | IrCmpOp::Le | IrCmpOp::Ge);
                            fb.ins().iconst(types::I8, if v { 1 } else { 0 })
                        }
                        IrType::Bytes => {
                            let a_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, &vals[lhs], a_ptr, 0, type_defs, ptr_ty);
                            let b_slot = alloc_slot_for_type(&mut fb, &IrType::Bytes);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, &IrType::Bytes, &vals[rhs], b_ptr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.bytes_eq);
                            let c = fb.ins().call(fref, &[a_ptr, b_ptr]);
                            let eq = fb.inst_results(c)[0];
                            if matches!(op, IrCmpOp::Ne) {
                                let one = fb.ins().iconst(types::I8, 1);
                                fb.ins().bxor(eq, one)
                            } else {
                                eq
                            }
                        }
                        _ => {
                            let a_slot = alloc_slot_for_type(&mut fb, ty);
                            let a_ptr = fb.ins().stack_addr(ptr_ty, a_slot, 0);
                            store_val_to_mem(&mut fb, ty, &vals[lhs], a_ptr, 0, type_defs, ptr_ty);
                            let b_slot = alloc_slot_for_type(&mut fb, ty);
                            let b_ptr = fb.ins().stack_addr(ptr_ty, b_slot, 0);
                            store_val_to_mem(&mut fb, ty, &vals[rhs], b_ptr, 0, type_defs, ptr_ty);
                            let fref = get_rt!(rt.ops_eq);
                            let ops_p = ops_const!(ty);
                            let c = fb.ins().call(fref, &[a_ptr, b_ptr, ops_p]);
                            let eq = fb.inst_results(c)[0];
                            if matches!(op, IrCmpOp::Ne) {
                                let one = fb.ins().iconst(types::I8, 1);
                                fb.ins().bxor(eq, one)
                            } else {
                                eq
                            }
                        }
                    };
                    vals.insert(*dst, vec![res]);
                }
                IrInst::Widen {
                    dst,
                    from_ty,
                    to_ty,
                    val,
                } => {
                    let v = vals[val][0];
                    vals.insert(*dst, vec![emit_widen(&mut fb, from_ty, to_ty, v)]);
                }
                IrInst::TruncCast {
                    dst,
                    from_ty,
                    to_ty,
                    val,
                } => {
                    let v = vals[val][0];
                    let f64_to_i128 = match (from_ty, to_ty) {
                        (IrType::Float(_), IrType::Int(IntKind::I128 | IntKind::U128)) => {
                            Some(get_rt!(rt.f64_to_int128))
                        }
                        _ => None,
                    };
                    let i128_to_f64 = match (from_ty, to_ty) {
                        (
                            IrType::Int(IntKind::I128 | IntKind::U128),
                            IrType::Float(FloatKind::F64),
                        ) => Some(get_rt!(rt.int128_to_f64)),
                        _ => None,
                    };
                    let i128_to_f32 = match (from_ty, to_ty) {
                        (
                            IrType::Int(IntKind::I128 | IntKind::U128),
                            IrType::Float(FloatKind::F32),
                        ) => Some(get_rt!(rt.int128_to_f32)),
                        _ => None,
                    };
                    let r = emit_trunc_cast(
                        &mut fb,
                        from_ty,
                        to_ty,
                        v,
                        f64_to_i128,
                        i128_to_f64,
                        i128_to_f32,
                        ptr_ty,
                    );
                    vals.insert(*dst, vec![r]);
                }
                IrInst::TryCast {
                    dst,
                    from_ty,
                    to_ty,
                    val,
                } => {
                    let v = vals[val][0];
                    let ti = if matches!(from_ty, IrType::Int(_)) {
                        Some(get_rt!(rt.try_int_to_int))
                    } else {
                        None
                    };
                    let tf = if matches!(from_ty, IrType::Float(_)) {
                        Some(get_rt!(rt.try_f64_to_int))
                    } else {
                        None
                    };
                    let r = emit_try_cast(&mut fb, from_ty, to_ty, v, ti, tf, ptr_ty);
                    vals.insert(*dst, r);
                }
                IrInst::CheckedIsOk { dst, val } => {
                    vals.insert(*dst, vec![vals[val][0]]);
                }
                IrInst::CheckedUnwrap { dst, val, .. } => {
                    vals.insert(*dst, vals[val][1..].to_vec());
                }
                IrInst::Call {
                    dst,
                    mut_outs,
                    callee_idx,
                    args,
                    ret_ty,
                    ..
                } => {
                    let callee_ref = *fn_refs
                        .entry(*callee_idx)
                        .or_insert_with(|| module.declare_func_in_func(fn_ids[*callee_idx], fb.func));
                    let mut clif_args = Vec::new();
                    for a in args {
                        clif_args.extend_from_slice(&vals[a]);
                    }
                    let call = fb.ins().call(callee_ref, &clif_args);
                    let results = fb.inst_results(call).to_vec();
                    let ret_cnt = clif_types(ret_ty, type_defs, ptr_ty).len();
                    vals.insert(*dst, results[..ret_cnt].to_vec());
                    let mut cursor = ret_cnt;
                    for (out_id, out_ty) in mut_outs {
                        let cnt = clif_types(out_ty, type_defs, ptr_ty).len();
                        vals.insert(*out_id, results[cursor..cursor + cnt].to_vec());
                        cursor += cnt;
                    }
                }
                IrInst::CallIntrinsic {
                    dst,
                    intrinsic,
                    args,
                    arg_tys,
                    ..
                } => {
                    let lowered = match intrinsic {
                        Intrinsic::IoPrintln | Intrinsic::IoEprintln => {
                            let is_err = fb.ins().iconst(
                                types::I8,
                                if matches!(intrinsic, Intrinsic::IoEprintln) {
                                    1
                                } else {
                                    0
                                },
                            );
                            let arg_ty = &arg_tys[0];
                            let arg_vals = &vals[&args[0]];
                            match arg_ty {
                                IrType::Str => {
                                    let fref = get_rt!(rt.print_bf_str);
                                    fb.ins().call(fref, &[is_err, arg_vals[0]]);
                                }
                                IrType::Int(IntKind::I128) => {
                                    let (lo, hi) = fb.ins().isplit(arg_vals[0]);
                                    let fref = get_rt!(rt.print_i128);
                                    fb.ins().call(fref, &[is_err, lo, hi]);
                                }
                                IrType::Int(IntKind::U128) => {
                                    let (lo, hi) = fb.ins().isplit(arg_vals[0]);
                                    let fref = get_rt!(rt.print_u128);
                                    fb.ins().call(fref, &[is_err, lo, hi]);
                                }
                                IrType::Int(k) if k.is_signed() => {
                                    let ext = if k.bit_width() < 64 {
                                        fb.ins().sextend(types::I64, arg_vals[0])
                                    } else {
                                        arg_vals[0]
                                    };
                                    let fref = get_rt!(rt.print_i64);
                                    fb.ins().call(fref, &[is_err, ext]);
                                }
                                IrType::Int(k) => {
                                    let ext = if k.bit_width() < 64 {
                                        fb.ins().uextend(types::I64, arg_vals[0])
                                    } else {
                                        arg_vals[0]
                                    };
                                    let fref = get_rt!(rt.print_u64);
                                    fb.ins().call(fref, &[is_err, ext]);
                                }
                                IrType::Float(FloatKind::F32) => {
                                    let fref = get_rt!(rt.print_f32);
                                    fb.ins().call(fref, &[is_err, arg_vals[0]]);
                                }
                                IrType::Float(FloatKind::F64) => {
                                    let fref = get_rt!(rt.print_f64);
                                    fb.ins().call(fref, &[is_err, arg_vals[0]]);
                                }
                                IrType::Bool => {
                                    let fref = get_rt!(rt.print_bool);
                                    fb.ins().call(fref, &[is_err, arg_vals[0]]);
                                }
                                IrType::Char => {
                                    let fref = get_rt!(rt.print_char);
                                    fb.ins().call(fref, &[is_err, arg_vals[0]]);
                                }
                                IrType::Unit => {
                                    let fref = get_rt!(rt.print_unit);
                                    fb.ins().call(fref, &[is_err]);
                                }
                                other => {
                                    // Universal printing via `TypeOps::to_str` + `print_bf_str` + `str_drop`.
                                    let slot = alloc_slot_for_type(&mut fb, other);
                                    let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
                                    store_val_to_mem(&mut fb, other, arg_vals, addr, 0, type_defs, ptr_ty);
                                    let ops_p = ops_const!(other);
                                    let to_str_f = get_rt!(rt.ops_to_str);
                                    let c = fb.ins().call(to_str_f, &[addr, ops_p]);
                                    let tmp_str = fb.inst_results(c)[0];
                                    let print_f = get_rt!(rt.print_bf_str);
                                    fb.ins().call(print_f, &[is_err, tmp_str]);
                                    let drop_f = get_rt!(rt.str_drop);
                                    fb.ins().call(drop_f, &[tmp_str]);
                                }
                            }
                            Vec::new()
                        }
                        Intrinsic::IoExit => {
                            let code = vals[&args[0]][0];
                            let fref = get_rt!(rt.io_exit);
                            fb.ins().call(fref, &[code]);
                            Vec::new()
                        }
                        Intrinsic::Panic => {
                            let fref = get_rt!(rt.panic_bf_str);
                            fb.ins().call(fref, &[vals[&args[0]][0]]);
                            Vec::new()
                        }
                        Intrinsic::BitAnd => {
                            vec![fb.ins().band(vals[&args[0]][0], vals[&args[1]][0])]
                        }
                        Intrinsic::BitOr => {
                            vec![fb.ins().bor(vals[&args[0]][0], vals[&args[1]][0])]
                        }
                        Intrinsic::BitXor => {
                            vec![fb.ins().bxor(vals[&args[0]][0], vals[&args[1]][0])]
                        }
                        Intrinsic::BitNot => {
                            vec![fb.ins().bnot(vals[&args[0]][0])]
                        }
                        Intrinsic::Shl => {
                            vec![fb.ins().ishl(vals[&args[0]][0], vals[&args[1]][0])]
                        }
                        Intrinsic::Shr => {
                            let a = vals[&args[0]][0];
                            let b = vals[&args[1]][0];
                            let signed = matches!(arg_tys[0], IrType::Int(k) if k.is_signed());
                            let r = if signed {
                                fb.ins().sshr(a, b)
                            } else {
                                fb.ins().ushr(a, b)
                            };
                            vec![r]
                        }
                    };
                    vals.insert(*dst, lowered);
                }
            }
        }

        // Emit Cranelift terminator.
        match &bb.terminator {
            IrTerminator::Jump { target, args } => {
                let mut cargs = Vec::new();
                for a in args {
                    cargs.extend_from_slice(&vals[a]);
                }
                let bargs: Vec<_> = cargs.into_iter().map(Into::into).collect();
                fb.ins().jump(block_map[target], &bargs);
            }
            IrTerminator::BrIf {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                let c = vals[cond][0];
                let mut targs = Vec::new();
                for a in then_args {
                    targs.extend_from_slice(&vals[a]);
                }
                let mut eargs = Vec::new();
                for a in else_args {
                    eargs.extend_from_slice(&vals[a]);
                }
                let tbargs: Vec<_> = targs.into_iter().map(Into::into).collect();
                let ebargs: Vec<_> = eargs.into_iter().map(Into::into).collect();
                fb.ins()
                    .brif(c, block_map[then_bb], &tbargs, block_map[else_bb], &ebargs);
            }
            IrTerminator::Return { val, mut_outs } => {
                let mut rvals = Vec::new();
                if let Some(v) = val {
                    rvals.extend_from_slice(&vals[v]);
                }
                for m in mut_outs {
                    rvals.extend_from_slice(&vals[m]);
                }
                fb.ins().return_(&rvals);
            }
            IrTerminator::Unreachable => {
                fb.ins().trap(TrapCode::unwrap_user(2));
            }
        }
    }

    fb.seal_all_blocks();
    fb.finalize(frontend_config);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_dup_value<F>(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    v: &[Value],
    type_defs: &[IrTypeDef],
    get_rt_fn: &mut F,
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
) where
    F: FnMut(&mut FunctionBuilder, FuncId) -> FuncRef,
{
    if !ty.is_rc() {
        return;
    }
    if ty.is_boxed() {
        let dup_ref = get_rt_fn(fb, rt.rc_dup);
        emit_rc_dup_ptr(fb, v[0], dup_ref);
        return;
    }
    match ty {
        IrType::Str | IrType::Bytes | IrType::Vec(_) | IrType::Map(_, _) | IrType::RawVal(_) => {
            let dup_ref = get_rt_fn(fb, rt.rc_dup);
            emit_rc_dup_ptr(fb, v[0], dup_ref);
        }
        IrType::Fn { .. } => {
            let dup_ref = get_rt_fn(fb, rt.rc_dup);
            emit_rc_dup_ptr(fb, v[1], dup_ref);
        }
        IrType::Nullable(inner) if inner.uses_null_niche() => {
            emit_dup_value(fb, inner, v, type_defs, get_rt_fn, rt, type_ops, ptr_ty);
        }
        _ => {
            let slot = alloc_slot_for_type(fb, ty);
            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
            store_val_to_mem(fb, ty, v, addr, 0, type_defs, ptr_ty);
            let fref = get_rt_fn(fb, rt.ops_dup);
            let ops_ptr = type_ops.value(fb, ty, type_defs);
            fb.ins().call(fref, &[addr, ops_ptr]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_drop_value<F>(
    fb: &mut FunctionBuilder,
    ty: &IrType,
    v: &[Value],
    type_defs: &[IrTypeDef],
    get_rt_fn: &mut F,
    rt: RuntimeFuncs,
    type_ops: &mut Descriptors,
    ptr_ty: Type,
) where
    F: FnMut(&mut FunctionBuilder, FuncId) -> FuncRef,
{
    if !ty.is_rc() {
        return;
    }
    if ty.is_boxed() {
        let fref = get_rt_fn(fb, rt.box_drop);
        let ops_ptr = type_ops.value(fb, ty, type_defs);
        fb.ins().call(fref, &[v[0], ops_ptr]);
        return;
    }
    match ty {
        IrType::Str | IrType::Bytes => {
            let fref = get_rt_fn(fb, rt.str_drop);
            fb.ins().call(fref, &[v[0]]);
        }
        IrType::Vec(elem) => {
            let fref = get_rt_fn(fb, rt.vec_drop);
            let e_ops = type_ops.value(fb, elem, type_defs);
            fb.ins().call(fref, &[v[0], e_ops]);
        }
        IrType::Map(k, val_ty) => {
            let fref = get_rt_fn(fb, rt.map_drop);
            let k_ops = type_ops.value(fb, k, type_defs);
            let v_ops = type_ops.value(fb, val_ty, type_defs);
            fb.ins().call(fref, &[v[0], k_ops, v_ops]);
        }
        IrType::RawVal(elem) => {
            let fref = get_rt_fn(fb, rt.rawval_drop);
            let e_ops = type_ops.value(fb, elem, type_defs);
            fb.ins().call(fref, &[v[0], e_ops]);
        }
        IrType::Fn { .. } => {
            let fref = get_rt_fn(fb, rt.closure_drop);
            fb.ins().call(fref, &[v[1]]);
        }
        IrType::Nullable(inner) if inner.uses_null_niche() => {
            // Every `bf_rt_*_drop` and `bf_rt_box_drop` treats `0x0` null pointers as a safe no-op.
            emit_drop_value(fb, inner, v, type_defs, get_rt_fn, rt, type_ops, ptr_ty);
        }
        _ => {
            let slot = alloc_slot_for_type(fb, ty);
            let addr = fb.ins().stack_addr(ptr_ty, slot, 0);
            store_val_to_mem(fb, ty, v, addr, 0, type_defs, ptr_ty);
            let fref = get_rt_fn(fb, rt.ops_drop);
            let ops_ptr = type_ops.value(fb, ty, type_defs);
            fb.ins().call(fref, &[addr, ops_ptr]);
        }
    }
}

fn emit_int_const(fb: &mut FunctionBuilder, k: IntKind, raw: u128) -> Value {
    match k {
        IntKind::I128 | IntKind::U128 => {
            let lo = fb.ins().iconst(types::I64, raw as u64 as i64);
            let hi = fb.ins().iconst(types::I64, (raw >> 64) as u64 as i64);
            fb.ins().iconcat(lo, hi)
        }
        _ => fb.ins().iconst(int_clif_type(k), raw as i64),
    }
}

fn emit_trap_if(fb: &mut FunctionBuilder, cond: Value, trap_fn: FuncRef) {
    let trap_bb = fb.create_block();
    let cont_bb = fb.create_block();
    fb.ins().brif(cond, trap_bb, &[], cont_bb, &[]);

    fb.switch_to_block(trap_bb);
    fb.ins().call(trap_fn, &[]);
    fb.ins().trap(TrapCode::unwrap_user(1));

    fb.switch_to_block(cont_bb);
}

#[allow(clippy::too_many_arguments)]
fn emit_int_binop(
    fb: &mut FunctionBuilder,
    k: IntKind,
    op: IrBinOp,
    a: Value,
    b: Value,
    checked: bool,
    trap_ov: Option<FuncRef>,
    trap_div: Option<FuncRef>,
) -> Value {
    let signed = k.is_signed();
    match op {
        IrBinOp::Add => {
            if checked {
                let (res, ov) = if signed {
                    fb.ins().sadd_overflow(a, b)
                } else {
                    fb.ins().uadd_overflow(a, b)
                };
                emit_trap_if(fb, ov, trap_ov.unwrap());
                res
            } else {
                fb.ins().iadd(a, b)
            }
        }
        IrBinOp::Sub => {
            if checked {
                let (res, ov) = if signed {
                    fb.ins().ssub_overflow(a, b)
                } else {
                    fb.ins().usub_overflow(a, b)
                };
                emit_trap_if(fb, ov, trap_ov.unwrap());
                res
            } else {
                fb.ins().isub(a, b)
            }
        }
        IrBinOp::Mul => {
            if checked {
                if k.bit_width() < 64 {
                    let (a64, b64) = if signed {
                        (
                            fb.ins().sextend(types::I64, a),
                            fb.ins().sextend(types::I64, b),
                        )
                    } else {
                        (
                            fb.ins().uextend(types::I64, a),
                            fb.ins().uextend(types::I64, b),
                        )
                    };
                    let prod64 = fb.ins().imul(a64, b64);
                    let ov = if signed {
                        let min_c = fb.ins().iconst(types::I64, k.min_signed() as i64);
                        let max_c = fb.ins().iconst(types::I64, k.max_unsigned() as i64);
                        let lo = fb.ins().icmp(IntCC::SignedLessThan, prod64, min_c);
                        let hi = fb.ins().icmp(IntCC::SignedGreaterThan, prod64, max_c);
                        fb.ins().bor(lo, hi)
                    } else {
                        let max_c = fb.ins().iconst(types::I64, k.max_unsigned() as i64);
                        fb.ins().icmp(IntCC::UnsignedGreaterThan, prod64, max_c)
                    };
                    emit_trap_if(fb, ov, trap_ov.unwrap());
                    fb.ins().ireduce(int_clif_type(k), prod64)
                } else {
                    let (res, ov) = if signed {
                        fb.ins().smul_overflow(a, b)
                    } else {
                        fb.ins().umul_overflow(a, b)
                    };
                    emit_trap_if(fb, ov, trap_ov.unwrap());
                    res
                }
            } else {
                fb.ins().imul(a, b)
            }
        }
        IrBinOp::Div | IrBinOp::Rem => {
            let zero = emit_int_const(fb, k, 0);
            let is_zero = fb.ins().icmp(IntCC::Equal, b, zero);
            emit_trap_if(fb, is_zero, trap_div.unwrap());

            if signed {
                let min_v = emit_int_const(fb, k, k.min_signed() as u128);
                let neg_one = emit_int_const(fb, k, (-1i128) as u128);
                let is_min = fb.ins().icmp(IntCC::Equal, a, min_v);
                let is_m1 = fb.ins().icmp(IntCC::Equal, b, neg_one);
                let is_ov = fb.ins().band(is_min, is_m1);
                emit_trap_if(fb, is_ov, trap_ov.unwrap());
            }

            match (op, signed) {
                (IrBinOp::Div, true) => fb.ins().sdiv(a, b),
                (IrBinOp::Div, false) => fb.ins().udiv(a, b),
                (IrBinOp::Rem, true) => fb.ins().srem(a, b),
                (IrBinOp::Rem, false) => fb.ins().urem(a, b),
                _ => unreachable!(),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_i128_binop_call(
    fb: &mut FunctionBuilder,
    func_ref: FuncRef,
    op_code: u8,
    signed: u8,
    checked: bool,
    a_lo: Value,
    a_hi: Value,
    b_lo: Value,
    b_hi: Value,
    ptr_ty: Type,
) -> Value {
    let slot = fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3));
    let out_lo_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
    let out_hi_ptr = fb.ins().stack_addr(ptr_ty, slot, 8);
    let op_v = fb.ins().iconst(types::I8, op_code as i64);
    let sign_v = fb.ins().iconst(types::I8, signed as i64);
    let chk_v = fb.ins().iconst(types::I8, if checked { 1 } else { 0 });
    fb.ins().call(
        func_ref,
        &[
            op_v, sign_v, chk_v, a_lo, a_hi, b_lo, b_hi, out_lo_ptr, out_hi_ptr,
        ],
    );
    let lo = fb.ins().stack_load(ptr_ty, types::I64, slot, 0);
    let hi = fb.ins().stack_load(ptr_ty, types::I64, slot, 8);
    fb.ins().iconcat(lo, hi)
}

fn emit_widen(fb: &mut FunctionBuilder, from: &IrType, to: &IrType, v: Value) -> Value {
    if from == to {
        return v;
    }
    match (from, to) {
        (IrType::Int(fk), IrType::Int(tk)) => {
            if fk.bit_width() == tk.bit_width() {
                v
            } else if fk.is_signed() {
                fb.ins().sextend(int_clif_type(*tk), v)
            } else {
                fb.ins().uextend(int_clif_type(*tk), v)
            }
        }
        (IrType::Float(FloatKind::F32), IrType::Float(FloatKind::F64)) => {
            fb.ins().fpromote(types::F64, v)
        }
        (IrType::Int(fk), IrType::Float(tk)) => {
            let ft = match tk {
                FloatKind::F32 => types::F32,
                FloatKind::F64 => types::F64,
            };
            let widened_int = if fk.bit_width() < 32 {
                if fk.is_signed() {
                    fb.ins().sextend(types::I32, v)
                } else {
                    fb.ins().uextend(types::I32, v)
                }
            } else {
                v
            };
            if fk.is_signed() {
                fb.ins().fcvt_from_sint(ft, widened_int)
            } else {
                fb.ins().fcvt_from_uint(ft, widened_int)
            }
        }
        _ => v,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_trunc_cast(
    fb: &mut FunctionBuilder,
    from: &IrType,
    to: &IrType,
    v: Value,
    f64_to_int128_ref: Option<FuncRef>,
    int128_to_f64_ref: Option<FuncRef>,
    int128_to_f32_ref: Option<FuncRef>,
    ptr_ty: Type,
) -> Value {
    if from == to {
        return v;
    }
    match (from, to) {
        (IrType::Int(fk), IrType::Int(tk)) => {
            let fw = fk.bit_width();
            let tw = tk.bit_width();
            if fw == tw {
                v
            } else if fw > tw {
                fb.ins().ireduce(int_clif_type(*tk), v)
            } else if fk.is_signed() {
                fb.ins().sextend(int_clif_type(*tk), v)
            } else {
                fb.ins().uextend(int_clif_type(*tk), v)
            }
        }
        (IrType::Float(FloatKind::F64), IrType::Float(FloatKind::F32)) => {
            fb.ins().fdemote(types::F32, v)
        }
        (IrType::Float(FloatKind::F32), IrType::Float(FloatKind::F64)) => {
            fb.ins().fpromote(types::F64, v)
        }
        (IrType::Int(fk @ (IntKind::I128 | IntKind::U128)), IrType::Float(tk)) => {
            let (lo, hi) = fb.ins().isplit(v);
            let s = fb
                .ins()
                .iconst(types::I8, if fk.is_signed() { 1 } else { 0 });
            let call = match tk {
                FloatKind::F64 => fb.ins().call(int128_to_f64_ref.unwrap(), &[lo, hi, s]),
                FloatKind::F32 => fb.ins().call(int128_to_f32_ref.unwrap(), &[lo, hi, s]),
            };
            fb.inst_results(call)[0]
        }
        (IrType::Int(fk), IrType::Float(tk)) => {
            emit_widen(fb, &IrType::Int(*fk), &IrType::Float(*tk), v)
        }
        (IrType::Float(fk), IrType::Int(tk @ (IntKind::I128 | IntKind::U128))) => {
            let f64_v = match fk {
                FloatKind::F32 => fb.ins().fpromote(types::F64, v),
                FloatKind::F64 => v,
            };
            let slot =
                fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3));
            let out_lo_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
            let out_hi_ptr = fb.ins().stack_addr(ptr_ty, slot, 8);
            let s = fb
                .ins()
                .iconst(types::I8, if tk.is_signed() { 1 } else { 0 });
            fb.ins().call(
                f64_to_int128_ref.unwrap(),
                &[f64_v, s, out_lo_ptr, out_hi_ptr],
            );
            let lo = fb.ins().stack_load(ptr_ty, types::I64, slot, 0);
            let hi = fb.ins().stack_load(ptr_ty, types::I64, slot, 8);
            fb.ins().iconcat(lo, hi)
        }
        (IrType::Float(_), IrType::Int(tk)) => {
            let wide_ty = if tk.bit_width() <= 32 {
                types::I32
            } else {
                types::I64
            };
            let sat = if tk.is_signed() {
                fb.ins().fcvt_to_sint_sat(wide_ty, v)
            } else {
                fb.ins().fcvt_to_uint_sat(wide_ty, v)
            };
            if tk.bit_width() < 32 {
                fb.ins().ireduce(int_clif_type(*tk), sat)
            } else {
                sat
            }
        }
        _ => v,
    }
}

fn emit_try_cast(
    fb: &mut FunctionBuilder,
    from: &IrType,
    to: &IrType,
    v: Value,
    try_int_to_int_ref: Option<FuncRef>,
    try_f64_to_int_ref: Option<FuncRef>,
    ptr_ty: Type,
) -> Vec<Value> {
    let IrType::Int(tk) = to else {
        unreachable!("try_to_* only targets integer types");
    };
    let slot = fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3));
    let out_lo_ptr = fb.ins().stack_addr(ptr_ty, slot, 0);
    let out_hi_ptr = fb.ins().stack_addr(ptr_ty, slot, 8);
    let dst_bits = fb.ins().iconst(types::I8, tk.bit_width() as i64);
    let dst_signed = fb
        .ins()
        .iconst(types::I8, if tk.is_signed() { 1 } else { 0 });

    let is_ok = match from {
        IrType::Int(fk) => {
            let wide128 = if fk.bit_width() < 128 {
                if fk.is_signed() {
                    fb.ins().sextend(types::I128, v)
                } else {
                    fb.ins().uextend(types::I128, v)
                }
            } else {
                v
            };
            let (src_lo, src_hi) = fb.ins().isplit(wide128);
            let src_signed = fb
                .ins()
                .iconst(types::I8, if fk.is_signed() { 1 } else { 0 });
            let call = fb.ins().call(
                try_int_to_int_ref.unwrap(),
                &[
                    src_lo, src_hi, src_signed, dst_bits, dst_signed, out_lo_ptr, out_hi_ptr,
                ],
            );
            fb.inst_results(call)[0]
        }
        IrType::Float(fk) => {
            let f64_v = match fk {
                FloatKind::F32 => fb.ins().fpromote(types::F64, v),
                FloatKind::F64 => v,
            };
            let call = fb.ins().call(
                try_f64_to_int_ref.unwrap(),
                &[f64_v, dst_bits, dst_signed, out_lo_ptr, out_hi_ptr],
            );
            fb.inst_results(call)[0]
        }
        _ => unreachable!(),
    };

    let lo = fb.ins().stack_load(ptr_ty, types::I64, slot, 0);
    let payload = match tk {
        IntKind::I128 | IntKind::U128 => {
            let hi = fb.ins().stack_load(ptr_ty, types::I64, slot, 8);
            fb.ins().iconcat(lo, hi)
        }
        IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => lo,
        _ => fb.ins().ireduce(int_clif_type(*tk), lo),
    };

    vec![is_ok, payload]
}
