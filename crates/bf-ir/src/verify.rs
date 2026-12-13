//! Built-in Perceus SSA IR Verifier (LANGUAGE.md §8.3, RUNTIME.md §6.2).
//!
//! Verifies:
//! 1. Structural integrity (entry block `bb0`, contiguous block IDs, valid jump targets).
//! 2. Unique SSA value definitions.
//! 3. Exact block-parameter arity and type matching on every `jump` and `br_if` edge.
//! 4. Instruction operand and return type soundness.
//! 5. Strict SSA dominance computed via the Cooper-Harvey-Kennedy iterative dominator algorithm.

use crate::ir::*;
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub fn_name: String,
    pub message: String,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Perceus IR verifier error in `{}`: {}", self.fn_name, self.message)
    }
}

pub fn verify_module(module: &IrModule) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    for f in &module.functions {
        if let Err(mut fn_errs) = verify_function(f, module) {
            errors.append(&mut fn_errs);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn verify_function(f: &IrFunction, module: &IrModule) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    let mut err = |msg: String| {
        errors.push(VerifyError {
            fn_name: f.name.clone(),
            message: msg,
        });
    };

    if f.blocks.is_empty() {
        err("function has no basic blocks".into());
        return Err(errors);
    }

    // 1. Validate block IDs match indices and entry block matches function parameters.
    for (idx, bb) in f.blocks.iter().enumerate() {
        if bb.id.0 as usize != idx {
            err(format!("block at index {idx} has mismatched id {}", bb.id));
        }
    }
    let entry = &f.blocks[0];
    if entry.params.len() != f.params.len() {
        err(format!(
            "entry block bb0 has {} params, but function signature has {}",
            entry.params.len(),
            f.params.len()
        ));
    } else {
        for (i, ((bv, bty), fp)) in entry.params.iter().zip(&f.params).enumerate() {
            if *bv != fp.value || *bty != fp.ty {
                err(format!(
                    "entry param {i} mismatch: bb0 has ({bv}: {bty}), signature has ({}: {})",
                    fp.value, fp.ty
                ));
            }
        }
    }

    // 2. Collect all SSA definitions and detect duplicate ValueId definitions.
    // ValueDef records `(block_idx, inst_index_or_None_for_block_param, IrType)`.
    let mut defs: HashMap<ValueId, (usize, Option<usize>, IrType)> = HashMap::new();
    for (b_idx, bb) in f.blocks.iter().enumerate() {
        for (v, ty) in &bb.params {
            if defs.insert(*v, (b_idx, None, ty.clone())).is_some() {
                err(format!("duplicate SSA definition of {v} in {}", bb.id));
            }
        }
        for (i_idx, inst) in bb.insts.iter().enumerate() {
            let v = inst.dst();
            let ty = inst.result_ty();
            if defs.insert(v, (b_idx, Some(i_idx), ty)).is_some() {
                err(format!("duplicate SSA definition of {v} in {}", bb.id));
            }
        }
    }

    // 3. Compute reachability and exact dominator tree over reachable blocks.
    let n = f.blocks.len();
    let (rpo, rpo_pos, preds) = compute_rpo_and_preds(f);
    let idom = compute_dominators(n, &rpo, &rpo_pos, &preds);

    let dominates = |def_bb: usize, use_bb: usize| -> bool {
        if def_bb == use_bb {
            return true;
        }
        let mut cur = use_bb;
        while cur != 0 {
            match idom[cur] {
                Some(parent) => {
                    if parent == def_bb {
                        return true;
                    }
                    cur = parent;
                }
                None => return false,
            }
        }
        def_bb == 0
    };

    // 4. Verify dominance, operand types, and edge argument arity/types on every reachable block.
    let reachable_set: HashSet<usize> = rpo.iter().copied().collect();
    for &b_idx in &rpo {
        let bb = &f.blocks[b_idx];

        for (i_idx, inst) in bb.insts.iter().enumerate() {
            for used in inst.used_values() {
                match defs.get(&used) {
                    None => err(format!("use of undefined SSA value {used} in {}", bb.id)),
                    Some(&(def_bb, def_pos, _)) => {
                        if !reachable_set.contains(&def_bb) {
                            err(format!(
                                "value {used} used in {} is defined in unreachable bb{def_bb}",
                                bb.id
                            ));
                        } else if def_bb == b_idx {
                            if let Some(d_i) = def_pos
                                && d_i >= i_idx
                            {
                                err(format!(
                                    "SSA dominance violation in {}: {used} used at inst {i_idx} before def at inst {d_i}",
                                    bb.id
                                ));
                            }
                        } else if !dominates(def_bb, b_idx) {
                            err(format!(
                                "SSA dominance violation: def of {used} in bb{def_bb} does not dominate use in {}",
                                bb.id
                            ));
                        }
                    }
                }
            }

            // Type-check instruction operands.
            match inst {
                IrInst::Unary {
                    op, ty, operand, ..
                } => {
                    if let Some((_, _, op_ty)) = defs.get(operand)
                        && op_ty != ty
                    {
                        err(format!(
                            "unary {op:?} in {} expects operand type {ty}, found {op_ty}",
                            bb.id
                        ));
                    }
                }
                IrInst::Binary {
                    ty, lhs, rhs, ..
                }
                | IrInst::Cmp { ty, lhs, rhs, .. } => {
                    if let Some((_, _, lty)) = defs.get(lhs)
                        && lty != ty
                    {
                        err(format!("binary/cmp lhs in {} expects {ty}, found {lty}", bb.id));
                    }
                    if let Some((_, _, rty)) = defs.get(rhs)
                        && rty != ty
                    {
                        err(format!("binary/cmp rhs in {} expects {ty}, found {rty}", bb.id));
                    }
                }
                IrInst::Widen { from_ty, val, .. }
                | IrInst::TruncCast { from_ty, val, .. }
                | IrInst::TryCast { from_ty, val, .. } => {
                    if let Some((_, _, vty)) = defs.get(val)
                        && vty != from_ty
                    {
                        err(format!("cast in {} expects {from_ty}, found {vty}", bb.id));
                    }
                }
                IrInst::CheckedIsOk { val, .. } => {
                    if let Some((_, _, vty)) = defs.get(val)
                        && !matches!(vty, IrType::CheckedOverflow(_))
                    {
                        err(format!(
                            "checked_is_ok in {} expects checked<T>, found {vty}",
                            bb.id
                        ));
                    }
                }
                IrInst::CheckedUnwrap { inner_ty, val, .. } => {
                    if let Some((_, _, vty)) = defs.get(val) {
                        let expected = IrType::CheckedOverflow(Box::new(inner_ty.clone()));
                        if *vty != expected {
                            err(format!(
                                "checked_unwrap in {} expects {expected}, found {vty}",
                                bb.id
                            ));
                        }
                    }
                }
                IrInst::Call {
                    callee_idx,
                    args,
                    ret_ty,
                    ..
                } => {
                    if let Some(callee) = module.functions.get(*callee_idx) {
                        if args.len() != callee.params.len() {
                            err(format!(
                                "call to `{}` in {} passes {} args, expects {}",
                                callee.name,
                                bb.id,
                                args.len(),
                                callee.params.len()
                            ));
                        } else {
                            for (a, p) in args.iter().zip(&callee.params) {
                                if let Some((_, _, aty)) = defs.get(a)
                                    && *aty != p.ty
                                {
                                    err(format!(
                                        "call to `{}` in {} passes {aty}, expects {}",
                                        callee.name, bb.id, p.ty
                                    ));
                                }
                            }
                        }
                        if *ret_ty != callee.ret_ty {
                            err(format!(
                                "call to `{}` in {} has return type {ret_ty}, callee returns {}",
                                callee.name, bb.id, callee.ret_ty
                            ));
                        }
                    } else {
                        err(format!("call in {} references invalid callee index {callee_idx}", bb.id));
                    }
                }
                _ => {}
            }
        }

        // Verify terminator uses dominate the terminator.
        for used in bb.terminator.used_values() {
            match defs.get(&used) {
                None => err(format!(
                    "terminator in {} uses undefined SSA value {used}",
                    bb.id
                )),
                Some(&(def_bb, _, _)) => {
                    if !reachable_set.contains(&def_bb) || !dominates(def_bb, b_idx) {
                        err(format!(
                            "SSA dominance violation: def of {used} in bb{def_bb} does not dominate terminator of {}",
                            bb.id
                        ));
                    }
                }
            }
        }

        // Verify terminator edge arity, argument types, and return type.
        if let IrTerminator::BrIf { cond, .. } = &bb.terminator
            && let Some((_, _, cty)) = defs.get(cond)
            && *cty != IrType::Bool
        {
            err(format!(
                "br_if condition in {} must be bool, found {cty}",
                bb.id
            ));
        }

        let mut check_edge = |target: BlockId, args: &[ValueId]| {
            let Some(t_bb) = f.blocks.get(target.0 as usize) else {
                err(format!("edge from {} targets non-existent {target}", bb.id));
                return;
            };
            if args.len() != t_bb.params.len() {
                err(format!(
                    "edge {} -> {target} passes {} args, but {target} has {} params",
                    bb.id,
                    args.len(),
                    t_bb.params.len()
                ));
                return;
            }
            for (i, (a, (_, pty))) in args.iter().zip(&t_bb.params).enumerate() {
                if let Some((_, _, aty)) = defs.get(a)
                    && aty != pty
                {
                    err(format!(
                        "edge {} -> {target} arg {i} has type {aty}, expected {pty}",
                        bb.id
                    ));
                }
            }
        };

        match &bb.terminator {
            IrTerminator::Jump { target, args } => check_edge(*target, args),
            IrTerminator::BrIf {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } => {
                check_edge(*then_bb, then_args);
                check_edge(*else_bb, else_args);
            }
            IrTerminator::Return { val } => {
                drop(check_edge);
                match (&f.ret_ty, val) {
                    (IrType::Unit, None) => {}
                    (IrType::Unit, Some(v)) => {
                        if let Some((_, _, vty)) = defs.get(v)
                            && *vty != IrType::Unit
                        {
                            err(format!(
                                "return in {} has type {vty}, function returns unit",
                                bb.id
                            ));
                        }
                    }
                    (expected, Some(v)) => {
                        if let Some((_, _, vty)) = defs.get(v)
                            && vty != expected
                        {
                            err(format!(
                                "return in {} has type {vty}, function returns {expected}",
                                bb.id
                            ));
                        }
                    }
                    (expected, None) => {
                        err(format!(
                            "bare `return` in {} for function returning {expected}",
                            bb.id
                        ));
                    }
                }
            }
            IrTerminator::Unreachable => {}
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Computes reverse post-order (RPO) traversal from `bb0` and predecessor lists.
fn compute_rpo_and_preds(f: &IrFunction) -> (Vec<usize>, Vec<Option<usize>>, Vec<Vec<usize>>) {
    let n = f.blocks.len();
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    let mut preds = vec![Vec::new(); n];

    fn dfs(
        u: usize,
        f: &IrFunction,
        visited: &mut [bool],
        postorder: &mut Vec<usize>,
        preds: &mut [Vec<usize>],
    ) {
        visited[u] = true;
        for succ in f.blocks[u].terminator.successors() {
            let s = succ.0 as usize;
            if s < f.blocks.len() {
                preds[s].push(u);
                if !visited[s] {
                    dfs(s, f, visited, postorder, preds);
                }
            }
        }
        postorder.push(u);
    }

    dfs(0, f, &mut visited, &mut postorder, &mut preds);
    postorder.reverse();
    let mut rpo_pos = vec![None; n];
    for (pos, &b) in postorder.iter().enumerate() {
        rpo_pos[b] = Some(pos);
    }
    (postorder, rpo_pos, preds)
}

/// Cooper, Harvey & Kennedy (2001) iterative immediate-dominator algorithm.
fn compute_dominators(
    n: usize,
    rpo: &[usize],
    rpo_pos: &[Option<usize>],
    preds: &[Vec<usize>],
) -> Vec<Option<usize>> {
    let mut idom: Vec<Option<usize>> = vec![None; n];
    idom[0] = Some(0);

    let intersect = |mut b1: usize, mut b2: usize, idom: &[Option<usize>]| -> usize {
        while b1 != b2 {
            while rpo_pos[b1].unwrap() > rpo_pos[b2].unwrap() {
                b1 = idom[b1].unwrap();
            }
            while rpo_pos[b2].unwrap() > rpo_pos[b1].unwrap() {
                b2 = idom[b2].unwrap();
            }
        }
        b1
    };

    let mut changed = true;
    while changed {
        changed = false;
        for &b in rpo {
            if b == 0 {
                continue;
            }
            let mut new_idom: Option<usize> = None;
            for &p in &preds[b] {
                if idom[p].is_some() {
                    new_idom = Some(match new_idom {
                        None => p,
                        Some(cur) => intersect(p, cur, &idom),
                    });
                }
            }
            if idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }

    idom
}
