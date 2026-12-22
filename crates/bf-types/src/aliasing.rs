//! Disjoint-place and sibling-mutation aliasing checker (`LANGUAGE.md §3.6`).
//!
//! This module implements Pass 5 of `bf-types`, running immediately after monomorphization
//! ([`bf_hir::HirProgram`] construction) and before `bf-ir` lowers in-out `mut` calls and
//! copy-on-write projections. It enforces four static invariants at root-[`LocalId`] granularity:
//!
//! 1. **Disjoint `mut` arguments**: no root local may be passed as `mut` more than once in a
//!    single call (e.g. `swap(mut v, mut v)` or `v.op(mut v)`).
//! 2. **No sibling mutation**: no root local `P` may be mutated inside any sibling argument
//!    expression of a direct call, indirect call, or `mut self` method call that already takes
//!    `mut P` (e.g. `foo(mut b, { b.push(1); 0 })` or `b.push({ b.push(1); 2 })`), nor inside an
//!    index expression computing the `mut P` place itself.
//! 3. **No self-mutating assignment subexpressions**: no root local `P` may be mutated inside the
//!    RHS or index expressions of `P = rhs`, `P.field = rhs`, or `P[idx] = rhs`
//!    (e.g. `v[0] = { v.push(9); 42 }`).
//! 4. **Writable places only**: every in-out `mut` argument and `mut self` projection must be a
//!    chain of true field, tuple, or index projections rooted at the target [`LocalId`].
//!
//! Passing the same binding once as `mut` and once as read-only (`b.append(b)`, `f(mut x, x)`)
//! is explicitly ALLOWED — Perceus inserts a `dup` for the read copy first, triggering CoW
//! cleanly.
//!
//! # Diagnostics
//!
//! - `E_MUT_ALIAS`: emitted for overlapping `mut` places or sibling/self-referential mutations.
//! - `E_MUT_REQUIRED`: emitted when an in-out `mut` position is not a writable projection place.
//!
//! # Conservatism & Scope
//!
//! Aliasing is tracked per root [`LocalId`], so projections into distinct fields of the same root
//! local (e.g. `swap(mut p.a, mut p.b)`) are conservatively treated as overlapping. Mutation
//! collection only inspects syntactic mutations directly within the traversed HIR expression or
//! block; it does not recurse into separately lifted closure bodies.

use bf_diagnostics::{DiagnosticBag, Span};
use bf_hir::*;
use std::collections::HashMap;

/// Runs disjoint-place and sibling-mutation aliasing checks across an entire monomorphized program.
///
/// Traverses every lowered function body in [`HirProgram::functions`] as well as every isolated
/// test thunk in [`HirProgram::expect_exit_thunks`], reporting all violations into `diags`
/// without halting on the first error.
///
/// # Arguments
///
/// * `program` - The monomorphized Stage 3 HIR program produced by `bf-types`.
/// * `diags` - Diagnostic accumulator receiving any `E_MUT_ALIAS` or `E_MUT_REQUIRED` errors.
pub fn check_program_aliasing(program: &HirProgram, diags: &mut DiagnosticBag) {
    for f in &program.functions {
        check_block(&f.body, diags);
    }
    for t in &program.expect_exit_thunks {
        check_block(&t.body, diags);
    }
}

/// Validates that `expr` is a writable projection chain rooted at `root`.
///
/// Only actual projections ([`HirExprKind::FieldAccess`], [`HirExprKind::Index`], and
/// [`HirExprKind::TupleIndex`]) can be split and restored by `bf-ir` for copy-on-write in-out
/// write-back. Any other expression — in particular a user-defined `Index` getter call, which
/// returns a value rather than a writable reference — reports `E_MUT_REQUIRED`.
///
/// # Arguments
///
/// * `expr` - Candidate place expression to unwind to its base local.
/// * `root` - Expected [`LocalId`] at the base of the projection chain.
/// * `diags` - Diagnostic accumulator receiving `E_MUT_REQUIRED` on invalid places.
fn check_place(mut expr: &HirExpr, root: LocalId, diags: &mut DiagnosticBag) {
    loop {
        match &expr.kind {
            HirExprKind::FieldAccess { receiver, .. }
            | HirExprKind::Index { receiver, .. }
            | HirExprKind::TupleIndex { receiver, .. } => expr = receiver,
            HirExprKind::Local(id, _) if *id == root => return,
            _ => {
                diags.error(
                    "E_MUT_REQUIRED",
                    "mutation requires a writable place",
                    expr.span,
                );
                return;
            }
        }
    }
}

