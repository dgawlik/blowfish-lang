//! Structural reflection is expanded after row and type substitution. Only
//! ordinary typed HIR reaches borrow analysis, Perceus and the native backends.
use super::*;
use bf_hir::{HirExprKind as E, HirType as T};

fn expr(kind: E, ty: T, span: Span) -> HirExpr {
    HirExpr { kind, ty, span }
}
fn length(n: usize, span: Span) -> HirExpr {
    expr(E::UintLit(n as u128), T::Int(IntKind::Usize), span)
}
/// Information shared by all generated calls within one codec entry point.
#[derive(Clone, Copy)]
pub(super) struct Codec<'a> {
    pub decode: bool,
    pub error_tag: &'a str,
    pub depth: usize,
    pub span: Span,
}

impl Codec<'_> {
    fn result(&self, t: T) -> T {
        T::Variant(BTreeMap::from([
            ("Ok".into(), vec![t]),
            (self.error_tag.into(), vec![T::Str]),
        ]))
    }
}

fn propagate(call: HirExpr, ok: T, ret: &T) -> HirExpr {
    let span = call.span;
    expr(
        E::Try {
            scrutinee: Box::new(call),
            ok_ty: ok.clone(),
            target_ret_ty: ret.clone(),
        },
        ok,
        span,
    )
}

impl Monomorphizer<'_, '_> {
    // Shared by field_names and object projection. Allocate exactly once,
    // push in layout order, and keep the vector unique throughout.
    fn reflect_vec(&mut self, elem: T, items: Vec<HirExpr>, span: Span) -> HirExpr {
        let ty = T::Vec(Box::new(elem));
        let id = self.alloc_synth_local();
        let name = format!("fields_{}", id.0);
        let value = expr(
            E::CtorCall {
                op: CtorOp::VecWithCapacity,
                args: vec![length(items.len(), span)],
            },
            ty.clone(),
            span,
        );
        let mut stmts = vec![HirStmt::Let {
            id,
            name: name.clone(),
            is_mut: true,
            ty: ty.clone(),
            value,
            span,
        }];
        for item in items {
            stmts.push(HirStmt::Expr(expr(
                E::MutMethodCall {
                    place: None,
                    target_id: id,
                    target_name: name.clone(),
                    target_ty: ty.clone(),
                    op: MutMethodOp::VecPush,
                    args: vec![item],
                },
                T::Unit,
                span,
            )));
        }
        let tail = Some(Box::new(expr(E::Local(id, name), ty.clone(), span)));
        expr(
            E::Block(HirBlock {
                stmts,
                tail,
                ty: ty.clone(),
                span,
            }),
            ty,
            span,
        )
    }

    pub(super) fn record_fields(&mut self, target: T, count: bool, span: Span) -> HirExpr {
        let fields = match target {
            T::Record(fields) => fields,
            _ => {
                self.tc.diags.error(
                    "E_META",
                    "field reflection requires a structural record",
                    span,
                );
                BTreeMap::new()
            }
        };
        if count {
            return length(fields.len(), span);
        }
        let names = fields
            .into_keys()
            .map(|name| expr(E::StrLit(name), T::Str, span))
            .collect();
        self.reflect_vec(T::Str, names, span)
    }

