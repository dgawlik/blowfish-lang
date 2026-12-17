//! The private adapter ABI is an array of slot addresses. Arguments are
//! borrowed by the adapter. The result and every in-out update have separate
//! owned slots, so a failed foreign call cannot partially mutate an alias.
//! The Rust target compiler classifies the public C ABI (including sret/HFA).
use super::*;
fn slot_types(f: &IrFunction) -> Vec<&IrType> {
    f.params
        .iter()
        .map(|p| &p.ty)
        .chain([&f.ret_ty])
        .chain(f.mut_param_indices.iter().map(|i| &f.params[*i].ty))
        .collect()
}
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
pub(super) fn import(
    module: &mut impl Module,
    ctx: &mut cranelift_codegen::Context,
    func: &IrFunction,
    ir: &IrModule,
    idx: usize,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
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

pub(super) fn export(
    module: &mut impl Module,
    func: &IrFunction,
    ir: &IrModule,
    idx: usize,
    body: FuncId,
    rt: RuntimeFuncs,
    desc: &mut Descriptors,
) -> Result<(), String> {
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
