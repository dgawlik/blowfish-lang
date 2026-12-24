//! Built-in Perceus SSA IR Verifier (`LANGUAGE.md §8.3`, `RUNTIME.md §6.2`).
//!
//! Validates that an [`IrModule`] or individual [`IrFunction`] satisfies the structural, typing,
//! dominance, reference-counting, and reuse-token invariants required by Stage 4 passes and
//! downstream code generation.
//!
//! # Checks Performed
//!
//! Always enforced (at every [`PerceusPass`]):
//! 1. **Structural integrity**: non-empty block list, entry block `bb0` with contiguous block IDs
//!    matching slice indices, entry-block parameter parity with [`IrFunction::params`], and valid
//!    jump targets.
//! 2. **SSA uniqueness**: every [`ValueId`] is defined at most once across all block parameters
//!    and instruction outputs.
//! 3. **Edge & signature matching**: exact block-parameter arity and type matching on every
//!    `jump` and `br_if` edge, plus `return` value and `mut_outs` alignment.
//! 4. **Instruction type soundness**: operand, cast, closure/vtable, weak-reference,
//!    reuse-token, `call`/`call_indirect`, and exclusive-handle alias checks.
//! 5. **Strict SSA dominance**: every reachable use is dominated by its definition, computed via
//!    the Cooper-Harvey-Kennedy iterative immediate-dominator algorithm.
//!
//! Additionally enforced at [`PerceusPass::PostRc`] and [`PerceusPass::PostFbip`] (provided the
//! checks above succeeded with no errors):
//! 6. **Perceus RC balance**: abstract ownership interpretation using [`IrInst::operand_uses`] as
//!    the single source of truth to catch use-after-drop, double-drop, dropping `borrowed`
//!    parameters, leaked `owned` values on return, and unbalanced RC counts across CFG joins.
//! 7. **Linear FBIP token pairing**: every `drop_reuse` token is consumed at most once and never
//!    leaked past its defining basic block by an `alloc_reuse*` instruction whose expected
//!    [`IrType::ReuseToken`] matches (type matching is checked in step 4; intra-block linearity
//!    is checked in step 7).
//!
//! # Role in the Pipeline
//!
//! - `bf-codegen` gates Cranelift compilation on [`verify_module`].
//! - `bf-cli` and Stage 4 tests use [`verify_module_at_pass`] / [`verify_function_at_pass`] to
//!   validate intermediate snapshots before and after RC insertion and FBIP optimization.

use crate::ir::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

/// A single invariant violation reported by the Perceus SSA IR verifier.
///
/// Verification functions collect as many errors as possible per function rather than failing on
/// the first issue, except where an earlier failure would produce cascading false positives (for
/// example, an empty block list aborts immediately, and RC/token verification is skipped if
/// structural, type, or dominance errors were found).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    /// Name of the [`IrFunction`] in which the violation was detected.
    pub fn_name: String,
    /// Human-readable description of the violated invariant, including block and value IDs.
    pub message: String,
}

impl fmt::Display for VerifyError {
    /// Formats the error with its enclosing function name for diagnostic reporting.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Perceus IR verifier error in `{}`: {}",
            self.fn_name, self.message
        )
    }
}

/// Verifies a full post-FBIP module (all SSA checks + Perceus RC balance + token pairing).
///
/// Equivalent to calling [`verify_module_at_pass`] with [`PerceusPass::PostFbip`].
///
/// # Arguments
/// * `module` - Complete Stage 4 IR module to validate before code generation.
///
/// # Returns
/// `Ok(())` if every function in `module` satisfies all verifier invariants.
///
/// # Errors
/// Returns all accumulated [`VerifyError`] entries across every function in `module`.
pub fn verify_module(module: &IrModule) -> Result<(), Vec<VerifyError>> {
    verify_module_at_pass(module, PerceusPass::PostFbip)
}