    // Look up each helper in the wrapper's defining module. Validate the
    // concrete ABI before lowering a generated call, including private helpers.
    fn codec_call(
        &mut self,
        name: &str,
        generic: Option<&T>,
        args: Vec<HirExpr>,
        ret: T,
        depth: usize,
        span: Span,
    ) -> HirExpr {
        let key = (self.tc.cur_module_id, name.to_owned());
        let Some(&[id]) = self.tc.fn_by_mod_name.get(&key).map(Vec::as_slice) else {
            self.tc
                .diags
                .error("E_CODEC", format!("missing codec helper '{name}'"), span);
            return expr(E::UnitLit, T::Unit, span);
        };
        let idx = id.0 as usize;
        let sig = self.tc.fn_sigs[idx].clone();
        let mut sub = MonoSubst::default();
        if let (Some(t), [var]) = (generic, sig.scheme.type_vars.as_slice()) {
            sub.type_vars.insert(*var, t.clone());
        }
        // A fixed array codec has one const parameter. Specialize a loop
        // once per length rather than emitting N copies of the element codec.
        if let [var] = sig.scheme.const_vars.as_slice() {
            let array = if name == "encode_fixed" {
                args.first().map(|arg| &arg.ty)
            } else if let T::Variant(arms) = &ret {
                arms.get("Ok").and_then(|v| v.first())
            } else {
                None
            };
            if let Some(T::Array(_, n)) = array {
                sub.const_vars.insert(*var, *n);
            }
        }
        if sig.is_effectful
            || sig.is_closure
            || sig.assoc_type.is_some()
            || generic.is_some() != (sig.scheme.type_vars.len() == 1)
            || !sig.scheme.record_rows.is_empty()
            || !sig.scheme.variant_rows.is_empty()
            || sub.const_vars.len() != sig.scheme.const_vars.len()
            || sig.params.len() != args.len()
            || sub.type_vars.len() != sig.scheme.type_vars.len()
            || sig
                .params
                .iter()
                .zip(&args)
                .any(|((_, _, m, t), a)| *m || self.finalize_ty(t, &sub, span) != a.ty)
            || self.finalize_ty(&sig.ret_ty, &sub, span) != ret
        {
            self.tc.diags.error(
                "E_CODEC",
                format!("invalid signature for codec helper '{name}'"),
                span,
            );
            return expr(E::UnitLit, T::Unit, span);
        }
        let callee = self.enqueue_specialization(idx, sub, depth + 1);
        self.codec_origins.entry(callee).or_insert(span);
        self.edges.push((self.active, callee));
        let args = args
            .into_iter()
            .map(|expr| HirCallArg {
                expr,
                mut_local: None,
            })
            .collect();
        expr(
            E::Call {
                callee,
                callee_name: name.to_owned(),
                args,
            },
            ret,
            span,
        )
    }

    fn codec_tuple(
        &mut self,
        input: &HirExpr,
        output: &T,
        types: &[T],
        codec: &Codec<'_>,
    ) -> HirExpr {
        let Codec {
            decode,
            depth,
            span,
            ..
        } = *codec;
        let ret = codec.result(output.clone());
        let mut stmts = vec![];
        let mut items = Vec::with_capacity(types.len());
        let value = if decode {
            let check = self.codec_call(
                "check_array",
                None,
                vec![input.clone(), length(types.len(), span)],
                codec.result(T::Unit),
                depth,
                span,
            );
            stmts.push(HirStmt::Expr(propagate(check, T::Unit, &ret)));
            for (index, t) in types.iter().enumerate() {
                let call = self.codec_call(
                    "decode_index",
                    Some(t),
                    vec![input.clone(), length(index, span)],
                    codec.result(t.clone()),
                    depth,
                    span,
                );
                items.push(propagate(call, t.clone(), &ret));
            }
            let kind = if matches!(output, T::Array(_, 0)) {
                E::MakeArray(items)
            } else {
                E::MakeTuple(items)
            };
            expr(kind, output.clone(), span)
        } else {
            for (index, t) in types.iter().enumerate() {
                let read = expr(
                    E::TupleIndex {
                        receiver: Box::new(input.clone()),
                        index,
                    },
                    t.clone(),
                    span,
                );
                let call = self.codec_call(
                    "to_value",
                    Some(t),
                    vec![read],
                    codec.result(output.clone()),
                    depth,
                    span,
                );
                items.push(propagate(call, output.clone(), &ret))
            }
            let entries = self.reflect_vec(output.clone(), items, span);
            return self.codec_call("encode_tuple", None, vec![entries], ret, depth, span);
        };
        success_block(value, stmts, ret, span)
    }