/// Checks every statement and optional trailing expression of a [`HirBlock`] for aliasing violations.
///
/// # Arguments
///
/// * `block` - Lexical block whose statements and tail expression are checked.
/// * `diags` - Diagnostic accumulator receiving any reported aliasing or place errors.
fn check_block(block: &HirBlock, diags: &mut DiagnosticBag) {
    for stmt in &block.stmts {
        check_stmt(stmt, diags);
    }
    if let Some(tail) = &block.tail {
        check_expr(tail, diags);
    }
}

/// Checks a single [`HirStmt`] for nested aliasing errors and self-referential assignment mutations.
///
/// For `Assign`, `FieldAssign`, and `IndexAssign`, this verifies that the target root local is
/// not mutated inside the assignment's RHS or any index expression in its LHS projection path.
/// All other statement forms simply recurse into their contained expressions and child blocks.
///
/// # Arguments
///
/// * `stmt` - Statement node to inspect.
/// * `diags` - Diagnostic accumulator receiving any `E_MUT_ALIAS` or `E_MUT_REQUIRED` errors.
fn check_stmt(stmt: &HirStmt, diags: &mut DiagnosticBag) {
    match stmt {
        HirStmt::Let { value, .. } | HirStmt::LetPat { value, .. } => check_expr(value, diags),
        HirStmt::Assign {
            id,
            name,
            value,
            span,
        } => {
            check_expr(value, diags);
            let mut mutated = HashMap::new();
            collect_mutated_in_expr(value, &mut mutated);
            if mutated.contains_key(id) {
                diags.error(
                    "E_MUT_ALIAS",
                    format!(
                        "cannot mutate `{name}` inside the RHS of an assignment to `{name}` (sibling mutation)"
                    ),
                    *span,
                );
            }
        }
        HirStmt::FieldAssign {
            target_id,
            target_name,
            path,
            value,
            span,
            ..
        } => {
            // Accumulate mutations across every index expression in the projection path
            // as well as the RHS before testing against the assignment's root target.
            let mut mutated = HashMap::new();
            for step in path {
                if let HirFieldStep::Index { index, .. } = step {
                    check_expr(index, diags);
                    collect_mutated_in_expr(index, &mut mutated);
                }
            }
            check_expr(value, diags);
            collect_mutated_in_expr(value, &mut mutated);
            if mutated.contains_key(target_id) {
                diags.error(
                    "E_MUT_ALIAS",
                    format!(
                        "cannot mutate `{target_name}` inside the index or RHS of a field/element assignment to `{target_name}` (sibling mutation)"
                    ),
                    *span,
                );
            }
        }
        HirStmt::IndexAssign {
            target_id,
            target_name,
            index,
            value,
            span,
            ..
        } => {
            check_expr(index, diags);
            check_expr(value, diags);
            let mut mutated = HashMap::new();
            collect_mutated_in_expr(index, &mut mutated);
            collect_mutated_in_expr(value, &mut mutated);
            if mutated.contains_key(target_id) {
                diags.error(
                    "E_MUT_ALIAS",
                    format!(
                        "cannot mutate `{target_name}` inside the index or RHS of `{target_name}[...] = ...` (sibling mutation)"
                    ),
                    *span,
                );
            }
        }
        HirStmt::While { cond, body, .. } => {
            check_expr(cond, diags);
            check_block(body, diags);
        }
        HirStmt::WhileLet {
            scrutinee, body, ..
        } => {
            check_expr(scrutinee, diags);
            check_block(body, diags);
        }
        HirStmt::ForRange {
            start, end, body, ..
        } => {
            check_expr(start, diags);
            check_expr(end, diags);
            check_block(body, diags);
        }
        HirStmt::ForCollection { iter, body, .. } => {
            check_expr(iter, diags);
            check_block(body, diags);
        }
        HirStmt::Expr(e) => check_expr(e, diags),
    }
}