/// Verifies a module at a specific pipeline pass.
///
/// [`PerceusPass::PreRc`] and [`PerceusPass::PostBorrow`] check structural integrity, SSA
/// uniqueness, dominance, and instruction/edge typing. [`PerceusPass::PostRc`] and
/// [`PerceusPass::PostFbip`] additionally verify Perceus RC balance and linear FBIP reuse-token
/// pairing.
///
/// # Arguments
/// * `module` - Stage 4 IR module to validate.
/// * `pass` - Pipeline stage whose invariants the module is expected to satisfy.
///
/// # Returns
/// `Ok(())` if every function in `module` passes verification for `pass`.
///
/// # Errors
/// Returns all accumulated [`VerifyError`] entries across every function in `module`.
pub fn verify_module_at_pass(
    module: &IrModule,
    pass: PerceusPass,
) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    for f in &module.functions {
        if let Err(mut fn_errs) = verify_function_at_pass(f, module, pass) {
            errors.append(&mut fn_errs);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Verifies a single function assuming full post-FBIP invariants.
///
/// Equivalent to calling [`verify_function_at_pass`] with [`PerceusPass::PostFbip`].
///
/// # Arguments
/// * `f` - Function to verify.
/// * `module` - Enclosing module providing callee signatures, constant table entries, and
///   ownership metadata for [`IrInst::operand_uses`].
///
/// # Returns
/// `Ok(())` if `f` satisfies all post-FBIP verifier invariants.
///
/// # Errors
/// Returns all [`VerifyError`] entries detected in `f`.
pub fn verify_function(f: &IrFunction, module: &IrModule) -> Result<(), Vec<VerifyError>> {
    verify_function_at_pass(f, module, PerceusPass::PostFbip)
}

/// Verifies a single function against the invariants required at `pass`.
///
/// Runs five phases in order:
/// 1. Block ID contiguity and entry-block (`bb0`) signature parity.
/// 2. Global SSA definition collection and duplicate [`ValueId`] detection.
/// 3. Reachability (RPO) and immediate-dominator computation over blocks reachable from `bb0`.
/// 4. Per-instruction dominance, operand/vtable/call typing, terminator typing, and edge arity/type
///    verification across all reachable blocks.
/// 5. Abstract Perceus RC-balance and linear reuse-token verification via [`verify_rc_and_tokens`]
///    when `pass` is [`PerceusPass::PostRc`] or [`PerceusPass::PostFbip`] and phases 1–4 reported
///    no errors.
///
/// Unreachable blocks are still checked for block ID contiguity and duplicate SSA definitions
/// (phases 1–2), but dominance, typing, and RC checks only walk blocks reachable from `bb0`.
///
/// # Arguments
/// * `f` - Function to verify.
/// * `module` - Enclosing module providing callee signatures, closure/vtable targets, constant
///   table entries, and [`IrInst::operand_uses`] metadata.
/// * `pass` - Pipeline stage governing whether RC balance and reuse-token checks are executed.
///
/// # Returns
/// `Ok(())` if `f` satisfies every applicable invariant for `pass`.
///
/// # Errors
/// Returns all [`VerifyError`] entries detected in `f`.
pub fn verify_function_at_pass(
    f: &IrFunction,
    module: &IrModule,
    pass: PerceusPass,
) -> Result<(), Vec<VerifyError>> {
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
    // Maps each ValueId to `(block_idx, inst_idx_or_none_for_block_param, ty)`.
    let mut defs: HashMap<ValueId, (usize, Option<usize>, IrType)> = HashMap::new();
    for (b_idx, bb) in f.blocks.iter().enumerate() {
        for (v, ty) in &bb.params {
            if defs.insert(*v, (b_idx, None, ty.clone())).is_some() {
                err(format!("duplicate SSA definition of {v} in {}", bb.id));
            }
        }
        for (i_idx, inst) in bb.insts.iter().enumerate() {
            for (v, ty) in inst.defs() {
                if defs.insert(v, (b_idx, Some(i_idx), ty)).is_some() {
                    err(format!("duplicate SSA definition of {v} in {}", bb.id));
                }
            }
        }
    }

    // 3. Compute reachability and exact dominator tree over reachable blocks.
    let n = f.blocks.len();
    let (rpo, rpo_pos, preds) = compute_rpo_and_preds(f);
    let idom = compute_dominators(n, &rpo, &rpo_pos, &preds);

    // Walks immediate-dominator links upward from `use_bb` until reaching `def_bb` or root `bb0`.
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
                            // Within the same block, block params (`None`) dominate all instructions;
                            // instruction defs (`Some(d_i)`) must strictly precede the using instruction.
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

            // Type-check key instruction operands.
            match inst {
                IrInst::MarkShared { val, ty } => {
                    // A later use of the same handle in this block proves an
                    // external alias. Indirect graphs are checked at publication.
                    // If `val` is a closure constructed in this module, also check its captured
                    // exclusive handles since sharing the closure transfers them as well.
                    let mut roots = vec![(*val, ty)];
                    if let Some((b, Some(i), _)) = defs.get(val)
                        && let IrInst::MakeClosure { captures, .. } = &f.blocks[*b].insts[*i]
                    {
                        roots.extend(captures.iter().map(|(v, t)| (*v, t)));
                    }
                    for (v, t) in roots {
                        // Skip `i_idx` (this `MarkShared`) and `i_idx + 1` (the immediately
                        // following transfer instruction consuming the published value).
                        if matches!(t, IrType::Handle(k, ..) if k.is_exclusive())
                            && bb
                                .insts
                                .iter()
                                .skip(i_idx + 2)
                                .any(|next| next.used_values().contains(&v))
                        {
                            err(format!(
                                "E_ALIASED_HANDLE: {v} remains live after transfer in {}",
                                bb.id
                            ));
                        }
                    }
                    if !ty.is_rc() || defs.get(val).is_some_and(|(_, _, actual)| actual != ty) {
                        err(format!(
                            "invalid mark_shared descriptor for {val} in {}",
                            bb.id
                        ));
                    }
                }
                IrInst::WeakNew { val, target, .. } | IrInst::WeakUpgrade { val, target, .. } => {
                    // Only heap-managed reference-counted targets supporting weak control blocks
                    // are permitted in weak operations.
                    let allowed = matches!(
                        target,
                        IrType::Str
                            | IrType::DynArray(_)
                            | IrType::RawVal(_)
                            | IrType::Handle(bf_hir::HandleKind::Thread, ..)
                            | IrType::Dyn(_)
                    );
                    let expected = if matches!(inst, IrInst::WeakNew { .. }) {
                        target.clone()
                    } else {
                        IrType::Weak(Box::new(target.clone()))
                    };
                    if !allowed || defs.get(val).is_some_and(|(_, _, ty)| ty != &expected) {
                        err(format!(
                            "invalid weak operation in {} on {val}, expected {expected}",
                            bb.id
                        ));
                    }
                }
                IrInst::WeakIsAlive { val, .. } => {
                    if !matches!(defs.get(val), Some((_, _, IrType::Weak(_)))) {
                        err(format!("weak_is_alive requires a weak handle in {}", bb.id));
                    }
                }
                IrInst::WeakDup { val, ty } | IrInst::WeakDrop { val, ty } => {
                    // Weak RC ops accept both bare `Weak<T>` and nullable `Weak<T>?` (null is a no-op).
                    let valid = matches!(ty, IrType::Weak(_))
                        || matches!(ty, IrType::Nullable(t) if matches!(**t, IrType::Weak(_)));
                    if !valid || defs.get(val).is_some_and(|(_, _, actual)| actual != ty) {
                        err(format!("invalid weak RC operation on {val} in {}", bb.id));
                    }
                }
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
                IrInst::Binary { ty, lhs, rhs, .. } | IrInst::Cmp { ty, lhs, rhs, .. } => {
                    if let Some((_, _, lty)) = defs.get(lhs)
                        && lty != ty
                    {
                        err(format!(
                            "binary/cmp lhs in {} expects {ty}, found {lty}",
                            bb.id
                        ));
                    }
                    if let Some((_, _, rty)) = defs.get(rhs)
                        && rty != ty
                    {
                        err(format!(
                            "binary/cmp rhs in {} expects {ty}, found {rty}",
                            bb.id
                        ));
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
                IrInst::AllocReuse {
                    token, elem_ty, ..
                } => {
                    if let Some((_, _, tty)) = defs.get(token) {
                        let expected = IrType::ReuseToken(Box::new(IrType::RawVal(Box::new(
                            elem_ty.clone(),
                        ))));
                        if *tty != expected {
                            err(format!(
                                "alloc_reuse token in {} has type {tty}, expected {expected}",
                                bb.id
                            ));
                        }
                    }
                }
                IrInst::AllocReuseRecord { token, ty, .. }
                | IrInst::AllocReuseVariant { token, ty, .. }
                | IrInst::AllocReuseArray { token, ty, .. } => {
                    if let Some((_, _, tty)) = defs.get(token) {
                        let expected = IrType::ReuseToken(Box::new(ty.clone()));
                        if *tty != expected {
                            err(format!(
                                "alloc_reuse token in {} has type {tty}, expected {expected}",
                                bb.id
                            ));
                        }
                    }
                }
                IrInst::Call {
                    callee_idx,
                    args,
                    mut_outs,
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
                        if mut_outs.len() != callee.mut_param_indices.len() {
                            err(format!(
                                "call to `{}` in {} expects {} mut_outs, found {}",
                                callee.name,
                                bb.id,
                                callee.mut_param_indices.len(),
                                mut_outs.len()
                            ));
                        }
                        if *ret_ty != callee.ret_ty {
                            err(format!(
                                "call to `{}` in {} has return type {ret_ty}, callee returns {}",
                                callee.name, bb.id, callee.ret_ty
                            ));
                        }
                    } else {
                        err(format!(
                            "call in {} references invalid callee index {callee_idx}",
                            bb.id
                        ));
                    }
                }
                IrInst::CallIndirect {
                    callee,
                    callee_ty,
                    slot,
                    args,
                    arg_tys,
                    ret_ty,
                    ..
                } => {
                    if let Some((_, _, cty)) = defs.get(callee) {
                        if cty != callee_ty {
                            err(format!(
                                "call_indirect callee in {} has type {cty}, expected {callee_ty}",
                                bb.id
                            ));
                        }
                        // Dynamic trait-object dispatch uses a vtable slot index rather than a
                        // statically known `IrType::Fn` signature.
                        if matches!(cty, IrType::Dyn(_)) && slot.is_some() {
                            if args.len() != arg_tys.len() {
                                err(format!("invalid dynamic arguments in {}", bb.id));
                            }
                        } else if let IrType::Fn { params, ret } = cty {
                            if args.len() != params.len() || arg_tys.len() != params.len() {
                                err(format!(
                                    "call_indirect in {} passes {} args, expects {}",
                                    bb.id,
                                    args.len(),
                                    params.len()
                                ));
                            } else {
                                for (a, pty) in args.iter().zip(params.iter()) {
                                    if let Some((_, _, aty)) = defs.get(a)
                                        && aty != pty
                                    {
                                        err(format!(
                                            "call_indirect in {} passes {aty}, expects {pty}",
                                            bb.id
                                        ));
                                    }
                                }
                            }
                            if ret.as_ref() != ret_ty {
                                err(format!(
                                    "call_indirect in {} has return type {ret_ty}, callee returns {ret}",
                                    bb.id
                                ));
                            }
                        } else {
                            err(format!(
                                "call_indirect callee in {} is not a function type: {cty}",
                                bb.id
                            ));
                        }
                    }
                }
                IrInst::MakeArrayRepeat {
                    elem_ty, elem, ..
                } => {
                    if let Some((_, _, ety)) = defs.get(elem)
                        && ety != elem_ty
                    {
                        err(format!(
                            "make_array_repeat elem in {} has type {ety}, expected {elem_ty}",
                            bb.id
                        ));
                    }
                }
                IrInst::MakeClosure {
                    fn_idx,
                    captures,
                    vtable,
                    ty,
                    ..
                } => {
                    // `Dyn` values must carry a vtable wrapping a single receiver capture, with
                    // valid const-table metadata and all method entries pointing to closure ABIs
                    // starting with `fn_idx`.
                    if let Some((meta, methods)) = vtable {
                        if !matches!(ty, IrType::Dyn(_))
                            || captures.len() != 1
                            || module.const_table.get(*meta).is_none()
                            || methods.first() != Some(fn_idx)
                            || methods
                                .iter()
                                .any(|idx| module.functions.get(*idx).is_none_or(|f| !f.is_closure))
                        {
                            err(format!("invalid dynamic vtable in {}", bb.id));
                        }
                    } else if matches!(ty, IrType::Dyn(_)) {
                        err(format!("missing dynamic vtable in {}", bb.id));
                    }
                    if let Some(target) = module.functions.get(*fn_idx) {
                        if !target.is_closure {
                            err(format!(
                                "make_closure in {} targets non-closure fn `{}`",
                                bb.id, target.name
                            ));
                        }
                        for (cval, cty) in captures {
                            if let Some((_, _, actual)) = defs.get(cval)
                                && actual != cty
                            {
                                err(format!(
                                    "make_closure capture in {} has type {actual}, expected {cty}",
                                    bb.id
                                ));
                            }
                        }
                    } else {
                        err(format!(
                            "make_closure in {} references invalid fn index {fn_idx}",
                            bb.id
                        ));
                    }
                }
                IrInst::FnValue { fn_idx, .. } => {
                    if let Some(target) = module.functions.get(*fn_idx) {
                        if !target.is_closure {
                            err(format!(
                                "fn_value in {} targets non-closure adapter `{}`",
                                bb.id, target.name
                            ));
                        }
                    } else {
                        err(format!(
                            "fn_value in {} references invalid fn index {fn_idx}",
                            bb.id
                        ));
                    }
                }
                IrInst::LoadCapture { env, .. } => {
                    if let Some((_, _, ety)) = defs.get(env)
                        && *ety != IrType::ClosureEnv
                    {
                        err(format!(
                            "load_capture env in {} has type {ety}, expected closure_env",
                            bb.id
                        ));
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

        if let IrTerminator::BrIf { cond, .. } = &bb.terminator
            && let Some((_, _, cty)) = defs.get(cond)
            && *cty != IrType::Bool
        {
            err(format!(
                "br_if condition in {} must be bool, found {cty}",
                bb.id
            ));
        }

        // Validates that a CFG edge targets an existing block and matches its parameter arity/types.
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
            IrTerminator::Return { val, mut_outs } => {
                drop(check_edge);
                if mut_outs.len() != f.mut_param_indices.len() {
                    err(format!(
                        "return in {} supplies {} mut_outs, function has {} mut params",
                        bb.id,
                        mut_outs.len(),
                        f.mut_param_indices.len()
                    ));
                } else {
                    for (mv, &p_idx) in mut_outs.iter().zip(&f.mut_param_indices) {
                        if let Some((_, _, mty)) = defs.get(mv)
                            && *mty != f.params[p_idx].ty
                        {
                            err(format!(
                                "return mut_out {mv} in {} has type {mty}, expected {}",
                                bb.id, f.params[p_idx].ty
                            ));
                        }
                    }
                }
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

    // 5. Perceus RC balance & linear FBIP reuse token verification (`post-rc` & `post-fbip`).
    // Skipped if earlier phases failed so undefined values or bad edges do not trigger spurious RC errors.
    if errors.is_empty() && matches!(pass, PerceusPass::PostRc | PerceusPass::PostFbip) {
        verify_rc_and_tokens(f, module, &defs, &mut errors);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Abstract ownership interpreter verifying exact Perceus RC balance and linear reuse-token pairing.
///
/// Propagates an exact per-block map of live owned reference counts (`ValueId -> count`) over the
/// CFG reachable from `bb0` via a BFS worklist. Because Perceus requires identical owned sets on
/// every incoming path to a join block (not a lattice join), each reachable block is simulated once
/// and subsequent incoming edges are checked for exact [`BTreeMap`] equality.
///
/// Reuse tokens created by [`IrInst::DropReuse`] are tracked in an intra-block `HashSet` and must
/// be consumed exactly once before the block ends by [`IrInst::AllocReuse`],
/// [`IrInst::AllocReuseRecord`], or [`IrInst::AllocReuseVariant`].
///
/// # Arguments
/// * `f` - Function being verified (must already have passed phases 1–4 of [`verify_function_at_pass`]).
/// * `module` - Enclosing module queried by [`IrInst::operand_uses`] for callee parameter modes.
/// * `defs` - Precomputed SSA definition table mapping each [`ValueId`] to its defining location and type.
/// * `errors` - Accumulator to which any RC-balance or reuse-token errors are appended.
fn verify_rc_and_tokens(
    f: &IrFunction,
    module: &IrModule,
    defs: &HashMap<ValueId, (usize, Option<usize>, IrType)>,
    errors: &mut Vec<VerifyError>,
) {
    let mut err = |msg: String| {
        errors.push(VerifyError {
            fn_name: f.name.clone(),
            message: msg,
        });
    };

    let borrowed_params: HashSet<ValueId> = f
        .params
        .iter()
        .filter(|p| p.ty.is_rc() && p.mode == ParamMode::Borrowed)
        .map(|p| p.value)
        .collect();

    let is_rc = |v: ValueId| defs.get(&v).is_some_and(|(_, _, t)| t.is_rc());

    // Abstract state entering each block: map of `ValueId -> owned_count`.
    // Zero-count entries are removed so `BTreeMap` equality directly checks exact RC balance at joins.
    let mut entry_states: Vec<Option<BTreeMap<ValueId, i32>>> = vec![None; f.blocks.len()];
    let mut init_state = BTreeMap::new();
    for p in &f.params {
        if p.ty.is_rc() && p.mode == ParamMode::Owned {
            init_state.insert(p.value, 1);
        }
    }
    entry_states[0] = Some(init_state);

    let mut worklist = VecDeque::new();
    worklist.push_back(0usize);

    while let Some(b_idx) = worklist.pop_front() {
        let mut owned = entry_states[b_idx].clone().unwrap();
        let mut live_tokens: HashSet<ValueId> = HashSet::new();
        let bb = &f.blocks[b_idx];

        let dec_owned = |owned: &mut BTreeMap<ValueId, i32>, v: ValueId| -> Result<(), String> {
            let cur = owned.get(&v).copied().unwrap_or(0);
            if cur <= 0 {
                return Err(format!("use-after-drop or move of unowned/borrowed value {v}"));
            }
            if cur == 1 {
                owned.remove(&v);
            } else {
                owned.insert(v, cur - 1);
            }
            Ok(())
        };

        let check_readable = |owned: &BTreeMap<ValueId, i32>, v: ValueId| -> Result<(), String> {
            // Borrowed parameters remain readable for the duration of the function even when the
            // caller retains ownership (`owned` count is 0).
            if borrowed_params.contains(&v) {
                return Ok(());
            }
            if owned.get(&v).copied().unwrap_or(0) <= 0 {
                return Err(format!("use-after-drop of RC value {v}"));
            }
            Ok(())
        };

        for inst in &bb.insts {
            match inst {
                IrInst::WeakDup { val, .. } | IrInst::Dup { val, .. } => {
                    if is_rc(*val) {
                        if let Err(e) = check_readable(&owned, *val) {
                            err(format!("{} in {}", e, bb.id));
                        } else {
                            *owned.entry(*val).or_insert(0) += 1;
                        }
                    }
                }
                IrInst::WeakDrop { val, .. } | IrInst::Drop { val, .. } => {
                    if is_rc(*val) {
                        // Dropping a borrowed parameter is forbidden unless an explicit `dup` first
                        // produced an owned copy (`owned[val] > 0`).
                        if borrowed_params.contains(val) && owned.get(val).copied().unwrap_or(0) == 0
                        {
                            err(format!(
                                "RC error in {}: cannot drop borrowed parameter {val}",
                                bb.id
                            ));
                        } else if let Err(e) = dec_owned(&mut owned, *val) {
                            err(format!("RC error in {} (double-drop / drop after move): {e}", bb.id));
                        }
                    }
                }
                IrInst::DropReuse { dst, val, .. } => {
                    if is_rc(*val) {
                        if borrowed_params.contains(val) && owned.get(val).copied().unwrap_or(0) == 0
                        {
                            err(format!(
                                "RC error in {}: cannot drop_reuse borrowed parameter {val}",
                                bb.id
                            ));
                        } else if let Err(e) = dec_owned(&mut owned, *val) {
                            err(format!("RC error in {} (drop_reuse): {e}", bb.id));
                        }
                    }
                    live_tokens.insert(*dst);
                }
                IrInst::AllocReuse { dst, token, val, .. } => {
                    if !live_tokens.remove(token) {
                        err(format!(
                            "FBIP token error in {}: alloc_reuse consumes invalid or already-used token {token}",
                            bb.id
                        ));
                    }
                    if is_rc(*val)
                        && let Err(e) = dec_owned(&mut owned, *val)
                    {
                        err(format!("RC error in {} (alloc_reuse val): {e}", bb.id));
                    }
                    *owned.entry(*dst).or_insert(0) += 1;
                }
                IrInst::AllocReuseRecord {
                    dst, token, fields, ..
                } => {
                    if !live_tokens.remove(token) {
                        err(format!(
                            "FBIP token error in {}: alloc_reuse_record consumes invalid or already-used token {token}",
                            bb.id
                        ));
                    }
                    for &(fv, _) in fields {
                        if is_rc(fv)
                            && let Err(e) = dec_owned(&mut owned, fv)
                        {
                            err(format!("RC error in {} (alloc_reuse_record field): {e}", bb.id));
                        }
                    }
                    *owned.entry(*dst).or_insert(0) += 1;
                }
                IrInst::AllocReuseVariant {
                    dst,
                    token,
                    payloads,
                    ..
                } => {
                    if !live_tokens.remove(token) {
                        err(format!(
                            "FBIP token error in {}: alloc_reuse_variant consumes invalid or already-used token {token}",
                            bb.id
                        ));
                    }
                    for &(pv, _) in payloads {
                        if is_rc(pv)
                            && let Err(e) = dec_owned(&mut owned, pv)
                        {
                            err(format!(
                                "RC error in {} (alloc_reuse_variant payload): {e}",
                                bb.id
                            ));
                        }
                    }
                    *owned.entry(*dst).or_insert(0) += 1;
                }
                IrInst::AllocReuseArray {
                    dst, token, val, ..
                } => {
                    if !live_tokens.remove(token) {
                        err(format!(
                            "FBIP token error in {}: alloc_reuse_array consumes invalid or already-used token {token}",
                            bb.id
                        ));
                    }
                    if is_rc(*val)
                        && let Err(e) = dec_owned(&mut owned, *val)
                    {
                        err(format!("RC error in {} (alloc_reuse_array val): {e}", bb.id));
                    }
                    *owned.entry(*dst).or_insert(0) += 1;
                }
                _ => {
                    // Check all operand uses according to single-source-of-truth `operand_uses`.
                    for (u, mode) in inst.operand_uses(module) {
                        if !is_rc(u) {
                            continue;
                        }
                        match mode {
                            ParamMode::Borrowed => {
                                if let Err(e) = check_readable(&owned, u) {
                                    err(format!("RC error in {}: {e}", bb.id));
                                }
                            }
                            ParamMode::Owned => {
                                if let Err(e) = dec_owned(&mut owned, u) {
                                    err(format!("RC error in {}: {e}", bb.id));
                                }
                            }
                        }
                    }
                    // Newly defined RC values start with owned count +1.
                    for (d, dty) in inst.defs() {
                        if dty.is_rc() {
                            *owned.entry(d).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        // Reuse tokens are strictly intra-block; any still live here cannot be freed or reused.
        if !live_tokens.is_empty() {
            err(format!(
                "FBIP token leak in {}: unconsumed reuse token(s) {:?}",
                bb.id, live_tokens
            ));
        }

        // Verify terminator consumption & propagate state to successors.
        // Edge arguments transfer ownership into the target block's matching parameters.
        let mut propagate_edge = |target: BlockId, args: &[ValueId], state: BTreeMap<ValueId, i32>| {
            let mut edge_state = state;
            for &a in args {
                if is_rc(a)
                    && let Err(e) = dec_owned(&mut edge_state, a)
                {
                    err(format!(
                        "RC error on edge {} -> {target}: {e}",
                        bb.id
                    ));
                }
            }
            let t_idx = target.0 as usize;
            for &(pv, ref pty) in &f.blocks[t_idx].params {
                if pty.is_rc() {
                    *edge_state.entry(pv).or_insert(0) += 1;
                }
            }
            match &entry_states[t_idx] {
                None => {
                    entry_states[t_idx] = Some(edge_state);
                    worklist.push_back(t_idx);
                }
                Some(prev) => {
                    if *prev != edge_state {
                        err(format!(
                            "unbalanced RC state across CFG join at {target} from {}: expected {:?}, got {:?}",
                            bb.id, prev, edge_state
                        ));
                    }
                }
            }
        };

        match &bb.terminator {
            IrTerminator::Jump { target, args } => {
                propagate_edge(*target, args, owned);
            }
            IrTerminator::BrIf {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } => {
                propagate_edge(*then_bb, then_args, owned.clone());
                propagate_edge(*else_bb, else_args, owned);
            }
            IrTerminator::Return { val, mut_outs } => {
                drop(propagate_edge);
                if let Some(rv) = val
                    && is_rc(*rv)
                    && let Err(e) = dec_owned(&mut owned, *rv)
                {
                    err(format!("RC error in {} return: {e}", bb.id));
                }
                for &mv in mut_outs {
                    if is_rc(mv)
                        && let Err(e) = dec_owned(&mut owned, mv)
                    {
                        err(format!("RC error in {} return mut_out: {e}", bb.id));
                    }
                }
                if !owned.is_empty() {
                    err(format!(
                        "RC leak at return in {}: unconsumed owned value(s) {:?}",
                        bb.id, owned
                    ));
                }
            }
            IrTerminator::Unreachable => {}
        }
    }
}

/// Computes reverse post-order (RPO) traversal from `bb0` and reachable predecessor lists.
///
/// Only edges emanating from blocks reachable from `bb0` are recorded in `preds`, ensuring
/// unreachable blocks cannot pollute dominator intersection in [`compute_dominators`].
///
/// # Arguments
/// * `f` - Function whose control-flow graph is traversed.
///
/// # Returns
/// A tuple `(rpo, rpo_pos, preds)` where:
/// - `rpo` lists reachable block indices in reverse post-order starting with `0`.
/// - `rpo_pos` maps each block index to `Some(position_in_rpo)` if reachable, or `None` otherwise.
/// - `preds` lists reachable predecessor block indices for each block.
fn compute_rpo_and_preds(f: &IrFunction) -> (Vec<usize>, Vec<Option<usize>>, Vec<Vec<usize>>) {
    let n = f.blocks.len();
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    let mut preds = vec![Vec::new(); n];

    /// Recursive depth-first traversal recording reachable CFG edges and post-order completion.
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

/// Computes immediate dominators using the Cooper, Harvey & Kennedy (2001) iterative algorithm.
///
/// # Arguments
/// * `n` - Total number of basic blocks in the function (including any unreachable blocks).
/// * `rpo` - Reachable block indices in reverse post-order from [`compute_rpo_and_preds`].
/// * `rpo_pos` - Inverse index mapping block indices to their position in `rpo`.
/// * `preds` - Reachable predecessor lists per block.
///
/// # Returns
/// A vector indexed by block index containing `Some(idom_idx)` for reachable blocks (with entry
/// block `0` mapped to itself as a sentinel) and `None` for unreachable blocks.
fn compute_dominators(
    n: usize,
    rpo: &[usize],
    rpo_pos: &[Option<usize>],
    preds: &[Vec<usize>],
) -> Vec<Option<usize>> {
    let mut idom: Vec<Option<usize>> = vec![None; n];
    // Sentinel self-loop on entry block `bb0` guarantees `intersect` terminates at the root.
    idom[0] = Some(0);

    // Finds the lowest common dominator of `b1` and `b2` by stepping the deeper RPO finger upward.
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
                // Ignore unvisited predecessors (such as back-edges) until a later iteration sets them.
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
