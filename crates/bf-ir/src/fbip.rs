//! Stage 4 Pass 3: Perceus FBIP (Functional But In-Place) Reuse Pass (`LANGUAGE.md §8.3`).
//!
//! Runs immediately after RC insertion as the final transformation in
//! [`crate::lower_program_to_pass`] when targeting `PerceusPass::PostFbip`. For every basic block
//! in every function, this module performs two intra-block rewrites:
//!
//! 1. **Explicit `RawValWrite` lowering**: Expands [`IrInst::MutMethod`] with
//!    [`bf_hir::MutMethodOp::RawValWrite`] into a `DropReuse { observer_write: true }` ->
//!    `AllocReuse` -> `ConstUnit` sequence so in-place writes to a `RawVal[T]` cell can safely
//!    reuse an observed, thread-local strong-unique cell without risking observer leakage to
//!    unrelated allocations.
//! 2. **Reuse-token pairing**: Scans for a [`IrInst::Drop`] on a Perceus-boxed heap type
//!    (`RawVal[U]`, boxed [`IrType::Record`], boxed [`IrType::Variant`], or boxed
//!    [`IrType::Nominal`]) followed by a matching heap allocation ([`IrInst::AllocBox`],
//!    [`IrInst::AllocBoxedRecord`], or [`IrInst::AllocBoxedVariant`]) of the exact same [`IrType`]
//!    with no intervening barrier instruction. Each matched pair is rewritten into:
//!    - `%tok = drop_reuse %x, T` (`observer_write: false`)
//!    - `%out = alloc_reuse* %tok, ...`
//!
//! At runtime, when `%x` is uniquely owned (`%x->header == 1`, or `observer_unique` for
//! `observer_write: true`), `alloc_reuse*` reuses `%x`'s heap cell in-place with zero `mimalloc`
//! allocations and increments `fbip_reuses`. Otherwise, `drop_reuse` releases `%x` normally and
//! produces a null reuse token so `alloc_reuse*` falls back to a fresh heap allocation.
//!
//! # Scope and Safety Invariants
//!
//! - Analysis is strictly intra-block; reuse tokens are never carried across terminators or
//!   function calls, preserving linear token discipline for `crate::verify`.
//! - Pairing is strictly type-equal (`IrType` equality) and LIFO within a block, ensuring the
//!   reused cell's allocation layout matches the replacement value.
//! - Only explicit `RawValWrite` lowering sets `observer_write: true`.

use crate::ir::*;

/// Applies the Perceus FBIP reuse optimization pass to every function in `module`.
///
/// Mutates basic blocks in place to expand `RawValWrite` operations and pair eligible
/// `Drop`/allocation sequences into `DropReuse`/`AllocReuse*` instructions connected by freshly
/// allocated [`ValueId`] reuse tokens.
pub fn optimize_fbip(module: &mut IrModule) {
    for f in &mut module.functions {
        optimize_fbip_in_fn(f);
    }
}

