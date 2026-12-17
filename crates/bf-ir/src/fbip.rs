//! Stage 4 Pass 3: Perceus FBIP (Functional But In-Place) Reuse Pass (`LANGUAGE.md §8.3`).
//!
//! Scans each basic block for a `drop %x, T` on a Perceus-boxed heap type (`RawVal[U]`, boxed
//! record/nominal record, or boxed variant/nominal ADT) followed by a matching heap allocation
//! (`alloc_box`, `alloc_boxed_record`, or `alloc_boxed_variant`) of the same layout with no
//! intervening call/snapshot barrier, rewriting the pair into:
//!   `%tok = drop_reuse %x, T`
//!   `%out = alloc_reuse* %tok, ...`
//!
//! When `%x->header == 1` at runtime, `alloc_reuse*` reuses `%x`'s heap cell in-place with zero
//! `mimalloc` allocations and increments `fbip_reuses`.

use crate::ir::*;

pub fn optimize_fbip(module: &mut IrModule) {
    for f in &mut module.functions {
        optimize_fbip_in_fn(f);
    }
}

fn optimize_fbip_in_fn(f: &mut IrFunction) {
    let mut next_val = f.next_value_id();

    for bb in &mut f.blocks {
        // Keep the receiver explicit through RC insertion. Only a write to
        // that exact receiver may preserve an observed cell. An unrelated
        // allocation of the same type must never inherit its observers.
        let mut expanded = Vec::with_capacity(bb.insts.len());
        for inst in std::mem::take(&mut bb.insts) {
            if let IrInst::MutMethod {
                op: bf_hir::MutMethodOp::RawValWrite,
                receiver,
                recv_ty,
                new_recv,
                args,
                dst,
                ..
            } = inst
            {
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
            } else {
                expanded.push(inst);
            }
        }
        bb.insts = expanded;
        // Track pending unpaired `Drop` indices eligible for reuse within this block:
        // `(drop_inst_idx, dropped_boxed_ty)`.
        let mut pending_drops: Vec<(usize, IrType)> = Vec::new();
        let mut pairs: Vec<(usize, usize, ValueId)> = Vec::new();

        for (i, inst) in bb.insts.iter().enumerate() {
            match inst {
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
                // Any call/snapshot/allocation boundary invalidates carrying an unconsumed token
                // across it so `testing.rc_stats` and traps never observe leaked reuse tokens.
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
