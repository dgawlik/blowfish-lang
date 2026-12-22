//! Flow-sensitive nullability smart-cast tracking with `mut` write invalidation (`LANGUAGE.md §3.2`).
//!
//! This module provides the pure AST- and state-level building blocks used by `bf-types` to narrow
//! nullable places (`T?` → `T`) along control-flow paths and to soundly revoke those narrowings
//! whenever storage could be mutated. The type checker in `crates/bf-types/src/lib.rs` owns the
//! active [`SmartCastState`], merges branches with [`SmartCastState::intersect`], and wraps
//! proven non-null reads in `TypedExprKind::UnwrapNullable`.
//!
//! # Supported Refinements
//!
//! [`analyze_cond_refinements`] extracts proven non-null places (`x`, `cfg.port`, `a.b.c`, `t.0`)
//! across:
//! - `p != null`, `p == null`, and symmetric `null != p` / `null == p`
//! - `not cond` (swaps true- and false-branch refinements)
//! - Short-circuit `and` / `or` (e.g., `x != null and x.len() > 0`, `x == null or x.len() == 0`)
//! - Control-flow constructs driven by the caller, including early divergence (`return`, `break`,
//!   `continue`, `panic`, `io.exit`), `while` conditions, and `match` guards
//!
//! # Invalidation Rules
//!
//! - Any write to `p` (`p = ...`, `p.f = ...`, `p[i] = ...`), `mut` call argument `foo(mut p)`, or
//!   `mut self` method call `p.push(...)` invalidates every active smart-cast whose path overlaps
//!   `p` (prefix or extension) via [`SmartPlace::overlaps`].
//! - Before checking a loop header or body, callers invoke [`collect_mutated_var_names_in_block`]
//!   (and [`collect_mutated_in_expr`] for header expressions) to pre-invalidate every local that
//!   may be mutated anywhere in the loop, preventing a pre-loop non-null proof from leaking into
//!   later iterations.

use bf_hir::LocalId;
use bf_syntax::ast::{self, BinaryOp, Expr, ExprKind, Place, PlaceProj, Stmt, StmtKind, UnaryOp};
use std::collections::{HashMap, HashSet};

/// A statically addressable place eligible for flow-sensitive smart-casting (`x`, `x.a.b`, `x.0`).
///
/// Represents a rooted projection chain starting from a resolved [`LocalId`] and followed solely
/// by deterministic field accesses and tuple-index projections (dynamic array indexing cannot be
/// represented precisely and is excluded or truncated to its prefix).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SmartPlace {
    /// Resolved binding ID of the root local variable.
    pub root: LocalId,
    /// Ordered sequence of field names or tuple-index strings (formatted with a leading dot,
    /// e.g. `".0"`, so tuple indices cannot collide with valid identifier field names).
    pub fields: Vec<String>,
}

#[allow(dead_code)]
impl SmartPlace {
    /// Constructs a [`SmartPlace`] referring directly to the root local variable with no
    /// field or tuple-index projections.
    pub(crate) fn local(root: LocalId) -> Self {
        Self {
            root,
            fields: Vec::new(),
        }
    }

    /// Returns `true` if writing to `written` could alter the value stored at `self`.
    ///
    /// Two places with the same [`Self::root`] overlap when one projection path is a prefix of
    /// the other (including exact equality). For example, writing `cfg` invalidates `cfg.port`
    /// (prefix → extension), and writing `cfg.port` invalidates `cfg` (extension → prefix) so
    /// container-level proofs cannot go stale after a partial mutation.
    pub(crate) fn overlaps(&self, written: &SmartPlace) -> bool {
        if self.root != written.root {
            return false;
        }
        let min_len = self.fields.len().min(written.fields.len());
        self.fields[..min_len] == written.fields[..min_len]
    }
}

/// Active set of places statically proven non-null at the current program point.
///
/// Acts as the dataflow fact maintained by the type checker during expression and statement
/// traversal. Callers snapshot/restore this state across branches and join diverging paths
/// conservatively with [`Self::intersect`].
#[derive(Debug, Clone, Default)]
pub(crate) struct SmartCastState {
    /// Places statically proven to be non-null (eligible to narrow from `T?` to `T`).
    pub non_null: HashSet<SmartPlace>,
}

impl SmartCastState {
    /// Returns `true` if `place` is currently proven non-null.
    pub(crate) fn is_non_null(&self, place: &SmartPlace) -> bool {
        self.non_null.contains(place)
    }

    /// Records `place` as proven non-null at the current program point.
    #[allow(dead_code)]
    pub(crate) fn mark_non_null(&mut self, place: SmartPlace) {
        self.non_null.insert(place);
    }

