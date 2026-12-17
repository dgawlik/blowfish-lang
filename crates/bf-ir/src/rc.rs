//! Stage 4 Pass 2: Exact Perceus Reference Counting (`dup`/`drop`) Insertion (`LANGUAGE.md §8.3`).
//!
//! Algorithm:
//! 1. Skip functions containing zero RC-managed values (preserves zero-overhead scalar CFGs).
//! 2. Split any `br_if` outgoing edge targeting a multi-predecessor block OR carrying RC edge args
//!    so every `br_if` successor has a unique predecessor and empty RC edge args.
//! 3. Run iterative backward liveness over all RC-managed SSA values.
//! 4. Forward-insert exact `dup` (when an owned value is needed after an `owned` use, or a `borrowed`
//!    param is passed to an `owned` slot) and `drop` (immediately after last `borrowed` use, on
//!    dead definitions, and on branch entries where a live-out value becomes dead).

use crate::ir::*;
use std::collections::{BTreeSet, HashMap, HashSet};

pub fn insert_rc(module: &mut IrModule) {
    let num_fns = module.functions.len();
    // Snapshot callee parameter modes so we can mutably transform each function cleanly.
    let callee_modes: Vec<Vec<ParamMode>> = module
        .functions
        .iter()
        .map(|f| f.params.iter().map(|p| p.mode).collect())
        .collect();

    for idx in 0..num_fns {
        let f = &mut module.functions[idx];
        insert_rc_in_function(f, &callee_modes);
    }
}

fn fn_has_any_rc_value(f: &IrFunction) -> bool {
    if f.params.iter().any(|p| p.ty.is_rc()) || f.ret_ty.is_rc() {
        return true;
    }
    for bb in &f.blocks {
        if bb.params.iter().any(|(_, t)| t.is_rc()) {
            return true;
        }
        for inst in &bb.insts {
            if inst.defs().iter().any(|(_, t)| t.is_rc()) {
                return true;
            }
        }
    }
    false
}

