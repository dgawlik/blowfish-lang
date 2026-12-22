//! Stage 4 Pass 1: Koka / Lean 4 style inter-procedural Borrow Inference (`LANGUAGE.md §8.3`).
//!
//! Runs immediately after HIR-to-IR lowering (`pre-rc`) and before Perceus RC insertion
//! ([`crate::rc::insert_rc`]) and FBIP reuse optimization ([`crate::fbip::optimize_fbip`]).
//!
//! Refines each monomorphized function's parameter ownership modes ([`ParamMode`]):
//! - RC-typed parameters that are only read—never returned, never passed via `mut_outs`, never
//!   forwarded along a block-parameter edge, never consumed by an `Owned` operand slot, never
//!   `mut`, and not pinned for ABI or FBIP reuse—are marked [`ParamMode::Borrowed`]. Callers
//!   pass borrowed parameters without transferring ownership or emitting `dup`/`drop`.
//! - RC-typed parameters that escape, flow into owned slots, are `mut`, or may be reused in-place
//!   by FBIP remain [`ParamMode::Owned`].
//! - Non-RC parameters always stay [`ParamMode::Borrowed`] because no RC traffic applies to them.
//!
//! Because transitions are monotonic (`Borrowed` → `Owned`) over a finite set of parameters,
//! the inter-procedural fixed-point loop is guaranteed to terminate.

use crate::ir::*;
use std::collections::HashMap;

/// Infers [`ParamMode::Borrowed`] vs. [`ParamMode::Owned`] for every function parameter in
/// `module` using a monotonic, inter-procedural fixed-point analysis.
///
/// The pass executes in two phases:
/// 1. **Optimistic initialization & pinning**:
///    - Closure bodies and fn-value adapter thunks (`is_closure == true`) are pinned to the
///      canonical [`IrInst::CallIndirect`] ABI: all RC parameters are [`ParamMode::Owned`] and
///      non-RC parameters (including the hidden `ClosureEnv` pointer) are [`ParamMode::Borrowed`].
///    - For ordinary functions, non-RC parameters are set to [`ParamMode::Borrowed`]. RC
///      parameters start optimistically as [`ParamMode::Borrowed`], except when `is_mut` is true
///      or the function body allocates a boxed heap cell of the exact same [`IrType`] via
///      [`IrInst::AllocBox`], [`IrInst::AllocBoxedRecord`], or [`IrInst::AllocBoxedVariant`].
///      Pinning those parameters to [`ParamMode::Owned`] lets Perceus FBIP reuse a uniquely owned
///      caller cell in-place (Reinking et al., PLDI 2021 reuse-owned borrow heuristic).
/// 2. **Fixed-point propagation**:
///    - Repeatedly scans every function and promotes any still-`Borrowed` RC parameter to
///      [`ParamMode::Owned`] if it flows into an `Owned` instruction operand (as defined by
///      [`IrInst::operand_uses`], which dynamically reads callee parameter modes for direct
///      [`IrInst::Call`] sites), a [`IrTerminator::Return`] value or `mut_outs` slot, or any
///      block-parameter edge argument in [`IrTerminator::Jump`] or [`IrTerminator::BrIf`].
///    - Repeats until a full pass over `module.functions` makes no further promotions.
///
/// # Arguments
/// * `module` - The Perceus IR module whose [`IrParam::mode`] fields are updated in place.
///
/// # Side Effects
/// Overwrites `p.mode` for every parameter `p` of every function in `module.functions`.
/// Should be run before [`crate::rc::insert_rc`], which relies on the finalized parameter modes
/// as well as [`IrInst::operand_uses`] to emit exact `dup`/`drop` operations.
pub fn infer_borrows(module: &mut IrModule) {
    // Phase 1: Seed initial parameter modes before propagation.
    for f in &mut module.functions {
        if f.is_closure {
            // Indirect-callable closures and fn-value adapter thunks must conform to the uniform
            // `CallIndirect` ABI regardless of body usage: hidden `%env: ClosureEnv` is non-RC
            // `Borrowed`, and every RC parameter is `Owned`.
            for p in &mut f.params {
                p.mode = if p.ty.is_rc() {
                    ParamMode::Owned
                } else {
                    ParamMode::Borrowed
                };
            }
            continue;
        }
        // Collect the boxed heap types allocated anywhere in this function so matching RC
        // parameters can be kept `Owned` as FBIP reuse candidates (Reinking et al., PLDI 2021).
        let mut alloc_boxed_tys: Vec<IrType> = Vec::new();
        for bb in &f.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::AllocBox { elem_ty, .. } => {
                        // `AllocBox` produces a `RawVal[elem_ty]` box rather than storing its
                        // resulting type directly on the instruction.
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
            // `mut` RC parameters cannot be borrowed because the callee returns an updated value
            // through `mut_outs` and may mutate the container in-place.
            if p.ty.is_rc() && (p.is_mut || alloc_boxed_tys.contains(&p.ty)) {
                p.mode = ParamMode::Owned;
            } else {
                p.mode = ParamMode::Borrowed;
            }
        }
    }

    // Phase 2: Monotonic fixed-point propagation (`Borrowed` -> `Owned`).
    // Because promotions are visible immediately through `IrInst::operand_uses(module)` for
    // direct `Call` instructions, iterating until no mode changes propagates ownership transitively
    // across arbitrary call graphs (including mutual recursion).
    loop {
        let mut changed = false;
        let num_fns = module.functions.len();
        for fn_idx in 0..num_fns {
            // Map only currently `Borrowed` RC parameters so non-RC and already-`Owned`
            // parameters are ignored, enabling an early skip once all RC params are owned.
            let mut borrowed_param_idx: HashMap<ValueId, usize> = HashMap::new();
            for (p_idx, p) in module.functions[fn_idx].params.iter().enumerate() {
                if p.ty.is_rc() && p.mode == ParamMode::Borrowed {
                    borrowed_param_idx.insert(p.value, p_idx);
                }
            }
            if borrowed_param_idx.is_empty() {
                continue;
            }

            // Buffer promotions while scanning so `inst.operand_uses(module)` can borrow `module`
            // immutably across the entire function body.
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
                    // Terminators conservatively require ownership: returned values and `mut_outs`
                    // transfer ownership back to the caller, and all block-parameter edges are
                    // treated as owning so RC insertion handles merges uniformly.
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
                // Guard against duplicate entries in `to_promote` when a parameter is used in
                // multiple owning positions within the same function.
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
