//! Sprint 2 built-in type checking: `Str`, `Bytes`, `Vec[T]`, `Map[K, V]`, `RawVal[T]`,
//! ranges, `for` loops, `T?`/`??`, `#Tag` variants & `?` propagation, universal `hash`/`to_str`,
//! string interpolation, and `std::testing`.

use super::*;

impl<'a> TypeChecker<'a> {
    /// Checks `for pat in iter { body }`: integer ranges (`a..b`, `a..=b`) or CoW collections (`Vec[T]`, `Bytes`).
    pub(super) fn check_for_stmt(
        &mut self,
        pattern: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> TypedStmt {
        // Direct range literal `for i in a..b` or `for i in a..=b` lowers to zero-overhead counter loop.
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

            self.push_scope();
            let (var_id, var_name) = self.bind_for_pattern(pattern, var_ty.clone());
            self.loops.push(LoopContext {
                break_ty: Some(Ty::unit()),
                saw_break: false,
            });
            let body_block = self.check_block(body, Some(&Ty::unit()));
            self.loops.pop();
            self.pop_scope();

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

        // First-class range variable or CoW collection (`Vec[T]`, `Bytes`).
        let iter_t = self.check_expr(iter, None);
        let resolved = self.subst.resolve(&iter_t.ty);
        let elem_ty = match resolved {
            Ty::Vec(inner) => *inner,
            Ty::Concrete(HirType::Bytes) => Ty::int(IntKind::U8),
            Ty::Range(RangeKind::HalfOpen | RangeKind::Inclusive, Some(elem)) => *elem,
            other => {
                self.diags.error(
                    "E_NOT_ITERABLE",
                    format!(
                        "cannot iterate over `{}` in `for` loop (expected bounded range `a..b`/`a..=b`, `Vec[T]`, or `Bytes`)",
                        self.subst.format_ty(&other)
                    ),
                    iter.span,
                );
                self.subst.fresh_var()
            }
        };

        self.push_scope();
        let (var_id, var_name) = self.bind_for_pattern(pattern, elem_ty.clone());
        self.loops.push(LoopContext {
            break_ty: Some(Ty::unit()),
            saw_break: false,
        });
        let body_block = self.check_block(body, Some(&Ty::unit()));
        self.loops.pop();
        self.pop_scope();

        TypedStmt::ForCollection {
            var_id,
            var_name,
            var_ty: elem_ty,
            iter: iter_t,
            body: body_block,
            span,
        }
    }

    fn bind_for_pattern(&mut self, pattern: &ast::Pattern, var_ty: Ty) -> (LocalId, String) {
        match &pattern.kind {
            ast::PatternKind::Binding { is_mut, name } => {
                let id = self.alloc_local(name.clone(), *is_mut, var_ty, pattern.span);
                (id, name.clone())
            }
            ast::PatternKind::Wildcard => {
                let id = self.alloc_local("_".to_string(), false, var_ty, pattern.span);
                (id, "_".to_string())
            }
            _ => {
                self.diags.error(
                    "E_UNSUPPORTED_PATTERN",
                    "`for` loop pattern must be a variable binding or `_`",
                    pattern.span,
                );
                let id = self.alloc_local("_".to_string(), false, var_ty, pattern.span);
                (id, "_".to_string())
            }
        }
    }

    /// Checks `target[idx] = val` on `mut Vec[T]`, `mut Bytes`, or `mut Map[K, V]`.
    pub(super) fn check_index_assign(
        &mut self,
        target: &ast::Place,
        value: &ast::Expr,
        span: Span,
    ) -> TypedStmt {
        let binding = self.lookup_local(&target.base.node);
        let (target_id, target_ty) = match binding {
            Some(b) => {
                if !b.is_mut {
                    self.diags.error(
                        "E_IMMUTABLE_ASSIGN",
                        format!(
                            "cannot mutate elements of immutable binding `{}`; declare it with `let mut {}`",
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

        if target.projections.len() != 1 {
            self.diags.error(
                "E_UNSUPPORTED_PLACE",
                "nested place path assignments (`a.b[i] = v`) are implemented in Sprint 5",
                target.span,
            );
            let v = self.check_expr(value, None);
            return TypedStmt::Expr(v);
        }

        let ast::PlaceProj::Index(idx_ast) = &target.projections[0] else {
            self.diags.error(
                "E_UNSUPPORTED_PLACE",
                "field assignment on records is implemented in Sprint 3",
                target.span,
            );
            let v = self.check_expr(value, None);
            return TypedStmt::Expr(v);
        };

        let resolved = self.subst.resolve(&target_ty);
        let (idx_expected, val_expected) = match resolved {
            Ty::Vec(elem) => (Ty::int(IntKind::Usize), *elem),
            Ty::Concrete(HirType::Bytes) => (Ty::int(IntKind::Usize), Ty::int(IntKind::U8)),
            Ty::Map(k, v) => (*k, *v),
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "cannot index-assign into `{}` (expected `Vec[T]`, `Bytes`, or `Map[K, V]`)",
                        self.subst.format_ty(&other)
                    ),
                    target.span,
                );
                (self.subst.fresh_var(), self.subst.fresh_var())
            }
        };

        let idx_t = self.check_expr(idx_ast, Some(&idx_expected));
        self.coerce_or_error(&idx_t.ty, &idx_expected, idx_ast.span);
        let val_t = self.check_expr(value, Some(&val_expected));
        self.coerce_or_error(&val_t.ty, &val_expected, value.span);

        TypedStmt::IndexAssign {
            target_id,
            target_name: target.base.node.clone(),
            target_ty,
            index: idx_t,
            index_expected: idx_expected,
            value: val_t,
            value_expected: val_expected,
            span,
        }
    }

    /// Checks `receiver[index]` read on `Vec[T]`, `Bytes`, or `Map[K, V]`.
    pub(super) fn check_index_expr(
        &mut self,
        receiver: &ast::Expr,
        index: &ast::Expr,
        span: Span,
    ) -> TypedExpr {
        let recv_t = self.check_expr(receiver, None);
        let resolved = self.subst.resolve(&recv_t.ty);
        let (idx_expected, elem_ty) = match resolved {
            Ty::Vec(elem) => (Ty::int(IntKind::Usize), *elem),
            Ty::Concrete(HirType::Bytes) => (Ty::int(IntKind::Usize), Ty::int(IntKind::U8)),
            Ty::Map(k, v) => (*k, *v),
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "cannot index into `{}` (expected `Vec[T]`, `Bytes`, or `Map[K, V]`)",
                        self.subst.format_ty(&other)
                    ),
                    receiver.span,
                );
                (self.subst.fresh_var(), self.subst.fresh_var())
            }
        };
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

    /// Checks field access (Sprint 2: `RcStats` fields `allocs`, `frees`, `live_bytes`, `fbip_reuses`,
    /// `sidecars_alloc`, `sidecars_freed`).
    pub(super) fn check_field_access(
        &mut self,
        receiver: &ast::Expr,
        field: &bf_diagnostics::Spanned<String>,
        span: Span,
    ) -> TypedExpr {
        let recv_t = self.check_expr(receiver, None);
        match self.subst.resolve(&recv_t.ty) {
            Ty::Concrete(HirType::RcStats) => {
                let valid = matches!(
                    field.node.as_str(),
                    "allocs"
                        | "frees"
                        | "live_bytes"
                        | "fbip_reuses"
                        | "sidecars_alloc"
                        | "sidecars_freed"
                );
                if !valid {
                    self.diags.error(
                        "E_UNKNOWN_FIELD",
                        format!("unknown field `{}` on `RcStats`", field.node),
                        field.span,
                    );
                }
                TypedExpr {
                    kind: TypedExprKind::FieldAccess {
                        receiver: Box::new(recv_t),
                        field: field.node.clone(),
                    },
                    ty: Ty::int(IntKind::Usize),
                    span,
                }
            }
            other => {
                self.diags.error(
                    "E_UNKNOWN_FIELD",
                    format!(
                        "no field `{}` found on type `{}`",
                        field.node,
                        self.subst.format_ty(&other)
                    ),
                    field.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                }
            }
        }
    }

    /// Checks interpolated string `"{expr}..."`, lowering to left-to-right `to_str` + `StrConcat`.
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
                    if matches!(self.subst.resolve(&te.ty), Ty::Concrete(HirType::Str)) {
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

    /// Checks first-class range expressions (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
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

    /// Checks right-associative null-coalescing `lhs ?? rhs`.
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
            Ty::Nullable(r_inner) => {
                let j = self.join_types(&inner_ty, &r_inner, span);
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

    /// Checks `#Tag` / `#Tag(val)` structural variant construction.
    pub(super) fn check_tag_ctor(
        &mut self,
        name: &str,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.len() > 1 {
            self.diags.error(
                "E_UNSUPPORTED_TAG_CONSTRUCTOR",
                "multi-argument variant payloads are implemented in Sprint 3",
                span,
            );
        }
        let exp_payload = expected.and_then(|e| match self.subst.resolve(e) {
            Ty::Variant { arms, .. } => arms.get(name).and_then(|p| p.clone()),
            Ty::CheckedOverflow(inner) if name == "Ok" => Some(*inner),
            _ => None,
        });
        let payload = if let Some(a) = args.first() {
            let ta = self.check_expr(a, exp_payload.as_ref());
            let pty = if let Some(ep) = exp_payload {
                self.coerce_or_error(&ta.ty, &ep, a.span);
                ep
            } else {
                ta.ty.clone()
            };
            Some((Box::new(ta), pty))
        } else {
            None
        };

        let mut arms = BTreeMap::new();
        arms.insert(name.to_string(), payload.as_ref().map(|(_, t)| t.clone()));

        let ty = if let Some(exp) = expected {
            match self.subst.resolve(exp) {
                Ty::CheckedOverflow(inner)
                    if (name == "Ok" && payload.is_some())
                        || (name == "Overflow" && payload.is_none()) =>
                {
                    Ty::CheckedOverflow(inner)
                }
                Ty::Variant {
                    arms: exp_arms,
                    open_var: Some(oid),
                } => {
                    let _ = self.subst.add_open_variant_arm(
                        oid,
                        name.to_string(),
                        payload.as_ref().map(|(_, t)| t.clone()),
                    );
                    let mut merged = exp_arms;
                    merged.insert(name.to_string(), payload.as_ref().map(|(_, t)| t.clone()));
                    Ty::Variant {
                        arms: merged,
                        open_var: Some(oid),
                    }
                }
                Ty::Variant {
                    arms: exp_arms,
                    open_var: None,
                } => {
                    if let Some(exp_p) = exp_arms.get(name) {
                        match (exp_p, &payload) {
                            (None, None) => {}
                            (Some(ep), Some((pa, _))) => {
                                self.coerce_or_error(&pa.ty, ep, span);
                            }
                            _ => {
                                self.diags.error(
                                    "E_TYPE_MISMATCH",
                                    format!("variant tag `#{name}` payload arity mismatch"),
                                    span,
                                );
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
                payload,
            },
            ty,
            span,
        }
    }

    /// Checks postfix `?` operator on `[#Ok(T) | ..r]` (`LANGUAGE.md §5.4`).
    pub(super) fn check_try_expr(&mut self, inner: &ast::Expr, span: Span) -> TypedExpr {
        let scrut = self.check_expr(inner, None);
        let resolved = self.subst.resolve(&scrut.ty);
        let (ok_ty, err_arms): (Ty, BTreeMap<String, Option<Ty>>) = match resolved {
            Ty::CheckedOverflow(ok) => {
                let mut errs = BTreeMap::new();
                errs.insert("Overflow".to_string(), None);
                (*ok, errs)
            }
            Ty::Variant { arms, .. } => {
                let Some(Some(ok)) = arms.get("Ok").cloned() else {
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
                let mut errs = BTreeMap::new();
                for (k, v) in arms {
                    if k != "Ok" {
                        errs.insert(k, v);
                    }
                }
                (ok, errs)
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
                    if self.subst.add_open_variant_arm(oid, tag.clone(), payload).is_err() {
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
                        Some(ret_p) => match (payload, ret_p) {
                            (None, None) => {}
                            (Some(p1), Some(p2)) => {
                                self.coerce_or_error(&p1, p2, span);
                            }
                            _ => {
                                self.diags.error(
                                    "E_TYPE_MISMATCH",
                                    format!(
                                        "forwarded tag `#{tag}` payload does not match function return type"
                                    ),
                                    span,
                                );
                            }
                        },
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
                    if tag != "Overflow" || payload.is_some() {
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

    /// Checks associated constructor calls (`Bytes.new()`, `Vec.new[Int]()`, `Str.from_utf8(b)`, etc.).
    pub(super) fn check_assoc_call(
        &mut self,
        type_path: &[String],
        method: &bf_diagnostics::Spanned<String>,
        type_args: &[ast::TypeExpr],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        self.reject_mut_args(args);
        let type_name = type_path.last().map(|s| s.as_str()).unwrap_or("");
        match (type_name, method.node.as_str()) {
            ("Bytes", "new") => {
                self.check_arity("Bytes.new", args.len(), 0, span);
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::BytesNew,
                        args: Vec::new(),
                    },
                    ty: Ty::bytes(),
                    span,
                }
            }
            ("Bytes", "with_capacity") => {
                self.check_arity("Bytes.with_capacity", args.len(), 1, span);
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let cap = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                    self.coerce_or_error(&cap.ty, &Ty::int(IntKind::Usize), a.span);
                    targs.push((cap, Ty::int(IntKind::Usize)));
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::BytesWithCapacity,
                        args: targs,
                    },
                    ty: Ty::bytes(),
                    span,
                }
            }
            ("Bytes", "from") => {
                self.check_arity("Bytes.from", args.len(), 1, span);
                if let Some(a) = args.first() {
                    let src = self.check_expr(&a.expr, None);
                    match self.subst.resolve(&src.ty) {
                        Ty::Concrete(HirType::Str) => {
                            return TypedExpr {
                                kind: TypedExprKind::CtorCall {
                                    op: CtorOp::BytesFromStr,
                                    args: vec![(src, Ty::str())],
                                },
                                ty: Ty::bytes(),
                                span,
                            };
                        }
                        Ty::Vec(elem)
                            if matches!(self.subst.resolve(&elem), Ty::Concrete(HirType::Int(IntKind::U8))) =>
                        {
                            let vty = Ty::Vec(Box::new(Ty::int(IntKind::U8)));
                            return TypedExpr {
                                kind: TypedExprKind::CtorCall {
                                    op: CtorOp::BytesFromVecU8,
                                    args: vec![(src, vty)],
                                },
                                ty: Ty::bytes(),
                                span,
                            };
                        }
                        other => {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!(
                                    "`Bytes.from` expects `Str` or `Vec[u8]`, found `{}`",
                                    self.subst.format_ty(&other)
                                ),
                                a.span,
                            );
                        }
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::BytesNew,
                        args: Vec::new(),
                    },
                    ty: Ty::bytes(),
                    span,
                }
            }
            ("Str", "from_utf8") => {
                self.check_arity("Str.from_utf8", args.len(), 1, span);
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let b = self.check_expr(&a.expr, Some(&Ty::bytes()));
                    self.coerce_or_error(&b.ty, &Ty::bytes(), a.span);
                    targs.push((b, Ty::bytes()));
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
            ("Int", "parse") => {
                self.check_arity("Int.parse", args.len(), 1, span);
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let s = self.check_expr(&a.expr, Some(&Ty::str()));
                    self.coerce_or_error(&s.ty, &Ty::str(), a.span);
                    targs.push((s, Ty::str()));
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::IntParse,
                        args: targs,
                    },
                    ty: Ty::ok_err(Ty::int(IntKind::I64), "InvalidInt", Some(Ty::str())),
                    span,
                }
            }
            ("Vec", "new") => {
                self.check_arity("Vec.new", args.len(), 0, span);
                let elem_ty = if type_args.len() == 1 {
                    self.resolve_type_expr(&type_args[0])
                } else if type_args.is_empty() {
                    self.subst.fresh_var()
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!("`Vec.new` takes at most 1 type argument, found {}", type_args.len()),
                        span,
                    );
                    self.subst.fresh_var()
                };
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::VecNew,
                        args: Vec::new(),
                    },
                    ty: Ty::Vec(Box::new(elem_ty)),
                    span,
                }
            }
            ("Vec", "with_capacity") => {
                self.check_arity("Vec.with_capacity", args.len(), 1, span);
                let elem_ty = if type_args.len() == 1 {
                    self.resolve_type_expr(&type_args[0])
                } else if type_args.is_empty() {
                    self.subst.fresh_var()
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!(
                            "`Vec.with_capacity` takes at most 1 type argument, found {}",
                            type_args.len()
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                };
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let cap = self.check_expr(&a.expr, Some(&Ty::int(IntKind::Usize)));
                    self.coerce_or_error(&cap.ty, &Ty::int(IntKind::Usize), a.span);
                    targs.push((cap, Ty::int(IntKind::Usize)));
                }
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::VecWithCapacity,
                        args: targs,
                    },
                    ty: Ty::Vec(Box::new(elem_ty)),
                    span,
                }
            }
            ("Map", "new") => {
                self.check_arity("Map.new", args.len(), 0, span);
                let (k_ty, v_ty) = if type_args.len() == 2 {
                    (
                        self.resolve_type_expr(&type_args[0]),
                        self.resolve_type_expr(&type_args[1]),
                    )
                } else if type_args.is_empty() {
                    (self.subst.fresh_var(), self.subst.fresh_var())
                } else {
                    self.diags.error(
                        "E_TYPE_ARITY",
                        format!("`Map.new` expects 0 or 2 type arguments, found {}", type_args.len()),
                        span,
                    );
                    (self.subst.fresh_var(), self.subst.fresh_var())
                };
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::MapNew,
                        args: Vec::new(),
                    },
                    ty: Ty::Map(Box::new(k_ty), Box::new(v_ty)),
                    span,
                }
            }
            ("RawVal", "alloc") => {
                self.check_arity("RawVal.alloc", args.len(), 1, span);
                let exp_elem = if type_args.len() == 1 {
                    Some(self.resolve_type_expr(&type_args[0]))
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
                TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::RawValAlloc,
                        args: vec![(val_t, elem_ty.clone())],
                    },
                    ty: Ty::RawVal(Box::new(elem_ty)),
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

    /// Checks built-in methods on `Str`, `Bytes`, `Vec[T]`, `Map[K, V]`, `RawVal[T]`, plus
    /// universal `.to_str()`, `.hash()`, and `s.to[Bytes]()`.
    pub(super) fn check_builtin_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        method: &bf_diagnostics::Spanned<String>,
        type_args: &[ast::TypeExpr],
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
            return Some(TypedExpr {
                kind: TypedExprKind::Hash(Box::new(recv)),
                ty: Ty::int(IntKind::U64),
                span,
            });
        }

        let resolved_recv = self.subst.resolve(&recv.ty);

        // `s.to[Bytes]()` explicit conversion (`LANGUAGE.md §3.1 & §3.3`).
        if m == "to" && type_args.len() == 1 {
            self.reject_mut_args(args);
            self.check_arity("to", args.len(), 0, span);
            let target = self.resolve_type_expr(&type_args[0]);
            if matches!(resolved_recv, Ty::Concrete(HirType::Str))
                && matches!(self.subst.resolve(&target), Ty::Concrete(HirType::Bytes))
            {
                return Some(TypedExpr {
                    kind: TypedExprKind::CtorCall {
                        op: CtorOp::BytesFromStr,
                        args: vec![(recv, Ty::str())],
                    },
                    ty: Ty::bytes(),
                    span,
                });
            }
        }

        match resolved_recv {
            Ty::Concrete(HirType::Str) => match m {
                "len" => {
                    self.reject_mut_args(args);
                    self.check_arity("Str.len", args.len(), 0, span);
                    Some(TypedExpr {
                        kind: TypedExprKind::MethodCall {
                            receiver: Box::new(recv),
                            op: ReadMethodOp::StrLen,
                            args: Vec::new(),
                        },
                        ty: Ty::int(IntKind::Usize),
                        span,
                    })
                }
                "is_empty" => {
                    self.reject_mut_args(args);
                    self.check_arity("Str.is_empty", args.len(), 0, span);
                    Some(TypedExpr {
                        kind: TypedExprKind::MethodCall {
                            receiver: Box::new(recv),
                            op: ReadMethodOp::StrIsEmpty,
                            args: Vec::new(),
                        },
                        ty: Ty::bool(),
                        span,
                    })
                }
                _ => None,
            },
            Ty::Concrete(HirType::Bytes) => self.check_bytes_method(receiver_ast, recv, m, args, span),
            Ty::Vec(elem_ty) => self.check_vec_method(receiver_ast, recv, *elem_ty, m, args, span),
            Ty::Map(k_ty, v_ty) => {
                self.check_map_method(receiver_ast, recv, *k_ty, *v_ty, m, args, span)
            }
            Ty::RawVal(elem_ty) => {
                self.check_rawval_method(receiver_ast, recv, *elem_ty, m, args, span)
            }
            _ => None,
        }
    }

    fn require_mut_receiver(
        &mut self,
        receiver_ast: &ast::Expr,
        method_name: &str,
        span: Span,
    ) -> (LocalId, String) {
        if let ast::ExprKind::Ident(name) = &receiver_ast.kind {
            if let Some(b) = self.lookup_local(name) {
                if !b.is_mut {
                    self.diags.error(
                        "E_IMMUTABLE_MUT_METHOD",
                        format!(
                            "cannot call `mut self` method `{method_name}` on immutable binding `{name}`; declare it with `let mut {name}`"
                        ),
                        span,
                    );
                }
                return (b.id, b.name);
            }
        }
        self.diags.error(
            "E_IMMUTABLE_MUT_METHOD",
            format!("cannot call `mut self` method `{method_name}` on a non-mutable temporary expression"),
            span,
        );
        (LocalId(u32::MAX), "<temp>".to_string())
    }

    fn check_bytes_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        self.reject_mut_args(args);
        // Read-only Bytes methods
        let read_res = match m {
            "len" => Some((ReadMethodOp::BytesLen, vec![], Ty::int(IntKind::Usize))),
            "is_empty" => Some((ReadMethodOp::BytesIsEmpty, vec![], Ty::bool())),
            "compact" => Some((ReadMethodOp::BytesCompact, vec![], Ty::bytes())),
            "get" => Some((
                ReadMethodOp::BytesGet,
                vec![Ty::int(IntKind::Usize)],
                Ty::nullable(Ty::int(IntKind::U8)),
            )),
            "read_u16_be" => Some((
                ReadMethodOp::BytesReadU16Be,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U16), "OutOfBounds", None),
            )),
            "read_u16_le" => Some((
                ReadMethodOp::BytesReadU16Le,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U16), "OutOfBounds", None),
            )),
            "read_u32_be" => Some((
                ReadMethodOp::BytesReadU32Be,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U32), "OutOfBounds", None),
            )),
            "read_u32_le" => Some((
                ReadMethodOp::BytesReadU32Le,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U32), "OutOfBounds", None),
            )),
            "read_u64_be" => Some((
                ReadMethodOp::BytesReadU64Be,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U64), "OutOfBounds", None),
            )),
            "read_u64_le" => Some((
                ReadMethodOp::BytesReadU64Le,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::int(IntKind::U64), "OutOfBounds", None),
            )),
            "read_f32_be" => Some((
                ReadMethodOp::BytesReadF32Be,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::float(FloatKind::F32), "OutOfBounds", None),
            )),
            "read_f32_le" => Some((
                ReadMethodOp::BytesReadF32Le,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::float(FloatKind::F32), "OutOfBounds", None),
            )),
            "read_f64_be" => Some((
                ReadMethodOp::BytesReadF64Be,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::float(FloatKind::F64), "OutOfBounds", None),
            )),
            "read_f64_le" => Some((
                ReadMethodOp::BytesReadF64Le,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(Ty::float(FloatKind::F64), "OutOfBounds", None),
            )),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = read_res {
            self.check_arity(&format!("Bytes.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(recv),
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }

        if m == "slice" {
            self.check_arity("Bytes.slice", args.len(), 1, span);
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
                                "`Bytes.slice` expects a range (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`), found `{}`",
                                self.subst.format_ty(&other)
                            ),
                            a.span,
                        );
                    }
                }
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(recv),
                    op: ReadMethodOp::BytesSlice,
                    args: targs,
                },
                ty: Ty::ok_err(Ty::bytes(), "OutOfBounds", None),
                span,
            });
        }

        // `mut self` Bytes methods
        let mut_spec = match m {
            "push" => Some((MutMethodOp::BytesPush, vec![Ty::int(IntKind::U8)], Ty::unit())),
            "append" => Some((MutMethodOp::BytesAppend, vec![Ty::bytes()], Ty::unit())),
            "clear" => Some((MutMethodOp::BytesClear, vec![], Ty::unit())),
            "truncate" => Some((
                MutMethodOp::BytesTruncate,
                vec![Ty::int(IntKind::Usize)],
                Ty::unit(),
            )),
            "write_u16_be" => Some((
                MutMethodOp::BytesWriteU16Be,
                vec![Ty::int(IntKind::U16)],
                Ty::unit(),
            )),
            "write_u16_le" => Some((
                MutMethodOp::BytesWriteU16Le,
                vec![Ty::int(IntKind::U16)],
                Ty::unit(),
            )),
            "write_u32_be" => Some((
                MutMethodOp::BytesWriteU32Be,
                vec![Ty::int(IntKind::U32)],
                Ty::unit(),
            )),
            "write_u32_le" => Some((
                MutMethodOp::BytesWriteU32Le,
                vec![Ty::int(IntKind::U32)],
                Ty::unit(),
            )),
            "write_u64_be" => Some((
                MutMethodOp::BytesWriteU64Be,
                vec![Ty::int(IntKind::U64)],
                Ty::unit(),
            )),
            "write_u64_le" => Some((
                MutMethodOp::BytesWriteU64Le,
                vec![Ty::int(IntKind::U64)],
                Ty::unit(),
            )),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = mut_spec {
            let (target_id, target_name) = self.require_mut_receiver(receiver_ast, m, span);
            self.check_arity(&format!("Bytes.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MutMethodCall {
                    target_id,
                    target_name,
                    target_ty: recv.ty,
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }
        None
    }

    fn check_vec_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        elem_ty: Ty,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        self.reject_mut_args(args);
        let read_spec = match m {
            "len" => Some((ReadMethodOp::VecLen, vec![], Ty::int(IntKind::Usize))),
            "cap" => Some((ReadMethodOp::VecCap, vec![], Ty::int(IntKind::Usize))),
            "is_empty" => Some((ReadMethodOp::VecIsEmpty, vec![], Ty::bool())),
            "get" => Some((
                ReadMethodOp::VecGet,
                vec![Ty::int(IntKind::Usize)],
                Ty::nullable(elem_ty.clone()),
            )),
            "try_get" => Some((
                ReadMethodOp::VecTryGet,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(elem_ty.clone(), "OutOfBounds", None),
            )),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = read_spec {
            self.check_arity(&format!("Vec.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(recv),
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }

        let mut_spec = match m {
            "push" => Some((MutMethodOp::VecPush, vec![elem_ty.clone()], Ty::unit())),
            "pop" => Some((
                MutMethodOp::VecPop,
                vec![],
                Ty::ok_err(elem_ty.clone(), "Empty", None),
            )),
            "swap_remove" => Some((
                MutMethodOp::VecSwapRemove,
                vec![Ty::int(IntKind::Usize)],
                Ty::ok_err(elem_ty.clone(), "OutOfBounds", None),
            )),
            "clear" => Some((MutMethodOp::VecClear, vec![], Ty::unit())),
            "shrink_to_fit" => Some((MutMethodOp::VecShrinkToFit, vec![], Ty::unit())),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = mut_spec {
            let (target_id, target_name) = self.require_mut_receiver(receiver_ast, m, span);
            self.check_arity(&format!("Vec.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MutMethodCall {
                    target_id,
                    target_name,
                    target_ty: recv.ty,
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }
        None
    }

    fn check_map_method(
        &mut self,
        receiver_ast: &ast::Expr,
        recv: TypedExpr,
        k_ty: Ty,
        v_ty: Ty,
        m: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        self.reject_mut_args(args);
        let read_spec = match m {
            "len" => Some((ReadMethodOp::MapLen, vec![], Ty::int(IntKind::Usize))),
            "is_empty" => Some((ReadMethodOp::MapIsEmpty, vec![], Ty::bool())),
            "contains_key" => Some((ReadMethodOp::MapContainsKey, vec![k_ty.clone()], Ty::bool())),
            "get" => Some((
                ReadMethodOp::MapGet,
                vec![k_ty.clone()],
                Ty::nullable(v_ty.clone()),
            )),
            "try_get" => Some((
                ReadMethodOp::MapTryGet,
                vec![k_ty.clone()],
                Ty::ok_err(v_ty.clone(), "Missing", None),
            )),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = read_spec {
            self.check_arity(&format!("Map.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: Box::new(recv),
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }

        let mut_spec = match m {
            "insert" => Some((
                MutMethodOp::MapInsert,
                vec![k_ty.clone(), v_ty.clone()],
                Ty::unit(),
            )),
            "remove" => Some((
                MutMethodOp::MapRemove,
                vec![k_ty.clone()],
                Ty::ok_err(v_ty.clone(), "Missing", None),
            )),
            "clear" => Some((MutMethodOp::MapClear, vec![], Ty::unit())),
            _ => None,
        };
        if let Some((op, expected_args, ret_ty)) = mut_spec {
            let (target_id, target_name) = self.require_mut_receiver(receiver_ast, m, span);
            self.check_arity(&format!("Map.{m}"), args.len(), expected_args.len(), span);
            let mut targs = Vec::new();
            for (a, exp) in args.iter().zip(expected_args) {
                let ta = self.check_expr(&a.expr, Some(&exp));
                self.coerce_or_error(&ta.ty, &exp, a.span);
                targs.push((ta, exp));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::MutMethodCall {
                    target_id,
                    target_name,
                    target_ty: recv.ty,
                    op,
                    args: targs,
                },
                ty: ret_ty,
                span,
            });
        }
        None
    }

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

    /// Checks `std::testing` module calls (`RUNTIME.md §6.1`).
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
                if effect.is_some() && !self.fn_sigs[self.cur_fn_idx].is_effectful {
                    self.diags.error(
                        "E_EFFECT_IN_PURE_FN",
                        format!(
                            "passing an `effect fn()` closure to `testing.{method}` requires enclosing function `{}` to be `effect fn`",
                            self.fn_sigs[self.cur_fn_idx].name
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
                // Check thunk body in an isolated scope so it runs cleanly in its own subprocess!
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

    pub(super) fn check_arity(&mut self, name: &str, actual: usize, expected: usize, span: Span) {
        if actual != expected {
            self.diags.error(
                "E_ARITY_MISMATCH",
                format!("`{name}` expects {expected} argument(s), found {actual}"),
                span,
            );
        }
    }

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

    /// Checks `match` on general `#Tag` variants (`Ty::Variant`).
    pub(super) fn check_variant_match(
        &mut self,
        scrut_t: TypedExpr,
        variant_arms: BTreeMap<String, Option<Ty>>,
        arms: &[ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut typed_arms = Vec::new();
        let mut default_arm = None;
        let mut covered: HashSet<String> = HashSet::new();
        let mut arm_ty: Option<Ty> = None;

        for arm in arms {
            match &arm.pattern.kind {
                ast::PatternKind::Tag { name, args } => {
                    let Some(payload_opt) = variant_arms.get(name).cloned() else {
                        self.diags.error(
                            "E_UNKNOWN_TAG",
                            format!(
                                "variant tag `#{name}` does not exist on matched type `{}`",
                                self.subst.format_ty(&scrut_t.ty)
                            ),
                            arm.pattern.span,
                        );
                        continue;
                    };
                    covered.insert(name.clone());
                    self.push_scope();
                    let binding = match (payload_opt, args.first()) {
                        (None, None) => None,
                        (Some(pty), Some(pat)) => match &pat.kind {
                            ast::PatternKind::Binding { is_mut, name: bname } => {
                                let id = self.alloc_local(
                                    bname.clone(),
                                    *is_mut,
                                    pty.clone(),
                                    pat.span,
                                );
                                Some((id, bname.clone(), pty))
                            }
                            ast::PatternKind::Wildcard | ast::PatternKind::UnitLit => None,
                            _ => {
                                self.diags.error(
                                    "E_UNSUPPORTED_PATTERN",
                                    format!("expected binding, `_`, or `()` inside `#{name}(...)`"),
                                    pat.span,
                                );
                                None
                            }
                        },
                        (Some(_), None) => {
                            self.diags.error(
                                "E_PATTERN_ARITY",
                                format!("tag `#{name}` expects a payload pattern"),
                                arm.pattern.span,
                            );
                            None
                        }
                        (None, Some(_)) => {
                            self.diags.error(
                                "E_PATTERN_ARITY",
                                format!("tag `#{name}` has no payload"),
                                arm.pattern.span,
                            );
                            None
                        }
                    };
                    let body = self.check_expr(&arm.body, expected);
                    self.pop_scope();
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    typed_arms.push(TypedVariantArm {
                        tag: name.clone(),
                        binding,
                        body,
                    });
                }
                ast::PatternKind::Wildcard => {
                    let body = self.check_expr(&arm.body, expected);
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    default_arm = Some((None, Box::new(body)));
                }
                ast::PatternKind::Binding { is_mut, name } => {
                    self.push_scope();
                    let id = self.alloc_local(
                        name.clone(),
                        *is_mut,
                        scrut_t.ty.clone(),
                        arm.pattern.span,
                    );
                    let body = self.check_expr(&arm.body, expected);
                    self.pop_scope();
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    default_arm = Some((Some((id, name.clone())), Box::new(body)));
                }
                _ => {
                    self.diags.error(
                        "E_UNSUPPORTED_PATTERN",
                        "expected `#Tag(...)`, binding, or `_` when matching variant",
                        arm.pattern.span,
                    );
                }
            }
        }

        if default_arm.is_none() {
            for tag in variant_arms.keys() {
                if !covered.contains(tag) {
                    self.diags.error(
                        "E_NON_EXHAUSTIVE_MATCH",
                        format!("non-exhaustive `match`: missing arm for `#{tag}`"),
                        span,
                    );
                }
            }
        }

        TypedExpr {
            kind: TypedExprKind::MatchVariant {
                scrutinee: Box::new(scrut_t),
                arms: typed_arms,
                default_arm,
            },
            ty: arm_ty.unwrap_or_else(Ty::unit),
            span,
        }
    }

    /// Checks `match` on a nullable `T?` (`null => ..., x => ...`).
    pub(super) fn check_nullable_match(
        &mut self,
        scrut_t: TypedExpr,
        inner_ty: Ty,
        arms: &[ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut null_body: Option<TypedExpr> = None;
        let mut some_arm: Option<(Option<(LocalId, String, Ty)>, TypedExpr)> = None;

        for arm in arms {
            match &arm.pattern.kind {
                ast::PatternKind::NullLit => {
                    null_body = Some(self.check_expr(&arm.body, expected));
                }
                ast::PatternKind::Binding { is_mut, name } => {
                    self.push_scope();
                    let id = self.alloc_local(
                        name.clone(),
                        *is_mut,
                        inner_ty.clone(),
                        arm.pattern.span,
                    );
                    let body = self.check_expr(&arm.body, expected);
                    self.pop_scope();
                    some_arm = Some((Some((id, name.clone(), inner_ty.clone())), body));
                }
                ast::PatternKind::Wildcard => {
                    let body = self.check_expr(&arm.body, expected);
                    if null_body.is_none() {
                        null_body = Some(body.clone());
                    }
                    if some_arm.is_none() {
                        some_arm = Some((None, body));
                    }
                }
                _ => {
                    self.diags.error(
                        "E_UNSUPPORTED_PATTERN",
                        "expected `null`, variable binding, or `_` when matching nullable `T?`",
                        arm.pattern.span,
                    );
                }
            }
        }

        if null_body.is_none() || some_arm.is_none() {
            self.diags.error(
                "E_NON_EXHAUSTIVE_MATCH",
                "non-exhaustive `match` on nullable `T?`: handle both `null` and non-null cases",
                span,
            );
        }

        let nb = null_body.unwrap_or_else(|| TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: Ty::unit(),
            span,
        });
        let (sb_bind, sb) = some_arm.unwrap_or_else(|| {
            (
                None,
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: Ty::unit(),
                    span,
                },
            )
        });
        let joined = self.join_types(&nb.ty, &sb.ty, span);

        TypedExpr {
            kind: TypedExprKind::MatchNullable {
                scrutinee: Box::new(scrut_t),
                null_body: Box::new(nb),
                some_binding: sb_bind,
                some_body: Box::new(sb),
            },
            ty: joined,
            span,
        }
    }
}