/// Runs `RawValWrite` expansion and intra-block FBIP reuse pairing for a single function `f`.
///
/// Fresh reuse-token [`ValueId`]s are allocated sequentially starting from `f.next_value_id()` so
/// every rewritten pair introduces a unique SSA definition across all basic blocks of `f`.
///
/// Within each basic block, pairing runs in two phases:
/// 1. A linear forward scan records `(drop_idx, alloc_idx, token)` tuples while clearing pending
///    drops at barrier instructions.
/// 2. A rewrite pass replaces the recorded instructions in place, keeping instruction indices
///    stable throughout the scan.
fn optimize_fbip_in_fn(f: &mut IrFunction) {
    let mut next_val = f.next_value_id();

    for bb in &mut f.blocks {
        // Phase 1: Lower explicit `RawValWrite` and heap-array `IndexWrite` operations before
        // general drop/alloc pairing.
        // - For `RawValWrite`, keeping the receiver explicit through RC insertion ensures only a
        //   write to that exact cell may preserve and reuse an observed, thread-local
        //   strong-unique cell (`observer_write: true`).
        // - For heap-allocated arrays (`DynArray(T)` and boxed `[T; N]`), emitting
        //   `DropReuse -> AllocReuseArray` produces a verified linear FBIP update token that
        //   mutates uniquely owned arrays in place and clones only on aliased/shared handles.
        let mut expanded = Vec::with_capacity(bb.insts.len());
        for inst in std::mem::take(&mut bb.insts) {
            match inst {
                IrInst::MutMethod {
                    op: bf_hir::MutMethodOp::RawValWrite,
                    receiver,
                    recv_ty,
                    new_recv,
                    args,
                    dst,
                    ..
                } => {
                    let IrType::RawVal(elem) = &recv_ty else {
                        unreachable!()
                    };
                    let elem_ty = (**elem).clone();
                    let token = ValueId(next_val);
                    next_val += 1;
                    expanded.push(IrInst::DropReuse {
                        dst: token,
                        val: receiver,
                        ty: recv_ty,
                        observer_write: true,
                    });
                    expanded.push(IrInst::AllocReuse {
                        dst: new_recv,
                        token,
                        elem_ty,
                        val: args[0],
                    });
                    expanded.push(IrInst::ConstUnit { dst });
                }
                IrInst::IndexWrite {
                    new_recv,
                    receiver,
                    recv_ty,
                    index,
                    idx_ty,
                    val,
                    val_ty,
                } if matches!(recv_ty, IrType::DynArray(_))
                    || (matches!(recv_ty, IrType::Array(_, _)) && recv_ty.is_boxed()) =>
                {
                    let token = ValueId(next_val);
                    next_val += 1;
                    expanded.push(IrInst::DropReuse {
                        dst: token,
                        val: receiver,
                        ty: recv_ty.clone(),
                        observer_write: false,
                    });
                    expanded.push(IrInst::AllocReuseArray {
                        dst: new_recv,
                        token,
                        ty: recv_ty,
                        index,
                        idx_ty,
                        val,
                        val_ty,
                    });
                }
                other => expanded.push(other),
            }
        }
        bb.insts = expanded;

        // Phase 2: Scan for unpaired `Drop` instructions eligible for reuse within this block:
        // `(drop_inst_idx, dropped_boxed_ty)`. Matches are popped in LIFO order (`rposition`) so
        // the most recently freed cell of the matching layout is reused first, minimizing the
        // live range of the resulting reuse token.
        let mut pending_drops: Vec<(usize, IrType)> = Vec::new();
        let mut pairs: Vec<(usize, usize, ValueId)> = Vec::new();

        for (i, inst) in bb.insts.iter().enumerate() {
            match inst {
                // Only Perceus-boxed heap types with uniform reuse-token runtime helpers are
                // eligible: `RawVal[T]` (always boxed) and heap-boxed records, variants, or
                // nominal types (`> UNBOXED_MAX_BYTES` or recursive).
                IrInst::Drop { ty, .. }
                    if matches!(ty, IrType::RawVal(_))
                        || (ty.is_boxed()
                            && matches!(
                                ty,
                                IrType::Record(_) | IrType::Variant(_) | IrType::Nominal(_)
                            )) =>
                {
                    pending_drops.push((i, ty.clone()));
                }
                IrInst::AllocBox { elem_ty, .. } => {
                    let target_ty = IrType::RawVal(Box::new(elem_ty.clone()));
                    if let Some(pos) = pending_drops.iter().rposition(|(_, d_ty)| *d_ty == target_ty)
                    {
                        let (drop_idx, _) = pending_drops.remove(pos);
                        let tok = ValueId(next_val);
                        next_val += 1;
                        pairs.push((drop_idx, i, tok));
                    }
                }
                IrInst::AllocBoxedRecord { ty, .. } | IrInst::AllocBoxedVariant { ty, .. } => {
                    if let Some(pos) = pending_drops.iter().rposition(|(_, d_ty)| d_ty == ty) {
                        let (drop_idx, _) = pending_drops.remove(pos);
                        let tok = ValueId(next_val);
                        next_val += 1;
                        pairs.push((drop_idx, i, tok));
                    }
                }
                // Barrier instructions prevent carrying an unconsumed reuse token across calls,
                // concurrency/weak-reference transitions, existing `DropReuse` regions, RC counter
                // snapshots, or trap assertions. This avoids nesting linear tokens and ensures
                // `testing.rc_stats`, traps, and observers never see a deferred/leaked drop.
                IrInst::Call { .. }
                | IrInst::MarkShared { .. }
                | IrInst::ReplyNew { .. }
                | IrInst::CtorCall {
                    op: bf_hir::CtorOp::Concurrent(_),
                    ..
                }
                | IrInst::WeakNew { .. }
                | IrInst::WeakUpgrade { .. }
                | IrInst::DropReuse { .. }
                | IrInst::CallIndirect { .. }
                | IrInst::CallIntrinsic { .. }
                | IrInst::RcRawSnapshot { .. }
                | IrInst::RcStatsDiff { .. }
                | IrInst::TestingExpectExit { .. } => {
                    pending_drops.clear();
                }
                _ => {}
            }
        }

        // Phase 3: Materialize all matched pairs in place. `observer_write` is always `false`
        // here because general drop/alloc pairing must not reuse cells that still have weak
        // observers attached.
        for (drop_idx, alloc_idx, tok) in pairs {
            if let IrInst::Drop { val, ty } = bb.insts[drop_idx].clone() {
                bb.insts[drop_idx] = IrInst::DropReuse {
                    dst: tok,
                    val,
                    ty,
                    observer_write: false,
                };
            }
            match bb.insts[alloc_idx].clone() {
                IrInst::AllocBox { dst, elem_ty, val } => {
                    bb.insts[alloc_idx] = IrInst::AllocReuse {
                        dst,
                        token: tok,
                        elem_ty,
                        val,
                    };
                }
                IrInst::AllocBoxedRecord { dst, ty, fields } => {
                    bb.insts[alloc_idx] = IrInst::AllocReuseRecord {
                        dst,
                        token: tok,
                        ty,
                        fields,
                    };
                }
                IrInst::AllocBoxedVariant {
                    dst,
                    ty,
                    tag_idx,
                    payloads,
                } => {
                    bb.insts[alloc_idx] = IrInst::AllocReuseVariant {
                        dst,
                        token: tok,
                        ty,
                        tag_idx,
                        payloads,
                    };
                }
                _ => {}
            }
        }
    }
}
