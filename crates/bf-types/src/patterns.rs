//! Pattern type checking, flow-sensitive narrowing, and Maranget exhaustiveness analysis
//! (`LANGUAGE.md §3.5`).
//!
//! This module implements the `TypeChecker` routines responsible for validating Blowfish
//! patterns across `match`, `if let`, `while let`, and destructuring `let` statements:
//!
//! - **Pattern checking & binding validation** ([`TypeChecker::check_pattern`]): verifies
//!   patterns against expected types, auto-unwraps non-`null` structural patterns against
//!   nullable scrutinees (`T?` -> `Some(inner)`), enforces nominal encapsulation rules, and
//!   ensures all branches of an or-pattern (`|`) bind the exact same variables with matching
//!   mutability, types, and shared [`LocalId`]s.
//! - **Flow-sensitive narrowing**: tracks `null` coverage and unconditionally covered `#Tag`
//!   arms across unguarded `match` arms so a subsequent bare binding narrows `T?` to `T` or
//!   narrows a variant row via `TypeSubst::fresh_narrowed_variant_row`.
//! - **Control-flow entry points**: [`TypeChecker::check_general_match`],
//!   [`TypeChecker::check_general_if_let`], [`TypeChecker::check_while_let_stmt`], and
//!   [`TypeChecker::check_let_stmt`] coordinate scoping, guard smart-casts, inferred
//!   open-variant (and mailbox `#Msg`) row sealing, and lowering to typed HIR-ready AST nodes.
//! - **Exhaustiveness & unreachability**: lowers checked [`TypedPattern`]s into an internal
//!   constructor algebra ([`ExhPat`] / [`ExhCtor`]) and runs Maranget's pattern-matrix
//!   usefulness and witness-generation algorithms to emit `W_UNREACHABLE_PATTERN` and
//!   `E_NON_EXHAUSTIVE_MATCH` diagnostics.

use crate::const_eval::ConstDim;
use crate::{
    LocalBinding, NominalBodyKind, NominalDefId, RecordFieldTy, Ty, TypeChecker, TypedBlock,
    TypedExpr, TypedExprKind, TypedMatchArm, TypedPattern, TypedPatternKind,
};
use bf_diagnostics::Span;
use bf_hir::{HirConstVal, HirType, IntKind, LocalId};
use bf_syntax::ast;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Variable bindings collected while checking a single pattern.
///
/// Maps each bound identifier to `(local_id, is_mut, bound_ty, binding_span)`.
/// Using a [`BTreeMap`] keeps iteration order deterministic when inserting bindings
/// into scopes or emitting diagnostics. This table serves both duplicate-binding checks
/// within a pattern and cross-branch compatibility checks for `|` or-patterns.
pub(crate) type PatBindings = BTreeMap<String, (LocalId, bool, Ty, Span)>;

impl<'a> TypeChecker<'a> {
    /// Checks whether a typed pattern is irrefutable (always matches any value of its type).
    ///
    /// Used to enforce irrefutability in destructuring `let` statements
    /// (`E_REFUTABLE_LET_PATTERN`) and to decide whether a variant `#Tag(...)` arm
    /// unconditionally eliminates that tag for subsequent open-variant row narrowing.
    ///
    /// For [`TypedPatternKind::Array`], only element irrefutability is checked here because
    /// exact/prefix length compatibility is already validated by [`Self::check_pattern`].
    /// An [`TypedPatternKind::Or`] pattern is irrefutable if any alternative is irrefutable.
    ///
    /// # Arguments
    ///
    /// - `pat`: The type-checked pattern to inspect.
    ///
    /// # Returns
    ///
    /// `true` if `pat` is guaranteed to match every value of its type; `false` otherwise.
    pub(crate) fn is_pattern_irrefutable(&self, pat: &TypedPattern) -> bool {
        match &pat.kind {
            TypedPatternKind::Wildcard | TypedPatternKind::Binding { .. } | TypedPatternKind::UnitLit => true,
            TypedPatternKind::NominalWrap(inner) => self.is_pattern_irrefutable(inner),
            TypedPatternKind::Record { fields } => {
                fields.iter().all(|(_, p)| self.is_pattern_irrefutable(p))
            }
            TypedPatternKind::Tuple(elems) => elems.iter().all(|e| self.is_pattern_irrefutable(e)),
            TypedPatternKind::Array { elems, .. } => {
                elems.iter().all(|e| self.is_pattern_irrefutable(e))
            }
            TypedPatternKind::Or(pats) => pats.iter().any(|p| self.is_pattern_irrefutable(p)),
            _ => false,
        }
    }

    /// Collects variant tag names that are unconditionally and irrefutably covered by `pat`.
    ///
    /// A `#Tag(a, b, ...)` pattern contributes its tag name only when every payload
    /// sub-pattern is irrefutable, ensuring a guarded or partially-matching tag (like
    /// `#Ok(42)`) does not prematurely eliminate `#Ok` from later catch-all narrowing.
    /// Recurses through [`TypedPatternKind::Or`] alternatives.
    ///
    /// # Arguments
    ///
    /// - `pat`: The checked pattern from an unguarded `match` arm.
    /// - `out`: Accumulator receiving each unconditionally covered tag name.
    fn collect_covered_variant_tags(&self, pat: &TypedPattern, out: &mut BTreeSet<String>) {
        match &pat.kind {
            TypedPatternKind::Tag { tag, args } => {
                if args.iter().all(|a| self.is_pattern_irrefutable(a)) {
                    out.insert(tag.clone());
                }
            }
            TypedPatternKind::Or(alts) => {
                for a in alts {
                    self.collect_covered_variant_tags(a, out);
                }
            }
            _ => {}
        }
    }

    /// Checks whether `pat` unconditionally matches `null`.
    ///
    /// Returns `true` for `null`, `_`, bare bindings, and any `|` or-pattern containing
    /// at least one alternative that covers `null`. Used across unguarded `match` arms to
    /// enable flow narrowing of a subsequent bare binding on `T?` to `Some(inner: T)`.
    ///
    /// # Arguments
    ///
    /// - `pat`: The checked pattern from an unguarded `match` arm.
    ///
    /// # Returns
    ///
    /// `true` if `pat` always matches `null`; `false` otherwise.
    fn pattern_covers_null(&self, pat: &TypedPattern) -> bool {
        match &pat.kind {
            TypedPatternKind::NullLit | TypedPatternKind::Wildcard | TypedPatternKind::Binding { .. } => {
                true
            }
            TypedPatternKind::Or(alts) => alts.iter().any(|a| self.pattern_covers_null(a)),
            _ => false,
        }
    }

