//! Stage 5 Cranelift JIT Backend, CLIF IR Verification, and Pre/Post-Opt CLIF Dumper.
//!
//! - Compiles verified Stage 4 Perceus SSA IR directly to Cranelift CLIF.
//! - Internal Blowfish functions use Cranelift's `CallConv::Fast` (supporting multi-value returns).
//! - External `libbf_rt` hooks and the `bf_main_trampoline` entry point use the host C ABI.
//! - Runs `cranelift_codegen::verify_function` on every compiled function.
//! - Captures both `pre-opt` and `post-opt` CLIF text and instruction counts for `bf dump clif`.

use bf_hir::{FloatKind, IntKind, Intrinsic};
use bf_ir::{
    BlockId, IrBinOp, IrCmpOp, IrFunction, IrInst, IrModule, IrTerminator, IrType, IrUnaryOp,
    StringId, ValueId,
};
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, Signature, StackSlotData, StackSlotKind, TrapCode, Type,
    Value, types,
};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::verify_function;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct ClifFnDump {
    pub name: String,
    pub pre_opt: String,
    pub post_opt: String,
    pub pre_opt_inst_count: usize,
    pub post_opt_inst_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClifDump {
    pub functions: Vec<ClifFnDump>,
}

/// Compiled in-memory Cranelift JIT artifact ready to execute `main`.
pub struct CompiledJit {
    _module: JITModule,
    main_ptr: Option<*const u8>,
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
}

/// Runtime hook FuncIds declared inside the Cranelift `JITModule`.
#[derive(Clone, Copy)]
struct RuntimeFuncs {
    trap_overflow: FuncId,
    trap_div_zero: FuncId,
    trap_invalid_exit: FuncId,
    panic: FuncId,
    io_exit: FuncId,
    print_str: FuncId,
    print_i64: FuncId,
    print_u64: FuncId,
    print_i128: FuncId,
    print_u128: FuncId,
    print_f32: FuncId,
    print_f64: FuncId,
    print_bool: FuncId,
    print_char: FuncId,
    print_unit: FuncId,
    int128_binop: FuncId,
    try_f64_to_int: FuncId,
    f64_to_int128: FuncId,
    int128_to_f64: FuncId,
    int128_to_f32: FuncId,
    try_int_to_int: FuncId,
}

/// Compiles a verified Stage 4 [`IrModule`] via `cranelift-jit`.
pub fn compile_jit(ir: &IrModule) -> Result<CompiledJit, String> {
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
    flag_builder
        .set("opt_level", "speed")
        .map_err(|e| format!("failed to set Cranelift opt_level: {e}"))?;
    flag_builder
        .set("use_colocated_libcalls", "false")
        .map_err(|e| format!("failed to configure Cranelift flags: {e}"))?;
    flag_builder
        .set("is_pic", "false")
        .map_err(|e| format!("failed to configure Cranelift is_pic: {e}"))?;

    let isa_builder =
        cranelift_native::builder().map_err(|e| format!("host ISA unavailable: {e}"))?;
    let isa: Arc<dyn TargetIsa> = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| format!("failed to build host ISA: {e}"))?;

    let mut jit_builder = JITBuilder::with_isa(isa.clone(), cranelift_module::default_libcall_names());
    register_runtime_symbols(&mut jit_builder);

    let mut module = JITModule::new(jit_builder);
    let ptr_ty = module.target_config().pointer_type();
    let c_conv = isa.default_call_conv();

    let rt = declare_runtime_funcs(&mut module, ptr_ty, c_conv)?;

    // Emit `.rodata` string literals.
    let mut string_data_ids: Vec<(DataId, usize)> = Vec::with_capacity(ir.string_table.len());
    let mut data_desc = DataDescription::new();
    for s in &ir.string_table {
        let data_id = module
            .declare_anonymous_data(false, false)
            .map_err(|e| format!("failed to declare rodata string: {e}"))?;
        data_desc.clear();
        data_desc.define(s.as_bytes().to_vec().into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("failed to define rodata string: {e}"))?;
        string_data_ids.push((data_id, s.len()));
    }

    // Declare all user Blowfish functions with Cranelift `CallConv::Fast`.
    let mut fn_ids: Vec<FuncId> = Vec::with_capacity(ir.functions.len());
    for f in &ir.functions {
        let sig = build_fn_signature(f, ptr_ty, CallConv::Fast);
        let id = module
            .declare_function(&format!("bf_fn_{}", f.name), Linkage::Local, &sig)
            .map_err(|e| format!("failed to declare function `{}`: {e}", f.name))?;
        fn_ids.push(id);
    }

    // Compile each user function, running `verify_function` and capturing pre-opt & post-opt CLIF.
    let mut clif_dumps = Vec::with_capacity(ir.functions.len());
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut ctx = module.make_context();

    for (idx, f) in ir.functions.iter().enumerate() {
        ctx.clear();
        ctx.func.signature = build_fn_signature(f, ptr_ty, CallConv::Fast);
        lower_ir_function(
            f,
            &mut ctx.func,
            &mut fb_ctx,
            &mut module,
            &fn_ids,
            &string_data_ids,
            rt,
            ptr_ty,
            isa.frontend_config(),
        )?;

        verify_function(&ctx.func, &*isa)
            .map_err(|e| format!("Cranelift verify_function failed for `{}`:\n{e}", f.name))?;

        let pre_opt = ctx.func.display().to_string();
        let pre_opt_inst_count = count_clif_insts(&ctx.func);

        ctx.optimize(&*isa, &mut ControlPlane::default())
            .map_err(|e| format!("Cranelift optimize failed for `{}`: {e}", f.name))?;

        let post_opt = ctx.func.display().to_string();
        let post_opt_inst_count = count_clif_insts(&ctx.func);

        module
            .define_function(fn_ids[idx], &mut ctx)
            .map_err(|e| format!("Cranelift define_function failed for `{}`: {e}", f.name))?;

        clif_dumps.push(ClifFnDump {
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
            &main_fn.ret_ty,
            rt,
            isa.frontend_config(),
        );
        verify_function(&ctx.func, &*isa)
            .map_err(|e| format!("Cranelift verify_function failed for main trampoline:\n{e}"))?;
        module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("failed to define main trampoline: {e}"))?;
        Some(id)
    } else {
        None
    };

    module
        .finalize_definitions()
        .map_err(|e| format!("JIT finalize_definitions failed: {e}"))?;

    let main_ptr = trampoline_id.map(|id| module.get_finalized_function(id));

    Ok(CompiledJit {
        _module: module,
        main_ptr,
        clif: ClifDump {
            functions: clif_dumps,
        },
    })
}

