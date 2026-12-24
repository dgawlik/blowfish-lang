//! Type checking and desugaring for built-in types, collections, iteration, and `std::testing`.
//!
//! This submodule extends [`TypeChecker`] with the language's built-in surface syntax and
//! standard container APIs:
//!
//! - **Collections & memory handles**: `Str`, `Array[T]`, `[T; N]`,
//!   `RawVal[T]`, and `Weak[T]` (associated constructors, read/`mut self` methods, slicing,
//!   indexing, and target validity via [`TypeChecker::check_weak_target`]).
//! - **Iteration & loops**: range loops, direct collection loops, built-in snapshot iterators
//!   (`BuiltinIterKind`), user UFCS `iter(self)` / `next(mut self)` protocols
//!   (`ResolvedIterStep`), and `.map`/`.filter`/`.fold` combinators.
//! - **Places & operators**: arbitrary nested place assignment, field/module/associated-fn
//!   access, string interpolation, first-class ranges, right-associative `??` coalescing,
//!   structural `#Tag` construction, and postfix `?` error propagation.
//! - **Universal & testing helpers**: `.to_str()`, `.hash()`, nominal `.inner()`,
//!   `std::testing` assertions/probes, and shared call-site checks
//!   ([`TypeChecker::check_arity`], [`TypeChecker::reject_mut_args`],
//!   [`TypeChecker::require_mut_receiver`]) reused across `bf-types` (`concurrency`, `os`,
//!   `meta`, `interfaces`, and `lib`).

use super::*;

/// Built-in snapshot iterator backing types recognized by [`TypeChecker::builtin_iter_elem_ty`].
///
/// Each variant identifies one of the synthetic nominal iterator records populated in
/// [`BuiltinIterDefs`] and determines how [`TypeChecker::build_builtin_iter_next_expr`]
/// computes length, reads the next element, and advances the cursor `idx`.
#[derive(Debug, Clone)]
pub(super) enum BuiltinIterKind {
    /// Cursor over a runtime-sized `Array[T]`, indexing by element count and yielding `T`.
    DynArray,
    /// Cursor over a fixed-length array `[T; N]`, bounded by the compile-time dimension `N`.
    Array(ConstDim),
    /// Cursor over a UTF-8 `Str`, advancing `idx` by each decoded scalar's UTF-8 byte length.
    Str,
    /// Cursor over a UTF-8 `Str` yielding `(byte_offset, char)` pairs.
    CharIndices,
}

/// Strategy used to emit a single `.next()` step for a resolved iterator expression.
///
/// Produced by [`TypeChecker::resolve_protocol_iterator`] and consumed by
/// [`TypeChecker::build_iter_step_call`] to lower both protocol `for` loops and iterator
/// combinators (`.map`, `.filter`, `.fold`).
#[derive(Debug, Clone)]
enum ResolvedIterStep {
    /// Inline lowering to field reads, bounds check, and cursor update for a built-in iterator.
    Builtin(BuiltinIterKind),
    /// Direct call to a resolved user UFCS `next(mut self) -> [#Next(T) | #Done]` function.
    UserFn {
        /// Resolved callee identifier for `next`.
        fn_id: FnId,
        /// Instantiated `mut self` parameter type expected by `next`.
        param_ty: Ty,
        /// Instantiated return variant type (`[#Next(T) | #Done]`).
        ret_ty: Ty,
        /// Optional generic instantiation metadata for monomorphization.
        call_inst: Option<CallInst>,
    },
}

impl<'a> TypeChecker<'a> {
    /// Validates that `ty` is an eligible target for a non-null `Weak[T]` reference.
    ///
    /// Permits unresolved type variables (deferred until inference completes) and heap-managed
    /// or handle types (`RawVal`, `Array`, `Thread`, `Str`, `dyn`). Emits
    /// `E_WEAK_TARGET` at `span` for any other resolved type.
    pub(super) fn check_weak_target(&mut self, ty: &Ty, span: Span) {
        match self.subst.resolve(ty) {
            Ty::Var(_)
            | Ty::RawVal(_)
            | Ty::DynArray(_)
            | Ty::Handle(HandleKind::Thread, ..)
            | Ty::Concrete(HirType::Str | HirType::Dyn(_)) => {}
            _ => self.diags.error(
                "E_WEAK_TARGET",
                "Weak requires non-null Str, Array, RawVal, Thread or dyn",
                span,
            ),
        }
    }

    /// Type-checks `for pattern in iter { body }` and selects the lowest-overhead lowering.
    ///
    /// Dispatch follows three tiers:
    /// 1. Direct bounded range literals (`a..b`, `a..=b`) lower to [`TypedStmt::ForRange`],
    ///    requiring matching integer bounds.
    /// 2. Built-in collections and bounded first-class ranges (`[T; N]`, `Array[T]`,
    ///    `Range[T]`) lower to [`TypedStmt::ForCollection`].
    /// 3. Built-in iterators (`Str`, `*Iter`) and user UFCS `iter(self)` / `next(mut self)`
    ///    protocols desugar into a `let mut __for_it` + `while let #Next(...)` block via
    ///    [`Self::try_desugar_protocol_for_loop`].
    ///
    /// Emits `E_NOT_ITERABLE` and falls back to a unit dummy iterable if none of the tiers match,
    /// still checking `pattern` and `body` to surface nested errors.
    pub(super) fn check_for_stmt(
        &mut self,
        pattern: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> TypedStmt {
        // 1. Direct range literal `for pat in a..b` or `for pat in a..=b` -> zero-overhead counter loop.
        if let ast::ExprKind::Range {
            start: Some(s_ast),
            end: Some(e_ast),
            inclusive,
        } = &iter.kind
        {
            let s_t = self.check_expr(s_ast, None);
            let e_t = self.check_expr(e_ast, Some(&s_t.ty));
            let var_ty = self.join_types(&s_t.ty, &e_t.ty, iter.span);
            self.ensure_int(&var_ty, iter.span);

            let (var_id, var_name, body_block) =
                self.check_for_body_with_pattern(pattern, var_ty.clone(), body);

            return TypedStmt::ForRange {
                var_id,
                var_name,
                var_ty,
                start: s_t,
                end: e_t,
                inclusive: *inclusive,
                body: body_block,
                span,
            };
        }

        // 2. Built-in collections & bounded first-class ranges (`[T; N]`, `Array[T]`, `Range[T]`).
        let iter_t = self.check_expr(iter, None);
        let resolved = self.subst.resolve(&iter_t.ty);
        let builtin_elem = match &resolved {
            Ty::DynArray(inner) | Ty::Array(inner, _) => Some((**inner).clone()),
            Ty::Range(RangeKind::HalfOpen | RangeKind::Inclusive, Some(elem)) => {
                Some((**elem).clone())
            }
            _ => None,
        };
        if let Some(elem_ty) = builtin_elem {
            let (var_id, var_name, body_block) =
                self.check_for_body_with_pattern(pattern, elem_ty.clone(), body);
            return TypedStmt::ForCollection {
                var_id,
                var_name,
                var_ty: elem_ty,
                iter: iter_t,
                body: body_block,
                span,
            };
        }

        // 3. Built-in iterators and the user Iterable/Iterator protocol.
        if let Some(desugared) = self.try_desugar_protocol_for_loop(pattern, iter_t, body, span) {
            return desugared;
        }

        self.diags.error(
            "E_NOT_ITERABLE",
            format!(
                "cannot iterate over `{}` in `for` loop (expected bounded range, `[T; N]`, `Array[T]`, `Str`, or a type implementing `iter(self)` / `next(mut self) -> [#Next(T) | #Done]`)",
                self.subst.format_ty_with_defs(&resolved, &self.nominal_defs)
            ),
            iter.span,
        );
        let fallback_ty = self.subst.fresh_var();
        let (var_id, var_name, body_block) =
            self.check_for_body_with_pattern(pattern, fallback_ty.clone(), body);
        TypedStmt::ForCollection {
            var_id,
            var_name,
            var_ty: fallback_ty,
            iter: TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span: iter.span,
            },
            body: body_block,
            span,
        }
    }

    /// Checks a `for`-loop body inside a fresh lexical scope and loop context.
    ///
    /// Simple binding and wildcard patterns bind the loop variable directly. Any compound
    /// pattern binds a synthetic temporary `__for_elem_<id>`, validates irrefutability
    /// (emitting `E_REFUTABLE_LET_PATTERN` otherwise), registers shadow checks for all
    /// bound names, and prepends a [`TypedStmt::LetPat`] preamble to the checked body block.
    ///
    /// Returns `(loop_var_id, loop_var_name, checked_body)`.
    fn check_for_body_with_pattern(
        &mut self,
        pattern: &ast::Pattern,
        elem_ty: Ty,
        body: &ast::Block,
    ) -> (LocalId, String, TypedBlock) {
        self.push_scope();
        let (var_id, var_name, preamble_stmt) = match &pattern.kind {
            ast::PatternKind::Binding { is_mut, name } => {
                let id = self.alloc_local_binding(name.clone(), *is_mut, elem_ty, pattern.span);
                (id, name.clone(), None)
            }
            ast::PatternKind::Wildcard => {
                let id = self.alloc_local_binding("_".to_string(), false, elem_ty, pattern.span);
                (id, "_".to_string(), None)
            }
            _ => {
                // Full irrefutable pattern destructuring in `for` header (`for (k, v) in ...`, `for { x, y } in ...`)!
                let tmp_id = self.alloc_local();
                let tmp_name = format!("__for_elem_{}", tmp_id.0);
                let mut bindings = crate::patterns::PatBindings::new();
                let typed_pat = self.check_pattern(
                    pattern,
                    &elem_ty,
                    &mut bindings,
                    None,
                    false,
                    &BTreeSet::new(),
                );
                if !self.is_pattern_irrefutable(&typed_pat) {
                    self.diags.error(
                        "E_REFUTABLE_LET_PATTERN",
                        "refutable pattern in `for` loop header; use an irrefutable pattern or `match` inside the loop",
                        pattern.span,
                    );
                }
                for (name, (id, is_mut, b_ty, b_span)) in bindings {
                    self.register_shadow_check(&name, b_span);
                    self.scopes.last_mut().unwrap().insert(
                        name.clone(),
                        LocalBinding {
                            id,
                            name,
                            is_mut,
                            ty: b_ty,
                        },
                    );
                }
                let preamble = TypedStmt::LetPat {
                    pattern: typed_pat,
                    value: TypedExpr {
                        kind: TypedExprKind::Local(tmp_id, tmp_name.clone()),
                        ty: elem_ty,
                        span: pattern.span,
                    },
                    span: pattern.span,
                };
                (tmp_id, tmp_name, Some(preamble))
            }
        };

        self.loops.push(LoopContext {
            break_ty: Some(Ty::unit()),
            saw_break: false,
        });
        let mut body_block = self.check_block(body, Some(&Ty::unit()));
        self.loops.pop();
        self.pop_scope();

        if let Some(pre) = preamble_stmt {
            body_block.stmts.insert(0, pre);
        }
        (var_id, var_name, body_block)
    }