    /// Typechecks an AST pattern against `expected_ty` and records its bindings in `bindings`.
    ///
    /// Beyond structural unification, this routine handles several Blowfish-specific rules:
    /// - **Nullable auto-unwrapping**: any non-`null` structural, literal, tag, or nominal
    ///   pattern matched against `T?` is wrapped in [`TypedPatternKind::Some`] and checked
    ///   against `T`.
    /// - **Flow narrowing**: when `null_already_handled` is `true` on a `T?` scrutinee, a
    ///   top-level bare binding narrows to `T` via `Some`. When `eliminated_tags` is non-empty
    ///   on a `Ty::Variant` scrutinee, a top-level bare binding narrows to the remaining
    ///   unmatched tags via [`Self::narrow_variant_ty`] (`LANGUAGE.md §3.5`).
    /// - **Or-pattern consistency**: secondary alternatives reuse the [`LocalId`]s allocated
    ///   by the first alternative via `reuse_ids`, and must match its exact binding set,
    ///   `mut` flags, and unified types.
    /// - **Encapsulation & open inference**: nominal patterns enforce visibility rules
    ///   (`check_nominal_internals_accessible` / `check_nominal_row_accessible`); matching a
    ///   `#Tag` against an unresolved `Ty::Var` infers a fresh open variant row.
    ///
    /// Diagnostics emitted on invalid patterns include `E_DUPLICATE_BINDING`,
    /// `E_TYPE_MISMATCH`, `E_OR_PATTERN_BINDINGS`, `E_UNSIGNED_NEG`, `E_UNSUPPORTED_PATTERN`,
    /// `E_UNKNOWN_IDENT`, `E_PATTERN_ARITY`, `E_UNKNOWN_TAG`, `E_UNKNOWN_FIELD`, and
    /// `E_MISSING_PATTERN_FIELD`. Error recovery generally returns a wildcard pattern so
    /// checking can continue.
    ///
    /// # Arguments
    ///
    /// - `pat`: Parsed AST pattern node to typecheck.
    /// - `expected_ty`: Expected type of the value matched by `pat`.
    /// - `bindings`: Output map accumulating variables bound within this pattern.
    /// - `reuse_ids`: Optional map of pre-allocated [`LocalId`]s when checking secondary
    ///   branches of an `|` or-pattern.
    /// - `null_already_handled`: Whether earlier unguarded arms already covered `null`.
    /// - `eliminated_tags`: Variant tag names already unconditionally covered by earlier
    ///   unguarded arms.
    ///
    /// # Returns
    ///
    /// The resolved [`TypedPattern`] with inferred/narrowed types and allocated local IDs.
    pub(crate) fn check_pattern(
        &mut self,
        pat: &ast::Pattern,
        expected_ty: &Ty,
        bindings: &mut PatBindings,
        reuse_ids: Option<&HashMap<String, LocalId>>,
        null_already_handled: bool,
        eliminated_tags: &BTreeSet<String>,
    ) -> TypedPattern {
        let resolved_ty = self.subst.resolve(expected_ty);
        match &pat.kind {
            ast::PatternKind::Wildcard => TypedPattern {
                kind: TypedPatternKind::Wildcard,
                ty: resolved_ty,
                span: pat.span,
            },
            ast::PatternKind::Binding { is_mut, name } => {
                if bindings.contains_key(name) {
                    self.diags.error(
                        "E_DUPLICATE_BINDING",
                        format!("duplicate identifier `{name}` bound in the same pattern"),
                        pat.span,
                    );
                }
                let id = reuse_ids
                    .and_then(|m| m.get(name).copied())
                    .unwrap_or_else(|| self.alloc_local());

                // Flow narrowing on nullable after an earlier unguarded `null => ...` arm.
                if null_already_handled {
                    if let Some(inner) = self.unwrap_nullable_ty(&resolved_ty) {
                        bindings.insert(name.clone(), (id, *is_mut, inner.clone(), pat.span));
                        return TypedPattern {
                            kind: TypedPatternKind::Some(Box::new(TypedPattern {
                                kind: TypedPatternKind::Binding {
                                    id,
                                    name: name.clone(),
                                    is_mut: *is_mut,
                                    narrow_to: None,
                                },
                                ty: inner,
                                span: pat.span,
                            })),
                            ty: resolved_ty,
                            span: pat.span,
                        };
                    }
                }

                // Open-variant row narrowing on catch-all binding after unconditional `#Tag` arms.
                if !eliminated_tags.is_empty() {
                    if let Some(narrowed) = self.narrow_variant_ty(&resolved_ty, eliminated_tags) {
                        bindings.insert(name.clone(), (id, *is_mut, narrowed.clone(), pat.span));
                        return TypedPattern {
                            kind: TypedPatternKind::Binding {
                                id,
                                name: name.clone(),
                                is_mut: *is_mut,
                                narrow_to: Some(narrowed),
                            },
                            ty: resolved_ty,
                            span: pat.span,
                        };
                    }
                }

                bindings.insert(name.clone(), (id, *is_mut, resolved_ty.clone(), pat.span));
                TypedPattern {
                    kind: TypedPatternKind::Binding {
                        id,
                        name: name.clone(),
                        is_mut: *is_mut,
                        narrow_to: None,
                    },
                    ty: resolved_ty,
                    span: pat.span,
                }
            }
            ast::PatternKind::NullLit => {
                let inner = self.subst.fresh_var();
                let nullable = Ty::nullable(inner);
                if self.subst.unify_exact(&resolved_ty, &nullable).is_err() {
                    let s = self.subst.format_ty(&resolved_ty);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("`null` pattern cannot match non-nullable type `{s}`"),
                        pat.span,
                    );
                }
                TypedPattern {
                    kind: TypedPatternKind::NullLit,
                    ty: self.subst.resolve(&resolved_ty),
                    span: pat.span,
                }
            }
            ast::PatternKind::Or(alts) => {
                let mut checked_alts = Vec::with_capacity(alts.len());
                let mut first_bindings = PatBindings::new();
                let first = self.check_pattern(
                    &alts[0],
                    &resolved_ty,
                    &mut first_bindings,
                    reuse_ids,
                    null_already_handled,
                    eliminated_tags,
                );
                checked_alts.push(first);

                // Reuse the first alternative's LocalIds across remaining alternatives so
                // downstream IR/codegen sees a single binding regardless of which branch matches.
                let id_map: HashMap<String, LocalId> = first_bindings
                    .iter()
                    .map(|(k, (id, _, _, _))| (k.clone(), *id))
                    .collect();

                for alt in &alts[1..] {
                    let mut alt_bindings = PatBindings::new();
                    let checked = self.check_pattern(
                        alt,
                        &resolved_ty,
                        &mut alt_bindings,
                        Some(&id_map),
                        null_already_handled,
                        eliminated_tags,
                    );
                    // Validate exact binding set, mutability, and unified types across all or-alternatives.
                    let first_keys: BTreeSet<&String> = first_bindings.keys().collect();
                    let alt_keys: BTreeSet<&String> = alt_bindings.keys().collect();
                    if first_keys != alt_keys {
                        self.diags.error(
                            "E_OR_PATTERN_BINDINGS",
                            "all alternatives in an or-pattern `|` must bind the exact same set of variables",
                            alt.span,
                        );
                    } else {
                        for (name, (_, m1, t1, _)) in &first_bindings {
                            let (_, m2, t2, sp2) = &alt_bindings[name];
                            if m1 != m2 {
                                self.diags.error(
                                    "E_OR_PATTERN_BINDINGS",
                                    format!("binding `{name}` must have identical `mut` mutability in all or-pattern alternatives"),
                                    *sp2,
                                );
                            }
                            if self.subst.unify_exact(t1, t2).is_err() {
                                let s1 = self.subst.format_ty(t1);
                                let s2 = self.subst.format_ty(t2);
                                self.diags.error(
                                    "E_OR_PATTERN_BINDINGS",
                                    format!("binding `{name}` has incompatible types `{s1}` vs `{s2}` across or-pattern alternatives"),
                                    *sp2,
                                );
                            }
                        }
                    }
                    checked_alts.push(checked);
                }

                // Merge `first_bindings` into outer `bindings` (checking duplicates against sibling patterns).
                for (name, entry) in first_bindings {
                    if bindings.contains_key(&name) {
                        self.diags.error(
                            "E_DUPLICATE_BINDING",
                            format!("duplicate identifier `{name}` bound in the same pattern"),
                            entry.3,
                        );
                    } else {
                        bindings.insert(name, entry);
                    }
                }

                TypedPattern {
                    kind: TypedPatternKind::Or(checked_alts),
                    ty: self.subst.resolve(&resolved_ty),
                    span: pat.span,
                }
            }
            // Non-null structural/literal/tag/nominal patterns on a `T?` scrutinee automatically
            // unwrap into `Some(inner)` so `match opt { null => ..., 42 => ..., #Ok(x) => ... }` works.
            // This guard intentionally follows `Wildcard`, `Binding`, `NullLit`, and `Or` so those
            // forms handle nullability and flow narrowing directly before falling through here.
            _ if self.unwrap_nullable_ty(&resolved_ty).is_some() => {
                let inner_ty = self.unwrap_nullable_ty(&resolved_ty).unwrap();
                let inner_pat = self.check_pattern(
                    pat,
                    &inner_ty,
                    bindings,
                    reuse_ids,
                    false,
                    &BTreeSet::new(),
                );
                TypedPattern {
                    kind: TypedPatternKind::Some(Box::new(inner_pat)),
                    ty: resolved_ty,
                    span: pat.span,
                }
            }
            ast::PatternKind::UnitLit => {
                self.coerce_or_error(&Ty::unit(), &resolved_ty, pat.span);
                TypedPattern {
                    kind: TypedPatternKind::UnitLit,
                    ty: Ty::unit(),
                    span: pat.span,
                }
            }
            ast::PatternKind::BoolLit(b) => {
                self.coerce_or_error(&Ty::bool(), &resolved_ty, pat.span);
                TypedPattern {
                    kind: TypedPatternKind::BoolLit(*b),
                    ty: Ty::bool(),
                    span: pat.span,
                }
            }
            ast::PatternKind::CharLit(c) => {
                self.coerce_or_error(&Ty::char(), &resolved_ty, pat.span);
                TypedPattern {
                    kind: TypedPatternKind::CharLit(*c),
                    ty: Ty::char(),
                    span: pat.span,
                }
            }
            ast::PatternKind::StrLit(s) => {
                self.coerce_or_error(&Ty::str(), &resolved_ty, pat.span);
                TypedPattern {
                    kind: TypedPatternKind::StrLit(s.clone()),
                    ty: Ty::str(),
                    span: pat.span,
                }
            }
            ast::PatternKind::IntLit { neg, val } => {
                let lit_ty = self.subst.fresh_int_lit();
                if self.subst.unify_exact(&resolved_ty, &lit_ty).is_err() {
                    let s = self.subst.format_ty(&resolved_ty);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("integer literal pattern cannot match type `{s}`"),
                        pat.span,
                    );
                }
                let ty = self.subst.resolve(&resolved_ty);
                if *neg {
                    if let Ty::Concrete(HirType::Int(k)) = ty {
                        if !k.is_signed() {
                            self.diags.error(
                                "E_UNSIGNED_NEG",
                                format!("negative pattern cannot match unsigned type `{k}`"),
                                pat.span,
                            );
                        }
                    }
                }
                TypedPattern {
                    kind: TypedPatternKind::IntLit {
                        neg: *neg,
                        val: *val,
                    },
                    ty,
                    span: pat.span,
                }
            }
            ast::PatternKind::FloatLit { neg, val } => {
                let lit_ty = self.subst.fresh_float_lit();
                if self.subst.unify_exact(&resolved_ty, &lit_ty).is_err() {
                    let s = self.subst.format_ty(&resolved_ty);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("float literal pattern cannot match type `{s}`"),
                        pat.span,
                    );
                }
                let actual_val = if *neg { -(*val) } else { *val };
                TypedPattern {
                    kind: TypedPatternKind::FloatLit(actual_val),
                    ty: self.subst.resolve(&resolved_ty),
                    span: pat.span,
                }
            }
            ast::PatternKind::ConstPath(path) => {
                if let Some((cty, cval, _)) = self.resolve_const_path(path, pat.span) {
                    if self.subst.unify_exact(&resolved_ty, &cty).is_err() {
                        let s1 = self.subst.format_ty(&cty);
                        let s2 = self.subst.format_ty(&resolved_ty);
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("constant pattern of type `{s1}` cannot match `{s2}`"),
                            pat.span,
                        );
                    }
                    // Lower scalar constants directly to literal patterns so exhaustiveness
                    // and codegen treat them identically to inline literals.
                    let kind = match cval {
                        HirConstVal::Int(v) => TypedPatternKind::IntLit {
                            neg: v < 0,
                            val: v.unsigned_abs(),
                        },
                        HirConstVal::Uint(v) => TypedPatternKind::IntLit { neg: false, val: v },
                        HirConstVal::Float(v) => TypedPatternKind::FloatLit(v),
                        HirConstVal::Bool(b) => TypedPatternKind::BoolLit(b),
                        HirConstVal::Char(c) => TypedPatternKind::CharLit(c),
                        HirConstVal::Str(s) => TypedPatternKind::StrLit(s),
                        HirConstVal::Unit => TypedPatternKind::UnitLit,
                        HirConstVal::Null => TypedPatternKind::NullLit,
                        _ => {
                            self.diags.error(
                                "E_UNSUPPORTED_PATTERN",
                                format!(
                                    "composite constant `{}` cannot be used as a match pattern",
                                    path.join("::")
                                ),
                                pat.span,
                            );
                            TypedPatternKind::Wildcard
                        }
                    };
                    TypedPattern {
                        kind,
                        ty: self.subst.resolve(&resolved_ty),
                        span: pat.span,
                    }
                } else {
                    self.diags.error(
                        "E_UNKNOWN_IDENT",
                        format!("unknown constant `{}` in pattern", path.join("::")),
                        pat.span,
                    );
                    TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    }
                }
            }
            ast::PatternKind::Tag { name, args } => {
                self.matched_tags.insert(name.clone());
                match resolved_ty.clone() {
                    Ty::CheckedOverflow(ok_ty) => {
                        if name == "Ok" {
                            if args.len() != 1 {
                                self.diags.error(
                                    "E_PATTERN_ARITY",
                                    format!("`#Ok` expects 1 payload pattern, found {}", args.len()),
                                    pat.span,
                                );
                            }
                            let mut sub_pats = Vec::new();
                            if let Some(a) = args.first() {
                                sub_pats.push(self.check_pattern(
                                    a,
                                    &ok_ty,
                                    bindings,
                                    reuse_ids,
                                    false,
                                    &BTreeSet::new(),
                                ));
                            }
                            TypedPattern {
                                kind: TypedPatternKind::Tag {
                                    tag: "Ok".to_string(),
                                    args: sub_pats,
                                },
                                ty: resolved_ty,
                                span: pat.span,
                            }
                        } else if name == "Overflow" {
                            if !args.is_empty() {
                                self.diags.error(
                                    "E_PATTERN_ARITY",
                                    "`#Overflow` takes no payload",
                                    pat.span,
                                );
                            }
                            TypedPattern {
                                kind: TypedPatternKind::Tag {
                                    tag: "Overflow".to_string(),
                                    args: Vec::new(),
                                },
                                ty: resolved_ty,
                                span: pat.span,
                            }
                        } else {
                            self.diags.error(
                                "E_UNKNOWN_TAG",
                                format!("tag `#{name}` is not part of `[#Ok(..) | #Overflow]`"),
                                pat.span,
                            );
                            TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: resolved_ty,
                                span: pat.span,
                            }
                        }
                    }
                    Ty::Variant { arms, open_var } => {
                        let expected_payloads = if let Some(ps) = arms.get(name) {
                            ps.clone()
                        } else if let Some(oid) = open_var {
                            let fresh_ps: Vec<Ty> =
                                (0..args.len()).map(|_| self.subst.fresh_var()).collect();
                            let _ = self.subst.add_open_variant_arm(
                                oid,
                                name.clone(),
                                fresh_ps.clone(),
                            );
                            fresh_ps
                        } else {
                            let s = self.subst.format_ty(&resolved_ty);
                            self.diags.error(
                                "E_UNKNOWN_TAG",
                                format!("variant `{s}` does not contain tag `#{name}`"),
                                pat.span,
                            );
                            return TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: resolved_ty,
                                span: pat.span,
                            };
                        };

                        if args.len() != expected_payloads.len() {
                            self.diags.error(
                                "E_PATTERN_ARITY",
                                format!(
                                    "tag `#{name}` expects {} payload argument(s), found {}",
                                    expected_payloads.len(),
                                    args.len()
                                ),
                                pat.span,
                            );
                        }
                        let mut sub_pats = Vec::new();
                        for (a, pty) in args.iter().zip(expected_payloads.iter()) {
                            sub_pats.push(self.check_pattern(
                                a,
                                pty,
                                bindings,
                                reuse_ids,
                                false,
                                &BTreeSet::new(),
                            ));
                        }
                        TypedPattern {
                            kind: TypedPatternKind::Tag {
                                tag: name.clone(),
                                args: sub_pats,
                            },
                            ty: self.subst.resolve(&resolved_ty),
                            span: pat.span,
                        }
                    }
                    // Infer an open variant row for unconstrained scrutinees so unannotated
                    // functions like `fn describe(res)` derive their accepted tag set from arms.
                    Ty::Var(_) => {
                        let fresh_ps: Vec<Ty> =
                            (0..args.len()).map(|_| self.subst.fresh_var()).collect();
                        let mut initial = BTreeMap::new();
                        initial.insert(name.clone(), fresh_ps.clone());
                        let open_v = self.subst.fresh_open_variant(initial);
                        let _ = self.subst.unify_exact(&resolved_ty, &open_v);
                        let mut sub_pats = Vec::new();
                        for (a, pty) in args.iter().zip(fresh_ps.iter()) {
                            sub_pats.push(self.check_pattern(
                                a,
                                pty,
                                bindings,
                                reuse_ids,
                                false,
                                &BTreeSet::new(),
                            ));
                        }
                        TypedPattern {
                            kind: TypedPatternKind::Tag {
                                tag: name.clone(),
                                args: sub_pats,
                            },
                            ty: self.subst.resolve(&resolved_ty),
                            span: pat.span,
                        }
                    }
                    other => {
                        let s = self.subst.format_ty(&other);
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("tag pattern `#{name}` cannot match non-variant type `{s}`"),
                            pat.span,
                        );
                        TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: other,
                            span: pat.span,
                        }
                    }
                }
            }
            ast::PatternKind::NominalTuple { path, args } => {
                let Some(def_id) = self.lookup_nominal_path(path, pat.span) else {
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                };
                if !self.check_nominal_internals_accessible(def_id, pat.span, "destructure") {
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                }
                let fresh_args: Vec<Ty> = (0..self.nominal_defs[def_id.0 as usize].type_params.len())
                    .map(|_| self.subst.fresh_var())
                    .collect();
                let fresh_cargs: Vec<ConstDim> = (0..self.nominal_defs[def_id.0 as usize]
                    .const_param_vars
                    .len())
                    .map(|_| self.subst.fresh_const_var())
                    .collect();
                let nom_ty = Ty::Nominal {
                    def_id,
                    args: fresh_args.clone(),
                    const_args: fresh_cargs.clone(),
                };
                if self.subst.unify_exact(&resolved_ty, &nom_ty).is_err() {
                    let s1 = self.subst.format_ty(&nom_ty);
                    let s2 = self.subst.format_ty(&resolved_ty);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("pattern `{s1}(...)` cannot match value of type `{s2}`"),
                        pat.span,
                    );
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                }
                let resolved_args: Vec<Ty> = fresh_args.iter().map(|a| self.subst.resolve(a)).collect();
                let resolved_cargs: Vec<ConstDim> = fresh_cargs
                    .iter()
                    .map(|c| self.subst.resolve_const_dim_lossy(c))
                    .collect();
                let inner_ty =
                    match self.instantiate_nominal_body(def_id, &resolved_args, &resolved_cargs) {
                    NominalBodyKind::Newtype(inner) => inner,
                    NominalBodyKind::Adt(arms) => Ty::Variant {
                        arms,
                        open_var: None,
                    },
                    NominalBodyKind::Record(_) => {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "nominal record `{}` must be matched with `{{ ... }}`, not `(...)`",
                                path.join("::")
                            ),
                            pat.span,
                        );
                        return TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: resolved_ty,
                            span: pat.span,
                        };
                    }
                };
                if args.len() != 1 {
                    self.diags.error(
                        "E_PATTERN_ARITY",
                        format!(
                            "nominal pattern `{}(...)` expects 1 inner pattern, found {}",
                            path.join("::"),
                            args.len()
                        ),
                        pat.span,
                    );
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                }
                let inner_pat = self.check_pattern(
                    &args[0],
                    &inner_ty,
                    bindings,
                    reuse_ids,
                    false,
                    &BTreeSet::new(),
                );
                TypedPattern {
                    kind: TypedPatternKind::NominalWrap(Box::new(inner_pat)),
                    ty: self.subst.resolve(&nom_ty),
                    span: pat.span,
                }
            }
            ast::PatternKind::NominalRecord {
                path,
                fields,
                has_rest,
            } => {
                let Some(def_id) = self.lookup_nominal_path(path, pat.span) else {
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                };
                if !self.check_nominal_internals_accessible(def_id, pat.span, "destructure") {
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                }
                let fresh_args: Vec<Ty> = (0..self.nominal_defs[def_id.0 as usize].type_params.len())
                    .map(|_| self.subst.fresh_var())
                    .collect();
                let fresh_cargs: Vec<ConstDim> = (0..self.nominal_defs[def_id.0 as usize]
                    .const_param_vars
                    .len())
                    .map(|_| self.subst.fresh_const_var())
                    .collect();
                let nom_ty = Ty::Nominal {
                    def_id,
                    args: fresh_args.clone(),
                    const_args: fresh_cargs.clone(),
                };
                if self.subst.unify_exact(&resolved_ty, &nom_ty).is_err() {
                    let s1 = self.subst.format_ty(&nom_ty);
                    let s2 = self.subst.format_ty(&resolved_ty);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("nominal record pattern `{s1} {{ ... }}` cannot match `{s2}`"),
                        pat.span,
                    );
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                }
                let resolved_args: Vec<Ty> = fresh_args.iter().map(|a| self.subst.resolve(a)).collect();
                let resolved_cargs: Vec<ConstDim> = fresh_cargs
                    .iter()
                    .map(|c| self.subst.resolve_const_dim_lossy(c))
                    .collect();
                let NominalBodyKind::Record(nom_fields) =
                    self.instantiate_nominal_body(def_id, &resolved_args, &resolved_cargs)
                else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("`{}` is not a nominal record", path.join("::")),
                        pat.span,
                    );
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: resolved_ty,
                        span: pat.span,
                    };
                };
                let mut seen = BTreeSet::new();
                let mut checked_fields = Vec::new();
                for f in fields {
                    if !seen.insert(f.name.node.clone()) {
                        self.diags.error(
                            "E_DUPLICATE_BINDING",
                            format!("duplicate field `{}` in record pattern", f.name.node),
                            f.name.span,
                        );
                        continue;
                    }
                    let Some(rf) = nom_fields.iter().find(|(n, _)| n == &f.name.node) else {
                        self.diags.error(
                            "E_UNKNOWN_FIELD",
                            format!(
                                "nominal record `{}` has no field `{}`",
                                path.join("::"),
                                f.name.node
                            ),
                            f.name.span,
                        );
                        continue;
                    };
                    let f_pat = self.check_record_field_pat(f, &rf.1.ty, bindings, reuse_ids);
                    checked_fields.push((f.name.node.clone(), f_pat));
                }
                if !has_rest {
                    for (fname, _) in &nom_fields {
                        if !seen.contains(fname) {
                            self.diags.error(
                                "E_MISSING_PATTERN_FIELD",
                                format!(
                                    "pattern for `{}` does not mention field `{fname}` (add `{fname}` or `..`)",
                                    path.join("::")
                                ),
                                pat.span,
                            );
                        }
                    }
                }
                TypedPattern {
                    kind: TypedPatternKind::Record {
                        fields: checked_fields,
                    },
                    ty: self.subst.resolve(&nom_ty),
                    span: pat.span,
                }
            }
            ast::PatternKind::Record { fields, has_rest } => {
                // Structural record pattern `{ host, port: p, .. }` matches anonymous records
                // AND public fields of non-opaque nominal records (`LANGUAGE.md §3.5`).
                match resolved_ty.clone() {
                    Ty::Nominal {
                        def_id,
                        args,
                        const_args,
                    } => {
                        if !self.check_nominal_row_accessible(def_id, pat.span) {
                            return TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: resolved_ty,
                                span: pat.span,
                            };
                        }
                        let NominalBodyKind::Record(nom_fields) =
                            self.instantiate_nominal_body(def_id, &args, &const_args)
                        else {
                            let s = self.subst.format_ty(&resolved_ty);
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!("record pattern cannot match non-record nominal type `{s}`"),
                                pat.span,
                            );
                            return TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: resolved_ty,
                                span: pat.span,
                            };
                        };
                        let mut seen = BTreeSet::new();
                        let mut checked_fields = Vec::new();
                        for f in fields {
                            if !seen.insert(f.name.node.clone()) {
                                self.diags.error(
                                    "E_DUPLICATE_BINDING",
                                    format!("duplicate field `{}` in record pattern", f.name.node),
                                    f.name.span,
                                );
                                continue;
                            }
                            let Some((_, rf)) = nom_fields.iter().find(|(n, _)| n == &f.name.node)
                            else {
                                let s = self.subst.format_ty(&resolved_ty);
                                self.diags.error(
                                    "E_UNKNOWN_FIELD",
                                    format!("record `{s}` has no field `{}`", f.name.node),
                                    f.name.span,
                                );
                                continue;
                            };
                            let f_pat = self.check_record_field_pat(f, &rf.ty, bindings, reuse_ids);
                            checked_fields.push((f.name.node.clone(), f_pat));
                        }
                        if !has_rest {
                            for (fname, _) in &nom_fields {
                                if !seen.contains(fname) {
                                    self.diags.error(
                                        "E_MISSING_PATTERN_FIELD",
                                        format!(
                                            "record pattern does not mention field `{fname}` (add `{fname}` or `..`)"
                                        ),
                                        pat.span,
                                    );
                                }
                            }
                        }
                        TypedPattern {
                            kind: TypedPatternKind::Record {
                                fields: checked_fields,
                            },
                            ty: resolved_ty,
                            span: pat.span,
                        }
                    }
                    Ty::Record {
                        fields: rec_fields,
                        tail,
                    } => {
                        let mut seen = BTreeSet::new();
                        let mut checked_fields = Vec::new();
                        for f in fields {
                            if !seen.insert(f.name.node.clone()) {
                                self.diags.error(
                                    "E_DUPLICATE_BINDING",
                                    format!("duplicate field `{}` in record pattern", f.name.node),
                                    f.name.span,
                                );
                                continue;
                            }
                            let field_ty = if let Some(rf) = rec_fields.get(&f.name.node) {
                                rf.ty.clone()
                            } else if let Some(rv) = tail {
                                // Lazily extend the open row variable with the accessed field.
                                let ft = self.subst.fresh_var();
                                let mut extra = BTreeMap::new();
                                extra.insert(
                                    f.name.node.clone(),
                                    RecordFieldTy {
                                        ty: ft.clone(),
                                        optional: false,
                                    },
                                );
                                let fresh_tail = self.subst.fresh_record_row(BTreeSet::new());
                                let target = Ty::Record {
                                    fields: extra,
                                    tail: Some(fresh_tail),
                                };
                                let _ = self.unify_types(
                                    &Ty::Record {
                                        fields: BTreeMap::new(),
                                        tail: Some(rv),
                                    },
                                    &target,
                                    f.name.span,
                                );
                                ft
                            } else {
                                let s = self.subst.format_ty(&resolved_ty);
                                self.diags.error(
                                    "E_UNKNOWN_FIELD",
                                    format!("record `{s}` has no field `{}`", f.name.node),
                                    f.name.span,
                                );
                                continue;
                            };
                            let f_pat = self.check_record_field_pat(f, &field_ty, bindings, reuse_ids);
                            checked_fields.push((f.name.node.clone(), f_pat));
                        }
                        // Open-row records may carry additional fields not listed here.
                        if !has_rest && tail.is_none() {
                            for fname in rec_fields.keys() {
                                if !seen.contains(fname) {
                                    self.diags.error(
                                        "E_MISSING_PATTERN_FIELD",
                                        format!(
                                            "record pattern does not mention field `{fname}` (add `{fname}` or `..`)"
                                        ),
                                        pat.span,
                                    );
                                }
                            }
                        }
                        TypedPattern {
                            kind: TypedPatternKind::Record {
                                fields: checked_fields,
                            },
                            ty: self.subst.resolve(&resolved_ty),
                            span: pat.span,
                        }
                    }
                    Ty::Var(_) => {
                        let mut rec_fields = BTreeMap::new();
                        let mut checked_fields = Vec::new();
                        let mut seen = BTreeSet::new();
                        for f in fields {
                            if !seen.insert(f.name.node.clone()) {
                                self.diags.error(
                                    "E_DUPLICATE_BINDING",
                                    format!("duplicate field `{}` in record pattern", f.name.node),
                                    f.name.span,
                                );
                                continue;
                            }
                            let ft = self.subst.fresh_var();
                            rec_fields.insert(
                                f.name.node.clone(),
                                RecordFieldTy {
                                    ty: ft.clone(),
                                    optional: false,
                                },
                            );
                            let f_pat = self.check_record_field_pat(f, &ft, bindings, reuse_ids);
                            checked_fields.push((f.name.node.clone(), f_pat));
                        }
                        let tail = if *has_rest {
                            let lacks: BTreeSet<String> = rec_fields.keys().cloned().collect();
                            Some(self.subst.fresh_record_row(lacks))
                        } else {
                            None
                        };
                        let rec_ty = Ty::Record {
                            fields: rec_fields,
                            tail,
                        };
                        let _ = self.unify_types(&resolved_ty, &rec_ty, pat.span);
                        TypedPattern {
                            kind: TypedPatternKind::Record {
                                fields: checked_fields,
                            },
                            ty: self.subst.resolve(&resolved_ty),
                            span: pat.span,
                        }
                    }
                    other => {
                        let s = self.subst.format_ty(&other);
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("record pattern cannot match non-record type `{s}`"),
                            pat.span,
                        );
                        TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: other,
                            span: pat.span,
                        }
                    }
                }
            }
            ast::PatternKind::Tuple(elems) => {
                let elem_tys = match resolved_ty.clone() {
                    Ty::Tuple(tys) => {
                        if tys.len() != elems.len() {
                            self.diags.error(
                                "E_PATTERN_ARITY",
                                format!(
                                    "tuple pattern has {} elements, expected {}",
                                    elems.len(),
                                    tys.len()
                                ),
                                pat.span,
                            );
                        }
                        tys
                    }
                    Ty::Var(_) => {
                        let fresh: Vec<Ty> =
                            (0..elems.len()).map(|_| self.subst.fresh_var()).collect();
                        let tup = Ty::Tuple(fresh.clone());
                        let _ = self.subst.unify_exact(&resolved_ty, &tup);
                        fresh
                    }
                    other => {
                        let s = self.subst.format_ty(&other);
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("tuple pattern cannot match non-tuple type `{s}`"),
                            pat.span,
                        );
                        return TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: other,
                            span: pat.span,
                        };
                    }
                };
                let mut checked_elems = Vec::new();
                for (p, t) in elems.iter().zip(elem_tys.iter()) {
                    checked_elems.push(self.check_pattern(
                        p,
                        t,
                        bindings,
                        reuse_ids,
                        false,
                        &BTreeSet::new(),
                    ));
                }
                TypedPattern {
                    kind: TypedPatternKind::Tuple(checked_elems),
                    ty: self.subst.resolve(&resolved_ty),
                    span: pat.span,
                }
            }
            ast::PatternKind::Array { elems, rest } => match resolved_ty.clone() {
                Ty::Array(elem_ty, len_dim) => {
                    let len_dim = self.subst.resolve_const_dim_lossy(&len_dim);
                    match &len_dim {
                        ConstDim::Concrete(len) => {
                            if rest.is_none() && elems.len() != *len {
                                self.diags.error(
                                    "E_PATTERN_ARITY",
                                    format!(
                                        "array pattern has {} elements, expected exact length {len}",
                                        elems.len()
                                    ),
                                    pat.span,
                                );
                            } else if rest.is_some() && elems.len() > *len {
                                self.diags.error(
                                    "E_PATTERN_ARITY",
                                    format!(
                                        "array pattern has {} prefix elements, exceeding array length {len}",
                                        elems.len()
                                    ),
                                    pat.span,
                                );
                            }
                        }
                        _ => {
                            // Only exact (non-rest) patterns constrain an unresolved const length.
                            if rest.is_none() {
                                if self
                                    .subst
                                    .unify_const_dim(&len_dim, &ConstDim::Concrete(elems.len()))
                                    .is_err()
                                {
                                    self.diags.error(
                                        "E_PATTERN_ARITY",
                                        format!(
                                            "array pattern has {} elements, incompatible with length `{len_dim}`",
                                            elems.len()
                                        ),
                                        pat.span,
                                    );
                                }
                            }
                        }
                    }
                    let mut checked_elems = Vec::new();
                    for p in elems {
                        checked_elems.push(self.check_pattern(
                            p,
                            &elem_ty,
                            bindings,
                            reuse_ids,
                            false,
                            &BTreeSet::new(),
                        ));
                    }
                    let rest_binding = if let Some(Some(rname)) = rest {
                        if bindings.contains_key(&rname.node) {
                            self.diags.error(
                                "E_DUPLICATE_BINDING",
                                format!(
                                    "duplicate identifier `{}` bound in the same pattern",
                                    rname.node
                                ),
                                rname.span,
                            );
                        }
                        let id = reuse_ids
                            .and_then(|m| m.get(&rname.node).copied())
                            .unwrap_or_else(|| self.alloc_local());
                        let rem_dim = match &len_dim {
                            // Saturate so error recovery on an already-diagnosed over-long prefix
                            // does not underflow.
                            ConstDim::Concrete(len) => {
                                ConstDim::Concrete(len.saturating_sub(elems.len()))
                            }
                            other => {
                                let sub = ConstDim::Sub(
                                    Box::new(other.clone()),
                                    Box::new(ConstDim::Concrete(elems.len())),
                                );
                                self.subst.resolve_const_dim_lossy(&sub)
                            }
                        };
                        let rty = Ty::Array(elem_ty.clone(), rem_dim);
                        bindings.insert(rname.node.clone(), (id, false, rty.clone(), rname.span));
                        Some((id, rname.node.clone(), rty))
                    } else {
                        None
                    };
                    TypedPattern {
                        kind: TypedPatternKind::Array {
                            elems: checked_elems,
                            rest: rest_binding,
                        },
                        ty: resolved_ty,
                        span: pat.span,
                    }
                }
                other => {
                    let s = self.subst.format_ty(&other);
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("array pattern cannot match non-array type `{s}`"),
                        pat.span,
                    );
                    TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: other,
                        span: pat.span,
                    }
                }
            },
        }
    }

    /// Typechecks a single field entry inside a record or nominal-record pattern.
    ///
    /// Explicit sub-patterns (`field: pat`) are delegated directly to [`Self::check_pattern`];
    /// shorthand fields (`field` or `mut field`) are desugared into a synthetic binding
    /// pattern anchored at the field name's span.
    ///
    /// # Arguments
    ///
    /// - `f`: Parsed record pattern field entry.
    /// - `field_ty`: Expected type of the matched field.
    /// - `bindings`: Output map accumulating bound variables.
    /// - `reuse_ids`: Optional [`LocalId`] reuse map for secondary or-pattern alternatives.
    ///
    /// # Returns
    ///
    /// The type-checked pattern for this field.
    fn check_record_field_pat(
        &mut self,
        f: &ast::RecordPatField,
        field_ty: &Ty,
        bindings: &mut PatBindings,
        reuse_ids: Option<&HashMap<String, LocalId>>,
    ) -> TypedPattern {
        if let Some(sub) = &f.pattern {
            self.check_pattern(sub, field_ty, bindings, reuse_ids, false, &BTreeSet::new())
        } else {
            let synthetic = ast::Pattern {
                kind: ast::PatternKind::Binding {
                    is_mut: f.is_mut,
                    name: f.name.node.clone(),
                },
                span: f.name.span,
            };
            self.check_pattern(
                &synthetic,
                field_ty,
                bindings,
                reuse_ids,
                false,
                &BTreeSet::new(),
            )
        }
    }

    /// Typechecks a general `match scrutinee { arms... }` expression.
    ///
    /// Supports nested structural patterns, guards with body-scoped smart-cast refinements,
    /// `|` or-patterns, flow narrowing for `null` and open variants, reachability warnings
    /// (`W_UNREACHABLE_PATTERN`), and Maranget exhaustiveness checking
    /// (`E_NON_EXHAUSTIVE_MATCH`).
    ///
    /// Simple unguarded `CheckedOverflow` matches (`#Ok(x)` / `#Overflow`) take the legacy
    /// `check_checked_overflow_match` fast path to emit `TypedExprKind::MatchChecked`.
    /// When no catch-all arm is present, inferred (non-explicit) open variant rows—including
    /// inferred `#Msg(..)` mailbox protocol rows—are closed to the matched tags before the
    /// final exhaustiveness check.
    ///
    /// # Arguments
    ///
    /// - `scrut_t`: Already type-checked scrutinee expression.
    /// - `arms`: Parsed match arms in source order.
    /// - `expected`: Optional bidirectional expected result type propagated into arm bodies.
    /// - `span`: Source span covering the entire `match` expression.
    ///
    /// # Returns
    ///
    /// A [`TypedExprKind::Match`] (or [`TypedExprKind::MatchChecked`]) expression whose type
    /// is the join of all arm body types, or `Unit` if `arms` is empty.
    pub(crate) fn check_general_match(
        &mut self,
        scrut_t: TypedExpr,
        arms: &[ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if arms.is_empty() {
            self.diags.error(
                "E_NON_EXHAUSTIVE_MATCH",
                "match expression must have at least one arm",
                span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span,
            };
        }

        // Preserve Sprint 1's `MatchChecked` fast path ONLY for exact 2-arm unguarded
        // `[#Ok(T) | #Overflow]` matches with simple binding/wildcard patterns (goldens!).
        let scrut_res = self.subst.resolve(&scrut_t.ty);
        if matches!(scrut_res, Ty::CheckedOverflow(_))
            && arms.iter().all(|a| {
                a.guard.is_none()
                    && matches!(
                        &a.pattern.kind,
                        ast::PatternKind::Tag { args, .. }
                            if args.iter().all(|p| matches!(
                                p.kind,
                                ast::PatternKind::Wildcard | ast::PatternKind::Binding { .. }
                            ))
                    )
            })
        {
            return self.check_checked_overflow_match(scrut_t, arms, expected, span);
        }

        let mut typed_arms: Vec<TypedMatchArm> = Vec::with_capacity(arms.len());
        let mut matrix: Vec<Vec<ExhPat>> = Vec::new();
        let mut null_handled = false;
        let mut eliminated_tags: BTreeSet<String> = BTreeSet::new();
        let mut acc_ty: Option<Ty> = None;

        let saved_sc = self.smart_casts.clone();
        let mut joined_sc: Option<crate::smart_cast::SmartCastState> = None;

        for arm in arms {
            self.smart_casts = saved_sc.clone();
            let mut bindings = PatBindings::new();
            let cur_scrut_ty = self.subst.resolve(&scrut_t.ty);
            let typed_pat = self.check_pattern(
                &arm.pattern,
                &cur_scrut_ty,
                &mut bindings,
                None,
                null_handled,
                &eliminated_tags,
            );

            // Check reachability against prior unguarded matrix rows.
            let exh_rows = self.lower_exh_pat(&typed_pat);
            let cur_ty_now = self.subst.resolve(&scrut_t.ty);
            let mut any_useful = false;
            for r in &exh_rows {
                if self.is_useful(&matrix, std::slice::from_ref(r), std::slice::from_ref(&cur_ty_now)) {
                    any_useful = true;
                    break;
                }
            }
            if !any_useful {
                self.diags.warning(
                    "W_UNREACHABLE_PATTERN",
                    "unreachable match arm: pattern is already covered by earlier arms",
                    arm.pattern.span,
                );
            }

            // Push bindings into scope for guard & body.
            self.push_scope();
            for (name, (id, is_mut, ty, span)) in &bindings {
                self.record_editor_type(*span, ty);
                self.scopes.last_mut().unwrap().insert(
                    name.clone(),
                    LocalBinding {
                        id: *id,
                        name: name.clone(),
                        is_mut: *is_mut,
                        ty: ty.clone(),
                    },
                );
            }

            let guard_t = if let Some(g) = &arm.guard {
                let gt = self.check_expr(g, Some(&Ty::bool()));
                self.coerce_or_error(&gt.ty, &Ty::bool(), g.span);
                // Apply smart-cast refinements from the guard (`if p != null`) inside the arm body.
                let refinements = self.analyze_cond_refinements_in_scope(g);
                self.smart_casts.apply_refinements(&refinements.when_true);
                Some(gt)
            } else {
                None
            };

            let body_t = self.check_expr(&arm.body, expected);
            self.pop_scope();

            // Diverging arms (`Never`) cannot flow out of the match, so exclude them from the join.
            if !self.is_never(&body_t.ty) {
                joined_sc = Some(match joined_sc {
                    None => self.smart_casts.clone(),
                    Some(prev) => prev.intersect(&self.smart_casts),
                });
            }

            acc_ty = Some(match acc_ty {
                None => body_t.ty.clone(),
                Some(prev) => self.join_types(&prev, &body_t.ty, arm.span),
            });

            // Only UNGUARDED arms contribute to exhaustiveness, null coverage, and row narrowing.
            if arm.guard.is_none() {
                if self.pattern_covers_null(&typed_pat) {
                    null_handled = true;
                }
                self.collect_covered_variant_tags(&typed_pat, &mut eliminated_tags);
                for r in exh_rows {
                    matrix.push(vec![r]);
                }
            }

            typed_arms.push(TypedMatchArm {
                pattern: typed_pat,
                guard: guard_t,
                body: body_t,
            });
        }

        self.smart_casts = joined_sc.unwrap_or(saved_sc);

        // If scrutinee was an inferred open variant with NO catch-all arm (e.g. `fn describe(res)`
        // matching `#Ok`, `#Empty`, `#InvalidInt`), seal its open variant row to the matched tags.
        let final_scrut_ty = self.subst.resolve(&scrut_t.ty);
        let has_catch_all = typed_arms.iter().any(|a| {
            a.guard.is_none()
                && matches!(
                    a.pattern.kind,
                    TypedPatternKind::Wildcard | TypedPatternKind::Binding { .. }
                )
        });
        if !has_catch_all {
            if let Ty::Variant {
                open_var: Some(oid),
                ..
            } = &final_scrut_ty
            {
                if !self.explicit_open_variant_rows.contains(&self.subst.find_variant_row(*oid)) {
                    // Close inferred open variant to the matched tags so `fn describe(res)` is exhaustive.
                    self.subst.close_variant_row(*oid);
                }
            }
        }

        // A mailbox protocol is inferred from the nested #Msg patterns.
        // Close only inferred rows. An explicitly open row still needs a fallback.
        if !has_catch_all
            && self
                .find_missing_witness(&matrix, &final_scrut_ty)
                .is_some()
            && let Ty::Variant { arms, .. } = self.subst.resolve(&scrut_t.ty)
            && let Some(
                [
                    Ty::Variant {
                        open_var: Some(row),
                        ..
                    },
                ],
            ) = arms.get("Msg").map(Vec::as_slice)
            && !self
                .explicit_open_variant_rows
                .contains(&self.subst.find_variant_row(*row))
        {
            self.subst.close_variant_row(*row);
        }
        // Run Maranget exhaustiveness check.
        let check_scrut_ty = self.subst.resolve(&scrut_t.ty);
        if let Some(witness) = self.find_missing_witness(&matrix, &check_scrut_ty) {
            self.diags.error(
                "E_NON_EXHAUSTIVE_MATCH",
                format!("non-exhaustive `match`: missing pattern `{witness}`"),
                span,
            );
        }

        let res_ty = acc_ty.unwrap_or_else(Ty::unit);
        TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(scrut_t),
                arms: typed_arms,
            },
            ty: res_ty,
            span,
        }
    }

    /// Typechecks `if let pat = scrut { then_block } else { else_branch }` for any pattern.
    ///
    /// Joins smart-cast states conservatively across branches (taking the surviving branch's
    /// state when the other diverges with `Never`). When `else_branch` is omitted, the
    /// `then_block` is coerced to `Unit`. Lowers directly to a two-arm
    /// [`TypedExprKind::Match`] with a wildcard fallback arm.
    ///
    /// # Arguments
    ///
    /// - `pattern`: Pattern matched against `scrutinee`.
    /// - `scrutinee`: Expression being matched.
    /// - `then_block`: Block evaluated when `pattern` matches, with bindings in scope.
    /// - `else_branch`: Optional fallback expression evaluated when `pattern` does not match.
    /// - `expected`: Optional bidirectional expected result type propagated to both branches.
    /// - `span`: Source span of the `if let` expression.
    ///
    /// # Returns
    ///
    /// A [`TypedExprKind::Match`] representing the desugared `if let` expression.
    pub(crate) fn check_general_if_let(
        &mut self,
        pattern: &ast::Pattern,
        scrutinee: &ast::Expr,
        then_block: &ast::Block,
        else_branch: Option<&ast::Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let scrut_t = self.check_expr(scrutinee, None);
        let scrut_ty = self.subst.resolve(&scrut_t.ty);

        let saved_sc = self.smart_casts.clone();
        let mut bindings = PatBindings::new();
        let typed_pat = self.check_pattern(
            pattern,
            &scrut_ty,
            &mut bindings,
            None,
            false,
            &BTreeSet::new(),
        );

        self.push_scope();
        for (name, (id, is_mut, ty, span)) in &bindings {
            self.record_editor_type(*span, ty);
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                LocalBinding {
                    id: *id,
                    name: name.clone(),
                    is_mut: *is_mut,
                    ty: ty.clone(),
                },
            );
        }
        let then_t = self.check_block(then_block, expected);
        let then_sc = self.smart_casts.clone();
        self.pop_scope();

        self.smart_casts = saved_sc.clone();
        let else_t = if let Some(el) = else_branch {
            let e = self.check_expr(el, expected);
            e
        } else {
            TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span,
            }
        };
        let else_sc = self.smart_casts.clone();

        // Conservative smart-cast join
        if self.is_never(&then_t.ty) && !self.is_never(&else_t.ty) {
            self.smart_casts = else_sc;
        } else if self.is_never(&else_t.ty) && !self.is_never(&then_t.ty) {
            self.smart_casts = then_sc;
        } else {
            self.smart_casts = then_sc.intersect(&else_sc);
        }

        let res_ty = if else_branch.is_some() {
            self.join_types(&then_t.ty, &else_t.ty, span)
        } else {
            self.coerce_or_error(&then_t.ty, &Ty::unit(), then_block.span);
            Ty::unit()
        };

        // Lower `if let` directly to a 2-arm `TypedExprKind::Match`.
        let arms = vec![
            TypedMatchArm {
                pattern: typed_pat,
                guard: None,
                body: TypedExpr {
                    ty: then_t.ty.clone(),
                    span: then_t.span,
                    kind: TypedExprKind::Block(then_t),
                },
            },
            TypedMatchArm {
                pattern: TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: self.subst.resolve(&scrut_t.ty),
                    span,
                },
                guard: None,
                body: else_t,
            },
        ];

        TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(scrut_t),
                arms,
            },
            ty: res_ty,
            span,
        }
    }

    /// Typechecks a `while let pat = scrut { body }` loop statement.
    ///
    /// Invalidates smart-casts for variables mutated in the loop before checking `scrutinee`,
    /// checks `body` inside a fresh loop context expecting `Unit`, and emits
    /// `E_TYPE_MISMATCH` if any `break` supplies a non-`Unit` value. Restores the pre-body
    /// smart-cast state on exit because loop iterations may execute zero or many times.
    ///
    /// # Arguments
    ///
    /// - `pattern`: Pattern matched on each iteration.
    /// - `scrutinee`: Expression re-evaluated on each iteration.
    /// - `body`: Loop body executed while `pattern` matches, with bindings in scope.
    /// - `span`: Source span of the `while let` statement.
    ///
    /// # Returns
    ///
    /// A [`crate::TypedStmt::WhileLet`] node.
    pub(crate) fn check_while_let_stmt(
        &mut self,
        pattern: &ast::Pattern,
        scrutinee: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> crate::TypedStmt {
        // Clear smart-casts for bindings mutated inside the loop before inspecting `scrutinee`
        // so later iterations do not rely on facts invalidated by earlier iterations.
        self.invalidate_mutated_in_loop(body, Some(scrutinee));
        let scrut_t = self.check_expr(scrutinee, None);
        let scrut_ty = self.subst.resolve(&scrut_t.ty);
        let mut bindings = PatBindings::new();
        let typed_pat = self.check_pattern(
            pattern,
            &scrut_ty,
            &mut bindings,
            None,
            false,
            &BTreeSet::new(),
        );
        self.push_scope();
        for (name, (id, is_mut, ty, span)) in &bindings {
            self.record_editor_type(*span, ty);
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                LocalBinding {
                    id: *id,
                    name: name.clone(),
                    is_mut: *is_mut,
                    ty: ty.clone(),
                },
            );
        }
        self.loops.push(crate::LoopContext {
            break_ty: None,
            saw_break: false,
        });
        let saved_sc = self.smart_casts.clone();
        let body_t = self.check_block(body, Some(&Ty::unit()));
        self.smart_casts = saved_sc;
        let loop_ctx = self.loops.pop().unwrap();
        if let Some(bt) = loop_ctx.break_ty
            && self.subst.resolve(&bt) != Ty::unit()
        {
            self.diags.error(
                "E_TYPE_MISMATCH",
                "`while let` loops evaluate to `Unit` and cannot `break` with a value",
                span,
            );
        }
        self.pop_scope();
        crate::TypedStmt::WhileLet {
            pattern: typed_pat,
            scrutinee: scrut_t,
            body: body_t,
            span,
        }
    }

    /// Typechecks a `let [mut] pat [: ty] = expr` statement.
    ///
    /// Fast-paths simple identifier bindings and wildcards to [`crate::TypedStmt::Let`],
    /// and checks general destructuring patterns against irrefutability
    /// (`E_REFUTABLE_LET_PATTERN`) to produce [`crate::TypedStmt::LetPat`].
    ///
    /// When aliasing a same-frame `Inbox` binding (`self.local_inbox(value)`) via a bare
    /// identifier pattern with a compatible (or omitted) annotation, this method calls
    /// `check_expr_inner` directly so the alias does not trigger `E_INBOX_ESCAPE`.
    ///
    /// # Arguments
    ///
    /// - `is_mut`: Whether the leading `let mut` modifier was present.
    /// - `pattern`: Binding or destructuring pattern on the left-hand side.
    /// - `ty_ann`: Optional explicit type annotation.
    /// - `value`: Initializer expression.
    /// - `span`: Source span of the `let` statement.
    ///
    /// # Returns
    ///
    /// A [`crate::TypedStmt::Let`] for simple/wildcard bindings or
    /// [`crate::TypedStmt::LetPat`] for destructuring patterns.
    pub(crate) fn check_let_stmt(
        &mut self,
        is_mut: bool,
        pattern: &ast::Pattern,
        ty_ann: Option<&ast::TypeExpr>,
        value: &ast::Expr,
        span: Span,
    ) -> crate::TypedStmt {
        let ann_ty = ty_ann.map(|te| self.resolve_type_expr(te));
        // Permit local aliasing of a same-frame `Inbox` handle by bypassing `check_expr`'s
        // unconditional escape rejection.
        let val_t = if self.local_inbox(value)
            && matches!(pattern.kind, ast::PatternKind::Binding { .. })
            && ann_ty
                .as_ref()
                .is_none_or(|t| matches!(t, Ty::Handle(bf_hir::HandleKind::Inbox, ..)))
        {
            self.check_expr_inner(value, ann_ty.as_ref())
        } else {
            self.check_expr(value, ann_ty.as_ref())
        };
        let target_ty = if let Some(at) = ann_ty {
            self.coerce_or_error(&val_t.ty, &at, value.span);
            at
        } else {
            val_t.ty.clone()
        };

        // Simple variable binding `let x = ...` or `let mut x = ...`
        if let ast::PatternKind::Binding {
            is_mut: pat_mut,
            name,
        } = &pattern.kind
        {
            let eff_mut = is_mut || *pat_mut;
            let id = self.alloc_local();
            self.register_shadow_check(name, pattern.span);
            self.record_editor_type(pattern.span, &target_ty);
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                LocalBinding {
                    id,
                    name: name.clone(),
                    is_mut: eff_mut,
                    ty: target_ty.clone(),
                },
            );
            return crate::TypedStmt::Let {
                id,
                name: name.clone(),
                is_mut: eff_mut,
                ty: target_ty,
                value: val_t,
                span,
            };
        }

        // Wildcard `let _ = ...`
        if matches!(pattern.kind, ast::PatternKind::Wildcard) {
            let id = self.alloc_local();
            return crate::TypedStmt::Let {
                id,
                name: "_".to_string(),
                is_mut: false,
                ty: target_ty,
                value: val_t,
                span,
            };
        }

        // General destructuring `let (mut a, b) = pair`, `let { host, port } = cfg`, `let UserId(raw) = uid`
        let mut bindings = PatBindings::new();
        let typed_pat = self.check_pattern(
            pattern,
            &target_ty,
            &mut bindings,
            None,
            false,
            &BTreeSet::new(),
        );
        if !self.is_pattern_irrefutable(&typed_pat) {
            self.diags.error(
                "E_REFUTABLE_LET_PATTERN",
                "refutable pattern in `let` binding; use `if let` or `match` instead",
                pattern.span,
            );
        }
        for (name, (id, b_mut, b_ty, b_span)) in bindings {
            self.register_shadow_check(&name, b_span);
            self.record_editor_type(b_span, &b_ty);
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                LocalBinding {
                    id,
                    name,
                    is_mut: b_mut || is_mut,
                    ty: b_ty,
                },
            );
        }
        crate::TypedStmt::LetPat {
            pattern: typed_pat,
            value: val_t,
            span,
        }
    }

    /// Resolves `ty` and unwraps a single nullable layer (`Ty::Nullable` or
    /// `Ty::Concrete(HirType::Nullable)`).
    ///
    /// # Arguments
    ///
    /// - `ty`: Type to inspect after substitution resolution.
    ///
    /// # Returns
    ///
    /// `Some(inner)` when `ty` is nullable; `None` otherwise.
    pub(crate) fn unwrap_nullable_ty(&self, ty: &Ty) -> Option<Ty> {
        match self.subst.resolve(ty) {
            Ty::Nullable(inner) => Some(*inner),
            Ty::Concrete(HirType::Nullable(inner)) => Some(Ty::Concrete(*inner)),
            _ => None,
        }
    }

    /// Computes a narrowed variant type after unconditionally matching `eliminated` tags.
    ///
    /// Removes every tag in `eliminated` from `ty`'s known arms. If `ty` carries an open
    /// row variable, allocates a linked narrowed row via
    /// `TypeSubst::fresh_narrowed_variant_row` so subsequent constraints stay synchronized
    /// with the parent row without re-introducing eliminated tags.
    ///
    /// # Arguments
    ///
    /// - `ty`: Scrutinee type to narrow.
    /// - `eliminated`: Tag names already unconditionally covered by earlier unguarded arms.
    ///
    /// # Returns
    ///
    /// `Some(narrowed)` if `ty` resolves to [`Ty::Variant`]; `None` otherwise.
    fn narrow_variant_ty(&mut self, ty: &Ty, eliminated: &BTreeSet<String>) -> Option<Ty> {
        match self.subst.resolve(ty) {
            Ty::Variant { arms, open_var } => {
                let mut rem = BTreeMap::new();
                for (k, v) in arms {
                    if !eliminated.contains(&k) {
                        rem.insert(k, v);
                    }
                }
                let narrowed_open = open_var.map(|oid| {
                    self.subst
                        .fresh_narrowed_variant_row(oid, eliminated.clone(), rem.clone())
                });
                Some(Ty::Variant {
                    arms: rem,
                    open_var: narrowed_open,
                })
            }
            _ => None,
        }
    }

    // =========================================================================
    // Maranget Pattern-Matrix Usefulness & Witness Algorithm
    // =========================================================================

    /// Lowers a [`TypedPattern`] into one or more constructor-algebra patterns ([`ExhPat`]).
    ///
    /// Or-patterns are expanded to disjunctive normal form (one entry per alternative),
    /// record fields are aligned into [`Self::record_field_order`] with wildcards for
    /// omitted fields, and prefix array patterns are padded with wildcards up to the
    /// concrete array length.
    fn lower_exh_pat(&self, pat: &TypedPattern) -> Vec<ExhPat> {
        match &pat.kind {
            TypedPatternKind::Wildcard | TypedPatternKind::Binding { .. } => {
                vec![ExhPat::Wild]
            }
            TypedPatternKind::UnitLit => vec![ExhPat::Ctor(ExhCtor::Unit, vec![])],
            TypedPatternKind::BoolLit(b) => vec![ExhPat::Ctor(ExhCtor::Bool(*b), vec![])],
            TypedPatternKind::IntLit { neg, val } => {
                vec![ExhPat::Ctor(ExhCtor::Int(*neg, *val), vec![])]
            }
            TypedPatternKind::FloatLit(v) => {
                vec![ExhPat::Ctor(ExhCtor::Float(v.to_bits()), vec![])]
            }
            TypedPatternKind::CharLit(c) => vec![ExhPat::Ctor(ExhCtor::Char(*c), vec![])],
            TypedPatternKind::StrLit(s) => vec![ExhPat::Ctor(ExhCtor::Str(s.clone()), vec![])],
            TypedPatternKind::NullLit => vec![ExhPat::Ctor(ExhCtor::Null, vec![])],
            TypedPatternKind::Some(inner) => self
                .lower_exh_pat(inner)
                .into_iter()
                .map(|p| ExhPat::Ctor(ExhCtor::Some, vec![p]))
                .collect(),
            TypedPatternKind::Tag { tag, args } => {
                let expanded_args = self.expand_exh_tuple(args);
                expanded_args
                    .into_iter()
                    .map(|a| ExhPat::Ctor(ExhCtor::Tag(tag.clone(), args.len()), a))
                    .collect()
            }
            TypedPatternKind::NominalWrap(inner) => self
                .lower_exh_pat(inner)
                .into_iter()
                .map(|p| ExhPat::Ctor(ExhCtor::Product(1), vec![p]))
                .collect(),
            TypedPatternKind::Tuple(elems) => {
                let n = elems.len();
                self.expand_exh_tuple(elems)
                    .into_iter()
                    .map(|a| ExhPat::Ctor(ExhCtor::Product(n), a))
                    .collect()
            }
            TypedPatternKind::Array { elems, .. } => {
                let len = match self.subst.resolve(&pat.ty) {
                    Ty::Array(_, ConstDim::Concrete(l)) => l,
                    _ => elems.len(),
                };
                let mut padded = self.expand_exh_tuple(elems);
                for row in &mut padded {
                    while row.len() < len {
                        row.push(ExhPat::Wild);
                    }
                }
                padded
                    .into_iter()
                    .map(|a| ExhPat::Ctor(ExhCtor::Product(len), a))
                    .collect()
            }
            TypedPatternKind::Record { fields } => {
                let field_names = self.record_field_order(&pat.ty);
                let mut aligned: Vec<Vec<ExhPat>> = vec![vec![]];
                for fname in &field_names {
                    let sub_opts = if let Some((_, fp)) = fields.iter().find(|(n, _)| n == fname) {
                        self.lower_exh_pat(fp)
                    } else {
                        vec![ExhPat::Wild]
                    };
                    let mut next = Vec::new();
                    for prefix in &aligned {
                        for opt in &sub_opts {
                            let mut row = prefix.clone();
                            row.push(opt.clone());
                            next.push(row);
                        }
                    }
                    aligned = next;
                }
                let n = field_names.len();
                aligned
                    .into_iter()
                    .map(|a| ExhPat::Ctor(ExhCtor::Product(n), a))
                    .collect()
            }
            TypedPatternKind::Or(alts) => alts.iter().flat_map(|a| self.lower_exh_pat(a)).collect(),
        }
    }

    /// Computes the Cartesian product of lowered alternatives across positional sub-patterns.
    ///
    /// Needed whenever elements of a tuple, array, or `#Tag` payload contain nested `|`
    /// or-patterns.
    fn expand_exh_tuple(&self, pats: &[TypedPattern]) -> Vec<Vec<ExhPat>> {
        let mut acc = vec![vec![]];
        for p in pats {
            let opts = self.lower_exh_pat(p);
            let mut next = Vec::new();
            for prefix in &acc {
                for opt in &opts {
                    let mut row = prefix.clone();
                    row.push(opt.clone());
                    next.push(row);
                }
            }
            acc = next;
        }
        acc
    }

    /// Returns the canonical field ordering used to align record patterns into product rows.
    ///
    /// Anonymous records follow [`BTreeMap`] alphabetical key order; nominal records follow
    /// their definition field order, matching [`Self::type_constructors`].
    fn record_field_order(&self, ty: &Ty) -> Vec<String> {
        match self.subst.resolve(ty) {
            Ty::Record { fields, .. } => fields.keys().cloned().collect(),
            Ty::Nominal { def_id, .. } => {
                let def = &self.nominal_defs[def_id.0 as usize];
                match &def.body {
                    NominalBodyKind::Record(fs) => fs.iter().map(|(n, _)| n.clone()).collect(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Returns `(all_constructors, is_complete_finite_set)` for a type `ty`.
    ///
    /// Types with open variant rows, non-concrete array lengths, arrays longer than 64
    /// elements, or infinite scalar domains (`Int`, `Float`, `Char`, `Str`, unresolved vars)
    /// report `is_complete_finite_set = false` so exhaustiveness requires a wildcard fallback.
    fn type_constructors(&self, ty: &Ty) -> (Vec<(ExhCtor, Vec<Ty>)>, bool) {
        match self.subst.resolve(ty) {
            Ty::Concrete(HirType::Unit) => (vec![(ExhCtor::Unit, vec![])], true),
            Ty::Concrete(HirType::Bool) => (
                vec![
                    (ExhCtor::Bool(true), vec![]),
                    (ExhCtor::Bool(false), vec![]),
                ],
                true,
            ),
            Ty::Nullable(inner) => (
                vec![(ExhCtor::Null, vec![]), (ExhCtor::Some, vec![*inner])],
                true,
            ),
            Ty::Concrete(HirType::Nullable(inner)) => (
                vec![
                    (ExhCtor::Null, vec![]),
                    (ExhCtor::Some, vec![Ty::Concrete(*inner)]),
                ],
                true,
            ),
            Ty::CheckedOverflow(ok_ty) => (
                vec![
                    (ExhCtor::Tag("Ok".to_string(), 1), vec![*ok_ty]),
                    (ExhCtor::Tag("Overflow".to_string(), 0), vec![]),
                ],
                true,
            ),
            Ty::Variant { arms, open_var } => {
                let ctors = arms
                    .into_iter()
                    .map(|(tag, ps)| {
                        let arity = ps.len();
                        (ExhCtor::Tag(tag, arity), ps)
                    })
                    .collect();
                (ctors, open_var.is_none())
            }
            Ty::Tuple(elems) => {
                let n = elems.len();
                (vec![(ExhCtor::Product(n), elems)], true)
            }
            Ty::Array(elem_ty, dim) => {
                let len = match dim {
                    ConstDim::Concrete(l) => l,
                    _ => return (Vec::new(), false),
                };
                if len > 64 {
                    // Avoid huge exhaustiveness product expansion on `[u8; 4096]`.
                    return (Vec::new(), false);
                }
                (vec![(ExhCtor::Product(len), vec![*elem_ty; len])], true)
            }
            Ty::Record { fields, .. } => {
                let tys: Vec<Ty> = fields.values().map(|rf| rf.ty.clone()).collect();
                let n = tys.len();
                (vec![(ExhCtor::Product(n), tys)], true)
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => match self.instantiate_nominal_body(def_id, &args, &const_args) {
                NominalBodyKind::Record(fs) => {
                    let tys: Vec<Ty> = fs.into_iter().map(|(_, rf)| rf.ty).collect();
                    let n = tys.len();
                    (vec![(ExhCtor::Product(n), tys)], true)
                }
                NominalBodyKind::Newtype(inner) => (vec![(ExhCtor::Product(1), vec![inner])], true),
                NominalBodyKind::Adt(arms) => (
                    vec![(
                        ExhCtor::Product(1),
                        vec![Ty::Variant {
                            arms,
                            open_var: None,
                        }],
                    )],
                    true,
                ),
            },
            // Infinite scalar domains (`Int`, `Float`, `Char`, `Str`, unresolved `Var`, etc.).
            _ => (Vec::new(), false),
        }
    }

    /// Computes Maranget's specialized matrix `S(ctor, matrix)`.
    ///
    /// Keeps rows whose leading column matches `ctor` (flattening its sub-patterns into the
    /// front columns) or is a wildcard (expanding it into `arity` wildcards), and drops rows
    /// headed by any other constructor.
    fn specialize_matrix(matrix: &[Vec<ExhPat>], ctor: &ExhCtor, arity: usize) -> Vec<Vec<ExhPat>> {
        let mut out = Vec::new();
        for row in matrix {
            if row.is_empty() {
                continue;
            }
            match &row[0] {
                ExhPat::Wild => {
                    let mut new_row = vec![ExhPat::Wild; arity];
                    new_row.extend_from_slice(&row[1..]);
                    out.push(new_row);
                }
                ExhPat::Ctor(c, sub) if c == ctor => {
                    let mut new_row = sub.clone();
                    while new_row.len() < arity {
                        new_row.push(ExhPat::Wild);
                    }
                    new_row.extend_from_slice(&row[1..]);
                    out.push(new_row);
                }
                _ => {}
            }
        }
        out
    }

    /// Computes Maranget's default matrix `D(matrix)`.
    ///
    /// Retains the tails of rows whose first column is [`ExhPat::Wild`], representing cases
    /// that match constructors not explicitly listed in column 0.
    fn default_matrix(matrix: &[Vec<ExhPat>]) -> Vec<Vec<ExhPat>> {
        let mut out = Vec::new();
        for row in matrix {
            if let Some(ExhPat::Wild) = row.first() {
                out.push(row[1..].to_vec());
            }
        }
        out
    }

    /// Implements Maranget's usefulness predicate `U(matrix, row)`.
    ///
    /// Returns `true` if there exists at least one value matching `row` that is not already
    /// matched by any row in `matrix`. Used in [`Self::check_general_match`] to detect
    /// unreachable arms (`W_UNREACHABLE_PATTERN`).
    fn is_useful(&self, matrix: &[Vec<ExhPat>], row: &[ExhPat], tys: &[Ty]) -> bool {
        if row.is_empty() {
            return matrix.is_empty();
        }
        if matrix.is_empty() {
            return true;
        }
        match &row[0] {
            ExhPat::Ctor(ctor, sub) => {
                let (ctors, _) = self.type_constructors(&tys[0]);
                let sub_tys = ctors
                    .iter()
                    .find(|(c, _)| c == ctor)
                    .map(|(_, st)| st.clone())
                    .unwrap_or_else(|| vec![Ty::unit(); sub.len()]);
                let arity = sub_tys.len();
                let spec_m = Self::specialize_matrix(matrix, ctor, arity);
                let mut spec_r = sub.clone();
                while spec_r.len() < arity {
                    spec_r.push(ExhPat::Wild);
                }
                spec_r.extend_from_slice(&row[1..]);
                let mut spec_t = sub_tys;
                spec_t.extend_from_slice(&tys[1..]);
                self.is_useful(&spec_m, &spec_r, &spec_t)
            }
            ExhPat::Wild => {
                let (ctors, is_complete) = self.type_constructors(&tys[0]);
                let seen_ctors: Vec<ExhCtor> = matrix
                    .iter()
                    .filter_map(|r| match r.first() {
                        Some(ExhPat::Ctor(c, _)) => Some(c.clone()),
                        _ => None,
                    })
                    .collect();

                if is_complete && ctors.iter().all(|(c, _)| seen_ctors.contains(c)) {
                    for (ctor, sub_tys) in &ctors {
                        let arity = sub_tys.len();
                        let spec_m = Self::specialize_matrix(matrix, ctor, arity);
                        let mut spec_r = vec![ExhPat::Wild; arity];
                        spec_r.extend_from_slice(&row[1..]);
                        let mut spec_t = sub_tys.clone();
                        spec_t.extend_from_slice(&tys[1..]);
                        if self.is_useful(&spec_m, &spec_r, &spec_t) {
                            return true;
                        }
                    }
                    false
                } else {
                    let def_m = Self::default_matrix(matrix);
                    self.is_useful(&def_m, &row[1..], &tys[1..])
                }
            }
        }
    }

    /// Searches for a single human-readable pattern missing from `matrix` for type `ty`.
    ///
    /// Returns `None` when `matrix` is exhaustive.
    fn find_missing_witness(&self, matrix: &[Vec<ExhPat>], ty: &Ty) -> Option<String> {
        let witnesses = self.find_witness_vec(matrix, std::slice::from_ref(ty))?;
        witnesses.into_iter().next()
    }

    /// Constructive Maranget witness search over a multi-column pattern matrix.
    ///
    /// Returns a vector of formatted patterns (one per column in `tys`) describing an
    /// uncovered value, or `None` if `matrix` exhaustively covers `tys`.
    fn find_witness_vec(&self, matrix: &[Vec<ExhPat>], tys: &[Ty]) -> Option<Vec<String>> {
        if tys.is_empty() {
            return if matrix.is_empty() {
                Some(Vec::new())
            } else {
                None
            };
        }
        if matrix.is_empty() {
            return Some(tys.iter().map(|t| self.default_witness_for_ty(t)).collect());
        }

        let (ctors, is_complete) = self.type_constructors(&tys[0]);
        let seen_ctors: Vec<ExhCtor> = matrix
            .iter()
            .filter_map(|r| match r.first() {
                Some(ExhPat::Ctor(c, _)) => Some(c.clone()),
                _ => None,
            })
            .collect();

        if seen_ctors.is_empty() {
            // Every row in `matrix` has `Wild` in column 0 — never expand `tys[0]` (essential
            // for termination on recursive nominal types like `List` / `Tree` / `Node`).
            let def_m = Self::default_matrix(matrix);
            let rest_w = self.find_witness_vec(&def_m, &tys[1..])?;
            let mut res = vec![self.default_witness_for_ty(&tys[0])];
            res.extend(rest_w);
            return Some(res);
        }

        if is_complete && !ctors.is_empty() {
            let missing_ctor = ctors.iter().find(|(c, _)| !seen_ctors.contains(c));
            if let Some((miss_c, miss_sub_tys)) = missing_ctor {
                // First check if any uncovered constructor has a witness via the default matrix.
                let def_m = Self::default_matrix(matrix);
                if let Some(rest_w) = self.find_witness_vec(&def_m, &tys[1..]) {
                    let sub_ws: Vec<String> = miss_sub_tys
                        .iter()
                        .map(|t| self.default_witness_for_ty(t))
                        .collect();
                    let head_w = self.format_witness_ctor(&tys[0], miss_c, &sub_ws);
                    let mut res = vec![head_w];
                    res.extend(rest_w);
                    return Some(res);
                }
                // Otherwise every missing constructor is covered by `Wild` rows in column 0;
                // only check constructors actually refined in `matrix`.
                for (ctor, sub_tys) in &ctors {
                    if !seen_ctors.contains(ctor) {
                        continue;
                    }
                    let arity = sub_tys.len();
                    let spec_m = Self::specialize_matrix(matrix, ctor, arity);
                    let mut spec_t = sub_tys.clone();
                    spec_t.extend_from_slice(&tys[1..]);
                    if let Some(mut sub_w) = self.find_witness_vec(&spec_m, &spec_t) {
                        let rest_w = sub_w.split_off(arity);
                        let head_w = self.format_witness_ctor(&tys[0], ctor, &sub_w);
                        let mut res = vec![head_w];
                        res.extend(rest_w);
                        return Some(res);
                    }
                }
                return None;
            }
            // All constructors of this finite type appear in `seen_ctors`: check each one.
            for (ctor, sub_tys) in &ctors {
                let arity = sub_tys.len();
                let spec_m = Self::specialize_matrix(matrix, ctor, arity);
                let mut spec_t = sub_tys.clone();
                spec_t.extend_from_slice(&tys[1..]);
                if let Some(mut sub_w) = self.find_witness_vec(&spec_m, &spec_t) {
                    let rest_w = sub_w.split_off(arity);
                    let head_w = self.format_witness_ctor(&tys[0], ctor, &sub_w);
                    let mut res = vec![head_w];
                    res.extend(rest_w);
                    return Some(res);
                }
            }
            None
        } else {
            let def_m = Self::default_matrix(matrix);
            let rest_w = self.find_witness_vec(&def_m, &tys[1..])?;
            let head_w = if let Ty::Variant {
                arms,
                open_var: Some(_),
            } = self.subst.resolve(&tys[0])
            {
                // Prefer reporting a known uncovered tag before generic `_`.
                if let Some((tag, ps)) = arms
                    .iter()
                    .find(|(t, ps)| !seen_ctors.contains(&ExhCtor::Tag((*t).clone(), ps.len())))
                {
                    if ps.is_empty() {
                        format!("#{tag}")
                    } else {
                        let us = vec!["_"; ps.len()].join(", ");
                        format!("#{tag}({us})")
                    }
                } else {
                    "_ (open variant tail)".to_string()
                }
            } else {
                "_".to_string()
            };
            let mut res = vec![head_w];
            res.extend(rest_w);
            Some(res)
        }
    }

    /// Returns the placeholder witness string for an unconstrained column of type `ty`
    /// (`"()"` for `Unit`, `"_"` for all other types).
    fn default_witness_for_ty(&self, ty: &Ty) -> String {
        match self.subst.resolve(ty) {
            Ty::Concrete(HirType::Unit) => "()".to_string(),
            _ => "_".to_string(),
        }
    }

    /// Formats a constructor and its formatted child witnesses back into Blowfish pattern syntax.
    ///
    /// Uses `ty` to distinguish the various shapes represented by [`ExhCtor::Product`]
    /// (tuples with trailing comma for arity 1, arrays, anonymous records, nominal records,
    /// and nominal newtype/ADT wrappers). [`ExhCtor::Some`] unwraps directly to its inner
    /// witness to match Blowfish's implicit nullable pattern syntax.
    fn format_witness_ctor(&self, ty: &Ty, ctor: &ExhCtor, args: &[String]) -> String {
        match ctor {
            ExhCtor::Unit => "()".to_string(),
            ExhCtor::Bool(b) => b.to_string(),
            ExhCtor::Null => "null".to_string(),
            ExhCtor::Some => args.first().cloned().unwrap_or_else(|| "_".to_string()),
            ExhCtor::Tag(tag, _) => {
                if args.is_empty() {
                    format!("#{tag}")
                } else {
                    format!("#{tag}({})", args.join(", "))
                }
            }
            ExhCtor::Product(_) => match self.subst.resolve(ty) {
                Ty::Tuple(_) => {
                    if args.len() == 1 {
                        format!("({},)", args[0])
                    } else {
                        format!("({})", args.join(", "))
                    }
                }
                Ty::Array(_, _) => format!("[{}]", args.join(", ")),
                Ty::Record { fields, .. } => {
                    let parts: Vec<String> = fields
                        .keys()
                        .zip(args.iter())
                        .map(|(k, v)| format!("{k}: {v}"))
                        .collect();
                    format!("{{ {} }}", parts.join(", "))
                }
                Ty::Nominal { def_id, .. } => {
                    let def = &self.nominal_defs[def_id.0 as usize];
                    match &def.body {
                        NominalBodyKind::Record(fs) => {
                            let parts: Vec<String> = fs
                                .iter()
                                .zip(args.iter())
                                .map(|((k, _), v)| format!("{k}: {v}"))
                                .collect();
                            format!("{} {{ {} }}", def.name, parts.join(", "))
                        }
                        NominalBodyKind::Adt(_) | NominalBodyKind::Newtype(_) => {
                            format!("{}({})", def.name, args.join(", "))
                        }
                    }
                }
                _ => "_".to_string(),
            },
            ExhCtor::Int(neg, v) => {
                if *neg {
                    format!("-{v}")
                } else {
                    v.to_string()
                }
            }
            ExhCtor::Float(bits) => format!("{}", f64::from_bits(*bits)),
            ExhCtor::Char(c) => format!("{c:?}"),
            ExhCtor::Str(s) => format!("{s:?}"),
        }
    }
}

/// Normalized constructor alphabet used by Maranget pattern-matrix exhaustiveness checks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExhCtor {
    /// Unit literal constructor `()`.
    Unit,
    /// Boolean literal constructor (`true` or `false`).
    Bool(bool),
    /// Nullable `null` constructor.
    Null,
    /// Implicit non-`null` constructor wrapping the inner value of a `T?`.
    Some,
    /// Variant tag constructor carrying `(tag_name, payload_arity)`.
    Tag(String, usize),
    /// Uniform fixed-arity product constructor for tuples, arrays, records, and nominals.
    Product(usize),
    /// Signed/magnitude integer literal constructor `(is_negative, abs_value)`.
    Int(bool, u128),
    /// Floating-point literal stored as raw IEEE 754 bits (`f64::to_bits`) for exact `Eq`.
    Float(u64),
    /// Character literal constructor.
    Char(char),
    /// String literal constructor.
    Str(String),
}

/// Simplified pattern cell inside a Maranget exhaustiveness matrix row.
#[derive(Debug, Clone)]
enum ExhPat {
    /// Irrefutable wildcard matching any value of the column's type.
    Wild,
    /// Constructor head applied to its positional sub-patterns.
    Ctor(ExhCtor, Vec<ExhPat>),
}

/// Retains references to imports used only by sibling submodules or future checks.
#[allow(dead_code)]
type _PatUnused = (NominalDefId, IntKind, TypedBlock);
