//! Stage 4 Pass 1: Koka / Lean 4 style inter-procedural Borrow Inference (`LANGUAGE.md §8.3`).
//!
//! Refines each monomorphized function's RC-typed parameters:
//! - Parameters that are only read (never returned, never stored in an escaping structure, never
//!   passed to an `owned` parameter or block parameter, and never `mut`) are marked `borrowed`.
//! - Callers pass `borrowed` parameters without emitting `dup`/`drop`.
//! - Parameters that are stored, returned, merged into owned block parameters, or `mut` remain `owned`.

use crate::ir::*;
use std::collections::HashMap;

pub fn infer_borrows(module: &mut IrModule) {
    // Initialize every non-mut RC parameter optimistically to `Borrowed`; `mut` RC params must stay `Owned`.
    // Also mark any boxed parameter whose exact type is allocated in the function body (`AllocBox`,
    // `AllocBoxedRecord`, `AllocBoxedVariant`) as `Owned` so Perceus FBIP can reuse the caller's
    // unique heap cell in-place (Reinking et al. PLDI 2021 reuse-owned borrow heuristic).
    for f in &mut module.functions {
        if f.is_closure {
            // Indirect-callable closures and fn-value adapter thunks are pinned to the canonical
            // `CallIndirect` ABI: hidden `%env: ClosureEnv` is non-RC `Borrowed`, and all RC
            // parameters are `Owned`.
            for p in &mut f.params {
                p.mode = if p.ty.is_rc() {
                    ParamMode::Owned
                } else {
                    ParamMode::Borrowed
                };
            }
            continue;
        }
        let mut alloc_boxed_tys: Vec<IrType> = Vec::new();
        for bb in &f.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::AllocBox { elem_ty, .. } => {
                        alloc_boxed_tys.push(IrType::RawVal(Box::new(elem_ty.clone())));
                    }
                    IrInst::AllocBoxedRecord { ty, .. } | IrInst::AllocBoxedVariant { ty, .. } => {
                        alloc_boxed_tys.push(ty.clone());
                    }
                    _ => {}
                }
            }
        }
        for p in &mut f.params {
            if p.ty.is_rc() && (p.is_mut || alloc_boxed_tys.contains(&p.ty)) {
                p.mode = ParamMode::Owned;
            } else {
                p.mode = ParamMode::Borrowed;
            }
        }
    }

    // Fixed-point propagation: promote a parameter from `Borrowed` to `Owned` whenever it flows
    // into an owned operand, return value, or owned block-parameter edge.
    loop {
        let mut changed = false;
        let num_fns = module.functions.len();
        for fn_idx in 0..num_fns {
            let mut borrowed_param_idx: HashMap<ValueId, usize> = HashMap::new();
            for (p_idx, p) in module.functions[fn_idx].params.iter().enumerate() {
                if p.ty.is_rc() && p.mode == ParamMode::Borrowed {
                    borrowed_param_idx.insert(p.value, p_idx);
                }
            }
            if borrowed_param_idx.is_empty() {
                continue;
            }

            let mut to_promote: Vec<usize> = Vec::new();
            {
                let f = &module.functions[fn_idx];
                for bb in &f.blocks {
                    for inst in &bb.insts {
                        for (val, mode) in inst.operand_uses(module) {
                            if mode == ParamMode::Owned
                                && let Some(&p_idx) = borrowed_param_idx.get(&val)
                            {
                                to_promote.push(p_idx);
                            }
                        }
                    }
                    match &bb.terminator {
                        IrTerminator::Return { val, mut_outs } => {
                            if let Some(v) = val
                                && let Some(&p_idx) = borrowed_param_idx.get(v)
                            {
                                to_promote.push(p_idx);
                            }
                            for v in mut_outs {
                                if let Some(&p_idx) = borrowed_param_idx.get(v) {
                                    to_promote.push(p_idx);
                                }
                            }
                        }
                        IrTerminator::Jump { args, .. } => {
                            for v in args {
                                if let Some(&p_idx) = borrowed_param_idx.get(v) {
                                    to_promote.push(p_idx);
                                }
                            }
                        }
                        IrTerminator::BrIf {
                            then_args,
                            else_args,
                            ..
                        } => {
                            for v in then_args.iter().chain(else_args.iter()) {
                                if let Some(&p_idx) = borrowed_param_idx.get(v) {
                                    to_promote.push(p_idx);
                                }
                            }
                        }
                        IrTerminator::Unreachable => {}
                    }
                }
            }

            for p_idx in to_promote {
                if module.functions[fn_idx].params[p_idx].mode != ParamMode::Owned {
                    module.functions[fn_idx].params[p_idx].mode = ParamMode::Owned;
                    changed = true;
                }
            }
        }

        if !changed {
            break;
        }
    }
}