fn register_runtime_symbols(builder: &mut JITBuilder) {
    builder.symbol("bf_rt_trap_overflow", bf_rt::bf_rt_trap_overflow as *const u8);
    builder.symbol("bf_rt_trap_div_zero", bf_rt::bf_rt_trap_div_zero as *const u8);
    builder.symbol(
        "bf_rt_trap_invalid_exit",
        bf_rt::bf_rt_trap_invalid_exit as *const u8,
    );
    builder.symbol("bf_rt_panic", bf_rt::bf_rt_panic as *const u8);
    builder.symbol("bf_rt_io_exit", bf_rt::bf_rt_io_exit as *const u8);
    builder.symbol("bf_rt_print_str", bf_rt::bf_rt_print_str as *const u8);
    builder.symbol("bf_rt_print_i64", bf_rt::bf_rt_print_i64 as *const u8);
    builder.symbol("bf_rt_print_u64", bf_rt::bf_rt_print_u64 as *const u8);
    builder.symbol("bf_rt_print_i128", bf_rt::bf_rt_print_i128 as *const u8);
    builder.symbol("bf_rt_print_u128", bf_rt::bf_rt_print_u128 as *const u8);
    builder.symbol("bf_rt_print_f32", bf_rt::bf_rt_print_f32 as *const u8);
    builder.symbol("bf_rt_print_f64", bf_rt::bf_rt_print_f64 as *const u8);
    builder.symbol("bf_rt_print_bool", bf_rt::bf_rt_print_bool as *const u8);
    builder.symbol("bf_rt_print_char", bf_rt::bf_rt_print_char as *const u8);
    builder.symbol("bf_rt_print_unit", bf_rt::bf_rt_print_unit as *const u8);
    builder.symbol("bf_rt_int128_binop", bf_rt::bf_rt_int128_binop as *const u8);
    builder.symbol("bf_rt_try_f64_to_int", bf_rt::bf_rt_try_f64_to_int as *const u8);
    builder.symbol("bf_rt_f64_to_int128", bf_rt::bf_rt_f64_to_int128 as *const u8);
    builder.symbol("bf_rt_int128_to_f64", bf_rt::bf_rt_int128_to_f64 as *const u8);
    builder.symbol("bf_rt_int128_to_f32", bf_rt::bf_rt_int128_to_f32 as *const u8);
    builder.symbol("bf_rt_try_int_to_int", bf_rt::bf_rt_try_int_to_int as *const u8);
}