    /// Inserts all non-null refinements from `places` into `self`.
    pub(crate) fn apply_refinements(&mut self, places: &HashSet<SmartPlace>) {
        for p in places {
            self.non_null.insert(p.clone());
        }
    }

    /// Invalidates all smart-casts overlapping `written`.
    ///
    /// Used after assignments (`x = null`, `x.f = v`, `x[i] = v`) and mutating calls (`f(mut x)`)
    /// so neither parent places nor nested field paths retain stale non-null proofs.
    pub(crate) fn invalidate_place(&mut self, written: &SmartPlace) {
        self.non_null.retain(|p| !p.overlaps(written));
    }

    /// Invalidates all smart-casts rooted at `root`, regardless of their projection chain.
    ///
    /// Used for coarse-grained invalidation such as loop pre-invalidation or when a local is
    /// passed to an operation whose mutated sub-paths cannot be narrowed further.
    pub(crate) fn invalidate_local(&mut self, root: LocalId) {
        self.non_null.retain(|p| p.root != root);
    }

    /// Computes the conservative join of two control-flow paths.
    ///
    /// Only places proven non-null on *both* `self` and `other` remain proven after the merge.
    pub(crate) fn intersect(&self, other: &SmartCastState) -> SmartCastState {
        SmartCastState {
            non_null: self.non_null.intersection(&other.non_null).cloned().collect(),
        }
    }
}

/// Non-null refinements implied by the true and false outcomes of a boolean condition expression.
#[derive(Debug, Clone, Default)]
pub(crate) struct CondRefinements {
    /// Places guaranteed non-null when the condition evaluates to `true`.
    pub when_true: HashSet<SmartPlace>,
    /// Places guaranteed non-null when the condition evaluates to `false`.
    pub when_false: HashSet<SmartPlace>,
}

impl CondRefinements {
    /// Swaps the true- and false-branch refinement sets, corresponding to logical negation (`not`).
    pub(crate) fn invert(self) -> Self {
        Self {
            when_true: self.when_false,
            when_false: self.when_true,
        }
    }
}

/// Extracts a [`SmartPlace`] from an AST expression if it is a pure local/field/tuple-index chain.
///
/// Walks inward from the outermost projection to the base identifier, resolves the base name
/// with `lookup`, and returns `None` if `lookup` fails or if any non-static expression node
/// (such as array indexing, function calls, or optional chaining) appears in the chain.
///
/// # Arguments
/// - `expr`: Candidate AST expression to decompose into a smart-castable place.
/// - `lookup`: Closure mapping a lexical identifier name to its resolved [`LocalId`] in scope.
pub(crate) fn extract_ast_smart_place(
    expr: &Expr,
    lookup: &dyn Fn(&str) -> Option<LocalId>,
) -> Option<SmartPlace> {
    let mut fields = Vec::new();
    let mut cur = expr;
    loop {
        match &cur.kind {
            ExprKind::Ident(name) => {
                let root = lookup(name)?;
                // Projections were pushed outermost-first while walking down receivers.
                fields.reverse();
                return Some(SmartPlace { root, fields });
            }
            ExprKind::FieldAccess { receiver, field } => {
                fields.push(field.node.clone());
                cur = receiver;
            }
            ExprKind::TupleIndex { receiver, index } => {
                fields.push(format!(".{}", index.node));
                cur = receiver;
            }
            _ => return None,
        }
    }
}

/// Extracts a [`SmartPlace`] prefix from an assignment target [`Place`], stopping at the first
/// dynamic `[idx]` projection.
///
/// Truncating at [`PlaceProj::Index`] yields a conservative ancestor place: combined with
/// [`SmartPlace::overlaps`], invalidating `a.b` after `a.b[i] = v` soundly drops proofs for `a`,
/// `a.b`, and any nested path beneath `a.b`.
///
/// Returns `None` if `place.base` does not resolve via `lookup`.
pub(crate) fn extract_place_prefix(
    place: &Place,
    lookup: &dyn Fn(&str) -> Option<LocalId>,
) -> Option<SmartPlace> {
    let root = lookup(&place.base.node)?;
    let mut fields = Vec::new();
    for proj in &place.projections {
        match proj {
            PlaceProj::Field(f) => fields.push(f.node.clone()),
            PlaceProj::TupleIndex(idx) => fields.push(format!(".{}", idx.node)),
            PlaceProj::Index(_) => break,
        }
    }
    Some(SmartPlace { root, fields })
}