fn insert_rc_in_function(f: &mut IrFunction, callee_modes: &[Vec<ParamMode>]) {
    if !fn_has_any_rc_value(f) {
        return;
    }

    // Collect SSA value types before edge splitting.
    let val_types = collect_value_types(f);

    // Step 1: Split `br_if` edges that target multi-predecessor blocks or pass RC edge args.
    split_br_if_edges(f, &val_types);

    let val_types = collect_value_types(f);
    let borrowed_params: HashSet<ValueId> = f
        .params
        .iter()
        .filter(|p| p.ty.is_rc() && p.mode == ParamMode::Borrowed)
        .map(|p| p.value)
        .collect();

    // Step 2: Compute exact backward liveness over RC values + predecessor lists.
    let n = f.blocks.len();
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (b_idx, bb) in f.blocks.iter().enumerate() {
        for succ in bb.terminator.successors() {
            preds[succ.0 as usize].push(b_idx);
        }
    }

    let mut live_in: Vec<HashSet<ValueId>> = vec![HashSet::new(); n];
    let mut live_out: Vec<HashSet<ValueId>> = vec![HashSet::new(); n];

    loop {
        let mut changed = false;
        for b_idx in (0..n).rev() {
            let bb = &f.blocks[b_idx];
            let mut out = HashSet::new();
            for succ in bb.terminator.successors() {
                out.extend(live_in[succ.0 as usize].iter().copied());
            }

            let mut cur = out.clone();
            for u in bb.terminator.used_values() {
                if val_types.get(&u).is_some_and(|t| t.is_rc()) {
                    cur.insert(u);
                }
            }
            for inst in bb.insts.iter().rev() {
                for (d, _) in inst.defs() {
                    cur.remove(&d);
                }
                for u in inst.used_values() {
                    if val_types.get(&u).is_some_and(|t| t.is_rc()) {
                        cur.insert(u);
                    }
                }
            }
            for &(pv, _) in &bb.params {
                cur.remove(&pv);
            }

            if out != live_out[b_idx] || cur != live_in[b_idx] {
                live_out[b_idx] = out;
                live_in[b_idx] = cur;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Step 3: Rewrite each block with exact `dup` and `drop` instructions.
    for b_idx in 0..n {
        let bb = &mut f.blocks[b_idx];

        // Compute `live_after_inst[i]` for every instruction and `live_after_entry`.
        let mut live_at_term = live_out[b_idx].clone();
        for u in bb.terminator.used_values() {
            if val_types.get(&u).is_some_and(|t| t.is_rc()) {
                live_at_term.insert(u);
            }
        }

        let mut live_after_inst: Vec<HashSet<ValueId>> = vec![HashSet::new(); bb.insts.len()];
        let mut cur = live_at_term.clone();
        for i in (0..bb.insts.len()).rev() {
            live_after_inst[i] = cur.clone();
            for (d, _) in bb.insts[i].defs() {
                cur.remove(&d);
            }
            for u in bb.insts[i].used_values() {
                if val_types.get(&u).is_some_and(|t| t.is_rc()) {
                    cur.insert(u);
                }
            }
        }
        let live_after_entry = cur;

        let mut new_insts = Vec::with_capacity(bb.insts.len() * 2);

        // 3a. Edge drops at entry of a `br_if` target (unique predecessor whose live_out had owned
        // values that are dead in this branch!).
        if b_idx > 0 && preds[b_idx].len() == 1 {
            let pred_idx = preds[b_idx][0];
            let mut edge_drops = BTreeSet::new();
            for &v in &live_out[pred_idx] {
                if !borrowed_params.contains(&v) && !live_in[b_idx].contains(&v) {
                    edge_drops.insert(v);
                }
            }
            for v in edge_drops {
                new_insts.push(IrInst::Drop {
                    val: v,
                    ty: val_types[&v].clone(),
                });
            }
        }

        // 3b. Drop any unused owned block parameters (including unused owned function params in bb0).
        let mut unused_params = BTreeSet::new();
        for &(pv, ref pty) in &bb.params {
            if pty.is_rc() && !borrowed_params.contains(&pv) && !live_after_entry.contains(&pv) {
                unused_params.insert(pv);
            }
        }
        for pv in unused_params {
            new_insts.push(IrInst::Drop {
                val: pv,
                ty: val_types[&pv].clone(),
            });
        }

        // 3c. Process every instruction with exact pre-dups and post-drops.
        let old_insts = std::mem::take(&mut bb.insts);
        for (i_idx, inst) in old_insts.into_iter().enumerate() {
            let live_after = &live_after_inst[i_idx];
            let uses = operand_uses_with_callee_modes(&inst, callee_modes);
            let rc_uses: Vec<(ValueId, ParamMode)> = uses
                .into_iter()
                .filter(|(v, _)| val_types.get(v).is_some_and(|t| t.is_rc()))
                .collect();

            let mut consumed: HashSet<ValueId> = HashSet::new();
            for (k, &(u, mode)) in rc_uses.iter().enumerate() {
                if mode == ParamMode::Owned {
                    let used_later_in_inst = rc_uses[k + 1..].iter().any(|&(v, _)| v == u);
                    let needed_after =
                        used_later_in_inst || live_after.contains(&u) || consumed.contains(&u);
                    if borrowed_params.contains(&u) || needed_after {
                        new_insts.push(IrInst::Dup {
                            val: u,
                            ty: val_types[&u].clone(),
                        });
                    } else {
                        consumed.insert(u);
                    }
                }
            }

            // Mark after duplicating any still-live sender alias. The final
            // operand of a transferring operation is always the owned packet.
            if let IrInst::CtorCall {
                op: bf_hir::CtorOp::Concurrent(_),
                args,
                ..
            } = &inst
                && let Some(&(val, ParamMode::Owned)) = rc_uses.last()
                && args.last() == Some(&val)
            {
                new_insts.push(IrInst::MarkShared {
                    val,
                    ty: val_types[&val].clone(),
                });
            }
            let defs = inst.defs();
            new_insts.push(inst);

            // Drop any owned RC operands that were only borrowed and are now dead.
            let mut post_drops = BTreeSet::new();
            for &(u, _) in &rc_uses {
                if !borrowed_params.contains(&u)
                    && !live_after.contains(&u)
                    && !consumed.contains(&u)
                {
                    post_drops.insert(u);
                }
            }
            // Drop any newly defined RC values that are never used.
            for (d, dty) in defs {
                if dty.is_rc() && !live_after.contains(&d) {
                    post_drops.insert(d);
                }
            }
            for v in post_drops {
                new_insts.push(IrInst::Drop {
                    val: v,
                    ty: val_types[&v].clone(),
                });
            }
        }

        // 3d. Process terminator (`Jump` edge args and `Return` values).
        match &bb.terminator {
            IrTerminator::Jump { target, args } => {
                let target_live_in = &live_in[target.0 as usize];
                let rc_args: Vec<ValueId> = args
                    .iter()
                    .copied()
                    .filter(|v| val_types.get(v).is_some_and(|t| t.is_rc()))
                    .collect();
                let mut consumed: HashSet<ValueId> = HashSet::new();
                for (k, &a) in rc_args.iter().enumerate() {
                    let used_later = rc_args[k + 1..].contains(&a)
                        || target_live_in.contains(&a)
                        || consumed.contains(&a);
                    if borrowed_params.contains(&a) || used_later {
                        new_insts.push(IrInst::Dup {
                            val: a,
                            ty: val_types[&a].clone(),
                        });
                    } else {
                        consumed.insert(a);
                    }
                }
                // Drop any owned value that was live at terminator (not passed/needed in target).
                let mut term_drops = BTreeSet::new();
                for &v in &live_at_term {
                    if !borrowed_params.contains(&v)
                        && !target_live_in.contains(&v)
                        && !consumed.contains(&v)
                    {
                        term_drops.insert(v);
                    }
                }
                for v in term_drops {
                    new_insts.push(IrInst::Drop {
                        val: v,
                        ty: val_types[&v].clone(),
                    });
                }
            }
            IrTerminator::Return { val, mut_outs } => {
                let mut rc_rets = Vec::new();
                if let Some(v) = val
                    && val_types.get(v).is_some_and(|t| t.is_rc())
                {
                    rc_rets.push(*v);
                }
                for v in mut_outs {
                    if val_types.get(v).is_some_and(|t| t.is_rc()) {
                        rc_rets.push(*v);
                    }
                }
                let mut consumed = HashSet::new();
                for (k, &r) in rc_rets.iter().enumerate() {
                    let used_later = rc_rets[k + 1..].contains(&r) || consumed.contains(&r);
                    if borrowed_params.contains(&r) || used_later {
                        new_insts.push(IrInst::Dup {
                            val: r,
                            ty: val_types[&r].clone(),
                        });
                    } else {
                        consumed.insert(r);
                    }
                }
            }
            IrTerminator::BrIf { .. } | IrTerminator::Unreachable => {}
        }

        // Nullable weak values use the same zero-handle niche. Aggregate
        // fields are handled recursively by their runtime type descriptors.
        let weak = |ty: &IrType| {
            matches!(ty, IrType::Weak(_))
                || matches!(ty, IrType::Nullable(t) if matches!(**t, IrType::Weak(_)))
        };
        for inst in &mut new_insts {
            match inst {
                IrInst::Dup { val, ty } if weak(ty) => {
                    *inst = IrInst::WeakDup {
                        val: *val,
                        ty: ty.clone(),
                    }
                }
                IrInst::Drop { val, ty } if weak(ty) => {
                    *inst = IrInst::WeakDrop {
                        val: *val,
                        ty: ty.clone(),
                    }
                }
                _ => {}
            }
        }
        bb.insts = new_insts;
    }
}

fn collect_value_types(f: &IrFunction) -> HashMap<ValueId, IrType> {
    let mut map = HashMap::new();
    for bb in &f.blocks {
        for (v, ty) in &bb.params {
            map.insert(*v, ty.clone());
        }
        for inst in &bb.insts {
            for (v, ty) in inst.defs() {
                map.insert(v, ty);
            }
        }
    }
    map
}

/// Splits any `br_if` outgoing edge targeting a block with >1 incoming edges or carrying RC edge args.
fn split_br_if_edges(f: &mut IrFunction, val_types: &HashMap<ValueId, IrType>) {
    let mut in_degree = vec![0usize; f.blocks.len()];
    for bb in &f.blocks {
        for succ in bb.terminator.successors() {
            in_degree[succ.0 as usize] += 1;
        }
    }

    let orig_len = f.blocks.len();
    for b_idx in 0..orig_len {
        let split_info = match &f.blocks[b_idx].terminator {
            IrTerminator::BrIf {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } => {
                let then_has_rc_arg = then_args
                    .iter()
                    .any(|v| val_types.get(v).is_some_and(|t| t.is_rc()));
                let else_has_rc_arg = else_args
                    .iter()
                    .any(|v| val_types.get(v).is_some_and(|t| t.is_rc()));
                let split_then = in_degree[then_bb.0 as usize] > 1 || then_has_rc_arg;
                let split_else = in_degree[else_bb.0 as usize] > 1 || else_has_rc_arg;
                Some((
                    split_then,
                    *then_bb,
                    then_args.clone(),
                    split_else,
                    *else_bb,
                    else_args.clone(),
                ))
            }
            _ => None,
        };

        let Some((split_then, then_bb, then_args, split_else, else_bb, else_args)) = split_info
        else {
            continue;
        };

        let mut new_then = None;
        if split_then {
            let id = BlockId(f.blocks.len() as u32);
            f.blocks.push(IrBlock {
                id,
                params: Vec::new(),
                insts: Vec::new(),
                terminator: IrTerminator::Jump {
                    target: then_bb,
                    args: then_args,
                },
            });
            new_then = Some(id);
        }

        let mut new_else = None;
        if split_else {
            let id = BlockId(f.blocks.len() as u32);
            f.blocks.push(IrBlock {
                id,
                params: Vec::new(),
                insts: Vec::new(),
                terminator: IrTerminator::Jump {
                    target: else_bb,
                    args: else_args,
                },
            });
            new_else = Some(id);
        }

        if let IrTerminator::BrIf {
            then_bb: tb,
            then_args: ta,
            else_bb: eb,
            else_args: ea,
            ..
        } = &mut f.blocks[b_idx].terminator
        {
            if let Some(id) = new_then {
                *tb = id;
                ta.clear();
            }
            if let Some(id) = new_else {
                *eb = id;
                ea.clear();
            }
        }
    }
}

fn operand_uses_with_callee_modes(
    inst: &IrInst,
    callee_modes: &[Vec<ParamMode>],
) -> Vec<(ValueId, ParamMode)> {
    if let IrInst::Call {
        callee_idx, args, ..
    } = inst
    {
        return args
            .iter()
            .enumerate()
            .map(|(i, &a)| {
                let mode = callee_modes
                    .get(*callee_idx)
                    .and_then(|m| m.get(i))
                    .copied()
                    .unwrap_or(ParamMode::Owned);
                (a, mode)
            })
            .collect();
    }
    // Dummy empty module suffices for all non-Call instructions.
    static EMPTY_MOD: std::sync::OnceLock<IrModule> = std::sync::OnceLock::new();
    let m = EMPTY_MOD.get_or_init(|| IrModule {
        type_defs: Vec::new(),
        const_table: Vec::new(),
        functions: Vec::new(),
        main_fn: None,
        expect_exit_thunks: Vec::new(),
        string_table: Vec::new(),
        bytes_table: Vec::new(),
    });
    inst.operand_uses(m)
}