fn decl_ext(
    module: &mut JITModule,
    name: &str,
    c_conv: CallConv,
    params: &[Type],
    returns: &[Type],
) -> Result<FuncId, String> {
    let mut sig = Signature::new(c_conv);
    for &p in params {
        sig.params.push(AbiParam::new(p));
    }
    for &r in returns {
        sig.returns.push(AbiParam::new(r));
    }
    module
        .declare_function(name, Linkage::Import, &sig)
        .map_err(|e| format!("failed to declare runtime symbol `{name}`: {e}"))
}

fn declare_runtime_funcs(
    module: &mut JITModule,
    ptr_ty: Type,
    c_conv: CallConv,
) -> Result<RuntimeFuncs, String> {
    use types::*;
    Ok(RuntimeFuncs {
        trap_overflow: decl_ext(module, "bf_rt_trap_overflow", c_conv, &[], &[])?,
        trap_div_zero: decl_ext(module, "bf_rt_trap_div_zero", c_conv, &[], &[])?,
        trap_invalid_exit: decl_ext(module, "bf_rt_trap_invalid_exit", c_conv, &[I64], &[])?,
        panic: decl_ext(module, "bf_rt_panic", c_conv, &[ptr_ty, ptr_ty], &[])?,
        io_exit: decl_ext(module, "bf_rt_io_exit", c_conv, &[I64], &[])?,
        print_str: decl_ext(module, "bf_rt_print_str", c_conv, &[I8, ptr_ty, ptr_ty], &[])?,
        print_i64: decl_ext(module, "bf_rt_print_i64", c_conv, &[I8, I64], &[])?,
        print_u64: decl_ext(module, "bf_rt_print_u64", c_conv, &[I8, I64], &[])?,
        print_i128: decl_ext(module, "bf_rt_print_i128", c_conv, &[I8, I64, I64], &[])?,
        print_u128: decl_ext(module, "bf_rt_print_u128", c_conv, &[I8, I64, I64], &[])?,
        print_f32: decl_ext(module, "bf_rt_print_f32", c_conv, &[I8, F32], &[])?,
        print_f64: decl_ext(module, "bf_rt_print_f64", c_conv, &[I8, F64], &[])?,
        print_bool: decl_ext(module, "bf_rt_print_bool", c_conv, &[I8, I8], &[])?,
        print_char: decl_ext(module, "bf_rt_print_char", c_conv, &[I8, I32], &[])?,
        print_unit: decl_ext(module, "bf_rt_print_unit", c_conv, &[I8], &[])?,
        int128_binop: decl_ext(
            module,
            "bf_rt_int128_binop",
            c_conv,
            &[I8, I8, I8, I64, I64, I64, I64, ptr_ty, ptr_ty],
            &[],
        )?,
        try_f64_to_int: decl_ext(
            module,
            "bf_rt_try_f64_to_int",
            c_conv,
            &[F64, I8, I8, ptr_ty, ptr_ty],
            &[I8],
        )?,
        f64_to_int128: decl_ext(
            module,
            "bf_rt_f64_to_int128",
            c_conv,
            &[F64, I8, ptr_ty, ptr_ty],
            &[],
        )?,
        int128_to_f64: decl_ext(module, "bf_rt_int128_to_f64", c_conv, &[I64, I64, I8], &[F64])?,
        int128_to_f32: decl_ext(module, "bf_rt_int128_to_f32", c_conv, &[I64, I64, I8], &[F32])?,
        try_int_to_int: decl_ext(
            module,
            "bf_rt_try_int_to_int",
            c_conv,
            &[I64, I64, I8, I8, I8, ptr_ty, ptr_ty],
            &[I8],
        )?,
    })
}