/// Analyzes a boolean condition AST expression to extract non-null refinements for both branches.
///
/// Recognizes:
/// - Logical negation (`not e`) by inverting the inner refinements.
/// - Null inequality (`p != null` / `null != p`), refining `p` in `when_true`.
/// - Null equality (`p == null` / `null == p`), refining `p` in `when_false`.
/// - Conjunction (`a and b`): union for `when_true`, intersection for `when_false`.
/// - Disjunction (`a or b`): intersection for `when_true`, union for `when_false`.
///
/// All other expressions return empty [`CondRefinements`]. Note that `p == null` does not record
/// a positive proof of nullness; this analysis only tracks non-null narrowings.
///
/// # Arguments
/// - `cond`: Condition expression to inspect.
/// - `lookup`: Closure resolving lexical variable names to [`LocalId`]s in the current scope.
pub(crate) fn analyze_cond_refinements(
    cond: &Expr,
    lookup: &dyn Fn(&str) -> Option<LocalId>,
) -> CondRefinements {
    match &cond.kind {
        ExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } => analyze_cond_refinements(expr, lookup).invert(),
        ExprKind::Binary {
            op: BinaryOp::Ne,
            lhs,
            rhs,
        } => {
            let mut r = CondRefinements::default();
            if matches!(rhs.kind, ExprKind::NullLit) {
                if let Some(p) = extract_ast_smart_place(lhs, lookup) {
                    r.when_true.insert(p);
                }
            } else if matches!(lhs.kind, ExprKind::NullLit) {
                if let Some(p) = extract_ast_smart_place(rhs, lookup) {
                    r.when_true.insert(p);
                }
            }
            r
        }
        ExprKind::Binary {
            op: BinaryOp::Eq,
            lhs,
            rhs,
        } => {
            let mut r = CondRefinements::default();
            if matches!(rhs.kind, ExprKind::NullLit) {
                if let Some(p) = extract_ast_smart_place(lhs, lookup) {
                    r.when_false.insert(p);
                }
            } else if matches!(lhs.kind, ExprKind::NullLit) {
                if let Some(p) = extract_ast_smart_place(rhs, lookup) {
                    r.when_false.insert(p);
                }
            }
            r
        }
        ExprKind::Binary {
            op: BinaryOp::And,
            lhs,
            rhs,
        } => {
            // `a and b` is true iff both `a` and `b` are true (union), while when it is false
            // either operand could have failed, so only facts implied by both hold (intersection).
            let ra = analyze_cond_refinements(lhs, lookup);
            let rb = analyze_cond_refinements(rhs, lookup);
            let mut when_true = ra.when_true;
            when_true.extend(rb.when_true);
            let when_false = ra.when_false.intersection(&rb.when_false).cloned().collect();
            CondRefinements {
                when_true,
                when_false,
            }
        }
        ExprKind::Binary {
            op: BinaryOp::Or,
            lhs,
            rhs,
        } => {
            // Dual of `and`: `a or b` is false iff both operands are false (union), while when
            // it is true either operand could have succeeded, so only shared facts hold (intersection).
            let ra = analyze_cond_refinements(lhs, lookup);
            let rb = analyze_cond_refinements(rhs, lookup);
            let when_true = ra.when_true.intersection(&rb.when_true).cloned().collect();
            let mut when_false = ra.when_false;
            when_false.extend(rb.when_false);
            CondRefinements {
                when_true,
                when_false,
            }
        }
        _ => CondRefinements::default(),
    }
}

/// Collects all local variable names potentially mutated inside an AST block.
///
/// Records targets of assignments, `mut` call arguments, and method-call receivers into `out`
/// so callers can conservatively pre-invalidate pre-existing smart-casts before checking a loop
/// header or body. Because this walk operates purely on syntax without lexical scope tracking,
/// inner shadowed names may cause harmless over-invalidation when the caller resolves names in
/// the enclosing scope.
pub(crate) fn collect_mutated_var_names_in_block(block: &ast::Block, out: &mut HashSet<String>) {
    for stmt in &block.stmts {
        collect_mutated_in_stmt(stmt, out);
    }
    if let Some(tail) = &block.tail_expr {
        collect_mutated_in_expr(tail, out);
    }
}

/// Recursively records variable names potentially mutated by a single statement, including
/// assignment targets and nested sub-expressions/blocks.
fn collect_mutated_in_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match &stmt.kind {
        StmtKind::Let { value, .. } => collect_mutated_in_expr(value, out),
        StmtKind::Assign { target, value } => {
            out.insert(target.base.node.clone());
            for proj in &target.projections {
                if let PlaceProj::Index(idx) = proj {
                    collect_mutated_in_expr(idx, out);
                }
            }
            collect_mutated_in_expr(value, out);
        }
        StmtKind::While { cond, body } => {
            collect_mutated_in_expr(cond, out);
            collect_mutated_var_names_in_block(body, out);
        }
        StmtKind::WhileLet {
            scrutinee, body, ..
        } => {
            collect_mutated_in_expr(scrutinee, out);
            collect_mutated_var_names_in_block(body, out);
        }
        StmtKind::For { iter, body, .. } => {
            collect_mutated_in_expr(iter, out);
            collect_mutated_var_names_in_block(body, out);
        }
        StmtKind::Expr(e) => collect_mutated_in_expr(e, out),
    }
}