/// Recursively checks a [`HirExpr`] for invalid `mut` places, overlapping `mut` targets, and sibling mutations.
///
/// The three call forms carry the aliasing rules:
/// - [`HirExprKind::CallIndirect`]: validates the receiver/first-argument place when `mut_local`
///   is set (`callee` for `dyn` vtable slot calls, `args[0]` for closure calls), then rejects any
///   mutation of that root inside `callee` or any argument.
/// - [`HirExprKind::MutMethodCall`]: validates the optional nested `place` projection against
///   `target_id`, then rejects any mutation of `target_id` inside `place` or any argument.
/// - [`HirExprKind::Call`]: validates each `mut` argument's place and self-disjointness, detects
///   duplicate `mut` root locals across arguments, and rejects mutations of any `mut` target in
///   any sibling argument.
///
/// All other expression variants recurse into their subexpressions and child blocks.
///
/// # Arguments
///
/// * `expr` - Expression node to inspect.
/// * `diags` - Diagnostic accumulator receiving any `E_MUT_ALIAS` or `E_MUT_REQUIRED` errors.
fn check_expr(expr: &HirExpr, diags: &mut DiagnosticBag) {
    match &expr.kind {
        HirExprKind::IntLit(_)
        | HirExprKind::UintLit(_)
        | HirExprKind::FloatLit(_)
        | HirExprKind::BoolLit(_)
        | HirExprKind::CharLit(_)
        | HirExprKind::StrLit(_)
        | HirExprKind::BytesLit(_)
        | HirExprKind::NullLit
        | HirExprKind::UnitLit
        | HirExprKind::Local(_, _)
        | HirExprKind::ConstRef(_)
        | HirExprKind::FnValue { .. }
        | HirExprKind::LoadCapture { .. }
        | HirExprKind::Continue => {}

        HirExprKind::MakeArrayRepeat { elem: e, .. }
        | HirExprKind::Unary { expr: e, .. }
        | HirExprKind::Widen { expr: e, .. }
        | HirExprKind::TruncCast { expr: e, .. }
        | HirExprKind::TryCast { expr: e, .. }
        | HirExprKind::MakeSome(e)
        | HirExprKind::UnwrapNullable(e)
        | HirExprKind::WidenVariant { expr: e }
        | HirExprKind::ToStr(e)
        | HirExprKind::Hash(e)
        | HirExprKind::FieldAccess { receiver: e, .. }
        | HirExprKind::TupleIndex { receiver: e, .. }
        | HirExprKind::WrapNominal(e)
        | HirExprKind::UnwrapNominal(e)
        | HirExprKind::Try { scrutinee: e, .. }
        | HirExprKind::TestingFail { msg: e }
        | HirExprKind::TestingExpectExit {
            expected_code: e, ..
        } => check_expr(e, diags),

        HirExprKind::OptChain {
            scrutinee: lhs,
            some_expr: rhs,
            ..
        }
        | HirExprKind::Binary { lhs, rhs, .. }
        | HirExprKind::Coalesce { lhs, rhs }
        | HirExprKind::StrConcat { lhs, rhs }
        | HirExprKind::Index {
            receiver: lhs,
            index: rhs,
        }
        | HirExprKind::TestingAssertEq {
            actual: lhs,
            expected: rhs,
            ..
        } => {
            check_expr(lhs, diags);
            check_expr(rhs, diags);
        }

        HirExprKind::MakeRange { start, end, .. } => {
            if let Some(s) = start {
                check_expr(s, diags);
            }
            if let Some(e) = end {
                check_expr(e, diags);
            }
        }
        HirExprKind::MakeVariant { payloads, .. }
        | HirExprKind::MakeTuple(payloads)
        | HirExprKind::MakeArray(payloads)
        | HirExprKind::MakeClosure {
            captures: payloads, ..
        } => {
            for p in payloads {
                check_expr(p, diags);
            }
        }
        HirExprKind::CallIndirect {
            callee,
            args,
            slot,
            mut_local,
        } => {
            if let Some(root) = mut_local {
                // `dyn` vtable calls carry the in-out receiver in `callee`; closure/fn-value
                // calls carry the in-out target as the first explicit argument.
                if slot.is_some() {
                    check_place(callee, *root, diags);
                } else if let Some(first) = args.first() {
                    check_place(first, *root, diags);
                }
                // Check both `callee` and every argument so mutations inside either the receiver's
                // index expressions or any sibling argument are rejected.
                for arg in std::iter::once(callee.as_ref()).chain(args) {
                    let mut mutated = HashMap::new();
                    collect_mutated_in_expr(arg, &mut mutated);
                    if mutated.contains_key(root) {
                        diags.error(
                            "E_MUT_ALIAS",
                            "sibling mutation of an in-out argument",
                            arg.span,
                        );
                    }
                }
            }
            check_expr(callee, diags);
            for a in args {
                check_expr(a, diags);
            }
        }
        HirExprKind::CollectionMap { receiver, func }
        | HirExprKind::CollectionFilter { receiver, func } => {
            check_expr(receiver, diags);
            check_expr(func, diags);
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            check_expr(receiver, diags);
            check_expr(init, diags);
            check_expr(func, diags);
        }
        HirExprKind::MakeRecord { fields } => {
            for (_, v) in fields {
                check_expr(v, diags);
            }
        }
        HirExprKind::RecordUpdate { base, updates } => {
            check_expr(base, diags);
            for (_, _, v) in updates {
                check_expr(v, diags);
            }
        }
        HirExprKind::TestingAssert { cond, msg } => {
            check_expr(cond, diags);
            if let Some(m) = msg {
                check_expr(m, diags);
            }
        }
        HirExprKind::TestingRcStats { body } | HirExprKind::TestingAssertNoLeaks { body } => {
            check_block(body, diags);
        }
        HirExprKind::CallIntrinsic { args, .. } | HirExprKind::CtorCall { args, .. } => {
            for a in args {
                check_expr(a, diags);
            }
        }
        HirExprKind::MethodCall { receiver, args, .. } => {
            check_expr(receiver, diags);
            for a in args {
                check_expr(a, diags);
            }
        }
        HirExprKind::MutMethodCall {
            target_id,
            target_name,
            args,
            place,
            ..
        } => {
            if let Some(p) = place {
                check_place(p, *target_id, diags);
            }
            for a in place.iter().map(|x| x.as_ref()).chain(args) {
                check_expr(a, diags);
                let mut mutated = HashMap::new();
                collect_mutated_in_expr(a, &mut mutated);
                if mutated.contains_key(target_id) {
                    diags.error(
                        "E_MUT_ALIAS",
                        format!(
                            "cannot mutate `{target_name}` inside an argument to a `mut` method call on `{target_name}` (sibling mutation)"
                        ),
                        expr.span,
                    );
                }
            }
        }
        HirExprKind::Call { args, .. } => {
            // 1. Check duplicate `mut` targets across arguments (`swap(mut v, mut v)`).
            //    Retains the first occurrence's index per root `LocalId` for pass 2 below.
            let mut mut_targets: HashMap<LocalId, (usize, String, Span)> = HashMap::new();
            for (idx, arg) in args.iter().enumerate() {
                check_expr(&arg.expr, diags);
                if let Some(id) = arg.mut_local {
                    check_place(&arg.expr, id, diags);
                    // Guard against mutating the root while evaluating its own place projection
                    // (e.g. `f(mut v[{ v.push(1); 0 }])`).
                    let mut mutated = HashMap::new();
                    collect_mutated_in_expr(&arg.expr, &mut mutated);
                    if mutated.contains_key(&id) {
                        diags.error(
                            "E_MUT_ALIAS",
                            "cannot mutate a root in its own index expression",
                            arg.expr.span,
                        );
                    }
                    let name = match &arg.expr.kind {
                        HirExprKind::Local(_, n) => n.clone(),
                        _ => format!("#{id:?}"),
                    };
                    if let Some((_, prev_name, _)) = mut_targets.get(&id) {
                        diags.error(
                            "E_MUT_ALIAS",
                            format!(
                                "cannot pass `{prev_name}` as `mut` more than once in the same call (overlapping mutable places)"
                            ),
                            arg.expr.span,
                        );
                    } else {
                        mut_targets.insert(id, (idx, name, arg.expr.span));
                    }
                }
            }
            // 2. Check sibling mutation inside any other argument of this call.
            for (mut_id, (mut_idx, mut_name, _)) in &mut_targets {
                for (arg_idx, arg) in args.iter().enumerate() {
                    if arg_idx == *mut_idx {
                        continue;
                    }
                    let mut mutated = HashMap::new();
                    collect_mutated_in_expr(&arg.expr, &mut mutated);
                    if mutated.contains_key(mut_id) {
                        diags.error(
                            "E_MUT_ALIAS",
                            format!(
                                "cannot mutate `{mut_name}` inside a sibling argument of a call taking `mut {mut_name}`"
                            ),
                            expr.span,
                        );
                    }
                }
            }
        }
        HirExprKind::Block(b) | HirExprKind::Loop { body: b } => check_block(b, diags),
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            check_expr(cond, diags);
            check_block(then_block, diags);
            if let Some(el) = else_branch {
                check_expr(el, diags);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_body,
            overflow_body,
            ..
        } => {
            check_expr(scrutinee, diags);
            check_expr(ok_body, diags);
            check_expr(overflow_body, diags);
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            check_expr(scrutinee, diags);
            for a in arms {
                check_expr(&a.body, diags);
            }
            if let Some((_, body)) = default_arm {
                check_expr(body, diags);
            }
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_body,
            ..
        } => {
            check_expr(scrutinee, diags);
            check_expr(null_body, diags);
            check_expr(some_body, diags);
        }
        HirExprKind::Match { scrutinee, arms } => {
            check_expr(scrutinee, diags);
            for a in arms {
                if let Some(g) = &a.guard {
                    check_expr(g, diags);
                }
                check_expr(&a.body, diags);
            }
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            check_expr(scrutinee, diags);
            for a in arms {
                check_expr(&a.literal, diags);
                check_expr(&a.body, diags);
            }
            if let Some((_, body)) = default_arm {
                check_expr(body, diags);
            }
        }
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                check_expr(v, diags);
            }
        }
    }
}