    /// Identifies whether `ty` is one of the built-in snapshot iterator nominal types.
    ///
    /// Returns `Some((kind, elem_ty))` describing the iterator's stepping strategy and the
    /// element type yielded inside `#Next(elem_ty)`, or `None` if `ty` is not a built-in
    /// iterator (or if [`BuiltinIterDefs`] has not yet been initialized).
    pub(super) fn builtin_iter_elem_ty(&self, ty: &Ty) -> Option<(BuiltinIterKind, Ty)> {
        let defs = self.builtin_iters?;
        match self.subst.resolve(ty) {
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                if def_id == defs.dyn_array_iter && args.len() == 1 {
                    Some((BuiltinIterKind::DynArray, args[0].clone()))
                } else if def_id == defs.array_iter && args.len() == 1 && const_args.len() == 1 {
                    Some((
                        BuiltinIterKind::Array(const_args[0].clone()),
                        args[0].clone(),
                    ))
                } else if def_id == defs.str_iter {
                    Some((BuiltinIterKind::Str, Ty::char()))
                } else if def_id == defs.char_indices {
                    Some((
                        BuiltinIterKind::CharIndices,
                        Ty::Tuple(vec![Ty::int(IntKind::Usize), Ty::char()]),
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Synthesizes a block expression that advances a mutable built-in iterator local
    /// (`it_id` / `it_name`) by one step and evaluates to `[#Next(elem_ty) | #Done]`.
    ///
    /// Captures the current `idx` into a temporary before checking bounds against the backing
    /// container's length, reading the element, updating `it.idx` via
    /// [`TypedStmt::FieldAssign`], and wrapping the result in `#Next(...)`.
    pub(super) fn build_builtin_iter_next_expr(
        &mut self,
        it_id: LocalId,
        it_name: String,
        it_ty: Ty,
        kind: BuiltinIterKind,
        elem_ty: Ty,
        span: Span,
    ) -> TypedExpr {
        let usize_ty = Ty::int(IntKind::Usize);
        let mut arms = BTreeMap::new();
        arms.insert("Next".to_string(), vec![elem_ty.clone()]);
        arms.insert("Done".to_string(), Vec::new());
        let next_ret_ty = Ty::Variant {
            arms,
            open_var: None,
        };

        let it_local = TypedExpr {
            kind: TypedExprKind::Local(it_id, it_name.clone()),
            ty: it_ty.clone(),
            span,
        };
        let idx_expr = TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: Box::new(it_local.clone()),
                field: "idx".to_string(),
            },
            ty: usize_ty.clone(),
            span,
        };
        let is_str = matches!(kind, BuiltinIterKind::Str | BuiltinIterKind::CharIndices);
        let data_ty = match &kind {
            BuiltinIterKind::DynArray => Ty::DynArray(Box::new(elem_ty.clone())),
            BuiltinIterKind::Array(dim) => Ty::Array(Box::new(elem_ty.clone()), dim.clone()),
            BuiltinIterKind::Str | BuiltinIterKind::CharIndices => Ty::str(),
        };
        let data_expr = TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: Box::new(it_local.clone()),
                field: "data".to_string(),
            },
            ty: data_ty.clone(),
            span,
        };
        let len_expr = match &kind {
            BuiltinIterKind::DynArray => TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(data_expr.clone()),
                    op: ReadMethodOp::DynArrayLen,
                    args: Vec::new(),
                },
                ty: usize_ty.clone(),
                span,
            },
            BuiltinIterKind::Array(dim) => TypedExpr {
                kind: TypedExprKind::ConstParam(dim.clone()),
                ty: usize_ty.clone(),
                span,
            },
            BuiltinIterKind::Str | BuiltinIterKind::CharIndices => TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(data_expr.clone()),
                    op: ReadMethodOp::StrByteLen,
                    args: Vec::new(),
                },
                ty: usize_ty.clone(),
                span,
            },
        };

        let idx_tmp_id = self.alloc_local();
        let idx_tmp_name = format!("__iter_idx_{}", idx_tmp_id.0);
        let let_idx = TypedStmt::Let {
            id: idx_tmp_id,
            name: idx_tmp_name.clone(),
            is_mut: false,
            ty: usize_ty.clone(),
            value: idx_expr,
            span,
        };
        let idx_ref = TypedExpr {
            kind: TypedExprKind::Local(idx_tmp_id, idx_tmp_name),
            ty: usize_ty.clone(),
            span,
        };
        let cond = TypedExpr {
            kind: TypedExprKind::Binary {
                op: HirBinaryOp::Lt,
                lhs: Box::new(idx_ref.clone()),
                rhs: Box::new(len_expr),
                operand_ty: usize_ty.clone(),
            },
            ty: Ty::bool(),
            span,
        };

        // The iterator holds a snapshot. Decode Str at the current byte
        // offset rather than rescanning the prefix for each scalar index.
        let value_ty = if is_str { Ty::char() } else { elem_ty.clone() };
        let elem_expr = TypedExpr {
            kind: if is_str {
                TypedExprKind::MethodCall {
                    receiver: Box::new(data_expr),
                    op: ReadMethodOp::StrDecode,
                    args: vec![(idx_ref.clone(), usize_ty.clone())],
                }
            } else {
                TypedExprKind::Index {
                    receiver: Box::new(data_expr),
                    index: Box::new(idx_ref.clone()),
                    index_expected: usize_ty.clone(),
                }
            },
            ty: value_ty.clone(),
            span,
        };
        let val_tmp_id = self.alloc_local();
        let val_tmp_name = format!("__iter_val_{}", val_tmp_id.0);
        let let_val = TypedStmt::Let {
            id: val_tmp_id,
            name: val_tmp_name.clone(),
            is_mut: false,
            ty: value_ty.clone(),
            value: elem_expr,
            span,
        };
        let inc_idx = TypedExpr {
            kind: TypedExprKind::Binary {
                op: HirBinaryOp::Add,
                lhs: Box::new(idx_ref.clone()),
                rhs: Box::new(TypedExpr {
                    kind: if is_str {
                        TypedExprKind::MethodCall {
                            receiver: Box::new(TypedExpr {
                                kind: TypedExprKind::Local(val_tmp_id, val_tmp_name.clone()),
                                ty: Ty::char(),
                                span,
                            }),
                            op: ReadMethodOp::CharUtf8Len,
                            args: vec![],
                        }
                    } else {
                        TypedExprKind::IntLit { neg: false, raw: 1 }
                    },
                    ty: usize_ty.clone(),
                    span,
                }),
                operand_ty: usize_ty.clone(),
            },
            ty: usize_ty,
            span,
        };
        let update_idx = TypedStmt::FieldAssign {
            target_id: it_id,
            target_name: it_name,
            target_ty: it_ty,
            path: vec![TypedFieldStep::Field {
                name: "idx".to_string(),
                span,
            }],
            value: inc_idx,
            span,
        };
        // The saved byte offset is the start of the scalar just decoded,
        // even though the iterator cursor has already advanced.
        let value = TypedExpr {
            kind: TypedExprKind::Local(val_tmp_id, val_tmp_name),
            ty: value_ty,
            span,
        };
        let item = if matches!(kind, BuiltinIterKind::CharIndices) {
            TypedExpr {
                kind: TypedExprKind::MakeTuple(vec![idx_ref, value]),
                ty: elem_ty,
                span,
            }
        } else {
            value
        };
        let next_variant = TypedExpr {
            kind: TypedExprKind::MakeVariant {
                tag: "Next".to_string(),
                payloads: vec![item],
            },
            ty: next_ret_ty.clone(),
            span,
        };
        let done_variant = TypedExpr {
            kind: TypedExprKind::MakeVariant {
                tag: "Done".to_string(),
                payloads: Vec::new(),
            },
            ty: next_ret_ty.clone(),
            span,
        };

        let if_expr = TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(cond),
                then_block: TypedBlock {
                    stmts: vec![let_val, update_idx],
                    tail: Some(Box::new(next_variant)),
                    ty: next_ret_ty.clone(),
                    span,
                },
                else_branch: Some(Box::new(done_variant)),
            },
            ty: next_ret_ty.clone(),
            span,
        };

        TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![let_idx],
                tail: Some(Box::new(if_expr)),
                ty: next_ret_ty.clone(),
                span,
            }),
            ty: next_ret_ty,
            span,
        }
    }

    /// Resolves `src` into an iterator initialization expression, step strategy, and element type.
    ///
    /// Wraps `Str` directly in a built-in `StrIter`, leaves existing built-in or user iterators
    /// untouched, and otherwise looks up a unique immutable UFCS `iter(self)` overload. It then
    /// resolves `.next()` on the resulting iterator type, checking effectfulness
    /// (`E_EFFECT_IN_PURE_FN`), recording call-graph edges, and verifying that user `next`
    /// returns a variant containing `#Next(T)` (arity 1) and `#Done`.
    ///
    /// Returns `None` if no unambiguous compatible `iter`/`next` pair exists.
    fn resolve_protocol_iterator(
        &mut self,
        src: TypedExpr,
        span: Span,
    ) -> Option<(TypedExpr, ResolvedIterStep, Ty)> {
        // First, if `src` is NOT already an iterator, check for a user UFCS `iter(self)` method!
        let it_expr = if self.subst.resolve(&src.ty) == Ty::str() {
            self.buffer_iterator(src, self.builtin_iters.unwrap().str_iter, span)
        } else if self.builtin_iter_elem_ty(&src.ty).is_some()
            || self.find_user_next_fn(&src.ty).is_some()
        {
            src
        } else {
            let iter_cands = self.lookup_fn_candidates_for_receiver("iter", &src.ty);
            let chosen = match self.resolve_fn_overload(&iter_cands, &src.ty) {
                crate::overload::OverloadResolution::Unique(id) => id,
                _ => return None,
            };
            let (inst_params, inst_ret, call_inst) =
                self.instantiate_fn_scheme(chosen.0 as usize, &[], span);
            if inst_params.len() != 1 || inst_params[0].0 {
                return None;
            }
            if self.fn_sigs[chosen.0 as usize].is_effectful && !self.cur_is_effectful() {
                self.diags.error(
                    "E_EFFECT_IN_PURE_FN",
                    format!(
                        "cannot call `effect fn` `iter` from pure function `{}`",
                        self.cur_callable_name()
                    ),
                    span,
                );
            }
            self.record_call_edge(chosen, span);
            self.coerce_or_error(&src.ty, &inst_params[0].1, span);
            TypedExpr {
                kind: TypedExprKind::Call {
                    callee: chosen,
                    callee_name: "iter".to_string(),
                    args: vec![TypedCallArg {
                        expr: src,
                        param_ty: inst_params[0].1.clone(),
                        mut_local: None,
                    }],
                    call_inst,
                },
                ty: self.subst.resolve(&inst_ret),
                span,
            }
        };

        // Now resolve `.next()` on `it_expr`: either built-in `*Iter` or user UFCS `next(mut self)`!
        if let Some((bkind, elem_ty)) = self.builtin_iter_elem_ty(&it_expr.ty) {
            return Some((it_expr, ResolvedIterStep::Builtin(bkind), elem_ty));
        }

        let next_fn = self.find_user_next_fn(&it_expr.ty)?;
        let (inst_params, inst_ret, call_inst) =
            self.instantiate_fn_scheme(next_fn.0 as usize, &[], span);
        if inst_params.len() != 1 || !inst_params[0].0 {
            return None;
        }
        if self.fn_sigs[next_fn.0 as usize].is_effectful && !self.cur_is_effectful() {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "cannot call `effect fn` `next` from pure function `{}`",
                    self.cur_callable_name()
                ),
                span,
            );
        }
        self.record_call_edge(next_fn, span);
        if self.unify_types(&it_expr.ty, &inst_params[0].1, span).is_err() {
            return None;
        }
        let ret_res = self.subst.resolve(&inst_ret);
        let elem_ty = match &ret_res {
            Ty::Variant { arms, .. } => {
                let next_ps = arms.get("Next")?;
                if next_ps.len() != 1 || !arms.contains_key("Done") {
                    return None;
                }
                next_ps[0].clone()
            }
            _ => return None,
        };
        Some((
            it_expr,
            ResolvedIterStep::UserFn {
                fn_id: next_fn,
                param_ty: inst_params[0].1.clone(),
                ret_ty: ret_res,
                call_inst,
            },
            elem_ty,
        ))
    }

    /// Looks up a unique single-parameter `next(mut self)` UFCS candidate for `recv_ty`.
    ///
    /// Returns `None` if no `next` candidate exists, overload resolution is ambiguous or
    /// unmatched, or the resolved function's lone parameter is not `mut`.
    fn find_user_next_fn(&self, recv_ty: &Ty) -> Option<FnId> {
        let cands = self.lookup_fn_candidates_for_receiver("next", recv_ty);
        if cands.is_empty() {
            return None;
        }
        match self.resolve_fn_overload(&cands, recv_ty) {
            crate::overload::OverloadResolution::Unique(id) => {
                let sig = &self.fn_sigs[id.0 as usize];
                if sig.params.len() == 1 && sig.params[0].2 {
                    Some(id)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Builds the typed expression representing one `.next()` step on mutable iterator local
    /// `it_id` / `it_name`, dispatching to either the inline built-in stepper or a direct call
    /// to the resolved user `next(mut self)` function.
    fn build_iter_step_call(
        &mut self,
        it_id: LocalId,
        it_name: String,
        it_ty: Ty,
        step: &ResolvedIterStep,
        elem_ty: Ty,
        span: Span,
    ) -> TypedExpr {
        match step {
            ResolvedIterStep::Builtin(kind) => self.build_builtin_iter_next_expr(
                it_id,
                it_name,
                it_ty,
                kind.clone(),
                elem_ty,
                span,
            ),
            ResolvedIterStep::UserFn {
                fn_id,
                param_ty,
                ret_ty,
                call_inst,
            } => TypedExpr {
                kind: TypedExprKind::Call {
                    callee: *fn_id,
                    callee_name: "next".to_string(),
                    args: vec![TypedCallArg {
                        expr: TypedExpr {
                            kind: TypedExprKind::Local(it_id, it_name),
                            ty: it_ty,
                            span,
                        },
                        param_ty: param_ty.clone(),
                        mut_local: Some(it_id),
                    }],
                    call_inst: call_inst.clone(),
                },
                ty: ret_ty.clone(),
                span,
            },
        }
    }

    /// Desugars a protocol-based `for pattern in src { body }` loop into a block binding a
    /// mutable iterator local (`__for_it_<id>`) followed by `while let #Next(pattern) = step`.
    ///
    /// Returns `None` if `src` does not resolve to a built-in or user iterator protocol.
    /// Emits `E_REFUTABLE_LET_PATTERN` when `pattern` is refutable.
    fn try_desugar_protocol_for_loop(
        &mut self,
        pattern: &ast::Pattern,
        src: TypedExpr,
        body: &ast::Block,
        span: Span,
    ) -> Option<TypedStmt> {
        let (it_init, step, elem_ty) = self.resolve_protocol_iterator(src, span)?;
        let it_ty = it_init.ty.clone();
        let it_id = self.alloc_local();
        let it_name = format!("__for_it_{}", it_id.0);

        let next_expr = self.build_iter_step_call(
            it_id,
            it_name.clone(),
            it_ty.clone(),
            &step,
            elem_ty.clone(),
            span,
        );
        let next_ty = next_expr.ty.clone();

        self.push_scope();
        let mut bindings = crate::patterns::PatBindings::new();
        let inner_pat = self.check_pattern(
            pattern,
            &elem_ty,
            &mut bindings,
            None,
            false,
            &BTreeSet::new(),
        );
        if !self.is_pattern_irrefutable(&inner_pat) {
            self.diags.error(
                "E_REFUTABLE_LET_PATTERN",
                "refutable pattern in `for` loop header",
                pattern.span,
            );
        }
        for (name, (id, is_mut, b_ty, b_span)) in bindings {
            self.register_shadow_check(&name, b_span);
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                LocalBinding {
                    id,
                    name,
                    is_mut,
                    ty: b_ty,
                },
            );
        }
        self.loops.push(LoopContext {
            break_ty: Some(Ty::unit()),
            saw_break: false,
        });
        let body_block = self.check_block(body, Some(&Ty::unit()));
        self.loops.pop();
        self.pop_scope();

        let next_pat = TypedPattern {
            kind: TypedPatternKind::Tag {
                tag: "Next".to_string(),
                args: vec![inner_pat],
            },
            ty: next_ty,
            span: pattern.span,
        };

        let block = TypedBlock {
            stmts: vec![
                TypedStmt::Let {
                    id: it_id,
                    name: it_name,
                    is_mut: true,
                    ty: it_ty,
                    value: it_init,
                    span,
                },
                TypedStmt::WhileLet {
                    pattern: next_pat,
                    scrutinee: next_expr,
                    body: body_block,
                    span,
                },
            ],
            tail: None,
            ty: Ty::unit(),
            span,
        };
        Some(TypedStmt::Expr(TypedExpr {
            kind: TypedExprKind::Block(block),
            ty: Ty::unit(),
            span,
        }))
    }

    /// Type-checks a projected place assignment (`target.f = val`, `target[i] = val`, or nested
    /// combinations such as `s.arr[i].f = val`).
    ///
    /// Requires the root binding to be declared `let mut` (otherwise emits `E_IMMUTABLE_ASSIGN`
    /// or `E_UNKNOWN_IDENT`). A single-step `target[idx] = val` checks for an `index_set`
    /// interface implementation on nominal/variable receivers first and otherwise preserves the
    /// dedicated [`TypedStmt::IndexAssign`] node. Multi-step chains walk each projection and
    /// emit [`TypedStmt::FieldAssign`], invalidating smart casts across the mutated local or
    /// place prefix.
    pub(super) fn check_index_assign(
        &mut self,
        target: &ast::Place,
        value: &ast::Expr,
        span: Span,
    ) -> TypedStmt {
        let binding = self.lookup_local_for_mutation(&target.base.node, target.base.span);
        let (target_id, target_ty) = match binding {
            Some(b) => {
                if !b.is_mut {
                    self.diags.error(
                        "E_IMMUTABLE_ASSIGN",
                        format!(
                            "cannot mutate fields/elements of immutable binding `{}`; declare it with `let mut {}`",
                            target.base.node, target.base.node
                        ),
                        target.base.span,
                    );
                }
                (b.id, b.ty)
            }
            None => {
                self.diags.error(
                    "E_UNKNOWN_IDENT",
                    format!("undefined variable `{}`", target.base.node),
                    target.base.span,
                );
                (LocalId(u32::MAX), self.subst.fresh_var())
            }
        };

        // Check whether any step in `target.projections` indexes into a user/nominal `IndexMut`
        // receiver (e.g. `v[i] = x`, `state.v[i] = x`, `grid[i][j] = x`, `v[i].field = x`).
        // Single-step `parent[idx] = val` dispatches to `index_set`; deeper chains dispatch to
        // `parent.index_modify(idx, fn(mut $slot) { $slot<rest> = val })` recursively.
        {
            let mut probe_ty = target_ty.clone();
            let mut prefix_expr = ast::Expr {
                kind: ast::ExprKind::Ident(target.base.node.clone()),
                span: target.base.span,
            };
            for (k, proj) in target.projections.iter().enumerate() {
                match proj {
                    ast::PlaceProj::Index(idx_ast) => {
                        if matches!(
                            self.subst.resolve(&probe_ty),
                            Ty::Nominal { .. } | Ty::Var(_)
                        ) {
                            let recv = self.check_expr_inner(&prefix_expr, None);
                            let is_last = k + 1 == target.projections.len();
                            if is_last {
                                let args = [idx_ast, value].map(|a| ast::CallArg {
                                    expr: a.clone(),
                                    span: a.span,
                                    is_mut: false,
                                });
                                if let Some(call) = self.interface_call(
                                    &prefix_expr,
                                    &recv,
                                    "index_set",
                                    &[],
                                    &args,
                                    span,
                                ) {
                                    self.smart_casts.invalidate_local(target_id);
                                    return TypedStmt::Expr(call);
                                }
                            } else {
                                let slot_name = format!("$slot_{}", self.alloc_local().0);
                                let param = ast::Param {
                                    is_mut: true,
                                    name: bf_diagnostics::Spanned::new(slot_name.clone(), span),
                                    ty: None,
                                    span,
                                };
                                let inner_place = ast::Place {
                                    base: bf_diagnostics::Spanned::new(slot_name, span),
                                    projections: target.projections[k + 1..].to_vec(),
                                    span,
                                };
                                let inner_stmt = ast::Stmt {
                                    kind: ast::StmtKind::Assign {
                                        target: inner_place,
                                        value: value.clone(),
                                    },
                                    span,
                                };
                                let callback = ast::Expr {
                                    kind: ast::ExprKind::Closure {
                                        effect: None,
                                        params: vec![param],
                                        ret_type: None,
                                        body: ast::Block {
                                            stmts: vec![inner_stmt],
                                            tail_expr: None,
                                            span,
                                        },
                                    },
                                    span,
                                };
                                let call_args = [
                                    ast::CallArg {
                                        expr: idx_ast.clone(),
                                        span: idx_ast.span,
                                        is_mut: false,
                                    },
                                    ast::CallArg {
                                        expr: callback,
                                        span,
                                        is_mut: false,
                                    },
                                ];
                                if let Some(call) = self.interface_call(
                                    &prefix_expr,
                                    &recv,
                                    "index_modify",
                                    &[],
                                    &call_args,
                                    span,
                                ) {
                                    self.smart_casts.invalidate_local(target_id);
                                    return TypedStmt::Expr(call);
                                }
                            }
                        }
                        break;
                    }
                    ast::PlaceProj::Field(fname) => {
                        let next_ty = match self.subst.resolve(&probe_ty) {
                            Ty::Record { fields, .. } => fields
                                .get(&fname.node)
                                .map(|rf| rf.ty.clone()),
                            Ty::Nominal {
                                def_id,
                                args,
                                const_args,
                            } => match self.instantiate_nominal_body(def_id, &args, &const_args) {
                                NominalBodyKind::Record(fs) => fs
                                    .into_iter()
                                    .find(|(n, _)| n == &fname.node)
                                    .map(|(_, rf)| rf.ty),
                                _ => None,
                            },
                            _ => None,
                        };
                        let Some(nt) = next_ty else { break };
                        probe_ty = nt;
                        prefix_expr = ast::Expr {
                            kind: ast::ExprKind::FieldAccess {
                                receiver: Box::new(prefix_expr),
                                field: fname.clone(),
                            },
                            span: fname.span,
                        };
                    }
                    ast::PlaceProj::TupleIndex(tidx) => {
                        let next_ty = match self.subst.resolve(&probe_ty) {
                            Ty::Tuple(elems) => elems.get(tidx.node).cloned(),
                            _ => None,
                        };
                        let Some(nt) = next_ty else { break };
                        probe_ty = nt;
                        prefix_expr = ast::Expr {
                            kind: ast::ExprKind::TupleIndex {
                                receiver: Box::new(prefix_expr),
                                index: tidx.clone(),
                            },
                            span: tidx.span,
                        };
                    }
                }
            }
        }

        // Single-step `target[idx] = val` preserves the dedicated `IndexAssign` fast-path.
        if target.projections.len() == 1
            && let ast::PlaceProj::Index(idx_ast) = &target.projections[0]
        {
            let (idx_expected, val_expected) =
                self.resolve_index_elem_ty(&target_ty, target.span, true);
            let idx_t = self.check_expr(idx_ast, Some(&idx_expected));
            self.coerce_or_error(&idx_t.ty, &idx_expected, idx_ast.span);
            let val_t = self.check_expr(value, Some(&val_expected));
            self.coerce_or_error(&val_t.ty, &val_expected, value.span);
            self.smart_casts.invalidate_local(target_id);

            return TypedStmt::IndexAssign {
                target_id,
                target_name: target.base.node.clone(),
                target_ty,
                index: idx_t,
                index_expected: idx_expected,
                value: val_t,
                value_expected: val_expected,
                span,
            };
        }

        // General arbitrarily nested place chain (`r.f = v`, `a[i][j] = v`, `s.arr[i] = v`, `arr[i].f = v`).
        let mut cur_ty = target_ty.clone();
        let mut steps = Vec::with_capacity(target.projections.len());
        let mut has_index_step = false;
        for proj in &target.projections {
            match proj {
                ast::PlaceProj::Field(f) => {
                    let fty = self.resolve_field_ty(&cur_ty, &f.node, f.span, true);
                    steps.push(TypedFieldStep::Field {
                        name: f.node.clone(),
                        span: f.span,
                    });
                    cur_ty = fty;
                }
                ast::PlaceProj::TupleIndex(idx) => {
                    let ety = self.resolve_tuple_elem_ty(&cur_ty, idx.node, idx.span);
                    steps.push(TypedFieldStep::TupleIndex {
                        index: idx.node,
                        span: idx.span,
                    });
                    cur_ty = ety;
                }
                ast::PlaceProj::Index(idx_ast) => {
                    has_index_step = true;
                    let (idx_expected, elem_ty) =
                        self.resolve_index_elem_ty(&cur_ty, idx_ast.span, true);
                    let idx_t = self.check_expr(idx_ast, Some(&idx_expected));
                    self.coerce_or_error(&idx_t.ty, &idx_expected, idx_ast.span);
                    steps.push(TypedFieldStep::Index {
                        index: Box::new(idx_t),
                        index_expected: idx_expected,
                        span: idx_ast.span,
                    });
                    cur_ty = elem_ty;
                }
            }
        }

        let val_t = self.check_expr(value, Some(&cur_ty));
        self.coerce_or_error(&val_t.ty, &cur_ty, value.span);

        // Index steps may alias any element of the root container, so conservatively
        // drop all smart casts on `target_id`; pure field paths narrow invalidation.
        if has_index_step {
            self.smart_casts.invalidate_local(target_id);
        } else if let Some(sp) = crate::smart_cast::extract_place_prefix(target, &|name| {
            self.lookup_local_readonly(name).map(|b| b.id)
        }) {
            self.smart_casts.invalidate_place(&sp);
        }

        TypedStmt::FieldAssign {
            target_id,
            target_name: target.base.node.clone(),
            target_ty,
            path: steps,
            value: val_t,
            span,
        }
    }

    /// Resolves the `(index_ty, element_ty)` pair for indexing into `container_ty`.
    ///
    /// Supports `Array[T]` and `[T; N]`. Emits `E_TYPE_MISMATCH` tailored
    /// by `for_write` and returns fresh type variables for non-indexable types.
    fn resolve_index_elem_ty(&mut self, container_ty: &Ty, span: Span, for_write: bool) -> (Ty, Ty) {
        match self.subst.resolve(container_ty) {
            Ty::DynArray(elem) | Ty::Array(elem, _) => (Ty::int(IntKind::Usize), *elem),
            other => {
                let verb = if for_write { "index-assign into" } else { "index into" };
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "cannot {verb} `{}` (expected `[T; N]`, `Array[T]`, or a type implementing `Index`)",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    span,
                );
                (self.subst.fresh_var(), self.subst.fresh_var())
            }
        }
    }

    /// Type-checks `receiver[index]` read expressions.
    ///
    /// `Str` indexing lowers to [`ReadMethodOp::StrIndex`] yielding `char`. User types
    /// implementing the `index` interface dispatch via [`Self::interface_call`] before falling
    /// back to built-in array indexing (`[T; N]` and `Array[T]`).
    pub(super) fn check_index_expr(
        &mut self,
        receiver: &ast::Expr,
        index: &ast::Expr,
        span: Span,
    ) -> TypedExpr {
        let recv_t = self.check_expr(receiver, None);
        if self.subst.resolve(&recv_t.ty) == Ty::str() {
            let expected = Ty::int(IntKind::Usize);
            let idx = self.check_expr(index, Some(&expected));
            self.coerce_or_error(&idx.ty, &expected, index.span);
            return TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(recv_t),
                    op: ReadMethodOp::StrIndex,
                    args: vec![(idx, expected)],
                },
                ty: Ty::char(),
                span,
            };
        }
        if let Some(call) = self.interface_call(
            receiver,
            &recv_t,
            "index",
            &[],
            &[ast::CallArg {
                expr: index.clone(),
                span: index.span,
                is_mut: false,
            }],
            span,
        ) {
            return call;
        }
        let (idx_expected, elem_ty) = self.resolve_index_elem_ty(&recv_t.ty, receiver.span, false);
        let idx_t = self.check_expr(index, Some(&idx_expected));
        self.coerce_or_error(&idx_t.ty, &idx_expected, index.span);
        TypedExpr {
            kind: TypedExprKind::Index {
                receiver: Box::new(recv_t),
                index: Box::new(idx_t),
                index_expected: idx_expected,
            },
            ty: elem_ty,
            span,
        }
    }

    /// Type-checks dot-access expressions (`receiver.field`).
    ///
    /// Handles three forms in priority order:
    /// 1. Associated function values on type references (`Type.func`).
    /// 2. Module-qualified constants or functions (`mod.CONST`, `mod.func`) when `mod` is not
    ///    shadowed by a lexical binding, emitting `E_UNKNOWN_STD_OP` for missing `std::*` items.
    /// 3. Value field access on `RcStats`, nominal records, and structural/row-polymorphic
    ///    records, applying any active flow-sensitive smart cast to the resulting expression.
    pub(super) fn check_field_access(
        &mut self,
        full_ast: &ast::Expr,
        receiver: &ast::Expr,
        field: &bf_diagnostics::Spanned<String>,
        span: Span,
    ) -> TypedExpr {
        // 1. Associated function value (`Type.func`)
        if let ast::ExprKind::TypeRef { path, .. } = &receiver.kind {
            if let Some(def_id) = self.lookup_nominal_path(path, receiver.span)
                && let Some(fn_id) = self.lookup_assoc_fn(def_id, &field.node, field.span)
            {
                return self.build_fn_value_expr(fn_id, None, span);
            }
        }

        // 2. Module-qualified const or function value (`mod.CONST`, `mod.func`)
        if let ast::ExprKind::Ident(mod_name) = &receiver.kind
            && self.lookup_any_lexical_readonly(mod_name).is_none()
        {
            if let Some((cty, cval, rodata_id)) =
                self.resolve_const_path(&[mod_name.clone(), field.node.clone()], span)
            {
                return self.const_to_typed_expr(cty, cval, rodata_id, span);
            }
            let cands = self.lookup_module_fns(mod_name, &field.node, span);
            if !cands.is_empty() {
                return self.build_fn_value_expr(cands[0], None, span);
            }
            if let Some(src_mod) = self.resolve_module_prefix(mod_name)
                && self.module_names[src_mod.0 as usize].starts_with("std::")
            {
                self.diags.error(
                    "E_UNKNOWN_STD_OP",
                    format!(
                        "unknown operation {}::{}",
                        self.module_names[src_mod.0 as usize], field.node
                    ),
                    span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                };
            }
        }

        let recv_t = self.check_expr(receiver, None);
        let field_ty = self.resolve_field_ty(&recv_t.ty, &field.node, field.span, false);
        let access = TypedExpr {
            kind: TypedExprKind::FieldAccess {
                receiver: Box::new(recv_t),
                field: field.node.clone(),
            },
            ty: field_ty,
            span,
        };
        self.maybe_apply_smart_cast(full_ast, access)
    }

    /// Type-checks an interpolated string `"{expr}..."`, folding chunks left-to-right with
    /// [`TypedExprKind::StrConcat`].
    ///
    /// Expression parts prefer an interface `to_str` method if available, pass `Str` values
    /// through unchanged, and otherwise wrap the value in universal [`TypedExprKind::ToStr`].
    /// An empty `parts` slice yields an empty string literal.
    pub(super) fn check_interp_str(&mut self, parts: &[ast::InterpPart], span: Span) -> TypedExpr {
        if parts.is_empty() {
            return TypedExpr {
                kind: TypedExprKind::StrLit(String::new()),
                ty: Ty::str(),
                span,
            };
        }
        let mut acc: Option<TypedExpr> = None;
        for part in parts {
            let chunk = match part {
                ast::InterpPart::Literal(s) => TypedExpr {
                    kind: TypedExprKind::StrLit(s.clone()),
                    ty: Ty::str(),
                    span,
                },
                ast::InterpPart::Expr(e) => {
                    let te = self.check_expr(e, None);
                    if let Some(call) = self.interface_call(e, &te, "to_str", &[], &[], span) {
                        call
                    } else if matches!(self.subst.resolve(&te.ty), Ty::Concrete(HirType::Str)) {
                        te
                    } else {
                        let es = te.span;
                        TypedExpr {
                            kind: TypedExprKind::ToStr(Box::new(te)),
                            ty: Ty::str(),
                            span: es,
                        }
                    }
                }
            };
            acc = Some(match acc {
                None => chunk,
                Some(prev) => TypedExpr {
                    kind: TypedExprKind::StrConcat {
                        lhs: Box::new(prev),
                        rhs: Box::new(chunk),
                    },
                    ty: Ty::str(),
                    span,
                },
            });
        }
        acc.unwrap()
    }

    /// Type-checks first-class range expressions (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
    ///
    /// Propagates the element type from `expected` when it is already a `Ty::Range`, joins
    /// endpoint types for bounded ranges, and enforces that any present endpoint is an integer.
    pub(super) fn check_range_expr(
        &mut self,
        start: Option<&ast::Expr>,
        end: Option<&ast::Expr>,
        inclusive: bool,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let exp_elem = expected.and_then(|e| match self.subst.resolve(e) {
            Ty::Range(_, Some(inner)) => Some(*inner),
            _ => None,
        });
        let (kind, s_t, e_t, elem_ty) = match (start, end, inclusive) {
            (Some(s), Some(e), false) => {
                let st = self.check_expr(s, exp_elem.as_ref());
                let et = self.check_expr(e, exp_elem.as_ref().or(Some(&st.ty)));
                let j = self.join_types(&st.ty, &et.ty, span);
                self.ensure_int(&j, span);
                (RangeKind::HalfOpen, Some(Box::new(st)), Some(Box::new(et)), Some(j))
            }
            (Some(s), Some(e), true) => {
                let st = self.check_expr(s, exp_elem.as_ref());
                let et = self.check_expr(e, exp_elem.as_ref().or(Some(&st.ty)));
                let j = self.join_types(&st.ty, &et.ty, span);
                self.ensure_int(&j, span);
                (RangeKind::Inclusive, Some(Box::new(st)), Some(Box::new(et)), Some(j))
            }
            (Some(s), None, false) => {
                let st = self.check_expr(s, exp_elem.as_ref());
                self.ensure_int(&st.ty, s.span);
                let ty = st.ty.clone();
                (RangeKind::From, Some(Box::new(st)), None, Some(ty))
            }
            (None, Some(e), false) => {
                let et = self.check_expr(e, exp_elem.as_ref());
                self.ensure_int(&et.ty, e.span);
                let ty = et.ty.clone();
                (RangeKind::To, None, Some(Box::new(et)), Some(ty))
            }
            (None, Some(e), true) => {
                let et = self.check_expr(e, exp_elem.as_ref());
                self.ensure_int(&et.ty, e.span);
                let ty = et.ty.clone();
                (RangeKind::ToInclusive, None, Some(Box::new(et)), Some(ty))
            }
            (None, None, false) => (RangeKind::Full, None, None, None),
            _ => (RangeKind::Full, None, None, None),
        };
        let ty = Ty::Range(kind, elem_ty.clone().map(Box::new));
        TypedExpr {
            kind: TypedExprKind::MakeRange {
                kind,
                start: s_t,
                end: e_t,
                elem_ty,
            },
            ty,
            span,
        }
    }

    /// Type-checks right-associative null-coalescing `lhs ?? rhs`.
    ///
    /// Requires `lhs` to have a nullable type `T?` (constraining unresolved variables to `T?`
    /// and emitting `E_TYPE_MISMATCH` otherwise). A diverging `rhs` (`Never`) preserves `T`;
    /// a nullable `rhs` keeps the result nullable; otherwise joins `T` and `rhs`.
    pub(super) fn check_coalesce_expr(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let l_exp = expected.map(|e| Ty::nullable(e.clone()));
        let l = self.check_expr(lhs, l_exp.as_ref());
        let inner_ty = match self.subst.resolve(&l.ty) {
            Ty::Nullable(inner) => *inner,
            Ty::Concrete(HirType::Nullable(inner)) => Ty::Concrete(*inner),
            Ty::Var(_) => {
                let fresh = self.subst.fresh_var();
                let _ = self.subst.unify_exact(&l.ty, &Ty::nullable(fresh.clone()));
                fresh
            }
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "`??` requires a nullable left-hand operand `T?`, found `{}`",
                        self.subst.format_ty(&other)
                    ),
                    lhs.span,
                );
                self.subst.fresh_var()
            }
        };
        let r = self.check_expr(rhs, Some(&inner_ty));
        let out_ty = match self.subst.resolve(&r.ty) {
            Ty::Concrete(HirType::Never) => self.subst.resolve(&inner_ty),
            Ty::Nullable(r_inner) => {
                let j = self.join_types(&inner_ty, &r_inner, span);
                Ty::nullable(j)
            }
            Ty::Concrete(HirType::Nullable(r_inner)) => {
                let j = self.join_types(&inner_ty, &Ty::Concrete(*r_inner), span);
                Ty::nullable(j)
            }
            _ => self.join_types(&inner_ty, &r.ty, span),
        };
        TypedExpr {
            kind: TypedExprKind::Coalesce {
                lhs: Box::new(l),
                rhs: Box::new(r),
                target_ty: out_ty.clone(),
            },
            ty: out_ty,
            span,
        }
    }

    /// Type-checks structural variant construction (`#Tag` or `#Tag(v1, v2, ...)`).
    ///
    /// Propagates payload expectations from `expected` when it is a variant or
    /// `CheckedOverflow` type, extends open variant rows, and checks tag membership and payload
    /// arity/types against closed variants (emitting `E_TYPE_MISMATCH` on mismatch).
    pub(super) fn check_tag_ctor(
        &mut self,
        name: &str,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        // Track tags constructed in private helpers so post-pass checking can emit
        // `W_UNMATCHED_TAG` typo warnings without flagging public APIs, `main`, or tests.
        let is_private_helper = {
            let sig = &self.fn_sigs[self.cur_fn_idx];
            !sig.is_pub && sig.name != "main" && !sig.name.starts_with("test_")
        };
        if name != "Ok" && is_private_helper {
            self.constructed_tags.push((name.to_string(), span));
        }

        let exp_payloads: Option<Vec<Ty>> = expected.and_then(|e| match self.subst.resolve(e) {
            Ty::Variant { arms, .. } => arms.get(name).cloned(),
            Ty::CheckedOverflow(inner) if name == "Ok" => Some(vec![*inner]),
            Ty::CheckedOverflow(_) if name == "Overflow" => Some(Vec::new()),
            _ => None,
        });

        let mut typed_payloads = Vec::with_capacity(args.len());
        let mut payload_tys = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            let ep = exp_payloads.as_ref().and_then(|ps| ps.get(i));
            let ta = self.check_expr(a, ep);
            let pty = if let Some(expected_p) = ep {
                self.coerce_or_error(&ta.ty, expected_p, a.span);
                expected_p.clone()
            } else {
                ta.ty.clone()
            };
            payload_tys.push(pty);
            typed_payloads.push(ta);
        }

        let mut arms = BTreeMap::new();
        arms.insert(name.to_string(), payload_tys.clone());

        let ty = if let Some(exp) = expected {
            match self.subst.resolve(exp) {
                Ty::CheckedOverflow(inner)
                    if (name == "Ok" && typed_payloads.len() == 1)
                        || (name == "Overflow" && typed_payloads.is_empty()) =>
                {
                    Ty::CheckedOverflow(inner)
                }
                Ty::Variant {
                    arms: exp_arms,
                    open_var: Some(oid),
                } => {
                    if self
                        .subst
                        .add_open_variant_arm(oid, name.to_string(), payload_tys.clone())
                        .is_err()
                    {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("conflicting payload type/arity for variant tag `#{name}`"),
                            span,
                        );
                    }
                    let mut merged = exp_arms;
                    merged.insert(name.to_string(), payload_tys);
                    Ty::Variant {
                        arms: merged,
                        open_var: Some(oid),
                    }
                }
                Ty::Variant {
                    arms: exp_arms,
                    open_var: None,
                } => {
                    if let Some(exp_ps) = exp_arms.get(name) {
                        if exp_ps.len() != typed_payloads.len() {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!(
                                    "variant tag `#{name}` expects {} payload argument(s), found {}",
                                    exp_ps.len(),
                                    typed_payloads.len()
                                ),
                                span,
                            );
                        } else {
                            for (pa, ep) in typed_payloads.iter().zip(exp_ps.iter()) {
                                self.coerce_or_error(&pa.ty, ep, pa.span);
                            }
                        }
                    } else {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "variant tag `#{name}` is not present in expected type `{}`",
                                self.subst.format_ty(exp)
                            ),
                            span,
                        );
                    }
                    Ty::Variant {
                        arms: exp_arms,
                        open_var: None,
                    }
                }
                _ => self.subst.fresh_open_variant(arms),
            }
        } else {
            self.subst.fresh_open_variant(arms)
        };

        TypedExpr {
            kind: TypedExprKind::MakeVariant {
                tag: name.to_string(),
                payloads: typed_payloads,
            },
            ty,
            span,
        }
    }

    /// Type-checks postfix `?` error propagation on `[#Ok(T) | ..r]` and `CheckedOverflow[T]`.
    ///
    /// Extracts the single `#Ok` payload as the expression's result type and forwards every
    /// other tag into the enclosing function's return type:
    /// - Unconstrained return `Ty::Var` is bound to a fresh open variant containing the errors.
    /// - Open variant returns merge the forwarded tags into their row variable.
    /// - Closed variant and `CheckedOverflow` returns verify compatibility (`E_TYPE_MISMATCH`).
    /// - Non-variant operands or return types emit `E_INVALID_TRY`.
    pub(super) fn check_try_expr(&mut self, inner: &ast::Expr, span: Span) -> TypedExpr {
        let scrut = self.check_expr(inner, None);
        let resolved = self.subst.resolve(&scrut.ty);
        let (ok_ty, err_arms): (Ty, BTreeMap<String, Vec<Ty>>) = match resolved {
            Ty::CheckedOverflow(ok) => {
                let mut errs = BTreeMap::new();
                errs.insert("Overflow".to_string(), Vec::new());
                (*ok, errs)
            }
            Ty::Variant { arms, .. } => {
                let Some(ok_ps) = arms.get("Ok").cloned() else {
                    self.diags.error(
                        "E_INVALID_TRY",
                        format!(
                            "postfix `?` requires a `[#Ok(T) | ..]` variant, found `{}`",
                            self.subst.format_ty(&scrut.ty)
                        ),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                };
                if ok_ps.len() != 1 {
                    self.diags.error(
                        "E_INVALID_TRY",
                        format!(
                            "postfix `?` requires `#Ok` to have 1 payload value, found {}",
                            ok_ps.len()
                        ),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
                let mut errs = BTreeMap::new();
                for (k, v) in arms {
                    if k != "Ok" {
                        errs.insert(k, v);
                    }
                }
                (ok_ps.into_iter().next().unwrap(), errs)
            }
            other => {
                self.diags.error(
                    "E_INVALID_TRY",
                    format!(
                        "postfix `?` operates only on `[#Ok(T) | ..]` variants (use `??`/`?.` for nullable `T?`), found `{}`",
                        self.subst.format_ty(&other)
                    ),
                    span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                };
            }
        };

        // Forward every error tag into the enclosing function's return variant.
        let cur_ret = self.subst.resolve(&self.cur_ret_ty);
        match cur_ret {
            Ty::Var(ret_id) => {
                let open_ret = self.subst.fresh_open_variant(err_arms);
                self.subst.bindings.insert(ret_id, open_ret);
            }
            Ty::Variant {
                open_var: Some(oid),
                ..
            } => {
                for (tag, payload) in err_arms {
                    if self
                        .subst
                        .add_open_variant_arm(oid, tag.clone(), payload)
                        .is_err()
                    {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "conflicting payload types for forwarded error tag `#{tag}` in `?`"
                            ),
                            span,
                        );
                    }
                }
            }
            Ty::Variant {
                arms: ret_arms,
                open_var: None,
            } => {
                for (tag, payload) in err_arms {
                    match ret_arms.get(&tag) {
                        Some(ret_ps) => {
                            if payload.len() != ret_ps.len() {
                                self.diags.error(
                                    "E_TYPE_MISMATCH",
                                    format!(
                                        "forwarded tag `#{tag}` payload arity ({}) does not match function return type ({})",
                                        payload.len(),
                                        ret_ps.len()
                                    ),
                                    span,
                                );
                            } else {
                                for (p1, p2) in payload.iter().zip(ret_ps.iter()) {
                                    self.coerce_or_error(p1, p2, span);
                                }
                            }
                        }
                        None => {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!(
                                    "`?` forwards error tag `#{tag}`, which is missing from function return type `{}`",
                                    self.subst.format_ty(&self.cur_ret_ty)
                                ),
                                span,
                            );
                        }
                    }
                }
            }
            Ty::CheckedOverflow(_) => {
                for (tag, payload) in err_arms {
                    if tag != "Overflow" || !payload.is_empty() {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("`?` forwards `#{tag}`, incompatible with `[#Ok(T) | #Overflow]`"),
                            span,
                        );
                    }
                }
            }
            other => {
                self.diags.error(
                    "E_INVALID_TRY",
                    format!(
                        "cannot use `?` inside a function returning `{}` (expected a `[#Ok(...) | ..]` variant)",
                        self.subst.format_ty(&other)
                    ),
                    span,
                );
            }
        }

        let target_ret_ty = self.cur_ret_ty.clone();
        TypedExpr {
            kind: TypedExprKind::Try {
                scrutinee: Box::new(scrut),
                ok_ty: ok_ty.clone(),
                target_ret_ty,
            },
            ty: ok_ty,
            span,
        }
    }

    /// Type-checks associated function and constructor calls (`Type.func(...)`).
    ///
    /// Resolves user-defined flat associated functions (`fn Type.func(...)`) on nominal types
    /// first, then dispatches built-in constructors for `Array` (`empty`, `new`, `from`),
    /// `Str` (`from_utf8`), `Int`/`Float` (`parse`), `Weak` (`new`, validated via
    /// [`Self::check_weak_target`]), and `RawVal` (`alloc`). Emits `E_UNKNOWN_METHOD` if
    /// neither matches.
    pub(super) fn check_assoc_call(
        &mut self,
        type_path: &[String],
        type_args: &[ast::TypeArg],
        method: &bf_diagnostics::Spanned<String>,
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // 1. User-defined flat associated function (`fn Type.func(...)`, `Type[Args].func(...)`).
        if let Some(def_id) = self.lookup_nominal_path(type_path, span)
            && let Some(fn_id) = self.lookup_assoc_fn(def_id, &method.node, method.span)
        {
            let disp = self.fn_sigs[fn_id.0 as usize].display_name.clone();
            return self.check_user_fn_call(fn_id, &disp, type_args, args, span);
        }

        // 2. Built-in associated constructors (`Str.*`, `Int.*`, `Float.*`, `Array.*`, `Weak.*`, `RawVal.*`).
        self.reject_mut_args(args);
        let type_name = type_path.last().map(|s| s.as_str()).unwrap_or("");
        match (type_name, method.node.as_str()) {
            ("Str", "from_utf8") => {
                self.check_arity("Str.from_utf8", args.len(), 1, span);
                let arr_u8 = Ty::DynArray(Box::new(Ty::int(IntKind::U8)));
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let b = self.check_expr(&a.expr, Some(&arr_u8));
                    self.coerce_or_error(&b.ty, &arr_u8, a.span);
                    targs.push((b, arr_u8));
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::StrFromUtf8,
                        args: targs,
                    },
                    ty: Ty::ok_err(Ty::str(), "InvalidUtf8", Some(Ty::int(IntKind::Usize))),
                    span,
                }
            }
            (name @ ("Int" | "Float"), "parse") => {
                let (op, ty, error) = if name == "Float" {
                    (CtorOp::FloatParse, Ty::float(FloatKind::F64), "InvalidFloat")
                } else {
                    (CtorOp::IntParse, Ty::int(IntKind::I64), "InvalidInt")
                };
                self.check_arity(&format!("{name}.parse"), args.len(), 1, span);
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let s = self.check_expr(&a.expr, Some(&Ty::str()));
                    self.coerce_or_error(&s.ty, &Ty::str(), a.span);
                    targs.push((s, Ty::str()));
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op,
                        args: targs,
                    },
                    ty: Ty::ok_err(ty, error, Some(Ty::str())),
                    span,
                }
            }
            ("Array", "empty") => {
                self.check_arity("Array.empty", args.len(), 0, span);
                let elem_ty = if type_args.len() == 1 {
                    self.resolve_type_arg_as_type(&type_args[0])
                } else if type_args.is_empty() {
                    self.subst.fresh_var()
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!(
                            "`Array.empty` takes at most 1 type argument, found {}",
                            type_args.len()
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                };
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::DynArrayEmpty,
                        args: Vec::new(),
                    },
                    ty: Ty::DynArray(Box::new(elem_ty)),
                    span,
                }
            }
            ("Array", "new") => {
                self.check_arity("Array.new", args.len(), 2, span);
                let elem_ty = if type_args.len() == 1 {
                    self.resolve_type_arg_as_type(&type_args[0])
                } else if type_args.is_empty() {
                    self.subst.fresh_var()
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!(
                            "`Array.new` takes at most 1 type argument, found {}",
                            type_args.len()
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                };
                let mut targs = Vec::new();
                if let Some(a0) = args.first() {
                    let len = self.check_expr(&a0.expr, Some(&Ty::int(IntKind::Usize)));
                    self.coerce_or_error(&len.ty, &Ty::int(IntKind::Usize), a0.span);
                    targs.push((len, Ty::int(IntKind::Usize)));
                }
                let final_elem = if let Some(a1) = args.get(1) {
                    let expected = if type_args.len() == 1 {
                        Some(&elem_ty)
                    } else {
                        None
                    };
                    let fill = self.check_expr(&a1.expr, expected);
                    if type_args.len() == 1 {
                        self.coerce_or_error(&fill.ty, &elem_ty, a1.span);
                        targs.push((fill, elem_ty.clone()));
                        elem_ty
                    } else {
                        let ft = self.subst.resolve(&fill.ty);
                        targs.push((fill, ft.clone()));
                        ft
                    }
                } else {
                    elem_ty
                };
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::DynArrayNew,
                        args: targs,
                    },
                    ty: Ty::DynArray(Box::new(final_elem)),
                    span,
                }
            }
            ("Array", "from") => {
                self.check_arity("Array.from", args.len(), 1, span);
                let expected_elem = if type_args.len() == 1 {
                    Some(self.resolve_type_arg_as_type(&type_args[0]))
                } else {
                    if !type_args.is_empty() {
                        self.diags.error(
                            "E_TYPE_ARITY",
                            format!(
                                "`Array.from` takes at most 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        );
                    }
                    None
                };
                let mut targs = Vec::new();
                let mut out_elem = expected_elem
                    .clone()
                    .unwrap_or_else(|| self.subst.fresh_var());
                if let Some(a0) = args.first() {
                    let src = self.check_expr(&a0.expr, None);
                    match self.subst.resolve(&src.ty) {
                        Ty::Array(elem, dim) => {
                            if let Some(exp) = &expected_elem {
                                self.coerce_or_error(&elem, exp, a0.span);
                                out_elem = exp.clone();
                            } else {
                                out_elem = *elem;
                            }
                            let src_ty = Ty::Array(Box::new(out_elem.clone()), dim);
                            targs.push((src, src_ty));
                        }
                        other => {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!(
                                    "`Array.from` expects a fixed-size array `[T; N]`, found `{}`",
                                    self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                                ),
                                a0.span,
                            );
                        }
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::DynArrayFromFixed,
                        args: targs,
                    },
                    ty: Ty::DynArray(Box::new(out_elem)),
                    span,
                }
            }
            ("Array", "from_fn") => {
                self.check_arity("Array.from_fn", args.len(), 2, span);
                let out_elem = if type_args.len() == 1 {
                    self.resolve_type_arg_as_type(&type_args[0])
                } else if type_args.is_empty() {
                    self.subst.fresh_var()
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!(
                            "`Array.from_fn` takes at most 1 type argument, found {}",
                            type_args.len()
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                };
                let usize_ty = Ty::int(IntKind::Usize);
                let len_expr = if let Some(a0) = args.first() {
                    let e = self.check_expr(&a0.expr, Some(&usize_ty));
                    self.coerce_or_error(&e.ty, &usize_ty, a0.span);
                    e
                } else {
                    TypedExpr {
                        kind: TypedExprKind::IntLit { neg: false, raw: 0 },
                        ty: usize_ty.clone(),
                        span,
                    }
                };
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![usize_ty.clone()],
                    ret: Box::new(out_elem.clone()),
                    effect: cb_eff,
                };
                let fn_expr = if let Some(a1) = args.get(1) {
                    let ft = self.check_expr(&a1.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a1.span);
                    self.enforce_callback_effects(&ft, "Array.from_fn", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb.clone(),
                        span,
                    }
                };
                let elem_ty = self.subst.resolve(&out_elem);
                let arr_ty = Ty::DynArray(Box::new(elem_ty.clone()));
                // Desugar into:
                //   { let __n: usize = len; let __f = f;
                //     if __n == 0 { Array.empty() } else {
                //       let mut __out = Array.new(__n, __f(0));
                //       for __i in 1..__n { __out[__i] = __f(__i) }
                //       __out
                //     } }
                let n_id = self.alloc_local();
                let n_name = format!("__arr_n_{}", n_id.0);
                let f_id = self.alloc_local();
                let f_name = format!("__arr_f_{}", f_id.0);
                let out_id = self.alloc_local();
                let out_name = format!("__arr_out_{}", out_id.0);
                let i_id = self.alloc_local();
                let i_name = format!("__arr_i_{}", i_id.0);

                let n_ref = TypedExpr {
                    kind: TypedExprKind::Local(n_id, n_name.clone()),
                    ty: usize_ty.clone(),
                    span,
                };
                let f_ref = TypedExpr {
                    kind: TypedExprKind::Local(f_id, f_name.clone()),
                    ty: fn_expr.ty.clone(),
                    span,
                };
                let zero_expr = TypedExpr {
                    kind: TypedExprKind::IntLit { neg: false, raw: 0 },
                    ty: usize_ty.clone(),
                    span,
                };
                let one_expr = TypedExpr {
                    kind: TypedExprKind::IntLit { neg: false, raw: 1 },
                    ty: usize_ty.clone(),
                    span,
                };
                let call0 = TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        callee: Box::new(f_ref.clone()),
                        args: vec![(zero_expr.clone(), usize_ty.clone())],
                        mut_local: None,
                    },
                    ty: elem_ty.clone(),
                    span,
                };
                let seed_out = TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::DynArrayNew,
                        args: vec![
                            (n_ref.clone(), usize_ty.clone()),
                            (call0, elem_ty.clone()),
                        ],
                    },
                    ty: arr_ty.clone(),
                    span,
                };
                let i_ref = TypedExpr {
                    kind: TypedExprKind::Local(i_id, i_name.clone()),
                    ty: usize_ty.clone(),
                    span,
                };
                let call_i = TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        callee: Box::new(f_ref),
                        args: vec![(i_ref.clone(), usize_ty.clone())],
                        mut_local: None,
                    },
                    ty: elem_ty.clone(),
                    span,
                };
                let loop_body = TypedBlock {
                    stmts: vec![TypedStmt::IndexAssign {
                        target_id: out_id,
                        target_name: out_name.clone(),
                        target_ty: arr_ty.clone(),
                        index: i_ref,
                        index_expected: usize_ty.clone(),
                        value: call_i,
                        value_expected: elem_ty,
                        span,
                    }],
                    tail: None,
                    ty: Ty::unit(),
                    span,
                };
                let else_block = TypedBlock {
                    stmts: vec![
                        TypedStmt::Let {
                            id: out_id,
                            name: out_name.clone(),
                            is_mut: true,
                            ty: arr_ty.clone(),
                            value: seed_out,
                            span,
                        },
                        TypedStmt::ForRange {
                            var_id: i_id,
                            var_name: i_name,
                            var_ty: usize_ty.clone(),
                            start: one_expr,
                            end: n_ref.clone(),
                            inclusive: false,
                            body: loop_body,
                            span,
                        },
                    ],
                    tail: Some(Box::new(TypedExpr {
                        kind: TypedExprKind::Local(out_id, out_name),
                        ty: arr_ty.clone(),
                        span,
                    })),
                    ty: arr_ty.clone(),
                    span,
                };
                let then_block = TypedBlock {
                    stmts: Vec::new(),
                    tail: Some(Box::new(TypedExpr {
                        kind: TypedExprKind::CtorCall {
                            op: CtorOp::DynArrayEmpty,
                            args: Vec::new(),
                        },
                        ty: arr_ty.clone(),
                        span,
                    })),
                    ty: arr_ty.clone(),
                    span,
                };
                let cond = TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: HirBinaryOp::Eq,
                        lhs: Box::new(n_ref),
                        rhs: Box::new(zero_expr),
                        operand_ty: usize_ty.clone(),
                    },
                    ty: Ty::bool(),
                    span,
                };
                let if_expr = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(cond),
                        then_block,
                        else_branch: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::Block(else_block),
                            ty: arr_ty.clone(),
                            span,
                        })),
                    },
                    ty: arr_ty.clone(),
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                id: n_id,
                                name: n_name,
                                is_mut: false,
                                ty: usize_ty,
                                value: len_expr,
                                span,
                            },
                            TypedStmt::Let {
                                id: f_id,
                                name: f_name,
                                is_mut: false,
                                ty: fn_expr.ty.clone(),
                                value: fn_expr,
                                span,
                            },
                        ],
                        tail: Some(Box::new(if_expr)),
                        ty: arr_ty.clone(),
                        span,
                    }),
                    ty: arr_ty,
                    span,
                }
            }
            ("Weak", "new") | ("RawVal", "alloc") => {
                let weak = type_name == "Weak";
                let name = if weak { "Weak.new" } else { "RawVal.alloc" };
                self.check_arity(name, args.len(), 1, span);
                if type_args.len() > 1 {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!("{name} takes at most one type argument"),
                        span,
                    );
                }
                let exp_elem = if type_args.len() == 1 {
                    Some(self.resolve_type_arg_as_type(&type_args[0]))
                } else {
                    None
                };
                let (val_t, elem_ty) = if let Some(a) = args.first() {
                    let vt = self.check_expr(&a.expr, exp_elem.as_ref());
                    let et = if let Some(exp) = exp_elem {
                        self.coerce_or_error(&vt.ty, &exp, a.span);
                        exp
                    } else {
                        vt.ty.clone()
                    };
                    (vt, et)
                } else {
                    (
                        TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: Ty::unit(),
                            span,
                        },
                        exp_elem.unwrap_or_else(|| self.subst.fresh_var()),
                    )
                };
                let (op, ty) = if weak {
                    self.check_weak_target(&elem_ty, span);
                    (CtorOp::WeakNew, Ty::Weak(Box::new(elem_ty.clone())))
                } else {
                    (CtorOp::RawValAlloc, Ty::RawVal(Box::new(elem_ty.clone())))
                };
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op,
                        args: vec![(val_t, elem_ty)],
                    },
                    ty,
                    span,
                }
            }
            _ => {
                self.diags.error(
                    "E_UNKNOWN_METHOD",
                    format!("unknown associated function `{type_name}.{}`", method.node),
                    method.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                }
            }
        }
    }

    /// Validates and propagates effects from a callback passed to `.map`, `.filter`, or `.fold`.
    ///
    /// Emits `E_EFFECT_IN_PURE_FN` if the callback carries any concrete or open effect row
    /// while the enclosing function is pure, and records each concrete effect tag directly on
    /// the caller.
    fn enforce_callback_effects(&mut self, fn_expr: &TypedExpr, method_name: &str, span: Span) {
        let mut concrete = EffectSet::new();
        let mut has_open = false;
        self.collect_fn_arg_effects(&fn_expr.ty, &mut concrete, &mut has_open);
        if !self.cur_is_effectful() && (!concrete.is_empty() || has_open) {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "calling `.{method_name}` with an effectful callback requires an `effect fn` caller"
                ),
                span,
            );
        }
        for tag in concrete {
            self.record_direct_effect(tag);
        }
    }

    /// Type-checks `.map(f)`, `.filter(f)`, and `.fold(init, f)` directly on built-in
    /// arrays and bounded ranges (`[T; N]`, `Array[T]`, `Range[T]`).
    ///
    /// Emits dedicated [`TypedExprKind::CollectionMap`], [`TypedExprKind::CollectionFilter`],
    /// and [`TypedExprKind::CollectionFold`] nodes. Mapping a fixed-size array preserves its
    /// compile-time length `array_len`; filtering always produces an `Array[elem_ty]`. Returns
    /// `None` for any method name other than `map`, `filter`, or `fold`.
    fn check_collection_hof(
        &mut self,
        recv: TypedExpr,
        elem_ty: Ty,
        array_len: Option<ConstDim>,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        match m {
            "map" => {
                self.reject_mut_args(args);
                self.check_arity("map", args.len(), 1, span);
                let out_elem = self.subst.fresh_var();
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![elem_ty],
                    ret: Box::new(out_elem.clone()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a) = args.first() {
                    let ft = self.check_expr(&a.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a.span);
                    self.enforce_callback_effects(&ft, "map", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                let resolved_out = self.subst.resolve(&out_elem);
                let ret_ty = match array_len {
                    Some(dim) => Ty::Array(Box::new(resolved_out), dim),
                    None => Ty::DynArray(Box::new(resolved_out)),
                };
                Some(TypedExpr {
                    kind: TypedExprKind::CollectionMap {
                        receiver: Box::new(recv),
                        func: Box::new(func_t),
                    },
                    ty: ret_ty,
                    span,
                })
            }
            "filter" => {
                self.reject_mut_args(args);
                self.check_arity("filter", args.len(), 1, span);
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![elem_ty.clone()],
                    ret: Box::new(Ty::bool()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a) = args.first() {
                    let ft = self.check_expr(&a.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a.span);
                    self.enforce_callback_effects(&ft, "filter", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                Some(TypedExpr {
                    kind: TypedExprKind::CollectionFilter {
                        receiver: Box::new(recv),
                        func: Box::new(func_t),
                    },
                    ty: Ty::DynArray(Box::new(elem_ty)),
                    span,
                })
            }
            "fold" => {
                self.reject_mut_args(args);
                self.check_arity("fold", args.len(), 2, span);
                let init_t = if let Some(a0) = args.first() {
                    self.check_expr(&a0.expr, None)
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    }
                };
                let acc_ty = init_t.ty.clone();
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![acc_ty.clone(), elem_ty],
                    ret: Box::new(acc_ty.clone()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a1) = args.get(1) {
                    let ft = self.check_expr(&a1.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a1.span);
                    self.enforce_callback_effects(&ft, "fold", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                let final_acc = self.subst.resolve(&acc_ty);
                Some(TypedExpr {
                    kind: TypedExprKind::CollectionFold {
                        receiver: Box::new(recv),
                        init: Box::new(init_t),
                        func: Box::new(func_t),
                    },
                    ty: final_acc,
                    span,
                })
            }
            _ => None,
        }
    }

    /// Desugars `.map(f)`, `.filter(f)`, and `.fold(init, f)` on any built-in or user iterator
    /// into a `while let #Next(x) = step` loop block.
    ///
    /// Evaluates the iterator and callback once into synthetic locals before looping, checks
    /// Builds `(vec_ty, vec_new_expr, push_stmt)` for iterator `.map` / `.filter` HOF lowering
    /// backed by pure-Blowfish `std::vec::Vec[T]` (`Vec.new` + `std::vec::push`).
    fn build_hof_vec_ops(
        &mut self,
        out_id: LocalId,
        out_name: &str,
        elem_ty: Ty,
        item_expr: TypedExpr,
        span: Span,
    ) -> (Ty, TypedExpr, TypedStmt) {
        if let Some(&vec_mod) = self.mod_by_name.get("std::vec")
            && let Some(&vec_def_id) = self.nominal_by_mod_name.get(&(vec_mod, "Vec".to_string()))
            && let Some(&vec_new_id) = self.assoc_fns.get(&(vec_def_id, "new".to_string()))
            && let Some(push_id) = self
                .fn_by_mod_name
                .get(&(vec_mod, "push".to_string()))
                .and_then(|v| v.first().copied())
            && self.fn_sigs[vec_new_id.0 as usize].is_polymorphic
            && self.fn_sigs[push_id.0 as usize].is_polymorphic
        {
            let vec_ty = Ty::Nominal {
                def_id: vec_def_id,
                args: vec![elem_ty.clone()],
                const_args: Vec::new(),
            };
            let (_new_params, new_ret, new_inst) =
                self.instantiate_fn_scheme(vec_new_id.0 as usize, &[], span);
            let _ = self.unify_types(&new_ret, &vec_ty, span);
            self.record_call_edge(vec_new_id, span);
            let vec_new_expr = TypedExpr {
                kind: TypedExprKind::Call {
                    callee: vec_new_id,
                    callee_name: "Vec.new".to_string(),
                    args: Vec::new(),
                    call_inst: new_inst,
                },
                ty: vec_ty.clone(),
                span,
            };
            let (push_params, _push_ret, push_inst) =
                self.instantiate_fn_scheme(push_id.0 as usize, &[], span);
            if push_params.len() == 2 {
                let _ = self.unify_types(&push_params[0].1, &vec_ty, span);
                let _ = self.unify_types(&push_params[1].1, &elem_ty, span);
            }
            self.record_call_edge(push_id, span);
            let push_stmt = TypedStmt::Expr(TypedExpr {
                kind: TypedExprKind::Call {
                    callee: push_id,
                    callee_name: "push".to_string(),
                    args: vec![
                        TypedCallArg {
                            expr: TypedExpr {
                                kind: TypedExprKind::Local(out_id, out_name.to_string()),
                                ty: vec_ty.clone(),
                                span,
                            },
                            param_ty: vec_ty.clone(),
                            mut_local: Some(out_id),
                        },
                        TypedCallArg {
                            expr: item_expr,
                            param_ty: elem_ty,
                            mut_local: None,
                        },
                    ],
                    call_inst: push_inst,
                },
                ty: Ty::unit(),
                span,
            });
            return (vec_ty, vec_new_expr, push_stmt);
        }

        self.diags.error(
            "E_UNKNOWN_TYPE",
            "iterator `.map`/`.filter` requires `std::vec::Vec` to be loaded",
            span,
        );
        let fallback_ty = Ty::DynArray(Box::new(elem_ty));
        let fallback_new = TypedExpr {
            kind: TypedExprKind::CtorCall {
                op: CtorOp::DynArrayEmpty,
                args: Vec::new(),
            },
            ty: fallback_ty.clone(),
            span,
        };
        let fallback_push = TypedStmt::Expr(TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: Ty::unit(),
            span,
        });
        (fallback_ty, fallback_new, fallback_push)
    }

    /// results into a `Vec` for `map`/`filter` or a mutable accumulator for `fold`. Returns
    /// `None` if `m` is not one of those three combinators.
    fn check_iterator_hof(
        &mut self,
        recv: TypedExpr,
        step: ResolvedIterStep,
        elem_ty: Ty,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        let it_ty = recv.ty.clone();
        let it_id = self.alloc_local();
        let it_name = format!("__hof_it_{}", it_id.0);
        let let_it = TypedStmt::Let {
            id: it_id,
            name: it_name.clone(),
            is_mut: true,
            ty: it_ty.clone(),
            value: recv,
            span,
        };
        let next_expr =
            self.build_iter_step_call(it_id, it_name, it_ty, &step, elem_ty.clone(), span);
        let next_ty = next_expr.ty.clone();

        let elem_id = self.alloc_local();
        let elem_name = format!("__hof_el_{}", elem_id.0);
        let next_pat = TypedPattern {
            kind: TypedPatternKind::Tag {
                tag: "Next".to_string(),
                args: vec![TypedPattern {
                    kind: TypedPatternKind::Binding {
                        id: elem_id,
                        name: elem_name.clone(),
                        is_mut: false,
                        narrow_to: None,
                    },
                    ty: elem_ty.clone(),
                    span,
                }],
            },
            ty: next_ty,
            span,
        };
        let elem_local = TypedExpr {
            kind: TypedExprKind::Local(elem_id, elem_name),
            ty: elem_ty.clone(),
            span,
        };

        match m {
            "map" => {
                self.reject_mut_args(args);
                self.check_arity("map", args.len(), 1, span);
                let out_elem = self.subst.fresh_var();
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![elem_ty.clone()],
                    ret: Box::new(out_elem.clone()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a) = args.first() {
                    let ft = self.check_expr(&a.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a.span);
                    self.enforce_callback_effects(&ft, "map", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                let fn_id = self.alloc_local();
                let fn_name = format!("__hof_fn_{}", fn_id.0);
                let fn_ty = func_t.ty.clone();
                let out_elem_res = self.subst.resolve(&out_elem);
                let out_id = self.alloc_local();
                let out_name = format!("__hof_out_{}", out_id.0);

                let call_f = TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        mut_local: None,
                        callee: Box::new(TypedExpr {
                            kind: TypedExprKind::Local(fn_id, fn_name.clone()),
                            ty: fn_ty.clone(),
                            span,
                        }),
                        args: vec![(elem_local, elem_ty)],
                    },
                    ty: out_elem_res.clone(),
                    span,
                };
                let (vec_ty, vec_new_expr, push_stmt) =
                    self.build_hof_vec_ops(out_id, &out_name, out_elem_res, call_f, span);
                let while_stmt = TypedStmt::WhileLet {
                    pattern: next_pat,
                    scrutinee: next_expr,
                    body: TypedBlock {
                        stmts: vec![push_stmt],
                        tail: None,
                        ty: Ty::unit(),
                        span,
                    },
                    span,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            let_it,
                            TypedStmt::Let {
                                id: fn_id,
                                name: fn_name,
                                is_mut: false,
                                ty: fn_ty,
                                value: func_t,
                                span,
                            },
                            TypedStmt::Let {
                                id: out_id,
                                name: out_name.clone(),
                                is_mut: true,
                                ty: vec_ty.clone(),
                                value: vec_new_expr,
                                span,
                            },
                            while_stmt,
                        ],
                        tail: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::Local(out_id, out_name),
                            ty: vec_ty.clone(),
                            span,
                        })),
                        ty: vec_ty.clone(),
                        span,
                    }),
                    ty: vec_ty,
                    span,
                })
            }
            "filter" => {
                self.reject_mut_args(args);
                self.check_arity("filter", args.len(), 1, span);
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![elem_ty.clone()],
                    ret: Box::new(Ty::bool()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a) = args.first() {
                    let ft = self.check_expr(&a.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a.span);
                    self.enforce_callback_effects(&ft, "filter", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                let fn_id = self.alloc_local();
                let fn_name = format!("__hof_fn_{}", fn_id.0);
                let fn_ty = func_t.ty.clone();
                let out_id = self.alloc_local();
                let out_name = format!("__hof_out_{}", out_id.0);

                let call_pred = TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        mut_local: None,
                        callee: Box::new(TypedExpr {
                            kind: TypedExprKind::Local(fn_id, fn_name.clone()),
                            ty: fn_ty.clone(),
                            span,
                        }),
                        args: vec![(elem_local.clone(), elem_ty.clone())],
                    },
                    ty: Ty::bool(),
                    span,
                };
                let (vec_ty, vec_new_expr, push_stmt) =
                    self.build_hof_vec_ops(out_id, &out_name, elem_ty, elem_local, span);
                let if_stmt = TypedStmt::Expr(TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(call_pred),
                        then_block: TypedBlock {
                            stmts: vec![push_stmt],
                            tail: None,
                            ty: Ty::unit(),
                            span,
                        },
                        else_branch: None,
                    },
                    ty: Ty::unit(),
                    span,
                });
                let while_stmt = TypedStmt::WhileLet {
                    pattern: next_pat,
                    scrutinee: next_expr,
                    body: TypedBlock {
                        stmts: vec![if_stmt],
                        tail: None,
                        ty: Ty::unit(),
                        span,
                    },
                    span,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            let_it,
                            TypedStmt::Let {
                                id: fn_id,
                                name: fn_name,
                                is_mut: false,
                                ty: fn_ty,
                                value: func_t,
                                span,
                            },
                            TypedStmt::Let {
                                id: out_id,
                                name: out_name.clone(),
                                is_mut: true,
                                ty: vec_ty.clone(),
                                value: vec_new_expr,
                                span,
                            },
                            while_stmt,
                        ],
                        tail: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::Local(out_id, out_name),
                            ty: vec_ty.clone(),
                            span,
                        })),
                        ty: vec_ty.clone(),
                        span,
                    }),
                    ty: vec_ty,
                    span,
                })
            }
            "fold" => {
                self.reject_mut_args(args);
                self.check_arity("fold", args.len(), 2, span);
                let init_t = if let Some(a0) = args.first() {
                    self.check_expr(&a0.expr, None)
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    }
                };
                let acc_ty = init_t.ty.clone();
                let cb_eff = self.subst.fresh_effect_row_open(EffectSet::new());
                let exp_cb = Ty::Fn {
                    inout: false,
                    params: vec![acc_ty.clone(), elem_ty.clone()],
                    ret: Box::new(acc_ty.clone()),
                    effect: cb_eff,
                };
                let func_t = if let Some(a1) = args.get(1) {
                    let ft = self.check_expr(&a1.expr, Some(&exp_cb));
                    self.coerce_or_error(&ft.ty, &exp_cb, a1.span);
                    self.enforce_callback_effects(&ft, "fold", span);
                    ft
                } else {
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: exp_cb,
                        span,
                    }
                };
                let fn_id = self.alloc_local();
                let fn_name = format!("__hof_fn_{}", fn_id.0);
                let fn_ty = func_t.ty.clone();
                let final_acc = self.subst.resolve(&acc_ty);
                let acc_id = self.alloc_local();
                let acc_name = format!("__hof_acc_{}", acc_id.0);

                let call_f = TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        mut_local: None,
                        callee: Box::new(TypedExpr {
                            kind: TypedExprKind::Local(fn_id, fn_name.clone()),
                            ty: fn_ty.clone(),
                            span,
                        }),
                        args: vec![
                            (
                                TypedExpr {
                                    kind: TypedExprKind::Local(acc_id, acc_name.clone()),
                                    ty: final_acc.clone(),
                                    span,
                                },
                                final_acc.clone(),
                            ),
                            (elem_local, elem_ty),
                        ],
                    },
                    ty: final_acc.clone(),
                    span,
                };
                let assign_acc = TypedStmt::Assign {
                    id: acc_id,
                    name: acc_name.clone(),
                    target_ty: final_acc.clone(),
                    value: call_f,
                    span,
                };
                let while_stmt = TypedStmt::WhileLet {
                    pattern: next_pat,
                    scrutinee: next_expr,
                    body: TypedBlock {
                        stmts: vec![assign_acc],
                        tail: None,
                        ty: Ty::unit(),
                        span,
                    },
                    span,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            let_it,
                            TypedStmt::Let {
                                id: fn_id,
                                name: fn_name,
                                is_mut: false,
                                ty: fn_ty,
                                value: func_t,
                                span,
                            },
                            TypedStmt::Let {
                                id: acc_id,
                                name: acc_name.clone(),
                                is_mut: true,
                                ty: final_acc.clone(),
                                value: init_t,
                                span,
                            },
                            while_stmt,
                        ],
                        tail: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::Local(acc_id, acc_name),
                            ty: final_acc.clone(),
                            span,
                        })),
                        ty: final_acc.clone(),
                        span,
                    }),
                    ty: final_acc,
                    span,
                })
            }
            _ => None,
        }
    }

    /// Dispatches built-in and universal method calls on `recv`.
    ///
    /// Checks in order:
    /// 1. Universal `.to_str()` and `.hash()` (rejecting opaque foreign types and function types
    ///    for hashing).
    /// 2. Container indexing protocol methods (`index`, `index_set`, `index_modify`).
    /// 3. Nominal `.inner()` unwrapping for accessible newtypes and ADTs.
    /// 4. Built-in iterator `.next()` and `.map`/`.filter`/`.fold` combinators.
    /// 5. Per-type methods for `Char`, `Str`, `Array[T]`, `Weak[T]`, `RawVal[T]`, `[T; N]`,
    ///    and bounded `Range[T]`.
    /// 6. Fallback `.map`/`.filter`/`.fold` desugaring for user `Iterable`/`Iterator` types
    ///    when no user UFCS function with that name is in scope.
    ///
    /// Returns `None` when the receiver/method combination is not handled as a built-in so the
    /// caller can fall back to user UFCS lookup or diagnostics.
    pub(super) fn check_builtin_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        method: &bf_diagnostics::Spanned<String>,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        let m = method.node.as_str();

        // Universal methods on EVERY type (`LANGUAGE.md §3.1`).
        if m == "to_str" {
            self.reject_mut_args(args);
            self.check_arity("to_str", args.len(), 0, span);
            return Some(TypedExpr {
                kind: TypedExprKind::ToStr(Box::new(recv)),
                ty: Ty::str(),
                span,
            });
        }
        if m == "hash" {
            self.reject_mut_args(args);
            self.check_arity("hash", args.len(), 0, span);
            self.check_not_foreign_opaque_for_op(&recv.ty, span, "E_OPAQUE_HASH", "hash");
            self.check_not_fn_type_for_op(&recv.ty, span, "hash");
            return Some(TypedExpr {
                kind: TypedExprKind::Hash(Box::new(recv)),
                ty: Ty::int(IntKind::U64),
                span,
            });
        }

        let resolved_recv = self.subst.resolve(&recv.ty);

        if matches!(resolved_recv, Ty::DynArray(_) | Ty::Array(..)) {
            match (m, args) {
                ("index", [a]) => return Some(self.check_index_expr(receiver_ast, &a.expr, span)),
                ("index_set", [index, value]) => {
                    let (target_id, target_name) = self.require_mut_receiver(receiver_ast, m, span);
                    if !matches!(recv.kind, TypedExprKind::Local(..)) {
                        self.diags.error(
                            "E_MUT_REQUIRED",
                            "use indexed assignment for a nested receiver",
                            span,
                        );
                    }
                    let (index_expected, value_expected) =
                        self.resolve_index_elem_ty(&resolved_recv, span, true);
                    let index = self.check_expr(&index.expr, Some(&index_expected));
                    self.coerce_or_error(&index.ty, &index_expected, index.span);
                    let value = self.check_expr(&value.expr, Some(&value_expected));
                    self.coerce_or_error(&value.ty, &value_expected, value.span);
                    let stmt = TypedStmt::IndexAssign {
                        target_id,
                        target_name,
                        target_ty: resolved_recv,
                        index,
                        index_expected,
                        value,
                        value_expected,
                        span,
                    };
                    return Some(TypedExpr {
                        kind: TypedExprKind::Block(TypedBlock {
                            stmts: vec![stmt],
                            tail: None,
                            ty: Ty::unit(),
                            span,
                        }),
                        ty: Ty::unit(),
                        span,
                    });
                }
                ("index_modify", [idx, f]) => {
                    let (_, elem) = self.resolve_index_elem_ty(&resolved_recv, span, true);
                    let expected = Ty::Fn {
                        inout: true,
                        params: vec![elem],
                        ret: Box::new(self.subst.fresh_var()),
                        effect: self.subst.fresh_effect_row_open(EffectSet::new()),
                    };
                    let cb = self.check_expr(&f.expr, Some(&expected));
                    self.coerce_or_error(&cb.ty, &expected, f.span);
                    let expr = ast::Expr {
                        kind: ast::ExprKind::Index {
                            receiver: Box::new(receiver_ast.clone()),
                            index: Box::new(idx.expr.clone()),
                        },
                        span,
                    };
                    return Some(self.check_indirect_call(
                        cb,
                        &[ast::CallArg {
                            expr,
                            span,
                            is_mut: true,
                        }],
                        span,
                    ));
                }
                _ => {}
            }
        }

        // `.inner()` explicit unwrap on non-opaque nominal newtypes and nominal ADTs (`LANGUAGE.md §3.3`).
        if m == "inner" {
            if let Ty::Nominal {
                def_id,
                args: nom_args,
                const_args,
            } = &resolved_recv
            {
                self.reject_mut_args(args);
                self.check_arity("inner", args.len(), 0, span);
                if !self.check_nominal_internals_accessible(*def_id, span, "unwrap via `.inner()`")
                {
                    return Some(TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    });
                }
                let inner_ty = match self.instantiate_nominal_body(*def_id, nom_args, const_args) {
                    NominalBodyKind::Newtype(inner) => inner,
                    NominalBodyKind::Adt(arms) => Ty::Variant {
                        arms,
                        open_var: None,
                    },
                    NominalBodyKind::Record(_) => {
                        self.diags.error(
                            "E_UNKNOWN_METHOD",
                            format!(
                                "`.inner()` is only supported on nominal newtypes and nominal ADTs, not nominal record `{}`",
                                self.nominal_defs[def_id.0 as usize].name
                            ),
                            method.span,
                        );
                        return Some(TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: self.subst.fresh_var(),
                            span,
                        });
                    }
                };
                return Some(TypedExpr {
                    kind: TypedExprKind::UnwrapNominal(Box::new(recv)),
                    ty: inner_ty,
                    span,
                });
            }
        }

        // Built-in iterator `.next()` and `.map`/`.filter`/`.fold` combinators!
        if let Some((bkind, elem_ty)) = self.builtin_iter_elem_ty(&resolved_recv) {
            if m == "next" {
                self.reject_mut_args(args);
                self.check_arity("Iterator.next", args.len(), 0, span);
                let (it_id, it_name) = self.require_mut_receiver(receiver_ast, "next", span);
                return Some(self.build_builtin_iter_next_expr(
                    it_id,
                    it_name,
                    recv.ty,
                    bkind,
                    elem_ty,
                    span,
                ));
            }
            if matches!(m, "map" | "filter" | "fold") {
                return self.check_iterator_hof(
                    recv,
                    ResolvedIterStep::Builtin(bkind),
                    elem_ty,
                    m,
                    args,
                    span,
                );
            }
        }

        match resolved_recv {
            Ty::Concrete(HirType::Char) if m == "is_whitespace" => {
                self.reject_mut_args(args);
                if !type_args.is_empty() {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        "Char.is_whitespace takes no type arguments",
                        span,
                    );
                }
                self.check_arity("Char.is_whitespace", args.len(), 0, span);
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op: ReadMethodOp::CharIsWhitespace,
                        args: vec![],
                    },
                    ty: Ty::bool(),
                    span,
                })
            }
            Ty::Concrete(HirType::Str) => {
                if !type_args.is_empty()
                    && matches!(
                        m,
                        "iter"
                            | "chars"
                            | "char_indices"
                            | "bytes"
                            | "char_count"
                            | "is_char_boundary"
                            | "to_lowercase"
                            | "to_uppercase"
                    )
                {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!("Str.{m} takes no type arguments"),
                        span,
                    );
                }
                let (op, ty) = match m {
                    "parse" if !type_args.is_empty() => {
                        self.reject_mut_args(args);
                        self.check_arity("Str.parse", args.len(), 0, span);
                        if type_args.len() != 1 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                "Str.parse needs one target type",
                                span,
                            );
                        }
                        let target = self.resolve_type_arg_as_type(&type_args[0]);
                        // Reuse the same constructors and exact error variants as
                        // Int.parse and Float.parse, including their overflow checks.
                        let (op, error) = match target {
                            Ty::Concrete(HirType::Float(FloatKind::F64)) => {
                                (CtorOp::FloatParse, "InvalidFloat")
                            }
                            Ty::Concrete(HirType::Int(IntKind::I64)) => {
                                (CtorOp::IntParse, "InvalidInt")
                            }
                            _ => {
                                self.diags.error(
                                    "E_TYPE_MISMATCH",
                                    "Str.parse expects Int or Float",
                                    span,
                                );
                                return Some(TypedExpr {
                                    kind: TypedExprKind::UnitLit,
                                    ty: self.subst.fresh_var(),
                                    span,
                                });
                            }
                        };
                        return Some(TypedExpr {
                            kind: TypedExprKind::CtorCall {
                                op,
                                args: vec![(recv, Ty::str())],
                            },
                            ty: Ty::ok_err(target, error, Some(Ty::str())),
                            span,
                        });
                    }
                    "iter" | "chars" | "char_indices" | "bytes" => {
                        self.reject_mut_args(args);
                        self.check_arity(&format!("Str.{m}"), args.len(), 0, span);
                        let defs = self.builtin_iters.unwrap();
                        if m == "bytes" {
                            let arr_u8 = Ty::DynArray(Box::new(Ty::int(IntKind::U8)));
                            let data = TypedExpr {
                                kind: TypedExprKind::MethodCall {
                                    receiver: Box::new(recv),
                                    op: ReadMethodOp::StrAsBytes,
                                    args: Vec::new(),
                                },
                                ty: arr_u8,
                                span,
                            };
                            return Some(TypedExpr {
                                kind: TypedExprKind::MakeRecord {
                                    fields: vec![
                                        ("data".to_string(), data),
                                        (
                                            "idx".to_string(),
                                            TypedExpr {
                                                kind: TypedExprKind::IntLit { neg: false, raw: 0 },
                                                ty: Ty::int(IntKind::Usize),
                                                span,
                                            },
                                        ),
                                    ],
                                },
                                ty: Ty::Nominal {
                                    def_id: defs.dyn_array_iter,
                                    args: vec![Ty::int(IntKind::U8)],
                                    const_args: Vec::new(),
                                },
                                span,
                            });
                        }
                        let id = match m {
                            "char_indices" => defs.char_indices,
                            _ => defs.str_iter,
                        };
                        return Some(self.buffer_iterator(recv, id, span));
                    }
                    "slice" => return Some(self.check_str_slice(recv, args, span)),
                    "len" | "char_count" => (ReadMethodOp::StrLen, Ty::int(IntKind::Usize)),
                    "as_bytes" => (
                        ReadMethodOp::StrAsBytes,
                        Ty::DynArray(Box::new(Ty::int(IntKind::U8))),
                    ),
                    "is_char_boundary" => (ReadMethodOp::StrIsCharBoundary, Ty::bool()),
                    "to_lowercase" => (ReadMethodOp::StrLowercase, Ty::str()),
                    "to_uppercase" => (ReadMethodOp::StrUppercase, Ty::str()),
                    "byte_len" => (ReadMethodOp::StrByteLen, Ty::int(IntKind::Usize)),
                    "is_empty" => (ReadMethodOp::StrIsEmpty, Ty::bool()),
                    "get" => (ReadMethodOp::StrGet, Ty::nullable(Ty::char())),
                    _ => return None,
                };
                self.reject_mut_args(args);
                self.check_arity(
                    &format!("Str.{m}"),
                    args.len(),
                    usize::from(matches!(m, "get" | "is_char_boundary")),
                    span,
                );
                let mut typed = Vec::new();
                if let Some(arg) = args.first() {
                    let expected = Ty::int(IntKind::Usize);
                    let idx = self.check_expr(&arg.expr, Some(&expected));
                    self.coerce_or_error(&idx.ty, &expected, arg.span);
                    typed.push((idx, expected));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op,
                        args: typed,
                    },
                    ty,
                    span,
                })
            }
            Ty::DynArray(elem_ty) => {
                if let Some(res) =
                    self.check_collection_hof(recv.clone(), (*elem_ty).clone(), None, m, args, span)
                {
                    return Some(res);
                }
                match m {
                    "len" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.len", args.len(), 0, span);
                        Some(TypedExpr {
                            kind: TypedExprKind::MethodCall {
                                receiver: Box::new(recv),
                                op: ReadMethodOp::DynArrayLen,
                                args: Vec::new(),
                            },
                            ty: Ty::int(IntKind::Usize),
                            span,
                        })
                    }
                    "is_empty" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.is_empty", args.len(), 0, span);
                        Some(TypedExpr {
                            kind: TypedExprKind::MethodCall {
                                receiver: Box::new(recv),
                                op: ReadMethodOp::DynArrayIsEmpty,
                                args: Vec::new(),
                            },
                            ty: Ty::bool(),
                            span,
                        })
                    }
                    "get" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.get", args.len(), 1, span);
                        let mut targs = Vec::new();
                        if let Some(a) = args.first() {
                            let idx = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                            self.coerce_or_error(&idx.ty, &Ty::int(IntKind::Usize), a.span);
                            targs.push((idx, Ty::int(IntKind::Usize)));
                        }
                        Some(TypedExpr {
                            kind: TypedExprKind::MethodCall {
                                receiver: Box::new(recv),
                                op: ReadMethodOp::DynArrayGet,
                                args: targs,
                            },
                            ty: Ty::nullable(*elem_ty),
                            span,
                        })
                    }
                    "try_get" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.try_get", args.len(), 1, span);
                        let mut targs = Vec::new();
                        if let Some(a) = args.first() {
                            let idx = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                            self.coerce_or_error(&idx.ty, &Ty::int(IntKind::Usize), a.span);
                            targs.push((idx, Ty::int(IntKind::Usize)));
                        }
                        Some(TypedExpr {
                            kind: TypedExprKind::MethodCall {
                                receiver: Box::new(recv),
                                op: ReadMethodOp::DynArrayTryGet,
                                args: targs,
                            },
                            ty: Ty::ok_err(*elem_ty, "OutOfBounds", None),
                            span,
                        })
                    }
                    "slice" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.slice", args.len(), 1, span);
                        let mut targs = Vec::new();
                        if let Some(a) = args.first() {
                            let ra = self.check_expr(&a.expr, None);
                            match self.subst.resolve(&ra.ty) {
                                Ty::Range(kind, elem) => {
                                    if let Some(et) = elem {
                                        self.coerce_or_error(
                                            &et,
                                            &Ty::int(IntKind::Usize),
                                            a.span,
                                        );
                                    }
                                    let target_range = if kind == RangeKind::Full {
                                        Ty::Range(RangeKind::Full, None)
                                    } else {
                                        Ty::Range(kind, Some(Box::new(Ty::int(IntKind::Usize))))
                                    };
                                    targs.push((ra, target_range));
                                }
                                other => {
                                    self.diags.error(
                                        "E_TYPE_MISMATCH",
                                        format!(
                                            "`Array.slice` expects a range (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`), found `{}`",
                                            self.subst.format_ty(&other)
                                        ),
                                        a.span,
                                    );
                                }
                            }
                        }
                        Some(TypedExpr {
                            kind: TypedExprKind::MethodCall {
                                receiver: Box::new(recv),
                                op: ReadMethodOp::DynArraySlice,
                                args: targs,
                            },
                            ty: Ty::DynArray(elem_ty),
                            span,
                        })
                    }
                    "iter" => {
                        self.reject_mut_args(args);
                        self.check_arity("Array.iter", args.len(), 0, span);
                        let def_id = self.builtin_iters.unwrap().dyn_array_iter;
                        Some(TypedExpr {
                            kind: TypedExprKind::MakeRecord {
                                fields: vec![
                                    ("data".to_string(), recv),
                                    (
                                        "idx".to_string(),
                                        TypedExpr {
                                            kind: TypedExprKind::IntLit { neg: false, raw: 0 },
                                            ty: Ty::int(IntKind::Usize),
                                            span,
                                        },
                                    ),
                                ],
                            },
                            ty: Ty::Nominal {
                                def_id,
                                args: vec![*elem_ty],
                                const_args: Vec::new(),
                            },
                            span,
                        })
                    }
                    _ => None,
                }
            }
            Ty::Weak(target) if matches!(m, "upgrade" | "is_alive") => {
                self.reject_mut_args(args);
                self.check_arity(m, args.len(), 0, span);
                if !type_args.is_empty() {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!("Weak.{m} takes no type arguments"),
                        span,
                    );
                }
                let (op, ty) = if m == "upgrade" {
                    (ReadMethodOp::WeakUpgrade, Ty::nullable(*target))
                } else {
                    (ReadMethodOp::WeakIsAlive, Ty::Concrete(HirType::Bool))
                };
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op,
                        args: Vec::new(),
                    },
                    ty,
                    span,
                })
            }
            Ty::RawVal(elem_ty) => {
                self.check_rawval_method(receiver_ast, recv, *elem_ty, m, args, span)
            }
            Ty::Array(elem_ty, dim) => match m {
                "len" => {
                    self.reject_mut_args(args);
                    self.check_arity("Array.len", args.len(), 0, span);
                    Some(TypedExpr {
                        kind: TypedExprKind::ConstParam(dim),
                        ty: Ty::int(IntKind::Usize),
                        span,
                    })
                }
                "is_empty" => {
                    self.reject_mut_args(args);
                    self.check_arity("Array.is_empty", args.len(), 0, span);
                    Some(TypedExpr {
                        kind: TypedExprKind::MethodCall {
                            receiver: Box::new(recv),
                            op: ReadMethodOp::ArrayIsEmpty,
                            args: Vec::new(),
                        },
                        ty: Ty::bool(),
                        span,
                    })
                }
                "get" => {
                    self.reject_mut_args(args);
                    self.check_arity("Array.get", args.len(), 1, span);
                    let mut targs = Vec::new();
                    if let Some(a) = args.first() {
                        let idx = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                        self.coerce_or_error(&idx.ty, &Ty::int(IntKind::Usize), a.span);
                        targs.push((idx, Ty::int(IntKind::Usize)));
                    }
                    Some(TypedExpr {
                        kind: TypedExprKind::MethodCall {
                            receiver: Box::new(recv),
                            op: ReadMethodOp::ArrayGet,
                            args: targs,
                        },
                        ty: Ty::nullable(*elem_ty),
                        span,
                    })
                }
                "try_get" => {
                    self.reject_mut_args(args);
                    self.check_arity("Array.try_get", args.len(), 1, span);
                    let mut targs = Vec::new();
                    if let Some(a) = args.first() {
                        let idx = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                        self.coerce_or_error(&idx.ty, &Ty::int(IntKind::Usize), a.span);
                        targs.push((idx, Ty::int(IntKind::Usize)));
                    }
                    Some(TypedExpr {
                        kind: TypedExprKind::MethodCall {
                            receiver: Box::new(recv),
                            op: ReadMethodOp::ArrayTryGet,
                            args: targs,
                        },
                        ty: Ty::ok_err(*elem_ty, "OutOfBounds", None),
                        span,
                    })
                }
                "iter" => {
                    self.reject_mut_args(args);
                    self.check_arity("Array.iter", args.len(), 0, span);
                    let def_id = self.builtin_iters.unwrap().array_iter;
                    Some(TypedExpr {
                        kind: TypedExprKind::MakeRecord {
                            fields: vec![
                                ("data".to_string(), recv),
                                (
                                    "idx".to_string(),
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit { neg: false, raw: 0 },
                                        ty: Ty::int(IntKind::Usize),
                                        span,
                                    },
                                ),
                            ],
                        },
                        ty: Ty::Nominal {
                            def_id,
                            args: vec![*elem_ty],
                            const_args: vec![dim],
                        },
                        span,
                    })
                }
                "map" | "filter" | "fold" => {
                    self.check_collection_hof(recv, *elem_ty, Some(dim), m, args, span)
                }
                _ => None,
            },
            Ty::Range(RangeKind::HalfOpen | RangeKind::Inclusive, Some(elem_ty)) => {
                self.check_collection_hof(recv, *elem_ty, None, m, args, span)
            }
            _ => {
                // Only fall back to protocol HOF desugaring when no user UFCS fn shadows the name.
                if matches!(m, "map" | "filter" | "fold")
                    && self
                        .lookup_fn_candidates_for_receiver(m, &recv.ty)
                        .is_empty()
                    && let Some((it_init, step, elem_ty)) =
                        self.resolve_protocol_iterator(recv, span)
                {
                    return self.check_iterator_hof(it_init, step, elem_ty, m, args, span);
                }
                None
            }
        }
    }

    /// Walks through field, index, and tuple projections on `receiver_ast` to locate and
    /// validate the root mutable local binding required by a `mut self` method or callback.
    ///
    /// Invalidates all smart casts on the resolved root local. Emits `E_IMMUTABLE_MUT_METHOD`
    /// if the root binding is immutable or if the receiver is a temporary expression (returning
    /// the sentinel `(LocalId(u32::MAX), "<temp>")` in the latter case).
    pub(super) fn require_mut_receiver(
        &mut self,
        receiver_ast: &ast::Expr,
        method_name: &str,
        span: Span,
    ) -> (LocalId, String) {
        let mut root = receiver_ast;
        while let ast::ExprKind::FieldAccess { receiver, .. }
        | ast::ExprKind::Index { receiver, .. }
        | ast::ExprKind::TupleIndex { receiver, .. } = &root.kind
        {
            root = receiver;
        }
        if let ast::ExprKind::Ident(name) = &root.kind {
            if let Some(b) = self.lookup_local_for_mutation(name, span) {
                if !b.is_mut {
                    self.diags.error(
                        "E_IMMUTABLE_MUT_METHOD",
                        format!(
                            "cannot call `mut self` method `{method_name}` on immutable binding `{name}`; declare it with `let mut {name}`"
                        ),
                        span,
                    );
                }
                self.smart_casts.invalidate_local(b.id);
                return (b.id, b.name);
            }
        }
        self.diags.error(
            "E_IMMUTABLE_MUT_METHOD",
            format!(
                "cannot call `mut self` method `{method_name}` on a non-mutable temporary expression"
            ),
            span,
        );
        (LocalId(u32::MAX), "<temp>".to_string())
    }

    /// Constructs a synthetic `{ data: recv, idx: 0 }` nominal iterator record for `Str`.
    fn buffer_iterator(&self, recv: TypedExpr, def_id: NominalDefId, span: Span) -> TypedExpr {
        let zero = TypedExpr {
            kind: TypedExprKind::IntLit { neg: false, raw: 0 },
            ty: Ty::int(IntKind::Usize),
            span,
        };
        TypedExpr {
            kind: TypedExprKind::MakeRecord {
                fields: vec![("data".to_string(), recv), ("idx".to_string(), zero)],
            },
            ty: Ty::Nominal {
                def_id,
                args: Vec::new(),
                const_args: Vec::new(),
            },
            span,
        }
    }

    /// Type-checks `Str.slice(range)`, returning `[#Ok(Str) | #OutOfBounds]`.
    ///
    /// Accepts any range form whose bound element type (if present) coerces to `usize`.
    fn check_str_slice(
        &mut self,
        recv: TypedExpr,
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        let (name, op, ty) = ("Str.slice", ReadMethodOp::StrSlice, Ty::str());
        self.reject_mut_args(args);
        self.check_arity(name, args.len(), 1, span);
        let mut targs = Vec::new();
        if let Some(a) = args.first() {
            let ra = self.check_expr(&a.expr, None);
            match self.subst.resolve(&ra.ty) {
                Ty::Range(kind, elem) => {
                    if let Some(et) = elem {
                        self.coerce_or_error(&et, &Ty::int(IntKind::Usize), a.span);
                    }
                    let target_range = if kind == RangeKind::Full {
                        Ty::Range(RangeKind::Full, None)
                    } else {
                        Ty::Range(kind, Some(Box::new(Ty::int(IntKind::Usize))))
                    };
                    targs.push((ra, target_range));
                }
                other => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "`{name}` expects a range (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`), found `{}`",
                            self.subst.format_ty(&other)
                        ),
                        a.span,
                    );
                }
            }
        }
        TypedExpr {
            kind: TypedExprKind::MethodCall {
                receiver: Box::new(recv),
                op,
                args: targs,
            },
            ty: Ty::ok_err(ty, "OutOfBounds", None),
            span,
        }
    }

    /// Type-checks `RawVal[T]` methods: read-only `read`, `into_inner`, and `clone`, plus
    /// `mut self` `write(val)`. Returns `None` for unrecognized method names.
    fn check_rawval_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        elem_ty: Ty,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        self.reject_mut_args(args);
        match m {
            "read" => {
                self.check_arity("RawVal.read", args.len(), 0, span);
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op: ReadMethodOp::RawValRead,
                        args: Vec::new(),
                    },
                    ty: elem_ty,
                    span,
                })
            }
            "into_inner" => {
                self.check_arity("RawVal.into_inner", args.len(), 0, span);
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op: ReadMethodOp::RawValIntoInner,
                        args: Vec::new(),
                    },
                    ty: elem_ty,
                    span,
                })
            }
            "clone" => {
                self.check_arity("RawVal.clone", args.len(), 0, span);
                let rty = recv.ty.clone();
                Some(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: Box::new(recv),
                        op: ReadMethodOp::RawValClone,
                        args: Vec::new(),
                    },
                    ty: rty,
                    span,
                })
            }
            "write" => {
                let (target_id, target_name) = self.require_mut_receiver(receiver_ast, m, span);
                self.check_arity("RawVal.write", args.len(), 1, span);
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let v = self.check_expr(&a.expr, Some(&elem_ty));
                    self.coerce_or_error(&v.ty, &elem_ty, a.span);
                    targs.push((v, elem_ty));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::MutMethodCall {
                        target_id,
                        target_name,
                        place: (!matches!(recv.kind, TypedExprKind::Local(..)))
                            .then(|| Box::new(recv.clone())),
                        target_ty: recv.ty,
                        op: MutMethodOp::RawValWrite,
                        args: targs,
                    },
                    ty: Ty::unit(),
                    span,
                })
            }
            _ => None,
        }
    }

    /// Type-checks `std::testing` module calls (`assert`, `assert_eq`, `assert_ne`, `fail`,
    /// `rc_stats`, `assert_no_leaks`, and `expect_exit`).
    ///
    /// Enforces equality admissibility on `assert_eq`/`assert_ne` (rejecting opaque foreign
    /// and function types), forwards effect requirements from `rc_stats`/`assert_no_leaks`
    /// closures to the caller, and type-checks `expect_exit` thunks in an isolated scope with
    /// effectfulness enabled before storing them in `self.expect_exit_thunks`.
    pub(super) fn check_testing_call(
        &mut self,
        method: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        self.reject_mut_args(args);
        match method {
            "assert" => {
                if args.is_empty() || args.len() > 2 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`testing.assert` expects 1 or 2 arguments, found {}", args.len()),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::testing_result(),
                        span,
                    };
                }
                let cond = self.check_expr(&args[0].expr, Some(&Ty::bool()));
                self.coerce_or_error(&cond.ty, &Ty::bool(), args[0].span);
                let msg = args.get(1).map(|m_arg| {
                    let mt = self.check_expr(&m_arg.expr, Some(&Ty::str()));
                    self.coerce_or_error(&mt.ty, &Ty::str(), m_arg.span);
                    Box::new(mt)
                });
                TypedExpr {
                    kind: TypedExprKind::TestingAssert {
                        cond: Box::new(cond),
                        msg,
                    },
                    ty: Ty::testing_result(),
                    span,
                }
            }
            "assert_eq" | "assert_ne" => {
                self.check_arity(&format!("testing.{method}"), args.len(), 2, span);
                if args.len() < 2 {
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::testing_result(),
                        span,
                    };
                }
                let actual = self.check_expr(&args[0].expr, None);
                let expected = self.check_expr(&args[1].expr, Some(&actual.ty));
                let joined = self.join_types(&actual.ty, &expected.ty, span);
                if self.select_impl("Eq", &[joined.clone()], span).is_some()
                    && let Some(eq_call) = self.interface_call(
                        &args[0].expr,
                        &actual,
                        "eq",
                        &[],
                        &args[1..2],
                        span,
                    )
                {
                    let cond = if method == "assert_ne" {
                        TypedExpr {
                            kind: TypedExprKind::Unary {
                                op: HirUnaryOp::Not,
                                expr: Box::new(eq_call),
                            },
                            ty: Ty::bool(),
                            span,
                        }
                    } else {
                        eq_call
                    };
                    return TypedExpr {
                        kind: TypedExprKind::TestingAssert {
                            cond: Box::new(cond),
                            msg: None,
                        },
                        ty: Ty::testing_result(),
                        span,
                    };
                }
                self.check_not_foreign_opaque_for_op(
                    &joined,
                    span,
                    "E_OPAQUE_EQUALITY",
                    "compare for equality",
                );
                self.check_not_fn_type_for_op(&joined, span, "compare for equality");
                TypedExpr {
                    kind: TypedExprKind::TestingAssertEq {
                        actual: Box::new(actual),
                        expected: Box::new(expected),
                        operand_ty: joined,
                        negate: method == "assert_ne",
                    },
                    ty: Ty::testing_result(),
                    span,
                }
            }
            "fail" => {
                self.check_arity("testing.fail", args.len(), 1, span);
                let msg = if let Some(a) = args.first() {
                    let mt = self.check_expr(&a.expr, Some(&Ty::str()));
                    self.coerce_or_error(&mt.ty, &Ty::str(), a.span);
                    mt
                } else {
                    TypedExpr {
                        kind: TypedExprKind::StrLit("test failed".to_string()),
                        ty: Ty::str(),
                        span,
                    }
                };
                TypedExpr {
                    kind: TypedExprKind::TestingFail { msg: Box::new(msg) },
                    ty: Ty::testing_result(),
                    span,
                }
            }
            "rc_stats" | "assert_no_leaks" => {
                self.check_arity(&format!("testing.{method}"), args.len(), 1, span);
                let Some(a) = args.first() else {
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: if method == "rc_stats" {
                            Ty::rc_stats()
                        } else {
                            Ty::testing_result()
                        },
                        span,
                    };
                };
                let ast::ExprKind::Closure {
                    effect,
                    params,
                    body,
                    ..
                } = &a.expr.kind
                else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("`testing.{method}` expects a 0-argument closure `fn() {{ ... }}` or `effect fn() {{ ... }}`"),
                        a.span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: if method == "rc_stats" {
                            Ty::rc_stats()
                        } else {
                            Ty::testing_result()
                        },
                        span,
                    };
                };
                if !params.is_empty() {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`testing.{method}` closure must take 0 parameters"),
                        a.span,
                    );
                }
                if effect.is_some() && !self.cur_is_effectful() {
                    self.diags.error(
                        "E_EFFECT_IN_PURE_FN",
                        format!(
                            "passing an `effect fn()` closure to `testing.{method}` requires enclosing function `{}` to be `effect fn`",
                            self.cur_callable_name()
                        ),
                        span,
                    );
                }
                let tbody = self.check_block(body, None);
                if method == "rc_stats" {
                    TypedExpr {
                        kind: TypedExprKind::TestingRcStats { body: tbody },
                        ty: Ty::rc_stats(),
                        span,
                    }
                } else {
                    TypedExpr {
                        kind: TypedExprKind::TestingAssertNoLeaks { body: tbody },
                        ty: Ty::testing_result(),
                        span,
                    }
                }
            }
            "expect_exit" => {
                self.check_arity("testing.expect_exit", args.len(), 2, span);
                if args.len() < 2 {
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::testing_result(),
                        span,
                    };
                }
                let code = self.check_expr(&args[0].expr, Some(&Ty::int(IntKind::I32)));
                self.coerce_or_error(&code.ty, &Ty::int(IntKind::I32), args[0].span);
                let ast::ExprKind::Closure {
                    params, body, ..
                } = &args[1].expr.kind
                else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        "`testing.expect_exit` expects a 0-argument closure `effect fn() { ... }` as second argument",
                        args[1].span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::testing_result(),
                        span,
                    };
                };
                if !params.is_empty() {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        "`testing.expect_exit` closure must take 0 parameters",
                        args[1].span,
                    );
                }
                // Check the thunk in an isolated scope with fresh local IDs and
                // effectfulness enabled so codegen can emit it as a standalone subprocess entry.
                let saved_scopes = std::mem::take(&mut self.scopes);
                let saved_loops = std::mem::take(&mut self.loops);
                let saved_next_local = self.next_local_id;
                let saved_ret_ty = self.cur_ret_ty.clone();
                let saved_is_eff = self.fn_sigs[self.cur_fn_idx].is_effectful;
                self.next_local_id = 0;
                self.cur_ret_ty = self.subst.fresh_var();
                self.fn_sigs[self.cur_fn_idx].is_effectful = true;
                self.push_scope();
                let tbody = self.check_block(body, None);
                self.pop_scope();
                self.scopes = saved_scopes;
                self.loops = saved_loops;
                self.next_local_id = saved_next_local;
                self.cur_ret_ty = saved_ret_ty;
                self.fn_sigs[self.cur_fn_idx].is_effectful = saved_is_eff;

                let thunk_id = self.expect_exit_thunks.len() as u32;
                self.expect_exit_thunks.push((tbody, args[1].span));

                TypedExpr {
                    kind: TypedExprKind::TestingExpectExit {
                        expected_code: Box::new(code),
                        thunk_id,
                    },
                    ty: Ty::testing_result(),
                    span,
                }
            }
            _ => {
                self.diags.error(
                    "E_UNKNOWN_METHOD",
                    format!("unknown `std::testing` function `testing.{method}`"),
                    span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                }
            }
        }
    }

    /// Verifies that a call supplies `expected` arguments, emitting `E_ARITY_MISMATCH` otherwise.
    pub(super) fn check_arity(&mut self, name: &str, actual: usize, expected: usize, span: Span) {
        if actual != expected {
            self.diags.error(
                "E_ARITY_MISMATCH",
                format!("`{name}` expects {expected} argument(s), found {actual}"),
                span,
            );
        }
    }

    /// Reports `E_UNEXPECTED_MUT_ARG` for any call-site argument annotated with `mut`.
    pub(super) fn reject_mut_args(&mut self, args: &[ast::CallArg]) {
        for a in args {
            if a.is_mut {
                self.diags.error(
                    "E_UNEXPECTED_MUT_ARG",
                    "unexpected `mut` at call site for non-`mut` parameter",
                    a.span,
                );
            }
        }
    }
}