/// Recursively records variable names potentially mutated within an AST expression into `out`.
///
/// Treats every `is_mut` call argument and every method-call receiver (`MethodCall` /
/// `OptMethodCall`) as a potential mutation site, because this syntactic pre-pass runs before
/// method signatures are resolved and therefore cannot distinguish `&self` from `mut self`.
/// Leaves (literals, bare identifiers, etc.) and nodes with no nested expressions are ignored.
pub(crate) fn collect_mutated_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            collect_mutated_in_expr(callee, out);
            for a in args {
                if a.is_mut {
                    if let Some(root) = root_ident_of_expr(&a.expr) {
                        out.insert(root.to_string());
                    }
                }
                collect_mutated_in_expr(&a.expr, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. }
        | ExprKind::OptMethodCall { receiver, args, .. } => {
            // Conservatively treat any method call on a place as potentially mutating `mut self`.
            if let Some(root) = root_ident_of_expr(receiver) {
                out.insert(root.to_string());
            }
            collect_mutated_in_expr(receiver, out);
            for a in args {
                if a.is_mut {
                    if let Some(root) = root_ident_of_expr(&a.expr) {
                        out.insert(root.to_string());
                    }
                }
                collect_mutated_in_expr(&a.expr, out);
            }
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Try(e)
        | ExprKind::FieldAccess { receiver: e, .. }
        | ExprKind::TupleIndex { receiver: e, .. }
        | ExprKind::OptFieldAccess { receiver: e, .. }
        | ExprKind::OptTupleIndex { receiver: e, .. }
        | ExprKind::ArrayRepeat { elem: e, .. } => collect_mutated_in_expr(e, out),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Coalesce { lhs, rhs }
        | ExprKind::Index {
            receiver: lhs,
            index: rhs,
        } => {
            collect_mutated_in_expr(lhs, out);
            collect_mutated_in_expr(rhs, out);
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_mutated_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_mutated_in_expr(e, out);
            }
        }
        ExprKind::Tag { args, .. } | ExprKind::TupleLit(args) | ExprKind::ArrayLit(args) => {
            for a in args {
                collect_mutated_in_expr(a, out);
            }
        }
        ExprKind::RecordLit { base, fields } | ExprKind::NominalRecordLit { base, fields, .. } => {
            if let Some(b) = base {
                collect_mutated_in_expr(b, out);
            }
            for f in fields {
                collect_mutated_in_expr(&f.value, out);
            }
        }
        ExprKind::InterpStr(parts) => {
            for p in parts {
                if let ast::InterpPart::Expr(e) = p {
                    collect_mutated_in_expr(e, out);
                }
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b } | ExprKind::Closure { body: b, .. } => {
            collect_mutated_var_names_in_block(b, out);
        }
        ExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_mutated_in_expr(cond, out);
            collect_mutated_var_names_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_mutated_in_expr(el, out);
            }
        }
        ExprKind::IfLet {
            scrutinee,
            then_block,
            else_branch,
            ..
        } => {
            collect_mutated_in_expr(scrutinee, out);
            collect_mutated_var_names_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_mutated_in_expr(el, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_mutated_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_mutated_in_expr(g, out);
                }
                collect_mutated_in_expr(&arm.body, out);
            }
        }
        ExprKind::Break { value } | ExprKind::Return { value } => {
            if let Some(v) = value {
                collect_mutated_in_expr(v, out);
            }
        }
        _ => {}
    }
}

/// Returns the root local identifier name of a place-like expression, peeling off field,
/// tuple-index, and array-index projections.
///
/// Unlike [`extract_ast_smart_place`], this helper traverses through [`ExprKind::Index`] because
/// mutating `a[i].f` can still invalidate container `a`.
fn root_ident_of_expr(expr: &Expr) -> Option<&str> {
    let mut cur = expr;
    loop {
        match &cur.kind {
            ExprKind::Ident(name) => return Some(name.as_str()),
            ExprKind::FieldAccess { receiver, .. }
            | ExprKind::TupleIndex { receiver, .. }
            | ExprKind::Index { receiver, .. } => cur = receiver,
            _ => return None,
        }
    }
}

/// Suppresses unused import warning when `HashMap` is used by callers.
#[allow(dead_code)]
type _Unused = HashMap<LocalId, ()>;