fn clif_types(ty: &IrType, ptr_ty: Type) -> Vec<Type> {
    match ty {
        IrType::Int(k) => vec![int_clif_type(*k)],
        IrType::Float(FloatKind::F32) => vec![types::F32],
        IrType::Float(FloatKind::F64) => vec![types::F64],
        IrType::Bool => vec![types::I8],
        IrType::Char => vec![types::I32],
        IrType::Str => vec![ptr_ty, ptr_ty],
        IrType::Unit | IrType::Never => Vec::new(),
        IrType::CheckedOverflow(inner) => {
            let mut v = vec![types::I8];
            v.extend(clif_types(inner, ptr_ty));
            v
        }
    }
}

fn int_clif_type(k: IntKind) -> Type {
    match k {
        IntKind::I8 | IntKind::U8 => types::I8,
        IntKind::I16 | IntKind::U16 => types::I16,
        IntKind::I32 | IntKind::U32 => types::I32,
        IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => types::I64,
        IntKind::I128 | IntKind::U128 => types::I128,
    }
}

fn build_fn_signature(f: &IrFunction, ptr_ty: Type, conv: CallConv) -> Signature {
    let mut sig = Signature::new(conv);
    for p in &f.params {
        for t in clif_types(&p.ty, ptr_ty) {
            sig.params.push(AbiParam::new(t));
        }
    }
    for t in clif_types(&f.ret_ty, ptr_ty) {
        sig.returns.push(AbiParam::new(t));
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

fn build_main_trampoline(
    func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
    main_id: FuncId,
    main_ret_ty: &IrType,
    rt: RuntimeFuncs,
    frontend_config: TargetFrontendConfig,
) {
    let main_ref = module.declare_func_in_func(main_id, func);
    let invalid_exit_ref = module.declare_func_in_func(rt.trap_invalid_exit, func);

    let mut fb = FunctionBuilder::new(func, fb_ctx);
    let entry = fb.create_block();
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let call = fb.ins().call(main_ref, &[]);
    match main_ret_ty {
        IrType::Unit => {
            let zero = fb.ins().iconst(types::I32, 0);
            fb.ins().return_(&[zero]);
        }
        IrType::Int(IntKind::I32) => {
            let raw = fb.inst_results(call)[0];
            let code64 = fb.ins().sextend(types::I64, raw);
            emit_exit_code_range_check(&mut fb, code64, invalid_exit_ref);
            fb.ins().return_(&[raw]);
        }
        IrType::Int(IntKind::I64) => {
            let code64 = fb.inst_results(call)[0];
            emit_exit_code_range_check(&mut fb, code64, invalid_exit_ref);
            let code32 = fb.ins().ireduce(types::I32, code64);
            fb.ins().return_(&[code32]);
        }
        _ => {
            let zero = fb.ins().iconst(types::I32, 0);
            fb.ins().return_(&[zero]);
        }
    }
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

#[allow(clippy::too_many_arguments)]
fn lower_ir_function(
    f: &IrFunction,
    clif_func: &mut cranelift_codegen::ir::Function,
    fb_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
    fn_ids: &[FuncId],
    string_data_ids: &[(DataId, usize)],
    rt: RuntimeFuncs,
    ptr_ty: Type,
    frontend_config: TargetFrontendConfig,
) -> Result<(), String> {
    let mut fn_refs: HashMap<usize, FuncRef> = HashMap::new();
    let mut rt_refs: HashMap<FuncId, FuncRef> = HashMap::new();
    let mut str_gvs: HashMap<StringId, cranelift_codegen::ir::GlobalValue> = HashMap::new();

    // Lazily declare only the external runtime hooks, callees, and strings actually referenced
    // by this function so CLIF dumps remain minimal and readable.
    macro_rules! need_rt {
        ($id:expr) => {
            let _ = rt_refs
                .entry($id)
                .or_insert_with(|| module.declare_func_in_func($id, clif_func));
        };
    }

    for bb in &f.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::Call { callee_idx, .. } => {
                    fn_refs
                        .entry(*callee_idx)
                        .or_insert_with(|| module.declare_func_in_func(fn_ids[*callee_idx], clif_func));
                }
                IrInst::ConstStr { str_id, .. } => {
                    let (data_id, _) = string_data_ids[str_id.0 as usize];
                    str_gvs
                        .entry(*str_id)
                        .or_insert_with(|| module.declare_data_in_func(data_id, clif_func));
                }
                IrInst::Unary {
                    op: IrUnaryOp::Neg,
                    ty: IrType::Int(k),
                    checked,
                    ..
                } => {
                    if matches!(k, IntKind::I128 | IntKind::U128) {
                        need_rt!(rt.int128_binop);
                    } else if *checked {
                        need_rt!(rt.trap_overflow);
                    }
                }
                IrInst::Binary {
                    op,
                    ty: IrType::Int(k),
                    checked,
                    ..
                } => {
                    if matches!(k, IntKind::I128 | IntKind::U128) {
                        need_rt!(rt.int128_binop);
                    } else {
                        if matches!(op, IrBinOp::Div | IrBinOp::Rem) {
                            need_rt!(rt.trap_div_zero);
                            if k.is_signed() {
                                need_rt!(rt.trap_overflow);
                            }
                        } else if *checked {
                            need_rt!(rt.trap_overflow);
                        }
                    }
                }
                IrInst::TruncCast { from_ty, to_ty, .. } => match (from_ty, to_ty) {
                    (IrType::Int(IntKind::I128 | IntKind::U128), IrType::Float(FloatKind::F64)) => {
                        need_rt!(rt.int128_to_f64);
                    }
                    (IrType::Int(IntKind::I128 | IntKind::U128), IrType::Float(FloatKind::F32)) => {
                        need_rt!(rt.int128_to_f32);
                    }
                    (IrType::Float(_), IrType::Int(IntKind::I128 | IntKind::U128)) => {
                        need_rt!(rt.f64_to_int128);
                    }
                    _ => {}
                },
                IrInst::TryCast { from_ty, .. } => match from_ty {
                    IrType::Int(_) => {
                        need_rt!(rt.try_int_to_int);
                    }
                    IrType::Float(_) => {
                        need_rt!(rt.try_f64_to_int);
                    }
                    _ => {}
                },
                IrInst::CallIntrinsic {
                    intrinsic,
                    arg_tys,
                    ..
                } => match intrinsic {
                    Intrinsic::IoPrintln | Intrinsic::IoEprintln => match arg_tys[0] {
                        IrType::Str => {
                            need_rt!(rt.print_str);
                        }
                        IrType::Int(IntKind::I128) => {
                            need_rt!(rt.print_i128);
                        }
                        IrType::Int(IntKind::U128) => {
                            need_rt!(rt.print_u128);
                        }
                        IrType::Int(k) if k.is_signed() => {
                            need_rt!(rt.print_i64);
                        }
                        IrType::Int(_) => {
                            need_rt!(rt.print_u64);
                        }
                        IrType::Float(FloatKind::F32) => {
                            need_rt!(rt.print_f32);
                        }
                        IrType::Float(FloatKind::F64) => {
                            need_rt!(rt.print_f64);
                        }
                        IrType::Bool => {
                            need_rt!(rt.print_bool);
                        }
                        IrType::Char => {
                            need_rt!(rt.print_char);
                        }
                        IrType::Unit => {
                            need_rt!(rt.print_unit);
                        }
                        _ => {}
                    },
                    Intrinsic::IoExit => {
                        need_rt!(rt.io_exit);
                    }
                    Intrinsic::Panic => {
                        need_rt!(rt.panic);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    let mut fb = FunctionBuilder::new(clif_func, fb_ctx);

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
                let count = clif_types(ty, ptr_ty).len();
                vals.insert(*val_id, raw_params[cursor..cursor + count].to_vec());
                cursor += count;
            }
        } else {
            for (val_id, ty) in &bb.params {
                let mut pvals = Vec::new();
                for ct in clif_types(ty, ptr_ty) {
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

        for inst in &bb.insts {
            let lowered: Vec<Value> = match inst {
                IrInst::ConstInt { ty, val, .. } => {
                    let IrType::Int(k) = ty else { unreachable!() };
                    vec![emit_int_const(&mut fb, *k, *val as u128)]
                }
                IrInst::ConstUint { ty, val, .. } => {
                    let IrType::Int(k) = ty else { unreachable!() };
                    vec![emit_int_const(&mut fb, *k, *val)]
                }
                IrInst::ConstFloat { ty, val, .. } => match ty {
                    IrType::Float(FloatKind::F32) => vec![fb.ins().f32const(*val as f32)],
                    IrType::Float(FloatKind::F64) => vec![fb.ins().f64const(*val)],
                    _ => unreachable!(),
                },
                IrInst::ConstBool { val, .. } => {
                    vec![fb.ins().iconst(types::I8, if *val { 1 } else { 0 })]
                }
                IrInst::ConstChar { val, .. } => {
                    vec![fb.ins().iconst(types::I32, *val as u32 as i64)]
                }
                IrInst::ConstStr { str_id, .. } => {
                    let gv = str_gvs[str_id];
                    let (_, len) = string_data_ids[str_id.0 as usize];
                    let ptr = fb.ins().symbol_value(ptr_ty, gv);
                    let len_val = fb.ins().iconst(ptr_ty, len as i64);
                    vec![ptr, len_val]
                }
                IrInst::ConstUnit { .. } => Vec::new(),
                IrInst::Unary {
                    op,
                    ty,
                    operand,
                    checked,
                    ..
                } => {
                    let v = vals[operand][0];
                    match op {
                        IrUnaryOp::Not => {
                            let one = fb.ins().iconst(types::I8, 1);
                            vec![fb.ins().bxor(v, one)]
                        }
                        IrUnaryOp::Neg => match ty {
                            IrType::Float(_) => vec![fb.ins().fneg(v)],
                            IrType::Int(IntKind::I128) => {
                                let (lo, hi) = fb.ins().isplit(v);
                                let zero = fb.ins().iconst(types::I64, 0);
                                let res = emit_i128_binop_call(
                                    &mut fb,
                                    rt_refs[&rt.int128_binop],
                                    1, // sub: 0 - x
                                    1,
                                    *checked,
                                    zero,
                                    zero,
                                    lo,
                                    hi,
                                    ptr_ty,
                                );
                                vec![res]
                            }
                            IrType::Int(k) => {
                                if *checked {
                                    let min_val = emit_int_const(&mut fb, *k, k.min_signed() as u128);
                                    let is_min = fb.ins().icmp(IntCC::Equal, v, min_val);
                                    emit_trap_if(&mut fb, is_min, rt_refs[&rt.trap_overflow]);
                                }
                                vec![fb.ins().ineg(v)]
                            }
                            _ => unreachable!(),
                        },
                    }
                }
                IrInst::Binary {
                    op,
                    ty,
                    lhs,
                    rhs,
                    checked,
                    ..
                } => {
                    let a = vals[lhs][0];
                    let b = vals[rhs][0];
                    match ty {
                        IrType::Float(_) => {
                            let res = match op {
                                IrBinOp::Add => fb.ins().fadd(a, b),
                                IrBinOp::Sub => fb.ins().fsub(a, b),
                                IrBinOp::Mul => fb.ins().fmul(a, b),
                                IrBinOp::Div => fb.ins().fdiv(a, b),
                                IrBinOp::Rem => {
                                    // IEEE-754 fmod: a - trunc(a / b) * b
                                    let q = fb.ins().fdiv(a, b);
                                    let t = fb.ins().trunc(q);
                                    let prod = fb.ins().fmul(t, b);
                                    fb.ins().fsub(a, prod)
                                }
                            };
                            vec![res]
                        }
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
                            let res = emit_i128_binop_call(
                                &mut fb,
                                rt_refs[&rt.int128_binop],
                                op_code,
                                if k.is_signed() { 1 } else { 0 },
                                *checked,
                                a_lo,
                                a_hi,
                                b_lo,
                                b_hi,
                                ptr_ty,
                            );
                            vec![res]
                        }
                        IrType::Int(k) => {
                            let res = emit_int_binop(
                                &mut fb,
                                *k,
                                *op,
                                a,
                                b,
                                *checked,
                                rt_refs.get(&rt.trap_overflow).copied(),
                                rt_refs.get(&rt.trap_div_zero).copied(),
                            );
                            vec![res]
                        }
                        _ => unreachable!(),
                    }
                }
                IrInst::Cmp {
                    op, ty, lhs, rhs, ..
                } => {
                    let a = vals[lhs][0];
                    let b = vals[rhs][0];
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
                            fb.ins().fcmp(cc, a, b)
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
                            fb.ins().icmp(cc, a, b)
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
                            fb.ins().icmp(cc, a, b)
                        }
                        _ => unreachable!(),
                    };
                    vec![res]
                }
                IrInst::Widen {
                    from_ty,
                    to_ty,
                    val,
                    ..
                } => {
                    let v = vals[val][0];
                    vec![emit_widen(&mut fb, from_ty, to_ty, v)]
                }
                IrInst::TruncCast {
                    from_ty,
                    to_ty,
                    val,
                    ..
                } => {
                    let v = vals[val][0];
                    vec![emit_trunc_cast(
                        &mut fb,
                        from_ty,
                        to_ty,
                        v,
                        rt_refs.get(&rt.f64_to_int128).copied(),
                        rt_refs.get(&rt.int128_to_f64).copied(),
                        rt_refs.get(&rt.int128_to_f32).copied(),
                        ptr_ty,
                    )]
                }
                IrInst::TryCast {
                    from_ty,
                    to_ty,
                    val,
                    ..
                } => {
                    let v = vals[val][0];
                    emit_try_cast(
                        &mut fb,
                        from_ty,
                        to_ty,
                        v,
                        rt_refs.get(&rt.try_int_to_int).copied(),
                        rt_refs.get(&rt.try_f64_to_int).copied(),
                        ptr_ty,
                    )
                }
                IrInst::CheckedIsOk { val, .. } => vec![vals[val][0]],
                IrInst::CheckedUnwrap { val, .. } => vals[val][1..].to_vec(),
                IrInst::Call {
                    callee_idx, args, ..
                } => {
                    let mut clif_args = Vec::new();
                    for a in args {
                        clif_args.extend_from_slice(&vals[a]);
                    }
                    let call = fb.ins().call(fn_refs[callee_idx], &clif_args);
                    fb.inst_results(call).to_vec()
                }
                IrInst::CallIntrinsic {
                    intrinsic,
                    args,
                    arg_tys,
                    ..
                } => match intrinsic {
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
                                fb.ins().call(
                                    rt_refs[&rt.print_str],
                                    &[is_err, arg_vals[0], arg_vals[1]],
                                );
                            }
                            IrType::Int(IntKind::I128) => {
                                let (lo, hi) = fb.ins().isplit(arg_vals[0]);
                                fb.ins()
                                    .call(rt_refs[&rt.print_i128], &[is_err, lo, hi]);
                            }
                            IrType::Int(IntKind::U128) => {
                                let (lo, hi) = fb.ins().isplit(arg_vals[0]);
                                fb.ins()
                                    .call(rt_refs[&rt.print_u128], &[is_err, lo, hi]);
                            }
                            IrType::Int(k) if k.is_signed() => {
                                let ext = if k.bit_width() < 64 {
                                    fb.ins().sextend(types::I64, arg_vals[0])
                                } else {
                                    arg_vals[0]
                                };
                                fb.ins().call(rt_refs[&rt.print_i64], &[is_err, ext]);
                            }
                            IrType::Int(k) => {
                                let ext = if k.bit_width() < 64 {
                                    fb.ins().uextend(types::I64, arg_vals[0])
                                } else {
                                    arg_vals[0]
                                };
                                fb.ins().call(rt_refs[&rt.print_u64], &[is_err, ext]);
                            }
                            IrType::Float(FloatKind::F32) => {
                                fb.ins()
                                    .call(rt_refs[&rt.print_f32], &[is_err, arg_vals[0]]);
                            }
                            IrType::Float(FloatKind::F64) => {
                                fb.ins()
                                    .call(rt_refs[&rt.print_f64], &[is_err, arg_vals[0]]);
                            }
                            IrType::Bool => {
                                fb.ins()
                                    .call(rt_refs[&rt.print_bool], &[is_err, arg_vals[0]]);
                            }
                            IrType::Char => {
                                fb.ins()
                                    .call(rt_refs[&rt.print_char], &[is_err, arg_vals[0]]);
                            }
                            IrType::Unit => {
                                fb.ins().call(rt_refs[&rt.print_unit], &[is_err]);
                            }
                            _ => {}
                        }
                        Vec::new()
                    }
                    Intrinsic::IoExit => {
                        let code = vals[&args[0]][0];
                        fb.ins().call(rt_refs[&rt.io_exit], &[code]);
                        Vec::new()
                    }
                    Intrinsic::Panic => {
                        let s = &vals[&args[0]];
                        fb.ins().call(rt_refs[&rt.panic], &[s[0], s[1]]);
                        Vec::new()
                    }
                    Intrinsic::BitAnd => {
                        let a = vals[&args[0]][0];
                        let b = vals[&args[1]][0];
                        vec![fb.ins().band(a, b)]
                    }
                    Intrinsic::BitOr => {
                        let a = vals[&args[0]][0];
                        let b = vals[&args[1]][0];
                        vec![fb.ins().bor(a, b)]
                    }
                    Intrinsic::BitXor => {
                        let a = vals[&args[0]][0];
                        let b = vals[&args[1]][0];
                        vec![fb.ins().bxor(a, b)]
                    }
                    Intrinsic::BitNot => {
                        let a = vals[&args[0]][0];
                        vec![fb.ins().bnot(a)]
                    }
                    Intrinsic::Shl => {
                        let a = vals[&args[0]][0];
                        let b = vals[&args[1]][0];
                        vec![fb.ins().ishl(a, b)]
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
                },
            };
            vals.insert(inst.dst(), lowered);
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
            IrTerminator::Return { val } => {
                let mut rvals = Vec::new();
                if let Some(v) = val {
                    rvals.extend_from_slice(&vals[v]);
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
                // `smul_overflow` / `umul_overflow` are supported on I8/I16/I32/I64 in Cranelift,
                // or for sub-32 widths widening to I64 avoids any x86_64 legalization quirks.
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
        &[op_v, sign_v, chk_v, a_lo, a_hi, b_lo, b_hi, out_lo_ptr, out_hi_ptr],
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
        (IrType::Int(fk), IrType::Float(tk)) => emit_widen(fb, &IrType::Int(*fk), &IrType::Float(*tk), v),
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