/// Collects every root [`LocalId`] directly mutated within a [`HirBlock`].
///
/// Records targets of `Assign`, `FieldAssign`, and `IndexAssign` statements along with any
/// mutations discovered recursively in subexpressions and nested loop blocks.
///
/// # Arguments
///
/// * `block` - Block whose statements and optional tail expression are scanned.
/// * `out` - Map accumulating each mutated root local and an associated mutation [`Span`].
fn collect_mutated_in_block(block: &HirBlock, out: &mut HashMap<LocalId, Span>) {
    for stmt in &block.stmts {
        match stmt {
            HirStmt::Let { value, .. }
            | HirStmt::LetPat { value, .. }
            | HirStmt::Expr(value) => {
                collect_mutated_in_expr(value, out);
            }
            HirStmt::Assign { id, value, span, .. } => {
                out.insert(*id, *span);
                collect_mutated_in_expr(value, out);
            }
            HirStmt::FieldAssign {
                target_id,
                value,
                span,
                ..
            } => {
                out.insert(*target_id, *span);
                collect_mutated_in_expr(value, out);
            }
            HirStmt::IndexAssign {
                target_id,
                index,
                value,
                span,
                ..
            } => {
                out.insert(*target_id, *span);
                collect_mutated_in_expr(index, out);
                collect_mutated_in_expr(value, out);
            }
            HirStmt::While { cond, body, .. } => {
                collect_mutated_in_expr(cond, out);
                collect_mutated_in_block(body, out);
            }
            HirStmt::WhileLet {
                scrutinee, body, ..
            } => {
                collect_mutated_in_expr(scrutinee, out);
                collect_mutated_in_block(body, out);
            }
            HirStmt::ForRange {
                start, end, body, ..
            } => {
                collect_mutated_in_expr(start, out);
                collect_mutated_in_expr(end, out);
                collect_mutated_in_block(body, out);
            }
            HirStmt::ForCollection { iter, body, .. } => {
                collect_mutated_in_expr(iter, out);
                collect_mutated_in_block(body, out);
            }
        }
    }
    if let Some(tail) = &block.tail {
        collect_mutated_in_expr(tail, out);
    }
}