    // A module may define To<Wire> and From<Wire> for nominal overrides.
    // Bind only interfaces owned by this codec, never an unrelated import.
    fn custom_codec(
        &mut self,
        codec: &Codec<'_>,
        interface: &str,
        input: &HirExpr,
        output: &T,
    ) -> Option<HirExpr> {
        let Codec {
            decode,
            depth,
            span,
            ..
        } = *codec;
        let shape = if decode { output } else { &input.ty };
        let (owner, _) = self.tc.interfaces.defs.get(interface)?;
        if *owner != Some(self.tc.cur_module_id) {
            return None;
        }
        let head = self
            .tc
            .select_impl(interface, &[self.from_hir(shape)], span)?;
        let mut methods = self
            .tc
            .interfaces
            .methods
            .iter()
            .filter(|(_, m)| m.head == head);
        let (&idx, _) = methods.next()?;
        if methods.next().is_some() || self.tc.fn_sigs[idx].params.iter().any(|p| p.2) {
            self.tc.diags.error(
                "E_CODEC",
                format!("{interface} requires one pure conversion method"),
                span,
            );
            return Some(expr(E::UnitLit, T::Unit, span));
        }
        let ret = codec.result(output.clone());
        let target = if decode { &ret } else { output };
        let (params, return_ty, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
        let source = self.from_hir(&input.ty);
        let dest = self.from_hir(target);
        if params.len() != 1
            || self.tc.fn_sigs[idx].is_effectful
            || self.tc.unify_types(&source, &params[0].1, span).is_err()
            || self.tc.unify_types(&dest, &return_ty, span).is_err()
        {
            self.tc.diags.error(
                "E_CODEC",
                format!("invalid {interface} implementation"),
                span,
            );
            return Some(expr(E::UnitLit, T::Unit, span));
        }
        let sub = inst
            .as_ref()
            .map(|i| self.build_callee_subst(i, &MonoSubst::default(), span))
            .unwrap_or_default();
        // Row unification may accept a wider record. The emitted direct call
        // requires identical concrete layouts, including the return type.
        let sig = self.tc.fn_sigs[idx].clone();
        if self.finalize_ty(&sig.params[0].3, &sub, span) != input.ty
            || self.finalize_ty(&sig.ret_ty, &sub, span) != *target
        {
            self.tc.diags.error(
                "E_CODEC",
                format!("incompatible {interface} conversion types"),
                span,
            );
            return Some(expr(E::UnitLit, T::Unit, span));
        }
        let callee = self.enqueue_specialization(idx, sub, depth + 1);
        self.edges.push((self.active, callee));
        let call = expr(
            E::Call {
                callee,
                callee_name: self.tc.fn_sigs[idx].name.clone(),
                args: vec![HirCallArg {
                    expr: input.clone(),
                    mut_local: None,
                }],
            },
            target.clone(),
            span,
        );
        Some(if decode {
            call
        } else {
            success_block(call, vec![], ret, span)
        })
    }

    // Externally tagged sums. A single bind or match handles each payload;
    // a tuple lets ordinary array validation handle multi-argument tags.
    fn codec_variant(
        &mut self,
        input: &HirExpr,
        output: &T,
        tags: &BTreeMap<String, Vec<T>>,
        codec: &Codec<'_>,
    ) -> HirExpr {
        let Codec {
            decode,
            depth,
            span,
            ..
        } = *codec;
        use HirPatternKind as P;
        let ret = codec.result(output.clone());
        let sum = T::Variant(tags.clone());
        let mut arms = vec![];
        let pattern = |kind, ty| HirPattern { kind, ty, span };
        for (tag, types) in tags {
            let payload = match types.as_slice() {
                [] => T::Unit,
                [t] => t.clone(),
                _ => T::Tuple(types.clone()),
            };
            let (pat, body) = if decode {
                let call = self.codec_call(
                    "decode_payload",
                    Some(&payload),
                    vec![input.clone()],
                    codec.result(payload.clone()),
                    depth,
                    span,
                );
                let value = propagate(call, payload.clone(), &ret);
                let mut stmts = vec![];
                let payloads = match types.len() {
                    0 => {
                        stmts.push(HirStmt::Expr(value));
                        vec![]
                    }
                    1 => vec![value],
                    _ => {
                        let id = self.alloc_synth_local();
                        let name = format!("payload_{}", id.0);
                        stmts.push(HirStmt::Let {
                            id,
                            name: name.clone(),
                            is_mut: false,
                            ty: payload.clone(),
                            value,
                            span,
                        });
                        let local = expr(E::Local(id, name), payload, span);
                        types
                            .iter()
                            .enumerate()
                            .map(|(index, t)| {
                                expr(
                                    E::TupleIndex {
                                        receiver: Box::new(local.clone()),
                                        index,
                                    },
                                    t.clone(),
                                    span,
                                )
                            })
                            .collect()
                    }
                };
                let mut value = expr(
                    E::MakeVariant {
                        tag: tag.clone(),
                        payloads,
                    },
                    sum.clone(),
                    span,
                );
                if matches!(output, T::Nominal(_)) {
                    value = expr(E::WrapNominal(Box::new(value)), output.clone(), span)
                }
                (
                    pattern(P::StrLit(tag.clone()), T::Str),
                    success_block(value, stmts, ret.clone(), span),
                )
            } else {
                let mut args = vec![];
                let mut locals = vec![];
                for t in types {
                    let id = self.alloc_synth_local();
                    let name = format!("item_{}", id.0);
                    args.push(pattern(
                        P::Binding {
                            id,
                            name: name.clone(),
                            is_mut: false,
                            narrow_to: None,
                        },
                        t.clone(),
                    ));
                    locals.push(expr(E::Local(id, name), t.clone(), span));
                }
                let mut pat = pattern(
                    P::Tag {
                        tag: tag.clone(),
                        args,
                    },
                    sum.clone(),
                );
                if matches!(input.ty, T::Nominal(_)) {
                    pat = pattern(P::NominalWrap(Box::new(pat)), input.ty.clone());
                }
                let value = match locals.len() {
                    0 => expr(E::UnitLit, T::Unit, span),
                    1 => locals.remove(0),
                    _ => expr(E::MakeTuple(locals), payload.clone(), span),
                };
                let key = expr(E::StrLit(tag.clone()), T::Str, span);
                let call = self.codec_call(
                    "encode_tag",
                    Some(&payload),
                    vec![key, value],
                    ret.clone(),
                    depth,
                    span,
                );
                (pat, call)
            };
            arms.push(HirMatchArm {
                pattern: pat,
                guard: None,
                body,
            });
        }
        let scrutinee = if decode {
            let msg = expr(E::StrLit("unknown variant tag".into()), T::Str, span);
            let body = expr(
                E::MakeVariant {
                    tag: codec.error_tag.into(),
                    payloads: vec![msg],
                },
                ret.clone(),
                span,
            );
            arms.push(HirMatchArm {
                pattern: pattern(P::Wildcard, T::Str),
                guard: None,
                body,
            });
            let key = self.codec_call(
                "tag_name",
                None,
                vec![input.clone()],
                codec.result(T::Str),
                depth,
                span,
            );
            propagate(key, T::Str, &ret)
        } else {
            input.clone()
        };
        expr(
            E::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            ret,
            span,
        )
    }

    pub(super) fn expand_codec(&mut self, codec: &Codec<'_>, input: HirExpr, output: T) -> HirExpr {
        let Codec {
            decode,
            depth,
            span,
            ..
        } = *codec;
        let ret = codec.result(output.clone());
        let shape = if decode { &output } else { &input.ty };
        let wire = if decode { &input.ty } else { &output };
        let mut record = matches!(shape, T::Record(_));
        if let T::Nominal(n) = shape
            && shape != wire
        {
            let interface = match wire {
                T::Nominal(id) => format!(
                    "{}{}",
                    if decode { "From" } else { "To" },
                    self.type_defs[id.id.0 as usize].name
                ),
                _ => {
                    if decode {
                        "FromWire".into()
                    } else {
                        "ToWire".into()
                    }
                }
            };
            if let Some(call) = self.custom_codec(codec, &interface, &input, &output) {
                return call;
            }
            let def = &self.type_defs[n.id.0 as usize];
            if def.is_opaque {
                self.tc.diags.error(
                    "E_CODEC_TYPE",
                    format!(
                        "opaque type {} requires an explicit {interface} implementation",
                        def.name
                    ),
                    span,
                );
                return expr(E::UnitLit, T::Unit, span);
            }
            if let HirTypeDefKind::Adt { arms } = &def.kind {
                return self.codec_variant(&input, &output, &arms.clone(), codec);
            }
            record = matches!(def.kind, HirTypeDefKind::Record { .. });
            if let HirTypeDefKind::Newtype { inner } = &def.kind {
                let inner = inner.clone();
                if decode {
                    let call = self.codec_call(
                        "from_value",
                        Some(&inner),
                        vec![input],
                        codec.result(inner.clone()),
                        depth,
                        span,
                    );
                    let value = expr(
                        E::WrapNominal(Box::new(propagate(call, inner, &ret))),
                        output,
                        span,
                    );
                    return success_block(value, vec![], ret, span);
                }
                let read = expr(E::UnwrapNominal(Box::new(input)), inner.clone(), span);
                return self.codec_call("to_value", Some(&inner), vec![read], ret, depth, span);
            }
        }
        if let T::Variant(arms) = shape {
            return self.codec_variant(&input, &output, arms, codec);
        }
        if let T::Tuple(types) = shape {
            return self.codec_tuple(&input, &output, types, codec);
        }
        if decode && matches!(shape, T::Array(_, 0)) {
            return self.codec_tuple(&input, &output, &[], codec);
        }
        if !record {
            let (suffix, inner) = match shape {
                T::Array(t, _) => ("fixed".into(), Some(t.as_ref())),
                T::Vec(t) => ("vec".into(), Some(t.as_ref())),
                T::Nullable(t) => ("nullable".into(), Some(t.as_ref())),
                T::Bytes => ("buffer".into(), None),
                T::Unit => ("unit".into(), None),
                T::Bool => ("bool".into(), None),
                T::Str => ("str".into(), None),
                T::Int(k) => (k.to_string(), None),
                T::Char => ("char".into(), None),
                T::Float(k) => (k.to_string(), None),
                t if t == wire => {
                    return expr(
                        E::MakeVariant {
                            tag: "Ok".into(),
                            payloads: vec![input],
                        },
                        ret,
                        span,
                    );
                }
                _ => {
                    self.tc.diags.error(
                        "E_CODEC_TYPE",
                        format!("unsupported codec type {shape}"),
                        span,
                    );
                    return expr(E::UnitLit, T::Unit, span);
                }
            };
            let op = if decode { "decode" } else { "encode" };
            return self.codec_call(
                &format!("{op}_{suffix}"),
                inner,
                vec![input.clone()],
                ret,
                depth,
                span,
            );
        };
        let fields = self.concrete_record_fields(shape);
        let mut stmts = vec![];
        let value = if decode {
            let check = self.codec_call(
                "check_record",
                None,
                vec![input.clone(), length(fields.len(), span)],
                codec.result(T::Unit),
                depth,
                span,
            );
            stmts.push(HirStmt::Expr(propagate(check, T::Unit, &ret)));
            let mut values = vec![];
            for (index, (name, t)) in fields.iter().enumerate() {
                let key = expr(E::StrLit(name.clone()), T::Str, span);
                let optional = expr(E::BoolLit(matches!(t, T::Nullable(_))), T::Bool, span);
                let field = self.codec_call(
                    "decode_field",
                    Some(t),
                    vec![input.clone(), key, length(index, span), optional],
                    codec.result(t.clone()),
                    depth,
                    span,
                );
                values.push((name.clone(), propagate(field, t.clone(), &ret)));
            }
            expr(E::MakeRecord { fields: values }, output.clone(), span)
        } else {
            let pair = T::Tuple(vec![T::Str, wire.clone()]);
            let mut items = vec![];
            for (field_index, (field, t)) in fields.iter().enumerate() {
                let key = expr(E::StrLit(field.clone()), T::Str, span);
                let read = expr(
                    E::FieldAccess {
                        receiver: Box::new(input.clone()),
                        field: field.clone(),
                        field_index,
                    },
                    t.clone(),
                    span,
                );
                let call = self.codec_call(
                    "to_value",
                    Some(t),
                    vec![read],
                    codec.result(wire.clone()),
                    depth,
                    span,
                );
                items.push(expr(
                    E::MakeTuple(vec![key, propagate(call, wire.clone(), &ret)]),
                    pair.clone(),
                    span,
                ));
            }
            let entries = self.reflect_vec(pair, items, span);
            return self.codec_call("encode_record", None, vec![entries], ret, depth, span);
        };
        success_block(value, stmts, ret, span)
    }
}

fn success_block(value: HirExpr, stmts: Vec<HirStmt>, ret: T, span: Span) -> HirExpr {
    let ok = expr(
        E::MakeVariant {
            tag: "Ok".into(),
            payloads: vec![value],
        },
        ret.clone(),
        span,
    );
    expr(
        E::Block(HirBlock {
            stmts,
            tail: Some(Box::new(ok)),
            ty: ret.clone(),
            span,
        }),
        ret,
        span,
    )
}