/// Collects every root [`LocalId`] directly mutated within a [`HirExpr`].
///
/// Records `mut_local` targets of [`HirExprKind::Call`] and [`HirExprKind::CallIndirect`],
/// `target_id` of [`HirExprKind::MutMethodCall`], and any mutations occurring inside nested
/// blocks or subexpressions (including all control-flow branches). Because the traversal is
/// purely syntactic over the current function's HIR, it does not enter lifted closure bodies.
///
/// # Arguments
///
/// * `expr` - Expression tree to scan for mutations.
/// * `out` - Map accumulating each mutated root local and an associated mutation [`Span`].
fn collect_mutated_in_expr(expr: &HirExpr, out: &mut HashMap<LocalId, Span>) {
    match &expr.kind {
        HirExprKind::IntLit(_)
        | HirExprKind::UintLit(_)
        | HirExprKind::FloatLit(_)
        | HirExprKind::BoolLit(_)
        | HirExprKind::CharLit(_)
        | HirExprKind::StrLit(_)
        | HirExprKind::BytesLit(_)
        | HirExprKind::NullLit
        | HirExprKind::UnitLit
        | HirExprKind::Local(_, _)
        | HirExprKind::ConstRef(_)
        | HirExprKind::FnValue { .. }
        | HirExprKind::LoadCapture { .. }
        | HirExprKind::Continue => {}

        HirExprKind::MakeArrayRepeat { elem: e, .. }
        | HirExprKind::Unary { expr: e, .. }
        | HirExprKind::Widen { expr: e, .. }
        | HirExprKind::TruncCast { expr: e, .. }
        | HirExprKind::TryCast { expr: e, .. }
        | HirExprKind::MakeSome(e)
        | HirExprKind::UnwrapNullable(e)
        | HirExprKind::WidenVariant { expr: e }
        | HirExprKind::ToStr(e)
        | HirExprKind::Hash(e)
        | HirExprKind::FieldAccess { receiver: e, .. }
        | HirExprKind::TupleIndex { receiver: e, .. }
        | HirExprKind::WrapNominal(e)
        | HirExprKind::UnwrapNominal(e)
        | HirExprKind::Try { scrutinee: e, .. }
        | HirExprKind::TestingFail { msg: e }
        | HirExprKind::TestingExpectExit {
            expected_code: e, ..
        } => collect_mutated_in_expr(e, out),

        HirExprKind::OptChain {
            scrutinee: lhs,
            some_expr: rhs,
            ..
        }
        | HirExprKind::Binary { lhs, rhs, .. }
        | HirExprKind::Coalesce { lhs, rhs }
        | HirExprKind::StrConcat { lhs, rhs }
        | HirExprKind::Index {
            receiver: lhs,
            index: rhs,
        }
        | HirExprKind::TestingAssertEq {
            actual: lhs,
            expected: rhs,
            ..
        } => {
            collect_mutated_in_expr(lhs, out);
            collect_mutated_in_expr(rhs, out);
        }

        HirExprKind::MakeRange { start, end, .. } => {
            if let Some(s) = start {
                collect_mutated_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_mutated_in_expr(e, out);
            }
        }
        HirExprKind::MakeVariant { payloads, .. }
        | HirExprKind::MakeTuple(payloads)
        | HirExprKind::MakeArray(payloads)
        | HirExprKind::MakeClosure {
            captures: payloads, ..
        } => {
            for p in payloads {
                collect_mutated_in_expr(p, out);
            }
        }
        HirExprKind::CallIndirect {
            callee,
            args,
            mut_local,
            ..
        } => {
            if let Some(id) = mut_local {
                out.insert(*id, expr.span);
            }
            collect_mutated_in_expr(callee, out);
            for a in args {
                collect_mutated_in_expr(a, out);
            }
        }
        HirExprKind::CollectionMap { receiver, func }
        | HirExprKind::CollectionFilter { receiver, func } => {
            collect_mutated_in_expr(receiver, out);
            collect_mutated_in_expr(func, out);
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            collect_mutated_in_expr(receiver, out);
            collect_mutated_in_expr(init, out);
            collect_mutated_in_expr(func, out);
        }
        HirExprKind::MakeRecord { fields } => {
            for (_, v) in fields {
                collect_mutated_in_expr(v, out);
            }
        }
        HirExprKind::RecordUpdate { base, updates } => {
            collect_mutated_in_expr(base, out);
            for (_, _, v) in updates {
                collect_mutated_in_expr(v, out);
            }
        }
        HirExprKind::TestingAssert { cond, msg } => {
            collect_mutated_in_expr(cond, out);
            if let Some(m) = msg {
                collect_mutated_in_expr(m, out);
            }
        }
        HirExprKind::TestingRcStats { body } | HirExprKind::TestingAssertNoLeaks { body } => {
            collect_mutated_in_block(body, out);
        }
        HirExprKind::CallIntrinsic { args, .. } | HirExprKind::CtorCall { args, .. } => {
            for a in args {
                collect_mutated_in_expr(a, out);
            }
        }
        HirExprKind::MethodCall { receiver, args, .. } => {
            collect_mutated_in_expr(receiver, out);
            for a in args {
                collect_mutated_in_expr(a, out);
            }
        }
        HirExprKind::MutMethodCall {
            target_id,
            args,
            place,
            ..
        } => {
            if let Some(p) = place {
                collect_mutated_in_expr(p, out);
            }
            out.insert(*target_id, expr.span);
            for a in args {
                collect_mutated_in_expr(a, out);
            }
        }
        HirExprKind::Call { args, .. } => {
            for a in args {
                if let Some(id) = a.mut_local {
                    out.insert(id, a.expr.span);
                }
                collect_mutated_in_expr(&a.expr, out);
            }
        }
        HirExprKind::Block(b) | HirExprKind::Loop { body: b } => collect_mutated_in_block(b, out),
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_mutated_in_expr(cond, out);
            collect_mutated_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_mutated_in_expr(el, out);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_body,
            overflow_body,
            ..
        } => {
            collect_mutated_in_expr(scrutinee, out);
            collect_mutated_in_expr(ok_body, out);
            collect_mutated_in_expr(overflow_body, out);
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            collect_mutated_in_expr(scrutinee, out);
            for a in arms {
                collect_mutated_in_expr(&a.body, out);
            }
            if let Some((_, body)) = default_arm {
                collect_mutated_in_expr(body, out);
            }
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_body,
            ..
        } => {
            collect_mutated_in_expr(scrutinee, out);
            collect_mutated_in_expr(null_body, out);
            collect_mutated_in_expr(some_body, out);
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_mutated_in_expr(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_mutated_in_expr(g, out);
                }
                collect_mutated_in_expr(&a.body, out);
            }
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            collect_mutated_in_expr(scrutinee, out);
            for a in arms {
                collect_mutated_in_expr(&a.literal, out);
                collect_mutated_in_expr(&a.body, out);
            }
            if let Some((_, body)) = default_arm {
                collect_mutated_in_expr(body, out);
            }
        }
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                collect_mutated_in_expr(v, out);
            }
        }
    }
}
